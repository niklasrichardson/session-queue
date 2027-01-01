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
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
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
}

impl Block {
    fn starts(&self) -> i64 {
        self.start.get().as_second()
    }

    fn count(&self, asked: Asked) -> u64 {
        match asked {
            Asked::Message => self.messages,
            Asked::Control => self.control,
            Asked::Query => self.queries,
        }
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
    /// Count a frame of `bytes` bytes that came at `now`. True when it is the
    /// first one over the limit.
    pub fn add(&mut self, asked: Asked, bytes: usize, per_hour: u16, now: Timestamp) -> bool {
        self.move_to(now);
        let was_over = self.is_over(asked, per_hour);
        let current = self.blocks.last_mut().expect("the block of now");
        match asked {
            Asked::Message => {
                current.messages = current.messages.saturating_add(1);
                current.bytes = current.bytes.saturating_add(bytes as u64);
            }
            Asked::Control => current.control = current.control.saturating_add(1),
            Asked::Query => current.queries = current.queries.saturating_add(1),
        }
        !was_over && self.is_over(asked, per_hour)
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

    /// The seconds until the oldest block with such a frame leaves the hour.
    pub fn wait(&self, asked: Asked, now: Timestamp) -> u32 {
        let oldest = self.blocks.iter().find(|b| b.count(asked) > 0);
        let left = oldest.map_or(HOUR, |b| b.starts() + HOUR - now.as_second());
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
        };
        for late in self.blocks.extract_if(.., |b| b.starts() >= start) {
            current.messages = current.messages.saturating_add(late.messages);
            current.bytes = current.bytes.saturating_add(late.bytes);
            current.control = current.control.saturating_add(late.control);
            current.queries = current.queries.saturating_add(late.queries);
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
        assert_eq!(counters.wait(Asked::Message, at(301)), 3299);
        assert!(message(&mut counters, 3599));
        // It had 2 of them, and 3 are left with the new one over the limit.
        assert!(message(&mut counters, 3600));
        assert_eq!(counters.wait(Asked::Message, at(3600)), 300);
        // All but the one of 3599 and the one of 3600 are gone.
        assert!(!message(&mut counters, 3900));
        assert!(!message(&mut counters, 9000));
        assert_eq!(counters.blocks.len(), 1);
    }

    #[test]
    fn only_the_first_frame_over_a_limit_says_so() {
        let mut counters = Counters::default();
        let over: Vec<bool> = (0..6)
            .map(|_| counters.add(Asked::Message, 1, 3, at(0)))
            .collect();
        assert_eq!(over, [false, false, false, true, false, false]);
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
        assert_eq!(counters.wait(Asked::Message, at(0)), 3600);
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
