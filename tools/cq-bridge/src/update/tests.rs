use std::io;

use cq::ask::Terminal;
use cq::bridge::aliases::BRIDGE_NAME;
use cq::bridge::history::{History, Stamp};
use cq::error::exit;
use cq::faults::{Disk, Step};
use cq::message::MsgType;
use cq::remote::clean;

use super::*;
use crate::fixtures::{COPY, ROOT, Setup, as_accepted, edit, edited};
use crate::force::tests::{plain, rows};

const NEW_SESSION: &str =
    "[sessions.mac-new]\ncomputer = \"mac\"\nremote_name = \"new\"\n\n[scopes]";
/// Every durable step, in order.
pub(crate) const STEPS: [&str; 3] = ["update.accepted", "update.history", "update.list"];

/// The owner, who types the name of the computer.
pub(crate) struct Owner;

impl Terminal for Owner {
    fn is_there(&self) -> bool {
        true
    }

    fn show(&mut self, _: &str) -> io::Result<()> {
        Ok(())
    }

    fn read_line(&mut self) -> io::Result<String> {
        Ok("mac\n".to_owned())
    }
}

fn clean_mac(setup: &Setup) {
    clean(&Root::at(setup.root()), &mut Owner, "mac").unwrap();
}

/// `pc` without the session `mac-builder` and its rules.
fn without_builder(pc: &str) -> String {
    let text = edit(
        pc,
        "[sessions.mac-builder]\ncomputer = \"mac\"\nremote_name = \"builder\"\n",
        "",
    );
    let blocks: Vec<&str> = text.split("\n\n").collect();
    let stays = |b: &&&str| !b.contains("\"mac-builder\"");
    let text: Vec<&str> = blocks.iter().filter(stays).copied().collect();
    text.join("\n\n")
}

fn with_new_session(pc: &str) -> String {
    edit(pc, "[scopes]", NEW_SESSION)
}

fn state(setup: &Setup, alias: &str) -> State {
    setup.list().aliases[alias].state
}

/// The registration of each alias in force.
fn in_force(setup: &Setup) -> Vec<String> {
    let rules = setup.read().in_force.expect("something is in force");
    rules.sessions.keys().cloned().collect()
}

/// What `update` makes of the setup, on a copy of the same content that no
/// crash or failure has touched.
fn assert_finished(setup: &Setup, builder: &str) {
    assert!(setup.update().unwrap().in_force.is_some());
    assert_eq!(in_force(setup), ["mac-admin"]);
    assert!(!setup.read_accepted().sessions.contains_key("mac-builder"));
    assert_eq!(state(setup, "mac-builder"), State::Removed);
    assert_eq!(state(setup, "mac-admin"), State::Active);
    let history = setup.history();
    assert!(history.removed.keys().any(|r| r.as_str() == builder));
    assert!(history.reserved.contains("mac-builder"));
    assert!(setup.list().reserved.iter().eq(&history.reserved));
}

/// Everything was in force and published. Then `mac-builder` was taken out of
/// `bridge.toml`. Also returns its registration.
fn removal() -> (Setup, String) {
    let setup = Setup::accepted();
    setup.update().unwrap();
    let builder = setup.list().aliases["mac-builder"].registration.clone();
    setup.write_edited(&without_builder(&setup.pc()));
    (setup, builder.unwrap().as_str().to_owned())
}

#[test]
fn the_first_update_publishes_what_is_in_force() {
    let setup = Setup::accepted();
    setup.write_edited(&with_new_session(&setup.pc()));
    let files = setup.update().unwrap();
    let rules = files.in_force.unwrap();
    let list = setup.list();

    assert_eq!(list.written_by, THIS_BRIDGE);
    let reserved = [BRIDGE_NAME, "mac-admin", "mac-builder", "mac-new"];
    assert_eq!(list.reserved, reserved);
    let (name, mac) = list.computers.first_key_value().unwrap();
    assert_eq!((name.as_str(), mac.state), ("mac", State::Active));
    assert_eq!(mac.registration, rules.computers[name].registration);
    assert!(mac.registration.is_some());
    for alias in ["mac-admin", "mac-builder"] {
        let listed = &list.aliases[alias];
        assert_eq!(listed.state, State::Active);
        assert_eq!(listed.registration, rules.sessions[alias].registration);
    }
    let new = &list.aliases["mac-new"];
    assert_eq!((new.state, &new.registration), (State::Prepared, &None));

    // Only what starts at a session on this computer.
    assert!(!list.outgoing.is_empty() && !list.outgoing_control.is_empty());
    for (from, to) in list
        .outgoing
        .iter()
        .map(|r| (&r.from, &r.to))
        .chain(list.outgoing_control.iter().map(|r| (&r.from, &r.target)))
    {
        assert_eq!(from, "queue-admin");
        assert!(to.starts_with("mac"), "{to}");
    }
    let history = setup.history();
    assert!(history.reserved.iter().eq(&list.reserved));
    assert!(history.removed.is_empty());

    // Again: the same content.
    let before = setup.content();
    setup.update().unwrap();
    assert!(setup.content() == before);
}

