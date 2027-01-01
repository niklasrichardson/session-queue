//! The TCP stream under TLS. It keeps the time limits of `docs/BRIDGE.md`,
//! section 14, whatever the other side does: each read and each write waits
//! only for the time that is left, so a slow peer cannot win time with one
//! byte after the other, also inside a TLS record. And when another thread
//! wants the connection to end, nothing more is read or written but the last
//! words.

use std::io::{self, Read, Write};
use std::net::{Shutdown, TcpStream};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use super::Times;
use super::poll::{For, Found, poll};
use crate::wire::CloseReason;

/// Tells the thread of a connection to end it. The first reason stays.
#[derive(Clone, Debug, Default)]
pub struct Ending(Arc<OnceLock<CloseReason>>);

impl Ending {
    pub fn end(&self, reason: CloseReason) {
        let _ = self.0.set(reason);
    }

    pub fn reason(&self) -> Option<CloseReason> {
        self.0.get().copied()
    }
}

/// Where a TLS record begins and ends in what has arrived. Only the length in
/// the header of each one is looked at.
#[derive(Default)]
struct Records {
    header: [u8; 5],
    /// How much of the header is there.
    filled: usize,
    /// How much of the text after it is missing.
    missing: usize,
    /// When the first byte of a record came that is not complete.
    since: Option<Instant>,
    /// The same for the last one that is complete.
    last: Option<Instant>,
}

impl Records {
    /// How many bytes the record that has begun still needs, as far as is
    /// known.
    fn needs(&self) -> Option<usize> {
        self.since?;
        Some(match self.missing {
            0 => self.header.len() - self.filled,
            missing => missing,
        })
    }

    fn add(&mut self, mut bytes: &[u8], now: Instant) {
        while !bytes.is_empty() {
            self.since.get_or_insert(now);
            let n = if self.missing > 0 {
                let n = self.missing.min(bytes.len());
                self.missing -= n;
                n
            } else {
                let to = &mut self.header[self.filled..];
                let n = to.len().min(bytes.len());
                to[..n].copy_from_slice(&bytes[..n]);
                self.filled += n;
                if self.filled == self.header.len() {
                    let [.., high, low] = self.header;
                    self.missing = u16::from_be_bytes([high, low]).into();
                    self.filled = 0;
                }
                n
            };
            bytes = &bytes[n..];
            if self.filled == 0 && self.missing == 0 {
                self.last = self.since.take();
            }
        }
    }
}

/// The most that is still taken of a frame whose time is over, when this side
/// has come too late to read it: more than any frame with its records.
const MAX_LATE: usize = 256 * 1024;

pub struct Socket {
    tcp: TcpStream,
    ending: Ending,
    /// When the current step must be finished.
    until: Instant,
    /// The reason is said now, so `ending` stops nothing any more.
    is_last: bool,
    /// The most time for one frame.
    frame_time: Duration,
    /// Between two looks at `ending`.
    look: Duration,
    /// When the frame that is being read must be complete. Set at the first
    /// byte that arrives for it, before TLS.
    frame_until: Option<Instant>,
    records: Records,
    /// When the last bytes came.
    arrived: Option<Instant>,
    /// What may be left of `MAX_LATE`. None of it for a frame that began
    /// while this side was waiting for it.
    late: usize,
    /// How many bytes the other side may still send.
    budget: Option<usize>,
}

impl Socket {
    /// `budget` is for the time until the other side is known.
    pub fn new(
        tcp: TcpStream,
        ending: Ending,
        until: Instant,
        times: &Times,
        budget: usize,
    ) -> io::Result<Self> {
        // `poll` waits, and never the read or the write.
        tcp.set_nonblocking(true)?;
        // One small frame and its answer: do not wait for more to send.
        tcp.set_nodelay(true)?;
        Ok(Self {
            tcp,
            ending,
            until,
            is_last: false,
            frame_time: times.frame,
            look: times.look,
            frame_until: None,
            records: Records::default(),
            arrived: None,
            late: 0,
            budget: Some(budget),
        })
    }

    pub fn ending(&self) -> Option<CloseReason> {
        self.ending.reason()
    }

    /// An error when another thread has ended the connection. The last words
    /// are still said.
    pub fn check_ending(&self) -> io::Result<()> {
        if !self.is_last && self.ending.reason().is_some() {
            return Err(io::ErrorKind::ConnectionAborted.into());
        }
        Ok(())
    }

    pub fn set_until(&mut self, until: Instant) {
        self.until = until;
    }

    /// What is written from now on says why the connection ends.
    pub fn last_words(&mut self, until: Instant) {
        self.until = until;
        self.is_last = true;
    }

