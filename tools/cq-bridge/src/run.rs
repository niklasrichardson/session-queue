//! `cq-bridge run`: the running bridge (`docs/BRIDGE.md`, sections 2.5, 2.7
//! and 15). Once a second it looks at the rules files, tells the network part
//! what is in force, looks at the outbox, and writes `state.json` when
//! something is new. It takes messages (see `receive`) and sends them (see
//! `send`).

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::thread::sleep;
use std::time::{Duration, Instant, SystemTime};

use cq::bridge::incoming::Replay;
use cq::bridge::names::Aliases;
use cq::bridge::names::is_unused;
use cq::bridge::values::Time;
use cq::bridge::{self, Bridge, Folder, locks};
use cq::error::{CqError, Result, exit};
use cq::root::Root;
use cq::{fsutil, members, platform, timefmt};

use crate::accepted::same_access;
use crate::check;
use crate::doctor::older;
use crate::files::{Accepted, Files, NOTHING_ACCEPTED, root_problems, trouble, unusable};
use crate::folders::{Folders, roots};
use crate::force::in_force;
use crate::keys::{self, KeyFile};
use crate::log::LogFile;
use crate::net::access::Access;
use crate::net::tls::Identity;
use crate::net::{Network, Times};
use crate::prune::Pruner;
use crate::receive::Receiver;
use crate::rules::Rules;
use crate::send::Sender;
use crate::state::{self, State};
use crate::sweep::sweep;
use crate::update::{not_saved, remember, update_again};
use crate::values::Fingerprint;

/// Between two looks at the rules files.
const LOOK: Duration = Duration::from_secs(1);
/// Between two writes of a state that stays the same.
const STATE: Duration = Duration::from_secs(10);
/// Between two clean-ups.
const SWEEP: Duration = Duration::from_secs(60 * 60);
/// Between two looks at Ctrl+C.
const STOP: Duration = Duration::from_millis(50);

/// Run the bridge until Ctrl+C or a stop signal. `own` is the queue root of
/// `cq`, only to keep the settings folder out of it.
pub fn run(settings: &Path, own: Option<&Path>) -> Result<()> {
    platform::install_interrupt_handler()?;
    until_stopped(settings, own)
}

/// `run` without its signal handlers, which stay for the whole process.
fn until_stopped(settings: &Path, own: Option<&Path>) -> Result<()> {
    // Without a key it could never connect, so this needs no look at the
    // rules. It also gives the code for a key that others can read.
    keys::fingerprint(settings, false)?;
    let mut is_waiting = false;
    let mut running = loop {
        match Running::start(settings, own)? {
            Some(running) => break running,
            None if !is_waiting => {
                is_waiting = true;
                say(&format!(
                    "{NOTHING_ACCEPTED}. cq-bridge run waits for the first cq-bridge accept. Ctrl+C ends it."
                ));
            }
            None => {}
        }
        if !wait(LOOK) {
            return Ok(());
        }
    };
    say(&format!(
        "cq-bridge {} runs for the queue in {}. Ctrl+C ends it.",
        env!("CARGO_PKG_VERSION"),
        running.root.path().display()
    ));
    loop {
        running.look();
        if !wait(LOOK) {
            break;
        }
    }
    running.stop(platform::signal_name().unwrap_or("a signal"));
    Ok(())
}

/// A line on the screen. Nobody may be there to read it.
fn say(line: &str) {
    let _ = writeln!(io::stdout(), "{line}");
}

/// False when the bridge should stop.
fn wait(time: Duration) -> bool {
    let until = Instant::now() + time;
    while !platform::interrupted() {
        let left = until.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return true;
        }
        sleep(left.min(STOP));
    }
    false
}

/// What the rules in force can depend on, to see a change.
#[derive(PartialEq)]
struct Seen {
    files: [Option<Vec<u8>>; 4],
    /// `None` for a key that is not there or cannot be used, also because
    /// others have access to it.
    keys: [Option<Fingerprint>; 2],
    /// The inboxes on this computer, each with whether it is unused, and the
    /// names in `members/`. Both decide which names are local sessions.
    inboxes: Option<BTreeMap<String, Option<bool>>>,
    members: Option<BTreeSet<String>>,
    is_ready: bool,
}

impl Seen {
    /// More than any of the files may have.
    const MAX_BYTES: usize = 8 * 1024 * 1024;

