//! `cq doctor`: check an install and its queue, and say how to fix what is
//! wrong.
//!
//! It only reads. It creates no file in the queue root, not even to test
//! that the root can be written, and it takes no lock: not a name's claim
//! lock, which `cq list` takes, so it cannot delay a claim or a watcher. It
//! must give an answer when the root is missing or broken, so no check
//! returns an error; a check that cannot run is left out or says so.
//!
//! No result holds a message's subject or body, a session key, a lock's
//! purpose or a value from a settings file.

use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::ffi::{OsStr, OsString};
use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, SystemTime};

use jiff::tz::TimeZone;
use serde_json::Value;

use crate::check::Report;
use crate::config::{self, Config, Problem};
use crate::fsutil;
use crate::job;
use crate::lock::{self, Health};
use crate::members::{self, Mode};
use crate::message::{
    MAX_BODY_BYTES, MAX_HOPS, RATE_LIMIT, RATE_WINDOW, RECIPIENT_LIMIT, SENDER_LIMIT, breaks_line,
    header,
};
use crate::names::{is_valid_id, is_valid_name};
use crate::overdue::{self, Limits, State};
use crate::pause::{self, PausedBy};
use crate::platform;
use crate::record::VERSION;
use crate::root::{self, Root, Source, message_file};
use crate::sleep;
use crate::timefmt;
use crate::watch::{ALIVE_SECS, Liveness};

/// A temporary file older than this was left by a command that was killed:
/// `cq` renames each one at once.
const TMP_LEFT_AFTER: Duration = Duration::from_secs(60 * 60);
/// `cq claim` moves a message and then sets its time. A claimed task that
/// looks overdue is read again after this wait, so a claim in progress is
/// not reported.
const CLAIM_SETTLE: Duration = Duration::from_millis(300);

/// An unclaimed info or result message older than this is reported. The
/// overdue limits are for tasks only.
const UNREAD_AFTER: Duration = Duration::from_secs(24 * 60 * 60);

/// The environment variables that the checks read.
const VARS: [&str; 11] = [
    config::ENV_RULES,
    timefmt::ENV_TZ,
    timefmt::ENV_TZ_LABEL,
    overdue::ENV_UNCLAIMED,
    overdue::ENV_CLAIMED,
    lock::ENV_STALE,
    "PATH",
    "LOCALAPPDATA",
    "APPDATA",
    HOME,
    CLAUDE_CONFIG_DIR,
];
#[cfg(windows)]
const HOME: &str = "USERPROFILE";
#[cfg(not(windows))]
const HOME: &str = "HOME";
const CLAUDE_CONFIG_DIR: &str = "CLAUDE_CONFIG_DIR";

/// The skills as this `cq` was built with them.
const SKILLS: [(&str, &str); 2] = [
    ("cq-start", include_str!("../skills/cq-start/SKILL.md")),
    ("cq-stop", include_str!("../skills/cq-stop/SKILL.md")),
];

const WATCHER_HELP: &str =
    "see \"A watcher has stopped\" in docs/TROUBLESHOOTING.md for how each agent starts it";
const MARKER_HELP: &str = "do the marker test from each agent's shell (\"Check that agents write the root for real\" in docs/SETUP.md); if it fails, set CQ_ROOT to a folder outside AppData for every program";

/// What the checks know about this process, so that tests can give their
/// own.
#[derive(Debug, Clone)]
pub struct Facts {
    root: Option<PathBuf>,
    source: Source,
    vars: HashMap<&'static str, OsString>,
    exe: Option<PathBuf>,
}

impl Facts {
    pub fn from_env() -> Self {
        let (root, source) = root::locate();
        Self {
            root,
            source,
            vars: VARS
                .into_iter()
                .filter_map(|k| Some((k, std::env::var_os(k)?)))
                .collect(),
            exe: std::env::current_exe().ok(),
        }
    }

    fn text(&self, var: &str) -> Option<String> {
        self.vars
            .get(var)
            .and_then(|v| v.clone().into_string().ok())
    }

    /// An absolute path from the variable `var`, or `None`.
    fn dir(&self, var: &str) -> Option<PathBuf> {
        self.vars
            .get(var)
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
    }
}

/// Run every check. `only` limits the checks of watchers, messages and
/// locks to one name.
pub fn run(facts: &Facts, only: Option<&str>) -> Report {
    let mut r = Report::new("cq doctor", VERSION);
    r.group("cq");
    program(&mut r, facts);
    r.group("Queue root");
    let root = queue_root(&mut r, facts);
    if let Some(root) = &root {
        r.group("Settings");
        let stale_after = settings(&mut r, facts, root);
        r.group("Watchers");
        watchers(&mut r, root, only);
        r.group("Messages");
        messages(&mut r, facts, root, only);
        r.group("Pause and locks");
        pause(&mut r, "queue.pause", root);
        locks(&mut r, root, stale_after, only);
    }
    r.group("Agent setup");
    agents(&mut r, facts, root.as_ref());
    r
}

// --- cq itself ---

fn program(r: &mut Report, facts: &Facts) {
    let Some(exe) = &facts.exe else {
        r.ok("cq.version", None, format!("cq {VERSION}, path unknown"));
        return;
    };
    r.ok(
        "cq.version",
        None,
        format!("cq {VERSION} at {}", exe.display()),
    );
    match facts.vars.get("PATH").and_then(|path| first_on_path(path)) {
        None => r.warn(
            "cq.path",
            None,
            "no cq on PATH, so a session that runs plain `cq` does not find it",
            "add the folder of this cq to PATH, or use its full path in rules and hooks",
        ),
        Some(first) if same_file(&first, exe) => {
            r.ok("cq.path", None, "`cq` on PATH is this program");
        }
        // Sessions may run the other copy, so no fix says to remove one.
        Some(first) => r.warn(
            "cq.path",
            None,
            format!(
                "`cq` on PATH is another file, which sessions use: {}",
                first.display()
            ),
            "nothing to do if you ran this copy on purpose, such as a new build; else run `cq doctor` with the one on PATH, or put the folder of this one first on PATH. Do not delete the one on PATH: watchers and sessions may use it",
        ),
    }
}

/// The program that `cq` runs with this `PATH`. `cq-bridge doctor` asks too.
pub fn first_on_path(path: &OsStr) -> Option<PathBuf> {
    #[cfg(windows)]
    const NAMES: &[&str] = &["cq.com", "cq.exe", "cq.bat", "cq.cmd"];
    #[cfg(not(windows))]
    const NAMES: &[&str] = &["cq"];
    std::env::split_paths(path)
        .filter(|dir| dir.is_absolute())
        .flat_map(|dir| NAMES.iter().map(move |n| dir.join(n)))
        .find(|p| is_program(p))
}

#[cfg(windows)]
fn is_program(p: &Path) -> bool {
    p.is_file()
}

