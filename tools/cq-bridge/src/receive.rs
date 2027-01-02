//! The receiver (`docs/BRIDGE.md`, section 8): it answers the requests of the
//! other computers. A message is put in the queue of this computer once, and
//! its receipt record tells every later attempt so.
//!
//! Everything here happens under the rules lock and the lock of the sending
//! computer, and nothing waits for the network. A step that may have changed
//! something and then fails has no answer: the sender asks again, and the
//! recovery finds out how far it came.

mod limits;
mod recovery;
mod results;
#[cfg(test)]
mod tests;

use std::any::Any;
use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::Instant;

use cq::bridge::incoming::{Content, Finished, Prepared, Received, Remote, Replay, Target};
use cq::bridge::locks::{self, Lock};
use cq::bridge::names::make_local;
use cq::bridge::receipt::{Code, Outcome, Receipt};
use cq::bridge::values::{ComputerName, Digest, Registration, Time, TransferId};
use cq::bridge::{self, Bridge, Folder, ReadError};
use cq::error::CqError;
use cq::fsutil::{DurableMoveError, MoveError};
use cq::message::MsgType;
use cq::root::{Root, message_file};
use cq::send::{self, Outgoing};
use cq::timefmt::Timestamp;
use cq::{fsutil, pause, platform, timefmt};
use serde::Serialize;

use crate::files::Files;
use crate::folders::rules_lock;
use crate::log::LogFile;
use crate::net::access::{Access, Peer};
use crate::net::session::End;
use crate::net::{Caller, Queue, Request};
use crate::rules::{Rules, Session};
use crate::update::{Unsaved, remember};
use crate::wire::{CloseReason, Frame, Message, MessageValues, QueryKind};
use limits::{Asked, Counters};
use recovery::Open;
use results::Place;

const DAY: i64 = 24 * 60 * 60;
/// Below this, the disk takes no message.
const MIN_FREE: u64 = 100 * 1024 * 1024;
/// When to try again, in seconds: after a pause, and after something that
/// takes longer to change.
const AFTER_PAUSE: u32 = 60;
const AFTER_FULL: u32 = 300;
/// For a full store of held results, which only the owner empties. Each
/// attempt counts for the limit of the computer, and many results can wait.
/// It is the most that a receipt can say.
const AFTER_HELD: u32 = 3600;
/// Of one computer.
const MAX_HELD: usize = 100;
/// How many message IDs are tried, when one is taken.
pub const MAX_IDS: usize = 20;

/// Answers the requests. Each connection calls it from its own thread.
pub struct Receiver {
    settings: PathBuf,
    root: Root,
    bridge: Bridge,
    log: LogFile,
    /// What was removed from the rules and is not saved yet. It is shared
    /// with the loop that saves it. Who needs the rules lock too takes that
    /// first.
    unsaved: Mutex<Option<Unsaved>>,
    /// An entry for these computers went to `sent/`, and `look` of the sender
    /// has not listed it yet.
    moved: Mutex<BTreeSet<ComputerName>>,
    /// The results that the recovery could not finish a moment ago. It is
    /// only used under the lock of the computer.
    open: Mutex<BTreeMap<ComputerName, Vec<Open>>>,
    /// Others in the tests.
    free_space: fn(&Path) -> io::Result<u64>,
    new_id: fn(&str, Timestamp) -> String,
}

/// Why there is no answer.
#[derive(Debug)]
pub enum Stop {
    /// The connection has to end for this reason.
    End(End),
    /// This computer could not finish it. The text is for the log.
    Failed(String),
}

impl From<End> for Stop {
    fn from(end: End) -> Self {
        Stop::End(end)
    }
}

impl From<CqError> for Stop {
    fn from(e: CqError) -> Self {
        Stop::Failed(e.message)
    }
}

/// `what` could not be done with the file at `path`.
pub fn failed(what: &str, path: &Path) -> impl FnOnce(io::Error) -> Stop {
    let text = format!("{what} {}", path.display());
    move |e| Stop::Failed(format!("{text}: {e}"))
}

