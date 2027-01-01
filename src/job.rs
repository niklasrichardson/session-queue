//! A claimed job's record, shared by `cq dispatch` and
//! `cq watch --to-agy --agy-broker`: reserve the record folder before the
//! claim, claim, and build the `done` request for the finish chosen.
//!
//! The record folder is `CQ_ROOT/dispatch/NAME/ID/`. It is created before
//! the claim, so a claimed message always has a record; a folder that
//! already exists is never reused.
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::done::DoneRequest;
use crate::error::{CqError, Result, exit};
use crate::message::{DoneInput, MAX_BODY_BYTES, Message, Status};
use crate::root::message_file;
use crate::{Root, claim, done, pause};

/// How a claimed message is finished.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(tag = "action", rename_all = "lowercase", deny_unknown_fields)]
pub enum Finish {
    /// `cq done --reply --status STATUS` with `text`. Only for a task.
    Reply { status: Status, text: String },
    /// `cq done --reject` with `text` as the reason.
    Reject { text: String },
    /// Plain `cq done`.
    Done,
}

/// The folder that holds the records of `name`'s jobs.
pub fn records(root: &Root, name: &str) -> PathBuf {
    root.path().join("dispatch").join(name)
}

/// Reserve `jobs/ID/`, then claim `id`. `None` when the message is gone or
/// invalid (claim exit 1 or 3): the empty folder is removed again. `what`
/// names the worker in errors ("dispatch", "agy").
pub fn reserve_and_claim(
    root: &Root,
    name: &str,
    jobs: &Path,
    id: &str,
    what: &str,
) -> Result<Option<(PathBuf, Message)>> {
    let job = jobs.join(id);
    fs::create_dir(&job).map_err(|e| {
        if e.kind() == std::io::ErrorKind::AlreadyExists {
            CqError::refused(format!("{what} job {} already exists; message {id} was not claimed; inspect the existing record", job.display()))
        } else {
            CqError::io(format!("reserve {what} job; message was not claimed"), e)
        }
    })?;
    let bytes = match claim::claim(root, name, id) {
        Ok(bytes) => bytes,
        Err(e) => {
            let _ = fs::remove_dir(&job); // Only the empty directory reserved above.
            if e.code == exit::GONE || e.code == exit::INVALID {
                return Ok(None);
            }
            return Err(e);
        }
    };
    let message: Message = serde_json::from_slice(&bytes)
        .map_err(|e| CqError::error(format!("read claimed message: {e}")))?;
    Ok(Some((job, message)))
}

/// The `done` request that finishes `id` as `finish` says.
pub fn done_request(name: &str, id: &str, finish: &Finish) -> DoneRequest {
    let (status, reply, reject, input) = match finish {
        Finish::Reply { status, text } => (
            Some(*status),
            true,
            false,
            DoneInput {
                reply: Some(text.clone()),
                reason: None,
            },
        ),
        Finish::Reject { text } => (
            None,
            false,
            true,
            DoneInput {
                reply: None,
                reason: Some(text.clone()),
            },
        ),
        Finish::Done => (None, false, false, DoneInput::default()),
    };
    DoneRequest {
        name: name.to_owned(),
        id: id.to_owned(),
        status,
        reply,
        reject,
        no_answer: false,
        input,
    }
}

/// What became of a rejection that a worker made itself.
#[derive(Debug, PartialEq, Eq)]
pub enum Rejected {
    Told,
    /// The message is in `rejected/`, but its sender was not told, and why.
    NotTold(String),
    /// The queue was paused in between. The message is still claimed, and
    /// the same call can run again.
    Paused,
}

