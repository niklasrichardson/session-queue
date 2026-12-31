//! The `cq status` rule: whether a name's watcher runs, is stopped or is
//! asleep, and the one line `cq status` prints for it. `cq` and the
//! tray app share it, so both call a watcher the same thing. cq-top does not
//! use it yet.
//!
//! It only reads: the pid file, heartbeat and watcher record (see
//! `watch::Liveness`), the members record, the sleep flag and the lock
//! files. It never opens a watcher's lock file, so it cannot stop a watcher
//! that is starting.

use crate::error::exit;
use crate::message::{EVENT_SUBJECT_MAX, event_text};
use crate::root::Root;
use crate::watch::Liveness;
use crate::{lock, members, record, sleep};

/// A name's state. Asleep wins over running: a sleeping name's watcher is
/// about to stop, and the session must not start one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    Running,
    Stopped,
    Asleep,
}

impl State {
    /// The first word of the line.
    pub fn as_str(self) -> &'static str {
        match self {
            State::Running => "running",
            State::Stopped => "stopped",
            State::Asleep => "asleep",
        }
    }

    /// The `cq status` exit code for the state.
    pub fn exit_code(self) -> i32 {
        match self {
            State::Running => exit::OK,
            State::Stopped => exit::NOT_RUNNING,
            State::Asleep => exit::ASLEEP,
        }
    }
}

/// What `cq status` found for one name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Status {
    pub state: State,
    /// Why the watcher does not count as running, or `None` when it does.
    /// An asleep name can have a running watcher.
    pub why: Option<String>,
    /// The line `cq status` prints, without its newline.
    pub line: String,
}

/// Read `name`'s state from `root`. The name must already be valid.
///
/// The `stale-target` tag compares the watcher's inbox with the caller's
/// own (from the environment), and only when the caller is this name's
/// session.
pub fn read(root: &Root, name: &str) -> Status {
    read_live(root, name).0
}

/// As `read`, and the files the state was read from, so that a reader
/// that shows the heartbeat, process ID or version (the tray app) does not
/// read them a second time, and sees the same values as the line.
pub fn read_live(root: &Root, name: &str) -> (Status, Liveness) {
    let live = Liveness::read(root, name);
    let why = live.why_stopped();
    let mut facts = String::new();
    if let Some(why) = &why {
        facts.push_str(&format!(" why={}", event_text(why, EVENT_SUBJECT_MAX)));
    }
    if let Some(pid) = live.pid {
        facts.push_str(&format!(" pid={pid}"));
    }
    if let Some(age) = live.beat_age() {
        facts.push_str(&format!(" heartbeat={age}s"));
    }
    let known_mode = members::mode_of_name(root, name);
    let mode = known_mode.map_or("unknown", members::Mode::as_str);
    // What the watcher recorded about itself; only for a pid file.
    let mut tags = String::new();
    if live.pid_file {
        let version = live.version();
        tags.push_str(&format!(" version={}", version.unwrap_or("unknown")));
        if record::is_outdated(version) {
            tags.push_str(" outdated");
        }
        let target = live.record.as_ref().and_then(|r| r.target.as_ref());
        // The caller's inbox is only comparable when the caller is this
        // name's session: its session key is recorded for this name (as
        // `cq session-start` finds it, also after /clear). Any other caller,
        // such as a coordinator checking a worker, has its own inbox, which
        // never matches.
        let own_session = members::session_key()
            .and_then(|k| members::name_for(root, &k))
            .is_some_and(|n| n == name);
        if known_mode == Some(members::Mode::Inbox)
            && own_session
            && let Some(here) = record::Target::from_env()
            && target != Some(&here)
        {
            tags.push_str(" stale-target");
        }
    }
    let held = lock::held_by(root, name);
    if !held.is_empty() {
        tags.push_str(&format!(" locks={}", held.join(",")));
    }
    let (state, line) = match sleep::read(root, name) {
        Some(rec) => {
            let watcher = if why.is_none() { "running" } else { "stopped" };
            (
                State::Asleep,
                format!(
                    "asleep name={name} {} watcher={watcher}{facts} mode={mode}{tags}",
                    rec.describe()
                ),
            )
        }
        None if why.is_none() => (
            State::Running,
            format!("running name={name}{facts} mode={mode}{tags}"),
        ),
        None => (
            State::Stopped,
            format!("stopped name={name}{facts} mode={mode}{tags}"),
        ),
    };
    (Status { state, why, line }, live)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn root() -> (tempfile::TempDir, Root) {
        let dir = tempfile::tempdir().unwrap();
        let root = Root::at(dir.path().to_path_buf());
        root.init().unwrap();
        (dir, root)
    }

    #[test]
    fn exit_codes_are_those_of_cq_status() {
        assert_eq!(State::Running.exit_code(), 0);
        assert_eq!(State::Stopped.exit_code(), 10);
        assert_eq!(State::Asleep.exit_code(), 7);
    }

    #[test]
    fn a_name_with_no_files_is_stopped() {
        let (_dir, root) = root();
        let s = read(&root, "w1");
        assert_eq!(s.state, State::Stopped);
        assert_eq!(s.why.as_deref(), Some("no pid file"));
        assert_eq!(s.line, "stopped name=w1 why=\"no pid file\" mode=unknown");
    }

    #[test]
    fn asleep_wins_over_stopped() {
        let (_dir, root) = root();
        sleep::sleep(&root, "w1", "w1", None).unwrap();
        let s = read(&root, "w1");
        assert_eq!(s.state, State::Asleep);
        assert!(s.line.starts_with("asleep name=w1 "), "{}", s.line);
        assert!(s.line.contains(" watcher=stopped why="), "{}", s.line);
    }
}
