use std::collections::BTreeSet;
use std::fmt::Debug;
use std::fs;

use serde_json::json;

use super::aliases::{AliasError, AliasList, Command};
use super::fixtures::*;
use super::flags::{Hold, Stop};
use super::incoming::{Finished, Prepared, Received, Replay, Target};
use super::outgoing::{Content, Entry, State};
use super::receipt::{Code, Outcome, Receipt, check_code};
use super::*;
use crate::faults::{Disk, Step};

struct Fx {
    _dir: tempfile::TempDir,
    root: Root,
    bridge: Bridge,
}

/// A queue with a new `bridge/`.
fn fx() -> Fx {
    let dir = tempfile::tempdir().unwrap();
    let root = Root::at(dir.path().to_owned());
    root.init().unwrap();
    let bridge = Bridge::of(&root);
    bridge.make_durable(&Folder::ALL).unwrap();
    Fx {
        _dir: dir,
        root,
        bridge,
    }
}

fn hold() -> Hold {
    Hold {
        computer: value("mac"),
        by: "mac-admin".to_owned(),
        time: value(QUEUED),
        transfer_id: value(CONTROL_IN),
    }
}

fn stop() -> Stop {
    Stop {
        by: "mac-admin".to_owned(),
        time: value(QUEUED),
        transfer_id: value(CONTROL_IN),
        reason: "asked by mac".to_owned(),
    }
}

/// `read` gives back what `write` wrote. A file with an unknown field, with
/// a `null` that the format does not write, with a field less or cut short
/// is damaged, and so is each of `bad`: a JSON pointer and what to put there.
fn check_format<T: Record + PartialEq + Debug>(
    bridge: &Bridge,
    path: &Path,
    good: &T,
    bad: &[(&str, Value)],
) {
    bridge.write(path, good).unwrap();
    assert_eq!(&read::<T>(path).unwrap(), good);
    let written = fs::read(path).unwrap();
    assert!(written.ends_with(b"}\n"));
    let whole: Value = serde_json::from_slice(&written).unwrap();

    let refuse = |bytes: &[u8], what: &str| {
        fs::write(path, bytes).unwrap();
        match read::<T>(path) {
            Err(ReadError::Damaged(_)) => {}
            other => panic!("{what}: {other:?}"),
        }
    };
    refuse(&written[..written.len() / 2], "cut short");
    refuse(b"", "empty");
    refuse(b"[]", "not an object");
    for unknown in [json!(1), Value::Null] {
        let mut v = whole.clone();
        v["new_field"] = unknown;
        refuse(v.to_string().as_bytes(), "an unknown field");
    }
    // The checks need every field that is there, but for these two.
    let optional = |k: &&String| ["receipt", "result"].contains(&k.as_str());
    for key in whole.as_object().unwrap().keys().filter(|k| !optional(k)) {
        let mut v = whole.clone();
        v.as_object_mut().unwrap().remove(key);
        refuse(v.to_string().as_bytes(), key);
    }
    for (pointer, value) in bad {
        let mut v = whole.clone();
        match v.pointer_mut(pointer) {
            Some(field) => *field = value.clone(),
            None => {
                let (object, key) = pointer.rsplit_once('/').unwrap();
                v.pointer_mut(object).unwrap()[key] = value.clone();
            }
        }
        refuse(v.to_string().as_bytes(), &format!("{pointer} {value}"));
    }

    fs::remove_file(path).unwrap();
    assert!(matches!(read::<T>(path), Err(ReadError::Missing)));
}

/// Neither the paths nor a failed read make a folder.
#[test]
fn a_queue_without_the_bridge_gets_no_bridge_folder() {
    let dir = tempfile::tempdir().unwrap();
    let root = Root::at(dir.path().to_owned());
    root.init().unwrap();
    let bridge = Bridge::of(&root);
    assert!(matches!(
        AliasList::read(&bridge),
        Err(AliasError::File(ReadError::Missing))
    ));
    assert!(locks::aliases(&bridge).is_err());
    assert!(!bridge.dir().exists());
}

