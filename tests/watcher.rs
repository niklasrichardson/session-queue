//! `cq watch`: spec tests T5, T6, T9, T10 and T14, plus the start scan,
//! rescan, deduplication, `--max-seconds` and nested Git Bash tests.

mod common;

use std::fs;
use std::path::Path;
use std::time::{Duration, Instant, SystemTime};

use common::*;

const DAY: Duration = Duration::from_secs(24 * 3600);

/// Wait until the watcher has written its first heartbeat, which happens
/// after the lock, the pid file and the file-system events are set up.
fn ready(env: &Env, name: &str) {
    assert!(
        wait_until(Duration::from_secs(10), || env
            .path(&format!("heartbeat/{name}"))
            .is_file()),
        "watcher {name} did not start"
    );
}

fn age(path: &Path) -> Duration {
    let m = fs::metadata(path).unwrap().modified().unwrap();
    SystemTime::now().duration_since(m).unwrap_or_default()
}

fn set_age(path: &Path, age: Duration) {
    let f = fs::OpenOptions::new().write(true).open(path).unwrap();
    f.set_modified(SystemTime::now() - age).unwrap();
}

#[test]
fn start_scan_finds_a_waiting_message() {
    let env = Env::new();
    let id = env.send("a", "b", "task", "waiting", "x");
    let w = env.watch("b", &[]);
    let line = w.line(Duration::from_secs(5)).expect("a CQ-NEW line");
    assert!(line.starts_with("CQ-NEW "), "{line}");
    assert_eq!(event_id(&line), id);
    assert!(line.contains(" to=b from=a type=task "), "{line}");
    assert!(line.contains(" UK) "), "{line}");
}

#[test]
fn file_system_events_find_a_new_message() {
    let env = Env::new();
    let w = env.watch("b", &[]); // rescan every 60 s
    ready(&env, "b");
    let sent = Instant::now();
    let id = env.send("a", "b", "info", "new", "x");
    let line = w.line(Duration::from_secs(5)).expect("a CQ-NEW line");
    assert_eq!(event_id(&line), id);
    assert!(sent.elapsed() < Duration::from_secs(5));
}

/// With no file-system events, the rescan still finds the message.
#[test]
fn rescan_finds_a_missed_message() {
    let env = Env::new();
    let w = env.watch("b", &["--no-fs-events", "--rescan-seconds", "2"]);
    ready(&env, "b");
    let id = env.send("a", "b", "task", "missed", "x");
    let line = w.line(Duration::from_secs(6)).expect("found by the rescan");
    assert_eq!(event_id(&line), id);
}

/// Events and rescans together report each message once.
#[test]
fn each_message_is_reported_once() {
    let env = Env::new();
    let w = env.watch("b", &["--rescan-seconds", "1"]);
    ready(&env, "b");
    let a = env.send("a", "b", "task", "one", "x");
    let b = env.send("c", "b", "task", "two", "x");
    let lines = w.lines_for(Duration::from_secs(4));
    let mut ids: Vec<&str> = lines.iter().map(|l| event_id(l)).collect();
    ids.sort();
    let mut want = vec![a.as_str(), b.as_str()];
    want.sort();
    assert_eq!(ids, want, "{lines:?}");
}

#[test]
fn max_seconds_exits_on_time() {
    let env = Env::new();
    let started = Instant::now();
    let mut w = env.watch("b", &["--max-seconds", "2"]);
    let status = w.child.wait().unwrap();
    let took = started.elapsed();
    assert!(status.success(), "{status:?}");
    assert!(
        took >= Duration::from_secs(2) && took < Duration::from_secs(5),
        "took {took:?}"
    );
    assert!(env.pid_of_watcher("b").is_none(), "pid file removed");
    let err = w.stderr_text();
    assert!(
        err.contains("cq watch: exiting: --max-seconds 2 reached"),
        "says why it exited: {err:?}"
    );
}