    fn read(settings: &Path, root: &Root) -> Self {
        let bridge = Bridge::of(root);
        let files = [
            settings.join(crate::files::EDITED),
            settings.join("state").join("bridge").join("accepted.toml"),
            bridge.names(),
            bridge.remotes(),
        ];
        let key = |name| {
            let key = KeyFile::read(settings, name).ok()??;
            Some(key.fingerprint)
        };
        let inboxes = fsutil::try_folders(&root.path().join("inbox")).ok();
        let with_use = |name: String| {
            let is_unused = is_unused(root, &name).ok();
            (name, is_unused)
        };
        let members = members::all_names(root).ok();
        Self {
            files: files.map(|path| fsutil::read_regular(&path, Self::MAX_BYTES).ok()),
            keys: [keys::CURRENT, keys::NEXT].map(key),
            inboxes: inboxes.map(|names| names.into_iter().map(with_use).collect()),
            members: members.map(|names| names.into_iter().collect()),
            is_ready: root.ready(),
        }
    }
}

/// What the next look does when no file has changed.
#[derive(Clone, Copy, PartialEq)]
enum Next {
    Nothing,
    /// Read the files again, because something else stopped the bridge. It
    /// saves nothing until that is over.
    Read,
    /// Save again what could not be saved.
    Save,
}

/// The bridge of one queue root. It has `bridge.lock` until it is dropped.
struct Running {
    settings: PathBuf,
    own: Option<PathBuf>,
    /// The accepted queue root at the start.
    root: Root,
    bridge: Bridge,
    log: LogFile,
    /// It has the removals that are not saved yet.
    receiver: Arc<Receiver>,
    sender: Arc<Sender>,
    /// These two are before the lock, so that they stop first.
    network: Network,
    /// From the recovery on.
    pruner: Option<Pruner>,
    _lock: File,
    started: Time,
    seen: Option<Seen>,
    next: Next,
    /// Made once for each key.
    identity: Option<Arc<Identity>>,
    in_force: Option<Rules>,
    /// `None` before the first look.
    rules: Option<state::Rules>,
    /// The last one that was written, and when.
    written: Option<(State, Instant)>,
    is_state_failing: bool,
    swept: Option<Instant>,
    /// What the last bridge had left is finished.
    is_recovered: bool,
}

impl Running {
    /// `None` when nothing was ever accepted. Then nothing is written.
    fn start(settings: &Path, own: Option<&Path>) -> Result<Option<Self>> {
        let files = Files::read(settings);
        let accepted = match &files.accepted {
            Accepted::Missing => return Ok(None),
            Accepted::Copy(rules) => rules,
            Accepted::Unusable(problems) => {
                return Err(CqError::new(exit::INVALID, unusable(problems)));
            }
        };
        if let Some(p) = root_problems(accepted, settings).first() {
            let path = accepted.queue_root.path.display();
            return Err(CqError::new(
                exit::INVALID,
                format!("the accepted queue root {path} {}", p.rule),
            ));
        }
        drop(Folders::open(settings, &roots(&files, own))?);
        let root = Root::at(accepted.queue_root.path.clone());
        let bridge = Bridge::of(&root);
        // `make_durable` has `tmp/` too.
        let used = [
            Folder::Locks,
            Folder::Staging,
            Folder::Prepared,
            Folder::Receipts,
            Folder::Held,
            Folder::Limits,
            Folder::Outbox,
            Folder::Sent,
            Folder::Holds,
            Folder::Stops,
        ];
        let folders = used.iter().chain(&[Folder::Tmp]);
        bridge.check_not_redirected(folders.map(|f| bridge.folder(*f)))?;
        bridge.make_durable(&used)?;
        let lock = locks::bridge_again(&bridge)?.ok_or_else(|| {
            CqError::refused(format!(
                "a cq-bridge runs already for the queue in {}",
                root.path().display()
            ))
        })?;
        // With the lock held, the state of an earlier bridge would be that of
        // this one. Nothing that can wait comes before this.
        let removed = fs::remove_file(bridge.state());
        let log = LogFile::of(&bridge);
        let failed = removed
            .err()
            .filter(|e| e.kind() != io::ErrorKind::NotFound);
        if let Some(e) = &failed {
            log.problem("state failed", &e.to_string());
        }
        let receiver = Arc::new(Receiver::new(settings, &root, log.clone()));
        let sender = Arc::new(Sender::new(receiver.clone(), &root, log.clone()));
        let network = Network::start(log.clone(), sender.clone(), Times::default())
            .map_err(|e| CqError::io("start the network part", e))?;
        log.line(&format!(
            "bridge started version={} pid={}",
            env!("CARGO_PKG_VERSION"),
            std::process::id()
        ));
        Ok(Some(Self {
            settings: settings.to_owned(),
            own: own.map(Path::to_owned),
            root,
            bridge,
            log,
            receiver,
            sender,
            network,
            pruner: None,
            _lock: lock,
            started: timefmt::now().into(),
            seen: None,
            next: Next::Nothing,
            identity: None,
            in_force: None,
            rules: None,
            written: None,
            is_state_failing: failed.is_some(),
            swept: None,
            is_recovered: false,
        }))
    }

