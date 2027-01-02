//! What the network part asks of the queue part, and when.

use std::any::Any;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use cq::bridge::receipt::{Outcome, Receipt};
use cq::bridge::values::ComputerName;
use cq::timefmt;

use super::setup::{LONG, Node, access, name, patient, peer, times, until};
use crate::net::fixtures::Side;
use crate::net::session::End;
use crate::net::{Caller, Queue, Refusal, Request, Times, hello, locked};
use crate::wire::stream::Deadline;
use crate::wire::{CloseReason, Frame, Purpose, Query, QueryKind};

#[derive(Default)]
struct Asked {
    /// A lock waits while this is set.
    locks_wait: AtomicBool,
    locks_fail: AtomicBool,
    answers_wait: AtomicBool,
    waiting: AtomicUsize,
    held: AtomicUsize,
    callers: Mutex<Vec<(Caller, usize)>>,
    /// What the live checks gave that failed.
    ends: Mutex<Vec<End>>,
}

#[derive(Clone, Default)]
struct Queues(Arc<Asked>);

/// Counts as held until it is dropped.
struct Held(Arc<Asked>);

impl Drop for Held {
    fn drop(&mut self) {
        self.0.held.fetch_sub(1, SeqCst);
    }
}

impl Queues {
    fn wait(&self, waits: &AtomicBool) {
        self.0.waiting.fetch_add(1, SeqCst);
        until(|| !waits.load(SeqCst));
        self.0.waiting.fetch_sub(1, SeqCst);
    }
}

impl Queue for Queues {
    fn lock(&self, computer: &ComputerName, _until: Instant) -> Result<Box<dyn Any>, End> {
        assert_eq!(*computer, name("mac"));
        self.wait(&self.0.locks_wait);
        if self.0.locks_fail.load(SeqCst) {
            return Err(End::Failed);
        }
        self.0.held.fetch_add(1, SeqCst);
        Ok(Box::new(Held(self.0.clone())))
    }

    fn answer(&self, request: &Request) -> Result<Receipt, End> {
        let Frame::Query(query) = request.frame else {
            panic!("{:?}", request.frame.kind());
        };
        let caller = (request.caller.clone(), request.bytes);
        locked(&self.0.callers).push(caller);
        self.wait(&self.0.answers_wait);
        (request.check_live)().inspect_err(|end| locked(&self.0.ends).push(*end))?;
        Ok(Receipt {
            transfer_id: query.transfer_id.clone(),
            outcome: Outcome::Unknown,
            code: None,
            digest: None,
            local_id: None,
            stored_at: None,
            retry_after: None,
        })
    }
}

fn for_mac() -> (Node, Side, Queues) {
    let (queues, mac) = (Queues::default(), Side::new());
    let pc = Node::with_queue(times(), queues.clone());
    pc.apply(access(&[("mac", peer(&mac, 1))]));
    (pc, mac, queues)
}

fn query(id: &str) -> Frame {
    Frame::Query(Query {
        transfer_id: id.repeat(32).try_into().unwrap(),
        kind: QueryKind::Message,
        queued_at: timefmt::now().into(),
    })
}

#[track_caller]
fn is_answer_to(answer: Option<Frame>, id: &str) {
    match answer {
        Some(Frame::Receipt(r)) => assert_eq!(r.transfer_id.as_str(), id.repeat(32)),
        other => panic!("{other:?}"),
    }
}

#[test]
fn the_receipt_of_the_queue_is_the_answer() {
    let (pc, mac, queues) = for_mac();
    let mut peer = pc.hostile(&mac).logged_in(Purpose::Queue);
    for id in ["a", "b"] {
        peer.send(&query(id));
        is_answer_to(peer.next(), id);
    }
    peer.is_alive();
    let callers = locked(&queues.0.callers);
    assert_eq!(callers.len(), 2);
    let (caller, bytes) = &callers[0];
    assert_eq!(caller.computer, name("mac"));
    assert_eq!(caller.fingerprint, mac.pin());
    assert_eq!(caller.address, peer.tls.sock.local_addr().unwrap());
    let encoded = query("a").encode().unwrap();
    assert_eq!(format!("{encoded:?}"), format!("Encoded({bytes} bytes)"));
}