#[cfg(not(windows))]
fn is_program(p: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    fs::metadata(p).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

/// The same file, also through a link.
fn same_file(a: &Path, b: &Path) -> bool {
    let id = |p: &Path| File::open(p).ok().and_then(|f| platform::file_id(&f));
    a == b || matches!((id(a), id(b)), (Some(x), Some(y)) if x == y)
}

// --- the queue root ---

/// The root, when it is a folder that the other checks can read.
fn queue_root(r: &mut Report, facts: &Facts) -> Option<Root> {
    let why = match facts.source {
        Source::Env => "from CQ_ROOT",
        Source::Build => "the build's default, CQ_ROOT is not set",
        Source::User => "the per-user default, CQ_ROOT is not set",
    };
    // For a problem with the path itself.
    let set = match facts.source {
        Source::Env => "correct CQ_ROOT",
        _ => "set CQ_ROOT to an absolute path",
    };
    let Some(path) = &facts.root else {
        r.fail(
            "root.path",
            None,
            "CQ_ROOT is not set and the per-user data folder is unknown",
            set,
        );
        return None;
    };
    let shown = path.display();
    if !path.is_absolute() {
        r.fail(
            "root.path",
            None,
            format!("{shown} ({why}) is not an absolute path; every other command refuses it"),
            set,
        );
        return None;
    }
    r.ok("root.path", None, format!("{shown} ({why})"));
    private_copy(r, facts, path);
    match fs::metadata(path) {
        Ok(m) if m.is_dir() => {}
        Ok(_) => {
            r.fail("root.exists", None, "the root is a file, not a folder", set);
            return None;
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            r.fail(
                "root.exists",
                None,
                "the root does not exist, so its queue was not checked",
                "correct CQ_ROOT if the queue is somewhere else, else run `cq init` to create it",
            );
            return None;
        }
        Err(e) => {
            r.fail(
                "root.exists",
                None,
                format!("the root cannot be read ({e}), so its queue was not checked"),
                "give your user access to the folder",
            );
            return None;
        }
    }
    r.ok("root.exists", None, "the root is a folder");

    let root = Root::at(path.clone());
    let missing = root.missing_dirs();
    if missing.is_empty() {
        r.ok("root.layout", None, "the layout is complete");
    } else {
        r.fail(
            "root.layout",
            None,
            format!(
                "missing folders: {}; other commands exit 70, and the checks of these folders are left out",
                missing.join(", ")
            ),
            "run `cq init` if this is the right root; it adds what is missing and keeps the rest",
        );
    }
    access(r, &root, "root.readable", "read", |d| {
        fs::read_dir(d)?.try_for_each(|e| e.map(drop))
    });
    access(r, &root, "root.writable", "add files to", |d| {
        platform::can_add_files(d)
    });
    Some(root)
}

/// Try `test` on each folder of the layout.
fn access(
    r: &mut Report,
    root: &Root,
    id: &'static str,
    verb: &str,
    test: impl Fn(&Path) -> io::Result<()>,
) {
    let mut failed = Vec::new();
    let mut why = None;
    for dir in root.dirs() {
        if let Err(e) = test(&dir) {
            failed.push(match dir.file_name() {
                Some(name) if dir != root.path() => name.to_string_lossy().into_owned(),
                _ => "the root itself".to_owned(),
            });
            why.get_or_insert(e);
        }
    }
    match why {
        None => r.ok(
            id,
            None,
            format!("the access rights let this user {verb} its folders"),
        ),
        Some(e) => r.fail(
            id,
            None,
            format!("cannot {verb}: {} ({e})", failed.join(", ")),
            "give your user access to these folders, or let the agent's sandbox use the root",
        ),
    }
}

/// Warn about a root under `AppData`, where Windows gives some apps a
/// private copy of what they write.
fn private_copy(r: &mut Report, facts: &Facts, root: &Path) {
    if !cfg!(windows) {
        return;
    }
    const ID: &str = "root.private_copy";
    let Some((packages, kind, rest)) = in_app_data(facts, root) else {
        let unknown: Vec<&str> = ["LOCALAPPDATA", "APPDATA"]
            .into_iter()
            .filter(|var| facts.dir(var).is_none())
            .collect();
        if !unknown.is_empty() {
            r.warn(
                ID,
                None,
                format!(
                    "cannot tell whether the root is under AppData: not set to an absolute path: {}",
                    unknown.join(", ")
                ),
                "run `cq doctor` in a normal terminal, where Windows sets both; if the root is under AppData, do the marker test (\"Check that agents write the root for real\" in docs/SETUP.md)",
            );
            return;
        }
        r.ok(
            ID,
            None,
            "the root is not under AppData, where Windows can redirect an app's writes",
        );
        return;
    };
    let copy_of = |pkg: &Path| pkg.join("LocalCache").join(kind).join(&rest);
    let mut copies: Vec<PathBuf> = fs::read_dir(&packages)
        .map(|rd| rd.filter_map(|e| Some(e.ok()?.path())).collect())
        .unwrap_or_default();
    copies.retain(|pkg| copy_of(pkg).is_dir());
    copies.sort();
    let name = |p: &PathBuf| Some(p.file_name()?.to_string_lossy().into_owned());
    let names: Vec<String> = copies.iter().filter_map(name).collect();
    // The real path of the root, as this process sees it.
    let real = fs::canonicalize(root).ok();
    let mine = copies
        .iter()
        .find(|p| real.is_some() && fs::canonicalize(copy_of(p)).ok() == real)
        .and_then(name);
    let detail = if let Some(mine) = mine {
        format!("this process sees a private copy of the root, kept by the app package {mine}")
    } else if names.is_empty() {
        "the root is under AppData, where Windows can redirect an app's writes into a private copy; no copy was found, which does not prove that there is none".to_owned()
    } else {
        format!(
            "the root is under AppData, and a private copy of it exists for the app package {}: a session in that app can see another queue",
            names.join(", ")
        )
    };
    r.warn(ID, None, detail, MARKER_HELP);
}

/// For a `path` under the user's `AppData`: the `Packages` folder, the name
/// that a package's `LocalCache` gives this part of `AppData`, and the rest
/// of the path.
fn in_app_data(facts: &Facts, path: &Path) -> Option<(PathBuf, &'static str, PathBuf)> {
    let local = facts.dir("LOCALAPPDATA")?;
    let packages = local.join("Packages");
    [(Some(local), "Local"), (facts.dir("APPDATA"), "Roaming")]
        .into_iter()
        .find_map(|(base, kind)| Some((packages.clone(), kind, below(path, &base?)?)))
}

/// `path` below `base`, compared without regard to ASCII case, as Windows
/// does.
fn below(path: &Path, base: &Path) -> Option<PathBuf> {
    let mut rest = path.components();
    for b in base.components() {
        if !rest.next()?.as_os_str().eq_ignore_ascii_case(b.as_os_str()) {
            return None;
        }
    }
    Some(rest.as_path().to_owned())
}

// --- settings ---

/// Check `config.toml` and where each setting comes from. Returns the age
/// at which a lock is stale.
fn settings(r: &mut Report, facts: &Facts, root: &Root) -> Duration {
    let (file, problems) = Config::load_problems(root);
    let there = root.path().join(config::FILE).exists();
    if problems.is_empty() {
        r.ok(
            "config.file",
            None,
            if there {
                "config.toml is valid"
            } else {
                "there is no config.toml; it is optional"
            },
        );
    }
    for p in &problems {
        let why = format!("config.toml: {}", p.brief());
        match p {
            Problem::File(_) => r.fail(
                "config.file",
                None,
                why,
                "correct the file; examples/config.example.toml shows the format",
            ),
            _ => r.warn("config.file", None, why, "correct or remove the key"),
        }
    }

    let rules = config::sourced(
        facts.text(config::ENV_RULES),
        file.rules.as_deref(),
        config::BUILD_RULES_PATH,
    );
    match rules.first() {
        // As in `cq session-start`, which prints the path to each session.
        Some((from, path)) if path.chars().any(breaks_line) => r.warn(
            "config.setting",
            Some("rules"),
            format!(
                "{}, but it holds a control character and is ignored",
                source(*from)
            ),
            "correct the path",
        ),
        // `cq` joins a path in config.toml to the root, but prints the
        // other two as they are.
        Some((from, path)) if !Path::new(path).is_absolute() => r.warn(
            "config.setting",
            Some("rules"),
            format!(
                "{}, but it is not an absolute path, so each session looks for it in its own folder",
                source(*from)
            ),
            "use an absolute path",
        ),
        Some((from, path)) if !Path::new(path).is_file() => r.warn(
            "config.setting",
            Some("rules"),
            format!("{}, but it names a file that does not exist", source(*from)),
            "correct the path, or create the rules file from docs/SESSION-RULES.example.md",
        ),
        rules => setting(r, "rules", rules.map(|(from, _)| *from)),
    }

    let mut zones = config::sourced(
        facts.text(timefmt::ENV_TZ),
        file.tz.as_deref(),
        timefmt::BUILD_TZ,
    );
    // `parse` reports a wrong zone in the file.
    if let Some((from @ (config::Source::Env | config::Source::Build), name)) = zones.first()
        && TimeZone::get(name).is_err()
    {
        r.warn(
            "config.setting",
            Some("tz"),
            format!(
                "{}, but it is not a known time zone and is ignored",
                source(*from)
            ),
            "use an IANA name such as Europe/London",
        );
    } else {
        zones.retain(|(_, name)| TimeZone::get(name).is_ok());
        setting(r, "tz", zones.first().map(|(from, _)| *from));
    }

    let labels = config::sourced(
        facts.text(timefmt::ENV_TZ_LABEL),
        file.tz_label.as_deref(),
        timefmt::BUILD_TZ_LABEL,
    );
    setting(r, "tz_label", labels.first().map(|(from, _)| *from));

    minutes(
        r,
        facts,
        overdue::ENV_UNCLAIMED,
        overdue::DEFAULT_UNCLAIMED_MINUTES,
    );
    minutes(
        r,
        facts,
        overdue::ENV_CLAIMED,
        overdue::DEFAULT_CLAIMED_MINUTES,
    );
    minutes(r, facts, lock::ENV_STALE, lock::DEFAULT_STALE_MINUTES);
    r.ok(
        "config.send_limits",
        None,
        format!(
            "send limits, which are fixed: in {} minutes {RATE_LIMIT} messages from one sender to one recipient, {RECIPIENT_LIMIT} to one recipient and {SENDER_LIMIT} from one sender; {MAX_BODY_BYTES} bytes for a body; refused at {MAX_HOPS} hops",
            RATE_WINDOW.as_secs() / 60
        ),
    );
    let stale = minutes_or_default(facts, lock::ENV_STALE, lock::DEFAULT_STALE_MINUTES);
    Duration::from_secs(stale.saturating_mul(60))
}

fn setting(r: &mut Report, name: &str, from: Option<config::Source>) {
    r.ok(
        "config.setting",
        Some(name),
        from.map_or("not set, the built-in default applies", source),
    );
}

fn source(from: config::Source) -> &'static str {
    match from {
        config::Source::Env => "from the environment",
        config::Source::File => "from config.toml",
        config::Source::Build => "from the build",
    }
}

