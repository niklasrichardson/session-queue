//! The app's own settings, `tray.toml` in the settings folder, and the
//! rules of **Start at Windows logon**. The Settings panel
//! (`ui/settings.rs`) shows them; the Run value itself is written in
//! `registry.rs`, on Windows only.
//!
//! `tray.toml` names no program, so it needs no change check (plan,
//! S13). A missing file gives the defaults. A file that cannot be read or
//! fails a check gives the defaults too, with an error, and is never
//! written over: the owner fixes or deletes it. When the app writes the
//! file, it changes only the values that changed: the owner's comments and
//! order stay, and so do fields that this version does not know, so a
//! newer version's settings survive. The app also refuses to write over a
//! file that changed since it read it.
//!
//! ```toml
//! theme = "classic"
//! toast_owned = true
//! toast_stale = true
//! stale_after_s = 90
//! ```

use std::fs;
use std::io;
use std::path::Path;

use cq::theme::{self, Palette, Role};
use toml::Value;
use toml_edit::DocumentMut;

use crate::appdir;
use crate::config::{self, one_line, shown_path};
use crate::model;
use crate::notify::Alert;

/// The fewest seconds `stale_after_s` takes: `cq status` calls a watcher
/// stopped only after 90 s without a heartbeat.
pub const STALE_MIN_S: u64 = 90;
/// The most seconds `stale_after_s` takes: one day.
pub const STALE_MAX_S: u64 = 24 * 3600;

/// The value name of the Run entry under `RUN_KEY`.
pub const RUN_VALUE: &str = "cq-tray";
/// The key, under `HKEY_CURRENT_USER`, whose values Windows starts at
/// logon. Deleting the `RUN_VALUE` value undoes **Start at Windows logon**.
pub const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";

/// The window's and the icon's colours: one of cq-top's themes.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Theme {
    /// Follows the Windows light or dark setting (owner decision Q1 (a)).
    #[default]
    Classic,
    Amber,
    Neon,
}

impl Theme {
    pub const ALL: [Theme; 3] = [Theme::Classic, Theme::Amber, Theme::Neon];

    /// The theme's `cq::theme` palette, before `Palette::resolve`.
    pub fn palette(self) -> Palette {
        match self {
            Theme::Classic => theme::CLASSIC,
            Theme::Amber => theme::AMBER,
            Theme::Neon => theme::NEON,
        }
    }

    /// The name in `tray.toml`, as cq-top names it.
    pub fn name(self) -> &'static str {
        self.palette().name
    }

    fn from_name(name: &str) -> Option<Theme> {
        Theme::ALL.into_iter().find(|t| t.name() == name)
    }
}

/// The settings, as the app uses them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Settings {
    pub theme: Theme,
    /// Toast when an owned watcher is failing, stopped on an error, gave
    /// up, or is held elsewhere.
    pub toast_owned: bool,
    /// Toast when a session's inbox watcher goes stale.
    pub toast_stale: bool,
    /// A stopped watcher the app does not own is stale when its heartbeat
    /// is older than this.
    pub stale_after_s: u64,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            theme: Theme::Classic,
            toast_owned: true,
            toast_stale: true,
            stale_after_s: model::STALE_AFTER.as_secs(),
        }
    }
}

impl Settings {
    /// Whether a toast for `alert` may show.
    pub fn toasts(&self, alert: Alert) -> bool {
        match alert {
            Alert::Failing | Alert::StoppedOnError | Alert::GaveUp | Alert::HeldElsewhere => {
                self.toast_owned
            }
            Alert::WentStale => self.toast_stale,
        }
    }

    /// `stale_after_s` as the model's `stale_after`.
    pub fn stale_after(&self) -> std::time::Duration {
        std::time::Duration::from_secs(self.stale_after_s)
    }
}

