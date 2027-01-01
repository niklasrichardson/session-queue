//! `cq-bridge can`: is this allowed, and why.

use cq::bridge::aliases::Command;
use cq::bridge::values::ComputerName;
use cq::message::MsgType;

use crate::files::{Accepted, EDITED, Files};
use crate::force::same_control;
use crate::rules::{Allow, Computer, Control, Rules, command_name};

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
    /// Why it is allowed and still cannot happen now.
    pub note: Option<String>,
}

fn no(reason: impl Into<String>) -> Answer {
    Answer {
        allowed: false,
        reason: reason.into(),
        line: None,
        other: None,
        note: None,
    }
}

/// Only a rule in force gives a yes. What a name looks like only explains a
/// no, because a local session can have the name `mac-build` or `mac` too.
pub fn answer(files: &Files, question: &Question) -> Answer {
    let Ok(edited) = &files.edited else {
        return no(format!("{EDITED} has an error, so nothing is in force"));
    };
    let in_force = files.in_force.as_ref();
    let yes = in_force.and_then(|rules| allowed(rules, question));
    // A rule that is or could be in force, for a name that nobody can use.
    if (yes.is_some() || why_not(edited, question).is_none())
        && let Some(name) = reserved_name(files, edited, question)
    {
        return no(format!(
            "{name} is reserved for a remote session, so no session here can use it"
        ));
    }
    yes.unwrap_or_else(|| no(why_not(edited, question).unwrap_or_else(|| waits(files))))
}

/// The name of a session on this computer that is reserved.
fn reserved_name<'q>(files: &Files, edited: &Rules, question: &'q Question) -> Option<&'q String> {
    let (Question::Send { from, to, .. }
    | Question::Control {
        from, target: to, ..
    }) = question;
    let local = edited.local_names();
    let reserved =
        |name: &&String| local.contains(name.as_str()) && files.reserved.contains(name.as_str());
    [from, to].into_iter().find(reserved)
}

/// The yes of the rule in force for this question.
fn allowed(rules: &Rules, question: &Question) -> Option<Answer> {
    let (reason, line, computer) = match question {
        Question::Send { from, to, kind } => {
            let rule = message_rule(rules, from, to)?;
            if !rule.types.contains(kind) {
                return None;
            }
            let types: Vec<&str> = rule.types.iter().map(|t| t.as_str()).collect();
            let reason = format!("rule from {from} to {to}: {}", types.join(", "));
            (reason, rule.line, session_computer(rules, from, to))
        }
        Question::Control {
            from,
            command,
            target,
        } => {
            let rule = control_rule(rules, question)?;
            let reason = format!("rule from {from}: {} {target}", command_name(*command));
            let computer = session_computer(rules, from, target);
            // An outgoing `pause` or `resume` names the computer itself.
            let computer = computer.or_else(|| find_computer(rules, target));
            (reason, rule.line, computer)
        }
    };
    Some(Answer {
        allowed: true,
        reason,
        line: Some(line),
        other: computer.map(|(name, _)| name.to_string()),
        note: computer.and_then(|(name, c)| no_connection(name, c)),
    })
}

fn message_rule<'r>(rules: &'r Rules, from: &str, to: &str) -> Option<&'r Allow> {
    rules.allow.iter().find(|r| r.from == from && r.to == to)
}

fn control_rule<'r>(rules: &'r Rules, question: &Question) -> Option<&'r Control> {
    let Question::Control {
        from,
        command,
        target,
    } = question
    else {
        return None;
    };
    let asked = Control {
        from: from.clone(),
        command: *command,
        target: target.clone(),
        line: 0,
    };
    rules.control.iter().find(|r| same_control(r, &asked))
}

fn find_computer<'r>(rules: &'r Rules, name: &str) -> Option<(&'r ComputerName, &'r Computer)> {
    rules.computers.iter().find(|(c, _)| c.as_str() == name)
}

/// The computer of the remote session that one of the two names is.
fn session_computer<'r>(
    rules: &'r Rules,
    a: &str,
    b: &str,
) -> Option<(&'r ComputerName, &'r Computer)> {
    let session = rules.sessions.get(a).or_else(|| rules.sessions.get(b))?;
    rules.computers.get_key_value(&session.computer)
}