fn minutes(r: &mut Report, facts: &Facts, var: &str, default: u64) {
    if overdue::minutes_var(|k| facts.text(k), var, default).is_err() {
        r.fail(
            "config.setting",
            Some(var),
            "not a whole number of minutes of at least 1; commands that use it exit 64",
            format!("correct it, or unset it for the default of {default}"),
        );
    } else {
        let set = facts.text(var).is_some_and(|v| !v.trim().is_empty());
        setting(r, var, set.then_some(config::Source::Env));
    }
}

fn minutes_or_default(facts: &Facts, var: &str, default: u64) -> u64 {
    overdue::minutes_var(|k| facts.text(k), var, default).unwrap_or(default)
}

// --- watchers ---

/// The names with a watcher's file, a member record or a sleep flag.
pub fn known_names(root: &Root) -> BTreeSet<String> {
    let mut names: BTreeSet<String> = fs::read_dir(root.path().join("heartbeat"))
        .map(|rd| {
            rd.filter_map(|e| e.ok()?.file_name().into_string().ok())
                .filter_map(|f| {
                    let name = f
                        .strip_suffix(".pid")
                        .or_else(|| f.strip_suffix(".watcher"))
                        .unwrap_or(&f);
                    is_valid_name(name).then(|| name.to_owned())
                })
                .collect()
        })
        .unwrap_or_default();
    names.extend(members::members(root).into_iter().map(|(_, name)| name));
    names.extend(sleep::asleep(root));
    names
}