/// Without the content of the file, because it goes into the log.
pub fn unreadable(path: &Path, e: ReadError) -> Stop {
    let path = path.display();
    Stop::Failed(match e {
        ReadError::Missing => format!("{path} is gone"),
        ReadError::Failed(e) => format!("read {path}: {e}"),
        ReadError::Damaged(_) => format!("{path} is damaged"),
    })
}

/// The record at `path`, or `None` when there is none.
pub fn read<T: bridge::Record>(path: &Path) -> Result<Option<T>, Stop> {
    match bridge::read(path) {
        Ok(record) => Ok(Some(record)),
        Err(ReadError::Missing) => Ok(None),
        Err(e) => Err(unreadable(path, e)),
    }
}

/// As the JSON files write it.
pub fn word(value: impl Serialize) -> String {
    match serde_json::to_value(value) {
        Ok(serde_json::Value::String(s)) => s,
        _ => "-".to_owned(),
    }
}

impl Receiver {
    pub fn new(settings: &Path, root: &Root, log: LogFile) -> Self {
        Self {
            settings: settings.to_owned(),
            root: root.clone(),
            bridge: Bridge::of(root),
            log,
            unsaved: Mutex::new(None),
            moved: Mutex::default(),
            open: Mutex::default(),
            free_space: platform::free_space,
            new_id: send::new_id,
        }
    }

    /// A panic of one thread leaves nothing half done here.
    pub fn unsaved(&self) -> MutexGuard<'_, Option<Unsaved>> {
        self.unsaved.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn moved(&self) -> MutexGuard<'_, BTreeSet<ComputerName>> {
        self.moved.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn open(&self) -> MutexGuard<'_, BTreeMap<ComputerName, Vec<Open>>> {
        self.open.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// An entry for `computer` went to `sent/`.
    pub fn say_moved(&self, computer: &ComputerName) {
        self.moved().insert(computer.clone());
    }

    /// One did since the last call.
    pub fn take_moved(&self, computer: &ComputerName) -> bool {
        self.moved().remove(computer)
    }

    /// The rules in force, and the lock that keeps them (R15). A removal that
    /// is not saved yet counts.
    pub fn rules(&self) -> Result<(Lock, Rules), Stop> {
        let lock = rules_lock(&self.settings)?;
        let mut files = Files::read(&self.settings);
        remember(&mut files, &mut self.unsaved());
        // The loop logs why.
        let rules = files.usable(&self.root).ok().and(files.overlap);
        let rules = rules.ok_or(End::Ours(CloseReason::Rules))?;
        Ok((lock, rules))
    }

    /// The steps of section 8.1. What `lines` gets is for the log, after the
    /// locks are free again.
    pub fn take(
        &self,
        request: &Request,
        clock: &dyn Fn() -> Timestamp,
        lines: &mut Vec<String>,
    ) -> Result<Receipt, Stop> {
        let (_rules_lock, rules) = self.rules()?;
        let caller = request.caller;
        check_caller(&rules, caller, |peer| peer.may_come_from(caller.address))?;
        let computer = &caller.computer;
        let _lock = locks::computer(&self.bridge, computer)?;
        (request.check_live)()?;
        let mut step = Step::new(self, computer, &rules, clock(), lines)?;
        step.answer(request.frame, request.bytes)
    }

    /// Finish what an earlier bridge has left, for every computer. The caller
    /// holds the rules lock, `rules` are in force, and nothing listens or
    /// dials yet. What fails is logged, and tried again when that computer
    /// sends something.
    pub fn recover_all(&self, rules: &Rules) {
        let mut names = Vec::new();
        for folder in [Folder::Prepared, Folder::Staging] {
            let path = self.bridge.folder(folder);
            match fsutil::try_folders(&path) {
                Ok(found) => names.extend(found),
                Err(e) => {
                    let why = format!("list {}: {e}", path.display());
                    self.log.problem("recovery failed", &why);
                }
            }
        }
        names.sort();
        names.dedup();
        // Another name is not a folder of the bridge.
        for computer in names.into_iter().flat_map(ComputerName::try_from) {
            let mut lines = Vec::new();
            let result = locks::computer(&self.bridge, &computer)
                .map_err(Stop::from)
                .and_then(|_lock| {
                    Step::new(self, &computer, rules, timefmt::now(), &mut lines)?.recover()
                });
            self.write(&lines);
            let event = format!("recovery failed computer={computer}");
            match result {
                Ok(open) => open.iter().for_each(|o| self.log.problem(&event, &o.why)),
                Err(Stop::Failed(why)) => self.log.problem(&event, &why),
                Err(Stop::End(_)) => {}
            }
        }
    }

