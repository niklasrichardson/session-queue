//! Section 9.2: `admin` on the Mac answers `TASK_OUT` of `queue-admin`.

use std::io;

use cq::ask::Terminal;
use cq::bridge::file_bytes;
use cq::bridge::fixtures::{
    CONTROL_OUT, MAC_BUILDER, RESULT_IN, RESULT_IN_DIGEST, RESULT_OUT, TASK_OUT_ID, alias_list,
    answered_task, control_out, finished, in_state, redirect, result_in, result_in_prepared,
    result_note, result_out, task_out,
};
use cq::bridge::outgoing::State;
use cq::bridge::receipt::Receipt;
use cq::claim;
use cq::faults::{Disk, Step as At};
use cq::message::MAX_BODY_BYTES;
use cq::remote::{Settled, settle};

use super::*;

/// Every durable step of a result that is stored, in their order.
const STEPS: [&str; 8] = [
    "receive.staged",
    "receive.prepared",
    "receive.moved",
    "receive.noted",
    "send.moved",
    "receive.finished",
    "receive.unstaged",
    "receive.cleared",
];

/// A result like `RESULT_IN`, for the task `task`, after `change`.
fn answer(id: &str, task: &str, change: impl FnOnce(&mut cq::message::Message)) -> Frame {
    let received = result_in();
    let mut message = received.message;
    message.id = received.remote.original_id;
    message.from = received.remote.from;
    message.created = QUEUED.to_owned();
    change(&mut message);
    let to = message.to.clone();
    let message = Message::new(value(id), &message, &to, Some(value(task)), value(QUEUED));
    Frame::Message(message.unwrap())
}

/// `RESULT_IN`.
fn result() -> Frame {
    answer(RESULT_IN, TASK_OUT, |_| {})
}

/// Another answer to the same task.
fn second() -> Frame {
    answer(OTHER, TASK_OUT, |m| m.body = "Three findings.".to_owned())
}

fn put(pc: &Pc, entry: &Entry) {
    let folder = match entry.state.is_final() {
        true => Folder::Sent,
        false => Folder::Outbox,
    };
    let path = pc
        .bridge
        .transfer(folder, &entry.computer, &entry.transfer_id);
    pc.bridge.write(&path, entry).unwrap();
}

fn with(entry: &Entry) -> Pc {
    let pc = Pc::new();
    put(&pc, entry);
    pc
}

fn with_task(state: State) -> Pc {
    with(&in_state(task_out(), state))
}

fn change(mut entry: Entry, change: impl FnOnce(&mut cq::message::Message)) -> Entry {
    let outgoing::Content::Message { message, .. } = &mut entry.content else {
        panic!("not a message");
    };
    change(message);
    entry
}

/// `RESULT_IN` is in the inbox once, and its task says so.
#[track_caller]
fn has_answer(pc: &mut Pc, when: &str) {
    let (path, received) = pc.only_message();
    assert!(path.starts_with(pc.root.path().join("inbox")), "{when}");
    assert_eq!(received.remote.transfer_id.as_str(), RESULT_IN, "{when}");
    let local_id = received.message.id;
    assert_eq!(received.message.reply_to.as_deref(), Some(TASK_OUT_ID));
    let record = pc.record(RESULT_IN).expect("a record");
    assert_eq!((record.outcome, record.code), (Outcome::Stored, None));
    assert!(pc.open().is_empty(), "{when}: {:?}", pc.open());
    let (folder, task) = pc.task_entry(TASK_OUT).unwrap();
    assert_eq!((folder, task.state), (Folder::Sent, State::Stored));
    let note = pc.note().expect("a note");
    assert_eq!(note.transfer_id.as_str(), RESULT_IN, "{when}");
    assert_eq!((note.local_id, note.unclear), (local_id.clone(), false));
    // Another attempt changes nothing.
    let receipt = pc.ask(&result());
    assert_eq!(receipt.outcome, Outcome::Stored, "{when}");
    assert_eq!(receipt.local_id, Some(local_id), "{when}");
    assert_eq!(pc.messages().len(), 1, "{when}");
    assert_eq!(pc.task_entry(TASK_OUT).unwrap().1, task, "{when}");
}

/// The result `id` is in `held/` only, and the answer says why.
#[track_caller]
fn is_held(pc: &Pc, id: &str, receipt: &Receipt, code: Code, when: &str) -> Received {
    let answer = (receipt.outcome, receipt.code);
    assert_eq!(answer, (Outcome::Held, Some(code)), "{when}");
    assert!(receipt.local_id.is_none() && receipt.digest.is_some());
    let record = pc.record(id).expect("a record");
    assert_eq!((record.outcome, record.code), answer, "{when}");
    assert!(pc.open().is_empty(), "{when}: {:?}", pc.open());
    let path = pc.file_of(Folder::Held, id);
    let messages = pc.messages();
    let found = messages.into_iter().find(|(p, _)| *p == path);
    let received = found.unwrap_or_else(|| panic!("{when}: not in held/")).1;
    assert_eq!(received.remote.transfer_id.as_str(), id, "{when}");
    received
}

