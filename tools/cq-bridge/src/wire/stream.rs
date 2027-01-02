//! Reading and writing frames over any stream, within a time limit.
//!
//! The `Deadline` is checked after each partial read or write of the stream,
//! so a side that sends or takes one byte at a time cannot extend it. It
//! cannot end a read or a write that blocks: for that, the caller sets the
//! time-out of the socket to the time that is left, before each call. A
//! blocked one can still end late, by that time-out, because it began later
//! than the call. A socket that sets its time-out again before each read and
//! write, and gives `TimedOut` when no time is left, keeps exactly to the
//! deadline. Under TLS it must do so: one read there goes on until a whole
//! record has arrived, however many reads of the socket that takes.

use std::fmt;
use std::io::{self, Read, Write};
use std::time::{Duration, Instant};

use super::{Broken, CloseReason, Frame, Kind};

/// The length and the type byte.
const HEADER: usize = 5;

/// The most time for one frame: to read it, from its first byte, or to write
/// it, from before the first write.
pub const FRAME_TIME: Duration = Duration::from_secs(10);

/// When a read or a write must be finished.
#[derive(Clone, Copy)]
pub struct Deadline<'a> {
    at: Instant,
    now: &'a dyn Fn() -> Instant,
}

impl Deadline<'static> {
    /// `time` from now.
    pub fn after(time: Duration) -> Self {
        Self::with_clock(time, &Instant::now)
    }
}

impl<'a> Deadline<'a> {
    /// For a test, which can move the clock.
    pub fn with_clock(time: Duration, now: &'a dyn Fn() -> Instant) -> Self {
        Self {
            at: now() + time,
            now,
        }
    }

    /// The time that is left, for the time-out of the socket. `None` when the
    /// time is over.
    pub fn left(&self) -> Option<Duration> {
        let left = self.at.saturating_duration_since((self.now)());
        (!left.is_zero()).then_some(left)
    }
}

/// The time-out of a socket, by the name that the system gives it.
fn is_time_out(e: &io::Error) -> bool {
    matches!(
        e.kind(),
        io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
    )
}

/// A complete frame that every reader accepts, ready to be sent. Make it
/// before anything is written down about the sending, because `encode` can
/// fail and `write_to` only fails with the stream.
#[derive(Clone, PartialEq, Eq)]
pub struct Encoded(Vec<u8>);

impl Frame {
    /// An error when `Reader` would refuse the frame.
    pub fn encode(&self) -> Result<Encoded, Broken> {
        let (kind, payload) = (self.kind(), self.payload());
        let len = check_size(kind, payload.len())?;
        if Frame::parse(kind, &payload)? != *self {
            return Err(Broken::frame(kind, "it would be read as another one"));
        }
        let mut bytes = Vec::with_capacity(HEADER + payload.len());
        bytes.extend(len.to_be_bytes());
        bytes.push(kind as u8);
        bytes.extend(payload);
        Ok(Encoded(bytes))
    }
}

/// Why a frame was not written. A part may have been sent, so the connection
/// cannot be used any more.
#[derive(Debug)]
pub enum WriteError {
    /// The deadline has passed, or the socket gave a time-out.
    TimedOut,
    Io(io::Error),
}

impl Encoded {
    /// `deadline` is at most `FRAME_TIME` from now.
    pub fn write_to(&self, stream: &mut impl Write, deadline: &Deadline) -> Result<(), WriteError> {
        let mut rest = &self.0[..];
        let mut flushed = false;
        loop {
            if deadline.left().is_none() {
                return Err(WriteError::TimedOut);
            }
            if flushed {
                return Ok(());
            }
            let done = if rest.is_empty() {
                stream.flush().map(|()| flushed = true)
            } else {
                match stream.write(rest) {
                    Ok(0) => Err(io::ErrorKind::WriteZero.into()),
                    Ok(n) => {
                        rest = &rest[n..];
                        Ok(())
                    }
                    Err(e) => Err(e),
                }
            };
            match done {
                Ok(()) => {}
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) if is_time_out(&e) => return Err(WriteError::TimedOut),
                Err(e) => return Err(WriteError::Io(e)),
            }
        }
    }
}

/// Without the content.
impl fmt::Debug for Encoded {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Encoded({} bytes)", self.0.len())
    }
}

/// `len` as it is in the header, when it is within the limit of the type.
fn check_size(kind: Kind, len: usize) -> Result<u32, Broken> {
    u32::try_from(len)
        .ok()
        .filter(|_| len <= kind.limit())
        .ok_or(Broken {
            reason: CloseReason::TooLarge,
            ..Broken::frame(kind, "the payload is larger than its limit")
        })
}

fn check_expected(kind: Kind, expected: &[Kind]) -> Result<(), Broken> {
    if expected.contains(&kind) {
        return Ok(());
    }
    Err(Broken {
        reason: CloseReason::BadOrder,
        ..Broken::frame(kind, "it is not expected now")
    })
}

