//! What the listener lets in, and what every other peer gets
//! (`docs/BRIDGE.md`, sections 5.3, 5.5, 5.6 and 6.4).

use std::io::Write;
use std::net::Shutdown;
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use cq::timefmt;

use super::setup::*;
use crate::net::dial::Called;
use crate::net::fixtures::{CLASSIC, Side, anonymous};
use crate::net::session::End;
use crate::net::tls::{self, Problem};
use crate::net::{About, Event, Failure, Greeting, Refusal, State, Times, hello};
use crate::values::Subnet;
use crate::wire::{CloseReason, Frame, Hello, Kind, Purpose};

fn refused_login(end: End) -> Refusal {
    Refusal::Login(None, end)
}

fn refused_mac(reason: CloseReason) -> Refusal {
    Refusal::Login(Some(name("mac")), End::Ours(reason))
}

/// A listener for `mac`, and the key of `mac`.
fn for_mac(times: Times) -> (Node, Side) {
    let mac = Side::new();
    (Node::listening(times, &[("mac", peer(&mac, 1))]), mac)
}

#[test]
fn a_computer_in_the_rules_is_let_in() {
    let (pc, mac) = for_mac(times());
    let called = pc.call(&mac, Purpose::Queue).ok().unwrap();
    assert_eq!(called.greeting.program, env!("CARGO_PKG_VERSION"));
    until(|| pc.contacts("mac").has_incoming);
    let contacts = pc.contacts("mac");
    assert!(!contacts.has_outgoing && contacts.last_contact.is_some());
    let Greeting {
        program,
        clock_ahead,
        group,
        alpn,
    } = contacts.last_hello.unwrap();
    assert_eq!(program, env!("CARGO_PKG_VERSION"));
    assert!(clock_ahead.abs() < 60);
    assert_eq!((&*group, &*alpn), ("X25519MLKEM768", "cq-bridge/1"));
    drop(called);
    assert!(matches!(pc.notes.end(), End::Lost(_)));
    until(|| !pc.contacts("mac").has_incoming);
}

#[test]
fn the_date_of_a_certificate_does_not_matter() {
    let mac = Side::expired();
    let pc = Node::listening(times(), &[("mac", peer(&mac, 1))]);
    pc.lets_in(&mac);
}

#[test]
fn only_a_computer_in_the_rules_is_let_in() {
    let (pc, mac) = for_mac(times());
    let stranger = Side::new();
    let failure = pc.call(&stranger, Purpose::Queue).map(drop).unwrap_err();
    let refused = Failure::Login(End::Tls(Problem::CertificateRefused));
    assert_eq!(failure, refused);
    let unknown = Problem::UnknownCertificate(stranger.pin());
    assert_eq!(pc.notes.refusal(), refused_login(End::Tls(unknown)));
    let line = pc.notes.all().last().unwrap().to_string();
    let fingerprint = stranger.pin().to_string();
    assert!(line.contains("unknown-certificate") && line.contains(&fingerprint));
    pc.lets_in(&mac);
}

#[test]
fn a_peer_without_a_certificate_is_refused() {
    let (pc, mac) = for_mac(times());
    let mut peer = pc.hostile_with(anonymous(&pc.side));
    let _ = peer.tls.write_all(b"x");
    assert_eq!(peer.next(), None);
    let refused = refused_login(End::Tls(Problem::NoCertificate));
    assert_eq!(pc.notes.refusal(), refused);
    pc.lets_in(&mac);
}

/// Section 5.6: no certificate is sent to it either.
#[test]
fn a_peer_with_only_classic_groups_is_refused() {
    let (pc, mac) = for_mac(times());
    let config = tls::dialler(&mac.offering(CLASSIC), pc.side.pinned()).unwrap();
    let mut peer = pc.hostile_with(config);
    assert!(peer.tls.write_all(b"x").is_err());
    assert!(peer.tls.conn.peer_certificates().is_none());
    let refused = refused_login(End::Tls(Problem::NoCommonGroup));
    assert_eq!(pc.notes.refusal(), refused);
}

