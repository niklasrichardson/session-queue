//! The answer of the receiving computer. The outbox entry keeps the last
//! one, and the record of a finished transfer has the same outcomes and
//! codes.

use serde::{Deserialize, Serialize};

use super::ensure;
use super::values::{Digest, Time, TransferId};
use crate::names::is_valid_id;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Outcome {
    /// The message is in the recipient's queue.
    Stored,
    /// The control command was carried out.
    Applied,
    /// A result was kept but not delivered.
    Held,
    /// It was not stored or carried out, and never will be.
    Refused,
    /// The same, for now: try again.
    Later,
    /// The receiver cannot tell. A person must look.
    Unclear,
    /// The answer to a query: never stored or carried out.
    Unknown,
}

/// Why. Each code but `Removed` belongs to one outcome.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Code {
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
    /// Only in an outbox entry that waits: the registration is no longer in
    /// force. Never in a receipt.
    Removed,
}

impl Code {
    /// The outcome that this code explains.
    pub fn outcome(self) -> Option<Outcome> {
        Some(match self {
            Code::NoRule | Code::BadValue | Code::Time | Code::NotStored | Code::NotYours => {
                Outcome::Refused
            }
            Code::IdReused | Code::Pruned | Code::Crash => Outcome::Unclear,
            Code::Paused | Code::Limit | Code::StorageFull => Outcome::Later,
            Code::NoTask | Code::TaskExpired | Code::SecondResult | Code::ResultUnclear => {
                Outcome::Held
            }
            Code::Already | Code::FlagOnly | Code::StillAsleep => Outcome::Applied,
            Code::Removed => return None,
        })
    }
}

/// `code` can go with `outcome`: it belongs to it, and is there when it must
/// be.
pub fn check_code(outcome: Outcome, code: Option<Code>) -> Result<(), String> {
    let ok = match (outcome, code) {
        (_, Some(code)) => code.outcome() == Some(outcome),
        (Outcome::Stored | Outcome::Applied | Outcome::Unknown, None) => true,
        (_, None) => false,
    };
    ensure(ok, "the code does not fit the outcome")
}

/// A receipt as it was received. Which fields it has depends on the outcome.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Receipt {
    pub transfer_id: TransferId,
    pub outcome: Outcome,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code: Option<Code>,
    /// Of the content that the receiver's record is about.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub digest: Option<Digest>,
    /// The message ID on the receiving computer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub local_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stored_at: Option<Time>,
    /// In seconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retry_after: Option<u32>,
}

impl Receipt {
    pub fn check(&self) -> Result<(), String> {
        check_code(self.outcome, self.code)?;
        let done = matches!(
            self.outcome,
            Outcome::Stored | Outcome::Applied | Outcome::Held
        );
        ensure(
            self.digest.is_some() == done && self.stored_at.is_some() == done,
            "the digest and stored_at do not fit the outcome",
        )?;
        ensure(
            self.local_id.is_some() == (self.outcome == Outcome::Stored)
                && self.local_id.as_deref().is_none_or(is_valid_id),
            "the local_id does not fit the outcome",
        )?;
        ensure(
            self.retry_after.is_some() == (self.outcome == Outcome::Later)
                && self.retry_after.is_none_or(|s| (1..=3600).contains(&s)),
            "the retry_after does not fit the outcome",
        )
    }
}