fn watchers(r: &mut Report, root: &Root, only: Option<&str>) {
    let mut names = known_names(root);
    // A folder that cannot be listed is reported with the root.
    let listed = fs::read_dir(root.path().join("heartbeat")).is_ok();
    if let Some(only) = only {
        if listed && !names.contains(only) {
            r.warn(
                "watcher.state",
                Some(only),
                "no watcher has run for this name in this root",
                "check the spelling and the root, then start the watcher",
            );
        }
        names.retain(|n| n == only);
    } else if listed && names.is_empty() {
        r.ok("watcher.state", None, "no watcher has run in this root");
    }
    let mut current = 0;
    let mut others = Vec::new();
    for name in &names {
        let live = Liveness::read(root, name);
        if !watcher(r, root, name, &live) {
            continue;
        }
        let restart = restart(root, name);
        let (detail, fix) = match live.version() {
            Some(VERSION) => {
                current += 1;
                continue;
            }
            Some(v) => match compare(v) {
                Some(Ordering::Less) => (
                    format!("running on cq {v}, which is older than this cq {VERSION}"),
                    format!("after cq is upgraded, {restart}"),
                ),
                Some(Ordering::Greater) => (
                    format!("running on cq {v}; this cq {VERSION} is the older one"),
                    "upgrade this cq, or run `cq doctor` with the newer one; do not start the watcher again with this one".to_owned(),
                ),
                _ => (
                    format!(
                        "running on cq {v}, not {VERSION}; cannot tell which of them is newer"
                    ),
                    format!("if this cq is the newer one, {restart}"),
                ),
            },
            None => (
                "running, but it recorded no version, so it is probably older than cq 1.11.0"
                    .to_owned(),
                format!("after cq is upgraded, {restart}"),
            ),
        };
        others.push((name, detail, fix));
    }
    for (name, detail, fix) in others {
        r.warn("watcher.version", Some(name), detail, fix);
    }
    if current > 0 {
        r.ok(
            "watcher.version",
            None,
            format!("{current} running on cq {VERSION}, as this cq"),
        );
    }
}

/// How to start `name`'s watcher or dispatcher again while it runs. A
/// session that does this for another name takes that name over.
pub fn restart(root: &Root, name: &str) -> String {
    let mode = members::mode_of_name(root, name);
    // A dispatcher has no member record, but neither has a watcher that was
    // started without a session key, and a record can be from an earlier
    // watcher.
    let how = match mode {
        Some(Mode::AgySession) => {
            "in the Antigravity conversation that started it, run /cq-stop and then /cq-start, without --takeover"
        }
        Some(Mode::Agy) => {
            "in the terminal that started it, start the watcher again with --takeover"
        }
        Some(_) if !job::records(root, name).is_dir() => {
            "in the session or terminal that started it, start the watcher again with --takeover"
        }
        _ => {
            "in the terminal that started it: for `cq dispatch`, stop it and start it again, as it has no --takeover; for `cq watch`, start it again with --takeover"
        }
    };
    format!(
        "{how}; not from another session, which would take over the name (\"Upgrading while watchers run\" in docs/SETUP.md)"
    )
}

/// How the version `v` compares with this `cq`. `None` when one of them is
/// not three numbers, or when they are the same numbers.
fn compare(v: &str) -> Option<Ordering> {
    let parts = |v: &str| -> Option<[u64; 3]> {
        let parts: Option<Vec<u64>> = v.split('.').map(|p| p.parse().ok()).collect();
        parts?.try_into().ok()
    };
    Some(parts(v)?.cmp(&parts(VERSION)?)).filter(|o| o.is_ne())
}

/// Report the state of `name`'s watcher. True when its process runs.
fn watcher(r: &mut Report, root: &Root, name: &str, live: &Liveness) -> bool {
    const ID: &str = "watcher.state";
    let asleep = sleep::is_asleep(root, name);
    let beat = live.beat_age();
    // The process ID now belongs to another program.
    let reused = live.pid.is_some_and(|pid| {
        let then = live.record.as_ref().and_then(|rec| rec.started);
        matches!((then, platform::start_token(pid)), (Some(a), Some(b)) if a != b)
    });
    if live.running() && !reused {
        r.ok(
            ID,
            Some(name),
            format!(
                "running, last heartbeat {}s ago{}",
                beat.unwrap_or(0),
                if asleep { ", marked asleep" } else { "" }
            ),
        );
        return true;
    }
    if live.alive == Some(true) && !reused {
        r.warn(
            ID,
            Some(name),
            beat.map_or_else(
                || "its process runs but has written no heartbeat".to_owned(),
                |s| {
                    format!(
                        "stale heartbeat: its process runs but last wrote one {} ago",
                        ago(s)
                    )
                },
            ),
            format!(
                "run `cq doctor` again in a minute, as the computer may have just woken; if it stays, {}",
                restart(root, name)
            ),
        );
        return true;
    }
    let mail = Mail::read(root, name);
    if asleep {
        r.ok(
            ID,
            Some(name),
            if mail.none() {
                "asleep".to_owned()
            } else {
                format!("asleep; {}", mail.shown())
            },
        );
        return false;
    }
    let why = if reused {
        "another program now has its process ID".to_owned()
    } else {
        why_stopped(live)
    };
    // A watcher or dispatcher that ends by itself removes its pid file. It
    // may have no member record, so this does not depend on an owner.
    if live.pid_file {
        stopped(
            r,
            name,
            &mail,
            format!("ended without a clean stop ({why}); {}", mail.shown()),
            "ended without a clean stop; no messages wait",
            |name| {
                format!(
                    "the session or terminal that ran it starts it again ({WATCHER_HELP}); or, if the name rests or is no longer used, {}",
                    put_to_sleep(name)
                )
            },
        );
        return false;
    }
    // As for an orphaned lock: a watcher that a session starts again, such
    // as one under a Monitor, is briefly stopped.
    if beat.is_some_and(|s| s < ALIVE_SECS) {
        r.ok(
            ID,
            Some(name),
            format!(
                "stopped less than {ALIVE_SECS}s ago ({why}); its session may be starting it again"
            ),
        );
        return false;
    }
    // `cq dispatch` has no member record. Its job records are no sign of an
    // owner, as they stay when it is retired. The task that a failed run
    // leaves behind stays claimed, and `mail` counts it.
    let owned = members::mode_of_name(root, name).is_some();
    if mail.none() && !owned {
        r.ok(
            ID,
            Some(name),
            format!(
                "stopped ({why}); no session owns the name, and no message waits or is claimed"
            ),
        );
    } else {
        stopped(
            r,
            name,
            &mail,
            format!("stopped ({why}); {}", mail.shown()),
            "stopped; no messages wait",
            |name| {
                format!(
                    "its own session or terminal starts the watcher again ({WATCHER_HELP}); or, if the name rests, {}; or, if no session uses the name, the owner or a coordinator runs `cq leave --as {name}`",
                    put_to_sleep(name)
                )
            },
        );
    }
    false
}

/// The messages of a name whose watcher does not run. `None` when the
/// folder cannot be listed, which `messages` reports.
struct Mail {
    unclaimed: Option<usize>,
    claimed: Option<usize>,
}

impl Mail {
    fn read(root: &Root, name: &str) -> Self {
        let count = |dir: &Path| {
            fsutil::try_json_stems(dir, is_valid_id)
                .ok()
                .map(|ids| ids.len())
        };
        // In this order, a claim in between is counted twice, not missed.
        Self {
            unclaimed: count(&root.inbox(name)),
            claimed: count(&root.processing(name)),
        }
    }

