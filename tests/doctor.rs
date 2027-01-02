//! `cq doctor`: its text, its JSON and its exit codes. The checks
//! themselves have unit tests in `src/doctor/tests.rs`.

mod common;

use std::fs;
use std::path::Path;
use std::process::Output;
use std::time::{Duration, SystemTime};

use cq::bridge::aliases::{FORMATS, formats_of_version};
use serde_json::Value;
use tempfile::TempDir;

use common::*;

/// Run `cq doctor` with an empty home folder and only this `cq` on `PATH`,
/// so that no test reads the user's own settings.
fn doctor(env: &Env, home: &TempDir, root: &Path, flags: &[&str]) -> Output {
    let mut args = vec!["doctor"];
    args.extend_from_slice(flags);
    let rules = home.path().join("rules.md");
    fs::write(&rules, "").unwrap();
    env.cmd(&args)
        .env("CQ_ROOT", root)
        .env("CQ_RULES", rules)
        .env("HOME", home.path())
        .env("USERPROFILE", home.path())
        .env("LOCALAPPDATA", home.path().join("Local"))
        .env("APPDATA", home.path().join("Roaming"))
        .env_remove("CLAUDE_CONFIG_DIR")
        .env("PATH", Path::new(CQ).parent().unwrap())
        .output()
        .unwrap()
}

fn json(out: &Output) -> Value {
    serde_json::from_str(&stdout(out)).unwrap()
}

/// The status of the only check with this ID.
fn check_status(v: &Value, id: &str) -> String {
    let found: Vec<&Value> = v["checks"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|c| c["id"] == id)
        .collect();
    assert_eq!(found.len(), 1, "{id} in {v:#}");
    found[0]["status"].as_str().unwrap().to_owned()
}

#[test]
fn a_fresh_root_exits_0() {
    let (env, home) = (Env::new(), tempfile::tempdir().unwrap());
    let out = doctor(&env, &home, env.root(), &[]);
    let text = stdout(&out);
    assert_eq!(code(&out), 0, "{text}");
    assert!(stderr(&out).is_empty(), "{}", stderr(&out));
    assert!(text.starts_with(&format!("cq doctor {}\n", env!("CARGO_PKG_VERSION"))));
    assert!(text.contains("\nQueue root\n  OK    "), "{text}");
    assert!(text.trim_end().ends_with(" OK, 0 WARN, 0 FAIL"), "{text}");
}

#[test]
fn warnings_alone_exit_0() {
    let (env, home) = (Env::new(), tempfile::tempdir().unwrap());
    let id = env.send("lead", "worker-a", "task", "SECRET-SUBJECT", "SECRET-BODY");
    let file = env.path(&format!("inbox/worker-a/{id}.json"));
    fs::File::options()
        .write(true)
        .open(&file)
        .unwrap()
        .set_modified(SystemTime::now() - Duration::from_secs(3600))
        .unwrap();
    fs::write(env.path("PAUSE"), "").unwrap();
    // Reported as a check, not also as the warning of other commands.
    fs::write(env.path("config.toml"), "colour = 'red'\n").unwrap();

    let out = doctor(&env, &home, env.root(), &[]);
    let text = stdout(&out);
    assert_eq!(code(&out), 0, "{text}");
    assert!(stderr(&out).is_empty(), "{}", stderr(&out));
    assert!(
        text.contains("  WARN  worker-a: 1 task unclaimed"),
        "{text}"
    );
    assert!(text.contains("\n        fix: "), "{text}");
    assert!(!text.contains("SECRET"), "{text}");

    let out = doctor(&env, &home, env.root(), &["--json"]);
    let v = json(&out);
    assert_eq!(code(&out), 0);
    assert_eq!(v["program"], "cq doctor");
    assert_eq!(v["summary"]["fail"], 0);
    assert_eq!(check_status(&v, "queue.pause"), "warn");
    assert_eq!(check_status(&v, "config.file"), "warn");
    assert_eq!(check_status(&v, "messages.unclaimed"), "warn");
    assert_eq!(check_status(&v, "root.layout"), "ok");
}

#[test]
fn a_failed_check_exits_12() {
    let (env, home) = (Env::new(), tempfile::tempdir().unwrap());
    let gone = env.path("gone");
    let out = doctor(&env, &home, &gone, &[]);
    assert_eq!(code(&out), 12);
    assert!(stdout(&out).contains("  FAIL  the root does not exist"));
    assert!(!gone.exists());

    let out = doctor(&env, &home, Path::new("relative"), &["--json"]);
    assert_eq!(code(&out), 12);
    assert_eq!(check_status(&json(&out), "root.path"), "fail");

    fs::write(env.path("config.toml"), "not toml").unwrap();
    let out = doctor(&env, &home, env.root(), &["--json"]);
    assert_eq!(code(&out), 12);
    assert_eq!(check_status(&json(&out), "config.file"), "fail");
}

#[test]
fn a_running_watcher_is_seen_and_not_disturbed() {
    let (env, home) = (Env::new(), tempfile::tempdir().unwrap());
    let w = env.watch("worker-a", &["--max-seconds", "60"]);
    assert!(wait_until(Duration::from_secs(10), || {
        code(&env.run(&["status", "--as", "worker-a"], None)) == 0
    }));
    let out = doctor(&env, &home, env.root(), &["--as", "worker-a", "--json"]);
    let v = json(&out);
    assert_eq!(code(&out), 0, "{v:#}");
    assert_eq!(check_status(&v, "watcher.state"), "ok");
    assert_eq!(check_status(&v, "watcher.version"), "ok");

    env.send("lead", "worker-a", "task", "s", "b");
    let line = w.line(Duration::from_secs(10)).expect("an event");
    assert!(line.starts_with("CQ-NEW"), "{line}");
}

#[test]
fn a_bad_name_exits_5() {
    let (env, home) = (Env::new(), tempfile::tempdir().unwrap());
    let out = doctor(&env, &home, env.root(), &["--as", "../x"]);
    assert_eq!(code(&out), 5);
}

/// `cq-bridge doctor` needs the second line. Scripts read the first one.
#[test]
fn the_long_version_has_the_bridge_format() {
    let env = Env::new();
    let print = |flag: &str| {
        let out = env.cmd(&[flag]).output().unwrap();
        assert!(out.status.success());
        String::from_utf8(out.stdout).unwrap()
    };
    let first = format!("cq {}", env!("CARGO_PKG_VERSION"));
    let long = print("--version");
    assert_eq!(
        long.lines().collect::<Vec<_>>(),
        [&*first, "bridge format 1"]
    );
    assert_eq!(formats_of_version(&long), FORMATS);
    let short = print("-V");
    assert_eq!(short.lines().collect::<Vec<_>>(), [&*first]);
    assert!(formats_of_version(&short).is_empty());
}