/// The rule allows it, and this computer and the other cannot connect.
fn no_connection(name: &ComputerName, computer: &Computer) -> Option<String> {
    if computer.fingerprints.is_empty() {
        Some(format!(
            "{name} has no fingerprint in force, so it cannot connect yet"
        ))
    } else if !computer.addresses.is_empty() {
        None
    } else if computer.allow_from.is_empty() {
        Some(format!(
            "{name} has no address in force, so it cannot connect yet"
        ))
    } else {
        Some(format!(
            "{name} has no address in force, so this computer cannot open a connection to it yet"
        ))
    }
}

/// Why `bridge.toml` does not allow it. `None` when it does, so the rule
/// waits.
fn why_not(edited: &Rules, question: &Question) -> Option<String> {
    let (from, to, to_computer) = match question {
        Question::Send { from, to, kind } => {
            if let Some(rule) = message_rule(edited, from, to) {
                return (!rule.types.contains(kind)).then(|| {
                    format!(
                        "the rule from {from} to {to} does not have the type {}",
                        kind.as_str()
                    )
                });
            }
            (from, to, false)
        }
        Question::Control {
            from,
            command,
            target,
        } => {
            if control_rule(edited, question).is_some() {
                return None;
            }
            (from, target, !command.for_session())
        }
    };
    let local = edited.local_names();
    for (name, is_computer) in [(from, false), (to, to_computer)] {
        if is_computer || edited.is_alias(name) || local.contains(name.as_str()) {
            continue;
        }
        if find_computer(edited, name).is_some() {
            return Some(format!("{name} is a computer, and this needs a session"));
        }
        if edited.computers.keys().any(|c| c.has_alias(name)) {
            return Some(format!("{name} is not registered"));
        }
    }
    let to_is_remote = edited.is_alias(to) || to_computer && find_computer(edited, to).is_some();
    Some(match (edited.is_alias(from), to_is_remote) {
        // The own name is a target of incoming control commands only.
        (false, false) => "both names are local, the bridge has no part in this".to_owned(),
        (true, true) => "both names are remote, the bridge has no part in this".to_owned(),
        _ => match question {
            Question::Send { .. } => format!("no rule from {from} to {to}"),
            Question::Control { command, .. } => {
                format!("no rule from {from} for {} {to}", command_name(*command))
            }
        },
    })
}

