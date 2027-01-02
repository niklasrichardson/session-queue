//! `cq-bridge run` and `cq-bridge status` as real programs: two bridges on
//! this computer, each with its own settings folder and queue in a temporary
//! folder, that connect over 127.0.0.1.

use std::fs::{self, File};
use std::net::TcpListener;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU32, Ordering::SeqCst};
use std::thread;
use std::time::{Duration, Instant};

use cq::bridge::aliases::Command as Ask;
use cq::done::{DoneRequest, done};
use cq::message::{DoneInput, MsgType};
use cq::root::Root;
use cq::send::{self, Hops, Outgoing};
use cq::{claim, faults, fsutil, pause, remote, sleep, timefmt};
use dialler::{Dialler, MESSAGE, QUERY, RECEIPT};
use serde_json::{Value, json};
use tempfile::TempDir;

mod dialler;
mod doctor;

/// Longer than the third dial after two that failed, also on a slow computer.
const LONG: Duration = Duration::from_secs(120);

const COMMANDS: [Ask; 4] = [Ask::Pause, Ask::Resume, Ask::Stop, Ask::Wake];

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

/// Windows ends every process in the job of this test program when its last
/// handle goes, also when somebody kills the test program.
#[cfg(windows)]
mod job {
    use std::io;
    use std::mem::{size_of_val, zeroed};
    use std::os::windows::io::AsRawHandle;
    use std::process::Child;
    use std::ptr::null;
    use std::sync::OnceLock;

    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
        JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
        SetInformationJobObject,
    };

    pub fn add(child: &Child) {
        // A handle as a number. Nobody closes it.
        static JOB: OnceLock<usize> = OnceLock::new();
        let job = *JOB.get_or_init(|| make() as usize) as _;
        // SAFETY: both handles are open.
        let is_in = unsafe { AssignProcessToJobObject(job, child.as_raw_handle()) } != 0;
        assert!(is_in, "{}", io::Error::last_os_error());
    }

    fn make() -> *mut std::ffi::c_void {
        // SAFETY: a job without a name, which no child inherits.
        let job = unsafe { CreateJobObjectW(null(), null()) };
        assert!(!job.is_null(), "{}", io::Error::last_os_error());
        // SAFETY: plain data, for which all zeros is valid.
        let mut limits: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { zeroed() };
        limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        // SAFETY: the job is open, and the buffer has the size that is given.
        let is_set = unsafe {
            SetInformationJobObject(
                job,
                JobObjectExtendedLimitInformation,
                (&raw const limits).cast(),
                size_of_val(&limits) as u32,
            )
        };
        assert!(is_set != 0, "{}", io::Error::last_os_error());
        job
    }
}

/// A port that nobody had a moment ago, and that no other test here gets: a
/// bridge that starts again needs the same one. The system gives ports of this
/// range to nobody who does not ask for one.
fn free_port() -> u16 {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    for _ in 0..1000 {
        let next = NEXT.fetch_add(1, SeqCst);
        // Another run at the same time starts elsewhere.
        let port = 20_000 + (std::process::id() % 1200 * 10 + next) % 12_000;
        let port = u16::try_from(port).unwrap();
        if TcpListener::bind(("127.0.0.1", port)).is_ok() {
            return port;
        }
    }
    panic!("no port is free");
}

#[track_caller]
fn until(what: &str, is_done: impl FnMut() -> bool) {
    until_or(what, String::new, is_done);
}

