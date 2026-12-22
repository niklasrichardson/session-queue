//! **Import**: turn `start-watchers.ps1`'s `watchers.json` in the queue
//! root into cq-tray's own `watchers.json` version 2, once.
//!
//! The script's file is in the queue root, which every session can write,
//! so the import trusts none of its paths: a `cq` or `bin` that is missing,
//! relative or a bare name on `PATH` stays empty for the owner to fill in.
//! `enabled` becomes `autostart`. Broker entries come in phase 2, so they
//! are skipped with a note, as are fields that version 2 does not know.
//! An `agy` entry gets an empty `cwd`, which version 2 requires.
//!
//! The result is only written; it starts nothing. It goes through the
//! change check like any edit, so nothing runs until the owner accepts it,
//! and it fails the config check until the empty paths are filled in. An
//! existing `watchers.json` is replaced only when the owner confirms, and
//! then kept as `watchers.before-import-YYYYMMDDTHHMMSSZ.json`.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use serde_json::{Map, Value};

use crate::appdir::AppDir;
use crate::config::{VERSION, one_line, shown_path};

/// The script's fields of a broker watcher.
const BROKER_FIELDS: &[&str] = &["allow_from", "exchange", "sandbox_sid"];

/// Fields copied as they are: the config check then checks them.
const COPIED: &[&str] = &["name", "mode", "id", "prompt"];

/// The script's config in the queue root `root`. `start-watchers.ps1` also
/// takes `-Config` and `CQ_WATCHERS`; the import reads only this file.
pub fn source(root: &Path) -> PathBuf {
    root.join("watchers.json")
}

/// The script's config, turned into version 2.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Imported {
    /// The text of cq-tray's `watchers.json`.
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
    /// It wrote `watchers.json`, and kept the file it replaced here.
    Written {
        imported: Imported,
        kept: Option<PathBuf>,
    },
    /// `watchers.json` is there and `replace` was false: nothing was
    /// written. Ask the owner, then import again with `replace`.
    Exists,
}

/// Read the script's config at `source` and write it as `watchers.json`
/// in `dir`. If that file is there, write only with `replace`, after its
/// bytes are kept as `watchers.before-import-STAMP.json`; `stamp` is the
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
    fs::create_dir_all(dir.config_dir()).map_err(|e| io_error(dir.config_dir(), &e))?;
    write(&dest, imported.text.as_bytes())?;
    Ok(Outcome::Written { imported, kept })
}

/// Read and turn the script's config at `source`. A missing file is an
/// error here: the owner asked to import it.
pub fn read(source: &Path) -> Result<Imported, String> {
    let text = match fs::read_to_string(source) {
        Ok(text) => text,
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            return Err(format!(
                "no watchers.json to import: {} not found",
                shown_path(source)
            ));
        }
        Err(e) => return Err(io_error(source, &e)),
    };
    convert(&text).map_err(|e| format!("{}: {e}", shown_path(source)))
}

