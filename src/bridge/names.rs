//! Which names stand for remote sessions, so that no local session acts as
//! one, and no message for one goes to a local inbox.

use std::collections::BTreeSet;
use std::fmt::Display;
use std::fs;
use std::io;
use std::path::PathBuf;

use super::aliases::{AliasError, AliasList, BRIDGE_NAME, FORMATS, FixedPart, THIS_CQ};
use super::history::{History, history_names, readable_names};
use super::{Bridge, ReadError, locks, read_bytes};
use crate::error::{CqError, Result, exit};
use crate::fsutil;
use crate::members;
use crate::message::line_text;
use crate::names::check_name;
use crate::root::Root;

/// The alias list, as far as it can be used.
#[derive(Debug)]
pub enum Aliases {
    /// There is none, and there never was one.
    Missing,
    /// The names of the history are reserved in it too: the list can be an
    /// older one, for example from a backup.
    List(AliasList),
    /// In a format that this `cq` does not support. The reserved names are
    /// known all the same, with those of the history.
    Format(FixedPart),
    /// It is damaged or lost, or it cannot be read now. Or that is so for the
    /// history, and nobody knows which names only the history reserves.
    Unreadable {
        /// Which of the two files it is.
        path: PathBuf,
        problem: String,
        /// As far as they can still be read.
        reserved: Vec<String>,
    },
}

impl Aliases {
    pub fn of(root: &Root) -> Self {
        let bridge = Bridge::of(root);
        let mut list = AliasList::read(&bridge);
        if matches!(list, Err(AliasError::File(ReadError::Missing))) {
            if matches!(read_bytes(&bridge.names()), Err(ReadError::Missing)) {
                return Aliases::Missing;
            }
            // The first list may have come between the two looks.
            list = AliasList::read(&bridge);
        }
        let old = history_names(&bridge.names());
        let unknown = |problem, reserved| Aliases::Unreadable {
            path: bridge.names(),
            problem,
            reserved,
        };
        let problem = match list {
            Ok(mut list) => {
                return match old {
                    Ok(old) => {
                        list.reserve(old);
                        Aliases::List(list)
                    }
                    Err(problem) => unknown(problem, list.reserved),
                };
            }
            Err(AliasError::Format(mut fixed)) => {
                return match old {
                    Ok(mut old) => {
                        let listed: BTreeSet<&String> = fixed.reserved.iter().collect();
                        old.retain(|name| !listed.contains(name));
                        fixed.reserved.extend(old);
                        Aliases::Format(fixed)
                    }
                    Err(problem) => unknown(problem, fixed.reserved),
                };
            }
            Err(AliasError::File(ReadError::Missing)) => {
                "it is missing, and names.json is there. So it was lost, or the first start of cq-bridge was stopped before the end. The next start of cq-bridge writes it".to_owned()
            }
            Err(AliasError::File(ReadError::Failed(e))) => e.to_string(),
            Err(AliasError::File(ReadError::Damaged(e))) => e,
        };
        let mut reserved = readable_names(&bridge.remotes());
        reserved.extend(old.unwrap_or_default());
        Aliases::Unreadable {
            path: bridge.remotes(),
            problem,
            reserved: reserved.into_iter().collect(),
        }
    }

    /// The names that no local session may have. `cq-bridge` is one as soon
    /// as there is a list.
    pub fn reserved(&self) -> Vec<&str> {
        let listed = match self {
            Aliases::Missing => return Vec::new(),
            Aliases::List(list) => &list.reserved,
            Aliases::Format(FixedPart { reserved, .. }) | Aliases::Unreadable { reserved, .. } => {
                reserved
            }
        };
        let mut names: Vec<&str> = listed.iter().map(String::as_str).collect();
        if !names.contains(&BRIDGE_NAME) {
            names.push(BRIDGE_NAME);
        }
        names
    }

    pub fn is_reserved(&self, name: &str) -> bool {
        self.reserved().contains(&name)
    }

