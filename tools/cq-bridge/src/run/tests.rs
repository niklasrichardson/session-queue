//! The loop, one look at a time. `tests/run.rs` has the real program.

use std::io;
use std::net::TcpListener;

use cq::bridge::fixtures::{
    QUEUED, TASK_IN, TASK_IN_ID, finished, task_in, task_in_prepared, task_out, value,
};
use cq::bridge::incoming::Finished;
use cq::bridge::outgoing::Entry;
use cq::bridge::receipt::{Code, Outcome};
use cq::bridge::values::ComputerName;
use cq::bridge::{self, file_bytes, outgoing};
use cq::faults::{Disk, Step};
use cq::message::MsgType;
use cq::root::message_file;

use super::*;
use crate::files::EDITED;
use crate::fixtures::{Setup, as_accepted, edit};
use crate::init;
use crate::net::{Caller, Queue, Request};
use crate::wire::{Frame, Query, QueryKind};

/// Much longer than anything here takes, also on a slow computer.
const LONG: Duration = Duration::from_secs(60);

#[track_caller]
fn until(mut is_done: impl FnMut() -> bool) {
    let start = Instant::now();
    while !is_done() {
        assert!(start.elapsed() < LONG, "it does not happen");
        sleep(Duration::from_millis(5));
    }
}

/// A port that nobody had a moment ago.
fn free_port() -> u16 {
    let socket = TcpListener::bind("127.0.0.1:0").unwrap();
    socket.local_addr().unwrap().port()
}

/// The example for the PC, with both computers on 127.0.0.1. Nobody answers
/// at the port of the Mac.
fn local(setup: &Setup) -> String {
    let text = setup.pc();
    let listen = format!("addresses = [\"127.0.0.1\"]\nport = {}", free_port());
    let text = edit(&text, "addresses = [\"192.168.1.10\"]", &listen);
    let mac = format!("addresses = [\"127.0.0.1\"]\nport = {}", free_port());
    edit(&text, "addresses = [\"192.168.1.20\"]", &mac)
}

/// A setup with a key, and its rules, which are not accepted.
fn prepared() -> (Setup, String) {
    let setup = Setup::new();
    init::run(&setup.settings(), &setup.init()).unwrap();
    let text = local(&setup);
    setup.write_edited(&text);
    (setup, text)
}

fn start(setup: &Setup) -> Result<Option<Running>> {
    Running::start(&setup.settings(), Some(&setup.root()))
}

/// The same, with everything accepted and one look done.
fn running() -> (Setup, String, Running) {
    let (setup, text) = prepared();
    setup.write_accepted(&text);
    let mut running = start(&setup).unwrap().expect("something is accepted");
    running.look();
    (setup, text, running)
}

/// The same, when nothing is new any more. The second look finds the files
/// that the first one wrote.
fn at_rest() -> (Setup, String, Running) {
    let (setup, text, mut running) = running();
    running.look();
    (setup, text, running)
}

fn log(setup: &Setup) -> String {
    fs::read_to_string(setup.bridge().log()).unwrap()
}

/// The lines about the rules, without the time.
fn changes(setup: &Setup) -> Vec<String> {
    let log = log(setup);
    let events = log.lines().filter_map(|l| l.split_once(' '));
    let changes = events.filter_map(|(_, event)| event.strip_prefix("rules changed "));
    changes.map(str::to_owned).collect()
}

fn state(setup: &Setup) -> State {
    State::read(&setup.bridge()).unwrap()
}

/// Put a task for `mac-admin` into the outbox, by the accepted copy. It has
/// this digit in its ID.
fn put(setup: &Setup, digit: &str) -> PathBuf {
    let session = setup.read_accepted().sessions["mac-admin"]
        .registration
        .clone();
    let now = timefmt::now();
    let mut entry = task_out();
    entry.transfer_id = value(&digit.repeat(32));
    entry.registration = session.unwrap();
    entry.queued_at = now.into();
    entry.expires_at = (now + Duration::from_secs(3600)).into();
    let bridge = setup.bridge();
    bridge
        .make_durable(&[Folder::Outbox, Folder::Sent, Folder::Tmp])
        .unwrap();
    let path = bridge.transfer(Folder::Outbox, &mac(), &entry.transfer_id);
    bridge.write(&path, &entry).unwrap();
    path
}

fn has_dialled(running: &Running) -> bool {
    let status = running.network.status();
    let mac = status.computers.get(&mac());
    mac.is_some_and(|c| c.last_dial.is_some())
}

