//! The owned watchers: one restart policy per entry of the accepted
//! config, and the rules that tie the config check, the policies and the
//! supervisor together.
//!
//! Pure, like `policy`: the app tells it what happened (a check, an
//! **Accept**, a start, an exit, a scan, a button, the end of the Windows
//! session, Quit) and the time, and gets back `Command`s for the
//! supervisor. It starts nothing itself and reads no clock. `main.rs`
//! only carries the commands out and reports back.
//!
//! - **Starts** come only from the parsed accepted copy, never from the
//!   file on disk. Each start, also a backoff restart, first passes
//!   `policy::may_start`, then gets `Start` from the policy (`tick` or a
//!   button). The app then reports `started` or `start_failed`.
//! - **App start:** once the first change check comes back, every
//!   `autostart` entry starts as soon as `may_start` allows, without
//!   `--takeover` (decision 2). An entry that a waiting change blocks
//!   starts after **Accept**, or after **Revert** makes it the same again.
//! - **Accept** restarts the entries that changed and run, starts at once
//!   those that changed and failed (error, gave up, or a retry waits),
//!   starts new `autostart` entries, and stops removed ones. A new `cq`
//!   path changes every entry. An entry that you stopped, or that another
//!   watcher holds, stays stopped.
//! - **Quit** stops every owned watcher at once, in parallel. Any still
//!   running `QUIT_AFTER` after the Quit is ended (owner decision Q4 (a)).
//! - **Sign-out or shutdown** (Q7 (a)): nothing starts, and the exits are
//!   neither failures nor notices, until the session resumes.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use jiff::Timestamp;

use crate::check::Check;
use crate::config::{Config, Mode, Watcher};
use crate::model;
use crate::policy::{self, Action, Exit, Notice, Policy, Reason, State};

/// How long Quit waits, from the Quit, before it ends the watchers that
/// still run. The same 70 s as one stop, so a Codex call can finish; a
/// stop helper that waits for another does not add to it.
pub const QUIT_AFTER: Duration = crate::supervisor::STOP_AFTER;

/// After the ends at `QUIT_AFTER`, how long Quit waits for their exits
/// before the app closes anyway (which closes the jobs too).
pub const QUIT_GRACE: Duration = Duration::from_secs(5);

/// What the app asks the supervisor to do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Command {
    /// Start `watcher` with the `cq` at `cq`, then report `started` or
    /// `start_failed`. `takeover` only for the owner's **Take over**.
    Start {
        name: String,
        cq: PathBuf,
        watcher: Watcher,
        takeover: bool,
    },
    /// Stop it cleanly: Ctrl+Break, then the job's end after 70 s.
    Stop { name: String },
    /// End its job now (Quit's 70 s are over).
    Kill { name: String },
}

/// Which of a row's buttons are on. Each is off while its action runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Buttons {
    pub start: bool,
    pub stop: bool,
    pub restart: bool,
    pub take_over: bool,
}

/// An exit of an owned watcher that this run saw, for the detail's
/// "Recent exits": the app's action is the policy's state just after it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Seen {
    pub pid: u32,
    pub code: Option<i32>,
    /// The policy's state just after the exit, before any start.
    pub state: State,
    /// When the app handled the exit.
    pub at: Instant,
    /// The same time on the wall clock, to match the exit log's line and
    /// to show an exit that wrote none.
    pub wall: Timestamp,
}

#[derive(Debug)]
struct Entry {
    watcher: Watcher,
    policy: Policy,
    /// The process ID, from `started` to its exit.
    pid: Option<u32>,
    /// Start it fresh (failures forgotten, no takeover) once it is idle
    /// and `may_start` allows: an `autostart` entry at app start, a new or
    /// changed one after **Accept**, or one that **Accept** added back
    /// while its stop ran. Kept while it runs; cleared by a button, Quit
    /// or removal.
    autostart: bool,
    /// **Accept** removed it while it ran: it goes at its exit.
    removed: bool,
    /// When removed, the owner's **Stop** already ran: added back, it
    /// stays stopped.
    owner_stopped: bool,
    /// Quit ended its job.
    killed: bool,
    /// The last notice, for the toasts (S12).
    notice: Option<Notice>,
    /// Why the last start failed, until the next start.
    start_error: Option<String>,
    /// The exits this run saw, newest first, at most `model::EXITS_KEPT`.
    seen: VecDeque<Seen>,
}

impl Entry {
    fn new(watcher: Watcher, autostart: bool) -> Entry {
        Entry {
            policy: Policy::new(watcher.restart),
            watcher,
            pid: None,
            autostart,
            removed: false,
            owner_stopped: false,
            killed: false,
            notice: None,
            start_error: None,
            seen: VecDeque::new(),
        }
    }

    /// A process runs, or a start is under way.
    fn busy(&self) -> bool {
        self.pid.is_some() || self.policy.state() == State::Starting
    }
}

/// The owned watchers.
#[derive(Debug, Default)]
pub struct Owned {
    /// The last change check; `None` until one comes back, or when it
    /// failed (nothing starts then).
    check: Option<Check>,
    /// The accepted copy that the entries follow.
    config: Option<Config>,
    entries: BTreeMap<String, Entry>,
    /// The first good check came, and the app start's autostarts are set.
    started_up: bool,
    /// The Windows session is ending.
    ending: bool,
    /// When the owner pressed Quit.
    quit_at: Option<Instant>,
    /// The names whose `sleep/<name>` the last scan saw.
    asleep: BTreeSet<String>,
    /// The seen exits of removed entries, kept for when a name comes back,
    /// so its old exit lines still show what the app did.
    gone_seen: BTreeMap<String, VecDeque<Seen>>,
}

impl Owned {
    pub fn new() -> Owned {
        Owned::default()
    }

    /// A new change check; `None` if it failed. The first good one plans
    /// the app start's autostarts. If its accepted copy differs from the
    /// one the entries follow, and this app did not accept it (an edit of
    /// `accepted.json`), the entries follow it: removed ones stop, the
    /// rest start as their policy says, and no new one starts by itself.
    /// An accepted copy that is there but fails the config check is not
    /// followed: it only blocks starts (`may_start`), and the entries
    /// stay as they are.
    pub fn set_check(&mut self, check: Option<Check>, now: Instant) -> Vec<Command> {
        let mut out = Vec::new();
        if let Some(c) = &check
            && !copy_fails(c)
        {
            let accepted = accepted_copy(c).cloned();
            if !self.started_up {
                self.started_up = true;
                for w in accepted.iter().flat_map(|c| &c.watchers) {
                    let autostart = w.autostart;
                    self.entries
                        .insert(w.name.clone(), Entry::new(w.clone(), autostart));
                }
                self.config = accepted;
            } else if accepted != self.config {
                out = self.follow(accepted, false, now);
            }
        }
        self.check = check;
        out.extend(self.pump(now, false));
        out
    }

    /// **Accept** wrote `config` as the accepted copy (`None`: the file
    /// was gone, so the copy went too).
    pub fn accept(&mut self, config: Option<Config>, now: Instant) -> Vec<Command> {
        self.started_up = true;
        self.check = Some(match &config {
            Some(c) => Check::Accepted(c.clone()),
            None => Check::NoConfig,
        });
        let mut out = self.follow(config, true, now);
        out.extend(self.pump(now, false));
        out
    }

