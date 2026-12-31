//! A fuzz test of the reader. It runs in the normal tests, with the same
//! cases each time. For other or more cases:
//!
//! ```text
//! CQ_BRIDGE_FUZZ_SEED=7 CQ_BRIDGE_FUZZ_CASES=5000000 cargo test -p cq-bridge fuzz
//! ```
//!
//! A failure prints the seed of its case. With that seed and one case, only
//! that case runs.

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::io::{self, Read};

use serde_json::Value;

use super::stream::{Deadline, FRAME_TIME, ReadError, Reader};
use super::tests::{bytes, frames, raw};
use super::*;

const SEED: u64 = 157;
const CASES: u64 = 10_000;

/// Remembers the largest piece of memory that this thread asked for.
struct Counting;

thread_local! {
    static LARGEST: Cell<usize> = const { Cell::new(0) };
}

fn count(size: usize) {
    let _ = LARGEST.try_with(|l| l.set(l.get().max(size)));
}

// SAFETY: every call goes on to the system's allocator unchanged.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        count(layout.size());
        unsafe { System.alloc(layout) }
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        count(layout.size());
        unsafe { System.alloc_zeroed(layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, size: usize) -> *mut u8 {
        count(size);
        unsafe { System.realloc(ptr, layout, size) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe { System.dealloc(ptr, layout) }
    }
}

#[global_allocator]
static ALLOCATOR: Counting = Counting;

/// The largest piece of memory that `run` asks for.
fn largest<T>(run: impl FnOnce() -> T) -> (T, usize) {
    LARGEST.set(0);
    let done = run();
    (done, LARGEST.get())
}

/// SplitMix64.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    /// From 0 to `n - 1`.
    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }

    fn one_in(&mut self, n: usize) -> bool {
        self.below(n) == 0
    }

    fn pick<T: Copy>(&mut self, from: &[T]) -> T {
        from[self.below(from.len())]
    }
}

/// Prints the seed of the case when it panics.
struct Case(u64);

impl Drop for Case {
    fn drop(&mut self) {
        if std::thread::panicking() {
            eprintln!(
                "failed: run it alone with CQ_BRIDGE_FUZZ_SEED={} CQ_BRIDGE_FUZZ_CASES=1",
                self.0
            );
        }
    }
}

fn setting(name: &str, default: u64) -> u64 {
    match std::env::var(name) {
        Ok(text) => text
            .parse()
            .unwrap_or_else(|_| panic!("{name} is not a number")),
        Err(_) => default,
    }
}

/// Run `case` with its own random numbers, many times.
fn fuzz(case: impl Fn(&mut Rng)) {
    let seed = setting("CQ_BRIDGE_FUZZ_SEED", SEED);
    for i in 0..setting("CQ_BRIDGE_FUZZ_CASES", CASES) {
        let seed = seed.wrapping_add(i);
        let _case = Case(seed);
        case(&mut Rng(seed));
    }
}

/// Gives its bytes in pieces of any size, with an error in between.
struct Pieces<'a> {
    rest: &'a [u8],
    rng: Rng,
}

impl Read for Pieces<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.rng.one_in(8) {
            return Err(self
                .rng
                .pick(&[
                    io::ErrorKind::WouldBlock,
                    io::ErrorKind::TimedOut,
                    io::ErrorKind::Interrupted,
                ])
                .into());
        }
        let most = self.rng.pick(&[1, 7, 1000, usize::MAX]);
        let len = buf.len().min(most);
        self.rest.read(&mut buf[..len])
    }
}

