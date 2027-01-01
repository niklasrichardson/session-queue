//! What the steps of section 2.5 do with the two files in the queue root when
//! these are full.

use std::fs;

mod first_use;

use cq::bridge::aliases::{Computer, State};
use cq::bridge::history::{History, Removed};
use cq::bridge::values::{ComputerName, Registration};
use cq::bridge::{Record, file_bytes};
use cq::error::exit;
use cq::faults::Disk;
use cq::remote::clean;
use cq::root::Root;

use super::Known;
use crate::change::{self, Change, Removal};
use crate::fixtures::{Setup, edit};
use crate::update::tests::{Owner, STEPS};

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

/// Fill the history of `setup`, which was updated, with removed sessions.
pub(crate) fn fill_history(setup: &Setup) -> History {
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
    // What is left would do for a session with a reserved name.
    for n in 0..(LIMIT - file_bytes(&history).len()) / 40 {
        history.reserved.insert(format!("nas-{n:0>27}"));
    }
    let bridge = setup.bridge();
    bridge.write(&bridge.names(), &history).unwrap();
    history
}

/// `bridge.toml` without `name`, a session or a computer, and its rules.
fn without(pc: &str, name: &str) -> String {
    let names = [format!("\"{name}"), format!(".{name}")];
    let blocks = pc.split("\n\n");
    let rest = blocks.filter(|b| !names.iter().any(|n| b.contains(n)));
    rest.collect::<Vec<_>>().join("\n\n")
}

/// The full file stays as it is, so it goes on to protect.
#[test]
fn a_full_history_takes_no_new_name_and_loses_none() {
    let setup = Setup::accepted();
    setup.update().unwrap();
    let list = setup.list();
    let history = fill_history(&setup);
    setup.write_edited(&with_new_sessions(&setup.pc()));
    let e = setup.update().err().unwrap();
    assert_eq!(e.code, exit::ERROR, "{e}");
    for part in [
        "names.json: it is full",
        "Do not move it away",
        "The removals are saved",
    ] {
        assert!(e.message.contains(part), "{part}: {e}");
    }
    assert!(setup.history() == history && setup.list() == list);

    // Without the new names it goes on.
    setup.write_edited(&setup.pc());
    assert!(setup.update().unwrap().in_force.is_some());
    assert!(setup.history() == history);
}

/// `removed` has no access any more, and `cq` and every later update know it.
/// The history is still `full`, with the new stamp.
fn assert_ended(setup: &Setup, full: &History, removed: &[Registration], what: &str) {
    let accepted = setup.read_accepted();
    let history = setup.history();
    let stamped = History {
        accepted: accepted.stamp.clone(),
        ..full.clone()
    };
    assert!(history == stamped, "{what}");
    let known = Known::read(&setup.bridge()).unwrap();
    assert!(
        removed.iter().all(|r| known.history.is_removed(r)),
        "{what}"
    );
    let list = setup.list();
    assert!(list.reserved.iter().eq(&full.reserved), "{what}");
    let active = list.aliases.values().filter(|a| a.state == State::Active);
    assert_eq!(active.count(), accepted.sessions.len(), "{what}");
    for a in list.aliases.values() {
        let gone = a.registration.as_ref().is_some_and(|r| removed.contains(r));
        assert_eq!(gone, a.state == State::Removed, "{what}");
    }
}

/// Else a computer that lost its access would stop the queue for good.
#[test]
fn a_removal_ends_with_a_full_history() {
    let setup = Setup::accepted();
    setup.update().unwrap();
    let builder = setup.read_accepted().sessions["mac-builder"].clone();
    let builder = [builder.registration.unwrap()];
    let full = fill_history(&setup);
    setup.write_edited(&without(&setup.pc(), "mac-builder"));
    for step in STEPS {
        let disk = Disk::watch();
        let ended = disk.crash_after(step, || setup.update());
        assert!(ended.is_none(), "{step}");
        disk.power_cut();
    }
    assert!(setup.update().unwrap().in_force.is_some());
    assert_ended(&setup, &full, &builder, "by hand");

    let accepted = setup.read_accepted();
    let computers = accepted.computers.values().map(|c| &c.registration);
    let sessions = accepted.sessions.values().map(|s| &s.registration);
    let rest = computers.chain(sessions).flatten().chain(&builder);
    let removed: Vec<Registration> = rest.cloned().collect();
    let computer = Removal::Computer("mac".to_owned().try_into().unwrap());
    let command = |removal| change::run(&setup.settings(), None, &Change::Remove(removal));
    command(computer).unwrap();
    assert_ended(&setup, &full, &removed, "by a command");
}

#[test]
fn a_removal_ends_with_a_full_history_and_a_broken_file() {
    let setup = Setup::accepted();
    setup.update().unwrap();
    let builder = setup.read_accepted().sessions["mac-builder"].clone();
    let builder = [builder.registration.unwrap()];
    let full = fill_history(&setup);
    setup.write_edited("format = ");
    let removal = Change::Remove(Removal::Session("mac-builder".to_owned()));
    change::run(&setup.settings(), None, &removal).unwrap();
    assert_ended(&setup, &full, &builder, "bridge.toml is broken");
}

/// `cq remote clean` too. It does not change `bridge.toml`, so there the
/// computer is a new one, and for a new one there is no room.
#[test]
fn a_clean_ends_with_a_full_history() {
    let setup = Setup::accepted();
    setup.update().unwrap();
    let mac = setup
        .read_accepted()
        .computers
        .into_values()
        .next()
        .unwrap();
    let mac = mac.registration.unwrap();
    let full = fill_history(&setup);
    clean(&Root::at(setup.root()), &mut Owner, "mac").unwrap();
    assert!(setup.history() == full);
    let known = Known::read(&setup.bridge()).unwrap();
    assert!(known.history.is_removed(&mac));
    assert!(setup.read().in_force.unwrap().computers.is_empty());

    let e = setup.update().err().unwrap();
    for part in ["names.json: it is full", "take them out of it by hand"] {
        assert!(e.message.contains(part), "{part}: {e}");
    }
    assert!(setup.read_accepted().computers.is_empty());
    setup.write_edited(&without(&setup.pc(), "mac"));
    assert!(setup.update().unwrap().in_force.is_some());
    let known = Known::read(&setup.bridge()).unwrap();
    assert!(known.history.is_removed(&mac));
    assert!(setup.history().reserved == full.reserved);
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
