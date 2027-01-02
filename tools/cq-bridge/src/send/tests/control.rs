//! Control commands on their way: their order, their rules and their limits.
//! What the other computer makes of them is tested with the receiver.

use std::cell::Cell;

use cq::bridge::aliases::Command;
use cq::bridge::fixtures::{MAC, MAC_BUILDER};
use cq::bridge::outgoing;

use super::*;
use crate::wire::QueryKind;

const MINUTE: i64 = 60;
const HOUR: i64 = 60 * MINUTE;

/// Of `queue-admin`, queued `n` seconds after the message of `entry(0)`.
fn command(n: u32, command: Command) -> Entry {
    let (target, registration) = if command.for_session() {
        ("mac-builder", MAC_BUILDER)
    } else {
        ("mac", MAC)
    };
    let control = outgoing::Control {
        command,
        from: "queue-admin".to_owned(),
        target: target.to_owned(),
    };
    let entry = entry(n);
    Entry {
        registration: value(registration),
        content: Content::Control { control },
        expires_at: in_seconds(entry.queued_at.get(), 10 * MINUTE),
        ..entry
    }
}

/// `queue-admin` may use every command on the Mac and on its builder.
fn pc() -> Pc {
    let pc = Pc::new();
    allow(&pc, &["pause", "resume"]);
    pc
}

/// Besides `stop` and `wake`, which the example has.
fn allow(pc: &Pc, commands: &[&str]) {
    let rule = |command: &&str| {
        format!(
            "[[control]]\nfrom = \"queue-admin\"\ncommand = \"{command}\"\ntarget = \"mac\"\n\n"
        )
    };
    let all: String = commands.iter().map(rule).collect();
    pc.accept("[scopes]\n", &format!("{all}[scopes]\n"));
}

/// With the digest of this command, and not the one of `a_receipt`.
fn applied(pc: &Pc, request: &Frame) {
    let Frame::Control(control) = request else {
        panic!("not a command: {request:?}");
    };
    let receipt = a_receipt(control.transfer_id.as_str(), Outcome::Applied, None);
    let digest = Some(control.digest());
    pc.answer(request, &Receipt { digest, ..receipt });
}

fn refused(pc: &Pc, request: &Frame, code: Code) {
    let id = id_of(request).as_str();
    pc.answer(request, &a_receipt(id, Outcome::Refused, Some(code)));
}

fn later(pc: &Pc, request: &Frame, code: Code) {
    let id = id_of(request).as_str();
    pc.answer(request, &a_receipt(id, Outcome::Later, Some(code)));
}

/// With the name that the session has there, and without one for `pause`.
#[test]
fn a_command_says_what_the_other_side_needs() {
    for (kind, target) in [
        (Command::Pause, None),
        (Command::Resume, None),
        (Command::Stop, Some("builder")),
        (Command::Wake, Some("builder")),
    ] {
        let pc = pc();
        pc.put(&command(1, kind));
        assert_eq!(pc.look().len(), 1);
        let Some(Frame::Control(sent)) = pc.next() else {
            panic!("{kind:?}");
        };
        assert_eq!((sent.command, sent.queued_at), (kind, entry(1).queued_at));
        let values = sent.check_values().unwrap();
        assert_eq!((values.from, values.target), ("queue-admin", target));
        pc.is(&id(1), State::Tried, None);
        let receipt = Receipt {
            digest: Some(sent.digest()),
            ..a_receipt(&id(1), Outcome::Applied, None)
        };
        let word = word(kind);
        let on = if target.is_some() {
            "mac-builder"
        } else {
            "mac"
        };
        assert_eq!(
            pc.answer(&Frame::Control(sent), &receipt),
            [format!(
                "out control applied computer=mac from=queue-admin target={on} command={word} transfer={}",
                id(1)
            )]
        );
        pc.is(&id(1), State::Applied, None);
        pc.look();
        assert!(pc.notices().is_empty());
    }
}