fn mac() -> ComputerName {
    ComputerName::try_from("mac".to_owned()).unwrap()
}

fn without_result(text: &str) -> String {
    let from = "from = \"mac-admin\"\nto = \"queue-admin\"\ntypes = [";
    edit(
        text,
        &format!("{from}\"task\", \"result\"]"),
        &format!("{from}\"task\"]"),
    )
}

/// What `mac-admin` may send to `queue-admin` by the rules in force.
fn types(running: &Running) -> Vec<MsgType> {
    let rules = running.in_force.as_ref().expect("something is in force");
    let allow = rules.allow.iter().find(|a| a.from == "mac-admin");
    allow.unwrap().types.to_vec()
}

#[track_caller]
fn assert_stands_still(setup: &Setup, running: &Running, why: &str) {
    assert!(running.in_force.is_none());
    until(|| running.network.status().listening.is_empty());
    let problem = state(setup).rules.problem.expect("there is a problem");
    assert!(problem.contains(why), "{problem}");
}

#[test]
fn nothing_is_written_before_the_first_accept() {
    let (setup, text) = prepared();
    let before = setup.content();
    assert!(start(&setup).unwrap().is_none());
    assert!(setup.content() == before);
    setup.write_accepted(&text);
    assert!(start(&setup).unwrap().is_some());
}

#[test]
fn it_does_not_start_without_a_key_that_can_be_used() {
    let (setup, text) = prepared();
    setup.write_accepted(&text);
    let (settings, root) = (setup.settings(), setup.root());
    let key = settings.join("keys").join(keys::CURRENT);
    let before = setup.content();
    setup.open_up(&key);
    let e = until_stopped(&settings, Some(&root)).unwrap_err();
    assert_eq!(e.code, exit::REFUSED, "{e:?}");
    assert!(setup.content() == before);
    fs::remove_file(&key).unwrap();
    let e = until_stopped(&settings, Some(&root)).unwrap_err();
    assert_eq!(e.code, exit::INVALID, "{e:?}");
    assert!(!setup.bridge().dir().exists());
}

#[test]
fn it_does_not_start_without_an_accepted_copy_and_root_that_can_be_used() {
    let (setup, text) = prepared();
    setup.write_accepted_raw("format = 1\nsecret");
    let e = start(&setup).err().expect("the copy is damaged");
    assert!(
        e.code == exit::INVALID && !e.message.contains("secret"),
        "{e:?}"
    );
    setup.write_accepted(&text);
    let hidden = setup.root().with_extension("hidden");
    fs::rename(setup.root(), &hidden).unwrap();
    let e = start(&setup).err().expect("the root is away");
    assert_eq!(e.code, exit::INVALID, "{e:?}");
    assert!(!setup.root().exists());
}

#[test]
fn a_folder_that_cannot_be_used_ends_the_start() {
    let (setup, text) = prepared();
    setup.write_accepted(&text);
    fs::write(setup.bridge().dir(), "a file").unwrap();
    let e = start(&setup).err().expect("there is no folder");
    assert_eq!(e.code, exit::ERROR, "{e:?}");
}

#[test]
fn a_second_bridge_is_refused_and_a_short_look_is_not_one() {
    let (setup, _, running) = running();
    let e = start(&setup).err().expect("the first one runs");
    assert!(
        e.code == exit::REFUSED && e.message.contains("runs already"),
        "{e:?}"
    );
    running.stop("a test");

    let result = setup.during_a_short_look(|| start(&setup));
    assert!(result.unwrap().is_some());
}

/// `status` would show it as that of the new one.
#[test]
fn the_state_of_an_earlier_bridge_goes_at_the_start() {
    let (setup, _, running) = running();
    running.stop("a test");
    assert!(setup.bridge().state().exists());
    let _new = start(&setup).unwrap().unwrap();
    assert!(!setup.bridge().state().exists());
    assert!(!log(&setup).contains("state failed"));
}

