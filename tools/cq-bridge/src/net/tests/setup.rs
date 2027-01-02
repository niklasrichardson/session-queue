//! Two computers on 127.0.0.1, each with its own network part, and a peer
//! that does what a `cq-bridge` never does. Every port is chosen by the
//! system.

use std::any::Any;
use std::fmt::Debug;
use std::io::{self, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use cq::bridge::receipt::Receipt;
use cq::bridge::values::ComputerName;
use rustls::{ClientConfig, ClientConnection, StreamOwned};

use crate::net::access::{Access, Peer};
use crate::net::dial::{Called, Target, call};
use crate::net::fixtures::Side;
use crate::net::session::End;
use crate::net::socket::Ending;
use crate::net::tls::{self, Identity};
use crate::net::{
    About, Contacts, Event, Failure, Log, Network, Queue, Refusal, Request, Times, hello, locked,
};
use crate::values::Address;
use crate::wire::stream::{Deadline, ReadError, Reader};
use crate::wire::{CloseReason, Frame, Kind, Purpose};

/// Much longer than any test takes, also on a slow computer.
pub const LONG: Duration = Duration::from_secs(60);

pub fn ms(n: u64) -> Duration {
    Duration::from_millis(n)
}

/// No limit that a test does not set ends anything, and what repeats does so
/// quickly. For a limit that runs during a handshake, see `patient`.
pub fn times() -> Times {
    Times {
        login: LONG,
        test: LONG,
        connect: LONG,
        answer: LONG,
        frame: LONG,
        receipt: LONG,
        ping: LONG,
        pong: LONG,
        idle: LONG,
        after_failure: [LONG; 4],
        after_failure_new: LONG,
        after_refusal: LONG,
        bind: ms(20),
        poll: ms(5),
        look: ms(10),
        close: ms(500),
        stop: LONG,
    }
}

pub fn name(s: &str) -> ComputerName {
    ComputerName::try_from(s.to_owned()).unwrap()
}

pub fn address(s: &str) -> Address {
    Address::parse(s, cfg!(windows)).unwrap()
}

/// Wait for something that another thread does.
#[track_caller]
pub fn until(is_done: impl Fn() -> bool) {
    let start = Instant::now();
    while !is_done() {
        assert!(start.elapsed() < LONG, "it does not happen");
        thread::sleep(ms(2));
    }
}

/// Wait until another thread has made this state. A failure shows the last one.
#[track_caller]
pub fn until_is<T: PartialEq + Debug>(state: impl Fn() -> T, wanted: &T) {
    let start = Instant::now();
    loop {
        let last = state();
        if last == *wanted {
            return;
        }
        assert!(
            start.elapsed() < LONG,
            "{last:?} does not become {wanted:?}"
        );
        thread::sleep(ms(2));
    }
}

/// Test a limit that runs during a handshake too. A slow computer gets a
/// longer one: `test` gives `None` when the handshake was not done in time.
#[track_caller]
pub fn patient<T>(test: impl FnMut(Duration) -> Option<T>) -> T {
    let limits = [ms(1000), ms(8000), LONG / 3];
    let done = limits.into_iter().find_map(test);
    done.expect("a handshake takes less than 20 seconds")
}

#[derive(Clone, Default)]
pub struct Notes(Arc<Mutex<Vec<Event>>>);

impl Log for Notes {
    fn log(&self, event: &Event) {
        assert!(!event.to_string().contains('\n'));
        locked(&self.0).push(event.clone());
    }
}

impl Notes {
    pub fn all(&self) -> Vec<Event> {
        locked(&self.0).clone()
    }

    pub fn has(&self, is_it: impl Fn(&Event) -> bool) -> bool {
        self.all().iter().any(is_it)
    }

    /// How the connections ended that were open.
    pub fn ends(&self) -> Vec<(About, End)> {
        let ended = |e| match e {
            Event::Ended { about, end } => Some((about, end)),
            _ => None,
        };
        self.all().into_iter().filter_map(ended).collect()
    }

    pub fn refusals(&self) -> Vec<Refusal> {
        let refused = |e| match e {
            Event::Refused(line) => Some(line.why),
            _ => None,
        };
        self.all().into_iter().filter_map(refused).collect()
    }

    pub fn failures(&self) -> Vec<Failure> {
        let failed = |e| match e {
            Event::NotDialled { failure, .. } => Some(failure),
            _ => None,
        };
        self.all().into_iter().filter_map(failed).collect()
    }

    /// The only end of a connection so far, once there is one.
    #[track_caller]
    pub fn end(&self) -> End {
        until(|| !self.ends().is_empty());
        self.ends()[0].1
    }

    #[track_caller]
    pub fn refusal(&self) -> Refusal {
        until(|| !self.refusals().is_empty());
        self.refusals()[0].clone()
    }

    #[track_caller]
    pub fn failure(&self) -> Failure {
        until(|| !self.failures().is_empty());
        self.failures()[0]
    }
}

/// A queue that answers nothing.
pub struct Nothing;

impl Queue for Nothing {
    fn lock(&self, _computer: &ComputerName, _until: Instant) -> Result<Box<dyn Any>, End> {
        Ok(Box::new(()))
    }

    fn answer(&self, _request: &Request) -> Result<Receipt, End> {
        Err(End::Failed)
    }
}

/// A peer on 127.0.0.1 with this certificate. Port 1 is never dialled.
pub fn peer(side: &Side, port: u16) -> Peer {
    Peer {
        addresses: vec![address("127.0.0.1")],
        allow_from: Vec::new(),
        port,
        fingerprints: vec![side.pin()],
    }
}

pub fn access(computers: &[(&str, Peer)]) -> Access {
    let computers = computers.iter().map(|(n, p)| (name(n), p.clone()));
    Access {
        own: vec![address("127.0.0.1")],
        port: 0,
        computers: computers.collect(),
    }
}

/// One computer with a running network part.
pub struct Node {
    pub side: Side,
    pub identity: Arc<Identity>,
    pub network: Network,
    pub notes: Notes,
}

impl Node {
    pub fn new(times: Times) -> Self {
        Self::with_queue(times, Nothing)
    }

    pub fn with_queue(times: Times, queue: impl Queue) -> Self {
        let side = Side::new();
        let notes = Notes::default();
        Self {
            identity: Arc::new(side.identity()),
            network: Network::start(notes.clone(), queue, times).unwrap(),
            notes,
            side,
        }
    }

    /// It listens for these computers.
    pub fn listening(times: Times, computers: &[(&str, Peer)]) -> Self {
        let node = Self::new(times);
        node.apply(access(computers));
        node
    }

    pub fn apply(&self, access: Access) {
        self.network
            .apply(Some(access), Some(self.identity.clone()));
    }

    /// Where it listens.
    #[track_caller]
    pub fn at(&self) -> SocketAddr {
        let open = || self.network.status().listening.first()?.state.clone().ok();
        until(|| open().is_some());
        open().unwrap()
    }

    pub fn contacts(&self, computer: &str) -> Contacts {
        let status = self.network.status();
        status.computers.get(&name(computer)).cloned().unwrap()
    }

    /// What a well-behaved dialler gets.
    pub fn call(&self, from: &Side, purpose: Purpose) -> Result<Called, Failure> {
        self.call_at(self.at(), from, purpose, &times())
    }

    /// It does not listen at `at` any more. Another test can have the port by
    /// now, so a connection alone says nothing.
    #[track_caller]
    pub fn has_left(&self, at: SocketAddr, mac: &Side) {
        let (connect, answer) = (ms(300), ms(1000));
        let short = Times {
            connect,
            answer,
            ..times()
        };
        assert!(self.call_at(at, mac, Purpose::Test, &short).is_err());
    }

    fn call_at(
        &self,
        at: SocketAddr,
        from: &Side,
        purpose: Purpose,
        times: &Times,
    ) -> Result<Called, Failure> {
        let target = Target {
            address: &address("127.0.0.1"),
            port: at.port(),
            fingerprints: &[self.side.pin()],
        };
        let own = [address("127.0.0.1")];
        let ending = Ending::default();
        call(&own, &from.identity(), &target, purpose, &ending, times)
    }

    /// A computer can connect, as soon as the connections before it have
    /// given their places back.
    #[track_caller]
    pub fn lets_in(&self, from: &Side) {
        until(|| self.call(from, Purpose::Test).is_ok());
    }

    pub fn tcp(&self) -> TcpStream {
        let tcp = TcpStream::connect(self.at()).unwrap();
        tcp.set_read_timeout(Some(LONG)).unwrap();
        tcp
    }

    /// A TLS connection from `from`, with nothing sent after the handshake.
    pub fn hostile(&self, from: &Side) -> Hostile {
        let config = tls::dialler(&from.identity(), self.side.pinned()).unwrap();
        self.hostile_with(config)
    }

    pub fn hostile_with(&self, config: ClientConfig) -> Hostile {
        until(|| self.network.0.gate.pending() < 2);
        Hostile::new(config, self.tcp())
    }
}

/// A dialler whose every byte the test chooses.
pub struct Hostile {
    pub tls: StreamOwned<ClientConnection, TcpStream>,
    reader: Reader,
}

impl Hostile {
    /// It does nothing before the first read or write.
    pub fn new(config: ClientConfig, tcp: TcpStream) -> Self {
        let name = "cq-bridge".try_into().unwrap();
        let tls = ClientConnection::new(Arc::new(config), name).unwrap();
        Self {
            tls: StreamOwned::new(tls, tcp),
            reader: Reader::new(),
        }
    }

    pub fn send(&mut self, frame: &Frame) {
        let deadline = Deadline::after(LONG);
        let encoded = frame.encode().unwrap();
        encoded.write_to(&mut self.tls, &deadline).unwrap();
    }

    /// The next frame, or `None` when the connection ended without one.
    pub fn next(&mut self) -> Option<Frame> {
        let deadline = Deadline::after(LONG);
        match self.reader.read(&mut self.tls, &Kind::ALL, &deadline) {
            Ok(frame) => Some(frame),
            Err(ReadError::Ended | ReadError::Io(_)) => None,
            Err(e) => panic!("{e:?}"),
        }
    }

    pub fn close_reason(&mut self) -> Option<CloseReason> {
        match self.next()? {
            Frame::Close(reason) => Some(reason),
            other => panic!("{other:?}"),
        }
    }

    /// Log in as a dialler does.
    #[track_caller]
    pub fn logged_in(self, purpose: Purpose) -> Self {
        self.logged_in_time(purpose).unwrap()
    }

    /// The same, or `None` when the other side has ended it before.
    pub fn logged_in_time(mut self, purpose: Purpose) -> Option<Self> {
        let encoded = Frame::Hello(hello(purpose)).encode().unwrap();
        // The answer says whether it has arrived.
        let _ = encoded.write_to(&mut self.tls, &Deadline::after(LONG));
        match self.next()? {
            Frame::Hello(theirs) if theirs.purpose == purpose => Some(self),
            Frame::Close(CloseReason::Slow) => None,
            other => panic!("{other:?}"),
        }
    }

    #[track_caller]
    pub fn is_alive(&mut self) {
        self.send(&Frame::Ping);
        assert_eq!(self.next(), Some(Frame::Pong));
    }

    /// Ask for answers and read none, until the other side does not read any
    /// more either.
    pub fn flood(&mut self) {
        let pings = [0, 0, 0, 2, 6, b'{', b'}'].repeat(1000);
        let (tls, tcp) = (&mut self.tls.conn, &mut self.tls.sock);
        tcp.set_write_timeout(Some(ms(300))).unwrap();
        loop {
            tls.writer().write_all(&pings).unwrap();
            while tls.wants_write() {
                if tls.write_tls(tcp).is_err() {
                    return;
                }
            }
        }
    }

    /// The raw bytes of `frame` under TLS, which are not sent.
    pub fn sealed(&mut self, frame: &Frame) -> Vec<u8> {
        struct Plain(Vec<u8>);
        impl Write for Plain {
            fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
                self.0.extend(buf);
                Ok(buf.len())
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }
        let mut plain = Plain(Vec::new());
        let encoded = frame.encode().unwrap();
        encoded
            .write_to(&mut plain, &Deadline::after(LONG))
            .unwrap();
        self.tls.conn.writer().write_all(&plain.0).unwrap();
        let mut sealed = Vec::new();
        while self.tls.conn.wants_write() {
            self.tls.conn.write_tls(&mut sealed).unwrap();
        }
        sealed
    }
}

/// How many bytes come before the connection ends.
pub fn rest(tcp: &mut TcpStream) -> usize {
    let (mut buf, mut all) = ([0; 1024], 0);
    loop {
        match tcp.read(&mut buf) {
            Ok(0) => return all,
            Ok(n) => all += n,
            Err(e) => {
                let is_time_out = matches!(
                    e.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                );
                assert!(!is_time_out, "the connection stays open");
                return all;
            }
        }
    }
}
