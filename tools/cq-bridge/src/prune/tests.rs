use std::cell::Cell;

use cq::bridge::file_bytes;
use cq::bridge::fixtures::{finished, task_in_prepared, value};
use cq::bridge::receipt::Code;
use cq::faults::Disk;

use super::*;
use crate::fixtures::Setup;

const NOW: &str = "2027-03-01T12:00:00Z";
/// 30 days before, and a second more.
const LAST: &str = "2027-01-30T12:00:00Z";
const OLD: &str = "2027-01-30T11:59:59Z";

fn setup() -> (Setup, Bridge) {
    let setup = Setup::new();
    let bridge = setup.bridge();
    bridge.make_durable(&[Folder::Receipts]).unwrap();
    (setup, bridge)
}

fn id(n: usize) -> TransferId {
    value(&format!("{n:032x}"))
}

/// The record of transfer `n`.
fn put(bridge: &Bridge, n: usize, queued_at: &str, stored_at: &str, outcome: Outcome) {
    let mut prepared = task_in_prepared();
    prepared.transfer_id = id(n);
    prepared.queued_at = value(queued_at);
    let code = match outcome {
        Outcome::Unclear => Some(Code::Crash),
        Outcome::Refused => Some(Code::NoRule),
        _ => None,
    };
    let mut record = finished(prepared, outcome, code);
    record.stored_at = value(stored_at);
    std::fs::write(bridge.receipt(&id(n)), file_bytes(&record)).unwrap();
}

fn at(setup: &Setup, now: &str) -> Result<usize> {
    let now = value::<Time>(now).get();
    prune(&setup.settings(), &setup.bridge(), now, &|_| false)
}

/// The transfers that have a record.
fn left(bridge: &Bridge) -> Vec<usize> {
    let receipts = bridge.folder(Folder::Receipts);
    let stems = fsutil::try_json_stems(&receipts, |_| true).unwrap();
    let mut left: Vec<_> = stems
        .iter()
        .map(|s| usize::from_str_radix(s, 16).unwrap())
        .collect();
    left.sort_unstable();
    left
}

fn replay(bridge: &Bridge) -> Option<Time> {
    bridge::read::<Replay>(&bridge.replay())
        .ok()
        .map(|r| r.time)
}

#[test]
fn a_record_goes_after_30_days_and_an_unclear_one_never() {
    let (setup, bridge) = setup();
    put(&bridge, 1, "2027-01-20T00:00:00Z", OLD, Outcome::Stored);
    put(&bridge, 2, "2027-01-22T00:00:00Z", OLD, Outcome::Refused);
    put(&bridge, 3, "2027-01-29T00:00:00Z", LAST, Outcome::Stored);
    put(&bridge, 4, "2027-01-25T00:00:00Z", OLD, Outcome::Unclear);
    assert_eq!(at(&setup, NOW).unwrap(), 2);
    assert_eq!(left(&bridge), [3, 4]);
    // Of those that went, the latest.
    assert_eq!(replay(&bridge), Some(value("2027-01-22T00:00:00Z")));
    assert_eq!(at(&setup, NOW).unwrap(), 0);
}

#[test]
fn nothing_old_writes_nothing() {
    let (setup, bridge) = setup();
    put(&bridge, 1, OLD, LAST, Outcome::Stored);
    assert_eq!(at(&setup, NOW).unwrap(), 0);
    assert!(!bridge.replay().exists());
}

/// Else a transfer from before could be stored again.
#[test]
fn the_time_never_goes_back() {
    let (setup, bridge) = setup();
    let time = value("2027-01-25T00:00:00Z");
    bridge.write(&bridge.replay(), &Replay { time }).unwrap();
    put(&bridge, 1, "2027-01-20T00:00:00Z", OLD, Outcome::Stored);
    assert_eq!(at(&setup, NOW).unwrap(), 1);
    assert_eq!(replay(&bridge), Some(time));
}

/// A clock that jumps ahead removes records early, and the time in the file
/// is that of the sender, so it covers them all the same. A clock that jumps
/// back removes nothing.
#[test]
fn a_clock_that_jumps_leaves_no_gap() {
    let (setup, bridge) = setup();
    put(&bridge, 1, LAST, LAST, Outcome::Stored);
    put(&bridge, 2, NOW, NOW, Outcome::Stored);
    assert_eq!(at(&setup, "2020-01-01T00:00:00Z").unwrap(), 0);
    assert_eq!(left(&bridge), [1, 2]);
    assert_eq!(at(&setup, "2037-01-01T00:00:00Z").unwrap(), 2);
    assert_eq!(replay(&bridge), Some(value(NOW)));
    // Back again, with another old record.
    put(&bridge, 3, "2027-01-20T00:00:00Z", OLD, Outcome::Stored);
    assert_eq!(at(&setup, NOW).unwrap(), 1);
    assert_eq!(replay(&bridge), Some(value(NOW)));
}

