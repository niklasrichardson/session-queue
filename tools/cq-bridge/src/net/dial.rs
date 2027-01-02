//! Dialling (`docs/BRIDGE.md`, section 5.4). Each remote computer has one
//! thread. It waits until something is to be sent, dials the addresses in
//! their order, sends what the queue part has, and keeps the connection for
//! more.

use std::io;
use std::net::{IpAddr, SocketAddr, TcpStream};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Arc;
use std::time::{Duration, Instant};

use cq::bridge::values::{ComputerName, TransferId};
use cq::timefmt;
use rustls::Connection;
use socket2::{Domain, Protocol, Socket as Plain, Type};

use super::access::{Access, Peer};
use super::limits::MAX_BYTES_BEFORE_LOGIN;
use super::session::{End, Session};
use super::socket::{Ending, Socket};
use super::tls::{self, Identity, Pins, Problem};
use super::{
    About, Attempt, Caller, Dialled, Direction, Event, Failure, Greeting, Link, Registered, Shared,
    Tested, Times, hello,
};
use crate::values::{Address, Fingerprint};
use crate::wire::{CloseReason, Frame, Hello, Kind, PROTOCOL, Purpose};

/// When the next attempt may start.
#[derive(Default)]
struct Waits {
    /// In a row.
    failures: usize,
    last: Option<Instant>,
    next: Option<Instant>,
    /// The other side has said that it does not want this computer.
    is_refused: bool,
    /// The last request of the last connection had no answer.
    is_unanswered: bool,
    /// Which one that was, if it is known.
    unanswered: Option<TransferId>,
}

impl Waits {
    /// When to start, with something new to send or not. `None`: now.
    fn due(&self, is_new: bool, times: &Times) -> Option<Instant> {
        match (self.last, self.next) {
            (Some(last), Some(next)) if is_new && !self.is_refused => {
                Some(next.min(last + times.after_failure_new))
            }
            (_, next) => next,
        }
    }

    /// A connection has ended. The next wait is short again, but not each
    /// time when its last request had no answer: one that always fails would
    /// come every 5 seconds, only because others are answered before it. So
    /// the one that failed before must have its answer first.
    fn opened(&mut self, requests: Requests) {
        let is_better = !self.is_unanswered || requests.has_answered_it;
        if !requests.is_unanswered || (requests.has_answer && is_better) {
            *self = Self::default();
        }
        self.is_unanswered = requests.is_unanswered;
        self.unanswered = requests.last.filter(|_| requests.is_unanswered);
    }

    /// `extra` is a random number up to 200: a part of 1000, added to the
    /// wait.
    fn failed(&mut self, is_refused: bool, extra: u32, now: Instant, times: &Times) {
        let wait = if is_refused {
            times.after_refusal
        } else {
            times.after_failure[self.failures.min(times.after_failure.len() - 1)]
        };
        self.failures += 1;
        self.is_refused = is_refused;
        self.last = Some(now);
        self.next = Some(now + wait + wait * extra / 1000);
    }
}

/// What one attempt needs, as it was in force when it began.
struct Job {
    access: Arc<Access>,
    identity: Arc<Identity>,
    peer: Peer,
    change: u64,
    /// The number of this thread.
    dialler: u64,
    /// The request that the last connection ended with.
    unanswered: Option<TransferId>,
}

/// How an attempt at all addresses ended.
enum Outcome {
    /// It had a connection, and how that ended.
    Opened {
        end: End,
        requests: Requests,
    },
    Failed {
        is_refused: bool,
    },
    /// The rules have changed on the way, or the program stops.
    Changed,
}

/// What became of the requests of a connection.
#[derive(Default)]
struct Requests {
    has_answer: bool,
    /// The one that had no answer on the connection before has it now.
    has_answered_it: bool,
    /// The last one had no answer.
    is_unanswered: bool,
    last: Option<TransferId>,
}

/// The work of the thread, until the rules do not have the computer any more.
pub fn keep_dialling(shared: &Arc<Shared>, computer: &ComputerName, number: u64) {
    let mut waits = Waits::default();
    let mut logged = Vec::new();
    let mut change = None;
    while let Some(job) = wait_for_job(shared, computer, number, &mut waits, &mut change) {
        let attempt = AssertUnwindSafe(|| dial_all(shared, computer, &job, &mut logged));
        let outcome = catch_unwind(attempt).unwrap_or_else(|_| {
            shared.panicked("dialler");
            Outcome::Failed { is_refused: false }
        });
        let is_refused = match outcome {
            Outcome::Changed => continue,
            Outcome::Failed { is_refused } => is_refused,
            Outcome::Opened { end, requests } => {
                waits.opened(requests);
                match end {
                    End::Ours(CloseReason::Idle) => continue,
                    end => is_refusal(&end),
                }
            }
        };
        let extra = job.identity.random_below(201);
        waits.failed(is_refused, extra, Instant::now(), &shared.times);
    }
}

