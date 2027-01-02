//! What the owner and `cq` change while the sender works.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use cq::ask::Terminal;
use cq::bridge::file_bytes;
use cq::bridge::fixtures::alias_list;
use cq::error::exit;
use cq::remote::{self, Settled};

use super::*;
use crate::send::tests::results::arrive;
use crate::wire::CloseReason;

/// The owner types the name of the Mac, after `meanwhile`.
struct Owner<'a>(Box<dyn FnMut() + 'a>);

impl Owner<'_> {
    fn at_once() -> Self {
        Self(Box::new(|| {}))
    }
}

impl Terminal for Owner<'_> {
    fn is_there(&self) -> bool {
        true
    }

    fn show(&mut self, _text: &str) -> io::Result<()> {
        Ok(())
    }

    fn read_line(&mut self) -> io::Result<String> {
        (self.0)();
        Ok("mac\n".to_owned())
    }
}

/// `cq` knows the computers too.
fn with_list() -> Pc {
    let pc = Pc::new();
    pc.bridge
        .write(&pc.bridge.remotes(), &alias_list())
        .unwrap();
    pc
}

#[test]
fn a_rule_that_goes_keeps_the_message_here_until_it_is_back() {
    let (pc, mac) = (Pc::new(), Mac::new());
    pc.put(&entry(1));
    assert_eq!(pc.look().len(), 1);
    let before = fs::read_to_string(pc.setup.accepted_path()).unwrap();
    pc.forbid();
    // Before the loop has seen it.
    assert!(pc.next().is_none());
    assert!(pc.look().is_empty());
    pc.is(&id(1), State::Waiting, Some(Code::NoRule));
    assert!(pc.notices().is_empty());

    pc.write_edited(&pc.rules());
    pc.setup.write_accepted_raw(&before);
    assert_eq!(pc.look().len(), 1);
    pc.is(&id(1), State::Waiting, None);
    assert_eq!(pc.deliver(&mac).unwrap().outcome, Outcome::Stored);
}

/// R15: the owner has saved the file a moment ago, and the line that is back
/// needs `accept` again.
#[test]
fn a_removal_that_is_not_saved_counts() {
    let pc = Pc::new();
    pc.put(&entry(1));
    let text = pc.rules();
    let rule = ALLOWED.replace("\"result\"", "\"info\", \"result\"");
    pc.write_edited(&edit(&text, &rule, &rule.replace("\"task\", ", "")));
    assert!(pc.next().is_none());
    assert!(pc.receiver.unsaved().is_some());
    pc.write_edited(&text);
    assert!(pc.next().is_none());
    pc.is(&id(1), State::Waiting, None);
}

/// Another session can have the name by now.
#[test]
fn a_message_goes_only_to_the_session_it_was_made_for() {
    let pc = Pc::new();
    let mut old = entry(1);
    let other = MAC_ADMIN.replace("1d7c90ab", "1d7c90ac");
    old.registration = value(&other);
    pc.put(&old);
    assert!(pc.look().is_empty() && pc.next().is_none());
    pc.is(&id(1), State::Waiting, Some(Code::Removed));

    // The computer is the same, so a query about it is fine.
    let mut asked = in_state(entry(2), State::Unclear);
    asked.registration = value(&other);
    asked.noticed = true;
    pc.put(&asked);
    assert_eq!(pc.next_id(), Some(id(2)));
    let mut gone = asked;
    gone.transfer_id = value(&id(3));
    gone.registration = value(&other.replace("9f3a61c2", "9f3a61c3"));
    pc.put(&gone);
    assert!(pc.next().is_none());
}

