use std::fs;
use std::net::TcpListener;
#[cfg(windows)]
use std::process::Command;
use std::time::{Duration, SystemTime};

use cq::bridge::Folder;
use cq::bridge::fixtures::{
    MAC, RESULT_IN, TASK_IN, TASK_OUT, alias_list, answered_task, control_in_prepared, finished,
    in_state, result_in, result_in_prepared, result_note, task_in_prepared, task_out, value,
};
use cq::bridge::flags::{Hold, Stop};
use cq::bridge::incoming::Target;
use cq::bridge::outgoing::{Entry, State as Sent};
use cq::bridge::receipt::{Code, Outcome};
use cq::bridge::values::Time;
use cq::check::Check;

use super::*;
use crate::fixtures::{FP2, Setup, accept, edit, rules as with_nas};
use crate::init;
use crate::state::tests::example;

/// This computer as a test wants it, and no program is started for it.
pub fn facts(t: &Setup) -> Facts {
    Facts {
        own: (Some(t.root()), Source::Env),
        exe: Some(PathBuf::from("C:/Tools/cq-bridge.exe")),
        cq: installed(vec![1]),
        addresses: Ok(vec!["192.168.1.10".to_owned()]),
        firewall: firewall::Found::Unknown("a test".to_owned()),
    }
}

fn installed(formats: Vec<u64>) -> Installed {
    Installed::Known {
        path: PathBuf::from("C:/Tools/cq.exe"),
        version: "cq 1.19.0".to_owned(),
        formats,
    }
}

pub fn run_with(t: &Setup, facts: &Facts) -> Report {
    let report = run(&t.settings(), facts, None).unwrap();
    for c in report.checks() {
        let has_fix = c.fix.as_ref().is_some_and(|fix| !fix.is_empty());
        assert!(c.status == Status::Ok || has_fix, "{c:?}");
        // A text that was cut ends like this.
        assert!(!format!("{c:?}").contains('…'), "{c:?}");
    }
    report
}

fn look(t: &Setup) -> Report {
    run_with(t, &facts(t))
}

pub fn all<'a>(r: &'a Report, id: &str) -> Vec<&'a Check> {
    r.checks().iter().filter(|c| c.id == id).collect()
}

/// The only check with this name.
#[track_caller]
pub fn one<'a>(r: &'a Report, id: &str) -> &'a Check {
    match all(r, id).as_slice() {
        [one] => one,
        other => panic!("{id}: {other:?}"),
    }
}

/// It has a check `id` with this status and with `words` in its text or fix.
#[track_caller]
pub fn says(r: &Report, id: &str, status: Status, words: &str) {
    let all = all(r, id);
    let found = all.iter().any(|c| {
        let text = format!("{} {}", c.detail, c.fix.as_deref().unwrap_or_default());
        c.status == status && text.contains(words)
    });
    assert!(found, "no {status:?} {id} with {words:?} in {all:#?}");
}

const OK: Status = Status::Ok;
const WARN: Status = Status::Warn;
const FAIL: Status = Status::Fail;

/// A port of 127.0.0.1 that was free a moment ago.
pub fn free_port() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.local_addr().unwrap().port()
}

/// The example, where nothing leaves this computer: both addresses are
/// 127.0.0.1. Nobody listens for the Mac. It has no key.
pub fn at_home() -> (Setup, String) {
    let t = Setup::new();
    let text = edit(&t.pc(), "[\"192.168.1.10\"]", "[\"127.0.0.1\"]");
    let text = text.replace(
        "[\"127.0.0.1\"]\n",
        &format!("[\"127.0.0.1\"]\nport = {}\n", free_port()),
    );
    let text = edit(
        &text,
        "[\"192.168.1.20\"]\n",
        &format!("[\"127.0.0.1\"]\nport = {}\n", free_port()),
    );
    t.write_edited(&text);
    accept(&t, &text);
    (t, text)
}

fn rewrite(t: &Setup, name: &str, text: &str) {
    let path = t.root().join(name);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
}

