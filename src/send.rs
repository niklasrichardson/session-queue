//! `cq send`: write one message into a recipient's inbox, or into the outbox
//! for a session on another computer.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

use jiff::Timestamp;
use serde_json::Value;

use crate::bridge::MAX_SUBJECT_BYTES;
use crate::bridge::aliases::{AliasList, BRIDGE_NAME};
use crate::bridge::incoming::Origin;
use crate::bridge::locks;
use crate::bridge::names::{Aliases, check_owned, make_local, make_session};
use crate::bridge::values::TransferId;
use crate::error::{CqError, Result, exit};
use crate::fsutil::{self, MoveError};
use crate::message::{
    MAX_BODY_BYTES, MAX_HOPS, Message, MsgType, RATE_LIMIT, RATE_WINDOW, RECIPIENT_LIMIT,
    SCHEMA_VERSION, SENDER_LIMIT, Status,
};
use crate::names::{check_id, check_name, id_parts, is_valid_name};
use crate::outbox::{self, NotQueued, Outbox, Route};
use crate::pause;
use crate::root::{Root, message_file};
use crate::timefmt;

/// Where `hops` comes from.
#[derive(Debug, Clone, Copy)]
pub enum Hops {
    /// Look up `--parent` and `--reply-to` in the sender's `.processing/`
    /// and `done/` (the `cq send` command).
    Lookup,
    /// The caller already knows the hops of the message it answers
    /// (`cq done` and `cq claim`); the new message gets one more.
    After(u32),
}

#[derive(Debug, Clone)]
pub struct Outgoing {
    pub from: String,
    pub to: String,
    pub kind: MsgType,
    pub subject: String,
    pub body: String,
    pub reply_to: Option<String>,
    pub parent: Option<String>,
    pub status: Option<Status>,
}

/// A message that was sent.
#[derive(Debug)]
pub struct Sent {
    pub id: String,
    /// What to tell the sender on stderr. Empty for a local message.
    pub notes: Vec<String>,
}

/// What `check` found out.
#[derive(Debug)]
pub struct Checked {
    /// Of the new message, when it is a local one.
    pub hops: u32,
    /// The recipient is a remote session.
    pub remote: Option<ToRemote>,
}

/// A message to a remote session.
#[derive(Debug)]
pub struct ToRemote {
    pub route: Route,
    /// The transfer of the task that a result answers.
    pub task: Option<TransferId>,
}

/// Validate, enforce the limits, and write the message: into the inbox of a
/// local recipient, or into the outbox for a remote one.
pub fn send(root: &Root, out: Outgoing, hops: Hops) -> Result<Sent> {
    let checked = check(root, &out, hops)?;
    if let Some(remote) = checked.remote {
        return queue(root, out, remote);
    }
    let now = timefmt::now();
    let mut msg = prepare(out, checked.hops, now);
    for _ in 0..5 {
        if publish(root, &msg)? {
            return Ok(Sent {
                id: msg.id,
                notes: Vec::new(),
            });
        }
        msg.id = new_id(&msg.from, now);
    }
    Err(CqError::error("could not find a free message ID"))
}

/// Every check of `cq send`, in its order. Writes nothing.
pub fn check(root: &Root, out: &Outgoing, hops: Hops) -> Result<Checked> {
    check_args(out)?;
    check_owned(root, "--from", &out.from)?;
    let remote = remote_recipient(root, &out.to)?;
    // Checked after the arguments, so a bad command is still a usage error.
    pause::check(root, "send")?;
    let checked = match remote {
        None => Checked {
            hops: check_hops(root, out, hops)?,
            remote: None,
        },
        Some((list, route)) => {
            let task = check_remote(root, out, &list, &route)?;
            Checked {
                hops: 0,
                remote: Some(ToRemote { route, task }),
            }
        }
    };
    check_limits(root, &out.from, &out.to, timefmt::now())?;
    Ok(checked)
}

