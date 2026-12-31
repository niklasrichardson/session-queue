//! **Import**: turn `start-watchers.ps1`'s `watchers.json` in the queue
//! root into cq-tray's own `watchers.toml`, once.
//!
//! The script's file is in the queue root, which every session can write,
//! so the import trusts none of its paths: a `cq` or `bin` that is missing,
//! relative or a bare name on `PATH` stays empty for the owner to fill in.
//! `enabled` becomes `autostart`. Broker entries come in phase 2, so they
//! are skipped with a note, as are fields that `watchers.toml` does not
//! know. An `agy` entry gets an empty `cwd`, which `watchers.toml` requires.
//! A `name`, `mode`, `id` or `prompt` that is not a string is left empty
//! too. Field names are matched without case, as PowerShell does. The file
//! may be UTF-8 (with or without a byte order mark) or UTF-16 with one, as
//! Windows PowerShell 5.1's `Out-File` writes; it may be 1 MB at most.
//!
//! The result is only written; it starts nothing. It goes through the
//! change check like any edit, so nothing runs until the owner accepts it,
//! and it fails the config check until the empty fields are filled in. An
//! existing `watchers.toml` is replaced only when the owner confirms, and
//! then kept as `watchers.before-import-YYYYMMDDTHHMMSSZ.toml`.

use std::collections::HashMap;
use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};

use serde_json::{Map, Value};
use toml_edit::{ArrayOfTables, DocumentMut, Item, Table};

use crate::appdir::{self, AppDir};
use crate::config::{VERSION, one_line, shown_path};

/// The script's fields of a broker watcher.
const BROKER_FIELDS: &[&str] = &["allow_from", "exchange", "sandbox_sid"];

/// Fields copied as they are, if they are strings: the config check then
/// checks them.
const COPIED: &[&str] = &["name", "mode", "id", "prompt"];

/// The script's other fields of a watcher entry.
const ENTRY_OTHER: &[&str] = &["bin", "enabled", "broker"];

/// The top-level fields that the import reads.
const TOP_FIELDS: &[&str] = &["cq", "watchers", "version"];

/// The largest source file the import reads. A real one is a few KB.
pub const MAX_BYTES: u64 = 1024 * 1024;

/// The longest value quoted in a note, in characters.
const QUOTE_MAX: usize = 60;

/// The script's config in the queue root `root`. `start-watchers.ps1` also
/// takes `-Config` and `CQ_WATCHERS`; the import reads only this file.
pub fn source(root: &Path) -> PathBuf {
    root.join("watchers.json")
}

/// The script's config, turned into cq-tray's.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Imported {
    /// The text of `watchers.toml`.
    pub text: String,
    /// How many watchers it holds.
    pub watchers: usize,
    /// The fields left empty for the owner to fill in, such as `cq` or
    /// `watcher 'a': bin`.
    pub to_fill: Vec<String>,
    /// What was skipped or changed, one line each.
    pub notes: Vec<String>,
}

/// What `import` did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    /// It wrote `watchers.toml`, and kept the file it replaced here.
    Written {
        imported: Imported,
        kept: Option<PathBuf>,
    },
    /// `watchers.toml` is there and `replace` was false: nothing was
    /// written. Ask the owner, then import again with `replace`.
    Exists,
}

/// Read the script's config at `source` and write it as `watchers.toml`
/// in `dir`. If that file is there, write only with `replace`, after its
/// bytes are kept as `watchers.before-import-STAMP.toml`; `stamp` is the
/// UTC time, `YYYYMMDDTHHMMSSZ`. An error is one line.
pub fn import(source: &Path, dir: &AppDir, replace: bool, stamp: &str) -> Result<Outcome, String> {
    let imported = read(source)?;
    let dest = dir.watchers();
    let old = match fs::read(&dest) {
        Ok(bytes) => Some(bytes),
        Err(e) if e.kind() == io::ErrorKind::NotFound => None,
        Err(e) => return Err(io_error(&dest, &e)),
    };
    let kept = match old {
        Some(_) if !replace => return Ok(Outcome::Exists),
        Some(bytes) => {
            let kept = free_before_import(dir, stamp);
            write(&kept, &bytes)?;
            Some(kept)
        }
        None => None,
    };
    write(&dest, imported.text.as_bytes())?;
    Ok(Outcome::Written { imported, kept })
}

/// Read and turn the script's config at `source`. A missing file is an
/// error here: the owner asked to import it.
pub fn read(source: &Path) -> Result<Imported, String> {
    let mut bytes = Vec::new();
    let read = fs::File::open(source).and_then(|f| f.take(MAX_BYTES + 1).read_to_end(&mut bytes));
    match read {
        Ok(_) => {}
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            return Err(format!(
                "no watchers.json to import: {} not found",
                shown_path(source)
            ));
        }
        Err(e) => return Err(io_error(source, &e)),
    }
    let shown = shown_path(source);
    if bytes.len() as u64 > MAX_BYTES {
        return Err(format!(
            "{shown}: the file is over 1 MB; a watchers config is a few KB"
        ));
    }
    let text = decode(&bytes).map_err(|e| format!("{shown}: {e}"))?;
    convert(&text).map_err(|e| format!("{shown}: {e}"))
}