    /// What the bridge does once a second.
    fn look(&mut self) {
        let seen = Seen::read(&self.settings, &self.root);
        let is_new = self.seen.as_ref() != Some(&seen);
        // A request can find a removal before this does.
        if self.next == Next::Nothing && self.receiver.unsaved().is_some() {
            self.next = Next::Save;
        }
        if is_new || self.next != Next::Nothing {
            // What changes from here on, the next look finds.
            self.seen = Some(seen);
            self.take_rules(is_new || self.next == Next::Save);
        }
        for ready in self.sender.look(self.in_force.as_ref(), &timefmt::now) {
            if ready.is_new {
                self.network.wake(&ready.computer);
            } else {
                self.network.want(&ready.computer);
            }
        }
        self.write_state();
        if self.swept.is_none() {
            self.log_older();
        }
        if self.swept.is_none_or(|at| at.elapsed() >= SWEEP) {
            self.swept = Some(Instant::now());
            // Also when the last try has failed.
            if self.is_recovered && self.pruner.is_none() {
                self.start_pruner();
            }
            let count = sweep(&self.settings, &self.bridge, SystemTime::now());
            if count > 0 {
                self.log
                    .line(&format!("temporary files deleted count={count}"));
            }
            let count = self.sender.delete_old(timefmt::now());
            if count > 0 {
                self.log
                    .line(&format!("sent entries deleted count={count}"));
            }
        }
    }

    /// What an older `cq` has running or has left here, as `doctor` shows it.
    /// It knows no hold, no stop flag and no reserved name.
    fn log_older(&self) {
        match older(&self.root, &Aliases::of(&self.root)) {
            Ok(found) => {
                for older in found {
                    self.log.line(&older.event());
                }
            }
            Err(e) => self.log.problem("watchers not checked", &e.to_string()),
        }
    }

    /// Do the steps of section 2.5, and put the result in force. Without
    /// `is_new` they are done only when the rules can be used again.
    fn take_rules(&mut self, is_new: bool) {
        let mut files = Files::read(&self.settings);
        self.next = Next::Read;
        // Until the end, so no command changes the rules before they are in
        // force.
        let mut lock = None;
        let mut result = files.usable(&self.root);
        // Once, so that no rules come into force without the lock.
        fsutil::step("run.files");
        let key = self.load_key();
        fsutil::step("run.key");
        // Without an overlap there is nothing to save but an old removal.
        // Without `is_new` a key that cannot be used is no reason to write.
        let has_overlap = files.overlap.is_some() && (is_new || (result.is_ok() && key.is_ok()));
        let can_save = has_overlap || self.receiver.unsaved().is_some();
        if can_save {
            let all_roots = roots(&files, self.own.as_deref());
            match Folders::open(&self.settings, &all_roots) {
                Ok(held) => {
                    let mut unsaved = self.receiver.unsaved();
                    let updated =
                        update_again(&self.settings, &held, Some(&self.root), &mut unsaved);
                    let is_unsaved = unsaved.is_some();
                    drop(unsaved);
                    lock = Some(held);
                    match updated {
                        Ok(updated) => {
                            for repair in &updated.repairs {
                                self.log.problem("rules repaired", repair);
                            }
                            files = updated.files;
                            result = files.usable(&self.root);
                            if result.is_ok() {
                                self.next = Next::Nothing;
                            }
                        }
                        // Only a failed write gets better without a change
                        // of a file.
                        Err(e) => {
                            let is_open = e.code == exit::ERROR || is_unsaved;
                            self.next = if is_open { Next::Save } else { Next::Nothing };
                            result = Err(e.message);
                        }
                    }
                }
                Err(e) => {
                    self.next = Next::Save;
                    let mut unsaved = self.receiver.unsaved();
                    remember(&mut files, &mut unsaved);
                    let is_unsaved = unsaved.is_some();
                    let e = if is_unsaved { not_saved(&e) } else { e };
                    result = Err(e.message);
                }
            }
        }
        let result = result.and_then(|rules| match key {
            Ok(()) => Ok(rules),
            Err(why) => {
                self.next = Next::Read;
                Err(why)
            }
        });
        // Before the first connection, and under the rules lock.
        if let (Ok(rules), Some(_)) = (&result, &lock)
            && !self.is_recovered
        {
            self.receiver.recover_all(rules);
            self.is_recovered = true;
            // The pruner starts at the end of this look.
            self.swept = None;
        }
        let (now, problem) = match result {
            Ok(rules) => (Some(rules), None),
            Err(why) => (None, Some(why)),
        };
        let shown = state::Rules {
            rules_problem: files.edited.as_ref().err().map(|p| trouble(p).0),
            accepted_problem: match &files.accepted {
                Accepted::Unusable(problems) => Some(unusable(problems)),
                _ => None,
            },
            problem,
            waiting: check::waiting(&files),
            removal_not_saved: self.receiver.unsaved().is_some(),
        };
        self.put_in_force(now, shown);
    }

