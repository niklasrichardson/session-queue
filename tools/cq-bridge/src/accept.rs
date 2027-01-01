//! `cq-bridge accept`: the owner reads what waits, and accepts all of it
//! (`docs/BRIDGE.md`, section 2.6). Nothing else can widen what is in force.
//!
//! What the owner sees is worked out once, without a lock. Before the write
//! it is worked out again under the rules lock, and has to be the same. Until
//! the accepted copy is in its place, each step only takes access away.

use std::collections::BTreeSet;
use std::path::Path;

use cq::ask::{Terminal, expect, expect_to, need};
use cq::bridge::Bridge;
use cq::bridge::history::Stamp;
use cq::bridge::values::{ComputerName, CopyId, Registration};
use cq::error::{CqError, Result, exit};
use cq::fsutil::{self, step_done};
use cq::root::Root;

use crate::accepted::{same_access, write};
use crate::aliases::Known;
use crate::check;
use crate::files::{Accepted, Files, root_problems, trouble};
use crate::folders::{Folders, roots};
use crate::force::{
    Prepared, allow_in_words, control_in_force, control_in_words, in_force, not_in_force,
    prepared_settings, taken_away,
};
use crate::keys;
use crate::rules::{Computer, Control, Limits, MAX_BYTES, Rules};
use crate::update::{Updated, leave, take_over, update};
use crate::values::Fingerprint;

/// What `accept` will do with what it read.
struct Plan {
    files: Files,
    edited: Rules,
    /// What is accepted and still counts. `None`: start from an empty copy.
    base: Option<Rules>,
    /// The overlap of `edited` and `base`: what keeps its registration.
    kept: Option<Rules>,
    /// The copy that the queue follows, when that is not the new one.
    other: Option<CopyId>,
    /// The old queue root is another folder, and follows this copy.
    leaves_old_root: bool,
    /// The accepted copy names another queue root, maybe the same folder.
    new_root: bool,
    /// Everything that the owner reads before the questions.
    text: String,
    changes: usize,
    /// Each one asks a question.
    fingerprints: Vec<(ComputerName, Fingerprint)>,
    takes_over: bool,
}

/// Ask the owner, and make `bridge.toml` the accepted copy. `own` is the queue
/// root that `cq` uses, only to keep the files out of it. Returns what to
/// print.
pub fn run(settings: &Path, own: Option<&Path>, terminal: &mut dyn Terminal) -> Result<String> {
    need(terminal, "cq-bridge accept")?;
    let plan = Plan::read(settings)?;
    if plan.changes == 0 {
        let lock = Folders::open(settings, &roots(&plan.files, own))?;
        let Updated { files, repairs } = update(settings, &lock)?;
        if files.in_force.is_none() || check::waiting(&files) > 0 {
            return Err(changed());
        }
        return Ok(format!("Nothing waits for you.\n{}", notes(&repairs)));
    }
    plan.ask(terminal)?;

    let lock = Folders::open(settings, &roots(&plan.files, own))?;
    let now = Plan::read(settings).map_err(|e| match e.code {
        exit::ERROR => e,
        _ => changed(),
    })?;
    if !now.is_the_same(&plan) {
        return Err(changed());
    }
    now.carry_out(settings, &lock)
}

fn changed() -> CqError {
    CqError::refused(
        "the files changed while you were reading. Nothing was accepted. Run accept again",
    )
}

fn notes(all: &[String]) -> String {
    all.iter()
        .map(|n| format!("Note: {}.\n", plain(n)))
        .collect()
}

/// `text` from a file, as one line that looks like what it is. Only ASCII and
/// accented Latin letters are left as they are. Everything else is shown as
/// its number: it could move the cursor, turn the text around, show nothing,
/// or look like another letter. A space right after a space is one of these,
/// because many of them could push text out of sight.
fn plain(text: &str) -> String {
    let mut out = String::new();
    for c in text.chars() {
        let space = c == ' ' && !out.ends_with(' ');
        let latin = ('\u{c0}'..='\u{24f}').contains(&c) && c.is_alphabetic();
        if c.is_ascii_graphic() || space || latin {
            out.push(c);
        } else {
            out.extend(c.escape_unicode());
        }
    }
    out
}