#[test]
fn the_start_makes_the_named_folders_durable() {
    let dir = tempfile::tempdir().unwrap();
    let bridge = Bridge::of(&Root::at(dir.path().to_owned()));
    let disk = Disk::watch();
    bridge.make_durable(&[Folder::Holds]).unwrap();
    let path = bridge.hold(&mac());
    bridge.write(&path, &hold()).unwrap();
    disk.power_cut();
    assert_eq!(read::<Hold>(&path).unwrap(), hold());
    assert!(!bridge.folder(Folder::Outbox).exists());
}

/// Made by a program that ended before the flush: the next start repeats it,
/// for `bridge/` as well, and fails when it cannot.
#[test]
fn the_start_makes_folders_durable_that_exist() {
    let dir = tempfile::tempdir().unwrap();
    let bridge = Bridge::of(&Root::at(dir.path().to_owned()));
    let disk = Disk::watch();
    for parent in [dir.path(), bridge.dir()] {
        disk.fail_flush(parent);
        let e = bridge.make_durable(&Folder::ALL).unwrap_err();
        assert_eq!(e.code, crate::error::exit::ERROR, "{e}");
    }
    bridge.make_durable(&Folder::ALL).unwrap();
    bridge.write(&bridge.hold(&mac()), &hold()).unwrap();
    disk.power_cut();
    // On Windows only a file that is moved in keeps a new folder. The next
    // start makes the others again.
    for folder in Folder::ALL {
        let kept = folder == Folder::Holds || !cfg!(windows);
        assert_eq!(bridge.folder(folder).is_dir(), kept, "{folder:?}");
    }
}

/// A folder per computer is made when the first file goes in, and is made
/// durable each time.
#[test]
fn a_record_is_durable_with_its_folder() {
    let fx = fx();
    let entry = task_out();
    let path = fx
        .bridge
        .transfer(Folder::Outbox, &value("mac"), &entry.transfer_id);
    let disk = Disk::watch();
    disk.fail_flush(&fx.bridge.folder(Folder::Outbox));
    fx.bridge.write(&path, &entry).unwrap_err();
    assert!(!path.exists());
    fx.bridge.write(&path, &entry).unwrap();
    disk.power_cut();
    assert_eq!(read::<Entry>(&path).unwrap(), entry);
}

/// The file stays as it was, and no temporary file is left.
#[test]
fn a_record_that_is_not_valid_is_not_written() {
    let fx = fx();
    let mut entry = task_out();
    let path = fx
        .bridge
        .transfer(Folder::Outbox, &value("mac"), &entry.transfer_id);
    fx.bridge.write(&path, &entry).unwrap();
    entry.state = State::Stored;
    let e = fx.bridge.write(&path, &entry).unwrap_err();
    assert_eq!(e.kind(), io::ErrorKind::InvalidData);
    assert_eq!(read::<Entry>(&path).unwrap(), task_out());
    assert_eq!(files_in(path.parent().unwrap()), 1);
    assert_eq!(files_in(&fx.bridge.folder(Folder::Tmp)), 0);
}

/// A file that nobody could read again would be as good as lost.
#[test]
fn a_record_with_more_bytes_than_are_read_is_not_written() {
    let fx = fx();
    let path = fx.bridge.remotes();
    let mut list = alias_list();
    list.written_by = "x".repeat(MAX_FILE_BYTES - file_bytes(&list).len() + list.written_by.len());
    fx.bridge.write(&path, &list).unwrap();
    assert_eq!(fs::read(&path).unwrap().len(), MAX_FILE_BYTES);
    assert_eq!(AliasList::read(&fx.bridge).unwrap(), list);

    let mut larger = list.clone();
    larger.written_by.push('x');
    let e = fx.bridge.write(&path, &larger).unwrap_err();
    assert_eq!(e.kind(), io::ErrorKind::FileTooLarge);
    assert!(e.to_string().contains("4194305 bytes"), "{e}");
    assert_eq!(AliasList::read(&fx.bridge).unwrap(), list);
    assert_eq!(files_in(&fx.bridge.folder(Folder::Tmp)), 0);
}

fn files_in(folder: &Path) -> usize {
    fs::read_dir(folder).unwrap().count()
}