#[test]
fn what_is_accepted_is_in_force_and_shown() {
    let (setup, _, mut running) = running();
    assert_eq!(changes(&setup), ["in-force=yes waiting=0"]);
    // It listens, and it dials when something is to be sent.
    put(&setup, "a");
    until(|| {
        running.look();
        let state = state(&setup);
        let dial = state.computers["mac"].last_dial.clone();
        state.listening.iter().any(|l| l.problem.is_none())
            && dial.is_some_and(|d| d.problem.is_some())
    });
    let now = state(&setup);
    assert_eq!(now.rules, state::Rules::default());
    assert_eq!(now.pid, std::process::id());
    assert!(!now.computers["mac"].outgoing && now.replay.is_none());
    assert!(setup.bridge().remotes().exists());
    let log = log(&setup);
    assert!(log.contains(" bridge started version="), "{log}");
    assert!(log.contains(" listen open address=127.0.0.1 "), "{log}");
    assert!(log.contains(" out connect failed computer=mac "), "{log}");
}

/// A look at files that stay the same writes and logs nothing.
#[test]
fn without_a_change_no_file_is_written() {
    let (setup, _, mut running) = running();
    // It finds what the first one has written.
    running.look();
    assert!(running.next == Next::Nothing);
    let bridge = setup.bridge();
    let paths = [setup.accepted_path(), bridge.names(), bridge.remotes()];
    let old = SystemTime::now() - Duration::from_secs(3600);
    for path in &paths {
        fsutil::set_modified(path, old).unwrap();
    }
    running.look();
    running.look();
    for path in &paths {
        let age = fsutil::modified(path).unwrap();
        assert!(age.elapsed().unwrap() > LONG, "{}", path.display());
    }
    assert_eq!(changes(&setup).len(), 1);
}

#[test]
fn a_removal_by_hand_counts_at_once_and_only_accept_brings_it_back() {
    let (setup, text, mut running) = running();
    setup.write_edited(&without_result(&text));
    running.look();
    assert_eq!(types(&running), [MsgType::Task]);
    let accepted = setup.read_accepted();
    assert_eq!(accepted.allow[0].types.len(), 1);

    setup.write_edited(&text);
    running.look();
    assert_eq!(types(&running), [MsgType::Task]);
    assert_eq!(state(&setup).rules.waiting, 1);

    // What `accept` does.
    setup.write_accepted(&text);
    setup.raise_revision();
    running.look();
    assert_eq!(types(&running).len(), 2);
    assert_eq!(
        changes(&setup),
        [
            "in-force=yes waiting=0",
            "in-force=reduced waiting=0",
            "in-force=same waiting=1",
            "in-force=changed waiting=0"
        ]
    );
}

#[test]
fn a_broken_rules_file_stops_everything_until_it_is_repaired() {
    let (setup, text, mut running) = running();
    let accepted = fs::read(setup.accepted_path()).unwrap();
    setup.write_edited(&edit(&text, "[scopes]", "secret"));
    running.look();
    assert_stands_still(&setup, &running, "bridge.toml has an error in line ");
    assert!(state(&setup).rules.rules_problem.is_some());
    fs::remove_file(setup.settings().join(EDITED)).unwrap();
    running.look();
    assert_stands_still(&setup, &running, "bridge.toml does not exist");
    assert!(fs::read(setup.accepted_path()).unwrap() == accepted);

    setup.write_edited(&text);
    running.look();
    assert!(running.in_force.is_some());
    assert_eq!(state(&setup).rules, state::Rules::default());
    until(|| {
        running
            .network
            .status()
            .listening
            .iter()
            .any(|l| l.state.is_ok())
    });
    let changes = changes(&setup);
    assert_eq!(changes.len(), 4, "{changes:?}");
    assert!(changes[1].starts_with("in-force=none waiting=0 problem=\"bridge.toml has"));
    assert_eq!(changes[3], "in-force=yes waiting=0");
    assert!(!log(&setup).contains("secret"));
}

#[test]
fn a_computer_that_goes_and_comes_is_dialled_again() {
    let (setup, text, mut running) = running();
    put(&setup, "a");
    running.look();
    until(|| has_dialled(&running));
    // All that is left is the head.
    let end = text.find("[computers.mac]").unwrap();
    setup.write_edited(&text[..end]);
    running.look();
    assert!(running.network.status().computers.is_empty());
    assert!(state(&setup).computers.is_empty());

    setup.write_edited(&text);
    setup.write_accepted_raw(
        &as_accepted(&text).replace("registration = \"0", "registration = \"1"),
    );
    setup.raise_revision();
    running.look();
    assert!(
        running
            .in_force
            .as_ref()
            .unwrap()
            .computers
            .contains_key(&mac())
    );
    // The first entry was for the computer that went.
    put(&setup, "b");
    running.look();
    until(|| has_dialled(&running));
}

