//! The live check, for an open connection that nobody has told about a change
//! (`docs/BRIDGE.md`, section 5.4).

use std::sync::Arc;

use super::setup::*;
use crate::net::access::{Access, Peer};
use crate::net::fixtures::Side;
use crate::net::socket::Ending;
use crate::net::{About, Direction, Link, State};
use crate::values::Address;
use crate::wire::{CloseReason, Purpose};

#[test]
fn the_live_check_looks_at_everything_that_is_in_force() {
    let (pc, mac) = (Side::new(), Side::new());
    let open = |purpose, direction| {
        let mut state = State {
            access: Some(Arc::new(access(&[("mac", peer(&mac, 9))]))),
            identity: Some(Arc::new(pc.identity())),
            ..State::default()
        };
        let link = Link {
            about: About {
                direction,
                computer: name("mac"),
                purpose,
                address: "127.0.0.1".parse().unwrap(),
            },
            fingerprint: mac.pin(),
            own: "127.0.0.1:5".parse().unwrap(),
            other: "127.0.0.1:9".parse().unwrap(),
            identity: Arc::new(pc.identity()),
        };
        state.links.insert(1, link);
        state.endings.insert(1, Ending::default());
        let computer = state.computers.entry(name("mac")).or_default();
        if purpose == Purpose::Queue {
            *computer.live_mut(direction) = Some(1);
        }
        state
    };
    type Change = fn(&mut State);
    fn rules(state: &mut State) -> &mut Access {
        Arc::get_mut(state.access.as_mut().unwrap()).unwrap()
    }
    fn mac_of(state: &mut State) -> &mut Peer {
        rules(state).computers.get_mut(&name("mac")).unwrap()
    }
    let changes: [(Change, CloseReason); 8] = [
        (|s| s.is_stopping = true, CloseReason::Stopping),
        (|s| s.access = None, CloseReason::Rules),
        (|s| rules(s).computers.clear(), CloseReason::Removed),
        (|s| mac_of(s).fingerprints.clear(), CloseReason::Removed),
        (|s| mac_of(s).addresses.clear(), CloseReason::Address),
        (
            |s| rules(s).own = vec![address("127.0.0.2")],
            CloseReason::Stopping,
        ),
        (|s| s.identity = None, CloseReason::Stopping),
        (
            |s| s.endings[&1].end(CloseReason::Limit),
            CloseReason::Limit,
        ),
    ];
    for purpose in [Purpose::Queue, Purpose::Test] {
        for direction in [Direction::In, Direction::Out] {
            assert_eq!(open(purpose, direction).not_live(1), None);
            assert_eq!(
                open(purpose, direction).not_live(2),
                Some(CloseReason::Replaced)
            );
            for (change, reason) in changes {
                let mut state = open(purpose, direction);
                change(&mut state);
                assert_eq!(state.not_live(1), Some(reason));
            }
            // A test connection is never the live one.
            let mut state = open(purpose, direction);
            let computer = state.computers.get_mut(&name("mac")).unwrap();
            *computer.live_mut(direction) = Some(2);
            let replaced = (purpose == Purpose::Queue).then_some(CloseReason::Replaced);
            assert_eq!(state.not_live(1), replaced);
        }
    }
    let mut state = open(Purpose::Queue, Direction::Out);
    mac_of(&mut state).port = 10;
    assert_eq!(state.not_live(1), Some(CloseReason::Address));

    // An interface that does not exist, in the form that is no number.
    for direction in [Direction::In, Direction::Out] {
        let mut state = open(Purpose::Queue, direction);
        mac_of(&mut state).addresses = vec![Address::parse("fe80::1%gone9", false).unwrap()];
        let links = &mut state.links;
        links.get_mut(&1).unwrap().other = "[fe80::1%7]:9".parse().unwrap();
        assert_eq!(state.not_live(1), Some(CloseReason::Stopping));
        let links = &mut state.links;
        links.get_mut(&1).unwrap().other = "[fe80::2%7]:9".parse().unwrap();
        assert_eq!(state.not_live(1), Some(CloseReason::Address));
    }
}