/// Reject the claimed message `id` because of its sender, before any agent
/// ran. No agent did anything, so there is nothing to review, and a sender
/// that a worker does not work for must not be able to stop it. So when the
/// answer cannot be sent before the message moves, the message is finished
/// without one. Before that, the answer is tried once more, unless a rule
/// refused it: the reason can have been short. An error means that the
/// message could not be moved.
pub fn reject_unlisted(root: &Root, name: &str, id: &str, reason: &str) -> Result<Rejected> {
    let text = reason.to_owned();
    let request = || done_request(name, id, &Finish::Reject { text: text.clone() });
    let claimed = || message_file(&root.processing(name), id).is_file();
    let mut tried = false;
    let e = loop {
        let Err(e) = done::done(root, request()) else {
            return Ok(Rejected::Told);
        };
        if e.code == exit::REPLY_NOT_SENT {
            break e;
        }
        if !claimed() {
            return Err(e);
        }
        if pause::is_paused(root) {
            return Ok(Rejected::Paused);
        }
        if tried || is_final(&e) {
            break e;
        }
        tried = true;
    };
    if e.code != exit::REPLY_NOT_SENT {
        let silent = DoneRequest {
            no_answer: true,
            ..request()
        };
        if let Err(e) = done::done(root, silent) {
            if claimed() && pause::is_paused(root) {
                return Ok(Rejected::Paused);
            }
            return Err(e);
        }
    }
    // The message has moved by now, so the last line of the refusal is over.
    let why = e.to_string();
    let why = why.trim_end_matches(done::CLAIMED).trim_end();
    Ok(Rejected::NotTold(why.to_owned()))
}

/// The same answer would be refused again at once.
fn is_final(e: &CqError) -> bool {
    e.code == exit::REFUSED && !pause::is_refusal(e)
}