/// Also after a start: nobody has to be reached for nothing.
#[test]
fn without_anything_to_send_nobody_is_dialled() {
    let (setup, text, mut running) = running();
    until(|| {
        let listening = running.network.status().listening;
        listening.iter().any(|l| l.state.is_ok())
    });
    running.look();
    assert!(!has_dialled(&running));
    // One that the rules do not let go, and one that `cq` has held back.
    let rule = "from = \"queue-admin\"\nto = \"mac-admin\"\ntypes = [\"task\", ";
    setup.write_edited(&edit(&text, rule, &rule.replace("\"task\", ", "")));
    let path = put(&setup, "a");
    running.look();
    running.look();
    sleep(Duration::from_millis(200));
    assert!(!has_dialled(&running));
    let entry = bridge::read::<Entry>(&path).unwrap();
    assert_eq!(entry.code, Some(Code::NoRule));
    assert_eq!(entry.tries, 0);
}

/// An entry that the last bridge has left leads to a call too.
#[test]
fn what_waits_at_the_start_is_sent() {
    let (setup, text) = prepared();
    setup.write_accepted(&text);
    let path = put(&setup, "a");
    let mut running = start(&setup).unwrap().unwrap();
    running.look();
    until(|| has_dialled(&running));
    // Nobody was there, so there was no attempt.
    assert_eq!(bridge::read::<Entry>(&path).unwrap().tries, 0);
}

#[test]
fn old_sent_entries_are_deleted_and_counted() {
    let (setup, text) = prepared();
    setup.write_accepted(&text);
    let path = put(&setup, "a");
    let bridge = setup.bridge();
    let mut entry = bridge::read::<Entry>(&path).unwrap();
    fs::remove_file(path).unwrap();
    entry.state = outgoing::State::Expired;
    entry.noticed = true;
    for (digit, days) in [("a", 13), ("b", 15)] {
        entry.transfer_id = value(&digit.repeat(32));
        let at = timefmt::now() - Duration::from_secs(days * 24 * 3600);
        entry.finished_at = Some(at.into());
        let path = bridge.transfer(Folder::Sent, &mac(), &entry.transfer_id);
        bridge.write(&path, &entry).unwrap();
    }
    start(&setup).unwrap().unwrap().look();
    let sent = bridge.folder(Folder::Sent).join("mac");
    assert_eq!(fsutil::json_stems(&sent, |_| true), ["a".repeat(32)]);
    assert!(log(&setup).contains(" sent entries deleted count=1\n"));
}

#[test]
fn a_new_listen_port_is_used_at_once() {
    let (setup, text, mut running) = running();
    let port = |running: &Running| running.network.status().listening.first().map(|l| l.port);
    until(|| port(&running).is_some());
    let old = format!("port = {}", port(&running).unwrap());
    let new = free_port();
    let text = edit(&text, &old, &format!("port = {new}"));
    setup.write_edited(&text);
    setup.write_accepted(&text);
    setup.raise_revision();
    running.look();
    until(|| port(&running) == Some(new));
}

#[test]
fn a_lost_or_damaged_accepted_copy_stops_everything() {
    let (setup, text, mut running) = running();
    setup.write_accepted_raw("format = 1\nsecret");
    running.look();
    assert_stands_still(&setup, &running, "the accepted copy has an error in line 2");
    assert!(state(&setup).rules.accepted_problem.is_some());
    fs::remove_file(setup.accepted_path()).unwrap();
    running.look();
    assert_stands_still(&setup, &running, NOTHING_ACCEPTED);
    setup.write_accepted(&text);
    running.look();
    assert!(running.in_force.is_some());
    assert!(!log(&setup).contains("secret"));
}

#[test]
fn an_accepted_copy_that_the_queue_does_not_follow_stops_everything() {
    let (setup, text, mut running) = running();
    let other = as_accepted(&text).replace(crate::fixtures::COPY, &"9".repeat(32));
    setup.write_accepted_raw(&other);
    running.look();
    assert!(running.in_force.is_none());
    assert_eq!(
        setup.read_accepted().stamp.unwrap().id.as_str(),
        "9".repeat(32)
    );
}

