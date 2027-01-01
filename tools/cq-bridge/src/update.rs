//! The steps with which `run`, `accept` and every command that changes a
//! rules file start (`docs/BRIDGE.md`, section 2.5): read both files, save
//! what was taken out of `bridge.toml`, and bring the alias list up to date.
//!
//! Each step is durable before the next one starts, so a crash or a power
//! cut between two of them leaves less access, never more: the accepted copy
//! first, then the history of reserved names, then the alias list. The next
//! run does all of them again, because what it finds may not be durable.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io;
use std::path::Path;

use cq::bridge::aliases::{
    Alias, AliasList, Computer as Listed, ControlRule, FORMATS, MessageRule, State,
};
use cq::bridge::history::{History, Stamp};
use cq::bridge::names::is_unused;
use cq::bridge::values::{CopyId, Registration};
use cq::bridge::{Bridge, Folder, locks};
use cq::error::{CqError, Result};
use cq::fsutil::{self, step_done};
use cq::members;
use cq::message::line_text;
use cq::root::Root;

use crate::accept::LEFT;
use crate::accepted::{Left, replace, same_access};
use crate::aliases::{Known, THIS_BRIDGE};
use crate::files::{Accepted, Files, local_aliases, root_problems};
use crate::folders::Folders;
use crate::force::{in_force, taken_away};
use crate::rules::Rules;

/// What `status` and `doctor` say too (section 2.5).
pub const NOT_SAVED: &str =
    "A removal is not saved yet. Do not restart the bridge or put the old text back until it is.";

pub struct Updated {
    /// As they are afterwards.
    pub files: Files,
    /// What was lost or damaged in `bridge/` and is there again, for the log
    /// and for whoever ran the command.
    pub repairs: Vec<String>,
}

/// Do the three steps. `_lock` has the rules lock.
///
/// Returns the files as they are afterwards. When `bridge.toml` or the
/// accepted copy cannot be used, or nothing was ever accepted, nothing was
/// written and nothing is in force; `Files` says which it is. When only the
/// accepted queue root cannot be used, the accepted copy was reduced, and
/// the alias list stays as it is.
///
/// After an error nothing is in force either, and the caller changes nothing
/// else. Exit 70: a write failed or may not last, and the same call does it
/// again. Exit 5: the alias list and its history cannot be used or repaired,
/// or the accepted copy is not the one that the queue follows. That copy
/// stays as it is.
pub fn update(settings: &Path, lock: &Folders) -> Result<Updated> {
    update_again(settings, lock, None, &mut None)
}

/// A removal that may not be saved yet, as far as the running bridge knows.
pub struct Unsaved {
    /// What may still have access.
    left: Rules,
    /// The accepted copy that had more.
    accepted: Rules,
}

/// `update` for the running bridge. A removal that was not saved stays in
/// `unsaved`, and the next call saves it, also when the line is back in
/// `bridge.toml` by then, or when that file cannot be used. Only `accept`
/// cancels it: what the accepted copy got meanwhile, the owner has confirmed.
///
/// The bridge has the lock of the queue root `own` only. When the accepted
/// queue root is another one, the removal is saved in the accepted copy, and
/// nothing is written in either root. Only the files read here, under the
/// rules lock, show that: `accept` may have changed them a moment ago.
pub fn update_again(
    settings: &Path,
    _lock: &Folders,
    own: Option<&Root>,
    unsaved: &mut Option<Unsaved>,
) -> Result<Updated> {
    loop {
        let mut files = Files::read(settings);
        let is_elsewhere = own.is_some_and(|root| files.is_elsewhere(root));
        // There the restart says what is wrong.
        if let Some(e) = files.not_followed.take_if(|_| !is_elsewhere) {
            return Err(e);
        }
        if files.edited.is_err() && unsaved.is_some() {
            save_alone(&files, settings, unsaved)?;
            let files = Files::read(settings);
            let repairs = Vec::new();
            return Ok(Updated { files, repairs });
        }
        remember(&mut files, unsaved);
        let mut repairs = Vec::new();
        let (Ok(edited), Some(overlap)) = (&files.edited, &files.overlap) else {
            return Ok(Updated { files, repairs });
        };
        // Only then does the history get what is saved here.
        let compared =
            !is_elsewhere && files.accepted_root.is_empty() && files.unknown_removals.is_none();
        let saved = save(&files, overlap, compared)
            .map_err(|e| if unsaved.is_some() { not_saved(&e) } else { e })?;
        *unsaved = None;
        step_done("update.accepted");
        if !is_elsewhere && files.accepted_root.is_empty() {
            if let Some(e) = files.unknown_removals {
                return Err(e);
            }
            let Some(published) = publish(Some(edited), &saved)? else {
                continue;
            };
            repairs = published;
            files.in_force = Some(saved.clone());
        }
        files.overlap = Some(saved.clone());
        files.accepted = Accepted::Copy(Box::new(saved));
        return Ok(Updated { files, repairs });
    }
}

