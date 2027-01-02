//! The sender (`docs/BRIDGE.md`, section 7): it owns the entries that `cq`
//! puts into the outbox. The thread that dials a computer asks it for the next
//! request and gives it the receipt. Once a second `look` finds what is ready,
//! has expired or needs a notice.
//!
//! A change to an entry happens under the lock of its computer, after the
//! entry was read again there, because `cq` changes entries too. The clock is
//! read there too, because the lock can take long. No lock is held while the
//! network waits.

mod notice;
#[cfg(test)]
mod tests;

use std::any::Any;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Instant;

use cq::bridge::locks::{self, Lock};
use cq::bridge::outgoing::{Content, Entry, State};
use cq::bridge::receipt::{Code, Outcome, Receipt};
use cq::bridge::values::{ComputerName, Digest, Time, TransferId};
use cq::bridge::{self, Bridge, Folder, ReadError};
use cq::fsutil::{self, DurableMoveError, MoveError};
use cq::message::MsgType;
use cq::root::Root;
use cq::timefmt::Timestamp;
use cq::{pause, send, timefmt};

use crate::log::LogFile;
use crate::net::session::End;
use crate::net::{Caller, Queue, Request};
use crate::receive::{Receiver, Stop, check_caller, failed, read, unreadable, word};
use crate::rules::{Rules, Session};
use crate::wire::{Frame, Message, Original, Query};

const DAY: i64 = 24 * 60 * 60;
/// A finished entry is kept this long, in seconds.
const KEEP: i64 = 14 * DAY;
/// Added to the `retry_after` of a receipt, in seconds. The receiver counts
/// an attempt that comes too early, and its clock is not this one.
const MARGIN: i64 = 2;
/// The longest wait that a receipt can ask for.
const MAX_LATER: i64 = 60 * 60 + MARGIN;
/// Between two queries about one entry, and for how long after its last
/// attempt.
const QUERY_EVERY: i64 = 60 * 60;
const QUERY_FOR: i64 = 30 * DAY;

/// Has the entries for the network part, and answers the requests with the
/// receiver.
pub struct Sender {
    receiver: Arc<Receiver>,
    root: Root,
    bridge: Bridge,
    log: LogFile,
    talks: Mutex<BTreeMap<ComputerName, Talk>>,
    /// Entries that no frame can carry.
    stuck: Mutex<BTreeSet<TransferId>>,
    /// Only for `look`, which takes it before every other lock.
    seen: Mutex<Seen>,
    /// Another one in the tests.
    new_id: fn(&str, Timestamp) -> String,
}

/// What is known of the exchange with one computer.
#[derive(Default)]
struct Talk {
    /// The last request. Only the thread of the connection uses it.
    asked: Option<Asked>,
    /// Until then no message may go there, because of a `later`. The outer
    /// `None` is for a bridge that has not looked into its files yet.
    later: Option<Option<Time>>,
}

/// What the receipt is compared with.
struct Asked {
    transfer_id: TransferId,
    original: Original,
    /// `None` when the session is no longer in force: then nobody knows the
    /// name that the message was sent to.
    digest: Option<Digest>,
}

/// What `look` keeps for the next time.
#[derive(Default)]
struct Seen {
    /// Every entry that was ready once.
    entries: BTreeSet<TransferId>,
    /// The entries in `sent/` that need nothing any more.
    done: BTreeSet<TransferId>,
    /// The problems of the last time. Each has one line in the log.
    problems: BTreeSet<String>,
    notices: BTreeMap<TransferId, notice::Wait>,
}

/// What `look` has found for one computer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ready {
    pub computer: ComputerName,
    /// An entry was not ready before.
    pub is_new: bool,
}

/// A panic of one thread leaves nothing half done in what these locks keep.
fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn is_overdue(entry: &Entry, now: Timestamp) -> bool {
    Time::from(now) > entry.expires_at
}

/// The second `at` is still to come. One that is over `most` seconds ahead
/// comes from a clock that was set back, and counts for nothing.
fn is_ahead(at: i64, most: i64, now: Timestamp) -> bool {
    let now = now.as_second();
    now < at && at <= now.saturating_add(most)
}

