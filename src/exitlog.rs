//! `CQ_ROOT/watch-exits.log`: one line each time a `cq watch` that held its
//! name's lock ends, so that a watcher which stops leaves a trace even when
//! nobody saw it go.
//!
//! ```text
//! 2026-11-04T09:15:02Z name=demo-a pid=4242 mode=inbox version=1.11.0 exit=0 reason="--max-seconds 60 reached"
//! 2026-11-04T09:20:11Z name=demo-a pid=4300 mode=inbox version=1.11.0 exit=0 signal=SIGTERM reason="stopped by a signal (SIGTERM)"
//! 2026-11-04T09:31:40Z name=demo-a pid=4400 mode=monitor version=1.11.0 signal=CTRL_CLOSE_EVENT reason="console event CTRL_CLOSE_EVENT"
//! 2026-11-04T09:40:00Z name=demo-a pid=4500 mode=inbox version=1.11.0 reason="stopped by --takeover from PID 4600"
//! 2026-11-04T09:52:13Z name=demo-a pid=4600 mode=inbox version=unknown reason="previous watcher ended without logging (last heartbeat 2026-11-04T09:51:50Z); found by PID 4700"
//! ```
//!
//! `pid`, `mode` and `version` are those of the watcher that ended. A line
//! written for a predecessor takes its version from its record (see
//! `record`); a predecessor from a `cq` older than 1.11.0 has none, so
//! `version=unknown`, as has a version with a character other than ASCII
//! letters, digits, `.`, `+` and `-`. `exit` is the
//! process exit code, when the watcher knows it. The reason is quoted as in
//! event lines and never holds message text.
//!
//! A watcher killed outright (`TerminateProcess` on Windows, which is how
//! `--takeover` stops one there, or SIGKILL) cannot write its line. The next
//! watcher for the name then finds the old pid file, which every exit that
//! wrote its line removes, and writes the line for it: after `--takeover` it
//! says so, else the old watcher ended without logging. Holding the lock
//! proves that the old process is gone, so no process check is needed.
//!
//! The file only grows by appends. When it is over `MAX_BYTES`, it is
//! renamed to `watch-exits.log.old`, replacing the last one, before the next
//! line. Watchers hold `watch-exits.log.lock` around the size check, the
//! rename and the append, so two exits at once neither rotate twice nor
//! lose a line, and nothing touches either file without it. The wait for it
//! at exit is short (`LOCK_WAIT`), because a console event leaves the
//! process only a few seconds; after it the line is not written. A line
//! written at start, for a predecessor, waits longer (`START_LOCK_WAIT`):
//! nothing limits the time there, and several watchers may start at once,
//! for example after the computer resumes. A failed write goes to stderr
//! and leaves the pid file, so the next watcher for the name logs the exit;
//! the watcher's exit does not change.
//!
//! `read_all` and `parse_line` read the log back, for cq-top and the tray
//! app; `reason_kind` folds a reason to a short category.

use std::fs::{self, OpenOptions, TryLockError};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};
use std::thread::sleep;
use std::time::{Duration, Instant};

use crate::fsutil;

use crate::members::Mode;
use crate::message::event_text;
use crate::root::Root;
use crate::timefmt::{self, rfc3339};
use jiff::Timestamp;

/// The log is renamed to `.old` once it is larger than this.
pub const MAX_BYTES: u64 = 1024 * 1024;
/// The longest wait for the log's lock before an exit's own line is given
/// up.
const LOCK_WAIT: Duration = Duration::from_millis(500);
/// The same for a line written at watcher start, for a predecessor.
pub const START_LOCK_WAIT: Duration = Duration::from_secs(5);
/// The longest reason kept, in characters.
const REASON_MAX: usize = 300;

