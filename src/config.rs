//! Settings in `config.toml` in the queue root.
//!
//! Each setting comes from the first of: the environment variable (`CQ_RULES`,
//! `CQ_TZ`, `CQ_TZ_LABEL`), this file, the build's default (`CQ_RULES_PATH`,
//! `CQ_DEFAULT_TZ`, `CQ_DEFAULT_TZ_LABEL`), then the built-in default. No
//! setting has a command-line flag yet. The file cannot move the root: the
//! root must be known before the file can be found.
//!
//! Any session can edit this file, so it is trusted at the same level as
//! `coordinators`: a value can steer every session (`rules` names the file
//! each session start tells a session to follow). Values are checked so that
//! they cannot break or forge a line: `rules` with a control character is
//! ignored, and `timefmt` prints at most 16 characters of `tz_label`
//! without line-breaking characters.
//!
//! A file that cannot be used never stops a command: a typo must not stop
//! the queue for every session. `load` returns one warning that names the
//! file and each problem. An unknown key, or a known key with a wrong value,
//! is ignored and the other keys still apply; a `tz` that is not a known zone
//! is ignored, so the next source applies. A file that is not valid TOML is
//! ignored whole. A UTF-8 byte order mark at the start is skipped; UTF-16
//! text, and other text that is not UTF-8, is ignored whole. A missing file
//! is fine.

use std::fmt;
use std::fs;
use std::io;
use std::path::Path;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};

use jiff::tz::TimeZone;

use crate::message::breaks_line;
use crate::root::Root;

/// The file name in the queue root.
pub const FILE: &str = "config.toml";
/// The session rules file that the `session-start` reminder names: this
/// variable, else `rules` in the file, else the build's `CQ_RULES_PATH`.
pub const ENV_RULES: &str = "CQ_RULES";
pub const BUILD_RULES_PATH: Option<&str> = option_env!("CQ_RULES_PATH");

/// The settings in the file. Empty values count as unset.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Config {
    /// The rules file that the `session-start` reminder names. A relative
    /// path in the file is made relative to the root.
    pub rules: Option<String>,
    /// An IANA time zone name, checked when the file is read.
    pub tz: Option<String>,
    pub tz_label: Option<String>,
}

/// The keys the file may hold. `agy-session` is read only by
/// `cq watch --to-agy-session` (`src/session.rs`).
const KEYS: [&str; 4] = ["rules", "tz", "tz_label", "agy-session"];

/// One problem in the file. `Display` is the warning's text, which can name
/// a value; `brief` never does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Problem {
    /// The whole file is ignored, and why.
    File(String),
    UnknownKey(String),
    /// A key whose value is not a string, and the type it has.
    WrongType(&'static str, &'static str),
    /// `rules` with a control character.
    RulesControl,
    /// A `tz` that is not a known zone.
    UnknownZone(String),
}

impl fmt::Display for Problem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Problem::UnknownZone(name) => write!(
                f,
                "tz {name:?} is not a known time zone and is ignored; use an IANA name such as Europe/London"
            ),
            _ => f.write_str(&self.brief()),
        }
    }
}

impl Problem {
    /// The problem without any value from the file.
    pub fn brief(&self) -> String {
        match self {
            Problem::File(why) => why.clone(),
            Problem::UnknownKey(key) => format!(
                "unknown key {key:?} is ignored; the keys are rules, tz, tz_label and agy-session"
            ),
            Problem::WrongType(key, kind) => {
                format!("{key} must be a string, not {kind}; it is ignored")
            }
            Problem::RulesControl => "rules contains a control character; it is ignored".to_owned(),
            Problem::UnknownZone(_) => "tz is not a known time zone and is ignored".to_owned(),
        }
    }
}

/// The warning for `problems` in the file at `path`, if there are any.
fn warning(path: &Path, problems: &[Problem]) -> Option<String> {
    let all: Vec<String> = problems.iter().map(Problem::to_string).collect();
    (!all.is_empty()).then(|| format!("{}: {}", path.display(), all.join("; ")))
}

impl Config {
    /// Read `config.toml` in `root`. A missing file gives no settings and no
    /// warning. Otherwise the warning, if any, names the file and every
    /// problem in it; the settings are the ones that could be used.
    pub fn load(root: &Root) -> (Config, Option<String>) {
        let (config, problems) = Self::load_problems(root);
        (config, warning(&root.path().join(FILE), &problems))
    }

    /// `load`, with each problem on its own.
    pub fn load_problems(root: &Root) -> (Config, Vec<Problem>) {
        match fs::read(root.path().join(FILE)) {
            Ok(bytes) => Self::problems_in(&bytes, root.path()),
            Err(e) if e.kind() == io::ErrorKind::NotFound => (Config::default(), Vec::new()),
            Err(e) => (
                Config::default(),
                vec![Problem::File(format!(
                    "cannot read it ({e}); the file is ignored"
                ))],
            ),
        }
    }

