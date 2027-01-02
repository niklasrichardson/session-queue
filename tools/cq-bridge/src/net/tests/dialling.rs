//! Dialling, and the life of a connection on the side that dials
//! (`docs/BRIDGE.md`, sections 5.4 and 5.5).

use std::net::{TcpListener, TcpStream};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use rustls::{ServerConfig, ServerConnection, StreamOwned};

use super::setup::*;
use crate::net::dial::{Target, call};
use crate::net::fixtures::{CLASSIC, Side};
use crate::net::session::End;
use crate::net::socket::Ending;
use crate::net::tls::{self, Problem};
use crate::net::{Direction, Event, Failure, Queue, State, Times, hello, test_call, test_listen};
use crate::values::Fingerprint;
use crate::wire::stream::{Deadline, Reader};
use crate::wire::{CloseReason, Frame, Hello, Kind, Purpose};

/// Two computers that know each other, both with a running network part.
fn two(pc_times: Times, mac_times: Times) -> (Node, Node) {
    let (pc, mac) = (Node::new(pc_times), Node::new(mac_times));
    pc.apply(access(&[("mac", peer(&mac.side, 1))]));
    mac.apply(access(&[("pc", peer(&pc.side, pc.at().port()))]));
    pc.apply(access(&[("mac", peer(&mac.side, mac.at().port()))]));
    (pc, mac)
}

#[test]
fn each_direction_has_its_own_connection() {
    let (pc, mac) = two(times(), times());
    thread::sleep(ms(30));
    assert!(pc.notes.ends().is_empty() && !mac.contacts("pc").has_incoming);
    pc.network.wake(&name("mac"));
    until(|| pc.contacts("mac").has_outgoing && mac.contacts("pc").has_incoming);
    assert!(!pc.contacts("mac").has_incoming && !mac.contacts("pc").has_outgoing);
    mac.network.wake(&name("pc"));
    until(|| mac.contacts("pc").has_outgoing && pc.contacts("mac").has_incoming);
    assert!(pc.contacts("mac").has_outgoing);
    let dialled = pc.contacts("mac").last_dial.unwrap();
    assert_eq!(dialled.failure, None);
    assert_eq!(dialled.address, Some(address("127.0.0.1")));

    mac.network.stop();
    until(|| pc.notes.ends().len() == 2);
    for (about, end) in pc.notes.ends() {
        let other_way = match about.direction {
            Direction::In => Direction::Out,
            Direction::Out => Direction::In,
        };
        assert_eq!(end, End::Theirs(CloseReason::Stopping));
        let ends = mac.notes.ends();
        assert!(ends.iter().any(|(a, _)| a.direction == other_way));
    }
}

/// Section 2.7, on the side that has dialled.
#[test]
fn a_removed_computer_loses_the_connection_to_it() {
    let (pc, mac) = two(times(), times());
    pc.network.wake(&name("mac"));
    until(|| mac.contacts("pc").has_incoming && pc.contacts("mac").has_outgoing);
    pc.apply(access(&[]));
    assert_eq!(mac.notes.end(), End::Theirs(CloseReason::Removed));
    assert_eq!(pc.notes.end(), End::Ours(CloseReason::Removed));
    // Only the keeper is left.
    until(|| pc.network.0.state().threads == 1);
}

#[test]
fn a_new_port_of_the_other_side_ends_the_connection_to_the_old_one() {
    let (pc, mac) = two(times(), times());
    pc.network.wake(&name("mac"));
    until(|| pc.contacts("mac").has_outgoing);
    pc.apply(access(&[("mac", peer(&mac.side, 1))]));
    assert_eq!(pc.notes.end(), End::Ours(CloseReason::Address));
}