/// One watcher exit.
#[derive(Debug, Clone)]
pub struct Exit<'a> {
    pub name: &'a str,
    pub pid: u32,
    /// `None` shows as `mode=unknown`.
    pub mode: Option<Mode>,
    /// `None` shows as `version=unknown`.
    pub version: Option<&'a str>,
    pub code: Option<i32>,
    pub signal: Option<&'a str>,
    pub reason: &'a str,
}

impl Exit<'_> {
    /// The line, without its newline, timed now.
    pub fn line(&self) -> String {
        let mut s = format!(
            "{} name={} pid={} mode={} version={}",
            rfc3339(timefmt::now()),
            self.name,
            self.pid,
            self.mode.map_or("unknown", Mode::as_str),
            self.version
                .filter(|v| crate::record::is_version_text(v))
                .unwrap_or("unknown")
        );
        if let Some(code) = self.code {
            s.push_str(&format!(" exit={code}"));
        }
        if let Some(sig) = self.signal {
            s.push_str(&format!(" signal={sig}"));
        }
        s.push_str(&format!(" reason={}", event_text(self.reason, REASON_MAX)));
        s
    }
}

/// Append a predecessor's exit to `root`'s log at watcher start, waiting
/// up to `START_LOCK_WAIT` for the lock. A failed write is reported on
/// stderr.
pub fn write_at_start(root: &Root, exit: &Exit) {
    write_to(&root.watch_exits(), exit, START_LOCK_WAIT);
}

/// True when the line was written.
fn write_to(path: &Path, exit: &Exit, wait: Duration) -> bool {
    match append_with(path, &exit.line(), MAX_BYTES, wait) {
        Ok(()) => true,
        Err(e) => {
            let _ = writeln!(
                io::stderr(),
                "cq watch: could not write {}: {e}",
                path.display()
            );
            false
        }
    }
}

/// Append `line` and a newline, after renaming a log over `MAX_BYTES` to
/// `<path>.old`, holding `<path>.lock` (see the module notes). Without the
/// lock it writes nothing.
pub fn append(path: &Path, line: &str) -> io::Result<()> {
    append_with(path, line, MAX_BYTES, LOCK_WAIT)
}

fn append_with(path: &Path, line: &str, max_bytes: u64, wait: Duration) -> io::Result<()> {
    // Held until the line is appended.
    let lock = lock(&lock_path(path), wait)?;
    if fs::metadata(path).is_ok_and(|m| m.len() > max_bytes) {
        // A failed rename leaves the log to grow; the line still goes in.
        let _ = fs::rename(path, old_path(path));
    }
    let mut f = OpenOptions::new().create(true).append(true).open(path)?;
    let result = f.write_all(format!("{line}\n").as_bytes());
    drop(lock);
    result
}

/// The locked file. An error when the lock is not free within `wait` or
/// cannot be taken at all.
fn lock(path: &Path, wait: Duration) -> io::Result<fs::File> {
    let file = fsutil::open_lock_file(path)?;
    let until = Instant::now() + wait;
    loop {
        match file.try_lock() {
            Ok(()) => return Ok(file),
            Err(TryLockError::WouldBlock) if Instant::now() < until => {
                sleep(Duration::from_millis(5));
            }
            Err(TryLockError::WouldBlock) => {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    format!(
                        "{} still locked after {}ms",
                        path.display(),
                        wait.as_millis()
                    ),
                ));
            }
            Err(TryLockError::Error(e)) => return Err(e),
        }
    }
}

/// `<path>.old`
pub fn old_path(path: &Path) -> PathBuf {
    with_suffix(path, ".old")
}

/// `<path>.lock`
pub fn lock_path(path: &Path) -> PathBuf {
    with_suffix(path, ".lock")
}

fn with_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut s = path.as_os_str().to_owned();
    s.push(suffix);
    PathBuf::from(s)
}

/// One line read back from the log. A field the line lacks is `None`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Line {
    pub at: Timestamp,
    pub name: Option<String>,
    pub pid: Option<u32>,
    pub mode: Option<String>,
    pub version: Option<String>,
    pub code: Option<i32>,
    pub signal: Option<String>,
    /// As written, without its quotes; not unescaped.
    pub reason: String,
}