#[test]
fn the_result_here_is_that_of_the_example_files() {
    let Frame::Message(message) = result() else {
        unreachable!()
    };
    assert_eq!(message.digest(), value(RESULT_IN_DIGEST));
}

#[test]
fn a_result_goes_to_the_session_that_sent_the_task() {
    for state in [State::Tried, State::Unclear, State::Stored] {
        let mut pc = with_task(state);
        let receipt = pc.ask(&result());
        assert_eq!((receipt.outcome, receipt.code), (Outcome::Stored, None));
        let (_, received) = pc.only_message();
        let message = &received.message;
        assert_eq!((&*message.from, &*message.to), ("mac-admin", "queue-admin"));
        assert_eq!(message.subject, "Re: Review the diff");
        assert_eq!(
            (message.status, message.hops),
            (result_in().message.status, 1)
        );
        assert!(message.parent.is_none() && message.from_session_id.is_none());
        let local = &message.id;
        let mut lines = Vec::new();
        if state != State::Stored {
            lines.push(format!(
                "out message stored computer=mac from=queue-admin to=mac-admin type=task \
                 transfer={TASK_OUT}"
            ));
        }
        lines.push(format!(
            "in message stored computer=mac from=mac-admin to=queue-admin type=result \
             transfer={RESULT_IN} local={local}"
        ));
        assert_eq!(pc.lines, lines);
        has_answer(&mut pc, &format!("{state:?}"));
    }
}

