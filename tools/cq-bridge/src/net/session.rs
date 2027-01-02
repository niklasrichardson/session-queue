//! Frames over TLS over one socket, for both sides: the handshake, one frame
//! in or out, and a clean end.

use std::fmt;
use std::io::{self, Read, Write};
use std::sync::Arc;
use std::time::{Duration, Instant};

use rustls::Connection;

use super::socket::Socket;
use super::tls::{self, Pins, Problem};
use crate::values::Fingerprint;
use crate::wire::stream::{Deadline, ReadError, Reader, WriteError};
use crate::wire::{Broken, CloseReason, Frame, Kind};

/// Why a connection ended. It has nothing that the other side wrote.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum End {
    /// This side ended it. The other side gets the reason, if TLS is ready.
    Ours(CloseReason),
    /// The same, for a frame that breaks a rule.
    Broken(Broken),
    /// The other side sent this reason.
    Theirs(CloseReason),
    Tls(Problem),
    /// This computer could not finish a request, and its own line in the log
    /// says why. No `close` is sent, because its reasons would say something
    /// that is not true.
    Failed,
    /// It broke, or the other side left without a `close`.
    Lost(io::ErrorKind),
}

impl End {
    /// The reason of a `close`, sent or received.
    pub fn reason(&self) -> Option<CloseReason> {
        match self {
            End::Ours(reason) | End::Theirs(reason) => Some(*reason),
            End::Broken(broken) => Some(broken.reason),
            End::Tls(_) | End::Failed | End::Lost(_) => None,
        }
    }
}

impl fmt::Display for End {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            End::Ours(reason) => write!(f, "code={}", reason.name()),
            End::Broken(broken) => {
                write!(f, "code={} problem=\"{broken}\"", broken.reason.name())
            }
            End::Theirs(reason) => write!(f, "code={} by=other", reason.name()),
            End::Tls(problem) => write!(f, "code={problem}"),
            End::Failed => f.write_str("code=failed"),
            End::Lost(kind) => write!(f, "code=lost problem=\"{kind}\""),
        }
    }
}

pub struct Session {
    tls: Connection,
    socket: Socket,
    reader: Reader,
    pins: Arc<Pins>,
    /// For the last words.
    close_time: Duration,
}

impl Session {
    /// Do the TLS handshake in the time that `socket` has. An error is
    /// already told to the other side.
    pub fn start(
        tls: Connection,
        socket: Socket,
        pins: Arc<Pins>,
        close_time: Duration,
    ) -> Result<Self, End> {
        let mut session = Self {
            tls,
            socket,
            reader: Reader::new(),
            pins,
            close_time,
        };
        while session.tls.is_handshaking() {
            if let Err(e) = session.tls.complete_io(&mut session.socket) {
                let end = session.end_of(e, CloseReason::Slow);
                // Our last flight shows our certificate, and without it the
                // other side could not read a `close`.
                if session.socket.ending().is_some() && session.tls.wants_write() {
                    session.socket.finish(Instant::now() + close_time);
                    return Err(end);
                }
                return Err(session.close(end));
            }
        }
        session.frame_done();
        if !tls::agreed(&session.tls) {
            return Err(session.close(End::Ours(CloseReason::Protocol)));
        }
        Ok(session)
    }

    /// The certificate that the other side has proved to own.
    pub fn proved(&self) -> Option<Fingerprint> {
        tls::proved(&self.tls)
    }

    pub fn tls(&self) -> &Connection {
        &self.tls
    }

    /// The other side is known, so what it sends has no total any more.
    pub fn logged_in(&mut self) {
        self.socket.lift_budget();
    }

