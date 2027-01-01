use std::collections::BTreeSet;

use cq::bridge::aliases::State;
use cq::faults::{Disk, Step};
use cq::message::MsgType::{Info, Result as Answer, Task};

use super::*;
use crate::fixtures::{Setup, edit, edited};
use crate::force::tests::rows;

const FP: &str =
    "SHA256:6342-E78E-BCBC-30A5-F9F7-AB86-91BE-C794-3069-4973-7177-B54F-BF93-27D0-0349-DE2F";
const FP2: &str =
    "SHA256:0333-A932-52A5-DAC8-20A4-B8F3-D13B-E337-E9DE-4891-636F-E00C-570F-2316-CFE9-AA34";

fn name(s: &str) -> ComputerName {
    computer_name(s).unwrap()
}

fn address(s: &str) -> Address {
    Address::parse(s, cfg!(windows)).unwrap()
}

fn print(s: &str) -> Fingerprint {
    Fingerprint::parse(s).unwrap()
}

fn new_computer(ip: &str, fp: &str) -> Box<Computer> {
    Box::new(Computer {
        registration: None,
        addresses: vec![address(ip)],
        allow_from: Vec::new(),
        port: DEFAULT_PORT,
        fingerprints: vec![print(fp)],
        limits: Limits::default(),
    })
}

fn session(alias: &str, computer: &str, remote_name: &str) -> Change {
    Change::Session {
        alias: alias.to_owned(),
        computer: name(computer),
        remote_name: remote_name.to_owned(),
    }
}

fn allow(from: &str, to: &str, types: &[MsgType]) -> Change {
    Change::Allow {
        from: from.to_owned(),
        to: to.to_owned(),
        types: types.to_vec(),
        both_ways: false,
        scope: None,
    }
}

fn deny(from: &str, to: &str, types: &[MsgType]) -> Change {
    Change::Remove(Removal::Allow {
        from: from.to_owned(),
        to: to.to_owned(),
        types: types.to_vec(),
    })
}

fn control(from: &str, command: Command, target: &str) -> Control {
    Control {
        from: from.to_owned(),
        command,
        target: target.to_owned(),
        line: 0,
    }
}

fn set(key: &str, value: &str) -> Change {
    Change::Set(Setting::parse(key, Some(value)).unwrap())
}

fn unset(key: &str) -> Change {
    Change::Unset(Setting::parse(key, None).unwrap())
}

fn remove_session(alias: &str) -> Change {
    Change::Remove(Removal::Session(alias.to_owned()))
}

fn remove_computer(computer: &str) -> Change {
    Change::Remove(Removal::Computer(name(computer)))
}

fn run_in(setup: &Setup, change: &Change) -> Result<Done> {
    run(&setup.settings(), Some(&setup.root()), change)
}

fn text(setup: &Setup) -> String {
    std::fs::read_to_string(setup.settings().join(EDITED)).unwrap()
}

/// Both files are the example, and `cq` knows it.
fn published() -> Setup {
    let setup = Setup::accepted();
    setup.update().unwrap();
    setup
}

/// One right each, in words that two rule sets share only when it is the same
/// right. Written without the functions that the program decides with.
pub(crate) fn rights(rules: &Rules) -> BTreeSet<String> {
    let mut out = BTreeSet::from([
        format!("name {}", rules.name),
        format!("root {}", rules.queue_root.path.display()),
        format!("port {}", rules.listen.port),
    ]);
    let listen = rules.listen.addresses.iter();
    out.extend(listen.map(|a| format!("listen {a}")));
    for (name, c) in &rules.computers {
        let id = c.registration.as_ref().map(ToString::to_string);
        out.insert(format!("computer {name} {id:?} {}", c.port));
        out.extend(c.addresses.iter().map(|a| format!("{name} at {a}")));
        out.extend(c.fingerprints.iter().map(|f| format!("{name} is {f}")));
        for net in &c.allow_from {
            // The pool below has only these three, each inside the one before.
            let nets = ["10.1.2.0/24", "10.1.2.0/26", "10.1.2.0/28"];
            let at = nets.iter().position(|n| *n == net.to_string()).unwrap();
            out.extend(nets[at..].iter().map(|n| format!("{name} from {n}")));
        }
        let Limits {
            expire_hours,
            max_waiting,
            messages_per_hour,
        } = c.limits;
        for (what, most) in [
            ("hours", expire_hours),
            ("waiting", max_waiting),
            ("messages", messages_per_hour),
        ] {
            out.extend((1..=most).map(|n| format!("{name} {what} {n}")));
        }
    }
    for (alias, s) in &rules.sessions {
        let id = s.registration.as_ref().map(ToString::to_string);
        out.insert(format!(
            "session {alias} {} {} {id:?}",
            s.computer, s.remote_name
        ));
    }
    for r in &rules.allow {
        let types = r.types.iter();
        out.extend(types.map(|t| format!("{} to {} {}", r.from, r.to, t.as_str())));
    }
    let control = rules.control.iter();
    out.extend(control.map(|r| format!("{} {:?} {}", r.from, r.command, r.target)));
    out
}

/// Everything in force is accepted, `cq` knows no more than that, and the
/// accepted copy has nothing that `before` does not have. Returns what it
/// has.
fn assert_not_wider(setup: &Setup, before: &BTreeSet<String>, after: &str) -> BTreeSet<String> {
    let accepted = setup.read_accepted();
    let now = rights(&accepted);
    let more: Vec<_> = now.difference(before).collect();
    assert!(more.is_empty(), "{more:?} after {after}");
    if let Some(rules) = setup.read().in_force {
        assert!(rights(&rules).is_subset(&now), "after {after}");
    }
    let list = setup.list();
    for (alias, a) in &list.aliases {
        if a.state == State::Active {
            let s = accepted.sessions.get(alias);
            let s = s.unwrap_or_else(|| panic!("{alias} is active after {after}"));
            assert_eq!(a.registration, s.registration, "after {after}");
            assert_eq!(a.remote_name, s.remote_name);
        }
    }
    for r in &list.outgoing {
        for t in &r.types {
            let right = format!("{} to {} {}", r.from, r.to, t.as_str());
            assert!(now.contains(&right), "{right} after {after}");
        }
    }
    for r in &list.outgoing_control {
        let right = format!("{} {:?} {}", r.from, r.command, r.target);
        assert!(now.contains(&right), "{right} after {after}");
    }
    now
}

