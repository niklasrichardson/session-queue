//! `cq-bridge computer list` and `session list`: what `bridge.toml` has, and
//! whether it is in force. They write nothing.

use cq::error::{CqError, Result, exit};
use serde::Serialize;

use crate::files::{Files, trouble};
use crate::force::{Prepared, prepared_settings};
use crate::rules::{Limits, Rules};

#[derive(Debug, Serialize)]
pub struct Computer {
    name: String,
    addresses: Vec<String>,
    port: u16,
    allow_from: Vec<String>,
    fingerprints: Vec<String>,
    expire_hours: u16,
    max_waiting: u16,
    messages_per_hour: u16,
    /// The computer itself. Parts of it can wait.
    in_force: bool,
    /// What waits for `accept`, one sentence each.
    waiting: Vec<String>,
}

#[derive(Debug, Serialize)]
pub struct Session {
    alias: String,
    computer: String,
    remote_name: String,
    in_force: bool,
}

fn edited(files: &Files) -> Result<&Rules> {
    files.edited.as_ref().map_err(|problems| {
        let (trouble, repair) = trouble(problems);
        let message = format!("{trouble}, so nothing is in force. {repair}");
        CqError::new(exit::INVALID, message)
    })
}

pub fn computers(files: &Files) -> Result<Vec<Computer>> {
    let rules = edited(files)?;
    let in_force = files.in_force.as_ref();
    let waits = prepared_settings(rules, in_force);
    let all = rules.computers.iter().map(|(name, c)| {
        let Limits {
            expire_hours,
            max_waiting,
            messages_per_hour,
        } = c.limits;
        let of_it = |p: &&Prepared| {
            matches!(p, Prepared::Computer(n) | Prepared::Address(n, _)
                | Prepared::Fingerprint(n, _) | Prepared::Other(n, _) if n == name)
        };
        Computer {
            name: name.to_string(),
            addresses: c.addresses.iter().map(ToString::to_string).collect(),
            port: c.port,
            allow_from: c.allow_from.iter().map(ToString::to_string).collect(),
            fingerprints: c.fingerprints.iter().map(ToString::to_string).collect(),
            expire_hours,
            max_waiting,
            messages_per_hour,
            in_force: in_force.is_some_and(|f| f.computers.contains_key(name)),
            waiting: waits
                .iter()
                .filter(of_it)
                .map(ToString::to_string)
                .collect(),
        }
    });
    Ok(all.collect())
}

pub fn sessions(files: &Files) -> Result<Vec<Session>> {
    let in_force = files.in_force.as_ref();
    let all = edited(files)?.sessions.iter().map(|(alias, s)| Session {
        alias: alias.clone(),
        computer: s.computer.to_string(),
        remote_name: s.remote_name.clone(),
        in_force: in_force.is_some_and(|f| f.is_alias(alias)),
    });
    Ok(all.collect())
}

fn state(in_force: bool) -> &'static str {
    if in_force {
        "in force"
    } else {
        "waits for accept"
    }
}

impl Computer {
    pub fn text(&self) -> String {
        let mut out = format!("{} ({})\n", self.name, state(self.in_force));
        let mut line = |what: &str, value: String| out.push_str(&format!("  {what}: {value}\n"));
        line("addresses", self.addresses.join(", "));
        line("port", self.port.to_string());
        if !self.allow_from.is_empty() {
            line("allow_from", self.allow_from.join(", "));
        }
        for f in &self.fingerprints {
            line("fingerprint", f.clone());
        }
        line(
            "limits",
            format!(
                "expire_hours {}, max_waiting {}, messages_per_hour {}",
                self.expire_hours, self.max_waiting, self.messages_per_hour
            ),
        );
        if self.in_force {
            for change in &self.waiting {
                line("waits for accept", change.clone());
            }
        }
        out
    }
}

impl Session {
    pub fn text(&self) -> String {
        format!(
            "{}, the session {:?} on {} ({})\n",
            self.alias,
            self.remote_name,
            self.computer,
            state(self.in_force)
        )
    }
}
