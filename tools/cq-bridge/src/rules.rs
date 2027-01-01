//! The content of `bridge.toml` and of the accepted copy, and their strict
//! reading (`docs/BRIDGE.md`, sections 2.1 to 2.3). Any problem makes the
//! whole file unusable, so a reader never works with a part of the rules.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::path::{Path, PathBuf};

use clap::ValueEnum;
use cq::bridge::aliases::{BRIDGE_NAME, Command};
use cq::bridge::history::Stamp;
use cq::bridge::values::{ComputerName, CopyId, Registration};
use cq::message::MsgType;
use cq::names::is_valid_name;
use toml::Spanned;
use toml::de::{DeTable, DeValue};

use crate::values::{Address, Fingerprint, Subnet};

pub const MAX_BYTES: usize = 256 * 1024;
pub const DEFAULT_PORT: u16 = 47810;
const MAX_COMPUTERS: usize = 16;
const MAX_SESSIONS: usize = 64;
const MAX_RULES: usize = 256;
const MAX_ADDRESSES: usize = 8;
const MAX_FINGERPRINTS: usize = 2;
const MAX_SCOPE_CHARS: usize = 200;
/// Why a path that does not look local is refused as the queue root.
pub const NETWORK_PATH: &str = "must not be a network path";

/// Which of the two files is read. They have the same fields, but only the
/// accepted copy has registrations and may have empty lists.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum File {
    Edited,
    Accepted,
}

/// What is wrong in a file, and where.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Problem {
    /// `None` when it is about the whole file.
    pub line: Option<usize>,
    /// Empty when it is about no field.
    pub field: String,
    pub rule: String,
}

impl Problem {
    /// About the whole file.
    pub fn file(rule: impl Into<String>) -> Self {
        Self {
            line: None,
            field: String::new(),
            rule: rule.into(),
        }
    }
}

impl fmt::Display for Problem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if let Some(line) = self.line {
            write!(f, "line {line}: ")?;
        }
        if !self.field.is_empty() {
            write!(f, "{} ", self.field)?;
        }
        f.write_str(&self.rule)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rules {
    /// Only in the accepted copy.
    pub stamp: Option<Stamp>,
    /// Only in the accepted copy: its last removal was saved while nobody
    /// could compare it with the queue, so its revision did not rise yet.
    pub uncompared: bool,
    pub name: ComputerName,
    pub queue_root: QueueRoot,
    pub listen: Listen,
    pub computers: BTreeMap<ComputerName, Computer>,
    pub sessions: BTreeMap<String, Session>,
    pub allow: Vec<Allow>,
    pub control: Vec<Control>,
    pub scopes: BTreeMap<String, String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueueRoot {
    pub path: PathBuf,
    pub line: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Listen {
    pub addresses: Vec<Address>,
    pub port: u16,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Computer {
    /// Only in the accepted copy.
    pub registration: Option<Registration>,
    pub addresses: Vec<Address>,
    pub allow_from: Vec<Subnet>,
    pub port: u16,
    pub fingerprints: Vec<Fingerprint>,
    pub limits: Limits,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    pub expire_hours: u16,
    pub max_waiting: u16,
    pub messages_per_hour: u16,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            expire_hours: 24,
            max_waiting: 200,
            messages_per_hour: 120,
        }
    }
}

/// A session on a remote computer. Its key in the map is its alias here.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Session {
    /// Only in the accepted copy.
    pub registration: Option<Registration>,
    pub computer: ComputerName,
    pub remote_name: String,
    pub line: usize,
}

/// `from` may send these types to `to`. Exactly one of the two is an alias.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Allow {
    pub from: String,
    pub to: String,
    pub types: Vec<MsgType>,
    pub line: usize,
}

/// `from` may use this command on `target`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Control {
    pub from: String,
    pub command: Command,
    pub target: String,
    pub line: usize,
}

impl Rules {
    pub fn is_alias(&self, name: &str) -> bool {
        self.sessions.contains_key(name)
    }

    /// To compare two files: the same but for the lines.
    pub fn without_lines(mut self) -> Self {
        self.queue_root.line = 0;
        self.sessions.values_mut().for_each(|s| s.line = 0);
        self.allow.iter_mut().for_each(|r| r.line = 0);
        self.control.iter_mut().for_each(|r| r.line = 0);
        self
    }

    /// The sessions of this computer that a rule names.
    pub fn local_names(&self) -> BTreeSet<&str> {
        let sessions = self.allow.iter().flat_map(|a| [&a.from, &a.to]);
        let control = self.control.iter().flat_map(|c| {
            let target = c.command.for_session().then_some(&c.target);
            [Some(&c.from), target].into_iter().flatten()
        });
        let names = sessions.chain(control).map(String::as_str);
        names.filter(|name| !self.is_alias(name)).collect()
    }
}

pub const COMMANDS: [Command; 4] = [
    Command::Pause,
    Command::Resume,
    Command::Stop,
    Command::Wake,
];

pub fn command_name(command: Command) -> &'static str {
    match command {
        Command::Pause => "pause",
        Command::Resume => "resume",
        Command::Stop => "stop",
        Command::Wake => "wake",
    }
}

/// Read a rules file. The error has every problem that does not follow from
/// another one, in the order of the lines.
pub fn parse(bytes: &[u8], file: File) -> Result<Rules, Vec<Problem>> {
    let line_at = |at: usize| bytes[..at].iter().filter(|b| **b == b'\n').count() + 1;
    if bytes.len() > MAX_BYTES {
        return Err(vec![Problem::file(format!(
            "must be at most {} KiB",
            MAX_BYTES / 1024
        ))]);
    }
    let text = std::str::from_utf8(bytes).map_err(|e| {
        vec![Problem {
            line: Some(line_at(e.valid_up_to())),
            ..Problem::file("must be UTF-8")
        }]
    })?;
    let table = DeTable::parse(text).map_err(|e| {
        vec![Problem {
            line: e.span().map(|s| line_at(s.start.min(bytes.len()))),
            ..Problem::file(format!("not valid TOML: {}", e.message()))
        }]
    })?;
    let mut reader = Reader {
        text,
        file,
        problems: Vec::new(),
    };
    reader.rules(&Table {
        path: String::new(),
        line: 1,
        fields: table.get_ref(),
    })
}

type Value<'t> = Spanned<DeValue<'t>>;

/// One table of the file, and where it is.
struct Table<'t> {
    path: String,
    line: usize,
    fields: &'t DeTable<'t>,
}

