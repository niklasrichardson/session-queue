//! `cq-bridge doctor` as a real program, with a real bridge or a silent
//! computer on the other side of 127.0.0.1.

use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::net::TcpStream;
use std::time::SystemTime;

use super::*;

/// What `doctor` has to say. It starts no `cq` but the one in `bin`, and there
/// is none.
struct Said {
    code: i32,
    checks: Vec<Value>,
    text: String,
}

impl Side {
    fn doctor(&self, args: &[&str]) -> Said {
        let run = |json: &[&str]| {
            let mut command = self.command(&[&["doctor"], args, json].concat());
            let out = command.env("PATH", self.path("bin")).output().unwrap();
            let text = String::from_utf8([out.stdout, out.stderr].concat()).unwrap();
            (out.status.code().unwrap(), text)
        };
        let (code, text) = run(&["--json"]);
        let report: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(report["summary"]["fail"] == 0, code == 0, "{text}");
        assert!(code == 0 || code == 12, "{text}");
        Said {
            code,
            checks: report["checks"].as_array().unwrap().clone(),
            text,
        }
    }

    /// Every file and folder, its content and its time. Windows lets nobody
    /// read a lock that is held.
    fn content(&self) -> BTreeMap<PathBuf, (Vec<u8>, SystemTime)> {
        let mut all = BTreeMap::new();
        let mut open = vec![self.dir.path().to_owned()];
        while let Some(dir) = open.pop() {
            for entry in fs::read_dir(dir).unwrap() {
                let path = entry.unwrap().path();
                let changed = path.metadata().unwrap().modified().unwrap();
                let bytes = if path.is_dir() {
                    open.push(path.clone());
                    Vec::new()
                } else {
                    fs::read(&path).unwrap_or_default()
                };
                all.insert(path, (bytes, changed));
            }
        }
        all
    }
}

impl Said {
    /// The only check with this ID, which has this status. Its text and fix.
    #[track_caller]
    fn one(&self, id: &str, status: &str) -> String {
        let all: Vec<&Value> = self.checks.iter().filter(|c| c["id"] == id).collect();
        assert_eq!(all.len(), 1, "{id}: {}", self.text);
        assert_eq!(all[0]["status"], status, "{}", all[0]);
        format!("{} {}", all[0]["detail"], all[0]["fix"])
    }

    fn has(&self, id: &str) -> bool {
        self.checks.iter().any(|c| c["id"] == id)
    }
}

/// The PC, where no bridge runs, and the Mac, where one does. Each has the
/// other in its rules, except for what `change` does before the start.
fn pair(change: impl Fn(&Side, &Side)) -> ([Side; 2], Bridge) {
    for _ in 0..5 {
        let [pc, mac] = [Side::new("pc"), Side::new("mac")];
        for (own, other) in [(&pc, &mac), (&mac, &pc)] {
            own.write_edited(other);
            own.write_accepted(other);
        }
        change(&pc, &mac);
        let bridge = mac.start();
        let mut listening = Value::Null;
        until("a state with the port", || {
            let state = mac.state().unwrap_or_default();
            listening = state["listening"][0].clone();
            listening.is_object()
        });
        if !listening["problem"].is_string() {
            return ([pc, mac], bridge);
        }
    }
    panic!("no free port");
}

/// The same as `write_edited` and `write_accepted`, with a change in both.
fn with(own: &Side, old: &str, new: &str) {
    for file in ["bridge.toml", "state/bridge/accepted.toml"] {
        let path = format!("settings/{file}");
        let text = fs::read_to_string(own.path(&path)).unwrap();
        assert!(text.contains(old), "{text}");
        own.replace(&path, &text.replace(old, new));
    }
}

const COMPUTER: [&str; 5] = [
    "computer.reachable",
    "computer.fingerprint",
    "computer.key-exchange",
    "computer.accepts-us",
    "computer.clock",
];

