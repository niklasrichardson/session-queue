//! `cq watch`: print one `CQ-NEW` line per new message in an inbox.
//!
//! Runs under a Claude Code Monitor, which wakes the session on each line.
//! One watcher per name, held by an OS file lock. The watcher exits on its
//! own before the Monitor's 30-minute cap, so an expired Monitor does not
//! leave a long-lived orphan behind; `--takeover` replaces one sooner.
//! With a session key, the watcher also records which Claude Code session
//! owns the name (see `members`).
//!
//! While `sleep/<name>` exists, the watcher prints `CQ-SLEEP` and exits 7
//! (see `sleep`). As a backup to the sender's own wake, a coordinator's
//! watcher also prints one `CQ-WAKE` line per message that has waited
//! `WAKE_AFTER` for a sleeping name, and never claims or moves it.
//!
//! A coordinator's watcher also prints one `CQ-OVERDUE` line per task that
//! has become overdue in any inbox (see `overdue`). A task is written to
//! `heartbeat/<name>.overdue` once its line has been delivered, so a
//! restarted watcher does not report it again; a line lost in a failed post
//! is reported again. It never moves the tasks.
//!
//! A coordinator's watcher also prints `CQ-LOCK-ORPHAN` and `CQ-LOCK-STALE`
//! once per take of a lock that is orphaned or stale (see `lock`), and logs
//! each to `locks.log`. Reported takes are kept in
//! `heartbeat/<name>.lock-alerts` as overdue tasks are. It never breaks a
//! lock.
//!
//! A watcher whose name is listed in `idle-alerts` also checks the turn end
//! that `cq turn-end` records, and sends the idle alert when the session
//! stays idle (see `idle::IdleCheck`). It prints nothing for this. Each
//! line it delivers wakes the session, so a turn end recorded before the
//! last delivery is dropped.
//!
//! With `--to-inbox` (experimental), the lines go into the session's own
//! Claude Code inbox instead of stdout (see `inbox`), and the watcher has no
//! default time limit. `--to-codex` instead wakes a Codex chat with
//! `codex queue` (see `codex`), and `--to-agy` wakes an Antigravity CLI
//! conversation with one `agy` turn per batch (see `agy`).
//!
//! Before its pid file, each run writes `heartbeat/<name>.watcher` with its
//! version and, with `--to-inbox`, the inbox address and a hash of the token
//! it posts with (see `record`).
//!
//! Each run that takes the lock writes one line to `watch-exits.log` when
//! it ends, and one for a predecessor that ended without writing its own
//! (see `exitlog`).
//!
//! There is no parent-process check. Under Git Bash the parent of `cq.exe`
//! is a forked bash whose lifetime Cygwin controls, not the Monitor, and the
//! check was the only path that could end a watcher with exit 0 and no
//! output while its Monitor still ran.

use std::collections::{HashMap, HashSet};
use std::fs::{self, File, TryLockError};
use std::io::{self, Write};
use std::path::Path;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::thread::sleep;
use std::time::{Duration, Instant, SystemTime};

use notify::{RecommendedWatcher, RecursiveMode, Watcher};

use crate::bridge::names::{check_owned, make_session};
use crate::bridge::{Bridge, Folder};
use crate::done;
use crate::error::{CqError, Result, exit};
use crate::exitlog::{self, Exit};
use crate::fsutil;
use crate::idle;
use crate::lock;
use crate::members;
use crate::message::{EVENT_SUBJECT_MAX, event_text, header};
use crate::names::is_valid_id;
use crate::overdue;
use crate::pause;
use crate::platform;
use crate::record::{self, Record};
use crate::root::{Root, message_file};
use crate::sleep;
use crate::timefmt::{self, local_hhmm, rfc3339};

pub const DEFAULT_MAX_SECONDS: u64 = 1790;
pub const DEFAULT_RESCAN_SECONDS: u64 = 60;
const HEARTBEAT_EVERY: Duration = Duration::from_secs(30);
/// A heartbeat this many seconds old or older means the watcher is gone:
/// three missed beats.
pub const ALIVE_SECS: i64 = 90;
const PRUNE_EVERY: Duration = Duration::from_secs(3600);
/// Rescan interval when file-system events are not available.
const FALLBACK_RESCAN: Duration = Duration::from_secs(5);
/// How often the loop checks the clock and for a pause.
const TICK: Duration = Duration::from_millis(250);
/// How long `--takeover` waits for the old watcher to release the lock.
const TAKEOVER_WAIT: Duration = Duration::from_secs(5);
/// The kind of a coordinator's line for a message that waits for a
/// sleeping name.
pub const WAKE: &str = "CQ-WAKE";
/// How often a coordinator's watcher scans the inboxes of sleeping names.
const WAKE_SCAN_EVERY: Duration = Duration::from_secs(1);
/// A coordinator's watcher reports a message for a sleeping name once it
/// has been in the inbox this long (by the file's modified time), which
/// gives the sender time to wake the name itself.
pub const WAKE_AFTER: Duration = Duration::from_secs(120);
/// How often a coordinator's watcher looks for newly overdue tasks.
const OVERDUE_SCAN_EVERY: Duration = Duration::from_secs(30);
/// How often a coordinator's watcher looks for orphaned and stale locks.
const LOCK_SCAN_EVERY: Duration = Duration::from_secs(15);
/// How often the watcher checks the turn end recorded by `cq turn-end`.
const IDLE_CHECK_EVERY: Duration = Duration::from_secs(5);
/// The reason a caught signal gives. The signal's name follows it.
const SIGNAL_REASON: &str = "stopped by a signal";

/// How a watcher run ended without an error.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ended {
    /// `--max-seconds`, stdout closed, or (with `--to-inbox` or
    /// `--to-codex` or `--to-agy`) a signal: the session re-arms.
    Normal,
    /// The name is asleep: exit 7, and the session does not re-arm.
    Asleep,
}

#[derive(Debug, Clone)]
pub struct WatchOptions {
    pub name: String,
    pub takeover: bool,
    /// Stop after this many seconds. `None` runs until another reason
    /// stops the watcher (`--to-inbox`, `--to-codex`, `--to-agy`).
    pub max_seconds: Option<u64>,
    /// Full rescan interval. 60 seconds; shorter in tests.
    pub rescan: Duration,
    /// File-system events through `notify`. Off in tests that check the
    /// rescan on its own.
    pub fs_events: bool,
    /// The Claude Code session to record as the owner of the name. `None`
    /// records nothing.
    pub member_key: Option<String>,
    /// Where the lines go, recorded in the session's `members/` record, so
    /// that `cq session-start` does not ask for a Monitor after `/clear`.
    pub mode: members::Mode,
    /// Send the idle alert this long after a turn end with no change to the
    /// transcript (`--idle-after`).
    pub idle_after: Duration,
    /// The least time between two idle alerts (`--idle-every`).
    pub idle_every: Duration,
    /// Where `--to-inbox` posts, for the watcher record. `None` records no
    /// target.
    pub target: Option<record::Target>,
    /// `--to-agy-session`: what the watcher wakes, for the record. Such a
    /// watcher keeps running while asleep (its sink then claims and wakes
    /// nothing), and reads no setting from the environment.
    pub session: Option<record::SessionTarget>,
}

impl WatchOptions {
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            takeover: false,
            max_seconds: Some(DEFAULT_MAX_SECONDS),
            rescan: Duration::from_secs(DEFAULT_RESCAN_SECONDS),
            fs_events: true,
            member_key: None,
            mode: members::Mode::Monitor,
            idle_after: idle::DEFAULT_IDLE_AFTER,
            idle_every: idle::DEFAULT_EVERY,
            target: None,
            session: None,
        }
    }
}