/// Nothing is written in either of the two, but a removal is saved.
#[test]
fn another_queue_root_needs_a_restart() {
    let (setup, text, mut running) = running();
    let root = setup.root().display().to_string().replace('\\', "/");
    let other = format!("{root}-2");
    Root::at(other.clone().into()).init().unwrap();
    let text = text.replace(&root, &other);
    setup.write_edited(&text);
    setup.write_accepted(&text);
    let accepted = fs::read(setup.accepted_path()).unwrap();
    running.look();
    assert_stands_still(&setup, &running, "another one now");
    assert!(fs::read(setup.accepted_path()).unwrap() == accepted);
    let other = Bridge::of(&Root::at(other.into()));
    setup.write_edited(&without_result(&text));
    running.look();
    assert_stands_still(&setup, &running, "another one now");
    setup.write_edited(&text);
    running.look();
    assert!(!other.dir().exists());

    running.stop("a test");
    let mut new = start(&setup).unwrap().unwrap();
    new.look();
    assert!(types(&new) == [MsgType::Task] && other.state().exists());
}

#[test]
fn a_queue_root_that_goes_and_comes_back() {
    let (setup, _, mut running) = running();
    // Windows keeps a folder in place while a file in it is open.
    let ready = setup.root().join("format");
    let ready = if ready.exists() {
        ready
    } else {
        setup.root().join("inbox")
    };
    let hidden = setup.settings().join("hidden");
    fs::rename(&ready, &hidden).unwrap();
    running.look();
    assert_stands_still(&setup, &running, EDITED);
    fs::rename(&hidden, &ready).unwrap();
    running.look();
    assert!(running.in_force.is_some());
}

/// Meanwhile the removals are saved once, not every second.
#[test]
fn an_accepted_root_that_is_away_costs_no_writes() {
    let (setup, text, mut running) = running();
    let root = setup.root().display().to_string().replace('\\', "/");
    let other = format!("{root}-2");
    Root::at(other.clone().into()).init().unwrap();
    setup.write_edited(&without_result(&text).replace(&root, &other));
    let (inbox, hidden) = (setup.root().join("inbox"), setup.root().join("hidden"));
    fs::rename(&inbox, &hidden).unwrap();
    running.look();
    assert_stands_still(&setup, &running, "the accepted queue root ");
    let path = setup.accepted_path();
    assert_eq!(setup.read_accepted().allow[0].types.len(), 1);
    running.look();
    let old = SystemTime::now() - Duration::from_secs(3600);
    fsutil::set_modified(&path, old).unwrap();
    running.look();
    let age = fsutil::modified(&path).unwrap().elapsed().unwrap();
    assert!(age > LONG);
    fs::rename(&hidden, &inbox).unwrap();
    running.look();
    assert_eq!(types(&running), [MsgType::Task]);
}

#[test]
fn a_new_key_is_used_and_a_damaged_one_stops_everything() {
    let (setup, _, mut running) = running();
    let settings = setup.settings();
    let first = running.identity.clone().unwrap();
    running.look();
    assert!(Arc::ptr_eq(&first, running.identity.as_ref().unwrap()));

    keys::new(&settings, None).unwrap();
    running.look();
    assert!(Arc::ptr_eq(&first, running.identity.as_ref().unwrap()));
    keys::use_next(&settings, None).unwrap();
    running.look();
    let second = running.identity.clone().unwrap();
    assert_eq!(
        second.fingerprint,
        keys::fingerprint(&settings, false).unwrap()
    );
    assert_ne!(second.fingerprint, first.fingerprint);
    let line = format!(" key changed fingerprint={}\n", second.fingerprint);
    assert!(log(&setup).contains(&line));

    let path = settings.join("keys").join(keys::CURRENT);
    let good = fs::read(&path).unwrap();
    setup.replace_key(keys::CURRENT, b"secret");
    running.look();
    assert_stands_still(&setup, &running, keys::CURRENT);
    setup.replace_key(keys::CURRENT, &good);
    running.look();
    assert!(running.in_force.is_some());
    assert!(Arc::ptr_eq(&second, running.identity.as_ref().unwrap()));
    assert!(!log(&setup).contains("secret"));
    let key = String::from_utf8(good).unwrap();
    let key = key.lines().nth(1).unwrap();
    assert!(!log(&setup).contains(key));
}