fn must_wait(until: Option<Time>, most: i64, now: Timestamp) -> bool {
    until.is_some_and(|at| is_ahead(at.get().as_second(), most, now))
}

fn in_seconds(now: Timestamp, seconds: i64) -> Time {
    let at = Timestamp::from_second(now.as_second() + seconds);
    at.unwrap_or(Timestamp::MAX).into()
}

fn original(entry: &Entry) -> Original {
    match &entry.content {
        Content::Message { message, .. } => Original::Message(message.kind),
        Content::Control { control } => Original::Control(control.command),
    }
}

/// The session that the entry was made for, when it is in force.
fn session<'a>(entry: &Entry, rules: &'a Rules) -> Option<&'a Session> {
    let Content::Message { message, .. } = &entry.content else {
        return None;
    };
    rules.sessions.get(&message.to).filter(|s| {
        s.computer == entry.computer && s.registration.as_ref() == Some(&entry.registration)
    })
}

/// The registration of the entry's computer is in force.
fn has_computer(entry: &Entry, rules: &Rules) -> bool {
    let computer = rules.computers.get(&entry.computer);
    let registration = computer.and_then(|c| c.registration.as_ref());
    registration == Some(&entry.registration.computer())
}

/// Why the rules in force do not let a message go.
fn barred(entry: &Entry, rules: &Rules) -> Option<Code> {
    let Content::Message { message, .. } = &entry.content else {
        // Slice 13 sends control commands, and has their rules.
        return (!has_computer(entry, rules)).then_some(Code::Removed);
    };
    if session(entry, rules).is_none() {
        return Some(Code::Removed);
    }
    let mut allow = rules.allow.iter();
    let is_allowed = allow
        .any(|r| r.from == message.from && r.to == message.to && r.types.contains(&message.kind));
    // Slice 12 sends results, which need no message rule.
    (!is_allowed && message.kind != MsgType::Result).then_some(Code::NoRule)
}

/// What the request is about.
fn transfer_id(request: &Frame) -> Option<&TransferId> {
    match request {
        Frame::Message(message) => Some(&message.transfer_id),
        Frame::Query(query) => Some(&query.transfer_id),
        _ => None,
    }
}

/// This slice can send it. The other side would refuse the rest for good, so
/// that waits.
fn is_sent_yet(entry: &Entry) -> bool {
    matches!(
        original(entry),
        Original::Message(MsgType::Task | MsgType::Info)
    )
}

/// The entry as the message that is sent.
fn message(entry: &Entry, rules: &Rules) -> Option<Result<Message, String>> {
    let Content::Message {
        message,
        reply_to_transfer,
        ..
    } = &entry.content
    else {
        return None;
    };
    let to = &session(entry, rules)?.remote_name;
    let message = Message::new(
        entry.transfer_id.clone(),
        message,
        to,
        reply_to_transfer.clone(),
        entry.queued_at,
    );
    Some(message.map_err(|e| e.to_string()))
}

/// The entries that can be sent now, in their order: the messages, then those
/// whose last attempt had no answer, then those to ask about. So an entry that
/// never gets an answer holds up no other. Without `may_send` only those.
fn ready<'a>(
    entries: &'a [Entry],
    rules: &Rules,
    may_send: bool,
    now: Timestamp,
) -> Vec<&'a Entry> {
    let can_send = |e: &&Entry| {
        may_send
            && matches!(e.state, State::Waiting | State::Tried)
            && is_sent_yet(e)
            && !is_overdue(e, now)
            && barred(e, rules).is_none()
    };
    let can_ask = |e: &&Entry| {
        let last = e.last_try.map_or(0, |t| t.get().as_second());
        e.state == State::Unclear
            && has_computer(e, rules)
            && !must_wait(e.next_try, QUERY_EVERY, now)
            && now.as_second() - last <= QUERY_FOR
    };
    let mut all: Vec<_> = entries
        .iter()
        .filter(|e| can_send(e) || can_ask(e))
        .collect();
    all.sort_by_key(|e| {
        let (place, last_try) = match e.state {
            State::Waiting => (0, None),
            State::Tried => (1, e.last_try),
            _ => (2, None),
        };
        (place, last_try, e.queued_at, &e.transfer_id)
    });
    all
}

