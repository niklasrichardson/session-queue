//! What is in force: the overlap of `bridge.toml` and the accepted copy
//! (`docs/BRIDGE.md`, section 2.5), and the prepared changes, which are
//! everything that the overlap leaves out.
//!
//! The structs are taken apart field by field, so a new field does not
//! compile until somebody decides here what its overlap is.

use std::collections::BTreeMap;
use std::fmt;

use cq::bridge::aliases::Command;
use cq::bridge::values::ComputerName;
use cq::message::MsgType;

use crate::rules::{Allow, Computer, Control, Limits, Listen, QueueRoot, Rules, Session};
use crate::values::{Address, Fingerprint, Subnet};

/// The rules that both files have. The lines are those of `bridge.toml`,
/// the registrations those of the accepted copy.
pub fn in_force(edited: &Rules, accepted: &Rules) -> Rules {
    let Rules {
        stamp,
        uncompared,
        name,
        queue_root,
        listen,
        computers,
        sessions,
        allow,
        control,
        // Notes that give no access.
        scopes: _,
    } = accepted;

    let computers: BTreeMap<_, _> = edited
        .computers
        .iter()
        .filter_map(|(name, e)| Some((name.clone(), computer(e, computers.get(name)?))))
        .collect();
    let sessions: BTreeMap<_, _> = edited
        .sessions
        .iter()
        .filter_map(|(alias, e)| {
            let Session {
                registration,
                computer,
                remote_name,
                line: _,
            } = sessions.get(alias)?;
            let same = *computer == e.computer && *remote_name == e.remote_name;
            (same && computers.contains_key(computer)).then(|| {
                let session = Session {
                    registration: registration.clone(),
                    ..e.clone()
                };
                (alias.clone(), session)
            })
        })
        .collect();

    // A rule goes with its alias. An outgoing `pause` or `resume` has none
    // and goes with its computer.
    let remains = |from: &str, to: &str| match [from, to].into_iter().find(|n| edited.is_alias(n)) {
        Some(alias) => sessions.contains_key(alias),
        None => computers.keys().any(|c| c.as_str() == to),
    };
    let allow = edited
        .allow
        .iter()
        .filter(|e| remains(&e.from, &e.to))
        .filter_map(|e| {
            let Allow {
                from: _,
                to: _,
                types,
                line: _,
            } = allow.iter().find(|a| a.from == e.from && a.to == e.to)?;
            let types = both(&e.types, types);
            (!types.is_empty()).then(|| Allow { types, ..e.clone() })
        })
        .collect();
    let control = edited
        .control
        .iter()
        .filter(|e| remains(&e.from, &e.target))
        .filter(|e| control.iter().any(|a| same_control(a, e)))
        .cloned()
        .collect();

    Rules {
        stamp: stamp.clone(),
        uncompared: *uncompared,
        name: name.clone(),
        queue_root: queue_root.clone(),
        listen: Listen {
            addresses: both(&edited.listen.addresses, &listen.addresses),
            port: listen.port,
        },
        computers,
        sessions,
        allow,
        control,
        scopes: edited.scopes.clone(),
    }
}

fn computer(edited: &Computer, accepted: &Computer) -> Computer {
    let Computer {
        registration,
        addresses,
        allow_from,
        port,
        fingerprints,
        limits,
    } = accepted;
    Computer {
        registration: registration.clone(),
        addresses: both(&edited.addresses, addresses),
        allow_from: common_subnets(&edited.allow_from, allow_from),
        port: *port,
        fingerprints: both(&edited.fingerprints, fingerprints),
        limits: lower(edited.limits, *limits),
    }
}

/// The values of `edited` that `accepted` has too.
fn both<T: Clone + PartialEq>(edited: &[T], accepted: &[T]) -> Vec<T> {
    edited
        .iter()
        .filter(|v| accepted.contains(v))
        .cloned()
        .collect()
}

/// What both lists cover. Two subnets overlap only when one contains the
/// other.
fn common_subnets(edited: &[Subnet], accepted: &[Subnet]) -> Vec<Subnet> {
    let mut out: Vec<Subnet> = Vec::new();
    for e in edited {
        for a in accepted {
            let smaller = if e.contains(a) {
                *a
            } else if a.contains(e) {
                *e
            } else {
                continue;
            };
            if !out.iter().any(|o| o.contains(&smaller)) {
                out.retain(|o| !smaller.contains(o));
                out.push(smaller);
            }
        }
    }
    out
}

