use std::fs;
use std::path::PathBuf;
use std::rc::Rc;

use super::super::tests::{Fx, LAB, fx};
use super::*;
use crate::ask::Pretend;
use crate::bridge;
use crate::bridge::Record;
use crate::bridge::fixtures::*;
use crate::error::exit;
use crate::faults::{Disk, Step as At};

impl Fx {
    fn settle(&self, id: &str, outcome: Settled) -> Result<(String, Option<String>)> {
        self.settle_with(&mut Pretend::typing("mac"), id, outcome)
    }

    fn settle_with(
        &self,
        terminal: &mut Pretend,
        id: &str,
        outcome: Settled,
    ) -> Result<(String, Option<String>)> {
        settle(&self.root, terminal, "mac", id, outcome)
    }

    fn at(&self, folder: Folder, id: &str) -> PathBuf {
        self.bridge.transfer(folder, &value("mac"), &value(id))
    }

    fn sent(&self, id: &str) -> Entry {
        assert!(!self.at(Folder::Outbox, id).exists());
        bridge::read(&self.at(Folder::Sent, id)).unwrap()
    }

    fn record(&self, id: &str) -> Finished {
        bridge::read(&self.bridge.receipt(&value(id))).unwrap()
    }

    /// Every file in `bridge/` but the locks, with its content.
    fn files(&self) -> Vec<(PathBuf, Vec<u8>)> {
        fn walk(dir: PathBuf, out: &mut Vec<(PathBuf, Vec<u8>)>) {
            for entry in fs::read_dir(dir).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    walk(path, out);
                } else if path.extension().is_none_or(|e| e != "lock") {
                    let bytes = fs::read(&path).unwrap();
                    out.push((path, bytes));
                }
            }
        }
        let mut out = Vec::new();
        walk(self.bridge.dir().to_owned(), &mut out);
        out.sort();
        out
    }
}

fn unclear(prepared: Prepared) -> Finished {
    finished(prepared, Outcome::Unclear, Some(Code::Crash))
}

/// A held result whose record is still unclear.
fn unclear_held(fx: &Fx) {
    fx.held();
    fx.receipt(&unclear(result_in_prepared(Target::Held)));
}

#[track_caller]
fn assert_error<T: std::fmt::Debug>(result: Result<T>, code: i32, text: &str) {
    let e = result.unwrap_err();
    assert_eq!(e.code, code, "{e}");
    assert!(e.message.contains(text), "{e}");
}

/// The rows of the table of states that `settle` decides.
#[test]
fn an_outgoing_case_ends_in_the_state_of_the_table() {
    let mut rows = 0;
    for row in state_rows() {
        let (Event::Settled(outcome), Some(mut before)) = (&row.event, row.before) else {
            continue;
        };
        rows += 1;
        let fx = fx();
        before.noticed = true;
        fx.outbox(&before);
        let outcome = <Settled as clap::ValueEnum>::from_str(outcome, false).unwrap();
        let (text, note) = fx.settle(before.transfer_id.as_str(), outcome).unwrap();
        assert_eq!(note, None, "{}", row.name);
        assert_eq!(
            text,
            format!(
                "transfer {} is settled as {}\n",
                before.transfer_id,
                word(outcome)
            )
        );
        let after = fx.sent(before.transfer_id.as_str());
        assert_eq!(after.state, row.state, "{}", row.name);
        assert_eq!(after.code, row.code, "{}", row.name);
        // It was not delivered after all, which the first notice did not say.
        let told = matches!(after.state, State::Stored | State::Applied);
        assert_eq!(after.noticed, told, "{}", row.name);
        assert_eq!(after.content, before.content);
        assert_eq!(after.receipt, before.receipt);
    }
    assert_eq!(rows, 6);
}

