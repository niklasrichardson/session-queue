//! `cq done`: finish a claimed message, with a reply (`--reply`), a
//! rejection (`--reject`) or neither.
//!
//! A rejected task's sender gets a `rejected` result. A rejected info or
//! result's sender gets a short `info` notice instead, unless the message
//! was itself a rejection, so two sessions cannot reject back and forth.

use std::fs;
use std::io::Write;
use std::path::Path;
use std::time::{Duration, SystemTime};

use serde_json::json;

use crate::bridge::MAX_SUBJECT_BYTES;
use crate::bridge::aliases::{AliasList, State};
use crate::bridge::incoming::Origin;
use crate::bridge::locks;
use crate::bridge::names::{Aliases, check_owned, make_session};
use crate::bridge::values::ComputerName;
use crate::error::{CqError, Result, exit};
use crate::fsutil::{self, DurableMoveError, MoveError};
use crate::message::{
    DoneInput, EVENT_SUBJECT_MAX, MAX_BODY_BYTES, Message, MsgType, Status, event_text,
};
use crate::names::{check_id, id_parts};
use crate::outbox::{self, NotQueued, Outbox, Route, Staged};
use crate::pause;
use crate::remote::word;
use crate::root::{Root, message_file, reason_file};
use crate::send::{self, Hops, Outgoing, ToRemote};
use crate::timefmt;

#[derive(Debug)]
pub struct DoneRequest {
    pub name: String,
    pub id: String,
    /// Reply status, `ok` or `failed`. Defaults to `ok`. Needs `reply`.
    pub status: Option<Status>,
    /// Send `input.reply` to a task's sender. Refused for a result or info.
    pub reply: bool,
    pub reject: bool,
    /// Only with `reject`: the sender is not told. For a worker whose own
    /// rejection could not be answered (`job::reject_unlisted`).
    pub no_answer: bool,
    /// Read only with `reply` or `reject`; empty otherwise.
    pub input: DoneInput,
}

/// What `cq done` did.
#[derive(Debug)]
pub struct DoneReport {
    pub moved_to: &'static str,
    pub reply_id: Option<String>,
    pub note: Option<String>,
}

/// Subject prefix of a `rejected` result and of a reject notice.
const REJECTED_PREFIX: &str = "Rejected: ";
/// Finished and rejected messages older than this are deleted.
const PRUNE_AFTER: Duration = Duration::from_secs(14 * 24 * 3600);
/// The least time a message stays in `done/` or `rejected/` after `cq done`.
const KEEP_AFTER_DONE: Duration = Duration::from_secs(24 * 3600);

/// Delete the files in `done/<name>/` and `rejected/<name>/` older than 14
/// days, by modified time. Never `dlq/`. Run by `done` itself, so that
/// every name that finishes messages prunes its own folders, with or
/// without a watcher, and by a watcher every hour.
pub fn prune(root: &Root, name: &str) {
    prune_dir(&root.done(name));
    prune_dir(&root.rejected(name));
}

/// What `keep_after_done` did to a file's modified time.
#[derive(Debug, PartialEq)]
enum Kept {
    /// The time was recent enough and stays.
    Unchanged,
    /// The time was raised; it held this claim time before.
    Raised(SystemTime),
    /// The time could not be read, or needed raising but could not be set.
    Failed,
}

/// A finished file keeps its claim time as its modified time, which cq-top
/// reads as the time it was claimed. A file claimed more than 13 days ago
/// gets a time 13 days ago instead, so the prune keeps it for at least
/// `KEEP_AFTER_DONE` after `cq done`.
///
/// Limit: when the time cannot be set on the claimed file, `move_kept`
/// tries again only after the move, so a prune that runs between the two
/// can still delete the finished file. `cq done` then warns.
fn keep_after_done(path: &Path) -> Kept {
    let latest = SystemTime::now() - (PRUNE_AFTER - KEEP_AFTER_DONE);
    match fsutil::modified(path) {
        Some(claimed) if claimed < latest => match fsutil::set_modified(path, latest) {
            Ok(()) => Kept::Raised(claimed),
            Err(_) => Kept::Failed,
        },
        Some(_) => Kept::Unchanged,
        // Gone (a prune deleted it) or unreadable: not kept.
        None => Kept::Failed,
    }
}