/// What the time and the rules make of an entry. `None` when it stays as it
/// is. Without `rules` nothing is in force, and nobody can say which entries
/// will be allowed.
fn changed(entry: &Entry, rules: Option<&Rules>, now: Timestamp) -> Option<Entry> {
    match entry.state {
        // Its code stays: it says why the entry had to wait.
        State::Waiting if is_overdue(entry, now) => {
            Some(with_state(entry, State::Expired, entry.code, now))
        }
        State::Tried if is_overdue(entry, now) => {
            Some(with_state(entry, State::Unclear, None, now))
        }
        State::Waiting => {
            let barred = barred(entry, rules?);
            let is_barred = matches!(entry.code, Some(Code::NoRule | Code::Removed));
            let code = if barred.is_some() || is_barred {
                barred
            } else {
                entry.code
            };
            (code != entry.code).then(|| Entry {
                code,
                ..entry.clone()
            })
        }
        _ => None,
    }
}

/// The entry in another state, or with another code. A new state that the
/// session must know of has no notice yet.
fn with_state(entry: &Entry, state: State, code: Option<Code>, now: Timestamp) -> Entry {
    let is_new = state != entry.state;
    // The other messages wait for it too, also after a restart.
    let is_later = entry.state == State::Waiting && state == State::Expired;
    Entry {
        state,
        code,
        next_try: entry.next_try.filter(|_| is_later),
        finished_at: state.is_final().then(|| now.into()),
        noticed: entry.noticed && !(is_new && notice::is_due_for(state)),
        ..entry.clone()
    }
}

/// What a receipt makes of an entry that is not final (section 7.2). `None`
/// when it changes nothing.
fn answered(
    entry: &Entry,
    receipt: &Receipt,
    digest: Option<&Digest>,
    now: Timestamp,
) -> Option<Entry> {
    let is_other = matches!((&receipt.digest, digest), (Some(a), Some(b)) if a != b);
    let (state, code) = match receipt.outcome {
        // The other side has something else under this ID.
        _ if is_other => (State::Unclear, Some(Code::IdReused)),
        Outcome::Stored => (State::Stored, None),
        Outcome::Applied => (State::Applied, receipt.code),
        Outcome::Held => (State::Held, receipt.code),
        Outcome::Refused => (State::Refused, receipt.code),
        // It expired on the way, so it is never sent again.
        Outcome::Later if entry.state == State::Unclear => return None,
        Outcome::Later => (State::Waiting, receipt.code),
        Outcome::Unclear => (State::Unclear, receipt.code),
        Outcome::Unknown if entry.state == State::Unclear => (State::Expired, None),
        Outcome::Unknown => return None,
    };
    let mut entry = with_state(entry, state, code, now);
    entry.next_try = match (state, receipt.retry_after) {
        (State::Waiting, Some(wait)) => Some(in_seconds(now, i64::from(wait) + MARGIN)),
        (State::Unclear, _) => Some(in_seconds(now, QUERY_EVERY)),
        _ => None,
    };
    entry.receipt = Some(receipt.clone());
    Some(entry)
}

/// The line for a new state. The names were checked when `cq` made the entry.
fn line(entry: &Entry) -> String {
    let computer = &entry.computer;
    let about = match &entry.content {
        Content::Message { message, .. } => format!(
            "out message {} computer={computer} from={} to={} type={}",
            word(entry.state),
            message.from,
            message.to,
            message.kind.as_str()
        ),
        Content::Control { control } => format!(
            "out control {} computer={computer} from={} target={} command={}",
            word(entry.state),
            control.from,
            control.target,
            word(control.command)
        ),
    };
    let mut line = format!("{about} transfer={}", entry.transfer_id);
    if entry.state == State::Stored
        && let Some(id) = entry.receipt.as_ref().and_then(|r| r.local_id.as_ref())
    {
        line += &format!(" local={id}");
    }
    if let Some(code) = entry.code {
        line += &format!(" code={}", word(code));
    }
    line
}

impl Sender {
    pub fn new(receiver: Arc<Receiver>, root: &Root, log: LogFile) -> Self {
        Self {
            receiver,
            root: root.clone(),
            bridge: Bridge::of(root),
            log,
            talks: Mutex::default(),
            stuck: Mutex::default(),
            seen: Mutex::default(),
            new_id: send::new_id,
        }
    }

