//! The rules of section 6, one by one. `fuzz` tries many frames at random.

use std::cell::Cell;
use std::io::{self, Read, Write};
use std::time::{Duration, Instant};

use cq::bridge::values::Digest;
use serde_json::{Value, json};

use super::stream::{Deadline, FRAME_TIME, ReadError, Reader, WriteError};
use super::*;

const TRANSFER: &str = "5b0c1a52e4c94f0d8a6be3b1f9d2c847";
const OTHER_TRANSFER: &str = "0c6d2f9be7514a38925fd4a1c83be670";
const ORIGINAL: &str = "20261231T101500Z-queue-admin-3f9a";
const QUEUED: &str = "2026-12-31T10:15:00Z";
const TASK_DIGEST: &str = "94ffdcc2e4356c75ddd4cb94d3654aa4f064a708087dbe67ea90ff2562ec98d6";

fn value<T: TryFrom<String, Error = String>>(s: &str) -> T {
    T::try_from(s.to_owned()).expect("a valid value")
}

/// The first test value of section 6.8.
fn task() -> Message {
    Message {
        transfer_id: value(TRANSFER),
        kind: MsgType::Task,
        from: "queue-admin".into(),
        to: "admin".into(),
        subject: "Review the diff".into(),
        body: "Please review branch feat/x.".into(),
        hops: 0,
        status: None,
        reply_to: None,
        original_id: ORIGINAL.into(),
        created: value(QUEUED),
        queued_at: value(QUEUED),
    }
}

fn result() -> Message {
    Message {
        kind: MsgType::Result,
        from: "admin".into(),
        to: "queue-admin".into(),
        subject: "Re: Review the diff".into(),
        body: "No findings.".into(),
        hops: 1,
        status: Some(Status::Ok),
        reply_to: Some(value(TRANSFER)),
        original_id: "20261231T102000Z-admin-0a1b".into(),
        queued_at: value("2026-12-31T10:20:00Z"),
        ..task()
    }
}

/// The second test value of section 6.8.
fn stop() -> Control {
    Control {
        transfer_id: value(TRANSFER),
        command: Command::Stop,
        from: "queue-admin".into(),
        target: Some("builder".into()),
        queued_at: value(QUEUED),
    }
}

fn query(kind: QueryKind) -> Query {
    Query {
        transfer_id: value(TRANSFER),
        kind,
        queued_at: value(QUEUED),
    }
}

fn receipt(outcome: Outcome, code: Option<Code>) -> Receipt {
    let done = matches!(outcome, Outcome::Stored | Outcome::Applied | Outcome::Held);
    Receipt {
        transfer_id: value(TRANSFER),
        outcome,
        code,
        digest: done.then(|| value(TASK_DIGEST)),
        local_id: (outcome == Outcome::Stored).then(|| ORIGINAL.into()),
        stored_at: done.then(|| value(QUEUED)),
        retry_after: (outcome == Outcome::Later).then_some(60),
    }
}

fn hello() -> Hello {
    Hello {
        protocol: PROTOCOL,
        program: "0.1.0".into(),
        purpose: Purpose::Queue,
        time: value(QUEUED),
    }
}

/// One of each type, and more of those with optional fields.
pub(super) fn frames() -> Vec<Frame> {
    vec![
        Frame::Hello(hello()),
        Frame::Message(task()),
        Frame::Message(result()),
        Frame::Receipt(receipt(Outcome::Stored, None)),
        Frame::Receipt(receipt(Outcome::Applied, None)),
        Frame::Receipt(receipt(Outcome::Applied, Some(Code::FlagOnly))),
        Frame::Receipt(receipt(Outcome::Held, Some(Code::NoTask))),
        Frame::Receipt(receipt(Outcome::Refused, Some(Code::NoRule))),
        Frame::Receipt(receipt(Outcome::Later, Some(Code::StorageFull))),
        Frame::Receipt(receipt(Outcome::Unclear, Some(Code::IdReused))),
        Frame::Receipt(receipt(Outcome::Unknown, None)),
        Frame::Query(query(QueryKind::Message)),
        Frame::Control(stop()),
        Frame::Control(Control {
            command: Command::Pause,
            target: None,
            ..stop()
        }),
        Frame::Ping,
        Frame::Pong,
        Frame::Close(CloseReason::BadFrame),
    ]
}

/// A frame with this payload, whether it is valid or not.
pub(super) fn raw(kind: u8, payload: &[u8]) -> Vec<u8> {
    let mut bytes = u32::try_from(payload.len()).unwrap().to_be_bytes().to_vec();
    bytes.push(kind);
    bytes.extend(payload);
    bytes
}

pub(super) fn bytes(frame: &Frame) -> Vec<u8> {
    let mut bytes = Vec::new();
    let frame = frame.encode().unwrap();
    let deadline = Deadline::after(FRAME_TIME);
    frame.write_to(&mut bytes, &deadline).unwrap();
    bytes
}

/// The next frame, with the usual time for it.
fn next(
    reader: &mut Reader,
    stream: &mut impl Read,
    expected: &[Kind],
) -> Result<Frame, ReadError> {
    reader.read(stream, expected, &Deadline::after(FRAME_TIME))
}

fn read(bytes: &[u8]) -> Result<Frame, ReadError> {
    let mut rest = bytes;
    let frame = next(&mut Reader::new(), &mut rest, &Kind::ALL)?;
    assert!(rest.is_empty(), "bytes are left");
    Ok(frame)
}