/// Each line of the table, in a situation that passes all lines above it.
#[test]
fn a_result_that_fits_no_task_is_held() {
    use State::*;
    type Case = (&'static str, Option<Entry>, Frame, Code, bool);
    let tried = || in_state(task_out(), Tried);
    let as_it_is = |_: &mut cq::message::Message| {};
    let about = |task: &str| answer(RESULT_IN, task, as_it_is);
    let other = MAC_ADMIN.replace("1d7c90ab", "1d7c90ac");
    let info = change(tried(), |m| m.kind = MsgType::Info);
    let noted = |unclear| {
        let mut note = result_note(unclear);
        note.transfer_id = value(OTHER);
        Some(answered_task(Stored, Some(note)))
    };
    let mut pc = Pc::new();
    pc.accept(
        ALLOWED,
        &format!("{ALLOWED}\n\n[[allow]]\n{}", to_builder()),
    );
    let cases: Vec<Case> = vec![
        ("no entry", None, result(), Code::NoTask, false),
        ("an info", Some(info), result(), Code::NoTask, false),
        (
            "a result",
            Some(in_state(result_out(), Stored)),
            about(RESULT_OUT),
            Code::NoTask,
            false,
        ),
        (
            "a command",
            Some(in_state(control_out(), Tried)),
            about(CONTROL_OUT),
            Code::NoTask,
            false,
        ),
        (
            "another session has the alias",
            Some(Entry {
                registration: value(&other),
                ..tried()
            }),
            result(),
            Code::NoTask,
            false,
        ),
        (
            "for another session here",
            Some(tried()),
            answer(RESULT_IN, TASK_OUT, |m| m.to = "builder".to_owned()),
            Code::NoTask,
            false,
        ),
        (
            "never sent",
            Some(task_out()),
            result(),
            Code::NoTask,
            false,
        ),
        (
            "refused",
            Some(Entry {
                code: Some(Code::NoRule),
                ..in_state(task_out(), Refused)
            }),
            result(),
            Code::NoTask,
            false,
        ),
        (
            "expired, or settled as not stored",
            Some(in_state(task_out(), Expired)),
            result(),
            Code::NoTask,
            false,
        ),
        (
            "14 days old",
            Some(Entry {
                queued_at: days_before(&pc, 14, 0),
                ..tried()
            }),
            result(),
            Code::TaskExpired,
            true,
        ),
        ("answered", noted(false), result(), Code::SecondResult, true),
        (
            "maybe answered",
            noted(true),
            result(),
            Code::ResultUnclear,
            true,
        ),
    ];
    for (name, entry, frame, code, has_task) in cases {
        for folder in [Folder::Sent, Folder::Held, Folder::Receipts] {
            fs::remove_dir_all(pc.bridge.folder(folder)).unwrap();
        }
        fs::remove_dir_all(pc.bridge.folder(Folder::Outbox)).unwrap();
        pc.bridge.make_durable(&Folder::ALL).unwrap();
        if let Some(entry) = &entry {
            put(&pc, entry);
        }
        pc.lines.clear();
        let receipt = pc.ask(&frame);
        let received = is_held(&pc, RESULT_IN, &receipt, code, name);
        assert_eq!(pc.messages().len(), 1, "{name}");
        let reply_to = received.message.reply_to.as_deref();
        assert_eq!(reply_to, has_task.then_some(TASK_OUT_ID), "{name}");
        let [line] = &pc.lines[..] else {
            panic!("{name}: {:?}", pc.lines)
        };
        assert!(line.starts_with("in message held computer=mac "), "{line}");
        assert!(line.ends_with(&format!(" code={}", word(code))), "{line}");
        // It says nothing about the task.
        if let Some(entry) = &entry {
            let found = pc.task_entry(entry.transfer_id.as_str());
            assert_eq!(found.unwrap().1, *entry, "{name}");
        }
        assert_eq!(pc.ask(&frame), receipt, "{name}");
        assert_eq!(pc.messages().len(), 1, "{name}");
    }
}

fn to_builder() -> String {
    ALLOWED.replace("queue-admin", "builder")
}

/// `days` and `seconds` before now.
fn days_before(pc: &Pc, days: i64, seconds: i64) -> Time {
    let at = pc.now.as_second() - days * DAY - seconds;
    Timestamp::from_second(at).unwrap().into()
}

/// The first one counts.
#[test]
fn of_several_problems_the_first_one_is_the_reason() {
    let pc = Pc::new();
    let old = days_before(&pc, 20, 0);
    let mut note = result_note(true);
    note.transfer_id = value(OTHER);
    let mut entry = answered_task(State::Stored, Some(note));
    entry.queued_at = old;
    let mut pc = with(&entry);
    let receipt = pc.ask(&result());
    is_held(&pc, RESULT_IN, &receipt, Code::TaskExpired, "old and noted");
    entry.registration = value(&MAC_ADMIN.replace("1d7c90ab", "1d7c90ac"));
    let mut pc = with(&entry);
    let receipt = pc.ask(&result());
    is_held(&pc, RESULT_IN, &receipt, Code::NoTask, "and of another");
}

#[test]
fn a_result_in_the_last_second_is_in_time() {
    let pc = Pc::new();
    let mut entry = in_state(task_out(), State::Stored);
    entry.queued_at = days_before(&pc, 14, -1);
    let mut pc = with(&entry);
    assert_eq!(pc.ask(&result()).outcome, Outcome::Stored);
    has_answer(&mut pc, "in time");
}

/// The other computer cannot name a task that went to someone else.
#[test]
fn a_task_to_another_computer_is_none() {
    let mut pc = Pc::new();
    let to_mac = in_state(task_out(), State::Tried);
    let path = pc
        .bridge
        .transfer(Folder::Outbox, &value("nas"), &value(TASK_OUT));
    let mut to_nas = change(to_mac, |m| m.to = "nas-admin".to_owned());
    to_nas.computer = value("nas");
    pc.bridge.write(&path, &to_nas).unwrap();
    let receipt = pc.ask(&result());
    is_held(&pc, RESULT_IN, &receipt, Code::NoTask, "");
    assert_eq!(bridge::read::<Entry>(&path).unwrap(), to_nas);
}

/// A crash can leave the entry in both folders.
#[test]
fn the_finished_one_of_two_entries_counts() {
    let mut pc = with_task(State::Expired);
    put(&pc, &in_state(task_out(), State::Tried));
    let receipt = pc.ask(&result());
    is_held(&pc, RESULT_IN, &receipt, Code::NoTask, "");
}

#[test]
fn a_damaged_entry_is_no_task_and_one_that_cannot_be_read_is_asked_again() {
    let mut pc = with_task(State::Tried);
    let path = pc.file_of(Folder::Outbox, TASK_OUT);
    // Over the size that is read.
    fs::write(&path, vec![b' '; 5 << 20]).unwrap();
    assert!(pc.fail(&result()).starts_with("read "));
    pc.has_nothing();
    fs::write(&path, "{").unwrap();
    let receipt = pc.ask(&result());
    is_held(&pc, RESULT_IN, &receipt, Code::NoTask, "");
    assert_eq!(fs::read(&path).unwrap(), b"{");
    // A good copy does not help: the one in `sent/` may say something else.
    let mut pc = with_task(State::Tried);
    let sent = pc.file_of(Folder::Sent, TASK_OUT);
    fs::create_dir_all(sent.parent().unwrap()).unwrap();
    fs::write(&sent, "{").unwrap();
    let receipt = pc.ask(&result());
    is_held(&pc, RESULT_IN, &receipt, Code::NoTask, "two copies");
}

/// A result needs its own rule, also when it answers a task that was allowed.
/// `cq remote` would find the task under that ID, never the result.
#[test]
fn a_result_with_the_id_of_an_entry_here_is_unclear() {
    for state in [State::Tried, State::Stored] {
        let mut pc = with_task(state);
        let task = pc.task_entry(TASK_OUT);
        let frames = [
            answer(TASK_OUT, TASK_OUT, |_| {}),
            answer(TASK_OUT, CONTROL_OUT, |_| {}),
            query(TASK_OUT, QueryKind::Message),
        ];
        for frame in frames {
            assert_is(&pc.ask(&frame), Outcome::Unclear, Code::IdReused);
        }
        let line = format!("in message unclear computer=mac transfer={TASK_OUT} code=id-reused");
        assert_eq!(pc.lines, [line.clone(), line]);
        pc.has_nothing();
        assert_eq!(pc.task_entry(TASK_OUT), task);
        assert_eq!(pc.ask(&result()).outcome, Outcome::Stored);
    }
}

#[test]
fn a_rule_that_goes_before_the_result_counts() {
    let mut pc = with_task(State::Stored);
    pc.accept(ALLOWED, &ALLOWED.replace(", \"result\"", ""));
    assert_is(&pc.ask(&result()), Outcome::Refused, Code::NoRule);
    pc.has_nothing();
    assert!(pc.note().is_none());
    // And back again.
    pc.accept(ALLOWED, ALLOWED);
    assert_eq!(pc.ask(&result()).outcome, Outcome::Stored);
    has_answer(&mut pc, "with the rule");
}

#[test]
fn a_pause_and_a_full_disk_put_it_off() {
    let mut pc = with_task(State::Stored);
    fs::write(pc.root.pause(), "").unwrap();
    assert_is(&pc.ask(&result()), Outcome::Later, Code::Paused);
    fs::remove_file(pc.root.pause()).unwrap();
    pc.receiver.free_space = |_| Ok(MIN_FREE - 1);
    assert_is(&pc.ask(&result()), Outcome::Later, Code::StorageFull);
    pc.has_nothing();
    assert!(pc.note().is_none());
}

#[test]
fn the_store_for_held_results_has_an_end() {
    let mut pc = with_task(State::Stored);
    let dir = pc.bridge.folder(Folder::Held).join("mac");
    fs::create_dir(&dir).unwrap();
    for n in 1..MAX_HELD {
        fs::write(message_file(&dir, &format!("{n:032x}")), "{}").unwrap();
    }
    let unknown = |id| answer(id, CONTROL_OUT, |_| {});
    assert_eq!(pc.ask(&unknown(TASK_IN)).outcome, Outcome::Held);
    let receipt = pc.ask(&unknown(OTHER));
    assert_is(&receipt, Outcome::Later, Code::StorageFull);
    assert_eq!(receipt.retry_after, Some(AFTER_HELD));
    assert!(pc.open().is_empty() && pc.record(OTHER).is_none());
    // The disk is another reason, and passes sooner.
    pc.receiver.free_space = |_| Ok(MIN_FREE - 1);
    assert_eq!(pc.ask(&unknown(OTHER)).retry_after, Some(AFTER_FULL));
    pc.receiver.free_space = |_| Ok(MIN_FREE);
    // It is for those only, and for this computer.
    assert_eq!(pc.ask(&result()).outcome, Outcome::Stored);
    fs::remove_file(message_file(&dir, &format!("{:032x}", 1))).unwrap();
    assert_eq!(pc.ask(&unknown(OTHER)).outcome, Outcome::Held);
}

/// Nothing of it is taken, and it does not touch the task.
#[test]
fn a_hostile_result_gets_nowhere() {
    type Change = fn(&mut cq::message::Message);
    let bad: [(&str, Change); 5] = [
        ("a path as recipient", |m| m.to = "../../x".to_owned()),
        ("a name with a line end", |m| m.from = "admin\nx".to_owned()),
        ("a long text", |m| m.body = "b".repeat(MAX_BODY_BYTES + 1)),
        ("a long subject", |m| {
            m.subject = "s".repeat(bridge::MAX_SUBJECT_BYTES + 1)
        }),
        ("no hop", |m| m.hops = 0),
    ];
    let mut pc = with_task(State::Stored);
    for (name, change) in bad {
        let receipt = pc.ask(&answer(RESULT_IN, TASK_OUT, change));
        let answer = (receipt.outcome, receipt.code);
        assert_eq!(answer, (Outcome::Refused, Some(Code::BadValue)), "{name}");
        pc.has_nothing();
    }
    assert!(pc.note().is_none());
    assert!(pc.lines.iter().all(|l| !l.contains(['\n', '/'])));
    // The same ID with something else, before and after the real one.
    assert_eq!(pc.ask(&result()).outcome, Outcome::Stored);
    for other in [
        answer(RESULT_IN, TASK_OUT, |m| m.body.push('!')),
        answer(RESULT_IN, CONTROL_OUT, |_| {}),
        Frame::Message(message(RESULT_IN, |_| {})),
    ] {
        assert_is(&pc.ask(&other), Outcome::Unclear, Code::IdReused);
    }
    has_answer(&mut pc, "after all");
}

/// A folder that leads elsewhere could be that of anyone.
#[test]
fn a_folder_that_leads_elsewhere_has_no_answer() {
    for folder in [Folder::Held, Folder::Outbox, Folder::Sent] {
        let mut pc = Pc::new();
        let elsewhere = pc.setup.root().join("elsewhere");
        fs::create_dir(&elsewhere).unwrap();
        redirect(&pc.bridge.folder(folder).join("mac"), &elsewhere);
        pc.fail(&result());
        assert_eq!(fs::read_dir(&elsewhere).unwrap().count(), 0);
        assert!(pc.record(RESULT_IN).is_none() && pc.open().is_empty());
    }
}

/// The bridge ends after `step` and the power is cut. Then a new one starts.
fn ended_after(step: &str, mut pc: Pc, frame: &Frame) -> Pc {
    let disk = Disk::watch();
    assert!(disk.crash_after(step, || pc.ask(frame)).is_none(), "{step}");
    disk.power_cut();
    pc.restart();
    pc
}

#[test]
fn a_bridge_that_ends_at_any_step_stores_it_once() {
    for state in [State::Tried, State::Unclear, State::Stored] {
        for step in STEPS {
            if step == "send.moved" && state == State::Stored {
                continue;
            }
            let when = format!("{state:?}, after {step}");
            // The sender tries again.
            let mut pc = ended_after(step, with_task(state), &result());
            assert_eq!(pc.ask(&result()).outcome, Outcome::Stored, "{when}");
            has_answer(&mut pc, &when);
            // Another result comes first. This one was first all the same,
            // once its prepared record was there.
            let mut pc = ended_after(step, with_task(state), &result());
            let receipt = pc.ask(&second());
            if step == STEPS[0] {
                assert_eq!(receipt.outcome, Outcome::Stored, "{when}");
                let receipt = pc.ask(&result());
                is_held(&pc, RESULT_IN, &receipt, Code::SecondResult, &when);
            } else {
                is_held(&pc, OTHER, &receipt, Code::SecondResult, &when);
                fs::remove_file(pc.file_of(Folder::Held, OTHER)).unwrap();
                has_answer(&mut pc, &when);
            }
        }
    }
}

#[test]
fn a_bridge_that_ends_at_any_step_holds_it_once() {
    let steps = STEPS
        .iter()
        .filter(|s| !["receive.noted", "send.moved"].contains(s));
    for step in steps {
        let mut pc = ended_after(step, with_task(State::Waiting), &result());
        // Recovery decides nothing again: it was held before this.
        put(&pc, &in_state(task_out(), State::Tried));
        let receipt = pc.ask(&result());
        if *step == STEPS[0] {
            has_answer(&mut pc, step);
        } else {
            is_held(&pc, RESULT_IN, &receipt, Code::NoTask, step);
            assert!(pc.note().is_none(), "{step}");
        }
        assert_eq!(pc.messages().len(), 1, "{step}");
    }
}

/// A session is faster than the next bridge.
#[test]
fn a_result_that_a_session_has_taken_is_not_stored_again() {
    for step in &STEPS[2..4] {
        let mut pc = ended_after(step, with_task(State::Tried), &result());
        let (_, received) = pc.only_message();
        claim::claim(&pc.root, "queue-admin", &received.message.id).unwrap();
        pc.recover().unwrap();
        assert_eq!(pc.only_message().1, received, "{step}");
        assert_eq!(pc.note().unwrap().local_id, received.message.id, "{step}");
        assert_eq!(pc.ask(&result()).outcome, Outcome::Stored, "{step}");
    }
}

/// The writes of step 9 fail: before the file is there, and when it is there
/// but not durable.
#[test]
fn a_note_that_cannot_be_written_has_no_answer() {
    for (folder, state) in [
        (Folder::Outbox, State::Tried),
        (Folder::Sent, State::Tried),
        (Folder::Sent, State::Stored),
    ] {
        for at in [At::Rename, At::Renamed] {
            for is_cut in [false, true] {
                let when = format!("{folder:?}, {state:?}, {at:?}, {is_cut}");
                let mut pc = with_task(state);
                let disk = Disk::watch();
                let tries = if at == At::Rename {
                    fsutil::RETRIES + 1
                } else {
                    1
                };
                for _ in 0..tries {
                    disk.at(at, &pc.file_of(folder, TASK_OUT), || {
                        Err(io::Error::other("the disk fails"))
                    });
                }
                let why = pc.fail(&result());
                assert!(why.contains("the disk fails"), "{when}: {why}");
                assert!(pc.record(RESULT_IN).is_none(), "{when}");
                if is_cut {
                    disk.power_cut();
                    pc.restart();
                }
                assert_eq!(pc.ask(&result()).outcome, Outcome::Stored, "{when}");
                disk.power_cut();
                pc.restart();
                has_answer(&mut pc, &when);
            }
        }
    }
}

/// `RESULT_IN` is prepared, and its message is nowhere.
fn lost(task: &Entry) -> Pc {
    let pc = with(task);
    let path = pc.file_of(Folder::Prepared, RESULT_IN);
    let record = result_in_prepared(Target::Inbox);
    pc.bridge.write(&path, &record).unwrap();
    pc
}

/// What changed between the decision and the recovery does not undo it.
#[test]
fn recovery_notes_the_result_and_keeps_what_the_owner_settled() {
    // `later` came for another attempt before the bridge ended.
    let mut waiting = in_state(task_out(), State::Tried);
    waiting.state = State::Waiting;
    waiting.code = Some(Code::Paused);
    for (entry, state) in [
        (in_state(task_out(), State::Expired), State::Expired),
        (in_state(task_out(), State::Stored), State::Stored),
        (waiting, State::Stored),
    ] {
        let mut pc = lost(&entry);
        let staged = pc.file_of(Folder::Staging, RESULT_IN);
        pc.bridge.write(&staged, &result_in()).unwrap();
        pc.recover().unwrap();
        let (folder, after) = pc.task_entry(TASK_OUT).unwrap();
        assert_eq!((folder, after.state), (Folder::Sent, state));
        if entry.state.is_final() {
            assert_eq!(after.finished_at, entry.finished_at);
        }
        assert_eq!(pc.note().unwrap().transfer_id.as_str(), RESULT_IN);
        assert_eq!(pc.messages().len(), 1);
    }
}

/// The note of another result stays, and a task that is gone is not made
/// again. The log says so.
#[test]
fn recovery_does_not_replace_another_note() {
    let note = |unclear| {
        let mut note = result_note(unclear);
        note.transfer_id = value(OTHER);
        Some(note)
    };
    let said = format!("in result not noted computer=mac transfer={RESULT_IN} task={TASK_OUT}");
    for unclear in [false, true] {
        let entry = answered_task(State::Stored, note(unclear));
        let mut pc = lost(&entry);
        pc.recover().unwrap();
        assert_eq!(pc.task_entry(TASK_OUT).unwrap().1, entry);
        assert_eq!(pc.lines[0], said);
        assert!(pc.record(RESULT_IN).is_some() && pc.open().is_empty());
    }
    let mut pc = lost(&in_state(task_out(), State::Stored));
    fs::remove_file(pc.file_of(Folder::Sent, TASK_OUT)).unwrap();
    pc.recover().unwrap();
    assert!(pc.task_entry(TASK_OUT).is_none());
    assert_eq!(pc.lines[0], said);
    // One that turned out not to be there makes room.
    let mut pc = lost(&answered_task(State::Stored, note(true)));
    let mut record = finished(
        result_in_prepared(Target::Inbox),
        Outcome::Refused,
        Some(Code::NotStored),
    );
    record.transfer.transfer_id = value(OTHER);
    let path = pc.bridge.receipt(&value(OTHER));
    pc.bridge.write(&path, &record).unwrap();
    pc.recover().unwrap();
    let note = pc.note().unwrap();
    assert_eq!((note.transfer_id.as_str(), note.unclear), (RESULT_IN, true));
}

/// The owner at a terminal, who types the name of the computer.
struct Owner;

impl Terminal for Owner {
    fn is_there(&self) -> bool {
        true
    }

    fn show(&mut self, _: &str) -> io::Result<()> {
        Ok(())
    }

    fn read_line(&mut self) -> io::Result<String> {
        Ok("mac\n".to_owned())
    }
}

#[track_caller]
fn settled(pc: &Pc, id: &str, outcome: Settled) {
    pc.bridge
        .write(&pc.bridge.remotes(), &alias_list())
        .unwrap();
    settle(&pc.root, &mut Owner, "mac", id, outcome).unwrap();
}

/// Nobody knows whether the first result was there, until the owner says so.
#[test]
fn a_lost_result_holds_up_the_next_one_until_it_is_settled() {
    for outcome in [Settled::Stored, Settled::NotStored] {
        let mut pc = lost(&in_state(task_out(), State::Tried));
        let receipt = pc.ask(&second());
        is_held(&pc, OTHER, &receipt, Code::ResultUnclear, "before");
        assert_is(&pc.ask(&result()), Outcome::Unclear, Code::Crash);
        let (_, task) = pc.task_entry(TASK_OUT).unwrap();
        assert_eq!(task.state, State::Stored);
        assert!(pc.note().unwrap().unclear);

        settled(&pc, RESULT_IN, outcome);
        assert_eq!(pc.task_entry(TASK_OUT).unwrap().1, task);
        let third = answer(TASK_IN, TASK_OUT, |_| {});
        let receipt = pc.ask(&third);
        if outcome == Settled::Stored {
            is_held(&pc, TASK_IN, &receipt, Code::SecondResult, "after");
            assert!(pc.note().unwrap().unclear);
            continue;
        }
        assert_eq!(receipt.outcome, Outcome::Stored);
        let note = pc.note().unwrap();
        assert_eq!((note.transfer_id.as_str(), note.unclear), (TASK_IN, false));
        // The case of the first one is closed, whatever is asked for now.
        settled(&pc, RESULT_IN, outcome);
        assert_eq!(pc.note().unwrap(), note);
        let receipt = pc.ask(&answer(CONTROL_OUT, TASK_OUT, |_| {}));
        is_held(&pc, CONTROL_OUT, &receipt, Code::SecondResult, "a fourth");
    }
}

/// The owner has read it, and it is not taken again.
#[test]
fn a_held_result_that_was_dropped_stays_held_for_the_sender() {
    let mut pc = Pc::new();
    let receipt = pc.ask(&result());
    is_held(&pc, RESULT_IN, &receipt, Code::NoTask, "");
    settled(&pc, RESULT_IN, Settled::Drop);
    assert!(pc.messages().is_empty());
    assert_eq!(pc.ask(&result()), receipt);
    assert!(pc.messages().is_empty());
    pc.recover().unwrap();
}

/// The bridge cannot tell whether a held result is there, and the owner says
/// so once its file is good again.
#[test]
fn a_held_result_with_a_damaged_file_is_for_the_owner() {
    let mut pc = ended_after("receive.moved", Pc::new(), &result());
    let path = pc.file_of(Folder::Held, RESULT_IN);
    let good = fs::read(&path).unwrap();
    // Over the size that is read: nobody can tell, so nothing is decided.
    fs::write(&path, vec![b' '; 5 << 20]).unwrap();
    pc.fail(&result());
    assert_eq!(pc.open().len(), 1);
    fs::write(&path, "{").unwrap();
    pc.pass(5);
    assert_is(&pc.ask(&result()), Outcome::Unclear, Code::Crash);
    assert!(pc.note().is_none());
    fs::write(&path, good).unwrap();
    assert_is(&pc.ask(&result()), Outcome::Unclear, Code::Crash);
    settled(&pc, RESULT_IN, Settled::Held);
    let receipt = pc.ask(&result());
    is_held(&pc, RESULT_IN, &receipt, Code::NoTask, "");
}

/// Its file has the name of the transfer, so no other ID helps.
#[test]
fn a_file_in_the_way_of_a_held_result_stays() {
    let mut pc = Pc::new();
    let path = pc.file_of(Folder::Held, RESULT_IN);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, "{").unwrap();
    assert!(pc.fail(&result()).starts_with("move "));
    assert_eq!(fs::read(&path).unwrap(), b"{");
    fs::remove_file(&path).unwrap();
    let receipt = pc.ask(&result());
    is_held(&pc, RESULT_IN, &receipt, Code::NoTask, "");
}