/// Check the text of `tray.toml`. A field this version does not know is
/// left alone.
pub fn parse(text: &str) -> Result<Settings, String> {
    let mut s = Settings::default();
    for (key, v) in config::table(text)? {
        match key.as_str() {
            "theme" => {
                s.theme = v.as_str().and_then(Theme::from_name).ok_or_else(|| {
                    let names: Vec<&str> = Theme::ALL.iter().map(|t| t.name()).collect();
                    format!("\"theme\" must be one of {}", names.join(", "))
                })?;
            }
            "toast_owned" => s.toast_owned = boolean(&key, &v)?,
            "toast_stale" => s.toast_stale = boolean(&key, &v)?,
            "stale_after_s" => {
                s.stale_after_s = v
                    .as_integer()
                    .and_then(|n| u64::try_from(n).ok())
                    .filter(|n| (STALE_MIN_S..=STALE_MAX_S).contains(n))
                    .ok_or_else(|| {
                        format!(
                            "\"stale_after_s\" must be a whole number from {STALE_MIN_S} to {STALE_MAX_S}"
                        )
                    })?;
            }
            _ => {}
        }
    }
    Ok(s)
}

fn boolean(key: &str, v: &Value) -> Result<bool, String> {
    v.as_bool()
        .ok_or_else(|| format!("\"{key}\" must be true or false"))
}

/// The file's text for `settings`: `old`, the text there now, with only
/// the values that differ from it changed, and the fields it leaves out
/// added. Comments, order, unknown fields and Windows line ends stay.
pub fn render(settings: &Settings, old: &str) -> Result<String, String> {
    let old = old.strip_prefix('\u{FEFF}').unwrap_or(old);
    let was = parse(old)?;
    // The comments at the top stay there, above any field added.
    let (head, body) = split_head(old);
    let mut doc: DocumentMut = body
        .parse()
        .map_err(|e: toml_edit::TomlError| format!("not valid TOML ({})", one_line(e.message())))?;
    let mut set = |key: &str, same: bool, value: toml_edit::Value| {
        match doc.get_mut(key).and_then(|item| item.as_value_mut()) {
            Some(_) if same => {}
            // The space and the comment around the old value stay.
            Some(v) => {
                let decor = v.decor().clone();
                *v = value;
                *v.decor_mut() = decor;
            }
            None => {
                doc.insert(key, toml_edit::Item::Value(value));
            }
        }
    };
    set(
        "theme",
        was.theme == settings.theme,
        settings.theme.name().into(),
    );
    set(
        "toast_owned",
        was.toast_owned == settings.toast_owned,
        settings.toast_owned.into(),
    );
    set(
        "toast_stale",
        was.toast_stale == settings.toast_stale,
        settings.toast_stale.into(),
    );
    set(
        "stale_after_s",
        was.stale_after_s == settings.stale_after_s,
        // At most `STALE_MAX_S`, so it fits.
        (settings.stale_after_s as i64).into(),
    );
    let mut text = head.to_owned();
    if !text.is_empty() && !text.ends_with('\n') {
        text.push('\n');
    }
    text.push_str(&doc.to_string());
    // `toml_edit` writes `\n` only.
    if old.contains("\r\n") {
        text = text.replace("\r\n", "\n").replace('\n', "\r\n");
    }
    Ok(text)
}

/// `text` split after the comments at its top. Comments right above the
/// first field or table, with no blank line between, belong to it and stay
/// in the second part. In a file with only comments, all are at the top.
fn split_head(text: &str) -> (&str, &str) {
    let mut at = 0;
    let mut head = 0;
    for line in text.split_inclusive('\n') {
        match line.trim_start().chars().next() {
            None => head = at,
            Some('#') => {}
            Some(_) => return text.split_at(head),
        }
        at += line.len();
    }
    (text, "")
}

/// The settings as read from `tray.toml`.
#[derive(Debug, Clone, PartialEq)]
pub struct Stored {
    /// The settings in use: the file's, or the defaults if it is missing or
    /// has an error.
    pub settings: Settings,
    /// Why the file could not be used. While set, `save` never writes.
    pub error: Option<String>,
    /// Whether `settings` came from the file, read or saved, rather than
    /// being the defaults.
    from_file: bool,
    /// The file's bytes as read; `None` if it was missing. `save` writes
    /// only over the same bytes.
    read: Option<Vec<u8>>,
}

impl Stored {
    /// Read `path`. Never fails: a missing file gives the defaults, and a
    /// bad one the defaults and an error that starts with the path.
    pub fn load(path: &Path) -> Stored {
        match fs::read(path) {
            Ok(bytes) => Stored::from_bytes(path, bytes),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Stored::defaults(None),
            Err(e) => {
                let mut s = Stored::defaults(None);
                s.error = Some(io_error(path, &e));
                s
            }
        }
    }

