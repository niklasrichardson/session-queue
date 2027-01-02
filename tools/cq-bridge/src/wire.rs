//! The wire format of `docs/BRIDGE.md`, section 6: the frames, what each may
//! hold, and which receipt can answer which request. No network code. See
//! `stream` for reading and writing, `strict` for the JSON, `digest` for the
//! digest of a message or control command.
//!
//! A frame that breaks a rule here ends the connection, with the reason in
//! `Broken`. Only a bad name, length or hop count does not: `check_values`
//! finds it, and the answer is a receipt `refused` with `bad-value`.

mod digest;
#[cfg(test)]
mod fuzz;
pub mod stream;
mod strict;
#[cfg(test)]
mod tests;

use std::fmt;

use cq::bridge::MAX_SUBJECT_BYTES;
use cq::bridge::aliases::Command;
use cq::bridge::receipt::{Code, Outcome, Receipt};
use cq::bridge::values::{Time, TransferId};
use cq::message::{MAX_BODY_BYTES, MsgType, Status, breaks_line};
use cq::names::{is_valid_id, is_valid_name};
use cq::timefmt::parse_rfc3339_z;
use serde::{Deserialize, Serialize};

use strict::Fields;

/// The value of `protocol` in a `hello`.
pub const PROTOCOL: i64 = 1;

/// The longest `program` in a `hello`, in characters.
const MAX_PROGRAM_CHARS: usize = 32;

/// The type byte of a frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Hello = 1,
    Message = 2,
    Receipt = 3,
    Query = 4,
    Control = 5,
    Ping = 6,
    Pong = 7,
    Close = 8,
}

impl Kind {
    pub const ALL: [Kind; 8] = [
        Kind::Hello,
        Kind::Message,
        Kind::Receipt,
        Kind::Query,
        Kind::Control,
        Kind::Ping,
        Kind::Pong,
        Kind::Close,
    ];

    fn of(byte: u8) -> Option<Self> {
        Self::ALL.into_iter().find(|k| *k as u8 == byte)
    }

    /// The largest payload, in bytes.
    pub fn limit(self) -> usize {
        match self {
            Kind::Message => 160 * 1024,
            Kind::Hello | Kind::Receipt | Kind::Control => 4 * 1024,
            Kind::Query | Kind::Close => 1024,
            Kind::Ping | Kind::Pong => 64,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Kind::Hello => "hello",
            Kind::Message => "message",
            Kind::Receipt => "receipt",
            Kind::Query => "query",
            Kind::Control => "control",
            Kind::Ping => "ping",
            Kind::Pong => "pong",
            Kind::Close => "close",
        }
    }

    /// Every field that the payload can have.
    fn fields(self) -> &'static [&'static str] {
        match self {
            Kind::Hello => &["protocol", "program", "purpose", "time"],
            Kind::Message => &[
                "transfer_id",
                "type",
                "from",
                "to",
                "subject",
                "body",
                "hops",
                "status",
                "reply_to",
                "original_id",
                "created",
                "queued_at",
            ],
            Kind::Receipt => &[
                "transfer_id",
                "outcome",
                "code",
                "digest",
                "local_id",
                "stored_at",
                "retry_after",
            ],
            Kind::Query => &["transfer_id", "kind", "queued_at"],
            Kind::Control => &["transfer_id", "command", "from", "target", "queued_at"],
            Kind::Ping | Kind::Pong => &[],
            Kind::Close => &["reason"],
        }
    }
}

/// Why a side ends the connection.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum CloseReason {
    Idle,
    Stopping,
    Replaced,
    /// The computer or its key is no longer in force.
    Removed,
    Address,
    Limit,
    /// `bridge.toml` cannot be used now.
    Rules,
    Protocol,
    BadFrame,
    BadOrder,
    TooLarge,
    Slow,
}

impl CloseReason {
    /// As in the frame.
    pub fn name(self) -> &'static str {
        match self {
            CloseReason::Idle => "idle",
            CloseReason::Stopping => "stopping",
            CloseReason::Replaced => "replaced",
            CloseReason::Removed => "removed",
            CloseReason::Address => "address",
            CloseReason::Limit => "limit",
            CloseReason::Rules => "rules",
            CloseReason::Protocol => "protocol",
            CloseReason::BadFrame => "bad-frame",
            CloseReason::BadOrder => "bad-order",
            CloseReason::TooLarge => "too-large",
            CloseReason::Slow => "slow",
        }
    }
}

/// A frame that breaks a rule. It holds only words of this program, never
/// anything that was received, so it can be logged.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Broken {
    /// For the `close` frame.
    pub reason: CloseReason,
    /// `None` when the type is not known.
    kind: Option<Kind>,
    field: Option<&'static str>,
    problem: &'static str,
}

