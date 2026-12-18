//! The detail panel (wireframe 3), as pure rules: which fields show for a
//! row and their words, the "next try in" text, the command line, the
//! words for a row the app does not run, the last output, and the rows of
//! "Recent exits" with the app's action. The window (`ui/detail.rs`) only
//! draws what these say, so they are tested here on every platform.

use std::ffi::OsStr;
use std::path::Path;
use std::time::{Duration, Instant};

use cq::exitlog::Line;
use cq::status;
use jiff::{SignedDuration, Timestamp};

use crate::config::{self, Watcher};
use crate::model::{EXITS_KEPT, Owner, Row, State};
use crate::owned::Seen;
use crate::policy::{self, Reason};

/// A time span, short: "40 s", "9 min 40 s", "2 h", "4 h 5 min". Part
/// seconds round up, so a wait never reads shorter than it is.
pub fn span(d: Duration) -> String {
    let s = d.as_secs() + u64::from(d.subsec_nanos() > 0);
    match s {
        s if s < 60 => format!("{s} s"),
        s if s < 3600 && s % 60 == 0 => format!("{} min", s / 60),
        s if s < 3600 => format!("{} min {} s", s / 60, s % 60),
        s if s % 3600 < 60 => format!("{} h", s / 3600),
        s => format!("{} h {} min", s / 3600, s % 3600 / 60),
    }
}

/// The wait before an owned watcher's next start, for `backoff` and
/// `failing`.
pub fn next_try(state: State, now: Instant) -> Option<Duration> {
    match state {
        State::Owned(policy::State::Backoff { at } | policy::State::Failing { at }) => {
            Some(at.saturating_duration_since(now))
        }
        _ => None,
    }
}

/// The State field: the state's word, and for `backoff` and `failing`
/// when the next start is ("failing, next try in 9 min 40 s").
pub fn state_text(state: State, now: Instant) -> String {
    match next_try(state, now) {
        Some(d) if d.is_zero() => format!("{}, next try now", state.as_str()),
        Some(d) => format!("{}, next try in {}", state.as_str(), span(d)),
        None => state.as_str().to_owned(),
    }
}

/// The Heartbeat field: "6 min ago", or "none".
pub fn heartbeat(age: Option<i64>) -> String {
    match age {
        None => "none".to_owned(),
        Some(_) => format!("{} ago", crate::list::heartbeat(age)),
    }
}

/// The cq version field: the version, with "(outdated)" when the watcher
/// runs an older `cq` than the one installed.
pub fn version(version: Option<&str>, outdated: bool) -> String {
    match (version, outdated) {
        (None, _) => "unknown".to_owned(),
        (Some(v), false) => v.to_owned(),
        (Some(v), true) => format!("{v} (outdated)"),
    }
}

/// The Owner field.
pub fn owner(owner: Owner) -> &'static str {
    match owner {
        Owner::App => "this app",
        Owner::Session => "its session",
        Owner::Other => "another program (not in the config)",
    }
}

/// The Kind field: the kind, with the flag for an owned watcher, or the
/// member record's mode.
pub fn kind(row: &Row, watcher: Option<&Watcher>) -> String {
    match watcher {
        Some(w) => {
            let flag = match w.mode {
                config::Mode::Codex => "--to-codex",
                config::Mode::Agy => "--to-agy",
            };
            format!("{} ({flag})", row.kind.as_str())
        }
        None => format!("{} ({})", row.kind.as_str(), row.mode.as_str()),
    }
}

