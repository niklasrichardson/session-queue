//! The two rules files on the disk, and what is in force because of them.
//! The own keys are read too, to refuse them as the key of another computer,
//! and the alias list of the queue, to leave out what was removed there.
//! Nothing here writes or takes a lock: a reader sees the old or the new
//! content of each file, and every mix of the two allows only what both
//! allow.

use std::collections::BTreeSet;
use std::io;
use std::path::{Path, PathBuf};

use cq::bridge::Bridge;
use cq::bridge::names::{Aliases, is_unused};
use cq::error::{CqError, Result as CqResult};
use cq::root::Root;
use cq::{fsutil, members, settings_dir};

use crate::aliases::Known;
use crate::rules::{File, MAX_BYTES, NETWORK_PATH, Problem, Rules, looks_local, parse};
use crate::{force, keys};

pub const EDITED: &str = "bridge.toml";
/// What is wrong with a `bridge.toml` that is not there.
const MISSING: &str = "does not exist";
/// `status` says it too.
pub const NOTHING_ACCEPTED: &str = "nothing is accepted yet";
const MOVED: &str =
    "the accepted queue root is another one now. It counts after a restart of cq-bridge run";

/// The accepted copy.
pub enum Accepted {
    /// Nothing was ever accepted.
    Missing,
    Unusable(Vec<Problem>),
    Copy(Box<Rules>),
}

/// Both files, read once.
pub struct Files {
    pub edited_path: PathBuf,
    pub accepted_path: PathBuf,
    pub edited: Result<Rules, Vec<Problem>>,
    /// The content of `bridge.toml`, empty when it cannot be read.
    pub edited_bytes: Vec<u8>,
    pub accepted: Accepted,
    /// The same of the accepted copy.
    pub accepted_bytes: Vec<u8>,
    /// What is wrong with the accepted queue root, when `bridge.toml` names
    /// another one.
    pub accepted_root: Vec<Problem>,
    /// Why nobody can tell what was removed from the alias list of the
    /// accepted queue root. Then nothing is in force.
    pub unknown_removals: Option<CqError>,
    /// Why the accepted copy is not the one that its queue follows: it is
    /// another one, or an older one. Then nothing is in force, and it stays
    /// as it is.
    pub not_followed: Option<CqError>,
    /// Every name that is or was one of a remote session in the accepted
    /// queue root, as far as it is known.
    pub reserved: BTreeSet<String>,
    /// What both files have, without what is known as removed. `None` when
    /// one of them cannot be used.
    pub overlap: Option<Rules>,
    /// The overlap, or `None` when nothing is in force.
    pub in_force: Option<Rules>,
}

