//! Tests for `examples/start-watchers.sh` (macOS and Linux).
#![cfg(unix)]

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::{Command, Output, Stdio};
use std::thread;
use std::time::{Duration, Instant};

fn script() -> &'static Path {
    Path::new("examples/start-watchers.sh")
}

fn make_fake_cq(dir: &Path, name: &str, body: &str) -> std::path::PathBuf {
    let p = dir.join(name);
    fs::write(&p, body).unwrap();
    fs::set_permissions(&p, fs::Permissions::from_mode(0o755)).unwrap();
    p
}

fn run_script(config: &Path) -> Output {
    Command::new("bash")
        .arg(script())
        .arg("--config")
        .arg(config)
        .output()
        .unwrap()
}

#[test]
fn starts_enabled_codex_and_agy_watchers_preserving_single_argument_prompts() {
    let tmp = tempfile::tempdir().unwrap();
    let args_dir = tmp.path().join("args");
    fs::create_dir(&args_dir).unwrap();
    // Log one argument per line into a per-watcher file so we prove prompts with
    // spaces stay a single argument.
    let fake_cq = make_fake_cq(
        tmp.path(),
        "fake-cq",
        &format!(
            "#!/bin/sh\n\
             if [ \"$1\" = \"--version\" ]; then\n\
               echo 'cq 1.18.4'\n\
               exit 0\n\
             fi\n\
             name=\"$3\"\n\
             printf '%s\\n' \"$@\" > '{}/'\"$name\".args\n\
             echo \"watcher started\"\n\
             exit 7\n",
            args_dir.display()
        ),
    );
    let mut watchers = vec![
        serde_json::json!({
            "name": "w-codex",
            "mode": "codex",
            "id": "thread-1",
            "prompt": "check queue now",
            "enabled": true
        }),
        serde_json::json!({
            "name": "w-off",
            "mode": "codex",
            "id": "thread-off",
            "enabled": false
        }),
    ];
    if cfg!(target_os = "macos") {
        watchers.push(serde_json::json!({
            "name": "w-agy",
            "mode": "agy",
            "id": "conv-1",
            "broker": true,
            "allow_from": ["lead", "boss"],
            "exchange": "/tmp/cq-ex/w-agy"
        }));
    } else {
        watchers.push(serde_json::json!({
            "name": "w-agy",
            "mode": "agy",
            "id": "conv-1"
        }));
    }
    let config = tmp.path().join("watchers.json");
    fs::write(
        &config,
        serde_json::json!({
            "cq": fake_cq,
            "watchers": watchers
        })
        .to_string(),
    )
    .unwrap();

    let out = run_script(&config);
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "stdout={stdout}\nstderr={stderr}");
    assert!(
        stdout.contains(&format!(
            "Starting watchers with cq 1.18.4 ({})",
            fake_cq.display()
        )),
        "{stdout}"
    );
    assert!(stdout.contains("Started 2 watcher(s)."), "{stdout}");
    assert!(stdout.contains("[w-codex] watcher started"), "{stdout}");
    assert!(stdout.contains("[w-codex] exited with code 7"), "{stdout}");
    assert!(stdout.contains("[w-agy] watcher started"), "{stdout}");
    assert!(stdout.contains("[w-agy] exited with code 7"), "{stdout}");
    assert!(!stdout.contains("w-off"), "{stdout}");

    let codex_args: Vec<String> = fs::read_to_string(args_dir.join("w-codex.args"))
        .unwrap()
        .lines()
        .map(str::to_owned)
        .collect();
    assert_eq!(
        codex_args,
        [
            "watch",
            "--as",
            "w-codex",
            "--to-codex",
            "thread-1",
            "--codex-prompt",
            "check queue now",
            "--takeover"
        ]
    );
    let agy_args: Vec<String> = fs::read_to_string(args_dir.join("w-agy.args"))
        .unwrap()
        .lines()
        .map(str::to_owned)
        .collect();
    if cfg!(target_os = "macos") {
        assert_eq!(
            agy_args,
            [
                "watch",
                "--as",
                "w-agy",
                "--to-agy",
                "conv-1",
                "--agy-broker",
                "--agy-allow-from",
                "lead",
                "--agy-allow-from",
                "boss",
                "--agy-exchange",
                "/tmp/cq-ex/w-agy",
                "--takeover"
            ]
        );
    } else {
        assert_eq!(
            agy_args,
            ["watch", "--as", "w-agy", "--to-agy", "conv-1", "--takeover"]
        );
    }
}

#[test]
fn runs_the_shipped_example_config_cleanly() {
    let tmp = tempfile::tempdir().unwrap();
    make_fake_cq(
        tmp.path(),
        "cq",
        "#!/bin/sh\nif [ \"$1\" = \"--version\" ]; then echo 'cq 1.18.4'; exit 0; fi\necho ok\nexit 0\n",
    );
    let path = format!(
        "{}:{}",
        tmp.path().display(),
        std::env::var("PATH").unwrap_or_default()
    );
    let out = Command::new("bash")
        .arg(script())
        .arg("--config")
        .arg("examples/watchers.example.json")
        .env("PATH", path)
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "stdout={stdout}\nstderr={stderr}");
    assert!(stdout.contains("Started 2 watcher(s)."), "{stdout}");
    assert!(stdout.contains("[worker-a-codex] ok"), "{stdout}");
    assert!(stdout.contains("[worker-b-agy] ok"), "{stdout}");
    assert!(!stdout.contains("worker-c-agy"), "{stdout}");
}