/// Section 8.3: also when the key goes and comes back during a look.
#[test]
fn nothing_is_in_force_before_the_recovery() {
    let (setup, text) = prepared();
    setup.write_accepted(&text);
    let mut running = start(&setup).unwrap().unwrap();
    let path = setup.settings().join("keys").join(keys::CURRENT);
    let good = fs::read(&path).unwrap();
    let disk = Disk::watch();
    // The third look finds no file that has changed.
    for comes_back in [false, false, true] {
        let (goes, comes, key) = (path.clone(), path.clone(), good.clone());
        disk.at_step("run.files", move || fs::write(goes, b"secret").unwrap());
        if comes_back {
            disk.at_step("run.key", move || fs::write(comes, key).unwrap());
        }
        running.look();
        assert!(running.in_force.is_none() && !running.is_recovered);
        assert!(running.pruner.is_none());
        fs::write(&path, &good).unwrap();
    }
    running.look();
    assert!(running.in_force.is_some() && running.is_recovered);
    assert!(running.pruner.is_some());
}

#[test]
fn a_pruner_that_did_not_start_is_tried_again() {
    let (_setup, _, mut running) = running();
    assert!(running.pruner.take().is_some());
    running.look();
    assert!(running.pruner.is_none());
    running.swept = None;
    running.look();
    assert!(running.pruner.is_some());
}

/// Meanwhile the removals are saved once, not every second.
#[test]
fn a_key_that_is_away_costs_no_writes() {
    let (setup, text, mut running) = running();
    let key = setup.settings().join("keys").join(keys::CURRENT);
    let hidden = setup.settings().join("hidden");
    fs::rename(&key, &hidden).unwrap();
    setup.write_edited(&without_result(&text));
    running.look();
    assert_stands_still(&setup, &running, "bridge.pem does not exist");
    let paths = [
        setup.accepted_path(),
        setup.bridge().names(),
        setup.bridge().remotes(),
    ];
    assert_eq!(setup.read_accepted().allow[0].types.len(), 1);
    // The first look after the save finds the files that it wrote.
    running.look();
    let old = SystemTime::now() - Duration::from_secs(3600);
    for path in &paths {
        fsutil::set_modified(path, old).unwrap();
    }
    running.look();
    for path in &paths {
        let age = fsutil::modified(path).unwrap().elapsed().unwrap();
        assert!(age > LONG, "{}", path.display());
    }
    fs::rename(&hidden, &key).unwrap();
    running.look();
    assert_eq!(types(&running), [MsgType::Task]);
}

/// No other file changes with the access rights of the key.
#[test]
fn a_key_that_others_can_read_stops_everything_until_it_is_repaired() {
    let (setup, _, mut running) = at_rest();
    let settings = setup.settings();
    setup.open_up(&settings.join("keys").join(keys::CURRENT));
    running.look();
    assert_stands_still(&setup, &running, "cq-bridge key protect");
    keys::protect(&settings).unwrap();
    running.look();
    assert!(running.in_force.is_some());
}

/// Each key file has the same size.
#[test]
fn another_key_with_the_same_time_is_noticed() {
    let (setup, _, mut running) = at_rest();
    let settings = setup.settings();
    let path = settings.join("keys").join(keys::CURRENT);
    let time = fsutil::modified(&path).unwrap();
    let old = fs::read(&path).unwrap();
    let new = KeyFile::make().unwrap();
    assert_eq!(new.bytes.len(), old.len());
    setup.replace_key(keys::CURRENT, &new.bytes);
    fsutil::set_modified(&path, time).unwrap();
    running.look();
    let used = running.identity.as_ref().unwrap().fingerprint;
    assert!(used == new.fingerprint && running.in_force.is_some());
}

/// The name of an alias in force has an empty inbox at one look, which goes.
/// An older `cq` sees no hold and no stop flag, so the log says it once.
#[test]
fn a_watcher_of_an_older_cq_is_in_the_log() {
    let (setup, text) = prepared();
    setup.write_accepted(&text);
    let _worker = setup.old_watcher("worker");
    let mut running = start(&setup).unwrap().unwrap();
    running.look();
    running.look();
    let count = |log: &str| log.matches(" cq too old watcher=worker\n").count();
    assert_eq!(count(&log(&setup)), 1);
}

/// At the next one it is that of a session.
#[test]
fn a_session_in_the_place_of_an_empty_inbox_is_noticed() {
    for is_member in [false, true] {
        let (setup, _, mut running) = at_rest();
        let root = Root::at(setup.root());
        let inbox = root.inbox("mac-admin");
        fs::create_dir(&inbox).unwrap();
        running.look();
        assert!(running.in_force.is_some() && !inbox.exists());
        fs::create_dir(&inbox).unwrap();
        if is_member {
            // As an older `cq` does, which knows no reserved names.
            fs::create_dir_all(root.members()).unwrap();
            fs::write(root.members().join("key"), "mac-admin\n").unwrap();
        } else {
            fs::write(inbox.join("a.json"), "{}").unwrap();
        }
        running.look();
        assert_stands_still(&setup, &running, "bridge.toml");
    }
}