impl Files {
    /// Read both files in the settings folder.
    pub fn read(settings: &Path) -> Self {
        let edited_path = settings.join(EDITED);
        let accepted_path = settings.join("state").join("bridge").join("accepted.toml");
        let mut edited_bytes = Vec::new();
        let mut accepted_bytes = Vec::new();
        let mut edited = match read(&edited_path) {
            Ok(Some(bytes)) => {
                edited_bytes = bytes;
                in_place(&edited_bytes, settings)
            }
            Ok(None) => Err(vec![Problem::file(MISSING)]),
            Err(p) => Err(vec![p]),
        };
        let mut accepted = match read(&accepted_path) {
            Ok(Some(bytes)) => {
                accepted_bytes = bytes;
                match parse(&accepted_bytes, File::Accepted) {
                    Ok(rules) => Accepted::Copy(Box::new(rules)),
                    Err(problems) => Accepted::Unusable(problems),
                }
            }
            Ok(None) => Accepted::Missing,
            Err(p) => Accepted::Unusable(vec![p]),
        };
        // Each file must be outside both queue roots, by its own path: a
        // link below the settings folder can lead into one.
        let mut roots = Vec::new();
        if let Ok(rules) = &edited {
            roots.push(rules.queue_root.path.clone());
        }
        if let Accepted::Copy(rules) = &accepted {
            roots.push(rules.queue_root.path.clone());
        }
        edited = edited.and_then(|rules| safe(rules, &edited_path, &roots, settings));
        // Also when there is no copy, because a link to nothing is no
        // absent file.
        if !matches!(accepted, Accepted::Unusable(_))
            && let Some(problems) = inside(&accepted_path, &roots)
        {
            accepted = Accepted::Unusable(problems);
        }
        let mut accepted_root = Vec::new();
        let mut unknown_removals = None;
        let mut not_followed = None;
        let mut reserved = BTreeSet::new();
        let mut overlap = None;
        if let (Ok(edited), Accepted::Copy(accepted)) = (&edited, &accepted) {
            let mut rules = force::in_force(edited, accepted);
            let elsewhere = rules.queue_root.path != edited.queue_root.path;
            if elsewhere {
                accepted_root = root_problems(&rules, settings);
            }
            if accepted_root.is_empty() {
                let root = Root::at(rules.queue_root.path.clone());
                match Known::read(&Bridge::of(&root)) {
                    Ok(known) => {
                        not_followed = known.check_followed(accepted).err();
                        rules = force::in_force(edited, &known.without_removed(accepted));
                        if elsewhere {
                            accepted_root = alias_problems(&rules, &root);
                        }
                        reserved = known.history.reserved;
                    }
                    Err(e) => unknown_removals = Some(e),
                }
            }
            overlap = not_followed.is_none().then_some(rules);
        }
        let usable = accepted_root.is_empty() && unknown_removals.is_none();
        let in_force = overlap.clone().filter(|_| usable);
        Self {
            edited_path,
            accepted_path,
            edited,
            edited_bytes,
            accepted,
            accepted_bytes,
            accepted_root,
            unknown_removals,
            not_followed,
            reserved,
            overlap,
            in_force,
        }
    }

    /// There is no `bridge.toml`.
    pub fn is_edited_missing(&self) -> bool {
        matches!(&self.edited, Err(problems) if problems[0].rule == MISSING)
    }

    /// The accepted queue root is another one than `root`.
    pub fn is_elsewhere(&self, root: &Root) -> bool {
        match &self.accepted {
            Accepted::Copy(rules) => rules.queue_root.path != root.path(),
            _ => false,
        }
    }

    /// What is in force for a bridge that runs for the queue in `root`, or why
    /// nothing is.
    pub fn usable(&self, root: &Root) -> Result<Rules, String> {
        match &self.accepted {
            Accepted::Missing => return Err(NOTHING_ACCEPTED.to_owned()),
            Accepted::Unusable(problems) => return Err(unusable(problems)),
            Accepted::Copy(_) if self.is_elsewhere(root) => return Err(MOVED.to_owned()),
            Accepted::Copy(_) => {}
        }
        if let Err(problems) = &self.edited {
            return Err(trouble(problems).0);
        }
        if let Some(e) = self
            .not_followed
            .as_ref()
            .or(self.unknown_removals.as_ref())
        {
            return Err(e.message.clone());
        }
        if let Some(p) = self.accepted_root.first() {
            return Err(format!("the accepted queue root {}", p.rule));
        }
        Ok(self.in_force.clone().expect("nothing is against it"))
    }
}

/// What is wrong with the accepted copy. Without the content, because it goes
/// into the log.
pub fn unusable(problems: &[Problem]) -> String {
    match problems[0].line {
        Some(n) => format!("the accepted copy has an error in line {n}"),
        None => format!("the accepted copy cannot be used ({})", problems[0]),
    }
}

/// The rules in the `bytes` of `bridge.toml`, where the disk allows them.
fn in_place(bytes: &[u8], settings: &Path) -> Result<Rules, Vec<Problem>> {
    let rules = parse(bytes, File::Edited)?;
    let problems = place_problems(&rules, settings);
    if problems.is_empty() {
        Ok(rules)
    } else {
        Err(problems)
    }
}