#[test]
fn without_settings_it_says_how_to_start() {
    let dir = tempfile::tempdir().unwrap();
    let t = Setup::new();
    let settings = dir.path().join("none");
    let r = run(&settings, &facts(&t), None).unwrap();
    assert!(r.failed());
    says(&r, "settings.folder", FAIL, "CQ_CONFIG_DIR");
    says(&r, "key.match", FAIL, "cq-bridge init");
    says(&r, "rules.valid", FAIL, "cq-bridge init --name NAME");
    says(&r, "rules.waiting", FAIL, "nothing was ever accepted");
    for id in ["listen.address", "firewall", "queue.root"] {
        says(&r, id, WARN, "not checked");
    }
    says(&r, "listen.port", WARN, "were not tested");
    assert!(!settings.exists());
}

#[test]
fn a_good_setup_is_ok() {
    let (t, _) = at_home();
    t.update().unwrap();
    let args = init::Args {
        name: "pc".to_owned(),
        listen: vec!["127.0.0.1".to_owned()],
        port: None,
        root: t.root(),
    };
    // Its key, for a setup that has its rules.
    let other = Setup::new();
    init::run(&other.settings(), &args).unwrap();
    let keys = |t: &Setup| t.settings().join("keys");
    fs::rename(keys(&other), keys(&t)).unwrap();
    let r = look(&t);
    for id in [
        "key.access",
        "key.match",
        "rules.valid",
        "rules.accepted",
        "rules.waiting",
        "listen.address",
        "firewall",
        "queue.root",
        "queue.format",
        "queue.paused",
        "queue.stuck",
        "bridge.state",
        "listen.port",
    ] {
        assert_eq!(one(&r, id).status, OK, "{:?}", one(&r, id));
    }
    assert!(all(&r, "cq.version").iter().all(|c| c.status == OK));
    // The Mac is off.
    says(&r, "computer.reachable", FAIL, "on mac");
}

#[test]
fn others_with_access_to_the_settings_or_the_key_are_said() {
    let t = Setup::new();
    init::run(&t.settings(), &t.init()).unwrap();
    says(&look(&t), "key.access", OK, "only you");
    let text = fs::read(t.settings().join("keys/bridge.pem")).unwrap();
    t.replace_key("bridge-next.pem", &text);
    t.open_up(&t.settings().join("keys/bridge.pem"));
    let r = look(&t);
    says(&r, "key.access", FAIL, "cq-bridge key protect");
    // Nothing is claimed about a key that was not read.
    says(&r, "key.match", WARN, "was not checked");
    assert!(all(&r, "key.match").iter().all(|c| c.status != OK));
    let text = String::from_utf8(text).unwrap();
    let secret = text.lines().nth(1).unwrap();
    assert!(!r.text().contains(secret));

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let open = |mode| {
            let mode = fs::Permissions::from_mode(mode);
            fs::set_permissions(t.settings(), mode).unwrap();
            look(&t)
        };
        // Whatever mode this user gives to a new file.
        for file in [
            EDITED,
            "state",
            "state/bridge",
            "state/bridge/accepted.toml",
        ] {
            let file = t.settings().join(file);
            let mode = if file.is_dir() { 0o755 } else { 0o644 };
            if file.exists() {
                fs::set_permissions(&file, fs::Permissions::from_mode(mode)).unwrap();
            }
        }
        says(&open(0o755), "settings.folder", OK, "only you");
        says(&open(0o777), "settings.folder", WARN, "chmod 700 '");
        // The fix holds, also when a file is written again with such rights.
        let file = t.settings().join(EDITED);
        fs::set_permissions(&file, fs::Permissions::from_mode(0o664)).unwrap();
        says(&open(0o755), "settings.folder", WARN, "chmod 700 '");
        says(&open(0o700), "settings.folder", OK, "only you");
        // Outside the folder its rights do not help.
        let elsewhere = tempfile::tempdir().unwrap();
        let real = elsewhere.path().join("shared.toml");
        fs::rename(&file, &real).unwrap();
        std::os::unix::fs::symlink(&real, &file).unwrap();
        says(
            &open(0o700),
            "settings.folder",
            WARN,
            "in place of the link",
        );
    }
    #[cfg(windows)]
    {
        let icacls = |what: &[&str]| {
            let mut c = Command::new("icacls");
            let out = c.arg(t.settings()).args(what).output().unwrap();
            assert!(out.status.success(), "{out:?}");
        };
        let me = format!("{}:(OI)(CI)F", std::env::var("USERNAME").unwrap());
        icacls(&["/inheritance:r", "/grant:r", &me]);
        says(&look(&t), "settings.folder", OK, "only you");
        icacls(&["/grant", "*S-1-1-0:(OI)(CI)M"]);
        // Once, although every file in it has the same rights now.
        let r = look(&t);
        says(&r, "settings.folder", WARN, "Everyone can write there");
        assert_eq!(all(&r, "settings.folder").len(), 1);
    }
}

