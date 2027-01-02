//! Commands from another computer (sections 11.2 to 11.4).

use std::sync::Barrier;
use std::thread;
use std::time::Duration;

use cq::bridge::aliases::Command;
use cq::bridge::fixtures::{PAUSES, alias_list};
use cq::bridge::flags::{Hold, Stop as StopFlag};
use cq::faults::{Disk, Step as At};
use cq::remote::{self, Settled, settle};
use cq::sleep;
use cq::timefmt::rfc3339;

use super::*;
use crate::receive::control::look_twice;
use crate::wire::Control;
use Command::{Pause, Resume, Stop as StopIt, Wake};

const NAME: &str = "queue-admin";
/// Each durable step, in their order.
const STEPS: [&str; 5] = [
    "receive.prepared",
    "receive.carried_out",
    "receive.finished",
    "receive.unstaged",
    "receive.cleared",
];

fn id(n: u32) -> String {
    format!("{n:032x}")
}

/// What `admin` asks for, with the transfer ID `n`.
fn command(n: u32, command: Command) -> Frame {
    with(n, command, "admin", QUEUED)
}

fn with(n: u32, command: Command, from: &str, queued_at: &str) -> Frame {
    let target = command.for_session().then_some(NAME);
    Frame::Control(Control::new(
        value(&id(n)),
        command,
        from,
        target,
        value(queued_at),
    ))
}

/// The PC, where `admin` on the Mac and `admin` on the NAS may use every
/// command.
fn pc() -> Pc {
    let pc = Pc::new();
    let rule = |from, command, target| {
        format!(
            "[[control]]\nfrom = \"{from}\"\ncommand = \"{command}\"\ntarget = \"{target}\"\n\n"
        )
    };
    let all = [
        rule("mac-admin", "stop", NAME),
        rule("mac-admin", "wake", NAME),
        rule("nas-admin", "pause", "pc"),
        rule("nas-admin", "resume", "pc"),
        rule("nas-admin", "stop", NAME),
        rule("nas-admin", "wake", NAME),
    ];
    pc.accept("[scopes]\n", &format!("{}[scopes]\n", all.concat()));
    pc
}

impl Pc {
    /// The registration of a computer in force.
    fn registration_of(&self, computer: &str) -> Registration {
        let computer = &self.setup.read_accepted().computers[&value::<ComputerName>(computer)];
        computer.registration.clone().unwrap()
    }

    fn hold(&self, computer: &str) -> PathBuf {
        self.bridge.hold(&self.registration_of(computer))
    }

    fn flag(&self, computer: &str) -> PathBuf {
        let registration = self.registration_of(computer);
        self.bridge.stop(&registration, NAME).unwrap()
    }

    /// What the two kinds of command change, for the Mac.
    fn target(&self, command: Command) -> PathBuf {
        if command.for_session() {
            self.flag("mac")
        } else {
            self.hold("mac")
        }
    }

    /// The Mac has asked for the opposite, so that `command` has something
    /// to change.
    fn ready_for(&mut self, command: Command) {
        let first = match command {
            Resume => Pause,
            Wake => StopIt,
            Pause | StopIt => return,
        };
        self.asks(900, first, Outcome::Applied, None);
    }

    #[track_caller]
    fn asks(&mut self, n: u32, what: Command, outcome: Outcome, code: Option<Code>) {
        let receipt = self.ask(&command(n, what));
        assert_eq!((receipt.outcome, receipt.code), (outcome, code), "{what:?}");
    }

    #[track_caller]
    fn nas_asks(&mut self, n: u32, what: Command, outcome: Outcome, code: Option<Code>) {
        let receipt = self.try_ask("nas", &command(n, what), BYTES).unwrap();
        assert_eq!((receipt.outcome, receipt.code), (outcome, code), "{what:?}");
    }

    /// Everything that a command could change.
    fn flags(&self) -> Vec<(PathBuf, Vec<u8>)> {
        let paths = [
            self.root.pause(),
            self.root.sleep_file(NAME),
            self.hold("mac"),
            self.hold("nas"),
            self.flag("mac"),
            self.flag("nas"),
        ];
        let found = paths.into_iter().map(|p| (p.clone(), fs::read(p).ok()));
        found.filter_map(|(p, b)| Some((p, b?))).collect()
    }

