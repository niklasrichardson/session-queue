//! The process supervisor: starts and stops the `cq watch` processes that
//! the app owns, keeps their `cq` lines, and reports how each one ended.
//!
//! - **Start:** the absolute `cq` path and the entry's `args()`, never a
//!   shell line; `CQ_ROOT` set to the root the app reads; the session
//!   variables removed (`cq::members::remove_session_vars`, plus the
//!   Claude Code inbox variables), so a watcher is never recorded as the
//!   terminal session that started the app; the entry's working folder.
//!   On Windows, `cq::platform::spawn_watcher` puts the process in its own
//!   job, which ends it when the app ends, also on a crash.
//! - **Output:** stdout and stderr are always read, each on its own
//!   thread, so a watcher never blocks on a full pipe. Lines that start
//!   with `cq` are kept: the last 50 per watcher in memory, and all in
//!   `cq-tray.log` in the state folder (rotated at 1 MB to
//!   `cq-tray.log.old`). Other lines are dropped.
//! - **Stop:** a helper process, `cq-tray --send-break PID`, sends Ctrl+Break
//!   to the watcher (`cq::platform::send_break`). The app runs one helper
//!   at a time. If the helper fails, or the watcher still runs 70 s later
//!   (a Codex call can take 60 s), the app ends the watcher's job.
//!
//! The command, the line filter, the kept lines, the log and the
//! single-instance name build on every platform; the processes are
//! Windows only (`Supervisor`).

use std::collections::VecDeque;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use cq::Root;
use cq::inbox::{SOCKET_VAR, TOKEN_VAR};
use sha2::{Digest, Sha256};

use crate::config::Watcher;

/// How many `cq` lines the app keeps per watcher.
pub const KEEP: usize = 50;
/// The log's file name in the state folder.
pub const LOG_NAME: &str = "cq-tray.log";
/// The log's size limit; at it, the log moves to `cq-tray.log.old`.
pub const LOG_MAX: u64 = 1_000_000;
/// How long a watcher may take to end after Ctrl+Break before the app ends
/// its job. A Codex call can take 60 s.
pub const STOP_AFTER: Duration = Duration::from_secs(70);

/// The command for `watcher`: the absolute `cq` path and its arguments,
/// `CQ_ROOT` set to `root`, the session variables removed, and its working
/// folder. `takeover` adds `--takeover`; only the owner's **Take over**
/// sets it, for one start.
pub fn command(cq: &Path, watcher: &Watcher, root: &Root, takeover: bool) -> Command {
    let mut command = Command::new(cq);
    environment(&mut command, root, &watcher.cwd).args(watcher.args());
    if takeover {
        command.arg("--takeover");
    }
    command
}

/// The environment and working folder of a watcher's command.
/// `CQ_CONFIG_DIR` is inherited, if it is set: `cq` does not read it, and a
/// program that does then finds the same settings folder as the app.
fn environment<'a>(command: &'a mut Command, root: &Root, cwd: &Path) -> &'a mut Command {
    cq::members::remove_session_vars(command)
        .env_remove(SOCKET_VAR)
        .env_remove(TOKEN_VAR)
        .env(cq::root::ENV_ROOT, root.path())
        .current_dir(cwd)
}

/// Whether the app keeps an output line: it starts with `cq`.
pub fn keep(line: &str) -> bool {
    line.starts_with("cq")
}