#[test]
fn a_healthy_pair_is_ok_and_nothing_changes() {
    let ([pc, _mac], _bridge) = pair(|_, _| {});
    let before = pc.content();
    let said = pc.doctor(&[]);
    assert!(before == pc.content(), "a file has changed");
    for id in COMPUTER {
        said.one(id, "ok");
    }
    for id in ["key.match", "listen.port", "listen.address", "queue.format"] {
        said.one(id, "ok");
    }
    // It was not started, so nothing is said about it.
    assert!(said.text.contains("no cq on the PATH"));
    // The port of the PC is free again.
    assert!(TcpListener::bind(("127.0.0.1", pc.port)).is_ok());

    // For a person, with the same end.
    let mut command = pc.command(&["doctor", "--computer", "mac"]);
    let out = command.env("PATH", pc.path("bin")).output().unwrap();
    assert_eq!(out.status.code(), Some(said.code));
    let text = String::from_utf8(out.stdout).unwrap();
    assert!(text.contains("X25519MLKEM768") && text.contains("Summary: "));
    let key = fs::read_to_string(pc.path("settings/keys/bridge.pem")).unwrap();
    assert!(!text.contains(key.lines().nth(1).unwrap()));
    let (code, _) = pc.run(&["doctor", "--computer", "other"]);
    assert_eq!(code, 6);
}

/// The other bridge says so in its log, and has the connection no longer.
#[test]
fn a_test_is_logged_as_one_and_replaces_no_connection() {
    let (sides, bridges) = connected();
    let [pc, mac] = &sides;
    let told = || mac.log().matches("connected").count();
    let before = told();
    // While the bridge of the PC runs, its doctor asks it.
    let said = pc.doctor(&[]);
    said.one("computer.connection", "ok");
    said.one("computer.accepts-us", "ok");
    said.one("listen.port", "ok");
    assert!(
        said.one("bridge.state", "ok")
            .contains("no test connection")
    );
    assert!(!said.has("computer.reachable"));
    assert_eq!(told(), before, "{}", mac.log());

    // A copy of the PC, as if its bridge did not run, has the same key.
    let mut copy = Side::new("pc");
    for file in [
        "bridge.toml",
        "state/bridge/accepted.toml",
        "keys/bridge.pem",
    ] {
        let text = fs::read(pc.path("settings").join(file)).unwrap();
        // In place, so a key keeps its access rights.
        fs::write(copy.path("settings").join(file), text).unwrap();
    }
    copy.fingerprint.clone_from(&pc.fingerprint);
    let root = |side: &Side| side.path("queue").display().to_string().replace('\\', "/");
    with(&copy, &root(pc), &root(&copy));
    with(
        &copy,
        &format!("port = {}", pc.port),
        &format!("port = {}", copy.port),
    );
    copy.doctor(&[]).one("computer.accepts-us", "ok");
    let log = mac.log();
    let tests = log
        .lines()
        .filter(|l| l.contains(" connect open ") && l.contains(" test "))
        .count();
    assert!(tests > 0, "{log}");
    assert!(mac.has(&bridges[1], "incoming", pc) && mac.has(&bridges[1], "outgoing", pc));
    assert!(!log.contains("code=replaced"), "{log}");
}

#[test]
fn another_key_at_the_address_is_said_with_both_fingerprints() {
    let other = Side::new("other");
    let wrong = other.fingerprint.clone();
    let ([pc, mac], _bridge) = pair(|pc, mac| with(pc, &mac.fingerprint, &wrong));
    let said = pc.doctor(&[]);
    assert_eq!(said.code, 12);
    let text = said.one("computer.fingerprint", "fail");
    assert!(
        text.contains(&mac.fingerprint) && text.contains(&wrong),
        "{text}"
    );
    assert!(text.contains("do not add it"), "{text}");
    for id in ["computer.accepts-us", "computer.clock"] {
        assert!(!said.has(id), "{id}");
    }
}

#[test]
fn a_computer_that_does_not_accept_this_one_is_said() {
    let other = Side::new("other");
    let wrong = other.fingerprint.clone();
    // The Mac has another key for the PC.
    let ([pc, _mac], _bridge) = pair(|pc, mac| with(mac, &pc.fingerprint, &wrong));
    let said = pc.doctor(&[]);
    assert_eq!(said.code, 12);
    said.one("computer.fingerprint", "ok");
    let text = said.one("computer.accepts-us", "fail");
    assert!(text.contains(&pc.fingerprint), "{text}");
    assert!(text.contains("cq-bridge computer key pc --add"), "{text}");
}