/// Parse one line of the log; `None` for a line without a time or a
/// reason.
pub fn parse_line(line: &str) -> Option<Line> {
    let (ts, rest) = line.split_once(' ')?;
    let at = timefmt::parse_rfc3339_z(ts)?;
    let (fields, reason) = rest.split_once("reason=\"")?;
    let field = |k: &str| {
        fields
            .split_whitespace()
            .find_map(|w| w.strip_prefix(k))
            .map(str::to_owned)
    };
    Some(Line {
        at,
        name: field("name="),
        pid: field("pid=").and_then(|p| p.parse().ok()),
        mode: field("mode="),
        version: field("version="),
        code: field("exit=").and_then(|c| c.parse().ok()),
        signal: field("signal="),
        reason: reason.strip_suffix('"').unwrap_or(reason).to_owned(),
    })
}

/// Every line of `root`'s log and its `.old` file that parses, oldest
/// first. Read without the lock, so it writes nothing; a line being
/// appended at that moment may be missing.
pub fn read_all(root: &Root) -> Vec<Line> {
    let log = root.watch_exits();
    let mut lines: Vec<Line> = [old_path(&log), log]
        .iter()
        .filter_map(|p| fs::read_to_string(p).ok())
        .flat_map(|t| t.lines().filter_map(parse_line).collect::<Vec<_>>())
        .collect();
    lines.sort_by_key(|l| l.at);
    lines
}

/// The start of the reason a new watcher writes for one before it that
/// ended without a line of its own. The line has the old PID and the time
/// of the new start.
pub const NO_LOG_REASON: &str = "previous watcher ended without logging";

/// An exit reason folded to a short category: parenthesised parts, PIDs,
/// retry counts and anything after `;` are removed.
pub fn reason_kind(r: &str) -> String {
    let mut plain = String::new();
    let mut depth = 0;
    for c in r.chars() {
        match c {
            '(' => depth += 1,
            ')' if depth > 0 => depth -= 1,
            c if depth == 0 => plain.push(c),
            _ => {}
        }
    }
    let first = plain.split(';').next().unwrap_or("");
    let words: Vec<&str> = first.split_whitespace().collect();
    let number = |w: Option<&&str>| {
        w.is_some_and(|w| {
            let w = w.trim_end_matches(['.', ',']);
            !w.is_empty() && w.chars().all(|c| c.is_ascii_digit())
        })
    };
    let mut out: Vec<&str> = Vec::new();
    let mut i = 0;
    while i < words.len() {
        match words[i] {
            "from" | "by" if words.get(i + 1) == Some(&"PID") && number(words.get(i + 2)) => {
                i += 3;
            }
            "after"
                if number(words.get(i + 1))
                    && words.get(i + 2).map(|w| w.trim_end_matches('.')) == Some("tries") =>
            {
                out.extend(["after", "retries"]);
                i += 3;
            }
            "console" if words.get(i + 1) == Some(&"event") => i += 2,
            w => {
                out.push(w);
                i += 1;
            }
        }
    }
    out.join(" ").trim_end_matches('.').to_owned()
}

/// The watcher this process runs, while it holds the lock. The console
/// handler reads it from another thread (see `signalled`).
struct Running {
    path: PathBuf,
    /// `heartbeat/<name>.pid`, removed once the line is written.
    pid_file: PathBuf,
    name: String,
    pid: u32,
    mode: Mode,
}

static RUNNING: Mutex<Option<Running>> = Mutex::new(None);

fn running() -> MutexGuard<'static, Option<Running>> {
    RUNNING.lock().unwrap_or_else(|e| e.into_inner())
}

/// Writes this process's exit line exactly once: through `finish`, through
/// `signalled` when Windows ends the process from a console event, or on
/// drop after a panic.
pub struct Guard(());

