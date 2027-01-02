//! The steps of section 8.1 and the limits, one after the other.

use std::cell::Cell;
use std::fs::{File, TryLockError};
use std::rc::Rc;
use std::sync::Barrier;
use std::thread;
use std::time::{Duration, Instant};

use cq::bridge::aliases::Command;
use cq::bridge::fixtures::{CONTROL_IN, PAUSES, finished, task_in_prepared};
use cq::claim;
use cq::faults::Disk;
use cq::message::{MAX_BODY_BYTES, RATE_LIMIT, Status};

use super::*;
use crate::wire::Control;

fn control(from: &str) -> Frame {
    let stop = Control::new(
        value(CONTROL_IN),
        Command::Stop,
        from,
        Some("queue-admin"),
        value(QUEUED),
    );
    Frame::Control(stop)
}

fn day_after(pc: &Pc, seconds: i64) -> Time {
    let time = pc.now.as_second() + DAY + seconds;
    Timestamp::from_second(time).unwrap().into()
}

#[test]
fn a_message_is_in_the_queue_and_its_receipt_says_so() {
    let mut pc = Pc::new();
    let receipt = pc.ask(&task());
    let (path, found) = pc.only_message();
    let id = found.message.id.clone();
    assert_eq!(receipt, stored(&id, &receipt));
    assert_eq!(receipt.stored_at, Some(value(SOON)));
    assert!(id.starts_with("20261231T101600Z-mac-admin-"), "{id}");
    assert_eq!(path, message_file(&pc.root.inbox("queue-admin"), &id));

    let mut expected = task_in();
    expected.message.id = id.clone();
    expected.message.created = SOON.to_owned();
    // Those of the session that runs this test are not the sender's.
    assert_eq!(found, expected);
    assert!(found.message.from_session_id.is_none());

    let record = pc.record(TASK_IN).unwrap();
    let mut prepared = task_in_prepared();
    set_local_id(&mut prepared, &id);
    let expected = Finished {
        stored_at: value(SOON),
        ..finished(prepared, Outcome::Stored, None)
    };
    assert_eq!(record, expected);
    assert_eq!(
        pc.lines,
        [format!(
            "in message stored computer=mac from=mac-admin to=queue-admin type=task transfer={TASK_IN} local={id}"
        )]
    );
    // A session can take it like every other message.
    claim::claim(&pc.root, "queue-admin", &id).unwrap();
}

#[test]
fn the_same_message_again_has_the_same_answer() {
    let mut pc = Pc::new();
    let first = pc.ask(&task());
    pc.now = value::<Time>("2026-12-31T11:00:00Z").get();
    assert_eq!(pc.ask(&task()), first);
    pc.restart();
    assert_eq!(pc.ask(&task()), first);
    // Also when the message is done, and when the rule is gone.
    fs::remove_file(pc.only_message().0).unwrap();
    pc.accept(ALLOWED, &ALLOWED.replace("\"task\", ", ""));
    assert_eq!(pc.ask(&task()), first);
    assert!(pc.messages().is_empty());
    // A query has it too, and nothing of this is in the log again.
    assert_eq!(pc.ask(&query(TASK_IN, QueryKind::Message)), first);
    assert_eq!(pc.lines.len(), 1, "{:?}", pc.lines);
}

#[test]
fn the_same_message_twice_at_once_is_stored_once() {
    for _ in 0..10 {
        let mut pc = Pc::new();
        let (receiver, caller, now) = (&pc.receiver, pc.caller("mac"), pc.now);
        let start = Barrier::new(3);
        let ask = || {
            start.wait();
            let request = Request {
                caller: &caller,
                frame: &task(),
                bytes: BYTES,
                check_live: &|| Ok(()),
            };
            receiver.take(&request, &|| now, &mut Vec::new()).unwrap()
        };
        let answers = thread::scope(|scope| {
            let threads = [(); 3].map(|()| scope.spawn(ask));
            threads.map(|t| t.join().unwrap())
        });
        assert!(answers.iter().all(|a| *a == answers[0]));
        pc.has_it_once();
    }
}