    /// Make the entries follow `config`. With `accept`, a changed entry
    /// that runs restarts, and a new or changed `autostart` entry that has
    /// not run starts.
    fn follow(&mut self, config: Option<Config>, accept: bool, now: Instant) -> Vec<Command> {
        let mut out = Vec::new();
        let cq_changed = match (&self.config, &config) {
            (Some(a), Some(b)) => a.cq != b.cq,
            _ => false,
        };
        let empty = Vec::new();
        let new = config.as_ref().map_or(&empty, |c| &c.watchers);
        let gone: Vec<String> = self
            .entries
            .keys()
            .filter(|name| !new.iter().any(|w| &w.name == *name))
            .cloned()
            .collect();
        for name in gone {
            let e = self.entries.get_mut(&name).expect("listed above");
            if e.busy() {
                // A pending `autostart` means the stop that runs is not
                // the owner's (an earlier removal, then added back).
                e.owner_stopped = e.policy.owner_stopping() && !e.autostart;
                e.removed = true;
                e.autostart = false;
                e.policy.stop(now);
                if e.pid.is_some() {
                    out.push(Command::Stop { name });
                }
            } else {
                self.remove(&name);
            }
        }
        for w in new {
            match self.entries.get_mut(&w.name) {
                None => {
                    let autostart = accept && w.autostart;
                    let mut e = Entry::new(w.clone(), autostart);
                    e.seen = self.gone_seen.remove(&w.name).unwrap_or_default();
                    self.entries.insert(w.name.clone(), e);
                }
                Some(e) => {
                    let back = e.removed;
                    let changed = back || cq_changed || e.watcher != *w;
                    e.removed = false;
                    e.watcher = w.clone();
                    e.policy.set_restart(w.restart);
                    e.autostart &= w.autostart;
                    if back {
                        // Removed while it ran, and its stop still runs:
                        // start it again once the stop ends, unless the
                        // owner stopped it.
                        e.autostart = !e.owner_stopped;
                    } else if changed && accept {
                        // Not while the owner's **Stop** runs, and not one
                        // the owner stopped or another watcher holds.
                        match e.policy.state() {
                            State::Running { .. } => {
                                e.policy.restart_now(now);
                                out.push(Command::Stop {
                                    name: w.name.clone(),
                                });
                            }
                            State::Stopped(Reason::NotStarted) => {
                                e.autostart |= w.autostart;
                            }
                            // Failed with the old entry: try the new one now.
                            State::Stopped(Reason::Error | Reason::GaveUp)
                            | State::Backoff { .. }
                            | State::Failing { .. } => e.autostart = true,
                            _ => {}
                        }
                    }
                }
            }
        }
        self.config = config;
        out
    }

    /// The app started `name` as process `pid`.
    pub fn started(&mut self, name: &str, pid: u32, now: Instant) -> Vec<Command> {
        let quitting = self.quit_at.is_some();
        let Some(e) = self.entries.get_mut(name) else {
            return Vec::new();
        };
        e.pid = Some(pid);
        e.start_error = None;
        // True if **Stop** came while it started.
        let mut stop = e.policy.started(now);
        if quitting || e.removed {
            e.policy.stop(now);
            stop = true;
        }
        if stop {
            vec![Command::Stop {
                name: name.to_owned(),
            }]
        } else {
            Vec::new()
        }
    }

    /// The app could not start `name`.
    pub fn start_failed(&mut self, name: &str, error: String, now: Instant) -> Vec<Command> {
        let Some(e) = self.entries.get_mut(name) else {
            return Vec::new();
        };
        let step = e.policy.start_failed(now);
        e.start_error = Some(error);
        e.notice = step.notice.or(e.notice);
        if e.removed {
            self.remove(name);
        }
        self.pump(now, false)
    }

    /// Drop the entry of `name`; keep its seen exits for a return.
    fn remove(&mut self, name: &str) {
        if let Some(e) = self.entries.remove(name)
            && !e.seen.is_empty()
        {
            self.gone_seen.insert(name.to_owned(), e.seen);
        }
    }

    /// Process `pid` of `name` exited at `now`, which is `wall` on the
    /// wall clock. An exit of another process (one from before) is
    /// ignored.
    pub fn exited(
        &mut self,
        name: &str,
        pid: u32,
        exit: Exit,
        now: Instant,
        wall: Timestamp,
    ) -> Vec<Command> {
        let Some(e) = self.entries.get_mut(name) else {
            return Vec::new();
        };
        if e.pid != Some(pid) {
            return Vec::new();
        }
        e.pid = None;
        let code = exit.code;
        let step = e.policy.exited(exit, now);
        e.notice = step.notice.or(e.notice);
        e.seen.push_front(Seen {
            pid,
            code,
            state: e.policy.state(),
            at: now,
            wall,
        });
        e.seen.truncate(model::EXITS_KEPT);
        if e.removed {
            self.remove(name);
        }
        self.pump(now, false)
    }

    /// A scan came back: `asleep` holds the names whose `sleep/<name>` it
    /// saw. Every policy is asked.
    pub fn scanned(&mut self, asleep: BTreeSet<String>, now: Instant) -> Vec<Command> {
        self.asleep = asleep;
        self.pump(now, true)
    }

    /// Between scans: starts whose time has come, and Quit's ends.
    pub fn tick(&mut self, now: Instant) -> Vec<Command> {
        self.pump(now, false)
    }

    /// The next time `tick` has something to do, if any.
    pub fn next_due(&self) -> Option<Instant> {
        if let Some(at) = self.quit_at {
            return Some(at + QUIT_AFTER);
        }
        self.entries
            .values()
            .filter_map(|e| match e.policy.state() {
                State::Backoff { at } | State::Failing { at } => Some(at),
                _ => None,
            })
            .min()
    }

    /// Hand out the starts that are due. `scan`: this comes with a scan,
    /// so a wait for `sleep/<name>` may end too.
    fn pump(&mut self, now: Instant, scan: bool) -> Vec<Command> {
        let mut out = Vec::new();
        if let Some(at) = self.quit_at {
            if now >= at + QUIT_AFTER {
                for (name, e) in &mut self.entries {
                    if e.pid.is_some() && !e.killed {
                        e.killed = true;
                        out.push(Command::Kill { name: name.clone() });
                    }
                }
            }
            return out;
        }
        let (Some(check), Some(config)) = (&self.check, &self.config) else {
            return out;
        };
        if self.ending {
            return out;
        }
        for (name, e) in &mut self.entries {
            if e.removed || !policy::may_start(&e.watcher, check, &e.policy) {
                continue;
            }
            let action = if e.autostart {
                // Kept while it starts or runs: it waits for the exit.
                if e.busy() {
                    continue;
                }
                e.autostart = false;
                e.policy.start()
            } else {
                let due = matches!(
                    e.policy.state(),
                    State::Backoff { .. } | State::Failing { .. }
                );
                if !scan && !due {
                    continue;
                }
                e.policy.tick(now, self.asleep.contains(name))
            };
            if let Action::Start { takeover } = action {
                out.push(start(name, &config.cq, &e.watcher, takeover));
            }
        }
        out
    }

    /// The owner's **Start**.
    pub fn start(&mut self, name: &str, now: Instant) -> Vec<Command> {
        self.owner(name, now, |p, _| p.start())
    }

    /// The `autostart` entries that are stopped (not started yet, stopped
    /// by the owner, or stopped for good) and whose **Start** is on, for
    /// **Start all auto-start**: the button is on if this is not empty.
    /// An entry that waits (backoff, `failing`, asleep) or that another
    /// watcher holds is left to its own button.
    pub fn autostart_ready(&self) -> Vec<String> {
        self.entries
            .iter()
            .filter(|(name, e)| {
                e.watcher.autostart
                    && matches!(e.policy.state(), State::Stopped(_))
                    && self.buttons(name).start
            })
            .map(|(name, _)| name.clone())
            .collect()
    }

    /// The owner's **Start all auto-start**: **Start** on each entry of
    /// `autostart_ready`. Entries that run, stop, or wait for **Accept**
    /// are left alone.
    pub fn start_autostart(&mut self, now: Instant) -> Vec<Command> {
        let mut out = Vec::new();
        for name in self.autostart_ready() {
            out.extend(self.start(&name, now));
        }
        out
    }

    /// The owner's **Take over**, after the confirm: `--takeover` for this
    /// one start only.
    pub fn take_over(&mut self, name: &str, now: Instant) -> Vec<Command> {
        self.owner(name, now, |p, _| p.take_over())
    }

    /// The owner's **Restart now**: if it runs, stop it; the exit starts
    /// it again.
    pub fn restart_now(&mut self, name: &str, now: Instant) -> Vec<Command> {
        let was_running = matches!(self.state(name), Some(State::Running { .. }));
        let mut out = self.owner(name, now, |p, now| p.restart_now(now));
        if was_running && matches!(self.state(name), Some(State::Stopping { .. })) {
            out.push(Command::Stop {
                name: name.to_owned(),
            });
        }
        out
    }

    /// Run a button that may hand out `Start`, if `may_start` allows.
    fn owner(
        &mut self,
        name: &str,
        now: Instant,
        press: impl FnOnce(&mut Policy, Instant) -> Action,
    ) -> Vec<Command> {
        if self.quit_at.is_some() || self.ending {
            return Vec::new();
        }
        let (Some(check), Some(config)) = (&self.check, &self.config) else {
            return Vec::new();
        };
        let Some(e) = self.entries.get_mut(name) else {
            return Vec::new();
        };
        if e.removed {
            return Vec::new();
        }
        // A start must pass the check. A running watcher may restart only
        // if the config lets it start again: else the stop would work and
        // the start would not.
        let allowed = if e.policy.running() {
            policy::config_allows(&e.watcher, check)
        } else {
            policy::may_start(&e.watcher, check, &e.policy)
        };
        if !allowed {
            return Vec::new();
        }
        e.autostart = false;
        match press(&mut e.policy, now) {
            Action::Start { takeover } => vec![start(name, &config.cq, &e.watcher, takeover)],
            _ => Vec::new(),
        }
    }

