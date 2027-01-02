//! `cq-bridge doctor` (`docs/BRIDGE.md`, section 13): check the whole setup,
//! and say how to fix what is wrong.
//!
//! It only reads. It writes no file, and with a running bridge it opens no
//! connection: then `state.json` has the answers. Without one it makes the
//! test connections itself. A check that cannot be done says so, and is never
//! shown as passed.

mod firewall;
mod network;
mod program;
mod queue;

use std::collections::BTreeSet;
use std::ffi::OsString;
use std::io;
use std::path::{Path, PathBuf};

use cq::bridge::aliases;
use cq::bridge::values::ComputerName;
use cq::check::{Report, Status};
use cq::doctor::first_on_path;
use cq::error::{CqError, Result, exit};
use cq::private::{self, PrivateError};
use cq::root::{self, Root, Source};
use cq::{platform, remote};

pub use queue::older;

use crate::accepted::same_access;
use crate::check::{self, ACCEPT};
use crate::files::{Accepted, EDITED, Files, outside, trouble};
use crate::folders::roots;
use crate::init::private_addresses;
use crate::keys::{self, CURRENT, KeyFile, NEXT, Unusable};
use crate::rules::Rules;
use crate::state::State;
use crate::status::{self, Said, Unknown};
use crate::update::NOT_SAVED;
use crate::values::Address;

/// What the checks know about this computer, so that the tests can give their
/// own answers.
pub struct Facts {
    /// The queue root of `cq`, and where it comes from.
    own: (Option<PathBuf>, Source),
    /// This program.
    exe: Option<PathBuf>,
    /// What `cq` is on `PATH`.
    cq: Installed,
    /// The addresses of this computer that `bridge.toml` can have.
    addresses: std::result::Result<Vec<String>, String>,
    firewall: firewall::Found,
}

enum Installed {
    Missing,
    /// It does not say its version, and why.
    Silent(PathBuf, String),
    Known {
        path: PathBuf,
        /// One line.
        version: String,
        /// Those of the bridge files that it supports.
        formats: Vec<u64>,
    },
}

impl Installed {
    fn find(path: Option<OsString>) -> Self {
        let Some(path) = path.and_then(|path| first_on_path(&path)) else {
            return Self::Missing;
        };
        match program::output(&path, &["--version"]) {
            Ok(text) => Self::Known {
                version: status::safe(text.lines().next().unwrap_or_default()),
                formats: aliases::formats_of_version(&text),
                path,
            },
            Err(why) => Self::Silent(path, why),
        }
    }
}

impl Facts {
    /// Of this computer, now.
    pub fn find() -> Self {
        let exe = std::env::current_exe().ok();
        let addresses = platform::local_addresses();
        Self {
            own: root::locate(),
            cq: Installed::find(std::env::var_os("PATH")),
            addresses: addresses
                .map(|all| private_addresses(&all))
                .map_err(|e| e.to_string()),
            firewall: firewall::Found::read(exe.as_deref()),
            exe,
        }
    }
}

/// For a check that needs a rules file.
const REPAIR: &str = "first do what the lines under Rules say, then run cq-bridge doctor again";
/// More addresses of this computer than this are not shown.
const ADDRESSES_MAX: usize = 6;

/// The checks of `only` one remote computer, or of all.
struct Scope<'a> {
    only: Option<&'a ComputerName>,
}

impl Scope<'_> {
    fn has(&self, name: &str) -> bool {
        self.only.is_none_or(|only| only.as_str() == name)
    }
}

/// Run every check. An `only` that nothing here knows gives exit 6.
pub fn run(settings: &Path, facts: &Facts, only: Option<&ComputerName>) -> Result<Report> {
    let files = Files::read(settings);
    let root = queue_root(&files);
    let troubles = root.as_ref().map(remote::troubles).unwrap_or_default();
    if let Some(name) = only
        && files.edited.is_ok()
        && !rules_of(&files).any(|r| r.computers.contains_key(name))
        && !troubles.computers.contains_key(name)
    {
        return Err(CqError::new(
            exit::NOT_FOUND,
            format!("{name} is not registered. To see the computers: cq-bridge computer list"),
        ));
    }
    let scope = Scope { only };
    let running = running(&files, facts);
    let state = running.as_ref().and_then(|at| at.1.as_ref().ok());
    // An older one says nothing about now.
    let state = state.filter(|s| status::old(s).is_none());

    let mut r = Report::new("cq-bridge doctor", env!("CARGO_PKG_VERSION"));
    r.group("Settings folder");
    settings_folder(&mut r, settings, &files, facts);
    let name = own_name(&files);
    let key = key(&mut r, settings, &name);
    r.group("Rules");
    rules(&mut r, &files, running.is_some(), state);
    r.group("This computer");
    listen_addresses(&mut r, &files, facts);
    firewall::check(&mut r, &files, facts);
    r.group("Queue");
    queue::check(&mut r, root.as_ref(), &files, facts);
    queue::stuck(
        &mut r,
        root.as_ref(),
        &troubles,
        &files,
        running.is_some(),
        &scope,
    );
    r.group("Bridge");
    match &running {
        Some((at, said)) => network::running(&mut r, at, said, &files, &scope),
        None => network::stopped(&mut r, &files, key, &scope),
    }
    Ok(r)
}

