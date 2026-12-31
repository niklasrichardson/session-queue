//! `cq-bridge can`: is this allowed, and why.

use cq::bridge::aliases::Command;
use cq::message::MsgType;

use crate::files::{Accepted, EDITED, Files};
use crate::force::{control_in_force, same_control};
use crate::rules::{Allow, Control, Rules, command_name};

pub enum Question {
    Send {
        from: String,
        to: String,
        kind: MsgType,
    },
    Control {
        from: String,
        command: Command,
        target: String,
    },
}

/// The answer of this computer.
#[derive(Debug, PartialEq, Eq)]
pub struct Answer {
    pub allowed: bool,
    pub reason: String,
    /// The line of the rule in `bridge.toml`, when it is allowed.
    pub line: Option<usize>,
    /// The other computer, when it is allowed. It has rules of its own.
    pub other: Option<String>,
}

fn no(reason: impl Into<String>) -> Answer {
    Answer {
        allowed: false,
        reason: reason.into(),
        line: None,
        other: None,
    }
}

pub fn answer(files: &Files, question: &Question) -> Answer {
    let Ok(edited) = &files.edited else {
        return no(format!("{EDITED} has an error, so nothing is in force"));
    };
    let in_force = files.in_force.as_ref();
    let (a, b) = match question {
        Question::Send { from, to, .. } => (from, to),
        Question::Control { from, target, .. } => (from, target),
    };
    if let Some(name) = [a, b].into_iter().find(|n| unregistered(n, edited)) {
        return no(format!("{name} is not registered"));
    }
    let remote = |n: &str| edited.is_alias(n) || has_computer(edited, n);
    match (remote(a), remote(b)) {
        // The own name is a target of incoming control commands only.
        (false, false) => return no("both names are local, the bridge has no part in this"),
        (true, true) => return no("both names are remote, the bridge has no part in this"),
        _ => {}
    }
    let reason = match question {
        Question::Send { from, to, kind } => {
            let find = |rules: &Rules| -> Option<Allow> {
                let mut all = rules.allow.iter();
                all.find(|r| r.from == *from && r.to == *to).cloned()
            };
            let rule = in_force.and_then(find);
            if let Some(rule) = &rule
                && rule.types.contains(kind)
            {
                let types: Vec<&str> = rule.types.iter().map(|t| t.as_str()).collect();
                return Answer {
                    allowed: true,
                    reason: format!("rule from {from} to {to}: {}", types.join(", ")),
                    line: Some(rule.line),
                    other: other(edited, from, to),
                };
            }
            match find(edited) {
                Some(rule) if rule.types.contains(kind) => None,
                Some(_) => Some(format!(
                    "the rule from {from} to {to} does not have the type {}",
                    kind.as_str()
                )),
                None => Some(format!("no rule from {from} to {to}")),
            }
        }
        Question::Control {
            from,
            command,
            target,
        } => {
            let asked = Control {
                from: from.clone(),
                command: *command,
                target: target.clone(),
                line: 0,
            };
            let name = command_name(*command);
            match edited.control.iter().find(|r| same_control(r, &asked)) {
                Some(rule) if control_in_force(rule, in_force) => {
                    return Answer {
                        allowed: true,
                        reason: format!("rule from {from}: {name} {target}"),
                        line: Some(rule.line),
                        other: other(edited, from, target),
                    };
                }
                Some(_) => None,
                None => Some(format!("no rule from {from} for {name} {target}")),
            }
        }
    };
    no(reason.unwrap_or_else(|| waits(files)))
}

/// Why a rule of `bridge.toml` is not in force.
fn waits(files: &Files) -> String {
    match files.accepted {
        Accepted::Missing => "prepared, but nothing is accepted yet",
        Accepted::Unusable(_) => "the accepted copy cannot be used, so nothing is in force",
        Accepted::Copy(_) if files.in_force.is_none() => {
            "the accepted queue root cannot be used, so nothing is in force"
        }
        Accepted::Copy(_) => "prepared, but not accepted yet",
    }
    .to_owned()
}

fn has_computer(rules: &Rules, name: &str) -> bool {
    rules.computers.keys().any(|c| c.as_str() == name)
}

/// The name looks like a session on a remote computer, and is none.
fn unregistered(name: &str, rules: &Rules) -> bool {
    !rules.is_alias(name) && rules.computers.keys().any(|c| c.has_alias(name))
}