#[test]
fn each_row_is_saved_as_a_removal() {
    for (narrow, wide, change) in rows() {
        let setup = Setup::new();
        let root = setup.root().display().to_string().replace('\\', "/");
        let here = |text: &str| edit(text, &format!("\"{ROOT}\""), &format!("\"{root}\""));
        let (narrow, wide) = (here(&narrow), here(&wide));
        setup.write_edited(&wide);
        setup.write_accepted(&wide);
        setup.update().unwrap();
        setup.write_edited(&narrow);
        setup.update().unwrap();

        let want = plain(edited(&narrow));
        let mut saved = plain(setup.read_accepted());
        saved.scopes = want.scopes.clone();
        assert!(same_access(&saved, &want), "{change}");
        setup.list();

        // Putting the old text back gives nothing back.
        setup.write_edited(&wide);
        setup.update().unwrap();
        let rules = setup.read().in_force.unwrap();
        assert!(same_access(&plain(rules), &want), "{change}");
    }
}

#[test]
fn nothing_is_written_when_a_file_cannot_be_used() {
    let setup = Setup::new();
    setup.write_edited(&setup.pc());
    setup.update().unwrap();
    let missing = |setup: &Setup| {
        let before = setup.content();
        let files = setup.update().unwrap();
        assert!(files.in_force.is_none());
        assert!(setup.content() == before);
    };
    // Nothing was ever accepted.
    missing(&setup);
    assert!(!setup.root().join("bridge").exists());

    let setup = Setup::accepted();
    setup.update().unwrap();
    setup.write_edited("format = 1\n");
    missing(&setup);
    setup.write_edited(&without_builder(&setup.pc()));
    setup.write_accepted_raw("format = 1\n");
    missing(&setup);
}

#[test]
fn a_removed_session_never_comes_back_with_its_registration() {
    let (setup, builder) = removal();
    let old_copy = as_accepted(&setup.pc());
    assert_finished(&setup, &builder);

    // Back in bridge.toml it waits for a new accept.
    setup.write_edited(&setup.pc());
    setup.update().unwrap();
    assert_eq!(in_force(&setup), ["mac-admin"]);
    let list = setup.list();
    let listed = &list.aliases["mac-builder"];
    assert_eq!(
        (listed.state, &listed.registration),
        (State::Prepared, &None)
    );

    // An old accepted copy is refused. Also with the revision raised by hand,
    // the registration stays out.
    setup.write_accepted_raw(&old_copy);
    assert_not_followed(&setup, "the accepted copy is out of date");
    setup.raise_revision();
    assert_eq!(in_force(&setup), ["mac-admin"]);
    setup.update().unwrap();
    assert_eq!(state(&setup, "mac-builder"), State::Prepared);
    assert!(!setup.read_accepted().sessions.contains_key("mac-builder"));
}

/// Exit 5, nothing in force, and no file is changed.
fn assert_not_followed(setup: &Setup, text: &str) {
    let before = setup.content();
    let files = setup.read();
    assert!(files.in_force.is_none() && files.overlap.is_none());
    let e = setup.update().err().expect("refused");
    assert_eq!(e.code, exit::REFUSED, "{e:?}");
    assert!(e.message.contains(text), "{e:?}");
    assert!(setup.content() == before);
}

fn revision(setup: &Setup) -> u64 {
    let own = setup.read_accepted().stamp.unwrap();
    assert_eq!(setup.history().accepted, Some(own.clone()));
    own.revision
}

#[test]
fn an_older_accepted_copy_is_refused() {
    let setup = Setup::new();
    let stolen = "SHA256:0333A93252A5DAC820A4B8F3D13BE337E9DE4891636FE00C570F2316CFE9AA34";
    let two = edit(
        &setup.pc(),
        "fingerprints = [\"",
        &format!("fingerprints = [\"{stolen}\", \""),
    );
    setup.write_edited(&two);
    setup.write_accepted(&two);
    setup.update().unwrap();
    setup.update().unwrap();
    // Written again as it was, so nothing newer.
    assert_eq!(revision(&setup), 1);
    let old_copy = std::fs::read_to_string(setup.accepted_path()).unwrap();

    setup.write_edited(&setup.pc());
    setup.update().unwrap();
    assert_eq!(revision(&setup), 2);
    let good_copy = std::fs::read_to_string(setup.accepted_path()).unwrap();

    // The registration of the computer is the same in both copies.
    setup.write_edited(&two);
    setup.write_accepted_raw(&old_copy);
    assert_not_followed(&setup, "it has revision 1, and names.json has 2");
    setup.write_accepted_raw(&good_copy);
    let files = setup.update().unwrap();
    for (name, c) in files.in_force.unwrap().computers {
        assert_eq!(c.fingerprints.len(), 1, "{name}");
    }
    assert_eq!(revision(&setup), 2);
}

/// Each would take out of its copy what the other one does not have.
#[test]
fn a_second_settings_folder_changes_nothing() {
    let setup = Setup::accepted();
    setup.update().unwrap();
    let first = std::fs::read_to_string(setup.accepted_path()).unwrap();
    let second = first.replace(COPY, &"e".repeat(32));
    setup.write_accepted_raw(&second);
    setup.write_edited(&without_builder(&setup.pc()));
    assert_not_followed(&setup, "another settings folder manages this queue");

    setup.write_edited(&setup.pc());
    setup.write_accepted_raw(&first);
    assert_eq!(setup.update().unwrap().in_force.unwrap().sessions.len(), 2);
}