/// A wrong setting in our own code, on both sides (section 5.6).
#[test]
fn a_connection_with_another_group_is_closed_after_the_handshake() {
    let (pc, mac) = (Node::new(times()), Side::new());
    let classic = Arc::new(pc.side.offering(CLASSIC));
    let rules = access(&[("mac", peer(&mac, 1))]);
    pc.network.apply(Some(rules), Some(classic));
    let config = tls::dialler(&mac.offering(CLASSIC), pc.side.pinned()).unwrap();
    let mut peer = pc.hostile_with(config);
    peer.send(&Frame::Hello(hello(Purpose::Queue)));
    assert_eq!(peer.close_reason(), Some(CloseReason::Protocol));
    let refused = refused_login(End::Ours(CloseReason::Protocol));
    assert_eq!(pc.notes.refusal(), refused);
}

#[test]
fn a_peer_without_the_protocol_name_is_told_so() {
    let (pc, mac) = for_mac(times());
    let mut config = tls::dialler(&mac.identity(), pc.side.pinned()).unwrap();
    config.alpn_protocols.clear();
    let mut peer = pc.hostile_with(config);
    peer.send(&Frame::Hello(hello(Purpose::Queue)));
    assert_eq!(peer.close_reason(), Some(CloseReason::Protocol));
    let refused = refused_login(End::Ours(CloseReason::Protocol));
    assert_eq!(pc.notes.refusal(), refused);
}

/// The first message of a client that has TLS 1.2 and nothing newer.
fn tls12_client_hello() -> Vec<u8> {
    let extensions = [
        // Groups: X25519 and P-256.
        &[0x00, 0x0A, 0x00, 0x06, 0x00, 0x04, 0x00, 0x1D, 0x00, 0x17][..],
        // Point formats: uncompressed.
        &[0x00, 0x0B, 0x00, 0x02, 0x01, 0x00],
        // Signatures: ECDSA with P-256, and Ed25519.
        &[0x00, 0x0D, 0x00, 0x06, 0x00, 0x04, 0x04, 0x03, 0x08, 0x07],
    ]
    .concat();
    let body = [
        &[0x03, 0x03][..],
        &[7; 32],
        // No session, one suite (ECDHE-ECDSA-AES128-GCM), no compression.
        &[0x00, 0x00, 0x02, 0xC0, 0x2B, 0x01, 0x00],
        &[0x00, extensions.len() as u8],
        &extensions,
    ]
    .concat();
    let message = [&[0x01, 0x00, 0x00, body.len() as u8][..], &body].concat();
    [&[0x16, 0x03, 0x01, 0x00, message.len() as u8][..], &message].concat()
}

#[test]
fn a_peer_with_an_older_tls_is_refused() {
    let (pc, mac) = for_mac(times());
    let mut tcp = pc.tcp();
    tcp.write_all(&tls12_client_hello()).unwrap();
    // One alert, and nothing of a handshake.
    assert!(rest(&mut tcp) <= 7);
    let refused = refused_login(End::Tls(Problem::NoCommonVersion));
    assert_eq!(pc.notes.refusal(), refused);
    pc.lets_in(&mac);
}

#[test]
fn garbage_instead_of_tls_is_refused() {
    let (pc, mac) = for_mac(times());
    for garbage in [
        b"GET / HTTP/1.1\r\nHost: pc\r\n\r\n".to_vec(),
        vec![0; 100_000],
        vec![0xFF; 5],
    ] {
        let mut tcp = pc.tcp();
        // It can be closed before everything is written.
        let _ = tcp.write_all(&garbage);
        rest(&mut tcp);
    }
    let refused = refused_login(End::Tls(Problem::NotTls));
    assert_eq!(pc.notes.refusal(), refused);
    pc.lets_in(&mac);
}

/// Step 1 of section 5.3.
#[test]
fn an_address_that_is_in_no_rule_is_closed_before_tls() {
    let mac = Side::new();
    let mut elsewhere = peer(&mac, 1);
    elsewhere.addresses = vec![address("10.1.2.3")];
    let pc = Node::listening(times(), &[("mac", elsewhere.clone())]);
    let mut tcp = pc.tcp();
    let _ = tcp.write_all(b"x");
    assert_eq!(rest(&mut tcp), 0);
    assert_eq!(pc.notes.refusal(), Refusal::Unlisted);

    elsewhere.allow_from = vec![Subnet::parse("127.0.0.0/30").unwrap()];
    pc.apply(access(&[("mac", elsewhere)]));
    pc.lets_in(&mac);
}