#[test]
fn an_incoming_case_changes_only_its_record() {
    let held_code = Some(Code::SecondResult);
    let not = (Outcome::Refused, Some(Code::NotStored));
    for (prepared, outcome, after) in [
        (task_in_prepared(), Settled::Stored, (Outcome::Stored, None)),
        (task_in_prepared(), Settled::NotStored, not),
        (
            result_in_prepared(Target::Inbox),
            Settled::Stored,
            (Outcome::Stored, None),
        ),
        (
            result_in_prepared(Target::Held),
            Settled::Held,
            (Outcome::Held, held_code),
        ),
        (result_in_prepared(Target::Held), Settled::NotStored, not),
        (
            control_in_prepared(),
            Settled::Applied,
            (Outcome::Applied, None),
        ),
        (control_in_prepared(), Settled::NotApplied, not),
    ] {
        let fx = fx();
        fx.held();
        fx.outbox(&answered_task(State::Unclear, Some(result_note(true))));
        let before = unclear(prepared);
        fx.receipt(&before);
        let kept = |fx: &Fx| {
            let mut files = fx.files();
            files.retain(|(p, _)| *p != fx.bridge.receipt(&before.transfer.transfer_id));
            files
        };
        let others = kept(&fx);
        fx.settle(before.transfer.transfer_id.as_str(), outcome)
            .unwrap();
        let record = fx.record(before.transfer.transfer_id.as_str());
        assert_eq!((record.outcome, record.code), after, "{outcome:?}");
        assert_eq!(record.transfer, before.transfer);
        assert_ne!(record.stored_at, before.stored_at);
        // The note in the task too.
        assert_eq!(kept(&fx), others, "{outcome:?}");
    }
}

#[test]
fn an_outcome_that_does_not_fit_is_a_usage_error() {
    use Settled::*;
    let fx = fx();
    fx.outbox(&in_state(task_out(), State::Unclear));
    fx.outbox(&in_state(result_out(), State::Unclear));
    fx.outbox(&in_state(control_out(), State::Unclear));
    fx.receipt(&unclear(task_in_prepared()));
    fx.receipt(&unclear(control_in_prepared()));
    unclear_held(&fx);
    let files = fx.files();
    for (id, fitting, list) in [
        (TASK_OUT, &[Stored, NotStored][..], "stored or not-stored"),
        (
            RESULT_OUT,
            &[Stored, Held, NotStored],
            "stored or held or not-stored",
        ),
        (
            CONTROL_OUT,
            &[Applied, NotApplied],
            "applied or not-applied",
        ),
        (TASK_IN, &[Stored, NotStored], "stored or not-stored"),
        (RESULT_IN, &[Held, NotStored], "held or not-stored"),
        (CONTROL_IN, &[Applied, NotApplied], "applied or not-applied"),
    ] {
        for outcome in [Stored, Held, Applied, NotStored, NotApplied, Drop] {
            if !fitting.contains(&outcome) {
                let mut t = Pretend::typing("mac");
                let result = fx.settle_with(&mut t, id, outcome);
                assert_error(result, exit::USAGE, &format!("it can be {list}"));
                assert_eq!(t.shown, "");
            }
        }
    }
    assert_eq!(fx.files(), files);
}

/// Only a case that nobody can tell is open.
#[test]
fn what_is_not_open_is_not_settled() {
    let fx = fx();
    let mut waiting = task_out();
    waiting.expires_at = value("2099-01-01T00:00:00Z");
    fx.outbox(&waiting);
    let result = fx.settle(TASK_OUT, Settled::NotStored);
    assert_error(result, exit::REFUSED, "is waiting, not unclear");
    let mut tried = in_state(waiting, State::Tried);
    fx.outbox(&tried);
    let result = fx.settle(TASK_OUT, Settled::NotStored);
    assert_error(result, exit::REFUSED, "is tried, not unclear");
    // Without a bridge it stays so in the file after its time.
    tried.queued_at = value("2026-01-01T00:00:00Z");
    tried.expires_at = value("2026-01-02T00:00:00Z");
    fx.outbox(&tried);
    fx.settle(TASK_OUT, Settled::NotStored).unwrap();
    assert_eq!(fx.sent(TASK_OUT).state, State::Expired);

    // The bridge closes it when it starts again.
    let prepared = task_in_prepared();
    let path = fx.at(Folder::Prepared, TASK_IN);
    fx.bridge.write(&path, &prepared).unwrap();
    let result = fx.settle(TASK_IN, Settled::Stored);
    assert_error(result, exit::REFUSED, "has not finished");

    for (computer, id) in [("mac", TASK_IN_ID), ("mac", CONTROL_IN), ("pc", TASK_OUT)] {
        let mut t = Pretend::typing(computer);
        let e = settle(&fx.root, &mut t, computer, id, Settled::Stored).unwrap_err();
        assert_eq!(e.code, exit::NOT_FOUND, "{e}");
        assert_eq!(t.shown, "");
    }
    // Of another computer.
    let mut t = Pretend::typing("lab");
    fx.receipt(&unclear(task_in_prepared()));
    let e = settle(&fx.root, &mut t, "lab", TASK_IN, Settled::Stored).unwrap_err();
    assert_eq!(e.code, exit::NOT_FOUND, "{e}");
}