fn broken(bytes: &[u8]) -> Broken {
    match read(bytes) {
        Err(ReadError::Broken(broken)) => broken,
        other => panic!("not refused: {other:?}"),
    }
}

/// The payload of `frame` as an object, to change.
fn object(frame: &Frame) -> Value {
    serde_json::from_slice(&frame.payload()).unwrap()
}

fn read_object(kind: Kind, object: &Value) -> Result<Frame, ReadError> {
    read(&raw(kind as u8, object.to_string().as_bytes()))
}

/// `frame` with `field` as `value`, or without it, is refused as bad-frame.
fn refused(frame: &Frame, field: &str, value: Option<Value>) {
    let mut changed = object(frame);
    let fields = changed.as_object_mut().unwrap();
    let what = format!("{} {field}={value:?}", frame.kind().name());
    match value {
        Some(value) => fields.insert(field.to_owned(), value),
        None => fields.remove(field),
    };
    match read_object(frame.kind(), &changed) {
        Err(ReadError::Broken(b)) => assert_eq!(b.reason, CloseReason::BadFrame, "{what}"),
        other => panic!("{what}: {other:?}"),
    }
}

#[test]
fn the_bytes_of_a_frame() {
    assert_eq!(bytes(&Frame::Ping), [0, 0, 0, 2, 6, 0x7B, 0x7D]);
    let close = br#"{"reason":"too-large"}"#;
    assert_eq!(bytes(&Frame::Close(CloseReason::TooLarge)), raw(8, close));
    let text = format!(
        r#"{{"transfer_id":"{TRANSFER}","type":"task","from":"queue-admin","to":"admin","subject":"Review the diff","body":"Please review branch feat/x.","hops":0,"original_id":"{ORIGINAL}","created":"{QUEUED}","queued_at":"{QUEUED}"}}"#
    );
    assert_eq!(bytes(&Frame::Message(task())), raw(2, text.as_bytes()));
}

#[test]
fn every_frame_is_read_as_it_was_written() {
    let frames = frames();
    let mut stream = Vec::new();
    for (i, frame) in frames.iter().enumerate() {
        assert_eq!(read(&bytes(frame)).unwrap(), *frame, "frame {i}");
        stream.extend(bytes(frame));
    }
    let mut rest = &stream[..];
    let mut reader = Reader::new();
    for frame in &frames {
        assert_eq!(next(&mut reader, &mut rest, &Kind::ALL).unwrap(), *frame);
        assert!(!reader.started());
    }
    let end = next(&mut reader, &mut rest, &Kind::ALL);
    assert!(matches!(end, Err(ReadError::Ended)));
}

#[test]
fn the_digest_test_values() {
    assert_eq!(task().digest().as_str(), TASK_DIGEST);
    assert_eq!(
        stop().digest().as_str(),
        "d5dd8a35d9aedb9fb52912d6b1fdd9ffed07e9e732d56e9ae9422820fe2d5db2"
    );
}

/// Worked out with a separate Python script, not with this code.
#[test]
fn more_digest_values() {
    let unicode = Message {
        kind: MsgType::Info,
        subject: "Größe → 5 €".into(),
        body: "line 1\nline 2\t\"q\" \\ \u{0} \u{1F600}".into(),
        queued_at: value("2026-12-31T10:15:07Z"),
        ..task()
    };
    let empty = Message {
        kind: MsgType::Info,
        subject: String::new(),
        body: String::new(),
        ..task()
    };
    let rejected = Message {
        subject: "Rejected: Review the diff".into(),
        body: "No.".into(),
        status: Some(Status::Rejected),
        ..result()
    };
    let failed = Message {
        status: Some(Status::Failed),
        ..result()
    };
    // A bad value has a digest too: the lookup comes before the check.
    let bad = Message {
        from: "Bad Name".into(),
        subject: "s".into(),
        body: "b".into(),
        hops: -1,
        ..task()
    };
    for (message, digest) in [
        (
            unicode,
            "b463f669c8add2c1cf406e77bf2970a7f929cc44bb9be709b3cf57a5f0df3aa7",
        ),
        (
            empty,
            "28810f2f758ddad5d4b1d34ad077ebe7e3a7b6ab921048ca01f1a8348e27b411",
        ),
        (
            result(),
            "959506818a2c89d6b104f7094f5cae1f428f55a672494fd464ca276cde47e8e0",
        ),
        (
            rejected,
            "e07f49d938cadf6daf0b43db6639544f9b8c49d29029a492b0d7109a9ddb0ab7",
        ),
        (
            failed,
            "ee9c0b8612485b540cae9a354bc67c31ac908fc373c2637dd6a403046c6ea7b8",
        ),
        (
            bad,
            "ece069aea1a3ad08a1b426012f7f0b4eeba6913284e7feedbf6330a4615d3e35",
        ),
    ] {
        assert_eq!(message.digest().as_str(), digest, "{}", message.subject);
    }
    let pause = Control {
        command: Command::Pause,
        from: "admin".into(),
        target: None,
        ..stop()
    };
    let resume = Control {
        command: Command::Resume,
        ..pause.clone()
    };
    let wake = Control {
        command: Command::Wake,
        ..stop()
    };
    for (control, digest) in [
        (
            pause,
            "3028e8d3197cd46d14f7897f2aa27441daa3858c9ae68b5a414ebf2101a27a1b",
        ),
        (
            resume,
            "90446a1f1898e5a386c1f4aa2a229ee71f5124e614ab44a8a63a6d23b35f336e",
        ),
        (
            wake,
            "877a4bfd007d66935d0d5f547108a68754ac694366b031c9250bee9e62f385e3",
        ),
    ] {
        assert_eq!(control.digest().as_str(), digest, "{control:?}");
    }
}