/// Every command, with values of which each setup has some.
fn pool() -> Vec<Change> {
    let mac = || name("mac");
    let nas = || name("nas");
    let mut all = vec![
        Change::Listen(address("192.168.1.11")),
        Change::Listen(address("192.168.1.10")),
        Change::Remove(Removal::Listen(address("192.168.1.10"))),
        Change::Remove(Removal::Listen(address("192.168.1.11"))),
        set("name", "pc2"),
        set("name", "pc"),
        set("listen.port", "47811"),
        unset("listen.port"),
        set("computers.mac.port", "47812"),
        unset("computers.mac.port"),
        set("computers.mac.allow_from", "10.1.2.0/24"),
        set("computers.mac.allow_from", "10.1.2.0/26"),
        set("computers.mac.allow_from", "10.1.2.0/28"),
        unset("computers.mac.allow_from"),
        Change::Computer(mac(), new_computer("192.168.1.20", FP)),
        Change::Computer(nas(), new_computer("192.168.1.30", FP2)),
        Change::Address(mac(), address("192.168.1.21")),
        Change::Remove(Removal::Address(mac(), address("192.168.1.21"))),
        Change::Remove(Removal::Address(mac(), address("192.168.1.20"))),
        Change::Address(mac(), address("192.168.1.20")),
        Change::Fingerprint(mac(), print(FP2)),
        Change::Fingerprint(mac(), print(FP)),
        Change::Remove(Removal::Fingerprint(mac(), print(FP))),
        Change::Remove(Removal::Fingerprint(mac(), print(FP2))),
        remove_computer("mac"),
        remove_computer("nas"),
        session("mac-admin", "mac", "admin"),
        session("mac-admin", "mac", "other"),
        session("mac-builder", "mac", "builder"),
        session("nas-admin", "nas", "admin"),
        remove_session("mac-admin"),
        remove_session("mac-builder"),
        allow("mac-admin", "queue-admin", &[Task, Info, Answer]),
        allow("queue-admin", "mac-admin", &[Task]),
        allow("mac-builder", "worker", &[Info]),
        deny("mac-admin", "queue-admin", &[Task]),
        deny("mac-admin", "queue-admin", &[Task, Info, Answer]),
        deny("queue-admin", "mac-admin", &[Answer]),
    ];
    for limit in ["expire_hours", "max_waiting", "messages_per_hour"] {
        let key = format!("computers.mac.limits.{limit}");
        all.extend([
            set(&key, "3"),
            set(&key, "5"),
            set(&key, "500"),
            unset(&key),
        ]);
    }
    for (from, command, target) in [
        ("mac-admin", Command::Pause, "pc"),
        ("mac-admin", Command::Resume, "pc"),
        ("queue-admin", Command::Stop, "mac-builder"),
        ("queue-admin", Command::Wake, "mac-builder"),
        ("queue-admin", Command::Pause, "mac"),
        ("mac-admin", Command::Stop, "worker"),
    ] {
        let rule = control(from, command, target);
        all.push(Change::Control(rule.clone()));
        all.push(Change::Remove(Removal::Control(rule)));
    }
    all
}

/// Numbers that look random and are the same in each run.
struct Numbers(u64);

impl Numbers {
    fn below(&mut self, n: usize) -> usize {
        self.0 = self
            .0
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        usize::try_from(self.0 >> 33).unwrap() % n
    }
}

/// The main property: whatever the commands and the hand edits between them,
/// and in any order, only `accept` can add to what is in force.
#[test]
fn no_order_of_commands_and_hand_edits_widens_what_is_in_force() {
    std::thread::scope(|s| {
        for seed in 0..8 {
            s.spawn(move || random_changes(seed));
        }
    });
}

fn random_changes(seed: u64) {
    let pool = pool();
    let setup = published();
    let mut numbers = Numbers(seed);
    let mut before = rights(&setup.read_accepted());
    // Texts that somebody may put back by hand.
    let root = setup.root().display().to_string().replace('\\', "/");
    let mut texts: Vec<String> = rows()
        .into_iter()
        .map(|(_, wide, _)| wide.replace(crate::fixtures::ROOT, &root))
        .filter(|t| !t.contains("fd00") && !t.contains("192.168.1.0/"))
        .collect();
    texts.push("format = ".to_owned());
    texts.push(setup.pc());
    for _ in 0..40 {
        if numbers.below(6) == 0 {
            let text = &texts[numbers.below(texts.len())];
            setup.write_edited(text);
            before = assert_not_wider(&setup, &before, text);
            continue;
        }
        let change = &pool[numbers.below(pool.len())];
        let result = run_in(&setup, change);
        let what = format!("{change:?}");
        before = assert_not_wider(&setup, &before, &what);
        match result {
            Ok(done) => {
                if let Change::Remove(removal) = change {
                    assert_gone(&setup, removal);
                }
                let prepared = done.result == Outcome::Prepared;
                assert!(!prepared || done.waiting > 0, "{what}: {done:?}");
            }
            Err(e) => assert!([3, 5, 6, 64].contains(&e.code), "{what}: {e:?}"),
        }
    }
}

/// An exit 0 of a removal: no file and no list has it.
fn assert_gone(setup: &Setup, removal: &Removal) {
    let mut accepted = setup.read_accepted();
    let old = rights(&accepted);
    removal.take(&mut accepted);
    assert_eq!(rights(&accepted), old, "{removal:?}");
    if let Ok(edited) = setup.read().edited {
        let mut rules = edited.clone();
        removal.take(&mut rules);
        assert_eq!(rules, edited, "{removal:?}");
    }
    let list = setup.list();
    match removal {
        Removal::Computer(name) => {
            assert!(
                !list
                    .computers
                    .get(name)
                    .is_some_and(|c| c.state == State::Active)
            );
            let active = |a: &cq::bridge::aliases::Alias| a.state == State::Active;
            assert!(
                !list
                    .aliases
                    .values()
                    .any(|a| a.computer == *name && active(a))
            );
        }
        Removal::Session(alias) => {
            let listed = list.aliases.get(alias);
            assert!(!listed.is_some_and(|a| a.state == State::Active));
        }
        Removal::Allow { from, to, types } => {
            let mut same = list
                .outgoing
                .iter()
                .filter(|r| r.from == *from && r.to == *to);
            assert!(!same.any(|r| r.types.iter().any(|t| types.contains(t))));
        }
        Removal::Control(rule) => {
            let same = |r: &cq::bridge::aliases::ControlRule| {
                r.from == rule.from && r.command == rule.command && r.target == rule.target
            };
            assert!(!list.outgoing_control.iter().any(same));
        }
        _ => {}
    }
}