    /// The next frame, before `until`. `over` is the reason to close when
    /// there is none by then, and `slow` the one for a frame that takes too
    /// long. A `close` is always allowed, and is an `End`.
    pub fn next(
        &mut self,
        expected: &[Kind],
        until: Instant,
        over: CloseReason,
    ) -> Result<Frame, End> {
        self.socket.set_until(until);
        let deadline = Deadline::after(until.saturating_duration_since(Instant::now()));
        let expected = [expected, &[Kind::Close]].concat();
        let mut stream = Plain(&mut self.tls, &mut self.socket);
        match self.reader.read(&mut stream, &expected, &deadline) {
            Ok(Frame::Close(reason)) => Err(End::Theirs(reason)),
            Ok(frame) => {
                self.frame_done();
                Ok(frame)
            }
            Err(ReadError::Broken(broken)) => Err(End::Broken(broken)),
            Err(ReadError::Ended) => Err(End::Lost(io::ErrorKind::UnexpectedEof)),
            Err(ReadError::TimedOut) => Err(self.end_of(io::ErrorKind::TimedOut.into(), over)),
            Err(ReadError::Io(e)) => Err(self.end_of(e, over)),
        }
    }

    /// The bytes of the last frame that `next` gave.
    pub fn size(&self) -> usize {
        self.reader.size()
    }

    /// What comes now belongs to the next frame.
    fn frame_done(&mut self) {
        let state = self.tls.process_new_packets();
        let has_text = state.is_ok_and(|s| s.plaintext_bytes_to_read() > 0);
        self.socket.frame_done(has_text);
    }

    /// Before `until`, all of it. After an error the connection is useless.
    pub fn send(&mut self, frame: &Frame, until: Instant) -> Result<(), End> {
        let encoded = frame.encode().map_err(End::Broken)?;
        self.socket.set_until(until);
        let deadline = Deadline::after(until.saturating_duration_since(Instant::now()));
        let mut stream = Plain(&mut self.tls, &mut self.socket);
        encoded.write_to(&mut stream, &deadline).map_err(|e| {
            let kind = match e {
                WriteError::TimedOut => io::ErrorKind::TimedOut,
                WriteError::Io(e) => e.kind(),
            };
            // Another thread has ended it.
            let ended = self.socket.ending();
            let ended = ended.filter(|_| kind == io::ErrorKind::ConnectionAborted);
            ended.map_or(End::Lost(kind), End::Ours)
        })
    }

    /// What to make of the `end` that `send` gave. On Windows a write fails
    /// when the other side has left, although its `close` can still be read,
    /// and a write that was given up says nothing of it either. The `close`
    /// has the reason, so this waits for one, as long as for the last words.
    pub fn reason_after(&mut self, end: End) -> End {
        if !matches!(end, End::Lost(_)) {
            return end;
        }
        let until = Instant::now() + self.close_time;
        self.socket.set_until(until);
        let deadline = Deadline::after(self.close_time);
        let mut stream = ReadOnly(&mut self.tls, &mut self.socket);
        // An answer to an older request cannot come, so this is the next one.
        match self.reader.read(&mut stream, &[Kind::Close], &deadline) {
            Ok(Frame::Close(reason)) => End::Theirs(reason),
            _ => end,
        }
    }

    /// Something has arrived, or the connection has ended. It does not wait.
    pub fn has_news(&mut self) -> bool {
        let waiting = self.tls.process_new_packets();
        waiting.map_or(true, |state| state.plaintext_bytes_to_read() > 0) || self.socket.has_news()
    }

    fn end_of(&self, error: io::Error, over: CloseReason) -> End {
        if let Some(reason) = self.socket.ending() {
            return End::Ours(reason);
        }
        let inner = error.get_ref().and_then(|e| e.downcast_ref());
        if let Some(inner) = inner {
            return End::Tls(Problem::of(inner, &self.pins));
        }
        match error.kind() {
            io::ErrorKind::TimedOut if self.socket.is_slow() => End::Ours(CloseReason::Slow),
            io::ErrorKind::TimedOut => End::Ours(over),
            io::ErrorKind::QuotaExceeded => End::Ours(CloseReason::TooLarge),
            kind => End::Lost(kind),
        }
    }

