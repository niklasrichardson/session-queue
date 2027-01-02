//! `cq remote`: what the queue holds of remote computers. `list` and `show`
//! only read `bridge/`, without a lock, because they only say what is there
//! at this moment, and so does `cq list --outgoing`. `lift` removes the holds
//! of one computer, after the owner has confirmed it in a terminal, and
//! `settle` closes a case that no program can. `clean` removes what is left of
//! a computer. `ask` queues a control command.
//! None of them needs `cq-bridge`.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use serde::Serialize;
use serde_json::{Value, json};

use crate::ask::{self, Terminal};
use crate::bridge::aliases::{Alias, AliasError, AliasList, State as InForce, THIS_CQ};
use crate::bridge::flags::{Hold, Stop};
use crate::bridge::history::History;
use crate::bridge::incoming::{self, Finished, Received};
use crate::bridge::names::{Aliases, check_local, format_problem};
use crate::bridge::outgoing::{Content, Entry, State};
use crate::bridge::receipt::Outcome;
use crate::bridge::values::{ComputerName, Registration, Time, TransferId};
use crate::bridge::{self, Bridge, Folder, ReadError, Record, locks};
use crate::error::{CqError, Result, exit};
use crate::fsutil;
use crate::list::created_of;
use crate::message::{EVENT_SUBJECT_MAX, breaks_line, event_text, line_text};
use crate::names::{id_parts, is_valid_name};
use crate::pause::{self, Held};
use crate::root::{Root, message_file};
use crate::timefmt;

mod clean;
mod control;
mod settle;
mod trouble;

pub use clean::clean;
pub use control::ask;
pub use settle::{Settled, settle};
pub use trouble::{StopFlag, Trouble, Troubles, troubles};

/// How long `cq list --outgoing` shows an entry after its end.
const FINISHED_FOR: Duration = Duration::from_secs(24 * 3600);

/// The text of an error in one line, in characters.
const PROBLEM_MAX: usize = 200;

/// One incoming transfer whose outcome is not known.
type Unclear = Finished;

/// A file in `bridge/` that could not be used, and why.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
struct Broken {
    file: PathBuf,
    problem: String,
}

type Read<T> = std::result::Result<T, ReadError>;

/// The files of a folder by name, and those that could not be used.
type Files<T> = (Vec<(String, T)>, Vec<Broken>);

/// Everything about one computer.
struct Computer {
    name: ComputerName,
    /// `None` when the alias list cannot be read, or nothing but a file names
    /// the computer.
    state: Option<InForce>,
    aliases: Vec<(String, Alias)>,
    holds: Vec<Held>,
    stops: Vec<(String, Stop)>,
    /// The entries in `outbox/`, oldest first.
    outgoing: Vec<Entry>,
    unclear: Vec<Unclear>,
    /// The results that were not delivered, with their transfer IDs.
    held: Vec<(TransferId, Received)>,
    broken: Vec<Broken>,
}

/// `bridge/` as it is now.
struct View {
    bridge: Bridge,
    aliases: Aliases,
    /// Of what was removed, as far as it can be read.
    history: History,
    holds: Vec<Held>,
    /// The unclear records in `receipts/`, of all computers.
    unclear: Vec<Unclear>,
    broken_receipts: Vec<Broken>,
    now: Time,
}

/// Every file in `dir` that ends in `.json`, read as a `T`, by name. One that
/// goes away meanwhile is left out.
fn read_all<T: Record>(dir: &Path) -> Files<T> {
    read_all_with(dir, bridge::read)
}

/// `read_all`, with `read` for each file.
fn read_all_with<T>(dir: &Path, read: impl Fn(&Path) -> Read<T>) -> Files<T> {
    let (mut found, mut broken) = (Vec::new(), Vec::new());
    let mut fail = |file: PathBuf, problem: &str| {
        broken.push(Broken {
            file,
            problem: line_text(problem, PROBLEM_MAX),
        });
    };
    match fsutil::try_json_stems(dir, |_| true) {
        Err(e) => fail(dir.to_owned(), &e.to_string()),
        Ok(stems) => {
            for stem in stems {
                let path = message_file(dir, &stem);
                match read(&path) {
                    Ok(record) => found.push((stem, record)),
                    Err(ReadError::Missing) => {}
                    Err(ReadError::Failed(e)) => fail(path, &e.to_string()),
                    Err(ReadError::Damaged(e)) => fail(path, &e),
                }
            }
        }
    }
    (found, broken)
}

/// The state to show. Nobody changes an entry while no bridge runs, but an
/// entry whose time is over is not sent any more.
pub(crate) fn shown_state(entry: &Entry, now: Time) -> State {
    if now.get() <= entry.expires_at.get() {
        return entry.state;
    }
    match entry.state {
        State::Waiting => State::Expired,
        State::Tried => State::Unclear,
        other => other,
    }
}

