//! Listening, and the login of a computer that connects (`docs/BRIDGE.md`,
//! sections 5.2 and 5.3). The steps before the login are in the order of
//! section 5.3, and what each one costs is limited before it starts.

use std::io;
use std::net::{IpAddr, SocketAddr, TcpListener, TcpStream};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Arc;
use std::time::Instant;

use cq::bridge::values::ComputerName;
use rustls::Connection;
use socket2::{Domain, Protocol, Socket as Plain, Type};

use super::access::Access;
use super::limits::{MAX_BYTES_BEFORE_LOGIN, Place};
use super::session::{End, Session};
use super::socket::Socket;
use super::tls::{self, Identity, Pins};
use super::{
    About, Caller, Direction, Event, Greeting, Link, Listening, Refusal, Registered, Request,
    Shared, dial, hello, locked,
};
use crate::values::Address;
use crate::wire::{CloseReason, Frame, Kind, PROTOCOL, Purpose};

/// How many connections of one listener are taken before the next listener
/// has its turn.
const MAX_IN_A_ROW: usize = 16;

/// Connections that the system keeps until they are taken.
const BACKLOG: i32 = 128;

/// One address and port to listen on.
struct Listener {
    address: Address,
    port: u16,
    socket: Option<TcpListener>,
    /// When it is tried again, after a problem.
    next_try: Instant,
    /// The last one that was logged. With a socket, it is about taking
    /// connections.
    problem: Option<String>,
}

/// What the keeper has. A panic in one round loses nothing of it.
#[derive(Default)]
struct Keeper {
    listeners: Vec<Listener>,
    /// When the system gave no thread for a dialler.
    wait_for_thread: Option<Instant>,
}

/// The work of the keeper: take connections, and keep the listeners and the
/// diallers as the rules want them.
pub fn keep(shared: &Arc<Shared>) {
    let mut keeper = Keeper::default();
    loop {
        let round = catch_unwind(AssertUnwindSafe(|| keeper.round(shared)));
        let is_busy = round.unwrap_or_else(|_| {
            shared.panicked("keeper");
            false
        });
        let state = shared.state();
        if state.is_stopping {
            break;
        }
        if !is_busy {
            drop(shared.wait(state, shared.times.poll));
        }
    }
    keeper.listeners.clear();
    shared.state().listening.clear();
}

impl Keeper {
    /// True when more connections may wait.
    fn round(&mut self, shared: &Arc<Shared>) -> bool {
        self.keep_listeners(shared);
        self.keep_diallers(shared);
        let mut is_busy = false;
        for i in 0..self.listeners.len() {
            is_busy |= self.take(shared, i);
        }
        let due = locked(&shared.refusals).due(Instant::now());
        for line in due {
            shared.log(Event::Refused(line));
        }
        is_busy
    }

    fn keep_listeners(&mut self, shared: &Shared) {
        let (access, has_key) = {
            let state = shared.state();
            (state.access.clone(), state.identity.is_some())
        };
        let access = access.filter(|_| has_key).unwrap_or_default();
        let (now, before) = (Instant::now(), self.listeners.len());
        // The old ones first: a new one can need the same port.
        self.listeners
            .retain(|l| l.port == access.port && access.own.contains(&l.address));
        let mut is_changed = before != self.listeners.len();
        for address in &access.own {
            if !self.listeners.iter().any(|l| l.address == *address) {
                self.listeners.push(Listener {
                    address: address.clone(),
                    port: access.port,
                    socket: None,
                    next_try: now,
                    problem: None,
                });
            }
        }
        for listener in &mut self.listeners {
            if listener.socket.is_none() && listener.next_try <= now {
                listener.open(shared, now);
                is_changed = true;
            }
        }
        if is_changed {
            self.show(shared);
        }
    }

    /// For the state of the bridge.
    fn show(&self, shared: &Shared) {
        shared.state().listening = self.listeners.iter().map(Listener::status).collect();
        shared.changed.notify_all();
    }

