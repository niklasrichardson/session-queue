//! The queue that the bridge works for: its folder, the format of the bridge
//! files, each `cq` that uses it, and what in `bridge/` waits for a person.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use cq::bridge::aliases::{BRIDGE_NAME, FORMATS};
use cq::bridge::incoming::{Content, Prepared, Received, Target};
use cq::bridge::names::{Aliases, format_problem, is_unused};
use cq::bridge::outgoing::{self, Entry};
use cq::bridge::values::{ComputerName, Time, TransferId};
use cq::bridge::{self, Bridge, Folder, ReadError};
use cq::check::Report;
use cq::doctor::{known_names, pause, restart};
use cq::message::MsgType;
use cq::names::is_valid_name;
use cq::remote::{StopFlag, Trouble, Troubles};
use cq::root::{Root, Source};
use cq::watch::Liveness;
use cq::{fsutil, members, platform, timefmt};

use super::{Facts, Installed, REPAIR, Scope, rules_of};
use crate::aliases::THIS_BRIDGE;
use crate::files::{Files, root_problems};
use crate::status::{age, words};

/// A message that waits longer is reported, in seconds.
const LONG: i64 = 60 * 60;
/// A running bridge finishes a transfer in much less.
const SLOW: Duration = Duration::from_secs(3 * 60);
/// More broken files than this get one line together.
const BROKEN_MAX: usize = 10;

/// The file has one number.
const PID_MAX: usize = 1024;

const NO_ROOT: &str =
    "the queue was not checked, because no rules file with a queue root can be read";

pub fn check(r: &mut Report, root: Option<&Root>, files: &Files, facts: &Facts) {
    let Some(root) = root else {
        r.warn("queue.root", None, NO_ROOT, REPAIR);
        cq_on_path(r, facts);
        return;
    };
    let is_there = queue_root(r, root, files, facts);
    let aliases = is_there.then(|| Aliases::of(root));
    if let Some(aliases) = &aliases {
        format(r, aliases, facts);
    }
    cq_on_path(r, facts);
    if let Some(aliases) = &aliases {
        programs(r, root, aliases);
        pause(r, "queue.paused", root);
    }
}

/// Whether the other checks of the queue can be made.
fn queue_root(r: &mut Report, root: &Root, files: &Files, facts: &Facts) -> bool {
    const ID: &str = "queue.root";
    let shown = root.path().display();
    let settings = files.edited_path.parent().unwrap_or(Path::new(""));
    let rules = rules_of(files).find(|r| r.queue_root.path == root.path());
    if let Some(p) = rules.and_then(|rules| root_problems(rules, settings).into_iter().next()) {
        r.fail(
            ID,
            None,
            format!("{shown}: queue_root {}", p.rule),
            "bring the folder back, or correct queue_root in bridge.toml. For a new queue there: set CQ_ROOT to it and run cq init",
        );
        return root.path().is_dir();
    }
    let volume = platform::is_network_volume(root.path());
    match volume {
        Ok(Some(false)) => r.ok(ID, None, format!("{shown} is a queue on a local volume")),
        Ok(Some(true)) => r.fail(
            ID,
            None,
            format!("{shown} is on a network volume, where file locks and flushes are not safe"),
            "stop the bridge and the sessions, move the queue to a disk of this computer, and set CQ_ROOT and queue_root to the new folder",
        ),
        Ok(None) => r.warn(
            ID,
            None,
            format!("{shown} is a queue, but the system does not say whether its volume is local"),
            "make sure that it is on a disk of this computer, and not on a network drive",
        ),
        Err(e) => r.warn(
            ID,
            None,
            format!("{shown} is a queue, but its volume cannot be looked at: {e}"),
            "make sure that it is on a disk of this computer, and not on a network drive",
        ),
    }
    let from = match facts.own.1 {
        Source::Env => "CQ_ROOT here",
        Source::Build | Source::User => "its default, because CQ_ROOT is not set here",
    };
    match &facts.own.0 {
        Some(own) if is_same(own, root.path()) => {}
        Some(own) => r.warn(
            ID,
            Some("cq"),
            format!(
                "cq uses another queue in this terminal: {} ({from}). Sessions that use that one do not reach the bridge",
                own.display()
            ),
            format!("set CQ_ROOT to {shown} for every session and terminal. If this queue is the wrong one: cq-bridge set queue_root PATH"),
        ),
        None => r.warn(
            ID,
            Some("cq"),
            "cq has no queue root in this terminal, because CQ_ROOT is not set",
            format!("set CQ_ROOT to {shown} for every session and terminal"),
        ),
    }
    true
}

