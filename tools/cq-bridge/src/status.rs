//! `cq-bridge status` (`docs/BRIDGE.md`, section 15.2): what the running
//! bridge says about itself in `state.json`, and what waits in the queue.
//! It writes nothing.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use cq::bridge::{Bridge, locks};
use cq::error::{Result, exit};
use cq::message::line_text;
use cq::remote::{self, Counts};
use cq::root::Root;
use cq::{platform, timefmt};
use serde::Serialize;

use crate::check;
use crate::files::{Accepted, Files, NOTHING_ACCEPTED, trouble};
use crate::folders::roots;
use crate::state::{Computer, State};
use crate::update::NOT_SAVED;

/// An older state is that of a bridge which hangs or cannot write, in
/// seconds.
const OLD: i64 = 30;
/// Receipt records go after 30 days. A later time than this, in seconds,
/// comes from a clock that jumped.
const RECENT: i64 = 29 * 24 * 3600;
/// The longest text from the state that is shown, in characters.
const TEXT_MAX: usize = 300;

#[derive(Debug, Serialize)]
pub struct Status {
    schema: u32,
    running: bool,
    /// The queue root of the running bridge, or where the next one would run.
    root: Option<String>,
    /// Why the state of a running bridge cannot be trusted.
    problem: Option<String>,
    /// What is wrong with the rules now, when no bridge runs.
    rules_problem: Option<String>,
    /// How many prepared changes wait for `accept`.
    waiting: usize,
    /// Of the running bridge.
    state: Option<State>,
    /// What the queue holds of each computer.
    queue: BTreeMap<String, Counts>,
}

/// Look for a running bridge in the accepted queue root, in the one of
/// `bridge.toml` and in `cq`'s `own`.
pub fn status(settings: &Path, own: Option<&Path>, schema: u32) -> Result<Status> {
    let files = Files::read(settings);
    let all = places(&files, own);
    let mut status = Status {
        schema,
        running: false,
        root: None,
        problem: None,
        rules_problem: match (&files.accepted, &files.edited) {
            (Accepted::Missing, _) => Some(NOTHING_ACCEPTED.to_owned()),
            (_, Err(problems)) => Some(trouble(problems).0),
            (Accepted::Unusable(_), _) => Some("the accepted copy cannot be used".to_owned()),
            _ if files.in_force.is_none() => Some("nothing would be in force".to_owned()),
            _ => None,
        },
        waiting: check::waiting(&files),
        state: None,
        queue: BTreeMap::new(),
    };
    let mut root = all.first().cloned();
    if let Some((at, state)) = find(all)? {
        status.running = true;
        root = Some(at);
        match state {
            Ok(state) => {
                status.problem = old(&state);
                status.rules_problem.clone_from(&state.rules.problem);
                status.waiting = state.rules.waiting;
                status.state = Some(state);
            }
            Err(unknown) => status.problem = Some(unknown.why),
        }
    }
    if let Some(root) = root {
        // A path of `cq` need not be valid Unicode, and JSON must be.
        status.root = Some(root.display().to_string());
        let counts = remote::counts(&Root::at(root));
        let counts = counts.into_iter().map(|(name, c)| (name.to_string(), c));
        status.queue = counts.collect();
    }
    Ok(status)
}

/// The queue roots where a bridge can run, the most likely one first.
pub fn places(files: &Files, own: Option<&Path>) -> Vec<PathBuf> {
    let mut all = roots(files, own);
    if let Accepted::Copy(rules) = &files.accepted {
        all.insert(0, rules.queue_root.path.clone());
    }
    all
}

/// What a running bridge says, or why that is not known.
pub type Said = std::result::Result<State, Unknown>;

/// Why nothing is known from a running bridge.
#[derive(Debug)]
pub struct Unknown {
    pub why: String,
    /// It has written no state yet, as one that has just started.
    pub is_new: bool,
}

/// The first of `places` with a running bridge.
pub fn find(places: Vec<PathBuf>) -> Result<Option<(PathBuf, Said)>> {
    for at in places {
        if let Some(state) = running(&Bridge::of(&Root::at(at.clone())))? {
            return Ok(Some((at, state)));
        }
    }
    Ok(None)
}

/// The state of the bridge that runs there, or why it cannot be read. `None`
/// when none runs. Looking must not make the lock file.
fn running(bridge: &Bridge) -> Result<Option<Said>> {
    // Perhaps `cq remote list` has the lock for a moment, or a bridge that is
    // about to end. A recent state does not show that this is not so. It is
    // read last, because a new bridge removes that of the one before it.
    if !bridge.bridge_lock().exists() || locks::bridge_again(bridge)?.is_some() {
        return Ok(None);
    }
    let unknown = |why: &str, is_new| Unknown {
        why: format!("its state.json {why}"),
        is_new,
    };
    let is_there = bridge.state().symlink_metadata().is_ok();
    let said = State::read(bridge).map_err(|e| unknown(&e, !is_there));
    Ok(Some(said.and_then(|state| {
        // A new bridge that could not remove it, and has written none yet.
        if platform::process_alive(state.pid) == Some(false) {
            return Err(unknown("is from a bridge that has ended", true));
        }
        Ok(state)
    })))
}