impl<'t> Table<'t> {
    fn get(&self, key: &str) -> Option<&'t Value<'t>> {
        self.fields.get(key)
    }

    fn field(&self, key: &str) -> String {
        if self.path.is_empty() {
            key.to_owned()
        } else {
            format!("{}.{key}", self.path)
        }
    }
}

/// Each method that returns `None` for a wrong value has added a problem.
struct Reader<'t> {
    text: &'t str,
    file: File,
    problems: Vec<Problem>,
}

impl<'t> Reader<'t> {
    fn line<T>(&self, value: &Spanned<T>) -> usize {
        let before = &self.text.as_bytes()[..value.span().start];
        before.iter().filter(|b| **b == b'\n').count() + 1
    }

    fn problem(&mut self, line: usize, field: impl Into<String>, rule: impl Into<String>) {
        self.problems.push(Problem {
            line: Some(line),
            field: field.into(),
            rule: rule.into(),
        });
    }

    /// The problems so far. A later step works with the values of an earlier
    /// one, so it would only repeat them in other words.
    fn stop(&mut self) -> Result<(), Vec<Problem>> {
        if self.problems.is_empty() {
            return Ok(());
        }
        let mut problems = std::mem::take(&mut self.problems);
        problems.sort_by_key(|p| p.line);
        Err(problems)
    }

    /// Every field of the table is one of `known`.
    fn only(&mut self, table: &Table, known: &[&str]) {
        for key in table.fields.keys() {
            if !known.contains(&key.get_ref().as_ref()) {
                let line = self.line(key);
                self.problem(line, table.field(key.get_ref()), "is not a known field");
            }
        }
    }

    fn required(&mut self, table: &Table<'t>, key: &str) -> Option<&'t Value<'t>> {
        let value = table.get(key);
        if value.is_none() {
            self.problem(table.line, table.field(key), "is missing");
        }
        value
    }

    fn string(&mut self, table: &Table<'t>, key: &str) -> Option<(&'t str, usize)> {
        let value = self.required(table, key)?;
        let line = self.line(value);
        match value.get_ref().as_str() {
            Some(s) => Some((s, line)),
            None => {
                self.problem(line, table.field(key), "must be a string");
                None
            }
        }
    }

    /// A string that `read` turns into a value.
    fn parsed<T>(
        &mut self,
        table: &Table<'t>,
        key: &str,
        read: impl Fn(&str) -> Result<T, String>,
    ) -> Option<(T, usize)> {
        let (s, line) = self.string(table, key)?;
        match read(s) {
            Ok(v) => Some((v, line)),
            Err(rule) => {
                self.problem(line, table.field(key), rule);
                None
            }
        }
    }

    fn integer(&mut self, table: &Table<'t>, key: &str, range: (u16, u16), default: u16) -> u16 {
        let Some(value) = table.get(key) else {
            return default;
        };
        let n = value
            .get_ref()
            .as_integer()
            .and_then(|i| i64::from_str_radix(i.as_str(), i.radix()).ok())
            .and_then(|n| u16::try_from(n).ok())
            .filter(|n| (range.0..=range.1).contains(n));
        n.unwrap_or_else(|| {
            let line = self.line(value);
            let rule = format!("must be a whole number from {} to {}", range.0, range.1);
            self.problem(line, table.field(key), rule);
            default
        })
    }

    /// A list of strings that `read` turns into values, with no repeats.
    fn list<T: PartialEq>(
        &mut self,
        table: &Table<'t>,
        key: &str,
        (min, max): (usize, usize),
        read: impl Fn(&str) -> Result<T, String>,
    ) -> Vec<(T, usize)> {
        // Only the accepted copy may be empty where the edited file may not.
        let min = if self.file == File::Accepted { 0 } else { min };
        let mut out: Vec<(T, usize)> = Vec::new();
        let Some(value) = table.get(key) else {
            if min > 0 {
                self.problem(table.line, table.field(key), "is missing");
            }
            return out;
        };
        let field = table.field(key);
        let line = self.line(value);
        let Some(items) = value.get_ref().as_array() else {
            self.problem(line, field, "must be a list of strings");
            return out;
        };
        if !(min..=max).contains(&items.len()) {
            let rule = format!("must have {min} to {max} entries");
            self.problem(line, field, rule);
            return out;
        }
        for item in items.iter() {
            let line = self.line(item);
            let Some(s) = item.get_ref().as_str() else {
                self.problem(line, &field, "must be a list of strings");
                continue;
            };
            match read(s) {
                Err(rule) => self.problem(line, &field, format!("has {s:?}: {rule}")),
                Ok(v) if out.iter().any(|(o, _)| *o == v) => {
                    self.problem(line, &field, format!("has {s:?} twice"));
                }
                Ok(v) => out.push((v, line)),
            }
        }
        out
    }

    /// The tables under `key`, each with its name.
    fn named(&mut self, table: &Table<'t>, key: &str, max: usize) -> Vec<(&'t str, Table<'t>)> {
        let Some(value) = table.get(key) else {
            return Vec::new();
        };
        let field = table.field(key);
        let line = self.line(value);
        let Some(entries) = value.get_ref().as_table() else {
            self.problem(line, field, "must be a table");
            return Vec::new();
        };
        if entries.len() > max {
            self.problem(line, field, format!("must have at most {max} entries"));
            return Vec::new();
        }
        let mut out = Vec::new();
        for (name, value) in entries {
            let line = self.line(name);
            let path = format!("{field}.{}", name.get_ref());
            match value.get_ref().as_table() {
                Some(fields) => out.push((name.get_ref().as_ref(), Table { path, line, fields })),
                None => self.problem(line, path, "must be a table"),
            }
        }
        out
    }

