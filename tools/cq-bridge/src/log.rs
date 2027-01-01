//! `bridge/bridge.log` (`docs/BRIDGE.md`, section 15.1), with the append and
//! the rotation of `watch-exits.log`. One line for each event, without
//! message text, raw input or unchecked text of the other side.

use std::io::{self, Write};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use cq::bridge::Bridge;
use cq::exitlog;
use cq::message::event_text;
use cq::timefmt::{self, rfc3339};

use crate::net;

/// The longest problem in a line, in characters. A failed write names two
/// paths and says what to do.
const PROBLEM_MAX: usize = 1000;

/// The log of the running bridge. Each of its threads writes in it.
#[derive(Clone)]
pub struct LogFile(Arc<Inner>);

struct Inner {
    path: PathBuf,
    /// The last line could not be written, and the screen says so.
    is_failing: AtomicBool,
}

impl LogFile {
    pub fn of(bridge: &Bridge) -> Self {
        Self(Arc::new(Inner {
            path: bridge.log(),
            is_failing: AtomicBool::new(false),
        }))
    }

    /// Append `event` with the time. It waits half a second at most, and a
    /// line that cannot be written is lost: the bridge goes on without it.
    pub fn line(&self, event: &str) {
        let line = format!("{} {event}", rfc3339(timefmt::now()));
        let result = exitlog::append(&self.0.path, &line);
        let was_failing = self.0.is_failing.swap(result.is_err(), Ordering::Relaxed);
        if let Err(e) = result
            && !was_failing
        {
            let path = self.0.path.display();
            let _ = writeln!(io::stderr(), "cq-bridge: could not write {path}: {e}");
        }
    }

    /// The same with the text of an error, in quotes.
    pub fn problem(&self, event: &str, problem: &str) {
        let problem = event_text(problem, PROBLEM_MAX);
        self.line(&format!("{event} problem={problem}"));
    }
}

impl net::Log for LogFile {
    fn log(&self, event: &net::Event) {
        self.line(&event.to_string());
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use cq::root::Root;

    use super::*;
    use crate::net::{Event, Log};

    fn log() -> (tempfile::TempDir, Bridge, LogFile) {
        let dir = tempfile::tempdir().unwrap();
        let bridge = Bridge::of(&Root::at(dir.path().to_owned()));
        fs::create_dir(bridge.dir()).unwrap();
        let log = LogFile::of(&bridge);
        (dir, bridge, log)
    }

    #[test]
    fn a_line_has_the_time_and_the_event() {
        let (_dir, bridge, log) = log();
        log.log(&Event::NoThread("dialler"));
        log.problem("state failed", "line 1\nline \"2\"");
        let text = fs::read_to_string(bridge.log()).unwrap();
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 2, "{text}");
        let (time, event) = lines[0].split_once(' ').unwrap();
        assert!(timefmt::parse_rfc3339_z(time).is_some(), "{time}");
        assert_eq!(event, "no thread part=dialler");
        let (_, event) = lines[1].split_once(' ').unwrap();
        assert!(
            event.starts_with("state failed problem=\"line 1"),
            "{event}"
        );
    }

    #[test]
    fn a_full_log_becomes_the_old_one() {
        let (_dir, bridge, log) = log();
        let full = "x".repeat(exitlog::MAX_BYTES as usize + 1);
        fs::write(bridge.log(), &full).unwrap();
        log.line("first");
        log.line("second");
        let old = fs::read_to_string(exitlog::old_path(&bridge.log())).unwrap();
        assert!(old == full);
        let now = fs::read_to_string(bridge.log()).unwrap();
        assert_eq!(now.lines().count(), 2, "{now}");
    }

    /// The bridge goes on, and writes again when it can.
    #[test]
    fn a_log_that_cannot_be_written_loses_lines_and_nothing_else() {
        let (_dir, bridge, log) = log();
        fs::create_dir(bridge.log()).unwrap();
        log.line("lost");
        assert!(log.0.is_failing.load(Ordering::Relaxed));
        fs::remove_dir(bridge.log()).unwrap();
        log.line("there");
        assert!(!log.0.is_failing.load(Ordering::Relaxed));
        let text = fs::read_to_string(bridge.log()).unwrap();
        assert!(
            text.ends_with(" there\n") && !text.contains("lost"),
            "{text}"
        );
    }
}