/// The bridge sweeps only `bridge/tmp/`.
#[test]
fn a_crash_leaves_the_temporary_file_in_the_folder_that_is_swept() {
    let fx = fx();
    let path = fx.bridge.hold(&mac());
    let disk = Disk::watch();
    disk.at(Step::Rename, &path, || {
        std::panic::resume_unwind(Box::new("crash"))
    });
    let write = std::panic::AssertUnwindSafe(|| fx.bridge.write(&path, &hold()));
    std::panic::catch_unwind(write).unwrap_err();
    assert_eq!(files_in(path.parent().unwrap()), 0);
    assert_eq!(files_in(&fx.bridge.folder(Folder::Tmp)), 1);
}

#[test]
fn a_file_that_cannot_be_read_is_not_called_damaged() {
    let fx = fx();
    let folder = fx.bridge.folder(Folder::Holds);
    assert!(matches!(read::<Hold>(&folder), Err(ReadError::Failed(_))));
}

#[test]
fn the_alias_list() {
    let fx = fx();
    check_format(
        &fx.bridge,
        &fx.bridge.remotes(),
        &alias_list(),
        &[
            ("/format", json!(2)),
            ("/format", json!("1")),
            ("/reserved", json!(["mac-admin"])),
            ("/computers/mac/state", json!("gone")),
            ("/computers/mac/state", json!("removed")),
            ("/computers/lab/state", json!("active")),
            (
                "/computers/con",
                json!({
                    "state": "prepared", "expire_hours": 24, "max_waiting": 200,
                }),
            ),
            ("/computers/mac/registration", json!(MAC_ADMIN)),
            ("/computers/mac/registration", Value::Null),
            ("/computers/mac/expire_hours", json!(0)),
            ("/computers/mac/expire_hours", json!(169)),
            ("/computers/mac/max_waiting", json!(1001)),
            ("/computers/mac/address", json!("192.168.1.20")),
            ("/aliases/mac-admin/registration", json!(MAC)),
            (
                "/aliases/mac-admin/registration",
                json!(TASK_IN.to_owned() + &MAC_ADMIN[32..]),
            ),
            ("/aliases/mac-admin/computer", json!("pc")),
            ("/aliases/mac-admin/remote_name", json!("Admin")),
            ("/aliases/mac-writer/registration", json!(MAC_ADMIN)),
            ("/aliases/mac-writer/state", json!("active")),
            ("/aliases/mac-old/registration", json!(MAC_ADMIN)),
            ("/outgoing/0/to", json!("mac-old")),
            ("/outgoing/0/to", json!("queue-admin")),
            ("/outgoing/0/from", json!("mac-admin")),
            ("/outgoing/0/types", json!([])),
            ("/outgoing/0/types", json!(["task", "task"])),
            ("/outgoing/0/note", json!("x")),
            ("/outgoing_control/0/target", json!("mac")),
            ("/outgoing_control/1/target", json!("mac-admin")),
            ("/outgoing_control/0/command", json!("shutdown")),
        ],
    );
    let mut list = alias_list();
    list.reserved.retain(|r| r != "mac-old");
    let e = list.check(&fx.bridge.remotes()).unwrap_err();
    assert_eq!(e, "alias \"mac-old\": is not reserved");
}

/// The usual reader keeps the last of the two and says nothing.
#[test]
fn a_name_that_is_twice_in_the_alias_list_is_damage() {
    let fx = fx();
    let text = String::from_utf8(file_bytes(&alias_list())).unwrap();
    for (map, name) in [("computers", "mac"), ("aliases", "mac-admin")] {
        let v: Value = serde_json::from_str(&text).unwrap();
        let start = format!("\"{map}\": {{");
        let again = format!("{start}\"{name}\": {},", v[map][name]);
        assert_eq!(text.matches(&start).count(), 1);
        fs::write(fx.bridge.remotes(), text.replace(&start, &again)).unwrap();
        match AliasList::read(&fx.bridge) {
            Err(AliasError::File(ReadError::Damaged(e))) => {
                assert!(e.contains("is there twice"), "{e}")
            }
            other => panic!("{map}: {other:?}"),
        }
    }
}