    /// The tables of the list `key`.
    fn listed(&mut self, table: &Table<'t>, key: &str) -> Vec<Table<'t>> {
        let Some(value) = table.get(key) else {
            return Vec::new();
        };
        let line = self.line(value);
        let Some(items) = value.get_ref().as_array() else {
            self.problem(line, key, format!("must be written as [[{key}]] tables"));
            return Vec::new();
        };
        if items.len() > MAX_RULES {
            self.problem(line, key, format!("must have at most {MAX_RULES} tables"));
            return Vec::new();
        }
        let mut out = Vec::new();
        for item in items.iter() {
            let line = self.line(item);
            match item.get_ref().as_table() {
                Some(fields) => out.push(Table {
                    path: key.to_owned(),
                    line,
                    fields,
                }),
                None => self.problem(line, key, format!("must be written as [[{key}]] tables")),
            }
        }
        out
    }

    /// `None` in the edited file, where the field is not known.
    fn registration(&mut self, table: &Table<'t>) -> Option<Registration> {
        if self.file == File::Edited {
            return None;
        }
        self.parsed(table, "registration", |s| {
            Registration::try_from(s.to_owned()).map_err(|_| "is not a registration".to_owned())
        })
        .map(|(r, _)| r)
    }

    /// The fields of a table that also has a registration in the accepted
    /// copy.
    fn only_with_registration(&mut self, table: &Table, known: &[&str]) {
        let mut known = known.to_vec();
        if self.file == File::Accepted {
            known.push("registration");
        }
        self.only(table, &known);
    }

    fn rules(&mut self, root: &Table<'t>) -> Result<Rules, Vec<Problem>> {
        // Another format can have other fields, so this comes first.
        if let Some(format) = self.required(root, "format")
            && format.get_ref().as_integer().map(|i| i.as_str()) != Some("1")
        {
            let line = self.line(format);
            self.problem(line, "format", "must be 1");
        }
        self.stop()?;

        let mut known = vec![
            "format",
            "name",
            "queue_root",
            "listen",
            "computers",
            "sessions",
            "allow",
            "control",
            "scopes",
        ];
        if self.file == File::Accepted {
            known.extend(["id", "revision", "uncompared"]);
        }
        self.only(root, &known);
        let stamp = self.stamp(root);
        let uncompared = self.uncompared(root);
        let name = self.parsed(root, "name", computer_name);
        let queue_root = self.parsed(root, "queue_root", |s| {
            let path = PathBuf::from(s);
            if !path.is_absolute() {
                Err("must be an absolute path".to_owned())
            } else if !looks_local(&path) {
                Err(NETWORK_PATH.to_owned())
            } else {
                Ok(path)
            }
        });
        let listen = self.listen(root);
        let computers = self.computers(root, name.as_ref().map(|(n, _)| n));
        self.stop()?;
        let (Some((name, _)), Some((path, line)), Some(listen)) = (name, queue_root, listen) else {
            unreachable!("a missing value adds a problem");
        };

        let sessions = self.sessions(root, &computers);
        self.stop()?;

        let mut rules = Rules {
            stamp,
            uncompared,
            name,
            queue_root: QueueRoot { path, line },
            listen,
            computers,
            sessions,
            allow: Vec::new(),
            control: Vec::new(),
            scopes: BTreeMap::new(),
        };
        rules.allow = self.allow(root, &rules);
        rules.control = self.control(root, &rules);
        rules.scopes = self.scopes(root, &rules);
        self.stop()?;
        Ok(rules)
    }

    /// `None` in the edited file, where the fields are not known.
    fn stamp(&mut self, root: &Table<'t>) -> Option<Stamp> {
        if self.file == File::Edited {
            return None;
        }
        let id = self.parsed(root, "id", |s| {
            CopyId::try_from(s.to_owned()).map_err(|_| "must be 32 hex digits".to_owned())
        });
        let value = self.required(root, "revision")?;
        let integer = value.get_ref().as_integer();
        let revision = integer
            .and_then(|i| i64::from_str_radix(i.as_str(), i.radix()).ok())
            .and_then(|n| u64::try_from(n).ok())
            .filter(|n| *n > 0);
        if revision.is_none() {
            let line = self.line(value);
            self.problem(line, "revision", "must be a whole number from 1");
        }
        Some(Stamp {
            id: id?.0,
            revision: revision?,
        })
    }

    fn uncompared(&mut self, root: &Table<'t>) -> bool {
        let value = root
            .get("uncompared")
            .filter(|_| self.file == File::Accepted);
        let Some(value) = value else { return false };
        value.get_ref().as_bool().unwrap_or_else(|| {
            let line = self.line(value);
            self.problem(line, "uncompared", "must be true or false");
            false
        })
    }

    fn listen(&mut self, root: &Table<'t>) -> Option<Listen> {
        let value = self.required(root, "listen")?;
        let line = self.line(value);
        let Some(fields) = value.get_ref().as_table() else {
            self.problem(line, "listen", "must be a table");
            return None;
        };
        let table = Table {
            path: "listen".to_owned(),
            line,
            fields,
        };
        self.only(&table, &["addresses", "port"]);
        Some(Listen {
            addresses: self.addresses(&table),
            port: self.port(&table),
        })
    }

    fn addresses(&mut self, table: &Table<'t>) -> Vec<Address> {
        values(self.list(table, "addresses", (1, MAX_ADDRESSES), |s| {
            Address::parse(s, cfg!(windows))
        }))
    }

    fn port(&mut self, table: &Table<'t>) -> u16 {
        self.integer(table, "port", (1024, u16::MAX), DEFAULT_PORT)
    }

    fn computers(
        &mut self,
        root: &Table<'t>,
        own_name: Option<&ComputerName>,
    ) -> BTreeMap<ComputerName, Computer> {
        let mut out = BTreeMap::new();
        let mut used: Vec<Fingerprint> = Vec::new();
        let mut registrations: Vec<Registration> = Vec::new();
        for (name, table) in self.named(root, "computers", MAX_COMPUTERS) {
            self.only_with_registration(
                &table,
                &["addresses", "allow_from", "port", "fingerprints", "limits"],
            );
            let name = match computer_name(name) {
                Ok(name) if Some(&name) == own_name => {
                    let rule = "has the name of this computer";
                    self.problem(table.line, &table.path, rule);
                    None
                }
                Ok(name) => Some(name),
                Err(rule) => {
                    self.problem(
                        table.line,
                        &table.path,
                        format!("has a wrong name: it {rule}"),
                    );
                    None
                }
            };
            let fingerprints = self.list(
                &table,
                "fingerprints",
                (1, MAX_FINGERPRINTS),
                Fingerprint::parse,
            );
            for (f, line) in &fingerprints {
                if used.contains(f) {
                    let field = table.field("fingerprints");
                    self.problem(*line, field, "has a fingerprint of another computer");
                }
                used.push(*f);
            }
            let registration = self.registration(&table);
            if let Some(r) = &registration {
                if r.is_session() || registrations.contains(r) {
                    let rule = "is not one of its own for a computer";
                    self.problem(table.line, table.field("registration"), rule);
                }
                registrations.push(r.clone());
            }
            // The overlap of two files can have more subnets than one file.
            let max_subnets = match self.file {
                File::Edited => MAX_ADDRESSES,
                File::Accepted => usize::MAX,
            };
            let computer = Computer {
                registration,
                addresses: self.addresses(&table),
                allow_from: values(self.list(
                    &table,
                    "allow_from",
                    (0, max_subnets),
                    Subnet::parse,
                )),
                port: self.port(&table),
                fingerprints: values(fingerprints),
                limits: self.limits(&table),
            };
            if let Some(name) = name {
                out.insert(name, computer);
            }
        }
        out
    }

    fn limits(&mut self, computer: &Table<'t>) -> Limits {
        let default = Limits::default();
        let Some(value) = computer.get("limits") else {
            return default;
        };
        let line = self.line(value);
        let path = computer.field("limits");
        let Some(fields) = value.get_ref().as_table() else {
            self.problem(line, path, "must be a table");
            return default;
        };
        let table = Table { path, line, fields };
        self.only(
            &table,
            &["expire_hours", "max_waiting", "messages_per_hour"],
        );
        Limits {
            expire_hours: self.integer(&table, "expire_hours", (1, 168), default.expire_hours),
            max_waiting: self.integer(&table, "max_waiting", (1, 1000), default.max_waiting),
            messages_per_hour: self.integer(
                &table,
                "messages_per_hour",
                (1, 600),
                default.messages_per_hour,
            ),
        }
    }

    fn sessions(
        &mut self,
        root: &Table<'t>,
        computers: &BTreeMap<ComputerName, Computer>,
    ) -> BTreeMap<String, Session> {
        let mut out: BTreeMap<String, Session> = BTreeMap::new();
        for (alias, table) in self.named(root, "sessions", MAX_SESSIONS) {
            self.only_with_registration(&table, &["computer", "remote_name"]);
            let computer = self.parsed(&table, "computer", |s| {
                computers
                    .keys()
                    .find(|c| c.as_str() == s)
                    .cloned()
                    .ok_or_else(|| "must be a name in computers".to_owned())
            });
            let remote_name = self.parsed(&table, "remote_name", |s| {
                if is_valid_name(s) {
                    Ok(s.to_owned())
                } else {
                    Err("must be a queue name".to_owned())
                }
            });
            let registration = self.registration(&table);
            let (Some((computer, _)), Some((remote_name, name_line))) = (computer, remote_name)
            else {
                continue;
            };
            if !computer.has_alias(alias) || alias == BRIDGE_NAME {
                let rule = format!("must be a queue name that starts with {computer}-");
                self.problem(table.line, &table.path, rule);
            }
            if out
                .values()
                .any(|s| s.computer == computer && s.remote_name == remote_name)
            {
                let rule = format!("is the same as for another session on {computer}");
                self.problem(name_line, table.field("remote_name"), rule);
            }
            if let Some(r) = &registration {
                let own = computers[&computer].registration.as_ref() == Some(&r.computer());
                let used = out.values().any(|s| s.registration.as_ref() == Some(r));
                if !r.is_session() || !own || used {
                    let rule = "is not one of its own for a session on this computer";
                    self.problem(table.line, table.field("registration"), rule);
                }
            }
            out.insert(
                alias.to_owned(),
                Session {
                    registration,
                    computer,
                    remote_name,
                    line: table.line,
                },
            );
        }
        out
    }

    fn allow(&mut self, root: &Table<'t>, rules: &Rules) -> Vec<Allow> {
        let mut out: Vec<Allow> = Vec::new();
        for table in self.listed(root, "allow") {
            self.only(&table, &["from", "to", "types"]);
            let name = |s: &str| known_name(rules, s);
            let from = self.parsed(&table, "from", name);
            let to = self.parsed(&table, "to", name);
            let types = values(self.list(&table, "types", (1, 3), |s| {
                MsgType::from_str(s, false).map_err(|_| "must be task, info or result".to_owned())
            }));
            let (Some((from, line)), Some((to, _))) = (from, to) else {
                continue;
            };
            let which = match (rules.is_alias(&from), rules.is_alias(&to)) {
                (true, true) => Some("both are"),
                (false, false) => Some("neither is"),
                _ => None,
            };
            if let Some(which) = which {
                let rule = format!(
                    "from {from} to {to}: exactly one of the two must be an alias in sessions, and {which}"
                );
                self.problem(line, "allow", rule);
            }
            if let Some(first) = out.iter().find(|r| r.from == from && r.to == to) {
                let rule = format!("from {from} to {to} is in line {} already", first.line);
                self.problem(line, "allow", rule);
            }
            out.push(Allow {
                from,
                to,
                types,
                line,
            });
        }
        out
    }

    fn control(&mut self, root: &Table<'t>, rules: &Rules) -> Vec<Control> {
        let mut out: Vec<Control> = Vec::new();
        for table in self.listed(root, "control") {
            self.only(&table, &["from", "command", "target"]);
            let from = self.parsed(&table, "from", |s| known_name(rules, s));
            let command = self.parsed(&table, "command", |s| {
                COMMANDS
                    .into_iter()
                    .find(|c| command_name(*c) == s)
                    .ok_or_else(|| "must be pause, resume, stop or wake".to_owned())
            });
            let target = self.string(&table, "target");
            let (Some((from, line)), Some((command, _)), Some((target, target_line))) =
                (from, command, target)
            else {
                continue;
            };
            let wrong = match (rules.is_alias(&from), command.for_session()) {
                (true, true) if known_name(rules, target).is_err() || rules.is_alias(target) => {
                    Some("a session on this computer, because from is an alias")
                }
                (true, false) if target != rules.name.as_str() => {
                    Some("the name of this computer, because from is an alias")
                }
                (false, true) if !rules.is_alias(target) => {
                    Some("an alias in sessions, because from is a session on this computer")
                }
                (false, false) if !rules.computers.keys().any(|c| c.as_str() == target) => {
                    Some("a name in computers, because from is a session on this computer")
                }
                _ => None,
            };
            let name = command_name(command);
            if let Some(what) = wrong {
                let rule = format!("must be {what} and the command is {name}");
                self.problem(target_line, "control.target", rule);
            }
            if let Some(first) = out
                .iter()
                .find(|r| r.from == from && r.command == command && r.target == target)
            {
                let rule = format!(
                    "from {from}, {name} {target} is in line {} already",
                    first.line
                );
                self.problem(line, "control", rule);
            }
            out.push(Control {
                from,
                command,
                target: target.to_owned(),
                line,
            });
        }
        out
    }

    fn scopes(&mut self, root: &Table<'t>, rules: &Rules) -> BTreeMap<String, String> {
        let mut out = BTreeMap::new();
        let Some(value) = root.get("scopes") else {
            return out;
        };
        let line = self.line(value);
        let Some(fields) = value.get_ref().as_table() else {
            self.problem(line, "scopes", "must be a table");
            return out;
        };
        let table = Table {
            path: "scopes".to_owned(),
            line,
            fields,
        };
        for key in fields.keys() {
            let session = key.get_ref().as_ref();
            if known_name(rules, session).is_err() || rules.is_alias(session) {
                let line = self.line(key);
                let rule = "must be the name of a session on this computer";
                self.problem(line, table.field(session), rule);
            }
            let note = self.parsed(&table, session, |s| {
                if (1..=MAX_SCOPE_CHARS).contains(&s.chars().count()) {
                    Ok(s.to_owned())
                } else {
                    Err(format!("must have 1 to {MAX_SCOPE_CHARS} characters"))
                }
            });
            if let Some((note, _)) = note {
                out.insert(session.to_owned(), note);
            }
        }
        out
    }
}

fn values<T>(list: Vec<(T, usize)>) -> Vec<T> {
    list.into_iter().map(|(v, _)| v).collect()
}

/// Whether an absolute path has the form of a local one. That is no proof:
/// a volume of another computer can be mounted under such a path, and the
/// owner must see to that (section 2.1). On Windows only a path with a drive
/// letter looks local: `\\host\share` has several other spellings. Elsewhere
/// it is a path that does not start with two slashes, which some systems use
/// for another computer.
pub fn looks_local(path: &Path) -> bool {
    #[cfg(windows)]
    {
        use std::path::{Component, Prefix};
        matches!(
            path.components().next(),
            Some(Component::Prefix(p))
                if matches!(p.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_))
        )
    }
    #[cfg(not(windows))]
    {
        !path.as_os_str().as_encoded_bytes().starts_with(b"//")
    }
}

