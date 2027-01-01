//! Whether the queue is paused, and by whom. Every check for a pause goes
//! through here.
//!
//! Two things pause it: the owner's `PAUSE` file, and a hold in
//! `bridge/holds/` for each remote computer that paused it. Holds count with
//! every format of the bridge files, and also when no bridge runs.

use std::path::PathBuf;

use crate::bridge::flags::Hold;
use crate::bridge::names::Aliases;
use crate::bridge::{self, Bridge, Folder, ReadError};
use crate::error::{CqError, Result, exit};
use crate::fsutil;
use crate::root::{Root, message_file};

/// Who paused the queue.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PausedBy {
    /// The owner: `PAUSE` exists in the queue root.
    Owner,
    /// A remote computer.
    Remote(Held),
}

/// The pause of one remote computer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Held {
    /// The file in `holds/`, or `holds/` itself when it cannot be listed.
    pub path: PathBuf,
    /// `None` when it cannot be read. The pause still counts, but nobody can
    /// tell whose it is.
    pub hold: Option<Hold>,
}

impl Held {
    /// The computer, or `?`.
    pub fn computer(&self) -> &str {
        self.hold.as_ref().map_or("?", |h| h.computer.as_str())
    }

    /// `by=COMPUTER since=TIME`, with `?` and `-` when it cannot be read.
    pub fn describe(&self) -> String {
        let since = self
            .hold
            .as_ref()
            .map_or_else(|| "-".to_owned(), |h| h.time.into());
        format!("by={} since={since}", self.computer())
    }
}

/// Everyone who paused the queue, the owner first. Empty when it is not
/// paused.
pub fn paused_by(root: &Root) -> Vec<PausedBy> {
    let owner = root.pause().exists().then_some(PausedBy::Owner);
    let remote = holds(root).into_iter().map(PausedBy::Remote);
    owner.into_iter().chain(remote).collect()
}

/// The holds of remote computers, by computer. A failed read is a hold too,
/// never "no hold".
pub fn holds(root: &Root) -> Vec<Held> {
    let dir = Bridge::of(root).folder(Folder::Holds);
    let Ok(stems) = fsutil::try_json_stems(&dir, |_| true) else {
        return vec![Held {
            path: dir,
            hold: None,
        }];
    };
    let mut out: Vec<Held> = stems
        .iter()
        .filter_map(|stem| {
            let path = message_file(&dir, stem);
            let hold = match bridge::read(&path) {
                Ok(hold) => Some(hold),
                // Lifted since the listing.
                Err(ReadError::Missing) => return None,
                Err(_) => None,
            };
            Some(Held { path, hold })
        })
        .collect();
    out.sort_by(|a, b| a.computer().cmp(b.computer()));
    out
}

/// Asked often, so it reads no hold: a file in `holds/` is enough.
pub fn is_paused(root: &Root) -> bool {
    root.pause().exists()
        || fsutil::try_json_stems(&Bridge::of(root).folder(Folder::Holds), |_| true)
            .map_or(true, |stems| !stems.is_empty())
}

/// The computers of `holds`, each once: `mac,lab`.
pub fn computers(holds: &[Held]) -> String {
    let mut names: Vec<&str> = holds.iter().map(Held::computer).collect();
    names.dedup();
    names.join(",")
}

/// Who paused the queue, for a text: `PAUSE`, `mac` or `PAUSE and mac`.
/// `PAUSE` too when the pause has ended meanwhile.
pub fn holders(root: &Root) -> String {
    let by = paused_by(root);
    let mut names: Vec<&str> = by
        .iter()
        .map(|by| match by {
            PausedBy::Owner => "PAUSE",
            PausedBy::Remote(held) if held.hold.is_none() => "a hold that cannot be read",
            PausedBy::Remote(held) => held.computer(),
        })
        .collect();
    names.dedup();
    if names.is_empty() {
        names.push("PAUSE");
    }
    names.join(" and ")
}