    /// One thread for each computer in the rules. One that is not needed any
    /// more ends by itself.
    fn keep_diallers(&mut self, shared: &Arc<Shared>) {
        let now = Instant::now();
        if self.wait_for_thread.is_some_and(|at| now < at) {
            return;
        }
        self.wait_for_thread = None;
        let mut new = Vec::new();
        {
            let mut state = shared.state();
            let mut last = state.last_number;
            for (name, computer) in &mut state.computers {
                if computer.dialler.is_none() {
                    last += 1;
                    computer.dialler = Some(last);
                    new.push((name.clone(), last));
                }
            }
            state.last_number = last;
        }
        for (name, number) in new {
            let computer = name.clone();
            let work = move |shared: &Arc<Shared>| {
                let _place = DiallerPlace {
                    shared,
                    computer: &computer,
                    number,
                };
                dial::keep_dialling(shared, &computer, number);
            };
            if shared.spawn("dialler", work).is_err() {
                free_dialler(shared, &name, number);
                shared.log(Event::NoThread("dialler"));
                self.wait_for_thread = Some(now + shared.times.bind);
            }
        }
    }

    /// Take the connections that wait at one listener. True when there may be
    /// more.
    fn take(&mut self, shared: &Arc<Shared>, i: usize) -> bool {
        for _ in 0..MAX_IN_A_ROW {
            let (now, listener) = (Instant::now(), &mut self.listeners[i]);
            let Some(socket) = &listener.socket else {
                return false;
            };
            let had_problem = listener.problem.is_some();
            if had_problem && now < listener.next_try {
                return false;
            }
            let taken = socket.accept();
            let is_empty = |e: &io::Error| e.kind() == io::ErrorKind::WouldBlock;
            if had_problem && taken.as_ref().err().is_none_or(is_empty) {
                listener.works(shared);
                self.show(shared);
            }
            match taken {
                Ok((tcp, source)) => self.admit(shared, tcp, without_mapping(source)),
                Err(e) if is_empty(&e) => return false,
                // The other side has left again.
                Err(e)
                    if matches!(
                        e.kind(),
                        io::ErrorKind::ConnectionAborted
                            | io::ErrorKind::ConnectionReset
                            | io::ErrorKind::Interrupted
                    ) => {}
                // The next ones have their turn after a short wait, because the
                // system could give the same error again and again.
                Err(e) if is_of_connection(&e) => return false,
                // For example, this computer has no memory or no handle for
                // one more. The ones that wait keep their place for one pause,
                // and then a new socket may help.
                Err(e) => {
                    let listener = &mut self.listeners[i];
                    if had_problem {
                        listener.socket = None;
                    }
                    listener.failed(shared, now, e.to_string());
                    self.show(shared);
                    return false;
                }
            }
        }
        true
    }

    /// Steps 1 and 2 of section 5.3. A connection that is refused here is
    /// closed when it is dropped, and not one byte of it was read.
    fn admit(&mut self, shared: &Arc<Shared>, tcp: TcpStream, source: SocketAddr) {
        let accepted = Instant::now();
        let (access, identity) = {
            let state = shared.state();
            (state.access.clone(), state.identity.clone())
        };
        let (Some(access), Some(identity)) = (access, identity) else {
            return;
        };
        let is_listed = access.lists(source);
        let refused = if is_listed {
            match shared.gate.admit(source.ip(), accepted) {
                Err(why) => why,
                Ok(place) => {
                    let login = Login {
                        tcp,
                        source,
                        accepted,
                        place,
                        access,
                        identity,
                    };
                    match shared.spawn("listener", move |shared| login.run(shared)) {
                        Ok(()) => return,
                        Err(_) => Refusal::NoThread,
                    }
                }
            }
        } else {
            Refusal::Unlisted
        };
        shared.refused(source.ip(), is_listed, refused);
    }
}