/// Why there is no frame.
#[derive(Debug)]
pub enum ReadError {
    /// The other side ended the connection between two frames.
    Ended,
    Broken(Broken),
    /// The deadline, or the time for this frame, has passed. A close is then
    /// for `slow` when a frame was `started`.
    TimedOut,
    /// Also when the connection ended inside a frame (`UnexpectedEof`), and
    /// for a time-out of the socket before the deadline.
    Io(io::Error),
}

impl From<Broken> for ReadError {
    fn from(broken: Broken) -> Self {
        ReadError::Broken(broken)
    }
}

/// Reads the frames of one connection, and never a byte after the frame that
/// it returns. It keeps what it has of a frame, so after a time-out of the
/// socket the next call goes on where this one stopped.
#[derive(Default)]
pub struct Reader {
    header: [u8; HEADER],
    /// Once the header is complete and allowed.
    payload: Option<(Kind, Vec<u8>)>,
    /// How much of the header, or else of the payload, is there.
    got: usize,
    /// When this frame must be complete. Set at its first byte.
    until: Option<Instant>,
    broken: Option<Broken>,
    /// Of the last frame.
    size: usize,
}

impl Reader {
    pub fn new() -> Self {
        Self::default()
    }

    /// A part of a frame is there, so the time limit for one frame runs.
    pub fn started(&self) -> bool {
        self.until.is_some()
    }

    /// The bytes of the last complete frame, with its header.
    pub fn size(&self) -> usize {
        self.size
    }

    /// The time that is left for a call with this deadline, for the time-out
    /// of the socket: at most the rest of `FRAME_TIME` once a frame has
    /// started. `None` when the time is over.
    pub fn time_left(&self, deadline: &Deadline) -> Option<Duration> {
        let at = self.until.map_or(deadline.at, |t| t.min(deadline.at));
        Deadline { at, ..*deadline }.left()
    }

    /// The next frame, before `deadline` and within `FRAME_TIME` from its
    /// first byte. While no frame has started, the time-out of the socket
    /// should be `FRAME_TIME` or less, also when the deadline is further
    /// away: it stays the same when the first byte arrives. Memory for the payload is allocated only when the
    /// type is one of `expected` and the length is within the limit of that
    /// type. So before the login, a caller that expects only a `hello` never
    /// holds more than its 4 KiB. Another known type is `bad-order`. After a
    /// broken frame, nothing more is read: each call gives the same error.
    pub fn read(
        &mut self,
        stream: &mut impl Read,
        expected: &[Kind],
        deadline: &Deadline,
    ) -> Result<Frame, ReadError> {
        // The last call may have expected something else.
        if let Some((kind, _)) = self.payload
            && self.broken.is_none()
        {
            self.broken = check_expected(kind, expected).err();
        }
        if let Some(broken) = self.broken {
            return Err(broken.into());
        }
        loop {
            if self.time_left(deadline).is_none() {
                return Err(ReadError::TimedOut);
            }
            let missing = match &mut self.payload {
                None => &mut self.header[self.got..],
                Some((_, payload)) => &mut payload[self.got..],
            };
            if missing.is_empty() {
                self.got = 0;
                let done = match self.payload.take() {
                    None => self.start_payload(expected).map(|()| None),
                    Some((kind, payload)) => {
                        self.size = HEADER + payload.len();
                        Frame::parse(kind, &payload).map(Some)
                    }
                };
                match done {
                    Ok(None) => continue,
                    Ok(Some(frame)) => {
                        self.until = None;
                        return Ok(frame);
                    }
                    Err(broken) => {
                        self.broken = Some(broken);
                        return Err(broken.into());
                    }
                }
            }
            match stream.read(missing) {
                Ok(0) if self.started() => {
                    return Err(ReadError::Io(io::ErrorKind::UnexpectedEof.into()));
                }
                Ok(0) => return Err(ReadError::Ended),
                Ok(n) => {
                    self.got += n;
                    self.until
                        .get_or_insert_with(|| (deadline.now)() + FRAME_TIME);
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) if is_time_out(&e) && self.time_left(deadline).is_none() => {
                    return Err(ReadError::TimedOut);
                }
                Err(e) => return Err(ReadError::Io(e)),
            }
        }
    }

    /// Check the header, then allocate.
    fn start_payload(&mut self, expected: &[Kind]) -> Result<(), Broken> {
        let [a, b, c, d, kind] = self.header;
        let kind = Kind::of(kind).ok_or(Broken {
            reason: CloseReason::BadFrame,
            kind: None,
            field: None,
            problem: "the type is not known",
        })?;
        check_expected(kind, expected)?;
        // A length that does not fit is over every limit.
        let len = usize::try_from(u32::from_be_bytes([a, b, c, d])).unwrap_or(usize::MAX);
        check_size(kind, len)?;
        self.payload = Some((kind, vec![0; len]));
        Ok(())
    }
}