/// What is taken out stays out when it is added again: it waits, and a new
/// `accept` gives it a new registration.
#[test]
fn what_is_removed_and_added_again_waits() {
    let setup = published();
    let old = setup.list().aliases["mac-admin"].registration.clone();
    let done = run_in(&setup, &remove_session("mac-admin")).unwrap();
    assert_eq!(done.result, Outcome::Applied);
    assert!(done.in_force && done.file_changed);
    assert!(setup.history().removed.contains_key(old.as_ref().unwrap()));

    let add = session("mac-admin", "mac", "admin");
    let done = run_in(&setup, &add).unwrap();
    assert_eq!((done.result, done.waiting), (Outcome::Prepared, 1));
    let rule = allow("mac-admin", "queue-admin", &[Task, Answer]);
    assert_eq!(run_in(&setup, &rule).unwrap().result, Outcome::Prepared);
    let rules = setup.read().in_force.unwrap();
    assert!(!rules.is_alias("mac-admin") && rules.is_alias("mac-builder"));
    let listed = &setup.list().aliases["mac-admin"];
    assert_eq!(
        (listed.state, &listed.registration),
        (State::Prepared, &None)
    );
}

/// Less at once, more waits, and a mix of both says so.
#[test]
fn a_setting_is_in_force_at_once_only_when_it_is_less() {
    let setup = published();
    let key = "computers.mac.limits.max_waiting";
    let limit = || {
        setup.read().in_force.unwrap().computers[&name("mac")]
            .limits
            .max_waiting
    };

    let done = run_in(&setup, &set(key, "50")).unwrap();
    assert_eq!(
        (done.result, done.in_force, limit()),
        (Outcome::Applied, true, 50)
    );
    assert_eq!(done.changes, ["mac has the limit max_waiting = 50"]);
    let done = run_in(&setup, &set(key, "60")).unwrap();
    assert_eq!(
        (done.result, done.in_force, limit()),
        (Outcome::Prepared, false, 50)
    );
    let done = run_in(&setup, &unset(key)).unwrap();
    assert_eq!((done.result, limit()), (Outcome::Prepared, 50));
    assert!(!text(&setup).contains("limits"));
    // Back to what is accepted: nothing is less and nothing waits.
    let done = run_in(&setup, &set(key, "50")).unwrap();
    assert_eq!(
        (done.result, done.in_force, done.waiting),
        (Outcome::Applied, false, 0)
    );
    assert!(done.notes[0].contains("in force already"), "{done:?}");

    for (key, value) in [
        ("name", "pc2"),
        ("listen.port", "47811"),
        ("computers.mac.port", "47811"),
        ("computers.mac.allow_from", "10.1.2.0/24, fd00::/64"),
    ] {
        if key == "name" {
            // The two rules for pc would be for no computer.
            let e = run_in(&setup, &set(key, value)).unwrap_err();
            assert_eq!(e.code, exit::USAGE, "{e:?}");
            assert!(
                e.message.contains("take it back with cq-bridge deny"),
                "{e:?}"
            );
            continue;
        }
        let done = run_in(&setup, &set(key, value)).unwrap();
        assert_eq!(
            (done.result, done.in_force),
            (Outcome::Prepared, false),
            "{key}"
        );
        let before = setup.content();
        let done = run_in(&setup, &set(key, value)).unwrap();
        assert_eq!(done.result, Outcome::Unchanged, "{key}");
        assert!(setup.content() == before, "{key}");
    }
}

#[test]
fn another_queue_root_waits_and_the_old_one_stays_in_use() {
    let setup = published();
    let new = setup.root().with_file_name("other");
    let change = Change::Set(Setting::QueueRoot(root_path(&new).unwrap()));
    let e = run_in(&setup, &change).unwrap_err();
    assert_eq!(e.code, exit::USAGE, "{e:?}");
    assert!(e.message.contains("queue_root"), "{e:?}");

    Root::at(new.clone()).init().unwrap();
    let done = run_in(&setup, &change).unwrap();
    assert_eq!((done.result, done.waiting), (Outcome::Prepared, 1));
    let rules = setup.read().in_force.unwrap();
    assert_eq!(rules.queue_root.path, root_path(&setup.root()).unwrap());
    assert!(!new.join("bridge").exists());
    // A removal still reaches cq, which uses the old one.
    run_in(&setup, &remove_session("mac-builder")).unwrap();
    assert_eq!(setup.list().aliases["mac-builder"].state, State::Removed);

    // The accepted root is gone: the removal is saved, and it is no exit 0.
    std::fs::rename(setup.root(), setup.root().with_file_name("moved")).unwrap();
    for _ in 0..2 {
        let removal = deny("mac-admin", "queue-admin", &[Task]);
        let e = run_in(&setup, &removal).unwrap_err();
        assert_eq!(e.code, exit::REFUSED, "{e:?}");
        assert!(e.message.contains("cq may not know of it yet"), "{e:?}");
        assert_eq!(setup.read_accepted().allow[0].types, [Answer]);
    }
    std::fs::rename(setup.root().with_file_name("moved"), setup.root()).unwrap();
    let done = run_in(&setup, &deny("mac-admin", "queue-admin", &[Task])).unwrap();
    assert_eq!(done.result, Outcome::Unchanged);
}

/// A removal takes what it names, and nothing that waits or stands next to
/// it.
#[test]
fn a_removal_touches_only_what_it_names() {
    let setup = Setup::accepted();
    let comment = "# keep this\n[sessions.mac-admin]";
    setup.write_edited(&edit(&setup.pc(), "[sessions.mac-admin]", comment));
    setup.update().unwrap();
    run_in(&setup, &allow("mac-builder", "worker", &[Info])).unwrap();
    let before = text(&setup);

    let done = run_in(&setup, &deny("mac-admin", "queue-admin", &[Task])).unwrap();
    assert_eq!(
        done.changes,
        ["mac-admin may no longer send tasks to queue-admin"]
    );
    assert_eq!(done.waiting, 1);
    let after = before.replacen("[\"task\", \"result\"]", "[\"result\"]", 1);
    assert_eq!(text(&setup), after);

    let done = run_in(&setup, &remove_session("mac-builder")).unwrap();
    assert_eq!(done.waiting, 0);
    let now = text(&setup);
    assert!(!now.contains("mac-builder") && now.contains(comment));
    assert_eq!(setup.read().in_force.unwrap().sessions.len(), 1);

    let done = run_in(&setup, &remove_computer("mac")).unwrap();
    assert!(done.notes.iter().any(|n| n.contains("cq remote clean mac")));
    let rules = edited(&text(&setup));
    assert!(rules.computers.is_empty() && rules.sessions.is_empty());
    assert!(rules.allow.is_empty() && rules.control.is_empty());
    assert!(!rules.scopes.is_empty());
    let e = run_in(&setup, &remove_computer("mac")).unwrap_err();
    assert_eq!(e.code, exit::NOT_FOUND);
}

