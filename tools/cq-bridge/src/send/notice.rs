//! The notice to the session whose message or command did not arrive, or may
//! not have arrived (`docs/BRIDGE.md`, section 15.3).

use std::fs;

use cq::bridge::Folder;
use cq::bridge::aliases::BRIDGE_NAME;
use cq::bridge::outgoing::{Content, Entry, State};
use cq::bridge::receipt::Code;
use cq::bridge::values::TransferId;
use cq::fsutil::{self, DurableMoveError, MoveError};
use cq::message::{Message, MsgType, line_text};
use cq::pause;
use cq::root::message_file;
use cq::send::{self, Outgoing, Recent};
use cq::timefmt::Timestamp;

use super::{Look, Sender, is_ahead};
use crate::receive::{MAX_IDS, Stop, failed, make_inbox, word};

/// Before a notice that could not be given is tried again, in seconds.
const AGAIN: i64 = 60;
/// Of the subject in the subject of the notice, in characters.
const MAX_SUBJECT: usize = 200;

/// A notice that is not finished.
pub struct Wait {
    /// What the notice is about. Another state needs a notice of its own.
    about: (State, Option<Code>),
    /// In seconds.
    until: i64,
    /// The session has it, and only the entry does not say so yet.
    is_given: bool,
    /// Why, unless it is a limit or a pause. It had its line in the log.
    pub problem: Option<String>,
}

impl Wait {
    fn new(entry: &Entry) -> Self {
        Self {
            about: (entry.state, entry.code),
            until: i64::MIN,
            is_given: false,
            problem: None,
        }
    }

    fn is_for(&self, entry: &Entry) -> bool {
        self.about == (entry.state, entry.code)
    }
}

/// A session must know of this state.
pub fn is_due_for(state: State) -> bool {
    matches!(
        state,
        State::Refused | State::Expired | State::Held | State::Unclear
    )
}

/// The notice is still to come.
pub fn is_due(entry: &Entry) -> bool {
    !entry.noticed && is_due_for(entry.state)
}

/// Who asked for it, and gets the notice.
fn asker(entry: &Entry) -> &str {
    match &entry.content {
        Content::Message { message, .. } => &message.from,
        Content::Control { control } => &control.from,
    }
}

/// The subject and the body. Everything in them is from this computer, but
/// for the code, which is one word of a list.
fn text(entry: &Entry) -> (String, String) {
    let computer = &entry.computer;
    let (what, subject, show) = match &entry.content {
        Content::Message { message, .. } => (
            format!(
                "{} to {}, ID {}",
                message.kind.as_str(),
                message.to,
                message.id
            ),
            line_text(&message.subject, MAX_SUBJECT),
            format!("cq list --as {} --outgoing --all", message.from),
        ),
        Content::Control { control } => {
            let command = word(control.command);
            (
                format!("command {command} for {}", control.target),
                format!("{command} {}", control.target),
                format!("cq remote show {computer}"),
            )
        }
    };
    let is_control = matches!(entry.content, Content::Control { .. });
    let (start, meaning) = match entry.state {
        State::Unclear if is_control => (
            "Delivery unclear",
            "The other computer may have done it. Do not send it again without asking.",
        ),
        _ if is_control => ("Not delivered", "The other computer did not do it."),
        State::Unclear => (
            "Delivery unclear",
            "The other session may have it. Do not send it again without asking.",
        ),
        State::Held => (
            "Not delivered",
            "The other computer keeps it, and did not give it to the session.",
        ),
        _ => ("Not delivered", "The other session did not get it."),
    };
    let code = entry.code.map(|c| format!(", code {}", word(c)));
    let body = format!(
        "Your {what}\nComputer: {computer}\nState: {}{}\nTransfer: {}\n\n{meaning}\nTo see more: {show}\n",
        word(entry.state),
        code.unwrap_or_default(),
        entry.transfer_id
    );
    (format!("{start}: {subject}"), body)
}

