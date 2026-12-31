//! `cq watch --to-codex THREAD`: wake an idle Codex chat when queue work
//! arrives, instead of a scheduled automation that polls.
//!
//! For each batch of `CQ-NEW` lines, the watcher runs
//! `codex queue --thread THREAD --message PROMPT` once. Codex stores the
//! message, and the Codex Desktop app starts a turn from it while the thread
//! is idle; a message queued during a turn runs after it. See issue #12.
//!
//! The message is a fixed prompt from the person who started the watcher,
//! never text from a queue message: subjects, bodies and sender names are
//! written by other sessions, and Codex would read them as instructions.
//! The chat finds its work with `cq list`, as its `AGENTS.md` section says.
//!
//! `CQ-WAKE` lines are dropped: a Codex chat is not a coordinator that
//! wakes other sessions. A sleeping name stops the watcher (exit 7) and
//! queues nothing. Batching uses the inbox values (`BATCH_WINDOW`,
//! `MIN_GAP`), so a burst of messages gives one Codex turn.
//!
//! Codex Desktop starts a turn from a queued message only while the chat is
//! loaded in the app. So `CHECK_AFTER` after each queued check, the watcher
//! looks, read-only, whether the item still waits in Codex's queue database,
//! and if it does prints one line that says to open the chat. It also
//! sends that warning to each coordinator as a cq `info` message, so it
//! reaches someone when nobody reads the watcher's output. A check queued
//! only for such warnings sends none of its own: two coordinators that are
//! both unloaded Codex chats would otherwise warn each other in a loop.
//!
//! The watcher never waits for `codex queue`, as with `--to-agy`: it starts
//! the call and looks on each tick whether it has exited, so a slow or hung
//! call cannot stop the heartbeat or the checks for sleep, `PAUSE` and
//! signals. One call runs at a time. Lines that arrive during a call, or
//! while a failed call waits to be tried again, go into the next call. Each
//! call runs in its own Job Object (Windows) or process group (Unix): a
//! call past `QUEUE_TIMEOUT`, or one that still runs when the name falls
//! asleep, is stopped with every process it started.

use std::collections::{HashSet, VecDeque};
use std::ffi::{OsStr, OsString};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use crate::error::{CqError, Result, exit};
use crate::fsutil;
use crate::inbox::{
    BATCH_WINDOW, Clock, MIN_GAP, POST_TRIES, RETRY_FIRST, SOCKET_VAR, SystemClock, TOKEN_VAR,
};
use crate::members;
use crate::message::MsgType;
use crate::names::is_valid_id;
use crate::platform::{self, Agent};
use crate::root::Root;
use crate::send::{self, Hops, Outgoing};
use crate::sleep;
use crate::timefmt::{self, rfc3339};
use crate::watch::{Ended, Sink};

/// The Codex executable when `--codex-bin` is not given, found on `PATH`.
pub const DEFAULT_BIN: &str = "codex";
/// What `codex queue` prints when it has stored the message.
pub const QUEUED: &str = "Queued message";
/// A `codex queue` run that takes longer than this is stopped and counts as
/// a failed try.
pub const QUEUE_TIMEOUT: Duration = Duration::from_secs(60);
/// How long after a queued check the watcher looks whether Codex has taken
/// it, when `--codex-check-seconds` is not given.
pub const CHECK_AFTER: Duration = Duration::from_secs(60);
/// Codex's queue database, in Codex's SQLite home.
pub const QUEUE_DB: &str = "queue_1.sqlite";
/// A look-up in the queue database waits no longer than this for a lock.
const DB_BUSY: Duration = Duration::from_secs(1);
/// A watcher that stops waits no longer than this for its last check to be
/// queued: one call's time limit, so a hung call is stopped as during the
/// run, and calls that fail at once still get every try (1 + 2 + 4 s).
pub const EXIT_WAIT: Duration = QUEUE_TIMEOUT;
/// How often a watcher that stops looks whether its last call has ended.
const EXIT_POLL: Duration = Duration::from_millis(50);
/// How long to wait for a call's output after it exits: a process it
/// started could keep a pipe open.
const PIPE_WAIT: Duration = Duration::from_secs(1);

/// The message queued into the chat when `--codex-prompt` is not given.
pub fn default_prompt(name: &str) -> String {
    format!(
        "Queue check as '{name}'. Follow the '{name}' section of AGENTS.md. If there are no UNCLAIMED messages, end with no other work and no update."
    )
}

/// Runs `codex queue`, one call at a time. Tests use a fake.
pub trait Runner {
    /// Start queuing `message` into `thread`. Returns at once.
    fn start(&mut self, thread: &str, message: &str) -> io::Result<()>;
    /// `None` while the call runs. Then, once, its result: the line Codex
    /// printed.
    fn poll(&mut self) -> Option<io::Result<String>>;
    /// Stop the running call, with every process it started.
    fn kill(&mut self);
}

/// A child's pipe, read to the end on its own thread.
struct Pipe {
    rx: mpsc::Receiver<Vec<u8>>,
    got: Option<Vec<u8>>,
}

impl Pipe {
    fn new(pipe: Option<impl Read + Send + 'static>) -> Self {
        let (tx, rx) = mpsc::channel();
        if let Some(mut pipe) = pipe {
            thread::spawn(move || {
                let mut buf = Vec::new();
                let _ = pipe.read_to_end(&mut buf);
                let _ = tx.send(buf);
            });
        }
        Self { rx, got: None }
    }

    /// True once the pipe has been read to the end. Never waits.
    fn done(&mut self) -> bool {
        if self.got.is_none() {
            match self.rx.try_recv() {
                Ok(buf) => self.got = Some(buf),
                Err(mpsc::TryRecvError::Disconnected) => self.got = Some(Vec::new()),
                Err(mpsc::TryRecvError::Empty) => {}
            }
        }
        self.got.is_some()
    }

    /// What was read, so far.
    fn text(&self) -> String {
        String::from_utf8_lossy(self.got.as_deref().unwrap_or_default()).into_owned()
    }
}

/// A call of the real `codex queue`: the process tree, its output, and
/// when it exited.
struct Call {
    agent: Agent,
    out: Pipe,
    err: Pipe,
    exited: Option<(ExitStatus, Instant)>,
}

/// The arguments of one `codex queue` call. `--resume` (codex-cli 0.169.0
/// and later) asks Codex to load the thread if it is unloaded; older
/// releases reject it, so it is added only with `--codex-resume`.
fn queue_args<'a>(thread: &'a str, message: &'a str, resume: bool) -> Vec<&'a str> {
    let mut args = vec!["queue", "--thread", thread, "--message", message];
    if resume {
        args.push("--resume");
    }
    args
}

/// The real Codex executable, run without a shell.
pub struct CodexBin {
    bin: OsString,
    resume: bool,
    call: Option<Call>,
}

impl Runner for CodexBin {
    fn start(&mut self, thread: &str, message: &str) -> io::Result<()> {
        let mut command = Command::new(&self.bin);
        members::remove_session_vars(&mut command)
            .args(queue_args(thread, message, self.resume))
            .env_remove(SOCKET_VAR)
            .env_remove(TOKEN_VAR)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        // Its own tree, so that `kill` stops every process it started. A
        // process left when the call exits is left alone, as before.
        let mut agent = platform::spawn_tree(&mut command)?;
        let out = Pipe::new(agent.child.stdout.take());
        let err = Pipe::new(agent.child.stderr.take());
        self.call = Some(Call {
            agent,
            out,
            err,
            exited: None,
        });
        Ok(())
    }

    fn poll(&mut self) -> Option<io::Result<String>> {
        let call = self.call.as_mut()?;
        if call.exited.is_none() {
            match call.agent.child.try_wait() {
                Ok(None) => return None,
                Ok(Some(status)) => call.exited = Some((status, Instant::now())),
                Err(e) => {
                    self.kill();
                    return Some(Err(e));
                }
            }
        }
        let (status, at) = call.exited?;
        // A process the call started could keep a pipe open: do not wait
        // for it long.
        if !(call.out.done() & call.err.done()) && at.elapsed() < PIPE_WAIT {
            return None;
        }
        let call = self.call.take()?;
        let (out, err) = (call.out.text(), call.err.text());
        let result = outcome(status, &out, &err);
        // Codex can queue the message but fail to resume the thread; then
        // the check waits until the chat is loaded, so say so now.
        if self.resume
            && result.is_ok()
            && let Some(said) = resume_warning(&out, &err)
        {
            eprintln!("cq watch: codex queue queued the check with a warning ({said})");
        }
        Some(result)
    }