#[test]
fn what_a_command_refuses_changes_nothing() {
    let setup = published();
    std::fs::create_dir(setup.root().join("inbox/mac-local")).unwrap();
    let mac = || name("mac");
    let both = Change::Control(control("mac-admin", Command::Stop, "mac-builder"));
    let before = setup.content();
    for (change, code, words) in [
        (
            Change::Computer(mac(), new_computer("192.168.1.99", FP)),
            5,
            "registered already",
        ),
        (
            Change::Computer(name("nas"), new_computer("192.168.1.30", FP)),
            64,
            "fingerprint",
        ),
        (
            session("mac-admin", "mac", "other"),
            5,
            "remove it and add it again",
        ),
        (
            session("mac-local", "mac", "x"),
            5,
            "a session on this computer",
        ),
        (session("nas-x", "mac", "x"), 64, "nas-x"),
        (session("nas-x", "nas", "x"), 6, "nas is not registered"),
        (allow("queue-admin", "worker", &[Task]), 6, "neither"),
        (
            allow("mac-admin", "mac-builder", &[Task]),
            64,
            "both remote",
        ),
        (both, 64, "both remote"),
        (
            Change::Control(control("queue-admin", Command::Pause, "nas")),
            6,
            "nas is not registered",
        ),
        (
            Change::Remove(Removal::Listen(address("192.168.1.10"))),
            5,
            "the last address in listen",
        ),
        (
            Change::Remove(Removal::Address(mac(), address("192.168.1.20"))),
            5,
            "cq-bridge computer remove mac",
        ),
        (
            Change::Remove(Removal::Fingerprint(mac(), print(FP))),
            5,
            "cq-bridge computer remove mac",
        ),
        (
            Change::Remove(Removal::Fingerprint(mac(), print(FP2))),
            6,
            "does not have the fingerprint",
        ),
        (remove_session("mac-x"), 6, "mac-x is not registered"),
        (
            set("computers.nas.port", "47811"),
            6,
            "nas is not registered",
        ),
        (
            set("computers.mac.limits.expire_hours", "0"),
            64,
            "expire_hours",
        ),
    ] {
        let e = run_in(&setup, &change).unwrap_err();
        assert_eq!(e.code, code, "{change:?}: {e:?}");
        assert!(e.message.contains(words), "{change:?}: {e:?}");
        assert!(
            e.message.contains("Nothing was changed") || code == 64,
            "{e:?}"
        );
        assert!(setup.content() == before, "{change:?}");
    }
    // Not there is no error for a rule or an address.
    for change in [
        deny("queue-admin", "worker", &[Task]),
        Change::Remove(Removal::Address(mac(), address("192.168.1.99"))),
        Change::Remove(Removal::Listen(address("192.168.1.99"))),
    ] {
        let done = run_in(&setup, &change).unwrap();
        assert_eq!(done.result, Outcome::Unchanged);
        assert!(setup.content() == before, "{change:?}");
    }
}

#[test]
fn notes_say_what_a_rule_still_needs() {
    let setup = published();
    let notes = |change: &Change| run_in(&setup, change).unwrap().notes.join("\n");
    let all = notes(&allow("mac-builder", "worker", &[Task]));
    assert!(
        all.contains("cq-bridge allow worker to mac-builder --types result"),
        "{all}"
    );
    assert!(all.contains("queue scope of worker (--scope)"), "{all}");
    let Change::Allow {
        from, to, types, ..
    } = allow("mac-builder", "worker", &[Task, Answer])
    else {
        unreachable!()
    };
    let scope = Some("AGENTS.md, \"worker\"".to_owned());
    let all = notes(&Change::Allow {
        from,
        to,
        types,
        both_ways: true,
        scope,
    });
    assert_eq!(all, "");
    assert_eq!(
        edited(&text(&setup)).scopes["worker"],
        "AGENTS.md, \"worker\""
    );
    let all = notes(&Change::Control(control(
        "mac-admin",
        Command::Stop,
        "worker",
    )));
    assert!(all.contains("mac-admin may not wake worker"), "{all}");

    // An old alias is a name that no session here can have.
    run_in(&setup, &remove_session("mac-builder")).unwrap();
    let all = notes(&allow("mac-builder", "mac-admin", &[Task]));
    assert!(all.contains("mac-builder is reserved"), "{all}");
}

#[test]
fn an_edit_at_the_same_time_is_not_overwritten() {
    // Before the accepted copy is reduced, and after it.
    for late in [false, true] {
        let setup = published();
        let path = setup.settings().join(EDITED);
        let by_hand = format!("{}\n# by hand\n", setup.pc());
        let disk = Disk::watch();
        // The accepted copy is written twice: by the first update, and when
        // it is reduced.
        if late {
            disk.at(Step::Renamed, &setup.accepted_path(), || Ok(()));
        }
        let (edited, new) = (path.clone(), by_hand.clone());
        disk.at(Step::Renamed, &setup.accepted_path(), move || {
            std::fs::write(edited, new)
        });
        let e = run_in(&setup, &remove_session("mac-builder")).unwrap_err();
        assert_eq!(e.code, exit::REFUSED, "{e:?}");
        assert!(
            e.message.contains("something else at the same time"),
            "{e:?}"
        );
        assert_eq!(e.message.contains("has no access any more"), late, "{e:?}");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), by_hand);
        let gone = !setup.read_accepted().is_alias("mac-builder");
        assert_eq!(gone, late);
        let state = setup.list().aliases["mac-builder"].state;
        assert_eq!(state == State::Active, !late);
        run_in(&setup, &remove_session("mac-builder")).unwrap();
        assert!(text(&setup).ends_with("# by hand\n"));
    }
}

/// Every durable step of a removal, in order. The command starts and ends
/// with an update.
const STEPS: [&str; 8] = [
    "update.accepted",
    "update.history",
    "update.list",
    "change.accepted",
    "change.file",
    "change.file > update.accepted",
    "change.file > update.history",
    "change.file > update.list",
];

fn removals() -> Vec<Change> {
    vec![
        remove_session("mac-builder"),
        remove_computer("mac"),
        deny("mac-admin", "queue-admin", &[Task]),
        Change::Remove(Removal::Control(control(
            "queue-admin",
            Command::Stop,
            "mac-builder",
        ))),
        set("computers.mac.limits.expire_hours", "3"),
    ]
}

