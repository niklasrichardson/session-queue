//! `names.json`: what must outlive the alias list. The list can be lost, and
//! the rules no longer have what was removed. So every name that was ever
//! reserved is here too, and every registration that must not come back, with
//! its name. It also says which accepted copy of the rules the queue follows.
//! Both programs write it before the list that needs it, under the lock of
//! the list, and no name and no registration ever leaves it. When it is full,
//! the registrations of the last removals are only in the list.

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::aliases::{AliasList, BRIDGE_NAME, FORMATS, State, no_repeats};
use super::values::{ComputerName, CopyId, Registration};
use super::{Bridge, ReadError, Record, bytes_to_write, ensure, parse, read_bytes};
use crate::error::{CqError, Result};
use crate::message::line_text;
use crate::names::is_valid_name;

/// Which accepted copy of the rules it is, and how new. Both programs only
/// keep it; `cq-bridge` compares it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Stamp {
    pub id: CopyId,
    /// 1 or more. It rises with each change of the content.
    pub revision: u64,
}

impl Stamp {
    /// For the first copy in a settings folder.
    pub fn first() -> Result<Self> {
        Ok(Self {
            id: CopyId::new()?,
            revision: 1,
        })
    }

    /// For the same copy with another content.
    pub fn next(&self) -> Self {
        Self {
            id: self.id.clone(),
            revision: self.revision + 1,
        }
    }
}

/// What a registration in `removed` belonged to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Removed {
    pub computer: ComputerName,
    /// Only for a session.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub alias: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct History {
    pub format: u64,
    /// The accepted copy that the list follows, with its highest revision.
    /// `None` until `cq-bridge` has written the history.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub accepted: Option<Stamp>,
    /// Every name that was ever in `reserved` of a list.
    pub reserved: BTreeSet<String>,
    /// The registrations of computers and sessions that were removed.
    #[serde(deserialize_with = "no_repeats")]
    pub removed: BTreeMap<Registration, Removed>,
}

impl Default for History {
    fn default() -> Self {
        Self {
            format: FORMATS[0],
            accepted: None,
            reserved: BTreeSet::from([BRIDGE_NAME.to_owned()]),
            removed: BTreeMap::new(),
        }
    }
}

impl History {
    /// The history, for a change of the list. `None` when there is none yet:
    /// then the list is all there is to know. Exit 5 when it is damaged or has
    /// another format, and 70 when it cannot be read now.
    pub fn usable(bridge: &Bridge) -> Result<Option<Self>> {
        let path = bridge.names();
        let bytes = match read_bytes(&path) {
            Ok(bytes) => bytes,
            Err(ReadError::Missing) => return Ok(None),
            Err(ReadError::Failed(e)) => {
                return Err(CqError::io(format!("read {}", path.display()), e));
            }
            Err(ReadError::Damaged(_)) => unreachable!("nothing was parsed"),
        };
        // The format first: the rest may look different in another one.
        if let Some(format) = other_format(&bytes) {
            let supported: Vec<String> = FORMATS.iter().map(u64::to_string).collect();
            return Err(CqError::refused(format!(
                "{} has format {format}, and this program supports format {}. Nothing in this queue was changed.\n\
                 Update cq or cq-bridge so that both support the same format.",
                path.display(),
                supported.join(", ")
            )));
        }
        let problem = match parse(&bytes, &path) {
            Ok(history) => return Ok(Some(history)),
            Err(problem) => problem,
        };
        let way_out = if AliasList::read(bridge).is_ok() {
            "Without one, move names.json out of bridge/: the next change makes it again from remotes.json. Then what only names.json had is lost: names of old remote sessions, which a session here could get, registrations that were removed, and which accepted copy the queue follows"
        } else {
            "Without one, move names.json and remotes.json out of bridge/, which counts as a first use. Then everything that they had is lost: the names of old remote sessions, which a session here could get, what cq remote clean has removed, which has access again if the accepted copy and bridge.toml still have it, and which accepted copy the queue follows"
        };
        Err(CqError::refused(format!(
            "{} cannot be used: {}. It has the names and registrations that must not be used again, so nothing in this queue was changed. Bring back an undamaged copy of it, for example from a backup. {way_out}",
            path.display(),
            line_text(&problem, 200)
        )))
    }

