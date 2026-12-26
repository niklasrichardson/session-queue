//! Toasts, as pure rules: which rows toast, when, and what the toast says,
//! and the app's own AppUserModelID. The app (`toast.rs` in the binary)
//! registers the ID and shows the toasts, on Windows only; the rules are
//! tested here on every platform.
//!
//! A row toasts when it enters an alert, at most once per state change:
//! an owned watcher that is `failing`, stopped on an error, gave up, or
//! `held elsewhere`; or a session's inbox watcher that this run saw go
//! from running to stale (`Row::went_stale`). A failing spell toasts
//! `failing` once, however often the app retries in it, and once more if
//! it then stops (owner decision Q5 (a)). `other` rows (a `codex` or `agy`
//! name not in the config) never toast, though the model marks them
//! stale too. Nothing toasts in the resume grace after the PC wakes.

use std::collections::BTreeMap;
use std::time::Instant;

use cq::members::Mode;

use crate::model::{Listing, Owner, Row, State};
use crate::policy::{self, Reason};

/// cq-tray's AppUserModelID: the sender of its toasts.
pub const APP_ID: &str = "cq.Tray";

/// The sender name Windows shows on the toasts.
pub const DISPLAY_NAME: &str = "cq";

/// The key, under `HKEY_CURRENT_USER`, that registers `APP_ID` for an
/// unpackaged app. Deleting it undoes the registration.
pub fn registry_key() -> String {
    format!(r"Software\Classes\AppUserModelId\{APP_ID}")
}

/// The string values the app writes under `registry_key()`.
pub fn registry_values() -> [(&'static str, &'static str); 1] {
    [("DisplayName", DISPLAY_NAME)]
}

/// Why a row toasts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Alert {
    /// An owned watcher failed 3 times or more in a row.
    Failing,
    /// An owned watcher stopped on an error the owner must look at (exit
    /// 64 or 70, or 11 in another conversation). The app does not
    /// restart it. Phase 1 owns no broker, so this is its "needs review".
    StoppedOnError,
    /// An owned watcher was failing for 4 hours; the app stopped retrying
    /// (owner decision Q5 (a): one toast at `failing`, one when it stops).
    GaveUp,
    /// An owned watcher exited 5: another process holds the name.
    HeldElsewhere,
    /// A session's inbox watcher that this run saw running is now stale.
    WentStale,
}

/// Whether a stale row may toast: a session's watcher in inbox mode, as
/// the plan says (S12). Not `monitor` or `agy-session`, and never `other`.
pub fn stale_toasts(row: &Row) -> bool {
    row.owner == Owner::Session && row.mode == Mode::Inbox
}

/// The alert a row is in, if any.
pub fn alert(row: &Row) -> Option<Alert> {
    use policy::State as P;
    match (row.owner, row.state) {
        (Owner::App, State::Owned(s)) => match s {
            P::Failing { .. } => Some(Alert::Failing),
            P::Stopped(Reason::Error) => Some(Alert::StoppedOnError),
            P::Stopped(Reason::GaveUp) => Some(Alert::GaveUp),
            P::HeldElsewhere => Some(Alert::HeldElsewhere),
            _ => None,
        },
        // Only a row this run saw running: one already stale at the first
        // scan has no `went_stale`.
        (_, State::Stale) if stale_toasts(row) && row.went_stale.is_some() => {
            Some(Alert::WentStale)
        }
        _ => None,
    }
}

/// One toast to show.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Toast {
    /// The row's name; a click opens the window on it.
    pub name: String,
    pub alert: Alert,
    /// The session's working folder, for a stale row.
    pub folder: Option<String>,
}

impl Toast {
    /// The toast's first line.
    pub fn title(&self) -> String {
        let what = match self.alert {
            Alert::Failing => "failing",
            Alert::StoppedOnError => "stopped (error)",
            Alert::GaveUp => "gave up",
            Alert::HeldElsewhere => "held elsewhere",
            Alert::WentStale => "stale",
        };
        format!("{} {what}", self.name)
    }

