//! A real stop: the supervisor runs `cq-tray --send-break PID`, which sends
//! Ctrl+Break to a child that catches it as `cq watch` does
//! (`cq::platform::install_interrupt_handler`). The child is this test
//! binary itself, running only `ctrl_break_child`. No `cq watch` runs.

#![cfg(windows)]

use std::process::Command;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use cq_tray::supervisor::{LOG_NAME, Options, Supervisor};

/// Set only for the child, so a plain `cargo test -- --ignored` does not
/// wait in it.
const CHILD: &str = "CQ_TRAY_TEST_BREAK_CHILD";
const WAIT: Duration = Duration::from_secs(30);

#[test]
fn ctrl_break_through_the_helper_stops_the_watcher() {
    let t = tempfile::tempdir().unwrap();
    let (tx, rx) = mpsc::channel();
    let options = Options {
        helper: vec![env!("CARGO_BIN_EXE_cq-tray").into()],
        stop_after: WAIT,
    };
    let sup = Supervisor::new(t.path(), options, tx);
    let mut child = Command::new(std::env::current_exe().unwrap());
    child
        .args(["ctrl_break_child", "--exact", "--ignored", "--nocapture"])
        .args(["--test-threads", "1"])
        .env(CHILD, "1");
    let running = sup.spawn("t-break", child).unwrap();
    let until = Instant::now() + WAIT;
    while !running.lines().iter().any(|l| l == "cq child ready") {
        assert!(Instant::now() < until, "the child never got ready");
        assert!(rx.try_recv().is_err(), "the child ended early");
        std::thread::sleep(Duration::from_millis(20));
    }
    let start = Instant::now();
    running.stop();
    let event = rx.recv_timeout(WAIT + WAIT).unwrap();
    let log = std::fs::read_to_string(t.path().join(LOG_NAME)).unwrap();
    // The child test passed: it saw Ctrl+Break and returned.
    assert_eq!(event.exit.code, Some(0), "{log}");
    assert!(start.elapsed() < WAIT, "{log}");
    assert!(!log.contains("ending its job"), "{log}");
    assert!(
        running
            .lines()
            .iter()
            .any(|l| l == "cq child got ctrl+break"),
        "{log}"
    );
}

/// The child: wait for Ctrl+Break, as `cq watch` does. It writes to
/// stderr: on stdout the test harness puts its own text on the same line.
#[test]
#[ignore = "run by ctrl_break_through_the_helper_stops_the_watcher"]
fn ctrl_break_child() {
    if std::env::var_os(CHILD).is_none() {
        return;
    }
    cq::platform::install_interrupt_handler().unwrap();
    eprintln!("cq child ready");
    let until = Instant::now() + WAIT;
    while !cq::platform::interrupted() {
        assert!(Instant::now() < until, "no Ctrl+Break");
        std::thread::sleep(Duration::from_millis(20));
    }
    eprintln!("cq child got ctrl+break");
}