/// `e`, which says too that a removal waits.
pub fn not_saved(e: &CqError) -> CqError {
    CqError::new(e.code, format!("{}. {NOT_SAVED}", e.message))
}

/// Put in `unsaved` what the overlap of `files` takes out of the accepted
/// copy, and take out of the overlap what `unsaved` had already.
pub fn remember(files: &mut Files, unsaved: &mut Option<Unsaved>) {
    let (Some(overlap), Accepted::Copy(accepted)) = (&files.overlap, &files.accepted) else {
        return;
    };
    let before = unsaved.take().filter(|u| !u.is_cancelled_by(accepted));
    let left = match &before {
        Some(before) => in_force(&before.left, overlap),
        None => overlap.clone(),
    };
    // The one from before stays, because it may be there and not durable.
    if before.is_some() || !same_access(&left, accepted) {
        *unsaved = Some(Unsaved {
            left: left.clone(),
            accepted: Rules::clone(accepted),
        });
    }
    files.overlap = Some(left);
}

impl Unsaved {
    /// `accepted` has something that the copy did not have then.
    fn is_cancelled_by(&self, accepted: &Rules) -> bool {
        let old = registered(&self.accepted);
        !same_access(&in_force(&self.accepted, accepted), accepted)
            || !registered(accepted).is_subset(&old)
    }
}

fn registered(rules: &Rules) -> BTreeSet<&Registration> {
    let computers = rules.computers.values().map(|c| &c.registration);
    let sessions = rules.sessions.values().map(|s| &s.registration);
    computers.chain(sessions).flatten().collect()
}

/// Save `unsaved` in the accepted copy of `files`, because `bridge.toml`
/// cannot be used. The alias list waits until it can. So the revision does
/// not rise, as in `save`. A copy that the queue does not follow stays as it
/// is.
fn save_alone(files: &Files, settings: &Path, unsaved: &mut Option<Unsaved>) -> Result<()> {
    let (Some(before), Accepted::Copy(accepted)) = (&*unsaved, &files.accepted) else {
        return Ok(());
    };
    if !before.is_cancelled_by(accepted) {
        let root = Root::at(accepted.queue_root.path.clone());
        if root_problems(accepted, settings).is_empty()
            && let Ok(known) = Known::read(&Bridge::of(&root))
        {
            known.check_followed(accepted)?;
        }
        let left = in_force(&before.left, accepted);
        save(files, &left, false).map_err(|e| not_saved(&e))?;
        step_done("update.accepted");
    }
    *unsaved = None;
    Ok(())
}

/// What `reduce` did.
pub struct Reduced {
    /// What `take` took out, in words.
    pub gone: Vec<String>,
    pub repairs: Vec<String>,
}