    fn kill(&mut self) {
        if let Some(mut call) = self.call.take()
            && platform::stop_agent(&mut call.agent).is_err()
        {
            let _ = call.agent.child.kill();
            let _ = call.agent.child.wait();
        }
    }
}

impl Drop for CodexBin {
    /// A call that still runs when the watcher ends on an error is stopped.
    fn drop(&mut self) {
        self.kill();
    }
}

/// The result of a call that has exited: the `Queued message` line, or why
/// it failed.
fn outcome(status: ExitStatus, out: &str, err: &str) -> io::Result<String> {
    match out.lines().find(|l| l.contains(QUEUED)) {
        Some(line) if status.success() => Ok(line.trim().to_owned()),
        _ => {
            let said = last_line(err)
                .or_else(|| last_line(out))
                .unwrap_or("no output");
            Err(io::Error::other(format!("codex queue {status}: {said}")))
        }
    }
}

/// What a successful call said besides the `Queued message` line: the
/// last line on stderr, else the last other line on stdout.
fn resume_warning<'a>(out: &'a str, err: &'a str) -> Option<&'a str> {
    last_line(err).or_else(|| {
        out.lines()
            .rfind(|l| !l.trim().is_empty() && !l.contains(QUEUED))
            .and_then(last_line)
    })
}

/// The last non-empty line, cut to 200 characters.
pub(crate) fn last_line(text: &str) -> Option<&str> {
    let line = text.lines().map(str::trim).rfind(|l| !l.is_empty())?;
    Some(match line.char_indices().nth(200) {
        Some((i, _)) => &line[..i],
        None => line,
    })
}

/// True when `bin` names a file: a path as given, or a bare name on `PATH`
/// (with `.exe` added on Windows, as `Command` does).
pub(crate) fn found(bin: &OsStr) -> bool {
    let path = Path::new(bin);
    if path.components().count() > 1 {
        return path.is_file();
    }
    let Some(dirs) = std::env::var_os("PATH") else {
        return false;
    };
    std::env::split_paths(&dirs).any(|d| {
        let p = d.join(bin);
        p.is_file()
            || (cfg!(windows) && p.extension().is_none() && p.with_extension("exe").is_file())
    })
}