/// Another format is told apart from a damaged file, whatever else it has,
/// and still names the reserved names.
#[test]
fn an_alias_list_in_another_format_gives_its_fixed_part() {
    let fx = fx();
    let put = |v: Value| fs::write(fx.bridge.remotes(), v.to_string()).unwrap();
    put(json!({
        "format": 2, "written_by": "cq-bridge 9.0.0", "reserved": ["cq-bridge", "mac-admin"],
        "computers": [], "shape": "new",
    }));
    match AliasList::read(&fx.bridge) {
        Err(AliasError::Format(fixed)) => {
            assert_eq!((fixed.format, &*fixed.written_by), (2, "cq-bridge 9.0.0"));
            assert_eq!(fixed.reserved, ["cq-bridge", "mac-admin"]);
        }
        other => panic!("{other:?}"),
    }
    put(json!({"format": 2}));
    assert!(matches!(
        AliasList::read(&fx.bridge),
        Err(AliasError::File(ReadError::Damaged(_)))
    ));
    fx.bridge
        .write(&fx.bridge.remotes(), &alias_list())
        .unwrap();
    assert_eq!(AliasList::read(&fx.bridge).unwrap(), alias_list());
}

fn entry_path(fx: &Fx, entry: &Entry) -> PathBuf {
    let folder = match entry.state.is_final() {
        true => Folder::Sent,
        false => Folder::Outbox,
    };
    fx.bridge
        .transfer(folder, &value("mac"), &entry.transfer_id)
}

#[test]
fn an_entry_for_a_task() {
    let fx = fx();
    let mut entry = answered_task(State::Stored, Some(result_note(true)));
    entry.receipt = Some(receipt_for(&entry, Outcome::Stored, None));
    check_format(
        &fx.bridge,
        &entry_path(&fx, &entry),
        &entry,
        &[
            ("/kind", json!("control")),
            ("/transfer_id", json!(RESULT_OUT)),
            ("/computer", json!("pc")),
            ("/registration", json!(MAC)),
            ("/state", json!("sent")),
            ("/state", json!("tried")),
            ("/state", json!("held")),
            ("/state", json!("applied")),
            ("/queued_at", json!("2026-12-31T10:15:00.5Z")),
            ("/tries", json!(0)),
            ("/code", Value::Null),
            ("/code", json!("other")),
            ("/code", json!("no-rule")),
            ("/message/id", json!("20261231T101500Z-other-3f9a")),
            ("/reply_to_transfer", json!(TASK_IN)),
            ("/message/to", json!("queue-admin")),
            ("/message/type", json!("info")),
            ("/message/parent", json!(TASK_IN_ID)),
            ("/message/reply_to", json!(TASK_IN_ID)),
            ("/message/hops", json!(1)),
            ("/message/subject", json!("é".repeat(513))),
            ("/message/from_session_id", json!("s")),
            ("/message/from_host_session_id", json!("s")),
            ("/message/remote", json!({})),
            ("/result/local_id", json!("../x")),
            ("/result/note", json!(1)),
            ("/receipt/transfer_id", json!(TASK_IN)),
            ("/receipt/outcome", json!("later")),
        ],
    );
}

#[test]
fn an_entry_for_a_result_or_a_control_command() {
    let fx = fx();
    let mut result = in_state(result_out(), State::Held);
    result.code = Some(Code::NoTask);
    let path = entry_path(&fx, &result);
    fx.bridge.write(&path, &result).unwrap();
    assert_eq!(read::<Entry>(&path).unwrap(), result);
    if let Content::Message { result: note, .. } = &mut result.content {
        *note = Some(result_note(false));
    }
    assert!(result.check(&path).is_err());

    let control = in_state(control_out(), State::Applied);
    check_format(
        &fx.bridge,
        &entry_path(&fx, &control),
        &control,
        &[
            ("/state", json!("stored")),
            ("/registration", json!(MAC)),
            ("/control/command", json!("pause")),
            ("/control/target", json!("mac")),
            ("/control/from", json!("Admin")),
            ("/control/reason", json!("x")),
            ("/message", json!({})),
        ],
    );
    let mut pause = control;
    pause.registration = mac();
    pause.content = Content::Control {
        control: outgoing::Control {
            command: Command::Pause,
            from: "queue-admin".to_owned(),
            target: "mac".to_owned(),
        },
    };
    pause.check(&entry_path(&fx, &pause)).unwrap();
}

