use std::fs;
use std::process::{Command, Stdio};
use std::time::Duration;

use cq::bridge::values::Time;

use super::*;
use crate::fixtures::{Setup, edit};
use crate::state::tests::{example, time};
use crate::state::{Dial, Listening};

fn of(setup: &Setup) -> Status {
    status(&setup.settings(), Some(&setup.root()), 1).unwrap()
}

/// The folders of a bridge, and its lock.
fn held(setup: &Setup) -> fs::File {
    let bridge = setup.bridge();
    bridge.make_durable(&[]).unwrap();
    locks::bridge(&bridge).unwrap().expect("nobody has it")
}

/// The time so many seconds ago.
fn before(seconds: u64) -> Time {
    (timefmt::now() - Duration::from_secs(seconds)).into()
}

/// A time that is 0 seconds ago for the whole test, because it is not over.
fn just_now() -> Time {
    (timefmt::now() + Duration::from_secs(60)).into()
}

/// A state that this process writes.
fn written(setup: &Setup, age: u64) -> State {
    let mut state = example();
    state.pid = std::process::id();
    state.updated = before(age);
    state.write(&setup.bridge()).unwrap();
    state
}

#[test]
fn without_a_bridge_nothing_is_made() {
    let setup = Setup::accepted();
    let before = setup.content();
    let status = of(&setup);
    assert!(setup.content() == before);
    assert_eq!(status.code(), exit::NOT_RUNNING);
    let text = status.text();
    assert!(text.starts_with("stopped   no bridge runs for "), "{text}");
    assert!(text.ends_with("rules     valid, nothing waits\n"), "{text}");
}

#[test]
fn without_a_bridge_it_shows_what_waits_and_what_is_wrong() {
    let setup = Setup::new();
    let text = of(&setup).text();
    assert!(
        text.contains(&format!("rules     {NOTHING_ACCEPTED}\n")),
        "{text}"
    );
    setup.write_edited(&setup.pc());
    let old = setup.pc().replace("\"task\", \"result\"", "\"task\"");
    setup.write_accepted(&old);
    let text = of(&setup).text();
    assert!(
        text.contains("rules     valid, 2 changes wait for "),
        "{text}"
    );
    setup.write_edited("format = ");
    let text = of(&setup).text();
    assert!(
        text.contains("rules     bridge.toml has an error in line 1\n"),
        "{text}"
    );
}

#[test]
fn a_root_that_is_no_valid_text_is_shown_all_the_same() {
    #[cfg(unix)]
    let bad: std::ffi::OsString = std::os::unix::ffi::OsStringExt::from_vec(b"q\xff".to_vec());
    #[cfg(windows)]
    let bad: std::ffi::OsString = std::os::windows::ffi::OsStringExt::from_wide(&[0x71, 0xD800]);
    let setup = Setup::new();
    let root = setup.root().join(bad);
    assert!(root.to_str().is_none());
    let status = status(&setup.settings(), Some(&root), 1).unwrap();
    let json = serde_json::to_string(&status).unwrap();
    assert!(json.contains("q\u{FFFD}"), "{json}");
}

/// A bridge that has ended leaves its state.
#[test]
fn a_state_without_its_bridge_is_not_shown() {
    let setup = Setup::accepted();
    drop(held(&setup));
    written(&setup, 0);
    let status = of(&setup);
    assert!(status.code() == exit::NOT_RUNNING && status.state.is_none());
    // The process with the number in the file lives, and is another one.
    let lock = held(&setup);
    let status = of(&setup);
    assert!(status.code() == exit::OK && status.state.is_some());
    drop(lock);
}

/// `cq remote list` has the lock for a moment to look, or a bridge until it
/// has ended. Its state is new, and this process lives.
#[test]
fn a_lock_that_is_held_for_a_moment_is_no_running_bridge() {
    let setup = Setup::accepted();
    drop(held(&setup));
    for has_state in [false, true] {
        if has_state {
            written(&setup, 0);
        }
        let status = setup.during_a_short_look(|| of(&setup));
        assert_eq!(status.code(), exit::NOT_RUNNING);
    }
}

#[test]
fn a_running_bridge_without_a_state_that_can_be_used() {
    let setup = Setup::accepted();
    let _lock = held(&setup);
    let text = of(&setup).text();
    assert!(
        text.contains("problem   its state.json cannot be read: "),
        "{text}"
    );
    assert!(text.contains("rules     not known\n"), "{text}");
    fs::write(setup.bridge().state(), "{").unwrap();
    let status = of(&setup);
    assert_eq!(status.code(), exit::OK);
    let text = status.text();
    assert!(
        text.contains("problem   its state.json is damaged: "),
        "{text}"
    );

    written(&setup, 120);
    let text = of(&setup).text();
    assert!(
        text.contains("problem   its state is from 2 minutes ago"),
        "{text}"
    );
    written(&setup, 1);
    assert!(of(&setup).problem.is_none());
}