#[test]
fn a_connection_that_is_not_in_force_any_more_gets_nothing() {
    let pc = Pc::new();
    pc.put(&entry(1));
    let end = |caller: &Caller, live: Result<(), End>| match pc.sender.take_next(
        caller,
        &|| live,
        &|| pc.now,
    ) {
        Err(Stop::End(end)) => end,
        other => panic!("{other:?}"),
    };
    let caller = pc.caller("mac");
    let mut port = caller.clone();
    port.address.set_port(caller.address.port() + 1);
    assert_eq!(end(&port, Ok(())), End::Ours(CloseReason::Address));
    let replaced = End::Ours(CloseReason::Replaced);
    assert_eq!(end(&caller, Err(replaced)), replaced);
    let text = pc.rules();
    pc.write_edited(&edit(&text, MAC_KEY, &MAC_KEY.replace("6342", "6343")));
    assert_eq!(end(&caller, Ok(())), End::Ours(CloseReason::Removed));
    pc.write_edited("format = 1\nname =");
    assert_eq!(end(&caller, Ok(())), End::Ours(CloseReason::Rules));
    pc.is(&id(1), State::Waiting, None);
    assert_eq!(pc.entry(&id(1)).tries, 0);
}

/// Without rules in force nobody knows what will be allowed, but time passes.
#[test]
fn without_rules_entries_only_expire() {
    let mut pc = Pc::new();
    let mut blocked = entry(1);
    blocked.code = Some(Code::NoRule);
    pc.put(&blocked);
    assert!(pc.sender.look(None, &|| pc.now).is_empty());
    pc.is(&id(1), State::Waiting, Some(Code::NoRule));
    pc.after(2 * DAY);
    assert!(pc.sender.look(None, &|| pc.now).is_empty());
    pc.is(&id(1), State::Expired, Some(Code::NoRule));
    assert_eq!(pc.notices().len(), 1);
}

fn settle(pc: &Pc, owner: &mut Owner, outcome: Settled) -> cq::error::Result<()> {
    remote::settle(&pc.root, owner, "mac", &id(1), outcome).map(drop)
}

/// An entry that the PC asks about, and that the Mac has.
fn unclear(mac: &Mac) -> Pc {
    let mut pc = with_list();
    pc.put(&entry(1));
    mac.take(&pc.next().unwrap(), pc.now);
    pc.after(DAY);
    pc.look();
    pc.is(&id(1), State::Unclear, None);
    pc
}

/// The owner settles it while the query is on its way: what is final first
/// stays.
#[test]
fn the_receipt_comes_after_the_owner_has_settled_it() {
    let mac = Mac::new();
    let pc = unclear(&mac);
    let query = pc.next().unwrap();
    let receipt = mac.take(&query, pc.now);
    settle(&pc, &mut Owner::at_once(), Settled::NotStored).unwrap();
    let settled = pc.entry(&id(1));
    assert_eq!(settled.state, State::Expired);
    let lines = pc.answer(&query, &receipt);
    let late = format!(
        "out receipt late computer=mac transfer={} outcome=stored",
        id(1)
    );
    assert_eq!(lines, [late]);
    assert_eq!(pc.entry(&id(1)), settled);
    pc.look();
    assert_eq!(pc.notices().len(), 2);
}

/// The note of a notice failed. The next state is another one, and the
/// session hears of it at once.
#[test]
fn a_new_state_has_a_notice_of_its_own() {
    type Next = fn(&Pc, &Mac);
    let refused: Next = |pc, _| {
        let receipt = a_receipt(&id(1), Outcome::Refused, Some(Code::NotStored));
        pc.answer(&pc.next().unwrap(), &receipt);
    };
    let settled: Next = |pc, _| settle(pc, &mut Owner::at_once(), Settled::NotStored).unwrap();
    // The same state with a code says something else too.
    let crashed: Next = |pc, _| {
        let receipt = a_receipt(&id(1), Outcome::Unclear, Some(Code::Crash));
        pc.answer(&pc.next().unwrap(), &receipt);
    };
    for (next, state) in [
        (refused, "State: refused, code not-stored\n"),
        (settled, "State: expired\n"),
        (crashed, "State: unclear, code crash\n"),
    ] {
        let (mut pc, mac) = (with_list(), Mac::new());
        pc.after(DAY);
        pc.put(&in_state(entry(1), State::Unclear));
        let disk = Disk::watch();
        fail_the_note(&disk, &pc, Folder::Outbox);
        pc.look();
        drop(disk);
        assert_eq!(pc.notices().len(), 1);
        assert!(!pc.entry(&id(1)).noticed);
        next(&pc, &mac);
        pc.look();
        let notices = pc.notices();
        assert_eq!(notices.len(), 2, "{state}");
        assert!(notices.iter().any(|n| n.body.contains(state)), "{state}");
        assert!(pc.entry(&id(1)).noticed);
    }
}