/// A crash can leave a finished entry in `outbox/`. An entry that is not
/// finished never gets into `sent/`.
#[test]
fn only_a_finished_entry_is_in_sent() {
    let fx = fx();
    for (state, ok) in [(State::Tried, false), (State::Stored, true)] {
        let entry = in_state(task_out(), state);
        let path = |folder| {
            fx.bridge
                .transfer(folder, &value("mac"), &entry.transfer_id)
        };
        entry.check(&path(Folder::Outbox)).unwrap();
        assert_eq!(entry.check(&path(Folder::Sent)).is_ok(), ok, "{state:?}");
    }
}

#[test]
fn the_code_of_an_entry_fits_its_state() {
    let fx = fx();
    for (state, code, ok) in [
        (State::Waiting, Some(Code::Removed), true),
        (State::Waiting, Some(Code::NoRule), true),
        (State::Waiting, Some(Code::Paused), true),
        (State::Waiting, Some(Code::Crash), false),
        (State::Tried, Some(Code::Limit), false),
        (State::Expired, Some(Code::Paused), true),
        (State::Expired, Some(Code::BadValue), false),
        (State::Unclear, Some(Code::IdReused), true),
        (State::Unclear, Some(Code::Paused), false),
        (State::Stored, Some(Code::Already), false),
        // After `settle`, which has no receipt.
        (State::Expired, None, true),
        (State::Refused, Some(Code::NoRule), true),
        (State::Refused, Some(Code::Removed), false),
        (State::Refused, None, false),
    ] {
        let mut entry = in_state(task_out(), state);
        entry.code = code;
        let result = entry.check(&entry_path(&fx, &entry));
        assert_eq!(result.is_ok(), ok, "{state:?} {code:?}");
    }
}

/// Every outcome has its own fields, and no others.
#[test]
fn the_fields_of_a_receipt_follow_the_outcome() {
    let entry = task_out();
    for (outcome, code, fields) in [
        (Outcome::Stored, None, "digest local_id stored_at"),
        (Outcome::Applied, None, "digest stored_at"),
        (
            Outcome::Applied,
            Some(Code::Already),
            "code digest stored_at",
        ),
        (Outcome::Held, Some(Code::NoTask), "code digest stored_at"),
        (Outcome::Refused, Some(Code::Time), "code"),
        (Outcome::Later, Some(Code::Limit), "code retry_after"),
        (Outcome::Unclear, Some(Code::Pruned), "code"),
        (Outcome::Unknown, None, ""),
    ] {
        let good = receipt_for(&entry, outcome, code);
        good.check().unwrap();
        let v = serde_json::to_value(&good).unwrap();
        let mut found: Vec<&str> = v.as_object().unwrap().keys().map(|k| &**k).collect();
        found.sort_unstable();
        found.retain(|k| !["outcome", "transfer_id"].contains(k));
        assert_eq!(found.join(" "), fields, "{outcome:?}");

        for (field, value) in [
            ("code", json!("no-rule")),
            ("digest", json!(TASK_OUT_DIGEST)),
            ("local_id", json!(TASK_OUT_ID)),
            ("stored_at", json!(QUEUED)),
            ("retry_after", json!(60)),
        ] {
            let mut changed = v.clone();
            let object = changed.as_object_mut().unwrap();
            if object.remove(field).is_none() {
                object.insert(field.to_owned(), value);
            }
            let changed: Receipt = serde_json::from_value(changed).unwrap();
            let may = outcome == Outcome::Applied && field == "code" && code.is_some();
            assert_eq!(changed.check().is_ok(), may, "{outcome:?} {field}");
        }
    }
    let mut later = receipt_for(&entry, Outcome::Later, Some(Code::Limit));
    for (seconds, ok) in [(0, false), (1, true), (3600, true), (3601, false)] {
        later.retry_after = Some(seconds);
        assert_eq!(later.check().is_ok(), ok, "{seconds}");
    }
}

#[test]
fn a_code_goes_with_one_outcome() {
    assert!(check_code(Outcome::Refused, Some(Code::NoRule)).is_ok());
    assert!(check_code(Outcome::Later, Some(Code::NoRule)).is_err());
    assert!(check_code(Outcome::Unclear, None).is_err());
    assert_eq!(Code::Removed.outcome(), None);
    assert_eq!(json!(Code::StorageFull), json!("storage-full"));
}