/// To take a right away from others does not help who could not look.
#[test]
fn a_file_whose_rights_cannot_be_read_has_its_own_fix() {
    let path = Path::new("/home/me/.cq");
    let (_, detail, fix) = write_access(path, path, Err(io::Error::other("no answer"))).unwrap();
    assert!(detail.contains("cannot tell who"), "{detail}");
    assert!(
        fix.contains("that you can open") && !fix.contains("chmod"),
        "{fix}"
    );
    assert!(write_access(path, path, Ok(None)).is_none());
}

#[test]
fn a_path_out_of_the_settings_folder_is_seen() {
    let t = Setup::new();
    init::run(&t.settings(), &t.init()).unwrap();
    assert!(!leads_out(&t.settings(), &t.settings()));
    assert!(!leads_out(&t.settings().join(EDITED), &t.settings()));
    assert!(leads_out(&t.root(), &t.settings()));
}

#[test]
fn a_path_is_one_word_of_a_command() {
    assert_eq!(for_shell("/a b/$(c)"), "'/a b/$(c)'");
    assert_eq!(for_shell("/it's"), r"'/it'\''s'");
}

#[test]
fn a_damaged_key_and_a_next_key_are_said() {
    let t = Setup::new();
    init::run(&t.settings(), &t.init()).unwrap();
    let key = t.settings().join("keys/bridge.pem");
    let text = fs::read(&key).unwrap();
    crate::keys::new(&t.settings(), None).unwrap();
    let r = look(&t);
    says(&r, "key.match", OK, "SHA256:");
    says(
        &r,
        "key.match",
        WARN,
        "cq-bridge computer key pc --add SHA256:",
    );
    t.replace_key("bridge.pem", &text[..text.len() / 2]);
    says(&look(&t), "key.match", FAIL, "bridge.pem");
}

#[test]
fn rules_that_wait_or_are_not_right_are_said() {
    let t = Setup::accepted();
    says(&look(&t), "rules.waiting", OK, "no change waits");
    t.write_edited(&with_nas(&t));
    let r = look(&t);
    says(&r, "rules.waiting", WARN, "cq-bridge accept");
    says(&r, "computer.reachable", WARN, "not in force yet");
    let nas = all(&r, "computer.reachable")[1];
    assert_eq!(nas.subject.as_deref(), Some("nas"));
    assert!(nas.detail.contains("not in force"));
    // Less than the accepted copy has.
    let less = edit(
        &t.pc(),
        "types = [\"task\", \"result\"]\n\n[[control]]",
        "types = [\"task\"]\n\n[[control]]",
    );
    t.write_edited(&less);
    says(&look(&t), "rules.saved", WARN, "start the bridge");
    t.write_edited("format = 1\nname = ");
    let r = look(&t);
    says(&r, "rules.valid", FAIL, "repair");
    says(&r, "listen.port", WARN, "has an error in line 2");
    assert!(all(&r, "rules.waiting").is_empty());

    t.write_edited(&t.pc());
    t.write_accepted_raw("format = 1\n");
    says(&look(&t), "rules.accepted", FAIL, "cq-bridge accept");

    t.write_accepted(&t.pc());
    t.update().unwrap();
    rewrite(&t, "bridge/names.json", "{");
    rewrite(&t, "bridge/remotes.json", "{");
    let r = look(&t);
    says(&r, "rules.removed", FAIL, "nothing is in force");
    says(&r, "queue.format", FAIL, "cannot be used");
}