impl Listener {
    fn open(&mut self, shared: &Shared, now: Instant) {
        match listen(&self.address, self.port) {
            Ok(socket) => {
                self.socket = Some(socket);
                self.works(shared);
            }
            Err(e) => self.failed(shared, now, e.to_string()),
        }
    }

    fn works(&mut self, shared: &Shared) {
        self.problem = None;
        if let Some(Ok(at)) = self.socket.as_ref().map(TcpListener::local_addr) {
            shared.log(Event::Listening(at));
        }
    }

    fn failed(&mut self, shared: &Shared, now: Instant, problem: String) {
        self.next_try = now + shared.times.bind;
        if self.problem.as_ref() != Some(&problem) {
            shared.log(Event::NotListening {
                address: self.address.clone(),
                port: self.port,
                problem: problem.clone(),
            });
        }
        self.problem = Some(problem);
    }

    fn status(&self) -> Listening {
        let at = self.socket.as_ref().map(TcpListener::local_addr);
        Listening {
            address: self.address.clone(),
            port: self.port,
            state: match (&self.problem, at) {
                (None, Some(at)) => at.map_err(|e| e.to_string()),
                (problem, _) => Err(problem.clone().unwrap_or_default()),
            },
        }
    }
}

/// A listener on this one address, with a port that nobody shares.
fn listen(address: &Address, port: u16) -> io::Result<TcpListener> {
    let socket = bind(address, port)?;
    socket.listen(BACKLOG)?;
    socket.set_nonblocking(true)?;
    Ok(socket.into())
}

/// The first half of `listen`. On Windows, the second one can ask the user
/// about the firewall, and the answer changes its rules.
pub fn bind(address: &Address, port: u16) -> io::Result<Plain> {
    let at = address.socket(port)?;
    let socket = Plain::new(Domain::for_address(at), Type::STREAM, Some(Protocol::TCP))?;
    if at.is_ipv6() {
        socket.set_only_v6(true)?;
    }
    // Without this, Windows lets another program take the port too.
    #[cfg(windows)]
    socket.set_exclusive_address(true)?;
    // Elsewhere, old connections of this port would block it for a while
    // after a restart. It does not let another program share the port.
    #[cfg(not(windows))]
    socket.set_reuse_address(true)?;
    socket.bind(&at.into())?;
    Ok(socket)
}

/// An error that Linux gives for the connection that it takes out of the
/// queue, and not for the listener (`man 2 accept`).
#[cfg(target_os = "linux")]
fn is_of_connection(e: &io::Error) -> bool {
    const ERRORS: [i32; 8] = [
        libc::ENETDOWN,
        libc::EPROTO,
        libc::ENOPROTOOPT,
        libc::EHOSTDOWN,
        libc::ENONET,
        libc::EHOSTUNREACH,
        libc::EOPNOTSUPP,
        libc::ENETUNREACH,
    ];
    e.raw_os_error().is_some_and(|code| ERRORS.contains(&code))
}

#[cfg(not(target_os = "linux"))]
fn is_of_connection(_: &io::Error) -> bool {
    false
}

/// An IPv4 address in IPv6 form is compared as IPv4. No listener of ours
/// gives one.
fn without_mapping(source: SocketAddr) -> SocketAddr {
    match source.ip().to_canonical() {
        ip @ IpAddr::V4(_) => SocketAddr::new(ip, source.port()),
        // With its interface.
        IpAddr::V6(_) => source,
    }
}

/// A connection after the login. The place is for a test connection, which
/// keeps it.
type Opened = (Session, About, Caller, Option<Place>);

/// One connection that has a place, until it is open.
struct Login {
    tcp: TcpStream,
    source: SocketAddr,
    accepted: Instant,
    place: Place,
    access: Arc<Access>,
    identity: Arc<Identity>,
}