/// Move the claimed file `src` to `dst` with `mv`, after `keep_after_done`
/// on it. That runs before the move, under the claim lock, so a prune never
/// sees the finished file with its old time (#139). When the time cannot
/// be set before the move, it is tried once more on the moved file. A
/// failed move puts the claim time back, because the message stays
/// claimed. The flag is false when a needed raise failed both times,
/// also when the moved file has gone by the second try.
fn move_kept(
    src: &Path,
    dst: &Path,
    mv: impl FnOnce(&Path, &Path) -> std::result::Result<(), MoveError>,
) -> (std::result::Result<(), MoveError>, bool) {
    let kept = keep_after_done(src);
    let moved = mv(src, dst);
    let ok = match (&moved, kept) {
        (Err(_), Kept::Raised(claimed)) => {
            let _ = fsutil::set_modified(src, claimed);
            true
        }
        (Ok(()), Kept::Failed) => keep_after_done(dst) != Kept::Failed,
        _ => true,
    };
    (moved, ok)
}

fn prune_dir(dir: &Path) {
    let Ok(rd) = fs::read_dir(dir) else {
        return;
    };
    let now = SystemTime::now();
    for entry in rd.filter_map(|e| e.ok()) {
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        let old = meta
            .modified()
            .ok()
            .and_then(|m| now.duration_since(m).ok())
            .is_some_and(|age| age > PRUNE_AFTER);
        if meta.is_file() && old {
            let _ = fs::remove_file(entry.path());
        }
    }
}

