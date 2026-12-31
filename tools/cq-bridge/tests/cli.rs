//! The real program: exit codes and output. Each test has its own settings
//! folder and queue in a temporary folder.

use std::path::{Path, PathBuf};
use std::process::Command;

use cq::root::Root;
use serde_json::{Value, json};
use tempfile::TempDir;

struct Setup {
    dir: TempDir,
}

struct Run {
    code: i32,
    stdout: String,
    stderr: String,
}

impl Setup {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let new = Self { dir };
        Root::at(new.path("queue")).init().unwrap();
        std::fs::create_dir_all(new.path("settings/state/bridge")).unwrap();
        new
    }

    fn path(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    /// A rule for `mac-admin` on line 13, and one for a control command.
    fn rules(&self, types: &str, registrations: [&str; 2]) -> String {
        let root = self.path("queue").display().to_string().replace('\\', "/");
        let [computer, session] = registrations;
        format!(
            r#"format = 1
name = "pc"
queue_root = "{root}"
listen = {{ addresses = ["192.168.1.10"] }}
[computers.mac] {computer}
addresses = ["192.168.1.20"]
fingerprints = ["SHA256:{:064x}"]
[sessions.mac-admin] {session}
computer = "mac"
remote_name = "admin"

[[allow]]
from = "mac-admin"
to = "queue-admin"
types = [{types}]
"#,
            7
        )
    }

    fn write_edited(&self, types: &str) {
        let text = self.rules(types, ["", ""]);
        std::fs::write(self.path("settings/bridge.toml"), text).unwrap();
    }

    fn write_accepted(&self, types: &str) {
        let (computer, session) = ("a".repeat(32), "b".repeat(32));
        let text = self.rules(
            types,
            [
                &format!("\nregistration = \"{computer}\""),
                &format!("\nregistration = \"{computer}-{session}\""),
            ],
        );
        std::fs::write(self.path("settings/state/bridge/accepted.toml"), text).unwrap();
    }

    fn run(&self, args: &[&str]) -> Run {
        self.run_with(&self.path("settings"), args)
    }

    fn run_with(&self, settings: &Path, args: &[&str]) -> Run {
        let home = self.path("home");
        let out = Command::new(env!("CARGO_BIN_EXE_cq-bridge"))
            .args(args)
            .env("CQ_CONFIG_DIR", settings)
            // Not used, but never the real ones.
            .env("CQ_ROOT", self.path("queue"))
            .env("HOME", &home)
            .env("USERPROFILE", &home)
            .output()
            .unwrap();
        assert!(!home.exists());
        Run {
            code: out.status.code().unwrap(),
            stdout: String::from_utf8(out.stdout).unwrap(),
            stderr: String::from_utf8(out.stderr).unwrap(),
        }
    }

    /// Every file and folder, to show that nothing changed.
    fn listing(&self) -> Vec<PathBuf> {
        let mut out = Vec::new();
        let mut open = vec![self.dir.path().to_owned()];
        while let Some(dir) = open.pop() {
            for entry in std::fs::read_dir(dir).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    open.push(path.clone());
                }
                out.push(path);
            }
        }
        out.sort();
        out
    }
}

const TASK: [&str; 5] = ["can", "mac-admin", "to", "queue-admin", "task"];

fn with_json<'a>(args: &[&'a str]) -> Vec<&'a str> {
    [args, &["--json"]].concat()
}

#[test]
fn can_says_yes_with_the_line_and_no_with_the_reason() {
    let t = Setup::new();
    t.write_edited("\"task\", \"result\"");
    t.write_accepted("\"task\", \"result\"");
    let before = t.listing();
    let r = t.run(&TASK);
    assert_eq!((r.code, r.stderr.as_str()), (0, ""));
    assert_eq!(
        r.stdout,
        "yes: rule from mac-admin to queue-admin: task, result (bridge.toml, line 13)\n\
         This is what this computer allows. mac has its own rules.\n"
    );
    let r = t.run(&["can", "mac-admin", "to", "queue-admin", "info"]);
    assert_eq!((r.code, r.stderr.as_str()), (5, ""));
    assert_eq!(
        r.stdout,
        "no: the rule from mac-admin to queue-admin does not have the type info\n"
    );
    let r = t.run(&["can", "mac-admin", "control", "pause", "pc"]);
    assert_eq!(r.code, 5);
    assert_eq!(r.stdout, "no: no rule from mac-admin for pause pc\n");
    assert_eq!(t.listing(), before);
}

#[test]
fn can_as_json() {
    let t = Setup::new();
    t.write_edited("\"task\"");
    let r = t.run(&with_json(&TASK));
    assert_eq!(r.code, 5);
    let v: Value = serde_json::from_str(&r.stdout).unwrap();
    assert_eq!(
        v,
        json!({"schema": 1, "allowed": false, "line": null, "note": null,
               "reason": "prepared, but nothing is accepted yet"})
    );
    t.write_accepted("\"task\"");
    let r = t.run(&with_json(&TASK));
    assert_eq!(r.code, 0);
    let v: Value = serde_json::from_str(&r.stdout).unwrap();
    assert_eq!(
        v,
        json!({"schema": 1, "allowed": true, "line": 13, "note": null,
               "reason": "rule from mac-admin to queue-admin: task"})
    );
}

#[test]
fn a_yes_without_a_connection_has_a_note() {
    let t = Setup::new();
    t.write_accepted("\"task\"");
    let text = t.rules("\"task\"", ["", ""]);
    std::fs::write(
        t.path("settings/bridge.toml"),
        text.replace("192.168.1.20", "192.168.1.21"),
    )
    .unwrap();
    let note = "mac has no address in force, so it cannot connect yet";
    let r = t.run(&TASK);
    assert_eq!(r.code, 0);
    assert!(
        r.stdout.ends_with(&format!("Note: {note}.\n")),
        "{}",
        r.stdout
    );
    let r = t.run(&with_json(&TASK));
    let v: Value = serde_json::from_str(&r.stdout).unwrap();
    assert_eq!((r.code, &v["note"]), (0, &json!(note)));
}

