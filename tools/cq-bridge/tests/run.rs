//! `cq-bridge run` and `cq-bridge status` as real programs: two bridges on
//! this computer, each with its own settings folder and queue in a temporary
//! folder, that connect over 127.0.0.1.

use std::fs::{self, File};
use std::net::TcpListener;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::thread::sleep;
use std::time::{Duration, Instant};

use cq::root::Root;
use serde_json::Value;
use tempfile::TempDir;

/// Longer than the third dial after two that failed, also on a slow computer.
const LONG: Duration = Duration::from_secs(120);

/// One computer.
struct Side {
    dir: TempDir,
    name: &'static str,
    port: u16,
    fingerprint: String,
}

/// A running `cq-bridge run`, which ends with this at the latest.
struct Bridge {
    child: Child,
    screen: PathBuf,
}

impl Drop for Bridge {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// A port that nobody had a moment ago.
fn free_port() -> u16 {
    let socket = TcpListener::bind("127.0.0.1:0").unwrap();
    socket.local_addr().unwrap().port()
}

#[track_caller]
fn until(what: &str, mut is_done: impl FnMut() -> bool) {
    let start = Instant::now();
    while !is_done() {
        assert!(start.elapsed() < LONG, "{what} does not happen");
        sleep(Duration::from_millis(100));
    }
}

impl Side {
    /// With a key, and no rules but its own.
    fn new(name: &'static str) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let port = free_port();
        let mut new = Self {
            dir,
            name,
            port,
            fingerprint: String::new(),
        };
        Root::at(new.path("queue")).init().unwrap();
        let root = new.path("queue").display().to_string();
        new.ok(&[
            "init",
            "--name",
            name,
            "--listen",
            "127.0.0.1",
            "--root",
            &root,
        ]);
        new.fingerprint = new.ok(&["fingerprint"]).trim().to_owned();
        new
    }

    fn path(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_cq-bridge"));
        command
            .args(args)
            .env("CQ_CONFIG_DIR", self.path("settings"))
            .env("CQ_ROOT", self.path("queue"))
            // Not used, but never the real ones.
            .env("HOME", self.path("home"))
            .env("USERPROFILE", self.path("home"))
            .stdin(Stdio::null());
        command
    }

    /// The exit code and the output.
    fn run(&self, args: &[&str]) -> (i32, String) {
        let out = self.command(args).output().unwrap();
        let text = [out.stdout, out.stderr].concat();
        (out.status.code().unwrap(), String::from_utf8(text).unwrap())
    }

    fn ok(&self, args: &[&str]) -> String {
        let (code, text) = self.run(args);
        assert_eq!(code, 0, "{args:?}: {text}");
        text
    }

    /// The rules with `other`, and with the lines that only the accepted copy
    /// has in it.
    fn rules(&self, other: &Side, stamp: &str, registrations: [&str; 2]) -> String {
        let root = self.path("queue").display().to_string().replace('\\', "/");
        let (name, peer) = (self.name, other.name);
        let [computer, session] = registrations;
        format!(
            r#"format = 1
{stamp}
name = "{name}"
queue_root = "{root}"

[listen]
addresses = ["127.0.0.1"]
port = {}

[computers.{peer}]
{computer}
addresses = ["127.0.0.1"]
port = {}
fingerprints = ["{}"]

[sessions.{peer}-admin]
{session}
computer = "{peer}"
remote_name = "admin"
"#,
            self.port, other.port, other.fingerprint
        )
    }

    fn write_edited(&self, other: &Side) {
        let text = self.rules(other, "", ["", ""]);
        fs::write(self.path("settings/bridge.toml"), text).unwrap();
    }

    /// What `accept` writes. It needs a terminal, so it is not used here.
    fn write_accepted(&self, other: &Side) {
        let (computer, session) = ("a".repeat(32), "b".repeat(32));
        let stamp = format!("id = \"{}\"\nrevision = 1", "c".repeat(32));
        let computer_line = format!("registration = \"{computer}\"");
        let session_line = format!("registration = \"{computer}-{session}\"");
        let text = self.rules(other, &stamp, [&computer_line, &session_line]);
        fs::write(self.path("settings/state/bridge/accepted.toml"), text).unwrap();
    }