/// So no command changes the rules before the message is in the queue, and
/// no other connection of the computer does anything.
#[test]
fn both_locks_are_held_during_the_step() {
    let mut pc = Pc::new();
    let locks = [
        pc.setup.settings().join("state/bridge/rules.lock"),
        pc.bridge.computer_lock(&value("mac")),
    ];
    let held = Rc::new(Cell::new(0));
    let disk = Disk::watch();
    let count = held.clone();
    disk.at_step("receive.no_record", move || {
        for path in &locks {
            let file = File::options().write(true).open(path).unwrap();
            if matches!(file.try_lock(), Err(TryLockError::WouldBlock)) {
                count.set(count.get() + 1);
            }
        }
    });
    pc.ask(&task());
    assert_eq!(held.get(), 2);
    pc.has_it_once();
}

#[test]
fn a_lock_that_cannot_be_had_ends_the_login_and_says_why() {
    let pc = Pc::new();
    let mac = value("mac");
    let path = pc.bridge.computer_lock(&mac);
    let is_free = || {
        let file = File::options().write(true).open(&path).unwrap();
        file.try_lock().is_ok()
    };
    let soon = || Instant::now() + Duration::from_millis(50);
    let lock = pc.receiver.lock(&mac, soon()).unwrap();
    assert!(!is_free());
    // Another thread, because this one may not take two.
    let late = thread::scope(|scope| {
        let wait = || pc.receiver.lock(&mac, soon()).err();
        scope.spawn(wait).join().unwrap()
    });
    assert_eq!(late, Some(End::Ours(CloseReason::Slow)));
    drop(lock);
    assert!(is_free());
    assert!(!pc.bridge.log().exists());

    fs::remove_file(&path).unwrap();
    fs::create_dir(&path).unwrap();
    assert_eq!(pc.receiver.lock(&mac, soon()).err(), Some(End::Failed));
    let log = fs::read_to_string(pc.bridge.log()).unwrap();
    assert_eq!(log.lines().count(), 1);
    assert!(
        log.contains(" in connect failed computer=mac problem="),
        "{log}"
    );
}

/// The network part had looked before.
#[test]
fn a_rule_that_has_gone_since_counts_before_the_loop_has_seen_it() {
    let mut pc = Pc::new();
    let text = rules(&pc.setup);
    let without = edit(&text, ALLOWED, &ALLOWED.replace("\"task\", ", ""));
    pc.setup.write_edited(&without);
    assert_is(&pc.ask(&task()), Outcome::Refused, Code::NoRule);
    pc.has_nothing();
    // The removal is not saved yet, and stays one when the line is back.
    assert!(pc.receiver.unsaved().is_some());
    pc.setup.write_edited(&text);
    assert_is(&pc.ask(&task()), Outcome::Refused, Code::NoRule);
    pc.has_nothing();
}

#[test]
fn without_usable_rules_or_the_computer_the_connection_ends() {
    let mut pc = Pc::new();
    let text = rules(&pc.setup);
    let mut end = |text: &str| {
        pc.setup.write_edited(text);
        let end = match pc.try_ask("mac", &task(), BYTES) {
            Err(Stop::End(end)) => end,
            other => panic!("{other:?}"),
        };
        pc.has_nothing();
        pc.restart();
        end
    };
    assert_eq!(end("format = 1\nname ="), End::Ours(CloseReason::Rules));
    let address = edit(&text, "192.168.1.20", "192.168.1.21");
    assert_eq!(end(&address), End::Ours(CloseReason::Address));
    let key = edit(&text, MAC_KEY, &MAC_KEY.replace("6342", "6343"));
    assert_eq!(end(&key), End::Ours(CloseReason::Removed));
}

/// The caller was replaced while it waited for the lock.
#[test]
fn nothing_happens_for_a_connection_that_is_not_the_live_one() {
    let mut pc = Pc::new();
    let caller = pc.caller("mac");
    let replaced = End::Ours(CloseReason::Replaced);
    let request = Request {
        caller: &caller,
        frame: &task(),
        bytes: BYTES,
        check_live: &|| Err(replaced),
    };
    let now = pc.now;
    let result = pc.receiver.take(&request, &|| now, &mut pc.lines);
    assert!(matches!(result, Err(Stop::End(end)) if end == replaced));
    pc.has_nothing();
    let limits = pc.bridge.folder(Folder::Limits);
    assert!(fsutil::json_stems(&limits, |_| true).is_empty());
}

