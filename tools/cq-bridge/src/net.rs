//! The network part: the connections between two computers
//! (`docs/BRIDGE.md`, sections 5 and 6). It listens, dials and keeps the
//! connections, and knows only the key, the addresses and the fingerprints
//! in force. It never sees the queue or a rule for a session (section 5.8):
//! `Queue` answers the requests that come, and gives those to send.
//!
//! `Network` is the whole of it for the rest of the program: `apply` says
//! what is in force, `wake` and `want` ask for a connection, `status` shows
//! what there is, and `Log` takes the lines for the log. The files and the commands are
//! not here.
//!
//! Each connection has a thread of its own, and so has each remote computer
//! that can be dialled. One more thread, the keeper, listens and starts the
//! others. Nothing that comes from a peer can end a thread for good: after a
//! panic, its place and its connection are free again, and the keeper goes
//! on. No lock is held while a thread reads, writes or logs.

pub mod access;
mod dial;
#[cfg(test)]
pub mod fixtures;
mod limits;
mod listen;
mod poll;
pub mod session;
mod socket;
#[cfg(test)]
mod tests {
    mod asking;
    mod dialling;
    mod listening;
    mod live;
    mod login;
    mod requests;
    pub mod setup;
}
pub mod tls;

use std::any::Any;
use std::collections::BTreeMap;
use std::fmt;
use std::io;
use std::net::{IpAddr, SocketAddr};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use cq::bridge::receipt::Receipt;
use cq::bridge::values::{ComputerName, Time};
use cq::timefmt;

use crate::values::{Address, Fingerprint};
use crate::wire::{CloseReason, Frame, Hello, PROTOCOL, Purpose};
use access::Access;
use limits::{Gate, Refusals, Refused};
use session::{End, Session};
use socket::Ending;
use tls::{Identity, Problem};

/// Every wait of the network part. The tests use shorter ones.
#[derive(Debug, Clone)]
pub struct Times {
    /// From accepting a connection to the answered `hello`.
    pub login: Duration,
    /// The life of a test connection.
    pub test: Duration,
    /// To connect to one address.
    pub connect: Duration,
    /// For TLS and the `hello` of the listener, after that.
    pub answer: Duration,
    /// To read a frame from its first byte, and to write one.
    pub frame: Duration,
    /// For the answer to a request.
    pub receipt: Duration,
    /// Between two pings.
    pub ping: Duration,
    pub pong: Duration,
    pub idle: Duration,
    /// After one failure, two, and so on. The last one repeats.
    pub after_failure: [Duration; 4],
    /// With something new to send.
    pub after_failure_new: Duration,
    /// After `removed`, `address` or `protocol`.
    pub after_refusal: Duration,
    /// Until an address that could not be used is tried again.
    pub bind: Duration,
    /// Between two looks at the listeners when nothing comes.
    pub poll: Duration,
    /// How long a connection waits for the network before it looks whether
    /// this side or the other one wants it to end.
    pub look: Duration,
    /// For the last words on a connection.
    pub close: Duration,
    /// For all connections to close, when the program stops.
    pub stop: Duration,
}

impl Default for Times {
    /// The values of `docs/BRIDGE.md`, section 14.
    fn default() -> Self {
        let secs = Duration::from_secs;
        Self {
            login: secs(10),
            test: secs(10),
            connect: secs(5),
            answer: secs(10),
            frame: crate::wire::stream::FRAME_TIME,
            receipt: secs(30),
            ping: secs(30),
            pong: secs(10),
            idle: secs(300),
            after_failure: [secs(5), secs(15), secs(60), secs(300)],
            after_failure_new: secs(5),
            after_refusal: secs(300),
            bind: secs(10),
            poll: Duration::from_millis(100),
            look: Duration::from_millis(250),
            close: secs(1),
            stop: secs(3),
        }
    }
}