    /// The owner's **Stop**: a pending start is cancelled; a running
    /// watcher is stopped, and not started again.
    pub fn stop(&mut self, name: &str, now: Instant) -> Vec<Command> {
        let Some(e) = self.entries.get_mut(name) else {
            return Vec::new();
        };
        e.autostart = false;
        e.policy.stop(now);
        if e.pid.is_some() {
            vec![Command::Stop {
                name: name.to_owned(),
            }]
        } else {
            Vec::new()
        }
    }

    /// The Windows session is ending (`WM_ENDSESSION` with `wParam` TRUE),
    /// or resumed after a cancelled shutdown. The app calls it with the
    /// current flag before it handles each exit, so the exits of the end
    /// are not failures.
    pub fn session(&mut self, ending: bool, now: Instant) -> Vec<Command> {
        if ending == self.ending {
            return Vec::new();
        }
        self.ending = ending;
        for e in self.entries.values_mut() {
            if ending {
                e.policy.session_ending();
            } else {
                e.policy.session_resumed(now);
            }
        }
        self.pump(now, false)
    }

    /// The PC was suspended for `gap`: no policy counts it as time spent
    /// failing.
    pub fn suspended(&mut self, gap: Duration) {
        for e in self.entries.values_mut() {
            e.policy.suspended(gap);
        }
    }

    /// **Quit**: stop every owned watcher now, in parallel; pending starts
    /// are cancelled. `tick` ends those still running at `QUIT_AFTER`.
    pub fn quit(&mut self, now: Instant) -> Vec<Command> {
        if self.quit_at.is_some() {
            return Vec::new();
        }
        self.quit_at = Some(now);
        let mut out = Vec::new();
        for (name, e) in &mut self.entries {
            e.autostart = false;
            e.policy.stop(now);
            if e.pid.is_some() {
                out.push(Command::Stop { name: name.clone() });
            }
        }
        out
    }

    /// After Quit: how many owned watchers still run, and the time left
    /// before they are ended. `None` before Quit.
    pub fn quit_left(&self, now: Instant) -> Option<(usize, Duration)> {
        let at = self.quit_at?;
        let running = self.entries.values().filter(|e| e.busy()).count();
        Some((running, (at + QUIT_AFTER).saturating_duration_since(now)))
    }

    /// After Quit: the app may close. True once no owned watcher runs, or
    /// `QUIT_GRACE` after the ends.
    pub fn quit_done(&self, now: Instant) -> bool {
        match self.quit_at {
            None => false,
            Some(at) => {
                now >= at + QUIT_AFTER + QUIT_GRACE || !self.entries.values().any(Entry::busy)
            }
        }
    }

    /// Which buttons of `name` are on.
    pub fn buttons(&self, name: &str) -> Buttons {
        let Some(e) = self.entries.get(name) else {
            return Buttons::default();
        };
        if self.quit_at.is_some() || self.ending || e.removed {
            return Buttons::default();
        }
        let state = e.policy.state();
        // **Stop** needs no check: stopping is always safe.
        let stop = !matches!(state, State::Stopped(_) | State::Stopping { .. });
        let Some(check) = &self.check else {
            return Buttons {
                stop,
                ..Buttons::default()
            };
        };
        let may = policy::may_start(&e.watcher, check, &e.policy);
        let idle = !e.busy() && !matches!(state, State::Stopping { .. });
        let running = matches!(state, State::Running { .. });
        Buttons {
            start: idle && may,
            stop,
            restart: (running && policy::config_allows(&e.watcher, check)) || (idle && may),
            take_over: idle && may,
        }
    }

    /// The owned rows for the model: the accepted copy's entries, and
    /// removed ones until they exit.
    pub fn rows(&self) -> Vec<model::Owned<'_>> {
        self.entries
            .iter()
            .map(|(name, e)| model::Owned {
                name,
                mode: e.watcher.mode,
                state: e.policy.state(),
            })
            .collect()
    }

    /// The owned names, for the scan to read too.
    pub fn names(&self) -> Vec<String> {
        self.entries.keys().cloned().collect()
    }

    pub fn contains(&self, name: &str) -> bool {
        self.entries.contains_key(name)
    }

    pub fn state(&self, name: &str) -> Option<State> {
        self.entries.get(name).map(|e| e.policy.state())
    }

    /// When `name` became `failing`, until its failures are forgotten.
    pub fn failing_since(&self, name: &str) -> Option<Instant> {
        self.entries.get(name)?.policy.failing_since()
    }

    /// Why the last start of `name` failed, until a start works.
    pub fn start_error(&self, name: &str) -> Option<&str> {
        self.entries.get(name)?.start_error.as_deref()
    }

    /// The last exit of `name` in this run.
    pub fn last_exit(&self, name: &str) -> Option<&Exit> {
        self.entries.get(name)?.policy.last_exit()
    }

    /// The last notice of `name` (for the toasts, S12).
    pub fn notice(&self, name: &str) -> Option<Notice> {
        self.entries.get(name)?.notice
    }

    /// The mode of `name`.
    pub fn mode(&self, name: &str) -> Option<Mode> {
        self.entries.get(name).map(|e| e.watcher.mode)
    }

    /// The entry of `name` that the app runs, for the detail panel.
    pub fn watcher(&self, name: &str) -> Option<&Watcher> {
        self.entries.get(name).map(|e| &e.watcher)
    }

    /// The `cq` path of the accepted copy that the entries follow.
    pub fn cq(&self) -> Option<&Path> {
        self.config.as_ref().map(|c| c.cq.as_path())
    }

    /// The exits of `name` that this run saw, newest first.
    pub fn seen(&self, name: &str) -> Vec<Seen> {
        self.entries
            .get(name)
            .map_or_else(Vec::new, |e| e.seen.iter().copied().collect())
    }
}

/// The accepted copy is there, but fails the config check.
fn copy_fails(check: &Check) -> bool {
    matches!(check, Check::Changed(c) if c.accepted.is_none() && !c.first_run)
}

/// The accepted copy in a check, if there is one that passes the config
/// check.
fn accepted_copy(check: &Check) -> Option<&Config> {
    match check {
        Check::NoConfig => None,
        Check::Accepted(c) => Some(c),
        Check::Changed(change) => change.accepted.as_ref(),
    }
}