/// `why` is shown when it does not happen.
#[track_caller]
fn until_or(what: &str, why: impl Fn() -> String, mut is_done: impl FnMut() -> bool) {
    let start = Instant::now();
    while !is_done() {
        assert!(start.elapsed() < LONG, "{what} does not happen\n{}", why());
        thread::sleep(Duration::from_millis(100));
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
        // Each `admin` may use every command at the other computer.
        let control = |command: &Ask| {
            let word = serde_json::to_value(command).unwrap();
            let (here, there) = match command.for_session() {
                true => ("admin".to_owned(), format!("{peer}-admin")),
                false => (name.to_owned(), peer.to_owned()),
            };
            [(format!("{peer}-admin"), here), ("admin".to_owned(), there)].map(|(from, target)| {
                format!(
                    "\n[[control]]\nfrom = \"{from}\"\ncommand = {word}\ntarget = \"{target}\"\n"
                )
            })
        };
        let control = COMMANDS.iter().flat_map(control).collect::<String>();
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

[[allow]]
from = "{peer}-admin"
to = "admin"
types = ["task", "info", "result"]

[[allow]]
from = "admin"
to = "{peer}-admin"
types = ["task", "info", "result"]
{control}"#,
            self.port, other.port, other.fingerprint
        )
    }

    /// As an editor does that never leaves half a file. A running bridge can
    /// read at any time, and half the rules can be valid.
    fn replace(&self, path: &str, text: &str) {
        let path = self.path(path);
        let folder = path.parent().unwrap();
        fsutil::write_atomic(folder, &path, text.as_bytes()).unwrap();
    }

    fn write_edited(&self, other: &Side) {
        let text = self.rules(other, "", ["", ""]);
        self.replace("settings/bridge.toml", &text);
    }

    /// What `accept` writes. It needs a terminal, so it is not used here.
    fn write_accepted(&self, other: &Side) {
        let (computer, session) = ("a".repeat(32), "b".repeat(32));
        let stamp = format!("id = \"{}\"\nrevision = 1", "c".repeat(32));
        let computer_line = format!("registration = \"{computer}\"");
        let session_line = format!("registration = \"{computer}-{session}\"");
        let text = self.rules(other, &stamp, [&computer_line, &session_line]);
        self.replace("settings/state/bridge/accepted.toml", &text);
    }

    fn start(&self) -> Bridge {
        self.start_with(|_| {})
    }

    fn start_with(&self, change: impl FnOnce(&mut Command)) -> Bridge {
        let screen = self.path("screen.txt");
        let out = File::create(&screen).unwrap();
        let mut command = self.command(&["run"]);
        command.stderr(out.try_clone().unwrap()).stdout(out);
        change(&mut command);
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            // So that Ctrl+Break reaches no other program.
            const CREATE_NEW_PROCESS_GROUP: u32 = 0x200;
            command.creation_flags(CREATE_NEW_PROCESS_GROUP);
        }
        let bridge = Bridge {
            child: command.spawn().unwrap(),
            screen,
        };
        #[cfg(windows)]
        job::add(&bridge.child);
        bridge
    }

    /// The state of the bridge. `None` while none runs or it has none yet.
    fn state(&self) -> Option<Value> {
        let (code, text) = self.run(&["status", "--json"]);
        let status: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(status["running"], code == 0, "{text}");
        assert!(code == 0 || code == 10, "{text}");
        status.get("state").filter(|s| !s.is_null()).cloned()
    }

    /// Whether `bridge` has this connection with `other`. It waits for the
    /// first state of this bridge, and does not take one of an earlier bridge.
    fn has(&self, bridge: &Bridge, direction: &str, other: &Side) -> bool {
        let mut state = Value::Null;
        until("a state of this bridge", || {
            // Not with `status`, which takes a second while a bridge runs.
            let text = fs::read(self.path("queue/bridge/state.json")).unwrap_or_default();
            state = serde_json::from_slice(&text).unwrap_or_default();
            state["pid"] == bridge.child.id()
        });
        state["computers"][other.name][direction] == true
    }

    fn log(&self) -> String {
        fs::read_to_string(self.path("queue/bridge/bridge.log")).unwrap()
    }

    /// What `cq send` does, for the `admin` here and the one on `other`. It
    /// waits for the list of the bridge: without that, the name would be one
    /// of this queue.
    fn send(&self, other: &Side, kind: MsgType, subject: &str) {
        let root = Root::at(self.path("queue"));
        let list = cq::bridge::Bridge::of(&root).remotes();
        until("a message in the outbox", || {
            if !list.exists() {
                return false;
            }
            let out = Outgoing {
                from: "admin".to_owned(),
                to: format!("{}-admin", other.name),
                kind,
                subject: subject.to_owned(),
                body: BODY.to_owned(),
                reply_to: None,
                parent: None,
                status: None,
            };
            send::send(&root, out, Hops::Lookup).is_ok()
        });
    }

    /// What `cq remote ask` does, for the `admin` here. Returns the transfer
    /// ID.
    fn ask(&self, other: &Side, command: Ask) -> String {
        let root = Root::at(self.path("queue"));
        let target = match command.for_session() {
            true => format!("{}-admin", other.name),
            false => other.name.to_owned(),
        };
        let (id, _) = remote::ask(&root, command, &target, "admin", false).unwrap();
        id.trim().to_owned()
    }

    /// The outcome of what was asked, and its code, once it is known. An
    /// unclear one stays in the outbox.
    #[track_caller]
    fn outcome(&self, other: &Side, id: &str) -> (String, Value) {
        let path = |folder| format!("queue/bridge/{folder}/{}/{id}.json", other.name);
        let mut entry = Value::Null;
        let logs = || format!("{}\n{}", self.log(), other.log());
        until_or("the outcome of a command", logs, || {
            ["outbox", "sent"].iter().any(|folder| {
                let bytes = fs::read(self.path(&path(folder))).unwrap_or_default();
                entry = serde_json::from_slice(&bytes).unwrap_or_default();
                let state = entry["state"].as_str().unwrap_or("waiting");
                !["waiting", "tried"].contains(&state)
            })
        });
        let state = entry["state"].as_str().unwrap().to_owned();
        (state, entry["receipt"]["code"].clone())
    }

    /// Ask and wait for the outcome.
    #[track_caller]
    fn asks(&self, other: &Side, command: Ask) -> (String, Value) {
        let id = self.ask(other, command);
        self.outcome(other, &id)
    }

    fn is_paused(&self) -> bool {
        pause::is_paused(&Root::at(self.path("queue")))
    }

    fn is_asleep(&self) -> bool {
        sleep::is_asleep(&Root::at(self.path("queue")), "admin")
    }

    /// The JSON files in this folder of the queue.
    fn read_all(&self, folder: &str) -> Vec<Value> {
        let folder = self.path("queue").join(folder);
        let read = |stem: String| {
            let bytes = fs::read(folder.join(stem + ".json")).unwrap();
            serde_json::from_slice(&bytes).unwrap()
        };
        let stems = fsutil::json_stems(&folder, |_| true);
        stems.into_iter().map(read).collect()
    }

    /// The subjects of what has arrived for `admin`, in the alphabet's order.
    /// Nobody claims anything here.
    fn subjects(&self) -> Vec<String> {
        let all = self.read_all("inbox/admin");
        let mut all: Vec<_> = all
            .iter()
            .map(|m| m["subject"].as_str().unwrap().to_owned())
            .collect();
        all.sort();
        all
    }

    /// What `cq claim` and `cq done` do with the message for `admin` that has
    /// this subject. The answer is `text`, as a reply or as the reason of a
    /// rejection.
    fn answer(&self, subject: &str, text: &str, is_reply: bool) {
        let root = Root::at(self.path("queue"));
        let messages = self.read_all("inbox/admin");
        let message = messages.iter().find(|m| m["subject"] == subject);
        let id = message.expect("the task")["id"].as_str().unwrap();
        claim::claim(&root, "admin", id).unwrap();
        let text = Some(text.to_owned());
        let input = match is_reply {
            true => DoneInput {
                reply: text,
                ..DoneInput::default()
            },
            false => DoneInput {
                reason: text,
                ..DoneInput::default()
            },
        };
        let request = DoneRequest {
            name: "admin".to_owned(),
            id: id.to_owned(),
            status: None,
            reply: is_reply,
            reject: !is_reply,
            no_answer: false,
            input,
        };
        let report = done(&root, request).unwrap();
        assert!(report.reply_id.is_some(), "{report:?}");
    }

    /// The tasks to `other` are all stored, and each one has its answer in
    /// the inbox of `admin` once.
    #[track_caller]
    fn has_answers(&self, other: &Side, tasks: &[&str]) {
        let entries = self.read_all(&format!("bridge/sent/{}", other.name));
        let inbox = self.read_all("inbox/admin");
        let results: Vec<_> = inbox.iter().filter(|m| m["type"] == "result").collect();
        assert_eq!(results.len(), tasks.len(), "{results:?}");
        for task in tasks {
            let entry = entries.iter().find(|e| e["message"]["subject"] == *task);
            let entry = entry.expect("the entry of the task");
            let id = &entry["message"]["id"];
            let mut found = results.iter().filter(|r| r["reply_to"] == *id);
            let result = found.next().expect("the answer");
            assert!(found.next().is_none(), "two answers for {task}");
            assert_eq!(entry["state"], "stored", "{entry}");
            let note = &entry["result"];
            assert_eq!(note["transfer_id"], result["remote"]["transfer_id"]);
            assert_eq!(note["local_id"], result["id"], "{entry}");
            assert_eq!(result["from"], format!("{}-admin", other.name));
        }
        let held = self.path("queue/bridge/held").join(other.name);
        assert!(fsutil::json_stems(&held, |_| true).is_empty());
    }

    /// Wait until this many messages to `other` have their receipt, and
    /// nothing waits.
    #[track_caller]
    fn until_stored(&self, other: &Side, count: usize) {
        let folder = |name| format!("bridge/{name}/{}", other.name);
        let logs = || format!("{}\n{}", self.log(), other.log());
        until_or("the receipt", logs, || {
            let waits = self.path("queue").join(folder("outbox"));
            fsutil::json_stems(&waits, |_| true).is_empty()
                && fsutil::json_stems(&self.path("queue").join(folder("sent")), |_| true).len()
                    == count
        });
        for entry in self.read_all(&folder("sent")) {
            assert_eq!(entry["state"], "stored", "{entry}");
        }
    }
}

