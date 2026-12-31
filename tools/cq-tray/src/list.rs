//! The main window's watcher list, as pure rules: which rows a filter
//! shows and in what order, the words in each cell, the colour role of
//! each state, the legend, and the empty and error states. The window
//! (`ui/list.rs`) only draws what these say, so they are tested here on
//! every platform.
//!
//! A state always shows its word as well as its colour, so the meaning
//! never rests on colour alone. Colours come from `cq::theme`: each state
//! maps to a theme `Kind` and so to a role, as in cq-top (owner decision
//! Q2 (a)).

use cq::exitlog::Line;
use cq::status;
use cq::theme::{Kind, Role};
use jiff::Timestamp;

use crate::model::{Listing, Owner, Row, State};
use crate::owned::Buttons;
use crate::policy::{self, Reason};

/// Where the list of watchers is explained, for the "No watchers yet"
/// state.
pub const WATCHERS_DOC: &str =
    "https://github.com/niklasrichardson/session-queue/blob/main/docs/WATCHERS.md";

/// The rows a filter shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Filter {
    #[default]
    All,
    /// Rows whose state's role is `bad` or `warn`.
    Attention,
    /// The app's own rows.
    Owned,
    /// Rows of a session's own watcher.
    Sessions,
}

impl Filter {
    /// In the order the toolbar shows them.
    pub const ALL: [Filter; 4] = [
        Filter::All,
        Filter::Attention,
        Filter::Owned,
        Filter::Sessions,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Filter::All => "all",
            Filter::Attention => "needs attention",
            Filter::Owned => "owned",
            Filter::Sessions => "sessions",
        }
    }

    /// Whether the filter shows a row of `owner` in `state`.
    pub fn shows(self, owner: Owner, state: State) -> bool {
        match self {
            Filter::All => true,
            Filter::Attention => needs_attention(state),
            Filter::Owned => owner == Owner::App,
            Filter::Sessions => owner == Owner::Session,
        }
    }
}

/// A row as the list shows it: the row, and its state now. An owned row's
/// state is the policy's now, not the one at the scan.
#[derive(Debug, Clone, Copy)]
pub struct Shown<'a> {
    pub row: &'a Row,
    pub state: State,
}

/// The row's state now: an owned row takes `owned`, the policy's state,
/// when the app still has the entry.
pub fn state_now(row: &Row, owned: Option<policy::State>) -> State {
    match (row.owner, owned) {
        (Owner::App, Some(s)) => State::Owned(s),
        _ => row.state,
    }
}

/// The rows that `filter` shows, in the list's order: the app's rows,
/// then the sessions', then the others', each by name. The order does not
/// follow the state, so a row never moves under the pointer when its
/// state changes.
pub fn shown<'a>(
    rows: &'a [Row],
    filter: Filter,
    owned: impl Fn(&str) -> Option<policy::State>,
) -> Vec<Shown<'a>> {
    let mut out: Vec<Shown> = rows
        .iter()
        .map(|row| Shown {
            row,
            state: state_now(row, owned(&row.name)),
        })
        .filter(|s| filter.shows(s.row.owner, s.state))
        .collect();
    out.sort_by(|a, b| {
        (owner_rank(a.row.owner), &a.row.name).cmp(&(owner_rank(b.row.owner), &b.row.name))
    });
    out
}

fn owner_rank(owner: Owner) -> u8 {
    match owner {
        Owner::App => 0,
        Owner::Session => 1,
        Owner::Other => 2,
    }
}

/// The theme state that shows `state`, or `None` for a state with no
/// theme `Kind` of its own (see `role`).
pub fn kind(state: State) -> Option<Kind> {
    use policy::State as P;
    Some(match state {
        State::Owned(s) => match s {
            // Stopped by the owner, not started yet, or ended with the
            // Windows session: nothing is wrong.
            P::Stopped(
                Reason::Owner | Reason::NotStarted | Reason::NoRestart | Reason::SessionEnd,
            ) => Kind::Stopped,
            // Stopped on an error, or gave up after 4 hours of failing:
            // the owner must act, so it is not shown as a quiet stop (and
            // has its own word: "stopped (error)", "gave up").
            P::Stopped(Reason::Error | Reason::GaveUp) => Kind::Failing,
            P::Starting => Kind::Starting,
            P::Running { .. } => Kind::Running,
            P::Stopping { .. } => return None,
            P::Backoff { .. } => Kind::Backoff,
            P::Failing { .. } => Kind::Failing,
            P::Asleep { .. } => Kind::Asleep,
            P::HeldElsewhere => Kind::HeldElsewhere,
        },
        State::Status(status::State::Running) => Kind::Running,
        State::Status(status::State::Asleep) => Kind::Asleep,
        // A status-only watcher that is not running and not yet stale (or
        // has no heartbeat): `Kind` has no "off", so `role` uses `Dim`.
        State::Status(status::State::Stopped) => return None,
        State::Stale => Kind::Stale,
    })
}

