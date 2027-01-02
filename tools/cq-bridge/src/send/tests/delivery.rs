//! Messages on their way to the real receiver, over simulated time.

use super::*;

/// Let the PC look and send until nothing is left to do now.
#[track_caller]
fn go_on(pc: &Pc, mac: &Mac) {
    let mut round = rounds();
    pc.look();
    while pc.deliver(mac).is_some() {
        round();
        pc.look();
    }
}

#[test]
fn a_task_and_an_info_arrive_as_they_were_sent() {
    let (pc, mac) = (Pc::new(), Mac::new());
    pc.put(&info(2));
    pc.put(&entry(1));
    let mac_name = value::<ComputerName>("mac");
    let ready = |is_new| {
        vec![Ready {
            computer: mac_name.clone(),
            is_new,
        }]
    };
    assert_eq!(pc.look(), ready(true));
    assert_eq!(pc.look(), ready(false));
    go_on(&pc, &mac);
    assert!(pc.look().is_empty());

    let all = mac.has();
    assert_eq!(all.len(), 2);
    for (received, sent) in all.iter().zip([entry(1), info(2)]) {
        let Content::Message { message, .. } = &sent.content else {
            unreachable!()
        };
        let got = &received.message;
        assert_eq!(
            (got.from.as_str(), got.to.as_str()),
            ("pc-queue-admin", "admin")
        );
        assert_eq!(got.kind, message.kind);
        assert_eq!((&got.subject, &got.body), (&message.subject, &message.body));
        assert_eq!(received.remote.transfer_id, sent.transfer_id);
        assert_eq!(received.remote.original_id, message.id);

        let entry = pc.entry(sent.transfer_id.as_str());
        assert_eq!(
            (entry.state, entry.code, entry.tries),
            (State::Stored, None, 1)
        );
        assert_eq!(
            (entry.last_try, entry.finished_at),
            (Some(pc.now.into()), Some(pc.now.into()))
        );
        let receipt = entry.receipt.unwrap();
        assert_eq!(receipt.local_id.as_ref(), Some(&got.id));
        assert_eq!(entry.content, sent.content);
    }
    let local = |n: usize| all[n - 1].message.id.clone();
    let expected = [
        format!(
            "out message stored computer=mac from=queue-admin to=mac-admin type=task transfer={} local={}",
            id(1),
            local(1)
        ),
        format!(
            "out message stored computer=mac from=queue-admin to=mac-admin type=info transfer={} local={}",
            id(2),
            local(2)
        ),
    ];
    // `take_receipt` logs these. `deliver` asks for the same lines.
    assert!(pc.notices().is_empty());
    let lines = [1, 2].map(|n| line(&pc.entry(&id(n))));
    assert_eq!(lines, expected);
}

/// Every step of an attempt, in their order.
const STEPS: [&str; 3] = ["send.tried", "send.answered", "send.moved"];

/// The bridge ends after `step` of the first delivery, and the power is cut.
/// Then a new one starts.
fn ended_after(step: &str, mac: &Mac) -> Pc {
    let mut pc = Pc::new();
    pc.put(&entry(1));
    let disk = Disk::watch();
    let ended = disk.crash_after(step, || pc.deliver(mac));
    assert!(ended.is_none(), "{step}");
    disk.power_cut();
    pc.restart();
    pc
}

#[test]
fn a_bridge_that_ends_at_any_step_delivers_it_once() {
    for step in STEPS {
        let mac = Mac::new();
        let pc = ended_after(step, &mac);
        // Nothing was sent before the entry said so on the disk.
        assert_eq!(mac.has().len(), usize::from(step != STEPS[0]), "{step}");
        assert_eq!(pc.all(&id(1))[0].1.tries, 1, "{step}");
        go_on(&pc, &mac);
        assert_eq!(mac.subjects(), ["Task 1"], "{step}");
        pc.is(&id(1), State::Stored, None);
        // An answer that is on the disk is not asked for again.
        let tries = if step == STEPS[0] { 2 } else { 1 };
        assert_eq!(pc.entry(&id(1)).tries, tries, "{step}");
        assert!(pc.notices().is_empty());
    }
}