/// How the owner ends a pause by a remote computer. `cq remote lift` needs a
/// folder that can be listed, and an alias list that can be used or none.
pub fn how_to_lift(root: &Root, held: &Held) -> String {
    let bridge = Bridge::of(root);
    if held.path == bridge.folder(Folder::Holds) {
        return format!(
            "queue paused, because {} cannot be listed and may have a hold: the owner must first make that folder readable",
            held.path.display()
        );
    }
    let (by, lift) = match &held.hold {
        Some(Hold { computer, .. }) => (
            computer.to_string(),
            format!("run cq remote lift {computer}"),
        ),
        None => (
            format!("a hold that cannot be read ({})", held.path.display()),
            "run cq remote lift COMPUTER, which also removes such a hold unless its file name or its contents name another computer".to_owned(),
        ),
    };
    match (Aliases::of(root), &held.hold) {
        (Aliases::Format(_), _) => format!(
            "queue paused by {by}: the owner must first update cq or cq-bridge so that both support the same format of the bridge files, and can then {lift}"
        ),
        (Aliases::Unreadable { path, .. }, _) => {
            let first = if *path == bridge.names() {
                "make it readable or bring back an undamaged copy"
            } else {
                "start cq-bridge, which repairs it"
            };
            format!(
                "queue paused by {by}: {} cannot be read, so the owner must first {first}, and can then {lift}",
                path.display()
            )
        }
        (_, Some(_)) => {
            format!("queue paused by {by}: the owner can {lift}, or resume it from {by}")
        }
        (_, None) => format!("queue paused by {by}: the owner can {lift}"),
    }
}

/// Whether `e` is the refusal of `check`, also as a part of another text.
/// Unlike most refusals, it can be over at once.
pub fn is_refusal(e: &CqError) -> bool {
    e.code == exit::REFUSED && e.message.contains("queue paused")
}