#[test]
fn a_crash_in_a_removal_leaves_less_access_and_a_second_run_finishes() {
    std::thread::scope(|s| {
        for change in removals() {
            s.spawn(move || crash_in(&change));
        }
    });
}

fn crash_in(change: &Change) {
    for (i, step) in STEPS.into_iter().enumerate() {
        let setup = published();
        let before = rights(&setup.read_accepted());
        let wanted = {
            let mut rules = setup.read_accepted();
            change.apply(&mut rules).unwrap();
            rights(&rules)
        };
        let disk = Disk::watch();
        assert!(
            disk.crash_after(step, || run_in(&setup, change)).is_none(),
            "{step}"
        );
        disk.power_cut();
        let what = format!("{step} of {change:?}");
        let now = assert_not_wider_list_may_lag(&setup, &before);
        assert_eq!(now == wanted, i >= 3, "{what}");
        // The old text put back does not bring it back.
        let in_force = setup.read().in_force.unwrap();
        assert_eq!(rights(&in_force) == wanted, i >= 3, "{what}");

        // 6 when the file has it no more, after the rest was done.
        match run_in(&setup, change) {
            Ok(_) => {}
            Err(e) => assert!(e.code == exit::NOT_FOUND && i >= 4, "{what}: {e:?}"),
        }
        assert_eq!(assert_not_wider(&setup, &before, &what), wanted);
        if let Change::Remove(removal) = change {
            assert_gone(&setup, removal);
        }
        let edited = setup.read().edited.unwrap();
        assert_eq!(in_force_of(&edited, &setup), wanted, "{what}");
        assert_eq!(setup.temporary_files(), 0, "{what}");
    }
}

fn in_force_of(edited: &Rules, setup: &Setup) -> BTreeSet<String> {
    rights(&in_force(edited, &setup.read_accepted()))
}

/// The accepted copy only. Between two steps the list can still have what was
/// taken away.
fn assert_not_wider_list_may_lag(setup: &Setup, before: &BTreeSet<String>) -> BTreeSet<String> {
    let now = rights(&setup.read_accepted());
    assert!(now.is_subset(before));
    now
}

#[test]
fn a_crash_while_something_is_added_gives_no_access() {
    let add = allow("mac-builder", "worker", &[Task]);
    for step in STEPS.into_iter().filter(|s| *s != "change.accepted") {
        let setup = published();
        let before = rights(&setup.read_accepted());
        let disk = Disk::watch();
        assert!(
            disk.crash_after(step, || run_in(&setup, &add)).is_none(),
            "{step}"
        );
        disk.power_cut();
        assert_eq!(assert_not_wider(&setup, &before, step), before);
        let done = run_in(&setup, &add).unwrap();
        assert_eq!(done.waiting, 1, "{step}");
        assert_eq!(assert_not_wider(&setup, &before, step), before);
    }
}

/// A write that fails is exit 70, says what is true, and a second run does
/// the rest.
#[test]
fn a_write_that_fails_is_finished_by_a_second_run() {
    // The number of writes of this file that work before the one that fails.
    let bridge = |s: &Setup| s.bridge();
    type Path = fn(&Setup) -> PathBuf;
    let cases: [(Path, usize); 7] = [
        (|s| s.accepted_path(), 0),
        (|s| s.accepted_path(), 1),
        (|s| s.accepted_path(), 2),
        (|s| s.settings().join(EDITED), 0),
        (|s| s.bridge().names(), 1),
        (|s| s.bridge().remotes(), 0),
        (|s| s.bridge().remotes(), 1),
    ];
    for (path, before) in cases {
        let setup = published();
        bridge(&setup);
        let disk = Disk::watch();
        for _ in 0..before {
            disk.at(Step::Renamed, &path(&setup), || Ok(()));
        }
        disk.at(Step::Renamed, &path(&setup), || {
            Err(std::io::Error::other("flush failed"))
        });
        let change = remove_session("mac-builder");
        let what = format!("{} {before}", path(&setup).display());
        let e = run_in(&setup, &change).expect_err(&what);
        assert_eq!(e.code, exit::ERROR, "{what}: {e:?}");
        match run_in(&setup, &change) {
            Ok(_) => {}
            Err(e) => assert_eq!(e.code, exit::NOT_FOUND, "{what}: {e:?}"),
        }
        disk.power_cut();
        assert!(!setup.read_accepted().is_alias("mac-builder"), "{what}");
        assert!(!text(&setup).contains("mac-builder"), "{what}");
        assert_eq!(setup.list().aliases["mac-builder"].state, State::Removed);
    }
}

fn broken(setup: &Setup) -> String {
    format!("{}\nname = \n", setup.pc())
}

/// With a broken `bridge.toml` a removal is taken out of the accepted copy
/// and the alias list. What is only prepared stays in the list.
#[test]
fn a_removal_works_while_bridge_toml_is_broken() {
    let setup = published();
    run_in(&setup, &session("mac-new", "mac", "new")).unwrap();
    assert_eq!(setup.list().aliases["mac-new"].state, State::Prepared);
    let text_then = format!("{}\nname = \n", text(&setup));
    setup.write_edited(&text_then);
    let old = setup.list().aliases["mac-builder"].registration.clone();

    let done = run_in(&setup, &remove_session("mac-builder")).unwrap();
    assert_eq!((done.result, done.file_changed), (Outcome::Applied, false));
    let warning = done.warning.expect("the file still has it");
    for words in [
        "mac-builder is removed and has no access now.",
        "bridge.toml has an error in line ",
        "the bridge stands still until it is repaired",
        "Do not accept that one",
    ] {
        assert!(warning.contains(words), "{warning}");
    }
    assert_eq!(text(&setup), text_then);
    let accepted = setup.read_accepted();
    assert!(!accepted.is_alias("mac-builder") && !accepted.uncompared);
    let list = setup.list();
    let state = |alias: &str| list.aliases[alias].state;
    assert_eq!(state("mac-builder"), State::Removed);
    assert_eq!(state("mac-admin"), State::Active);
    assert_eq!(state("mac-new"), State::Prepared);
    assert!(list.outgoing_control.is_empty());
    assert!(setup.history().removed.contains_key(&old.unwrap()));

    // The stamp is the one in names.json, so the next command goes on.
    setup.write_edited(&setup.pc());
    setup.update().unwrap();
    assert!(!setup.read().in_force.unwrap().is_alias("mac-builder"));

    // The rest of the forms.
    setup.write_edited(&broken(&setup));
    for removal in [
        deny("mac-admin", "queue-admin", &[Task]),
        Change::Remove(Removal::Control(control("mac-admin", Command::Pause, "pc"))),
        Change::Remove(Removal::Fingerprint(name("mac"), print(FP))),
        Change::Remove(Removal::Address(name("mac"), address("192.168.1.20"))),
        Change::Remove(Removal::Listen(address("192.168.1.10"))),
        remove_computer("mac"),
    ] {
        let done = run_in(&setup, &removal).unwrap();
        assert!(done.warning.is_some() && !done.file_changed, "{removal:?}");
        let Change::Remove(removal) = removal else {
            unreachable!()
        };
        assert_gone(&setup, &removal);
        let e = run_in(&setup, &Change::Remove(removal)).unwrap_err();
        assert_eq!(e.code, exit::INVALID, "{e:?}");
        assert!(
            e.message
                .contains("is not in the accepted copy, and that is saved"),
            "{e:?}"
        );
    }
    // Nothing else works then.
    for change in [
        allow("mac-admin", "queue-admin", &[Task]),
        set("computers.mac.limits.expire_hours", "3"),
    ] {
        let before = setup.content();
        let e = run_in(&setup, &change).unwrap_err();
        assert_eq!(e.code, exit::INVALID);
        assert!(setup.content() == before);
    }
}

