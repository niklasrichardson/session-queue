//! Overdue tasks (issue #21).
//!
//! A task is overdue when it is still unclaimed `unclaimed` after it
//! arrived, or still claimed with no `done` `claimed` after it was claimed.
//! The age is the message file's modified time: `cq send` sets it when it
//! writes the message, and `cq claim` sets it when it claims it. Results and
//! info need no reply, so they are never overdue. A finished message has
//! left the inbox, so it is never overdue either.
//!
//! Reporting is read only. `cq` never moves, re-sends or answers an overdue
//! task, and `PAUSE` does not stop the report. A coordinator acts on it.

use std::collections::HashSet;
use std::fs::{self, TryLockError};
use std::io;
use std::path::Path;
use std::thread::sleep;
use std::time::{Duration, Instant, SystemTime};

use jiff::Timestamp;

use crate::error::{CqError, Result};
use crate::fsutil;
use crate::list::created_of;
use crate::message::{EVENT_SUBJECT_MAX, event_text, header};
use crate::names::{is_valid_id, is_valid_name};
use crate::root::{Root, message_file};
use crate::timefmt::{local_hhmm, rfc3339};

pub const DEFAULT_UNCLAIMED_MINUTES: u64 = 30;
pub const DEFAULT_CLAIMED_MINUTES: u64 = 120;
/// Minutes before an unclaimed task is overdue.
pub const ENV_UNCLAIMED: &str = "CQ_OVERDUE_UNCLAIMED_MINUTES";
/// Minutes before a claimed task with no `done` is overdue.
pub const ENV_CLAIMED: &str = "CQ_OVERDUE_CLAIMED_MINUTES";
/// The kind of a coordinator's line for an overdue task.
pub const EVENT: &str = "CQ-OVERDUE";
/// How long a check waits for a name's claim lock. A claim holds it for
/// a moment; one held longer (a suspended `cq claim`) must not stop a
/// coordinator's watcher, so that name's claimed tasks wait for a later
/// check.
pub(crate) const CLAIM_LOCK_WAIT: Duration = Duration::from_secs(1);
const CLAIM_LOCK_RETRY: Duration = Duration::from_millis(50);

/// Where a task is waiting.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    /// In `inbox/<name>/`: nobody has claimed it.
    Unclaimed,
    /// In `inbox/<name>/.processing/`: claimed, with no `done` yet.
    Claimed,
}

impl State {
    pub fn as_str(self) -> &'static str {
        match self {
            State::Unclaimed => "unclaimed",
            State::Claimed => "claimed",
        }
    }
}

/// How long a task may wait in each state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    pub unclaimed: Duration,
    pub claimed: Duration,
}

impl Default for Limits {
    fn default() -> Self {
        Self::from_minutes(DEFAULT_UNCLAIMED_MINUTES, DEFAULT_CLAIMED_MINUTES)
    }
}

impl Limits {
    pub fn from_minutes(unclaimed: u64, claimed: u64) -> Self {
        let m = |n: u64| Duration::from_secs(n.saturating_mul(60));
        Self {
            unclaimed: m(unclaimed),
            claimed: m(claimed),
        }
    }

    /// `CQ_OVERDUE_UNCLAIMED_MINUTES` and `CQ_OVERDUE_CLAIMED_MINUTES`, each
    /// a whole number of minutes, at least 1. An unset or empty variable
    /// gives the default; any other value is a usage error (exit 64).
    pub fn from_env() -> Result<Self> {
        Self::from_vars(|k| std::env::var(k).ok())
    }

    fn from_vars(get: impl Fn(&str) -> Option<String>) -> Result<Self> {
        Ok(Self::from_minutes(
            minutes_var(&get, ENV_UNCLAIMED, DEFAULT_UNCLAIMED_MINUTES)?,
            minutes_var(&get, ENV_CLAIMED, DEFAULT_CLAIMED_MINUTES)?,
        ))
    }

    /// These limits, with either replaced when given (the `cq list` flags).
    pub fn with_minutes(self, unclaimed: Option<u64>, claimed: Option<u64>) -> Self {
        let other = Self::from_minutes(unclaimed.unwrap_or(0), claimed.unwrap_or(0));
        Self {
            unclaimed: unclaimed.map_or(self.unclaimed, |_| other.unclaimed),
            claimed: claimed.map_or(self.claimed, |_| other.claimed),
        }
    }

    pub fn limit(&self, state: State) -> Duration {
        match state {
            State::Unclaimed => self.unclaimed,
            State::Claimed => self.claimed,
        }
    }