/// The last two checks of `bridge.toml`: it is outside the queue `roots`, and
/// no other computer has a key of this one.
fn safe(
    rules: Rules,
    path: &Path,
    roots: &[PathBuf],
    settings: &Path,
) -> Result<Rules, Vec<Problem>> {
    if let Some(problems) = inside(path, roots) {
        return Err(problems);
    }
    let problems = own_key_problems(&rules, settings);
    if problems.is_empty() {
        Ok(rules)
    } else {
        Err(problems)
    }
}

fn inside(path: &Path, roots: &[PathBuf]) -> Option<Vec<Problem>> {
    let found = roots.iter().find_map(|r| outside(path, r).err())?;
    Some(vec![Problem::file(format!("cannot be used: {found}"))])
}

/// What is wrong with `bridge.toml`, in short, and what to do about it.
pub fn trouble(problems: &[Problem]) -> (String, &'static str) {
    const REPAIR: &str = "Repair it first. To see every problem: cq-bridge check";
    match &problems[0] {
        Problem { line: Some(n), .. } => (format!("{EDITED} has an error in line {n}"), REPAIR),
        p if p.rule == MISSING => (
            format!("{EDITED} {MISSING}"),
            "Bring it back first, or make one with cq-bridge init",
        ),
        p => (format!("{EDITED} cannot be used ({p})"), REPAIR),
    }
}

/// What `bridge.toml` would say with the content `bytes`. The checks are all
/// those of `Files::read`, so what passes here can be used after the write.
pub fn check_edited(
    bytes: &[u8],
    settings: &Path,
    accepted_root: Option<&Path>,
) -> Result<Rules, Vec<Problem>> {
    let rules = in_place(bytes, settings)?;
    let mut roots = vec![rules.queue_root.path.clone()];
    roots.extend(accepted_root.map(Path::to_owned));
    safe(rules, &settings.join(EDITED), &roots, settings)
}

/// Refuse a file that is really in the queue root, or in a folder that is,
/// because every session can write there. A link that leads out of the root
/// again is resolved in one step, so it is not seen.
pub fn outside(file: &Path, root: &Path) -> Result<(), String> {
    file.ancestors()
        .try_for_each(|part| settings_dir::check_outside(part, root))
}

/// `None` when the file does not exist.
fn read(path: &Path) -> Result<Option<Vec<u8>>, Problem> {
    match fsutil::read_regular(path, MAX_BYTES) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) if e.kind() == io::ErrorKind::FileTooLarge => Err(Problem::file(format!(
            "must be at most {} KiB",
            MAX_BYTES / 1024
        ))),
        Err(e) => Err(Problem::file(format!("cannot be read: {e}"))),
    }
}

/// No other computer may have a fingerprint of this one (section 2.1): it
/// would be this computer, or somebody with its key. When the key cannot be
/// read, nothing shows that no computer has it.
fn own_key_problems(rules: &Rules, settings: &Path) -> Vec<Problem> {
    if rules.computers.is_empty() {
        return Vec::new();
    }
    let own = match keys::own(settings) {
        Ok(own) => own,
        Err(e) => {
            return vec![Problem::file(format!(
                "cannot be compared with this computer's own key: {}",
                e.message
            ))];
        }
    };
    let with_own = rules
        .computers
        .iter()
        .filter(|(_, c)| c.fingerprints.iter().any(|f| own.contains(f)));
    with_own
        .map(|(name, _)| Problem {
            line: None,
            field: format!("computers.{name}.fingerprints"),
            rule: "must not have the fingerprint of this computer itself".to_owned(),
        })
        .collect()
}

/// The rules of section 2.1 that need a look at the disk: the queue root
/// holds a queue, the settings folder is outside it, and no alias is the
/// name of a session on this computer.
pub fn place_problems(rules: &Rules, settings: &Path) -> Vec<Problem> {
    let mut problems = root_problems(rules, settings);
    if problems.is_empty() {
        problems = alias_problems(rules, &Root::at(rules.queue_root.path.clone()));
    }
    problems
}

