//! `cq remote ask`: queue a control command for a remote computer
//! (docs/BRIDGE.md, 11.1). It needs no terminal, but a rule. `PAUSE` and
//! holds do not stop it, because it can be what ends them.

use serde_json::json;

use super::{pretty, unknown, word};
use crate::bridge::aliases::{AliasList, Command, ControlRule};
use crate::bridge::names::{Aliases, check_local};
use crate::bridge::outgoing::{Content, Control, Entry};
use crate::error::{CqError, Result};
use crate::fsutil;
use crate::outbox::{self, NotQueued, Outbox, Route};
use crate::root::Root;
use crate::timefmt;

/// `pause` and `resume` are for a computer, `stop` and `wake` for a session.
fn route(list: &AliasList, command: Command, target: &str) -> Result<Route> {
    let is_session = list.aliases.contains_key(target);
    let is_computer = list.computers.keys().any(|c| c.as_str() == target);
    let (right, wrong, needs, is) = if command.for_session() {
        (is_session, is_computer, "session", "computer")
    } else {
        (is_computer, is_session, "computer", "session")
    };
    match (right, wrong) {
        (true, _) if command.for_session() => Route::to_session(list, target),
        (true, _) => Route::to_computer(list, target),
        (false, true) => Err(CqError::usage(format!(
            "{} needs the name of a remote {needs}, and {target} is a {is}",
            word(command)
        ))),
        (false, false) => Err(unknown(needs, target)),
    }
}

/// Refuse (exit 5) a command that no rule in force allows.
fn check_rule(list: &AliasList, from: &str, command: Command, target: &str) -> Result<()> {
    let allowed = |r: &ControlRule| r.from == from && r.command == command && r.target == target;
    if list.outgoing_control.iter().any(allowed) {
        return Ok(());
    }
    let command = word(command);
    Err(CqError::refused(format!(
        "no rule lets {from} ask for {command} of {target}, nothing was sent. \
         To prepare one: cq-bridge allow {from} control {command} {target}. The owner then runs cq-bridge accept"
    )))
}

/// Every check of `cq remote ask` that needs no lock. The registration of the
/// target is taken here, once.
fn check(root: &Root, control: &Control) -> Result<Route> {
    let Control {
        command,
        from,
        target,
    } = control;
    check_local(root, "--as", from)?;
    let aliases = Aliases::of(root);
    let Some(list) = aliases.usable(root)? else {
        return Err(unknown("computer or session", target));
    };
    let route = route(list, *command, target)?;
    check_rule(list, from, *command, target)?;
    Ok(route)
}

/// Put `control` into the outbox. What `check` found is checked again under
/// the lock. Returns the entry, and the notes for the session that asked.
fn queue(root: &Root, route: Route, control: Control) -> Result<(Entry, Vec<String>)> {
    let from = control.from.clone();
    let outbox = Outbox::open(root, route)?;
    check_rule(outbox.list(), &from, control.command, &control.target)?;
    let now = timefmt::now();
    // Its life counts from now all the same.
    let entry = Entry {
        queued_at: outbox.control_time(now)?,
        ..outbox.entry(Content::Control { control }, now)?
    };
    outbox.check_room(&entry)?;
    let staged = outbox.stage(&entry)?;
    fsutil::step_done("ask.staged");
    let queued = staged.queue();
    fsutil::step_done("ask.queued");
    let mut notes = vec![outbox::queued_note(&entry.computer, &from)];
    match queued {
        Ok(warning) => notes.extend(warning),
        Err(NotQueued {
            unknown: false,
            why,
        }) => {
            return Err(CqError::error(format!("the command was not queued: {why}")));
        }
        Err(NotQueued { unknown: true, why }) => {
            return Err(CqError::error(format!(
                "could not tell whether the command is queued (transfer {}): {why}. \
                 Look for it before you ask again: cq list --as {from} --outgoing",
                entry.transfer_id
            )));
        }
    }
    Ok((entry, notes))
}