#[test]
fn the_digest_covers_every_field_but_the_transfer_id() {
    let same = Message {
        transfer_id: value(OTHER_TRANSFER),
        ..result()
    };
    assert_eq!(same.digest(), result().digest());
    let later: Time = value("2026-12-31T10:15:01Z");
    let changes: [fn(&mut Message, Time); 11] = [
        |m, _| m.kind = MsgType::Info,
        |m, _| m.from.push('x'),
        |m, _| m.to.push('x'),
        |m, _| m.subject.push('x'),
        |m, _| m.body.push('x'),
        |m, _| m.status = Some(Status::Failed),
        |m, _| m.hops = 0,
        |m, _| m.reply_to = Some(value(OTHER_TRANSFER)),
        |m, _| m.original_id = ORIGINAL.into(),
        |m, t| m.created = t,
        |m, t| m.queued_at = t,
    ];
    let mut digests: Vec<Digest> = vec![result().digest()];
    for change in changes {
        let mut message = result();
        change(&mut message, later);
        digests.push(message.digest());
    }
    // Text that moves from one field to the next is another content.
    digests.push(
        Message {
            subject: "Re: Review the diffN".into(),
            body: "o findings.".into(),
            ..result()
        }
        .digest(),
    );
    for (i, digest) in digests.iter().enumerate() {
        assert!(!digests[..i].contains(digest), "change {i}");
    }
}

#[test]
fn unknown_null_and_missing_fields_are_refused() {
    for frame in frames() {
        for field in ["extra", "", "Reason", "from_session_id", "path"] {
            refused(&frame, field, Some(json!("x")));
        }
        for (field, _) in object(&frame).as_object().unwrap() {
            refused(&frame, field, Some(Value::Null));
            let optional = matches!(&frame, Frame::Receipt(r) if r.outcome == Outcome::Applied);
            if !(optional && field == "code") {
                refused(&frame, field, None);
            }
        }
    }
}

/// Neither ID, no path and no parent can be sent or received.
#[test]
fn session_ids_and_links_do_not_cross() {
    let sent = object(&Frame::Message(result()));
    let mut names: Vec<&str> = sent.as_object().unwrap().keys().map(|k| &**k).collect();
    names.sort_unstable();
    let mut known = Kind::Message.fields().to_vec();
    known.sort_unstable();
    assert_eq!(names, known);
    for field in ["from_session_id", "from_host_session_id", "parent"] {
        assert!(!known.contains(&field));
        refused(&Frame::Message(result()), field, Some(json!("x")));
        refused(&Frame::Message(result()), field, Some(Value::Null));
    }
}

#[test]
fn a_field_that_is_there_twice_is_refused() {
    for twice in [
        r#"{"reason":"idle","reason":"idle"}"#,
        r#"{"reason":"idle","\u0072eason":"idle"}"#,
    ] {
        assert_eq!(
            broken(&raw(8, twice.as_bytes())).to_string(),
            "close frame: reason is there twice"
        );
    }
}

#[test]
fn values_of_another_type_or_form_are_refused() {
    let nested = format!("{}{}", "[".repeat(1500), "]".repeat(1500));
    for (frame, field, good) in [
        (
            r#"{"protocol":@,"program":"0.1.0","purpose":"test","time":"2026-12-31T10:15:00Z"}"#,
            "protocol",
            "1",
        ),
        (
            r#"{"protocol":1,"program":@,"purpose":"test","time":"2026-12-31T10:15:00Z"}"#,
            "program",
            r#""1""#,
        ),
    ] {
        let hello = |value: &str| read(&raw(1, frame.replace('@', value).as_bytes()));
        assert!(hello(good).is_ok(), "{field}");
        for bad in [
            "null",
            "true",
            "1.0",
            "1e0",
            "1E2",
            "-0",
            "0.5",
            "[]",
            "{}",
            "[1]",
            r#"{"a":1}"#,
            "18446744073709551616",
            "1e999",
            &nested,
            // Not JSON at all.
            "01",
            "+1",
            "NaN",
            "0x1",
            "'1'",
            "",
            "1,",
            "\"\n\"",
            "\"\\x\"",
            r#""\ud800""#,
            r#""\udc00""#,
            r#""\ud800\u0041""#,
            r#""\udc00\ud800""#,
        ] {
            match hello(bad) {
                Err(ReadError::Broken(b)) => assert_eq!(b.reason, CloseReason::BadFrame, "{bad}"),
                other => panic!("{field} {bad}: {other:?}"),
            }
        }
    }
    refused(&Frame::Hello(hello()), "protocol", Some(json!("1")));
    refused(&Frame::Hello(hello()), "program", Some(json!(1)));
    refused(&Frame::Message(task()), "hops", Some(json!(u64::MAX)));
    // The largest number, and the first one that is too large.
    let mut largest = object(&Frame::Hello(hello()));
    largest["protocol"] = json!(i64::MAX);
    assert!(read_object(Kind::Hello, &largest).is_ok());
    let too_large = json!(1_u64 << 63);
    refused(&Frame::Hello(hello()), "protocol", Some(too_large));
}

