//! Toasts, as pure rules: which rows toast, when, and what the toast says,
//! and the app's own AppUserModelID. The app (`toast.rs` in the binary)
//! registers the ID and shows the toasts, on Windows only; the rules are
//! tested here on every platform.
//!
//! A row toasts when it enters an alert, at most once per state change:
//! an owned watcher that is `failing`, stopped on an error, gave up, or
//! `held elsewhere`; or a session's watcher that this run saw go from
//! running to stale (`Row::went_stale`). `other` rows (a `codex` or `agy`
//! name not in the config) never toast, though the model marks them
//! stale too. Nothing toasts in the resume grace after the PC wakes.

use std::collections::BTreeMap;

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
    /// A session's watcher that this run saw running is now stale.
    WentStale,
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
        (Owner::Session, State::Stale) if row.went_stale.is_some() => Some(Alert::WentStale),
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

/// Remembers the alert each row was last toasted for, between scans.
#[derive(Debug, Default)]
pub struct Notifier {
    /// The rows in an alert that has toasted (or was held back while the
    /// app could not toast), by name.
    known: BTreeMap<String, Alert>,
}

impl Notifier {
    pub fn new() -> Notifier {
        Notifier::default()
    }

    /// The toasts for one scan's rows: one for each row that entered an
    /// alert since the last scan.
    ///
    /// A row that leaves its alert, or the listing, is forgotten, so its
    /// next alert toasts again. In the resume grace nothing toasts; a row
    /// still in a new alert once the grace ends toasts then. The caller
    /// drops the toasts it must not show (at sign-out, Q7 (a)): they count
    /// as shown, so they never come later.
    pub fn update(&mut self, listing: &Listing) -> Vec<Toast> {
        let mut known = BTreeMap::new();
        let mut toasts = Vec::new();
        for row in &listing.rows {
            let Some(alert) = alert(row) else {
                continue;
            };
            let before = self.known.get(&row.name).copied();
            if before == Some(alert) {
                known.insert(row.name.clone(), alert);
            } else if listing.resume_grace {
                // Held back: what was known stays known, so the new alert
                // toasts after the grace, and a cleared one is forgotten.
                if let Some(before) = before {
                    known.insert(row.name.clone(), before);
                }
            } else {
                known.insert(row.name.clone(), alert);
                toasts.push(Toast {
                    name: row.name.clone(),
                    alert,
                    folder: row.folder.clone(),
                });
            }
        }
        self.known = known;
        toasts
    }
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
            // Each session mode, once seen going stale.
            (
                session("s", Mode::Inbox, State::Stale, true),
                Some(Alert::WentStale),
            ),
            (
                session("s", Mode::Monitor, State::Stale, true),
                Some(Alert::WentStale),
            ),
            (
                session("s", Mode::AgySession, State::Stale, true),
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
        // `other` rows never toast, though the model marks them stale.
        for mode in [Mode::Codex, Mode::Agy] {
            let mut r = row("o", Owner::Other, mode, State::Stale);
            r.went_stale = Some(Timestamp::from_second(1_800_000_000).unwrap());
            assert_eq!(alert(&r), None);
        }
    }

    #[test]
    fn once_per_state_change() {
        let mut n = Notifier::new();
        let t0 = Instant::now();
        let t1 = t0 + std::time::Duration::from_secs(1800);
        assert!(
            n.update(&listing(vec![owned("a", P::Running { since: t0 })], false))
                .is_empty()
        );
        let first = n.update(&listing(vec![owned("a", P::Failing { at: t0 })], false));
        assert_eq!(names(&first), [("a", Alert::Failing)]);
        // Still failing, with a new retry time: no second toast.
        assert!(
            n.update(&listing(vec![owned("a", P::Failing { at: t1 })], false))
                .is_empty()
        );
        // Failing, then gave up: a new state, one more toast (Q5 (a)).
        let gave_up = n.update(&listing(
            vec![owned("a", P::Stopped(Reason::GaveUp))],
            false,
        ));
        assert_eq!(names(&gave_up), [("a", Alert::GaveUp)]);
        assert!(
            n.update(&listing(
                vec![owned("a", P::Stopped(Reason::GaveUp))],
                false
            ))
            .is_empty()
        );
        // It runs again, then fails again: a new state change.
        assert!(
            n.update(&listing(vec![owned("a", P::Running { since: t1 })], false))
                .is_empty()
        );
        let again = n.update(&listing(vec![owned("a", P::Failing { at: t1 })], false));
        assert_eq!(names(&again), [("a", Alert::Failing)]);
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
        let toasts = n.update(&listing(rows.clone(), false));
        assert_eq!(
            names(&toasts),
            [
                ("a", Alert::HeldElsewhere),
                ("b", Alert::StoppedOnError),
                ("c", Alert::WentStale)
            ]
        );
        assert_eq!(toasts[2].folder.as_deref(), Some("D:/x/c"));
        assert!(n.update(&listing(rows, false)).is_empty());
    }

