//! The restart policy: when the app starts an owned watcher again.
//!
//! One `Policy` per owned watcher. It is a pure state machine: the app
//! tells it what happened (a start, an exit, the owner's buttons, the
//! sleep flag, the end of the Windows session) and the time, and it says
//! what to do next. It starts nothing itself, and reads no clock, so the
//! tests run it on a fake clock.
//!
//! By exit code, for `restart: on-failure` (the default):
//!
//! | Exit | Action |
//! | --- | --- |
//! | 0 | Start again, not sooner than 30 s after the last start. A second 0 in a row within 60 s of its start is a failure. |
//! | 5 | `held elsewhere`; no retry |
//! | 7 | `asleep`; start again when `sleep/<name>` goes |
//! | 9 | Backoff |
//! | 11 | Backoff; stop if the `cq:` line says the turn ran in another conversation |
//! | 64, 70 | Stop; the detail shows the `cq:` line |
//! | Any other code, or none | Backoff. This covers 1 (ended by `--takeover` or Task Manager), 101 (a panic) and `0xC000013A` (Ctrl+Break not caught). |
//!
//! `restart: always` also retries 64 and 70 with backoff (a missing
//! `codex` during an update, a full disk). It never retries 5 or another
//! conversation: one would fight the other watcher for the name, the
//! other would start a new conversation on each try. `restart: never`
//! starts nothing after an exit; after 7 the row stays `asleep` until
//! `sleep/<name>` goes, then shows `stopped`.
//!
//! Backoff: 5 s, 30 s, 2 min, 10 min, then every 30 min. A run of 10 min
//! resets it. After 3 failures in a row the state is `failing`; retries go
//! on for 4 hours from then, then stop until **Restart now** (owner
//! decision Q5 (a)).
//!
//! When the Windows session ends (Q7 (a)), nothing starts again, and the
//! exits that follow are neither failures nor notices.

use std::time::{Duration, Instant};

use crate::check::Check;
use crate::config::{Restart, Watcher};

/// The wait before each retry, by the number of failures in a row; the
/// last step repeats.
pub const BACKOFF: [Duration; 5] = [
    Duration::from_secs(5),
    Duration::from_secs(30),
    Duration::from_secs(2 * 60),
    Duration::from_secs(10 * 60),
    Duration::from_secs(30 * 60),
];

/// A run at least this long resets the backoff.
pub const RESET_AFTER: Duration = Duration::from_secs(10 * 60);

/// Failures in a row that make a watcher `failing`.
pub const FAILING_AFTER: u32 = 3;

/// How long a `failing` watcher is retried (Q5 (a)).
pub const FAILING_FOR: Duration = Duration::from_secs(4 * 60 * 60);

/// After an exit 0, the next start waits until this long after the last
/// start.
pub const ZERO_FLOOR: Duration = Duration::from_secs(30);

/// An exit 0 sooner than this after its start is quick; a second quick 0
/// in a row is a failure.
pub const QUICK_ZERO: Duration = Duration::from_secs(60);

/// Windows' exit code for a process ended by Ctrl+C or Ctrl+Break that it
/// did not catch (`STATUS_CONTROL_C_EXIT`).
pub const CTRL_C_EXIT: i32 = 0xC000_013A_u32 as i32;

/// How a watcher ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Exit {
    /// The exit code, or `None` if the process had none.
    pub code: Option<i32>,
    /// The last line from the watcher that starts with `cq`, if any.
    pub line: Option<String>,
}

/// What an exit means, by the table in the module comment.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Class {
    /// 0: start again, with the 30 s floor.
    Clean,
    /// 5: another process holds the name.
    HeldElsewhere,
    /// 7: the name is asleep.
    Asleep,
    /// Retry with backoff.
    Failure,
    /// 64, 70: stop, unless `restart: always`.
    Error,
    /// 11 in another conversation: stop, whatever `restart` says.
    OtherConversation,
}

/// Sort an exit by the table in the module comment.
pub fn classify(exit: &Exit) -> Class {
    match exit.code {
        Some(0) => Class::Clean,
        Some(5) => Class::HeldElsewhere,
        Some(7) => Class::Asleep,
        Some(11) if exit.line.as_deref().is_some_and(other_conversation) => {
            Class::OtherConversation
        }
        Some(64 | 70) => Class::Error,
        _ => Class::Failure,
    }
}

/// Whether a `cq:` line says that an `agy` turn ran in another
/// conversation. `cq watch --to-agy` says "agy ran the turn in
/// conversation X, not Y"; the broker says "in another conversation".
fn other_conversation(line: &str) -> bool {
    line.contains("ran the turn in conversation") || line.contains("another conversation")
}

/// Why a watcher is stopped.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reason {
    /// Not started in this run.
    NotStarted,
    /// The owner pressed **Stop**.
    Owner,
    /// It exited, and `restart: never`.
    NoRestart,
    /// Exit 64 or 70, or 11 in another conversation: the detail shows the
    /// `cq:` line.
    Error,
    /// `failing` for 4 hours; waits for **Restart now**.
    GaveUp,
    /// The Windows session ended.
    SessionEnd,
}

/// The state of an owned watcher.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    Stopped(Reason),
    Running {
        since: Instant,
    },
    /// Waits to start again at `at`. Also the short wait after an exit 0.
    Backoff {
        at: Instant,
    },
    /// 3 or more failures in a row; the next retry is at `at`.
    Failing {
        at: Instant,
    },
    /// Waits for `sleep/<name>` to go.
    Asleep,
    /// Exit 5: another process holds the name. Only the owner starts it
    /// again.
    HeldElsewhere,
}

