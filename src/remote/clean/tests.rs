use std::fs;
use std::rc::Rc;

use super::super::tests::{Fx, LAB, OLD, fx};
use super::*;
use crate::ask::Pretend;
use crate::bridge::fixtures::*;
use crate::bridge::history::{Removed, Stamp};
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
        self.assert_in_history();
    }

    /// Every name of the list, and each registration of `mac`.
    fn assert_in_history(&self) {
        let history = History::usable(&self.fx.bridge).unwrap().unwrap();
        assert!(history.reserved.iter().eq(&alias_list().reserved));
        for alias in alias_list().aliases.values() {
            let registration = alias.registration.as_ref();
            assert!(registration.is_none_or(|r| history.removed.contains_key(r)));
        }
        assert!(history.removed.contains_key(&value(MAC)));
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

/// Refused before anything is shown, marked or removed.
#[track_caller]
fn assert_refused(full: &Full, text: &str) {
    let list = full.list();
    let mut t = Pretend::typing("mac");
    let e = full.clean_with(&mut t).unwrap_err();
    assert_eq!(e.code, exit::REFUSED, "{e}");
    assert!(e.message.contains(text), "{e}");
    assert_eq!(t.shown, "");
    assert!(full.own.iter().chain(&full.others).all(|p| p.exists()));
    assert_eq!(full.list(), list);
}

/// A folder that leads to that of another computer would give its files
/// away.
#[test]
fn clean_refuses_a_redirected_folder() {
    let mac =
        |folder: Folder| move |full: &Full| (full.fx.bridge.folder(folder).join("mac"), folder);
    let stop = |full: &Full| {
        (
            full.fx.bridge.folder(Folder::Stops).join(MAC),
            Folder::Stops,
        )
    };
    let whole = |folder: Folder| move |full: &Full| (full.fx.bridge.folder(folder), folder);
    type Place<'a> = &'a dyn Fn(&Full) -> (PathBuf, Folder);
    let places: [Place; 10] = [
        &mac(Folder::Outbox),
        &mac(Folder::Sent),
        &mac(Folder::Staging),
        &mac(Folder::Held),
        &stop,
        &whole(Folder::Holds),
        &whole(Folder::Limits),
        &whole(Folder::Stops),
        &whole(Folder::Tmp),
        &whole(Folder::Locks),
    ];
    for place in places {
        let full = Full::new();
        let (path, folder) = place(&full);
        let place = tempfile::tempdir().unwrap();
        // The folder of another computer, or one outside the queue.
        let target = if path.file_name().unwrap() == "mac" {
            full.fx.bridge.folder(folder).join("pc")
        } else {
            place.path().join("elsewhere")
        };
        fs::rename(&path, &target).unwrap();
        redirect(&path, &target);
        assert_refused(&full, &path.display().to_string());
    }
}

/// The folder leads to that of another computer while the owner reads.
#[test]
fn clean_looks_for_a_redirected_folder_again() {
    let full = Rc::new(Full::new());
    let mut t = Pretend::typing("mac");
    let inner = full.clone();
    t.meanwhile = Box::new(move || {
        let outbox = inner.fx.bridge.folder(Folder::Outbox);
        fs::rename(outbox.join("mac"), outbox.join("pc")).unwrap();
        redirect(&outbox.join("mac"), &outbox.join("pc"));
    });
    let e = full.clean_with(&mut t).unwrap_err();
    assert_eq!(e.code, exit::REFUSED, "{e}");
    full.assert_untouched();
}

/// What an entry says about its computer and its registration counts, not
/// only the folder that it is in, and also when it cannot be read.
#[test]
fn clean_refuses_a_file_that_names_another_computer() {
    let of_lab = || value(&format!("{LAB}-{}", "1".repeat(32)));
    let id = "a".repeat(32);
    let entry = || {
        let mut entry = task_out();
        entry.transfer_id = value(&id);
        entry
    };
    let mut misplaced = entry();
    misplaced.computer = value("lab");
    let mut registered = entry();
    registered.registration = of_lab();
    let mut received = result_in();
    received.remote.computer = value("lab");
    let mut held = result_in();
    held.remote.registration = of_lab();
    let hold = |computer: &str| Hold {
        computer: value(computer),
        by: format!("{computer}-admin"),
        time: value(QUEUED),
        transfer_id: value(CONTROL_IN),
    };
    let stop = |computer: &str| Stop {
        by: format!("{computer}-admin"),
        time: value(QUEUED),
        transfer_id: value(CONTROL_IN),
        reason: format!("asked by {computer}"),
    };
    // The other end alone, in files that no program can read as a record.
    let mut sent_to_lab = entry();
    let Content::Message { message, .. } = &mut sent_to_lab.content else {
        panic!("a control command")
    };
    message.to = "lab-admin".into();
    let mut stop_lab = control_out();
    stop_lab.transfer_id = value(&id);
    let mut pause_lab = stop_lab.clone();
    for (entry, target) in [(&mut stop_lab, "lab-admin"), (&mut pause_lab, "lab")] {
        let Content::Control { control } = &mut entry.content else {
            panic!("a message")
        };
        control.target = target.into();
    }
    let mut from_lab = result_in();
    from_lab.message.from = "lab-admin".into();
    let own = |folder: &str| format!("{folder}/mac/{id}.json");
    for (path, bytes) in [
        (own("outbox"), bridge::file_bytes(&sent_to_lab)),
        (own("sent"), bridge::file_bytes(&sent_to_lab)),
        (own("outbox"), bridge::file_bytes(&stop_lab)),
        (own("outbox"), bridge::file_bytes(&pause_lab)),
        (own("staging"), bridge::file_bytes(&from_lab)),
        (own("held"), bridge::file_bytes(&from_lab)),
        (own("outbox"), bridge::file_bytes(&misplaced)),
        (own("outbox"), bridge::file_bytes(&registered)),
        (own("outbox"), br#"{"computer":"lab"}"#.to_vec()),
        (own("sent"), bridge::file_bytes(&misplaced)),
        (own("staging"), bridge::file_bytes(&received)),
        (own("held"), bridge::file_bytes(&held)),
        (
            format!("holds/{LAB}.json"),
            bridge::file_bytes(&hold("mac")),
        ),
        (
            format!("holds/{MAC}.json"),
            bridge::file_bytes(&hold("lab")),
        ),
        (
            format!("stops/{LAB}/worker.json"),
            bridge::file_bytes(&stop("mac")),
        ),
        (
            format!("stops/{MAC}/other.json"),
            bridge::file_bytes(&stop("lab")),
        ),
    ] {
        let full = Full::new();
        full.fx.register_lab();
        let file = full.fx.bridge.dir().join(&path);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(&file, bytes).unwrap();
        // Without the separators, which differ by platform.
        assert_refused(&full, file.file_name().unwrap().to_str().unwrap());
        assert!(file.exists(), "{path}");
    }
}

/// An alias that the list does not have any more still starts with its
/// computer. A local session can have a name that looks like an alias.
#[test]
fn clean_removes_files_of_a_lost_alias_and_of_any_local_session() {
    let full = Full::new();
    full.fx.register_lab();
    let id = "a".repeat(32);
    let gone = || value(&format!("{}-{}", "7".repeat(32), "1".repeat(32)));
    let mut entry = task_out();
    entry.transfer_id = value(&id);
    entry.registration = gone();
    let Content::Message { message, .. } = &mut entry.content else {
        panic!("a control command")
    };
    message.to = "mac-lost".into();
    message.from = "lab-worker".into();
    let mut held = result_in();
    held.message.from = "mac-lost".into();
    held.message.to = "lab-worker".into();
    held.remote.from = "lab-admin".into();
    held.remote.registration = gone();
    let mut files = Vec::new();
    for (folder, bytes) in [
        (Folder::Outbox, bridge::file_bytes(&entry)),
        (Folder::Sent, bridge::file_bytes(&entry)),
        (Folder::Staging, bridge::file_bytes(&held)),
        (Folder::Held, bridge::file_bytes(&held)),
    ] {
        let file = message_file(&full.fx.bridge.folder(folder).join("mac"), &id);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(&file, bytes).unwrap();
        files.push(file);
    }
    full.clean().unwrap();
    assert!(files.iter().all(|file| !file.exists()));
}

/// Files that name only another computer are none of its business.
#[test]
fn clean_leaves_what_the_registration_of_another_computer_has() {
    let full = Full::new();
    full.fx.register_lab();
    let hold = full.fx.hold(LAB, "lab", "2026-12-31T10:00:00Z");
    let broken = full.fx.bridge.stop(&value(LAB), "worker").unwrap();
    fs::create_dir_all(broken.parent().unwrap()).unwrap();
    fs::write(&broken, "{").unwrap();
    full.clean().unwrap();
    assert!(hold.exists() && broken.exists());
    assert!(full.own.iter().all(|p| !p.exists()));
}

/// Only a missing folder is empty. In one that cannot be listed, a stop can
/// still be active.
#[test]
fn clean_fails_when_a_folder_cannot_be_listed() {
    for folder in [Folder::Stops, Folder::Holds] {
        let full = Full::new();
        let dir = full.fx.bridge.folder(folder);
        fs::remove_dir_all(&dir).unwrap();
        fs::write(&dir, "").unwrap();
        let e = full.clean().unwrap_err();
        assert_eq!(e.code, exit::ERROR, "{e}");
        assert!(e.message.contains(&dir.display().to_string()), "{e}");
        assert_eq!(full.list(), alias_list());
        fs::remove_file(&dir).unwrap();
        full.clean().unwrap();
    }
}

/// The folder can be listed when the owner sees the files, and not when the
/// removals of an earlier run are made durable.
#[test]
fn a_folder_that_cannot_be_listed_at_the_end_is_named() {
    let full = Full::new();
    let stops = full.fx.bridge.folder(Folder::Stops);
    let disk = Disk::watch();
    let dir = stops.clone();
    disk.at(Step::Renamed, &full.fx.bridge.remotes(), move || {
        fs::remove_dir_all(&dir)?;
        fs::write(&dir, "")
    });
    let e = full.clean().unwrap_err();
    assert_eq!(e.code, exit::ERROR, "{e}");
    assert!(e.message.contains(&stops.display().to_string()), "{e}");
}

/// `cq remote list` holds `bridge.lock` for a moment to see whether a bridge
/// runs. That is not a bridge.
#[test]
fn clean_waits_for_a_lock_that_is_held_for_a_moment() {
    let full = Full::new();
    let look = || {
        let lock = locks::bridge(&full.fx.bridge).unwrap().unwrap();
        std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(400));
            drop(lock);
        })
    };
    let first = look();
    let second = Rc::new(std::cell::RefCell::new(None));
    let mut t = Pretend::typing("mac");
    let (bridge, started) = (full.fx.bridge.clone(), second.clone());
    t.meanwhile = Box::new(move || {
        let lock = locks::bridge(&bridge).unwrap().unwrap();
        *started.borrow_mut() = Some(std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(400));
            drop(lock);
        }));
    });
    full.clean_with(&mut t).unwrap();
    full.assert_cleaned();
    first.join().unwrap();
    second.borrow_mut().take().unwrap().join().unwrap();
}