#[test]
fn a_prepared_record() {
    let fx = fx();
    let record = result_in_prepared(Target::Held);
    let path = |r: &Prepared| {
        fx.bridge
            .transfer(Folder::Prepared, &value("mac"), &r.transfer_id)
    };
    check_format(
        &fx.bridge,
        &path(&record),
        &record,
        &[
            ("/transfer_id", json!(TASK_IN)),
            ("/registration", json!(MAC)),
            ("/digest", json!(MAC)),
            ("/from", json!("Admin")),
            ("/to", json!("../x")),
            ("/type", json!("task")),
            ("/target", json!("inbox")),
            ("/target", json!("done")),
            ("/local_id", json!("x")),
            ("/reply_to_transfer", json!("x")),
            ("/held_code", json!("crash")),
            ("/code", json!("second-result")),
            ("/command", json!("stop")),
            ("/outcome", json!("stored")),
        ],
    );
    let record = task_in_prepared();
    check_format(
        &fx.bridge,
        &path(&record),
        &record,
        &[
            ("/type", json!("result")),
            ("/reply_to_transfer", json!(TASK_OUT)),
            ("/held_code", json!("no-task")),
        ],
    );
    let record = control_in_prepared();
    check_format(
        &fx.bridge,
        &path(&record),
        &record,
        &[
            ("/command", json!("pause")),
            ("/target", Value::Null),
            ("/code", json!("already")),
            ("/local_id", json!(TASK_IN_ID)),
        ],
    );
}

#[test]
fn a_final_record() {
    let fx = fx();
    let held = Some(Code::SecondResult);
    let record = finished(result_in_prepared(Target::Held), Outcome::Held, held);
    let path = fx.bridge.receipt(&record.transfer.transfer_id);
    check_format(
        &fx.bridge,
        &path,
        &record,
        &[
            ("/outcome", json!("stored")),
            ("/outcome", json!("later")),
            ("/outcome", json!("unknown")),
            ("/code", json!("crash")),
            ("/target", json!("inbox")),
            ("/stored_at", json!("")),
            ("/retry_after", json!(1)),
        ],
    );
    // Recovery cannot tell what became of it. Why it was to be held stays in
    // the record, because `settle` needs it.
    let crash = Some(Code::Crash);
    let unclear = finished(record.transfer, Outcome::Unclear, crash);
    fx.bridge.write(&path, &unclear).unwrap();
    let v: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    assert_eq!(v["held_code"], json!("second-result"));
    assert_eq!(v["code"], json!("crash"));
}

/// Only what can follow each prepared record.
#[test]
fn the_outcome_of_a_final_record_fits_the_transfer() {
    let fx = fx();
    let mut wake = control_in_prepared();
    if let incoming::Content::Control { command, .. } = &mut wake.content {
        *command = Command::Wake;
    }
    let inbox = [task_in_prepared(), result_in_prepared(Target::Inbox)];
    let held = [result_in_prepared(Target::Held)];
    let control = [control_in_prepared(), wake.clone()];
    let all = [&inbox[..], &held, &control].concat();
    for (outcome, code, fits) in [
        (Outcome::Stored, None, &inbox[..]),
        (Outcome::Held, Some(Code::SecondResult), &held),
        (Outcome::Held, Some(Code::NoTask), &[]),
        (Outcome::Applied, None, &control),
        (Outcome::Refused, Some(Code::NotStored), &all),
        (Outcome::Refused, Some(Code::NoRule), &inbox),
        (Outcome::Refused, Some(Code::NotYours), &[wake]),
        (Outcome::Refused, Some(Code::Time), &[]),
        (Outcome::Unclear, Some(Code::Crash), &all),
        (Outcome::Unclear, Some(Code::IdReused), &[]),
    ] {
        for prepared in &all {
            let record = finished(prepared.clone(), outcome, code);
            let path = fx.bridge.receipt(&prepared.transfer_id);
            let ok = record.check(&path).is_ok();
            assert_eq!(ok, fits.contains(prepared), "{record:?}");
        }
    }
}