#[test]
fn an_open_connection_has_pings_and_ends_when_it_is_idle() {
    let quick = Times {
        ping: ms(20),
        idle: ms(300),
        ..times()
    };
    // Only the dialler closes it.
    let listener = Times {
        idle: LONG,
        ..times()
    };
    let (pc, mac) = two(quick, listener);
    let start = Instant::now();
    pc.network.wake(&name("mac"));
    assert_eq!(pc.notes.end(), End::Ours(CloseReason::Idle));
    assert!(start.elapsed() >= ms(300));
    assert_eq!(mac.notes.end(), End::Theirs(CloseReason::Idle));
    // Nothing waits, so it stays closed.
    thread::sleep(ms(50));
    assert!(!pc.contacts("mac").has_outgoing);
    assert_eq!(pc.notes.ends().len(), 1);
}

/// A listener of the test, and a `pc` that dials it as `mac`.
pub struct Trap {
    pub pc: Node,
    pub mac: Side,
    pub listener: TcpListener,
}

pub type Accepted = (StreamOwned<ServerConnection, TcpStream>, Reader);

impl Trap {
    fn new(times: Times) -> Self {
        Self::with_queue(times, Nothing)
    }

    pub fn with_queue(times: Times, queue: impl Queue) -> Self {
        let (pc, mac) = (Node::with_queue(times, queue), Side::new());
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        pc.apply(access(&[("mac", peer(&mac, port))]));
        pc.network.wake(&name("mac"));
        Self { pc, mac, listener }
    }

    fn config(&self) -> ServerConfig {
        tls::listener(&self.mac.identity(), self.pc.side.pinned()).unwrap()
    }

    fn tcp(&self) -> TcpStream {
        let (tcp, _) = self.listener.accept().unwrap();
        tcp.set_read_timeout(Some(LONG)).unwrap();
        tcp
    }

    /// Nobody dials it any more.
    #[track_caller]
    pub fn stays_quiet(&self) {
        self.listener.set_nonblocking(true).unwrap();
        thread::sleep(ms(100));
        assert!(self.listener.accept().is_err());
        self.listener.set_nonblocking(false).unwrap();
    }

    /// Take a connection and its `hello`.
    #[track_caller]
    pub fn accept(&self) -> Accepted {
        self.greeted().unwrap()
    }

    /// The same, or `None` when there is no `hello`.
    fn greeted(&self) -> Option<Accepted> {
        let tls = ServerConnection::new(Arc::new(self.config())).unwrap();
        let (mut tls, mut reader) = (StreamOwned::new(tls, self.tcp()), Reader::new());
        match reader.read(&mut tls, &Kind::ALL, &Deadline::after(LONG)) {
            Ok(Frame::Hello(theirs)) if theirs.purpose == Purpose::Queue => Some((tls, reader)),
            Ok(other) => panic!("{other:?}"),
            Err(_) => None,
        }
    }

    /// The same, and answer it.
    pub fn open(&self) -> Accepted {
        let mut accepted = self.accept();
        send(&mut accepted, &Frame::Hello(hello(Purpose::Queue)));
        accepted
    }
}

pub fn send((tls, _): &mut Accepted, frame: &Frame) {
    let deadline = Deadline::after(LONG);
    frame.encode().unwrap().write_to(tls, &deadline).unwrap();
}

#[track_caller]
pub fn next((tls, reader): &mut Accepted) -> Frame {
    let deadline = Deadline::after(LONG);
    reader.read(tls, &Kind::ALL, &deadline).unwrap()
}

#[test]
fn a_listener_with_another_certificate_is_not_trusted() {
    let mut trap = Trap::new(times());
    let imposter = Side::new();
    trap.mac = imposter;
    let tls = ServerConnection::new(Arc::new(trap.config())).unwrap();
    let mut tls = StreamOwned::new(tls, trap.tcp());
    assert!(tls.conn.complete_io(&mut tls.sock).is_err());
    // It never saw who was calling.
    assert!(tls.conn.peer_certificates().is_none());
    let unknown = Problem::UnknownCertificate(trap.mac.pin());
    assert_eq!(trap.pc.notes.failure(), Failure::Login(End::Tls(unknown)));
}