    fn start(&self) -> Bridge {
        let screen = self.path("screen.txt");
        let out = File::create(&screen).unwrap();
        let mut command = self.command(&["run"]);
        command.stderr(out.try_clone().unwrap()).stdout(out);
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            // So that Ctrl+Break reaches no other program.
            const CREATE_NEW_PROCESS_GROUP: u32 = 0x200;
            command.creation_flags(CREATE_NEW_PROCESS_GROUP);
        }
        let child = command.spawn().unwrap();
        Bridge { child, screen }
    }

    /// The state of the bridge. `None` while none runs or it has none yet.
    fn state(&self) -> Option<Value> {
        let (code, text) = self.run(&["status", "--json"]);
        let status: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(status["running"], code == 0, "{text}");
        assert!(code == 0 || code == 10, "{text}");
        status.get("state").filter(|s| !s.is_null()).cloned()
    }

    /// Whether it has this connection with `other`.
    fn has(&self, direction: &str, other: &Side) -> bool {
        let state = self.state();
        state.is_some_and(|s| s["computers"][other.name][direction] == true)
    }

    fn log(&self) -> String {
        fs::read_to_string(self.path("queue/bridge/bridge.log")).unwrap()
    }
}

impl Bridge {
    fn screen(&self) -> String {
        fs::read_to_string(&self.screen).unwrap()
    }

    /// End it as the owner does, and return the exit code.
    fn stop(mut self) -> i32 {
        let id = self.child.id();
        #[cfg(unix)]
        // SAFETY: a signal to a child that was not waited for yet.
        let is_sent = unsafe { libc::kill(id as libc::pid_t, libc::SIGTERM) } == 0;
        #[cfg(windows)]
        let is_sent = {
            unsafe extern "system" {
                fn GenerateConsoleCtrlEvent(event: u32, group: u32) -> i32;
            }
            const CTRL_BREAK_EVENT: u32 = 1;
            // SAFETY: it takes two numbers. The child has a group of its own.
            unsafe { GenerateConsoleCtrlEvent(CTRL_BREAK_EVENT, id) != 0 }
        };
        assert!(is_sent, "{}", std::io::Error::last_os_error());
        let mut code = None;
        until("the end of the bridge", || {
            code = self.child.try_wait().unwrap();
            code.is_some()
        });
        code.unwrap().code().expect("no signal has killed it")
    }
}

/// Two bridges that are connected in both directions. Another program can
/// take a port meanwhile, so it is tried again with others.
fn connected() -> ([Side; 2], [Bridge; 2]) {
    for _ in 0..5 {
        let sides = [Side::new("pc"), Side::new("mac")];
        let [pc, mac] = &sides;
        for (own, other) in [(pc, mac), (mac, pc)] {
            own.write_edited(other);
            own.write_accepted(other);
        }
        let bridges = [pc.start(), mac.start()];
        let mut is_taken = false;
        until("a connection in both directions", || {
            let has_problem = |side: &Side| {
                let state = side.state();
                state.is_some_and(|s| s["listening"][0]["problem"].is_string())
            };
            is_taken = has_problem(pc) || has_problem(mac);
            let both = |own: &Side, other| own.has("incoming", other) && own.has("outgoing", other);
            is_taken || both(pc, mac) && both(mac, pc)
        });
        if !is_taken {
            return (sides, bridges);
        }
    }
    panic!("no free port");
}