    fn write(&self, lines: &[String]) {
        lines.iter().for_each(|line| self.log.line(line));
    }
}

impl Queue for Receiver {
    fn lock(&self, computer: &ComputerName, until: Instant) -> Result<Box<dyn Any>, End> {
        match locks::computer_until(&self.bridge, computer, until) {
            Ok(Some(lock)) => Ok(Box::new(lock)),
            Ok(None) => Err(End::Ours(CloseReason::Slow)),
            Err(e) => {
                let event = format!("in connect failed computer={computer}");
                self.log.problem(&event, &e.message);
                Err(End::Failed)
            }
        }
    }

    fn answer(&self, request: &Request) -> Result<Receipt, End> {
        let mut lines = Vec::new();
        let result = self.take(request, &timefmt::now, &mut lines);
        self.write(&lines);
        result.map_err(|stop| match stop {
            Stop::End(end) => end,
            Stop::Failed(why) => {
                let computer = &request.caller.computer;
                let kind = request.frame.kind().name();
                let event = format!("in {kind} failed computer={computer}");
                let event = match transfer(request.frame) {
                    Some(id) => format!("{event} transfer={id}"),
                    None => event,
                };
                self.log.problem(&event, &why);
                End::Failed
            }
        })
    }
}

/// The inbox of `name`, on the disk.
pub fn make_inbox(root: &Root, name: &str) -> Result<(), Stop> {
    make_local(root, "recipient", name)?;
    let inbox = root.inbox(name);
    fsutil::durable_dir(&inbox).map_err(failed("make durable", &inbox))
}

fn transfer(frame: &Frame) -> Option<&TransferId> {
    match frame {
        Frame::Message(m) => Some(&m.transfer_id),
        Frame::Control(c) => Some(&c.transfer_id),
        Frame::Query(q) => Some(&q.transfer_id),
        _ => None,
    }
}

/// The computer of a connection is in force, and `is_listed` says that its
/// address is. The network part has looked already, at the rules that it had
/// then.
pub fn check_caller(
    rules: &Rules,
    caller: &Caller,
    is_listed: impl Fn(&Peer) -> bool,
) -> Result<(), End> {
    let access = Access::of(rules);
    let peer = access
        .computer(&caller.fingerprint)
        .filter(|(name, _)| **name == caller.computer)
        .ok_or(End::Ours(CloseReason::Removed))?
        .1;
    if is_listed(peer) {
        Ok(())
    } else {
        Err(End::Ours(CloseReason::Address))
    }
}

/// One step for one computer, with both locks held.
struct Step<'a> {
    of: &'a Receiver,
    bridge: &'a Bridge,
    computer: &'a ComputerName,
    rules: &'a Rules,
    now: Timestamp,
    lines: &'a mut Vec<String>,
    /// The frame is over a limit. Its line would be one of many, and that of
    /// the limit says enough.
    is_quiet: bool,
}

/// What to look up.
struct Transfer<'a> {
    id: &'a TransferId,
    kind: QueryKind,
    /// A query has none.
    digest: Option<Digest>,
    queued_at: Time,
}

/// Who sends a message that the rules allow.
struct Sender<'a> {
    alias: &'a str,
    registration: &'a Registration,
}

/// Why a message is not stored, and the receipt says so.
struct No {
    code: Code,
    /// With the outcome `later`.
    retry_after: Option<u32>,
}

impl From<Code> for No {
    fn from(code: Code) -> Self {
        Self {
            code,
            retry_after: None,
        }
    }
}

impl No {
    fn later(code: Code, retry_after: u32) -> Self {
        Self {
            retry_after: Some(retry_after),
            ..code.into()
        }
    }
}

fn is_over_a_day_ahead(time: Time, now: Timestamp) -> bool {
    time.get().as_second() - now.as_second() > DAY
}

