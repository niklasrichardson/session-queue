use std::fs;
use std::rc::Rc;

use super::super::tests::{Fx, OLD, fx};
use super::*;
use crate::ask::Pretend;
use crate::bridge::fixtures::*;
use crate::faults::{Disk, Step};

/// A queue with something of `mac` in every folder. The entry of `lab`, its
/// hold, and the messages here are not to be touched.
struct Full {
    fx: Fx,
    /// The files that go.
    own: Vec<PathBuf>,
    /// The other ones.
    others: Vec<PathBuf>,
}

impl Full {
    fn new() -> Self {
        let fx = fx();
        let bridge = &fx.bridge;
        let mac = value("mac");
        let at = |folder, id| bridge.transfer(folder, &mac, &value(id));
        fx.outbox(&task_out());
        fx.outbox(&in_state(result_out(), State::Unclear));
        let sent = in_state(control_out(), State::Applied);
        bridge.write(&at(Folder::Sent, CONTROL_OUT), &sent).unwrap();
        fx.held();
        bridge
            .write(&at(Folder::Staging, TASK_IN), &task_in())
            .unwrap();
        bridge
            .write(&at(Folder::Prepared, TASK_IN), &task_in_prepared())
            .unwrap();
        let limits = limits(bridge, &mac);
        fs::write(&limits, "{}").unwrap();
        fs::write(bridge.replay(), "{}").unwrap();

        // Under an earlier registration, and one that nobody can read.
        let old_hold = fx.hold(OLD, "mac", "2026-12-31T10:00:00Z");
        let hold = bridge.hold(&value(MAC));
        fs::write(&hold, "{").unwrap();
        let of_lab = fx.hold(&"e".repeat(32), "lab", "2026-12-31T10:00:00Z");
        let stop = bridge.stop(&value(MAC), "worker").unwrap();
        let flag = Stop {
            by: "mac-admin".to_owned(),
            time: value("2026-12-31T10:00:00Z"),
            transfer_id: value(CONTROL_IN),
            reason: "asked by mac".to_owned(),
        };
        bridge.write(&stop, &flag).unwrap();

        let mut others = vec![
            at(Folder::Prepared, TASK_IN),
            bridge.receipt(&value(RESULT_IN)),
            bridge.replay(),
            of_lab,
        ];
        let root = &fx.root;
        root.ensure_session_dirs("queue-admin").unwrap();
        let bytes = bridge::file_bytes(&task_in());
        for dir in [
            root.inbox("queue-admin"),
            root.done("queue-admin"),
            root.dlq("queue-admin"),
        ] {
            fs::create_dir_all(&dir).unwrap();
            let path = message_file(&dir, TASK_IN_ID);
            fs::write(&path, &bytes).unwrap();
            others.push(path);
        }
        let claimed = message_file(&root.processing("queue-admin"), RESULT_IN_ID);
        fs::write(&claimed, bridge::file_bytes(&result_in())).unwrap();
        others.push(claimed);
        Self {
            own: vec![
                at(Folder::Outbox, TASK_OUT),
                at(Folder::Outbox, RESULT_OUT),
                at(Folder::Sent, CONTROL_OUT),
                at(Folder::Staging, TASK_IN),
                at(Folder::Held, RESULT_IN),
                limits,
                old_hold,
                hold,
                stop,
            ],
            others,
            fx,
        }
    }

    fn clean(&self) -> Result<String> {
        self.clean_with(&mut Pretend::typing("mac"))
    }

    fn clean_with(&self, terminal: &mut Pretend) -> Result<String> {
        clean(&self.fx.root, terminal, "mac")
    }

    fn list(&self) -> AliasList {
        AliasList::read(&self.fx.bridge).unwrap()
    }

    fn assert_untouched(&self) {
        assert!(self.own.iter().chain(&self.others).all(|p| p.exists()));
        assert_eq!(self.list(), alias_list());
    }

    fn assert_cleaned(&self) {
        let left: Vec<_> = self.own.iter().filter(|p| p.exists()).collect();
        assert!(left.is_empty(), "{left:?}");
        assert!(self.others.iter().all(|p| p.exists()));
        self.assert_marked();
    }