/// What the app does next.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    /// Start the watcher now. `takeover` is true only for the owner's
    /// **Take over**: an automatic start never takes over.
    Start {
        takeover: bool,
    },
    /// Start it at this time; ask again then.
    StartAt(Instant),
    /// Start it when `sleep/<name>` goes; ask again then.
    WaitForWake,
    None,
}

/// A change the owner hears about by a toast.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Notice {
    /// The third failure in a row.
    Failing,
    /// `failing` for 4 hours: no more retries.
    GaveUp,
    HeldElsewhere,
}

/// The result of an exit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Step {
    pub action: Action,
    pub notice: Option<Notice>,
}

/// The restart policy of one owned watcher.
#[derive(Debug, Clone)]
pub struct Policy {
    restart: Restart,
    state: State,
    /// When the last start happened.
    started: Option<Instant>,
    /// Failures in a row.
    failures: u32,
    /// When the watcher became `failing`.
    failing_since: Option<Instant>,
    /// The last exit was a quick 0.
    quick_zero: bool,
    /// **Stop** or **Restart now** was pressed while it ran: the next exit
    /// is the owner's.
    stopping: bool,
    /// **Restart now** was pressed while it ran: start again after the
    /// exit.
    restart_after_stop: bool,
    /// The Windows session is ending.
    ending: bool,
    last_exit: Option<Exit>,
}

impl Policy {
    pub fn new(restart: Restart) -> Policy {
        Policy {
            restart,
            state: State::Stopped(Reason::NotStarted),
            started: None,
            failures: 0,
            failing_since: None,
            quick_zero: false,
            stopping: false,
            restart_after_stop: false,
            ending: false,
            last_exit: None,
        }
    }

    pub fn state(&self) -> State {
        self.state
    }

    /// The last exit in this run, for the detail panel.
    pub fn last_exit(&self) -> Option<&Exit> {
        self.last_exit.as_ref()
    }

    /// Failures in a row.
    pub fn failures(&self) -> u32 {
        self.failures
    }

    /// Whether a process runs: the app started it and has not seen it
    /// exit.
    pub fn running(&self) -> bool {
        matches!(self.state, State::Running { .. })
    }

    /// The `restart` setting changed, for example after **Accept**.
    pub fn set_restart(&mut self, restart: Restart) {
        self.restart = restart;
    }

    /// The app started the watcher at `now`.
    pub fn started(&mut self, now: Instant) {
        self.state = State::Running { since: now };
        self.started = Some(now);
        self.stopping = false;
        self.restart_after_stop = false;
    }

    /// The owner's **Start**: start now, with the failures forgotten.
    /// Nothing if it runs or the session is ending.
    pub fn start(&mut self) -> Action {
        self.owner_start(false)
    }

    /// The owner's **Take over**: as **Start**, but this one start takes
    /// the name from another watcher.
    pub fn take_over(&mut self) -> Action {
        self.owner_start(true)
    }

    fn owner_start(&mut self, takeover: bool) -> Action {
        if self.running() || self.ending {
            return Action::None;
        }
        self.forget_failures();
        Action::Start { takeover }
    }

    /// The owner's **Restart now**. If it runs, the app stops it and the
    /// exit starts it again; else as **Start**.
    pub fn restart_now(&mut self) -> Action {
        if self.ending {
            return Action::None;
        }
        if self.running() {
            self.stopping = true;
            self.restart_after_stop = true;
            return Action::None;
        }
        self.start()
    }

    /// The owner's **Stop**. A pending start (backoff, `failing`, waiting
    /// for `sleep/<name>`) is cancelled at once. If it runs, the app stops
    /// it and the exit is `stopped`, with no restart.
    pub fn stop(&mut self) {
        if self.running() {
            self.stopping = true;
            self.restart_after_stop = false;
        } else {
            self.state = State::Stopped(Reason::Owner);
        }
    }

    /// The Windows session is ending (Q7 (a)): cancel pending starts, and
    /// start nothing again. The watchers' exits are not failures.
    pub fn session_ending(&mut self) {
        self.ending = true;
        if !self.running() {
            self.state = State::Stopped(Reason::SessionEnd);
        }
    }

    /// The watcher exited at `now`.
    pub fn exited(&mut self, exit: Exit, now: Instant) -> Step {
        let ran = self
            .started
            .map_or(Duration::ZERO, |start| now.saturating_duration_since(start));
        let class = classify(&exit);
        self.last_exit = Some(exit);
        let quiet = |state, action| {
            (
                state,
                Step {
                    action,
                    notice: None,
                },
            )
        };
        let (state, step) = if self.ending {
            quiet(State::Stopped(Reason::SessionEnd), Action::None)
        } else if self.stopping {
            if self.restart_after_stop {
                self.forget_failures();
                quiet(
                    State::Stopped(Reason::Owner),
                    Action::Start { takeover: false },
                )
            } else {
                quiet(State::Stopped(Reason::Owner), Action::None)
            }
        } else {
            if ran >= RESET_AFTER {
                self.forget_failures();
            }
            if class != Class::Clean || ran >= QUICK_ZERO {
                self.quick_zero = false;
            }
            self.after(class, now)
        };
        self.state = state;
        self.stopping = false;
        self.restart_after_stop = false;
        step
    }