/// Another result with the same transfer ID is no proof that this one is
/// there. Both texts stay, and nobody hears that the new one was held.
#[test]
fn another_held_result_with_the_same_transfer_id_stays_and_proves_nothing() {
    let changes: [fn(&mut Received); 3] = [
        |r| r.message.body = "An older answer.".to_owned(),
        |r| r.message.id = "20270102T000000Z-mac-admin-0000".to_owned(),
        |r| r.remote.registration = value(MAC_BUILDER),
    ];
    for change in changes {
        // The bridge ended before the move, so the recovery has to do it.
        let mut pc = ended_after("receive.prepared", Pc::new(), &result());
        let staged = pc.file_of(Folder::Staging, RESULT_IN);
        let new: Received = bridge::read(&staged).unwrap();
        let mut old = new.clone();
        change(&mut old);
        let path = pc.file_of(Folder::Held, RESULT_IN);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        pc.bridge.write(&path, &old).unwrap();
        let stays = |pc: &Pc, when: &str| {
            assert!(pc.record(RESULT_IN).is_none(), "{when}");
            assert_eq!(bridge::read::<Received>(&path).unwrap(), old, "{when}");
            assert_eq!(bridge::read::<Received>(&staged).unwrap(), new, "{when}");
        };
        for when in ["a retry", "another retry"] {
            assert!(pc.fail(&result()).starts_with("move "), "{when}");
            stays(&pc, when);
            pc.pass(5);
        }
        pc.restart();
        pc.recover().unwrap_err();
        stays(&pc, "a restart");
        fs::remove_file(&path).unwrap();
        pc.pass(5);
        let receipt = pc.ask(&result());
        let held = is_held(&pc, RESULT_IN, &receipt, Code::NoTask, "");
        assert_eq!(held, new);
    }
}