/// Step 5: the address is in the rules, but it is the one of `nas`.
#[test]
fn the_address_of_another_computer_is_refused_after_the_handshake() {
    let (mac, nas) = (Side::new(), Side::new());
    let mut elsewhere = peer(&mac, 1);
    elsewhere.addresses = vec![address("10.1.2.3")];
    let rules = [("mac", elsewhere), ("nas", peer(&nas, 1))];
    let pc = Node::listening(times(), &rules);
    let failure = pc.call(&mac, Purpose::Queue).map(drop).unwrap_err();
    let told = Failure::Login(End::Theirs(CloseReason::Address));
    assert_eq!(failure, told);
    assert_eq!(pc.notes.refusal(), refused_mac(CloseReason::Address));
    pc.lets_in(&nas);
}

/// Step 5 comes before step 6: nothing of it is read.
#[test]
fn a_computer_at_a_wrong_address_is_refused_before_its_hello() {
    let (mac, nas) = (Side::new(), Side::new());
    let mut elsewhere = peer(&mac, 1);
    elsewhere.addresses = vec![address("10.1.2.3")];
    let pc = Node::listening(times(), &[("mac", elsewhere), ("nas", peer(&nas, 1))]);
    let mut silent = pc.hostile(&mac);
    assert_eq!(silent.close_reason(), Some(CloseReason::Address));
    assert_eq!(pc.notes.refusal(), refused_mac(CloseReason::Address));
}

/// The length of its frame is allowed. But each byte of it has a TLS record of
/// its own, of 23 bytes, so the total is over 64 KiB before the end of it.
#[test]
fn a_computer_that_sends_too_much_before_its_hello_is_refused() {
    let (pc, mac) = for_mac(times());
    let mut peer = pc.hostile(&mac);
    let hello = [&[0, 0, 0x0F, 0xA0, 1][..], &[b' '; 2850]].concat();
    for byte in hello {
        if peer.tls.write_all(&[byte]).is_err() {
            break;
        }
    }
    assert_eq!(peer.close_reason(), Some(CloseReason::TooLarge));
    assert_eq!(pc.notes.refusal(), refused_mac(CloseReason::TooLarge));
}

#[test]
fn another_protocol_number_is_refused() {
    let (pc, mac) = for_mac(times());
    for protocol in [0, 2, -1, i64::MAX] {
        let mut peer = pc.hostile(&mac);
        let hello = Hello {
            protocol,
            ..hello(Purpose::Queue)
        };
        peer.send(&Frame::Hello(hello));
        assert_eq!(peer.close_reason(), Some(CloseReason::Protocol));
    }
    assert_eq!(pc.notes.refusal(), refused_mac(CloseReason::Protocol));
    assert!(pc.contacts("mac").last_hello.is_none());
}

#[test]
fn the_first_frame_must_be_a_hello_and_the_only_one() {
    let (pc, mac) = for_mac(times());
    let mut peer = pc.hostile(&mac);
    peer.send(&Frame::Ping);
    assert_eq!(peer.close_reason(), Some(CloseReason::BadOrder));

    let mut peer = pc.hostile(&mac).logged_in(Purpose::Queue);
    peer.send(&Frame::Hello(hello(Purpose::Queue)));
    assert_eq!(peer.close_reason(), Some(CloseReason::BadOrder));
}