/// What the history of a queue root says about the accepted copy.
enum Standing {
    /// It is the one that the queue follows, or there is none yet.
    Followed,
    OtherCopy,
    OutOfDate,
}

fn standing(known: &Known, accepted: &Rules) -> Standing {
    if known.check_followed(accepted).is_ok() {
        return Standing::Followed;
    }
    let id = |stamp: &Option<Stamp>| stamp.as_ref().map(|s| s.id.clone());
    if id(&known.history.accepted) == id(&accepted.stamp) {
        Standing::OutOfDate
    } else {
        Standing::OtherCopy
    }
}

/// Also when one of the two is a link, or is written in another way.
fn same_folder(a: &Path, b: &Path) -> bool {
    a == b
        || match (a.canonicalize(), b.canonicalize()) {
            (Ok(a), Ok(b)) => a == b,
            _ => false,
        }
}

/// What still counts of the accepted copy. `removed` has what each queue root
/// knows as removed.
fn without_removed(accepted: &Rules, removed: &[&Known]) -> Rules {
    removed.iter().fold(accepted.clone(), |rules, known| {
        in_force(&rules, &known.without_removed(&rules))
    })
}

/// What `accept` starts from.
#[derive(Default)]
struct Start {
    base: Option<Rules>,
    leaves_old_root: bool,
    /// Why it starts from an empty copy, for the owner.
    empty: Option<String>,
    /// The queue follows a newer copy of this same settings folder.
    own_id: bool,
}

impl Start {
    /// `known` is what the queue root in `bridge.toml` knows.
    fn of(files: &Files, edited: &Rules, known: &Known, settings: &Path) -> Result<Self> {
        const ALL_NEW: &str = "so everything starts from an empty copy: compare every fingerprint again. Messages that wait for a remote session are not sent any more";
        let empty = |why: String| Self {
            empty: Some(format!("{why}, {ALL_NEW}.")),
            ..Self::default()
        };
        let accepted = match &files.accepted {
            Accepted::Copy(accepted) => &**accepted,
            Accepted::Missing => return Ok(Self::default()),
            Accepted::Unusable(problems) => {
                return Ok(empty(format!(
                    "The accepted copy cannot be used ({})",
                    plain(&problems[0].to_string())
                )));
            }
        };
        let out_of_date = |leaves_old_root| Self {
            leaves_old_root,
            own_id: true,
            ..empty(
                "The accepted copy is out of date, and may have what was removed since".to_owned(),
            )
        };
        let old_root = &accepted.queue_root.path;
        if same_folder(old_root, &edited.queue_root.path) {
            return Ok(match standing(known, accepted) {
                Standing::OutOfDate => out_of_date(false),
                Standing::Followed | Standing::OtherCopy => Self {
                    base: Some(without_removed(accepted, &[known])),
                    ..Self::default()
                },
            });
        }
        let old = match root_problems(accepted, settings).first() {
            Some(p) => Err(p.rule.clone()),
            None => match Known::read(&Bridge::of(&Root::at(old_root.clone()))) {
                Ok(old) => Ok(old),
                Err(e) if e.code == exit::REFUSED => Err(e.message),
                Err(e) => return Err(e),
            },
        };
        let old = match old {
            Ok(old) => old,
            Err(why) => {
                return Ok(empty(format!(
                    "The old queue root {} cannot be used ({}). If cq still uses it, it may go on to accept messages for remote sessions, which nobody sends. Nothing shows what was removed there",
                    plain(&old_root.display().to_string()),
                    plain(&why)
                )));
            }
        };
        let there = standing(&old, accepted);
        let leaves_old_root = !matches!(there, Standing::OtherCopy);
        if matches!(there, Standing::OutOfDate)
            || matches!(standing(known, accepted), Standing::OutOfDate)
        {
            return Ok(out_of_date(leaves_old_root));
        }
        Ok(Self {
            base: Some(without_removed(accepted, &[&old, known])),
            leaves_old_root,
            ..Self::default()
        })
    }
}