/// The same folder, also with another spelling or through a link.
fn is_same(a: &Path, b: &Path) -> bool {
    let real = |p: &Path| p.canonicalize().ok();
    a == b || matches!((real(a), real(b)), (Some(x), Some(y)) if x == y)
}

fn format(r: &mut Report, aliases: &Aliases, facts: &Facts) {
    const ID: &str = "queue.format";
    let format = match aliases {
        Aliases::Missing => {
            r.ok(ID, None, "no bridge has worked with this queue yet");
            return;
        }
        Aliases::List(list) => list.format,
        Aliases::Format(fixed) => {
            let text = format_problem(fixed, THIS_BRIDGE);
            let (problem, fix) = text.split_once('\n').unwrap_or((&text, ""));
            r.fail(ID, None, problem, fix);
            return;
        }
        Aliases::Unreadable { path, problem, .. } => {
            r.fail(
                ID,
                None,
                format!("{} cannot be used: {problem}", path.display()),
                "start the bridge, which can repair it from the other file. If it cannot, its log says what to do; most of the time that is to bring back an undamaged copy from a backup",
            );
            return;
        }
    };
    match &facts.cq {
        Installed::Known {
            path,
            version,
            formats,
        } if !formats.is_empty() && !formats.contains(&format) => r.fail(
            ID,
            None,
            format!(
                "the bridge files have format {format}, which {version} ({}) does not support",
                path.display()
            ),
            "update cq or cq-bridge so that both support the same format",
        ),
        _ => r.ok(ID, None, format!("the bridge files have format {format}")),
    }
}

const UPDATE: &str = "update cq on this computer, then restart each watcher";

fn cq_on_path(r: &mut Report, facts: &Facts) {
    const ID: &str = "cq.version";
    match &facts.cq {
        Installed::Missing => r.warn(
            ID,
            None,
            "there is no cq on the PATH of this terminal, so its version was not checked",
            "add the folder of cq to PATH, or run cq-bridge doctor where the sessions find cq",
        ),
        Installed::Silent(path, why) => r.warn(
            ID,
            None,
            format!("the version of {} is not known: {why}", path.display()),
            "run cq --version by hand. It must print a line with the bridge format",
        ),
        Installed::Known {
            path,
            version,
            formats,
        } if formats.is_empty() => r.fail(
            ID,
            None,
            format!(
                "{version} at {} is older than the support for the bridge: it does not know the names of remote sessions, and no hold and no stop flag",
                path.display()
            ),
            UPDATE,
        ),
        Installed::Known {
            path,
            version,
            formats,
        } if !formats.iter().any(|f| FORMATS.contains(f)) => r.fail(
            ID,
            None,
            format!(
                "{version} at {} supports the bridge files with format {}, and this cq-bridge those with format {}",
                path.display(),
                numbers(formats),
                numbers(&FORMATS)
            ),
            "update cq or cq-bridge so that both support the same format, then restart each watcher",
        ),
        Installed::Known { path, version, .. } => {
            r.ok(ID, None, format!("{version} at {} supports the bridge", path.display()));
        }
    }
}

fn numbers(all: &[u64]) -> String {
    let all: Vec<String> = all.iter().map(u64::to_string).collect();
    all.join(", ")
}

/// Something that shows a `cq` which does not know the bridge.
pub enum Older {
    Watcher(String),
    /// A session on this computer has the name of a remote one, or had it.
    Inbox {
        name: String,
        path: PathBuf,
        is_unused: bool,
    },
}