/// Two settings folders have two rules locks, so the lock of the alias list
/// decides.
#[test]
fn a_second_settings_folder_at_the_same_time_loses() {
    let setup = Setup::accepted();
    let bridge = setup.bridge();
    let disk = Disk::watch();
    disk.at(Step::Renamed, &setup.accepted_path(), move || {
        let other = History {
            accepted: Some(Stamp::first().unwrap()),
            ..History::default()
        };
        bridge.make_durable(&[]).unwrap();
        bridge.write(&bridge.names(), &other).unwrap();
        Ok(())
    });
    let e = setup.update().err().expect("refused");
    assert_eq!(e.code, exit::REFUSED, "{e:?}");
    assert!(!setup.bridge().remotes().exists());
}

/// How `while_not_compared` keeps the queue from being read.
const WAYS: [&str; 3] = ["root", "remotes.json", "names.json"];

/// Run `update` with `text` in `bridge.toml` while `away` cannot be read.
/// Then it is back, and so is a `bridge.toml` with the real queue root.
fn while_not_compared(setup: &Setup, text: &str, away: &str) {
    let root = setup.root();
    let hidden = root.with_extension("hidden");
    setup.write_edited(text);
    if away == "root" {
        // bridge.toml must name a queue that is there.
        let root_text = root.display().to_string().replace('\\', "/");
        let other = format!("{root_text}-2");
        Root::at(other.clone().into()).init().unwrap();
        setup.write_edited(&text.replace(&root_text, &other));
        std::fs::rename(&root, &hidden).unwrap();
        let files = setup.update().unwrap();
        assert!(files.in_force.is_none() && !files.accepted_root.is_empty());
        std::fs::rename(&hidden, &root).unwrap();
        setup.write_edited(text);
    } else {
        let path = root.join("bridge").join(away);
        std::fs::rename(&path, &hidden).unwrap();
        std::fs::create_dir(&path).unwrap();
        let e = setup.update().err().expect("it cannot be read");
        assert_eq!(e.code, exit::ERROR, "{e:?}");
        std::fs::remove_dir(&path).unwrap();
        std::fs::rename(&hidden, &path).unwrap();
    }
}

fn stamp(setup: &Setup) -> (u64, bool) {
    let copy = setup.read_accepted();
    (copy.stamp.unwrap().revision, copy.uncompared)
}

/// A correct setup must work, and the revision rises once.
#[test]
fn a_removal_that_was_saved_without_a_comparison_is_no_problem_later() {
    for away in WAYS {
        let (setup, builder) = removal();
        let text = without_builder(&setup.pc());
        while_not_compared(&setup, &text, away);
        assert_eq!(stamp(&setup), (1, true), "{away}");
        assert!(!setup.read_accepted().sessions.contains_key("mac-builder"));
        // Again, with nothing to take out.
        while_not_compared(&setup, &text, away);
        assert_eq!(stamp(&setup), (1, true), "{away}");

        assert_finished(&setup, &builder);
        assert_eq!((revision(&setup), stamp(&setup)), (2, (2, false)));
        setup.update().unwrap();
        assert_eq!(revision(&setup), 2);
    }
}

/// An old copy stays old, however many removals it takes meanwhile.
#[test]
fn an_old_copy_cannot_catch_up_without_a_comparison() {
    for away in WAYS {
        let (setup, _) = removal();
        let old_copy = std::fs::read_to_string(setup.accepted_path()).unwrap();
        setup.update().unwrap();
        assert_eq!(revision(&setup), 2);
        setup.write_accepted_raw(&old_copy);

        let mut text = setup.pc();
        for (old, new) in [
            (
                "[computers.mac]\n",
                "[computers.mac]\nlimits.max_waiting = 90\n",
            ),
            ("max_waiting = 90", "max_waiting = 80"),
            ("max_waiting = 80", "max_waiting = 70"),
        ] {
            text = edit(&text, old, new);
            while_not_compared(&setup, &text, away);
            assert_eq!(stamp(&setup), (1, true), "{away}");
        }
        let saved = setup.read_accepted();
        assert!(saved.sessions.contains_key("mac-builder"));
        assert!(saved.computers.values().all(|c| c.limits.max_waiting == 70));
        assert_not_followed(&setup, "it has revision 1, and names.json has 2");
    }
}

/// The mark goes before the history is written, so after every crash the
/// copy is as new as the history or newer.
#[test]
fn a_crash_while_the_mark_goes_leaves_a_copy_that_is_followed() {
    for step in STEPS {
        let (setup, builder) = removal();
        while_not_compared(&setup, &without_builder(&setup.pc()), "names.json");
        let disk = Disk::watch();
        assert!(disk.crash_after(step, || setup.update()).is_none());
        disk.power_cut();
        assert_eq!(stamp(&setup), (2, false), "{step}");
        assert_eq!(in_force(&setup), ["mac-admin"], "{step}");
        assert_finished(&setup, &builder);
        assert_eq!(revision(&setup), 2, "{step}");
    }
}