/// Its certificate is in the rules, but it is the one of `nas`.
#[test]
fn a_listener_that_is_another_computer_is_not_trusted() {
    let mut trap = Trap::new(times());
    // The one that `Trap` has started, before there is another.
    let _other = trap.tcp();
    let port = trap.listener.local_addr().unwrap().port();
    let nas = Side::new();
    let rules = [("mac", peer(&trap.mac, port)), ("nas", peer(&nas, 1))];
    let pc = Node::new(times());
    pc.apply(access(&rules));
    pc.network.wake(&name("mac"));
    trap.pc = pc;
    trap.mac = nas;
    let tls = ServerConnection::new(Arc::new(trap.config())).unwrap();
    let mut tls = StreamOwned::new(tls, trap.tcp());
    assert!(tls.conn.complete_io(&mut tls.sock).is_err());
    let unknown = Problem::UnknownCertificate(trap.mac.pin());
    assert_eq!(trap.pc.notes.failure(), Failure::Login(End::Tls(unknown)));
}

#[test]
fn a_listener_with_only_classic_groups_is_not_used() {
    let trap = Trap::new(times());
    let old = trap.mac.offering(CLASSIC);
    let config = tls::listener(&old, trap.pc.side.pinned()).unwrap();
    let tls = ServerConnection::new(Arc::new(config)).unwrap();
    let mut tls = StreamOwned::new(tls, trap.tcp());
    assert!(tls.conn.complete_io(&mut tls.sock).is_err());
    let no_group = Failure::Login(End::Tls(Problem::NoCommonGroup));
    assert_eq!(trap.pc.notes.failure(), no_group);
}

/// The end of its own handshake is no success (section 5.5).
#[test]
fn a_listener_that_does_not_know_this_computer_is_a_failure() {
    let trap = Trap::new(times());
    let nobody = vec![Fingerprint::of(b"another computer")];
    let config = tls::listener(&trap.mac.identity(), tls::Pins::new(nobody)).unwrap();
    let tls = ServerConnection::new(Arc::new(config)).unwrap();
    let mut tls = StreamOwned::new(tls, trap.tcp());
    assert!(tls.conn.complete_io(&mut tls.sock).is_err());
    let refused = Failure::Login(End::Tls(Problem::CertificateRefused));
    assert_eq!(trap.pc.notes.failure(), refused);
    assert!(trap.pc.notes.ends().is_empty());
    assert!(!trap.pc.contacts("mac").has_outgoing);
}

#[test]
fn a_silent_listener_gets_a_limited_time_before_and_after_the_handshake() {
    let slow = Failure::Login(End::Ours(CloseReason::Slow));
    let answer = ms(200);
    let trap = Trap::new(Times { answer, ..times() });
    let (tcp, start) = (trap.tcp(), Instant::now());
    assert_eq!(trap.pc.notes.failure(), slow);
    assert!(start.elapsed() < LONG / 2);
    drop(tcp);

    let last = patient(|answer| {
        let trap = Trap::new(Times { answer, ..times() });
        let mut accepted = trap.greeted()?;
        assert_eq!(trap.pc.notes.failure(), slow);
        Some(next(&mut accepted))
    });
    assert_eq!(last, Frame::Close(CloseReason::Slow));
}

#[test]
fn a_hello_of_the_listener_is_checked() {
    let good = || hello(Purpose::Queue);
    for (answer, reason) in [
        (
            Hello {
                protocol: 2,
                ..good()
            },
            CloseReason::Protocol,
        ),
        (hello(Purpose::Test), CloseReason::BadFrame),
    ] {
        let trap = Trap::new(times());
        let mut accepted = trap.accept();
        send(&mut accepted, &Frame::Hello(answer));
        assert_eq!(next(&mut accepted), Frame::Close(reason));
        let failure = Failure::Login(End::Ours(reason));
        assert_eq!(trap.pc.notes.failure(), failure);
        assert!(trap.pc.notes.ends().is_empty());
    }
}