impl<'a> Step<'a> {
    /// Nobody can tell whose files are behind a link, so then there is no
    /// step.
    fn new(
        of: &'a Receiver,
        computer: &'a ComputerName,
        rules: &'a Rules,
        now: Timestamp,
        lines: &'a mut Vec<String>,
    ) -> Result<Self, Stop> {
        let bridge = &of.bridge;
        let folder = |f| bridge.folder(f);
        bridge.check_not_redirected([
            folder(Folder::Tmp),
            folder(Folder::Receipts),
            folder(Folder::Limits),
            folder(Folder::Staging).join(computer.as_str()),
            folder(Folder::Prepared).join(computer.as_str()),
            folder(Folder::Held).join(computer.as_str()),
            folder(Folder::Outbox).join(computer.as_str()),
            folder(Folder::Sent).join(computer.as_str()),
        ])?;
        Ok(Self {
            of,
            bridge,
            computer,
            rules,
            now,
            lines,
            is_quiet: false,
        })
    }

    fn answer(&mut self, frame: &Frame, bytes: usize) -> Result<Receipt, Stop> {
        let (asked, transfer) = match frame {
            Frame::Message(m) => (
                Asked::Message,
                Transfer {
                    id: &m.transfer_id,
                    kind: QueryKind::Message,
                    digest: Some(m.digest()),
                    queued_at: m.queued_at,
                },
            ),
            Frame::Control(c) => (
                Asked::Control,
                Transfer {
                    id: &c.transfer_id,
                    kind: QueryKind::Control,
                    digest: Some(c.digest()),
                    queued_at: c.queued_at,
                },
            ),
            Frame::Query(q) => (
                Asked::Query,
                Transfer {
                    id: &q.transfer_id,
                    kind: q.kind,
                    digest: None,
                    queued_at: q.queued_at,
                },
            ),
            _ => return Err(End::Ours(CloseReason::BadOrder).into()),
        };
        let later = self.count(asked, bytes)?;
        self.is_quiet = later.is_some();
        // Another result could answer the same task, so it has to wait too.
        let is_result = matches!(frame, Frame::Message(m) if m.kind == MsgType::Result);
        let open = self.recover()?;
        if let Some(open) = open.into_iter().find(|o| is_result || o.id == *transfer.id) {
            return Err(Stop::Failed(open.why));
        }
        if let Some(receipt) = self.look_up(&transfer)? {
            // That of a record had its line when the record was written.
            let is_new = matches!(receipt.code, Some(Code::IdReused | Code::Pruned));
            if is_new && asked != Asked::Query {
                self.say_unclear(&transfer, &receipt);
            }
            return Ok(receipt);
        }
        match frame {
            Frame::Message(message) => self.take_message(message, &transfer, later),
            Frame::Control(control) => {
                // Nothing carries out a command yet, so no rule allows one.
                let code = control.check_values().err().unwrap_or(Code::NoRule);
                self.say(format!(
                    "in control refused computer={} command={} transfer={} code={}",
                    self.computer,
                    word(control.command),
                    transfer.id,
                    word(code)
                ));
                Ok(no(transfer.id, &code.into()))
            }
            _ => Ok(receipt(transfer.id, Outcome::Unknown, None)),
        }
    }

    /// Step 1. With `later`, the limit is reached. Too many queries end the
    /// connection, because no answer to one would be true.
    fn count(&mut self, asked: Asked, bytes: usize) -> Result<Option<No>, Stop> {
        let name = format!("{}.json", self.computer);
        let path = self.bridge.folder(Folder::Limits).join(name);
        let mut counters = match bridge::read::<Counters>(&path) {
            Ok(counters) => counters,
            Err(ReadError::Missing) => Counters::default(),
            // Nothing but this frame writes it again.
            Err(ReadError::Damaged(_)) => {
                let computer = self.computer;
                self.lines.push(format!(
                    "limits damaged computer={computer}, they start anew"
                ));
                Counters::default()
            }
            Err(e) => return Err(unreadable(&path, e)),
        };
        let computer = &self.rules.computers[self.computer];
        let per_hour = computer.limits.messages_per_hour;
        let is_first = counters.add(asked, bytes, per_hour, self.now);
        self.bridge
            .write(&path, &counters)
            .map_err(failed("write", &path))?;
        if is_first {
            let computer = self.computer;
            self.lines.push(format!(
                "limit reached computer={computer} kind={}",
                word(asked)
            ));
        }
        if !counters.is_over(asked, per_hour) {
            return Ok(None);
        }
        if asked == Asked::Query {
            return Err(End::Ours(CloseReason::Limit).into());
        }
        let wait = counters.wait(asked, bytes, per_hour, self.now);
        Ok(Some(No::later(Code::Limit, wait)))
    }