/// Put a message for a remote session into the outbox. What `check` found is
/// looked at again under the computer lock, and the task of a result under
/// the claim lock of its session too.
fn queue(root: &Root, out: Outgoing, remote: ToRemote) -> Result<Sent> {
    let now = timefmt::now();
    let route = remote.route.clone();
    let computer = route.computer.clone();
    let (from, kind) = (out.from.clone(), out.kind);
    let answers = out.reply_to.clone().filter(|_| kind == MsgType::Result);
    // Held until the entry is in place, so that no `cq requeue` brings the
    // task back meanwhile.
    let _claim_lock = if answers.is_some() {
        make_session(root, "--from", &from)?;
        Some(locks::claim(root, &from)?)
    } else {
        None
    };
    let outbox = Outbox::open(root, remote.route)?;
    pause::check(root, "send")?;
    outbox::check_rule(outbox.list(), &from, &out.to, kind)?;
    check_limits(root, &from, &out.to, now)?;
    let task = match &answers {
        Some(id) => {
            let (transfer, path) = answered(root, &from, id, &route)?;
            if remote.task.as_ref() != Some(&transfer) {
                return Err(CqError::refused(format!(
                    "the task {id} was replaced by another one in the meantime, nothing was sent"
                )));
            }
            keep_finished(root, &from, id, &path)?;
            Some(transfer)
        }
        None => None,
    };
    let message = prepare(out, 0, now);
    let id = message.id.clone();
    let entry = outbox.entry(outbox::content(message, task), now)?;
    outbox.check_room(&entry)?;
    outbox.check_first_answer(&entry)?;
    let staged = outbox.stage(&entry)?;
    fsutil::step_done("send.staged");
    let queued = staged.queue();
    fsutil::step_done("send.queued");
    match queued {
        Ok(warning) => {
            let mut notes = vec![outbox::queued_note(&computer, &from)];
            notes.extend(warning);
            Ok(Sent { id, notes })
        }
        Err(NotQueued {
            unknown: false,
            why,
        }) => Err(CqError::error(format!("the message was not queued: {why}"))),
        Err(NotQueued { unknown: true, why }) => {
            let next = if kind == MsgType::Result {
                "The same command is safe: it is refused if this answer is queued".to_owned()
            } else {
                format!("Look for it before you send it again: cq list --as {from} --outgoing")
            };
            Err(CqError::error(format!(
                "could not tell whether the message {id} is queued (transfer {}): {why}. {next}",
                entry.transfer_id
            )))
        }
    }
}

/// The names, IDs, status and body size. Reads nothing from the root.
pub fn check_args(out: &Outgoing) -> Result<()> {
    check_name("--from", &out.from)?;
    check_name("--to", &out.to)?;
    for (what, id) in [("--reply-to", &out.reply_to), ("--parent", &out.parent)] {
        if let Some(id) = id {
            check_id(what, id)?;
        }
    }
    match (out.kind, out.status) {
        (MsgType::Result, None) => {
            return Err(CqError::usage(
                "--type result needs --status ok|failed|rejected",
            ));
        }
        (MsgType::Task | MsgType::Info, Some(_)) => {
            return Err(CqError::usage("--status is only for --type result"));
        }
        _ => {}
    }
    if out.body.len() > MAX_BODY_BYTES {
        return Err(CqError::refused(format!(
            "body is {} bytes; the limit is {MAX_BODY_BYTES}. Put large content in a file and send its path",
            out.body.len()
        )));
    }
    Ok(())
}

/// The alias list and the route, when `to` is a remote session. `None` when
/// it is one on this computer. Refused when it is neither, so that no remote
/// session ever gets a local inbox.
fn remote_recipient(root: &Root, to: &str) -> Result<Option<(AliasList, Route)>> {
    let aliases = Aliases::of(root);
    if !aliases.may_be_remote(root, to) {
        return Ok(None);
    }
    if to == BRIDGE_NAME {
        return Err(CqError::refused(format!(
            "{to} is not a session, nothing was sent"
        )));
    }
    aliases.usable(root).map_err(|e| match &aliases {
        Aliases::Unreadable { .. } => CqError::refused(format!(
            "{e}. {to} can be a remote session, because no session here uses this name, so nothing was sent"
        )),
        _ => e,
    })?;
    let Aliases::List(list) = aliases else {
        return Ok(None);
    };
    let route = Route::to_session(&list, to)?;
    Ok(Some((list, route)))
}

