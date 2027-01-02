//! `cq remote clean`: remove what is left of one computer in `bridge/`, after
//! the owner has seen it. Its registrations go into the history first, so a
//! repair of a lost alias list cannot bring them back. Then comes the mark
//! `removed` in the list. Both are durable before the first deletion, so
//! nothing new can come after it. The messages in the local folders, and what
//! tells that a transfer was received, stay.

use std::collections::BTreeMap;
use std::io;
use std::path::PathBuf;

use jiff::Timestamp;
use sha2::{Digest, Sha256};

use super::*;
use crate::bridge::aliases::Computer as Listed;
use crate::bridge::incoming::Origin;
use crate::message::header;
use crate::names::is_valid_id;
use crate::overdue;

type Sha = [u8; 32];

fn digest(bytes: &[u8]) -> Sha {
    Sha256::digest(bytes).into()
}

/// What the owner sees, and what must be the same afterwards.
#[derive(Debug, PartialEq, Eq)]
struct Left {
    /// `None` when the alias list does not have it.
    computer: Option<Listed>,
    aliases: Vec<(String, Alias)>,
    /// The files to remove, with the digests of their contents.
    files: BTreeMap<PathBuf, Sha>,
    /// The messages from that computer in the local folders, by session and
    /// ID. They stay.
    messages: BTreeMap<(String, String), Kept>,
}

#[derive(Debug, PartialEq, Eq)]
struct Kept {
    claimed: bool,
    digest: Sha,
    from: String,
    kind: String,
    subject: String,
}

impl Left {
    fn state(&self) -> Option<InForce> {
        self.computer.as_ref().map(|c| c.state)
    }

    /// Everything is marked, or there is nothing to mark.
    fn is_marked(&self) -> bool {
        let aliases = self.aliases.iter().map(|(_, a)| a.state);
        self.state()
            .into_iter()
            .chain(aliases)
            .all(|state| state == InForce::Removed)
    }
}

/// The contents of the file at `path`, or `None` when it is gone.
fn contents(path: &Path) -> Result<Option<Vec<u8>>> {
    match fsutil::read_with_retry(path) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(CqError::io(format!("read {}", path.display()), e)),
    }
}

/// The names of the files in `dir`, without `.json`. None when it is missing.
fn stems(dir: &Path) -> Result<Vec<String>> {
    fsutil::try_json_stems(dir, |_| true)
        .map_err(|e| CqError::io(format!("read {}", dir.display()), e))
}

fn stop_folders(bridge: &Bridge) -> Result<Vec<String>> {
    let stops = bridge.folder(Folder::Stops);
    fsutil::try_folders(&stops).map_err(|e| CqError::io(format!("read {}", stops.display()), e))
}

/// Refuse (exit 5) when a folder that `clean` uses leads somewhere else.
fn check_folders(bridge: &Bridge, computer: &ComputerName) -> Result<()> {
    let shared = [
        Folder::Tmp,
        Folder::Locks,
        Folder::Holds,
        Folder::Limits,
        Folder::Stops,
    ];
    bridge.check_not_redirected(
        own_folders(bridge, computer)
            .into_iter()
            .chain(shared.map(|folder| bridge.folder(folder))),
    )?;
    let stops = bridge.folder(Folder::Stops);
    bridge.check_not_redirected(stop_folders(bridge)?.iter().map(|name| stops.join(name)))
}

/// The folders that have a folder for each computer.
const OWN: [Folder; 4] = [Folder::Outbox, Folder::Sent, Folder::Staging, Folder::Held];

/// The folders of `computer` in `bridge/`, in which each file is its own.
fn own_folders(bridge: &Bridge, computer: &ComputerName) -> [PathBuf; 4] {
    OWN.map(|folder| bridge.folder(folder).join(computer.as_str()))
}

fn limits(bridge: &Bridge, computer: &ComputerName) -> PathBuf {
    message_file(&bridge.folder(Folder::Limits), computer.as_str())
}

