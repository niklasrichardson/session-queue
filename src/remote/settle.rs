//! `cq remote settle`: the owner says what became of a transfer that no
//! program can tell, or drops a held result (docs/BRIDGE.md, 10.6). It
//! changes records only, and never sends or publishes. One durable write
//! decides: the outbox entry, or the record in `receipts/`.

use std::path::Path;

use super::{
    View, found, held_code, held_line, known, no_transfer, not_only_of, outgoing_line, record_line,
    shown_state, word,
};
use crate::ask::{self, Terminal};
use crate::bridge::incoming::{self, Finished, Prepared, Received, Target};
use crate::bridge::names::Aliases;
use crate::bridge::outgoing::{Content, Entry, State};
use crate::bridge::receipt::{Code, Outcome};
use crate::bridge::values::{ComputerName, Registration, Time, TransferId};
use crate::bridge::{Bridge, Folder, locks};
use crate::error::{CqError, Result};
use crate::fsutil;
use crate::message::MsgType;
use crate::root::Root;
use crate::timefmt;

/// What the owner says about a transfer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, clap::ValueEnum)]
#[serde(rename_all = "kebab-case")]
pub enum Settled {
    /// The message is in the queue of the computer that it went to.
    Stored,
    /// The result was kept there, but not delivered.
    Held,
    /// The control command was carried out.
    Applied,
    /// The message or result is not there, and never will be.
    NotStored,
    /// The control command was not carried out, and never will be.
    NotApplied,
    /// Delete a held result. Its record stays.
    Drop,
}

/// The files that are about one transfer. There is one at a time.
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone, PartialEq)]
enum Case {
    /// Sent from here: the entry, in `outbox/` or already in `sent/`.
    Outgoing { entry: Entry, moved: bool },
    /// Received here. The record of a held result can be pruned before the
    /// result is dropped. With neither, nothing is held, which is what `drop`
    /// asks for.
    Incoming {
        record: Option<Finished>,
        /// Only looked at for `held` and `drop`.
        held: Option<Received>,
    },
}

impl Case {
    /// The case of the transfer `id`, or exit 6. A file that cannot be read
    /// is exit 70: nobody can tell what it says.
    fn find(
        view: &View,
        computer: &ComputerName,
        id: &TransferId,
        outcome: Settled,
    ) -> Result<Self> {
        let path = |folder| view.bridge.transfer(folder, computer, id);
        // The lock of `computer` guards the files of `computer` only.
        let check_owner =
            |registration: &Registration, path: &Path| match view.registered(registration) {
                Some(owner) if owner != *computer => Err(not_only_of(computer, path)),
                _ => Ok(()),
            };
        // An entry moves from `outbox/` to `sent/`. In both, the one in
        // `sent/` counts.
        let waiting = found::<Entry>(&path(Folder::Outbox))?;
        let sent = found::<Entry>(&path(Folder::Sent))?;
        let moved = sent.is_some();
        if let Some(entry) = sent.or(waiting) {
            let folder = if moved { Folder::Sent } else { Folder::Outbox };
            check_owner(&entry.registration, &path(folder))?;
            return Ok(Case::Outgoing { entry, moved });
        }
        let receipt = view.bridge.receipt(id);
        let record = found::<Finished>(&receipt)?;
        if let Some(record) = &record {
            match view.computer_of(record) {
                Some(owner) if owner == *computer => {
                    check_owner(&record.transfer.registration, &receipt)?;
                }
                Some(_) => return Err(no_transfer(computer, id.as_str())),
                None => {
                    return Err(CqError::refused(format!(
                        "nobody can tell which computer the record {} belongs to, because its registration is not in remotes.json or names.json any more. So it cannot be settled. Nothing was changed.",
                        receipt.display()
                    )));
                }
            }
        }
        if record.is_none() && found::<Prepared>(&path(Folder::Prepared))?.is_some() {
            return Err(CqError::refused(format!(
                "cq-bridge has not finished the transfer {id}. It closes it at its next start. Nothing was changed."
            )));
        }
        let held = match outcome {
            Settled::Held | Settled::Drop => found::<Received>(&path(Folder::Held))?,
            _ => None,
        };
        if let Some(held) = &held {
            check_owner(&held.remote.registration, &path(Folder::Held))?;
        }
        if record.is_none() && held.is_none() && outcome != Settled::Drop {
            return Err(no_transfer(computer, id.as_str()));
        }
        Ok(Case::Incoming { record, held })
    }