/// Whose a file in `bridge/` is, seen from one computer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Whose {
    Own,
    Another,
    /// Nothing names a computer.
    Unknown,
    /// Its place and its contents, or two of its fields, name different
    /// computers, and this one is among them.
    Unclear,
}

/// Exit 5: the file at `path` is `Whose::Unclear`.
fn not_only_of(computer: &ComputerName, path: &Path) -> CqError {
    CqError::refused(format!(
        "one part of {} names {computer} and another part names another computer, so nobody can tell whose it is. Nothing was changed. Look at the file, and move it out of bridge/ by hand if it is in the wrong place, then run the same command again",
        path.display()
    ))
}

impl View {
    fn of(root: &Root) -> Self {
        let receipts = read_all(&Bridge::of(root).folder(Folder::Receipts));
        Self::with(root, receipts, pause::holds(root))
    }

    /// With the files in `receipts/` and `holds/`.
    fn with(root: &Root, receipts: Files<Finished>, holds: Vec<Held>) -> Self {
        let bridge = Bridge::of(root);
        let (records, broken_receipts) = receipts;
        // In this order: what leaves the list is in the history before.
        let aliases = Aliases::of(root);
        let history = History::usable(&bridge).ok().flatten();
        Self {
            aliases,
            history: history.unwrap_or_default(),
            holds,
            unclear: records
                .into_iter()
                .map(|(_, record)| record)
                .filter(|record| record.outcome == Outcome::Unclear)
                .collect(),
            broken_receipts,
            now: timefmt::now().into(),
            bridge,
        }
    }

    fn list(&self) -> Option<&AliasList> {
        match &self.aliases {
            Aliases::List(list) => Some(list),
            _ => None,
        }
    }

    /// Every computer that the alias list, its history, a hold or a folder
    /// names.
    fn computers(&self) -> BTreeSet<ComputerName> {
        let listed = self.list().into_iter().flat_map(|l| l.computers.keys());
        let holding = self.holds.iter().filter_map(|h| h.hold.as_ref());
        let with_files = [Folder::Outbox, Folder::Sent, Folder::Held]
            .into_iter()
            .flat_map(|f| fsutil::folders(&self.bridge.folder(f)))
            .filter_map(|name| ComputerName::try_from(name).ok());
        let removed = self.history.removed.values().map(|r| &r.computer);
        listed
            .chain(removed)
            .cloned()
            .chain(holding.map(|h| h.computer.clone()))
            .chain(self.unclear.iter().filter_map(|r| self.computer_of(r)))
            .chain(with_files)
            .collect()
    }

    /// The computer that `registration` belongs or belonged to, as far as it
    /// is still written down.
    fn registered(&self, registration: &Registration) -> Option<ComputerName> {
        let registration = registration.computer();
        let is = |r: Option<&Registration>| r.is_some_and(|r| r.computer() == registration);
        let list = self.list();
        let by_computer = list
            .into_iter()
            .flat_map(|l| &l.computers)
            .find(|(_, c)| is(c.registration.as_ref()))
            .map(|(name, _)| name);
        let by_alias = list
            .into_iter()
            .flat_map(|l| l.aliases.values())
            .find(|a| is(a.registration.as_ref()))
            .map(|a| &a.computer);
        // A list that was made again does not have what was removed.
        let removed = || self.history.computer_of(&registration);
        by_computer.or(by_alias).or_else(removed).cloned()
    }

    /// The computer that a record is about. A message has it in the ID that
    /// was made here for the alias.
    fn computer_of(&self, record: &Finished) -> Option<ComputerName> {
        match &record.transfer.content {
            incoming::Content::Message { local_id, .. } => {
                let (_, alias) = id_parts(local_id)?;
                let (computer, _) = alias.split_once('-')?;
                ComputerName::try_from(computer.to_owned()).ok()
            }
            incoming::Content::Control { .. } => self.registered(&record.transfer.registration),
        }
    }

