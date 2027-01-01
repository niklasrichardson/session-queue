//! The commands that change the rules (`docs/BRIDGE.md`, sections 2.5 and
//! 12.1 to 12.3).
//!
//! A change says what `bridge.toml` is to have. What that takes away is taken
//! out of the accepted copy first. What it adds only goes into `bridge.toml`,
//! where it waits: the accepted copy becomes the overlap of the two, so no
//! command here can put anything into it.

use std::path::{Path, PathBuf};

use cq::bridge::aliases::Command;
use cq::bridge::values::ComputerName;
use cq::error::{CqError, Result, exit};
use cq::fsutil::{self, step_done};
use cq::message::MsgType;
use cq::root::Root;

use crate::accepted::same_access;
use crate::check;
use crate::edit;
use crate::files::{Accepted, EDITED, Files, check_edited, local_aliases, trouble};
use crate::folders::{Folders, roots};
use crate::force::{added, in_force, same_control, taken_away};
use crate::init::{root_path, usage};
use crate::keys;
use crate::output::{Done, Outcome};
use crate::rules::{
    Allow, Computer, Control, DEFAULT_PORT, Limits, Problem, Rules, Session, command_name,
    computer_name,
};
use crate::update::{Reduced, Updated, reduce, save, update};
use crate::values::{Address, Fingerprint, Subnet};

/// What a command changes, after its words were checked.
#[derive(Debug, Clone)]
pub enum Change {
    Listen(Address),
    Set(Setting),
    /// Back to the default.
    Unset(Setting),
    Computer(ComputerName, Box<Computer>),
    Address(ComputerName, Address),
    Fingerprint(ComputerName, Fingerprint),
    Session {
        alias: String,
        computer: ComputerName,
        remote_name: String,
    },
    Allow {
        from: String,
        to: String,
        types: Vec<MsgType>,
        both_ways: bool,
        scope: Option<String>,
    },
    Control(Control),
    Remove(Removal),
}