#[test]
fn a_frame_that_breaks_a_rule_is_refused_before_and_after_the_login() {
    let (pc, mac) = for_mac(times());
    let length = |n: u32, kind: u8| [&n.to_be_bytes()[..], &[kind]].concat();
    for (raw, reason) in [
        (length(5000, 1), CloseReason::TooLarge),
        (length(u32::MAX, 1), CloseReason::TooLarge),
        (length(2, 99), CloseReason::BadFrame),
        (
            [length(2, 1), b"{}".to_vec()].concat(),
            CloseReason::BadFrame,
        ),
    ] {
        let mut peer = pc.hostile(&mac);
        peer.tls.write_all(&raw).unwrap();
        assert_eq!(peer.close_reason(), Some(reason));
    }
    for (raw, reason) in [
        (length(65, 6), CloseReason::TooLarge),
        (
            [length(2, 6), b"[]".to_vec()].concat(),
            CloseReason::BadFrame,
        ),
        // The answers are not for the listener.
        (
            [length(2, 7), b"{}".to_vec()].concat(),
            CloseReason::BadOrder,
        ),
    ] {
        let mut peer = pc.hostile(&mac).logged_in(Purpose::Queue);
        peer.tls.write_all(&raw).unwrap();
        assert_eq!(peer.close_reason(), Some(reason));
    }
}

/// The version of the other side is shown to the owner.
#[test]
fn what_a_peer_says_is_made_safe_to_show() {
    let (pc, mac) = for_mac(times());
    let mut peer = pc.hostile(&mac);
    let bad = Hello {
        program: "1\u{202E}\"é\\x".to_owned(),
        ..hello(Purpose::Queue)
    };
    peer.send(&Frame::Hello(bad));
    assert!(matches!(peer.next(), Some(Frame::Hello(_))));
    let greeting = pc.contacts("mac").last_hello.unwrap();
    assert_eq!(greeting.program, "1????x");
    let is_open = |e: &Event| e.to_string().contains("connect open");
    until(|| pc.notes.has(is_open));
    let all = pc.notes.all();
    let line = all.iter().find(|e| is_open(e)).unwrap().to_string();
    assert!(
        line.is_ascii() && line.ends_with("version=\"1????x\""),
        "{line}"
    );
}

/// Each time, the next computer is let in, so nothing is held.
#[test]
fn a_peer_may_leave_at_every_step() {
    let (pc, mac) = for_mac(times());
    // One that is let in shows that the ones before it were all accepted.
    let next = || {
        pc.lets_in(&mac);
        until(|| pc.network.0.gate.pending() == 0);
    };
    drop(pc.tcp());
    next();

    let mut flight = Vec::new();
    let mut first = pc.hostile(&mac);
    first.tls.conn.write_tls(&mut flight).unwrap();
    drop(first);
    next();
    for part in [1, flight.len() / 2, flight.len()] {
        let mut tcp = pc.tcp();
        tcp.write_all(&flight[..part]).unwrap();
        tcp.shutdown(Shutdown::Both).unwrap();
        drop(tcp);
        next();
    }

    let mut peer = pc.hostile(&mac);
    while peer.tls.conn.is_handshaking() {
        peer.tls.conn.complete_io(&mut peer.tls.sock).unwrap();
    }
    drop(peer);
    next();

    let mut peer = pc.hostile(&mac);
    peer.tls.write_all(&[0, 0]).unwrap();
    drop(peer);
    next();

    let peer = pc.hostile(&mac).logged_in(Purpose::Queue);
    drop(peer);
    let is_queue = |(about, _): &(About, End)| about.purpose == Purpose::Queue;
    until(|| pc.notes.ends().iter().any(is_queue));
    next();
}

#[test]
fn a_silent_peer_is_closed_when_the_login_takes_too_long() {
    let login = ms(300);
    let (pc, _) = for_mac(Times { login, ..times() });
    let start = Instant::now();
    assert_eq!(rest(&mut pc.tcp()), 0);
    assert!(start.elapsed() >= login && start.elapsed() < LONG / 2);
    let slow = refused_login(End::Ours(CloseReason::Slow));
    assert_eq!(pc.notes.refusal(), slow);
}

/// Then it is told.
#[test]
fn a_peer_that_is_silent_after_the_handshake_is_closed_too() {
    let reason = patient(|login| {
        let (pc, mac) = for_mac(Times { login, ..times() });
        pc.hostile(&mac).close_reason()
    });
    assert_eq!(reason, CloseReason::Slow);
}

