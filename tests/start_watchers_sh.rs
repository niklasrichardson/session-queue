//! Tests for `examples/start-watchers.sh` (macOS and Linux).
#![cfg(unix)]

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::{Command, Output};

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
fn starts_enabled_codex_and_agy_broker_watchers_and_prints_version() {
    let tmp = tempfile::tempdir().unwrap();
    let log = tmp.path().join("calls.log");
    let fake_cq = make_fake_cq(
        tmp.path(),
        "fake-cq",
        &format!(
            "#!/bin/sh\n\
             if [ \"$1\" = \"--version\" ]; then\n\
               echo 'cq 1.18.4'\n\
               exit 0\n\
             fi\n\
             printf '%s\\n' \"$*\" >> '{}'\n\
             echo \"watcher started\"\n\
             exit 7\n",
            log.display()
        ),
    );
    let config = tmp.path().join("watchers.json");
    fs::write(
        &config,
        serde_json::json!({
            "cq": fake_cq,
            "watchers": [
                {
                    "name": "w-codex",
                    "mode": "codex",
                    "id": "thread-1",
                    "prompt": "check queue now",
                    "enabled": true
                },
                {
                    "name": "w-off",
                    "mode": "codex",
                    "id": "thread-off",
                    "enabled": false
                },
                {
                    "name": "w-agy",
                    "mode": "agy",
                    "id": "conv-1",
                    "broker": true,
                    "allow_from": ["lead", "boss"],
                    "exchange": "/tmp/cq-ex/w-agy"
                }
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

    let calls = fs::read_to_string(&log).unwrap();
    assert!(
        calls.contains(
            "watch --as w-codex --to-codex thread-1 --codex-prompt check queue now --takeover"
        ),
        "{calls}"
    );
    assert!(
        calls.contains(
            "watch --as w-agy --to-agy conv-1 --agy-broker --agy-allow-from lead --agy-allow-from boss --agy-exchange /tmp/cq-ex/w-agy --takeover"
        ),
        "{calls}"
    );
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

    let cases = [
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