    #[test]
    fn stale_toasts_only_after_running() {
        let mut n = Notifier::new();
        // Already stale at the first scan: shown stale, never toasts.
        let old = session("lead", Mode::Inbox, State::Stale, false);
        assert!(n.update(&listing(vec![old.clone()], false)).is_empty());
        assert!(n.update(&listing(vec![old], false)).is_empty());
        // It runs, then goes stale: one toast.
        let running = session(
            "lead",
            Mode::Inbox,
            State::Status(status::State::Running),
            false,
        );
        assert!(n.update(&listing(vec![running.clone()], false)).is_empty());
        let stale = session("lead", Mode::Inbox, State::Stale, true);
        assert_eq!(
            names(&n.update(&listing(vec![stale.clone()], false))),
            [("lead", Alert::WentStale)]
        );
        assert!(n.update(&listing(vec![stale.clone()], false)).is_empty());
        // Runs again and goes stale again: one more.
        assert!(n.update(&listing(vec![running], false)).is_empty());
        assert_eq!(
            names(&n.update(&listing(vec![stale], false))),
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
        assert!(n.update(&listing(failing.clone(), true)).is_empty());
        assert!(n.update(&listing(failing.clone(), true)).is_empty());
        assert_eq!(
            names(&n.update(&listing(failing.clone(), false))),
            [("a", Alert::Failing)]
        );
        // One that clears in the grace never toasts.
        let mut n = Notifier::new();
        assert!(n.update(&listing(failing, true)).is_empty());
        let running = vec![owned("a", P::Running { since: now })];
        assert!(n.update(&listing(running.clone(), true)).is_empty());
        assert!(n.update(&listing(running, false)).is_empty());
    }

    #[test]
    fn a_known_alert_stays_known_through_the_grace() {
        let mut n = Notifier::new();
        let held = vec![owned("a", P::HeldElsewhere)];
        assert_eq!(n.update(&listing(held.clone(), false)).len(), 1);
        assert!(n.update(&listing(held.clone(), true)).is_empty());
        assert!(n.update(&listing(held, false)).is_empty());
        // A new alert in the grace keeps the old one known: it toasts
        // after the grace.
        let error = vec![owned("a", P::Stopped(Reason::Error))];
        assert!(n.update(&listing(error.clone(), true)).is_empty());
        assert_eq!(
            names(&n.update(&listing(error, false))),
            [("a", Alert::StoppedOnError)]
        );
    }

    #[test]
    fn a_row_that_leaves_the_listing_is_forgotten() {
        let mut n = Notifier::new();
        let held = vec![owned("a", P::HeldElsewhere)];
        assert_eq!(n.update(&listing(held.clone(), false)).len(), 1);
        assert!(n.update(&listing(Vec::new(), false)).is_empty());
        assert_eq!(n.update(&listing(held, false)).len(), 1);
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

    #[test]
    fn the_app_id_and_its_key() {
        assert_eq!(APP_ID, "cq.Tray");
        assert_eq!(registry_key(), r"Software\Classes\AppUserModelId\cq.Tray");
        assert_eq!(registry_values(), [("DisplayName", "cq")]);
    }
}