    /// `load` for bytes already read, from `config.toml` in `root`.
    pub fn from_bytes(bytes: &[u8], root: &Path) -> (Config, Option<String>) {
        let (config, problems) = Self::problems_in(bytes, root);
        (config, warning(&root.join(FILE), &problems))
    }

    fn problems_in(bytes: &[u8], root: &Path) -> (Config, Vec<Problem>) {
        match text_of(bytes) {
            Ok(text) => parse(text, root),
            Err(why) => (Config::default(), vec![Problem::File(why.to_owned())]),
        }
    }
}

/// The file's text without a UTF-8 byte order mark (Windows Notepad can
/// write one), or the problem that makes the whole file unusable.
pub fn text_of(bytes: &[u8]) -> Result<&str, &'static str> {
    if bytes.starts_with(&[0xFF, 0xFE]) || bytes.starts_with(&[0xFE, 0xFF]) {
        return Err("UTF-16 text; save it as UTF-8. The file is ignored");
    }
    let bytes = bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(bytes);
    std::str::from_utf8(bytes).map_err(|_| "not UTF-8 text; the file is ignored")
}

/// The settings in `text`, with a relative `rules` path joined to `root`,
/// and the problems found. Each problem says what was ignored.
fn parse(text: &str, root: &Path) -> (Config, Vec<Problem>) {
    let table: toml::Table = match toml::from_str(text) {
        Ok(t) => t,
        Err(e) => {
            return (
                Config::default(),
                vec![Problem::File(format!(
                    "{}; the file is ignored",
                    located(text, &e)
                ))],
            );
        }
    };
    let mut problems = Vec::new();
    for key in table.keys().filter(|k| !KEYS.contains(&k.as_str())) {
        problems.push(Problem::UnknownKey(key.clone()));
    }
    let mut string = |key: &'static str| match table.get(key) {
        None => None,
        Some(toml::Value::String(s)) => non_empty(s),
        Some(other) => {
            problems.push(Problem::WrongType(key, other.type_str()));
            None
        }
    };
    let rules = string("rules");
    let tz = string("tz");
    let tz_label = string("tz_label");
    // The reminder at each session start names this path; a control
    // character could end that line and add instructions.
    let rules = rules.filter(|r| {
        let clean = !r.chars().any(breaks_line);
        if !clean {
            problems.push(Problem::RulesControl);
        }
        clean
    });
    let tz = tz.filter(|name| {
        let known = TimeZone::get(name).is_ok();
        if !known {
            problems.push(Problem::UnknownZone(name.clone()));
        }
        known
    });
    let rules = rules.map(|r| {
        if Path::new(&r).is_relative() {
            root.join(&r).display().to_string()
        } else {
            r
        }
    });
    (
        Config {
            rules,
            tz,
            tz_label,
        },
        problems,
    )
}

/// The error's message, with the line it points at.
fn located(text: &str, e: &toml::de::Error) -> String {
    match e.span() {
        Some(span) => {
            let line = text[..span.start.min(text.len())].lines().count().max(1);
            format!("line {line}: {}", e.message())
        }
        None => e.message().to_owned(),
    }
}

fn non_empty(s: &str) -> Option<String> {
    Some(s.trim().to_owned()).filter(|s| !s.is_empty())
}

static INSTALLED: OnceLock<Config> = OnceLock::new();
/// Set once by `ignore_env`.
static NO_ENV: AtomicBool = AtomicBool::new(false);

/// Read no setting from the environment for the rest of this process
/// (`cq watch --to-agy-session`): only the file and the build's values.
pub fn ignore_env() {
    NO_ENV.store(true, Ordering::SeqCst);
}

/// True after `ignore_env`.
pub fn env_ignored() -> bool {
    NO_ENV.load(Ordering::SeqCst)
}

/// Use `config` for this process. Call it once, before the first local time
/// or rules lookup: a later call has no effect.
pub fn install(config: Config) {
    let _ = INSTALLED.set(config);
}

/// The settings given to `install`, else none.
pub fn installed() -> &'static Config {
    INSTALLED.get_or_init(Config::default)
}

/// The values for one setting, in order: the environment variable `var`,
/// the file's value, the build's value. Values are trimmed; empty ones are
/// skipped.
pub fn candidates(var: &str, file: Option<&str>, build: Option<&str>) -> Vec<String> {
    let env = if env_ignored() {
        None
    } else {
        std::env::var(var).ok()
    };
    candidates_from(env, file, build)
}