/// The bridge that runs for one of the queues here. When nobody can tell
/// whether one does, no test may disturb it.
fn running(files: &Files, facts: &Facts) -> Option<(PathBuf, Said)> {
    let places = status::places(files, facts.own.0.as_deref());
    let first = places.first().cloned().unwrap_or_default();
    match status::find(places) {
        Ok(found) => found,
        Err(e) => Some((
            first,
            Err(Unknown {
                why: format!("nobody can tell whether it works: {}", e.message),
                is_new: false,
            }),
        )),
    }
}

/// Those of both files, as far as they can be read. That of `bridge.toml`
/// comes first.
fn rules_of(files: &Files) -> impl Iterator<Item = &Rules> {
    let accepted = match &files.accepted {
        Accepted::Copy(rules) => Some(&**rules),
        _ => None,
    };
    files.edited.as_ref().ok().into_iter().chain(accepted)
}

/// The queue that the bridge works for, or will work for after `accept`.
fn queue_root(files: &Files) -> Option<Root> {
    let path = match &files.accepted {
        Accepted::Copy(rules) => Some(&rules.queue_root.path),
        _ => files.edited.as_ref().ok().map(|r| &r.queue_root.path),
    };
    path.map(|path| Root::at(path.clone()))
}

// --- the settings folder and the keys ---

fn settings_folder(r: &mut Report, settings: &Path, files: &Files, facts: &Facts) {
    const ID: &str = "settings.folder";
    let shown = settings.display();
    if !settings.is_dir() {
        r.fail(
            ID,
            None,
            format!("{shown} does not exist, or is no folder"),
            "if the files are somewhere else, set CQ_CONFIG_DIR to that folder. Else cq-bridge init makes it",
        );
        return;
    }
    for root in roots(files, facts.own.0.as_deref()) {
        if let Err(why) = outside(settings, &root) {
            r.fail(
                ID,
                None,
                why,
                "move the settings folder out of the queue root: every session can write there",
            );
            return;
        }
    }
    let state = settings.join("state");
    let places = [
        settings.to_owned(),
        settings.join(EDITED),
        state.join("bridge"),
        state,
        files.accepted_path.clone(),
    ];
    // Nobody else gets at what is in a folder that is closed to them. On
    // Windows they do, when the file itself lets them.
    let is_closed = cfg!(unix)
        && settings
            .canonicalize()
            .is_ok_and(|real| private::check_dir(&real).is_ok());
    // Most of the time a file has the access rights of its folder. Then the
    // folder alone is said.
    let mut told = BTreeSet::new();
    for path in places.iter().filter(|p| p.symlink_metadata().is_ok()) {
        if is_closed && !leads_out(path, settings) {
            continue;
        }
        let found = private::others_can_write(path);
        if let Some((why, detail, fix)) = write_access(path, settings, found)
            && told.insert(why)
        {
            r.warn(ID, None, detail, fix);
        }
    }
    if told.is_empty() {
        r.ok(ID, None, format!("only you can change {shown}"));
    }
}

/// Whether `path` is a link to something that is not in the settings folder.
fn leads_out(path: &Path, settings: &Path) -> bool {
    match (path.canonicalize(), settings.canonicalize()) {
        (Ok(path), Ok(settings)) => !path.starts_with(settings),
        _ => true,
    }
}

