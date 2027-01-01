//! What the listener lets in before it knows who is calling, and how it tells
//! the log about the rest (`docs/BRIDGE.md`, sections 5.3, 14 and 15.1).
//! Everything here has a fixed size, whatever comes from the network. The
//! time is an argument, so the tests need no waits.

use std::collections::{BTreeMap, VecDeque};
use std::net::IpAddr;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use cq::bridge::values::ComputerName;

use super::{Refusal, locked};

/// Connections that are not open yet, and test connections.
pub const MAX_PENDING: usize = 8;
/// The same for one address.
pub const MAX_PENDING_PER_ADDRESS: usize = 2;
/// Connections of one address in `RATE_TIME`.
pub const MAX_PER_ADDRESS: usize = 20;
/// Test connections of one computer in `RATE_TIME`.
pub const MAX_TESTS: usize = 16;
pub const RATE_TIME: Duration = Duration::from_secs(60);
/// The most that the other side may send before it is known: both TLS flights
/// and a `hello` need less than 10 KiB.
pub const MAX_BYTES_BEFORE_LOGIN: usize = 64 * 1024;

/// How many addresses are counted at the same time. An `allow_from` can name
/// more of them than the memory should hold.
const MAX_COUNTED: usize = 1024;

/// One log line for each address in this time.
const LOG_TIME: Duration = Duration::from_secs(60);
/// The addresses with lines of their own: the ones in the rules, and others.
/// The rest share one line.
const MAX_LISTED_LINES: usize = 32;
const MAX_OTHER_LINES: usize = 16;

/// What happened in the last `RATE_TIME`. Only what was allowed counts, so
/// one that is refused can come back as soon as the oldest one is out.
#[derive(Default)]
struct Recent(VecDeque<Instant>);

impl Recent {
    fn allow(&mut self, max: usize, now: Instant) -> bool {
        self.drop_old(now);
        let allowed = self.0.len() < max;
        if allowed {
            self.0.push_back(now);
        }
        allowed
    }

    fn drop_old(&mut self, now: Instant) {
        let is_old = |at: &Instant| now.saturating_duration_since(*at) >= RATE_TIME;
        while self.0.front().is_some_and(is_old) {
            self.0.pop_front();
        }
    }
}

#[derive(Default)]
struct Counts {
    /// The address of each connection that holds a place.
    pending: Vec<IpAddr>,
    addresses: BTreeMap<IpAddr, Recent>,
    tests: BTreeMap<ComputerName, Recent>,
}

/// Counts the connections that were accepted, over all listeners.
#[derive(Default)]
pub struct Gate(Mutex<Counts>);

impl Gate {
    /// A place for one more connection from `source`, or why there is none.
    pub fn admit(self: &Arc<Self>, source: IpAddr, now: Instant) -> Result<Place, Refusal> {
        let mut counts = locked(&self.0);
        let of_source = counts.pending.iter().filter(|a| **a == source).count();
        if counts.pending.len() >= MAX_PENDING || of_source >= MAX_PENDING_PER_ADDRESS {
            return Err(Refusal::TooManyPending);
        }
        if !counts.addresses.contains_key(&source) && counts.addresses.len() >= MAX_COUNTED {
            counts.make_room(now);
        }
        let recent = counts.addresses.entry(source).or_default();
        if !recent.allow(MAX_PER_ADDRESS, now) {
            return Err(Refusal::TooOften);
        }
        counts.pending.push(source);
        Ok(Place {
            gate: self.clone(),
            source,
        })
    }

    /// One more test connection of `computer` is within its limit.
    pub fn admit_test(&self, computer: &ComputerName, now: Instant) -> bool {
        let mut counts = locked(&self.0);
        let recent = counts.tests.entry(computer.clone()).or_default();
        recent.allow(MAX_TESTS, now)
    }

    #[cfg(test)]
    pub fn pending(&self) -> usize {
        locked(&self.0).pending.len()
    }

    /// Forget the computers that are not in the rules any more.
    pub fn keep_tests(&self, is_known: impl Fn(&ComputerName) -> bool) {
        locked(&self.0).tests.retain(|name, _| is_known(name));
    }
}

impl Counts {
    /// Forget the addresses that are quiet, or else the one that was quiet
    /// for the longest time.
    fn make_room(&mut self, now: Instant) {
        self.addresses.retain(|_, recent| {
            recent.drop_old(now);
            !recent.0.is_empty()
        });
        if self.addresses.len() >= MAX_COUNTED {
            let last = |(_, recent): &(&IpAddr, &Recent)| recent.0.back().copied();
            let oldest = self.addresses.iter().min_by_key(last).map(|(a, _)| *a);
            if let Some(oldest) = oldest {
                self.addresses.remove(&oldest);
            }
        }
    }
}