#[test]
fn a_received_message() {
    let fx = fx();
    let message = result_in();
    let staged = fx
        .bridge
        .transfer(Folder::Staging, &value("mac"), &message.remote.transfer_id);
    check_format(
        &fx.bridge,
        &staged,
        &message,
        &[
            ("/from", json!("queue-admin")),
            ("/from", json!("pc-admin")),
            ("/id", json!("20261231T101501Z-mac-builder-a7c2")),
            ("/parent", json!(TASK_IN_ID)),
            ("/from_session_id", json!("s")),
            ("/schema_version", json!(2)),
            ("/remote/registration", json!(MAC)),
            ("/remote/transfer_id", json!(TASK_IN)),
            ("/remote/original_id", json!("x")),
            ("/remote/from", json!("")),
            ("/remote/address", json!("192.168.1.20")),
        ],
    );
    let pc = value("pc");
    let transfer = &message.remote.transfer_id;
    let elsewhere = fx.bridge.transfer(Folder::Staging, &pc, transfer);
    assert!(message.check(&elsewhere).is_err());
    // In the queue it is a normal message under its own ID, and today's `cq`
    // reads it.
    let inbox = root_file(&fx, "inbox", &message.message.id);
    message.check(&inbox).unwrap();
    assert!(message.check(&root_file(&fx, "inbox", TASK_IN_ID)).is_err());
    let read = message::validate(&file_bytes(&message), "queue-admin", stem(&inbox)).unwrap();
    assert_eq!(read, message.message);
}

/// A new field in the messages of `cq` must not get into the files of the
/// bridge by itself: a program of the same format that does not know it calls
/// the file damaged (docs/BRIDGE.md, 3.4). When this test does not compile or
/// fails, leave the field out of `outbox/`, `staging/` and `held/`, or give
/// the format a new number. Then add the field here.
#[test]
fn the_message_in_a_file_of_the_bridge_has_these_fields() {
    let received = result_in();
    let v = serde_json::to_value(&received).unwrap();
    // No `..`, so that a field that is only written when it has a value is
    // found too.
    let Message {
        schema_version: _,
        id: _,
        from: _,
        to: _,
        kind: _,
        subject: _,
        body: _,
        reply_to: _,
        parent: _,
        status: _,
        hops: _,
        created: _,
        from_session_id: _,
        from_host_session_id: _,
    } = received.message;
    let fields = "body created from from_host_session_id from_session_id hops id parent \
                  reply_to schema_version status subject to type";
    let names = |v: &Value| {
        let mut names: Vec<_> = v.as_object().unwrap().keys().cloned().collect();
        names.retain(|name| name != "remote");
        names.sort_unstable();
        names.join(" ")
    };
    assert_eq!(names(&v), fields);
    let entry = serde_json::to_value(task_out()).unwrap();
    assert_eq!(names(&entry["message"]), fields);
}

fn root_file(fx: &Fx, folder: &str, id: &str) -> PathBuf {
    message_file(&fx.root.path().join(folder).join("queue-admin"), id)
}

#[test]
fn holds_stops_and_the_replay_time() {
    let fx = fx();
    // The file is that of the computer, whichever session asked.
    let path = fx.bridge.hold(&value(MAC_ADMIN));
    assert_eq!(path, fx.bridge.hold(&mac()));
    check_format(
        &fx.bridge,
        &path,
        &hold(),
        &[
            ("/computer", json!("pc")),
            ("/by", json!("mac")),
            ("/time", json!("now")),
            ("/transfer_id", json!("1")),
        ],
    );
    assert!(hold().check(&path.with_file_name("mac.json")).is_err());

    let path = fx.bridge.stop(&value(MAC_ADMIN), "queue-admin").unwrap();
    check_format(
        &fx.bridge,
        &path,
        &stop(),
        &[
            ("/by", json!("admin")),
            ("/reason", json!("asked by pc")),
            ("/transfer_id", json!("1")),
        ],
    );
    let e = fx.bridge.stop(&mac(), "../../heartbeat/x").unwrap_err();
    assert_eq!(e.code, crate::error::exit::REFUSED);
    let replay = Replay {
        time: value(QUEUED),
    };
    check_format(
        &fx.bridge,
        &fx.bridge.replay(),
        &replay,
        &[("/time", json!(0))],
    );
}