/// Every file of `computer`. A hold or a stop flag that cannot be read is
/// one of its files only when it has the registration in its path. The place
/// alone is not enough: exit 5 for a file whose contents name another
/// computer.
fn files(view: &View, computer: &ComputerName) -> Result<BTreeMap<PathBuf, Sha>> {
    let bridge = &view.bridge;
    check_folders(bridge, computer)?;
    let mut files = BTreeMap::new();
    let mut add =
        |folder: Folder, path: PathBuf, place: Option<&ComputerName>, valid: fn(&Path) -> bool| {
            let Some(bytes) = contents(&path)? else {
                return Ok(());
            };
            match view.whose(computer, folder, place, &bytes, valid(&path)) {
                Whose::Own => drop(files.insert(path, digest(&bytes))),
                Whose::Another | Whose::Unknown => {}
                Whose::Unclear => return Err(not_only_of(computer, &path)),
            }
            Ok(())
        };
    // Whether they are valid does not matter: their place names the computer.
    for (folder, dir) in OWN.into_iter().zip(own_folders(bridge, computer)) {
        for stem in stems(&dir)? {
            add(folder, message_file(&dir, &stem), Some(computer), |_| false)?;
        }
    }
    add(
        Folder::Limits,
        limits(bridge, computer),
        Some(computer),
        |_| false,
    )?;
    let holds = bridge.folder(Folder::Holds);
    for stem in stems(&holds)? {
        let place = view.registered_name(&stem);
        add(
            Folder::Holds,
            message_file(&holds, &stem),
            place.as_ref(),
            |path| bridge::read::<Hold>(path).is_ok(),
        )?;
    }
    let stops = bridge.folder(Folder::Stops);
    for registration in stop_folders(bridge)? {
        let place = view.registered_name(&registration);
        let dir = stops.join(&registration);
        for stem in stems(&dir)? {
            add(
                Folder::Stops,
                message_file(&dir, &stem),
                place.as_ref(),
                |path| bridge::read::<Stop>(path).is_ok(),
            )?;
        }
    }
    Ok(files)
}

/// Every unclaimed and claimed message from `computer`.
fn messages(root: &Root, computer: &ComputerName) -> Result<BTreeMap<(String, String), Kept>> {
    let names = overdue::try_inbox_names(root).map_err(|e| CqError::io("read inbox/", e))?;
    let mut found = BTreeMap::new();
    for name in names {
        // In this order: a claim that happens now is seen as claimed.
        for (dir, claimed) in [(root.inbox(&name), false), (root.processing(&name), true)] {
            for id in stems(&dir)?.into_iter().filter(|id| is_valid_id(id)) {
                let Some(bytes) = contents(&message_file(&dir, &id))? else {
                    continue;
                };
                let header = header(&bytes);
                let from_it = match Origin::of(&bytes) {
                    Origin::Local => false,
                    Origin::Remote(remote) => remote.computer == *computer,
                    Origin::Unreadable => computer.has_alias(&header.from),
                };
                if from_it {
                    let kept = Kept {
                        claimed,
                        digest: digest(&bytes),
                        from: header.from,
                        kind: header.kind,
                        subject: header.subject,
                    };
                    found.insert((name.clone(), id), kept);
                }
            }
        }
    }
    Ok(found)
}

/// What is left of `name`, and the view that shows it. The files first: a
/// change in between shows later.
fn look(root: &Root, name: &str) -> Result<(ComputerName, Left, View)> {
    let before = View::of(root);
    before.aliases.usable(root)?;
    let computer = known(&before, name)?;
    let Some(list) = before.list() else {
        return Err(CqError::refused(format!(
            "there is no alias list, so {computer} cannot be marked as removed, and cq-bridge could bring it back. Nothing was changed. Start cq-bridge, which makes the list again, then run cq remote clean {computer}."
        )));
    };
    History::usable(&before.bridge)?;
    let left = Left {
        computer: list.computers.get(&computer).cloned(),
        aliases: before.computer(&computer).aliases,
        files: files(&before, &computer)?,
        messages: messages(root, &computer)?,
    };
    Ok((computer, left, View::of(root)))
}

fn minutes(since: Timestamp, now: Timestamp) -> i64 {
    now.duration_since(since).as_secs().max(0) / 60
}

fn entry_line(entry: &Entry, now: Time) -> String {
    let (from, to, kind, text) = match &entry.content {
        Content::Message { message, .. } => (
            &message.from,
            &message.to,
            message.kind.as_str(),
            message.subject.clone(),
        ),
        Content::Control { control } => (
            &control.from,
            &control.target,
            "control",
            word(control.command),
        ),
    };
    format!(
        "OUTGOING from={from} to={to} type={kind} state={} age={}m transfer={} subject={}",
        word(shown_state(entry, now)),
        minutes(entry.queued_at.get(), now.get()),
        entry.transfer_id,
        subject(&text)
    )
}