/// The place of one connection that is not open yet. It is free again when
/// this is dropped, also after a panic.
pub struct Place {
    gate: Arc<Gate>,
    source: IpAddr,
}

impl Drop for Place {
    fn drop(&mut self) {
        let mut counts = locked(&self.gate.0);
        if let Some(i) = counts.pending.iter().position(|a| *a == self.source) {
            counts.pending.swap_remove(i);
        }
    }
}

/// One line for the log about connections that were refused before login.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refused {
    /// `None`: more addresses than have a line of their own.
    pub source: Option<IpAddr>,
    pub why: Refusal,
    /// Since the last line of this address.
    pub count: u64,
}

/// The refusals of one address.
struct Group {
    is_listed: bool,
    last_line: Instant,
    /// Not in a line yet.
    waiting: Option<Refused>,
}

/// Groups the refusals: the first one of an address has a line at once, the
/// others of the same minute one line together.
#[derive(Default)]
pub struct Refusals {
    groups: BTreeMap<Option<IpAddr>, Group>,
}

impl Refusals {
    /// A line for now, if it has one. `is_listed`: the rules name the
    /// address. So strangers cannot take the lines of the others.
    #[must_use]
    pub fn add(
        &mut self,
        source: IpAddr,
        is_listed: bool,
        why: Refusal,
        now: Instant,
    ) -> Option<Refused> {
        let max = [MAX_OTHER_LINES, MAX_LISTED_LINES][usize::from(is_listed)];
        let mut source = Some(source);
        if !self.groups.contains_key(&source) {
            let same = self.groups.iter();
            let same = same.filter(|(a, g)| a.is_some() && g.is_listed == is_listed);
            if same.count() >= max {
                source = None;
            }
        }
        let Some(group) = self.groups.get_mut(&source) else {
            let group = Group {
                is_listed,
                last_line: now,
                waiting: None,
            };
            self.groups.insert(source, group);
            let count = 1;
            return Some(Refused { source, why, count });
        };
        let waiting = group.waiting.get_or_insert(Refused {
            source,
            why: why.clone(),
            count: 0,
        });
        waiting.count += 1;
        // The owner needs the fingerprint to accept a new key.
        if !waiting.why.is_unknown_certificate() {
            waiting.why = why;
        }
        None
    }

    /// The lines that have waited long enough.
    pub fn due(&mut self, now: Instant) -> Vec<Refused> {
        let mut due = Vec::new();
        self.groups.retain(|_, group| {
            if now.saturating_duration_since(group.last_line) < LOG_TIME {
                return true;
            }
            group.last_line = now;
            let line = group.waiting.take();
            let is_active = line.is_some();
            due.extend(line);
            is_active
        });
        due
    }