impl Plan {
    /// Exit 3 when `bridge.toml` or the own key cannot be used. Nobody can
    /// connect without that key.
    fn read(settings: &Path) -> Result<Self> {
        keys::fingerprint(settings, false)?;
        let files = Files::read(settings);
        let edited = match &files.edited {
            Ok(edited) => edited.clone(),
            Err(problems) => {
                let (what, fix) = trouble(problems);
                let message = format!("{}. Nothing was accepted. {fix}", plain(&what));
                return Err(CqError::new(exit::INVALID, message));
            }
        };
        let known = Known::read(&Bridge::of(&Root::at(edited.queue_root.path.clone())))?;
        let start = Start::of(&files, &edited, &known, settings)?;
        let kept = start.base.as_ref().map(|base| in_force(&edited, base));
        let followed = known.history.accepted.as_ref().map(|s| s.id.clone());
        let own = start.base.as_ref().and_then(|b| b.stamp.as_ref());
        let other = followed.filter(|id| own.is_none_or(|own| own.id != *id));
        let mut plan = Self {
            takes_over: other.is_some() && !start.own_id,
            new_root: match &files.accepted {
                Accepted::Copy(a) => a.queue_root.path != edited.queue_root.path,
                _ => false,
            },
            base: start.base,
            kept,
            other,
            leaves_old_root: start.leaves_old_root,
            text: String::new(),
            changes: 0,
            fingerprints: Vec::new(),
            edited,
            files,
        };
        plan.show(start.empty.as_deref(), &known.history.reserved);
        Ok(plan)
    }

    /// The owner has read this, and it would do the same.
    fn is_the_same(&self, shown: &Self) -> bool {
        self.files.edited_bytes == shown.files.edited_bytes
            && self.files.accepted_bytes == shown.files.accepted_bytes
            && self.text == shown.text
            && self.other == shown.other
            && self.leaves_old_root == shown.leaves_old_root
    }

    /// Set the text and what there is to ask.
    fn show(&mut self, empty: Option<&str>, reserved: &BTreeSet<String>) {
        let mut all = Vec::new();
        if self.takes_over {
            all.push(
                "TAKE OVER THE QUEUE: another settings folder manages it, or the accepted copy here was lost and made again.\n   \
                 After this, nothing is in force in the other settings folder. What was removed in this queue stays removed."
                    .to_owned(),
            );
        }
        // Existing computers, whose rights count for something new.
        let mut renewed = BTreeSet::new();
        for change in prepared_settings(&self.edited, self.kept.as_ref()) {
            match &change {
                Prepared::Address(name, _) => {
                    renewed.insert(name.clone());
                }
                Prepared::Fingerprint(name, print) => {
                    renewed.insert(name.clone());
                    self.fingerprints.push((name.clone(), *print));
                }
                Prepared::Computer(name) => {
                    let prints = &self.edited.computers[name].fingerprints;
                    let prints = prints.iter().map(|print| (name.clone(), *print));
                    self.fingerprints.extend(prints);
                }
                Prepared::Own(_) | Prepared::Other(..) | Prepared::Session(..) => {}
            }
            all.push(self.setting(&change));
        }
        for rule in &self.edited.allow {
            let types = not_in_force(rule, self.kept.as_ref());
            if !types.is_empty() {
                all.push(self.rule(&rule.from, &allow_in_words(rule, &types)));
            }
        }
        for rule in &self.edited.control {
            if !control_in_force(rule, self.kept.as_ref()) {
                all.push(self.rule(&rule.from, &control_in_words(rule)));
            }
        }

        let mut out = String::new();
        if let Some(why) = empty {
            out.push_str(&format!("{why}\n\n"));
        }
        self.changes = all.len();
        out.push_str(&match self.changes {
            1 => "1 change waits for you.\n\n".to_owned(),
            n => format!("{n} changes wait for you.\n\n"),
        });
        for (n, change) in (1..).zip(&all) {
            out.push_str(&format!("{n}. {change}\n\n"));
        }
        for name in &renewed {
            out.push_str(&format!(
                "Every rule of {name}. They all count for its new fingerprint or address too:\n{}\n",
                list(&self.rights(name))
            ));
        }
        let removed = match (&self.files.accepted, &self.base) {
            (Accepted::Copy(accepted), Some(_)) => taken_away(accepted, &self.edited),
            _ => Vec::new(),
        };
        if !removed.is_empty() {
            out.push_str(&format!(
                "Removed, and in force already:\n{}\n",
                list(&removed)
            ));
        }
        let notes = check::notes(&self.edited, reserved);
        if !notes.is_empty() {
            out.push_str(&format!("Notes:\n{}\n", list(&notes)));
        }
        self.text = out;
    }