#[test]
fn a_crash_in_a_removal_with_a_broken_file_is_finished_by_a_second_run() {
    for (i, step) in STEPS[..3].iter().enumerate() {
        let setup = published();
        setup.write_edited(&broken(&setup));
        let disk = Disk::watch();
        let removal = remove_session("mac-builder");
        assert!(
            disk.crash_after(step, || run_in(&setup, &removal))
                .is_none()
        );
        disk.power_cut();
        assert!(!setup.read_accepted().is_alias("mac-builder"), "{step}");
        let state = || setup.list().aliases["mac-builder"].state;
        assert_eq!(state() == State::Removed, i >= 2, "{step}");
        // Not exit 0, because the file still has it. The rest is done.
        let e = run_in(&setup, &removal).unwrap_err();
        assert_eq!(e.code, exit::INVALID);
        assert_eq!(state(), State::Removed, "{step}");
        setup.write_edited(&setup.pc());
        assert!(
            !setup
                .update()
                .unwrap()
                .in_force
                .unwrap()
                .is_alias("mac-builder")
        );
    }
}

/// The accepted copy is compared with the queue before it is reduced, also
/// without a usable `bridge.toml`.
#[test]
fn an_old_copy_is_not_reduced_while_bridge_toml_is_broken() {
    let setup = published();
    let old = std::fs::read_to_string(setup.accepted_path()).unwrap();
    run_in(&setup, &remove_session("mac-builder")).unwrap();
    setup.write_accepted_raw(&old);
    setup.write_edited(&broken(&setup));
    let before = setup.content();
    let e = run_in(&setup, &deny("mac-admin", "queue-admin", &[Task])).unwrap_err();
    assert_eq!(e.code, exit::REFUSED, "{e:?}");
    assert!(setup.content() == before);

    // When nothing can be compared, it is saved with the mark.
    let setup = published();
    setup.write_edited(&broken(&setup));
    std::fs::rename(setup.root(), setup.root().with_file_name("moved")).unwrap();
    let e = run_in(&setup, &remove_session("mac-builder")).unwrap_err();
    assert_eq!(e.code, exit::REFUSED, "{e:?}");
    assert!(e.message.contains("cq does not know that yet"), "{e:?}");
    let accepted = setup.read_accepted();
    assert!(accepted.uncompared && !accepted.is_alias("mac-builder"));
    assert_eq!(accepted.stamp.unwrap().revision, 1);
}

#[test]
fn without_an_accepted_copy_commands_only_prepare() {
    let setup = Setup::new();
    setup.write_edited(&setup.pc());
    let done = run_in(&setup, &allow("mac-builder", "worker", &[Task])).unwrap();
    assert_eq!(done.result, Outcome::Prepared);
    let done = run_in(&setup, &remove_session("mac-builder")).unwrap();
    assert_eq!((done.result, done.in_force), (Outcome::Applied, false));
    assert!(done.notes[0].contains("not in force"), "{done:?}");
    assert!(!setup.accepted_path().exists());
    assert!(!setup.root().join("bridge").exists());

    setup.write_accepted_raw("format = 1\n");
    let before = setup.content();
    let e = run_in(&setup, &remove_session("mac-admin")).unwrap_err();
    assert_eq!(e.code, exit::INVALID);
    assert!(e.message.contains("cq-bridge accept"), "{e:?}");
    assert!(setup.content() == before);
}

/// Each of them starts at step 1 under the rules lock, so none undoes the
/// change of another one.
#[test]
fn commands_at_once_take_turns() {
    let setup = published();
    let changes = [
        remove_session("mac-builder"),
        deny("mac-admin", "queue-admin", &[Task]),
        allow("mac-admin", "worker", &[Info]),
        set("computers.mac.limits.max_waiting", "9"),
        Change::Address(name("mac"), address("192.168.1.21")),
        Change::Listen(address("192.168.1.11")),
    ];
    let start = std::sync::Barrier::new(changes.len());
    std::thread::scope(|s| {
        for change in &changes {
            s.spawn(|| {
                start.wait();
                run_in(&setup, change).unwrap();
            });
        }
    });
    let rules = setup.read().edited.unwrap();
    assert!(!rules.is_alias("mac-builder"));
    assert_eq!(rules.allow[0].types, [Answer]);
    assert_eq!(rules.allow.last().unwrap().to, "worker");
    let mac = &rules.computers[&name("mac")];
    assert_eq!((mac.limits.max_waiting, mac.addresses.len()), (9, 2));
    assert_eq!(rules.listen.addresses.len(), 2);
    let files = setup.read();
    assert_eq!(check::waiting(&files), 3);
    assert_eq!(
        files.in_force.unwrap().computers[&name("mac")]
            .limits
            .max_waiting,
        9
    );
    assert_eq!(setup.temporary_files(), 0);
}

