//! Which Claude Code session owns which queue name.
//!
//! `cq watch` records its name under `members/<key>`, where the key is the
//! session's ID from the environment. After `/clear` or a compaction the
//! conversation forgets its name; the SessionStart hook (`cq session-start`)
//! looks the key up and reminds it. A name belongs to one session at a time.
//!
//! The file holds the name on line 1, the UTC time it was written on
//! line 2, the watcher's working folder on line 3 (cq-top uses it to show a
//! sleeping name beside its session), and the watcher's mode on line 4:
//! `monitor`, `inbox` for `cq watch --to-inbox`, whose watcher outlives
//! `/clear`, `codex` for `cq watch --to-codex`, which wakes a Codex chat, or
//! `agy` for `cq watch --to-agy`, which wakes an Antigravity CLI conversation.
//! Readers of the name use line 1 only, so a record from an older
//! `cq` still works; a missing or unknown mode reads as `monitor`.
//! `members/` is created on demand, so an older root without it still works.

use std::fs;
use std::path::Path;

use crate::error::{CqError, Result};
use crate::fsutil;
use crate::names::is_valid_name;
use crate::root::Root;
use crate::timefmt::{self, rfc3339};

/// Explicit agent-neutral identity, ahead of agent-specific fallbacks.
pub const ENV_GENERIC_SESSION: &str = "CQ_SESSION_ID";
/// The Claude Desktop app's `local_...` ID, intended to outlive `/clear`.
pub const ENV_HOST_SESSION: &str = "CLAUDE_CODE_HOST_SESSION_ID";
pub const ENV_SESSION: &str = "CLAUDE_CODE_SESSION_ID";
pub const MAX_KEY_LEN: usize = 64;

/// The session variables a started agent must not get: with them it would
/// read as the session that started `cq`, to `cq` (`session_key`) and to its
/// own hooks.
pub const SESSION_VARS: [&str; 5] = [
    ENV_GENERIC_SESSION,
    "CODEX_THREAD_ID",
    "CODEX_SESSION_ID",
    ENV_HOST_SESSION,
    ENV_SESSION,
];

/// Remove `SESSION_VARS` from the environment `command` passes on.
pub fn remove_session_vars(command: &mut std::process::Command) -> &mut std::process::Command {
    for name in SESSION_VARS {
        command.env_remove(name);
    }
    command
}

/// How the name's watcher delivers its lines: line 4 of the record.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// Under a Claude Code Monitor, which ends with the conversation.
    Monitor,
    /// `--to-inbox`: a background process that survives `/clear`.
    Inbox,
    /// `--to-codex`: a background process, usually outside the Codex chat
    /// it wakes.
    Codex,
    /// `--to-agy`: a background process outside the Antigravity CLI
    /// conversation it wakes.
    Agy,
    /// `--to-agy-session`: a background command of the Antigravity session
    /// it wakes.
    AgySession,
}

impl Mode {
    /// The word on line 4 of the record.
    pub fn as_str(self) -> &'static str {
        match self {
            Mode::Monitor => "monitor",
            Mode::Inbox => "inbox",
            Mode::Codex => "codex",
            Mode::Agy => "agy",
            Mode::AgySession => "agy-session",
        }
    }

    /// Line 4 of a record. A missing or unknown word reads as `Monitor`.
    pub fn parse(line: Option<&str>) -> Mode {
        match line.map(str::trim) {
            Some("inbox") => Mode::Inbox,
            Some("codex") => Mode::Codex,
            Some("agy") => Mode::Agy,
            Some("agy-session") => Mode::AgySession,
            _ => Mode::Monitor,
        }
    }
}

/// The first non-empty key: CQ_SESSION_ID, Claude host ID, Claude session ID.
pub fn session_key() -> Option<String> {
    [ENV_GENERIC_SESSION, ENV_HOST_SESSION, ENV_SESSION]
        .iter()
        .filter_map(|v| std::env::var(v).ok())
        .find_map(|v| sanitise_key(&v))
}

/// The key of a `--to-codex` watcher for `name`: CQ_SESSION_ID when set,
/// else `codex-<name>`. Never a Claude Code ID: the watcher wakes a Codex
/// chat, not the Claude Code session that may have started it, and that
/// session's own record must survive.
pub fn codex_key(name: &str) -> Option<String> {
    own_key("codex", name)
}