/// The bridge waits for the hold lock with the rules lock held. So `clean`
/// has it only while it looks at a hold again and removes it.
#[test]
fn clean_holds_the_hold_lock_only_for_a_hold() {
    let full = Full::new();
    let is_held = |bridge: &Bridge| {
        let file = fsutil::open_lock_file(&bridge.holds_lock()).unwrap();
        matches!(file.try_lock(), Err(std::fs::TryLockError::WouldBlock))
    };
    let looked = Rc::new(std::cell::RefCell::new(Vec::new()));
    let disk = Disk::watch();
    let (bridge, seen) = (full.fx.bridge.clone(), looked.clone());
    disk.at(Step::Rename, &full.fx.bridge.remotes(), move || {
        seen.borrow_mut().push(("mark", is_held(&bridge)));
        Ok(())
    });
    let (bridge, seen) = (full.fx.bridge.clone(), looked.clone());
    disk.at_step("clean.hold", move || {
        seen.borrow_mut().push(("hold", is_held(&bridge)));
    });
    full.clean().unwrap();
    assert_eq!(*looked.borrow(), [("mark", false), ("hold", true)]);
    assert!(!is_held(&full.fx.bridge));
}

/// It stays, and the owner learns of it. The rest goes.
#[test]
fn clean_leaves_a_hold_that_changed_in_the_last_moment() {
    let full = Full::new();
    let hold = full.fx.bridge.hold(&value(MAC));
    assert!(hold.exists());
    let disk = Disk::watch();
    let path = hold.clone();
    disk.at_step("clean.hold", move || fs::write(&path, "another").unwrap());
    let e = full.clean().unwrap_err();
    assert_eq!(e.code, exit::ERROR, "{e}");
    let line = format!("{}: it changed meanwhile", hold.display());
    assert!(e.message.ends_with(&line), "{e}");
    assert_eq!(fs::read(&hold).unwrap(), b"another");
    full.clean().unwrap();
    full.assert_cleaned();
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
    for (at, history) in [
        (Step::Rename, false),
        (Step::Renamed, false),
        (Step::Rename, true),
        (Step::Renamed, true),
    ] {
        let full = Full::new();
        let bridge = &full.fx.bridge;
        let path = if history {
            bridge.names()
        } else {
            bridge.remotes()
        };
        let disk = Disk::watch();
        for _ in 0..if at == Step::Rename { 4 } else { 1 } {
            disk.at(at, &path, || Err(std::io::Error::other("no disk")));
        }
        let e = full.clean().unwrap_err();
        assert_eq!(e.code, exit::ERROR, "{e}");
        assert!(e.message.contains("no file was removed"), "{e}");
        assert!(full.own.iter().chain(&full.others).all(|p| p.exists()));
        if history {
            // The list does not say what the history may not have.
            assert!(
                e.message
                    .contains("is not marked as removed in remotes.json"),
                "{e}"
            );
            full.assert_untouched();
        } else {
            full.assert_in_history();
        }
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

/// The registrations are in the history before the list has the mark.
#[test]
fn a_crash_after_the_history_leaves_the_list() {
    let full = Full::new();
    let disk = Disk::watch();
    let clean = || full.clean();
    assert!(disk.crash_after("clean.history", clean).is_none());
    disk.power_cut();
    full.assert_untouched();
    full.assert_in_history();
    full.clean().unwrap();
    full.assert_cleaned();
}

/// What only the history knows stays in it, and it stays as it is when it
/// cannot be read.
#[test]
fn clean_adds_to_the_history_and_never_replaces_a_damaged_one() {
    let full = Full::new();
    let path = full.fx.bridge.names();
    fs::write(&path, "{").unwrap();
    assert_refused(&full, "names.json");
    assert_eq!(fs::read(&path).unwrap(), b"{");

    // Damaged while the owner reads.
    fs::remove_file(&path).unwrap();
    let mut t = Pretend::typing("mac");
    let inner = path.clone();
    t.meanwhile = Box::new(move || fs::write(&inner, "{").unwrap());
    let e = full.clean_with(&mut t).unwrap_err();
    assert_eq!(e.code, exit::REFUSED, "{e}");
    full.assert_untouched();

    let mut history = History::default();
    history.reserved.insert("nas-admin".to_owned());
    history.accepted = Some(Stamp::first().unwrap());
    let lab = Removed {
        computer: value("lab"),
        alias: None,
    };
    history.removed.insert(value(LAB), lab);
    full.fx.bridge.write(&path, &history).unwrap();
    full.clean().unwrap();
    let after = History::usable(&full.fx.bridge).unwrap().unwrap();
    assert!(after.reserved.is_superset(&history.reserved));
    assert_eq!(after.removed[&value(LAB)], history.removed[&value(LAB)]);
    assert!(after.is_removed(&value(MAC)));
    assert_eq!(after.accepted, history.accepted);
}

/// The way out without a backup that the error names.
#[test]
fn clean_makes_a_history_again_that_was_moved_away() {
    let full = Full::new();
    let path = full.fx.bridge.names();
    fs::write(&path, "{").unwrap();
    assert_refused(&full, "move names.json out of bridge/");
    fs::rename(&path, full.fx.bridge.dir().join("../names.old")).unwrap();
    full.clean().unwrap();
    full.assert_cleaned();
    full.assert_in_history();
}

/// `cq-bridge` makes a lost list again without the removed entries. Files
/// that name only a registration are still those of its computer.
#[test]
fn clean_after_a_repair_knows_the_registrations_of_the_history() {
    let full = Full::new();
    let bridge = &full.fx.bridge;
    let mut list = alias_list();
    let mut history = History::default();
    history.add(&list);
    history.remove(&list, |_, _| true);
    bridge.write(&bridge.names(), &history).unwrap();
    list.computers.clear();
    list.aliases.clear();
    list.outgoing.clear();
    list.outgoing_control.clear();
    bridge.write(&bridge.remotes(), &list).unwrap();
    // Only its name says whose it is.
    let hold = bridge.hold(&value(MAC));
    fs::write(&hold, "{").unwrap();

    let view = View::of(&full.fx.root);
    assert_eq!(view.registered(&value(MAC_ADMIN)), Some(value("mac")));
    let state = view.computer(&value("mac")).state;
    assert_eq!(state, Some(InForce::Removed));
    full.clean().unwrap();
    assert!(full.own.iter().all(|p| !p.exists()));
    assert!(!hold.exists());
    assert!(full.others.iter().all(|p| p.exists()));
}

/// The names stay reserved when the list is lost after `clean`.
#[test]
fn a_list_lost_after_clean_counts_as_damaged() {
    let full = Full::new();
    full.clean().unwrap();
    fs::remove_file(full.fx.bridge.remotes()).unwrap();
    let aliases = Aliases::of(&full.fx.root);
    assert!(aliases.reserved().iter().eq(&alias_list().reserved));
    let e = full.clean().unwrap_err();
    assert_eq!(e.code, exit::REFUSED, "{e}");
    assert!(e.message.contains("it is missing"), "{e}");
}

/// One removal may not last. That does not keep the others.
#[test]
fn a_file_that_may_come_back_is_named() {
    let full = Full::new();
    let disk = Disk::watch();
    let tmp = full.fx.bridge.folder(Folder::Tmp);
    // The first two can be those of the history and the mark.
    disk.at(Step::Flush, &tmp, || Ok(()));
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

/// The same again gives the same, so the text does not ask for it.
#[test]
fn a_full_history_without_the_names_says_what_helps() {
    let full = Full::new();
    let bridge = &full.fx.bridge;
    let mut history = History::default();
    let left = 4 * 1024 * 1024 - crate::bridge::file_bytes(&history).len();
    let names = (0..left / 39).map(|n| format!("nas-{n:0>27}"));
    history.reserved.extend(names);
    bridge.write(&bridge.names(), &history).unwrap();
    let e = full.clean().unwrap_err();
    assert_eq!(e.code, exit::ERROR, "{e}");
    for part in ["names.json: it is full", "use a new queue root"] {
        assert!(e.message.contains(part), "{part}: {e}");
    }
    assert!(!e.message.contains("again"), "{e}");
    full.assert_untouched();
}