/// Where a watcher's event lines go: stdout under a Monitor (`Lines`), the
/// session's own Claude Code inbox (`inbox::Inbox`), a Codex chat
/// (`codex::CodexQueue`), or an Antigravity CLI conversation
/// (`agy::AgyTurn`).
pub trait Sink {
    /// Deliver one event line (without its newline), or hold it back.
    fn line(&mut self, line: &str) -> io::Result<()>;
    /// False for a kind of event line (its first word, such as
    /// `CQ-OVERDUE`) that `line` drops by design. The watcher makes no such
    /// lines, so it never records a dropped line as delivered.
    fn accepts(&self, _kind: &str) -> bool {
        true
    }
    /// Called on every tick of the loop, to deliver lines held back.
    fn tick(&mut self) -> io::Result<()> {
        Ok(())
    }
    /// Called instead of `tick` while nobody can tell whether the name is
    /// asleep: deliver and start nothing, but look after what already runs.
    fn rest(&mut self) -> io::Result<()> {
        Ok(())
    }
    /// True while a line given to `line` waits to be delivered. A line the
    /// sink drops by design is not held.
    fn holding(&self) -> bool {
        false
    }
    /// Called before `stopped` when a normal stop finds the name asleep, or
    /// cannot tell: drop what is held back, and begin nothing for it later.
    /// The messages wait in the queue for the next watcher. True when
    /// nothing was dropped.
    fn forget(&mut self) -> bool {
        true
    }
    /// The watcher is stopping without an error: deliver what is held back
    /// and, where someone can act on it, say why. True when every line given
    /// to `line` has been delivered, or dropped by design.
    fn stopped(&mut self, _reason: &str, _ended: Ended) -> bool {
        true
    }
    /// A failed `line` or `tick`: `Ok` with the reason for a normal stop,
    /// or the error the watcher exits with.
    fn failed(&mut self, e: io::Error) -> Result<String>;
}

/// stdout under a Monitor: one line per event, flushed at once.
pub struct Lines<W: Write>(pub W);

impl<W: Write> Sink for Lines<W> {
    fn line(&mut self, line: &str) -> io::Result<()> {
        writeln!(self.0, "{line}")?;
        self.0.flush()
    }

    fn failed(&mut self, e: io::Error) -> Result<String> {
        // Nobody reads the output any more.
        Ok(format!("stdout can no longer be written ({e})"))
    }
}

