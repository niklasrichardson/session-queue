//! The watchers config, `watchers.toml`, in the settings folder.
//!
//! ```toml
//! version = 1
//! cq = "D:/Tools/cq.exe"
//!
//! [[watchers]]
//! name = "worker-a-codex"
//! mode = "codex"
//! id = "THREAD_ID"
//! bin = "D:/Tools/codex.exe"
//! ```
//!
//! The config names programs that the app starts, so it is checked strictly:
//! unknown fields are an error, `cq` and every entry's `bin` are required
//! absolute paths to existing files, and every entry is a `codex` or `agy`
//! watcher. Broker and dispatch entries come in phase 2 and are refused
//! with a line that says so. Each error is one line that names the field,
//! or the line of the file if the text is not valid TOML. TOML has no
//! `null`: an optional field is left out.
//!
//! This module only reads. It starts nothing.

use std::collections::HashSet;
use std::ffi::OsString;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use toml::{Table, Value};

/// The only config version this app reads.
pub const VERSION: i64 = 1;

/// Fields of a watcher entry.
const ENTRY_FIELDS: &[&str] = &[
    "name",
    "mode",
    "id",
    "bin",
    "prompt",
    "codex_resume",
    "autostart",
    "restart",
    "cwd",
];

/// Fields of a broker entry in `start-watchers.ps1`'s config. cq-tray runs
/// broker watchers from phase 2.
const BROKER_FIELDS: &[&str] = &["broker", "allow_from", "exchange", "sandbox_sid"];

/// What `cq watch` wakes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// `--to-codex THREAD`: a Codex chat.
    Codex,
    /// `--to-agy CONVERSATION_ID`: an Antigravity CLI conversation.
    Agy,
}

impl Mode {
    pub fn as_str(self) -> &'static str {
        match self {
            Mode::Codex => "codex",
            Mode::Agy => "agy",
        }
    }
}

/// When the app starts a watcher again after it exits.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Restart {
    Never,
    OnFailure,
    Always,
}

impl Restart {
    pub fn as_str(self) -> &'static str {
        match self {
            Restart::Never => "never",
            Restart::OnFailure => "on-failure",
            Restart::Always => "always",
        }
    }
}

/// One watcher that the app owns.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Watcher {
    pub name: String,
    pub mode: Mode,
    /// The Codex thread, or the Antigravity conversation.
    pub id: String,
    /// The absolute path to `codex` or `agy`.
    pub bin: PathBuf,
    /// A fixed prompt instead of cq's default; never message text.
    pub prompt: Option<String>,
    /// `--codex-resume`; `codex` watchers only.
    pub codex_resume: bool,
    /// Start at app start. Default true.
    pub autostart: bool,
    pub restart: Restart,
    /// The working folder: `cwd`, or for a `codex` watcher without it, the
    /// settings folder. `agy` turns run in it, and the member record stores it.
    pub cwd: PathBuf,
}

impl Watcher {
    /// The arguments for `cq watch`, after the `cq` path, each one
    /// separate: never a shell line. It always names the `codex` or `agy`
    /// executable, so `cq` never looks one up on `PATH`. It never holds
    /// `--takeover`: only the owner's **Take over** adds it, for one start.
    pub fn args(&self) -> Vec<OsString> {
        let mut args: Vec<OsString> = vec!["watch".into(), "--as".into(), (&self.name).into()];
        match self.mode {
            Mode::Codex => {
                args.extend(["--to-codex".into(), (&self.id).into()]);
                args.extend(["--codex-bin".into(), self.bin.clone().into()]);
                if let Some(p) = &self.prompt {
                    args.extend(["--codex-prompt".into(), p.into()]);
                }
                if self.codex_resume {
                    args.push("--codex-resume".into());
                }
            }
            Mode::Agy => {
                args.extend(["--to-agy".into(), (&self.id).into()]);
                args.extend(["--agy-bin".into(), self.bin.clone().into()]);
                if let Some(p) = &self.prompt {
                    args.extend(["--agy-prompt".into(), p.into()]);
                }
            }
        }
        args
    }
}

/// A checked config.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Config {
    /// The absolute path to `cq`.
    pub cq: PathBuf,
    pub watchers: Vec<Watcher>,
}

/// Read and check the config at `path`. A missing file is no config, not
/// an error. `default_cwd` is the working folder of a `codex` watcher
/// without `cwd`: the settings folder. An error is one line that starts with
/// the file's path.
pub fn load(path: &Path, default_cwd: &Path) -> Result<Option<Config>, String> {
    let text = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => {
            return Err(format!(
                "{}: {}",
                shown_path(path),
                one_line(&e.to_string())
            ));
        }
    };
    parse(&text, default_cwd)
        .map(Some)
        .map_err(|e| format!("{}: {e}", shown_path(path)))
}

