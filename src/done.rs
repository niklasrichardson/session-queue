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

use crate::bridge::aliases::State;
use crate::bridge::incoming::Origin;
use crate::bridge::names::{Aliases, check_owned};
use crate::error::{CqError, Result, exit};
use crate::fsutil::{self, MoveError};
use crate::message::{
    DoneInput, EVENT_SUBJECT_MAX, MAX_BODY_BYTES, Message, MsgType, Status, event_text,
};
use crate::names::{check_id, id_parts};
use crate::pause;
use crate::root::{Root, message_file, reason_file};
use crate::send::{self, Hops, Outgoing};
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
    root.ensure_session_dirs(name)?;
    // Before the claim lock, which a coordinator's overdue check waits for.
    prune(root, name);
    // Hold the claim lock, as `cq claim` does, across the check, the move
    // and the reply. On Windows two renames of one file can both report
    // success, so two `cq done` runs for one message could both send a
    // reply. The lock is released when `done` returns.
    let claim_lock_path = root.claim_lock(name);
    let claim_lock =
        fsutil::open_lock_file(&claim_lock_path).map_err(|e| CqError::io("open claim lock", e))?;
    claim_lock
        .lock()
        .map_err(|e| CqError::io("lock claim transaction", e))?;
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
    let answers = req.reply || req.reject;
    let origin = bytes.as_deref().map_or(Origin::Local, Origin::of);
    let remote = answers && is_remote(root, id, original.as_ref(), &origin);
    if remote {
        check_answer(root, name, id, original.as_ref(), &origin)?;
    }

    let (dir, moved_to) = if req.reject {
        (root.rejected(name), "rejected")
    } else {
        (root.done(name), "done")
    };
    let (moved, kept) = move_kept(&src, &message_file(&dir, id), |s, d| {
        fsutil::move_with_retry(s, d)
    });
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

    let mut note = None;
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
            note = Some(format!("the reason file could not be written: {e}"));
        }
    }

    let mut report = DoneReport {
        moved_to,
        reply_id: None,
        note,
    };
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
            Ok(nid) => report.reply_id = Some(nid),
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

    let outgoing = match original.kind {
        MsgType::Task if req.reject => Some(Outgoing {
            from: name.to_owned(),
            to: original.from.clone(),
            kind: MsgType::Result,
            subject: format!("{REJECTED_PREFIX}{}", original.subject),
            body: reason.unwrap_or_default(),
            reply_to: Some(id.to_owned()),
            parent: None,
            status: Some(Status::Rejected),
        }),
        MsgType::Task => reply.map(|body| Outgoing {
            from: name.to_owned(),
            to: original.from.clone(),
            kind: MsgType::Result,
            subject: format!("Re: {}", original.subject),
            body,
            reply_to: Some(id.to_owned()),
            parent: None,
            status: Some(req.status.unwrap_or(Status::Ok)),
        }),
        MsgType::Result | MsgType::Info => None,
    };
    if let Some(out) = outgoing {
        match send::send(root, out, Hops::After(original.hops)) {
            Ok(rid) => report.reply_id = Some(rid),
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

/// Refuse (exit 5) an answer to a remote message that cannot be sent, before
/// anything is moved. The rejection of an info or a result sends nothing, so
/// it only needs a format that this `cq` supports.
fn check_answer(
    root: &Root,
    name: &str,
    id: &str,
    original: Option<&Message>,
    origin: &Origin,
) -> Result<()> {
    const CLAIMED: &str = "Nothing was moved; the message is still claimed.";
    let refuse = |why: String| Err(CqError::refused(format!("{why}\n{CLAIMED}")));
    let never = |why: String| {
        refuse(format!(
            "no answer can be sent: {why}.\n\
             To finish the message without an answer: cq done --as {name} {id}"
        ))
    };
    let aliases = Aliases::of(root);
    let list = match aliases.usable(root) {
        Ok(list) => list,
        Err(e) if matches!(aliases, Aliases::Format(_)) => return refuse(e.message),
        Err(e) => return never(e.message),
    };
    let Some(original) = original else {
        return never(format!("the file of {id} cannot be read"));
    };
    if original.kind != MsgType::Task {
        return Ok(());
    }
    if *origin == Origin::Unreadable {
        return never(format!("the field `remote` of {id} cannot be read"));
    }
    let from = &original.from;
    let alias = list.and_then(|l| l.aliases.get(from));
    match (alias.map(|a| a.state), origin) {
        (Some(State::Active), Origin::Remote(remote))
            if alias.and_then(|a| a.registration.as_ref()) == Some(&remote.registration) => {}
        (Some(State::Active), _) => {
            return never(format!("{from} is not the session that sent this task"));
        }
        (Some(State::Prepared), _) => {
            return never(format!(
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
            return never(match on {
                Some(c) => {
                    format!("{from} is on the computer {c}, which was removed from the bridge")
                }
                None => format!("{from} was removed from the bridge"),
            });
        }
    }
    if let Err(e) = pause::check(root, "answer") {
        return refuse(format!(
            "no answer can be sent now: {e}.\nRun the same command again after that."
        ));
    }
    // The outbox is the next step of issue #157.
    never(format!(
        "{from} is a session on another computer, and this cq cannot send there yet"
    ))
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
    if body.len() > MAX_BODY_BYTES {
        let mut end = MAX_BODY_BYTES;
        while !body.is_char_boundary(end) {
            end -= 1;
        }
        body.truncate(end);
    }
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
    use super::{Kept, MoveError, PRUNE_AFTER, keep_after_done, move_kept};
    use crate::fsutil;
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
}
