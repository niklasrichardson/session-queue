//! What a remote computer set here: a hold, which pauses the queue, and a
//! stop flag, which puts one local session to sleep. Each is a file of its
//! own, next to the owner's `PAUSE` and the session's `sleep/<name>`, so that
//! nobody can end what somebody else set. A file that cannot be read still
//! counts.

use std::path::Path;

use serde::{Deserialize, Serialize};

use super::values::{ComputerName, Registration, Time, TransferId};
use super::{Record, ensure, folder_name, stem};
use crate::names::is_valid_name;

/// The contents of `holds/<registration>.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Hold {
    pub computer: ComputerName,
    /// The alias that asked.
    pub by: String,
    pub time: Time,
    pub transfer_id: TransferId,
}

/// The contents of `stops/<registration>/<name>.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Stop {
    /// The alias that asked.
    pub by: String,
    pub time: Time,
    pub transfer_id: TransferId,
    /// `asked by <computer>`
    pub reason: String,
}

fn is_computer_registration(s: &str) -> bool {
    Registration::try_from(s.to_owned()).is_ok_and(|r| !r.is_session())
}

impl Record for Hold {
    fn check(&self, path: &Path) -> Result<(), String> {
        ensure(
            is_computer_registration(stem(path)),
            "the file is not named after a computer's registration",
        )?;
        ensure(
            self.computer.has_alias(&self.by),
            "by is not an alias on the computer",
        )
    }
}

impl Record for Stop {
    fn check(&self, path: &Path) -> Result<(), String> {
        ensure(
            is_valid_name(stem(path)) && is_computer_registration(folder_name(path)),
            "the file is not named after a session in the folder of a registration",
        )?;
        let computer = self.by.split('-').next().unwrap_or("");
        let computer = ComputerName::try_from(computer.to_owned())?;
        ensure(computer.has_alias(&self.by), "by is not an alias")?;
        ensure(
            self.reason == format!("asked by {computer}"),
            "the reason is not the fixed text",
        )
    }
}