/// With its new value.
#[derive(Debug, Clone)]
pub enum Setting {
    Name(ComputerName),
    QueueRoot(PathBuf),
    ListenPort(u16),
    Port(ComputerName, u16),
    AllowFrom(ComputerName, Vec<Subnet>),
    Limit(ComputerName, Limit, u16),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Limit {
    ExpireHours,
    MaxWaiting,
    MessagesPerHour,
}

impl Limit {
    pub const ALL: [(&'static str, Self); 3] = [
        ("expire_hours", Self::ExpireHours),
        ("max_waiting", Self::MaxWaiting),
        ("messages_per_hour", Self::MessagesPerHour),
    ];

    pub fn of(self, limits: &mut Limits) -> &mut u16 {
        match self {
            Self::ExpireHours => &mut limits.expire_hours,
            Self::MaxWaiting => &mut limits.max_waiting,
            Self::MessagesPerHour => &mut limits.messages_per_hour,
        }
    }
}

/// What works also while `bridge.toml` cannot be used.
#[derive(Debug, Clone)]
pub enum Removal {
    Listen(Address),
    Address(ComputerName, Address),
    Fingerprint(ComputerName, Fingerprint),
    Computer(ComputerName),
    Session(String),
    Allow {
        from: String,
        to: String,
        types: Vec<MsgType>,
    },
    Control(Control),
}

/// Do `change` with the files in the settings folder. `own` is the queue root
/// that `cq` uses, only to keep the files out of it.
pub fn run(settings: &Path, own: Option<&Path>, change: &Change) -> Result<Done> {
    let lock = Folders::open(settings, &roots(&Files::read(settings), own))?;
    let Updated { files, repairs } = update(settings, &lock).map_err(|e| match e.code {
        exit::ERROR => and_then(e, "This command changed nothing. Run it again"),
        _ => e,
    })?;
    let was_a_link = files.edited_path.is_symlink();
    let mut done = match &files.edited {
        Ok(before) => with_both(settings, &lock, change, &files, before),
        Err(problems) => while_broken(settings, &lock, change, problems),
    };
    let mut notes = repairs;
    if was_a_link && !files.edited_path.is_symlink() {
        notes.push(format!(
            "{EDITED} was a link, and is a file of its own now. The file that it pointed to stays as it was"
        ));
    }
    match &mut done {
        Ok(done) => done.notes = [notes, std::mem::take(&mut done.notes)].concat(),
        Err(e) => e.message.push_str(&as_notes(&notes)),
    }
    done
}

/// `e` with one more sentence.
fn and_then(mut e: CqError, more: &str) -> CqError {
    e.message = format!("{}. {more}", e.message.trim_end_matches('.'));
    e
}

/// The notes, for the end of an error.
fn as_notes(notes: &[String]) -> String {
    notes.iter().map(|r| format!(". Note: {r}")).collect()
}

/// Both files can be used, or nothing was ever accepted. `before` is what
/// `bridge.toml` has.
fn with_both(
    settings: &Path,
    lock: &Folders,
    change: &Change,
    files: &Files,
    before: &Rules,
) -> Result<Done> {
    if let Accepted::Unusable(problems) = &files.accepted {
        return Err(not_usable(&problems[0], change, before));
    }
    let mut after = before.clone();
    let same = change.apply(&mut after).or_else(|e| {
        // An earlier run took it out, and cq may not know that.
        if e.code == exit::NOT_FOUND {
            known_to_cq(files, change, false).map_err(|unknown| {
                let what = e.message.split(". Nothing was changed").next();
                let message = format!("{}. Also, {}", what.unwrap_or_default(), unknown.message);
                CqError::new(unknown.code, message)
            })?;
        }
        Err(e)
    })?;
    if let Some(why) = same {
        known_to_cq(files, change, false)?;
        let mut done = Done::new(Outcome::Unchanged);
        done.notes.push(why);
        done.waiting = check::waiting(files);
        return Ok(done);
    }
    let text = new_text(settings, files, change, before, &after)?;

    // What goes away, first in the accepted copy.
    not_edited_meanwhile(files)?;
    let accepted = match &files.accepted {
        Accepted::Copy(accepted) => Some(&**accepted),
        _ => None,
    };
    let less = accepted
        .map(|accepted| in_force(&after, accepted))
        .filter(|less| accepted.is_some_and(|accepted| !same_access(less, accepted)));
    if let Some(less) = &less {
        save(files, less, files.in_force.is_some()).map_err(|e| and_then(e, AGAIN))?;
        step_done("change.accepted");
    }
    if let Err(mut e) = not_edited_meanwhile(files).and_then(|()| write(files, &text)) {
        if less.is_some() {
            update(settings, lock)?;
            e.message.push_str(&format!(
                ". What the command takes away has no access any more, but {EDITED} may still have it. Do not accept it; run the same command again"
            ));
        }
        return Err(e);
    }
    step_done("change.file");
    let Updated {
        files: now,
        repairs,
    } = update(settings, lock).map_err(|e| {
        let message = format!("{EDITED} has the change, but: {}", e.message);
        CqError::new(e.code, message)
    })?;
    known_to_cq(&now, change, less.is_some())?;

    let gone = taken_away(before, &after);
    let new: Vec<String> = added(before, &after);
    let waits = match accepted {
        None => new.clone(),
        Some(accepted) => {
            let waits = added(&in_force(&after, accepted), &after);
            waits.into_iter().filter(|w| new.contains(w)).collect()
        }
    };
    let mut done = Done::new(if waits.is_empty() {
        Outcome::Applied
    } else {
        Outcome::Prepared
    });
    done.changes = gone;
    for words in new {
        if !done.changes.contains(&words) {
            done.changes.push(words);
        }
    }
    done.in_force = less.is_some();
    done.waiting = check::waiting(&now);
    done.file_changed = true;
    done.notes = repairs;
    if waits.is_empty() && less.is_none() {
        let what = match change {
            Change::Remove(_) => "it was not in force, so what is in force stays as it is",
            Change::Allow { .. } if before.allow == after.allow => "only the note was saved",
            _ => "this is what is in force already",
        };
        done.notes.push(what.to_owned());
    }
    done.notes.extend(change.notes(&after, &now));
    done.next = change.next();
    Ok(done)
}

/// The end of an error after which the same command does the rest.
const AGAIN: &str = "Run the same command again";

/// The accepted copy cannot be used. `accept` shows everything in
/// `bridge.toml` as new then, also what this removal names.
fn not_usable(problem: &Problem, change: &Change, before: &Rules) -> CqError {
    let mut message = format!(
        "the accepted copy cannot be used ({problem}), so nothing is in force. Nothing was changed. "
    );
    if let Change::Remove(removal) = change {
        let mut after = before.clone();
        removal.take(&mut after);
        if after != *before {
            message.push_str(&format!(
                "{EDITED} still has {}. Take that out by hand first, because accept shows everything in the file as new. ",
                removal.what()
            ));
        }
    }
    message
        .push_str("The owner runs cq-bridge accept in a terminal, which starts from an empty copy");
    CqError::new(exit::INVALID, message)
}

/// The new `bridge.toml`. It is read like the file itself, and has to say
/// exactly what the change wants.
fn new_text(
    settings: &Path,
    files: &Files,
    change: &Change,
    before: &Rules,
    after: &Rules,
) -> Result<String> {
    let text = std::str::from_utf8(&files.edited_bytes).expect("the rules were read from it");
    let unset = matches!(change, Change::Unset(_));
    let by_hand = || {
        CqError::refused(format!(
            "{EDITED} has a form that this command cannot change. Nothing was changed. Change it by hand, and then run cq-bridge check"
        ))
    };
    let text = edit::apply(text, before, after, unset).ok_or_else(by_hand)?;
    let accepted_root = match &files.accepted {
        Accepted::Copy(accepted) => Some(accepted.queue_root.path.as_path()),
        _ => None,
    };
    // A key that is no good is no wrong word in the command.
    if !after.computers.is_empty() {
        keys::own(settings).map_err(|e| and_then(e, "Nothing was changed"))?;
    }
    let rules = check_edited(text.as_bytes(), settings, accepted_root).map_err(|problems| {
        let mut e = usage(&problems);
        e.message.push_str(". Nothing was changed");
        let names_it = |r: &Control| !r.command.for_session() && r.target == before.name.as_str();
        if matches!(change, Change::Set(Setting::Name(_))) && before.control.iter().any(names_it) {
            e.message.push_str(
                ". A control rule for pause or resume names this computer: take it back with cq-bridge deny first, and allow it again with the new name",
            );
        }
        e
    })?;
    if rules.without_lines() != after.clone().without_lines() {
        return Err(by_hand());
    }
    Ok(text)
}

/// Exit 5 when an editor changed `bridge.toml` since it was read.
fn not_edited_meanwhile(files: &Files) -> Result<()> {
    let path = &files.edited_path;
    let now = fsutil::read_regular(path, crate::rules::MAX_BYTES);
    if now.is_ok_and(|now| now == files.edited_bytes) {
        Ok(())
    } else {
        Err(CqError::refused(format!(
            "{} was changed by something else at the same time, so this command did not change it. Look at it, and run the command again",
            path.display()
        )))
    }
}

fn write(files: &Files, text: &str) -> Result<()> {
    let path = &files.edited_path;
    fsutil::write_durable(path, text.as_bytes()).map_err(|e| {
        CqError::error(format!(
            "write {}: {e}. Nothing shows that the change in it is saved",
            path.display()
        ))
    })
}

/// A removal exits 0 only when `cq` has it too (section 2.5). When the
/// accepted queue root cannot be used, it does not.
fn known_to_cq(files: &Files, change: &Change, took_away: bool) -> Result<()> {
    let removes = took_away || matches!(change, Change::Remove(_));
    if !removes || files.in_force.is_some() || matches!(files.accepted, Accepted::Missing) {
        return Ok(());
    }
    let (code, why) = match &files.edited {
        Err(problems) => (exit::INVALID, trouble(problems).0),
        Ok(_) => (
            exit::REFUSED,
            files.accepted_root.first().map_or_else(
                || "the accepted queue root cannot be used".to_owned(),
                |p| {
                    // The line is one of bridge.toml, which names another root.
                    let p = Problem {
                        line: None,
                        ..p.clone()
                    };
                    format!("in the accepted copy, {p}")
                },
            ),
        ),
    };
    Err(CqError::new(
        code,
        format!(
            "everything that was removed is saved in {EDITED} and in the accepted copy, and nothing is in force now. But cq may not know of it yet: {why}. Bring the accepted queue root back and run the command again, or let the owner accept the new one"
        ),
    ))
}

/// A removal still works then, with the accepted copy alone (section 2.5).
fn while_broken(
    settings: &Path,
    lock: &Folders,
    change: &Change,
    problems: &[Problem],
) -> Result<Done> {
    let invalid = |message: String| Err(CqError::new(exit::INVALID, message));
    let (trouble, repair) = trouble(problems);
    let Change::Remove(removal) = change else {
        return invalid(format!("{trouble}, so nothing was changed. {repair}"));
    };
    let taken = reduce(settings, lock, |rules| {
        let mut rules = rules.clone();
        removal.take(&mut rules);
        rules
    })
    .map_err(|e| match e.code {
        exit::ERROR => and_then(e, AGAIN),
        _ => e,
    })?;
    let Some(Reduced { gone, repairs }) = taken else {
        return invalid(format!(
            "{trouble}, so nothing was changed, and there is no accepted copy that can be used. So nothing is in force. {repair}"
        ));
    };
    let what = removal.what();
    if gone.is_empty() {
        return invalid(format!(
            "{what} is not in the accepted copy, and that is saved. {trouble}, so it was not changed. If it has {what}, take that out when you repair it{}",
            as_notes(&repairs)
        ));
    }
    let mut done = Done::new(Outcome::Applied);
    let first = match removal {
        Removal::Computer(_) | Removal::Session(_) => {
            format!("{what} is removed and has no access now")
        }
        _ => gone.join(". "),
    };
    done.changes = gone;
    done.in_force = true;
    let repaired: String = repairs.iter().map(|r| format!("\nNote: {r}.")).collect();
    done.notes = repairs;
    done.notes.extend([
        format!(
            "{trouble}, so it could not be changed, and the bridge stands still until it is repaired"
        ),
        format!(
            "repair the file and take {what} out of it. If it stays in the file, it shows as a prepared change. Do not accept that one"
        ),
    ]);
    done.warning = Some(format!(
        "{first}.\n{trouble}, so it could not be changed, and the bridge stands still until it is repaired.\nRepair the file and take {what} out of it. If {what} stays in it, it shows as a prepared change. Do not accept that one.{repaired}"
    ));
    Ok(done)
}

fn not_registered(what: &str) -> CqError {
    CqError::new(
        exit::NOT_FOUND,
        format!("{what}. Nothing was changed, and everything that was removed before is saved"),
    )
}

fn computer<'r>(rules: &'r mut Rules, name: &ComputerName) -> Result<&'r mut Computer> {
    rules.computers.get_mut(name).ok_or_else(|| {
        not_registered(&format!(
            "the computer {name} is not registered. To see those that are: cq-bridge computer list"
        ))
    })
}