impl Login {
    fn run(self, shared: &Arc<Shared>) {
        let (source, accepted) = (self.source.ip(), self.accepted);
        let me = shared.register_login(&self.identity);
        match self.login(shared, &me) {
            Ok((session, about, caller, place)) => {
                serve(shared, &me, session, about, &caller, place, accepted);
            }
            Err((computer, end)) => {
                shared.refused(source, true, Refusal::Login(computer, end));
            }
        }
    }

    /// Steps 3 to 6 of section 5.3, and the answer to the `hello`.
    fn login(
        self,
        shared: &Shared,
        me: &Registered,
    ) -> Result<Opened, (Option<ComputerName>, End)> {
        let (access, source) = (self.access, self.source);
        let until = self.accepted + shared.times.login;
        let unknown = |end| (None, end);
        let lost = |e: io::Error| unknown(End::Lost(e.kind()));
        let own = without_mapping(self.tcp.local_addr().map_err(lost)?);
        let (ending, times) = (me.ending.clone(), &shared.times);
        let budget = MAX_BYTES_BEFORE_LOGIN;
        let socket = Socket::new(self.tcp, ending, until, times, budget).map_err(lost)?;
        let pins = Pins::new(access.fingerprints());
        let connection = tls::accept(&self.identity, pins.clone())
            .map_err(|e| unknown(End::Tls(tls::Problem::of(&e, &pins))))?;
        let connection = Connection::Server(connection);
        let mut session =
            Session::start(connection, socket, pins, shared.times.close).map_err(unknown)?;

        let removed = End::Ours(CloseReason::Removed);
        let Some(fingerprint) = session.proved() else {
            return Err(unknown(session.close(removed)));
        };
        let Some((computer, peer)) = access.computer(&fingerprint) else {
            return Err(unknown(session.close(removed)));
        };
        let refused = |session: Session, end| (Some(computer.clone()), session.close(end));
        if !peer.may_come_from(source) {
            return Err(refused(session, End::Ours(CloseReason::Address)));
        }
        let theirs = match session.next(&[Kind::Hello], until, CloseReason::Slow) {
            Ok(Frame::Hello(hello)) if hello.protocol == PROTOCOL => hello,
            Ok(_) => return Err(refused(session, End::Ours(CloseReason::Protocol))),
            Err(end) => return Err(refused(session, end)),
        };
        let about = About {
            direction: Direction::In,
            computer: computer.clone(),
            purpose: theirs.purpose,
            address: source.ip(),
        };
        let is_test = theirs.purpose == Purpose::Test;
        if is_test && !shared.gate.admit_test(computer, Instant::now()) {
            return Err(refused(session, End::Ours(CloseReason::Limit)));
        }
        session.logged_in();
        let greeting = Greeting::of(&theirs, &session);
        let program = greeting.program.clone();
        let link = Link {
            about: about.clone(),
            fingerprint,
            own,
            other: source,
            identity: self.identity,
        };
        let caller = Caller {
            computer: computer.clone(),
            fingerprint,
            address: source,
        };
        let open = || {
            // The lock can come late. Then this one must not replace another.
            if Instant::now() >= until {
                return Err(End::Ours(CloseReason::Slow));
            }
            shared.open(me.number, link, greeting).map_err(End::Ours)
        };
        let opened = if is_test {
            open()
        } else {
            // Only until it is the live one: nothing is sent under the lock.
            let lock = shared.queue.lock(computer, until);
            lock.and_then(|_lock| open())
        };
        // The one before it ends after the answer, or when there is none.
        let before = match opened {
            Ok(before) => before,
            Err(end) => return Err(refused(session, end)),
        };
        if let Err(end) = session.send(&Frame::Hello(hello(theirs.purpose)), until) {
            return Err(refused(session, end));
        }
        drop(before);
        shared.log(Event::Opened {
            about: about.clone(),
            program,
        });
        Ok((session, about, caller, is_test.then_some(self.place)))
    }
}