    /// Step 3: the answer to an earlier attempt, or why there may have been
    /// one.
    fn look_up(&self, transfer: &Transfer) -> Result<Option<Receipt>, Stop> {
        let all = self.bridge.folder(Folder::Prepared);
        let others = fsutil::try_folders(&all).map_err(failed("list", &all))?;
        for other in others.into_iter().flat_map(ComputerName::try_from) {
            let path = self.bridge.transfer(Folder::Prepared, &other, transfer.id);
            // That of this computer is gone after the recovery.
            let is_there = path.try_exists().map_err(failed("look for", &path))?;
            if is_there {
                return Ok(Some(no(transfer.id, &Code::IdReused.into())));
            }
        }
        let path = self.bridge.receipt(transfer.id);
        // The record first, because pruning removes it after the other write.
        if let Some(record) = read::<Finished>(&path)? {
            if !self.is_same(transfer, &record.transfer)? {
                return Ok(Some(no(transfer.id, &Code::IdReused.into())));
            }
            self.make_durable(&path)?;
            return Ok(Some(receipt_of(&record)));
        }
        // For `cq remote`, an ID of this computer stands for what it sent.
        for folder in [Folder::Outbox, Folder::Sent] {
            let path = self.bridge.transfer(folder, self.computer, transfer.id);
            let is_there = path.try_exists().map_err(failed("look for", &path))?;
            if is_there {
                return Ok(Some(no(transfer.id, &Code::IdReused.into())));
            }
        }
        fsutil::step("receive.no_record");
        let replay = read::<Replay>(&self.bridge.replay())?;
        let is_pruned = replay.is_some_and(|r| transfer.queued_at <= r.time);
        Ok(is_pruned.then(|| no(transfer.id, &Code::Pruned.into())))
    }

    /// The record is about the same transfer. That it is not the one of
    /// another computer shows its registration, also when the computer has
    /// another name now.
    fn is_same(&self, asked: &Transfer, record: &Prepared) -> Result<bool, Stop> {
        let kind = match record.content {
            Content::Message { .. } => QueryKind::Message,
            Content::Control { .. } => QueryKind::Control,
        };
        let is_same_content = asked.digest.as_ref().is_none_or(|d| *d == record.digest);
        Ok(record.registration.computer() == *self.registration()?
            && kind == asked.kind
            && is_same_content)
    }

    /// Of the computer.
    fn registration(&self) -> Result<&Registration, Stop> {
        let computer = &self.rules.computers[self.computer];
        let none = || Stop::Failed("the accepted copy has no registration for it".to_owned());
        computer.registration.as_ref().ok_or_else(none)
    }

    /// A file in `bridge/` was found, and something will rely on it.
    fn make_durable(&self, path: &Path) -> Result<(), Stop> {
        fsutil::rewrite_durable(path, &self.bridge.folder(Folder::Tmp))
            .map(drop)
            .map_err(failed("make durable", path))
    }