    /// Add the names of `list`, and what it marks as removed.
    pub fn add(&mut self, list: &AliasList) {
        self.reserved.extend(list.reserved.iter().cloned());
        self.remove(list, |state, _| state == State::Removed);
    }

    /// Add the registrations of `list` that are `gone`, with their names.
    pub fn remove(&mut self, list: &AliasList, gone: impl Fn(State, &Registration) -> bool) {
        let computers = list.computers.iter().map(|(name, c)| {
            let removed = Removed {
                computer: name.clone(),
                alias: None,
            };
            (c.state, &c.registration, removed)
        });
        let aliases = list.aliases.iter().map(|(alias, a)| {
            let removed = Removed {
                computer: a.computer.clone(),
                alias: Some(alias.clone()),
            };
            (a.state, &a.registration, removed)
        });
        for (state, registration, removed) in computers.chain(aliases) {
            if let Some(r) = registration.as_ref().filter(|r| gone(state, r)) {
                self.reserved.extend(removed.alias.clone());
                self.removed.entry(r.clone()).or_insert(removed);
            }
        }
    }

    /// Write it, before `list`. The caller has the lock of the list.
    ///
    /// When it is full, a removal must still be possible. Then the file keeps
    /// what it has and gets only the stamp, as long as `list` has the rest:
    /// whoever reads the two knows the same as from this one. A name that is
    /// not in the file yet is refused, because the list can be lost.
    pub fn write_before(&self, bridge: &Bridge, list: &AliasList) -> io::Result<()> {
        let path = bridge.names();
        // Room for each later stamp, so that the file always takes one.
        let longest = Stamp {
            id: CopyId::try_from("0".repeat(32)).expect("it is an ID"),
            revision: u64::MAX,
        };
        let with_room = Self {
            accepted: Some(longest),
            ..self.clone()
        };
        let Err(full) = bytes_to_write(&with_room) else {
            return bridge.write(&path, self);
        };
        let Ok(Some(mut old)) = Self::usable(bridge) else {
            return Err(full);
        };
        old.accepted.clone_from(&self.accepted);
        let mut both = old.clone();
        both.add(list);
        if old.reserved != self.reserved || both != *self {
            return Err(full);
        }
        bridge.write(&path, &old)
    }

    /// `registration` must not come back. A session goes with its computer.
    pub fn is_removed(&self, registration: &Registration) -> bool {
        self.removed.contains_key(registration)
            || self.removed.contains_key(&registration.computer())
    }

    /// The computer that `registration`, or one of its sessions, belonged to.
    pub fn computer_of(&self, registration: &Registration) -> Option<&ComputerName> {
        let computer = registration.computer();
        let mut removed = self.removed.iter();
        removed
            .find(|(r, _)| r.computer() == computer)
            .map(|(_, removed)| &removed.computer)
    }
}

impl Record for History {
    const WHEN_FULL: &str = ", and it goes on to protect this queue. Do not move it away or shorten it: that would free old names and registrations. Removals still work, but it takes nothing new: if bridge.toml has new computers or sessions, take them out of it by hand. For new ones, use a new queue root, or a version of cq and cq-bridge that reads more";

    fn check(&self, _path: &Path) -> std::result::Result<(), String> {
        ensure(
            FORMATS.contains(&self.format),
            "the format is not supported",
        )?;
        ensure(
            self.accepted.as_ref().is_none_or(|a| a.revision > 0),
            "the revision in accepted is not 1 or more",
        )?;
        ensure(
            self.reserved.iter().all(|r| is_valid_name(r)) && self.reserved.contains(BRIDGE_NAME),
            "reserved has an invalid name, or not cq-bridge",
        )?;
        for (registration, Removed { computer, alias }) in &self.removed {
            let fits = match alias {
                Some(alias) => registration.is_session() && computer.has_alias(alias),
                None => !registration.is_session(),
            };
            ensure(
                fits,
                &format!("removed has a name that does not fit the registration {registration}"),
            )?;
            ensure(
                alias.as_ref().is_none_or(|a| self.reserved.contains(a)),
                &format!("the name of the removed {registration} is not in reserved"),
            )?;
        }
        Ok(())
    }
}