/// Run the watcher until `--max-seconds`, until `out` fails, or until the
/// name is asleep. Each of these prints one line to stderr saying why, so
/// an exit is never silent. With `--to-inbox`, `--to-codex` or `--to-agy`,
/// a signal also stops it.
pub fn watch(root: &Root, opts: &WatchOptions, out: &mut impl Sink) -> Result<Ended> {
    let name = opts.name.as_str();
    check_owned(root, "--as", name)?;
    // Asleep at start: take no lock and record nothing. A session-mode
    // watcher cannot be restarted from outside, so it runs on, asleep. When
    // nobody can tell, the loop looks again.
    let stays = opts.session.is_some();
    if !stays && let Ok(Some(rec)) = sleep::look(root, name) {
        say_asleep(out, &rec);
        out.stopped("asleep", Ended::Asleep);
        let _ = writeln!(io::stderr(), "cq watch: exiting: asleep");
        return Ok(Ended::Asleep);
    }
    make_session(root, "--as", name)?;
    // Read before the lock, so a bad setting exits 64 with nothing to undo.
    let coordinator = sleep::is_coordinator(root, name);
    let overdue_limits = match (coordinator, stays) {
        (false, _) => None,
        (true, false) => Some(overdue::Limits::from_env()?),
        (true, true) => Some(overdue::Limits::default()),
    };
    let lock_stale = match (coordinator, stays) {
        (false, _) => None,
        (true, false) => Some(lock::stale_after_from_env()?),
        (true, true) => Some(Duration::from_secs(lock::DEFAULT_STALE_MINUTES * 60)),
    };
    let started = Instant::now();
    let deadline = opts.max_seconds.map(|s| started + Duration::from_secs(s));

    let (_lock, took_over) = take_lock(root, name, opts.takeover)?;
    let pid = std::process::id();
    let exits = exitlog::Guard::arm(root, name, opts.mode);
    let predecessor = Predecessor::read(root, name, pid, took_over);
    // Before the pid file, so a reader that finds this PID finds its record.
    // Without it, session-start asks for a restart, so a failure only costs
    // one.
    let mut record = Record::this_process(opts.target.clone());
    record.session = opts.session.clone();
    if let Err(e) = record.write_or_remove(root, name) {
        eprintln!("cq watch: could not record the watcher for {name}: {e}");
    }
    let pid_file = root.pid_file(name);
    if let Err(e) = fsutil::write_atomic(&root.tmp(), &pid_file, format!("{pid}\n").as_bytes()) {
        let e = CqError::io(format!("write {}", pid_file.display()), e);
        exits.finish(e.code, None, &format!("error: {e}"));
        return Err(e);
    }
    // After the pid file, which a `--takeover` that starts meanwhile needs
    // to find this watcher: this line can wait seconds for the log's lock.
    if let Some(p) = predecessor {
        p.log(root, name);
    }
    if let Some(key) = &opts.member_key {
        // The queue still works without the record; only a rejoin after
        // `/clear` needs it.
        if let Err(e) = members::record(root, key, name, opts.mode) {
            eprintln!("cq watch: could not record the session for {name}: {e}");
        }
    }

    let inbox = root.inbox(name);
    let (_fs_watcher, mut events, mut rescan) = if opts.fs_events {
        match start_fs_events(&inbox) {
            Ok((w, rx)) => (Some(w), Some(rx), opts.rescan),
            Err(e) => {
                eprintln!(
                    "cq watch: file-system events unavailable ({e}); rescanning every {}s",
                    FALLBACK_RESCAN.as_secs()
                );
                (None, None, opts.rescan.min(FALLBACK_RESCAN))
            }
        }
    } else {
        (None, None, opts.rescan)
    };

    let mut announced: HashMap<String, Option<SystemTime>> = HashMap::new();
    let mut pending = true; // the start scan
    let mut was_paused = false;
    let mut blind = false;
    let mut next_rescan = started + rescan;
    let mut next_heartbeat = started;
    let mut next_prune = started;
    let mut woken: HashSet<String> = HashSet::new();
    let mut next_wake_scan = started;
    let mut reported = if coordinator {
        read_marker(&root.overdue_marker(name), is_valid_id)
    } else {
        HashSet::new()
    };
    // What `heartbeat/<name>.overdue` holds: only tasks whose line the sink
    // has delivered, so a line lost in a failed post is reported again.
    let mut saved = reported.clone();
    let mut next_overdue_scan = started;
    // The same for orphaned and stale locks, in `<name>.lock-alerts`.
    let mut lock_alerts = if coordinator {
        read_marker(&root.lock_alerts(name), lock::is_alert_key)
    } else {
        HashSet::new()
    };
    let mut lock_alerts_saved = lock_alerts.clone();
    // Takes logged but not delivered, because the sink drops lock lines.
    let mut lock_logged = HashSet::new();
    let mut next_lock_scan = started;
    let mut idle_check = idle::IdleCheck::default();
    let mut next_idle_check = started;
    let mut out = Counted {
        inner: out,
        delivered: None,
    };
    let out = &mut out;

    let end = loop {
        let now = Instant::now();
        if let (Some(d), Some(s)) = (deadline, opts.max_seconds)
            && now >= d
        {
            break Ok((format!("--max-seconds {s} reached"), Ended::Normal));
        }
        if platform::interrupted() {
            let reason = match platform::signal_name() {
                Some(sig) => format!("{SIGNAL_REASON} ({sig})"),
                None => SIGNAL_REASON.to_owned(),
            };
            break Ok((reason, Ended::Normal));
        }
        match sleep::look(root, name) {
            Ok(Some(rec)) if !stays => {
                say_asleep(out, &rec);
                break Ok(("asleep".to_owned(), Ended::Asleep));
            }
            Ok(_) => blind = false,
            // The look failed, which is not a flag: hold everything, as for
            // a pause, and look again on the next tick. Said once, as the
            // session may pay for each line.
            Err(e) => {
                if !blind {
                    let _ = writeln!(
                        io::stderr(),
                        "cq watch: cannot tell whether {name} is asleep ({}: {e}); delivering nothing until that works, looking again on every tick",
                        Bridge::of(root).folder(Folder::Stops).display()
                    );
                }
                blind = true;
            }
        }
        if now >= next_heartbeat {
            heartbeat(root, name);
            next_heartbeat = now + HEARTBEAT_EVERY;
        }
        if now >= next_prune {
            done::prune(root, name);
            next_prune = now + PRUNE_EVERY;
        }
        if now >= next_rescan {
            pending = true;
            next_rescan = now + rescan;
        }

        let paused = blind || pause::is_paused(root);
        if was_paused && !paused {
            pending = true;
        }
        was_paused = paused;
        if pending && !paused {
            match scan(root, name, &mut announced, out) {
                Ok(listed) => pending = !listed,
                Err(e) => break out.failed(e).map(|r| (r, Ended::Normal)),
            }
        }
        if coordinator && !paused && now >= next_wake_scan {
            next_wake_scan = now + WAKE_SCAN_EVERY;
            if let Err(e) = wake_scan(root, name, &mut woken, out) {
                break out.failed(e).map(|r| (r, Ended::Normal));
            }
        }
        if let Some(limits) = &overdue_limits
            && !paused
            && now >= next_overdue_scan
        {
            next_overdue_scan = now + OVERDUE_SCAN_EVERY;
            if let Err(e) = overdue_scan(root, limits, &mut reported, out) {
                break out.failed(e).map(|r| (r, Ended::Normal));
            }
        }
        if let Some(stale_after) = lock_stale
            && !paused
            && now >= next_lock_scan
        {
            next_lock_scan = now + LOCK_SCAN_EVERY;
            if let Err(e) = lock_scan(
                root,
                name,
                stale_after,
                &mut lock_alerts,
                &mut lock_logged,
                out,
            ) {
                break out.failed(e).map(|r| (r, Ended::Normal));
            }
        }
        if let Err(e) = if blind { out.rest() } else { out.tick() } {
            break out.failed(e).map(|r| (r, Ended::Normal));
        }
        if let Some(at) = out.delivered.take() {
            idle_check.delivered(at);
        }
        // A held line wakes the session once it is posted: no alert first.
        if !paused && !out.holding() && now >= next_idle_check {
            next_idle_check = now + IDLE_CHECK_EVERY;
            idle_check.run(root, name, opts.idle_after, opts.idle_every);
        }
        if reported != saved && !out.holding() {
            save_marker(root, &root.overdue_marker(name), &reported);
            saved = reported.clone();
        }
        if lock_alerts != lock_alerts_saved && !out.holding() {
            save_marker(root, &root.lock_alerts(name), &lock_alerts);
            lock_alerts_saved = lock_alerts.clone();
        }

        let wait = deadline.map_or(TICK, |d| {
            TICK.min(d.saturating_duration_since(Instant::now()))
        });
        let stopped = match &events {
            Some(rx) => match rx.recv_timeout(wait) {
                Ok(()) => {
                    pending = true;
                    while rx.try_recv().is_ok() {}
                    false
                }
                Err(RecvTimeoutError::Timeout) => false,
                Err(RecvTimeoutError::Disconnected) => true,
            },
            None => {
                sleep(wait);
                false
            }
        };
        if stopped {
            eprintln!(
                "cq watch: file-system events stopped; rescanning every {}s",
                FALLBACK_RESCAN.as_secs()
            );
            events = None;
            rescan = rescan.min(FALLBACK_RESCAN);
            next_rescan = next_rescan.min(Instant::now() + rescan);
        }
    };

    // `finish` removes the pid file once the exit line is written, and
    // leaves it to a watcher that took over. A line it could not write
    // leaves the pid file, so the next start logs this exit.
    let (mut reason, mut ended) = match end {
        Ok(v) => v,
        Err(e) => {
            exits.finish(e.code, None, &format!("error: {e}"));
            return Err(e);
        }
    };
    // The loop stops before it looks for a sleep, and lines can be held from
    // the time before it. So look again before the last ones go out. A failed
    // look is not a flag: the stop stays a normal one.
    let mut dropped = false;
    if ended == Ended::Normal && !stays {
        let look = sleep::look(root, name);
        if !matches!(look, Ok(None)) {
            dropped = !out.forget();
        }
        if let Ok(Some(rec)) = look {
            say_asleep(out, &rec);
            (reason, ended) = ("asleep".to_owned(), Ended::Asleep);
        }
    }
    let code = match ended {
        Ended::Normal => exit::OK,
        Ended::Asleep => exit::ASLEEP,
    };
    let signal = reason
        .starts_with(SIGNAL_REASON)
        .then(platform::signal_name)
        .flatten();
    // The last lines go out only now; save them once they are delivered.
    // Dropped ones are not saved, so the next watcher reports them again.
    if out.stopped(&reason, ended) && !dropped {
        if reported != saved {
            save_marker(root, &root.overdue_marker(name), &reported);
        }
        if lock_alerts != lock_alerts_saved {
            save_marker(root, &root.lock_alerts(name), &lock_alerts);
        }
    }
    // After `stopped`, which can take seconds of retries: until then the
    // pid file stays, so `cq status` and `--takeover` find this watcher. One
    // stopped meanwhile is logged by the watcher that took over.
    exits.finish(code, signal, &reason);
    // Ignore a failed write: stderr may be the same closed pipe as stdout.
    let _ = writeln!(io::stderr(), "cq watch: exiting: {reason}");
    Ok(ended)
}

/// A sink that records when it last delivered lines, so the idle check
/// can drop a turn end recorded before a line woke the session. A sink
/// that holds lines delivers them when a tick leaves it holding none; one
/// that holds none (stdout) delivers each line at once. A line a sink
/// drops by design counts too, which can only stop an alert. The time is
/// taken before the call: the session may wake and end a new turn before
/// the call returns, and that turn end must not look older than the
/// delivery.
struct Counted<'a, S: Sink> {
    inner: &'a mut S,
    delivered: Option<SystemTime>,
}

impl<S: Sink> Counted<'_, S> {
    /// Run a `tick` or `rest` that may deliver held lines.
    fn timed(&mut self, tick: impl FnOnce(&mut S) -> io::Result<()>) -> io::Result<()> {
        let held = self.inner.holding();
        let at = SystemTime::now();
        tick(self.inner)?;
        if held && !self.inner.holding() {
            self.delivered = Some(at);
        }
        Ok(())
    }
}