    /// Steps 4 to 10.
    fn take_message(
        &mut self,
        message: &Message,
        transfer: &Transfer,
        later: Option<No>,
    ) -> Result<Receipt, Stop> {
        let values = match message.check_values() {
            Ok(values) => values,
            Err(code) => {
                // Not the names: one of them can be what is wrong.
                let about = format!("type={} transfer={}", message.kind.as_str(), transfer.id);
                return Ok(self.refuse(transfer.id, &code.into(), &about));
            }
        };
        let session = self.session(values.from);
        let from = match session {
            Some((alias, _)) => format!("from={alias}"),
            None => format!("from=? name={}", values.from),
        };
        let about = format!(
            "{from} to={} type={} transfer={}",
            values.to,
            message.kind.as_str(),
            transfer.id
        );
        let allowed = self.check(message, &values, session);
        let allowed = allowed.and_then(|sender| match later {
            Some(no) => Err(no),
            None => Ok(sender),
        });
        let sender = match allowed {
            Ok(sender) => sender,
            Err(no) => return Ok(self.refuse(transfer.id, &no, &about)),
        };
        let place = match &message.reply_to {
            Some(task) => self.place(task, values.to, &sender)?,
            None => Place::default(),
        };
        if let Some(no) = self.cannot_now(sender.alias, values.to, &place)? {
            return Ok(self.refuse(transfer.id, &no, &about));
        }
        let record = self.store(message, &values, transfer, &sender, place)?;
        self.say_finished(&record, "");
        Ok(receipt_of(&record))
    }

    /// The registered session `name` of this computer, with its alias.
    fn session(&self, name: &str) -> Option<(&'a str, &'a Session)> {
        let mut sessions = self.rules.sessions.iter();
        let session = sessions.find(|(_, s)| s.computer == *self.computer && s.remote_name == name);
        session.map(|(alias, session)| (&**alias, session))
    }

    /// The rules allow a message of this type.
    fn allows(&self, from: &str, to: &str, kind: MsgType) -> bool {
        let mut rules = self.rules.allow.iter();
        rules.any(|r| r.from == from && r.to == to && r.types.contains(&kind))
    }