    /// The bridge ends after `step` of `what`, and the power is cut.
    fn ends_after(&mut self, step: &str, what: Command) {
        let disk = Disk::watch();
        let ended = disk.crash_after(step, || self.ask(&command(1, what)));
        assert!(ended.is_none(), "{step}");
        disk.power_cut();
        self.restart();
    }
}

const ALL: [Command; 4] = [Pause, Resume, StopIt, Wake];
const APPLIED: Outcome = Outcome::Applied;
const ALREADY: Option<Code> = Some(Code::Already);

#[test]
fn a_pause_is_a_hold_and_resume_ends_it() {
    let mut pc = pc();
    let frame = command(1, Pause);
    let receipt = pc.ask(&frame);
    let Frame::Control(control) = &frame else {
        unreachable!()
    };
    let expected = Receipt {
        digest: Some(control.digest()),
        stored_at: Some(pc.now.into()),
        ..super::super::receipt(&value(&id(1)), APPLIED, None)
    };
    assert_eq!(receipt, expected);
    control.check_answer(&receipt).unwrap();
    let hold: Hold = bridge::read(&pc.hold("mac")).unwrap();
    let expected = Hold {
        computer: value("mac"),
        by: "mac-admin".to_owned(),
        time: pc.now.into(),
        transfer_id: value(&id(1)),
    };
    assert_eq!(hold, expected);
    assert!(pause::is_paused(&pc.root));
    // It is one pause, whoever asked and how often.
    pc.pass(60);
    pc.asks(2, Pause, APPLIED, ALREADY);
    assert_eq!(bridge::read::<Hold>(&pc.hold("mac")).unwrap(), expected);
    pc.asks(3, Resume, APPLIED, None);
    assert!(!pause::is_paused(&pc.root) && pc.flags().is_empty());
    pc.asks(4, Resume, APPLIED, ALREADY);
    assert!(pc.messages().is_empty() && pc.open().is_empty());
    let line = |n, outcome| {
        format!("in control applied computer=mac from=mac-admin target=pc {n}{outcome}")
    };
    let lines = [
        line("command=pause", format!(" transfer={}", id(1))),
        line("command=pause", format!(" transfer={} code=already", id(2))),
        line("command=resume", format!(" transfer={}", id(3))),
        line(
            "command=resume",
            format!(" transfer={} code=already", id(4)),
        ),
    ];
    assert_eq!(pc.lines, lines);
}

#[test]
fn a_stop_is_a_flag_and_wake_ends_it() {
    let mut pc = pc();
    pc.asks(1, StopIt, APPLIED, None);
    let flag: StopFlag = bridge::read(&pc.flag("mac")).unwrap();
    let expected = StopFlag {
        by: "mac-admin".to_owned(),
        time: pc.now.into(),
        transfer_id: value(&id(1)),
        reason: "asked by mac".to_owned(),
    };
    assert_eq!(flag, expected);
    assert!(sleep::is_asleep(&pc.root, NAME) && !pause::is_paused(&pc.root));
    pc.pass(60);
    pc.asks(2, StopIt, APPLIED, ALREADY);
    assert_eq!(bridge::read::<StopFlag>(&pc.flag("mac")).unwrap(), expected);
    pc.asks(3, Wake, APPLIED, Some(Code::FlagOnly));
    assert!(!sleep::is_asleep(&pc.root, NAME) && pc.flags().is_empty());
    pc.asks(4, Wake, APPLIED, ALREADY);
    // It starts no session, and tells none.
    assert!(pc.messages().is_empty());
    let line = format!(
        "in control applied computer=mac from=mac-admin target=queue-admin command=wake transfer={} code=flag-only",
        id(3)
    );
    assert_eq!(pc.lines[2], line);
}

/// As `cq status` says it.
#[test]
fn wake_says_whether_a_watcher_runs() {
    let watcher = |pc: &Pc, seconds: i64| {
        let beat = timefmt::now().as_second() - seconds;
        let beat = rfc3339(Timestamp::from_second(beat).unwrap());
        for (path, text) in [
            (pc.root.heartbeat(NAME), &*beat),
            // Nobody can look for a process without an ID.
            (pc.root.pid_file(NAME), ""),
        ] {
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        }
    };
    for (seconds, code) in [(0, None), (24 * 60 * 60, Some(Code::FlagOnly))] {
        let mut pc = pc();
        pc.asks(1, StopIt, APPLIED, None);
        watcher(&pc, seconds);
        pc.asks(2, Wake, APPLIED, code);
    }
}

