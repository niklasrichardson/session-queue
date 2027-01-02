//! Each row of the recovery table in section 8.3.

use cq::bridge::file_bytes;
use cq::bridge::fixtures::{RecoveryRow, TASK_OUT, recovery_rows, task_in_prepared};
use cq::bridge::outgoing::State;
use cq::faults::Disk;

use super::*;

/// Every durable step of a recovery.
const STEPS: [&str; 7] = [
    "receive.moved",
    "receive.noted",
    "send.moved",
    "receive.finished",
    "receive.unstaged",
    "receive.cleared",
    "receive.unprepared",
];

fn rows() -> Vec<RecoveryRow> {
    let rows = recovery_rows();
    assert!(rows.len() >= 25, "{}", rows.len());
    rows
}

/// The PC with the files of `row`, at its time and with its rules.
fn with(row: &RecoveryRow) -> Pc {
    let mut pc = Pc::new();
    row.put(&pc.root);
    pc.now = row.now.get();
    if !row.allowed {
        pc.accept(
            ALLOWED,
            &ALLOWED.replace("\"task\", \"result\"", "\"info\""),
        );
    }
    pc
}

#[track_caller]
fn check(row: &RecoveryRow, pc: &Pc, when: &str) {
    let name = format!("{}{when}", row.name);
    let record = pc.record(row.transfer.as_str());
    let found = record.as_ref().map(|r| (r.outcome, r.code));
    assert_eq!(found, row.record, "{name}");
    assert!(pc.open().is_empty(), "{name}: {:?}", pc.open());
    let messages: Vec<PathBuf> = pc.messages().into_iter().map(|(path, _)| path).collect();
    let expected = row.message.iter().map(|p| pc.root.path().join(p));
    assert_eq!(messages, expected.collect::<Vec<_>>(), "{name}");
    if let (Some(record), Some(path)) = (record, &row.message) {
        let Content::Message { local_id, .. } = &record.transfer.content else {
            panic!("{name}: a command has no message");
        };
        let is_held = record.outcome == Outcome::Held;
        let stem = if is_held {
            row.transfer.as_str()
        } else {
            local_id
        };
        assert_eq!(path.file_stem().unwrap(), stem, "{name}");
    }
    let of = |note: &ResultNote| {
        let id = note.transfer_id.clone();
        (id, note.local_id.clone(), note.unclear)
    };
    let (found, expected) = (pc.note(), row.note.as_ref());
    assert_eq!(found.as_ref().map(of), expected.map(of), "{name}");
    if found.is_some() {
        let (folder, task) = pc.task_entry(TASK_OUT).unwrap();
        let expected = (Folder::Sent, State::Stored);
        assert_eq!((folder, task.state), expected, "{name}");
    }
    for path in &row.untouched {
        let bytes = fs::read(pc.root.path().join(path)).unwrap();
        assert_eq!(bytes, b"{\"schema_version\": 1, ", "{name}");
    }
}

#[test]
fn every_row_of_the_table_ends_as_it_says() {
    for row in rows() {
        let mut pc = with(&row);
        pc.recover().unwrap();
        check(&row, &pc, "");
        // Nothing is left to do.
        pc.lines.clear();
        pc.recover().unwrap();
        check(&row, &pc, ", twice");
        assert!(pc.lines.is_empty(), "{}", row.name);
    }
}

#[test]
fn a_recovery_that_ends_at_any_step_is_finished_by_the_next_one() {
    let mut ended = BTreeSet::new();
    for row in rows() {
        for step in STEPS {
            let mut pc = with(&row);
            let disk = Disk::watch();
            if disk.crash_after(step, || pc.recover().unwrap()).is_none() {
                ended.insert(step);
            }
            disk.power_cut();
            pc.restart();
            pc.recover().unwrap();
            check(&row, &pc, &format!(", after {step}"));
        }
    }
    assert_eq!(ended, BTreeSet::from(STEPS));
}

#[test]
fn what_it_finishes_is_in_the_log() {
    let row = |name: &str| rows().into_iter().find(|r| r.name == name).unwrap();
    let mut pc = with(&row("not published yet"));
    pc.recover().unwrap();
    let message = format!("from=mac-admin to=queue-admin type=task transfer={TASK_IN}");
    let stored = format!("in message stored computer=mac {message} local={TASK_IN_ID} recovered");
    assert_eq!(pc.lines, [stored]);
    let mut pc = with(&row("no message anywhere"));
    pc.recover().unwrap();
    let unclear = format!(
        "in message unclear computer=mac {message} local={TASK_IN_ID} code=crash recovered"
    );
    assert_eq!(pc.lines, [unclear]);
}

/// A disk can leave the file at both places of a rename. The prepared record
/// has the ID that was taken.
#[test]
fn a_message_that_is_in_staging_too_is_not_stored_again() {
    let row = rows().into_iter().find(|r| r.name == "not published yet");
    let mut pc = with(&row.unwrap());
    let mut received = task_in();
    received.message.id = TASK_IN_ID.replace("-mac-admin-", "-mac-admin-0");
    received.message.id.pop();
    let bytes = file_bytes(&received);
    fs::write(pc.file_of(Folder::Staging, TASK_IN), &bytes).unwrap();
    let inbox = pc.root.inbox("queue-admin");
    fs::create_dir_all(&inbox).unwrap();
    fs::write(message_file(&inbox, &received.message.id), &bytes).unwrap();
    pc.has_it_once_after_a_retry();
}

