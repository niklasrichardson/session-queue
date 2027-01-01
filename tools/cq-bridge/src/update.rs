//! The steps with which `run`, `accept` and every command that changes a
//! rules file start (`docs/BRIDGE.md`, section 2.5): read both files, save
//! what was taken out of `bridge.toml`, and bring the alias list up to date.
//!
//! Each step is durable before the next one starts, so a crash or a power
//! cut between two of them leaves less access, never more: the accepted copy
//! first, then the history of reserved names, then the alias list. The next
//! run does all of them again, because what it finds may not be durable.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use cq::bridge::aliases::{
    Alias, AliasList, Computer as Listed, ControlRule, FORMATS, MessageRule, State,
};
use cq::bridge::values::Registration;
use cq::bridge::{Bridge, Folder, locks};
use cq::error::{CqError, Result};
use cq::fsutil::{self, step_done};
use cq::root::Root;

use crate::accepted::{same_access, write};
use crate::aliases::{Known, THIS_BRIDGE};
use crate::files::{Accepted, Files, local_aliases};
use crate::folders::Folders;
use crate::rules::Rules;

/// What `status` and `doctor` say too (section 2.5).
pub const NOT_SAVED: &str =
    "A removal is not saved yet. Do not restart the bridge or put the old text back until it is.";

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
/// again. Exit 5: the alias list and its history cannot be used or repaired.
pub fn update(settings: &Path, _lock: &Folders) -> Result<Files> {
    loop {
        let mut files = Files::read(settings);
        let (Ok(edited), Some(overlap)) = (&files.edited, &files.overlap) else {
            return Ok(files);
        };
        save(&files, overlap)?;
        step_done("update.accepted");
        if files.accepted_root.is_empty() {
            if let Some(e) = files.unknown_removals {
                return Err(e);
            }
            if !publish(edited, overlap)? {
                continue;
            }
        }
        files.accepted = Accepted::Copy(Box::new(overlap.clone()));
        return Ok(files);
    }
}

/// Step 2: make `overlap` the accepted copy. When it takes nothing out, write
/// the same content again, because an earlier run may have left it without a
/// flush.
fn save(files: &Files, overlap: &Rules) -> Result<()> {
    let path = &files.accepted_path;
    let Accepted::Copy(accepted) = &files.accepted else {
        unreachable!("the overlap is that of two usable files");
    };
    let failed = |e, problem: &str| {
        CqError::error(format!(
            "write {}: {e}. {problem} Nothing is in force now",
            path.display()
        ))
    };
    if same_access(overlap, accepted) {
        let folder = path.parent().expect("the path has a folder");
        fsutil::rewrite_durable(path, folder)
            .map_err(|e| failed(e, "Nothing shows that the last removal in it is saved."))?;
        Ok(())
    } else {
        write(path, overlap).map_err(|e| failed(e, NOT_SAVED))
    }
}

/// Step 3: write the history and the alias list in the accepted queue root.
/// False when `overlap` has something that is not right any more, so that
/// the caller starts again: `cq remote clean` has removed it meanwhile, or a
/// session on this computer got the name of an alias.
fn publish(edited: &Rules, overlap: &Rules) -> Result<bool> {
    let root = Root::at(overlap.queue_root.path.clone());
    let bridge = Bridge::of(&root);
    bridge.check_not_redirected([bridge.folder(Folder::Tmp)])?;
    bridge.make_durable(&[])?;
    let _lock = locks::aliases(&bridge)?;
    let mut known = Known::read(&bridge)?;
    if !same_access(&known.without_removed(overlap), overlap)
        || !local_aliases(&root, overlap.sessions.keys())?.is_empty()
    {
        return Ok(false);
    }
    // When bridge.toml names another queue root, nothing has compared its
    // new aliases with the sessions here. Reserving the name of one would
    // lock it out.
    let local = local_aliases(&root, edited.sessions.keys())?;

    let list = new_list(edited, overlap, &known, |alias| {
        local.iter().any(|name| *name == alias)
    });
    if let Some(old) = &known.list {
        let now = registrations(&list);
        let gone = registrations(old).into_iter().filter(|r| !now.contains(r));
        known.history.removed.extend(gone.cloned());
    }
    known.history.add(&list);
    let list = AliasList {
        reserved: known.history.reserved.iter().cloned().collect(),
        ..list
    };
    let failed = |path: &Path, e| {
        CqError::error(format!(
            "write {}: {e}. The removals are saved, but cq may not know of the last change yet. Nothing is in force now",
            path.display()
        ))
    };
    let path = bridge.names();
    bridge
        .write(&path, &known.history)
        .map_err(|e| failed(&path, e))?;
    step_done("update.history");
    let path = bridge.remotes();
    bridge.write(&path, &list).map_err(|e| failed(&path, e))?;
    step_done("update.list");
    Ok(true)
}

fn registrations(list: &AliasList) -> BTreeSet<&Registration> {
    let computers = list.computers.values().map(|c| &c.registration);
    let aliases = list.aliases.values().map(|a| &a.registration);
    computers.chain(aliases).flatten().collect()
}

/// The alias list for `in_force`. What only `bridge.toml` has is prepared,
/// but for a name that `is_local`. What only the old list has is removed. A
/// damaged list gives nothing here: its names are in the history.
fn new_list(
    edited: &Rules,
    in_force: &Rules,
    known: &Known,
    is_local: impl Fn(&str) -> bool,
) -> AliasList {
    let mut computers = BTreeMap::new();
    let mut aliases = BTreeMap::new();
    if let Some(old) = &known.list {
        computers = old.computers.clone();
        aliases = old.aliases.clone();
        computers
            .values_mut()
            .for_each(|c| c.state = State::Removed);
        aliases.values_mut().for_each(|a| a.state = State::Removed);
    }
    // Those in force last, so that they replace the prepared ones.
    for (rules, state) in [(edited, State::Prepared), (in_force, State::Active)] {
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
mod tests;
