//! `tools/setup.sh`, run with bash on a copy of the files it reads, with a
//! temporary HOME and queue root. It never builds or installs anything
//! (`--skip-install`). macOS and Linux only, as the script is.
#![cfg(unix)]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use tempfile::TempDir;

struct Setup {
    dir: TempDir,
}

impl Setup {
    /// A repo copy with the script, the skills and an existing queue root.
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("repo");
        fs::create_dir_all(repo.join("tools/cq-top")).unwrap();
        fs::copy("tools/setup.sh", repo.join("tools/setup.sh")).unwrap();
        fs::write(repo.join("Cargo.toml"), "").unwrap();
        for s in ["cq-start", "cq-stop"] {
            fs::create_dir_all(repo.join("skills").join(s)).unwrap();
            for f in fs::read_dir(Path::new("skills").join(s)).unwrap() {
                let f = f.unwrap();
                fs::copy(f.path(), repo.join("skills").join(s).join(f.file_name())).unwrap();
            }
        }
        fs::create_dir_all(dir.path().join("root/inbox")).unwrap();
        fs::create_dir_all(dir.path().join("home")).unwrap();
        Self { dir }
    }

    fn path(&self, rel: &str) -> PathBuf {
        self.dir.path().join(rel)
    }

    fn root(&self) -> String {
        self.path("root").to_str().unwrap().to_owned()
    }

    fn config(&self, text: &str) {
        fs::create_dir_all(self.path("repo/.cargo")).unwrap();
        fs::write(self.path("repo/.cargo/config.toml"), text).unwrap();
    }

    fn run(&self, args: &[&str]) -> Output {
        Command::new("bash")
            .arg(self.path("repo/tools/setup.sh"))
            .args(["--skip-install", "--root"])
            .arg(self.root())
            .args(args)
            .env("HOME", self.path("home"))
            .env("CARGO_HOME", self.path("cargo"))
            .env_remove("CQ_ROOT")
            .output()
            .unwrap()
    }
}

fn text(out: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

/// Issue #131: TOML allows a double-quoted string as well as a single-quoted one.
#[test]
fn a_double_quoted_root_in_the_cargo_config_is_recognised() {
    for quote in ['\'', '"'] {
        let s = Setup::new();
        s.config(&format!(
            "[env]\nCQ_DEFAULT_ROOT = {quote}{}{quote}\n",
            s.root()
        ));
        let out = s.run(&["--skip-claude", "--apply"]);
        let t = text(&out);
        assert!(out.status.success(), "{quote}: {t}");
        assert!(
            t.contains(&format!(
                "[ok]    .cargo/config.toml sets CQ_DEFAULT_ROOT to {}",
                s.root()
            )),
            "{quote}: {t}"
        );
    }
}

/// A double-quoted root other than `--root` is reported, not replaced.
#[test]
fn a_double_quoted_other_root_is_reported() {
    let s = Setup::new();
    s.config("[env]\nCQ_DEFAULT_ROOT = \"/elsewhere/cq\"\n");
    let out = s.run(&["--skip-claude"]);
    let t = text(&out);
    assert_eq!(out.status.code(), Some(1), "{t}");
    assert!(
        t.contains("already sets CQ_DEFAULT_ROOT to /elsewhere/cq."),
        "{t}"
    );
}

/// Issue #131: an extra file in an installed skill folder does not make
/// every run copy the skill again, and it is left alone.
#[test]
fn an_extra_file_in_an_installed_skill_converges() {
    let s = Setup::new();
    let out = s.run(&["--apply"]);
    assert!(out.status.success(), "{}", text(&out));
    assert!(text(&out).contains("[apply] copy skill cq-start"));
    let extra = s.path("home/.claude/skills/cq-start/notes.md");
    fs::write(&extra, "mine").unwrap();
    let out = s.run(&[]);
    let t = text(&out);
    assert!(t.contains("[ok]    skill cq-start is installed"), "{t}");
    assert!(t.contains("[ok]    skill cq-stop is installed"), "{t}");
    assert_eq!(fs::read_to_string(&extra).unwrap(), "mine");

    // A changed shipped file is copied again.
    fs::write(s.path("home/.claude/skills/cq-stop/SKILL.md"), "old").unwrap();
    let t = text(&s.run(&[]));
    assert!(t.contains("[todo]  copy skill cq-stop"), "{t}");
}