/// Check the config text. See `load`.
pub fn parse(text: &str, default_cwd: &Path) -> Result<Config, String> {
    let top = table(text)?;
    // The version first: a file of another version can have fields that
    // this one does not know.
    match top.get("version") {
        Some(v) if v.as_integer() == Some(VERSION) => {}
        Some(_) => return Err(format!("\"version\" must be {VERSION}")),
        None => {
            return Err(format!(
                "\"version\" is missing; it must be {VERSION}, above the first [[watchers]]"
            ));
        }
    }
    for key in top.keys() {
        match key.as_str() {
            "version" | "cq" | "watchers" => {}
            "helpers" => {
                return Err("\"helpers\" come in phase 2; this version cannot run them".to_owned());
            }
            "notify" => {
                return Err(
                    "unknown field \"notify\" (the stale seconds moved to tray.toml)".to_owned(),
                );
            }
            _ => return Err(format!("unknown field \"{}\"", one_line(key))),
        }
    }
    let cq = path_field(&top, "cq", Want::File)?.ok_or(
        "\"cq\" is required, above the first [[watchers]]: the absolute path to the cq executable",
    )?;
    let entries = match top.get("watchers") {
        Some(Value::Array(entries)) => entries,
        Some(_) => {
            return Err(
                "\"watchers\" must be a list: start each watcher with [[watchers]]".to_owned(),
            );
        }
        None => {
            return Err(
                "\"watchers\" is missing: start each watcher with [[watchers]], or write watchers = [] for none"
                    .to_owned(),
            );
        }
    };
    let mut names = HashSet::new();
    let mut watchers = Vec::with_capacity(entries.len());
    for (i, entry) in entries.iter().enumerate() {
        let w = watcher(i + 1, entry, default_cwd)?;
        if !names.insert(w.name.clone()) {
            return Err(format!(
                "watcher '{}': the name is used twice; two watchers of one name would fight",
                w.name
            ));
        }
        watchers.push(w);
    }
    Ok(Config { cq, watchers })
}

/// The top-level table of a TOML file's text. A leading byte order mark,
/// as Windows PowerShell 5.1 writes with `Set-Content -Encoding UTF8`, is
/// dropped, as `cq` does for its `config.toml`. A field that is there twice
/// is an error of the parser.
pub(crate) fn table(text: &str) -> Result<Table, String> {
    let text = text.strip_prefix('\u{FEFF}').unwrap_or(text);
    toml::from_str(text).map_err(|e| {
        format!(
            "not valid TOML ({})",
            one_line(&cq::config::located(text, &e))
        )
    })
}

/// Check entry number `n` (from 1) of `"watchers"`.
fn watcher(n: usize, entry: &Value, default_cwd: &Path) -> Result<Watcher, String> {
    let Value::Table(obj) = entry else {
        return Err(format!(
            "watcher #{n}: each entry in \"watchers\" must be a table"
        ));
    };
    // Name the entry by its name once that is known to be safe to print.
    let label = match obj.get("name").and_then(Value::as_str) {
        Some(name) if cq::names::is_valid_name(name) => format!("watcher '{name}'"),
        _ => format!("watcher #{n}"),
    };
    let fail = |msg: String| format!("{label}: {msg}");

    if let Some(field) = BROKER_FIELDS.iter().find(|f| obj.contains_key(**f)) {
        return Err(fail(format!(
            "\"{field}\" is for broker watchers, which come in phase 2; this version cannot run them"
        )));
    }
    let mode = match obj.get("mode").and_then(Value::as_str) {
        Some("codex") => Mode::Codex,
        Some("agy") => Mode::Agy,
        Some("dispatch") => {
            return Err(fail(
                "\"dispatch\" watchers come in phase 2; this version cannot run them".to_owned(),
            ));
        }
        _ => return Err(fail("\"mode\" must be \"codex\" or \"agy\"".to_owned())),
    };
    for key in obj.keys() {
        if !ENTRY_FIELDS.contains(&key.as_str()) {
            let hint = if key == "enabled" {
                " (use \"autostart\")"
            } else {
                ""
            };
            return Err(fail(format!("unknown field \"{}\"{hint}", one_line(key))));
        }
    }

    let name = match obj.get("name") {
        Some(Value::String(name)) if cq::names::is_valid_name(name) => name.clone(),
        Some(Value::String(name)) => {
            return Err(fail(format!(
                "\"name\" {name:?} is not a valid name: names must match ^[a-z0-9][a-z0-9-]{{0,31}}$"
            )));
        }
        Some(_) => return Err(fail("\"name\" must be a string".to_owned())),
        None => return Err(fail("\"name\" is missing".to_owned())),
    };
    let id = match obj.get("id") {
        Some(Value::String(id)) if !id.trim().is_empty() => id.clone(),
        _ => {
            return Err(fail(
                "\"id\" must be the thread or conversation ID".to_owned(),
            ));
        }
    };
    // cq refuses control characters and trims the ID. Refuse the spaces
    // here, so the ID the app shows is the one cq uses.
    if id.chars().any(char::is_control) {
        return Err(fail(
            "\"id\" must be on one line, with no control characters".to_owned(),
        ));
    }
    if id.trim() != id {
        return Err(fail("\"id\" must not start or end with a space".to_owned()));
    }
    // cq would read a value that starts with `-` as a flag.
    if id.trim().starts_with('-') {
        return Err(fail("\"id\" must not start with \"-\"".to_owned()));
    }
    let program = match mode {
        Mode::Codex => "codex",
        Mode::Agy => "agy",
    };
    let bin = path_field(obj, "bin", Want::File)
        .map_err(fail)?
        .ok_or_else(|| {
            fail(format!(
                "\"bin\" is required: the absolute path to {program}"
            ))
        })?;
    let prompt = match obj.get("prompt") {
        None => None,
        Some(Value::String(p)) if !p.trim().is_empty() => {
            if p.starts_with('-') {
                return Err(fail("\"prompt\" must not start with \"-\"".to_owned()));
            }
            Some(p.clone())
        }
        Some(_) => {
            return Err(fail(
                "\"prompt\" must be a non-empty string, or left out".to_owned(),
            ));
        }
    };
    let codex_resume = match obj.get("codex_resume") {
        None | Some(Value::Boolean(false)) => false,
        Some(Value::Boolean(true)) if mode != Mode::Codex => {
            return Err(fail(
                "\"codex_resume\" is for \"codex\" watchers only".to_owned(),
            ));
        }
        Some(Value::Boolean(b)) => *b,
        Some(_) => return Err(fail("\"codex_resume\" must be true or false".to_owned())),
    };
    let autostart = match obj.get("autostart") {
        None => true,
        Some(Value::Boolean(b)) => *b,
        Some(_) => return Err(fail("\"autostart\" must be true or false".to_owned())),
    };
    let restart = match obj.get("restart") {
        None => Restart::OnFailure,
        Some(Value::String(s)) if s == "on-failure" => Restart::OnFailure,
        Some(Value::String(s)) if s == "never" => Restart::Never,
        Some(Value::String(s)) if s == "always" => Restart::Always,
        Some(_) => {
            return Err(fail(
                "\"restart\" must be \"never\", \"on-failure\" or \"always\"".to_owned(),
            ));
        }
    };
    let cwd = match (path_field(obj, "cwd", Want::Folder).map_err(fail)?, mode) {
        (Some(cwd), _) => cwd,
        (None, Mode::Codex) => default_cwd.to_owned(),
        (None, Mode::Agy) => {
            return Err(fail(
                "\"cwd\" is required for \"agy\" watchers: the conversation's project folder"
                    .to_owned(),
            ));
        }
    };
    Ok(Watcher {
        name,
        mode,
        id,
        bin,
        prompt,
        codex_resume,
        autostart,
        restart,
        cwd,
    })
}

