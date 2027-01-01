//! The checked values that the files in `bridge/` are made of.

use std::fmt;

use jiff::Timestamp;
use serde::{Deserialize, Serialize};

use crate::error::{CqError, Result as CqResult};
use crate::names::is_valid_name;
use crate::timefmt::{parse_rfc3339_z, rfc3339};

fn is_hex(s: &str, len: usize) -> bool {
    s.len() == len
        && s.bytes()
            .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
}

/// 128 bits from `fill`, the random source of the system, as 32 lowercase hex
/// digits. Nothing keeps a list of used numbers, so without that source there
/// is no number.
fn random_hex(fill: impl Fn(&mut [u8]) -> Result<(), getrandom::Error>) -> CqResult<String> {
    let mut bytes = [0; 16];
    fill(&mut bytes)
        .map_err(|e| CqError::error(format!("the system gives no random numbers: {e}")))?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

/// The name of a remote computer: 1 to 15 lowercase letters and digits, and
/// not the name of a Windows device, which cannot be the name of a file
/// there. It has no hyphen, so an alias before its first hyphen is the
/// computer.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct ComputerName(String);

impl ComputerName {
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// `alias` can name a session on this computer.
    pub fn has_alias(&self, alias: &str) -> bool {
        is_valid_name(alias) && alias.split_once('-').is_some_and(|(c, _)| c == self.0)
    }
}

/// `con`, `nul`, `com1` and so on, on every system.
fn is_device(name: &str) -> bool {
    let numbered = |s: &str| matches!(s.as_bytes(), [b'1'..=b'9']);
    matches!(name, "con" | "nul" | "aux" | "prn")
        || ["com", "lpt"]
            .iter()
            .any(|d| name.strip_prefix(d).is_some_and(numbered))
}

impl TryFrom<String> for ComputerName {
    type Error = String;

    fn try_from(s: String) -> Result<Self, String> {
        if s.len() <= 15 && !s.contains('-') && is_valid_name(&s) && !is_device(&s) {
            Ok(Self(s))
        } else {
            Err(format!("{s:?} is not a valid computer name"))
        }
    }
}

impl From<ComputerName> for String {
    fn from(name: ComputerName) -> String {
        name.0
    }
}

impl fmt::Display for ComputerName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// The number of one message or control command between two computers: 128
/// random bits, made by the sending computer, as 32 lowercase hex digits.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct TransferId(String);

impl TransferId {
    pub fn new() -> CqResult<Self> {
        Ok(Self(random_hex(getrandom::fill)?))
    }

    pub fn as_str(&self) -> &str {
        &self.0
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

/// The number of one accepted copy of the rules, which tells it from that of
/// another settings folder: 128 random bits as 32 lowercase hex digits. It
/// stays when the content of the copy changes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct CopyId(String);

impl CopyId {
    pub fn new() -> CqResult<Self> {
        Ok(Self(random_hex(getrandom::fill)?))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for CopyId {
    type Error = String;

    fn try_from(s: String) -> Result<Self, String> {
        if is_hex(&s, 32) {
            Ok(Self(s))
        } else {
            Err(format!("{s:?} is not the ID of an accepted copy"))
        }
    }
}

impl From<CopyId> for String {
    fn from(id: CopyId) -> String {
        id.0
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
    pub fn new_computer() -> CqResult<Self> {
        Ok(Self(random_hex(getrandom::fill)?))
    }

    /// For a session on the computer of this registration.
    pub fn new_session(&self) -> CqResult<Self> {
        let own = random_hex(getrandom::fill)?;
        Ok(Self(format!("{}-{own}", self.computer().0)))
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
    fn random_numbers_come_from_the_system_or_not_at_all() {
        let ids: std::collections::HashSet<String> = (0..1000)
            .map(|_| random_hex(getrandom::fill).unwrap())
            .collect();
        assert_eq!(ids.len(), 1000);
        assert!(ids.iter().all(|id| is_hex(id, 32)));
        let e = random_hex(|_| Err(getrandom::Error::UNSUPPORTED)).unwrap_err();
        assert_eq!(e.code, crate::error::exit::ERROR);
    }

    #[test]
    fn computer_names_and_their_aliases() {
        for good in [
            "m",
            "mac",
            "pc2",
            "0123456789abcde",
            "con1",
            "com",
            "com0",
            "com10",
        ] {
            assert!(json::<ComputerName>(good).is_some(), "{good}");
        }
        for bad in [
            "",
            "Mac",
            "my-mac",
            "mac_1",
            "0123456789abcdef",
            "../x",
            "con",
            "nul",
            "aux",
            "prn",
            "com1",
            "com9",
            "lpt1",
            "lpt9",
        ] {
            assert_eq!(json::<ComputerName>(bad), None, "{bad}");
        }
        let mac: ComputerName = json("mac").unwrap();
        assert!(mac.has_alias("mac-queue-admin"));
        for other in [
            "mac",
            "mac2-admin",
            "my-mac",
            "-mac",
            "mac-Admin",
            "mac-../x",
        ] {
            assert!(!mac.has_alias(other), "{other}");
        }
    }

    #[test]
    fn transfer_ids_are_32_lowercase_hex_digits() {
        let id = TransferId::new().unwrap();
        assert_eq!(json(id.as_str()), Some(id.clone()));
        assert_ne!(id, TransferId::new().unwrap());
        for bad in ["", &HEX[1..], &HEX.to_uppercase(), &format!("{HEX}0")] {
            assert_eq!(json::<TransferId>(bad), None, "{bad}");
        }
        assert_eq!(json::<TransferId>("../../../../../../../../../../ab"), None);
        assert!(json::<Digest>(&HEX.repeat(2)).is_some());
        assert_eq!(json::<Digest>(HEX), None);
    }

    #[test]
    fn a_session_registration_starts_with_that_of_its_computer() {
        let computer = Registration::new_computer().unwrap();
        let session = computer.new_session().unwrap();
        assert!(!computer.is_session() && session.is_session());
        assert_eq!((computer.computer(), session.computer()), {
            (computer.clone(), computer.clone())
        });
        assert_ne!(session, computer.new_session().unwrap());
        assert_eq!(session.new_session().unwrap().computer(), computer);
        for r in [&computer, &session] {
            assert_eq!(json(r.as_str()).as_ref(), Some(r));
        }
        // Added again: another stay, so another registration.
        assert_ne!(computer, Registration::new_computer().unwrap());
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