fn lower(a: Limits, b: Limits) -> Limits {
    let Limits {
        expire_hours,
        max_waiting,
        messages_per_hour,
    } = a;
    Limits {
        expire_hours: expire_hours.min(b.expire_hours),
        max_waiting: max_waiting.min(b.max_waiting),
        messages_per_hour: messages_per_hour.min(b.messages_per_hour),
    }
}

/// The two say the same, on whatever line.
pub fn same_control(a: &Control, b: &Control) -> bool {
    let Control {
        from,
        command,
        target,
        line: _,
    } = a;
    *from == b.from && *command == b.command && *target == b.target
}

/// A prepared change of everything but the rules. `Display` has it in plain
/// words.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Prepared {
    /// Of this computer, in words.
    Own(String),
    Computer(ComputerName),
    Address(ComputerName, Address),
    Fingerprint(ComputerName, Fingerprint),
    /// Anything else of a computer, in words.
    Other(ComputerName, String),
    /// The alias, and the words.
    Session(String, String),
}

impl fmt::Display for Prepared {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Own(words) | Self::Other(_, words) | Self::Session(_, words) => {
                f.write_str(words)
            }
            Self::Computer(name) => write!(f, "new computer {name}"),
            Self::Address(name, a) => write!(f, "{name} has the address {a}"),
            Self::Fingerprint(name, print) => write!(f, "{name} has the fingerprint {print}"),
        }
    }
}

/// The prepared changes of everything but the rules: what `bridge.toml` has
/// and what is in force does not. `None` when nothing is in force.
pub fn prepared_settings(edited: &Rules, in_force: Option<&Rules>) -> Vec<Prepared> {
    let Rules {
        // `bridge.toml` has neither.
        stamp: _,
        uncompared: _,
        name,
        queue_root: QueueRoot { path, line: _ },
        listen: Listen { addresses, port },
        computers,
        sessions,
        // `not_in_force` and `control_in_force` tell which rules wait.
        allow: _,
        control: _,
        scopes: _,
    } = edited;
    let mut out = Vec::new();
    if in_force.is_none_or(|f| f.name != *name) {
        out.push(Prepared::Own(format!("this computer has the name {name}")));
    }
    if in_force.is_none_or(|f| f.queue_root.path != *path) {
        let words = format!("the queue root is {}", path.display());
        out.push(Prepared::Own(words));
    }
    for a in addresses {
        if in_force.is_none_or(|f| !f.listen.addresses.contains(a)) {
            out.push(Prepared::Own(format!("listens on {a}")));
        }
    }
    if in_force.is_none_or(|f| f.listen.port != *port) {
        out.push(Prepared::Own(format!("listens on port {port}")));
    }
    for (name, c) in computers {
        match in_force.and_then(|f| f.computers.get(name)) {
            None => out.push(Prepared::Computer(name.clone())),
            Some(f) => computer_changes(name, c, f, &mut out),
        }
    }
    for (alias, s) in sessions {
        if in_force.is_none_or(|f| !f.is_alias(alias)) {
            let words = format!(
                "new session {alias}, the session {:?} on {}",
                s.remote_name, s.computer
            );
            out.push(Prepared::Session(alias.clone(), words));
        }
    }
    out
}

fn computer_changes(
    name: &ComputerName,
    edited: &Computer,
    in_force: &Computer,
    out: &mut Vec<Prepared>,
) {
    let Computer {
        registration: _,
        addresses,
        allow_from,
        port,
        fingerprints,
        limits:
            Limits {
                expire_hours,
                max_waiting,
                messages_per_hour,
            },
    } = edited;
    for a in addresses {
        if !in_force.addresses.contains(a) {
            out.push(Prepared::Address(name.clone(), a.clone()));
        }
    }
    for n in allow_from {
        if !in_force.allow_from.iter().any(|f| f.contains(n)) {
            let words = format!("{name} may connect from {n}");
            out.push(Prepared::Other(name.clone(), words));
        }
    }
    if in_force.port != *port {
        let words = format!("{name} has the port {port}");
        out.push(Prepared::Other(name.clone(), words));
    }
    for f in fingerprints {
        if !in_force.fingerprints.contains(f) {
            out.push(Prepared::Fingerprint(name.clone(), *f));
        }
    }
    let f = in_force.limits;
    for (limit, edited, in_force) in [
        ("expire_hours", expire_hours, f.expire_hours),
        ("max_waiting", max_waiting, f.max_waiting),
        ("messages_per_hour", messages_per_hour, f.messages_per_hour),
    ] {
        if in_force != *edited {
            let words = format!("{name} has the limit {limit} = {edited}");
            out.push(Prepared::Other(name.clone(), words));
        }
    }
}

