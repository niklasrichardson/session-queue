//! The alias list, `remotes.json`: which names stand for remote sessions, and
//! what may be sent to them. `cq-bridge` writes it from its rules. For `cq`
//! it is all there is to know about them. It is for routing and early errors,
//! not for trust: the bridge checks each message again.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::marker::PhantomData;
use std::path::Path;

use serde::de::{Error, MapAccess, Visitor};
use serde::{Deserialize, Deserializer, Serialize};

use super::values::{ComputerName, Registration};
use super::{Bridge, ReadError, Record, ensure, parse, read_bytes};
use crate::message::MsgType;
use crate::names::is_valid_name;

/// The formats of the files in `bridge/` that this version can use.
pub const FORMATS: [u64; 1] = [1];
/// This program in `written_by`.
pub const THIS_CQ: &str = concat!("cq ", env!("CARGO_PKG_VERSION"));

/// What `cq --version` prints after the name. The second line shows
/// `cq-bridge doctor` that this `cq` knows remote computers, which its version
/// alone does not say.
pub const LONG_VERSION: &str = concat!(env!("CARGO_PKG_VERSION"), "\nbridge format 1");

/// The formats in `text`, which `cq --version` has printed. None for a `cq`
/// that knows nothing of remote computers.
pub fn formats_of_version(text: &str) -> Vec<u64> {
    text.lines()
        .filter_map(|line| line.trim_end().strip_prefix("bridge format "))
        .flat_map(|formats| formats.split(", "))
        .filter_map(|format| format.parse().ok())
        .collect()
}
/// Reserved always: the sender of the bridge's own notices.
pub const BRIDGE_NAME: &str = "cq-bridge";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum State {
    /// In force.
    Active,
    /// Waits for the owner to accept it.
    Prepared,
    Removed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Computer {
    /// None while `Prepared`. The last one when `Removed`, if it was ever
    /// accepted. The same for an alias.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub registration: Option<Registration>,
    pub state: State,
    /// How long a task or info may wait, 1 to 168.
    pub expire_hours: u32,
    /// The most entries in the outbox, 1 to 1000.
    pub max_waiting: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Alias {
    pub computer: ComputerName,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub registration: Option<Registration>,
    /// The session's name on its own computer.
    pub remote_name: String,
    pub state: State,
}

/// What a local session may send to an alias.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MessageRule {
    pub from: String,
    pub to: String,
    pub types: Vec<MsgType>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, clap::ValueEnum)]
#[serde(rename_all = "lowercase")]
pub enum Command {
    /// Pause the queue of a computer.
    Pause,
    /// End the pause that this computer set there.
    Resume,
    /// Put a session to sleep.
    Stop,
    /// End the sleep that this computer set.
    Wake,
}

impl Command {
    /// The target is a session. Else it is a whole computer.
    pub fn for_session(self) -> bool {
        matches!(self, Command::Stop | Command::Wake)
    }
}

/// What a local session may ask a remote computer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ControlRule {
    pub from: String,
    pub command: Command,
    /// An alias, or the name of the computer.
    pub target: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AliasList {
    pub format: u64,
    pub written_by: String,
    /// Every alias in any state, and `cq-bridge`.
    pub reserved: Vec<String>,
    #[serde(deserialize_with = "no_repeats")]
    pub computers: BTreeMap<ComputerName, Computer>,
    #[serde(deserialize_with = "no_repeats")]
    pub aliases: BTreeMap<String, Alias>,
    /// Only what is in force, as for `outgoing_control`.
    pub outgoing: Vec<MessageRule>,
    pub outgoing_control: Vec<ControlRule>,
}

/// A map in which no key is twice. The usual one keeps the last value.
pub(super) fn no_repeats<'de, D, K, V>(from: D) -> Result<BTreeMap<K, V>, D::Error>
where
    D: Deserializer<'de>,
    K: Deserialize<'de> + Ord + fmt::Debug,
    V: Deserialize<'de>,
{
    struct Map<K, V>(PhantomData<(K, V)>);

    impl<'de, K, V> Visitor<'de> for Map<K, V>
    where
        K: Deserialize<'de> + Ord + fmt::Debug,
        V: Deserialize<'de>,
    {
        type Value = BTreeMap<K, V>;

        fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("an object")
        }

        fn visit_map<A: MapAccess<'de>>(self, mut from: A) -> Result<Self::Value, A::Error> {
            let mut map = BTreeMap::new();
            while let Some((key, value)) = from.next_entry::<K, V>()? {
                if map.contains_key(&key) {
                    return Err(Error::custom(format!("{key:?} is there twice")));
                }
                map.insert(key, value);
            }
            Ok(map)
        }
    }

    from.deserialize_map(Map(PhantomData))
}

/// `registration` can go with `state`. A removed one that was never accepted
/// has none.
fn fits(registration: Option<&Registration>, state: State) -> bool {
    match state {
        State::Active => registration.is_some(),
        State::Prepared => registration.is_none(),
        State::Removed => true,
    }
}

/// The part that every format has, so that any version can name the format
/// and the reserved names.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct FixedPart {
    pub format: u64,
    pub written_by: String,
    pub reserved: Vec<String>,
}