    /// Whose the file with the contents `bytes` is. `folder` is the one in
    /// `bridge/` that it is in, and `place` the computer that its subfolder or
    /// its name stands for. `valid` is whether the file could be read as a
    /// record: else its contents can show that it is of another computer, but
    /// not that it is of this one.
    fn whose(
        &self,
        computer: &ComputerName,
        folder: Folder,
        place: Option<&ComputerName>,
        bytes: &[u8],
        valid: bool,
    ) -> Whose {
        let value: Value = serde_json::from_slice(bytes).unwrap_or_default();
        let text = |path: &str| value.pointer(path).and_then(Value::as_str);
        // Every alias starts with its computer, so this needs no alias list,
        // which may not have the alias any more. The name at the local end is
        // one of this computer, whatever it looks like, and says nothing.
        let remote_end: &[&str] = match folder {
            Folder::Outbox | Folder::Sent => &["/message/to", "/control/target"],
            Folder::Staging | Folder::Held => &["/from"],
            Folder::Holds | Folder::Stops => &["/by"],
            _ => &[],
        };
        let aliases = remote_end
            .iter()
            .filter_map(|path| Some(text(path)?.split_once('-')?.0));
        // A target without `-` is a computer, as for `pause`. No computer
        // name has one.
        let named = [
            text("/computer"),
            text("/remote/computer"),
            text("/control/target"),
        ];
        let registered = [text("/registration"), text("/remote/registration")]
            .into_iter()
            .flatten()
            .filter_map(|r| self.registered(&Registration::try_from(r.to_owned()).ok()?));
        let says: Vec<ComputerName> = named
            .into_iter()
            .flatten()
            .chain(aliases)
            .filter_map(|name| ComputerName::try_from(name.to_owned()).ok())
            .chain(registered)
            .collect();
        let own = place == Some(computer) || valid && says.contains(computer);
        let of_another = place.into_iter().chain(&says).any(|c| c != computer);
        match (own, of_another) {
            (true, true) => Whose::Unclear,
            (true, false) => Whose::Own,
            (false, true) => Whose::Another,
            (false, false) => Whose::Unknown,
        }
    }

    /// The computer that the registration `stem`, a name in `holds/` or
    /// `stops/`, belongs to.
    fn registered_name(&self, stem: &str) -> Option<ComputerName> {
        self.registered(&Registration::try_from(stem.to_owned()).ok()?)
    }

    fn computer(&self, name: &ComputerName) -> Computer {
        let list = self.list();
        let mut broken = Vec::new();
        let mut stops = Vec::new();
        let dir = self.bridge.folder(Folder::Stops);
        for registration in fsutil::folders(&dir) {
            let (found, bad) = read_all::<Stop>(&dir.join(registration));
            // Nobody can tell whose a broken one is.
            broken.extend(bad);
            stops.extend(
                found
                    .into_iter()
                    .filter(|(_, stop)| name.has_alias(&stop.by)),
            );
        }
        let of = |folder| self.bridge.folder(folder).join(name.as_str());
        let (outgoing, bad) = read_all::<Entry>(&of(Folder::Outbox));
        broken.extend(bad);
        let (held, bad) = read_all::<Received>(&of(Folder::Held));
        broken.extend(bad);
        broken.extend(self.broken_receipts.iter().cloned());

        let mut outgoing: Vec<Entry> = outgoing.into_iter().map(|(_, e)| e).collect();
        outgoing.sort_by_key(|e| e.queued_at.get());
        Computer {
            name: name.clone(),
            state: list.and_then(|l| {
                let removed = || self.history.removed.values().any(|r| r.computer == *name);
                let listed = l.computers.get(name).map(|c| c.state);
                listed.or_else(|| removed().then_some(InForce::Removed))
            }),
            aliases: list
                .into_iter()
                .flat_map(|l| &l.aliases)
                .filter(|(_, a)| a.computer == *name)
                .map(|(alias, a)| (alias.clone(), a.clone()))
                .collect(),
            holds: self
                .holds
                .iter()
                .filter(|h| h.hold.as_ref().is_some_and(|h| h.computer == *name))
                .cloned()
                .collect(),
            stops,
            outgoing,
            unclear: self
                .unclear
                .iter()
                .filter(|r| self.computer_of(r).as_ref() == Some(name))
                .cloned()
                .collect(),
            held: held
                .into_iter()
                .map(|(_, r)| (r.remote.transfer_id.clone(), r))
                .collect(),
            broken,
        }
    }

    /// Whether a bridge runs, by its lock. Looking creates nothing.
    fn bridge_state(&self) -> &'static str {
        if !self.bridge.bridge_lock().exists() {
            return "stopped";
        }
        match locks::bridge(&self.bridge) {
            Ok(Some(_)) => "stopped",
            Ok(None) => "running",
            Err(_) => "unknown",
        }
    }

    /// Why the alias list cannot be used, if so.
    fn problem(&self, root: &Root) -> Option<String> {
        self.aliases.usable(root).err().map(|e| e.message)
    }

    /// Unclear records of a computer that nothing names any more.
    fn strays(&self) -> impl Iterator<Item = &Unclear> {
        self.unclear
            .iter()
            .filter(|r| self.computer_of(r).is_none())
    }
}

/// As the JSON files write it.
pub(crate) fn word(value: impl Serialize) -> String {
    match serde_json::to_value(value) {
        Ok(Value::String(s)) => s,
        _ => "-".to_owned(),
    }
}

/// `-` for nothing.
fn or_dash(value: Option<impl Serialize>) -> String {
    value.map_or_else(|| "-".to_owned(), word)
}