/// The file's text: UTF-16 with a byte order mark, as Windows PowerShell
/// 5.1's `Out-File` writes, or else UTF-8.
fn decode(bytes: &[u8]) -> Result<String, String> {
    let utf16 = |rest: &[u8], unit: fn([u8; 2]) -> u16| {
        if !rest.len().is_multiple_of(2) {
            return Err(
                "not valid UTF-16 (an odd number of bytes); save the file as UTF-8".to_owned(),
            );
        }
        let units: Vec<u16> = rest.as_chunks::<2>().0.iter().map(|c| unit(*c)).collect();
        String::from_utf16(&units)
            .map_err(|_| "not valid UTF-16; save the file as UTF-8".to_owned())
    };
    match bytes {
        [0xFF, 0xFE, rest @ ..] => utf16(rest, u16::from_le_bytes),
        [0xFE, 0xFF, rest @ ..] => utf16(rest, u16::from_be_bytes),
        // A NUL is valid UTF-8 but never in a JSON file: this is UTF-16
        // without a byte order mark.
        _ if bytes.iter().take(16).any(|&b| b == 0) => {
            Err("it looks like UTF-16 without a byte order mark; save the file as UTF-8".to_owned())
        }
        _ => String::from_utf8(bytes.to_vec())
            .map_err(|_| "not UTF-8 text; save the file as UTF-8".to_owned()),
    }
}

/// Turn the script's config text into cq-tray's. See the module notes.
pub fn convert(text: &str) -> Result<Imported, String> {
    // A leading byte order mark, as Windows PowerShell 5.1 writes.
    let text = text.strip_prefix('\u{FEFF}').unwrap_or(text);
    let value: Value = serde_json::from_str(text).map_err(|e| {
        let mut msg = format!("not valid JSON ({})", one_line(&e.to_string()));
        // PowerShell 7's ConvertFrom-Json accepts comments; serde_json
        // does not, and its message would not say so. Only a hint: a
        // broken string can make a `//` look outside one.
        if has_comment(text) {
            msg.push_str("; if it has comments (// or /* */), remove them: start-watchers.ps1 accepts them, plain JSON does not");
        }
        msg
    })?;
    let Value::Object(top) = value else {
        return Err("the config must be a JSON object".to_owned());
    };
    let top = folded(&top, TOP_FIELDS, "the config")?;
    if top.contains_key("version") {
        return Err("this is not start-watchers.ps1's config: it has a \"version\"".to_owned());
    }
    let mut notes = Vec::new();
    let mut to_fill = Vec::new();
    for key in top.keys() {
        if key != "cq" && key != "watchers" {
            notes.push(format!("unknown field {} not imported", quoted(key)));
        }
    }
    let cq = path(&top, "cq", "cq", &mut to_fill, &mut notes);
    let entries = match top.get("watchers") {
        Some(Value::Array(entries)) => entries,
        Some(_) => return Err("\"watchers\" must be a list".to_owned()),
        None => return Err("\"watchers\" is missing; it must be a list".to_owned()),
    };
    let mut watchers = Vec::with_capacity(entries.len());
    for (i, entry) in entries.iter().enumerate() {
        if let Some(w) = watcher(i + 1, entry, &mut to_fill, &mut notes)? {
            watchers.push(w);
        }
    }
    Ok(Imported {
        watchers: watchers.len(),
        text: render(&cq, watchers),
        to_fill,
        notes,
    })
}

/// Turn entry number `n` (from 1). `None` for a skipped broker entry.
fn watcher(
    n: usize,
    entry: &Value,
    to_fill: &mut Vec<String>,
    notes: &mut Vec<String>,
) -> Result<Option<Table>, String> {
    let Value::Object(obj) = entry else {
        return Err(format!(
            "watcher #{n}: each entry in \"watchers\" must be an object"
        ));
    };
    let obj = &folded(
        obj,
        &[COPIED, ENTRY_OTHER, BROKER_FIELDS].concat(),
        &format!("watcher #{n}"),
    )?;
    let label = match obj.get("name").and_then(Value::as_str) {
        Some(name) if cq::names::is_valid_name(name) => format!("watcher '{name}'"),
        _ => format!("watcher #{n}"),
    };
    match obj.get("broker") {
        Some(Value::Bool(true)) => {
            notes.push(format!("{label}: skipped; broker watchers come in phase 2"));
            return Ok(None);
        }
        None | Some(Value::Null) | Some(Value::Bool(false)) => {}
        // The script stops here too.
        Some(_) => return Err(format!("{label}: \"broker\" must be true or false")),
    }
    let autostart = match obj.get("enabled") {
        None | Some(Value::Null) => true,
        Some(Value::Bool(b)) => *b,
        Some(_) => return Err(format!("{label}: \"enabled\" must be true or false")),
    };
    for key in obj.keys() {
        let key = key.as_str();
        if COPIED.contains(&key) || ENTRY_OTHER.contains(&key) {
            continue;
        }
        if BROKER_FIELDS.contains(&key) {
            notes.push(format!(
                "{label}: \"{key}\" not imported; it is for broker watchers"
            ));
        } else {
            notes.push(format!(
                "{label}: unknown field {} not imported",
                quoted(key)
            ));
        }
    }
    let mut fields = Table::new();
    for &key in COPIED {
        match obj.get(key) {
            None | Some(Value::Null) => {}
            Some(Value::String(s)) => fields[key] = toml_edit::value(s),
            Some(_) => {
                notes.push(format!("{label}: {key}: left empty; it is not a string"));
                to_fill.push(format!("{label}: {key}"));
                fields[key] = toml_edit::value("");
            }
        }
    }
    let bin = path(obj, "bin", &format!("{label}: bin"), to_fill, notes);
    fields["bin"] = toml_edit::value(bin);
    if obj.get("mode").and_then(Value::as_str) == Some("agy") {
        // An `agy` watcher needs the conversation's project folder; the
        // script has no such field.
        to_fill.push(format!("{label}: cwd"));
        fields["cwd"] = toml_edit::value("");
    }
    fields["autostart"] = toml_edit::value(autostart);
    Ok(Some(fields))
}

