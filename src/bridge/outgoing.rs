//! The outbox entry: one message or control command to another computer.
//! `cq` makes it in `outbox/<computer>/`. After that the bridge owns it, and
//! moves it to `sent/<computer>/` when it is finished.

use std::path::Path;

use serde::{Deserialize, Serialize};

use super::aliases::Command;
use super::receipt::{Code, Outcome, Receipt};
use super::values::{ComputerName, Registration, Time, TransferId};
use super::{Record, check_message, ensure, folder_name, stem};
use crate::message::{Message, MsgType};
use crate::names::{is_valid_id, is_valid_name};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum State {
    /// Not sent, or the receiver said that it stored nothing.
    Waiting,
    /// Sending was started. The receiver may have it.
    Tried,
    /// Expired after a try, with no clear receipt.
    Unclear,
    Stored,
    Applied,
    Held,
    Refused,
    /// Not delivered, for certain.
    Expired,
}

impl State {
    /// Nothing changes the state any more.
    pub fn is_final(self) -> bool {
        !matches!(self, State::Waiting | State::Tried | State::Unclear)
    }

    /// An entry in this state can have `code`. The code belongs to the state:
    /// a change to another state sets or clears it. Only an entry that expires
    /// while it waits keeps it, to say why it had to wait. `refused` always
    /// has a code.
    fn allows(self, code: Option<Code>) -> bool {
        let Some(code) = code else {
            return self != State::Refused;
        };
        let of = code.outcome();
        match self {
            State::Waiting | State::Expired => {
                of == Some(Outcome::Later) || matches!(code, Code::NoRule | Code::Removed)
            }
            State::Unclear => of == Some(Outcome::Unclear),
            State::Tried | State::Stored => false,
            State::Applied => of == Some(Outcome::Applied),
            State::Held => of == Some(Outcome::Held),
            State::Refused => of == Some(Outcome::Refused),
        }
    }
}

/// The result that came back for a task.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResultNote {
    pub transfer_id: TransferId,
    /// The message ID of the result on this computer.
    pub local_id: String,
    pub time: Time,
    /// Nobody knows whether the result was published.
    pub unclear: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Control {
    pub command: Command,
    pub from: String,
    /// An alias, or the name of the computer.
    pub target: String,
}

/// What the entry carries. `kind` is `message` or `control`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum Content {
    Message {
        /// As `cq send` writes it, with `to` as the alias, and without
        /// session IDs.
        message: Box<Message>,
        /// For a result: the transfer ID of the task.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reply_to_transfer: Option<TransferId>,
        /// For a task: its result.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        result: Option<ResultNote>,
    },
    Control {
        control: Control,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Entry {
    pub transfer_id: TransferId,
    pub computer: ComputerName,
    /// The one of the alias that the entry was made for, or of the computer
    /// for `pause` and `resume`. It never changes.
    pub registration: Registration,
    #[serde(flatten)]
    pub content: Content,
    pub state: State,
    pub queued_at: Time,
    pub expires_at: Time,
    pub tries: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_try: Option<Time>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_try: Option<Time>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code: Option<Code>,
    /// When the state became final.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finished_at: Option<Time>,
    /// The last one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub receipt: Option<Receipt>,
    /// The sender was told that this was not delivered, or is unclear.
    pub noticed: bool,
}

impl Entry {
    fn check_content(&self) -> Result<(), String> {
        match &self.content {
            Content::Message {
                message,
                reply_to_transfer,
                result,
            } => {
                check_message(message)?;
                ensure(
                    self.computer.has_alias(&message.to) && self.registration.is_session(),
                    "the recipient or the registration is not that of an alias on the computer",
                )?;
                let is_result = message.kind == MsgType::Result;
                ensure(
                    message.reply_to.is_some() == is_result
                        && reply_to_transfer.is_some() == is_result,
                    "only a result, and every result, has reply_to and reply_to_transfer",
                )?;
                ensure(
                    result.is_none() || message.kind == MsgType::Task,
                    "only a task has a result",
                )?;
                ensure(
                    result.as_ref().is_none_or(|r| is_valid_id(&r.local_id)),
                    "the local_id of the result is not valid",
                )?;
                ensure(
                    self.state != State::Applied && (self.state != State::Held || is_result),
                    "the state does not fit the message",
                )
            }
            Content::Control { control } => {
                ensure(is_valid_name(&control.from), "invalid from")?;
                let target = if control.command.for_session() {
                    self.computer.has_alias(&control.target) && self.registration.is_session()
                } else {
                    control.target == self.computer.as_str() && !self.registration.is_session()
                };
                ensure(
                    target,
                    "the target or the registration does not fit the command",
                )?;
                ensure(
                    !matches!(self.state, State::Stored | State::Held),
                    "the state does not fit a control command",
                )
            }
        }
    }
}

impl Record for Entry {
    fn check(&self, path: &Path) -> Result<(), String> {
        ensure(
            stem(path) == self.transfer_id.as_str(),
            "the file is not named after the transfer ID",
        )?;
        ensure(
            folder_name(path) == self.computer.as_str(),
            "the file is not in the folder of the computer",
        )?;
        ensure(
            self.state.is_final() || path.parent().map(folder_name) != Some("sent"),
            "the entry is not finished, but in sent/",
        )?;
        ensure(
            self.state.allows(self.code),
            "the code does not fit the state",
        )?;
        self.check_content()?;
        ensure(
            self.finished_at.is_some() == self.state.is_final(),
            "finished_at does not fit the state",
        )?;
        ensure(
            self.last_try.is_some() == (self.tries > 0),
            "last_try does not fit tries",
        )?;
        ensure(
            self.tries > 0 || matches!(self.state, State::Waiting | State::Expired),
            "the state needs a try",
        )?;
        let Some(receipt) = &self.receipt else {
            return Ok(());
        };
        receipt.check().map_err(|e| format!("receipt: {e}"))?;
        ensure(
            receipt.transfer_id == self.transfer_id,
            "the receipt is for another transfer",
        )
    }
}