fn subject(s: &str) -> String {
    event_text(s, EVENT_SUBJECT_MAX)
}

impl Computer {
    fn count(&self, now: Time, states: &[State]) -> usize {
        self.outgoing
            .iter()
            .filter(|e| states.contains(&shown_state(e, now)))
            .count()
    }

    fn waiting(&self, now: Time) -> usize {
        self.count(now, &[State::Waiting, State::Tried])
    }

    /// Both ways.
    fn unclear(&self, now: Time) -> usize {
        self.count(now, &[State::Unclear]) + self.unclear.len()
    }

    fn line(&self, view: &View, bridge: &str) -> String {
        let since: Vec<String> = self
            .holds
            .iter()
            .filter_map(|h| h.hold.as_ref())
            .map(|h| h.time.into())
            .collect();
        let hold = if since.is_empty() {
            "-".to_owned()
        } else {
            since.join(",")
        };
        let mut line = format!(
            "COMPUTER name={} state={} waiting={} unclear={} held={} hold={hold} bridge={bridge}",
            self.name,
            self.state.map_or_else(|| "unknown".to_owned(), word),
            self.waiting(view.now),
            self.unclear(view.now),
            self.held.len(),
        );
        if !self.broken.is_empty() {
            line.push_str(&format!(" unreadable={}", self.broken.len()));
        }
        line
    }

    fn json(&self, view: &View) -> Value {
        json!({
            "name": self.name,
            "state": self.state,
            "waiting": self.waiting(view.now),
            "unclear": self.unclear(view.now),
            "held": self.held.len(),
            "holds": self.holds.iter().filter_map(|h| h.hold.as_ref()).collect::<Vec<_>>(),
            "unreadable": self.broken,
        })
    }
}

/// One entry of an outbox. `state` is the one that `shown_state` gives.
fn outgoing_line(entry: &Entry, now: Time) -> String {
    let (id, to, kind, text) = match &entry.content {
        Content::Message { message, .. } => (
            message.id.as_str(),
            message.to.as_str(),
            message.kind.as_str(),
            message.subject.clone(),
        ),
        Content::Control { control } => (
            "-",
            control.target.as_str(),
            "control",
            word(control.command),
        ),
    };
    let state = shown_state(entry, now);
    // One that expired can keep the time of the whole computer there.
    let next_try = entry.next_try.filter(|_| !state.is_final());
    format!(
        "OUTGOING id={id} to={to} type={kind} state={} tries={} last_try={} next_try={} expires={} code={} transfer={} subject={}",
        word(state),
        entry.tries,
        or_dash(entry.last_try),
        or_dash(next_try),
        word(entry.expires_at),
        or_dash(entry.code),
        entry.transfer_id,
        subject(&text)
    )
}

/// One record of an incoming transfer.
fn record_line(what: &str, record: &Finished) -> String {
    let transfer = &record.transfer;
    let (id, from, to, kind) = match &transfer.content {
        incoming::Content::Message {
            kind, to, local_id, ..
        } => (
            local_id.as_str(),
            id_parts(local_id).map_or("?", |(_, from)| from),
            to.as_str(),
            kind.as_str().to_owned(),
        ),
        incoming::Content::Control { command, target } => (
            "-",
            transfer.from.as_str(),
            target.as_deref().unwrap_or("-"),
            word(command),
        ),
    };
    format!(
        "{what} id={id} from={from} to={to} type={kind} outcome={} code={} queued={} closed={} transfer={}",
        word(record.outcome),
        or_dash(record.code),
        word(transfer.queued_at),
        word(record.stored_at),
        transfer.transfer_id
    )
}

fn held_line(id: &TransferId, received: &Received, code: Option<String>) -> String {
    let message = &received.message;
    format!(
        "HELD id={} from={} to={} type={} code={} reply_to={} transfer={id} subject={}",
        message.id,
        message.from,
        message.to,
        message.kind.as_str(),
        code.as_deref().unwrap_or("-"),
        message.reply_to.as_deref().unwrap_or("-"),
        subject(&message.subject)
    )
}

fn hold_line(held: &Held) -> String {
    let mut line = format!("HOLD {}", held.describe());
    if held.hold.is_none() {
        line.push_str(&format!(" file={}", held.path.display()));
    }
    line
}

fn broken_line(broken: &Broken) -> String {
    format!(
        "UNREADABLE file={} problem={}",
        broken.file.display(),
        event_text(&broken.problem, PROBLEM_MAX)
    )
}

fn pretty(value: &Value) -> String {
    let mut text = serde_json::to_string_pretty(value).expect("JSON always serialises");
    text.push('\n');
    text
}

/// One line of `list` and `show` for each item.
fn lines(lines: impl IntoIterator<Item = String>) -> String {
    lines.into_iter().map(|l| l + "\n").collect()
}