/// `held` needs the result, and one that can be read.
#[test]
fn a_result_is_settled_as_held_only_when_it_is_there() {
    let fx = fx();
    unclear_held(&fx);
    let path = fx.at(Folder::Held, RESULT_IN);
    let bytes = fs::read(&path).unwrap();
    fs::remove_file(&path).unwrap();
    let result = fx.settle(RESULT_IN, Settled::Held);
    assert_error(result, exit::REFUSED, "is not in held/");
    fs::write(&path, "{").unwrap();
    let result = fx.settle(RESULT_IN, Settled::Held);
    assert_error(result, exit::ERROR, "cannot be read");
    assert_eq!(fx.record(RESULT_IN).outcome, Outcome::Unclear);
    fs::write(&path, bytes).unwrap();
    fx.settle(RESULT_IN, Settled::Held).unwrap();
    assert_eq!(fx.record(RESULT_IN).code, Some(Code::SecondResult));
}

#[test]
fn dropping_a_held_result_keeps_its_record() {
    let fx = fx();
    fx.held();
    let path = fx.at(Folder::Held, RESULT_IN);
    let record = fx.record(RESULT_IN);
    let mut t = Pretend::typing("mac");
    fx.settle_with(&mut t, RESULT_IN, Settled::Drop).unwrap();
    assert!(t.shown.contains("HELD id="), "{}", t.shown);
    assert!(!t.shown.contains("Two findings."), "{}", t.shown);
    assert!(!path.exists());
    assert_eq!(fx.record(RESULT_IN), record);
    // Again, without a question.
    let mut t = Pretend::typing("mac");
    fx.settle_with(&mut t, RESULT_IN, Settled::Drop).unwrap();
    assert_eq!(t.shown, "");
    // The record was pruned.
    fx.held();
    fs::remove_file(fx.bridge.receipt(&value(RESULT_IN))).unwrap();
    let result = fx.settle(RESULT_IN, Settled::Held);
    assert_error(result, exit::USAGE, "it can be drop");
    fx.settle(RESULT_IN, Settled::Drop).unwrap();
    assert!(!path.exists());
}

/// Exit 70, and then the record was pruned. The next run cannot know that
/// there was a result, so it does not say that it dropped one.
#[test]
fn a_drop_runs_again_after_its_record_was_pruned() {
    let fx = fx();
    fx.held();
    let path = fx.at(Folder::Held, RESULT_IN);
    let disk = Disk::watch();
    let folder = path.parent().unwrap().to_owned();
    disk.fail_flush(&if cfg!(windows) {
        fx.bridge.folder(Folder::Tmp)
    } else {
        folder.clone()
    });
    let e = fx.settle(RESULT_IN, Settled::Drop).unwrap_err();
    assert_eq!(e.code, exit::ERROR, "{e}");
    fs::remove_file(fx.bridge.receipt(&value(RESULT_IN))).unwrap();
    if cfg!(not(windows)) {
        disk.fail_flush(&folder);
        let e = fx.settle(RESULT_IN, Settled::Drop).unwrap_err();
        assert_eq!(e.code, exit::ERROR, "{e}");
    }
    let mut t = Pretend::typing("mac");
    let (text, _) = fx.settle_with(&mut t, RESULT_IN, Settled::Drop).unwrap();
    assert_eq!(
        text,
        format!("nothing is held under the transfer ID {RESULT_IN}\n")
    );
    assert_eq!(t.shown, "");
    disk.power_cut();
    assert_eq!(path.exists(), cfg!(windows));
    for id in [RESULT_IN_ID, "../x", ""] {
        let result = fx.settle(id, Settled::Drop);
        assert_error(result, exit::NOT_FOUND, "no transfer");
    }
}