/// A `close` after which the other side wants a longer wait. Also when this
/// side sent it: trying again would end in the same way.
fn is_refusal(end: &End) -> bool {
    matches!(
        end.reason(),
        Some(CloseReason::Removed | CloseReason::Address | CloseReason::Protocol)
    )
}

/// Wait until something is to be sent and the waits are over. `None`: this
/// thread is not needed any more.
fn wait_for_job(
    shared: &Shared,
    name: &ComputerName,
    number: u64,
    waits: &mut Waits,
    change: &mut Option<u64>,
) -> Option<Job> {
    /// It is woken by every change, so this is only for the unexpected.
    const LONG: Duration = Duration::from_secs(60);
    let mut state = shared.state();
    loop {
        if state.is_stopping {
            return None;
        }
        let in_force = state.access.clone().zip(state.identity.clone());
        let computer = state.computers.get_mut(name);
        let computer = computer.filter(|c| c.dialler == Some(number))?;
        // What failed before can work now.
        if change.replace(computer.change) != Some(computer.change) {
            *waits = Waits::default();
        }
        let mut wait = LONG;
        if let Some((access, identity)) = in_force
            && computer.is_wanted
        {
            let due = waits.due(computer.is_new, &shared.times);
            wait = due.map_or(Duration::ZERO, |at| {
                at.saturating_duration_since(Instant::now())
            });
            if wait.is_zero() {
                computer.is_new = false;
                let peer = access.computers.get(name)?.clone();
                return Some(Job {
                    access,
                    identity,
                    peer,
                    change: computer.change,
                    dialler: number,
                    unanswered: waits.unanswered.clone(),
                });
            }
        }
        state = shared.wait(state, wait.min(LONG));
    }
}

/// Try each address until one gives a connection, and keep that one until it
/// ends. `logged` has the failures that the log knows.
fn dial_all(
    shared: &Arc<Shared>,
    computer: &ComputerName,
    job: &Job,
    logged: &mut Vec<(Address, Failure)>,
) -> Outcome {
    let is_changed = || {
        let state = shared.state();
        let computer = state.computers.get(computer);
        state.is_stopping || computer.is_none_or(|c| c.change != job.change)
    };
    let attempt = || Attempt {
        computer: computer.clone(),
        dialler: job.dialler,
    };
    let note = |address: &Address, failure: Option<Failure>| {
        if let Some(computer) = shared.state().computers.get_mut(computer) {
            computer.contacts.last_dial = Some(Dialled {
                at: timefmt::now().into(),
                address: Some(address.clone()),
                failure,
            });
        }
    };
    let mut is_refused = false;
    logged.retain(|(a, _)| job.peer.addresses.contains(a));
    for address in &job.peer.addresses {
        let Some(me) = shared.register_attempt(attempt(), job.change) else {
            return Outcome::Changed;
        };
        let failure = match dial(shared, &me, computer, job, address) {
            Ok((session, about, other)) => {
                note(address, None);
                logged.clear();
                let (end, requests) =
                    keep_open(shared, &me, &other, session, job.unanswered.as_ref());
                shared.log(Event::Ended { about, end });
                return Outcome::Opened { end, requests };
            }
            Err(failure) => failure,
        };
        drop(me);
        if is_changed() {
            return Outcome::Changed;
        }
        note(address, Some(failure));
        is_refused |= matches!(&failure, Failure::Login(end) if is_refusal(end));
        let known = (address.clone(), failure);
        if !logged.contains(&known) {
            logged.retain(|(a, _)| a != address);
            logged.push(known);
            shared.log(Event::NotDialled {
                computer: computer.clone(),
                address: Some(address.clone()),
                failure,
            });
        }
    }
    Outcome::Failed { is_refused }
}