/// Also when they came after the messages, and when one came while there was
/// a line of messages already.
#[test]
fn commands_go_first_and_in_their_order() {
    let (pc, mac) = (pc(), Mac::new());
    for n in 1..=3 {
        pc.put(&entry(n));
    }
    pc.put(&command(6, Command::Resume));
    pc.put(&command(5, Command::Pause));
    let mut order = Vec::new();
    let mut round = rounds();
    pc.look();
    while let Some(request) = pc.next() {
        round();
        order.push(id_of(&request).to_string());
        if matches!(request, Frame::Control(_)) {
            applied(&pc, &request);
        } else {
            pc.answer(&request, &mac.take(&request, pc.now));
        }
        if order.len() == 3 {
            pc.put(&command(7, Command::Stop));
            pc.look();
        }
    }
    assert_eq!(order, [5, 6, 1, 7, 2, 3].map(id));
}

/// It may have arrived, so the next one must not overtake it.
#[test]
fn a_command_without_an_answer_goes_again_before_the_next_one() {
    let mut pc = pc();
    pc.put(&command(1, Command::Pause));
    pc.put(&command(2, Command::Resume));
    pc.put(&entry(3));
    for restart in [false, true, false] {
        if restart {
            pc.restart();
        }
        assert_eq!(pc.next_id(), Some(id(1)));
        pc.look();
        pc.is(&id(2), State::Waiting, None);
    }
    assert_eq!(pc.entry(&id(1)).tries, 3);
    let request = pc.next().unwrap();
    applied(&pc, &request);
    assert_eq!(pc.next_id(), Some(id(2)));
}

/// Each way out of the line: then the next one goes.
#[test]
fn the_next_command_waits_for_the_end_of_the_one_before() {
    type End = fn(&mut Pc);
    let ends: [(&str, State, End); 4] = [
        ("refused", State::Refused, |pc| {
            let request = pc.next().unwrap();
            refused(pc, &request, Code::NoRule);
        }),
        ("unclear there", State::Unclear, |pc| {
            let request = pc.next().unwrap();
            let id = id(1);
            pc.answer(
                &request,
                &a_receipt(&id, Outcome::Unclear, Some(Code::Crash)),
            );
        }),
        ("no answer in time", State::Unclear, |pc| {
            pc.next().unwrap();
            pc.after(6 * MINUTE);
        }),
        ("not sent in time", State::Expired, |pc| {
            let request = pc.next().unwrap();
            later(pc, &request, Code::StorageFull);
            pc.after(6 * MINUTE);
        }),
    ];
    for (name, state, end) in ends {
        let mut pc = pc();
        let mut first = command(1, Command::Stop);
        first.expires_at = in_seconds(pc.now, 5 * MINUTE);
        pc.put(&first);
        pc.put(&command(2, Command::Wake));
        end(&mut pc);
        pc.look();
        assert_eq!(pc.entry(&id(1)).state, state, "{name}");
        // The query goes after it.
        assert_eq!(pc.next_id(), Some(id(2)), "{name}");
    }
}

/// A pause is for messages (section 7.3).
#[test]
fn a_command_goes_through_a_pause_here() {
    for pause in cq::bridge::fixtures::PAUSES {
        let pc = pc();
        pause(&pc.root);
        pc.put(&entry(1));
        pc.put(&command(2, Command::Pause));
        assert_eq!(pc.look().len(), 1);
        let request = pc.next().unwrap();
        assert_eq!(id_of(&request).as_str(), id(2));
        applied(&pc, &request);
        assert!(pc.look().is_empty() && pc.next().is_none());
        pc.is(&id(1), State::Waiting, None);
    }
}

