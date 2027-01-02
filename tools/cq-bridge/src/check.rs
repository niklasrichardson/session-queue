//! `cq-bridge check`: what is wrong in the rules files, what each rule
//! allows, and what looks unfinished.

use std::collections::BTreeSet;

use cq::bridge::aliases::Command;
use cq::check::Report;
use cq::message::MsgType;

use crate::files::{Accepted, EDITED, Files};
use crate::force::{
    allow_in_words, control_in_force, control_in_words, not_in_force, prepared_settings,
    same_control,
};
use crate::rules::{Control, Problem, Rules};

pub const ACCEPT: &str = "the owner runs cq-bridge accept in a terminal";

pub fn report(files: &Files) -> Report {
    let mut r = Report::new("cq-bridge", env!("CARGO_PKG_VERSION"));
    r.group("Files");
    match &files.edited {
        Ok(_) => r.ok("rules.valid", None, files.edited_path.display().to_string()),
        Err(problems) => {
            let fix = if files.is_edited_missing() {
                "bring it back, or make one: cq-bridge init --name NAME, with the name that the other computers have for this one. Until then nothing is in force".to_owned()
            } else {
                format!(
                    "repair {}; until then nothing is in force",
                    files.edited_path.display()
                )
            };
            fail_each(&mut r, "rules.valid", EDITED, problems, &fix);
        }
    }
    match &files.accepted {
        Accepted::Missing => r.warn(
            "rules.accepted",
            None,
            "nothing is accepted yet, so nothing is in force",
            ACCEPT,
        ),
        Accepted::Unusable(problems) => {
            let fix = format!("nothing is in force; {ACCEPT}");
            fail_each(&mut r, "rules.accepted", "accepted copy", problems, &fix);
        }
        Accepted::Copy(_) if files.not_followed.is_some() => {
            let e = files.not_followed.as_ref().expect("just looked");
            let fix = format!("nothing is in force; {ACCEPT}");
            r.fail(
                "rules.accepted",
                Some("accepted copy"),
                e.message.as_str(),
                fix,
            );
        }
        Accepted::Copy(_) if !files.accepted_root.is_empty() => {
            let fix = "bring the accepted queue root back, or accept the new one; until then nothing is in force";
            // The line is one of bridge.toml, which names another root.
            for p in &files.accepted_root {
                let p = Problem {
                    line: None,
                    ..p.clone()
                };
                r.fail("rules.accepted", Some("accepted copy"), p.to_string(), fix);
            }
        }
        Accepted::Copy(_) => r.ok(
            "rules.accepted",
            None,
            files.accepted_path.display().to_string(),
        ),
    }
    if let Some(e) = &files.unknown_removals {
        let fix = "nothing is in force until the files in bridge/ of the queue root can be used";
        r.fail("rules.removed", None, e.message.as_str(), fix);
    }
    if let Ok(rules) = &files.edited {
        let waiting = list(&mut r, rules, files.in_force.as_ref());
        r.group("Warnings");
        if waiting > 0 {
            let what = match waiting {
                1 => "1 change is".to_owned(),
                n => format!("{n} changes are"),
            };
            let detail = format!("{what} prepared and not in force");
            r.warn("rules.waiting", None, detail, ACCEPT);
        }
        reserved_names(&mut r, rules, &files.reserved);
        warn(&mut r, rules, files.in_force.as_ref());
    }
    r
}

/// How many prepared changes wait for `accept`. None when `bridge.toml` has
/// an error, because nothing can be accepted then.
pub fn waiting(files: &Files) -> usize {
    let mut unused = Report::new("cq-bridge", env!("CARGO_PKG_VERSION"));
    files
        .edited
        .as_ref()
        .map_or(0, |rules| list(&mut unused, rules, files.in_force.as_ref()))
}

fn fail_each(r: &mut Report, id: &'static str, file: &str, problems: &[Problem], fix: &str) {
    for p in problems {
        r.fail(id, Some(file), p.to_string(), fix);
    }
}