/// What only a message to a remote session must fulfil. Returns the transfer
/// of the task that a result answers.
fn check_remote(
    root: &Root,
    out: &Outgoing,
    list: &AliasList,
    route: &Route,
) -> Result<Option<TransferId>> {
    let to = &out.to;
    let refuse = |why: String| Err(CqError::refused(format!("{why}, nothing was sent")));
    if out.parent.is_some() {
        return refuse(format!(
            "--parent cannot be used for {to}, a session on another computer"
        ));
    }
    let task = match (out.kind, &out.reply_to) {
        (MsgType::Result, Some(id)) => Some(answered(root, &out.from, id, route)?.0),
        (MsgType::Result, None) => {
            return refuse(format!(
                "a result for {to} needs --reply-to with the task that it answers"
            ));
        }
        (MsgType::Task | MsgType::Info, Some(_)) => {
            return refuse(format!(
                "--reply-to is only for --type result when {to}, a session on another computer, gets it"
            ));
        }
        (MsgType::Task | MsgType::Info, None) => None,
    };
    outbox::check_rule(list, &out.from, to, out.kind)?;
    if out.subject.len() > MAX_SUBJECT_BYTES {
        return refuse(format!(
            "the subject is {} bytes; the limit for a session on another computer is {MAX_SUBJECT_BYTES}",
            out.subject.len()
        ));
    }
    Ok(task)
}

/// The transfer of the task `id`, which `from` claimed and which the session
/// of `route` sent, and the file of the task.
fn answered(root: &Root, from: &str, id: &str, route: &Route) -> Result<(TransferId, PathBuf)> {
    let refuse = |why: String| Err(CqError::refused(format!("{why}, nothing was sent")));
    let found = [root.processing(from), root.done(from), root.rejected(from)]
        .into_iter()
        .map(|d| message_file(&d, id))
        .find(|p| p.is_file());
    let Some(path) = found else {
        return refuse(format!(
            "message {id} is not in {from}'s .processing/, done/ or rejected/"
        ));
    };
    let bytes = fsutil::read_with_retry(&path)
        .map_err(|e| CqError::io(format!("read {}", path.display()), e))?;
    let Ok(task) = serde_json::from_slice::<Message>(&bytes) else {
        return refuse(format!("the file of {id} cannot be read"));
    };
    if task.kind != MsgType::Task {
        return refuse(format!(
            "--reply-to refused: {id} is a {}, and only task messages get replies",
            task.kind.as_str()
        ));
    }
    match Origin::of(&bytes) {
        Origin::Remote(remote) if remote.registration == route.registration => {
            Ok((remote.transfer_id, path))
        }
        Origin::Remote(_) | Origin::Local => refuse(format!(
            "{} is not the session that sent {id}",
            route.target
        )),
        Origin::Unreadable => refuse(format!("the field `remote` of {id} cannot be read")),
    }
}

/// Make the place of the finished task `id`, at `path`, durable before its
/// answer is queued. Else a power cut could bring the task back, next to its
/// answer. A task that is still claimed is not finished, so nothing is done
/// for it. The caller holds the claim lock of `from`.
fn keep_finished(root: &Root, from: &str, id: &str, path: &Path) -> Result<()> {
    let claimed = root.processing(from);
    let dir = path.parent().expect("a message is in a folder");
    if dir == claimed {
        return Ok(());
    }
    fsutil::durable_dir(dir)
        .and_then(|()| fsutil::flush_moved(&claimed, path))
        .map_err(|e| {
            CqError::io(
                format!(
                    "nothing was queued: a power cut could bring the task {id} back, because its place at {} is not safely on the disk",
                    path.display()
                ),
                e,
            )
        })
}