/// A flag that `cq wake` removes at that moment can give "access denied" on
/// Windows.
#[test]
fn a_look_that_fails_gets_one_more_try() {
    let looks = |found: &[Option<ErrorKind>]| {
        let mut found = found.iter();
        let result = look_twice(|| match found.next().unwrap() {
            Some(kind) => Err((*kind).into()),
            None => Ok(()),
        });
        (result.map_err(|e| e.kind()), found.len())
    };
    let (gone, denied) = (ErrorKind::NotFound, ErrorKind::PermissionDenied);
    assert_eq!(looks(&[None, None]), (Ok(()), 1));
    assert_eq!(looks(&[Some(gone), None]), (Err(gone), 1));
    assert_eq!(looks(&[Some(denied), None]), (Ok(()), 0));
    assert_eq!(looks(&[Some(denied), Some(gone)]), (Err(gone), 0));
    assert_eq!(looks(&[Some(denied), Some(denied), None]), (Err(denied), 1));
}

/// For a moment nobody can tell whether there are other flags.
#[test]
fn a_wake_looks_twice_for_other_flags() {
    for (ends, outcome, code) in [
        (true, APPLIED, Code::FlagOnly),
        (false, APPLIED, Code::StillAsleep),
    ] {
        let mut pc = pc();
        pc.asks(1, StopIt, APPLIED, None);
        let stops = pc.bridge.folder(Folder::Stops);
        let disk = Disk::watch();
        let dir = stops.clone();
        // A move frees the name at once. After a removal, Windows can keep it
        // for as long as another program has something in there open.
        let aside = pc.setup.root().join("aside");
        disk.at_step("receive.flag_gone", move || {
            fsutil::move_with_retry(&dir, &aside).unwrap();
            fs::write(&dir, "").unwrap();
        });
        disk.at_step("receive.look_again", move || {
            if ends {
                fs::remove_file(&stops).unwrap();
            }
        });
        pc.asks(2, Wake, outcome, Some(code));
    }
}

/// Each ends what it set itself, and nothing else.
#[test]
fn stop_and_wake_next_to_a_local_sleep_in_every_order() {
    type Act = fn(&mut Pc);
    let sleep: Act = |pc| sleep::sleep(&pc.root, NAME, NAME, Some("mine")).unwrap();
    let wake: Act = |pc| assert!(sleep::wake(&pc.root, NAME, NAME).unwrap());
    let mac_stops: Act = |pc| drop(pc.ask(&command(1, StopIt)));
    let nas_stops: Act = |pc| drop(pc.try_ask("nas", &command(2, StopIt), BYTES).unwrap());
    let (still, not_yours) = (Some(Code::StillAsleep), Some(Code::NotYours));
    let refused = Outcome::Refused;
    let cases: [(&[Act], Outcome, Option<Code>, usize); 9] = [
        (&[], APPLIED, ALREADY, 0),
        (&[sleep], refused, not_yours, 1),
        (&[nas_stops], refused, not_yours, 1),
        (&[sleep, mac_stops], APPLIED, still, 1),
        (&[mac_stops, sleep], APPLIED, still, 1),
        (&[nas_stops, mac_stops], APPLIED, still, 1),
        (&[mac_stops, nas_stops, sleep], APPLIED, still, 2),
        (&[sleep, mac_stops, nas_stops, wake], APPLIED, ALREADY, 0),
        (&[mac_stops, wake, sleep], refused, not_yours, 1),
    ];
    for (i, (acts, outcome, code, left)) in cases.into_iter().enumerate() {
        let mut pc = pc();
        acts.iter().for_each(|act| act(&mut pc));
        let mut expected = pc.flags();
        expected.retain(|(path, _)| *path != pc.flag("mac"));
        assert_eq!(expected.len(), left, "{i}");
        pc.asks(3, Wake, outcome, code);
        assert_eq!(pc.flags(), expected, "{i}");
        assert!(pc.messages().is_empty());
    }
}

