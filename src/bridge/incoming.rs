//! What the receiving computer keeps of a transfer: the message on its way
//! into the queue, and the record that says what became of it, so that a
//! retry never publishes a message twice.

use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::aliases::Command;
use super::receipt::{Code, Outcome, check_code};
use super::values::{ComputerName, Digest, Registration, Time, TransferId};
use super::{Record, check_message, ensure, folder_name, stem};
use crate::message::{Message, MsgType};
use crate::names::{is_valid_id, is_valid_name};

/// Where a message came from: the field `remote` of its file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Remote {
    pub computer: ComputerName,
    /// The one of the alias.
    pub registration: Registration,
    pub transfer_id: TransferId,
    /// The sender's name on its own computer.
    pub from: String,
    /// The message ID and its time there, for display.
    pub original_id: String,
    pub created: Time,
}

/// Whether a message in the queue came from a remote session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Origin {
    /// It has no field `remote`, or is not JSON.
    Local,
    Remote(Remote),
    /// It has the field, but nobody can read it.
    Unreadable,
}

impl Origin {
    /// From the contents of a message file.
    pub fn of(bytes: &[u8]) -> Self {
        let value = serde_json::from_slice::<Value>(bytes).ok();
        match value.as_ref().and_then(|v| v.get("remote")) {
            None => Origin::Local,
            Some(remote) => Remote::deserialize(remote).map_or(Origin::Unreadable, Origin::Remote),
        }
    }
}

/// A message from a remote session, in `staging/`, in `held/` and in the
/// queue: a normal message with the alias as sender and the field `remote`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Received {
    #[serde(flatten)]
    pub message: Message,
    pub remote: Remote,
}

impl Record for Received {
    /// In `staging/` and `held/` the file is named after the transfer ID, in
    /// the folder of the computer. In the queue it is named after the message
    /// ID.
    fn check(&self, path: &Path) -> Result<(), String> {
        check_message(&self.message)?;
        let place = if stem(path) == self.remote.transfer_id.as_str() {
            folder_name(path) == self.remote.computer.as_str()
        } else {
            stem(path) == self.message.id
        };
        ensure(
            place,
            "the file is not named after the transfer, in the folder of the computer, \
             or after the message",
        )?;
        ensure(
            self.remote.computer.has_alias(&self.message.from)
                && self.remote.registration.is_session(),
            "the sender or the registration is not that of an alias on the computer",
        )?;
        ensure(
            is_valid_name(&self.remote.from) && is_valid_id(&self.remote.original_id),
            "invalid from or original_id in remote",
        )
    }
}

/// Where a message goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Target {
    /// `inbox/<to>/`
    Inbox,
    /// `held/`, for a result that is not delivered.
    Held,
}

/// What was transferred. `kind` is `message` or `control`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum Content {
    Message {
        #[serde(rename = "type")]
        kind: MsgType,
        to: String,
        target: Target,
        /// The message ID on this computer.
        local_id: String,
        /// For a result: the transfer ID of the task, which finds the entry
        /// of that task when the message is gone.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reply_to_transfer: Option<TransferId>,
        /// For the target `held`: why. The final record keeps it, whatever
        /// its own code is.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        held_code: Option<Code>,
    },
    Control {
        command: Command,
        /// The local session, for `stop` and `wake`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        target: Option<String>,
    },
}

/// The record in `prepared/`, written before the message is published or the
/// command carried out.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Prepared {
    pub transfer_id: TransferId,
    /// The one of the alias that sent it.
    pub registration: Registration,
    pub digest: Digest,
    /// By the clock of the sending computer.
    pub queued_at: Time,
    /// The sender's name on its own computer.
    pub from: String,
    #[serde(flatten)]
    pub content: Content,
}

impl Record for Prepared {
    fn check(&self, path: &Path) -> Result<(), String> {
        ensure(
            stem(path) == self.transfer_id.as_str(),
            "the file is not named after the transfer ID",
        )?;
        ensure(
            self.registration.is_session() && is_valid_name(&self.from),
            "the registration or from is not that of a session",
        )?;
        match &self.content {
            Content::Message {
                kind,
                to,
                target,
                local_id,
                reply_to_transfer,
                held_code,
            } => {
                ensure(
                    is_valid_name(to) && is_valid_id(local_id),
                    "invalid to or local_id",
                )?;
                let result = *kind == MsgType::Result;
                ensure(
                    *target == Target::Inbox || result,
                    "only a result can be held",
                )?;
                ensure(
                    reply_to_transfer.is_some() == result,
                    "only a result, and every result, has reply_to_transfer",
                )?;
                match target {
                    Target::Held => check_code(Outcome::Held, *held_code),
                    Target::Inbox => {
                        ensure(held_code.is_none(), "only a held result has held_code")
                    }
                }
            }
            Content::Control { command, target } => ensure(
                target.is_some() == command.for_session()
                    && target.as_deref().is_none_or(is_valid_name),
                "the target does not fit the command",
            ),
        }
    }
}

/// The record in `receipts/`: the prepared one, unchanged, with what became
/// of it. The answer to the same transfer always comes from it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Finished {
    #[serde(flatten)]
    pub transfer: Prepared,
    pub outcome: Outcome,
    /// For the outcome `held` it is the `held_code`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code: Option<Code>,
    /// When the record was written, for every outcome.
    pub stored_at: Time,
}

impl Finished {
    /// The outcome and its code can end this transfer. A check that fails
    /// before the prepared record is written leaves no record, so most codes
    /// of a receipt are never here.
    fn fits(&self) -> bool {
        let (target, held_code, command) = match &self.transfer.content {
            Content::Message {
                target, held_code, ..
            } => (Some(*target), *held_code, None),
            Content::Control { command, .. } => (None, None, Some(*command)),
        };
        match self.outcome {
            Outcome::Stored => target == Some(Target::Inbox),
            Outcome::Held => target == Some(Target::Held) && self.code == held_code,
            Outcome::Applied => command.is_some(),
            Outcome::Refused => match self.code {
                Some(Code::NotStored) => true,
                Some(Code::NoRule) => target == Some(Target::Inbox),
                Some(Code::NotYours) => command == Some(Command::Wake),
                _ => false,
            },
            Outcome::Unclear => self.code == Some(Code::Crash),
            Outcome::Later | Outcome::Unknown => false,
        }
    }
}

impl Record for Finished {
    fn check(&self, path: &Path) -> Result<(), String> {
        self.transfer.check(path)?;
        check_code(self.outcome, self.code)?;
        ensure(
            self.fits(),
            "the outcome or the code does not fit the transfer",
        )
    }
}

/// The contents of `replay.json`. A transfer without a record that was queued
/// at this time or before may have had one that was pruned.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Replay {
    pub time: Time,
}

impl Record for Replay {
    fn check(&self, _path: &Path) -> Result<(), String> {
        Ok(())
    }
}
