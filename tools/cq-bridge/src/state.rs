//! `bridge/state.json`: what the running bridge says about itself, for
//! `status` (`docs/BRIDGE.md`, section 15.2). It is for display only. A
//! reader ignores a field that it does not know, unlike in the other files
//! in `bridge/`, and trusts the file only while `bridge.lock` is held.

use std::collections::BTreeMap;
use std::io;

use cq::bridge::values::Time;
use cq::bridge::{Bridge, Folder};
use cq::fsutil;
use serde::{Deserialize, Serialize};

use crate::net::{self, Contacts, Status};

/// More than any bridge writes.
const MAX_BYTES: usize = 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct State {
    pub pid: u32,
    pub started: Time,
    pub version: String,
    pub updated: Time,
    /// The rules, by the last look at them.
    #[serde(flatten)]
    pub rules: Rules,
    pub replay: Option<Time>,
    pub listening: Vec<Listening>,
    pub computers: BTreeMap<String, Computer>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Rules {
    /// What is wrong with `bridge.toml`. `None` when it is valid.
    pub rules_problem: Option<String>,
    /// The same of the accepted copy. `None` also when there is none.
    pub accepted_problem: Option<String>,
    /// Why nothing is in force. `None` when something is.
    pub problem: Option<String>,
    /// How many prepared changes wait for `accept`.
    pub waiting: usize,
    /// A removal waits to be saved.
    pub removal_not_saved: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Listening {
    pub address: String,
    pub port: u16,
    /// The last error. `None` when it listens.
    pub problem: Option<String>,
}

/// The connections with one remote computer.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Computer {
    /// An open connection that the other side has dialled.
    pub incoming: bool,
    pub outgoing: bool,
    pub last_contact: Option<Time>,
    pub last_dial: Option<Dial>,
    /// What the last connection showed.
    pub last_login: Option<Login>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Dial {
    pub time: Time,
    pub address: Option<String>,
    /// `None` when there was a connection.
    pub problem: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Login {
    /// Of the `cq-bridge` on the other side.
    pub version: String,
    /// Seconds that its clock is ahead.
    pub clock_ahead: i64,
    pub group: String,
    pub alpn: String,
}

/// The listeners and the computers as they are written.
pub fn network(status: Status) -> (Vec<Listening>, BTreeMap<String, Computer>) {
    let listening = status.listening.into_iter().map(|l| Listening {
        address: l.address.to_string(),
        port: l.port,
        problem: l.state.err(),
    });
    let computers = status.computers.into_iter();
    let computers = computers.map(|(name, c)| (name.to_string(), computer(c)));
    (listening.collect(), computers.collect())
}

fn computer(contacts: Contacts) -> Computer {
    let Contacts {
        has_incoming,
        has_outgoing,
        last_contact,
        last_hello,
        last_dial,
    } = contacts;
    Computer {
        incoming: has_incoming,
        outgoing: has_outgoing,
        last_contact,
        last_dial: last_dial.map(|d| Dial {
            time: d.at,
            address: d.address.map(|a| a.to_string()),
            problem: d.failure.map(|f| f.to_string()),
        }),
        last_login: last_hello.map(|hello| {
            let net::Greeting {
                program,
                clock_ahead,
                group,
                alpn,
            } = hello;
            Login {
                version: program,
                clock_ahead,
                group,
                alpn,
            }
        }),
    }
}

impl State {
    /// Both say the same, at another time.
    pub fn is_as(&self, other: &Self) -> bool {
        let other = Self {
            updated: self.updated,
            ..other.clone()
        };
        *self == other
    }

    /// Replace the file. It need not survive a power cut, because nobody
    /// trusts it after one.
    pub fn write(&self, bridge: &Bridge) -> io::Result<()> {
        let mut bytes = serde_json::to_vec_pretty(self).expect("the state always serialises");
        bytes.push(b'\n');
        fsutil::write_atomic(&bridge.folder(Folder::Tmp), &bridge.state(), &bytes)
    }

    /// The error says what is wrong with the file.
    pub fn read(bridge: &Bridge) -> Result<Self, String> {
        let bytes = fsutil::read_regular(&bridge.state(), MAX_BYTES)
            .map_err(|e| format!("cannot be read: {e}"))?;
        serde_json::from_slice(&bytes).map_err(|e| format!("is damaged: {e}"))
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use cq::root::Root;
    use serde_json::json;

    use super::*;

    pub fn time(text: &str) -> Time {
        Time::try_from(text.to_owned()).unwrap()
    }

    /// A bridge with nothing wrong, connected to `mac`.
    pub fn example() -> State {
        let mac = Computer {
            incoming: true,
            outgoing: true,
            last_contact: Some(time("2026-12-31T10:00:00Z")),
            last_dial: Some(Dial {
                time: time("2026-12-31T09:00:00Z"),
                address: Some("192.168.1.20".to_owned()),
                problem: None,
            }),
            last_login: Some(Login {
                version: "0.1.0".to_owned(),
                clock_ahead: 1,
                group: "X25519MLKEM768".to_owned(),
                alpn: "cq-bridge/1".to_owned(),
            }),
        };
        State {
            pid: 4120,
            started: time("2026-12-31T08:00:11Z"),
            version: "0.1.0".to_owned(),
            updated: time("2026-12-31T10:00:10Z"),
            rules: Rules {
                waiting: 2,
                ..Rules::default()
            },
            replay: None,
            listening: vec![Listening {
                address: "192.168.1.10".to_owned(),
                port: 47810,
                problem: None,
            }],
            computers: BTreeMap::from([("mac".to_owned(), mac)]),
        }
    }

    #[test]
    fn a_reader_ignores_what_it_does_not_know() {
        let dir = tempfile::tempdir().unwrap();
        let bridge = Bridge::of(&Root::at(dir.path().to_owned()));
        bridge.make_durable(&[]).unwrap();
        assert!(State::read(&bridge).unwrap_err().starts_with("cannot be"));
        let state = example();
        state.write(&bridge).unwrap();
        assert_eq!(State::read(&bridge).unwrap(), state);

        let mut value = serde_json::to_value(&state).unwrap();
        value["new"] = json!({"a": 1});
        value["computers"]["mac"]["new"] = json!(null);
        // And a field that an older bridge does not write.
        value.as_object_mut().unwrap().remove("replay");
        std::fs::write(bridge.state(), value.to_string()).unwrap();
        assert_eq!(State::read(&bridge).unwrap(), state);

        std::fs::write(bridge.state(), "{").unwrap();
        let why = State::read(&bridge).unwrap_err();
        assert!(why.starts_with("is damaged: "), "{why}");
    }
}