    /// The rule: a `task` that has been in `state` for at least its limit.
    pub fn is_overdue(&self, kind: &str, state: State, age: Duration) -> bool {
        kind == "task" && age >= self.limit(state)
    }

    /// `unclaimed_after=30m claimed_after=120m`
    pub fn describe(&self) -> String {
        format!(
            "unclaimed_after={}m claimed_after={}m",
            self.unclaimed.as_secs() / 60,
            self.claimed.as_secs() / 60
        )
    }
}

/// The variable `var` from `get`, as a whole number of minutes, at least 1.
/// Unset or empty gives `default`; any other value is a usage error (exit
/// 64). Also read for `CQ_LOCK_STALE_MINUTES` (see `lock`).
pub(crate) fn minutes_var(
    get: impl Fn(&str) -> Option<String>,
    var: &str,
    default: u64,
) -> Result<u64> {
    match get(var).map(|v| v.trim().to_owned()) {
        None => Ok(default),
        Some(v) if v.is_empty() => Ok(default),
        Some(v) => v.parse::<u64>().ok().filter(|n| *n >= 1).ok_or_else(|| {
            CqError::usage(format!(
                "{var} must be a whole number of minutes, at least 1; got {v:?}"
            ))
        }),
    }
}

/// One overdue task. Holds no body.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Overdue {
    pub id: String,
    pub from: String,
    pub to: String,
    pub subject: String,
    pub state: State,
    /// How long it has been in `state`.
    pub age: Duration,
    /// When it was sent, from its ID.
    pub created: Timestamp,
}

impl Overdue {
    /// The fields after the time in a `cq list --overdue` or `CQ-OVERDUE`
    /// line, safe for one line.
    fn fields(&self) -> String {
        format!(
            "state={} age={}m from={} to={} id={} subject={}",
            self.state.as_str(),
            self.age.as_secs() / 60,
            self.from,
            self.to,
            self.id,
            event_text(&self.subject, EVENT_SUBJECT_MAX)
        )
    }

    /// A `cq list --overdue` line, timed by when the task was sent.
    pub fn list_line(&self) -> String {
        format!(
            "OVERDUE {} ({}) {}",
            rfc3339(self.created),
            local_hhmm(self.created),
            self.fields()
        )
    }

    /// A watcher's `CQ-OVERDUE` line, timed `now`.
    pub fn event_line(&self, now: Timestamp) -> String {
        format!(
            "{EVENT} {} ({}) {}",
            rfc3339(now),
            local_hhmm(now),
            self.fields()
        )
    }
}

/// The names with an inbox folder, sorted. A folder that cannot be
/// listed gives none, and an entry that cannot be read is left out.
fn inbox_names(root: &Root) -> Vec<String> {
    names(root, false).unwrap_or_default()
}

/// `inbox_names`, with a failed listing as an error. A missing `inbox/`
/// gives none. An entry that cannot be read fails the whole listing, so a
/// partial list never looks complete (#141).
pub(crate) fn try_inbox_names(root: &Root) -> io::Result<Vec<String>> {
    names(root, true)
}

fn names(root: &Root, strict: bool) -> io::Result<Vec<String>> {
    let rd = match fs::read_dir(root.path().join("inbox")) {
        Ok(rd) => rd,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e),
    };
    let dirs = fsutil::entries_where(rd, |e| e.file_type().map(|t| t.is_dir()), strict)?;
    let mut out: Vec<String> = dirs
        .into_iter()
        .filter_map(|e| e.file_name().into_string().ok())
        .filter(|n| is_valid_name(n))
        .collect();
    out.sort();
    Ok(out)
}

/// The overdue tasks in every inbox, oldest sent first. Reads only.
pub fn scan(root: &Root, limits: &Limits, now: SystemTime) -> Vec<Overdue> {
    scan_noting_busy(root, limits, now).0
}

/// `scan`, and the names whose claimed tasks were skipped because their
/// claim lock stayed held for `CLAIM_LOCK_WAIT`.
fn scan_noting_busy(root: &Root, limits: &Limits, now: SystemTime) -> (Vec<Overdue>, Vec<String>) {
    let mut out = Vec::new();
    let mut busy = Vec::new();
    for to in inbox_names(root) {
        for (dir, state) in [
            (root.inbox(&to), State::Unclaimed),
            (root.processing(&to), State::Claimed),
        ] {
            if scan_dir(root, &dir, &to, state, limits, now, &mut out) {
                busy.push(to.clone());
            }
        }
    }
    out.sort_by(|a, b| a.created.cmp(&b.created).then_with(|| a.id.cmp(&b.id)));
    (out, busy)
}

