//! The local half of a message or control command to a remote computer: its
//! entry in `bridge/outbox/<computer>/`, which `cq-bridge` sends later.
//! `cq send`, `cq done` and `cq remote ask` make it here (docs/BRIDGE.md,
//! 10.2, 10.3 and 11.1). None of them needs a network or a running bridge.
//!
//! ```text
//! Route          the target and its registration, from the first look
//! Outbox::open   the computer lock, and the target again
//! check_*        what the outbox must allow
//! stage          the entry in bridge/tmp/
//! Staged::queue  the move into the outbox
//! ```

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use jiff::Timestamp;

use crate::bridge::aliases::{AliasList, Computer, MessageRule, State as InForce};
use crate::bridge::locks::{self, Lock};
use crate::bridge::names::Aliases;
use crate::bridge::outgoing::{Content, Entry, State};
use crate::bridge::values::{ComputerName, Registration, Time, TransferId};
use crate::bridge::{self, Bridge, Folder, ReadError, Record};
use crate::error::{CqError, Result};
use crate::fsutil::{self, DurableMoveError, MoveError};
use crate::message::{Message, MsgType, line_text};
use crate::remote::{shown_state, word};
use crate::root::{Root, message_file};
use crate::timefmt;

/// The most bytes in the entries of one outbox.
pub const MAX_OUTBOX_BYTES: u64 = 8 * 1024 * 1024;
/// How long a result may wait. The work is done, so its answer may be late.
const RESULT_LIFE: Duration = Duration::from_secs(7 * 24 * 3600);
/// How long a control command may wait. An old one would surprise the owner.
pub const CONTROL_LIFE: Duration = Duration::from_secs(10 * 60);
/// How far ahead of the clock `queued_at` of a control command may be. That is
/// far less than the hour that the receiver allows.
const MAX_AHEAD: Duration = CONTROL_LIFE;
/// How far ahead of the clock the receiver allows `queued_at`.
const RECEIVER_AHEAD: Duration = Duration::from_secs(3600);

/// The target of an entry. The registration is the one of the first look at
/// the alias list, and the entry gets it, never one from a later look.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Route {
    /// An alias, or the name of the computer.
    pub target: String,
    pub computer: ComputerName,
    pub registration: Registration,
}

impl Route {
    /// To the session behind `alias`. Refused unless it is active.
    pub fn to_session(list: &AliasList, alias: &str) -> Result<Self> {
        let found = list.aliases.get(alias);
        let on = found.map(|a| (a.state, &a.computer, a.registration.as_ref()));
        Self::active(alias, on)
    }

    /// To the computer `name` itself. Refused unless it is active.
    pub fn to_computer(list: &AliasList, name: &str) -> Result<Self> {
        let found = list.computers.iter().find(|(c, _)| c.as_str() == name);
        let on = found.map(|(c, found)| (found.state, c, found.registration.as_ref()));
        Self::active(name, on)
    }

    fn active(
        target: &str,
        found: Option<(InForce, &ComputerName, Option<&Registration>)>,
    ) -> Result<Self> {
        match found {
            Some((InForce::Active, computer, Some(registration))) => Ok(Self {
                target: target.to_owned(),
                computer: computer.clone(),
                registration: registration.clone(),
            }),
            Some((InForce::Prepared, ..)) => Err(CqError::refused(format!(
                "{target} waits for the owner to run cq-bridge accept"
            ))),
            _ => Err(CqError::refused(format!(
                "{target} is not registered any more, nothing was sent"
            ))),
        }
    }

    /// `list` still has this target, with this registration.
    fn is_in(&self, list: &AliasList) -> bool {
        let now = if self.registration.is_session() {
            Self::to_session(list, &self.target)
        } else {
            Self::to_computer(list, &self.target)
        };
        now.is_ok_and(|now| now == *self)
    }
}

/// Refuse (exit 5) a message that no rule in force allows.
pub fn check_rule(list: &AliasList, from: &str, to: &str, kind: MsgType) -> Result<()> {
    let allowed = |r: &MessageRule| r.from == from && r.to == to && r.types.contains(&kind);
    if list.outgoing.iter().any(allowed) {
        return Ok(());
    }
    let kind = kind.as_str();
    Err(CqError::refused(format!(
        "no rule lets {from} send a {kind} to {to}, nothing was sent. \
         To prepare one: cq-bridge allow {from} to {to} --types {kind}. The owner then runs cq-bridge accept"
    )))
}