    /// The other side is known.
    pub fn lift_budget(&mut self) {
        self.budget = None;
    }

    /// The next byte is the first one of a new frame. A part of that frame can
    /// be there already, and its time has begun with that: as text that TLS
    /// has (`has_text`), which is from the last complete record, or in a
    /// record that is not complete.
    pub fn frame_done(&mut self, has_text: bool) {
        // Then the last read has stopped at the end of a record, and more can
        // have come with it.
        let has_stopped = self.records.last < self.arrived;
        let began = if has_text {
            self.records.last
        } else if self.records.since.is_none() && has_stopped && self.has_news() {
            Some(Instant::now())
        } else {
            self.records.since
        };
        self.frame_until = began.map(|at| at + self.frame_time);
        self.late = began.map_or(0, |_| MAX_LATE);
    }

    /// The time for the frame that is being read is over.
    pub fn is_slow(&self) -> bool {
        self.frame_until.is_some_and(|at| at <= Instant::now())
    }

    /// Something has arrived that was not read yet, or the connection has
    /// ended. It does not wait.
    pub fn has_news(&self) -> bool {
        let found = poll(&self.tcp, For::Reading, Duration::ZERO);
        found.map_or(true, |found| found != Found::Nothing)
    }

    /// Nothing more is sent. Take what the other side has sent, for a short
    /// time: closing a socket with unread bytes resets the connection, and
    /// then our last words could be lost.
    pub fn finish(&mut self, until: Instant) {
        const MAX_BYTES: usize = 64 * 1024;
        if self.tcp.shutdown(Shutdown::Write).is_err() {
            return;
        }
        let mut buf = [0; 4096];
        let mut taken = 0;
        while taken < MAX_BYTES {
            let found = left(until).and_then(|l| poll(&self.tcp, For::Reading, l));
            match found.and_then(|_| self.tcp.read(&mut buf)) {
                Ok(0) => return,
                Ok(n) => taken += n,
                Err(e) if is_early(&e) => {}
                Err(_) => return,
            }
        }
    }
}

fn left(until: Instant) -> io::Result<Duration> {
    let left = until.saturating_duration_since(Instant::now());
    if left.is_zero() {
        return Err(io::ErrorKind::TimedOut.into());
    }
    Ok(left)
}

/// Nothing is wrong: wait again.
fn is_early(e: &io::Error) -> bool {
    matches!(
        e.kind(),
        io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
    )
}

impl Read for Socket {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let allowed = self.budget.map_or(buf.len(), |b| b.min(buf.len()));
        if allowed == 0 && !buf.is_empty() {
            return Err(io::ErrorKind::QuotaExceeded.into());
        }
        let n = loop {
            self.check_ending()?;
            let (mut wait, mut most) = (left(self.until)?.min(self.look), allowed);
            let is_late = self.is_slow();
            if is_late {
                // The rest of the frame can have come in time, while this
                // side did something else. So what is there is taken.
                (wait, most) = (Duration::ZERO, allowed.min(self.late));
            } else if let Some(at) = self.frame_until {
                wait = wait.min(at.saturating_duration_since(Instant::now()));
            }
            // Not further than the end of a record that began earlier. So all
            // records of one read began at the same time.
            most = most.min(self.records.needs().unwrap_or(most));
            if is_late && most == 0 {
                return Err(io::ErrorKind::TimedOut.into());
            }
            if poll(&self.tcp, For::Reading, wait)? == Found::Nothing {
                if is_late {
                    return Err(io::ErrorKind::TimedOut.into());
                }
                continue;
            }
            // It can have come during the wait.
            self.check_ending()?;
            match self.tcp.read(&mut buf[..most]) {
                Err(e) if is_early(&e) => {}
                Ok(n) => {
                    if is_late {
                        self.late -= n;
                    }
                    break n;
                }
                Err(e) => return Err(e),
            }
        };
        if n > 0 {
            let now = Instant::now();
            self.arrived = Some(now);
            self.frame_until.get_or_insert(now + self.frame_time);
            self.records.add(&buf[..n], now);
        }
        if let Some(budget) = &mut self.budget {
            *budget -= n;
        }
        Ok(n)
    }
}

impl Write for Socket {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        loop {
            self.check_ending()?;
            let wait = left(self.until)?.min(self.look);
            let found = poll(&self.tcp, For::Writing, wait)?;
            if found == Found::Nothing {
                continue;
            }
            self.check_ending()?;
            match self.tcp.write(buf) {
                // There will be no room: whoever has left does not read.
                Err(e) if found == Found::Ended && e.kind() == io::ErrorKind::WouldBlock => {
                    return Err(io::ErrorKind::ConnectionReset.into());
                }
                Err(e) if is_early(&e) => {}
                done => return done,
            }
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::net::TcpListener;
    use std::thread;