impl Older {
    /// Its line in the log of the bridge. A name has no spaces or quotes.
    pub fn event(&self) -> String {
        match self {
            Self::Watcher(name) => format!("cq too old watcher={name}"),
            Self::Inbox {
                name,
                is_unused: true,
                ..
            } => format!("empty inbox with a reserved name name={name}"),
            Self::Inbox { name, .. } => format!("name in use by a local session name={name}"),
        }
    }
}

/// What a `cq` without support for the bridge has running or has left in
/// this queue. The bridge says it at its start too.
pub fn older(root: &Root, aliases: &Aliases) -> io::Result<Vec<Older>> {
    // `known_names` and `Liveness` leave out what cannot be read.
    if_there(fs::read_dir(root.path().join("heartbeat")))?;
    let names = known_names(root);
    for name in &names {
        if_there(fsutil::read_regular(&root.pid_file(name), PID_MAX))?;
    }
    let is_older = |name: &String| {
        let live = Liveness::read(root, name);
        live.running() && live.record.is_none_or(|r| r.bridge_formats.is_empty())
    };
    let watchers = names.into_iter().filter(is_older);
    let mut out: Vec<Older> = watchers.map(Older::Watcher).collect();
    for name in aliases.reserved() {
        let path = root.inbox(name);
        if if_there(fs::symlink_metadata(&path))?.is_some() {
            let members = members::all_names(root).map_err(|e| io::Error::other(e.message))?;
            out.push(Older::Inbox {
                name: name.to_owned(),
                is_unused: !members.iter().any(|m| m == name) && is_unused(root, name)?,
                path,
            });
        }
    }
    Ok(out)
}