    /// The defaults, with no file read. `error`, if any, says why: for
    /// example, the settings folder cannot be used.
    pub fn defaults(error: Option<String>) -> Stored {
        Stored {
            settings: Settings::default(),
            error,
            from_file: false,
            read: None,
        }
    }

    /// Read `path` again, as when Settings opens. A file that now fails
    /// keeps the settings in use, the last good ones (the defaults only if
    /// there never were any), and sets the error, so a bad hand edit
    /// changes nothing while the app runs.
    pub fn reload(&mut self, path: &Path) {
        let new = Stored::load(path);
        if new.error.is_some() {
            self.error = new.error;
            self.read = new.read;
        } else {
            *self = new;
        }
    }

    fn from_bytes(path: &Path, bytes: Vec<u8>) -> Stored {
        let parsed = std::str::from_utf8(&bytes)
            .map_err(|_| "not UTF-8 text".to_owned())
            .and_then(parse);
        match parsed {
            Ok(settings) => Stored {
                settings,
                error: None,
                from_file: true,
                read: Some(bytes),
            },
            Err(e) => Stored {
                settings: Settings::default(),
                error: Some(format!("{}: {e}", shown_path(path))),
                from_file: false,
                read: Some(bytes),
            },
        }
    }

    /// Write `settings` to `path`, through a temporary file and a rename,
    /// and use them. Refused while the file has an error, or if it changed
    /// since it was read: then the file is read again (`reload`), and the
    /// error says to make the change again.
    pub fn save(&mut self, path: &Path, settings: Settings) -> Result<(), String> {
        if let Some(e) = &self.error {
            return Err(format!(
                "Not saved: {e}. Fix or delete the file, then open Settings again."
            ));
        }
        let now = match fs::read(path) {
            Ok(bytes) => Some(bytes),
            Err(e) if e.kind() == io::ErrorKind::NotFound => None,
            Err(e) => return Err(format!("Not saved: {}", io_error(path, &e))),
        };
        if now != self.read {
            self.reload(path);
            return Err(format!(
                "Not saved: {} changed since the app read it. It is read again; make the change again.",
                shown_path(path)
            ));
        }
        // Read without an error, so it is UTF-8.
        let old = self.read.as_deref().unwrap_or_default();
        let text = render(&settings, &String::from_utf8_lossy(old))
            .map_err(|e| format!("Not saved: {}: {e}", shown_path(path)))?;
        appdir::write(path, text.as_bytes())
            .map_err(|e| format!("Not saved: {}", io_error(path, &e)))?;
        self.settings = settings;
        self.from_file = true;
        self.read = Some(text.into_bytes());
        Ok(())
    }

    /// Which settings are in use, for the text shown with `error`: the
    /// last good ones, or the defaults if the file was never good.
    pub fn in_use(&self) -> &'static str {
        if self.from_file {
            "the last good settings are in use"
        } else {
            "the defaults are in use"
        }
    }
}

fn io_error(path: &Path, e: &io::Error) -> String {
    format!("{}: {}", shown_path(path), one_line(&e.to_string()))
}

/// What the Run value says, read back from the registry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Logon {
    /// No Run value: the app does not start at logon.
    Off,
    /// The Run value starts this program.
    On,
    /// The Run value starts something else, such as another copy of the
    /// app; the text is the value.
    Elsewhere(String),
}

/// The Run value's text for the program at `exe`: the absolute path in
/// double quotes, so a space in it cannot start another program. `None`
/// for a relative path or one with a double quote in it.
pub fn run_command(exe: &Path) -> Option<String> {
    let text = exe.to_str()?;
    (exe.is_absolute() && !text.contains('"')).then(|| format!("\"{text}\""))
}

/// The Run value as read from the registry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunValue {
    pub text: String,
    /// It is a `REG_EXPAND_SZ`, which the app never writes.
    pub expand: bool,
}