    use super::super::poll::{AFTER, ASKED};
    use super::*;

    const LONG: Duration = Duration::from_secs(60);

    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    /// A socket and the other end of it.
    fn pair(until: Duration, frame: Duration, budget: usize) -> (Socket, TcpStream, Ending) {
        let look = ms(10);
        let times = Times {
            frame,
            look,
            ..Times::default()
        };
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let other = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let (tcp, _) = listener.accept().unwrap();
        let (ending, until) = (Ending::default(), Instant::now() + until);
        let socket = Socket::new(tcp, ending.clone(), until, &times, budget).unwrap();
        (socket, other, ending)
    }

    fn kind(result: io::Result<usize>) -> io::ErrorKind {
        result.unwrap_err().kind()
    }

    #[test]
    fn the_start_of_a_record_is_known_however_it_arrives() {
        let record = |len: u8| [&[23, 3, 3, 0, len][..], &vec![0xFF; len.into()]].concat();
        // The one in the middle has no text.
        let sent = [record(7), record(0), record(200)].concat();
        let ends = [0, 12, 17, 222];
        let start = Instant::now();
        let at = |n: usize| start + Duration::from_secs(n as u64);
        for step in 1..=sent.len() {
            let mut records = Records::default();
            let mut got = 0;
            for bytes in sent.chunks(step) {
                records.add(bytes, at(got));
                got += bytes.len();
                // The first byte of the last record came with this part.
                let begin = *ends.iter().rfind(|e| **e <= got).unwrap();
                let since = (begin < got).then(|| at(begin / step * step));
                assert_eq!(records.since, since, "{step} {got}");
            }
        }
    }

    #[test]
    fn a_silent_peer_gets_the_time_of_the_step() {
        let start = Instant::now();
        let (mut socket, _other, _) = pair(ms(100), LONG, 100);
        let error = kind(socket.read(&mut [0; 9]));
        assert_eq!(error, io::ErrorKind::TimedOut);
        assert!(start.elapsed() >= ms(90) && start.elapsed() < LONG / 2);
        assert!(!socket.is_slow());
    }

    /// One small TLS record after the other, always before the time-out of
    /// one read.
    #[test]
    fn a_drip_does_not_extend_the_time_for_a_frame() {
        let (mut socket, mut other, _) = pair(LONG, ms(300), 1_000_000);
        let drip = thread::spawn(move || {
            while other.write_all(&[0; 5]).is_ok() {
                thread::sleep(ms(5));
            }
        });
        let start = Instant::now();
        let error = loop {
            match socket.read(&mut [0; 5]) {
                Ok(n) => assert!(n > 0),
                Err(e) => break e.kind(),
            }
        };
        assert_eq!(error, io::ErrorKind::TimedOut);
        assert!(socket.is_slow());
        assert!(start.elapsed() >= ms(290) && start.elapsed() < LONG / 2);
        // The next frame has its own time.
        socket.frame_done(false);
        assert!(!socket.is_slow());
        assert!(socket.read(&mut [0; 5]).is_ok());
        drop(socket);
        drip.join().unwrap();
    }

    /// What came while this side was busy is taken, up to a limit, and nothing
    /// is waited for.
    #[test]
    fn a_frame_that_this_side_reads_too_late_is_not_slow() {
        let (mut socket, mut other, _) = pair(LONG, ms(0), 1_000_000);
        other.write_all(&[23, 3, 3, 0, 9]).unwrap();
        socket.read_exact(&mut [0; 5]).unwrap();
        // It began while this side was waiting.
        other.write_all(&[7; 9]).unwrap();
        while !socket.has_news() {}
        assert_eq!(kind(socket.read(&mut [0; 4])), io::ErrorKind::TimedOut);

        socket.frame_done(false);
        assert!(socket.is_slow());
        assert_eq!(socket.read(&mut [0; 4]).unwrap(), 4);
        socket.late = 3;
        assert_eq!(socket.read(&mut [0; 4]).unwrap(), 3);
        assert_eq!(kind(socket.read(&mut [0; 4])), io::ErrorKind::TimedOut);
        socket.late = 9;
        assert_eq!(socket.read(&mut [0; 4]).unwrap(), 2);
        assert_eq!(kind(socket.read(&mut [0; 4])), io::ErrorKind::TimedOut);
    }

