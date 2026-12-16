//! The config change check.
//!
//! The app keeps a copy of the config that the owner last accepted,
//! `accepted.json`, beside `watchers.json`. Its SHA-256 is the hash of
//! that copy's bytes. If `watchers.json` differs from it, the app starts
//! nothing from the change: the owner sees which entries were added,
//! removed or changed, with executable paths and working folders in full,
//! and picks **Accept** or **Revert**. With no accepted copy, the first
//! config is a change too, so nothing starts until the owner accepts it
//! once.
//!
//! The hash is as writable as the config, so this catches mistakes and
//! careless agents, not a determined process. Writes go only to the app
//! folder, each through a temporary file and a rename.

use std::collections::HashMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use sha2::{Digest, Sha256};

use crate::appdir::AppDir;
use crate::config::{self, Config, Watcher, one_line, shown_path};

/// What the check found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Check {
    /// No `watchers.json` and no accepted copy.
    NoConfig,
    /// `watchers.json` is the accepted copy, and passes the config check.
    Accepted(Config),
    /// `watchers.json` differs from the accepted copy, there is no copy
    /// yet, or `watchers.json` is gone. Nothing from it starts.
    Changed(Change),
}

/// A change that waits for **Accept** or **Revert**.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Change {
    /// The SHA-256 of `watchers.json` as compared, or `None` if the file
    /// is gone. **Accept** goes ahead only if the file still has it.
    pub hash: Option<String>,
    /// No accepted copy yet: the first run with this config.
    pub first_run: bool,
    /// The accepted copy, parsed, if there is one and it still passes the
    /// config check. The app keeps running it while the change waits.
    pub accepted: Option<Config>,
    /// `watchers.json`, parsed, if it is there and passes the config
    /// check. `policy::may_start` compares it with the accepted copy: an
    /// entry that it changes or removes waits for **Accept**. If it is
    /// `None` (gone, or a half-saved edit), the accepted entries still
    /// start, since nothing unreviewed runs.
    pub current: Option<Config>,
    /// Why `watchers.json` cannot be accepted: the config check's line.
    pub error: Option<String>,
    /// What changed, one line each, in the order to show.
    pub lines: Vec<Line>,
}

impl Change {
    /// Whether **Accept** can take the file: it passes the config check.
    pub fn can_accept(&self) -> bool {
        self.error.is_none()
    }

    /// Whether **Revert** has an accepted copy to go back to.
    pub fn can_revert(&self) -> bool {
        !self.first_run
    }
}

/// One line of the change list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Line {
    pub kind: LineKind,
    pub text: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LineKind {
    Added,
    Removed,
    Changed,
    /// Not a change to one entry, such as "only the layout changed".
    Note,
}

/// The size and modification time of `watchers.json` and the accepted
/// copy: a cheap test of whether a check could find something new. `None`
/// for a file that cannot be read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stamp([Option<(u64, SystemTime)>; 2]);

/// The stamp of the two files in `dir`. If it is the same as at the last
/// check, the check would find the same; if it differs, check again (which
/// hashes the files).
pub fn stamp(dir: &AppDir) -> Stamp {
    let meta = |path: PathBuf| {
        fs::metadata(path)
            .ok()
            .and_then(|m| Some((m.len(), m.modified().ok()?)))
    };
    Stamp([meta(dir.watchers()), meta(dir.accepted())])
}