/// The hop limit. Returns the hops of the new message.
pub fn check_hops(root: &Root, out: &Outgoing, hops: Hops) -> Result<u32> {
    // An answer ends its chain, so it may have one hop more than any other
    // message. Otherwise a task with the highest stored count could never
    // be answered. Answers are what `cq done` and `cq claim` send, and a
    // result that replies to a task.
    let (hops, highest) = match hops {
        Hops::After(h) => (h.saturating_add(1), MAX_HOPS),
        Hops::Lookup => {
            let hops = lookup_hops(root, &out.from, &out.reply_to, &out.parent)?;
            let answer = out.kind == MsgType::Result && out.reply_to.is_some();
            (hops, if answer { MAX_HOPS } else { MAX_HOPS - 1 })
        }
    };
    if hops > highest {
        return Err(CqError::refused(format!(
            "hop limit reached: this message would have {hops} hops (at most {highest} allowed)"
        )));
    }
    Ok(hops)
}

/// The pair, recipient and sender limits, for one more message at `now`.
pub fn check_limits(root: &Root, from: &str, to: &str, now: Timestamp) -> Result<()> {
    Recent::of(root, now).check(from, to)
}

/// What the limits count, for a program that sends several messages at once.
pub struct Recent(Vec<(String, String)>);

impl Recent {
    pub fn of(root: &Root, now: Timestamp) -> Self {
        Self(recent_messages(root, now))
    }

    /// Count a message that was sent since then.
    pub fn add(&mut self, from: &str, to: &str) {
        self.0.push((to.to_owned(), from.to_owned()));
    }

    pub fn check(&self, from: &str, to: &str) -> Result<()> {
        let recent = &self.0;
        let pair = recent.iter().filter(|(t, f)| t == to && f == from).count();
        if pair >= RATE_LIMIT {
            return Err(CqError::refused(format!(
                "rate limit reached: {pair} messages from {from} to {to} in the last hour (limit {RATE_LIMIT})"
            )));
        }
        let to_recipient = recent.iter().filter(|(t, _)| t == to).count();
        if to_recipient >= RECIPIENT_LIMIT {
            return Err(CqError::refused(format!(
                "recipient limit reached: {to_recipient} messages to {to} from all senders in the last hour (limit {RECIPIENT_LIMIT})"
            )));
        }
        let from_sender = recent.iter().filter(|(_, f)| f == from).count();
        if from_sender >= SENDER_LIMIT {
            return Err(CqError::refused(format!(
                "sender limit reached: {from_sender} messages from {from} to all recipients in the last hour (limit {SENDER_LIMIT})"
            )));
        }
        Ok(())
    }
}

/// The message, with an ID that may still be taken. The session IDs come
/// from the environment. Writes nothing.
pub fn prepare(out: Outgoing, hops: u32, now: Timestamp) -> Message {
    let env_id = |k: &str| std::env::var(k).ok().filter(|v| !v.is_empty());
    Message {
        schema_version: SCHEMA_VERSION,
        id: new_id(&out.from, now),
        from: out.from,
        to: out.to,
        kind: out.kind,
        subject: out.subject,
        body: out.body,
        reply_to: out.reply_to,
        parent: out.parent,
        status: out.status,
        hops,
        created: timefmt::rfc3339(now),
        from_session_id: env_id("CLAUDE_CODE_SESSION_ID"),
        from_host_session_id: env_id("CLAUDE_CODE_HOST_SESSION_ID"),
    }
}

/// A message ID with a new random suffix.
pub fn new_id(from: &str, now: Timestamp) -> String {
    format!(
        "{}-{from}-{:04x}",
        timefmt::id_stamp(now),
        fsutil::random_u16()
    )
}

/// The contents of a message file.
pub fn file_bytes(msg: &Message) -> Vec<u8> {
    let mut bytes = serde_json::to_vec_pretty(msg).expect("a message always serialises");
    bytes.push(b'\n');
    bytes
}