    /// Step 4, but for the values and the task of a result.
    fn check(
        &self,
        message: &Message,
        values: &MessageValues,
        session: Option<(&'a str, &'a Session)>,
    ) -> Result<Sender<'a>, No> {
        let (alias, session) = session.ok_or(Code::NoRule)?;
        let registration = session.registration.as_ref().ok_or(Code::NoRule)?;
        if !self.allows(alias, values.to, message.kind) {
            return Err(Code::NoRule.into());
        }
        if is_over_a_day_ahead(message.queued_at, self.now) {
            return Err(Code::Time.into());
        }
        Ok(Sender {
            alias,
            registration,
        })
    }

    /// Step 5, but for the limit of the computer.
    fn cannot_now(&self, alias: &str, to: &str, place: &Place) -> Result<Option<No>, Stop> {
        if pause::is_paused(&self.of.root) {
            return Ok(Some(No::later(Code::Paused, AFTER_PAUSE)));
        }
        if send::check_limits(&self.of.root, alias, to, self.now).is_err() {
            return Ok(Some(No::later(Code::Limit, AFTER_FULL)));
        }
        let path = self.of.root.path();
        let free = (self.of.free_space)(path).map_err(failed("get the free space of", path))?;
        let wait = if free < MIN_FREE {
            Some(AFTER_FULL)
        } else if place.held.is_some() && self.held()? >= MAX_HELD {
            Some(AFTER_HELD)
        } else {
            None
        };
        Ok(wait.map(|wait| No::later(Code::StorageFull, wait)))
    }

    /// How many results of the computer are held.
    fn held(&self) -> Result<usize, Stop> {
        let dir = self.held_dir();
        let held = fsutil::try_json_stems(&dir, |_| true).map_err(failed("list", &dir))?;
        Ok(held.len())
    }

    /// Steps 6 to 10.
    fn store(
        &mut self,
        message: &Message,
        values: &MessageValues,
        transfer: &Transfer,
        sender: &Sender,
        place: Place,
    ) -> Result<Finished, Stop> {
        let target = match place.held {
            Some(_) => Target::Held,
            None => Target::Inbox,
        };
        // Before anything is written, because without it no attempt can end.
        self.make_target(target, values.to)?;
        let outgoing = Outgoing {
            from: sender.alias.to_owned(),
            to: values.to.to_owned(),
            kind: message.kind,
            subject: values.subject.to_owned(),
            body: values.body.to_owned(),
            reply_to: place.reply_to,
            parent: None,
            status: message.status,
        };
        let mut local = send::prepare(outgoing, values.hops, self.now);
        // `prepare` takes those of the session that started this bridge, and
        // it did not send the message.
        local.from_session_id = None;
        local.from_host_session_id = None;
        let local_id = local.id.clone();
        let received = Received {
            message: local,
            remote: Remote {
                computer: self.computer.clone(),
                registration: sender.registration.clone(),
                transfer_id: transfer.id.clone(),
                from: values.from.to_owned(),
                original_id: message.original_id.clone(),
                created: message.created,
            },
        };
        let record = Prepared {
            transfer_id: transfer.id.clone(),
            registration: sender.registration.clone(),
            digest: message.digest(),
            queued_at: message.queued_at,
            from: values.from.to_owned(),
            content: Content::Message {
                kind: message.kind,
                to: values.to.to_owned(),
                target,
                local_id,
                reply_to_transfer: message.reply_to.clone(),
                held_code: place.held,
            },
        };
        self.stage(&received)?;
        fsutil::step_done("receive.staged");
        self.prepare(&record)?;
        fsutil::step_done("receive.prepared");
        let record = self.publish(record, received)?;
        self.note(&record, false)?;
        let (outcome, code) = published(&record);
        self.finish(record, outcome, code)
    }

    fn held_dir(&self) -> PathBuf {
        self.bridge
            .folder(Folder::Held)
            .join(self.computer.as_str())
    }

    /// The folder that a message for `to` goes to, on the disk.
    fn make_target(&self, target: Target, to: &str) -> Result<(), Stop> {
        if target == Target::Inbox {
            return make_inbox(&self.of.root, to);
        }
        let dir = self.held_dir();
        fsutil::durable_dir(&dir).map_err(failed("make durable", &dir))
    }

    fn staged(&self, id: &TransferId) -> PathBuf {
        self.bridge.transfer(Folder::Staging, self.computer, id)
    }

    fn prepared(&self, id: &TransferId) -> PathBuf {
        self.bridge.transfer(Folder::Prepared, self.computer, id)
    }

    fn stage(&self, received: &Received) -> Result<(), Stop> {
        let path = self.staged(&received.remote.transfer_id);
        let result = self.bridge.write(&path, received);
        result.map_err(failed("write", &path))
    }

    fn prepare(&self, record: &Prepared) -> Result<(), Stop> {
        let path = self.prepared(&record.transfer_id);
        let result = self.bridge.write(&path, record);
        result.map_err(failed("write", &path))
    }

    /// Step 8: the staging file becomes the message. Gives the record with
    /// the ID that the message has in the end.
    fn publish(&self, mut record: Prepared, mut received: Received) -> Result<Prepared, Stop> {
        let staged = self.staged(&record.transfer_id);
        let is_held = is_held(&record);
        for _ in 0..MAX_IDS {
            let message = &received.message;
            let path = if is_held {
                self.bridge
                    .transfer(Folder::Held, self.computer, &record.transfer_id)
            } else {
                message_file(&self.of.root.inbox(&message.to), &message.id)
            };
            match fsutil::move_durable(&staged, &path) {
                Ok(()) => {
                    fsutil::step_done("receive.moved");
                    return Ok(record);
                }
                // Another ID gives a held file no other name.
                Err(DurableMoveError::NotMoved(MoveError::Exists)) if !is_held => {}
                Err(e) => {
                    let (from, to) = (staged.display(), path.display());
                    return Err(Stop::Failed(format!("move {from} to {to}: {e}")));
                }
            }
            received.message.id = (self.of.new_id)(&message.from, self.now);
            self.stage(&received)?;
            fsutil::step_done("receive.restaged");
            set_local_id(&mut record, &received.message.id);
            self.prepare(&record)?;
            fsutil::step_done("receive.reprepared");
        }
        Err(Stop::Failed(format!("{MAX_IDS} message IDs are taken")))
    }

    /// Step 10.
    fn finish(
        &self,
        transfer: Prepared,
        outcome: Outcome,
        code: Option<Code>,
    ) -> Result<Finished, Stop> {
        let record = Finished {
            transfer,
            outcome,
            code,
            stored_at: self.now.into(),
        };
        let id = &record.transfer.transfer_id;
        let path = self.bridge.receipt(id);
        let result = self.bridge.write(&path, &record);
        result.map_err(failed("write", &path))?;
        fsutil::step_done("receive.finished");
        self.clear(id)?;
        Ok(record)
    }

    /// Nothing needs the staging file and the prepared record any more.
    fn clear(&self, id: &TransferId) -> Result<(), Stop> {
        self.remove(&self.staged(id))?;
        fsutil::step_done("receive.unstaged");
        self.remove(&self.prepared(id))?;
        fsutil::step_done("receive.cleared");
        Ok(())
    }

    fn remove(&self, path: &Path) -> Result<(), Stop> {
        let tmp = self.bridge.folder(Folder::Tmp);
        fsutil::remove_durable(path, &tmp).map_err(failed("remove", path))
    }

    /// The answer `no`, with its line in the log.
    fn refuse(&mut self, id: &TransferId, no: &No, about: &str) -> Receipt {
        let receipt = self::no(id, no);
        self.say(format!(
            "in message {} computer={} {about} code={}",
            word(receipt.outcome),
            self.computer,
            word(no.code)
        ));
        receipt
    }

    /// The line of an answer.
    fn say(&mut self, line: String) {
        if !self.is_quiet {
            self.lines.push(line);
        }
    }

    /// The names of this attempt are not checked, so the line has none.
    fn say_unclear(&mut self, transfer: &Transfer, receipt: &Receipt) {
        self.say(format!(
            "in {} unclear computer={} transfer={} code={}",
            word(transfer.kind),
            self.computer,
            transfer.id,
            word(receipt.code)
        ));
    }

    /// `after` is for the end of the line.
    fn say_finished(&mut self, record: &Finished, after: &str) {
        let transfer = &record.transfer;
        let (kind, about, local) = match &transfer.content {
            Content::Message {
                kind, to, local_id, ..
            } => {
                // It starts with the alias that the message has.
                let alias = cq::names::id_parts(local_id).map_or("?", |(_, from)| from);
                let about = format!("from={alias} to={to} type={}", kind.as_str());
                (
                    word(QueryKind::Message),
                    about,
                    format!(" local={local_id}"),
                )
            }
            Content::Control { command, .. } => {
                let about = format!("command={}", word(command));
                (word(QueryKind::Control), about, String::new())
            }
        };
        let code = record.code.map(|c| format!(" code={}", word(c)));
        self.lines.push(format!(
            "in {kind} {} computer={} {about} transfer={}{local}{}{after}",
            word(record.outcome),
            self.computer,
            transfer.transfer_id,
            code.unwrap_or_default()
        ));
    }
}