#[test]
fn resume_ends_only_the_hold_of_its_own_computer() {
    let mut pc = pc();
    for pause in PAUSES {
        pause(&pc.root);
    }
    pc.nas_asks(1, Pause, APPLIED, None);
    // That of an earlier stay of the Mac.
    let earlier = pc.bridge.hold(&value(&"e".repeat(32)));
    fs::copy(pc.hold("mac"), &earlier).unwrap();
    // All of this goes on during a pause.
    pc.asks(2, Resume, APPLIED, None);
    pc.asks(3, Resume, APPLIED, ALREADY);
    assert!(!pc.hold("mac").exists());
    assert!(pc.root.pause().exists() && pc.hold("nas").exists() && earlier.exists());
    pc.asks(4, StopIt, APPLIED, None);
    pc.asks(5, Pause, APPLIED, None);
    assert_eq!(pause::holds(&pc.root).len(), 3);
}

/// What no rule here allows is refused, and nothing is written.
#[test]
fn what_no_control_rule_allows_is_refused() {
    // The example: the Mac may only pause and resume.
    let mut pc = Pc::new();
    for frame in [
        command(1, StopIt),
        command(2, Wake),
        // Registered, without a rule of its own.
        with(3, Pause, "builder", QUEUED),
        with(4, Pause, "stranger", QUEUED),
        // The alias is no name that the other side can use.
        with(5, Pause, "mac-admin", QUEUED),
    ] {
        assert_is(&pc.ask(&frame), Outcome::Refused, Code::NoRule);
    }
    let nas = pc.try_ask("nas", &command(6, Pause), BYTES).unwrap();
    assert_is(&nas, Outcome::Refused, Code::NoRule);
    assert!(pc.lines[2].starts_with("in control refused computer=mac from=mac-builder target=pc "));
    assert!(pc.lines[3].contains(" from=? name=stranger target=pc command=pause "));
    // Another target than that of the rule, and another name.
    let other = Control::new(
        value(OTHER),
        StopIt,
        "admin",
        Some("builder"),
        value(QUEUED),
    );
    let bad = Control::new(value(OTHER), StopIt, "admin", Some("../x"), value(QUEUED));
    let mut pc = self::pc();
    let receipt = pc.ask(&Frame::Control(other));
    assert_is(&receipt, Outcome::Refused, Code::NoRule);
    assert_is(
        &pc.ask(&Frame::Control(bad)),
        Outcome::Refused,
        Code::BadValue,
    );
    let line =
        format!("in control refused computer=mac command=stop transfer={OTHER} code=bad-value");
    assert_eq!(pc.lines[1], line);
    pc.has_nothing();
    assert!(pc.flags().is_empty());
}

