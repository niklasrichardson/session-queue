//! A result is sent as any message, but what its receiver has no room for is
//! about results only. The result of a task here comes in through the receiver.

use cq::bridge::fixtures::{RESULT_IN, RESULT_OUT, TASK_IN};

use super::*;

/// The Mac answers the task `id`. Gives what the PC makes of it.
#[track_caller]
pub fn arrive(pc: &Pc, id: &str) -> Outcome {
    let received = cq::bridge::fixtures::result_in();
    let mut message = received.message;
    message.id = received.remote.original_id;
    message.from = received.remote.from;
    message.created = received.remote.created.into();
    let to = message.to.clone();
    let task = Some(value(id));
    let message = Message::new(value(RESULT_IN), &message, &to, task, pc.now.into());
    let caller = pc.caller("mac");
    let request = Request {
        caller: &caller,
        frame: &Frame::Message(message.unwrap()),
        bytes: 500,
        check_live: &|| Ok(()),
    };
    let receipt = pc.receiver.take(&request, &|| pc.now, &mut Vec::new());
    receipt.unwrap().outcome
}

/// A new result like `RESULT_OUT`, queued `n` seconds after that.
fn result(n: u32) -> Entry {
    let mut result = result_out();
    result.transfer_id = value(&id(n));
    result.queued_at = in_seconds(result.queued_at.get(), n.into());
    change(&mut result, |m| {
        m.id = format!("20261231T101500Z-queue-admin-{n:04x}");
        m.subject = format!("Re: {n}");
    });
    result
}

/// The Mac has sent the task that `RESULT_OUT` answers.
fn mac_with_task() -> (Mac, PathBuf) {
    let mac = Mac::new();
    let rules = mac.setup.read_accepted();
    let mut task = in_state(task_out(), State::Tried);
    task.transfer_id = value(TASK_IN);
    task.computer = value("pc");
    let session = &rules.sessions["pc-queue-admin"];
    task.registration = session.registration.clone().unwrap();
    change(&mut task, |m| {
        m.id = "20261231T101500Z-admin-52c1".to_owned();
        m.from = "admin".to_owned();
        m.to = "pc-queue-admin".to_owned();
    });
    let bridge = mac.setup.bridge();
    let path = |folder| bridge.transfer(folder, &task.computer, &task.transfer_id);
    bridge.write(&path(Folder::Outbox), &task).unwrap();
    let sent = path(Folder::Sent);
    (mac, sent)
}

#[test]
fn a_result_arrives_as_the_answer_to_its_task() {
    let (pc, (mac, task)) = (Pc::new(), mac_with_task());
    pc.put(&result_out());
    pc.look();
    assert_eq!(pc.deliver(&mac).unwrap().outcome, Outcome::Stored);
    pc.is(RESULT_OUT, State::Stored, None);
    assert_eq!(mac.subjects(), ["Re: Run the tests"]);
    let message = mac.has().remove(0).message;
    assert_eq!(message.kind, MsgType::Result);
    assert_eq!(
        message.reply_to.as_deref(),
        Some("20261231T101500Z-admin-52c1")
    );
    let task = bridge::read::<Entry>(&task).unwrap();
    assert_eq!(task.state, State::Stored);
    assert!(pc.notices().is_empty());
}

/// The PC ends before or after the Mac has the result.
#[test]
fn a_bridge_that_ends_while_it_sends_a_result_delivers_it_once() {
    for step in ["send.tried", "send.answered", "send.moved"] {
        let (mut pc, (mac, _)) = (Pc::new(), mac_with_task());
        pc.put(&result_out());
        let disk = Disk::watch();
        // The steps of the Mac have names of their own, but for the last.
        let request = match step {
            "send.tried" => disk.crash_after(step, || pc.next()).flatten(),
            _ => pc.next(),
        };
        if let Some(request) = request {
            let receipt = mac.take(&request, pc.now);
            let ended = disk.crash_after(step, || pc.answer(&request, &receipt));
            assert!(ended.is_none(), "{step}");
        }
        disk.power_cut();
        pc.restart();
        pc.look();
        let mut round = rounds();
        while pc.deliver(&mac).is_some() {
            round();
        }
        pc.look();
        pc.is(RESULT_OUT, State::Stored, None);
        assert_eq!(mac.subjects(), ["Re: Run the tests"], "{step}");
    }
}

/// The rule for the task is not enough, and the answer is not lost.
#[test]
fn a_result_waits_here_for_its_rule() {
    let (pc, (mac, _)) = (Pc::new(), mac_with_task());
    pc.put(&result_out());
    let types = "\"task\", \"info\"";
    let with = ALLOWED.replace("\"result\"", "\"info\", \"result\"");
    let without = ALLOWED.replace("\"task\", \"result\"", types);
    pc.accept(&with, &without);
    assert!(pc.look().is_empty() && pc.next().is_none());
    pc.is(RESULT_OUT, State::Waiting, Some(Code::NoRule));
    pc.accept(&with, &with);
    assert_eq!(pc.look().len(), 1);
    assert_eq!(pc.deliver(&mac).unwrap().outcome, Outcome::Stored);
}

