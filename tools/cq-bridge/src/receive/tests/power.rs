//! The bridge ends, or the disk fails, at each step. Whatever happens, the
//! message is in the queue once after the next attempt.

use cq::bridge::fixtures::{RecoveryRow, recovery_rows};
use cq::claim;
use cq::faults::{Disk, Step as At};

use super::*;

/// Every durable step of a message that is stored, in their order.
const STEPS: [&str; 6] = [
    "receive.staged",
    "receive.prepared",
    "receive.moved",
    "receive.finished",
    "receive.unstaged",
    "receive.cleared",
];

/// The bridge ends after `step` and the power is cut. Then a new one starts.
fn ended_after(step: &str) -> Pc {
    let mut pc = Pc::new();
    let disk = Disk::watch();
    let ended = disk.crash_after(step, || pc.ask(&task()));
    assert!(ended.is_none(), "{step}");
    disk.power_cut();
    pc.restart();
    pc
}

#[test]
fn a_bridge_that_ends_at_any_step_stores_it_once() {
    for step in STEPS {
        ended_after(step).has_it_once_after_a_retry();
        // At the start of the next bridge.
        let mut pc = ended_after(step);
        pc.recover().unwrap();
        assert!(pc.open().is_empty());
        assert_eq!(pc.messages().len(), usize::from(step != STEPS[0]));
        pc.has_it_once_after_a_retry();
    }
}

/// It is true: what is `unknown` was never in the queue.
#[test]
fn a_query_after_any_step_says_what_became_of_it() {
    for step in STEPS {
        let mut pc = ended_after(step);
        let receipt = pc.ask(&query(TASK_IN, QueryKind::Message));
        if step == STEPS[0] {
            assert_eq!(receipt.outcome, Outcome::Unknown);
            pc.has_nothing();
        } else {
            assert_eq!(receipt.outcome, Outcome::Stored, "{step}");
            pc.has_it_once();
        }
    }
}

/// A session works on it before the bridge is back, and is done with it.
#[test]
fn a_message_that_a_session_has_taken_is_not_stored_again() {
    for step in &STEPS[2..] {
        for is_done in [false, true] {
            let mut pc = ended_after(step);
            let (_, message) = pc.only_message();
            let (root, id) = (&pc.root, &message.message.id);
            claim::claim(root, "queue-admin", id).unwrap();
            if is_done {
                let done = root.done("queue-admin");
                fs::create_dir_all(&done).unwrap();
                let from = message_file(&root.processing("queue-admin"), id);
                fs::rename(from, message_file(&done, id)).unwrap();
            }
            pc.has_it_once_after_a_retry();
            assert_eq!(pc.only_message().1, message);
        }
    }
}

#[test]
fn a_rule_that_goes_between_two_attempts_counts() {
    for step in STEPS {
        let mut pc = ended_after(step);
        pc.accept(ALLOWED, &ALLOWED.replace("\"task\", ", ""));
        let receipt = pc.ask(&task());
        if STEPS[..2].contains(&step) {
            assert_is(&receipt, Outcome::Refused, Code::NoRule);
            assert!(pc.messages().is_empty() && pc.open().is_empty());
        } else {
            assert_eq!(receipt.outcome, Outcome::Stored, "{step}");
            pc.has_it_once();
        }
    }
}

/// The answer is given, and the power is cut before the sender has it.
#[test]
fn what_an_answer_says_is_on_the_disk() {
    let mut pc = Pc::new();
    let disk = Disk::watch();
    assert_eq!(pc.ask(&task()).outcome, Outcome::Stored);
    disk.power_cut();
    pc.restart();
    pc.has_it_once();
}

/// A rename that fails is tried again, so every try fails.
fn fail(disk: &Disk, at: At, path: &Path) {
    let tries = if at == At::Rename {
        fsutil::RETRIES + 1
    } else {
        1
    };
    for _ in 0..tries {
        disk.at(at, path, || Err(io::Error::other("the disk fails")));
    }
}

#[test]
fn a_write_that_fails_has_no_answer_and_the_next_attempt_stores_it() {
    type File = fn(&Pc) -> PathBuf;
    let files: [(&str, File); 4] = [
        ("the limits", |pc| {
            pc.bridge.folder(Folder::Limits).join("mac.json")
        }),
        ("staging", |pc| pc.file_of(Folder::Staging, TASK_IN)),
        ("prepared", |pc| pc.file_of(Folder::Prepared, TASK_IN)),
        ("the record", |pc| pc.bridge.receipt(&value(TASK_IN))),
    ];
    for (name, file) in files {
        // Before the file is there, and when it is there but not durable.
        for at in [At::Rename, At::Renamed] {
            for is_cut in [false, true] {
                let mut pc = Pc::new();
                let disk = Disk::watch();
                fail(&disk, at, &file(&pc));
                let why = pc.fail(&task());
                assert!(why.contains("the disk fails"), "{name}: {why}");
                if is_cut {
                    disk.power_cut();
                }
                pc.ask(&task());
                // This answer relies on files of the first attempt.
                disk.power_cut();
                pc.restart();
                pc.has_it_once();
            }
        }
    }
}