/// What ends the wait for a file that cannot be read, was written at `written`
/// and can be a control command that can still go. `None` when its time says
/// that the command is over, or is so far ahead that the receiver would refuse
/// it.
fn way_out(written: io::Result<SystemTime>, now: Time) -> Option<&'static str> {
    let Ok(written) = written else {
        return Some(
            "If that does not help, this does not end by itself, because the time of the file cannot be read either: \
             give your own user access to the file, or look at what it holds and move it out of bridge/",
        );
    };
    // A time that no `Time` can have is far from now.
    let written = Time::from(Timestamp::try_from(written).ok()?).get();
    let can_go = written + CONTROL_LIFE >= now.get() && written <= now.get() + RECEIVER_AHEAD;
    can_go.then_some(
        "If that does not help, the file holds up others for 10 minutes after it was written, \
         and for up to 1 hour and 10 minutes when the clock was set back",
    )
}

/// The content of an entry for `message`: with no session IDs, because they
/// mean nothing on another computer, and with the hops of the only two links
/// that a remote message can have. `task` is the transfer that a result
/// answers.
pub fn content(message: Message, task: Option<TransferId>) -> Content {
    Content::Message {
        message: Box::new(Message {
            hops: u32::from(message.kind == MsgType::Result),
            from_session_id: None,
            from_host_session_id: None,
            ..message
        }),
        reply_to_transfer: task,
        result: None,
    }
}

/// The outbox of one computer, with its lock. Until this is dropped, no
/// other program makes, changes or moves an entry for that computer.
#[derive(Debug)]
pub struct Outbox {
    bridge: Bridge,
    route: Route,
    list: AliasList,
    lock: Lock,
}

impl Outbox {
    /// Take the lock, and look at the target again. Refused (exit 5) when it
    /// is not the one of `route` any more.
    pub fn open(root: &Root, route: Route) -> Result<Self> {
        let bridge = Bridge::of(root);
        let own = [Folder::Outbox, Folder::Sent]
            .map(|folder| bridge.folder(folder).join(route.computer.as_str()));
        let shared = [Folder::Tmp, Folder::Locks].map(|folder| bridge.folder(folder));
        bridge.check_not_redirected(own.into_iter().chain(shared))?;
        bridge.make_durable(&[Folder::Locks, Folder::Outbox, Folder::Sent])?;
        let lock = locks::computer(&bridge, &route.computer)?;
        let aliases = Aliases::of(root);
        aliases.usable(root)?;
        match aliases {
            Aliases::List(list) if route.is_in(&list) => Ok(Self {
                bridge,
                route,
                list,
                lock,
            }),
            _ => Err(CqError::refused(format!(
                "{} changed in the meantime, nothing was sent",
                route.target
            ))),
        }
    }

    /// The alias list, read under the lock.
    pub fn list(&self) -> &AliasList {
        &self.list
    }

    fn computer(&self) -> &Computer {
        // `open` found the target in the list, which has its computer.
        &self.list.computers[&self.route.computer]
    }

    /// A new entry for `content`, which waits from `now` on.
    pub fn entry(&self, content: Content, now: Timestamp) -> Result<Entry> {
        let life = match &content {
            Content::Message { message, .. } if message.kind == MsgType::Result => RESULT_LIFE,
            Content::Message { .. } => {
                Duration::from_secs(u64::from(self.computer().expire_hours) * 3600)
            }
            Content::Control { .. } => CONTROL_LIFE,
        };
        Ok(Entry {
            transfer_id: TransferId::new()?,
            computer: self.route.computer.clone(),
            registration: self.route.registration.clone(),
            content,
            state: State::Waiting,
            queued_at: now.into(),
            expires_at: (now + life).into(),
            tries: 0,
            last_try: None,
            next_try: None,
            code: None,
            finished_at: None,
            receipt: None,
            noticed: false,
        })
    }

