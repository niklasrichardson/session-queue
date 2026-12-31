//! The digest of `docs/BRIDGE.md`, section 6.8. The receiver keeps it, to see
//! whether a transfer ID comes back with other content.

use cq::bridge::values::{Digest, Time};
use cq::message::Status;
use sha2::{Digest as _, Sha256};

use super::{Control, Message};
use crate::rules::command_name;

impl Message {
    /// Of all fields but the transfer ID.
    pub fn digest(&self) -> Digest {
        digest(&[
            Some("cq-bridge/1 message"),
            Some(self.kind.as_str()),
            Some(&self.from),
            Some(&self.to),
            Some(&self.subject),
            Some(&self.body),
            self.status.map(status_name),
            Some(&self.hops.to_string()),
            self.reply_to.as_ref().map(|id| id.as_str()),
            Some(&self.original_id),
            Some(&time(self.created)),
            Some(&time(self.queued_at)),
        ])
    }
}

impl Control {
    /// Of all fields but the transfer ID.
    pub fn digest(&self) -> Digest {
        digest(&[
            Some("cq-bridge/1 control"),
            Some(command_name(self.command)),
            Some(&self.from),
            self.target.as_deref(),
            Some(&time(self.queued_at)),
        ])
    }
}

fn status_name(status: Status) -> &'static str {
    match status {
        Status::Ok => "ok",
        Status::Failed => "failed",
        Status::Rejected => "rejected",
    }
}

fn time(t: Time) -> String {
    t.into()
}

/// A field that is absent is one byte 0. One that is there is one byte 1, its
/// length as 4 bytes big-endian, and its bytes.
fn digest(fields: &[Option<&str>]) -> Digest {
    let mut hash = Sha256::new();
    for field in fields {
        let Some(text) = field else {
            hash.update([0]);
            continue;
        };
        let len = u32::try_from(text.len()).expect("a field is shorter than 4 GiB");
        hash.update([1]);
        hash.update(len.to_be_bytes());
        hash.update(text);
    }
    let hex: String = hash.finalize().iter().map(|b| format!("{b:02x}")).collect();
    Digest::try_from(hex).expect("a SHA-256 is 64 hex digits")
}