/// Where the lines for the log go. A call must not wait for the network part,
/// but it may come from any of its threads.
pub trait Log: Send + Sync + 'static {
    fn log(&self, event: &Event);
}

/// The queue part of the program, which answers the requests and has those to
/// send. Any thread of a connection may call it, and no lock of the network
/// part is held then. It may wait for a file lock, but never for the network.
pub trait Queue: Send + Sync + 'static {
    /// The lock of this computer, until the value is dropped. Under it a
    /// connection becomes the live one, so no step for an older one is half
    /// done then (section 5.4). It waits until this time at the latest, and
    /// then gives `slow`.
    fn lock(&self, computer: &ComputerName, until: Instant) -> Result<Box<dyn Any>, End>;

    /// The answer, once it is true also after a power cut. Else the
    /// connection ends. The caller holds no lock.
    fn answer(&self, request: &Request) -> Result<Receipt, End>;

    /// The next request for the computer `to`, on a connection that this side
    /// has dialled, once it is safe to send it. `None` when nothing is ready.
    /// `check_live` is the live check, for when the locks are held. A queue
    /// that only answers has none.
    fn next(
        &self,
        _to: &Caller,
        _check_live: &dyn Fn() -> Result<(), End>,
    ) -> Result<Option<Frame>, End> {
        Ok(None)
    }

    /// The answer of `to` to `request`, which came from `next`.
    fn take_receipt(&self, _to: &Caller, _request: &Frame, _receipt: &Receipt) -> Result<(), End> {
        Ok(())
    }
}

impl<T: Queue> Queue for Arc<T> {
    fn lock(&self, computer: &ComputerName, until: Instant) -> Result<Box<dyn Any>, End> {
        (**self).lock(computer, until)
    }

    fn answer(&self, request: &Request) -> Result<Receipt, End> {
        (**self).answer(request)
    }

    fn next(
        &self,
        to: &Caller,
        check_live: &dyn Fn() -> Result<(), End>,
    ) -> Result<Option<Frame>, End> {
        (**self).next(to, check_live)
    }

    fn take_receipt(&self, to: &Caller, request: &Frame, receipt: &Receipt) -> Result<(), End> {
        (**self).take_receipt(to, request, receipt)
    }
}

/// A frame that asks for a receipt, from a computer that has logged in.
pub struct Request<'a> {
    pub caller: &'a Caller,
    /// Its names and its text are not checked.
    pub frame: &'a Frame,
    /// Its size, with the header.
    pub bytes: usize,
    /// The live check. An error is the end of the connection.
    pub check_live: &'a dyn Fn() -> Result<(), End>,
}

/// The other side of a connection, as the login has proved it.
#[derive(Debug, Clone)]
pub struct Caller {
    pub computer: ComputerName,
    pub fingerprint: Fingerprint,
    pub address: SocketAddr,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Direction {
    /// The other side has dialled.
    In,
    Out,
}

impl fmt::Display for Direction {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Direction::In => "in",
            Direction::Out => "out",
        })
    }
}

/// One thing for the log. Its text is one line, and has nothing of the other
/// side but addresses, fingerprints and a checked version.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    Listening(SocketAddr),
    /// The bridge tries again. One event until the problem is another one.
    NotListening {
        address: Address,
        port: u16,
        problem: String,
    },
    Refused(Refused),
    Opened {
        about: About,
        program: String,
    },
    Ended {
        about: About,
        end: End,
    },
    /// Not again while the same address fails in the same way.
    NotDialled {
        computer: ComputerName,
        address: Option<Address>,
        failure: Failure,
    },
    /// A mistake in this program. What it did was given up, and the rest
    /// goes on.
    Panicked(&'static str),
    /// The system gave no thread for it. The bridge tries again.
    NoThread(&'static str),
}

/// Which connection an event is about.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct About {
    pub direction: Direction,
    pub computer: ComputerName,
    pub purpose: Purpose,
    /// Of the other side.
    pub address: IpAddr,
}

