//! A session on this computer starts to use a name at the moment when a rule
//! gives this name to a remote session. One of the two gets it, never both.

use std::sync::{Arc, mpsc};
use std::time::Duration;

use cq::bridge::locks;
use cq::done::DoneRequest;
use cq::error::{CqError, Result, exit};
use cq::faults::{Disk, Step};
use cq::message::{DoneInput, MsgType};
use cq::root::Root;
use cq::send::{Hops, Outgoing};
use cq::watch::{Lines, WatchOptions};
use cq::{claim, dispatch, done, members, requeue, send, watch};

use crate::fixtures::Setup;

const ID: &str = "20270101T120000Z-queue-admin-0a1b";

fn info(to: &str) -> Outgoing {
    Outgoing {
        from: "queue-admin".to_owned(),
        to: to.to_owned(),
        kind: MsgType::Info,
        subject: "s".to_owned(),
        body: "text".to_owned(),
        reply_to: None,
        parent: None,
        status: None,
    }
}

fn send_to(root: &Root, to: &str) -> Result<()> {
    send::send(root, info(to), Hops::Lookup).map(drop)
}

/// `cq done` of `mac-admin` for the message `id`, without an answer.
fn nothing_to_say(id: &str) -> DoneRequest {
    DoneRequest {
        name: "mac-admin".to_owned(),
        id: id.to_owned(),
        status: None,
        reply: false,
        reject: false,
        no_answer: false,
        input: DoneInput::default(),
    }
}

type Command = fn(&Root) -> Result<()>;

/// Every command that gives `mac-admin`, a new name, its first folder.
fn commands() -> Vec<(&'static str, Command)> {
    vec![
        ("send", |root| send_to(root, "mac-admin")),
        ("claim", |root| {
            claim::claim(root, "mac-admin", ID).map(drop)
        }),
        ("requeue", |root| {
            requeue::requeue(root, "mac-admin", ID).map(drop)
        }),
        ("done", |root| {
            done::done(root, nothing_to_say(ID)).map(drop)
        }),
        ("watch", |root| {
            let opts = WatchOptions {
                name: "mac-admin".to_owned(),
                takeover: false,
                max_seconds: Some(0),
                rescan: Duration::from_secs(60),
                fs_events: false,
                member_key: None,
                mode: members::Mode::Monitor,
                idle_after: Duration::from_secs(60),
                idle_every: Duration::from_secs(60),
                target: None,
                session: None,
            };
            watch::watch(root, &opts, &mut Lines(Vec::new())).map(drop)
        }),
        ("dispatch", |root| {
            let program = std::env::current_exe().unwrap();
            let instructions = root.path().join("instructions.md");
            std::fs::write(&instructions, "text").unwrap();
            let opts = dispatch::Options {
                name: "mac-admin".to_owned(),
                codex: program,
                workspace: root.path().to_owned(),
                instructions,
                allow_from: vec!["queue-admin".to_owned()],
                sandbox: dispatch::Sandbox::ReadOnly,
                timeout: Duration::from_secs(1),
                once: true,
            };
            dispatch::dispatch(root, &opts)
        }),
    ]
}

/// A setup whose rules give `mac-admin` to a remote session. With `used`,
/// the bridge has written its files before that.
fn before_the_rule(used: bool) -> Arc<Setup> {
    let setup = Setup::accepted();
    if used {
        setup.update().unwrap();
        for path in [setup.bridge().names(), setup.bridge().remotes()] {
            std::fs::remove_file(path).unwrap();
        }
    }
    Arc::new(setup)
}

/// The update, as another program does it: with locks of its own.
fn update(setup: &Arc<Setup>) -> impl FnOnce() + Send + 'static {
    let setup = setup.clone();
    move || {
        let run = move || assert!(setup.update().unwrap().in_force.is_some());
        std::thread::spawn(run).join().unwrap();
    }
}

fn assert_refused(setup: &Setup, e: &CqError, what: &str) {
    assert_eq!(e.code, exit::REFUSED, "{what}: {e}");
    assert!(e.message.contains("reserved for"), "{what}: {e}");
    let root = Root::at(setup.root());
    assert!(!root.inbox("mac-admin").exists(), "{what}");
    assert!(!root.done("mac-admin").exists(), "{what}");
    // So the name is that of the remote session only.
    let in_force = setup.update().unwrap().in_force.unwrap();
    assert!(in_force.is_alias("mac-admin"), "{what}");
}