/// The format of a file with these `bytes`, when this version does not
/// support it.
fn other_format(bytes: &[u8]) -> Option<u64> {
    let value: Value = serde_json::from_slice(bytes).ok()?;
    let format = value.get("format")?.as_u64()?;
    (!FORMATS.contains(&format)).then_some(format)
}

/// The names in `reserved` of the file at `path`, as far as they can be read.
pub(super) fn readable_names(path: &Path) -> BTreeSet<String> {
    let bytes = read_bytes(path).unwrap_or_default();
    quoted_names(&String::from_utf8_lossy(&bytes), |key, _| key == "reserved")
}

/// Every reserved name that the history at `path` still has, also when it is
/// damaged: also the names of removed sessions, and what has the form of an
/// alias in any other place. The name of a computer has no hyphen. None when
/// there is no history, and an error when nobody can tell which names it has:
/// it cannot be read, or not one name can be read from it. Each history has
/// at least `cq-bridge`.
pub(super) fn history_names(path: &Path) -> std::result::Result<BTreeSet<String>, String> {
    let bytes = match read_bytes(path) {
        Ok(bytes) => bytes,
        Err(ReadError::Missing) => return Ok(BTreeSet::new()),
        Err(ReadError::Failed(e)) => return Err(e.to_string()),
        Err(ReadError::Damaged(problem)) => return Err(problem),
    };
    let text = String::from_utf8_lossy(&bytes);
    // The fields of another format can have local names.
    let known = other_format(&bytes).is_none();
    let names = quoted_names(&text, |key, name| {
        ["reserved", "alias"].contains(&key) || (known && name.contains('-'))
    });
    ensure(!names.is_empty(), "no name can be read from it")?;
    Ok(names)
}

/// What stands between two quotes in `text`, has the form of a name and is
/// `wanted`, which gets the last key before it and the name. The key is empty
/// when the name is a key itself. The text may be damaged, so the rest of it
/// does not have to be JSON: after a lost quote only the strings next to it
/// are missing. Another program may have written a name with escapes.
fn quoted_names(text: &str, wanted: impl Fn(&str, &str) -> bool) -> BTreeSet<String> {
    let mut parts = text.split('"').peekable();
    let mut names = BTreeSet::new();
    let mut last_key = Cow::Borrowed("");
    while let Some(part) = parts.next() {
        let text = without_escapes(part);
        let next = parts.peek();
        let is_key = next.is_some_and(|next| next.trim_start().starts_with(':'));
        let key = if is_key { "" } else { &*last_key };
        if is_valid_name(&text) && wanted(key, &text) {
            names.insert(text.clone().into_owned());
        }
        if is_key {
            last_key = text;
        }
    }
    names
}