#[test]
fn values_outside_their_rule_are_refused() {
    let message = Frame::Message(result());
    let control = Frame::Control(stop());
    let later = Frame::Receipt(receipt(Outcome::Later, Some(Code::Limit)));
    let stored = Frame::Receipt(receipt(Outcome::Stored, None));
    for (frame, field, bad) in [
        (&message, "transfer_id", json!(TRANSFER.to_uppercase())),
        (&message, "transfer_id", json!(&TRANSFER[1..])),
        (&message, "reply_to", json!(ORIGINAL)),
        (&message, "type", json!("Task")),
        (&message, "type", json!("control")),
        (&message, "status", json!("done")),
        (&message, "original_id", json!("../x")),
        (&message, "created", json!("2026-12-31T10:15:00.5Z")),
        (&message, "queued_at", json!("2026-12-31T10:15:00+00:00")),
        (&message, "queued_at", json!("2026-02-30T10:15:00Z")),
        (&control, "command", json!("requeue")),
        (&control, "queued_at", json!("2026-12-31 10:15:00Z")),
        (&later, "retry_after", json!(0)),
        (&later, "retry_after", json!(3601)),
        (&later, "retry_after", json!(-1)),
        (&later, "code", json!("removed")),
        (&later, "code", json!("no-rule")),
        (&later, "outcome", json!("waiting")),
        (&stored, "local_id", json!("x")),
        (&stored, "digest", json!(TRANSFER)),
        (&stored, "stored_at", json!("now")),
        (&stored, "retry_after", json!(60)),
        (&stored, "code", json!("already")),
        (&Frame::Hello(hello()), "purpose", json!("doctor")),
        (&Frame::Hello(hello()), "program", json!("é".repeat(33))),
        (&Frame::Hello(hello()), "program", json!("0.1\n0")),
        (
            &Frame::Query(query(QueryKind::Message)),
            "kind",
            json!("task"),
        ),
        (
            &Frame::Close(CloseReason::Idle),
            "reason",
            json!("bad_frame"),
        ),
    ] {
        refused(frame, field, Some(bad));
    }
    let longest = Frame::Hello(Hello {
        program: "é".repeat(32),
        ..hello()
    });
    assert_eq!(read(&bytes(&longest)).unwrap(), longest);
}

#[test]
fn fields_that_do_not_fit_the_type_are_refused() {
    for kind in [MsgType::Task, MsgType::Info] {
        let frame = Frame::Message(Message { kind, ..task() });
        assert!(read(&bytes(&frame)).is_ok());
        refused(&frame, "status", Some(json!("ok")));
        refused(&frame, "reply_to", Some(json!(TRANSFER)));
    }
    refused(&Frame::Message(result()), "status", None);
    refused(&Frame::Message(result()), "reply_to", None);
    for (command, target) in [
        (Command::Pause, Some("admin")),
        (Command::Resume, Some("admin")),
        (Command::Stop, None),
        (Command::Wake, None),
    ] {
        let frame = Frame::Control(Control {
            command,
            target: target.map(str::to_owned),
            ..stop()
        });
        assert_eq!(
            frame.encode().unwrap_err().to_string(),
            "control frame: target does not fit the command"
        );
        let payload = frame.payload();
        assert_eq!(broken(&raw(5, &payload)).reason, CloseReason::BadFrame);
    }
}