/// Add the types to the rule for this pair, or make one.
fn allow(rules: &mut Rules, from: &str, to: &str, types: &[MsgType]) {
    match rules
        .allow
        .iter_mut()
        .find(|r| r.from == from && r.to == to)
    {
        Some(rule) => {
            for t in types {
                if !rule.types.contains(t) {
                    rule.types.push(*t);
                }
            }
        }
        None => rules.allow.push(Allow {
            from: from.to_owned(),
            to: to.to_owned(),
            types: types.to_vec(),
            line: 0,
        }),
    }
}

impl Change {
    /// Change `rules`, which are those of `bridge.toml`. Returns why when
    /// there is nothing to change.
    fn apply(&self, rules: &mut Rules) -> Result<Option<String>> {
        let before = rules.clone();
        let same = match self {
            Self::Listen(address) => {
                if !rules.listen.addresses.contains(address) {
                    rules.listen.addresses.push(address.clone());
                }
                format!("this computer listens on {address} in {EDITED} already")
            }
            Self::Set(setting) | Self::Unset(setting) => {
                setting.apply(rules)?;
                format!("{EDITED} has this value already")
            }
            Self::Computer(name, new) => {
                let old = rules.computers.entry(name.clone());
                if *old.or_insert_with(|| Computer::clone(new)) != **new {
                    return Err(CqError::refused(format!(
                        "the computer {name} is registered already, with other values. Nothing was changed. To change it: cq-bridge computer address {name}, cq-bridge computer key {name} or cq-bridge set computers.{name}.KEY"
                    )));
                }
                format!("{EDITED} has the computer {name} with these values already")
            }
            Self::Address(name, address) => {
                let c = computer(rules, name)?;
                if !c.addresses.contains(address) {
                    c.addresses.push(address.clone());
                }
                format!("{name} has the address {address} in {EDITED} already")
            }
            Self::Fingerprint(name, print) => {
                let c = computer(rules, name)?;
                if !c.fingerprints.contains(print) {
                    c.fingerprints.push(*print);
                }
                format!("{name} has this fingerprint in {EDITED} already")
            }
            Self::Session {
                alias,
                computer: of,
                remote_name,
            } => {
                computer(rules, of)?;
                session(rules, alias, of, remote_name)?;
                format!("{EDITED} has the session {alias} with these values already")
            }
            Self::Allow {
                from,
                to,
                types,
                both_ways,
                scope,
            } => {
                let local = local_session(rules, from, to)?.to_owned();
                allow(rules, from, to, types);
                if *both_ways {
                    allow(rules, to, from, types);
                }
                if let Some(note) = scope {
                    rules.scopes.insert(local, note.clone());
                }
                format!("{EDITED} has this rule already")
            }
            Self::Control(rule) => {
                if rule.command.for_session() {
                    local_session(rules, &rule.from, &rule.target)?;
                } else if !rules.is_alias(&rule.from)
                    && rule.target != rules.name.as_str()
                    && !rules.computers.keys().any(|c| c.as_str() == rule.target)
                {
                    return Err(not_registered(&format!(
                        "the computer {} is not registered. To see those that are: cq-bridge computer list",
                        rule.target
                    )));
                }
                if !rules.control.iter().any(|r| same_control(r, rule)) {
                    rules.control.push(rule.clone());
                }
                format!("{EDITED} has this rule already")
            }
            Self::Remove(removal) => {
                removal.check(rules)?;
                removal.take(rules);
                format!(
                    "{} is not in {EDITED}, and what was removed before is saved",
                    removal.what()
                )
            }
        };
        Ok((before == *rules).then_some(same))
    }