/// One line per remote computer. When the alias list has a format that this
/// `cq` does not support, or cannot be read, first why, and the reserved
/// names. Nothing without a bridge.
pub fn list(root: &Root, as_json: bool) -> String {
    let view = View::of(root);
    let bridge = view.bridge_state();
    let computers: Vec<Computer> = view.computers().iter().map(|c| view.computer(c)).collect();
    let problem = view.problem(root);
    let unknown: Vec<&Held> = view.holds.iter().filter(|h| h.hold.is_none()).collect();
    if as_json {
        return pretty(&json!({
            "bridge": bridge,
            "problem": problem,
            "reserved": view.aliases.reserved(),
            "computers": computers.iter().map(|c| c.json(&view)).collect::<Vec<_>>(),
            "unreadable_holds": unknown.iter().map(|h| &h.path).collect::<Vec<_>>(),
            "unclear_of_unknown_computer": view.strays().collect::<Vec<_>>(),
        }));
    }
    let mut out = Vec::new();
    if let Some(problem) = problem {
        out.push(problem);
        // Of a damaged list, so a name can hold anything, also a line end.
        let reserved: Vec<&str> = view
            .aliases
            .reserved()
            .into_iter()
            .filter(|name| is_valid_name(name))
            .collect();
        out.push(format!("RESERVED {}", reserved.join(" ")));
    }
    out.extend(computers.iter().map(|c| c.line(&view, bridge)));
    out.extend(unknown.into_iter().map(hold_line));
    out.extend(view.strays().map(|r| record_line("UNCLEAR", r)));
    lines(out)
}

/// What is left to do with one remote computer.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Counts {
    /// Entries that are not finished.
    pub waiting: usize,
    /// Both ways.
    pub unclear: usize,
    /// It has paused this queue.
    pub hold: bool,
}

/// The numbers of `list`, for `cq-bridge status`.
pub fn counts(root: &Root) -> BTreeMap<ComputerName, Counts> {
    let view = View::of(root);
    let count = |name: ComputerName| {
        let computer = view.computer(&name);
        let counts = Counts {
            waiting: computer.waiting(view.now),
            unclear: computer.unclear(view.now),
            hold: !computer.holds.is_empty(),
        };
        (name, counts)
    };
    view.computers().into_iter().map(count).collect()
}

/// `cq list --outgoing`: one line per entry that `name` sent, oldest first,
/// then the counts. What finished more than `FINISHED_FOR` ago is only there
/// with `all`. Nothing but the counts without a bridge.
pub fn outgoing(root: &Root, name: &str, all: bool) -> Result<Vec<String>> {
    check_local(root, "--as", name)?;
    let view = view_to_show(root)?;
    let sent_by_name = |entry: &Entry| match &entry.content {
        Content::Message { message, .. } => message.from == name,
        Content::Control { control } => control.from == name,
    };
    let recent = |entry: &Entry| {
        let end = entry.finished_at.map(Time::get);
        all || end.is_none_or(|end| end >= view.now.get() - FINISHED_FOR)
    };
    // An entry moves from `outbox/` to `sent/`, never back. So one that moves
    // meanwhile is found in both, and the later state counts.
    let mut entries = BTreeMap::new();
    for folder in [Folder::Outbox, Folder::Sent] {
        let top = view.bridge.folder(folder);
        for computer in fsutil::folders(&top) {
            let (found, broken) = read_all::<Entry>(&top.join(computer));
            // Nobody can tell whose a broken one is.
            for broken in &broken {
                eprintln!("cq: warning: {}", broken_line(broken));
            }
            let found = found
                .into_iter()
                .filter(|(_, e)| sent_by_name(e) && (folder == Folder::Outbox || recent(e)));
            entries.extend(found);
        }
    }
    let mut entries: Vec<Entry> = entries.into_values().collect();
    entries.sort_by_key(|e| e.queued_at.get());
    let mut out: Vec<String> = entries.iter().map(|e| outgoing_line(e, view.now)).collect();
    let count = |of: fn(State) -> bool| {
        let states = entries.iter().map(|e| shown_state(e, view.now));
        states.filter(|state| of(*state)).count()
    };
    out.push(format!(
        "TOTAL outgoing={} waiting={} tried={} unclear={} finished={}",
        entries.len(),
        count(|s| s == State::Waiting),
        count(|s| s == State::Tried),
        count(|s| s == State::Unclear),
        count(State::is_final)
    ));
    Ok(out)
}

/// The computer `name`, or exit 6.
fn known(view: &View, name: &str) -> Result<ComputerName> {
    view.computers()
        .into_iter()
        .find(|c| c.as_str() == name)
        .ok_or_else(|| unknown("computer", name))
}