    fn assert_marked(&self) {
        let list = self.list();
        let mut expected = alias_list();
        for alias in expected.aliases.values_mut() {
            alias.state = InForce::Removed;
        }
        for computer in expected.computers.values_mut() {
            computer.state = InForce::Removed;
        }
        expected.outgoing.clear();
        expected.outgoing_control.clear();
        expected.written_by = list.written_by.clone();
        assert!(expected.written_by.starts_with("cq "));
        // The registrations and the reserved names too.
        assert_eq!(list, expected);
    }
}

#[test]
fn clean_removes_the_files_of_one_computer_and_nothing_else() {
    let full = Full::new();
    let text = full.clean().unwrap();
    full.assert_cleaned();
    assert!(text.contains("Removed files: 9\n"), "{text}");
    assert!(text.contains("still paused by"), "{text}");
    // An alias is refused, and never a local session.
    let send = crate::outbox::Route::to_session(&full.list(), "mac-admin");
    assert_eq!(send.unwrap_err().code, exit::REFUSED);

    // Again, without a question.
    let mut t = Pretend::typing("");
    let text = full.clean_with(&mut t).unwrap();
    assert_eq!(t.shown, "");
    assert!(text.contains("Removed files: 0\n"), "{text}");
    full.assert_cleaned();
}

#[test]
fn clean_shows_what_goes_and_what_stays() {
    let full = Full::new();
    let mut t = Pretend::typing("mac");
    full.clean_with(&mut t).unwrap();
    for text in [
        "  ALIAS name=mac-admin state=active\n",
        "  ALIAS name=mac-writer state=prepared\n",
        "  STOP name=worker by=mac-admin since=2026-12-31T10:00:00Z\n",
        "OUTGOING from=queue-admin to=mac-admin type=task state=",
        r#"subject="Review the diff""#,
        "  HELD from=mac-admin to=queue-admin age=",
        "  finished entries in sent/: 1\n",
        "  leftover files in staging/: 1\n",
        "  CLAIMED by=queue-admin from=mac-admin type=result age=",
        "  UNCLAIMED for=queue-admin from=mac-admin type=task age=",
        "These messages stay where they are. They can no longer be answered. Finish a claimed one with cq done --as NAME ID.\n",
        "No bridge runs, but mac is still active.",
        "stay reserved",
        "Type mac to go on: ",
    ] {
        assert!(t.shown.contains(text), "{text}: {}", t.shown);
    }
    assert_eq!(t.shown.matches("  HOLD ").count(), 2, "{}", t.shown);
    for body in ["Two findings.", "Please r"] {
        assert!(!t.shown.contains(body), "{}", t.shown);
    }
    assert!(!t.shown.contains("lab"), "{}", t.shown);
}

#[test]
fn clean_changes_nothing_without_the_owner() {
    let full = Full::new();
    let mut away = Pretend::typing("mac");
    away.there = false;
    for mut t in [away, Pretend::typing(""), Pretend::typing("lab")] {
        let e = full.clean_with(&mut t).unwrap_err();
        assert_eq!(e.code, exit::REFUSED, "{e}");
        full.assert_untouched();
    }
    let e = clean(&full.fx.root, &mut Pretend::typing("pc"), "pc").unwrap_err();
    assert_eq!(e.code, exit::NOT_FOUND, "{e}");
}

