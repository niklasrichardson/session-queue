//! The programs that `doctor` starts. Each has a time limit, and nothing of
//! it stays.

use std::io::Read;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::thread::{self, sleep};
use std::time::{Duration, Instant};

use cq::platform;

const LIMIT: Duration = Duration::from_secs(5);
const MAX_BYTES: u64 = 64 * 1024;

/// What `program` prints, or why that is not known. Without what it says
/// about an error, which nobody has checked.
pub fn output(program: &Path, args: &[&str]) -> Result<String, String> {
    output_in(program, args, LIMIT)
}

fn output_in(program: &Path, args: &[&str], limit: Duration) -> Result<String, String> {
    let mut command = Command::new(program);
    command
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let mut started =
        platform::spawn_tree(&mut command).map_err(|e| format!("it cannot be started: {e}"))?;
    let (sender, text) = mpsc::channel();
    let out = started.child.stdout.take().expect("it is a pipe");
    // It can wait for a program that was started by this one.
    thread::spawn(move || {
        let mut bytes = Vec::new();
        let result = out.take(MAX_BYTES).read_to_end(&mut bytes);
        let _ = sender.send(result.map(|_| bytes));
    });
    let until = Instant::now() + limit;
    let ended = loop {
        match started.child.try_wait() {
            Ok(None) if Instant::now() < until => sleep(Duration::from_millis(20)),
            Ok(ended) => break ended,
            Err(_) => break None,
        }
    };
    // With everything that it has started.
    let stopped = platform::stop_agent(&mut started);
    match ended {
        None if stopped.is_err() => Err("it did not end, and could not be stopped".to_owned()),
        None => Err(format!("it did not end in {} seconds", limit.as_secs())),
        Some(status) if !status.success() => Err(format!("it ended with {status}")),
        Some(_) => match text.recv_timeout(Duration::from_secs(1)) {
            Ok(Ok(bytes)) => Ok(String::from_utf8_lossy(&bytes).into_owned()),
            _ => Err("its output cannot be read".to_owned()),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The shell of this system, to run `script`.
    fn shell(script: &str, limit: Duration) -> Result<String, String> {
        #[cfg(windows)]
        let (program, flag) = (std::env::var("ComSpec").unwrap(), "/c");
        #[cfg(unix)]
        let (program, flag) = ("/bin/sh", "-c");
        output_in(Path::new(&program), &[flag, script], limit)
    }

    #[test]
    fn the_output_comes_back_and_a_failure_is_said() {
        let limit = Duration::from_secs(60);
        assert_eq!(shell("echo hello", limit).unwrap().trim(), "hello");
        let e = shell("exit 3", limit).unwrap_err();
        assert!(e.starts_with("it ended with") && e.contains('3'), "{e}");
        let e = output(Path::new("no-such-program-here"), &[]).unwrap_err();
        assert!(e.starts_with("it cannot be started"), "{e}");
    }

    #[test]
    fn a_program_that_does_not_end_is_stopped_with_all_it_started() {
        #[cfg(windows)]
        let script = "ping -n 120 127.0.0.1";
        #[cfg(unix)]
        let script = "sleep 120; echo done";
        let start = Instant::now();
        let e = shell(script, Duration::from_secs(1)).unwrap_err();
        assert_eq!(e, "it did not end in 1 seconds");
        assert!(start.elapsed() < Duration::from_secs(60));
    }
}