/// Why the alias list could not be used.
#[derive(Debug)]
pub enum AliasError {
    /// It has a format that is not in `FORMATS`.
    Format(FixedPart),
    /// `Missing` means that nothing was ever accepted.
    File(ReadError),
}

impl AliasList {
    pub fn read(bridge: &Bridge) -> Result<Self, AliasError> {
        let path = bridge.remotes();
        let bytes = read_bytes(&path).map_err(AliasError::File)?;
        let damaged = |e: String| AliasError::File(ReadError::Damaged(e));
        // The format first: the rest may look different in another one.
        let fixed: FixedPart =
            serde_json::from_slice(&bytes).map_err(|e| damaged(e.to_string()))?;
        if !FORMATS.contains(&fixed.format) {
            return Err(AliasError::Format(fixed));
        }
        parse(&bytes, &path).map_err(damaged)
    }

    /// Reserve `names` too. The rules for a local session with such a name go:
    /// no session here can use it.
    pub(super) fn reserve(&mut self, names: impl IntoIterator<Item = String>) {
        let mut reserved: BTreeSet<String> = self.reserved.drain(..).collect();
        reserved.extend(names);
        self.outgoing.retain(|r| !reserved.contains(&r.from));
        self.outgoing_control
            .retain(|r| !reserved.contains(&r.from));
        self.reserved.extend(reserved);
    }

    fn check_computer(&self, c: &Computer) -> Result<(), String> {
        ensure(
            fits(c.registration.as_ref(), c.state)
                && c.registration.as_ref().is_none_or(|r| !r.is_session()),
            "the registration does not fit",
        )?;
        ensure(
            (1..=168).contains(&c.expire_hours),
            "expire_hours is not 1 to 168",
        )?;
        ensure(
            (1..=1000).contains(&c.max_waiting),
            "max_waiting is not 1 to 1000",
        )
    }

    fn check_alias(&self, name: &str) -> Result<(), String> {
        let a = &self.aliases[name];
        ensure(
            a.computer.has_alias(name) && name != BRIDGE_NAME,
            "not a valid alias on its computer",
        )?;
        ensure(is_valid_name(&a.remote_name), "invalid remote_name")?;
        ensure(self.reserved.iter().any(|r| r == name), "is not reserved")?;
        ensure(
            fits(a.registration.as_ref(), a.state)
                && a.registration.as_ref().is_none_or(|r| r.is_session()),
            "the registration does not fit",
        )?;
        let Some(computer) = self.computers.get(&a.computer) else {
            return Err("its computer is not in the list".to_owned());
        };
        let on_it = a.registration.as_ref().map(|r| r.computer()) == computer.registration;
        ensure(
            a.state != State::Active || (computer.state == State::Active && on_it),
            "is active, but not its computer",
        )
    }

    fn is_active(&self, alias: &str) -> bool {
        self.aliases
            .get(alias)
            .is_some_and(|a| a.state == State::Active)
    }

    fn check_rules(&self) -> Result<(), String> {
        let local = |name: &str| is_valid_name(name) && !self.reserved.iter().any(|r| r == name);
        for rule in &self.outgoing {
            let types: BTreeSet<&str> = rule.types.iter().map(|t| t.as_str()).collect();
            ensure(
                local(&rule.from)
                    && self.is_active(&rule.to)
                    && !types.is_empty()
                    && types.len() == rule.types.len(),
                "a rule in outgoing is not valid",
            )?;
        }
        for rule in &self.outgoing_control {
            let target = if rule.command.for_session() {
                self.is_active(&rule.target)
            } else {
                self.computers
                    .iter()
                    .any(|(name, c)| name.as_str() == rule.target && c.state == State::Active)
            };
            ensure(
                local(&rule.from) && target,
                "a rule in outgoing_control is not valid",
            )?;
        }
        Ok(())
    }
}

impl Record for AliasList {
    const WHEN_FULL: &str = ". Move only remotes.json out of bridge/, never names.json: the next change by cq-bridge makes it again from names.json, without the removed sessions. If it is full again then, use a new queue root, or a version of cq and cq-bridge that reads more";

    fn check(&self, _path: &Path) -> Result<(), String> {
        ensure(
            FORMATS.contains(&self.format),
            "the format is not supported",
        )?;
        ensure(
            self.reserved.iter().all(|r| is_valid_name(r))
                && self.reserved.iter().any(|r| r == BRIDGE_NAME),
            "reserved has an invalid name, or not cq-bridge",
        )?;
        for (name, computer) in &self.computers {
            self.check_computer(computer)
                .map_err(|e| format!("computer \"{name}\": {e}"))?;
        }
        for name in self.aliases.keys() {
            self.check_alias(name)
                .map_err(|e| format!("alias {name:?}: {e}"))?;
        }
        // Each is that of one stay, also after it ended.
        let computers = self.computers.values().map(|c| &c.registration);
        let aliases = self.aliases.values().map(|a| &a.registration);
        let mut seen = BTreeSet::new();
        for registration in computers.chain(aliases).flatten() {
            ensure(seen.insert(registration), "a registration is there twice")?;
        }
        self.check_rules()
    }
}