/// The path in `field`, if it is an absolute path; else an empty string,
/// with `what` in `to_fill` and, if a value was dropped, a note.
fn path(
    obj: &Map<String, Value>,
    field: &str,
    what: &str,
    to_fill: &mut Vec<String>,
    notes: &mut Vec<String>,
) -> String {
    let why = match obj.get(field) {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) if s.trim().is_empty() => None,
        Some(Value::String(s)) if Path::new(s).is_absolute() => return s.clone(),
        Some(Value::String(s)) if !s.contains(['/', '\\']) => {
            Some(format!("{} is a name looked up on PATH", quoted(s)))
        }
        Some(Value::String(s)) => Some(format!("{} is a relative path", quoted(s))),
        Some(_) => Some("it is not a string".to_owned()),
    };
    if let Some(why) = why {
        notes.push(format!("{what}: left empty; {why}"));
    }
    to_fill.push(what.to_owned());
    String::new()
}

/// `obj` with the names in `known` in lower case, so they are found
/// without case, as PowerShell finds them. Other names stay as they are.
/// Two names that differ only in case are an error, as in PowerShell 7's
/// `ConvertFrom-Json`.
fn folded(
    obj: &Map<String, Value>,
    known: &[&str],
    what: &str,
) -> Result<Map<String, Value>, String> {
    let mut out = Map::new();
    let mut seen: HashMap<String, &str> = HashMap::new();
    for (key, value) in obj {
        let lower = key.to_lowercase();
        if let Some(first) = seen.get(&lower) {
            return Err(format!(
                "{what}: the fields {} and {} differ only in case",
                quoted(first),
                quoted(key)
            ));
        }
        seen.insert(lower.clone(), key);
        let name = if known.contains(&lower.as_str()) {
            lower
        } else {
            key.clone()
        };
        out.insert(name, value.clone());
    }
    Ok(out)
}

/// Whether `text` has `//` or `/*` outside a string.
fn has_comment(text: &str) -> bool {
    let (mut in_string, mut escaped) = (false, false);
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if in_string {
            match c {
                _ if escaped => escaped = false,
                '\\' => escaped = true,
                '"' => in_string = false,
                _ => {}
            }
        } else if c == '"' {
            in_string = true;
        } else if c == '/' && matches!(chars.peek(), Some('/' | '*')) {
            return true;
        }
    }
    false
}

/// `s` in quotes for a note: on one line, and cut to `QUOTE_MAX`
/// characters, so a long value from the queue root cannot flood the window.
pub(crate) fn quoted(s: &str) -> String {
    // `{:?}` escapes control characters, so the note stays one line.
    if s.chars().count() <= QUOTE_MAX {
        format!("{s:?}")
    } else {
        let cut: String = s.chars().take(QUOTE_MAX).collect();
        format!("{:?}", format!("{cut}…"))
    }
}

/// The text of `watchers.toml`, with the fields in a fixed order, so the
/// owner finds `cq` first and each entry's name first.
fn render(cq: &str, watchers: Vec<Table>) -> String {
    let mut doc = DocumentMut::new();
    doc["version"] = toml_edit::value(VERSION);
    doc["cq"] = toml_edit::value(cq);
    doc["watchers"] = if watchers.is_empty() {
        toml_edit::value(toml_edit::Array::new())
    } else {
        Item::ArrayOfTables(ArrayOfTables::from_iter(watchers))
    };
    doc.to_string()
}

/// A kept file's path for `stamp` that does not exist yet: with `-2`, `-3`
/// and so on after the stamp for a second import in one second.
fn free_before_import(dir: &AppDir, stamp: &str) -> PathBuf {
    let mut path = dir.before_import(stamp);
    let mut n = 2;
    while path.exists() {
        path = dir.before_import(&format!("{stamp}-{n}"));
        n += 1;
    }
    path
}

/// See `appdir::write`.
fn write(path: &Path, bytes: &[u8]) -> Result<(), String> {
    appdir::write(path, bytes).map_err(|e| io_error(path, &e))
}