#[test]
fn a_lost_receipt_makes_another_attempt_and_no_second_message() {
    let (pc, mac) = (Pc::new(), Mac::new());
    pc.put(&entry(1));
    for _ in 0..3 {
        let request = pc.next().unwrap();
        assert_eq!(mac.take(&request, pc.now).outcome, Outcome::Stored);
        pc.is(&id(1), State::Tried, None);
        pc.look();
    }
    go_on(&pc, &mac);
    assert_eq!(pc.entry(&id(1)).tries, 4);
    pc.is(&id(1), State::Stored, None);
    assert_eq!(mac.subjects(), ["Task 1"]);
}

/// The receipt never came, and the entry has expired. Only a query can tell
/// what became of it.
#[test]
fn a_query_finds_out_what_became_of_it() {
    for has_arrived in [true, false] {
        let (mut pc, mac) = (Pc::new(), Mac::new());
        pc.put(&entry(1));
        let request = pc.next().unwrap();
        if has_arrived {
            mac.take(&request, pc.now);
        }
        pc.after(DAY);
        pc.look();
        pc.is(&id(1), State::Unclear, None);
        assert_eq!(pc.notices().len(), 1);
        pc.after(5);
        let receipt = pc.deliver(&mac).unwrap();
        assert_eq!(mac.has().len(), usize::from(has_arrived));
        pc.look();
        if has_arrived {
            assert_eq!(receipt.outcome, Outcome::Stored);
            pc.is(&id(1), State::Stored, None);
            assert_eq!(pc.notices().len(), 1);
        } else {
            assert_eq!(receipt.outcome, Outcome::Unknown);
            pc.is(&id(1), State::Expired, None);
            // Now it is certain that the message did not arrive.
            assert_eq!(pc.notices().len(), 2);
        }
        assert_eq!(pc.entry(&id(1)).tries, 1);
        assert!(pc.next().is_none());
    }
}

#[test]
fn a_query_comes_once_an_hour_for_30_days() {
    let mut pc = Pc::new();
    pc.put(&entry(1));
    pc.next().unwrap();
    pc.after(DAY);
    pc.look();
    let last_try = pc.entry(&id(1)).last_try.unwrap().get().as_second();
    let mut queries = 0;
    // The days between are like the first hours.
    for start in [pc.now.as_second(), last_try + QUERY_FOR - 3 * QUERY_EVERY] {
        pc.now = Timestamp::from_second(start).unwrap();
        for _ in 0..5 {
            let Some(frame) = pc.next() else { break };
            assert!(matches!(frame, Frame::Query(_)));
            queries += 1;
            // Also when the bridge starts again in between.
            pc.restart();
            assert!(pc.next().is_none());
            pc.after(QUERY_EVERY - 1);
            assert!(pc.next().is_none());
            pc.after(1);
        }
    }
    // The last one goes exactly 30 days after the last attempt.
    assert_eq!(queries, 5 + 4);
    pc.look();
    pc.is(&id(1), State::Unclear, None);
}

/// The last words of the other side may be lost at every step of a query.
#[test]
fn a_bridge_that_ends_at_any_step_of_a_query_asks_again() {
    for step in ["send.asking", "send.answered", "send.moved"] {
        let (mut pc, mac) = (Pc::new(), Mac::new());
        pc.put(&entry(1));
        mac.take(&pc.next().unwrap(), pc.now);
        pc.after(DAY);
        pc.look();
        let disk = Disk::watch();
        assert!(disk.crash_after(step, || pc.deliver(&mac)).is_none());
        disk.power_cut();
        pc.restart();
        pc.look();
        if step == "send.asking" {
            assert!(pc.next().is_none());
            pc.after(QUERY_EVERY);
            go_on(&pc, &mac);
        }
        pc.is(&id(1), State::Stored, None);
        assert_eq!(mac.subjects(), ["Task 1"]);
    }
}