/// The left column's fields, as label and text, in the order shown.
/// `watcher` is the app's entry for an owned row: only it gives the thread
/// or conversation, Resume and the command. A status-only row's working
/// folder comes from its member record.
pub fn fields(
    row: &Row,
    state: State,
    watcher: Option<&Watcher>,
    now: Instant,
) -> Vec<(&'static str, String)> {
    let mut out = vec![
        ("Kind", kind(row, watcher)),
        ("Owner", owner(row.owner).to_owned()),
        ("State", state_text(state, now)),
        ("PID", row.pid.map_or("none".to_owned(), |p| p.to_string())),
        ("Heartbeat", heartbeat(row.heartbeat_age)),
        ("cq version", version(row.version.as_deref(), row.outdated)),
    ];
    match watcher {
        Some(w) => {
            match w.mode {
                config::Mode::Codex => {
                    out.push(("Thread", w.id.clone()));
                    out.push((
                        "Resume",
                        if w.codex_resume { "on" } else { "off" }.to_owned(),
                    ));
                }
                config::Mode::Agy => out.push(("Conversation", w.id.clone())),
            }
            out.push(("Working folder", w.cwd.display().to_string()));
        }
        None => out.push((
            "Working folder",
            row.folder.clone().unwrap_or_else(|| "unknown".to_owned()),
        )),
    }
    out
}

/// The command line the app runs for `watcher`, to read and copy, in the
/// quoting of PowerShell 7.3 or later: the `cq` path and the arguments,
/// each in single quotes (with each kind of single quote doubled) unless
/// it holds only letters, digits and `-_./:\`. A quoted `cq` path gets
/// the call operator `&`, so a paste into PowerShell runs as shown.
/// Windows PowerShell 5.1 passes some quoted arguments on to a program
/// wrongly (one with `"`, or one that ends in `\` and has a space); this
/// does not try to make up for it. The app itself never runs a shell
/// line; it passes the arguments one by one.
pub fn command_line(cq: &Path, watcher: &Watcher) -> String {
    let program = quote(cq.as_os_str());
    let program = if program.starts_with('\'') {
        format!("& {program}")
    } else {
        program
    };
    std::iter::once(program)
        .chain(watcher.args().iter().map(|a| quote(a)))
        .collect::<Vec<_>>()
        .join(" ")
}

/// The characters PowerShell reads as a single quote: `'` and U+2018 to
/// U+201B.
const SINGLE_QUOTES: [char; 5] = ['\'', '\u{2018}', '\u{2019}', '\u{201A}', '\u{201B}'];

/// One argument in PowerShell's quoting.
fn quote(arg: &OsStr) -> String {
    let a = arg.to_string_lossy();
    let plain = !a.is_empty()
        && a.chars()
            .all(|c| c.is_ascii_alphanumeric() || "-_./:\\".contains(c));
    if plain {
        a.into_owned()
    } else {
        let mut out = String::from("'");
        for c in a.chars() {
            out.push(c);
            if SINGLE_QUOTES.contains(&c) {
                out.push(c);
            }
        }
        out.push('\'');
        out
    }
}

/// What a row that the app does not run says in place of the buttons.
/// `None` for an owned row.
pub fn not_owned(row: &Row, state: State) -> Option<String> {
    let folder = match &row.folder {
        Some(f) => format!("the session in {f}"),
        None => "its session".to_owned(),
    };
    match row.owner {
        Owner::App => None,
        Owner::Session => Some(match state {
            State::Stale | State::Status(status::State::Stopped) => format!(
                "Run /cq-start in {folder}. The app cannot start inbox watchers."
            ),
            _ => format!(
                "Status only. If it stops, run /cq-start in {folder}. The app cannot start inbox watchers."
            ),
        }),
        Owner::Other => Some(
            "Status only. This name is not in the app's config, so the app does not start or stop it."
                .to_owned(),
        ),
    }
}

/// The "Last output" lines, oldest first, and whether they come from the
/// run before: the running watcher's lines once it has any, else the
/// lines of its last run.
pub fn last_output(live: Option<Vec<String>>, before: Option<&[String]>) -> (Vec<String>, bool) {
    match (live, before) {
        (Some(lines), _) if !lines.is_empty() => (lines, false),
        (_, Some(before)) if !before.is_empty() => (before.to_vec(), true),
        _ => (Vec::new(), false),
    }
}