#[test]
fn what_no_rule_allows_is_refused() {
    let mut pc = Pc::new();
    let refused = |pc: &mut Pc, change: fn(&mut cq::message::Message), line: &str| {
        let receipt = pc.ask(&Frame::Message(message(TASK_IN, change)));
        assert_is(&receipt, Outcome::Refused, Code::NoRule);
        pc.has_nothing();
        let line =
            format!("in message refused computer=mac {line} transfer={TASK_IN} code=no-rule");
        assert_eq!(pc.lines.pop(), Some(line));
    };
    // Registered, but for nothing.
    refused(
        &mut pc,
        |m| m.from = "builder".into(),
        "from=mac-builder to=queue-admin type=task",
    );
    refused(
        &mut pc,
        |m| m.from = "writer".into(),
        "from=? name=writer to=queue-admin type=task",
    );
    refused(
        &mut pc,
        |m| m.kind = MsgType::Info,
        "from=mac-admin to=queue-admin type=info",
    );
    refused(
        &mut pc,
        |m| m.to = "builder".into(),
        "from=mac-admin to=builder type=task",
    );
    // The rules allow it, and nothing can take it yet.
    refused(
        &mut pc,
        |m| {
            m.kind = MsgType::Result;
            m.status = Some(Status::Ok);
            m.reply_to = Some(String::new());
            m.hops = 1;
        },
        "from=mac-admin to=queue-admin type=result",
    );
}

/// The line has no name then, because that can be what is wrong.
#[test]
fn a_bad_value_is_refused_and_is_not_in_the_log() {
    let changes: [fn(&mut cq::message::Message); 4] = [
        |m| m.from = "bad name\n".into(),
        |m| m.to = "../bad".into(),
        |m| m.body = "b".repeat(MAX_BODY_BYTES + 1),
        |m| m.hops = 1,
    ];
    for change in changes {
        let mut pc = Pc::new();
        let receipt = pc.ask(&Frame::Message(message(TASK_IN, change)));
        assert_is(&receipt, Outcome::Refused, Code::BadValue);
        pc.has_nothing();
        assert_eq!(
            pc.lines,
            [format!(
                "in message refused computer=mac type=task transfer={TASK_IN} code=bad-value"
            )]
        );
    }
}

#[test]
fn a_time_more_than_a_day_ahead_is_refused() {
    let mut pc = Pc::new();
    let at = |time: Time| {
        let mut message = message(TASK_IN, |_| {});
        message.queued_at = time;
        Frame::Message(message)
    };
    for time in [day_after(&pc, 1), value("9999-12-30T22:00:00Z")] {
        assert_is(&pc.ask(&at(time)), Outcome::Refused, Code::Time);
        pc.has_nothing();
    }
    let last = at(day_after(&pc, 0));
    assert_eq!(pc.ask(&last).outcome, Outcome::Stored);
    // The other end of what a frame can say.
    let mut old = message(OTHER, |_| {});
    old.queued_at = value("0001-01-01T00:00:00Z");
    assert_eq!(pc.ask(&Frame::Message(old)).outcome, Outcome::Stored);
}

#[test]
fn a_control_command_is_refused_until_something_carries_it_out() {
    let mut pc = Pc::new();
    for (from, code) in [("admin", Code::NoRule), ("bad name", Code::BadValue)] {
        assert_is(&pc.ask(&control(from)), Outcome::Refused, code);
        pc.has_nothing();
        let line = format!(
            "in control refused computer=mac command=stop transfer={CONTROL_IN} code={}",
            word(code)
        );
        assert_eq!(pc.lines.pop(), Some(line));
    }
    let stops = pc.bridge.folder(Folder::Stops);
    assert!(!stops.exists());
}

#[test]
fn another_message_with_a_used_id_is_unclear() {
    let mut pc = Pc::new();
    let first = pc.ask(&task());
    pc.lines.clear();
    let other = Frame::Message(message(TASK_IN, |m| m.body.push('!')));
    assert_is(&pc.ask(&other), Outcome::Unclear, Code::IdReused);
    let line = format!("in message unclear computer=mac transfer={TASK_IN} code=id-reused");
    assert_eq!(pc.lines, [line]);
    // Not a message, and not of this computer.
    let kind = query(TASK_IN, QueryKind::Control);
    assert_is(&pc.ask(&kind), Outcome::Unclear, Code::IdReused);
    for frame in [task(), query(TASK_IN, QueryKind::Message)] {
        let receipt = pc.try_ask("nas", &frame, BYTES).unwrap();
        assert_is(&receipt, Outcome::Unclear, Code::IdReused);
    }
    // The first one stays as it was.
    assert_eq!(pc.ask(&task()), first);
    pc.has_it_once();
}