/// The colour role of a state.
pub fn role(state: State) -> Role {
    match kind(state) {
        Some(kind) => kind.role(),
        // Stopping runs until the watcher exits: an action under way, as
        // `starting`.
        None if matches!(state, State::Owned(policy::State::Stopping { .. })) => Role::Warn,
        None => Role::Dim,
    }
}

/// The "needs attention" filter: a state whose role is `bad` or `warn`.
pub fn needs_attention(state: State) -> bool {
    matches!(role(state), Role::Bad | Role::Warn)
}

/// The states the legend shows, with their roles, in the order shown:
/// every word the State column can show, each with the one role it has.
pub fn legend() -> Vec<(&'static str, Role)> {
    use policy::State as P;
    let now = std::time::Instant::now();
    [
        State::Status(status::State::Running),
        State::Owned(P::Starting),
        State::Owned(P::Stopping { since: now }),
        State::Owned(P::Backoff { at: now }),
        State::Status(status::State::Asleep),
        State::Status(status::State::Stopped),
        State::Stale,
        State::Owned(P::Failing { at: now }),
        State::Owned(P::Stopped(Reason::Error)),
        State::Owned(P::Stopped(Reason::GaveUp)),
        State::Owned(P::HeldElsewhere),
    ]
    .into_iter()
    .map(|s| (s.as_str(), role(s)))
    .collect()
}

/// The Heartbeat cell: the age of the last heartbeat, or "n/a".
pub fn heartbeat(age: Option<i64>) -> String {
    match age {
        None => "n/a".to_owned(),
        Some(s) if s < 60 => format!("{s} s"),
        Some(s) if s < 3600 => format!("{} min", s / 60),
        Some(s) if s < 86_400 => format!("{} h", s / 3600),
        Some(s) => format!("{} d", s / 86_400),
    }
}

/// The Last exit cell: the code (or signal) and the time from `hhmm`, as
/// "9, 14:02"; "none" without a line in the exit log.
pub fn last_exit(line: Option<&Line>, hhmm: impl Fn(Timestamp) -> String) -> String {
    let Some(line) = line else {
        return "none".to_owned();
    };
    let how = match (line.code, &line.signal) {
        (Some(code), _) => code.to_string(),
        (None, Some(signal)) => signal.clone(),
        (None, None) => "?".to_owned(),
    };
    format!("{how}, {}", hhmm(line.at))
}

/// The Actions cell of a row without buttons (not the app's own).
pub fn hint(owner: Owner, state: State) -> &'static str {
    match (owner, state) {
        (Owner::App, _) => "",
        (Owner::Session, State::Stale | State::Status(status::State::Stopped)) => {
            "Run /cq-start in that session"
        }
        (Owner::Session, _) => "status only",
        (Owner::Other, _) => "status only, not in the config",
    }
}

/// An owned row's buttons, given the policy's: **Take over** is off while
/// its confirm is open for any row.
pub fn row_buttons(buttons: Buttons, confirming: bool) -> Buttons {
    Buttons {
        take_over: buttons.take_over && !confirming,
        ..buttons
    }
}

/// What the list area shows in place of the table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Empty {
    /// No scan has come back yet.
    Reading,
    /// The scan failed: the root is missing, or `members/` cannot be
    /// listed.
    Error(String),
    /// No rows and no watchers config: with **Open config folder**.
    NoConfig,
    /// No rows, with a config: a link to the watchers docs.
    NoRows,
    /// Rows, but none that the filter shows.
    Filtered,
}