/// The App action of an exit that this run saw: what the policy did next.
pub fn app_action(seen: &Seen) -> String {
    use policy::State as P;
    match seen.state {
        P::Backoff { at } => match at.saturating_duration_since(seen.at) {
            d if d.is_zero() => "restart now".to_owned(),
            d => format!("backoff {}", span(d)),
        },
        P::Failing { at } => format!(
            "failing, retry in {}",
            span(at.saturating_duration_since(seen.at))
        ),
        P::Asleep { .. } => "wait for wake".to_owned(),
        P::HeldElsewhere => "none (held elsewhere)".to_owned(),
        P::Stopped(Reason::Owner) => "none (stopped by owner)".to_owned(),
        P::Stopped(Reason::NoRestart) => "none (restart: never)".to_owned(),
        P::Stopped(Reason::Error) => "none (stopped on error)".to_owned(),
        P::Stopped(Reason::GaveUp) => "none (gave up)".to_owned(),
        P::Stopped(Reason::SessionEnd) => "none (session ending)".to_owned(),
        P::Stopped(Reason::NotStarted) => "none".to_owned(),
        // Not a state just after an exit.
        P::Starting | P::Running { .. } | P::Stopping { .. } => {
            State::Owned(seen.state).as_str().to_owned()
        }
    }
}

/// How far apart an exit log line and an exit this run saw may be, by
/// the wall clock, to be the same exit. `cq` writes its line just before
/// it exits, and the app sees the exit within about a second; the match
/// is by PID too, so a reused PID only matches if it exits this close.
pub const SAME_EXIT: SignedDuration = SignedDuration::from_secs(60);

/// How often the app reads the queue root, the exit log with it.
pub const SCAN: Duration = Duration::from_secs(2);

/// How long an exit this run saw may wait for its log line before
/// "Recent exits" shows it as one with no line: the first backoff, after
/// which the next start writes the line of an exit from outside, plus a
/// scan and a margin of 3 s. 10 s.
pub const LOG_LAG: SignedDuration =
    SignedDuration::from_secs((policy::BACKOFF[0].as_secs() + SCAN.as_secs() + 3) as i64);

/// One row of "Recent exits".
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExitRow {
    /// UTC, "2026-12-17 14:02:11".
    pub time: String,
    pub pid: String,
    /// The code, the signal, or "none".
    pub exit: String,
    /// A code other than 0 (a clean end) and 7 (asleep).
    pub failed: bool,
    pub reason: String,
    /// What the app did, for an exit this run saw; else empty.
    pub action: String,
}