    /// Tell the other side why, when it can be told, and close the socket.
    /// Gives `end` back.
    pub fn close(mut self, end: End) -> End {
        let until = Instant::now() + self.close_time;
        self.socket.last_words(until);
        if matches!(end, End::Lost(_)) {
            return end;
        }
        // Before the end of the handshake there is only the alert, and the
        // library has sent that.
        if !self.tls.is_handshaking() && !matches!(end, End::Tls(_)) {
            if let End::Ours(reason) | End::Broken(Broken { reason, .. }) = end
                && self.send(&Frame::Close(reason), until).is_err()
            {
                return end;
            }
            self.tls.send_close_notify();
            let _ = Plain(&mut self.tls, &mut self.socket).flush();
        }
        self.socket.finish(until);
        end
    }
}

/// The text inside TLS. Unlike the stream of the library, it shows an error
/// of the socket at the write that has it.
struct Plain<'a>(&'a mut Connection, &'a mut Socket);

impl Read for Plain<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        loop {
            match self.0.reader().read(buf) {
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {}
                done => return done,
            }
            self.0.complete_io(self.1)?;
        }
    }
}

/// The same after a failed write. `Plain` would first write the rest of that.
struct ReadOnly<'a>(&'a mut Connection, &'a mut Socket);

impl Read for ReadOnly<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        loop {
            match self.0.reader().read(buf) {
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {}
                done => return done,
            }
            if self.0.read_tls(self.1)? == 0 {
                return Err(io::ErrorKind::UnexpectedEof.into());
            }
            self.0.process_new_packets().map_err(io::Error::other)?;
        }
    }
}