/// The name of a session here, or of this computer, is in rules too. None of
/// them goes because of a wrong word in a removal.
#[test]
fn a_removal_of_a_name_that_is_not_registered_takes_nothing() {
    let setup = published();
    setup.write_edited(&broken(&setup));
    let before = rights(&setup.read_accepted());
    for removal in [
        remove_session("queue-admin"),
        remove_computer("pc"),
        remove_session("pc"),
        remove_computer("worker"),
        remove_session("mac"),
    ] {
        let e = run_in(&setup, &removal).unwrap_err();
        assert_eq!(e.code, exit::INVALID, "{removal:?}: {e:?}");
        assert!(e.message.contains("is not in the accepted copy"), "{e:?}");
        assert_eq!(rights(&setup.read_accepted()), before, "{removal:?}");
    }
}

/// The accepted root is gone, and `cq` still has all of it as active. Exit 6
/// would say that everything is done.
#[test]
fn a_removal_that_cq_does_not_know_is_never_exit_6() {
    let setup = published();
    let new = setup.root().with_file_name("other");
    Root::at(new.clone()).init().unwrap();
    let two = edit(
        &setup.pc(),
        &format!("\"{FP}\""),
        &format!("\"{FP}\", \"{FP2}\""),
    );
    setup.write_edited(&two);
    setup.write_accepted(&two);
    setup.update().unwrap();
    run_in(&setup, &Change::Set(Setting::QueueRoot(new))).unwrap();
    let moved = setup.root().with_file_name("moved");
    std::fs::rename(setup.root(), &moved).unwrap();
    for removal in [
        Change::Remove(Removal::Fingerprint(name("mac"), print(FP2))),
        remove_session("mac-builder"),
        remove_computer("mac"),
    ] {
        for again in [false, true] {
            let e = run_in(&setup, &removal).unwrap_err();
            assert_eq!(e.code, exit::REFUSED, "{removal:?}: {e:?}");
            let start = match &removal {
                _ if !again => "everything that was removed is saved in bridge.toml",
                Change::Remove(Removal::Fingerprint(..)) => "mac does not have the fingerprint ",
                Change::Remove(Removal::Session(_)) => "the session mac-builder is not registered",
                _ => "the computer mac is not registered",
            };
            assert!(e.message.starts_with(start), "{e:?}");
            assert!(e.message.contains("cq may not know of it yet"), "{e:?}");
        }
    }
    std::fs::rename(&moved, setup.root()).unwrap();
    let e = run_in(&setup, &remove_computer("mac")).unwrap_err();
    assert_eq!(e.code, exit::NOT_FOUND, "{e:?}");
    assert_eq!(setup.list().computers[&name("mac")].state, State::Removed);
}

/// `accept` shows everything in `bridge.toml` as new then, also what the
/// owner wanted to remove.
#[test]
fn with_a_damaged_accepted_copy_a_removal_says_what_to_take_out() {
    let setup = published();
    setup.write_accepted_raw("format = 1\n");
    let before = setup.content();
    for (change, still) in [
        (remove_computer("mac"), Some("mac")),
        (
            deny("mac-admin", "queue-admin", &[Task]),
            Some("a rule from mac-admin to queue-admin for task"),
        ),
        (remove_computer("nas"), None),
        (allow("mac-builder", "worker", &[Task]), None),
    ] {
        let e = run_in(&setup, &change).unwrap_err();
        assert_eq!(e.code, exit::INVALID, "{e:?}");
        assert!(e.message.contains("cq-bridge accept"), "{e:?}");
        match still {
            Some(what) => {
                let words = format!("bridge.toml still has {what}. Take that out by hand first");
                assert!(e.message.contains(&words), "{e:?}");
            }
            None => assert!(!e.message.contains("still has"), "{e:?}"),
        }
    }
    assert!(setup.content() == before);
}

/// The own key decides what a new computer may have, so it has to be good.
#[test]
fn an_own_key_that_cannot_be_used_is_not_a_usage_error() {
    let setup = Setup::new();
    crate::init::run(&setup.settings(), &setup.init()).unwrap();
    let add = Change::Computer(name("nas"), new_computer("192.168.1.30", FP2));
    setup.replace_key("bridge.pem", b"not a key");
    let before = setup.content();
    let e = run_in(&setup, &add).unwrap_err();
    assert_eq!(e.code, exit::INVALID, "{e:?}");
    assert!(e.message.contains("bridge.pem"), "{e:?}");
    assert!(e.message.ends_with("Nothing was changed"), "{e:?}");
    assert!(setup.content() == before);
}

/// The hint is about pause and resume, which name this computer.
#[test]
fn a_new_name_has_a_hint_only_for_a_rule_that_names_the_old_one() {
    let pause_and_resume = |text: &str| {
        let blocks: Vec<&str> = text.split("[[control]]").collect();
        let kept = blocks.iter().filter(|b| !b.contains("target = \"pc\""));
        kept.copied().collect::<Vec<_>>().join("[[control]]")
    };
    let hint = "A control rule for pause or resume names this computer";
    let setup = published();
    let e = run_in(&setup, &set("name", "desk")).unwrap_err();
    assert_eq!(e.code, exit::USAGE, "{e:?}");
    assert!(e.message.contains(hint), "{e:?}");

    // This name is not free, and no rule here names the old one.
    let setup = published();
    setup.write_edited(&pause_and_resume(&setup.pc()));
    assert!(!setup.read().edited.unwrap().control.is_empty());
    let e = run_in(&setup, &set("name", "mac")).unwrap_err();
    assert_eq!(e.code, exit::USAGE, "{e:?}");
    assert!(!e.message.contains(hint), "{e:?}");
}

/// Another program holds the accepted copy open, which Windows does not let
/// anyone replace.
fn hold(setup: &Setup, disk: &Disk, writes_before: usize) {
    let path = setup.accepted_path();
    for _ in 0..writes_before {
        disk.at(Step::Rename, &path, || Ok(()));
    }
    for _ in 0..=fsutil::RETRIES {
        disk.at(Step::Rename, &path, || {
            Err(std::io::ErrorKind::PermissionDenied.into())
        });
    }
}

