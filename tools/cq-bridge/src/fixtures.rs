//! Rules files for the unit tests, made from the two examples of
//! `docs/BRIDGE.md`, section 2.4, so those stay valid too.

use std::cell::Cell;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::rc::Rc;
use std::thread;
use std::time::{Duration, Instant};

use cq::bridge::aliases::{AliasList, State};
use cq::bridge::fixtures::{MAC, MAC_ADMIN, MAC_BUILDER};
use cq::bridge::history::History;
use cq::bridge::{Bridge, locks};
use cq::error::Result;
use cq::faults::Disk;
use cq::fsutil;
use cq::root::Root;
use cq::watch::Liveness;

use crate::files::Files;
use crate::folders::{Folders, roots};
use crate::init;
use crate::rules::{File, Rules, parse};
use crate::update::{Updated, update};

const SPEC: &str = include_str!("../../../docs/BRIDGE.md");
/// A path that is absolute on this system. There is no queue at it.
pub const ROOT: &str = if cfg!(windows) {
    "C:/cq-data"
} else {
    "/cq-data"
};

/// The ID of every accepted copy here.
pub const COPY: &str = "4d6e1b0f95c2483ba7f01e9d3c5a8b72";

/// The key of the Mac in the example.
pub const MAC_KEY: &str =
    "SHA256:6342-E78E-BCBC-30A5-F9F7-AB86-91BE-C794-3069-4973-7177-B54F-BF93-27D0-0349-DE2F";
/// Another key, for `nas` in `rules`.
pub const FP2: &str =
    "SHA256:0333-A932-52A5-DAC8-20A4-B8F3-D13B-E337-E9DE-4891-636F-E00C-570F-2316-CFE9-AA34";

/// The example for the computer `name`, with another queue root.
pub fn example(name: &str, root: &str) -> String {
    let start = format!("format = 1\nname = \"{name}\"\n");
    let text = SPEC.replace("\r\n", "\n");
    let at = text.find(&start).expect("the example is in the spec");
    let block = text[at..].split("```").next().unwrap();
    let old = block.lines().find(|l| l.starts_with("queue_root")).unwrap();
    block.replace(old, &format!("queue_root = \"{root}\""))
}

pub fn pc() -> String {
    example("pc", ROOT)
}

/// `text` with `old`, which it has once, replaced.
pub fn edit(text: &str, old: &str, new: &str) -> String {
    assert_eq!(text.matches(old).count(), 1, "{old:?} in {text}");
    text.replace(old, new)
}

/// The same content as an accepted copy, with a stamp, and a registration for
/// each computer and session.
pub fn as_accepted(text: &str) -> String {
    let mut computers: Vec<(String, String)> = Vec::new();
    let mut out = String::new();
    for line in text.lines() {
        out.push_str(line);
        out.push('\n');
        if line == "format = 1" {
            out.push_str(&format!("id = \"{COPY}\"\nrevision = 1\n"));
        }
        let header = |start: &str| {
            let name = line.strip_prefix(start)?.strip_suffix(']')?;
            (!name.contains('.')).then(|| name.to_owned())
        };
        let n = out.len();
        if let Some(name) = header("[computers.") {
            let registration = format!("{n:032x}");
            out.push_str(&format!("registration = \"{registration}\"\n"));
            computers.push((name, registration));
        } else if let Some(alias) = header("[sessions.") {
            let computer = alias.split('-').next().unwrap();
            let (_, registration) = computers.iter().find(|(c, _)| c == computer).unwrap();
            out.push_str(&format!("registration = \"{registration}-{n:032x}\"\n"));
        }
    }
    out
}

/// The example for the PC, with a second computer that has an `admin` too.
pub fn rules(setup: &Setup) -> String {
    let nas = format!(
        "[computers.nas]\naddresses = [\"192.168.1.30\"]\nfingerprints = [\"{FP2}\"]\n\n\
         [sessions.nas-admin]\ncomputer = \"nas\"\nremote_name = \"admin\"\n\n\
         [[allow]]\nfrom = \"nas-admin\"\nto = \"queue-admin\"\ntypes = [\"task\"]\n\n\
         [scopes]\n"
    );
    edit(&setup.pc(), "[scopes]\n", &nas)
}

/// `text` as the accepted copy, with the registrations of the example files
/// for the computer with the key of the Mac.
pub fn accept(setup: &Setup, text: &str) {
    let mut out = String::new();
    let mut registration = None;
    for line in as_accepted(text).lines() {
        let line = match registration.take() {
            Some(registration) => format!("registration = \"{registration}\""),
            None => line.to_owned(),
        };
        registration = match &*line {
            "[computers.mac]" | "[computers.laptop]" => Some(MAC),
            "[sessions.mac-admin]" | "[sessions.laptop-admin]" => Some(MAC_ADMIN),
            "[sessions.mac-builder]" | "[sessions.laptop-builder]" => Some(MAC_BUILDER),
            _ => None,
        };
        out.push_str(&line);
        out.push('\n');
    }
    setup.write_accepted_raw(&out);
}