impl Broken {
    fn frame(kind: Kind, problem: &'static str) -> Self {
        Self {
            reason: CloseReason::BadFrame,
            kind: Some(kind),
            field: None,
            problem,
        }
    }

    fn field(kind: Kind, field: &'static str, problem: &'static str) -> Self {
        Self {
            field: Some(field),
            ..Self::frame(kind, problem)
        }
    }
}

impl fmt::Display for Broken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if let Some(kind) = self.kind {
            write!(f, "{} ", kind.name())?;
        }
        f.write_str("frame: ")?;
        if let Some(field) = self.field {
            write!(f, "{field} ")?;
        }
        f.write_str(self.problem)
    }
}

impl std::error::Error for Broken {}

/// Why the dialler connects.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Purpose {
    Queue,
    /// A check by `cq-bridge doctor`.
    Test,
}

#[derive(Clone, PartialEq, Eq, Serialize)]
pub struct Hello {
    /// Any whole number. The connection checks it: another one than
    /// `PROTOCOL` ends it with `protocol`, not with `bad-frame`.
    pub protocol: i64,
    /// The version of `cq-bridge`, for display. It cannot break a line.
    pub program: String,
    pub purpose: Purpose,
    /// The sender's clock.
    pub time: Time,
}

/// Without the text of the other side.
impl fmt::Debug for Hello {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Hello")
            .field("protocol", &self.protocol)
            .field("purpose", &self.purpose)
            .field("time", &self.time)
            .finish_non_exhaustive()
    }
}

/// One queue message. It has no field for a session ID, a path or a parent,
/// so none can be sent, and one that is received is an unknown field.
/// Only `check_values` gives the fields that are private here.
#[derive(Clone, PartialEq, Eq, Serialize)]
pub struct Message {
    pub transfer_id: TransferId,
    #[serde(rename = "type")]
    pub kind: MsgType,
    from: String,
    to: String,
    subject: String,
    body: String,
    hops: i64,
    /// Only for a result, and always there.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<Status>,
    /// The transfer ID of the task. Only for a result, and always there.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reply_to: Option<TransferId>,
    /// The ID that `cq send` printed.
    pub original_id: String,
    pub created: Time,
    pub queued_at: Time,
}

/// The values of a message that keep the queue rules.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct MessageValues<'a> {
    pub from: &'a str,
    pub to: &'a str,
    pub subject: &'a str,
    pub body: &'a str,
    pub hops: u32,
}

impl Message {
    /// `message` as it is sent. `to` is the name on the other computer, not
    /// the alias, and `reply_to` the transfer ID of the task. The session IDs
    /// and the parent are left out. `encode` checks the rest.
    pub fn new(
        transfer_id: TransferId,
        message: &cq::message::Message,
        to: &str,
        reply_to: Option<TransferId>,
        queued_at: Time,
    ) -> Result<Self, Broken> {
        // As `cq` reads it: a part of a second is possible, and is dropped.
        let created = parse_rfc3339_z(&message.created).ok_or(Broken::field(
            Kind::Message,
            "created",
            VALUE,
        ))?;
        Ok(Self {
            transfer_id,
            kind: message.kind,
            from: message.from.clone(),
            to: to.to_owned(),
            subject: message.subject.clone(),
            body: message.body.clone(),
            hops: message.hops.into(),
            status: message.status,
            reply_to,
            original_id: message.id.clone(),
            created: created.into(),
            queued_at,
        })
    }

    /// The names, the text and the hops, when they keep the queue rules. Call
    /// this after the lookup of the transfer ID, which needs only `digest`.
    /// The error is the code of the receipt `refused`.
    pub fn check_values(&self) -> Result<MessageValues<'_>, Code> {
        let hops = u32::from(self.kind == MsgType::Result);
        let ok = is_valid_name(&self.from)
            && is_valid_name(&self.to)
            && self.subject.len() <= MAX_SUBJECT_BYTES
            && self.body.len() <= MAX_BODY_BYTES
            && self.hops == i64::from(hops);
        if !ok {
            return Err(Code::BadValue);
        }
        Ok(MessageValues {
            from: &self.from,
            to: &self.to,
            subject: &self.subject,
            body: &self.body,
            hops,
        })
    }

    /// `receipt` can be the answer to this message.
    pub fn check_answer(&self, receipt: &Receipt) -> Result<(), Broken> {
        let original = Original::Message(self.kind);
        check_answer(&self.transfer_id, original, false, receipt)
    }
}

/// Without the text and the unchecked names.
impl fmt::Debug for Message {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Message")
            .field("transfer_id", &self.transfer_id)
            .field("kind", &self.kind)
            .finish_non_exhaustive()
    }
}