/// The other way round: the owner has read something that is not true any
/// more.
#[test]
fn the_receipt_comes_while_the_owner_reads() {
    let mac = Mac::new();
    let pc = unclear(&mac);
    let mut owner = Owner(Box::new(|| {
        pc.deliver(&mac).unwrap();
    }));
    let e = settle(&pc, &mut owner, Settled::NotStored).unwrap_err();
    assert_eq!(e.code, exit::REFUSED);
    drop(owner);
    pc.is(&id(1), State::Stored, None);
}

/// `cq` ended, or could not move it: the bridge does the rest.
#[test]
fn a_settled_entry_that_was_not_moved_is_moved() {
    let mac = Mac::new();
    let pc = unclear(&mac);
    let disk = Disk::watch();
    let ended = disk.crash_after("settle.decided", || {
        settle(&pc, &mut Owner::at_once(), Settled::NotStored)
    });
    assert!(ended.is_none());
    drop(disk);
    assert_eq!(pc.all(&id(1))[0].0, Folder::Outbox);
    // It is final, so it is not asked about any more.
    assert!(pc.next().is_none());
    pc.look();
    pc.is(&id(1), State::Expired, None);
    assert_eq!(pc.notices().len(), 2);
}

/// The same while the answer is on its way: the first final state wins, also
/// before it is in `sent/`.
#[test]
fn a_receipt_changes_no_final_entry_that_was_not_moved() {
    let mac = Mac::new();
    let pc = unclear(&mac);
    let request = pc.next().unwrap();
    let receipt = mac.take(&request, pc.now);
    assert_eq!(receipt.outcome, Outcome::Stored);
    pc.put(&in_state(entry(1), State::Expired));
    let lines = pc.answer(&request, &receipt);
    assert!(lines[0].starts_with("out receipt late"), "{lines:?}");
    pc.look();
    pc.is(&id(1), State::Expired, None);
}

/// Each step waits while `cq` has the lock of the computer, and then goes by
/// what it finds.
#[test]
fn nothing_changes_while_cq_has_the_computer() {
    type Step = fn(&Pc, &(Frame, Receipt));
    let steps: [(State, Step); 3] = [
        (State::Tried, |pc, _| assert!(pc.next().is_none())),
        (State::Tried, |pc, (request, receipt)| {
            let lines = pc.answer(request, receipt);
            assert!(lines[0].starts_with("out receipt late"), "{lines:?}");
        }),
        (State::Unclear, |pc, _| drop(pc.look())),
    ];
    for (state, step) in steps {
        let (pc, mac) = (Pc::new(), Mac::new());
        pc.put(&entry(1));
        let request = pc.next().unwrap();
        let sent = (request.clone(), mac.take(&request, pc.now));
        pc.put(&in_state(entry(1), state));
        let held = locks::computer(&pc.bridge, &value("mac")).unwrap();
        std::thread::scope(|scope| {
            let bridge = scope.spawn(|| step(&pc, &sent));
            // Less than `look` waits.
            std::thread::sleep(Duration::from_millis(300));
            assert!(!bridge.is_finished(), "{state:?}");
            pc.put(&in_state(entry(1), State::Stored));
            drop(held);
        });
        pc.look();
        pc.is(&id(1), State::Stored, None);
        assert!(pc.notices().is_empty());
    }
}