    fn notes(&self, rules: &Rules, now: &Files) -> Vec<String> {
        let mut out = Vec::new();
        match self {
            Self::Allow {
                from,
                to,
                types,
                both_ways,
                ..
            } => {
                let mut ways = vec![(from, to)];
                if *both_ways {
                    ways.push((to, from));
                }
                for (from, to) in ways {
                    let back = rules.allow.iter().find(|r| r.from == *to && r.to == *from);
                    if types.contains(&MsgType::Task)
                        && !back.is_some_and(|r| r.types.contains(&MsgType::Result))
                    {
                        out.push(format!(
                            "{to} may not send results to {from}, so it cannot answer. To allow that: cq-bridge allow {to} to {from} --types result"
                        ));
                    }
                    if rules.is_alias(from) && !rules.scopes.contains_key(to) {
                        out.push(format!(
                            "no note is saved about the queue scope of {to} (--scope)"
                        ));
                    }
                }
            }
            Self::Control(rule) => {
                let Control { from, target, .. } = rule;
                let wake = Control {
                    command: Command::Wake,
                    ..rule.clone()
                };
                if rule.command == Command::Stop
                    && !rules.control.iter().any(|r| same_control(r, &wake))
                {
                    out.push(format!(
                        "{from} may not wake {target}. To allow that: cq-bridge allow {from} control wake {target}"
                    ));
                }
                if rule.command.for_session()
                    && rules.is_alias(from)
                    && !rules.scopes.contains_key(target)
                {
                    out.push(format!(
                        "no note is saved about the queue scope of {target}, which goes in [scopes] of {EDITED}"
                    ));
                }
            }
            Self::Remove(Removal::Computer(name)) => out.push(format!(
                "messages, holds and stop flags of {name} may be left in the queue. To see them: cq remote show {name}. To remove them, the owner runs: cq remote clean {name}"
            )),
            _ => {}
        }
        let local = match self {
            Self::Allow { from, to, .. } => [from, to].into_iter().find(|n| !rules.is_alias(n)),
            Self::Control(rule) if rule.command.for_session() => [&rule.from, &rule.target]
                .into_iter()
                .find(|n| !rules.is_alias(n)),
            Self::Control(rule) => Some(&rule.from).filter(|n| !rules.is_alias(n)),
            _ => None,
        };
        if let Some(name) = local.filter(|name| now.reserved.contains(*name)) {
            out.push(format!(
                "{name} is reserved for a remote session, so no session here can use it and the rule has no use"
            ));
        }
        out
    }