pub fn done(root: &Root, req: DoneRequest) -> Result<DoneReport> {
    check_owned(root, "--as", &req.name)?;
    check_id("ID", &req.id)?;
    let DoneInput { reply, reason } = req.input;
    if req.reply && req.reject {
        return Err(CqError::usage(
            "--reply and --reject cannot be used together",
        ));
    }
    if req.reject {
        if req.status.is_some() {
            return Err(CqError::usage("--status cannot be used with --reject"));
        }
        if reply.is_some() {
            return Err(CqError::usage(
                "--reject takes a \"reason\", not a \"reply\", in the input JSON",
            ));
        }
        if reason.as_deref().is_none_or(|r| r.trim().is_empty()) {
            return Err(CqError::usage(
                "--reject needs {\"reason\": \"...\"} as JSON on stdin or in --input",
            ));
        }
    } else if req.reply {
        if reason.is_some() {
            return Err(CqError::usage(
                "\"reason\" is only for --reject; --reply takes {\"reply\": \"...\"}",
            ));
        }
        if reply.as_deref().is_none_or(|r| r.trim().is_empty()) {
            return Err(CqError::usage(
                "--reply needs {\"reply\": \"...\"} as JSON on stdin or in --input",
            ));
        }
    } else if reply.is_some() || reason.is_some() {
        return Err(CqError::usage(
            "input JSON needs --reply or --reject; without them cq done reads no input",
        ));
    }
    if req.status.is_some() && !req.reply {
        return Err(CqError::usage("--status needs --reply"));
    }
    for text in [&reply, &reason].into_iter().flatten() {
        if text.len() > MAX_BODY_BYTES {
            return Err(CqError::refused(format!(
                "reply or reason is {} bytes; the limit is {MAX_BODY_BYTES}",
                text.len()
            )));
        }
    }

    let (name, id) = (req.name.as_str(), req.id.as_str());
    make_session(root, "--as", name)?;
    // Before the claim lock, which a coordinator's overdue check waits for.
    prune(root, name);
    // Hold the claim lock, as `cq claim` does, across the check, the move
    // and the reply. On Windows two renames of one file can both report
    // success, so two `cq done` runs for one message could both send a
    // reply. The lock is released when `done` returns.
    let _claim_lock = locks::claim(root, name)?;
    let src = message_file(&root.processing(name), id);
    if !src.is_file() {
        return Err(CqError::new(
            exit::NOT_FOUND,
            format!("message {id} is not claimed by {name} (not in inbox/{name}/.processing/)"),
        ));
    }
    let bytes = fsutil::read_with_retry(&src).ok();
    let original: Option<Message> = bytes
        .as_deref()
        .and_then(|b| serde_json::from_slice(b).ok());
    // Refuse before the move, so the message stays claimed and the session
    // can run `cq done` again without --reply.
    if req.reply
        && let Some(m) = &original
        && m.kind != MsgType::Task
    {
        return Err(CqError::refused(format!(
            "--reply refused: {id} is a {}, and only task messages get replies. Nothing was moved; run cq done without --reply",
            m.kind.as_str()
        )));
    }
    let (dir, moved_to) = if req.reject {
        (root.rejected(name), "rejected")
    } else {
        (root.done(name), "done")
    };
    // The result, when the message is a task and gets an answer.
    let result = original.as_ref().and_then(|task| {
        let (prefix, status, body) = if req.reject {
            (REJECTED_PREFIX, Status::Rejected, reason.clone()?)
        } else {
            ("Re: ", req.status.unwrap_or(Status::Ok), reply.clone()?)
        };
        (task.kind == MsgType::Task && !req.no_answer).then(|| Outgoing {
            from: name.to_owned(),
            to: task.from.clone(),
            kind: MsgType::Result,
            subject: format!("{prefix}{}", task.subject),
            body,
            reply_to: Some(id.to_owned()),
            parent: None,
            status: Some(status),
        })
    });
    let answers = req.reply || req.reject && !req.no_answer;
    let origin = bytes.as_deref().map_or(Origin::Local, Origin::of);
    let remote = answers && is_remote(root, id, original.as_ref(), &origin);
    // Everything that can stop an answer to a remote task comes before the
    // move. After it, only a rename into the outbox is left.
    let mut answer = if remote {
        let to = check_answer(root, name, id, original.as_ref(), &origin)?;
        match (to, &result) {
            (Some(to), Some(out)) => Some(Answer::stage(root, id, to, out.clone(), &dir)?),
            _ => None,
        }
    } else {
        None
    };

    let mut not_durable = None;
    let mut unknown = None;
    let (moved, kept) = move_kept(&src, &message_file(&dir, id), |s, d| {
        if answer.is_none() {
            return fsutil::move_with_retry(s, d);
        }
        // So that no power cut brings the task back after its answer left.
        match fsutil::move_durable(s, d) {
            Ok(()) => Ok(()),
            Err(DurableMoveError::NotMoved(e)) => Err(e),
            Err(DurableMoveError::NotDurable(_)) => {
                not_durable = fsutil::flush_moved(&root.processing(name), d).err();
                Ok(())
            }
            Err(DurableMoveError::Unknown(e)) => {
                unknown = Some(e.to_string());
                Err(MoveError::Failed(e))
            }
        }
    });
    if moved.is_err()
        && let Some(answer) = answer.take()
    {
        answer.staged.discard();
        if let Some(e) = unknown {
            return Err(CqError::error(format!(
                "could not tell whether {id} moved to {moved_to}/{name}/: {e}. No answer was queued. If {id} is not claimed any more, {}",
                answer.resend
            )));
        }
    }
    if !kept {
        // The message has moved: a closed stderr must not stop the reply.
        let _ = writeln!(
            std::io::stderr(),
            "cq: warning: could not set the modified time of {moved_to}/{name}/{id}.json; the next prune may delete it"
        );
    }
    match moved {
        Ok(()) => {}
        Err(MoveError::Gone) => {
            return Err(CqError::new(
                exit::NOT_FOUND,
                format!("message {id} left inbox/{name}/.processing/ before it could be moved"),
            ));
        }
        Err(MoveError::Exists) => {
            return Err(CqError::error(format!(
                "{moved_to}/{name}/{id}.json already exists; nothing was replaced, and {id} stays in inbox/{name}/.processing/"
            )));
        }
        Err(MoveError::Failed(e)) => {
            return Err(CqError::new(
                exit::RENAME_FAILED,
                format!("could not move {id} to {moved_to}/{name}/ after 3 retries: {e}"),
            ));
        }
    }

    let mut report = DoneReport {
        moved_to,
        reply_id: None,
        note: None,
    };
    let queued = answer.map(|answer| {
        fsutil::step_done("done.moved");
        let queued = match not_durable {
            // A power cut could bring the task back, next to its answer.
            Some(e) => Err(answer.give_up(&e)),
            None => answer.queue(&mut report),
        };
        fsutil::step_done("done.queued");
        queued
    });
    if req.reject {
        let text = json!({
            "id": id,
            "inbox": name,
            "reason": reason,
            "time": timefmt::rfc3339(timefmt::now()),
        });
        let mut bytes = serde_json::to_vec_pretty(&text).expect("json value serialises");
        bytes.push(b'\n');
        if let Err(e) = fsutil::write_atomic(&root.tmp(), &reason_file(&dir, id), &bytes) {
            add_note(
                &mut report.note,
                format!("the reason file could not be written: {e}"),
            );
        }
    }
    if let Some(queued) = queued {
        return queued.map(|()| report);
    }
    if req.no_answer {
        return Ok(report);
    }
    let Some(original) = original else {
        // The sender and the type are unknown, so nothing can be sent. A
        // session that asked for a reply or a rejection must not see exit 0.
        if reply.is_some() || req.reject {
            return Err(CqError::new(
                exit::REPLY_NOT_SENT,
                format!(
                    "message {id} moved to {moved_to}/{name}/, but it could not be read, so no result was sent"
                ),
            ));
        }
        return Ok(report);
    };

    if req.reject && original.kind != MsgType::Task {
        if remote {
            add_note(
                &mut report.note,
                format!(
                    "{} is not a session on this computer, so nobody was told",
                    original.from
                ),
            );
            return Ok(report);
        }
        if is_rejection(&original) {
            return Ok(report);
        }
        let notice = Outgoing {
            from: name.to_owned(),
            to: original.from.clone(),
            kind: MsgType::Info,
            subject: format!("{REJECTED_PREFIX}{}", original.subject),
            body: notice_body(name, id, &original, reason.as_deref().unwrap_or_default()),
            reply_to: Some(id.to_owned()),
            parent: None,
            status: None,
        };
        // The reject stands even when the notice cannot be sent.
        match send::send(root, notice, Hops::After(original.hops)) {
            Ok(sent) => report.reply_id = Some(sent.id),
            Err(e) => add_note(
                &mut report.note,
                format!(
                    "message {id} moved to rejected/{name}/, but {} was not told: {e}",
                    original.from
                ),
            ),
        }
        return Ok(report);
    }

    if let Some(out) = result {
        match send::send(root, out, Hops::After(original.hops)) {
            Ok(sent) => report.reply_id = Some(sent.id),
            Err(e) => {
                return Err(CqError::new(
                    exit::REPLY_NOT_SENT,
                    format!(
                        "message {id} moved to {moved_to}/{name}/, but the reply was not sent: {e}"
                    ),
                ));
            }
        }
    }
    Ok(report)
}