    /// The `queued_at` of a control command that is asked for at `now`: later
    /// than that of every other one that can still go, because the bridge
    /// sends them in this order. Times have whole seconds, and the clock can
    /// have been set back. Refused (exit 5) when that is too far ahead. A file
    /// that cannot be read, and can be such a command, is an error (exit 70):
    /// nobody knows its time.
    pub fn control_time(&self, now: Timestamp) -> Result<Time> {
        let now = Time::from(now);
        let dir = self.bridge.folder(Folder::Outbox);
        let dir = dir.join(self.route.computer.as_str());
        let stems = fsutil::try_json_stems(&dir, |_| true)
            .map_err(|e| CqError::io(format!("read {}", dir.display()), e))?;
        let mut times = Vec::new();
        for path in stems.iter().map(|stem| message_file(&dir, stem)) {
            match bridge::read::<Entry>(&path) {
                Ok(entry) => {
                    let can_go = matches!(entry.content, Content::Control { .. })
                        && matches!(entry.state, State::Waiting | State::Tried);
                    times.extend(can_go.then_some(entry.queued_at));
                }
                Err(ReadError::Failed(e)) => {
                    let written = fs::metadata(&path).and_then(|m| m.modified());
                    let Some(way_out) = way_out(written, now) else {
                        continue;
                    };
                    return Err(CqError::io(
                        format!(
                            "nothing was queued: {} cannot be read, and it can be a control command that goes first. \
                             Run the same command again. {way_out}",
                            path.display()
                        ),
                        e,
                    ));
                }
                Err(_) => {}
            }
        }
        let Some(newest) = times.into_iter().max().filter(|newest| *newest >= now) else {
            return Ok(now);
        };
        let next = newest.get() + Duration::from_secs(1);
        if next > now.get() + MAX_AHEAD {
            return Err(CqError::refused(format!(
                "a control command that was asked for before, and is not finished, has the time {}, which is too far ahead: \
                 the clock of this computer was set back. Nothing was sent, because the two could arrive in the wrong order. \
                 Ask again when that one is finished: cq remote show {}",
                String::from(newest),
                self.route.computer
            )));
        }
        Ok(next.into())
    }

    fn path(&self, entry: &Entry) -> PathBuf {
        self.bridge
            .transfer(Folder::Outbox, &entry.computer, &entry.transfer_id)
    }

    /// Write `entry`, which is at `path` in the outbox, durably as `expired`
    /// when it still waits although its time is over, and move it to `sent/`,
    /// as the bridge would. False when it stays as it is. Under this lock,
    /// `waiting` proves that nothing of it is on its way. A `tried` entry
    /// proves no such thing, whatever the time.
    fn expire(&self, path: &Path, entry: &Entry) -> Result<bool> {
        let now = timefmt::now().into();
        if entry.state != State::Waiting || shown_state(entry, now) != State::Expired {
            return Ok(false);
        }
        // `next_try` stays: until then no message goes to that computer.
        let expired = Entry {
            state: State::Expired,
            finished_at: Some(now),
            ..entry.clone()
        };
        self.bridge.write(path, &expired).map_err(|e| {
            CqError::io(
                format!(
                    "nothing was queued: an earlier entry has expired, but {} could not be written durably",
                    path.display()
                ),
                e,
            )
        })?;
        fsutil::step_done("outbox.expired");
        let sent = self
            .bridge
            .transfer(Folder::Sent, &entry.computer, &entry.transfer_id);
        // The state is what counts. The bridge moves an entry that stays here.
        if fsutil::durable_dir(&folder(&sent)).is_ok() {
            let _ = fsutil::move_durable(path, &sent);
        }
        Ok(true)
    }