#[test]
fn names_and_notes_of_check_are_there_too() {
    let t = Setup::accepted();
    t.update().unwrap();
    t.reserve("queue-admin");
    let text = t.pc();
    let text = text.split("[scopes]").next().unwrap();
    t.write_edited(text);
    let r = look(&t);
    says(&r, "rule.reserved", WARN, "another name");
    says(&r, "scope.note", WARN, "scope");
}

#[test]
fn an_address_that_is_not_here_is_a_fail() {
    let t = Setup::accepted();
    let mut f = facts(&t);
    says(&run_with(&t, &f), "listen.address", OK, "is an address");
    let here = |n: u8| (1..=n).map(|i| format!("10.0.0.{i}")).collect();
    f.addresses = Ok(here(8));
    let r = run_with(&t, &f);
    says(&r, "listen.address", FAIL, "10.0.0.6 and 2 more");
    says(
        &r,
        "listen.address",
        FAIL,
        "cq-bridge computer address pc --add",
    );
    f.addresses = Ok(Vec::new());
    says(&run_with(&t, &f), "listen.address", FAIL, "has no address");
    f.addresses = Err("no list".to_owned());
    says(&run_with(&t, &f), "listen.address", WARN, "no list");
}

#[test]
fn the_queue_root_must_be_a_queue_and_that_of_cq() {
    let t = Setup::accepted();
    let mut f = facts(&t);
    says(&run_with(&t, &f), "queue.root", OK, "local volume");
    let other = Setup::new();
    f.own = (Some(other.root()), Source::Env);
    let r = run_with(&t, &f);
    says(&r, "queue.root", WARN, "cq uses another queue");
    f.own = (Some(other.root()), Source::User);
    says(
        &run_with(&t, &f),
        "queue.root",
        WARN,
        "CQ_ROOT is not set here",
    );
    f.own = (None, Source::User);
    says(&run_with(&t, &f), "queue.root", WARN, "no queue root");
    fs::remove_dir_all(t.root().join("inbox")).unwrap();
    says(&run_with(&t, &f), "queue.root", FAIL, "queue_root");
    fs::remove_dir_all(t.root()).unwrap();
    says(&run_with(&t, &f), "queue.root", FAIL, "queue_root");
    assert!(!t.root().exists());
}

#[test]
fn a_cq_that_is_too_old_is_a_fail() {
    let t = Setup::accepted();
    t.update().unwrap();
    let with = |cq| run_with(&t, &Facts { cq, ..facts(&t) });
    let r = with(installed(vec![1]));
    says(&r, "cq.version", OK, "supports the bridge");
    says(&r, "queue.format", OK, "format 1");
    says(
        &with(installed(Vec::new())),
        "cq.version",
        FAIL,
        "update cq",
    );
    says(
        &with(installed(vec![7])),
        "queue.format",
        FAIL,
        "does not support",
    );
    says(
        &with(installed(vec![7])),
        "cq.version",
        FAIL,
        "with format 7, and this cq-bridge those with format 1",
    );
    says(
        &with(Installed::Missing),
        "cq.version",
        WARN,
        "no cq on the PATH",
    );
    let silent = Installed::Silent("cq".into(), "it did not end".to_owned());
    says(&with(silent), "cq.version", WARN, "it did not end");
}

#[test]
fn a_session_with_the_name_of_a_remote_one_is_said() {
    let t = Setup::accepted();
    t.update().unwrap();
    let inbox = t.root().join("inbox/mac-admin");
    fs::create_dir_all(&inbox).unwrap();
    says(&look(&t), "cq.version", WARN, "empty folder");
    let root = Root::at(t.root());
    let events = || -> Vec<String> {
        let older = queue::older(&root, &cq::bridge::names::Aliases::of(&root));
        older.unwrap().iter().map(queue::Older::event).collect()
    };
    assert_eq!(
        events(),
        ["empty inbox with a reserved name name=mac-admin"]
    );
    // A session that has not started yet.
    rewrite(&t, "members/key", "mac-admin\n");
    assert_eq!(events(), ["name in use by a local session name=mac-admin"]);
    says(&look(&t), "cq.version", FAIL, "another name");
    fs::remove_file(t.root().join("members/key")).unwrap();
    fs::create_dir_all(inbox.join("new")).unwrap();
    fs::write(inbox.join("new/20261231T101500Z-a-b-3f9a.json"), "{}").unwrap();
    says(&look(&t), "cq.version", FAIL, "another name");
    fs::create_dir_all(t.root().join("inbox/cq-bridge/new")).unwrap();
    fs::write(t.root().join("inbox/cq-bridge/new/a.json"), "{}").unwrap();
    says(&look(&t), "cq.version", FAIL, "the name of the bridge");
}

