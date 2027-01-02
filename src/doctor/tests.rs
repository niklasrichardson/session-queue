use std::process::Command;

use serde_json::json;
use tempfile::TempDir;

use super::*;
use crate::check::{Check, Status};
use crate::record::Record;

const HOUR: Duration = Duration::from_secs(60 * 60);

struct Fx {
    dir: TempDir,
    facts: Facts,
}

impl Fx {
    /// An empty queue root, an empty home folder, and a `cq` that is alone
    /// on `PATH`.
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let path = |d: &str| {
            let p = dir.path().join(d);
            fs::create_dir_all(&p).unwrap();
            p
        };
        let (bin, home) = (path("bin"), path("home"));
        let (local, roaming) = (path("appdata/Local"), path("appdata/Roaming"));
        let exe = program_in(&bin);
        let root = dir.path().join("root");
        Root::at(root.clone()).init().unwrap();
        let facts = Facts {
            root: Some(root),
            source: Source::Env,
            vars: HashMap::from([
                ("PATH", bin.into_os_string()),
                ("LOCALAPPDATA", local.into_os_string()),
                ("APPDATA", roaming.into_os_string()),
                (HOME, home.into_os_string()),
            ]),
            exe: Some(exe),
        };
        Self { dir, facts }
    }

    fn root(&self) -> Root {
        Root::at(self.facts.root.clone().unwrap())
    }

    fn write(&self, rel: &str, text: &str) -> PathBuf {
        let path = self.dir.path().join(rel);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, text).unwrap();
        path
    }

    fn old(&self, rel: &str, text: &str, age: Duration) -> PathBuf {
        let path = self.write(rel, text);
        fsutil::set_modified(&path, SystemTime::now() - age).unwrap();
        path
    }

    fn message(&self, dir: &str, n: u16, kind: &str, age: Duration) {
        let id = format!("20261231T100000Z-lead-{n:04x}");
        let text = json!({"from": "lead", "type": kind, "subject": "SECRET-SUBJECT",
                          "body": "SECRET-BODY"});
        self.old(&format!("root/{dir}/{id}.json"), &text.to_string(), age);
    }

    /// A watcher of `name` with this process ID and heartbeat age.
    fn watcher(&self, name: &str, pid: u32, version: Option<&str>, age: Duration) {
        let beat = SystemTime::now() - age;
        let beat = timefmt::rfc3339(timefmt::from_system_time(beat).unwrap());
        self.write(&format!("root/heartbeat/{name}"), &beat);
        self.write(&format!("root/heartbeat/{name}.pid"), &pid.to_string());
        if let Some(version) = version {
            let record = Record {
                pid,
                version: Some(version.to_owned()),
                started: platform::start_token(pid),
                target: None,
                session: None,
                bridge_formats: Vec::new(),
            };
            self.write(&format!("root/heartbeat/{name}.watcher"), &record.text());
        }
    }

    fn member(&self, key: &str, name: &str) {
        self.member_as(key, name, Mode::Inbox);
    }

    fn member_as(&self, key: &str, name: &str, mode: Mode) {
        members::record(&self.root(), key, name, mode).unwrap();
    }

    fn set(&mut self, var: &'static str, value: &str) {
        self.facts.vars.insert(var, value.into());
    }

    fn run(&self) -> Report {
        run(&self.facts, None)
    }
}

fn program_in(dir: &Path) -> PathBuf {
    let exe = dir.join(if cfg!(windows) { "cq.exe" } else { "cq" });
    fs::create_dir_all(dir).unwrap();
    fs::write(&exe, "a program").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&exe, fs::Permissions::from_mode(0o755)).unwrap();
    }
    exe
}

/// A process that runs until the test ends, to stand for a watcher: a pid
/// file that names the reading process counts as a dead watcher's.
struct Other(std::process::Child);

impl Other {
    fn start() -> Self {
        #[cfg(windows)]
        let mut c = Command::new("ping");
        #[cfg(windows)]
        c.args(["-n", "60", "127.0.0.1"]);
        #[cfg(not(windows))]
        let mut c = Command::new("sleep");
        #[cfg(not(windows))]
        c.arg("60");
        Self(
            c.stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .spawn()
                .unwrap(),
        )
    }
}

/// A process that has ended. No other process gets its ID before this is
/// dropped.
struct Ended {
    /// Windows keeps the ID while this holds the handle.
    #[cfg(windows)]
    _process: Other,
    pid: u32,
}

impl Ended {
    #[cfg(windows)]
    fn new() -> Self {
        let mut process = Other::start();
        process.0.kill().unwrap();
        process.0.wait().unwrap();
        Self {
            pid: process.0.id(),
            _process: process,
        }
    }

    /// The ID of a child is free again after the wait. This one is above
    /// the highest that macOS and Linux give out.
    #[cfg(not(windows))]
    fn new() -> Self {
        Self {
            pid: i32::MAX.unsigned_abs(),
        }
    }
}

impl Drop for Other {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// The only check with this ID, and subject when given.
#[track_caller]
fn one<'a>(r: &'a Report, id: &str, subject: Option<&str>) -> &'a Check {
    let found: Vec<&Check> = r
        .checks()
        .iter()
        .filter(|c| c.id == id && (subject.is_none() || c.subject.as_deref() == subject))
        .collect();
    assert_eq!(found.len(), 1, "{id} {subject:?} in\n{}", r.text());
    found[0]
}

#[track_caller]
fn assert_check(r: &Report, id: &str, subject: Option<&str>, status: Status, part: &str) {
    let c = one(r, id, subject);
    assert_eq!(c.status, status, "{c:?}");
    assert!(c.detail.contains(part), "{part:?} in {c:?}");
    assert_eq!(c.fix.is_some(), status != Status::Ok, "{c:?}");
}

/// The fix of the only check with this ID and subject.
#[track_caller]
fn fix<'a>(r: &'a Report, id: &str, subject: Option<&str>) -> &'a str {
    one(r, id, subject).fix.as_deref().unwrap()
}