/// It always sends something in time, but the login has one clock.
#[test]
fn a_drip_does_not_extend_the_login() {
    let login = ms(300);
    let (pc, mac) = for_mac(Times { login, ..times() });
    let mut flight = Vec::new();
    let mut peer = pc.hostile(&mac);
    peer.tls.conn.write_tls(&mut flight).unwrap();
    let mut tcp = pc.tcp();
    let start = Instant::now();
    for byte in flight.iter().cycle() {
        if tcp.write_all(&[*byte]).is_err() {
            break;
        }
        thread::sleep(ms(5));
        assert!(start.elapsed() < LONG / 2);
    }
    let slow = refused_login(End::Ours(CloseReason::Slow));
    assert_eq!(pc.notes.refusal(), slow);
}

/// Step 2: the third connection of one address gets nothing, and the places
/// are free again when the login is over.
#[test]
fn half_open_connections_hold_two_places_for_a_limited_time() {
    let login = ms(1000);
    let (pc, mac) = for_mac(Times { login, ..times() });
    let start = Instant::now();
    let held = [pc.tcp(), pc.tcp()];
    let mut third = pc.tcp();
    assert_eq!(rest(&mut third), 0);
    if start.elapsed() < login {
        assert_eq!(pc.notes.refusals(), [Refusal::TooManyPending]);
    }
    until(|| {
        thread::sleep(ms(20));
        pc.call(&mac, Purpose::Queue).is_ok()
    });
    drop(held);
}

#[test]
fn a_flood_ends_at_the_rate_and_has_one_line() {
    let (pc, mac) = for_mac(times());
    for _ in 0..20 {
        // Wait for the end of each, so that there is always a place.
        let mut tcp = pc.tcp();
        tcp.write_all(&[0xFF; 9]).unwrap();
        rest(&mut tcp);
        drop(tcp);
        until(|| pc.network.0.gate.pending() == 0);
    }
    for _ in 0..200 {
        assert_eq!(rest(&mut pc.tcp()), 0);
    }
    assert!(pc.call(&mac, Purpose::Queue).is_err());
    assert_eq!(pc.notes.refusals().len(), 1);
    // The rest of it comes at the latest when the program stops.
    pc.network.stop();
    let counted = |e: &Event| match e {
        Event::Refused(line) => line.count,
        _ => 0,
    };
    let count: u64 = pc.notes.all().iter().map(counted).sum();
    assert_eq!(count, 221);
}

/// Section 5.4.
#[test]
fn a_new_connection_replaces_the_one_before_it() {
    let (pc, mac) = for_mac(times());
    let mut first = pc.hostile(&mac).logged_in(Purpose::Queue);
    first.is_alive();
    let mut second = pc.hostile(&mac).logged_in(Purpose::Queue);
    assert_eq!(first.close_reason(), Some(CloseReason::Replaced));
    assert_eq!(pc.notes.end(), End::Ours(CloseReason::Replaced));
    second.is_alive();
    assert!(pc.contacts("mac").has_incoming);
}

/// The live check of section 5.4, when nobody has told the connection that it
/// has ended.
#[test]
fn a_connection_that_is_not_the_live_one_gets_no_answer() {
    let (pc, mac) = for_mac(times());
    let mut old = pc.hostile(&mac).logged_in(Purpose::Queue);
    old.is_alive();
    let other = Some(u64::MAX);
    let set = |state: &mut State| state.computers.get_mut(&name("mac")).unwrap().incoming = other;
    set(&mut pc.network.0.state());
    old.send(&Frame::Ping);
    assert_eq!(old.close_reason(), Some(CloseReason::Replaced));
    assert_eq!(pc.notes.end(), End::Ours(CloseReason::Replaced));
}

