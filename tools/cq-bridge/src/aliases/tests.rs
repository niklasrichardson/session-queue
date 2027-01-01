//! What the steps of section 2.5 do with the two files in the queue root when
//! these are full.

use std::fs;

mod first_use;

use cq::bridge::aliases::{Computer, State};
use cq::bridge::history::Removed;
use cq::bridge::values::{ComputerName, Registration};
use cq::bridge::{Record, file_bytes};
use cq::error::exit;

use crate::fixtures::{Setup, edit};

/// The most bytes of a file in `bridge/`.
const LIMIT: usize = 4 * 1024 * 1024;

/// `pc` with 20 more sessions. They take more room than `fill` leaves.
fn with_new_sessions(pc: &str) -> String {
    let new = (0..20).map(|n| {
        format!("[sessions.mac-new{n}]\ncomputer = \"mac\"\nremote_name = \"new{n}\"\n\n")
    });
    edit(pc, "[scopes]", &(new.collect::<String>() + "[scopes]"))
}

/// Add number 0, 1 and so on to `record` with `add`, until one more would not
/// fit in its file. Each takes the same room.
fn fill<T: Record>(record: &mut T, add: impl Fn(&mut T, usize)) {
    add(record, 0);
    let one = file_bytes(record).len();
    add(record, 1);
    let each = file_bytes(record).len() - one;
    (2..=(LIMIT - one) / each).for_each(|n| add(record, n));
    let left = LIMIT - file_bytes(record).len();
    assert!(left < each, "{left}");
}

/// The full file stays as it is, so it goes on to protect.
#[test]
fn a_full_history_takes_no_new_name_and_loses_none() {
    let setup = Setup::accepted();
    setup.update().unwrap();
    let list = setup.list();
    let mac = list.computers.values().next().unwrap();
    let mac = mac.registration.clone().unwrap();
    let mut history = setup.history();
    fill(&mut history, |history, n| {
        let alias = format!("mac-{n:0>28}");
        history.reserved.insert(alias.clone());
        let registration = Registration::try_from(format!("{mac}-f{n:0>31}")).unwrap();
        let removed = Removed {
            computer: "mac".to_owned().try_into().unwrap(),
            alias: Some(alias),
        };
        history.removed.insert(registration, removed);
    });
    let bridge = setup.bridge();
    bridge.write(&bridge.names(), &history).unwrap();
    setup.write_edited(&with_new_sessions(&setup.pc()));
    let e = setup.update().err().unwrap();
    assert_eq!(e.code, exit::ERROR, "{e}");
    for part in [
        "names.json: it is full",
        "Do not move it away",
        "Nothing is in force now",
    ] {
        assert!(e.message.contains(part), "{part}: {e}");
    }
    assert!(setup.history() == history && setup.list() == list);

    // Without the new names it goes on.
    setup.write_edited(&setup.pc());
    assert!(setup.update().unwrap().in_force.is_some());
    assert!(setup.history() == history);
}

/// The way out that the error names: the history has everything that must
/// stay.
#[test]
fn a_full_list_is_made_again_from_the_history() {
    let setup = Setup::accepted();
    setup.update().unwrap();
    setup.mark_removed("mac-builder");
    let mut list = setup.list();
    let builder = list.aliases["mac-builder"].registration.clone().unwrap();
    let old = Computer {
        registration: None,
        state: State::Removed,
        ..list.computers.values().next().unwrap().clone()
    };
    fill(&mut list, |list, n| {
        let name = ComputerName::try_from(format!("old{n:0>5}")).unwrap();
        list.computers.insert(name, old.clone());
    });
    let bridge = setup.bridge();
    bridge.write(&bridge.remotes(), &list).unwrap();

    setup.write_edited(&with_new_sessions(&setup.pc()));
    let e = setup.update().err().unwrap();
    assert_eq!(e.code, exit::ERROR, "{e}");
    for part in ["remotes.json: it is full", "Move only remotes.json out of"] {
        assert!(e.message.contains(part), "{part}: {e}");
    }
    assert!(setup.list() == list);

    fs::rename(bridge.remotes(), setup.root().join("remotes.old")).unwrap();
    let in_force = setup.update().unwrap().in_force.unwrap();
    assert!(!in_force.is_alias("mac-builder"));
    let again = setup.list();
    assert_eq!(again.computers.len(), 1);
    assert!(list.reserved.iter().all(|r| again.reserved.contains(r)));
    assert!(setup.history().is_removed(&builder));
}