impl Empty {
    /// The words shown; `Error` shows its own.
    pub fn text(&self) -> &str {
        match self {
            Empty::Reading => "Reading the queue root…",
            Empty::Error(e) => e,
            Empty::NoConfig => "No watchers config yet.",
            Empty::NoRows => "No watchers yet.",
            Empty::Filtered => "No watchers match this filter.",
        }
    }
}

/// The state of the list area for the last scan, `no_config` when the
/// settings folder has no `watchers.toml` and no accepted copy, and `shown`,
/// the number of rows the filter shows. `None` shows the table. A scan
/// that found only unreadable records shows no state: the window already
/// says how many records could not be read.
pub fn empty(
    rows: Option<&Result<Listing, String>>,
    no_config: bool,
    shown: usize,
) -> Option<Empty> {
    match rows {
        None => Some(Empty::Reading),
        Some(Err(e)) => Some(Empty::Error(e.clone())),
        Some(Ok(listing)) if listing.rows.is_empty() => {
            if no_config {
                Some(Empty::NoConfig)
            } else if listing.unreadable == 0 {
                Some(Empty::NoRows)
            } else {
                None
            }
        }
        Some(Ok(_)) if shown == 0 => Some(Empty::Filtered),
        Some(Ok(_)) => None,
    }
}

