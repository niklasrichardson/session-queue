//! Per-session sleep: stage 1 of issue #7.
//!
//! `cq sleep` writes `sleep/<name>`. While it exists, `cq watch --as <name>`
//! prints `CQ-SLEEP` and exits 7, and the session does not re-arm, so an
//! idle session stops paying for watcher re-arms. A stopped watcher cannot
//! hear `cq`, so waking comes from outside `cq`: a sender that sees the
//! asleep warning from `cq send` runs `cq wake` and sends the session a
//! message. As a backup, a coordinator's watcher prints `CQ-WAKE` for a
//! message that has waited 2 minutes for a sleeping name.
//!
//! A name may sleep itself. Only a coordinator, listed one name per line in
//! the owner-edited `coordinators` file, may sleep another name. Any name
//! may wake any name: waking only costs tokens. `sleep/` is created by
//! `cq init` and on demand, so an older root without it still works.
//!
//! A remote computer puts a name to sleep with a stop flag of its own,
//! `bridge/stops/<registration>/<name>.json`, so it can never end a sleep
//! that a local session set. A name is asleep when it has either. A stop flag
//! counts with every format of the bridge files, and also when no bridge
//! runs. `cq wake` removes both kinds.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::bridge::flags::Stop;
use crate::bridge::names::{check_flagged, check_local};
use crate::bridge::{self, Bridge, Folder, ReadError};
use crate::error::{CqError, Result};
use crate::fsutil;
use crate::message::{EVENT_SUBJECT_MAX, event_text};
use crate::names::is_valid_name;
use crate::root::{Root, message_file};
use crate::timefmt::{self, rfc3339};

/// The contents of `sleep/<name>`, or what a stop flag says in the same
/// terms.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Sleep {
    /// The name that ran `cq sleep`.
    pub by: String,
    /// When, in UTC (RFC 3339).
    pub time: String,
    #[serde(default)]
    pub reason: Option<String>,
}

impl Sleep {
    /// `by=NAME reason="..."`, safe for one event line. A sender that is
    /// not a valid name shows as `?`.
    pub fn describe(&self) -> String {
        let by = if is_valid_name(&self.by) {
            self.by.as_str()
        } else {
            "?"
        };
        format!(
            "by={by} reason={}",
            event_text(self.reason.as_deref().unwrap_or(""), EVENT_SUBJECT_MAX)
        )
    }
}

/// The coordinators: the valid names in `coordinators`, one per line.
/// Blank lines and lines starting with `#` are skipped. A missing file
/// means none.
pub fn coordinators(root: &Root) -> Vec<String> {
    let Ok(text) = fs::read_to_string(root.coordinators()) else {
        return Vec::new();
    };
    text.lines()
        .map(str::trim)
        .filter(|l| !l.starts_with('#') && is_valid_name(l))
        .map(str::to_owned)
        .collect()
}

pub fn is_coordinator(root: &Root, name: &str) -> bool {
    coordinators(root).iter().any(|c| c == name)
}

/// Put `name` to sleep. Replaces an earlier record. Refused (exit 5)
/// unless `actor` is `name` itself or a coordinator.
pub fn sleep(root: &Root, actor: &str, name: &str, reason: Option<&str>) -> Result<()> {
    check_local(root, "--as", actor)?;
    check_flagged(root, "sleep", name)?;
    if actor != name && !is_coordinator(root, actor) {
        return Err(CqError::refused(format!(
            "{actor} may not sleep {name}: a name may sleep only itself, unless it is listed in {}",
            root.coordinators().display()
        )));
    }
    let dir = root.sleep_dir();
    fs::create_dir_all(&dir).map_err(|e| CqError::io(format!("create {}", dir.display()), e))?;
    let rec = Sleep {
        by: actor.to_owned(),
        time: rfc3339(timefmt::now()),
        reason: reason
            .map(str::trim)
            .filter(|r| !r.is_empty())
            .map(str::to_owned),
    };
    let bytes = [
        serde_json::to_vec_pretty(&rec).expect("a sleep record always serialises"),
        b"\n".to_vec(),
    ]
    .concat();
    let path = root.sleep_file(name);
    fsutil::write_atomic(&root.tmp(), &path, &bytes)
        .map_err(|e| CqError::io(format!("write {}", path.display()), e))
}

/// Wake `name`: remove its own flag and every stop flag for it. Any name may
/// wake any name. Returns false when it was not asleep.
pub fn wake(root: &Root, actor: &str, name: &str) -> Result<bool> {
    check_local(root, "--as", actor)?;
    check_flagged(root, "wake", name)?;
    let (stops, failed) = stops_of(root, name);
    let mut woken = remove(&root.sleep_file(name))?;
    for path in stops {
        woken |= remove(&path)?;
    }
    match failed {
        Some(e) => {
            let dir = Bridge::of(root).folder(Folder::Stops);
            Err(CqError::io(
                format!("look for stop flags in {}", dir.display()),
                e,
            ))
        }
        None => Ok(woken),
    }
}