/// The watcher runs to `--max-seconds` when started through the nested
/// Git Bash form the Monitor uses (`bash -c "... eval '...' < /dev/null &&
/// ..."`), in which the parent of `cq.exe` is a forked bash. It never exits
/// early, and its exit is never silent.
#[cfg(windows)]
#[test]
fn nested_git_bash_watcher_runs_to_max_seconds() {
    use std::process::{Command, Stdio};

    let Some(bash) = git_bash() else { return };
    let env = Env::new();
    let cq = cq_for_bash();
    let forms = [
        format!(
            "true && eval '\"{cq}\" watch --as b --max-seconds 4 2>&1' < /dev/null && pwd -P > /dev/null"
        ),
        format!("eval '\"{cq}\" watch --as b --max-seconds 4'"),
        format!("bash -c \"eval '\\\"{cq}\\\" watch --as b --max-seconds 4 2>&1'\""),
    ];
    for form in &forms {
        let started = Instant::now();
        let out = Command::new(&bash)
            .args(["-c", form])
            .env("CQ_ROOT", env.root())
            .stdin(Stdio::null())
            .output()
            .unwrap();
        let took = started.elapsed();
        let text = format!("{}{}", stdout(&out), stderr(&out));
        assert!(out.status.success(), "{form}: {out:?}");
        assert!(
            took >= Duration::from_secs(4),
            "{form}: exited after {took:?}: {text}"
        );
        assert!(
            text.contains("exiting: --max-seconds 4 reached"),
            "{form}: {text:?}"
        );
    }
}

/// T5: nothing while `PAUSE` exists; waiting messages after it is removed.
/// `PAUSE` also refuses sends, so the message is sent before it.
#[test]
fn t5_pause() {
    let env = Env::new();
    let id = env.send("a", "b", "task", "paused", "x");
    fs::write(env.path("PAUSE"), "").unwrap();
    let w = env.watch("b", &["--rescan-seconds", "1"]);
    ready(&env, "b");
    let out = env.send_raw(&["--from", "a", "--to", "b", "--type", "task"], "s", "x");
    assert_eq!(code(&out), 5, "{}", stderr(&out));
    assert!(
        w.lines_for(Duration::from_secs(3)).is_empty(),
        "silent while paused"
    );
    fs::remove_file(env.path("PAUSE")).unwrap();
    let lines = w.lines_for(Duration::from_secs(3));
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert_eq!(event_id(&lines[0]), id);
}

/// T6: after a restart, unclaimed messages are announced once and claimed
/// ones are not.
#[test]
fn t6_restart_announces_unclaimed_once() {
    let env = Env::new();
    let claimed = env.send("a", "b", "task", "claimed", "x");
    let waiting = env.send("a", "b", "task", "waiting", "x");
    assert_eq!(code(&env.claim("b", &claimed)), 0);
    for _ in 0..2 {
        let w = env.watch("b", &["--rescan-seconds", "1"]);
        let lines = w.lines_for(Duration::from_secs(3));
        assert_eq!(lines.len(), 1, "{lines:?}");
        assert_eq!(event_id(&lines[0]), waiting);
        drop(w); // kills the watcher
    }
}

/// T9: the prune removes `done/` and `rejected/` files older than 14 days,
/// and never touches `dlq/`.
#[test]
fn t9_prune() {
    let env = Env::new();
    let make = |rel: &str, days: u32| {
        let p = env.path(rel);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(&p, "{}").unwrap();
        set_age(&p, DAY * days);
        p
    };
    let young = make("done/b/20261010T000000Z-a-0013.json", 13);
    let old = make("done/b/20261008T000000Z-a-0015.json", 15);
    let old_rejected = make("rejected/b/20261008T000000Z-a-0015.json", 15);
    let old_reason = make("rejected/b/20261008T000000Z-a-0015.reason.json", 15);
    let old_dlq = make("dlq/b/20261008T000000Z-a-0015.json", 30);
    let other = make("done/c/20261008T000000Z-a-0015.json", 15);

    // This tests pruning, not watcher startup speed. A one-second lifetime
    // can expire during file-watcher initialisation on a busy host.
    let w = env.watch("b", &["--max-seconds", "15"]);
    assert!(
        wait_until(Duration::from_secs(10), || !old.exists()
            && !old_rejected.exists()
            && !old_reason.exists()),
        "old files were not pruned before the deadline"
    );
    assert!(young.exists(), "13 days old: kept");
    assert!(!old.exists(), "15 days old: removed");
    assert!(!old_rejected.exists() && !old_reason.exists());
    assert!(old_dlq.exists(), "dlq is never pruned");
    assert!(other.exists(), "only the watcher's own directories");
    drop(w);
}