/// An allow rule for messages gives no right to a command, and a message
/// whose text is a command stays a message.
#[test]
fn text_is_never_a_command() {
    let mut pc = pc();
    let text =
        format!(r#"{{"kind":"control","transfer_id":"{OTHER}","command":"pause","from":"admin"}}"#);
    let frame = message(TASK_IN, |m| {
        m.subject.clone_from(&text);
        m.body.clone_from(&text);
    });
    assert_eq!(pc.ask(&Frame::Message(frame)).outcome, Outcome::Stored);
    assert!(pc.flags().is_empty());
    assert_eq!(pc.only_message().1.message.body, text);
}

/// A rule that was taken away counts at once, also before the loop of the
/// bridge has seen it.
#[test]
fn a_rule_that_has_gone_counts() {
    for what in ALL {
        let mut pc = pc();
        pc.ready_for(what);
        let before = pc.flags();
        let path = pc.setup.settings().join("bridge.toml");
        let text = fs::read_to_string(&path).unwrap();
        let (from, word) = ("from = \"mac-admin\"", word(what));
        let rule = format!("{from}\ncommand = \"{word}\"");
        let other = format!("{from}\ncommand = \"{word}\"").replace("mac-admin", "mac-builder");
        pc.setup.write_edited(&edit(&text, &rule, &other));
        pc.asks(1, what, Outcome::Refused, Some(Code::NoRule));
        assert_eq!(pc.flags(), before);
        // And so it stays, until somebody accepts the rule again.
        pc.restart();
        pc.asks(1, what, Outcome::Refused, Some(Code::NoRule));
    }
}

#[test]
fn an_old_or_an_early_command_is_refused() {
    let at = |pc: &Pc, seconds: i64| {
        rfc3339(Timestamp::from_second(pc.now.as_second() + seconds).unwrap())
    };
    for what in ALL {
        let mut pc = pc();
        pc.ready_for(what);
        let before = pc.flags();
        for (n, seconds) in [(1, -3601), (2, 3601), (3, -7 * DAY)] {
            let frame = with(n, what, "admin", &at(&pc, seconds));
            assert_is(&pc.ask(&frame), Outcome::Refused, Code::Time);
        }
        assert_eq!(pc.flags(), before);
        for (n, seconds) in [(4, -3600), (5, 3600)] {
            let frame = with(n, what, "admin", &at(&pc, seconds));
            assert_eq!(pc.ask(&frame).outcome, APPLIED);
        }
    }
}

/// The record answers, so an old command does nothing, whatever has happened
/// since.
#[test]
fn a_command_that_comes_again_does_nothing() {
    for what in ALL {
        let mut pc = pc();
        pc.ready_for(what);
        let first = pc.ask(&command(1, what));
        assert_eq!(first.outcome, APPLIED);
        // Somebody here has changed it back.
        let path = pc.target(what);
        match fs::read(&path) {
            Ok(_) => fs::remove_file(&path).unwrap(),
            Err(_) => fs::write(&path, "x").unwrap(),
        }
        let now = pc.flags();
        for hours in [0, 1, 24] {
            pc.pass(hours * 60 * 60);
            pc.restart();
            assert_eq!(pc.ask(&command(1, what)), first);
            let query = Query {
                transfer_id: value(&id(1)),
                kind: QueryKind::Control,
                queued_at: value(QUEUED),
            };
            assert_eq!(pc.ask(&Frame::Query(query)), first);
            assert_eq!(pc.flags(), now);
        }
        // The same ID for anything else is an error or an attack.
        let other = with(1, what, "admin", SOON);
        assert_is(&pc.ask(&other), Outcome::Unclear, Code::IdReused);
        let nas = pc.try_ask("nas", &command(1, what), BYTES).unwrap();
        assert_is(&nas, Outcome::Unclear, Code::IdReused);
        // Without its record, nobody knows.
        fs::remove_file(pc.bridge.receipt(&value(&id(1)))).unwrap();
        let time = value(QUEUED);
        let replay = Replay { time };
        pc.bridge.write(&pc.bridge.replay(), &replay).unwrap();
        pc.asks(1, what, Outcome::Unclear, Some(Code::Pruned));
        assert_eq!(pc.flags(), now);
    }
}

/// Also when it could remove a flag by now.
#[test]
fn a_refused_wake_stays_refused() {
    let mut pc = pc();
    sleep::sleep(&pc.root, NAME, NAME, None).unwrap();
    pc.asks(1, Wake, Outcome::Refused, Some(Code::NotYours));
    assert_eq!(pc.lines.len(), 1);
    pc.asks(2, StopIt, APPLIED, None);
    let before = pc.flags();
    pc.restart();
    pc.asks(1, Wake, Outcome::Refused, Some(Code::NotYours));
    assert_eq!(pc.flags(), before);
}

/// It is another computer now. What it set before, only the owner can end.
#[test]
fn a_computer_that_was_added_again_has_no_part_in_its_old_holds() {
    let mut pc = pc();
    pc.asks(1, Pause, APPLIED, None);
    pc.asks(2, StopIt, APPLIED, None);
    let (hold, flag) = (pc.hold("mac"), pc.flag("mac"));
    let path = pc.setup.settings().join("state/bridge/accepted.toml");
    let text = fs::read_to_string(&path).unwrap();
    fs::write(&path, text.replace(MAC, &"e".repeat(32))).unwrap();
    assert_ne!(pc.hold("mac"), hold);
    pc.asks(1, Pause, Outcome::Unclear, Some(Code::IdReused));
    pc.asks(3, Resume, APPLIED, ALREADY);
    pc.asks(4, Wake, Outcome::Refused, Some(Code::NotYours));
    pc.asks(5, Pause, APPLIED, None);
    pc.asks(6, Resume, APPLIED, None);
    pc.asks(7, StopIt, APPLIED, None);
    pc.asks(8, Wake, APPLIED, Some(Code::StillAsleep));
    assert!(hold.exists() && flag.exists());
    remote::lift(&pc.root, &mut Owner, "mac").unwrap();
    sleep::wake(&pc.root, NAME, NAME).unwrap();
    assert!(!hold.exists() && !flag.exists());
}

#[test]
fn over_the_limit_nothing_is_done() {
    let mut pc = pc();
    for n in 1..=30 {
        let what = if n % 2 == 1 { Pause } else { Resume };
        pc.asks(n, what, APPLIED, None);
    }
    assert_eq!(pc.lines.len(), 30);
    for _ in 0..3 {
        let receipt = pc.ask(&command(31, Pause));
        assert_is(&receipt, Outcome::Later, Code::Limit);
        assert!(receipt.retry_after.is_some());
    }
    assert!(pc.flags().is_empty() && pc.record(&id(31)).is_none());
    assert_eq!(pc.lines[30..], ["limit reached computer=mac kind=control"]);
    // A computer and a kind have a limit of their own, and what no rule
    // allows never gets better.
    assert_eq!(pc.ask(&task()).outcome, Outcome::Stored);
    pc.nas_asks(32, Pause, APPLIED, None);
    let stranger = with(33, Pause, "stranger", QUEUED);
    assert_is(&pc.ask(&stranger), Outcome::Refused, Code::NoRule);
    pc.pass(60 * 60);
    let now = rfc3339(pc.now);
    assert_eq!(pc.ask(&with(31, Pause, "admin", &now)).outcome, APPLIED);
}

/// The other computer can still pause this one when no message fits.
#[test]
fn a_command_needs_less_room_than_a_message() {
    const MIB: u64 = 1024 * 1024;
    let mut pc = pc();
    pc.receiver.free_space = |_| Ok(10 * MIB);
    assert_is(&pc.ask(&task()), Outcome::Later, Code::StorageFull);
    pc.asks(1, Pause, APPLIED, None);
    pc.receiver.free_space = |_| Ok(10 * MIB - 1);
    let receipt = pc.ask(&command(2, Resume));
    assert_is(&receipt, Outcome::Later, Code::StorageFull);
    assert_eq!(receipt.retry_after, Some(300));
    assert!(pc.hold("mac").exists() && pc.record(&id(2)).is_none());
}

/// Nobody can tell whether it was done, and the owner may have undone it. So
/// it is never done again.
#[test]
fn a_command_is_not_repeated_after_a_crash() {
    for what in ALL {
        for (i, step) in STEPS.into_iter().enumerate() {
            let mut pc = pc();
            pc.ready_for(what);
            let was_there = pc.target(what).exists();
            pc.ends_after(step, what);
            assert_eq!(pc.target(what).exists() != was_there, i > 0, "{step}");
            // Somebody here does the opposite meanwhile.
            let path = pc.target(what);
            if path.exists() {
                fs::remove_file(&path).unwrap();
            }
            let now = pc.flags();
            pc.lines.clear();
            let receipt = pc.ask(&command(1, what));
            if i < 2 {
                assert_is(&receipt, Outcome::Unclear, Code::Crash);
                assert!(pc.lines[0].starts_with("in control unclear computer=mac from=mac-admin "));
                assert!(pc.lines[0].ends_with(" code=crash recovered"));
            } else {
                assert_eq!(receipt.outcome, APPLIED, "{step}");
                assert!(pc.lines.is_empty());
            }
            assert_eq!(pc.ask(&command(1, what)), receipt);
            assert_eq!(pc.flags(), now);
            assert!(pc.open().is_empty());
        }
    }
}

/// The same when only the recovery at the start, or a query, comes after it.
#[test]
fn a_query_says_that_a_crash_has_made_it_unclear() {
    let mut pc = pc();
    pc.ends_after("receive.carried_out", Pause);
    pc.recover().unwrap();
    assert_eq!(pc.record(&id(1)).unwrap().code, Some(Code::Crash));
    let query = Query {
        transfer_id: value(&id(1)),
        kind: QueryKind::Control,
        queued_at: value(QUEUED),
    };
    assert_is(&pc.ask(&Frame::Query(query)), Outcome::Unclear, Code::Crash);
    assert!(pc.hold("mac").exists());
}

/// The owner says what became of it. That is the answer from then on, and
/// nothing is done again.
#[test]
fn what_the_owner_settles_is_the_answer() {
    for (settled, outcome, code) in [
        (Settled::Applied, APPLIED, None),
        (Settled::NotApplied, Outcome::Refused, Some(Code::NotStored)),
    ] {
        let mut pc = pc();
        pc.ends_after("receive.prepared", Pause);
        pc.recover().unwrap();
        let list = pc.bridge.remotes();
        pc.bridge.write(&list, &alias_list()).unwrap();
        settle(&pc.root, &mut Owner, "mac", &id(1), settled).unwrap();
        let query = Query {
            transfer_id: value(&id(1)),
            kind: QueryKind::Control,
            queued_at: value(QUEUED),
        };
        for request in [Frame::Query(query), command(1, Pause)] {
            let receipt = pc.ask(&request);
            assert_eq!((receipt.outcome, receipt.code), (outcome, code));
        }
        assert!(pc.flags().is_empty());
    }
}

/// A rename that fails is tried again, so every try fails.
fn fail(disk: &Disk, at: At, path: &Path) {
    let tries = if at == At::Rename {
        fsutil::RETRIES + 1
    } else {
        1
    };
    for _ in 0..tries {
        disk.at(at, path, || Err(io::Error::other("the disk fails")));
    }
}

/// At any of its files. Without an answer, the other side asks again.
#[test]
fn a_write_that_fails_has_no_answer_and_is_not_repeated() {
    for what in [Pause, StopIt] {
        for at in [At::Rename, At::Renamed] {
            let mut pc = pc();
            let files = [
                pc.file_of(Folder::Prepared, &id(1)),
                pc.target(what),
                pc.bridge.receipt(&value(&id(1))),
            ];
            for (i, path) in files.iter().enumerate() {
                let n = u32::try_from(i + 10).unwrap();
                let path = PathBuf::from(path.to_str().unwrap().replace(&id(1), &id(n)));
                let disk = Disk::watch();
                fail(&disk, at, &path);
                assert!(pc.fail(&command(n, what)).contains("the disk fails"));
                disk.power_cut();
                pc.restart();
                let before = pc.flags();
                let receipt = pc.ask(&command(n, what));
                if i == 0 && receipt.outcome == APPLIED {
                    // It did not begin, so it was not done either.
                    assert_eq!(before, []);
                    assert!(pc.target(what).exists());
                } else {
                    assert_is(&receipt, Outcome::Unclear, Code::Crash);
                    assert_eq!(pc.flags(), before);
                }
                let path = pc.target(what);
                if path.exists() {
                    fs::remove_file(path).unwrap();
                }
            }
        }
    }
}

/// What an answer says survives a power cut, also `already`.
#[test]
fn what_an_answer_says_is_on_the_disk() {
    for what in ALL {
        let mut pc = pc();
        pc.ready_for(what);
        let disk = Disk::watch();
        let was_there = pc.target(what).exists();
        pc.asks(1, what, APPLIED, (what == Wake).then_some(Code::FlagOnly));
        disk.power_cut();
        assert_ne!(pc.target(what).exists(), was_there, "{what:?}");
        pc.restart();
        pc.asks(2, what, APPLIED, ALREADY);
    }
}

/// A hold that was found may not be on the disk yet, and neither may a flag.
/// A flag whose flush fails stays as it is.
#[test]
fn what_it_finds_has_to_be_on_the_disk_first() {
    let mut pc = pc();
    pc.asks(1, Pause, APPLIED, None);
    pc.asks(2, StopIt, APPLIED, None);
    let before = pc.flags();
    let disk = Disk::watch();
    fail(&disk, At::Rename, &pc.hold("mac"));
    assert!(pc.fail(&command(3, Pause)).starts_with("make durable"));
    pc.asks(3, Pause, Outcome::Unclear, Some(Code::Crash));
    disk.fail_flush(&pc.flag("mac"));
    assert!(pc.fail(&command(4, StopIt)).starts_with("make durable"));
    pc.asks(4, StopIt, Outcome::Unclear, Some(Code::Crash));
    assert_eq!(pc.flags(), before);
    pc.asks(5, StopIt, APPLIED, ALREADY);
}

/// `cq wake` here comes between the look at the flag and the flush. It is
/// the later decision.
#[test]
fn a_flag_that_goes_during_a_second_stop_is_not_made_again() {
    let mut pc = pc();
    pc.asks(1, StopIt, APPLIED, None);
    let disk = Disk::watch();
    let root = pc.root.clone();
    disk.at_step("receive.flag_found", move || {
        assert!(sleep::wake(&root, NAME, NAME).unwrap());
    });
    pc.asks(2, StopIt, APPLIED, ALREADY);
    assert!(pc.flags().is_empty());
    disk.power_cut();
    assert!(pc.flags().is_empty());
}

/// It still pauses or stops, so it is there. The one who set it can end it,
/// because its path says whose it is.
#[test]
fn a_damaged_hold_or_flag_counts_and_can_be_removed() {
    let mut pc = pc();
    for (set, end, code) in [(Pause, Resume, None), (StopIt, Wake, Some(Code::FlagOnly))] {
        let path = pc.target(set);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, "{").unwrap();
        let n = pc.lines.len() as u32;
        pc.asks(n + 1, set, APPLIED, ALREADY);
        assert_eq!(fs::read(&path).unwrap(), b"{");
        pc.asks(n + 2, end, APPLIED, code);
        assert!(!path.exists());
    }
}