    fn next(&self) -> Vec<String> {
        match self {
            Self::Computer(name, _) => vec![format!(
                "add a session of it, for example: cq-bridge session add {name}-admin --computer {name} --remote-name admin"
            )],
            Self::Session { alias, .. } => vec![format!(
                "give it a right, for example: cq-bridge allow {alias} to SESSION --types task"
            )],
            _ => Vec::new(),
        }
    }
}

fn session(
    rules: &mut Rules,
    alias: &str,
    computer: &ComputerName,
    remote_name: &str,
) -> Result<()> {
    if let Some(old) = rules.sessions.get(alias) {
        if old.computer == *computer && old.remote_name == remote_name {
            return Ok(());
        }
        return Err(CqError::refused(format!(
            "the session {alias} is registered already, as {:?} on {}. Nothing was changed. To change it, remove it and add it again",
            old.remote_name, old.computer
        )));
    }
    let root = Root::at(rules.queue_root.path.clone());
    let name = alias.to_owned();
    if !local_aliases(&root, std::iter::once(&name))?.is_empty() {
        return Err(CqError::refused(format!(
            "{alias} is the name of a session on this computer. Nothing was changed. Choose another alias"
        )));
    }
    let new = Session {
        registration: None,
        computer: computer.clone(),
        remote_name: remote_name.to_owned(),
        line: 0,
    };
    rules.sessions.insert(name, new);
    Ok(())
}