/// One control command. Only `check_values` gives the names.
#[derive(Clone, PartialEq, Eq, Serialize)]
pub struct Control {
    pub transfer_id: TransferId,
    pub command: Command,
    from: String,
    /// The session for `stop` and `wake`. None for `pause` and `resume`.
    #[serde(skip_serializing_if = "Option::is_none")]
    target: Option<String>,
    pub queued_at: Time,
}

/// The names of a control command that keep the queue rules.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct ControlValues<'a> {
    pub from: &'a str,
    pub target: Option<&'a str>,
}

impl Control {
    /// `target` is the name on the other computer, not the alias. `encode`
    /// checks that it fits the command.
    pub fn new(
        transfer_id: TransferId,
        command: Command,
        from: &str,
        target: Option<&str>,
        queued_at: Time,
    ) -> Self {
        Self {
            transfer_id,
            command,
            from: from.to_owned(),
            target: target.map(str::to_owned),
            queued_at,
        }
    }

    /// As `Message::check_values`, for the two names.
    pub fn check_values(&self) -> Result<ControlValues<'_>, Code> {
        let (from, target) = (&*self.from, self.target.as_deref());
        if is_valid_name(from) && target.is_none_or(is_valid_name) {
            Ok(ControlValues { from, target })
        } else {
            Err(Code::BadValue)
        }
    }

    /// `receipt` can be the answer to this command.
    pub fn check_answer(&self, receipt: &Receipt) -> Result<(), Broken> {
        let original = Original::Control(self.command);
        check_answer(&self.transfer_id, original, false, receipt)
    }
}

/// Without the unchecked names.
impl fmt::Debug for Control {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Control")
            .field("transfer_id", &self.transfer_id)
            .field("command", &self.command)
            .finish_non_exhaustive()
    }
}

/// What a query asks about.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum QueryKind {
    Message,
    Control,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Query {
    pub transfer_id: TransferId,
    pub kind: QueryKind,
    /// That of the outbox entry.
    pub queued_at: Time,
}

impl Query {
    /// `receipt` can be the answer to this query. `original` is what the
    /// outbox entry holds; the query does not say it.
    pub fn check_answer(&self, original: Original, receipt: &Receipt) -> Result<(), Broken> {
        debug_assert_eq!(self.kind, original.kind());
        check_answer(&self.transfer_id, original, true, receipt)
    }
}

/// What a receipt is about.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Original {
    Message(MsgType),
    Control(Command),
}

impl Original {
    /// For the `kind` of a query about it.
    pub fn kind(self) -> QueryKind {
        match self {
            Original::Message(_) => QueryKind::Message,
            Original::Control(_) => QueryKind::Control,
        }
    }

    /// A receiver that follows sections 6.5, 8, 9.2 and 11 can give this
    /// outcome and code. The reader has checked that they fit each other.
    fn allows(self, asked: bool, outcome: Outcome, code: Option<Code>) -> bool {
        let is_message = self.kind() == QueryKind::Message;
        let is_wake = self == Original::Control(Command::Wake);
        match outcome {
            Outcome::Stored => is_message,
            Outcome::Held => self == Original::Message(MsgType::Result),
            Outcome::Applied => {
                !is_message && (is_wake || matches!(code, None | Some(Code::Already)))
            }
            Outcome::Refused => match code {
                Some(Code::NotStored) => true,
                Some(Code::NotYours) => is_wake,
                // A refusal by the rules leaves no record for a query. Only
                // recovery writes one, and only for a message.
                Some(Code::NoRule) => !asked || is_message,
                _ => !asked,
            },
            // A pause does not stop a control command.
            Outcome::Later => !asked && (is_message || code != Some(Code::Paused)),
            Outcome::Unclear => true,
            Outcome::Unknown => asked,
        }
    }
}