/// Put the message into the recipient's inbox. The only check is that the
/// name of a new one is still free (exit 5). If it was given to a remote
/// session since the caller looked, the error warns that a repeat leaves this
/// computer. False when the ID is taken there: nothing was sent, and the
/// message needs a new ID.
pub fn publish(root: &Root, msg: &Message) -> Result<bool> {
    let inbox = root.inbox(&msg.to);
    make_local(root, "recipient", &msg.to).map_err(|e| {
        if e.code != exit::REFUSED {
            return e;
        }
        let to = &msg.to;
        let repeat = match Aliases::of(root) {
            Aliases::List(list) if Route::to_session(&list, to).is_ok() => {
                format!(
                    ". {to} is a remote session now, so the same command would send to that one"
                )
            }
            _ => String::new(),
        };
        CqError::refused(format!("{e}. Nothing was sent{repeat}"))
    })?;
    let tmp = fsutil::write_tmp(&root.tmp(), &msg.id, &file_bytes(msg))
        .map_err(|e| CqError::io(format!("write to {}", root.tmp().display()), e))?;
    match fsutil::move_with_retry(&tmp, &message_file(&inbox, &msg.id)) {
        Ok(()) => Ok(true),
        Err(MoveError::Exists) => {
            let _ = fs::remove_file(&tmp);
            Ok(false)
        }
        Err(MoveError::Gone) => Err(CqError::error(format!(
            "temp file {} vanished before it was moved",
            tmp.display()
        ))),
        Err(MoveError::Failed(e)) => {
            let _ = fs::remove_file(&tmp);
            Err(CqError::new(
                exit::RENAME_FAILED,
                format!("could not move the message into {}: {e}", inbox.display()),
            ))
        }
    }
}

/// 1 + the highest `hops` of the named messages, read from the sender's
/// `.processing/` or `done/`; 0 when none is named. Refuses a `reply_to`
/// that does not name a task: only task messages get replies.
fn lookup_hops(
    root: &Root,
    from: &str,
    reply_to: &Option<String>,
    parent: &Option<String>,
) -> Result<u32> {
    let mut hops = None;
    for (id, is_reply) in [(reply_to, true), (parent, false)] {
        let Some(id) = id else { continue };
        let found = [root.processing(from), root.done(from)]
            .into_iter()
            .map(|d| message_file(&d, id))
            .find(|p| p.is_file());
        let Some(path) = found else {
            return Err(CqError::refused(format!(
                "message {id} is not in {from}'s .processing/ or done/; send only about messages you have claimed"
            )));
        };
        let bytes = fsutil::read_with_retry(&path)
            .map_err(|e| CqError::io(format!("read {}", path.display()), e))?;
        let value = serde_json::from_slice::<Value>(&bytes).ok();
        let field = |key: &str| value.as_ref().and_then(|v| v.get(key));
        let h = field("hops")
            .and_then(Value::as_u64)
            .ok_or_else(|| CqError::refused(format!("message {id} has no readable hops")))?;
        let kind = field("type").and_then(Value::as_str);
        if is_reply && kind != Some(MsgType::Task.as_str()) {
            return Err(CqError::refused(format!(
                "--reply-to refused: {id} is a {}, and only task messages get replies. Use --parent to send a new message about it",
                kind.unwrap_or("message of unknown type")
            )));
        }
        let h = u32::try_from(h).unwrap_or(u32::MAX);
        hops = Some(hops.map_or(h, |m: u32| m.max(h)));
    }
    Ok(hops.map_or(0, |h| h.saturating_add(1)))
}

/// `(to, from)` for every message created in the last `RATE_WINDOW`,
/// counted across each recipient's inbox, `.processing/`, `done/`,
/// `rejected/` and `dlq/`. Sender and time come from the file name, which
/// `cq` generates; the recipient is the directory name. Messages to remote
/// sessions count too, from the outbox.
fn recent_messages(root: &Root, now: Timestamp) -> Vec<(String, String)> {
    let since = now - RATE_WINDOW;
    let mut out = outbox::queued_since(root, since);
    for to in recipients(root) {
        let dirs = [
            root.inbox(&to),
            root.processing(&to),
            root.done(&to),
            root.rejected(&to),
            root.dlq(&to),
        ];
        for dir in &dirs {
            for stem in fsutil::json_stems(dir, |_| true) {
                if let Some((stamp, from)) = id_parts(&stem)
                    && timefmt::parse_id_stamp(stamp).is_some_and(|t| t > since)
                {
                    out.push((to.clone(), from.to_owned()));
                }
            }
        }
    }
    out
}