fn fail_every_try(disk: &Disk, path: &Path) {
    for _ in 0..=fsutil::RETRIES {
        disk.at(Step::Rename, path, || {
            Err(io::ErrorKind::PermissionDenied.into())
        });
    }
}

#[test]
fn a_removal_that_cannot_be_saved_stops_everything_and_is_tried_again() {
    let (setup, text, mut running) = running();
    setup.write_edited(&without_result(&text));
    let disk = Disk::watch();
    fail_every_try(&disk, &setup.accepted_path());
    running.look();
    assert_stands_still(&setup, &running, crate::update::NOT_SAVED);
    assert!(state(&setup).rules.removal_not_saved);
    assert!(log(&setup).contains(crate::update::NOT_SAVED));

    // Once more, with the line back. No file changes after that.
    setup.write_edited(&text);
    fail_every_try(&disk, &setup.accepted_path());
    running.look();
    assert!(running.in_force.is_none());
    running.look();
    assert_eq!(types(&running), [MsgType::Task]);
    let state = state(&setup);
    assert!(!state.rules.removal_not_saved && state.rules.waiting == 1);
}

/// The lock cannot be taken, and the line is back before it can.
#[test]
fn a_removal_without_the_lock_is_not_forgotten() {
    let (setup, text, mut running) = running();
    let lock = setup.settings().join("state/bridge/rules.lock");
    fs::remove_file(&lock).unwrap();
    fs::create_dir(&lock).unwrap();
    setup.write_edited(&without_result(&text));
    running.look();
    assert!(running.in_force.is_none() && running.receiver.unsaved().is_some());

    setup.write_edited(&text);
    fs::remove_dir(&lock).unwrap();
    running.look();
    assert_eq!(types(&running), [MsgType::Task]);
    assert_eq!(state(&setup).rules.waiting, 1);
}

/// A request reads the rules too. The line is back before the next look.
#[test]
fn a_removal_that_only_a_request_saw_is_saved() {
    let (setup, text, mut running) = at_rest();
    setup.write_edited(&without_result(&text));
    let caller = Caller {
        computer: mac(),
        fingerprint: running.in_force.as_ref().unwrap().computers[&mac()].fingerprints[0],
        address: "127.0.0.1:50000".parse().unwrap(),
    };
    let frame = Frame::Query(Query {
        transfer_id: value(TASK_IN),
        kind: QueryKind::Message,
        queued_at: value(QUEUED),
    });
    let request = Request {
        caller: &caller,
        frame: &frame,
        bytes: 100,
        check_live: &|| Ok(()),
    };
    let answer = running.receiver.answer(&request).unwrap();
    assert_eq!(answer.outcome, Outcome::Unknown);

    setup.write_edited(&text);
    running.look();
    assert!(running.receiver.unsaved().is_none());
    assert_eq!(types(&running), [MsgType::Task]);
    assert_eq!(state(&setup).rules.waiting, 1);
}

/// The last bridge had put a message in the queue and ended before the record
/// of that. Another record is old.
#[test]
fn a_start_finishes_what_was_left_and_removes_old_records() {
    let (setup, text) = prepared();
    setup.write_accepted(&text);
    let bridge = setup.bridge();
    let inbox = Root::at(setup.root()).inbox("queue-admin");
    fs::create_dir_all(&inbox).unwrap();
    fs::write(message_file(&inbox, TASK_IN_ID), file_bytes(&task_in())).unwrap();
    let prepared = bridge.transfer(Folder::Prepared, &mac(), &value(TASK_IN));
    fs::create_dir_all(prepared.parent().unwrap()).unwrap();
    fs::write(&prepared, file_bytes(&task_in_prepared())).unwrap();
    let mut old = finished(task_in_prepared(), Outcome::Stored, None);
    old.transfer.transfer_id = value(&"0d".repeat(16));
    old.stored_at = (timefmt::now() - Duration::from_secs(31 * 24 * 3600)).into();
    let old_path = bridge.receipt(&old.transfer.transfer_id);
    fs::create_dir_all(old_path.parent().unwrap()).unwrap();
    fs::write(&old_path, file_bytes(&old)).unwrap();

    let mut running = start(&setup).unwrap().unwrap();
    assert!(prepared.exists());
    running.look();
    assert!(!prepared.exists());
    let record: Finished = bridge::read(&bridge.receipt(&value(TASK_IN))).unwrap();
    assert_eq!(record.outcome, Outcome::Stored);
    until(|| log(&setup).contains(" receipts pruned count=1\n"));
    assert!(!old_path.exists());
    until(|| {
        running.look();
        state(&setup).replay.is_some()
    });
}