pub fn edited(text: &str) -> Rules {
    parse(text.as_bytes(), File::Edited).unwrap_or_else(|p| panic!("{p:?} in {text}"))
}

pub fn accepted(text: &str) -> Rules {
    let text = as_accepted(text);
    parse(text.as_bytes(), File::Accepted).unwrap_or_else(|p| panic!("{p:?} in {text}"))
}

/// A process that waits for its stdin, and ends with it or with this.
pub struct OldWatcher(Child);

impl Drop for OldWatcher {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// A temporary settings folder and queue, for one test.
pub struct Setup {
    dir: tempfile::TempDir,
}

impl Setup {
    /// With no rules file yet.
    pub fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let new = Self { dir };
        Root::at(new.root()).init().unwrap();
        std::fs::create_dir_all(new.settings().join("state/bridge")).unwrap();
        new
    }

    /// Both files are the example for the PC, so all of it is in force.
    pub fn accepted() -> Self {
        let new = Self::new();
        new.write_edited(&new.pc());
        new.write_accepted(&new.pc());
        new
    }

    pub fn settings(&self) -> PathBuf {
        self.dir.path().join("settings")
    }

    pub fn root(&self) -> PathBuf {
        self.dir.path().join("queue")
    }

    /// The example for the PC, for the queue of this setup.
    pub fn pc(&self) -> String {
        example("pc", &self.root().display().to_string().replace('\\', "/"))
    }

    pub fn write_edited(&self, text: &str) {
        std::fs::write(self.settings().join("bridge.toml"), text).unwrap();
    }

    /// `text` gets registrations.
    pub fn write_accepted(&self, text: &str) {
        self.write_accepted_raw(&as_accepted(text));
    }

    pub fn write_accepted_raw(&self, text: &str) {
        std::fs::write(self.settings().join("state/bridge/accepted.toml"), text).unwrap();
    }

    /// The arguments of `init` for this setup.
    pub fn init(&self) -> init::Args {
        init::Args {
            name: "pc".to_owned(),
            listen: vec!["192.168.1.10".to_owned()],
            port: None,
            root: self.root(),
        }
    }

    /// Put `bytes` in the key file `name`, which keeps its access rights.
    pub fn replace_key(&self, name: &str, bytes: &[u8]) {
        std::fs::write(self.settings().join("keys").join(name), bytes).unwrap();
    }