    fn folder(&self, folder: Folder, computer: &ComputerName) -> PathBuf {
        self.bridge.folder(folder).join(computer.as_str())
    }

    /// Nobody can tell whose files are behind a link, so then there is no
    /// step.
    fn check_folders(&self, computer: &ComputerName) -> Result<(), Stop> {
        self.bridge.check_not_redirected([
            self.bridge.folder(Folder::Tmp),
            self.folder(Folder::Outbox, computer),
            self.folder(Folder::Sent, computer),
        ])?;
        Ok(())
    }

    /// The transfer IDs in `outbox/` or `sent/`. A file with another name is
    /// not one of the bridge.
    fn ids(&self, folder: Folder, computer: &ComputerName) -> Result<BTreeSet<TransferId>, Stop> {
        let dir = self.folder(folder, computer);
        let stems = fsutil::try_json_stems(&dir, |_| true).map_err(failed("list", &dir))?;
        Ok(stems.into_iter().flat_map(TransferId::try_from).collect())
    }

    /// The entries in `outbox/` that are not in `sent` too, and why others
    /// cannot be read.
    fn entries(
        &self,
        computer: &ComputerName,
        sent: &BTreeSet<TransferId>,
    ) -> Result<(Vec<Entry>, Vec<String>), Stop> {
        let (mut entries, mut problems) = (Vec::new(), Vec::new());
        for id in self.ids(Folder::Outbox, computer)?.difference(sent) {
            let path = self.bridge.transfer(Folder::Outbox, computer, id);
            match bridge::read(&path) {
                Ok(entry) => entries.push(entry),
                Err(ReadError::Missing) => {}
                Err(e) => {
                    if let Stop::Failed(why) = unreadable(&path, e) {
                        problems.push(why);
                    }
                }
            }
        }
        Ok((entries, problems))
    }

    /// No message may go to this computer now: a limit or a pause there
    /// counts for all of them, whatever became of the one that heard of it.
    fn is_later(&self, computer: &ComputerName, now: Timestamp) -> Result<bool, Stop> {
        let known = locked(&self.talks).get(computer).and_then(|t| t.later);
        let until = match known {
            Some(until) => until,
            None => {
                let found = self.find_later(computer, now)?;
                let mut talks = locked(&self.talks);
                let talk = talks.entry(computer.clone()).or_default();
                *talk.later.get_or_insert(found)
            }
        };
        Ok(must_wait(until, MAX_LATER, now))
    }

    /// The time that the last bridge has left in an entry that waits, or that
    /// expired meanwhile.
    fn find_later(&self, computer: &ComputerName, now: Timestamp) -> Result<Option<Time>, Stop> {
        let mut found = None;
        for folder in [Folder::Outbox, Folder::Sent] {
            for id in self.ids(folder, computer)? {
                let path = self.bridge.transfer(folder, computer, &id);
                // The time was written less than `MAX_LATER` before it.
                let age = fs::metadata(&path).and_then(|m| m.modified());
                let age = age.ok().and_then(|at| at.elapsed().ok());
                if age.is_some_and(|age| age.as_secs() > MAX_LATER.unsigned_abs()) {
                    continue;
                }
                // `look` says what cannot be read.
                let Ok(entry) = bridge::read::<Entry>(&path) else {
                    continue;
                };
                // That of another state is for a query.
                if matches!(entry.state, State::Waiting | State::Expired)
                    && must_wait(entry.next_try, MAX_LATER, now)
                {
                    found = found.max(entry.next_try);
                }
            }
        }
        Ok(found)
    }