/// The alias is another session now, which the owner has not accepted.
#[test]
fn a_changed_remote_name_ends_the_old_registration() {
    let (setup, builder) = removal();
    let old_copy = as_accepted(&setup.pc());
    let renamed = edit(
        &setup.pc(),
        "remote_name = \"builder\"",
        "remote_name = \"other\"",
    );
    setup.write_edited(&renamed);
    setup.update().unwrap();
    let check = |setup: &Setup, remote_name: &str| {
        assert_eq!(in_force(setup), ["mac-admin"]);
        let saved = setup.read_accepted();
        assert!(!saved.sessions.contains_key("mac-builder"));
        let allow = saved.allow.iter().flat_map(|r| [&r.from, &r.to]);
        let control = saved.control.iter().flat_map(|r| [&r.from, &r.target]);
        assert!(allow.chain(control).all(|name| name != "mac-builder"));
        let listed = &setup.list().aliases["mac-builder"];
        assert_eq!(
            (listed.state, &listed.registration, &*listed.remote_name),
            (State::Prepared, &None, remote_name)
        );
        let history = setup.history();
        assert!(history.removed.keys().any(|r| r.as_str() == builder));
    };
    check(&setup, "other");

    // The old text and the old copy together.
    setup.write_edited(&setup.pc());
    setup.write_accepted_raw(&old_copy);
    assert_not_followed(&setup, "the accepted copy is out of date");
    setup.raise_revision();
    setup.update().unwrap();
    check(&setup, "builder");
}

#[test]
fn a_prepared_session_that_goes_keeps_its_name_reserved() {
    let setup = Setup::accepted();
    setup.write_edited(&with_new_session(&setup.pc()));
    setup.update().unwrap();
    setup.write_edited(&setup.pc());
    setup.update().unwrap();
    let list = setup.list();
    let listed = &list.aliases["mac-new"];
    assert_eq!(
        (listed.state, &listed.registration),
        (State::Removed, &None)
    );
    assert!(list.reserved.contains(&"mac-new".to_owned()));
    // It never had access, so it can come back as prepared.
    setup.write_edited(&with_new_session(&setup.pc()));
    setup.update().unwrap();
    assert_eq!(state(&setup, "mac-new"), State::Prepared);
}

#[test]
fn a_crash_after_each_step_leaves_less_access_and_the_next_run_finishes() {
    for (i, step) in STEPS.into_iter().enumerate() {
        for power_cut in [false, true] {
            let (setup, builder) = removal();
            let disk = Disk::watch();
            assert!(disk.crash_after(step, || setup.update()).is_none());
            if power_cut {
                disk.power_cut();
            }
            // The removal is saved after every step.
            assert!(!setup.read_accepted().sessions.contains_key("mac-builder"));
            let known = setup.history();
            let removed = known.removed.keys().any(|r| r.as_str() == builder);
            assert_eq!(removed, i >= 1, "{step}");
            let listed = state(&setup, "mac-builder");
            assert_eq!(listed == State::Removed, i >= 2, "{step}");

            setup.write_edited(&setup.pc());
            assert_eq!(in_force(&setup), ["mac-admin"], "{step}");
            setup.write_edited(&without_builder(&setup.pc()));
            assert_finished(&setup, &builder);
        }
    }
}

#[test]
fn a_crash_in_the_first_update_loses_nothing() {
    for step in STEPS {
        let setup = Setup::accepted();
        let disk = Disk::watch();
        assert!(disk.crash_after(step, || setup.update()).is_none());
        disk.power_cut();
        // With a history and no list, only `cq` refuses new names.
        assert_eq!(in_force(&setup).len(), 2, "{step}");
        setup.update().unwrap();
        assert_eq!(state(&setup, "mac-admin"), State::Active);
        assert_eq!(setup.history().reserved.len(), 3);
    }
}

fn fail_every_try(disk: &Disk, path: &Path) {
    for _ in 0..=fsutil::RETRIES {
        disk.at(Step::Rename, path, || {
            Err(io::ErrorKind::PermissionDenied.into())
        });
    }
}

#[test]
fn a_write_that_fails_changes_nothing_after_it() {
    let (setup, builder) = removal();
    let bridge = setup.bridge();
    let all = [setup.accepted_path(), bridge.names(), bridge.remotes()];
    let read = |paths: &[std::path::PathBuf]| -> Vec<Vec<u8>> {
        paths.iter().map(|p| std::fs::read(p).unwrap()).collect()
    };
    for (i, path) in all.iter().enumerate() {
        let before = read(&all[i..]);
        let disk = Disk::watch();
        fail_every_try(&disk, path);
        let e = setup.update().err().expect("the write failed");
        assert_eq!(e.code, exit::ERROR, "{e:?}");
        let name = path.file_name().unwrap().to_str().unwrap();
        assert!(e.message.contains(name), "{e:?}");
        assert_eq!(e.message.contains(NOT_SAVED), i == 0, "{e:?}");
        assert!(read(&all[i..]) == before);
    }
    assert_finished(&setup, &builder);
}