    /// A change of anything but a rule, without its number.
    fn setting(&self, change: &Prepared) -> String {
        match change {
            Prepared::Own(words) => {
                let mut text = format!("NEW SETTING: {}", plain(words));
                let root = words.starts_with("the queue root ");
                if root && self.new_root {
                    text.push_str("\n   Nothing is in force until a running bridge is restarted.");
                }
                if root && self.leaves_old_root {
                    text.push_str(
                        "\n   In the old queue root, every remote session is marked as removed.",
                    );
                }
                text
            }
            Prepared::Other(_, words) => format!("NEW SETTING: {}", plain(words)),
            Prepared::Session(_, words) => {
                let words = words.strip_prefix("new session ").unwrap_or(words);
                format!("NEW SESSION {}", plain(words))
            }
            Prepared::Address(name, a) => format!("NEW ADDRESS of {name}: {a}"),
            Prepared::Fingerprint(name, print) => {
                format!("NEW FINGERPRINT of {name}\n{}", to_compare(name, print))
            }
            Prepared::Computer(name) => new_computer(name, &self.edited.computers[name]),
        }
    }

    fn rule(&self, from: &str, words: &str) -> String {
        let mut text = format!("NEW RULE: {words}.");
        if let Some(session) = self.edited.sessions.get(from) {
            text.push_str(&format!(
                "\n   Anyone who controls {0} can use this rule, because the session name is only what {0} claims.",
                session.computer
            ));
        }
        text
    }

    /// Every rule in `bridge.toml` from or to the computer `name`.
    fn rights(&self, name: &ComputerName) -> Vec<String> {
        let rules = &self.edited;
        let of = |session: &str| {
            let session = rules.sessions.get(session);
            session.is_some_and(|s| s.computer == *name)
        };
        let control = |rule: &&Control| {
            let Control { from, target, .. } = rule;
            of(from) || of(target) || (!rule.command.for_session() && target == name.as_str())
        };
        let allow = rules.allow.iter().filter(|r| of(&r.from) || of(&r.to));
        let mut out: Vec<String> = allow.map(|r| allow_in_words(r, &r.types)).collect();
        out.extend(rules.control.iter().filter(control).map(control_in_words));
        if out.is_empty() {
            out.push("no rule names it".to_owned());
        }
        out
    }

    /// Show everything, and go on only with every right answer. No lock is
    /// held meanwhile.
    fn ask(&self, terminal: &mut dyn Terminal) -> Result<()> {
        let failed = |e| CqError::io("ask in the terminal", e);
        terminal.show(&self.text).map_err(failed)?;
        for (name, print) in &self.fingerprints {
            let several = self.fingerprints.iter().filter(|(n, _)| n == name).count() > 1;
            let which = if several {
                // Its first group.
                format!(" that starts with {}", &print.to_string()[..11])
            } else {
                String::new()
            };
            let question = format!("Did you compare the fingerprint of {name}{which}? ");
            expect(terminal, &question, name.as_str())?;
        }
        let what = match self.changes {
            1 => "accept this change".to_owned(),
            n => format!("accept all {n} changes"),
        };
        expect_to(terminal, "", "accept", &what)
    }