    fn none(&self) -> bool {
        self.unclaimed == Some(0) && self.claimed == Some(0)
    }

    fn shown(&self) -> String {
        let n = |n: Option<usize>| n.map_or_else(|| "unknown".to_owned(), |n| n.to_string());
        format!(
            "unclaimed messages waiting: {}, claimed: {}",
            n(self.unclaimed),
            n(self.claimed)
        )
    }
}

fn put_to_sleep(name: &str) -> String {
    format!(
        "the owner puts it to sleep with `cq sleep --as {name} {name}`, or a coordinator does with its own name after --as"
    )
}

/// Warn about the stopped watcher of `name`. Names without messages print
/// as one, with `shared` and the fix for `NAME`.
fn stopped(
    r: &mut Report,
    name: &str,
    mail: &Mail,
    detail: String,
    shared: &str,
    fix: impl Fn(&str) -> String,
) {
    const ID: &str = "watcher.state";
    if mail.none() {
        r.warn_shared(
            ID,
            name,
            (detail, fix(name)),
            (shared, &format!("for each name: {}", fix("NAME"))),
        );
    } else if mail.claimed.is_some_and(|n| n > 0) {
        r.warn(
            ID,
            Some(name),
            detail,
            format!(
                "first, its session finishes or rejects the claimed messages (`cq list --as {name}` shows them); if `cq dispatch` claimed them, the owner does the steps under \"Failure handling and recovery\" in docs/agents/CODEX-DISPATCH.md, as it does not start while a message is claimed. Then {}",
                fix(name)
            ),
        );
    } else {
        r.warn(ID, Some(name), detail, fix(name));
    }
}

/// `Liveness::why_stopped`, with the age of the heartbeat as in the other
/// checks. `cq status` prints it in seconds, which its docs give as the
/// format.
fn why_stopped(live: &Liveness) -> String {
    match live.beat_age() {
        Some(age) if live.pid_file && age >= ALIVE_SECS => {
            format!("last heartbeat {} ago", ago(age))
        }
        _ => live.why_stopped().unwrap_or_else(|| "unknown".to_owned()),
    }
}

/// `45s`, `12 minutes`, `30 hours` or `3 days`.
fn ago(secs: i64) -> String {
    match secs {
        s if s < 120 => format!("{s}s"),
        s if s < 120 * 60 => format!("{} minutes", s / 60),
        s if s < 48 * 3600 => format!("{} hours", s / 3600),
        s => format!("{} days", s / (24 * 3600)),
    }
}

// --- messages ---

/// One message file that has waited longer than its limit.
struct Late {
    path: PathBuf,
    age: Duration,
    /// A task, else an info or result message, or one whose type cannot be
    /// read.
    task: bool,
}

fn messages(r: &mut Report, facts: &Facts, root: &Root, only: Option<&str>) {
    let limits = Limits::from_minutes(
        minutes_or_default(
            facts,
            overdue::ENV_UNCLAIMED,
            overdue::DEFAULT_UNCLAIMED_MINUTES,
        ),
        minutes_or_default(
            facts,
            overdue::ENV_CLAIMED,
            overdue::DEFAULT_CLAIMED_MINUTES,
        ),
    );
    let there = |d: &str| root.path().join(d).is_dir();
    if there("inbox") {
        waiting(r, root, &limits, only);
    }
    if there("dlq") {
        dead_letters(r, root, only);
    }
    if there("tmp") {
        left_in_tmp(r, root);
    }
}

/// The messages in the inboxes that have waited too long.
fn waiting(r: &mut Report, root: &Root, limits: &Limits, only: Option<&str>) {
    let names = match names_in(root, "inbox", only) {
        Ok(names) => names,
        Err(e) => return unlisted(r, None, "inbox", &e),
    };
    let mut unclaimed = Found::default();
    let mut claimed = Found::default();
    for name in &names {
        // `.processing` is in this folder. Without it, what a system says
        // about `.processing` differs, so report the name once.
        if let Err(e) = fs::read_dir(root.inbox(name))
            && e.kind() != io::ErrorKind::NotFound
        {
            unclaimed.partial = true;
            claimed.partial = true;
            unlisted(r, Some(name), "unclaimed and claimed", &e);
            continue;
        }
        for (state, dir, out) in [
            (State::Unclaimed, root.inbox(name), &mut unclaimed),
            (State::Claimed, root.processing(name), &mut claimed),
        ] {
            match late(&dir, limits, state) {
                Ok(found) => out.add(name, found),
                Err(e) => {
                    out.partial = true;
                    unlisted(r, Some(name), state.as_str(), &e);
                }
            }
        }
    }
    if !claimed.late.is_empty() {
        thread::sleep(CLAIM_SETTLE);
        let now = SystemTime::now();
        claimed.late.retain(|_, found| {
            found.retain(|l| age(&l.path, now).is_some_and(|a| a >= limits.claimed));
            !found.is_empty()
        });
    }
    let unread = unclaimed.split_off_unread();
    let minutes = |state| format!("{} minutes", limits.limit(state).as_secs() / 60);
    report_late(
        r,
        "messages.unclaimed",
        "task",
        &format!("unclaimed for {}", minutes(State::Unclaimed)),
        &unclaimed,
        |name| {
            format!(
                "check that the session of {name} works and its watcher runs; `cq list --as {name}` shows the messages"
            )
        },
    );
    report_late(
        r,
        "messages.unread",
        "info, result or unreadable message",
        &format!("unclaimed for {} hours", UNREAD_AFTER.as_secs() / 3600),
        &unread,
        |name| {
            format!(
                "the session of {name} claims and finishes them; `cq list --as {name}` shows the messages"
            )
        },
    );
    report_late(
        r,
        "messages.claimed",
        "task",
        &format!("claimed for {}", minutes(State::Claimed)),
        &claimed,
        |name| {
            format!(
                "ask the session of {name} to finish or reject it; `cq list --as {name}` shows the messages"
            )
        },
    );
}

/// The late messages of each name that has any.
#[derive(Default)]
struct Found {
    late: BTreeMap<String, Vec<Late>>,
    /// A folder could not be read, so there may be more.
    partial: bool,
}

impl Found {
    fn add(&mut self, name: &str, found: Vec<Late>) {
        if !found.is_empty() {
            self.late.insert(name.to_owned(), found);
        }
    }

    /// Keep the tasks, and return the other messages.
    fn split_off_unread(&mut self) -> Self {
        let mut unread = Self {
            partial: self.partial,
            ..Self::default()
        };
        for (name, found) in std::mem::take(&mut self.late) {
            let (tasks, rest) = found.into_iter().partition(|l| l.task);
            self.add(&name, tasks);
            unread.add(&name, rest);
        }
        unread
    }
}

