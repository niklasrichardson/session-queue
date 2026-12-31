//! The row model: one row per watcher name, with its owner, state and
//! facts, for the window, the tray icon and the toasts.
//!
//! Two parts, so that the rules are pure and tested on a fake clock:
//!
//! - `Files::read` reads the queue root: the member records, each name's
//!   `cq status` state and the files behind it, and `watch-exits.log`. It
//!   only reads. The member records and the exit log are read again only
//!   when their size or modification time changes, so a 2 s scan does not
//!   read up to 2 MiB of log each time.
//! - `Model::update` turns one read, the owned watchers' policy states and
//!   the time into rows. It keeps what it saw between scans: which names
//!   ran in this run, which are stale, and when the clock last jumped.
//!
//! Rows: every name in the accepted config (owner `app`), and every name in
//! `members/`: `session` for a member mode `inbox`, `monitor` or
//! `agy-session`, `other` for `codex` or `agy` (a watcher that something
//! else runs, such as `start-watchers.ps1`). Owned rows take their state
//! from the restart policy; the others from `cq status`, plus `stale`.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs;
use std::io;
use std::time::{Duration, Instant, SystemTime};

use cq::Root;
use cq::exitlog::{self, Line};
use cq::members::Mode;
use cq::status::{self, Status};
use jiff::{SignedDuration, Timestamp};

use crate::config;
use crate::policy;

/// The most exit lines kept per name, newest first.
pub const EXITS_KEPT: usize = 20;

/// A heartbeat older than this, with the watcher stopped and a member
/// record, is `stale`.
pub const STALE_AFTER: Duration = Duration::from_secs(90);

/// A scan this much later than expected means the PC slept (or the clock
/// was set forward).
pub const CLOCK_JUMP: Duration = Duration::from_secs(30);

/// After such a jump, nothing turns stale for this long: the watchers need
/// a moment to beat again after the PC wakes.
pub const RESUME_GRACE: Duration = Duration::from_secs(90);

/// Who runs a name's watcher.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Owner {
    /// In the accepted config: the app starts and stops it.
    App,
    /// A session's own watcher (`inbox`, `monitor`, `agy-session`): status
    /// only; the session must run `/cq-start`.
    Session,
    /// A `codex` or `agy` watcher that is not in the config, for example
    /// one that `start-watchers.ps1` runs. Status only.
    Other,
}

impl Owner {
    pub fn as_str(self) -> &'static str {
        match self {
            Owner::App => "app",
            Owner::Session => "session",
            Owner::Other => "other",
        }
    }
}

/// What a watcher wakes, by its mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Codex,
    AntigravityCli,
    ClaudeCode,
    AntigravitySession,
}

impl Kind {
    pub fn of(mode: Mode) -> Kind {
        match mode {
            Mode::Codex => Kind::Codex,
            Mode::Agy => Kind::AntigravityCli,
            Mode::Inbox | Mode::Monitor => Kind::ClaudeCode,
            Mode::AgySession => Kind::AntigravitySession,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Kind::Codex => "Codex",
            Kind::AntigravityCli => "Antigravity CLI",
            Kind::ClaudeCode => "Claude Code",
            Kind::AntigravitySession => "Antigravity session",
        }
    }
}

/// A row's state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    /// An owned row: the restart policy's state.
    Owned(policy::State),
    /// A status-only row: what `cq status` says.
    Status(status::State),
    /// A status-only row whose watcher is stopped, whose heartbeat is over
    /// `stale_after` old, and which has a member record.
    Stale,
}

impl State {
    /// The word the window shows.
    pub fn as_str(self) -> &'static str {
        match self {
            State::Owned(s) => match s {
                // A stop the owner must act on has its own word, so the
                // same word never shows in two colours.
                policy::State::Stopped(policy::Reason::Error) => "stopped (error)",
                policy::State::Stopped(policy::Reason::GaveUp) => "gave up",
                policy::State::Stopped(_) => "stopped",
                policy::State::Starting => "starting",
                policy::State::Running { .. } => "running",
                policy::State::Stopping { .. } => "stopping",
                policy::State::Backoff { .. } => "backoff",
                policy::State::Failing { .. } => "failing",
                policy::State::Asleep { .. } => "asleep",
                policy::State::HeldElsewhere => "held elsewhere",
            },
            State::Status(s) => s.as_str(),
            State::Stale => "stale",
        }
    }
}

/// A member record: `members/<key>`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Member {
    pub name: String,
    /// Line 4. A missing or unknown word reads as `monitor`, as in `cq`.
    pub mode: Mode,
    /// Line 3: the session's working folder; `None` when empty.
    pub folder: Option<String>,
}

/// What one read of the root found for one name.
#[derive(Debug, Clone)]
pub struct NameFacts {
    /// The record of the first key (by key) that names it, if any.
    pub member: Option<Member>,
    pub status: Status,
    /// The time of the last heartbeat.
    pub beat: Option<Timestamp>,
    /// The process ID in the pid file.
    pub pid: Option<u32>,
    /// The version the watcher recorded; only with a pid file.
    pub version: Option<String>,
    /// A pid file whose watcher does not run this `cq`'s version.
    pub outdated: bool,
    /// Lines for the name from `watch-exits.log` and `.old`, newest first,
    /// at most `EXITS_KEPT`.
    pub exits: Vec<Line>,
}

/// One read of the root.
#[derive(Debug, Clone, Default)]
pub struct Facts {
    pub names: BTreeMap<String, NameFacts>,
    /// Entries in `members/` that are not a readable record. The window
    /// says how many, or a short list looks complete.
    pub unreadable: usize,
    /// The queue's `PAUSE` file exists.
    pub paused: bool,
}

/// The size and modification time of a file; `None` if it cannot be read.
type Stamp = Option<(u64, SystemTime)>;

fn stamp(meta: io::Result<fs::Metadata>) -> Stamp {
    meta.ok().and_then(|m| Some((m.len(), m.modified().ok()?)))
}

