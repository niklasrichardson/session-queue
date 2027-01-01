//! Remote sessions as `cq` sees them (issue #157, docs/BRIDGE.md): reserved
//! names, answers to a remote message, holds and stop flags of a remote
//! computer, and `cq remote`. The bridge files are written by hand here.

mod common;

use std::fs;
use std::process::Output;
use std::time::Duration;

use common::*;
use serde_json::{Value, json};

/// The registration of the computer `mac`.
const MAC: &str = "9f3a61c27d0e4b58a1c6f2093be47d15";
/// The transfer of a hold, a stop flag or an incoming message.
const TRANSFER: &str = "5b0c1a52e4c94f0d8a6be3b1f9d2c847";
const CLAIMED: &str = "Nothing was moved; the message is still claimed.";

fn mac_admin() -> String {
    format!("{MAC}-04be77d1c85a4f3e92b06ad7135ce8f4")
}

fn put(env: &Env, rel: &str, value: &Value) {
    let path = env.path(rel);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, value.to_string()).unwrap();
}

/// `mac` with an active, a prepared and a removed alias.
fn alias_list() -> Value {
    let alias = |name: &str, registration: Option<String>, state: &str| {
        let mut alias = json!({"computer": "mac", "remote_name": name, "state": state});
        if let Some(registration) = registration {
            alias["registration"] = json!(registration);
        }
        alias
    };
    json!({
        "format": 1,
        "written_by": "cq-bridge 0.1.0",
        "reserved": ["cq-bridge", "mac-admin", "mac-old", "mac-writer"],
        "computers": {
            "mac": {"registration": MAC, "state": "active", "expire_hours": 24, "max_waiting": 200}
        },
        "aliases": {
            "mac-admin": alias("admin", Some(mac_admin()), "active"),
            "mac-old": alias("old", Some(format!("{MAC}-00000000000000000000000000000001")), "removed"),
            "mac-writer": alias("writer", None, "prepared"),
        },
        "outgoing": [{"from": "b", "to": "mac-admin", "types": ["task", "result"]}],
        "outgoing_control": []
    })
}

/// A queue whose alias list is `list`.
fn with(list: &Value) -> Env {
    let env = Env::new();
    put(&env, "bridge/remotes.json", list);
    env
}

fn hold(env: &Env) {
    let hold = json!({"computer": "mac", "by": "mac-admin", "time": "2026-12-31T10:15:00Z", "transfer_id": TRANSFER});
    put(env, &format!("bridge/holds/{MAC}.json"), &hold);
}

fn stop(env: &Env, name: &str) {
    let stop = json!({"by": "mac-admin", "time": "2026-12-31T10:15:00Z", "transfer_id": TRANSFER, "reason": "asked by mac"});
    put(env, &format!("bridge/stops/{MAC}/{name}.json"), &stop);
}

/// A message from `mac-admin` that `b` has claimed. Returns its ID.
fn claimed(env: &Env, kind: &str, registration: &str) -> String {
    let id = fake_id("mac-admin", "3f9a");
    let mut message = v1(&id, "mac-admin", "b", kind, 0);
    if kind == "result" {
        message["status"] = json!("ok");
    }
    message["remote"] = json!({
        "computer": "mac",
        "registration": registration,
        "transfer_id": TRANSFER,
        "from": "admin",
        "original_id": fake_id("admin", "c04d"),
        "created": "2026-10-24T00:06:15Z"
    });
    env.plant("b", &id, message.to_string().as_bytes());
    let out = env.claim("b", &id);
    assert_eq!(code(&out), 0, "{}", stderr(&out));
    id
}