    /// It begins in the same record as the one before it, or in the next one.
    #[test]
    fn the_next_frame_begins_with_the_record_that_has_its_start() {
        let (mut socket, mut other, _) = pair(LONG, LONG, 1_000_000);
        // Until `len` bytes are there. They may come in parts, and no read
        // may go past them.
        let mut read = |socket: &mut Socket, bytes: &[u8], len: usize| {
            other.write_all(bytes).unwrap();
            let before = Instant::now();
            let mut n = 0;
            while n < len {
                while !socket.has_news() {}
                n += socket.read(&mut [0; 99]).unwrap();
            }
            assert_eq!(n, len);
            thread::sleep(ms(20));
            (before, Instant::now())
        };
        let (before, after) = read(&mut socket, &[23, 3, 3, 0, 9, 7], 6);
        read(&mut socket, &[7; 5], 5);
        read(&mut socket, &[7; 3], 3);
        socket.frame_done(true);
        let until = socket.frame_until.unwrap();
        assert!(before + LONG <= until && until < after + LONG);

        // The next record is there, and it has not begun with this one.
        read(&mut socket, &[23, 3, 3, 0, 9, 7], 6);
        let (before, _) = read(&mut socket, &[&[7; 8][..], &[23, 3, 3, 0, 9]].concat(), 8);
        while !socket.has_news() {}
        socket.frame_done(false);
        assert!(socket.frame_until.unwrap() >= before + LONG);

        // Nothing is there after the last one.
        socket.read_exact(&mut [0; 5]).unwrap();
        read(&mut socket, &[7; 9], 9);
        socket.frame_done(false);
        assert_eq!(socket.frame_until, None);
    }

    #[test]
    fn a_peer_that_does_not_read_gets_the_time_of_the_step() {
        let (mut socket, _other, _) = pair(ms(300), LONG, 100);
        let start = Instant::now();
        let error = loop {
            match socket.write(&[0; 65536]) {
                Ok(n) => assert!(n > 0),
                Err(e) => break e.kind(),
            }
        };
        assert_eq!(error, io::ErrorKind::TimedOut);
        assert!(start.elapsed() < LONG / 2);
    }

    /// Write until the other side must read first.
    fn fill(socket: &mut Socket) {
        loop {
            socket.set_until(Instant::now() + ms(300));
            if socket.write(&[0; 65536]).is_err() {
                break;
            }
        }
        socket.set_until(Instant::now() + ms(500));
    }

    /// Write until an error, and count the writes before it: a system can
    /// find more room also when the other side reads nothing.
    fn write_on(socket: &mut Socket) -> (usize, io::ErrorKind) {
        let mut written = 0;
        loop {
            match socket.write(&[0; 65536]) {
                Ok(n) => {
                    assert!(n > 0);
                    written += 1;
                }
                Err(e) => return (written, e.kind()),
            }
        }
    }

    /// It sends nothing more and does not read, and Windows then says at once
    /// that something has happened, again and again.
    #[test]
    fn a_wait_for_room_is_no_busy_loop_when_the_other_side_has_finished() {
        let (mut socket, other, _) = pair(LONG, LONG, 100);
        fill(&mut socket);
        other.shutdown(Shutdown::Write).unwrap();
        if cfg!(windows) {
            socket.set_until(Instant::now() + LONG);
        }
        let before = ASKED.get();
        let (written, error) = write_on(&mut socket);
        // One for each write, and the others have waited.
        let asked = ASKED.get() - before - written;
        assert!(asked < 100, "{asked}");
        if cfg!(windows) {
            assert_eq!(error, io::ErrorKind::ConnectionReset);
        } else {
            let kinds = [io::ErrorKind::ConnectionReset, io::ErrorKind::TimedOut];
            assert!(kinds.contains(&error), "{error:?}");
        }
    }

    #[test]
    fn another_thread_ends_a_write_that_waits_but_not_the_last_one() {
        let (mut socket, _other, ending) = pair(LONG, LONG, 100);
        fill(&mut socket);
        socket.set_until(Instant::now() + LONG);
        let start = Instant::now();
        let end = thread::spawn(move || {
            thread::sleep(ms(30));
            ending.end(CloseReason::Removed);
        });
        let (_, error) = write_on(&mut socket);
        assert_eq!(error, io::ErrorKind::ConnectionAborted);
        assert!(start.elapsed() < LONG / 2);
        end.join().unwrap();
        // The other side could still read in time.
        socket.last_words(Instant::now() + ms(100));
        assert_eq!(write_on(&mut socket).1, io::ErrorKind::TimedOut);
    }

