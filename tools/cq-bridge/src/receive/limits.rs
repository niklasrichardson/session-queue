//! How much a computer has sent in the last hour (`docs/BRIDGE.md`, section
//! 14): `bridge/limits/<computer>.json`, in 12 blocks of 5 minutes. Only this
//! program uses it, under the computer lock.

use std::path::Path;

use cq::bridge::Record;
use cq::bridge::values::Time;
use cq::timefmt::Timestamp;
use serde::{Deserialize, Serialize};

/// Of messages, an hour.
const MAX_BYTES: u64 = 4 * 1024 * 1024;
const MAX_CONTROL: u64 = 30;
const MAX_QUERIES: u64 = 600;
/// In seconds.
const HOUR: i64 = 60 * 60;
const BLOCK: i64 = 5 * 60;

/// The frames that came, of one kind.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Asked {
    Message,
    Control,
    Query,
}

/// What came in 5 minutes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Block {
    /// A multiple of 5 minutes, by the clock of this computer.
    start: Time,
    messages: u64,
    /// Of the messages.
    bytes: u64,
    control: u64,
    queries: u64,
    /// The log got the line that says that this limit is reached.
    said: Vec<Asked>,
}

impl Block {
    fn starts(&self) -> i64 {
        self.start.get().as_second()
    }
}

/// The blocks of the last hour that have something, oldest first.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Counters {
    blocks: Vec<Block>,
}

impl Record for Counters {
    fn check(&self, _path: &Path) -> Result<(), String> {
        let starts: Vec<i64> = self.blocks.iter().map(Block::starts).collect();
        let in_order = starts.windows(2).all(|w| w[0] < w[1]);
        if in_order && starts.iter().all(|s| s % BLOCK == 0) {
            Ok(())
        } else {
            Err("the blocks are not in order".to_owned())
        }
    }
}

impl Counters {
    /// Count a frame of `bytes` bytes that came at `now`. True when it is over
    /// the limit, and no other one was in the last hour.
    pub fn add(&mut self, asked: Asked, bytes: usize, per_hour: u16, now: Timestamp) -> bool {
        self.move_to(now);
        let current = self.blocks.last_mut().expect("the block of now");
        match asked {
            Asked::Message => {
                current.messages = current.messages.saturating_add(1);
                current.bytes = current.bytes.saturating_add(bytes as u64);
            }
            Asked::Control => current.control = current.control.saturating_add(1),
            Asked::Query => current.queries = current.queries.saturating_add(1),
        }
        if !self.is_over(asked, per_hour) || self.blocks.iter().any(|b| b.said.contains(&asked)) {
            return false;
        }
        let current = self.blocks.last_mut().expect("the block of now");
        current.said.push(asked);
        true
    }

    /// `per_hour` is for messages. The bytes count for them too.
    pub fn is_over(&self, asked: Asked, per_hour: u16) -> bool {
        let sum = |of: fn(&Block) -> u64| self.blocks.iter().map(of).fold(0, u64::saturating_add);
        match asked {
            Asked::Message => sum(|b| b.messages) > per_hour.into() || sum(|b| b.bytes) > MAX_BYTES,
            Asked::Control => sum(|b| b.control) > MAX_CONTROL,
            Asked::Query => sum(|b| b.queries) > MAX_QUERIES,
        }
    }

    /// The seconds until such a frame of `bytes` bytes is within the limit,
    /// when no other one comes before. What was counted until `now` counts,
    /// also the one that has to wait.
    pub fn wait(&self, asked: Asked, bytes: usize, per_hour: u16, now: Timestamp) -> u32 {
        let fits = |at: &i64| {
            let mut then = self.clone();
            let at = Timestamp::from_second(*at).expect("close to now");
            then.add(asked, bytes, per_hour, at);
            !then.is_over(asked, per_hour)
        };
        // It changes only when a block leaves the hour.
        let at = self.blocks.iter().map(|b| b.starts() + HOUR).find(fits);
        let left = at.map_or(HOUR, |at| at - now.as_second());
        u32::try_from(left.clamp(1, HOUR)).expect("at most an hour")
    }