pub fn computer_name(s: &str) -> Result<ComputerName, String> {
    ComputerName::try_from(s.to_owned()).map_err(|_| {
        "must be 1 to 15 lowercase letters and digits, and not a Windows device name".to_owned()
    })
}

/// A name that a rule can have: an alias, or a session on this computer.
fn known_name(rules: &Rules, s: &str) -> Result<String, String> {
    if rules.is_alias(s) || (is_valid_name(s) && s != BRIDGE_NAME) {
        Ok(s.to_owned())
    } else {
        Err("must be a queue name, and not cq-bridge".to_owned())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fixtures::{COPY, ROOT, as_accepted, edit, edited, example, pc};

    fn problems(text: &str, file: File) -> Vec<String> {
        let problems = parse(text.as_bytes(), file).expect_err(text);
        problems.iter().map(Problem::to_string).collect()
    }

    /// The only problem of the example for the PC after a change.
    fn one(old: &str, new: &str) -> String {
        let all = problems(&edit(&pc(), old, new), File::Edited);
        assert_eq!(all.len(), 1, "{all:?}");
        all.into_iter().next().unwrap()
    }

    #[test]
    fn the_examples_of_the_specification_are_valid() {
        let rules = edited(&pc());
        assert_eq!(rules.name.as_str(), "pc");
        assert_eq!(rules.queue_root.path, PathBuf::from(ROOT));
        assert_eq!(rules.listen.port, 47810);
        let mac = rules.computers.values().next().unwrap();
        assert_eq!(mac.addresses[0].to_string(), "192.168.1.20");
        assert_eq!((mac.port, mac.limits), (47810, Limits::default()));
        assert!(mac.allow_from.is_empty() && mac.registration.is_none());
        assert_eq!(rules.sessions["mac-builder"].remote_name, "builder");
        assert_eq!(rules.allow.len(), 2);
        assert_eq!(rules.allow[0].types, [MsgType::Task, MsgType::Result]);
        assert_eq!(rules.allow[0].line, 21);
        assert_eq!(rules.control.len(), 4);
        assert_eq!(rules.scopes.len(), 1);

        let rules = edited(&example("mac", ROOT));
        assert_eq!(rules.sessions["pc-queue-admin"].remote_name, "queue-admin");
    }

    #[test]
    fn every_optional_field_is_read() {
        let text = edit(&pc(), "[listen]\n", "[listen]\nport = 1024\n");
        let text = edit(
            &text,
            "[sessions.mac-admin]",
            "port = 65535\nallow_from = [\"192.168.1.0/28\", \"fd00::/64\"]\n\
             limits = { expire_hours = 168, max_waiting = 1, messages_per_hour = 600 }\n\
             [sessions.mac-admin]",
        );
        let rules = edited(&text);
        assert_eq!(rules.listen.port, 1024);
        let mac = rules.computers.values().next().unwrap();
        assert_eq!((mac.port, mac.allow_from.len()), (65535, 2));
        let limits = Limits {
            expire_hours: 168,
            max_waiting: 1,
            messages_per_hour: 600,
        };
        assert_eq!(mac.limits, limits);
    }

    #[test]
    fn an_unknown_field_is_an_error_in_every_table() {
        for (header, field) in [
            ("format = 1\n", "x"),
            ("[listen]\n", "listen.x"),
            ("[computers.mac]\n", "computers.mac.x"),
            ("[sessions.mac-admin]\n", "sessions.mac-admin.x"),
        ] {
            let e = one(header, &format!("{header}x = 1\n"));
            assert!(
                e.ends_with(&format!(": {field} is not a known field")),
                "{e}"
            );
        }
        let e = one("[sessions.mac-admin]", "limits.x = 1\n[sessions.mac-admin]");
        assert!(
            e.ends_with("computers.mac.limits.x is not a known field"),
            "{e}"
        );
        for table in ["allow", "control"] {
            let text = format!("{}\n[[{table}]]\nx = 1\n", pc());
            let all = problems(&text, File::Edited);
            let e = format!("{table}.x is not a known field");
            assert!(all.iter().any(|p| p.ends_with(&e)), "{all:?}");
        }
        // The edited file has no registrations: only the accepted copy.
        let e = one(
            "[computers.mac]\n",
            "[computers.mac]\nregistration = \"\"\n",
        );
        assert_eq!(e, "line 9: computers.mac.registration is not a known field");
    }

    #[test]
    fn a_wrong_value_names_the_line_the_field_and_the_rule() {
        let fp = "SHA256:6342-E78E-BCBC-30A5-F9F7-AB86-91BE-C794-3069-4973-7177-B54F-BF93-27D0-0349-DE2F";
        let whole = |range| format!("must be a whole number from {range}");
        let port = whole("1024 to 65535");
        let mac_field = |line: &str| format!("{line}\n[sessions.mac-admin]");
        for (old, new, expected) in [
            ("format = 1", "format = 2", "line 1: format must be 1".to_owned()),
            ("format = 1", "format = \"1\"", "line 1: format must be 1".to_owned()),
            ("format = 1\n", "", "line 1: format is missing".to_owned()),
            (
                "name = \"pc\"",
                "name = \"my-pc\"",
                "line 2: name must be 1 to 15 lowercase letters and digits, and not a Windows device name".to_owned(),
            ),
            ("name = \"pc\"", "name = 5", "line 2: name must be a string".to_owned()),
            (
                "name = \"pc\"",
                "name = \"mac\"",
                "line 8: computers.mac has the name of this computer".to_owned(),
            ),
            (
                &format!("queue_root = \"{ROOT}\""),
                "queue_root = \"cq-data\"",
                "line 3: queue_root must be an absolute path".to_owned(),
            ),
            (
                "[listen]\naddresses = [\"192.168.1.10\"]\n",
                "",
                "line 1: listen is missing".to_owned(),
            ),
            (
                "[\"192.168.1.10\"]",
                "[]",
                "line 6: listen.addresses must have 1 to 8 entries".to_owned(),
            ),
            (
                "[\"192.168.1.10\"]",
                "\"192.168.1.10\"",
                "line 6: listen.addresses must be a list of strings".to_owned(),
            ),
            (
                "[\"192.168.1.10\"]",
                "[\"8.8.8.8\"]",
                "line 6: listen.addresses has \"8.8.8.8\": only private, VPN and loopback addresses are accepted".to_owned(),
            ),
            (
                "[\"192.168.1.10\"]",
                "[\"192.168.1.10\",\n\"192.168.1.10\"]",
                "line 7: listen.addresses has \"192.168.1.10\" twice".to_owned(),
            ),
            ("[listen]\n", "[listen]\nport = 1023\n", format!("line 6: listen.port {port}")),
            ("[listen]\n", "[listen]\nport = 65536\n", format!("line 6: listen.port {port}")),
            ("[listen]\n", "[listen]\nport = -1\n", format!("line 6: listen.port {port}")),
            ("[listen]\n", "[listen]\nport = 47810.0\n", format!("line 6: listen.port {port}")),
            ("[listen]\n", "[listen]\nport = true\n", format!("line 6: listen.port {port}")),
            (
                "[sessions.mac-admin]",
                &mac_field("limits.expire_hours = 0"),
                format!("line 12: computers.mac.limits.expire_hours {}", whole("1 to 168")),
            ),
            (
                "[sessions.mac-admin]",
                &mac_field("limits.expire_hours = 169"),
                format!("line 12: computers.mac.limits.expire_hours {}", whole("1 to 168")),
            ),
            (
                "[sessions.mac-admin]",
                &mac_field("limits.max_waiting = 1001"),
                format!("line 12: computers.mac.limits.max_waiting {}", whole("1 to 1000")),
            ),
            (
                "[sessions.mac-admin]",
                &mac_field("limits.messages_per_hour = 601"),
                format!("line 12: computers.mac.limits.messages_per_hour {}", whole("1 to 600")),
            ),
            (
                "[sessions.mac-admin]",
                &mac_field("allow_from = [\"192.168.0.0/16\"]"),
                "line 12: computers.mac.allow_from has \"192.168.0.0/16\": must be /24 or smaller, up to /32".to_owned(),
            ),
            (
                &format!("fingerprints = [\"{fp}\"]\n"),
                "",
                "line 8: computers.mac.fingerprints is missing".to_owned(),
            ),
            (
                &format!("[\"{fp}\"]"),
                &format!("[\"{fp}\", \"{}\"]", fp.replace('-', "").to_lowercase().replace("sha", "SHA")),
                format!("line 10: computers.mac.fingerprints has \"{}\" twice", fp.replace('-', "").to_lowercase().replace("sha", "SHA")),
            ),
            (
                "remote_name = \"admin\"",
                "remote_name = \"Admin\"",
                "line 14: sessions.mac-admin.remote_name must be a queue name".to_owned(),
            ),
            (
                "remote_name = \"builder\"",
                "remote_name = \"admin\"",
                "line 18: sessions.mac-builder.remote_name is the same as for another session on mac".to_owned(),
            ),
            (
                "computer = \"mac\"\nremote_name = \"admin\"",
                "computer = \"pc\"\nremote_name = \"admin\"",
                "line 13: sessions.mac-admin.computer must be a name in computers".to_owned(),
            ),
            (
                "command = \"stop\"",
                "command = \"halt\"",
                "line 42: control.command must be pause, resume, stop or wake".to_owned(),
            ),
            (
                "queue-admin = \"AGENTS.md of the queue repo, section queue-admin\"",
                "queue-admin = \"\"",
                "line 51: scopes.queue-admin must have 1 to 200 characters".to_owned(),
            ),
            (
                "queue-admin = \"AGENTS.md of the queue repo, section queue-admin\"",
                "mac-admin = \"x\"",
                "line 51: scopes.mac-admin must be the name of a session on this computer".to_owned(),
            ),
        ] {
            assert_eq!(one(old, new), expected);
        }
    }

    #[test]
    fn a_file_that_is_no_toml_or_text_is_an_error() {
        // A key twice is an error of TOML.
        let e = one("name = \"pc\"\n", "name = \"pc\"\nname = \"pc\"\n");
        assert!(e.starts_with("line 3: not valid TOML: "), "{e}");
        let e = one("[scopes]", "[scopes");
        assert!(e.starts_with("line 50: not valid TOML: "), "{e}");
        assert_eq!(problems("", File::Edited), ["line 1: format is missing"]);

        let bytes = [pc().as_bytes(), b"\n# \xff\n"].concat();
        let e = parse(&bytes, File::Edited).unwrap_err();
        assert_eq!(e[0].to_string(), "line 53: must be UTF-8");

        let comment = |n: usize| format!("{}#{}", pc(), "x".repeat(n - pc().len() - 1));
        edited(&comment(MAX_BYTES));
        let e = problems(&comment(MAX_BYTES + 1), File::Edited);
        assert_eq!(e, ["must be at most 256 KiB"]);
    }

    #[test]
    fn all_problems_of_a_step_are_shown_in_the_order_of_the_lines() {
        let text = edit(&pc(), "name = \"pc\"", "name = \"PC\"");
        let text = edit(&text, "[\"192.168.1.20\"]", "[\"mac.local\"]");
        let text = edit(&text, "remote_name = \"admin\"", "remote_name = \"A\"");
        let all = problems(&text, File::Edited);
        assert_eq!(all.len(), 2, "{all:?}");
        assert!(all[0].starts_with("line 2: name"), "{all:?}");
        assert!(
            all[1].starts_with("line 9: computers.mac.addresses"),
            "{all:?}"
        );
    }

    #[test]
    fn an_alias_starts_with_its_computer_and_is_not_the_name_of_the_bridge() {
        for alias in ["admin", "mac", "mac2-admin", "mac-", "mac-Admin"] {
            let text = edit(
                &pc(),
                "[sessions.mac-builder]",
                &format!("[sessions.{alias}]"),
            );
            let all = problems(&text, File::Edited);
            let e = format!("line 16: sessions.{alias} must be a queue name that starts with mac-");
            // `mac-` is a valid name of a session, with an empty rest.
            if alias == "mac-" {
                assert!(!all.contains(&e), "{all:?}");
            } else {
                assert_eq!(all, [e]);
            }
        }
        let text = pc().replace("[computers.mac]", "[computers.cq]");
        let text = text.replace("computer = \"mac\"", "computer = \"cq\"");
        let text = text.replace("[sessions.mac-admin]", "[sessions.cq-bridge]");
        let text = text.replace("[sessions.mac-builder]", "[sessions.cq-builder]");
        assert_eq!(
            problems(&text, File::Edited),
            ["line 12: sessions.cq-bridge must be a queue name that starts with cq-"]
        );
    }

    #[test]
    fn a_fingerprint_belongs_to_one_computer() {
        let text = edit(
            &pc(),
            "[sessions.mac-admin]",
            "[computers.other]\naddresses = [\"192.168.1.30\"]\nfingerprints = [\"SHA256:6342E78EBCBC30A5F9F7AB8691BEC794306949737177B54FBF9327D00349DE2F\"]\n[sessions.mac-admin]",
        );
        assert_eq!(
            problems(&text, File::Edited),
            ["line 14: computers.other.fingerprints has a fingerprint of another computer"]
        );
    }

    #[test]
    fn a_message_rule_has_one_alias_and_is_there_once() {
        let rule = |from: &str, to: &str, types: &str| {
            let text = format!(
                "{}\n[[allow]]\nfrom = \"{from}\"\nto = \"{to}\"\ntypes = {types}\n",
                pc()
            );
            parse(text.as_bytes(), File::Edited).map_err(|p| {
                assert_eq!(p.len(), 1, "{p:?}");
                p[0].to_string()
            })
        };
        assert!(rule("mac-builder", "queue-admin", "[\"info\"]").is_ok());
        assert_eq!(
            rule("mac-builder", "mac-admin", "[\"info\"]").unwrap_err(),
            "line 54: allow from mac-builder to mac-admin: exactly one of the two must be an alias in sessions, and both are"
        );
        assert_eq!(
            rule("worker", "queue-admin", "[\"info\"]").unwrap_err(),
            "line 54: allow from worker to queue-admin: exactly one of the two must be an alias in sessions, and neither is"
        );
        assert_eq!(
            rule("mac-admin", "queue-admin", "[\"info\"]").unwrap_err(),
            "line 54: allow from mac-admin to queue-admin is in line 21 already"
        );
        assert_eq!(
            rule("mac-builder", "cq-bridge", "[\"info\"]").unwrap_err(),
            "line 55: allow.to must be a queue name, and not cq-bridge"
        );
        for (types, end) in [
            ("[]", "must have 1 to 3 entries"),
            ("[\"info\", \"info\"]", "has \"info\" twice"),
            ("[\"*\"]", "has \"*\": must be task, info or result"),
            ("[\"Task\"]", "has \"Task\": must be task, info or result"),
        ] {
            let e = rule("mac-builder", "queue-admin", types).unwrap_err();
            assert_eq!(e, format!("line 56: allow.types {end}"));
        }
    }

    #[test]
    fn a_control_rule_has_the_target_that_its_direction_needs() {
        let rule = |from: &str, command: &str, target: &str| {
            let text = format!(
                "{}\n[[control]]\nfrom = \"{from}\"\ncommand = \"{command}\"\ntarget = \"{target}\"\n",
                pc()
            );
            parse(text.as_bytes(), File::Edited).map_err(|p| {
                assert_eq!(p.len(), 1, "{p:?}");
                p[0].to_string()
            })
        };
        // Incoming, then outgoing.
        assert!(rule("mac-builder", "pause", "pc").is_ok());
        assert!(rule("mac-builder", "stop", "queue-admin").is_ok());
        assert!(rule("queue-admin", "pause", "mac").is_ok());
        assert!(rule("queue-admin", "stop", "mac-admin").is_ok());
        for (from, command, target, what) in [
            ("mac-builder", "pause", "mac", "the name of this computer"),
            (
                "mac-builder",
                "resume",
                "queue-admin",
                "the name of this computer",
            ),
            (
                "mac-builder",
                "stop",
                "mac-admin",
                "a session on this computer",
            ),
            (
                "mac-builder",
                "wake",
                "cq-bridge",
                "a session on this computer",
            ),
            ("queue-admin", "pause", "pc", "a name in computers"),
            ("queue-admin", "resume", "mac-admin", "a name in computers"),
            ("queue-admin", "stop", "mac", "an alias in sessions"),
            ("queue-admin", "wake", "worker", "an alias in sessions"),
        ] {
            let e = rule(from, command, target).unwrap_err();
            let start = format!("line 56: control.target must be {what}, because from is ");
            assert!(e.starts_with(&start), "{e}");
        }
        assert_eq!(
            rule("mac-admin", "pause", "pc").unwrap_err(),
            "line 54: control from mac-admin, pause pc is in line 31 already"
        );
    }

    #[test]
    fn the_number_of_entries_has_a_limit() {
        let list = |n: usize| {
            let all: Vec<String> = (1..=n).map(|i| format!("\"10.0.0.{i}\"")).collect();
            edit(
                &pc(),
                "[\"192.168.1.10\"]",
                &format!("[{}]", all.join(", ")),
            )
        };
        edited(&list(8));
        assert_eq!(problems(&list(9), File::Edited).len(), 1);

        let computers = |n: usize| {
            let more: String = (1..n)
                .map(|i| {
                    format!(
                        "[computers.c{i}]\naddresses = [\"10.0.0.{i}\"]\nfingerprints = [\"SHA256:{i:064x}\"]\n"
                    )
                })
                .collect();
            edit(
                &pc(),
                "[sessions.mac-admin]",
                &format!("{more}[sessions.mac-admin]"),
            )
        };
        edited(&computers(16));
        let e = problems(&computers(17), File::Edited);
        assert_eq!(e, ["line 8: computers must have at most 16 entries"]);

        let sessions = |n: usize| {
            let more: String = (2..n)
                .map(|i| {
                    format!("[sessions.mac-s{i}]\ncomputer = \"mac\"\nremote_name = \"s{i}\"\n")
                })
                .collect();
            edit(&pc(), "[scopes]", &format!("{more}[scopes]"))
        };
        edited(&sessions(64));
        assert_eq!(problems(&sessions(65), File::Edited).len(), 1);

        let rules = |n: usize| {
            let more: String = (2..n)
                .map(|i| {
                    format!("[[allow]]\nfrom = \"mac-admin\"\nto = \"s{i}\"\ntypes = [\"info\"]\n")
                })
                .collect();
            edit(&pc(), "[scopes]", &format!("{more}[scopes]"))
        };
        edited(&rules(256));
        let e = problems(&rules(257), File::Edited);
        assert!(
            e[0].ends_with("allow must have at most 256 tables"),
            "{e:?}"
        );
    }

    #[test]
    fn the_accepted_copy_needs_registrations_and_may_have_empty_lists() {
        let text = as_accepted(&pc());
        let rules = parse(text.as_bytes(), File::Accepted).unwrap();
        let mac = rules.computers.values().next().unwrap();
        let own = mac.registration.clone().unwrap();
        for s in rules.sessions.values() {
            assert_eq!(s.registration.as_ref().unwrap().computer(), own);
        }

        let mut empty = edit(&text, "[\"192.168.1.10\"]", "[]");
        empty = edit(&empty, "[\"192.168.1.20\"]", "[]");
        empty = empty.replacen("[\"task\", \"result\"]", "[]", 1);
        assert!(parse(empty.as_bytes(), File::Accepted).is_ok());
        assert!(parse(pc().as_bytes(), File::Accepted).is_err());

        let line = |start: &str| {
            let at = text.find(start).unwrap();
            text[at..].lines().nth(1).unwrap().to_owned()
        };
        let (computer, admin, builder) = (
            line("[computers.mac]"),
            line("[sessions.mac-admin]"),
            line("[sessions.mac-builder]"),
        );
        for (old, new) in [
            // Missing, no registration, one of a session, one of another
            // computer, one of another session.
            (&computer, String::new()),
            (&computer, "registration = \"1\"".to_owned()),
            (&computer, admin.clone()),
            (&computer, computer.replace('0', "1")),
            (&admin, String::new()),
            (&admin, computer.clone()),
            (&admin, builder.clone()),
        ] {
            let bad = edit(&text, &format!("{old}\n"), &format!("{new}\n"));
            let all = problems(&bad, File::Accepted);
            assert!(all.iter().all(|p| p.contains("registration ")), "{all:?}");
        }
    }

    #[test]
    fn only_the_accepted_copy_has_an_id_and_a_revision() {
        let text = as_accepted(&pc());
        let stamp = |text: &str| {
            let rules = parse(text.as_bytes(), File::Accepted).unwrap();
            rules.stamp.unwrap()
        };
        let first = stamp(&text);
        assert_eq!((first.id.as_str(), first.revision), (COPY, 1));
        assert!(edited(&pc()).stamp.is_none());
        let max = edit(
            &text,
            "revision = 1\n",
            &format!("revision = {}\n", i64::MAX),
        );
        assert_eq!(stamp(&max).revision, i64::MAX as u64);

        let id = format!("id = \"{COPY}\"\n");
        for (old, new, field) in [
            (&*id, "", "id"),
            (&*id, "id = 4\n", "id"),
            (&*id, "id = \"4d6e\"\n", "id"),
            ("revision = 1\n", "", "revision"),
            ("revision = 1\n", "revision = 0\n", "revision"),
            ("revision = 1\n", "revision = -1\n", "revision"),
            ("revision = 1\n", "revision = 1.0\n", "revision"),
            ("revision = 1\n", "revision = \"1\"\n", "revision"),
            (
                "revision = 1\n",
                "revision = 9223372036854775808\n",
                "revision",
            ),
            (
                "revision = 1\n",
                "revision = 1\nuncompared = 1\n",
                "uncompared",
            ),
        ] {
            let all = problems(&edit(&text, old, new), File::Accepted);
            assert_eq!(all.len(), 1, "{all:?}");
            assert!(all[0].contains(&format!("{field} ")), "{new}: {all:?}");
        }
        for more in [&*id, "revision = 1\n", "uncompared = true\n"] {
            let bad = edit(&pc(), "format = 1\n", &format!("format = 1\n{more}"));
            assert_eq!(problems(&bad, File::Edited).len(), 1);
        }
    }

    #[test]
    fn a_network_path_is_no_queue_root() {
        let root = |path: &str| {
            let text = pc().replace(&format!("\"{ROOT}\""), &format!("'{path}'"));
            parse(text.as_bytes(), File::Edited)
        };
        assert!(root(ROOT).is_ok());
        let mut refused = vec!["//host/share", "//host/share/cq-data", "//?/UNC/host/share"];
        if cfg!(windows) {
            assert!(root(r"\\?\C:\cq-data").is_ok());
            refused.extend([
                r"\\host\share\cq-data",
                r"\\?\UNC\host\share\cq-data",
                r"\\.\UNC\host\share\cq-data",
                r"\\?\GLOBALROOT\Device\Mup\host\share",
            ]);
        }
        for path in refused {
            let problems: Vec<String> = match root(path) {
                Ok(_) => Vec::new(),
                Err(problems) => problems.iter().map(Problem::to_string).collect(),
            };
            assert_eq!(
                problems,
                [format!("line 3: queue_root {NETWORK_PATH}")],
                "{path}"
            );
        }
    }
}