/// Every name with a directory under `inbox/`, `done/`, `rejected/` or
/// `dlq/`, once each.
fn recipients(root: &Root) -> BTreeSet<String> {
    ["inbox", "done", "rejected", "dlq"]
        .iter()
        .filter_map(|top| fs::read_dir(root.path().join(top)).ok())
        .flatten()
        .filter_map(|e| e.ok())
        .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
        .filter_map(|e| e.file_name().into_string().ok())
        .filter(|n| is_valid_name(n))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::message::validate;

    fn root() -> (tempfile::TempDir, Root) {
        let dir = tempfile::tempdir().unwrap();
        let root = Root::at(dir.path().to_owned());
        root.init().unwrap();
        (dir, root)
    }

    fn task() -> Outgoing {
        Outgoing {
            from: "a".into(),
            to: "b".into(),
            kind: MsgType::Task,
            subject: "s".into(),
            body: "text".into(),
            reply_to: None,
            parent: None,
            status: None,
        }
    }

    #[test]
    fn checking_and_preparing_write_nothing() {
        let (_dir, root) = root();
        let checked = check(&root, &task(), Hops::Lookup).unwrap();
        assert_eq!(checked.hops, 0);
        assert!(checked.remote.is_none());
        prepare(task(), checked.hops, timefmt::now());
        assert!(!root.inbox("b").exists());
        assert_eq!(fs::read_dir(root.tmp()).unwrap().count(), 0);
    }

    /// The order in which a send with several faults is refused.
    #[test]
    fn the_checks_run_in_order() {
        let (_dir, root) = root();
        fs::write(root.pause(), "").unwrap();
        let out = Outgoing {
            status: Some(Status::Ok),
            ..task()
        };
        let e = check(&root, &out, Hops::After(MAX_HOPS)).unwrap_err();
        assert_eq!(e.code, exit::USAGE, "{e}");
        let e = check(&root, &task(), Hops::After(MAX_HOPS)).unwrap_err();
        assert!(e.message.contains("PAUSE"), "{e}");
        fs::remove_file(root.pause()).unwrap();
        for _ in 0..RATE_LIMIT {
            send(&root, task(), Hops::Lookup).unwrap();
        }
        let e = check(&root, &task(), Hops::After(MAX_HOPS)).unwrap_err();
        assert!(e.message.contains("hop limit"), "{e}");
        let e = check(&root, &task(), Hops::Lookup).unwrap_err();
        assert!(e.message.starts_with("rate limit"), "{e}");
        // The limits alone, an hour later.
        let later = timefmt::now() + RATE_WINDOW + RATE_WINDOW;
        check_limits(&root, "a", "b", later).unwrap();
    }

    #[test]
    fn a_published_message_is_valid_and_never_replaces_another() {
        let (_dir, root) = root();
        let msg = prepare(task(), 2, timefmt::now());
        assert!(publish(&root, &msg).unwrap());
        let path = message_file(&root.inbox("b"), &msg.id);
        let bytes = fs::read(&path).unwrap();
        assert_eq!(bytes, file_bytes(&msg));
        assert_eq!(validate(&bytes, "b", &msg.id).unwrap(), msg);

        let second = Message {
            body: "other".into(),
            ..msg.clone()
        };
        assert!(!publish(&root, &second).unwrap());
        assert_eq!(fs::read(&path).unwrap(), bytes);
        assert_eq!(fs::read_dir(root.tmp()).unwrap().count(), 0);
    }

    /// The alias gets another session, or a pause starts, after the first
    /// look and before the lock.
    #[test]
    fn a_change_before_the_lock_queues_nothing() {
        for kind in [MsgType::Task, MsgType::Result] {
            for (change, text) in outbox::tests::CHANGES {
                let fx = outbox::tests::fx();
                let out = outbox::tests::out(kind);
                let checked = check(&fx.root, &out, Hops::Lookup).unwrap();
                change(&fx);
                let e = queue(&fx.root, out, checked.remote.unwrap()).unwrap_err();
                assert_eq!(e.code, exit::REFUSED, "{e}");
                assert!(e.message.contains(text), "{e}");
                assert!(fx.queued().is_empty());
            }
        }
    }
}
