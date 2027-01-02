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
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::slice;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant, SystemTime};

use cq::bridge::locks::{self, Lock};
use cq::bridge::outgoing::{Content, Entry, State};
use cq::bridge::receipt::{Code, Outcome, Receipt};
use cq::bridge::values::{ComputerName, Digest, Time, TransferId};
use cq::bridge::{self, Bridge, Folder, ReadError};
use cq::fsutil::{self, DurableMoveError, MoveError};
use cq::message::MsgType;
use cq::outbox::CONTROL_LIFE;
use cq::root::Root;
use cq::send::{self, Recent};
use cq::timefmt::Timestamp;
use cq::{pause, timefmt};

use crate::log::LogFile;
use crate::net::session::End;
use crate::net::{Caller, Queue, Request};
use crate::receive::{Receiver, Stop, check_caller, failed, read, unreadable, word};
use crate::rules::{Rules, Session};
use crate::wire::{Control, Frame, Message, Original, Query};

const DAY: i64 = 24 * 60 * 60;
/// A finished entry is kept this long, in seconds.
const KEEP: i64 = 14 * DAY;
/// Added to the `retry_after` of a receipt, in seconds. The receiver counts
/// an attempt that comes too early, and its clock is not this one.
const MARGIN: i64 = 2;
/// No control command waits longer than this for another one, in seconds.
const CONTROL_WAIT: i64 = CONTROL_LIFE.as_secs().cast_signed();
/// The longest wait that a receipt can ask for.
const MAX_LATER: i64 = 60 * 60 + MARGIN;
/// A command or a file may be this far ahead of the clock, in seconds. It is
/// the most that the receiver allows for a command.
const MAX_AHEAD: i64 = 60 * 60;
/// Between two queries about one entry, and for how long after its last
/// attempt.
const QUERY_EVERY: i64 = 60 * 60;
const QUERY_FOR: i64 = 30 * DAY;
/// After this many requests to a computer, one is for an entry that was sent
/// before. Without it, new messages that never end would hold up the others.
const TURN_AFTER: u32 = 10;

/// The main thread waits this long for the lock of a computer. A program that
/// hangs with it must not stop the rules and the end of the bridge.
const LOCK_WAIT: Duration = Duration::from_secs(1);
/// `sent/` is listed again after this many seconds, also when its time says
/// that nothing has changed.
const LIST_EVERY: i64 = 60;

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
    later: Later,
    /// What the last bridge has left in the files is in `later` too.
    has_looked: bool,
    /// What goes next, as far as it was ready when the line was made. Of the
    /// control commands only the first one.
    line: VecDeque<TransferId>,
    /// The requests since the last turn of an entry that was sent before.
    since_turn: u32,
    /// The files that could not be read, each with the second when that was
    /// seen first.
    unread: BTreeMap<PathBuf, i64>,
}

/// Until then no message, and no control command, may go to a computer,
/// because of a `later`. Each has its own limit there.
#[derive(Debug, Clone, Copy, Default)]
struct Later {
    messages: Option<Time>,
    control: Option<Time>,
}

impl Later {
    /// The one that counts for an entry like `original`.
    fn of(&mut self, original: Original) -> &mut Option<Time> {
        match original {
            Original::Message(_) => &mut self.messages,
            Original::Control(_) => &mut self.control,
        }
    }
}

/// What may go to a computer now, apart from queries.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct May {
    messages: bool,
    control: bool,
}

impl May {
    const ALL: Self = Self {
        messages: true,
        control: true,
    };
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
    computers: BTreeMap<ComputerName, Known>,
    /// The problems of the last time, each with its computer, if it has one.
    /// Each has one line in the log.
    problems: BTreeSet<(Option<ComputerName>, String)>,
}

/// The same for one computer.
#[derive(Default)]
struct Known {
    /// Every entry in `outbox/` that was ready once.
    ready: BTreeSet<TransferId>,
    notices: BTreeMap<TransferId, notice::Wait>,
    /// The entries whose files could not be read the last time.
    unread: BTreeSet<TransferId>,
    sent: Sent,
}