/// The SHA-256 of `bytes`, as 64 lowercase hex digits.
pub fn hash(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// Compare `watchers.json` with the accepted copy in `dir`. An error is an
/// accepted copy that cannot be read, or an accepted config that no longer
/// passes the config check (for example, a `bin` that was removed): one
/// line that starts with the file's path. A `watchers.json` that cannot be
/// read is a change that cannot be accepted, like a half-saved edit: it
/// blocks no accepted entry.
pub fn check(dir: &AppDir) -> Result<Check, String> {
    let accepted = read(&dir.accepted())?;
    match read(&dir.watchers()) {
        Ok(current) => compare(dir, accepted.as_deref(), current.as_deref()),
        Err(error) => {
            let mut lines = Vec::new();
            let old = accepted
                .as_deref()
                .and_then(|bytes| parse_accepted(dir, bytes, &mut lines));
            Ok(Check::Changed(Change {
                hash: None,
                first_run: accepted.is_none(),
                accepted: old,
                current: None,
                error: Some(error),
                lines,
            }))
        }
    }
}

/// The check on given bytes: `accepted` is the accepted copy and `current`
/// is `watchers.json`, each `None` if the file is missing. `dir` gives the
/// default working folder and the path for error lines.
pub fn compare(
    dir: &AppDir,
    accepted: Option<&[u8]>,
    current: Option<&[u8]>,
) -> Result<Check, String> {
    let path = dir.watchers();
    let parse = |bytes: &[u8]| parse(bytes, dir.config_dir());
    match (accepted, current) {
        (None, None) => Ok(Check::NoConfig),
        (Some(old), Some(new)) if hash(old) == hash(new) => parse(new)
            .map(Check::Accepted)
            .map_err(|e| format!("{}: {e}", shown_path(&path))),
        (old, new) => {
            let mut lines = Vec::new();
            let old = old.and_then(|bytes| parse_accepted(dir, bytes, &mut lines));
            let (new_config, error) = match new.map(parse) {
                None => (None, None),
                Some(Ok(c)) => (Some(c), None),
                Some(Err(e)) => (None, Some(format!("{}: {e}", shown_path(&path)))),
            };
            if error.is_none() {
                lines.extend(diff(old.as_ref(), new_config.as_ref()));
                if lines.is_empty() {
                    lines.push(note(
                        "No watcher changed; only the file's layout or order did.".to_owned(),
                    ));
                }
            }
            Ok(Check::Changed(Change {
                hash: new.map(hash),
                first_run: accepted.is_none(),
                accepted: old,
                current: new_config,
                error,
                lines,
            }))
        }
    }
}

/// **Accept**: make `watchers.json` the accepted copy, if it still has the
/// hash in `shown` and passes the config check. If `watchers.json` is gone,
/// the accepted copy goes too. Nothing is written on an error. Returns the
/// config now accepted, parsed from the bytes written, or `None` after a
/// deletion.
pub fn accept(dir: &AppDir, shown: &Change) -> Result<Option<Config>, String> {
    if let Some(e) = &shown.error {
        return Err(format!("this file cannot be accepted: {e}"));
    }
    let current = read(&dir.watchers())?;
    if current.as_deref().map(hash) != shown.hash {
        return Err(
            "watchers.json changed again after it was shown; nothing was accepted. Review the new change."
                .to_owned(),
        );
    }
    let accepted = dir.accepted();
    match current {
        Some(bytes) => {
            let config = parse(&bytes, dir.config_dir())
                .map_err(|e| format!("{}: {e}", shown_path(&dir.watchers())))?;
            write(&accepted, &bytes)?;
            Ok(Some(config))
        }
        None => match fs::remove_file(&accepted) {
            Ok(()) => Ok(None),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(io_error(&accepted, &e)),
        },
    }
}

/// **Revert**: write the accepted copy back to `watchers.json`. First the
/// current file, if it differs, is saved as
/// `watchers.rejected-YYYYMMDDTHHMMSSZ.json` (UTC), so a hand edit is never
/// lost; each revert keeps its own file. If the save fails,
/// `watchers.json` is left as it is. Returns the rejected file's path if it
/// saved one.
pub fn revert(dir: &AppDir) -> Result<Option<PathBuf>, String> {
    let accepted = read(&dir.accepted())?
        .ok_or("nothing was accepted yet, so there is nothing to go back to")?;
    let current = read(&dir.watchers())?;
    if current.as_deref() == Some(accepted.as_slice()) {
        return Ok(None);
    }
    let saved = match current {
        Some(bytes) => {
            let rejected = free_rejected(dir, &cq::timefmt::id_stamp(cq::timefmt::now()));
            write(&rejected, &bytes)?;
            Some(rejected)
        }
        None => None,
    };
    write(&dir.watchers(), &accepted)?;
    Ok(saved)
}

/// A rejected file's path for `stamp` that does not exist yet: with `-2`,
/// `-3` and so on after the stamp for a second revert in one second.
fn free_rejected(dir: &AppDir, stamp: &str) -> PathBuf {
    let mut path = dir.rejected(stamp);
    let mut n = 2;
    while path.exists() {
        path = dir.rejected(&format!("{stamp}-{n}"));
        n += 1;
    }
    path
}

/// The changes from `old` to `new`, either `None` if there is no config on
/// that side: `cq` first, then removed, changed and added watchers.
fn diff(old: Option<&Config>, new: Option<&Config>) -> Vec<Line> {
    let mut lines = Vec::new();
    match (old.map(|c| &c.cq), new.map(|c| &c.cq)) {
        (None, Some(cq)) => lines.push(added(format!("cq: {}", shown_path(cq)))),
        (Some(cq), None) => lines.push(removed(format!("cq: {}", shown_path(cq)))),
        (Some(a), Some(b)) if a != b => lines.push(changed(format!(
            "cq: {} -> {}",
            shown_path(a),
            shown_path(b)
        ))),
        _ => {}
    }
    let empty = Vec::new();
    let old = old.map_or(&empty, |c| &c.watchers);
    let new = new.map_or(&empty, |c| &c.watchers);
    let old_by_name: HashMap<&str, &Watcher> = old.iter().map(|w| (w.name.as_str(), w)).collect();
    let new_by_name: HashMap<&str, &Watcher> = new.iter().map(|w| (w.name.as_str(), w)).collect();
    for w in old
        .iter()
        .filter(|w| !new_by_name.contains_key(w.name.as_str()))
    {
        lines.push(removed(format!(
            "{}: removed ({})",
            w.name,
            w.mode.as_str()
        )));
        lines.push(removed(format!("{}: bin {}", w.name, shown_path(&w.bin))));
    }
    for w in new {
        match old_by_name.get(w.name.as_str()) {
            Some(was) => {
                for (field, a, b) in fields(was)
                    .into_iter()
                    .zip(fields(w))
                    .filter_map(|((field, a), (_, b))| (a != b).then_some((field, a, b)))
                {
                    lines.push(changed(format!("{}: {field} {a} -> {b}", w.name)));
                }
            }
            None => {
                lines.push(added(format!("{}: new watcher", w.name)));
                for (field, value) in fields(w) {
                    lines.push(added(format!("{}: {field} {value}", w.name)));
                }
            }
        }
    }
    lines
}

/// Each field of `w` as text on one line, in a fixed order, for the change
/// lines. The prompt is quoted, with control characters escaped.
fn fields(w: &Watcher) -> [(&'static str, String); 8] {
    [
        ("mode", w.mode.as_str().to_owned()),
        ("id", one_line(&w.id)),
        ("bin", shown_path(&w.bin)),
        ("cwd", shown_path(&w.cwd)),
        (
            "prompt",
            w.prompt
                .as_deref()
                .map_or("(cq's default)".to_owned(), |p| format!("{p:?}")),
        ),
        ("codex_resume", w.codex_resume.to_string()),
        ("autostart", w.autostart.to_string()),
        ("restart", w.restart.as_str().to_owned()),
    ]
}

fn added(text: String) -> Line {
    Line {
        kind: LineKind::Added,
        text,
    }
}

fn removed(text: String) -> Line {
    Line {
        kind: LineKind::Removed,
        text,
    }
}

fn changed(text: String) -> Line {
    Line {
        kind: LineKind::Changed,
        text,
    }
}

/// The accepted copy, parsed; if it fails the config check, `None` and a
/// note in `lines`.
fn parse_accepted(dir: &AppDir, bytes: &[u8], lines: &mut Vec<Line>) -> Option<Config> {
    match parse(bytes, dir.config_dir()) {
        Ok(c) => Some(c),
        Err(e) => {
            lines.push(note(format!(
                "The accepted copy no longer passes the check ({e}); every watcher shows as new."
            )));
            None
        }
    }
}

fn note(text: String) -> Line {
    Line {
        kind: LineKind::Note,
        text,
    }
}

/// The config check on the bytes of a file.
fn parse(bytes: &[u8], default_cwd: &Path) -> Result<Config, String> {
    let text = std::str::from_utf8(bytes).map_err(|_| "not UTF-8 text".to_owned())?;
    config::parse(text, default_cwd)
}

/// The file's bytes, or `None` if it is missing.
fn read(path: &Path) -> Result<Option<Vec<u8>>, String> {
    match fs::read(path) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(io_error(path, &e)),
    }
}

/// Write through a temporary file in the same folder and a rename, so a
/// reader sees the old file or the new one, never part of one.
fn write(path: &Path, bytes: &[u8]) -> Result<(), String> {
    cq::fsutil::write_durable(path, bytes).map_err(|e| io_error(path, &e))
}

fn io_error(path: &Path, e: &io::Error) -> String {
    format!("{}: {}", shown_path(path), one_line(&e.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};
    use tempfile::TempDir;

    /// A temporary folder with stand-ins for `cq`, two `codex` and one
    /// `agy`, a project folder, and the app folder. Nothing is ever run.
    struct Fixture {
        _dir: TempDir,
        cq: PathBuf,
        codex: PathBuf,
        codex2: PathBuf,
        agy: PathBuf,
        project: PathBuf,
        app: AppDir,
    }

    impl Fixture {
        fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            let file = |name: &str| {
                let p = dir.path().join(name);
                fs::write(&p, "").unwrap();
                p
            };
            let (cq, codex, codex2, agy) = (
                file("cq.exe"),
                file("codex.exe"),
                file("codex2.exe"),
                file("agy.exe"),
            );
            let project = dir.path().join("project");
            let app = dir.path().join("app");
            fs::create_dir(&project).unwrap();
            fs::create_dir(&app).unwrap();
            let app = AppDir::resolve(Some(app.into_os_string()), None, None).unwrap();
            Self {
                _dir: dir,
                cq,
                codex,
                codex2,
                agy,
                project,
                app,
            }
        }

        /// A valid config: one `codex` and one `agy` watcher.
        fn config(&self) -> Value {
            json!({
                "version": 2,
                "cq": self.cq,
                "watchers": [
                    { "name": "worker-a-codex", "mode": "codex", "id": "THREAD_ID",
                      "bin": self.codex },
                    { "name": "worker-b-agy", "mode": "agy", "id": "CONVERSATION_ID",
                      "bin": self.agy, "cwd": self.project }
                ]
            })
        }

        fn write(&self, v: &Value) {
            fs::write(self.app.watchers(), v.to_string()).unwrap();
        }

        /// Write `v` and accept it, as the owner would.
        fn accepted(&self, v: &Value) {
            self.write(v);
            let Check::Changed(c) = check(&self.app).unwrap() else {
                panic!("not a change");
            };
            accept(&self.app, &c).unwrap();
        }

        fn change(&self) -> Change {
            match check(&self.app).unwrap() {
                Check::Changed(c) => c,
                other => panic!("not a change: {other:?}"),
            }
        }
    }

    /// The rejected files in the app folder, by name.
    fn rejected_files(f: &Fixture) -> Vec<String> {
        let mut names: Vec<_> = fs::read_dir(f.app.config_dir())
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .filter(|n| n.starts_with("watchers.rejected-"))
            .collect();
        names.sort();
        names
    }

    fn texts(c: &Change, kind: LineKind) -> Vec<String> {
        c.lines
            .iter()
            .filter(|l| l.kind == kind)
            .map(|l| l.text.clone())
            .collect()
    }

    #[test]
    fn hash_is_sha256_in_hex() {
        assert_eq!(
            hash(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn no_config_and_no_copy_is_no_config() {
        let f = Fixture::new();
        assert_eq!(check(&f.app).unwrap(), Check::NoConfig);
    }

    #[test]
    fn the_first_config_needs_accept() {
        let f = Fixture::new();
        f.write(&f.config());
        let c = f.change();
        assert!(c.first_run && c.can_accept() && !c.can_revert());
        let added = texts(&c, LineKind::Added);
        assert!(
            added.contains(&format!("cq: {}", f.cq.display())),
            "{added:?}"
        );
        assert!(added.contains(&format!("worker-a-codex: bin {}", f.codex.display())));
        assert!(added.contains(&format!(
            "worker-a-codex: cwd {}",
            f.app.config_dir().display()
        )));
        assert!(added.contains(&format!("worker-b-agy: cwd {}", f.project.display())));
        assert!(!f.app.accepted().exists());

        assert!(c.accepted.is_none());
        let accepted = accept(&f.app, &c).unwrap().unwrap();
        assert_eq!(accepted.watchers.len(), 2);
        assert_eq!(
            fs::read(f.app.accepted()).unwrap(),
            fs::read(f.app.watchers()).unwrap()
        );
        let Check::Accepted(config) = check(&f.app).unwrap() else {
            panic!("not accepted");
        };
        assert_eq!(config.watchers.len(), 2);
    }

    #[test]
    fn the_same_file_is_accepted() {
        let f = Fixture::new();
        f.accepted(&f.config());
        assert!(matches!(check(&f.app).unwrap(), Check::Accepted(_)));
    }

    #[test]
    fn a_changed_bin_needs_accept_and_shows_both_paths() {
        let f = Fixture::new();
        f.accepted(&f.config());
        let mut v = f.config();
        v["watchers"][0]["bin"] = json!(f.codex2);
        f.write(&v);
        let c = f.change();
        assert!(!c.first_run && c.can_accept() && c.can_revert());
        // The app keeps running the accepted copy while the change waits.
        assert_eq!(c.accepted.as_ref().unwrap().watchers[0].bin, f.codex);
        // The file as it is now, for the policy's "unchanged entry" test.
        assert_eq!(c.current.as_ref().unwrap().watchers[0].bin, f.codex2);
        assert_eq!(
            texts(&c, LineKind::Changed),
            [format!(
                "worker-a-codex: bin {} -> {}",
                f.codex.display(),
                f.codex2.display()
            )]
        );
        assert_eq!(c.lines.len(), 1);
    }

    #[test]
    fn a_changed_cq_path_is_listed() {
        let f = Fixture::new();
        f.accepted(&f.config());
        let mut v = f.config();
        v["cq"] = json!(f.codex2);
        f.write(&v);
        assert_eq!(
            texts(&f.change(), LineKind::Changed),
            [format!("cq: {} -> {}", f.cq.display(), f.codex2.display())]
        );
    }

    #[test]
    fn an_added_and_a_removed_entry_are_listed() {
        let f = Fixture::new();
        f.accepted(&f.config());
        let mut v = f.config();
        v["watchers"].as_array_mut().unwrap().remove(1);
        v["watchers"].as_array_mut().unwrap().push(json!(
            { "name": "worker-c-codex", "mode": "codex", "id": "T2", "bin": f.codex2,
              "prompt": "Check the queue.\nThen stop.", "codex_resume": true,
              "autostart": false, "restart": "always" }
        ));
        f.write(&v);
        let c = f.change();
        assert_eq!(
            texts(&c, LineKind::Removed),
            [
                "worker-b-agy: removed (agy)".to_owned(),
                format!("worker-b-agy: bin {}", f.agy.display()),
            ]
        );
        assert_eq!(
            texts(&c, LineKind::Added),
            [
                "worker-c-codex: new watcher".to_owned(),
                "worker-c-codex: mode codex".to_owned(),
                "worker-c-codex: id T2".to_owned(),
                format!("worker-c-codex: bin {}", f.codex2.display()),
                format!("worker-c-codex: cwd {}", f.app.config_dir().display()),
                // The whole prompt, on one line.
                r#"worker-c-codex: prompt "Check the queue.\nThen stop.""#.to_owned(),
                "worker-c-codex: codex_resume true".to_owned(),
                "worker-c-codex: autostart false".to_owned(),
                "worker-c-codex: restart always".to_owned(),
            ]
        );
        assert!(texts(&c, LineKind::Changed).is_empty());
    }

    #[test]
    fn a_layout_change_still_needs_accept() {
        let f = Fixture::new();
        f.accepted(&f.config());
        fs::write(
            f.app.watchers(),
            serde_json::to_string_pretty(&f.config()).unwrap(),
        )
        .unwrap();
        let c = f.change();
        assert_eq!(c.lines.len(), 1);
        assert_eq!(c.lines[0].kind, LineKind::Note);
    }

    #[test]
    fn a_file_changed_between_the_check_and_accept_is_not_accepted() {
        let f = Fixture::new();
        f.accepted(&f.config());
        let before = fs::read(f.app.accepted()).unwrap();
        let mut v = f.config();
        v["watchers"][0]["bin"] = json!(f.codex2);
        f.write(&v);
        let shown = f.change();
        // Another edit after the owner saw the list.
        v["watchers"][0]["id"] = json!("OTHER");
        f.write(&v);
        let e = accept(&f.app, &shown).unwrap_err();
        assert!(e.contains("changed again"), "{e}");
        assert_eq!(fs::read(f.app.accepted()).unwrap(), before);
    }

    #[test]
    fn a_config_that_fails_the_check_cannot_be_accepted() {
        let f = Fixture::new();
        f.accepted(&f.config());
        let mut v = f.config();
        v["watchers"][0]["bin"] = json!(f.project.join("missing.exe"));
        f.write(&v);
        let c = f.change();
        assert!(!c.can_accept() && c.can_revert());
        assert!(c.current.is_none());
        assert!(c.error.as_deref().unwrap().contains("\"bin\""), "{c:?}");
        assert!(c.lines.is_empty());
        let before = fs::read(f.app.accepted()).unwrap();
        let e = accept(&f.app, &c).unwrap_err();
        assert!(e.starts_with("this file cannot be accepted"), "{e}");
        assert_eq!(fs::read(f.app.accepted()).unwrap(), before);
    }

    #[test]
    fn accept_refuses_a_change_shown_with_an_error() {
        // Even if the file on disk now passes, a change that was shown as
        // failing the check is not accepted.
        let f = Fixture::new();
        f.write(&f.config());
        let mut shown = f.change();
        shown.error = Some("watchers.json: \"bin\" ...".to_owned());
        assert!(accept(&f.app, &shown).is_err());
        assert!(!f.app.accepted().exists());
    }

    #[test]
    fn revert_keeps_the_rejected_file() {
        let f = Fixture::new();
        f.accepted(&f.config());
        let good = fs::read(f.app.accepted()).unwrap();
        let mut v = f.config();
        v["watchers"][0]["bin"] = json!(f.codex2);
        f.write(&v);
        let edited = fs::read(f.app.watchers()).unwrap();

        let saved = revert(&f.app).unwrap().unwrap();
        assert_eq!(fs::read(f.app.watchers()).unwrap(), good);
        assert_eq!(fs::read(&saved).unwrap(), edited);
        assert!(matches!(check(&f.app).unwrap(), Check::Accepted(_)));
        let name = saved.file_name().unwrap().to_str().unwrap();
        // watchers.rejected-YYYYMMDDTHHMMSSZ.json
        let stamp = name
            .strip_prefix("watchers.rejected-")
            .and_then(|s| s.strip_suffix(".json"))
            .unwrap();
        assert!(cq::timefmt::parse_id_stamp(stamp).is_some(), "{name}");
        // No temporary files are left in the app folder.
        let mut names: Vec<_> = fs::read_dir(f.app.config_dir())
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        assert_eq!(names, ["accepted.json", "watchers.json", name]);
    }

    #[test]
    fn two_reverts_keep_two_rejected_files() {
        let f = Fixture::new();
        f.accepted(&f.config());
        let mut v = f.config();
        v["watchers"][0]["bin"] = json!(f.codex2);
        f.write(&v);
        let first = fs::read(f.app.watchers()).unwrap();
        let a = revert(&f.app).unwrap().unwrap();
        v["watchers"][0]["id"] = json!("OTHER");
        f.write(&v);
        let second = fs::read(f.app.watchers()).unwrap();
        let b = revert(&f.app).unwrap().unwrap();
        assert_ne!(a, b);
        assert_eq!(rejected_files(&f).len(), 2);
        assert_eq!(fs::read(a).unwrap(), first);
        assert_eq!(fs::read(b).unwrap(), second);
    }

    #[test]
    fn revert_without_an_accepted_copy_is_an_error() {
        let f = Fixture::new();
        f.write(&f.config());
        let e = revert(&f.app).unwrap_err();
        assert!(e.contains("nothing was accepted"), "{e}");
        assert!(rejected_files(&f).is_empty());
    }

    #[test]
    fn revert_with_no_config_and_no_copy_is_an_error() {
        let f = Fixture::new();
        let e = revert(&f.app).unwrap_err();
        assert!(e.contains("nothing was accepted"), "{e}");
        assert!(!f.app.watchers().exists());
        assert!(rejected_files(&f).is_empty());
    }

    #[test]
    fn a_deleted_config_shows_every_watcher_removed() {
        let f = Fixture::new();
        f.accepted(&f.config());
        fs::remove_file(f.app.watchers()).unwrap();
        let c = f.change();
        assert_eq!(c.hash, None);
        assert_eq!(texts(&c, LineKind::Removed).len(), 5);

        // Revert brings the file back, with nothing to save as rejected.
        assert_eq!(revert(&f.app).unwrap(), None);
        assert!(matches!(check(&f.app).unwrap(), Check::Accepted(_)));
        assert!(rejected_files(&f).is_empty());

        // Accept of the deletion removes the accepted copy too.
        fs::remove_file(f.app.watchers()).unwrap();
        assert_eq!(accept(&f.app, &f.change()).unwrap(), None);
        assert_eq!(check(&f.app).unwrap(), Check::NoConfig);
    }

    #[test]
    fn an_accepted_config_that_no_longer_passes_is_an_error() {
        let f = Fixture::new();
        f.accepted(&f.config());
        fs::remove_file(&f.codex).unwrap();
        let e = check(&f.app).unwrap_err();
        assert!(e.contains("watchers.json") && e.contains("\"bin\""), "{e}");
    }

    #[test]
    fn an_unreadable_file_blocks_no_accepted_entry_and_cannot_be_accepted() {
        let f = Fixture::new();
        f.accepted(&f.config());
        // A folder in its place: reading it fails, but not as "not found".
        fs::remove_file(f.app.watchers()).unwrap();
        fs::create_dir(f.app.watchers()).unwrap();
        let c = f.change();
        assert_eq!(c.hash, None);
        assert!(!c.first_run && c.current.is_none());
        assert_eq!(c.accepted.as_ref().map(|c| c.watchers.len()), Some(2));
        assert!(!c.can_accept(), "{c:?}");
        // Accept refuses, so it cannot delete the accepted copy.
        assert!(accept(&f.app, &c).is_err());
        assert!(f.app.accepted().is_file());
        // No copy yet: a first run that nothing starts from.
        fs::remove_file(f.app.accepted()).unwrap();
        let c = f.change();
        assert!(c.first_run && c.accepted.is_none() && !c.can_accept());
    }

    #[test]
    fn an_unreadable_accepted_copy_is_an_error() {
        let f = Fixture::new();
        f.write(&f.config());
        fs::create_dir(f.app.accepted()).unwrap();
        assert!(check(&f.app).is_err());
    }

    #[test]
    fn a_failing_accepted_copy_and_a_changed_file_show_every_watcher_new() {
        let f = Fixture::new();
        f.accepted(&f.config());
        let mut v = f.config();
        v["watchers"][0]["bin"] = json!(f.codex2);
        f.write(&v);
        // The accepted copy's `agy` is gone; the new file does not use it.
        v["watchers"].as_array_mut().unwrap().remove(1);
        f.write(&v);
        fs::remove_file(&f.agy).unwrap();
        let c = f.change();
        assert!(c.accepted.is_none() && c.can_accept() && c.can_revert());
        assert_eq!(c.lines[0].kind, LineKind::Note);
        assert!(c.lines[0].text.contains("no longer passes"), "{c:?}");
        assert!(texts(&c, LineKind::Added).contains(&"worker-a-codex: new watcher".to_owned()));
        assert!(texts(&c, LineKind::Removed).is_empty());
    }

    #[test]
    fn non_utf8_bytes_cannot_be_accepted() {
        let f = Fixture::new();
        f.accepted(&f.config());
        fs::write(f.app.watchers(), b"{\"version\": 2, \xff}").unwrap();
        let c = f.change();
        assert!(c.error.as_deref().unwrap().contains("not UTF-8"), "{c:?}");
        assert!(accept(&f.app, &c).is_err());
    }

    #[test]
    fn a_deleted_accepted_copy_needs_accept_again() {
        let f = Fixture::new();
        f.accepted(&f.config());
        fs::remove_file(f.app.accepted()).unwrap();
        let c = f.change();
        assert!(c.first_run && !c.can_revert());
        assert!(texts(&c, LineKind::Added).contains(&"worker-a-codex: new watcher".to_owned()));
    }

    #[test]
    fn the_stamp_changes_when_a_file_changes() {
        let f = Fixture::new();
        let empty = stamp(&f.app);
        assert_eq!(empty, Stamp([None, None]));
        f.write(&f.config());
        let written = stamp(&f.app);
        assert_ne!(written, empty);
        assert_eq!(stamp(&f.app), written);
        f.accepted(&f.config());
        assert_ne!(stamp(&f.app), written);
    }
}