/// The rows of "Recent exits", newest first, at most `EXITS_KEPT`: one
/// per line of the exit log, and one per exit this run saw (`seen`) that
/// has no line (a panic, a job end, or ended from outside until the next
/// start writes its line), once `LOG_LAG` has passed at `now`. `old`: the
/// lines may be out of date (the reader stopped), so no exit shows as one
/// with no line.
///
/// A line gets the app's action from the exit this run saw with its PID
/// and within `SAME_EXIT` of its time. A line that `cq` wrote at the next
/// start for a watcher that ended without one (`NO_LOG_REASON`) carries
/// that start's time, which can be much later: it takes the newest such
/// exit with its PID from before its time.
pub fn exits(lines: &[Line], seen: &[Seen], now: Timestamp, old: bool) -> Vec<ExitRow> {
    let mut matched = vec![false; seen.len()];
    let mut rows: Vec<(Timestamp, ExitRow)> = lines
        .iter()
        .map(|line| {
            let late = line.reason.starts_with(cq::exitlog::NO_LOG_REASON);
            let found = line.pid.and_then(|pid| {
                seen.iter().enumerate().find(|(i, s)| {
                    let near = if late {
                        s.wall <= line.at
                    } else {
                        line.at.duration_since(s.wall).abs() <= SAME_EXIT
                    };
                    !matched[*i] && s.pid == pid && near
                })
            });
            let action = match found {
                Some((i, s)) => {
                    matched[i] = true;
                    app_action(s)
                }
                None => String::new(),
            };
            let exit = match (line.code, &line.signal) {
                (Some(code), _) => code.to_string(),
                (None, Some(signal)) => signal.clone(),
                (None, None) => "none".to_owned(),
            };
            let row = ExitRow {
                time: utc(line.at),
                pid: line.pid.map_or("none".to_owned(), |p| p.to_string()),
                exit,
                failed: failed(line.code),
                reason: line.reason.clone(),
                action,
            };
            (line.at, row)
        })
        .collect();
    for (s, _) in seen
        .iter()
        .zip(&matched)
        .filter(|(s, m)| !old && !**m && now.duration_since(s.wall) >= LOG_LAG)
    {
        let row = ExitRow {
            time: utc(s.wall),
            pid: s.pid.to_string(),
            exit: s.code.map_or("none".to_owned(), |c| c.to_string()),
            failed: failed(s.code),
            reason: "no log line".to_owned(),
            action: app_action(s),
        };
        rows.push((s.wall, row));
    }
    // Stable: lines of one time keep the log's order.
    rows.sort_by_key(|(at, _)| std::cmp::Reverse(*at));
    rows.truncate(EXITS_KEPT);
    rows.into_iter().map(|(_, row)| row).collect()
}

/// A code other than 0 (a clean end) and 7 (asleep).
fn failed(code: Option<i32>) -> bool {
    matches!(code, Some(c) if c != 0 && c != 7)
}