    /// The toast's second line: what happened and what to do.
    pub fn text(&self) -> String {
        match self.alert {
            Alert::Failing => format!(
                "It failed {} times in a row. The app keeps retrying, up to {} min apart.",
                policy::FAILING_AFTER,
                policy::BACKOFF[policy::BACKOFF.len() - 1].as_secs() / 60
            ),
            Alert::StoppedOnError => {
                "It stopped on an error. The app will not restart it; see its detail.".to_owned()
            }
            Alert::GaveUp => format!(
                "Failing for {} hours: the app stopped retrying. Use Restart now.",
                policy::FAILING_FOR.as_secs() / 3600
            ),
            Alert::HeldElsewhere => {
                "Another process holds the name. Use Take over to run it here.".to_owned()
            }
            Alert::WentStale => match &self.folder {
                Some(f) => format!("Its watcher stopped. Run /cq-start in the session in {f}."),
                None => "Its watcher stopped. Run /cq-start in its session.".to_owned(),
            },
        }
    }
}

/// What has toasted for one row.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct Known {
    /// The row's last alert that toasted (or counts as shown). Kept while
    /// the row is in no alert inside a failing spell, so a retry that
    /// fails again does not toast again.
    alert: Option<Alert>,
    /// The failing spell (`Policy::failing_since`) whose `failing` toasted.
    failing: Option<Instant>,
}

/// Remembers what each row toasted for, between scans.
#[derive(Debug, Default)]
pub struct Notifier {
    known: BTreeMap<String, Known>,
}

impl Notifier {
    pub fn new() -> Notifier {
        Notifier::default()
    }

    /// The toasts for one scan's rows: one for each row that entered an
    /// alert since the last scan. `failing_since` gives an owned row's
    /// failing spell (`Owned::failing_since`), `None` for other rows.
    ///
    /// Within a failing spell, `failing` toasts once: starting, running,
    /// sleeping or a sign-out in between forget nothing. A stop that
    /// follows (stopped on an error, gave up) toasts once more. Once the
    /// policy forgets the failures, the row starts afresh. Outside a
    /// spell, a row that leaves its alert, or the listing, is forgotten, so
    /// its next alert toasts again.
    ///
    /// In the resume grace nothing toasts; a row still in a new alert once
    /// the grace ends toasts then. With `mute` (the Windows session ends,
    /// owner decision Q7 (a)) nothing toasts, and the alerts count as
    /// shown, so they never come later.
    pub fn update(
        &mut self,
        listing: &Listing,
        failing_since: impl Fn(&str) -> Option<Instant>,
        mute: bool,
    ) -> Vec<Toast> {
        let mut known = BTreeMap::new();
        let mut toasts = Vec::new();
        for row in &listing.rows {
            let spell = failing_since(&row.name);
            let mut k = self.known.get(&row.name).copied().unwrap_or_default();
            // The spell whose `failing` toasted is over: start afresh.
            if k.failing.is_some() && k.failing != spell {
                k = Known::default();
            }
            match alert(row) {
                None if spell.is_none() => k = Known::default(),
                // In a failing spell between retries: keep what toasted.
                None => {}
                Some(a) => {
                    let fresh = match (a, spell) {
                        (Alert::Failing, Some(_)) => k.failing != spell,
                        _ => k.alert != Some(a),
                    };
                    let shown = Known {
                        alert: Some(a),
                        failing: if a == Alert::Failing {
                            spell
                        } else {
                            k.failing
                        },
                    };
                    if !fresh || mute {
                        k = shown;
                    } else if !listing.resume_grace {
                        k = shown;
                        toasts.push(Toast {
                            name: row.name.clone(),
                            alert: a,
                            folder: row.folder.clone(),
                        });
                    }
                    // Else held back: `k` stays as it was, so the alert
                    // toasts after the grace if the row is still in it.
                }
            }
            if k != Known::default() {
                known.insert(row.name.clone(), k);
            }
        }
        self.known = known;
        toasts
    }
}