impl Bridge {
    fn screen(&self) -> String {
        fs::read_to_string(&self.screen).unwrap()
    }

    /// End it as the owner does, and return the exit code.
    fn stop(self) -> i32 {
        let id = self.child.id();
        #[cfg(unix)]
        // SAFETY: a signal to a child that was not waited for yet.
        let is_sent = unsafe { libc::kill(id as libc::pid_t, libc::SIGTERM) } == 0;
        #[cfg(windows)]
        let is_sent = {
            use windows_sys::Win32::System::Console::{CTRL_BREAK_EVENT, GenerateConsoleCtrlEvent};
            // SAFETY: it takes two numbers. The child has a group of its own.
            unsafe { GenerateConsoleCtrlEvent(CTRL_BREAK_EVENT, id) != 0 }
        };
        assert!(is_sent, "{}", std::io::Error::last_os_error());
        self.exit_code()
    }

    /// Wait for the end.
    fn exit_code(mut self) -> i32 {
        let mut code = None;
        until("the end of the bridge", || {
            code = self.child.try_wait().unwrap();
            code.is_some()
        });
        code.unwrap().code().expect("no signal has killed it")
    }
}

/// Two bridges that are connected in both directions, because each has sent
/// an info with the subject `hello`. Another program can take a port
/// meanwhile, so it is tried again with others.
fn connected() -> ([Side; 2], [Bridge; 2]) {
    for _ in 0..5 {
        let sides = [Side::new("pc"), Side::new("mac")];
        let [pc, mac] = &sides;
        for (own, other) in [(pc, mac), (mac, pc)] {
            own.write_edited(other);
            own.write_accepted(other);
        }
        let bridges = [pc.start(), mac.start()];
        pc.send(mac, MsgType::Info, "hello");
        mac.send(pc, MsgType::Info, "hello");
        let mut is_taken = false;
        until("a connection in both directions", || {
            let has_problem = |side: &Side| {
                let state = side.state();
                state.is_some_and(|s| s["listening"][0]["problem"].is_string())
            };
            is_taken = has_problem(pc) || has_problem(mac);
            let both = |own: &Side, bridge, other| {
                own.has(bridge, "incoming", other) && own.has(bridge, "outgoing", other)
            };
            is_taken || both(pc, &bridges[0], mac) && both(mac, &bridges[1], pc)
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
    assert!(pc_bridge.screen().contains(" runs for the queue in "));

    let (code, text) = pc.run(&["run"]);
    assert!(code == 5 && text.contains("runs already"), "{text}");

    // The owner of the PC takes the Mac out by hand.
    let rules = fs::read_to_string(pc.path("settings/bridge.toml")).unwrap();
    let own = &rules[..rules.find("[computers.").unwrap()];
    pc.replace("settings/bridge.toml", own);
    until("the end of the connections", || {
        !mac.has(&mac_bridge, "incoming", &pc) && !mac.has(&mac_bridge, "outgoing", &pc)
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

/// The other side sees it at once. After a new start the next message makes a
/// new connection.
#[test]
fn a_bridge_that_stops_says_so_and_can_start_again() {
    let ([pc, mac], [pc_bridge, mac_bridge]) = connected();
    assert_eq!(pc_bridge.stop(), 0);
    until("the end of the connections", || {
        !mac.has(&mac_bridge, "incoming", &pc) && !mac.has(&mac_bridge, "outgoing", &pc)
    });
    assert!(mac.log().contains("code=stopping"), "{}", mac.log());

    let again = pc.start();
    pc.send(&mac, MsgType::Info, "again");
    until("a new connection", || {
        pc.has(&again, "outgoing", &mac) && mac.has(&mac_bridge, "incoming", &pc)
    });
    // And one without the time to say anything.
    drop(again);
    assert!(pc.state().is_none());
    assert_eq!(pc.run(&["status"]).0, 10);
    let again = pc.start();
    pc.send(&mac, MsgType::Info, "again");
    until("a new connection", || {
        pc.has(&again, "outgoing", &mac) && mac.has(&mac_bridge, "incoming", &pc)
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

/// The PC, which listens, and the keys of a Mac, where no bridge runs: the
/// test dials as the Mac.
fn listening(change: impl Fn(&mut Command)) -> ([Side; 2], Bridge) {
    for _ in 0..5 {
        let [pc, mac] = [Side::new("pc"), Side::new("mac")];
        pc.write_edited(&mac);
        pc.write_accepted(&mac);
        let bridge = pc.start_with(&change);
        let mut listening = Value::Null;
        until("a state with the port", || {
            let state = pc.state().unwrap_or_default();
            listening = state["listening"][0].clone();
            listening.is_object()
        });
        if !listening["problem"].is_string() {
            return ([pc, mac], bridge);
        }
    }
    panic!("no free port");
}

const BODY: &str = "Please run the tests on main.";

/// A message as `cq-bridge` sends it, written from section 6.3 of the spec.
fn task() -> Value {
    let now = timefmt::now();
    json!({
        "transfer_id": "77aa03c1d6f24b7e9b2f4c5d6e7f8091",
        "type": "task",
        "from": "admin",
        "to": "admin",
        "subject": "Run the tests",
        "body": BODY,
        "hops": 0,
        "original_id": format!("{}-admin-c04d", timefmt::id_stamp(now)),
        "created": timefmt::rfc3339(now),
        "queued_at": timefmt::rfc3339(now),
    })
}

/// The IDs of the messages for `admin` that nobody has claimed.
fn waiting(pc: &Side) -> Vec<String> {
    let inbox = Root::at(pc.path("queue")).inbox("admin");
    fsutil::json_stems(&inbox, |_| true)
}

#[test]
fn a_message_from_another_computer_is_in_the_queue_once() {
    let ([pc, mac], bridge) = listening(|_| {});
    let task = task();
    let mut dialler = Dialler::connect(&mac, &pc);
    let (kind, receipt) = dialler.ask(MESSAGE, &task).expect("an answer");
    assert_eq!((kind, &receipt["outcome"]), (RECEIPT, &json!("stored")));
    let id = receipt["local_id"].as_str().unwrap();
    assert_eq!(waiting(&pc), [id]);

    // What `cq claim` prints.
    let root = Root::at(pc.path("queue"));
    let claimed = claim::claim(&root, "admin", id).unwrap();
    let claimed: Value = serde_json::from_slice(&claimed).unwrap();
    assert_eq!(claimed["from"], "mac-admin");
    assert_eq!(claimed["body"], BODY);
    assert_eq!(claimed["remote"]["transfer_id"], task["transfer_id"]);

    // Again, and on a new connection.
    let same = Some((RECEIPT, receipt.clone()));
    assert_eq!(dialler.ask(MESSAGE, &task), same);
    let mut dialler = Dialler::connect(&mac, &pc);
    assert_eq!(dialler.ask(MESSAGE, &task), same);
    let query = json!({
        "transfer_id": task["transfer_id"],
        "kind": "message",
        "queued_at": task["queued_at"],
    });
    assert_eq!(dialler.ask(QUERY, &query), same);
    assert!(waiting(&pc).is_empty());

    assert_eq!(bridge.stop(), 0);
    let log = pc.log();
    let line = format!(
        " in message stored computer=mac from=mac-admin to=admin type=task transfer={} local={id}\n",
        task["transfer_id"].as_str().unwrap()
    );
    assert_eq!(log.matches(&line).count(), 1, "{log}");
    assert!(
        !log.contains(BODY) && !log.contains("Run the tests"),
        "{log}"
    );
}

/// The program ends, as with `kill`, when the message is prepared and not in
/// the queue yet. The next start finishes it.
#[test]
fn a_bridge_that_ends_during_a_message_finishes_it_at_the_next_start() {
    let step = "receive.prepared";
    let ([pc, mac], bridge) = listening(|command| {
        command.env(faults::ENV_CRASH_AFTER, step);
    });
    let task = task();
    assert_eq!(Dialler::connect(&mac, &pc).ask(MESSAGE, &task), None);
    assert_eq!(bridge.exit_code(), faults::CRASHED);
    assert!(waiting(&pc).is_empty());

    let bridge = pc.start();
    until("the recovery", || waiting(&pc).len() == 1);
    until("a state", || pc.state().is_some());
    let (_, receipt) = Dialler::connect(&mac, &pc).ask(MESSAGE, &task).unwrap();
    assert_eq!(receipt["outcome"], "stored");
    assert_eq!(receipt["local_id"], waiting(&pc)[0]);
    assert_eq!(waiting(&pc).len(), 1);
    assert_eq!(bridge.stop(), 0);
    assert_eq!(pc.log().matches(" recovered\n").count(), 1, "{}", pc.log());
}

#[test]
fn an_info_and_a_task_pass_in_both_directions() {
    let ([pc, mac], [pc_bridge, mac_bridge]) = connected();
    for (from, to) in [(&pc, &mac), (&mac, &pc)] {
        from.send(to, MsgType::Task, "work");
        from.until_stored(to, 2);
        assert_eq!(to.subjects(), ["hello", "work"]);
        let sent = from.read_all(&format!("bridge/sent/{}", to.name));
        for message in to.read_all("inbox/admin") {
            assert_eq!(message["from"], format!("{}-admin", from.name));
            assert_eq!(message["body"], BODY);
            let is_task = message["subject"] == "work";
            assert_eq!(message["type"], if is_task { "task" } else { "info" });
            let transfer = &message["remote"]["transfer_id"];
            let entry = sent.iter().find(|e| e["transfer_id"] == *transfer);
            let entry = entry.expect("its entry");
            assert_eq!(entry["tries"], 1, "{entry}");
            assert_eq!(entry["receipt"]["local_id"], message["id"], "{entry}");
        }
        // Each bridge has one connection that it dialled, for everything.
        let log = from.log();
        assert_eq!(log.matches(" out connect open ").count(), 1, "{log}");
        assert_eq!(log.matches(" out message stored ").count(), 2, "{log}");
        assert!(!log.contains(BODY) && !log.contains("hello"), "{log}");
    }
    assert_eq!(pc_bridge.stop(), 0);
    assert_eq!(mac_bridge.stop(), 0);
}

fn crash_after(step: &'static str) -> impl Fn(&mut Command) {
    move |command| {
        command.env(faults::ENV_CRASH_AFTER, step);
    }
}

/// The bridge that sends ends at each step, and the next one goes on.
#[test]
fn a_sender_that_ends_at_any_step_sends_it_once() {
    let ([pc, mac], [pc_bridge, _mac_bridge]) = connected();
    pc.until_stored(&mac, 1);
    drop(pc_bridge);
    let mut subjects = vec!["hello".to_owned()];
    for step in ["send.tried", "send.answered", "send.moved"] {
        let bridge = pc.start_with(crash_after(step));
        pc.send(&mac, MsgType::Task, step);
        assert_eq!(bridge.exit_code(), faults::CRASHED, "{step}");
        let _bridge = pc.start();
        subjects.push(step.to_owned());
        pc.until_stored(&mac, subjects.len());
        subjects.sort();
        assert_eq!(mac.subjects(), subjects);
    }
}

/// The same for the one that takes it, after the message is in the inbox.
#[test]
fn a_receiver_that_ends_before_its_receipt_has_it_once() {
    let ([pc, mac], [_pc_bridge, mac_bridge]) = connected();
    pc.until_stored(&mac, 1);
    drop(mac_bridge);
    let mut subjects = vec!["hello".to_owned()];
    for step in ["receive.moved", "receive.finished"] {
        let bridge = mac.start_with(crash_after(step));
        pc.send(&mac, MsgType::Task, step);
        assert_eq!(bridge.exit_code(), faults::CRASHED, "{step}");
        let _bridge = mac.start();
        subjects.push(step.to_owned());
        pc.until_stored(&mac, subjects.len());
        subjects.sort();
        assert_eq!(mac.subjects(), subjects);
    }
}

/// Without a fixed step: each side is killed while messages go both ways.
#[test]
fn nothing_is_lost_or_doubled_when_either_side_is_killed() {
    let ([pc, mac], [pc_bridge, mac_bridge]) = connected();
    let mut subjects: Vec<_> = (10..20).map(|n| format!("message {n}")).collect();
    let send_all = |from: &Side, to| {
        for subject in &subjects {
            from.send(to, MsgType::Info, subject);
        }
    };
    send_all(&pc, &mac);
    until("the first of them", || mac.subjects().len() > 2);
    drop(mac_bridge);
    let _mac_bridge = mac.start();
    send_all(&mac, &pc);
    until("the first of them", || pc.subjects().len() > 2);
    drop(pc_bridge);
    let _pc_bridge = pc.start();
    subjects.insert(0, "hello".to_owned());
    for (from, to) in [(&pc, &mac), (&mac, &pc)] {
        from.until_stored(to, subjects.len());
        assert_eq!(to.subjects(), subjects);
    }
}

const ANSWER: &str = "All tests pass on main.";

#[test]
fn the_answer_to_a_task_comes_back_in_both_directions() {
    let ([pc, mac], [pc_bridge, mac_bridge]) = connected();
    for (from, to) in [(&pc, &mac), (&mac, &pc)] {
        for (subject, is_reply) in [("work", true), ("more work", false)] {
            from.send(to, MsgType::Task, subject);
            until("the task", || {
                to.subjects().iter().any(|found| found == subject)
            });
            to.answer(subject, ANSWER, is_reply);
        }
        let results = || {
            let mut all = from.read_all("inbox/admin");
            all.retain(|m| m["type"] == "result");
            all
        };
        until("the answers", || results().len() == 2);
        for result in results() {
            let is_reply = result["status"] == "ok";
            assert!(is_reply || result["status"] == "rejected", "{result}");
            assert_eq!(result["body"], ANSWER);
            assert_eq!(result["hops"], 1);
        }
    }
    for (from, to) in [(&pc, &mac), (&mac, &pc)] {
        // `hello`, two tasks and two answers.
        from.until_stored(to, 5);
        from.has_answers(to, &["work", "more work"]);
        let count = |event: &str| {
            let log = from.log();
            let lines = log.lines().filter(|l| l.contains(event));
            lines.filter(|l| l.contains(" type=result ")).count()
        };
        // A line comes after the files that it is about.
        until("the lines in the log", || {
            count(" in message stored ") >= 2 && count(" out message stored ") >= 2
        });
        let log = from.log();
        assert_eq!(count(" in message stored "), 2, "{log}");
        assert_eq!(count(" out message stored "), 2, "{log}");
        assert!(!log.contains(ANSWER) && !log.contains("more work"), "{log}");
    }
    assert_eq!(pc_bridge.stop(), 0);
    assert_eq!(mac_bridge.stop(), 0);
}

/// The PC asks and the Mac answers. First the one that takes the answer ends,
/// then the one that sends it. The other steps are tested without a network.
#[test]
fn an_answer_arrives_once_when_either_bridge_ends() {
    let ([pc, mac], [pc_bridge, mac_bridge]) = connected();
    let mut bridges = [Some(pc_bridge), Some(mac_bridge)];
    let steps = [
        (0, "receive.moved"),
        (0, "receive.noted"),
        (1, "send.tried"),
        (1, "send.answered"),
    ];
    let mut tasks = Vec::new();
    for (side, step) in steps {
        let own = [&pc, &mac][side];
        pc.send(&mac, MsgType::Task, step);
        tasks.push(step);
        pc.until_stored(&mac, 1 + tasks.len());
        bridges[side] = None;
        let bridge = own.start_with(crash_after(step));
        mac.answer(step, ANSWER, true);
        assert_eq!(bridge.exit_code(), faults::CRASHED, "{step}");
        bridges[side] = Some(own.start());
        mac.until_stored(&pc, 1 + tasks.len());
        pc.has_answers(&mac, &tasks);
    }
}

/// Without a fixed step: tasks go both ways, and each one is answered as soon
/// as it is there.
#[test]
fn no_answer_is_lost_or_doubled_when_either_side_is_killed() {
    const COUNT: usize = 6;
    let ([pc, mac], [pc_bridge, mac_bridge]) = connected();
    let mut bridges = [Some(pc_bridge), Some(mac_bridge)];
    let names: Vec<_> = (0..COUNT).map(|n| format!("task {n}")).collect();
    let tasks: Vec<_> = names.iter().map(String::as_str).collect();
    for task in &tasks {
        pc.send(&mac, MsgType::Task, task);
        mac.send(&pc, MsgType::Task, task);
    }
    let mut answered = 0;
    until("an answer to each task", || {
        for side in [&pc, &mac] {
            for message in side.read_all("inbox/admin") {
                if message["type"] != "task" {
                    continue;
                }
                side.answer(message["subject"].as_str().unwrap(), ANSWER, true);
                answered += 1;
                // Twice each, while the others are on their way.
                if answered % 3 == 0 {
                    let n = answered / 3 % 2;
                    bridges[n] = None;
                    bridges[n] = Some([&pc, &mac][n].start());
                }
            }
        }
        answered == 2 * COUNT
    });
    for (from, to) in [(&pc, &mac), (&mac, &pc)] {
        from.until_stored(to, 1 + 2 * COUNT);
    }
    pc.has_answers(&mac, &tasks);
    mac.has_answers(&pc, &tasks);
}

fn applied() -> (String, Value) {
    ("applied".to_owned(), Value::Null)
}

/// Also while the other side is paused, and while the one that asks is. What
/// the owner there has set stays.
#[test]
fn one_bridge_pauses_resumes_stops_and_wakes_the_other() {
    let ([pc, mac], [pc_bridge, mac_bridge]) = connected();
    for (from, to) in [(&pc, &mac), (&mac, &pc)] {
        from.until_stored(to, 1);
        let own_pause = Root::at(from.path("queue")).pause();
        fs::write(&own_pause, "").unwrap();
        assert_eq!(from.asks(to, Ask::Pause), applied());
        fs::remove_file(own_pause).unwrap();
        assert!(to.is_paused() && !from.is_paused());

        // A message waits, and the commands go past it.
        from.send(to, MsgType::Info, "later");
        assert_eq!(from.asks(to, Ask::Stop), applied());
        assert!(to.is_asleep() && !from.is_asleep());
        assert_eq!(from.asks(to, Ask::Stop).1, "already");
        let their_pause = Root::at(to.path("queue")).pause();
        fs::write(&their_pause, "mine").unwrap();
        assert_eq!(from.asks(to, Ask::Resume), applied());
        assert!(to.is_paused() && to.read_all("bridge/holds").is_empty());
        assert_eq!(fs::read(&their_pause).unwrap(), b"mine");
        // Nothing watches there.
        assert_eq!(from.asks(to, Ask::Wake).1, "flag-only");
        assert!(!to.is_asleep());
        assert_eq!(from.asks(to, Ask::Wake).1, "already");
        // `from` can have a notice about its own refused `wake`.
        let has_it = || to.subjects().iter().any(|s| s == "later");
        assert!(!has_it());

        let root = Root::at(to.path("queue"));
        sleep::sleep(&root, "admin", "admin", None).unwrap();
        let refused = ("refused".to_owned(), json!("not-yours"));
        assert_eq!(from.asks(to, Ask::Wake), refused);
        assert!(to.is_asleep());
        sleep::wake(&root, "admin", "admin").unwrap();
        fs::remove_file(their_pause).unwrap();
        until("the message", has_it);
    }
    assert_eq!(pc_bridge.stop(), 0);
    assert_eq!(mac_bridge.stop(), 0);
    for side in [&pc, &mac] {
        let log = side.log();
        for event in ["in control applied", "out control applied"] {
            assert_eq!(log.matches(&format!(" {event} ")).count(), 6, "{log}");
        }
        for event in ["in control refused", "out control refused"] {
            assert_eq!(log.matches(&format!(" {event} ")).count(), 1, "{log}");
        }
    }
}

/// The bridge ends at a step of a command. Before the final record, the
/// outcome is `unclear`, and the owner's `resume` in between stays.
#[test]
fn a_command_is_done_at_most_once_when_the_receiver_ends() {
    let ([pc, mac], [_pc_bridge, mac_bridge]) = connected();
    pc.until_stored(&mac, 1);
    drop(mac_bridge);
    let holds = mac.path("queue/bridge/holds");
    let unclear = ("unclear".to_owned(), json!("crash"));
    for (step, count, outcome) in [
        ("receive.prepared", 0, unclear.clone()),
        ("receive.carried_out", 1, unclear),
        ("receive.finished", 1, applied()),
    ] {
        let bridge = mac.start_with(crash_after(step));
        let id = pc.ask(&mac, Ask::Pause);
        assert_eq!(bridge.exit_code(), faults::CRASHED, "{step}");
        let all = fsutil::json_stems(&holds, |_| true);
        assert_eq!(all.len(), count, "{step}");
        for stem in all {
            fs::remove_file(holds.join(stem + ".json")).unwrap();
        }
        let _bridge = mac.start();
        assert_eq!(pc.outcome(&mac, &id), outcome, "{step}");
        assert!(!mac.is_paused(), "{step}");
    }
}

/// The one that asks ends at a step. The command is done once.
#[test]
fn a_command_is_done_once_when_the_sender_ends() {
    let ([pc, mac], [pc_bridge, _mac_bridge]) = connected();
    pc.until_stored(&mac, 1);
    drop(pc_bridge);
    for (i, step) in ["send.tried", "send.answered", "send.moved"]
        .into_iter()
        .enumerate()
    {
        let command = [Ask::Stop, Ask::Wake][i % 2];
        let bridge = pc.start_with(crash_after(step));
        let id = pc.ask(&mac, command);
        assert_eq!(bridge.exit_code(), faults::CRASHED, "{step}");
        let _bridge = pc.start();
        assert_eq!(pc.outcome(&mac, &id).0, "applied", "{step}");
        assert_eq!(mac.is_asleep(), command == Ask::Stop, "{step}");
        let log = mac.log();
        assert_eq!(log.matches(" in control applied ").count(), i + 1, "{log}");
    }
}

/// Without a fixed step: each side is killed while commands cross. Every one
/// has an outcome, and the last one that was applied is what counts.
#[test]
fn commands_have_an_outcome_when_either_side_is_killed() {
    let ([pc, mac], [pc_bridge, mac_bridge]) = connected();
    pc.until_stored(&mac, 1);
    let mut bridges = [Some(pc_bridge), Some(mac_bridge)];
    let mut ids = Vec::new();
    for round in 0..4 {
        ids.push(pc.ask(&mac, Ask::Pause));
        ids.push(pc.ask(&mac, Ask::Resume));
        ids.push(pc.ask(&mac, Ask::Stop));
        // At another moment each time.
        thread::sleep(Duration::from_millis(150 * round));
        let n = usize::try_from(round).unwrap() % 2;
        bridges[n] = None;
        bridges[n] = Some([&pc, &mac][n].start());
    }
    for id in &ids {
        let (state, code) = pc.outcome(&mac, id);
        let is_known = state == "applied" || state == "unclear" && code == "crash";
        assert!(is_known, "{state} {code}");
    }
    assert_eq!(pc.asks(&mac, Ask::Resume).0, "applied");
    assert_eq!(pc.asks(&mac, Ask::Wake).0, "applied");
    assert!(!mac.is_paused() && !mac.is_asleep());
    assert!(mac.read_all("bridge/holds").is_empty());
    for folder in ["prepared/pc", "staging/pc"] {
        let path = mac.path("queue/bridge").join(folder);
        assert!(fsutil::json_stems(&path, |_| true).is_empty());
    }
}