/// The receiver counts an attempt that comes too early, so this must not
/// happen: with a limit of 2 in an hour each message is put off exactly once.
#[test]
fn a_limit_of_the_receiver_is_waited_for_and_not_tested() {
    let limit = "limits = { messages_per_hour = 2 }\nfingerprints = [\"SHA256:0333-";
    let mac = Mac::with(|text| edit(&text, "fingerprints = [\"SHA256:0333-", limit));
    let mut pc = Pc::new();
    for n in 1..=6 {
        pc.put(&entry(n));
    }
    let start = pc.now.as_second();
    let (mut later, mut attempts) = (0, 0);
    let mut round = rounds();
    while let Some(next) = first_time(&pc) {
        round();
        pc.now = pc.now.max(next);
        pc.look();
        while let Some(receipt) = pc.deliver(&mac) {
            round();
            attempts += 1;
            if receipt.outcome == Outcome::Later {
                assert_eq!(receipt.code, Some(Code::Limit));
                later += 1;
                let wait = i64::from(receipt.retry_after.unwrap());
                let entry = pc.entry(receipt.transfer_id.as_str());
                let until = in_seconds(pc.now, wait + MARGIN);
                assert_eq!((entry.state, entry.next_try), (State::Waiting, Some(until)));
                // All messages to this computer wait, not only this one.
                assert!(pc.look().is_empty() && pc.next().is_none());
                pc.after(wait + MARGIN - 1);
                assert!(pc.look().is_empty() && pc.next().is_none());
            }
        }
    }
    let subjects: Vec<_> = (1..=6).map(|n| format!("Task {n}")).collect();
    assert_eq!(mac.subjects(), subjects);
    assert_eq!(attempts, 6 + later);
    let hours = (pc.now.as_second() - start) / 3600;
    assert!(
        later <= 3 && hours <= 3,
        "{later} times later, {hours} hours"
    );
}

/// When the next attempt may come, or `None` when nothing is left.
fn first_time(pc: &Pc) -> Option<Timestamp> {
    let stems = fsutil::json_stems(&pc.bridge.folder(Folder::Outbox).join("mac"), |_| true);
    let entries = stems.iter().map(|id| pc.entry(id));
    let times = entries.map(|e| e.next_try.map_or(Timestamp::MIN, Time::get));
    times.max()
}

/// The answer of another side with its own idea of the time.
#[test]
fn a_wait_counts_for_the_messages_to_this_computer_only() {
    let mut pc = Pc::new();
    pc.put(&entry(1));
    pc.put(&entry(2));
    pc.put(&to_nas(&pc, 3));
    let mut asked = in_state(entry(4), State::Unclear);
    asked.noticed = true;
    pc.put(&asked);
    let request = pc.next().unwrap();
    let later = a_receipt(&id(1), Outcome::Later, Some(Code::Limit));
    pc.answer(&request, &later);
    pc.is(&id(1), State::Waiting, Some(Code::Limit));

    // A query has no such limit, and it is for the same computer.
    assert_eq!(pc.next_id(), Some(id(4)));
    assert!(pc.next().is_none());
    let to_nas = pc.try_next("nas").unwrap().unwrap();
    assert_eq!(id_of(&to_nas).as_str(), id(3));
    // Something new does not end the wait.
    pc.put(&entry(5));
    pc.look();
    assert!(pc.next().is_none());
    pc.after(61);
    assert!(pc.next().is_none());
    pc.after(1);
    assert_eq!(pc.next_id(), Some(id(1)));
}

/// The time is that of the computer, not of the entry that heard of it.
#[test]
fn a_wait_outlives_the_entry_that_had_to_wait() {
    type End = fn(&mut Pc);
    let ends: [(&str, End); 3] = [
        ("expired", |pc| {
            pc.look();
            pc.is(&id(1), State::Expired, Some(Code::Limit));
        }),
        ("expired, and a restart", |pc| {
            pc.look();
            pc.is(&id(1), State::Expired, Some(Code::Limit));
            pc.restart();
        }),
        ("deleted", |pc| {
            let (mac, id) = (value("mac"), value(&id(1)));
            fs::remove_file(pc.bridge.transfer(Folder::Outbox, &mac, &id)).unwrap();
        }),
    ];
    for (name, end) in ends {
        let mut pc = Pc::new();
        let mut short = entry(1);
        short.expires_at = in_seconds(pc.now, 30);
        pc.put(&short);
        pc.put(&entry(2));
        let request = pc.next().unwrap();
        let later = a_receipt(&id(1), Outcome::Later, Some(Code::Limit));
        pc.answer(&request, &later);
        pc.after(31);
        end(&mut pc);
        assert!(pc.next().is_none(), "{name}");
        assert!(pc.look().is_empty(), "{name}");
        pc.after(30);
        assert!(pc.look().is_empty() && pc.next().is_none(), "{name}");
        pc.after(1);
        assert_eq!(pc.look().len(), 1, "{name}");
        assert_eq!(pc.next_id(), Some(id(2)), "{name}");
    }
}