/// Turn the script's config text into version 2. See the module notes.
pub fn convert(text: &str) -> Result<Imported, String> {
    // A leading byte order mark, as Windows PowerShell 5.1 writes.
    let text = text.strip_prefix('\u{FEFF}').unwrap_or(text);
    let value: Value = serde_json::from_str(text)
        .map_err(|e| format!("not valid JSON ({})", one_line(&e.to_string())))?;
    let Value::Object(top) = value else {
        return Err("the config must be a JSON object".to_owned());
    };
    if top.contains_key("version") {
        return Err(
            "this is not start-watchers.ps1's config: it has a \"version\"; copy it instead"
                .to_owned(),
        );
    }
    let mut notes = Vec::new();
    let mut to_fill = Vec::new();
    for key in top.keys() {
        if key != "cq" && key != "watchers" {
            notes.push(format!("unknown field \"{}\" not imported", one_line(key)));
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
        text: render(&cq, &watchers),
        watchers: watchers.len(),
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
) -> Result<Option<Vec<(&'static str, Value)>>, String> {
    let Value::Object(obj) = entry else {
        return Err(format!(
            "watcher #{n}: each entry in \"watchers\" must be an object"
        ));
    };
    let label = match obj.get("name").and_then(Value::as_str) {
        Some(name) if cq::names::is_valid_name(name) => format!("watcher '{name}'"),
        _ => format!("watcher #{n}"),
    };
    if obj.get("broker") == Some(&Value::Bool(true)) {
        notes.push(format!("{label}: skipped; broker watchers come in phase 2"));
        return Ok(None);
    }
    let autostart = match obj.get("enabled") {
        None | Some(Value::Null) => true,
        Some(Value::Bool(b)) => *b,
        Some(_) => return Err(format!("{label}: \"enabled\" must be true or false")),
    };
    for key in obj.keys() {
        let key = key.as_str();
        if COPIED.contains(&key) || matches!(key, "bin" | "enabled" | "broker") {
            continue;
        }
        if BROKER_FIELDS.contains(&key) {
            notes.push(format!(
                "{label}: \"{key}\" not imported; it is for broker watchers"
            ));
        } else {
            notes.push(format!(
                "{label}: unknown field \"{}\" not imported",
                one_line(key)
            ));
        }
    }
    let mut fields: Vec<(&'static str, Value)> = Vec::new();
    for &key in COPIED {
        match obj.get(key) {
            None | Some(Value::Null) => {}
            Some(v) => fields.push((key, v.clone())),
        }
    }
    let bin = path(obj, "bin", &format!("{label}: bin"), to_fill, notes);
    fields.push(("bin", Value::String(bin)));
    if obj.get("mode").and_then(Value::as_str) == Some("agy") {
        // Version 2 requires the conversation's project folder; the script
        // has no such field.
        to_fill.push(format!("{label}: cwd"));
        fields.push(("cwd", Value::String(String::new())));
    }
    fields.push(("autostart", Value::Bool(autostart)));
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
            Some(format!("{:?} is a name looked up on PATH", one_line(s)))
        }
        Some(Value::String(s)) => Some(format!("{:?} is a relative path", one_line(s))),
        Some(_) => Some("it is not a string".to_owned()),
    };
    if let Some(why) = why {
        notes.push(format!("{what}: left empty; {why}"));
    }
    to_fill.push(what.to_owned());
    String::new()
}

/// The version 2 text, with the fields in a fixed order, so the owner
/// finds `cq` first and each entry's name first.
fn render(cq: &str, watchers: &[Vec<(&'static str, Value)>]) -> String {
    let json = |v: &Value| serde_json::to_string(v).unwrap_or_default();
    let mut out = format!(
        "{{\n  \"version\": {VERSION},\n  \"cq\": {},\n  \"watchers\": [",
        json(&Value::String(cq.to_owned()))
    );
    for (i, fields) in watchers.iter().enumerate() {
        out.push_str(if i == 0 { "\n    {\n" } else { ",\n    {\n" });
        let lines: Vec<String> = fields
            .iter()
            .map(|(k, v)| format!("      \"{k}\": {}", json(v)))
            .collect();
        out.push_str(&lines.join(",\n"));
        out.push_str("\n    }");
    }
    out.push_str(if watchers.is_empty() {
        "]\n}\n"
    } else {
        "\n  ]\n}\n"
    });
    out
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

/// Write through a temporary file in the same folder and a rename.
fn write(path: &Path, bytes: &[u8]) -> Result<(), String> {
    cq::fsutil::write_durable(path, bytes).map_err(|e| io_error(path, &e))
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

    /// A temporary folder with a stand-in queue root and app folder, and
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
            serde_json::from_str(&fs::read_to_string(self.app.watchers()).unwrap()).unwrap()
        }
    }

    fn s(p: &Path) -> &str {
        p.to_str().unwrap()
    }

    fn converted(v: Value) -> (Value, Imported) {
        let imported = convert(&v.to_string()).unwrap();
        (serde_json::from_str(&imported.text).unwrap(), imported)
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
                "version": 2,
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
        assert!(text.find("\"cq\"").unwrap() < text.find("\"watchers\"").unwrap());
        assert!(text.find("\"name\"").unwrap() < text.find("\"mode\"").unwrap());
        assert!(text.ends_with("}\n"));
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
    fn import_writes_watchers_json_which_waits_for_accept() {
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
        fs::write(f.app.watchers(), v.to_string()).unwrap();
        config::load(&f.app.watchers(), f.app.config_dir())
            .unwrap()
            .unwrap();
    }

    #[test]
    fn an_existing_watchers_json_is_replaced_only_with_replace_and_kept() {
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
        assert_eq!(names, ["watchers.json"]);
    }

    #[test]
    fn an_unreadable_watchers_json_is_an_error_not_replaced() {
        let f = Fixture::new();
        f.put(&json!({ "cq": s(&f.cq), "watchers": [] }));
        // A folder in its place.
        fs::create_dir_all(f.app.watchers()).unwrap();
        let err = f.import(true).unwrap_err();
        assert!(err.starts_with(&shown_path(&f.app.watchers())), "{err}");
    }

    #[test]
    fn an_empty_list_renders_as_valid_json() {
        let (v, imported) = converted(json!({ "watchers": [] }));
        assert_eq!(v, json!({ "version": 2, "cq": "", "watchers": [] }));
        assert_eq!(imported.to_fill, ["cq"]);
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
