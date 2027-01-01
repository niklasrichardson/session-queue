//! Ask the owner in a terminal, before a command changes something that a
//! session must not change in passing. Without a terminal the command is
//! refused at once: it never waits for input that cannot come. This is a
//! guard against mistakes, not a security boundary, because a session can
//! open a pseudo-terminal.

use std::io::{self, BufRead, IsTerminal, Write};

use crate::error::{CqError, Result};

/// Where the owner reads and types. A test uses a pretend one.
pub trait Terminal {
    /// A person can read what `show` writes, and type.
    fn is_there(&self) -> bool;
    fn show(&mut self, text: &str) -> io::Result<()>;
    /// One line, with its line end. Empty at the end of the input.
    fn read_line(&mut self) -> io::Result<String>;
}

/// Standard input and standard error of this program.
pub struct Console;

impl Terminal for Console {
    fn is_there(&self) -> bool {
        io::stdin().is_terminal() && io::stderr().is_terminal()
    }

    fn show(&mut self, text: &str) -> io::Result<()> {
        let mut err = io::stderr().lock();
        err.write_all(text.as_bytes())?;
        err.flush()
    }

    fn read_line(&mut self) -> io::Result<String> {
        let mut line = String::new();
        io::stdin().lock().read_line(&mut line)?;
        Ok(line)
    }
}

/// Refuse (exit 5) `command` without a terminal. It comes first, before the
/// command reads or changes anything.
pub fn need(terminal: &dyn Terminal, command: &str) -> Result<()> {
    if terminal.is_there() {
        return Ok(());
    }
    Err(CqError::refused(format!(
        "{command} asks the owner first, so it needs a terminal; run it yourself in one. Nothing was changed."
    )))
}

/// Show `text`, then go on only when the owner types `expected`. Anything
/// else is refused (exit 5). The caller holds no lock while this waits.
pub fn expect(terminal: &mut dyn Terminal, text: &str, expected: &str) -> Result<()> {
    expect_to(terminal, text, expected, "go on")
}

/// The same, with what the answer does in the place of "go on".
pub fn expect_to(
    terminal: &mut dyn Terminal,
    text: &str,
    expected: &str,
    what: &str,
) -> Result<()> {
    let failed = |e| CqError::io("ask in the terminal", e);
    terminal
        .show(&format!("{text}Type {expected} to {what}: "))
        .map_err(failed)?;
    if terminal.read_line().map_err(failed)?.trim() == expected {
        return Ok(());
    }
    Err(CqError::refused(format!(
        "you did not type {expected}. Nothing was changed."
    )))
}

/// A terminal for tests, which types `answer`.
#[cfg(test)]
pub struct Pretend {
    pub there: bool,
    pub answer: String,
    pub shown: String,
    /// What happens while the owner reads.
    pub meanwhile: Box<dyn FnMut()>,
}

#[cfg(test)]
impl Pretend {
    pub fn typing(answer: &str) -> Self {
        Self {
            there: true,
            answer: format!("{answer}\r\n"),
            shown: String::new(),
            meanwhile: Box::new(|| {}),
        }
    }
}

#[cfg(test)]
impl Terminal for Pretend {
    fn is_there(&self) -> bool {
        self.there
    }

    fn show(&mut self, text: &str) -> io::Result<()> {
        self.shown.push_str(text);
        Ok(())
    }

    fn read_line(&mut self) -> io::Result<String> {
        assert!(self.there, "waits for input without a terminal");
        (self.meanwhile)();
        Ok(self.answer.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::exit;

    #[test]
    fn without_a_terminal_it_is_refused() {
        let mut t = Pretend::typing("mac");
        need(&t, "cq remote lift").unwrap();
        t.there = false;
        let e = need(&t, "cq remote lift").unwrap_err();
        assert_eq!(e.code, exit::REFUSED);
        assert!(e.message.contains("cq remote lift"), "{e}");
    }

    #[test]
    fn only_the_expected_text_goes_on() {
        let mut t = Pretend::typing("mac");
        expect(&mut t, "Effect.\n", "mac").unwrap();
        assert_eq!(t.shown, "Effect.\nType mac to go on: ");
        t.shown.clear();
        expect_to(&mut t, "", "mac", "remove it").unwrap();
        assert_eq!(t.shown, "Type mac to remove it: ");
        for answer in ["", "MAC", "yes", "mac lab"] {
            let e = expect(&mut Pretend::typing(answer), "", "mac").unwrap_err();
            assert_eq!(e.code, exit::REFUSED, "{answer}");
        }
        // The end of the input.
        let mut end = Pretend::typing("");
        end.answer.clear();
        assert_eq!(expect(&mut end, "", "mac").unwrap_err().code, exit::REFUSED);
    }
}