/// Queue `command` for `target`, asked by the local session `from`. Returns
/// what to print, and notes for stderr. Exit 6 when `target` is not known,
/// exit 5 when it is not active, no rule allows the command, the outbox is
/// full, or an earlier command is too far ahead of the clock. Exit 70 when
/// nobody can tell which command goes first.
pub fn ask(
    root: &Root,
    command: Command,
    target: &str,
    from: &str,
    as_json: bool,
) -> Result<(String, Vec<String>)> {
    let control = Control {
        command,
        from: from.to_owned(),
        target: target.to_owned(),
    };
    let route = check(root, &control)?;
    let (entry, notes) = queue(root, route, control)?;
    let text = if as_json {
        pretty(&json!({
            "transfer_id": entry.transfer_id,
            "computer": entry.computer,
            "command": command,
            "target": target,
            "state": entry.state,
            "expires_at": entry.expires_at,
        }))
    } else {
        format!("{}\n", entry.transfer_id)
    };
    Ok((text, notes))
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::time::Duration;

    use super::*;
    use crate::bridge::aliases::State as InForce;
    use crate::bridge::fixtures::*;
    use crate::bridge::outgoing::State;
    use crate::bridge::values::{Time, TransferId};
    use crate::bridge::{self, Folder};
    use crate::error::exit;
    use crate::faults::Disk;
    use crate::outbox::tests::{Fx, fx};

    fn control(command: Command, target: &str) -> Control {
        Control {
            command,
            from: "queue-admin".to_owned(),
            target: target.to_owned(),
        }
    }

    fn ask_for(fx: &Fx, command: Command, target: &str) -> Result<(String, Vec<String>)> {
        ask(&fx.root, command, target, "queue-admin", false)
    }

    #[test]
    fn a_command_waits_for_ten_minutes() {
        let fx = fx();
        // It can be what ends a pause.
        fs::write(fx.root.pause(), "").unwrap();
        let asked = Time::from(timefmt::now()).get();
        for (command, target, registration) in [
            (Command::Pause, "mac", MAC),
            (Command::Stop, "mac-builder", MAC_BUILDER),
        ] {
            let (text, notes) = ask_for(&fx, command, target).unwrap();
            let entry = fx
                .queued()
                .into_iter()
                .find(|e| text == format!("{}\n", e.transfer_id))
                .unwrap();
            assert_eq!(entry.registration, value(registration));
            let Content::Control { control: queued } = &entry.content else {
                panic!("a message");
            };
            assert_eq!(*queued, control(command, target));
            let life = entry.expires_at.get().duration_since(asked);
            assert_eq!(life.as_mins(), 10);
            assert_eq!(notes.len(), 1);
            assert!(notes[0].contains("cq list --as queue-admin --outgoing"));
        }
        let (text, _) = ask(&fx.root, Command::Pause, "mac", "queue-admin", true).unwrap();
        let json: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert_eq!(json["command"], "pause");
        assert_eq!(json["target"], "mac");
        assert_eq!(json["state"], "waiting");
    }

    #[test]
    fn commands_keep_the_order_in_which_they_were_asked_for() {
        let fx = fx();
        let mut ids = Vec::new();
        for _ in 0..4 {
            ids.push(ask_for(&fx, Command::Pause, "mac").unwrap().0);
            ids.push(ask_for(&fx, Command::Stop, "mac-builder").unwrap().0);
        }
        let mut queued = fx.queued();
        queued.sort_by_key(|e| e.queued_at);
        assert!(queued.is_sorted_by(|a, b| a.queued_at < b.queued_at));
        let queued = queued.iter().map(|e| format!("{}\n", e.transfer_id));
        assert_eq!(queued.collect::<Vec<_>>(), ids);
    }

    /// The entry before it is from a time after now.
    #[test]
    fn a_command_goes_behind_one_from_before_the_clock_was_set_back() {
        let (pause, message) = (control_out(), task_out());
        for (earlier, state, ahead, place) in [
            (&pause, State::Waiting, 300, Some(301)),
            (&pause, State::Tried, 599, Some(600)),
            (&pause, State::Tried, 660, None),
            (&pause, State::Waiting, 86_400, None),
            // Neither of these is sent after it.
            (&pause, State::Unclear, 300, Some(0)),
            (&message, State::Waiting, 300, Some(0)),
        ] {
            let fx = fx();
            let now = Time::from(timefmt::now()).get();
            let at = |ahead: i64| Time::from(now + Duration::from_secs(ahead.unsigned_abs()));
            fx.entry(&Entry {
                queued_at: at(ahead),
                expires_at: at(ahead + 600),
                ..in_state(earlier.clone(), state)
            });
            let asked = ask_for(&fx, Command::Stop, "mac-builder");
            let case = format!("{state:?} {ahead}");
            let Some(place) = place else {
                let e = asked.unwrap_err();
                assert_eq!(e.code, exit::REFUSED, "{case}: {e}");
                assert!(e.message.contains("clock"), "{case}: {e}");
                assert_eq!(fx.queued().len(), 1, "{case}");
                continue;
            };
            let id = asked.unwrap().0;
            let mut queued = fx.queued().into_iter();
            let new = queued.find(|e| format!("{}\n", e.transfer_id) == id);
            let new = new.unwrap();
            let after = |time: Time| time.get().duration_since(now).as_secs();
            // The test can need a few seconds.
            if place == 0 {
                assert!((0..60).contains(&after(new.queued_at)), "{case}");
            } else {
                assert_eq!(after(new.queued_at), place, "{case}");
            }
            assert!((600..660).contains(&after(new.expires_at)), "{case}");
        }
    }

    /// A file that cannot be read can be a command that goes first, and nobody
    /// knows its time. One that is too old, or too far ahead, can be none.
    #[test]
    fn no_command_ties_with_one_that_cannot_be_read() {
        for (age, is_asked) in [
            (0, false),
            (590, false),
            (700, true),
            (-3500, false),
            (-3700, true),
        ] {
            let fx = fx();
            let path = fx.entry(&control_out());
            // More than such a file may have.
            fs::write(&path, vec![b' '; 5 * 1024 * 1024]).unwrap();
            let written = timefmt::now() - jiff::SignedDuration::from_secs(age);
            let file = fs::File::options().write(true).open(&path).unwrap();
            file.set_modified(written.into()).unwrap();
            drop(file);
            let asked = ask_for(&fx, Command::Pause, "mac");
            if is_asked {
                asked.unwrap();
                continue;
            }
            let e = asked.unwrap_err();
            assert_eq!(e.code, exit::ERROR, "{age}: {e}");
            assert!(e.message.contains("nothing was queued"), "{age}: {e}");
            assert!(e.message.contains(&path.display().to_string()), "{age}: {e}");
            let outbox = fs::read_dir(path.parent().unwrap()).unwrap();
            assert_eq!(outbox.count(), 1, "{age}");
        }
    }

    #[test]
    fn a_command_needs_a_known_and_active_target_and_a_rule() {
        let fx = fx();
        for (command, target, code, text) in [
            (Command::Stop, "mac-pc", exit::NOT_FOUND, "remote session"),
            (Command::Pause, "pc", exit::NOT_FOUND, "remote computer"),
            (Command::Pause, "mac-builder", exit::USAGE, "is a session"),
            (Command::Wake, "mac", exit::USAGE, "is a computer"),
            (
                Command::Stop,
                "mac-writer",
                exit::REFUSED,
                "cq-bridge accept",
            ),
            (Command::Stop, "mac-old", exit::REFUSED, "not registered"),
            (Command::Pause, "lab", exit::REFUSED, "not registered"),
            (
                Command::Stop,
                "mac-admin",
                exit::REFUSED,
                "cq-bridge allow queue-admin control stop mac-admin",
            ),
            (
                Command::Resume,
                "mac",
                exit::REFUSED,
                "cq-bridge allow queue-admin control resume mac",
            ),
        ] {
            let e = ask_for(&fx, command, target).unwrap_err();
            assert_eq!(e.code, code, "{e}");
            assert!(e.message.contains(text), "{e}");
        }
        let e = ask(&fx.root, Command::Stop, "mac-builder", "mac-admin", false).unwrap_err();
        assert_eq!(e.code, exit::REFUSED, "{e}");
        assert!(fx.queued().is_empty());
        fx.change(|list| list.computers.get_mut(&value("mac")).unwrap().max_waiting = 1);
        ask_for(&fx, Command::Pause, "mac").unwrap();
        let e = ask_for(&fx, Command::Pause, "mac").unwrap_err();
        assert_eq!(e.code, exit::REFUSED, "{e}");
        assert!(e.message.contains("is full"), "{e}");
    }

    /// Between the first look and the lock, the name got another session, the
    /// computer was removed, or the rule went.
    #[test]
    fn a_change_before_the_lock_queues_nothing() {
        type Change = fn(&mut AliasList);
        let changes: [(Change, &str); 3] = [
            (
                |list| {
                    let other = format!("{MAC}-000000000000000000000000000000ff");
                    list.aliases.get_mut("mac-builder").unwrap().registration = Some(value(&other));
                },
                "changed in the meantime",
            ),
            (
                |list| {
                    list.aliases.get_mut("mac-builder").unwrap().state = InForce::Removed;
                    list.outgoing_control.clear();
                },
                "changed in the meantime",
            ),
            (
                |list| list.outgoing_control.clear(),
                "cq-bridge allow queue-admin control stop mac-builder",
            ),
        ];
        for (change, text) in changes {
            let fx = fx();
            let control = control(Command::Stop, "mac-builder");
            let route = check(&fx.root, &control).unwrap();
            fx.change(change);
            let e = queue(&fx.root, route, control).unwrap_err();
            assert_eq!(e.code, exit::REFUSED, "{e}");
            assert!(e.message.contains(text), "{e}");
            assert!(fx.queued().is_empty());
        }
    }

    #[test]
    fn a_crash_queues_the_command_once_or_not_at_all() {
        for (step, queued) in [("ask.staged", 0), ("ask.queued", 1)] {
            let fx = fx();
            let disk = Disk::watch();
            let done = disk.crash_after(step, || ask_for(&fx, Command::Pause, "mac"));
            assert!(done.is_none());
            assert_eq!(fx.queued().len(), queued, "{step}");
        }
    }
}