impl fmt::Display for About {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "computer={} address={}", self.computer, self.address)?;
        match self.purpose {
            Purpose::Queue => Ok(()),
            Purpose::Test => f.write_str(" test"),
        }
    }
}

impl fmt::Display for Event {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Event::Listening(at) => write!(f, "listen open address={} port={}", at.ip(), at.port()),
            Event::NotListening {
                address,
                port,
                problem,
            } => write!(
                f,
                "listen failed address={address} port={port} problem={problem:?}"
            ),
            Event::Refused(Refused { source, why, count }) => {
                match source {
                    Some(source) => write!(f, "in connect refused address={source}")?,
                    None => f.write_str("in connect refused address=others")?,
                }
                write!(f, " {why} count={count}")
            }
            Event::Opened { about, program } => {
                write!(
                    f,
                    "{} connect open {about} version={program:?}",
                    about.direction
                )
            }
            Event::Ended { about, end } => {
                write!(f, "{} connect closed {about} {end}", about.direction)
            }
            Event::NotDialled {
                computer,
                address,
                failure,
            } => {
                write!(f, "out connect failed computer={computer}")?;
                if let Some(address) = address {
                    write!(f, " address={address}")?;
                }
                write!(f, " {failure}")
            }
            Event::Panicked(part) => write!(f, "internal error part={part}"),
            Event::NoThread(part) => write!(f, "no thread part={part}"),
        }
    }
}

/// Why the listener did not let a connection in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Refusal {
    /// The address is in no rule. Nothing was read.
    Unlisted,
    TooManyPending,
    TooOften,
    NoThread,
    /// The login failed, of this computer when that is proved.
    Login(Option<ComputerName>, End),
}

impl Refusal {
    fn is_unknown_certificate(&self) -> bool {
        matches!(
            self,
            Refusal::Login(_, End::Tls(Problem::UnknownCertificate(_)))
        )
    }
}

impl fmt::Display for Refusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Refusal::Unlisted => f.write_str("code=unlisted"),
            Refusal::TooManyPending => f.write_str("code=too-many-pending"),
            Refusal::TooOften => f.write_str("code=too-often"),
            Refusal::NoThread => f.write_str("code=no-thread"),
            Refusal::Login(None, end) => end.fmt(f),
            Refusal::Login(Some(computer), end) => write!(f, "computer={computer} {end}"),
        }
    }
}

/// Why an address could not be dialled.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Failure {
    /// No own address of this family is in the rules, or it is not there now.
    NoOwnAddress,
    /// No TCP connection.
    Connect(io::ErrorKind),
    /// It ended before the `hello` of the listener.
    Login(End),
}

impl fmt::Display for Failure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Failure::NoOwnAddress => f.write_str("code=no-own-address"),
            Failure::Connect(kind) => write!(f, "code=connect problem=\"{kind}\""),
            Failure::Login(end) => end.fmt(f),
        }
    }
}

/// What a test connection of `doctor` has shown.
#[derive(Debug)]
pub struct Tested {
    /// The group of the handshake, when that is done on this side. Then the
    /// other side has proved one of the keys that are wanted.
    pub group: Option<String>,
    /// With what its `hello` says, when there was one.
    pub result: Result<Greeting, Failure>,
}

/// Dial `address` once and close the connection (section 13). It does not
/// take the place of another connection on the other side.
pub fn test_call(
    own: &[Address],
    identity: &Identity,
    address: &Address,
    port: u16,
    fingerprints: &[Fingerprint],
) -> Tested {
    let target = dial::Target {
        address,
        port,
        fingerprints,
    };
    dial::test(own, identity, &target, &Times::default())
}

/// Bind this address and port as the bridge does, and give them back at once.
/// It does not listen.
pub fn test_bind(address: &Address, port: u16) -> io::Result<()> {
    listen::bind(address, port).map(drop)
}