/// Reads the root, and keeps the member records and the exit log between
/// reads.
#[derive(Debug, Default)]
pub struct Files {
    /// By key: the record's stamp, and the record, or `None` for one that
    /// is not readable.
    members: HashMap<String, (Stamp, Option<Member>)>,
    /// The stamps of `watch-exits.log` and `.old`, and their lines by name,
    /// newest first.
    exits: Option<([Stamp; 2], ExitsByName)>,
}

/// Exit lines by name, newest first.
type ExitsByName = HashMap<String, Vec<Line>>;

impl Files {
    /// Read every name in `members/`, and each name in `extra` (the
    /// accepted config's names). A missing `members/` gives no records; any
    /// other error listing it is returned, so that the window does not show
    /// it as an empty list.
    pub fn read(&mut self, root: &Root, extra: &[String]) -> io::Result<Facts> {
        let (members, unreadable) = self.read_members(root)?;
        let exits = self.read_exits(root);
        let mut names: BTreeSet<&str> = members.keys().map(String::as_str).collect();
        names.extend(extra.iter().map(String::as_str));
        let names = names
            .into_iter()
            .map(|name| {
                let (status, live) = status::read_live(root, name);
                let version = live
                    .pid_file
                    .then(|| live.version().map(str::to_owned))
                    .flatten();
                let outdated = live.pid_file && cq::record::is_outdated(version.as_deref());
                let facts = NameFacts {
                    member: members.get(name).cloned(),
                    status,
                    beat: live.beat,
                    pid: live.pid,
                    version,
                    outdated,
                    exits: exits.get(name).cloned().unwrap_or_default(),
                };
                (name.to_owned(), facts)
            })
            .collect();
        Ok(Facts {
            names,
            unreadable,
            paused: root.pause().exists(),
        })
    }

    /// The member records by name (the first key that names it), and the
    /// count of entries that are not a readable record: as
    /// `cq::members::members_checked` counts them. A record is read again
    /// only when its size or modification time changes.
    fn read_members(&mut self, root: &Root) -> io::Result<(BTreeMap<String, Member>, usize)> {
        let rd = match fs::read_dir(root.members()) {
            Ok(rd) => rd,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                self.members.clear();
                return Ok((BTreeMap::new(), 0));
            }
            Err(e) => return Err(e),
        };
        let mut seen = HashMap::new();
        let mut unreadable = 0;
        for entry in rd {
            let Ok(entry) = entry else {
                unreadable += 1;
                continue;
            };
            if !entry.file_type().map(|t| t.is_file()).unwrap_or(false) {
                unreadable += 1;
                continue;
            }
            let Ok(key) = entry.file_name().into_string() else {
                unreadable += 1;
                continue;
            };
            let st = stamp(entry.metadata());
            let (st, record) = match self.members.remove(&key) {
                Some((old, record)) if st.is_some() && old == st => (st, record),
                _ => match fs::read_to_string(entry.path()) {
                    Ok(text) => (st, parse_member(&text)),
                    // Removed while it was listed: not counted.
                    Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                    // A read error, such as a sharing violation, may pass:
                    // no stamp, so the next read tries again.
                    Err(_) => (None, None),
                },
            };
            if record.is_none() {
                unreadable += 1;
            }
            seen.insert(key, (st, record));
        }
        self.members = seen;
        let mut keys: Vec<&String> = self.members.keys().collect();
        keys.sort();
        let mut by_name = BTreeMap::new();
        for key in keys {
            if let (_, Some(m)) = &self.members[key] {
                by_name.entry(m.name.clone()).or_insert_with(|| m.clone());
            }
        }
        Ok((by_name, unreadable))
    }

    /// The exit lines by name, newest first, at most `EXITS_KEPT` each.
    /// The log is read again only when its or `.old`'s size or
    /// modification time changes.
    fn read_exits(&mut self, root: &Root) -> &ExitsByName {
        let log = root.watch_exits();
        let stamps = [
            stamp(fs::metadata(exitlog::old_path(&log))),
            stamp(fs::metadata(&log)),
        ];
        if self.exits.as_ref().is_none_or(|(old, _)| *old != stamps) {
            let mut by_name = ExitsByName::new();
            // Oldest first, so newest first after the reverse.
            for line in exitlog::read_all(root).into_iter().rev() {
                let Some(name) = line.name.clone() else {
                    continue;
                };
                let kept = by_name.entry(name).or_default();
                if kept.len() < EXITS_KEPT {
                    kept.push(line);
                }
            }
            self.exits = Some((stamps, by_name));
        }
        &self.exits.as_ref().expect("set above").1
    }
}

/// A member record's text: a valid name on line 1, the folder on line 3,
/// the mode on line 4. `None` without a valid name.
fn parse_member(text: &str) -> Option<Member> {
    let mut lines = text.lines();
    let name = lines.next()?.trim();
    if !cq::names::is_valid_name(name) {
        return None;
    }
    let folder = lines.nth(1).map(str::trim).filter(|f| !f.is_empty());
    Some(Member {
        name: name.to_owned(),
        mode: Mode::parse(lines.next()),
        folder: folder.map(str::to_owned),
    })
}

/// An owned watcher: an entry of the accepted config, with its policy
/// state.
#[derive(Debug, Clone, Copy)]
pub struct Owned<'a> {
    pub name: &'a str,
    pub mode: config::Mode,
    pub state: policy::State,
}