/// A clock that is 3 days later once a step has the lock of the computer, as
/// after a long wait for it. Returns that time too.
fn late_with_the_lock(pc: &Pc) -> (Timestamp, impl Fn() -> Timestamp + use<>) {
    let (now, late) = (pc.now, in_seconds(pc.now, 3 * DAY).get());
    let path = pc.bridge.computer_lock(&value("mac"));
    let clock = move || {
        let file = fsutil::open_lock_file(&path).unwrap();
        match file.try_lock() {
            Ok(()) => now,
            Err(_) => late,
        }
    };
    (late, clock)
}

/// What a step does goes by the time when it has the lock.
#[test]
fn a_long_wait_for_the_lock_counts() {
    let mut pc = Pc::new();
    pc.put(&entry(1));
    let (_, clock) = late_with_the_lock(&pc);
    assert_eq!(clock(), pc.now);
    let request = pc.sender.take_next(&pc.caller("mac"), &|| Ok(()), &clock);
    assert!(request.unwrap().is_none());
    pc.is(&id(1), State::Waiting, None);

    let request = pc.next().unwrap();
    let later = a_receipt(&id(1), Outcome::Later, Some(Code::Limit));
    let (late, clock) = late_with_the_lock(&pc);
    let (mac, sender) = (value("mac"), &pc.sender);
    let result = sender.take_answer(&mac, &request, &later, &clock, &mut Vec::new());
    result.unwrap();
    let until = in_seconds(late, 60 + MARGIN);
    assert_eq!(pc.entry(&id(1)).next_try, Some(until));

    pc.after(2 * DAY);
    let (late, clock) = late_with_the_lock(&pc);
    pc.sender.look(Some(&pc.setup.read_accepted()), &clock);
    pc.is(&id(1), State::Expired, Some(Code::Limit));
    assert_eq!(pc.entry(&id(1)).finished_at, Some(late.into()));
}

/// `cq` and the connection can have the lock between two entries.
#[test]
fn a_look_has_the_lock_for_one_entry_at_a_time() {
    let mut pc = Pc::new();
    for n in 1..=4 {
        pc.put(&entry(n));
    }
    pc.after(2 * DAY);
    // The clock is read when the lock is there.
    let calls = Cell::new(0);
    let clock = || {
        calls.set(calls.get() + 10);
        in_seconds(pc.now, calls.get()).get()
    };
    pc.sender.look(Some(&pc.setup.read_accepted()), &clock);
    let times: BTreeSet<_> = (1..=4).map(|n| pc.entry(&id(n)).finished_at).collect();
    assert_eq!(times.len(), 4, "{times:?}");
}

/// A program hangs with the lock of one computer.
#[test]
fn a_lock_that_never_comes_stops_only_its_computer() {
    let mut pc = Pc::new();
    pc.put(&entry(1));
    pc.put(&to_nas(&pc, 2));
    let mut old = in_state(entry(3), State::Stored);
    old.finished_at = Some(pc.now.into());
    pc.put_in(Folder::Sent, &old);
    pc.after(20 * DAY);
    let held = locks::computer(&pc.bridge, &value("mac")).unwrap();
    let start = Instant::now();
    std::thread::scope(|scope| {
        scope.spawn(|| {
            for _ in 0..2 {
                pc.look();
            }
            assert_eq!(pc.sender.delete_old(pc.now), 0);
        });
    });
    assert!(start.elapsed() < Duration::from_secs(30));
    pc.is(&id(1), State::Waiting, None);
    assert_eq!(pc.notices().len(), 1, "that of the other computer");
    let is_about = |line: &String| {
        line.starts_with("outbox failed computer=mac ") && line.contains("another program")
    };
    let count = |log: Vec<String>| log.iter().filter(|l| is_about(l)).count();
    assert_eq!(count(pc.log()), 1, "{:?}", pc.log());
    drop(held);
    pc.look();
    pc.is(&id(1), State::Expired, None);
    assert_eq!(pc.sender.delete_old(pc.now), 1);
    assert_eq!(count(pc.log()), 1);
}