/// Every rule of `bridge.toml`, and before them the other changes that wait.
/// A rule that is in force in part has two lines. Returns how many wait.
fn list(r: &mut Report, rules: &Rules, in_force: Option<&Rules>) -> usize {
    const WAITS: &str = "waits for accept";
    r.group("Prepared settings");
    let mut count = 0;
    for change in prepared_settings(rules, in_force) {
        r.ok("setting.waiting", Some(WAITS), change.to_string());
        count += 1;
    }
    r.group("Rules");
    let mut add = |active: bool, line: usize, words: String| {
        let (id, state) = if active {
            ("rule.in-force", "in force")
        } else {
            count += 1;
            ("rule.waiting", WAITS)
        };
        r.ok(id, Some(state), format!("{words} (line {line})"));
    };
    for rule in &rules.allow {
        let waiting = not_in_force(rule, in_force);
        let active: Vec<MsgType> = rule
            .types
            .iter()
            .filter(|t| !waiting.contains(t))
            .copied()
            .collect();
        for (is_active, types) in [(true, active), (false, waiting)] {
            if !types.is_empty() {
                add(is_active, rule.line, allow_in_words(rule, &types));
            }
        }
    }
    for rule in &rules.control {
        let active = control_in_force(rule, in_force);
        add(active, rule.line, control_in_words(rule));
    }
    count
}

/// What looks unfinished in `rules` once all of it is in force. `reserved` has
/// the names of old and present remote sessions.
pub fn notes(rules: &Rules, reserved: &BTreeSet<String>) -> Vec<String> {
    let mut r = Report::new("cq-bridge", env!("CARGO_PKG_VERSION"));
    reserved_names(&mut r, rules, reserved);
    warn(&mut r, rules, Some(rules));
    let notes = r.checks().iter().map(|c| match &c.subject {
        Some(subject) => format!("{subject}: {}", c.detail),
        None => c.detail.clone(),
    });
    notes.collect()
}

fn reserved_names(r: &mut Report, rules: &Rules, reserved: &BTreeSet<String>) {
    for name in rules.local_names() {
        if reserved.contains(name) {
            r.warn(
                "rule.reserved",
                Some(name),
                "is reserved for a remote session, so no session here can use it and its rules have no use",
                "give the session on this computer another name, and change its rules",
            );
        }
    }
}

fn warn(r: &mut Report, rules: &Rules, in_force: Option<&Rules>) {
    answers(r, rules, in_force);
    without_rules(r, rules);

    let mut local: Vec<&str> = rules
        .allow
        .iter()
        .filter(|a| rules.is_alias(&a.from))
        .map(|a| a.to.as_str())
        .chain(
            rules
                .control
                .iter()
                .filter(|c| rules.is_alias(&c.from) && c.command.for_session())
                .map(|c| c.target.as_str()),
        )
        .filter(|name| !rules.scopes.contains_key(*name))
        .collect();
    local.sort_unstable();
    local.dedup();
    for name in local {
        r.warn(
            "scope.note",
            Some(name),
            "remote sessions have a rule for it, and [scopes] has no note about its queue scope",
            "write in its queue scope what a remote sender may ask, and note the place in [scopes]",
        );
    }

    for stop in rules.control.iter().filter(|c| c.command == Command::Stop) {
        let wake = Control {
            command: Command::Wake,
            ..stop.clone()
        };
        let (from, target) = (&stop.from, &stop.target);
        if !rules.control.iter().any(|c| same_control(c, &wake)) {
            r.warn(
                "control.wake",
                Some(from),
                format!("may stop {target} and may not wake {target}"),
                format!(
                    "add a control rule from {from} with the command wake for {target}, if it should end the sleep"
                ),
            );
        } else if control_in_force(stop, in_force) && !control_in_force(&wake, in_force) {
            r.warn(
                "control.wake",
                Some(from),
                format!(
                    "may stop {target} and may not wake {target} yet: that rule waits for accept"
                ),
                ACCEPT,
            );
        }
    }

    addresses(r, rules);
    for (name, c) in &rules.computers {
        if c.fingerprints.len() > 1 {
            r.warn(
                "computer.fingerprints",
                Some(name.as_str()),
                "has two fingerprints, which is only for a key change",
                "remove the old fingerprint when the key change is done",
            );
        }
    }
}