/// One row of the list.
#[derive(Debug, Clone)]
pub struct Row {
    pub name: String,
    pub owner: Owner,
    pub kind: Kind,
    /// The member record's mode, or the config's for an owned row.
    pub mode: Mode,
    pub state: State,
    /// When this run saw the row go from running to stale, while it stays
    /// stale. Only such rows may toast (S12): a row already stale at the
    /// first scan, or that turned stale without running in this run, has
    /// `None`.
    pub went_stale: Option<Timestamp>,
    /// The `cq status` line, shown on hover. Empty for an owned name that
    /// the read did not cover.
    pub line: String,
    /// Seconds since the last heartbeat; 0 for one in the future.
    pub heartbeat_age: Option<i64>,
    pub pid: Option<u32>,
    pub version: Option<String>,
    pub outdated: bool,
    /// The session's working folder, from line 3 of the member record.
    pub folder: Option<String>,
    /// Newest first, at most `EXITS_KEPT`.
    pub exits: Vec<Line>,
}

impl Row {
    pub fn last_exit(&self) -> Option<&Line> {
        self.exits.first()
    }
}

/// The rows of one scan.
#[derive(Debug, Clone)]
pub struct Listing {
    /// Sorted by name.
    pub rows: Vec<Row>,
    /// Member records that could not be read.
    pub unreadable: usize,
    /// In the resume grace after a clock jump: nothing turns stale, and
    /// nothing may toast.
    pub resume_grace: bool,
    /// The queue's `PAUSE` file exists.
    pub paused: bool,
}

/// The model's settings.
#[derive(Debug, Clone, Copy)]
pub struct Options {
    /// How often the app scans: the expected gap between two updates.
    pub interval: Duration,
    /// A stopped watcher's heartbeat older than this is stale.
    pub stale_after: Duration,
}

/// Builds the rows, and keeps what it saw between scans.
#[derive(Debug)]
pub struct Model {
    options: Options,
    /// The time of the last update.
    last: Option<Timestamp>,
    /// The end of the resume grace, after a clock jump.
    grace_until: Option<Timestamp>,
    /// Status-only names seen running since they were last stale or
    /// asleep.
    ran: BTreeSet<String>,
    /// Status-only names that are stale, and when this run saw each go
    /// from running to stale.
    stale: BTreeMap<String, Option<Timestamp>>,
}

impl Model {
    pub fn new(options: Options) -> Model {
        Model {
            options,
            last: None,
            grace_until: None,
            ran: BTreeSet::new(),
            stale: BTreeMap::new(),
        }
    }

    /// Change `stale_after` (the Settings panel's stale seconds). The next
    /// update uses it; what the model saw is kept.
    pub fn set_stale_after(&mut self, stale_after: Duration) {
        self.options.stale_after = stale_after;
    }

    /// The rows for one read of the root, at the wall-clock time `now`.
    /// `owned` lists the accepted config's entries; each gives a row, read
    /// or not. A name in `facts` without a member record and not in
    /// `owned` gives no row.
    pub fn update(&mut self, facts: &Facts, owned: &[Owned], now: Timestamp) -> Listing {
        if let Some(last) = self.last {
            if now.duration_since(last) > signed(self.options.interval + CLOCK_JUMP) {
                self.grace_until = Some(now + signed(RESUME_GRACE));
            } else if now < last {
                // The clock was set back: a grace from before would
                // otherwise last for the size of the step too.
                self.grace_until = None;
            }
        }
        self.last = Some(now);
        let grace = self.grace_until.is_some_and(|until| now < until);

        let owned: BTreeMap<&str, &Owned> = owned.iter().map(|o| (o.name, o)).collect();
        let mut names: BTreeSet<&str> = owned.keys().copied().collect();
        names.extend(
            facts
                .names
                .iter()
                .filter(|(_, f)| f.member.is_some())
                .map(|(n, _)| n.as_str()),
        );

        let mut ran = BTreeSet::new();
        let mut stale = BTreeMap::new();
        let mut rows = Vec::with_capacity(names.len());
        for name in names {
            let f = facts.names.get(name);
            let member = f.and_then(|f| f.member.as_ref());
            let heartbeat_age = f
                .and_then(|f| f.beat)
                .map(|b| now.duration_since(b).as_secs().max(0));
            let (owner, mode, state, went_stale) = if let Some(o) = owned.get(name) {
                let mode = match o.mode {
                    config::Mode::Codex => Mode::Codex,
                    config::Mode::Agy => Mode::Agy,
                };
                (Owner::App, mode, State::Owned(o.state), None)
            } else {
                // Not owned, so it has facts with a member record.
                let (f, member) = (f.expect("listed from facts"), member.expect("has a record"));
                let owner = match member.mode {
                    Mode::Codex | Mode::Agy => Owner::Other,
                    Mode::Inbox | Mode::Monitor | Mode::AgySession => Owner::Session,
                };
                let was_stale = self.stale.get(name);
                let is_stale = f.status.state == status::State::Stopped
                    && heartbeat_age.is_some_and(|a| a > self.options.stale_after.as_secs() as i64);
                // In the grace, only a row already stale stays stale.
                let (state, went) = if is_stale && (was_stale.is_some() || !grace) {
                    let went = match was_stale {
                        Some(went) => *went,
                        None => self.ran.contains(name).then_some(now),
                    };
                    stale.insert(name.to_owned(), went);
                    // It still ran: if the stale time is raised, then
                    // lowered, it goes stale again, not "stale at first scan".
                    if self.ran.contains(name) {
                        ran.insert(name.to_owned());
                    }
                    (State::Stale, went)
                } else {
                    let running = f.status.state == status::State::Running;
                    let asleep = f.status.state == status::State::Asleep;
                    if running || (self.ran.contains(name) && !asleep) {
                        ran.insert(name.to_owned());
                    }
                    (State::Status(f.status.state), None)
                };
                (owner, member.mode, state, went)
            };
            rows.push(Row {
                name: name.to_owned(),
                owner,
                kind: Kind::of(mode),
                mode,
                state,
                went_stale,
                line: f.map(|f| f.status.line.clone()).unwrap_or_default(),
                heartbeat_age,
                pid: f.and_then(|f| f.pid),
                version: f.and_then(|f| f.version.clone()),
                outdated: f.is_some_and(|f| f.outdated),
                folder: member.and_then(|m| m.folder.clone()),
                exits: f.map(|f| f.exits.clone()).unwrap_or_default(),
            });
        }
        self.ran = ran;
        self.stale = stale;
        Listing {
            rows,
            unreadable: facts.unreadable,
            resume_grace: grace,
            paused: facts.paused,
        }
    }
}