#[test]
fn a_lock_that_never_comes_has_a_line_for_each_computer() {
    let mut pc = Pc::new();
    pc.put(&entry(1));
    pc.put(&to_nas(&pc, 2));
    pc.after(2 * DAY);
    let held = ["mac", "nas"].map(|name| {
        let file = fsutil::open_lock_file(&pc.bridge.computer_lock(&value(name))).unwrap();
        file.lock().unwrap();
        file
    });
    (0..2).for_each(|_| drop(pc.look()));
    drop(held);
    let log = pc.log();
    assert_eq!(log.len(), 2, "{log:?}");
    for (line, name) in log.iter().zip(["mac", "nas"]) {
        let start = format!("outbox failed computer={name} problem=");
        assert!(line.starts_with(&start) && line.contains("another program"));
    }
}

/// The line of what goes next was made before all of this.
#[test]
fn what_changes_behind_the_line_counts() {
    let (pc, mac) = (Pc::new(), Mac::new());
    for n in 1..=7 {
        pc.put(&entry(n));
    }
    pc.deliver(&mac).unwrap();
    let second = value(&id(2));
    let second = pc.bridge.transfer(Folder::Outbox, &value("mac"), &second);
    fs::remove_file(second).unwrap();
    // Two copies, as after a crash.
    pc.put_in(Folder::Sent, &in_state(entry(3), State::Stored));
    pc.put(&in_state(entry(4), State::Stored));
    let mut overdue = entry(5);
    overdue.expires_at = overdue.queued_at;
    pc.put(&overdue);
    pc.deliver(&mac).unwrap();
    assert_eq!(mac.subjects(), ["Task 1", "Task 6"]);
    pc.forbid();
    assert!(pc.next().is_none());
    pc.is(&id(7), State::Waiting, None);
}

/// The time of `sent/` can be the same after a change, when both came in one
/// tick of the clock of the disk. Here it is the same as at the last look.
fn make_time_the_same(pc: &Pc) {
    let mac = value("mac");
    let folder = fs::metadata(pc.sender.folder(Folder::Sent, &mac)).unwrap();
    let mut seen = locked(&pc.sender.seen);
    let sent = &mut seen.computers.get_mut(&mac).unwrap().sent;
    sent.listed.as_mut().unwrap().1 = Some(folder.modified().unwrap());
}

#[test]
fn what_the_bridge_moves_to_sent_is_found_at_once() {
    let pc = Pc::new();
    pc.put_in(Folder::Sent, &in_state(entry(1), State::Stored));
    pc.put(&entry(2));
    pc.look();
    let request = pc.next().unwrap();
    let refused = a_receipt(&id(2), Outcome::Refused, Some(Code::NoRule));
    pc.answer(&request, &refused);
    make_time_the_same(&pc);
    pc.look();
    assert_eq!(pc.notices().len(), 1);
}

/// The receiver moves the task, and it has no notice: the result says enough.
#[test]
fn a_task_that_its_result_moves_to_sent_is_found_at_once() {
    let pc = Pc::new();
    pc.put_in(Folder::Sent, &in_state(entry(1), State::Stored));
    pc.put(&in_state(task_out(), State::Tried));
    pc.look();
    assert_eq!(arrive(&pc, TASK_OUT), Outcome::Stored);
    make_time_the_same(&pc);
    pc.look();
    let seen = locked(&pc.sender.seen);
    let sent = &seen.computers[&value("mac")].sent;
    assert!(sent.all.contains(&value(TASK_OUT)));
}