/// Every frame in `bytes`, the broken one that the reader stopped at, and how
/// many bytes it took. Checks that a broken frame stays the last one, and how much memory
/// each call asks for.
fn read_all(bytes: &[u8], rng: &mut Rng) -> (Vec<Frame>, Option<Broken>, usize) {
    let mut stream = Pieces {
        rest: bytes,
        rng: Rng(rng.next()),
    };
    let deadline = Deadline::after(FRAME_TIME);
    let mut reader = Reader::new();
    let mut found = Vec::new();
    loop {
        let (read, memory) = largest(|| reader.read(&mut stream, &Kind::ALL, &deadline));
        let taken = bytes.len() - stream.rest.len();
        // The JSON reader can double a buffer for a text with escapes.
        assert!(memory <= 2 * Kind::Message.limit(), "{memory} bytes");
        match read {
            Ok(frame) => found.push(frame),
            Err(ReadError::Ended) => {
                assert_eq!(taken, bytes.len());
                return (found, None, taken);
            }
            Err(ReadError::Broken(broken)) => {
                match reader.read(&mut stream, &Kind::ALL, &deadline) {
                    Err(ReadError::Broken(again)) => assert_eq!(again, broken),
                    other => panic!("it went on: {other:?}"),
                }
                assert_eq!(bytes.len() - stream.rest.len(), taken);
                return (found, Some(broken), taken);
            }
            Err(ReadError::Io(e)) if e.kind() == io::ErrorKind::UnexpectedEof => {
                assert_eq!(taken, bytes.len());
                return (found, None, taken);
            }
            // One of the errors in between.
            Err(ReadError::Io(_)) => {}
            Err(ReadError::TimedOut) => panic!("one stream took 10 seconds"),
        }
    }
}

/// Text with characters that JSON or a log treats in a special way.
fn text(rng: &mut Rng, max: usize) -> String {
    let len = rng.below(max + 1);
    (0..len)
        .map(|_| {
            rng.pick(&[
                'a', 'b', '-', '0', ' ', '"', '\\', '/', '{', '}', '[', ',', ':', '\0', '\u{1}',
                '\n', '\u{7F}', 'é', '\u{2028}', '\u{FEFF}', '\u{FFFF}', '😀',
            ])
        })
        .collect()
}

/// A valid frame. The texts of a message are at random.
fn valid(rng: &mut Rng) -> Frame {
    let mut frames = frames();
    let mut frame = frames.swap_remove(rng.below(frames.len()));
    match &mut frame {
        Frame::Message(m) => {
            let long = if rng.one_in(50) { 20_000 } else { 40 };
            m.subject = text(rng, 40);
            m.body = text(rng, long);
            if rng.one_in(4) {
                m.from = text(rng, 40);
                m.to = text(rng, 40);
                m.hops = rng.next() as i64;
            }
        }
        Frame::Control(c) => c.from = text(rng, 40),
        Frame::Hello(h) => h.protocol = rng.next() as i64,
        _ => {}
    }
    frame
}

/// The fields of a payload, each with its value as JSON.
type Parts = Vec<(String, String)>;

fn parts(frame: &Frame) -> Parts {
    let object: Value = serde_json::from_slice(&frame.payload()).unwrap();
    let object = object.as_object().unwrap();
    object
        .iter()
        .map(|(name, value)| (json(name, false), value.to_string()))
        .collect()
}

/// `name` as JSON, or with every character as `\u`.
fn json(name: &str, escaped: bool) -> String {
    if escaped {
        let units = name.encode_utf16().map(|u| format!("\\u{u:04x}"));
        format!("\"{}\"", units.collect::<String>())
    } else {
        Value::from(name).to_string()
    }
}

/// The parts as an object, in any order and with any space between them.
fn join(mut parts: Parts, rng: &mut Rng) -> String {
    let mut out = "{".to_owned();
    let space = |out: &mut String, rng: &mut Rng| {
        if rng.one_in(4) {
            out.push(rng.pick(&[' ', '\n', '\r', '\t']));
        }
    };
    while !parts.is_empty() {
        let (name, value) = parts.swap_remove(rng.below(parts.len()));
        for piece in [&name, ":", &value, ","] {
            space(&mut out, rng);
            out.push_str(piece);
        }
    }
    if out.ends_with(',') {
        out.pop();
    }
    space(&mut out, rng);
    out.push('}');
    out
}

/// Frames in any valid form are read, one after the other.
#[test]
fn valid_frames_are_read_in_any_form() {
    fuzz(|rng| {
        let mut stream = Vec::new();
        let mut sent = Vec::new();
        for _ in 0..=rng.below(3) {
            let frame = valid(rng);
            let mut parts = parts(&frame);
            for (name, _) in &mut parts {
                if rng.one_in(4) {
                    let plain: String = serde_json::from_str(name).unwrap();
                    *name = json(&plain, true);
                }
            }
            let payload = join(parts, rng);
            // The escapes can make a small payload too large.
            if payload.len() <= frame.kind().limit() {
                stream.extend(raw(frame.kind() as u8, payload.as_bytes()));
                sent.push(frame);
            }
        }
        let (found, broken, _) = read_all(&stream, rng);
        assert_eq!(broken, None);
        assert!(found == sent, "another frame was read");
    });
}

