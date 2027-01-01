//! Where the bridge listens, and what a change of the rules does to it and
//! to the open connections (`docs/BRIDGE.md`, sections 2.7 and 5.2).

use std::net::{TcpListener, TcpStream};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};

use super::setup::*;
use crate::net::access::Access;
use crate::net::fixtures::Side;
use crate::net::session::End;
use crate::net::{Event, Log, Network, Purpose, Refusal};
use crate::wire::CloseReason;

#[test]
fn nothing_listens_before_the_rules_or_without_a_key() {
    let (pc, mac) = (Node::new(times()), Side::new());
    assert!(pc.network.status().listening.is_empty());
    let rules = access(&[("mac", peer(&mac, 1))]);
    pc.network.apply(Some(rules.clone()), None);
    std::thread::sleep(ms(50));
    assert!(pc.network.status().listening.is_empty());
    pc.apply(rules);
    assert!(pc.at().ip().is_loopback());
    pc.network.apply(None, Some(pc.identity.clone()));
    until(|| pc.network.status().listening.is_empty());
}

#[test]
fn it_listens_on_the_addresses_in_the_rules_only() {
    let (pc, mac) = (Node::new(times()), Side::new());
    let mut rules = access(&[("mac", peer(&mac, 1))]);
    // This computer does not have it: the others go on.
    rules.own.insert(0, address("10.255.254.253"));
    pc.apply(rules.clone());
    let states = || pc.network.status().listening;
    until(|| states().len() == 2);
    let [missing, open] = &states()[..] else {
        panic!()
    };
    assert!(missing.state.is_err());
    let at = open.state.clone().unwrap();
    assert_eq!(at.ip().to_string(), "127.0.0.1");
    until(|| pc.notes.has(|e| matches!(e, Event::NotListening { .. })));
    // It is tried again and again, and logged once.
    std::thread::sleep(ms(100));
    let failed = |e: &&Event| matches!(e, Event::NotListening { .. });
    assert_eq!(pc.notes.all().iter().filter(failed).count(), 1);

    rules.own.clear();
    pc.apply(rules);
    until(|| states().is_empty());
    assert!(TcpStream::connect_timeout(&at, ms(300)).is_err());
}

#[test]
fn a_port_that_is_taken_is_tried_again() {
    let (pc, mac) = (Node::new(times()), Side::new());
    let other = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = other.local_addr().unwrap().port();
    let mut rules = access(&[("mac", peer(&mac, 1))]);
    rules.port = port;
    pc.apply(rules);
    until(|| pc.notes.has(|e| matches!(e, Event::NotListening { .. })));
    drop(other);
    assert_eq!(pc.at().port(), port);
    pc.lets_in(&mac);
}

/// No other program can take the port while the bridge has it.
#[test]
fn nobody_shares_the_port() {
    let (pc, mac) = (Node::new(times()), Side::new());
    pc.apply(access(&[("mac", peer(&mac, 1))]));
    let socket = socket2::Socket::new(socket2::Domain::IPV4, socket2::Type::STREAM, None).unwrap();
    socket.set_reuse_address(true).unwrap();
    let taken = socket.bind(&pc.at().into());
    assert!(taken.and_then(|()| socket.listen(1)).is_err());
}

/// Each change of the rules, and the reason that the other side gets.
#[test]
fn a_connection_ends_when_the_rules_do_not_allow_it_any_more() {
    type Change = fn(&mut Access);
    let changes: [(Change, CloseReason); 4] = [
        (|a| a.computers.clear(), CloseReason::Removed),
        (
            |a| {
                let mac = a.computers.get_mut(&name("mac")).unwrap();
                mac.fingerprints = vec![Side::new().pin()];
            },
            CloseReason::Removed,
        ),
        (
            |a| {
                let mac = a.computers.get_mut(&name("mac")).unwrap();
                mac.addresses = vec![address("10.1.2.3")];
            },
            CloseReason::Address,
        ),
        (
            |a| a.own = vec![address("127.0.0.2")],
            CloseReason::Stopping,
        ),
    ];
    for (change, reason) in changes {
        let (mac, nas) = (Side::new(), Side::new());
        let mut rules = access(&[("mac", peer(&mac, 1)), ("nas", peer(&nas, 1))]);
        let pc = Node::listening(times(), &[]);
        pc.apply(rules.clone());
        let mut connection = pc.hostile(&mac).logged_in(Purpose::Queue);
        let mut test = pc.hostile(&mac).logged_in(Purpose::Test);
        connection.is_alive();
        // The same rules again change nothing.
        pc.apply(rules.clone());
        connection.is_alive();
        change(&mut rules);
        if rules.own[0] != address("127.0.0.1") {
            // It is never bound: no test listens there.
            pc.network.0.state().access = None;
            rules.own.clear();
        }
        pc.apply(rules);
        assert_eq!(connection.close_reason(), Some(reason));
        assert_eq!(test.close_reason(), Some(reason));
        until(|| pc.notes.ends().len() == 2);
    }
}

/// Section 2.7: only the listener is another one. The computer, its
/// fingerprint and the addresses are still in the rules.
#[test]
fn a_connection_stays_when_only_the_port_changes() {
    let mac = Side::new();
    let pc = Node::listening(times(), &[("mac", peer(&mac, 1))]);
    let old = pc.at();
    let mut connection = pc.hostile(&mac).logged_in(Purpose::Queue);
    // A free port, a moment ago.
    let free = TcpListener::bind("127.0.0.1:0").unwrap().local_addr();
    let mut rules = access(&[("mac", peer(&mac, 1))]);
    rules.port = free.unwrap().port();
    pc.apply(rules);
    until(|| pc.network.status().listening[0].state != Ok(old));
    connection.is_alive();
    assert!(pc.notes.ends().is_empty());
}