    /// The next state and step after an exit of `class` that the owner
    /// did not ask for.
    fn after(&mut self, class: Class, now: Instant) -> (State, Step) {
        let step = |action, notice| Step { action, notice };
        let none = step(Action::None, None);
        match class {
            Class::HeldElsewhere => (
                State::HeldElsewhere,
                step(Action::None, Some(Notice::HeldElsewhere)),
            ),
            Class::Asleep => (State::Asleep, step(Action::WaitForWake, None)),
            _ if self.restart == Restart::Never => (State::Stopped(Reason::NoRestart), none),
            Class::OtherConversation => (State::Stopped(Reason::Error), none),
            Class::Error if self.restart != Restart::Always => {
                (State::Stopped(Reason::Error), none)
            }
            Class::Clean if !self.quick_zero => {
                // A quick 0 is remembered: the next one is a failure.
                self.quick_zero = self
                    .started
                    .is_some_and(|start| now.saturating_duration_since(start) < QUICK_ZERO);
                let at = self
                    .started
                    .map_or(now, |start| (start + ZERO_FLOOR).max(now));
                (State::Backoff { at }, step(start_at(at, now), None))
            }
            Class::Clean | Class::Error | Class::Failure => self.failed(now),
        }
    }

    /// Count a failure at `now` and plan the retry.
    fn failed(&mut self, now: Instant) -> (State, Step) {
        self.failures += 1;
        let wait = BACKOFF[(self.failures as usize - 1).min(BACKOFF.len() - 1)];
        let at = now + wait;
        if self.failures < FAILING_AFTER {
            return (
                State::Backoff { at },
                Step {
                    action: start_at(at, now),
                    notice: None,
                },
            );
        }
        let mut notice = None;
        let since = *self.failing_since.get_or_insert_with(|| {
            notice = Some(Notice::Failing);
            now
        });
        if at > since + FAILING_FOR {
            return (
                State::Stopped(Reason::GaveUp),
                Step {
                    action: Action::None,
                    notice: Some(Notice::GaveUp),
                },
            );
        }
        (
            State::Failing { at },
            Step {
                action: start_at(at, now),
                notice,
            },
        )
    }

    fn forget_failures(&mut self) {
        self.failures = 0;
        self.failing_since = None;
        self.quick_zero = false;
    }

    /// Ask what to do at `now`; `asleep` is whether `sleep/<name>` exists.
    /// The app asks on each scan, and when a time from `StartAt` comes.
    /// `Start` comes again on each call until the app reports `started`.
    pub fn tick(&mut self, now: Instant, asleep: bool) -> Action {
        if self.ending {
            return Action::None;
        }
        match self.state {
            State::Backoff { at } | State::Failing { at } => {
                if asleep {
                    // A start now would only exit 7.
                    self.state = State::Asleep;
                    Action::WaitForWake
                } else {
                    start_at(at, now)
                }
            }
            State::Asleep if asleep => Action::WaitForWake,
            State::Asleep if self.restart == Restart::Never => {
                self.state = State::Stopped(Reason::NoRestart);
                Action::None
            }
            State::Asleep => Action::Start { takeover: false },
            _ => Action::None,
        }
    }
}

/// `Start` if `at` has come, else `StartAt(at)`.
fn start_at(at: Instant, now: Instant) -> Action {
    if at <= now {
        Action::Start { takeover: false }
    } else {
        Action::StartAt(at)
    }
}