    /// The outcomes that fit what was transferred, and are still open.
    fn fitting(&self) -> &'static [Settled] {
        use Settled::*;
        match self {
            Case::Outgoing { entry, .. } => match &entry.content {
                Content::Message { message, .. } if message.kind == MsgType::Result => {
                    &[Stored, Held, NotStored]
                }
                Content::Message { .. } => &[Stored, NotStored],
                Content::Control { .. } => &[Applied, NotApplied],
            },
            Case::Incoming { record: None, .. } => &[Drop],
            Case::Incoming {
                record: Some(record),
                ..
            } => match &record.transfer.content {
                incoming::Content::Control { .. } => &[Applied, NotApplied],
                incoming::Content::Message {
                    target: Target::Inbox,
                    ..
                } => &[Stored, NotStored],
                incoming::Content::Message {
                    target: Target::Held,
                    ..
                } if record.outcome == Outcome::Unclear => &[Held, NotStored],
                incoming::Content::Message {
                    target: Target::Held,
                    ..
                } => &[Held, NotStored, Drop],
            },
        }
    }

    /// The outcome that the case has already, or `None` while it is open.
    fn settled(&self, now: Time) -> Result<Option<Settled>> {
        let not = |control: bool| {
            if control {
                Settled::NotApplied
            } else {
                Settled::NotStored
            }
        };
        Ok(match self {
            Case::Outgoing { entry, .. } => match entry.state {
                State::Unclear => None,
                // Its time is over, so the bridge does not send it any more
                // and is to make it `unclear`. Without a bridge nobody does.
                State::Tried if shown_state(entry, now) == State::Unclear => None,
                State::Waiting | State::Tried => {
                    return Err(CqError::refused(format!(
                        "the transfer {} is {}, not unclear, so there is nothing to settle",
                        entry.transfer_id,
                        word(shown_state(entry, now))
                    )));
                }
                State::Stored => Some(Settled::Stored),
                State::Applied => Some(Settled::Applied),
                State::Held => Some(Settled::Held),
                State::Refused | State::Expired => {
                    Some(not(matches!(entry.content, Content::Control { .. })))
                }
            },
            // A pruned record says nothing about the file.
            Case::Incoming { record, .. } => record.as_ref().and_then(|r| match r.outcome {
                Outcome::Stored => Some(Settled::Stored),
                Outcome::Applied => Some(Settled::Applied),
                Outcome::Held => Some(Settled::Held),
                Outcome::Refused => Some(not(matches!(
                    r.transfer.content,
                    incoming::Content::Control { .. }
                ))),
                Outcome::Unclear | Outcome::Later | Outcome::Unknown => None,
            }),
        })
    }

    /// What `outcome` still has to do, or why it cannot be.
    fn step(&self, id: &TransferId, outcome: Settled, now: Time) -> Result<Step> {
        let fitting = self.fitting();
        if !fitting.contains(&outcome) {
            let fitting: Vec<String> = fitting.iter().map(word).collect();
            return Err(CqError::usage(format!(
                "--outcome {} does not fit the transfer {id}; it can be {}",
                word(outcome),
                fitting.join(" or ")
            )));
        }
        if let (Settled::Drop, Case::Incoming { held, .. }) = (outcome, self) {
            return Ok(if held.is_some() {
                Step::Decide
            } else {
                Step::Repeat
            });
        }
        match self.settled(now)? {
            Some(settled) if settled == outcome => Ok(Step::Repeat),
            Some(settled) => Err(CqError::refused(format!(
                "the transfer {id} is settled as {} already. Nothing was changed.",
                word(settled)
            ))),
            None => match self {
                Case::Incoming { held: None, .. } if outcome == Settled::Held => {
                    Err(CqError::refused(format!(
                        "the result of the transfer {id} is not in held/, so it cannot be settled as held. Nothing was changed."
                    )))
                }
                _ => Ok(Step::Decide),
            },
        }
    }

    /// What the owner sees: one line, without the text of a message.
    fn line(&self, bridge: &Bridge, id: &TransferId, now: Time) -> String {
        match self {
            Case::Outgoing { entry, .. } => outgoing_line(entry, now),
            Case::Incoming {
                held: Some(held), ..
            } => held_line(id, held, held_code(bridge, id)),
            Case::Incoming {
                record: Some(record),
                ..
            } => record_line("UNCLEAR", record),
            Case::Incoming { .. } => unreachable!("nothing is asked when nothing is there"),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Step {
    /// The case is open. The owner is asked first.
    Decide,
    /// It has this outcome, from the bridge or an earlier run, whose write
    /// may not be durable.
    Repeat,
}

/// The entry with the outcome that the owner gave. No receipt gave it a code.
fn settle_entry(mut entry: Entry, outcome: Settled, now: Time) -> Entry {
    entry.state = match outcome {
        Settled::Stored => State::Stored,
        Settled::Held => State::Held,
        Settled::Applied => State::Applied,
        Settled::NotStored | Settled::NotApplied | Settled::Drop => State::Expired,
    };
    entry.code = None;
    entry.next_try = None;
    entry.finished_at = Some(now);
    // The notice that it is unclear does not say that it was not delivered.
    if matches!(entry.state, State::Held | State::Expired) {
        entry.noticed = false;
    }
    entry
}

/// The record with the outcome that the owner gave.
fn settle_record(mut record: Finished, outcome: Settled, now: Time) -> Finished {
    let held_code = match &record.transfer.content {
        incoming::Content::Message { held_code, .. } => *held_code,
        incoming::Content::Control { .. } => None,
    };
    (record.outcome, record.code) = match outcome {
        Settled::Stored => (Outcome::Stored, None),
        Settled::Held => (Outcome::Held, held_code),
        Settled::Applied => (Outcome::Applied, None),
        Settled::NotStored | Settled::NotApplied | Settled::Drop => {
            (Outcome::Refused, Some(Code::NotStored))
        }
    };
    record.stored_at = now;
    record
}

/// What the owner reads before the answer.
fn effect(case: &Case, line: &str, outcome: Settled, computer: &ComputerName) -> String {
    let does = match (case, outcome) {
        (Case::Incoming { .. }, Settled::Drop) => {
            return format!(
                "This deletes a held result from {computer}. Its record stays:\n  {line}\n"
            );
        }
        (Case::Outgoing { .. }, Settled::Stored) => format!("{computer} has the message"),
        (Case::Outgoing { .. }, Settled::Held) => {
            format!("{computer} has the result, but did not deliver it")
        }
        (Case::Outgoing { .. }, Settled::Applied) => {
            format!("{computer} carried out the command")
        }
        (Case::Outgoing { .. }, _) => format!("{computer} does not have it"),
        (Case::Incoming { .. }, Settled::Stored) => "the message is in this queue".to_owned(),
        (Case::Incoming { .. }, Settled::Held) => "the result is in held/".to_owned(),
        (Case::Incoming { .. }, Settled::Applied) => "the command was carried out here".to_owned(),
        (Case::Incoming { .. }, _) => "it is not here".to_owned(),
    };
    format!(
        "This records for good that {does}. Nothing is sent or published:\n  {line}\n\
         Look before you answer: cq cannot check it.\n"
    )
}

/// Close the case of the transfer `id` with `computer`, after the owner has
/// typed the computer's name. Returns what to print, and a note for stderr.
/// A case that has this outcome already is only made durable, without a
/// question. Exit 5 without a terminal, for another answer, for a case that
/// is not open or has another outcome, or when it changed meanwhile. Exit 64
/// for an outcome that does not fit. Exit 70 when it may not last. `drop` can
/// always run again, also when the record was pruned meanwhile. Then it says
/// only that nothing is held.
pub fn settle(
    root: &Root,
    terminal: &mut dyn Terminal,
    name: &str,
    id: &str,
    outcome: Settled,
) -> Result<(String, Option<String>)> {
    ask::need(terminal, "cq remote settle")?;
    let bridge = Bridge::of(root);
    let look = || {
        Aliases::of(root).usable(root)?;
        let view = View::of(root);
        let computer = known(&view, name)?;
        let shared = [Folder::Tmp, Folder::Locks, Folder::Receipts].map(|f| bridge.folder(f));
        let own = [Folder::Outbox, Folder::Sent, Folder::Prepared, Folder::Held]
            .map(|f| bridge.folder(f).join(computer.as_str()));
        bridge.check_not_redirected(shared.into_iter().chain(own))?;
        let id = TransferId::try_from(id.to_owned()).map_err(|_| no_transfer(&computer, id))?;
        let case = Case::find(&view, &computer, &id, outcome)?;
        let step = case.step(&id, outcome, view.now)?;
        Ok::<_, CqError>((computer, id, case, step))
    };
    let (computer, id, case, step) = look()?;
    if step == Step::Decide {
        let line = case.line(&bridge, &id, timefmt::now().into());
        let text = effect(&case, &line, outcome, &computer);
        ask::expect(terminal, &text, computer.as_str())?;
    }

    bridge.make_durable(&[
        Folder::Locks,
        Folder::Outbox,
        Folder::Sent,
        Folder::Receipts,
        Folder::Held,
    ])?;
    let _lock = locks::computer(&bridge, &computer)?;
    let (_, _, now_case, now_step) = look()?;
    // For a repeat nothing was shown, and an outcome is final.
    if now_step != step || step == Step::Decide && now_case != case {
        return Err(CqError::refused(format!(
            "the transfer {id} changed while you were reading. Nothing was changed. Run the same command again."
        )));
    }
    let nothing = matches!(
        now_case,
        Case::Incoming {
            record: None,
            held: None
        }
    );
    let note = write(&bridge, &computer, &id, now_case, now_step, outcome)?;
    let text = if nothing {
        format!("nothing is held under the transfer ID {id}\n")
    } else {
        format!("transfer {id} is settled as {}\n", word(outcome))
    };
    Ok((text, note))
}

/// The one write that decides, then the move of an entry to `sent/`. The
/// caller holds the lock of the computer.
fn write(
    bridge: &Bridge,
    computer: &ComputerName,
    id: &TransferId,
    case: Case,
    step: Step,
    outcome: Settled,
) -> Result<Option<String>> {
    let now = timefmt::now().into();
    let tmp = bridge.folder(Folder::Tmp);
    let failed = |path: &Path, e| {
        CqError::error(format!(
            "write {}: {e}. The outcome may not be recorded, or not survive a power cut; run the same command again",
            path.display()
        ))
    };
    // The folder too, as `bridge.write` does.
    let again = |path: &Path| {
        fsutil::durable_dir(path.parent().expect("a record is in a folder"))?;
        fsutil::rewrite_durable(path, &tmp).map(drop)
    };
    let path = |folder| bridge.transfer(folder, computer, id);
    match case {
        Case::Incoming { .. } if outcome == Settled::Drop => {
            let path = path(Folder::Held);
            // Also when it is gone: an earlier run may have failed to flush
            // the folder.
            fsutil::remove_durable(&path, &tmp).map_err(|e| {
                CqError::error(format!(
                    "remove {}: {e}. The result may still be there, or come back after a power cut; run the same command again",
                    path.display()
                ))
            })?;
            fsutil::step_done("settle.decided");
            Ok(None)
        }
        Case::Incoming { record, .. } => {
            let record = record.expect("only `drop` fits a case without a record");
            let path = bridge.receipt(id);
            let done = match step {
                Step::Decide => bridge.write(&path, &settle_record(record, outcome, now)),
                Step::Repeat => again(&path),
            };
            done.map_err(|e| failed(&path, e))?;
            fsutil::step_done("settle.decided");
            Ok(None)
        }
        Case::Outgoing { entry, moved } => {
            let sent = path(Folder::Sent);
            let path = if moved {
                sent.clone()
            } else {
                path(Folder::Outbox)
            };
            let done = match step {
                Step::Decide => bridge.write(&path, &settle_entry(entry, outcome, now)),
                Step::Repeat => again(&path),
            };
            done.map_err(|e| failed(&path, e))?;
            fsutil::step_done("settle.decided");
            if moved {
                return Ok(None);
            }
            let folder = sent.parent().expect("an entry is in a folder");
            let moved = fsutil::durable_dir(folder)
                .map_err(|e| e.to_string())
                .and_then(|()| fsutil::move_durable(&path, &sent).map_err(|e| e.to_string()));
            Ok(moved.err().map(|e| {
                format!(
                    "the outcome is recorded, but the entry could not be moved to sent/ ({e}). cq-bridge moves it at its next start"
                )
            }))
        }
    }
}

#[cfg(test)]
mod tests;