/// Why somebody else can change `path`, or nobody can tell, with the text and
/// the fix.
fn write_access(
    path: &Path,
    settings: &Path,
    found: io::Result<Option<String>>,
) -> Option<(String, String, String)> {
    let shown = path.display();
    match found {
        Ok(None) => None,
        Ok(Some(why)) => {
            let fix = if cfg!(windows) {
                format!(
                    "in the Properties of {shown}, under Security, take the right to change it away from everybody but you, SYSTEM and Administrators, also for what is in it"
                )
            } else if leads_out(path, settings) {
                format!(
                    "{shown} leads out of the settings folder. Put the file or folder itself there, in place of the link"
                )
            } else {
                // The access rights of a file come back when it is written
                // again, but nobody else gets at it then.
                let settings = for_shell(&settings.to_string_lossy());
                // On a Mac an access list stays when the mode changes.
                let list = if cfg!(target_os = "macos") {
                    format!("chmod -N {settings}, then ")
                } else {
                    String::new()
                };
                format!(
                    "let only yourself into the settings folder: {list}chmod 700 {settings}. If it belongs to somebody else, first: sudo chown -R \"$(id -un)\" {settings}"
                )
            };
            let detail = format!(
                "another user can change {shown}: {why}. Who can change the rules can give access"
            );
            Some((why, detail, fix))
        }
        Err(e) => Some((
            e.to_string(),
            format!("cannot tell who can change {shown}: {e}"),
            format!(
                "make sure that {shown} is a real file or folder that you can open, on a disk that keeps access rights (FAT and exFAT keep none). Then run cq-bridge doctor again"
            ),
        )),
    }
}

/// `text` as one word of a command for a shell of Unix.
fn for_shell(text: &str) -> String {
    format!("'{}'", text.replace('\'', r"'\''"))
}

/// The key of this computer, when it can be used.
fn key(r: &mut Report, settings: &Path, name: &str) -> Option<KeyFile> {
    const ACCESS: &str = "key.access";
    const MATCH: &str = "key.match";
    let folder = settings.join(keys::FOLDER);
    let access = |r: &mut Report, e: PrivateError| {
        match e {
        PrivateError::Open(why) => r.fail(
            ACCESS,
            None,
            why,
            "cq-bridge key protect. If somebody may have read or replaced the key, change it after that: cq-bridge key new",
        ),
        PrivateError::Unfit(why) => r.fail(
            ACCESS,
            None,
            why,
            "the keys must be real files of yours, in a real folder. cq-bridge key protect cannot repair that",
        ),
        PrivateError::Io(e) => r.fail(
            ACCESS,
            None,
            format!("the keys in {} cannot be read: {e}", folder.display()),
            "give your own user access to the folder and to the files in it",
        ),
    }
    };
    let path = folder.join(CURRENT);
    let current = match KeyFile::look(settings, CURRENT) {
        Ok(Some(key)) => {
            r.ok(ACCESS, None, "only you have access to the key");
            r.ok(
                MATCH,
                None,
                format!(
                    "the key and the certificate belong together. The fingerprint of this computer: {}",
                    key.fingerprint
                ),
            );
            Some(key)
        }
        Ok(None) => {
            r.fail(
                MATCH,
                None,
                format!("{} does not exist", path.display()),
                keys::how_to_get(settings, false),
            );
            None
        }
        Err(Unusable::Content(why)) => {
            r.ok(ACCESS, None, "only you have access to the key");
            r.fail(
                MATCH,
                None,
                format!("{} {why}", path.display()),
                keys::instead_of(settings, CURRENT),
            );
            None
        }
        Err(Unusable::Access(e)) => {
            access(r, e);
            r.warn(
                MATCH,
                None,
                "whether the key and its certificate belong together was not checked, because the key was not read",
                "first repair who has access to the keys, then run cq-bridge doctor again",
            );
            // What is wrong with the folder would be said twice.
            return None;
        }
    };
    match KeyFile::look(settings, NEXT) {
        Ok(None) => {}
        Ok(Some(next)) => {
            r.warn(
                MATCH,
                Some("next key"),
                format!("a next key waits: {}", next.fingerprint),
                format!(
                    "on each other computer: cq-bridge computer key {name} --add {}, and the owner runs cq-bridge accept there. Then here: cq-bridge key use",
                    next.fingerprint
                ),
            );
        }
        Err(Unusable::Content(why)) => r.warn(
            MATCH,
            Some("next key"),
            format!("{} {why}", folder.join(NEXT).display()),
            keys::instead_of(settings, NEXT),
        ),
        Err(Unusable::Access(e)) => access(r, e),
    }
    current
}

/// How the other computers call this one.
fn own_name(files: &Files) -> String {
    let name = rules_of(files).next().map(|r| r.name.to_string());
    name.unwrap_or_else(|| "NAME".to_owned())
}

// --- the rules ---

