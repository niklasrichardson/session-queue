use std::fs;

use super::*;
use crate::ask::Pretend;
use crate::bridge::fixtures::*;
use crate::bridge::history::History;
use crate::bridge::incoming::Target;
use crate::bridge::receipt::Code;
use crate::faults::Disk;

/// The registration of an earlier stay of `mac`.
pub(super) const OLD: &str = "000102030405060708090a0b0c0d0e0f";

pub(super) struct Fx {
    _dir: tempfile::TempDir,
    pub root: Root,
    pub bridge: Bridge,
}

/// A queue with the alias list of the fixtures.
pub(super) fn fx() -> Fx {
    let dir = tempfile::tempdir().unwrap();
    let root = Root::at(dir.path().to_owned());
    root.init().unwrap();
    let bridge = Bridge::of(&root);
    bridge.make_durable(&Folder::ALL).unwrap();
    bridge.write(&bridge.remotes(), &alias_list()).unwrap();
    Fx {
        _dir: dir,
        root,
        bridge,
    }
}

impl Fx {
    /// A hold of `computer` under `registration`. Returns its file.
    pub fn hold(&self, registration: &str, computer: &str, time: &str) -> PathBuf {
        let path = self.bridge.hold(&value(registration));
        let hold = Hold {
            computer: value(computer),
            by: format!("{computer}-admin"),
            time: value(time),
            transfer_id: value(CONTROL_IN),
        };
        self.bridge.write(&path, &hold).unwrap();
        path
    }

    pub fn outbox(&self, entry: &Entry) {
        let path = self
            .bridge
            .transfer(Folder::Outbox, &entry.computer, &entry.transfer_id);
        self.bridge.write(&path, entry).unwrap();
    }

    pub fn receipt(&self, record: &Finished) {
        let path = self.bridge.receipt(&record.transfer.transfer_id);
        self.bridge.write(&path, record).unwrap();
    }

    pub fn held(&self) {
        let received = result_in();
        let id = &received.remote.transfer_id;
        let path = self.bridge.transfer(Folder::Held, &value("mac"), id);
        self.bridge.write(&path, &received).unwrap();
        self.receipt(&finished(
            result_in_prepared(Target::Held),
            Outcome::Held,
            Some(Code::SecondResult),
        ));
    }

    fn lift(&self, terminal: &mut Pretend) -> Result<String> {
        lift(&self.root, terminal, "mac")
    }
}

const NOON: &str = "2026-12-31T12:00:00Z";

#[test]
fn list_has_one_line_per_computer() {
    let fx = fx();
    fx.hold(MAC, "mac", NOON);
    // Queued until 2027 or 2099: the test does not depend on the day.
    let mut entry = task_out();
    entry.expires_at = value("2099-01-01T00:00:00Z");
    fx.outbox(&entry);
    fx.outbox(&in_state(result_out(), State::Unclear));
    fx.receipt(&finished(
        task_in_prepared(),
        Outcome::Unclear,
        Some(Code::Crash),
    ));
    fx.held();
    assert_eq!(
        list(&fx.root, false),
        "COMPUTER name=lab state=removed waiting=0 unclear=0 held=0 hold=- bridge=stopped\n\
         COMPUTER name=mac state=active waiting=1 unclear=2 held=1 hold=2026-12-31T12:00:00Z bridge=stopped\n"
    );
    assert!(!fx.bridge.bridge_lock().exists());
    let json: Value = serde_json::from_str(&list(&fx.root, true)).unwrap();
    assert_eq!(json["bridge"], "stopped");
    assert_eq!(json["problem"], Value::Null);
    assert_eq!(json["computers"][1]["unclear"], 2);
    assert_eq!(json["computers"][1]["holds"][0]["by"], "mac-admin");
    let mac = Counts {
        waiting: 1,
        unclear: 2,
        hold: true,
    };
    let all = [(value("lab"), Counts::default()), (value("mac"), mac)];
    assert_eq!(counts(&fx.root), BTreeMap::from(all));
}

#[test]
fn list_tells_whether_a_bridge_runs() {
    let fx = fx();
    let running = locks::bridge(&fx.bridge).unwrap().unwrap();
    assert!(list(&fx.root, false).contains("bridge=running"));
    drop(running);
    assert!(list(&fx.root, false).contains("bridge=stopped"));
}