/// Which of the two is a session on this computer. The other one is an alias.
fn local_session<'n>(rules: &Rules, from: &'n str, to: &'n str) -> Result<&'n str> {
    match (rules.is_alias(from), rules.is_alias(to)) {
        (true, false) => Ok(to),
        (false, true) => Ok(from),
        (true, true) => Err(CqError::usage(format!(
            "{from} and {to} are both remote sessions. A rule needs one session on this computer"
        ))),
        (false, false) => Err(not_registered(&format!(
            "neither {from} nor {to} is a registered remote session. To see those that are: cq-bridge session list. To add one: cq-bridge session add"
        ))),
    }
}

fn unknown_key(key: &str) -> CqError {
    CqError::usage(format!(
        "{key:?} is not a setting: name, queue_root, listen.port, computers.NAME.port, computers.NAME.allow_from, or computers.NAME.limits. with expire_hours, max_waiting or messages_per_hour"
    ))
}

impl Setting {
    /// The setting `key` with the `value`, or with its default.
    pub fn parse(key: &str, value: Option<&str>) -> Result<Self> {
        let wrong = |rule: String| CqError::usage(format!("{key} {rule}"));
        let no_default = || wrong("has no default, so it needs a value".to_owned());
        let number = |default: u16| match value {
            None => Ok(default),
            Some(v) => v
                .parse()
                .map_err(|_| wrong(format!("must be a whole number, not {v:?}"))),
        };
        let words: Vec<&str> = key.split('.').collect();
        match words.as_slice() {
            ["name"] => {
                let value = value.ok_or_else(no_default)?;
                computer_name(value).map(Self::Name).map_err(wrong)
            }
            ["queue_root"] => {
                let value = value.ok_or_else(no_default)?;
                root_path(Path::new(value)).map(Self::QueueRoot)
            }
            ["listen", "port"] => number(DEFAULT_PORT).map(Self::ListenPort),
            ["computers", name, rest @ ..] => {
                let name = computer_name(name)
                    .map_err(|rule| wrong(format!("has a wrong computer name: it {rule}")))?;
                match rest {
                    ["port"] => Ok(Self::Port(name, number(DEFAULT_PORT)?)),
                    ["allow_from"] => {
                        let nets = value.unwrap_or_default().split(',').map(str::trim);
                        let nets = nets.filter(|n| !n.is_empty()).map(Subnet::parse);
                        let nets = nets.collect::<std::result::Result<_, _>>();
                        Ok(Self::AllowFrom(name, nets.map_err(wrong)?))
                    }
                    ["limits", limit] => {
                        let known = Limit::ALL.into_iter().find(|(word, _)| word == limit);
                        let (_, limit) = known.ok_or_else(|| unknown_key(key))?;
                        let default = *limit.of(&mut Limits::default());
                        Ok(Self::Limit(name, limit, number(default)?))
                    }
                    _ => Err(unknown_key(key)),
                }
            }
            _ => Err(unknown_key(key)),
        }
    }