    /// Forget what is more than an hour old, and make the block of `now` the
    /// last one. What is after it, from before the clock went back, counts as
    /// of now: it must not count for longer than an hour, nor be forgotten.
    fn move_to(&mut self, now: Timestamp) {
        let now = now.as_second();
        let start = now - now.rem_euclid(BLOCK);
        let mut current = Block {
            start: Timestamp::from_second(start).expect("close to now").into(),
            messages: 0,
            bytes: 0,
            control: 0,
            queries: 0,
            said: Vec::new(),
        };
        for late in self.blocks.extract_if(.., |b| b.starts() >= start) {
            current.messages = current.messages.saturating_add(late.messages);
            current.bytes = current.bytes.saturating_add(late.bytes);
            current.control = current.control.saturating_add(late.control);
            current.queries = current.queries.saturating_add(late.queries);
            current.said.extend(late.said);
        }
        self.blocks.retain(|b| b.starts() + HOUR > start);
        self.blocks.push(current);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cq::bridge::fixtures::value;

    /// `seconds` after 10 o'clock, when a block starts.
    fn at(seconds: i64) -> Timestamp {
        let ten: Time = value("2026-12-31T10:00:00Z");
        Timestamp::from_second(ten.get().as_second() + seconds).unwrap()
    }

    fn message(counters: &mut Counters, now: i64) -> bool {
        counters.add(Asked::Message, 100, 3, at(now));
        counters.is_over(Asked::Message, 3)
    }

    #[test]
    fn a_limit_counts_the_last_hour_in_blocks() {
        let mut counters = Counters::default();
        for now in [0, 299, 300] {
            assert!(!message(&mut counters, now));
        }
        assert!(message(&mut counters, 301));
        assert_eq!(counters.blocks.len(), 2);
        // Until the first block is an hour old.
        assert_eq!(counters.wait(Asked::Message, 100, 3, at(301)), 3299);
        assert!(message(&mut counters, 3599));
        // It had 2 of them, and 3 are left with the new one over the limit.
        assert!(message(&mut counters, 3600));
        assert_eq!(counters.wait(Asked::Message, 100, 3, at(3600)), 300);
        // All but the one of 3599 and the one of 3600 are gone.
        assert!(!message(&mut counters, 3900));
        assert!(!message(&mut counters, 9000));
        assert_eq!(counters.blocks.len(), 1);
    }

    /// Also when it was within the limit for a moment.
    #[test]
    fn only_the_first_frame_over_a_limit_in_an_hour_says_so() {
        let mut counters = Counters::default();
        let mut add = |now| counters.add(Asked::Message, 1, 3, at(now));
        let over = [0, 0, 600, 600, 600, 3600, 4199, 4200, 4200].map(&mut add);
        let first = over.iter().enumerate().filter(|(_, is_first)| **is_first);
        assert_eq!(first.map(|(n, _)| n).collect::<Vec<_>>(), [3, 8]);
        // Of another kind.
        let over = (0..=MAX_CONTROL).map(|_| counters.add(Asked::Control, 1, 3, at(4200)));
        assert_eq!(over.filter(|is_first| *is_first).count(), 1);
    }

    /// A sender has more to send than the limit, and sends again when the
    /// receiver says so: each wait ends with a message that is taken.
    #[test]
    fn who_waits_as_long_as_it_says_gets_through() {
        let most = usize::try_from(MAX_BYTES).unwrap();
        let cases = [1, 2, 10, 120].map(|limit| (limit, 100));
        for (per_hour, bytes) in cases
            .into_iter()
            .chain([most, most / 2, most / 10, 160 * 1024].map(|bytes| (600, bytes)))
        {
            // From the start of a block, its end, and in between.
            for start in [0, 1, 150, 299] {
                let mut counters = Counters::default();
                let (mut now, mut taken, mut is_retry) = (start, 0, false);
                while now < 3 * 24 * HOUR {
                    counters.add(Asked::Message, bytes, per_hour, at(now));
                    if counters.is_over(Asked::Message, per_hour) {
                        assert!(!is_retry, "{per_hour} {bytes} {now}");
                        is_retry = true;
                        now += i64::from(counters.wait(Asked::Message, bytes, per_hour, at(now)));
                    } else {
                        is_retry = false;
                        taken += 1;
                        now += 1;
                    }
                }
                // At least one an hour.
                assert!(taken >= 3 * 24, "{per_hour} {bytes}: {taken}");
            }
        }
    }

    #[test]
    fn who_does_not_wait_gets_nothing_through() {
        for per_hour in [1, 2, 10] {
            let mut counters = Counters::default();
            let taken = (0..24 * 60).filter(|minute| {
                counters.add(Asked::Message, 100, per_hour, at(minute * 60));
                !counters.is_over(Asked::Message, per_hour)
            });
            assert_eq!(taken.count(), usize::from(per_hour));
        }
    }

    #[test]
    fn each_kind_has_its_own_limit_and_messages_have_one_for_the_bytes() {
        for (asked, limit) in [
            (Asked::Message, 600),
            (Asked::Control, MAX_CONTROL),
            (Asked::Query, MAX_QUERIES),
        ] {
            let mut counters = Counters::default();
            for n in 1..=limit + 1 {
                counters.add(asked, 1, 600, at(0));
                assert_eq!(counters.is_over(asked, 600), n > limit, "{asked:?} {n}");
            }
            for other in [Asked::Message, Asked::Control, Asked::Query] {
                assert_eq!(counters.is_over(other, 600), other == asked);
            }
        }
        let mut counters = Counters::default();
        let half = usize::try_from(MAX_BYTES / 2).unwrap();
        for (bytes, is_over) in [(half, false), (half, false), (1, true)] {
            counters.add(Asked::Message, bytes, 600, at(0));
            assert_eq!(counters.is_over(Asked::Message, 600), is_over);
        }
    }

    /// Section 9.4: the limits use the clock of this computer, and it jumps.
    #[test]
    fn a_clock_that_goes_back_loses_no_count_and_keeps_none_for_ever() {
        let mut counters = Counters::default();
        for _ in 0..4 {
            message(&mut counters, 100_000);
        }
        assert!(message(&mut counters, 0));
        assert_eq!(counters.wait(Asked::Message, 100, 3, at(0)), 3600);
        assert_eq!(counters.blocks.len(), 1);
        assert!(!message(&mut counters, 3600));
        // Forward: nothing of the last hour is left.
        assert!(!message(&mut counters, 100_000));
        assert_eq!(counters.blocks.len(), 1);
    }

    #[test]
    fn the_file_keeps_the_counters_and_refuses_blocks_in_disorder() {
        let mut counters = Counters::default();
        message(&mut counters, 0);
        message(&mut counters, 700);
        let path = Path::new("mac.json");
        counters.check(path).unwrap();
        let bytes = cq::bridge::file_bytes(&counters);
        let read: Counters = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(read, counters);
        counters.blocks.reverse();
        assert!(counters.check(path).is_err());
        counters.blocks.truncate(1);
        counters.blocks[0].start = at(1).into();
        assert!(counters.check(path).is_err());
    }
}