fn at_root(rules: &Rules, rule: String) -> Problem {
    Problem {
        line: Some(rules.queue_root.line),
        field: "queue_root".to_owned(),
        rule,
    }
}

pub fn root_problems(rules: &Rules, settings: &Path) -> Vec<Problem> {
    let at_root = |rule| at_root(rules, rule);
    let root = Root::at(rules.queue_root.path.clone());
    if !root.ready() {
        return vec![at_root("must be the folder of a queue".to_owned())];
    }
    // A link, or the letter of a network drive, can lead to a share. A
    // volume that is mounted under a local path is not noticed.
    match root.path().canonicalize() {
        Ok(real) if looks_local(&real) => {}
        Ok(_) => return vec![at_root(NETWORK_PATH.to_owned())],
        Err(e) => return vec![at_root(format!("cannot be used: {e}"))],
    }
    match settings_dir::check_outside(settings, root.path()) {
        Ok(()) => Vec::new(),
        Err(e) => vec![at_root(format!("cannot be used: {e}"))],
    }
}

fn alias_problems(rules: &Rules, root: &Root) -> Vec<Problem> {
    // A look that fails does not show that there is no session.
    let names = match members::all_names(root) {
        Ok(names) => names,
        Err(e) => return vec![at_root(rules, format!("cannot be used: {e}"))],
    };
    let mut out = Vec::new();
    for (alias, session) in &rules.sessions {
        let rule = match is_local(root, &names, alias) {
            Ok(false) => continue,
            Ok(true) if is_unused(root, alias).unwrap_or(false) => format!(
                "is the name of a session on this computer. It has only the empty folder inbox/{alias} in the queue root, which a command that ended early can leave. If no session has this name, delete that folder"
            ),
            Ok(true) => "is the name of a session on this computer".to_owned(),
            Err(e) => format!("may be a session on this computer: {e}"),
        };
        out.push(Problem {
            line: Some(session.line),
            field: format!("sessions.{alias}"),
            rule,
        });
    }
    out
}

/// `alias` is the name of a session on this computer: it has an inbox, or is
/// one of `members`, all names in `members/`. An unused inbox does not count
/// when the name is reserved: no session here can get that name any more.
fn is_local(root: &Root, members: &[String], alias: &str) -> io::Result<bool> {
    if members.iter().any(|name| name == alias) {
        return Ok(true);
    }
    let inbox = std::fs::symlink_metadata(root.inbox(alias));
    match inbox.and_then(|_| is_unused(root, alias)) {
        Ok(unused) => Ok(!(unused && Aliases::of(root).is_reserved(alias))),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e),
    }
}