/// A file with its name and its transfer ID, but with another text, is not
/// this message.
#[test]
fn another_message_with_its_ids_is_no_proof() {
    let row = rows().into_iter().find(|r| r.name == "not published yet");
    let mut pc = with(&row.unwrap());
    let mut other = task_in();
    other.message.body.push('!');
    let inbox = pc.root.inbox("queue-admin");
    fs::create_dir_all(&inbox).unwrap();
    let path = message_file(&inbox, TASK_IN_ID);
    fs::write(&path, file_bytes(&other)).unwrap();
    pc.recover().unwrap();
    assert_eq!(bridge::read::<Received>(&path).unwrap(), other);
    fs::remove_file(&path).unwrap();
    assert_eq!(pc.only_message().1.message.body, task_in().message.body);
    pc.has_it_once_after_a_retry();
}

/// It can still be read, but it is not what the sender sent. So it is not
/// published, and the retry brings the right text.
#[test]
fn a_staging_file_with_other_content_is_not_published() {
    type Change = fn(&mut Received);
    let changes: [(&str, Change); 5] = [
        ("body", |r| {
            r.message.body = r.message.body.replace('a', "b")
        }),
        ("subject", |r| r.message.subject.push('.')),
        ("from", |r| r.remote.from.push('2')),
        ("original_id", |r| {
            r.remote.original_id = TASK_IN_ID.to_owned()
        }),
        ("created", |r| r.remote.created = value(SOON)),
    ];
    for (field, change) in changes {
        let row = rows().into_iter().find(|r| r.name == "not published yet");
        let mut pc = with(&row.unwrap());
        let mut received = task_in();
        change(&mut received);
        assert!(received != task_in(), "{field}");
        let path = pc.file_of(Folder::Staging, TASK_IN);
        fs::write(&path, file_bytes(&received)).unwrap();
        assert!(bridge::read::<Received>(&path).is_ok(), "{field}");
        pc.recover().unwrap();
        pc.has_nothing();
        pc.has_it_once_after_a_retry();
        let (_, message) = pc.only_message();
        assert_eq!(message.message.body, task_in().message.body, "{field}");
    }
}

/// The alias is still there, with another registration: another session.
#[test]
fn a_sender_that_was_registered_again_is_not_in_force() {
    let row = rows().into_iter().find(|r| r.name == "not published yet");
    let mut pc = with(&row.unwrap());
    let path = pc.setup.settings().join("state/bridge/accepted.toml");
    let text = fs::read_to_string(&path).unwrap();
    let new = edit(&text, MAC_ADMIN, &format!("{MAC}-{}", "0".repeat(32)));
    fs::write(&path, new).unwrap();
    pc.recover().unwrap();
    let record = pc.record(TASK_IN).unwrap();
    let refused = (Outcome::Refused, Some(Code::NoRule));
    assert_eq!((record.outcome, record.code), refused);
    assert!(pc.messages().is_empty() && pc.open().is_empty());
}

/// A session puts it back while the recovery looks in another folder.
#[test]
fn a_message_that_moves_during_the_look_is_found() {
    let mut pc = Pc::new();
    let record = task_in_prepared();
    let path = pc.file_of(Folder::Prepared, TASK_IN);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, file_bytes(&record)).unwrap();
    let disk = Disk::watch();
    let inbox = pc.root.inbox("queue-admin");
    disk.at_step("receive.look_again", move || {
        fs::create_dir_all(&inbox).unwrap();
        let path = message_file(&inbox, TASK_IN_ID);
        fs::write(path, file_bytes(&task_in())).unwrap();
    });
    pc.recover().unwrap();
    pc.has_it_once();
}

/// Before the first connection, for each computer that has left something.
/// What cannot be finished does not stop the others.
#[test]
fn the_start_finishes_what_every_computer_has_left() {
    let mut pc = Pc::new();
    pc.now = timefmt::now();
    let disk = Disk::watch();
    for (computer, id) in [("mac", TASK_IN), ("nas", OTHER)] {
        let frame = task_with(id);
        let ask = || pc.try_ask(computer, &frame, BYTES);
        assert!(disk.crash_after("receive.prepared", ask).is_none());
    }
    // A name that no rules have, and one that is no name of a computer.
    let prepared = pc.bridge.folder(Folder::Prepared);
    for name in ["lab", "Not a name"] {
        fs::create_dir(prepared.join(name)).unwrap();
        let damaged = message_file(&prepared.join(name), OTHER);
        fs::write(damaged, "SECRET").unwrap();
    }
    pc.restart();
    {
        let (_lock, rules) = pc.receiver.rules().unwrap();
        pc.receiver.recover_all(&rules);
    }
    assert!(pc.open().is_empty());
    assert_eq!(pc.messages().len(), 2);
    let log = fs::read_to_string(pc.bridge.log()).unwrap();
    assert_eq!(log.matches(" recovered\n").count(), 2, "{log}");
    assert_eq!(log.matches("recovery failed computer=").count(), 1, "{log}");
    assert!(
        log.contains("recovery failed computer=lab problem="),
        "{log}"
    );
    assert!(!log.contains("SECRET"), "{log}");
}
