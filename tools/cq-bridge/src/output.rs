//! What a command that changes something prints (`docs/BRIDGE.md`, section
//! 12.1).

use std::io::{self, IsTerminal};

use serde::{Serialize, Serializer};

use crate::JSON_SCHEMA;
use crate::values::Fingerprint;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Outcome {
    Applied,
    /// It waits for `accept`.
    Prepared,
    Unchanged,
}

#[derive(Debug, Serialize)]
pub struct Done {
    schema: u32,
    pub result: Outcome,
    /// What it did, one sentence each.
    pub changes: Vec<String>,
    /// All prepared changes, also the earlier ones.
    pub waiting: usize,
    /// About `bridge.toml`.
    pub file_changed: bool,
    pub notes: Vec<String>,
    /// Of the key that the command made or took into use.
    #[serde(serialize_with = "as_text")]
    pub fingerprint: Option<Fingerprint>,
    /// The change gives or takes something at once (section 12.1, "Effect").
    #[serde(skip)]
    pub in_force: bool,
    /// What a person or a session does after this, in order.
    pub next: Vec<String>,
    /// Goes to stderr in the place of all other text, when the change is only
    /// half of what is needed (section 2.5).
    #[serde(skip)]
    pub warning: Option<String>,
}

impl Done {
    pub fn new(result: Outcome) -> Self {
        Self {
            schema: JSON_SCHEMA,
            result,
            changes: Vec::new(),
            waiting: 0,
            file_changed: false,
            notes: Vec::new(),
            fingerprint: None,
            in_force: false,
            next: Vec::new(),
            warning: None,
        }
    }

    pub fn text(&self) -> String {
        let mut out = String::new();
        for change in &self.changes {
            // These words begin a sentence. A name keeps its small letter.
            let start = ["new ", "the ", "this "];
            if start.iter().any(|word| change.starts_with(word)) {
                out.push_str(&change[..1].to_uppercase());
                out.push_str(&format!("{}.\n", &change[1..]));
            } else {
                out.push_str(&format!("{change}.\n"));
            }
        }
        if let Some(f) = &self.fingerprint {
            out.push_str(&format!("Fingerprint:\n{}\n", shown(f)));
        }
        for note in &self.notes {
            out.push_str(&format!("Note: {note}.\n"));
        }
        let waiting = match self.waiting {
            0 => String::new(),
            1 => " 1 change waits.".to_owned(),
            n => format!(" {n} changes wait."),
        };
        match self.result {
            Outcome::Applied if self.in_force => out.push_str("In force now.\n"),
            Outcome::Applied => {}
            Outcome::Prepared => {
                out.push_str(if self.in_force {
                    "What it takes away is in force now. The rest is prepared, and waits until the owner runs cq-bridge accept in a terminal."
                } else {
                    "Prepared. Nothing changes until the owner runs cq-bridge accept in a terminal."
                });
                out.push_str(&format!("{waiting}\n"));
            }
            Outcome::Unchanged => out.push_str(&format!("Nothing changed.{waiting}\n")),
        }
        for step in &self.next {
            out.push_str(&format!("Next: {step}.\n"));
        }
        out
    }
}

fn as_text<S: Serializer>(f: &Option<Fingerprint>, s: S) -> Result<S::Ok, S::Error> {
    f.map(|f| f.to_string()).serialize(s)
}

/// A fingerprint for standard output: on two lines in a terminal, to compare
/// by eye, else on one (section 4.2).
pub fn shown(fingerprint: &Fingerprint) -> String {
    if io::stdout().is_terminal() {
        fingerprint.on_two_lines()
    } else {
        fingerprint.to_string()
    }
}