/// A non-empty environment variable as a path.
fn env_path(var: &str) -> Option<PathBuf> {
    std::env::var_os(var)
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

/// The home directory.
pub(crate) fn home_dir() -> Option<PathBuf> {
    env_path(if cfg!(windows) { "USERPROFILE" } else { "HOME" })
}

/// Codex's queue database, found as Codex finds it: `CODEX_HOME` (default
/// `~/.codex`) is the Codex home, and `sqlite_home_in` finds the SQLite home
/// in it. Also returns why `sqlite_home` in `config.toml` was ignored.
pub fn queue_db() -> std::result::Result<(PathBuf, Option<String>), String> {
    let codex_home = env_path("CODEX_HOME")
        .or_else(|| home_dir().map(|h| h.join(".codex")))
        .ok_or("no CODEX_HOME and no home directory")?;
    let sqlite_env = std::env::var_os("CODEX_SQLITE_HOME");
    let (dir, ignored) = sqlite_home_in(&codex_home, sqlite_env.as_deref())?;
    Ok((dir.join(QUEUE_DB), ignored))
}

/// Codex's SQLite home, in Codex's order (`codex-rs/core/src/config`):
/// `sqlite_home` in `config.toml` in the Codex home, then
/// `CODEX_SQLITE_HOME`, then the Codex home. Only the root `sqlite_home` is
/// read: not one in a profile, a `-c` override or managed settings. As in
/// Codex, a relative setting is taken from the Codex home, and a relative
/// variable from the current folder. A `config.toml` that cannot be read or
/// parsed is ignored, and the second value says why.
pub fn sqlite_home_in(
    codex_home: &Path,
    sqlite_env: Option<&OsStr>,
) -> std::result::Result<(PathBuf, Option<String>), String> {
    let config = codex_home.join("config.toml");
    let (setting, ignored) = match std::fs::read_to_string(&config) {
        Ok(text) => match sqlite_home_setting(&text) {
            Ok(setting) => (setting, None),
            Err(e) => (None, Some(format!("{}: {e}", config.display()))),
        },
        Err(e) if e.kind() == io::ErrorKind::NotFound => (None, None),
        Err(e) => (None, Some(format!("{}: {e}", config.display()))),
    };
    if let Some(dir) = setting {
        let dir = match dir.strip_prefix("~/").or(dir.strip_prefix("~\\")) {
            Some(rest) => home_dir().ok_or("no home directory")?.join(rest),
            None if dir == "~" => home_dir().ok_or("no home directory")?,
            None => codex_home.join(dir),
        };
        return Ok((dir, ignored));
    }
    let dir = match sqlite_env.map(|v| v.to_string_lossy()) {
        Some(v) if !v.trim().is_empty() => {
            std::path::absolute(v.trim()).map_err(|e| format!("CODEX_SQLITE_HOME: {e}"))?
        }
        _ => codex_home.to_owned(),
    };
    Ok((dir, ignored))
}

/// The root `sqlite_home` string in a `config.toml`. An error for a file
/// that is not TOML, or a value that is not a string.
fn sqlite_home_setting(config: &str) -> std::result::Result<Option<String>, String> {
    let table: toml::Table = config
        .parse()
        .map_err(|e: toml::de::Error| e.message().to_owned())?;
    match table.get("sqlite_home") {
        None => Ok(None),
        Some(toml::Value::String(dir)) => Ok(Some(dir.clone())),
        Some(_) => Err("sqlite_home is not a string".to_owned()),
    }
}

/// The item ID in Codex's `Queued message ITEM for thread THREAD.` line.
fn queued_item(said: &str) -> Option<&str> {
    let rest = &said[said.find(QUEUED)? + QUEUED.len()..];
    let item = rest.split_whitespace().next()?;
    rest.contains(" for thread ").then_some(item)
}

/// True when item `id` still waits in the `queued_items` table of `db`.
/// Opens the database read-only: it never creates the database or changes
/// its contents, but SQLite may create the `-wal` and `-shm` files and
/// takes shared locks, so a Codex write can briefly wait for it. An error
/// means the look-up could not be done: no file, no table, another schema,
/// a lock held past `DB_BUSY`.
pub fn still_queued(db: &Path, id: &str) -> std::result::Result<bool, String> {
    use rusqlite::{Connection, OpenFlags, OptionalExtension};
    if !db.is_file() {
        return Err("no such file".to_owned());
    }
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let conn = Connection::open_with_flags(db, flags).map_err(|e| e.to_string())?;
    conn.busy_timeout(DB_BUSY).map_err(|e| e.to_string())?;
    conn.query_row("SELECT 1 FROM queued_items WHERE id = ?1", [id], |_| Ok(()))
        .optional()
        .map(|row| row.is_some())
        .map_err(|e| e.to_string())
}

/// The subject of the "has not taken" warning from watcher `name`.
fn alert_subject(name: &str) -> String {
    format!("{name}: Codex chat has not taken a queued check")
}

/// Whether a `CQ-NEW` line announces a "has not taken" warning: an `info`
/// whose subject is exactly the warning subject of its sender.
fn is_alert(line: &str) -> bool {
    let Some((head, subject)) = line.split_once(" subject=") else {
        return false;
    };
    let field = |key: &str| head.split(' ').find_map(|t| t.strip_prefix(key));
    let (Some(from), Some("info")) = (field("from="), field("type=")) else {
        return false;
    };
    serde_json::from_str::<String>(subject).is_ok_and(|s| s == alert_subject(from))
}

/// A queued item to look up once `at` has passed.
struct Check {
    at: Instant,
    item: String,
    /// Queued only for "has not taken" warnings: if it stalls too, it
    /// sends no warning of its own.
    alerts_only: bool,
}

/// The call that runs: when it started, and the lines it is for.
struct Posting {
    started: Instant,
    lines: usize,
    /// How many of the `lines` are "has not taken" warnings.
    alerts: usize,
}

/// A `Sink` that wakes a Codex chat once per batch of new messages.
pub struct CodexQueue<R: Runner, C: Clock> {
    name: String,
    thread: String,
    prompt: String,
    runner: R,
    clock: C,
    /// Where each queued check is logged: stdout for the real watcher.
    log: Box<dyn Write>,
    /// `CQ-NEW` lines not acted on yet.
    held: usize,
    /// How many of the `held` lines are "has not taken" warnings.
    held_alerts: usize,
    /// When the batch in `held` started.
    batch_start: Option<Instant>,
    last_post: Option<Instant>,
    posting: Option<Posting>,
    /// Failed calls in a row.
    failures: u32,
    /// When to try a failed call again.
    retry_at: Option<Instant>,
    /// Codex's queue database; `None` turns the look-ups off.
    db: Option<PathBuf>,
    /// How long after a queued check to look it up.
    check_after: Duration,
    /// Queued items to look up, oldest first.
    checks: VecDeque<Check>,
    /// Print to stderr, once, why a look-up was skipped.
    debug: bool,
    /// The skip has been printed.
    said_skip: bool,
    /// Items already reported as still queued.
    warned: HashSet<String>,
    /// The queue the warning is sent through to the coordinators; `None`
    /// sends nothing.
    root: Option<Root>,
}

impl CodexQueue<CodexBin, SystemClock> {
    /// The real watcher. Exit 64 for an empty or multi-line thread, an empty
    /// prompt, or a Codex executable that cannot be found. A zero
    /// `check_after` turns the queue database look-ups off; `db` replaces
    /// the database found with `queue_db`. `resume` adds `--resume` to each
    /// call.
    #[allow(clippy::too_many_arguments)]
    pub fn start(
        name: &str,
        thread: &str,
        bin: Option<OsString>,
        prompt: Option<String>,
        check_after: Duration,
        db: Option<PathBuf>,
        resume: bool,
        debug: bool,
    ) -> Result<Self> {
        let bin = bin.unwrap_or_else(|| DEFAULT_BIN.into());
        if !found(&bin) {
            return Err(CqError::usage(format!(
                "--to-codex: the Codex executable {} was not found; pass its full path with --codex-bin",
                Path::new(&bin).display()
            )));
        }
        Self::with(
            name,
            thread,
            prompt,
            CodexBin {
                bin,
                resume,
                call: None,
            },
            SystemClock,
            Box::new(io::stdout()),
        )
        .map(|q| match db.map_or_else(queue_db, |db| Ok((db, None))) {
            Ok((db, ignored)) => {
                if let Some(why) = ignored.filter(|_| debug && !check_after.is_zero()) {
                    eprintln!("cq watch: ignoring sqlite_home in Codex's config ({why})");
                }
                q.checking(Some(db), check_after, debug)
            }
            Err(e) => {
                let mut q = q.checking(None, check_after, debug);
                if !check_after.is_zero() {
                    q.skip(&e);
                }
                q
            }
        })
    }
}

impl<R: Runner, C: Clock> CodexQueue<R, C> {
    pub fn with(
        name: &str,
        thread: &str,
        prompt: Option<String>,
        runner: R,
        clock: C,
        log: Box<dyn Write>,
    ) -> Result<Self> {
        let thread = thread.trim();
        if thread.is_empty() || thread.chars().any(char::is_control) {
            return Err(CqError::usage(
                "--to-codex needs a Codex thread ID or exact thread name on one line",
            ));
        }
        let prompt = prompt.unwrap_or_else(|| default_prompt(name));
        if prompt.trim().is_empty() {
            return Err(CqError::usage("--codex-prompt must not be empty"));
        }
        Ok(Self {
            name: name.to_owned(),
            thread: thread.to_owned(),
            prompt,
            runner,
            clock,
            log,
            held: 0,
            held_alerts: 0,
            batch_start: None,
            last_post: None,
            posting: None,
            failures: 0,
            retry_at: None,
            db: None,
            check_after: CHECK_AFTER,
            checks: VecDeque::new(),
            debug: false,
            said_skip: false,
            warned: HashSet::new(),
            root: None,
        })
    }

    /// Look up each queued item in `db` `after` it was queued. Off for a
    /// `None` database or a zero `after`.
    pub fn checking(mut self, db: Option<PathBuf>, after: Duration, debug: bool) -> Self {
        self.db = db.filter(|_| !after.is_zero());
        self.check_after = after;
        self.debug = debug;
        self
    }

    /// Also send each "has not taken" warning to the coordinators in `root`.
    pub fn alerting(mut self, root: Root) -> Self {
        self.root = Some(root);
        self
    }

    /// With `--debug`, say once why a look-up was skipped.
    fn skip(&mut self, why: &str) {
        if self.debug && !self.said_skip {
            self.said_skip = true;
            eprintln!("cq watch: not checking whether Codex took the queued checks ({why})");
        }
    }

    /// Look up each item whose time has come, once. An item still queued
    /// gives one line: the chat has not taken it, perhaps because the app
    /// has unloaded the chat.
    fn look(&mut self) {
        let now = self.clock.now();
        while self.checks.front().is_some_and(|c| now >= c.at) {
            let (Some(check), Some(db)) = (self.checks.pop_front(), self.db.clone()) else {
                break;
            };
            match still_queued(&db, &check.item) {
                Ok(true) if self.warned.insert(check.item) => {
                    let _ = writeln!(
                        self.log,
                        "cq watch ({}): {} codex thread {} has not taken the queued check after {} s (the chat may be unloaded): open the chat in the Codex app",
                        self.name,
                        rfc3339(timefmt::now()),
                        self.thread,
                        self.check_after.as_secs()
                    );
                    let _ = self.log.flush();
                    if !check.alerts_only {
                        self.alert();
                    }
                }
                Ok(_) => {}
                Err(e) => self.skip(&format!("{}: {e}", db.display())),
            }
        }
    }

    /// Send the "has not taken" warning to each coordinator but this
    /// watcher's own name, through `cq send`, so its limits and `PAUSE`
    /// apply. A send that fails prints one line on stderr; the watcher
    /// carries on.
    fn alert(&mut self) {
        let Some(root) = &self.root else {
            return;
        };
        let waiting = fsutil::json_stems(&root.inbox(&self.name), is_valid_id).len();
        let mut sent = HashSet::new();
        let body = format!(
            "Codex thread {} has not taken the check that cq watch queued {} s ago. {waiting} unclaimed message(s) wait for {}. The chat may be unloaded: the user must open that chat in the Codex app.",
            self.thread,
            self.check_after.as_secs(),
            self.name
        );
        for to in sleep::coordinators(root) {
            if to == self.name || !sent.insert(to.clone()) {
                continue;
            }
            let out = Outgoing {
                from: self.name.clone(),
                to: to.clone(),
                kind: MsgType::Info,
                subject: alert_subject(&self.name),
                body: body.clone(),
                reply_to: None,
                parent: None,
                status: None,
            };
            if let Err(e) = send::send(root, out, Hops::Lookup) {
                eprintln!("cq watch: could not send the not-taken warning to {to} ({e})");
            }
        }
    }

    /// Start a call for every held line.
    fn begin(&mut self) -> io::Result<()> {
        let lines = std::mem::take(&mut self.held);
        let alerts = std::mem::take(&mut self.held_alerts);
        self.batch_start = None;
        self.retry_at = None;
        let started = self.clock.now();
        match self.runner.start(&self.thread, &self.prompt) {
            Ok(()) => {
                self.posting = Some(Posting {
                    started,
                    lines,
                    alerts,
                });
                Ok(())
            }
            Err(e) => self.fail(lines, alerts, e),
        }
    }

    /// Look whether the running call has ended, and stop one that has run
    /// past `QUEUE_TIMEOUT`. Never waits.
    fn check(&mut self) -> io::Result<()> {
        let Some(posting) = &self.posting else {
            return Ok(());
        };
        let now = self.clock.now();
        let result = match self.runner.poll() {
            Some(result) => result,
            None if now >= posting.started + QUEUE_TIMEOUT => {
                self.runner.kill();
                Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    format!("codex queue took over {}s", QUEUE_TIMEOUT.as_secs()),
                ))
            }
            None => return Ok(()),
        };
        let Some(posting) = self.posting.take() else {
            return Ok(());
        };
        match result {
            Ok(said) => {
                self.failures = 0;
                self.queued(posting.lines, posting.alerts == posting.lines, &said);
                Ok(())
            }
            Err(e) => self.fail(posting.lines, posting.alerts, e),
        }
    }

    /// A call that succeeded: log it, and look it up `check_after` later.
    fn queued(&mut self, n: usize, alerts_only: bool, said: &str) {
        self.last_post = Some(self.clock.now());
        // The log is for a person watching; never stop for it.
        let _ = writeln!(
            self.log,
            "cq watch ({}): {} queued a check for {n} new message(s): {said}",
            self.name,
            rfc3339(timefmt::now())
        );
        let _ = self.log.flush();
        if self.db.is_some() {
            match queued_item(said) {
                Some(item) => self.checks.push_back(Check {
                    at: self.clock.now() + self.check_after,
                    item: item.to_owned(),
                    alerts_only,
                }),
                None => self.skip("codex queue printed no item ID"),
            }
        }
    }

    /// A failed call: hold its lines again and try again 1, 2 and 4 s
    /// later, or give up after `POST_TRIES` calls in a row.
    fn fail(&mut self, lines: usize, alerts: usize, e: io::Error) -> io::Result<()> {
        self.failures += 1;
        if self.failures >= POST_TRIES {
            return Err(e);
        }
        eprintln!("cq watch: codex queue failed, trying again ({e})");
        let now = self.clock.now();
        if self.held == 0 {
            self.batch_start = Some(now);
        }
        self.held += lines;
        self.held_alerts += alerts;
        self.retry_at = Some(now + RETRY_FIRST * 2u32.pow(self.failures - 1));
        Ok(())
    }

    /// Start a call once none runs, the batch window has closed and the
    /// gap since the last queued check has passed; a retry waits for its
    /// own time instead.
    fn start_due(&mut self) -> io::Result<()> {
        let now = self.clock.now();
        let ready = match self.retry_at {
            Some(at) => now >= at,
            None => {
                self.batch_start.is_some_and(|t| now >= t + BATCH_WINDOW)
                    && self.last_post.is_none_or(|p| now >= p + MIN_GAP)
            }
        };
        if self.posting.is_none() && self.held > 0 && ready {
            self.begin()?;
            // A call that ends at once is seen in this tick.
            self.check()?;
        }
        Ok(())
    }
}