/// What there is now, for `state.json` and `status` (section 15.2).
#[derive(Debug, Clone, Default)]
pub struct Status {
    pub listening: Vec<Listening>,
    pub computers: BTreeMap<ComputerName, Contacts>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Listening {
    pub address: Address,
    pub port: u16,
    /// With the real port, when it listens. Else the last error.
    pub state: Result<SocketAddr, String>,
}

/// The connections with one remote computer.
#[derive(Debug, Clone, Default)]
pub struct Contacts {
    /// An open connection that the other side has dialled.
    pub has_incoming: bool,
    pub has_outgoing: bool,
    /// The last frame of an open connection, without the test connections.
    pub last_contact: Option<Time>,
    /// What the other side said in its last `hello`.
    pub last_hello: Option<Greeting>,
    pub last_dial: Option<Dialled>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Greeting {
    /// The version of its `cq-bridge`, safe to show.
    pub program: String,
    /// How far its clock is ahead of ours, in seconds.
    pub clock_ahead: i64,
    /// The key exchange group and the protocol name of that connection.
    pub group: String,
    pub alpn: String,
}

impl Greeting {
    fn of(hello: &Hello, session: &Session) -> Self {
        let (theirs, ours) = (hello.time.get(), timefmt::now());
        Self {
            program: safe(&hello.program),
            clock_ahead: theirs.as_second().saturating_sub(ours.as_second()),
            group: tls::group_name(session.tls()),
            alpn: tls::protocol_name(session.tls()),
        }
    }
}

/// The version of the other side is for display only, and the reader of
/// frames still lets characters through that a terminal hides or turns round.
fn safe(text: &str) -> String {
    let safe = |c: char| match c {
        ' '..='~' if c != '"' && c != '\\' => c,
        _ => '?',
    };
    text.chars().map(safe).collect()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Dialled {
    pub at: Time,
    /// The last address that was tried.
    pub address: Option<Address>,
    /// `None` when the connection was open.
    pub failure: Option<Failure>,
}

/// An open connection, as the rules see it.
#[derive(Debug, Clone)]
struct Link {
    about: About,
    fingerprint: Fingerprint,
    own: SocketAddr,
    other: SocketAddr,
    /// The key that this side has shown.
    identity: Arc<Identity>,
}

/// One remote computer in force.
#[derive(Default)]
struct Computer {
    contacts: Contacts,
    /// The live connections, by number.
    incoming: Option<u64>,
    outgoing: Option<u64>,
    /// Something waits to be sent. An open connection takes it back when it
    /// asks for that.
    is_wanted: bool,
    /// And it came after the last attempt.
    is_new: bool,
    /// The thread that dials. Another number ends an older one.
    dialler: Option<u64>,
    /// Another number when something changes that can make dialling work.
    change: u64,
}

/// A connection that a dialler is trying to get.
struct Attempt {
    computer: ComputerName,
    /// The number of its thread.
    dialler: u64,
}

#[derive(Default)]
struct State {
    /// `None` when `bridge.toml` cannot be used, and nothing is in force.
    access: Option<Arc<Access>>,
    identity: Option<Arc<Identity>>,
    is_stopping: bool,
    last_number: u64,
    /// Every connection with a thread, also before the login.
    endings: BTreeMap<u64, Ending>,
    /// Those of them that are dialled and not open yet.
    attempts: BTreeMap<u64, Attempt>,
    /// The open ones.
    links: BTreeMap<u64, Link>,
    computers: BTreeMap<ComputerName, Computer>,
    listening: Vec<Listening>,
    threads: usize,
}

impl State {
    fn number(&mut self) -> u64 {
        self.last_number += 1;
        self.last_number
    }

    /// Why this connection cannot be open with what is in force now.
    fn refuses(&self, link: &Link) -> Option<CloseReason> {
        if self.is_stopping {
            return Some(CloseReason::Stopping);
        }
        let Some(access) = &self.access else {
            return Some(CloseReason::Rules);
        };
        let Some(peer) = access
            .computers
            .get(&link.about.computer)
            .filter(|p| p.fingerprints.contains(&link.fingerprint))
        else {
            return Some(CloseReason::Removed);
        };
        let is_listed = match link.about.direction {
            Direction::In => peer.may_come_from(link.other),
            Direction::Out => peer.may_be_at(link.other),
        };
        if !is_listed {
            // Without its interface the connection is lost. Nothing was
            // dropped, so nobody has to wait long.
            let is_gone = peer.addresses.iter().any(|a| a.is_gone_from(link.other));
            return Some(if is_gone {
                CloseReason::Stopping
            } else {
                CloseReason::Address
            });
        }
        // Our own address or key has changed: the other side can connect
        // again, and need not wait.
        let same_key = |own: &Arc<Identity>| own.fingerprint == link.identity.fingerprint;
        let is_ours = access.own.iter().any(|a| a.is_of(link.own))
            && self.identity.as_ref().is_some_and(same_key);
        (!is_ours).then_some(CloseReason::Stopping)
    }

    /// The live check of section 5.4: why connection `number` may do nothing
    /// more.
    fn not_live(&self, number: u64) -> Option<CloseReason> {
        let ending = self.endings.get(&number).and_then(Ending::reason);
        if ending.is_some() {
            return ending;
        }
        let Some(link) = self.links.get(&number) else {
            return Some(CloseReason::Replaced);
        };
        let computer = self.computers.get(&link.about.computer);
        let is_live = link.about.purpose == Purpose::Test
            || computer.is_some_and(|c| c.live(link.about.direction) == Some(number));
        self.refuses(link)
            .or((!is_live).then_some(CloseReason::Replaced))
    }

    /// The access, the key or a computer was changed, with the number
    /// `change`. End each connection that began with something else, as far
    /// as that can be known before its login.
    fn end_what_changed(&mut self, change: u64, is_key_new: bool) {
        for (number, link) in &self.links {
            let Some(reason) = self.refuses(link) else {
                continue;
            };
            if let Some(ending) = self.endings.get(number) {
                ending.end(reason);
            }
            // The other side has nothing to change, so the connection is
            // opened again (section 4.4).
            if reason == CloseReason::Stopping
                && link.about.direction == Direction::Out
                && let Some(computer) = self.computers.get_mut(&link.about.computer)
            {
                computer.is_wanted = true;
            }
        }
        let rules = self.access.is_none().then_some(CloseReason::Rules);
        for (number, attempt) in &self.attempts {
            let computer = self.computers.get(&attempt.computer);
            if computer.is_some_and(|c| c.change == change)
                && let Some(ending) = self.endings.get(number)
            {
                let in_force = self.access.as_ref().map(|a| &a.computers);
                let is_removed = in_force.is_some_and(|c| !c.contains_key(&attempt.computer));
                let removed = is_removed.then_some(CloseReason::Removed);
                ending.end(rules.or(removed).unwrap_or(CloseReason::Stopping));
            }
        }
        // And the logins on this side. A change of a computer is looked at
        // when they open.
        let new_key = is_key_new.then_some(CloseReason::Stopping);
        if let Some(reason) = rules.or(new_key) {
            self.end_all(reason);
        }
    }

    fn end_all(&self, reason: CloseReason) {
        self.endings.values().for_each(|e| e.end(reason));
    }
}

impl Computer {
    fn live(&self, direction: Direction) -> Option<u64> {
        match direction {
            Direction::In => self.incoming,
            Direction::Out => self.outgoing,
        }
    }

    fn live_mut(&mut self, direction: Direction) -> &mut Option<u64> {
        match direction {
            Direction::In => &mut self.incoming,
            Direction::Out => &mut self.outgoing,
        }
    }
}

/// What all threads of the network part share.
struct Shared {
    times: Times,
    log: Box<dyn Log>,
    queue: Box<dyn Queue>,
    gate: Arc<Gate>,
    refusals: Mutex<Refusals>,
    state: Mutex<State>,
    /// Something in the state has changed.
    changed: Condvar,
}

/// A panic of one thread leaves nothing half done that the next one could
/// not use, so it does not lock the others out.
fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Shared {
    fn state(&self) -> MutexGuard<'_, State> {
        locked(&self.state)
    }

    /// Wait for a change, for `time` at most. It can also end early.
    fn wait<'a>(&self, state: MutexGuard<'a, State>, time: Duration) -> MutexGuard<'a, State> {
        let waited = self.changed.wait_timeout(state, time);
        waited.unwrap_or_else(PoisonError::into_inner).0
    }