/// T10: during 65 seconds the heartbeat is never more than 30 seconds old.
#[test]
fn t10_heartbeat() {
    let env = Env::new();
    let w = env.watch("b", &["--max-seconds", "70"]);
    ready(&env, "b");
    let hb = env.path("heartbeat/b");
    let until = Instant::now() + Duration::from_secs(65);
    let mut worst = Duration::ZERO;
    while Instant::now() < until {
        worst = worst.max(age(&hb));
        let text = fs::read_to_string(&hb).unwrap_or_default();
        if !text.is_empty() {
            assert!(text.trim().ends_with('Z'), "{text:?}");
        }
        std::thread::sleep(Duration::from_millis(500));
    }
    // 1 second of tolerance for file-time resolution and the 250 ms tick.
    assert!(
        worst <= Duration::from_secs(31),
        "heartbeat was {worst:?} old"
    );
    drop(w);
}

/// A second watcher for the same name refuses; `--takeover` stops the
/// first and runs alone.
#[test]
fn single_watcher_and_takeover() {
    let env = Env::new();
    let mut first = env.watch("b", &["--rescan-seconds", "1"]);
    ready(&env, "b");
    let first_pid = env.pid_of_watcher("b").unwrap();
    assert_eq!(first_pid, first.child.id());

    let refused = env.run(&["watch", "--as", "b", "--max-seconds", "5"], None);
    assert_eq!(code(&refused), 5, "{}", stderr(&refused));
    assert!(stderr(&refused).contains("already running"));
    assert_eq!(env.pid_of_watcher("b"), Some(first_pid));

    let second = env.watch("b", &["--takeover", "--rescan-seconds", "1"]);
    assert!(
        first.closed_within(Duration::from_secs(10)),
        "first watcher stopped"
    );
    assert!(!first.child.wait().unwrap().success());
    assert!(wait_until(Duration::from_secs(5), || env
        .pid_of_watcher("b")
        == Some(second.child.id())));

    let id = env.send("a", "b", "task", "after takeover", "x");
    let lines = second.lines_for(Duration::from_secs(3));
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert_eq!(event_id(&lines[0]), id);
}

/// A `--takeover` that starts while the first watcher is still starting
/// stops it. Here the first watcher waits for the exit log's lock to log a
/// dead predecessor, which is where its pid file was not yet written
/// (#128).
#[test]
fn takeover_stops_a_watcher_that_is_still_starting() {
    use std::process::Stdio;

    let env = Env::new();
    let mut dead = env
        .cmd(&["--version"])
        .stdout(Stdio::null())
        .spawn()
        .unwrap();
    let dead_pid = dead.id();
    dead.wait().unwrap();
    fs::create_dir_all(env.path("heartbeat")).unwrap();
    fs::write(
        env.path("heartbeat/b.pid"),
        format!(
            "{dead_pid}
"
        ),
    )
    .unwrap();
    let held = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(env.path("watch-exits.log.lock"))
        .unwrap();
    held.try_lock().unwrap();

    let mut first = env.watch("b", &["--max-seconds", "60"]);
    assert!(wait_until(Duration::from_secs(10), || env
        .path("heartbeat/b.lock")
        .is_file()));
    std::thread::sleep(Duration::from_millis(500));
    let release = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_secs(3));
        drop(held);
    });
    let second = env.watch("b", &["--takeover", "--max-seconds", "60"]);
    assert!(
        first.closed_within(Duration::from_secs(10)),
        "--takeover stopped the starting watcher"
    );
    // Reap it: on macOS and Linux an unreaped child stays a zombie, which
    // `kill(pid, 0)` still finds, so `--takeover` would wait 5 seconds.
    first.child.wait().unwrap();
    assert!(wait_until(Duration::from_secs(10), || env
        .pid_of_watcher("b")
        == Some(second.child.id())));
    release.join().unwrap();
    let first_pid = first.child.id();
    assert!(wait_until(Duration::from_secs(10), || {
        fs::read_to_string(env.path("watch-exits.log")).is_ok_and(|log| {
            log.contains(&format!(
                " pid={first_pid} mode=unknown version={} reason=\"stopped by --takeover",
                env!("CARGO_PKG_VERSION")
            ))
        })
    }));
}