/// Each has its own limit there, and a pause there holds messages only.
#[test]
fn a_wait_of_the_messages_is_none_for_the_commands_and_the_other_way_round() {
    for restart in [false, true] {
        let again = |pc: &mut Pc| {
            if restart {
                pc.restart();
            }
        };
        let mut pc = pc();
        pc.put(&entry(1));
        let request = pc.next().unwrap();
        later(&pc, &request, Code::Paused);
        again(&mut pc);
        pc.put(&command(2, Command::Resume));
        let request = pc.next().unwrap();
        assert_eq!(id_of(&request).as_str(), id(2));
        later(&pc, &request, Code::Limit);
        pc.is(&id(2), State::Waiting, Some(Code::Limit));
        again(&mut pc);
        pc.put(&command(3, Command::Pause));
        assert!(pc.look().is_empty() && pc.next().is_none());

        // The messages go on a little later.
        pc.after(30);
        pc.sender.talk(&value("mac"), |talk| {
            let later = &mut talk.later;
            assert!(later.messages.is_some() && later.control.is_some());
            later.messages = None;
        });
        pc.put(&entry(4));
        assert_eq!(pc.next_id(), Some(id(4)));
        pc.after(32);
        assert_eq!(pc.next_id(), Some(id(2)));
    }
}

/// The line of messages was made while it had to wait.
#[test]
fn a_command_goes_first_again_after_its_wait() {
    let mut pc = pc();
    pc.put(&command(1, Command::Stop));
    for n in 2..=4 {
        pc.put(&entry(n));
    }
    pc.look();
    let request = pc.next().unwrap();
    later(&pc, &request, Code::StorageFull);
    assert_eq!(pc.next_id(), Some(id(2)));
    pc.look();
    pc.after(61);
    assert_eq!(pc.next_id(), Some(id(3)));
    pc.after(1);
    pc.look();
    assert_eq!(pc.next_id(), Some(id(1)));
}

/// The wait is for the next commands too, also when the one that heard of it
/// has expired.
#[test]
fn a_limit_for_commands_outlives_the_command() {
    for restart in [false, true] {
        let mut pc = pc();
        let mut first = command(1, Command::Pause);
        first.expires_at = in_seconds(pc.now, 30);
        pc.put(&first);
        pc.put(&command(2, Command::Resume));
        let request = pc.next().unwrap();
        later(&pc, &request, Code::Limit);
        pc.after(31);
        pc.look();
        pc.is(&id(1), State::Expired, Some(Code::Limit));
        if restart {
            pc.restart();
        }
        assert!(pc.look().is_empty() && pc.next().is_none());
        pc.after(31);
        assert_eq!(pc.look().len(), 1);
        assert_eq!(pc.next_id(), Some(id(2)));
    }
}

/// The rule is the one of this command, of this session and for this target.
#[test]
fn without_its_own_rule_a_command_waits_and_then_expires() {
    for (kind, others) in [(Command::Pause, ["resume"]), (Command::Resume, ["pause"])] {
        let mut pc = Pc::new();
        allow(&pc, &others);
        pc.put(&command(1, kind));
        assert!(pc.look().is_empty() && pc.next().is_none());
        pc.is(&id(1), State::Waiting, Some(Code::NoRule));
        pc.after(10 * MINUTE);
        pc.look();
        pc.is(&id(1), State::Expired, Some(Code::NoRule));
    }
    for (what, change) in [
        (
            "another session",
            (
                "from = \"queue-admin\"\ncommand = \"stop\"",
                "from = \"other\"\ncommand = \"stop\"",
            ),
        ),
        (
            "another command",
            ("command = \"stop\"", "command = \"wake\""),
        ),
    ] {
        let pc = Pc::new();
        let text = pc.rules();
        // The rule for `wake` is in the example too, and none may be twice.
        let wake =
            "[[control]]\nfrom = \"queue-admin\"\ncommand = \"wake\"\ntarget = \"mac-builder\"\n";
        let text = edit(&edit(&text, wake, ""), change.0, change.1);
        pc.write_edited(&text);
        accept(&pc.setup, &text);
        pc.put(&command(1, Command::Stop));
        assert!(pc.look().is_empty() && pc.next().is_none(), "{what}");
        pc.is(&id(1), State::Waiting, Some(Code::NoRule));
    }
}