/// The claimed message `id` came from a remote session. The sender in its ID
/// counts too, for a file that cannot be read.
fn is_remote(root: &Root, id: &str, original: Option<&Message>, origin: &Origin) -> bool {
    let senders = [
        id_parts(id).map(|(_, from)| from),
        original.map(|m| m.from.as_str()),
    ];
    let aliases = Aliases::of(root);
    *origin != Origin::Local
        || senders
            .into_iter()
            .flatten()
            .any(|from| aliases.may_be_remote(root, from))
}

/// The last line of every refusal of an answer to a remote message.
pub(crate) const CLAIMED: &str = "Nothing was moved; the message is still claimed.";

/// `e`, for a message that stays claimed.
fn still_claimed(e: CqError) -> CqError {
    CqError::new(e.code, format!("{}\n{CLAIMED}", e.message))
}

/// `still_claimed`, when the same command can hardly ever work.
fn never(name: &str, id: &str, e: CqError) -> CqError {
    still_claimed(CqError::new(
        e.code,
        format!(
            "no answer can be sent: {}.\n\
             To finish the message without an answer: cq done --as {name} {id}",
            e.message
        ),
    ))
}

/// Refuse (exit 5) an answer to a remote message that cannot be sent, before
/// anything is moved. Returns where the answer goes. The rejection of an info
/// or a result sends nothing (`None`), so it only needs a format that this
/// `cq` supports.
fn check_answer(
    root: &Root,
    name: &str,
    id: &str,
    original: Option<&Message>,
    origin: &Origin,
) -> Result<Option<ToRemote>> {
    let refuse = |why: String| Err(never(name, id, CqError::refused(why)));
    let aliases = Aliases::of(root);
    let list = match aliases.usable(root) {
        Ok(list) => list,
        Err(e) if matches!(aliases, Aliases::Format(_)) => return Err(still_claimed(e)),
        Err(e) => {
            return Err(still_claimed(CqError::new(
                e.code,
                format!(
                    "no answer can be sent now: {e}.\n\
                     Run the same command again when the file can be read. To finish the message without an answer: cq done --as {name} {id}"
                ),
            )));
        }
    };
    let Some(original) = original else {
        return refuse(format!("the file of {id} cannot be read"));
    };
    if original.kind != MsgType::Task {
        return Ok(None);
    }
    if *origin == Origin::Unreadable {
        return refuse(format!("the field `remote` of {id} cannot be read"));
    }
    let from = &original.from;
    let alias = list.and_then(|l| l.aliases.get(from));
    let to = match (alias.map(|a| a.state), origin) {
        (Some(State::Active), Origin::Remote(remote))
            if alias.and_then(|a| a.registration.as_ref()) == Some(&remote.registration) =>
        {
            ToRemote {
                route: Route {
                    target: from.clone(),
                    computer: remote.computer.clone(),
                    registration: remote.registration.clone(),
                },
                task: Some(remote.transfer_id.clone()),
            }
        }
        (Some(State::Active), _) => {
            return refuse(format!("{from} is not the session that sent this task"));
        }
        (Some(State::Prepared), _) => {
            return refuse(format!(
                "{from} waits for the owner to run cq-bridge accept"
            ));
        }
        (Some(State::Removed) | None, _) => {
            let computer = match (alias, origin) {
                (Some(a), _) => Some(&a.computer),
                (None, Origin::Remote(remote)) => Some(&remote.computer),
                (None, _) => None,
            };
            let on = computer.filter(|c| {
                list.and_then(|l| l.computers.get(c))
                    .is_none_or(|c| c.state == State::Removed)
            });
            return refuse(match on {
                Some(c) => {
                    format!("{from} is on the computer {c}, which was removed from the bridge")
                }
                None => format!("{from} was removed from the bridge"),
            });
        }
    };
    if let Some(list) = list {
        check_now(root, name, from, list)?;
    }
    Ok(Some(to))
}

