//! What the queue already says about the names of remote sessions: the alias
//! list `remotes.json` and the history `names.json` (`docs/BRIDGE.md`,
//! section 3.3).

use cq::bridge::aliases::{AliasError, AliasList};
use cq::bridge::history::History;
use cq::bridge::names::format_problem;
use cq::bridge::values::Registration;
use cq::bridge::{Bridge, ReadError};
use cq::error::{CqError, Result};
use cq::message::line_text;

use crate::rules::Rules;

/// This program in `written_by`.
pub const THIS_BRIDGE: &str = concat!("cq-bridge ", env!("CARGO_PKG_VERSION"));

pub struct Known {
    /// `None` when it is damaged or lost, or when nothing was ever accepted.
    pub list: Option<AliasList>,
    /// With everything that the list has for it.
    pub history: History,
}

impl Known {
    /// Read both files. Exit 5 when they cannot show which names were
    /// reserved and what was removed, and 70 when one cannot be read now.
    pub fn read(bridge: &Bridge) -> Result<Self> {
        let path = bridge.remotes();
        let (list, damage) = match AliasList::read(bridge) {
            Ok(list) => (Some(list), None),
            Err(AliasError::Format(fixed)) => {
                return Err(CqError::refused(format_problem(&fixed, THIS_BRIDGE)));
            }
            Err(AliasError::File(ReadError::Missing)) => (None, None),
            Err(AliasError::File(ReadError::Failed(e))) => {
                return Err(CqError::io(format!("read {}", path.display()), e));
            }
            Err(AliasError::File(ReadError::Damaged(problem))) => (None, Some(problem)),
        };
        let mut history = match (History::usable(bridge)?, damage) {
            (Some(history), _) => history,
            (None, None) => History::default(),
            (None, Some(problem)) => {
                return Err(CqError::refused(format!(
                    "{} is damaged, and there is no {} to repair it from: {}. Some names of remote sessions could be lost, so nothing in this queue was changed. Bring back an undamaged copy of one of the two, for example from a backup",
                    path.display(),
                    bridge.names().display(),
                    line_text(&problem, 200)
                )));
            }
        };
        if let Some(list) = &list {
            history.add(list);
        }
        Ok(Self { list, history })
    }

    /// The accepted copy without the computers and sessions that were marked
    /// as removed since it was written. Their rules go with them.
    pub fn without_removed(&self, accepted: &Rules) -> Rules {
        let stays = |registration: &Option<Registration>| {
            let registration = registration.as_ref();
            registration.is_some_and(|r| !self.history.is_removed(r))
        };
        let mut rules = accepted.clone();
        rules.computers.retain(|_, c| stays(&c.registration));
        rules.sessions.retain(|_, s| stays(&s.registration));
        rules
    }
}