    /// Refuse (exit 5) an entry for which the outbox has no room. An entry
    /// that is finished does not wait any more, so it takes none.
    pub fn check_room(&self, entry: &Entry) -> Result<()> {
        let dir = folder(&self.path(entry));
        let failed = |e| CqError::io(format!("read {}", dir.display()), e);
        let stems = fsutil::try_json_stems(&dir, |_| true).map_err(failed)?;
        let mut waiting = Vec::new();
        for path in stems.iter().map(|stem| message_file(&dir, stem)) {
            let size = fs::metadata(&path).map_err(failed)?.len();
            waiting.push((path, size));
        }
        let most = self.computer().max_waiting as usize;
        let size = bridge::file_bytes(entry).len() as u64;
        let total = |waiting: &[(PathBuf, u64)]| size + waiting.iter().map(|(_, n)| n).sum::<u64>();
        let fits = |waiting: &[_]| waiting.len() < most && total(waiting) <= MAX_OUTBOX_BYTES;
        if fits(&waiting) {
            return Ok(());
        }
        // Only now, because this reads every file. One that cannot be read
        // counts.
        let mut left = Vec::new();
        for (path, size) in waiting {
            let finished = match bridge::read::<Entry>(&path) {
                Ok(entry) => entry.state.is_final() || self.expire(&path, &entry)?,
                Err(_) => false,
            };
            if !finished {
                left.push((path, size));
            }
        }
        if fits(&left) {
            return Ok(());
        }
        let bytes = total(&left);
        Err(CqError::refused(format!(
            "the outbox for {} is full: {} of at most {most} entries wait, and with this one they would have {bytes} of at most {MAX_OUTBOX_BYTES} bytes. \
             Run the same command again later",
            self.route.computer,
            left.len()
        )))
    }

    /// Refuse (exit 5) a second answer to one task. One that is `refused` or
    /// `expired` was not delivered, so another may follow it, once that state
    /// is durable. That goes for one whose time is over while it waits, too.
    /// A file that cannot be read may be an answer (exit 70).
    pub fn check_first_answer(&self, entry: &Entry) -> Result<()> {
        let Content::Message {
            reply_to_transfer: Some(task),
            ..
        } = &entry.content
        else {
            return Ok(());
        };
        for folder in [Folder::Outbox, Folder::Sent] {
            let dir = self.bridge.folder(folder);
            let dir = dir.join(self.route.computer.as_str());
            let stems = fsutil::try_json_stems(&dir, |_| true)
                .map_err(|e| CqError::io(format!("read {}", dir.display()), e))?;
            for path in stems.iter().map(|stem| message_file(&dir, stem)) {
                let Some(earlier) = read_entry(&path)? else {
                    continue;
                };
                if let Content::Message {
                    message,
                    reply_to_transfer: Some(answered),
                    ..
                } = &earlier.content
                    && answered == task
                    && !self.expire(&path, &earlier)?
                {
                    if !matches!(earlier.state, State::Refused | State::Expired) {
                        return Err(CqError::refused(format!(
                            "an answer to this task was queued or sent already: {}, transfer {}, state {}",
                            message.id,
                            earlier.transfer_id,
                            word(shown_state(&earlier, timefmt::now().into()))
                        )));
                    }
                    fsutil::durable_dir(&dir)
                        .and_then(|()| {
                            fsutil::rewrite_durable(&path, &self.bridge.folder(Folder::Tmp))
                        })
                        .map_err(|e| {
                            CqError::io(
                                format!(
                                    "nothing was queued: an earlier answer was not delivered, but {} could not be made durable",
                                    path.display()
                                ),
                                e,
                            )
                        })?;
                }
            }
        }
        Ok(())
    }

    /// Write `entry` to `bridge/tmp/`, so that only a rename is left to do.
    pub fn stage(self, entry: &Entry) -> Result<Staged> {
        let path = self.path(entry);
        entry.check(&path).map_err(|e| {
            CqError::refused(format!(
                "this cannot be sent to {}: {}. Nothing was sent",
                self.route.target,
                line_text(&e, 200)
            ))
        })?;
        let dir = folder(&path);
        fsutil::durable_dir(&dir)
            .map_err(|e| CqError::io(format!("make {} durable", dir.display()), e))?;
        let tmp_dir = self.bridge.folder(Folder::Tmp);
        let name = format!("{}.json", entry.transfer_id);
        let bytes = bridge::bytes_to_write(entry);
        let (tmp, bytes) = bytes
            .and_then(|bytes| Ok((fsutil::write_tmp(&tmp_dir, &name, &bytes)?, bytes)))
            .map_err(|e| CqError::io(format!("write to {}", tmp_dir.display()), e))?;
        Ok(Staged {
            transfer: entry.transfer_id.clone(),
            tmp,
            path,
            bytes,
            _lock: self.lock,
        })
    }
}