/// The key of a `--to-agy` watcher for `name`: CQ_SESSION_ID when set,
/// else `agy-<name>`, for the same reason as `codex_key`.
pub fn agy_key(name: &str) -> Option<String> {
    own_key("agy", name)
}

/// CQ_SESSION_ID when set, else `<prefix>-<name>`.
fn own_key(prefix: &str, name: &str) -> Option<String> {
    std::env::var(ENV_GENERIC_SESSION)
        .ok()
        .and_then(|v| sanitise_key(&v))
        .or_else(|| sanitise_key(&format!("{prefix}-{name}")))
}

/// Keep `[A-Za-z0-9_-]` (any other character becomes `_`), at most 64
/// characters. `None` for an empty value.
pub fn sanitise_key(raw: &str) -> Option<String> {
    let key: String = raw
        .trim()
        .chars()
        .take(MAX_KEY_LEN)
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect();
    (!key.is_empty()).then_some(key)
}

/// Record that `key` owns `name` with a watcher in `mode`, and remove any
/// other key's record of `name`.
pub fn record(root: &Root, key: &str, name: &str, mode: Mode) -> Result<()> {
    let dir = root.members();
    fs::create_dir_all(&dir).map_err(|e| CqError::io(format!("create {}", dir.display()), e))?;
    let path = dir.join(key);
    let folder = std::env::current_dir()
        .map(|d| d.display().to_string().replace(['\r', '\n'], ""))
        .unwrap_or_default();
    let text = format!(
        "{name}\n{}\n{folder}\n{}\n",
        rfc3339(timefmt::now()),
        mode.as_str()
    );
    fsutil::write_atomic(&root.tmp(), &path, text.as_bytes())
        .map_err(|e| CqError::io(format!("write {}", path.display()), e))?;
    for (other, n) in members(root) {
        if n == name && other != key {
            let _ = fs::remove_file(dir.join(other));
        }
    }
    Ok(())
}

/// The name `key` owns, if any.
pub fn name_for(root: &Root, key: &str) -> Option<String> {
    read_name(&root.members().join(key))
}

/// The watcher mode `key` last recorded. `Monitor` when the record has no
/// mode line (an older `cq`) or no record exists.
pub fn mode_for(root: &Root, key: &str) -> Mode {
    let text = fs::read_to_string(root.members().join(key)).unwrap_or_default();
    Mode::parse(text.lines().nth(3))
}

/// The watcher mode last recorded for `name`, by whichever session owns
/// it. `None` when no session record names it.
pub fn mode_of_name(root: &Root, name: &str) -> Option<Mode> {
    members(root)
        .into_iter()
        .find(|(_, n)| n == name)
        .map(|(key, _)| mode_for(root, &key))
}

/// Remove every record of `name`. Returns the keys removed.
pub fn leave(root: &Root, name: &str) -> Result<Vec<String>> {
    let dir = root.members();
    let mut removed = Vec::new();
    for (key, n) in members(root) {
        if n != name {
            continue;
        }
        let path = dir.join(&key);
        match fs::remove_file(&path) {
            Ok(()) => removed.push(key),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(CqError::io(format!("remove {}", path.display()), e)),
        }
    }
    Ok(removed)
}

/// Every `(key, name)` record, sorted by key. A missing `members/` gives an
/// empty list; unreadable records are skipped.
pub fn members(root: &Root) -> Vec<(String, String)> {
    members_checked(root).map(|m| m.records).unwrap_or_default()
}

/// The records in `members/`, and how many entries could not be read.
#[derive(Debug, Default)]
pub struct Members {
    /// Every `(key, name)` record, sorted by key.
    pub records: Vec<(String, String)>,
    /// Entries that are not a readable record: not a file, a key that is
    /// not UTF-8, a read error, or no valid name on line 1. A record
    /// removed while it is listed is not counted.
    pub unreadable: usize,
}