/// `reply` cut to fit a message body, with a note that it was cut.
pub fn fit_reply(reply: impl Into<String>) -> String {
    let mut reply = reply.into();
    if reply.len() > MAX_BODY_BYTES {
        let mut end = MAX_BODY_BYTES - 32;
        while !reply.is_char_boundary(end) {
            end -= 1;
        }
        reply.truncate(end);
        reply.push_str("\n[truncated; see dispatch logs]");
    }
    reply
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bridge::fixtures::unanswerable;
    use crate::faults::Disk;
    use crate::root::reason_file;

    #[test]
    fn each_finish_gives_its_done_request() {
        let r = done_request(
            "w",
            "id",
            &Finish::Reply {
                status: Status::Failed,
                text: "t".into(),
            },
        );
        assert!(r.reply && !r.reject);
        assert_eq!(r.status, Some(Status::Failed));
        assert_eq!(r.input.reply.as_deref(), Some("t"));
        let r = done_request("w", "id", &Finish::Reject { text: "no".into() });
        assert!(r.reject && !r.reply && r.status.is_none());
        assert_eq!(r.input.reason.as_deref(), Some("no"));
        let r = done_request("w", "id", &Finish::Done);
        assert!(!r.reply && !r.reject && r.input.reply.is_none() && r.input.reason.is_none());
    }

    #[test]
    fn a_long_reply_is_cut_at_a_char_boundary() {
        let long = "é".repeat(MAX_BODY_BYTES);
        let cut = fit_reply(long);
        assert!(cut.len() <= MAX_BODY_BYTES, "{}", cut.len());
        assert!(cut.ends_with("[truncated; see dispatch logs]"));
        assert_eq!(fit_reply("short"), "short");
    }

    /// Refused before the move, with the queue as it is.
    #[test]
    fn an_unlisted_sender_that_nobody_may_answer_is_rejected_silently() {
        let dir = tempfile::tempdir().unwrap();
        let root = Root::at(dir.path().to_owned());
        root.init().unwrap();
        let id = unanswerable(&root, "w");
        claim::claim(&root, "w", &id).unwrap();
        let reject = || reject_unlisted(&root, "w", &id, "not for you");
        let claimed = message_file(&root.processing("w"), &id);

        // A pause comes first: the answer may be possible after it.
        std::fs::write(root.path().join("PAUSE"), "").unwrap();
        assert_eq!(reject().unwrap(), Rejected::Paused);
        assert!(claimed.exists());
        std::fs::remove_file(root.path().join("PAUSE")).unwrap();

        let Rejected::NotTold(why) = reject().unwrap() else {
            panic!("it was told")
        };
        assert!(why.contains("no rule lets w send a result"), "{why}");
        assert!(!why.contains("still claimed"), "{why}");
        assert!(!claimed.exists());
        let rejected = root.rejected("w");
        assert!(message_file(&rejected, &id).exists());
        let reason = std::fs::read_to_string(reason_file(&rejected, &id)).unwrap();
        assert!(reason.contains("not for you"), "{reason}");
        assert!(!root.path().join("bridge/outbox/mac").exists());
        assert_eq!(reject().unwrap_err().code, exit::NOT_FOUND);
    }

    /// The outbox cannot be used. That is no reason to stop either.
    #[test]
    fn an_unlisted_sender_is_rejected_when_the_outbox_fails() {
        let dir = tempfile::tempdir().unwrap();
        let root = Root::at(dir.path().to_owned());
        root.init().unwrap();
        let id = unanswerable(&root, "queue-admin");
        claim::claim(&root, "queue-admin", &id).unwrap();
        let outbox = root.path().join("bridge/outbox");
        std::fs::remove_dir(&outbox).unwrap();
        std::fs::write(&outbox, "").unwrap();
        let rejected = reject_unlisted(&root, "queue-admin", &id, "no").unwrap();
        assert!(matches!(rejected, Rejected::NotTold(_)), "{rejected:?}");
        assert!(message_file(&root.rejected("queue-admin"), &id).exists());
    }

    /// A failure that is over at the second try does not cost the answer.
    #[test]
    fn an_unlisted_sender_is_told_after_a_short_failure() {
        let dir = tempfile::tempdir().unwrap();
        let root = Root::at(dir.path().to_owned());
        root.init().unwrap();
        let id = unanswerable(&root, "queue-admin");
        claim::claim(&root, "queue-admin", &id).unwrap();
        let outbox = root.path().join("bridge/outbox");
        let disk = Disk::watch();
        disk.fail_flush(&outbox);
        let request = || done_request("queue-admin", &id, &Finish::Reject { text: "no".into() });
        assert_eq!(done::done(&root, request()).unwrap_err().code, exit::ERROR);

        disk.fail_flush(&outbox);
        let rejected = reject_unlisted(&root, "queue-admin", &id, "no").unwrap();
        assert_eq!(rejected, Rejected::Told);
        assert!(message_file(&root.rejected("queue-admin"), &id).exists());
        assert_eq!(std::fs::read_dir(outbox.join("mac")).unwrap().count(), 1);
    }

    /// Only a refusal by a rule is not worth a second try.
    #[test]
    fn a_pause_is_no_final_refusal() {
        let dir = tempfile::tempdir().unwrap();
        let root = Root::at(dir.path().to_owned());
        root.init().unwrap();
        let id = unanswerable(&root, "w");
        claim::claim(&root, "w", &id).unwrap();
        let refused = || {
            let finish = Finish::Reject { text: "no".into() };
            done::done(&root, done_request("w", &id, &finish)).unwrap_err()
        };
        assert!(is_final(&refused()));
        let holds = root.path().join("bridge/holds");
        for pause in [root.path().join("PAUSE"), holds.join("x.json")] {
            std::fs::write(&pause, "").unwrap();
            let e = refused();
            assert_eq!(e.code, exit::REFUSED);
            assert!(!is_final(&e), "{e}");
            std::fs::remove_file(pause).unwrap();
        }
    }

    #[test]
    fn finish_round_trips_as_json() {
        for f in [
            Finish::Reply {
                status: Status::Ok,
                text: "x".into(),
            },
            Finish::Reject { text: "y".into() },
            Finish::Done,
        ] {
            let s = serde_json::to_string(&f).unwrap();
            assert_eq!(serde_json::from_str::<Finish>(&s).unwrap(), f);
        }
        assert!(serde_json::from_str::<Finish>(r#"{"action":"reject","text":"y","x":1}"#).is_err());
    }
}