/// Only this entry has the time, and the new bridge cannot read it at first.
#[test]
fn a_wait_that_cannot_be_read_yet_counts() {
    for state in [State::Waiting, State::Expired] {
        let mut pc = Pc::new();
        let mut short = entry(1);
        short.expires_at = in_seconds(pc.now, 30);
        pc.put(&short);
        pc.put(&entry(2));
        let mut asked = in_state(entry(3), State::Unclear);
        asked.noticed = true;
        pc.put(&asked);
        let request = pc.next().unwrap();
        let later = a_receipt(&id(1), Outcome::Later, Some(Code::Limit));
        pc.answer(&request, &later);
        let folder = if state == State::Expired {
            pc.after(31);
            pc.look();
            Folder::Sent
        } else {
            Folder::Outbox
        };
        pc.is(&id(1), state, Some(Code::Limit));
        pc.restart();

        let path = pc.bridge.transfer(folder, &value("mac"), &value(&id(1)));
        let aside = pc.setup.root().join("aside");
        fs::rename(&path, &aside).unwrap();
        // No system reads a file that is this long.
        fs::write(&path, vec![b' '; 5 << 20]).unwrap();
        // A query has no such limit.
        assert_eq!(pc.next_id(), Some(id(3)), "{state:?}");
        for _ in 0..2 {
            assert!(pc.look().is_empty() && pc.next().is_none(), "{state:?}");
        }
        let log = pc.log();
        let failed = log.iter().filter(|l| l.starts_with("outbox failed "));
        assert_eq!(failed.count(), 1, "{log:?}");
        fs::rename(&aside, &path).unwrap();
        assert!(pc.look().is_empty() && pc.next().is_none(), "{state:?}");
        pc.after(62);
        assert_eq!(pc.next_id(), Some(id(2)), "{state:?}");
    }
}

/// It expired while its request was on the way, and so did its `later`.
#[test]
fn a_later_that_comes_after_the_expiry_counts_for_the_others() {
    let mut pc = Pc::new();
    let mut short = entry(1);
    short.expires_at = in_seconds(pc.now, 30);
    pc.put(&short);
    pc.put(&entry(2));
    let request = pc.next().unwrap();
    pc.after(31);
    pc.look();
    let later = a_receipt(&id(1), Outcome::Later, Some(Code::Limit));
    pc.answer(&request, &later);
    pc.is(&id(1), State::Unclear, None);
    // That it is unclear is asked at once.
    assert_eq!(pc.next_id(), Some(id(1)));
    pc.after(61);
    assert!(pc.next().is_none());
    pc.after(1);
    assert_eq!(pc.next_id(), Some(id(2)));
}

#[test]
fn a_pause_of_the_other_queue_is_waited_for() {
    let (mut pc, mac) = (Pc::new(), Mac::new());
    fs::write(mac.root.pause(), "").unwrap();
    pc.put(&entry(1));
    assert_eq!(pc.deliver(&mac).unwrap().code, Some(Code::Paused));
    pc.is(&id(1), State::Waiting, Some(Code::Paused));
    fs::remove_file(mac.root.pause()).unwrap();
    pc.after(61);
    assert!(pc.next().is_none());
    pc.after(1);
    go_on(&pc, &mac);
    pc.is(&id(1), State::Stored, None);
    assert_eq!(mac.subjects(), ["Task 1"]);
}