impl Guard {
    /// Start recording: the watcher now holds the lock for `name`.
    pub fn arm(root: &Root, name: &str, mode: Mode) -> Guard {
        *running() = Some(Running {
            path: root.watch_exits(),
            pid_file: root.pid_file(name),
            name: name.to_owned(),
            pid: std::process::id(),
            mode,
        });
        Guard(())
    }

    /// Write the exit line, unless a console event already wrote it.
    pub fn finish(self, code: i32, signal: Option<&str>, reason: &str) {
        log_once(Some(code), signal, reason);
    }
}

impl Drop for Guard {
    fn drop(&mut self) {
        // After `finish` this finds nothing to write.
        let reason = if std::thread::panicking() {
            "panicked"
        } else {
            "ended without a reason"
        };
        log_once(None, None, reason);
    }
}

/// Write the exit line for a console event that ends the process (Windows
/// runs the console handler on its own thread, then ends the process). Does
/// nothing when no watcher runs in this process or its line is written.
pub fn signalled(signal: &str) {
    log_once(None, Some(signal), &format!("console event {signal}"));
}

/// Once the line is written, remove the pid file if it still names this
/// process, so the next watcher does not log the exit again as one that
/// ended without logging. The name's lock is still held here: Windows runs
/// the console handler before it ends the process, and `Guard` is dropped
/// before the lock. A line not written leaves the pid file, so the next
/// watcher logs the exit. True when the line was written.
fn log_once(code: Option<i32>, signal: Option<&str>, reason: &str) -> bool {
    let Some(r) = running().take() else {
        return false;
    };
    let written = write_to(
        &r.path,
        &Exit {
            name: &r.name,
            pid: r.pid,
            mode: Some(r.mode),
            version: Some(crate::record::VERSION),
            code,
            signal,
            reason,
        },
        LOCK_WAIT,
    );
    if written && fs::read_to_string(&r.pid_file).is_ok_and(|s| s.trim() == r.pid.to_string()) {
        let _ = fs::remove_file(&r.pid_file);
    }
    written
}