    /// Steps 1 to 3 of section 7.3, or the query. What the frame needs on the
    /// disk is there when this returns, and both locks are free.
    fn take_next(
        &self,
        to: &Caller,
        check_live: &dyn Fn() -> Result<(), End>,
        clock: &dyn Fn() -> Timestamp,
    ) -> Result<Option<Frame>, Stop> {
        let (_rules_lock, rules) = self.receiver.rules()?;
        check_caller(&rules, to, |peer| peer.may_be_at(to.address))?;
        let computer = &to.computer;
        let _lock = locks::computer(&self.bridge, computer)?;
        check_live()?;
        let now = clock();
        self.check_folders(computer)?;
        let sent = self.ids(Folder::Sent, computer)?;
        // `look` says what cannot be read. It does not hold up the others.
        let (entries, _) = self.entries(computer, &sent)?;
        let may_send = !pause::is_paused(&self.root) && !self.is_later(computer, now)?;
        for entry in ready(&entries, &rules, may_send, now) {
            if locked(&self.stuck).contains(&entry.transfer_id) {
                continue;
            }
            let message = message(entry, &rules);
            let (frame, entry) = if entry.state == State::Unclear {
                let query = Query {
                    transfer_id: entry.transfer_id.clone(),
                    kind: original(entry).kind(),
                    queued_at: entry.queued_at,
                };
                // Before the query, so that a restart asks no sooner.
                let asked = Entry {
                    next_try: Some(in_seconds(now, QUERY_EVERY)),
                    ..entry.clone()
                };
                (Ok(Frame::Query(query)), asked)
            } else {
                let message = message
                    .clone()
                    .expect("only a message with a session is ready");
                let tried = Entry {
                    tries: entry.tries.saturating_add(1),
                    last_try: Some(now.into()),
                    ..with_state(entry, State::Tried, None, now)
                };
                (message.map(Frame::Message), tried)
            };
            // First, because an entry that says `tried` may have arrived.
            let encoded = frame.and_then(|frame| match frame.encode() {
                Ok(_) => Ok(frame),
                Err(e) => Err(e.to_string()),
            });
            let frame = match encoded {
                Ok(frame) => frame,
                Err(why) => {
                    let id = &entry.transfer_id;
                    self.log.problem(
                        &format!("out message failed computer={computer} transfer={id}"),
                        &why,
                    );
                    locked(&self.stuck).insert(id.clone());
                    continue;
                }
            };
            self.write(&entry)?;
            fsutil::step_done(match frame {
                Frame::Query(_) => "send.asking",
                _ => "send.tried",
            });
            let asked = Asked {
                transfer_id: entry.transfer_id.clone(),
                original: original(&entry),
                digest: message.and_then(Result::ok).map(|m| m.digest()),
            };
            let mut talks = locked(&self.talks);
            talks.entry(computer.clone()).or_default().asked = Some(asked);
            return Ok(Some(frame));
        }
        Ok(None)
    }

    /// Steps 5 and 6 of section 7.3.
    fn take_answer(
        &self,
        computer: &ComputerName,
        request: &Frame,
        receipt: &Receipt,
        clock: &dyn Fn() -> Timestamp,
        lines: &mut Vec<String>,
    ) -> Result<(), Stop> {
        let asked = locked(&self.talks)
            .get_mut(computer)
            .and_then(|t| t.asked.take())
            .filter(|a| transfer_id(request) == Some(&a.transfer_id));
        let asked = asked.ok_or_else(|| Stop::Failed("nothing was asked".to_owned()))?;
        let fits = match request {
            Frame::Message(message) => message.check_answer(receipt),
            Frame::Query(query) => query.check_answer(asked.original, receipt),
            _ => return Err(Stop::Failed("the request has no receipt".to_owned())),
        };
        fits.map_err(End::Broken)?;
        let id = &receipt.transfer_id;
        let _lock = locks::computer(&self.bridge, computer)?;
        let now = clock();
        // Also when the entry is gone or final by now.
        if let Some(wait) = receipt.retry_after {
            let until = in_seconds(now, i64::from(wait) + MARGIN);
            let mut talks = locked(&self.talks);
            talks.entry(computer.clone()).or_default().later = Some(Some(until));
        }
        self.check_folders(computer)?;
        let path = self.bridge.transfer(Folder::Outbox, computer, id);
        let entry = read::<Entry>(&path)?.filter(|e| !e.state.is_final());
        let Some(entry) = entry else {
            // The first final state wins.
            lines.push(format!(
                "out receipt late computer={computer} transfer={id} outcome={}",
                word(receipt.outcome)
            ));
            return Ok(());
        };
        let Some(new) = answered(&entry, receipt, asked.digest.as_ref(), now) else {
            return Ok(());
        };
        self.write(&new)?;
        fsutil::step_done("send.answered");
        if new.state != entry.state && new.state != State::Waiting {
            lines.push(line(&new));
        }
        if new.state.is_final() {
            self.move_to_sent(&new)?;
        }
        Ok(())
    }

