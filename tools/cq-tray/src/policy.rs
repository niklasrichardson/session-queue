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
//! exits that follow are neither failures nor notices. A cancelled
//! shutdown makes those watchers due again.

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

/// After exit 7, if no scan saw `sleep/<name>`, the watcher starts again
/// no sooner than this after the exit.
pub const WAKE_FLOOR: Duration = Duration::from_secs(5);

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
/// conversation, as `cq watch --to-agy` prints it: "... (agy ran the turn
/// in conversation X, not Y) ...".
fn other_conversation(line: &str) -> bool {
    line.contains("(agy ran the turn in conversation ")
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
    /// The policy handed out `Start`; the app reports `started` or
    /// `start_failed`. No second `Start` comes until then.
    Starting,
    Running {
        since: Instant,
    },
    /// The owner pressed **Stop** or **Restart now**; the process runs
    /// until it exits.
    Stopping {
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
    /// Waits for `sleep/<name>` to go. `resume_at` is the retry that was
    /// pending when the sleep began, if any: it is kept, with the failures.
    Asleep {
        resume_at: Option<Instant>,
        /// When the wait began.
        since: Instant,
        /// A scan after `since` saw `sleep/<name>`.
        seen: bool,
    },
    /// Exit 5: another process holds the name. Only the owner starts it
    /// again.
    HeldElsewhere,
}

/// What the app does next.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    /// Start the watcher now, then report `started` or `start_failed`.
    /// `takeover` is true only for the owner's **Take over**: an automatic
    /// start never takes over.
    Start {
        takeover: bool,
    },
    /// Ask `tick` again at this time, which may be now.
    StartAt(Instant),
    /// Ask `tick` again on the next scan: it waits for `sleep/<name>` to
    /// go.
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

/// The result of an exit or a failed start.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Step {
    pub action: Action,
    pub notice: Option<Notice>,
}

impl Step {
    const NONE: Step = Step {
        action: Action::None,
        notice: None,
    };
}