/// The registration of a control command is all that names its computer. When
/// it is gone from the alias list, any computer could claim the record.
#[test]
fn a_record_of_nobody_is_not_settled() {
    let fx = fx();
    let mut prepared = control_in_prepared();
    prepared.registration = value(&format!("{}-{}", "d".repeat(32), "1".repeat(32)));
    fx.receipt(&unclear(prepared));
    let files = fx.files();
    for name in ["mac", "lab"] {
        for outcome in [Settled::Applied, Settled::Drop] {
            let mut t = Pretend::typing(name);
            let result = settle(&fx.root, &mut t, name, CONTROL_IN, outcome);
            assert_error(result, exit::REFUSED, "which computer the record");
            assert_eq!(t.shown, "");
        }
    }
    assert_eq!(fx.files(), files);
}

/// Its place or its alias says `mac`, and its registration `lab`.
#[test]
fn a_file_that_names_two_computers_is_not_settled() {
    let fx = fx();
    fx.register_lab();
    let of_lab: Registration = value(&format!("{LAB}-{}", "1".repeat(32)));
    let mut entry = in_state(task_out(), State::Unclear);
    entry.registration = of_lab.clone();
    fx.outbox(&entry);
    let mut prepared = task_in_prepared();
    prepared.registration = of_lab.clone();
    fx.receipt(&unclear(prepared));
    fx.held();
    let mut received = result_in();
    received.remote.registration = of_lab;
    fx.bridge
        .write(&fx.at(Folder::Held, RESULT_IN), &received)
        .unwrap();
    let files = fx.files();
    for (id, outcome) in [
        (TASK_OUT, Settled::Stored),
        (TASK_IN, Settled::Stored),
        (RESULT_IN, Settled::Drop),
    ] {
        let result = fx.settle(id, outcome);
        assert_error(result, exit::REFUSED, "nobody can tell whose it is");
    }
    assert_eq!(fx.files(), files);
}

#[test]
fn settle_refuses_a_redirected_folder() {
    let fx = fx();
    fx.held();
    let held = fx.bridge.folder(Folder::Held);
    let (mac, pc) = (held.join("mac"), held.join("pc"));
    fs::rename(&mac, &pc).unwrap();
    redirect(&mac, &pc);
    let result = fx.settle(RESULT_IN, Settled::Drop);
    assert_error(result, exit::REFUSED, "link or a junction");
    assert_eq!(fs::read_dir(&pc).unwrap().count(), 1);
}

/// The run after exit 70 makes the folder of the entry durable too: `sent/`
/// itself is flushed for that only.
#[test]
fn a_repeat_makes_the_folder_durable() {
    let fx = fx();
    let done = in_state(task_out(), State::Stored);
    let path = fx.at(Folder::Sent, TASK_OUT);
    let folder = path.parent().unwrap();
    fsutil::durable_dir(folder).unwrap();
    fs::write(&path, bridge::file_bytes(&done)).unwrap();
    let disk = Disk::watch();
    disk.fail_flush(&fx.bridge.folder(Folder::Sent));
    let result = fx.settle(TASK_OUT, Settled::Stored);
    assert_error(result, exit::ERROR, "run the same command again");
    fx.settle(TASK_OUT, Settled::Stored).unwrap();
    disk.power_cut();
    assert_eq!(fx.sent(TASK_OUT), done);
}