/// Like `members`, but a reader can tell a short list from a complete one:
/// it counts the entries it skips, and returns an error listing
/// `members/`. A missing `members/` gives no records.
pub fn members_checked(root: &Root) -> std::io::Result<Members> {
    let rd = match fs::read_dir(root.members()) {
        Ok(rd) => rd,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Members::default()),
        Err(e) => return Err(e),
    };
    let mut out = Members::default();
    for entry in rd {
        match read_entry(entry) {
            Entry::Record(key, name) => out.records.push((key, name)),
            Entry::Gone => {}
            Entry::Unreadable => out.unreadable += 1,
        }
    }
    out.records.sort();
    Ok(out)
}

enum Entry {
    Record(String, String),
    Gone,
    Unreadable,
}

fn read_entry(entry: std::io::Result<fs::DirEntry>) -> Entry {
    let Ok(entry) = entry else {
        return Entry::Unreadable;
    };
    if !entry.file_type().map(|t| t.is_file()).unwrap_or(false) {
        return Entry::Unreadable;
    }
    let Ok(key) = entry.file_name().into_string() else {
        return Entry::Unreadable;
    };
    match fs::read_to_string(entry.path()) {
        Ok(text) => match parse_name(&text) {
            Some(name) => Entry::Record(key, name),
            None => Entry::Unreadable,
        },
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Entry::Gone,
        Err(_) => Entry::Unreadable,
    }
}

fn read_name(path: &Path) -> Option<String> {
    parse_name(&fs::read_to_string(path).ok()?)
}

/// The valid name on line 1 of a record.
fn parse_name(text: &str) -> Option<String> {
    let name = text.lines().next()?.trim();
    is_valid_name(name).then(|| name.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys() {
        assert_eq!(
            sanitise_key("local_ab12-CD").as_deref(),
            Some("local_ab12-CD")
        );
        assert_eq!(sanitise_key("a:b/c\\d").as_deref(), Some("a_b_c_d"));
        assert_eq!(sanitise_key(&"x".repeat(80)).map(|k| k.len()), Some(64));
        assert_eq!(sanitise_key(""), None);
        assert_eq!(sanitise_key("  "), None);
    }

    #[test]
    fn modes_round_trip_and_unknown_reads_as_monitor() {
        for m in [
            Mode::Monitor,
            Mode::Inbox,
            Mode::Codex,
            Mode::Agy,
            Mode::AgySession,
        ] {
            assert_eq!(Mode::parse(Some(m.as_str())), m);
        }
        assert_eq!(Mode::parse(Some(" codex ")), Mode::Codex);
        assert_eq!(Mode::parse(Some("other")), Mode::Monitor);
        assert_eq!(Mode::parse(None), Mode::Monitor);
    }

    fn temp_root() -> (tempfile::TempDir, Root) {
        let dir = tempfile::tempdir().unwrap();
        let root = Root::at(dir.path().to_path_buf());
        root.init().unwrap();
        (dir, root)
    }

    #[test]
    fn checked_listing_counts_unreadable_records() {
        let (_dir, root) = temp_root();
        let dir = root.members();
        fs::write(dir.join("k1"), "web\n2026-12-14T10:00:00Z\nD:/x\ninbox\n").unwrap();
        fs::write(dir.join("k0"), "api\n").unwrap();
        // A folder with a record's name cannot be read as a record.
        fs::create_dir(dir.join("k2")).unwrap();
        // No valid name on line 1.
        fs::write(dir.join("k3"), "not a name!\n").unwrap();
        fs::write(dir.join("k4"), "").unwrap();

        let m = members_checked(&root).unwrap();
        assert_eq!(
            m.records,
            [("k0".into(), "api".into()), ("k1".into(), "web".into())]
        );
        assert_eq!(m.unreadable, 3);
        // The plain listing skips them, as before.
        assert_eq!(members(&root), m.records);
    }

    #[test]
    fn checked_listing_of_a_missing_folder_is_empty() {
        let (_dir, root) = temp_root();
        fs::remove_dir(root.members()).unwrap();
        let m = members_checked(&root).unwrap();
        assert!(m.records.is_empty());
        assert_eq!(m.unreadable, 0);
    }

    #[test]
    fn checked_listing_returns_a_listing_error() {
        let (_dir, root) = temp_root();
        // A file where the folder should be: listing it fails.
        fs::remove_dir(root.members()).unwrap();
        fs::write(root.members(), "not a folder").unwrap();
        assert!(members_checked(&root).is_err());
        assert!(members(&root).is_empty());
    }
}