/// The PC with `RESULT_IN` that no recovery can finish, and the file that is
/// the reason.
fn stuck(case: &str) -> (Pc, PathBuf) {
    match case {
        "a file in its way" => {
            let pc = ended_after("receive.prepared", Pc::new(), &result());
            let path = pc.file_of(Folder::Held, RESULT_IN);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, "{").unwrap();
            (pc, path)
        }
        "a task that cannot be read" => {
            let pc = ended_after("receive.moved", with_task(State::Stored), &result());
            let path = pc.file_of(Folder::Sent, TASK_OUT);
            fs::write(&path, vec![b' '; 5 << 20]).unwrap();
            (pc, path)
        }
        _ => {
            let mut note = result_note(true);
            note.transfer_id = value(OTHER);
            let pc = lost(&answered_task(State::Stored, Some(note)));
            let path = pc.bridge.receipt(&value(OTHER));
            fs::write(&path, "{").unwrap();
            (pc, path)
        }
    }
}

/// Only what could answer the same task has to wait for it, and a query about
/// it.
#[test]
fn a_result_that_cannot_be_finished_stops_no_other_kind_of_message() {
    for (case, outcome) in [
        ("a file in its way", Outcome::Held),
        ("a task that cannot be read", Outcome::Stored),
        ("a damaged record of an unclear note", Outcome::Unclear),
    ] {
        let (mut pc, path) = stuck(case);
        let why = pc.fail(&result());
        for _ in 0..2 {
            let asks = [result(), second(), query(RESULT_IN, QueryKind::Message)];
            for frame in asks {
                assert_eq!(pc.fail(&frame), why, "{case}");
            }
            assert_eq!(pc.ask(&task()).outcome, Outcome::Stored, "{case}");
            let other = query(CONTROL_OUT, QueryKind::Message);
            assert_eq!(pc.ask(&other).outcome, Outcome::Unknown, "{case}");
            assert!(pc.record(RESULT_IN).is_none(), "{case}");
            assert!(!pc.open().is_empty(), "{case}");
            pc.restart();
        }
        {
            let (_lock, rules) = pc.receiver.rules().unwrap();
            pc.receiver.recover_all(&rules);
        }
        let log = fs::read_to_string(pc.bridge.log()).unwrap();
        assert!(log.contains("recovery failed computer=mac problem="));
        // The owner looks at it, and then the same result has its answer.
        match case {
            "a task that cannot be read" => put(&pc, &in_state(task_out(), State::Stored)),
            _ => fs::remove_file(&path).unwrap(),
        }
        assert_eq!(pc.ask(&result()).outcome, outcome, "{case}");
        assert!(pc.open().is_empty(), "{case}");
    }
}