impl<S: Sink> Sink for Counted<'_, S> {
    fn line(&mut self, line: &str) -> io::Result<()> {
        let at = SystemTime::now();
        self.inner.line(line)?;
        if !self.inner.holding() {
            self.delivered = Some(at);
        }
        Ok(())
    }
    fn accepts(&self, kind: &str) -> bool {
        self.inner.accepts(kind)
    }
    fn tick(&mut self) -> io::Result<()> {
        self.timed(S::tick)
    }
    fn rest(&mut self) -> io::Result<()> {
        self.timed(S::rest)
    }
    fn holding(&self) -> bool {
        self.inner.holding()
    }
    fn forget(&mut self) -> bool {
        self.inner.forget()
    }
    fn stopped(&mut self, reason: &str, ended: Ended) -> bool {
        self.inner.stopped(reason, ended)
    }
    fn failed(&mut self, e: io::Error) -> Result<String> {
        self.inner.failed(e)
    }
}

/// Deliver the `CQ-SLEEP` line. A failed write is ignored: the watcher
/// exits either way.
fn say_asleep(out: &mut impl Sink, rec: &sleep::Sleep) {
    let _ = out.line(&format!("CQ-SLEEP {}", rec.describe()));
}

/// Take the exclusive lock on `heartbeat/<name>.lock`. The OS releases it
/// when the process exits, however it exits. The flag is true when the lock
/// was held and `takeover` stopped its holder.
pub(crate) fn take_lock(root: &Root, name: &str, takeover: bool) -> Result<(File, bool)> {
    let path = root.lock_file(name);
    let file = fsutil::open_lock_file(&path)
        .map_err(|e| CqError::io(format!("open {}", path.display()), e))?;
    match file.try_lock() {
        Ok(()) => return Ok((file, false)),
        Err(TryLockError::WouldBlock) => {}
        Err(TryLockError::Error(e)) => {
            return Err(CqError::io(format!("lock {}", path.display()), e));
        }
    }

    let old = read_pid(root, name);
    let old_text = old.map_or_else(|| "unknown process".to_owned(), |p| format!("process {p}"));
    if !takeover {
        return Err(CqError::refused(format!(
            "a watcher or dispatcher for {name} is already running ({old_text}); use --takeover to replace it"
        )));
    }
    // The holder may not have written its pid file yet when it was read,
    // so read it again while waiting, and stop each new process it names.
    // A process that may not be stopped (another program with a reused ID)
    // is reported only if the lock is still held at the end.
    let me = std::process::id();
    let mut tried = None;
    let mut refused = None;
    let started = Instant::now();
    let mut until = started + TAKEOVER_WAIT;
    loop {
        if let Some(p) = read_pid(root, name).filter(|p| *p != me && tried != Some(*p)) {
            // A record that names another process belongs to a holder that
            // has not written its pid file yet: `p` is a dead watcher's ID,
            // maybe reused. Read again on the next pass. Without a record
            // (an older `cq`), only the name is checked.
            match Record::read(root, name) {
                Some(r) if r.pid != p => {}
                record => {
                    tried = Some(p);
                    let recorded = record.and_then(|r| r.started);
                    if let Err(e) = platform::terminate(p, recorded) {
                        refused = Some(e);
                    }
                    // `terminate` can take up to 5 seconds and, on Unix,
                    // returns right after SIGKILL without waiting for the
                    // exit. The wait for the lock starts after it (#138).
                    until = Instant::now() + TAKEOVER_WAIT;
                }
            }
        }
        match file.try_lock() {
            Ok(()) => return Ok((file, true)),
            Err(TryLockError::WouldBlock) if Instant::now() < until => {
                sleep(Duration::from_millis(100));
            }
            Err(TryLockError::WouldBlock) => {
                if let Some(e) = refused {
                    return Err(e);
                }
                return Err(CqError::refused(format!(
                    "--takeover: the old watcher for {name} ({old_text}) still holds the lock after waiting {}s",
                    started.elapsed().as_secs()
                )));
            }
            Err(TryLockError::Error(e)) => {
                return Err(CqError::io(format!("lock {}", path.display()), e));
            }
        }
    }
}

/// True while a watcher or dispatcher for `name` looks alive: its pid file
/// exists, its heartbeat is less than `ALIVE_SECS` old (the rule cq-top
/// uses), and the process it names has not gone. It never opens the lock
/// file, so it cannot stop a watcher that is starting. A clean exit removes
/// the pid file, and a killed watcher's process is gone, so either reads as
/// stopped at once. Where the process cannot be checked, only the heartbeat
/// counts.
pub fn is_running(root: &Root, name: &str) -> bool {
    Liveness::read(root, name).running()
}

/// What the files of a name's watcher or dispatcher say, read only: the
/// facts behind `is_running`, for `cq status`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Liveness {
    /// `heartbeat/<name>.pid` exists.
    pub pid_file: bool,
    /// The process ID in it, when it holds one.
    pub pid: Option<u32>,
    /// The time of the last heartbeat, if any.
    pub beat: Option<jiff::Timestamp>,
    /// Whether the process in the pid file runs: `None` when it cannot be
    /// checked, or there is no ID.
    pub alive: Option<bool>,
    /// `heartbeat/<name>.watcher`, when it names the same process.
    pub record: Option<Record>,
}

impl Liveness {
    /// For a reader that is not the watcher itself (`cq status`, `cq
    /// session-start`): a pid file that names this process belongs to a
    /// dead watcher whose ID was reused, which Windows does at once.
    pub fn read(root: &Root, name: &str) -> Self {
        Self::read_by(root, name, None)
    }

    /// As `read`, for a reader that may be the watcher `watcher` (a
    /// coordinator's lock scan): `name`'s own pid file naming this process
    /// is this watcher, so it runs. Any other name's pid file that names
    /// this process still counts as a dead watcher's.
    pub fn read_by(root: &Root, name: &str, watcher: Option<&str>) -> Self {
        let pid = read_pid(root, name);
        let me = std::process::id();
        let is_me = watcher == Some(name);
        Self {
            pid_file: root.pid_file(name).is_file(),
            pid,
            beat: last_beat(root, name),
            alive: pid.and_then(|p| {
                if p == me {
                    Some(is_me)
                } else {
                    platform::process_alive(p)
                }
            }),
            record: pid.and_then(|p| Record::read_for(root, name, p)),
        }
    }

    /// The version the watcher recorded; `None` for unknown.
    pub fn version(&self) -> Option<&str> {
        self.record.as_ref().and_then(|r| r.version.as_deref())
    }

    /// Seconds since the last heartbeat; 0 for one in the future.
    pub fn beat_age(&self) -> Option<i64> {
        self.beat
            .map(|t| (timefmt::now().as_second() - t.as_second()).max(0))
    }

    pub fn running(&self) -> bool {
        self.why_stopped().is_none()
    }

    /// Why it does not count as running, or `None` when it does.
    pub fn why_stopped(&self) -> Option<String> {
        match (self.pid_file, self.beat_age()) {
            (false, _) => Some("no pid file".to_owned()),
            (true, None) => Some("no heartbeat".to_owned()),
            (true, Some(age)) if age >= ALIVE_SECS => Some(format!("heartbeat {age}s old")),
            (true, Some(_)) => match (self.pid, self.alive) {
                (Some(pid), Some(false)) => Some(format!("process {pid} is not running")),
                _ => None,
            },
        }
    }
}

/// The process ID in `heartbeat/<name>.pid`, if it holds one.
fn read_pid(root: &Root, name: &str) -> Option<u32> {
    fs::read_to_string(root.pid_file(name))
        .ok()
        .and_then(|s| s.trim().parse::<u32>().ok())
}