/// Exit 6: there is no remote `what` with this name.
fn unknown(what: &str, name: &str) -> CqError {
    CqError::new(
        exit::NOT_FOUND,
        format!(
            "no remote {what} {} is known in this queue; see cq remote list",
            event_text(name, EVENT_SUBJECT_MAX)
        ),
    )
}

/// Exit 6: there is no transfer `id` to or from `computer`.
fn no_transfer(computer: &ComputerName, id: &str) -> CqError {
    CqError::new(
        exit::NOT_FOUND,
        format!(
            "no transfer {} to or from {computer} is known",
            event_text(id, EVENT_SUBJECT_MAX)
        ),
    )
}

/// Everything about one computer, without the text of any message.
pub fn show(root: &Root, name: &str, as_json: bool) -> Result<String> {
    let view = view_to_show(root)?;
    let c = view.computer(&known(&view, name)?);
    let code = |id: &TransferId| held_code(&view.bridge, id);
    if as_json {
        let mut value = c.json(&view);
        value["bridge"] = json!(view.bridge_state());
        value["aliases"] = json!(c.aliases.iter().cloned().collect::<BTreeMap<_, _>>());
        value["stops"] = c
            .stops
            .iter()
            .map(|(name, stop)| json!({"name": name, "stop": stop}))
            .collect();
        value["outgoing"] = c
            .outgoing
            .iter()
            .map(|e| without_text(entry_json(e, view.now)))
            .collect();
        value["unclear_incoming"] = json!(c.unclear);
        value["held_results"] = c
            .held
            .iter()
            .map(|(id, r)| without_text(held_json(id, r, code(id))))
            .collect();
        return Ok(pretty(&value));
    }
    let mut out = vec![c.line(&view, view.bridge_state())];
    out.extend(c.aliases.iter().map(|(alias, a)| {
        format!(
            "ALIAS name={alias} state={} remote_name={}",
            word(a.state),
            a.remote_name
        )
    }));
    out.extend(c.holds.iter().map(hold_line));
    out.extend(
        c.stops.iter().map(|(name, stop)| {
            format!("STOP name={name} by={} since={}", stop.by, word(stop.time))
        }),
    );
    out.extend(c.outgoing.iter().map(|e| outgoing_line(e, view.now)));
    out.extend(c.unclear.iter().map(|r| record_line("UNCLEAR", r)));
    out.extend(c.held.iter().map(|(id, r)| held_line(id, r, code(id))));
    out.extend(c.broken.iter().map(broken_line));
    Ok(lines(out))
}

/// One transfer to or from the computer `name`, with its text: an entry in
/// `outbox/` or `sent/`, a held result, or the record of another incoming
/// transfer, whose text is only in the message.
pub fn show_transfer(root: &Root, name: &str, id: &str, as_json: bool) -> Result<String> {
    let view = view_to_show(root)?;
    let computer = known(&view, name)?;
    let not_found = || no_transfer(&computer, id);
    let id = TransferId::try_from(id.to_owned()).map_err(|_| not_found())?;
    let path = |folder| view.bridge.transfer(folder, &computer, &id);

    // An entry moves from `outbox/` to `sent/`, never back.
    for folder in [Folder::Outbox, Folder::Sent] {
        if let Some(entry) = found::<Entry>(&path(folder))? {
            if as_json {
                return Ok(pretty(&entry_json(&entry, view.now)));
            }
            let text = match &entry.content {
                Content::Message { message, .. } => format!("\n{}\n", text(&message.body)),
                Content::Control { .. } => String::new(),
            };
            return Ok(format!("{}\n{text}", outgoing_line(&entry, view.now)));
        }
    }
    if let Some(received) = found::<Received>(&path(Folder::Held))? {
        let code = held_code(&view.bridge, &id);
        if as_json {
            return Ok(pretty(&held_json(&id, &received, code)));
        }
        return Ok(format!(
            "{}\n\n{}\n",
            held_line(&id, &received, code),
            text(&received.message.body)
        ));
    }
    let record = found::<Finished>(&view.bridge.receipt(&id))?
        .filter(|r| view.computer_of(r).is_none_or(|c| c == computer))
        .ok_or_else(not_found)?;
    if as_json {
        return Ok(pretty(&json!({"record": record})));
    }
    Ok(format!("{}\n", record_line("RECORD", &record)))
}

/// `show` reads files whose format it must know (exit 5). Without a readable
/// alias list it still shows the rest, and says so.
fn view_to_show(root: &Root) -> Result<View> {
    let view = View::of(root);
    if let Aliases::Format(fixed) = &view.aliases {
        return Err(CqError::refused(format_problem(fixed, THIS_CQ)));
    }
    if let Some(problem) = view.problem(root) {
        eprintln!("cq: warning: {problem}");
    }
    Ok(view)
}