/// Files in `bridge/` that cannot be used are counted and named, never left
/// out without a word.
#[test]
fn a_file_that_cannot_be_read_is_shown() {
    let fx = fx();
    let entry = task_out();
    let path = fx
        .bridge
        .transfer(Folder::Outbox, &entry.computer, &entry.transfer_id);
    fx.outbox(&entry);
    fs::write(&path, "{").unwrap();
    fs::write(fx.bridge.folder(Folder::Holds).join("x.json"), "{").unwrap();
    let out = list(&fx.root, false);
    assert!(
        out.contains("name=mac") && out.contains("unreadable=1"),
        "{out}"
    );
    assert!(out.contains("\nHOLD by=? since=- file="), "{out}");
    let out = show(&fx.root, "mac", false).unwrap();
    assert!(out.contains("UNREADABLE file="), "{out}");
    let e = show_transfer(&fx.root, "mac", TASK_OUT, false).unwrap_err();
    assert_eq!(e.code, exit::ERROR);
}

/// Without a bridge, an entry whose time is over stays in the file as it was.
#[test]
fn an_entry_whose_time_is_over_shows_as_finished() {
    let now: Time = value("2027-06-01T00:00:00Z");
    let entry = |state| in_state(task_out(), state);
    assert_eq!(shown_state(&entry(State::Waiting), now), State::Expired);
    assert_eq!(shown_state(&entry(State::Tried), now), State::Unclear);
    assert_eq!(shown_state(&entry(State::Stored), now), State::Stored);
    let at_the_end = entry(State::Tried).expires_at;
    assert_eq!(shown_state(&entry(State::Tried), at_the_end), State::Tried);
}

#[test]
fn show_has_everything_but_the_texts() {
    let fx = fx();
    fx.hold(MAC, "mac", NOON);
    fx.hold("aa000000000000000000000000000001", "lab", NOON);
    let stop = Stop {
        by: "mac-admin".to_owned(),
        time: value(NOON),
        transfer_id: value(CONTROL_IN),
        reason: "asked by mac".to_owned(),
    };
    let path = fx.bridge.stop(&mac(), "queue-admin").unwrap();
    fx.bridge.write(&path, &stop).unwrap();
    fx.outbox(&task_out());
    fx.outbox(&control_out());
    fx.receipt(&finished(
        control_in_prepared(),
        Outcome::Unclear,
        Some(Code::Crash),
    ));
    fx.held();
    let out = show(&fx.root, "mac", false).unwrap();
    for line in [
        "ALIAS name=mac-admin state=active remote_name=admin\n",
        "ALIAS name=mac-writer state=prepared remote_name=writer\n",
        "HOLD by=mac since=2026-12-31T12:00:00Z\n",
        "STOP name=queue-admin by=mac-admin since=2026-12-31T12:00:00Z\n",
        "to=mac-admin type=task state=",
        "OUTGOING id=- to=mac-builder type=control state=",
        "UNCLEAR id=- from=admin to=queue-admin type=stop outcome=unclear code=crash",
        "type=result code=second-result",
        r#"subject="Review the diff""#,
    ] {
        assert!(out.contains(line), "{line} in {out}");
    }
    let json = show(&fx.root, "mac", true).unwrap();
    let value: Value = serde_json::from_str(&json).unwrap();
    assert_eq!(value["aliases"]["mac-admin"]["state"], "active");
    assert_eq!(value["outgoing"].as_array().unwrap().len(), 2);
    assert_eq!(value["held_results"][0]["code"], "second-result");
    for text in [out, json] {
        assert!(!text.contains("by=lab"), "{text}");
        assert!(!text.contains("Please review"), "{text}");
        assert!(!text.contains("Two findings."), "{text}");
    }
}

