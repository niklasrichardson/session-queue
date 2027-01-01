//! `cq`: a file-based message queue for Claude Code sessions.
//!
//! One binary with subcommands `init`, `send`, `watch`, `dispatch`, `claim`,
//! `done`, `list`, `requeue`, `leave`, `members`, `sleep`, `wake`, `status`, `doctor`, `lock`, `remote`, `session-start`, `turn-end` and `idle-alert`. The library holds all queue logic so the integration tests can
//! check the message validator directly.

#[cfg(all(feature = "faults", not(debug_assertions)))]
compile_error!("the feature `faults` is only for tests: it must not be in a release build");

pub mod agy;
pub mod ask;
pub mod bridge;
pub mod broker;
pub mod check;
pub mod claim;
pub mod codex;
pub mod config;
pub mod dispatch;
pub mod doctor;
pub mod done;
pub mod error;
pub mod exchange;
pub mod exitlog;
#[cfg(any(test, feature = "faults"))]
pub mod faults;
pub mod fsutil;
pub mod idle;
pub mod inbox;
pub mod job;
pub mod list;
pub mod lock;
pub mod members;
pub mod message;
pub mod names;
pub mod outbox;
pub mod overdue;
pub mod pause;
pub mod platform;
pub mod private;
pub mod record;
pub mod remote;
pub mod requeue;
pub mod root;
pub mod send;
#[cfg(any(windows, target_os = "macos"))]
pub mod session;
pub mod settings_dir;
pub mod sleep;
pub mod timefmt;
pub mod wake;
pub mod watch;

pub use error::{CqError, Result};
pub use root::Root;