    /// Give everybody read access.
    pub fn open_up(&self, path: &Path) {
        assert!(path.starts_with(self.dir.path()));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = path.metadata().unwrap().permissions().mode() | 0o055;
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
        }
        #[cfg(windows)]
        {
            let out = Command::new("icacls")
                .arg(path)
                .args(["/grant", "*S-1-1-0:R"])
                .output()
                .unwrap();
            assert!(out.status.success(), "{out:?}");
        }
    }

    /// Temporary files in the settings folder and in `keys/`.
    pub fn temporary_files(&self) -> usize {
        let all = self.content();
        let is_tmp = |p: &&PathBuf| p.extension().is_some_and(|e| e == "tmp");
        all.iter().map(|(p, _)| p).filter(is_tmp).count()
    }

    /// What a running watcher of an older `cq` for `name` leaves.
    pub fn old_watcher(&self, name: &str) -> OldWatcher {
        let mut command = Command::new("sort");
        let command = command.stdin(Stdio::piped()).stdout(Stdio::null());
        let watcher = OldWatcher(command.spawn().unwrap());
        let root = Root::at(self.root());
        std::fs::create_dir_all(root.inbox(name)).unwrap();
        std::fs::create_dir_all(root.path().join("heartbeat")).unwrap();
        std::fs::write(root.pid_file(name), watcher.0.id().to_string()).unwrap();
        std::fs::write(root.heartbeat(name), "").unwrap();
        assert!(Liveness::read(&root, name).running());
        watcher
    }

    /// Every file and folder of the setup, with the content of the files. Do
    /// not print it: it has keys. Windows lets nobody read a lock that is held.
    pub fn content(&self) -> Vec<(PathBuf, Vec<u8>)> {
        let mut out = Vec::new();
        let mut open = vec![self.dir.path().to_owned()];
        while let Some(dir) = open.pop() {
            for entry in std::fs::read_dir(dir).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    open.push(path.clone());
                    out.push((path, Vec::new()));
                } else {
                    let is_lock = path.extension().is_some_and(|e| e == "lock");
                    let bytes = match std::fs::read(&path) {
                        Err(_) if is_lock => Vec::new(),
                        read => read.unwrap(),
                    };
                    out.push((path, bytes));
                }
            }
        }
        out.sort();
        out
    }

    pub fn read(&self) -> Files {
        Files::read(&self.settings())
    }

    pub fn accepted_path(&self) -> PathBuf {
        self.settings().join("state/bridge/accepted.toml")
    }

    /// Make the accepted copy look as new as the queue expects it.
    pub fn raise_revision(&self) {
        let stamp = self.history().accepted.expect("there was an update");
        let text = std::fs::read_to_string(self.accepted_path()).unwrap();
        let old = text.lines().find(|l| l.starts_with("revision")).unwrap();
        self.write_accepted_raw(&edit(&text, old, &format!("revision = {}", stamp.revision)));
    }

    /// The accepted copy as it is on the disk.
    pub fn read_accepted(&self) -> Rules {
        let bytes = std::fs::read(self.accepted_path()).unwrap();
        parse(&bytes, File::Accepted).unwrap_or_else(|p| panic!("{p:?}"))
    }

    pub fn bridge(&self) -> Bridge {
        Bridge::of(&Root::at(self.root()))
    }

    /// The alias list, which must be valid.
    pub fn list(&self) -> AliasList {
        AliasList::read(&self.bridge()).expect("a valid alias list")
    }

    pub fn history(&self) -> History {
        let history = History::usable(&self.bridge()).unwrap();
        history.expect("there is a history")
    }

    /// Make a history in which `name` is the name of an old remote session.
    pub fn reserve(&self, name: &str) {
        let mut history = History::default();
        history.reserved.insert(name.to_owned());
        let bridge = self.bridge();
        bridge.make_durable(&[]).unwrap();
        bridge.write(&bridge.names(), &history).unwrap();
    }

    /// Mark the session `alias` as removed in the list.
    pub fn mark_removed(&self, alias: &str) {
        let mut list = self.list();
        list.aliases.get_mut(alias).unwrap().state = State::Removed;
        list.outgoing.retain(|r| r.to != alias);
        list.outgoing_control.retain(|r| r.target != alias);
        let bridge = self.bridge();
        bridge.write(&bridge.remotes(), &list).unwrap();
    }

    /// What `act` returns when somebody takes `bridge.lock` for a moment, as
    /// `cq remote list` does, right before `act` wants it. On a slow computer
    /// the moment can be longer than `bridge_again` waits. Then it does not
    /// count, and is done again, a few times.
    pub fn during_a_short_look<T>(&self, act: impl FnMut() -> T) -> T {
        self.during_a_look(Duration::from_millis(400), act)
    }

    fn during_a_look<T>(&self, time: Duration, mut act: impl FnMut() -> T) -> T {
        const TRIES: u32 = 5;
        for _ in 0..TRIES {
            let (bridge, look) = (self.bridge(), Rc::new(Cell::new(None)));
            let disk = Disk::watch();
            let held = Rc::clone(&look);
            disk.at_step("bridge.lock", move || {
                let start = Instant::now();
                let lock = locks::bridge(&bridge).unwrap();
                let lock = lock.expect("nobody has it");
                held.set(Some(thread::spawn(move || {
                    thread::sleep(time);
                    drop(lock);
                    start.elapsed()
                })));
            });
            let result = act();
            let look = look.take().expect("it asked for the lock");
            if look.join().unwrap() < fsutil::RETRY_DELAY * fsutil::RETRIES {
                return result;
            }
        }
        panic!("the lock was held too long {TRIES} times: this computer is too slow for the test");
    }

    /// Take the rules lock and do the steps of section 2.5.
    pub fn update(&self) -> Result<Files> {
        self.update_noting().map(|updated| updated.files)
    }

    /// The same, with what it repaired.
    pub fn update_noting(&self) -> Result<Updated> {
        let settings = self.settings();
        let lock = Folders::open(&settings, &roots(&self.read(), Some(&self.root())))?;
        update(&settings, &lock)
    }
}

#[test]
#[should_panic(expected = "the lock was held too long 5 times")]
fn a_look_that_is_never_short_ends_the_test() {
    let setup = Setup::new();
    let lock = || locks::bridge_again(&setup.bridge()).unwrap().is_some();
    setup.bridge().make_durable(&[]).unwrap();
    setup.during_a_look(fsutil::RETRY_DELAY * fsutil::RETRIES, lock);
}