/// Why the state is that of a bridge with a problem.
pub fn old(state: &State) -> Option<String> {
    let age = age(state.updated);
    (age > OLD).then(|| {
        format!(
            "its state is from {} ago: it hangs, or it cannot write in the queue root",
            words(age)
        )
    })
}

/// In seconds. A time in the future is new.
pub fn age(time: cq::bridge::values::Time) -> i64 {
    let age = timefmt::now().as_second() - time.get().as_second();
    age.max(0)
}

pub fn words(seconds: i64) -> String {
    match seconds {
        1 => "1 second".to_owned(),
        s if s < 120 => format!("{s} seconds"),
        s if s < 120 * 60 => format!("{} minutes", s / 60),
        s if s < 48 * 3600 => format!("{} hours", s / 3600),
        s => format!("{} days", s / (24 * 3600)),
    }
}

/// Every session can write in the queue root, so a text from the state gets
/// no line of its own.
pub fn safe(text: &str) -> String {
    line_text(text, TEXT_MAX)
}

impl Status {
    pub fn code(&self) -> i32 {
        if self.running {
            exit::OK
        } else {
            exit::NOT_RUNNING
        }
    }

    pub fn text(&self) -> String {
        let mut out = String::new();
        let mut line = |name: &str, text: &str| out.push_str(&format!("{name:<9} {text}\n"));
        match &self.state {
            Some(s) => {
                let started: String = s.started.into();
                let version = safe(&s.version);
                line(
                    "running",
                    &format!("pid {}, cq-bridge {version}, since {started}", s.pid),
                );
            }
            None if self.running => line("running", "nothing else is known"),
            None => match &self.root {
                Some(root) => line("stopped", &format!("no bridge runs for {root}")),
                None => line("stopped", "no bridge runs, and no queue root is known"),
            },
        }
        if let Some(why) = &self.problem {
            line("problem", &safe(why));
        }
        for l in self.state.iter().flat_map(|s| &s.listening) {
            let problem = l.problem.as_ref();
            let problem = problem.map_or_else(String::new, |p| {
                format!(", failed and is tried again: {}", safe(p))
            });
            let address = safe(&l.address);
            line("listening", &format!("{address} port {}{problem}", l.port));
        }
        line("rules", &self.rules());
        if self
            .state
            .as_ref()
            .is_some_and(|s| s.rules.removal_not_saved)
        {
            line("removal", NOT_SAVED);
        }
        let replay = self.state.as_ref().and_then(|s| s.replay);
        if let Some(time) = replay.filter(|t| age(*t) < RECENT) {
            let time = String::from(time);
            line(
                "pruned",
                &format!("up to {time}, so a new message from before that can get unclear"),
            );
        }
        let computers = self.state.iter().flat_map(|s| &s.computers);
        for (name, computer) in computers {
            let counts = self.queue.get(name).cloned().unwrap_or_default();
            line(&safe(name), &contact(computer, &counts));
        }
        out
    }

    fn rules(&self) -> String {
        let is_known = !self.running || self.state.is_some();
        match &self.rules_problem {
            Some(why) if self.running => format!("nothing is in force: {}", safe(why)),
            Some(why) => safe(why),
            None if !is_known => "not known".to_owned(),
            None => match self.waiting {
                0 => "valid, nothing waits".to_owned(),
                1 => "valid, 1 change waits for cq-bridge accept".to_owned(),
                n => format!("valid, {n} changes wait for cq-bridge accept"),
            },
        }
    }
}

fn contact(computer: &Computer, counts: &Counts) -> String {
    let login = computer.last_login.as_ref();
    let is_open = computer.incoming || computer.outgoing;
    let mut parts = vec![
        if is_open {
            "connected"
        } else {
            "not connected"
        }
        .to_owned(),
    ];
    if let Some(login) = login.filter(|_| is_open) {
        parts.push(safe(&login.group));
    }
    parts.push(match computer.last_contact {
        Some(time) => format!("last contact {} ago", words(age(time))),
        None => "no contact since the start".to_owned(),
    });
    if let Some(dial) = computer.last_dial.as_ref().filter(|_| !is_open)
        && let Some(problem) = &dial.problem
    {
        let ago = words(age(dial.time));
        parts.push(format!("dialled {ago} ago: {}", safe(problem)));
    }
    if let Some(login) = login {
        parts.push(format!("clock {:+} s", login.clock_ahead));
    }
    let hold = if counts.hold { "yes" } else { "no" };
    parts.push(format!("waiting {}", counts.waiting));
    parts.push(format!("unclear {}", counts.unclear));
    parts.push(format!("hold {hold}"));
    parts.join(", ")
}

#[cfg(test)]
mod tests;