/// The file at `path`, if it is there. One that cannot be used is exit 70.
fn found<T: Record>(path: &Path) -> Result<Option<T>> {
    let fail = |e: String| {
        Err(CqError::error(format!(
            "{} cannot be read: {}",
            path.display(),
            line_text(&e, PROBLEM_MAX)
        )))
    };
    match bridge::read(path) {
        Ok(record) => Ok(Some(record)),
        Err(ReadError::Missing) => Ok(None),
        Err(ReadError::Failed(e)) => fail(e.to_string()),
        Err(ReadError::Damaged(e)) => fail(e),
    }
}

/// Why a result was held, from its record.
fn held_code(bridge: &Bridge, id: &TransferId) -> Option<String> {
    let record: Finished = bridge::read(&bridge.receipt(id)).ok()?;
    match record.transfer.content {
        incoming::Content::Message { held_code, .. } => held_code.map(word),
        incoming::Content::Control { .. } => None,
    }
}

/// The entry as its file has it, and the state to show.
fn entry_json(entry: &Entry, now: Time) -> Value {
    json!({"shown_state": shown_state(entry, now), "entry": entry})
}

fn held_json(id: &TransferId, received: &Received, code: Option<String>) -> Value {
    json!({"transfer_id": id, "code": code, "message": received})
}

/// Without the body of the message in it.
fn without_text(mut value: Value) -> Value {
    for path in ["/entry/message", "/message"] {
        if let Some(Value::Object(message)) = value.pointer_mut(path) {
            message.remove("body");
        }
    }
    value
}

/// A body for the screen: another computer wrote it, so no character in it
/// may control the terminal.
fn text(body: &str) -> String {
    body.replace("\r\n", "\n")
        .chars()
        .map(|c| {
            if breaks_line(c) && c != '\n' && c != '\t' {
                '\u{fffd}'
            } else {
                c
            }
        })
        .collect()
}

/// A hold file as `lift` showed it.
#[derive(Debug, PartialEq, Eq)]
struct Seen {
    held: Held,
    /// `None` when it cannot be read now.
    bytes: Option<Vec<u8>>,
    /// Only without `bytes`. Another `pause` writes a hold again as it is,
    /// and that is no change.
    modified: Option<SystemTime>,
}

/// The holds that `lift` removes: those of `computer`, also of an earlier
/// registration, and those that cannot be read, when nobody can tell whose
/// they are. Exit 5 for one whose registration and contents name different
/// computers.
fn to_lift(view: &View, computer: &ComputerName) -> Result<Vec<Seen>> {
    let dir = view.bridge.folder(Folder::Holds);
    view.bridge.check_not_redirected([dir.clone()])?;
    let stems = fsutil::try_json_stems(&dir, |_| true)
        .map_err(|e| CqError::io(format!("read {}", dir.display()), e))?;
    let mut out = Vec::new();
    for stem in stems {
        let Some(seen) = see(message_file(&dir, &stem)) else {
            continue;
        };
        let place = view.registered_name(&stem);
        let bytes = seen.bytes.as_deref().unwrap_or_default();
        let valid = seen.held.hold.is_some();
        match view.whose(computer, Folder::Holds, place.as_ref(), bytes, valid) {
            Whose::Own => out.push(seen),
            Whose::Unknown if !valid => out.push(seen),
            Whose::Unknown | Whose::Another => {}
            Whose::Unclear => return Err(not_only_of(computer, &seen.held.path)),
        }
    }
    Ok(out)
}

/// The hold file at `path`, or `None` when it is gone.
fn see(path: PathBuf) -> Option<Seen> {
    // Before the hold itself: a change in between shows later.
    let modified = fsutil::modified(&path);
    let bytes = fsutil::read_with_retry(&path).ok();
    let hold = match bridge::read(&path) {
        Ok(hold) => Some(hold),
        Err(ReadError::Missing) => return None,
        Err(_) => None,
    };
    Some(Seen {
        held: Held { path, hold },
        modified: modified.filter(|_| bytes.is_none()),
        bytes,
    })
}

/// Remove the holds that the owner saw, durably. The caller holds the lock of
/// the typed computer, and the hold lock since it compared them: so no program
/// has changed one, also not one of another computer that cannot be read. Each
/// file is compared again all the same, because somebody can change it by
/// hand. An error names every hold that is left or may come back. Exit 70 wins
/// over exit 5: it asks for another run.
fn remove(seen: &[Seen], tmp: &Path) -> Result<()> {
    let mut failed: Option<CqError> = None;
    for old in seen {
        let path = &old.held.path;
        let error = if see(path.clone()).as_ref() != Some(old) {
            CqError::refused(format!(
                "{} changed meanwhile, so it was not removed. Look with cq remote list, then run it again",
                path.display()
            ))
        } else if let Err(e) = fsutil::remove_durable(path, tmp) {
            not_lasting(path, e)
        } else {
            continue;
        };
        failed = Some(match failed {
            Some(first) => CqError::new(
                if first.code == error.code {
                    error.code
                } else {
                    exit::ERROR
                },
                format!("{}\n{}", first.message, error.message),
            ),
            None => error,
        });
    }
    failed.map_or(Ok(()), Err)
}