    fn log(&self, event: Event) {
        self.log.log(&event);
    }

    /// A panic was caught. This must not end the thread either, so a second
    /// one, in the log, is caught too.
    fn panicked(&self, part: &'static str) {
        let _ = catch_unwind(AssertUnwindSafe(|| self.log(Event::Panicked(part))));
    }

    /// A connection was refused before it was open.
    fn refused(&self, source: IpAddr, is_listed: bool, why: Refusal) {
        let now = Instant::now();
        let line = locked(&self.refusals).add(source, is_listed, why, now);
        if let Some(line) = line {
            self.log(Event::Refused(line));
        }
    }

    /// Run `work` in a thread of its own. Without one, `work` is dropped with
    /// all that it holds.
    fn spawn(
        self: &Arc<Self>,
        part: &'static str,
        work: impl FnOnce(&Arc<Shared>) + Send + 'static,
    ) -> io::Result<()> {
        self.state().threads += 1;
        let running = Running(self.clone());
        let run = move || {
            let shared = &running.0;
            if catch_unwind(AssertUnwindSafe(|| work(shared))).is_err() {
                shared.panicked(part);
            }
        };
        let builder = thread::Builder::new().name(format!("net {part}"));
        builder.spawn(run).map(drop)
    }

    /// A number for a login that was accepted with the key `identity`, and how
    /// others end it. It ends at once when `end_what_changed` came before it.
    fn register_login(self: &Arc<Self>, identity: &Identity) -> Registered {
        let mut state = self.state();
        let me = self.register_in(&mut state);
        let key = state.identity.as_ref().map(|i| i.fingerprint);
        if state.access.is_none() {
            me.ending.end(CloseReason::Rules);
        } else if key != Some(identity.fingerprint) {
            me.ending.end(CloseReason::Stopping);
        }
        me
    }