/// The watcher records its start token. A process whose token is another
/// has a reused ID, here faked by changing the recorded token. `--takeover`
/// leaves that process running and exits 5 (#90).
#[test]
fn takeover_leaves_a_process_with_another_start_token() {
    let env = Env::new();
    let mut first = env.watch("b", &["--max-seconds", "60"]);
    ready(&env, "b");
    let first_pid = first.child.id();
    assert_eq!(env.pid_of_watcher("b"), Some(first_pid));
    let record_path = env.path("heartbeat/b.watcher");
    let record = fs::read_to_string(&record_path).unwrap();
    let token = record
        .lines()
        .find_map(|l| l.strip_prefix("started="))
        .expect("a started line");
    let other = token.parse::<u64>().unwrap() + 1;
    fs::write(
        &record_path,
        record.replace(&format!("started={token}"), &format!("started={other}")),
    )
    .unwrap();

    let out = env.run(
        &["watch", "--as", "b", "--takeover", "--max-seconds", "5"],
        None,
    );
    assert_eq!(code(&out), 5, "{}", stderr(&out));
    assert!(
        stderr(&out).contains("still holds the lock"),
        "{}",
        stderr(&out)
    );
    assert!(
        first.child.try_wait().unwrap().is_none(),
        "first watcher still runs"
    );
    assert_eq!(env.pid_of_watcher("b"), Some(first_pid));
}

/// A pid file that names another program (a dead watcher's ID, reused) does
/// not end `--takeover` at once: once the pid file names the watcher that
/// holds the lock, it is stopped.
#[test]
fn takeover_reads_the_pid_file_again_after_another_program() {
    let env = Env::new();
    let mut first = env.watch("b", &["--max-seconds", "60"]);
    ready(&env, "b");
    let pid_file = env.path("heartbeat/b.pid");
    let first_pid = fs::read_to_string(&pid_file).unwrap();
    // The test binary is not a `cq` executable.
    fs::write(&pid_file, format!("{}\n", std::process::id())).unwrap();
    let restore = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_secs(1));
        fs::write(&pid_file, first_pid).unwrap();
    });
    let second = env.watch("b", &["--takeover", "--max-seconds", "60"]);
    assert!(
        first.closed_within(Duration::from_secs(10)),
        "--takeover stopped the first watcher"
    );
    // Reap it: on macOS and Linux an unreaped child stays a zombie, which
    // `kill(pid, 0)` still finds, so `--takeover` would wait 5 seconds.
    first.child.wait().unwrap();
    restore.join().unwrap();
    assert!(wait_until(Duration::from_secs(5), || env
        .pid_of_watcher("b")
        == Some(second.child.id())));
}

/// A pid file that names a process other than the one in the watcher
/// record (a dead watcher's ID, reused by another name's `cq`, while the
/// holder has written its record but not yet its pid file): `--takeover`
/// leaves that process and reads the pid file again.
#[test]
fn takeover_leaves_a_pid_that_the_record_does_not_name() {
    let env = Env::new();
    let mut other = env.watch("c", &["--max-seconds", "60"]);
    ready(&env, "c");
    let mut first = env.watch("b", &["--max-seconds", "60"]);
    ready(&env, "b");
    let pid_file = env.path("heartbeat/b.pid");
    let first_pid = fs::read_to_string(&pid_file).unwrap();
    fs::write(&pid_file, format!("{}\n", other.child.id())).unwrap();
    let restore = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_secs(1));
        fs::write(&pid_file, first_pid).unwrap();
    });
    let second = env.watch("b", &["--takeover", "--max-seconds", "60"]);
    assert!(
        first.closed_within(Duration::from_secs(10)),
        "--takeover stopped the first watcher"
    );
    // Reap it: on macOS and Linux an unreaped child stays a zombie, which
    // `kill(pid, 0)` still finds, so `--takeover` would wait 5 seconds.
    first.child.wait().unwrap();
    restore.join().unwrap();
    assert!(wait_until(Duration::from_secs(5), || env
        .pid_of_watcher("b")
        == Some(second.child.id())));
    assert!(
        other.child.try_wait().unwrap().is_none(),
        "c's watcher still runs"
    );
}