/// The same steps for a removal while `bridge.toml` cannot be used, so they
/// work with the accepted copy alone (section 2.5). `take` takes out what the
/// command names. In the alias list, what is only prepared stays as it is.
///
/// After an error the text says whether the removal is saved. The same call
/// does the rest.
pub fn reduce(
    settings: &Path,
    _lock: &Folders,
    take: impl Fn(&Rules) -> Rules,
) -> Result<Option<Reduced>> {
    // The second time around it is gone already.
    let mut gone = Vec::new();
    loop {
        let files = Files::read(settings);
        let Accepted::Copy(accepted) = &files.accepted else {
            return Ok(None);
        };
        let root = Root::at(accepted.queue_root.path.clone());
        let known = match root_problems(accepted, settings).first() {
            None => Known::read(&Bridge::of(&root)),
            Some(p) => Err(CqError::refused(format!(
                "the accepted queue root {} {}",
                root.path().display(),
                p.rule
            ))),
        };
        let before = match &known {
            Ok(known) => {
                known.check_followed(accepted)?;
                in_force(accepted, &known.without_removed(accepted))
            }
            Err(_) => Rules::clone(accepted),
        };
        let after = take(&before);
        let saved = save(&files, &after, known.is_ok())?;
        step_done("update.accepted");
        if gone.is_empty() {
            gone = taken_away(&before, &after);
        }
        if let Err(e) = known {
            return Err(CqError::new(
                e.code,
                format!(
                    "the accepted copy is saved without it, so it has no access. But cq does not know that yet: {}",
                    e.message
                ),
            ));
        }
        if let Some(repairs) = publish(None, &saved)? {
            return Ok(Some(Reduced { gone, repairs }));
        }
    }
}

/// Write the stamp of the accepted copy, `own`, into the history in `root`
/// where the one of `other` is. The owner has confirmed that (section 2.6).
/// Before it nothing is in force, because the two differ.
pub fn take_over(root: &Path, other: &CopyId, own: &Stamp) -> Result<()> {
    let bridge = Bridge::of(&Root::at(root.to_owned()));
    bridge.check_not_redirected([bridge.folder(Folder::Tmp)])?;
    bridge.make_durable(&[])?;
    let _lock = locks::aliases(&bridge)?;
    let mut history = Known::read(&bridge)?.history;
    let now = history.accepted.as_ref().map(|s| &s.id);
    // Without one, or with the own one, the next update writes it.
    if now.is_some_and(|id| *id != own.id && id != other) {
        return Err(CqError::refused(
            "a third settings folder manages this queue now. Run accept again",
        ));
    }
    history.accepted = Some(own.clone());
    let path = bridge.names();
    bridge.write(&path, &history).map_err(|e| {
        CqError::error(format!(
            "write {}: {e}. The queue is not taken over yet, so nothing is in force. Run accept again",
            path.display()
        ))
    })?;
    step_done("take-over.history");
    Ok(())
}