#[test]
fn only_one_object_and_nothing_around_it() {
    let good = br#"{"reason":"idle"}"#;
    assert!(read(&raw(8, good)).is_ok());
    assert!(read(&raw(8, b"{ \"reason\" :\t\"idle\"\r\n}")).is_ok());
    for (before, after) in [
        ("", " "),
        ("", "\n"),
        ("", "\0"),
        ("", "{}"),
        ("", "}"),
        ("", ",{}"),
        (" ", ""),
        ("\u{FEFF}", ""),
        ("[", "]"),
    ] {
        let payload = [before.as_bytes(), good, after.as_bytes()].concat();
        let reason = broken(&raw(8, &payload)).reason;
        assert_eq!(reason, CloseReason::BadFrame, "{before:?} {after:?}");
    }
    for bad in [
        &b""[..],
        b"{",
        b"}",
        b"[]",
        b"null",
        b"\"{}\"",
        b"{]}",
        b"{}{}",
    ] {
        assert_eq!(
            broken(&raw(6, bad)).reason,
            CloseReason::BadFrame,
            "{bad:?}"
        );
    }
    for not_utf8 in [&b"\xFF"[..], b"\xC3", b"\xC0\x80", b"\xED\xA0\x80"] {
        let payload = [br#"{"reason":""#, not_utf8, br#""}"#].concat();
        assert_eq!(
            broken(&raw(8, &payload)).to_string(),
            "close frame: the payload is not UTF-8"
        );
    }
}

/// These end in a receipt, not in the end of the connection.
#[test]
fn bad_names_lengths_and_hops_are_read_and_then_refused() {
    let changes: [fn(&mut Message); 7] = [
        |m| m.from = "Queue Admin".into(),
        |m| m.to = "../x".into(),
        |m| m.to = String::new(),
        |m| m.subject = "x".repeat(1025),
        |m| m.body = "x".repeat(20481),
        |m| m.hops += 1,
        |m| m.hops = -1,
    ];
    for message in [task(), result()] {
        assert_eq!(message.check_values().err(), None);
        for (i, change) in changes.iter().enumerate() {
            let mut bad = message.clone();
            change(&mut bad);
            let Frame::Message(received) = read(&bytes(&Frame::Message(bad))).unwrap() else {
                panic!("not a message");
            };
            assert_eq!(
                received.check_values().err(),
                Some(Code::BadValue),
                "change {i}"
            );
        }
    }
    assert_eq!(stop().check_values().err(), None);
    for (from, target) in [("Admin", "builder"), ("admin", "a b"), ("admin", "")] {
        let control = Control {
            from: from.into(),
            target: Some(target.into()),
            ..stop()
        };
        let Frame::Control(received) = read(&bytes(&Frame::Control(control))).unwrap() else {
            panic!("not a control command");
        };
        assert_eq!(received.check_values().err(), Some(Code::BadValue));
    }
}

#[test]
fn the_largest_valid_message_fits() {
    let message = Message {
        from: "a".repeat(32),
        to: "b".repeat(32),
        subject: "\u{1}".repeat(1024),
        body: "\u{0}".repeat(20480),
        original_id: format!("20261231T101500Z-{}-3f9a", "a".repeat(32)),
        ..result()
    };
    assert_eq!(message.check_values().err(), None);
    let frame = Frame::Message(message);
    assert_eq!(read(&bytes(&frame)).unwrap(), frame);
}

#[test]
fn a_payload_can_be_as_large_as_the_limit_and_no_larger() {
    for (kind, limit) in [
        (Kind::Hello, 4096),
        (Kind::Message, 163_840),
        (Kind::Receipt, 4096),
        (Kind::Query, 1024),
        (Kind::Control, 4096),
        (Kind::Ping, 64),
        (Kind::Pong, 64),
        (Kind::Close, 1024),
    ] {
        let frame = frames().into_iter().find(|f| f.kind() == kind).unwrap();
        let mut payload = frame.payload();
        payload.pop();
        payload.resize(limit - 1, b' ');
        payload.push(b'}');
        assert_eq!(read(&raw(kind as u8, &payload)).unwrap(), frame);
        payload.insert(1, b' ');
        // Only the header is read, so the payload is left.
        let bytes = raw(kind as u8, &payload);
        let mut rest = &bytes[..];
        match next(&mut Reader::new(), &mut rest, &Kind::ALL) {
            Err(ReadError::Broken(b)) => assert_eq!(b.reason, CloseReason::TooLarge),
            other => panic!("{kind:?}: {other:?}"),
        }
        assert_eq!(rest.len(), limit + 1);
    }
    let long = Frame::Message(Message {
        body: "x".repeat(200_000),
        ..task()
    });
    assert_eq!(long.encode().unwrap_err().reason, CloseReason::TooLarge);
}

#[test]
fn an_unknown_or_unexpected_type_is_refused_from_its_header() {
    for byte in [0, 9, 0x7B, 0xFF] {
        assert_eq!(
            broken(&[0, 0, 0, 2, byte]).to_string(),
            "frame: the type is not known"
        );
    }
    let bytes = bytes(&Frame::Message(task()));
    let mut rest = &bytes[..];
    let mut reader = Reader::new();
    // The first call reads the header, and the second one nothing.
    for _ in 0..2 {
        match next(&mut reader, &mut rest, &[Kind::Hello, Kind::Close]) {
            Err(ReadError::Broken(b)) => {
                assert_eq!(b.reason, CloseReason::BadOrder);
                assert_eq!(b.to_string(), "message frame: it is not expected now");
            }
            other => panic!("{other:?}"),
        }
        assert_eq!(rest.len(), bytes.len() - 5);
    }
}

/// Gives one byte at a time, with a time-out before each.
struct Drip<'a> {
    rest: &'a [u8],
    ready: bool,
}

impl Read for Drip<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.ready = !self.ready;
        if self.ready {
            return Err(io::ErrorKind::TimedOut.into());
        }
        let len = buf.len().min(1);
        self.rest.read(&mut buf[..len])
    }
}

#[test]
fn a_read_goes_on_after_a_time_out() {
    let bytes = [bytes(&Frame::Message(task())), bytes(&Frame::Ping)].concat();
    let mut stream = Drip {
        rest: &bytes,
        ready: false,
    };
    let mut reader = Reader::new();
    let mut found = Vec::new();
    while found.len() < 2 {
        let started = reader.started();
        match next(&mut reader, &mut stream, &Kind::ALL) {
            Ok(frame) => found.push(frame),
            Err(ReadError::Io(e)) => {
                assert_eq!(e.kind(), io::ErrorKind::TimedOut);
                assert!(reader.started() || !started);
            }
            Err(e) => panic!("{e:?}"),
        }
    }
    assert_eq!(found, [Frame::Message(task()), Frame::Ping]);
}

/// A clock that only the test moves. It panics after an hour, so that a
/// read or a write without an end fails the test.
struct Clock(Cell<Instant>, Instant);

impl Clock {
    fn new() -> Self {
        let now = Instant::now();
        Self(Cell::new(now), now)
    }

    fn pass(&self, time: Duration) {
        self.0.set(self.0.get() + time);
        let passed = self.0.get() - self.1;
        assert!(passed < Duration::from_secs(3600), "it goes on for ever");
    }
}

/// Reads or takes one byte at a time, and each one takes `step`.
struct Slow<'a, S> {
    inner: S,
    clock: &'a Clock,
    step: Duration,
}

impl<S: Read> Read for Slow<'_, S> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.clock.pass(self.step);
        let len = buf.len().min(1);
        self.inner.read(&mut buf[..len])
    }
}

impl<S: Write> Write for Slow<'_, S> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.clock.pass(self.step);
        self.inner.write(&buf[..buf.len().min(1)])
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