/// What the Run value `value` means for the program at `exe` (`None` if
/// the app cannot find its own path). The names are compared without
/// case, as Windows does.
pub fn logon(value: Option<&RunValue>, exe: Option<&Path>) -> Logon {
    match value {
        None => Logon::Off,
        Some(v) => {
            let ours = !v.expand
                && exe
                    .and_then(run_command)
                    .is_some_and(|c| c.to_lowercase() == v.text.trim().to_lowercase());
            if ours {
                Logon::On
            } else {
                Logon::Elsewhere(v.text.clone())
            }
        }
    }
}

/// The **Start at Windows logon** switch as the panel shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Switch {
    /// Ticked: a Run value is there, or could not be read.
    pub on: bool,
    pub enabled: bool,
    /// Lines under the switch, each in its role's colour.
    pub notes: Vec<(Role, String)>,
}

/// The switch for the Run value as `read` back (`Err`: it could not be
/// read). It can always be turned off, also after a failed read, so the
/// owner can always delete the value; it can be turned on only as
/// `cannot_turn_on` allows. `cq_root`: `CQ_ROOT` is set in the app's
/// environment, which a start at logon may not have.
pub fn logon_switch(
    read: Result<Option<&RunValue>, &str>,
    exe: Option<&Path>,
    accepted: bool,
    config_dir: bool,
    cq_root: bool,
) -> Switch {
    let mut notes = Vec::new();
    let (on, enabled) = match read {
        Err(e) => {
            notes.push((Role::Bad, e.to_owned()));
            notes.push((
                Role::Dim,
                "Untick to delete the Run value, if there is one.".to_owned(),
            ));
            (true, true)
        }
        Ok(value) => match logon(value, exe) {
            Logon::On => {
                let text = value.map(|v| v.text.as_str()).unwrap_or_default();
                notes.push((Role::Dim, format!("At logon, Windows runs {text}.")));
                (true, true)
            }
            Logon::Elsewhere(v) => {
                notes.push((
                    Role::Warn,
                    format!(
                        "At logon, Windows runs {v}, not this copy. Untick, then tick, to use this copy."
                    ),
                ));
                (true, true)
            }
            Logon::Off => match cannot_turn_on(accepted, config_dir) {
                Some(why) => {
                    notes.push((Role::Dim, why.to_owned()));
                    (false, false)
                }
                None => (false, true),
            },
        },
    };
    if cq_root {
        notes.push((
            Role::Dim,
            "At logon the app uses CQ_ROOT only if it is set for your Windows user.".to_owned(),
        ));
    }
    Switch { on, enabled, notes }
}