/// Mark every computer and session in the alias list of the queue root of
/// `accepted` as removed, because the queue root will be another one. Else
/// `cq` would go on to accept messages for them there, which nobody sends.
/// The history gets those in `accepted` too, because the list may be lost.
///
/// False, and nothing is changed, when the queue is not as it was in `seen`:
/// another settings folder took it over meanwhile, or something was removed
/// with `cq remote clean`.
pub fn leave(accepted: &Rules, seen: &History) -> Result<bool> {
    let bridge = Bridge::of(&Root::at(accepted.queue_root.path.clone()));
    bridge.check_not_redirected([bridge.folder(Folder::Tmp)])?;
    bridge.make_durable(&[])?;
    let _lock = locks::aliases(&bridge)?;
    let mut known = Known::read(&bridge)?;
    if !known.is_as_in(seen) {
        return Ok(false);
    }
    if let Some(old) = &known.list {
        known.history.remove(old, |_, _| true);
    }
    let all = new_list(None, accepted, &known, |_| false);
    known.history.remove(&all, |_, _| true);
    let list = AliasList {
        reserved: known.history.reserved.iter().cloned().collect(),
        outgoing: Vec::new(),
        outgoing_control: Vec::new(),
        ..old_list(&known)
    };
    let failed = |path: &Path, e, left: &str| {
        CqError::error(format!(
            "write {}: {e}. Nothing was accepted, and {left}. Run accept again",
            path.display()
        ))
    };
    let path = bridge.names();
    let may_be = "the remote sessions in the old queue root may be marked as removed already, and then nothing is in force";
    bridge.write(&path, &known.history).map_err(|e| match e.kind() {
        // It has room for all that an update ever wrote.
        io::ErrorKind::FileTooLarge => CqError::error(format!(
            "write {}: {e}. The accepted copy has something new that did not fit there. Nothing was accepted. Put the old queue root back in bridge.toml, take out what is new, and run accept. After that, change the queue root",
            path.display()
        )),
        _ => failed(&path, e, may_be),
    })?;
    step_done("leave.history");
    let path = bridge.remotes();
    bridge
        .write(&path, &list)
        .map_err(|e| failed(&path, e, LEFT))?;
    step_done("leave.list");
    Ok(true)
}

/// Step 2: make `overlap` the accepted copy. When it takes nothing out, write
/// the same content again, because an earlier run may have left it without a
/// flush. Returns what is saved, with its stamp. An error says which content
/// is there.
///
/// The revision rises only when this copy was `compared` with the one that
/// the queue follows, and is about to go into its history. Else an old copy
/// could take removals until it looks as new as the queue expects. It gets a
/// mark instead, and rises at the next save after a comparison.
pub fn save(files: &Files, overlap: &Rules, compared: bool) -> Result<Rules> {
    let path = &files.accepted_path;
    let Accepted::Copy(accepted) = &files.accepted else {
        unreachable!("the overlap is that of two usable files");
    };
    let same = same_access(overlap, accepted);
    let failed = |(e, left)| {
        let result = match left {
            _ if same => "Nothing shows that the last removal in it is saved",
            Left::Old => "It has the old content, so nothing was taken out of it",
            Left::New => "It has the new content, but nothing shows that it is saved",
            Left::Unknown => {
                "Nothing shows which content it has now, so what should be taken out may still have access"
            }
        };
        CqError::error(format!("write {}: {e}. {result}", path.display()))
    };
    if same && !(compared && accepted.uncompared) {
        let folder = path.parent().expect("the path has a folder");
        fsutil::rewrite_durable(path, folder).map_err(|e| failed((e, Left::Old)))?;
        Ok(overlap.clone())
    } else {
        let stamp = overlap.stamp.as_ref();
        let saved = Rules {
            stamp: stamp.map(|s| if compared { s.next() } else { s.clone() }),
            uncompared: !compared,
            ..overlap.clone()
        };
        replace(path, &saved).map_err(failed)?;
        Ok(saved)
    }
}