/// The restart policy of one owned watcher.
///
/// Only `tick` and the owner's buttons hand out `Start`. Before the app
/// asks either, it checks `may_start`; when it gets `Start`, it reports
/// `started` or `start_failed`.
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
    /// Time paused since then: asleep, or the PC suspended. It does not
    /// count toward `FAILING_FOR`: a long pause must not make the next
    /// failure give up.
    paused_for: Duration,
    /// When the sleep began that the end of the session cut short, so a
    /// cancelled shutdown still counts it as paused.
    asleep_at_end: Option<Instant>,
    /// The last exit was a quick 0.
    quick_zero: bool,
    /// **Restart now** was pressed while it ran: start again after the
    /// exit.
    restart_after_stop: bool,
    /// **Stop** was pressed while `Starting`: stop the process once it
    /// starts.
    stop_on_start: bool,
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
            paused_for: Duration::ZERO,
            asleep_at_end: None,
            quick_zero: false,
            restart_after_stop: false,
            stop_on_start: false,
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

    /// When the watcher became `failing`, until the failures are
    /// forgotten (a run of `RESET_AFTER`, however it ended, or the owner's
    /// start). It stays
    /// set while the watcher starts, runs, sleeps or waits out a sign-out
    /// in between, so it names one failing spell (the toasts, S12).
    pub fn failing_since(&self) -> Option<Instant> {
        self.failing_since
    }

    /// Whether a process runs: the app started it and has not seen it
    /// exit.
    pub fn running(&self) -> bool {
        matches!(self.state, State::Running { .. } | State::Stopping { .. })
    }

    /// Whether the owner's **Stop** runs: it stops, or stops once started,
    /// and is not started again (not **Restart now**).
    pub fn owner_stopping(&self) -> bool {
        match self.state {
            State::Stopping { .. } => !self.restart_after_stop,
            State::Starting => self.stop_on_start,
            _ => false,
        }
    }

    /// Whether a process runs, or a start is under way.
    fn busy(&self) -> bool {
        self.running() || self.state == State::Starting
    }

    /// The `restart` setting changed, for example after **Accept**. To
    /// `never`, it cancels a pending retry.
    pub fn set_restart(&mut self, restart: Restart) {
        self.restart = restart;
        if restart == Restart::Never {
            match &mut self.state {
                State::Backoff { .. } | State::Failing { .. } => {
                    self.state = State::Stopped(Reason::NoRestart);
                }
                State::Asleep { resume_at, .. } => *resume_at = None,
                _ => {}
            }
        }
    }

    /// The app started the watcher at `now`. True if the owner pressed
    /// **Stop** while it started: the app stops it at once.
    pub fn started(&mut self, now: Instant) -> bool {
        self.started = Some(now);
        self.restart_after_stop = false;
        let stop = std::mem::take(&mut self.stop_on_start);
        self.state = if stop {
            State::Stopping { since: now }
        } else {
            State::Running { since: now }
        };
        stop
    }

    /// The app could not start the watcher (the spawn failed). This counts
    /// as a failure, with no reset, unless the owner pressed **Stop**
    /// meanwhile or the session is ending.
    pub fn start_failed(&mut self, now: Instant) -> Step {
        if self.state != State::Starting {
            return Step::NONE;
        }
        let (state, step) = if std::mem::take(&mut self.stop_on_start) {
            (State::Stopped(Reason::Owner), Step::NONE)
        } else if self.ending {
            (State::Stopped(Reason::SessionEnd), Step::NONE)
        } else if self.restart == Restart::Never {
            (State::Stopped(Reason::NoRestart), Step::NONE)
        } else {
            self.failed(now, None)
        };
        self.state = state;
        step
    }

    /// The owner's **Start**: start now, with the failures forgotten.
    /// Nothing if it runs or starts, or the session is ending.
    pub fn start(&mut self) -> Action {
        self.owner_start(false)
    }

    /// The owner's **Take over**: as **Start**, but this one start takes
    /// the name from another watcher.
    pub fn take_over(&mut self) -> Action {
        self.owner_start(true)
    }

    fn owner_start(&mut self, takeover: bool) -> Action {
        if self.busy() || self.ending {
            return Action::None;
        }
        self.forget_failures();
        self.state = State::Starting;
        Action::Start { takeover }
    }

    /// The owner's **Restart now**. If it runs, the app stops it and the
    /// exit starts it again; else as **Start**.
    pub fn restart_now(&mut self, now: Instant) -> Action {
        if self.ending || self.state == State::Starting {
            return Action::None;
        }
        if self.running() {
            self.stopping(now);
            self.restart_after_stop = true;
            return Action::None;
        }
        self.start()
    }

    /// The owner's **Stop**. A pending start (backoff, `failing`, waiting
    /// for `sleep/<name>`) is cancelled at once. If it runs, or starts, the
    /// app stops it and the exit is `stopped`, with no restart.
    pub fn stop(&mut self, now: Instant) {
        self.restart_after_stop = false;
        match self.state {
            State::Starting => self.stop_on_start = true,
            State::Running { .. } | State::Stopping { .. } => self.stopping(now),
            _ => self.state = State::Stopped(Reason::Owner),
        }
    }

    fn stopping(&mut self, now: Instant) {
        if let State::Running { .. } = self.state {
            self.state = State::Stopping { since: now };
        }
    }

    /// The Windows session is ending (Q7 (a)): call it on `WM_ENDSESSION`
    /// with `wParam` TRUE. It cancels pending starts, and nothing starts
    /// again until `session_resumed`. The watchers' exits are not failures.
    pub fn session_ending(&mut self) {
        self.ending = true;
        if let State::Asleep { since, .. } = self.state {
            self.asleep_at_end = Some(since);
        }
        if matches!(
            self.state,
            State::Backoff { .. } | State::Failing { .. } | State::Asleep { .. }
        ) {
            self.state = State::Stopped(Reason::SessionEnd);
        }
    }

    /// The session did not end after all (a cancelled shutdown). Each
    /// watcher that the end stopped is due a start at `now`, with its
    /// failures kept and none added.
    pub fn session_resumed(&mut self, now: Instant) {
        self.ending = false;
        if let Some(since) = self.asleep_at_end.take() {
            self.pause(now.saturating_duration_since(since));
        }
        if self.state == State::Stopped(Reason::SessionEnd) {
            self.state = self.pending(now);
        }
    }

    /// The PC was suspended for `gap` (the app saw the clock jump): the
    /// part of it that `Instant` counted (see `model::Suspends`). It is a
    /// pause, as a sleep is: it does not count toward `FAILING_FOR`. A
    /// sleep already counts all its time, the suspend in it too.
    pub fn suspended(&mut self, gap: Duration) {
        if matches!(self.state, State::Asleep { .. }) || self.asleep_at_end.is_some() {
            return;
        }
        self.pause(gap);
    }

    /// Add `gap` to the time paused in a failing spell. Outside a spell
    /// there is nothing to pause.
    fn pause(&mut self, gap: Duration) {
        if self.failing_since.is_some() {
            self.paused_for += gap;
        }
    }

    /// The watcher exited at `now`.
    pub fn exited(&mut self, exit: Exit, now: Instant) -> Step {
        let ran = self
            .started
            .map_or(Duration::ZERO, |start| now.saturating_duration_since(start));
        let class = classify(&exit);
        self.last_exit = Some(exit);
        // A long run forgets the failures, however it ended: also by the
        // owner's **Stop** or the end of the session.
        if ran >= RESET_AFTER {
            self.forget_failures();
        }
        let stopping = matches!(self.state, State::Stopping { .. });
        // The owner's **Stop** wins over the end of the session: a
        // cancelled shutdown must not start it again.
        let (state, step) = if stopping && !self.restart_after_stop {
            (State::Stopped(Reason::Owner), Step::NONE)
        } else if self.ending {
            (State::Stopped(Reason::SessionEnd), Step::NONE)
        } else if stopping {
            // **Restart now**: start again at once.
            self.forget_failures();
            (
                State::Backoff { at: now },
                Step {
                    action: Action::StartAt(now),
                    notice: None,
                },
            )
        } else {
            if class != Class::Clean || ran >= QUICK_ZERO {
                self.quick_zero = false;
            }
            self.after(class, now)
        };
        self.state = state;
        self.restart_after_stop = false;
        step
    }

    /// The next state and step after an exit of `class` that the owner
    /// did not ask for.
    fn after(&mut self, class: Class, now: Instant) -> (State, Step) {
        let floor = self.started.map(|start| start + ZERO_FLOOR);
        match class {
            Class::HeldElsewhere => (
                State::HeldElsewhere,
                Step {
                    action: Action::None,
                    notice: Some(Notice::HeldElsewhere),
                },
            ),
            Class::Asleep => (
                State::Asleep {
                    resume_at: None,
                    since: now,
                    seen: false,
                },
                Step {
                    action: Action::WaitForWake,
                    notice: None,
                },
            ),
            _ if self.restart == Restart::Never => (State::Stopped(Reason::NoRestart), Step::NONE),
            Class::OtherConversation => (State::Stopped(Reason::Error), Step::NONE),
            Class::Error if self.restart != Restart::Always => {
                (State::Stopped(Reason::Error), Step::NONE)
            }
            Class::Clean if !self.quick_zero => {
                // A quick 0 is remembered: the next one is a failure.
                self.quick_zero = self
                    .started
                    .is_some_and(|start| now.saturating_duration_since(start) < QUICK_ZERO);
                let at = floor.map_or(now, |floor| floor.max(now));
                (
                    State::Backoff { at },
                    Step {
                        action: Action::StartAt(at),
                        notice: None,
                    },
                )
            }
            Class::Clean => self.failed(now, floor),
            Class::Error | Class::Failure => self.failed(now, None),
        }
    }

    /// Count a failure at `now` and plan the retry, not before `floor`.
    fn failed(&mut self, now: Instant, floor: Option<Instant>) -> (State, Step) {
        self.failures += 1;
        let wait = BACKOFF[(self.failures as usize - 1).min(BACKOFF.len() - 1)];
        let at = floor.map_or(now + wait, |floor| floor.max(now + wait));
        let mut notice = None;
        if self.failures >= FAILING_AFTER {
            let since = *self.failing_since.get_or_insert_with(|| {
                notice = Some(Notice::Failing);
                now
            });
            if at > since + FAILING_FOR + self.paused_for {
                return (
                    State::Stopped(Reason::GaveUp),
                    Step {
                        action: Action::None,
                        notice: Some(Notice::GaveUp),
                    },
                );
            }
        }
        (
            self.pending(at),
            Step {
                action: Action::StartAt(at),
                notice,
            },
        )
    }

    /// A pending start at `at`: `failing` or backoff, by the failures.
    fn pending(&self, at: Instant) -> State {
        if self.failing_since.is_some() {
            State::Failing { at }
        } else {
            State::Backoff { at }
        }
    }

    fn forget_failures(&mut self) {
        self.failures = 0;
        self.failing_since = None;
        self.paused_for = Duration::ZERO;
        self.quick_zero = false;
    }

    /// Ask what to do at `now`; `asleep` is whether `sleep/<name>` exists,
    /// as read by this scan. The app asks on each scan, and when a time
    /// from `StartAt` comes. After exit 7, the watcher starts again only
    /// once a scan after the exit saw `sleep/<name>` and a later one sees
    /// it gone, or `WAKE_FLOOR` after the exit if no scan saw it.
    pub fn tick(&mut self, now: Instant, asleep: bool) -> Action {
        if self.ending {
            return Action::None;
        }
        match self.state {
            State::Backoff { at } | State::Failing { at } => {
                if asleep {
                    // A start now would only exit 7.
                    self.state = State::Asleep {
                        resume_at: Some(at),
                        since: now,
                        seen: true,
                    };
                    Action::WaitForWake
                } else {
                    self.start_at(at, now)
                }
            }
            State::Asleep {
                resume_at,
                since,
                seen,
            } => {
                if asleep {
                    if now > since {
                        self.state = State::Asleep {
                            resume_at,
                            since,
                            seen: true,
                        };
                    }
                    return Action::WaitForWake;
                }
                if !seen && now < since + WAKE_FLOOR {
                    return Action::WaitForWake;
                }
                // The failures are kept over a sleep, but its time is not
                // spent failing.
                self.pause(now.saturating_duration_since(since));
                match resume_at {
                    Some(at) => {
                        self.state = self.pending(at);
                        self.start_at(at, now)
                    }
                    None if self.restart == Restart::Never => {
                        self.state = State::Stopped(Reason::NoRestart);
                        Action::None
                    }
                    None => {
                        self.state = State::Starting;
                        Action::Start { takeover: false }
                    }
                }
            }
            _ => Action::None,
        }
    }

    /// `Start` if `at` has come (the state becomes `Starting`), else
    /// `StartAt(at)`.
    fn start_at(&mut self, at: Instant, now: Instant) -> Action {
        if at <= now {
            self.state = State::Starting;
            Action::Start { takeover: false }
        } else {
            Action::StartAt(at)
        }
    }
}