/// Every path under `dir`, with its size and modified time.
fn snapshot(dir: &Path) -> Vec<(PathBuf, u64, SystemTime)> {
    let mut out = Vec::new();
    let mut todo = vec![dir.to_owned()];
    while let Some(p) = todo.pop() {
        let m = fs::metadata(&p).unwrap();
        if m.is_dir() {
            todo.extend(fs::read_dir(&p).unwrap().map(|e| e.unwrap().path()));
        }
        out.push((p, m.len(), m.modified().unwrap()));
    }
    out.sort();
    out
}

#[test]
fn a_fresh_root_is_all_ok() {
    let mut fx = Fx::new();
    // Not the build's rules file, which may not exist here.
    let rules = fx.write("rules.md", "");
    fx.set(config::ENV_RULES, rules.to_str().unwrap());
    let r = fx.run();
    let s = r.summary();
    assert_eq!((s.warn, s.fail), (0, 0), "{}", r.text());
    assert_check(&r, "root.path", None, Status::Ok, "from CQ_ROOT");
    assert_check(&r, "cq.path", None, Status::Ok, "is this program");
}

#[test]
fn a_missing_root_fails_and_the_rest_still_runs() {
    let mut fx = Fx::new();
    let gone = fx.dir.path().join("gone");
    fx.facts.root = Some(gone.clone());
    let r = fx.run();
    assert_check(&r, "root.exists", None, Status::Fail, "does not exist");
    assert!(
        one(&r, "root.exists", None)
            .fix
            .as_ref()
            .unwrap()
            .contains("cq init")
    );
    assert!(r.failed());
    assert!(!gone.exists());
    assert_check(&r, "cq.version", None, Status::Ok, VERSION);
    assert_check(
        &r,
        "agents.claude_hook",
        None,
        Status::Ok,
        "no SessionStart",
    );
    assert!(!r.checks().iter().any(|c| c.id.starts_with("messages.")));
}

#[test]
fn a_root_path_that_cannot_be_used_fails() {
    let mut fx = Fx::new();
    fx.facts.root = Some("relative/root".into());
    assert_check(
        &fx.run(),
        "root.path",
        None,
        Status::Fail,
        "not an absolute",
    );
    fx.facts.root = None;
    fx.facts.source = Source::User;
    assert_check(&fx.run(), "root.path", None, Status::Fail, "unknown");
    fx.facts.root = Some(fx.write("file", ""));
    assert_check(&fx.run(), "root.exists", None, Status::Fail, "is a file");
}

#[test]
fn an_incomplete_layout_fails() {
    let fx = Fx::new();
    fs::remove_dir(fx.root().path().join("dlq")).unwrap();
    fs::remove_dir(fx.root().tmp()).unwrap();
    // Made on demand by other commands, so not a fault.
    fs::remove_dir(fx.root().members()).unwrap();
    let r = fx.run();
    assert_check(&r, "root.layout", None, Status::Fail, "tmp, dlq");
    assert!(!one(&r, "root.layout", None).detail.contains("members"));
    assert!(!r.checks().iter().any(|c| c.id == "messages.dead"));
}

/// `r` is of a root whose folders cannot be listed: no check of what is in
/// one says OK.
#[track_caller]
fn assert_nothing_listed(r: &Report) {
    for id in [
        "messages.unclaimed",
        "messages.unread",
        "messages.claimed",
        "messages.dead",
        "messages.tmp",
        "watcher.state",
        "locks.state",
    ] {
        assert!(!r.checks().iter().any(|c| c.id == id), "{}", r.text());
    }
    assert_check(r, "root.readable", None, Status::Fail, "inbox");
    let unread = r.checks().iter().filter(|c| c.id == "messages.readable");
    assert_eq!(unread.count(), 3, "{}", r.text());
}

const LISTED: [&str; 5] = ["inbox", "dlq", "tmp", "heartbeat", "locks"];

#[cfg(unix)]
#[test]
fn folders_that_cannot_be_listed() {
    use std::os::unix::fs::PermissionsExt;
    let fx = Fx::new();
    let mode = |m| {
        for d in LISTED {
            let dir = fx.root().path().join(d);
            fs::set_permissions(dir, fs::Permissions::from_mode(m)).unwrap();
        }
    };
    mode(0o300);
    // Root may read anywhere.
    let as_root = fs::read_dir(fx.root().path().join("inbox")).is_ok();
    let r = fx.run();
    mode(0o700);
    if !as_root {
        assert_nothing_listed(&r);
    }
}

#[cfg(windows)]
#[test]
fn folders_that_cannot_be_listed() {
    let fx = Fx::new();
    // Deny listing to Everyone, for these folders only.
    let icacls = |args: &[&str]| {
        for d in LISTED {
            let out = Command::new("icacls")
                .arg(fx.root().path().join(d))
                .args(args)
                .output()
                .unwrap();
            assert!(out.status.success(), "{out:?}");
        }
    };
    icacls(&["/deny", "*S-1-1-0:(RD)"]);
    let r = fx.run();
    icacls(&["/remove:d", "*S-1-1-0"]);
    assert_nothing_listed(&r);
}

#[test]
fn messages_of_one_name_that_cannot_be_listed() {
    let fx = Fx::new();
    // A file where the name's folder belongs.
    fx.write("root/inbox/worker-a", "");
    fx.write("root/dlq/worker-a", "");
    let r = fx.run();
    let failed: Vec<&str> = r
        .checks()
        .iter()
        .filter(|c| c.id == "messages.readable" && c.subject.as_deref() == Some("worker-a"))
        .map(|c| c.detail.as_str())
        .collect();
    assert_eq!(failed.len(), 2, "{}", r.text());
    assert!(failed[0].contains("unclaimed and claimed") && failed[1].contains("dead"));
    for id in [
        "messages.unclaimed",
        "messages.unread",
        "messages.claimed",
        "messages.dead",
    ] {
        assert!(!r.checks().iter().any(|c| c.id == id), "{}", r.text());
    }
}