/// The entry at `path`, or `None` when it is gone.
fn read_entry(path: &Path) -> Result<Option<Entry>> {
    let problem = match bridge::read(path) {
        Ok(entry) => return Ok(Some(entry)),
        Err(ReadError::Missing) => return Ok(None),
        Err(ReadError::Failed(e)) => e.to_string(),
        Err(ReadError::Damaged(e)) => e,
    };
    Err(CqError::error(format!(
        "{} cannot be read, so nobody can tell whether this task has an answer already: {}. Nothing was queued",
        path.display(),
        line_text(&problem, 200)
    )))
}

fn folder(path: &Path) -> PathBuf {
    path.parent().expect("an entry is in a folder").to_owned()
}

/// An entry in `bridge/tmp/`, with the lock of its computer.
#[derive(Debug)]
pub struct Staged {
    pub transfer: TransferId,
    tmp: PathBuf,
    path: PathBuf,
    bytes: Vec<u8>,
    _lock: Lock,
}

/// Why an entry is not known to be in the outbox.
#[derive(Debug)]
pub struct NotQueued {
    /// It may be there all the same.
    pub unknown: bool,
    pub why: String,
}

impl Staged {
    /// Move the entry into the outbox. After an error, look where it is: when
    /// it is in its place, it counts as queued, and this returns the warning
    /// to print.
    pub fn queue(self) -> std::result::Result<Option<String>, NotQueued> {
        let why = match fsutil::move_durable(&self.tmp, &self.path) {
            Ok(()) => return Ok(None),
            Err(DurableMoveError::NotMoved(MoveError::Gone)) => {
                format!("{} is gone", self.tmp.display())
            }
            Err(DurableMoveError::NotMoved(MoveError::Exists)) => {
                format!("{} exists already", self.path.display())
            }
            Err(
                DurableMoveError::NotMoved(MoveError::Failed(e))
                | DurableMoveError::NotDurable(e)
                | DurableMoveError::Unknown(e),
            ) => format!("move the entry to {}: {e}", self.path.display()),
        };
        match fsutil::read_with_retry(&self.path) {
            Ok(bytes) if bytes == self.bytes => {
                return Ok(Some(format!(
                    "warning: a power cut could undo that, because the entry is not safely on the disk ({why})"
                )));
            }
            Ok(_) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(_) => return Err(NotQueued { unknown: true, why }),
        }
        let unknown = !matches!(self.tmp.try_exists(), Ok(true));
        if !unknown {
            self.discard();
        }
        Err(NotQueued { unknown, why })
    }

    /// The entry will not be queued.
    pub fn discard(self) {
        // The bridge deletes what stays there.
        let _ = fs::remove_file(&self.tmp);
    }
}

/// How to see what became of the messages of `from`, after one was queued.
pub fn queued_note(computer: &ComputerName, from: &str) -> String {
    format!(
        "queued for {computer}, not delivered yet. To follow it: cq list --as {from} --outgoing"
    )
}

/// `(to, from)` of every message to a remote session that was queued after
/// `since`, for the limits of `cq send`. An entry that cannot be read is left
/// out.
pub fn queued_since(root: &Root, since: Timestamp) -> Vec<(String, String)> {
    let bridge = Bridge::of(root);
    let mut out = Vec::new();
    for top in [Folder::Outbox, Folder::Sent] {
        for dir in fsutil::folders(&bridge.folder(top)) {
            let dir = bridge.folder(top).join(dir);
            for path in fsutil::json_stems(&dir, |_| true)
                .iter()
                .map(|stem| message_file(&dir, stem))
                // Written when it was queued, or later.
                .filter(|path| {
                    fsutil::modified(path)
                        .and_then(timefmt::from_system_time)
                        .is_none_or(|t| t > since)
                })
            {
                if let Ok(Entry {
                    content: Content::Message { message, .. },
                    queued_at,
                    ..
                }) = bridge::read(&path)
                    && queued_at.get() > since
                {
                    out.push((message.to, message.from));
                }
            }
        }
    }
    out
}

#[cfg(test)]
pub(crate) mod tests;