    /// `name` stands for a remote session, or nobody can tell: the list
    /// or its history cannot be read, and no session here uses `name`.
    pub fn may_be_remote(&self, root: &Root, name: &str) -> bool {
        let unknown = matches!(self, Aliases::Unreadable { .. });
        self.is_reserved(name) || (unknown && !is_in_use(root, name))
    }

    /// The list, for an action that needs it. Refused (exit 5) when it has
    /// another format or cannot be read. `None` when there is none.
    pub fn usable(&self, root: &Root) -> Result<Option<&AliasList>> {
        match self {
            Aliases::Missing => Ok(None),
            Aliases::List(list) => Ok(Some(list)),
            Aliases::Format(fixed) => Err(CqError::refused(format_problem(fixed, THIS_CQ))),
            Aliases::Unreadable { path, problem, .. } => {
                let bridge = Bridge::of(root);
                // Its error has the ways out.
                if *path == bridge.names()
                    && let Err(e) = History::usable(&bridge)
                    && e.code == exit::REFUSED
                {
                    return Err(e);
                }
                Err(CqError::refused(format!(
                    "{} cannot be read, so nobody can tell which names are remote sessions: {}",
                    path.display(),
                    line_text(problem, 200)
                )))
            }
        }
    }
}

/// Why `program`, a name and a version, cannot use the files in `bridge/`, in
/// two lines.
pub fn format_problem(fixed: &FixedPart, program: &str) -> String {
    let supported: Vec<String> = FORMATS.iter().map(u64::to_string).collect();
    format!(
        "the bridge files in this queue have format {}, written by {}. This {program} supports format {}.\n\
         Update cq or cq-bridge so that both support the same format.",
        fixed.format,
        line_text(&fixed.written_by, 80),
        supported.join(", ")
    )
}

/// Refuse (exit 5) `name` as that of a local session: one that is not valid,
/// or one that stands for a remote session. `what` names the flag in the
/// error message.
pub fn check_local(root: &Root, what: &str, name: &str) -> Result<()> {
    check_name(what, name)?;
    if Aliases::of(root).is_reserved(name) {
        return Err(reserved_for(what, name));
    }
    Ok(())
}

/// `check_local` for a command that creates the folders of the session, or
/// sends as it. A name that is not in use is refused too while the alias list
/// or its history cannot be read, because it can be an alias.
pub fn check_owned(root: &Root, what: &str, name: &str) -> Result<()> {
    check_name(what, name)?;
    let aliases = Aliases::of(root);
    if aliases.is_reserved(name) {
        return Err(reserved_for(what, name));
    }
    if aliases.may_be_remote(root, name) {
        aliases.usable(root)?;
    }
    Ok(())
}

/// A session on this computer uses `name`: it has an inbox, and not an empty
/// one that a stopped command left. That of a session that has started has
/// `.processing/` in it. What is in `done/` can be of an earlier session.
fn is_in_use(root: &Root, name: &str) -> bool {
    let is_member = || members::all_names(root).is_ok_and(|all| all.iter().any(|n| n == name));
    let inbox = fs::read_dir(root.inbox(name));
    inbox.is_ok_and(|mut entries| matches!(entries.next(), Some(Ok(_))) || is_member())
}