#[test]
fn without_a_time_that_can_be_read_everything_stays() {
    let (setup, bridge) = setup();
    put(&bridge, 1, OLD, OLD, Outcome::Stored);
    fs::write(bridge.replay(), "SECRET").unwrap();
    let e = at(&setup, NOW).unwrap_err();
    assert!(e.message.ends_with("is damaged"), "{}", e.message);
    fs::remove_file(bridge.replay()).unwrap();
    fs::create_dir(bridge.replay()).unwrap();
    assert!(at(&setup, NOW).is_err());
    assert_eq!(left(&bridge), [1]);
}

#[test]
fn a_damaged_record_stays_and_the_others_go() {
    let (setup, bridge) = setup();
    put(&bridge, 1, OLD, OLD, Outcome::Stored);
    fs::write(bridge.receipt(&id(2)), "SECRET").unwrap();
    assert_eq!(at(&setup, NOW).unwrap(), 1);
    assert_eq!(left(&bridge), [2]);
}

/// The time is on the disk before the first record goes.
#[test]
fn a_program_that_ends_at_any_step_leaves_no_gap() {
    for (step, count) in [("prune.time", 3), ("prune.removed", 2)] {
        let (setup, bridge) = setup();
        for n in 1..=3 {
            put(&bridge, n, OLD, OLD, Outcome::Stored);
        }
        let disk = Disk::watch();
        let ended = disk.crash_after(step, || at(&setup, NOW));
        assert!(ended.is_none(), "{step}");
        disk.power_cut();
        assert_eq!(left(&bridge).len(), count, "{step}");
        assert_eq!(replay(&bridge), Some(value(OLD)), "{step}");
        assert_eq!(at(&setup, NOW).unwrap(), count);
        assert!(left(&bridge).is_empty());
    }
}

#[test]
fn a_time_that_cannot_be_written_keeps_the_records() {
    let (setup, bridge) = setup();
    put(&bridge, 1, OLD, OLD, Outcome::Stored);
    let disk = Disk::watch();
    for _ in 0..=fsutil::RETRIES {
        let hook = || Err(std::io::Error::other("the disk fails"));
        disk.at(cq::faults::Step::Rename, &bridge.replay(), hook);
    }
    assert!(at(&setup, NOW).is_err());
    assert_eq!(left(&bridge), [1]);
}

/// So no message is looked up between the two writes.
#[test]
fn the_rules_lock_is_held() {
    let (setup, bridge) = setup();
    put(&bridge, 1, OLD, OLD, Outcome::Stored);
    let path = setup.settings().join("state/bridge/rules.lock");
    let disk = Disk::watch();
    disk.at(cq::faults::Step::Rename, &bridge.replay(), move || {
        let file = std::fs::File::options().write(true).open(path).unwrap();
        assert!(matches!(
            file.try_lock(),
            Err(std::fs::TryLockError::WouldBlock)
        ));
        Ok(())
    });
    assert_eq!(at(&setup, NOW).unwrap(), 1);
}

/// The rules lock is free for a while in between, and a stop ends it there.
#[test]
fn many_records_go_in_parts() {
    let (setup, bridge) = setup();
    for n in 0..=IN_A_ROW {
        put(&bridge, n, OLD, OLD, Outcome::Stored);
    }
    let path = setup.settings().join("state/bridge/rules.lock");
    let pauses = Cell::new(0);
    let is_stopping = |time: Duration| {
        if !time.is_zero() {
            let file = fs::File::options().write(true).open(&path).unwrap();
            file.try_lock().unwrap();
            pauses.set(pauses.get() + 1);
        }
        !time.is_zero()
    };
    let now = value::<Time>(NOW).get();
    let count = prune(&setup.settings(), &bridge, now, &is_stopping).unwrap();
    assert_eq!((count, pauses.get()), (IN_A_ROW, 1));
    assert_eq!(left(&bridge).len(), 1);
    assert_eq!(at(&setup, NOW).unwrap(), 1);
}

#[test]
fn a_stop_ends_the_look_for_old_records() {
    let (setup, bridge) = setup();
    for n in 0..5 {
        put(&bridge, n, OLD, OLD, Outcome::Stored);
    }
    let looks = Cell::new(0);
    let is_stopping = |_| looks.replace(looks.get() + 1) >= 2;
    let now = value::<Time>(NOW).get();
    assert_eq!(old(&bridge, now, &is_stopping).unwrap().len(), 2);
    assert_eq!(looks.get(), 3);
    // And nothing is removed then.
    looks.set(0);
    let count = prune(&setup.settings(), &bridge, now, &is_stopping).unwrap();
    assert_eq!((count, left(&bridge).len()), (0, 5));
}

#[test]
fn the_thread_prunes_at_once_and_ends_with_the_pruner() {
    let (setup, bridge) = setup();
    let long_ago = "2020-01-01T00:00:00Z";
    put(&bridge, 1, long_ago, long_ago, Outcome::Stored);
    let log = LogFile::of(&bridge);
    let pruner = Pruner::start(&setup.settings(), &Root::at(setup.root()), log).unwrap();
    let start = std::time::Instant::now();
    while !left(&bridge).is_empty() {
        assert!(start.elapsed() < Duration::from_secs(60));
        thread::sleep(Duration::from_millis(5));
    }
    drop(pruner);
    let text = fs::read_to_string(bridge.log()).unwrap();
    assert!(
        text.trim_end().ends_with(" receipts pruned count=1"),
        "{text}"
    );
}
