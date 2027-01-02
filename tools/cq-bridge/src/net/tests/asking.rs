//! The requests on a connection that this side has dialled.

use std::any::Any;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use cq::bridge::fixtures::{QUEUED, task_out, value};
use cq::bridge::outgoing::Content;
use cq::bridge::receipt::{Code, Outcome, Receipt};
use cq::bridge::values::ComputerName;
use cq::message::MAX_BODY_BYTES;
use socket2::SockRef;

use super::dialling::{Trap, next, send};
use super::setup::{LONG, ms, name, times, until};
use crate::net::session::End;
use crate::net::{Caller, Failure, Queue, Request, Times, locked};
use crate::wire::stream::Deadline;
use crate::wire::{CloseReason, Frame, Kind, Message};

#[derive(Default)]
struct Asks {
    ready: Mutex<VecDeque<Frame>>,
    /// Who answered, what, and when.
    receipts: Mutex<Vec<(Caller, Frame, Receipt, Instant)>>,
    is_locked: AtomicBool,
    fails: AtomicBool,
}

/// A queue part with requests to send. One without an answer stays ready.
#[derive(Clone, Default)]
struct Asker(Arc<Asks>);

impl Queue for Asker {
    fn lock(&self, computer: &ComputerName, _until: Instant) -> Result<Box<dyn Any>, End> {
        assert_eq!(*computer, name("mac"));
        until(|| !self.0.is_locked.load(SeqCst));
        if self.0.fails.load(SeqCst) {
            return Err(End::Failed);
        }
        Ok(Box::new(()))
    }

    fn answer(&self, _request: &Request) -> Result<Receipt, End> {
        Err(End::Failed)
    }

    fn next(
        &self,
        _to: &Caller,
        check_live: &dyn Fn() -> Result<(), End>,
    ) -> Result<Option<Frame>, End> {
        check_live()?;
        Ok(locked(&self.0.ready).front().cloned())
    }

    fn take_receipt(&self, to: &Caller, request: &Frame, receipt: &Receipt) -> Result<(), End> {
        let asked = locked(&self.0.ready).pop_front();
        assert_eq!(asked.as_ref(), Some(request));
        let all = (to.clone(), request.clone(), receipt.clone(), Instant::now());
        locked(&self.0.receipts).push(all);
        Ok(())
    }
}

impl Asker {
    fn add(&self, id: &str) -> Frame {
        let frame = message(id, "a body");
        locked(&self.0.ready).push_back(frame.clone());
        frame
    }

    fn receipts(&self) -> usize {
        locked(&self.0.receipts).len()
    }
}

fn message(id: &str, body: &str) -> Frame {
    let Content::Message { mut message, .. } = task_out().content else {
        unreachable!()
    };
    message.body = body.to_owned();
    let message = Message::new(
        value(&id.repeat(32)),
        &message,
        "admin",
        None,
        value(QUEUED),
    );
    Frame::Message(message.unwrap())
}

fn later(id: &str) -> Receipt {
    Receipt {
        transfer_id: value(&id.repeat(32)),
        outcome: Outcome::Later,
        code: Some(Code::Limit),
        digest: None,
        local_id: None,
        stored_at: None,
        retry_after: Some(60),
    }
}

/// A `pc` that dials the test with these requests.
fn asking(times: Times, ids: &[&str]) -> (Trap, Asker) {
    let asker = Asker::default();
    for id in ids {
        asker.add(id);
    }
    (Trap::with_queue(times, asker.clone()), asker)
}

#[test]
fn what_is_ready_goes_out_one_after_the_other() {
    let (trap, asker) = asking(times(), &["a", "b"]);
    let mut mac = trap.open();
    for id in ["a", "b"] {
        assert_eq!(next(&mut mac), message(id, "a body"));
        // The next one waits for this answer.
        assert_eq!(asker.receipts(), usize::from(id == "b"));
        send(&mut mac, &Frame::Receipt(later(id)));
    }
    until(|| asker.receipts() == 2);
    let (caller, request, receipt, _) = locked(&asker.0.receipts)[0].clone();
    assert_eq!(caller.computer, name("mac"));
    assert_eq!(caller.fingerprint, trap.mac.pin());
    assert_eq!(caller.address, trap.listener.local_addr().unwrap());
    assert_eq!((request, receipt), (message("a", "a body"), later("a")));

    // The same connection has what comes later, whoever says so.
    for (id, is_new) in [("c", true), ("d", false)] {
        asker.add(id);
        let mac_name = name("mac");
        if is_new {
            trap.pc.network.wake(&mac_name);
        } else {
            trap.pc.network.want(&mac_name);
        }
        assert_eq!(next(&mut mac), message(id, "a body"));
        send(&mut mac, &Frame::Receipt(later(id)));
    }
    until(|| asker.receipts() == 4);
    assert!(trap.pc.notes.ends().is_empty());
}

/// Nobody could tell a late answer from that to the next request. The wait
/// before the next dial grows, as if there had been no connection.
#[test]
fn a_request_without_an_answer_ends_the_connection() {
    let short = Times {
        receipt: ms(100),
        after_failure: [ms(10), LONG, LONG, LONG],
        ..times()
    };
    let (trap, asker) = asking(short, &["a"]);
    // The queue part says each second that the entry still waits.
    let want = || trap.pc.network.want(&name("mac"));
    for n in 1..=2 {
        let mut mac = trap.open();
        assert_eq!(next(&mut mac), message("a", "a body"));
        assert_eq!(next(&mut mac), Frame::Close(CloseReason::Slow));
        until(|| trap.pc.notes.ends().len() == n);
        want();
    }
    assert_eq!(trap.pc.notes.end(), End::Ours(CloseReason::Slow));
    assert_eq!(asker.receipts(), 0);
    // The second wait is longer, although there was a connection.
    trap.stays_quiet();
}

