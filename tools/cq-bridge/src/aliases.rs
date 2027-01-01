//! What the queue already says about the names of remote sessions: the alias
//! list `remotes.json` and the history `names.json` (`docs/BRIDGE.md`,
//! section 3.3).

use cq::bridge::aliases::{AliasError, AliasList};
use cq::bridge::history::History;
use cq::bridge::names::format_problem;
use cq::bridge::values::Registration;
use cq::bridge::{Bridge, Folder, ReadError};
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
    /// What the next write makes again, and why, for the log and the owner.
    pub repairs: Vec<String>,
}

impl Known {
    /// Read both files. Exit 5 when they cannot show which names were
    /// reserved and what was removed, or may be those of another queue, and
    /// 70 when one cannot be read now.
    pub fn read(bridge: &Bridge) -> Result<Self> {
        bridge.check_not_redirected([bridge.folder(Folder::Tmp)])?;
        let path = bridge.remotes();
        let names = bridge.names();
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
        let mut repairs = Vec::new();
        let mut history = match (History::usable(bridge)?, damage) {
            (Some(history), damage) => {
                if list.is_none() {
                    let why = damage.map_or("was missing".to_owned(), |problem| {
                        format!("was damaged ({})", line_text(&problem, 200))
                    });
                    repairs.push(format!(
                        "{} {why}, and was made again from {}, the accepted copy and bridge.toml. It does not show removed sessions any more; their names stay reserved",
                        path.display(),
                        names.display()
                    ));
                }
                history
            }
            (None, None) => {
                if list.is_some() {
                    repairs.push(format!(
                        "{} was missing, and was made again from {}. What only it had is not known any more",
                        names.display(),
                        path.display()
                    ));
                }
                History::default()
            }
            (None, Some(problem)) => {
                return Err(CqError::refused(format!(
                    "{} is damaged, and there is no {} to repair it from: {}. Some names of remote sessions could be lost, so nothing in this queue was changed. Bring back an undamaged copy of one of the two, for example from a backup. Without one, move remotes.json out of bridge/, which counts as a first use. Then everything that it had is lost: the names of old remote sessions, which a session here could get, and what cq remote clean has removed, which has access again if the accepted copy and bridge.toml still have it",
                    path.display(),
                    names.display(),
                    line_text(&problem, 200)
                )));
            }
        };
        if let Some(list) = &list {
            history.add(list);
        }
        Ok(Self {
            list,
            history,
            repairs,
        })
    }

    /// The queue follows the same copy as in `seen`, and nothing more was
    /// removed. The sessions in the list follow from these two.
    pub fn is_as_in(&self, seen: &History) -> bool {
        self.history.accepted == seen.accepted && self.history.removed == seen.removed
    }

    /// Exit 5 when `accepted` is not the copy that this queue follows: it is
    /// that of another settings folder, or an older one.
    pub fn check_followed(&self, accepted: &Rules) -> Result<()> {
        let (Some(known), Some(own)) = (&self.history.accepted, &accepted.stamp) else {
            return Ok(());
        };
        if known.id != own.id {
            return Err(CqError::refused(
                "another settings folder manages this queue: names.json has the id of another accepted copy. So nothing is in force here. If the accepted copy here was lost and made again, this is the same. Use the other settings folder, or let the owner take the queue over with cq-bridge accept",
            ));
        }
        if known.revision > own.revision {
            return Err(CqError::refused(format!(
                "the accepted copy is out of date: it has revision {}, and names.json has {}. It can come from a backup and have what was removed since, so nothing is in force. cq-bridge accept starts from an empty copy",
                own.revision, known.revision
            )));
        }
        Ok(())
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

#[cfg(test)]
pub(crate) mod tests;