/// A task and its result need a rule in each direction. When one is in
/// force, the other must be too.
fn answers(r: &mut Report, rules: &Rules, in_force: Option<&Rules>) {
    let has = |rules: &Rules, from: &str, to: &str, t: MsgType| {
        rules
            .allow
            .iter()
            .any(|r| r.from == from && r.to == to && r.types.contains(&t))
    };
    for a in &rules.allow {
        let (from, to) = (&a.from, &a.to);
        // This half is in force, and the other one is prepared only.
        let other_waits = |own: MsgType, other: MsgType| {
            in_force.is_some_and(|f| has(f, from, to, own) && !has(f, to, from, other))
        };
        if a.types.contains(&MsgType::Task) {
            if !has(rules, to, from, MsgType::Result) {
                r.warn(
                    "rule.answer",
                    Some(to),
                    format!("may not send results to {from}, so it cannot answer its tasks"),
                    format!("add the type result to a rule from {to} to {from}"),
                );
            } else if other_waits(MsgType::Task, MsgType::Result) {
                r.warn(
                    "rule.answer",
                    Some(to),
                    format!("may not send results to {from} yet, so it cannot answer its tasks: that rule waits for accept"),
                    ACCEPT,
                );
            }
        }
        if a.types.contains(&MsgType::Result) {
            if !has(rules, to, from, MsgType::Task) {
                r.warn(
                    "rule.answer",
                    Some(from),
                    format!("may send results to {to}, which may not send it tasks"),
                    format!("add the type task to a rule from {to} to {from}, or take result out"),
                );
            } else if other_waits(MsgType::Result, MsgType::Task) {
                r.warn(
                    "rule.answer",
                    Some(from),
                    format!("may send results to {to}, which may not send it tasks yet: that rule waits for accept"),
                    ACCEPT,
                );
            }
        }
    }
}

fn without_rules(r: &mut Report, rules: &Rules) {
    let used = |name: &str| {
        rules.allow.iter().any(|a| a.from == name || a.to == name)
            || rules
                .control
                .iter()
                .any(|c| c.from == name || c.target == name)
    };
    for name in rules.computers.keys() {
        let mut sessions = rules.sessions.iter().filter(|(_, s)| s.computer == *name);
        if !used(name.as_str()) && !sessions.any(|(alias, _)| used(alias)) {
            r.warn(
                "computer.no-rules",
                Some(name.as_str()),
                "is a computer without rules, so nothing goes to it or comes from it",
                "add the rules it needs, or remove it",
            );
        }
    }
    for alias in rules.sessions.keys().filter(|a| !used(a)) {
        r.warn(
            "session.no-rules",
            Some(alias),
            "is a session without rules, so nothing goes to it or comes from it",
            "add the rules it needs, or remove it",
        );
    }
}

fn addresses(r: &mut Report, rules: &Rules) {
    let mut loopback = |whose: &str, address: String| {
        r.warn(
            "address.loopback",
            Some(whose),
            format!("{address} is a loopback address, which only this computer can reach"),
            "use it for tests only",
        );
    };
    for a in rules.listen.addresses.iter().filter(|a| a.is_loopback()) {
        loopback("listen", a.to_string());
    }
    for (name, c) in &rules.computers {
        for a in c.addresses.iter().filter(|a| a.is_loopback()) {
            loopback(name.as_str(), a.to_string());
        }
        for n in c.allow_from.iter().filter(|n| n.is_loopback()) {
            loopback(name.as_str(), n.to_string());
        }
    }
}

#[cfg(test)]
mod tests {
    use cq::check::Status;

    use super::*;
    use crate::fixtures::{COPY, Setup, as_accepted, edit};

    /// The lines of the report with this status, as `id subject: detail`.
    fn lines(t: &Setup, status: Status) -> Vec<String> {
        let report = report(&t.read());
        let of_status = report.checks().iter().filter(|c| c.status == status);
        of_status
            .map(|c| {
                let subject = c.subject.as_deref().unwrap_or("-");
                format!("{} {subject}: {}", c.id, c.detail)
            })
            .collect()
    }