/// `None` for what does not exist.
fn if_there<T>(result: io::Result<T>) -> io::Result<Option<T>> {
    match result {
        Ok(found) => Ok(Some(found)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

fn programs(r: &mut Report, root: &Root, aliases: &Aliases) {
    const ID: &str = "cq.version";
    let found = match older(root, aliases) {
        Ok(found) => found,
        Err(e) => {
            r.warn(
                ID,
                Some("watchers"),
                format!("the files of the watchers and the inboxes cannot be read: {e}"),
                "give your own user access to the queue root",
            );
            return;
        }
    };
    if !found.iter().any(|o| matches!(o, Older::Watcher(_))) {
        r.ok(
            ID,
            Some("watchers"),
            "no running watcher is older than the support for the bridge",
        );
    }
    for older in found {
        match older {
            Older::Watcher(name) => r.fail(
                ID,
                Some(&name),
                "its watcher is older than the support for the bridge, so it sees no hold and no stop flag of a remote computer",
                format!("update cq, then {}", restart(root, &name)),
            ),
            Older::Inbox {
                name,
                path,
                is_unused: true,
            } => r.warn(
                ID,
                Some(&name),
                format!(
                    "the name is reserved for the bridge, and there is an empty folder for a session here: {}",
                    path.display()
                ),
                "delete that folder, when no session on this computer uses the name",
            ),
            Older::Inbox { name, path, .. } => {
                let whose = if name == BRIDGE_NAME {
                    "the bridge"
                } else {
                    "a remote session"
                };
                r.fail(
                    ID,
                    Some(&name),
                    format!(
                        "this is the name of {whose}, and a session on this computer has it too: {}. An older cq allows that",
                        path.display()
                    ),
                    "update cq, give the session on this computer another name, and have a look at its messages. Then move that folder out of the queue root",
                );
            }
        }
    }
}

// --- what waits for a person ---

pub fn stuck(
    r: &mut Report,
    root: Option<&Root>,
    troubles: &Troubles,
    files: &Files,
    is_running: bool,
    scope: &Scope,
) {
    const ID: &str = "queue.stuck";
    let Some(root) = root.filter(|root| root.path().is_dir()) else {
        return;
    };
    let is_registered =
        |name: &ComputerName| rules_of(files).any(|r| r.computers.contains_key(name));
    for stop in &troubles.stops {
        if stop.computer.as_ref().is_none_or(|c| scope.has(c.as_str())) {
            let gone = stop.computer.as_ref().is_some_and(|c| !is_registered(c));
            stopped(r, stop, gone);
        }
    }
    let unfinished: Vec<Unfinished> = unfinished(root, files, &troubles.broken, is_running)
        .into_iter()
        .filter(|u| scope.has(u.computer.as_str()))
        .collect();
    // The line of the transfer names the file, and has its own fix.
    let is_reason = |path: &Path| {
        let mut reasons = unfinished.iter().filter_map(|u| u.reason.as_ref());
        reasons.any(|(reason, _)| reason == path)
    };
    let broken: Vec<_> = (troubles.broken.iter())
        .filter(|(path, _)| !is_reason(path))
        .collect();
    let mut is_stuck = !unfinished.is_empty();
    for (path, problem) in broken.iter().take(BROKEN_MAX) {
        is_stuck = true;
        r.fail(
            ID,
            None,
            format!("{}: {problem}", path.display()),
            how_to_repair(root, path),
        );
    }
    if let Some(more) = broken.len().checked_sub(BROKEN_MAX + 1) {
        r.fail(
            ID,
            None,
            format!("{} more files in bridge/ cannot be used", more + 1),
            "first repair the files that are named here, then run cq-bridge doctor again",
        );
    }
    for unfinished in &unfinished {
        unfinished.report(r, root);
    }
    if troubles.strays > 0 {
        is_stuck = true;
        r.warn(
            ID,
            None,
            format!(
                "incoming transfers with an unknown outcome, of a computer that nothing names any more: {}",
                troubles.strays
            ),
            "to see them: cq remote list. Each says which local session to ask",
        );
    }
    for (name, t) in &troubles.computers {
        if scope.has(name.as_str()) {
            is_stuck |= computer(r, name, t, !is_registered(name));
        }
    }
    if !is_stuck {
        let what = match scope.only {
            Some(name) => format!("nothing of {name} waits"),
            None => "nothing waits".to_owned(),
        };
        r.ok(
            ID,
            None,
            format!("{what} for more than an hour or for a person"),
        );
    }
}

fn stopped(r: &mut Report, stop: &StopFlag, is_gone: bool) {
    let who = match &stop.computer {
        Some(computer) if is_gone => format!("{computer}, which is not in the rules any more"),
        Some(computer) => computer.to_string(),
        None => "a remote computer that is not known any more".to_owned(),
    };
    let when = match stop.since {
        Some(time) => format!("asked for it {} ago", words(age(time))),
        None => format!(
            "has a stop flag that cannot be read: {}",
            stop.path.display()
        ),
    };
    r.warn(
        "session.stopped",
        Some(&stop.name),
        format!("sleeps, because {who} {when}"),
        format!(
            "to end this stop: cq wake --as {0} {0}. Then start its watcher again in that session",
            stop.name
        ),
    );
}

/// Without a claim about what the file holds.
fn how_to_repair(root: &Root, path: &Path) -> String {
    let bridge = Bridge::of(root);
    if path == bridge.replay() {
        return format!(
            "give your own user access to it. If it is damaged, put this line in the place of what it holds: {{\"time\": \"{}\"}}. Until then the bridge answers nothing that it does not know already. \
             Do not delete it, and use no copy from a backup: then an old message can arrive a second time. A message that was sent before that time and did not arrive yet will have an unknown outcome, and waits for a person",
            String::from(Time::from(timefmt::now()))
        );
    }
    if path.parent() == Some(&bridge.folder(Folder::Holds)) {
        return "to end a hold that cannot be read: cq remote lift COMPUTER, with the computer that paused this queue".to_owned();
    }
    if path.starts_with(bridge.folder(Folder::Stops)) {
        let flag = path.extension().is_some_and(|e| e == "json");
        let name = path.file_stem().filter(|_| flag).and_then(|s| s.to_str());
        return match name.filter(|name| is_valid_name(name)) {
            Some(name) => {
                format!("to end a stop flag that cannot be read: cq wake --as {name} {name}")
            }
            None => "give your own user access to it. It can hold stop flags, and nobody can tell for which sessions. If it is no folder or file of the queue, move it out of bridge/".to_owned(),
        };
    }
    if [Folder::Receipts, Folder::Prepared]
        .into_iter()
        .any(|f| path.starts_with(bridge.folder(f)))
    {
        return "give your own user access to it. If it is damaged, bring back an undamaged copy from a backup. Do not move or delete it while the other computer can still send that transfer, because the message can then arrive a second time: cq remote show there says whether it is waiting or tried".to_owned();
    }
    if path.starts_with(bridge.folder(Folder::Outbox)) {
        return "repair the file, or look at what it holds and then move it out of bridge/. Until then no result and, for a while, no control command goes to that computer".to_owned();
    }
    "give your own user access to it. If it is damaged, look at what it holds, then repair it or move it out of bridge/".to_owned()
}

/// Whether something of this computer needs a person.
fn computer(r: &mut Report, name: &ComputerName, t: &Trouble, is_gone: bool) -> bool {
    const ID: &str = "queue.stuck";
    let subject = Some(name.as_str());
    let gone = if is_gone {
        ". This computer is not in the rules any more"
    } else {
        ""
    };
    let settle = format!(
        "to see them: cq remote show {name}. When you know what became of one: cq remote settle --outcome OUTCOME {name} TRANSFER_ID"
    );
    let mut is_stuck = false;
    let mut warn = |detail: String, fix: &str| {
        is_stuck = true;
        r.warn(ID, subject, detail + gone, fix);
    };
    if t.unclear_sent > 0 {
        warn(
            format!(
                "sent from here, with an unknown outcome: {}",
                t.unclear_sent
            ),
            &settle,
        );
    }
    if t.unclear_received > 0 {
        warn(
            format!(
                "received here, with an unknown outcome: {}",
                t.unclear_received
            ),
            &settle,
        );
    }
    if t.held > 0 {
        warn(
            format!(
                "results from there that are held and not in an inbox: {}",
                t.held
            ),
            &settle,
        );
    }
    if let Some(oldest) = t.oldest.filter(|time| age(*time) > LONG) {
        warn(
            format!(
                "messages that wait to be sent: {}, the oldest for {}",
                t.waiting,
                words(age(oldest))
            ),
            &format!(
                "see what the checks under Bridge say about {name}. To see the messages: cq remote show {name}"
            ),
        );
    }
    if let Some(time) = t.ahead {
        warn(
            format!(
                "a message that waits was queued at {}, which is later than now: the clock of this computer was set back. Control commands can wait until that time",
                String::from(time)
            ),
            "check the date and the time of this computer. If they are right, only wait",
        );
    }
    is_stuck
}

/// A transfer that the recovery cannot finish (section 8.5).
struct Unfinished {
    computer: ComputerName,
    id: TransferId,
    is_control: bool,
    /// The file that is the reason, and what is wrong with it.
    reason: Option<(PathBuf, String)>,
}

impl Unfinished {
    fn report(&self, r: &mut Report, root: &Root) {
        let what = if self.is_control {
            "a control command from it cannot be finished, so this computer gets no answer to anything"
        } else {
            "a message from it cannot be finished"
        };
        let (why, fix) = match &self.reason {
            Some((path, why)) => (
                format!("because of {}: {why}", path.display()),
                "look at what that file holds, then repair it, move it out of bridge/ or delete it. The bridge goes on by itself".to_owned(),
            ),
            None => (
                "and nothing here shows why".to_owned(),
                format!(
                    "{} names the file, in a line with in message failed or recovery failed. Repair, move or delete that file",
                    Bridge::of(root).log().display()
                ),
            ),
        };
        r.fail(
            "queue.stuck",
            Some(self.computer.as_str()),
            format!("{what} (transfer {}), {why}", self.id),
            fix,
        );
    }
}

/// With a stopped bridge, a transfer on its way is normal: the next start
/// finishes it. Then only one with a reason counts. The start also finishes
/// those of computers that are not in the rules any more.
fn unfinished(
    root: &Root,
    files: &Files,
    broken: &[(PathBuf, String)],
    is_running: bool,
) -> Vec<Unfinished> {
    let bridge = Bridge::of(root);
    let mut out = Vec::new();
    let prepared = bridge.folder(Folder::Prepared);
    // One that cannot be listed is a broken folder already.
    let computers = fsutil::try_folders(&prepared).unwrap_or_default();
    // Without usable rules the recovery waits, and that is said elsewhere.
    let is_running = is_running && files.in_force.is_some();
    for computer in computers.into_iter().flat_map(ComputerName::try_from) {
        let dir = prepared.join(computer.as_str());
        let ids = fsutil::try_json_stems(&dir, |_| true).unwrap_or_default();
        for id in ids.into_iter().flat_map(TransferId::try_from) {
            let path = bridge.transfer(Folder::Prepared, &computer, &id);
            let is_slow = is_running && is_older_than(&path, SLOW);
            // So is a broken one. To read it again can take a second.
            if problem(broken, &path).is_some() {
                continue;
            }
            let Ok(record) = bridge::read::<Prepared>(&path) else {
                continue;
            };
            let reason = reason(&bridge, broken, &computer, &record);
            // It can be finished since.
            if (reason.is_some() || is_slow) && path.exists() {
                out.push(Unfinished {
                    computer: computer.clone(),
                    is_control: matches!(record.content, Content::Control { .. }),
                    id,
                    reason,
                });
            }
        }
    }
    out
}

fn problem(broken: &[(PathBuf, String)], path: &Path) -> Option<String> {
    let mut found = broken.iter().filter(|(file, _)| file == path);
    found.next().map(|(_, why)| why.clone())
}

fn is_older_than(path: &Path, limit: Duration) -> bool {
    let changed = fs::metadata(path).and_then(|m| m.modified());
    changed.is_ok_and(|t| {
        SystemTime::now()
            .duration_since(t)
            .is_ok_and(|age| age > limit)
    })
}

/// The file that stops the recovery of this transfer, in the order in which
/// the recovery reads them.
fn reason(
    bridge: &Bridge,
    broken: &[(PathBuf, String)],
    computer: &ComputerName,
    record: &Prepared,
) -> Option<(PathBuf, String)> {
    let id = &record.transfer_id;
    let receipt = bridge.receipt(id);
    if let Some(why) = problem(broken, &receipt) {
        return Some((receipt, why));
    }
    let Content::Message {
        kind,
        target,
        local_id,
        reply_to_transfer,
        ..
    } = &record.content
    else {
        return None;
    };
    // The recovery deletes a damaged one.
    let staged = bridge.transfer(Folder::Staging, computer, id);
    if let Err(ReadError::Failed(e)) = bridge::read::<Received>(&staged) {
        return Some((staged, e.to_string()));
    }
    if *target == Target::Held {
        let held = bridge.transfer(Folder::Held, computer, id);
        if let Some(why) = problem(broken, &held) {
            return Some((held, why));
        }
        return match bridge::read::<Received>(&held) {
            Err(ReadError::Missing) => None,
            Ok(found) if found.message.id == *local_id => None,
            Ok(_) => Some((held, "it is another result with the same name".to_owned())),
            Err(ReadError::Failed(e)) => Some((held, e.to_string())),
            Err(ReadError::Damaged(e)) => Some((held, e)),
        };
    }
    let task = reply_to_transfer
        .as_ref()
        .filter(|_| *kind == MsgType::Result)?;
    for folder in [Folder::Sent, Folder::Outbox] {
        let path = bridge.transfer(folder, computer, task);
        let entry = match bridge::read::<Entry>(&path) {
            Ok(entry) => entry,
            Err(ReadError::Missing) => continue,
            // The result goes on without a note.
            Err(ReadError::Damaged(_)) => return None,
            Err(ReadError::Failed(e)) => return Some((path, e.to_string())),
        };
        let outgoing::Content::Message {
            result: Some(note), ..
        } = entry.content
        else {
            return None;
        };
        if !note.unclear || note.transfer_id == *id {
            return None;
        }
        let earlier = bridge.receipt(&note.transfer_id);
        return problem(broken, &earlier).map(|why| (earlier, why));
    }
    None
}