/// Whether `entry` may start now. It must be an entry of the parsed
/// accepted copy, exactly; `watchers.json` must still be that copy, or
/// leave the entry (and the `cq` path) as it is; and no process of it may
/// run, nor the session be ending. The file on disk never starts a
/// watcher: a changed entry waits for **Accept**.
pub fn may_start(entry: &Watcher, check: &Check, policy: &Policy) -> bool {
    if policy.running() || policy.ending {
        return false;
    }
    let in_copy = |config: &crate::config::Config| config.watchers.iter().any(|w| w == entry);
    match check {
        Check::NoConfig => false,
        Check::Accepted(config) => in_copy(config),
        Check::Changed(change) => match (&change.accepted, &change.current) {
            (Some(accepted), Some(current)) => {
                in_copy(accepted) && current.cq == accepted.cq && in_copy(current)
            }
            _ => false,
        },
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;
    use crate::check::Change;
    use crate::config::{Config, Mode};

    /// A fake clock: a fixed start, moved on by hand.
    struct Clock {
        base: Instant,
        offset: Duration,
    }

    impl Clock {
        fn new() -> Clock {
            Clock {
                base: Instant::now(),
                offset: Duration::ZERO,
            }
        }

        fn now(&self) -> Instant {
            self.base + self.offset
        }

        fn advance(&mut self, by: Duration) {
            self.offset += by;
        }

        /// `secs` from now.
        fn at(&self, secs: u64) -> Instant {
            self.now() + Duration::from_secs(secs)
        }
    }

    fn secs(n: u64) -> Duration {
        Duration::from_secs(n)
    }

    fn mins(n: u64) -> Duration {
        Duration::from_secs(n * 60)
    }

    fn code(code: i32) -> Exit {
        Exit {
            code: Some(code),
            line: None,
        }
    }

    fn with_line(code: i32, line: &str) -> Exit {
        Exit {
            code: Some(code),
            line: Some(line.to_owned()),
        }
    }

    const START: Action = Action::Start { takeover: false };

    /// A policy that the owner started at the clock's time.
    fn running(restart: Restart, c: &Clock) -> Policy {
        let mut p = Policy::new(restart);
        assert_eq!(p.start(), START);
        p.started(c.now());
        p
    }

    /// Run for `run`, then exit with `exit`.
    fn run_and_exit(p: &mut Policy, c: &mut Clock, run: Duration, exit: Exit) -> Step {
        c.advance(run);
        p.exited(exit, c.now())
    }

    /// The real stop line of `cq watch --to-agy` for another conversation
    /// (`src/agy.rs`, `failed`).
    const OTHER_CONVERSATION: &str = "cq: agy turn failed 1 time(s) in a row for conversation c1 (agy ran the turn in conversation c2, not c1); the Antigravity CLI conversation is not being woken";

    // The exit table, one test per row.

    #[test]
    fn the_exit_table() {
        assert_eq!(classify(&code(0)), Class::Clean);
        assert_eq!(classify(&code(5)), Class::HeldElsewhere);
        assert_eq!(classify(&code(7)), Class::Asleep);
        assert_eq!(classify(&code(9)), Class::Failure);
        assert_eq!(classify(&code(11)), Class::Failure);
        assert_eq!(
            classify(&with_line(
                11,
                "cq: agy turn failed 4 time(s) in a row (quota)"
            )),
            Class::Failure
        );
        assert_eq!(
            classify(&with_line(11, OTHER_CONVERSATION)),
            Class::OtherConversation
        );
        assert_eq!(
            classify(&with_line(11, "agy ran the turn in another conversation")),
            Class::OtherConversation
        );
        assert_eq!(classify(&code(64)), Class::Error);
        assert_eq!(classify(&code(70)), Class::Error);
        for other in [1, 2, 8, 10, 101, CTRL_C_EXIT, -1, 255] {
            assert_eq!(classify(&code(other)), Class::Failure, "exit {other}");
        }
        let killed = Exit {
            code: None,
            line: None,
        };
        assert_eq!(classify(&killed), Class::Failure);
        // Another conversation only counts with exit 11.
        assert_eq!(classify(&with_line(9, OTHER_CONVERSATION)), Class::Failure);
    }

    #[test]
    fn exit_0_after_a_long_run_starts_at_once() {
        let mut c = Clock::new();
        let mut p = running(Restart::OnFailure, &c);
        let step = run_and_exit(&mut p, &mut c, mins(5), code(0));
        assert_eq!(step.action, START);
        assert_eq!(step.notice, None);
        assert_eq!(p.failures(), 0);
        // And a second one, also long, is no failure.
        p.started(c.now());
        let step = run_and_exit(&mut p, &mut c, secs(90), code(0));
        assert_eq!(step.action, START);
        assert_eq!(p.failures(), 0);
    }

    #[test]
    fn exit_0_waits_for_30_s_after_the_start() {
        let mut c = Clock::new();
        let start = c.now();
        let mut p = running(Restart::OnFailure, &c);
        let step = run_and_exit(&mut p, &mut c, secs(10), code(0));
        let at = start + ZERO_FLOOR;
        assert_eq!(step.action, Action::StartAt(at));
        assert_eq!(p.state(), State::Backoff { at });
        assert_eq!(p.failures(), 0);
        c.advance(secs(19));
        assert_eq!(p.tick(c.now(), false), Action::StartAt(at));
        c.advance(secs(1));
        assert_eq!(p.tick(c.now(), false), START);
    }

    #[test]
    fn two_quick_exit_0s_are_a_failure() {
        let mut c = Clock::new();
        let mut p = running(Restart::OnFailure, &c);
        run_and_exit(&mut p, &mut c, secs(40), code(0));
        p.started(c.now());
        let step = run_and_exit(&mut p, &mut c, secs(59), code(0));
        assert_eq!(p.failures(), 1);
        assert_eq!(step.action, Action::StartAt(c.at(5)));
        // A third quick 0 is the second failure.
        p.started(c.now());
        let step = run_and_exit(&mut p, &mut c, secs(1), code(0));
        assert_eq!(p.failures(), 2);
        assert_eq!(step.action, Action::StartAt(c.at(30)));
    }

    #[test]
    fn a_quick_exit_0_after_a_long_one_is_no_failure() {
        let mut c = Clock::new();
        let mut p = running(Restart::OnFailure, &c);
        run_and_exit(&mut p, &mut c, secs(60), code(0));
        p.started(c.now());
        let step = run_and_exit(&mut p, &mut c, secs(31), code(0));
        assert_eq!(p.failures(), 0);
        assert_eq!(step.action, START);
        // Another exit between two quick 0s also breaks the pair.
        let mut p = running(Restart::OnFailure, &c);
        run_and_exit(&mut p, &mut c, secs(10), code(0));
        p.started(c.now());
        run_and_exit(&mut p, &mut c, secs(10), code(9));
        p.started(c.now());
        run_and_exit(&mut p, &mut c, secs(10), code(0));
        assert_eq!(p.failures(), 1, "only the exit 9");
    }

    #[test]
    fn exit_5_is_held_elsewhere_with_no_retry() {
        for restart in [Restart::Never, Restart::OnFailure, Restart::Always] {
            let mut c = Clock::new();
            let mut p = running(restart, &c);
            let step = run_and_exit(&mut p, &mut c, secs(1), code(5));
            assert_eq!(step.action, Action::None);
            assert_eq!(step.notice, Some(Notice::HeldElsewhere));
            assert_eq!(p.state(), State::HeldElsewhere);
            c.advance(mins(60));
            assert_eq!(p.tick(c.now(), false), Action::None);
            assert_eq!(p.failures(), 0);
        }
    }

    #[test]
    fn exit_7_waits_for_the_wake() {
        let mut c = Clock::new();
        let mut p = running(Restart::OnFailure, &c);
        let step = run_and_exit(&mut p, &mut c, secs(1), code(7));
        assert_eq!(step.action, Action::WaitForWake);
        assert_eq!(p.state(), State::Asleep);
        assert_eq!(p.failures(), 0, "sleep is no failure");
        c.advance(mins(600));
        assert_eq!(p.tick(c.now(), true), Action::WaitForWake);
        assert_eq!(p.tick(c.now(), false), START);
    }

    #[test]
    fn exit_9_backs_off() {
        let mut c = Clock::new();
        let mut p = running(Restart::OnFailure, &c);
        let step = run_and_exit(&mut p, &mut c, secs(20), code(9));
        assert_eq!(step.action, Action::StartAt(c.at(5)));
        assert_eq!(p.state(), State::Backoff { at: c.at(5) });
        assert_eq!(p.failures(), 1);
    }

    #[test]
    fn exit_11_backs_off_but_stops_on_another_conversation() {
        let mut c = Clock::new();
        let mut p = running(Restart::OnFailure, &c);
        let step = run_and_exit(
            &mut p,
            &mut c,
            secs(20),
            with_line(11, "cq: agy turn failed 4 time(s) in a row (quota)"),
        );
        assert_eq!(step.action, Action::StartAt(c.at(5)));
        for restart in [Restart::OnFailure, Restart::Always] {
            let mut p = running(restart, &c);
            let step = run_and_exit(&mut p, &mut c, secs(20), with_line(11, OTHER_CONVERSATION));
            assert_eq!(step.action, Action::None);
            assert_eq!(p.state(), State::Stopped(Reason::Error));
            assert_eq!(
                p.last_exit().unwrap().line.as_deref(),
                Some(OTHER_CONVERSATION)
            );
        }
    }

    #[test]
    fn exits_64_and_70_stop_and_keep_the_line() {
        for exit in [64, 70] {
            let mut c = Clock::new();
            let mut p = running(Restart::OnFailure, &c);
            let line = "cq: watch --to-codex: the Codex executable cannot be found";
            let step = run_and_exit(&mut p, &mut c, secs(1), with_line(exit, line));
            assert_eq!(
                step,
                Step {
                    action: Action::None,
                    notice: None
                }
            );
            assert_eq!(p.state(), State::Stopped(Reason::Error));
            assert_eq!(p.last_exit().unwrap().code, Some(exit));
            assert_eq!(p.last_exit().unwrap().line.as_deref(), Some(line));
            c.advance(mins(60));
            assert_eq!(p.tick(c.now(), false), Action::None);
        }
    }

    #[test]
    fn any_other_exit_backs_off() {
        for exit in [Some(1), Some(101), Some(CTRL_C_EXIT), Some(42), None] {
            let mut c = Clock::new();
            let mut p = running(Restart::OnFailure, &c);
            let step = run_and_exit(
                &mut p,
                &mut c,
                secs(20),
                Exit {
                    code: exit,
                    line: None,
                },
            );
            assert_eq!(step.action, Action::StartAt(c.at(5)), "exit {exit:?}");
            assert_eq!(p.failures(), 1);
        }
    }

    #[test]
    fn exit_1_after_a_takeover_by_another_program_then_5() {
        // Another program's `--takeover` ends this watcher with 1; the
        // retry finds the name held and exits 5.
        let mut c = Clock::new();
        let mut p = running(Restart::OnFailure, &c);
        let step = run_and_exit(&mut p, &mut c, mins(20), code(1));
        assert_eq!(step.action, Action::StartAt(c.at(5)));
        c.advance(secs(5));
        assert_eq!(p.tick(c.now(), false), START);
        p.started(c.now());
        let step = run_and_exit(&mut p, &mut c, secs(1), code(5));
        assert_eq!(step.notice, Some(Notice::HeldElsewhere));
        assert_eq!(p.state(), State::HeldElsewhere);
    }

    // Backoff.

    /// Fail with exit 9 after `run`, and start again when the retry is
    /// due. Returns the wait before the retry.
    fn fail_and_retry(p: &mut Policy, c: &mut Clock, run: Duration) -> Duration {
        c.advance(run);
        let failed_at = c.now();
        let step = p.exited(code(9), failed_at);
        let Action::StartAt(at) = step.action else {
            panic!("no retry: {step:?}");
        };
        c.advance(at - failed_at);
        assert_eq!(p.tick(c.now(), false), START);
        p.started(c.now());
        at - failed_at
    }

    #[test]
    fn backoff_steps() {
        let mut c = Clock::new();
        let mut p = running(Restart::OnFailure, &c);
        let waits: Vec<_> = (0..7)
            .map(|_| fail_and_retry(&mut p, &mut c, secs(1)))
            .collect();
        assert_eq!(
            waits,
            [
                secs(5),
                secs(30),
                mins(2),
                mins(10),
                mins(30),
                mins(30),
                mins(30)
            ]
        );
    }

    #[test]
    fn a_retry_is_not_started_early() {
        let mut c = Clock::new();
        let mut p = running(Restart::OnFailure, &c);
        let step = run_and_exit(&mut p, &mut c, secs(1), code(9));
        let at = c.at(5);
        assert_eq!(step.action, Action::StartAt(at));
        c.advance(secs(4));
        assert_eq!(p.tick(c.now(), false), Action::StartAt(at));
        c.advance(secs(1));
        assert_eq!(p.tick(c.now(), false), START);
        // Again until the app reports the start.
        assert_eq!(p.tick(c.now(), false), START);
        p.started(c.now());
        assert_eq!(p.tick(c.now(), false), Action::None);
    }

    #[test]
    fn ten_minutes_running_resets_the_backoff() {
        let mut c = Clock::new();
        let mut p = running(Restart::OnFailure, &c);
        fail_and_retry(&mut p, &mut c, secs(1));
        fail_and_retry(&mut p, &mut c, secs(1));
        assert_eq!(p.failures(), 2);
        // Just under 10 min: no reset.
        assert_eq!(fail_and_retry(&mut p, &mut c, mins(10) - secs(1)), mins(2));
        assert_eq!(p.failures(), 3);
        // 10 min: this exit is the first failure again.
        assert_eq!(fail_and_retry(&mut p, &mut c, mins(10)), secs(5));
        assert_eq!(p.failures(), 1);
        assert!(matches!(p.state(), State::Running { .. }));
    }

    #[test]
    fn three_failures_in_a_row_are_failing_with_one_notice() {
        let mut c = Clock::new();
        let mut p = running(Restart::OnFailure, &c);
        let a = run_and_exit(&mut p, &mut c, secs(1), code(9));
        assert_eq!(a.notice, None);
        p.started(c.now());
        let b = run_and_exit(&mut p, &mut c, secs(1), code(9));
        assert_eq!(b.notice, None);
        assert!(matches!(p.state(), State::Backoff { .. }));
        p.started(c.now());
        let third = run_and_exit(&mut p, &mut c, secs(1), code(9));
        assert_eq!(third.notice, Some(Notice::Failing));
        assert_eq!(p.state(), State::Failing { at: c.at(120) });
        assert_eq!(third.action, Action::StartAt(c.at(120)));
        p.started(c.now());
        let fourth = run_and_exit(&mut p, &mut c, secs(1), code(9));
        assert_eq!(fourth.notice, None, "one notice per failing spell");
        assert_eq!(p.state(), State::Failing { at: c.at(600) });
    }

    #[test]
    fn failing_retries_for_4_hours_then_gives_up() {
        let mut c = Clock::new();
        let mut p = running(Restart::OnFailure, &c);
        fail_and_retry(&mut p, &mut c, secs(1));
        fail_and_retry(&mut p, &mut c, secs(1));
        // The third failure starts the 4 hours.
        c.advance(secs(1));
        let since = c.now();
        let step = p.exited(code(9), since);
        assert_eq!(step.notice, Some(Notice::Failing));
        let mut retries = 0;
        let mut notices = Vec::new();
        while let Action::StartAt(at) = p.state_action(&c) {
            assert!(at <= since + FAILING_FOR);
            c.advance(at - c.now());
            assert_eq!(p.tick(c.now(), false), START);
            p.started(c.now());
            retries += 1;
            let step = run_and_exit(&mut p, &mut c, Duration::ZERO, code(9));
            notices.extend(step.notice);
        }
        assert_eq!(notices, [Notice::GaveUp], "one notice, at the end");
        // Retries at 2, 12, 42, 72, ... 222 min: 9 retries in 4 hours.
        assert_eq!(retries, 9);
        assert_eq!(p.state(), State::Stopped(Reason::GaveUp));
        c.advance(mins(600));
        assert_eq!(p.tick(c.now(), false), Action::None);
        // **Restart now** starts it again, with the failures forgotten.
        assert_eq!(p.restart_now(), START);
        p.started(c.now());
        assert_eq!(p.failures(), 0);
        let step = run_and_exit(&mut p, &mut c, secs(1), code(9));
        assert_eq!(step.action, Action::StartAt(c.at(5)));
    }

    impl Policy {
        /// The pending start, as `tick` would see it before its time.
        fn state_action(&self, c: &Clock) -> Action {
            match self.state {
                State::Backoff { at } | State::Failing { at } if at > c.now() => {
                    Action::StartAt(at)
                }
                _ => Action::None,
            }
        }
    }

    // The restart setting.

    #[test]
    fn restart_never_starts_nothing_after_an_exit() {
        for exit in [0, 9, 11, 64, 70, 1, 101] {
            let mut c = Clock::new();
            let mut p = running(Restart::Never, &c);
            let step = run_and_exit(&mut p, &mut c, mins(20), code(exit));
            assert_eq!(step.action, Action::None, "exit {exit}");
            assert_eq!(p.state(), State::Stopped(Reason::NoRestart));
            c.advance(mins(60));
            assert_eq!(p.tick(c.now(), false), Action::None);
        }
        // Exit 7 shows asleep, then stopped when the sleep goes.
        let mut c = Clock::new();
        let mut p = running(Restart::Never, &c);
        run_and_exit(&mut p, &mut c, secs(1), code(7));
        assert_eq!(p.state(), State::Asleep);
        assert_eq!(p.tick(c.now(), true), Action::WaitForWake);
        assert_eq!(p.tick(c.now(), false), Action::None);
        assert_eq!(p.state(), State::Stopped(Reason::NoRestart));
        // The owner can still start it.
        assert_eq!(p.start(), START);
    }

    #[test]
    fn restart_always_retries_64_and_70_but_not_5() {
        for exit in [64, 70] {
            let mut c = Clock::new();
            let mut p = running(Restart::Always, &c);
            let step = run_and_exit(&mut p, &mut c, secs(1), code(exit));
            assert_eq!(step.action, Action::StartAt(c.at(5)), "exit {exit}");
            assert_eq!(p.failures(), 1);
        }
        let mut c = Clock::new();
        let mut p = running(Restart::Always, &c);
        run_and_exit(&mut p, &mut c, secs(1), code(5));
        assert_eq!(p.state(), State::HeldElsewhere);
        // Exit 0 and the others as with on-failure.
        let mut p = running(Restart::Always, &c);
        assert_eq!(run_and_exit(&mut p, &mut c, mins(2), code(0)).action, START);
    }

    // The owner's buttons and the session.

    #[test]
    fn stop_while_running_is_stopped_with_no_restart() {
        for exit in [0, 1, 9, CTRL_C_EXIT] {
            let mut c = Clock::new();
            let mut p = running(Restart::Always, &c);
            p.stop();
            assert!(p.running(), "runs until it exits");
            let step = run_and_exit(&mut p, &mut c, secs(5), code(exit));
            assert_eq!(
                step,
                Step {
                    action: Action::None,
                    notice: None
                }
            );
            assert_eq!(p.state(), State::Stopped(Reason::Owner));
            assert_eq!(p.failures(), 0);
        }
    }

    #[test]
    fn stop_during_backoff_cancels_the_start() {
        let mut c = Clock::new();
        let mut p = running(Restart::OnFailure, &c);
        run_and_exit(&mut p, &mut c, secs(1), code(9));
        p.stop();
        assert_eq!(p.state(), State::Stopped(Reason::Owner));
        c.advance(mins(60));
        assert_eq!(p.tick(c.now(), false), Action::None);
        // Also while failing.
        let mut p = running(Restart::OnFailure, &c);
        for _ in 0..3 {
            run_and_exit(&mut p, &mut c, secs(1), code(9));
            p.started(c.now());
        }
        run_and_exit(&mut p, &mut c, secs(1), code(9));
        assert!(matches!(p.state(), State::Failing { .. }));
        p.stop();
        c.advance(mins(60));
        assert_eq!(p.tick(c.now(), false), Action::None);
        assert_eq!(p.state(), State::Stopped(Reason::Owner));
    }

    #[test]
    fn stop_while_asleep_cancels_the_wake() {
        let mut c = Clock::new();
        let mut p = running(Restart::OnFailure, &c);
        run_and_exit(&mut p, &mut c, secs(1), code(7));
        p.stop();
        assert_eq!(p.state(), State::Stopped(Reason::Owner));
        assert_eq!(p.tick(c.now(), false), Action::None);
    }

    #[test]
    fn a_due_retry_waits_while_the_name_is_asleep() {
        let mut c = Clock::new();
        let mut p = running(Restart::OnFailure, &c);
        run_and_exit(&mut p, &mut c, secs(1), code(9));
        c.advance(secs(5));
        assert_eq!(p.tick(c.now(), true), Action::WaitForWake);
        assert_eq!(p.state(), State::Asleep);
        assert_eq!(p.tick(c.now(), false), START);
    }

    #[test]
    fn restart_now_while_running_starts_after_the_exit() {
        let mut c = Clock::new();
        let mut p = running(Restart::OnFailure, &c);
        run_and_exit(&mut p, &mut c, secs(1), code(9));
        p.started(c.now());
        assert_eq!(p.restart_now(), Action::None, "the app stops it first");
        let step = run_and_exit(&mut p, &mut c, secs(5), code(CTRL_C_EXIT));
        assert_eq!(
            step,
            Step {
                action: START,
                notice: None
            }
        );
        assert_eq!(p.failures(), 0);
    }

    #[test]
    fn start_is_refused_while_running() {
        let c = Clock::new();
        let mut p = running(Restart::OnFailure, &c);
        assert_eq!(p.start(), Action::None);
        assert_eq!(p.take_over(), Action::None);
    }

    #[test]
    fn takeover_applies_to_one_start_only() {
        let mut c = Clock::new();
        let mut p = running(Restart::OnFailure, &c);
        run_and_exit(&mut p, &mut c, secs(1), code(5));
        assert_eq!(p.state(), State::HeldElsewhere);
        assert_eq!(p.take_over(), Action::Start { takeover: true });
        p.started(c.now());
        // The next exit's retry, and the start after it, never take over.
        let step = run_and_exit(&mut p, &mut c, secs(1), code(9));
        assert_eq!(step.action, Action::StartAt(c.at(5)));
        c.advance(secs(5));
        assert_eq!(p.tick(c.now(), false), START);
        p.started(c.now());
        assert_eq!(run_and_exit(&mut p, &mut c, mins(2), code(0)).action, START);
        p.started(c.now());
        run_and_exit(&mut p, &mut c, secs(1), code(7));
        assert_eq!(p.tick(c.now(), false), START);
        p.started(c.now());
        assert_eq!(p.restart_now(), Action::None);
        assert_eq!(run_and_exit(&mut p, &mut c, secs(1), code(0)).action, START);
    }

    #[test]
    fn session_end_cancels_starts_and_counts_no_exit() {
        // A running watcher: its exit is no failure and no notice.
        for exit in [1, 9, 5, 0, CTRL_C_EXIT] {
            let mut c = Clock::new();
            let mut p = running(Restart::Always, &c);
            fail_and_retry(&mut p, &mut c, secs(1));
            fail_and_retry(&mut p, &mut c, secs(1));
            p.session_ending();
            let step = run_and_exit(&mut p, &mut c, secs(1), code(exit));
            assert_eq!(
                step,
                Step {
                    action: Action::None,
                    notice: None
                },
                "exit {exit}"
            );
            assert_eq!(p.state(), State::Stopped(Reason::SessionEnd));
            assert_eq!(p.failures(), 2, "exit {exit} was counted");
        }
        // A pending start is cancelled.
        let mut c = Clock::new();
        let mut p = running(Restart::OnFailure, &c);
        run_and_exit(&mut p, &mut c, secs(1), code(9));
        p.session_ending();
        assert_eq!(p.state(), State::Stopped(Reason::SessionEnd));
        c.advance(mins(60));
        assert_eq!(p.tick(c.now(), false), Action::None);
        // Also a wait for the wake, and the owner's buttons.
        let mut p = running(Restart::OnFailure, &c);
        run_and_exit(&mut p, &mut c, secs(1), code(7));
        p.session_ending();
        assert_eq!(p.tick(c.now(), false), Action::None);
        assert_eq!(p.start(), Action::None);
        assert_eq!(p.take_over(), Action::None);
        assert_eq!(p.restart_now(), Action::None);
    }

    // may_start.

    fn watcher(name: &str) -> Watcher {
        Watcher {
            name: name.into(),
            mode: Mode::Codex,
            id: "THREAD".into(),
            bin: PathBuf::from("C:/bin/codex.exe"),
            prompt: None,
            codex_resume: false,
            autostart: true,
            restart: Restart::OnFailure,
            cwd: PathBuf::from("C:/app"),
        }
    }

    fn config(watchers: Vec<Watcher>) -> Config {
        Config {
            cq: PathBuf::from("C:/bin/cq.exe"),
            watchers,
        }
    }

    fn changed(accepted: Option<Config>, current: Option<Config>) -> Check {
        Check::Changed(Change {
            hash: Some("h".into()),
            first_run: accepted.is_none(),
            accepted,
            current,
            error: None,
            lines: Vec::new(),
        })
    }

    #[test]
    fn may_start_an_entry_of_the_accepted_copy() {
        let a = watcher("a");
        let p = Policy::new(Restart::OnFailure);
        assert!(may_start(&a, &Check::Accepted(config(vec![a.clone()])), &p));
        assert!(!may_start(&a, &Check::NoConfig, &p));
        // Not in the copy, or not exactly as in the copy.
        assert!(!may_start(
            &a,
            &Check::Accepted(config(vec![watcher("b")])),
            &p
        ));
        let mut edited = a.clone();
        edited.bin = PathBuf::from("C:/elsewhere/codex.exe");
        assert!(!may_start(
            &edited,
            &Check::Accepted(config(vec![a.clone()])),
            &p
        ));
    }

    #[test]
    fn may_start_while_a_change_waits_only_if_the_entry_is_unchanged() {
        let a = watcher("a");
        let b = watcher("b");
        let p = Policy::new(Restart::OnFailure);
        let accepted = config(vec![a.clone(), b.clone()]);
        // Unchanged: the change is to another entry.
        let mut b2 = b.clone();
        b2.id = "OTHER".into();
        let check = changed(
            Some(accepted.clone()),
            Some(config(vec![a.clone(), b2.clone()])),
        );
        assert!(may_start(&a, &check, &p));
        // Changed: neither the old entry nor the new one starts.
        assert!(!may_start(&b, &check, &p));
        assert!(!may_start(&b2, &check, &p));
        // Removed from watchers.json.
        let check = changed(Some(accepted.clone()), Some(config(vec![b.clone()])));
        assert!(!may_start(&a, &check, &p));
        // A new `cq` path changes every entry.
        let mut moved = config(vec![a.clone(), b.clone()]);
        moved.cq = PathBuf::from("C:/new/cq.exe");
        assert!(!may_start(
            &a,
            &changed(Some(accepted.clone()), Some(moved)),
            &p
        ));
        // watchers.json gone, or failing the config check.
        assert!(!may_start(&a, &changed(Some(accepted), None), &p));
        // No accepted copy yet: nothing starts from the file.
        let check = changed(None, Some(config(vec![a.clone()])));
        assert!(!may_start(&a, &check, &p));
    }

    #[test]
    fn may_start_follows_the_state() {
        let mut c = Clock::new();
        let a = watcher("a");
        let check = Check::Accepted(config(vec![a.clone()]));
        let mut p = running(Restart::OnFailure, &c);
        assert!(!may_start(&a, &check, &p), "it runs");
        run_and_exit(&mut p, &mut c, secs(1), code(9));
        assert!(may_start(&a, &check, &p), "in backoff");
        p.session_ending();
        assert!(!may_start(&a, &check, &p), "session ending");
    }
}