/// What the Mac cannot place is in its `held/`, and the session here hears so.
#[test]
fn a_result_without_a_task_is_held_and_the_session_hears_it() {
    let (pc, mac) = (Pc::new(), Mac::new());
    pc.put(&result_out());
    assert_eq!(pc.deliver(&mac).unwrap().outcome, Outcome::Held);
    pc.look();
    pc.is(RESULT_OUT, State::Held, Some(Code::NoTask));
    assert!(mac.has().is_empty());
    let [notice] = &pc.notices()[..] else {
        panic!("{:?}", pc.notices())
    };
    assert!(notice.body.contains("no-task"), "{}", notice.body);
}

/// Only that result waits: also after a restart, and when another code has
/// taken the place of this one.
#[test]
fn a_full_store_for_held_results_stops_no_other_message() {
    type Then = fn(&mut Pc);
    let cases: [(&str, Then); 3] = [
        ("at once", |_| {}),
        ("after a restart", Pc::restart),
        ("without a rule, and a restart", |pc| {
            pc.forbid();
            let with = ALLOWED.replace("\"result\"", "\"info\", \"result\"");
            pc.accept(&with, &with.replace(", \"result\"", ""));
            pc.look();
            pc.is(&id(1), State::Waiting, Some(Code::NoRule));
            pc.accept(&with, &with);
            pc.restart();
        }),
    ];
    for (name, then) in cases {
        let (mut pc, mac) = (Pc::new(), Mac::new());
        pc.put(&result(1));
        let request = pc.next().unwrap();
        let later = a_receipt(&id(1), Outcome::Later, Some(Code::StorageFull));
        let wait = i64::from(later.retry_after.unwrap()) + MARGIN;
        pc.answer(&request, &later);
        pc.put(&entry(2));
        pc.put(&result(3));
        then(&mut pc);
        assert_eq!(pc.look().len(), 1, "{name}");
        for n in [2, 3] {
            let receipt = pc.deliver(&mac).unwrap();
            assert_eq!(receipt.transfer_id.as_str(), id(n), "{name}");
        }
        pc.after(wait - 1);
        pc.look();
        assert!(pc.next().is_none(), "{name}");
        pc.after(1);
        assert_eq!(pc.look().len(), 1, "{name}");
        assert_eq!(pc.next_id(), Some(id(1)), "{name}");
    }
}

/// No room for a task, or a limit for a result, is about every message.
#[test]
fn every_other_wait_counts_for_all() {
    for (first, code) in [
        (entry(1), Code::StorageFull),
        (result(1), Code::Limit),
        (result(1), Code::Paused),
    ] {
        for is_new_bridge in [false, true] {
            let mut pc = Pc::new();
            pc.put(&first);
            pc.put(&entry(2));
            let request = pc.next().unwrap();
            pc.answer(&request, &a_receipt(&id(1), Outcome::Later, Some(code)));
            if is_new_bridge {
                pc.restart();
            }
            assert!(pc.look().is_empty() && pc.next().is_none(), "{code:?}");
        }
    }
}

/// A result that is put off each time does not stand in front of the others.
#[test]
fn a_result_that_had_to_wait_goes_behind_the_others() {
    let (mut pc, mac) = (Pc::new(), Mac::new());
    pc.put(&result(1));
    let later = a_receipt(&id(1), Outcome::Later, Some(Code::Paused));
    let wait = i64::from(later.retry_after.unwrap()) + MARGIN;
    for n in 2..5 {
        let request = pc.next().unwrap();
        assert_eq!(id_of(&request).as_str(), id(1));
        pc.answer(&request, &later);
        pc.put(&entry(n));
        pc.after(wait);
        pc.look();
        let request = pc.next().unwrap();
        assert_eq!(id_of(&request).as_str(), id(n));
        pc.answer(&request, &mac.take(&request, pc.now));
    }
}

/// It goes behind them, so new messages without end could stop it for ever.
#[test]
fn a_result_that_had_to_wait_has_its_turn() {
    let (mut pc, (mac, _)) = (Pc::new(), mac_with_task());
    pc.put(&result_out());
    let request = pc.next().unwrap();
    pc.answer(
        &request,
        &a_receipt(RESULT_OUT, Outcome::Later, Some(Code::Paused)),
    );
    pc.after(DAY / 24);
    for n in 1..=2 * TURN_AFTER {
        pc.after(5);
        pc.put(&entry(n));
        pc.look();
        let receipt = pc.deliver(&mac).unwrap();
        assert_eq!(receipt.outcome, Outcome::Stored);
        if receipt.transfer_id.as_str() == RESULT_OUT {
            assert!(n > 1 && n <= TURN_AFTER + 1, "{n}");
            return;
        }
    }
    panic!("it never had its turn");
}

/// The session was faster than the receipt for its task.
#[test]
fn the_receipt_for_a_task_comes_after_its_result() {
    let (pc, mac) = (Pc::new(), Mac::new());
    pc.put(&task_out());
    let request = pc.next().unwrap();
    let receipt = mac.take(&request, pc.now);
    assert_eq!(arrive(&pc, TASK_OUT), Outcome::Stored);
    let after = pc.entry(TASK_OUT);
    assert_eq!((after.state, after.tries), (State::Stored, 1));
    let late = format!("out receipt late computer=mac transfer={TASK_OUT} outcome=stored");
    assert_eq!(pc.answer(&request, &receipt), [late]);
    assert_eq!(pc.entry(TASK_OUT), after);
    // The line did not know that it was moved.
    assert!(pc.look().is_empty() && pc.next().is_none());
    assert!(pc.notices().is_empty());
}