/// The rule comes after the command has looked at the name.
#[test]
fn a_name_that_was_given_away_meanwhile_gets_no_folder() {
    for used in [false, true] {
        for (what, command) in commands() {
            let setup = before_the_rule(used);
            let disk = Disk::watch();
            disk.at_step("local.start", update(&setup));
            let e = command(&Root::at(setup.root())).unwrap_err();
            assert_refused(&setup, &e, what);
        }
    }
}

/// The very first rule of this queue comes after the command has seen that
/// there is no bridge.
#[test]
fn a_name_that_the_first_rule_gives_away_gets_no_folder() {
    for (what, command) in commands() {
        let setup = before_the_rule(false);
        let disk = Disk::watch();
        disk.at_step("local.no_bridge", update(&setup));
        let e = command(&Root::at(setup.root())).unwrap_err();
        assert_refused(&setup, &e, what);
    }
}

/// The bridge has looked at the local names and not yet written the list.
/// The command waits for it, and then knows.
#[test]
fn a_command_waits_for_an_update_that_has_looked_already() {
    for used in [false, true] {
        let setup = before_the_rule(used);
        let (tx, rx) = mpsc::channel();
        let (started, wait) = mpsc::channel();
        let disk = Disk::watch();
        let root = Root::at(setup.root());
        disk.at(Step::Rename, &setup.bridge().names(), move || {
            let other = std::thread::spawn(move || {
                let disk = Disk::watch();
                disk.at_step("local.start", move || started.send(()).unwrap());
                tx.send(send_to(&root, "mac-admin")).unwrap();
            });
            wait.recv_timeout(Duration::from_secs(10)).unwrap();
            drop(other);
            Ok(())
        });
        assert!(setup.update().unwrap().in_force.is_some());
        let e = rx.recv_timeout(Duration::from_secs(10)).unwrap();
        let e = e.unwrap_err();
        assert!(e.message.ends_with(". Nothing was sent"), "{e}");
        assert_refused(&setup, &e, "send");
    }
}

/// The other order: the local session was first, so the rule does not count.
#[test]
fn a_name_that_a_local_session_got_first_is_no_alias() {
    for used in [false, true] {
        for (what, command) in commands() {
            let setup = before_the_rule(used);
            // Not found, for some of them. The folder is there all the same.
            let _ = command(&Root::at(setup.root()));
            let root = Root::at(setup.root());
            assert!(root.inbox("mac-admin").is_dir(), "{what}");
            let in_force = setup.update().unwrap().in_force;
            assert!(in_force.is_none(), "{what}");
            send_to(&root, "mac-admin").unwrap();
        }
    }
}

/// `cq done` holds the claim lock when it gives the sender of a task its
/// first inbox for the answer.
#[test]
fn an_answer_to_a_new_name_takes_the_locks_in_order() {
    let setup = before_the_rule(true);
    let root = Root::at(setup.root());
    let task = Outgoing {
        from: "planner".to_owned(),
        to: "queue-admin".to_owned(),
        kind: MsgType::Task,
        ..info("queue-admin")
    };
    let id = send::send(&root, task, Hops::Lookup).unwrap().id;
    claim::claim(&root, "queue-admin", &id).unwrap();
    assert!(!root.inbox("planner").exists());
    let req = DoneRequest {
        name: "queue-admin".to_owned(),
        reply: true,
        input: DoneInput {
            reply: Some("text".to_owned()),
            ..DoneInput::default()
        },
        ..nothing_to_say(&id)
    };
    done::done(&root, req).unwrap();
    assert_eq!(std::fs::read_dir(root.inbox("planner")).unwrap().count(), 1);
}

/// Nobody who uses a name already waits for the bridge.
#[test]
fn a_name_in_use_needs_no_lock() {
    let setup = before_the_rule(true);
    let root = Root::at(setup.root());
    root.ensure_session_dirs("queue-admin").unwrap();
    let _held = locks::aliases(&setup.bridge()).unwrap();
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        tx.send(send_to(&root, "queue-admin")).unwrap();
    });
    rx.recv_timeout(Duration::from_secs(10)).unwrap().unwrap();
}
