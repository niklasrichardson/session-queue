//! The real program: exit codes and output. Each test has its own settings
//! folder and queue in a temporary folder.

use std::path::{Path, PathBuf};
use std::process::Command;

use cq::faults::{CRASHED, ENV_CRASH_AFTER};
use cq::root::Root;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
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
        let stamp = format!("format = 1\nid = \"{}\"\nrevision = 1", "c".repeat(32));
        let text = text.replacen("format = 1", &stamp, 1);
        std::fs::write(self.path("settings/state/bridge/accepted.toml"), text).unwrap();
    }

    fn run(&self, args: &[&str]) -> Run {
        self.run_with(&self.path("settings"), args)
    }

    fn run_with(&self, settings: &Path, args: &[&str]) -> Run {
        self.run_until(settings, args, "")
    }

    /// End the program after the durable step `step`, unless it is empty.
    fn run_until(&self, settings: &Path, args: &[&str], step: &str) -> Run {
        let home = self.path("home");
        let out = Command::new(env!("CARGO_BIN_EXE_cq-bridge"))
            .args(args)
            .env(ENV_CRASH_AFTER, step)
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

    /// The content of the files in `settings/`. Do not print it: it has keys.
    fn content(&self) -> Vec<Option<Vec<u8>>> {
        let files = ["bridge.toml", "keys/bridge.pem", "keys/bridge-next.pem"];
        let read = |f| std::fs::read(self.path("settings").join(f)).ok();
        files.into_iter().map(read).collect()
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
        &["run", "now"],
        &["status", "mac"],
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
        (&["accept", "--json"], "unexpected argument '--json' found"),
        (
            &["accept", "--yes", "--json"],
            "unexpected argument '--yes' found",
        ),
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

/// The tests give it no terminal.
#[test]
fn accept_without_a_terminal_changes_nothing() {
    let t = Setup::new();
    t.write_edited("\"task\"");
    let before = t.listing();
    let r = t.run(&["accept"]);
    assert_eq!((r.code, r.stdout.as_str()), (5, ""));
    assert_eq!(
        r.stderr,
        "cq-bridge: cq-bridge accept asks the owner first, so it needs a terminal; run it yourself in one. Nothing was changed.\n"
    );
    assert_eq!(t.listing(), before);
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

const INIT: [&str; 5] = ["init", "--name", "pc", "--listen", "192.168.1.10"];

/// The fingerprint of the certificate in a key file, worked out again.
fn fingerprint_in(pem: &[u8]) -> String {
    let text = std::str::from_utf8(pem).unwrap();
    let (_, rest) = text.split_once("-----BEGIN CERTIFICATE-----").unwrap();
    let (base64, _) = rest.split_once("-----END CERTIFICATE-----").unwrap();
    let (mut der, mut bits, mut n) = (Vec::new(), 0_u32, 0);
    for c in base64.bytes().filter(u8::is_ascii_graphic) {
        let six = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => break,
        };
        bits = bits << 6 | u32::from(six);
        n += 6;
        if n >= 8 {
            n -= 8;
            der.push((bits >> n) as u8);
        }
    }
    let hex: Vec<String> = Sha256::digest(der)
        .chunks(2)
        .map(|c| format!("{:02X}{:02X}", c[0], c[1]))
        .collect();
    format!("SHA256:{}", hex.join("-"))
}

#[test]
fn init_makes_the_settings_folder_and_a_second_one_changes_nothing() {
    let t = Setup::new();
    std::fs::remove_dir_all(t.path("settings")).unwrap();
    let r = t.run(&INIT);
    assert_eq!((r.code, r.stderr.as_str()), (0, ""));
    let before = t.content();
    let own = fingerprint_in(before[1].as_ref().unwrap());
    // Not a terminal, so it is on one line.
    assert!(r.stdout.contains(&format!("\n{own}\n")), "{}", r.stdout);
    assert!(r.stdout.contains("\nPrepared. "), "{}", r.stdout);

    let listing = t.listing();
    let r = t.run(&INIT);
    assert_eq!((r.code, r.stdout.as_str()), (5, ""));
    assert!(r.stderr.contains("Nothing was changed"), "{}", r.stderr);
    assert!(t.content() == before);
    assert_eq!(t.listing(), listing);

    let r = t.run(&["fingerprint"]);
    assert_eq!((r.code, r.stdout), (0, format!("{own}\n")));
    let r = t.run(&["check"]);
    assert_eq!(r.code, 0, "{}", r.stdout);
}

#[test]
fn init_without_an_address_names_the_private_ones() {
    let t = Setup::new();
    let before = t.listing();
    let r = t.run(&["init", "--name", "pc"]);
    assert_eq!((r.code, r.stdout.as_str()), (64, ""));
    assert!(
        r.stderr.contains("--listen needs an address"),
        "{}",
        r.stderr
    );
    let r = t.run(&["init", "--listen", "192.168.1.10"]);
    assert_eq!(r.code, 64);
    assert_eq!(t.listing(), before);
}

#[test]
fn a_key_is_made_compared_and_used() {
    let t = Setup::new();
    let json = |args: &[&str]| -> (i32, Value) {
        let r = t.run(&with_json(args));
        (r.code, serde_json::from_str(&r.stdout).unwrap())
    };
    for args in [
        &["fingerprint"][..],
        &["key", "new"],
        &["key", "use"],
        &["key", "protect"],
    ] {
        let (code, v) = json(args);
        assert_eq!((code, &v["code"]), (3, &json!(3)), "{args:?}");
    }
    let (code, v) = json(&INIT);
    assert_eq!((code, &v["result"]), (0, &json!("prepared")));
    assert_eq!(v["file_changed"], json!(true));
    let old = v["fingerprint"].clone();

    let (code, v) = json(&["key", "new"]);
    assert_eq!((code, &v["result"]), (0, &json!("applied")));
    assert_eq!(v["file_changed"], json!(false));
    let new = v["fingerprint"].clone();
    assert!(old != new);
    let made = t.content();
    assert_eq!(new, json!(fingerprint_in(made[2].as_ref().unwrap())));
    let (code, v) = json(&["key", "new"]);
    assert_eq!((code, &v["code"]), (5, &json!(5)));
    assert!(t.content() == made);

    let fingerprints = || {
        let read = |args| json(args).1["fingerprint"].clone();
        (read(&["fingerprint"]), read(&["fingerprint", "--next"]))
    };
    assert_eq!(fingerprints(), (old.clone(), new.clone()));
    let (code, v) = json(&["key", "use"]);
    assert_eq!((code, &v["fingerprint"]), (0, &new));
    let step = v["next"][0].as_str().unwrap();
    assert!(step.contains(&format!("--remove {}", old.as_str().unwrap())));
    // The file of the next key is the one in use now, byte for byte.
    let used = t.content();
    assert!(used[1] == made[2] && used[2].is_none());
    assert_eq!(fingerprints(), (new, Value::Null));

    let (code, v) = json(&["key", "protect"]);
    assert_eq!((code, &v["result"]), (0, &json!("unchanged")));

    // An error says what was done before it. Others can read the file on
    // macOS and Linux. On Windows it takes over the rights of its folder.
    let keys = t.path("settings").join("keys");
    std::fs::create_dir(keys.join("folder")).unwrap();
    std::fs::write(keys.join("file"), "").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let open = std::fs::Permissions::from_mode(0o644);
        std::fs::set_permissions(keys.join("file"), open).unwrap();
    }
    for done in [true, false] {
        let (code, v) = json(&["key", "protect"]);
        assert_eq!((code, &v["code"]), (5, &json!(5)));
        let text = v["error"].as_str().unwrap();
        assert!(text.contains("is a folder"), "{text}");
        for part in ["Only the owner has access to", "read or replaced"] {
            assert_eq!(text.contains(part), done, "{text}");
        }
    }
}

#[test]
fn no_output_has_a_private_key() {
    let t = Setup::new();
    let mut said = String::new();
    for args in [
        &INIT[..],
        &["key", "new"],
        &["fingerprint"],
        &["check"],
        &["key", "protect"],
    ] {
        for args in [args.to_vec(), with_json(args)] {
            let r = t.run(&args);
            said += &(r.stdout + &r.stderr);
        }
    }
    for pem in t.content().into_iter().skip(1).flatten() {
        let text = String::from_utf8(pem).unwrap();
        let line = text.lines().nth(1).unwrap();
        // Not `assert_eq` or a message: neither may print it.
        assert!(line.len() == 64 && !said.contains(line));
    }
    assert!(!said.contains("PRIVATE KEY"));
}

/// The real program ends at each step. What it leaves is complete, and the
/// owner can go on.
#[test]
fn a_program_that_ends_early_leaves_a_whole_key() {
    let settings = |t: &Setup| t.path("settings");
    for step in ["init.key-written", "init.rules", "init.key"] {
        let t = Setup::new();
        assert_eq!(t.run_until(&settings(&t), &INIT, step).code, CRASHED);
        if t.run(&INIT).code == 5 && t.run(&["fingerprint"]).code == 3 {
            assert_eq!(step, "init.rules");
            assert_eq!(t.run(&["key", "new"]).code, 0);
            assert_eq!(t.run(&["key", "use"]).code, 0);
        }
        assert_eq!(t.run(&["fingerprint"]).code, 0, "{step}");
        assert_eq!(t.run(&["check"]).code, 0, "{step}");
    }
    let t = Setup::new();
    assert_eq!(t.run(&INIT).code, 0);
    let old = t.run(&["fingerprint"]).stdout;
    for step in ["key-new.written", "key-new.moved"] {
        let r = t.run_until(&settings(&t), &["key", "new"], step);
        assert_eq!(r.code, CRASHED);
        assert_eq!(t.run(&["fingerprint"]).stdout, old, "{step}");
    }
    let new = t.run(&["fingerprint", "--next"]).stdout;
    let r = t.run_until(&settings(&t), &["key", "use"], "key-use.moved");
    assert_eq!(r.code, CRASHED);
    assert_eq!(t.run(&["fingerprint"]).stdout, new);
    assert_eq!(t.run(&["fingerprint", "--next"]).code, 3);
}

const FP: &str =
    "SHA256:0333-A932-52A5-DAC8-20A4-B8F3-D13B-E337-E9DE-4891-636F-E00C-570F-2316-CFE9-AA34";

/// The steps of a person who sets this computer up, as text.
#[test]
fn rules_are_prepared_listed_and_taken_back() {
    let t = Setup::new();
    let none = "cq-bridge: bridge.toml does not exist, so nothing is in force. Bring it back first, or make one with cq-bridge init\n";
    let r = t.run(&["computer", "list"]);
    assert_eq!((r.code, r.stderr.as_str()), (3, none));
    let ok = |args: &[&str]| {
        let r = t.run(args);
        assert_eq!((r.code, r.stderr.as_str()), (0, ""), "{args:?}");
        r.stdout
    };
    ok(&INIT);
    assert_eq!(ok(&["computer", "list"]), "No computers are registered.\n");
    let add = [
        "computer",
        "add",
        "mac",
        "--address",
        "192.168.1.20",
        "10.0.0.5",
    ];
    let out = ok(&[&add[..], &["--fingerprint", FP, "--port", "5000"]].concat());
    assert!(
        out.starts_with("New computer mac.\nPrepared. Nothing changes until"),
        "{out}"
    );
    assert!(
        out.contains("5 changes wait.\nNext: add a session"),
        "{out}"
    );
    ok(&[
        "session",
        "add",
        "mac-admin",
        "--computer",
        "mac",
        "--remote-name",
        "admin",
    ]);

    let allow = ["allow", "mac-admin", "to", "queue-admin", "--types", "task"];
    assert_eq!(
        ok(&allow),
        "mac-admin may send tasks to queue-admin.\n\
         Note: queue-admin may not send results to mac-admin, so it cannot answer. To allow that: cq-bridge allow queue-admin to mac-admin --types result.\n\
         Note: no note is saved about the queue scope of queue-admin (--scope).\n\
         Prepared. Nothing changes until the owner runs cq-bridge accept in a terminal. 7 changes wait.\n"
    );
    let again = ok(&allow);
    assert!(again.contains("has this rule already"), "{again}");
    assert!(
        again.ends_with("Nothing changed. 7 changes wait.\n"),
        "{again}"
    );
    ok(&["allow", "mac-admin", "control", "wake", "queue-admin"]);
    assert_eq!(
        ok(&["session", "list"]),
        "mac-admin, the session \"admin\" on mac (waits for accept)\n"
    );
    let list: Value = serde_json::from_str(&ok(&["computer", "list", "--json"])).unwrap();
    let mac = &list["computers"][0];
    assert_eq!(mac["addresses"], json!(["192.168.1.20", "10.0.0.5"]));
    assert_eq!(
        (&mac["port"], &mac["in_force"]),
        (&json!(5000), &json!(false))
    );
    assert_eq!(mac["waiting"], json!(["new computer mac"]));

    let r = t.run(&["can", "mac-admin", "to", "queue-admin", "task"]);
    assert_eq!(r.code, 5);
    let out = ok(&["computer", "remove", "mac"]);
    assert!(out.starts_with("The computer mac is removed.\n"), "{out}");
    assert!(out.contains("cq remote clean mac"), "{out}");
    let r = t.run(&["computer", "remove", "mac"]);
    assert_eq!(r.code, 6, "{}", r.stderr);
}

/// As above, but what is removed was in force.
#[test]
fn a_removal_is_in_force_at_once_also_with_a_broken_file() {
    let t = Setup::new();
    t.write_edited("\"task\", \"info\"");
    t.write_accepted("\"task\", \"info\"");
    let json = |args: &[&str]| -> (i32, Value) {
        let r = t.run(&with_json(args));
        assert_eq!(r.stderr, "");
        (r.code, serde_json::from_str(&r.stdout).unwrap())
    };
    let r = t.run(&["deny", "mac-admin", "to", "queue-admin", "--types", "info"]);
    assert_eq!(
        (r.code, r.stdout.as_str()),
        (
            0,
            "mac-admin may no longer send info messages to queue-admin.\nIn force now.\n"
        )
    );
    let (code, v) = json(&["deny", "mac-admin", "to", "queue-admin", "--types", "info"]);
    assert_eq!(
        (code, &v["result"], &v["waiting"]),
        (0, &json!("unchanged"), &json!(0))
    );
    let (code, v) = json(&[
        "allow",
        "mac-admin",
        "to",
        "queue-admin",
        "--types",
        "info,task",
    ]);
    assert_eq!(code, 0);
    assert_eq!(
        v["changes"],
        json!(["mac-admin may send info messages to queue-admin"])
    );
    assert_eq!(
        (&v["schema"], &v["result"]),
        (&json!(1), &json!("prepared"))
    );
    assert_eq!(
        (&v["waiting"], &v["file_changed"]),
        (&json!(1), &json!(true))
    );
    assert_eq!(t.run(&TASK).code, 0);

    let good = std::fs::read_to_string(t.path("settings/bridge.toml")).unwrap();
    std::fs::write(t.path("settings/bridge.toml"), format!("{good}name =\n")).unwrap();
    let (code, v) = json(&["allow", "mac-admin", "to", "queue-admin", "--types", "info"]);
    assert_eq!((code, &v["code"]), (3, &json!(3)));
    let r = t.run(&["session", "remove", "mac-admin"]);
    assert_eq!((r.code, r.stdout.as_str()), (0, ""));
    let start =
        "cq-bridge: mac-admin is removed and has no access now.\nbridge.toml has an error in line ";
    assert!(r.stderr.starts_with(start), "{}", r.stderr);
    let (code, v) = json(&["session", "remove", "mac-admin"]);
    assert_eq!(code, 3, "{v}");
    let (code, v) = json(&["computer", "remove", "mac"]);
    assert_eq!(
        (code, &v["result"], &v["file_changed"]),
        (0, &json!("applied"), &json!(false))
    );
    std::fs::write(t.path("settings/bridge.toml"), good).unwrap();
    let r = t.run(&TASK);
    assert_eq!(r.code, 5, "{}", r.stdout);
}

/// Words that make no change are exit 64, and nothing is written.
#[test]
fn a_change_with_wrong_words_is_a_usage_error() {
    let t = Setup::new();
    t.write_edited("\"task\"");
    t.write_accepted("\"task\"");
    let before = t.listing();
    let all = "listen
        listen --add 192.168.1.11 --remove 192.168.1.10
        listen --add 8.8.8.8
        set name
        set name pc --unset
        set name --unset
        set queue_root --unset
        set listen.addresses x
        set computers.mac.limits.size 3
        set computers.mac.limits.max_waiting many
        set computers.Mac.port 3
        computer add mac2 --address 192.168.1.30
        computer add mac-2 --address 192.168.1.30 --fingerprint FP
        computer add mac2 --address 192.168.1.30 --fingerprint SHA256:00
        computer address mac
        computer key mac --add x
        session add mac-x --computer mac
        session add Mac-X --computer mac --remote-name x
        allow mac-admin to worker
        allow mac-admin to worker --types tasks
        allow mac-admin to worker now --types task
        allow mac-admin stop worker
        allow mac-admin control stop
        allow mac-admin control halt worker
        allow mac-admin control stop worker --types task
        allow mac-admin control stop worker --both-ways
        deny mac-admin to
        deny mac-admin control stop worker --types task";
    for line in all.lines() {
        let args: Vec<&str> = line.split_whitespace().collect();
        let args: Vec<&str> = args
            .into_iter()
            .map(|a| if a == "FP" { FP } else { a })
            .collect();
        let r = t.run(&with_json(&args));
        assert_eq!((r.code, r.stderr.as_str()), (64, ""), "{line}");
        let v: Value = serde_json::from_str(&r.stdout).unwrap();
        assert_eq!(
            (&v["schema"], &v["code"]),
            (&json!(1), &json!(64)),
            "{line}"
        );
    }
    assert_eq!(t.listing(), before);
}

/// The real program ends after a step, without the clean-up of its locks.
#[test]
fn a_removal_that_ends_early_is_finished_by_the_next_one() {
    for step in ["change.accepted", "change.file"] {
        let t = Setup::new();
        t.write_edited("\"task\", \"info\"");
        t.write_accepted("\"task\", \"info\"");
        let deny = ["deny", "mac-admin", "to", "queue-admin", "--types", "task"];
        let r = t.run_until(&t.path("settings"), &deny, step);
        assert_eq!(r.code, CRASHED);
        assert_eq!(t.run(&TASK).code, 5, "{step}");
        assert_eq!(t.run(&deny).code, 0, "{step}");
        let text = std::fs::read_to_string(t.path("settings/bridge.toml")).unwrap();
        assert!(text.contains("types = [\"info\"]"), "{text}");
        assert_eq!(t.run(&TASK).code, 5, "{step}");
    }
}