    /// The warnings after a change of the example that is accepted too.
    fn warnings(change: impl Fn(&str) -> String) -> Vec<String> {
        let t = Setup::new();
        let text = change(&t.pc());
        t.write_edited(&text);
        t.write_accepted(&text);
        lines(&t, Status::Warn)
    }

    /// `mac-builder` has control rules only, which is enough.
    #[test]
    fn the_example_is_in_force_without_a_warning() {
        let t = Setup::accepted();
        let report = report(&t.read());
        assert!(!report.failed());
        assert_eq!(lines(&t, Status::Warn), Vec::<String>::new());
        assert_eq!(
            lines(&t, Status::Ok)[2..],
            [
                "rule.in-force in force: mac-admin may send tasks and results to queue-admin (line 21)",
                "rule.in-force in force: queue-admin may send tasks and results to mac-admin (line 26)",
                "rule.in-force in force: mac-admin may pause the queue of pc (line 31)",
                "rule.in-force in force: mac-admin may resume the queue of pc (line 36)",
                "rule.in-force in force: queue-admin may put mac-builder to sleep (line 41)",
                "rule.in-force in force: queue-admin may wake mac-builder (line 46)",
            ]
        );
    }

    #[test]
    fn a_rule_that_is_accepted_in_part_has_a_line_for_each_part() {
        let t = Setup::accepted();
        t.write_accepted(&t.pc().replacen("[\"task\", \"result\"]", "[\"result\"]", 1));
        let ok = lines(&t, Status::Ok);
        assert_eq!(
            ok[2..4],
            [
                "rule.in-force in force: mac-admin may send results to queue-admin (line 21)",
                "rule.waiting waits for accept: mac-admin may send tasks to queue-admin (line 21)",
            ]
        );
        assert_eq!(
            lines(&t, Status::Warn),
            [
                "rules.waiting -: 1 change is prepared and not in force",
                "rule.answer queue-admin: may send results to mac-admin, which may not send it tasks yet: that rule waits for accept",
            ]
        );
    }

    #[test]
    fn before_the_first_accept_everything_waits() {
        let t = Setup::new();
        t.write_edited(&t.pc());
        let ok = lines(&t, Status::Ok);
        assert!(!ok.iter().any(|l| l.contains("in force")), "{ok:?}");
        assert!(ok.contains(&"setting.waiting waits for accept: new computer mac".to_owned()));
        assert_eq!(
            lines(&t, Status::Warn),
            [
                "rules.accepted -: nothing is accepted yet, so nothing is in force",
                // Name, root, address, port, computer, 2 sessions, 6 rules.
                "rules.waiting -: 13 changes are prepared and not in force",
            ]
        );
        assert!(!report(&t.read()).failed());
    }

    #[test]
    fn every_problem_of_a_file_fails() {
        let t = Setup::accepted();
        let text = edit(&t.pc(), "[listen]\n", "[listen]\nport = 1\n");
        t.write_edited(&edit(
            &text,
            "[computers.mac]\n",
            "[computers.mac]\nx = 1\n",
        ));
        assert_eq!(
            lines(&t, Status::Fail),
            [
                "rules.valid bridge.toml: line 6: listen.port must be a whole number from 1024 to 65535",
                "rules.valid bridge.toml: line 10: computers.mac.x is not a known field",
            ]
        );
        // No rule is shown: none could be read.
        assert_eq!(lines(&t, Status::Ok).len(), 1);

        let t = Setup::accepted();
        t.write_accepted_raw("format = 1\n");
        let fails = lines(&t, Status::Fail);
        assert!(
            fails[0].starts_with("rules.accepted accepted copy: "),
            "{fails:?}"
        );
    }