/// The name of the single-instance mutex for the settings folder `dir`:
/// `cq-tray-` and a hash of the folder, so a test instance on its own
/// folder never clashes with the live app. The folder is made absolute by
/// name only (on Windows, `..` and `/` are resolved too; links are not),
/// without a `\\?\` prefix, and compared without case. So two spellings
/// of one folder give one name, and the name does not change when the
/// folder is created.
pub fn instance_name(dir: &Path) -> String {
    let path = std::path::absolute(dir).unwrap_or_else(|_| dir.to_owned());
    let text = path.to_string_lossy();
    let text = match text.strip_prefix(r"\\?\UNC\") {
        Some(rest) => format!(r"\\{rest}"),
        None => text.strip_prefix(r"\\?\").unwrap_or(&text).to_owned(),
    };
    let key = text.to_lowercase();
    let hash = Sha256::digest(key.as_bytes());
    let hex: String = hash[..8].iter().map(|b| format!("{b:02x}")).collect();
    format!("cq-tray-{hex}")
}

/// The last `KEEP` lines, oldest first.
#[derive(Debug, Default)]
pub struct Lines(VecDeque<String>);

impl Lines {
    pub fn push(&mut self, line: String) {
        if self.0.len() == KEEP {
            self.0.pop_front();
        }
        self.0.push_back(line);
    }

    pub fn last(&self) -> Option<&String> {
        self.0.back()
    }

    pub fn to_vec(&self) -> Vec<String> {
        self.0.iter().cloned().collect()
    }
}

/// `cq-tray.log`: one line per kept output line and per supervisor event,
/// `TIME NAME PID TEXT`. At `max` bytes it moves to `cq-tray.log.old`,
/// which replaces the one before.
#[derive(Debug)]
pub struct Log {
    path: PathBuf,
    max: u64,
    /// Open on the first write.
    file: Option<File>,
    size: u64,
}

impl Log {
    /// The log in the state folder `dir`, rotated at `LOG_MAX`.
    pub fn new(dir: &Path) -> Log {
        Log::with_max(dir, LOG_MAX)
    }

    pub fn with_max(dir: &Path, max: u64) -> Log {
        Log {
            path: dir.join(LOG_NAME),
            max,
            file: None,
            size: 0,
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Add one line for watcher `name` with process ID `pid`.
    pub fn write(&mut self, name: &str, pid: u32, text: &str) -> io::Result<()> {
        let line = format!(
            "{} {name} {pid} {text}\n",
            cq::timefmt::rfc3339(cq::timefmt::now())
        );
        if self.file.is_some() && self.size + line.len() as u64 > self.max {
            self.file = None;
            let mut old = self.path.clone().into_os_string();
            old.push(".old");
            if fs::rename(&self.path, old).is_err() {
                // The old log may be open elsewhere. Start this one again
                // instead, so later lines are not lost too.
                File::create(&self.path)?;
            }
        }
        if self.file.is_none() {
            if let Some(dir) = self.path.parent() {
                cq::settings_dir::create(dir)?;
            }
            let file = OpenOptions::new()
                .create(true)
                .append(true)
                .open(&self.path)?;
            self.size = file.metadata()?.len();
            self.file = Some(file);
            // A log already at its limit from a run before rotates now.
            if self.size + line.len() as u64 > self.max && self.size > 0 {
                return self.write(name, pid, text);
            }
        }
        let file = self.file.as_mut().expect("opened above");
        file.write_all(line.as_bytes())?;
        self.size += line.len() as u64;
        Ok(())
    }
}

#[cfg(windows)]
pub use win::{Event, Options, Running, Supervisor};

#[cfg(windows)]
mod win {
    use std::ffi::OsString;
    use std::io::{BufRead, BufReader, Read};
    use std::os::windows::io::{AsHandle, OwnedHandle};
    use std::os::windows::process::CommandExt;
    use std::path::{Path, PathBuf};
    use std::process::{Command, Stdio};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::mpsc::Sender;
    use std::sync::{Arc, Condvar, Mutex, MutexGuard};
    use std::thread;
    use std::time::{Duration, Instant};

    use cq::platform::{self, Job};

    use super::{Lines, Log, STOP_AFTER, keep};
    use crate::policy::Exit;

    /// How long the app waits for the rest of the output once a watcher
    /// has ended. A process the watcher started can hold its pipes open
    /// for longer (an `agy` turn), so the exit does not wait for that.
    const DRAIN: Duration = Duration::from_secs(1);
    /// How long the stop helper may run before it counts as failed.
    const HELPER_AFTER: Duration = Duration::from_secs(10);
    /// The helper gets a console without a window, which it leaves.
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    /// The longest line kept, in bytes. The rest of a longer line is dropped.
    const LINE_MAX: usize = 4096;

    /// Settings for tests; the app uses `Options::new`.
    #[derive(Debug, Clone)]
    pub struct Options {
        /// The stop helper's program and first arguments; `--send-break
        /// PID` follows them.
        pub helper: Vec<OsString>,
        /// How long a watcher may take to end after the helper ran.
        pub stop_after: Duration,
    }

    impl Options {
        /// This program as the helper, and `STOP_AFTER`.
        pub fn new() -> std::io::Result<Options> {
            Ok(Options {
                helper: vec![std::env::current_exe()?.into_os_string()],
                stop_after: STOP_AFTER,
            })
        }
    }

    /// How a watcher ended.
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct Event {
        pub name: String,
        pub pid: u32,
        /// The exit code and the last kept line.
        pub exit: Exit,
        /// How long it ran.
        pub ran: Duration,
    }

    /// Starts watchers. Shared by all of them: the log, the one-helper
    /// lock and the channel for `Event`s.
    pub struct Supervisor {
        options: Arc<Options>,
        /// The state folder.
        dir: PathBuf,
        log: Arc<Mutex<Log>>,
        /// Held while a stop helper runs: one at a time.
        helper: Arc<Mutex<()>>,
        events: Sender<Event>,
    }

    impl Supervisor {
        /// A supervisor that logs to `cq-tray.log` in `dir`, the state
        /// folder, and sends an `Event` on `events` when a watcher ends.
        pub fn new(dir: &Path, options: Options, events: Sender<Event>) -> Supervisor {
            Supervisor {
                options: Arc::new(options),
                log: Arc::new(Mutex::new(Log::new(dir))),
                dir: dir.to_owned(),
                helper: Arc::new(Mutex::new(())),
                events,
            }
        }

        /// Add a line about the app itself to the log, as `cq-tray` with
        /// the app's process ID.
        pub fn note(&self, text: &str) {
            let _ = lock(&self.log).write("cq-tray", std::process::id(), text);
        }

        /// Start `command` (from `super::command`) as watcher `name`. Its
        /// stdin is empty; its stdout and stderr are read on threads. Makes
        /// the state folder if it is missing: a `codex` watcher without
        /// `cwd` runs in it.
        pub fn spawn(&self, name: &str, mut command: Command) -> std::io::Result<Running> {
            cq::settings_dir::create(&self.dir)?;
            command
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped());
            let (mut child, job) = platform::spawn_watcher(&mut command)?;
            let started = Instant::now();
            let pid = child.id();
            // Held by `Running` and by a stop thread, so Windows cannot give
            // the process ID to another process before the helper used it.
            let process = child.as_handle().try_clone_to_owned().map(Arc::new);
            let shared = Arc::new(Shared {
                name: name.to_owned(),
                pid,
                output: Mutex::new(Output {
                    lines: Lines::default(),
                    open: 2,
                }),
                output_done: Condvar::new(),
                exited: Mutex::new(false),
                exited_now: Condvar::new(),
            });
            let job = Arc::new(job);
            let process = match process {
                Ok(process) => process,
                Err(e) => {
                    let _ = job.terminate();
                    let _ = child.wait();
                    return Err(e);
                }
            };
            shared.log(&self.log, "cq-tray: started");
            for stream in [
                child
                    .stdout
                    .take()
                    .map(|s| Box::new(s) as Box<dyn Read + Send>),
                child
                    .stderr
                    .take()
                    .map(|s| Box::new(s) as Box<dyn Read + Send>),
            ] {
                let (shared, log) = (shared.clone(), self.log.clone());
                match stream {
                    Some(stream) => {
                        thread::spawn(move || read(stream, &shared, &log));
                    }
                    None => shared.close_stream(),
                }
            }
            let (waiter, log, events) = (shared.clone(), self.log.clone(), self.events.clone());
            thread::spawn(move || {
                let code = child.wait().ok().and_then(|s| s.code());
                waiter.set_exited();
                let line = waiter.drain(DRAIN);
                let said = match code {
                    Some(c) => format!("cq-tray: exited with code {c}"),
                    None => "cq-tray: exited with no code".to_owned(),
                };
                waiter.log(&log, &said);
                let _ = events.send(Event {
                    name: waiter.name.clone(),
                    pid: waiter.pid,
                    exit: Exit { code, line },
                    ran: started.elapsed(),
                });
            });
            Ok(Running {
                shared,
                job,
                process,
                stopping: AtomicBool::new(false),
                options: self.options.clone(),
                log: self.log.clone(),
                helper: self.helper.clone(),
            })
        }
    }

    /// A watcher that the supervisor started. Dropping it ends the
    /// watcher at once (its job closes), unless a stop is running, which
    /// then ends it.
    pub struct Running {
        shared: Arc<Shared>,
        job: Arc<Job>,
        process: Arc<OwnedHandle>,
        stopping: AtomicBool,
        options: Arc<Options>,
        log: Arc<Mutex<Log>>,
        helper: Arc<Mutex<()>>,
    }

    impl Running {
        pub fn pid(&self) -> u32 {
            self.shared.pid
        }

        /// The last kept `cq` lines, oldest first.
        pub fn lines(&self) -> Vec<String> {
            lock(&self.shared.output).lines.to_vec()
        }

        pub fn has_exited(&self) -> bool {
            *lock(&self.shared.exited)
        }

        /// Stop the watcher on a thread of its own, and return at once:
        /// Ctrl+Break through the helper, then the job's end if the helper
        /// fails or the watcher still runs after `stop_after`. A second
        /// call while a stop runs does nothing. The exit comes as an
        /// `Event`, as always.
        pub fn stop(&self) {
            if self.stopping.swap(true, Ordering::SeqCst) || self.has_exited() {
                return;
            }
            let (shared, job, helper) =
                (self.shared.clone(), self.job.clone(), self.helper.clone());
            let (options, log) = (self.options.clone(), self.log.clone());
            let process = self.process.clone();
            thread::spawn(move || {
                stop(&shared, &job, &helper, &options, &log);
                drop(process);
            });
        }

        /// End the watcher's job now: no Ctrl+Break, no exit line from the
        /// watcher.
        pub fn kill(&self) -> std::io::Result<()> {
            self.job.terminate()
        }
    }

    /// What the threads of one watcher share.
    struct Shared {
        name: String,
        pid: u32,
        output: Mutex<Output>,
        /// Signalled when an output stream closes.
        output_done: Condvar,
        exited: Mutex<bool>,
        /// Signalled when the process ends.
        exited_now: Condvar,
    }

    struct Output {
        lines: Lines,
        /// Output streams not closed yet.
        open: usize,
    }

    impl Shared {
        fn log(&self, log: &Mutex<Log>, text: &str) {
            // Nowhere to show a log error yet; the kept lines still work.
            let _ = lock(log).write(&self.name, self.pid, text);
        }

        fn close_stream(&self) {
            lock(&self.output).open -= 1;
            self.output_done.notify_all();
        }

        fn set_exited(&self) {
            *lock(&self.exited) = true;
            self.exited_now.notify_all();
        }

        /// Wait up to `timeout` for the process to end. True if it ended.
        fn wait_exit(&self, timeout: Duration) -> bool {
            let guard = lock(&self.exited);
            let (guard, _) = self
                .exited_now
                .wait_timeout_while(guard, timeout, |exited| !*exited)
                .unwrap_or_else(|e| e.into_inner());
            *guard
        }

        /// Wait up to `timeout` for both output streams to close, then
        /// give the last kept line.
        fn drain(&self, timeout: Duration) -> Option<String> {
            let guard = lock(&self.output);
            let (guard, _) = self
                .output_done
                .wait_timeout_while(guard, timeout, |o| o.open > 0)
                .unwrap_or_else(|e| e.into_inner());
            guard.lines.last().cloned()
        }
    }

    /// A lock that a panicked thread left poisoned still holds good data:
    /// each change under it is one step.
    fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
        m.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Read one output stream to its end, and keep its `cq` lines.
    fn read(stream: Box<dyn Read + Send>, shared: &Shared, log: &Mutex<Log>) {
        let mut reader = BufReader::new(stream);
        let mut buf = Vec::new();
        // In a line over LINE_MAX: drop the rest of it.
        let mut rest = false;
        loop {
            buf.clear();
            match reader
                .by_ref()
                .take(LINE_MAX as u64)
                .read_until(b'\n', &mut buf)
            {
                Ok(0) | Err(_) => break,
                Ok(_) => {}
            }
            let whole = buf.ends_with(b"\n");
            let skip = rest;
            rest = !whole;
            if skip {
                continue;
            }
            let text = String::from_utf8_lossy(&buf);
            let line = text.trim_end_matches(['\r', '\n']);
            if keep(line) {
                shared.log(log, line);
                lock(&shared.output).lines.push(line.to_owned());
            }
        }
        shared.close_stream();
    }

    /// The stop thread: see `Running::stop`.
    fn stop(shared: &Shared, job: &Job, helper: &Mutex<()>, options: &Options, log: &Mutex<Log>) {
        let sent = {
            let _one = lock(helper);
            if *lock(&shared.exited) {
                return;
            }
            send_break(&options.helper, shared.pid)
        };
        match sent {
            Ok(()) => {
                if shared.wait_exit(options.stop_after) {
                    return;
                }
                shared.log(
                    log,
                    &format!(
                        "cq-tray: still running {} s after Ctrl+Break; ending its job",
                        options.stop_after.as_secs()
                    ),
                );
            }
            Err(e) => shared.log(
                log,
                &format!("cq-tray: the stop helper failed ({e}); ending its job"),
            ),
        }
        if let Err(e) = job.terminate() {
            shared.log(log, &format!("cq-tray: could not end its job ({e})"));
        }
    }

    /// Run the helper `helper --send-break PID` and wait for it.
    fn send_break(helper: &[OsString], pid: u32) -> Result<(), String> {
        let (program, first) = helper.split_first().ok_or("no helper")?;
        let mut child = Command::new(program)
            .args(first)
            .arg("--send-break")
            .arg(pid.to_string())
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
            .map_err(|e| e.to_string())?;
        let until = Instant::now() + HELPER_AFTER;
        loop {
            match child.try_wait() {
                Ok(Some(status)) if status.success() => return Ok(()),
                Ok(Some(status)) => return Err(format!("exit {status}")),
                Ok(None) if Instant::now() < until => thread::sleep(Duration::from_millis(20)),
                Ok(None) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(format!("no exit after {} s", HELPER_AFTER.as_secs()));
                }
                Err(e) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(e.to_string());
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{Mode, Restart};

    fn watcher(cwd: &Path) -> Watcher {
        Watcher {
            name: "t-codex".into(),
            mode: Mode::Codex,
            id: "thread-1".into(),
            bin: cwd.join("codex.exe"),
            prompt: None,
            codex_resume: false,
            autostart: true,
            restart: Restart::OnFailure,
            cwd: cwd.to_owned(),
        }
    }

    #[test]
    fn the_command_sets_the_root_and_folder_and_removes_session_vars() {
        let t = tempfile::tempdir().unwrap();
        let root = Root::at(t.path().join("root"));
        let w = watcher(t.path());
        let cq = t.path().join("cq.exe");
        let c = command(&cq, &w, &root, false);
        assert_eq!(c.get_program(), cq.as_os_str());
        let args: Vec<_> = c.get_args().map(|a| a.to_owned()).collect();
        assert_eq!(args, w.args());
        assert_eq!(c.get_current_dir(), Some(t.path()));
        let envs: Vec<_> = c.get_envs().collect();
        assert!(envs.contains(&(
            std::ffi::OsStr::new(cq::root::ENV_ROOT),
            Some(root.path().as_os_str())
        )));
        for var in [
            SOCKET_VAR,
            TOKEN_VAR,
            "CODEX_THREAD_ID",
            "CQ_SESSION_ID",
            "CLAUDE_CODE_SESSION_ID",
        ] {
            assert!(
                envs.contains(&(std::ffi::OsStr::new(var), None)),
                "{var} not removed: {envs:?}"
            );
        }
    }

    #[test]
    fn only_takeover_adds_takeover() {
        let t = tempfile::tempdir().unwrap();
        let root = Root::at(t.path().to_owned());
        let w = watcher(t.path());
        let has = |takeover| {
            command(Path::new("cq"), &w, &root, takeover)
                .get_args()
                .any(|a| a == "--takeover")
        };
        assert!(!has(false));
        assert!(has(true));
    }

    #[test]
    fn only_lines_that_start_with_cq_are_kept() {
        assert!(keep("cq: error"));
        assert!(keep("cq watch (t) stopped: it was ended."));
        assert!(!keep("CQ-NEW id=x"));
        assert!(!keep(" cq: indented"));
        assert!(!keep("thread 'main' panicked"));
        assert!(!keep(""));
    }

    #[test]
    fn lines_keep_the_last_fifty() {
        let mut lines = Lines::default();
        for i in 0..KEEP + 5 {
            lines.push(format!("cq {i}"));
        }
        let v = lines.to_vec();
        assert_eq!(v.len(), KEEP);
        assert_eq!(v[0], "cq 5");
        assert_eq!(lines.last().unwrap(), &format!("cq {}", KEEP + 4));
    }

    #[test]
    fn the_log_rotates_at_its_limit() {
        let t = tempfile::tempdir().unwrap();
        let dir = t.path().join("logs");
        let mut log = Log::with_max(&dir, 200);
        for i in 0..10 {
            log.write("t-codex", 42, &format!("cq: line {i}")).unwrap();
        }
        let now = fs::read_to_string(dir.join(LOG_NAME)).unwrap();
        let old = fs::read_to_string(dir.join("cq-tray.log.old")).unwrap();
        assert!(now.len() <= 200 && old.len() <= 200, "{now}\n{old}");
        assert!(now.ends_with(" t-codex 42 cq: line 9\n"), "{now}");
        assert!(old.contains("cq: line"), "{old}");
        // A new log on a full file from a run before rotates first.
        let mut again = Log::with_max(&dir, now.len() as u64);
        again.write("t-codex", 42, "cq: next").unwrap();
        let after = fs::read_to_string(dir.join(LOG_NAME)).unwrap();
        assert!(
            after.ends_with("cq: next\n") && !after.contains("line 9"),
            "{after}"
        );
        assert_eq!(
            fs::read_to_string(dir.join("cq-tray.log.old")).unwrap(),
            now
        );
    }

    #[test]
    fn one_folder_gives_one_instance_name() {
        let t = tempfile::tempdir().unwrap();
        let a = instance_name(t.path());
        assert!(
            a.starts_with("cq-tray-") && a.len() == "cq-tray-".len() + 16,
            "{a}"
        );
        assert_eq!(instance_name(t.path()), a);
        assert_ne!(instance_name(&t.path().join("other")), a);
        // Windows paths have no case, and `..` is resolved by name.
        if cfg!(windows) {
            let upper = PathBuf::from(t.path().to_string_lossy().to_uppercase());
            assert_eq!(instance_name(&upper), a);
            assert_eq!(instance_name(&t.path().join("x").join("..")), a);
            let verbatim = PathBuf::from(format!(r"\\?\{}", t.path().display()));
            assert_eq!(instance_name(&verbatim), a);
        }
    }

    /// The app makes its folder after the mutex; a second start then still
    /// finds the same name.
    #[test]
    fn the_instance_name_does_not_change_when_the_folder_is_made() {
        let t = tempfile::tempdir().unwrap();
        let dir = t.path().join("app");
        let before = instance_name(&dir);
        fs::create_dir(&dir).unwrap();
        assert_eq!(instance_name(&dir), before);
    }

    /// If the old log cannot be replaced, the log starts again and keeps
    /// logging.
    #[test]
    fn the_log_goes_on_when_it_cannot_rotate() {
        let t = tempfile::tempdir().unwrap();
        // A folder with a file in it: no file can be renamed onto it.
        let old = t.path().join("cq-tray.log.old");
        fs::create_dir(&old).unwrap();
        fs::write(old.join("keep"), "x").unwrap();
        let mut log = Log::with_max(t.path(), 100);
        for i in 0..10 {
            log.write("t-codex", 42, &format!("cq: line {i}")).unwrap();
        }
        let now = fs::read_to_string(t.path().join(LOG_NAME)).unwrap();
        assert!(now.len() <= 100, "{now}");
        assert!(now.ends_with("cq: line 9\n"), "{now}");
    }

    #[cfg(windows)]
    mod windows {
        use super::super::*;
        use crate::policy::Exit;
        use std::ffi::OsString;
        use std::sync::mpsc::{self, Receiver};
        use std::time::Instant;

        /// With backslashes: cmd.exe misreads its own path written with
        /// forward slashes, and then runs the rest as other commands.
        const CMD: &str = r"C:\Windows\System32\cmd.exe";
        /// A child that runs for about a minute, with no child of its own.
        const PING: &str = r"C:\Windows\System32\ping.exe";
        /// Long enough for a slow CI runner; the tests end long before.
        const WAIT: Duration = Duration::from_secs(20);

        fn supervisor(
            log: &Path,
            helper: &[&str],
            stop_after: Duration,
        ) -> (Supervisor, Receiver<Event>) {
            let (tx, rx) = mpsc::channel();
            let options = Options {
                helper: helper.iter().map(OsString::from).collect(),
                stop_after,
            };
            (Supervisor::new(log, options, tx), rx)
        }

        fn cmd(args: &[&str]) -> Command {
            let mut c = Command::new(CMD);
            c.args(args);
            c
        }

        fn long_child() -> Command {
            let mut c = Command::new(PING);
            c.args(["-n", "60", "127.0.0.1"]);
            c
        }

        /// A batch file in `dir` with `body`, run by cmd.exe.
        fn script(dir: &Path, body: &str) -> Command {
            let path = dir.join("child.cmd");
            fs::write(&path, format!("@echo off\r\n{body}\r\n")).unwrap();
            let mut c = Command::new(CMD);
            c.arg("/c").arg(path);
            c
        }

        #[test]
        fn the_exit_code_comes_back() {
            let t = tempfile::tempdir().unwrap();
            let (sup, rx) = supervisor(t.path(), &[CMD, "/c", "exit 1"], STOP_AFTER);
            let running = sup.spawn("t-codex", cmd(&["/c", "exit 9"])).unwrap();
            let event = rx.recv_timeout(WAIT).unwrap();
            assert_eq!(event.name, "t-codex");
            assert_eq!(event.pid, running.pid());
            assert_eq!(
                event.exit,
                Exit {
                    code: Some(9),
                    line: None
                }
            );
            assert!(running.has_exited());
            let log = fs::read_to_string(t.path().join(LOG_NAME)).unwrap();
            assert!(log.contains("cq-tray: started"), "{log}");
            assert!(log.contains("cq-tray: exited with code 9"), "{log}");
        }

        #[test]
        fn output_is_filtered_and_logged() {
            let t = tempfile::tempdir().unwrap();
            let (sup, rx) = supervisor(t.path(), &[CMD, "/c", "exit 1"], STOP_AFTER);
            let body = "echo cq: one\r\necho noise\r\n1>&2 echo cq watch: two\r\n\
                        echo cq: three\r\nexit /b 3";
            let running = sup.spawn("t-codex", script(t.path(), body)).unwrap();
            let event = rx.recv_timeout(WAIT).unwrap();
            assert_eq!(event.exit.code, Some(3));
            // stdout and stderr are read on two threads: their order between
            // the two is not fixed; within one stream it is.
            let mut lines = running.lines();
            let last = event.exit.line.unwrap();
            assert!(last == "cq: three" || last == "cq watch: two", "{last}");
            let out: Vec<_> = lines
                .iter()
                .filter(|l| l.starts_with("cq: "))
                .cloned()
                .collect();
            assert_eq!(out, ["cq: one", "cq: three"]);
            lines.sort();
            assert_eq!(lines, ["cq watch: two", "cq: one", "cq: three"]);
            let log = fs::read_to_string(t.path().join(LOG_NAME)).unwrap();
            assert!(
                log.contains(" t-codex ") && log.contains("cq: one"),
                "{log}"
            );
            assert!(
                log.contains("cq watch: two") && !log.contains("noise"),
                "{log}"
            );
        }

        /// The environment and folder of `command`, as they reach a child:
        /// cmd.exe in place of `cq`, which would ignore the `watch`
        /// arguments (checked in the test above).
        #[test]
        fn the_child_gets_the_root_and_the_folder() {
            let t = tempfile::tempdir().unwrap();
            let root = Root::at(t.path().join("root"));
            let work = t.path().join("work");
            fs::create_dir(&work).unwrap();
            let path = t.path().join("child.cmd");
            fs::write(
                &path,
                "@echo off\r\necho cq root %CQ_ROOT%\r\necho cq cwd %CD%\r\n\
                 echo cq session [%CQ_SESSION_ID%]\r\n",
            )
            .unwrap();
            let mut c = Command::new(CMD);
            // Set here as if inherited; the command removes it.
            c.env("CQ_SESSION_ID", "s-1").arg("/c").arg(&path);
            environment(&mut c, &root, &work);
            let (sup, rx) = supervisor(t.path(), &[CMD, "/c", "exit 1"], STOP_AFTER);
            let running = sup.spawn("t-codex", c).unwrap();
            rx.recv_timeout(WAIT).unwrap();
            let lines = running.lines();
            assert!(
                lines.contains(&format!("cq root {}", root.path().display())),
                "{lines:?}"
            );
            assert!(
                lines.contains(&format!("cq cwd {}", work.display())),
                "{lines:?}"
            );
            assert!(lines.contains(&"cq session []".to_owned()), "{lines:?}");
        }

        #[test]
        fn a_missing_state_folder_is_made_before_the_start() {
            let t = tempfile::tempdir().unwrap();
            let state = t.path().join("state").join("tray");
            let (sup, rx) = supervisor(&state, &[CMD, "/c", "exit 1"], STOP_AFTER);
            let mut c = cmd(&["/c", "echo cq cwd %CD%"]);
            c.current_dir(&state);
            let running = sup.spawn("t-codex", c).unwrap();
            rx.recv_timeout(WAIT).unwrap();
            assert_eq!(running.lines(), [format!("cq cwd {}", state.display())]);
        }

        #[test]
        fn dropping_the_watcher_ends_the_child() {
            let t = tempfile::tempdir().unwrap();
            let (sup, rx) = supervisor(t.path(), &[CMD, "/c", "exit 1"], STOP_AFTER);
            let running = sup.spawn("t-codex", long_child()).unwrap();
            let pid = running.pid();
            assert!(rx.recv_timeout(Duration::from_millis(500)).is_err());
            let start = Instant::now();
            drop(running);
            let event = rx
                .recv_timeout(WAIT)
                .expect("the job's close ends the child");
            assert_eq!(event.pid, pid);
            assert!(start.elapsed() < WAIT);
        }

        /// Under `cargo test` no real Ctrl+Break is sent: the helper is
        /// `cmd /c exit 1`, so it fails, and the stop falls back to ending
        /// the job at once. A real Ctrl+Break needs the live check.
        #[test]
        fn a_failed_helper_ends_the_job() {
            let t = tempfile::tempdir().unwrap();
            let (sup, rx) = supervisor(t.path(), &[CMD, "/c", "exit 1"], STOP_AFTER);
            let running = sup.spawn("t-codex", long_child()).unwrap();
            let start = Instant::now();
            running.stop();
            running.stop();
            let event = rx
                .recv_timeout(WAIT)
                .expect("the kill fallback ends the child");
            // TerminateJobObject's exit code.
            assert_eq!(event.exit.code, Some(1));
            assert!(start.elapsed() < WAIT);
            let log = fs::read_to_string(t.path().join(LOG_NAME)).unwrap();
            assert!(log.contains("the stop helper failed"), "{log}");
        }

        /// The helper "succeeds" (`cmd /c exit 0`) but sends nothing, so the
        /// child runs on: the job ends after `stop_after` (short here; 70 s
        /// in the app).
        #[test]
        fn a_watcher_still_running_after_the_wait_is_ended() {
            let t = tempfile::tempdir().unwrap();
            let after = Duration::from_millis(300);
            let (sup, rx) = supervisor(t.path(), &[CMD, "/c", "exit 0"], after);
            let running = sup.spawn("t-codex", long_child()).unwrap();
            let start = Instant::now();
            running.stop();
            let event = rx
                .recv_timeout(WAIT)
                .expect("the kill fallback ends the child");
            assert_eq!(event.exit.code, Some(1));
            assert!(start.elapsed() >= after);
            let log = fs::read_to_string(t.path().join(LOG_NAME)).unwrap();
            assert!(log.contains("still running 0 s after Ctrl+Break"), "{log}");
        }

        #[test]
        fn a_stop_after_the_exit_does_nothing() {
            let t = tempfile::tempdir().unwrap();
            let (sup, rx) = supervisor(t.path(), &[CMD, "/c", "exit 1"], STOP_AFTER);
            let running = sup.spawn("t-codex", cmd(&["/c", "exit 0"])).unwrap();
            rx.recv_timeout(WAIT).unwrap();
            running.stop();
            std::thread::sleep(Duration::from_millis(200));
            let log = fs::read_to_string(t.path().join(LOG_NAME)).unwrap();
            assert!(!log.contains("stop helper"), "{log}");
        }

        #[test]
        fn a_program_that_does_not_exist_is_an_error() {
            let t = tempfile::tempdir().unwrap();
            let (sup, rx) = supervisor(t.path(), &[CMD, "/c", "exit 1"], STOP_AFTER);
            assert!(
                sup.spawn("t-codex", Command::new(t.path().join("none.exe")))
                    .is_err()
            );
            assert!(rx.recv_timeout(Duration::from_millis(100)).is_err());
        }
    }
}