/// A `pause` that waits for its rule goes before the `resume` that was asked
/// for after it, or not at all.
#[test]
fn a_command_without_a_rule_is_not_overtaken() {
    let mut pc = Pc::new();
    allow(&pc, &["resume"]);
    pc.put(&command(1, Command::Pause));
    pc.put(&command(20, Command::Resume));
    pc.put(&entry(3));
    pc.look();
    assert_eq!(pc.next_id(), Some(id(3)));
    allow(&pc, &["pause", "resume"]);
    pc.look();
    let request = pc.next().unwrap();
    assert_eq!(id_of(&request).as_str(), id(1));
    applied(&pc, &request);
    let request = pc.next().unwrap();
    assert_eq!(id_of(&request).as_str(), id(20));
    applied(&pc, &request);

    allow(&pc, &["resume"]);
    pc.put(&command(4, Command::Pause));
    pc.put(&command(300, Command::Resume));
    pc.look();
    assert!(pc.next_id() == Some(id(3)) && pc.entry(&id(300)).tries == 0);
    pc.after(10 * MINUTE);
    pc.look();
    pc.is(&id(4), State::Expired, Some(Code::NoRule));
    assert_eq!(pc.next_id(), Some(id(300)));
}

/// The session or the computer was removed and added again. What was asked
/// for the old one is not for the new one.
#[test]
fn a_command_is_for_the_registration_that_it_was_made_for() {
    for (kind, registration) in [
        (Command::Pause, MAC),
        (Command::Stop, MAC),
        (Command::Stop, MAC_BUILDER),
    ] {
        let mut pc = pc();
        pc.put(&command(1, kind));
        let text = fs::read_to_string(pc.setup.accepted_path()).unwrap();
        let last = registration.chars().last().unwrap();
        let other = format!(
            "{}{}",
            &registration[..registration.len() - 1],
            if last == '0' { '1' } else { '0' }
        );
        assert!(text.contains(registration));
        pc.setup
            .write_accepted_raw(&text.replace(registration, &other));
        assert!(pc.look().is_empty(), "{kind:?} {registration}");
        assert!(pc.next().is_none(), "{kind:?} {registration}");
        pc.is(&id(1), State::Waiting, Some(Code::Removed));
        pc.after(10 * MINUTE);
        pc.look();
        pc.is(&id(1), State::Expired, Some(Code::Removed));
    }
}

/// After ten minutes nobody sends it, also when nothing looked at it since.
#[test]
fn an_old_command_is_never_sent() {
    let mut pc = pc();
    pc.put(&command(1, Command::Stop));
    pc.put(&command(2, Command::Wake));
    pc.next().unwrap();
    let expires = pc.entry(&id(1)).expires_at.get();
    pc.now = expires;
    assert_eq!(pc.next_id(), Some(id(1)));
    pc.now = in_seconds(expires, 1).get();
    assert_eq!(pc.next_id(), Some(id(2)));
    pc.look();
    pc.is(&id(1), State::Unclear, None);
    pc.after(1);
    let Some(Frame::Query(query)) = pc.next() else {
        panic!("only a query is left");
    };
    assert_eq!(
        (query.transfer_id.as_str(), query.kind),
        (&*id(1), QueryKind::Control)
    );
    // The other side has never heard of it.
    let unknown = a_receipt(&id(1), Outcome::Unknown, None);
    pc.answer(&Frame::Query(query), &unknown);
    pc.is(&id(1), State::Expired, None);
}