/// A `hello`, and a message of exactly 160 KiB.
fn short_and_long() -> [Frame; 2] {
    let mut long = task();
    let rest = Frame::Message(task()).payload().len() - long.body.len();
    long.body = "x".repeat(Kind::Message.limit() - rest);
    let long = Frame::Message(long);
    assert_eq!(bytes(&long).len(), 5 + Kind::Message.limit());
    [Frame::Hello(hello()), long]
}

#[test]
fn one_byte_at_a_time_does_not_extend_the_time_to_read() {
    const HOUR: Duration = Duration::from_secs(3600);
    for frame in short_and_long() {
        let bytes = bytes(&frame);
        let count = u32::try_from(bytes.len()).unwrap();
        // The time for the frame starts at its first byte, so the last one is
        // in time with the first step, and too late with the second.
        let in_time = FRAME_TIME / count;
        let too_slow = FRAME_TIME / (count - 1) + Duration::from_nanos(1);
        // An hour until the deadline does not help, and less time counts.
        for (step, time, ok) in [
            (in_time, HOUR, true),
            (too_slow, HOUR, false),
            (in_time, FRAME_TIME / 2, false),
        ] {
            let clock = Clock::new();
            let now = || clock.0.get();
            let start = now();
            let deadline = Deadline::with_clock(time, &now);
            let mut stream = Slow {
                inner: &bytes[..],
                clock: &clock,
                step,
            };
            let mut reader = Reader::new();
            assert_eq!(reader.time_left(&deadline), Some(time));
            match reader.read(&mut stream, &Kind::ALL, &deadline) {
                Ok(read) => assert!(ok && read == frame, "{step:?}"),
                Err(ReadError::TimedOut) => {
                    assert!(!ok && reader.started(), "{step:?}");
                    assert!(now() - start <= time.min(FRAME_TIME) + 2 * step);
                    // It stays so, and nothing more is read.
                    let left = stream.inner.len();
                    let again = reader.read(&mut stream, &Kind::ALL, &deadline);
                    assert!(matches!(again, Err(ReadError::TimedOut)));
                    assert_eq!(stream.inner.len(), left);
                }
                Err(e) => panic!("{e:?}"),
            }
        }
    }
}

#[test]
fn one_byte_at_a_time_does_not_extend_the_time_to_write() {
    for frame in short_and_long() {
        let bytes = bytes(&frame);
        let count = u32::try_from(bytes.len()).unwrap();
        for (step, ok) in [
            (FRAME_TIME / (count + 1), true),
            (FRAME_TIME / count + Duration::from_nanos(1), false),
            (FRAME_TIME, false),
        ] {
            let clock = Clock::new();
            let now = || clock.0.get();
            let start = now();
            let deadline = Deadline::with_clock(FRAME_TIME, &now);
            let mut stream = Slow {
                inner: Vec::new(),
                clock: &clock,
                step,
            };
            match frame.encode().unwrap().write_to(&mut stream, &deadline) {
                Ok(()) => assert!(ok && stream.inner == bytes, "{step:?}"),
                Err(WriteError::TimedOut) => {
                    assert!(!ok, "{step:?}");
                    assert!(now() - start <= FRAME_TIME + step);
                }
                Err(e) => panic!("{e:?}"),
            }
        }
    }
}

/// Without a frame, only the deadline counts. The next frame has its own time.
#[test]
fn the_time_for_a_frame_starts_at_its_first_byte() {
    let clock = Clock::new();
    let now = || clock.0.get();
    let idle = Deadline::with_clock(3 * FRAME_TIME, &now);
    let ping = bytes(&Frame::Ping);
    let mut reader = Reader::new();
    for part in [&ping[..3], &ping[3..], &ping[..1]] {
        assert_eq!(reader.started(), part.len() == 4);
        clock.pass(FRAME_TIME / 2);
        let mut stream = Drip {
            rest: part,
            ready: true,
        };
        while !stream.rest.is_empty() {
            match reader.read(&mut stream, &Kind::ALL, &idle) {
                Ok(frame) => assert_eq!(frame, Frame::Ping),
                Err(ReadError::Io(e)) => assert_eq!(e.kind(), io::ErrorKind::TimedOut),
                Err(e) => panic!("{e:?}"),
            }
        }
    }
    assert_eq!(reader.time_left(&idle), Some(FRAME_TIME));
    clock.pass(FRAME_TIME);
    assert_eq!(reader.time_left(&idle), None);
    let mut rest = &ping[1..];
    let late = reader.read(&mut rest, &Kind::ALL, &idle);
    assert!(matches!(late, Err(ReadError::TimedOut)));
    assert_eq!(rest.len(), ping.len() - 1);

    // Nothing came at all.
    clock.pass(FRAME_TIME);
    let mut reader = Reader::new();
    let end = reader.read(&mut &ping[..], &Kind::ALL, &idle);
    assert!(matches!(end, Err(ReadError::TimedOut)));
    assert!(!reader.started());
}

/// A stream that always gives this error, after `time`.
struct Fails<'a>(io::ErrorKind, &'a Clock, Duration);

impl Read for Fails<'_> {
    fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
        self.1.pass(self.2);
        Err(self.0.into())
    }
}