/// The entries in `sent/`. There can be thousands, so the folder is listed
/// only when it has changed, and a file is read only while it is `open`.
#[derive(Default)]
struct Sent {
    all: BTreeSet<TransferId>,
    /// Those that may need a notice.
    open: BTreeSet<TransferId>,
    /// When the folder was listed, in seconds, and its time before that.
    listed: Option<(i64, Option<SystemTime>)>,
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

/// The second when the file at `path` was written. `None` when nobody can
/// tell, or when it is too far ahead: then the clock was set back.
fn written(path: &Path, now: Timestamp) -> Option<i64> {
    let at = fs::metadata(path).and_then(|m| m.modified()).ok()?;
    let at = Timestamp::try_from(at).ok()?.as_second();
    (at - now.as_second() <= MAX_AHEAD).then_some(at)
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

fn is_control(entry: &Entry) -> bool {
    matches!(entry.content, Content::Control { .. })
}

/// The session that the entry was made for, when it is in force. `pause` and
/// `resume` have none.
fn session<'a>(entry: &Entry, rules: &'a Rules) -> Option<&'a Session> {
    let alias = match &entry.content {
        Content::Message { message, .. } => &message.to,
        Content::Control { control } if control.command.for_session() => &control.target,
        Content::Control { .. } => return None,
    };
    rules.sessions.get(alias).filter(|s| {
        s.computer == entry.computer && s.registration.as_ref() == Some(&entry.registration)
    })
}

/// The registration of the entry's computer is in force.
fn has_computer(entry: &Entry, rules: &Rules) -> bool {
    let computer = rules.computers.get(&entry.computer);
    let registration = computer.and_then(|c| c.registration.as_ref());
    registration == Some(&entry.registration.computer())
}

/// Why the rules in force do not let a message or a control command go.
fn barred(entry: &Entry, rules: &Rules) -> Option<Code> {
    let (is_in_force, is_allowed) = match &entry.content {
        Content::Message { message, .. } => {
            let (from, to, kind) = (&message.from, &message.to, &message.kind);
            let mut allow = rules.allow.iter();
            let is_allowed =
                allow.any(|r| r.from == *from && r.to == *to && r.types.contains(kind));
            (session(entry, rules).is_some(), is_allowed)
        }
        Content::Control { control } => {
            let is_in_force = if control.command.for_session() {
                session(entry, rules).is_some()
            } else {
                control.target == entry.computer.as_str() && has_computer(entry, rules)
            };
            let (from, command, target) = (&control.from, control.command, &control.target);
            let mut all = rules.control.iter();
            let is_allowed =
                all.any(|r| r.from == *from && r.command == command && r.target == *target);
            (is_in_force, is_allowed)
        }
    };
    if !is_in_force {
        return Some(Code::Removed);
    }
    (!is_allowed).then_some(Code::NoRule)
}

/// What the request is about.
fn transfer_id(request: &Frame) -> Option<&TransferId> {
    match request {
        Frame::Message(message) => Some(&message.transfer_id),
        Frame::Control(control) => Some(&control.transfer_id),
        Frame::Query(query) => Some(&query.transfer_id),
        _ => None,
    }
}

fn is_result(entry: &Entry) -> bool {
    original(entry) == Original::Message(MsgType::Result)
}

/// A `later` is about all messages, or all control commands, for the computer,
/// but for this one: the store for
/// held results can be full there, and that is nothing to other messages.
fn is_only_for_it(original: Original, receipt: &Receipt) -> bool {
    original == Original::Message(MsgType::Result) && receipt.code == Some(Code::StorageFull)
}