    #[test]
    fn a_task_without_its_result_is_a_warning_in_both_directions() {
        // The first rule is incoming, the second one outgoing.
        let task_only = |text: &str| {
            let end = "to = \"queue-admin\"\ntypes = [\"task\", \"result\"]";
            edit(text, end, "to = \"queue-admin\"\ntypes = [\"task\"]")
        };
        assert_eq!(
            warnings(task_only),
            [
                "rule.answer mac-admin: may not send results to queue-admin, so it cannot answer its tasks"
            ]
        );
        let result_only = |text: &str| {
            let end = "to = \"queue-admin\"\ntypes = [\"task\", \"result\"]";
            edit(text, end, "to = \"queue-admin\"\ntypes = [\"result\"]")
        };
        assert_eq!(
            warnings(result_only),
            ["rule.answer queue-admin: may send results to mac-admin, which may not send it tasks"]
        );
    }

    /// Both halves are in `bridge.toml`, and only one is in force.
    #[test]
    fn a_half_that_waits_is_a_warning_while_the_other_is_in_force() {
        let after = |change: &dyn Fn(&str) -> String| {
            let t = Setup::accepted();
            t.write_accepted(&change(&t.pc()));
            let mut found = lines(&t, Status::Warn);
            assert!(found.remove(0).starts_with("rules.waiting "));
            found
        };
        let outgoing = "to = \"mac-admin\"\ntypes = [\"task\", \"result\"]";
        assert_eq!(
            after(&|text| edit(text, outgoing, "to = \"mac-admin\"\ntypes = [\"task\"]")),
            [
                "rule.answer queue-admin: may not send results to mac-admin yet, so it cannot answer its tasks: that rule waits for accept"
            ]
        );
        assert_eq!(
            after(&|text| edit(text, outgoing, "to = \"mac-admin\"\ntypes = [\"result\"]")),
            [
                "rule.answer mac-admin: may send results to queue-admin, which may not send it tasks yet: that rule waits for accept"
            ]
        );
        let wake = "command = \"wake\"\ntarget = \"mac-builder\"";
        assert_eq!(
            after(&|text| edit(text, wake, "command = \"wake\"\ntarget = \"mac-admin\"")),
            [
                "control.wake queue-admin: may stop mac-builder and may not wake mac-builder yet: that rule waits for accept"
            ]
        );
        // Both halves wait, which `rules.waiting` says already.
        let no_messages = |text: &str| {
            let (start, end) = (
                text.find("[[allow]]").unwrap(),
                text.find("[[control]]").unwrap(),
            );
            format!("{}{}", &text[..start], &text[end..])
        };
        assert_eq!(after(&no_messages), Vec::<String>::new());
    }

    #[test]
    fn what_has_no_rules_is_a_warning() {
        let more = |text: &str| {
            edit(
                text,
                "[scopes]",
                "[computers.nas]\naddresses = [\"192.168.1.30\"]\nfingerprints = [\"SHA256:0333A93252A5DAC820A4B8F3D13BE337E9DE4891636FE00C570F2316CFE9AA34\"]\n\
                 [sessions.mac-idle]\ncomputer = \"mac\"\nremote_name = \"idle\"\n[scopes]",
            )
        };
        assert_eq!(
            warnings(more),
            [
                "computer.no-rules nas: is a computer without rules, so nothing goes to it or comes from it",
                "session.no-rules mac-idle: is a session without rules, so nothing goes to it or comes from it",
            ]
        );
    }

    #[test]
    fn a_local_session_with_incoming_rules_needs_a_scope_note() {
        let without = |text: &str| {
            let text = &text[..text.find("[scopes]").unwrap()];
            format!(
                "{text}[[control]]\nfrom = \"mac-admin\"\ncommand = \"wake\"\ntarget = \"worker\"\n"
            )
        };
        let note =
            "remote sessions have a rule for it, and [scopes] has no note about its queue scope";
        assert_eq!(
            warnings(without),
            [
                format!("scope.note queue-admin: {note}"),
                format!("scope.note worker: {note}"),
            ]
        );
    }

    #[test]
    fn stop_without_wake_is_a_warning() {
        let stop_only = |text: &str| {
            edit(
                text,
                "command = \"wake\"\ntarget = \"mac-builder\"",
                "command = \"wake\"\ntarget = \"mac-admin\"",
            )
        };
        assert_eq!(
            warnings(stop_only),
            ["control.wake queue-admin: may stop mac-builder and may not wake mac-builder"]
        );
    }