/// Nothing is sent before the entry says so on the disk, and an answer that is
/// there is not asked for again.
#[test]
fn a_bridge_that_ends_at_any_step_of_a_command_goes_on() {
    for step in ["send.tried", "send.answered", "send.moved"] {
        let mut pc = pc();
        pc.put(&command(1, Command::Pause));
        pc.put(&command(2, Command::Resume));
        let mut sent = Vec::new();
        let disk = Disk::watch();
        let ended = disk.crash_after(step, || {
            let request = pc.next().unwrap();
            sent.push(id_of(&request).to_string());
            applied(&pc, &request);
        });
        assert!(ended.is_none(), "{step}");
        disk.power_cut();
        pc.restart();
        pc.look();
        while let Some(request) = pc.next() {
            sent.push(id_of(&request).to_string());
            applied(&pc, &request);
            assert!(sent.len() <= 3, "{step} {sent:?}");
        }
        assert_eq!(sent, [1, 2].map(id), "{step}");
        pc.is(&id(1), State::Applied, None);
        pc.is(&id(2), State::Applied, None);
    }
}

/// The turn of another entry comes after the commands, and is not lost.
#[test]
fn a_turn_waits_for_the_commands() {
    let (mut pc, mac) = (pc(), Mac::new());
    pc.put(&entry(1));
    pc.next().unwrap();
    let last = TURN_AFTER + 5;
    for n in 2..=last {
        pc.put(&entry(n));
    }
    pc.restart();
    for _ in 0..TURN_AFTER {
        let request = pc.next().unwrap();
        pc.answer(&request, &mac.take(&request, pc.now));
    }
    for n in [50, 51] {
        pc.put(&command(n, Command::Wake));
        pc.look();
    }
    for n in [50, 51] {
        let request = pc.next().unwrap();
        assert_eq!(id_of(&request).as_str(), id(n));
        applied(&pc, &request);
    }
    assert_eq!(pc.next_id(), Some(id(1)));
    assert_eq!(pc.next_id(), Some(id(TURN_AFTER + 2)));
}

/// Another program has the first command open. Nobody can tell what it is, so
/// no other one goes, and a message does.
#[test]
fn a_command_that_cannot_be_read_now_is_not_overtaken() {
    let pc = pc();
    pc.put(&command(1, Command::Pause));
    pc.put(&command(2, Command::Resume));
    pc.put(&entry(3));
    let path = pc
        .bridge
        .transfer(Folder::Outbox, &value("mac"), &value(&id(1)));
    // The last look has found no wait in the files.
    pc.look();
    let aside = pc.setup.root().join("aside");
    fs::rename(&path, &aside).unwrap();
    // No system reads a file that is this long.
    fs::write(&path, vec![b' '; 5 << 20]).unwrap();
    assert_eq!(pc.next_id(), Some(id(3)));
    assert!(pc.next().is_some_and(|f| id_of(&f).as_str() == id(3)));
    fs::rename(&aside, &path).unwrap();
    pc.look();
    assert_eq!(pc.next_id(), Some(id(1)));
}

/// Put a file for the entry `n` that no system reads, because it is so long,
/// with the time `ahead` seconds from now. Returns its path.
fn put_unreadable(pc: &Pc, n: u32, ahead: i64) -> PathBuf {
    let path = pc
        .bridge
        .transfer(Folder::Outbox, &value("mac"), &value(&id(n)));
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, vec![b' '; 5 << 20]).unwrap();
    let file = fs::File::options().write(true).open(&path).unwrap();
    let time = in_seconds(pc.now, ahead).get();
    file.set_modified(time.into()).unwrap();
    path
}

/// It counts from the time of the file, or from when it was seen first when
/// that time is too far ahead to be true. A new bridge does not know the waits
/// of the last one, so then messages are held up too.
#[test]
fn a_file_that_can_never_be_read_holds_up_others_for_a_while() {
    // Of no use either: a file whose time cannot be read.
    assert_eq!(written(Path::new("none.json"), Timestamp::now()), None);
    for (ahead, from) in [(-300, -300), (30 * MINUTE, 30 * MINUTE), (2 * DAY, 0)] {
        for is_new in [false, true] {
            let case = format!("{ahead} {is_new}");
            let mut pc = pc();
            if !is_new {
                assert!(pc.next().is_none());
            }
            put_unreadable(&pc, 1, ahead);
            let mut pause = command(2, Command::Pause);
            pause.expires_at = in_seconds(pc.now, DAY);
            pc.put(&pause);
            assert!(pc.next().is_none(), "{case}");
            pc.after(from + 10 * MINUTE);
            assert!(pc.next().is_none(), "{case}");
            pc.after(1);
            pc.put(&entry(3));
            let request = pc.next().unwrap();
            assert_eq!(id_of(&request).as_str(), id(2), "{case}");
            // This `later` says nothing about messages.
            later(&pc, &request, Code::Limit);
            if is_new {
                assert!(pc.next().is_none(), "{case}");
                pc.after(60 * MINUTE + MARGIN - 10 * MINUTE - 1);
                applied(&pc, &pc.next().unwrap());
                assert!(pc.next().is_none(), "{case}");
                pc.after(1);
            }
            assert_eq!(pc.next_id(), Some(id(3)), "{case}");
        }
    }
}

