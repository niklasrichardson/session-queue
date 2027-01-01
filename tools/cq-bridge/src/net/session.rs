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
    /// A request came that this version cannot answer. No `close` is sent,
    /// because its reasons would say something that is not true.
    NoAnswer,
    /// It broke, or the other side left without a `close`.
    Lost(io::ErrorKind),
}

impl End {
    /// The reason of a `close`, sent or received.
    pub fn reason(&self) -> Option<CloseReason> {
        match self {
            End::Ours(reason) | End::Theirs(reason) => Some(*reason),
            End::Broken(broken) => Some(broken.reason),
            End::Tls(_) | End::NoAnswer | End::Lost(_) => None,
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
            End::NoAnswer => f.write_str("code=no-answer"),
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
                return Err(session.close(end));
            }
        }
        session.socket.frame_done();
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
                self.socket.frame_done();
                Ok(frame)
            }
            Err(ReadError::Broken(broken)) => Err(End::Broken(broken)),
            Err(ReadError::Ended) => Err(End::Lost(io::ErrorKind::UnexpectedEof)),
            Err(ReadError::TimedOut) => Err(self.end_of(io::ErrorKind::TimedOut.into(), over)),
            Err(ReadError::Io(e)) => Err(self.end_of(e, over)),
        }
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
            // Another thread has ended it while it waited for room.
            let ended = self.socket.ending();
            let ended = ended.filter(|_| kind == io::ErrorKind::ConnectionAborted);
            ended.map_or(End::Lost(kind), End::Ours)
        })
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
                Ok(n) if n > 0 => {
                    // It can have come in one record with the frame before.
                    self.1.frame_started();
                    return Ok(n);
                }
                done => return done,
            }
            self.0.complete_io(self.1)?;
        }
    }
}

impl Write for Plain<'_> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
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