fn candidates_from(env: Option<String>, file: Option<&str>, build: Option<&str>) -> Vec<String> {
    sourced(env, file, build)
        .into_iter()
        .map(|(_, v)| v)
        .collect()
}

/// Where a setting's value comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    Env,
    File,
    Build,
}

/// `candidates` with the environment's value passed in, each with its source.
pub fn sourced(
    env: Option<String>,
    file: Option<&str>,
    build: Option<&str>,
) -> Vec<(Source, String)> {
    [
        (Source::Env, env),
        (Source::File, file.map(str::to_owned)),
        (Source::Build, build.map(str::to_owned)),
    ]
    .into_iter()
    .filter_map(|(source, v)| Some((source, v?.trim().to_owned())))
    .filter(|(_, v)| !v.is_empty())
    .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `super::parse`, with each problem as its warning text.
    fn parse(text: &str, root: &Path) -> (Config, Vec<String>) {
        let (c, problems) = super::parse(text, root);
        (c, problems.iter().map(Problem::to_string).collect())
    }

    fn root() -> &'static Path {
        Path::new(if cfg!(windows) { r"C:\q" } else { "/q" })
    }

    /// The settings in `text`, which must have no problems.
    fn clean(text: &str) -> Config {
        let (c, problems) = parse(text, root());
        assert!(problems.is_empty(), "{problems:?}");
        c
    }

    #[test]
    fn reads_every_key() {
        let c = clean("rules = 'SESSION-RULES.md'\ntz = 'Europe/Paris'\ntz_label = 'Paris'\n");
        assert_eq!(
            c.rules.as_deref(),
            Some(
                root()
                    .join("SESSION-RULES.md")
                    .display()
                    .to_string()
                    .as_str()
            )
        );
        assert_eq!(c.tz.as_deref(), Some("Europe/Paris"));
        assert_eq!(c.tz_label.as_deref(), Some("Paris"));
    }

    #[test]
    fn keeps_an_absolute_rules_path() {
        let abs = if cfg!(windows) {
            r"D:\rules\R.md"
        } else {
            "/rules/R.md"
        };
        let c = clean(&format!("rules = '{abs}'\n"));
        assert_eq!(c.rules.as_deref(), Some(abs));
    }

    #[test]
    fn empty_text_and_empty_values_give_no_settings() {
        assert_eq!(clean(""), Config::default());
        assert_eq!(
            clean("rules = ''\ntz = ' '\ntz_label = ''\n"),
            Config::default()
        );
    }

    #[test]
    fn an_unknown_key_is_named_and_the_other_keys_still_apply() {
        let (c, problems) = parse("tz = 'Europe/London'\ntz_lable = 'UK'\n", root());
        assert_eq!(c.tz.as_deref(), Some("Europe/London"));
        assert_eq!(c.tz_label, None);
        assert_eq!(problems.len(), 1);
        assert!(
            problems[0].starts_with("unknown key \"tz_lable\""),
            "{problems:?}"
        );
    }

    #[test]
    fn a_wrong_type_or_unknown_zone_drops_only_that_key() {
        let (c, problems) = parse("tz = 5\ntz_label = 'UK'\n", root());
        assert_eq!((c.tz, c.tz_label.as_deref()), (None, Some("UK")));
        assert!(
            problems[0].starts_with("tz must be a string"),
            "{problems:?}"
        );
        let (c, problems) = parse("tz = 'Mars/Olympus'\nrules = 'R.md'\n", root());
        assert_eq!(c.tz, None);
        assert!(c.rules.is_some());
        assert!(problems[0].contains("Mars/Olympus"), "{problems:?}");
    }

    #[test]
    fn bad_toml_ignores_the_whole_file() {
        let (c, problems) = parse("tz_label = 'UK'\ntz = \n", root());
        assert_eq!(c, Config::default());
        assert_eq!(problems.len(), 1);
        assert!(problems[0].contains("line 2"), "{problems:?}");
        assert!(problems[0].ends_with("the file is ignored"), "{problems:?}");
    }

    #[test]
    fn a_brief_problem_names_no_value() {
        let (_, problems) = super::parse("tz = 'Mars/Olympus'\n", root());
        assert!(problems[0].to_string().contains("Mars/Olympus"));
        assert!(!problems[0].brief().contains("Mars"), "{problems:?}");
    }

    #[test]
    fn candidates_run_env_then_file_then_build() {
        let c =
            |env: Option<&str>, file, build| candidates_from(env.map(str::to_owned), file, build);
        assert_eq!(c(Some("e"), Some("f"), Some("b")), ["e", "f", "b"]);
        assert_eq!(c(Some(" "), Some("f"), Some("b"))[0], "f");
        assert_eq!(c(None, None, Some(" b "))[0], "b");
        assert_eq!(c(None, Some(""), None), Vec::<String>::new());
    }
}