/// The PAUSE of the owner, and a hold from the other computer.
#[test]
fn in_a_pause_here_nothing_is_sent_but_time_goes_on() {
    for pause in cq::bridge::fixtures::PAUSES {
        let (mut pc, mac) = (Pc::new(), Mac::new());
        pc.put(&entry(1));
        pc.put(&in_state(entry(2), State::Unclear));
        pc.put(&entry(3));
        let file = pause(&pc.root);
        // A query is not a message.
        assert_eq!(pc.next_id(), Some(id(2)));
        assert!(pc.look().is_empty() && pc.next().is_none());
        fs::remove_file(&file).unwrap();
        assert_eq!(pc.next_id(), Some(id(1)));
        pause(&pc.root);

        pc.after(DAY);
        pc.look();
        pc.is(&id(1), State::Unclear, None);
        pc.is(&id(3), State::Expired, None);
        // The notices are messages too, so they wait.
        assert!(pc.notices().is_empty());
        fs::remove_file(&file).unwrap();
        pc.after(61);
        pc.look();
        assert_eq!(pc.notices().len(), 3);
        go_on(&pc, &mac);
        assert!(mac.has().is_empty());
    }
}

/// A new message shortens the wait after dials that failed. One that could
/// not go at first does so when it can.
#[test]
fn a_message_is_new_when_it_can_go_for_the_first_time() {
    let pc = Pc::new();
    let is_new = || pc.look().first().map(|ready| ready.is_new);
    fs::write(pc.root.pause(), "").unwrap();
    pc.put(&entry(1));
    assert_eq!(is_new(), None);
    fs::remove_file(pc.root.pause()).unwrap();
    assert_eq!(is_new(), Some(true));
    assert_eq!(is_new(), Some(false));
    // A short pause after that changes nothing.
    fs::write(pc.root.pause(), "").unwrap();
    assert_eq!(is_new(), None);
    fs::remove_file(pc.root.pause()).unwrap();
    assert_eq!(is_new(), Some(false));
}

/// The line of what goes next has two queries when the message comes.
#[test]
fn a_new_message_goes_before_the_queries() {
    let (pc, mac) = (Pc::new(), Mac::new());
    for n in 1..=3 {
        let mut asked = in_state(entry(n), State::Unclear);
        asked.noticed = true;
        pc.put(&asked);
    }
    pc.look();
    assert_eq!(pc.next_id(), Some(id(1)));
    pc.put(&entry(4));
    pc.look();
    assert_eq!(pc.deliver(&mac).unwrap().outcome, Outcome::Stored);
    assert_eq!(mac.subjects(), ["Task 4"]);
    assert_eq!(pc.next_id(), Some(id(2)));
}

#[test]
fn the_oldest_goes_first() {
    let pc = Pc::new();
    for n in [3, 1, 2] {
        pc.put(&entry(n));
    }
    // Of two from one second, the lower transfer ID.
    let mut same = entry(1);
    same.transfer_id = value(&"f".repeat(32));
    pc.put(&same);
    let mac = Mac::new();
    let mut order = Vec::new();
    let mut round = rounds();
    while let Some(receipt) = pc.deliver(&mac) {
        round();
        order.push(receipt.transfer_id.to_string());
    }
    assert_eq!(order, [id(1), "f".repeat(32), id(2), id(3)]);
}

/// Something in an entry makes the other side end without an answer, each
/// time. The others arrive, also after a restart, and it has its turns.
#[test]
fn an_entry_that_never_has_an_answer_holds_up_no_other() {
    let (mut pc, mac) = (Pc::new(), Mac::new());
    for n in 1..=4 {
        pc.put(&entry(n));
    }
    let mut asked = in_state(entry(5), State::Unclear);
    asked.noticed = true;
    pc.put(&asked);
    let never = [id(1), id(2)];
    let mut order = Vec::new();
    let mut round = rounds();
    // One pass for each connection: what has no answer ends it.
    for _ in 0..7 {
        pc.restart();
        pc.after(10);
        while let Some(request) = pc.next() {
            round();
            let id = id_of(&request).to_string();
            order.push(id.clone());
            if never.contains(&id) {
                break;
            }
            pc.answer(&request, &mac.take(&request, pc.now));
        }
    }
    let expected = [1, 2, 3, 4, 1, 2, 1, 2, 1].map(id);
    assert_eq!(order, expected);
    // A query comes after all of them.
    pc.put(&in_state(entry(1), State::Stored));
    pc.put(&in_state(entry(2), State::Stored));
    assert_eq!(pc.next_id(), Some(id(5)));
    assert_eq!(mac.subjects(), ["Task 3", "Task 4"]);
}