    fn write_in(&self, folder: Folder, entry: &Entry) -> Result<(), Stop> {
        let path = self
            .bridge
            .transfer(folder, &entry.computer, &entry.transfer_id);
        let result = self.bridge.write(&path, entry);
        result.map_err(failed("write", &path))
    }

    fn write(&self, entry: &Entry) -> Result<(), Stop> {
        self.write_in(Folder::Outbox, entry)
    }

    /// Step 6, for an entry whose final state is on the disk.
    fn move_to_sent(&self, entry: &Entry) -> Result<(), Stop> {
        let path = |folder| {
            self.bridge
                .transfer(folder, &entry.computer, &entry.transfer_id)
        };
        let (from, to) = (path(Folder::Outbox), path(Folder::Sent));
        let dir = self.folder(Folder::Sent, &entry.computer);
        fsutil::durable_dir(&dir).map_err(failed("make durable", &dir))?;
        match fsutil::move_durable(&from, &to) {
            Ok(()) => {}
            // `look` deletes the one that is left.
            Err(DurableMoveError::NotMoved(MoveError::Exists)) => {}
            Err(e) => {
                let (from, to) = (from.display(), to.display());
                return Err(Stop::Failed(format!("move {from} to {to}: {e}")));
            }
        }
        fsutil::step_done("send.moved");
        Ok(())
    }

    /// A file was found, and something will rely on it.
    fn make_durable(&self, path: &Path) -> Result<(), Stop> {
        fsutil::rewrite_durable(path, &self.bridge.folder(Folder::Tmp))
            .map(drop)
            .map_err(failed("make durable", path))
    }

    /// Do what the time and the rules in force ask for, and say which
    /// computers have something to send. What fails is logged, and tried again
    /// at the next look.
    pub fn look(&self, rules: Option<&Rules>, clock: &dyn Fn() -> Timestamp) -> Vec<Ready> {
        let mut seen = locked(&self.seen);
        let mut names = BTreeSet::new();
        let (mut all, mut problems) = (Vec::new(), BTreeSet::new());
        for folder in [Folder::Outbox, Folder::Sent] {
            let dir = self.bridge.folder(folder);
            match fsutil::try_folders(&dir) {
                Ok(found) => names.extend(found.into_iter().flat_map(ComputerName::try_from)),
                Err(e) => {
                    let why = format!("list {}: {e}", dir.display());
                    if !seen.problems.contains(&why) {
                        self.log.problem("outbox failed", &why);
                    }
                    problems.insert(why);
                }
            }
        }
        let mut there = BTreeSet::new();
        for computer in names {
            let mut look = Look {
                of: self,
                computer: &computer,
                rules,
                clock,
                now: clock(),
                seen: &mut seen,
                there: &mut there,
                problems: Vec::new(),
                lines: Vec::new(),
            };
            let result = look.look();
            let (lines, mut found) = (look.lines, look.problems);
            lines.iter().for_each(|line| self.log.line(line));
            match result {
                Ok(ready) => all.extend(ready),
                Err(Stop::Failed(why)) => found.push(why),
                Err(Stop::End(_)) => {}
            }
            for why in found {
                if !seen.problems.contains(&why) && !problems.contains(&why) {
                    let event = format!("outbox failed computer={computer}");
                    self.log.problem(&event, &why);
                }
                problems.insert(why);
            }
        }
        let waiting = seen.notices.values().filter_map(|w| w.problem.clone());
        problems.extend(waiting);
        seen.problems = problems;
        // What is gone needs no memory. A folder that could not be listed is
        // looked at anew.
        seen.entries.retain(|id| there.contains(id));
        seen.done.retain(|id| there.contains(id));
        seen.notices.retain(|id, _| there.contains(id));
        locked(&self.stuck).retain(|id| there.contains(id));
        all
    }