#[test]
fn outgoing_has_what_a_session_sent() {
    let fx = fx();
    let hours_ago = |hours: u64| Time::from(timefmt::now() - Duration::from_secs(hours * 3600));
    let sent = |entry: &Entry| {
        let path = fx
            .bridge
            .transfer(Folder::Sent, &entry.computer, &entry.transfer_id);
        fx.bridge.write(&path, entry).unwrap();
    };
    let of = |fx: &Fx, all| outgoing(&fx.root, "queue-admin", all).unwrap().join("\n");
    let none = "TOTAL outgoing=0 waiting=0 tried=0 unclear=0 finished=0";
    assert_eq!(of(&fx, true), none);

    let mut task = in_state(task_out(), State::Tried);
    task.expires_at = value("2099-01-01T00:00:00Z");
    task.next_try = Some(value("2026-12-31T10:17:05Z"));
    fx.outbox(&task);
    // Its time is over.
    let mut control = control_out();
    (control.queued_at, control.expires_at) = (hours_ago(2), hours_ago(1));
    control.next_try = Some(hours_ago(0));
    fx.outbox(&control);
    let mut result = in_state(result_out(), State::Held);
    result.finished_at = Some(hours_ago(25));
    sent(&result);
    let line = |e: &Entry| outgoing_line(e, timefmt::now().into());
    let task_line = format!(
        "OUTGOING id={TASK_OUT_ID} to=mac-admin type=task state=tried tries=1 last_try={} next_try=2026-12-31T10:17:05Z expires=2099-01-01T00:00:00Z code=- transfer={TASK_OUT} subject=\"Review the diff\"",
        word(task.last_try)
    );
    assert_eq!(line(&task), task_line);
    let out = of(&fx, false);
    assert!(out.contains(&task_line), "{out}");
    assert!(
        out.contains(
            "id=- to=mac-builder type=control state=expired tries=0 last_try=- next_try=- "
        ),
        "{out}"
    );
    assert!(out.contains(r#"subject="stop""#), "{out}");
    assert!(!out.contains(RESULT_OUT), "{out}");
    let total = "\nTOTAL outgoing=2 waiting=0 tried=1 unclear=0 finished=1";
    assert!(out.ends_with(total), "{out}");

    let out = of(&fx, true);
    assert!(out.contains(&line(&result)), "{out}");
    assert!(
        out.ends_with("\nTOTAL outgoing=3 waiting=0 tried=1 unclear=0 finished=2"),
        "{out}"
    );
    for text in ["Please review", "All tests pass."] {
        assert!(!out.contains(text), "{out}");
    }
    let mut times: Vec<Time> = [&task, &control, &result].map(|e| e.queued_at).to_vec();
    times.sort_by_key(|t| t.get());
    let first = out.lines().next().unwrap();
    let oldest = [&task, &control, &result]
        .into_iter()
        .find(|e| e.queued_at == times[0] && first.contains(e.transfer_id.as_str()));
    assert!(oldest.is_some(), "{out}");

    // The same entry in both folders: it was moved meanwhile.
    sent(&in_state(task_out(), State::Stored));
    let out = of(&fx, true);
    assert!(
        out.ends_with("\nTOTAL outgoing=3 waiting=0 tried=0 unclear=0 finished=3"),
        "{out}"
    );
    // Another session sent nothing, and an alias cannot look.
    assert_eq!(outgoing(&fx.root, "a", true).unwrap(), [none]);
    let e = outgoing(&fx.root, "mac-admin", true).unwrap_err();
    assert_eq!(e.code, exit::REFUSED);
    fs::write(
        fx.bridge.remotes(),
        r#"{"format":2,"written_by":"x","reserved":[]}"#,
    )
    .unwrap();
    let e = outgoing(&fx.root, "queue-admin", true).unwrap_err();
    assert_eq!(e.code, exit::REFUSED);
}

#[test]
fn show_of_one_transfer_has_its_text() {
    let fx = fx();
    fx.outbox(&task_out());
    fx.held();
    let sent = in_state(result_out(), State::Stored);
    let path = fx
        .bridge
        .transfer(Folder::Sent, &sent.computer, &sent.transfer_id);
    fx.bridge.write(&path, &sent).unwrap();
    for (id, text) in [
        (TASK_OUT, "Please review branch feat/x."),
        (RESULT_OUT, "All tests pass."),
        (RESULT_IN, "Two findings."),
    ] {
        for as_json in [false, true] {
            let out = show_transfer(&fx.root, "mac", id, as_json).unwrap();
            assert!(out.contains(text), "{out}");
        }
    }
    fx.receipt(&finished(
        task_in_prepared(),
        Outcome::Unclear,
        Some(Code::Crash),
    ));
    let out = show_transfer(&fx.root, "mac", TASK_IN, false).unwrap();
    assert!(
        out.starts_with(&format!("RECORD id={TASK_IN_ID} from=mac-admin")),
        "{out}"
    );

    // It belongs to another computer, or nobody has it.
    for (computer, id) in [
        ("lab", TASK_OUT),
        ("lab", TASK_IN),
        ("mac", CONTROL_OUT),
        ("mac", "x"),
        ("pc", TASK_OUT),
        ("../mac", TASK_OUT),
    ] {
        let e = show_transfer(&fx.root, computer, id, false).unwrap_err();
        assert_eq!(e.code, exit::NOT_FOUND, "{computer} {id}: {e}");
    }
    assert_eq!(
        show(&fx.root, "pc", false).unwrap_err().code,
        exit::NOT_FOUND
    );
}

#[test]
fn a_text_from_another_computer_cannot_control_the_terminal() {
    assert_eq!(
        text("a\r\n\tb\u{1b}[2J\u{7}\u{2028}c\rd"),
        "a\n\tb\u{fffd}[2J\u{fffd}\u{fffd}c\u{fffd}d"
    );
}

#[test]
fn lift_removes_every_hold_of_the_computer() {
    let fx = fx();
    let mine = [fx.hold(MAC, "mac", NOON), fx.hold(OLD, "mac", NOON)];
    let broken = fx.bridge.folder(Folder::Holds).join("x.json");
    fs::write(&broken, "").unwrap();
    let lab = fx.hold("aa000000000000000000000000000001", "lab", NOON);
    let stop = fx.bridge.stop(&mac(), "queue-admin").unwrap();
    fs::create_dir_all(stop.parent().unwrap()).unwrap();
    fs::write(&stop, "{}").unwrap();

    let mut t = Pretend::typing("mac");
    let disk = Disk::watch();
    let out = fx.lift(&mut t).unwrap();
    disk.power_cut();
    assert_eq!(
        out,
        "mac does not pause the queue any more\nThe queue is still paused by lab.\n"
    );
    for path in mine.iter().chain([&broken]) {
        assert!(t.shown.contains(&path.display().to_string()), "{}", t.shown);
        assert!(!path.exists());
    }
    assert!(!t.shown.contains("by=lab"), "{}", t.shown);
    assert!(lab.exists() && stop.exists());

    // Again: nothing to ask.
    let mut t = Pretend::typing("mac");
    assert_eq!(
        fx.lift(&mut t).unwrap(),
        "mac does not pause the queue\nThe queue is still paused by lab.\n"
    );
    assert_eq!(t.shown, "");
}

#[test]
fn lift_changes_nothing_without_the_owner() {
    let fx = fx();
    let hold = fx.hold(MAC, "mac", NOON);
    let mut away = Pretend::typing("mac");
    away.there = false;
    for mut t in [away, Pretend::typing(""), Pretend::typing("lab")] {
        assert_eq!(fx.lift(&mut t).unwrap_err().code, exit::REFUSED);
        assert!(hold.exists());
    }
    let mut t = Pretend::typing("pc");
    let e = lift(&fx.root, &mut t, "pc").unwrap_err();
    assert_eq!(e.code, exit::NOT_FOUND);
    assert_eq!(t.shown, "");
}

/// A hold that is new, gone or replaced, also with the same content but for
/// its time.
#[test]
fn lift_changes_nothing_when_a_hold_changed_meanwhile() {
    type Change = fn(&Fx);
    let changes: [Change; 4] = [
        |fx| drop(fx.hold(OLD, "mac", NOON)),
        |fx| fs::remove_file(fx.bridge.hold(&mac())).unwrap(),
        |fx| drop(fx.hold(MAC, "mac", "2026-12-31T12:00:01Z")),
        |fx| fs::write(fx.bridge.folder(Folder::Holds).join("x.json"), "").unwrap(),
    ];
    for change in changes {
        let fx = std::rc::Rc::new(fx());
        fx.hold(MAC, "mac", NOON);
        let mut t = Pretend::typing("mac");
        let inner = fx.clone();
        t.meanwhile = Box::new(move || change(&inner));
        let e = fx.lift(&mut t).unwrap_err();
        assert_eq!(e.code, exit::REFUSED);
        assert!(e.message.contains("changed while you were reading"), "{e}");
        let left = fsutil::json_stems(&fx.bridge.folder(Folder::Holds), |_| true);
        let after = {
            let other = self::fx();
            other.hold(MAC, "mac", NOON);
            change(&other);
            fsutil::json_stems(&other.bridge.folder(Folder::Holds), |_| true)
        };
        assert_eq!(left, after);
    }
    // The hold of another computer is none of its business.
    let fx = std::rc::Rc::new(fx());
    fx.hold(MAC, "mac", NOON);
    let mut t = Pretend::typing("mac");
    let inner = fx.clone();
    t.meanwhile = Box::new(move || {
        inner.hold("aa000000000000000000000000000001", "lab", NOON);
    });
    fx.lift(&mut t).unwrap();
}

/// The folder whose flush makes the removal of a hold fail.
fn flushed_by_a_removal(fx: &Fx) -> PathBuf {
    fx.bridge.folder(if cfg!(windows) {
        Folder::Tmp
    } else {
        Folder::Holds
    })
}

/// After a flush that failed, the owner is asked to run it again. That run
/// finds no hold, and still flushes the folder.
#[test]
fn lift_says_when_the_removal_may_not_last() {
    let fx = fx();
    let hold = fx.hold(MAC, "mac", NOON);
    let disk = Disk::watch();
    let folder = flushed_by_a_removal(&fx);
    let mut t = Pretend::typing("mac");
    let inner = std::rc::Rc::new(disk);
    let hook = inner.clone();
    t.meanwhile = Box::new(move || hook.fail_flush(&folder));
    let e = fx.lift(&mut t).unwrap_err();
    assert_eq!(e.code, exit::ERROR);
    assert!(e.message.contains("run it again"), "{e}");
    fx.lift(&mut Pretend::typing("mac")).unwrap();
    inner.power_cut();
    // Windows has no call that makes up for the failed flush. There the hold
    // can come back, which is the safe side.
    assert_eq!(hold.exists(), cfg!(windows));
}

#[test]
fn lift_without_a_usable_alias_list() {
    let fx = fx();
    let hold = fx.hold(MAC, "mac", NOON);
    // Only an update helps, and it always does.
    let text = r#"{"format":2,"written_by":"x","reserved":[]}"#;
    fs::write(fx.bridge.remotes(), text).unwrap();
    let mut t = Pretend::typing("mac");
    assert_eq!(fx.lift(&mut t).unwrap_err().code, exit::REFUSED);
    assert_eq!(t.shown, "");
    assert!(hold.exists());
    // Without one: the hold itself names the computer.
    fs::remove_file(fx.bridge.remotes()).unwrap();
    fx.lift(&mut Pretend::typing("mac")).unwrap();
    assert!(!hold.exists());
    // Nothing names it.
    fs::write(&hold, "").unwrap();
    fx.lift(&mut Pretend::typing("mac")).unwrap();
    assert!(!hold.exists());
    // Again, as after exit 70.
    let mut t = Pretend::typing("mac");
    assert_eq!(fx.lift(&mut t).unwrap(), "mac does not pause the queue\n");
    assert_eq!(t.shown, "");
    let e = lift(&fx.root, &mut t, "../mac").unwrap_err();
    assert_eq!(e.code, exit::NOT_FOUND);
}

/// `cq-bridge` can refuse to repair the list, and nothing repairs the history.
/// A hold has an end all the same.
#[test]
fn lift_works_with_a_damaged_list_or_history() {
    const UNKNOWN: &str = "bb000000000000000000000000000001";
    type Damage = fn(&Fx);
    let damages: [(&str, Damage); 5] = [
        ("remotes.json", |fx| {
            fs::write(fx.bridge.remotes(), "{").unwrap()
        }),
        // Lost, and the history shows that there was one.
        ("remotes.json", |fx| {
            fs::remove_file(fx.bridge.remotes()).unwrap();
            let names = fx.bridge.names();
            fx.bridge.write(&names, &History::default()).unwrap();
        }),
        ("names.json", |fx| fs::write(fx.bridge.names(), "").unwrap()),
        // No regular file, so nobody can read it.
        ("names.json", |fx| {
            fs::create_dir_all(fx.bridge.names()).unwrap()
        }),
        ("remotes.json", |fx| {
            fs::write(fx.bridge.remotes(), "{").unwrap();
            fs::write(fx.bridge.names(), "{").unwrap();
        }),
    ];
    for (file, damage) in damages {
        let fx = fx();
        fx.register_lab();
        damage(&fx);
        let mine = [fx.hold(MAC, "mac", NOON), fx.hold(OLD, "mac", NOON)];
        let broken = fx.bridge.hold(&value(UNKNOWN));
        fs::write(&broken, "").unwrap();
        let lab = fx.hold("cc000000000000000000000000000001", "lab", NOON);
        fs::write(fx.root.pause(), "").unwrap();

        let mut wrong = Pretend::typing("lab");
        assert_eq!(fx.lift(&mut wrong).unwrap_err().code, exit::REFUSED);
        assert!(mine[0].exists() && broken.exists());

        let mut t = Pretend::typing("mac");
        let out = fx.lift(&mut t).unwrap();
        assert_eq!(
            out,
            "mac does not pause the queue any more\nThe queue is still paused by PAUSE and lab.\n"
        );
        assert!(
            t.shown.contains(&format!("{file} cannot be used")),
            "{}",
            t.shown
        );
        assert!(mine.iter().chain([&broken]).all(|path| !path.exists()));
        assert!(lab.exists() && fx.root.pause().exists());

        // A computer that nothing names, as in another run after exit 70.
        let mut t = Pretend::typing("pc");
        let out = lift(&fx.root, &mut t, "pc").unwrap();
        assert!(out.starts_with("pc does not pause the queue\n"), "{out}");
        let e = lift(&fx.root, &mut t, "../mac").unwrap_err();
        assert_eq!(e.code, exit::NOT_FOUND);
    }
}

/// A damaged history does not hide that the list has another format, neither
/// at first nor while the owner types.
#[test]
fn lift_refuses_another_format_next_to_a_damaged_history() {
    const OTHER: &str = r#"{"format":2,"written_by":"x","reserved":[]}"#;
    for is_late in [false, true] {
        let fx = fx();
        let hold = fx.hold(MAC, "mac", NOON);
        fs::write(fx.bridge.names(), "{").unwrap();
        let mut t = Pretend::typing("mac");
        let list = fx.bridge.remotes();
        if is_late {
            t.meanwhile = Box::new(move || fs::write(&list, OTHER).unwrap());
        } else {
            fs::write(&list, OTHER).unwrap();
        }
        let e = fx.lift(&mut t).unwrap_err();
        assert_eq!(e.code, exit::REFUSED, "{is_late}: {e}");
        assert!(e.message.contains("format"), "{is_late}: {e}");
        assert_eq!(!t.shown.is_empty(), is_late);
        assert!(hold.exists(), "{is_late}");
    }
}

/// The list still says whose a registration is when only the history is
/// damaged.
#[test]
fn lift_with_a_damaged_history_goes_by_the_list() {
    let fx = fx();
    fx.register_lab();
    fs::write(fx.bridge.names(), "").unwrap();
    let mine = fx.hold(MAC, "mac", NOON);
    let of_lab = fx.bridge.hold(&value(LAB));
    fs::write(&of_lab, "").unwrap();
    fx.lift(&mut Pretend::typing("mac")).unwrap();
    assert!(!mine.exists() && of_lab.exists());
}

/// Another computer's bridge replaces a hold that could not be read while the
/// owner types. It does not use the lock of `mac`, but the hold lock.
#[test]
fn lift_looks_again_under_the_hold_lock() {
    let fx = fx();
    let broken = fx.bridge.hold(&value(LAB));
    fs::write(&broken, "").unwrap();
    let mut t = Pretend::typing("mac");
    let root = fx.root.clone();
    let writer = std::rc::Rc::new(std::cell::RefCell::new(None));
    let started = writer.clone();
    t.meanwhile = Box::new(move || {
        let root = root.clone();
        let (locked, wait) = std::sync::mpsc::channel();
        *started.borrow_mut() = Some(std::thread::spawn(move || {
            let bridge = Bridge::of(&root);
            let held = (
                locks::computer(&bridge, &value("lab")).unwrap(),
                locks::holds(&bridge).unwrap(),
            );
            locked.send(()).unwrap();
            std::thread::sleep(std::time::Duration::from_millis(500));
            let hold = Hold {
                computer: value("lab"),
                by: "lab-admin".to_owned(),
                time: value(NOON),
                transfer_id: value(CONTROL_IN),
            };
            bridge.write(&bridge.hold(&value(LAB)), &hold).unwrap();
            drop(held);
        }));
        wait.recv().unwrap();
    });
    let e = fx.lift(&mut t).unwrap_err();
    writer.borrow_mut().take().unwrap().join().unwrap();
    assert_eq!(e.code, exit::REFUSED);
    assert!(e.message.contains("Nothing was changed"), "{e}");
    assert!(bridge::read::<Hold>(&broken).is_ok());
}

#[test]
fn lift_on_a_queue_without_the_bridge_creates_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let root = Root::at(dir.path().to_owned());
    root.init().unwrap();
    let mut t = Pretend::typing("mac");
    let out = lift(&root, &mut t, "mac").unwrap();
    assert_eq!(out, "mac does not pause the queue\n");
    assert_eq!(t.shown, "");
    assert!(!Bridge::of(&root).dir().exists());
}

/// While the owner types, another program takes the lock of the computer and
/// sets a hold under it. `lift` must wait for the lock, and look only then.
#[test]
fn lift_looks_again_under_the_computer_lock() {
    let fx = fx();
    let hold = fx.hold(MAC, "mac", NOON);
    let newer = fx.bridge.hold(&value(OLD));
    let mut t = Pretend::typing("mac");
    let (root, path) = (fx.root.clone(), newer.clone());
    let writer = std::rc::Rc::new(std::cell::RefCell::new(None));
    let started = writer.clone();
    t.meanwhile = Box::new(move || {
        let (root, path) = (root.clone(), path.clone());
        let (locked, wait) = std::sync::mpsc::channel();
        *started.borrow_mut() = Some(std::thread::spawn(move || {
            let lock = locks::computer(&Bridge::of(&root), &value("mac")).unwrap();
            locked.send(()).unwrap();
            std::thread::sleep(std::time::Duration::from_millis(500));
            fs::write(&path, "").unwrap();
            drop(lock);
        }));
        wait.recv().unwrap();
    });
    let e = fx.lift(&mut t).unwrap_err();
    writer.borrow_mut().take().unwrap().join().unwrap();
    assert_eq!(e.code, exit::REFUSED);
    assert!(e.message.contains("Nothing was changed"), "{e}");
    assert!(hold.exists() && newer.exists());
}

/// The computer asks for a `pause` again while the owner types. Its bridge
/// writes the hold again as it is, so it is the one that the owner saw.
#[test]
fn lift_removes_a_hold_that_was_written_again_as_it_is() {
    for text in [None, Some("{")] {
        let fx = fx();
        let hold = fx.hold(MAC, "mac", NOON);
        if let Some(text) = text {
            fs::write(&hold, text).unwrap();
        }
        let mut t = Pretend::typing("mac");
        let (path, tmp) = (hold.clone(), fx.bridge.folder(Folder::Tmp));
        t.meanwhile = Box::new(move || {
            fsutil::rewrite_durable(&path, &tmp).unwrap();
            let later = SystemTime::now() + std::time::Duration::from_secs(60);
            fsutil::set_modified(&path, later).unwrap();
        });
        fx.lift(&mut t).unwrap();
        assert!(!hold.exists(), "{text:?}");
    }
}

/// The hold lock keeps the programs out. Somebody can still change a hold by
/// hand.
#[test]
fn lift_removes_no_hold_that_changed_in_the_last_moment() {
    let fx = fx();
    let mine = fx.hold(MAC, "mac", NOON);
    let broken = fx.bridge.hold(&value("aa000000000000000000000000000001"));
    fs::write(&broken, "").unwrap();
    let seen = to_lift(&View::of(&fx.root), &value("mac")).unwrap();
    assert_eq!(seen.len(), 2);
    fx.hold("aa000000000000000000000000000001", "lab", NOON);
    let e = remove(&seen, &fx.bridge.folder(Folder::Tmp)).unwrap_err();
    assert_eq!(e.code, exit::REFUSED);
    assert!(e.message.contains(&broken.display().to_string()), "{e}");
    assert!(broken.exists() && !mine.exists());
}

/// One hold changed, and the removal of the other may not last: the owner
/// learns of both, whichever came first, and is asked to run it again.
#[test]
fn lift_reports_a_changed_hold_and_a_removal_that_may_not_last() {
    const OTHER: &str = "aa000000000000000000000000000001";
    for (changes, stays) in [(MAC, OTHER), (OTHER, MAC)] {
        let fx = fx();
        let changed = fx.hold(changes, "mac", NOON);
        let removed = fx.hold(stays, "mac", NOON);
        let seen = to_lift(&View::of(&fx.root), &value("mac")).unwrap();
        assert_eq!(seen.len(), 2);
        fs::write(&changed, "").unwrap();
        let disk = Disk::watch();
        disk.fail_flush(&flushed_by_a_removal(&fx));
        let e = remove(&seen, &fx.bridge.folder(Folder::Tmp)).unwrap_err();
        assert_eq!(e.code, exit::ERROR, "{e}");
        let lines: Vec<&str> = e.message.lines().collect();
        assert_eq!(lines.len(), 2, "{e}");
        let says = |hold: &Path, text: &str| {
            let hold = hold.display().to_string();
            lines.iter().any(|l| l.contains(&hold) && l.contains(text))
        };
        assert!(says(&changed, "changed meanwhile"), "{e}");
        assert!(says(&removed, "come back after a power cut"), "{e}");
        assert!(changed.exists());
    }
}

/// Give `lab` the registration that the holds and stops of these tests use.
pub(super) const LAB: &str = "aa000000000000000000000000000001";

impl Fx {
    pub fn register_lab(&self) {
        let mut list = alias_list();
        let lab = list.computers.get_mut(&value("lab")).unwrap();
        lab.registration = Some(value(LAB));
        self.bridge.write(&self.bridge.remotes(), &list).unwrap();
    }
}

/// The registration in the name of a hold counts next to what is in it.
#[test]
fn lift_removes_no_hold_that_another_registration_has() {
    let fx = fx();
    fx.register_lab();
    let mine = fx.hold(MAC, "mac", NOON);
    // Nobody can read it, but its registration is that of `lab`.
    let of_lab = fx.bridge.hold(&value(LAB));
    for text in ["", "{}", r#"{"computer":"lab"}"#] {
        fs::write(&of_lab, text).unwrap();
        fx.hold(MAC, "mac", NOON);
        let mut t = Pretend::typing("mac");
        fx.lift(&mut t).unwrap();
        assert!(!t.shown.contains(LAB), "{}", t.shown);
        assert!(!mine.exists() && of_lab.exists());
    }

    // Its contents say `mac`: nobody can tell, for both of them.
    fx.hold(MAC, "mac", NOON);
    fx.hold(LAB, "mac", NOON);
    for name in ["mac", "lab"] {
        let mut t = Pretend::typing(name);
        let e = lift(&fx.root, &mut t, name).unwrap_err();
        assert_eq!(e.code, exit::REFUSED, "{e}");
        assert!(e.message.contains(&of_lab.display().to_string()), "{e}");
        assert_eq!(t.shown, "");
        assert!(mine.exists() && of_lab.exists());
    }
}

#[test]
fn lift_refuses_a_redirected_folder() {
    let fx = fx();
    let hold = fx.hold(MAC, "mac", NOON);
    let holds = fx.bridge.folder(Folder::Holds);
    let place = tempfile::tempdir().unwrap();
    let elsewhere = place.path().join("holds");
    fs::rename(&holds, &elsewhere).unwrap();
    redirect(&holds, &elsewhere);
    let e = fx.lift(&mut Pretend::typing("mac")).unwrap_err();
    assert_eq!(e.code, exit::REFUSED, "{e}");
    assert!(e.message.contains("link or a junction"), "{e}");
    assert!(hold.exists());
}

/// `lift` removes holds only, and nothing before the owner has typed the
/// name of a known computer.
#[test]
fn lift_leaves_other_files_in_the_folder_of_the_holds() {
    let fx = fx();
    let hold = fx.hold(MAC, "mac", NOON);
    let other = fx.bridge.folder(Folder::Holds).join("none");
    fs::write(&other, "x").unwrap();
    let e = lift(&fx.root, &mut Pretend::typing("mac"), "../mac").unwrap_err();
    assert_eq!(e.code, exit::NOT_FOUND);
    assert_eq!(fs::read(&other).unwrap(), b"x");
    let e = fx.lift(&mut Pretend::typing("lab")).unwrap_err();
    assert_eq!(e.code, exit::REFUSED);
    assert_eq!(fs::read(&other).unwrap(), b"x");
    assert!(hold.exists());
    fx.lift(&mut Pretend::typing("mac")).unwrap();
    assert!(!hold.exists());
    assert_eq!(fs::read(&other).unwrap(), b"x");
}

/// A name in a damaged list can hold a line end and more.
#[test]
fn only_valid_names_are_on_the_reserved_line() {
    let fx = fx();
    let text =
        r#"{"format":2,"written_by":"x","reserved":["mac-admin","a\nCOMPUTER name=x","A b"]}"#;
    fs::write(fx.bridge.remotes(), text).unwrap();
    let out = list(&fx.root, false);
    assert!(
        out.lines().any(|l| l == "RESERVED mac-admin cq-bridge"),
        "{out}"
    );
    assert!(!out.contains("name=x"), "{out}");
}