/// The first line of a message, for a banner.
pub fn first_line(text: &str) -> &str {
    text.lines().next().unwrap_or("").trim_end()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Kind as RowKind;
    use cq::members::Mode;
    use policy::State as P;
    use std::time::Instant;

    fn row(name: &str, owner: Owner, state: State) -> Row {
        Row {
            name: name.to_owned(),
            owner,
            kind: RowKind::ClaudeCode,
            mode: Mode::Inbox,
            state,
            went_stale: None,
            line: String::new(),
            heartbeat_age: None,
            pid: None,
            version: None,
            outdated: false,
            folder: None,
            exits: Vec::new(),
        }
    }

    fn listing(rows: Vec<Row>, unreadable: usize) -> Listing {
        Listing {
            rows,
            unreadable,
            resume_grace: false,
            paused: false,
        }
    }

    const RUNNING: State = State::Status(status::State::Running);
    const STOPPED: State = State::Status(status::State::Stopped);
    const ASLEEP: State = State::Status(status::State::Asleep);

    #[test]
    fn every_state_has_a_role_as_cq_top_shows_it() {
        let now = Instant::now();
        let want = [
            (RUNNING, Role::Ok),
            (ASLEEP, Role::Info),
            (STOPPED, Role::Dim),
            (State::Stale, Role::Bad),
            (State::Owned(P::Running { since: now }), Role::Ok),
            (State::Owned(P::Starting), Role::Warn),
            (State::Owned(P::Stopping { since: now }), Role::Warn),
            (State::Owned(P::Backoff { at: now }), Role::Warn),
            (State::Owned(P::Failing { at: now }), Role::Bad),
            (State::Owned(P::HeldElsewhere), Role::Bad),
            (
                State::Owned(P::Asleep {
                    resume_at: None,
                    since: now,
                    seen: false,
                }),
                Role::Info,
            ),
            (State::Owned(P::Stopped(Reason::Owner)), Role::Dim),
            (State::Owned(P::Stopped(Reason::NotStarted)), Role::Dim),
            (State::Owned(P::Stopped(Reason::NoRestart)), Role::Dim),
            (State::Owned(P::Stopped(Reason::SessionEnd)), Role::Dim),
            (State::Owned(P::Stopped(Reason::Error)), Role::Bad),
            (State::Owned(P::Stopped(Reason::GaveUp)), Role::Bad),
        ];
        for (state, r) in want {
            assert_eq!(role(state), r, "{state:?}");
            assert_eq!(needs_attention(state), matches!(r, Role::Bad | Role::Warn));
        }
    }

    #[test]
    fn the_filters_pick_their_rows() {
        let now = Instant::now();
        let rows = vec![
            row("a", Owner::App, State::Owned(P::Running { since: now })),
            row("b", Owner::App, State::Owned(P::Failing { at: now })),
            row("lead", Owner::Session, State::Stale),
            row("web", Owner::Session, RUNNING),
            row("x", Owner::Other, STOPPED),
            row("y", Owner::Other, State::Stale),
        ];
        let names = |f: Filter| -> Vec<&str> {
            shown(&rows, f, |_| None)
                .iter()
                .map(|s| s.row.name.as_str())
                .collect()
        };
        assert_eq!(names(Filter::All), ["a", "b", "lead", "web", "x", "y"]);
        assert_eq!(names(Filter::Attention), ["b", "lead", "y"]);
        assert_eq!(names(Filter::Owned), ["a", "b"]);
        assert_eq!(names(Filter::Sessions), ["lead", "web"]);
        assert_eq!(Filter::default(), Filter::All);
        assert_eq!(
            Filter::ALL.map(Filter::label),
            ["all", "needs attention", "owned", "sessions"]
        );
    }

    #[test]
    fn the_sort_is_by_owner_then_name_not_by_state() {
        let rows = vec![
            row("zeta", Owner::Other, State::Stale),
            row("beta", Owner::Session, RUNNING),
            row("alpha", Owner::Session, State::Stale),
            row("omega", Owner::App, State::Owned(P::HeldElsewhere)),
            row("gamma", Owner::App, State::Owned(P::Starting)),
        ];
        let order: Vec<&str> = shown(&rows, Filter::All, |_| None)
            .iter()
            .map(|s| s.row.name.as_str())
            .collect();
        assert_eq!(order, ["gamma", "omega", "alpha", "beta", "zeta"]);
    }

    #[test]
    fn an_owned_row_shows_the_policy_state_now() {
        let now = Instant::now();
        let rows = vec![
            row("a", Owner::App, State::Owned(P::Starting)),
            row("web", Owner::Session, RUNNING),
        ];
        let running = P::Running { since: now };
        let list = shown(&rows, Filter::All, |n| {
            (n == "a" || n == "web").then_some(running)
        });
        assert_eq!(list[0].state, State::Owned(running));
        // A status-only row never takes a policy state.
        assert_eq!(list[1].state, RUNNING);
        // The filter uses the state now: a running owned row needs no attention.
        assert!(shown(&rows, Filter::Attention, |_| Some(running)).is_empty());
        // Without the entry (removed), the scan's state stays.
        assert_eq!(state_now(&rows[0], None), State::Owned(P::Starting));
    }

    #[test]
    fn heartbeat_ages_read_short() {
        assert_eq!(heartbeat(None), "n/a");
        assert_eq!(heartbeat(Some(0)), "0 s");
        assert_eq!(heartbeat(Some(59)), "59 s");
        assert_eq!(heartbeat(Some(60)), "1 min");
        assert_eq!(heartbeat(Some(3599)), "59 min");
        assert_eq!(heartbeat(Some(3600)), "1 h");
        assert_eq!(heartbeat(Some(86_400 * 3)), "3 d");
    }

    #[test]
    fn last_exit_shows_the_code_or_signal_and_time() {
        let hhmm = |_: Timestamp| "14:02".to_owned();
        assert_eq!(last_exit(None, hhmm), "none");
        let mut line = Line {
            at: Timestamp::UNIX_EPOCH,
            name: Some("a".to_owned()),
            pid: Some(1),
            mode: None,
            version: None,
            code: Some(9),
            signal: None,
            reason: "r".to_owned(),
        };
        assert_eq!(last_exit(Some(&line), hhmm), "9, 14:02");
        line.code = None;
        line.signal = Some("ctrl-break".to_owned());
        assert_eq!(last_exit(Some(&line), hhmm), "ctrl-break, 14:02");
        line.signal = None;
        assert_eq!(last_exit(Some(&line), hhmm), "?, 14:02");
    }

    #[test]
    fn rows_without_buttons_say_what_to_do() {
        assert_eq!(
            hint(Owner::Session, State::Stale),
            "Run /cq-start in that session"
        );
        assert_eq!(
            hint(Owner::Session, STOPPED),
            "Run /cq-start in that session"
        );
        assert_eq!(hint(Owner::Session, RUNNING), "status only");
        assert_eq!(hint(Owner::Session, ASLEEP), "status only");
        assert_eq!(
            hint(Owner::Other, State::Stale),
            "status only, not in the config"
        );
        assert_eq!(hint(Owner::App, State::Stale), "");
    }

    #[test]
    fn take_over_is_off_while_a_confirm_is_open() {
        let on = Buttons {
            start: true,
            stop: false,
            restart: true,
            take_over: true,
        };
        assert_eq!(row_buttons(on, false), on);
        assert_eq!(
            row_buttons(on, true),
            Buttons {
                take_over: false,
                ..on
            }
        );
    }

    #[test]
    fn the_empty_and_error_states() {
        assert_eq!(empty(None, false, 0), Some(Empty::Reading));
        let err = Err("Queue root X not found.".to_owned());
        assert_eq!(
            empty(Some(&err), false, 0),
            Some(Empty::Error("Queue root X not found.".to_owned()))
        );
        let none = Ok(listing(Vec::new(), 0));
        assert_eq!(empty(Some(&none), true, 0), Some(Empty::NoConfig));
        assert_eq!(empty(Some(&none), false, 0), Some(Empty::NoRows));
        // Only unreadable records: the count says so, not "No watchers yet".
        let unreadable = Ok(listing(Vec::new(), 2));
        assert_eq!(empty(Some(&unreadable), false, 0), None);
        let some = Ok(listing(vec![row("web", Owner::Session, RUNNING)], 0));
        assert_eq!(empty(Some(&some), true, 1), None);
        assert_eq!(empty(Some(&some), false, 0), Some(Empty::Filtered));
        assert_eq!(Empty::Reading.text(), "Reading the queue root…");
    }

    /// Every state a row can have: one of each variant, and each
    /// `Reason`. The match fails to build when a variant is added.
    fn all_states(now: Instant) -> Vec<State> {
        let reasons = [
            Reason::NotStarted,
            Reason::Owner,
            Reason::NoRestart,
            Reason::Error,
            Reason::GaveUp,
            Reason::SessionEnd,
        ];
        for r in reasons {
            match r {
                Reason::NotStarted
                | Reason::Owner
                | Reason::NoRestart
                | Reason::Error
                | Reason::GaveUp
                | Reason::SessionEnd => {}
            }
        }
        let mut all: Vec<State> = reasons
            .into_iter()
            .map(|r| State::Owned(P::Stopped(r)))
            .collect();
        all.extend([
            State::Owned(P::Starting),
            State::Owned(P::Running { since: now }),
            State::Owned(P::Stopping { since: now }),
            State::Owned(P::Backoff { at: now }),
            State::Owned(P::Failing { at: now }),
            State::Owned(P::Asleep {
                resume_at: None,
                since: now,
                seen: false,
            }),
            State::Owned(P::HeldElsewhere),
            RUNNING,
            STOPPED,
            ASLEEP,
            State::Stale,
        ]);
        for s in &all {
            match s {
                State::Owned(
                    P::Stopped(_)
                    | P::Starting
                    | P::Running { .. }
                    | P::Stopping { .. }
                    | P::Backoff { .. }
                    | P::Failing { .. }
                    | P::Asleep { .. }
                    | P::HeldElsewhere,
                )
                | State::Status(
                    status::State::Running | status::State::Stopped | status::State::Asleep,
                )
                | State::Stale => {}
            }
        }
        all
    }

    #[test]
    fn every_word_the_state_column_shows_is_in_the_legend_with_its_one_role() {
        let legend = legend();
        for state in all_states(Instant::now()) {
            let word = state.as_str();
            assert!(
                legend.contains(&(word, role(state))),
                "{word} ({:?}) is not in the legend as {:?}",
                state,
                role(state)
            );
        }
        // No word twice, so a word never shows in two colours.
        for (i, (word, _)) in legend.iter().enumerate() {
            assert!(legend[i + 1..].iter().all(|(w, _)| w != word), "{word}");
        }
        let words: Vec<&str> = legend.iter().map(|(w, _)| *w).collect();
        assert_eq!(
            words,
            [
                "running",
                "starting",
                "stopping",
                "backoff",
                "asleep",
                "stopped",
                "stale",
                "failing",
                "stopped (error)",
                "gave up",
                "held elsewhere"
            ]
        );
    }

    #[test]
    fn a_banner_takes_the_first_line() {
        assert_eq!(first_line("one\ntwo"), "one");
        assert_eq!(first_line("one\r\ntwo"), "one");
        assert_eq!(first_line(""), "");
    }
}