    #[test]
    fn nothing_but_the_last_words_is_written_after_the_end() {
        let (mut socket, mut other, ending) = pair(LONG, LONG, 100);
        ending.end(CloseReason::Removed);
        let error = kind(socket.write(b"more"));
        assert_eq!(error, io::ErrorKind::ConnectionAborted);
        socket.last_words(Instant::now() + LONG);
        socket.write_all(b"bye").unwrap();
        drop(socket);
        let mut got = Vec::new();
        other.read_to_end(&mut got).unwrap();
        assert_eq!(got, b"bye");
    }

    /// The socket is ready at the moment that another thread ends it.
    #[test]
    fn an_end_during_the_wait_counts_before_the_read_or_the_write() {
        let (mut socket, mut other, ending) = pair(LONG, LONG, 100);
        other.write_all(b"more").unwrap();
        while !socket.has_news() {}
        let end = ending.clone();
        AFTER.set(Some(Box::new(move || end.end(CloseReason::Removed))));
        let error = kind(socket.read(&mut [0; 9]));
        assert_eq!(error, io::ErrorKind::ConnectionAborted);
        assert_eq!(ending.reason(), Some(CloseReason::Removed));

        let (mut socket, mut other, ending) = pair(LONG, LONG, 100);
        AFTER.set(Some(Box::new(move || ending.end(CloseReason::Removed))));
        let error = kind(socket.write(b"more"));
        assert_eq!(error, io::ErrorKind::ConnectionAborted);
        // The last words do not stop for it.
        socket.last_words(Instant::now() + LONG);
        socket.write_all(b"bye").unwrap();
        drop(socket);
        let mut got = Vec::new();
        other.read_to_end(&mut got).unwrap();
        assert_eq!(got, b"bye");
    }

    #[test]
    fn nothing_is_read_over_the_budget() {
        let (mut socket, mut other, _) = pair(LONG, LONG, 10);
        other.write_all(&[7; 30]).unwrap();
        let mut got = 0;
        let error = loop {
            match socket.read(&mut [0; 20]) {
                Ok(n) => got += n,
                Err(e) => break e.kind(),
            }
        };
        assert_eq!((got, error), (10, io::ErrorKind::QuotaExceeded));
        socket.lift_budget();
        assert!(socket.read(&mut [0; 20]).is_ok());
    }

    #[test]
    fn another_thread_ends_a_read_but_not_the_last_write() {
        let (mut socket, mut other, ending) = pair(LONG, LONG, 100);
        let end = thread::spawn(move || {
            thread::sleep(ms(30));
            ending.end(CloseReason::Removed);
            ending.end(CloseReason::Idle);
            ending
        });
        let start = Instant::now();
        let error = kind(socket.read(&mut [0; 9]));
        assert_eq!(error, io::ErrorKind::ConnectionAborted);
        assert!(start.elapsed() < LONG / 2);
        assert_eq!(end.join().unwrap().reason(), Some(CloseReason::Removed));
        socket.last_words(Instant::now() + LONG);
        socket.write_all(b"bye").unwrap();
        // The other side still sends, and gets the last words all the same.
        other.write_all(&[0; 1000]).unwrap();
        socket.finish(Instant::now() + ms(50));
        drop(socket);
        let mut got = [0; 3];
        other.read_exact(&mut got).unwrap();
        assert_eq!(&got, b"bye");
    }

    /// On Windows, the time-out of a socket can fail at this moment.
    #[test]
    fn nothing_is_lost_when_bytes_arrive_as_a_wait_ends() {
        let (mut socket, mut other, _) = pair(LONG, LONG, 1_000_000);
        socket.look = ms(1);
        let send = thread::spawn(move || {
            for n in 0..200u8 {
                thread::sleep(ms(1));
                other.write_all(&[n]).unwrap();
            }
        });
        for n in 0..200 {
            let mut byte = [0];
            socket.read_exact(&mut byte).unwrap();
            assert_eq!(byte, [n]);
        }
        send.join().unwrap();
    }

    #[test]
    fn news_are_bytes_or_the_end_of_the_connection() {
        let (mut socket, mut other, _) = pair(LONG, LONG, 100);
        let wait_for_news = |socket: &Socket| {
            while !socket.has_news() {
                thread::sleep(ms(1));
            }
        };
        assert!(!socket.has_news());
        other.write_all(b"x").unwrap();
        wait_for_news(&socket);
        assert_eq!(socket.read(&mut [0; 9]).unwrap(), 1);
        assert!(!socket.has_news());
        drop(other);
        wait_for_news(&socket);
    }
}