/// One thing is wrong with the payload, so it must be refused, whatever else
/// it holds.
fn spoil(frame: &Frame, rng: &mut Rng) -> Vec<u8> {
    let mut parts = parts(frame);
    // The last ways need a field.
    match rng.below(if parts.is_empty() { 4 } else { 9 }) {
        0 => {
            // Unknown field.
            let name = rng.pick(&[
                "from_session_id",
                "from_host_session_id",
                "parent",
                "path",
                "",
                "Type",
                "type ",
                "transfer-id",
            ]);
            let value = rng.pick(&["null", "1", "\"x\"", "[]", "{\"a\":[1]}"]);
            parts.push((json(name, rng.one_in(2)), value.to_owned()));
        }
        1 => {
            // Something before or after the object.
            let mut payload = join(parts, rng).into_bytes();
            let extra = rng.pick(&[&b" "[..], b"\n", b"\0", b"{}", b"x", b"\xEF\xBB\xBF", b","]);
            let at = if rng.one_in(2) { 0 } else { payload.len() };
            payload.splice(at..at, extra.iter().copied());
            return payload;
        }
        2 => {
            // Cut short.
            let mut payload = join(parts, rng).into_bytes();
            payload.truncate(rng.below(payload.len()));
            return payload;
        }
        3 => {
            // Larger than the limit.
            let mut payload = join(parts, rng).into_bytes();
            let len = frame.kind().limit() + 1 + rng.below(100);
            if payload.len() < len {
                let missing = len - payload.len();
                payload.splice(1..1, std::iter::repeat_n(b' ', missing));
            }
            return payload;
        }
        4 => {
            // A field is missing. Only the code of `applied` may be.
            let applied = parts.iter().any(|(_, value)| value == "\"applied\"");
            parts.retain(|(name, _)| !(applied && name == "\"code\""));
            parts.remove(rng.below(parts.len()));
        }
        5 => {
            // A field is there twice.
            let (name, value) = parts[rng.below(parts.len())].clone();
            let plain: String = serde_json::from_str(&name).unwrap();
            parts.push((json(&plain, rng.one_in(2)), value));
        }
        6 => {
            // Another type, or another form of a number.
            let at = rng.below(parts.len());
            let deep = "[".repeat(rng.below(1500)) + "{\"a\":";
            let is_text = parts[at].1.starts_with('"');
            parts[at].1 = match rng.below(12) {
                0 if is_text => "1".to_owned(),
                0 => "\"1\"".to_owned(),
                1 => deep,
                n => [
                    "null", "true", "1.0", "1e0", "-0", "01", "1e999", "[1]", "{}", "NaN",
                ][n - 2]
                    .to_owned(),
            };
        }
        7 => {
            // Something that no JSON string can have.
            let texts: Vec<usize> = (0..parts.len())
                .filter(|i| parts[*i].1.starts_with('"'))
                .collect();
            let at = rng.pick(&texts);
            let bad = rng.pick(&["\n", "\0", "\\x", "\\u12g", "\\ud800", "\""]);
            parts[at].1.insert_str(1, bad);
        }
        _ => {
            // Not UTF-8, in the first field or in its name.
            let mut payload = join(parts, rng).into_bytes();
            let at = payload.iter().position(|b| *b == b'"').unwrap() + 1;
            let bad = rng.pick(&[&b"\xFF"[..], b"\xC3", b"\xC0\x80", b"\xED\xA0\x80"]);
            payload.splice(at..at, bad.iter().copied());
            return payload;
        }
    }
    join(parts, rng).into_bytes()
}