/// The entry before and after each row. What the program does with a row is
/// tested with the code that does it.
#[test]
fn the_files_of_the_state_rows_are_valid_and_every_state_is_reached() {
    let fx = fx();
    let rows = state_rows();
    let names: BTreeSet<_> = rows.iter().map(|r| r.name).collect();
    assert_eq!(names.len(), rows.len());
    for row in &rows {
        let mut entry = row.before.clone().unwrap_or_else(task_out);
        entry.check(&entry_path(&fx, &entry)).expect(row.name);
        let expires = row.event == Event::TimePassed && row.state != entry.state;
        assert_eq!(entry.expires_at < row.now, expires, "{}", row.name);
        if let Event::Answer(receipt) = &row.event {
            receipt.check().expect(row.name);
            assert_eq!(receipt.transfer_id, entry.transfer_id);
        }
        entry.state = row.state;
        entry.code = row.code;
        entry.finished_at = row.state.is_final().then_some(row.now);
        if row.event == Event::Sending {
            entry.tries = 1;
            entry.last_try = Some(row.now);
        }
        entry.check(&entry_path(&fx, &entry)).expect(row.name);
    }
    let reached: BTreeSet<_> = rows.iter().map(|r| format!("{:?}", r.state)).collect();
    assert_eq!(reached.len(), 8, "{reached:?}");
}

/// Each file is readable or damaged on purpose, and is where the program
/// looks for it.
#[test]
fn the_files_of_the_recovery_rows_are_valid_or_damaged_on_purpose() {
    let rows = recovery_rows();
    let names: BTreeSet<_> = rows.iter().map(|r| r.name).collect();
    assert_eq!(names.len(), rows.len());
    for row in &rows {
        let fx = fx();
        row.put(&fx.root);
        let mut damaged = 0;
        for file in row.files() {
            let path = fx.root.path().join(file);
            let text = file.to_string_lossy().replace('\\', "/");
            let result = if text.starts_with("bridge/prepared/") {
                read::<Prepared>(&path).map(drop)
            } else if text.starts_with("bridge/receipts/") {
                read::<Finished>(&path).map(drop)
            } else if text.starts_with("bridge/outbox/") || text.starts_with("bridge/sent/") {
                read::<Entry>(&path).map(drop)
            } else {
                read::<Received>(&path).map(drop)
            };
            match result {
                Ok(()) => {}
                Err(ReadError::Damaged(_)) => damaged += 1,
                Err(e) => panic!("{}: {e:?}", row.name),
            }
        }
        let on_purpose = usize::from(row.name.contains("damaged"));
        assert_eq!(damaged, on_purpose, "{}", row.name);
        for path in &row.untouched {
            assert!(row.files().any(|f| f == path), "{}", row.name);
        }
        if let Some((outcome, code)) = row.record {
            let mac = value("mac");
            let prepared = fx.bridge.transfer(Folder::Prepared, &mac, &row.transfer);
            let prepared = read::<Prepared>(&prepared).expect(row.name);
            let path = fx.bridge.receipt(&row.transfer);
            fx.bridge
                .write(&path, &finished(prepared, outcome, code))
                .expect(row.name);
        }
    }
}

/// A link or junction in `bridge/`, or `bridge/` itself. The queue root may
/// be reached through one.
#[test]
fn a_redirected_folder_is_refused() {
    let fx = fx();
    let outbox = fx.bridge.folder(Folder::Outbox);
    let (mac, pc) = (outbox.join("mac"), outbox.join("pc"));
    fx.bridge
        .check_not_redirected([mac.clone(), pc.clone()])
        .unwrap();
    fs::create_dir(&pc).unwrap();
    redirect(&mac, &pc);
    fx.bridge.check_not_redirected([pc.clone()]).unwrap();
    for path in [mac.clone(), mac.join("x")] {
        let e = fx.bridge.check_not_redirected([path]).unwrap_err();
        assert_eq!(e.code, 5, "{e}");
        assert!(e.message.contains(&mac.display().to_string()), "{e}");
    }

    let place = tempfile::tempdir().unwrap();
    let link = place.path().join("queue");
    redirect(&link, fx.root.path());
    let through = Bridge::of(&Root::at(link));
    let pc = through.folder(Folder::Outbox).join("pc");
    through.check_not_redirected([pc]).unwrap();

    let other = tempfile::tempdir().unwrap();
    let root = Root::at(other.path().to_owned());
    let bridge = Bridge::of(&root);
    redirect(bridge.dir(), fx.bridge.dir());
    let folder = bridge.folder(Folder::Holds);
    assert_eq!(bridge.check_not_redirected([folder]).unwrap_err().code, 5);
}