#[test]
fn a_connection_ends_when_the_rules_cannot_be_used() {
    let mac = Side::new();
    let pc = Node::listening(times(), &[("mac", peer(&mac, 1))]);
    let mut connection = pc.hostile(&mac).logged_in(Purpose::Queue);
    pc.network.apply(None, Some(pc.identity.clone()));
    assert_eq!(connection.close_reason(), Some(CloseReason::Rules));
    // What is known of the computer stays, for the state of the bridge.
    assert!(pc.contacts("mac").last_contact.is_some());
}

/// Also one that has not said who it is.
#[test]
fn a_login_ends_when_the_rules_cannot_be_used() {
    let mac = Side::new();
    let pc = Node::listening(times(), &[("mac", peer(&mac, 1))]);
    let mut silent = pc.tcp();
    until(|| pc.network.0.state().endings.len() == 1);
    pc.network.apply(None, Some(pc.identity.clone()));
    assert_eq!(rest(&mut silent), 0);
    let refused = Refusal::Login(None, End::Ours(CloseReason::Rules));
    assert_eq!(pc.notes.refusal(), refused);
}

#[test]
fn a_connection_ends_when_this_computer_has_a_new_key() {
    let mac = Side::new();
    let rules = || access(&[("mac", peer(&mac, 1))]);
    let pc = Node::listening(times(), &[]);
    pc.apply(rules());
    let mut connection = pc.hostile(&mac).logged_in(Purpose::Queue);
    // The same key from a second read of its file.
    let again = Arc::new(pc.side.identity());
    pc.network.apply(Some(rules()), Some(again));
    connection.is_alive();
    let new = Arc::new(Side::new().identity());
    pc.network.apply(Some(rules()), Some(new));
    assert_eq!(connection.close_reason(), Some(CloseReason::Stopping));
}

/// The rules change while the handshake is on its way.
#[test]
fn a_computer_that_is_removed_during_its_login_is_not_let_in() {
    let mac = Side::new();
    let pc = Node::listening(times(), &[("mac", peer(&mac, 1))]);
    let mut connection = pc.hostile(&mac);
    while connection.tls.conn.is_handshaking() {
        let tls = &mut connection.tls;
        tls.conn.complete_io(&mut tls.sock).unwrap();
    }
    pc.apply(access(&[]));
    let hello = crate::net::hello(Purpose::Queue);
    connection.send(&crate::wire::Frame::Hello(hello));
    assert_eq!(connection.close_reason(), Some(CloseReason::Removed));
    let refused = Refusal::Login(Some(name("mac")), End::Ours(CloseReason::Removed));
    assert_eq!(pc.notes.refusal(), refused);
}

#[test]
fn every_connection_and_thread_ends_when_the_program_stops() {
    let mac = Side::new();
    let pc = Node::listening(times(), &[("mac", peer(&mac, 1))]);
    let at = pc.at();
    let mut silent = pc.tcp();
    let mut connection = pc.hostile(&mac).logged_in(Purpose::Queue);
    pc.network.stop();
    assert_eq!(connection.close_reason(), Some(CloseReason::Stopping));
    assert_eq!(rest(&mut silent), 0);
    assert_eq!(pc.network.0.state().threads, 0);
    assert!(TcpStream::connect_timeout(&at, ms(300)).is_err());
}

/// A mistake in this program ends one connection, and nothing else.
#[test]
fn a_panic_holds_no_place_and_no_lock() {
    struct Fragile(Notes, Arc<AtomicBool>);
    impl Log for Fragile {
        fn log(&self, event: &Event) {
            self.0.log(event);
            let is_one = matches!(
                event,
                Event::Opened { .. } | Event::Refused(_) | Event::Panicked(_)
            );
            if is_one && self.1.load(Relaxed) {
                // No message on standard error, as `panic!` has.
                std::panic::resume_unwind(Box::new(()));
            }
        }
    }
    let (mut pc, mac) = (Node::new(times()), Side::new());
    let is_fragile = Arc::new(AtomicBool::new(true));
    let log = Fragile(pc.notes.clone(), is_fragile.clone());
    pc.network = Network::start(log, times()).unwrap();
    pc.apply(access(&[("mac", peer(&mac, 1))]));
    for n in 1..=4 {
        // The answer was sent before the panic.
        assert!(pc.call(&mac, Purpose::Queue).is_ok());
        let panics = |e: &&Event| matches!(e, Event::Panicked("listener"));
        until(|| pc.notes.all().iter().filter(panics).count() == n);
        until(|| !pc.contacts("mac").has_incoming);
        assert_eq!(pc.network.0.gate.pending(), 0);
    }
    // The keeper refuses a third one, and goes on.
    let _held = [pc.tcp(), pc.tcp()];
    assert_eq!(rest(&mut pc.tcp()), 0);
    until(|| pc.notes.has(|e| matches!(e, Event::Panicked("keeper"))));
    assert_eq!(rest(&mut pc.tcp()), 0);
    // The last lines are logged by this thread.
    is_fragile.store(false, Relaxed);
}