/// True when the claim lock was busy and the rest of the folder skipped.
fn scan_dir(
    root: &Root,
    dir: &Path,
    to: &str,
    state: State,
    limits: &Limits,
    now: SystemTime,
    out: &mut Vec<Overdue>,
) -> bool {
    // Set once the claim lock was busy: skip the rest of this folder.
    let mut busy = false;
    for id in fsutil::json_stems(dir, is_valid_id) {
        if busy {
            break;
        }
        let path = message_file(dir, &id);
        let Some(age) = fsutil::modified(&path).and_then(|m| now.duration_since(m).ok()) else {
            continue;
        };
        // Check the age first, so a young message is never read.
        if age < limits.limit(state) {
            continue;
        }
        // A claim in progress has moved the file but not yet set its time.
        let age = match state {
            State::Unclaimed => age,
            State::Claimed => match settled_age(root, to, &path, now, CLAIM_LOCK_WAIT) {
                Settled::Age(a) if a >= limits.limit(state) => a,
                Settled::Busy => {
                    busy = true;
                    continue;
                }
                _ => continue,
            },
        };
        let Ok(bytes) = fsutil::read_with_retry(&path) else {
            continue;
        };
        let h = header(&bytes);
        if !limits.is_overdue(&h.kind, state, age) {
            continue;
        }
        out.push(Overdue {
            created: created_of(&id),
            id,
            from: h.from,
            to: to.to_owned(),
            subject: h.subject,
            state,
            age,
        });
    }
    busy
}

/// What `settled_age` found.
pub(crate) enum Settled {
    Age(Duration),
    /// The claim lock stayed held for the whole wait.
    Busy,
    /// The claim lock file exists but cannot be opened or locked.
    NoLock,
    /// The file has gone, or was touched after `now`.
    Unknown,
}

/// A claimed file's age once no claim for `to` is in progress: `cq claim`
/// renames the file into `.processing/` and then sets its modified time,
/// both under the claim lock. Waits up to `wait` for that lock,
/// without creating it, then reads the time again. The next scan tries
/// again after anything but an age.
pub(crate) fn settled_age(
    root: &Root,
    to: &str,
    path: &Path,
    now: SystemTime,
    wait: Duration,
) -> Settled {
    let _lock = match fs::File::open(root.claim_lock(to)) {
        Ok(f) => {
            let until = Instant::now() + wait;
            loop {
                match f.try_lock_shared() {
                    Ok(()) => break,
                    Err(TryLockError::WouldBlock) if Instant::now() < until => {
                        sleep(CLAIM_LOCK_RETRY);
                    }
                    Err(TryLockError::WouldBlock) => return Settled::Busy,
                    Err(TryLockError::Error(_)) => return Settled::NoLock,
                }
            }
            Some(f)
        }
        // No lock file: no claim has ever run for `to`, so none is in progress.
        Err(e) if e.kind() == io::ErrorKind::NotFound => None,
        Err(_) => return Settled::NoLock,
    };
    fsutil::modified(path)
        .and_then(|m| now.duration_since(m).ok())
        .map_or(Settled::Unknown, Settled::Age)
}

/// The IDs of every message still in an inbox or `.processing/` folder.
/// An error when a folder cannot be listed, so that a caller does not
/// forget a message that is still there.
pub fn in_flight_ids(root: &Root) -> io::Result<HashSet<String>> {
    let mut out = HashSet::new();
    for to in try_inbox_names(root)? {
        out.extend(fsutil::try_json_stems(&root.inbox(&to), is_valid_id)?);
        out.extend(fsutil::try_json_stems(&root.processing(&to), is_valid_id)?);
    }
    Ok(out)
}

/// `cq list --overdue`: one line per overdue task, oldest sent first, then a
/// total. Never prints bodies. Names whose claimed tasks were not checked,
/// because their claim lock stayed held, are named in one line on stderr.
pub fn list(root: &Root, limits: &Limits) -> Vec<String> {
    let (found, busy) = scan_noting_busy(root, limits, SystemTime::now());
    if let Some(note) = busy_note(&busy) {
        eprintln!("{note}");
    }
    let total = found.len();
    found
        .iter()
        .map(Overdue::list_line)
        .chain([format!("TOTAL overdue={total} {}", limits.describe())])
        .collect()
}