/// The new content is in place, and the program cannot know whether it lasts.
#[test]
fn a_write_that_may_not_last_is_an_error_and_is_done_again() {
    for file in 0..3 {
        let (setup, builder) = removal();
        let bridge = setup.bridge();
        let path = [setup.accepted_path(), bridge.names(), bridge.remotes()][file].clone();
        let disk = Disk::watch();
        disk.at(Step::Renamed, &path, || {
            Err(io::Error::other("flush failed"))
        });
        let e = setup.update().err().expect("it may not last");
        assert_eq!(e.code, exit::ERROR, "{e:?}");
        assert_eq!(e.message.contains(NOT_SAVED), file == 0, "{e:?}");

        // The next run finds the new content, and must not trust it.
        disk.at(Step::Renamed, &path, || {
            Err(io::Error::other("flush failed"))
        });
        let e = setup.update().err().expect("it may still not last");
        assert_eq!(e.code, exit::ERROR, "{e:?}");

        setup.update().unwrap();
        disk.power_cut();
        assert!(!setup.read_accepted().sessions.contains_key("mac-builder"));
        assert_eq!(state(&setup, "mac-builder"), State::Removed);
        assert_finished(&setup, &builder);
    }
}

/// `names.json` and the accepted copy are enough to make the list again.
#[test]
fn a_lost_or_damaged_list_is_repaired_from_the_history() {
    for damage in [None, Some("{\"format\": 1, \"reserved\": [\"mac-")] {
        let (setup, builder) = removal();
        setup.update().unwrap();
        let (before, history) = (setup.list(), setup.history());
        let path = setup.bridge().remotes();
        let word = match damage {
            None => {
                std::fs::remove_file(&path).unwrap();
                "remotes.json was missing"
            }
            Some(text) => {
                std::fs::write(&path, text).unwrap();
                "remotes.json was damaged"
            }
        };
        assert_repairs(&setup, word);
        let list = setup.list();
        assert_eq!(list.reserved, before.reserved);
        assert_eq!(list.aliases["mac-admin"], before.aliases["mac-admin"]);
        assert_eq!(list.outgoing, before.outgoing);
        // The names of what was removed stay, its entry does not.
        assert!(!list.aliases.contains_key("mac-builder"));
        assert_eq!(setup.history(), history);
        assert!(history.removed.keys().any(|r| r.as_str() == builder));
    }
}

/// `update` reports one repair, and the next one has nothing to report.
fn assert_repairs(setup: &Setup, text: &str) {
    let repairs = setup.update_noting().unwrap().repairs;
    assert_eq!(repairs.len(), 1, "{repairs:?}");
    assert!(repairs[0].contains(text), "{repairs:?}");
    assert!(setup.update_noting().unwrap().repairs.is_empty());
}

/// What cannot be read now may be good, so it is not made again.
#[test]
fn a_list_or_history_that_cannot_be_read_is_not_repaired() {
    for history in [false, true] {
        let (setup, builder) = removal();
        let bridge = setup.bridge();
        let path = if history {
            bridge.names()
        } else {
            bridge.remotes()
        };
        let good = std::fs::read(&path).unwrap();
        std::fs::remove_file(&path).unwrap();
        std::fs::create_dir(&path).unwrap();
        assert!(setup.read().in_force.is_none());
        let e = setup.update().err().expect("it cannot be read");
        assert_eq!(e.code, exit::ERROR, "{e:?}");
        assert!(path.is_dir());
        std::fs::remove_dir(&path).unwrap();
        std::fs::write(&path, good).unwrap();
        assert_finished(&setup, &builder);
    }
}

/// A session here got the name of an alias in force after the files were
/// read.
#[test]
fn an_inbox_with_the_name_of_an_alias_in_the_middle_of_an_update_is_seen() {
    let (setup, _) = removal();
    let before = setup.list();
    let disk = Disk::watch();
    let claimed = setup.root().join("inbox/mac-admin/.processing");
    disk.at(Step::Renamed, &setup.accepted_path(), move || {
        std::fs::create_dir_all(claimed)
    });
    let files = setup.update().unwrap();
    assert!(files.edited.is_err() && files.in_force.is_none());
    assert_eq!(setup.list(), before);
}

#[test]
fn a_damaged_list_without_a_history_is_refused() {
    let (setup, _) = removal();
    let bridge = setup.bridge();
    std::fs::remove_file(bridge.names()).unwrap();
    std::fs::write(bridge.remotes(), "{").unwrap();
    assert_refused(&setup, "to repair it from");
    assert_refused(&setup, "move remotes.json out of bridge/");

    // The way out. Nothing shows that there ever was a list.
    std::fs::remove_file(bridge.remotes()).unwrap();
    assert!(setup.update_noting().unwrap().repairs.is_empty());
    assert_eq!(setup.list().aliases.len(), 1);
}