    #[test]
    fn loopback_addresses_and_a_second_fingerprint_are_warnings() {
        let change = |text: &str| {
            let text = edit(text, "[\"192.168.1.10\"]", "[\"127.0.0.1\"]");
            let text = edit(
                &text,
                "[\"192.168.1.20\"]",
                "[\"::1\"]\nallow_from = [\"127.0.0.0/24\"]",
            );
            edit(
                &text,
                "DE2F\"]",
                "DE2F\", \"SHA256:0333A93252A5DAC820A4B8F3D13BE337E9DE4891636FE00C570F2316CFE9AA34\"]",
            )
        };
        let loopback = "is a loopback address, which only this computer can reach";
        assert_eq!(
            warnings(change),
            [
                format!("address.loopback listen: 127.0.0.1 {loopback}"),
                format!("address.loopback mac: ::1 {loopback}"),
                format!("address.loopback mac: 127.0.0.0/24 {loopback}"),
                "computer.fingerprints mac: has two fingerprints, which is only for a key change"
                    .to_owned(),
            ]
        );
    }

    /// `update` has not seen it yet.
    #[test]
    fn a_removed_session_waits_and_nothing_is_written() {
        let t = Setup::accepted();
        t.update().unwrap();
        t.mark_removed("mac-builder");
        let before = t.content();
        let warnings = lines(&t, Status::Warn);
        assert!(
            warnings.contains(&"rules.waiting -: 3 changes are prepared and not in force".into()),
            "{warnings:?}"
        );
        let ok = lines(&t, Status::Ok).join("\n");
        assert!(
            ok.contains("waits for accept: new session mac-builder"),
            "{ok}"
        );
        assert_eq!(lines(&t, Status::Fail), Vec::<String>::new());
        assert!(t.content() == before);
    }

    #[test]
    fn a_rule_for_a_local_name_that_is_reserved_is_a_warning() {
        let t = Setup::accepted();
        t.reserve("queue-admin");
        let reserved = |t: &Setup| {
            let mut warnings = lines(t, Status::Warn);
            warnings.retain(|l| l.starts_with("rule.reserved"));
            warnings
        };
        let warning = |name| {
            format!(
                "rule.reserved {name}: is reserved for a remote session, so no session here can use it and its rules have no use"
            )
        };
        assert_eq!(reserved(&t), [warning("queue-admin")]);

        // Only as the target of a remote session.
        let t = Setup::accepted();
        t.reserve("worker");
        assert_eq!(reserved(&t), Vec::<String>::new());
        t.write_edited(&edit(
            &t.pc(),
            "[scopes]",
            "[[allow]]\nfrom = \"mac-builder\"\nto = \"worker\"\ntypes = [\"info\"]\n[scopes]",
        ));
        assert_eq!(reserved(&t), [warning("worker")]);
    }

    #[test]
    fn an_accepted_copy_that_the_queue_does_not_follow_fails() {
        let t = Setup::accepted();
        t.update().unwrap();
        let other = as_accepted(&t.pc()).replace(COPY, &"e".repeat(32));
        t.write_accepted_raw(&other);
        let before = t.content();
        let failed = lines(&t, Status::Fail);
        assert_eq!(failed.len(), 1, "{failed:?}");
        let start = "rules.accepted accepted copy: another settings folder manages this queue";
        assert!(failed[0].starts_with(start), "{failed:?}");
        assert!(!lines(&t, Status::Ok).join("\n").contains("in force: "));
        assert!(t.content() == before);
    }

    #[test]
    fn an_alias_list_that_cannot_be_used_fails() {
        let t = Setup::accepted();
        std::fs::create_dir_all(t.root().join("bridge")).unwrap();
        std::fs::write(t.bridge().remotes(), "{").unwrap();
        let before = t.content();
        let failed = lines(&t, Status::Fail);
        assert_eq!(failed.len(), 1, "{failed:?}");
        assert!(failed[0].starts_with("rules.removed -: "), "{failed:?}");
        assert!(!lines(&t, Status::Ok).join("\n").contains("in force: "));
        assert!(t.content() == before);
    }
}