/// The names with a folder in `dir`, or only `only`.
fn names_in(root: &Root, dir: &str, only: Option<&str>) -> io::Result<Vec<String>> {
    if let Some(name) = only {
        return Ok(vec![name.to_owned()]);
    }
    let mut names = Vec::new();
    for entry in fs::read_dir(root.path().join(dir))? {
        if let Ok(name) = entry?.file_name().into_string()
            && is_valid_name(&name)
        {
            names.push(name);
        }
    }
    names.sort();
    Ok(names)
}

fn age(path: &Path, now: SystemTime) -> Option<Duration> {
    fsutil::modified(path).map(|t| now.duration_since(t).unwrap_or_default())
}

/// The overdue tasks in `dir`, and the other unclaimed messages older than
/// `UNREAD_AFTER`, also those whose type cannot be read. Unlike
/// `overdue::scan`, this takes no claim lock.
fn late(dir: &Path, limits: &Limits, state: State) -> io::Result<Vec<Late>> {
    let now = SystemTime::now();
    let mut out = Vec::new();
    for id in fsutil::try_json_stems(dir, is_valid_id)? {
        let path = message_file(dir, &id);
        let shortest = limits.limit(state).min(UNREAD_AFTER);
        let Some(age) = age(&path, now).filter(|a| *a >= shortest) else {
            continue;
        };
        let kind = match fsutil::read_with_retry(&path) {
            Ok(bytes) => header(&bytes).kind,
            // Moved since the listing.
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e),
        };
        let task = limits.is_overdue(&kind, state, age);
        let unread = kind != "task" && state == State::Unclaimed && age >= UNREAD_AFTER;
        if task || unread {
            out.push(Late { path, age, task });
        }
    }
    Ok(out)
}

/// Report messages that cannot be read: those of `name`, or without a name
/// a whole folder of the root.
fn unlisted(r: &mut Report, name: Option<&str>, what: &str, e: &io::Error) {
    let (detail, fix) = match name {
        Some(_) => (
            format!("its {what} messages cannot be read ({e})"),
            "give your user access to the name's folders in the root",
        ),
        None => (
            format!("the {what} folder cannot be listed ({e}), so it was not checked"),
            "give your user access to the folder in the root",
        ),
    };
    r.fail("messages.readable", name, detail, fix);
}

/// Report what waits too long. `what` is one message, and `waited` its
/// state and limit.
fn report_late(
    r: &mut Report,
    id: &'static str,
    what: &str,
    waited: &str,
    found: &Found,
    fix: impl Fn(&str) -> String,
) {
    if found.late.is_empty() && !found.partial {
        r.ok(id, None, format!("no {what} has been {waited} or more"));
    }
    for (name, late) in &found.late {
        let oldest = late.iter().map(|l| l.age).max().unwrap_or_default();
        r.warn(
            id,
            Some(name),
            format!(
                "{} {waited} or more, the oldest for {}",
                count(late.len(), what),
                ago(i64::try_from(oldest.as_secs()).unwrap_or(i64::MAX))
            ),
            fix(name),
        );
    }
}

/// `1 task`, `2 tasks`.
fn count(n: usize, what: &str) -> String {
    format!("{n} {what}{}", if n == 1 { "" } else { "s" })
}

fn dead_letters(r: &mut Report, root: &Root, only: Option<&str>) {
    let names = match names_in(root, "dlq", only) {
        Ok(names) => names,
        Err(e) => return unlisted(r, None, "dlq", &e),
    };
    let mut any = false;
    for name in names {
        // Reason files end in `.reason.json`.
        let files = match fsutil::try_json_stems(&root.dlq(&name), |s| !s.ends_with(".reason")) {
            Ok(files) if files.is_empty() => continue,
            Ok(files) => files,
            Err(e) => {
                any = true;
                unlisted(r, Some(&name), "dead", &e);
                continue;
            }
        };
        any = true;
        // `cq list` shows only the files with a message ID as their name.
        let listed = files.iter().filter(|s| is_valid_id(s)).count();
        let other = files.len() - listed;
        let mut found = Vec::new();
        let mut look = Vec::new();
        if listed > 0 {
            found.push(count(listed, "dead letter"));
            look.push(format!("read why with `cq list --as {name}`"));
        }
        if other > 0 {
            found.push(format!(
                "{} without a message ID as the name, which `cq list` does not show",
                count(other, if listed > 0 { "other file" } else { "file" })
            ));
            look.push(format!(
                "the owner looks at the files without an ID in dlq/{name} in the root"
            ));
        }
        r.warn(
            "messages.dead",
            Some(&name),
            found.join(", and "),
            format!(
                "{}; have the sender send again if it still matters. A file here can be the only copy of its message: only the owner removes it, never a session",
                look.join("; ")
            ),
        );
    }
    if !any {
        r.ok("messages.dead", None, "no dead letters");
    }
}

fn left_in_tmp(r: &mut Report, root: &Root) {
    let now = SystemTime::now();
    let left = fs::read_dir(root.tmp()).and_then(|rd| {
        let mut left = 0;
        for entry in rd {
            let path = entry?.path();
            if path.extension().is_some_and(|x| x == "tmp")
                && age(&path, now).is_some_and(|a| a >= TMP_LEFT_AFTER)
            {
                left += 1;
            }
        }
        Ok(left)
    });
    match left {
        Err(e) => unlisted(r, None, "tmp", &e),
        Ok(0) => r.ok("messages.tmp", None, "no temporary files are left over"),
        Ok(left) => r.warn(
            "messages.tmp",
            None,
            format!(
                "{} left in tmp for an hour or more, by a command that was stopped",
                count(left, "file")
            ),
            "the owner looks at the old .tmp files in the root's tmp folder and removes them, never a session; one can be a message that was never sent, or a record, a reason or another file that `cq` was writing",
        ),
    }
}

// --- PAUSE and locks ---

/// What pauses the queue. `id` is that of the check, which `cq-bridge doctor`
/// calls by another name.
pub fn pause(r: &mut Report, id: &'static str, root: &Root) {
    let paused = pause::paused_by(root);
    if paused.is_empty() {
        r.ok(id, None, "the queue is not paused");
    }
    for by in paused {
        match by {
            PausedBy::Owner => r.warn(
                id,
                None,
                "the queue is paused: PAUSE exists, so watchers report nothing and sends are refused",
                "the owner deletes the PAUSE file in the root when the queue may run again",
            ),
            PausedBy::Remote(held) => r.warn(
                id,
                None,
                format!(
                    "the queue is paused by a remote computer ({}), so watchers report nothing and sends are refused",
                    held.describe()
                ),
                pause::how_to_lift(root, &held),
            ),
        }
    }
}

