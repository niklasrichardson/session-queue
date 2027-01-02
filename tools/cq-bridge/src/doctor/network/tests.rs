use std::collections::BTreeMap;
use std::net::TcpListener;
use std::time::{Duration, Instant};

use cq::check::Status::{Fail as FAIL, Ok as OK, Warn as WARN};

use super::super::tests::{all, one, says};
use super::*;
use crate::fixtures::{FP2, MAC_KEY, Setup};
use crate::net::fixtures::Side;
use crate::net::{Failure, Greeting};
use crate::state::tests::{example, time};

fn mac(t: &Setup) -> Computer {
    let rules = t.read().in_force.unwrap();
    rules.computers.values().next().unwrap().clone()
}

/// What `found` shows about the Mac, which has these addresses.
fn tested(found: Vec<(&str, Tested)>) -> Report {
    let t = Setup::accepted();
    let rules = mac(&t);
    let other = Other {
        name: "mac",
        rules: &rules,
        own: "pc",
        listen: &[],
        fingerprint: Some(FP2),
    };
    let found: Vec<(Address, Tested)> = found
        .into_iter()
        .map(|(a, t)| (Address::parse(a, cfg!(windows)).unwrap(), t))
        .collect();
    let all: Vec<(&Address, Tested)> = found.iter().map(|(a, t)| (a, copy(t))).collect();
    let mut r = Report::new("test", "1");
    other.tested(&mut r, &all);
    for c in r.checks() {
        assert!(!format!("{c:?}").contains('…'), "{c:?}");
    }
    r
}

fn copy(t: &Tested) -> Tested {
    Tested {
        group: t.group.clone(),
        result: t.result.clone(),
    }
}

fn works(clock_ahead: i64) -> Tested {
    Tested {
        group: Some("X25519MLKEM768".to_owned()),
        result: Ok(Greeting {
            program: "0.1.0".to_owned(),
            clock_ahead,
            group: "X25519MLKEM768".to_owned(),
            alpn: "cq-bridge/1".to_owned(),
        }),
    }
}

fn fails(failure: Failure) -> Tested {
    Tested {
        group: None,
        result: Err(failure),
    }
}

#[test]
fn a_computer_that_works_is_ok_in_each_check() {
    let r = tested(vec![("192.168.1.20", works(1))]);
    for id in [REACHABLE, FINGERPRINT, KEY_EXCHANGE, ACCEPTS_US, CLOCK] {
        let c = one(&r, id);
        assert_eq!((c.status, c.subject.as_deref()), (OK, Some("mac")), "{c:?}");
    }
    says(&r, KEY_EXCHANGE, OK, "X25519MLKEM768");
}

#[test]
fn one_address_of_two_that_fails_is_a_warning() {
    let refused = || fails(Failure::Connect(ErrorKind::ConnectionRefused));
    let r = tested(vec![("192.168.1.20", refused()), ("fd00::20", works(0))]);
    says(&r, REACHABLE, WARN, "Another address of it works");
    says(&r, REACHABLE, OK, "fd00::20");
    assert!(!r.failed());
    let r = tested(vec![("192.168.1.20", refused()), ("fd00::20", refused())]);
    assert_eq!(all(&r, REACHABLE).len(), 2);
    assert!(r.checks().iter().all(|c| c.status == FAIL));
}

#[test]
fn clocks_that_differ_are_said() {
    for (ahead, status, words) in [
        (60, OK, "60 seconds ahead of"),
        (-61, WARN, "61 seconds behind"),
        (3600, WARN, "time zone"),
        (-3601, FAIL, "control commands are refused"),
        (i64::MIN, FAIL, "control commands are refused"),
    ] {
        says(
            &tested(vec![("192.168.1.20", works(ahead))]),
            CLOCK,
            status,
            words,
        );
    }
}