#[test]
fn sigterm_stops_child_cq_and_cleans_up_fifo_dir() {
    let tmp = tempfile::tempdir().unwrap();
    let sub_tmp = tmp.path().join("tmp");
    fs::create_dir(&sub_tmp).unwrap();
    let pid_file = tmp.path().join("cq.pid");
    let fake_cq = make_fake_cq(
        tmp.path(),
        "fake-cq",
        &format!(
            "#!/bin/sh\n\
             if [ \"$1\" = \"--version\" ]; then echo 'cq 1.18.4'; exit 0; fi\n\
             echo $$ > '{}'\n\
             echo ready\n\
             exec sleep 30\n",
            pid_file.display()
        ),
    );
    let config = tmp.path().join("watchers.json");
    fs::write(
        &config,
        serde_json::json!({
            "cq": fake_cq,
            "watchers": [
                { "name": "w1", "mode": "codex", "id": "t1" }
            ]
        })
        .to_string(),
    )
    .unwrap();

    let child = Command::new("bash")
        .arg(script())
        .arg("--config")
        .arg(&config)
        .env("TMPDIR", &sub_tmp)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();

    // Wait for fake_cq to start and record its PID.
    let deadline = Instant::now() + Duration::from_secs(5);
    let cq_pid: i32 = loop {
        if let Ok(s) = fs::read_to_string(&pid_file)
            && let Ok(p) = s.trim().parse::<i32>()
        {
            break p;
        }
        assert!(Instant::now() < deadline, "fake cq never wrote its pid");
        thread::sleep(Duration::from_millis(25));
    };

    // Send SIGTERM to start-watchers.sh.
    // SAFETY: valid child PID.
    assert_eq!(
        unsafe { libc::kill(child.id() as libc::pid_t, libc::SIGTERM) },
        0
    );
    let out = child.wait_with_output().unwrap();
    assert_eq!(out.status.code(), Some(143));
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("[w1] exited with code"), "{stdout}");

    // The fake cq process must be gone, and no cq-watcher.* temp dir left behind.
    // SAFETY: signal 0 only checks existence.
    let alive = unsafe { libc::kill(cq_pid, 0) == 0 };
    assert!(!alive, "fake cq pid {cq_pid} still running after SIGTERM");
    let leftovers: Vec<_> = fs::read_dir(&sub_tmp).unwrap().collect();
    assert!(leftovers.is_empty(), "leftover temp dirs: {leftovers:?}");
}

#[test]
fn warns_when_version_fails_and_still_starts_watchers() {
    let tmp = tempfile::tempdir().unwrap();
    let fake_cq = make_fake_cq(
        tmp.path(),
        "fake-cq",
        "#!/bin/sh\nif [ \"$1\" = \"--version\" ]; then exit 1; fi\necho ok\nexit 0\n",
    );
    let config = tmp.path().join("watchers.json");
    fs::write(
        &config,
        serde_json::json!({
            "cq": fake_cq,
            "watchers": [
                { "name": "w1", "mode": "codex", "id": "t1" }
            ]
        })
        .to_string(),
    )
    .unwrap();

    let out = run_script(&config);
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "stdout={stdout}\nstderr={stderr}");
    assert!(
        stderr.contains("warning: could not read the version"),
        "{stderr}"
    );
    assert!(stdout.contains("[w1] ok"), "{stdout}");
    assert!(stdout.contains("[w1] exited with code 0"), "{stdout}");
}

#[test]
fn refuses_bad_configs_before_starting_anything() {
    let tmp = tempfile::tempdir().unwrap();
    let fake_cq = make_fake_cq(tmp.path(), "fake-cq", "#!/bin/sh\nexit 0\n");

    let mut cases = vec![
        ("bad json", "{not json".to_owned()),
        (
            "unknown field",
            serde_json::json!({
                "cq": fake_cq,
                "watchers": [{ "name": "w1", "mode": "codex", "id": "t1", "extra": 1 }]
            })
            .to_string(),
        ),
        (
            "duplicate name",
            serde_json::json!({
                "cq": fake_cq,
                "watchers": [
                    { "name": "w1", "mode": "codex", "id": "t1" },
                    { "name": "w1", "mode": "agy", "id": "c1" }
                ]
            })
            .to_string(),
        ),
        (
            "sandbox_sid on unix",
            serde_json::json!({
                "cq": fake_cq,
                "watchers": [{
                    "name": "w1",
                    "mode": "agy",
                    "id": "c1",
                    "broker": true,
                    "allow_from": ["lead"],
                    "sandbox_sid": "S-1-15-3-1"
                }]
            })
            .to_string(),
        ),
        (
            "relative exchange",
            serde_json::json!({
                "cq": fake_cq,
                "watchers": [{
                    "name": "w1",
                    "mode": "agy",
                    "id": "c1",
                    "broker": true,
                    "allow_from": ["lead"],
                    "exchange": "rel/path"
                }]
            })
            .to_string(),
        ),
        (
            "no enabled watchers",
            serde_json::json!({
                "cq": fake_cq,
                "watchers": [{ "name": "w1", "mode": "codex", "id": "t1", "enabled": false }]
            })
            .to_string(),
        ),
    ];
    if !cfg!(target_os = "macos") {
        cases.push((
            "broker on linux",
            serde_json::json!({
                "cq": fake_cq,
                "watchers": [{
                    "name": "w1",
                    "mode": "agy",
                    "id": "c1",
                    "broker": true,
                    "allow_from": ["lead"]
                }]
            })
            .to_string(),
        ));
    }

    for (label, json) in cases {
        let config = tmp.path().join(format!("{}.json", label.replace(' ', "_")));
        fs::write(&config, json).unwrap();
        let out = run_script(&config);
        assert!(
            !out.status.success(),
            "{label}: expected failure, got stdout={}",
            String::from_utf8_lossy(&out.stdout)
        );
    }
}