/// Which of `aliases` are names of sessions on this computer.
pub fn local_aliases<'a>(
    root: &Root,
    aliases: impl Iterator<Item = &'a String>,
) -> CqResult<Vec<&'a String>> {
    let members = members::all_names(root)?;
    let mut out = Vec::new();
    for alias in aliases {
        let local = is_local(root, &members, alias);
        if local.map_err(|e| CqError::io(format!("look for the inbox of {alias}"), e))? {
            out.push(alias);
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fixtures::{Setup, as_accepted, edit};

    fn edited_problems(files: &Files) -> Vec<String> {
        let problems = files.edited.as_ref().expect_err("a problem");
        problems.iter().map(Problem::to_string).collect()
    }

    #[test]
    fn the_same_content_in_both_files_is_in_force() {
        let files = Setup::accepted().read();
        let rules = files.in_force.unwrap();
        assert_eq!((rules.allow.len(), rules.control.len()), (2, 4));
        assert_eq!((rules.computers.len(), rules.sessions.len()), (1, 2));
    }

    #[test]
    fn nothing_is_in_force_before_the_first_accept() {
        let t = Setup::new();
        t.write_edited(&t.pc());
        let files = t.read();
        assert!(files.edited.is_ok());
        assert!(matches!(files.accepted, Accepted::Missing));
        assert!(files.in_force.is_none());
        // Reading makes no file.
        assert!(!files.accepted_path.exists());
    }

    #[test]
    fn nothing_is_in_force_without_a_usable_edited_file() {
        let t = Setup::accepted();
        let path = t.settings().join(EDITED);
        std::fs::remove_file(&path).unwrap();
        let files = t.read();
        assert_eq!(edited_problems(&files), ["does not exist"]);
        assert!(files.in_force.is_none());

        // Half saved: the start of the file, cut at every line.
        let text = t.pc();
        for (i, _) in text.match_indices('\n') {
            t.write_edited(&text[..i]);
            let files = t.read();
            if let Some(rules) = &files.in_force {
                // A part that is valid gives less, never more.
                assert!(files.edited.is_ok());
                assert!(rules.allow.len() <= 2 && rules.control.len() <= 4);
            }
        }
        for broken in ["", "format = 1\n", "\u{0}", "format = 2\n"] {
            t.write_edited(broken);
            assert!(t.read().in_force.is_none(), "{broken:?}");
        }
        std::fs::write(&path, [t.pc().as_bytes(), b"#\xff"].concat()).unwrap();
        assert!(t.read().in_force.is_none());

        // Not a file at all, so it cannot be read.
        std::fs::remove_file(&path).unwrap();
        std::fs::create_dir(&path).unwrap();
        let files = t.read();
        assert!(edited_problems(&files)[0].starts_with("cannot be read: "));
        assert!(files.in_force.is_none());
    }

    #[test]
    fn nothing_is_in_force_with_a_damaged_accepted_copy() {
        let t = Setup::accepted();
        let good = as_accepted(&t.pc());
        for bad in [
            String::new(),
            good[..good.len() / 2].to_owned(),
            format!("{good}\n[new]\n"),
            t.pc(),
        ] {
            t.write_accepted_raw(&bad);
            let files = t.read();
            assert!(matches!(files.accepted, Accepted::Unusable(_)));
            assert!(files.edited.is_ok() && files.in_force.is_none());
        }
    }

    #[test]
    fn a_huge_file_is_refused() {
        let t = Setup::accepted();
        t.write_edited(&format!("{}#{}", t.pc(), "x".repeat(MAX_BYTES)));
        let files = t.read();
        assert_eq!(edited_problems(&files), ["must be at most 256 KiB"]);
    }

    #[test]
    fn the_queue_root_must_hold_a_queue_and_not_the_settings() {
        let t = Setup::accepted();
        std::fs::remove_dir(t.root().join("inbox")).unwrap();
        let files = t.read();
        assert_eq!(
            edited_problems(&files),
            ["line 3: queue_root must be the folder of a queue"]
        );
        assert!(files.in_force.is_none());

        let t = Setup::accepted();
        let inside = t.root().join("settings");
        std::fs::create_dir(&inside).unwrap();
        std::fs::copy(t.settings().join(EDITED), inside.join(EDITED)).unwrap();
        let problems = edited_problems(&Files::read(&inside));
        assert_eq!(problems.len(), 1);
        assert!(
            problems[0].contains("is inside the queue root"),
            "{problems:?}"
        );
    }

    #[test]
    fn an_alias_must_not_be_a_session_on_this_computer() {
        let t = Setup::accepted();
        let inbox = t.root().join("inbox").join("mac-admin");
        std::fs::create_dir(&inbox).unwrap();
        let expected = "sessions.mac-admin is the name of a session on this computer";
        // The name is not reserved, so a command can be about to use it.
        let problems = edited_problems(&t.read());
        assert!(problems[0].starts_with(&format!("line 12: {expected}. ")));
        for part in ["the empty folder inbox/mac-admin", "delete that folder"] {
            assert!(problems[0].contains(part), "{problems:?}");
        }
        assert!(t.read().in_force.is_none());
        std::fs::create_dir(inbox.join(".processing")).unwrap();
        assert_eq!(edited_problems(&t.read()), [format!("line 12: {expected}")]);
        assert!(t.read().in_force.is_none());

        let t = Setup::accepted();
        std::fs::write(t.root().join("members/key"), "mac-admin\n").unwrap();
        assert_eq!(edited_problems(&t.read()), [format!("line 12: {expected}")]);
    }

    #[test]
    fn a_new_queue_root_waits_and_the_accepted_one_must_still_be_good() {
        let t = Setup::accepted();
        let new = Setup::new();
        t.write_edited(&new.pc());
        let files = t.read();
        assert_eq!(files.in_force.as_ref().unwrap().queue_root.path, t.root());

        // The alias is a session in the accepted queue only.
        std::fs::create_dir(t.root().join("inbox/mac-admin")).unwrap();
        let files = t.read();
        assert!(files.edited.is_ok());
        assert_eq!(files.accepted_root.len(), 1);
        assert!(files.in_force.is_none());
    }

    /// Its aliases are not in force, so they stop nothing else.
    #[test]
    fn a_removed_computer_in_the_accepted_root_is_not_compared() {
        let t = Setup::accepted();
        t.update().unwrap();
        for alias in ["mac-admin", "mac-builder"] {
            t.mark_removed(alias);
        }
        let new = Setup::new();
        t.write_edited(&new.pc());
        std::fs::create_dir(t.root().join("inbox/mac-admin")).unwrap();
        let files = t.read();
        assert!(files.accepted_root.is_empty());
        assert!(files.in_force.unwrap().sessions.is_empty());
    }

    #[test]
    fn a_removal_by_hand_works_without_accept() {
        let t = Setup::accepted();
        t.write_edited(&edit(
            &t.pc(),
            "from = \"mac-admin\"\nto = \"queue-admin\"\ntypes = [\"task\", \"result\"]",
            "from = \"mac-admin\"\nto = \"queue-admin\"\ntypes = [\"result\"]",
        ));
        let rules = t.read().in_force.unwrap();
        assert_eq!(rules.allow[0].types, [cq::message::MsgType::Result]);
    }

    #[test]
    fn a_member_record_that_cannot_be_read_leaves_nothing_in_force() {
        let refused = |t: &Setup| {
            let files = t.read();
            assert!(files.in_force.is_none());
            edited_problems(&files).concat()
        };
        for damaged in [&b"\xff\n"[..], b"", b"Not A Name\n"] {
            let t = Setup::accepted();
            std::fs::write(t.root().join("members/key"), damaged).unwrap();
            let p = refused(&t);
            assert!(p.ends_with("has no queue name"), "{p}");
        }
        // A link to nothing.
        let t = Setup::accepted();
        if link(&t.root().join("gone"), &t.root().join("members/key"), false) {
            let p = refused(&t);
            assert!(p.contains("cannot be used: read "), "{p}");
        }
        // Not a folder, and a link to nothing in its place.
        let t = Setup::accepted();
        let members = t.root().join("members");
        std::fs::remove_dir(&members).unwrap();
        std::fs::write(&members, "").unwrap();
        assert!(refused(&t).starts_with("line 3: queue_root "));
        std::fs::remove_file(&members).unwrap();
        if link(&t.root().join("gone"), &members, true) {
            assert!(refused(&t).starts_with("line 3: queue_root "));
        }

        // No records: another file that a desktop program left, and a folder.
        let t = Setup::accepted();
        std::fs::write(t.root().join("members/.DS_Store"), b"\xff").unwrap();
        std::fs::create_dir(t.root().join("members/folder")).unwrap();
        assert!(t.read().in_force.is_some());
    }

    /// Make a link. False where that needs rights the test does not have.
    fn link(target: &Path, link: &Path, dir: bool) -> bool {
        #[cfg(unix)]
        let made = {
            let _ = dir;
            std::os::unix::fs::symlink(target, link)
        };
        #[cfg(windows)]
        let made = if dir {
            std::os::windows::fs::symlink_dir(target, link)
        } else {
            std::os::windows::fs::symlink_file(target, link)
        };
        if made.is_err() {
            eprintln!("skipped: this account cannot make a link");
        }
        made.is_ok()
    }

    fn accepted_problems(files: &Files) -> String {
        assert!(files.in_force.is_none());
        match &files.accepted {
            Accepted::Unusable(problems) => {
                problems.iter().map(Problem::to_string).collect::<String>()
            }
            _ => panic!("the accepted copy counts as usable or missing"),
        }
    }

    #[test]
    fn an_accepted_copy_that_is_really_in_a_queue_root_is_not_trusted() {
        // The folder is a link, or only the file is.
        for linked in ["state/bridge", "state/bridge/accepted.toml"] {
            let t = Setup::accepted();
            let path = t.settings().join(linked);
            let moved = t.root().join("moved");
            std::fs::rename(&path, &moved).unwrap();
            if !link(&moved, &path, moved.is_dir()) {
                return;
            }
            let p = accepted_problems(&t.read());
            assert!(p.contains("is inside the queue root"), "{linked}: {p}");
            // The queue root that bridge.toml names counts as well, also
            // when the copy names another one.
            let other = Setup::new();
            t.write_accepted(&other.pc());
            let p = accepted_problems(&t.read());
            assert!(p.contains("is inside the queue root"), "{linked}: {p}");
        }
    }

    #[test]
    fn a_settings_folder_named_through_the_queue_root_is_not_trusted() {
        let t = Setup::accepted();
        let hop = t.root().join("hop");
        if link(&t.settings(), &hop, true) {
            let files = Files::read(&hop);
            let problems = edited_problems(&files);
            assert!(
                problems[0].contains("is inside the queue root"),
                "{problems:?}"
            );
            assert!(files.in_force.is_none());
        }
    }

    #[test]
    fn an_edited_file_that_is_really_in_a_queue_root_is_not_trusted() {
        let t = Setup::accepted();
        let path = t.settings().join(EDITED);
        let moved = t.root().join(EDITED);
        std::fs::rename(&path, &moved).unwrap();
        if !link(&moved, &path, false) {
            return;
        }
        let problems = edited_problems(&t.read());
        assert!(
            problems[0].contains("is inside the queue root"),
            "{problems:?}"
        );
        // It is in the accepted root, and names another one.
        let other = Setup::new();
        std::fs::write(&moved, other.pc()).unwrap();
        let files = t.read();
        let problems = edited_problems(&files);
        assert!(
            problems[0].contains("is inside the queue root"),
            "{problems:?}"
        );
        assert!(files.in_force.is_none());
    }

    #[test]
    fn a_link_to_nothing_is_no_missing_accepted_copy() {
        let t = Setup::new();
        t.write_edited(&t.pc());
        let path = t.settings().join("state/bridge/accepted.toml");
        if link(&t.root().join("later"), &path, false) {
            let p = accepted_problems(&t.read());
            assert!(p.contains("is a link to something"), "{p}");
        }
    }

    /// Read in time, because the test for a FIFO would else wait for ever.
    #[cfg(unix)]
    #[test]
    fn a_fifo_in_place_of_a_file_is_refused_without_waiting() {
        for place in ["bridge.toml", "state/bridge/accepted.toml", "members/key"] {
            let t = Setup::accepted();
            let path = match place {
                "members/key" => t.root().join(place),
                _ => t.settings().join(place),
            };
            let _ = std::fs::remove_file(&path);
            let made = std::process::Command::new("mkfifo").arg(&path).status();
            assert!(made.unwrap().success());
            let (send, receive) = std::sync::mpsc::channel();
            std::thread::spawn(move || {
                let files = t.read();
                let problems = match (&files.edited, &files.accepted) {
                    (Err(p), _) | (_, Accepted::Unusable(p)) => p.iter(),
                    _ => [].iter(),
                };
                let text: String = problems.map(Problem::to_string).collect();
                let _ = send.send((text, files.in_force.is_none()));
            });
            let limit = std::time::Duration::from_secs(20);
            let (text, nothing) = receive.recv_timeout(limit).expect(place);
            assert!(
                nothing && text.contains("not a regular file"),
                "{place}: {text}"
            );
        }
    }
}