/// Each end of a dial, by the text that `state.json` has too: the check that
/// it belongs to, and something that only its text or fix says.
#[test]
fn each_problem_has_its_check_and_its_fix() {
    let t = Setup::accepted();
    let rules = mac(&t);
    let other = Other {
        name: "mac",
        rules: &rules,
        own: "pc",
        listen: &[],
        fingerprint: None,
    };
    let unknown = format!("code=unknown-certificate fingerprint={FP2}");
    for (problem, id, words) in [
        ("code=no-own-address", REACHABLE, "cq-bridge listen --add"),
        (
            "code=connect problem=\"connection refused\"",
            REACHABLE,
            "start the bridge: cq-bridge run",
        ),
        ("code=connect problem=\"timed out\"", REACHABLE, "firewall"),
        (
            "code=connect problem=\"host unreachable\"",
            REACHABLE,
            "firewall",
        ),
        (
            "code=connect problem=\"address not available\"",
            REACHABLE,
            "its own address",
        ),
        (
            "code=connect problem=\"permission denied\"",
            REACHABLE,
            "permission denied",
        ),
        (&unknown, FINGERPRINT, MAC_KEY),
        (
            "code=unknown-certificate fingerprint=SHA256:12; calc",
            FINGERPRINT,
            "has another key than",
        ),
        (&unknown, FINGERPRINT, "do not add it"),
        ("code=bad-proof", FINGERPRINT, "does not prove"),
        (
            "code=no-common-group",
            KEY_EXCHANGE,
            "update the older cq-bridge",
        ),
        ("code=not-tls", KEY_EXCHANGE, "does not speak the protocol"),
        ("code=slow", KEY_EXCHANGE, "did not answer in time"),
        (
            "code=certificate-refused",
            ACCEPTS_US,
            "cq-bridge computer key pc --add",
        ),
        ("code=removed by=other", ACCEPTS_US, "no longer in force"),
        (
            "code=address by=other",
            ACCEPTS_US,
            "cq-bridge computer address pc --add",
        ),
        ("code=rules by=other", ACCEPTS_US, "cq-bridge doctor on mac"),
        ("code=limit by=other", ACCEPTS_US, "wait a minute"),
        ("code=stopping by=other", ACCEPTS_US, "about to stop"),
        (
            "code=protocol by=other",
            ACCEPTS_US,
            "update the older cq-bridge",
        ),
        (
            "code=lost problem=\"connection reset\"",
            ACCEPTS_US,
            "without a word",
        ),
        ("code=something new", ACCEPTS_US, "code=something new"),
    ] {
        let found = other.blame("192.168.1.20", problem, false);
        assert_eq!(found.id, id, "{problem}");
        let text = format!("{} {}", found.detail, found.fix);
        assert!(text.contains(words), "{problem}: {text}");
        assert!(
            text.chars().count() < 1100 && found.fix.chars().count() < 600,
            "{text}"
        );
    }
    for problem in ["fingerprint=SHA256:12; calc", "fingerprint=", ""] {
        let found = other.blame(
            "192.168.1.20",
            &format!("code=unknown-certificate {problem}"),
            false,
        );
        assert!(!format!("{} {}", found.detail, found.fix).contains("--add"));
        assert!(!format!("{} {}", found.detail, found.fix).contains("calc"));
    }
    let lost = other.blame("192.168.1.20", "code=lost problem=\"x\"", true);
    assert!(lost.detail.contains("had seen the key"), "{}", lost.detail);
    assert_eq!(other.blame("", "code=slow", true).id, ACCEPTS_US);
}

/// A laptop that has changed its network has an address in the rules.
#[test]
fn an_own_address_that_is_not_here_is_not_one_that_is_missing() {
    let t = Setup::accepted();
    let rules = mac(&t);
    let own = ["192.168.1.10", "fd00::10"].map(|a| parse(a).unwrap());
    let fix = |listen, address| {
        let other = Other {
            name: "mac",
            rules: &rules,
            own: "pc",
            listen,
            fingerprint: None,
        };
        let found = other.blame(address, "code=no-own-address", false);
        (found.detail, found.fix)
    };
    for (address, mine, other) in [
        ("192.168.1.20", "(192.168.1.10)", &own[1..]),
        ("fd00::20", "(fd00::10)", &own[..1]),
    ] {
        let (detail, how) = fix(&own, address);
        assert!(detail.contains(mine), "{detail}");
        assert!(how.contains("under This computer"), "{how}");
        let (detail, how) = fix(other, address);
        assert!(detail.contains("no address in its listen.addresses"));
        assert!(how.contains("listen --add"), "{how}");
    }
}

/// What the state of a running bridge shows about the Mac.
fn told(change: impl FnOnce(&mut state::Computer)) -> Report {
    let t = Setup::accepted();
    let mut state = example();
    change(state.computers.get_mut("mac").unwrap());
    state.updated = cq::timefmt::now().into();
    let mut r = Report::new("test", "1");
    let files = t.read();
    running(&mut r, &t.root(), &Ok(state), &files, &Scope { only: None });
    r
}