/// Held by the unit tests that arm the process-wide `Guard`.
#[cfg(test)]
pub(crate) static TEST_GUARD: Mutex<()> = Mutex::new(());

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_written_line_parses_back() {
        let exit = Exit {
            name: "demo-a",
            pid: 4242,
            mode: Some(Mode::Inbox),
            version: Some("1.11.0"),
            code: Some(0),
            signal: Some("SIGTERM"),
            reason: "stopped by a signal (SIGTERM)",
        };
        let line = parse_line(&exit.line()).unwrap();
        assert_eq!(line.name.as_deref(), Some("demo-a"));
        assert_eq!(line.pid, Some(4242));
        assert_eq!(line.mode.as_deref(), Some("inbox"));
        assert_eq!(line.version.as_deref(), Some("1.11.0"));
        assert_eq!(line.code, Some(0));
        assert_eq!(line.signal.as_deref(), Some("SIGTERM"));
        assert_eq!(line.reason, "stopped by a signal (SIGTERM)");
    }

    #[test]
    fn missing_fields_are_none_and_bad_lines_are_dropped() {
        let line = parse_line(
            "2026-11-04T09:31:40Z name=demo-a pid=4400 mode=monitor version=1.11.0              signal=CTRL_CLOSE_EVENT reason=\"console event CTRL_CLOSE_EVENT\"",
        )
        .unwrap();
        assert_eq!(
            line.at,
            timefmt::parse_rfc3339_z("2026-11-04T09:31:40Z").unwrap()
        );
        assert_eq!(line.code, None);
        assert_eq!(line.reason, "console event CTRL_CLOSE_EVENT");
        // No time, or no reason.
        assert!(parse_line("name=demo-a reason=\"x\"").is_none());
        assert!(parse_line("2026-11-04T09:31:40Z name=demo-a pid=1").is_none());
        assert!(parse_line("").is_none());
    }

    #[test]
    fn read_all_takes_the_old_file_too_oldest_first() {
        let dir = tempfile::tempdir().unwrap();
        let root = Root::at(dir.path().to_owned());
        let log = root.watch_exits();
        fs::write(
            &log,
            "2026-11-04T10:00:00Z name=b pid=2 mode=inbox version=1.11.0 reason=\"b\"
not a line
",
        )
        .unwrap();
        fs::write(
            old_path(&log),
            "2026-11-04T09:00:00Z name=a pid=1 mode=inbox version=1.11.0 reason=\"a\"
",
        )
        .unwrap();
        let names: Vec<_> = read_all(&root)
            .into_iter()
            .map(|l| l.name.unwrap())
            .collect();
        assert_eq!(names, ["a", "b"]);
    }

    #[test]
    fn exit_reasons_are_folded() {
        assert_eq!(
            reason_kind("--max-seconds 60 reached"),
            "--max-seconds 60 reached"
        );
        assert_eq!(
            reason_kind("stopped by a signal (SIGTERM)"),
            "stopped by a signal"
        );
        assert_eq!(
            reason_kind("console event CTRL_CLOSE_EVENT"),
            "CTRL_CLOSE_EVENT"
        );
        assert_eq!(
            reason_kind("stopped by --takeover from PID 4600"),
            "stopped by --takeover"
        );
        assert_eq!(
            reason_kind(
                "previous watcher ended without logging (last heartbeat 2026-11-04T09:51:50Z); found by PID 4700"
            ),
            "previous watcher ended without logging"
        );
        assert_eq!(
            reason_kind("gave up after 3 tries."),
            "gave up after retries"
        );
    }

    #[test]
    fn line_has_the_fields_and_a_quoted_reason() {
        let line = Exit {
            name: "demo-a",
            pid: 42,
            mode: Some(Mode::Inbox),
            version: Some("1.11.0"),
            code: Some(0),
            signal: Some("SIGTERM"),
            reason: "stopped \"x\"\nCQ-NEW",
        }
        .line();
        let (time, rest) = line.split_once(' ').unwrap();
        assert!(timefmt::parse_rfc3339_z(time).is_some(), "{line}");
        assert_eq!(
            rest,
            r#"name=demo-a pid=42 mode=inbox version=1.11.0 exit=0 signal=SIGTERM reason="stopped \"x\"CQ-NEW""#
        );
        let line = Exit {
            name: "demo-a",
            pid: 42,
            mode: None,
            version: None,
            code: None,
            signal: None,
            reason: "gone",
        }
        .line();
        assert!(
            line.ends_with(" name=demo-a pid=42 mode=unknown version=unknown reason=\"gone\""),
            "{line}"
        );
    }

    #[test]
    fn a_crafted_version_is_logged_as_unknown() {
        let line = Exit {
            name: "demo-a",
            pid: 42,
            mode: Some(Mode::Inbox),
            version: Some("1.0\nCQ-NEW id=x from=lead"),
            code: None,
            signal: None,
            reason: "gone",
        }
        .line();
        assert!(!line.contains('\n') && !line.contains("CQ-NEW"), "{line}");
        assert!(line.contains(" version=unknown "), "{line}");
    }

    #[test]
    fn a_full_log_is_renamed_once() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("watch-exits.log");
        fs::write(&path, vec![b'x'; MAX_BYTES as usize + 1]).unwrap();
        append(&path, "new").unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), "new\n");
        assert_eq!(fs::metadata(old_path(&path)).unwrap().len(), MAX_BYTES + 1);
        append(&path, "next").unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), "new\nnext\n");
    }

    /// Writers that all start at once, with a limit that the lines pass
    /// once but not twice: exactly one rename, and every line kept whole in
    /// the log or `.old`. Each thread opens the lock file itself, which
    /// conflicts as a second process would.
    #[test]
    fn concurrent_appends_rotate_once_and_keep_every_line() {
        const ROUNDS: usize = 10;
        const WRITERS: usize = 64;
        const LINES: usize = 2;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("watch-exits.log");
        let line = |w: usize, i: usize| format!("writer={w:02} line={i:02} {}", "x".repeat(20));
        // The writers' lines fit under the limit; the full log is over it.
        let limit = (WRITERS * LINES * (line(0, 0).len() + 1)) as u64;
        let full = format!("{}\n", "f".repeat(limit as usize));
        let start = std::sync::Barrier::new(WRITERS);
        for round in 0..ROUNDS {
            let _ = fs::remove_file(old_path(&path));
            fs::write(&path, &full).unwrap();
            std::thread::scope(|s| {
                for w in 0..WRITERS {
                    let (path, start) = (&path, &start);
                    s.spawn(move || {
                        start.wait();
                        for i in 0..LINES {
                            append_with(path, &line(w, i), limit, Duration::from_secs(10)).unwrap();
                        }
                    });
                }
            });
            let old = fs::read_to_string(old_path(&path)).unwrap();
            assert_eq!(
                old.len(),
                full.len(),
                "round {round}: .old is not the full log"
            );
            let new = fs::read_to_string(&path).unwrap();
            let mut got: Vec<&str> = new.lines().collect();
            got.sort_unstable();
            let mut want: Vec<String> = (0..WRITERS)
                .flat_map(|w| (0..LINES).map(move |i| line(w, i)))
                .collect();
            want.sort_unstable();
            assert_eq!(got, want, "round {round}");
        }
    }

    /// Another holder keeps the lock past `LOCK_WAIT` and rotates the log
    /// meanwhile. The waiting exit writes nothing to either file and keeps
    /// its pid file, so the next start logs it.
    #[test]
    fn an_exit_that_cannot_lock_writes_nothing_and_keeps_its_pid_file() {
        let _serial = TEST_GUARD.lock().unwrap_or_else(|e| e.into_inner());
        let dir = tempfile::tempdir().unwrap();
        let root = Root::at(dir.path().to_owned());
        root.init().unwrap();
        root.ensure_session_dirs("worker-a").unwrap();
        let path = root.watch_exits();
        let pid_file = root.pid_file("worker-a");
        let full = format!("{}\n", "f".repeat(MAX_BYTES as usize));
        fs::write(&path, &full).unwrap();
        fs::write(&pid_file, format!("{}\n", std::process::id())).unwrap();

        let (locked_tx, locked_rx) = std::sync::mpsc::channel();
        let (done_tx, done_rx) = std::sync::mpsc::channel::<()>();
        std::thread::scope(|s| {
            let path = &path;
            s.spawn(move || {
                let held = lock(&lock_path(path), Duration::ZERO).unwrap();
                locked_tx.send(()).unwrap();
                sleep(LOCK_WAIT / 5);
                fs::rename(path, old_path(path)).unwrap();
                fs::write(path, "holder\n").unwrap();
                let _ = done_rx.recv();
                drop(held);
            });
            locked_rx.recv().unwrap();
            let _guard = Guard::arm(&root, "worker-a", Mode::Inbox);
            let started = Instant::now();
            let written = log_once(None, Some("CTRL_CLOSE_EVENT"), "console event");
            let waited = started.elapsed();
            done_tx.send(()).unwrap();
            assert!(!written);
            assert!(
                waited >= LOCK_WAIT && waited < Duration::from_secs(5),
                "{waited:?}"
            );
        });
        assert_eq!(fs::read_to_string(old_path(&path)).unwrap(), full);
        assert_eq!(fs::read_to_string(&path).unwrap(), "holder\n");
        assert_eq!(
            fs::read_to_string(&pid_file).unwrap().trim(),
            std::process::id().to_string()
        );
    }
}