impl Sender {
    pub(super) fn notice(&self, entry: &Entry, now: Timestamp) -> Message {
        let (subject, body) = text(entry);
        let outgoing = Outgoing {
            from: BRIDGE_NAME.to_owned(),
            to: asker(entry).to_owned(),
            kind: MsgType::Info,
            subject,
            body,
            reply_to: None,
            parent: None,
            status: None,
        };
        let mut message = send::prepare(outgoing, 0, now);
        // `prepare` takes those of the session that started this bridge, and
        // it did not send the notice.
        message.from_session_id = None;
        message.from_host_session_id = None;
        message
    }

    pub(super) fn publish(&self, mut message: Message, now: Timestamp) -> Result<(), Stop> {
        make_inbox(&self.root, &message.to)?;
        let inbox = self.root.inbox(&message.to);
        let tmp_dir = self.bridge.folder(Folder::Tmp);
        for _ in 0..MAX_IDS {
            let tmp = fsutil::write_tmp(&tmp_dir, &message.id, &send::file_bytes(&message));
            let tmp = tmp.map_err(failed("write to", &tmp_dir))?;
            let path = message_file(&inbox, &message.id);
            match fsutil::move_durable(&tmp, &path) {
                Ok(()) => return Ok(()),
                Err(DurableMoveError::NotMoved(MoveError::Exists)) => {
                    let _ = fs::remove_file(&tmp);
                }
                Err(e) => {
                    let _ = fs::remove_file(&tmp);
                    return Err(Stop::Failed(format!("move to {}: {e}", path.display())));
                }
            }
            message.id = (self.new_id)(&message.from, now);
        }
        Err(Stop::Failed(format!("{MAX_IDS} message IDs are taken")))
    }
}

impl Look<'_> {
    /// The last try is long enough ago.
    pub(super) fn is_time_for_notice(&self, entry: &Entry) -> bool {
        let wait = self.known.notices.get(&entry.transfer_id);
        wait.filter(|w| w.is_for(entry))
            .is_none_or(|w| !is_ahead(w.until, AGAIN, self.now))
    }

    /// The same for an entry in `sent/`, without reading it: its state does
    /// not change any more.
    pub(super) fn is_put_off(&self, id: &TransferId) -> bool {
        let wait = self.known.notices.get(id);
        wait.is_some_and(|w| w.about.0.is_final() && is_ahead(w.until, AGAIN, self.now))
    }

    /// Tell the session, when it was not told yet, and then write that down.
    /// The lock of the computer is held, and `entry` was read under it. After
    /// a crash between the two the session is told twice.
    pub(super) fn give_notice(&mut self, folder: Folder, entry: Entry) -> Result<(), Stop> {
        if !is_due(&entry) || !self.is_time_for_notice(&entry) {
            return Ok(());
        }
        let id = entry.transfer_id.clone();
        let wait = self.known.notices.remove(&id);
        let wait = wait.filter(|w| w.is_for(&entry));
        let mut wait = wait.unwrap_or_else(|| Wait::new(&entry));
        let result = self.try_notice(folder, entry, &mut wait.is_given);
        if !matches!(result, Ok(true)) {
            wait.until = self.now.as_second() + AGAIN;
            wait.problem = match &result {
                Err(Stop::Failed(why)) => Some(why.clone()),
                _ => None,
            };
            self.known.notices.insert(id, wait);
        }
        result.map(drop)
    }

    /// False when a limit or the pause does not let it through now.
    fn try_notice(
        &mut self,
        folder: Folder,
        mut entry: Entry,
        is_given: &mut bool,
    ) -> Result<bool, Stop> {
        let of = self.of;
        if !*is_given {
            let (root, now) = (&of.root, self.now);
            if pause::is_paused(root) {
                return Ok(false);
            }
            // To count takes long when `sent/` has thousands of entries.
            let recent = self.recent.get_or_insert_with(|| Recent::of(root, now));
            if recent.check(BRIDGE_NAME, asker(&entry)).is_err() {
                return Ok(false);
            }
            // The notice must not say more than the disk does.
            let path = of
                .bridge
                .transfer(folder, self.computer, &entry.transfer_id);
            of.make_durable(&path)?;
            of.publish(of.notice(&entry, now), now)?;
            recent.add(BRIDGE_NAME, asker(&entry));
            *is_given = true;
            fsutil::step_done("send.notice");
        }
        entry.noticed = true;
        of.write_in(folder, &entry)?;
        fsutil::step_done("send.noticed");
        Ok(true)
    }
}