/// An old watcher that ignores SIGTERM (here stopped with SIGSTOP, so the
/// signal stays pending) is killed after 5 seconds. `--takeover` then
/// still waits for the lock and runs, instead of exiting 5 while the old
/// watcher dies (#138).
#[cfg(unix)]
#[test]
fn takeover_waits_for_the_lock_after_sigkill() {
    let env = Env::new();
    let mut first = env.watch("b", &["--max-seconds", "60"]);
    ready(&env, "b");
    let first_pid = first.child.id();
    let stopped = std::process::Command::new("kill")
        .args(["-STOP", &first_pid.to_string()])
        .status()
        .unwrap();
    assert!(stopped.success());

    let second = env.watch("b", &["--takeover", "--max-seconds", "60"]);
    assert!(
        first.closed_within(Duration::from_secs(15)),
        "--takeover killed the stopped watcher"
    );
    first.child.wait().unwrap();
    assert!(
        wait_until(Duration::from_secs(10), || env.pid_of_watcher("b")
            == Some(second.child.id())),
        "--takeover runs after the old watcher was killed"
    );
}

/// An install renames the live `cq` executable and copies the new one in.
/// `--takeover` still stops a watcher that runs from the renamed file.
#[test]
fn takeover_stops_watcher_with_renamed_exe() {
    use std::process::{Command, Stdio};

    let env = Env::new();
    let bin = tempfile::tempdir().unwrap();
    let name = Path::new(CQ).file_name().unwrap().to_str().unwrap();
    let copy = bin.path().join(name);
    fs::copy(CQ, &copy).unwrap();
    let mut c = Command::new(&copy);
    c.args(["watch", "--as", "b", "--rescan-seconds", "1"])
        .args(["--max-seconds", "60"])
        .env("CQ_ROOT", env.root())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let mut first = Watcher::spawn(c);
    ready(&env, "b");
    assert_eq!(env.pid_of_watcher("b"), Some(first.child.id()));

    // The running file can be renamed, also on Windows.
    fs::rename(&copy, bin.path().join(format!("{name}.old-0156"))).unwrap();

    let second = env.watch("b", &["--takeover", "--rescan-seconds", "1"]);
    assert!(
        first.closed_within(Duration::from_secs(10)),
        "--takeover stopped the watcher with the renamed exe"
    );
    assert!(!first.child.wait().unwrap().success());
    assert!(wait_until(Duration::from_secs(5), || env
        .pid_of_watcher("b")
        == Some(second.child.id())));
}

/// T14: kill only the watcher's parent. The orphaned watcher keeps its lock
/// (there is no parent check; `--max-seconds` bounds it), so a second
/// watcher without `--takeover` refuses. With `--takeover` it stops the
/// first, runs alone and reports each message once.
#[cfg(windows)]
#[test]
fn t14_parent_killed() {
    use std::process::{Command, Stdio};

    let env = Env::new();
    let mut parent = Command::new("cmd");
    parent
        .args(["/C", CQ, "watch", "--as", "b", "--rescan-seconds", "1"])
        .args(["--max-seconds", "60"])
        .env("CQ_ROOT", env.root())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let mut first = Watcher::spawn(parent);
    ready(&env, "b");
    let cmd_pid = first.child.id();
    let watcher_pid = env.pid_of_watcher("b").unwrap();
    assert_ne!(watcher_pid, cmd_pid, "cq runs as a child of cmd");

    let m1 = env.send("a", "b", "task", "before", "x");
    let line = first
        .line(Duration::from_secs(5))
        .expect("first watcher reports m1");
    assert_eq!(event_id(&line), m1);
    assert_eq!(code(&env.claim("b", &m1)), 0);

    // Kill only cmd. The orphaned cq keeps running and holds the pipe open.
    first.child.kill().unwrap();
    let _ = first.child.wait();
    assert!(
        !first.closed_within(Duration::from_secs(2)),
        "the orphaned watcher is still running"
    );
    assert_eq!(env.pid_of_watcher("b"), Some(watcher_pid));
    let refused = env.run(&["watch", "--as", "b", "--max-seconds", "5"], None);
    assert_eq!(code(&refused), 5, "{}", stderr(&refused));

    let second = env.watch("b", &["--takeover", "--rescan-seconds", "1"]);
    assert!(
        first.closed_within(Duration::from_secs(10)),
        "--takeover stopped the orphaned watcher"
    );
    assert!(wait_until(Duration::from_secs(5), || env
        .pid_of_watcher("b")
        == Some(second.child.id())));
    let third = env.run(&["watch", "--as", "b", "--max-seconds", "5"], None);
    assert_eq!(code(&third), 5, "exactly one watcher runs");

    let m2 = env.send("a", "b", "task", "after", "x");
    let lines = second.lines_for(Duration::from_secs(4));
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert_eq!(event_id(&lines[0]), m2);
}