fn not_published() -> RecoveryRow {
    let mut rows = recovery_rows().into_iter();
    rows.find(|r| r.name == "not published yet").unwrap()
}

#[test]
fn a_move_into_the_queue_that_fails_is_done_once() {
    for at in [At::Rename, At::Renamed] {
        for is_cut in [false, true] {
            let mut pc = Pc::new();
            not_published().put(&pc.root);
            let inbox = pc.root.inbox("queue-admin");
            let disk = Disk::watch();
            fail(&disk, at, &message_file(&inbox, TASK_IN_ID));
            assert!(pc.recover().is_err());
            if is_cut {
                disk.power_cut();
            }
            pc.ask(&task());
            disk.power_cut();
            pc.restart();
            pc.has_it_once();
        }
    }
}

/// The error of the last attempt may have been the flush of that file.
#[test]
fn what_it_finds_has_to_be_on_the_disk_first() {
    for folder in [Folder::Prepared, Folder::Staging] {
        let mut pc = Pc::new();
        not_published().put(&pc.root);
        let disk = Disk::watch();
        fail(&disk, At::Rename, &pc.file_of(folder, TASK_IN));
        assert!(pc.fail(&task()).starts_with("make durable"));
        assert!(pc.messages().is_empty());
    }
    let mut pc = Pc::new();
    pc.ask(&task());
    let record = pc.bridge.receipt(&value(TASK_IN));
    let disk = Disk::watch();
    fail(&disk, At::Rename, &record);
    assert!(pc.fail(&task()).starts_with("make durable"));
    not_published().put(&pc.root);
    fail(&disk, At::Rename, &record);
    assert!(pc.recover().is_err());
    assert!(!pc.open().is_empty());
    pc.has_it_once_after_a_retry();
}

/// The other message stays, and the record has the ID that was used in the
/// end, also when the bridge ends while it chooses one.
#[test]
fn a_taken_id_gives_way_to_a_new_one() {
    let steps = ["receive.restaged", "receive.reprepared"];
    for step in steps.into_iter().chain(STEPS.into_iter().skip(2)) {
        let mut pc = Pc::new();
        not_published().put(&pc.root);
        let inbox = pc.root.inbox("queue-admin");
        fs::create_dir_all(&inbox).unwrap();
        let taken = message_file(&inbox, TASK_IN_ID);
        let local = cq::send::file_bytes(&task_in().message);
        fs::write(&taken, &local).unwrap();
        let disk = Disk::watch();
        assert!(disk.crash_after(step, || pc.recover()).is_none(), "{step}");
        disk.power_cut();
        pc.restart();
        pc.recover().unwrap();
        pc.has_it_once();
        let (path, _) = pc.only_message();
        assert_ne!(path, taken);
        assert_eq!(fs::read(&taken).unwrap(), local);
    }
}

/// The message waits in `staging/` for the next try, and nothing is written
/// over another one.
#[test]
fn without_a_free_id_there_is_no_answer() {
    let mut pc = Pc::new();
    not_published().put(&pc.root);
    let inbox = pc.root.inbox("queue-admin");
    fs::create_dir_all(&inbox).unwrap();
    let local = cq::send::file_bytes(&task_in().message);
    let another = |_: &str, _| "20270101T000000Z-mac-admin-0000".to_owned();
    let ids = [TASK_IN_ID.to_owned(), another("", pc.now)];
    for id in &ids {
        fs::write(message_file(&inbox, id), &local).unwrap();
    }
    pc.receiver.new_id = another;
    for _ in 0..2 {
        assert_eq!(pc.fail(&task()), "20 message IDs are taken");
        assert!(pc.messages().is_empty() && pc.record(TASK_IN).is_none());
        assert_eq!(pc.open(), BTreeSet::from([TASK_IN.to_owned()]));
    }
    pc.restart();
    pc.has_it_once_after_a_retry();
    for id in &ids {
        assert_eq!(fs::read(message_file(&inbox, id)).unwrap(), local);
    }
}