/// Nobody can tell whose files are behind a link, and a folder in the place
/// of a file is none.
#[test]
fn what_is_no_file_of_the_bridge_is_left_alone() {
    for what in ALL {
        let mut pc = pc();
        let path = pc.target(what);
        fs::create_dir_all(&path).unwrap();
        assert!(pc.fail(&command(1, what)).ends_with(" is no file"));
        assert!(path.is_dir());
        fs::remove_dir(&path).unwrap();
        pc.asks(1, what, Outcome::Unclear, Some(Code::Crash));

        let folder = path.parent().unwrap();
        fs::remove_dir(folder).unwrap();
        let target = tempfile::tempdir().unwrap();
        cq::bridge::fixtures::redirect(folder, target.path());
        assert!(
            pc.fail(&command(2, what))
                .contains("is a link or a junction")
        );
        // It had not begun.
        assert!(pc.open().is_empty());
        assert_eq!(fs::read_dir(target.path()).unwrap().count(), 0);
        // Messages go on.
        if what == StopIt {
            assert_eq!(pc.ask(&task()).outcome, Outcome::Stored);
        }
    }
}

/// `cq remote lift` can change any hold, so the two take the same lock.
#[test]
fn a_hold_changes_only_with_the_hold_lock() {
    for what in [Pause, Resume] {
        let mut pc = pc();
        pc.ready_for(what);
        let was_there = pc.hold("mac").exists();
        let lock = locks::holds(&pc.bridge).unwrap();
        let (receiver, caller, now) = (&pc.receiver, pc.caller("mac"), pc.now);
        let receipt = thread::scope(|scope| {
            let asks = scope.spawn(|| {
                let request = Request {
                    caller: &caller,
                    frame: &command(1, what),
                    bytes: BYTES,
                    check_live: &|| Ok(()),
                };
                receiver.take(&request, &|| now, &mut Vec::new()).unwrap()
            });
            thread::sleep(Duration::from_millis(500));
            assert!(!asks.is_finished());
            assert_eq!(pc.hold("mac").exists(), was_there);
            drop(lock);
            asks.join().unwrap()
        });
        assert_eq!((receipt.outcome, receipt.code), (APPLIED, None));
        assert_ne!(pc.hold("mac").exists(), was_there);
    }
}