/// What can stop an answer now, but not for good: a pause, no rule, a limit.
fn check_now(root: &Root, name: &str, to: &str, list: &AliasList) -> Result<()> {
    if let Err(e) = pause::check(root, "answer") {
        return Err(still_claimed(CqError::refused(format!(
            "no answer can be sent now: {e}.\nRun the same command again after that."
        ))));
    }
    outbox::check_rule(list, name, to, MsgType::Result).map_err(still_claimed)?;
    send::check_limits(root, name, to, timefmt::now()).map_err(|e| {
        still_claimed(CqError::refused(format!(
            "no answer can be sent now: {e}.\nRun the same command again later."
        )))
    })
}

/// The answer to a remote task, ready for the outbox. It holds the lock of
/// the computer.
struct Answer {
    /// Its message ID.
    id: String,
    staged: Staged,
    /// Where the outbox is, for the note after it is queued.
    computer: ComputerName,
    from: String,
    /// `message ID moved to ...`, for an error after the move.
    moved: String,
    /// How to send the answer when it is not queued.
    resend: String,
}

impl Answer {
    /// Look at everything again under the lock of the computer, and write the
    /// entry next to the outbox. `dir` is where the task `id` will go.
    fn stage(root: &Root, id: &str, to: ToRemote, mut out: Outgoing, dir: &Path) -> Result<Self> {
        let name = out.from.clone();
        let computer = to.route.computer.clone();
        let outbox = Outbox::open(root, to.route).map_err(still_claimed)?;
        check_now(root, &name, &out.to, outbox.list())?;
        let resend = format!(
            "send the answer with: cq send --from {name} --to {} --type result --status {} --reply-to {id}",
            out.to,
            word(out.status)
        );
        cut(&mut out.subject, MAX_SUBJECT_BYTES);
        let now = timefmt::now();
        let message = send::prepare(out, 0, now);
        let answer = message.id.clone();
        let entry = outbox
            .entry(outbox::content(message, to.task), now)
            .map_err(still_claimed)?;
        outbox.check_room(&entry).map_err(still_claimed)?;
        outbox
            .check_first_answer(&entry)
            .map_err(|e| never(&name, id, e))?;
        fsutil::durable_dir(dir).map_err(|e| {
            still_claimed(CqError::io(format!("make {} durable", dir.display()), e))
        })?;
        let staged = outbox.stage(&entry).map_err(still_claimed)?;
        fsutil::step_done("done.staged");
        let moved_to = dir.parent().and_then(Path::file_name).unwrap_or_default();
        Ok(Self {
            id: answer,
            staged,
            computer,
            moved: format!(
                "message {id} moved to {}/{name}/",
                moved_to.to_string_lossy()
            ),
            from: name,
            resend,
        })
    }