fn start(name: &str, cq: &std::path::Path, watcher: &Watcher, takeover: bool) -> Command {
    Command::Start {
        name: name.to_owned(),
        cq: cq.to_owned(),
        watcher: watcher.clone(),
        takeover,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::check::Change;
    use crate::config::Restart;

    /// The wall clock of every exit in these tests.
    const WALL: Timestamp = Timestamp::UNIX_EPOCH;

    fn secs(n: u64) -> Duration {
        Duration::from_secs(n)
    }

    fn code(code: i32) -> Exit {
        Exit {
            code: Some(code),
            line: None,
        }
    }

    fn watcher(name: &str, autostart: bool) -> Watcher {
        Watcher {
            name: name.to_owned(),
            mode: Mode::Codex,
            id: format!("thread-{name}"),
            bin: PathBuf::from("C:/bin/codex.exe"),
            prompt: None,
            codex_resume: false,
            autostart,
            restart: Restart::OnFailure,
            cwd: PathBuf::from("C:/work"),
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
            hash: Some("h".to_owned()),
            first_run: accepted.is_none(),
            error: current.is_none().then(|| "half-saved".to_owned()),
            accepted,
            current,
            lines: Vec::new(),
        })
    }

    /// The names of the `Start`s in `out`, with their takeover flag.
    fn starts(out: &[Command]) -> Vec<(String, bool)> {
        out.iter()
            .filter_map(|c| match c {
                Command::Start { name, takeover, .. } => Some((name.clone(), *takeover)),
                _ => None,
            })
            .collect()
    }

    fn stops(out: &[Command]) -> Vec<String> {
        out.iter()
            .filter_map(|c| match c {
                Command::Stop { name } => Some(name.clone()),
                _ => None,
            })
            .collect()
    }

    fn kills(out: &[Command]) -> Vec<String> {
        out.iter()
            .filter_map(|c| match c {
                Command::Kill { name } => Some(name.clone()),
                _ => None,
            })
            .collect()
    }

    fn names(list: &[&str]) -> Vec<(String, bool)> {
        list.iter().map(|n| ((*n).to_owned(), false)).collect()
    }

    /// Report each `Start` in `out` as started, with PIDs from `pid` up.
    /// Returns the commands that the reports gave.
    fn start_all(o: &mut Owned, out: &[Command], pid: u32, now: Instant) -> Vec<Command> {
        let mut more = Vec::new();
        for (i, (name, _)) in starts(out).into_iter().enumerate() {
            more.extend(o.started(&name, pid + i as u32, now));
        }
        more
    }

    #[test]
    fn app_start_starts_autostart_entries_without_takeover() {
        let now = Instant::now();
        let mut o = Owned::new();
        let c = config(vec![watcher("a", true), watcher("b", false)]);
        let out = o.set_check(Some(Check::Accepted(c.clone())), now);
        assert_eq!(starts(&out), names(&["a"]));
        assert!(start_all(&mut o, &out, 10, now).is_empty());
        assert!(matches!(o.state("a"), Some(State::Running { .. })));
        assert_eq!(o.state("b"), Some(State::Stopped(Reason::NotStarted)));
        // A second check of the same copy starts nothing more.
        assert!(o.set_check(Some(Check::Accepted(c)), now).is_empty());
        assert!(o.scanned(BTreeSet::new(), now).is_empty());
    }

    #[test]
    fn start_all_autostart_starts_only_idle_autostart_entries() {
        let now = Instant::now();
        let mut o = Owned::new();
        assert!(o.autostart_ready().is_empty());
        let c = config(vec![
            watcher("a", true),
            watcher("b", true),
            watcher("c", false),
        ]);
        let out = o.set_check(Some(Check::Accepted(c)), now);
        // While a and b start, the button is off.
        assert!(o.autostart_ready().is_empty());
        assert!(start_all(&mut o, &out, 10, now).is_empty());
        assert!(o.start_autostart(now).is_empty());
        // The owner stopped a; c is not `autostart`.
        assert_eq!(stops(&o.stop("a", now)), ["a"]);
        assert!(o.autostart_ready().is_empty(), "a still stops");
        assert!(o.exited("a", 10, code(0), now, WALL).is_empty());
        assert_eq!(o.autostart_ready(), ["a"]);
        let out = o.start_autostart(now);
        assert_eq!(starts(&out), names(&["a"]));
        assert!(o.autostart_ready().is_empty());
        // Not after Quit.
        start_all(&mut o, &out, 20, now);
        o.stop("b", now);
        o.exited("b", 11, code(0), now, WALL);
        o.quit(now);
        assert!(o.autostart_ready().is_empty());
        assert!(o.start_autostart(now).is_empty());
    }

    #[test]
    fn start_all_autostart_leaves_waiting_and_held_entries_alone() {
        let now = Instant::now();
        let mut o = Owned::new();
        let c = config(vec![
            watcher("asleep", true),
            watcher("held", true),
            watcher("backoff", true),
        ]);
        let out = o.set_check(Some(Check::Accepted(c)), now);
        start_all(&mut o, &out, 10, now);
        // PIDs by name: asleep 10, backoff 11, held 12.
        o.exited("asleep", 10, code(7), now, WALL);
        o.exited("backoff", 11, code(9), now, WALL);
        o.exited("held", 12, code(5), now, WALL);
        assert!(matches!(o.state("asleep"), Some(State::Asleep { .. })));
        assert_eq!(o.state("held"), Some(State::HeldElsewhere));
        assert!(matches!(o.state("backoff"), Some(State::Backoff { .. })));
        // Each has **Start** on, but Start all leaves them alone.
        assert!(o.buttons("held").start && o.buttons("backoff").start);
        assert!(o.autostart_ready().is_empty(), "{:?}", o.autostart_ready());
        assert!(o.start_autostart(now).is_empty());

        // `failing`: three failures in a row, each retry started and
        // exiting 9.
        let mut o = Owned::new();
        let out = o.set_check(
            Some(Check::Accepted(config(vec![watcher("failing", true)]))),
            now,
        );
        start_all(&mut o, &out, 20, now);
        let (mut at, mut pid) = (now, 20);
        o.exited("failing", pid, code(9), at, WALL);
        while !matches!(o.state("failing"), Some(State::Failing { .. })) {
            at += secs(3600);
            assert_eq!(starts(&o.tick(at)), names(&["failing"]));
            pid += 1;
            o.started("failing", pid, at);
            o.exited("failing", pid, code(9), at, WALL);
        }
        assert!(o.autostart_ready().is_empty());
        assert!(o.start_autostart(at).is_empty());
    }

    #[test]
    fn nothing_starts_before_a_check_or_with_a_failed_one() {
        let now = Instant::now();
        let mut o = Owned::new();
        assert!(o.tick(now).is_empty());
        assert!(o.set_check(None, now).is_empty());
        assert!(o.scanned(BTreeSet::new(), now).is_empty());
        // The first good check still counts as the app start.
        let out = o.set_check(Some(Check::Accepted(config(vec![watcher("a", true)]))), now);
        assert_eq!(starts(&out), names(&["a"]));
    }

    #[test]
    fn a_first_run_starts_nothing_until_accept() {
        let now = Instant::now();
        let mut o = Owned::new();
        let c = config(vec![watcher("a", true)]);
        let out = o.set_check(Some(changed(None, Some(c.clone()))), now);
        assert!(out.is_empty());
        assert_eq!(o.buttons("a"), Buttons::default());
        let out = o.accept(Some(c), now);
        assert_eq!(starts(&out), names(&["a"]));
    }

    #[test]
    fn a_half_saved_file_blocks_nothing() {
        let now = Instant::now();
        let mut o = Owned::new();
        let c = config(vec![watcher("a", true), watcher("b", true)]);
        let out = o.set_check(Some(changed(Some(c), None)), now);
        assert_eq!(starts(&out), names(&["a", "b"]));
    }

    #[test]
    fn a_parsed_change_blocks_only_its_entries() {
        let now = Instant::now();
        let mut o = Owned::new();
        let old = config(vec![watcher("a", true), watcher("b", true)]);
        let mut a2 = watcher("a", true);
        a2.bin = PathBuf::from("C:/other/codex.exe");
        let new = config(vec![a2, watcher("b", true)]);
        let out = o.set_check(Some(changed(Some(old), Some(new.clone()))), now);
        assert_eq!(starts(&out), names(&["b"]));
        start_all(&mut o, &out, 10, now);
        assert!(!o.buttons("a").start && !o.buttons("a").take_over);
        assert!(o.start("a", now).is_empty());
        assert!(o.buttons("b").stop);
        // Accept starts the changed entry, which never ran; `b` runs on.
        let out = o.accept(Some(new), now);
        assert_eq!(starts(&out), names(&["a"]));
        assert!(stops(&out).is_empty());
        let Command::Start { watcher, .. } = &out[0] else {
            panic!("{out:?}");
        };
        assert_eq!(watcher.bin, PathBuf::from("C:/other/codex.exe"));
    }

    #[test]
    fn a_blocked_autostart_starts_after_revert() {
        let now = Instant::now();
        let mut o = Owned::new();
        let old = config(vec![watcher("a", true)]);
        let mut a2 = watcher("a", true);
        a2.id = "other".to_owned();
        let out = o.set_check(
            Some(changed(Some(old.clone()), Some(config(vec![a2])))),
            now,
        );
        assert!(out.is_empty());
        // Revert puts the accepted copy back: the next check is clean.
        let out = o.set_check(Some(Check::Accepted(old)), now);
        assert_eq!(starts(&out), names(&["a"]));
    }

    #[test]
    fn accept_restarts_changed_starts_new_and_stops_removed() {
        let now = Instant::now();
        let mut o = Owned::new();
        let old = config(vec![
            watcher("a", true),
            watcher("b", true),
            watcher("d", true),
        ]);
        let out = o.set_check(Some(Check::Accepted(old)), now);
        start_all(&mut o, &out, 10, now);
        let mut a2 = watcher("a", true);
        a2.prompt = Some("Check the queue.".to_owned());
        let new = config(vec![
            a2.clone(),
            watcher("b", true),
            watcher("c", true),
            watcher("e", false),
        ]);
        let out = o.accept(Some(new), now);
        assert_eq!(starts(&out), names(&["c"]));
        let mut stopped = stops(&out);
        stopped.sort();
        assert_eq!(stopped, ["a", "d"]);
        assert!(o.contains("d"));
        assert!(!o.buttons("a").restart && !o.buttons("a").stop);
        start_all(&mut o, &out, 20, now);

        // `a` exits from the stop and starts again, with the new entry.
        let out = o.exited("a", 10, code(0), now + secs(1), WALL);
        assert_eq!(starts(&out), names(&["a"]));
        let Command::Start { watcher, .. } = &out[0] else {
            panic!("{out:?}");
        };
        assert_eq!(*watcher, a2);
        // `d` goes at its exit, and is not started again.
        let out = o.exited("d", 12, code(0), now + secs(1), WALL);
        assert!(out.is_empty());
        assert!(!o.contains("d"));
        assert!(o.rows().iter().all(|r| r.name != "d"));
        // `e` is new, but not `autostart`.
        assert_eq!(o.state("e"), Some(State::Stopped(Reason::NotStarted)));
        assert!(o.buttons("e").start);
    }

    #[test]
    fn a_new_cq_path_restarts_every_running_entry() {
        let now = Instant::now();
        let mut o = Owned::new();
        let old = config(vec![watcher("a", true)]);
        let out = o.set_check(Some(Check::Accepted(old.clone())), now);
        start_all(&mut o, &out, 10, now);
        let mut new = old;
        new.cq = PathBuf::from("C:/new/cq.exe");
        let out = o.accept(Some(new), now);
        assert_eq!(stops(&out), ["a"]);
        let out = o.exited("a", 10, code(0), now + secs(1), WALL);
        let [Command::Start { cq, .. }] = out.as_slice() else {
            panic!("{out:?}");
        };
        assert_eq!(*cq, PathBuf::from("C:/new/cq.exe"));
    }

    #[test]
    fn an_owner_stop_is_not_undone_by_accept() {
        let now = Instant::now();
        let mut o = Owned::new();
        let out = o.set_check(Some(Check::Accepted(config(vec![watcher("a", true)]))), now);
        start_all(&mut o, &out, 10, now);
        assert_eq!(stops(&o.stop("a", now)), ["a"]);
        let mut a2 = watcher("a", true);
        a2.id = "new".to_owned();
        assert!(o.accept(Some(config(vec![a2])), now).is_empty());
        let out = o.exited("a", 10, code(0), now + secs(1), WALL);
        assert!(out.is_empty());
        assert_eq!(o.state("a"), Some(State::Stopped(Reason::Owner)));
    }

    #[test]
    fn an_edit_of_the_accepted_copy_starts_nothing_new() {
        let now = Instant::now();
        let mut o = Owned::new();
        let out = o.set_check(Some(Check::Accepted(config(vec![watcher("a", true)]))), now);
        start_all(&mut o, &out, 10, now);
        let out = o.set_check(
            Some(Check::Accepted(config(vec![
                watcher("a", true),
                watcher("b", true),
            ]))),
            now,
        );
        assert!(out.is_empty());
        assert_eq!(o.state("b"), Some(State::Stopped(Reason::NotStarted)));
        // Removed from it: stopped.
        let out = o.set_check(Some(Check::Accepted(config(vec![watcher("b", true)]))), now);
        assert_eq!(stops(&out), ["a"]);
    }

    #[test]
    fn a_stop_while_starting_stops_at_once() {
        let now = Instant::now();
        let mut o = Owned::new();
        let out = o.set_check(Some(Check::Accepted(config(vec![watcher("a", true)]))), now);
        assert_eq!(starts(&out), names(&["a"]));
        // The owner presses Stop before the start is reported.
        assert!(o.stop("a", now).is_empty());
        let out = o.started("a", 10, now);
        assert_eq!(stops(&out), ["a"]);
        let out = o.exited("a", 10, code(0), now + secs(1), WALL);
        assert!(out.is_empty());
        assert_eq!(o.state("a"), Some(State::Stopped(Reason::Owner)));
    }

    #[test]
    fn a_failed_start_retries_with_backoff() {
        let now = Instant::now();
        let mut o = Owned::new();
        let out = o.set_check(Some(Check::Accepted(config(vec![watcher("a", true)]))), now);
        assert_eq!(starts(&out), names(&["a"]));
        assert!(
            o.start_failed("a", "no such file".to_owned(), now)
                .is_empty()
        );
        assert_eq!(o.start_error("a"), Some("no such file"));
        assert_eq!(o.next_due(), Some(now + secs(5)));
        assert!(o.tick(now + secs(4)).is_empty());
        let out = o.tick(now + secs(5));
        assert_eq!(starts(&out), names(&["a"]));
        o.started("a", 10, now + secs(5));
        assert_eq!(o.start_error("a"), None);
    }

    #[test]
    fn a_backoff_restart_waits_for_may_start() {
        let now = Instant::now();
        let mut o = Owned::new();
        let c = config(vec![watcher("a", true)]);
        let out = o.set_check(Some(Check::Accepted(c.clone())), now);
        start_all(&mut o, &out, 10, now);
        assert!(o.exited("a", 10, code(9), now + secs(1), WALL).is_empty());
        // The file now changes `a`: the due retry waits.
        let mut a2 = watcher("a", true);
        a2.id = "new".to_owned();
        let blocked = changed(Some(c.clone()), Some(config(vec![a2])));
        assert!(o.set_check(Some(blocked), now + secs(2)).is_empty());
        assert!(o.tick(now + secs(10)).is_empty());
        assert!(o.scanned(BTreeSet::new(), now + secs(10)).is_empty());
        // Reverted: the retry goes ahead, without takeover.
        let out = o.set_check(Some(Check::Accepted(c)), now + secs(12));
        assert_eq!(starts(&out), names(&["a"]));
    }

    #[test]
    fn take_over_is_for_one_start_only() {
        let now = Instant::now();
        let mut o = Owned::new();
        let out = o.set_check(Some(Check::Accepted(config(vec![watcher("a", true)]))), now);
        start_all(&mut o, &out, 10, now);
        assert!(o.exited("a", 10, code(5), now + secs(1), WALL).is_empty());
        assert_eq!(o.state("a"), Some(State::HeldElsewhere));
        assert_eq!(o.notice("a"), Some(Notice::HeldElsewhere));
        assert!(o.buttons("a").take_over);
        let out = o.take_over("a", now + secs(2));
        assert_eq!(starts(&out), vec![("a".to_owned(), true)]);
        assert_eq!(
            o.buttons("a"),
            Buttons {
                stop: true,
                ..Buttons::default()
            }
        );
        o.started("a", 11, now + secs(2));
        // The next automatic start does not take over.
        assert!(o.exited("a", 11, code(9), now + secs(3), WALL).is_empty());
        let out = o.tick(now + secs(8));
        assert_eq!(starts(&out), names(&["a"]));
    }

    #[test]
    fn a_button_is_off_while_its_action_runs() {
        let now = Instant::now();
        let mut o = Owned::new();
        let out = o.set_check(
            Some(Check::Accepted(config(vec![watcher("a", false)]))),
            now,
        );
        assert!(out.is_empty());
        let idle = o.buttons("a");
        assert!(idle.start && idle.restart && idle.take_over && !idle.stop);
        let out = o.start("a", now);
        assert_eq!(starts(&out), names(&["a"]));
        // Starting: only Stop.
        assert_eq!(
            o.buttons("a"),
            Buttons {
                stop: true,
                ..Buttons::default()
            }
        );
        assert!(o.start("a", now).is_empty());
        o.started("a", 10, now);
        let running = o.buttons("a");
        assert!(!running.start && running.stop && running.restart && !running.take_over);
        // Restart now: stop, then start at the exit.
        assert_eq!(stops(&o.restart_now("a", now)), ["a"]);
        assert_eq!(o.buttons("a"), Buttons::default());
        assert!(o.restart_now("a", now).is_empty());
        let out = o.exited("a", 10, code(1), now + secs(1), WALL);
        assert_eq!(starts(&out), names(&["a"]));
    }

    #[test]
    fn session_ending_and_resumed() {
        let now = Instant::now();
        let mut o = Owned::new();
        let c = config(vec![watcher("a", true), watcher("b", true)]);
        let out = o.set_check(Some(Check::Accepted(c)), now);
        start_all(&mut o, &out, 10, now);
        // `b` waits for a retry when the session ends.
        assert!(o.exited("b", 11, code(9), now, WALL).is_empty());
        assert!(o.session(true, now).is_empty());
        assert_eq!(o.buttons("a"), Buttons::default());
        // Windows ends `a`: no failure, no restart, no notice.
        assert!(o.exited("a", 10, code(1), now + secs(1), WALL).is_empty());
        assert_eq!(o.state("a"), Some(State::Stopped(Reason::SessionEnd)));
        assert_eq!(o.state("b"), Some(State::Stopped(Reason::SessionEnd)));
        assert!(o.tick(now + secs(60)).is_empty());
        assert!(o.scanned(BTreeSet::new(), now + secs(60)).is_empty());
        assert_eq!(o.notice("a"), None);
        // A cancelled shutdown: both are due again.
        let out = o.session(false, now + secs(61));
        assert_eq!(starts(&out), names(&["a", "b"]));
    }

    #[test]
    fn quit_stops_every_owned_watcher_within_one_budget() {
        let now = Instant::now();
        let mut o = Owned::new();
        let c = config(vec![
            watcher("a", true),
            watcher("b", true),
            watcher("c", true),
        ]);
        let out = o.set_check(Some(Check::Accepted(c)), now);
        start_all(&mut o, &out, 10, now);
        // `c` waits for a retry: Quit cancels it.
        assert!(o.exited("c", 12, code(9), now, WALL).is_empty());
        let out = o.quit(now);
        assert_eq!(stops(&out), ["a", "b"]);
        assert!(o.quit(now).is_empty());
        assert_eq!(o.quit_left(now), Some((2, QUIT_AFTER)));
        assert!(!o.quit_done(now));
        assert!(o.tick(now + secs(30)).is_empty());
        assert!(o.start("c", now + secs(30)).is_empty());
        // `a` ends cleanly; `b` still runs when the 70 s from the Quit are
        // over, whatever its own stop's timer says.
        assert!(o.exited("a", 10, code(0), now + secs(40), WALL).is_empty());
        assert_eq!(o.state("a"), Some(State::Stopped(Reason::Owner)));
        assert!(o.tick(now + QUIT_AFTER - secs(1)).is_empty());
        let out = o.tick(now + QUIT_AFTER);
        assert_eq!(kills(&out), ["b"]);
        assert!(o.tick(now + QUIT_AFTER + secs(1)).is_empty());
        assert!(!o.quit_done(now + QUIT_AFTER + secs(1)));
        assert!(
            o.exited("b", 11, code(1), now + QUIT_AFTER + secs(1), WALL)
                .is_empty()
        );
        assert!(o.quit_done(now + QUIT_AFTER + secs(1)));
        assert_eq!(o.state("c"), Some(State::Stopped(Reason::Owner)));
    }

    #[test]
    fn quit_closes_after_the_grace_without_exits() {
        let now = Instant::now();
        let mut o = Owned::new();
        let out = o.set_check(Some(Check::Accepted(config(vec![watcher("a", true)]))), now);
        start_all(&mut o, &out, 10, now);
        o.quit(now);
        assert!(!o.quit_done(now + QUIT_AFTER));
        assert!(o.quit_done(now + QUIT_AFTER + QUIT_GRACE));
    }

    #[test]
    fn quit_with_nothing_running_is_done_at_once() {
        let now = Instant::now();
        let mut o = Owned::new();
        assert!(!o.quit_done(now));
        assert!(o.quit(now).is_empty());
        assert!(o.quit_done(now));
    }

    #[test]
    fn a_start_reported_after_quit_is_stopped() {
        let now = Instant::now();
        let mut o = Owned::new();
        let out = o.set_check(Some(Check::Accepted(config(vec![watcher("a", true)]))), now);
        assert_eq!(starts(&out), names(&["a"]));
        o.quit(now);
        assert_eq!(stops(&o.started("a", 10, now)), ["a"]);
    }

    #[test]
    fn an_exit_of_another_process_is_ignored() {
        let now = Instant::now();
        let mut o = Owned::new();
        let out = o.set_check(Some(Check::Accepted(config(vec![watcher("a", true)]))), now);
        start_all(&mut o, &out, 10, now);
        assert!(o.exited("a", 99, code(9), now, WALL).is_empty());
        assert!(matches!(o.state("a"), Some(State::Running { .. })));
        assert!(o.seen("a").is_empty());
    }

    #[test]
    fn each_exit_keeps_the_state_just_after_it_newest_first() {
        let now = Instant::now();
        let mut o = Owned::new();
        let c = config(vec![watcher("a", true)]);
        let out = o.set_check(Some(Check::Accepted(c.clone())), now);
        start_all(&mut o, &out, 10, now);
        assert!(o.exited("a", 10, code(9), now + secs(1), WALL).is_empty());
        let first = Seen {
            pid: 10,
            code: Some(9),
            state: State::Backoff {
                at: now + secs(1) + policy::BACKOFF[0],
            },
            at: now + secs(1),
            wall: WALL,
        };
        assert_eq!(o.seen("a"), [first]);
        // The retry starts it; the next exit is the second failure.
        let t = now + secs(6);
        let out = o.tick(t);
        start_all(&mut o, &out, 11, t);
        o.exited("a", 11, code(64), t, WALL);
        let seen = o.seen("a");
        assert_eq!(seen.len(), 2);
        assert_eq!(seen[0].pid, 11);
        assert_eq!(seen[0].state, State::Stopped(Reason::Error));
        assert_eq!(seen[1], first);
        // At most `EXITS_KEPT`.
        for i in 0..model::EXITS_KEPT as u32 + 3 {
            o.start("a", t);
            o.started("a", 100 + i, t);
            o.exited("a", 100 + i, code(64), t, WALL);
        }
        assert_eq!(o.seen("a").len(), model::EXITS_KEPT);
        assert_eq!(o.seen("a")[0].pid, 100 + model::EXITS_KEPT as u32 + 2);
        assert!(o.seen("b").is_empty());
        assert_eq!(o.watcher("a"), Some(&c.watchers[0]));
        assert_eq!(o.cq(), Some(Path::new("C:/bin/cq.exe")));
    }

    #[test]
    fn a_name_removed_and_added_back_keeps_its_seen_exits() {
        let now = Instant::now();
        let mut o = Owned::new();
        let c = config(vec![watcher("a", true)]);
        let out = o.set_check(Some(Check::Accepted(c.clone())), now);
        start_all(&mut o, &out, 10, now);
        o.exited("a", 10, code(64), now, WALL);
        assert_eq!(o.seen("a").len(), 1);
        // Removed while stopped: the entry goes at once.
        o.accept(Some(config(Vec::new())), now);
        assert!(!o.contains("a"));
        assert!(o.seen("a").is_empty());
        // Added back, even changed: the old exit keeps its action.
        let mut w = watcher("a", false);
        w.id = "thread-new".to_owned();
        o.accept(Some(config(vec![w])), now);
        let seen = o.seen("a");
        assert_eq!(seen.len(), 1);
        assert_eq!(seen[0].pid, 10);
        assert_eq!(seen[0].state, State::Stopped(Reason::Error));
    }

    #[test]
    fn exit_7_waits_for_a_scan_without_the_sleep_flag() {
        let now = Instant::now();
        let mut o = Owned::new();
        let out = o.set_check(Some(Check::Accepted(config(vec![watcher("a", true)]))), now);
        start_all(&mut o, &out, 10, now);
        assert!(o.exited("a", 10, code(7), now, WALL).is_empty());
        let asleep: BTreeSet<String> = ["a".to_owned()].into();
        assert!(o.scanned(asleep, now + secs(2)).is_empty());
        // Ticks between scans never end the wait.
        assert!(o.tick(now + secs(10)).is_empty());
        let out = o.scanned(BTreeSet::new(), now + secs(12));
        assert_eq!(starts(&out), names(&["a"]));
    }

    #[test]
    fn a_failing_accepted_copy_blocks_starts_but_keeps_the_entries() {
        let now = Instant::now();
        let mut o = Owned::new();
        let c = config(vec![watcher("a", true), watcher("b", true)]);
        let out = o.set_check(Some(Check::Accepted(c.clone())), now);
        start_all(&mut o, &out, 10, now);
        // The copy is there but fails the config check: no stop, no removal.
        let failing = Check::Changed(Change {
            hash: Some("h".to_owned()),
            first_run: false,
            accepted: None,
            current: Some(c.clone()),
            error: None,
            lines: Vec::new(),
        });
        assert!(o.set_check(Some(failing), now).is_empty());
        assert_eq!(o.names(), ["a", "b"]);
        assert!(matches!(o.state("a"), Some(State::Running { .. })));
        // A failed watcher waits while the copy fails.
        assert!(o.exited("b", 11, code(9), now + secs(1), WALL).is_empty());
        assert!(o.tick(now + secs(10)).is_empty());
        // It passes again: the retry goes ahead; `a` was never touched.
        let out = o.set_check(Some(Check::Accepted(c)), now + secs(12));
        assert_eq!(starts(&out), names(&["b"]));
        assert!(matches!(o.state("a"), Some(State::Running { .. })));
    }

    #[test]
    fn stop_needs_no_check() {
        let now = Instant::now();
        let mut o = Owned::new();
        let out = o.set_check(Some(Check::Accepted(config(vec![watcher("a", true)]))), now);
        start_all(&mut o, &out, 10, now);
        // The next check fails: Stop stays on, the start buttons go off.
        assert!(o.set_check(None, now).is_empty());
        assert_eq!(
            o.buttons("a"),
            Buttons {
                stop: true,
                ..Buttons::default()
            }
        );
        assert_eq!(stops(&o.stop("a", now)), ["a"]);
    }

    #[test]
    fn restart_now_is_off_while_a_waiting_change_blocks_the_entry() {
        let now = Instant::now();
        let mut o = Owned::new();
        let c = config(vec![watcher("a", true)]);
        let out = o.set_check(Some(Check::Accepted(c.clone())), now);
        start_all(&mut o, &out, 10, now);
        let mut a2 = watcher("a", true);
        a2.id = "new".to_owned();
        let blocked = changed(Some(c.clone()), Some(config(vec![a2])));
        assert!(o.set_check(Some(blocked), now).is_empty());
        let b = o.buttons("a");
        assert!(b.stop && !b.restart, "{b:?}");
        // Pressed anyway: nothing stops.
        assert!(o.restart_now("a", now).is_empty());
        assert!(matches!(o.state("a"), Some(State::Running { .. })));
        // Reverted: on again.
        o.set_check(Some(Check::Accepted(c)), now);
        assert!(o.buttons("a").restart);
    }

    #[test]
    fn accept_starts_a_failed_changed_entry_fresh() {
        let now = Instant::now();
        let mut o = Owned::new();
        let c = config(vec![watcher("a", false), watcher("b", true)]);
        let out = o.set_check(Some(Check::Accepted(c)), now);
        let out = start_all(&mut o, &out, 10, now);
        assert!(out.is_empty());
        let out = o.start("a", now);
        start_all(&mut o, &out, 20, now);
        // `a` stopped on an error; `b` waits for a retry.
        assert!(o.exited("a", 20, code(64), now + secs(1), WALL).is_empty());
        assert_eq!(o.state("a"), Some(State::Stopped(Reason::Error)));
        assert!(o.exited("b", 10, code(9), now + secs(1), WALL).is_empty());
        assert!(matches!(o.state("b"), Some(State::Backoff { .. })));
        let (mut a2, mut b2) = (watcher("a", false), watcher("b", true));
        a2.id = "new".to_owned();
        b2.id = "new".to_owned();
        let out = o.accept(Some(config(vec![a2, b2])), now + secs(2));
        assert_eq!(starts(&out), names(&["a", "b"]));
        start_all(&mut o, &out, 30, now + secs(2));
        // The backoff starts again from the first step.
        assert!(o.exited("b", 31, code(9), now + secs(3), WALL).is_empty());
        assert_eq!(o.next_due(), Some(now + secs(3) + secs(5)));
    }

    #[test]
    fn an_entry_added_back_while_its_stop_runs_starts_at_the_exit() {
        let now = Instant::now();
        let mut o = Owned::new();
        let c = config(vec![watcher("a", false)]);
        let out = o.set_check(Some(Check::Accepted(c.clone())), now);
        assert!(out.is_empty());
        let out = o.start("a", now);
        start_all(&mut o, &out, 10, now);
        // Removed, then added back before it exits.
        assert_eq!(stops(&o.accept(Some(config(vec![])), now)), ["a"]);
        assert!(o.accept(Some(c), now).is_empty());
        assert_eq!(o.buttons("a"), Buttons::default());
        let out = o.exited("a", 10, code(0), now + secs(1), WALL);
        assert_eq!(starts(&out), names(&["a"]));
        assert!(o.contains("a"));
    }

    #[test]
    fn an_owner_stopped_entry_added_back_stays_stopped() {
        let now = Instant::now();
        let mut o = Owned::new();
        let c = config(vec![watcher("a", true)]);
        let out = o.set_check(Some(Check::Accepted(c.clone())), now);
        start_all(&mut o, &out, 10, now);
        assert_eq!(stops(&o.stop("a", now)), ["a"]);
        // Removed and added back while the owner's stop runs (the second
        // Stop is a no-op for the supervisor).
        assert_eq!(stops(&o.accept(Some(config(vec![])), now)), ["a"]);
        assert!(starts(&o.accept(Some(c.clone()), now)).is_empty());
        assert!(o.exited("a", 10, code(0), now + secs(1), WALL).is_empty());
        assert_eq!(o.state("a"), Some(State::Stopped(Reason::Owner)));
        // Not stopped by the owner: removed, added back, removed and added
        // back again still starts at the exit.
        let out = o.start("a", now + secs(2));
        start_all(&mut o, &out, 20, now + secs(2));
        for config in [config(vec![]), c.clone(), config(vec![]), c] {
            o.accept(Some(config), now + secs(2));
        }
        let out = o.exited("a", 20, code(0), now + secs(3), WALL);
        assert_eq!(starts(&out), names(&["a"]));
    }

    #[test]
    fn accept_before_the_check_that_shows_it_starts_new_entries() {
        let now = Instant::now();
        let mut o = Owned::new();
        let old = config(vec![watcher("a", false)]);
        assert!(o.set_check(Some(Check::Accepted(old)), now).is_empty());
        let new = config(vec![watcher("a", false), watcher("b", true)]);
        // The order main.rs keeps: Accept, then the check of the new copy.
        let out = o.accept(Some(new.clone()), now);
        assert_eq!(starts(&out), names(&["b"]));
        assert!(o.set_check(Some(Check::Accepted(new)), now).is_empty());
    }

    #[test]
    fn rows_and_names_follow_the_entries() {
        let now = Instant::now();
        let mut o = Owned::new();
        o.set_check(
            Some(Check::Accepted(config(vec![
                watcher("b", false),
                watcher("a", false),
            ]))),
            now,
        );
        assert_eq!(o.names(), ["a", "b"]);
        let rows = o.rows();
        assert_eq!(rows[0].name, "a");
        assert_eq!(rows[0].mode, Mode::Codex);
        assert_eq!(rows[0].state, State::Stopped(Reason::NotStarted));
    }

    /// Fail the running `names` (name and PID) with exit 9, and each
    /// retry, until `done` holds for every one of them. They fail in
    /// step, so each tick starts them all.
    fn fail_until(
        o: &mut Owned,
        names: &[(&str, u32)],
        now: Instant,
        done: impl Fn(State) -> bool,
    ) {
        let mut at = now;
        let mut pid = 100;
        for (name, first) in names {
            o.exited(name, *first, code(9), at, WALL);
        }
        for _ in 0..50 {
            if names.iter().all(|(n, _)| o.state(n).is_some_and(&done)) {
                return;
            }
            at += secs(3600);
            for (name, _) in starts(&o.tick(at)) {
                pid += 1;
                o.started(&name, pid, at);
                o.exited(&name, pid, code(9), at, WALL);
            }
        }
        panic!(
            "{:?}",
            names.iter().map(|(n, _)| o.state(n)).collect::<Vec<_>>()
        );
    }

    /// The tray's **Restart failing watchers** (`tray::failing`).
    #[test]
    fn tray_failing_lists_only_failing_entries() {
        let now = Instant::now();
        let mut o = Owned::new();
        let c = config(vec![
            watcher("failing", true),
            watcher("error", true),
            watcher("gave-up", true),
            watcher("owner", true),
            watcher("held", true),
            watcher("gone", true),
        ]);
        let out = o.set_check(Some(Check::Accepted(c)), now);
        // PIDs by name: error 10, failing 11, gave-up 12, gone 13, held
        // 14, owner 15.
        start_all(&mut o, &out, 10, now);
        o.exited("error", 10, code(64), now, WALL);
        assert_eq!(o.state("error"), Some(State::Stopped(Reason::Error)));
        fail_until(&mut o, &[("gave-up", 12)], now, |s| {
            s == State::Stopped(Reason::GaveUp)
        });
        fail_until(&mut o, &[("failing", 11), ("gone", 13)], now, |s| {
            matches!(s, State::Failing { .. })
        });
        o.exited("held", 14, code(5), now, WALL);
        assert_eq!(o.state("held"), Some(State::HeldElsewhere));
        o.stop("owner", now);
        o.exited("owner", 15, code(0), now, WALL);
        assert_eq!(o.state("owner"), Some(State::Stopped(Reason::Owner)));
        assert_eq!(
            crate::tray::failing(&o),
            ["error", "failing", "gave-up", "gone"]
        );
        // A removed entry is left out.
        let c = config(vec![
            watcher("failing", true),
            watcher("error", true),
            watcher("gave-up", true),
            watcher("owner", true),
            watcher("held", true),
        ]);
        o.accept(Some(c), now);
        assert_eq!(crate::tray::failing(&o), ["error", "failing", "gave-up"]);
    }

    /// The tray's **Stop all owned watchers** (`tray::stoppable`).
    #[test]
    fn tray_stoppable_lists_entries_that_run_or_wait() {
        let now = Instant::now();
        let mut o = Owned::new();
        let c = config(vec![
            watcher("asleep", true),
            watcher("backoff", true),
            watcher("running", true),
            watcher("starting", true),
            watcher("stopped", true),
            watcher("stopping", true),
        ]);
        let out = o.set_check(Some(Check::Accepted(c)), now);
        // Every entry but `starting` is reported as started; PIDs by
        // name: asleep 10, backoff 11, running 12, stopped 13, stopping 14.
        for (pid, name) in ["asleep", "backoff", "running", "stopped", "stopping"]
            .into_iter()
            .enumerate()
        {
            assert!(starts(&out).iter().any(|(n, _)| n == name));
            o.started(name, 10 + pid as u32, now);
        }
        assert_eq!(o.state("starting"), Some(State::Starting));
        o.exited("asleep", 10, code(7), now, WALL);
        assert!(matches!(o.state("asleep"), Some(State::Asleep { .. })));
        o.exited("backoff", 11, code(9), now, WALL);
        assert!(matches!(o.state("backoff"), Some(State::Backoff { .. })));
        o.stop("stopped", now);
        o.exited("stopped", 13, code(0), now, WALL);
        assert_eq!(o.state("stopped"), Some(State::Stopped(Reason::Owner)));
        o.stop("stopping", now);
        assert!(matches!(o.state("stopping"), Some(State::Stopping { .. })));
        assert_eq!(
            crate::tray::stoppable(&o),
            ["asleep", "backoff", "running", "starting"]
        );
    }

    /// The decisions carried out by a real supervisor, as `main.rs` does.
    /// A batch file stands in for `cq`: it prints its arguments as a `cq`
    /// line and runs on or exits, so no test runs `cq watch`.
    #[cfg(windows)]
    mod windows {
        use super::*;
        use crate::supervisor::{self, Event, Options, Running, Supervisor};
        use cq::Root;
        use std::collections::HashMap;
        use std::ffi::OsString;
        use std::fs;
        use std::path::Path;
        use std::sync::mpsc::{self, Receiver};

        /// With backslashes: cmd.exe misreads its own path written with
        /// forward slashes.
        const CMD: &str = r"C:\Windows\System32\cmd.exe";
        /// Long enough for a slow CI runner; the tests end long before.
        const WAIT: Duration = Duration::from_secs(20);

        struct Host {
            owned: Owned,
            sup: Supervisor,
            events: Receiver<Event>,
            root: Root,
            /// Dropped at the end, also on a failure: the jobs close and
            /// end every child.
            procs: HashMap<String, Running>,
            spawned: usize,
        }

        impl Host {
            fn new(dir: &Path) -> Host {
                let (tx, events) = mpsc::channel();
                // The helper fails, so a stop ends the job at once. A real
                // Ctrl+Break is in `tests/send_break.rs`.
                let options = Options {
                    helper: [CMD, "/c", "exit 1"].iter().map(OsString::from).collect(),
                    stop_after: supervisor::STOP_AFTER,
                };
                Host {
                    owned: Owned::new(),
                    sup: Supervisor::new(dir, options, tx),
                    events,
                    root: Root::at(dir.join("root")),
                    procs: HashMap::new(),
                    spawned: 0,
                }
            }

            fn run(&mut self, commands: Vec<Command>, now: Instant) {
                let mut queue = std::collections::VecDeque::from(commands);
                while let Some(command) = queue.pop_front() {
                    match command {
                        Command::Start {
                            name,
                            cq,
                            watcher,
                            takeover,
                        } => {
                            let command = supervisor::command(&cq, &watcher, &self.root, takeover);
                            match self.sup.spawn(&name, command) {
                                Ok(running) => {
                                    self.spawned += 1;
                                    let pid = running.pid();
                                    self.procs.insert(name.clone(), running);
                                    queue.extend(self.owned.started(&name, pid, now));
                                }
                                Err(e) => {
                                    queue.extend(self.owned.start_failed(&name, e.to_string(), now))
                                }
                            }
                        }
                        Command::Stop { name } => self.procs[&name].stop(),
                        Command::Kill { name } => self.procs[&name].kill().unwrap(),
                    }
                }
            }

            /// Wait for the next exit and pass it on at `now`.
            fn exit(&mut self, now: Instant) -> Event {
                let event = self.events.recv_timeout(WAIT).expect("an exit");
                self.procs.remove(&event.name);
                let commands =
                    self.owned
                        .exited(&event.name, event.pid, event.exit.clone(), now, WALL);
                self.run(commands, now);
                event
            }
        }

        /// A config whose `cq` is a batch file in `dir` with `body`.
        fn config_with(dir: &Path, body: &str, names: &[&str]) -> Config {
            let cq = dir.join("cq.cmd");
            fs::write(&cq, format!("@echo off\r\necho cq: args %*\r\n{body}\r\n")).unwrap();
            let watchers = names
                .iter()
                .map(|n| Watcher {
                    bin: PathBuf::from(CMD),
                    cwd: dir.to_owned(),
                    ..watcher(n, true)
                })
                .collect();
            Config { cq, watchers }
        }

        #[test]
        fn quit_stops_real_watchers() {
            let t = tempfile::tempdir().unwrap();
            let mut h = Host::new(t.path());
            let c = config_with(t.path(), "ping -n 60 127.0.0.1 >nul", &["t-a", "t-b"]);
            let now = Instant::now();
            let out = h.owned.set_check(Some(Check::Accepted(c)), now);
            h.run(out, now);
            assert_eq!(h.spawned, 2);
            assert!(h.events.recv_timeout(Duration::from_millis(300)).is_err());
            let start = Instant::now();
            let out = h.owned.quit(now);
            h.run(out, now);
            let mut ended = vec![h.exit(now).name, h.exit(now).name];
            ended.sort();
            assert_eq!(ended, ["t-a", "t-b"]);
            assert!(h.owned.quit_done(now));
            assert!(h.procs.is_empty());
            assert!(start.elapsed() < WAIT);
            assert_eq!(h.owned.state("t-a"), Some(State::Stopped(Reason::Owner)));
        }

        #[test]
        fn a_failed_watcher_starts_again_after_the_backoff() {
            let t = tempfile::tempdir().unwrap();
            let mut h = Host::new(t.path());
            let c = config_with(t.path(), "exit /b 9", &["t-a"]);
            let now = Instant::now();
            let out = h.owned.set_check(Some(Check::Accepted(c)), now);
            h.run(out, now);
            let event = h.exit(now);
            assert_eq!(event.exit.code, Some(9));
            assert_eq!(h.spawned, 1);
            let out = h.owned.tick(now + Duration::from_secs(5));
            h.run(out, now + Duration::from_secs(5));
            assert_eq!(h.spawned, 2);
            assert_eq!(h.exit(now + Duration::from_secs(6)).exit.code, Some(9));
        }

        #[test]
        fn take_over_passes_takeover_to_one_start() {
            let t = tempfile::tempdir().unwrap();
            let mut h = Host::new(t.path());
            let c = config_with(t.path(), "exit /b 5", &["t-a"]);
            let now = Instant::now();
            let out = h.owned.set_check(Some(Check::Accepted(c)), now);
            h.run(out, now);
            let first = h.exit(now).exit.line.unwrap();
            assert!(
                first.starts_with("cq: args watch --as t-a --to-codex"),
                "{first}"
            );
            assert!(!first.contains("--takeover"), "{first}");
            assert_eq!(h.owned.state("t-a"), Some(State::HeldElsewhere));
            let out = h.owned.take_over("t-a", now);
            h.run(out, now);
            let second = h.exit(now).exit.line.unwrap();
            assert!(second.ends_with("--takeover"), "{second}");
            assert_eq!(h.owned.state("t-a"), Some(State::HeldElsewhere));
        }
    }
}