/// That of another computer is not finished, and nobody else touches it.
#[test]
fn an_id_that_another_computer_has_prepared_is_unclear() {
    let mut pc = Pc::new();
    let disk = Disk::watch();
    let ended = disk.crash_after("receive.prepared", || pc.ask(&task()));
    assert!(ended.is_none());
    for frame in [task(), query(TASK_IN, QueryKind::Message)] {
        let receipt = pc.try_ask("nas", &frame, BYTES).unwrap();
        assert_is(&receipt, Outcome::Unclear, Code::IdReused);
    }
    assert!(pc.messages().is_empty());
    assert!(pc.record(TASK_IN).is_none());
    pc.has_it_once_after_a_retry();
}

/// The registration says that it is the same computer.
#[test]
fn a_computer_with_a_new_name_gets_its_old_answer() {
    let mut pc = Pc::new();
    let first = pc.ask(&task());
    let text = rules(&pc.setup).replace("mac", "laptop");
    pc.setup.write_edited(&text);
    accept(&pc.setup, &text);
    assert_eq!(pc.try_ask("laptop", &task(), BYTES).unwrap(), first);
    assert_eq!(pc.messages().len(), 1);
}

#[test]
fn a_query_says_what_is_known_and_changes_nothing() {
    let mut pc = Pc::new();
    for kind in [QueryKind::Message, QueryKind::Control] {
        let receipt = pc.ask(&query(TASK_IN, kind));
        assert_eq!((receipt.outcome, receipt.code), (Outcome::Unknown, None));
    }
    pc.has_nothing();
    assert!(pc.lines.is_empty());
    // So the sender can send it again.
    assert_eq!(pc.ask(&task()).outcome, Outcome::Stored);
}

#[test]
fn what_may_have_been_pruned_is_unclear() {
    let mut pc = Pc::new();
    let replay = pc.bridge.replay();
    let write = |time| {
        let time = value(time);
        pc.bridge.write(&replay, &Replay { time }).unwrap();
    };
    write(QUEUED);
    for frame in [task(), query(TASK_IN, QueryKind::Message)] {
        let receipt = pc.ask(&frame);
        assert_is(&receipt, Outcome::Unclear, Code::Pruned);
        pc.has_nothing();
    }
    assert_eq!(pc.lines.len(), 1);
}

#[test]
fn what_was_queued_after_the_pruned_ones_is_taken() {
    let mut pc = Pc::new();
    let time = value("2026-12-31T10:14:59Z");
    let replay = pc.bridge.replay();
    pc.bridge.write(&replay, &Replay { time }).unwrap();
    assert_eq!(pc.ask(&task()).outcome, Outcome::Stored);
}

#[test]
fn a_pause_or_a_hold_puts_it_off() {
    for pause in PAUSES {
        let mut pc = Pc::new();
        let path = pause(&pc.root);
        let receipt = pc.ask(&task());
        assert_is(&receipt, Outcome::Later, Code::Paused);
        assert_eq!(receipt.retry_after, Some(60));
        pc.has_nothing();
        assert!(pc.lines[0].starts_with("in message later computer=mac from=mac-admin "));
        fs::remove_file(path).unwrap();
        pc.has_it_once_after_a_retry();
    }
}

#[test]
fn a_full_disk_puts_it_off() {
    let mut pc = Pc::new();
    pc.receiver.free_space = |_| Ok(MIN_FREE - 1);
    let receipt = pc.ask(&task());
    assert_is(&receipt, Outcome::Later, Code::StorageFull);
    assert_eq!(receipt.retry_after, Some(300));
    pc.has_nothing();
    pc.receiver.free_space = |_| Err(io::Error::other("no answer"));
    assert!(pc.fail(&task()).ends_with(": no answer"));
    pc.has_nothing();
    pc.receiver.free_space = |_| Ok(MIN_FREE);
    pc.has_it_once_after_a_retry();
}

const LIMITED: &str = "fingerprints = [\"SHA256:6342-";