/// A `close` of the other side is noticed without a ping.
#[test]
fn the_end_of_an_open_connection_is_noticed_at_once() {
    let trap = Trap::new(times());
    let mut accepted = trap.open();
    until(|| trap.pc.contacts("mac").has_outgoing);
    send(&mut accepted, &Frame::Close(CloseReason::Replaced));
    assert_eq!(trap.pc.notes.end(), End::Theirs(CloseReason::Replaced));

    let trap = Trap::new(times());
    drop(trap.open());
    assert!(matches!(trap.pc.notes.end(), End::Lost(_)));
}

#[test]
fn a_frame_that_nobody_asked_for_ends_the_connection() {
    let trap = Trap::new(times());
    let mut accepted = trap.open();
    send(&mut accepted, &Frame::Pong);
    assert_eq!(next(&mut accepted), Frame::Close(CloseReason::BadOrder));
}

#[test]
fn a_ping_without_an_answer_ends_the_connection() {
    let trap = Trap::new(Times {
        ping: ms(20),
        pong: ms(100),
        ..times()
    });
    let mut accepted = trap.open();
    assert_eq!(next(&mut accepted), Frame::Ping);
    assert_eq!(next(&mut accepted), Frame::Close(CloseReason::Slow));
    assert_eq!(trap.pc.notes.end(), End::Ours(CloseReason::Slow));
}

/// Both addresses lead to the same listener, so it sees each attempt.
#[test]
fn no_other_address_is_dialled_without_rules() {
    let trap = Trap::new(times());
    let port = trap.listener.local_addr().unwrap().port();
    let mut two = peer(&trap.mac, port);
    two.addresses.push(two.addresses[0].clone());
    let pc = Node::new(times());
    pc.apply(access(&[("mac", two)]));
    // The one that `Trap` has started.
    let _other = trap.tcp();
    pc.network.wake(&name("mac"));
    let first = trap.tcp();
    pc.network.apply(None, Some(pc.identity.clone()));
    drop(first);
    trap.stays_quiet();
    until(|| pc.network.0.state().endings.is_empty());
    assert!(
        pc.notes
            .all()
            .iter()
            .all(|e| !matches!(e, Event::NotDialled { .. }))
    );
}

/// Every change ends the attempt, because it began with the rules before.
#[test]
fn an_attempt_ends_when_the_rules_change() {
    let trap = Trap::new(times());
    let port = trap.listener.local_addr().unwrap().port();
    let rules = || access(&[("mac", peer(&trap.mac, port))]);
    let mut accepted = trap.accept();
    // The same rules again change nothing.
    trap.pc.apply(rules());
    trap.pc.apply(access(&[]));
    assert_eq!(next(&mut accepted), Frame::Close(CloseReason::Removed));

    trap.pc.apply(rules());
    trap.pc.network.wake(&name("mac"));
    let mut accepted = trap.accept();
    trap.pc.network.apply(None, Some(trap.pc.identity.clone()));
    assert_eq!(next(&mut accepted), Frame::Close(CloseReason::Rules));

    // What it was for still waits, so it is tried again.
    trap.pc.apply(rules());
    let mut accepted = trap.accept();
    let mut changed = peer(&trap.mac, port);
    changed.fingerprints.push(Fingerprint::of(b"the next key"));
    trap.pc.apply(access(&[("mac", changed)]));
    assert_eq!(next(&mut accepted), Frame::Close(CloseReason::Stopping));
    let _open = trap.open();
    until(|| trap.pc.contacts("mac").has_outgoing);
    assert!(trap.pc.notes.failures().is_empty());
}