/// As in `docs/BRIDGE.md`, section 15.2.
/// The lock is that of a new bridge, which could not remove the state.
#[test]
fn a_state_of_a_bridge_that_has_ended_is_not_shown() {
    let setup = Setup::accepted();
    let _lock = held(&setup);
    let mut state = written(&setup, 0);
    assert!(of(&setup).state.is_some());
    let mut ended = Command::new(std::env::current_exe().unwrap())
        .arg("--list")
        .stdout(Stdio::null())
        .spawn()
        .unwrap();
    state.pid = ended.id();
    ended.wait().unwrap();
    state.write(&setup.bridge()).unwrap();
    let status = of(&setup);
    assert!(status.running && status.state.is_none());
    let text = status.text();
    assert!(
        text.contains("problem   its state.json is from a bridge that has ended\n"),
        "{text}"
    );
    assert!(!text.contains("listening"), "{text}");
}

#[test]
fn the_text_is_that_of_the_spec() {
    let setup = Setup::accepted();
    let _lock = held(&setup);
    let mut state = written(&setup, 0);
    state.computers.get_mut("mac").unwrap().last_contact = Some(just_now());
    state.write(&setup.bridge()).unwrap();
    let text = of(&setup).text();
    let wanted = format!(
        "running   pid {}, cq-bridge 0.1.0, since 2026-12-31T08:00:11Z\n\
         listening 192.168.1.10 port 47810\n\
         rules     valid, 2 changes wait for cq-bridge accept\n\
         mac       connected, X25519MLKEM768, last contact 0 seconds ago, clock +1 s, \
         waiting 0, unclear 0, hold no\n",
        std::process::id()
    );
    assert_eq!(text, wanted);
}

#[test]
fn problems_are_shown_and_get_no_line_of_their_own() {
    let setup = Setup::accepted();
    setup.update().unwrap();
    let _lock = held(&setup);
    let mut state = written(&setup, 0);
    state.rules.problem = Some("bad\nmac  \u{1b}[31m".to_owned());
    state.rules.removal_not_saved = true;
    state.listening.push(Listening {
        address: "192.168.1.11".to_owned(),
        port: 47810,
        problem: Some("not here".to_owned()),
    });
    let mac = state.computers.get_mut("mac").unwrap();
    (mac.incoming, mac.outgoing) = (false, false);
    mac.last_contact = None;
    mac.last_dial = Some(Dial {
        time: just_now(),
        address: None,
        problem: Some("code=timeout".to_owned()),
    });
    state.write(&setup.bridge()).unwrap();

    let mut status = of(&setup);
    // From the alias list.
    let counts = status.queue.get_mut("mac").expect("it is known");
    (counts.waiting, counts.hold) = (1, true);
    let text = status.text();
    assert_eq!(text.lines().count(), 6, "{text}");
    assert!(!text.contains('\u{1b}'), "{text:?}");
    assert!(
        text.contains("listening 192.168.1.11 port 47810, failed and is tried again: not here\n"),
        "{text}"
    );
    assert!(
        text.contains("rules     nothing is in force: bad"),
        "{text}"
    );
    assert!(text.contains(&format!("removal   {NOT_SAVED}\n")), "{text}");
    assert!(
        text.contains(
            "mac       not connected, no contact since the start, dialled 0 seconds ago: code=timeout, clock +1 s, waiting 1, unclear 0, hold yes\n"
        ),
        "{text}"
    );
    let json = serde_json::to_value(&status).unwrap();
    assert_eq!(json["running"], true);
    assert_eq!(json["queue"]["mac"]["waiting"], 1);
    assert_eq!(json["state"]["removal_not_saved"], true);
}

/// Only after a jump of the clock. Else the time is about 30 days old.
#[test]
fn a_time_of_pruning_that_is_not_old_is_shown() {
    let setup = Setup::accepted();
    let _lock = held(&setup);
    let mut state = written(&setup, 0);
    let mut shown = |time| {
        state.replay = Some(time);
        state.write(&setup.bridge()).unwrap();
        of(&setup).text().contains("\npruned    up to ")
    };
    let days = |n: u64| before(n * 24 * 3600);
    assert!(!shown(days(30)) && !shown(days(29)));
    assert!(shown(days(28)) && shown(just_now()));
}

/// After `accept` of another root, the old bridge runs until it is ended.
#[test]
fn a_bridge_in_the_root_of_cq_is_found_too() {
    let setup = Setup::accepted();
    let _lock = held(&setup);
    written(&setup, 0);
    let root = setup.root().display().to_string().replace('\\', "/");
    let other = format!("{root}-2");
    Root::at(other.clone().into()).init().unwrap();
    let text = edit(&setup.pc(), &root, &other);
    setup.write_edited(&text);
    setup.write_accepted(&text);
    let status = of(&setup);
    assert!(status.running);
    assert_eq!(status.root, Some(setup.root().display().to_string()));
}

#[test]
fn an_age_is_in_plain_words() {
    let all = [
        (0, "0 seconds"),
        (1, "1 second"),
        (119, "119 seconds"),
        (120, "2 minutes"),
    ];
    for (seconds, text) in all {
        assert_eq!(words(seconds), text);
    }
    assert_eq!(words(3 * 3600), "3 hours");
    assert_eq!(words(50 * 3600), "2 days");
    assert_eq!(age(time("2999-01-01T00:00:00Z")), 0);
}