#[test]
fn over_the_limit_of_the_computer_it_is_put_off() {
    let mut pc = Pc::new();
    let limits = format!("limits = {{ messages_per_hour = 2 }}\n{LIMITED}");
    pc.accept(LIMITED, &limits);
    let first = pc.ask(&task());
    assert_eq!(pc.ask(&task()), first);
    pc.lines.clear();
    for _ in 0..3 {
        let receipt = pc.ask(&task_with(OTHER));
        assert_is(&receipt, Outcome::Later, Code::Limit);
        // Until the block from 10:15 to 10:20 is an hour old.
        assert_eq!(receipt.retry_after, Some(59 * 60));
    }
    // What is stored has its answer all the same, and what no rule allows
    // never gets better.
    assert_eq!(pc.ask(&task()), first);
    let refused = Frame::Message(message(OTHER, |m| m.to = "builder".into()));
    assert_is(&pc.ask(&refused), Outcome::Refused, Code::NoRule);
    // Another computer has its own, and a restart changes nothing.
    pc.restart();
    assert_is(&pc.ask(&task_with(OTHER)), Outcome::Later, Code::Limit);
    let nas = pc.try_ask("nas", &task_with(OTHER), BYTES).unwrap();
    assert_eq!(nas.outcome, Outcome::Stored);
    assert_eq!(pc.messages().len(), 2);
}

/// Whatever it sends, and whatever the answer is.
#[test]
fn a_computer_over_its_limit_has_one_line_an_hour() {
    let mut pc = Pc::new();
    let limits = format!("limits = {{ messages_per_hour = 1 }}\n{LIMITED}");
    pc.accept(LIMITED, &limits);
    let with = |id, change: fn(&mut cq::message::Message)| Frame::Message(message(id, change));
    let frames = [
        (with(OTHER, |m| m.to = "builder".into()), Code::NoRule),
        (with(OTHER, |m| m.to = "../bad".into()), Code::BadValue),
        (with(TASK_IN, |m| m.body.push('!')), Code::IdReused),
        (task_with(OTHER), Code::Limit),
    ];
    for hour in 11..14 {
        // The only one within the limit.
        assert_eq!(pc.ask(&task()).outcome, Outcome::Stored);
        pc.lines.retain(|line| !line.contains(" stored "));
        for _ in 0..3 {
            for (frame, code) in &frames {
                assert_eq!(pc.ask(frame).code, Some(*code));
            }
        }
        assert_eq!(pc.lines, ["limit reached computer=mac kind=message"]);
        pc.lines.clear();
        pc.restart();
        pc.now = value::<Time>(&format!("2026-12-31T{hour}:16:00Z")).get();
    }
}

#[test]
fn control_commands_over_their_limit_have_one_line() {
    let mut pc = Pc::new();
    for _ in 0..40 {
        pc.ask(&control("admin"));
    }
    assert_eq!(pc.lines.len(), 31);
    assert_eq!(pc.lines[30], "limit reached computer=mac kind=control");
}

#[test]
fn the_size_of_the_messages_counts() {
    let mut pc = Pc::new();
    let most = 4 * 1024 * 1024;
    let receipt = pc.try_ask("mac", &task(), most).unwrap();
    assert_eq!(receipt.outcome, Outcome::Stored);
    let receipt = pc.try_ask("mac", &task_with(OTHER), 1).unwrap();
    assert_is(&receipt, Outcome::Later, Code::Limit);
    pc.now = value::<Time>("2026-12-31T11:15:00Z").get();
    let receipt = pc.try_ask("mac", &task_with(OTHER), 1).unwrap();
    assert_eq!(receipt.outcome, Outcome::Stored);
}

#[test]
fn too_many_queries_end_the_connection() {
    let mut pc = Pc::new();
    let frame = query(TASK_IN, QueryKind::Message);
    assert_eq!(pc.ask(&frame).outcome, Outcome::Unknown);
    // 598 more, without the writes of each.
    let path = pc.bridge.folder(Folder::Limits).join("mac.json");
    let counts = fs::read_to_string(&path).unwrap();
    let counts = edit(&counts, "\"queries\": 1,\n", "\"queries\": 599,\n");
    fs::write(&path, counts).unwrap();
    assert_eq!(pc.ask(&frame).outcome, Outcome::Unknown);
    assert!(pc.lines.is_empty());
    for _ in 0..3 {
        let result = pc.try_ask("mac", &frame, BYTES);
        let limit = End::Ours(CloseReason::Limit);
        assert!(matches!(result, Err(Stop::End(end)) if end == limit));
    }
    assert_eq!(pc.lines, ["limit reached computer=mac kind=query"]);
    // Messages have a limit of their own.
    assert_eq!(pc.ask(&task()).outcome, Outcome::Stored);
}