/// It was ended while the system was still connecting.
#[test]
fn nothing_is_said_on_a_connection_that_comes_too_late() {
    let (pc, mac) = (Side::new(), Side::new());
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let target = Target {
        address: &address("127.0.0.1"),
        port: listener.local_addr().unwrap().port(),
        fingerprints: &[mac.pin()],
    };
    let (own, ending) = ([address("127.0.0.1")], Ending::default());
    ending.end(CloseReason::Rules);
    let called = call(
        &own,
        &pc.identity(),
        &target,
        Purpose::Queue,
        &ending,
        &times(),
    );
    let ended = Failure::Login(End::Ours(CloseReason::Rules));
    assert_eq!(called.map(drop).unwrap_err(), ended);
    assert_eq!(rest(&mut listener.accept().unwrap().0), 0);
}

/// The thread of this attempt has lost its computer to another one.
#[test]
fn only_the_dialler_of_the_computer_opens_a_connection() {
    let trap = Trap::new(times());
    let mut accepted = trap.accept();
    let other = Some(u64::MAX);
    let set = |state: &mut State| state.computers.get_mut(&name("mac")).unwrap().dialler = other;
    set(&mut trap.pc.network.0.state());
    send(&mut accepted, &Frame::Hello(hello(Purpose::Queue)));
    assert_eq!(next(&mut accepted), Frame::Close(CloseReason::Replaced));
    assert!(!trap.pc.contacts("mac").has_outgoing);
}

/// Step 3 of section 4.4. Nobody calls `wake` for it.
#[test]
fn a_connection_is_opened_again_with_a_new_own_key() {
    let (pc, mac) = two(times(), times());
    let new = Side::new();
    let mut both = peer(&pc.side, pc.at().port());
    both.fingerprints.push(new.pin());
    mac.apply(access(&[("pc", both)]));
    let rules = access(&[("mac", peer(&mac.side, mac.at().port()))]);
    pc.network.wake(&name("mac"));
    until(|| pc.contacts("mac").has_outgoing);
    pc.network
        .apply(Some(rules), Some(Arc::new(new.identity())));
    assert_eq!(pc.notes.end(), End::Ours(CloseReason::Stopping));
    let is_open = |e: &&Event| matches!(e, Event::Opened { .. });
    until(|| mac.notes.all().iter().filter(is_open).count() == 2);
    until(|| pc.contacts("mac").has_outgoing);
    assert!(
        mac.notes
            .ends()
            .iter()
            .all(|(a, _)| a.direction == Direction::In)
    );
}

/// The waits themselves are tested in `dial`, without a clock.
#[test]
fn a_failure_is_tried_again_after_its_wait_and_logged_once() {
    let trap = Trap::new(Times {
        after_failure: [ms(10); 4],
        ..times()
    });
    for _ in 0..3 {
        let mut accepted = trap.accept();
        send(&mut accepted, &Frame::Close(CloseReason::Stopping));
    }
    let mut accepted = trap.open();
    until(|| trap.pc.contacts("mac").has_outgoing);
    let stopping = Failure::Login(End::Theirs(CloseReason::Stopping));
    assert_eq!(trap.pc.notes.failures(), [stopping]);
    send(&mut accepted, &Frame::Close(CloseReason::Stopping));
}

/// Section 5.4: only a change ends the wait, and the rules are applied again
/// without one.
#[test]
fn the_same_rules_again_do_not_end_the_wait_after_a_failure() {
    let trap = Trap::new(times());
    let mut accepted = trap.accept();
    send(&mut accepted, &Frame::Close(CloseReason::Stopping));
    trap.pc.notes.failure();
    let port = trap.listener.local_addr().unwrap().port();
    let rules = || access(&[("mac", peer(&trap.mac, port))]);
    trap.pc.apply(rules());
    trap.pc.network.wake(&name("mac"));
    trap.stays_quiet();

    let mut changed = rules();
    changed.own.push(address("10.255.254.253"));
    trap.pc.apply(changed);
    trap.open();
}