/// The address in the accepted copy of the Mac is not the one of the PC.
#[test]
fn a_computer_that_does_not_expect_this_address_is_said() {
    let ([pc, _mac], _bridge) = pair(|_, mac| {
        let old = "[computers.pc]\nregistration = \"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\"\naddresses = [\"127.0.0.1\"]";
        let path = "settings/state/bridge/accepted.toml";
        let text = fs::read_to_string(mac.path(path)).unwrap();
        assert!(text.contains(old), "{text}");
        let new = old.replace("127.0.0.1", "127.0.0.9");
        mac.replace(path, &text.replace(old, &new));
        let text = fs::read_to_string(mac.path("settings/bridge.toml")).unwrap();
        let start = text.find("[computers.pc]").unwrap();
        let (own, pc) = text.split_at(start);
        mac.replace(
            "settings/bridge.toml",
            &format!("{own}{}", pc.replacen("127.0.0.1", "127.0.0.9", 1)),
        );
    });
    let said = pc.doctor(&[]);
    assert_eq!(said.code, 12);
    let text = said.one("computer.accepts-us", "fail");
    assert!(text.contains("without a word"), "{text}");
    assert!(
        text.contains("cq-bridge computer address pc --add"),
        "{text}"
    );
}

#[test]
fn a_closed_port_and_one_that_is_silent_are_said_in_time() {
    let [pc, mac] = [Side::new("pc"), Side::new("mac")];
    pc.write_edited(&mac);
    pc.write_accepted(&mac);
    let said = pc.doctor(&[]);
    assert_eq!(said.code, 12);
    let text = said.one("computer.reachable", "fail");
    assert!(text.contains("cq-bridge run"), "{text}");

    // It takes each connection, and keeps it without a word.
    let silent = TcpListener::bind(("127.0.0.1", mac.port)).unwrap();
    let start = Instant::now();
    let said = pc.doctor(&[]);
    assert!(
        start.elapsed() < Duration::from_secs(60),
        "{:?}",
        start.elapsed()
    );
    drop(silent);
    said.one("computer.reachable", "ok");
    let text = said.one("computer.key-exchange", "fail");
    assert!(text.contains("did not answer in time"), "{text}");
}

/// A program that is not a bridge, whose words are never shown.
#[test]
fn another_program_at_the_port_is_said_without_its_words() {
    let [pc, mac] = [Side::new("pc"), Side::new("mac")];
    pc.write_edited(&mac);
    pc.write_accepted(&mac);
    let listener = TcpListener::bind(("127.0.0.1", mac.port)).unwrap();
    let end = Instant::now() + LONG;
    listener.set_nonblocking(true).unwrap();
    let web = thread::spawn(move || {
        while Instant::now() < end {
            let Ok((mut stream, _)) = listener.accept() else {
                thread::sleep(Duration::from_millis(20));
                continue;
            };
            answer(&mut stream);
            return;
        }
    });
    let said = pc.doctor(&[]);
    web.join().unwrap();
    assert!(
        said.one("computer.key-exchange", "fail")
            .contains("speak the protocol")
    );
    assert!(!said.text.contains("forged"), "{}", said.text);
}

fn answer(stream: &mut TcpStream) {
    stream.set_nonblocking(false).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .unwrap();
    let _ = stream.read(&mut [0; 1024]);
    let _ = stream.write_all(b"HTTP/1.1 400 forged words\r\n\r\n");
    let _ = stream.read(&mut [0; 1024]);
}

/// The port of this computer, which another program has.
#[test]
fn a_port_that_is_taken_here_is_said() {
    let [pc, mac] = [Side::new("pc"), Side::new("mac")];
    pc.write_edited(&mac);
    pc.write_accepted(&mac);
    let taken = TcpListener::bind(("127.0.0.1", pc.port)).unwrap();
    let text = pc.doctor(&[]).one("listen.port", "fail");
    drop(taken);
    assert!(text.contains("cq-bridge set"), "{text}");
    pc.doctor(&[]).one("listen.port", "ok");
}

#[test]
fn with_nothing_there_it_says_how_to_start_and_makes_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let side = Side {
        dir,
        name: "pc",
        port: 1,
        fingerprint: String::new(),
    };
    let said = side.doctor(&[]);
    assert_eq!(said.code, 12);
    assert!(said.one("rules.valid", "fail").contains("cq-bridge init"));
    assert!(side.content().is_empty());
}