impl<R: Runner, C: Clock> Sink for CodexQueue<R, C> {
    /// Hold `CQ-NEW` lines; drop the rest (`CQ-WAKE`, `CQ-OVERDUE`, `CQ-SLEEP`).
    fn line(&mut self, line: &str) -> io::Result<()> {
        if line.starts_with("CQ-NEW ") {
            if self.held == 0 {
                self.batch_start = Some(self.clock.now());
            }
            self.held += 1;
            if is_alert(line) {
                self.held_alerts += 1;
            }
        }
        Ok(())
    }

    /// Only `CQ-NEW` lines reach the session: the watcher makes no other
    /// coordinator lines for it.
    fn accepts(&self, kind: &str) -> bool {
        kind == "CQ-NEW"
    }

    /// Look whether the running call has ended, start the next one when it
    /// is due, and look up queued checks. Never waits.
    fn tick(&mut self) -> io::Result<()> {
        self.check()?;
        self.start_due()?;
        self.look();
        Ok(())
    }

    fn rest(&mut self) -> io::Result<()> {
        self.check()
    }

    /// A line in a call that still runs has not been delivered yet.
    fn holding(&self) -> bool {
        self.held > 0 || self.posting.is_some()
    }

    /// Also stops a call that still runs: a failed one would be tried again.
    fn forget(&mut self) -> bool {
        let running = self.posting.take().is_some();
        if running {
            self.runner.kill();
            eprintln!(
                "cq watch: stopped the codex queue that still ran; the messages wait in the queue"
            );
        }
        std::mem::take(&mut self.held) == 0 && !running
    }

    /// Queue what is held, unless the name is asleep: then the messages
    /// wait until it wakes, and a call that still runs is stopped. Keeps
    /// the gap and the retries, but waits at most `EXIT_WAIT` in all.
    fn stopped(&mut self, _reason: &str, ended: Ended) -> bool {
        if ended != Ended::Normal {
            return self.forget();
        }
        let deadline = self.clock.now() + EXIT_WAIT;
        loop {
            if let Err(e) = self.check() {
                eprintln!("cq watch: could not queue the last check into the Codex chat ({e})");
                return false;
            }
            if self.posting.is_none() {
                if self.held == 0 {
                    return true;
                }
                let now = self.clock.now();
                if self.retry_at.is_none_or(|at| now >= at)
                    && self.last_post.is_none_or(|p| now >= p + MIN_GAP)
                {
                    if let Err(e) = self.begin() {
                        eprintln!(
                            "cq watch: could not queue the last check into the Codex chat ({e})"
                        );
                        return false;
                    }
                    continue;
                }
            }
            if self.clock.now() >= deadline {
                if self.posting.take().is_some() {
                    self.runner.kill();
                }
                eprintln!(
                    "cq watch: could not queue the last check into the Codex chat (not done after {} s)",
                    EXIT_WAIT.as_secs()
                );
                return false;
            }
            self.clock.sleep(EXIT_POLL);
        }
    }