/// One attempt at one address, and the connection is open.
fn dial(
    shared: &Shared,
    me: &Registered,
    computer: &ComputerName,
    job: &Job,
    address: &Address,
) -> Result<(Session, About, Caller), Failure> {
    let target = Target {
        address,
        port: job.peer.port,
        fingerprints: &job.peer.fingerprints,
    };
    let (own, times) = (&job.access.own, &shared.times);
    let purpose = Purpose::Queue;
    let called = call(own, &job.identity, &target, purpose, &me.ending, times)?;
    let Called {
        session,
        greeting,
        own,
        other,
    } = called;
    let Some(fingerprint) = session.proved() else {
        let end = End::Ours(CloseReason::Removed);
        return Err(Failure::Login(session.close(end)));
    };
    let about = About {
        direction: Direction::Out,
        computer: computer.clone(),
        purpose,
        address: other.ip(),
    };
    let program = greeting.program.clone();
    let link = Link {
        about: about.clone(),
        fingerprint,
        own,
        other,
        identity: job.identity.clone(),
    };
    // Only until it is the live one.
    let until = Instant::now() + times.answer;
    let opened = shared.queue.lock(computer, until).and_then(|_lock| {
        let before = shared.open(me.number, link, greeting);
        before.map_err(End::Ours)
    });
    if let Err(end) = opened.map(drop) {
        return Err(Failure::Login(session.close(end)));
    }
    shared.log(Event::Opened {
        about: about.clone(),
        program,
    });
    let other = Caller {
        computer: computer.clone(),
        fingerprint,
        address: other,
    };
    Ok((session, about, other))
}

/// Which computer to call, and where.
pub struct Target<'a> {
    pub address: &'a Address,
    pub port: u16,
    /// The certificates that it may show.
    pub fingerprints: &'a [Fingerprint],
}

/// A connection that the other side has accepted.
pub struct Called {
    pub session: Session,
    pub greeting: Greeting,
    pub own: SocketAddr,
    pub other: SocketAddr,
}

/// Connect, do the handshake and the `hello`. Only the `hello` of the
/// listener shows that it has accepted our certificate (section 5.5).
pub fn call(
    own: &[Address],
    identity: &Identity,
    target: &Target,
    purpose: Purpose,
    ending: &Ending,
    times: &Times,
) -> Result<Called, Failure> {
    call_and_tell(own, identity, target, purpose, ending, times, &mut None)
}

/// `call` of `doctor`, which closes the connection at once.
pub fn test(own: &[Address], identity: &Identity, target: &Target, times: &Times) -> Tested {
    let mut group = None;
    let ending = Ending::default();
    let called = call_and_tell(
        own,
        identity,
        target,
        Purpose::Test,
        &ending,
        times,
        &mut group,
    );
    let result = called.map(|called| {
        called.session.close(End::Ours(CloseReason::Stopping));
        called.greeting
    });
    Tested { group, result }
}

/// `group` is set when the handshake is done on this side. Then the other
/// side has proved its key, and nobody knows yet whether it accepts ours.
fn call_and_tell(
    own: &[Address],
    identity: &Identity,
    target: &Target,
    purpose: Purpose,
    ending: &Ending,
    times: &Times,
    group: &mut Option<String>,
) -> Result<Called, Failure> {
    let connect = |e: io::Error| Failure::Connect(e.kind());
    let other = target.address.socket(target.port).map_err(connect)?;
    let source = source_for(other, own).ok_or(Failure::NoOwnAddress)?;
    let tcp = connect_from(source, other, times.connect)?;
    // Nothing is said to an address that is not wanted any more.
    if let Some(reason) = ending.reason() {
        return Err(Failure::Login(End::Ours(reason)));
    }
    let own = tcp.local_addr().map_err(connect)?;

    let until = Instant::now() + times.answer;
    let budget = MAX_BYTES_BEFORE_LOGIN;
    let socket = Socket::new(tcp, ending.clone(), until, times, budget).map_err(connect)?;
    let pins = Pins::new(target.fingerprints.to_vec());
    let connection = tls::dial(identity, pins.clone())
        .map_err(|e| Failure::Login(End::Tls(Problem::of(&e, &pins))))?;
    let connection = Connection::Client(connection);
    let mut session =
        Session::start(connection, socket, pins, times.close).map_err(Failure::Login)?;
    *group = Some(tls::group_name(session.tls()));
    let theirs = match greet(&mut session, purpose, until) {
        Ok(theirs) => theirs,
        Err(end) => return Err(Failure::Login(session.close(end))),
    };
    session.logged_in();
    Ok(Called {
        greeting: Greeting::of(&theirs, &session),
        session,
        own,
        other,
    })
}