/// Whether `entry` may start now, by the config. It must be an entry of
/// the parsed accepted copy, exactly. If `watchers.json` differs and
/// passes the config check, it must leave the entry and the `cq` path as
/// they are: a changed or removed entry waits for **Accept**. If
/// `watchers.json` is gone or fails the check (a half-saved edit), the
/// accepted entries may still start, since nothing unreviewed runs. No
/// process of it may run, nor the session be ending.
///
/// It does not check the rest of the state, such as a backoff time: an
/// automatic start also needs `Action::Start` from `Policy::tick`. The app
/// checks this first, then asks the policy.
pub fn may_start(entry: &Watcher, check: &Check, policy: &Policy) -> bool {
    !policy.running() && !policy.ending && config_allows(entry, check)
}

/// The config part of `may_start`: whether `check` lets `entry` start,
/// whatever its state. A running entry that this refuses must not be
/// restarted: the stop would work, the start would not.
pub fn config_allows(entry: &Watcher, check: &Check) -> bool {
    let in_copy = |config: &crate::config::Config| config.watchers.iter().any(|w| w == entry);
    match check {
        Check::NoConfig => false,
        Check::Accepted(config) => in_copy(config),
        Check::Changed(change) => match (&change.accepted, &change.current) {
            (Some(accepted), Some(current)) => {
                in_copy(accepted) && current.cq == accepted.cq && in_copy(current)
            }
            (Some(accepted), None) => in_copy(accepted),
            (None, _) => false,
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
        assert!(!p.started(c.now()));
        p
    }

    /// Run for `run`, then exit with `exit`.
    fn run_and_exit(p: &mut Policy, c: &mut Clock, run: Duration, exit: Exit) -> Step {
        c.advance(run);
        p.exited(exit, c.now())
    }

    /// Wait for the pending start, take it and report it started.
    /// Returns the wait.
    fn retry(p: &mut Policy, c: &mut Clock) -> Duration {
        let (State::Backoff { at } | State::Failing { at }) = p.state() else {
            panic!("no retry pending: {:?}", p.state());
        };
        let wait = at.saturating_duration_since(c.now());
        c.advance(wait);
        assert_eq!(p.tick(c.now(), false), START);
        assert_eq!(p.state(), State::Starting);
        assert!(!p.started(c.now()));
        wait
    }

    /// Wait for the pending start, take it, and report that it failed.
    fn retry_failed(p: &mut Policy, c: &mut Clock) -> Step {
        let (State::Backoff { at } | State::Failing { at }) = p.state() else {
            panic!("no retry pending: {:?}", p.state());
        };
        c.advance(at.saturating_duration_since(c.now()));
        assert_eq!(p.tick(c.now(), false), START);
        p.start_failed(c.now())
    }

    /// Fail with exit 9 after `run`, and start again when the retry is
    /// due. Returns the wait before the retry.
    fn fail_and_retry(p: &mut Policy, c: &mut Clock, run: Duration) -> Duration {
        let step = run_and_exit(p, c, run, code(9));
        assert!(matches!(step.action, Action::StartAt(_)), "{step:?}");
        retry(p, c)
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
        // Only cq's own wording counts.
        assert_eq!(
            classify(&with_line(11, "agy ran the turn in another conversation")),
            Class::Failure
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
        assert_eq!(step.action, Action::StartAt(c.now()));
        assert_eq!(step.notice, None);
        assert_eq!(p.failures(), 0);
        assert_eq!(retry(&mut p, &mut c), Duration::ZERO);
        // And a second one, also long, is no failure.
        let step = run_and_exit(&mut p, &mut c, secs(90), code(0));
        assert_eq!(step.action, Action::StartAt(c.now()));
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
        retry(&mut p, &mut c);
        let step = run_and_exit(&mut p, &mut c, secs(59), code(0));
        assert_eq!(p.failures(), 1);
        assert_eq!(step.action, Action::StartAt(c.at(5)));
        // A third quick 0 is the second failure.
        retry(&mut p, &mut c);
        let step = run_and_exit(&mut p, &mut c, secs(31), code(0));
        assert_eq!(p.failures(), 2);
        assert_eq!(step.action, Action::StartAt(c.at(30)));
    }

    #[test]
    fn a_quick_0_failure_keeps_the_30_s_floor() {
        // The backoff after a quick 0 is 5 s, but the floor is 30 s after
        // the start.
        let mut c = Clock::new();
        let mut p = running(Restart::OnFailure, &c);
        run_and_exit(&mut p, &mut c, secs(1), code(0));
        retry(&mut p, &mut c);
        let start = c.now();
        let step = run_and_exit(&mut p, &mut c, secs(2), code(0));
        assert_eq!(p.failures(), 1);
        assert_eq!(step.action, Action::StartAt(start + ZERO_FLOOR));
    }

    #[test]
    fn a_quick_exit_0_after_a_long_one_is_no_failure() {
        let mut c = Clock::new();
        let mut p = running(Restart::OnFailure, &c);
        run_and_exit(&mut p, &mut c, secs(60), code(0));
        retry(&mut p, &mut c);
        let step = run_and_exit(&mut p, &mut c, secs(31), code(0));
        assert_eq!(p.failures(), 0);
        assert_eq!(step.action, Action::StartAt(c.now()));
        // Another exit between two quick 0s also breaks the pair.
        let mut p = running(Restart::OnFailure, &c);
        run_and_exit(&mut p, &mut c, secs(10), code(0));
        retry(&mut p, &mut c);
        run_and_exit(&mut p, &mut c, secs(10), code(9));
        retry(&mut p, &mut c);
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
        assert!(matches!(p.state(), State::Asleep { .. }));
        assert_eq!(p.failures(), 0, "sleep is no failure");
        c.advance(secs(2));
        assert_eq!(p.tick(c.now(), true), Action::WaitForWake);
        c.advance(mins(600));
        assert_eq!(p.tick(c.now(), true), Action::WaitForWake);
        assert_eq!(p.tick(c.now(), false), START);
        assert_eq!(p.state(), State::Starting);
    }

    #[test]
    fn exit_7_needs_the_flag_seen_or_the_floor() {
        // A scan at the exit's own time that reads no flag (a read from
        // before the sleep) does not start it.
        let mut c = Clock::new();
        let mut p = running(Restart::OnFailure, &c);
        run_and_exit(&mut p, &mut c, secs(1), code(7));
        assert_eq!(p.tick(c.now(), false), Action::WaitForWake);
        // Nor does a flag read at the exit's own time count as seen.
        assert_eq!(p.tick(c.now(), true), Action::WaitForWake);
        assert_eq!(p.tick(c.now(), false), Action::WaitForWake);
        c.advance(WAKE_FLOOR - Duration::from_millis(1));
        assert_eq!(p.tick(c.now(), false), Action::WaitForWake);
        // With no scan that saw the flag, the floor ends the wait (a quick
        // `cq wake`).
        c.advance(Duration::from_millis(1));
        assert_eq!(p.tick(c.now(), false), START);
        // A scan after the exit that saw the flag ends the wait as soon as
        // the flag goes.
        let mut p = running(Restart::OnFailure, &c);
        run_and_exit(&mut p, &mut c, secs(1), code(7));
        c.advance(Duration::from_millis(1));
        assert_eq!(p.tick(c.now(), true), Action::WaitForWake);
        c.advance(Duration::from_millis(1));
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
            assert_eq!(step, Step::NONE);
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
            assert_eq!(step, Step::NONE);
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
        retry(&mut p, &mut c);
        let step = run_and_exit(&mut p, &mut c, secs(1), code(5));
        assert_eq!(step.notice, Some(Notice::HeldElsewhere));
        assert_eq!(p.state(), State::HeldElsewhere);
    }

    // Backoff.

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
    fn a_retry_is_not_started_early_nor_twice() {
        let mut c = Clock::new();
        let mut p = running(Restart::OnFailure, &c);
        let step = run_and_exit(&mut p, &mut c, secs(1), code(9));
        let at = c.at(5);
        assert_eq!(step.action, Action::StartAt(at));
        c.advance(secs(4));
        assert_eq!(p.tick(c.now(), false), Action::StartAt(at));
        c.advance(secs(1));
        assert_eq!(p.tick(c.now(), false), START);
        // No second Start until the app reports the start.
        assert_eq!(p.state(), State::Starting);
        assert_eq!(p.tick(c.now(), false), Action::None);
        assert_eq!(p.start(), Action::None);
        assert_eq!(p.take_over(), Action::None);
        assert_eq!(p.restart_now(c.now()), Action::None);
        assert!(!p.started(c.now()));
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
        assert_eq!(run_and_exit(&mut p, &mut c, secs(1), code(9)).notice, None);
        retry(&mut p, &mut c);
        assert_eq!(run_and_exit(&mut p, &mut c, secs(1), code(9)).notice, None);
        assert!(matches!(p.state(), State::Backoff { .. }));
        retry(&mut p, &mut c);
        let third = run_and_exit(&mut p, &mut c, secs(1), code(9));
        assert_eq!(third.notice, Some(Notice::Failing));
        assert_eq!(p.state(), State::Failing { at: c.at(120) });
        assert_eq!(third.action, Action::StartAt(c.at(120)));
        retry(&mut p, &mut c);
        let fourth = run_and_exit(&mut p, &mut c, secs(1), code(9));
        assert_eq!(fourth.notice, None, "one notice per failing spell");
        assert_eq!(p.state(), State::Failing { at: c.at(600) });
    }

    /// Fail 3 times in a row: `failing`, with a retry pending.
    fn make_failing(p: &mut Policy, c: &mut Clock) {
        for _ in 0..2 {
            fail_and_retry(p, c, secs(1));
        }
        run_and_exit(p, c, secs(1), code(9));
        assert!(matches!(p.state(), State::Failing { .. }));
    }

    #[test]
    fn a_long_run_ended_by_the_session_forgets_the_failures() {
        // Scenario A: failing, then a 3-day run, then a cancelled shutdown.
        let mut c = Clock::new();
        let mut p = running(Restart::OnFailure, &c);
        make_failing(&mut p, &mut c);
        retry(&mut p, &mut c);
        p.session_ending();
        run_and_exit(&mut p, &mut c, mins(3 * 24 * 60), code(CTRL_C_EXIT));
        assert_eq!(p.state(), State::Stopped(Reason::SessionEnd));
        assert_eq!(p.failing_since(), None);
        p.session_resumed(c.now());
        assert!(matches!(p.state(), State::Backoff { .. }), "not failing");
        // A quick failure after it is the first of a new count.
        retry(&mut p, &mut c);
        let step = run_and_exit(&mut p, &mut c, secs(1), code(9));
        assert!(matches!(step.action, Action::StartAt(_)), "no give-up");
        assert_eq!(p.failures(), 1);
    }

    #[test]
    fn a_long_run_stopped_by_the_owner_forgets_the_failures() {
        let mut c = Clock::new();
        let mut p = running(Restart::OnFailure, &c);
        make_failing(&mut p, &mut c);
        retry(&mut p, &mut c);
        p.stop(c.now());
        run_and_exit(&mut p, &mut c, RESET_AFTER, code(CTRL_C_EXIT));
        assert_eq!(p.state(), State::Stopped(Reason::Owner));
        assert_eq!(p.failing_since(), None);
        assert_eq!(p.failures(), 0);
    }

    #[test]
    fn time_asleep_does_not_count_toward_giving_up() {
        // Scenario B: failing, asleep for 5 hours, then one more failure.
        let mut c = Clock::new();
        let mut p = running(Restart::OnFailure, &c);
        make_failing(&mut p, &mut c);
        let since = p.failing_since();
        c.advance(secs(1));
        assert_eq!(p.tick(c.now(), true), Action::WaitForWake);
        c.advance(mins(5 * 60));
        assert_eq!(p.tick(c.now(), false), START);
        assert_eq!(p.failures(), 3, "the failures are kept over a sleep");
        assert!(!p.started(c.now()));
        let step = run_and_exit(&mut p, &mut c, secs(1), code(9));
        assert!(matches!(p.state(), State::Failing { .. }), "{step:?}");
        assert_eq!(step.notice, None, "the same failing spell");
        assert_eq!(p.failing_since(), since);
        // It still gives up after 4 hours of failing awake.
        let mut retries = 0;
        while let State::Failing { .. } = p.state() {
            retry(&mut p, &mut c);
            run_and_exit(&mut p, &mut c, secs(1), code(9));
            retries += 1;
        }
        assert_eq!(p.state(), State::Stopped(Reason::GaveUp));
        assert!(retries >= 7, "retried for about 4 hours: {retries}");
        let since = since.unwrap();
        assert!(c.now() <= since + FAILING_FOR + mins(5 * 60));
    }

    /// The longest wait between two retries. A failure gives up when the
    /// next retry would come after `FAILING_FOR`, so up to this much
    /// before it.
    const LAST_WAIT: Duration = BACKOFF[BACKOFF.len() - 1];

    /// Sleep for `d` while a retry is pending, then wake and start.
    fn sleep(p: &mut Policy, c: &mut Clock, d: Duration) {
        assert!(matches!(
            p.state(),
            State::Backoff { .. } | State::Failing { .. }
        ));
        assert_eq!(p.tick(c.now(), true), Action::WaitForWake);
        c.advance(d);
        assert_eq!(p.tick(c.now(), false), START);
        assert!(!p.started(c.now()));
    }

    /// Retry and fail until the policy gives up. Returns the time spent
    /// failing awake: from `failing_since`, less `slept`.
    fn fail_until_given_up(p: &mut Policy, c: &mut Clock, slept: Duration) -> Duration {
        let since = p.failing_since().unwrap();
        while let State::Failing { .. } = p.state() {
            retry(p, c);
            run_and_exit(p, c, secs(1), code(9));
        }
        assert_eq!(p.state(), State::Stopped(Reason::GaveUp));
        c.now() - since - slept
    }

    /// The time awake that a give-up takes: about `FAILING_FOR`.
    fn about_failing_for(awake: Duration) -> bool {
        awake > FAILING_FOR - LAST_WAIT && awake <= FAILING_FOR
    }

    #[test]
    fn a_new_spell_does_not_keep_the_last_spells_sleep() {
        let mut c = Clock::new();
        let mut p = running(Restart::OnFailure, &c);
        make_failing(&mut p, &mut c);
        sleep(&mut p, &mut c, mins(5 * 60));
        // A 10-minute run forgets the failures and the sleep.
        run_and_exit(&mut p, &mut c, RESET_AFTER, code(9));
        assert_eq!(p.failing_since(), None);
        retry(&mut p, &mut c);
        make_failing(&mut p, &mut c);
        let awake = fail_until_given_up(&mut p, &mut c, Duration::ZERO);
        assert!(about_failing_for(awake), "{awake:?}");
    }

    #[test]
    fn several_sleeps_in_a_spell_all_count() {
        let mut c = Clock::new();
        let mut p = running(Restart::OnFailure, &c);
        make_failing(&mut p, &mut c);
        // Fail awake for about 1.5 hours, so only both sleeps together
        // keep the next failure from giving up.
        while c.now() < p.failing_since().unwrap() + mins(90) {
            retry(&mut p, &mut c);
            run_and_exit(&mut p, &mut c, secs(1), code(9));
        }
        sleep(&mut p, &mut c, mins(3 * 60));
        run_and_exit(&mut p, &mut c, secs(1), code(9));
        sleep(&mut p, &mut c, mins(3 * 60));
        let step = run_and_exit(&mut p, &mut c, secs(1), code(9));
        assert!(matches!(p.state(), State::Failing { .. }), "{step:?}");
        let awake = fail_until_given_up(&mut p, &mut c, mins(6 * 60));
        assert!(about_failing_for(awake), "{awake:?}");
    }

    #[test]
    fn a_sleep_before_the_spell_does_not_count() {
        let mut c = Clock::new();
        let mut p = running(Restart::OnFailure, &c);
        fail_and_retry(&mut p, &mut c, secs(1));
        run_and_exit(&mut p, &mut c, secs(1), code(9));
        assert_eq!(p.failures(), 2);
        assert_eq!(p.failing_since(), None);
        sleep(&mut p, &mut c, mins(5 * 60));
        run_and_exit(&mut p, &mut c, secs(1), code(9));
        assert!(matches!(p.state(), State::Failing { .. }));
        let awake = fail_until_given_up(&mut p, &mut c, Duration::ZERO);
        assert!(about_failing_for(awake), "not 9 hours: {awake:?}");
    }

    #[test]
    fn a_sleep_from_exit_7_in_a_spell_does_not_count() {
        let mut c = Clock::new();
        let mut p = running(Restart::OnFailure, &c);
        make_failing(&mut p, &mut c);
        retry(&mut p, &mut c);
        let step = run_and_exit(&mut p, &mut c, secs(1), code(7));
        assert_eq!(step.action, Action::WaitForWake);
        assert!(matches!(
            p.state(),
            State::Asleep {
                resume_at: None,
                ..
            }
        ));
        c.advance(secs(1));
        assert_eq!(p.tick(c.now(), true), Action::WaitForWake);
        c.advance(mins(5 * 60));
        assert_eq!(p.tick(c.now(), false), START);
        assert!(!p.started(c.now()));
        let step = run_and_exit(&mut p, &mut c, secs(1), code(9));
        assert!(matches!(p.state(), State::Failing { .. }), "{step:?}");
        let awake = fail_until_given_up(&mut p, &mut c, mins(5 * 60) + secs(1));
        assert!(about_failing_for(awake), "{awake:?}");
    }

    #[test]
    fn a_sleep_cut_short_by_a_cancelled_shutdown_still_counts() {
        // Failing, asleep 5 hours, a cancelled shutdown, and a wake 10
        // minutes later: the retry fails and does not give up.
        let mut c = Clock::new();
        let mut p = running(Restart::OnFailure, &c);
        make_failing(&mut p, &mut c);
        assert_eq!(p.tick(c.now(), true), Action::WaitForWake);
        c.advance(mins(5 * 60));
        p.session_ending();
        assert_eq!(p.state(), State::Stopped(Reason::SessionEnd));
        c.advance(mins(10));
        p.session_resumed(c.now());
        let step = retry_failed(&mut p, &mut c);
        assert!(matches!(p.state(), State::Failing { .. }), "{step:?}");
        let awake = fail_until_given_up(&mut p, &mut c, mins(5 * 60 + 10));
        assert!(about_failing_for(awake), "{awake:?}");
    }

    #[test]
    fn a_suspend_in_a_sleep_cut_short_by_a_shutdown_counts_once() {
        let mut c = Clock::new();
        let mut p = running(Restart::OnFailure, &c);
        make_failing(&mut p, &mut c);
        assert_eq!(p.tick(c.now(), true), Action::WaitForWake);
        c.advance(mins(60));
        p.session_ending();
        // The PC is suspended for 5 hours before the shutdown is
        // cancelled: the sleep's span counts it already.
        c.advance(mins(5 * 60));
        p.suspended(mins(5 * 60));
        p.session_resumed(c.now());
        let step = retry_failed(&mut p, &mut c);
        assert!(matches!(p.state(), State::Failing { .. }), "{step:?}");
        let awake = fail_until_given_up(&mut p, &mut c, mins(6 * 60));
        assert!(about_failing_for(awake), "{awake:?}");
    }

    #[test]
    fn a_suspend_in_a_spell_does_not_count() {
        let mut c = Clock::new();
        let mut p = running(Restart::OnFailure, &c);
        make_failing(&mut p, &mut c);
        // The PC is suspended for 5 hours while the retry waits.
        c.advance(mins(5 * 60));
        p.suspended(mins(5 * 60));
        retry(&mut p, &mut c);
        let step = run_and_exit(&mut p, &mut c, secs(1), code(9));
        assert!(matches!(p.state(), State::Failing { .. }), "{step:?}");
        let awake = fail_until_given_up(&mut p, &mut c, mins(5 * 60));
        assert!(about_failing_for(awake), "{awake:?}");
    }

    #[test]
    fn a_suspend_counts_only_in_a_spell_and_not_twice() {
        let mut c = Clock::new();
        // Outside a spell it is nothing.
        let mut p = running(Restart::OnFailure, &c);
        p.suspended(mins(5 * 60));
        make_failing(&mut p, &mut c);
        let awake = fail_until_given_up(&mut p, &mut c, Duration::ZERO);
        assert!(about_failing_for(awake), "{awake:?}");
        // In a sleep, the sleep counts it already.
        let mut p = running(Restart::OnFailure, &c);
        make_failing(&mut p, &mut c);
        assert_eq!(p.tick(c.now(), true), Action::WaitForWake);
        c.advance(mins(5 * 60));
        p.suspended(mins(5 * 60));
        assert_eq!(p.tick(c.now(), false), START);
        assert!(!p.started(c.now()));
        run_and_exit(&mut p, &mut c, secs(1), code(9));
        let awake = fail_until_given_up(&mut p, &mut c, mins(5 * 60));
        assert!(about_failing_for(awake), "{awake:?}");
    }

    #[test]
    fn failing_since_lasts_until_the_failures_are_forgotten() {
        let mut c = Clock::new();
        let mut p = running(Restart::OnFailure, &c);
        assert_eq!(p.failing_since(), None);
        for _ in 0..2 {
            fail_and_retry(&mut p, &mut c, secs(1));
        }
        run_and_exit(&mut p, &mut c, secs(1), code(9));
        let since = p.failing_since().expect("failing");
        // Kept while it starts, runs and is stopped by a sign-out.
        retry(&mut p, &mut c);
        assert_eq!(p.failing_since(), Some(since));
        run_and_exit(&mut p, &mut c, secs(1), code(9));
        p.session_ending();
        assert_eq!(p.state(), State::Stopped(Reason::SessionEnd));
        p.session_resumed(c.now());
        assert_eq!(p.failing_since(), Some(since));
        // A run of `RESET_AFTER` forgets it.
        retry(&mut p, &mut c);
        run_and_exit(&mut p, &mut c, RESET_AFTER, code(9));
        assert_eq!(p.failing_since(), None);
        // So does the owner's start.
        let mut p = running(Restart::OnFailure, &c);
        for _ in 0..2 {
            fail_and_retry(&mut p, &mut c, secs(1));
        }
        run_and_exit(&mut p, &mut c, secs(1), code(9));
        assert!(p.failing_since().is_some());
        p.stop(c.now());
        assert_eq!(p.start(), START);
        assert_eq!(p.failing_since(), None);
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
        while let State::Failing { at } = p.state() {
            assert!(at <= since + FAILING_FOR);
            retry(&mut p, &mut c);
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
        assert_eq!(p.restart_now(c.now()), START);
        p.started(c.now());
        assert_eq!(p.failures(), 0);
        let step = run_and_exit(&mut p, &mut c, secs(1), code(9));
        assert_eq!(step.action, Action::StartAt(c.at(5)));
    }

    // A start that fails.

    #[test]
    fn a_failed_start_is_a_failure() {
        let mut c = Clock::new();
        let mut p = running(Restart::OnFailure, &c);
        run_and_exit(&mut p, &mut c, secs(1), code(9));
        c.advance(secs(5));
        assert_eq!(p.tick(c.now(), false), START);
        let step = p.start_failed(c.now());
        assert_eq!(step.action, Action::StartAt(c.at(30)));
        assert_eq!(p.failures(), 2);
        // A third failed start is `failing`.
        let step = retry_failed(&mut p, &mut c);
        assert_eq!(step.notice, Some(Notice::Failing));
        assert_eq!(p.failures(), 3);
        assert!(matches!(p.state(), State::Failing { .. }));
        // Not counted when no Start was handed out.
        assert_eq!(p.start_failed(c.now()), Step::NONE);
        assert_eq!(p.failures(), 3);
    }

    #[test]
    fn a_failed_start_has_no_10_minute_reset() {
        // The last start was long ago, but a failed spawn ran nothing.
        let mut c = Clock::new();
        let mut p = running(Restart::OnFailure, &c);
        fail_and_retry(&mut p, &mut c, secs(1));
        run_and_exit(&mut p, &mut c, secs(1), code(9));
        c.advance(mins(60));
        assert_eq!(p.tick(c.now(), false), START);
        p.start_failed(c.now());
        assert_eq!(p.failures(), 3);
    }

    #[test]
    fn a_failed_owner_start_backs_off() {
        let mut c = Clock::new();
        let mut p = Policy::new(Restart::OnFailure);
        assert_eq!(p.restart_now(c.now()), START);
        let step = p.start_failed(c.now());
        assert_eq!(step.action, Action::StartAt(c.at(5)));
        assert_eq!(p.failures(), 1);
        c.advance(secs(5));
        assert_eq!(p.tick(c.now(), false), START);
        // `restart: never`: stopped.
        let mut p = Policy::new(Restart::Never);
        assert_eq!(p.start(), START);
        assert_eq!(p.start_failed(c.now()), Step::NONE);
        assert_eq!(p.state(), State::Stopped(Reason::NoRestart));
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
        c.advance(secs(1));
        assert_eq!(p.tick(c.now(), true), Action::WaitForWake);
        assert_eq!(p.tick(c.now(), false), Action::None);
        assert_eq!(p.state(), State::Stopped(Reason::NoRestart));
        // The owner can still start it.
        assert_eq!(p.start(), START);
    }

    #[test]
    fn restart_set_to_never_cancels_a_pending_retry() {
        let mut c = Clock::new();
        let mut p = running(Restart::OnFailure, &c);
        run_and_exit(&mut p, &mut c, secs(1), code(9));
        p.set_restart(Restart::Never);
        assert_eq!(p.state(), State::Stopped(Reason::NoRestart));
        c.advance(mins(60));
        assert_eq!(p.tick(c.now(), false), Action::None);
        // Also a retry kept over a sleep.
        let mut p = running(Restart::OnFailure, &c);
        run_and_exit(&mut p, &mut c, secs(1), code(9));
        assert_eq!(p.tick(c.now(), true), Action::WaitForWake);
        p.set_restart(Restart::Never);
        c.advance(secs(1));
        assert_eq!(p.tick(c.now(), false), Action::None);
        assert_eq!(p.state(), State::Stopped(Reason::NoRestart));
        // A running watcher runs on.
        let mut p = running(Restart::OnFailure, &c);
        p.set_restart(Restart::Never);
        assert!(p.running());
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
        assert_eq!(
            run_and_exit(&mut p, &mut c, mins(2), code(0)).action,
            Action::StartAt(c.now())
        );
    }

    // The owner's buttons and the session.

    #[test]
    fn stop_while_running_is_stopped_with_no_restart() {
        for exit in [0, 1, 9, CTRL_C_EXIT] {
            let mut c = Clock::new();
            let mut p = running(Restart::Always, &c);
            p.stop(c.now());
            assert!(p.running(), "runs until it exits");
            assert_eq!(p.state(), State::Stopping { since: c.now() });
            let step = run_and_exit(&mut p, &mut c, secs(5), code(exit));
            assert_eq!(step, Step::NONE);
            assert_eq!(p.state(), State::Stopped(Reason::Owner));
            assert_eq!(p.failures(), 0);
        }
    }

    #[test]
    fn stop_while_starting_stops_it_once_started() {
        let mut c = Clock::new();
        let mut p = Policy::new(Restart::OnFailure);
        assert_eq!(p.start(), START);
        p.stop(c.now());
        assert_eq!(p.state(), State::Starting);
        c.advance(secs(1));
        assert!(p.started(c.now()), "the app must stop it");
        assert_eq!(p.state(), State::Stopping { since: c.now() });
        let step = run_and_exit(&mut p, &mut c, secs(2), code(CTRL_C_EXIT));
        assert_eq!(step, Step::NONE);
        assert_eq!(p.state(), State::Stopped(Reason::Owner));
        // Or the spawn fails: stopped, no failure.
        let mut p = Policy::new(Restart::OnFailure);
        assert_eq!(p.start(), START);
        p.stop(c.now());
        assert_eq!(p.start_failed(c.now()), Step::NONE);
        assert_eq!(p.state(), State::Stopped(Reason::Owner));
        assert_eq!(p.failures(), 0);
        // The mark is used once.
        assert_eq!(p.start(), START);
        assert!(!p.started(c.now()));
        assert!(matches!(p.state(), State::Running { .. }));
    }

    #[test]
    fn stop_during_backoff_cancels_the_start() {
        let mut c = Clock::new();
        let mut p = running(Restart::OnFailure, &c);
        run_and_exit(&mut p, &mut c, secs(1), code(9));
        p.stop(c.now());
        assert_eq!(p.state(), State::Stopped(Reason::Owner));
        c.advance(mins(60));
        assert_eq!(p.tick(c.now(), false), Action::None);
        // Also while failing.
        let mut p = running(Restart::OnFailure, &c);
        for _ in 0..3 {
            fail_and_retry(&mut p, &mut c, secs(1));
        }
        run_and_exit(&mut p, &mut c, secs(1), code(9));
        assert!(matches!(p.state(), State::Failing { .. }));
        p.stop(c.now());
        c.advance(mins(60));
        assert_eq!(p.tick(c.now(), false), Action::None);
        assert_eq!(p.state(), State::Stopped(Reason::Owner));
    }

    #[test]
    fn stop_while_asleep_cancels_the_wake() {
        let mut c = Clock::new();
        let mut p = running(Restart::OnFailure, &c);
        run_and_exit(&mut p, &mut c, secs(1), code(7));
        p.stop(c.now());
        assert_eq!(p.state(), State::Stopped(Reason::Owner));
        c.advance(mins(1));
        assert_eq!(p.tick(c.now(), false), Action::None);
    }

    #[test]
    fn a_retry_waits_over_a_sleep_and_keeps_its_time() {
        let mut c = Clock::new();
        let mut p = running(Restart::OnFailure, &c);
        for _ in 0..3 {
            fail_and_retry(&mut p, &mut c, secs(1));
        }
        run_and_exit(&mut p, &mut c, secs(1), code(9));
        let at = c.at(600);
        assert_eq!(p.state(), State::Failing { at });
        // Sleep comes, then goes before the retry is due.
        c.advance(secs(60));
        assert_eq!(p.tick(c.now(), true), Action::WaitForWake);
        assert!(matches!(
            p.state(),
            State::Asleep {
                resume_at: Some(_),
                ..
            }
        ));
        assert_eq!(p.failures(), 4, "the failures are kept");
        c.advance(secs(60));
        assert_eq!(p.tick(c.now(), false), Action::StartAt(at));
        assert_eq!(p.state(), State::Failing { at });
        c.advance(at - c.now());
        assert_eq!(p.tick(c.now(), false), START);
        // A retry that came due while asleep starts at the wake.
        let mut p = running(Restart::OnFailure, &c);
        run_and_exit(&mut p, &mut c, secs(1), code(9));
        assert_eq!(p.tick(c.now(), true), Action::WaitForWake);
        c.advance(mins(30));
        assert_eq!(p.tick(c.now(), true), Action::WaitForWake);
        assert_eq!(p.tick(c.now(), false), START);
        assert_eq!(p.failures(), 1);
    }

    #[test]
    fn restart_now_while_running_starts_after_the_exit() {
        let mut c = Clock::new();
        let mut p = running(Restart::OnFailure, &c);
        fail_and_retry(&mut p, &mut c, secs(1));
        assert_eq!(
            p.restart_now(c.now()),
            Action::None,
            "the app stops it first"
        );
        assert!(matches!(p.state(), State::Stopping { .. }));
        let step = run_and_exit(&mut p, &mut c, secs(5), code(CTRL_C_EXIT));
        assert_eq!(step.action, Action::StartAt(c.now()));
        assert_eq!(p.failures(), 0);
        assert_eq!(p.tick(c.now(), false), START);
        // **Stop** after **Restart now** wins.
        p.started(c.now());
        p.restart_now(c.now());
        p.stop(c.now());
        assert_eq!(run_and_exit(&mut p, &mut c, secs(1), code(0)), Step::NONE);
        assert_eq!(p.state(), State::Stopped(Reason::Owner));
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
        // The next exit's retry, and the starts after it, never take over.
        let step = run_and_exit(&mut p, &mut c, secs(1), code(9));
        assert_eq!(step.action, Action::StartAt(c.at(5)));
        retry(&mut p, &mut c);
        run_and_exit(&mut p, &mut c, mins(2), code(0));
        retry(&mut p, &mut c);
        run_and_exit(&mut p, &mut c, secs(1), code(7));
        c.advance(WAKE_FLOOR);
        assert_eq!(p.tick(c.now(), false), START);
        p.started(c.now());
        assert_eq!(p.restart_now(c.now()), Action::None);
        run_and_exit(&mut p, &mut c, secs(1), code(0));
        assert_eq!(p.tick(c.now(), false), START);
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
            assert_eq!(step, Step::NONE, "exit {exit}");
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
        c.advance(mins(1));
        assert_eq!(p.tick(c.now(), false), Action::None);
        assert_eq!(p.start(), Action::None);
        assert_eq!(p.take_over(), Action::None);
        assert_eq!(p.restart_now(c.now()), Action::None);
        // A watcher the owner stopped stays so.
        let mut p = Policy::new(Restart::OnFailure);
        p.stop(c.now());
        p.session_ending();
        assert_eq!(p.state(), State::Stopped(Reason::Owner));
        // A start under way: its spawn failure is no failure.
        let mut p = Policy::new(Restart::OnFailure);
        assert_eq!(p.start(), START);
        p.session_ending();
        assert_eq!(p.start_failed(c.now()), Step::NONE);
        assert_eq!(p.state(), State::Stopped(Reason::SessionEnd));
        assert_eq!(p.failures(), 0);
    }

    #[test]
    fn a_cancelled_shutdown_makes_the_watchers_due_again() {
        let mut c = Clock::new();
        // Pending in backoff, with its failures kept.
        let mut p = running(Restart::OnFailure, &c);
        run_and_exit(&mut p, &mut c, secs(1), code(9));
        p.session_ending();
        c.advance(secs(30));
        p.session_resumed(c.now());
        assert_eq!(p.failures(), 1);
        assert_eq!(p.tick(c.now(), false), START);
        // Running, then ended by Windows.
        let mut p = running(Restart::OnFailure, &c);
        p.session_ending();
        run_and_exit(&mut p, &mut c, secs(1), code(CTRL_C_EXIT));
        p.session_resumed(c.now());
        assert_eq!(p.failures(), 0);
        assert_eq!(p.tick(c.now(), false), START);
        // Never started: stays so.
        let mut p = Policy::new(Restart::OnFailure);
        p.session_ending();
        p.session_resumed(c.now());
        assert_eq!(p.state(), State::Stopped(Reason::NotStarted));
        assert_eq!(p.tick(c.now(), false), Action::None);
    }

    #[test]
    fn owner_stopping_is_a_stop_not_a_restart() {
        let c = Clock::new();
        let mut p = running(Restart::OnFailure, &c);
        assert!(!p.owner_stopping());
        p.restart_now(c.now());
        assert!(!p.owner_stopping());
        p.stop(c.now());
        assert!(p.owner_stopping());
        // Stop while starting.
        let mut p = Policy::new(Restart::OnFailure);
        p.start();
        assert!(!p.owner_stopping());
        p.stop(c.now());
        assert!(p.owner_stopping());
    }

    #[test]
    fn an_owner_stop_stays_stopped_after_a_cancelled_shutdown() {
        let mut c = Clock::new();
        let mut p = running(Restart::OnFailure, &c);
        p.stop(c.now());
        p.session_ending();
        let step = run_and_exit(&mut p, &mut c, secs(1), code(CTRL_C_EXIT));
        assert_eq!(step, Step::NONE);
        assert_eq!(p.state(), State::Stopped(Reason::Owner));
        p.session_resumed(c.now());
        assert_eq!(p.state(), State::Stopped(Reason::Owner));
        c.advance(secs(60));
        assert_eq!(p.tick(c.now(), false), Action::None);
        // **Restart now** before the shutdown: the session end wins.
        let mut p = running(Restart::OnFailure, &c);
        assert_eq!(p.restart_now(c.now()), Action::None);
        p.session_ending();
        run_and_exit(&mut p, &mut c, secs(1), code(CTRL_C_EXIT));
        assert_eq!(p.state(), State::Stopped(Reason::SessionEnd));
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

    fn changed(accepted: Option<Config>, current: Option<Config>, error: bool) -> Check {
        Check::Changed(Change {
            hash: Some("h".into()),
            first_run: accepted.is_none(),
            accepted,
            current,
            error: error.then(|| "watchers.json: bad".to_owned()),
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
        let others = Check::Accepted(config(vec![watcher("b")]));
        assert!(!may_start(&a, &others, &p));
        let mut edited = a.clone();
        edited.bin = PathBuf::from("C:/elsewhere/codex.exe");
        let copy = Check::Accepted(config(vec![a.clone()]));
        assert!(!may_start(&edited, &copy, &p));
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
        let now = config(vec![a.clone(), b2.clone()]);
        let check = changed(Some(accepted.clone()), Some(now), false);
        assert!(may_start(&a, &check, &p));
        // Changed: neither the old entry nor the new one starts.
        assert!(!may_start(&b, &check, &p));
        assert!(!may_start(&b2, &check, &p));
        // Removed from watchers.json.
        let check = changed(Some(accepted.clone()), Some(config(vec![b.clone()])), false);
        assert!(!may_start(&a, &check, &p));
        // A new `cq` path changes every entry.
        let mut moved = config(vec![a.clone(), b.clone()]);
        moved.cq = PathBuf::from("C:/new/cq.exe");
        let check = changed(Some(accepted.clone()), Some(moved), false);
        assert!(!may_start(&a, &check, &p));
        // No accepted copy yet: nothing starts from the file.
        let check = changed(None, Some(config(vec![a.clone()])), false);
        assert!(!may_start(&a, &check, &p));
    }

    #[test]
    fn may_start_from_the_copy_while_watchers_json_is_bad_or_gone() {
        // A half-saved edit fails the config check: the accepted entries
        // still start, as accepted; nothing unreviewed does.
        let a = watcher("a");
        let p = Policy::new(Restart::OnFailure);
        let accepted = config(vec![a.clone()]);
        let bad = changed(Some(accepted.clone()), None, true);
        assert!(may_start(&a, &bad, &p));
        let mut edited = a.clone();
        edited.id = "OTHER".into();
        assert!(!may_start(&edited, &bad, &p));
        // watchers.json deleted: the same until **Accept**.
        assert!(may_start(&a, &changed(Some(accepted), None, false), &p));
        // No accepted copy and a bad file: nothing.
        assert!(!may_start(&a, &changed(None, None, true), &p));
    }

    #[test]
    fn may_start_follows_the_process_and_the_session() {
        let mut c = Clock::new();
        let a = watcher("a");
        let check = Check::Accepted(config(vec![a.clone()]));
        let mut p = running(Restart::OnFailure, &c);
        assert!(!may_start(&a, &check, &p), "it runs");
        p.stop(c.now());
        assert!(!may_start(&a, &check, &p), "it stops");
        run_and_exit(&mut p, &mut c, secs(1), code(9));
        assert!(may_start(&a, &check, &p), "stopped");
        let mut p = running(Restart::OnFailure, &c);
        run_and_exit(&mut p, &mut c, secs(1), code(9));
        assert!(may_start(&a, &check, &p), "in backoff, not yet due");
        p.session_ending();
        assert!(!may_start(&a, &check, &p), "session ending");
    }
}
