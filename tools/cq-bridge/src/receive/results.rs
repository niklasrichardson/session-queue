//! Results (`docs/BRIDGE.md`, section 9.2): which task a result answers, and
//! the note about it in the entry of that task.

use cq::bridge::outgoing::{self, Entry, ResultNote, State};

use super::*;
use crate::send::{line, move_to_sent, with_state};

/// How long after its task a result is accepted.
const WINDOW: i64 = 14 * DAY;

/// Where a message goes, and what it says about its task.
#[derive(Default)]
pub struct Place {
    /// Why it is held. `None`: it goes to the inbox.
    pub held: Option<Code>,
    /// For a result: the message ID of the task here.
    pub reply_to: Option<String>,
}

impl Step<'_> {
    /// The task with this transfer ID that was sent to the computer. The
    /// entry in `sent/` counts when there are two. One that is damaged
    /// answers nothing, and the sender logs it.
    fn task(&self, id: &TransferId) -> Result<Option<(Folder, Entry)>, Stop> {
        for folder in [Folder::Sent, Folder::Outbox] {
            let path = self.bridge.transfer(folder, self.computer, id);
            let entry = match bridge::read::<Entry>(&path) {
                Ok(entry) => entry,
                Err(ReadError::Missing) => continue,
                Err(ReadError::Damaged(_)) => return Ok(None),
                Err(e) => return Err(unreadable(&path, e)),
            };
            let is_task = matches!(
                &entry.content,
                outgoing::Content::Message { message, .. } if message.kind == MsgType::Task
            );
            return Ok(is_task.then_some((folder, entry)));
        }
        Ok(None)
    }

    /// The checks for a result that the rules allow, in their order. `to` is
    /// its recipient, and `id` the transfer ID of the task.
    pub(super) fn place(&self, id: &TransferId, to: &str, from: &Sender) -> Result<Place, Stop> {
        let no_task = Place {
            held: Some(Code::NoTask),
            reply_to: None,
        };
        let Some((_, entry)) = self.task(id)? else {
            return Ok(no_task);
        };
        let outgoing::Content::Message {
            message, result, ..
        } = &entry.content
        else {
            return Ok(no_task);
        };
        let was_sent = matches!(entry.state, State::Tried | State::Unclear | State::Stored);
        if entry.registration != *from.registration || message.from != to || !was_sent {
            return Ok(no_task);
        }
        let age = self.now.as_second() - entry.queued_at.get().as_second();
        let held = if age >= WINDOW {
            Some(Code::TaskExpired)
        } else if let Some(note) = result {
            self.is_in_the_way(note)?
        } else {
            None
        };
        Ok(Place {
            held,
            reply_to: Some(message.id.clone()),
        })
    }

    /// Why no other result may take the place of the noted one. About one
    /// that was unclear, its record decides, which the owner can settle.
    fn is_in_the_way(&self, note: &ResultNote) -> Result<Option<Code>, Stop> {
        if !note.unclear {
            return Ok(Some(Code::SecondResult));
        }
        let record = read::<Finished>(&self.bridge.receipt(&note.transfer_id))?;
        Ok(match record.map(|r| r.outcome) {
            Some(Outcome::Refused) => None,
            Some(Outcome::Unclear) | None => Some(Code::ResultUnclear),
            Some(_) => Some(Code::SecondResult),
        })
    }

    /// The note of this result in the entry of its task, when it says that
    /// the result was published.
    pub(super) fn noted(&self, record: &Prepared) -> Result<Option<ResultNote>, Stop> {
        let Some(id) = answers(record) else {
            return Ok(None);
        };
        let content = self.task(id)?.map(|(_, entry)| entry.content);
        Ok(match content {
            Some(outgoing::Content::Message { result, .. }) => {
                result.filter(|n| n.transfer_id == record.transfer_id && !n.unclear)
            }
            _ => None,
        })
    }

    /// Step 9: note the result in the entry of its task, which is stored
    /// then. Doing it again changes nothing. For anything but a result in an
    /// inbox there is nothing to do.
    pub(super) fn note(&mut self, record: &Prepared, unclear: bool) -> Result<(), Stop> {
        let Some(id) = answers(record) else {
            return Ok(());
        };
        let Some((folder, mut entry)) = self.task(id)? else {
            self.say_not_noted(record, id);
            return Ok(());
        };
        let old = entry.clone();
        let (outgoing::Content::Message { result, .. }, Content::Message { local_id, .. }) =
            (&mut entry.content, &record.content)
        else {
            return Ok(());
        };
        let is_noted = match result {
            None => false,
            // That it was published stays true.
            Some(n) if n.transfer_id == record.transfer_id => unclear || !n.unclear,
            Some(n) => {
                if self.is_in_the_way(n)?.is_some() {
                    self.say_not_noted(record, id);
                    return Ok(());
                }
                false
            }
        };
        if !is_noted {
            *result = Some(ResultNote {
                transfer_id: record.transfer_id.clone(),
                local_id: local_id.clone(),
                time: self.now.into(),
                unclear,
            });
        }
        // The task arrived, whatever its receipts said. What the owner has
        // settled stays.
        if !entry.state.is_final() && entry.tries > 0 {
            entry = with_state(&entry, State::Stored, None, self.now);
        }
        let path = self.bridge.transfer(folder, self.computer, id);
        if entry == old {
            self.make_durable(&path)?;
        } else {
            let result = self.bridge.write(&path, &entry);
            result.map_err(failed("write", &path))?;
            if entry.state != old.state {
                self.lines.push(line(&entry));
            }
        }
        fsutil::step_done("receive.noted");
        if folder == Folder::Outbox && entry.state.is_final() {
            move_to_sent(self.bridge, &entry)?;
            self.of.say_moved(self.computer);
        }
        Ok(())
    }

    fn say_not_noted(&mut self, record: &Prepared, task: &TransferId) {
        self.lines.push(format!(
            "in result not noted computer={} transfer={} task={task}",
            self.computer, record.transfer_id
        ));
    }
}

/// The transfer ID of the task that a result in an inbox answers.
fn answers(record: &Prepared) -> Option<&TransferId> {
    match &record.content {
        Content::Message {
            target: Target::Inbox,
            reply_to_transfer,
            ..
        } => reply_to_transfer.as_ref(),
        _ => None,
    }
}