#[test]
fn a_refusal_has_a_long_wait_also_for_something_new() {
    let short = [ms(1); 4];
    let trap = Trap::new(Times {
        after_failure: short,
        after_failure_new: ms(1),
        ..times()
    });
    let mut accepted = trap.accept();
    send(&mut accepted, &Frame::Close(CloseReason::Removed));
    let removed = Failure::Login(End::Theirs(CloseReason::Removed));
    assert_eq!(trap.pc.notes.failure(), removed);
    trap.pc.network.wake(&name("mac"));
    trap.stays_quiet();

    // The owner changes something here: that ends the wait.
    let port = trap.listener.local_addr().unwrap().port();
    let mut changed = peer(&trap.mac, port);
    changed.fingerprints.push(Fingerprint::of(b"the next key"));
    trap.pc.apply(access(&[("mac", changed)]));
    trap.open();
}

#[test]
fn the_next_address_is_tried_when_one_does_not_work() {
    let pc = Node::new(times());
    let mac = Node::listening(times(), &[("pc", peer(&pc.side, 1))]);
    let mut two = peer(&mac.side, mac.at().port());
    // No own address of its family, so nothing is sent there.
    two.addresses.insert(0, address("::1"));
    pc.apply(access(&[("mac", two)]));
    pc.network.wake(&name("mac"));
    until(|| pc.contacts("mac").has_outgoing);
    assert_eq!(pc.notes.failures(), [Failure::NoOwnAddress]);
}

#[test]
fn it_dials_from_its_own_address_in_the_rules_only() {
    let trap = Trap::new(times());
    let mut rules = access(&[("mac", peer(&trap.mac, 1))]);
    rules.own = vec![address("10.255.254.253")];
    let pc = Node::new(times());
    pc.apply(rules);
    pc.network.wake(&name("mac"));
    assert_eq!(pc.notes.failure(), Failure::NoOwnAddress);
}

/// What `doctor` sees of a computer whose clock is two hours ahead.
#[test]
fn a_test_call_says_how_far_the_other_clock_is_ahead() {
    const AHEAD: i64 = 7200;
    let (pc, mac) = (Side::new(), Side::new());
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let config = tls::listener(&mac.identity(), pc.pinned()).unwrap();
    let tested = thread::scope(|scope| {
        let (at, pins) = (address("127.0.0.1"), [mac.pin()]);
        let own = [at.clone()];
        let identity = pc.identity();
        let test = scope.spawn(move || test_call(&own, &identity, &at, port, &pins));
        let (tcp, _) = listener.accept().unwrap();
        tcp.set_read_timeout(Some(LONG)).unwrap();
        let tls = ServerConnection::new(Arc::new(config)).unwrap();
        let mut accepted = (StreamOwned::new(tls, tcp), Reader::new());
        let Frame::Hello(theirs) = next(&mut accepted) else {
            panic!("no hello");
        };
        assert_eq!(theirs.purpose, Purpose::Test);
        let ahead = Duration::from_secs(AHEAD.unsigned_abs());
        let time = (cq::timefmt::now() + ahead).into();
        let ours = Hello {
            time,
            ..hello(Purpose::Test)
        };
        send(&mut accepted, &Frame::Hello(ours));
        test.join().unwrap()
    });
    let ahead = tested.result.unwrap().clock_ahead;
    assert!((AHEAD - 60..AHEAD + 60).contains(&ahead), "{ahead}");
    assert_eq!(tested.group.as_deref(), Some("X25519MLKEM768"));
}

/// The port is free again, and one that is taken is an error.
#[test]
fn a_test_of_a_port_keeps_nothing() {
    let free = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = free.local_addr().unwrap().port();
    let at = address("127.0.0.1");
    assert!(test_listen(&at, port).is_err());
    drop(free);
    for _ in 0..3 {
        test_listen(&at, port).unwrap();
    }
}