fn locks(r: &mut Report, root: &Root, stale_after: Duration, only: Option<&str>) {
    const ID: &str = "locks.state";
    let mut any = false;
    for name in lock::names(root) {
        let (holder, held, health, why) =
            match lock::inspect(root, &name, stale_after, timefmt::now()) {
                Ok(None) => continue,
                Ok(Some(l)) => (l.holder().to_owned(), l.age, l.health, l.why),
                Err(e) => {
                    any = true;
                    r.warn(
                        ID,
                        Some(&name),
                        format!("cannot be read ({e})"),
                        "give your user access to the files in the root's locks folder",
                    );
                    continue;
                }
            };
        if only.is_some_and(|n| n != holder) {
            continue;
        }
        any = true;
        let why = why.map(|_| why_stopped(&Liveness::read(root, &holder)));
        let held = format!(
            "held by {holder} for {}",
            ago(i64::try_from(held.as_secs()).unwrap_or(i64::MAX))
        );
        let fix = format!(
            "{holder} runs `cq lock release {name} --as {holder}` if its work is done; else a coordinator checks with {holder} and runs `cq lock break {name} --as COORDINATOR --reason TEXT`"
        );
        match health {
            Health::Live => r.ok(ID, Some(&name), held),
            Health::Stale => r.warn(ID, Some(&name), format!("stale: {held}"), fix),
            Health::Orphaned if holder == "?" => r.warn(
                ID,
                Some(&name),
                "orphaned: the lock file is damaged, so its holder is unknown",
                format!(
                    "a coordinator checks that no session uses it and runs `cq lock break {name} --as COORDINATOR --reason TEXT`"
                ),
            ),
            Health::Orphaned => r.warn(
                ID,
                Some(&name),
                format!(
                    "orphaned: {held}, whose watcher has stopped ({})",
                    why.unwrap_or_default()
                ),
                fix,
            ),
        }
    }
    // A missing folder holds no lock. One that cannot be listed is reported
    // with the root.
    let listed =
        !fs::read_dir(root.locks_dir()).is_err_and(|e| e.kind() != io::ErrorKind::NotFound);
    if !any && listed {
        r.ok(
            ID,
            None,
            only.map_or_else(
                || "no lock is held".to_owned(),
                |n| format!("{n} holds no lock"),
            ),
        );
    }
}

// --- agent setup ---

fn agents(r: &mut Report, facts: &Facts, root: Option<&Root>) {
    let home = facts.dir(HOME);
    let Some(claude) = facts
        .dir(CLAUDE_CONFIG_DIR)
        .or_else(|| home.as_ref().map(|h| h.join(".claude")))
    else {
        r.warn(
            "agents.home",
            None,
            "the home folder is unknown, so the hooks and skills were not checked",
            format!("set {HOME}"),
        );
        return;
    };
    claude_hooks(r, &claude, root);
    let mut folders = vec![("Claude Code", claude.join("skills"))];
    if let Some(home) = home {
        folders.push(("Codex", home.join(".agents").join("skills")));
        folders.push((
            "Antigravity",
            home.join(".gemini").join("config").join("skills"),
        ));
    }
    for (agent, dir) in folders {
        skills(r, agent, &dir);
    }
}

/// Whether the user's Claude Code settings call `cq` from their hooks. No
/// other part of the file is reported.
fn claude_hooks(r: &mut Report, claude: &Path, root: Option<&Root>) {
    const ID: &str = "agents.claude_hook";
    const SEE: &str = "\"After /clear or a restart\" in docs/agents/CLAUDE-CODE.md";
    // Without a member record of this kind, no Claude Code session uses
    // this root.
    let used = root.is_some_and(|root| {
        members::members(root)
            .iter()
            .any(|(key, _)| matches!(members::mode_for(root, key), Mode::Monitor | Mode::Inbox))
    });
    let settings = match fs::read(claude.join("settings.json")) {
        Ok(bytes) => {
            let bytes = bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(&bytes);
            match serde_json::from_slice::<Value>(bytes) {
                Ok(v) => v,
                Err(_) => {
                    r.warn(
                        ID,
                        None,
                        "the user's Claude Code settings.json is not valid JSON, so its hooks were not checked",
                        "the owner corrects the file",
                    );
                    return;
                }
            }
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => Value::Null,
        Err(e) => {
            r.warn(
                ID,
                None,
                format!("the user's Claude Code settings.json cannot be read ({e})"),
                "give your user access to the file",
            );
            return;
        }
    };
    match find_hook(&settings, "SessionStart", "session-start") {
        Hook::Runs => r.ok(
            ID,
            None,
            "Claude Code runs `cq session-start` at SessionStart",
        ),
        _ if !used => r.ok(
            ID,
            None,
            "found no SessionStart hook that is sure to run `cq session-start`, but no Claude Code session uses this root",
        ),
        Hook::Missing => r.warn(
            ID,
            None,
            "the user's Claude Code settings have no SessionStart hook, so a session forgets its queue name after /clear",
            format!("the owner adds the hook ({SEE}), unless each project's settings have it"),
        ),
        Hook::Unclear(doubt) => r.warn(
            ID,
            None,
            format!(
                "cannot tell whether a SessionStart hook in the user's Claude Code settings runs `cq session-start`: {}. Without it, a session forgets its queue name after /clear",
                doubt.why()
            ),
            doubt.fix(SEE),
        ),
    }

    // The Stop hook is optional: only idle alerts need it.
    let alerts = root
        .and_then(|root| fs::read_to_string(root.idle_alerts()).ok())
        .is_some_and(|t| {
            t.lines()
                .any(|l| !l.trim().is_empty() && !l.trim_start().starts_with('#'))
        });
    if alerts {
        const ID: &str = "agents.claude_idle_hook";
        const SEE: &str = "\"Tell a lead when a worker is idle\" in docs/agents/CLAUDE-CODE.md";
        match find_hook(&settings, "Stop", "turn-end") {
            Hook::Runs => r.ok(ID, None, "Claude Code runs `cq turn-end` at Stop"),
            Hook::Missing => r.warn(
                ID,
                None,
                "idle-alerts lists workers, but the user's Claude Code settings have no Stop hook",
                format!("the owner adds the hook ({SEE}), unless each project's settings have it"),
            ),
            Hook::Unclear(doubt) => r.warn(
                ID,
                None,
                format!(
                    "idle-alerts lists workers, and cannot tell whether a Stop hook in the user's Claude Code settings runs `cq turn-end`: {}",
                    doubt.why()
                ),
                doubt.fix(SEE),
            ),
        }
    }
}

/// What the settings say about a hook that runs a `cq` command.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Hook {
    /// A hook names the command, and nothing in the settings stops it.
    Runs,
    /// There are hooks for the event, but it is not sure that one runs it.
    Unclear(Doubt),
    /// There is no hook for the event.
    Missing,
}