    /// Everything that waits, before the end.
    pub fn rest(&mut self) -> Vec<Refused> {
        let groups = std::mem::take(&mut self.groups);
        groups.into_values().filter_map(|g| g.waiting).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::super::session::End;
    use super::super::tls::Problem;
    use super::*;
    use crate::values::Fingerprint;

    fn ip(n: u32) -> IpAddr {
        std::net::Ipv4Addr::from(0x0A00_0000 + n).into()
    }

    fn secs(n: u64) -> Duration {
        Duration::from_secs(n)
    }

    #[test]
    fn one_address_has_two_places_and_all_have_eight() {
        let (gate, now) = (Arc::new(Gate::default()), Instant::now());
        let mut places = Vec::new();
        for n in 0..4 {
            places.push(gate.admit(ip(n), now).ok().unwrap());
            places.push(gate.admit(ip(n), now).ok().unwrap());
            let third = gate.admit(ip(n), now).err();
            assert_eq!(third, Some(Refusal::TooManyPending));
        }
        assert_eq!(gate.admit(ip(9), now).err(), Some(Refusal::TooManyPending));
        places.pop();
        assert!(gate.admit(ip(9), now).is_ok());
    }

    #[test]
    fn a_place_is_free_again_after_a_panic() {
        let (gate, now) = (Arc::new(Gate::default()), Instant::now());
        for _ in 0..MAX_PENDING + 1 {
            let place = gate.admit(ip(1), now).ok().unwrap();
            let end = std::panic::AssertUnwindSafe(move || {
                let _place = place;
                // No message on standard error, as `panic!` has.
                std::panic::resume_unwind(Box::new(()));
            });
            assert!(std::panic::catch_unwind(end).is_err());
        }
    }

    #[test]
    fn an_address_has_twenty_connections_in_any_minute() {
        let (gate, start) = (Arc::new(Gate::default()), Instant::now());
        for n in 0..20 {
            assert!(gate.admit(ip(1), start + secs(n)).is_ok(), "{n}");
        }
        let again = |at| gate.admit(ip(1), start + secs(at)).err();
        // The refused ones do not count, so the wait does not grow.
        for at in [20, 30, 59] {
            assert_eq!(again(at), Some(Refusal::TooOften));
        }
        assert!(gate.admit(ip(2), start + secs(59)).is_ok());
        assert_eq!(again(60), None);
        assert_eq!(again(60), Some(Refusal::TooOften));
        assert_eq!(again(61), None);
    }

    #[test]
    fn the_addresses_that_are_counted_stay_within_their_limit() {
        let (gate, start) = (Arc::new(Gate::default()), Instant::now());
        for n in 0..3 * MAX_COUNTED as u32 {
            let now = start + Duration::from_millis(n.into());
            assert!(gate.admit(ip(n), now).is_ok());
            assert!(locked(&gate.0).addresses.len() <= MAX_COUNTED);
        }
        // All of them are quiet later, so they go first.
        assert!(gate.admit(ip(1_000_000), start + secs(90)).is_ok());
        assert_eq!(locked(&gate.0).addresses.len(), 1);
    }

    #[test]
    fn a_computer_has_sixteen_tests_a_minute() {
        let (gate, now) = (Gate::default(), Instant::now());
        let name = |s: &str| ComputerName::try_from(s.to_owned()).unwrap();
        for _ in 0..16 {
            assert!(gate.admit_test(&name("mac"), now));
        }
        assert!(!gate.admit_test(&name("mac"), now + secs(59)));
        assert!(gate.admit_test(&name("nas"), now));
        assert!(gate.admit_test(&name("mac"), now + secs(60)));
        gate.keep_tests(|n| *n == name("nas"));
        assert_eq!(locked(&gate.0).tests.len(), 1);
    }

    fn line(source: Option<IpAddr>, why: Refusal, count: u64) -> Refused {
        Refused { source, why, count }
    }

    #[test]
    fn an_address_has_one_line_a_minute() {
        let (mut log, now) = (Refusals::default(), Instant::now());
        let why = || Refusal::TooOften;
        let first = log.add(ip(1), true, why(), now);
        assert_eq!(first, Some(line(Some(ip(1)), why(), 1)));
        for n in 0..1000 {
            let more = log.add(ip(1), true, why(), now + Duration::from_millis(n));
            assert_eq!(more, None);
        }
        assert_eq!(log.due(now + secs(59)), []);
        assert_eq!(log.due(now + secs(60)), [line(Some(ip(1)), why(), 1000)]);
        // The next minute starts with that line.
        assert_eq!(log.add(ip(1), true, why(), now + secs(61)), None);
        assert_eq!(log.due(now + secs(119)), []);
        assert_eq!(log.due(now + secs(120)).len(), 1);
        // A quiet minute, and the address is forgotten.
        assert_eq!(log.due(now + secs(180)), []);
        assert!(log.groups.is_empty());
    }

    #[test]
    fn a_line_keeps_the_fingerprint_of_an_unknown_certificate() {
        let (mut log, now) = (Refusals::default(), Instant::now());
        let unknown = || {
            let problem = Problem::UnknownCertificate(Fingerprint::of(b"x"));
            Refusal::Login(None, End::Tls(problem))
        };
        assert!(log.add(ip(1), true, Refusal::TooOften, now).is_some());
        for why in [Refusal::TooOften, unknown(), Refusal::TooOften] {
            assert_eq!(log.add(ip(1), true, why, now), None);
        }
        assert_eq!(log.rest(), [line(Some(ip(1)), unknown(), 3)]);
    }

    #[test]
    fn many_addresses_share_a_line_and_strangers_take_none_of_the_listed_ones() {
        let (mut log, now) = (Refusals::default(), Instant::now());
        let why = || Refusal::Unlisted;
        let mut lines = 0;
        for n in 0..10_000 {
            lines += usize::from(log.add(ip(n), false, why(), now).is_some());
        }
        assert_eq!(lines, MAX_OTHER_LINES + 1);
        assert_eq!(log.groups.len(), MAX_OTHER_LINES + 1);
        let listed = log.add(ip(20_000), true, Refusal::TooOften, now);
        assert_eq!(listed.unwrap().source, Some(ip(20_000)));
        let rest = 10_000 - MAX_OTHER_LINES as u64 - 1;
        assert_eq!(log.due(now + secs(60)), [line(None, why(), rest)]);
    }
}