    /// Delete the entries that finished long ago, and give their number. One
    /// whose notice is still to come stays.
    pub fn delete_old(&self, now: Timestamp) -> usize {
        let mut count = 0;
        let names = fsutil::folders(&self.bridge.folder(Folder::Sent));
        for computer in names.into_iter().flat_map(ComputerName::try_from) {
            if let Err(Stop::Failed(why)) = self.delete_old_of(&computer, now, &mut count) {
                let event = format!("sent entries not deleted computer={computer}");
                self.log.problem(&event, &why);
            }
        }
        count
    }

    fn delete_old_of(
        &self,
        computer: &ComputerName,
        now: Timestamp,
        count: &mut usize,
    ) -> Result<(), Stop> {
        self.check_folders(computer)?;
        let is_old = |entry: &Entry| {
            let finished = entry.finished_at.map(|t| t.get().as_second());
            finished.is_some_and(|at| now.as_second() - at > KEEP) && !notice::is_due(entry)
        };
        for id in self.ids(Folder::Sent, computer)? {
            let path = self.bridge.transfer(Folder::Sent, computer, &id);
            // One that cannot be read stays, for the owner.
            if !bridge::read(&path).is_ok_and(|e| is_old(&e)) {
                continue;
            }
            let _lock = locks::computer(&self.bridge, computer)?;
            if !read(&path)?.is_some_and(|e| is_old(&e)) {
                continue;
            }
            match fs::remove_file(&path) {
                Ok(()) => *count += 1,
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(e) => return Err(failed("remove", &path)(e)),
            }
        }
        Ok(())
    }

    /// The log line for a step that failed, and how the connection ends.
    fn end(&self, stop: Stop, computer: &ComputerName, request: Option<&Frame>) -> End {
        match stop {
            Stop::End(end) => end,
            Stop::Failed(why) => {
                let mut event = format!("out request failed computer={computer}");
                if let Some(id) = request.and_then(transfer_id) {
                    event += &format!(" transfer={id}");
                }
                self.log.problem(&event, &why);
                End::Failed
            }
        }
    }
}

impl Queue for Sender {
    fn lock(&self, computer: &ComputerName, until: Instant) -> Result<Box<dyn Any>, End> {
        self.receiver.lock(computer, until)
    }

    fn answer(&self, request: &Request) -> Result<Receipt, End> {
        self.receiver.answer(request)
    }

    fn next(
        &self,
        to: &Caller,
        check_live: &dyn Fn() -> Result<(), End>,
    ) -> Result<Option<Frame>, End> {
        let result = self.take_next(to, check_live, &timefmt::now);
        result.map_err(|stop| self.end(stop, &to.computer, None))
    }

    fn take_receipt(&self, to: &Caller, request: &Frame, receipt: &Receipt) -> Result<(), End> {
        let mut lines = Vec::new();
        let computer = &to.computer;
        let result = self.take_answer(computer, request, receipt, &timefmt::now, &mut lines);
        lines.iter().for_each(|line| self.log.line(line));
        result.map_err(|stop| self.end(stop, computer, Some(request)))
    }
}

/// One look at the entries of one computer.
struct Look<'a> {
    of: &'a Sender,
    computer: &'a ComputerName,
    rules: Option<&'a Rules>,
    clock: &'a dyn Fn() -> Timestamp,
    /// As of the last lock.
    now: Timestamp,
    seen: &'a mut Seen,
    /// Every entry that was found, of all computers.
    there: &'a mut BTreeSet<TransferId>,
    problems: Vec<String>,
    lines: Vec<String>,
}