/// The inbox of `name` is an empty folder, and nothing else shows that a
/// session ever had this name; the caller looks in `members/`. A command of
/// `cq` leaves that when it ends between its two looks at a new name.
pub fn is_unused(root: &Root, name: &str) -> io::Result<bool> {
    let inbox = root.inbox(name);
    if !fs::symlink_metadata(&inbox)?.is_dir() || fs::read_dir(&inbox)?.next().is_some() {
        return Ok(false);
    }
    for path in [
        root.done(name),
        root.rejected(name),
        root.dlq(name),
        root.heartbeat(name),
        root.lock_file(name),
        root.watcher_record(name),
        root.sleep_file(name),
    ] {
        match fs::symlink_metadata(path) {
            Ok(_) => return Ok(false),
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
    }
    Ok(true)
}

/// Give the local session `name` its folders, as `make_local` does with the
/// inbox. Every command that creates them calls this after `check_owned`.
pub fn make_session(root: &Root, what: &str, name: &str) -> Result<()> {
    make_local(root, what, name)?;
    root.ensure_session_dirs(name)
}

/// Give the local session `name` its inbox, which makes the name one of this
/// computer for `cq-bridge`. Refused (exit 5), with no folder left, when the
/// name has become reserved since the caller looked. A crash can leave an
/// empty inbox then, which `cq-bridge` removes.
///
/// `cq-bridge` looks for the inboxes and reserves names under the lock of the
/// alias list, and it makes the file of that lock before. So a new inbox is
/// made under this lock too, or made before the file of the lock is there:
/// then the first `cq-bridge` finds it. A name that is in use needs no lock,
/// and a queue that had no bridge gets none.
pub fn make_local(root: &Root, what: &str, name: &str) -> Result<()> {
    fsutil::step("local.start");
    let bridge = Bridge::of(root);
    let inbox = root.inbox(name);
    let create = || {
        fs::create_dir_all(&inbox)
            .map_err(|e| CqError::io(format!("create {}", inbox.display()), e))
    };
    let mut new = !inbox.is_dir();
    let mut made = false;
    if !bridge.remotes_lock().exists() {
        fsutil::step("local.no_bridge");
        create()?;
        fsutil::step_done("local.made");
        if !bridge.remotes_lock().exists() {
            return Ok(());
        }
        made = new;
    }
    // Empty: another command may have made it at this moment, and remove it
    // again.
    new |= fs::read_dir(&inbox).map_or(true, |mut entries| entries.next().is_none());
    if !new {
        return Ok(());
    }
    let undo = |_: &CqError| {
        // Only when it is empty.
        if made {
            fsutil::step("local.undo");
            let _ = fs::remove_dir(&inbox);
        }
    };
    let _lock = locks::aliases(&bridge).inspect_err(undo)?;
    check_owned(root, what, name).inspect_err(undo)?;
    create()
}

/// Refuse (exit 5) to `cq sleep` or `cq wake` a remote session. `command` is
/// one of these two.
pub fn check_flagged(root: &Root, command: &str, name: &str) -> Result<()> {
    check_name("NAME", name)?;
    if !Aliases::of(root).is_reserved(name) {
        return Ok(());
    }
    if name == BRIDGE_NAME {
        return Err(reserved_for("NAME", name));
    }
    let ask = if command == "wake" { "wake" } else { "stop" };
    Err(CqError::refused(format!(
        "{name} is a session on another computer; use cq remote ask {ask} {name} --as YOUR-NAME"
    )))
}

fn reserved_for(what: impl Display, name: &str) -> CqError {
    let holder = if name == BRIDGE_NAME {
        "the bridge itself"
    } else {
        "a session on another computer"
    };
    CqError::refused(format!(
        "invalid {what} {name:?}: the name is reserved for {holder}"
    ))
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::fs::TryLockError;
    use std::rc::Rc;

    use super::super::Folder;
    use super::super::fixtures::{MAC_ADMIN, alias_list};
    use super::*;
    use crate::faults::Disk;

    fn root() -> (tempfile::TempDir, Root) {
        let dir = tempfile::tempdir().unwrap();
        let root = Root::at(dir.path().to_owned());
        root.init().unwrap();
        (dir, root)
    }

    fn with_list() -> (tempfile::TempDir, Root) {
        let (dir, root) = root();
        let bridge = Bridge::of(&root);
        bridge.make_durable(&[Folder::Locks]).unwrap();
        bridge.write(&bridge.remotes(), &alias_list()).unwrap();
        (dir, root)
    }

    fn put(root: &Root, text: &str) {
        fs::create_dir_all(Bridge::of(root).dir()).unwrap();
        fs::write(Bridge::of(root).remotes(), text).unwrap();
    }

    #[test]
    fn a_queue_without_the_bridge_reserves_nothing() {
        let (_dir, root) = root();
        for name in ["mac-admin", BRIDGE_NAME] {
            check_local(&root, "--as", name).unwrap();
            check_owned(&root, "--as", name).unwrap();
            check_flagged(&root, "sleep", name).unwrap();
        }
        assert!(!Bridge::of(&root).dir().exists());
    }

    /// Also with a `bridge/` that no bridge has used.
    #[test]
    fn a_queue_without_the_bridge_gets_no_lock_for_a_new_name() {
        let (_dir, root) = root();
        let bridge = Bridge::of(&root);
        for name in ["a", "mac-admin"] {
            make_session(&root, "--as", name).unwrap();
            assert!(root.processing(name).is_dir() && root.dlq(name).is_dir());
            make_local(&root, "recipient", &format!("{name}-to")).unwrap();
            assert!(root.inbox(&format!("{name}-to")).is_dir());
            assert!(!bridge.remotes_lock().exists());
            assert_eq!(bridge.dir().exists(), name == "mac-admin");
            fs::create_dir_all(bridge.dir()).unwrap();
        }
    }

    /// The bridge starts its first write at this moment, and the list gets
    /// damaged.
    #[test]
    fn a_new_name_gets_no_inbox_when_the_list_becomes_unreadable() {
        for first in [true, false] {
            let (_dir, root) = root();
            let bridge = Bridge::of(&root);
            let start = move || {
                bridge.make_durable(&[]).unwrap();
                drop(locks::aliases(&bridge).unwrap());
                fs::write(bridge.remotes(), "{").unwrap();
            };
            root.ensure_session_dirs("a").unwrap();
            let disk = Disk::watch();
            let step = if first {
                "local.no_bridge"
            } else {
                "local.start"
            };
            disk.at_step(step, start);
            let e = make_session(&root, "--as", "b").unwrap_err();
            assert_eq!(e.code, exit::REFUSED);
            assert!(e.message.contains("remotes.json"), "{e}");
            assert!(!root.inbox("b").exists() && !root.done("b").exists());
            make_session(&root, "--as", "a").unwrap();
        }
    }

    /// Else another command that found it would use it at that moment.
    #[test]
    fn a_new_inbox_is_removed_under_the_lock() {
        let (_dir, root) = root();
        let bridge = Bridge::of(&root);
        let start = move || {
            bridge.make_durable(&[]).unwrap();
            drop(locks::aliases(&bridge).unwrap());
            fs::write(bridge.remotes(), "{").unwrap();
        };
        let disk = Disk::watch();
        disk.at_step("local.no_bridge", start);
        let held = Rc::new(Cell::new(false));
        let (seen, lock) = (held.clone(), Bridge::of(&root).remotes_lock());
        disk.at_step("local.undo", move || {
            let file = fsutil::open_lock_file(&lock).unwrap();
            seen.set(matches!(file.try_lock(), Err(TryLockError::WouldBlock)));
        });
        make_local(&root, "--as", "b").unwrap_err();
        assert!(held.get() && !root.inbox("b").exists());
    }

    /// A command that crashed can leave one for an alias.
    #[test]
    fn an_empty_inbox_does_not_show_a_local_name_when_the_list_cannot_be_read() {
        let (_dir, root) = root();
        put(&root, "{");
        drop(locks::aliases(&Bridge::of(&root)).unwrap());
        let refused = || {
            assert!(Aliases::of(&root).may_be_remote(&root, "b"));
            for check in [check_owned, make_local] {
                let e = check(&root, "--as", "b").unwrap_err();
                assert_eq!(e.code, exit::REFUSED, "{e}");
            }
        };
        let in_use = || {
            assert!(!Aliases::of(&root).may_be_remote(&root, "b"));
            check_owned(&root, "--as", "b").unwrap();
            make_local(&root, "--as", "b").unwrap();
        };
        fs::create_dir_all(root.inbox("b")).unwrap();
        refused();
        fs::create_dir_all(root.members()).unwrap();
        fs::write(root.members().join("key"), "b\n").unwrap();
        in_use();
        fs::remove_file(root.members().join("key")).unwrap();
        refused();
        // Of a session that had the name before.
        fs::create_dir_all(root.dlq("b")).unwrap();
        refused();
        fs::create_dir(root.processing("b")).unwrap();
        in_use();
    }

    #[test]
    fn every_state_of_an_alias_is_reserved() {
        let (_dir, root) = with_list();
        for name in ["mac-admin", "mac-old", "mac-writer", BRIDGE_NAME] {
            let e = check_local(&root, "--as", name).unwrap_err();
            assert_eq!(e.code, exit::REFUSED);
            assert!(e.message.contains("reserved for"), "{e}");
            assert_eq!(
                check_owned(&root, "--as", name).unwrap_err().code,
                exit::REFUSED
            );
        }
        check_owned(&root, "--as", "queue-admin").unwrap();
        for (command, ask) in [("sleep", "stop"), ("wake", "wake")] {
            let e = check_flagged(&root, command, "mac-admin").unwrap_err();
            let ask = format!("use cq remote ask {ask} mac-admin --as");
            assert!(e.message.contains(&ask), "{e}");
        }
    }

    #[test]
    fn the_reserved_names_are_known_in_every_format() {
        let (_dir, root) = root();
        put(
            &root,
            r#"{"format": 2, "written_by": "cq-bridge 0.9.0", "reserved": ["mac-admin"], "new": 1}"#,
        );
        assert!(check_local(&root, "--as", "mac-admin").is_err());
        assert!(check_local(&root, "--as", BRIDGE_NAME).is_err());
        check_owned(&root, "--as", "new-name").unwrap();
        let e = Aliases::of(&root).usable(&root).unwrap_err();
        assert_eq!(e.code, exit::REFUSED);
        assert_eq!(
            e.message,
            format!(
                "the bridge files in this queue have format 2, written by cq-bridge 0.9.0. This cq {} supports format 1.\n\
                 Update cq or cq-bridge so that both support the same format.",
                env!("CARGO_PKG_VERSION")
            )
        );
    }

    /// The list of a newer program can be an older one from a backup too.
    #[test]
    fn a_list_of_another_format_does_not_free_the_names_of_the_history() {
        let (_dir, root) = root();
        put(
            &root,
            r#"{"format": 2, "written_by": "cq-bridge 0.9.0", "reserved": ["mac-admin"], "new": 1}"#,
        );
        for text in [
            r#"{"format": 1, "reserved": ["cq-bridge", "mac-old"], "removed": {}}"#,
            r#"{"format": 2, "reserved": ["mac-old", "mac-admin", "Not A Name"], "new": 1}"#,
        ] {
            fs::write(Bridge::of(&root).names(), text).unwrap();
            for name in ["mac-old", "mac-admin"] {
                for check in [check_local, check_owned] {
                    let e = check(&root, "--as", name).unwrap_err();
                    assert_eq!(e.code, exit::REFUSED);
                    assert!(e.message.contains("reserved for"), "{e}");
                }
            }
            check_owned(&root, "--as", "new-name").unwrap();
            let aliases = Aliases::of(&root);
            assert!(!aliases.is_reserved("Not A Name"));
            let e = aliases.usable(&root).unwrap_err();
            assert!(e.message.contains("have format 2"), "{e}");
        }
    }

    /// A damaged list: what can still be read of it counts, and a name
    /// without an inbox may be an alias.
    #[test]
    fn a_list_that_cannot_be_read_keeps_names_without_an_inbox_out() {
        for text in [
            "",
            "{",
            r#"{"format": 1, "written_by": "x", "reserved": ["mac-admin"], "new": 1}"#,
        ] {
            let (_dir, root) = root();
            root.ensure_session_dirs("a").unwrap();
            put(&root, text);
            let aliases = Aliases::of(&root);
            assert!(matches!(aliases, Aliases::Unreadable { .. }), "{text}");
            assert!(aliases.may_be_remote(&root, "mac-admin"));
            assert!(aliases.may_be_remote(&root, "b"));
            assert!(!aliases.may_be_remote(&root, "a"));
            check_owned(&root, "--as", "a").unwrap();
            check_local(&root, "--as", "b").unwrap();
            let e = check_owned(&root, "--as", "b").unwrap_err();
            assert_eq!(e.code, exit::REFUSED);
            assert!(e.message.contains("remotes.json"), "{e}");
            assert_eq!(
                check_local(&root, "--as", "mac-admin").is_err(),
                text.contains("mac-admin")
            );
        }
    }

    /// A list from a backup frees no name, and keeps no rule for one.
    #[test]
    fn an_older_list_does_not_free_the_names_of_the_history() {
        let (_dir, root) = with_list();
        let bridge = Bridge::of(&root);
        let old = alias_list();
        assert!(old.outgoing.iter().all(|r| r.from == "queue-admin"));
        for text in [
            r#"{"format": 1, "reserved": ["cq-bridge", "queue-admin"], "removed": {}}"#,
            r#"{"reserved": ["queue-admin", "Not A Name"]}"#,
        ] {
            fs::write(bridge.names(), text).unwrap();
            let e = check_local(&root, "--as", "queue-admin").unwrap_err();
            assert_eq!(e.code, exit::REFUSED);
            let aliases = Aliases::of(&root);
            let list = aliases.usable(&root).unwrap().unwrap();
            assert!(!list.reserved.contains(&"Not A Name".to_owned()));
            assert_eq!(list.reserved.len(), old.reserved.len() + 1);
            assert!(list.outgoing.is_empty() && list.outgoing_control.is_empty());
            bridge.write(&bridge.remotes(), list).unwrap();
            bridge.write(&bridge.remotes(), &old).unwrap();
        }
    }

    /// The list is an older one, and the history lost the name in `reserved`.
    #[test]
    fn a_damaged_history_frees_no_name_that_it_still_has() {
        let (_dir, root) = with_list();
        let bridge = Bridge::of(&root);
        let text = format!(
            r#"{{"format": 1, "reserved": ["cq-bridge"], "removed": {{"{MAC_ADMIN}": {{"computer": "mac", "alias": "mac-gone"}}}}}}"#
        );
        for text in [text.as_str(), &text[..text.len() - 1]] {
            fs::write(bridge.names(), text).unwrap();
            let e = check_owned(&root, "--as", "mac-gone").unwrap_err();
            assert_eq!(e.code, exit::REFUSED);
            assert!(e.message.contains("reserved for"), "{e}");
            check_owned(&root, "--as", "mac").unwrap();
            assert!(History::usable(&bridge).is_err());
        }
    }

    /// The list is an older one without `mac-gone`, and nothing can tell that
    /// `mac-gone` is reserved: a new name could be that of a remote session.
    #[test]
    fn a_history_that_cannot_be_read_keeps_names_without_an_inbox_out() {
        let text = r#"{"format": 1, "reserved": ["cq-bridge", "mac-gone"], "removed": {}}"#;
        let utf16: Vec<u8> = text.encode_utf16().flat_map(u16::to_le_bytes).collect();
        let other = r#"{"format": 2, "written_by": "x", "reserved": ["mac-admin"], "new": 1}"#;
        for list in [None, Some(other)] {
            let (_dir, root) = with_list();
            let bridge = Bridge::of(&root);
            if let Some(list) = list {
                put(&root, list);
            }
            root.ensure_session_dirs("a").unwrap();
            drop(locks::aliases(&bridge).unwrap());
            let refused = || {
                let aliases = Aliases::of(&root);
                assert!(aliases.may_be_remote(&root, "mac-gone"));
                assert!(!aliases.may_be_remote(&root, "a"));
                for name in ["mac-admin", BRIDGE_NAME] {
                    let e = check_local(&root, "--as", name).unwrap_err();
                    assert!(e.message.contains("reserved for"), "{e}");
                }
                make_session(&root, "--as", "a").unwrap();
                let new = [
                    check_owned(&root, "--as", "mac-gone").unwrap_err(),
                    make_session(&root, "--as", "mac-gone").unwrap_err(),
                ];
                for e in new {
                    assert_eq!(e.code, exit::REFUSED);
                    assert!(e.message.contains("names.json"), "{e}");
                }
                assert!(!root.inbox("mac-gone").exists());
            };
            let too_large = vec![b' '; super::super::MAX_FILE_BYTES + 1];
            for bytes in [&b""[..], b"{", &[0xff; 9], &utf16, &too_large] {
                fs::write(bridge.names(), bytes).unwrap();
                refused();
            }
            fs::remove_file(bridge.names()).unwrap();
            fs::create_dir(bridge.names()).unwrap();
            refused();
            fs::remove_dir(bridge.names()).unwrap();
            // Without one, the list is all there is to know.
            make_session(&root, "--as", "mac-gone").unwrap();
        }
    }

    /// Another program has the file open, and nobody else may read it.
    #[cfg(windows)]
    #[test]
    fn a_history_that_is_in_use_keeps_names_without_an_inbox_out() {
        use std::os::windows::fs::OpenOptionsExt;
        let (_dir, root) = with_list();
        let bridge = Bridge::of(&root);
        bridge.write(&bridge.names(), &History::default()).unwrap();
        let mut alone = fs::OpenOptions::new();
        let open = alone.read(true).share_mode(0).open(bridge.names()).unwrap();
        let e = check_owned(&root, "--as", "new").unwrap_err();
        assert_eq!(e.code, exit::REFUSED);
        assert!(e.message.contains("names.json cannot be read"), "{e}");
        drop(open);
        check_owned(&root, "--as", "new").unwrap();
    }

    /// As another program can write them.
    #[test]
    fn a_name_with_an_escape_is_reserved_too() {
        let (_dir, root) = with_list();
        let bridge = Bridge::of(&root);
        for text in [
            r#"{"format": 1, "reserved": ["cq-bridge", "mac\u002dgone"], "removed": {}}"#,
            r#"{"format": 2, "reser\u0076ed": ["cq-bridge", "\u006d\u0061c-gone"]}"#,
            r#"{"format": 1, "reserved": ["cq-bridge", "mac\u002dgone""#,
        ] {
            fs::write(bridge.names(), text).unwrap();
            let e = check_owned(&root, "--as", "mac-gone").unwrap_err();
            assert_eq!(e.code, exit::REFUSED);
            assert!(e.message.contains("reserved for"), "{e}");
            check_owned(&root, "--as", "new").unwrap();
        }
    }

    /// As with a damaged list. The names of both files count, as far as they
    /// can be read.
    #[test]
    fn a_lost_list_keeps_the_names_of_the_history() {
        let (_dir, root) = with_list();
        root.ensure_session_dirs("a").unwrap();
        let bridge = Bridge::of(&root);
        let mut history = History::default();
        history.reserved.insert("mac-gone".to_owned());
        bridge.write(&bridge.names(), &history).unwrap();
        assert!(matches!(Aliases::of(&root), Aliases::List(_)));
        assert!(Aliases::of(&root).is_reserved("mac-gone"));

        fs::remove_file(bridge.remotes()).unwrap();
        let refused = |names: &[&str]| {
            let aliases = Aliases::of(&root);
            assert!(matches!(aliases, Aliases::Unreadable { .. }));
            assert_eq!(aliases.reserved(), names);
            check_owned(&root, "--as", "a").unwrap();
            let e = check_owned(&root, "--as", "new").unwrap_err();
            assert_eq!(e.code, exit::REFUSED);
            e.message
        };
        let e = refused(&[BRIDGE_NAME, "mac-gone"]);
        assert!(e.contains("remotes.json cannot be read"), "{e}");
        assert!(e.contains("it is missing"), "{e}");
        // Damaged too: it still shows that there was a list.
        fs::write(bridge.names(), r#"{"reserved": ["mac-gone"]}"#).unwrap();
        refused(&["mac-gone", BRIDGE_NAME]);
        fs::write(bridge.names(), "").unwrap();
        refused(&[BRIDGE_NAME]);

        // Both damaged.
        fs::write(bridge.names(), r#"{"reserved": ["mac-gone"]}"#).unwrap();
        put(&root, r#"{"reserved": ["mac-admin"]}"#);
        refused(&["mac-admin", "mac-gone", BRIDGE_NAME]);

        fs::remove_file(bridge.names()).unwrap();
        fs::remove_file(bridge.remotes()).unwrap();
        assert!(matches!(Aliases::of(&root), Aliases::Missing));
    }
}