/// Exit 5, and the queue stays as it is. The removal is saved all the same.
fn assert_refused(setup: &Setup, text: &str) {
    let bridge = setup.bridge();
    let read = || [bridge.names(), bridge.remotes()].map(|p| std::fs::read(p).ok());
    let before = read();
    assert!(setup.read().in_force.is_none());
    let e = setup.update().err().expect("refused");
    assert_eq!(e.code, exit::REFUSED, "{e:?}");
    assert!(e.message.contains(text), "{e:?}");
    assert!(read() == before);
    assert!(!setup.read_accepted().sessions.contains_key("mac-builder"));
}

#[test]
fn a_damaged_history_is_refused_with_any_list() {
    let (setup, _) = removal();
    let bridge = setup.bridge();
    std::fs::write(bridge.names(), "{\"format\": 1}").unwrap();
    assert_refused(&setup, "Bring back an undamaged copy");
    assert_refused(&setup, "move names.json out of bridge/");
    std::fs::write(bridge.remotes(), "{").unwrap();
    assert_refused(&setup, "Bring back an undamaged copy");
    assert_refused(&setup, "move names.json and remotes.json out of bridge/");
    std::fs::remove_file(bridge.remotes()).unwrap();
    assert_refused(&setup, "Bring back an undamaged copy");
}

#[test]
fn a_damaged_history_that_was_moved_away_is_made_again_from_the_list() {
    let (setup, builder) = removal();
    setup.update().unwrap();
    let before = setup.history();
    std::fs::write(setup.bridge().names(), "{").unwrap();
    assert_refused(&setup, "move names.json out of bridge/");
    std::fs::remove_file(setup.bridge().names()).unwrap();
    assert_repairs(&setup, "names.json was missing");
    assert_eq!(setup.history(), before);
    assert_finished(&setup, &builder);
}

#[test]
fn a_list_of_another_format_is_refused() {
    let (setup, _) = removal();
    let path = setup.bridge().remotes();
    std::fs::write(
        path,
        r#"{"format": 2, "written_by": "cq-bridge 9.0.0", "reserved": ["cq-bridge"]}"#,
    )
    .unwrap();
    assert_refused(&setup, THIS_BRIDGE);
}

#[test]
fn a_list_without_a_history_gives_one() {
    let (setup, builder) = removal();
    std::fs::remove_file(setup.bridge().names()).unwrap();
    assert_finished(&setup, &builder);
}

#[test]
fn a_cleaned_computer_stays_out_also_when_the_list_is_lost() {
    for lost in [false, true] {
        let setup = Setup::accepted();
        setup.update().unwrap();
        clean_mac(&setup);
        if lost {
            std::fs::remove_file(setup.bridge().remotes()).unwrap();
        }
        // Before any update: the readers leave it out too.
        let rules = setup.read().in_force.unwrap();
        assert!(rules.computers.is_empty() && rules.sessions.is_empty());
        assert!(rules.allow.is_empty() && rules.control.is_empty());

        setup.update().unwrap();
        assert!(setup.read_accepted().computers.is_empty());
        let list = setup.list();
        assert!(list.computers.values().all(|c| c.state == State::Prepared));
        assert!(list.aliases.values().all(|a| a.state == State::Prepared));
        assert!(list.outgoing.is_empty());
        let history = setup.history();
        assert_eq!((history.reserved.len(), history.removed.len()), (3, 3));
    }
}

/// `cq remote clean` does not take the rules lock.
#[test]
fn a_clean_in_the_middle_of_an_update_wins() {
    let setup = Setup::accepted();
    setup.update().unwrap();
    let disk = Disk::watch();
    let root = setup.root();
    disk.at(Step::Renamed, &setup.accepted_path(), move || {
        // Another program, so another thread with its own locks.
        let run = move || clean(&Root::at(root), &mut Owner, "mac").map(drop);
        std::thread::spawn(run).join().unwrap().unwrap();
        Ok(())
    });
    let files = setup.update().unwrap();
    assert!(files.in_force.unwrap().computers.is_empty());
    assert!(setup.read_accepted().computers.is_empty());
    assert_eq!(state(&setup, "mac-admin"), State::Prepared);
}

#[test]
fn an_alias_that_got_an_inbox_by_hand_stops_everything_and_stays_reserved() {
    let setup = Setup::accepted();
    setup.update().unwrap();
    let before = setup.list();
    std::fs::create_dir_all(setup.root().join("inbox/mac-builder/.processing")).unwrap();
    let files = setup.update().unwrap();
    assert!(files.edited.is_err() && files.in_force.is_none());
    assert_eq!(setup.list(), before);
}

/// Nothing compares the aliases of `bridge.toml` with the sessions of the
/// accepted queue root, when it names another one.
#[test]
fn a_new_alias_with_the_name_of_a_session_in_the_accepted_root_is_not_reserved() {
    let setup = Setup::accepted();
    let root = setup.root().display().to_string().replace('\\', "/");
    let other = format!("{root}-2");
    Root::at(other.clone().into()).init().unwrap();
    let text = with_new_session(&setup.pc()).replace(&root, &other);
    setup.write_edited(&text);
    std::fs::create_dir(setup.root().join("inbox/mac-new")).unwrap();
    setup.update().unwrap();
    assert_eq!(
        setup.list().reserved,
        [BRIDGE_NAME, "mac-admin", "mac-builder"]
    );
    assert!(!Path::new(&other).join("bridge").exists());

    // An alias in force with such a name: nothing is, but removals are saved.
    let before = setup.list();
    std::fs::create_dir_all(setup.root().join("inbox/mac-admin/.processing")).unwrap();
    setup.write_edited(&without_builder(&text));
    let files = setup.update().unwrap();
    assert!(files.in_force.is_none() && !files.accepted_root.is_empty());
    assert_eq!(setup.list(), before);
    assert!(!setup.read_accepted().sessions.contains_key("mac-builder"));
}