#[test]
fn a_running_watcher_without_bridge_support_is_a_fail() {
    let t = Setup::accepted();
    t.update().unwrap();
    let _worker = t.old_watcher("worker");
    let r = look(&t);
    says(&r, "cq.version", FAIL, "sees no hold");
    let text = r.text();
    assert!(text.contains("worker: its watcher is older"), "{text}");
}

/// Then nobody knows which watchers run.
#[test]
fn watchers_that_cannot_be_looked_at_are_not_ok() {
    let t = Setup::accepted();
    t.update().unwrap();
    let heartbeat = t.root().join("heartbeat");
    let _ = fs::remove_dir_all(&heartbeat);
    says(&look(&t), "cq.version", OK, "no running watcher");
    fs::write(&heartbeat, "").unwrap();
    says(&look(&t), "cq.version", WARN, "cannot be read");
    fs::remove_file(&heartbeat).unwrap();
    // No regular file.
    fs::create_dir_all(heartbeat.join("worker.pid")).unwrap();
    let r = look(&t);
    says(&r, "cq.version", WARN, "cannot be read");
    assert!(!r.text().contains("no running watcher"));
}

fn time_ago(seconds: i64) -> Time {
    let now = cq::timefmt::now();
    Time::from(now - Duration::from_secs(seconds.unsigned_abs()))
}

/// With the alias list of the example, so that its records are valid.
fn with_bridge() -> Setup {
    let t = Setup::new();
    t.write_edited(&t.pc());
    accept(&t, &t.pc());
    t.update().unwrap();
    let bridge = t.bridge();
    bridge.make_durable(&Folder::ALL).unwrap();
    bridge.write(&bridge.remotes(), &alias_list()).unwrap();
    t
}

fn put<T: cq::bridge::Record>(t: &Setup, folder: Folder, id: &str, record: &T) -> PathBuf {
    let bridge = t.bridge();
    let path = bridge.transfer(folder, &value("mac"), &value(id));
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    bridge.write(&path, record).unwrap();
    path
}

#[test]
fn a_pause_a_hold_and_a_stop_say_whose_they_are() {
    let t = with_bridge();
    says(&look(&t), "queue.paused", OK, "not paused");
    fs::write(t.root().join("PAUSE"), "").unwrap();
    let bridge = t.bridge();
    let hold = Hold {
        computer: value("mac"),
        by: "mac-admin".to_owned(),
        time: time_ago(300),
        transfer_id: value(TASK_IN),
    };
    // Also of one that is gone.
    let gone = "0".repeat(32);
    for (registration, computer) in [(MAC, "mac"), (&*gone, "nas")] {
        let hold = Hold {
            computer: value(computer),
            by: format!("{computer}-admin"),
            ..hold.clone()
        };
        bridge
            .write(&bridge.hold(&value(registration)), &hold)
            .unwrap();
    }
    let stop = Stop {
        by: "nas-admin".to_owned(),
        time: time_ago(7200),
        transfer_id: value(TASK_IN),
        reason: "asked by nas".to_owned(),
    };
    let dir = bridge.folder(Folder::Stops).join(&gone);
    fs::create_dir_all(&dir).unwrap();
    bridge.write(&dir.join("worker.json"), &stop).unwrap();
    let r = look(&t);
    says(&r, "queue.paused", WARN, "PAUSE");
    says(&r, "queue.paused", WARN, "cq remote lift mac");
    says(&r, "queue.paused", WARN, "cq remote lift nas");
    says(
        &r,
        "session.stopped",
        WARN,
        "nas, which is not in the rules any more asked for it",
    );
    says(&r, "session.stopped", WARN, "cq wake --as worker worker");
}

