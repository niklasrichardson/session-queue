//! The checked values that the files in `bridge/` are made of.

use std::fmt;

use jiff::Timestamp;
use serde::{Deserialize, Serialize};

use crate::fsutil;
use crate::timefmt::{parse_rfc3339_z, rfc3339};

fn is_hex(s: &str, len: usize) -> bool {
    s.len() == len
        && s.bytes()
            .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
}

/// The number of one message or control command between two computers: 128
/// random bits, made by the sending computer, as 32 lowercase hex digits.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct TransferId(String);

impl TransferId {
    pub fn new() -> Self {
        Self(fsutil::random_hex())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl Default for TransferId {
    fn default() -> Self {
        Self::new()
    }
}

impl TryFrom<String> for TransferId {
    type Error = String;

    fn try_from(s: String) -> Result<Self, String> {
        if is_hex(&s, 32) {
            Ok(Self(s))
        } else {
            Err(format!("{s:?} is not a transfer ID"))
        }
    }
}

impl From<TransferId> for String {
    fn from(id: TransferId) -> String {
        id.0
    }
}

impl fmt::Display for TransferId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// The ID of one stay of a remote computer or session in the accepted rules.
/// It never changes and is never used again. That of a computer is 32 random
/// hex digits. That of a session is its computer's, a hyphen and 32 random
/// digits of its own.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct Registration(String);

impl Registration {
    pub fn new_computer() -> Self {
        Self(fsutil::random_hex())
    }

    /// For a session on the computer of this registration.
    pub fn new_session(&self) -> Self {
        Self(format!("{}-{}", self.computer().0, fsutil::random_hex()))
    }

    /// That of the computer: this one, or the one that a session's starts
    /// with.
    pub fn computer(&self) -> Self {
        Self(self.0[..32].to_owned())
    }

    pub fn is_session(&self) -> bool {
        self.0.len() > 32
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for Registration {
    type Error = String;

    fn try_from(s: String) -> Result<Self, String> {
        let valid = match s.split_once('-') {
            None => is_hex(&s, 32),
            Some((computer, session)) => is_hex(computer, 32) && is_hex(session, 32),
        };
        if valid {
            Ok(Self(s))
        } else {
            Err(format!("{s:?} is not a registration"))
        }
    }
}

impl From<Registration> for String {
    fn from(r: Registration) -> String {
        r.0
    }
}

impl fmt::Display for Registration {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// The SHA-256 of a transfer's content, as 64 lowercase hex digits.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct Digest(String);

impl Digest {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for Digest {
    type Error = String;

    fn try_from(s: String) -> Result<Self, String> {
        if is_hex(&s, 64) {
            Ok(Self(s))
        } else {
            Err(format!("{s:?} is not a digest"))
        }
    }
}

impl From<Digest> for String {
    fn from(d: Digest) -> String {
        d.0
    }
}

/// A time in whole seconds, written in the one form
/// `2026-12-31T10:15:00Z`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct Time(Timestamp);

impl Time {
    pub fn get(self) -> Timestamp {
        self.0
    }
}

/// Drops the part of a second.
impl From<Timestamp> for Time {
    fn from(ts: Timestamp) -> Self {
        Self(parse_rfc3339_z(&rfc3339(ts)).expect("a formatted time parses"))
    }
}

impl TryFrom<String> for Time {
    type Error = String;

    fn try_from(s: String) -> Result<Self, String> {
        parse_rfc3339_z(&s)
            .filter(|ts| s.len() == 20 && rfc3339(*ts) == s)
            .map(Self)
            .ok_or_else(|| format!("{s:?} is not a time such as 2026-12-31T10:15:00Z"))
    }
}

impl From<Time> for String {
    fn from(t: Time) -> String {
        rfc3339(t.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const HEX: &str = "9f3a61c27d0e4b58a1c6f2093be47d15";

    fn json<T: serde::de::DeserializeOwned>(s: &str) -> Option<T> {
        serde_json::from_value(serde_json::Value::from(s)).ok()
    }

    #[test]
    fn transfer_ids_are_32_lowercase_hex_digits() {
        let id = TransferId::new();
        assert_eq!(json(id.as_str()), Some(id.clone()));
        assert_ne!(id, TransferId::new());
        for bad in ["", &HEX[1..], &HEX.to_uppercase(), &format!("{HEX}0")] {
            assert_eq!(json::<TransferId>(bad), None, "{bad}");
        }
        assert_eq!(json::<TransferId>("../../../../../../../../../../ab"), None);
        assert!(json::<Digest>(&HEX.repeat(2)).is_some());
        assert_eq!(json::<Digest>(HEX), None);
    }

    #[test]
    fn a_session_registration_starts_with_that_of_its_computer() {
        let computer = Registration::new_computer();
        let session = computer.new_session();
        assert!(!computer.is_session() && session.is_session());
        assert_eq!((computer.computer(), session.computer()), {
            (computer.clone(), computer.clone())
        });
        assert_ne!(session, computer.new_session());
        assert_eq!(session.new_session().computer(), computer);
        for r in [&computer, &session] {
            assert_eq!(json(r.as_str()).as_ref(), Some(r));
        }
        // Added again: another stay, so another registration.
        assert_ne!(computer, Registration::new_computer());
    }

    #[test]
    fn a_registration_in_another_form_is_refused() {
        for bad in [
            String::new(),
            HEX[1..].to_owned(),
            HEX.to_uppercase(),
            format!("{HEX}-"),
            format!("-{HEX}"),
            format!("{HEX}{HEX}"),
            format!("{HEX}-{}", &HEX[1..]),
            format!("{HEX}-{HEX}-{HEX}"),
            "../../../../../../../../../../ab".to_owned(),
        ] {
            assert_eq!(json::<Registration>(&bad), None, "{bad}");
        }
    }

    #[test]
    fn a_time_has_one_form() {
        let t: Time = json("2026-12-31T10:15:00Z").unwrap();
        assert_eq!(String::from(t), "2026-12-31T10:15:00Z");
        for bad in [
            "2026-12-31T10:15:00.5Z",
            "2026-12-31T10:15:00+00:00",
            "2026-12-31 10:15:00Z",
            "2026-12-31T10:15Z",
            "2026-12-31T10:15:60Z",
            "2026-02-30T10:15:00Z",
        ] {
            assert_eq!(json::<Time>(bad), None, "{bad}");
        }
        let now = Timestamp::now();
        let kept = Time::from(now).get();
        assert_eq!(kept.as_second(), now.as_second());
        assert_eq!(kept.subsec_nanosecond(), 0);
    }
}