/// Section 5.4: so no step for the connection before it is half done.
#[test]
fn a_connection_becomes_the_live_one_under_the_lock_of_the_computer() {
    let (pc, mac, queues) = for_mac();
    let mut old = pc.hostile(&mac).logged_in(Purpose::Queue);
    queues.0.locks_wait.store(true, SeqCst);
    std::thread::scope(|scope| {
        let new = scope.spawn(|| pc.hostile(&mac).logged_in(Purpose::Queue));
        until(|| queues.0.waiting.load(SeqCst) == 1);
        // A test connection needs no lock.
        assert!(pc.call(&mac, Purpose::Test).is_ok());
        old.is_alive();
        assert!(!new.is_finished());
        queues.0.locks_wait.store(false, SeqCst);
        new.join().unwrap().is_alive();
    });
    assert_eq!(old.close_reason(), Some(CloseReason::Replaced));
    // The answer came after the lock.
    assert_eq!(queues.0.held.load(SeqCst), 0);
}

/// The lock came after the time for the login. The good connection stays.
#[test]
fn a_login_that_got_the_lock_too_late_replaces_nothing() {
    let (pc, mut old, mut new, before) = patient(|login| {
        let (queues, mac) = (Queues::default(), Side::new());
        let pc = Node::with_queue(Times { login, ..times() }, queues.clone());
        pc.apply(access(&[("mac", peer(&mac, 1))]));
        let old = pc.hostile(&mac).logged_in_time(Purpose::Queue)?;
        let before = pc.contacts("mac").last_hello;
        queues.0.locks_wait.store(true, SeqCst);
        let mut new = pc.hostile(&mac);
        let encoded = Frame::Hello(hello(Purpose::Queue)).encode().unwrap();
        // The lock or the refusal says whether it has arrived in time.
        let _ = encoded.write_to(&mut new.tls, &Deadline::after(LONG));
        let has_waiting = || queues.0.waiting.load(SeqCst) == 1;
        until(|| has_waiting() || !pc.notes.refusals().is_empty());
        if !has_waiting() {
            return None;
        }
        std::thread::sleep(login);
        queues.0.locks_wait.store(false, SeqCst);
        Some((pc, old, new, before))
    });
    assert_eq!(new.close_reason(), Some(CloseReason::Slow));
    let slow = Refusal::Login(Some(name("mac")), End::Ours(CloseReason::Slow));
    assert_eq!(pc.notes.refusal(), slow);
    old.is_alive();
    assert!(pc.contacts("mac").has_incoming);
    assert_eq!(pc.contacts("mac").last_hello, before);
}

/// What failed is in the log of this side only.
#[test]
fn a_login_without_the_lock_of_the_computer_gets_no_answer() {
    let (pc, mac, queues) = for_mac();
    let mut old = pc.hostile(&mac).logged_in(Purpose::Queue);
    queues.0.locks_fail.store(true, SeqCst);
    let mut new = pc.hostile(&mac);
    new.send(&Frame::Hello(hello(Purpose::Queue)));
    assert_eq!(new.next(), None);
    let login = Refusal::Login(Some(name("mac")), End::Failed);
    assert_eq!(pc.notes.refusal(), login);
    old.is_alive();
    assert!(pc.call(&mac, Purpose::Test).is_ok());

    queues.0.locks_fail.store(false, SeqCst);
    pc.hostile(&mac).logged_in(Purpose::Queue).is_alive();
    assert_eq!(old.close_reason(), Some(CloseReason::Replaced));
}

/// The queue part asks again once it has its locks.
#[test]
fn a_request_of_a_replaced_connection_gets_no_answer() {
    let (pc, mac, queues) = for_mac();
    let mut old = pc.hostile(&mac).logged_in(Purpose::Queue);
    queues.0.answers_wait.store(true, SeqCst);
    old.send(&query("a"));
    until(|| queues.0.waiting.load(SeqCst) == 1);
    pc.hostile(&mac).logged_in(Purpose::Queue).is_alive();
    queues.0.answers_wait.store(false, SeqCst);
    assert_eq!(old.close_reason(), Some(CloseReason::Replaced));
    let replaced = End::Ours(CloseReason::Replaced);
    assert_eq!(*locked(&queues.0.ends), [replaced]);
}