    fn apply(&self, rules: &mut Rules) -> Result<()> {
        match self {
            Self::Name(name) => rules.name = name.clone(),
            Self::QueueRoot(path) => rules.queue_root.path.clone_from(path),
            Self::ListenPort(port) => rules.listen.port = *port,
            Self::Port(name, port) => computer(rules, name)?.port = *port,
            // The order of those that stay, as the file keeps it.
            Self::AllowFrom(name, nets) => {
                let old = &mut computer(rules, name)?.allow_from;
                old.retain(|n| nets.contains(n));
                for n in nets {
                    if !old.contains(n) {
                        old.push(*n);
                    }
                }
            }
            Self::Limit(name, limit, value) => {
                *limit.of(&mut computer(rules, name)?.limits) = *value;
            }
        }
        Ok(())
    }
}

impl Removal {
    /// In the words of a person, for "… is not in the file".
    fn what(&self) -> String {
        match self {
            Self::Listen(a) => format!("the address {a} in listen"),
            Self::Address(name, a) => format!("the address {a} of {name}"),
            Self::Fingerprint(name, f) => format!("the fingerprint {f} of {name}"),
            Self::Computer(name) => name.to_string(),
            Self::Session(alias) => alias.clone(),
            Self::Allow { from, to, types } => {
                let words: Vec<&str> = types.iter().map(|t| t.as_str()).collect();
                format!("a rule from {from} to {to} for {}", words.join(", "))
            }
            Self::Control(Control {
                from,
                command,
                target,
                ..
            }) => format!("a rule from {from} to {} {target}", command_name(*command)),
        }
    }

