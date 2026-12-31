//! Strict reading of a payload: one JSON object, with nothing before or after
//! it, that has only the fields of its frame type, each once. Every value is
//! a string or a whole number, so nothing is ever nested.

use std::fmt;

use serde::de::{DeserializeOwned, DeserializeSeed, Deserializer, Error, MapAccess, Visitor};
use serde_json::Value;

use super::{Broken, Kind, VALUE};

/// The fields of one payload. The reader of the frame takes each one out.
pub struct Fields {
    kind: Kind,
    found: Vec<(&'static str, Value)>,
}

impl Fields {
    pub fn read(kind: Kind, payload: &[u8]) -> Result<Self, Broken> {
        let text = std::str::from_utf8(payload)
            .map_err(|_| Broken::frame(kind, "the payload is not UTF-8"))?;
        // Space around the object counts as data too.
        if !(text.starts_with('{') && text.ends_with('}')) {
            return Err(Broken::frame(kind, "the payload is not one JSON object"));
        }
        let mut broken = Broken::frame(kind, "the payload is not one JSON object");
        let mut json = serde_json::Deserializer::from_str(text);
        let found = json
            .deserialize_map(Object {
                kind,
                broken: &mut broken,
            })
            .and_then(|found| json.end().map(|()| found))
            // The error can quote the payload, so only its kind is used:
            // `broken` for one from the visitors here, else the JSON is wrong.
            .map_err(|e| match e.is_data() {
                true => broken,
                false => Broken::frame(kind, "the payload is not valid JSON"),
            })?;
        Ok(Self { kind, found })
    }

    /// An error when the value is not a `T`.
    pub fn optional<T: DeserializeOwned>(
        &mut self,
        name: &'static str,
    ) -> Result<Option<T>, Broken> {
        let Some(at) = self.found.iter().position(|(n, _)| *n == name) else {
            return Ok(None);
        };
        serde_json::from_value(self.found.swap_remove(at).1)
            .map(Some)
            .map_err(|_| Broken::field(self.kind, name, VALUE))
    }

    pub fn required<T: DeserializeOwned>(&mut self, name: &'static str) -> Result<T, Broken> {
        self.optional(name)?
            .ok_or_else(|| Broken::field(self.kind, name, "is missing"))
    }
}

/// Reads the object. It stops at the first field that is unknown or there
/// twice, so it never keeps more than the fields of the type.
struct Object<'a> {
    kind: Kind,
    /// What is wrong, when the visitors here give an error.
    broken: &'a mut Broken,
}

impl<'de> Visitor<'de> for Object<'_> {
    type Value = Vec<(&'static str, Value)>;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("an object")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
        let mut found: Self::Value = Vec::new();
        while let Some(key) = map.next_key::<String>()? {
            let Some(name) = self.kind.fields().iter().find(|n| **n == key) else {
                *self.broken = Broken::frame(self.kind, "it has an unknown field");
                return Err(A::Error::custom("unknown"));
            };
            if found.iter().any(|(n, _)| n == name) {
                *self.broken = Broken::field(self.kind, name, "is there twice");
                return Err(A::Error::custom("twice"));
            }
            *self.broken = Broken::field(self.kind, name, VALUE);
            found.push((name, map.next_value_seed(Scalar)?));
        }
        Ok(found)
    }
}

/// A string, or a number that is written as a whole one and fits in 64 bits.
/// `null`, `true`, `1.0`, `1e0`, `-0`, a list and an object are errors.
struct Scalar;

impl<'de> DeserializeSeed<'de> for Scalar {
    type Value = Value;

    fn deserialize<D: Deserializer<'de>>(self, value: D) -> Result<Value, D::Error> {
        value.deserialize_any(self)
    }
}

impl Visitor<'_> for Scalar {
    type Value = Value;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a string or a whole number")
    }

    fn visit_str<E>(self, s: &str) -> Result<Value, E> {
        Ok(s.into())
    }

    fn visit_u64<E>(self, n: u64) -> Result<Value, E> {
        Ok(n.into())
    }

    fn visit_i64<E>(self, n: i64) -> Result<Value, E> {
        Ok(n.into())
    }
}