    /// The same for a connection that is dialled, when what is in force is still what
    /// it was at `change`. The next change ends it.
    fn register_attempt(self: &Arc<Self>, attempt: Attempt, change: u64) -> Option<Registered> {
        let mut state = self.state();
        let computer = state.computers.get(&attempt.computer)?;
        if state.is_stopping || computer.change != change {
            return None;
        }
        let me = self.register_in(&mut state);
        state.attempts.insert(me.number, attempt);
        Some(me)
    }

    fn register_in(self: &Arc<Self>, state: &mut State) -> Registered {
        let (number, ending) = (state.number(), Ending::default());
        if state.is_stopping {
            ending.end(CloseReason::Stopping);
        }
        state.endings.insert(number, ending.clone());
        Registered {
            shared: self.clone(),
            number,
            ending,
        }
    }

    /// Make a connection the live one, when the rules still allow it. Gives
    /// the one before it, which ends when that is dropped.
    fn open(&self, number: u64, link: Link, greeting: Greeting) -> Result<Before, CloseReason> {
        let mut state = self.state();
        if let Some(reason) = state.endings.get(&number).and_then(Ending::reason) {
            return Err(reason);
        }
        if let Some(reason) = state.refuses(&link) {
            return Err(reason);
        }
        let (direction, purpose) = (link.about.direction, link.about.purpose);
        let name = link.about.computer.clone();
        if direction == Direction::Out {
            // Another thread can have the computer now.
            let attempt = state.attempts.remove(&number).map(|a| a.dialler);
            let dialler = state.computers.get(&name).and_then(|c| c.dialler);
            if attempt.is_none() || attempt != dialler {
                return Err(CloseReason::Replaced);
            }
        }
        let computer = state.computers.entry(name).or_default();
        computer.contacts.last_hello = Some(greeting);
        let mut before = None;
        if purpose == Purpose::Queue {
            computer.contacts.last_contact = Some(timefmt::now().into());
            before = computer.live_mut(direction).replace(number);
        }
        if direction == Direction::Out {
            computer.is_wanted = false;
        }
        state.links.insert(number, link);
        Ok(Before(before.and_then(|n| state.endings.get(&n).cloned())))
    }