#[cfg(unix)]
#[test]
fn a_folder_without_access_fails() {
    use std::os::unix::fs::PermissionsExt;
    let fx = Fx::new();
    let inbox = fx.root().path().join("inbox");
    let mode = |m| fs::set_permissions(&inbox, fs::Permissions::from_mode(m)).unwrap();
    mode(0o500);
    // Root may write anywhere.
    if platform::can_add_files(&inbox).is_ok() {
        mode(0o700);
        return;
    }
    let r = fx.run();
    mode(0o300);
    let unreadable = fx.run();
    mode(0o700);
    assert_check(&r, "root.writable", None, Status::Fail, "inbox");
    assert_check(&r, "root.readable", None, Status::Ok, "");
    assert_check(&unreadable, "root.readable", None, Status::Fail, "inbox");
}

#[cfg(windows)]
#[test]
fn a_folder_without_access_fails() {
    let fx = Fx::new();
    let inbox = fx.root().path().join("inbox");
    // Deny adding files and folders to Everyone, for this folder only.
    let icacls = |args: &[&str]| {
        let out = Command::new("icacls")
            .arg(&inbox)
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
    };
    icacls(&["/deny", "*S-1-1-0:(WD,AD)"]);
    let r = fx.run();
    icacls(&["/remove:d", "*S-1-1-0"]);
    assert_check(&r, "root.writable", None, Status::Fail, "inbox");
    assert_check(&r, "root.readable", None, Status::Ok, "");
}

#[test]
fn app_data_paths_map_to_a_package_copy() {
    let fx = Fx::new();
    let base = fx.dir.path().join("appdata");
    let packages = base.join("Local").join("Packages");
    let of = |p: PathBuf| in_app_data(&fx.facts, &p);
    assert_eq!(
        of(base.join("Local").join("cq")),
        Some((packages.clone(), "Local", "cq".into()))
    );
    assert_eq!(
        of(base.join("ROAMING").join("a").join("cq")),
        Some((packages, "Roaming", Path::new("a").join("cq")))
    );
    assert_eq!(of(base.join("Localx").join("cq")), None);
    assert_eq!(of(fx.root().path().to_owned()), None);
}

#[cfg(windows)]
#[test]
fn a_root_under_app_data_warns() {
    let mut fx = Fx::new();
    assert_check(
        &fx.run(),
        "root.private_copy",
        None,
        Status::Ok,
        "not under",
    );

    for (var, value) in [
        ("LOCALAPPDATA", None),
        ("LOCALAPPDATA", Some("relative")),
        ("APPDATA", None),
        ("APPDATA", Some("relative")),
    ] {
        let mut fx = Fx::new();
        match value {
            None => drop(fx.facts.vars.remove(var)),
            Some(v) => fx.set(var, v),
        }
        let r = fx.run();
        let id = "root.private_copy";
        assert_check(&r, id, None, Status::Warn, "cannot tell");
        assert!(one(&r, id, None).detail.ends_with(&format!(": {var}")));
    }

    let root = fx.dir.path().join("appdata/Local/cq");
    Root::at(root.clone()).init().unwrap();
    fx.facts.root = Some(root);
    let r = fx.run();
    assert_check(
        &r,
        "root.private_copy",
        None,
        Status::Warn,
        "no copy was found",
    );
    assert!(
        one(&r, "root.private_copy", None)
            .fix
            .as_ref()
            .unwrap()
            .contains("marker test")
    );

    fx.write(
        "appdata/Local/Packages/Agent_1/LocalCache/Local/cq/x.txt",
        "",
    );
    fx.write("appdata/Local/Packages/Other_2/LocalCache/Local/y.txt", "");
    let r = fx.run();
    assert_check(&r, "root.private_copy", None, Status::Warn, "Agent_1");
    assert!(!r.text().contains("Other_2"));
}

#[test]
fn a_broken_config_fails_and_a_wrong_key_warns() {
    let fx = Fx::new();
    fx.write("root/config.toml", "rules = 'unclosed\n");
    let r = fx.run();
    assert_check(&r, "config.file", None, Status::Fail, "line 1");
    assert!(!r.text().contains("unclosed"));

    fx.write("root/config.toml", "tz_lable = 'SECRET-LABEL'\n");
    let r = fx.run();
    assert_check(&r, "config.file", None, Status::Warn, "tz_lable");
    assert!(!r.text().contains("SECRET-LABEL"));

    fx.write("root/config.toml", "tz = 'Mars/Olympus'\n");
    let r = fx.run();
    assert_check(
        &r,
        "config.file",
        None,
        Status::Warn,
        "not a known time zone",
    );
    assert!(!r.text().contains("Mars"));
}

#[test]
fn each_setting_names_its_source_and_no_value() {
    let mut fx = Fx::new();
    fx.write("root/rules.md", "");
    fx.write(
        "root/config.toml",
        "rules = 'rules.md'\ntz = 'Europe/London'\ntz_label = 'HOMELABEL'\n",
    );
    fx.set(timefmt::ENV_TZ, "Europe/Paris");
    let r = fx.run();
    let ok = |name, part| assert_check(&r, "config.setting", Some(name), Status::Ok, part);
    ok("rules", "from config.toml");
    ok("tz", "from the environment");
    ok("tz_label", "from config.toml");
    ok(overdue::ENV_CLAIMED, "built-in default");
    for value in ["rules.md", "Paris", "HOMELABEL"] {
        assert!(!r.text().contains(value), "{value} in\n{}", r.text());
    }
}

#[test]
fn a_wrong_setting_is_reported() {
    let mut fx = Fx::new();
    fx.write("root/config.toml", "rules = 'gone.md'\n");
    fx.set(timefmt::ENV_TZ, "Mars/Olympus");
    fx.set(overdue::ENV_UNCLAIMED, "soon");
    let r = fx.run();
    let c = |name, s, part| assert_check(&r, "config.setting", Some(name), s, part);
    c("rules", Status::Warn, "does not exist");
    c("tz", Status::Warn, "from the environment");
    c(overdue::ENV_UNCLAIMED, Status::Fail, "whole number");
    assert!(!r.text().contains("soon") && !r.text().contains("Mars"));

    // `cq` prints a path from the environment as it is.
    for (path, part) in [
        ("gone.md", "not an absolute path"),
        ("C:/a\nforged line", "control character"),
    ] {
        fx.set(config::ENV_RULES, path);
        let r = fx.run();
        assert_check(&r, "config.setting", Some("rules"), Status::Warn, part);
        assert!(!r.text().contains("gone") && !r.text().contains("forged"));
    }
}