/// The entry as the message or the control command that is sent, with its
/// digest. `None` when the session that it was made for is not in force.
fn frame(entry: &Entry, rules: &Rules) -> Option<Result<(Frame, Digest), String>> {
    let to = session(entry, rules).map(|s| &*s.remote_name);
    let id = entry.transfer_id.clone();
    let made = match &entry.content {
        Content::Message {
            message,
            reply_to_transfer,
            ..
        } => {
            let reply_to = reply_to_transfer.clone();
            Message::new(id, message, to?, reply_to, entry.queued_at)
                .map(|message| (message.digest(), Frame::Message(message)))
                .map_err(|e| e.to_string())
        }
        Content::Control { control } => {
            if control.command.for_session() && to.is_none() {
                return None;
            }
            let control = Control::new(id, control.command, &control.from, to, entry.queued_at);
            Ok((control.digest(), Frame::Control(control)))
        }
    };
    Some(made.map(|(digest, frame)| (frame, digest)))
}

/// The first control command that is neither finished nor too late. None goes
/// before it, whatever it waits for: a `pause` that is sent after the `resume`
/// that followed it would stay.
fn first_command(entries: &[Entry], now: Timestamp) -> Option<&Entry> {
    entries
        .iter()
        .filter(|e| is_control(e) && matches!(e.state, State::Waiting | State::Tried))
        .filter(|e| !is_overdue(e, now))
        .min_by_key(|e| (e.queued_at, &e.transfer_id))
}

/// The entries that can be sent now, in their order: the first control
/// command, the messages, then those whose last attempt had no answer, then
/// those to ask about. So a message that never gets an answer holds up no
/// other entry.
fn ready<'a>(entries: &'a [Entry], rules: &Rules, may: May, now: Timestamp) -> Vec<&'a Entry> {
    let first = first_command(entries, now).map(|e| &e.transfer_id);
    let can_send = |e: &&Entry| {
        let may_go = if is_control(e) {
            may.control && first == Some(&e.transfer_id)
        } else {
            may.messages
        };
        may_go
            && matches!(e.state, State::Waiting | State::Tried)
            && !is_overdue(e, now)
            && !must_wait(e.next_try, MAX_LATER, now)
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
            State::Waiting | State::Tried if is_control(e) => (0, None),
            // A result that had to wait goes behind the others, so that it
            // cannot stop them again and again.
            State::Waiting => (1, e.last_try.filter(|_| is_result(e))),
            State::Tried => (2, e.last_try),
            _ => (3, None),
        };
        (place, last_try, e.queued_at, &e.transfer_id)
    });
    all
}