/// Everything that `after` has and `before` does not, in plain words.
pub fn added(before: &Rules, after: &Rules) -> Vec<String> {
    let settings = prepared_settings(after, Some(before)).into_iter();
    let mut out: Vec<String> = settings.map(|p| p.to_string()).collect();
    for rule in &after.allow {
        let types = not_in_force(rule, Some(before));
        if !types.is_empty() {
            out.push(allow_in_words(rule, &types));
        }
    }
    let control = after.control.iter();
    out.extend(
        control
            .filter(|r| !control_in_force(r, Some(before)))
            .map(control_in_words),
    );
    out
}

/// Everything that `before` allows and `after` does not, in plain words. What
/// goes with a computer or a session is in it too, so that the owner sees it.
/// The name, the queue root and the ports are settings, which are never taken
/// away.
pub fn taken_away(before: &Rules, after: &Rules) -> Vec<String> {
    let Rules {
        stamp: _,
        uncompared: _,
        name: _,
        queue_root: _,
        listen: Listen { addresses, port: _ },
        computers,
        sessions,
        allow,
        control,
        scopes: _,
    } = before;
    let mut out = Vec::new();
    for a in addresses {
        if !after.listen.addresses.contains(a) {
            out.push(format!("this computer does not listen on {a} any more"));
        }
    }
    for (name, c) in computers {
        match after.computers.get(name) {
            None => out.push(format!("the computer {name} is removed")),
            Some(now) => taken_from(name, c, now, &mut out),
        }
    }
    for (alias, s) in sessions {
        let stays = |now: &Session| now.computer == s.computer && now.remote_name == s.remote_name;
        if !after.sessions.get(alias).is_some_and(stays) {
            out.push(format!(
                "the session {alias} ({:?} on {}) is removed",
                s.remote_name, s.computer
            ));
        }
    }
    let no_more = |words: String| words.replacen(" may ", " may no longer ", 1);
    for rule in allow {
        let types = not_in_force(rule, Some(after));
        if !types.is_empty() {
            out.push(no_more(allow_in_words(rule, &types)));
        }
    }
    let control = control.iter().filter(|r| !control_in_force(r, Some(after)));
    out.extend(control.map(|r| no_more(control_in_words(r))));
    out
}

fn taken_from(name: &ComputerName, before: &Computer, after: &Computer, out: &mut Vec<String>) {
    let Computer {
        registration: _,
        addresses,
        allow_from,
        port: _,
        fingerprints,
        limits,
    } = before;
    for a in addresses {
        if !after.addresses.contains(a) {
            out.push(format!("{name} does not have the address {a} any more"));
        }
    }
    for n in allow_from {
        if after.allow_from.iter().any(|now| now.contains(n)) {
            continue;
        }
        let parts = after.allow_from.iter().filter(|now| n.contains(now));
        let parts: Vec<String> = parts.map(Subnet::to_string).collect();
        let only = if parts.is_empty() {
            String::new()
        } else {
            format!(", but for {}", parts.join(" and "))
        };
        out.push(format!("{name} may no longer connect from {n}{only}"));
    }
    for f in fingerprints {
        if !after.fingerprints.contains(f) {
            out.push(format!("{name} does not have the fingerprint {f} any more"));
        }
    }
    let Limits {
        expire_hours,
        max_waiting,
        messages_per_hour,
    } = *limits;
    let now = after.limits;
    for (limit, before, now) in [
        ("expire_hours", expire_hours, now.expire_hours),
        ("max_waiting", max_waiting, now.max_waiting),
        (
            "messages_per_hour",
            messages_per_hour,
            now.messages_per_hour,
        ),
    ] {
        if now < before {
            out.push(format!("{name} has the limit {limit} = {now}"));
        }
    }
}