/// The mark needs a list that can be used.
#[test]
fn clean_is_refused_without_a_usable_alias_list() {
    let full = Full::new();
    let path = full.fx.bridge.remotes();
    let refused = |text: &str| {
        let mut t = Pretend::typing("mac");
        let e = full.clean_with(&mut t).unwrap_err();
        assert_eq!(e.code, exit::REFUSED, "{e}");
        assert!(e.message.contains(text), "{e}");
        assert_eq!(t.shown, "");
        assert!(full.own.iter().all(|p| p.exists()));
    };
    for (list, text) in [
        (r#"{"format":2,"written_by":"x","reserved":[]}"#, "format 2"),
        ("{", "cannot be read"),
    ] {
        fs::write(&path, list).unwrap();
        refused(text);
    }
    fs::remove_file(&path).unwrap();
    refused("there is no alias list");
}

#[test]
fn an_active_computer_is_cleaned_only_without_a_bridge() {
    let full = Full::new();
    let bridge = &full.fx.bridge;
    let running = locks::bridge(bridge).unwrap().unwrap();
    let mut t = Pretend::typing("mac");
    let e = full.clean_with(&mut t).unwrap_err();
    assert_eq!(e.code, exit::REFUSED, "{e}");
    assert!(e.message.contains("cq-bridge computer remove mac"), "{e}");
    assert_eq!(t.shown, "");
    full.assert_untouched();
    drop(running);

    // One that starts while the owner reads.
    let mut t = Pretend::typing("mac");
    let started = Rc::new(std::cell::RefCell::new(None));
    let (inner, holder) = (bridge.clone(), started.clone());
    t.meanwhile = Box::new(move || {
        *holder.borrow_mut() = locks::bridge(&inner).unwrap();
    });
    let e = full.clean_with(&mut t).unwrap_err();
    assert_eq!(e.code, exit::REFUSED, "{e}");
    assert!(e.message.contains("a bridge runs"), "{e}");
    full.assert_untouched();

    // It removed the computer, and goes on for the others.
    let mut list = alias_list();
    for alias in list.aliases.values_mut() {
        alias.state = InForce::Removed;
    }
    for computer in list.computers.values_mut() {
        computer.state = InForce::Removed;
    }
    list.outgoing.clear();
    list.outgoing_control.clear();
    bridge.write(&bridge.remotes(), &list).unwrap();
    assert!(started.borrow().is_some());
    let mut t = Pretend::typing("mac");
    full.clean_with(&mut t).unwrap();
    assert!(!t.shown.contains("still active"), "{}", t.shown);
    full.assert_cleaned();
}

/// No bridge can start before the end.
#[test]
fn clean_of_an_active_computer_keeps_the_bridge_out() {
    let full = Full::new();
    let bridge = full.fx.bridge.clone();
    let runs = Rc::new(std::cell::Cell::new(false));
    let seen = runs.clone();
    let disk = Disk::watch();
    disk.at(Step::Renamed, &bridge.remotes(), move || {
        seen.set(locks::bridge(&bridge).unwrap().is_none());
        Ok(())
    });
    full.clean().unwrap();
    assert!(runs.get());
    full.assert_cleaned();
}

/// Anything of `mac` that is new, gone or different.
#[test]
fn clean_changes_nothing_when_something_changed_meanwhile() {
    type Change = fn(&Fx);
    let changes: [Change; 7] = [
        |fx| {
            let mut entry = task_out();
            entry.transfer_id = value(&"a".repeat(32));
            fx.outbox(&entry);
        },
        |fx| fx.outbox(&in_state(task_out(), State::Tried)),
        |fx| {
            let _ = fs::remove_file(fx.bridge.stop(&value(MAC), "worker").unwrap());
        },
        |fx| {
            fx.hold(MAC, "mac", "2026-12-31T11:00:00Z");
        },
        |fx| {
            let mut list = alias_list();
            list.outgoing.clear();
            list.aliases.get_mut("mac-admin").unwrap().state = InForce::Removed;
            fx.bridge.write(&fx.bridge.remotes(), &list).unwrap();
        },
        // A claim, and a new message.
        |fx| {
            let from = message_file(&fx.root.inbox("queue-admin"), TASK_IN_ID);
            let to = message_file(&fx.root.processing("queue-admin"), TASK_IN_ID);
            let _ = fs::rename(from, to);
        },
        |fx| {
            fx.root.ensure_session_dirs("worker").unwrap();
            let path = message_file(&fx.root.inbox("worker"), TASK_IN_ID);
            fs::write(path, bridge::file_bytes(&task_in())).unwrap();
        },
    ];
    for (i, change) in changes.into_iter().enumerate() {
        let full = Rc::new(Full::new());
        let mut t = Pretend::typing("mac");
        let inner = full.clone();
        t.meanwhile = Box::new(move || change(&inner.fx));
        let e = full.clean_with(&mut t).unwrap_err();
        assert_eq!(e.code, exit::REFUSED, "{i}: {e}");
        assert!(e.message.contains("changed while you were reading"), "{e}");
        let gone = full.own.iter().filter(|p| !p.exists()).count();
        assert_eq!(gone, usize::from(i == 2), "{i}");
        let mac = &full.list().computers[&value("mac")];
        assert_eq!(mac.state, InForce::Active, "{i}");
    }
}

/// What is about others may change.
#[test]
fn a_change_of_another_computer_does_not_stop_clean() {
    let full = Rc::new(Full::new());
    let mut t = Pretend::typing("mac");
    let inner = full.clone();
    t.meanwhile = Box::new(move || {
        inner
            .fx
            .hold(&"f".repeat(32), "lab", "2026-12-31T11:00:00Z");
    });
    full.clean_with(&mut t).unwrap();
    full.assert_cleaned();
}

#[test]
fn nothing_is_removed_before_the_mark_lasts() {
    for at in [Step::Rename, Step::Renamed] {
        let full = Full::new();
        let path = full.fx.bridge.remotes();
        let disk = Disk::watch();
        for _ in 0..if at == Step::Rename { 4 } else { 1 } {
            disk.at(at, &path, || Err(std::io::Error::other("no disk")));
        }
        let e = full.clean().unwrap_err();
        assert_eq!(e.code, exit::ERROR, "{e}");
        assert!(e.message.contains("no file was removed"), "{e}");
        assert!(full.own.iter().chain(&full.others).all(|p| p.exists()));
        full.clean().unwrap();
        disk.power_cut();
        full.assert_cleaned();
    }
}

/// The mark is there after a crash, and the next run does the rest.
#[test]
fn a_crash_leaves_the_rest_for_the_next_run() {
    for (step, left) in [("clean.marked", 9), ("clean.removed", 8)] {
        let full = Full::new();
        let disk = Disk::watch();
        assert!(disk.crash_after(step, || full.clean()).is_none());
        disk.power_cut();
        full.assert_marked();
        assert!(full.others.iter().all(|p| p.exists()));
        let there = full.own.iter().filter(|p| p.exists()).count();
        assert_eq!(there, left, "{step}");
        let mut t = Pretend::typing("mac");
        full.clean_with(&mut t).unwrap();
        assert!(t.shown.contains("  OUTGOING "), "{}", t.shown);
        full.assert_cleaned();
    }
}

/// One removal may not last. That does not keep the others.
#[test]
fn a_file_that_may_come_back_is_named() {
    let full = Full::new();
    let disk = Disk::watch();
    let tmp = full.fx.bridge.folder(Folder::Tmp);
    // The first flush can be that of the mark.
    disk.at(Step::Flush, &tmp, || Ok(()));
    disk.fail_flush(&tmp);
    let e = full.clean().unwrap_err();
    assert_eq!(e.code, exit::ERROR, "{e}");
    let named = |p: &&PathBuf| e.message.contains(&p.display().to_string());
    assert_eq!(full.own.iter().filter(named).count(), 1, "{e}");
    full.assert_cleaned();
    let text = full.clean().unwrap();
    assert!(text.contains("Removed files: 0\n"), "{text}");
    disk.power_cut();
    full.assert_cleaned();
}

/// A flag that cannot be read and names no registration of `mac` can be of
/// another computer.
#[test]
fn clean_leaves_a_flag_that_nobody_can_tell() {
    let full = Full::new();
    let path = full.fx.bridge.hold(&value(&"d".repeat(32)));
    fs::write(&path, "{").unwrap();
    let mut t = Pretend::typing("mac");
    full.clean_with(&mut t).unwrap();
    assert!(path.exists());
    assert!(!t.shown.contains(&"d".repeat(32)), "{}", t.shown);
}