/// An open connection, until it ends. `_place` is for a test connection,
/// which counts as not open.
fn serve(
    shared: &Shared,
    me: &Registered,
    mut session: Session,
    about: About,
    caller: &Caller,
    _place: Option<Place>,
    accepted: Instant,
) {
    let end = loop {
        if let Err(end) = answer(shared, me, &mut session, &about, caller, accepted) {
            break end;
        }
    };
    let end = session.close(end);
    shared.log(Event::Ended { about, end });
}

/// Wait for one frame and do what it asks.
fn answer(
    shared: &Shared,
    me: &Registered,
    session: &mut Session,
    about: &About,
    caller: &Caller,
    accepted: Instant,
) -> Result<(), End> {
    let times = &shared.times;
    let end_of_test = (about.purpose == Purpose::Test).then_some(accepted + times.test);
    let frame = match end_of_test {
        Some(until) => session.next(&[Kind::Ping], until, CloseReason::Limit),
        None => {
            let requests = [Kind::Ping, Kind::Message, Kind::Query, Kind::Control];
            session.next(&requests, Instant::now() + times.idle, CloseReason::Idle)
        }
    }?;
    shared.check_live(me.number, true)?;
    match frame {
        Frame::Ping => {
            let until = Instant::now() + times.frame;
            let until = end_of_test.map_or(until, |end| end.min(until));
            let sent = session.send(&Frame::Pong, until);
            // The life of a test connection is over, also during an answer.
            let is_over = end_of_test.is_some_and(|end| end <= Instant::now());
            sent.map_err(|end| match end {
                End::Lost(io::ErrorKind::TimedOut) if is_over => End::Ours(CloseReason::Limit),
                end => end,
            })
        }
        frame => {
            let receipt = shared.queue.answer(&Request {
                caller,
                frame: &frame,
                bytes: session.size(),
                check_live: &|| shared.check_live(me.number, false),
            })?;
            session.send(&Frame::Receipt(receipt), Instant::now() + times.frame)
        }
    }
}

/// A dialler thread has its computer for as long as this lives.
struct DiallerPlace<'a> {
    shared: &'a Shared,
    computer: &'a ComputerName,
    number: u64,
}

impl Drop for DiallerPlace<'_> {
    fn drop(&mut self) {
        free_dialler(self.shared, self.computer, self.number);
    }
}