#[test]
fn a_removal_that_was_not_made_says_so() {
    for (bad, writes_before) in [(false, 0), (false, 1), (true, 0)] {
        let setup = published();
        if bad {
            setup.write_edited(&broken(&setup));
        }
        let before = rights(&setup.read_accepted());
        let text_then = text(&setup);
        let disk = Disk::watch();
        hold(&setup, &disk, writes_before);
        let e = run_in(&setup, &remove_computer("mac")).unwrap_err();
        assert_eq!(e.code, exit::ERROR, "{e:?}");
        let first = !bad && writes_before == 0;
        let words = if first {
            "This command changed nothing. Run it again"
        } else {
            "It has the old content, so nothing was taken out of it. Run the same command again"
        };
        assert!(e.message.ends_with(words), "{e:?}");
        assert!(!e.message.contains("in force now"), "{e:?}");
        assert_eq!(rights(&setup.read_accepted()), before);
        assert_eq!(text(&setup), text_then);
        if !bad {
            assert_eq!(rights(&setup.read().in_force.unwrap()), before);
        }

        let done = run_in(&setup, &remove_computer("mac")).unwrap();
        assert!(done.in_force);

        // In its place, and it may not last.
        let setup = published();
        if bad {
            setup.write_edited(&broken(&setup));
        }
        for _ in 0..writes_before {
            disk.at(Step::Renamed, &setup.accepted_path(), || Ok(()));
        }
        disk.at(Step::Renamed, &setup.accepted_path(), || {
            Err(std::io::Error::other("flush failed"))
        });
        let e = run_in(&setup, &remove_computer("mac")).unwrap_err();
        if !first {
            let words = "It has the new content, but nothing shows that it is saved. Run the same command again";
            assert!(e.message.ends_with(words), "{e:?}");
        }
    }
}

/// Something was taken out of `bridge.toml` by hand before, so the same run
/// saves that first. Its own removal is not in the file then.
#[test]
fn a_failed_write_after_another_removal_says_which_content_is_there() {
    for unreadable in [false, true] {
        let setup = published();
        setup.write_edited(&edit(
            &setup.pc(),
            "\"task\", \"result\"]\n\n[[control]]",
            "\"task\"]\n\n[[control]]",
        ));
        let (path, disk) = (setup.accepted_path(), Disk::watch());
        if unreadable {
            let gone = path.clone();
            disk.at(Step::Renamed, &path, || Ok(()));
            disk.at(Step::Renamed, &path, move || {
                std::fs::remove_file(gone)?;
                Err(std::io::Error::other("the drive is away"))
            });
        } else {
            hold(&setup, &disk, 1);
        }
        let e = run_in(&setup, &remove_computer("mac")).unwrap_err();
        assert_eq!(e.code, exit::ERROR, "{e:?}");
        let words = if unreadable {
            "Nothing shows which content it has now, so what should be taken out may still have access. Run the same command again"
        } else {
            "It has the old content, so nothing was taken out of it. Run the same command again"
        };
        assert!(e.message.ends_with(words), "{e:?}");
        if !unreadable {
            let accepted = setup.read_accepted();
            assert!(accepted.computers.contains_key(&name("mac")));
            let done = run_in(&setup, &remove_computer("mac")).unwrap();
            assert!(done.in_force);
        }
    }
}

/// `cq remote clean` runs in the middle, so the steps are done again. What
/// this command took out the first time was still taken out by it.
#[test]
fn a_clean_in_the_middle_of_a_removal_with_a_broken_file() {
    let setup = published();
    setup.write_edited(&broken(&setup));
    let disk = Disk::watch();
    let (bridge, mut list) = (setup.bridge(), setup.list());
    disk.at(Step::Renamed, &setup.accepted_path(), move || {
        list.aliases.get_mut("mac-admin").unwrap().state = State::Removed;
        list.outgoing.clear();
        bridge.write(&bridge.remotes(), &list).unwrap();
        Ok(())
    });
    let done = run_in(&setup, &remove_session("mac-builder")).unwrap();
    assert!(
        done.changes[0].contains("the session mac-builder"),
        "{done:?}"
    );
    assert!(setup.read_accepted().sessions.is_empty());
}

/// Section 3.3: whoever ran the command reads of each repair, also in the
/// text of a warning or an error.
#[test]
fn a_repair_is_never_left_out() {
    let note = "names.json was missing, and was made again from ";
    for alias in ["mac-builder", "mac-other"] {
        for bad in [false, true] {
            let setup = published();
            if bad {
                setup.write_edited(&broken(&setup));
            }
            std::fs::remove_file(setup.bridge().names()).unwrap();
            let text = match run_in(&setup, &remove_session(alias)) {
                Ok(done) => done.warning.clone().unwrap_or_else(|| done.text()),
                Err(e) => e.message,
            };
            assert!(text.contains("Note: "), "{alias} {bad}: {text}");
            assert_eq!(text.matches(note).count(), 1, "{alias} {bad}: {text}");
        }
    }
}

/// A link gets a file in its place, and the command says so.
#[test]
fn a_linked_rules_file_becomes_a_file() {
    let setup = published();
    let path = setup.settings().join(EDITED);
    let target = setup.settings().join("rules-of-pc.toml");
    std::fs::rename(&path, &target).unwrap();
    #[cfg(unix)]
    let made = std::os::unix::fs::symlink(&target, &path);
    #[cfg(windows)]
    let made = std::os::windows::fs::symlink_file(&target, &path);
    if made.is_err() {
        eprintln!("skipped: this account cannot make a link");
        return;
    }
    let before = std::fs::read(&target).unwrap();
    let done = run_in(&setup, &remove_session("mac-builder")).unwrap();
    assert!(!path.is_symlink() && !text(&setup).contains("mac-builder"));
    assert!(std::fs::read(&target).unwrap() == before);
    let note = "bridge.toml was a link, and is a file of its own now. The file that it pointed to stays as it was";
    assert!(done.notes.contains(&note.to_owned()), "{done:?}");

    let done = run_in(&setup, &remove_session("mac-admin")).unwrap();
    assert!(!done.notes.contains(&note.to_owned()), "{done:?}");

    // An error after the file was written has the note too.
    std::fs::rename(&path, &target).unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(&target, &path).unwrap();
    #[cfg(windows)]
    std::os::windows::fs::symlink_file(&target, &path).unwrap();
    let (names, disk) = (setup.bridge().names(), Disk::watch());
    disk.at(Step::Renamed, &names, || Ok(()));
    disk.at(Step::Renamed, &names, || {
        Err(std::io::Error::other("flush failed"))
    });
    let e = run_in(&setup, &remove_computer("mac")).unwrap_err();
    assert!(e.message.contains("bridge.toml has the change"), "{e:?}");
    assert!(e.message.ends_with(note), "{e:?}");
}

#[test]
fn a_note_may_have_any_words() {
    let setup = published();
    let note = "x removed-by-cq-bridge-0 and removed-by-cq-bridge-1";
    let change = Change::Allow {
        from: "mac-builder".to_owned(),
        to: "worker".to_owned(),
        types: vec![Task],
        both_ways: false,
        scope: Some(note.to_owned()),
    };
    run_in(&setup, &change).unwrap();
    assert_eq!(setup.read().edited.unwrap().scopes["worker"], note);
}