    /// Make the change. `_lock` has the rules lock.
    fn carry_out(self, settings: &Path, lock: &Folders) -> Result<String> {
        if self.leaves_old_root
            && let Accepted::Copy(accepted) = &self.files.accepted
        {
            leave(&accepted.queue_root.path)?;
        }
        // cq remote clean was faster, or the old queue root is the same folder
        // and that was not seen. What is removed now has to be shown as new.
        let root = &self.edited.queue_root.path;
        let known = Known::read(&Bridge::of(&Root::at(root.clone())))?;
        if let Some(kept) = &self.kept
            && !same_access(&without_removed(kept, &[&known]), kept)
        {
            return Err(changed());
        }
        let new = self.new_copy()?;
        let stamp = new.stamp.clone().expect("it has one");
        self.save(&new)?;
        step_done("accept.saved");
        if let Some(other) = &self.other {
            take_over(root, other, &stamp)?;
        }
        let Updated { files, repairs } = update(settings, lock).map_err(|e| {
            CqError::new(
                e.code,
                format!("the new rules are accepted and saved, but: {}. Nothing is in force until that works. Then run accept again", e.message),
            )
        })?;
        let changes = match self.changes {
            1 => "1 change is".to_owned(),
            n => format!("{n} changes are"),
        };
        let mut out = format!("{changes} accepted.\n");
        let as_accepted = |f: &Rules| same_access(f, &new);
        if !files.in_force.as_ref().is_some_and(as_accepted) {
            out.push_str("But something else was changed at the same time, so not all of it is in force. To see what is: cq-bridge check\n");
        } else if self.new_root {
            out.push_str("The queue root is another one now. If a bridge runs, restart it: until then nothing is in force.\n");
        } else {
            out.push_str("In force now. A running bridge uses it at once.\n");
        }
        Ok(out + &notes(&repairs))
    }

    /// `bridge.toml` with a stamp, and a registration for everything.
    fn new_copy(&self) -> Result<Rules> {
        let mut new = self.edited.clone();
        let old = self.base.as_ref().and_then(|b| b.stamp.as_ref());
        new.stamp = Some(old.map_or_else(Stamp::first, |s| Ok(s.next()))?);
        for (name, c) in &mut new.computers {
            let kept = self.kept.as_ref().and_then(|k| k.computers.get(name));
            c.registration = match kept {
                Some(kept) => kept.registration.clone(),
                None => Some(Registration::new_computer()?),
            };
        }
        for (alias, s) in &mut new.sessions {
            let kept = self.kept.as_ref().and_then(|k| k.sessions.get(alias));
            s.registration = match kept {
                Some(kept) => kept.registration.clone(),
                None => {
                    let computer = new.computers[&s.computer].registration.as_ref();
                    Some(computer.expect("it was set above").new_session()?)
                }
            };
        }
        Ok(new)
    }

    /// Write the new accepted copy, and after an error say which of the two
    /// is there.
    fn save(&self, new: &Rules) -> Result<()> {
        let path = &self.files.accepted_path;
        let Err(e) = write(path, new) else {
            return Ok(());
        };
        let now = fsutil::read_regular(path, MAX_BYTES).unwrap_or_default();
        let result = if now == self.files.accepted_bytes {
            if self.leaves_old_root {
                "Nothing was accepted, and the remote sessions in the old queue root are marked as removed already, so nothing is in force. Run accept again"
            } else {
                "Nothing was accepted. Run accept again"
            }
        } else {
            "The new rules are in the file, but nothing shows that they are saved. Run accept again, which saves them"
        };
        Err(CqError::error(format!(
            "write {}: {e}. {result}",
            path.display()
        )))
    }
}

fn list(lines: &[String]) -> String {
    let lines = lines.iter().map(|l| format!("- {}.\n", plain(l)));
    lines.collect()
}

fn to_compare(name: &ComputerName, print: &Fingerprint) -> String {
    let lines = print.on_two_lines().replace('\n', "\n                   ");
    format!(
        "     Fingerprint:  {lines}\n   \
         On {name}, run: cq-bridge fingerprint\n   \
         Compare all 16 groups. If one group differs, press Ctrl+C."
    )
}

/// With everything that is not the default, so that nothing is accepted
/// unseen.
fn new_computer(name: &ComputerName, c: &Computer) -> String {
    let Computer {
        registration: _,
        addresses,
        allow_from,
        port,
        fingerprints,
        limits,
    } = c;
    let mut lines = vec![format!("NEW COMPUTER {name}")];
    for a in addresses {
        lines.push(format!("     Address:      {a} port {port}"));
    }
    for n in allow_from {
        lines.push(format!("     May connect from {n}"));
    }
    if *limits != Limits::default() {
        let Limits {
            expire_hours,
            max_waiting,
            messages_per_hour,
        } = limits;
        lines.push(format!(
            "     Limits:       expire_hours = {expire_hours}, max_waiting = {max_waiting}, messages_per_hour = {messages_per_hour}"
        ));
    }
    lines.extend(fingerprints.iter().map(|print| to_compare(name, print)));
    lines.join("\n")
}

#[cfg(test)]
mod tests;