#[test]
fn a_rule_for_a_local_session_with_an_old_alias_name_is_left_out() {
    let setup = Setup::accepted();
    setup.reserve("queue-admin");
    setup.update().unwrap();
    let list = setup.list();
    assert!(list.outgoing.is_empty() && list.outgoing_control.is_empty());
    assert!(list.reserved.contains(&"queue-admin".to_owned()));
}

#[test]
fn a_folder_that_leads_elsewhere_is_refused() {
    let setup = Setup::accepted();
    let elsewhere = setup.root().join("elsewhere");
    std::fs::create_dir(&elsewhere).unwrap();
    let link = setup.root().join("bridge");
    #[cfg(unix)]
    std::os::unix::fs::symlink(&elsewhere, &link).unwrap();
    #[cfg(windows)]
    {
        let mut mklink = std::process::Command::new("cmd");
        mklink
            .args(["/c", "mklink", "/J"])
            .arg(&link)
            .arg(&elsewhere);
        assert!(mklink.output().unwrap().status.success());
    }
    // The readers say the same.
    let files = setup.read();
    assert!(files.in_force.is_none());
    assert_eq!(files.unknown_removals.unwrap().code, exit::REFUSED);
    let e = setup.update().err().expect("refused");
    assert_eq!(e.code, exit::REFUSED, "{e:?}");
    assert_eq!(std::fs::read_dir(&elsewhere).unwrap().count(), 0);
}

/// `run` and a changing command at the same time. Each run starts at step 1
/// under the rules lock, so the last one sees the last edit.
#[test]
fn two_programs_at_once_take_turns() {
    let (setup, builder) = removal();
    let start = std::sync::Barrier::new(4);
    std::thread::scope(|s| {
        for _ in 0..4 {
            s.spawn(|| {
                start.wait();
                for _ in 0..3 {
                    let rules = setup.update().unwrap().in_force.unwrap();
                    assert_eq!(rules.sessions.len(), 1);
                }
            });
        }
        // `cq` reads the list meanwhile, and always finds a whole one.
        for _ in 0..50 {
            setup.list();
        }
    });
    assert_eq!(setup.temporary_files(), 0);
    assert_finished(&setup, &builder);
}

#[test]
fn the_types_of_a_rule_are_kept() {
    let setup = Setup::accepted();
    setup.update().unwrap();
    let rules = setup.read_accepted();
    for rule in setup.list().outgoing {
        let same = |r: &&crate::rules::Allow| r.from == rule.from && r.to == rule.to;
        let accepted: &Vec<MsgType> = &rules.allow.iter().find(same).unwrap().types;
        assert_eq!(&rule.types, accepted);
    }
}

/// The same name can stand for another session or computer.
#[test]
fn a_new_registration_is_named_as_new() {
    let setup = Setup::accepted();
    setup.update().unwrap();
    let old = setup.list();
    let new_in = |list: &AliasList| new_names(Some(&old), list);
    assert_eq!(new_in(&old), "New here are: ");
    let mut list = old.clone();
    let other = list.aliases["mac-admin"].registration.clone();
    list.aliases.get_mut("mac-builder").unwrap().registration = other;
    assert_eq!(new_in(&list), "New here are: mac-builder");
}

/// What the running bridge does, with what it still knows.
fn again(setup: &Setup, unsaved: &mut Option<Unsaved>) -> Result<Updated> {
    let settings = setup.settings();
    let lock = Folders::open(&settings, &[setup.root()]).unwrap();
    update_again(&settings, &lock, Some(&Root::at(setup.root())), unsaved)
}

/// A removal that the running bridge could not save.
fn unsaved_removal() -> (Setup, String, Option<Unsaved>) {
    let (setup, builder) = removal();
    let mut unsaved = None;
    let disk = Disk::watch();
    fail_every_try(&disk, &setup.accepted_path());
    let e = again(&setup, &mut unsaved).err().expect("the write failed");
    assert!(
        e.code == exit::ERROR && e.message.ends_with(NOT_SAVED),
        "{e:?}"
    );
    assert!(unsaved.is_some());
    assert!(setup.read_accepted().sessions.contains_key("mac-builder"));
    (setup, builder, unsaved)
}

/// The line of the removed session is back, and waits for the owner.
fn assert_only_prepared(setup: &Setup, builder: &str) {
    setup.update().unwrap();
    assert_eq!(in_force(setup), ["mac-admin"]);
    assert_eq!(state(setup, "mac-builder"), State::Prepared);
    setup.write_edited(&without_builder(&setup.pc()));
    assert_finished(setup, builder);
}