    /// Before each step of an open connection. With `contact`, a frame has
    /// arrived.
    fn check_live(&self, number: u64, contact: bool) -> Result<(), End> {
        let mut state = self.state();
        if let Some(reason) = state.not_live(number) {
            return Err(End::Ours(reason));
        }
        let State {
            links, computers, ..
        } = &mut *state;
        if contact
            && let Some(about) = links.get(&number).map(|l| &l.about)
            && about.purpose == Purpose::Queue
            && let Some(computer) = computers.get_mut(&about.computer)
        {
            computer.contacts.last_contact = Some(timefmt::now().into());
        }
        Ok(())
    }

    /// Something waits for the computer of this open connection, and did not
    /// at the last call.
    fn take_wanted(&self, number: u64) -> bool {
        let mut state = self.state();
        let State {
            links, computers, ..
        } = &mut *state;
        let computer = links
            .get(&number)
            .and_then(|link| computers.get_mut(&link.about.computer));
        computer.is_some_and(|c| std::mem::take(&mut c.is_wanted))
    }
}

/// Counts a thread for as long as it runs.
struct Running(Arc<Shared>);

impl Drop for Running {
    fn drop(&mut self) {
        self.0.state().threads -= 1;
        self.0.changed.notify_all();
    }
}

/// A connection that others can end. It is forgotten when this is dropped,
/// also after a panic.
struct Registered {
    shared: Arc<Shared>,
    number: u64,
    ending: Ending,
}

impl Drop for Registered {
    fn drop(&mut self) {
        let mut state = self.shared.state();
        state.endings.remove(&self.number);
        state.attempts.remove(&self.number);
        if let Some(link) = state.links.remove(&self.number)
            && let Some(computer) = state.computers.get_mut(&link.about.computer)
        {
            let live = computer.live_mut(link.about.direction);
            live.take_if(|n| *n == self.number);
        }
    }
}

/// The connection that a new one has replaced. It ends when this is dropped,
/// so that no way out of the login can forget it.
struct Before(Option<Ending>);

impl Drop for Before {
    fn drop(&mut self) {
        if let Some(ending) = &self.0 {
            ending.end(CloseReason::Replaced);
        }
    }
}

/// Our own `hello`.
fn hello(purpose: Purpose) -> Hello {
    Hello {
        protocol: PROTOCOL,
        program: env!("CARGO_PKG_VERSION").to_owned(),
        purpose,
        time: timefmt::now().into(),
    }
}

/// The running network part. It stops when this is dropped.
pub struct Network(Arc<Shared>);

impl Network {
    /// It does nothing before the first `apply`.
    pub fn start(log: impl Log, queue: impl Queue, times: Times) -> io::Result<Self> {
        let shared = Arc::new(Shared {
            times,
            log: Box::new(log),
            queue: Box::new(queue),
            gate: Arc::default(),
            refusals: Mutex::default(),
            state: Mutex::default(),
            changed: Condvar::new(),
        });
        shared.spawn("keeper", listen::keep)?;
        Ok(Self(shared))
    }