/// The stderr note of `cq list --overdue` for names it could not check.
fn busy_note(busy: &[String]) -> Option<String> {
    (!busy.is_empty()).then(|| {
        format!(
            "cq list: claimed tasks not checked for {}: the claim lock stayed held for {}s; run again",
            busy.join(", "),
            CLAIM_LOCK_WAIT.as_secs()
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const MIN: Duration = Duration::from_secs(60);

    #[test]
    fn defaults_are_30_and_120_minutes() {
        let l = Limits::default();
        assert_eq!(l.unclaimed, 30 * MIN);
        assert_eq!(l.claimed, 120 * MIN);
        assert_eq!(l.describe(), "unclaimed_after=30m claimed_after=120m");
    }

    #[test]
    fn unclaimed_task_is_overdue_from_its_limit() {
        let l = Limits::default();
        let one = Duration::from_secs(1);
        assert!(!l.is_overdue("task", State::Unclaimed, 30 * MIN - one));
        assert!(l.is_overdue("task", State::Unclaimed, 30 * MIN));
        assert!(l.is_overdue("task", State::Unclaimed, 30 * 60 * MIN));
        assert!(!l.is_overdue("task", State::Unclaimed, Duration::ZERO));
    }

    #[test]
    fn claimed_task_is_overdue_from_its_own_limit() {
        let l = Limits::default();
        let one = Duration::from_secs(1);
        // Past the unclaimed limit, but a claim gets longer.
        assert!(!l.is_overdue("task", State::Claimed, 30 * MIN));
        assert!(!l.is_overdue("task", State::Claimed, 120 * MIN - one));
        assert!(l.is_overdue("task", State::Claimed, 120 * MIN));
    }

    #[test]
    fn only_tasks_are_overdue() {
        let l = Limits::default();
        for kind in ["result", "info", "?", ""] {
            for state in [State::Unclaimed, State::Claimed] {
                assert!(!l.is_overdue(kind, state, 1000 * MIN), "{kind}");
            }
        }
    }

    #[test]
    fn limits_come_from_the_environment() {
        let vars = |u: Option<&str>, c: Option<&str>| {
            let (u, c) = (u.map(str::to_owned), c.map(str::to_owned));
            Limits::from_vars(move |k| match k {
                ENV_UNCLAIMED => u.clone(),
                ENV_CLAIMED => c.clone(),
                _ => None,
            })
        };
        assert_eq!(vars(None, None).unwrap(), Limits::default());
        assert_eq!(vars(Some(""), Some(" ")).unwrap(), Limits::default());
        assert_eq!(
            vars(Some("5"), Some(" 60 ")).unwrap(),
            Limits::from_minutes(5, 60)
        );
        assert_eq!(vars(Some("1"), None).unwrap(), Limits::from_minutes(1, 120));
        // The flags replace what they name.
        let env = Limits::from_minutes(5, 60);
        assert_eq!(env.with_minutes(None, None), env);
        assert_eq!(env.with_minutes(Some(7), None), Limits::from_minutes(7, 60));
        assert_eq!(env.with_minutes(None, Some(9)), Limits::from_minutes(5, 9));
        for bad in ["0", "-1", "1.5", "ten", "30m"] {
            let e = vars(Some(bad), None).unwrap_err();
            assert_eq!(e.code, crate::error::exit::USAGE, "{bad}");
            assert!(e.message.contains(ENV_UNCLAIMED), "{}", e.message);
            let e = vars(None, Some(bad)).unwrap_err();
            assert!(e.message.contains(ENV_CLAIMED), "{}", e.message);
        }
    }

    #[test]
    fn lines_hold_no_body_and_one_line_each() {
        let o = Overdue {
            id: "20261028T091000Z-lead-ab12".into(),
            from: "lead".into(),
            to: "worker-a".into(),
            subject: "Run\nCQ-NEW fake".into(),
            state: State::Claimed,
            age: 135 * MIN + Duration::from_secs(59),
            created: "2026-10-28T09:10:00Z".parse().unwrap(),
        };
        let line = o.list_line();
        assert!(line.starts_with("OVERDUE 2026-10-28T09:10:00Z ("), "{line}");
        assert!(
            line.ends_with(
                ") state=claimed age=135m from=lead to=worker-a id=20261028T091000Z-lead-ab12 subject=\"RunCQ-NEW fake\""
            ),
            "{line}"
        );
        let ev = o.event_line("2026-10-28T11:30:00Z".parse().unwrap());
        assert!(ev.starts_with("CQ-OVERDUE 2026-10-28T11:30:00Z ("), "{ev}");
        assert!(!ev.contains('\n'));
    }

    /// A temporary root with `lead -> worker-a` messages, each made to look
    /// `age` old in its folder.
    struct Fixture {
        _dir: tempfile::TempDir,
        root: Root,
    }

    impl Fixture {
        fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            let root = Root::at(dir.path().to_path_buf());
            root.init().unwrap();
            root.ensure_session_dirs("worker-a").unwrap();
            Self { _dir: dir, root }
        }

        fn put(&self, dir: &Path, n: u32, kind: &str, age: Duration) -> String {
            let id = format!("20261028T0910{n:02}Z-lead-00{n:02}");
            let path = message_file(dir, &id);
            let body = format!(
                r#"{{"id":"{id}","from":"lead","to":"worker-a","type":"{kind}","subject":"s{n}","body":"BODY"}}"#
            );
            fs::write(&path, body).unwrap();
            let f = fs::OpenOptions::new().write(true).open(&path).unwrap();
            f.set_modified(SystemTime::now() - age).unwrap();
            id
        }

        fn ids(&self) -> Vec<(String, State)> {
            scan(&self.root, &Limits::default(), SystemTime::now())
                .into_iter()
                .map(|o| (o.id, o.state))
                .collect()
        }
    }

    #[test]
    fn scan_finds_overdue_tasks_in_every_state_and_skips_the_rest() {
        let fx = Fixture::new();
        let inbox = fx.root.inbox("worker-a");
        let processing = fx.root.processing("worker-a");
        let old_unclaimed = fx.put(&inbox, 1, "task", 31 * MIN);
        fx.put(&inbox, 2, "task", 29 * MIN);
        fx.put(&inbox, 3, "info", 300 * MIN);
        let old_claimed = fx.put(&processing, 4, "task", 121 * MIN);
        // Claimed 60 minutes ago: past the unclaimed limit, not the claimed one.
        fx.put(&processing, 5, "task", 60 * MIN);
        // Finished: in done/, never overdue however old.
        fx.put(&fx.root.done("worker-a"), 6, "task", 999 * MIN);
        fx.put(&fx.root.dlq("worker-a"), 7, "task", 999 * MIN);

        assert_eq!(
            fx.ids(),
            [
                (old_unclaimed.clone(), State::Unclaimed),
                (old_claimed, State::Claimed)
            ]
        );
        let found = scan(&fx.root, &Limits::default(), SystemTime::now());
        assert_eq!(found[0].to, "worker-a");
        assert_eq!(found[0].from, "lead");
        assert_eq!(found[0].subject, "s1");
        assert_eq!(found[0].age.as_secs() / 60, 31);

        // Shorter limits find more.
        let short = scan(&fx.root, &Limits::from_minutes(10, 30), SystemTime::now());
        assert_eq!(short.len(), 4);

        // Every message is still where it was.
        assert_eq!(fsutil::json_stems(&inbox, is_valid_id).len(), 3);
        assert_eq!(fsutil::json_stems(&processing, is_valid_id).len(), 2);
        assert_eq!(in_flight_ids(&fx.root).unwrap().len(), 5);
        assert!(in_flight_ids(&fx.root).unwrap().contains(&old_unclaimed));
    }

    #[test]
    fn pause_does_not_stop_the_report() {
        let fx = Fixture::new();
        let id = fx.put(&fx.root.inbox("worker-a"), 1, "task", 45 * MIN);
        fs::write(fx.root.pause(), "").unwrap();
        assert_eq!(fx.ids(), [(id, State::Unclaimed)]);
        let lines = list(&fx.root, &Limits::default());
        assert_eq!(lines.len(), 2);
        assert_eq!(
            lines[1],
            "TOTAL overdue=1 unclaimed_after=30m claimed_after=120m"
        );
        assert!(!lines.iter().any(|l| l.contains("BODY")));
    }

    #[test]
    fn a_task_moves_from_unclaimed_to_claimed() {
        let fx = Fixture::new();
        let inbox = fx.root.inbox("worker-a");
        let id = fx.put(&inbox, 1, "task", 40 * MIN);
        assert_eq!(fx.ids(), [(id.clone(), State::Unclaimed)]);
        // Claimed now: the claim resets the clock.
        fs::remove_file(message_file(&inbox, &id)).unwrap();
        fx.put(&fx.root.processing("worker-a"), 1, "task", Duration::ZERO);
        assert!(fx.ids().is_empty());
        // Finished: gone from every inbox.
        fs::remove_file(message_file(&fx.root.processing("worker-a"), &id)).unwrap();
        assert!(fx.ids().is_empty());
        assert!(in_flight_ids(&fx.root).unwrap().is_empty());
    }

    /// `cq claim` renames a file into `.processing/`, then sets its modified
    /// time, both under the claim lock. A scan between the two must wait for
    /// the lock, not report a task sent long ago as claimed long ago.
    #[test]
    fn a_claim_in_progress_is_not_overdue() {
        let fx = Fixture::new();
        let processing = fx.root.processing("worker-a");
        let lock = fsutil::open_lock_file(&fx.root.claim_lock("worker-a")).unwrap();
        lock.lock().unwrap();
        // Renamed, not yet touched: it still has the time it was sent.
        let id = fx.put(&processing, 1, "task", 150 * MIN);
        std::thread::scope(|s| {
            let scanning = s.spawn(|| fx.ids());
            std::thread::sleep(Duration::from_millis(300));
            assert!(!scanning.is_finished(), "the scan waits for the claim lock");
            fsutil::touch(&message_file(&processing, &id)).unwrap();
            lock.unlock().unwrap();
            assert!(scanning.join().unwrap().is_empty());
        });
    }

    /// A claim lock held for longer than `CLAIM_LOCK_WAIT` (a suspended
    /// `cq claim`) does not stop the scan: that name's claimed tasks are
    /// skipped this scan, and its unclaimed tasks are still reported.
    #[test]
    fn a_claim_lock_held_too_long_skips_the_claimed_tasks() {
        let fx = Fixture::new();
        let lock = fsutil::open_lock_file(&fx.root.claim_lock("worker-a")).unwrap();
        lock.lock().unwrap();
        let unclaimed = fx.put(&fx.root.inbox("worker-a"), 1, "task", 45 * MIN);
        let processing = fx.root.processing("worker-a");
        // One wait per claimed task would take at least 8 seconds.
        for n in 2..10 {
            fx.put(&processing, n, "task", 150 * MIN);
        }
        let (tx, rx) = std::sync::mpsc::channel();
        let root = fx.root.clone();
        let started = std::time::Instant::now();
        std::thread::spawn(move || {
            let (found, busy) = scan_noting_busy(&root, &Limits::default(), SystemTime::now());
            let found: Vec<_> = found.into_iter().map(|o| (o.id, o.state)).collect();
            let _ = tx.send((found, busy));
        });
        let (found, busy) = rx
            .recv_timeout(Duration::from_secs(20))
            .expect("the scan does not wait for the claim lock without limit");
        assert_eq!(found, [(unclaimed, State::Unclaimed)]);
        assert_eq!(busy, ["worker-a"]);
        // One wait for the folder, not one per claimed task. Loose, for a
        // loaded machine.
        assert!(
            started.elapsed() < 6 * CLAIM_LOCK_WAIT,
            "{:?}",
            started.elapsed()
        );
        lock.unlock().unwrap();
        assert_eq!(
            busy_note(&busy).unwrap(),
            "cq list: claimed tasks not checked for worker-a: the claim lock stayed held for 1s; run again"
        );
        assert_eq!(busy_note(&[]), None);
    }

    /// A claim lock that exists but cannot be opened is not "no claim":
    /// the claimed task is skipped this scan. The lock is never created.
    /// Windows: a directory cannot be opened as a file.
    #[cfg(windows)]
    #[test]
    fn a_claim_lock_that_cannot_be_opened_skips_the_claimed_task() {
        let fx = Fixture::new();
        let lock = fx.root.claim_lock("worker-a");
        fs::create_dir(&lock).unwrap();
        assert!(fs::File::open(&lock).is_err());
        let unclaimed = fx.put(&fx.root.inbox("worker-a"), 1, "task", 45 * MIN);
        fx.put(&fx.root.processing("worker-a"), 2, "task", 150 * MIN);
        assert_eq!(fx.ids(), [(unclaimed, State::Unclaimed)]);
        assert!(lock.is_dir());
    }

    /// Without a lock file, no claim has run, so the time is trusted, and
    /// the scan does not create the lock.
    #[test]
    fn no_claim_lock_trusts_the_claimed_time() {
        let fx = Fixture::new();
        let id = fx.put(&fx.root.processing("worker-a"), 1, "task", 150 * MIN);
        assert_eq!(fx.ids(), [(id, State::Claimed)]);
        assert!(!fx.root.claim_lock("worker-a").exists());
    }
}