/// Why **Start at Windows logon** cannot be turned on now, if it cannot.
/// `accepted`: the config is accepted and no change waits. `config_dir`:
/// `CQ_CONFIG_DIR` is set, perhaps only for this start, so at logon the app might use
/// another folder.
pub fn cannot_turn_on(accepted: bool, config_dir: bool) -> Option<&'static str> {
    if config_dir {
        Some("CQ_CONFIG_DIR is set: at logon the app might use another settings folder.")
    } else if !accepted {
        Some("Accept a watchers config first: nothing changed may start at logon.")
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn file() -> (tempfile::TempDir, PathBuf) {
        let t = tempfile::tempdir().unwrap();
        let path = t.path().join("tray.toml");
        (t, path)
    }

    #[test]
    fn a_missing_file_gives_the_defaults_and_no_error() {
        let (_t, path) = file();
        let s = Stored::load(&path);
        assert_eq!(s.settings, Settings::default());
        assert_eq!(s.error, None);
        assert_eq!(
            Settings::default(),
            Settings {
                theme: Theme::Classic,
                toast_owned: true,
                toast_stale: true,
                stale_after_s: 90,
            }
        );
    }

    #[test]
    fn a_file_is_read() {
        let (_t, path) = file();
        let text =
            "theme = \"neon\"\ntoast_owned = false\ntoast_stale = true\nstale_after_s = 300\n";
        // With a byte order mark, as Windows PowerShell 5.1 writes.
        fs::write(&path, format!("\u{FEFF}{text}")).unwrap();
        let s = Stored::load(&path);
        assert_eq!(s.error, None);
        assert_eq!(
            s.settings,
            Settings {
                theme: Theme::Neon,
                toast_owned: false,
                toast_stale: true,
                stale_after_s: 300,
            }
        );
    }

    #[test]
    fn left_out_fields_take_the_defaults() {
        assert_eq!(
            parse("toast_stale = false\n").unwrap(),
            Settings {
                toast_stale: false,
                ..Settings::default()
            }
        );
        assert_eq!(parse("").unwrap(), Settings::default());
    }

    #[test]
    fn each_bad_value_is_an_error_that_names_the_field() {
        for (text, want) in [
            ("theme = 'neon'\n{", "not valid TOML (line 2: "),
            ("theme = 'neon'\ntheme = 'neon'", "not valid TOML (line 2: "),
            (
                "theme = 'dark'",
                "\"theme\" must be one of classic, amber, neon",
            ),
            ("theme = 1", "\"theme\" must be one of"),
            ("[theme]", "\"theme\" must be one of"),
            (
                "toast_owned = 'yes'",
                "\"toast_owned\" must be true or false",
            ),
            ("toast_stale = 1", "\"toast_stale\" must be true or false"),
            (
                "stale_after_s = 89",
                "\"stale_after_s\" must be a whole number from 90 to 86400",
            ),
            ("stale_after_s = 86401", "\"stale_after_s\" must be"),
            ("stale_after_s = 120.5", "\"stale_after_s\" must be"),
            ("stale_after_s = -1", "\"stale_after_s\" must be"),
        ] {
            let e = parse(text).unwrap_err();
            assert!(e.starts_with(want), "{text}: {e}");
        }
        for n in [90, 86400] {
            let s = parse(&format!("stale_after_s = {n}")).unwrap();
            assert_eq!(s.stale_after_s, n);
        }
    }

    #[test]
    fn a_bad_file_keeps_the_defaults_shows_an_error_and_is_never_written_over() {
        let (_t, path) = file();
        let bad = "theme = \"amber\"\nstale_after_s = 5\n";
        fs::write(&path, bad).unwrap();
        let mut s = Stored::load(&path);
        assert_eq!(s.settings, Settings::default());
        let e = s.error.clone().unwrap();
        assert!(e.contains("tray.toml: \"stale_after_s\""), "{e}");
        let want = Settings {
            theme: Theme::Neon,
            ..Settings::default()
        };
        let e = s.save(&path, want).unwrap_err();
        assert!(
            e.starts_with("Not saved:") && e.contains("Fix or delete"),
            "{e}"
        );
        assert_eq!(fs::read_to_string(&path).unwrap(), bad);
        assert_eq!(s.settings, Settings::default());
        // Not UTF-8: also an error, also kept.
        fs::write(&path, [0xff, 0xfe, 0x00]).unwrap();
        let s = Stored::load(&path);
        assert!(s.error.unwrap().contains("not UTF-8 text"));
    }

    #[test]
    fn a_folder_in_its_place_is_an_error() {
        let (_t, path) = file();
        fs::create_dir(&path).unwrap();
        let mut s = Stored::load(&path);
        assert_eq!(s.settings, Settings::default());
        assert!(s.error.is_some());
        assert!(s.save(&path, Settings::default()).is_err());
        assert!(path.is_dir());
    }

    #[test]
    fn save_writes_the_file_and_reads_back_the_same() {
        let t = tempfile::tempdir().unwrap();
        // The settings folder may not exist yet.
        let path = t.path().join("app").join("tray.toml");
        let mut s = Stored::load(&path);
        let want = Settings {
            theme: Theme::Amber,
            toast_owned: false,
            toast_stale: false,
            stale_after_s: 600,
        };
        s.save(&path, want).unwrap();
        assert_eq!(s.settings, want);
        let back = Stored::load(&path);
        assert_eq!(back.settings, want);
        assert_eq!(back.error, None);
        assert_eq!(
            fs::read_to_string(&path).unwrap(),
            "theme = \"amber\"\ntoast_owned = false\ntoast_stale = false\nstale_after_s = 600\n"
        );
        // A second save from the same `Stored` works: it wrote the file.
        s.save(&path, Settings::default()).unwrap();
        assert_eq!(Stored::load(&path).settings, Settings::default());
    }

    #[test]
    fn save_keeps_comments_order_and_unknown_fields() {
        let (_t, path) = file();
        let text = "# My settings.\n\nstale_after_s = 1_20 # two minutes\n# No toasts at night.\n\
                    toast_stale   =   true   # inbox\nwaiting_after_m = 30\ntheme = 'neon'\n\n\
                    [future] # later\na = [1, 2]\n# The end.\n";
        let want = "# My settings.\n\nstale_after_s = 1_20 # two minutes\n# No toasts at night.\n\
                    toast_stale   =   false   # inbox\nwaiting_after_m = 30\ntheme = 'neon'\n\
                    toast_owned = true\n\n[future] # later\na = [1, 2]\n# The end.\n";
        // Also with Windows line ends, which stay.
        for (text, want) in [
            (text.to_owned(), want.to_owned()),
            (text.replace('\n', "\r\n"), want.replace('\n', "\r\n")),
        ] {
            fs::write(&path, &text).unwrap();
            let mut s = Stored::load(&path);
            assert_eq!(s.error, None);
            assert_eq!(s.settings.stale_after_s, 120);
            let new = Settings {
                toast_stale: false,
                ..s.settings
            };
            s.save(&path, new).unwrap();
            assert_eq!(fs::read_to_string(&path).unwrap(), want);
            assert_eq!(Stored::load(&path).settings, new);
        }
    }

    #[test]
    fn save_into_a_file_with_only_comments_keeps_them_at_the_top() {
        let (_t, path) = file();
        for (text, head) in [
            ("# My settings.\n\n", "# My settings.\n\n"),
            // No line end after the last one, and a byte order mark.
            ("\u{FEFF}# theme = \"neon\"", "# theme = \"neon\"\n"),
        ] {
            fs::write(&path, text).unwrap();
            let mut s = Stored::load(&path);
            s.save(&path, Settings::default()).unwrap();
            assert_eq!(
                fs::read_to_string(&path).unwrap(),
                format!(
                    "{head}theme = \"classic\"\ntoast_owned = true\ntoast_stale = true\nstale_after_s = 90\n"
                )
            );
        }
    }

    #[test]
    fn save_into_a_file_with_only_a_table_keeps_the_top_comments_first() {
        let (_t, path) = file();
        let fields =
            "theme = \"classic\"\ntoast_owned = true\ntoast_stale = true\nstale_after_s = 90\n";
        for (top, rest) in [
            ("# My settings.\n", "\n[future]\na = 1\n"),
            // A comment right above the table stays with it.
            (
                "# My settings.\n\n# Mine.\n",
                "\n# For later.\n[future]\na = 1\n",
            ),
            ("", "# For later.\n[future]\na = 1\n"),
        ] {
            for end in ["\n", "\r\n"] {
                fs::write(&path, format!("{top}{rest}").replace('\n', end)).unwrap();
                let mut s = Stored::load(&path);
                s.save(&path, Settings::default()).unwrap();
                assert_eq!(
                    fs::read_to_string(&path).unwrap(),
                    format!("{top}{fields}{rest}").replace('\n', end)
                );
            }
        }
    }

    #[test]
    fn save_adds_fields_after_a_last_line_without_a_line_end() {
        let (_t, path) = file();
        fs::write(&path, "theme = \"neon\" # mine").unwrap();
        let mut s = Stored::load(&path);
        s.save(&path, Settings::default()).unwrap();
        assert_eq!(
            fs::read_to_string(&path).unwrap(),
            "theme = \"classic\" # mine\ntoast_owned = true\ntoast_stale = true\nstale_after_s = 90\n"
        );
    }

    #[test]
    fn a_file_changed_since_it_was_read_is_not_written_over() {
        let (_t, path) = file();
        fs::write(&path, "theme = \"amber\"\n").unwrap();
        let mut s = Stored::load(&path);
        // The owner edits it while the app runs.
        let edited = "theme = \"neon\"\ntoast_owned = false\n";
        fs::write(&path, edited).unwrap();
        let e = s.save(&path, Settings::default()).unwrap_err();
        assert!(e.contains("changed since the app read it"), "{e}");
        assert_eq!(fs::read_to_string(&path).unwrap(), edited);
        // It is read again: the edit is in use, and the next save works.
        assert_eq!(s.settings.theme, Theme::Neon);
        assert!(!s.settings.toast_owned);
        s.save(&path, Settings::default()).unwrap();
        assert_eq!(Stored::load(&path).settings, Settings::default());
        // Made while the app ran with no file: also not written over.
        let (_t, path) = file();
        let mut s = Stored::load(&path);
        fs::write(&path, "theme = \"amber\"\n").unwrap();
        assert!(s.save(&path, Settings::default()).is_err());
        assert_eq!(s.settings.theme, Theme::Amber);
        // Deleted while the app ran: read again as the defaults.
        fs::remove_file(&path).unwrap();
        assert!(s.save(&path, Settings::default()).is_err());
        assert_eq!(s.settings, Settings::default());
        assert!(!path.exists());
    }

    #[test]
    fn theme_names_are_cq_tops() {
        let names: Vec<&str> = Theme::ALL.iter().map(|t| t.name()).collect();
        let top: Vec<&str> = theme::PALETTES.iter().map(|p| p.name).collect();
        assert_eq!(names, top);
        assert_eq!(Theme::default(), Theme::Classic);
    }

    #[test]
    fn the_toast_switches_cover_every_alert() {
        let all = [
            Alert::Failing,
            Alert::StoppedOnError,
            Alert::GaveUp,
            Alert::HeldElsewhere,
            Alert::WentStale,
        ];
        let on = Settings::default();
        assert!(all.iter().all(|a| on.toasts(*a)));
        let no_owned = Settings {
            toast_owned: false,
            ..on
        };
        let no_stale = Settings {
            toast_stale: false,
            ..on
        };
        for a in all {
            assert_eq!(no_owned.toasts(a), a == Alert::WentStale, "{a:?}");
            assert_eq!(no_stale.toasts(a), a != Alert::WentStale, "{a:?}");
        }
        assert_eq!(on.stale_after(), model::STALE_AFTER);
    }

    #[test]
    fn the_run_value_is_the_quoted_absolute_path() {
        let exe = if cfg!(windows) {
            PathBuf::from(r"C:\Program Files\cq\cq-tray.exe")
        } else {
            PathBuf::from("/opt/cq tools/cq-tray")
        };
        let want = format!("\"{}\"", exe.display());
        assert_eq!(run_command(&exe), Some(want.clone()));
        assert_eq!(run_command(Path::new("cq-tray.exe")), None);
        assert_eq!(run_command(Path::new("bin/cq-tray")), None);
        let quoted = if cfg!(windows) {
            PathBuf::from(r#"C:\a"b\cq-tray.exe"#)
        } else {
            PathBuf::from("/a\"b/cq-tray")
        };
        assert_eq!(run_command(&quoted), None);
        // Read back.
        let bare = exe.display().to_string();
        let exe = Some(exe.as_path());
        assert_eq!(logon(None, exe), Logon::Off);
        assert_eq!(logon(Some(&sz(&want)), exe), Logon::On);
        assert_eq!(logon(Some(&sz(&want.to_uppercase())), exe), Logon::On);
        let other = "\"D:\\old\\cq-tray.exe\"";
        assert_eq!(
            logon(Some(&sz(other)), exe),
            Logon::Elsewhere(other.to_owned())
        );
        // Unquoted is not ours: the app always writes it quoted.
        assert_eq!(logon(Some(&sz(&bare)), exe), Logon::Elsewhere(bare));
        // A REG_EXPAND_SZ is never the app's, even with the same text.
        let expand = RunValue {
            text: want.clone(),
            expand: true,
        };
        assert_eq!(logon(Some(&expand), exe), Logon::Elsewhere(want.clone()));
        // Without its own path, the app cannot call a value its own.
        assert_eq!(logon(Some(&sz(&want)), None), Logon::Elsewhere(want));
    }

    fn sz(text: &str) -> RunValue {
        RunValue {
            text: text.to_owned(),
            expand: false,
        }
    }

    #[test]
    fn the_logon_switch() {
        let exe = if cfg!(windows) {
            PathBuf::from(r"C:\cq\cq-tray.exe")
        } else {
            PathBuf::from("/cq/cq-tray")
        };
        let ours = sz(&run_command(&exe).unwrap());
        let other = sz("\"D:/old/cq-tray.exe\"");
        let exe = Some(exe.as_path());
        let sw = |read, accepted, config_dir| logon_switch(read, exe, accepted, config_dir, false);
        // Off: on only with an accepted config and no CQ_CONFIG_DIR.
        let off = sw(Ok(None), true, false);
        assert_eq!((off.on, off.enabled), (false, true));
        assert!(off.notes.is_empty());
        for (accepted, config_dir) in [(false, false), (true, true), (false, true)] {
            let s = sw(Ok(None), accepted, config_dir);
            assert_eq!((s.on, s.enabled), (false, false));
            assert_eq!(s.notes.len(), 1);
            assert_eq!(s.notes[0].0, Role::Dim);
        }
        // On, ours or another copy's: always enabled, so it can go off.
        for (accepted, config_dir) in [(true, false), (false, true)] {
            let s = sw(Ok(Some(&ours)), accepted, config_dir);
            assert_eq!((s.on, s.enabled), (true, true));
            assert_eq!(
                s.notes,
                [(Role::Dim, format!("At logon, Windows runs {}.", ours.text))]
            );
            let s = sw(Ok(Some(&other)), accepted, config_dir);
            assert_eq!((s.on, s.enabled), (true, true));
            assert_eq!(s.notes[0].0, Role::Warn);
            assert!(s.notes[0].1.contains("not this copy"), "{:?}", s.notes);
        }
        // A failed read: ticked and enabled, so unticking deletes it.
        let s = sw(Err("Cannot read the Run value: denied"), false, true);
        assert_eq!((s.on, s.enabled), (true, true));
        assert_eq!(
            s.notes[0],
            (Role::Bad, "Cannot read the Run value: denied".to_owned())
        );
        // CQ_ROOT: a note, never a block.
        let s = logon_switch(Ok(None), exe, true, false, true);
        assert_eq!((s.on, s.enabled), (false, true));
        assert_eq!(
            s.notes,
            [(
                Role::Dim,
                "At logon the app uses CQ_ROOT only if it is set for your Windows user.".to_owned()
            )]
        );
    }

    #[test]
    fn a_bad_edit_while_the_app_runs_keeps_the_last_good_settings() {
        let (_t, path) = file();
        let good = "theme = \"neon\"\ntoast_stale = false\n";
        fs::write(&path, good).unwrap();
        let mut s = Stored::load(&path);
        let want = s.settings;
        assert!(!want.toast_stale);
        // A bad hand edit: the last good settings stay, with the error.
        fs::write(&path, "toast_stale = \"no\"\n").unwrap();
        s.reload(&path);
        assert_eq!(s.settings, want);
        assert!(s.error.as_deref().unwrap().contains("toast_stale"));
        assert_eq!(s.in_use(), "the last good settings are in use");
        assert!(s.save(&path, Settings::default()).is_err());
        // The same through a save that finds the file changed.
        let mut s = Stored::load(&path);
        fs::write(&path, good).unwrap();
        s.reload(&path);
        assert_eq!((s.settings, s.error.clone()), (want, None));
        fs::write(&path, "{\n").unwrap();
        assert!(s.save(&path, Settings::default()).is_err());
        assert_eq!(s.settings, want);
        assert!(s.error.is_some());
        // Fixed: read again, and in use.
        fs::write(&path, "theme = \"amber\"\n").unwrap();
        s.reload(&path);
        assert_eq!(s.error, None);
        assert_eq!(s.settings.theme, Theme::Amber);
        // Never good (at start): the defaults.
        fs::write(&path, "{\n").unwrap();
        let mut s = Stored::load(&path);
        assert_eq!(s.settings, Settings::default());
        assert_eq!(s.in_use(), "the defaults are in use");
        // Still never good after another bad read.
        s.reload(&path);
        assert_eq!(s.in_use(), "the defaults are in use");
    }

    #[test]
    fn start_at_logon_needs_an_accepted_config_and_the_default_folder() {
        assert_eq!(cannot_turn_on(true, false), None);
        assert!(cannot_turn_on(false, false).unwrap().contains("Accept"));
        assert!(
            cannot_turn_on(true, true)
                .unwrap()
                .contains("CQ_CONFIG_DIR")
        );
        assert!(
            cannot_turn_on(false, true)
                .unwrap()
                .contains("CQ_CONFIG_DIR")
        );
    }

    #[test]
    fn the_run_key() {
        assert_eq!(RUN_KEY, r"Software\Microsoft\Windows\CurrentVersion\Run");
        assert_eq!(RUN_VALUE, "cq-tray");
    }
}