/// What a path field must name.
#[derive(Clone, Copy)]
enum Want {
    File,
    Folder,
}

/// The path in `field`, if it is there: an absolute path on
/// a local drive to an existing file or folder.
fn path_field(obj: &Table, field: &str, want: Want) -> Result<Option<PathBuf>, String> {
    let value = match obj.get(field) {
        None => return Ok(None),
        Some(value) => value,
    };
    let path = match value {
        Value::String(s) if !s.trim().is_empty() => PathBuf::from(s),
        _ => return Err(format!("\"{field}\" must be an absolute path")),
    };
    let shown = shown_path(&path);
    if !path.is_absolute() {
        return Err(format!("\"{field}\" must be an absolute path, not {shown}"));
    }
    if !on_local_drive(&path) {
        return Err(format!(
            "\"{field}\" must be on a local drive (like C:/...), not a network or device path: {shown}"
        ));
    }
    match (fs::metadata(&path), want) {
        (Ok(m), Want::File) if m.is_file() => Ok(Some(path)),
        (Ok(m), Want::Folder) if m.is_dir() => Ok(Some(path)),
        (Ok(_), Want::File) => Err(format!("\"{field}\" is not a file: {shown}")),
        (Ok(_), Want::Folder) => Err(format!("\"{field}\" is not a folder: {shown}")),
        (Err(e), _) if e.kind() == io::ErrorKind::NotFound => {
            Err(format!("\"{field}\" not found: {shown}"))
        }
        (Err(e), _) => Err(format!(
            "\"{field}\" cannot be read: {shown}: {}",
            one_line(&e.to_string())
        )),
    }
}

/// On Windows, whether `path` starts with a drive letter (`C:\`, or
/// `\\?\C:\`). A network share (`\\server\share`, `\\?\UNC\`) or a device
/// path (`\\.\`) could run a program from another computer, or wait long
/// on a slow network. Other platforms have no drive letters.
fn on_local_drive(path: &Path) -> bool {
    #[cfg(windows)]
    {
        use std::path::{Component, Prefix};
        matches!(
            path.components().next(),
            Some(Component::Prefix(p)) if matches!(p.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_))
        )
    }
    #[cfg(not(windows))]
    {
        let _ = path;
        true
    }
}

/// `s` with control characters escaped, so an error stays one line.
pub(crate) fn one_line(s: &str) -> String {
    s.chars()
        .map(|c| {
            if c.is_control() {
                c.escape_debug().to_string()
            } else {
                c.to_string()
            }
        })
        .collect()
}

/// A path for an error line. See `one_line`.
pub(crate) fn shown_path(path: &Path) -> String {
    one_line(&path.display().to_string())
}