#[test]
fn a_line_that_comes_back_does_not_cancel_an_unsaved_removal() {
    let (setup, builder, mut unsaved) = unsaved_removal();
    setup.write_edited(&setup.pc());
    // Nor after one more failure.
    let disk = Disk::watch();
    fail_every_try(&disk, &setup.accepted_path());
    let e = again(&setup, &mut unsaved).err().expect("the write failed");
    assert!(e.message.ends_with(NOT_SAVED), "{e:?}");
    drop(disk);
    let files = again(&setup, &mut unsaved).unwrap().files;
    assert!(unsaved.is_none());
    let rules = files.in_force.expect("the rest is in force");
    assert!(!rules.sessions.contains_key("mac-builder"));
    // The line waits for the owner now.
    assert!(files.edited.unwrap().sessions.contains_key("mac-builder"));
    assert_only_prepared(&setup, &builder);
}

/// While the rules lock could not be had.
#[test]
fn a_removal_that_was_only_read_is_not_forgotten() {
    let (setup, builder) = removal();
    let mut unsaved = None;
    remember(&mut setup.read(), &mut unsaved);
    setup.write_edited(&setup.pc());
    let mut files = setup.read();
    remember(&mut files, &mut unsaved);
    assert!(!files.overlap.unwrap().sessions.contains_key("mac-builder"));
    again(&setup, &mut unsaved).unwrap();
    assert!(unsaved.is_none());
    assert_only_prepared(&setup, &builder);

    // With nothing taken out, nothing is unsaved.
    remember(&mut setup.read(), &mut unsaved);
    assert!(unsaved.is_none());
}

#[test]
fn an_unsaved_removal_is_saved_also_when_the_rules_file_is_broken() {
    for text in ["format = ", "missing"] {
        let (setup, builder, mut unsaved) = unsaved_removal();
        setup.write_edited(text);
        if text == "missing" {
            std::fs::remove_file(setup.settings().join("bridge.toml")).unwrap();
        }
        let disk = Disk::watch();
        fail_every_try(&disk, &setup.accepted_path());
        let e = again(&setup, &mut unsaved).err().expect("the write failed");
        assert!(e.message.ends_with(NOT_SAVED) && unsaved.is_some(), "{e:?}");
        drop(disk);
        let files = again(&setup, &mut unsaved).unwrap().files;
        assert!(files.in_force.is_none() && unsaved.is_none());
        assert!(!setup.read_accepted().sessions.contains_key("mac-builder"));
        assert_eq!(stamp(&setup), (1, true));

        setup.write_edited(&setup.pc());
        assert_only_prepared(&setup, &builder);
        assert_eq!(stamp(&setup), (2, false));
    }
}

/// `accept` can change the queue root while the bridge waits for the lock.
#[test]
fn a_removal_is_saved_without_a_file_in_another_queue_root() {
    for is_broken in [false, true] {
        let (setup, _, mut unsaved) = unsaved_removal();
        let root = setup.root().display().to_string().replace('\\', "/");
        let other = format!("{root}-2");
        Root::at(other.clone().into()).init().unwrap();
        let edited = edit(&setup.pc(), &root, &other);
        setup.write_edited(if is_broken { "format = " } else { &edited });
        let accepted = std::fs::read_to_string(setup.accepted_path()).unwrap();
        setup.write_accepted_raw(&edit(&accepted, &root, &other));
        let old = (setup.list(), setup.history());

        let files = again(&setup, &mut unsaved).unwrap().files;
        assert!(unsaved.is_none() && files.in_force.is_none() == is_broken);
        assert!(!setup.read_accepted().sessions.contains_key("mac-builder"));
        assert_eq!(stamp(&setup), (1, true));
        assert!(!Bridge::of(&Root::at(other.into())).dir().exists());
        assert!((setup.list(), setup.history()) == old);
    }
}

/// Only `accept` gives a registration, so the owner has confirmed it.
#[test]
fn what_the_owner_accepts_cancels_an_unsaved_removal() {
    let (setup, builder, mut unsaved) = unsaved_removal();
    let text = std::fs::read_to_string(setup.accepted_path()).unwrap();
    let end = if builder.ends_with('0') { "1" } else { "0" };
    let new = format!("{}{end}", &builder[..builder.len() - 1]);
    setup.write_accepted_raw(&edit(&text, &builder, &new));
    setup.write_edited(&setup.pc());
    again(&setup, &mut unsaved).unwrap();
    assert!(unsaved.is_none());
    assert_eq!(in_force(&setup), ["mac-admin", "mac-builder"]);
}

/// Also when the file shows the removal, and may not last.
#[test]
fn a_removal_that_may_not_last_stays_unsaved() {
    let (setup, builder) = removal();
    let mut unsaved = None;
    let path = setup.accepted_path();
    for _ in 0..2 {
        let disk = Disk::watch();
        disk.at(Step::Renamed, &path, || {
            Err(io::Error::other("flush failed"))
        });
        again(&setup, &mut unsaved).err().expect("it may not last");
        assert!(unsaved.is_some());
        assert!(!setup.read_accepted().sessions.contains_key("mac-builder"));
    }
    again(&setup, &mut unsaved).unwrap();
    assert!(unsaved.is_none());
    assert_finished(&setup, &builder);
}