/// What `clean` is about to do, for the owner.
fn effect(view: &View, computer: &ComputerName, left: &Left) -> String {
    let now = view.now;
    let c = view.computer(computer);
    let mut out = vec![format!(
        "This removes what is left of {computer} in the bridge files of this queue:"
    )];
    out.extend(
        c.aliases
            .iter()
            .map(|(alias, a)| format!("  ALIAS name={alias} state={}", word(a.state))),
    );
    let holds = view.holds.iter();
    out.extend(
        holds
            .filter(|h| left.files.contains_key(&h.path))
            .map(|h| format!("  {}", hold_line(h))),
    );
    out.extend(c.stops.iter().map(|(name, stop)| {
        format!(
            "  STOP name={name} by={} since={}",
            stop.by,
            word(stop.time)
        )
    }));
    out.extend(
        c.outgoing
            .iter()
            .map(|e| format!("  {}", entry_line(e, now))),
    );
    out.extend(c.held.iter().map(|(id, received)| {
        let message = &received.message;
        format!(
            "  HELD from={} to={} age={}m transfer={id} subject={}",
            message.from,
            message.to,
            minutes(created_of(&message.id), now.get()),
            subject(&message.subject)
        )
    }));
    let broken = c.broken.iter();
    out.extend(
        broken
            .filter(|b| left.files.contains_key(&b.file))
            .map(|b| format!("  {}", broken_line(b))),
    );
    let [_, sent, staging, _] = own_folders(&view.bridge, computer);
    for (what, dir) in [
        ("finished entries in sent/", sent),
        ("leftover files in staging/", staging),
    ] {
        let count = left.files.keys().filter(|p| p.starts_with(&dir)).count();
        if count > 0 {
            out.push(format!("  {what}: {count}"));
        }
    }
    if !left.messages.is_empty() {
        out.push(format!("Messages from {computer} in this queue:"));
        out.extend(left.messages.iter().map(|((name, id), kept)| {
            format!(
                "  {}={name} from={} type={} age={}m id={id} subject={}",
                if kept.claimed {
                    "CLAIMED by"
                } else {
                    "UNCLAIMED for"
                },
                kept.from,
                kept.kind,
                minutes(created_of(id), now.get()),
                subject(&kept.subject)
            )
        }));
        out.push(
            "These messages stay where they are. They can no longer be answered. Finish a claimed one with cq done --as NAME ID."
                .to_owned(),
        );
    }
    if left.state() == Some(InForce::Active) {
        out.push(format!(
            "No bridge runs, but {computer} is still active. It is marked as removed, and comes back only when you accept it again."
        ));
    }
    out.push("The names of its sessions stay reserved.".to_owned());
    lines(out)
}

/// Mark the computer and its aliases as removed, durably, also when they are
/// marked already: an earlier run may not have made that durable. The rules
/// for them go, because the list has only those in force. Without a history,
/// the list is the first thing to go into it.
fn mark(root: &Root, bridge: &Bridge, computer: &ComputerName, left: &Left) -> Result<()> {
    let _lock = locks::aliases(bridge)?;
    let view = Aliases::of(root);
    let mut list = match view.usable(root)? {
        Some(list) => list.clone(),
        None => return Err(changed(computer)),
    };
    let own = |list: &AliasList| {
        let aliases = list.aliases.iter();
        aliases
            .filter(|(_, a)| a.computer == *computer)
            .map(|(name, a)| (name.clone(), a.clone()))
            .collect::<Vec<_>>()
    };
    if list.computers.get(computer) != left.computer.as_ref() || own(&list) != left.aliases {
        return Err(changed(computer));
    }
    if let Some(c) = list.computers.get_mut(computer) {
        c.state = InForce::Removed;
    }
    for (name, _) in &left.aliases {
        if let Some(alias) = list.aliases.get_mut(name) {
            alias.state = InForce::Removed;
        }
    }
    let is_own = |target: &str| target == computer.as_str() || computer.has_alias(target);
    list.outgoing.retain(|rule| !is_own(&rule.to));
    list.outgoing_control.retain(|rule| !is_own(&rule.target));
    list.written_by = THIS_CQ.to_owned();
    let mut history = History::usable(bridge)?.unwrap_or_default();
    history.add(&list);
    // The same again does not help with a full file, which says what does.
    let again = |e: &io::Error| match e.kind() {
        io::ErrorKind::FileTooLarge => String::new(),
        _ => format!("; run cq remote clean {computer} again"),
    };
    let path = bridge.names();
    bridge.write(&path, &history).map_err(|e| {
        CqError::error(format!(
            "write {}: {e}. {computer} is not marked as removed in remotes.json, but it may already have no access, and no file was removed{}",
            path.display(),
            again(&e)
        ))
    })?;
    fsutil::step_done("clean.history");
    let path = bridge.remotes();
    bridge.write(&path, &list).map_err(|e| {
        CqError::error(format!(
            "write {}: {e}. {computer} may not be marked as removed, or not after a power cut, so no file was removed{}",
            path.display(),
            again(&e)
        ))
    })?;
    fsutil::step_done("clean.marked");
    Ok(())
}