#[test]
fn the_send_limits_are_shown() {
    let r = Fx::new().run();
    let shown = |part| assert_check(&r, "config.send_limits", None, Status::Ok, part);
    shown("40 messages from one sender to one recipient");
    shown("80 to one recipient");
    shown("120 from one sender");
    shown("20480 bytes");
    shown("5 hops");
}

#[test]
fn watcher_states() {
    let fx = Fx::new();
    let other = Other::start();
    let pid = other.0.id();
    let day = HOUR * 24;
    fx.watcher("runs", pid, Some(VERSION), Duration::ZERO);
    fx.watcher("stale", pid, Some(VERSION), HOUR);
    fx.watcher("old-version", pid, Some("1.2.3"), Duration::ZERO);
    fx.watcher("new-version", pid, Some("999.0.0"), Duration::ZERO);
    fx.watcher("odd-version", pid, Some("1.x"), Duration::ZERO);
    fx.watcher("no-version", pid, None, Duration::ZERO);
    fx.write("root/heartbeat/retired", "2026-12-01T10:00:00Z");
    fx.write("root/heartbeat/waiting", "2026-12-01T10:00:00Z");
    fx.message("inbox/waiting", 1, "info", Duration::ZERO);
    fx.write("root/heartbeat/owned", "2026-12-01T10:00:00Z");
    fx.member("SECRET-KEY", "owned");
    fx.write("root/heartbeat/rests", "2026-12-01T10:00:00Z");
    fx.write("root/sleep/rests", "");
    fx.watcher("just-ended", pid, None, Duration::ZERO);
    fs::remove_file(fx.root().pid_file("just-ended")).unwrap();
    // The record says that the process with this ID started at another time.
    fx.watcher("reused", pid, Some(VERSION), day);
    let mut record = Record::read(&fx.root(), "reused").unwrap();
    record.started = Some(1);
    fx.write("root/heartbeat/reused.watcher", &record.text());
    fx.write("root/sleep/rests-with-mail", "");
    fx.message("inbox/rests-with-mail", 3, "task", Duration::ZERO);
    fx.message("inbox/rests-with-mail", 4, "info", Duration::ZERO);

    let r = fx.run();
    let c = |name, s, part| assert_check(&r, "watcher.state", Some(name), s, part);
    c("runs", Status::Ok, "running");
    c("stale", Status::Warn, "stale heartbeat");
    c("retired", Status::Ok, "no message waits or is claimed");
    c("waiting", Status::Warn, "waiting: 1");
    c("owned", Status::Warn, "stopped");
    c("rests", Status::Ok, "asleep");
    assert_eq!(one(&r, "watcher.state", Some("rests")).detail, "asleep");
    c(
        "rests-with-mail",
        Status::Ok,
        "asleep; unclaimed messages waiting: 2, claimed: 0",
    );
    c("just-ended", Status::Ok, "less than 90s");
    if platform::start_token(pid).is_some() {
        c("reused", Status::Warn, "another program");
    }
    let v = |name, part| assert_check(&r, "watcher.version", Some(name), Status::Warn, part);
    v("old-version", "1.2.3, which is older than this cq");
    v("new-version", "999.0.0; this cq ");
    v("new-version", " is the older one");
    let text = fix(&r, "watcher.version", Some("new-version"));
    assert!(text.starts_with("upgrade this cq"), "{text}");
    assert!(!text.contains("--takeover"), "{text}");
    v("odd-version", "cannot tell which");
    v("no-version", "no version");
    assert!(!r.text().contains("SECRET-KEY") && !r.json().contains("SECRET-KEY"));
}

/// A watcher or dispatcher that ends by itself removes its pid file.
#[test]
fn a_pid_file_with_a_dead_process_warns_at_once() {
    let fx = Fx::new();
    let ended = Ended::new();
    let pid = ended.pid;
    assert_eq!(platform::process_alive(pid), Some(false));
    // As `cq dispatch` leaves it: no member record, and an empty inbox.
    fx.watcher("dispatcher", pid, Some(VERSION), Duration::ZERO);
    fx.watcher("long-ago", pid, Some(VERSION), HOUR * 24);
    fx.watcher("owned", pid, Some(VERSION), Duration::ZERO);
    fx.member("key-a", "owned");
    fx.watcher("rests", pid, Some(VERSION), HOUR);
    fx.write("root/sleep/rests", "");
    let r = fx.run();
    for name in ["dispatcher", "long-ago", "owned"] {
        assert_check(
            &r,
            "watcher.state",
            Some(name),
            Status::Warn,
            "without a clean stop",
        );
        let text = fix(&r, "watcher.state", Some(name));
        let own = format!("the owner puts it to sleep with `cq sleep --as {name} {name}`");
        assert!(text.contains(&own), "{text}");
    }
    assert_check(&r, "watcher.state", Some("rests"), Status::Ok, "asleep");
    assert!(!r.checks().iter().any(|c| c.id == "watcher.version"));
}

/// `cq dispatch` removes its pid file also after an error that leaves the
/// task claimed, and it has no member record.
#[test]
fn a_claimed_message_without_a_watcher_warns() {
    let fx = Fx::new();
    let ended = Ended::new();
    for name in ["failed", "retired", "owned", "rests"] {
        fx.write(&format!("root/heartbeat/{name}"), "2026-12-01T10:00:00Z");
        fs::create_dir_all(job::records(&fx.root(), name)).unwrap();
    }
    fx.watcher("killed", ended.pid, Some(VERSION), HOUR);
    fx.member("key-a", "owned");
    fx.write("root/sleep/rests", "");
    // Long before the limit of `messages.claimed`.
    for (n, name) in (1..).zip(["failed", "owned", "rests", "killed"]) {
        fx.message(
            &format!("inbox/{name}/.processing"),
            n,
            "task",
            Duration::from_secs(120),
        );
    }
    fx.message("inbox/failed", 9, "task", Duration::ZERO);
    let r = fx.run();
    let c = |name, s, part| assert_check(&r, "watcher.state", Some(name), s, part);
    c("failed", Status::Warn, "waiting: 1, claimed: 1");
    c("owned", Status::Warn, "waiting: 0, claimed: 1");
    c("killed", Status::Warn, "waiting: 0, claimed: 1");
    c(
        "rests",
        Status::Ok,
        "asleep; unclaimed messages waiting: 0, claimed: 1",
    );
    // Its job records stay for ever, so they are no reason to warn.
    c("retired", Status::Ok, "no message waits or is claimed");
    for name in ["failed", "owned", "killed"] {
        let text = fix(&r, "watcher.state", Some(name));
        assert!(text.starts_with("first, its session finishes"), "{text}");
        assert!(text.contains("CODEX-DISPATCH.md"), "{text}");
    }
    assert_eq!(one(&r, "messages.claimed", None).status, Status::Ok);
}