#[test]
fn settle_changes_nothing_without_the_owner() {
    let fx = fx();
    fx.outbox(&in_state(task_out(), State::Unclear));
    let files = fx.files();
    let mut away = Pretend::typing("mac");
    away.there = false;
    for mut t in [away, Pretend::typing(""), Pretend::typing("lab")] {
        let e = fx
            .settle_with(&mut t, TASK_OUT, Settled::Stored)
            .unwrap_err();
        assert_eq!(e.code, exit::REFUSED, "{e}");
        assert_eq!(fx.files(), files);
        if t.there {
            assert!(t.shown.contains(r#"subject="Review the diff""#));
            assert!(!t.shown.contains("Please review"), "{}", t.shown);
        }
    }
    for text in [r#"{"format":2,"written_by":"x","reserved":[]}"#, "{"] {
        fs::write(fx.bridge.remotes(), text).unwrap();
        let mut t = Pretend::typing("mac");
        let result = fx.settle_with(&mut t, TASK_OUT, Settled::Stored);
        assert_error(result, exit::REFUSED, "");
        assert_eq!(t.shown, "");
    }
}

/// An answer of the other computer, or another settlement, while the owner
/// reads.
#[test]
fn settle_changes_nothing_when_the_case_changed_meanwhile() {
    type Change = fn(&Fx);
    let changes: [(Change, &str); 4] = [
        (
            |fx| {
                let mut entry = in_state(task_out(), State::Unclear);
                entry.code = Some(Code::Crash);
                fx.outbox(&entry);
            },
            "changed while you were reading",
        ),
        (
            |fx| fx.outbox(&in_state(task_out(), State::Stored)),
            "changed while you were reading",
        ),
        (
            |fx| fx.outbox(&in_state(task_out(), State::Expired)),
            "settled as not-stored already",
        ),
        (
            |fx| fs::write(fx.bridge.remotes(), "{").unwrap(),
            "cannot be read",
        ),
    ];
    for (change, text) in changes {
        let fx = Rc::new(fx());
        fx.outbox(&in_state(task_out(), State::Unclear));
        let mut t = Pretend::typing("mac");
        let inner = fx.clone();
        t.meanwhile = Box::new(move || change(&inner));
        let e = fx
            .settle_with(&mut t, TASK_OUT, Settled::Stored)
            .unwrap_err();
        assert_eq!(e.code, exit::REFUSED, "{e}");
        assert!(e.message.contains(text), "{e}");
        let after = fx.files();
        change(&fx);
        assert_eq!(fx.files(), after);
    }
}

/// The outcome stays, whatever the owner says later.
#[test]
fn a_settled_case_keeps_its_outcome() {
    for (id, first, other) in [
        (TASK_OUT, Settled::Stored, Settled::NotStored),
        (TASK_OUT, Settled::NotStored, Settled::Stored),
        (TASK_IN, Settled::Stored, Settled::NotStored),
        (CONTROL_IN, Settled::NotApplied, Settled::Applied),
        (RESULT_IN, Settled::Held, Settled::NotStored),
    ] {
        let fx = fx();
        fx.outbox(&in_state(task_out(), State::Unclear));
        fx.receipt(&unclear(task_in_prepared()));
        fx.receipt(&unclear(control_in_prepared()));
        unclear_held(&fx);
        fx.settle(id, first).unwrap();
        let files = fx.files();
        let result = fx.settle(id, other);
        assert_error(result, exit::REFUSED, "is settled as");
        let mut t = Pretend::typing("mac");
        fx.settle_with(&mut t, id, first).unwrap();
        assert_eq!(t.shown, "");
        assert_eq!(fx.files(), files);
    }
}

/// `refused` says that the other computer does not have it, as the owner did.
#[test]
fn a_refusal_that_came_first_counts_as_not_stored() {
    let fx = fx();
    let mut refused = in_state(task_out(), State::Refused);
    refused.code = Some(Code::NoRule);
    fx.bridge
        .write(&fx.at(Folder::Sent, TASK_OUT), &refused)
        .unwrap();
    fx.settle(TASK_OUT, Settled::NotStored).unwrap();
    assert_eq!(fx.sent(TASK_OUT), refused);
    let result = fx.settle(TASK_OUT, Settled::Stored);
    assert_error(result, exit::REFUSED, "settled as not-stored");
}

/// The outcome is there or not after a crash, never something between, and
/// the same command ends it.
#[test]
fn a_crash_leaves_an_outcome_that_the_same_command_ends() {
    for id in [TASK_OUT, TASK_IN, RESULT_IN] {
        let fx = fx();
        fx.outbox(&in_state(task_out(), State::Unclear));
        fx.receipt(&unclear(task_in_prepared()));
        unclear_held(&fx);
        let outcome = if id == RESULT_IN {
            Settled::Held
        } else {
            Settled::Stored
        };
        let disk = Disk::watch();
        let done = disk.crash_after("settle.decided", || fx.settle(id, outcome));
        assert!(done.is_none(), "{id}");
        disk.power_cut();
        if id == TASK_OUT {
            // The bridge moves such an entry at its next start.
            let entry: Entry = bridge::read(&fx.at(Folder::Outbox, id)).unwrap();
            assert_eq!(entry.state, State::Stored);
        }
        fx.settle(id, outcome).unwrap();
        if id == TASK_OUT {
            assert_eq!(fx.sent(id).state, State::Stored);
        }
    }
}

/// The write fails, or it works but may not last: exit 70. The same command
/// writes again, and that one lasts.
#[test]
fn an_outcome_that_may_not_last_is_written_again() {
    for id in [TASK_OUT, TASK_IN] {
        for at in [At::Rename, At::Renamed] {
            let fx = fx();
            fx.outbox(&in_state(task_out(), State::Unclear));
            fx.receipt(&unclear(task_in_prepared()));
            let path = if id == TASK_OUT {
                fx.at(Folder::Outbox, id)
            } else {
                fx.bridge.receipt(&value(id))
            };
            let disk = Disk::watch();
            for _ in 0..if at == At::Rename { 4 } else { 1 } {
                disk.at(at, &path, || Err(std::io::Error::other("no disk")));
            }
            let e = fx.settle(id, Settled::Stored).unwrap_err();
            assert_eq!(e.code, exit::ERROR, "{e}");
            assert!(e.message.contains("run the same command again"), "{e}");
            fx.settle(id, Settled::Stored).unwrap();
            disk.power_cut();
            if id == TASK_OUT {
                assert_eq!(fx.sent(id).state, State::Stored);
            } else {
                assert_eq!(fx.record(id).outcome, Outcome::Stored);
            }
        }
    }
}

/// The outcome counts, although the entry stays in `outbox/`.
#[test]
fn an_entry_that_cannot_move_is_settled_with_a_note() {
    let fx = fx();
    fx.outbox(&in_state(task_out(), State::Unclear));
    let disk = Disk::watch();
    let target = fx.at(Folder::Sent, TASK_OUT);
    for _ in 0..4 {
        disk.at(At::Rename, &target, || {
            Err(std::io::Error::other("no move"))
        });
    }
    let (_, note) = fx.settle(TASK_OUT, Settled::Stored).unwrap();
    assert!(note.unwrap().contains("cq-bridge moves it"));
    let entry: Entry = bridge::read(&fx.at(Folder::Outbox, TASK_OUT)).unwrap();
    assert_eq!(entry.state, State::Stored);
    fx.settle(TASK_OUT, Settled::Stored).unwrap();
    assert_eq!(fx.sent(TASK_OUT).state, State::Stored);
}

/// A removal that may not last, and the run after it.
#[test]
fn a_drop_that_may_not_last_is_run_again() {
    let fx = fx();
    fx.held();
    let path = fx.at(Folder::Held, RESULT_IN);
    let disk = Disk::watch();
    disk.fail_flush(&if cfg!(windows) {
        fx.bridge.folder(Folder::Tmp)
    } else {
        path.parent().unwrap().to_owned()
    });
    let e = fx.settle(RESULT_IN, Settled::Drop).unwrap_err();
    assert_eq!(e.code, exit::ERROR, "{e}");
    fx.settle(RESULT_IN, Settled::Drop).unwrap();
    disk.power_cut();
    // As for a hold, Windows has no call that makes up for the failed flush.
    assert_eq!(path.exists(), cfg!(windows));
}

/// The settled entry may have a second answer, which the unclear one stopped.
#[test]
fn a_new_answer_follows_one_that_was_not_stored() {
    let fx = fx();
    fx.outbox(&in_state(result_out(), State::Unclear));
    let route = crate::outbox::Route::to_session(&alias_list(), "mac-admin").unwrap();
    let mut second = result_out();
    second.transfer_id = value("000000000000000000000000000000aa");
    let check = || {
        crate::outbox::Outbox::open(&fx.root, route.clone())
            .unwrap()
            .check_first_answer(&second)
    };
    assert_error(check(), exit::REFUSED, "state unclear");
    fx.settle(RESULT_OUT, Settled::NotStored).unwrap();
    check().unwrap();
}

/// What `settle` writes, a reader accepts, whatever receipt came last.
#[test]
fn a_settled_entry_keeps_the_receipt_that_left_it_unclear() {
    let fx = fx();
    let mut entry = in_state(task_out(), State::Unclear);
    entry.code = Some(Code::Crash);
    entry.receipt = Some(receipt_for(&entry, Outcome::Unclear, entry.code));
    fx.outbox(&entry);
    fx.settle(TASK_OUT, Settled::Stored).unwrap();
    let after = fx.sent(TASK_OUT);
    after.check(&fx.at(Folder::Sent, TASK_OUT)).unwrap();
    assert_eq!(after.receipt, entry.receipt);
}