#[test]
fn what_waits_too_long_or_is_unclear_is_said() {
    let t = with_bridge();
    says(&look(&t), "queue.stuck", OK, "nothing waits");
    let queued = |entry: Entry, ago: i64| Entry {
        queued_at: time_ago(ago),
        expires_at: Time::from(cq::timefmt::now() + Duration::from_secs(20 * 3600)),
        ..entry
    };
    put(&t, Folder::Outbox, TASK_OUT, &queued(task_out(), 60));
    says(&look(&t), "queue.stuck", OK, "nothing waits");
    put(&t, Folder::Outbox, TASK_OUT, &queued(task_out(), 2 * 3600));
    says(&look(&t), "queue.stuck", WARN, "the oldest for 2 hours");
    put(
        &t,
        Folder::Outbox,
        TASK_OUT,
        &in_state(task_out(), Sent::Unclear),
    );
    put(&t, Folder::Held, RESULT_IN, &result_in());
    let r = look(&t);
    says(
        &r,
        "queue.stuck",
        WARN,
        "sent from here, with an unknown outcome: 1",
    );
    says(&r, "queue.stuck", WARN, "held and not in an inbox: 1");
    says(
        &r,
        "queue.stuck",
        WARN,
        "cq remote settle --outcome OUTCOME mac",
    );
    // No text of a message.
    let text = r.text();
    assert!(!text.contains(&task_out_subject()), "{text}");
}

fn task_out_subject() -> String {
    let value = serde_json::to_value(task_out()).unwrap();
    value["message"]["subject"].as_str().unwrap().to_owned()
}

#[test]
fn a_broken_file_is_a_fail_with_its_name() {
    let t = with_bridge();
    for (name, words) in [
        ("bridge/replay.json", "can arrive a second time"),
        ("bridge/receipts/x.json", "can then arrive a second time"),
        (
            "bridge/prepared/mac/x.json",
            "can then arrive a second time",
        ),
        ("bridge/outbox/mac/x.json", "no result"),
        ("bridge/sent/mac/x.json", "access"),
    ] {
        let path = t.root().join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, "{\"subject\": \"secret words\"}").unwrap();
        let r = look(&t);
        says(&r, "queue.stuck", FAIL, words);
        let file = path.file_name().unwrap().to_str().unwrap();
        says(&r, "queue.stuck", FAIL, file);
        assert!(!r.text().contains("secret words"));
        fs::remove_file(&path).unwrap();
    }
    // The line that it gives keeps the bound: nothing from before passes.
    let replay = t.bridge().replay();
    fs::write(&replay, "{").unwrap();
    let before = Time::from(cq::timefmt::now());
    let fix = all(&look(&t), "queue.stuck")[0].fix.clone().unwrap();
    let line = &fix[fix.find("{\"time").unwrap()..=fix.find('}').unwrap()];
    fs::write(&replay, line).unwrap();
    let saved = cq::bridge::read::<cq::bridge::incoming::Replay>(&replay).unwrap();
    assert!(saved.time >= before);
    says(&look(&t), "queue.stuck", OK, "nothing waits");
    for n in 0..13 {
        rewrite(&t, &format!("bridge/outbox/mac/{n}.json"), "{");
    }
    let r = look(&t);
    assert_eq!(all(&r, "queue.stuck").len(), 11);
    says(&r, "queue.stuck", FAIL, "3 more files");
}

/// Every session can write in `bridge/stops/`, and a fix is run as it is.
#[test]
fn a_name_from_a_file_gets_in_no_command_unchecked() {
    let t = with_bridge();
    let folder = format!("bridge/stops/{MAC}");
    rewrite(&t, &format!("{folder}/worker.json"), "{");
    rewrite(&t, &format!("{folder}/a & calc.json"), "{");
    let r = look(&t);
    says(&r, "queue.stuck", FAIL, "cq wake --as worker worker");
    let fixes = all(&r, "queue.stuck")
        .into_iter()
        .map(|c| c.fix.clone().unwrap());
    let fixes: Vec<String> = fixes.collect();
    assert_eq!(fixes.len(), 2);
    assert!(fixes.iter().all(|f| !f.contains("calc")), "{fixes:?}");
    // The folder of a computer is no name of a session.
    let t = with_bridge();
    let root = Root::at(t.root());
    let troubles = remote::Troubles {
        broken: vec![(t.root().join(folder), "access denied".to_owned())],
        ..remote::Troubles::default()
    };
    let mut r = Report::new("test", "1");
    let scope = Scope { only: None };
    queue::stuck(&mut r, Some(&root), &troubles, &t.read(), false, &scope);
    says(&r, "queue.stuck", FAIL, "access to it");
    assert!(!r.text().contains("cq wake"));
}