/// Step 3: write the history and the alias list in the accepted queue root.
/// Returns what it repaired. `None` when `overlap` is not right any more, so
/// that the caller starts again: `cq remote clean` has removed something of
/// it meanwhile, a session on this computer got the name of an alias, or the
/// queue follows another accepted copy.
///
/// `edited` is `None` when `bridge.toml` cannot be used. Then nobody knows
/// what is prepared, and a session here that got the name of an alias is no
/// reason to start again: that alias is left out of the list, unless its name
/// is reserved already.
fn publish(edited: Option<&Rules>, overlap: &Rules) -> Result<Option<Vec<String>>> {
    let root = Root::at(overlap.queue_root.path.clone());
    let bridge = Bridge::of(&root);
    bridge.check_not_redirected([bridge.folder(Folder::Tmp)])?;
    bridge.make_durable(&[])?;
    let _lock = locks::aliases(&bridge)?;
    let mut known = Known::read(&bridge)?;
    let taken = local_aliases(&root, overlap.sessions.keys())?;
    if known.check_followed(overlap).is_err()
        || !same_access(&known.without_removed(overlap), overlap)
        || (edited.is_some() && !taken.is_empty())
    {
        return Ok(None);
    }
    remove_unused(&root, &known.history.reserved)?;
    // When bridge.toml names another queue root, nothing has compared its
    // new aliases with the sessions here. Reserving the name of one would
    // lock it out.
    let local = match edited {
        Some(edited) => local_aliases(&root, edited.sessions.keys())?,
        None => Vec::new(),
    };
    let listed = without(overlap, |alias| {
        taken.iter().any(|name| *name == alias) && !known.history.reserved.contains(alias)
    });

    let list = new_list(edited, &listed, &known, |alias| {
        local.iter().any(|name| *name == alias)
    });
    if let Some(old) = &known.list {
        let now = registrations(&list);
        known.history.remove(old, |_, r| !now.contains(r));
    }
    known.history.add(&list);
    known.history.accepted = overlap.stamp.clone();
    let list = AliasList {
        reserved: known.history.reserved.iter().cloned().collect(),
        ..list
    };
    let failed = |path: &Path, e| {
        CqError::error(format!(
            "write {}: {e}. The removals are saved, but cq may not know of the last change yet",
            path.display()
        ))
    };
    let path = bridge.names();
    known.history.check_room(&list).map_err(|e| {
        let new = new_names(known.list.as_ref(), &list);
        failed(&path, io::Error::new(e.kind(), format!("{e}. {new}")))
    })?;
    bridge
        .write(&path, &known.history)
        .map_err(|e| failed(&path, e))?;
    step_done("update.history");
    let path = bridge.remotes();
    bridge.write(&path, &list).map_err(|e| failed(&path, e))?;
    step_done("update.list");
    Ok(Some(known.repairs))
}

/// Remove the unused inbox of each name in `reserved`. The caller has the
/// lock of the alias list, so no command of `cq` is about to use one. One
/// that stays does no harm.
fn remove_unused(root: &Root, reserved: &BTreeSet<String>) -> Result<()> {
    let members = members::all_names(root)?;
    let mut names = fsutil::folders(&root.path().join("inbox"));
    names.retain(|name| reserved.contains(name) && !members.contains(name));
    for name in names {
        if is_unused(root, &name).unwrap_or(false) {
            // Only when it is still empty.
            let _ = fs::remove_dir(root.inbox(&name));
        }
    }
    Ok(())
}

fn registrations(list: &AliasList) -> BTreeSet<&Registration> {
    let computers = list.computers.values().map(|c| &c.registration);
    let aliases = list.aliases.values().map(|a| &a.registration);
    computers.chain(aliases).flatten().collect()
}

/// What `list` has that `old` did not have, for the error of a full history.
/// Without the old one, only what is prepared is known to be new.
fn new_names(old: Option<&AliasList>, list: &AliasList) -> String {
    let entries = |list: &AliasList| -> BTreeMap<String, (State, Option<Registration>)> {
        let computers = list.computers.iter();
        let computers = computers.map(|(n, c)| (n.to_string(), (c.state, c.registration.clone())));
        let aliases = list.aliases.iter();
        let aliases = aliases.map(|(n, a)| (n.clone(), (a.state, a.registration.clone())));
        computers.chain(aliases).collect()
    };
    let before = old.map(entries);
    let mut new = entries(list);
    new.retain(|name, now| match &before {
        _ if now.0 == State::Removed => false,
        // What was prepared had room already.
        Some(old) => old
            .get(name)
            .is_none_or(|was| was.0 != State::Prepared && was != now),
        None => now.0 == State::Prepared,
    });
    let names: Vec<String> = new.into_keys().collect();
    format!("New here are: {}", line_text(&names.join(", "), 300))
}