fn rules(r: &mut Report, files: &Files, is_running: bool, state: Option<&State>) {
    let is_missing = matches!(files.accepted, Accepted::Missing);
    for c in check::report(files).checks() {
        let subject = c.subject.as_deref();
        let fix = c.fix.as_deref().unwrap_or_default();
        match (c.id, c.status) {
            // `check` shows each rule and each change.
            ("setting.waiting" | "rule.in-force" | "rule.waiting", _) => {}
            // One line for a computer without an accepted copy.
            ("rules.accepted" | "rules.waiting", _) if is_missing => {}
            (id, Status::Ok) => r.ok(id, subject, &c.detail),
            (id, Status::Warn) => r.warn(id, subject, &c.detail, fix),
            (id, Status::Fail) => r.fail(id, subject, &c.detail, fix),
        }
    }
    const WAITING: &str = "rules.waiting";
    if is_missing {
        let detail = match check::waiting(files) {
            0 => "nothing was ever accepted, so nothing is in force".to_owned(),
            n => {
                format!("nothing was ever accepted, so nothing is in force. Prepared changes: {n}")
            }
        };
        let fix = if files.edited.is_ok() {
            ACCEPT
        } else {
            "first repair bridge.toml, and then the owner runs cq-bridge accept in a terminal"
        };
        r.fail(WAITING, None, detail, fix);
    } else if files.edited.is_ok() && check::waiting(files) == 0 {
        r.ok(WAITING, None, "no change waits for accept");
    }
    saved(r, files, is_running, state);
}

fn saved(r: &mut Report, files: &Files, is_running: bool, state: Option<&State>) {
    const ID: &str = "rules.saved";
    if let Some(state) = state {
        if state.rules.removal_not_saved {
            r.fail(
                ID,
                None,
                NOT_SAVED,
                "look for a full disk and for access rights of the settings folder. The bridge tries it again by itself",
            );
        } else {
            r.ok(ID, None, "no removal waits to be saved");
        }
        return;
    }
    // Then the running bridge knows more than the files.
    if is_running {
        return;
    }
    if let (Accepted::Copy(accepted), Some(overlap)) = (&files.accepted, &files.overlap)
        && !same_access(overlap, accepted)
    {
        r.warn(
            ID,
            None,
            format!("{EDITED} holds less than the accepted copy, and that is not saved there"),
            "start the bridge, which saves it, or use the command for the removal. Until then, do not put the old text back",
        );
    }
}

// --- this computer ---

fn listen_addresses(r: &mut Report, files: &Files, facts: &Facts) {
    const ID: &str = "listen.address";
    let Some(rules) = rules_of(files).next() else {
        r.warn(
            ID,
            None,
            "the addresses of this computer were not checked, because no rules file can be read",
            REPAIR,
        );
        return;
    };
    let mut all: Vec<&Address> = rules.listen.addresses.iter().collect();
    // One that `bridge.toml` has no more is still in use until it is read.
    let in_force = files.in_force.iter().flat_map(|r| &r.listen.addresses);
    all.extend(in_force.filter(|a| !rules.listen.addresses.contains(a)));
    for address in all {
        let text = address.to_string();
        if address.is_loopback() {
            r.ok(ID, Some(&text), "is for this computer only");
            continue;
        }
        let here = match &facts.addresses {
            Ok(here) => here,
            Err(e) => {
                r.warn(
                    ID,
                    Some(&text),
                    format!("the addresses of this computer cannot be listed: {e}"),
                    "compare it with what ipconfig (Windows) or ifconfig (macOS, Linux) shows",
                );
                continue;
            }
        };
        if here.contains(&text) {
            r.ok(ID, Some(&text), "is an address of this computer");
            continue;
        }
        let have = match here.as_slice() {
            [] => "It has no address that the bridge can use".to_owned(),
            here => {
                let shown = &here[..here.len().min(ADDRESSES_MAX)];
                let more = match here.len() - shown.len() {
                    0 => String::new(),
                    n => format!(" and {n} more"),
                };
                format!("It has {}{more}", shown.join(", "))
            }
        };
        r.fail(
            ID,
            Some(&text),
            format!("is not an address of this computer now. {have}"),
            format!(
                "if the network is off, connect it. If the address has changed: cq-bridge listen --add NEW, then cq-bridge listen --remove {text}, and {ACCEPT}. Each other computer needs the new one too: cq-bridge computer address {} --add NEW there, and accept",
                rules.name
            ),
        );
    }
}

/// Why nothing is in force, when that is so.
fn nothing_in_force(files: &Files) -> Option<String> {
    if files.in_force.is_some() {
        return None;
    }
    let root = queue_root(files).unwrap_or_else(|| Root::at(PathBuf::new()));
    let why = files.usable(&root).err();
    Some(match (&files.edited, why) {
        (_, Some(why)) => why,
        (Err(problems), None) => trouble(problems).0,
        (Ok(_), None) => "nothing is in force".to_owned(),
    })
}

#[cfg(test)]
mod tests;