fn greet(session: &mut Session, purpose: Purpose, until: Instant) -> Result<Hello, End> {
    let sent = session.send(&Frame::Hello(hello(purpose)), until);
    // A listener that has refused us says why, and then no write may work.
    let theirs = match session.next(&[Kind::Hello], until, CloseReason::Slow) {
        Ok(Frame::Hello(theirs)) => theirs,
        Ok(_) => return Err(End::Ours(CloseReason::BadOrder)),
        Err(end) => return Err(end),
    };
    sent?;
    if theirs.protocol != PROTOCOL {
        return Err(End::Ours(CloseReason::Protocol));
    }
    // It must repeat what it has understood.
    if theirs.purpose != purpose {
        return Err(End::Ours(CloseReason::BadFrame));
    }
    Ok(theirs)
}

/// Our own address for this connection: the one that the system would take,
/// if it is in the rules, or else the first one of the same family.
fn source_for(other: SocketAddr, own: &[Address]) -> Option<SocketAddr> {
    let same_family = |at: &SocketAddr| at.is_ipv4() == other.is_ipv4();
    let usable = || own.iter().filter_map(|a| a.socket(0).ok());
    let choice = choice_of_system(other).ok();
    usable()
        .find(|at| choice.is_some_and(|c| c == at.ip()) && same_family(at))
        .or_else(|| usable().find(same_family))
}

/// A UDP socket sends nothing when it connects. The system only chooses the
/// address that it would send from.
fn choice_of_system(other: SocketAddr) -> io::Result<IpAddr> {
    let domain = Domain::for_address(other);
    let socket = Plain::new(domain, Type::DGRAM, Some(Protocol::UDP))?;
    socket.connect(&other.into())?;
    let own = socket.local_addr()?.as_socket();
    own.map(|own| own.ip())
        .ok_or(io::ErrorKind::AddrNotAvailable.into())
}

fn connect_from(
    source: SocketAddr,
    other: SocketAddr,
    time: Duration,
) -> Result<TcpStream, Failure> {
    let connect = |e: io::Error| Failure::Connect(e.kind());
    let domain = Domain::for_address(other);
    let socket = Plain::new(domain, Type::STREAM, Some(Protocol::TCP)).map_err(connect)?;
    // An address that this computer does not have now.
    socket
        .bind(&source.into())
        .map_err(|_| Failure::NoOwnAddress)?;
    socket
        .connect_timeout(&other.into(), time)
        .map_err(connect)?;
    Ok(socket.into())
}

/// Send what the queue part has, one request after the other, and keep the
/// connection for more until one side ends it.
fn keep_open(
    shared: &Shared,
    me: &Registered,
    other: &Caller,
    mut session: Session,
    unanswered: Option<&TransferId>,
) -> (End, Requests) {
    let times = &shared.times;
    let opened = Instant::now();
    let mut next_ping = opened + times.ping;
    let mut idle_at = opened + times.idle;
    // Something can be ready that nobody has asked for.
    let mut is_wanted = true;
    let mut requests = Requests::default();
    let end = loop {
        if let Err(end) = shared.check_live(me.number, false) {
            break end;
        }
        let now = Instant::now();
        let result = if session.has_news() {
            // Nothing was asked, so only a `close` can come.
            session
                .next(&[], now + times.frame, CloseReason::Slow)
                .map(drop)
        } else if is_wanted || shared.take_wanted(me.number) {
            requests.is_unanswered = true;
            requests.last = None;
            let result = ask(shared, me, other, &mut session, &mut requests.last);
            result.map(|has_asked| {
                requests.is_unanswered = false;
                is_wanted = has_asked;
                if has_asked {
                    requests.has_answer = true;
                    requests.has_answered_it |= requests.last.as_ref() == unanswered;
                    let now = Instant::now();
                    (next_ping, idle_at) = (now + times.ping, now + times.idle);
                }
            })
        } else if now >= idle_at {
            break End::Ours(CloseReason::Idle);
        } else if now >= next_ping {
            next_ping = now + times.ping;
            ping(shared, me, &mut session)
        } else {
            let wait = next_ping.min(idle_at) - now;
            drop(shared.wait(shared.state(), wait.min(times.look)));
            Ok(())
        };
        if let Err(end) = result {
            break end;
        }
    };
    (session.close(end), requests)
}