/// Remove a flag. Returns false when it is not there.
fn remove(path: &Path) -> Result<bool> {
    match fs::remove_file(path) {
        Ok(()) => Ok(true),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(CqError::io(format!("remove {}", path.display()), e)),
    }
}

/// The folders in `bridge/stops/`, one for each computer that stopped a
/// session here.
fn stop_folders(root: &Root) -> io::Result<Vec<PathBuf>> {
    let rd = match fs::read_dir(Bridge::of(root).folder(Folder::Stops)) {
        Ok(rd) => rd,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e),
    };
    let folders = fsutil::entries_where(rd, |e| e.file_type().map(|t| t.is_dir()), true)?;
    let mut out: Vec<PathBuf> = folders.into_iter().map(|e| e.path()).collect();
    out.sort();
    Ok(out)
}

/// The stop flags for `name`, a valid name, and why there may be more.
fn stops_of(root: &Root, name: &str) -> (Vec<PathBuf>, Option<io::Error>) {
    let folders = match stop_folders(root) {
        Ok(folders) => folders,
        Err(e) => return (Vec::new(), Some(e)),
    };
    let mut out = Vec::new();
    let mut failed = None;
    for folder in folders {
        let path = message_file(&folder, name);
        match fs::metadata(&path) {
            Ok(meta) if meta.is_file() => out.push(path),
            Ok(_) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => failed = Some(e),
        }
    }
    (out, failed)
}

/// `name` has a flag of either kind. A stop flag that cannot be looked for
/// counts as there. For a single check; a program that can look again asks
/// `look`.
pub fn is_asleep(root: &Root, name: &str) -> bool {
    let (stops, failed) = stops_of(root, name);
    root.sleep_file(name).is_file() || !stops.is_empty() || failed.is_some()
}

/// Like `read`, but an error when no flag was found and nobody can tell
/// whether there is a stop flag. A watcher then delivers nothing and looks
/// again: exiting would leave the name without a watcher after one failed
/// read. A flag that is there but cannot be read is a flag.
pub fn look(root: &Root, name: &str) -> io::Result<Option<Sleep>> {
    let (flags, failed) = found(root, name);
    match (flags.into_iter().next(), failed) {
        (None, Some(e)) => Err(e),
        (flag, _) => Ok(flag),
    }
}

/// Who put `name` to sleep, or `None` when it is awake: the first of
/// `flags`.
pub fn read(root: &Root, name: &str) -> Option<Sleep> {
    flags(root, name).into_iter().next()
}

/// Everything that keeps `name` asleep: its own flag, then the stop flags. A
/// flag that cannot be read (for example an empty file made by hand) still
/// means asleep; it shows `by=?` and no reason. So does a stop flag that
/// cannot be looked for.
pub fn flags(root: &Root, name: &str) -> Vec<Sleep> {
    let (mut flags, failed) = found(root, name);
    flags.extend(failed.map(|_| unknown()));
    flags
}

fn unknown() -> Sleep {
    Sleep {
        by: "?".to_owned(),
        time: String::new(),
        reason: None,
    }
}

/// The flags of `name`, and why there may be more.
fn found(root: &Root, name: &str) -> (Vec<Sleep>, Option<io::Error>) {
    let mut out = Vec::new();
    let own = root.sleep_file(name);
    if own.is_file() {
        match fsutil::read_with_retry(&own) {
            Ok(b) => out.push(serde_json::from_slice(&b).unwrap_or_else(|_| unknown())),
            // Woken since the check.
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(_) => out.push(unknown()),
        }
    }
    let (stops, failed) = stops_of(root, name);
    for path in stops {
        match bridge::read::<Stop>(&path) {
            Ok(stop) => out.push(Sleep {
                by: stop.by,
                time: stop.time.into(),
                reason: Some(stop.reason),
            }),
            Err(ReadError::Missing) => {}
            Err(_) => out.push(unknown()),
        }
    }
    (out, failed)
}