/// Each try can hold both locks for a second, and every frame would bring one.
#[test]
fn a_result_that_cannot_be_finished_is_left_alone_for_a_moment() {
    for (passed, is_tried) in [(0, false), (4, false), (5, true), (-1, true)] {
        let (mut pc, path) = stuck("a file in its way");
        let why = pc.fail(&result());
        // From here on a try would work.
        fs::remove_file(&path).unwrap();
        pc.pass(passed);
        assert_eq!(pc.ask(&task()).outcome, Outcome::Stored);
        assert_eq!(pc.open().is_empty(), is_tried, "{passed}");
        if !is_tried {
            assert_eq!(pc.fail(&result()), why);
            // A new bridge knows nothing of the last try.
            pc.restart();
        }
        assert_eq!(pc.ask(&result()).outcome, Outcome::Held, "{passed}");
        assert!(pc.open().is_empty() && pc.receiver.open().is_empty());
    }
}

/// After that time nobody can tell whether the result was held before.
#[test]
fn a_held_result_that_waits_too_long_is_unclear() {
    let (mut pc, path) = stuck("a file in its way");
    pc.now = days_before(&pc, -13, 0).get();
    assert_is(&pc.ask(&result()), Outcome::Unclear, Code::Crash);
    assert!(pc.open().is_empty());
    assert_eq!(fs::read(&path).unwrap(), b"{");
}

/// As for a task: the digest covers the transfer ID of its task too.
#[test]
fn a_staged_result_that_was_changed_is_not_published() {
    let mut pc = lost(&in_state(task_out(), State::Tried));
    let mut staged = result_in();
    staged.message.body.push('!');
    let path = pc.file_of(Folder::Staging, RESULT_IN);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, file_bytes(&staged)).unwrap();
    assert_eq!(pc.ask(&result()).outcome, Outcome::Stored);
    assert_eq!(pc.only_message().1.message.body, result_in().message.body);
    has_answer(&mut pc, "after the retry");
}
