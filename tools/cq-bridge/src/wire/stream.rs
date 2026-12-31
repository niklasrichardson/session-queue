//! Reading and writing frames over any stream. The caller sets the time
//! limits: a stream that gives an error when the time is over ends a read or
//! a write.

use std::fmt;
use std::io::{self, Read, Write};

use super::{Broken, CloseReason, Frame, Kind};

/// The length and the type byte.
const HEADER: usize = 5;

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

impl Encoded {
    /// After an error, a part may have been sent: the connection cannot be
    /// used any more.
    pub fn write_to(&self, stream: &mut impl Write) -> io::Result<()> {
        stream.write_all(&self.0)?;
        stream.flush()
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

/// Why there is no frame.
#[derive(Debug)]
pub enum ReadError {
    /// The other side ended the connection between two frames.
    Ended,
    Broken(Broken),
    /// Also when the connection ended inside a frame (`UnexpectedEof`).
    Io(io::Error),
}

impl From<Broken> for ReadError {
    fn from(broken: Broken) -> Self {
        ReadError::Broken(broken)
    }
}

/// Reads the frames of one connection, and never a byte after the frame that
/// it returns. It keeps what it has of a frame, so after an error such as
/// `WouldBlock` or `TimedOut` the next call goes on where this one stopped.
#[derive(Default)]
pub struct Reader {
    header: [u8; HEADER],
    /// Once the header is complete and allowed.
    payload: Option<(Kind, Vec<u8>)>,
    /// How much of the header, or else of the payload, is there.
    got: usize,
    broken: Option<Broken>,
}

impl Reader {
    pub fn new() -> Self {
        Self::default()
    }

    /// A part of a frame is there, so the time limit for one frame runs.
    pub fn started(&self) -> bool {
        self.got > 0 || self.payload.is_some()
    }

    /// The next frame. Memory for the payload is allocated only when the
    /// type is one of `expected` and the length is within the limit of that
    /// type. So before the login, a caller that expects only a `hello` never
    /// holds more than its 4 KiB. Another known type is `bad-order`. After a
    /// broken frame, nothing more is read: each call gives the same error.
    pub fn read(&mut self, stream: &mut impl Read, expected: &[Kind]) -> Result<Frame, ReadError> {
        if let Some(broken) = self.broken {
            return Err(broken.into());
        }
        loop {
            let missing = match &mut self.payload {
                None => &mut self.header[self.got..],
                Some((_, payload)) => &mut payload[self.got..],
            };
            if missing.is_empty() {
                self.got = 0;
                let done = match self.payload.take() {
                    None => self.start_payload(expected).map(|()| None),
                    Some((kind, payload)) => Frame::parse(kind, &payload).map(Some),
                };
                match done {
                    Ok(None) => continue,
                    Ok(Some(frame)) => return Ok(frame),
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
                Ok(n) => self.got += n,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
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
        if !expected.contains(&kind) {
            return Err(Broken {
                reason: CloseReason::BadOrder,
                ..Broken::frame(kind, "it is not expected now")
            });
        }
        // A length that does not fit is over every limit.
        let len = usize::try_from(u32::from_be_bytes([a, b, c, d])).unwrap_or(usize::MAX);
        check_size(kind, len)?;
        self.payload = Some((kind, vec![0; len]));
        Ok(())
    }
}