/// At the first look its time is too far ahead, and a few minutes later it is
/// not. That gives it no more time.
#[test]
fn a_file_from_ahead_holds_up_commands_for_70_minutes_at_most() {
    for ahead in [60 * MINUTE, 61 * MINUTE, 65 * MINUTE, 69 * MINUTE] {
        let mut pc = pc();
        assert!(pc.next().is_none());
        put_unreadable(&pc, 1, ahead);
        let mut pause = command(2, Command::Pause);
        pause.expires_at = in_seconds(pc.now, DAY);
        pc.put(&pause);
        assert!(pc.next().is_none(), "{ahead}");
        for _ in 0..7 {
            pc.after(10 * MINUTE);
            assert!(pc.next().is_none(), "{ahead}");
        }
        pc.after(1);
        assert_eq!(pc.next_id(), Some(id(2)), "{ahead}");
    }
}

/// When it was seen first is forgotten once it was read, and after the clock
/// was set back.
#[test]
fn a_file_that_cannot_be_read_again_counts_anew() {
    let mut pc = pc();
    assert!(pc.next().is_none());
    let mut pause = command(2, Command::Pause);
    pause.expires_at = in_seconds(pc.now, DAY);
    pc.put(&pause);
    put_unreadable(&pc, 1, 2 * DAY);
    assert!(pc.next().is_none());
    pc.after(9 * MINUTE);
    // Too late to go, so nothing waits for it.
    let mut old = command(1, Command::Pause);
    old.expires_at = old.queued_at;
    pc.put(&old);
    applied(&pc, &pc.next().unwrap());
    put_unreadable(&pc, 1, 2 * DAY);
    let resume = Entry {
        expires_at: in_seconds(pc.now, DAY),
        ..command(3, Command::Resume)
    };
    pc.put(&resume);
    assert!(pc.next().is_none());
    pc.after(2 * MINUTE);
    assert!(pc.next().is_none());

    pc.after(-3 * HOUR);
    assert!(pc.next().is_none());
    pc.after(10 * MINUTE);
    assert!(pc.next().is_none());
    pc.after(1);
    assert_eq!(pc.next_id(), Some(id(3)));
}

/// To look into the files can take long. What counts is the time right before
/// the entry says `tried`.
#[test]
fn a_command_that_expires_while_the_files_are_read_does_not_go() {
    let pc = pc();
    let pause = command(1, Command::Pause);
    pc.put(&pause);
    let calls = Cell::new(0);
    let next = |step: i64| {
        calls.set(0);
        let clock = || {
            calls.set(calls.get() + 1);
            in_seconds(pc.now, (calls.get() - 1) * step).get()
        };
        let next = pc
            .sender
            .take_next(&pc.caller("mac"), &|| Ok(()), &clock)
            .unwrap();
        (next, in_seconds(pc.now, (calls.get() - 1) * step))
    };
    assert!(next(20 * MINUTE).0.is_none());
    assert_eq!(pc.entry(&id(1)), pause);
    let (sent, last) = next(1);
    assert!(sent.is_some());
    assert!(last > pc.now.into());
    assert_eq!(pc.entry(&id(1)).last_try, Some(last));
}