impl Write for Fails<'_> {
    fn write(&mut self, _: &[u8]) -> io::Result<usize> {
        self.1.pass(self.2);
        Err(self.0.into())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[test]
fn a_time_out_of_the_socket_is_not_another_error() {
    use io::ErrorKind::*;
    let clock = Clock::new();
    let now = || clock.0.get();
    let ping = Frame::Ping.encode().unwrap();
    for (kind, time, read_late, write_late) in [
        (WouldBlock, FRAME_TIME / 2, false, true),
        (TimedOut, FRAME_TIME / 2, false, true),
        (WouldBlock, FRAME_TIME, true, true),
        (TimedOut, FRAME_TIME, true, true),
        (ConnectionReset, FRAME_TIME, false, false),
        // It is tried again until the time is over.
        (Interrupted, FRAME_TIME / 2, true, true),
    ] {
        let mut stream = Fails(kind, &clock, time);
        let deadline = Deadline::with_clock(FRAME_TIME, &now);
        match Reader::new().read(&mut stream, &Kind::ALL, &deadline) {
            Err(ReadError::TimedOut) => assert!(read_late, "{kind:?}"),
            Err(ReadError::Io(e)) => assert!(!read_late && e.kind() == kind, "{kind:?}"),
            other => panic!("{other:?}"),
        }
        let deadline = Deadline::with_clock(FRAME_TIME, &now);
        match ping.write_to(&mut stream, &deadline) {
            Err(WriteError::TimedOut) => assert!(write_late, "{kind:?}"),
            Err(WriteError::Io(e)) => assert!(!write_late && e.kind() == kind, "{kind:?}"),
            Ok(()) => panic!("nothing was written"),
        }
    }
    let mut full = &mut [0; 3][..];
    match ping.write_to(&mut full, &Deadline::after(FRAME_TIME)) {
        Err(WriteError::Io(e)) => assert_eq!(e.kind(), WriteZero),
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_frame_that_is_no_longer_expected_is_refused() {
    let bytes = bytes(&Frame::Message(task()));
    let mut stream = Drip {
        rest: &bytes,
        ready: false,
    };
    let mut reader = Reader::new();
    // The header and a part of the payload.
    while stream.rest.len() > bytes.len() - 10 {
        let read = next(&mut reader, &mut stream, &Kind::ALL);
        assert!(matches!(read, Err(ReadError::Io(_))));
    }
    let left = stream.rest.len();
    // It stays refused, also when the type is expected again.
    for expected in [&[Kind::Close][..], &Kind::ALL] {
        match next(&mut reader, &mut stream, expected) {
            Err(ReadError::Broken(b)) => assert_eq!(b.reason, CloseReason::BadOrder),
            other => panic!("{other:?}"),
        }
        assert_eq!(stream.rest.len(), left);
    }
}

#[test]
fn a_message_of_the_queue_becomes_a_frame() {
    let mut message = cq::message::Message {
        schema_version: 1,
        id: "20261231T102000Z-admin-0a1b".into(),
        from: "admin".into(),
        to: "pc-queue-admin".into(),
        kind: MsgType::Result,
        subject: "Re: Review the diff".into(),
        body: "No findings.".into(),
        reply_to: Some("20261231T101502Z-pc-queue-admin-3f9a".into()),
        parent: Some(ORIGINAL.into()),
        status: Some(Status::Ok),
        hops: 1,
        created: "2026-12-31T10:15:00.25Z".into(),
        from_session_id: Some("s1".into()),
        from_host_session_id: Some("s2".into()),
    };
    let frame = |message: &cq::message::Message| {
        let task = Some(value(TRANSFER));
        let queued_at = value("2026-12-31T10:20:00Z");
        Message::new(value(TRANSFER), message, "queue-admin", task, queued_at)
    };
    let sent = frame(&message).unwrap();
    assert!(sent == result());
    let values = sent.check_values().ok().unwrap();
    assert_eq!((values.from, values.to), ("admin", "queue-admin"));
    assert_eq!(values.subject, "Re: Review the diff");
    assert_eq!((values.body, values.hops), ("No findings.", 1));
    message.created = "today".into();
    assert_eq!(
        frame(&message).unwrap_err().to_string(),
        "message frame: created has a wrong type or value"
    );

    let target = Some("builder");
    let control = Control::new(
        value(TRANSFER),
        Command::Stop,
        "queue-admin",
        target,
        value(QUEUED),
    );
    assert!(control == stop());
    let values = control.check_values().ok().unwrap();
    assert_eq!((values.from, values.target), ("queue-admin", target));
}

#[test]
fn an_end_inside_a_frame_is_an_error() {
    let bytes = bytes(&Frame::Close(CloseReason::Idle));
    assert!(matches!(read(&[]), Err(ReadError::Ended)));
    for len in 1..bytes.len() {
        match read(&bytes[..len]) {
            Err(ReadError::Io(e)) => assert_eq!(e.kind(), io::ErrorKind::UnexpectedEof),
            other => panic!("{len}: {other:?}"),
        }
    }
}

/// Every answer that sections 6.5, 8, 9.2 and 11 make possible.
#[test]
fn a_receipt_must_fit_the_request() {
    use Code::*;
    use Outcome::*;
    const UNCLEAR: [(Outcome, Option<Code>); 3] = [
        (Unclear, Some(IdReused)),
        (Unclear, Some(Pruned)),
        (Unclear, Some(Crash)),
    ];
    const HELD: [(Outcome, Option<Code>); 4] = [
        (Held, Some(NoTask)),
        (Held, Some(TaskExpired)),
        (Held, Some(SecondResult)),
        (Held, Some(ResultUnclear)),
    ];
    const DONE: [(Outcome, Option<Code>); 2] = [(Applied, None), (Applied, Some(Already))];
    const WAKE: [(Outcome, Option<Code>); 3] = [
        (Applied, Some(FlagOnly)),
        (Applied, Some(StillAsleep)),
        (Refused, Some(NotYours)),
    ];
    let message = [
        (Stored, None),
        (Refused, Some(NoRule)),
        (Refused, Some(BadValue)),
        (Refused, Some(Time)),
        (Refused, Some(NotStored)),
        (Later, Some(Paused)),
        (Later, Some(Limit)),
        (Later, Some(StorageFull)),
    ];
    let about_message = [
        (Stored, None),
        (Refused, Some(NoRule)),
        (Refused, Some(NotStored)),
        (Unknown, None),
    ];
    let control = [
        (Refused, Some(NoRule)),
        (Refused, Some(BadValue)),
        (Refused, Some(Time)),
        (Refused, Some(NotStored)),
        (Later, Some(Limit)),
        (Later, Some(StorageFull)),
    ];
    let about_control = [(Refused, Some(NotStored)), (Unknown, None)];

    let mut requests = Vec::new();
    for kind in [MsgType::Task, MsgType::Info, MsgType::Result] {
        let held: &[_] = if kind == MsgType::Result { &HELD } else { &[] };
        requests.push((
            Original::Message(kind),
            [&message[..], held, &UNCLEAR].concat(),
            [&about_message[..], held, &UNCLEAR].concat(),
        ));
    }
    for command in [
        Command::Pause,
        Command::Resume,
        Command::Stop,
        Command::Wake,
    ] {
        let wake: &[_] = if command == Command::Wake { &WAKE } else { &[] };
        requests.push((
            Original::Control(command),
            [&control[..], &DONE, wake, &UNCLEAR].concat(),
            [&about_control[..], &DONE, wake, &UNCLEAR].concat(),
        ));
    }

    let outcomes = [Stored, Applied, Held, Refused, Later, Unclear, Unknown];
    let codes = [
        NoRule,
        BadValue,
        Time,
        NotStored,
        NotYours,
        IdReused,
        Pruned,
        Crash,
        Paused,
        Limit,
        StorageFull,
        NoTask,
        TaskExpired,
        SecondResult,
        ResultUnclear,
        Already,
        FlagOnly,
        StillAsleep,
        Removed,
    ];
    let mut possible = Vec::new();
    for outcome in outcomes {
        for code in codes.map(Some).into_iter().chain([None]) {
            // The reader refuses the others.
            if receipt(outcome, code).check().is_ok() {
                possible.push((outcome, code));
            }
        }
    }
    // Each code of a receipt with its outcome, and three outcomes without one.
    assert_eq!(possible.len(), 18 + 3);

    for (original, answers, to_query) in requests {
        let check = |asked: bool, receipt: &Receipt| match original {
            _ if asked => query(original.kind()).check_answer(original, receipt),
            Original::Message(kind) => Message { kind, ..task() }.check_answer(receipt),
            Original::Control(command) => Control { command, ..stop() }.check_answer(receipt),
        };
        for (asked, allowed) in [(false, answers), (true, to_query)] {
            assert!(allowed.iter().all(|a| possible.contains(a)));
            for (outcome, code) in &possible {
                let what = format!("{original:?} asked={asked}: {outcome:?} {code:?}");
                let mut receipt = receipt(*outcome, *code);
                match check(asked, &receipt) {
                    Ok(()) => assert!(allowed.contains(&(*outcome, *code)), "{what}"),
                    Err(e) => {
                        assert!(!allowed.contains(&(*outcome, *code)), "{what}");
                        assert_eq!(e.reason, CloseReason::BadFrame);
                    }
                }
                receipt.transfer_id = value(OTHER_TRANSFER);
                let e = check(asked, &receipt).unwrap_err();
                assert_eq!(e.reason, CloseReason::BadFrame);
                let problem = "receipt frame: transfer_id is not that of the request";
                assert_eq!(e.to_string(), problem);
            }
        }
    }
}

#[test]
fn errors_and_debug_output_have_no_received_text() {
    const MARK: &str = "MARKER";
    let mark = |frame: &Frame, field: &str| {
        let mut changed = object(frame);
        changed[field] = json!(MARK);
        changed
    };
    let mut seen = 0;
    for frame in frames() {
        let fields = frame.kind().fields().iter().chain(&[MARK]);
        for field in fields {
            // Free text is accepted, and is not in the debug output either.
            let text = match read_object(frame.kind(), &mark(&frame, field)) {
                Ok(frame) => format!("{frame:?} {:?}", frame.encode()),
                Err(ReadError::Broken(b)) => format!("{b} {b:?}"),
                Err(e) => panic!("{e:?}"),
            };
            assert!(!text.contains(MARK), "{text}");
            seen += 1;
        }
        let cut = format!("{{\"{MARK}\":\"{MARK}\\x\"}}");
        let b = broken(&raw(frame.kind() as u8, cut.as_bytes()));
        assert!(!format!("{b} {b:?}").contains(MARK));
    }
    assert!(seen > 50, "{seen}");
}

#[test]
fn the_name_of_a_reason_is_the_one_in_the_frame() {
    for reason in [
        CloseReason::Idle,
        CloseReason::Stopping,
        CloseReason::Replaced,
        CloseReason::Removed,
        CloseReason::Address,
        CloseReason::Limit,
        CloseReason::Rules,
        CloseReason::Protocol,
        CloseReason::BadFrame,
        CloseReason::BadOrder,
        CloseReason::TooLarge,
        CloseReason::Slow,
    ] {
        assert_eq!(serde_json::to_value(reason).unwrap(), reason.name());
    }
}