/// A config in JSON, which tests build with `json!`, as TOML text: `cq` and
/// the other fields first, then a `[[watchers]]` table per entry.
#[cfg(test)]
pub(crate) fn toml_text(v: &serde_json::Value) -> String {
    use serde_json::Value as Json;
    fn value(v: &Json) -> String {
        match v {
            Json::String(s) => toml_edit::Value::from(s).to_string(),
            Json::Array(a) => format!("[{}]", a.iter().map(value).collect::<Vec<_>>().join(", ")),
            Json::Object(o) => {
                let fields: Vec<_> = o.iter().map(field).collect();
                format!("{{ {} }}", fields.join(", "))
            }
            Json::Null => panic!("TOML has no null"),
            other => other.to_string(),
        }
    }
    fn field((k, v): (&String, &Json)) -> String {
        format!("{} = {}", toml_edit::Key::new(k), value(v))
    }
    let (mut top, mut tables) = (String::new(), String::new());
    for (k, v) in v.as_object().unwrap() {
        match v {
            Json::Array(a) if k == "watchers" && !a.is_empty() && a.iter().all(Json::is_object) => {
                for entry in a {
                    tables.push_str("\n[[watchers]]\n");
                    for f in entry.as_object().unwrap() {
                        tables.push_str(&field(f));
                        tables.push('\n');
                    }
                }
            }
            _ => {
                top.push_str(&field((k, v)));
                top.push('\n');
            }
        }
    }
    top + &tables
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};
    use tempfile::TempDir;

    /// A temporary folder with stand-ins for `cq`, `codex` and `agy`, a
    /// project folder, and the settings folder. Nothing is ever run.
    struct Fixture {
        dir: TempDir,
        cq: PathBuf,
        codex: PathBuf,
        agy: PathBuf,
        project: PathBuf,
        app: PathBuf,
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
            let project = dir.path().join("project");
            let app = dir.path().join("app");
            fs::create_dir(&project).unwrap();
            fs::create_dir(&app).unwrap();
            Self {
                dir,
                cq,
                codex,
                agy,
                project,
                app,
            }
        }

        /// A valid config: one `codex` and one `agy` watcher.
        fn config(&self) -> Value {
            json!({
                "version": 1,
                "cq": self.cq,
                "watchers": [
                    { "name": "worker-a-codex", "mode": "codex", "id": "THREAD_ID",
                      "bin": self.codex },
                    { "name": "worker-b-agy", "mode": "agy", "id": "CONVERSATION_ID",
                      "bin": self.agy, "cwd": self.project }
                ]
            })
        }

        fn parse(&self, v: &Value) -> Result<Config, String> {
            parse(&toml_text(v), &self.app)
        }

        /// The error for `v`, which must be one line.
        fn error(&self, v: &Value) -> String {
            let e = self.parse(v).unwrap_err();
            assert!(!e.contains('\n'), "more than one line: {e}");
            e
        }

        /// The error after `change` edits the valid config.
        fn error_after(&self, change: impl FnOnce(&mut Value)) -> String {
            let mut v = self.config();
            change(&mut v);
            self.error(&v)
        }

        /// The first watcher after `change` edits the valid config.
        fn watcher_after(&self, change: impl FnOnce(&mut Value)) -> Watcher {
            let mut v = self.config();
            change(&mut v);
            self.parse(&v).unwrap().watchers.remove(0)
        }
    }

    fn remove(v: &mut Value, field: &str) {
        v.as_object_mut().unwrap().remove(field);
    }

    #[test]
    fn a_valid_config_with_defaults() {
        let f = Fixture::new();
        let c = f.parse(&f.config()).unwrap();
        assert_eq!(c.cq, f.cq);
        assert_eq!(
            c.watchers,
            vec![
                Watcher {
                    name: "worker-a-codex".into(),
                    mode: Mode::Codex,
                    id: "THREAD_ID".into(),
                    bin: f.codex.clone(),
                    prompt: None,
                    codex_resume: false,
                    autostart: true,
                    restart: Restart::OnFailure,
                    cwd: f.app.clone(),
                },
                Watcher {
                    name: "worker-b-agy".into(),
                    mode: Mode::Agy,
                    id: "CONVERSATION_ID".into(),
                    bin: f.agy.clone(),
                    prompt: None,
                    codex_resume: false,
                    autostart: true,
                    restart: Restart::OnFailure,
                    cwd: f.project.clone(),
                },
            ]
        );
    }

    #[test]
    fn every_field_set() {
        let f = Fixture::new();
        let w = f.watcher_after(|v| {
            v["watchers"][0] = json!({
                "name": "w", "mode": "codex", "id": "T", "bin": f.codex,
                "prompt": "Queue check.", "codex_resume": true, "autostart": false,
                "restart": "always", "cwd": f.project
            });
        });
        assert_eq!(w.prompt.as_deref(), Some("Queue check."));
        assert!(w.codex_resume);
        assert!(!w.autostart);
        assert_eq!(w.restart, Restart::Always);
        assert_eq!(w.cwd, f.project);
    }

    #[test]
    fn an_empty_list_is_valid() {
        let f = Fixture::new();
        let c = f
            .parse(&json!({ "version": 1, "cq": f.cq, "watchers": [] }))
            .unwrap();
        assert!(c.watchers.is_empty());
    }

    #[test]
    fn a_missing_file_is_no_config() {
        let f = Fixture::new();
        assert_eq!(load(&f.app.join("watchers.toml"), &f.app), Ok(None));
    }

    #[test]
    fn load_reads_the_file_and_names_it_in_an_error() {
        let f = Fixture::new();
        let path = f.app.join("watchers.toml");
        fs::write(&path, toml_text(&f.config())).unwrap();
        let c = load(&path, &f.app).unwrap().unwrap();
        assert_eq!(c.watchers.len(), 2);

        fs::write(&path, "version = 1\ncq = D:/cq.exe\n").unwrap();
        let e = load(&path, &f.app).unwrap_err();
        assert!(
            e.starts_with(&format!("{}: not valid TOML (line 2: ", path.display())),
            "{e}"
        );
        assert!(!e.contains('\n'), "{e}");
    }

    #[test]
    fn load_of_a_folder_is_an_error_not_no_config() {
        let f = Fixture::new();
        let path = f.app.join("watchers.toml");
        fs::create_dir(&path).unwrap();
        assert!(load(&path, &f.app).is_err());
    }

    #[test]
    fn a_config_written_by_hand() {
        let f = Fixture::new();
        let slashes = |p: &Path| p.display().to_string().replace('\\', "/");
        let text = format!(
            "# My watchers.\nversion = 1\ncq = \"{}\"\n\n[[watchers]]\nname = \"a\"\n\
             mode = \"codex\"  # the plan chat\nid = \"T\"\nbin = '{}'\n# cwd = \"C:/x\"\n\
             \n[[watchers]]\nname = \"b\"\nmode = \"agy\"\nid = \"C\"\nbin = \"{}\"\n\
             cwd = \"{}\"\nautostart = false\n",
            slashes(&f.cq),
            f.codex.display(),
            slashes(&f.agy),
            slashes(&f.project),
        );
        for text in [text.replace('\n', "\r\n"), text] {
            let c = parse(&text, &f.app).unwrap();
            assert_eq!(c.cq, PathBuf::from(slashes(&f.cq)));
            assert_eq!(c.watchers[0].bin, f.codex);
            assert_eq!(c.watchers[0].cwd, f.app);
            assert_eq!(c.watchers[1].name, "b");
            assert!(!c.watchers[1].autostart);
        }
    }

    #[test]
    fn text_that_is_not_toml_names_the_line() {
        let f = Fixture::new();
        for (text, line) in [
            ("version = 1\ncq = \n", 2),
            // Twice the same field, at the top and in a watcher.
            ("version = 1\nversion = 1\n", 2),
            ("version = 1\n[[watchers]]\nname = \"a\"\nname = \"b\"\n", 4),
            // A single backslash in double quotes.
            ("version = 1\n\ncq = \"C:\\Users\\x\"\n", 3),
            // TOML has no null.
            ("version = 1\n[[watchers]]\nprompt = null\n", 3),
            ("{ \"version\": 1 }", 1),
        ] {
            let e = parse(text, &f.app).unwrap_err();
            assert!(
                e.starts_with(&format!("not valid TOML (line {line}: ")),
                "{text}: {e}"
            );
            assert!(!e.contains('\n'), "{e}");
        }
    }

    #[test]
    fn a_top_field_below_a_watcher_is_missing_at_the_top() {
        let f = Fixture::new();
        let e = parse("[[watchers]]\nname = \"a\"\nversion = 1\n", &f.app).unwrap_err();
        assert_eq!(
            e,
            "\"version\" is missing; it must be 1, above the first [[watchers]]"
        );
        let e = parse("version = 1\n[[watchers]]\ncq = \"C:/cq.exe\"\n", &f.app).unwrap_err();
        assert!(
            e.starts_with("\"cq\" is required, above the first [[watchers]]"),
            "{e}"
        );
    }

    #[test]
    fn version_must_be_1() {
        let f = Fixture::new();
        let e = f.error_after(|v| remove(v, "version"));
        assert_eq!(
            e,
            "\"version\" is missing; it must be 1, above the first [[watchers]]"
        );
        for bad in [json!(0), json!(2), json!("1"), json!(1.0)] {
            let e = f.error_after(|v| v["version"] = bad);
            assert_eq!(e, "\"version\" must be 1");
        }
    }

    #[test]
    fn an_unknown_top_field_is_an_error() {
        let f = Fixture::new();
        let e = f.error_after(|v| v["colour"] = json!({}));
        assert_eq!(e, "unknown field \"colour\"");
        let e = f.error_after(|v| v["notify"] = json!({}));
        assert_eq!(
            e,
            "unknown field \"notify\" (the stale seconds moved to tray.toml)"
        );
    }

    #[test]
    fn helpers_are_refused_for_phase_1() {
        let f = Fixture::new();
        let e = f.error_after(|v| v["helpers"] = json!([]));
        assert!(e.starts_with("\"helpers\" come in phase 2"), "{e}");
    }

    #[test]
    fn cq_is_required_absolute_and_a_file() {
        let f = Fixture::new();
        let e = f.error_after(|v| remove(v, "cq"));
        assert!(e.starts_with("\"cq\" is required"), "{e}");
        let e = f.error_after(|v| v["cq"] = json!(""));
        assert_eq!(e, "\"cq\" must be an absolute path");
        let e = f.error_after(|v| v["cq"] = json!(7));
        assert_eq!(e, "\"cq\" must be an absolute path");
        let e = f.error_after(|v| v["cq"] = json!("cq.exe"));
        assert_eq!(e, "\"cq\" must be an absolute path, not cq.exe");
        let gone = f.dir.path().join("gone.exe");
        let e = f.error_after(|v| v["cq"] = json!(gone));
        assert_eq!(e, format!("\"cq\" not found: {}", gone.display()));
        let e = f.error_after(|v| v["cq"] = json!(f.project));
        assert_eq!(e, format!("\"cq\" is not a file: {}", f.project.display()));
    }

    #[test]
    fn watchers_must_be_a_list() {
        let f = Fixture::new();
        let e = f.error_after(|v| remove(v, "watchers"));
        assert_eq!(
            e,
            "\"watchers\" is missing: start each watcher with [[watchers]], or write watchers = [] for none"
        );
        let e = f.error_after(|v| v["watchers"] = json!({}));
        assert_eq!(
            e,
            "\"watchers\" must be a list: start each watcher with [[watchers]]"
        );
    }

    #[test]
    fn an_entry_must_be_a_table() {
        let f = Fixture::new();
        let e = f.error_after(|v| v["watchers"][1] = json!("worker-b-agy"));
        assert_eq!(e, "watcher #2: each entry in \"watchers\" must be a table");
    }

    #[test]
    fn an_unknown_entry_field_is_an_error() {
        let f = Fixture::new();
        let e = f.error_after(|v| v["watchers"][0]["colour"] = json!("red"));
        assert_eq!(e, "watcher 'worker-a-codex': unknown field \"colour\"");
        let e = f.error_after(|v| v["watchers"][0]["enabled"] = json!(true));
        assert_eq!(
            e,
            "watcher 'worker-a-codex': unknown field \"enabled\" (use \"autostart\")"
        );
    }

    #[test]
    fn name_must_be_valid() {
        let f = Fixture::new();
        let e = f.error_after(|v| remove(&mut v["watchers"][0], "name"));
        assert_eq!(e, "watcher #1: \"name\" is missing");
        let e = f.error_after(|v| v["watchers"][0]["name"] = json!(5));
        assert_eq!(e, "watcher #1: \"name\" must be a string");
        for bad in ["", "Worker", "-a", "a b", "../x", &"a".repeat(33)] {
            let e = f.error_after(|v| v["watchers"][0]["name"] = json!(bad));
            assert!(
                e.starts_with(&format!("watcher #1: \"name\" {bad:?} is not a valid name")),
                "{e}"
            );
        }
    }

    #[test]
    fn a_name_used_twice_is_an_error() {
        let f = Fixture::new();
        let e = f.error_after(|v| v["watchers"][1]["name"] = json!("worker-a-codex"));
        assert!(
            e.starts_with("watcher 'worker-a-codex': the name is used twice"),
            "{e}"
        );
    }

    #[test]
    fn mode_must_be_codex_or_agy() {
        let f = Fixture::new();
        let e = f.error_after(|v| remove(&mut v["watchers"][0], "mode"));
        assert_eq!(
            e,
            "watcher 'worker-a-codex': \"mode\" must be \"codex\" or \"agy\""
        );
        for bad in [json!("inbox"), json!("agy-session"), json!(1)] {
            let e = f.error_after(|v| v["watchers"][0]["mode"] = bad);
            assert_eq!(
                e,
                "watcher 'worker-a-codex': \"mode\" must be \"codex\" or \"agy\""
            );
        }
    }

    #[test]
    fn dispatch_entries_are_refused_for_phase_1() {
        let f = Fixture::new();
        let e = f.error_after(|v| v["watchers"][0]["mode"] = json!("dispatch"));
        assert!(
            e.starts_with("watcher 'worker-a-codex': \"dispatch\" watchers come in phase 2"),
            "{e}"
        );
    }

    #[test]
    fn broker_entries_are_refused_for_phase_1() {
        let f = Fixture::new();
        for field in BROKER_FIELDS {
            let e = f.error_after(|v| v["watchers"][1][*field] = json!(true));
            assert!(
                e.starts_with(&format!(
                    "watcher 'worker-b-agy': \"{field}\" is for broker watchers, which come in phase 2"
                )),
                "{e}"
            );
        }
    }

    #[test]
    fn id_must_be_a_non_empty_string() {
        let f = Fixture::new();
        let want = "watcher 'worker-a-codex': \"id\" must be the thread or conversation ID";
        let e = f.error_after(|v| remove(&mut v["watchers"][0], "id"));
        assert_eq!(e, want);
        for bad in [json!(""), json!("  "), json!(42)] {
            let e = f.error_after(|v| v["watchers"][0]["id"] = bad);
            assert_eq!(e, want);
        }
        let e = f.error_after(|v| v["watchers"][0]["id"] = json!("-x"));
        assert_eq!(
            e,
            "watcher 'worker-a-codex': \"id\" must not start with \"-\""
        );
    }

    #[test]
    fn bin_is_required() {
        let f = Fixture::new();
        let e = f.error_after(|v| remove(&mut v["watchers"][0], "bin"));
        assert_eq!(
            e,
            "watcher 'worker-a-codex': \"bin\" is required: the absolute path to codex"
        );
        let e = f.error_after(|v| remove(&mut v["watchers"][1], "bin"));
        assert_eq!(
            e,
            "watcher 'worker-b-agy': \"bin\" is required: the absolute path to agy"
        );
    }

    #[test]
    fn bin_must_be_an_absolute_path_to_a_file() {
        let f = Fixture::new();
        let e = f.error_after(|v| v["watchers"][0]["bin"] = json!("codex.exe"));
        assert_eq!(
            e,
            "watcher 'worker-a-codex': \"bin\" must be an absolute path, not codex.exe"
        );
        let e = f.error_after(|v| v["watchers"][0]["bin"] = json!(""));
        assert_eq!(
            e,
            "watcher 'worker-a-codex': \"bin\" must be an absolute path"
        );
        let gone = f.dir.path().join("gone.exe");
        let e = f.error_after(|v| v["watchers"][0]["bin"] = json!(gone));
        assert_eq!(
            e,
            format!(
                "watcher 'worker-a-codex': \"bin\" not found: {}",
                gone.display()
            )
        );
        let e = f.error_after(|v| v["watchers"][0]["bin"] = json!(f.project));
        assert_eq!(
            e,
            format!(
                "watcher 'worker-a-codex': \"bin\" is not a file: {}",
                f.project.display()
            )
        );
    }

    #[test]
    fn prompt_must_be_a_non_empty_string() {
        let f = Fixture::new();
        let want = "watcher 'worker-a-codex': \"prompt\" must be a non-empty string, or left out";
        for bad in [json!(""), json!(" "), json!(["a"])] {
            let e = f.error_after(|v| v["watchers"][0]["prompt"] = bad);
            assert_eq!(e, want);
        }
        let e = f.error_after(|v| v["watchers"][0]["prompt"] = json!("--takeover"));
        assert_eq!(
            e,
            "watcher 'worker-a-codex': \"prompt\" must not start with \"-\""
        );
    }

    #[test]
    fn codex_resume_is_a_bool_for_codex_only() {
        let f = Fixture::new();
        let e = f.error_after(|v| v["watchers"][0]["codex_resume"] = json!("yes"));
        assert_eq!(
            e,
            "watcher 'worker-a-codex': \"codex_resume\" must be true or false"
        );
        let w = f.watcher_after(|v| {
            v["watchers"].as_array_mut().unwrap().remove(0);
            v["watchers"][0]["codex_resume"] = json!(false);
        });
        assert!(!w.codex_resume);
        let e = f.error_after(|v| v["watchers"][1]["codex_resume"] = json!(true));
        assert_eq!(
            e,
            "watcher 'worker-b-agy': \"codex_resume\" is for \"codex\" watchers only"
        );
    }

    #[test]
    fn autostart_is_a_bool() {
        let f = Fixture::new();
        let e = f.error_after(|v| v["watchers"][0]["autostart"] = json!(1));
        assert_eq!(
            e,
            "watcher 'worker-a-codex': \"autostart\" must be true or false"
        );
        let w = f.watcher_after(|v| v["watchers"][0]["autostart"] = json!(false));
        assert!(!w.autostart);
    }

    #[test]
    fn restart_values() {
        let f = Fixture::new();
        for (text, want) in [
            ("never", Restart::Never),
            ("on-failure", Restart::OnFailure),
            ("always", Restart::Always),
        ] {
            let w = f.watcher_after(|v| v["watchers"][0]["restart"] = json!(text));
            assert_eq!(w.restart, want);
            assert_eq!(want.as_str(), text);
        }
        for bad in [json!("sometimes"), json!("on_failure"), json!(true)] {
            let e = f.error_after(|v| v["watchers"][0]["restart"] = bad);
            assert_eq!(
                e,
                "watcher 'worker-a-codex': \"restart\" must be \"never\", \"on-failure\" or \"always\""
            );
        }
    }

    #[test]
    fn cwd_is_required_for_agy() {
        let f = Fixture::new();
        let e = f.error_after(|v| remove(&mut v["watchers"][1], "cwd"));
        assert!(
            e.starts_with("watcher 'worker-b-agy': \"cwd\" is required for \"agy\" watchers"),
            "{e}"
        );
    }

    #[test]
    fn cwd_defaults_to_the_settings_folder_for_codex() {
        let f = Fixture::new();
        let w = f.watcher_after(|_| {});
        assert_eq!(w.cwd, f.app);
        let w = f.watcher_after(|v| v["watchers"][0]["cwd"] = json!(f.project));
        assert_eq!(w.cwd, f.project);
    }

    #[test]
    fn cwd_must_be_an_absolute_path_to_a_folder() {
        let f = Fixture::new();
        let e = f.error_after(|v| v["watchers"][1]["cwd"] = json!("project"));
        assert_eq!(
            e,
            "watcher 'worker-b-agy': \"cwd\" must be an absolute path, not project"
        );
        let gone = f.dir.path().join("gone");
        let e = f.error_after(|v| v["watchers"][1]["cwd"] = json!(gone));
        assert_eq!(
            e,
            format!(
                "watcher 'worker-b-agy': \"cwd\" not found: {}",
                gone.display()
            )
        );
        let e = f.error_after(|v| v["watchers"][1]["cwd"] = json!(f.agy));
        assert_eq!(
            e,
            format!(
                "watcher 'worker-b-agy': \"cwd\" is not a folder: {}",
                f.agy.display()
            )
        );
    }

    #[test]
    fn a_leading_byte_order_mark_is_accepted() {
        let f = Fixture::new();
        let text = format!("\u{FEFF}{}", toml_text(&f.config()));
        assert_eq!(parse(&text, &f.app).unwrap().watchers.len(), 2);
        let path = f.app.join("watchers.toml");
        fs::write(&path, text).unwrap();
        assert_eq!(load(&path, &f.app).unwrap().unwrap().watchers.len(), 2);
    }

    #[test]
    fn id_must_be_on_one_line_without_surrounding_spaces() {
        let f = Fixture::new();
        for bad in ["A\nB", "A\tB", "A\u{7f}"] {
            let e = f.error_after(|v| v["watchers"][0]["id"] = json!(bad));
            assert_eq!(
                e,
                "watcher 'worker-a-codex': \"id\" must be on one line, with no control characters"
            );
        }
        for bad in [" A", "A ", " -x"] {
            let e = f.error_after(|v| v["watchers"][0]["id"] = json!(bad));
            assert_eq!(
                e,
                "watcher 'worker-a-codex': \"id\" must not start or end with a space"
            );
        }
    }

    #[test]
    fn control_characters_in_keys_and_paths_are_escaped() {
        let f = Fixture::new();
        let e = f.error_after(|v| v["a\nb"] = json!(1));
        assert_eq!(e, "unknown field \"a\\nb\"");
        let e = f.error_after(|v| v["watchers"][0]["x\ny"] = json!(1));
        assert_eq!(e, "watcher 'worker-a-codex': unknown field \"x\\ny\"");
        let gone = f.dir.path().join("a\nb.exe");
        let e = f.error_after(|v| v["watchers"][0]["bin"] = json!(gone));
        let want = gone.display().to_string().replace('\n', "\\n");
        // Not found, or on Windows an invalid name; either way one line.
        assert!(e.starts_with("watcher 'worker-a-codex': \"bin\" "), "{e}");
        assert!(e.contains(&want), "{e}");
        let e = f.error_after(|v| v["cq"] = json!("rel\npath"));
        assert_eq!(e, "\"cq\" must be an absolute path, not rel\\npath");
    }

    #[cfg(windows)]
    #[test]
    fn network_and_device_paths_are_refused() {
        let f = Fixture::new();
        for bad in [
            r"\\server\share\codex.exe",
            r"\\?\UNC\server\share\codex.exe",
            r"\\.\C:\codex.exe",
            r"\\.\pipe\codex",
        ] {
            let e = f.error_after(|v| v["watchers"][0]["bin"] = json!(bad));
            assert_eq!(
                e,
                format!(
                    "watcher 'worker-a-codex': \"bin\" must be on a local drive (like C:/...), not a network or device path: {bad}"
                )
            );
        }
        let e = f.error_after(|v| v["cq"] = json!(r"\\server\share\cq.exe"));
        assert!(e.starts_with("\"cq\" must be on a local drive"), "{e}");
        let e = f.error_after(|v| v["watchers"][1]["cwd"] = json!(r"\\server\share\p"));
        assert!(e.contains("\"cwd\" must be on a local drive"), "{e}");
        // A verbatim drive path is a local drive.
        let verbatim = format!(r"\\?\{}", f.codex.display());
        let w = f.watcher_after(|v| v["watchers"][0]["bin"] = json!(verbatim));
        assert_eq!(w.bin, PathBuf::from(verbatim));
    }

    fn os(args: &[&str]) -> Vec<OsString> {
        args.iter().map(OsString::from).collect()
    }

    fn path(p: &Path) -> &str {
        p.to_str().unwrap()
    }

    #[test]
    fn args_for_codex() {
        let f = Fixture::new();
        let w = f.watcher_after(|_| {});
        assert_eq!(
            w.args(),
            os(&[
                "watch",
                "--as",
                "worker-a-codex",
                "--to-codex",
                "THREAD_ID",
                "--codex-bin",
                path(&f.codex),
            ])
        );
    }

    #[test]
    fn args_for_codex_with_prompt_and_resume() {
        let f = Fixture::new();
        let w = f.watcher_after(|v| {
            v["watchers"][0]["prompt"] = json!("Queue check; see AGENTS.md.");
            v["watchers"][0]["codex_resume"] = json!(true);
        });
        assert_eq!(
            w.args(),
            os(&[
                "watch",
                "--as",
                "worker-a-codex",
                "--to-codex",
                "THREAD_ID",
                "--codex-bin",
                path(&f.codex),
                "--codex-prompt",
                "Queue check; see AGENTS.md.",
                "--codex-resume",
            ])
        );
    }

    #[test]
    fn args_for_agy() {
        let f = Fixture::new();
        let c = f.parse(&f.config()).unwrap();
        assert_eq!(
            c.watchers[1].args(),
            os(&[
                "watch",
                "--as",
                "worker-b-agy",
                "--to-agy",
                "CONVERSATION_ID",
                "--agy-bin",
                path(&f.agy),
            ])
        );
    }

    #[test]
    fn args_for_agy_with_prompt() {
        let f = Fixture::new();
        let mut v = f.config();
        v["watchers"][1]["prompt"] = json!("Queue check as 'worker-b-agy'.");
        let c = f.parse(&v).unwrap();
        assert_eq!(
            c.watchers[1].args(),
            os(&[
                "watch",
                "--as",
                "worker-b-agy",
                "--to-agy",
                "CONVERSATION_ID",
                "--agy-bin",
                path(&f.agy),
                "--agy-prompt",
                "Queue check as 'worker-b-agy'.",
            ])
        );
    }

    #[test]
    fn args_never_hold_takeover() {
        let f = Fixture::new();
        let mut v = f.config();
        v["watchers"][0]["restart"] = json!("always");
        v["watchers"][0]["codex_resume"] = json!(true);
        for w in f.parse(&v).unwrap().watchers {
            assert!(!w.args().iter().any(|a| a == "--takeover"), "{w:?}");
        }
    }
}