#[test]
fn the_state_of_a_running_bridge_is_read_out() {
    let r = told(|_| {});
    assert!(r.checks().iter().all(|c| c.status == OK), "{}", r.text());
    says(&r, CONNECTION, OK, "in both directions");
    let r = told(|c| (c.incoming, c.outgoing) = (false, false));
    says(&r, CONNECTION, OK, "normal when there is nothing to send");
    let r = told(|c| *c = state::Computer::default());
    says(&r, CONNECTION, WARN, "no contact since");
    says(&r, ACCEPTS_US, WARN, "not tried yet");
    assert!(all(&r, KEY_EXCHANGE).is_empty());

    let dial = |problem: &str| {
        Some(state::Dial {
            time: time("2026-12-31T09:00:00Z"),
            address: Some("192.168.1.20".to_owned()),
            problem: Some(problem.to_owned()),
        })
    };
    // The last contact of the example came after that.
    let r = told(|c| c.last_dial = dial("code=certificate-refused"));
    says(&r, ACCEPTS_US, WARN, "does not accept the key");
    says(&r, ACCEPTS_US, WARN, "has connected to this one since then");
    assert!(!r.failed(), "{}", r.text());
    let told = |change: &dyn Fn(&mut state::Computer)| {
        told(|c| {
            c.last_contact = None;
            change(c);
        })
    };
    let r = told(&|c| c.last_dial = dial("code=certificate-refused"));
    says(&r, ACCEPTS_US, FAIL, "does not accept the key");
    let r = told(&|c| c.last_dial = dial("code=no-common-group"));
    assert_eq!(one(&r, KEY_EXCHANGE).status, FAIL);
    // Every session can write in the state.
    let r = told(&|c| c.last_dial = dial("code=x\nFAIL  forged"));
    assert!(!r.text().contains("\nFAIL  forged"), "{}", r.text());
    let r = told(&|c| {
        let address = Some("; calc".to_owned());
        c.last_dial = dial("code=slow").map(|d| state::Dial { address, ..d });
    });
    assert!(!r.text().contains("calc"), "{}", r.text());
}

#[test]
fn a_port_that_the_bridge_does_not_have_is_a_fail() {
    let t = Setup::accepted();
    let mut state = example();
    state.updated = cq::timefmt::now().into();
    state.listening[0].problem = Some("in use".to_owned());
    state.computers = BTreeMap::new();
    let mut r = Report::new("test", "1");
    let scope = Scope { only: None };
    running(&mut r, &t.root(), &Ok(state.clone()), &t.read(), &scope);
    says(&r, PORT, FAIL, "in use");
    says(&r, PORT, FAIL, "cq-bridge set computers.pc.port PORT");
    says(&r, CONNECTION, WARN, "does not know this computer");
    state.listening.clear();
    let mut r = Report::new("test", "1");
    running(&mut r, &t.root(), &Ok(state), &t.read(), &scope);
    says(&r, PORT, WARN, "listens on no address");
    for kind in [ErrorKind::AddrInUse, ErrorKind::PermissionDenied] {
        assert!(no_port(kind, 1, &t.read()).contains("cq-bridge set listen.port PORT"));
    }
    assert_eq!(
        no_port(ErrorKind::AddrNotAvailable, 1, &t.read()),
        SEE_ADDRESSES
    );
}

/// Several computers that take the connection and say nothing need the time
/// of one, and each has its own answer.
#[test]
fn computers_that_say_nothing_are_tested_at_the_same_time() {
    let silent: Vec<TcpListener> = (0..10)
        .map(|_| TcpListener::bind("127.0.0.1:0").unwrap())
        .collect();
    let t = Setup::accepted();
    let mut rules = t.read().in_force.unwrap();
    let home = Address::parse("127.0.0.1", cfg!(windows)).unwrap();
    rules.listen.addresses = vec![home.clone()];
    let names: Vec<ComputerName> = (0..10)
        .map(|n| ComputerName::try_from(format!("c{n}")).unwrap())
        .collect();
    let all: Vec<Computer> = silent
        .iter()
        .map(|l| Computer {
            addresses: vec![home.clone()],
            port: l.local_addr().unwrap().port(),
            ..mac(&t)
        })
        .collect();
    let computers: Vec<(&ComputerName, &Computer)> = names.iter().zip(&all).collect();
    let start = Instant::now();
    let found = test(&rules, &Side::new().identity(), &computers);
    // Each waits 10 seconds after the connection, so one after the other
    // takes 100 seconds on every computer. A busy one has time for the rest.
    assert!(
        start.elapsed() < Duration::from_secs(60),
        "{:?}",
        start.elapsed()
    );
    assert_eq!(found.len(), 10);
    for (_, tested) in &found {
        let failure = tested[0].1.result.as_ref().unwrap_err();
        assert_eq!(failure.to_string(), "code=slow");
    }
}