#[test]
fn a_wrong_question_is_a_usage_error_and_not_a_no() {
    let t = Setup::new();
    t.write_edited("\"task\"");
    t.write_accepted("\"task\"");
    for args in [
        &["can"][..],
        &["can", "mac-admin", "queue-admin", "task"],
        &["can", "mac-admin", "from", "queue-admin", "task"],
        &["can", "mac-admin", "to", "queue-admin", "tasks"],
        &["can", "mac-admin", "to", "Queue-Admin", "task"],
        &["can", "mac-admin", "control", "halt", "pc"],
        &["can", "mac-admin", "control", "pause", "../pc"],
        &["accept"],
        &["run"],
        &[],
    ] {
        let r = t.run(args);
        assert_eq!((r.code, r.stdout.as_str()), (64, ""), "{args:?}");
        assert!(!r.stderr.is_empty());
    }
    // The same for a word that the argument parser refuses.
    for (args, error) in [
        (
            &["can", "mac-admin", "from", "queue-admin", "task", "--json"][..],
            "invalid value 'from' for '<KIND>' [possible values: to, control]",
        ),
        (&["--json", "check"], "unexpected argument '--json' found"),
        (
            &["can", "--json", "mac-admin", "to"],
            "the following required arguments were not provided: <TO|COMMAND> <TYPE|TARGET>",
        ),
        (&["accept", "--json"], "unrecognized subcommand 'accept'"),
    ] {
        let r = t.run(args);
        assert_eq!((r.code, r.stderr.as_str()), (64, ""), "{args:?}");
        let v: Value = serde_json::from_str(&r.stdout).unwrap();
        assert_eq!(v, json!({"schema": 1, "code": 64, "error": error}));
    }
    assert_eq!(t.run(&["check", "--json", "--help"]).code, 0);
    let r = t.run(&["can", "mac-admin", "to", "queue-admin", "tasks", "--json"]);
    assert_eq!(r.code, 64);
    let v: Value = serde_json::from_str(&r.stdout).unwrap();
    assert_eq!(
        v,
        json!({"schema": 1, "code": 64,
               "error": "\"tasks\" is not a type: task, info or result"})
    );
}

#[test]
fn check_exits_0_with_warnings_and_3_with_errors() {
    let t = Setup::new();
    let r = t.run(&["check"]);
    assert_eq!(r.code, 3);
    assert!(
        r.stdout.contains("FAIL  bridge.toml: does not exist\n"),
        "{}",
        r.stdout
    );

    t.write_edited("\"task\"");
    let before = t.listing();
    let r = t.run(&["check"]);
    assert_eq!((r.code, r.stderr.as_str()), (0, ""));
    assert!(
        r.stdout.contains(
            "OK    waits for accept: mac-admin may send tasks to queue-admin (line 13)\n"
        ),
        "{}",
        r.stdout
    );
    assert!(r.stdout.contains("nothing is accepted yet"), "{}", r.stdout);
    assert_eq!(t.listing(), before);

    t.write_accepted("\"task\"");
    let r = t.run(&["check"]);
    assert_eq!(r.code, 0);
    assert!(
        r.stdout
            .contains("OK    in force: mac-admin may send tasks to queue-admin (line 13)\n"),
        "{}",
        r.stdout
    );

    t.write_edited("\"*\"");
    let r = t.run(&["check", "--json"]);
    assert_eq!(r.code, 3);
    let v: Value = serde_json::from_str(&r.stdout).unwrap();
    assert!(
        r.stdout
            .starts_with("{\"schema\":1,\"program\":\"cq-bridge\",")
    );
    assert_eq!(v["schema"], 1);
    assert_eq!(v["program"], "cq-bridge");
    assert_eq!(v["summary"]["fail"], 1);
    assert_eq!(v["checks"][0]["id"], "rules.valid");
    assert_eq!(
        v["checks"][0]["detail"],
        "line 15: allow.types has \"*\": must be task, info or result"
    );
}

#[test]
fn a_damaged_accepted_copy_fails_the_check() {
    let t = Setup::new();
    t.write_edited("\"task\"");
    std::fs::write(t.path("settings/state/bridge/accepted.toml"), "x").unwrap();
    let r = t.run(&["check"]);
    assert_eq!(r.code, 3);
    assert!(r.stdout.contains("FAIL  accepted copy: "), "{}", r.stdout);
    assert!(!r.stdout.contains("in force: "), "{}", r.stdout);
}

#[test]
fn a_relative_settings_folder_is_an_error() {
    let t = Setup::new();
    let r = t.run_with(Path::new("settings"), &["check"]);
    assert_eq!((r.code, r.stdout.as_str()), (70, ""));
    assert_eq!(
        r.stderr,
        "cq-bridge: CQ_CONFIG_DIR must be an absolute path: settings\n"
    );
    let r = t.run_with(Path::new("settings"), &with_json(&TASK));
    assert_eq!(r.code, 70);
    let v: Value = serde_json::from_str(&r.stdout).unwrap();
    assert_eq!((&v["schema"], &v["code"]), (&json!(1), &json!(70)));
}

#[test]
fn help_says_that_it_is_not_finished() {
    let r = Setup::new().run(&["--help"]);
    assert_eq!(r.code, 0);
    assert!(r.stdout.contains("In development"), "{}", r.stdout);
}
