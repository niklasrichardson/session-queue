//! Rules files for the unit tests, made from the two examples of
//! `docs/BRIDGE.md`, section 2.4, so those stay valid too.

use std::path::PathBuf;

use cq::root::Root;

use crate::files::Files;
use crate::rules::{File, Rules, parse};

const SPEC: &str = include_str!("../../../docs/BRIDGE.md");
/// A path that is absolute on this system. There is no queue at it.
pub const ROOT: &str = if cfg!(windows) {
    "C:/cq-data"
} else {
    "/cq-data"
};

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

/// The same content as an accepted copy, with a registration for each
/// computer and session.
pub fn as_accepted(text: &str) -> String {
    let mut computers: Vec<(String, String)> = Vec::new();
    let mut out = String::new();
    for line in text.lines() {
        out.push_str(line);
        out.push('\n');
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

pub fn edited(text: &str) -> Rules {
    parse(text.as_bytes(), File::Edited).unwrap_or_else(|p| panic!("{p:?} in {text}"))
}

pub fn accepted(text: &str) -> Rules {
    let text = as_accepted(text);
    parse(text.as_bytes(), File::Accepted).unwrap_or_else(|p| panic!("{p:?} in {text}"))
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

    pub fn read(&self) -> Files {
        Files::read(&self.settings())
    }
}