/// Why it is not sure that a hook runs a `cq` command.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Doubt {
    /// `disableAllHooks` is true. Other settings files can overrule it.
    Disabled,
    /// The matcher of the hook that names it does not list `startup`.
    NoStartup,
    /// That matcher is a regular expression, or not a text.
    Matcher,
    /// None names it. One can run it in a way that its text does not show,
    /// such as a script.
    Unnamed,
}

impl Doubt {
    fn why(self) -> &'static str {
        match self {
            Self::Disabled => {
                "`disableAllHooks` is true there, so hooks run only if a project's settings set it to false"
            }
            Self::NoStartup => {
                "the matcher of the hook that names it leaves out `startup`, the source of a new session and of /clear in the desktop app"
            }
            Self::Matcher => {
                "the matcher of the hook that names it is not a plain list, so it may leave out `startup`"
            }
            Self::Unnamed => "there are hooks, but none names that command",
        }
    }

    /// `see` is where the docs show the hook.
    fn fix(self, see: &str) -> String {
        match self {
            Self::Disabled => {
                "the owner removes `disableAllHooks` from the settings, unless it is there on purpose".to_owned()
            }
            Self::NoStartup => format!("the owner adds `startup` to the matcher ({see})"),
            Self::Matcher => format!(
                "nothing to do if the matcher covers `startup`; else the owner uses the matcher from the docs ({see})"
            ),
            Self::Unnamed => format!(
                "nothing to do if one of them runs it, for example in a script; else the owner adds the hook ({see}), unless each project's settings have it"
            ),
        }
    }
}

/// Look for a hook for `event` that runs `cq` with the subcommand `sub`.
/// The command can be part of a longer shell line. It is not parsed as a
/// shell does, so one that only names it, such as `echo cq session-start`,
/// counts too.
fn find_hook(settings: &Value, event: &str, sub: &str) -> Hook {
    let list = |v: &Value, key: &str| v.get(key).and_then(Value::as_array).cloned();
    let groups = settings
        .get("hooks")
        .and_then(|h| list(h, event))
        .unwrap_or_default();
    let mut any = false;
    // The matcher of each group that names the command: `None` when it
    // covers `startup`.
    let mut named: Vec<Option<Doubt>> = Vec::new();
    for group in &groups {
        for hook in list(group, "hooks").unwrap_or_default() {
            let Some(command) = hook.get("command").and_then(Value::as_str) else {
                continue;
            };
            any = true;
            let args = list(&hook, "args").unwrap_or_default();
            let args = args.iter().filter_map(Value::as_str);
            if names_cq(
                &args.fold(command.to_owned(), |all, arg| all + " " + arg),
                sub,
            ) {
                // Claude Code ignores a matcher for Stop.
                named.push(match event {
                    "SessionStart" => startup_doubt(group.get("matcher")),
                    _ => None,
                });
            }
        }
    }
    if !any {
        Hook::Missing
    } else if settings.get("disableAllHooks") == Some(&Value::Bool(true)) {
        Hook::Unclear(Doubt::Disabled)
    } else if named.contains(&None) {
        Hook::Runs
    } else if named.contains(&Some(Doubt::Matcher)) {
        Hook::Unclear(Doubt::Matcher)
    } else if named.is_empty() {
        Hook::Unclear(Doubt::Unnamed)
    } else {
        Hook::Unclear(Doubt::NoStartup)
    }
}

/// True when the shell line has `cq` and `sub` next to each other.
fn names_cq(command: &str, sub: &str) -> bool {
    let words: Vec<String> = command
        .split(|c: char| c.is_whitespace() || ";&|(){}<>`".contains(c))
        .map(|w| w.replace(['"', '\''], "").replace('\\', "/"))
        .filter(|w| !w.is_empty())
        .collect();
    words.windows(2).any(|pair| {
        let file = pair[0].rsplit('/').next().unwrap_or_default();
        (file == "cq" || file.eq_ignore_ascii_case("cq.exe")) && pair[1] == sub
    })
}

/// Why a SessionStart matcher may not cover `startup`. As in Claude Code,
/// none, an empty one and `*` cover all, one with only letters, digits, `_`,
/// `-`, spaces, `,` and `|` is a list, and any other is a regular expression.
fn startup_doubt(matcher: Option<&Value>) -> Option<Doubt> {
    let matcher = match matcher {
        None => return None,
        Some(Value::String(m)) => m,
        Some(_) => return Some(Doubt::Matcher),
    };
    let plain = |c: char| c.is_ascii_alphanumeric() || "_- ,|".contains(c);
    if matcher.is_empty() || matcher == "*" {
        None
    } else if !matcher.chars().all(plain) {
        Some(Doubt::Matcher)
    } else if matcher.split([',', '|']).any(|m| m.trim() == "startup") {
        None
    } else {
        Some(Doubt::NoStartup)
    }
}

/// Compare the installed skills in `dir` with the ones of this `cq`.
fn skills(r: &mut Report, agent: &str, dir: &Path) {
    const ID: &str = "agents.skills";
    const COPY: &str = "the owner copies skills/cq-start and skills/cq-stop again (\"Install the skills\" in docs/SETUP.md)";
    let mut missing = Vec::new();
    let mut differ = Vec::new();
    for (name, ours) in SKILLS {
        match fs::read(dir.join(name).join("SKILL.md")) {
            Ok(theirs) if skill_text(&String::from_utf8_lossy(&theirs)) == skill_text(ours) => {}
            Ok(_) => differ.push(name),
            Err(e) if e.kind() == io::ErrorKind::NotFound => missing.push(name),
            Err(e) => {
                r.warn(
                    ID,
                    Some(agent),
                    format!("{name} cannot be read ({e})"),
                    "give your user access to the file",
                );
                return;
            }
        }
    }
    if missing.len() == SKILLS.len() {
        r.ok(
            ID,
            Some(agent),
            "the cq skills are not installed; they are optional",
        );
        return;
    }
    if !missing.is_empty() {
        r.warn(
            ID,
            Some(agent),
            format!("{} is not installed", missing.join(", ")),
            COPY,
        );
    }
    if !differ.is_empty() {
        r.warn(
            ID,
            Some(agent),
            format!(
                "{} not the same as in cq {VERSION}: from another version, or edited",
                differ.join(", ")
            ),
            format!("{COPY}, unless you edited it on purpose"),
        );
    }
    if missing.is_empty() && differ.is_empty() {
        r.ok(
            ID,
            Some(agent),
            format!("cq-start and cq-stop are the same as in cq {VERSION}"),
        );
    }
}

/// A skill's lines without the setting that the setup guide lets a user
/// add.
fn skill_text(text: &str) -> Vec<&str> {
    text.lines()
        .map(str::trim_end)
        .filter(|l| !l.starts_with("disable-model-invocation:"))
        .collect()
}

#[cfg(test)]
mod tests;