fn changed(computer: &ComputerName) -> CqError {
    CqError::refused(format!(
        "what is left of {computer} changed while you were reading. Nothing was changed. Run cq remote clean {computer} again."
    ))
}

/// Remove the file at `path`, durably. Another program can hold the lock of
/// another computer and change a hold, so that is looked at again under the
/// hold lock. The lock is taken only for that: the bridge can wait for it
/// while it holds the rules lock.
fn remove_one(bridge: &Bridge, path: &Path, seen: &Sha) -> Result<()> {
    let _lock = if path.starts_with(bridge.folder(Folder::Holds)) {
        let lock = locks::holds(bridge)?;
        fsutil::step("clean.hold");
        if contents(path)?.is_some_and(|bytes| digest(&bytes) != *seen) {
            let path = path.display();
            return Err(CqError::error(format!("{path}: it changed meanwhile")));
        }
        Some(lock)
    } else {
        None
    };
    fsutil::remove_durable(path, &bridge.folder(Folder::Tmp))
        .map_err(|e| CqError::error(format!("{}: {e}", path.display())))
}

/// Remove `files`, durably. One that fails does not stop the others.
fn remove(bridge: &Bridge, computer: &ComputerName, files: &BTreeMap<PathBuf, Sha>) -> Result<()> {
    let mut failed = Vec::new();
    // An earlier run may have removed a file and then failed to flush the
    // folder.
    let stops = bridge.folder(Folder::Stops);
    let registrations = stop_folders(bridge).unwrap_or_else(|e| {
        failed.push(e.message);
        Vec::new()
    });
    let stops = registrations.into_iter().map(|f| stops.join(f));
    let single = [Folder::Holds, Folder::Limits].map(|f| bridge.folder(f));
    for dir in own_folders(bridge, computer)
        .into_iter()
        .chain(single)
        .chain(stops)
    {
        if let Err(e) = fsutil::flush_removals(&dir) {
            failed.push(format!("{}: {e}", dir.display()));
        }
    }
    for (path, seen) in files {
        match remove_one(bridge, path, seen) {
            Ok(()) => fsutil::step_done("clean.removed"),
            Err(e) => failed.push(e.message),
        }
    }
    if failed.is_empty() {
        return Ok(());
    }
    Err(CqError::error(format!(
        "{computer} is marked as removed, but these files may still be there, or come back after a power cut; run cq remote clean {computer} again\n{}",
        failed.join("\n")
    )))
}

/// Remove what is left of the computer `name`, after the owner has typed its
/// name. Returns what to print. Exit 5, with nothing changed, without a
/// terminal, for another answer, while the computer is active and a bridge
/// runs, when a file or a folder cannot be told apart from those of another
/// computer, or when something changed meanwhile. Exit 70 when a step may not
/// last: the same command does the rest, and does not ask when nothing is
/// left to see.
pub fn clean(root: &Root, terminal: &mut dyn Terminal, name: &str) -> Result<String> {
    ask::need(terminal, "cq remote clean")?;
    let bridge = Bridge::of(root);
    let (computer, left, view) = look(root, name)?;
    let active = left.state() == Some(InForce::Active);
    let running = || {
        CqError::refused(format!(
            "{computer} is active, and a bridge runs. Nothing was changed. Run cq-bridge computer remove {computer} first."
        ))
    };
    // Without the file, no bridge runs, and looking must not create it.
    if active && bridge.bridge_lock().exists() && locks::bridge_again(&bridge)?.is_none() {
        return Err(running());
    }
    if !left.is_marked() || !left.files.is_empty() {
        ask::expect(
            terminal,
            &effect(&view, &computer, &left),
            computer.as_str(),
        )?;
    }

    bridge.make_durable(&[Folder::Locks])?;
    // Held to the end, so that no bridge starts in between.
    let _bridge = if active {
        Some(locks::bridge_again(&bridge)?.ok_or_else(running)?)
    } else {
        None
    };
    let _lock = locks::computer(&bridge, &computer)?;
    let (_, now, _) = look(root, name)?;
    if now != left {
        return Err(changed(&computer));
    }
    mark(root, &bridge, &computer, &left)?;
    remove(&bridge, &computer, &left.files)?;
    Ok(format!(
        "{computer} is marked as removed, and nothing waits for it any more. Removed files: {}\n{}",
        left.files.len(),
        still_paused(root)
    ))
}

#[cfg(test)]
mod tests;