/// Also when one comes after the other at once, from several threads. One can
/// be replaced while its `hello` is on its way. Then this side has refused it,
/// and the other side has the `hello` and then the `close`. So this looks at
/// what is left and does not count the ends.
#[test]
fn of_many_connections_at_once_one_stays() {
    let (pc, mac) = for_mac(times());
    let opened = thread::scope(|s| {
        let threads: Vec<_> = (0..2)
            .map(|_| s.spawn(|| (0..5).map(|_| pc.call(&mac, Purpose::Queue)).collect()))
            .collect();
        let all = threads.into_iter().map(|t| t.join().unwrap());
        all.collect::<Vec<Vec<_>>>()
    });
    // A third one can have been refused while two were closing.
    let mut opened: Vec<Called> = opened.into_iter().flatten().flatten().collect();
    assert!(opened.len() >= 2);
    // All have their answer, so no other one comes.
    let left = || {
        let state = pc.network.0.state();
        let live = state.computers[&name("mac")].incoming;
        let is_open = live.is_some_and(|n| state.links.contains_key(&n));
        (state.endings.len(), state.links.len(), is_open)
    };
    until_is(left, &(1, 1, true));
    for (_, end) in pc.notes.ends() {
        assert_eq!(end, End::Ours(CloseReason::Replaced));
    }
    let replaced = refused_mac(CloseReason::Replaced);
    for refusal in pc.notes.refusals() {
        assert!(refusal == Refusal::TooManyPending || refusal == replaced);
    }
    let is_alive = |called: &mut Called| {
        let (session, until) = (&mut called.session, Instant::now() + LONG);
        let sent = session.send(&Frame::Ping, until);
        sent.is_ok()
            && session
                .next(&[Kind::Pong], until, CloseReason::Slow)
                .is_ok()
    };
    let alive: Vec<bool> = opened.iter_mut().map(is_alive).collect();
    assert_eq!(alive.iter().filter(|is| **is).count(), 1, "{alive:?}");
}

/// Section 6.4.
#[test]
fn a_test_connection_replaces_nothing_and_is_no_contact() {
    let (pc, mac) = for_mac(times());
    let mut test = pc.hostile(&mac).logged_in(Purpose::Test);
    test.is_alive();
    // It counts as not open until it ends.
    assert_eq!(pc.network.0.gate.pending(), 1);
    let contacts = pc.contacts("mac");
    assert!(contacts.last_contact.is_none() && !contacts.has_incoming);
    assert!(contacts.last_hello.is_some());

    let mut queue = pc.hostile(&mac).logged_in(Purpose::Queue);
    let mut test_2 = pc.hostile(&mac).logged_in(Purpose::Test);
    test_2.is_alive();
    queue.is_alive();
    test.is_alive();

    test.send(&request());
    assert_eq!(test.close_reason(), Some(CloseReason::BadOrder));
    until(|| pc.notes.ends().len() == 1);
    let line = pc.notes.all().last().unwrap().to_string();
    assert!(
        line.contains(" test ") && line.contains("code=bad-order"),
        "{line}"
    );
}

#[test]
fn a_test_connection_has_a_short_life() {
    let life = ms(1000);
    let (pc, mac) = for_mac(Times {
        test: life,
        ..times()
    });
    let start = Instant::now();
    let mut test = pc.hostile(&mac).logged_in(Purpose::Test);
    // Pings do not extend it.
    let mut pings = 0;
    while let Some(frame) = {
        let _ = test.tls.write_all(&[0, 0, 0, 2, 6, b'{', b'}']);
        test.next()
    } {
        if frame == Frame::Close(CloseReason::Limit) {
            break;
        }
        assert_eq!(frame, Frame::Pong);
        pings += 1;
        thread::sleep(ms(5));
    }
    assert!(pings > 0 || start.elapsed() > life);
    assert!(start.elapsed() >= life && start.elapsed() < LONG / 2);
    assert_eq!(pc.notes.end(), End::Ours(CloseReason::Limit));
    until(|| pc.network.0.gate.pending() == 0);
}

/// It asks without an end and never reads, so an answer waits for room.
#[test]
fn an_answer_does_not_extend_the_life_of_a_test_connection() {
    let life = ms(1000);
    let (pc, mac) = for_mac(Times {
        test: life,
        ..times()
    });
    let start = Instant::now();
    let mut test = pc.hostile(&mac).logged_in(Purpose::Test);
    test.flood();
    assert_eq!(pc.notes.end(), End::Ours(CloseReason::Limit));
    assert!(start.elapsed() >= life && start.elapsed() < LONG / 2);
    until(|| pc.network.0.gate.pending() == 0);
}

/// Section 2.7, when it waits in the same way.
#[test]
fn an_answer_that_waits_for_room_does_not_keep_a_removed_computer() {
    let (pc, mac) = for_mac(times());
    let mut peer = pc.hostile(&mac).logged_in(Purpose::Queue);
    peer.flood();
    pc.apply(access(&[]));
    assert_eq!(pc.notes.end(), End::Ours(CloseReason::Removed));
    until(|| pc.network.0.state().threads == 1);
}