/// What `text`, which stood between two quotes, means. Unchanged when it is
/// no text of JSON.
fn without_escapes(text: &str) -> Cow<'_, str> {
    if text.contains('\\')
        && let Ok(meant) = serde_json::from_str(&format!("\"{text}\""))
    {
        return Cow::Owned(meant);
    }
    Cow::Borrowed(text)
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::super::file_bytes;
    use super::super::fixtures::{MAC, MAC_ADMIN, MAC_BUILDER, alias_list, value};
    use super::*;
    use crate::error::exit;
    use crate::root::Root;

    fn bridge() -> (tempfile::TempDir, Bridge) {
        let dir = tempfile::tempdir().unwrap();
        let bridge = Bridge::of(&Root::at(dir.path().to_owned()));
        bridge.make_durable(&[]).unwrap();
        (dir, bridge)
    }

    #[test]
    fn a_history_is_written_and_read_back() {
        let (_dir, bridge) = bridge();
        assert_eq!(History::usable(&bridge).unwrap(), None);
        let mut history = History::default();
        history.add(&alias_list());
        bridge.write(&bridge.names(), &history).unwrap();
        assert_eq!(History::usable(&bridge).unwrap(), Some(history.clone()));

        let names: Vec<&str> = history.reserved.iter().map(String::as_str).collect();
        assert_eq!(
            names,
            [
                BRIDGE_NAME,
                "lab-admin",
                "mac-admin",
                "mac-builder",
                "mac-old",
                "mac-writer"
            ]
        );
        // Only `mac-old` was accepted and then removed.
        let old = value(&format!("{MAC}-00000000000000000000000000000001"));
        let removed = Removed {
            computer: value("mac"),
            alias: Some("mac-old".to_owned()),
        };
        assert_eq!(history.removed, BTreeMap::from([(old, removed)]));
        assert_eq!(history.computer_of(&value(MAC)), Some(&value("mac")));
        assert!(!history.is_removed(&value(MAC_ADMIN)));
    }

    /// Full means that the next removed session has no place in it.
    fn full() -> History {
        let mut history = History::default();
        history.add(&alias_list());
        let add = |history: &mut History, n: usize| {
            let alias = format!("mac-{n:0>28}");
            history.reserved.insert(alias.clone());
            let removed = Removed {
                computer: value("mac"),
                alias: Some(alias),
            };
            let registration = value(&format!("{MAC}-f{n:0>31}"));
            history.removed.insert(registration, removed);
        };
        add(&mut history, 0);
        let one = file_bytes(&history).len();
        add(&mut history, 1);
        let each = file_bytes(&history).len() - one;
        let last = (super::super::MAX_FILE_BYTES - one) / each;
        (2..=last).for_each(|n| add(&mut history, n));
        history
    }

    #[test]
    fn a_full_history_takes_a_removal_that_the_list_has() {
        let (_dir, bridge) = bridge();
        let mut old = full();
        // Room for the stamp.
        old.removed.pop_last();
        bridge.write(&bridge.names(), &old).unwrap();
        let mut list = alias_list();
        for alias in list.aliases.values_mut() {
            alias.state = State::Removed;
        }
        let mut history = old.clone();
        history.add(&list);
        history.accepted = Some(Stamp::first().unwrap());
        history.write_before(&bridge, &list).unwrap();
        let mut now = History::usable(&bridge).unwrap().unwrap();
        assert!(now.removed == old.removed && now.reserved == old.reserved);
        now.add(&list);
        assert!(now == history);

        let assert_full = |history: &History, list: &AliasList| {
            let before = fs::read(bridge.names()).unwrap();
            let e = history.write_before(&bridge, list).unwrap_err();
            assert_eq!(e.kind(), io::ErrorKind::FileTooLarge, "{e}");
            assert!(fs::read(bridge.names()).unwrap() == before);
        };
        // Not in the list: it would be forgotten.
        assert_full(&history, &alias_list());
        // A new name, also when the list has it.
        list.reserved.push("mac-new".to_owned());
        history.add(&list);
        assert_full(&history, &list);
    }

    /// A revision gets longer, and the first stamp comes late.
    #[test]
    fn a_history_always_has_room_for_a_stamp() {
        let (_dir, bridge) = bridge();
        let list = alias_list();
        let longest = Stamp {
            revision: u64::MAX,
            ..Stamp::first().unwrap()
        };
        let stamped = |history: &History| History {
            accepted: Some(longest.clone()),
            ..history.clone()
        };
        let mut history = full();
        history.removed.pop_last();
        // Names fill it to the last byte. Each takes 8 more than its length.
        for first in 'a'.. {
            let left = super::super::MAX_FILE_BYTES - file_bytes(&stamped(&history)).len();
            let len = match left {
                0 => break,
                1..=39 => left - 8,
                _ => (left - 8 - 9).min(31),
            };
            let name = format!("{first}{}", "0".repeat(len - 1));
            assert!(history.reserved.insert(name));
        }
        let mut more = history.clone();
        more.reserved.insert("z".to_owned());
        let e = more.write_before(&bridge, &list).unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::FileTooLarge, "{e}");
        history.write_before(&bridge, &list).unwrap();
        stamped(&history).write_before(&bridge, &list).unwrap();
        assert!(History::usable(&bridge).unwrap().unwrap() == stamped(&history));
    }

    #[test]
    fn what_is_added_stays() {
        let mut history = History::default();
        history.add(&alias_list());
        let before = history.clone();
        let mut list = alias_list();
        list.reserved = vec![BRIDGE_NAME.to_owned(), "nas-admin".to_owned()];
        list.aliases.clear();
        history.add(&list);
        assert!(history.reserved.is_superset(&before.reserved));
        assert!(history.reserved.contains("nas-admin"));
        assert_eq!(history.removed, before.removed);
    }

    #[test]
    fn a_removed_computer_takes_its_sessions_with_it() {
        let mut history = History::default();
        history.remove(&alias_list(), |_, r| r.as_str() == MAC_ADMIN);
        assert!(history.is_removed(&value(MAC_ADMIN)));
        assert!(!history.is_removed(&value(MAC_BUILDER)));
        assert!(!history.is_removed(&value(MAC)));
        history.remove(&alias_list(), |_, r| r.as_str() == MAC);
        assert!(history.is_removed(&value(MAC_BUILDER)));
    }

    #[test]
    fn a_damaged_history_is_refused() {
        let (_dir, bridge) = bridge();
        for text in [
            "",
            "{",
            r#"{"format": 1, "reserved": ["cq-bridge"]}"#,
            r#"{"format": 1, "reserved": ["mac-admin"], "removed": {}}"#,
            r#"{"format": 1, "reserved": ["Mac Admin", "cq-bridge"], "removed": {}}"#,
            r#"{"format": 1, "reserved": ["cq-bridge"], "removed": ["x"]}"#,
            r#"{"format": 1, "reserved": ["cq-bridge"], "removed": {"x": {"computer": "mac"}}}"#,
            r#"{"format": 1, "reserved": ["cq-bridge"], "removed": {}, "new": 1}"#,
            r#"{"format": 1, "reserved": ["cq-bridge", "cq-bridge"], "removed": {}}"#,
            // Not sorted, so no program wrote it.
            r#"{"format": 1, "reserved": ["mac-admin", "cq-bridge"], "removed": {}}"#,
            r#"{"format": 1, "accepted": null, "reserved": ["cq-bridge"], "removed": {}}"#,
            r#"{"format": 1, "accepted": {"id": "x", "revision": 1}, "reserved": ["cq-bridge"], "removed": {}}"#,
            &format!(
                r#"{{"format": 1, "accepted": {{"id": "{MAC}", "revision": 0}}, "reserved": ["cq-bridge"], "removed": {{}}}}"#
            ),
            &format!(
                r#"{{"format": 1, "reserved": ["cq-bridge"], "removed": {{"{MAC}": {{"computer": "mac", "alias": "mac-a"}}}}}}"#
            ),
            &format!(
                r#"{{"format": 1, "reserved": ["cq-bridge"], "removed": {{"{MAC_ADMIN}": {{"computer": "mac"}}}}}}"#
            ),
            &format!(
                r#"{{"format": 1, "reserved": ["cq-bridge"], "removed": {{"{MAC_ADMIN}": {{"computer": "mac", "alias": "lab-a"}}}}}}"#
            ),
            // The name of a removed session is always reserved too.
            &format!(
                r#"{{"format": 1, "reserved": ["cq-bridge"], "removed": {{"{MAC_ADMIN}": {{"computer": "mac", "alias": "mac-a"}}}}}}"#
            ),
            &format!(
                r#"{{"format": 1, "reserved": ["cq-bridge"], "removed": {{"{MAC}": {{"computer": "mac"}}, "{MAC}": {{"computer": "mac"}}}}}}"#
            ),
        ] {
            fs::write(bridge.names(), text).unwrap();
            let e = History::usable(&bridge).unwrap_err();
            assert_eq!(e.code, exit::REFUSED, "{text}");
            assert!(e.message.contains("names.json"), "{e}");
            assert!(
                e.message.contains("names.json and remotes.json out of"),
                "{e}"
            );
        }
        bridge.write(&bridge.remotes(), &alias_list()).unwrap();
        let e = History::usable(&bridge).unwrap_err();
        assert!(e.message.contains("move names.json out of"), "{e}");
        // It may be fine, and only cannot be read.
        fs::remove_file(bridge.names()).unwrap();
        fs::create_dir(bridge.names()).unwrap();
        assert_eq!(History::usable(&bridge).unwrap_err().code, exit::ERROR);
        // Nothing wrote so much.
        fs::remove_dir(bridge.names()).unwrap();
        fs::write(bridge.names(), vec![b' '; super::super::MAX_FILE_BYTES + 1]).unwrap();
        assert_eq!(History::usable(&bridge).unwrap_err().code, exit::ERROR);
    }

    /// A copy from a backup would not help.
    #[test]
    fn another_format_asks_for_an_update() {
        let (_dir, bridge) = bridge();
        fs::write(bridge.names(), r#"{"format": 2, "new": 1}"#).unwrap();
        let e = History::usable(&bridge).unwrap_err();
        assert_eq!(e.code, exit::REFUSED);
        assert!(e.message.contains("has format 2"), "{e}");
        assert!(e.message.contains("Update cq or cq-bridge"), "{e}");
        assert!(!e.message.contains("backup"), "{e}");
    }

    #[cfg(unix)]
    #[test]
    fn a_fifo_is_not_waited_for() {
        let (_dir, bridge) = bridge();
        for path in [bridge.names(), bridge.remotes()] {
            let made = std::process::Command::new("mkfifo").arg(&path).status();
            assert!(made.unwrap().success());
        }
        assert_eq!(History::usable(&bridge).unwrap_err().code, exit::ERROR);
        let list = AliasList::read(&bridge).unwrap_err();
        assert!(format!("{list:?}").contains("Failed"), "{list:?}");
    }

    #[test]
    fn a_stamp_keeps_its_id() {
        let first = Stamp::first().unwrap();
        let next = first.next();
        assert_eq!((&next.id, next.revision), (&first.id, 2));
        assert_ne!(Stamp::first().unwrap().id, first.id);
    }

    #[test]
    fn the_names_of_a_damaged_file_are_read_as_far_as_possible() {
        let (_dir, bridge) = bridge();
        for (text, names) in [
            ("{", &[][..]),
            (r#"{"reserved": "mac-admin"}"#, &["mac-admin"]),
            (
                r#"{"reserved": [1, "mac-admin"], "new": 1}"#,
                &["mac-admin"],
            ),
            (r#"{"reserved": ["mac-a", "mac-b"#, &["mac-a", "mac-b"]),
            (
                r#"{"reserved": ["mac-a", "mac-b, "mac-c"], "x": "mac-d"}"#,
                &["mac-a", "mac-c"],
            ),
        ] {
            fs::write(bridge.remotes(), text).unwrap();
            let found = readable_names(&bridge.remotes());
            assert!(found.iter().eq(names), "{text}: {found:?}");
        }
    }

    /// One byte of it is lost, or everything after one: every other name is
    /// still there. Undamaged, the name of a computer is none of them.
    #[test]
    fn a_damaged_history_keeps_each_name_that_is_still_in_it() {
        let (_dir, bridge) = bridge();
        let mut history = History::default();
        history.add(&alias_list());
        history.accepted = Some(Stamp::first().unwrap());
        history.reserved.remove("mac-old");
        let bytes = file_bytes(&history);
        history.reserved.insert("mac-old".to_owned());
        fs::write(bridge.names(), &bytes).unwrap();
        assert_eq!(history_names(&bridge.names()).unwrap(), history.reserved);
        for at in 0..bytes.len() {
            let mut lost = bytes.clone();
            lost[at] = b'?';
            for text in [&lost, &bytes[..at]] {
                fs::write(bridge.names(), text).unwrap();
                let found = history_names(&bridge.names()).unwrap_or_default();
                let text = String::from_utf8_lossy(text);
                for name in &history.reserved {
                    let there = text.contains(&format!("\"{name}\""));
                    assert!(!there || found.contains(name), "{name}, {at}: {text}");
                }
            }
        }
    }
}