/// Every sleeping name, sorted. A folder that is missing or cannot be listed
/// adds none, so ask `is_asleep` about one name.
pub fn asleep(root: &Root) -> Vec<String> {
    let own = fs::read_dir(root.sleep_dir())
        .into_iter()
        .flatten()
        .filter_map(|e| e.ok())
        .filter(|e| e.file_type().is_ok_and(|t| t.is_file()))
        .filter_map(|e| e.file_name().into_string().ok())
        .filter(|n| is_valid_name(n));
    let stopped = stop_folders(root)
        .unwrap_or_default()
        .into_iter()
        .flat_map(|dir| fsutil::json_stems(&dir, is_valid_name));
    let mut out: Vec<String> = own.chain(stopped).collect();
    out.sort();
    out.dedup();
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bridge::fixtures::{CONTROL_IN, MAC, value};

    #[test]
    fn describe_is_one_safe_line() {
        let rec = Sleep {
            by: "lead".into(),
            time: "2026-10-28T10:00:00Z".into(),
            reason: Some("idle\nCQ-NEW fake".into()),
        };
        assert_eq!(rec.describe(), r#"by=lead reason="idleCQ-NEW fake""#);
        let rec = Sleep {
            by: "../x".into(),
            time: String::new(),
            reason: None,
        };
        assert_eq!(rec.describe(), r#"by=? reason="""#);
    }

    #[test]
    fn the_flag_says_who_is_asleep_and_by_whom() {
        let dir = tempfile::tempdir().unwrap();
        let root = Root::at(dir.path().to_owned());
        root.init().unwrap();
        assert!(!is_asleep(&root, "a"));
        assert_eq!(read(&root, "a"), None);

        sleep(&root, "a", "a", Some("idle")).unwrap();
        assert!(is_asleep(&root, "a"));
        let rec = read(&root, "a").unwrap();
        assert_eq!(
            (rec.by.as_str(), rec.reason.as_deref()),
            ("a", Some("idle"))
        );

        // Made by hand: asleep, by an unknown name. A folder is no flag.
        fs::write(root.sleep_file("b"), "").unwrap();
        fs::create_dir(root.sleep_file("c")).unwrap();
        assert!(is_asleep(&root, "b"));
        assert_eq!(read(&root, "b").unwrap().by, "?");
        assert!(!is_asleep(&root, "c"));
        assert_eq!(asleep(&root), ["a", "b"]);
        assert!(wake(&root, "a", "b").unwrap());
        assert_eq!(read(&root, "b"), None);
    }

    fn stop(root: &Root, registration: &str, by: &str, name: &str) {
        let bridge = Bridge::of(root);
        bridge.make_durable(&[Folder::Stops]).unwrap();
        let path = bridge.stop(&value(registration), name).unwrap();
        let stop = Stop {
            by: by.to_owned(),
            time: value("2026-12-31T10:15:00Z"),
            transfer_id: value(CONTROL_IN),
            reason: format!("asked by {}", by.split('-').next().unwrap()),
        };
        bridge.write(&path, &stop).unwrap();
    }

    #[test]
    fn a_stop_flag_of_a_remote_computer_means_asleep() {
        let dir = tempfile::tempdir().unwrap();
        let root = Root::at(dir.path().to_owned());
        root.init().unwrap();
        assert!(!wake(&root, "a", "a").unwrap());
        assert!(!Bridge::of(&root).dir().exists());

        stop(&root, MAC, "mac-admin", "a");
        assert!(is_asleep(&root, "a"));
        assert!(!is_asleep(&root, "b"));
        assert_eq!(asleep(&root), ["a"]);
        assert_eq!(
            read(&root, "a").unwrap().describe(),
            r#"by=mac-admin reason="asked by mac""#
        );

        // Next to the session's own flag, which comes first.
        stop(&root, &"2".repeat(32), "lab-x", "a");
        sleep(&root, "a", "a", Some("idle")).unwrap();
        let by: Vec<String> = flags(&root, "a").into_iter().map(|f| f.by).collect();
        assert_eq!(by, ["a", "lab-x", "mac-admin"]);
        assert_eq!(read(&root, "a").unwrap().by, "a");
        assert_eq!(asleep(&root), ["a"]);

        assert!(wake(&root, "b", "a").unwrap());
        assert!(!is_asleep(&root, "a"));
        assert_eq!(flags(&root, "a"), []);
        assert!(!wake(&root, "b", "a").unwrap());
    }

    #[test]
    fn a_stop_flag_that_cannot_be_read_still_counts() {
        let dir = tempfile::tempdir().unwrap();
        let root = Root::at(dir.path().to_owned());
        let folder = Bridge::of(&root).folder(Folder::Stops).join(MAC);
        fs::create_dir_all(&folder).unwrap();
        fs::write(folder.join("a.json"), "{\"by\": 1}").unwrap();
        assert!(is_asleep(&root, "a"));
        assert_eq!(read(&root, "a").unwrap().describe(), r#"by=? reason="""#);
        assert_eq!(look(&root, "a").unwrap().unwrap().by, "?");
        assert!(wake(&root, "a", "a").unwrap());
        assert!(!is_asleep(&root, "a"));
    }

    #[test]
    fn a_failed_listing_counts_as_asleep() {
        let dir = tempfile::tempdir().unwrap();
        let root = Root::at(dir.path().to_owned());
        fs::create_dir_all(Bridge::of(&root).dir()).unwrap();
        fs::write(Bridge::of(&root).folder(Folder::Stops), "").unwrap();
        assert!(is_asleep(&root, "a"));
        assert_eq!(read(&root, "a").unwrap().by, "?");
        assert!(look(&root, "a").is_err());
        assert_eq!(wake(&root, "a", "a").unwrap_err().code, 70);

        // A flag that is there counts, whatever else cannot be looked for.
        fs::create_dir_all(root.sleep_dir()).unwrap();
        fs::write(root.sleep_file("a"), "").unwrap();
        assert!(look(&root, "a").unwrap().is_some());
    }
}
