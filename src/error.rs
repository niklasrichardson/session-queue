//! Error type and exit codes.

use std::fmt;

/// Process exit codes. `cq --help` and docs/COMMANDS.md list the same values.
pub mod exit {
    /// Success.
    pub const OK: i32 = 0;
    /// `cq claim`: the message is no longer in the inbox (another claim won,
    /// or the event was a duplicate). The session ignores it.
    pub const GONE: i32 = 1;
    /// A rename still failed after 3 retries over 1 second.
    pub const RENAME_FAILED: i32 = 2;
    /// `cq claim`: the message is invalid and went to the dead letter queue.
    pub const INVALID: i32 = 3;
    /// `cq done`: the message is finished, but the reply was not sent.
    pub const REPLY_NOT_SENT: i32 = 4;
    /// A queue rule refused the request (name, size, hop limit, pair,
    /// recipient or sender limit, `PAUSE`, a hold of a remote computer,
    /// missing parent, watcher already running, sleeping another name without
    /// being a coordinator, a name reserved for the bridge, bridge files in
    /// another format, a remote session that is not registered or has no
    /// rule, a full outbox). `cq remote lift`, `settle` and `clean`: also
    /// without a terminal, for a wrong answer, or when something changed
    /// meanwhile. `clean`: also for an active computer while a bridge runs.
    pub const REFUSED: i32 = 5;
    /// `cq done`: the message is not claimed by this session. `cq requeue`:
    /// the message is not in this session's `rejected/`. `cq remote`: the
    /// computer, the session or the transfer is not known.
    pub const NOT_FOUND: i32 = 6;
    /// `cq watch`: the name is asleep (see `sleep`). The session
    /// does not re-arm. `cq status`: the name is asleep.
    pub const ASLEEP: i32 = 7;
    /// `cq watch --to-inbox`: the session's inbox could not be reached
    /// after every retry. The session has probably ended.
    pub const INBOX_GONE: i32 = 8;
    /// `cq watch --to-codex`: `codex queue` failed after every retry, so
    /// the Codex chat is not being woken.
    pub const CODEX_QUEUE_FAILED: i32 = 9;
    /// `cq status`: no watcher or dispatcher runs for the name, and it is
    /// not asleep.
    pub const NOT_RUNNING: i32 = 10;
    /// `cq watch --to-agy`: the `agy` turn failed after every retry, or ran
    /// in another conversation, so the conversation is not being woken.
    pub const AGY_TURN_FAILED: i32 = 11;
    /// `cq doctor`: at least one check has the status FAIL.
    pub const CHECK_FAILED: i32 = 12;
    /// `cq lock take` and `status`: another name holds the lock. `cq lock
    /// release`: the lock is not held, or not by this name. `cq lock break`:
    /// the lock is not held.
    pub const LOCK_HELD: i32 = 1;
    /// `cq lock wait`: the lock is still held at `--max`.
    pub const LOCK_WAIT_TIMEOUT: i32 = 2;
    /// Bad command-line arguments or bad JSON input.
    pub const USAGE: i32 = 64;
    /// Any other error (I/O, `CQ_ROOT` missing).
    pub const ERROR: i32 = 70;
}

#[derive(Debug)]
pub struct CqError {
    pub code: i32,
    pub message: String,
}

pub type Result<T> = std::result::Result<T, CqError>;

impl CqError {
    pub fn new(code: i32, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }

    pub fn refused(message: impl Into<String>) -> Self {
        Self::new(exit::REFUSED, message)
    }

    pub fn usage(message: impl Into<String>) -> Self {
        Self::new(exit::USAGE, message)
    }

    pub fn error(message: impl Into<String>) -> Self {
        Self::new(exit::ERROR, message)
    }

    /// An I/O error with the action and path that failed.
    pub fn io(context: impl fmt::Display, err: std::io::Error) -> Self {
        Self::new(exit::ERROR, format!("{context}: {err}"))
    }
}

impl fmt::Display for CqError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for CqError {}
