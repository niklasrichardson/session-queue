//! `names.json`: what must outlive the alias list. The list can be lost, and
//! the rules no longer have what was removed. So every name that was ever
//! reserved is here too, and every registration that must not come back.
//! Both programs write it before the list that needs it, under the lock of
//! the list, and nothing ever leaves it.

use std::collections::BTreeSet;
use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::aliases::{AliasList, BRIDGE_NAME, FORMATS, State};
use super::values::Registration;
use super::{Bridge, ReadError, Record, ensure, read, read_bytes};
use crate::error::{CqError, Result};
use crate::message::line_text;
use crate::names::is_valid_name;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct History {
    pub format: u64,
    /// Every name that was ever in `reserved` of a list.
    pub reserved: BTreeSet<String>,
    /// The registrations of computers and sessions that were removed.
    pub removed: BTreeSet<Registration>,
}

impl Default for History {
    fn default() -> Self {
        Self {
            format: FORMATS[0],
            reserved: BTreeSet::from([BRIDGE_NAME.to_owned()]),
            removed: BTreeSet::new(),
        }
    }
}

impl History {
    /// The history, for a change of the list. `None` when there is none yet:
    /// then the list is all there is to know. Exit 5 when it is damaged, and
    /// 70 when it cannot be read now.
    pub fn usable(bridge: &Bridge) -> Result<Option<Self>> {
        let path = bridge.names();
        match read(&path) {
            Ok(history) => Ok(Some(history)),
            Err(ReadError::Missing) => Ok(None),
            Err(ReadError::Failed(e)) => Err(CqError::io(format!("read {}", path.display()), e)),
            Err(ReadError::Damaged(problem)) => Err(CqError::refused(format!(
                "{} cannot be used: {}. It has the names and registrations that must not be used again, so nothing in this queue was changed. Bring back an undamaged copy of it, for example from a backup. Do not delete it: a local session could then get the name of a remote one",
                path.display(),
                line_text(&problem, 200)
            ))),
        }
    }

    /// Add the names of `list`, and the registrations that it marks as
    /// removed.
    pub fn add(&mut self, list: &AliasList) {
        self.reserved.extend(list.reserved.iter().cloned());
        let computers = list.computers.values();
        let computers = computers.map(|c| (c.state, &c.registration));
        let aliases = list.aliases.values().map(|a| (a.state, &a.registration));
        let removed = computers
            .chain(aliases)
            .filter(|(state, _)| *state == State::Removed);
        self.removed
            .extend(removed.filter_map(|(_, r)| r.as_ref()).cloned());
    }

    /// `registration` must not come back. A session goes with its computer.
    pub fn is_removed(&self, registration: &Registration) -> bool {
        self.removed.contains(registration) || self.removed.contains(&registration.computer())
    }
}

impl Record for History {
    fn check(&self, _path: &Path) -> std::result::Result<(), String> {
        ensure(
            FORMATS.contains(&self.format),
            "the format is not supported",
        )?;
        ensure(
            self.reserved.iter().all(|r| is_valid_name(r)) && self.reserved.contains(BRIDGE_NAME),
            "reserved has an invalid name, or not cq-bridge",
        )
    }
}

/// The names in `reserved` of the file at `path`, as far as they can be read.
/// The file may be damaged, so a name can hold anything.
pub(super) fn readable_names(path: &Path) -> BTreeSet<String> {
    let found = read_bytes(path)
        .ok()
        .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok());
    let names = found.as_ref().and_then(|v| v.get("reserved")?.as_array());
    names
        .into_iter()
        .flatten()
        .filter_map(|name| name.as_str().map(str::to_owned))
        .collect()
}

#[cfg(test)]
mod tests {
    use std::fs;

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
        assert_eq!(history.removed.len(), 1);
        assert!(!history.is_removed(&value(MAC_ADMIN)));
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
        history.removed.insert(value(MAC_ADMIN));
        assert!(history.is_removed(&value(MAC_ADMIN)));
        assert!(!history.is_removed(&value(MAC_BUILDER)));
        assert!(!history.is_removed(&value(MAC)));
        history.removed.insert(value(MAC));
        assert!(history.is_removed(&value(MAC_BUILDER)));
    }

    #[test]
    fn a_damaged_history_is_refused() {
        let (_dir, bridge) = bridge();
        for text in [
            "",
            "{",
            r#"{"format": 1, "reserved": ["cq-bridge"]}"#,
            r#"{"format": 2, "reserved": ["cq-bridge"], "removed": []}"#,
            r#"{"format": 1, "reserved": ["mac-admin"], "removed": []}"#,
            r#"{"format": 1, "reserved": ["Mac Admin", "cq-bridge"], "removed": []}"#,
            r#"{"format": 1, "reserved": ["cq-bridge"], "removed": ["x"]}"#,
            r#"{"format": 1, "reserved": ["cq-bridge"], "removed": [], "new": 1}"#,
            r#"{"format": 1, "reserved": ["cq-bridge", "cq-bridge"], "removed": []}"#,
        ] {
            fs::write(bridge.names(), text).unwrap();
            let e = History::usable(&bridge).unwrap_err();
            assert_eq!(e.code, exit::REFUSED, "{text}");
            assert!(e.message.contains("names.json"), "{e}");
        }
        // It may be fine, and only cannot be read.
        fs::remove_file(bridge.names()).unwrap();
        fs::create_dir(bridge.names()).unwrap();
        assert_eq!(History::usable(&bridge).unwrap_err().code, exit::ERROR);
    }

    #[test]
    fn the_names_of_a_damaged_file_are_read_as_far_as_possible() {
        let (_dir, bridge) = bridge();
        for (text, names) in [
            ("{", &[][..]),
            (r#"{"reserved": "mac-admin"}"#, &[]),
            (
                r#"{"reserved": [1, "mac-admin"], "new": 1}"#,
                &["mac-admin"],
            ),
        ] {
            fs::write(bridge.names(), text).unwrap();
            let found = readable_names(&bridge.names());
            assert!(found.iter().eq(names), "{text}: {found:?}");
        }
    }
}