fn free_dialler(shared: &Shared, computer: &ComputerName, number: u64) {
    if let Some(computer) = shared.state().computers.get_mut(computer) {
        computer.dialler.take_if(|n| *n == number);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::net::fixtures::Side;
    use crate::net::tests::setup::{Node, Notes, Nothing, access, address, ms, peer, times};
    use crate::net::{Network, Times};
    use socket2::SockRef;
    use std::io::Read;

    /// A keeper with one listener that cannot take a connection, because its
    /// socket does not listen.
    fn broken() -> (Network, Notes, Keeper) {
        let notes = Notes::default();
        let network = Network::start(notes.clone(), Nothing, times()).unwrap();
        let socket = Plain::new(Domain::IPV4, Type::STREAM, None).unwrap();
        let at: SocketAddr = "127.0.0.1:0".parse().unwrap();
        socket.bind(&at.into()).unwrap();
        socket.set_nonblocking(true).unwrap();
        let mut keeper = Keeper::default();
        keeper.listeners.push(Listener {
            address: address("127.0.0.1"),
            port: 0,
            socket: Some(socket.into()),
            next_try: Instant::now(),
            problem: None,
        });
        assert!(!keeper.take(&network.0, 0));
        (network, notes, keeper)
    }

    #[test]
    fn a_listener_that_cannot_take_a_connection_keeps_the_ones_that_wait() {
        let (network, notes, mut keeper) = broken();
        let state = || network.status().listening[0].state.clone();
        assert!(state().is_err());
        let socket = keeper.listeners[0].socket.as_ref().unwrap();
        SockRef::from(socket).listen(1).unwrap();
        let at = socket.local_addr().unwrap();
        let mut waiting = TcpStream::connect(at).unwrap();

        // Nothing is taken during the pause.
        keeper.listeners[0].next_try += times().login;
        assert!(!keeper.take(&network.0, 0));
        waiting.set_nonblocking(true).unwrap();
        let nothing = waiting.read(&mut [0]).unwrap_err();
        assert_eq!(nothing.kind(), io::ErrorKind::WouldBlock);
        assert!(state().is_err());

        keeper.listeners[0].next_try = Instant::now();
        assert!(!keeper.take(&network.0, 0));
        assert_eq!(state(), Ok(at));
        // No rules are in force, so it was taken and closed.
        waiting.set_nonblocking(false).unwrap();
        waiting.set_read_timeout(Some(times().login)).unwrap();
        assert!(!matches!(waiting.read(&mut [0]), Ok(1..)));
        let events = notes.all();
        assert!(
            matches!(&events[..], [Event::NotListening { .. }, Event::Listening(a)] if *a == at)
        );
    }

    /// Nobody can connect before the second half, and a port that somebody
    /// listens on is found with the first one.
    #[test]
    fn to_bind_is_not_to_listen() {
        let home = address("127.0.0.1");
        let bound = bind(&home, 0).unwrap();
        let at = bound.local_addr().unwrap().as_socket().unwrap();
        assert!(TcpStream::connect(at).is_err());
        drop(bound);
        let _taken = listen(&home, at.port()).unwrap();
        TcpStream::connect(at).unwrap();
        assert!(bind(&home, at.port()).is_err());
        let other = bind(&address("10.255.254.253"), 0).unwrap_err();
        assert_eq!(other.kind(), io::ErrorKind::AddrNotAvailable);
    }

    /// It was accepted before the change, and its thread comes after it.
    #[test]
    fn a_login_that_comes_after_a_change_ends_at_once() {
        let mac = Side::new();
        let new = Arc::new(Side::new().identity());
        let rules = || access(&[("mac", peer(&mac, 1))]);
        for (now, key, reason) in [
            (None, None, CloseReason::Rules),
            (Some(rules()), None, CloseReason::Stopping),
            (Some(rules()), Some(new), CloseReason::Stopping),
        ] {
            let login = ms(300);
            let pc = Node::new(Times { login, ..times() });
            pc.network.apply(now, key);
            let waiting = TcpListener::bind("127.0.0.1:0").unwrap();
            let _silent = TcpStream::connect(waiting.local_addr().unwrap()).unwrap();
            let (tcp, source) = waiting.accept().unwrap();
            let (shared, accepted) = (&pc.network.0, Instant::now());
            let login = Login {
                tcp,
                source,
                accepted,
                place: shared.gate.admit(source.ip(), accepted).unwrap(),
                access: Arc::new(rules()),
                identity: pc.identity.clone(),
            };
            login.run(shared);
            // Without that, it is `slow`.
            let ended = Refusal::Login(None, End::Ours(reason));
            assert_eq!(pc.notes.refusals(), [ended]);
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn an_error_of_one_connection_is_not_one_of_the_listener() {
        let is_of = |code| is_of_connection(&io::Error::from_raw_os_error(code));
        assert!(is_of(libc::ENETDOWN) && is_of(libc::EPROTO) && is_of(libc::EHOSTUNREACH));
        assert!(!is_of(libc::EMFILE) && !is_of(libc::ENOMEM) && !is_of(libc::EINVAL));
    }

    #[test]
    fn a_listener_that_fails_again_after_the_pause_gets_a_new_socket() {
        let (network, notes, mut keeper) = broken();
        keeper.listeners[0].next_try = Instant::now();
        assert!(!keeper.take(&network.0, 0));
        assert!(keeper.listeners[0].socket.is_none());
        // The same problem is logged once.
        assert_eq!(notes.all().len(), 1);
        keeper.listeners[0].open(&network.0, Instant::now());
        keeper.show(&network.0);
        assert!(network.status().listening[0].state.is_ok());
    }
}