/// The types of a rule of `bridge.toml` that wait for `accept`.
pub fn not_in_force(rule: &Allow, in_force: Option<&Rules>) -> Vec<MsgType> {
    let found = in_force.and_then(|f| {
        f.allow
            .iter()
            .find(|r| r.from == rule.from && r.to == rule.to)
    });
    rule.types
        .iter()
        .filter(|t| found.is_none_or(|r| !r.types.contains(t)))
        .copied()
        .collect()
}

pub fn control_in_force(rule: &Control, in_force: Option<&Rules>) -> bool {
    in_force.is_some_and(|f| f.control.iter().any(|r| same_control(r, rule)))
}

pub fn allow_in_words(rule: &Allow, types: &[MsgType]) -> String {
    let words: Vec<&str> = types
        .iter()
        .map(|t| match t {
            MsgType::Task => "tasks",
            MsgType::Result => "results",
            MsgType::Info => "info messages",
        })
        .collect();
    let words = match words.as_slice() {
        [first @ .., last] if !first.is_empty() => format!("{} and {last}", first.join(", ")),
        _ => words.concat(),
    };
    format!("{} may send {words} to {}", rule.from, rule.to)
}

pub fn control_in_words(rule: &Control) -> String {
    let Control {
        from,
        command,
        target,
        line: _,
    } = rule;
    match command {
        Command::Pause => format!("{from} may pause the queue of {target}"),
        Command::Resume => format!("{from} may resume the queue of {target}"),
        Command::Stop => format!("{from} may put {target} to sleep"),
        Command::Wake => format!("{from} may wake {target}"),
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::fixtures::{ROOT, accepted, edit, edited, pc};

    /// Without what does not count for access: lines and registrations.
    pub(crate) fn plain(rules: Rules) -> Rules {
        let mut rules = rules.without_lines();
        rules.stamp = None;
        rules
            .computers
            .values_mut()
            .for_each(|c| c.registration = None);
        for s in rules.sessions.values_mut() {
            s.registration = None;
        }
        rules
    }

    /// What is in force, and every prepared change.
    fn overlap(edited_text: &str, accepted_text: &str) -> (Rules, Vec<String>) {
        let edited = edited(edited_text);
        let rules = in_force(&edited, &accepted(accepted_text));
        let waits = added(&rules, &edited);
        (rules, waits)
    }

    fn mac_with(lines: &str) -> String {
        edit(
            &pc(),
            "[sessions.mac-admin]",
            &format!("{lines}\n[sessions.mac-admin]"),
        )
    }

    const FP: &str =
        "SHA256:6342-E78E-BCBC-30A5-F9F7-AB86-91BE-C794-3069-4973-7177-B54F-BF93-27D0-0349-DE2F";
    const FP2: &str =
        "SHA256:0333-A932-52A5-DAC8-20A4-B8F3-D13B-E337-E9DE-4891-636F-E00C-570F-2316-CFE9-AA34";

    /// The rows of the table in section 2.5 in which a change can narrow or
    /// widen: a file, the same file with more access, and the change that
    /// waits when the second one is not accepted.
    pub(crate) fn rows() -> Vec<(String, String, String)> {
        let row = |a: String, b: String, waits: &str| (a, b, waits.to_owned());
        let listen = |list: &str| edit(&pc(), "[\"192.168.1.10\"]", list);
        let addresses = |list: &str| edit(&pc(), "[\"192.168.1.20\"]", list);
        let prints = |list: String| edit(&pc(), &format!("[\"{FP}\"]"), &list);
        let first_types = |list: &str| pc().replacen("[\"task\", \"result\"]", list, 1);
        let add = |tables: &str| edit(&pc(), "[scopes]", &format!("{tables}\n[scopes]"));
        vec![
            row(
                listen("[\"192.168.1.10\"]"),
                listen("[\"10.0.0.5\", \"192.168.1.10\"]"),
                "listens on 10.0.0.5",
            ),
            row(
                pc(),
                add(&format!(
                    "[computers.nas]\naddresses = [\"192.168.1.30\"]\nfingerprints = [\"{FP2}\"]"
                )),
                "new computer nas",
            ),
            row(
                addresses("[\"192.168.1.20\"]"),
                addresses("[\"192.168.1.20\", \"192.168.1.21\"]"),
                "mac has the address 192.168.1.21",
            ),
            row(
                pc(),
                mac_with("allow_from = [\"192.168.1.0/28\"]"),
                "mac may connect from 192.168.1.0/28",
            ),
            // Larger, and one more.
            row(
                mac_with("allow_from = [\"192.168.1.64/28\"]"),
                mac_with("allow_from = [\"192.168.1.0/24\"]"),
                "mac may connect from 192.168.1.0/24",
            ),
            row(
                mac_with("allow_from = [\"fd00::/64\"]"),
                mac_with("allow_from = [\"fd00::/64\", \"fd01::/64\"]"),
                "mac may connect from fd01::/64",
            ),
            row(
                prints(format!("[\"{FP}\"]")),
                prints(format!("[\"{FP}\", \"{FP2}\"]")),
                &format!("mac has the fingerprint {FP2}"),
            ),
            // Below, above and against the default, which is 24.
            row(
                mac_with("limits.expire_hours = 1"),
                mac_with("limits.expire_hours = 2"),
                "mac has the limit expire_hours = 2",
            ),
            row(
                mac_with("limits.expire_hours = 23"),
                pc(),
                "mac has the limit expire_hours = 24",
            ),
            row(
                pc(),
                mac_with("limits.expire_hours = 25"),
                "mac has the limit expire_hours = 25",
            ),
            row(
                pc(),
                mac_with("limits.max_waiting = 201"),
                "mac has the limit max_waiting = 201",
            ),
            row(
                pc(),
                mac_with("limits.messages_per_hour = 121"),
                "mac has the limit messages_per_hour = 121",
            ),
            row(
                pc(),
                add("[sessions.mac-new]\ncomputer = \"mac\"\nremote_name = \"new\""),
                "new session mac-new, the session \"new\" on mac",
            ),
            row(
                first_types("[\"result\"]"),
                first_types("[\"task\", \"result\"]"),
                "mac-admin may send tasks to queue-admin",
            ),
            row(
                pc(),
                add(
                    "[[allow]]\nfrom = \"mac-builder\"\nto = \"worker\"\ntypes = [\"info\", \"task\", \"result\"]",
                ),
                "mac-builder may send info messages, tasks and results to worker",
            ),
            row(
                pc(),
                add("[[control]]\nfrom = \"mac-builder\"\ncommand = \"stop\"\ntarget = \"worker\""),
                "mac-builder may put worker to sleep",
            ),
            row(
                pc(),
                add("[[control]]\nfrom = \"queue-admin\"\ncommand = \"pause\"\ntarget = \"mac\""),
                "queue-admin may pause the queue of mac",
            ),
        ]
    }

    #[test]
    fn every_addition_waits() {
        for (narrow, wide, change) in rows() {
            let (rules, waits) = overlap(&wide, &narrow);
            assert_eq!(plain(rules), plain(edited(&narrow)), "{change}");
            assert_eq!(waits, [change]);
        }
    }

    #[test]
    fn every_removal_is_in_force_at_once() {
        for (narrow, wide, change) in rows() {
            let (rules, waits) = overlap(&narrow, &wide);
            assert_eq!(plain(rules), plain(edited(&narrow)), "{change}");
            assert_eq!(waits, Vec::<String>::new(), "{change}");
        }
    }

    #[test]
    fn a_removal_works_at_once_in_an_edit_that_also_adds() {
        let types = |list: &str| pc().replacen("[\"task\", \"result\"]", list, 1);
        let new = "queue-admin may wake mac-admin";
        for (accepted, edited_text, left, change) in [
            (
                edit(&pc(), "[\"192.168.1.10\"]", "[\"10.0.0.1\", \"10.0.0.2\"]"),
                edit(&pc(), "[\"192.168.1.10\"]", "[\"10.0.0.2\", \"10.0.0.3\"]"),
                edit(&pc(), "[\"192.168.1.10\"]", "[\"10.0.0.2\"]"),
                "listens on 10.0.0.3",
            ),
            (
                edit(&pc(), "[\"192.168.1.20\"]", "[\"10.0.0.1\", \"10.0.0.2\"]"),
                edit(&pc(), "[\"192.168.1.20\"]", "[\"10.0.0.2\", \"10.0.0.3\"]"),
                edit(&pc(), "[\"192.168.1.20\"]", "[\"10.0.0.2\"]"),
                "mac has the address 10.0.0.3",
            ),
            (
                mac_with("allow_from = [\"10.0.0.0/24\", \"10.0.1.0/24\"]"),
                mac_with("allow_from = [\"10.0.0.0/28\", \"10.0.2.0/24\"]"),
                mac_with("allow_from = [\"10.0.0.0/28\"]"),
                "mac may connect from 10.0.2.0/24",
            ),
            (
                mac_with("limits = { expire_hours = 5, max_waiting = 5 }"),
                mac_with("limits = { expire_hours = 6, max_waiting = 4 }"),
                mac_with("limits = { expire_hours = 5, max_waiting = 4 }"),
                "mac has the limit expire_hours = 6",
            ),
            (
                types("[\"task\", \"result\"]"),
                types("[\"info\", \"result\"]"),
                types("[\"result\"]"),
                "mac-admin may send info messages to queue-admin",
            ),
            (
                pc(),
                edit(
                    &pc(),
                    "command = \"wake\"\ntarget = \"mac-builder\"",
                    "command = \"wake\"\ntarget = \"mac-admin\"",
                ),
                edit(
                    &pc(),
                    "[[control]]\nfrom = \"queue-admin\"\ncommand = \"wake\"\ntarget = \"mac-builder\"\n",
                    "",
                ),
                new,
            ),
        ] {
            let (rules, waits) = overlap(&edited_text, &accepted);
            assert_eq!(plain(rules), plain(edited(&left)), "{change}");
            assert_eq!(waits, [change]);
        }
    }

    #[test]
    fn no_fingerprint_or_address_in_both_files_leaves_none() {
        let text = edit(&pc(), FP, FP2);
        let text = edit(&text, "192.168.1.20", "192.168.1.21");
        let (rules, waits) = overlap(&text, &pc());
        let mac = rules.computers.values().next().unwrap();
        assert!(mac.fingerprints.is_empty() && mac.addresses.is_empty());
        assert_eq!(waits.len(), 2, "{waits:?}");
    }

    #[test]
    fn a_setting_keeps_its_accepted_value_whichever_way_it_changes() {
        let other_root = format!("{ROOT}-2");
        for (a, b, change_to_b) in [
            (
                pc(),
                edit(&pc(), "[listen]\n", "[listen]\nport = 2000\n"),
                "listens on port 2000".to_owned(),
            ),
            (
                pc(),
                mac_with("port = 2000"),
                "mac has the port 2000".to_owned(),
            ),
            (
                pc(),
                edit(&pc(), &format!("\"{ROOT}\""), &format!("\"{other_root}\"")),
                format!("the queue root is {other_root}"),
            ),
        ] {
            let (rules, waits) = overlap(&b, &a);
            assert_eq!(plain(rules), plain(edited(&a)));
            assert_eq!(waits, [change_to_b]);
            let (rules, waits) = overlap(&a, &b);
            assert_eq!(plain(rules), plain(edited(&b)));
            assert_eq!(waits.len(), 1);
        }
    }

    #[test]
    fn a_new_name_waits_and_takes_the_rules_for_the_old_one_with_it() {
        let renamed = pc().replace("\"pc\"", "\"desk\"");
        let (rules, waits) = overlap(&renamed, &pc());
        assert_eq!(rules.name.as_str(), "pc");
        assert_eq!(rules.control.len(), 2);
        assert_eq!(
            waits,
            [
                "this computer has the name desk",
                "mac-admin may pause the queue of desk",
                "mac-admin may resume the queue of desk",
            ]
        );
    }

    #[test]
    fn a_new_remote_name_counts_as_another_session_and_takes_its_rules() {
        let text = edit(&pc(), "remote_name = \"admin\"", "remote_name = \"root\"");
        let (rules, waits) = overlap(&text, &pc());
        assert_eq!(rules.sessions.keys().collect::<Vec<_>>(), ["mac-builder"]);
        assert!(rules.allow.is_empty());
        assert!(rules.control.iter().all(|r| r.from == "queue-admin"));
        assert_eq!(rules.control.len(), 2);
        // The session, two message rules and two control rules.
        assert_eq!(waits.len(), 5, "{waits:?}");
        assert_eq!(
            waits[0],
            "new session mac-admin, the session \"root\" on mac"
        );
    }

    #[test]
    fn a_computer_takes_its_sessions_and_all_their_rules_with_it() {
        let text = edit(
            &pc(),
            "[scopes]",
            "[[control]]\nfrom = \"queue-admin\"\ncommand = \"pause\"\ntarget = \"mac\"\n[scopes]",
        );
        // The accepted copy knows another computer only.
        let other = text.replace("mac", "nas");
        let (rules, waits) = overlap(&text, &other);
        assert!(rules.computers.is_empty() && rules.sessions.is_empty());
        assert!(rules.allow.is_empty() && rules.control.is_empty());
        assert_eq!(waits.len(), 1 + 2 + 2 + 5, "{waits:?}");
    }

    /// The session `mac` on this computer has the name of a computer that is
    /// in force. That must not keep a rule whose alias is not.
    #[test]
    fn a_local_session_with_the_name_of_a_computer_does_not_keep_a_rule() {
        let text = edit(
            &pc(),
            "target = \"pc\"\n\n[[control]]\nfrom = \"mac-admin\"\ncommand = \"resume\"",
            "target = \"pc\"\n\n[[control]]\nfrom = \"mac-admin\"\ncommand = \"stop\"",
        );
        let text = text.replacen(
            "command = \"stop\"\ntarget = \"pc\"",
            "command = \"stop\"\ntarget = \"mac\"",
            1,
        );
        let changed = edit(&text, "remote_name = \"admin\"", "remote_name = \"root\"");
        let (rules, _) = overlap(&changed, &text);
        assert!(rules.control.iter().all(|r| r.from == "queue-admin"));
        // With the alias in force the rule is too.
        let (rules, _) = overlap(&text, &text);
        assert!(rules.control.iter().any(|r| r.target == "mac"));
    }

    #[test]
    fn subnets_of_both_files_give_what_both_cover_once() {
        for (a, b, common) in [
            ("\"10.0.0.0/24\"", "\"10.0.1.0/24\"", vec![]),
            (
                "\"10.0.0.0/24\"",
                "\"10.0.0.0/28\", \"10.0.0.16/28\"",
                vec!["10.0.0.0/28", "10.0.0.16/28"],
            ),
            // The larger one of the same file already has the smaller one.
            (
                "\"10.0.0.0/28\", \"10.0.0.0/24\"",
                "\"10.0.0.0/25\", \"10.0.0.0/24\"",
                vec!["10.0.0.0/24"],
            ),
        ] {
            let file = |list: &str| mac_with(&format!("allow_from = [{list}]"));
            for (edited, accepted) in [(a, b), (b, a)] {
                let (rules, _) = overlap(&file(edited), &file(accepted));
                let mac = rules.computers.values().next().unwrap();
                let got: Vec<String> = mac.allow_from.iter().map(|n| n.to_string()).collect();
                assert_eq!(got, common);
            }
        }
    }

    #[test]
    fn comments_order_and_scope_notes_need_no_accept() {
        let mut blocks: Vec<String> = pc().split("\n\n").map(|b| format!("{b} # why\n")).collect();
        blocks[1..].reverse();
        let text = blocks.join("\n\n\n");
        let text = edit(&text, "the queue repo", "another repo");
        let (rules, waits) = overlap(&text, &pc());
        assert_eq!(waits, Vec::<String>::new());
        assert_eq!((rules.allow.len(), rules.control.len()), (2, 4));
        assert!(rules.scopes["queue-admin"].contains("another repo"));
    }

    #[test]
    fn an_empty_accepted_copy_grants_nothing() {
        let empty = format!("format = 1\nname = \"pc\"\nqueue_root = \"{ROOT}\"\nlisten = {{}}\n");
        let accepted = accepted(&empty);
        let rules = in_force(&edited(&pc()), &accepted);
        assert!(rules.listen.addresses.is_empty());
        assert!(rules.computers.is_empty() && rules.sessions.is_empty());
        assert!(rules.allow.is_empty() && rules.control.is_empty());
    }

    #[test]
    fn the_registrations_are_those_of_the_accepted_copy_and_the_lines_of_the_other() {
        let accepted = accepted(&pc());
        let rules = in_force(&edited(&format!("\n{}", pc())), &accepted);
        for (name, c) in &rules.computers {
            assert!(c.registration.is_some());
            assert_eq!(c.registration, accepted.computers[name].registration);
        }
        for (alias, s) in &rules.sessions {
            assert!(s.registration.is_some());
            assert_eq!(s.registration, accepted.sessions[alias].registration);
        }
        assert_eq!(rules.allow[0].line, 22);
    }
}