fn is_held(record: &Prepared) -> bool {
    matches!(&record.content, Content::Message { target, .. } if *target == Target::Held)
}

/// The outcome for a message that was published, and its code.
fn published(record: &Prepared) -> (Outcome, Option<Code>) {
    match &record.content {
        Content::Message {
            held_code: Some(code),
            ..
        } => (Outcome::Held, Some(*code)),
        _ => (Outcome::Stored, None),
    }
}

fn set_local_id(record: &mut Prepared, id: &str) {
    if let Content::Message { local_id, .. } = &mut record.content {
        id.clone_into(local_id);
    }
}

fn receipt(id: &TransferId, outcome: Outcome, code: Option<Code>) -> Receipt {
    Receipt {
        transfer_id: id.clone(),
        outcome,
        code,
        digest: None,
        local_id: None,
        stored_at: None,
        retry_after: None,
    }
}

/// The answer without a record.
fn no(id: &TransferId, no: &No) -> Receipt {
    let outcome = no.code.outcome().expect("a code of a receipt");
    Receipt {
        retry_after: no.retry_after,
        ..receipt(id, outcome, Some(no.code))
    }
}

/// The answer that `record` has for every attempt.
fn receipt_of(record: &Finished) -> Receipt {
    let transfer = &record.transfer;
    let is_done = matches!(
        record.outcome,
        Outcome::Stored | Outcome::Applied | Outcome::Held
    );
    let local_id = match &transfer.content {
        Content::Message { local_id, .. } if record.outcome == Outcome::Stored => {
            Some(local_id.clone())
        }
        _ => None,
    };
    Receipt {
        digest: is_done.then(|| transfer.digest.clone()),
        local_id,
        stored_at: is_done.then_some(record.stored_at),
        ..receipt(&transfer.transfer_id, record.outcome, record.code)
    }
}
