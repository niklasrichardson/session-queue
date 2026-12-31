//! What a command that changes something prints (`docs/BRIDGE.md`, section
//! 12.1).

use std::io::{self, IsTerminal};

use serde::{Serialize, Serializer};

use crate::JSON_SCHEMA;
use crate::values::Fingerprint;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Outcome {
    Applied,
    /// It waits for `accept`.
    Prepared,
    Unchanged,
}

#[derive(Debug, Serialize)]
pub struct Done {
    schema: u32,
    pub result: Outcome,
    /// What it did, one sentence each.
    pub changes: Vec<String>,
    /// All prepared changes, also the earlier ones.
    pub waiting: usize,
    /// About `bridge.toml`.
    pub file_changed: bool,
    pub notes: Vec<String>,
    /// Of the key that the command made or took into use.
    #[serde(serialize_with = "as_text")]
    pub fingerprint: Option<Fingerprint>,
    /// The change gives or takes something at once (section 12.1, "Effect").
    #[serde(skip)]
    pub in_force: bool,
    /// What a person or a session does after this, in order.
    pub next: Vec<String>,
}

impl Done {
    pub fn new(result: Outcome) -> Self {
        Self {
            schema: JSON_SCHEMA,
            result,
            changes: Vec::new(),
            waiting: 0,
            file_changed: false,
            notes: Vec::new(),
            fingerprint: None,
            in_force: false,
            next: Vec::new(),
        }
    }

    pub fn text(&self) -> String {
        let mut out = String::new();
        for change in &self.changes {
            out.push_str(&format!("{change}.\n"));
        }
        if let Some(f) = &self.fingerprint {
            out.push_str(&format!("Fingerprint:\n{}\n", shown(f)));
        }
        for note in &self.notes {
            out.push_str(&format!("Note: {note}.\n"));
        }
        out.push_str(match self.result {
            Outcome::Applied if self.in_force => "In force now.\n",
            Outcome::Applied => "",
            Outcome::Prepared => {
                "Prepared. Nothing changes until the owner runs cq-bridge accept in a terminal.\n"
            }
            Outcome::Unchanged => "Nothing changed.\n",
        });
        for step in &self.next {
            out.push_str(&format!("Next: {step}.\n"));
        }
        out
    }
}

fn as_text<S: Serializer>(f: &Option<Fingerprint>, s: S) -> Result<S::Ok, S::Error> {
    f.map(|f| f.to_string()).serialize(s)
}

/// A fingerprint for standard output: on two lines in a terminal, to compare
/// by eye, else on one (section 4.2).
pub fn shown(fingerprint: &Fingerprint) -> String {
    if io::stdout().is_terminal() {
        fingerprint.on_two_lines()
    } else {
        fingerprint.to_string()
    }
}