/// A new message is ready before each request. Those that had no answer get
/// their turn all the same, also behind one that never has an answer.
#[test]
fn new_messages_without_end_hold_up_nothing() {
    let (mut pc, mac) = (Pc::new(), Mac::new());
    for n in 1..=2 {
        pc.put(&entry(n));
        mac.take(&pc.next().unwrap(), pc.now);
    }
    let mut asked = in_state(entry(3), State::Unclear);
    asked.noticed = true;
    pc.put(&asked);
    let mut order = Vec::new();
    for n in 10..10 + 3 * TURN_AFTER {
        pc.after(5);
        pc.put(&entry(n));
        pc.look();
        let request = pc.next().unwrap();
        order.push(id_of(&request).to_string());
        if order.last() != Some(&id(1)) {
            pc.answer(&request, &mac.take(&request, pc.now));
        }
    }
    let turns = order.iter().filter(|o| **o < id(10));
    // The query is the one whose last attempt is the longest ago.
    assert_eq!(turns.collect::<Vec<_>>(), [&id(3), &id(1), &id(2)]);
    pc.is(&id(3), State::Expired, None);
    pc.is(&id(2), State::Stored, None);
    // The others kept their order.
    order.retain(|o| *o >= id(10));
    assert!(order.is_sorted(), "{order:?}");
}

/// The line that was made for a turn has the others too, so the next request
/// does not read the whole outbox again.
#[test]
fn a_turn_keeps_the_others_in_the_line() {
    let (mut pc, mac) = (Pc::new(), Mac::new());
    pc.put(&entry(1));
    pc.next().unwrap();
    let last = TURN_AFTER + 5;
    for n in 2..=last {
        pc.put(&entry(n));
    }
    pc.restart();
    let line = || pc.sender.talk(&value("mac"), |talk| talk.line.clone());
    let mut order = Vec::new();
    for _ in 1..=last {
        let request = pc.next().unwrap();
        let id = id_of(&request).to_string();
        if id == self::id(1) {
            let rest = (TURN_AFTER + 2..=last).map(|n| value(&self::id(n)));
            assert!(line().into_iter().eq(rest), "{:?}", line());
        }
        order.push(id);
        pc.answer(&request, &mac.take(&request, pc.now));
    }
    let (before, after) = (2..=TURN_AFTER + 1, TURN_AFTER + 2..=last);
    let expected = before.chain([1]).chain(after).map(id);
    assert!(expected.eq(order));
    assert!(pc.next().is_none());
}

#[test]
fn a_clock_that_jumps_loses_nothing() {
    let mut pc = Pc::new();
    pc.put(&entry(1));
    // Ahead: a message that was never sent has expired, and stays so.
    pc.put(&entry(2));
    let request = pc.next().unwrap();
    let later = a_receipt(&id(1), Outcome::Later, Some(Code::Limit));
    pc.after(3 * 3600);
    pc.answer(&request, &later);
    // Back: a wait that is longer than any receipt can ask for is none.
    pc.after(-3 * 3600);
    assert_eq!(pc.next_id(), Some(id(1)));

    pc.after(2 * DAY);
    pc.look();
    pc.is(&id(1), State::Unclear, None);
    pc.is(&id(2), State::Expired, None);
    assert_eq!(pc.next_id(), Some(id(1)));
    pc.after(-2 * DAY);
    pc.look();
    pc.is(&id(2), State::Expired, None);
    // The next query would be in two days.
    assert!(matches!(pc.next(), Some(Frame::Query(_))));
    assert!(pc.next().is_none());
}

