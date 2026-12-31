//! What the receiving computer keeps of a transfer: the message on its way
//! into the queue, and the record that says what became of it, so that a
//! retry never publishes a message twice.

use std::path::Path;

use serde::{Deserialize, Serialize};

use super::aliases::Command;
use super::receipt::{Code, Outcome, check_code};
use super::values::{Digest, Registration, Time, TransferId};
use super::{Record, check_message, ensure, is_alias_on, stem};
use crate::message::{Message, MsgType};
use crate::names::{is_valid_id, is_valid_name};

/// Where a message came from: the field `remote` of its file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Remote {
    pub computer: String,
    /// The one of the alias.
    pub registration: Registration,
    pub transfer_id: TransferId,
    /// The sender's name on its own computer.
    pub from: String,
    /// The message ID and its time there, for display.
    pub original_id: String,
    pub created: Time,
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
    /// the queue after the message ID.
    fn check(&self, path: &Path) -> Result<(), String> {
        check_message(&self.message)?;
        ensure(
            [self.remote.transfer_id.as_str(), &self.message.id].contains(&stem(path)),
            "the file is not named after the transfer or the message",
        )?;
        ensure(
            is_alias_on(&self.message.from, &self.remote.computer)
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
    /// Why a result is held.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code: Option<Code>,
}

impl Prepared {
    /// Everything but the code, which the outcome can change.
    fn check_transfer(&self, path: &Path) -> Result<(), String> {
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
            } => {
                ensure(
                    is_valid_name(to) && is_valid_id(local_id),
                    "invalid to or local_id",
                )?;
                ensure(
                    *target == Target::Inbox || *kind == MsgType::Result,
                    "only a result can be held",
                )
            }
            Content::Control { command, target } => ensure(
                target.is_some() == command.for_session()
                    && target.as_deref().is_none_or(is_valid_name),
                "the target does not fit the command",
            ),
        }
    }

    fn target(&self) -> Option<Target> {
        match &self.content {
            Content::Message { target, .. } => Some(*target),
            Content::Control { .. } => None,
        }
    }
}

impl Record for Prepared {
    fn check(&self, path: &Path) -> Result<(), String> {
        self.check_transfer(path)?;
        match (self.target(), self.code) {
            (Some(Target::Held), code) => check_code(Outcome::Held, code),
            (_, code) => ensure(code.is_none(), "only a held result has a code"),
        }
    }
}

/// The record in `receipts/`: the prepared one with what became of it. The
/// answer to the same transfer always comes from it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Finished {
    /// With the code of the outcome.
    #[serde(flatten)]
    pub transfer: Prepared,
    pub outcome: Outcome,
    /// When the record was written, for every outcome.
    pub stored_at: Time,
}

impl Record for Finished {
    fn check(&self, path: &Path) -> Result<(), String> {
        self.transfer.check_transfer(path)?;
        check_code(self.outcome, self.transfer.code)?;
        let fits = match self.outcome {
            Outcome::Stored => self.transfer.target() == Some(Target::Inbox),
            Outcome::Held => self.transfer.target() == Some(Target::Held),
            Outcome::Applied => self.transfer.target().is_none(),
            Outcome::Refused | Outcome::Unclear => true,
            Outcome::Later | Outcome::Unknown => false,
        };
        ensure(fits, "the outcome does not fit the transfer")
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