/// A session here sends as many, and has the same limit.
#[test]
fn the_limits_of_cq_put_it_off_too() {
    let mut pc = Pc::new();
    for n in 0..RATE_LIMIT {
        let receipt = pc.ask(&task_with(&format!("{n:032x}")));
        assert_eq!(receipt.outcome, Outcome::Stored, "{n}");
    }
    let receipt = pc.ask(&task());
    assert_is(&receipt, Outcome::Later, Code::Limit);
    assert_eq!(receipt.retry_after, Some(300));
    assert!(pc.record(TASK_IN).is_none() && pc.open().is_empty());
}

#[test]
fn a_damaged_count_starts_anew() {
    let mut pc = Pc::new();
    let path = pc.bridge.folder(Folder::Limits).join("mac.json");
    fs::write(&path, "no count").unwrap();
    pc.ask(&task());
    assert_eq!(pc.lines[0], "limits damaged computer=mac, they start anew");
    assert!(bridge::read::<Counters>(&path).is_ok());
    pc.has_it_once();
}

/// Nobody can say what became of the transfer, so the sender gets no answer.
/// The text for the log does not quote the file.
#[test]
fn a_damaged_record_has_no_answer() {
    let mut pc = Pc::new();
    pc.ask(&task());
    let paths = [pc.bridge.receipt(&value(TASK_IN)), pc.bridge.replay()];
    for path in &paths {
        let before = fs::read(path).ok();
        fs::write(path, "SECRET").unwrap();
        let id = if *path == paths[0] { TASK_IN } else { OTHER };
        for frame in [task_with(id), query(id, QueryKind::Message)] {
            let why = pc.fail(&frame);
            assert_eq!(why, format!("{} is damaged", path.display()));
        }
        assert_eq!(fs::read(path).unwrap(), b"SECRET");
        match before {
            Some(bytes) => fs::write(path, bytes).unwrap(),
            None => fs::remove_file(path).unwrap(),
        }
    }
    pc.has_it_once();
}

/// That of `mac` stops `mac` only.
#[test]
fn a_damaged_prepared_record_stops_its_computer() {
    let mut pc = Pc::new();
    let path = pc.file_of(Folder::Prepared, OTHER);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, "SECRET").unwrap();
    let why = pc.fail(&task());
    assert_eq!(why, format!("{} is damaged", path.display()));
    assert!(pc.messages().is_empty());
    let receipt = pc.try_ask("nas", &task(), BYTES).unwrap();
    assert_eq!(receipt.outcome, Outcome::Stored);
}

/// What `run` gets: with the log and the clock of this computer.
#[test]
fn an_answer_that_fails_is_in_the_log_and_ends_the_connection() {
    let pc = Pc::new();
    let caller = pc.caller("mac");
    let mut message = message(TASK_IN, |_| {});
    message.queued_at = timefmt::now().into();
    let frame = Frame::Message(message);
    let request = Request {
        caller: &caller,
        frame: &frame,
        bytes: BYTES,
        check_live: &|| Ok(()),
    };
    let replay = pc.bridge.replay();
    fs::write(&replay, "SECRET").unwrap();
    let result = pc.receiver.answer(&request);
    assert!(matches!(result, Err(End::Failed)));
    fs::remove_file(&replay).unwrap();
    let receipt = pc.receiver.answer(&request).unwrap();
    assert_eq!(receipt.outcome, Outcome::Stored);

    let log = fs::read_to_string(pc.bridge.log()).unwrap();
    let lines: Vec<&str> = log.lines().collect();
    assert_eq!(lines.len(), 2, "{log}");
    let failed = format!(" in message failed computer=mac transfer={TASK_IN} problem=\"");
    assert!(lines[0].contains(&failed), "{log}");
    assert!(
        lines[1].contains(" in message stored computer=mac "),
        "{log}"
    );
    for secret in ["SECRET", "Run the tests", "Please run"] {
        assert!(!log.contains(secret), "{log}");
    }
}

/// A folder that leads elsewhere could be that of anyone.
#[test]
fn a_folder_that_leads_elsewhere_has_no_answer() {
    let mut pc = Pc::new();
    let staging = pc.bridge.folder(Folder::Staging).join("mac");
    let elsewhere = pc.setup.root().join("elsewhere");
    fs::create_dir(&elsewhere).unwrap();
    cq::bridge::fixtures::redirect(&staging, &elsewhere);
    pc.fail(&task());
    assert_eq!(fs::read_dir(&elsewhere).unwrap().count(), 0);
    pc.has_nothing();
}