/// The time of the last heartbeat. `heartbeat` rewrites the file in place,
/// so a read can catch it half written; the modified time is then the beat.
fn last_beat(root: &Root, name: &str) -> Option<jiff::Timestamp> {
    let path = root.heartbeat(name);
    fs::read_to_string(&path)
        .ok()
        .and_then(|t| timefmt::parse_rfc3339_z(t.trim()))
        .or_else(|| fsutil::modified(&path).and_then(timefmt::from_system_time))
}

/// A holder of the lock that never wrote its exit line. Every exit that
/// writes its line removes the pid file (see `exitlog`), so one that still
/// names another process once the lock is held belongs to such a holder.
/// Holding the lock proves that the holder is gone.
struct Predecessor {
    pid: u32,
    mode: Option<members::Mode>,
    version: Option<String>,
    reason: String,
}

impl Predecessor {
    /// Read once the lock is held, before this watcher writes its own
    /// record, pid file and session.
    fn read(root: &Root, name: &str, pid: u32, took_over: bool) -> Option<Self> {
        let old = read_pid(root, name).filter(|p| *p != pid)?;
        let reason = if took_over {
            format!("stopped by --takeover from PID {pid}")
        } else {
            let beat = last_beat(root, name).map_or_else(|| "none".to_owned(), rfc3339);
            format!(
                "previous watcher ended without logging (last heartbeat {beat}); found by PID {pid}"
            )
        };
        Some(Self {
            pid: old,
            mode: members::mode_of_name(root, name),
            version: Record::read_for(root, name, old).and_then(|r| r.version),
            reason,
        })
    }

    /// Write its exit line. This can wait for the log's lock (see
    /// `exitlog::write_at_start`).
    fn log(&self, root: &Root, name: &str) {
        exitlog::write_at_start(
            root,
            &Exit {
                name,
                pid: self.pid,
                mode: self.mode,
                version: self.version.as_deref(),
                code: None,
                signal: None,
                reason: &self.reason,
            },
        );
    }
}

/// Any change in the inbox triggers a scan; the scan decides what is new.
fn start_fs_events(inbox: &Path) -> notify::Result<(RecommendedWatcher, Receiver<()>)> {
    let (tx, rx) = mpsc::channel();
    let mut w = notify::recommended_watcher(move |res: notify::Result<notify::Event>| {
        if res.is_ok() {
            let _ = tx.send(());
        }
    })?;
    w.watch(inbox, RecursiveMode::NonRecursive)?;
    Ok((w, rx))
}

/// Announce each message in the inbox that has not been announced yet,
/// oldest first. Forgets messages that have left the inbox. A message is
/// known by its ID and modified time, so one that left and came back
/// between two scans (`cq requeue` sets a new time) is announced again.
/// False when the inbox cannot be listed: nothing is announced or
/// forgotten, and the loop tries again on its next tick. An error is the
/// sink's.
fn scan(
    root: &Root,
    name: &str,
    announced: &mut HashMap<String, Option<SystemTime>>,
    out: &mut impl Sink,
) -> io::Result<bool> {
    let inbox = root.inbox(name);
    // A failed listing (antivirus, a sharing error) is not an empty inbox:
    // forgetting every message would announce each one again.
    let Ok(present) = fsutil::try_json_stems(&inbox, is_valid_id) else {
        return Ok(false);
    };
    announced.retain(|id, _| present.binary_search(id).is_ok());
    for id in present {
        let path = message_file(&inbox, &id);
        let modified = fsutil::modified(&path);
        if announced.get(&id) == Some(&modified) {
            continue;
        }
        let bytes = match fsutil::read_with_retry(&path) {
            Ok(b) => b,
            // Claimed since the directory was listed.
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            // Announce it anyway; `cq claim` decides what happens to it.
            Err(_) => Vec::new(),
        };
        out.line(&event_line("CQ-NEW", name, &id, &bytes))?;
        announced.insert(id, modified);
    }
    Ok(true)
}

/// For a coordinator: one `CQ-WAKE` line per message that has waited at
/// least `WAKE_AFTER` in the inbox of a name that is still asleep, at most
/// once per message per watcher run. Reads only; the message stays where it
/// is.
fn wake_scan(
    root: &Root,
    name: &str,
    woken: &mut HashSet<String>,
    out: &mut impl Sink,
) -> io::Result<()> {
    if !out.accepts(WAKE) {
        return Ok(());
    }
    for to in sleep::asleep(root) {
        if to == name {
            continue;
        }
        let inbox = root.inbox(&to);
        for id in fsutil::json_stems(&inbox, is_valid_id) {
            if woken.contains(&id) {
                continue;
            }
            let path = message_file(&inbox, &id);
            let waited = fsutil::modified(&path)
                .and_then(|m| SystemTime::now().duration_since(m).ok())
                .is_some_and(|age| age >= WAKE_AFTER);
            if !waited {
                continue;
            }
            let bytes = match fsutil::read_with_retry(&path) {
                Ok(b) => b,
                Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                Err(_) => Vec::new(),
            };
            out.line(&event_line(WAKE, &to, &id, &bytes))?;
            woken.insert(id);
        }
    }
    Ok(())
}

/// For a coordinator: one `CQ-OVERDUE` line per overdue task not reported
/// before, in any inbox. Tasks that have left every inbox are forgotten.
/// The loop saves `reported` once the sink has delivered the lines, so a
/// restarted watcher does not repeat them. A sink that drops the lines gets
/// none, and `reported` is emptied: an ID that an older `cq` saved for a
/// dropped line is reported once the name runs in a mode that delivers it.
/// Reads only; the task stays where it is.
fn overdue_scan(
    root: &Root,
    limits: &overdue::Limits,
    reported: &mut HashSet<String>,
    out: &mut impl Sink,
) -> io::Result<()> {
    if !out.accepts(overdue::EVENT) {
        reported.clear();
        return Ok(());
    }
    let now = SystemTime::now();
    for task in overdue::scan(root, limits, now) {
        if reported.contains(&task.id) {
            continue;
        }
        out.line(&task.event_line(timefmt::now()))?;
        reported.insert(task.id);
    }
    // Forget only what a full listing no longer finds: a failed one would
    // report every overdue task again.
    if let Ok(in_flight) = overdue::in_flight_ids(root) {
        reported.retain(|id| in_flight.contains(id));
    }
    Ok(())
}

/// For a coordinator: one `CQ-LOCK-ORPHAN` or `CQ-LOCK-STALE` line per
/// take of a lock not reported before in that state, each also logged to
/// `locks.log`. Takes no longer held are forgotten. The loop saves
/// `reported` once the sink has delivered the lines. A take whose line the
/// sink drops is still logged, once per watcher run (kept in `logged`, not
/// saved), and is not reported. A sink that takes no lock lines empties
/// `reported`, as `overdue_scan` does. Reads only; the lock stays held.
fn lock_scan(
    root: &Root,
    name: &str,
    stale_after: Duration,
    reported: &mut HashSet<String>,
    logged: &mut HashSet<String>,
    out: &mut impl Sink,
) -> io::Result<()> {
    if !lock::EVENTS.iter().any(|k| out.accepts(k)) {
        reported.clear();
    }
    let mut known: HashSet<String> = reported.union(logged).cloned().collect();
    let found = lock::alerts(root, name, stale_after, &mut known);
    reported.retain(|k| known.contains(k));
    logged.retain(|k| known.contains(k));
    for (key, held) in found {
        let Some(line) = held.event_line(timefmt::now()) else {
            continue;
        };
        if out.accepts(event_kind(&line)) {
            out.line(&line)?;
            lock::log_alert(root, &held, name);
            reported.insert(key);
        } else {
            lock::log_alert(root, &held, name);
            logged.insert(key);
        }
    }
    Ok(())
}