impl Look<'_> {
    fn look(&mut self) -> Result<Option<Ready>, Stop> {
        self.of.check_folders(self.computer)?;
        let sent = self.of.ids(Folder::Sent, self.computer)?;
        self.there.extend(sent.iter().cloned());
        let waiting = self.of.ids(Folder::Outbox, self.computer)?;
        self.there.extend(waiting.iter().cloned());
        let (entries, problems) = self.of.entries(self.computer, &sent)?;
        self.problems.extend(problems);
        let needs_step = |e: &Entry| {
            e.state.is_final()
                || changed(e, self.rules, self.now).is_some()
                || (notice::is_due(e) && self.is_time_for_notice(e))
        };
        let mut is_changed = false;
        // Without the lock this finds only that there may be something.
        if !waiting.is_disjoint(&sent) || entries.iter().any(needs_step) {
            let _lock = self.lock()?;
            for id in &waiting {
                let result = self.step(id);
                self.note(result);
            }
            is_changed = true;
        }
        self.look_at_sent()?;
        let entries = if is_changed {
            let sent = self.of.ids(Folder::Sent, self.computer)?;
            self.of.entries(self.computer, &sent)?.0
        } else {
            entries
        };
        self.ready(&entries)
    }

    /// The lock of the computer, and the time when it was there.
    fn lock(&mut self) -> Result<Lock, Stop> {
        let lock = locks::computer(&self.of.bridge, self.computer)?;
        self.now = (self.clock)();
        Ok(lock)
    }

    /// One entry that fails does not hold up the others.
    fn note(&mut self, result: Result<(), Stop>) {
        if let Err(Stop::Failed(why)) = result {
            self.problems.push(why);
        }
    }

    fn ready(&mut self, entries: &[Entry]) -> Result<Option<Ready>, Stop> {
        let Some(rules) = self.rules else {
            return Ok(None);
        };
        let of = self.of;
        let may_send = !pause::is_paused(&of.root) && !of.is_later(self.computer, self.now)?;
        let (mut is_ready, mut is_new) = (false, false);
        let stuck = locked(&of.stuck);
        for entry in ready(entries, rules, may_send, self.now) {
            if !stuck.contains(&entry.transfer_id) {
                is_ready = true;
                is_new |= self.seen.entries.insert(entry.transfer_id.clone());
            }
        }
        Ok(is_ready.then(|| Ready {
            computer: self.computer.clone(),
            is_new,
        }))
    }

    /// What one entry in `outbox/` needs, with the lock of the computer held.
    fn step(&mut self, id: &TransferId) -> Result<(), Stop> {
        let bridge = &self.of.bridge;
        let path = bridge.transfer(Folder::Outbox, self.computer, id);
        let sent = bridge.transfer(Folder::Sent, self.computer, id);
        if read::<Entry>(&sent)?.is_some() {
            // The first final state wins, and it must stay when this one goes.
            self.of.make_durable(&sent)?;
            fsutil::remove_durable(&path, &bridge.folder(Folder::Tmp))
                .map_err(failed("remove", &path))?;
            fsutil::step_done("send.removed");
            return Ok(());
        }
        // `entries` has said why one cannot be read.
        let Ok(mut entry) = bridge::read::<Entry>(&path) else {
            return Ok(());
        };
        if let Some(new) = changed(&entry, self.rules, self.now) {
            self.of.write(&new)?;
            fsutil::step_done("send.changed");
            if new.state != entry.state {
                self.lines.push(line(&new));
            }
            entry = new;
        } else if entry.state.is_final() {
            self.of.make_durable(&path)?;
        }
        if entry.state.is_final() {
            // Its notice comes from there.
            return self.of.move_to_sent(&entry);
        }
        self.give_notice(Folder::Outbox, entry)
    }

    /// Only the notices: nothing else changes there.
    fn look_at_sent(&mut self) -> Result<(), Stop> {
        for id in self.of.ids(Folder::Sent, self.computer)? {
            if self.seen.done.contains(&id) {
                continue;
            }
            let path = self.of.bridge.transfer(Folder::Sent, self.computer, &id);
            let entry = match read::<Entry>(&path) {
                Ok(Some(entry)) => entry,
                Ok(None) => continue,
                Err(stop) => {
                    self.note(Err(stop));
                    continue;
                }
            };
            self.there.insert(id.clone());
            if !notice::is_due(&entry) {
                self.seen.done.insert(id);
                continue;
            }
            if !self.is_time_for_notice(&entry) {
                continue;
            }
            let _lock = self.lock()?;
            let result = match read::<Entry>(&path) {
                Ok(Some(entry)) => self.give_notice(Folder::Sent, entry),
                Ok(None) => Ok(()),
                Err(stop) => Err(stop),
            };
            self.note(result);
        }
        Ok(())
    }
}