#[test]
fn an_entry_in_sent_is_found_within_a_minute() {
    let mut pc = Pc::new();
    pc.put_in(Folder::Sent, &in_state(entry(1), State::Stored));
    pc.look();
    pc.put_in(Folder::Sent, &in_state(entry(2), State::Expired));
    make_time_the_same(&pc);
    pc.look();
    assert!(pc.notices().is_empty());
    pc.after(LIST_EVERY);
    pc.look();
    assert_eq!(pc.notices().len(), 1);
}

/// What needs nothing is not read again, so thousands of entries cost next to
/// nothing.
#[test]
fn a_finished_entry_is_read_once() {
    let mut pc = Pc::new();
    for n in 1..=3 {
        pc.put_in(Folder::Sent, &in_state(entry(n), State::Stored));
    }
    let open = |pc: &Pc| {
        let seen = locked(&pc.sender.seen);
        seen.computers[&value("mac")].sent.open.len()
    };
    pc.look();
    assert_eq!(open(&pc), 0);
    pc.put_in(Folder::Sent, &in_state(entry(4), State::Expired));
    pc.after(LIST_EVERY);
    pc.look();
    // Its notice was given, and the next look finds that.
    assert_eq!((open(&pc), pc.notices().len()), (1, 1));
    pc.look();
    assert_eq!((open(&pc), pc.notices().len()), (0, 1));
}

/// A virus scanner, for example. Only Windows keeps others out of a file.
#[cfg(windows)]
#[test]
fn a_file_that_is_in_use_for_a_moment_is_no_problem() {
    use std::os::windows::fs::OpenOptionsExt;
    let pc = Pc::new();
    pc.put(&entry(1));
    pc.put(&entry(2));
    // Now it knows that no entry has a time to wait for.
    assert_eq!(pc.look().len(), 1);
    let path = pc
        .bridge
        .transfer(Folder::Outbox, &value("mac"), &value(&id(1)));
    let open = || {
        let mut alone = fs::OpenOptions::new();
        alone.read(true).share_mode(0).open(&path).unwrap()
    };
    let file = open();
    assert_eq!(pc.look().len(), 1);
    assert!(pc.log().is_empty());
    // It holds up no other.
    assert_eq!(pc.next_id(), Some(id(2)));
    drop(file);
    pc.look();
    assert!(pc.log().is_empty());
    let file = open();
    for _ in 0..3 {
        pc.look();
    }
    let log = pc.log();
    assert_eq!(log.len(), 1, "{log:?}");
    assert!(log[0].starts_with("outbox failed computer=mac problem="));
    drop(file);
    assert_eq!(pc.next_id(), Some(id(1)));
}

/// The first look needs the time in every entry, and asks again a second
/// later. Until then the others get the locks.
#[cfg(windows)]
#[test]
fn a_file_that_is_in_use_keeps_no_lock_at_the_start() {
    use std::os::windows::fs::OpenOptionsExt;
    let pc = Pc::new();
    pc.put(&entry(1));
    let path = pc
        .bridge
        .transfer(Folder::Outbox, &value("mac"), &value(&id(1)));
    let mut alone = fs::OpenOptions::new();
    let file = alone.read(true).share_mode(0).open(&path).unwrap();
    // A busy computer can be slow once, but not each time. When it is slow
    // each time, a look without that file is too.
    let quickest = |pc: &Pc| {
        let looks = (0..5).map(|_| {
            let start = Instant::now();
            assert!(pc.next().is_none());
            start.elapsed()
        });
        looks.min().unwrap()
    };
    let usual = quickest(&Pc::new());
    let waits = fsutil::RETRY_DELAY * fsutil::RETRIES;
    assert!(quickest(&pc) < usual + waits / 2);
    drop(file);
    assert_eq!(pc.next_id(), Some(id(1)));
}