/// Two computers and the owner at once. Each answer is that of some order,
/// and in the end only what was set last is there.
#[test]
fn two_computers_and_the_owner_at_once() {
    for round in 0..5 {
        let pc = pc();
        let (receiver, now) = (&pc.receiver, pc.now);
        let start = Barrier::new(4);
        let asks = |computer: &'static str, first: u32, commands: [Command; 2]| {
            let (caller, start) = (pc.caller(computer), &start);
            move || {
                start.wait();
                for n in 0..6 {
                    let what = commands[n as usize % 2];
                    let request = Request {
                        caller: &caller,
                        frame: &command(first + n, what),
                        bytes: BYTES,
                        check_live: &|| Ok(()),
                    };
                    let receipt = receiver.take(&request, &|| now, &mut Vec::new());
                    assert_eq!(receipt.unwrap().outcome, APPLIED);
                }
            }
        };
        thread::scope(|scope| {
            scope.spawn(asks("mac", 100, [Pause, Resume]));
            scope.spawn(asks("nas", 200, [Resume, Pause]));
            scope.spawn(asks("mac", 300, [StopIt, Wake]));
            scope.spawn(|| {
                start.wait();
                for _ in 0..3 {
                    // The holds may change while the owner reads.
                    let _ = remote::lift(&pc.root, &mut Owner, "mac");
                    sleep::wake(&pc.root, NAME, NAME).unwrap();
                }
            });
        });
        assert!(!pc.hold("mac").exists(), "{round}");
        assert!(pc.hold("nas").exists() && !pc.flag("mac").exists());
        let hold: Hold = bridge::read(&pc.hold("nas")).unwrap();
        assert_eq!(hold.computer, value("nas"));
        assert!(pc.open().is_empty());
    }
}