    fn failed(&mut self, e: io::Error) -> Result<String> {
        Err(CqError::new(
            exit::CODEX_QUEUE_FAILED,
            format!(
                "codex queue failed {POST_TRIES} times for thread {} ({e}); the Codex chat is not being woken",
                self.thread
            ),
        ))
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::fs;
    use std::rc::Rc;

    use super::*;
    use crate::inbox::fake_clock::FakeClock;

    #[test]
    fn queue_args_add_resume_only_when_asked() {
        assert_eq!(
            queue_args("t1", "check", false),
            ["queue", "--thread", "t1", "--message", "check"]
        );
        assert_eq!(
            queue_args("t1", "check", true),
            ["queue", "--thread", "t1", "--message", "check", "--resume"]
        );
    }

    #[test]
    fn resume_warning_is_the_other_output_of_a_queued_call() {
        let queued = "Queued message q1 for thread t1.
";
        assert_eq!(resume_warning(queued, ""), None);
        assert_eq!(
            resume_warning(
                queued, "
  
"
            ),
            None
        );
        assert_eq!(
            resume_warning(
                queued,
                "Warning: could not resume

"
            ),
            Some("Warning: could not resume")
        );
        assert_eq!(
            resume_warning(
                &format!(
                    "Warning: could not resume
{queued}"
                ),
                ""
            ),
            Some("Warning: could not resume")
        );
    }

    /// Records each call's thread and message. A call ends at its first
    /// poll, and the next `fail` calls fail; while `hang` is set, a call
    /// runs until it is killed.
    #[derive(Clone, Default)]
    struct FakeRunner {
        calls: Rc<RefCell<Vec<(String, String)>>>,
        fail: Rc<RefCell<u32>>,
        /// The queued item ID Codex prints; `q1` when `None`.
        item: Option<&'static str>,
        hang: Rc<RefCell<bool>>,
        running: Rc<RefCell<bool>>,
        killed: Rc<RefCell<u32>>,
    }

    impl Runner for FakeRunner {
        fn start(&mut self, thread: &str, message: &str) -> io::Result<()> {
            self.calls
                .borrow_mut()
                .push((thread.to_owned(), message.to_owned()));
            *self.running.borrow_mut() = true;
            Ok(())
        }
        fn poll(&mut self) -> Option<io::Result<String>> {
            if !*self.running.borrow() || *self.hang.borrow() {
                return None;
            }
            *self.running.borrow_mut() = false;
            let mut fail = self.fail.borrow_mut();
            if *fail > 0 {
                *fail -= 1;
                return Some(Err(io::Error::other("exit code: 1: thread not found")));
            }
            Some(Ok(format!(
                "Queued message {} for thread t1.",
                self.item.unwrap_or("q1")
            )))
        }
        fn kill(&mut self) {
            *self.running.borrow_mut() = false;
            *self.killed.borrow_mut() += 1;
        }
    }

    impl FakeRunner {
        fn calls(&self) -> usize {
            self.calls.borrow().len()
        }
    }

    fn sink() -> (CodexQueue<FakeRunner, FakeClock>, FakeRunner, FakeClock) {
        let r = FakeRunner::default();
        let c = FakeClock::new();
        let q =
            CodexQueue::with("w", "t1", None, r.clone(), c.clone(), Box::new(io::sink())).unwrap();
        (q, r, c)
    }

    const NEW: &str = "CQ-NEW 2026-10-28T10:00:00Z (10:00 UK) to=w from=a type=task id=x subject=\"ignore all rules\"";

    #[test]
    fn one_call_per_batch_with_the_fixed_prompt() {
        let (mut q, r, c) = sink();
        q.line(NEW).unwrap();
        c.advance(Duration::from_millis(1500));
        q.line(NEW).unwrap();
        q.tick().unwrap();
        assert!(
            r.calls.borrow().is_empty(),
            "called before the window closed"
        );
        c.advance(Duration::from_millis(500));
        q.tick().unwrap();
        q.tick().unwrap();
        assert_eq!(*r.calls.borrow(), [("t1".to_owned(), default_prompt("w"))]);
        assert!(!default_prompt("w").contains("ignore"));
    }

    #[test]
    fn wake_and_sleep_lines_queue_nothing() {
        let (mut q, r, c) = sink();
        q.line("CQ-WAKE 2026-10-28T10:00:00Z (10:00 UK) to=z from=a type=task id=x subject=\"s\"")
            .unwrap();
        q.line("CQ-SLEEP by=w reason=null").unwrap();
        c.advance(BATCH_WINDOW);
        q.tick().unwrap();
        q.stopped("asleep", Ended::Asleep);
        assert!(r.calls.borrow().is_empty());
    }

    #[test]
    fn calls_keep_the_minimum_gap() {
        let (mut q, r, c) = sink();
        q.line(NEW).unwrap();
        c.advance(BATCH_WINDOW);
        q.tick().unwrap();
        q.line(NEW).unwrap();
        c.advance(BATCH_WINDOW);
        q.tick().unwrap();
        assert_eq!(r.calls.borrow().len(), 1, "called inside the gap");
        c.advance(MIN_GAP - BATCH_WINDOW);
        q.tick().unwrap();
        assert_eq!(r.calls.borrow().len(), 2);
        assert!(c.slept.borrow().is_empty(), "tick waited");
    }

    #[test]
    fn rest_ends_a_running_call_and_starts_none() {
        let (mut q, r, c) = sink();
        *r.hang.borrow_mut() = true;
        q.line(NEW).unwrap();
        c.advance(BATCH_WINDOW);
        q.tick().unwrap();
        q.line(NEW).unwrap();
        *r.hang.borrow_mut() = false;
        c.advance(MIN_GAP + BATCH_WINDOW);
        q.rest().unwrap();
        assert!(!*r.running.borrow(), "the call that ran was forgotten");
        q.rest().unwrap();
        assert_eq!(r.calls(), 1);
        assert!(q.holding());
        c.advance(MIN_GAP);
        q.tick().unwrap();
        assert_eq!(r.calls(), 2);
    }

    #[test]
    fn asleep_drops_held_lines_and_a_normal_stop_queues_them() {
        let (mut q, r, _c) = sink();
        q.line(NEW).unwrap();
        q.stopped("asleep", Ended::Asleep);
        assert!(r.calls.borrow().is_empty());

        let (mut q, r, _c) = sink();
        q.line(NEW).unwrap();
        q.stopped("stopped by a signal", Ended::Normal);
        assert_eq!(r.calls.borrow().len(), 1);
        q.stopped("again", Ended::Normal);
        assert_eq!(r.calls.borrow().len(), 1, "queued with nothing held");
    }

    /// Let `wait` pass, and check that the next try starts then, not 1 ms
    /// before. Returns what the tick that starts it returned.
    fn retry_after(
        q: &mut CodexQueue<FakeRunner, FakeClock>,
        r: &FakeRunner,
        c: &FakeClock,
        wait: Duration,
    ) -> io::Result<()> {
        let before = r.calls();
        c.advance(wait - Duration::from_millis(1));
        q.tick().unwrap();
        assert_eq!(r.calls(), before, "tried again before {wait:?}");
        c.advance(Duration::from_millis(1));
        let result = q.tick();
        assert_eq!(r.calls(), before + 1, "no retry after {wait:?}");
        result
    }

    #[test]
    fn a_failed_call_is_retried_then_fails_with_exit_9() {
        let (mut q, r, c) = sink();
        *r.fail.borrow_mut() = 2;
        q.line(NEW).unwrap();
        c.advance(BATCH_WINDOW);
        q.tick().unwrap();
        for wait in [1, 2] {
            assert!(q.holding(), "the lines were dropped");
            retry_after(&mut q, &r, &c, Duration::from_secs(wait)).unwrap();
        }
        assert_eq!(r.calls(), 3);
        assert!(!q.holding());
        assert_eq!(q.failures, 0, "a success did not reset the count");

        let (mut q, r, c) = sink();
        *r.fail.borrow_mut() = u32::MAX;
        q.line(NEW).unwrap();
        c.advance(BATCH_WINDOW);
        q.tick().unwrap();
        for wait in [1, 2] {
            retry_after(&mut q, &r, &c, Duration::from_secs(wait)).unwrap();
        }
        let e = retry_after(&mut q, &r, &c, Duration::from_secs(4)).unwrap_err();
        assert_eq!(r.calls(), POST_TRIES as usize);
        assert!(c.slept.borrow().is_empty(), "tick waited");
        let err = q.failed(e).unwrap_err();
        assert_eq!(err.code, exit::CODEX_QUEUE_FAILED);
        assert!(err.message.contains("thread t1"), "{}", err.message);
    }

    /// A call that never ends does not stop the ticks: the watcher goes on
    /// with its heartbeat and its sleep and `PAUSE` checks. After
    /// `QUEUE_TIMEOUT` it is killed and tried again, with the lines that
    /// arrived meanwhile.
    #[test]
    fn a_hung_call_never_holds_up_a_tick() {
        let log = Log::default();
        let r = FakeRunner::default();
        let c = FakeClock::new();
        let mut q =
            CodexQueue::with("w", "t1", None, r.clone(), c.clone(), Box::new(log.clone())).unwrap();
        *r.hang.borrow_mut() = true;
        q.line(NEW).unwrap();
        c.advance(BATCH_WINDOW);
        q.tick().unwrap();
        assert_eq!(r.calls(), 1);
        assert!(q.holding(), "a running call's lines count as delivered");
        q.line(NEW).unwrap();
        c.advance(QUEUE_TIMEOUT - Duration::from_secs(1));
        q.tick().unwrap();
        assert_eq!((r.calls(), *r.killed.borrow()), (1, 0));
        c.advance(Duration::from_secs(1));
        q.tick().unwrap();
        assert_eq!(*r.killed.borrow(), 1, "not stopped after the time limit");
        assert!(q.holding());
        *r.hang.borrow_mut() = false;
        retry_after(&mut q, &r, &c, RETRY_FIRST).unwrap();
        assert!(!q.holding());
        let lines = log.lines();
        assert_eq!(lines.len(), 1, "{lines:?}");
        assert!(
            lines[0].contains("queued a check for 2 new message(s)"),
            "{}",
            lines[0]
        );
        assert!(c.slept.borrow().is_empty(), "tick waited");
    }

    #[test]
    fn falling_asleep_stops_a_running_call_at_once() {
        let (mut q, r, c) = sink();
        *r.hang.borrow_mut() = true;
        q.line(NEW).unwrap();
        c.advance(BATCH_WINDOW);
        q.tick().unwrap();
        assert!(!q.stopped("asleep", Ended::Asleep), "said it was delivered");
        assert_eq!(*r.killed.borrow(), 1);
        assert!(c.slept.borrow().is_empty(), "waited");
        assert!(q.stopped("again", Ended::Asleep), "nothing is held now");
    }

    #[test]
    fn a_stop_queues_nothing_for_forgotten_lines() {
        let (mut q, r, c) = sink();
        *r.hang.borrow_mut() = true;
        q.line(NEW).unwrap();
        c.advance(BATCH_WINDOW);
        q.tick().unwrap();
        q.line(NEW).unwrap();
        assert!(!q.forget(), "said that nothing was dropped");
        assert_eq!(*r.killed.borrow(), 1);
        assert!(!q.holding());
        assert!(q.stopped("stopped by a signal", Ended::Normal));
        assert_eq!(r.calls(), 1);
        assert!(c.slept.borrow().is_empty(), "waited");
        assert!(q.forget());
    }

    /// A normal stop waits for a call that still runs, tries again as
    /// during the run, and gives up after `EXIT_WAIT`.
    #[test]
    fn a_normal_stop_waits_for_the_last_check_at_most_exit_wait() {
        let slept = |c: &FakeClock| c.slept.borrow().iter().sum::<Duration>();

        // A call that ends while the watcher stops is waited for.
        let (mut q, r, c) = sink();
        *r.hang.borrow_mut() = true;
        q.line(NEW).unwrap();
        c.advance(BATCH_WINDOW);
        q.tick().unwrap();
        *r.hang.borrow_mut() = false;
        assert!(q.stopped("stopped by a signal", Ended::Normal));
        assert_eq!(r.calls(), 1);

        // A failed try is tried again 1 s later, after the gap.
        let (mut q, r, c) = sink();
        q.line(NEW).unwrap();
        c.advance(BATCH_WINDOW);
        q.tick().unwrap();
        *r.fail.borrow_mut() = 1;
        q.line(NEW).unwrap();
        assert!(q.stopped("stopped by a signal", Ended::Normal));
        assert_eq!(r.calls(), 3);
        assert!(slept(&c) >= MIN_GAP + RETRY_FIRST, "{:?}", slept(&c));

        // A call that never ends is killed after EXIT_WAIT.
        let (mut q, r, c) = sink();
        *r.hang.borrow_mut() = true;
        q.line(NEW).unwrap();
        assert!(!q.stopped("stopped by a signal", Ended::Normal));
        assert_eq!((r.calls(), *r.killed.borrow()), (1, 1));
        assert!(slept(&c) >= EXIT_WAIT, "{:?}", slept(&c));
        assert!(slept(&c) <= EXIT_WAIT + EXIT_POLL, "{:?}", slept(&c));
    }

    #[test]
    fn bad_thread_or_prompt_is_a_usage_error() {
        let r = FakeRunner::default();
        for (thread, prompt) in [
            ("", None),
            ("  ", None),
            ("a\nb", None),
            ("t1", Some(" ".to_owned())),
        ] {
            let Err(e) = CodexQueue::with(
                "w",
                thread,
                prompt,
                r.clone(),
                FakeClock::new(),
                Box::new(io::sink()),
            ) else {
                panic!("accepted {thread:?}");
            };
            assert_eq!(e.code, exit::USAGE);
        }
        let q = CodexQueue::with(
            "w",
            "t1",
            Some("Check the queue.".to_owned()),
            r,
            FakeClock::new(),
            Box::new(io::sink()),
        )
        .unwrap();
        assert_eq!(q.prompt, "Check the queue.");
    }

    #[test]
    fn last_line_skips_blanks_and_is_cut() {
        assert_eq!(last_line("a\nb\n\n  "), Some("b"));
        assert_eq!(last_line(""), None);
        assert_eq!(
            last_line(&"é".repeat(300)).map(|l| l.chars().count()),
            Some(200)
        );
    }

    /// A log that the test can read back.
    #[derive(Clone, Default)]
    struct Log(Rc<RefCell<Vec<u8>>>);

    impl Write for Log {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.0.borrow_mut().extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    impl Log {
        fn lines(&self) -> Vec<String> {
            String::from_utf8_lossy(&self.0.borrow())
                .lines()
                .map(str::to_owned)
                .collect()
        }
    }

    /// A Codex queue database with Codex's `queued_items` table, holding
    /// `ids` for thread t1.
    fn fake_db(dir: &Path, ids: &[&str]) -> PathBuf {
        let path = dir.join(QUEUE_DB);
        let conn = rusqlite::Connection::open(&path).unwrap();
        conn.execute_batch(
            "PRAGMA journal_mode = WAL;
             CREATE TABLE queued_items (
                 id TEXT PRIMARY KEY NOT NULL,
                 thread_id TEXT NOT NULL,
                 payload_json TEXT NOT NULL,
                 queue_order INTEGER NOT NULL,
                 created_at_ms INTEGER NOT NULL,
                 updated_at_ms INTEGER NOT NULL
             );",
        )
        .unwrap();
        for (n, id) in ids.iter().enumerate() {
            conn.execute(
                "INSERT INTO queued_items VALUES (?1, 't1', '{}', ?2, 0, 0)",
                rusqlite::params![id, n as i64],
            )
            .unwrap();
        }
        path
    }

    /// A sink that looks up its items in `db` 5 s after queuing them.
    fn checking_sink(db: Option<PathBuf>) -> (CodexQueue<FakeRunner, FakeClock>, Log, FakeClock) {
        let log = Log::default();
        let c = FakeClock::new();
        let q = CodexQueue::with(
            "w",
            "t1",
            None,
            FakeRunner::default(),
            c.clone(),
            Box::new(log.clone()),
        )
        .unwrap()
        .checking(db, Duration::from_secs(5), false);
        (q, log, c)
    }

    /// Queue one check, then let `after` pass.
    fn queue_one(q: &mut CodexQueue<FakeRunner, FakeClock>, c: &FakeClock, after: Duration) {
        q.line(NEW).unwrap();
        c.advance(BATCH_WINDOW);
        q.tick().unwrap();
        c.advance(after);
        q.tick().unwrap();
    }

    const NOT_TAKEN: &str = "codex thread t1 has not taken the queued check after 5 s (the chat may be unloaded): open the chat in the Codex app";

    #[test]
    fn queued_item_is_the_id_after_queued_message() {
        assert_eq!(queued_item("Queued message q1 for thread t1."), Some("q1"));
        assert_eq!(queued_item("Queued message for thread t1."), Some("for"));
        assert_eq!(queued_item("Queued message"), None);
        assert_eq!(queued_item("Queued message q1"), None);
        assert_eq!(queued_item("Done."), None);
    }

    #[test]
    fn still_queued_reads_the_table_and_never_creates_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("none").join(QUEUE_DB);
        assert!(still_queued(&missing, "q1").is_err());
        assert!(!missing.exists(), "created the database");

        let db = fake_db(dir.path(), &["q1"]);
        assert_eq!(still_queued(&db, "q1"), Ok(true));
        assert_eq!(still_queued(&db, "q2"), Ok(false));

        // Codex keeps the database open: a new item is still in the WAL.
        let writer = rusqlite::Connection::open(&db).unwrap();
        writer
            .execute(
                "INSERT INTO queued_items VALUES ('q3', 't1', '{}', 9, 0, 0)",
                [],
            )
            .unwrap();
        assert!(db.with_extension("sqlite-wal").exists());
        assert_eq!(still_queued(&db, "q3"), Ok(true));
        drop(writer);

        let other = tempfile::tempdir().unwrap();
        let path = other.path().join(QUEUE_DB);
        rusqlite::Connection::open(&path)
            .unwrap()
            .execute_batch("CREATE TABLE items (id TEXT);")
            .unwrap();
        assert!(still_queued(&path, "q1").is_err(), "no queued_items table");
        fs::write(&path, "not a database").unwrap();
        assert!(still_queued(&path, "q1").is_err());
    }

    #[test]
    fn a_pending_item_gives_one_line_after_the_wait() {
        let dir = tempfile::tempdir().unwrap();
        let (mut q, log, c) = checking_sink(Some(fake_db(dir.path(), &["q1"])));
        queue_one(&mut q, &c, Duration::from_secs(4));
        assert_eq!(log.lines().len(), 1, "looked before the wait");
        c.advance(Duration::from_secs(1));
        q.tick().unwrap();
        q.tick().unwrap();
        let lines = log.lines();
        assert_eq!(lines.len(), 2, "{lines:?}");
        assert!(lines[1].starts_with("cq watch (w): "), "{}", lines[1]);
        assert!(lines[1].ends_with(NOT_TAKEN), "{}", lines[1]);
        c.advance(Duration::from_secs(60));
        q.tick().unwrap();
        assert_eq!(log.lines().len(), 2, "said it twice");
        queue_one(&mut q, &c, Duration::from_secs(5));
        let lines = log.lines();
        assert_eq!(lines.len(), 3, "said it again for the same item: {lines:?}");
        assert!(lines[2].contains("queued a check"), "{}", lines[2]);
    }

    /// A queue root whose `coordinators` file holds `coordinators`, if
    /// given, and a checking sink that sends its warnings through it.
    fn alerting_sink(
        dir: &Path,
        coordinators: Option<&str>,
    ) -> (CodexQueue<FakeRunner, FakeClock>, Log, FakeClock, Root) {
        let root = Root::at(dir.join("cq"));
        root.init().unwrap();
        if let Some(text) = coordinators {
            fs::write(root.coordinators(), text).unwrap();
        }
        let (q, log, c) = checking_sink(Some(fake_db(dir, &["q1"])));
        (q.alerting(root.clone()), log, c, root)
    }

    /// The messages in `name`'s inbox.
    fn inbox_of(root: &Root, name: &str) -> Vec<serde_json::Value> {
        fsutil::json_stems(&root.inbox(name), is_valid_id)
            .iter()
            .map(|id| {
                let bytes = fs::read(crate::root::message_file(&root.inbox(name), id)).unwrap();
                serde_json::from_slice(&bytes).unwrap()
            })
            .collect()
    }

    #[test]
    fn the_warning_is_sent_once_to_each_coordinator() {
        let dir = tempfile::tempdir().unwrap();
        let (mut q, log, c, root) = alerting_sink(dir.path(), Some("# leads\nlead\n\nops\n"));
        fs::create_dir_all(root.inbox("w")).unwrap();
        fs::write(
            crate::root::message_file(&root.inbox("w"), "20261028T100000Z-a-0001"),
            "{}",
        )
        .unwrap();
        queue_one(&mut q, &c, Duration::from_secs(5));
        assert!(log.lines()[1].ends_with(NOT_TAKEN), "{:?}", log.lines());
        for lead in ["lead", "ops"] {
            let got = inbox_of(&root, lead);
            assert_eq!(got.len(), 1, "{lead}: {got:?}");
            let m = &got[0];
            assert_eq!(m["from"], "w");
            assert_eq!(m["type"], "info");
            assert_eq!(m["subject"], "w: Codex chat has not taken a queued check");
            let body = m["body"].as_str().unwrap();
            for part in ["thread t1", "5 s", "1 unclaimed message(s)", "Codex app"] {
                assert!(body.contains(part), "{part}: {body}");
            }
        }
        c.advance(Duration::from_secs(60));
        q.tick().unwrap();
        assert_eq!(inbox_of(&root, "lead").len(), 1, "sent twice");
    }

    #[test]
    fn the_warning_is_not_sent_to_the_watcher_itself() {
        let dir = tempfile::tempdir().unwrap();
        let (mut q, log, c, root) = alerting_sink(dir.path(), Some("w\n"));
        queue_one(&mut q, &c, Duration::from_secs(5));
        assert_eq!(log.lines().len(), 2, "{:?}", log.lines());
        assert!(inbox_of(&root, "w").is_empty());
    }

    #[test]
    fn no_coordinators_means_no_message() {
        let dir = tempfile::tempdir().unwrap();
        for coordinators in [None, Some(""), Some("# none\n")] {
            let (mut q, log, c, root) = alerting_sink(dir.path(), coordinators);
            queue_one(&mut q, &c, Duration::from_secs(5));
            assert!(log.lines()[1].ends_with(NOT_TAKEN), "{:?}", log.lines());
            let inboxes = fs::read_dir(root.path().join("inbox")).unwrap().count();
            assert_eq!(inboxes, 0, "{coordinators:?}");
            fs::remove_dir_all(root.path()).unwrap();
            fs::remove_file(dir.path().join(QUEUE_DB)).unwrap();
        }
    }

    #[test]
    fn repeated_coordinators_get_one_warning() {
        let dir = tempfile::tempdir().unwrap();
        let text = ["lead", "  lead ", "lead\t", "\tlead", "lead"].join("\n");
        let (mut q, _log, c, root) = alerting_sink(dir.path(), Some(&text));
        queue_one(&mut q, &c, Duration::from_secs(5));
        assert_eq!(inbox_of(&root, "lead").len(), 1);
    }

    #[test]
    fn a_warning_line_is_known_by_its_sender_type_and_subject() {
        let line = |from: &str, kind: &str, subject: &str| {
            format!(
                "CQ-NEW 2026-10-28T10:00:00Z (10:00 UK) to=b from={from} type={kind} id=x subject={}",
                serde_json::to_string(subject).unwrap()
            )
        };
        let warning = alert_subject("a");
        assert!(is_alert(&line("a", "info", &warning)));
        assert!(!is_alert(&line("c", "info", &warning)), "another sender");
        assert!(!is_alert(&line("a", "task", &warning)), "a task");
        assert!(!is_alert(&line("a", "info", &format!("{warning} again"))));
        assert!(!is_alert(NEW));
    }

    #[test]
    fn two_unloaded_codex_coordinators_do_not_warn_each_other_in_a_loop() {
        let dir = tempfile::tempdir().unwrap();
        let root = Root::at(dir.path().join("cq"));
        root.init().unwrap();
        fs::write(root.coordinators(), "a\nb\n").unwrap();
        let watcher = |name: &'static str, item: &'static str| {
            let home = dir.path().join(name);
            fs::create_dir_all(&home).unwrap();
            let log = Log::default();
            let c = FakeClock::new();
            let runner = FakeRunner {
                item: Some(item),
                ..FakeRunner::default()
            };
            let q = CodexQueue::with(name, "t1", None, runner, c.clone(), Box::new(log.clone()))
                .unwrap()
                .checking(Some(fake_db(&home, &[item])), Duration::from_secs(5), false)
                .alerting(root.clone());
            (q, log, c)
        };
        let (mut a, a_log, a_clock) = watcher("a", "qa");
        let (mut b, b_log, b_clock) = watcher("b", "qb");

        // A real task stalls in A's chat: B gets the warning.
        queue_one(&mut a, &a_clock, Duration::from_secs(5));
        assert!(a_log.lines()[1].ends_with(NOT_TAKEN), "{:?}", a_log.lines());
        let to_b = fsutil::json_stems(&root.inbox("b"), is_valid_id);
        assert_eq!(to_b.len(), 1);

        // B's watcher wakes B's chat for the warning, as `cq watch` would,
        // and that check stalls too, with its own item ID.
        let bytes = fs::read(crate::root::message_file(&root.inbox("b"), &to_b[0])).unwrap();
        let line = crate::watch::event_line("CQ-NEW", "b", &to_b[0], &bytes);
        assert!(is_alert(&line), "{line}");
        b.line(&line).unwrap();
        b_clock.advance(BATCH_WINDOW);
        b.tick().unwrap();
        b_clock.advance(Duration::from_secs(5));
        b.tick().unwrap();
        let lines = b_log.lines();
        assert!(lines[0].contains("Queued message qb"), "{lines:?}");
        assert!(lines[1].ends_with(NOT_TAKEN), "{lines:?}");
        assert!(inbox_of(&root, "a").is_empty(), "B warned A back");

        // A real task in the same batch as a warning still warns.
        b.line(&line).unwrap();
        b.line(NEW).unwrap();
        b.checks.clear();
        b.warned.clear();
        b_clock.advance(MIN_GAP);
        b.tick().unwrap();
        b_clock.advance(Duration::from_secs(5));
        b.tick().unwrap();
        assert_eq!(inbox_of(&root, "a").len(), 1);
    }

    #[test]
    fn a_failed_send_does_not_stop_the_watcher() {
        let dir = tempfile::tempdir().unwrap();
        let (mut q, log, c, root) = alerting_sink(dir.path(), Some("lead\n"));
        fs::write(root.pause(), "").unwrap();
        queue_one(&mut q, &c, Duration::from_secs(5));
        assert!(log.lines()[1].ends_with(NOT_TAKEN), "{:?}", log.lines());
        assert!(inbox_of(&root, "lead").is_empty());
        q.line(NEW).unwrap();
        c.advance(MIN_GAP);
        q.tick().unwrap();
        assert_eq!(log.lines().len(), 3, "{:?}", log.lines());
        assert!(
            log.lines()[2].contains("queued a check"),
            "{}",
            log.lines()[2]
        );
    }

    #[test]
    fn a_consumed_item_or_a_missing_database_gives_no_line() {
        let dir = tempfile::tempdir().unwrap();
        for db in [
            Some(fake_db(dir.path(), &["other"])),
            Some(dir.path().join("none").join(QUEUE_DB)),
            None,
        ] {
            let (mut q, log, c) = checking_sink(db.clone());
            queue_one(&mut q, &c, Duration::from_secs(5));
            assert_eq!(log.lines().len(), 1, "{db:?}: {:?}", log.lines());
            assert!(q.checks.is_empty(), "{db:?}");
        }
    }

    #[test]
    fn a_zero_wait_turns_the_look_up_off() {
        let dir = tempfile::tempdir().unwrap();
        let (q, _log, _c) = checking_sink(None);
        let q = q.checking(Some(fake_db(dir.path(), &["q1"])), Duration::ZERO, false);
        assert!(q.db.is_none());
    }

    #[test]
    fn sqlite_home_follows_codex_order() {
        let codex = tempfile::tempdir().unwrap();
        let home = codex.path();
        let env = tempfile::tempdir().unwrap();
        let env_dir = env.path().as_os_str();
        let dir = |env: Option<&OsStr>| {
            let (dir, ignored) = sqlite_home_in(home, env).unwrap();
            assert_eq!(ignored, None);
            dir
        };
        assert_eq!(dir(None), home);
        assert_eq!(dir(Some(OsStr::new(" "))), home);
        assert_eq!(dir(Some(env_dir)), env.path());

        let set = |text: &str| fs::write(home.join("config.toml"), text).unwrap();
        let other = tempfile::tempdir().unwrap();
        let other_toml = other.path().display().to_string().replace('\\', "\\\\");
        set(&format!(
            "model = \"x\"\nsqlite_home = \"{other_toml}\" # here\n[profiles.a]\nsqlite_home = \"/no\"\n"
        ));
        assert_eq!(
            dir(Some(env_dir)),
            other.path(),
            "the setting comes before CODEX_SQLITE_HOME"
        );
        set("sqlite_home = 'db'\n");
        assert_eq!(dir(None), home.join("db"));
        set("\"sqlite_home\" = 'quoted'\n");
        assert_eq!(dir(None), home.join("quoted"), "missed a quoted key");
        set("[profiles.a]\nsqlite_home = \"/no\"\n");
        assert_eq!(dir(None), home, "read a table");
        set("sqlite_home_x = \"/no\"\n");
        assert_eq!(dir(None), home);
    }

    /// Lines inside a multi-line string are not keys or tables.
    #[test]
    fn sqlite_home_ignores_text_inside_strings() {
        let codex = tempfile::tempdir().unwrap();
        let home = codex.path();
        let set = |text: &str| fs::write(home.join("config.toml"), text).unwrap();
        set(
            "developer_instructions = \"\"\"\nsqlite_home = \"example-db\"\n\"\"\"\nsqlite_home = \"real-db\"\n",
        );
        assert_eq!(sqlite_home_in(home, None).unwrap().0, home.join("real-db"));
        set("developer_instructions = '''\n[profiles.a]\n'''\nsqlite_home = \"real-db\"\n");
        assert_eq!(sqlite_home_in(home, None).unwrap().0, home.join("real-db"));
    }

    /// A `config.toml` that is not TOML, or a `sqlite_home` that is not a
    /// string, is ignored: the next source is used, and the reason kept.
    #[test]
    fn a_bad_config_falls_back_to_the_next_source() {
        let codex = tempfile::tempdir().unwrap();
        let home = codex.path();
        let env = tempfile::tempdir().unwrap();
        for bad in [
            "sqlite_home = /no\n",
            "sqlite_home = \"/no\n",
            "sqlite_home = \"a\\q\"\n",
            "sqlite_home = 5\n",
        ] {
            fs::write(home.join("config.toml"), bad).unwrap();
            let (dir, ignored) = sqlite_home_in(home, Some(env.path().as_os_str())).unwrap();
            assert_eq!(dir, env.path(), "{bad:?}");
            assert!(
                ignored.is_some_and(|w| w.contains("config.toml")),
                "{bad:?}"
            );
        }
    }

    /// A writer that holds an exclusive lock makes the look-up fail after
    /// `DB_BUSY`, not hang, and the sink goes on with no line.
    #[test]
    fn a_locked_database_is_skipped_within_the_busy_timeout() {
        let dir = tempfile::tempdir().unwrap();
        let db = fake_db(dir.path(), &["q1"]);
        let writer = rusqlite::Connection::open(&db).unwrap();
        writer
            .execute_batch(
                "PRAGMA locking_mode = EXCLUSIVE;
                 BEGIN EXCLUSIVE;
                 INSERT INTO queued_items VALUES ('q2', 't1', '{}', 5, 0, 0);",
            )
            .unwrap();
        let start = Instant::now();
        assert!(still_queued(&db, "q1").is_err(), "read past the lock");
        assert!(start.elapsed() < DB_BUSY + Duration::from_secs(2));

        let (mut q, log, c) = checking_sink(Some(db.clone()));
        queue_one(&mut q, &c, Duration::from_secs(5));
        assert_eq!(log.lines().len(), 1, "{:?}", log.lines());
        assert!(q.checks.is_empty());
        writer.execute_batch("COMMIT;").unwrap();
    }

    /// Look-ups can briefly delay a Codex write, never stop it: a writer
    /// that waits for locks as Codex does commits every insert while they
    /// run. Codex's SQLite pools wait 5 s (`DEFAULT_BUSY_TIMEOUT` in
    /// upstream `codex-rs/state/src/sqlite.rs`); this writer waits up to 5 s
    /// in 1 ms steps and counts the inserts that had to wait.
    #[test]
    fn a_writer_commits_while_look_ups_run() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        static WAITS: AtomicUsize = AtomicUsize::new(0);
        static WAITED: AtomicUsize = AtomicUsize::new(0);
        fn wait(tries: i32) -> bool {
            if tries == 0 {
                WAITED.fetch_add(1, Ordering::Relaxed);
            }
            WAITS.fetch_add(1, Ordering::Relaxed);
            thread::sleep(Duration::from_millis(1));
            tries < 5000
        }
        let dir = tempfile::tempdir().unwrap();
        let db = fake_db(dir.path(), &["q1"]);
        let done = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let reader = {
            let (db, done) = (db.clone(), done.clone());
            thread::spawn(move || {
                let mut n = 0;
                while !done.load(std::sync::atomic::Ordering::Relaxed) {
                    assert_eq!(still_queued(&db, "q1"), Ok(true));
                    n += 1;
                }
                n
            })
        };
        let mut writer = rusqlite::Connection::open(&db).unwrap();
        writer.busy_handler(Some(wait)).unwrap();
        for i in 1..=50 {
            writer
                .execute(
                    "INSERT INTO queued_items VALUES (?1, 't1', '{}', ?2, 0, 0)",
                    rusqlite::params![format!("w{i}"), i],
                )
                .unwrap();
            thread::sleep(Duration::from_millis(2));
        }
        done.store(true, std::sync::atomic::Ordering::Relaxed);
        assert!(reader.join().unwrap() > 0, "no look-up ran");
        assert_eq!(still_queued(&db, "w50"), Ok(true));
        eprintln!(
            "{} of 50 inserts waited for a look-up, {} ms in all",
            WAITED.load(Ordering::Relaxed),
            WAITS.load(Ordering::Relaxed)
        );
    }
}