/// `rules` without the sessions that are `hidden`, and without their rules.
fn without(rules: &Rules, hidden: impl Fn(&str) -> bool) -> Rules {
    let mut rest = rules.clone();
    rest.sessions.retain(|alias, _| !hidden(alias));
    in_force(rules, &rest)
}

/// The old alias list with everything removed. A damaged or lost one gives an
/// empty list: its names are in the history.
fn old_list(known: &Known) -> AliasList {
    let mut list = known.list.clone().unwrap_or_else(|| AliasList {
        format: FORMATS[0],
        written_by: String::new(),
        reserved: Vec::new(),
        computers: BTreeMap::new(),
        aliases: BTreeMap::new(),
        outgoing: Vec::new(),
        outgoing_control: Vec::new(),
    });
    THIS_BRIDGE.clone_into(&mut list.written_by);
    let computers = list.computers.values_mut();
    computers.for_each(|c| c.state = State::Removed);
    let aliases = list.aliases.values_mut();
    aliases.for_each(|a| a.state = State::Removed);
    list
}

/// The alias list for `in_force`. What only `bridge.toml` has is prepared,
/// but for a name that `is_local`. What only the old list has is removed.
/// Without `edited`, what was prepared in the old list stays prepared.
fn new_list(
    edited: Option<&Rules>,
    in_force: &Rules,
    known: &Known,
    is_local: impl Fn(&str) -> bool,
) -> AliasList {
    let AliasList {
        mut computers,
        mut aliases,
        ..
    } = old_list(known);
    if let (None, Some(old)) = (edited, &known.list) {
        let prepared = |state| state == State::Prepared;
        let old_computers = old.computers.iter().filter(|(_, c)| prepared(c.state));
        computers.extend(old_computers.map(|(name, c)| (name.clone(), c.clone())));
        let old_aliases = old.aliases.iter().filter(|(_, a)| prepared(a.state));
        aliases.extend(old_aliases.map(|(alias, a)| (alias.clone(), a.clone())));
    }
    // Those in force last, so that they replace the prepared ones.
    let edited = edited.map(|rules| (rules, State::Prepared));
    for (rules, state) in edited.into_iter().chain([(in_force, State::Active)]) {
        let active = state == State::Active;
        for (name, c) in &rules.computers {
            let listed = Listed {
                registration: c.registration.clone().filter(|_| active),
                state,
                expire_hours: c.limits.expire_hours.into(),
                max_waiting: c.limits.max_waiting.into(),
            };
            computers.insert(name.clone(), listed);
        }
        let sessions = rules.sessions.iter();
        for (alias, s) in sessions.filter(|(alias, _)| active || !is_local(alias)) {
            let listed = Alias {
                computer: s.computer.clone(),
                registration: s.registration.clone().filter(|_| active),
                remote_name: s.remote_name.clone(),
                state,
            };
            aliases.insert(alias.clone(), listed);
        }
    }
    let mut reserved = known.history.reserved.clone();
    reserved.extend(aliases.keys().cloned());

    // A rule for a local session with the name of an old alias stays out:
    // no session here can use that name.
    let usable = |from: &String| !in_force.is_alias(from) && !reserved.contains(from);
    let outgoing = in_force.allow.iter().filter(|r| usable(&r.from));
    let outgoing = outgoing
        .map(|r| MessageRule {
            from: r.from.clone(),
            to: r.to.clone(),
            types: r.types.clone(),
        })
        .collect();
    let control = in_force.control.iter().filter(|r| usable(&r.from));
    let outgoing_control = control
        .map(|r| ControlRule {
            from: r.from.clone(),
            command: r.command,
            target: r.target.clone(),
        })
        .collect();
    AliasList {
        format: FORMATS[0],
        written_by: THIS_BRIDGE.to_owned(),
        reserved: reserved.into_iter().collect(),
        computers,
        aliases,
        outgoing,
        outgoing_control,
    }
}

#[cfg(test)]
pub(crate) mod tests;