/// Send the next request and hand over its answer. False when there is none.
/// `id` becomes that of the request.
/// A request without an answer is the end of the connection, because nobody
/// could tell a late answer from that to the next request.
fn ask(
    shared: &Shared,
    me: &Registered,
    other: &Caller,
    session: &mut Session,
    id: &mut Option<TransferId>,
) -> Result<bool, End> {
    let times = &shared.times;
    let check_live = || shared.check_live(me.number, false);
    let Some(request) = shared.queue.next(other, &check_live)? else {
        return Ok(false);
    };
    *id = request.transfer_id().cloned();
    send(session, &request, times)?;
    let until = Instant::now() + times.receipt;
    let Frame::Receipt(receipt) = session.next(&[Kind::Receipt], until, CloseReason::Slow)? else {
        return Err(End::Ours(CloseReason::BadOrder));
    };
    // It is true also when this connection has to end now.
    shared.queue.take_receipt(other, &request, &receipt)?;
    shared.check_live(me.number, true)?;
    Ok(true)
}

/// Send a frame. When that fails, the other side may have said why it left.
fn send(session: &mut Session, frame: &Frame, times: &Times) -> Result<(), End> {
    let sent = session.send(frame, Instant::now() + times.frame);
    sent.map_err(|end| session.reason_after(end))
}

fn ping(shared: &Shared, me: &Registered, session: &mut Session) -> Result<(), End> {
    let times = &shared.times;
    send(session, &Frame::Ping, times)?;
    let until = Instant::now() + times.pong;
    session.next(&[Kind::Pong], until, CloseReason::Slow)?;
    shared.check_live(me.number, true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_waits_grow_and_something_new_cuts_them() {
        let (times, mut waits) = (Times::default(), Waits::default());
        let secs = Duration::from_secs;
        let now = Instant::now();
        assert_eq!(waits.due(false, &times), None);
        for wait in [5, 15, 60, 300, 300, 300] {
            waits.failed(false, 0, now, &times);
            assert_eq!(waits.due(false, &times), Some(now + secs(wait)));
            // At once, if the last attempt is more than 5 seconds old.
            assert_eq!(waits.due(true, &times), Some(now + secs(5)));
        }
        waits.failed(false, 200, now, &times);
        assert_eq!(waits.due(false, &times), Some(now + secs(360)));
    }

    #[test]
    fn what_became_of_the_requests_decides_about_the_next_wait() {
        let (times, now) = (Times::default(), Instant::now());
        // Whether one was answered, that one before, and not the last one.
        let (idle, good) = ((false, false, false), (true, false, false));
        let (bad, mixed) = ((false, false, true), (true, false, true));
        let better = (true, true, true);
        // Each after three attempts without a connection.
        for (ends, wait) in [
            (&[idle][..], 5),
            (&[good], 5),
            (&[bad], 300),
            (&[mixed], 5),
            (&[mixed, mixed], 15),
            (&[mixed, mixed, mixed], 60),
            (&[bad, mixed], 300),
            (&[mixed, mixed, good], 5),
            (&[mixed, idle, mixed], 5),
            (&[bad, better], 5),
            (&[mixed, mixed, better, mixed], 15),
        ] {
            let mut waits = Waits::default();
            (0..3).for_each(|_| waits.failed(false, 0, now, &times));
            for end in ends {
                let (has_answer, has_answered_it, is_unanswered) = *end;
                waits.opened(Requests {
                    has_answer,
                    has_answered_it,
                    is_unanswered,
                    last: None,
                });
                waits.failed(false, 0, now, &times);
            }
            let due = now + Duration::from_secs(wait);
            assert_eq!(waits.due(false, &times), Some(due), "{wait}");
        }
    }

    #[test]
    fn a_refusal_has_the_longest_wait_whatever_is_new() {
        let (times, mut waits) = (Times::default(), Waits::default());
        let now = Instant::now();
        waits.failed(true, 0, now, &times);
        for is_new in [false, true] {
            let due = now + Duration::from_secs(300);
            assert_eq!(waits.due(is_new, &times), Some(due));
        }
    }

    #[test]
    fn the_own_address_is_the_one_of_the_system_or_the_first_of_the_family() {
        let windows = cfg!(windows);
        let own = ["10.255.254.253", "127.0.0.1", "::1"];
        let own = own.map(|a| Address::parse(a, windows).unwrap());
        let source = |other: &str, own| {
            let source = source_for(other.parse().unwrap(), own);
            source.map(|s| s.to_string())
        };
        let found = |s: &str| Some(s.to_owned());
        assert_eq!(source("127.0.0.1:9", &own), found("127.0.0.1:0"));
        assert_eq!(source("127.0.0.1:9", &own[..1]), found("10.255.254.253:0"));
        assert_eq!(source("127.0.0.1:9", &own[2..]), None);
        assert_eq!(source("[::1]:9", &own[..2]), None);
    }
}