fn io_error(path: &Path, e: &io::Error) -> String {
    format!("{}: {}", shown_path(path), one_line(&e.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::check::{self, Check};
    use crate::config;
    use serde_json::json;
    use tempfile::TempDir;

    /// A temporary folder with a stand-in queue root and settings folder, and
    /// stand-ins for `cq`, `codex` and `agy`. Nothing is ever run.
    struct Fixture {
        _dir: TempDir,
        root: PathBuf,
        app: AppDir,
        cq: PathBuf,
        codex: PathBuf,
        agy: PathBuf,
        project: PathBuf,
    }

    impl Fixture {
        fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            let file = |name: &str| {
                let p = dir.path().join(name);
                fs::write(&p, "").unwrap();
                p
            };
            let (cq, codex, agy) = (file("cq.exe"), file("codex.exe"), file("agy.exe"));
            let root = dir.path().join("root");
            let project = dir.path().join("project");
            fs::create_dir(&root).unwrap();
            fs::create_dir(&project).unwrap();
            let app = AppDir::at(dir.path().join("app"));
            Self {
                _dir: dir,
                root,
                app,
                cq,
                codex,
                agy,
                project,
            }
        }

        fn source(&self) -> PathBuf {
            source(&self.root)
        }

        fn put(&self, v: &Value) {
            fs::write(self.source(), v.to_string()).unwrap();
        }

        fn import(&self, replace: bool) -> Result<Outcome, String> {
            import(&self.source(), &self.app, replace, "20261222T101500Z")
        }

        fn written(&self) -> Value {
            json_of(&fs::read_to_string(self.app.watchers()).unwrap())
        }
    }

    /// TOML text as JSON, to compare with `json!`.
    fn json_of(text: &str) -> Value {
        serde_json::to_value(config::table(text).unwrap()).unwrap()
    }

    fn s(p: &Path) -> &str {
        p.to_str().unwrap()
    }

    fn converted(v: Value) -> (Value, Imported) {
        let imported = convert(&v.to_string()).unwrap();
        (json_of(&imported.text), imported)
    }

    #[test]
    fn each_field_is_mapped() {
        let f = Fixture::new();
        let (v, imported) = converted(json!({
            "cq": s(&f.cq),
            "watchers": [
                { "name": "a", "mode": "codex", "id": "T1", "prompt": "Check the queue.",
                  "bin": s(&f.codex), "enabled": true },
                { "name": "b", "mode": "agy", "id": "C1", "bin": s(&f.agy), "enabled": false },
            ]
        }));
        assert_eq!(
            v,
            json!({
                "version": 1,
                "cq": s(&f.cq),
                "watchers": [
                    { "name": "a", "mode": "codex", "id": "T1", "prompt": "Check the queue.",
                      "bin": s(&f.codex), "autostart": true },
                    { "name": "b", "mode": "agy", "id": "C1", "bin": s(&f.agy), "cwd": "",
                      "autostart": false },
                ]
            })
        );
        assert_eq!(imported.watchers, 2);
        assert_eq!(imported.to_fill, ["watcher 'b': cwd"]);
        assert!(imported.notes.is_empty(), "{:?}", imported.notes);
        // The name comes first in each entry, and `cq` before the list.
        let text = &imported.text;
        assert!(text.starts_with("version = 1\ncq = "), "{text}");
        assert_eq!(
            text.matches("\n\n[[watchers]]\nname = ").count(),
            2,
            "{text}"
        );
        assert!(text.ends_with("cwd = \"\"\nautostart = false\n"), "{text}");
    }

    #[test]
    fn enabled_true_false_and_missing() {
        let f = Fixture::new();
        let entry = |enabled: Option<Value>| {
            let mut w = json!({ "name": "a", "mode": "codex", "id": "T", "bin": s(&f.codex) });
            if let Some(e) = enabled {
                w["enabled"] = e;
            }
            let (v, _) = converted(json!({ "cq": s(&f.cq), "watchers": [w] }));
            v["watchers"][0]["autostart"].clone()
        };
        assert_eq!(entry(Some(json!(true))), json!(true));
        assert_eq!(entry(Some(json!(false))), json!(false));
        assert_eq!(entry(None), json!(true));
        assert_eq!(entry(Some(Value::Null)), json!(true));
        let err = convert(
            &json!({ "watchers": [{ "name": "a", "mode": "codex", "id": "T", "enabled": "yes" }] })
                .to_string(),
        )
        .unwrap_err();
        assert_eq!(err, "watcher 'a': \"enabled\" must be true or false");
    }

    #[test]
    fn broker_entries_are_skipped_with_a_note() {
        let f = Fixture::new();
        let (v, imported) = converted(json!({
            "cq": s(&f.cq),
            "watchers": [
                { "name": "a", "mode": "codex", "id": "T", "bin": s(&f.codex) },
                { "name": "b", "mode": "agy", "id": "C", "broker": true, "allow_from": ["lead"],
                  "sandbox_sid": "S-1-15-2-1", "enabled": false },
                { "name": "c", "mode": "codex", "id": "T2", "bin": s(&f.codex), "broker": false,
                  "exchange": "D:/x" },
            ]
        }));
        let names: Vec<&str> = v["watchers"]
            .as_array()
            .unwrap()
            .iter()
            .map(|w| w["name"].as_str().unwrap())
            .collect();
        assert_eq!(names, ["a", "c"]);
        assert_eq!(imported.watchers, 2);
        assert_eq!(
            imported.notes,
            [
                "watcher 'b': skipped; broker watchers come in phase 2",
                "watcher 'c': \"exchange\" not imported; it is for broker watchers",
            ]
        );
        // `broker: false` is dropped without a note.
        assert!(v["watchers"][1].get("broker").is_none());
    }

    #[test]
    fn missing_relative_and_path_paths_are_left_empty() {
        let f = Fixture::new();
        let (v, imported) = converted(json!({
            "watchers": [
                { "name": "a", "mode": "codex", "id": "T" },
                { "name": "b", "mode": "codex", "id": "T", "bin": "codex" },
                { "name": "c", "mode": "codex", "id": "T", "bin": "tools/codex.exe" },
                { "name": "d", "mode": "codex", "id": "T", "bin": ".\\codex.exe" },
                { "name": "e", "mode": "codex", "id": "T", "bin": null },
                { "name": "f", "mode": "codex", "id": "T", "bin": 5 },
                { "name": "g", "mode": "codex", "id": "T", "bin": s(&f.codex) },
            ]
        }));
        assert_eq!(v["cq"], json!(""));
        for i in 0..6 {
            assert_eq!(v["watchers"][i]["bin"], json!(""), "entry {i}");
        }
        assert_eq!(v["watchers"][6]["bin"], json!(s(&f.codex)));
        assert_eq!(
            imported.to_fill,
            [
                "cq",
                "watcher 'a': bin",
                "watcher 'b': bin",
                "watcher 'c': bin",
                "watcher 'd': bin",
                "watcher 'e': bin",
                "watcher 'f': bin",
            ]
        );
        assert_eq!(
            imported.notes,
            [
                "watcher 'b': bin: left empty; \"codex\" is a name looked up on PATH",
                "watcher 'c': bin: left empty; \"tools/codex.exe\" is a relative path",
                "watcher 'd': bin: left empty; \".\\\\codex.exe\" is a relative path",
                "watcher 'f': bin: left empty; it is not a string",
            ]
        );
        let (v, imported) = converted(json!({ "cq": "cq", "watchers": [] }));
        assert_eq!(v["cq"], json!(""));
        assert_eq!(
            imported.notes,
            ["cq: left empty; \"cq\" is a name looked up on PATH"]
        );
    }

    #[test]
    fn an_absolute_path_is_kept_even_if_it_does_not_exist() {
        // The config check then says it is not found.
        let f = Fixture::new();
        let gone = f.root.join("gone.exe");
        let (v, imported) = converted(json!({ "cq": s(&gone), "watchers": [] }));
        assert_eq!(v["cq"], json!(s(&gone)));
        assert!(imported.to_fill.is_empty());
    }

    #[test]
    fn unknown_fields_are_dropped_with_a_note() {
        let f = Fixture::new();
        let (v, imported) = converted(json!({
            "cq": s(&f.cq),
            "extra": 1,
            "watchers": [
                { "name": "a", "mode": "codex", "id": "T", "bin": s(&f.codex), "colour": "red",
                  "restart": "always" },
                { "name": "Bad Name", "mode": "codex", "id": "T", "bin": s(&f.codex), "x\ny": 1 },
            ]
        }));
        assert!(v.get("extra").is_none());
        assert!(v["watchers"][0].get("colour").is_none());
        assert!(v["watchers"][0].get("restart").is_none());
        assert_eq!(
            imported.notes,
            [
                "unknown field \"extra\" not imported",
                "watcher 'a': unknown field \"colour\" not imported",
                "watcher 'a': unknown field \"restart\" not imported",
                "watcher #2: unknown field \"x\\ny\" not imported",
            ]
        );
        // An invalid name is copied; the config check refuses it.
        assert_eq!(v["watchers"][1]["name"], json!("Bad Name"));
    }

    #[test]
    fn a_malformed_or_missing_source_is_one_line() {
        let f = Fixture::new();
        let err = read(&f.source()).unwrap_err();
        assert!(err.starts_with("no watchers.json to import: "), "{err}");
        assert!(err.ends_with(" not found"), "{err}");
        for (text, want) in [
            ("{ not json", "not valid JSON"),
            ("[]", "the config must be a JSON object"),
            (
                "{\"cq\": \"cq\"}",
                "\"watchers\" is missing; it must be a list",
            ),
            ("{\"watchers\": {}}", "\"watchers\" must be a list"),
            (
                "{\"watchers\": [1]}",
                "watcher #1: each entry in \"watchers\" must be an object",
            ),
            ("{\"version\": 2, \"watchers\": []}", "it has a \"version\""),
            ("{\n\"watchers\": [\n", "not valid JSON"),
        ] {
            fs::write(f.source(), text).unwrap();
            let err = read(&f.source()).unwrap_err();
            assert!(err.contains(want), "{text}: {err}");
            assert!(err.starts_with(&shown_path(&f.source())), "{err}");
            assert!(!err.contains('\n'), "one line: {err:?}");
        }
        // Nothing is written on an error.
        assert!(f.import(true).is_err());
        assert!(!f.app.watchers().exists());
    }

    #[test]
    fn a_leading_byte_order_mark_is_accepted() {
        let f = Fixture::new();
        let text = format!("\u{FEFF}{}", json!({ "cq": s(&f.cq), "watchers": [] }));
        fs::write(f.source(), text).unwrap();
        assert_eq!(read(&f.source()).unwrap().watchers, 0);
    }

    #[test]
    fn import_writes_watchers_toml_which_waits_for_accept() {
        let f = Fixture::new();
        f.put(&json!({
            "cq": s(&f.cq),
            "watchers": [{ "name": "a", "mode": "codex", "id": "T", "bin": s(&f.codex) }]
        }));
        let Outcome::Written { imported, kept } = f.import(false).unwrap() else {
            panic!("not written");
        };
        assert_eq!(kept, None);
        assert_eq!(imported.watchers, 1);
        assert_eq!(fs::read_to_string(f.app.watchers()).unwrap(), imported.text);
        // It passes the config check, and waits for Accept.
        let config = config::load(&f.app.watchers(), f.app.config_dir()).unwrap();
        assert_eq!(config.unwrap().watchers[0].name, "a");
        match check::check(&f.app).unwrap() {
            Check::Changed(c) => assert!(c.first_run && c.can_accept(), "{c:?}"),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn an_empty_path_fails_the_config_check_until_filled_in() {
        let f = Fixture::new();
        f.put(&json!({
            "cq": "cq",
            "watchers": [{ "name": "b", "mode": "agy", "id": "C", "bin": s(&f.agy) }]
        }));
        f.import(false).unwrap();
        let err = config::load(&f.app.watchers(), f.app.config_dir()).unwrap_err();
        assert!(err.contains("\"cq\" must be an absolute path"), "{err}");
        match check::check(&f.app).unwrap() {
            Check::Changed(c) => assert!(!c.can_accept() && c.error.is_some(), "{c:?}"),
            other => panic!("{other:?}"),
        }
        // The owner fills in `cq` and `cwd`; then it passes.
        let mut v = f.written();
        v["cq"] = json!(s(&f.cq));
        v["watchers"][0]["cwd"] = json!(s(&f.project));
        fs::write(f.app.watchers(), config::toml_text(&v)).unwrap();
        config::load(&f.app.watchers(), f.app.config_dir())
            .unwrap()
            .unwrap();
    }

    #[test]
    fn an_existing_watchers_toml_is_replaced_only_with_replace_and_kept() {
        let f = Fixture::new();
        f.put(&json!({ "cq": s(&f.cq), "watchers": [] }));
        fs::create_dir_all(f.app.config_dir()).unwrap();
        fs::write(f.app.watchers(), "the owner's file").unwrap();

        assert_eq!(f.import(false).unwrap(), Outcome::Exists);
        assert_eq!(
            fs::read_to_string(f.app.watchers()).unwrap(),
            "the owner's file"
        );

        let Outcome::Written { kept, imported } = f.import(true).unwrap() else {
            panic!("not written");
        };
        let kept = kept.unwrap();
        assert_eq!(kept, f.app.before_import("20261222T101500Z"));
        assert_eq!(fs::read_to_string(&kept).unwrap(), "the owner's file");
        assert_eq!(fs::read_to_string(f.app.watchers()).unwrap(), imported.text);

        // A second import in the same second keeps its own file.
        fs::write(f.app.watchers(), "edited again").unwrap();
        let Outcome::Written { kept, .. } = f.import(true).unwrap() else {
            panic!("not written");
        };
        let kept = kept.unwrap();
        assert_eq!(kept, f.app.before_import("20261222T101500Z-2"));
        assert_eq!(fs::read_to_string(&kept).unwrap(), "edited again");
    }

    #[test]
    fn replace_without_a_file_keeps_nothing() {
        let f = Fixture::new();
        f.put(&json!({ "cq": s(&f.cq), "watchers": [] }));
        let Outcome::Written { kept, .. } = f.import(true).unwrap() else {
            panic!("not written");
        };
        assert_eq!(kept, None);
        let names: Vec<_> = fs::read_dir(f.app.config_dir())
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        assert_eq!(names, ["watchers.toml"]);
    }

    #[test]
    fn an_unreadable_watchers_toml_is_an_error_not_replaced() {
        let f = Fixture::new();
        f.put(&json!({ "cq": s(&f.cq), "watchers": [] }));
        // A folder in its place.
        fs::create_dir_all(f.app.watchers()).unwrap();
        let err = f.import(true).unwrap_err();
        assert!(err.starts_with(&shown_path(&f.app.watchers())), "{err}");
    }

    #[test]
    fn an_empty_list_renders_as_valid_toml() {
        let (v, imported) = converted(json!({ "watchers": [] }));
        assert_eq!(v, json!({ "version": 1, "cq": "", "watchers": [] }));
        assert_eq!(imported.to_fill, ["cq"]);
    }

    #[test]
    fn field_names_are_matched_without_case() {
        let f = Fixture::new();
        let (v, imported) = converted(json!({
            "CQ": s(&f.cq),
            "Watchers": [
                { "Name": "a", "MODE": "codex", "Id": "T", "Bin": s(&f.codex), "Enabled": false },
                { "name": "b", "mode": "agy", "id": "C", "Broker": true, "Allow_From": ["lead"],
                  "Sandbox_Sid": "S" },
                { "name": "c", "mode": "codex", "id": "T", "Colour": 1 },
            ]
        }));
        assert_eq!(v["cq"], json!(s(&f.cq)));
        assert_eq!(v["watchers"].as_array().unwrap().len(), 2);
        assert_eq!(
            v["watchers"][0],
            json!({ "name": "a", "mode": "codex", "id": "T", "bin": s(&f.codex), "autostart": false })
        );
        assert_eq!(
            imported.notes,
            [
                "watcher 'b': skipped; broker watchers come in phase 2",
                "watcher 'c': unknown field \"Colour\" not imported",
            ]
        );
        // `"Version"` is found too.
        let err = convert(r#"{"Version": 2, "watchers": []}"#).unwrap_err();
        assert!(err.contains("it has a \"version\""), "{err}");
    }

    #[test]
    fn two_names_that_differ_only_in_case_are_an_error() {
        // serde_json sorts the names, so either may come first.
        let err = convert(r#"{"cq": "a", "CQ": "b", "watchers": []}"#).unwrap_err();
        assert_eq!(
            err,
            "the config: the fields \"CQ\" and \"cq\" differ only in case"
        );
        let err = convert(r#"{"watchers": [{"name": "a", "enabled": true, "Enabled": false}]}"#)
            .unwrap_err();
        assert_eq!(
            err,
            "watcher #1: the fields \"Enabled\" and \"enabled\" differ only in case"
        );
    }

    #[test]
    fn broker_must_be_a_bool() {
        let err =
            convert(r#"{"watchers": [{"name": "a", "mode": "agy", "id": "C", "broker": "yes"}]}"#)
                .unwrap_err();
        assert_eq!(err, "watcher 'a': \"broker\" must be true or false");
        let (v, _) = converted(json!({
            "watchers": [{ "name": "a", "mode": "codex", "id": "T", "broker": null }]
        }));
        assert_eq!(v["watchers"].as_array().unwrap().len(), 1);
    }

    #[test]
    fn utf16_with_a_byte_order_mark_is_read() {
        let f = Fixture::new();
        let text = json!({ "cq": s(&f.cq), "watchers": [
            { "name": "a", "mode": "codex", "id": "T£", "bin": s(&f.codex) }
        ] })
        .to_string();
        for (bom, unit) in [
            ([0xFF, 0xFE], u16::to_le_bytes as fn(u16) -> [u8; 2]),
            ([0xFE, 0xFF], u16::to_be_bytes as fn(u16) -> [u8; 2]),
        ] {
            let mut bytes = bom.to_vec();
            for u in text.encode_utf16() {
                bytes.extend(unit(u));
            }
            fs::write(f.source(), &bytes).unwrap();
            let imported = read(&f.source()).unwrap();
            let v = json_of(&imported.text);
            assert_eq!(v["watchers"][0]["id"], json!("T£"));
        }
        // UTF-16 without a byte order mark: NULs in the first bytes.
        let mut bytes = Vec::new();
        for u in text.encode_utf16() {
            bytes.extend(u.to_le_bytes());
        }
        fs::write(f.source(), &bytes).unwrap();
        let err = read(&f.source()).unwrap_err();
        assert!(
            err.ends_with("it looks like UTF-16 without a byte order mark; save the file as UTF-8"),
            "{err}"
        );
        // An odd byte count, and bytes that are not UTF-8, say what to do.
        fs::write(f.source(), [0xFF, 0xFE, b'{']).unwrap();
        let err = read(&f.source()).unwrap_err();
        assert!(err.ends_with("save the file as UTF-8"), "{err}");
        fs::write(f.source(), [b'{', 0xC3, 0x28, b'}']).unwrap();
        let err = read(&f.source()).unwrap_err();
        assert!(
            err.ends_with("not UTF-8 text; save the file as UTF-8"),
            "{err}"
        );
    }

    #[test]
    fn a_field_that_is_not_a_string_is_left_empty() {
        let f = Fixture::new();
        let (v, imported) = converted(json!({
            "cq": s(&f.cq),
            "watchers": [
                { "name": "a", "mode": "codex", "id": 42, "prompt": ["x"], "bin": s(&f.codex) },
                { "name": null, "mode": "codex", "id": "T", "bin": s(&f.codex) },
            ]
        }));
        assert_eq!(v["watchers"][0]["id"], json!(""));
        assert_eq!(v["watchers"][0]["prompt"], json!(""));
        // `null` counts as left out.
        assert!(v["watchers"][1].get("name").is_none());
        assert_eq!(imported.to_fill, ["watcher 'a': id", "watcher 'a': prompt"]);
        assert_eq!(
            imported.notes,
            [
                "watcher 'a': id: left empty; it is not a string",
                "watcher 'a': prompt: left empty; it is not a string",
            ]
        );
        let e = config::parse(&imported.text, f.app.config_dir()).unwrap_err();
        assert!(e.starts_with("watcher 'a': \"id\" must be"), "{e}");
    }

    #[test]
    fn text_values_come_back_the_same() {
        let f = Fixture::new();
        for prompt in [
            "It's \"quoted\" \\ and # not a comment",
            "two\nlines\r\nand a tab\t",
            "\u{1}\u{7f} £ …",
            "'''\"\"\"",
        ] {
            let (v, imported) = converted(json!({
                "cq": s(&f.cq),
                "watchers": [{ "name": "a", "mode": "codex", "id": "T", "bin": s(&f.codex),
                               "prompt": prompt }]
            }));
            assert_eq!(v["watchers"][0]["prompt"], json!(prompt));
            let c = config::parse(&imported.text, f.app.config_dir()).unwrap();
            assert_eq!(c.watchers[0].prompt.as_deref(), Some(prompt));
        }
    }

    #[test]
    fn a_comment_is_a_hint_after_the_json_error() {
        let hint = "; if it has comments (// or /* */), remove them";
        for text in [
            "{\n  // the watchers\n  \"watchers\": []\n}",
            "{ /* x */ \"watchers\": [] }",
        ] {
            let err = convert(text).unwrap_err();
            assert!(err.starts_with("not valid JSON ("), "{err}");
            assert!(err.contains(hint), "{err}");
            assert!(!err.contains('\n'));
        }
        // `//` inside a string is not a comment.
        let err = convert(r#"{"cq": "D://x", "watchers": [}"#).unwrap_err();
        assert!(
            err.starts_with("not valid JSON") && !err.contains(hint),
            "{err}"
        );
        convert(r#"{"cq": "a//b \" // c", "watchers": []}"#).unwrap();
        // A broken string makes a `//` look outside one: the JSON error
        // stays first, so the hint cannot hide it.
        let text = "{\"watchers\": [{\"bin\": \"C:\\tools\\\", \"prompt\": \"see http://x\"}]}";
        let err = convert(text).unwrap_err();
        assert!(err.starts_with("not valid JSON ("), "{err}");
        assert!(err.contains("escape") || err.contains("line 1"), "{err}");
    }

    #[test]
    fn a_source_over_1_mb_is_refused() {
        let f = Fixture::new();
        let mut text = String::from("{\"watchers\": [], \"pad\": \"");
        text.push_str(&"x".repeat(MAX_BYTES as usize));
        text.push_str("\"}");
        fs::write(f.source(), text).unwrap();
        let err = read(&f.source()).unwrap_err();
        assert!(
            err.ends_with("the file is over 1 MB; a watchers config is a few KB"),
            "{err}"
        );
        assert!(f.import(false).is_err());
        assert!(!f.app.watchers().exists());
    }

    #[test]
    fn long_values_are_cut_in_notes() {
        let long = "a".repeat(500);
        let (_, imported) = converted(json!({ "cq": long, "watchers": [] }));
        let note = &imported.notes[0];
        assert!(note.len() < 150, "{note}");
        assert!(
            note.contains(&format!("\"{}…\"", "a".repeat(QUOTE_MAX))),
            "{note}"
        );
    }

    #[cfg(windows)]
    #[test]
    fn a_kept_network_or_device_path_fails_the_change_check() {
        let f = Fixture::new();
        for (cq, bin) in [
            (r"\\server\share\cq.exe".to_owned(), s(&f.codex).to_owned()),
            (s(&f.cq).to_owned(), r"\\.\C:\codex.exe".to_owned()),
            (
                s(&f.cq).to_owned(),
                r"\\?\UNC\server\share\codex.exe".to_owned(),
            ),
        ] {
            f.put(&json!({
                "cq": cq,
                "watchers": [{ "name": "a", "mode": "codex", "id": "T", "bin": bin }]
            }));
            let Outcome::Written { imported, .. } = f.import(true).unwrap() else {
                panic!("not written");
            };
            assert!(imported.to_fill.is_empty(), "kept as it is: {imported:?}");
            match check::check(&f.app).unwrap() {
                Check::Changed(c) => {
                    let e = c.error.clone().unwrap_or_default();
                    assert!(
                        !c.can_accept() && e.contains("must be on a local drive"),
                        "{c:?}"
                    );
                }
                other => panic!("{other:?}"),
            }
        }
    }

    #[test]
    fn the_example_file_imports() {
        let text = include_str!("../../../examples/watchers.example.json");
        let imported = convert(text).unwrap();
        assert_eq!(imported.watchers, 2);
        assert_eq!(
            imported.notes,
            [
                "cq: left empty; \"cq\" is a name looked up on PATH",
                "watcher 'worker-c-agy': skipped; broker watchers come in phase 2",
            ]
        );
        assert_eq!(
            imported.to_fill,
            [
                "cq",
                "watcher 'worker-a-codex': bin",
                "watcher 'worker-b-agy': bin",
                "watcher 'worker-b-agy': cwd",
            ]
        );
    }
}