#[test]
fn a_computer_has_sixteen_test_connections_a_minute() {
    let (pc, mac) = for_mac(times());
    for _ in 0..16 {
        pc.lets_in(&mac);
        until(|| pc.network.0.gate.pending() == 0);
    }
    let failure = pc.call(&mac, Purpose::Test).map(drop).unwrap_err();
    assert_eq!(failure, Failure::Login(End::Theirs(CloseReason::Limit)));
    assert!(pc.call(&mac, Purpose::Queue).is_ok());
}

fn request() -> Frame {
    Frame::Query(crate::wire::Query {
        transfer_id: "9f3a61c27d0e4b58a1c6f2093be47d15"
            .to_owned()
            .try_into()
            .unwrap(),
        kind: crate::wire::QueryKind::Message,
        queued_at: timefmt::now().into(),
    })
}

/// Section 6.5: nobody can say what happened to the transfer.
#[test]
fn a_request_that_fails_ends_the_connection_without_an_answer() {
    let (pc, mac) = for_mac(times());
    let mut peer = pc.hostile(&mac).logged_in(Purpose::Queue);
    peer.send(&request());
    assert_eq!(peer.next(), None);
    assert_eq!(pc.notes.end(), End::Failed);
}

/// A listener with a short time for a frame, and a connection to it. The time
/// runs during the handshake too.
fn with_frame_time() -> (Node, Hostile, Duration) {
    patient(|frame| {
        let (pc, mac) = for_mac(Times { frame, ..times() });
        let peer = pc.hostile(&mac).logged_in_time(Purpose::Queue)?;
        Some((pc, peer, frame))
    })
}

/// The record arrives byte by byte, so no byte of the frame is there yet.
#[test]
fn a_drip_does_not_extend_the_time_for_a_frame_under_tls() {
    let (_pc, mut peer, frame) = with_frame_time();
    let sealed = peer.sealed(&Frame::Ping);
    let (start, mut writer) = (Instant::now(), peer.tls.sock.try_clone().unwrap());
    let drip = thread::spawn(move || {
        for byte in &sealed[..sealed.len() - 1] {
            if writer.write_all(&[*byte]).is_err() {
                return;
            }
            thread::sleep(frame / 22);
        }
    });
    assert_eq!(peer.close_reason(), Some(CloseReason::Slow));
    assert!(start.elapsed() >= frame && start.elapsed() < LONG / 2);
    drip.join().unwrap();
}

/// The start of a frame that came in one record with the frame before it.
#[test]
fn the_time_for_a_frame_runs_also_when_its_start_came_early() {
    let (_pc, mut peer, _) = with_frame_time();
    let ping = [0, 0, 0, 2, 6, b'{', b'}'];
    peer.tls
        .write_all(&[&ping[..], &ping[..3]].concat())
        .unwrap();
    assert_eq!(peer.next(), Some(Frame::Pong));
    assert_eq!(peer.close_reason(), Some(CloseReason::Slow));
}

/// The start of a TLS record that came with the record before it: the TLS
/// library has it, and none of it is text yet.
#[test]
fn the_time_for_a_frame_runs_also_when_a_part_of_its_record_came_early() {
    let (_pc, mut peer, _) = with_frame_time();
    let (first, second) = (peer.sealed(&Frame::Ping), peer.sealed(&Frame::Ping));
    let sent = [&first[..], &second[..20]].concat();
    peer.tls.sock.write_all(&sent).unwrap();
    assert_eq!(peer.next(), Some(Frame::Pong));
    assert_eq!(peer.close_reason(), Some(CloseReason::Slow));
}

#[test]
fn a_connection_without_frames_is_idle() {
    let (pc, mac) = for_mac(Times {
        idle: ms(100),
        ..times()
    });
    let mut peer = pc.hostile(&mac).logged_in(Purpose::Queue);
    assert_eq!(peer.close_reason(), Some(CloseReason::Idle));
    assert_eq!(pc.notes.end(), End::Ours(CloseReason::Idle));
}