#[test]
fn names_with_the_same_fix_print_once() {
    let fx = Fx::new();
    let other = Other::start();
    let ended = Ended::new();
    let (pid, dead) = (other.0.id(), ended.pid);
    for name in ["old-a", "old-b", "old-c"] {
        fx.watcher(name, pid, Some("1.2.3"), Duration::ZERO);
        fx.member(name, name);
    }
    fx.watcher("older", pid, Some("1.2.2"), Duration::ZERO);
    fx.member("older", "older");
    fx.watcher("crash-a", dead, Some(VERSION), Duration::ZERO);
    fx.watcher("crash-b", dead, Some(VERSION), HOUR * 24 * 49);
    fx.watcher("crash-mail", dead, Some(VERSION), HOUR);
    fx.message("inbox/crash-mail", 1, "info", Duration::ZERO);
    fx.member("stop-a", "stop-a");
    fx.member("stop-b", "stop-b");
    let r = fx.run();
    let text = r.text();
    for line in [
        "  WARN  old-a, old-b, old-c: running on cq 1.2.3",
        "  WARN  older: running on cq 1.2.2",
        "  WARN  crash-a, crash-b: ended without a clean stop; no messages wait\n",
        "  WARN  crash-mail: ended without a clean stop (",
        "  WARN  stop-a, stop-b: stopped; no messages wait\n",
        "fix: for each name: the session or terminal that ran it",
        "fix: for each name: its own session or terminal",
        "the owner or a coordinator runs `cq leave --as NAME`",
    ] {
        assert_eq!(text.matches(line).count(), 1, "{line:?} in\n{text}");
    }
    // The JSON has each name, with its own text.
    for name in ["old-a", "old-b", "old-c", "older"] {
        assert!(fix(&r, "watcher.version", Some(name)).contains("--takeover"));
    }
    for name in ["crash-a", "crash-b", "crash-mail", "stop-a", "stop-b"] {
        let own = format!("`cq sleep --as {name} {name}`");
        assert!(fix(&r, "watcher.state", Some(name)).contains(&own));
    }
    assert!(!r.json().contains("NAME"));
    assert_check(
        &r,
        "watcher.state",
        Some("crash-b"),
        Status::Warn,
        "last heartbeat 49 days ago",
    );
}

#[test]
fn ages_are_short() {
    assert_eq!(ago(119), "119s");
    assert_eq!(ago(120), "2 minutes");
    assert_eq!(ago(2 * 3600), "2 hours");
    assert_eq!(ago(48 * 3600 - 1), "47 hours");
    assert_eq!(ago(4_311_273), "49 days");
}

#[test]
fn an_older_watcher_is_restarted_where_it_was_started() {
    let fx = Fx::new();
    let other = Other::start();
    let pid = other.0.id();
    for name in ["dispatcher", "inbox", "codex", "changed", "agy", "session"] {
        fx.watcher(name, pid, Some("1.2.3"), Duration::ZERO);
    }
    fx.member("key-a", "inbox");
    fx.member_as("key-b", "codex", Mode::Codex);
    // Its record can be from a watcher that ran before a dispatcher.
    fx.member_as("key-c", "changed", Mode::Codex);
    fs::create_dir_all(job::records(&fx.root(), "changed")).unwrap();
    fx.member_as("key-d", "agy", Mode::Agy);
    fs::create_dir_all(job::records(&fx.root(), "agy")).unwrap();
    fx.member_as("key-e", "session", Mode::AgySession);
    fx.watcher("stale", pid, Some(VERSION), HOUR);
    let r = fx.run();
    let stale = fix(&r, "watcher.state", Some("stale"));
    let fix = |name| fix(&r, "watcher.version", Some(name));
    for name in ["inbox", "codex", "agy"] {
        assert!(fix(name).contains("again with --takeover"), "{}", fix(name));
        assert!(!fix(name).contains("dispatch"), "{}", fix(name));
    }
    for name in ["dispatcher", "changed"] {
        assert!(
            fix(name).contains("for `cq dispatch`, stop it and start it again"),
            "{}",
            fix(name)
        );
    }
    assert!(fix("session").contains("without --takeover"));
    for text in [
        fix("dispatcher"),
        fix("inbox"),
        fix("agy"),
        fix("session"),
        stale,
    ] {
        assert!(text.contains("that started it"), "{text}");
        assert!(text.contains("not from another session"), "{text}");
        assert!(text.contains("Upgrading while watchers run"), "{text}");
    }
}

#[test]
fn as_name_limits_the_session_checks() {
    let fx = Fx::new();
    fx.member("key-a", "worker-a");
    fx.member("key-b", "worker-b");
    fx.message("inbox/worker-b", 1, "task", HOUR);
    fx.message("dlq/worker-b", 2, "task", HOUR);
    let r = run(&fx.facts, Some("worker-a"));
    assert_check(
        &r,
        "watcher.state",
        Some("worker-a"),
        Status::Warn,
        "stopped",
    );
    assert!(!r.text().contains("worker-b"), "{}", r.text());
    let r = run(&fx.facts, Some("worker-x"));
    assert_check(
        &r,
        "watcher.state",
        Some("worker-x"),
        Status::Warn,
        "no watcher",
    );
}