#[test]
fn a_frame_with_one_thing_wrong_is_refused() {
    fuzz(|rng| {
        let frame = valid(rng);
        let payload = spoil(&frame, rng);
        let before = valid(rng);
        let mut stream = bytes(&before);
        let start = stream.len();
        stream.extend(raw(frame.kind() as u8, &payload));
        let end = stream.len();
        stream.extend(bytes(&Frame::Ping));
        let (found, broken, taken) = read_all(&stream, rng);
        assert!(
            found == [before],
            "{} frames were read: {:?}",
            found.len(),
            String::from_utf8_lossy(&payload)
        );
        let too_large = payload.len() > frame.kind().limit();
        let (reason, stop) = match too_large {
            true => (CloseReason::TooLarge, start + 5),
            false => (CloseReason::BadFrame, end),
        };
        assert_eq!(broken.map(|b| b.reason), Some(reason));
        assert_eq!(taken, stop);
    });
}

/// Bytes at random, and valid frames with bytes changed. What is accepted
/// must say the same when it is written again, so nothing was ignored.
#[test]
fn any_bytes_are_refused_or_read_completely() {
    let accepted = Cell::new(0);
    fuzz(|rng| {
        let mut stream = Vec::new();
        if rng.one_in(4) {
            let len = rng.below(300);
            stream.extend((0..len).map(|_| rng.next() as u8));
            // Often with a type and a length that are possible.
            if len > 5 && !rng.one_in(3) {
                stream[..4].copy_from_slice(&(rng.below(len) as u32).to_be_bytes());
                stream[4] = 1 + rng.below(8) as u8;
            }
        } else {
            for _ in 0..=rng.below(2) {
                stream.extend(bytes(&valid(rng)));
            }
            for _ in 0..=rng.below(4) {
                let at = rng.below(stream.len());
                let byte = match rng.below(3) {
                    0 => rng.next() as u8,
                    1 => rng.pick(b"{}[]\",:\\ 0-.eEu\x00\x1F\x7F\x80\xFF"),
                    _ => stream[rng.below(stream.len())],
                };
                match rng.below(4) {
                    0 => stream.insert(at, byte),
                    1 if stream.len() > 1 => drop(stream.remove(at)),
                    2 => stream[at] ^= 1 << rng.below(8),
                    _ => stream[at] = byte,
                }
            }
        }
        let (found, _, taken) = read_all(&stream, rng);
        assert!(taken <= stream.len());
        let mut rest = &stream[..];
        for frame in &found {
            let len = u32::from_be_bytes(rest[..4].try_into().unwrap()) as usize;
            let payload: Value = serde_json::from_slice(&rest[5..5 + len]).unwrap();
            rest = &rest[5 + len..];
            let again: Value = serde_json::from_slice(&bytes(frame)[5..]).unwrap();
            assert!(payload == again, "a field was lost or changed");
        }
        accepted.set(accepted.get() + found.len());
    });
    if setting("CQ_BRIDGE_FUZZ_CASES", CASES) >= CASES {
        assert!(accepted.get() > 1000, "only {} frames", accepted.get());
    }
}

/// The length and the type are checked before any memory is asked for.
#[test]
fn a_refused_header_allocates_nothing() {
    fuzz(|rng| {
        let limit = |kind| Kind::of(kind).map(Kind::limit);
        let kind = rng.below(12) as u8;
        let len = match rng.below(3) {
            0 => rng.next() as u32,
            1 => u32::MAX,
            _ => limit(kind).unwrap_or(0) as u32 + rng.below(3) as u32,
        };
        let expected = &Kind::ALL[..rng.below(9)];
        let mut header = [0; 5];
        header[..4].copy_from_slice(&len.to_be_bytes());
        header[4] = kind;
        // It never ends, as a side that goes on sending.
        let mut stream = header.chain(io::repeat(b' '));
        let mut reader = Reader::new();
        let deadline = Deadline::after(FRAME_TIME);
        let (read, memory) = largest(|| reader.read(&mut stream, expected, &deadline));
        let Err(ReadError::Broken(broken)) = read else {
            panic!("spaces were read as a frame");
        };
        let reason = match Kind::of(kind) {
            None => CloseReason::BadFrame,
            Some(kind) if !expected.contains(&kind) => CloseReason::BadOrder,
            Some(kind) if len as usize > kind.limit() => CloseReason::TooLarge,
            Some(kind) => {
                assert!(memory <= kind.limit(), "{memory} bytes");
                assert_eq!(broken.reason, CloseReason::BadFrame);
                return;
            }
        };
        assert_eq!((broken.reason, memory), (reason, 0));
    });
}