/// Of `ready`, the one whose last attempt, or last query, is the longest ago.
/// One without an attempt needs no turn.
fn has_turn<'a>(ready: &[&'a Entry]) -> Option<&'a Entry> {
    let last = |e: &Entry| {
        let asked = e.next_try.filter(|_| e.state == State::Unclear);
        let asked = asked.map(|next| next.get().as_second() - QUERY_EVERY);
        asked.or(e.last_try.map(|t| t.get().as_second()))
    };
    let tried = ready.iter().filter(|e| e.last_try.is_some());
    tried.min_by_key(|e| last(e)).copied()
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
pub fn with_state(entry: &Entry, state: State, code: Option<Code>, now: Timestamp) -> Entry {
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
pub fn line(entry: &Entry) -> String {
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

/// Step 6 of section 7.3, for an entry whose final state is on the disk.
pub fn move_to_sent(bridge: &Bridge, entry: &Entry) -> Result<(), Stop> {
    let path = |folder| bridge.transfer(folder, &entry.computer, &entry.transfer_id);
    let (from, to) = (path(Folder::Outbox), path(Folder::Sent));
    let dir = bridge.folder(Folder::Sent).join(entry.computer.as_str());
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

    /// The entry in `outbox/`, unless it is in `sent/` too. `look` says what
    /// cannot be read. An error is for one that may be readable soon.
    fn waiting(&self, computer: &ComputerName, id: &TransferId) -> Result<Option<Entry>, ()> {
        let path = |folder| self.bridge.transfer(folder, computer, id);
        if path(Folder::Sent).try_exists().map_err(drop)? {
            return Ok(None);
        }
        match bridge::read_once(&path(Folder::Outbox)) {
            Ok(entry) => Ok(Some(entry)),
            Err(ReadError::Failed(_)) => Err(()),
            Err(_) => Ok(None),
        }
    }

    /// Put what can be sent now into the line, in its order. After
    /// `TURN_AFTER` requests an entry that was sent before goes first, but
    /// for a control command.
    fn line_up(
        &self,
        computer: &ComputerName,
        rules: &Rules,
        mut may: May,
        now: Timestamp,
    ) -> Result<(), Stop> {
        let mut entries = Vec::new();
        for id in self.ids(Folder::Outbox, computer)? {
            let path = self.bridge.transfer(Folder::Outbox, computer, &id);
            match self.waiting(computer, &id) {
                Ok(entry) => {
                    self.was_read(computer, &path);
                    entries.extend(entry);
                }
                // It can be a control command that goes before the others. A
                // file that is older than that is none that can still go.
                Err(()) => may.control &= self.unread_for(computer, &path, now) > CONTROL_WAIT,
            }
        }
        let stuck = locked(&self.stuck);
        entries.retain(|e| !stuck.contains(&e.transfer_id));
        let mut found = ready(&entries, rules, may, now);
        let has_command = found
            .first()
            .is_some_and(|e| is_control(e) && e.state != State::Unclear);
        self.talk(computer, |talk| {
            if talk.since_turn >= TURN_AFTER && !has_command {
                talk.since_turn = 0;
                if let Some(turn) = has_turn(&found) {
                    found.retain(|e| e.transfer_id != turn.transfer_id);
                    found.insert(0, turn);
                }
            }
            talk.line = found.iter().map(|e| e.transfer_id.clone()).collect();
        });
        Ok(())
    }

    /// Change what is known of the exchange with `computer`.
    fn talk<T>(&self, computer: &ComputerName, change: impl FnOnce(&mut Talk) -> T) -> T {
        change(locked(&self.talks).entry(computer.clone()).or_default())
    }

    /// For how many seconds the file at `path`, which cannot be read, can have
    /// held up others: since it was written, or since this bridge saw it
    /// first when its time says nothing. That can change while the clock goes
    /// on, so a file counts as at most `MAX_AHEAD` ahead of the first look at
    /// it. So that has an end for every file.
    fn unread_for(&self, computer: &ComputerName, path: &Path, now: Timestamp) -> i64 {
        let written = written(path, now);
        let now = now.as_second();
        let first = self.talk(computer, |talk| {
            let first = talk.unread.entry(path.to_owned()).or_insert(now);
            if *first - now > MAX_AHEAD {
                *first = now;
            }
            *first
        });
        now - written.map_or(first, |at| at.min(first + MAX_AHEAD))
    }

    fn was_read(&self, computer: &ComputerName, path: &Path) {
        self.talk(computer, |talk| talk.unread.remove(path));
    }

    /// What may go to this computer now. A limit there, or for messages a
    /// pause, counts for all of them, whatever became of the one that heard of
    /// it. A pause here holds the messages only.
    fn may(&self, computer: &ComputerName, now: Timestamp) -> Result<May, Stop> {
        let mut known = May::ALL;
        if !self.talk(computer, |talk| talk.has_looked) {
            let found;
            (found, known) = self.find_later(computer, now)?;
            self.talk(computer, |talk| {
                talk.later.messages = talk.later.messages.max(found.messages);
                talk.later.control = talk.later.control.max(found.control);
                // Else this looks again before something goes.
                talk.has_looked = known == May::ALL;
            });
        }
        let later = self.talk(computer, |talk| talk.later);
        Ok(May {
            messages: known.messages
                && !pause::is_paused(&self.root)
                && !must_wait(later.messages, MAX_LATER, now),
            control: known.control && !must_wait(later.control, MAX_LATER, now),
        })
    }

    /// The times that the last bridge has left in an entry that waits, or that
    /// expired meanwhile, and what they are known for. An entry that cannot be
    /// read now may have such a time. Control commands wait for it only as
    /// long as one of them lives: the receiver counts one that comes too
    /// early, and that is better than none.
    fn find_later(&self, computer: &ComputerName, now: Timestamp) -> Result<(Later, May), Stop> {
        let (mut found, mut known) = (Later::default(), May::ALL);
        for folder in [Folder::Outbox, Folder::Sent] {
            for id in self.ids(folder, computer)? {
                let path = self.bridge.transfer(folder, computer, &id);
                // The time was written less than `MAX_LATER` before it. So a
                // file that can never be read holds up nothing after that.
                if written(&path, now).is_some_and(|at| now.as_second() - at > MAX_LATER) {
                    continue;
                }
                // `look` says what cannot be read. Both locks are held, so
                // this does not wait for it.
                let entry = match bridge::read_once::<Entry>(&path) {
                    Ok(entry) => entry,
                    Err(ReadError::Failed(_)) => {
                        let unread_for = self.unread_for(computer, &path, now);
                        known.messages &= unread_for > MAX_LATER;
                        known.control &= unread_for > CONTROL_WAIT;
                        continue;
                    }
                    Err(_) => continue,
                };
                self.was_read(computer, &path);
                // That of another state is for a query.
                let counts = matches!(entry.state, State::Waiting | State::Expired)
                    && !entry
                        .receipt
                        .as_ref()
                        .is_some_and(|r| is_only_for_it(original(&entry), r));
                if counts && must_wait(entry.next_try, MAX_LATER, now) {
                    let until = found.of(original(&entry));
                    *until = (*until).max(entry.next_try);
                }
            }
        }
        Ok((found, known))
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
        self.check_folders(computer)?;
        let may = self.may(computer, clock())?;
        let is_turn = self.talk(computer, |talk| talk.since_turn >= TURN_AFTER);
        if is_turn {
            self.line_up(computer, &rules, may, clock())?;
        }
        let mut is_new_line = is_turn;
        loop {
            let Some(id) = self.talk(computer, |talk| talk.line.pop_front()) else {
                if is_new_line {
                    return Ok(None);
                }
                is_new_line = true;
                self.line_up(computer, &rules, may, clock())?;
                continue;
            };
            // Much can have changed since the line was made.
            let Ok(Some(entry)) = self.waiting(computer, &id) else {
                continue;
            };
            // To look into every file can have taken long.
            let now = clock();
            if ready(slice::from_ref(&entry), &rules, may, now).is_empty() {
                continue;
            }
            if let Some(frame) = self.request(&entry, &rules, now)? {
                return Ok(Some(frame));
            }
        }
    }

    /// Step 3 of section 7.3 for an entry that is ready, or the query. `None`
    /// when no frame can carry it.
    fn request(&self, entry: &Entry, rules: &Rules, now: Timestamp) -> Result<Option<Frame>, Stop> {
        let (computer, id) = (&entry.computer, &entry.transfer_id);
        let sent = frame(entry, rules);
        let digest = sent.as_ref().and_then(|sent| sent.as_ref().ok());
        let digest = digest.map(|(_, digest)| digest.clone());
        let (frame, new) = if entry.state == State::Unclear {
            let query = Query {
                transfer_id: id.clone(),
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
            let sent = sent.expect("only an entry with a session is ready");
            let tried = Entry {
                tries: entry.tries.saturating_add(1),
                last_try: Some(now.into()),
                ..with_state(entry, State::Tried, None, now)
            };
            (sent.map(|(frame, _)| frame), tried)
        };
        // First, because an entry that says `tried` may have arrived.
        let encoded = frame.and_then(|frame| match frame.encode() {
            Ok(_) => Ok(frame),
            Err(e) => Err(e.to_string()),
        });
        let frame = match encoded {
            Ok(frame) => frame,
            Err(why) => {
                let kind = word(original(entry).kind());
                self.log.problem(
                    &format!("out {kind} failed computer={computer} transfer={id}"),
                    &why,
                );
                locked(&self.stuck).insert(id.clone());
                return Ok(None);
            }
        };
        self.write(&new)?;
        fsutil::step_done(match frame {
            Frame::Query(_) => "send.asking",
            _ => "send.tried",
        });
        let asked = Asked {
            transfer_id: id.clone(),
            original: original(entry),
            digest,
        };
        self.talk(computer, |talk| {
            talk.asked = Some(asked);
            talk.since_turn += 1;
            // The next command goes before what is in the line, and this one
            // too when it gets no answer.
            if matches!(frame, Frame::Control(_)) {
                talk.line.clear();
            }
        });
        Ok(Some(frame))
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
        let asked = self
            .talk(computer, |talk| talk.asked.take())
            .filter(|a| transfer_id(request) == Some(&a.transfer_id));
        let asked = asked.ok_or_else(|| Stop::Failed("nothing was asked".to_owned()))?;
        let fits = match request {
            Frame::Message(message) => message.check_answer(receipt),
            Frame::Control(control) => control.check_answer(receipt),
            Frame::Query(query) => query.check_answer(asked.original, receipt),
            _ => return Err(Stop::Failed("the request has no receipt".to_owned())),
        };
        fits.map_err(End::Broken)?;
        let id = &receipt.transfer_id;
        let _lock = locks::computer(&self.bridge, computer)?;
        let now = clock();
        // Also when the entry is gone or final by now.
        if let Some(wait) = receipt.retry_after
            && !is_only_for_it(asked.original, receipt)
        {
            let until = in_seconds(now, i64::from(wait) + MARGIN);
            self.talk(computer, |talk| {
                *talk.later.of(asked.original) = Some(until);
                talk.line.clear();
            });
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

    fn move_to_sent(&self, entry: &Entry) -> Result<(), Stop> {
        move_to_sent(&self.bridge, entry)?;
        self.receiver.say_moved(&entry.computer);
        Ok(())
    }

    /// The lock of the computer for the main thread.
    fn lock_soon(&self, computer: &ComputerName) -> Result<Lock, Stop> {
        let lock = locks::computer_until(&self.bridge, computer, Instant::now() + LOCK_WAIT)?;
        lock.ok_or_else(|| Stop::Failed("another program has the lock of this computer".to_owned()))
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
        let seen = &mut *seen;
        let mut names = BTreeSet::new();
        let (mut all, mut problems) = (Vec::new(), BTreeSet::new());
        for folder in [Folder::Outbox, Folder::Sent] {
            let dir = self.bridge.folder(folder);
            match fsutil::try_folders(&dir) {
                Ok(found) => names.extend(found.into_iter().flat_map(ComputerName::try_from)),
                Err(e) => {
                    let problem = (None, format!("list {}: {e}", dir.display()));
                    if !seen.problems.contains(&problem) {
                        self.log.problem("outbox failed", &problem.1);
                    }
                    problems.insert(problem);
                }
            }
        }
        // What is gone needs no memory.
        if problems.is_empty() {
            seen.computers
                .retain(|computer, _| names.contains(computer));
        }
        let (mut there, mut recent) = (BTreeSet::new(), None);
        for computer in names {
            let mut look = Look {
                of: self,
                computer: &computer,
                rules,
                clock,
                now: clock(),
                known: seen.computers.entry(computer.clone()).or_default(),
                there: &mut there,
                recent: &mut recent,
                unread: BTreeSet::new(),
                problems: Vec::new(),
                lines: Vec::new(),
            };
            let result = look.look();
            look.known.unread = look.unread;
            let (lines, mut found) = (look.lines, look.problems);
            lines.iter().for_each(|line| self.log.line(line));
            match result {
                Ok(ready) => all.extend(ready),
                Err(Stop::Failed(why)) => found.push(why),
                Err(Stop::End(_)) => {}
            }
            for why in found {
                let problem = (Some(computer.clone()), why);
                if !seen.problems.contains(&problem) && !problems.contains(&problem) {
                    let event = format!("outbox failed computer={computer}");
                    self.log.problem(&event, &problem.1);
                }
                problems.insert(problem);
            }
        }
        for (computer, known) in &seen.computers {
            let waiting = known.notices.values().filter_map(|w| w.problem.clone());
            problems.extend(waiting.map(|why| (Some(computer.clone()), why)));
        }
        seen.problems = problems;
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
            if !bridge::read_once(&path).is_ok_and(|e| is_old(&e)) {
                continue;
            }
            let _lock = self.lock_soon(computer)?;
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
    known: &'a mut Known,
    /// Every entry in `outbox/`, of all computers.
    there: &'a mut BTreeSet<TransferId>,
    /// For the limits of the notices, once one is due.
    recent: &'a mut Option<Recent>,
    /// For `known`, after this look.
    unread: BTreeSet<TransferId>,
    problems: Vec<String>,
    lines: Vec<String>,
}

impl Look<'_> {
    fn look(&mut self) -> Result<Option<Ready>, Stop> {
        self.of.check_folders(self.computer)?;
        self.list_sent()?;
        let waiting = self.of.ids(Folder::Outbox, self.computer)?;
        self.there.extend(waiting.iter().cloned());
        let mut entries = Vec::new();
        for id in &waiting {
            entries.extend(self.look_at(id)?);
        }
        // With what went there just now.
        self.list_sent()?;
        let Known {
            ready,
            notices,
            sent,
            ..
        } = &mut *self.known;
        ready.retain(|id| waiting.contains(id));
        notices.retain(|id, _| waiting.contains(id) || sent.all.contains(id));
        self.look_at_sent()?;
        self.ready(&mut entries)
    }

    /// The lock of the computer, and the time when it was there. Each entry
    /// has its own, so that `cq` and the connection wait for one at most.
    fn lock(&mut self) -> Result<Lock, Stop> {
        let lock = self.of.lock_soon(self.computer)?;
        self.now = (self.clock)();
        Ok(lock)
    }

    /// One entry that fails does not hold up the others.
    fn note(&mut self, stop: Stop) {
        if let Stop::Failed(why) = stop {
            self.problems.push(why);
        }
    }

    /// One try, because the next look comes soon. Another program can have
    /// the file open for a moment: that is a problem only the second time.
    fn read(&mut self, folder: Folder, id: &TransferId) -> Option<Entry> {
        let path = self.of.bridge.transfer(folder, self.computer, id);
        let e = match bridge::read_once(&path) {
            Ok(entry) => return Some(entry),
            Err(ReadError::Missing) => return None,
            Err(e) => e,
        };
        if matches!(e, ReadError::Failed(_)) {
            self.unread.insert(id.clone());
            if !self.known.unread.contains(id) {
                return None;
            }
        }
        self.note(unreadable(&path, e));
        None
    }

    fn list_sent(&mut self) -> Result<(), Stop> {
        let of = self.of;
        // Before the listing: what changes after this is for the next time.
        let has_moved = of.receiver.take_moved(self.computer);
        let dir = fs::metadata(of.folder(Folder::Sent, self.computer));
        let changed = dir.and_then(|m| m.modified()).ok();
        let now = self.now.as_second();
        let sent = &mut self.known.sent;
        let is_known = sent.listed.is_some_and(|(at, time)| {
            time == changed && (0..LIST_EVERY).contains(&now.saturating_sub(at))
        });
        if is_known && !has_moved {
            return Ok(());
        }
        sent.listed = None;
        let all = of.ids(Folder::Sent, self.computer)?;
        sent.open.retain(|id| all.contains(id));
        sent.open.extend(all.difference(&sent.all).cloned());
        sent.all = all;
        sent.listed = Some((now, changed));
        Ok(())
    }

    fn ready(&mut self, entries: &mut Vec<Entry>) -> Result<Option<Ready>, Stop> {
        let Some(rules) = self.rules else {
            return Ok(None);
        };
        let of = self.of;
        let may = of.may(self.computer, self.now)?;
        let (mut is_ready, mut is_new, mut has_command) = (false, false, false);
        {
            let stuck = locked(&of.stuck);
            entries.retain(|e| !stuck.contains(&e.transfer_id));
        }
        for entry in ready(entries, rules, may, self.now) {
            is_ready = true;
            is_new |= self.known.ready.insert(entry.transfer_id.clone());
            has_command |= is_control(entry) && entry.state != State::Unclear;
        }
        if is_new || has_command {
            // It may have to go before others in the line.
            of.talk(self.computer, |talk| talk.line.clear());
        }
        Ok(is_ready.then(|| Ready {
            computer: self.computer.clone(),
            is_new,
        }))
    }

    /// Give one entry in `outbox/` what it needs, and say what is there then.
    /// An error means that there is no lock, so the others get nothing
    /// either.
    fn look_at(&mut self, id: &TransferId) -> Result<Option<Entry>, Stop> {
        let is_sent = self.known.sent.all.contains(id);
        let mut entry = if is_sent {
            None
        } else {
            self.read(Folder::Outbox, id)
        };
        let needs_step = |e: &Entry| {
            e.state.is_final()
                || changed(e, self.rules, self.now).is_some()
                || (notice::is_due(e) && self.is_time_for_notice(e))
        };
        // Without the lock this finds only that there may be something.
        if is_sent || entry.as_ref().is_some_and(needs_step) {
            let _lock = self.lock()?;
            match self.step(id) {
                Ok(new) => entry = new,
                Err(stop) => self.note(stop),
            }
        }
        Ok(entry)
    }

    /// The same with the lock of the computer held.
    fn step(&mut self, id: &TransferId) -> Result<Option<Entry>, Stop> {
        let of = self.of;
        let path = of.bridge.transfer(Folder::Outbox, self.computer, id);
        let sent = of.bridge.transfer(Folder::Sent, self.computer, id);
        if sent.try_exists().map_err(failed("look for", &sent))? {
            // The first final state wins, and it must stay when this one goes.
            if self.read(Folder::Sent, id).is_some() {
                of.make_durable(&sent)?;
                fsutil::remove_durable(&path, &of.bridge.folder(Folder::Tmp))
                    .map_err(failed("remove", &path))?;
                fsutil::step_done("send.removed");
            }
            return Ok(None);
        }
        let Some(mut entry) = self.read(Folder::Outbox, id) else {
            return Ok(None);
        };
        if let Some(new) = changed(&entry, self.rules, self.now) {
            of.write(&new)?;
            fsutil::step_done("send.changed");
            if new.state != entry.state {
                self.lines.push(line(&new));
            }
            entry = new;
        } else if entry.state.is_final() {
            of.make_durable(&path)?;
        }
        if entry.state.is_final() {
            // Its notice comes from there.
            return of.move_to_sent(&entry).map(|()| None);
        }
        self.give_notice(Folder::Outbox, entry.clone())?;
        Ok(Some(entry))
    }

    /// Only the notices: nothing else changes there.
    fn look_at_sent(&mut self) -> Result<(), Stop> {
        for id in self.known.sent.open.clone() {
            if self.is_put_off(&id) {
                continue;
            }
            let Some(entry) = self.read(Folder::Sent, &id) else {
                continue;
            };
            if !notice::is_due(&entry) {
                self.known.sent.open.remove(&id);
                continue;
            }
            let _lock = self.lock()?;
            let Some(entry) = self.read(Folder::Sent, &id) else {
                continue;
            };
            if let Err(stop) = self.give_notice(Folder::Sent, entry) {
                self.note(stop);
            }
        }
        Ok(())
    }
}