/// `clean` removes the entry while its request is on the way.
#[test]
fn nothing_comes_back_after_a_clean() {
    let mac = Mac::new();
    let pc = with_list();
    pc.put(&entry(1));
    pc.put(&entry(2));
    pc.look();
    let request = pc.next().unwrap();
    let receipt = mac.take(&request, pc.now);
    remote::clean(&pc.root, &mut Owner::at_once(), "mac").unwrap();
    let lines = pc.answer(&request, &receipt);
    assert!(lines[0].starts_with("out receipt late"), "{lines:?}");
    // The alias list says that the computer is gone, whatever the rules say.
    let removed = End::Ours(CloseReason::Removed);
    assert!(matches!(pc.try_next("mac"), Err(Stop::End(end)) if end == removed));
    assert!(pc.look().is_empty());
    assert!(pc.all(&id(1)).is_empty() && pc.all(&id(2)).is_empty());
    assert!(pc.notices().is_empty());
}

#[test]
fn a_clean_sees_what_the_bridge_has_sent_meanwhile() {
    let pc = with_list();
    pc.put(&entry(1));
    let sent = Rc::new(RefCell::new(None));
    let mut owner = Owner(Box::new(|| *sent.borrow_mut() = pc.next()));
    let e = remote::clean(&pc.root, &mut owner, "mac").unwrap_err();
    assert_eq!(e.code, exit::REFUSED);
    drop(owner);
    assert!(sent.borrow().is_some());
    pc.is(&id(1), State::Tried, None);
}

/// Many of each at once, with real threads: every entry ends once.
#[test]
fn the_owner_and_the_bridge_work_at_the_same_time() {
    // So many requests go in the order of the entries.
    const ENTRIES: u32 = TURN_AFTER;
    let mac = Mac::new();
    let mut pc = with_list();
    (1..=ENTRIES).for_each(|n| pc.put(&entry(n)));
    for n in 1..=ENTRIES {
        let request = pc.next().unwrap();
        assert_eq!(id_of(&request).as_str(), id(n));
        mac.take(&request, pc.now);
    }
    for n in 1..=ENTRIES {
        pc.put(&in_state(entry(n), State::Unclear));
    }
    pc.after(60);
    let (pc, mac) = (&pc, &mac);
    std::thread::scope(|scope| {
        scope.spawn(|| {
            let mut round = rounds();
            while pc.deliver(mac).is_some() {
                round();
            }
        });
        scope.spawn(|| (0..20).for_each(|_| drop(pc.look())));
        for n in (1..=ENTRIES).rev() {
            let settled = remote::settle(
                &pc.root,
                &mut Owner::at_once(),
                "mac",
                &id(n),
                Settled::Stored,
            );
            if let Err(e) = settled {
                assert_eq!(e.code, exit::REFUSED, "{e}");
            }
        }
    });
    pc.look();
    for n in 1..=ENTRIES {
        pc.is(&id(n), State::Stored, None);
    }
}

/// A crash between the move and its end can leave both. The one in `sent/`
/// is the final one.
#[test]
fn of_two_copies_the_final_one_stays() {
    for crash in [false, true] {
        let mut pc = Pc::new();
        pc.put(&in_state(entry(1), State::Tried));
        let stored = in_state(entry(1), State::Stored);
        pc.put_in(Folder::Sent, &stored);
        assert!(pc.next().is_none());
        if crash {
            let disk = Disk::watch();
            assert!(disk.crash_after("send.removed", || pc.look()).is_none());
            disk.power_cut();
            pc.restart();
        }
        pc.look();
        assert_eq!(pc.entry(&id(1)), stored);
    }
}

/// A final state that is there, but not yet sure to last, is made so before
/// something relies on it.
#[test]
fn a_final_state_that_was_found_lasts() {
    for folder in [Folder::Outbox, Folder::Sent] {
        let mut pc = Pc::new();
        pc.put(&in_state(entry(1), State::Tried));
        let stored = in_state(entry(1), State::Stored);
        let path = pc.bridge.transfer(folder, &value("mac"), &value(&id(1)));
        let disk = Disk::watch();
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let tmp = pc.bridge.folder(Folder::Tmp);
        fsutil::write_atomic(&tmp, &path, &file_bytes(&stored)).unwrap();
        pc.look();
        disk.power_cut();
        pc.restart();
        assert_eq!(pc.entry(&id(1)), stored, "{folder:?}");
    }
}