/// Split `toasts` by the owner's switches (`Settings::toasts`): the ones
/// to show, and the ones a switch turned off. The notifier counts both as
/// shown, so turning a switch on later brings no old toast.
pub fn split(toasts: Vec<Toast>, allows: impl Fn(Alert) -> bool) -> (Vec<Toast>, Vec<Toast>) {
    toasts.into_iter().partition(|t| allows(t.alert))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Kind;
    use cq::members::Mode;
    use cq::status;
    use jiff::Timestamp;
    use policy::State as P;
    use std::time::Instant;

    fn row(name: &str, owner: Owner, mode: Mode, state: State) -> Row {
        Row {
            name: name.to_owned(),
            owner,
            kind: Kind::of(mode),
            mode,
            state,
            went_stale: None,
            line: String::new(),
            heartbeat_age: None,
            pid: None,
            version: None,
            outdated: false,
            folder: Some(format!("D:/x/{name}")),
            exits: Vec::new(),
        }
    }

    fn owned(name: &str, state: P) -> Row {
        row(name, Owner::App, Mode::Codex, State::Owned(state))
    }

    /// A session row: stale, and seen going stale in this run if `went`.
    fn session(name: &str, mode: Mode, state: State, went: bool) -> Row {
        let mut r = row(name, Owner::Session, mode, state);
        r.went_stale = went.then(|| Timestamp::from_second(1_800_000_000).unwrap());
        r
    }

    fn listing(rows: Vec<Row>, grace: bool) -> Listing {
        Listing {
            rows,
            unreadable: 0,
            resume_grace: grace,
            paused: false,
        }
    }

    fn names(toasts: &[Toast]) -> Vec<(&str, Alert)> {
        toasts.iter().map(|t| (t.name.as_str(), t.alert)).collect()
    }

    #[test]
    fn which_rows_qualify() {
        let now = Instant::now();
        let alerts = [
            (owned("a", P::Failing { at: now }), Some(Alert::Failing)),
            (
                owned("a", P::Stopped(Reason::Error)),
                Some(Alert::StoppedOnError),
            ),
            (owned("a", P::Stopped(Reason::GaveUp)), Some(Alert::GaveUp)),
            (owned("a", P::HeldElsewhere), Some(Alert::HeldElsewhere)),
            (owned("a", P::Running { since: now }), None),
            (owned("a", P::Backoff { at: now }), None),
            (owned("a", P::Starting), None),
            (owned("a", P::Stopping { since: now }), None),
            (owned("a", P::Stopped(Reason::Owner)), None),
            (owned("a", P::Stopped(Reason::NotStarted)), None),
            (owned("a", P::Stopped(Reason::NoRestart)), None),
            // Q7 (a): the exits of a sign-out never toast.
            (owned("a", P::Stopped(Reason::SessionEnd)), None),
            (
                owned(
                    "a",
                    P::Asleep {
                        resume_at: None,
                        since: now,
                        seen: true,
                    },
                ),
                None,
            ),
            // A session's inbox watcher, once seen going stale.
            (
                session("s", Mode::Inbox, State::Stale, true),
                Some(Alert::WentStale),
            ),
            // Stale at the first scan, or never seen running: no toast.
            (session("s", Mode::Inbox, State::Stale, false), None),
            (
                session(
                    "s",
                    Mode::Inbox,
                    State::Status(status::State::Stopped),
                    false,
                ),
                None,
            ),
            (
                session(
                    "s",
                    Mode::Inbox,
                    State::Status(status::State::Running),
                    false,
                ),
                None,
            ),
        ];
        for (r, want) in &alerts {
            assert_eq!(alert(r), *want, "{} {:?}", r.name, r.state);
        }
        // Only inbox mode: not `monitor` or `agy-session` (plan, S12).
        for mode in [Mode::Monitor, Mode::AgySession] {
            let r = session("s", mode, State::Stale, true);
            assert!(!stale_toasts(&r));
            assert_eq!(alert(&r), None, "{mode:?}");
        }
        assert!(stale_toasts(&session("s", Mode::Inbox, State::Stale, true)));
        // `other` rows never toast, though the model marks them stale.
        for mode in [Mode::Codex, Mode::Agy] {
            let mut r = row("o", Owner::Other, mode, State::Stale);
            r.went_stale = Some(Timestamp::from_second(1_800_000_000).unwrap());
            assert_eq!(alert(&r), None);
        }
    }

    /// An update with no failing spells and no mute.
    fn plain(n: &mut Notifier, l: &Listing) -> Vec<Toast> {
        n.update(l, |_| None, false)
    }

    /// One owned row `a` in `state`, in the failing spell `spell`.
    fn step(n: &mut Notifier, state: P, spell: Option<Instant>) -> Vec<(String, Alert)> {
        n.update(&listing(vec![owned("a", state)], false), |_| spell, false)
            .into_iter()
            .map(|t| (t.name, t.alert))
            .collect()
    }

    fn one(alert: Alert) -> Vec<(String, Alert)> {
        vec![("a".to_owned(), alert)]
    }

    #[test]
    fn once_per_state_change() {
        let mut n = Notifier::new();
        let t0 = Instant::now();
        let t1 = t0 + std::time::Duration::from_secs(1800);
        let spell = Some(t0);
        assert!(step(&mut n, P::Running { since: t0 }, None).is_empty());
        assert_eq!(
            step(&mut n, P::Failing { at: t0 }, spell),
            one(Alert::Failing)
        );
        // Still failing, with a new retry time: no second toast.
        assert!(step(&mut n, P::Failing { at: t1 }, spell).is_empty());
        // Failing, then gave up: a new state, one more toast (Q5 (a)).
        let gave_up = P::Stopped(Reason::GaveUp);
        assert_eq!(step(&mut n, gave_up, spell), one(Alert::GaveUp));
        assert!(step(&mut n, gave_up, spell).is_empty());
        // The owner's start forgets the failures: a new spell toasts.
        assert!(step(&mut n, P::Starting, None).is_empty());
        assert!(step(&mut n, P::Running { since: t1 }, None).is_empty());
        assert_eq!(
            step(&mut n, P::Failing { at: t1 }, Some(t1)),
            one(Alert::Failing)
        );
    }

    #[test]
    fn a_retry_in_a_failing_spell_does_not_toast_again() {
        let mut n = Notifier::new();
        let t0 = Instant::now();
        let spell = Some(t0);
        assert_eq!(
            step(&mut n, P::Failing { at: t0 }, spell),
            one(Alert::Failing)
        );
        // Each retry starts, runs, maybe stops, and fails again.
        for _ in 0..10 {
            assert!(step(&mut n, P::Starting, spell).is_empty());
            assert!(step(&mut n, P::Running { since: t0 }, spell).is_empty());
            assert!(step(&mut n, P::Stopping { since: t0 }, spell).is_empty());
            assert!(step(&mut n, P::Failing { at: t0 }, spell).is_empty());
        }
        // Then it stops: exactly one more toast.
        assert_eq!(
            step(&mut n, P::Stopped(Reason::GaveUp), spell),
            one(Alert::GaveUp)
        );
        assert!(step(&mut n, P::Stopped(Reason::GaveUp), spell).is_empty());
    }

    #[test]
    fn failing_then_asleep_and_back_does_not_toast_again() {
        let mut n = Notifier::new();
        let t0 = Instant::now();
        let spell = Some(t0);
        assert_eq!(
            step(&mut n, P::Failing { at: t0 }, spell),
            one(Alert::Failing)
        );
        let asleep = P::Asleep {
            resume_at: Some(t0),
            since: t0,
            seen: true,
        };
        assert!(step(&mut n, asleep, spell).is_empty());
        assert!(step(&mut n, P::Failing { at: t0 }, spell).is_empty());
        // A stop on an error after it: one more toast.
        assert_eq!(
            step(&mut n, P::Stopped(Reason::Error), spell),
            one(Alert::StoppedOnError)
        );
    }

    #[test]
    fn a_cancelled_shutdown_does_not_toast_again() {
        let mut n = Notifier::new();
        let t0 = Instant::now();
        let spell = Some(t0);
        assert_eq!(
            step(&mut n, P::Failing { at: t0 }, spell),
            one(Alert::Failing)
        );
        assert!(step(&mut n, P::Stopped(Reason::SessionEnd), spell).is_empty());
        assert!(step(&mut n, P::Failing { at: t0 }, spell).is_empty());
        assert_eq!(
            step(&mut n, P::Stopped(Reason::GaveUp), spell),
            one(Alert::GaveUp)
        );
    }

    #[test]
    fn muted_toasts_are_dropped_and_count_as_shown() {
        let mut n = Notifier::new();
        let t0 = Instant::now();
        let rows = vec![
            owned("a", P::Failing { at: t0 }),
            session("s", Mode::Inbox, State::Stale, true),
        ];
        let spells = |name: &str| (name == "a").then_some(t0);
        assert!(
            n.update(&listing(rows.clone(), false), spells, true)
                .is_empty()
        );
        // After the mute, the same alerts never come.
        assert!(n.update(&listing(rows, false), spells, false).is_empty());
        // A new state after the mute toasts as usual.
        let gave_up = vec![owned("a", P::Stopped(Reason::GaveUp))];
        assert_eq!(
            names(&n.update(&listing(gave_up, false), spells, false)),
            [("a", Alert::GaveUp)]
        );
    }

    #[test]
    fn each_row_toasts_on_its_own() {
        let mut n = Notifier::new();
        let rows = vec![
            owned("a", P::HeldElsewhere),
            owned("b", P::Stopped(Reason::Error)),
            session("c", Mode::Inbox, State::Stale, true),
            session("d", Mode::Inbox, State::Stale, false),
        ];
        let toasts = plain(&mut n, &listing(rows.clone(), false));
        assert_eq!(
            names(&toasts),
            [
                ("a", Alert::HeldElsewhere),
                ("b", Alert::StoppedOnError),
                ("c", Alert::WentStale)
            ]
        );
        assert_eq!(toasts[2].folder.as_deref(), Some("D:/x/c"));
        assert!(plain(&mut n, &listing(rows, false)).is_empty());
    }

    #[test]
    fn stale_toasts_only_after_running() {
        let mut n = Notifier::new();
        // Already stale at the first scan: shown stale, never toasts.
        let old = session("lead", Mode::Inbox, State::Stale, false);
        assert!(plain(&mut n, &listing(vec![old.clone()], false)).is_empty());
        assert!(plain(&mut n, &listing(vec![old], false)).is_empty());
        // It runs, then goes stale: one toast.
        let running = session(
            "lead",
            Mode::Inbox,
            State::Status(status::State::Running),
            false,
        );
        assert!(plain(&mut n, &listing(vec![running.clone()], false)).is_empty());
        let stale = session("lead", Mode::Inbox, State::Stale, true);
        assert_eq!(
            names(&plain(&mut n, &listing(vec![stale.clone()], false))),
            [("lead", Alert::WentStale)]
        );
        assert!(plain(&mut n, &listing(vec![stale.clone()], false)).is_empty());
        // Runs again and goes stale again: one more.
        assert!(plain(&mut n, &listing(vec![running], false)).is_empty());
        assert_eq!(
            names(&plain(&mut n, &listing(vec![stale], false))),
            [("lead", Alert::WentStale)]
        );
    }

    #[test]
    fn nothing_toasts_in_the_resume_grace() {
        let mut n = Notifier::new();
        let now = Instant::now();
        // A new alert in the grace waits; it toasts once the grace ends,
        // if the row is still in it.
        let failing = vec![owned("a", P::Failing { at: now })];
        assert!(plain(&mut n, &listing(failing.clone(), true)).is_empty());
        assert!(plain(&mut n, &listing(failing.clone(), true)).is_empty());
        assert_eq!(
            names(&plain(&mut n, &listing(failing.clone(), false))),
            [("a", Alert::Failing)]
        );
        // One that clears in the grace never toasts.
        let mut n = Notifier::new();
        assert!(plain(&mut n, &listing(failing, true)).is_empty());
        let running = vec![owned("a", P::Running { since: now })];
        assert!(plain(&mut n, &listing(running.clone(), true)).is_empty());
        assert!(plain(&mut n, &listing(running, false)).is_empty());
    }

    #[test]
    fn a_known_alert_stays_known_through_the_grace() {
        let mut n = Notifier::new();
        let held = vec![owned("a", P::HeldElsewhere)];
        assert_eq!(plain(&mut n, &listing(held.clone(), false)).len(), 1);
        assert!(plain(&mut n, &listing(held.clone(), true)).is_empty());
        assert!(plain(&mut n, &listing(held, false)).is_empty());
        // A new alert in the grace keeps the old one known: it toasts
        // after the grace.
        let error = vec![owned("a", P::Stopped(Reason::Error))];
        assert!(plain(&mut n, &listing(error.clone(), true)).is_empty());
        assert_eq!(
            names(&plain(&mut n, &listing(error, false))),
            [("a", Alert::StoppedOnError)]
        );
    }

    #[test]
    fn a_row_that_leaves_the_listing_is_forgotten() {
        let mut n = Notifier::new();
        let held = vec![owned("a", P::HeldElsewhere)];
        assert_eq!(plain(&mut n, &listing(held.clone(), false)).len(), 1);
        assert!(plain(&mut n, &listing(Vec::new(), false)).is_empty());
        assert_eq!(plain(&mut n, &listing(held, false)).len(), 1);
    }

    #[test]
    fn titles_and_texts() {
        let toast = |alert, folder: Option<&str>| Toast {
            name: "w".to_owned(),
            alert,
            folder: folder.map(str::to_owned),
        };
        assert_eq!(toast(Alert::Failing, None).title(), "w failing");
        assert_eq!(
            toast(Alert::Failing, None).text(),
            "It failed 3 times in a row. The app keeps retrying, up to 30 min apart."
        );
        assert_eq!(
            toast(Alert::StoppedOnError, None).title(),
            "w stopped (error)"
        );
        assert_eq!(toast(Alert::GaveUp, None).title(), "w gave up");
        assert_eq!(
            toast(Alert::GaveUp, None).text(),
            "Failing for 4 hours: the app stopped retrying. Use Restart now."
        );
        assert_eq!(
            toast(Alert::HeldElsewhere, None).title(),
            "w held elsewhere"
        );
        assert_eq!(toast(Alert::WentStale, None).title(), "w stale");
        assert_eq!(
            toast(Alert::WentStale, Some("D:/p")).text(),
            "Its watcher stopped. Run /cq-start in the session in D:/p."
        );
        assert_eq!(
            toast(Alert::WentStale, None).text(),
            "Its watcher stopped. Run /cq-start in its session."
        );
    }

    /// A real policy on a fake clock, seen by the notifier after each
    /// step.
    struct Run {
        p: policy::Policy,
        now: Instant,
        n: Notifier,
        toasts: Vec<Alert>,
    }

    impl Run {
        fn new() -> Run {
            let now = Instant::now();
            let mut p = policy::Policy::new(crate::config::Restart::OnFailure);
            p.start();
            p.started(now);
            Run {
                p,
                now,
                n: Notifier::new(),
                toasts: Vec::new(),
            }
        }

        fn see(&mut self) {
            let p = &self.p;
            let l = listing(vec![owned("a", p.state())], false);
            let got = self.n.update(&l, |_| p.failing_since(), false);
            self.toasts.extend(got.into_iter().map(|t| t.alert));
        }

        fn advance(&mut self, d: std::time::Duration) {
            self.now += d;
        }

        /// Run for `run`, exit 9, and see it.
        fn fail(&mut self, run: std::time::Duration) {
            self.advance(run);
            self.p.exited(
                policy::Exit {
                    code: Some(9),
                    line: None,
                },
                self.now,
            );
            self.see();
        }

        /// Wait for the pending retry, start it, and see it.
        fn retry(&mut self) {
            let (P::Backoff { at } | P::Failing { at }) = self.p.state() else {
                panic!("no retry pending: {:?}", self.p.state());
            };
            self.now = self.now.max(at);
            assert!(matches!(
                self.p.tick(self.now, false),
                policy::Action::Start { .. }
            ));
            self.p.started(self.now);
            self.see();
        }
    }

    #[test]
    fn a_new_spell_after_a_cancelled_shutdown_toasts_once_more() {
        let secs = std::time::Duration::from_secs;
        let mut r = Run::new();
        for _ in 0..2 {
            r.fail(secs(1));
            r.retry();
        }
        r.fail(secs(1));
        assert_eq!(r.toasts, [Alert::Failing]);
        // It recovers and runs for 3 days; a shutdown is cancelled.
        r.retry();
        r.p.session_ending();
        r.advance(secs(3 * 24 * 3600));
        r.p.exited(
            policy::Exit {
                code: Some(1),
                line: None,
            },
            r.now,
        );
        r.see();
        r.p.session_resumed(r.now);
        r.see();
        assert_eq!(r.toasts, [Alert::Failing], "no toast for the shutdown");
        // A new spell: one new `failing` toast, and no give-up.
        r.retry();
        for _ in 0..2 {
            r.fail(secs(1));
            r.retry();
        }
        r.fail(secs(1));
        assert_eq!(r.toasts, [Alert::Failing, Alert::Failing]);
        r.retry();
        r.fail(secs(1));
        assert_eq!(r.toasts, [Alert::Failing, Alert::Failing]);
    }

    #[test]
    fn a_long_sleep_in_a_failing_spell_toasts_nothing_new() {
        let secs = std::time::Duration::from_secs;
        let mut r = Run::new();
        for _ in 0..2 {
            r.fail(secs(1));
            r.retry();
        }
        r.fail(secs(1));
        // Asleep for 5 hours, then one more failure: still the same
        // spell, so no toast, and it does not give up.
        r.advance(secs(1));
        r.p.tick(r.now, true);
        r.see();
        r.advance(secs(5 * 3600));
        assert!(matches!(
            r.p.tick(r.now, false),
            policy::Action::Start { .. }
        ));
        r.p.started(r.now);
        r.see();
        r.fail(secs(1));
        assert!(matches!(r.p.state(), P::Failing { .. }));
        assert_eq!(r.toasts, [Alert::Failing]);
    }

    #[test]
    fn a_switch_turned_on_later_brings_no_old_toast() {
        use crate::settings::Settings;
        let mut n = Notifier::new();
        let rows = vec![
            owned("a", P::HeldElsewhere),
            session("s", Mode::Inbox, State::Stale, true),
        ];
        let off = Settings {
            toast_stale: false,
            ..Settings::default()
        };
        let (shown, off_toasts) = split(plain(&mut n, &listing(rows.clone(), false)), |a| {
            off.toasts(a)
        });
        assert_eq!(names(&shown), [("a", Alert::HeldElsewhere)]);
        assert_eq!(names(&off_toasts), [("s", Alert::WentStale)]);
        // Turned on: the same alerts give nothing late.
        let on = Settings::default();
        let (shown, off_toasts) = split(plain(&mut n, &listing(rows, false)), |a| on.toasts(a));
        assert!(shown.is_empty() && off_toasts.is_empty());
        // A new stale spell after that toasts as usual.
        let running = session(
            "s",
            Mode::Inbox,
            State::Status(status::State::Running),
            false,
        );
        assert!(plain(&mut n, &listing(vec![running], false)).is_empty());
        let stale = session("s", Mode::Inbox, State::Stale, true);
        let (shown, _) = split(plain(&mut n, &listing(vec![stale], false)), |a| {
            on.toasts(a)
        });
        assert_eq!(names(&shown), [("s", Alert::WentStale)]);
        // Every switch off: nothing shows.
        let none = Settings {
            toast_owned: false,
            toast_stale: false,
            ..on
        };
        let mut n = Notifier::new();
        let rows = vec![owned("b", P::Stopped(Reason::Error))];
        let (shown, off_toasts) = split(plain(&mut n, &listing(rows, false)), |a| none.toasts(a));
        assert!(shown.is_empty());
        assert_eq!(off_toasts.len(), 1);
    }

    #[test]
    fn the_app_id_and_its_key() {
        assert_eq!(APP_ID, "cq.Tray");
        assert_eq!(registry_key(), r"Software\Classes\AppUserModelId\cq.Tray");
        assert_eq!(registry_values(), [("DisplayName", "cq")]);
    }
}