/// Another write than that of the accepted copy.
#[test]
fn a_list_that_cannot_be_written_is_tried_again() {
    let (setup, text, mut running) = running();
    setup.write_edited(&without_result(&text));
    let disk = Disk::watch();
    fail_every_try(&disk, &setup.bridge().names());
    running.look();
    assert_stands_still(&setup, &running, "names.json");
    assert!(!state(&setup).rules.removal_not_saved);
    running.look();
    assert!(running.in_force.is_some());
}

#[test]
fn a_repair_is_in_the_log() {
    let (setup, _, mut running) = running();
    fs::write(setup.bridge().remotes(), "{").unwrap();
    running.look();
    assert!(running.in_force.is_some());
    assert!(
        log(&setup).contains(" rules repaired problem=\""),
        "{}",
        log(&setup)
    );
}

#[test]
fn a_state_that_cannot_be_written_is_one_line_and_is_tried_again() {
    let (setup, text, mut running) = running();
    let path = setup.bridge().state();
    fs::remove_file(&path).unwrap();
    fs::create_dir(&path).unwrap();
    setup.write_edited(&without_result(&text));
    running.written = None;
    running.look();
    running.look();
    assert!(running.written.is_none());
    assert_eq!(log(&setup).matches(" state failed problem=").count(), 1);
    assert!(running.in_force.is_some());
    fs::remove_dir(&path).unwrap();
    running.look();
    assert_eq!(state(&setup).pid, std::process::id());
}

/// The start could not remove it, and the first look cannot replace it.
#[test]
fn a_state_that_cannot_go_at_the_start_is_one_line_too() {
    let (setup, text) = prepared();
    setup.write_accepted(&text);
    let path = setup.bridge().state();
    fs::create_dir_all(&path).unwrap();
    let mut running = start(&setup).unwrap().unwrap();
    assert!(running.is_state_failing);
    running.look();
    assert!(running.written.is_none());
    assert_eq!(log(&setup).matches(" state failed problem=").count(), 1);
    fs::remove_dir(&path).unwrap();
    running.look();
    assert!(!running.is_state_failing && state(&setup).pid == std::process::id());
}

#[test]
fn a_state_that_stays_the_same_is_written_every_10_seconds() {
    let (setup, _, mut running) = running();
    // Nothing new comes from the network.
    running.network.apply(None, None);
    until(|| running.network.status().listening.is_empty());
    running.write_state();
    let path = setup.bridge().state();
    fs::remove_file(&path).unwrap();
    running.write_state();
    assert!(!path.exists());
    let (_, at) = running.written.as_mut().unwrap();
    *at -= STATE;
    running.write_state();
    assert!(path.exists());
}

#[test]
fn old_temporary_files_go_at_the_start_and_then_every_hour() {
    let (setup, _, mut running) = running();
    let file = setup.bridge().folder(Folder::Tmp).join("old");
    let put = || {
        fs::write(&file, "x").unwrap();
        let old = SystemTime::now() - Duration::from_secs(25 * 60 * 60);
        fsutil::set_modified(&file, old).unwrap();
    };
    put();
    running.look();
    assert!(file.exists());
    *running.swept.as_mut().unwrap() -= SWEEP;
    running.look();
    assert!(!file.exists());
    assert!(log(&setup).contains(" temporary files deleted count=1\n"));

    running.stop("a test");
    put();
    start(&setup).unwrap().unwrap().look();
    assert!(!file.exists());
}

#[test]
fn a_stop_is_the_last_line_and_gives_the_lock_back() {
    let (setup, _, running) = running();
    running.stop("SIGTERM");
    let log = log(&setup);
    assert!(log.ends_with(" bridge stopped by=SIGTERM\n"), "{log}");
    assert!(log.contains(" in-force=yes "));
    assert!(locks::bridge(&setup.bridge()).unwrap().is_some());
}