/// What a coordinator's watcher has reported (overdue task IDs, or lock
/// alert keys): the lines of `path` that pass `valid`. A missing or
/// unreadable file gives none.
fn read_marker(path: &Path, valid: impl Fn(&str) -> bool) -> HashSet<String> {
    fs::read_to_string(path)
        .map(|t| {
            t.lines()
                .map(str::trim)
                .filter(|l| valid(l))
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

/// Save what was reported to `path`, sorted. A failed write only risks one
/// repeated line after a restart, so it is reported on stderr and the
/// watcher runs on.
fn save_marker(root: &Root, path: &Path, reported: &HashSet<String>) {
    if reported.is_empty() {
        if let Err(e) = fs::remove_file(path)
            && e.kind() != io::ErrorKind::NotFound
        {
            eprintln!("cq watch: could not remove {}: {e}", path.display());
        }
        return;
    }
    let mut ids: Vec<&String> = reported.iter().collect();
    ids.sort();
    let text: String = ids.iter().map(|id| format!("{id}\n")).collect();
    if let Err(e) = fsutil::write_atomic(&root.tmp(), path, text.as_bytes()) {
        eprintln!("cq watch: could not write {}: {e}", path.display());
    }
}

/// The kind of an event line: its first word.
pub fn event_kind(line: &str) -> &str {
    line.split(' ').next().unwrap_or_default()
}

/// `<kind> <UTC> (<local>) to=... from=... type=... id=... subject="..."`,
/// timed now.
pub(crate) fn event_line(kind: &str, to: &str, id: &str, bytes: &[u8]) -> String {
    let h = header(bytes);
    let now = timefmt::now();
    format!(
        "{kind} {} ({}) to={to} from={} type={} id={id} subject={}",
        rfc3339(now),
        local_hhmm(now),
        h.from,
        h.kind,
        event_text(&h.subject, EVENT_SUBJECT_MAX)
    )
}

pub(crate) fn heartbeat(root: &Root, name: &str) {
    let path = root.heartbeat(name);
    let text = format!("{}\n", rfc3339(timefmt::now()));
    if let Err(e) = fs::write(&path, text) {
        eprintln!("cq watch: could not write {}: {e}", path.display());
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;
    use crate::idle::{IdleCheck, Marked, StopInput, mark_turn_end};

    /// What a start as `pid` does about the old pid file, without
    /// `--takeover`.
    fn log_predecessor(root: &Root, name: &str, pid: u32) {
        if let Some(p) = Predecessor::read(root, name, pid, false) {
            p.log(root, name);
        }
    }

    /// A root where `worker-a` is listed, and Stop hook input with its
    /// transcript.
    fn listed() -> (tempfile::TempDir, Root, StopInput) {
        let dir = tempfile::tempdir().unwrap();
        let root = Root::at(dir.path().to_owned());
        root.init().unwrap();
        fs::write(root.idle_alerts(), "worker-a lead\n").unwrap();
        let tx = dir.path().join("transcript.jsonl");
        fs::write(&tx, "{\"type\":\"user\"}\n").unwrap();
        let input = StopInput {
            transcript_path: Some(tx),
            background_tasks: None,
        };
        (dir, root, input)
    }

    /// A sink that delivers in `line`, or holds the line and delivers it in
    /// `tick`. With `turn_ends`, the session wakes and ends a new turn while
    /// the line is delivered, before the call returns.
    struct Fake<'a> {
        root: &'a Root,
        input: &'a StopInput,
        hold: bool,
        held: bool,
        turn_ends: bool,
    }

    impl Fake<'_> {
        fn deliver(&mut self) {
            if self.turn_ends {
                sleep(Duration::from_millis(10));
                let marked = mark_turn_end(self.root, "worker-a", self.input);
                assert!(matches!(marked, Marked::Written), "{marked:?}");
                sleep(Duration::from_millis(10));
            }
        }
    }

    impl Sink for Fake<'_> {
        fn line(&mut self, _line: &str) -> io::Result<()> {
            if self.hold {
                self.held = true;
            } else {
                self.deliver();
            }
            Ok(())
        }
        fn tick(&mut self) -> io::Result<()> {
            if self.held {
                self.deliver();
                self.held = false;
            }
            Ok(())
        }
        fn holding(&self) -> bool {
            self.held
        }
        fn failed(&mut self, e: io::Error) -> Result<String> {
            Err(CqError::io("fake sink", e))
        }
    }

    /// A sink that keeps the lines it accepts, like the Codex and agy
    /// sinks with `only_new`.
    struct Kept {
        only_new: bool,
        lines: Vec<String>,
    }

    impl Sink for Kept {
        fn line(&mut self, line: &str) -> io::Result<()> {
            if self.accepts(event_kind(line)) {
                self.lines.push(line.to_owned());
            }
            Ok(())
        }
        fn accepts(&self, kind: &str) -> bool {
            !self.only_new || kind == "CQ-NEW"
        }
        fn failed(&mut self, e: io::Error) -> Result<String> {
            Err(CqError::io("kept sink", e))
        }
    }

    /// A root with one task to `worker-a` that has waited 45 minutes, while
    /// `worker-a` is asleep: overdue, and due a `CQ-WAKE` line.
    fn waiting_task() -> (tempfile::TempDir, Root, String) {
        let dir = tempfile::tempdir().unwrap();
        let root = Root::at(dir.path().to_owned());
        root.init().unwrap();
        root.ensure_session_dirs("worker-a").unwrap();
        let id = "20261028T091000Z-lead-ab12".to_owned();
        let path = message_file(&root.inbox("worker-a"), &id);
        fs::write(
            &path,
            r#"{"id":"20261028T091000Z-lead-ab12","from":"lead","to":"worker-a","type":"task","subject":"s","body":"b"}"#,
        )
        .unwrap();
        fsutil::set_modified(&path, SystemTime::now() - Duration::from_secs(45 * 60)).unwrap();
        fs::create_dir_all(root.sleep_dir()).unwrap();
        fs::write(root.sleep_file("worker-a"), "").unwrap();
        (dir, root, id)
    }

    /// A sink that drops `CQ-OVERDUE` and `CQ-WAKE` lines gets none, and
    /// nothing is recorded as reported (#87).
    #[test]
    fn coordinator_lines_a_sink_drops_are_not_recorded() {
        let (_dir, root, id) = waiting_task();
        assert!(sleep::asleep(&root).contains(&"worker-a".to_owned()));
        let limits = overdue::Limits::default();
        for only_new in [false, true] {
            let mut out = Kept {
                only_new,
                lines: Vec::new(),
            };
            // An ID saved by an older `cq` for a dropped line is forgotten.
            let mut reported: HashSet<String> = HashSet::new();
            if only_new {
                reported.insert(id.clone());
            }
            let mut woken = HashSet::new();
            overdue_scan(&root, &limits, &mut reported, &mut out).unwrap();
            wake_scan(&root, "lead", &mut woken, &mut out).unwrap();
            let kinds: Vec<&str> = out.lines.iter().map(|l| event_kind(l)).collect();
            if only_new {
                assert!(kinds.is_empty(), "{kinds:?}");
                assert!(reported.is_empty() && woken.is_empty());
            } else {
                assert_eq!(kinds, [overdue::EVENT, WAKE]);
                assert!(reported.contains(&id) && woken.contains(&id));
            }
        }
    }

    /// A sink that drops lock lines still gets each orphaned take logged to
    /// `locks.log`, once per run, and records no key as reported. A key
    /// saved by an older `cq` for a dropped line is forgotten.
    #[test]
    fn a_dropped_lock_line_is_logged_once_and_not_reported() {
        let dir = tempfile::tempdir().unwrap();
        let root = Root::at(dir.path().to_owned());
        root.init().unwrap();
        let lock::Taken::New(h) = lock::take(&root, "monitor", "worker-a", false, "x").unwrap()
        else {
            panic!("not taken");
        };
        let old = timefmt::now() - jiff::SignedDuration::from_secs(600);
        let old_hold = lock::Hold {
            taken: rfc3339(old),
            ..h
        };
        fs::write(
            root.lock_hold("monitor"),
            serde_json::to_vec(&old_hold).unwrap(),
        )
        .unwrap();
        let alerts = |root: &Root| {
            fs::read_to_string(root.locks_log())
                .unwrap_or_default()
                .lines()
                .filter(|l| l.contains("event=orphan"))
                .count()
        };
        let stale = Duration::from_secs(120 * 60);
        let mut out = Kept {
            only_new: true,
            lines: Vec::new(),
        };
        let mut reported: HashSet<String> = [format!("orphaned monitor {}", old_hold.id)].into();
        let mut logged = HashSet::new();
        for _ in 0..2 {
            lock_scan(&root, "lead", stale, &mut reported, &mut logged, &mut out).unwrap();
        }
        assert!(out.lines.is_empty(), "{:?}", out.lines);
        assert!(reported.is_empty(), "{reported:?}");
        assert_eq!(alerts(&root), 1);

        // A sink that takes the line: delivered and reported, logged once.
        let mut out = Kept {
            only_new: false,
            lines: Vec::new(),
        };
        let (mut reported, mut logged) = (HashSet::new(), HashSet::new());
        for _ in 0..2 {
            lock_scan(&root, "lead", stale, &mut reported, &mut logged, &mut out).unwrap();
        }
        assert_eq!(out.lines.len(), 1, "{:?}", out.lines);
        assert_eq!(reported.len(), 1);
        assert_eq!(alerts(&root), 2);
    }

    /// Replace `dir` with a file, so that listing it fails with an error
    /// other than "not found", run `f`, then put the folder back.
    fn unlistable<T>(dir: &Path, f: impl FnOnce() -> T) -> T {
        let aside = dir.with_extension("aside");
        fs::rename(dir, &aside).unwrap();
        fs::write(dir, "").unwrap();
        let out = f();
        fs::remove_file(dir).unwrap();
        fs::rename(&aside, dir).unwrap();
        out
    }

    /// A failed inbox listing keeps what was announced, so no message is
    /// announced again once the listing works (#85).
    #[test]
    fn a_failed_inbox_listing_announces_nothing_again() {
        let (_dir, root, id) = waiting_task();
        let mut out = Kept {
            only_new: false,
            lines: Vec::new(),
        };
        let mut announced = HashMap::new();
        assert!(scan(&root, "worker-a", &mut announced, &mut out).unwrap());
        let inbox = root.inbox("worker-a");
        let listed = unlistable(&inbox, || {
            scan(&root, "worker-a", &mut announced, &mut out).unwrap()
        });
        assert!(!listed);
        assert!(announced.contains_key(&id));
        assert!(scan(&root, "worker-a", &mut announced, &mut out).unwrap());
        assert_eq!(out.lines.len(), 1, "{:?}", out.lines);
    }

    /// A failed listing of `inbox/` keeps the reported overdue tasks, so no
    /// task is reported again once the listing works (#85).
    #[test]
    fn a_failed_inbox_listing_reports_no_overdue_task_again() {
        let (_dir, root, id) = waiting_task();
        let limits = overdue::Limits::default();
        let mut out = Kept {
            only_new: false,
            lines: Vec::new(),
        };
        let mut reported = HashSet::new();
        overdue_scan(&root, &limits, &mut reported, &mut out).unwrap();
        assert!(reported.contains(&id));
        let inbox = root.path().join("inbox");
        unlistable(&inbox, || {
            overdue_scan(&root, &limits, &mut reported, &mut out).unwrap()
        });
        assert!(reported.contains(&id));
        overdue_scan(&root, &limits, &mut reported, &mut out).unwrap();
        assert_eq!(out.lines.len(), 1, "{:?}", out.lines);
    }

    /// Deliver one line through `Counted`, then run one idle check with
    /// the delivery time.
    fn deliver_and_check(root: &Root, input: &StopInput, hold: bool, turn_ends: bool) {
        let mut sink = Fake {
            root,
            input,
            hold,
            held: false,
            turn_ends,
        };
        let mut out = Counted {
            inner: &mut sink,
            delivered: None,
        };
        out.line("CQ-NEW x").unwrap();
        out.tick().unwrap();
        let at = out.delivered.expect("a delivery time");
        let mut check = IdleCheck::default();
        check.delivered(at);
        check.run(
            root,
            "worker-a",
            idle::DEFAULT_IDLE_AFTER,
            idle::DEFAULT_EVERY,
        );
    }

    #[test]
    fn a_turn_end_during_a_delivery_survives_it() {
        for hold in [false, true] {
            let (_dir, root, input) = listed();
            deliver_and_check(&root, &input, hold, true);
            assert!(root.turn_end_marker("worker-a").exists(), "hold={hold}");
        }
    }

    #[test]
    fn a_turn_end_before_a_delivery_is_cancelled() {
        for hold in [false, true] {
            let (_dir, root, input) = listed();
            assert!(matches!(
                mark_turn_end(&root, "worker-a", &input),
                Marked::Written
            ));
            sleep(Duration::from_millis(10));
            deliver_and_check(&root, &input, hold, false);
            assert!(!root.turn_end_marker("worker-a").exists(), "hold={hold}");
        }
    }

    /// A watcher that wrote its own line from a console event or a panic
    /// leaves no pid file, so the next start does not log it again as one
    /// that ended without logging.
    #[test]
    fn a_logged_console_or_panic_exit_is_not_logged_again_on_restart() {
        let _serial = exitlog::TEST_GUARD
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let dir = tempfile::tempdir().unwrap();
        let root = Root::at(dir.path().to_owned());
        root.init().unwrap();
        root.ensure_session_dirs("worker-a").unwrap();
        let pid = std::process::id();
        let start = |root: &Root| {
            fs::write(root.pid_file("worker-a"), format!("{pid}\n")).unwrap();
            exitlog::Guard::arm(root, "worker-a", members::Mode::Inbox)
        };
        let restart = |root: &Root| log_predecessor(root, "worker-a", pid + 1);

        let guard = start(&root);
        exitlog::signalled("CTRL_CLOSE_EVENT");
        assert!(!root.pid_file("worker-a").exists());
        drop(guard);
        restart(&root);

        let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _guard = start(&root);
            panic!("test panic");
        }));
        assert!(panicked.is_err());
        assert!(!root.pid_file("worker-a").exists());
        restart(&root);

        let log = fs::read_to_string(root.watch_exits()).unwrap();
        let reasons: Vec<&str> = log
            .lines()
            .map(|l| l.split_once(" reason=").unwrap().1)
            .collect();
        assert_eq!(
            reasons,
            [r#""console event CTRL_CLOSE_EVENT""#, r#""panicked""#],
            "{log}"
        );
    }

    /// Several watchers that start at once can hold the log's lock for
    /// longer than an exit may wait. A start line still goes in once the
    /// lock is free (#117).
    #[test]
    fn a_start_line_waits_for_a_busy_log() {
        let dir = tempfile::tempdir().unwrap();
        let root = Root::at(dir.path().to_owned());
        root.init().unwrap();
        root.ensure_session_dirs("worker-a").unwrap();
        let old = std::process::id() + 1;
        fs::write(
            root.pid_file("worker-a"),
            format!(
                "{old}
"
            ),
        )
        .unwrap();
        let held = fsutil::open_lock_file(&exitlog::lock_path(&root.watch_exits())).unwrap();
        held.try_lock().unwrap();
        std::thread::scope(|s| {
            s.spawn(|| {
                sleep(Duration::from_millis(1500));
                held.unlock().unwrap();
            });
            log_predecessor(&root, "worker-a", std::process::id());
        });
        let log = fs::read_to_string(root.watch_exits()).unwrap();
        assert!(log.contains(&format!(" pid={old} ")), "{log}");
        assert!(
            log.contains("previous watcher ended without logging"),
            "{log}"
        );
    }

    /// A sink that records, when the watcher stops, whether its pid file
    /// still names this process.
    struct Stopping<'a> {
        pid_file: &'a Path,
        had_pid_file: Option<bool>,
    }

    impl Sink for Stopping<'_> {
        fn line(&mut self, _line: &str) -> io::Result<()> {
            Ok(())
        }
        fn stopped(&mut self, _reason: &str, _ended: Ended) -> bool {
            let mine = fs::read_to_string(self.pid_file)
                .is_ok_and(|s| s.trim() == std::process::id().to_string());
            self.had_pid_file = Some(mine);
            true
        }
        fn failed(&mut self, e: io::Error) -> Result<String> {
            Err(CqError::io("stopping sink", e))
        }
    }

    /// The pid file stays while the last lines go out, so `cq status` and
    /// `--takeover` still find the watcher. It goes once the exit line is
    /// written (#88).
    #[test]
    fn the_pid_file_stays_until_the_last_lines_are_out() {
        let _serial = exitlog::TEST_GUARD
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let dir = tempfile::tempdir().unwrap();
        let root = Root::at(dir.path().to_owned());
        root.init().unwrap();
        let pid_file = root.pid_file("worker-a");
        let mut sink = Stopping {
            pid_file: &pid_file,
            had_pid_file: None,
        };
        let mut opts = WatchOptions::new("worker-a");
        opts.max_seconds = Some(0);
        opts.fs_events = false;
        assert_eq!(watch(&root, &opts, &mut sink).unwrap(), Ended::Normal);
        assert_eq!(sink.had_pid_file, Some(true));
        assert!(!pid_file.exists());
        let log = fs::read_to_string(root.watch_exits()).unwrap();
        assert!(log.contains("reason=\"--max-seconds 0 reached\""), "{log}");
    }

    /// A sink that holds every line until the watcher stops. `meanwhile` runs
    /// once in a tick with a held line, after `--max-seconds` has passed, so
    /// only the last look can see what it did.
    struct Batch<'a> {
        held: Vec<String>,
        meanwhile: Option<Box<dyn FnOnce() + 'a>>,
        delivered: Vec<String>,
        ended: Option<Ended>,
    }

    impl Sink for Batch<'_> {
        fn line(&mut self, line: &str) -> io::Result<()> {
            self.held.push(line.to_owned());
            Ok(())
        }
        fn tick(&mut self) -> io::Result<()> {
            if self.held.len() == 2
                && let Some(f) = self.meanwhile.take()
            {
                sleep(Duration::from_millis(1100));
                f();
            }
            Ok(())
        }
        fn holding(&self) -> bool {
            !self.held.is_empty()
        }
        fn forget(&mut self) -> bool {
            std::mem::take(&mut self.held).is_empty()
        }
        fn stopped(&mut self, _reason: &str, ended: Ended) -> bool {
            self.delivered.append(&mut self.held);
            self.ended = Some(ended);
            true
        }
        fn failed(&mut self, e: io::Error) -> Result<String> {
            Err(CqError::io("batch sink", e))
        }
    }

    /// Run the coordinator `lead` for a second with two lines held, and do
    /// `meanwhile` just before it stops. Returns the kinds of the delivered
    /// lines and how the run ended.
    fn stop_with_a_batch(root: &Root, meanwhile: impl FnOnce()) -> (Vec<String>, Ended) {
        let mut sink = Batch {
            held: Vec::new(),
            meanwhile: Some(Box::new(meanwhile)),
            delivered: Vec::new(),
            ended: None,
        };
        let mut opts = WatchOptions::new("lead");
        opts.max_seconds = Some(1);
        opts.fs_events = false;
        let ended = watch(root, &opts, &mut sink).unwrap();
        assert!(sink.meanwhile.is_none(), "two lines were never held");
        assert_eq!(sink.ended, Some(ended));
        let kinds = sink.delivered.iter().map(|l| event_kind(l).to_owned());
        (kinds.collect(), ended)
    }

    /// A stop looks for a sleep once more. When it finds one, or cannot tell,
    /// the held lines are not delivered and not saved as reported, and the
    /// next watcher announces them again.
    #[test]
    fn a_stop_drops_a_held_batch_when_asleep_or_when_nobody_can_tell() {
        let _serial = exitlog::TEST_GUARD
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let (_dir, root, id) = waiting_task();
        // Awake, so there is no `CQ-WAKE` line: one task overdue, one new.
        fs::remove_file(root.sleep_file("worker-a")).unwrap();
        fs::write(root.path().join("coordinators"), "lead\n").unwrap();
        root.ensure_session_dirs("lead").unwrap();
        fs::write(
            message_file(&root.inbox("lead"), "20261028T091000Z-worker-a-ab12"),
            r#"{"id":"20261028T091000Z-worker-a-ab12","from":"worker-a","to":"lead","type":"info","subject":"s","body":"b"}"#,
        )
        .unwrap();
        let marker = root.overdue_marker("lead");

        let mut stops = PathBuf::new();
        let (kinds, ended) = stop_with_a_batch(&root, || {
            stops = crate::bridge::fixtures::no_look_for_stops(&root);
        });
        assert_eq!((kinds.len(), ended), (0, Ended::Normal), "{kinds:?}");
        assert!(!marker.exists(), "saved a dropped line as reported");
        fs::remove_file(&stops).unwrap();

        let (kinds, ended) = stop_with_a_batch(&root, || {
            fs::write(root.sleep_file("lead"), "").unwrap();
        });
        assert_eq!((kinds, ended), (vec!["CQ-SLEEP".to_owned()], Ended::Asleep));
        assert!(!marker.exists(), "saved a dropped line as reported");
        fs::remove_file(root.sleep_file("lead")).unwrap();

        // Nothing was lost, and with a look that works all goes out.
        let (kinds, ended) = stop_with_a_batch(&root, || ());
        assert_eq!(kinds, ["CQ-NEW", overdue::EVENT]);
        assert_eq!(ended, Ended::Normal);
        assert!(fs::read_to_string(&marker).unwrap().contains(&id));
        let log = fs::read_to_string(root.watch_exits()).unwrap();
        assert_eq!(log.matches("reason=\"--max-seconds 1 reached\"").count(), 2);
        assert_eq!(log.matches("reason=\"asleep\"").count(), 1, "{log}");
    }
}