/// Exactly at `expires_at` it can still go.
#[test]
fn what_has_expired_is_not_sent_before_the_next_look_either() {
    let mut pc = Pc::new();
    pc.put(&entry(0));
    pc.now = task_out().expires_at.get();
    assert!(matches!(pc.next(), Some(Frame::Message(_))));
    pc.after(1);
    assert!(pc.next().is_none());
}

/// The receipt came while the entry expired: it is the truth.
#[test]
fn a_receipt_that_comes_after_the_expiry_counts() {
    let (mut pc, mac) = (Pc::new(), Mac::new());
    pc.put(&entry(1));
    let request = pc.next().unwrap();
    let receipt = mac.take(&request, pc.now);
    pc.after(DAY);
    pc.look();
    pc.is(&id(1), State::Unclear, None);
    pc.answer(&request, &receipt);
    pc.is(&id(1), State::Stored, None);
}

/// Slice 13 sends it. Until then the other side would refuse it.
#[test]
fn a_command_waits_until_it_expires() {
    use cq::bridge::fixtures::{CONTROL_OUT, control_out};
    let mut pc = Pc::new();
    pc.put(&control_out());
    assert!(pc.look().is_empty() && pc.next().is_none());
    pc.after(8 * DAY);
    pc.look();
    pc.is(CONTROL_OUT, State::Expired, None);
}

/// An entry that no frame can carry. `cq` makes none, so the test says that
/// this was found.
#[test]
fn an_entry_that_cannot_be_sent_does_not_hold_up_the_others() {
    let (pc, mac) = (Pc::new(), Mac::new());
    pc.put(&entry(1));
    pc.put(&entry(2));
    pc.look();
    locked(&pc.sender.stuck).insert(value(&id(1)));
    go_on(&pc, &mac);
    assert!(pc.look().is_empty());
    assert_eq!(mac.subjects(), ["Task 2"]);
    let after = pc.entry(&id(1));
    assert_eq!((after.state, after.tries), (State::Waiting, 0));
}

/// The write that says `tried` fails, so nothing may be sent.
#[test]
fn without_the_entry_on_the_disk_nothing_is_sent() {
    let pc = Pc::new();
    pc.put(&entry(1));
    let path = pc
        .bridge
        .transfer(Folder::Outbox, &value("mac"), &value(&id(1)));
    let disk = Disk::watch();
    fail_renames(&disk, &path);
    assert!(matches!(pc.try_next("mac"), Err(Stop::Failed(_))));
    assert!(locked(&pc.sender.talks)[&value("mac")].asked.is_none());
    drop(disk);
    assert!(pc.next().is_some());
}

#[test]
fn a_receipt_that_cannot_be_written_is_asked_for_again() {
    let (pc, mac) = (Pc::new(), Mac::new());
    pc.put(&entry(1));
    let path = pc
        .bridge
        .transfer(Folder::Outbox, &value("mac"), &value(&id(1)));
    let request = pc.next().unwrap();
    let receipt = mac.take(&request, pc.now);
    let disk = Disk::watch();
    fail_renames(&disk, &path);
    let computer = value("mac");
    let result = pc
        .sender
        .take_answer(&computer, &request, &receipt, &|| pc.now, &mut Vec::new());
    assert!(matches!(result, Err(Stop::Failed(_))));
    drop(disk);
    go_on(&pc, &mac);
    pc.is(&id(1), State::Stored, None);
    assert_eq!(mac.subjects(), ["Task 1"]);
}

/// A receipt counts only for the request that this computer had last.
#[test]
fn a_receipt_for_another_request_changes_nothing() {
    let pc = Pc::new();
    let requests = [1, 2].map(|n| {
        pc.put(&entry(n));
        pc.next().unwrap()
    });
    let receipt = a_receipt(&id(1), Outcome::Refused, Some(Code::NoRule));
    let mac = value("mac");
    let result = pc
        .sender
        .take_answer(&mac, &requests[0], &receipt, &|| pc.now, &mut Vec::new());
    assert!(matches!(result, Err(Stop::Failed(why)) if why == "nothing was asked"));
    pc.is(&id(1), State::Tried, None);
    pc.is(&id(2), State::Tried, None);
}