    /// What is wrong with taking it out of a `bridge.toml` that can be used.
    fn check(&self, rules: &mut Rules) -> Result<()> {
        let last = |what: &str, how: String| {
            Err(CqError::refused(format!(
                "this is the last {what}, and {EDITED} needs one. Nothing was changed. {how}"
            )))
        };
        match self {
            Self::Listen(a) if rules.listen.addresses == [a.clone()] => {
                last("address in listen", "Add another one first".to_owned())
            }
            Self::Address(name, a) if computer(rules, name)?.addresses == [a.clone()] => last(
                &format!("address of {name}"),
                format!(
                    "Add another one first, or remove the computer: cq-bridge computer remove {name}"
                ),
            ),
            Self::Fingerprint(name, f) => {
                let prints = &computer(rules, name)?.fingerprints;
                if !prints.contains(f) {
                    Err(not_registered(&format!(
                        "{name} does not have the fingerprint {f} in {EDITED}"
                    )))
                } else if prints.len() == 1 {
                    last(
                        &format!("fingerprint of {name}"),
                        format!(
                            "To take all access of {name} away now: cq-bridge computer remove {name}. For a new key: cq-bridge computer key {name} --add FINGERPRINT first"
                        ),
                    )
                } else {
                    Ok(())
                }
            }
            Self::Computer(name) => computer(rules, name).map(|_| ()),
            Self::Session(alias) if !rules.is_alias(alias) => Err(not_registered(&format!(
                "the session {alias} is not registered. To see those that are: cq-bridge session list"
            ))),
            _ => Ok(()),
        }
    }

    /// Take it out of `rules` with everything that names it. Nothing happens
    /// when it is not there: the name of this computer, or of a session here,
    /// is in rules too.
    fn take(&self, rules: &mut Rules) {
        match self {
            Self::Computer(name) if !rules.computers.contains_key(name) => {}
            Self::Session(alias) if !rules.is_alias(alias) => {}
            Self::Listen(a) => rules.listen.addresses.retain(|old| old != a),
            Self::Address(name, a) => {
                if let Some(c) = rules.computers.get_mut(name) {
                    c.addresses.retain(|old| old != a);
                }
            }
            Self::Fingerprint(name, f) => {
                if let Some(c) = rules.computers.get_mut(name) {
                    c.fingerprints.retain(|old| old != f);
                }
            }
            Self::Computer(name) => {
                rules.computers.remove(name);
                let of_it: Vec<String> = rules
                    .sessions
                    .iter()
                    .filter(|(_, s)| s.computer == *name)
                    .map(|(alias, _)| alias.clone())
                    .collect();
                of_it.iter().for_each(|alias| take_session(rules, alias));
                rules
                    .control
                    .retain(|r| r.command.for_session() || r.target != name.as_str());
            }
            Self::Session(alias) => take_session(rules, alias),
            Self::Allow { from, to, types } => {
                for rule in &mut rules.allow {
                    if rule.from == *from && rule.to == *to {
                        rule.types.retain(|t| !types.contains(t));
                    }
                }
                rules.allow.retain(|r| !r.types.is_empty());
            }
            Self::Control(rule) => rules.control.retain(|r| !same_control(r, rule)),
        }
    }
}

fn take_session(rules: &mut Rules, alias: &str) {
    rules.sessions.remove(alias);
    rules.allow.retain(|r| r.from != alias && r.to != alias);
    rules
        .control
        .retain(|r| r.from != alias && !(r.command.for_session() && r.target == alias));
}

#[cfg(test)]
pub(crate) mod tests;