fn reply(env: &Env, id: &str) -> Output {
    env.run(
        &["done", "--as", "b", id, "--reply"],
        Some(r#"{"reply":"r"}"#),
    )
}

fn reject(env: &Env, id: &str) -> Output {
    env.run(
        &["done", "--as", "b", id, "--reject"],
        Some(r#"{"reason":"not mine"}"#),
    )
}

/// Refused with exit 5, `text` in the error, and the message still claimed.
fn assert_kept(env: &Env, out: &Output, id: &str, text: &str) {
    let err = stderr(out);
    assert_eq!(code(out), 5, "{err}");
    assert!(err.contains(text), "{err}");
    assert!(err.trim_end().ends_with(CLAIMED), "{err}");
    assert_eq!(env.ids("inbox/b/.processing"), [id]);
}

fn no_alias_folder(env: &Env) {
    for dir in ["inbox", "done", "rejected", "dlq"] {
        for name in ["mac-admin", "mac-old", "mac-writer", "cq-bridge"] {
            assert!(!env.path(&format!("{dir}/{name}")).exists(), "{dir}/{name}");
        }
    }
}

#[test]
fn a_queue_without_the_bridge_gets_no_bridge_folder() {
    let env = Env::new();
    let id = env.send("a", "mac-admin", "task", "s", "b");
    assert_eq!(code(&env.claim("mac-admin", &id)), 0);
    let done = env.run(
        &["done", "--as", "mac-admin", &id, "--reply"],
        Some(r#"{"reply":"r"}"#),
    );
    assert_eq!(code(&done), 0, "{}", stderr(&done));
    for args in [
        &["sleep", "--as", "a", "a"][..],
        &["list", "--as", "a"],
        &["status", "--as", "a"],
        &["wake", "--as", "a", "a"],
        &["lock", "take", "gui", "--as", "a", "--for", "t"],
        &["remote", "list"],
        &["remote", "show", "mac"],
        &["remote", "lift", "mac"],
        &["list", "--as", "a", "--outgoing"],
        &["list", "--as", "a", "--outgoing", "--all"],
        &["remote", "ask", "pause", "mac", "--as", "a"],
        &["remote", "settle", "mac", TRANSFER, "--outcome", "stored"],
        &["remote", "clean", "mac"],
    ] {
        env.run(args, None);
    }
    assert!(!env.path("bridge").exists());
}

#[test]
fn a_reserved_name_cannot_act_as_a_local_session() {
    let env = with(&alias_list());
    let id = fake_id("a", "00aa");
    for name in ["mac-admin", "mac-old", "mac-writer", "cq-bridge"] {
        for args in [
            &["claim", "--as", name, &id][..],
            &["done", "--as", name, &id],
            &["requeue", "--as", name, &id],
            &["list", "--as", name],
            &["status", "--as", name],
            &["watch", "--as", name],
            &["leave", "--as", name],
            &["doctor", "--as", name],
            &["sleep", "--as", name, name],
            &["wake", "--as", name, "b"],
            &["sleep", "--as", "b", name],
            &["wake", "--as", "b", name],
            &["lock", "take", "gui", "--as", name, "--for", "t"],
        ] {
            let out = env.run(args, None);
            assert_eq!(code(&out), 5, "{args:?}: {}", stderr(&out));
        }
        let from = env.send_raw(&["--from", name, "--to", "b", "--type", "info"], "s", "b");
        assert_eq!(code(&from), 5, "{}", stderr(&from));
    }
    let out = env.run(&["sleep", "--as", "b", "mac-admin"], None);
    assert!(
        stderr(&out).contains("use cq remote ask stop mac-admin --as"),
        "{}",
        stderr(&out)
    );
    no_alias_folder(&env);
}

#[test]
fn a_send_to_a_reserved_name_is_refused_and_creates_nothing() {
    let env = with(&alias_list());
    for (to, text) in [
        ("mac-writer", "waits for the owner to run cq-bridge accept"),
        ("mac-old", "is not registered any more, nothing was sent"),
        ("cq-bridge", "nothing was sent"),
    ] {
        let out = env.send_raw(&["--from", "b", "--to", to, "--type", "task"], "s", "b");
        assert_eq!(code(&out), 5, "{}", stderr(&out));
        assert!(stderr(&out).contains(text), "{}", stderr(&out));
    }
    no_alias_folder(&env);
    assert!(!env.path("bridge/outbox").exists());
    // Local sessions are not affected.
    env.send("a", "b", "task", "s", "b");
}

#[test]
fn a_list_that_cannot_be_read_refuses_only_names_without_an_inbox() {
    let env = Env::new();
    env.send("a", "b", "task", "s", "b");
    env.send("b", "a", "task", "s", "b");
    fs::create_dir_all(env.path("bridge")).unwrap();
    fs::write(env.path("bridge/remotes.json"), "{ damaged").unwrap();
    env.send("a", "b", "task", "s", "b");
    for (from, to) in [("b", "mac-admin"), ("mac-admin", "b")] {
        let out = env.send_raw(&["--from", from, "--to", to, "--type", "task"], "s", "b");
        assert_eq!(code(&out), 5, "{}", stderr(&out));
        assert!(stderr(&out).contains("remotes.json"), "{}", stderr(&out));
    }
    let out = env.claim("mac-admin", &fake_id("a", "00aa"));
    assert_eq!(code(&out), 5, "{}", stderr(&out));
    no_alias_folder(&env);
}

#[test]
fn another_format_stops_answers_and_sends_but_nothing_local() {
    let mut list = alias_list();
    list["format"] = json!(2);
    list["written_by"] = json!("cq-bridge 0.9.0");
    list["new_in_format_2"] = json!({});
    let env = with(&list);
    let version = "have format 2, written by cq-bridge 0.9.0";

    let out = env.send_raw(
        &["--from", "b", "--to", "mac-admin", "--type", "task"],
        "s",
        "b",
    );
    assert_eq!(code(&out), 5);
    assert!(stderr(&out).contains(version), "{}", stderr(&out));
    env.send("a", "c", "task", "s", "b");

    let id = claimed(&env, "task", &mac_admin());
    assert_kept(&env, &reply(&env, &id), &id, version);
    assert_kept(&env, &reject(&env, &id), &id, version);
    assert_eq!(code(&env.run(&["done", "--as", "b", &id], None)), 0);
    assert_eq!(env.ids("done/b"), [id]);

    no_alias_folder(&env);
}

/// The entries in the outbox for `mac`.
fn outbox(env: &Env) -> Vec<Value> {
    env.ids("bridge/outbox/mac")
        .iter()
        .map(|id| env.read_json(&format!("bridge/outbox/mac/{id}.json")))
        .collect()
}

#[test]
fn a_send_to_a_remote_session_goes_to_the_outbox() {
    let env = with(&alias_list());
    let input = env.path("input.json");
    fs::write(&input, r#"{"subject":"s","body":"b"}"#).unwrap();
    let out = env
        .cmd(&["send", "--from", "b", "--to", "mac-admin", "--type", "task"])
        .arg("--input")
        .arg(&input)
        .env("CLAUDE_CODE_SESSION_ID", "session-1")
        .env("CLAUDE_CODE_HOST_SESSION_ID", "host-1")
        .output()
        .unwrap();
    assert_eq!(code(&out), 0, "{}", stderr(&out));
    assert_eq!(
        stderr(&out).replace("\r\n", "\n"),
        "cq: queued for mac, not delivered yet. To follow it: cq list --as b --outgoing\n"
    );
    let entries = outbox(&env);
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0]["message"]["id"], stdout(&out).trim());
    assert_eq!(entries[0]["state"], "waiting");
    let text = entries[0].to_string();
    assert!(
        !text.contains("session-1") && !text.contains("host-1"),
        "{text}"
    );
    no_alias_folder(&env);

    // No rule for an info, and none for another session.
    for (from, kind) in [("b", "info"), ("a", "task")] {
        let out = env.send_raw(
            &["--from", from, "--to", "mac-admin", "--type", kind],
            "s",
            "b",
        );
        assert_eq!(code(&out), 5);
        let command = format!("cq-bridge allow {from} to mac-admin --types {kind}");
        assert!(stderr(&out).contains(&command), "{}", stderr(&out));
    }
    assert_eq!(outbox(&env).len(), 1);
}

#[test]
fn an_answer_to_a_remote_task_goes_to_the_outbox() {
    let env = with(&alias_list());
    let id = claimed(&env, "task", &mac_admin());
    hold(&env);
    let out = reply(&env, &id);
    assert_kept(&env, &out, &id, "queue paused by mac");
    assert!(
        stderr(&out).contains("Run the same command again after that."),
        "{}",
        stderr(&out)
    );
    assert!(!env.path("bridge/outbox").exists());
    fs::remove_file(env.path(&format!("bridge/holds/{MAC}.json"))).unwrap();

    let out = reply(&env, &id);
    assert_eq!(code(&out), 0, "{}", stderr(&out));
    assert!(stderr(&out).contains("queued for mac"), "{}", stderr(&out));
    let entries = outbox(&env);
    assert_eq!(entries.len(), 1);
    let answer = entries[0]["message"]["id"].as_str().unwrap();
    assert!(
        stdout(&out).trim().ends_with(&format!("reply={answer}")),
        "{}",
        stdout(&out)
    );
    assert_eq!(entries[0]["reply_to_transfer"], TRANSFER);
    assert_eq!(env.ids("done/b"), [id.as_str()]);

    // A second answer, as the error of exit 4 advises it.
    let out = env.send_raw(
        &[
            "--from",
            "b",
            "--to",
            "mac-admin",
            "--type",
            "result",
            "--status",
            "ok",
            "--reply-to",
            &id,
        ],
        "s",
        "b",
    );
    assert_eq!(code(&out), 5);
    assert!(stderr(&out).contains(answer), "{}", stderr(&out));
    assert_eq!(outbox(&env).len(), 1);
    no_alias_folder(&env);
}

#[test]
fn an_answer_without_a_rule_is_refused_before_the_move() {
    let mut list = alias_list();
    list["outgoing"] = json!([]);
    let env = with(&list);
    let id = claimed(&env, "task", &mac_admin());
    for out in [reply(&env, &id), reject(&env, &id)] {
        let command = "cq-bridge allow b to mac-admin --types result";
        assert_kept(&env, &out, &id, command);
    }
    assert!(!env.path("bridge/outbox").exists());
    assert_eq!(code(&env.run(&["done", "--as", "b", &id], None)), 0);
    assert_eq!(env.ids("done/b"), [id]);
}

#[test]
fn a_task_of_a_removed_computer_gets_no_answer() {
    let mut list = alias_list();
    list["computers"]["mac"]["state"] = json!("removed");
    list["aliases"]["mac-admin"]["state"] = json!("removed");
    list["outgoing"] = json!([]);
    let env = with(&list);
    let id = claimed(&env, "task", &mac_admin());
    let expected = format!(
        "cq: no answer can be sent: mac-admin is on the computer mac, which was removed from the bridge.\n\
         To finish the message without an answer: cq done --as b {id}\n{CLAIMED}\n"
    );
    for out in [reply(&env, &id), reject(&env, &id)] {
        assert_eq!(code(&out), 5);
        assert_eq!(stderr(&out).replace("\r\n", "\n"), expected);
    }
    assert_eq!(env.ids("inbox/b/.processing"), [id]);
}

#[test]
fn a_computer_that_was_added_again_did_not_send_the_old_task() {
    let env = with(&alias_list());
    let old = format!("{MAC}-000000000000000000000000000000ff");
    let id = claimed(&env, "task", &old);
    let text = "mac-admin is not the session that sent this task";
    assert_kept(&env, &reply(&env, &id), &id, text);
}

#[test]
fn a_claimed_remote_message_that_cannot_be_read_gets_no_answer() {
    let env = with(&alias_list());
    let id = claimed(&env, "task", &mac_admin());
    let file = format!("inbox/b/.processing/{id}.json");
    let mut message = env.read_json(&file);
    message["remote"] = json!("damaged");
    put(&env, &file, &message);
    assert_kept(&env, &reply(&env, &id), &id, "cannot be read");
    fs::write(env.path(&file), "not JSON").unwrap();
    assert_kept(&env, &reject(&env, &id), &id, "cannot be read");
    assert_eq!(code(&env.run(&["done", "--as", "b", &id], None)), 0);
}

/// The file can be read again later, so this is no reason to give up.
#[test]
fn an_answer_waits_until_the_list_and_the_history_can_be_read() {
    let env = with(&alias_list());
    let id = claimed(&env, "task", &mac_admin());
    fs::write(env.path("bridge/names.json"), "").unwrap();
    for out in [reply(&env, &id), reject(&env, &id)] {
        assert_kept(&env, &out, &id, "Run the same command again when");
        assert!(stderr(&out).contains("names.json"), "{}", stderr(&out));
    }
}

#[test]
fn rejecting_a_remote_info_or_result_tells_nobody() {
    for kind in ["info", "result"] {
        let env = with(&alias_list());
        let id = claimed(&env, kind, &mac_admin());
        let out = reject(&env, &id);
        assert_eq!(code(&out), 0, "{}", stderr(&out));
        assert!(stderr(&out).contains("nobody was told"), "{}", stderr(&out));
        assert_eq!(env.ids("rejected/b"), [id]);
        no_alias_folder(&env);
    }
}

#[test]
fn an_invalid_remote_message_tells_nobody() {
    let env = with(&alias_list());
    let id = fake_id("mac-admin", "3f9a");
    let mut message = v1(&id, "mac-admin", "b", "task", 0);
    message["subject"] = json!(1);
    env.plant("b", &id, message.to_string().as_bytes());
    let out = env.claim("b", &id);
    assert_eq!(code(&out), 3, "{}", stderr(&out));
    assert!(stderr(&out).contains("nobody was told"), "{}", stderr(&out));
    assert_eq!(env.ids("dlq/b"), [id]);
    no_alias_folder(&env);
}

#[test]
fn a_hold_pauses_the_queue_like_pause() {
    let env = Env::new();
    hold(&env);
    let id = fake_id("a", "00aa");
    env.plant(
        "b",
        &id,
        v1(&id, "a", "b", "task", 0).to_string().as_bytes(),
    );

    let paused = "queue paused by mac: the owner can run cq remote lift mac, or resume it from mac";
    let out = env.send_raw(&["--from", "a", "--to", "b", "--type", "task"], "s", "b");
    assert_eq!(code(&out), 5);
    assert_eq!(stderr(&out).trim_end(), format!("cq: {paused}"));
    let out = env.run(&["lock", "take", "gui", "--as", "a", "--for", "t"], None);
    assert_eq!(code(&out), 5);
    assert!(stderr(&out).contains(paused), "{}", stderr(&out));

    let out = env.run(&["list", "--as", "b"], None);
    assert!(
        stdout(&out).starts_with("HOLD by=mac since=2026-12-31T10:15:00Z\n"),
        "{}",
        stdout(&out)
    );
    let out = env.run(&["status", "--as", "b"], None);
    assert_eq!(code(&out), 10);
    assert!(stdout(&out).trim_end().ends_with(" holds=mac"));
    let out = env.run(&["doctor"], None);
    assert!(stdout(&out).contains("by=mac"), "{}", stdout(&out));

    let watcher = env.watch("b", &[]);
    assert_eq!(watcher.line(Duration::from_secs(3)), None);
    fs::remove_file(env.path(&format!("bridge/holds/{MAC}.json"))).unwrap();
    let line = watcher
        .line(Duration::from_secs(10))
        .expect("a CQ-NEW line");
    assert_eq!(event_id(&line), id);
}

#[test]
fn a_hold_that_cannot_be_read_still_pauses() {
    let env = Env::new();
    fs::create_dir_all(env.path("bridge/holds")).unwrap();
    fs::write(env.path("bridge/holds/x.json"), "").unwrap();
    let out = env.send_raw(&["--from", "a", "--to", "b", "--type", "task"], "s", "b");
    assert_eq!(code(&out), 5);
    assert!(stderr(&out).contains("x.json"), "{}", stderr(&out));
    let out = env.run(&["list", "--as", "b"], None);
    assert!(stdout(&out).starts_with("HOLD by=? since=-\n"));
}

/// A failed look for stop flags is no flag: the watcher stays, delivers
/// nothing, and looks again. It says so once each time that this starts.
#[test]
fn a_watcher_outlasts_a_failed_look_for_stop_flags() {
    const NOT_YET: Duration = Duration::from_secs(2);
    const SOON: Duration = Duration::from_secs(10);
    let env = Env::new();
    let stops = env.path("bridge/stops");
    let block = || {
        fs::create_dir_all(env.path("bridge")).unwrap();
        fs::write(&stops, "").unwrap();
    };
    block();
    let first = env.send("a", "b", "task", "s", "t");
    // At the start.
    let mut watcher = env.watch("b", &["--rescan-seconds", "1"]);
    assert_eq!(watcher.lines_for(NOT_YET), [""; 0]);
    assert!(watcher.child.try_wait().unwrap().is_none());
    // A single check cannot wait, and takes the safe side.
    assert_eq!(code(&env.run(&["status", "--as", "b"], None)), 7);
    fs::remove_file(&stops).unwrap();
    let line = watcher.line(SOON).expect("a CQ-NEW line");
    assert_eq!(event_id(&line), first);

    // Later.
    block();
    std::thread::sleep(Duration::from_secs(1));
    let second = env.send("a", "b", "task", "s", "t");
    assert_eq!(watcher.lines_for(NOT_YET), [""; 0]);
    assert!(watcher.child.try_wait().unwrap().is_none());
    fs::remove_file(&stops).unwrap();
    let line = watcher.line(SOON).expect("a CQ-NEW line");
    assert_eq!(event_id(&line), second);

    // A flag that is there ends it, also when it cannot be read.
    fs::create_dir_all(stops.join(MAC)).unwrap();
    fs::write(stops.join(MAC).join("b.json"), "").unwrap();
    let line = watcher.line(SOON).expect("a CQ-SLEEP line");
    assert_eq!(line, r#"CQ-SLEEP by=? reason="""#);
    assert_eq!(watcher.child.wait().unwrap().code(), Some(7));
    let err = watcher.stderr_text();
    let said = err.matches("cannot tell whether b is asleep").count();
    assert_eq!(said, 2, "{err}");
}

#[test]
fn members_and_status_agree_when_stop_flags_cannot_be_looked_for() {
    let env = Env::new();
    fs::create_dir_all(env.path("members")).unwrap();
    fs::write(env.path("members/s-1"), "b\n").unwrap();
    let members = || stdout(&env.run(&["members"], None));
    assert_eq!(members().trim_end(), "s-1 -> b");
    fs::create_dir_all(env.path("bridge")).unwrap();
    fs::write(env.path("bridge/stops"), "").unwrap();
    assert_eq!(code(&env.run(&["status", "--as", "b"], None)), 7);
    assert_eq!(members().trim_end(), "s-1 -> b (asleep)");
}

#[test]
fn a_stop_flag_is_a_sleep_next_to_the_local_one() {
    let env = Env::new();
    stop(&env, "b");
    let own = r#"ASLEEP by=b reason="lunch""#;
    let remote = r#"ASLEEP by=mac-admin reason="asked by mac""#;
    let list = || stdout(&env.run(&["list", "--as", "b"], None)).replace("\r\n", "\n");
    assert!(list().starts_with(&format!("{remote}\n")), "{}", list());
    assert_eq!(code(&env.run(&["status", "--as", "b"], None)), 7);
    let out = env.run(&["watch", "--as", "b"], None);
    assert_eq!(code(&out), 7);
    assert!(stdout(&out).starts_with("CQ-SLEEP"), "{}", stdout(&out));

    let args = ["sleep", "--as", "b", "b", "--reason", "lunch"];
    assert_eq!(code(&env.run(&args, None)), 0);
    assert!(
        list().starts_with(&format!("{own}\n{remote}\n")),
        "{}",
        list()
    );

    // The remote computer takes back its own flag only.
    fs::remove_file(env.path(&format!("bridge/stops/{MAC}/b.json"))).unwrap();
    assert!(list().starts_with(&format!("{own}\nTOTAL")), "{}", list());

    stop(&env, "b");
    assert_eq!(code(&env.run(&["wake", "--as", "b", "b"], None)), 0);
    assert!(list().starts_with("TOTAL"), "{}", list());
    assert!(!env.path(&format!("bridge/stops/{MAC}/b.json")).exists());
}

#[test]
fn remote_list_names_another_format_and_the_reserved_names() {
    let mut list = alias_list();
    list["format"] = json!(2);
    let env = with(&list);
    hold(&env);
    let out = env.run(&["remote", "list"], None);
    assert_eq!(code(&out), 0, "{}", stderr(&out));
    let text = stdout(&out);
    assert!(text.contains("have format 2"), "{text}");
    assert!(
        text.contains("RESERVED cq-bridge mac-admin mac-old mac-writer"),
        "{text}"
    );
    for args in [["remote", "show", "mac"], ["remote", "lift", "mac"]] {
        assert_eq!(code(&env.run(&args, None)), 5);
    }
}

#[test]
fn remote_list_and_show_read_only() {
    let env = with(&alias_list());
    hold(&env);
    stop(&env, "b");
    let out = env.run(&["remote", "list"], None);
    assert_eq!(code(&out), 0, "{}", stderr(&out));
    assert_eq!(
        stdout(&out),
        "COMPUTER name=mac state=active waiting=0 unclear=0 held=0 hold=2026-12-31T10:15:00Z bridge=stopped\n"
    );
    let out = env.run(&["remote", "show", "mac"], None);
    assert_eq!(code(&out), 0, "{}", stderr(&out));
    assert!(stdout(&out).contains("STOP name=b by=mac-admin"));
    let out = env.run(&["remote", "show", "lab"], None);
    assert_eq!(code(&out), 6);
    let out = env.run(&["remote", "show", "mac", TRANSFER], None);
    assert_eq!(code(&out), 6);
    let mut left: Vec<_> = fs::read_dir(env.path("bridge"))
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    left.sort();
    assert_eq!(left, ["holds", "remotes.json", "stops"]);
}

#[test]
fn remote_ask_queues_a_command_that_list_shows() {
    let mut list = alias_list();
    list["outgoing_control"] = json!([{"from": "b", "command": "pause", "target": "mac"}]);
    let env = with(&list);
    fs::write(env.path("PAUSE"), "").unwrap();
    let out = env.run(&["remote", "ask", "pause", "mac", "--as", "b"], None);
    assert_eq!(code(&out), 0, "{}", stderr(&out));
    let id = stdout(&out).trim().to_owned();
    assert_eq!(env.ids("bridge/outbox/mac"), [id.as_str()]);
    assert!(stderr(&out).contains("queued for mac"), "{}", stderr(&out));
    let out = env.run(&["list", "--as", "b", "--outgoing"], None);
    assert_eq!(code(&out), 0, "{}", stderr(&out));
    let text = stdout(&out);
    assert!(
        text.starts_with(
            "OUTGOING id=- to=mac type=control state=waiting tries=0 last_try=- next_try=- expires="
        ),
        "{text}"
    );
    assert!(text.contains(&format!(" transfer={id} subject=\"pause\"\n")));
    assert!(text.ends_with("TOTAL outgoing=1 waiting=1 tried=0 unclear=0 finished=0\n"));

    for (args, exit) in [
        (&["remote", "ask", "resume", "mac", "--as", "b"][..], 5),
        (&["remote", "ask", "pause", "pc", "--as", "b"], 6),
        (&["remote", "ask", "pause", "mac-admin", "--as", "b"], 64),
        (&["remote", "ask", "restart", "mac", "--as", "b"], 64),
        (&["list", "--as", "b", "--all"], 64),
        (&["list", "--as", "b", "--outgoing", "--rejected"], 64),
    ] {
        let out = env.run(args, None);
        assert_eq!(code(&out), exit, "{args:?}: {}", stderr(&out));
    }
}

/// The command is queued before anything is printed. An error then would
/// invite a second one.
#[test]
fn remote_ask_is_successful_when_nobody_reads_its_output() {
    let mut list = alias_list();
    list["outgoing_control"] = json!([{"from": "b", "command": "pause", "target": "mac"}]);
    let env = with(&list);
    let (_, out) = std::io::pipe().unwrap();
    let (_, err) = std::io::pipe().unwrap();
    let status = env
        .cmd(&["remote", "ask", "pause", "mac", "--as", "b"])
        .stdout(out)
        .stderr(err)
        .status()
        .unwrap();
    assert_eq!(status.code(), Some(0));
    assert_eq!(env.ids("bridge/outbox/mac").len(), 1);
}

/// The input is a pipe here, with the right answer in it.
#[test]
fn what_the_owner_must_confirm_is_refused_without_a_terminal() {
    let env = with(&alias_list());
    hold(&env);
    let settle = ["remote", "settle", "mac", TRANSFER, "--outcome", "stored"];
    let clean = ["remote", "clean", "mac"];
    for args in [&["remote", "lift", "mac"][..], &settle, &clean] {
        let out = env.run(args, Some("mac\n"));
        assert_eq!(code(&out), 5, "{args:?}");
        assert!(
            stderr(&out).contains("needs a terminal"),
            "{}",
            stderr(&out)
        );
    }
    assert!(env.path(&format!("bridge/holds/{MAC}.json")).exists());
    let out = env.run(
        &["remote", "settle", "mac", TRANSFER, "--outcome", "lost"],
        None,
    );
    assert_eq!(code(&out), 64);
}