/// Refuse (exit 5) while the queue is paused. `what` is the refused action,
/// for example `send`.
pub fn check(root: &Root, what: &str) -> Result<()> {
    let mut reasons: Vec<String> = paused_by(root)
        .iter()
        .map(|by| match by {
            PausedBy::Owner => format!(
                "queue paused: remove PAUSE to {what} ({})",
                root.pause().display()
            ),
            PausedBy::Remote(held) => how_to_lift(root, held),
        })
        .collect();
    // A computer that was added again can have an old hold and a new one.
    reasons.dedup();
    if reasons.is_empty() {
        Ok(())
    } else {
        Err(CqError::refused(reasons.join("; ")))
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;
    use crate::bridge::fixtures::{MAC, TASK_IN, alias_list, value};
    use crate::error::exit;

    fn root() -> (tempfile::TempDir, Root) {
        let dir = tempfile::tempdir().unwrap();
        let root = Root::at(dir.path().to_owned());
        (dir, root)
    }

    fn hold(root: &Root, registration: &str, computer: &str) {
        let bridge = Bridge::of(root);
        bridge.make_durable(&[Folder::Holds]).unwrap();
        let hold = Hold {
            computer: value(computer),
            by: format!("{computer}-admin"),
            time: value("2026-12-31T10:15:00Z"),
            transfer_id: value(TASK_IN),
        };
        bridge
            .write(&bridge.hold(&value(registration)), &hold)
            .unwrap();
    }

    #[test]
    fn the_owner_pauses_with_the_pause_file() {
        let (_dir, root) = root();
        assert_eq!(paused_by(&root), []);
        assert!(!is_paused(&root));
        check(&root, "send").unwrap();
        assert!(!Bridge::of(&root).dir().exists());

        fs::write(root.pause(), "").unwrap();
        assert_eq!(paused_by(&root), [PausedBy::Owner]);
        assert!(is_paused(&root));
        assert_eq!(holders(&root), "PAUSE");
        let e = check(&root, "send").unwrap_err();
        assert_eq!(e.code, exit::REFUSED);
        assert_eq!(
            e.message,
            format!(
                "queue paused: remove PAUSE to send ({})",
                root.pause().display()
            )
        );
    }

    #[test]
    fn a_remote_computer_pauses_with_a_hold() {
        let (_dir, root) = root();
        hold(&root, MAC, "mac");
        assert!(is_paused(&root));
        assert_eq!(
            holds(&root)[0].describe(),
            "by=mac since=2026-12-31T10:15:00Z"
        );
        let e = check(&root, "send").unwrap_err();
        assert_eq!(e.code, exit::REFUSED);
        assert_eq!(
            e.message,
            "queue paused by mac: the owner can run cq remote lift mac, or resume it from mac"
        );

        // Of an earlier registration, of another computer, and the owner's.
        hold(&root, &"1".repeat(32), "mac");
        hold(&root, &"2".repeat(32), "lab");
        fs::write(root.pause(), "").unwrap();
        assert_eq!(computers(&holds(&root)), "lab,mac");
        assert_eq!(holders(&root), "PAUSE and lab and mac");
        let e = check(&root, "send").unwrap_err().message;
        assert!(e.contains("remove PAUSE"), "{e}");
        assert_eq!(e.matches("lift mac").count(), 1, "{e}");
        assert_eq!(e.matches("lift lab").count(), 1, "{e}");
    }

    /// Whatever is wrong with it, it is never "no hold".
    #[test]
    fn a_hold_that_cannot_be_read_still_counts() {
        for bytes in ["", "{}", "{\"computer\": \"mac\", \"new\": 1}"] {
            let (_dir, root) = root();
            let dir = Bridge::of(&root).folder(Folder::Holds);
            fs::create_dir_all(&dir).unwrap();
            fs::write(dir.join("x.json"), bytes).unwrap();
            assert!(is_paused(&root), "{bytes}");
            assert_eq!(holds(&root)[0].describe(), "by=? since=-");
            let e = check(&root, "send").unwrap_err();
            assert_eq!(e.code, exit::REFUSED);
            assert!(e.message.contains("cq remote lift COMPUTER"), "{e}");
            assert!(e.message.contains("x.json"), "{e}");
        }
    }

    /// `cq remote lift` is refused in these states, so it is not the first
    /// thing to do.
    #[test]
    fn the_hint_says_what_must_come_before_the_lift() {
        let (_dir, root) = root();
        hold(&root, MAC, "mac");
        let hint = || check(&root, "send").unwrap_err().message;
        for (list, first) in [
            (
                r#"{"format":2,"written_by":"x","reserved":[]}"#,
                "first update cq or cq-bridge",
            ),
            ("{", "first start cq-bridge"),
        ] {
            fs::write(Bridge::of(&root).remotes(), list).unwrap();
            let e = hint();
            assert!(e.starts_with("queue paused by mac: "), "{e}");
            assert!(e.contains(first), "{e}");
            assert!(e.ends_with("can then run cq remote lift mac"), "{e}");
        }
        let bridge = Bridge::of(&root);
        bridge.write(&bridge.remotes(), &alias_list()).unwrap();
        fs::write(bridge.names(), "").unwrap();
        let e = hint();
        assert!(e.contains("names.json cannot be read"), "{e}");
        assert!(e.contains("first make it readable"), "{e}");
        assert!(e.ends_with("can then run cq remote lift mac"), "{e}");
        let dir = Bridge::of(&root).folder(Folder::Holds);
        fs::remove_dir_all(&dir).unwrap();
        fs::write(&dir, "").unwrap();
        let e = hint();
        assert!(e.contains("make that folder readable"), "{e}");
        assert!(!e.contains("remote lift"), "{e}");
    }

    /// Only a file with the ending `.json` is a hold.
    #[test]
    fn other_things_in_the_folder_are_no_hold() {
        let (_dir, root) = root();
        let dir = Bridge::of(&root).folder(Folder::Holds);
        fs::create_dir_all(dir.join("x.json")).unwrap();
        fs::write(dir.join("x.json.1.tmp"), "").unwrap();
        assert!(!is_paused(&root));
        assert_eq!(paused_by(&root), []);
    }

    #[test]
    fn a_failed_listing_counts_as_a_hold() {
        let (_dir, root) = root();
        let dir = Bridge::of(&root).folder(Folder::Holds);
        fs::create_dir_all(dir.parent().unwrap()).unwrap();
        fs::write(&dir, "").unwrap();
        assert!(is_paused(&root));
        assert_eq!(computers(&holds(&root)), "?");
        assert_eq!(check(&root, "send").unwrap_err().code, exit::REFUSED);
    }
}