    /// From now on, this is in force: the listeners and the connections that
    /// do not fit to it end, and none of them does another step. `access` is
    /// `None` when `bridge.toml` cannot be used. Without an `identity`,
    /// nothing listens or dials. Give the same one again while the key file
    /// has not changed: it is made once for each key. A connection that this
    /// side has dialled is opened again when only its own address or key has
    /// dropped out.
    pub fn apply(&self, access: Option<Access>, identity: Option<Arc<Identity>>) {
        let mut guard = self.0.state();
        let state = &mut *guard;
        let change = state.number();
        let now = access.map(Arc::new);
        let before = std::mem::replace(&mut state.access, now.clone());
        let key = |own: &Option<Arc<Identity>>| own.as_ref().map(|i| i.fingerprint);
        let is_key_new = key(&state.identity) != key(&identity);
        state.identity = identity;
        fn own(access: &Option<Arc<Access>>) -> Option<&[Address]> {
            access.as_ref().map(|a| &*a.own)
        }
        let is_ours_new = is_key_new || own(&before) != own(&now);
        if let Some(now) = &now {
            for name in now.computers.keys() {
                state.computers.entry(name.clone()).or_default();
            }
        }
        for (name, computer) in &mut state.computers {
            let peer = |access: &Option<Arc<Access>>| access.as_ref()?.computers.get(name).cloned();
            if is_ours_new || peer(&before) != peer(&now) {
                computer.change = change;
            }
        }
        state.end_what_changed(change, is_key_new);
        // Without rules, what is known of the computers stays for the state.
        if let Some(now) = &now {
            state.computers.retain(|n, _| now.computers.contains_key(n));
        }
        drop(guard);
        if let Some(now) = now {
            self.0.gate.keep_tests(|n| now.computers.contains_key(n));
        }
        self.0.changed.notify_all();
    }

    /// Something new waits for this computer. There must be a connection to
    /// it, and the bridge tries until it has one, with the waits of section
    /// 5.4. One that is open asks the queue for it.
    pub fn wake(&self, computer: &ComputerName) {
        self.ask_for(computer, true);
    }

    /// The same for something that has waited before, so it makes no wait
    /// shorter.
    pub fn want(&self, computer: &ComputerName) {
        self.ask_for(computer, false);
    }

    fn ask_for(&self, computer: &ComputerName, is_new: bool) {
        let mut state = self.0.state();
        let Some(computer) = state.computers.get_mut(computer) else {
            return;
        };
        if computer.is_wanted && !is_new {
            return;
        }
        computer.is_wanted = true;
        computer.is_new |= is_new;
        drop(state);
        self.0.changed.notify_all();
    }

    pub fn status(&self) -> Status {
        let state = self.0.state();
        let computers = state.computers.iter().map(|(name, computer)| {
            let contacts = Contacts {
                has_incoming: computer.incoming.is_some(),
                has_outgoing: computer.outgoing.is_some(),
                ..computer.contacts.clone()
            };
            (name.clone(), contacts)
        });
        Status {
            listening: state.listening.clone(),
            computers: computers.collect(),
        }
    }

    /// End everything, with `stopping` on each connection. It waits for the
    /// threads, for `Times::stop` at most: one can still be dialling.
    pub fn stop(&self) {
        let until = Instant::now() + self.0.times.stop;
        let mut state = self.0.state();
        state.is_stopping = true;
        state.end_all(CloseReason::Stopping);
        self.0.changed.notify_all();
        while state.threads > 0 {
            let left = until.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return;
            }
            state = self.0.wait(state, left);
        }
        drop(state);
        let rest = locked(&self.0.refusals).rest();
        for line in rest {
            self.0.log(Event::Refused(line));
        }
    }
}

impl Drop for Network {
    fn drop(&mut self) {
        // After a `stop`, there is nothing more to wait for.
        if !self.0.state().is_stopping {
            self.stop();
        }
    }
}