/// Finds PC suspends for the restart policy: the same clock jump that
/// starts the resume grace, measured on both clocks. The app calls it each
/// time `logic` runs, at least every `REFRESH` (the pace thread).
#[derive(Debug)]
pub struct Suspends {
    /// The longest expected gap between two calls.
    interval: Duration,
    /// The monotonic and wall-clock times of the last call.
    last: Option<(Instant, Timestamp)>,
}

impl Suspends {
    pub fn new(interval: Duration) -> Suspends {
        Suspends {
            interval,
            last: None,
        }
    }

    /// The suspend that ended before the call at `mono` and `wall`, if
    /// the wall clock jumped more than `CLOCK_JUMP` past the expected
    /// time. The gap is the smaller of the two clocks' gaps, less the
    /// interval. Rust does not promise whether `Instant` counts while the
    /// PC is suspended, and the smaller gap is right either way: if it
    /// counts, a policy's times moved on by that much; if not, they did
    /// not move and the gap is near 0. A clock set forward moves only the
    /// wall clock, so it too gives a gap near 0. A gap under `CLOCK_JUMP`
    /// is no suspend: `None`.
    pub fn seen(&mut self, mono: Instant, wall: Timestamp) -> Option<Duration> {
        let last = self.last.replace((mono, wall));
        let (last_mono, last_wall) = last?;
        let jumped = wall.duration_since(last_wall) > signed(self.interval + CLOCK_JUMP);
        if !jumped {
            return None;
        }
        let wall_gap = Duration::try_from(wall.duration_since(last_wall)).unwrap_or_default();
        let mono_gap = mono.saturating_duration_since(last_mono);
        let gap = wall_gap.min(mono_gap).saturating_sub(self.interval);
        (gap >= CLOCK_JUMP).then_some(gap)
    }
}