#[test]
fn two_bridges_connect_and_status_shows_it() {
    let ([pc, mac], [pc_bridge, mac_bridge]) = connected();
    let text = pc.ok(&["status"]);
    let listening = format!("listening 127.0.0.1 port {}\n", pc.port);
    assert!(text.starts_with("running   pid "), "{text}");
    assert!(text.contains(&listening), "{text}");
    assert!(text.contains("rules     valid, nothing waits\n"), "{text}");
    let line = "mac       connected, X25519MLKEM768, last contact ";
    assert!(text.contains(line), "{text}");
    let state = mac.state().unwrap();
    let login = &state["computers"]["pc"]["last_login"];
    assert_eq!(login["version"], env!("CARGO_PKG_VERSION"), "{state}");
    assert!(pc_bridge.screen().contains("It passes no message yet"));

    let (code, text) = pc.run(&["run"]);
    assert!(code == 5 && text.contains("runs already"), "{text}");

    // The owner of the PC takes the Mac out by hand.
    let rules = fs::read_to_string(pc.path("settings/bridge.toml")).unwrap();
    let own = &rules[..rules.find("[computers.").unwrap()];
    fs::write(pc.path("settings/bridge.toml"), own).unwrap();
    until("the end of the connections", || {
        !mac.has("incoming", &pc) && !mac.has("outgoing", &pc)
    });
    until("the new state", || {
        pc.state().unwrap()["computers"] == serde_json::json!({})
    });
    assert!(
        pc.log().contains(" rules changed in-force=reduced "),
        "{}",
        pc.log()
    );

    assert_eq!(pc_bridge.stop(), 0);
    assert_eq!(mac_bridge.stop(), 0);
    for side in [&pc, &mac] {
        let log = side.log();
        assert!(
            log.lines().last().unwrap().contains(" bridge stopped by="),
            "{log}"
        );
        assert!(log.contains(" connect open "), "{log}");
        let (code, text) = side.run(&["status"]);
        assert!(code == 10 && text.starts_with("stopped   "), "{text}");
        assert!(!side.path("home").exists());
    }
}

/// The other side sees it at once, and connects again after a new start.
#[test]
fn a_bridge_that_stops_says_so_and_can_start_again() {
    let ([pc, mac], [pc_bridge, _mac_bridge]) = connected();
    assert_eq!(pc_bridge.stop(), 0);
    until("the end of the connections", || {
        !mac.has("incoming", &pc) && !mac.has("outgoing", &pc)
    });
    assert!(mac.log().contains("code=stopping"), "{}", mac.log());

    let again = pc.start();
    until("a new connection", || {
        pc.has("outgoing", &mac) && mac.has("incoming", &pc)
    });
    // And one without the time to say anything.
    drop(again);
    assert!(pc.state().is_none());
    assert_eq!(pc.run(&["status"]).0, 10);
    let _again = pc.start();
    until("a new connection", || {
        pc.has("outgoing", &mac) && mac.has("incoming", &pc)
    });
}

/// The bridge goes on without its log, and says so once.
#[test]
fn a_log_that_cannot_be_written_is_said_once() {
    let [pc, mac] = [Side::new("pc"), Side::new("mac")];
    pc.write_edited(&mac);
    pc.write_accepted(&mac);
    fs::create_dir_all(pc.path("queue/bridge/bridge.log")).unwrap();
    let bridge = pc.start();
    until("the first state", || pc.state().is_some());
    // The start, the rules and the stop are three lines.
    let screen = bridge.screen.clone();
    assert_eq!(bridge.stop(), 0);
    let text = fs::read_to_string(screen).unwrap();
    assert_eq!(text.matches("could not write").count(), 1, "{text}");
}

#[test]
fn before_the_first_accept_it_waits_and_writes_nothing() {
    let [pc, mac] = [Side::new("pc"), Side::new("mac")];
    let says = |bridge: &Bridge| bridge.screen().contains("nothing is accepted yet");
    let bridge = pc.start();
    until("the first words", || says(&bridge));
    assert_eq!(pc.run(&["status"]).0, 10);
    assert_eq!(bridge.stop(), 0);
    assert!(!pc.path("queue/bridge").exists());

    let bridge = pc.start();
    until("the first words", || says(&bridge));
    pc.write_edited(&mac);
    pc.write_accepted(&mac);
    until("the start", || pc.state().is_some());
    assert_eq!(
        bridge.screen().matches("nothing is accepted yet").count(),
        1
    );
    assert_eq!(bridge.stop(), 0);
}