/// The remote computer of a rule.
fn other(rules: &Rules, a: &str, b: &str) -> Option<String> {
    let session = rules.sessions.get(a).or_else(|| rules.sessions.get(b));
    let computer = session.map(|s| s.computer.to_string());
    computer.or_else(|| has_computer(rules, b).then(|| b.to_owned()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fixtures::{Setup, edit};

    /// The question as on the command line, and the answer in one line.
    fn ask(t: &Setup, words: &str) -> String {
        let w: Vec<String> = words.split(' ').map(str::to_owned).collect();
        let question = match w[1].as_str() {
            "to" => Question::Send {
                from: w[0].clone(),
                to: w[2].clone(),
                kind: [MsgType::Task, MsgType::Result, MsgType::Info]
                    .into_iter()
                    .find(|t| t.as_str() == w[3])
                    .unwrap(),
            },
            _ => Question::Control {
                from: w[0].clone(),
                command: crate::rules::COMMANDS
                    .into_iter()
                    .find(|c| command_name(*c) == w[2])
                    .unwrap(),
                target: w[3].clone(),
            },
        };
        let a = answer(&t.read(), &question);
        assert_eq!(a.allowed, a.line.is_some());
        assert_eq!(a.allowed, a.other.is_some());
        match a.line {
            Some(line) => format!("yes: {}, line {line}, {}", a.reason, a.other.unwrap()),
            None => format!("no: {}", a.reason),
        }
    }

    #[test]
    fn yes_names_the_rule_and_its_line() {
        let t = Setup::accepted();
        for (question, expected) in [
            (
                "mac-admin to queue-admin task",
                "yes: rule from mac-admin to queue-admin: task, result, line 21, mac",
            ),
            (
                "queue-admin to mac-admin result",
                "yes: rule from queue-admin to mac-admin: task, result, line 26, mac",
            ),
            (
                "mac-admin control pause pc",
                "yes: rule from mac-admin: pause pc, line 31, mac",
            ),
            (
                "queue-admin control wake mac-builder",
                "yes: rule from queue-admin: wake mac-builder, line 46, mac",
            ),
        ] {
            assert_eq!(ask(&t, question), expected);
        }
    }

    #[test]
    fn no_gives_the_reason() {
        let t = Setup::accepted();
        for (question, reason) in [
            (
                "mac-admin to queue-admin info",
                "the rule from mac-admin to queue-admin does not have the type info",
            ),
            (
                "mac-builder to queue-admin task",
                "no rule from mac-builder to queue-admin",
            ),
            // A rule has one direction and one recipient.
            (
                "mac-admin to worker task",
                "no rule from mac-admin to worker",
            ),
            (
                "mac-other to queue-admin task",
                "mac-other is not registered",
            ),
            (
                "queue-admin to mac-other task",
                "mac-other is not registered",
            ),
            (
                "queue-admin to worker task",
                "both names are local, the bridge has no part in this",
            ),
            (
                "mac-admin to mac-builder task",
                "both names are remote, the bridge has no part in this",
            ),
            (
                "mac-builder control pause pc",
                "no rule from mac-builder for pause pc",
            ),
            (
                "mac-admin control stop queue-admin",
                "no rule from mac-admin for stop queue-admin",
            ),
            (
                "queue-admin control pause mac",
                "no rule from queue-admin for pause mac",
            ),
            (
                "queue-admin control pause pc",
                "both names are local, the bridge has no part in this",
            ),
        ] {
            assert_eq!(ask(&t, question), format!("no: {reason}"), "{question}");
        }
    }

    #[test]
    fn a_prepared_rule_is_a_no_until_it_is_accepted() {
        let t = Setup::accepted();
        let less = edit(
            &t.pc(),
            "from = \"mac-admin\"\nto = \"queue-admin\"\ntypes = [\"task\", \"result\"]",
            "from = \"mac-admin\"\nto = \"queue-admin\"\ntypes = [\"result\"]",
        );
        let less = edit(&less, "command = \"wake\"", "command = \"stop\"");
        let less = less.replacen("command = \"stop\"", "command = \"wake\"", 1);
        t.write_accepted(&less);
        let waits = "no: prepared, but not accepted yet";
        assert_eq!(ask(&t, "mac-admin to queue-admin task"), waits);
        // The part that is accepted is in force, and only that is shown.
        assert_eq!(
            ask(&t, "mac-admin to queue-admin result"),
            "yes: rule from mac-admin to queue-admin: result, line 21, mac"
        );

        let t = Setup::new();
        t.write_edited(&t.pc());
        let none = "no: prepared, but nothing is accepted yet";
        assert_eq!(ask(&t, "mac-admin to queue-admin task"), none);
        assert_eq!(ask(&t, "mac-admin control pause pc"), none);
    }

    #[test]
    fn a_file_that_cannot_be_used_is_a_no_for_everything() {
        let t = Setup::accepted();
        t.write_accepted_raw("");
        assert_eq!(
            ask(&t, "mac-admin to queue-admin task"),
            "no: the accepted copy cannot be used, so nothing is in force"
        );
        t.write_edited("format = 1\n");
        for question in [
            "mac-admin to queue-admin task",
            "queue-admin to worker task",
        ] {
            assert_eq!(
                ask(&t, question),
                "no: bridge.toml has an error, so nothing is in force"
            );
        }
    }
}