#[test]
fn messages_that_wait_too_long() {
    let fx = Fx::new();
    fx.message("inbox/worker-a", 1, "task", HOUR);
    fx.message("inbox/worker-a", 2, "task", HOUR * 3);
    fx.message("inbox/worker-a", 3, "info", HOUR * 3);
    fx.message("inbox/worker-b", 4, "task", Duration::from_secs(60));
    fx.message("inbox/worker-b/.processing", 5, "task", HOUR);
    fx.message("inbox/worker-c/.processing", 6, "task", HOUR * 3);
    let r = fx.run();
    let w = |id, name, part| assert_check(&r, id, Some(name), Status::Warn, part);
    w(
        "messages.unclaimed",
        "worker-a",
        "2 tasks unclaimed for 30 minutes",
    );
    w(
        "messages.claimed",
        "worker-c",
        "1 task claimed for 120 minutes",
    );
    assert_eq!(one(&r, "messages.unclaimed", None).status, Status::Warn);
    assert_eq!(one(&r, "messages.claimed", None).status, Status::Warn);
    assert!(!r.json().contains("SECRET"));
}

#[test]
fn info_and_results_that_wait_for_a_day() {
    let mut fx = Fx::new();
    fx.message("inbox/worker-a", 1, "info", HOUR * 25);
    fx.message("inbox/worker-a", 2, "result", HOUR * 30);
    fx.message("inbox/worker-a", 3, "info", HOUR * 23);
    fx.message("inbox/worker-a", 4, "task", HOUR * 30);
    fx.message("inbox/worker-b", 5, "result", HOUR * 23);
    // Without a type that can be read.
    fx.old(
        "root/inbox/worker-a/20261231T100000Z-lead-0007.json",
        "{ SECRET",
        HOUR * 26,
    );
    fx.message("inbox/worker-a", 8, "SECRET-TYPE", HOUR * 26);
    fx.message("inbox/worker-a", 9, "SECRET-TYPE", HOUR * 23);
    // Claimed ones are not counted.
    fx.message("inbox/worker-b/.processing", 6, "info", HOUR * 30);
    // The limit for tasks does not change the one for the rest.
    for minutes in ["30", "6000"] {
        fx.set(overdue::ENV_UNCLAIMED, minutes);
        let r = fx.run();
        assert_check(
            &r,
            "messages.unread",
            None,
            Status::Warn,
            "4 info, result or unreadable messages unclaimed for 24 hours or more, the oldest for 30 hours",
        );
        assert!(!r.json().contains("SECRET"));
        assert_eq!(
            one(&r, "messages.unread", None).subject.as_deref(),
            Some("worker-a")
        );
        let task = one(&r, "messages.unclaimed", None);
        if minutes == "30" {
            assert!(task.detail.starts_with("1 task "), "{task:?}");
        } else {
            assert_eq!(task.status, Status::Ok);
        }
    }
}

#[test]
fn a_held_claim_lock_does_not_matter() {
    let fx = Fx::new();
    fx.message("inbox/worker-a/.processing", 1, "task", HOUR * 3);
    let held = fsutil::open_lock_file(&fx.root().claim_lock("worker-a")).unwrap();
    held.lock().unwrap();
    let r = fx.run();
    assert_check(&r, "messages.claimed", None, Status::Warn, "1 task");
}

#[test]
fn the_limits_come_from_the_environment() {
    let mut fx = Fx::new();
    fx.message("inbox/worker-a", 1, "task", HOUR);
    fx.set(overdue::ENV_UNCLAIMED, "90");
    let r = fx.run();
    assert_check(&r, "messages.unclaimed", None, Status::Ok, "90 minutes");
}

#[test]
fn dead_letters_and_left_files() {
    let fx = Fx::new();
    fx.message("dlq/worker-a", 1, "task", HOUR);
    fx.write(
        "root/dlq/worker-a/20261231T100000Z-lead-0001.reason.json",
        "{}",
    );
    fx.write("root/dlq/worker-a/not-an-id.json", "{");
    fx.old("root/tmp/a.1.0001.tmp", "SECRET", HOUR * 2);
    fx.write("root/tmp/b.1.0001.tmp", "");
    let r = fx.run();
    assert_check(
        &r,
        "messages.dead",
        Some("worker-a"),
        Status::Warn,
        "1 dead letter, and 1 other file without a message ID",
    );
    let text = fix(&r, "messages.dead", Some("worker-a"));
    assert!(text.contains("cq list --as worker-a"), "{text}");
    assert!(text.contains("dlq/worker-a"), "{text}");
    assert!(text.contains("the only copy"), "{text}");
    assert!(text.contains("only the owner removes it"), "{text}");
    assert_check(&r, "messages.tmp", None, Status::Warn, "1 file left");
    let text = fix(&r, "messages.tmp", None);
    assert!(text.contains("the owner"), "{text}");
    assert!(text.contains("never a session"), "{text}");
    assert!(!r.json().contains("SECRET"));
}

#[test]
fn a_paused_queue_warns_and_is_checked() {
    let fx = Fx::new();
    fx.write("root/PAUSE", "");
    fx.message("inbox/worker-a", 1, "task", HOUR);
    let r = fx.run();
    assert_check(&r, "queue.pause", None, Status::Warn, "paused");
    assert_check(&r, "messages.unclaimed", None, Status::Warn, "1 task");
    assert!(!r.failed());
}