/// What `lift` goes by, and which file it has to do without. A hold must have
/// an end also when nothing can repair the alias list or its history: then the
/// holds themselves say whose they are. Another format is refused (exit 5),
/// because an update ends that, also when the history is damaged too.
fn view_to_lift(root: &Root) -> Result<(View, Option<PathBuf>)> {
    let mut view = View::of(root);
    let Aliases::Unreadable { path, .. } = &view.aliases else {
        view.aliases.usable(root)?;
        return Ok((view, None));
    };
    let unusable = path.clone();
    // It still says whose a registration is when only the history is damaged.
    match AliasList::read(&view.bridge) {
        Ok(list) => view.aliases = Aliases::List(list),
        Err(AliasError::Format(fixed)) => {
            return Err(CqError::refused(format_problem(&fixed, THIS_CQ)));
        }
        Err(AliasError::File(_)) => {}
    }
    Ok((view, Some(unusable)))
}

/// Remove the holds of the computer `name`, after the owner has typed its
/// name. Returns what to print. Exit 5, with nothing changed, without a
/// terminal, for another answer, or when a hold changed meanwhile. Only a
/// change by hand in the last moment, in `remove`, can leave a part removed.
/// Exit 70 when a removal may not last.
pub fn lift(root: &Root, terminal: &mut dyn Terminal, name: &str) -> Result<String> {
    ask::need(terminal, "cq remote lift")?;
    let bridge = Bridge::of(root);
    let tmp = bridge.folder(Folder::Tmp);
    let (view, unusable) = view_to_lift(root)?;
    let all_known = unusable.is_none() && !matches!(view.aliases, Aliases::Missing);
    let computer = known(&view, name).or_else(|e| {
        // Without the alias list or its history, nobody can tell which
        // computers are known. The owner must still be able to remove a hold
        // that cannot be read, and to run this again after exit 70.
        match ComputerName::try_from(name.to_owned()) {
            Ok(computer) if !all_known => Ok(computer),
            _ => Err(e),
        }
    })?;
    // An earlier run may have removed a hold and then failed to flush the
    // folder. It asked for another run, which finds no hold to remove.
    let holds = bridge.folder(Folder::Holds);
    let used = [Folder::Tmp, Folder::Locks].map(|folder| bridge.folder(folder));
    bridge.check_not_redirected(used)?;
    let seen = to_lift(&view, &computer)?;
    fsutil::flush_removals(&holds).map_err(|e| not_lasting(&holds, e))?;
    if seen.is_empty() {
        return Ok(format!(
            "{computer} does not pause the queue\n{}",
            still_paused(root)
        ));
    }

    let mut effect = format!("This removes the pause of the queue by {computer}:\n");
    for Seen { held, .. } in &seen {
        effect.push_str(&format!(
            "  {} file={}\n",
            held.describe(),
            held.path.display()
        ));
    }
    if seen.iter().any(|s| s.held.hold.is_none()) {
        effect.push_str("A hold with by=? cannot be read, so it can be of another computer.\n");
    }
    if let Some(path) = unusable {
        effect.push_str(&format!(
            "{} cannot be used, so this goes by what the holds say.\n",
            path.display()
        ));
    }
    effect.push_str(&format!(
        "It does not wake a session that {computer} stopped: cq wake NAME does that.\n"
    ));
    ask::expect(terminal, &effect, computer.as_str())?;

    bridge.make_durable(&[Folder::Holds, Folder::Locks])?;
    let lock = locks::computer(&bridge, &computer)?;
    let holds_lock = locks::holds(&bridge)?;
    if to_lift(&view_to_lift(root)?.0, &computer)? != seen {
        return Err(CqError::refused(format!(
            "the holds of {computer} changed while you were reading. Nothing was changed. Run cq remote lift {computer} again."
        )));
    }
    let removed = remove(&seen, &tmp);
    drop((holds_lock, lock));
    removed?;
    Ok(format!(
        "{computer} does not pause the queue any more\n{}",
        still_paused(root)
    ))
}

/// Who else pauses the queue, as a line, or nothing.
fn still_paused(root: &Root) -> String {
    if !pause::is_paused(root) {
        return String::new();
    }
    format!("The queue is still paused by {}.\n", pause::holders(root))
}

fn not_lasting(path: &Path, e: std::io::Error) -> CqError {
    CqError::error(format!(
        "remove {}: {e}. The hold may still be there, or come back after a power cut; run it again",
        path.display()
    ))
}

#[cfg(test)]
mod tests;