impl Write for Plain<'_> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        // What TLS has taken goes out before the last words.
        self.1.check_ending()?;
        let taken = self.0.writer().write(buf)?;
        self.flush()?;
        Ok(taken)
    }

    fn flush(&mut self) -> io::Result<()> {
        while self.0.wants_write() {
            if self.0.write_tls(self.1)? == 0 {
                return Err(io::ErrorKind::WriteZero.into());
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::net::{TcpListener, TcpStream};
    use std::thread;

    use rustls::client::ResolvesClientCert;
    use rustls::sign::CertifiedKey;
    use rustls::{ClientConnection, ServerConnection, SignatureScheme};

    use super::*;
    use crate::net::fixtures::Side;
    use crate::net::poll::ASKED;
    use crate::net::socket::Ending;
    use crate::net::tests::setup::{Hostile, LONG, patient, times, until};
    use crate::net::{Times, hello};
    use crate::wire::Purpose;

    /// The two ends of a connection.
    fn pair() -> (TcpStream, TcpStream) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let ours = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let (theirs, _) = listener.accept().unwrap();
        theirs.set_read_timeout(Some(LONG)).unwrap();
        (ours, theirs)
    }

    fn socket(tcp: TcpStream, ending: &Ending, frame: Duration) -> Socket {
        let times = Times { frame, ..times() };
        let until = Instant::now() + LONG;
        Socket::new(tcp, ending.clone(), until, &times, 100_000).unwrap()
    }

    /// The side of a listener after the handshake, and a dialler. `None` when
    /// the handshake took longer than `frame`.
    fn open(ending: &Ending, frame: Duration) -> Option<(Session, Hostile)> {
        let (pc, mac) = (Side::new(), Side::new());
        let (ours, theirs) = pair();
        let config = tls::dialler(&mac.identity(), pc.pinned()).unwrap();
        let mut peer = Hostile::new(config, theirs);
        let pins = mac.pinned();
        let tls = tls::accept(&pc.identity(), pins.clone()).unwrap();
        let socket = socket(ours, ending, frame);
        thread::scope(|s| {
            s.spawn(|| {
                let tls = &mut peer.tls;
                while tls.conn.is_handshaking() && tls.conn.complete_io(&mut tls.sock).is_ok() {}
            });
            Session::start(Connection::Server(tls), socket, pins, LONG).ok()
        })
        .map(|session| (session, peer))
    }

    #[test]
    fn a_frame_is_not_sent_after_the_end_but_the_close_is() {
        let ending = Ending::default();
        let (mut session, mut peer) = open(&ending, LONG).unwrap();
        ending.end(CloseReason::Removed);
        let removed = End::Ours(CloseReason::Removed);
        let sent = session.send(&Frame::Hello(hello(Purpose::Queue)), Instant::now() + LONG);
        assert_eq!(sent, Err(removed));
        let close = thread::spawn(move || session.close(removed));
        assert_eq!(peer.close_reason(), Some(CloseReason::Removed));
        drop(peer);
        assert_eq!(close.join().unwrap(), removed);
    }

    const PING: [u8; 7] = [0, 0, 0, 2, 6, b'{', b'}'];

    fn next_ping(session: &mut Session) -> Result<Frame, End> {
        session.next(&[Kind::Ping], Instant::now() + LONG, CloseReason::Idle)
    }

    /// The first answer takes longer than the time for a frame, so the time
    /// of the next one is over when it is read.
    #[test]
    fn the_time_for_a_frame_runs_from_the_record_that_has_its_start() {
        let asked = patient(|frame| {
            let (mut session, mut peer) = open(&Ending::default(), frame)?;
            let sent = [&PING[..], &PING[..3]].concat();
            peer.tls.write_all(&sent).unwrap();
            next_ping(&mut session).ok()?;
            thread::sleep(frame);
            let sent = session.send(&Frame::Pong, Instant::now() + LONG);
            assert_eq!(sent, Ok(()));
            let before = ASKED.get();
            let end = next_ping(&mut session).unwrap_err();
            assert_eq!(end, End::Ours(CloseReason::Slow));
            Some(ASKED.get() - before)
        });
        assert!(asked <= 1, "it has waited, {asked} times");
    }

    /// Three in one record, and one that begins there. Its rest is in the
    /// system while this side does something else.
    #[test]
    fn whole_frames_are_not_slow_however_late_they_are_read() {
        patient(|frame| {
            let (mut session, mut peer) = open(&Ending::default(), frame)?;
            let sent = [&PING.repeat(3)[..], &PING[..3]].concat();
            peer.tls.write_all(&sent).unwrap();
            next_ping(&mut session).ok()?;
            peer.tls.write_all(&PING[3..]).unwrap();
            until(|| session.socket.has_news());
            thread::sleep(frame);
            for _ in 0..3 {
                assert_eq!(next_ping(&mut session), Ok(Frame::Ping));
            }
            Some(())
        });
    }

    /// Asked for our certificate, it ends the connection first.
    #[derive(Debug)]
    struct EndsFirst(Arc<dyn ResolvesClientCert>, Ending);

    impl ResolvesClientCert for EndsFirst {
        fn resolve(
            &self,
            issuers: &[&[u8]],
            schemes: &[SignatureScheme],
        ) -> Option<Arc<CertifiedKey>> {
            self.1.end(CloseReason::Removed);
            self.0.resolve(issuers, schemes)
        }

        fn has_certs(&self) -> bool {
            self.0.has_certs()
        }
    }

    #[test]
    fn the_rest_of_a_handshake_is_not_sent_after_the_end() {
        let (pc, mac) = (Side::new(), Side::new());
        let (ours, mut theirs) = pair();
        let ending = Ending::default();
        let mut config = tls::dialler(&pc.identity(), mac.pinned()).unwrap();
        let resolver = config.client_auth_cert_resolver;
        config.client_auth_cert_resolver = Arc::new(EndsFirst(resolver, ending.clone()));
        let name = "cq-bridge".try_into().unwrap();
        let tls = ClientConnection::new(Arc::new(config), name).unwrap();
        let config = tls::listener(&mac.identity(), pc.pinned()).unwrap();
        let mut listener = ServerConnection::new(Arc::new(config)).unwrap();
        let peer = thread::spawn(move || {
            let ended = listener.complete_io(&mut theirs).unwrap_err().kind();
            (ended, listener.peer_certificates().is_some())
        });
        let socket = socket(ours, &ending, LONG);
        let started = Session::start(Connection::Client(tls), socket, mac.pinned(), LONG);
        let end = started.map(drop).unwrap_err();
        assert_eq!(end, End::Ours(CloseReason::Removed));
        let nothing = (io::ErrorKind::UnexpectedEof, false);
        assert_eq!(peer.join().unwrap(), nothing);
    }
}