fn utc(at: Timestamp) -> String {
    at.strftime("%Y-%m-%d %H:%M:%S").to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Restart;
    use crate::model::Kind as RowKind;
    use cq::members::Mode;
    use policy::State as P;
    use std::path::PathBuf;

    fn row(owner: Owner, mode: Mode, state: State) -> Row {
        Row {
            name: "a".to_owned(),
            owner,
            kind: RowKind::of(mode),
            mode,
            state,
            went_stale: None,
            line: String::new(),
            heartbeat_age: Some(400),
            pid: Some(8812),
            version: Some("1.18.2".to_owned()),
            outdated: false,
            folder: Some("D:/work/project".to_owned()),
            exits: Vec::new(),
        }
    }

    fn watcher(mode: config::Mode) -> Watcher {
        Watcher {
            name: "a".to_owned(),
            mode,
            id: "019b2c4e".to_owned(),
            bin: PathBuf::from("C:/Program Files/codex/codex.exe"),
            prompt: None,
            codex_resume: true,
            autostart: true,
            restart: Restart::OnFailure,
            cwd: PathBuf::from("C:/work"),
        }
    }

    fn line(pid: Option<u32>, code: Option<i32>, signal: Option<&str>) -> Line {
        Line {
            at: "2026-12-17T14:02:11Z".parse().unwrap(),
            name: Some("a".to_owned()),
            pid,
            mode: None,
            version: None,
            code,
            signal: signal.map(str::to_owned),
            reason: "error: codex queue failed 4 times".to_owned(),
        }
    }

    #[test]
    fn spans_read_short_and_round_up() {
        let s = Duration::from_secs;
        assert_eq!(span(Duration::ZERO), "0 s");
        assert_eq!(span(Duration::from_millis(100)), "1 s");
        assert_eq!(span(s(59)), "59 s");
        assert_eq!(span(Duration::from_millis(59_001)), "1 min");
        assert_eq!(span(s(60)), "1 min");
        assert_eq!(span(s(580)), "9 min 40 s");
        assert_eq!(span(s(3599)), "59 min 59 s");
        assert_eq!(span(s(3600)), "1 h");
        assert_eq!(span(s(3659)), "1 h");
        assert_eq!(span(s(4 * 3600 + 5 * 60)), "4 h 5 min");
    }

    #[test]
    fn backoff_and_failing_say_when_the_next_try_is() {
        let now = Instant::now();
        let at = now + Duration::from_secs(580);
        assert_eq!(
            state_text(State::Owned(P::Failing { at }), now),
            "failing, next try in 9 min 40 s"
        );
        assert_eq!(
            state_text(State::Owned(P::Backoff { at }), now),
            "backoff, next try in 9 min 40 s"
        );
        // Due, or past due while the start waits for the check.
        assert_eq!(
            state_text(State::Owned(P::Backoff { at: now }), at),
            "backoff, next try now"
        );
        assert_eq!(
            state_text(State::Owned(P::HeldElsewhere), now),
            "held elsewhere"
        );
        assert_eq!(state_text(State::Stale, now), "stale");
        assert_eq!(next_try(State::Owned(P::Starting), now), None);
    }

    #[test]
    fn the_small_fields() {
        assert_eq!(heartbeat(None), "none");
        assert_eq!(heartbeat(Some(400)), "6 min ago");
        assert_eq!(version(None, true), "unknown");
        assert_eq!(version(Some("1.18.2"), false), "1.18.2");
        assert_eq!(version(Some("1.18.1"), true), "1.18.1 (outdated)");
        assert_eq!(owner(Owner::App), "this app");
    }

    #[test]
    fn an_owned_codex_row_shows_its_thread_resume_and_folder() {
        let now = Instant::now();
        let state = State::Owned(P::Running { since: now });
        let r = row(Owner::App, Mode::Codex, state);
        let w = watcher(config::Mode::Codex);
        let f = fields(&r, state, Some(&w), now);
        let labels: Vec<&str> = f.iter().map(|(l, _)| *l).collect();
        assert_eq!(
            labels,
            [
                "Kind",
                "Owner",
                "State",
                "PID",
                "Heartbeat",
                "cq version",
                "Thread",
                "Resume",
                "Working folder"
            ]
        );
        assert_eq!(f[0].1, "Codex (--to-codex)");
        assert_eq!(f[1].1, "this app");
        assert_eq!(f[2].1, "running");
        assert_eq!(f[3].1, "8812");
        assert_eq!(f[6].1, "019b2c4e");
        assert_eq!(f[7].1, "on");
        // The entry's folder, not the member record's.
        assert_eq!(f[8].1, "C:/work");
    }

    #[test]
    fn an_owned_agy_row_shows_its_conversation_and_no_resume() {
        let now = Instant::now();
        let state = State::Owned(P::Stopped(Reason::NotStarted));
        let mut r = row(Owner::App, Mode::Agy, state);
        r.pid = None;
        let w = watcher(config::Mode::Agy);
        let f = fields(&r, state, Some(&w), now);
        let labels: Vec<&str> = f.iter().map(|(l, _)| *l).collect();
        assert!(labels.contains(&"Conversation"));
        assert!(!labels.contains(&"Resume") && !labels.contains(&"Thread"));
        assert_eq!(f[0].1, "Antigravity CLI (--to-agy)");
        assert_eq!(f[3].1, "none");
    }

    #[test]
    fn a_status_only_row_shows_its_mode_and_record_folder() {
        let now = Instant::now();
        let r = row(Owner::Session, Mode::Inbox, State::Stale);
        let f = fields(&r, State::Stale, None, now);
        let labels: Vec<&str> = f.iter().map(|(l, _)| *l).collect();
        assert_eq!(
            labels,
            [
                "Kind",
                "Owner",
                "State",
                "PID",
                "Heartbeat",
                "cq version",
                "Working folder"
            ]
        );
        assert_eq!(f[0].1, "Claude Code (inbox)");
        assert_eq!(f[6].1, "D:/work/project");
        let mut r = r;
        r.folder = None;
        assert_eq!(fields(&r, State::Stale, None, now)[6].1, "unknown");
    }

    #[test]
    fn the_command_line_is_quoted_for_powershell() {
        let mut w = watcher(config::Mode::Codex);
        w.prompt = Some("Queue check as \"a\"; it's $HOME".to_owned());
        w.bin = PathBuf::from("C:\\Program Files\\codex\\");
        let line = command_line(Path::new("C:/Tools/cq/cq.exe"), &w);
        assert_eq!(
            line,
            "C:/Tools/cq/cq.exe watch --as a --to-codex 019b2c4e \
             --codex-bin 'C:\\Program Files\\codex\\' \
             --codex-prompt 'Queue check as \"a\"; it''s $HOME' --codex-resume"
        );
        // A quoted program needs the call operator.
        let line = command_line(Path::new("C:/My Tools/cq.exe"), &w);
        assert!(
            line.starts_with("& 'C:/My Tools/cq.exe' watch --as a "),
            "{line}"
        );
        assert_eq!(quote(OsStr::new("")), "''");
        assert_eq!(quote(OsStr::new("a,b")), "'a,b'");
        assert_eq!(
            quote(OsStr::new("C:\\work\\x-1_2.txt")),
            "C:\\work\\x-1_2.txt"
        );
    }

    #[test]
    fn rows_the_app_does_not_run_say_who_starts_them() {
        let stale = row(Owner::Session, Mode::Inbox, State::Stale);
        assert_eq!(
            not_owned(&stale, State::Stale).unwrap(),
            "Run /cq-start in the session in D:/work/project. The app cannot start inbox watchers."
        );
        let running = State::Status(status::State::Running);
        let mut r = row(Owner::Session, Mode::Inbox, running);
        r.folder = None;
        assert_eq!(
            not_owned(&r, running).unwrap(),
            "Status only. If it stops, run /cq-start in its session. The app cannot start inbox watchers."
        );
        let other = row(Owner::Other, Mode::Codex, running);
        assert!(
            not_owned(&other, running)
                .unwrap()
                .starts_with("Status only.")
        );
        let owned = row(Owner::App, Mode::Codex, State::Owned(P::HeldElsewhere));
        assert_eq!(not_owned(&owned, State::Owned(P::HeldElsewhere)), None);
    }

    #[test]
    fn last_output_falls_back_to_the_run_before() {
        let before = vec!["cq: old".to_owned()];
        let live = vec!["cq: new".to_owned()];
        assert_eq!(
            last_output(Some(live.clone()), Some(&before)),
            (live, false)
        );
        // Started again, no line yet: the last run's lines.
        assert_eq!(
            last_output(Some(Vec::new()), Some(&before)),
            (before.clone(), true)
        );
        assert_eq!(last_output(None, Some(&before)), (before, true));
        assert_eq!(last_output(None, None), (Vec::new(), false));
    }

    #[test]
    fn each_state_after_an_exit_has_an_app_action() {
        let at = Instant::now();
        let seen = |state| Seen {
            pid: 1,
            code: Some(9),
            state,
            at,
            wall: Timestamp::UNIX_EPOCH,
        };
        let s = Duration::from_secs;
        let want = [
            (P::Backoff { at: at + s(120) }, "backoff 2 min"),
            (P::Backoff { at }, "restart now"),
            (P::Failing { at: at + s(600) }, "failing, retry in 10 min"),
            (
                P::Asleep {
                    resume_at: None,
                    since: at,
                    seen: false,
                },
                "wait for wake",
            ),
            (P::HeldElsewhere, "none (held elsewhere)"),
            (P::Stopped(Reason::Owner), "none (stopped by owner)"),
            (P::Stopped(Reason::NoRestart), "none (restart: never)"),
            (P::Stopped(Reason::Error), "none (stopped on error)"),
            (P::Stopped(Reason::GaveUp), "none (gave up)"),
            (P::Stopped(Reason::SessionEnd), "none (session ending)"),
        ];
        for (state, text) in want {
            assert_eq!(app_action(&seen(state)), text, "{state:?}");
        }
    }

    fn ts(text: &str) -> Timestamp {
        text.parse().unwrap()
    }

    fn seen(pid: u32, code: Option<i32>, state: P, wall: &str) -> Seen {
        Seen {
            pid,
            code,
            state,
            at: Instant::now(),
            wall: ts(wall),
        }
    }

    #[test]
    fn recent_exits_show_utc_and_the_app_action_for_this_run() {
        let at = Instant::now();
        let lines = [
            line(Some(8812), Some(9), None),
            line(Some(4242), None, None),
            line(None, None, Some("SIGTERM")),
            line(Some(7), Some(0), None),
        ];
        let seen = [Seen {
            pid: 8812,
            code: Some(9),
            state: P::Backoff {
                at: at + Duration::from_secs(600),
            },
            at,
            wall: ts("2026-12-17T14:02:12Z"),
        }];
        let rows = exits(&lines, &seen, ts("2026-12-17T14:03:00Z"), false);
        assert_eq!(rows.len(), 4);
        assert_eq!(
            rows[0],
            ExitRow {
                time: "2026-12-17 14:02:11".to_owned(),
                pid: "8812".to_owned(),
                exit: "9".to_owned(),
                failed: true,
                reason: "error: codex queue failed 4 times".to_owned(),
                action: "backoff 10 min".to_owned(),
            }
        );
        // An exit from before this run: no app action.
        assert_eq!(rows[1].exit, "none");
        assert_eq!(rows[1].action, "");
        assert!(!rows[1].failed);
        assert_eq!(rows[2].pid, "none");
        assert_eq!(rows[2].exit, "SIGTERM");
        assert!(!rows[3].failed);
    }

    #[test]
    fn an_exit_with_no_log_line_gets_its_own_row_in_time_order() {
        let mut old = line(Some(10), Some(9), None);
        old.at = ts("2026-12-17T13:00:00Z");
        let mut new = line(Some(12), Some(0), None);
        new.at = ts("2026-12-17T15:00:00Z");
        let lines = [new, old];
        // Killed from outside at 14:00: no line in the log.
        let killed = seen(
            11,
            Some(1),
            P::Backoff { at: Instant::now() },
            "2026-12-17T14:00:00Z",
        );
        let rows = exits(&lines, &[killed], ts("2026-12-17T15:00:10Z"), false);
        let pids: Vec<&str> = rows.iter().map(|r| r.pid.as_str()).collect();
        assert_eq!(pids, ["12", "11", "10"]);
        assert_eq!(rows[1].time, "2026-12-17 14:00:00");
        assert_eq!(rows[1].exit, "1");
        assert!(rows[1].failed);
        assert_eq!(rows[1].reason, "no log line");
        assert_eq!(rows[1].action, "restart now");
        // A fresh exit waits `LOG_LAG` for its line before it shows alone.
        let fresh = seen(13, None, P::HeldElsewhere, "2026-12-17T15:00:08Z");
        let rows = exits(&lines, &[fresh], ts("2026-12-17T15:00:17Z"), false);
        assert_eq!(rows.len(), 2);
        // Longer than the first backoff and a scan, so the next start's
        // line for an exit from outside comes in first.
        assert!(LOG_LAG > SignedDuration::try_from(policy::BACKOFF[0] + SCAN).unwrap());
        // While the lines may be out of date, no exit shows alone.
        let rows = exits(&lines, &[fresh], ts("2026-12-17T16:00:00Z"), true);
        assert_eq!(rows.len(), 2);
        let rows = exits(&lines, &[fresh], ts("2026-12-17T15:00:18Z"), false);
        assert_eq!(rows[0].pid, "13");
        assert_eq!(rows[0].exit, "none");
        assert!(!rows[0].failed);
    }

    #[test]
    fn recent_exits_keep_at_most_exits_kept_newest_first() {
        let lines: Vec<Line> = (0..EXITS_KEPT as u32)
            .map(|i| {
                let mut l = line(Some(100 + i), Some(9), None);
                l.at = ts("2026-12-17T10:00:00Z") + SignedDuration::from_secs(i64::from(i));
                l
            })
            .rev()
            .collect();
        let seen = [seen(5, Some(9), P::HeldElsewhere, "2026-12-17T11:00:00Z")];
        let rows = exits(&lines, &seen, ts("2026-12-17T12:00:00Z"), false);
        assert_eq!(rows.len(), EXITS_KEPT);
        assert_eq!(rows[0].pid, "5");
        // The oldest line went.
        assert_eq!(rows[EXITS_KEPT - 1].pid, "101");
    }

    #[test]
    fn a_reused_pid_matches_only_the_line_near_its_exit() {
        let mut old = line(Some(8812), Some(9), None);
        old.at = ts("2026-12-16T09:00:00Z");
        let mut new = line(Some(8812), Some(64), None);
        new.at = ts("2026-12-17T14:02:11Z");
        let s = seen(
            8812,
            Some(64),
            P::Stopped(Reason::Error),
            "2026-12-17T14:02:12Z",
        );
        let rows = exits(&[new, old], &[s], ts("2026-12-17T14:03:00Z"), false);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].action, "none (stopped on error)");
        // The day-old line of the same PID is another process.
        assert_eq!(rows[1].action, "");
        // Too far from every line: its own row, and no line takes it.
        let mut far = s;
        far.wall = ts("2026-12-17T14:04:00Z");
        let rows = exits(
            &[new_line_at("2026-12-17T14:02:11Z")],
            &[far],
            ts("2026-12-17T14:05:00Z"),
            false,
        );
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].reason, "no log line");
        assert_eq!(rows[1].action, "");
    }

    #[test]
    fn a_line_written_at_the_next_start_takes_the_exit_from_outside() {
        // Killed at 14:00, backoff 2 min: the next start at 14:02 writes
        // the line with the old PID and its own time.
        let mut late = line(Some(8812), None, None);
        late.at = ts("2026-12-17T14:02:05Z");
        late.reason = format!(
            "{} (last heartbeat 2026-12-17T13:59:50Z); found by PID 9000",
            cq::exitlog::NO_LOG_REASON
        );
        let mut older = line(Some(8812), Some(9), None);
        older.at = ts("2026-12-16T09:00:00Z");
        let killed = seen(
            8812,
            Some(1),
            P::Backoff {
                at: Instant::now() + Duration::from_secs(120),
            },
            "2026-12-17T14:00:00Z",
        );
        let rows = exits(
            &[late.clone(), older.clone()],
            &[killed],
            ts("2026-12-17T14:03:00Z"),
            false,
        );
        // One row for the kill, with the app's action; no "no log line".
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].pid, "8812");
        assert!(rows[0].reason.starts_with(cq::exitlog::NO_LOG_REASON));
        assert!(rows[0].action.starts_with("backoff"), "{:?}", rows[0]);
        assert_eq!(rows[1].action, "");
        // An exit after the line's time is not the one it reports.
        let mut after = killed;
        after.wall = ts("2026-12-17T14:02:30Z");
        let rows = exits(&[late, older], &[after], ts("2026-12-17T14:03:00Z"), false);
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[0].reason, "no log line");
        assert_eq!(rows[1].action, "");
    }

    #[test]
    fn every_powershell_single_quote_is_doubled() {
        assert_eq!(quote(OsStr::new("it\u{2019}s")), "'it\u{2019}\u{2019}s'");
        assert_eq!(
            quote(OsStr::new("\u{2018}a\u{201A}b\u{201B}'")),
            "'\u{2018}\u{2018}a\u{201A}\u{201A}b\u{201B}\u{201B}'''"
        );
    }

    fn new_line_at(at: &str) -> Line {
        let mut l = line(Some(8812), Some(64), None);
        l.at = ts(at);
        l
    }
}
