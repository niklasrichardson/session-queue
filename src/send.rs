//! `cq send`: write one message into a recipient's inbox.

use std::collections::BTreeSet;
use std::fs;

use jiff::Timestamp;
use serde_json::Value;

use crate::bridge::aliases::{BRIDGE_NAME, State};
use crate::bridge::names::{Aliases, check_local};
use crate::error::{CqError, Result, exit};
use crate::fsutil::{self, MoveError};
use crate::message::{
    MAX_BODY_BYTES, MAX_HOPS, Message, MsgType, RATE_LIMIT, RATE_WINDOW, RECIPIENT_LIMIT,
    SCHEMA_VERSION, SENDER_LIMIT, Status,
};
use crate::names::{check_id, check_name, id_parts, is_valid_name};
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

/// Validate, enforce the limits, write the message and return its ID.
pub fn send(root: &Root, out: Outgoing, hops: Hops) -> Result<String> {
    let hops = check(root, &out, hops)?;
    let now = timefmt::now();
    let mut msg = prepare(out, hops, now);
    for _ in 0..5 {
        if publish(root, &msg)? {
            return Ok(msg.id);
        }
        msg.id = new_id(&msg.from, now);
    }
    Err(CqError::error("could not find a free message ID"))
}

/// Every check of `cq send`, in its order. Writes nothing. Returns the hops
/// of the new message.
pub fn check(root: &Root, out: &Outgoing, hops: Hops) -> Result<u32> {
    check_args(out)?;
    check_local(root, "--from", &out.from)?;
    check_recipient(root, &out.to)?;
    // Checked after the arguments, so a bad command is still a usage error.
    pause::check(root, "send")?;
    let hops = check_hops(root, out, hops)?;
    check_limits(root, &out.from, &out.to, timefmt::now())?;
    Ok(hops)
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

/// Refuse a recipient that is not a session on this computer, so that no
/// remote session ever gets a local inbox.
fn check_recipient(root: &Root, to: &str) -> Result<()> {
    let aliases = Aliases::of(root);
    if !aliases.may_be_remote(root, to) {
        return Ok(());
    }
    let refuse = |why: String| Err(CqError::refused(why));
    if to == BRIDGE_NAME {
        return refuse(format!("{to} is not a session, nothing was sent"));
    }
    let Some(list) = aliases.usable(root).map_err(|e| match &aliases {
        Aliases::Unreadable { .. } => CqError::refused(format!(
            "{e}. {to} can be one of them, because it has no inbox here, so nothing was sent"
        )),
        _ => e,
    })?
    else {
        return Ok(());
    };
    match list.aliases.get(to).map(|a| a.state) {
        Some(State::Prepared) => {
            refuse(format!("{to} waits for the owner to run cq-bridge accept"))
        }
        Some(State::Removed) | None => {
            refuse(format!("{to} is not registered any more, nothing was sent"))
        }
        Some(State::Active) => {
            pause::check(root, "send")?;
            // The outbox is the next step of issue #157.
            refuse(format!(
                "{to} is a session on another computer, and this cq cannot send there yet, nothing was sent"
            ))
        }
    }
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
    let recent = recent_messages(root, now);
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

/// Put the message into the recipient's inbox, with no checks. False when
/// its ID is taken there: nothing was sent, and the message needs a new ID.
pub fn publish(root: &Root, msg: &Message) -> Result<bool> {
    let inbox = root.inbox(&msg.to);
    fs::create_dir_all(&inbox)
        .map_err(|e| CqError::io(format!("create {}", inbox.display()), e))?;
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
/// `cq` generates; the recipient is the directory name.
fn recent_messages(root: &Root, now: Timestamp) -> Vec<(String, String)> {
    let since = now - RATE_WINDOW;
    let mut out = Vec::new();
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
        let hops = check(&root, &task(), Hops::Lookup).unwrap();
        assert_eq!(hops, 0);
        prepare(task(), hops, timefmt::now());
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
}