/// The cases in which the recovery stops, each with the file that is named.
#[test]
fn a_transfer_that_cannot_be_finished_names_the_file() {
    // What is normal while nothing runs is not said.
    let t = with_bridge();
    put(&t, Folder::Prepared, TASK_IN, &task_in_prepared());
    says(&look(&t), "queue.stuck", OK, "nothing waits");

    type Case = (&'static str, fn(&Setup) -> PathBuf);
    let cases: [Case; 4] = [
        ("a message from it", |t| {
            let path = t.bridge().receipt(&value(TASK_IN));
            fs::write(&path, "{").unwrap();
            put(t, Folder::Prepared, TASK_IN, &task_in_prepared());
            path
        }),
        ("a control command from it", |t| {
            let record = control_in_prepared();
            let path = t.bridge().receipt(&record.transfer_id);
            fs::write(&path, "{").unwrap();
            let id = record.transfer_id.as_str().to_owned();
            put(t, Folder::Prepared, &id, &record);
            path
        }),
        ("a message from it", |t| {
            put(
                t,
                Folder::Prepared,
                RESULT_IN,
                &result_in_prepared(Target::Held),
            );
            let mut other = result_in();
            other.message.id = "20261231T101501Z-mac-admin-ffff".to_owned();
            put(t, Folder::Held, RESULT_IN, &other)
        }),
        // An earlier answer to the same task is unclear, and its record is
        // broken.
        ("a message from it", |t| {
            let mut note = result_note(true);
            note.transfer_id = value(TASK_IN);
            put(
                t,
                Folder::Sent,
                TASK_OUT,
                &answered_task(Sent::Stored, Some(note)),
            );
            put(
                t,
                Folder::Prepared,
                RESULT_IN,
                &result_in_prepared(Target::Inbox),
            );
            let path = t.bridge().receipt(&value(TASK_IN));
            fs::write(&path, "{").unwrap();
            path
        }),
    ];
    for (i, (what, make)) in cases.into_iter().enumerate() {
        let t = with_bridge();
        let path = make(&t);
        let r = look(&t);
        let all = all(&r, "queue.stuck");
        let found = all.iter().find(|c| c.detail.starts_with(what));
        let found = found.unwrap_or_else(|| panic!("case {i}: {all:#?}"));
        assert_eq!(found.status, FAIL);
        let fails = all.iter().filter(|c| c.status == FAIL).count();
        assert_eq!(fails, 1, "case {i}: two fixes for one file");
        let file = path.file_name().unwrap().to_str().unwrap();
        assert!(found.detail.contains(file), "case {i}: {found:?}");
        // The start of a bridge looks at it too when its computer is gone.
        let text = t.pc();
        t.write_edited(&text[..text.find("[computers.").unwrap()]);
        says(&look(&t), "queue.stuck", FAIL, file);
    }
}

/// Only a running bridge had its time to finish one.
#[test]
fn a_transfer_that_stays_while_the_bridge_runs_is_a_fail() {
    let t = with_bridge();
    let path = put(&t, Folder::Prepared, TASK_IN, &task_in_prepared());
    let files = t.read();
    let root = Root::at(t.root());
    let stuck = |is_running| {
        let mut r = Report::new("test", "1");
        let scope = Scope { only: None };
        queue::stuck(
            &mut r,
            Some(&root),
            &remote::troubles(&root),
            &files,
            is_running,
            &scope,
        );
        r
    };
    says(&stuck(true), "queue.stuck", OK, "nothing waits");
    let file = fs::File::options().write(true).open(&path).unwrap();
    file.set_modified(SystemTime::now() - Duration::from_secs(600))
        .unwrap();
    drop(file);
    says(&stuck(true), "queue.stuck", FAIL, "bridge.log");
    says(&stuck(false), "queue.stuck", OK, "nothing waits");
    // It is finished.
    let done = finished(task_in_prepared(), Outcome::Unclear, Some(Code::Crash));
    let bridge = t.bridge();
    bridge
        .write(&bridge.receipt(&value(TASK_IN)), &done)
        .unwrap();
    fs::remove_file(path).unwrap();
    says(
        &stuck(true),
        "queue.stuck",
        WARN,
        "received here, with an unknown outcome: 1",
    );
}

#[test]
fn a_running_bridge_answers_for_itself() {
    let t = Setup::accepted();
    t.update().unwrap();
    let bridge = t.bridge();
    let lock = cq::bridge::locks::bridge(&bridge).unwrap();
    // As in the first seconds of a bridge.
    let r = look(&t);
    says(&r, "bridge.state", WARN, "has just started");
    says(&r, "bridge.state", WARN, "run cq-bridge doctor again");
    assert!(all(&r, "listen.port").is_empty());
    fs::write(bridge.state(), "{").unwrap();
    says(&look(&t), "bridge.state", FAIL, "is damaged");
    let mut state = example();
    state.pid = std::process::id();
    state.updated = time_ago(0);
    state.write(&bridge).unwrap();
    let before = t.content();
    let r = look(&t);
    says(&r, "bridge.state", OK, "no test connection was made");
    says(&r, "listen.port", OK, "the bridge listens there");
    says(&r, "rules.saved", OK, "no removal");
    says(&r, "computer.accepts-us", OK, "accepted this computer");
    assert!(all(&r, "computer.reachable").is_empty());
    assert!(before == t.content(), "a file has changed");

    state.rules.removal_not_saved = true;
    state.rules.problem = Some("nothing is accepted yet".to_owned());
    state.write(&bridge).unwrap();
    let r = look(&t);
    says(&r, "rules.saved", FAIL, "full disk");
    says(&r, "bridge.state", FAIL, "nothing is in force in it");
    // What it said some time ago says nothing about now.
    state.updated = time_ago(60);
    state.write(&bridge).unwrap();
    let r = look(&t);
    says(&r, "bridge.state", FAIL, "it hangs");
    for id in ["listen.port", "rules.saved", "computer.connection"] {
        assert!(all(&r, id).is_empty(), "{id}");
    }
    drop(lock);
    says(&look(&t), "bridge.state", OK, "no bridge runs");
}

#[test]
fn one_computer_can_be_asked_for() {
    let t = with_bridge();
    t.write_edited(&with_nas(&t));
    accept(&t, &with_nas(&t));
    let ask = |name: &str| run(&t.settings(), &facts(&t), Some(&value(name)));
    let subjects = |r: Report| -> Vec<String> {
        let checks = r.checks().iter().filter(|c| c.group == "Computers");
        checks.filter_map(|c| c.subject.clone()).collect()
    };
    assert_eq!(subjects(look(&t)), ["mac", "nas"]);
    assert_eq!(subjects(ask("nas").unwrap()), ["nas"]);
    let one = ask("nas").unwrap();
    says(&one, "queue.stuck", OK, "nothing of nas waits");
    let e = ask("other").err().unwrap();
    assert_eq!(e.code, exit::NOT_FOUND);
    // Then nobody knows which ones there are.
    t.write_edited("format = ");
    assert!(ask("other").unwrap().failed());
}

/// Every file and folder stays as it was, in a setup with something to say
/// in each part.
#[test]
fn it_changes_nothing() {
    let (t, text) = at_home();
    t.update().unwrap();
    put(
        &t,
        Folder::Outbox,
        TASK_OUT,
        &in_state(task_out(), Sent::Unclear),
    );
    rewrite(&t, "PAUSE", "");
    rewrite(&t, "bridge/replay.json", "{");
    t.write_edited(&text.replace(crate::fixtures::MAC_KEY, FP2));
    let times = || -> Vec<(PathBuf, SystemTime)> {
        let all = t.content().into_iter();
        let time = |p: &PathBuf| p.metadata().unwrap().modified().unwrap();
        all.map(|(p, _)| (p.clone(), time(&p))).collect()
    };
    let before = (t.content(), times());
    assert!(look(&t).failed());
    assert!(before == (t.content(), times()), "something has changed");
}