#[test]
fn a_file_that_cannot_be_read_holds_up_nothing() {
    let (pc, mac) = (Pc::new(), Mac::new());
    pc.put(&entry(1));
    let dir = pc.bridge.folder(Folder::Outbox).join("mac");
    fs::write(dir.join(format!("{}.json", id(2))), "{ secret").unwrap();
    fs::write(dir.join("notes.json"), "mine").unwrap();
    for _ in 0..3 {
        assert_eq!(pc.look().len(), 1);
    }
    pc.deliver(&mac).unwrap();
    assert!(pc.look().is_empty());
    assert_eq!(mac.subjects(), ["Task 1"]);
    let log = pc.log();
    let failed = log
        .iter()
        .filter(|l| l.starts_with("outbox failed computer=mac "));
    assert_eq!(failed.count(), 1, "{log:?}");
    assert!(!log.concat().contains("secret"));
    assert!(dir.join("notes.json").exists());
}

#[test]
fn a_folder_that_cannot_be_listed_has_one_line() {
    let pc = Pc::new();
    for folder in [Folder::Outbox, Folder::Sent] {
        let dir = pc.bridge.folder(folder);
        fs::remove_dir(&dir).unwrap();
        fs::write(&dir, "").unwrap();
    }
    for _ in 0..3 {
        assert!(pc.look().is_empty());
    }
    let log = pc.log();
    assert_eq!(log.len(), 2, "{log:?}");
    for (line, folder) in log.iter().zip(["outbox", "sent"]) {
        assert!(line.starts_with("outbox failed problem="), "{line}");
        assert!(line.contains(folder), "{line}");
    }
}

#[test]
fn a_folder_that_leads_elsewhere_is_left_alone() {
    let pc = Pc::new();
    pc.put(&entry(1));
    let dir = pc.bridge.folder(Folder::Outbox).join("mac");
    let elsewhere = pc.setup.root().join("elsewhere");
    let before = fs::read(message_file(&dir, &id(1))).unwrap();
    fs::rename(&dir, &elsewhere).unwrap();
    cq::bridge::fixtures::redirect(&dir, &elsewhere);
    assert!(pc.look().is_empty());
    assert!(pc.try_next("mac").is_err());
    assert!(fs::read(message_file(&elsewhere, &id(1))).unwrap() == before);
}

#[test]
fn an_old_entry_is_deleted_once_its_notice_is_given() {
    let mut pc = Pc::new();
    for n in 1..=4 {
        let mut old = in_state(entry(n), State::Stored);
        old.finished_at = Some(pc.now.into());
        pc.put_in(Folder::Sent, &old);
    }
    let mut due = in_state(entry(5), State::Expired);
    due.finished_at = Some(pc.now.into());
    pc.put_in(Folder::Sent, &due);
    let broken = pc
        .bridge
        .folder(Folder::Sent)
        .join("mac")
        .join(format!("{}.json", id(6)));
    fs::write(&broken, "{").unwrap();
    pc.after(KEEP);
    assert_eq!(pc.sender.delete_old(pc.now), 0);
    pc.after(1);
    let mut young = in_state(entry(4), State::Stored);
    young.finished_at = Some(pc.now.into());
    pc.put_in(Folder::Sent, &young);
    assert_eq!(pc.sender.delete_old(pc.now), 3);
    pc.is(&id(4), State::Stored, None);
    pc.is(&id(5), State::Expired, None);
    pc.look();
    assert_eq!(pc.notices().len(), 1);
    assert_eq!(pc.sender.delete_old(pc.now), 1);
    assert!(pc.all(&id(5)).is_empty() && broken.exists());
}