    /// Exit 4 without an answer, because the task has moved, but not for good
    /// (`why`).
    fn give_up(self, why: &std::io::Error) -> CqError {
        self.staged.discard();
        CqError::new(
            exit::REPLY_NOT_SENT,
            format!(
                "{}, but a power cut could undo that ({why}), so the answer was not queued. The task is finished, so do not run it again. To finish, {}",
                self.moved, self.resend
            ),
        )
    }

    /// Put it into the outbox, after the task has moved. An error is exit 4:
    /// the task is finished and must not run again.
    fn queue(self, report: &mut DoneReport) -> Result<()> {
        let transfer = self.staged.transfer.clone();
        let (what, why, safe) = match self.staged.queue() {
            Ok(warning) => {
                report.reply_id = Some(self.id);
                add_note(
                    &mut report.note,
                    outbox::queued_note(&self.computer, &self.from),
                );
                if let Some(warning) = warning {
                    add_note(&mut report.note, warning);
                }
                return Ok(());
            }
            Err(NotQueued { unknown, why }) if unknown => (
                "nobody can tell whether the answer is queued",
                why,
                ". It is refused if the first answer is queued",
            ),
            Err(NotQueued { why, .. }) => ("the answer was not queued", why, ""),
        };
        Err(CqError::new(
            exit::REPLY_NOT_SENT,
            format!(
                "{}, but {what} (transfer {transfer}): {why}. The task is finished, so do not run it again. To finish, {}{safe}",
                self.moved, self.resend
            ),
        ))
    }
}

/// Cut `text` to at most `max` bytes, between two characters.
fn cut(text: &mut String, max: usize) {
    let mut end = max.min(text.len());
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    text.truncate(end);
}

/// True for a message that reports a rejection: a `rejected` result, or a
/// reject notice (an info with the `Rejected: ` subject whose `reply_to` is
/// a message its recipient sent). Rejecting one sends nothing back.
fn is_rejection(m: &Message) -> bool {
    match m.kind {
        MsgType::Result => m.status == Some(Status::Rejected),
        MsgType::Info => {
            m.subject.starts_with(REJECTED_PREFIX)
                && m.reply_to
                    .as_deref()
                    .and_then(id_parts)
                    .is_some_and(|(_, from)| from == m.to)
        }
        MsgType::Task => false,
    }
}

/// The body of a reject notice: who rejected which message, and why. Cut
/// to `MAX_BODY_BYTES`, as the reason alone may use the whole limit.
fn notice_body(name: &str, id: &str, original: &Message, reason: &str) -> String {
    let mut body = format!(
        "{name} rejected your {} {id} (subject {}).\nReason: {reason}",
        original.kind.as_str(),
        event_text(&original.subject, EVENT_SUBJECT_MAX)
    );
    cut(&mut body, MAX_BODY_BYTES);
    body
}

/// Add `text` to the note, after any note already there.
fn add_note(note: &mut Option<String>, text: String) {
    *note = Some(match note.take() {
        Some(first) => format!("{first}; {text}"),
        None => text,
    });
}

#[cfg(test)]
mod tests {
    use super::{Answer, Kept, MoveError, PRUNE_AFTER, check_answer, keep_after_done, move_kept};
    use crate::bridge::fixtures::{TASK_IN_ID, task_in};
    use crate::bridge::incoming::Origin;
    use crate::fsutil;
    use crate::message::MsgType;
    use crate::outbox;
    use std::fs;
    use std::path::Path;
    use std::time::{Duration, SystemTime};

    const DAY: Duration = Duration::from_secs(24 * 3600);

    /// A file whose modified time is `days` ago.
    fn file_aged(path: &Path, days: u32) {
        fs::write(path, "{}").unwrap();
        fsutil::set_modified(path, SystemTime::now() - DAY * days).unwrap();
    }

    fn age(path: &Path) -> Duration {
        SystemTime::now()
            .duration_since(fsutil::modified(path).unwrap())
            .unwrap()
    }