    fn start_pruner(&mut self) {
        match Pruner::start(&self.settings, &self.root, self.log.clone()) {
            Ok(pruner) => self.pruner = Some(pruner),
            Err(e) => self.log.problem("receipts not pruned", &e.message),
        }
    }

    /// Make the identity when the key in use is another one.
    fn load_key(&mut self) -> std::result::Result<(), String> {
        let key = match KeyFile::read(&self.settings, keys::CURRENT) {
            Ok(Some(key)) => key,
            Ok(None) => return Err(format!("{} does not exist", keys::CURRENT)),
            Err(e) => return Err(e.message),
        };
        let now = Some(key.fingerprint);
        if self.identity.as_ref().map(|i| i.fingerprint) != now {
            let identity = Identity::new(key)?;
            if self.identity.is_some() {
                let fingerprint = identity.fingerprint;
                self.log
                    .line(&format!("key changed fingerprint={fingerprint}"));
            }
            self.identity = Some(Arc::new(identity));
        }
        Ok(())
    }

    /// Tell the network part, and then the log and the owner, who see
    /// `shown`.
    fn put_in_force(&mut self, now: Option<Rules>, shown: state::Rules) {
        let access = now.as_ref().map(Access::of);
        self.network.apply(access, self.identity.clone());
        let before = std::mem::replace(&mut self.in_force, now);
        let change = change(before.as_ref(), self.in_force.as_ref());
        let is_new = self.rules.as_ref() != Some(&shown);
        if is_new || !matches!(change, "same" | "none") {
            let event = format!("rules changed in-force={change} waiting={}", shown.waiting);
            match &shown.problem {
                Some(why) => self.log.problem(&event, why),
                None => self.log.line(&event),
            }
        }
        if self.rules.as_ref().map(|r| &r.problem) != Some(&shown.problem) {
            match &shown.problem {
                Some(why) => say(&format!(
                    "Nothing is in force: {}.",
                    why.trim_end_matches('.')
                )),
                None => say("The accepted rules are in force."),
            }
        }
        self.rules = Some(shown);
    }

    /// Write `state.json` when it is new or 10 seconds old. Without it the
    /// bridge goes on, and `status` says that it is old.
    fn write_state(&mut self) {
        let (listening, computers) = state::network(self.network.status());
        let replay = bridge::read::<Replay>(&self.bridge.replay()).ok();
        let state = State {
            pid: std::process::id(),
            started: self.started,
            version: env!("CARGO_PKG_VERSION").to_owned(),
            updated: timefmt::now().into(),
            rules: self.rules.clone().unwrap_or_default(),
            replay: replay.map(|r| r.time),
            listening,
            computers,
        };
        if let Some((last, at)) = &self.written
            && last.is_as(&state)
            && at.elapsed() < STATE
        {
            return;
        }
        match state.write(&self.bridge) {
            Ok(()) => {
                self.written = Some((state, Instant::now()));
                self.is_state_failing = false;
            }
            Err(e) => {
                if !self.is_state_failing {
                    self.log.problem("state failed", &e.to_string());
                }
                self.is_state_failing = true;
            }
        }
    }

    /// Close every connection with `stopping`. The lock goes last.
    fn stop(self, why: &str) {
        self.network.stop();
        drop(self.pruner);
        self.log.line(&format!("bridge stopped by={why}"));
    }
}

/// What happened to the rules in force, for the log.
fn change(before: Option<&Rules>, now: Option<&Rules>) -> &'static str {
    match (before, now) {
        (_, None) => "none",
        (None, Some(_)) => "yes",
        (Some(before), Some(now)) if same_access(before, now) => "same",
        (Some(before), Some(now)) if same_access(&in_force(now, before), now) => "reduced",
        _ => "changed",
    }
}

#[cfg(test)]
mod tests;