/// Why a rule of `bridge.toml` is not in force.
fn waits(files: &Files) -> String {
    match files.accepted {
        Accepted::Missing => "prepared, but nothing is accepted yet",
        Accepted::Unusable(_) => "the accepted copy cannot be used, so nothing is in force",
        Accepted::Copy(_) if files.not_followed.is_some() => {
            "the queue follows another accepted copy or a newer one, so nothing is in force"
        }
        Accepted::Copy(_) if files.unknown_removals.is_some() => {
            "the alias list of the accepted queue root cannot be used, so nothing is in force"
        }
        Accepted::Copy(_) if files.in_force.is_none() => {
            "the accepted queue root cannot be used, so nothing is in force"
        }
        Accepted::Copy(_) => "prepared, but not accepted yet",
    }
    .to_owned()
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use super::*;
    use crate::fixtures::{COPY, Setup, as_accepted, edit};

    /// The question as on the command line, and the answer in one line.
    fn ask(t: &Setup, words: &str) -> String {
        ask_files(&t.read(), words)
    }

    fn ask_files(files: &Files, words: &str) -> String {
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
        let a = answer(files, &question);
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

    /// Rules for local sessions whose names look remote: `mac-build`, and
    /// `mac` itself, next to the computer `mac`.
    const LOOKALIKES: &str = "[[allow]]\nfrom = \"mac-admin\"\nto = \"mac-build\"\ntypes = [\"task\"]\n\
        [[allow]]\nfrom = \"mac\"\nto = \"mac-admin\"\ntypes = [\"info\", \"result\"]\n\
        [[control]]\nfrom = \"mac-admin\"\ncommand = \"stop\"\ntarget = \"mac-build\"\n\
        [[control]]\nfrom = \"mac-build\"\ncommand = \"pause\"\ntarget = \"mac\"\n\
        [[control]]\nfrom = \"mac-builder\"\ncommand = \"wake\"\ntarget = \"mac\"\n";

    fn lookalikes(t: &Setup) -> String {
        edit(&t.pc(), "[scopes]", &format!("{LOOKALIKES}[scopes]"))
    }

    #[test]
    fn a_local_name_that_looks_remote_is_judged_by_its_rules() {
        let t = Setup::new();
        t.write_edited(&lookalikes(&t));
        t.write_accepted(&lookalikes(&t));
        for (question, expected) in [
            ("mac-admin to mac-build task", "yes: "),
            ("mac to mac-admin info", "yes: "),
            ("mac-admin control stop mac-build", "yes: "),
            ("mac-build control pause mac", "yes: "),
            ("mac-builder control wake mac", "yes: "),
            (
                "mac-admin to mac-build info",
                "no: the rule from mac-admin to mac-build does not have the type info",
            ),
            (
                "mac-build to mac-admin task",
                "no: no rule from mac-build to mac-admin",
            ),
            (
                "mac-build to queue-admin task",
                "no: both names are local, the bridge has no part in this",
            ),
        ] {
            let a = ask(&t, question);
            assert!(a.starts_with(expected), "{question}: {a}");
        }
        // Without such a rule, a name is explained by what it looks like.
        let t = Setup::accepted();
        for question in ["queue-admin to mac task", "queue-admin control stop mac"] {
            assert_eq!(
                ask(&t, question),
                "no: mac is a computer, and this needs a session"
            );
        }
    }

    #[test]
    fn a_yes_says_when_the_computer_cannot_connect() {
        let question = Question::Send {
            from: "queue-admin".to_owned(),
            to: "mac-admin".to_owned(),
            kind: MsgType::Task,
        };
        let note = |change: &dyn Fn(&str) -> String| {
            let t = Setup::accepted();
            t.write_accepted(&change(&t.pc()));
            let a = answer(&t.read(), &question);
            assert!(a.allowed);
            a.note
        };
        assert_eq!(note(&|text| text.to_owned()), None);
        let other_key = "0333A93252A5DAC820A4B8F3D13BE337E9DE4891636FE00C570F2316CFE9AA34";
        let fingerprint = |text: &str| {
            let old = text
                .lines()
                .find(|l| l.starts_with("fingerprints"))
                .unwrap();
            edit(
                text,
                old,
                &format!("fingerprints = [\"SHA256:{other_key}\"]"),
            )
        };
        assert_eq!(
            note(&fingerprint).unwrap(),
            "mac has no fingerprint in force, so it cannot connect yet"
        );
        let address = |text: &str| edit(text, "\"192.168.1.20\"", "\"192.168.1.21\"");
        assert_eq!(
            note(&address).unwrap(),
            "mac has no address in force, so it cannot connect yet"
        );
    }

    /// Every question that a rule in force of `check` answers with yes.
    fn yes_by_check(files: &Files) -> BTreeSet<String> {
        let report = crate::check::report(files);
        let mut out = BTreeSet::new();
        for c in report.checks().iter().filter(|c| c.id == "rule.in-force") {
            let words = c.detail.strip_prefix("in force: ").unwrap_or(&c.detail);
            let words = words.rsplit_once(" (line ").unwrap().0;
            let (from, rest) = words.split_once(" may ").unwrap();
            if let Some(rest) = rest.strip_prefix("send ") {
                let (types, to) = rest.rsplit_once(" to ").unwrap();
                for (word, kind) in [("tasks", "task"), ("results", "result"), ("info", "info")] {
                    if types.contains(word) {
                        out.insert(format!("{from} to {to} {kind}"));
                    }
                }
                continue;
            }
            for (start, end, command) in [
                ("pause the queue of ", "", "pause"),
                ("resume the queue of ", "", "resume"),
                ("put ", " to sleep", "stop"),
                ("wake ", "", "wake"),
            ] {
                let target = rest.strip_prefix(start).and_then(|r| r.strip_suffix(end));
                if let Some(target) = target {
                    out.insert(format!("{from} control {command} {target}"));
                }
            }
        }
        out
    }

    #[test]
    fn can_and_check_never_disagree() {
        let names = [
            "queue-admin",
            "mac-admin",
            "mac-builder",
            "mac-build",
            "mac-other",
            "mac",
            "pc",
            "pc-x",
            "worker",
        ];
        let base = Setup::new();
        let full = lookalikes(&base);
        // Variants of the rules: with each table left out, with one type
        // less, and with another remote session behind an alias.
        let mut variants = vec![full.clone(), base.pc()];
        let starts: Vec<usize> = full.match_indices("[[").map(|(i, _)| i).collect();
        for (i, start) in starts.iter().enumerate() {
            let end = starts.get(i + 1).copied();
            let end = end.unwrap_or_else(|| full.find("[scopes]").unwrap());
            variants.push(format!("{}{}", &full[..*start], &full[end..]));
        }
        variants.push(full.replace("[\"task\", \"result\"]", "[\"result\"]"));
        variants.push(full.replace("remote_name = \"admin\"", "remote_name = \"boss\""));

        let mut seen = 0;
        for (i, edited) in variants.iter().enumerate() {
            // All of them with the full rules and with themselves; every
            // pair would take 20 seconds.
            let pairs = variants.iter().enumerate();
            for (_, accepted) in pairs.filter(|(j, _)| i == 0 || *j == 0 || i == *j) {
                base.write_edited(edited);
                base.write_accepted(accepted);
                let files = base.read();
                let mut yes = BTreeSet::new();
                for from in names {
                    for to in names {
                        let types = ["task", "result", "info"];
                        let messages = types.map(|t| format!("{from} to {to} {t}"));
                        let commands = crate::rules::COMMANDS
                            .map(|c| format!("{from} control {} {to}", command_name(c)));
                        for question in messages.into_iter().chain(commands) {
                            if ask_files(&files, &question).starts_with("yes") {
                                yes.insert(question);
                            }
                        }
                    }
                }
                assert_eq!(yes, yes_by_check(&files), "{edited}\n---\n{accepted}");
                seen += yes.len();
            }
        }
        assert!(seen > 400, "{seen}");
    }

    #[test]
    fn a_reserved_name_is_no_session_here() {
        let no = "no: queue-admin is reserved for a remote session, so no session here can use it";
        let t = Setup::accepted();
        t.reserve("queue-admin");
        for question in [
            "mac-admin to queue-admin task",
            "queue-admin to mac-admin task",
            "queue-admin control wake mac-builder",
        ] {
            assert_eq!(ask(&t, question), no);
        }
        assert!(ask(&t, "mac-admin control pause pc").starts_with("yes: "));
        // Without a rule, that is the reason.
        assert_eq!(
            ask(&t, "queue-admin control pause mac"),
            "no: no rule from queue-admin for pause mac"
        );
    }

    #[test]
    fn nothing_is_allowed_with_a_copy_that_the_queue_does_not_follow() {
        let t = Setup::accepted();
        t.update().unwrap();
        t.write_accepted_raw(&as_accepted(&t.pc()).replace(COPY, &"e".repeat(32)));
        assert_eq!(
            ask(&t, "mac-admin to queue-admin task"),
            "no: the queue follows another accepted copy or a newer one, so nothing is in force"
        );
    }

    #[test]
    fn a_removed_session_waits_and_nothing_is_written() {
        let t = Setup::accepted();
        t.update().unwrap();
        let question = "queue-admin control wake mac-builder";
        assert!(ask(&t, question).starts_with("yes: "));
        t.mark_removed("mac-builder");
        let before = t.content();
        assert!(
            ask(&t, question).starts_with("no: prepared"),
            "{}",
            ask(&t, question)
        );
        assert!(ask(&t, "mac-admin to queue-admin task").starts_with("yes: "));
        std::fs::write(t.bridge().names(), "{").unwrap();
        assert_eq!(
            ask(&t, question),
            "no: the alias list of the accepted queue root cannot be used, so nothing is in force"
        );
        std::fs::remove_file(t.bridge().names()).unwrap();
        // The list alone says it too.
        assert!(ask(&t, question).starts_with("no: prepared"));
        let now = t.content().len();
        assert_eq!(now, before.len() - 1);
    }
}