/// `asked`: the request was a query.
fn check_answer(
    transfer_id: &TransferId,
    original: Original,
    asked: bool,
    receipt: &Receipt,
) -> Result<(), Broken> {
    if receipt.transfer_id != *transfer_id {
        let problem = "is not that of the request";
        return Err(Broken::field(Kind::Receipt, "transfer_id", problem));
    }
    if !original.allows(asked, receipt.outcome, receipt.code) {
        let problem = "the outcome or the code does not fit the request";
        return Err(Broken::frame(Kind::Receipt, problem));
    }
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Frame {
    Hello(Hello),
    Message(Message),
    Receipt(Receipt),
    Query(Query),
    Control(Control),
    Ping,
    Pong,
    Close(CloseReason),
}

const VALUE: &str = "has a wrong type or value";
const WITH_TYPE: &str = "does not fit the type";

impl Frame {
    /// Only a request has one here.
    pub fn transfer_id(&self) -> Option<&TransferId> {
        match self {
            Self::Message(message) => Some(&message.transfer_id),
            Self::Control(control) => Some(&control.transfer_id),
            Self::Query(query) => Some(&query.transfer_id),
            _ => None,
        }
    }

    pub fn kind(&self) -> Kind {
        match self {
            Frame::Hello(_) => Kind::Hello,
            Frame::Message(_) => Kind::Message,
            Frame::Receipt(_) => Kind::Receipt,
            Frame::Query(_) => Kind::Query,
            Frame::Control(_) => Kind::Control,
            Frame::Ping => Kind::Ping,
            Frame::Pong => Kind::Pong,
            Frame::Close(_) => Kind::Close,
        }
    }

    /// The payload, without the checks that `encode` does.
    fn payload(&self) -> Vec<u8> {
        #[derive(Serialize)]
        struct Close {
            reason: CloseReason,
        }
        let json = match self {
            Frame::Hello(f) => serde_json::to_vec(f),
            Frame::Message(f) => serde_json::to_vec(f),
            Frame::Receipt(f) => serde_json::to_vec(f),
            Frame::Query(f) => serde_json::to_vec(f),
            Frame::Control(f) => serde_json::to_vec(f),
            Frame::Ping | Frame::Pong => Ok(b"{}".to_vec()),
            Frame::Close(reason) => serde_json::to_vec(&Close { reason: *reason }),
        };
        json.expect("a frame always serialises")
    }

    fn parse(kind: Kind, payload: &[u8]) -> Result<Self, Broken> {
        let mut fields = Fields::read(kind, payload)?;
        Ok(match kind {
            Kind::Hello => Frame::Hello(hello(&mut fields)?),
            Kind::Message => Frame::Message(message(&mut fields)?),
            Kind::Receipt => Frame::Receipt(receipt(&mut fields)?),
            Kind::Query => Frame::Query(Query {
                transfer_id: fields.required("transfer_id")?,
                kind: fields.required("kind")?,
                queued_at: fields.required("queued_at")?,
            }),
            Kind::Control => Frame::Control(control(&mut fields)?),
            Kind::Ping => Frame::Ping,
            Kind::Pong => Frame::Pong,
            Kind::Close => Frame::Close(fields.required("reason")?),
        })
    }
}

fn hello(fields: &mut Fields) -> Result<Hello, Broken> {
    let hello = Hello {
        protocol: fields.required("protocol")?,
        program: fields.required("program")?,
        purpose: fields.required("purpose")?,
        time: fields.required("time")?,
    };
    if hello.program.chars().count() > MAX_PROGRAM_CHARS || hello.program.chars().any(breaks_line) {
        return Err(Broken::field(Kind::Hello, "program", VALUE));
    }
    Ok(hello)
}

fn message(fields: &mut Fields) -> Result<Message, Broken> {
    let message = Message {
        transfer_id: fields.required("transfer_id")?,
        kind: fields.required("type")?,
        from: fields.required("from")?,
        to: fields.required("to")?,
        subject: fields.required("subject")?,
        body: fields.required("body")?,
        hops: fields.required("hops")?,
        status: fields.optional("status")?,
        reply_to: fields.optional("reply_to")?,
        original_id: fields.required("original_id")?,
        created: fields.required("created")?,
        queued_at: fields.required("queued_at")?,
    };
    let is_result = message.kind == MsgType::Result;
    for (field, there) in [
        ("status", message.status.is_some()),
        ("reply_to", message.reply_to.is_some()),
    ] {
        if there != is_result {
            return Err(Broken::field(Kind::Message, field, WITH_TYPE));
        }
    }
    if !is_valid_id(&message.original_id) {
        return Err(Broken::field(Kind::Message, "original_id", VALUE));
    }
    Ok(message)
}

fn receipt(fields: &mut Fields) -> Result<Receipt, Broken> {
    let receipt = Receipt {
        transfer_id: fields.required("transfer_id")?,
        outcome: fields.required("outcome")?,
        code: fields.optional("code")?,
        digest: fields.optional("digest")?,
        local_id: fields.optional("local_id")?,
        stored_at: fields.optional("stored_at")?,
        retry_after: fields.optional("retry_after")?,
    };
    receipt.check().map_err(|_| {
        let problem = "a field is missing, not valid, or does not fit the outcome";
        Broken::frame(Kind::Receipt, problem)
    })?;
    Ok(receipt)
}

fn control(fields: &mut Fields) -> Result<Control, Broken> {
    let control = Control {
        transfer_id: fields.required("transfer_id")?,
        command: fields.required("command")?,
        from: fields.required("from")?,
        target: fields.optional("target")?,
        queued_at: fields.required("queued_at")?,
    };
    if control.target.is_some() != control.command.for_session() {
        let problem = "does not fit the command";
        return Err(Broken::field(Kind::Control, "target", problem));
    }
    Ok(control)
}