fn signed(d: Duration) -> SignedDuration {
    SignedDuration::try_from(d).unwrap_or(SignedDuration::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;

    // --- Reading the root ---

    /// A temporary queue root. It never reads `CQ_ROOT`, so a test cannot
    /// reach the live root.
    fn temp_queue() -> (tempfile::TempDir, Root) {
        let dir = tempfile::tempdir().unwrap();
        let root = Root::at(dir.path().to_path_buf());
        root.init().unwrap();
        (dir, root)
    }

    /// A member record as `cq session-start` writes it: name, time, folder,
    /// mode.
    fn member(root: &Root, key: &str, name: &str, mode: &str) {
        fs::create_dir_all(root.members()).unwrap();
        fs::write(
            root.members().join(key),
            format!("{name}\n2026-12-14T10:00:00Z\nD:/x/{name}\n{mode}\n"),
        )
        .unwrap();
    }

    fn exit_line(at: &str, name: &str, code: i32) -> String {
        format!(
            "{at} name={name} pid=42 mode=codex version=1.18.4 exit={code} reason=\"r{code}\"\n"
        )
    }

    #[test]
    fn no_members_gives_no_names() {
        let (_dir, root) = temp_queue();
        assert!(Files::default().read(&root, &[]).unwrap().names.is_empty());
    }

    #[test]
    fn a_missing_members_folder_gives_no_names() {
        let (_dir, root) = temp_queue();
        fs::remove_dir(root.members()).unwrap();
        assert!(Files::default().read(&root, &[]).unwrap().names.is_empty());
    }

    #[test]
    fn a_members_listing_error_is_returned_not_shown_as_empty() {
        let (_dir, root) = temp_queue();
        // A file where the folder should be: listing it fails.
        fs::remove_dir(root.members()).unwrap();
        fs::write(root.members(), "not a folder").unwrap();
        assert!(Files::default().read(&root, &[]).is_err());
    }

    #[test]
    fn names_are_listed_once_with_their_record_and_status() {
        let (_dir, root) = temp_queue();
        member(&root, "k1", "web", "inbox");
        member(&root, "k2", "api", "codex");
        member(&root, "k3", "web", "monitor");
        cq::sleep::sleep(&root, "api", "api", Some("lunch")).unwrap();

        let facts = Files::default().read(&root, &["cfg".to_owned()]).unwrap();
        assert_eq!(facts.unreadable, 0);
        let names: Vec<&str> = facts.names.keys().map(String::as_str).collect();
        assert_eq!(names, ["api", "cfg", "web"]);
        let api = &facts.names["api"];
        assert_eq!(api.status.state, status::State::Asleep);
        assert!(
            api.status.line.starts_with("asleep name=api "),
            "{}",
            api.status.line
        );
        assert_eq!(
            api.member,
            Some(Member {
                name: "api".to_owned(),
                mode: Mode::Codex,
                folder: Some("D:/x/api".to_owned()),
            })
        );
        // The first key that names it.
        assert_eq!(
            facts.names["web"].member.as_ref().unwrap().mode,
            Mode::Inbox
        );
        // A config name with no record and no watcher.
        let cfg = &facts.names["cfg"];
        assert_eq!(cfg.member, None);
        assert_eq!(cfg.status.state, status::State::Stopped);
        assert_eq!((cfg.pid, cfg.beat, cfg.outdated), (None, None, false));
    }

    #[test]
    fn pause_is_read_and_passed_to_the_listing() {
        let (_dir, root) = temp_queue();
        let mut files = Files::default();
        let mut model = Model::new(Options {
            interval: Duration::from_secs(2),
            stale_after: STALE_AFTER,
        });
        let facts = files.read(&root, &[]).unwrap();
        assert!(!facts.paused);
        assert!(!model.update(&facts, &[], Timestamp::UNIX_EPOCH).paused);
        fs::write(root.pause(), "").unwrap();
        let facts = files.read(&root, &[]).unwrap();
        assert!(facts.paused);
        assert!(model.update(&facts, &[], Timestamp::UNIX_EPOCH).paused);
    }

    #[test]
    fn an_unreadable_record_is_counted_not_dropped() {
        let (_dir, root) = temp_queue();
        member(&root, "k1", "web", "inbox");
        // A folder with a record's name, and a record with no valid name.
        fs::create_dir(root.members().join("k2")).unwrap();
        fs::write(root.members().join("k3"), "not a name!\n").unwrap();

        let mut files = Files::default();
        let facts = files.read(&root, &[]).unwrap();
        assert_eq!(facts.names.len(), 1);
        assert_eq!(facts.unreadable, 2);
        // Still counted when the cache answers.
        assert_eq!(files.read(&root, &[]).unwrap().unreadable, 2);
    }

    #[test]
    fn the_heartbeat_pid_and_version_come_from_the_files() {
        let (_dir, root) = temp_queue();
        member(&root, "k1", "web", "inbox");
        fs::write(root.heartbeat("web"), "2026-12-16T10:00:00Z\n").unwrap();
        // This process: never a running watcher for a reader.
        fs::write(root.pid_file("web"), std::process::id().to_string()).unwrap();

        let facts = Files::default().read(&root, &[]).unwrap();
        let web = &facts.names["web"];
        assert_eq!(web.beat, Some("2026-12-16T10:00:00Z".parse().unwrap()));
        assert_eq!(web.pid, Some(std::process::id()));
        assert_eq!(web.status.state, status::State::Stopped);
        // A pid file with no watcher record: version unknown, so outdated.
        assert_eq!(web.version, None);
        assert!(web.outdated);
    }

    #[test]
    fn exits_are_the_names_own_newest_first_at_most_20() {
        let (_dir, root) = temp_queue();
        let log = root.watch_exits();
        let mut old = String::new();
        let mut new = String::new();
        for i in 0..15 {
            old.push_str(&exit_line(&format!("2026-12-15T10:00:{i:02}Z"), "web", i));
        }
        old.push_str(&exit_line("2026-12-15T11:00:00Z", "api", 99));
        for i in 15..25 {
            new.push_str(&exit_line(&format!("2026-12-16T10:00:{i:02}Z"), "web", i));
        }
        new.push_str("not a line\n");
        fs::write(exitlog::old_path(&log), old).unwrap();
        fs::write(&log, new).unwrap();

        let facts = Files::default()
            .read(&root, &["web".to_owned(), "api".to_owned()])
            .unwrap();
        let codes: Vec<i32> = facts.names["web"]
            .exits
            .iter()
            .map(|l| l.code.unwrap())
            .collect();
        assert_eq!(codes, (5..25).rev().collect::<Vec<_>>());
        let api: Vec<i32> = facts.names["api"]
            .exits
            .iter()
            .map(|l| l.code.unwrap())
            .collect();
        assert_eq!(api, [99]);
    }

    /// Write `text` to `path`, keeping its modification time: the cache
    /// cannot see the change when the size is the same too.
    fn rewrite_keeping_stamp(path: &std::path::Path, text: &str) {
        let modified = fs::metadata(path).unwrap().modified().unwrap();
        fs::write(path, text).unwrap();
        fs::File::options()
            .write(true)
            .open(path)
            .unwrap()
            .set_modified(modified)
            .unwrap();
    }

    #[test]
    fn the_exit_log_is_read_again_only_when_its_stamp_changes() {
        let (_dir, root) = temp_queue();
        let log = root.watch_exits();
        fs::write(&log, exit_line("2026-12-16T10:00:00Z", "web", 1)).unwrap();
        let names = ["web".to_owned()];
        let mut files = Files::default();
        let code = |files: &mut Files| {
            files.read(&root, &names).unwrap().names["web"].exits[0]
                .code
                .unwrap()
        };
        assert_eq!(code(&mut files), 1);

        // Same size and time: the cached lines.
        rewrite_keeping_stamp(&log, &exit_line("2026-12-16T10:00:00Z", "web", 2));
        assert_eq!(code(&mut files), 1);

        // A new line changes the size: read again.
        let mut text = exit_line("2026-12-16T10:00:00Z", "web", 2);
        text.push_str(&exit_line("2026-12-16T10:00:01Z", "web", 3));
        fs::write(&log, text).unwrap();
        assert_eq!(code(&mut files), 3);

        // A change to `.old` alone counts too.
        fs::write(
            exitlog::old_path(&log),
            exit_line("2026-12-16T10:00:09Z", "web", 4),
        )
        .unwrap();
        assert_eq!(code(&mut files), 4);
    }

    #[test]
    fn member_records_are_read_again_only_when_their_stamp_changes() {
        let (_dir, root) = temp_queue();
        member(&root, "k1", "web", "inbox");
        let path = root.members().join("k1");
        let mut files = Files::default();
        let mode = |files: &mut Files| {
            files.read(&root, &[]).unwrap().names["web"]
                .member
                .as_ref()
                .unwrap()
                .mode
        };
        assert_eq!(mode(&mut files), Mode::Inbox);

        // Same size and time: the cached record.
        rewrite_keeping_stamp(&path, "web\n2026-12-14T10:00:00Z\nD:/x/web\ncodex\n");
        assert_eq!(mode(&mut files), Mode::Inbox);

        // A new size: read again.
        fs::write(&path, "web\n2026-12-14T10:00:00Z\nD:/x/web\nagy-session\n").unwrap();
        assert_eq!(mode(&mut files), Mode::AgySession);

        // A removed record goes from the cache.
        fs::remove_file(&path).unwrap();
        assert!(files.read(&root, &[]).unwrap().names.is_empty());
        assert!(files.members.is_empty());
    }

    /// A record that another process holds open with no sharing cannot be
    /// read for that scan; the next scan reads it, with the same stamp.
    #[cfg(windows)]
    #[test]
    fn a_member_record_that_fails_to_read_is_read_again() {
        use std::os::windows::fs::OpenOptionsExt;
        let (_dir, root) = temp_queue();
        member(&root, "k1", "web", "inbox");
        let path = root.members().join("k1");
        let mut files = Files::default();
        let held = fs::File::options()
            .read(true)
            .share_mode(0)
            .open(&path)
            .unwrap();
        let facts = files.read(&root, &[]).unwrap();
        assert!(facts.names.is_empty());
        assert_eq!(facts.unreadable, 1);
        drop(held);
        let facts = files.read(&root, &[]).unwrap();
        assert_eq!(facts.unreadable, 0);
        assert!(facts.names.contains_key("web"));
    }

    // --- Building the rows, on a fake clock ---

    fn t(s: i64) -> Timestamp {
        Timestamp::from_second(1_800_000_000 + s).unwrap()
    }

    fn model() -> Model {
        Model::new(Options {
            interval: Duration::from_secs(2),
            stale_after: STALE_AFTER,
        })
    }

    /// Facts for one status-only name.
    fn facts_of(
        name: &str,
        mode: Mode,
        state: status::State,
        beat: Option<Timestamp>,
    ) -> NameFacts {
        NameFacts {
            member: Some(Member {
                name: name.to_owned(),
                mode,
                folder: Some(format!("D:/x/{name}")),
            }),
            status: Status {
                state,
                why: None,
                line: format!("{} name={name}", state.as_str()),
            },
            beat,
            pid: Some(7),
            version: Some("1.18.4".to_owned()),
            outdated: false,
            exits: Vec::new(),
        }
    }

    fn facts(list: Vec<(&str, NameFacts)>) -> Facts {
        Facts {
            names: list.into_iter().map(|(n, f)| (n.to_owned(), f)).collect(),
            unreadable: 0,
            paused: false,
        }
    }

    /// One inbox name `lead` in `state`, with a heartbeat at `beat`.
    fn lead(state: status::State, beat: i64) -> Facts {
        facts(vec![(
            "lead",
            facts_of("lead", Mode::Inbox, state, Some(t(beat))),
        )])
    }

    fn only(listing: &Listing) -> &Row {
        assert_eq!(listing.rows.len(), 1);
        &listing.rows[0]
    }

    use status::State::{Asleep, Running, Stopped};

    #[test]
    fn owners_and_kinds() {
        let f = facts(vec![
            ("a-inbox", facts_of("a-inbox", Mode::Inbox, Running, None)),
            ("b-mon", facts_of("b-mon", Mode::Monitor, Running, None)),
            (
                "c-agys",
                facts_of("c-agys", Mode::AgySession, Running, None),
            ),
            ("d-codex", facts_of("d-codex", Mode::Codex, Running, None)),
            ("e-agy", facts_of("e-agy", Mode::Agy, Running, None)),
            // In the config, and recorded by a session as inbox: the app
            // owns it, with the config's mode.
            ("f-owned", facts_of("f-owned", Mode::Inbox, Running, None)),
        ]);
        let owned = [
            Owned {
                name: "f-owned",
                mode: config::Mode::Agy,
                state: policy::State::Starting,
            },
            // In the config, not read and no record: still a row.
            Owned {
                name: "g-new",
                mode: config::Mode::Codex,
                state: policy::State::Stopped(policy::Reason::NotStarted),
            },
        ];
        let listing = model().update(&f, &owned, t(0));
        let got: Vec<(&str, Owner, Kind, &str)> = listing
            .rows
            .iter()
            .map(|r| (r.name.as_str(), r.owner, r.kind, r.state.as_str()))
            .collect();
        assert_eq!(
            got,
            [
                ("a-inbox", Owner::Session, Kind::ClaudeCode, "running"),
                ("b-mon", Owner::Session, Kind::ClaudeCode, "running"),
                (
                    "c-agys",
                    Owner::Session,
                    Kind::AntigravitySession,
                    "running"
                ),
                ("d-codex", Owner::Other, Kind::Codex, "running"),
                ("e-agy", Owner::Other, Kind::AntigravityCli, "running"),
                ("f-owned", Owner::App, Kind::AntigravityCli, "starting"),
                ("g-new", Owner::App, Kind::Codex, "stopped"),
            ]
        );
        let g = &listing.rows[6];
        assert_eq!(
            (g.line.as_str(), g.pid, g.folder.as_deref()),
            ("", None, None)
        );
    }

    #[test]
    fn owned_rows_show_the_policy_state_never_stale() {
        let at = Instant::now();
        let states = [
            (policy::State::Running { since: at }, "running"),
            (policy::State::Stopping { since: at }, "stopping"),
            (policy::State::Backoff { at }, "backoff"),
            (policy::State::Failing { at }, "failing"),
            (
                policy::State::Asleep {
                    resume_at: None,
                    since: at,
                    seen: false,
                },
                "asleep",
            ),
            (policy::State::HeldElsewhere, "held elsewhere"),
            (policy::State::Stopped(policy::Reason::Owner), "stopped"),
            (
                policy::State::Stopped(policy::Reason::NotStarted),
                "stopped",
            ),
            (
                policy::State::Stopped(policy::Reason::Error),
                "stopped (error)",
            ),
            (policy::State::Stopped(policy::Reason::GaveUp), "gave up"),
        ];
        for (state, word) in states {
            // Stopped on disk, heartbeat long gone: would be stale if not
            // owned.
            let f = facts(vec![("w", facts_of("w", Mode::Codex, Stopped, Some(t(0))))]);
            let owned = [Owned {
                name: "w",
                mode: config::Mode::Codex,
                state,
            }];
            let row = model().update(&f, &owned, t(1000)).rows.remove(0);
            assert_eq!(row.state, State::Owned(state));
            assert_eq!(row.state.as_str(), word);
            assert_eq!(row.went_stale, None);
        }
    }

    #[test]
    fn a_name_read_without_a_record_and_not_owned_has_no_row() {
        let mut f = lead(Running, 0);
        f.names.get_mut("lead").unwrap().member = None;
        assert!(model().update(&f, &[], t(0)).rows.is_empty());
    }

    #[test]
    fn status_rows_carry_the_facts() {
        let mut f = lead(Running, 0);
        let line = exitlog::parse_line("2026-12-16T10:00:00Z name=lead pid=3 exit=1 reason=\"x\"")
            .unwrap();
        f.names.get_mut("lead").unwrap().exits = vec![line.clone()];
        f.unreadable = 2;
        let listing = model().update(&f, &[], t(12));
        assert_eq!(listing.unreadable, 2);
        let row = only(&listing);
        assert_eq!(row.state, State::Status(Running));
        assert_eq!(row.mode, Mode::Inbox);
        assert_eq!(row.heartbeat_age, Some(12));
        assert_eq!(row.pid, Some(7));
        assert_eq!(row.version.as_deref(), Some("1.18.4"));
        assert_eq!(row.folder.as_deref(), Some("D:/x/lead"));
        assert_eq!(row.line, "running name=lead");
        assert_eq!(row.last_exit(), Some(&line));
    }

    #[test]
    fn a_heartbeat_in_the_future_is_age_0() {
        let row = model().update(&lead(Running, 50), &[], t(0)).rows.remove(0);
        assert_eq!(row.heartbeat_age, Some(0));
    }

    #[test]
    fn the_stale_rule() {
        let mut m = model();
        // Stopped, heartbeat exactly 90 s old: not over 90 s.
        assert_eq!(
            only(&m.update(&lead(Stopped, 0), &[], t(90))).state,
            State::Status(Stopped)
        );
        // 91 s: stale.
        assert_eq!(
            only(&m.update(&lead(Stopped, 0), &[], t(91))).state,
            State::Stale
        );

        // Running or asleep with an old heartbeat: not stale.
        for state in [Running, Asleep] {
            let row = model().update(&lead(state, 0), &[], t(500)).rows.remove(0);
            assert_eq!(row.state, State::Status(state));
        }
        // No heartbeat at all: never ran, not stale.
        let f = facts(vec![("lead", facts_of("lead", Mode::Inbox, Stopped, None))]);
        assert_eq!(
            only(&model().update(&f, &[], t(500))).state,
            State::Status(Stopped)
        );
        // An `other` row turns stale too.
        let f = facts(vec![("w", facts_of("w", Mode::Codex, Stopped, Some(t(0))))]);
        assert_eq!(only(&model().update(&f, &[], t(500))).state, State::Stale);
    }

    #[test]
    fn the_stale_time_is_a_setting() {
        let mut m = Model::new(Options {
            interval: Duration::from_secs(2),
            stale_after: Duration::from_secs(180),
        });
        assert_eq!(
            only(&m.update(&lead(Stopped, 0), &[], t(100))).state,
            State::Status(Stopped)
        );
        // Scans within the expected time, so no resume grace.
        m.update(&lead(Stopped, 0), &[], t(130));
        m.update(&lead(Stopped, 0), &[], t(160));
        assert_eq!(
            only(&m.update(&lead(Stopped, 0), &[], t(181))).state,
            State::Stale
        );
        // Changed while the app runs: the next scan uses it.
        m.set_stale_after(Duration::from_secs(300));
        assert_eq!(
            only(&m.update(&lead(Stopped, 0), &[], t(183))).state,
            State::Status(Stopped)
        );
    }

    #[test]
    fn raising_then_lowering_the_stale_time_keeps_that_it_ran() {
        let mut m = model();
        m.update(&lead(Running, 0), &[], t(0));
        let mut now = 0;
        let mut went = None;
        while went.is_none() && now < 1000 {
            now += 2;
            went = m.update(&lead(Stopped, 0), &[], t(now)).rows[0].went_stale;
        }
        assert!(went.is_some());
        // Raised: no longer stale.
        m.set_stale_after(Duration::from_secs(3600));
        now += 2;
        assert_eq!(
            only(&m.update(&lead(Stopped, 0), &[], t(now))).state,
            State::Status(Stopped)
        );
        // Lowered again: stale, and it went stale now, as a row that ran.
        m.set_stale_after(Duration::from_secs(90));
        now += 2;
        let row = m.update(&lead(Stopped, 0), &[], t(now)).rows.remove(0);
        assert_eq!(row.state, State::Stale);
        assert_eq!(row.went_stale, Some(t(now)));
    }

    #[test]
    fn stale_at_the_first_scan_never_toasts() {
        let mut m = model();
        let row = m.update(&lead(Stopped, 0), &[], t(1000)).rows.remove(0);
        assert_eq!(row.state, State::Stale);
        assert_eq!(row.went_stale, None);
        // Nor later, while it stays stale.
        let row = m.update(&lead(Stopped, 0), &[], t(1002)).rows.remove(0);
        assert_eq!(row.went_stale, None);
    }

    #[test]
    fn running_then_stale_is_recorded_once_with_its_time() {
        let mut m = model();
        assert_eq!(
            m.update(&lead(Running, 0), &[], t(0)).rows[0].went_stale,
            None
        );
        // The process dies: stopped, with a fresh heartbeat.
        assert_eq!(
            m.update(&lead(Stopped, 0), &[], t(2)).rows[0].state,
            State::Status(Stopped)
        );
        let mut now = 2;
        while now < 90 {
            now += 2;
            assert_eq!(
                m.update(&lead(Stopped, 0), &[], t(now)).rows[0].went_stale,
                None
            );
        }
        let row = m.update(&lead(Stopped, 0), &[], t(92)).rows.remove(0);
        assert_eq!(row.state, State::Stale);
        assert_eq!(row.went_stale, Some(t(92)));
        // The same change, not a new one.
        let row = m.update(&lead(Stopped, 0), &[], t(94)).rows.remove(0);
        assert_eq!(row.went_stale, Some(t(92)));

        // It runs again, then goes stale again: a new change.
        assert_eq!(
            m.update(&lead(Running, 95), &[], t(96)).rows[0].went_stale,
            None
        );
        let mut now = 96;
        while now < 184 {
            now += 2;
            assert_eq!(
                m.update(&lead(Stopped, 95), &[], t(now)).rows[0].went_stale,
                None
            );
        }
        let row = m.update(&lead(Stopped, 95), &[], t(186)).rows.remove(0);
        assert_eq!(row.went_stale, Some(t(186)));
    }

    #[test]
    fn asleep_between_running_and_stale_is_not_a_change() {
        let mut m = model();
        m.update(&lead(Running, 0), &[], t(0));
        // The session put it to sleep; then woke it without a watcher.
        m.update(&lead(Asleep, 0), &[], t(2));
        let mut now = 2;
        while now < 100 {
            now += 2;
            m.update(&lead(Stopped, 0), &[], t(now));
        }
        let row = m.update(&lead(Stopped, 0), &[], t(102)).rows.remove(0);
        assert_eq!(row.state, State::Stale);
        assert_eq!(row.went_stale, None);
    }

    #[test]
    fn after_a_clock_jump_nothing_turns_stale_for_90_s() {
        let mut m = model();
        let f = facts(vec![
            ("lead", facts_of("lead", Mode::Inbox, Running, Some(t(0)))),
            // Stale before the PC slept.
            ("old", facts_of("old", Mode::Inbox, Stopped, Some(t(-500)))),
        ]);
        let listing = m.update(&f, &[], t(0));
        assert!(!listing.resume_grace);
        assert_eq!(listing.rows[1].state, State::Stale);

        // A jump of 2 s + 31 s past the last scan; `lead`'s heartbeat is
        // now old and its process gone.
        let f = || {
            facts(vec![
                ("lead", facts_of("lead", Mode::Inbox, Stopped, Some(t(0)))),
                ("old", facts_of("old", Mode::Inbox, Stopped, Some(t(-500)))),
            ])
        };
        let listing = m.update(&f(), &[], t(1000));
        assert!(listing.resume_grace);
        assert_eq!(listing.rows[0].state, State::Status(Stopped));
        // Already stale: stays stale.
        assert_eq!(listing.rows[1].state, State::Stale);

        // Scans within the expected time do not start a new grace.
        m.update(&f(), &[], t(1030));
        m.update(&f(), &[], t(1060));
        let listing = m.update(&f(), &[], t(1089));
        assert!(listing.resume_grace);
        assert_eq!(listing.rows[0].state, State::Status(Stopped));

        // The grace is over: still stale, and it ran in this run.
        let listing = m.update(&f(), &[], t(1090));
        assert!(!listing.resume_grace);
        assert_eq!(listing.rows[0].state, State::Stale);
        assert_eq!(listing.rows[0].went_stale, Some(t(1090)));
    }

    #[test]
    fn a_clock_set_back_in_the_grace_ends_it() {
        let mut m = model();
        m.update(&lead(Running, 0), &[], t(0));
        assert!(m.update(&lead(Running, 0), &[], t(1000)).resume_grace);
        // Set back by an hour: no grace for an hour and a half.
        assert!(
            !m.update(&lead(Running, 0), &[], t(1000 - 3600))
                .resume_grace
        );
        assert!(
            !m.update(&lead(Running, 0), &[], t(1002 - 3600))
                .resume_grace
        );
    }

    #[test]
    fn a_late_scan_under_the_jump_gives_no_grace() {
        let mut m = model();
        m.update(&lead(Running, 0), &[], t(0));
        // 2 s + 30 s: not more than 30 s past the expected time.
        assert!(!m.update(&lead(Running, 0), &[], t(32)).resume_grace);
        assert!(m.update(&lead(Running, 0), &[], t(65)).resume_grace);
    }

    // --- Suspends ---

    #[test]
    fn a_suspend_gives_its_gap() {
        let mut s = Suspends::new(Duration::from_secs(2));
        let mono = Instant::now();
        let at = |n: u64| mono + Duration::from_secs(n);
        assert_eq!(s.seen(at(0), t(0)), None, "the first call has no last");
        assert_eq!(s.seen(at(2), t(2)), None);
        // 29 s late is under the jump.
        assert_eq!(s.seen(at(33), t(33)), None);
        // 5 hours suspended: both clocks moved on.
        let gap = s.seen(at(33 + 18_000), t(33 + 18_000));
        assert_eq!(gap, Some(Duration::from_secs(18_000 - 2)));
        assert_eq!(s.seen(at(33 + 18_002), t(33 + 18_002)), None);
    }

    #[test]
    fn a_short_gap_on_one_clock_is_no_suspend() {
        let mut s = Suspends::new(Duration::from_secs(2));
        let mono = Instant::now();
        s.seen(mono, t(0));
        // The wall clock jumped an hour, but `Instant` moved only 31 s:
        // under `CLOCK_JUMP` past the interval.
        assert_eq!(s.seen(mono + Duration::from_secs(31), t(3_631)), None);
        // At `CLOCK_JUMP` past the interval it is a suspend.
        let gap = s.seen(mono + Duration::from_secs(31 + 32), t(7_200));
        assert_eq!(gap, Some(CLOCK_JUMP));
    }

    #[test]
    fn a_clock_set_forward_gives_no_gap() {
        let mut s = Suspends::new(Duration::from_secs(2));
        let mono = Instant::now();
        s.seen(mono, t(0));
        // Only the wall clock moved: the jump is no time paused.
        assert_eq!(s.seen(mono + Duration::from_secs(2), t(3_600)), None);
        // Set back: no jump.
        assert_eq!(s.seen(mono + Duration::from_secs(4), t(0)), None);
    }
}