#[test]
fn an_answer_makes_the_next_wait_short_again() {
    let short = Times {
        after_failure: [ms(10), LONG, LONG, LONG],
        ..times()
    };
    let (trap, asker) = asking(short, &["a"]);
    let start = Instant::now();
    for (n, id) in ["a", "b", "c"].into_iter().enumerate() {
        if n > 0 {
            asker.add(id);
            // `wake` would make any wait shorter.
            trap.pc.network.want(&name("mac"));
        }
        let mut mac = trap.open();
        assert_eq!(next(&mut mac), message(id, "a body"));
        send(&mut mac, &Frame::Receipt(later(id)));
        until(|| asker.receipts() == n + 1);
        send(&mut mac, &Frame::Close(CloseReason::Stopping));
        until(|| trap.pc.notes.ends().len() == n + 1);
    }
    assert!(start.elapsed() < LONG, "{:?}", start.elapsed());
}

/// The last request has no answer, but the one before it had. So the other
/// side works, for example after a start in between. The wait grows only when
/// the same request fails again, whatever is answered before it.
#[test]
fn a_request_that_fails_again_makes_the_wait_longer() {
    let short = Times {
        after_failure: [ms(10), LONG, LONG, LONG],
        ..times()
    };
    let (trap, asker) = asking(short, &["a", "b", "c", "d"]);
    let start = Instant::now();
    for (n, answers) in [&["a", "b"][..], &["c"], &["e"]].into_iter().enumerate() {
        if answers == ["e"] {
            locked(&asker.0.ready).push_front(message("e", "a body"));
        }
        let mut mac = trap.open();
        let before = asker.receipts();
        for id in answers {
            assert_eq!(next(&mut mac), message(id, "a body"));
            send(&mut mac, &Frame::Receipt(later(id)));
        }
        next(&mut mac);
        send(&mut mac, &Frame::Close(CloseReason::Stopping));
        until(|| trap.pc.notes.ends().len() == n + 1);
        assert_eq!(asker.receipts(), before + answers.len());
        trap.pc.network.want(&name("mac"));
    }
    assert!(start.elapsed() < LONG, "{:?}", start.elapsed());
    trap.stays_quiet();
}

/// Something else than the answer, and the last words of the other side.
#[test]
fn what_comes_instead_of_an_answer_ends_it() {
    for (frame, reason) in [
        (Frame::Pong, CloseReason::BadOrder),
        (Frame::Close(CloseReason::Stopping), CloseReason::Stopping),
    ] {
        let (trap, asker) = asking(times(), &["a"]);
        let mut mac = trap.open();
        next(&mut mac);
        send(&mut mac, &frame);
        assert_eq!(trap.pc.notes.end().reason(), Some(reason));
        assert_eq!(asker.receipts(), 0);
    }
}

/// Section 5.4: 5 minutes after the last exchange, and not after the login.
#[test]
fn an_exchange_keeps_the_connection() {
    let quick = Times {
        idle: ms(400),
        ..times()
    };
    let (trap, asker) = asking(quick, &["a"]);
    let mut mac = trap.open();
    next(&mut mac);
    std::thread::sleep(ms(300));
    send(&mut mac, &Frame::Receipt(later("a")));
    assert_eq!(next(&mut mac), Frame::Close(CloseReason::Idle));
    let (.., at) = locked(&asker.0.receipts)[0].clone();
    assert!(at.elapsed() >= ms(400), "{:?}", at.elapsed());
}

#[test]
fn a_dialled_connection_becomes_the_live_one_under_the_lock_of_the_computer() {
    let (trap, asker) = asking(times(), &[]);
    asker.0.is_locked.store(true, SeqCst);
    asker.add("a");
    let mut mac = trap.open();
    std::thread::sleep(ms(50));
    assert!(!trap.pc.contacts("mac").has_outgoing);
    asker.0.is_locked.store(false, SeqCst);
    assert_eq!(next(&mut mac), message("a", "a body"));
    assert!(trap.pc.contacts("mac").has_outgoing);

    let (trap, asker) = asking(times(), &["a"]);
    asker.0.fails.store(true, SeqCst);
    let mut mac = trap.open();
    let (tls, reader) = &mut mac;
    let last = reader.read(tls, &Kind::ALL, &Deadline::after(LONG));
    assert!(last.is_err(), "{last:?}");
    assert_eq!(trap.pc.notes.failure(), Failure::Login(End::Failed));
}

/// The other side takes nothing more, and has said why. Else a computer that
/// is removed there would be dialled every few seconds.
#[test]
fn the_reason_of_the_other_side_is_read_after_a_write_that_was_given_up() {
    let short = Times {
        frame: ms(1000),
        ..times()
    };
    let (trap, asker) = asking(short, &[]);
    SockRef::from(&trap.listener)
        .set_recv_buffer_size(4096)
        .unwrap();
    let mut mac = trap.open();
    until(|| trap.pc.contacts("mac").has_outgoing);
    // Each of these bytes takes six in the frame.
    let large = message("a", &"\u{1}".repeat(MAX_BODY_BYTES));
    locked(&asker.0.ready).extend([large.clone()]);
    trap.pc.network.wake(&name("mac"));
    std::thread::sleep(ms(100));
    send(&mut mac, &Frame::Close(CloseReason::Removed));
    assert_eq!(trap.pc.notes.end(), End::Theirs(CloseReason::Removed));
    assert_eq!(asker.receipts(), 0);
    trap.stays_quiet();
}