/// One warning per hold, next to the one for `PAUSE`, and the name that a
/// remote computer stopped is asleep.
#[test]
fn holds_of_remote_computers_warn() {
    let fx = Fx::new();
    let holds = |r: &Report| -> Vec<(String, String)> {
        r.checks()
            .iter()
            .filter(|c| c.id == "queue.pause" && c.status == Status::Warn)
            .map(|c| (c.detail.clone(), c.fix.clone().unwrap()))
            .collect()
    };
    let mac = "9f3a61c27d0e4b58a1c6f2093be47d15";
    let set = r#""by":"mac-admin","time":"2026-12-31T10:15:00Z","transfer_id":"5b0c1a52e4c94f0d8a6be3b1f9d2c847""#;
    fx.write(
        &format!("root/bridge/holds/{mac}.json"),
        &format!(r#"{{"computer":"mac",{set}}}"#),
    );
    fx.write(
        &format!("root/bridge/stops/{mac}/worker-a.json"),
        &format!(r#"{{{set},"reason":"asked by mac"}}"#),
    );
    let r = fx.run();
    let found = holds(&r);
    assert_eq!(found.len(), 1);
    assert!(found[0].0.contains("by=mac since=2026-12-31T10:15:00Z"));
    assert!(found[0].1.contains("cq remote lift mac"), "{}", found[0].1);
    assert_check(&r, "watcher.state", Some("worker-a"), Status::Ok, "asleep");
    assert!(!r.failed());

    fx.write("root/PAUSE", "");
    fx.write("root/bridge/holds/x.json", "");
    let found = holds(&fx.run());
    assert_eq!(found.len(), 3);
    assert!(found[0].0.contains("PAUSE exists"));
    assert!(
        found
            .iter()
            .any(|(detail, _)| detail.contains("by=? since=-"))
    );
}

#[test]
fn lock_states() {
    let fx = Fx::new();
    let other = Other::start();
    let hold = |name: &str, holder: &str, age: Duration| {
        let taken = timefmt::from_system_time(SystemTime::now() - age).unwrap();
        let taken = timefmt::rfc3339(taken);
        let id = format!("20261231T100000Z-{holder}-abcd");
        let text = json!({"lock": name, "id": id, "holder": holder, "by": holder, "taken": taken, "taken_local": taken, "for": "SECRET-PURPOSE"});
        fx.old(&format!("root/locks/{name}.lock"), &text.to_string(), age);
    };
    fx.watcher("worker-a", other.0.id(), Some(VERSION), Duration::ZERO);
    hold("live", "worker-a", Duration::from_secs(60));
    hold("stale", "worker-a", HOUR * 5);
    hold("orphan", "worker-b", HOUR);
    fx.old("root/locks/damaged.lock", "", HOUR);
    let r = fx.run();
    let c = |name, s, part| assert_check(&r, "locks.state", Some(name), s, part);
    c("live", Status::Ok, "held by worker-a");
    c("stale", Status::Warn, "stale");
    c("orphan", Status::Warn, "whose watcher has stopped");
    c("damaged", Status::Warn, "damaged");
    for (lock, holder) in [("stale", "worker-a"), ("orphan", "worker-b")] {
        let text = fix(&r, "locks.state", Some(lock));
        let release = format!("{holder} runs `cq lock release {lock} --as {holder}`");
        assert!(text.starts_with(&release), "{text}");
    }
    assert!(!r.json().contains("SECRET"));

    let r = run(&fx.facts, Some("worker-b"));
    assert_check(&r, "locks.state", None, Status::Warn, "worker-b");
}

#[test]
fn cq_on_path() {
    let mut fx = Fx::new();
    let mine = fx.facts.vars["PATH"].clone();
    let other = fx.dir.path().join("other");
    program_in(&other);
    fx.facts.vars.insert(
        "PATH",
        std::env::join_paths([other.clone(), PathBuf::from(&mine)]).unwrap(),
    );
    let r = fx.run();
    assert_check(&r, "cq.path", None, Status::Warn, "another file");
    let text = fix(&r, "cq.path", None);
    assert!(text.starts_with("nothing to do if you ran this copy on purpose"));
    assert!(!text.contains("remove"), "{text}");
    fx.facts.vars.insert(
        "PATH",
        std::env::join_paths([PathBuf::from(&mine), other]).unwrap(),
    );
    assert_check(&fx.run(), "cq.path", None, Status::Ok, "this program");
    fx.facts.vars.insert("PATH", OsString::new());
    assert_check(&fx.run(), "cq.path", None, Status::Warn, "no cq on PATH");
}

fn hook(event: &str, command: &str) -> String {
    json!({"env": {"TOKEN": "SECRET-TOKEN"},
           "hooks": {event: [{"hooks": [{"type": "command", "command": command}]}]}})
    .to_string()
}

#[test]
fn the_session_start_hook() {
    let fx = Fx::new();
    let id = "agents.claude_hook";
    fx.member("key-a", "worker-a");
    assert_check(&fx.run(), id, None, Status::Warn, "no SessionStart hook");
    for command in [
        "cq session-start",
        r#""C:\Program Files\cq\cq.exe" session-start"#,
        "/Users/me/.cargo/bin/cq session-start --debug",
        "if command -v cq >/dev/null 2>&1; then cq session-start; fi",
        r#"if [ -x "$HOME/.cargo/bin/cq" ]; then "$HOME/.cargo/bin/cq" session-start; fi"#,
        r"C:\Tools\cq\cq.exe session-start",
        "'/opt/my tools/cq' session-start||true",
        "(cq session-start)",
        r#"bash -c "cq session-start""#,
        r#"& "C:\Program Files (x86)\cq\CQ.EXE" session-start; exit 0"#,
        "echo cq session-start",
    ] {
        fx.write("home/.claude/settings.json", &hook("SessionStart", command));
        let r = fx.run();
        assert_check(&r, id, None, Status::Ok, "session-start");
        assert!(!r.json().contains("SECRET"));
    }
    // The program and its arguments apart.
    let args = json!({"hooks": {"SessionStart": [{"hooks": [
        {"type": "command", "command": "cq", "args": ["session-start"]}]}]}});
    fx.write("home/.claude/settings.json", &args.to_string());
    assert_check(&fx.run(), id, None, Status::Ok, "session-start");
    for command in [
        "other session-start",
        "cq list",
        "cq-top session-start",
        "bash ~/SECRET-SCRIPT.sh",
        "$CQ session-start",
        "cq session-started",
    ] {
        fx.write("home/.claude/settings.json", &hook("SessionStart", command));
        let r = fx.run();
        assert_check(&r, id, None, Status::Warn, "cannot tell");
        assert!(fix(&r, id, None).starts_with("nothing to do if one of them runs it"));
        assert!(!r.json().contains("SECRET"));
    }
    fx.write(
        "home/.claude/settings.json",
        &hook("Stop", "cq session-start"),
    );
    assert_check(&fx.run(), id, None, Status::Warn, "no SessionStart hook");
    fx.write("home/.claude/settings.json", "{ SECRET");
    let r = fx.run();
    assert_check(&r, id, None, Status::Warn, "not valid JSON");
    assert!(!r.json().contains("SECRET"));
}

#[test]
fn a_hook_that_may_not_run_is_not_ok() {
    let fx = Fx::new();
    let id = "agents.claude_hook";
    fx.member("key-a", "worker-a");
    let group = |matcher: Value, command: &str| {
        json!({"matcher": matcher,
               "hooks": [{"type": "command", "command": command}]})
    };
    let run = |groups: Value, off: bool| {
        let settings = json!({"disableAllHooks": off, "hooks": {"SessionStart": groups}});
        fx.write("home/.claude/settings.json", &settings.to_string());
        fx.run()
    };
    let ours = |matcher: Value| group(matcher, "cq session-start");
    for matcher in [
        "",
        "*",
        "startup",
        "startup|clear|compact|resume",
        "clear, startup",
    ] {
        let r = run(json!([ours(json!(matcher))]), false);
        assert_check(&r, id, None, Status::Ok, "runs `cq session-start`");
    }
    for (matcher, part, owner) in [
        (
            json!("clear|compact"),
            "leaves out `startup`",
            "the owner adds `startup`",
        ),
        (
            json!("startups"),
            "leaves out `startup`",
            "the owner adds `startup`",
        ),
        (json!("^start.*"), "not a plain list", "else the owner uses"),
        (
            json!(["startup"]),
            "not a plain list",
            "else the owner uses",
        ),
    ] {
        let r = run(json!([ours(matcher)]), false);
        assert_check(&r, id, None, Status::Warn, "cannot tell");
        assert_check(&r, id, None, Status::Warn, part);
        assert!(fix(&r, id, None).contains(owner), "{}", fix(&r, id, None));
    }
    // One group that covers it is enough, but only with the command.
    let both = json!([ours(json!("clear")), ours(json!("startup"))]);
    assert_check(&run(both.clone(), false), id, None, Status::Ok, "runs");
    let other = json!([ours(json!("clear")), group(json!("startup"), "bash x.sh")]);
    let r = run(other, false);
    assert_check(&r, id, None, Status::Warn, "leaves out `startup`");
    let r = run(both, true);
    assert_check(&r, id, None, Status::Warn, "`disableAllHooks` is true");
    assert!(fix(&r, id, None).starts_with("the owner removes"));
    assert_check(
        &run(json!([]), true),
        id,
        None,
        Status::Warn,
        "no SessionStart hook",
    );
    let r = fx.run();
    let text = fix(&r, id, None);
    assert!(text.starts_with("the owner adds the hook"), "{text}");

    // The Stop hook has no matcher, but can be off.
    let id = "agents.claude_idle_hook";
    fx.write("root/idle-alerts", "worker-a lead\n");
    for (off, status, part) in [
        (false, Status::Ok, "turn-end"),
        (true, Status::Warn, "`disableAllHooks` is true"),
    ] {
        let settings = json!({"disableAllHooks": off,
                              "hooks": {"Stop": [group(json!("clear"), "cq turn-end")]}});
        fx.write("home/.claude/settings.json", &settings.to_string());
        assert_check(&fx.run(), id, None, status, part);
    }
}

#[test]
fn the_idle_hook_counts_only_with_idle_alerts() {
    let fx = Fx::new();
    let id = "agents.claude_idle_hook";
    fx.write("root/idle-alerts", "# none\n\n");
    assert!(!fx.run().checks().iter().any(|c| c.id == id));
    fx.write("root/idle-alerts", "worker-a lead\n");
    assert_check(&fx.run(), id, None, Status::Warn, "no Stop hook");
    for command in [
        "cq turn-end",
        "if command -v cq >/dev/null 2>&1; then cq turn-end; fi",
    ] {
        fx.write("home/.claude/settings.json", &hook("Stop", command));
        assert_check(&fx.run(), id, None, Status::Ok, "turn-end");
    }
    fx.write("home/.claude/settings.json", &hook("Stop", "bash x.sh"));
    assert_check(&fx.run(), id, None, Status::Warn, "cannot tell");
}

#[test]
fn installed_skills_are_compared() {
    let fx = Fx::new();
    let check = |s, part| assert_check(&fx.run(), "agents.skills", Some("Codex"), s, part);
    check(Status::Ok, "not installed");
    let [(start, start_text), (stop, stop_text)] = SKILLS;
    let file = |name: &str| format!("home/.agents/skills/{name}/SKILL.md");
    fx.write(&file(start), &start_text.replace('\n', "\r\n"));
    check(Status::Warn, "cq-stop is not installed");
    let manual = stop_text.replacen("---\n", "---\ndisable-model-invocation: true\n", 1);
    fx.write(&file(stop), &manual);
    check(Status::Ok, "the same");
    fx.write(&file(stop), "an older text");
    check(Status::Warn, "cq-stop not the same");
}

#[test]
fn a_run_changes_nothing() {
    let fx = Fx::new();
    let other = Other::start();
    fx.watcher("worker-a", other.0.id(), Some("1.2.3"), Duration::ZERO);
    fx.member("key-b", "worker-b");
    fx.message("inbox/worker-b", 1, "task", HOUR);
    fx.message("inbox/worker-b/.processing", 2, "task", HOUR * 5);
    fx.message("dlq/worker-b", 3, "task", HOUR);
    fx.old("root/tmp/a.1.0001.tmp", "x", HOUR * 2);
    fx.old("root/locks/desktop.lock", "", HOUR);
    fx.write("root/config.toml", "tz = 'nowhere'\n");
    fx.write("root/PAUSE", "");
    // Folders made on demand stay missing.
    fs::remove_dir(fx.root().sleep_dir()).unwrap();
    let before = snapshot(fx.dir.path());
    let r = fx.run();
    assert!(r.summary().warn >= 6, "{}", r.text());
    assert_eq!(snapshot(fx.dir.path()), before);
}