    fn set_readonly(path: &Path, on: bool) {
        let mut p = fs::metadata(path).unwrap().permissions();
        #[allow(clippy::permissions_set_readonly_false)]
        p.set_readonly(on);
        fs::set_permissions(path, p).unwrap();
    }

    /// The time is raised while the file is still claimed: the move sees
    /// the new time, so a prune never sees the finished file with its old
    /// one (#139).
    #[test]
    fn the_time_is_raised_before_the_move() {
        let dir = tempfile::tempdir().unwrap();
        let (src, dst) = (dir.path().join("a.json"), dir.path().join("b.json"));
        file_aged(&src, 20);
        let (moved, kept) = move_kept(&src, &dst, |s, d| {
            assert!(age(s) < PRUNE_AFTER - DAY + Duration::from_secs(60));
            fs::rename(s, d).map_err(MoveError::Failed)
        });
        assert!(moved.is_ok() && kept);
        assert!(age(&dst) < PRUNE_AFTER - DAY + Duration::from_secs(60));
    }

    /// A recent claim keeps its time; a failed move puts an old one back.
    #[test]
    fn a_failed_move_keeps_the_claim_time() {
        let dir = tempfile::tempdir().unwrap();
        let (src, dst) = (dir.path().join("a.json"), dir.path().join("b.json"));
        file_aged(&src, 1);
        assert_eq!(keep_after_done(&src), Kept::Unchanged);
        file_aged(&src, 20);
        let (moved, kept) = move_kept(&src, &dst, |_, _| Err(MoveError::Exists));
        assert!(moved.is_err() && kept);
        let off = age(&src).abs_diff(DAY * 20);
        assert!(off < Duration::from_secs(60), "{off:?}");
    }

    /// When the claimed file's time cannot be set (here a read-only file,
    /// where the platform refuses), the moved file gets it.
    #[test]
    fn a_failed_raise_is_tried_again_after_the_move() {
        let dir = tempfile::tempdir().unwrap();
        let (src, dst) = (dir.path().join("a.json"), dir.path().join("b.json"));
        file_aged(&src, 20);
        set_readonly(&src, true);
        let (moved, kept) = move_kept(&src, &dst, |s, d| {
            fs::rename(s, d).map_err(MoveError::Failed)?;
            set_readonly(d, false);
            Ok(())
        });
        assert!(moved.is_ok() && kept);
        assert!(age(&dst) < PRUNE_AFTER - DAY + Duration::from_secs(60));
    }

    /// A moved file that has gone by the second try (a prune deleted it)
    /// counts as not kept, so `cq done` warns.
    #[test]
    fn a_moved_file_gone_before_the_retry_is_not_kept() {
        let dir = tempfile::tempdir().unwrap();
        let (src, dst) = (dir.path().join("a.json"), dir.path().join("b.json"));
        file_aged(&src, 20);
        set_readonly(&src, true);
        // Where the platform sets the time anyway (root on Unix), the
        // first raise succeeds and there is nothing to test.
        if fsutil::set_modified(&src, SystemTime::now() - DAY * 20).is_ok() {
            return;
        }
        let (moved, kept) = move_kept(&src, &dst, |s, d| {
            fs::rename(s, d).map_err(MoveError::Failed)?;
            set_readonly(d, false);
            fs::remove_file(d).map_err(MoveError::Failed)
        });
        assert!(moved.is_ok());
        assert!(!kept);
    }

    /// The alias gets another session, or a pause starts, after the first
    /// look and before the lock.
    #[test]
    fn a_change_before_the_lock_queues_no_answer() {
        for (change, text) in outbox::tests::CHANGES {
            let fx = outbox::tests::fx();
            let task = task_in();
            let origin = Origin::Remote(task.remote);
            let name = "queue-admin";
            let to = check_answer(&fx.root, name, TASK_IN_ID, Some(&task.message), &origin)
                .unwrap()
                .unwrap();
            change(&fx);
            let out = outbox::tests::out(MsgType::Result);
            let dir = fx.root.done(name);
            let Err(e) = Answer::stage(&fx.root, TASK_IN_ID, to, out, &dir) else {
                panic!("the answer is staged");
            };
            assert_eq!(e.code, 5, "{e}");
            assert!(e.message.contains(text), "{e}");
            assert!(e.message.ends_with(super::CLAIMED), "{e}");
            assert!(fx.queued().is_empty());
        }
    }
}
