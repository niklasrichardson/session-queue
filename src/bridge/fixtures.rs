//! Example files for tests, and one case for each row of the two tables that
//! say what must happen to them: the states of an outbox entry
//! (docs/BRIDGE.md, 7.2) and the recovery at the receiver (8.3). Nothing here
//! carries out a row. The code that does is tested with these.
//!
//! This computer is `pc`, with the session `queue-admin`. The other one is
//! `mac`, with `admin` and `builder`, here called `mac-admin` and
//! `mac-builder`. Everything was queued at `QUEUED`.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use super::aliases::{
    Alias, AliasList, BRIDGE_NAME, Command, Computer, ControlRule, MessageRule, State as InForce,
};
use super::flags::Hold;
use super::incoming::{self, Finished, Prepared, Received, Remote, Target};
use super::outgoing::{Content, Control, Entry, ResultNote, State};
use super::receipt::{Code, Outcome, Receipt};
use super::values::{Digest, Registration, Time, TransferId};
use super::{Bridge, Folder, Record, file_bytes};
use crate::message::{Message, MsgType, Status};
use crate::root::{Root, message_file};

pub const QUEUED: &str = "2026-12-31T10:15:00Z";
/// A minute later: nothing is expired, and no local ID is old.
pub const SOON: &str = "2026-12-31T10:16:00Z";

pub const MAC: &str = "9f3a61c27d0e4b58a1c6f2093be47d15";
pub const MAC_ADMIN: &str = "9f3a61c27d0e4b58a1c6f2093be47d15-1d7c90ab34ef4125b6d8e07f5a2c9b63";
pub const MAC_BUILDER: &str = "9f3a61c27d0e4b58a1c6f2093be47d15-c25e8f1a7b3d4960a4f2d1c0b9e87f56";

/// From `queue-admin` to `admin`.
pub const TASK_OUT: &str = "5b0c1a52e4c94f0d8a6be3b1f9d2c847";
pub const TASK_OUT_ID: &str = "20261231T101500Z-queue-admin-3f9a";
pub const TASK_OUT_DIGEST: &str =
    "94ffdcc2e4356c75ddd4cb94d3654aa4f064a708087dbe67ea90ff2562ec98d6";
/// From `queue-admin` to `builder`: `stop`.
pub const CONTROL_OUT: &str = "e81f4c07a9d24d53b7608c2e15fa3b9d";
pub const CONTROL_OUT_DIGEST: &str =
    "d5dd8a35d9aedb9fb52912d6b1fdd9ffed07e9e732d56e9ae9422820fe2d5db2";
/// The answer of `queue-admin` to `TASK_IN`.
pub const RESULT_OUT: &str = "0c6d2f9be7514a38925fd4a1c83be670";
pub const RESULT_OUT_DIGEST: &str =
    "0ebbbc50dc64feedefe6fddcf17e60dfa390f2310fde3228a7195880f74a41bc";

/// From `admin` to `queue-admin`.
pub const TASK_IN: &str = "77aa03c1d6f24b7e9b2f4c5d6e7f8091";
pub const TASK_IN_ID: &str = "20261231T101501Z-mac-admin-6e0b";
pub const TASK_IN_DIGEST: &str = "6908b57d59e2640dbd7838cec8901c1b6f6d1945c591fd2d7a17474bdaee4f34";
/// From `admin` to `queue-admin`: `stop`.
pub const CONTROL_IN: &str = "b3907e5d1c8f4b2aa6e4f0d97c215e38";
pub const CONTROL_IN_DIGEST: &str =
    "91426dfeebce2566f54ec8054e4ba55ff985ebc2ff5fe02e5e2608d06b0bc983";
/// The answer of `admin` to `TASK_OUT`.
pub const RESULT_IN: &str = "42d8b6f03a7e4c19be50a2c7d1f9e364";
pub const RESULT_IN_ID: &str = "20261231T101501Z-mac-admin-a7c2";
pub const RESULT_IN_DIGEST: &str =
    "918cc2031c1286f811663663001dc1923901dd95309732db292ce25f153e8ecd";

/// One of the checked values above, or another one that a test needs.
pub fn value<T: TryFrom<String, Error = String>>(s: &str) -> T {
    T::try_from(s.to_owned()).expect("a valid value")
}

/// The alias list on `pc`. `queue-admin` may send to `mac-admin`, stop
/// `mac-builder` and pause `mac`. The other names are not in force: `lab` and
/// its alias were removed before they were ever accepted.
pub fn alias_list() -> AliasList {
    let alias = |name: &str, registration: Option<&str>, state| Alias {
        computer: value("mac"),
        registration: registration.map(value),
        remote_name: name.to_owned(),
        state,
    };
    let computer = |registration: Option<&str>, state| Computer {
        registration: registration.map(value),
        state,
        expire_hours: 24,
        max_waiting: 200,
    };
    let from = || "queue-admin".to_owned();
    let gone = format!("{MAC}-00000000000000000000000000000001");
    AliasList {
        format: 1,
        written_by: "cq-bridge 0.1.0".to_owned(),
        reserved: [
            BRIDGE_NAME,
            "lab-admin",
            "mac-admin",
            "mac-builder",
            "mac-old",
            "mac-writer",
        ]
        .map(str::to_owned)
        .to_vec(),
        computers: BTreeMap::from([
            (value("lab"), computer(None, InForce::Removed)),
            (value("mac"), computer(Some(MAC), InForce::Active)),
        ]),
        aliases: BTreeMap::from([
            (
                "lab-admin".to_owned(),
                Alias {
                    computer: value("lab"),
                    ..alias("admin", None, InForce::Removed)
                },
            ),
            (
                "mac-admin".to_owned(),
                alias("admin", Some(MAC_ADMIN), InForce::Active),
            ),
            (
                "mac-builder".to_owned(),
                alias("builder", Some(MAC_BUILDER), InForce::Active),
            ),
            (
                "mac-old".to_owned(),
                alias("old", Some(&gone), InForce::Removed),
            ),
            (
                "mac-writer".to_owned(),
                alias("writer", None, InForce::Prepared),
            ),
        ]),
        outgoing: vec![MessageRule {
            from: from(),
            to: "mac-admin".to_owned(),
            types: vec![MsgType::Task, MsgType::Result, MsgType::Info],
        }],
        outgoing_control: vec![
            ControlRule {
                from: from(),
                command: Command::Stop,
                target: "mac-builder".to_owned(),
            },
            ControlRule {
                from: from(),
                command: Command::Pause,
                target: "mac".to_owned(),
            },
        ],
    }
}

fn message(id: &str, from: &str, to: &str, kind: MsgType, subject: &str, body: &str) -> Message {
    let result = kind == MsgType::Result;
    Message {
        schema_version: 1,
        id: id.to_owned(),
        from: from.to_owned(),
        to: to.to_owned(),
        kind,
        subject: subject.to_owned(),
        body: body.to_owned(),
        reply_to: None,
        parent: None,
        status: result.then_some(Status::Ok),
        hops: u32::from(result),
        created: QUEUED.to_owned(),
        from_session_id: None,
        from_host_session_id: None,
    }
}

fn entry(id: &str, registration: &str, expires_at: &str, content: Content) -> Entry {
    Entry {
        transfer_id: value(id),
        computer: value("mac"),
        registration: value(registration),
        content,
        state: State::Waiting,
        queued_at: value(QUEUED),
        expires_at: value(expires_at),
        tries: 0,
        last_try: None,
        next_try: None,
        code: None,
        finished_at: None,
        receipt: None,
        noticed: false,
    }
}

/// `TASK_OUT`, new in the outbox.
pub fn task_out() -> Entry {
    let message = message(
        TASK_OUT_ID,
        "queue-admin",
        "mac-admin",
        MsgType::Task,
        "Review the diff",
        "Please review branch feat/x.",
    );
    let content = Content::Message {
        message: Box::new(message),
        reply_to_transfer: None,
        result: None,
    };
    entry(TASK_OUT, MAC_ADMIN, "2027-01-01T10:15:00Z", content)
}

/// `RESULT_OUT`, new in the outbox.
pub fn result_out() -> Entry {
    let mut message = message(
        "20261231T101500Z-queue-admin-7b21",
        "queue-admin",
        "mac-admin",
        MsgType::Result,
        "Re: Run the tests",
        "All tests pass.",
    );
    message.reply_to = Some(TASK_IN_ID.to_owned());
    let content = Content::Message {
        message: Box::new(message),
        reply_to_transfer: Some(value(TASK_IN)),
        result: None,
    };
    entry(RESULT_OUT, MAC_ADMIN, "2027-01-07T10:15:00Z", content)
}

/// `CONTROL_OUT`, new in the outbox.
pub fn control_out() -> Entry {
    let control = Control {
        command: Command::Stop,
        from: "queue-admin".to_owned(),
        target: "mac-builder".to_owned(),
    };
    let content = Content::Control { control };
    entry(CONTROL_OUT, MAC_BUILDER, "2026-12-31T10:25:00Z", content)
}

/// `entry` in `state`, with what that state needs: a try, and the time when
/// it was finished.
pub fn in_state(mut entry: Entry, state: State) -> Entry {
    entry.state = state;
    if state != State::Waiting {
        entry.tries = 1;
        entry.last_try = Some(value(QUEUED));
    }
    if state.is_final() {
        entry.finished_at = Some(value(SOON));
    }
    entry
}

/// Make the folder `link` lead to `target`: a junction on Windows, which
/// needs no right that a link needs there, and a link elsewhere.
pub fn redirect(link: &Path, target: &Path) {
    #[cfg(windows)]
    {
        let mut mklink = std::process::Command::new("cmd");
        mklink.args(["/C", "mklink", "/J"]).arg(link).arg(target);
        assert!(
            mklink.output().unwrap().status.success(),
            "mklink /J failed"
        );
    }
    #[cfg(unix)]
    std::os::unix::fs::symlink(target, link).unwrap();
}

/// Put a task from `mac-admin` into the inbox of the local session `name`,
/// which no rule allows to answer it. Returns its ID.
pub fn unanswerable(root: &Root, name: &str) -> String {
    let bridge = super::Bridge::of(root);
    bridge.make_durable(&super::Folder::ALL).unwrap();
    bridge.write(&bridge.remotes(), &alias_list()).unwrap();
    root.ensure_session_dirs(name).unwrap();
    let mut task = task_in();
    task.message.to = name.to_owned();
    let id = task.message.id.clone();
    let path = crate::root::message_file(&root.inbox(name), &id);
    std::fs::write(path, super::file_bytes(&task)).unwrap();
    id
}

/// A valid receipt for `entry`, with the digest of that entry.
pub fn receipt_for(entry: &Entry, outcome: Outcome, code: Option<Code>) -> Receipt {
    let digest = match entry.transfer_id.as_str() {
        TASK_OUT => TASK_OUT_DIGEST,
        RESULT_OUT => RESULT_OUT_DIGEST,
        CONTROL_OUT => CONTROL_OUT_DIGEST,
        other => panic!("no digest for {other}"),
    };
    let done = matches!(outcome, Outcome::Stored | Outcome::Applied | Outcome::Held);
    let stored = outcome == Outcome::Stored;
    Receipt {
        transfer_id: entry.transfer_id.clone(),
        outcome,
        code,
        digest: done.then(|| value(digest)),
        local_id: stored.then(|| "20261231T101502Z-pc-queue-admin-52d1".to_owned()),
        stored_at: done.then(|| value("2026-12-31T10:15:02Z")),
        retry_after: (outcome == Outcome::Later).then_some(60),
    }
}

/// What happens to an entry.
#[derive(Debug, Clone, PartialEq)]
pub enum Event {
    /// `cq send`, `cq done` or `cq remote ask` makes it.
    Created,
    /// The bridge is about to send it.
    Sending,
    /// Nothing but the clock: `expires_at` has passed when `now` is later.
    TimePassed,
    /// No outgoing rule allows it any more.
    RuleRemoved,
    /// Its registration is no longer in force.
    RegistrationRemoved,
    /// The answer to an attempt, or to a query when the entry is `unclear`.
    Answer(Receipt),
    /// The connection broke, or nothing came in time.
    NoAnswer,
    /// A valid result for this task was accepted.
    ResultArrived,
    /// `cq remote settle` with this `--outcome`.
    Settled(&'static str),
}

/// One row of the table of states, or one of the rules below it.
#[derive(Debug, Clone)]
pub struct StateRow {
    pub name: &'static str,
    /// The entry, in `sent/` when its state is final, else in `outbox/`.
    /// `None` when the event makes it.
    pub before: Option<Entry>,
    pub event: Event,
    pub now: Time,
    /// The state after it, which says the folder in the same way.
    pub state: State,
    /// The code after it. `None`: the entry has none, also when it had one.
    pub code: Option<Code>,
}

pub fn state_rows() -> Vec<StateRow> {
    use Event::*;
    use State::*;

    // `task_out` expires a second earlier.
    let late = value("2027-01-01T10:15:01Z");
    let mut rows = Vec::new();
    let mut row = |name, before: &Entry, event, state, code| {
        rows.push(StateRow {
            name,
            now: if event == TimePassed {
                late
            } else {
                value(SOON)
            },
            before: (event != Created).then(|| before.clone()),
            event,
            state,
            code,
        });
    };
    let (task, result, control) = (task_out(), result_out(), control_out());
    let answer = |e: &Entry, outcome, code| Answer(receipt_for(e, outcome, code));

    row("a new entry waits", &task, Created, Waiting, None);
    row("sending starts", &task, Sending, Tried, None);
    row("expired before a try", &task, TimePassed, Expired, None);
    let code = Some(Code::NoRule);
    row("the rule is gone", &task, RuleRemoved, Waiting, code);
    let code = Some(Code::Removed);
    let event = RegistrationRemoved;
    row("the registration is gone", &task, event, Waiting, code);

    // The same four outcomes answer an attempt and a query.
    for (from, names) in [
        (
            Tried,
            [
                "tried: stored",
                "tried: applied",
                "tried: held",
                "tried: refused",
            ],
        ),
        (
            Unclear,
            [
                "unclear: stored",
                "unclear: applied",
                "unclear: held",
                "unclear: refused",
            ],
        ),
    ] {
        let [t, r, c] = [&task, &result, &control].map(|e| in_state(e.clone(), from));
        let [stored, applied, held, refused] = names;
        row(stored, &t, answer(&t, Outcome::Stored, None), Stored, None);
        row(
            applied,
            &c,
            answer(&c, Outcome::Applied, None),
            Applied,
            None,
        );
        let code = Some(Code::SecondResult);
        row(held, &r, answer(&r, Outcome::Held, code), Held, code);
        let code = Some(Code::NoRule);
        let event = answer(&t, Outcome::Refused, code);
        row(refused, &t, event, Refused, code);
    }

    let tried = in_state(task.clone(), Tried);
    let code = Some(Code::Paused);
    let event = answer(&tried, Outcome::Later, code);
    row("tried: later", &tried, event, Waiting, code);
    let code = Some(Code::Crash);
    let event = answer(&tried, Outcome::Unclear, code);
    row("tried: unclear", &tried, event, Unclear, code);
    row("tried: no answer", &tried, NoAnswer, Tried, None);
    row("tried: its result", &tried, ResultArrived, Stored, None);
    row("tried: expired", &tried, TimePassed, Unclear, None);
    let mut other = receipt_for(&tried, Outcome::Stored, None);
    other.digest = Some(value(RESULT_OUT_DIGEST));
    row(
        "tried: a receipt for other content",
        &tried,
        Answer(other),
        Unclear,
        Some(Code::IdReused),
    );

    let unclear = in_state(task.clone(), Unclear);
    let event = answer(&unclear, Outcome::Unknown, None);
    row("unclear: unknown", &unclear, event, Expired, None);
    let code = Some(Code::Crash);
    let event = answer(&unclear, Outcome::Unclear, code);
    row("unclear: still unclear", &unclear, event, Unclear, code);
    row("unclear: no answer", &unclear, NoAnswer, Unclear, None);
    let event = answer(&unclear, Outcome::Later, Some(Code::Limit));
    row("unclear: a late later", &unclear, event, Unclear, None);
    row("unclear: its result", &unclear, ResultArrived, Stored, None);
    let [r, c] = [&result, &control].map(|e| in_state(e.clone(), Unclear));
    row(
        "settled as stored",
        &unclear,
        Settled("stored"),
        Stored,
        None,
    );
    row("settled as held", &r, Settled("held"), Held, None);
    row("settled as applied", &c, Settled("applied"), Applied, None);
    row(
        "settled as not stored",
        &unclear,
        Settled("not-stored"),
        Expired,
        None,
    );
    row(
        "settled as not applied",
        &c,
        Settled("not-applied"),
        Expired,
        None,
    );

    // The code goes with the state. Only an entry that expires while it waits
    // keeps it.
    let paused = Some(Code::Paused);
    let mut waited = task.clone();
    waited.code = paused;
    row("sent after a pause", &waited, Sending, Tried, None);
    row("expired in a pause", &waited, TimePassed, Expired, paused);
    let mut crashed = unclear.clone();
    crashed.code = Some(Code::Crash);
    let event = answer(&crashed, Outcome::Unknown, None);
    row(
        "unclear after a crash: unknown",
        &crashed,
        event,
        Expired,
        None,
    );
    let event = Settled("not-stored");
    row("settled after a crash", &crashed, event, Expired, None);

    let stored = in_state(task, Stored);
    let event = answer(&stored, Outcome::Refused, Some(Code::NoRule));
    row("the first final state wins", &stored, event, Stored, None);

    let new = task_out();
    rows.push(StateRow {
        name: "not expired at expires_at itself",
        now: new.expires_at,
        before: Some(new),
        event: TimePassed,
        state: Waiting,
        code: None,
    });
    rows
}

fn received(id: &str, transfer: &str, original: &str, mut message: Message) -> Received {
    message.id = id.to_owned();
    message.created = "2026-12-31T10:15:01Z".to_owned();
    Received {
        message,
        remote: Remote {
            computer: value("mac"),
            registration: value(MAC_ADMIN),
            transfer_id: value(transfer),
            from: "admin".to_owned(),
            original_id: original.to_owned(),
            created: value(QUEUED),
        },
    }
}

/// The message file of `TASK_IN`.
pub fn task_in() -> Received {
    let message = message(
        TASK_IN_ID,
        "mac-admin",
        "queue-admin",
        MsgType::Task,
        "Run the tests",
        "Please run the tests on main.",
    );
    received(TASK_IN_ID, TASK_IN, "20261231T101500Z-admin-c04d", message)
}

/// The message file of `RESULT_IN`.
pub fn result_in() -> Received {
    let mut message = message(
        RESULT_IN_ID,
        "mac-admin",
        "queue-admin",
        MsgType::Result,
        "Re: Review the diff",
        "Two findings.",
    );
    message.reply_to = Some(TASK_OUT_ID.to_owned());
    let original = "20261231T101500Z-admin-91e2";
    received(RESULT_IN_ID, RESULT_IN, original, message)
}

fn prepared(id: &str, digest: &str, content: incoming::Content) -> Prepared {
    Prepared {
        transfer_id: value(id),
        registration: value(MAC_ADMIN),
        digest: value::<Digest>(digest),
        queued_at: value(QUEUED),
        from: "admin".to_owned(),
        content,
    }
}

/// The prepared record of `TASK_IN`.
pub fn task_in_prepared() -> Prepared {
    let content = incoming::Content::Message {
        kind: MsgType::Task,
        to: "queue-admin".to_owned(),
        target: Target::Inbox,
        local_id: TASK_IN_ID.to_owned(),
        reply_to_transfer: None,
        held_code: None,
    };
    prepared(TASK_IN, TASK_IN_DIGEST, content)
}

/// The prepared record of `RESULT_IN`: for the inbox, or held with
/// `second-result`.
pub fn result_in_prepared(target: Target) -> Prepared {
    let content = incoming::Content::Message {
        kind: MsgType::Result,
        to: "queue-admin".to_owned(),
        target,
        local_id: RESULT_IN_ID.to_owned(),
        reply_to_transfer: Some(value(TASK_OUT)),
        held_code: (target == Target::Held).then_some(Code::SecondResult),
    };
    prepared(RESULT_IN, RESULT_IN_DIGEST, content)
}

/// The prepared record of `CONTROL_IN`.
pub fn control_in_prepared() -> Prepared {
    let content = incoming::Content::Control {
        command: Command::Stop,
        target: Some("queue-admin".to_owned()),
    };
    prepared(CONTROL_IN, CONTROL_IN_DIGEST, content)
}

/// The final record that follows `prepared`.
pub fn finished(prepared: Prepared, outcome: Outcome, code: Option<Code>) -> Finished {
    Finished {
        transfer: prepared,
        outcome,
        code,
        stored_at: value("2026-12-31T10:15:02Z"),
    }
}

/// The note of `RESULT_IN` in the entry of its task.
pub fn result_note(unclear: bool) -> ResultNote {
    ResultNote {
        transfer_id: value(RESULT_IN),
        local_id: RESULT_IN_ID.to_owned(),
        time: value("2026-12-31T10:15:02Z"),
        unclear,
    }
}

/// The entry of `TASK_OUT` in `state`, with a note of its result.
pub fn answered_task(state: State, note: Option<ResultNote>) -> Entry {
    let mut entry = in_state(task_out(), state);
    if let Content::Message { result, .. } = &mut entry.content {
        *result = note;
    }
    entry
}

/// One row of the recovery table, or one of the rules below it. After
/// recovery, `staging/` and `prepared/` have nothing left of the transfer.
#[derive(Debug, Clone)]
pub struct RecoveryRow {
    pub name: &'static str,
    pub transfer: TransferId,
    pub now: Time,
    /// The registration and the rule of the record are still in force.
    pub allowed: bool,
    /// The outcome and code of the final record after recovery. `None`: there
    /// is no record, so a retry starts again.
    pub record: Option<(Outcome, Option<Code>)>,
    /// Where the message is after recovery, from the queue root.
    pub message: Option<PathBuf>,
    /// What the entry of `TASK_OUT` notes after recovery. `None`: no note.
    pub note: Option<ResultNote>,
    /// Damaged files that must stay as they are, from the queue root.
    pub untouched: Vec<PathBuf>,
    files: Vec<(PathBuf, Vec<u8>)>,
}

impl RecoveryRow {
    /// Write the files that recovery finds, with their folders. They count as
    /// durable.
    pub fn put(&self, root: &Root) {
        for (path, bytes) in &self.files {
            let path = root.path().join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, bytes).unwrap();
        }
    }

    /// The files that `put` writes, from the queue root.
    pub fn files(&self) -> impl Iterator<Item = &Path> {
        self.files.iter().map(|(path, _)| path.as_path())
    }

    fn with(mut self, path: PathBuf, record: &impl Record) -> Self {
        self.files.push((path, file_bytes(record)));
        self
    }

    fn damaged(mut self, path: PathBuf) -> Self {
        self.files
            .push((path, b"{\"schema_version\": 1, ".to_vec()));
        self
    }

    fn prepared(self, record: &Prepared) -> Self {
        let path = in_bridge(Folder::Prepared, &record.transfer_id);
        self.with(path, record)
    }

    fn staged(self, message: &Received) -> Self {
        let path = in_bridge(Folder::Staging, &message.remote.transfer_id);
        self.with(path, message)
    }

    fn finished(self, outcome: Outcome, code: Option<Code>) -> Self {
        Self {
            record: Some((outcome, code)),
            ..self
        }
    }

    /// The message was or gets published at `path`.
    fn published(self, path: PathBuf) -> Self {
        Self {
            message: Some(path),
            ..self.finished(Outcome::Stored, None)
        }
    }

    /// The task as it is found, and its note after recovery.
    fn task(self, before: &Entry, note: Option<ResultNote>) -> Self {
        let folder = if before.state.is_final() {
            Folder::Sent
        } else {
            Folder::Outbox
        };
        let path = in_bridge(folder, &before.transfer_id);
        Self { note, ..self }.with(path, before)
    }
}

/// The file of a transfer with `mac`, from the queue root.
fn in_bridge(folder: Folder, id: &TransferId) -> PathBuf {
    Bridge::of(&Root::at(PathBuf::new())).transfer(folder, &value("mac"), id)
}

/// `inbox/queue-admin/<id>.json`, or the same in another folder of the queue.
fn in_queue(folder: &str, id: &str) -> PathBuf {
    message_file(&Path::new(folder).join("queue-admin"), id)
}

pub fn recovery_rows() -> Vec<RecoveryRow> {
    // Of the local IDs, in days: 13 and a bit less.
    let old: Time = value("2027-01-13T10:15:01Z");
    let not_old: Time = value("2027-01-13T10:15:00Z");
    let row = |name, transfer: &str| RecoveryRow {
        name,
        transfer: value(transfer),
        now: value(SOON),
        allowed: true,
        record: None,
        message: None,
        note: None,
        untouched: Vec::new(),
        files: Vec::new(),
    };
    let crash = Some(Code::Crash);
    let no_rule = Some(Code::NoRule);
    let second = Some(Code::SecondResult);
    let inbox = in_queue("inbox", TASK_IN_ID);
    let held = in_bridge(Folder::Held, &value(RESULT_IN));
    let (task, result) = (task_in(), result_in());
    let (p_task, p_control) = (task_in_prepared(), control_in_prepared());
    let p_result = result_in_prepared(Target::Inbox);
    let p_held = result_in_prepared(Target::Held);
    let tried = answered_task(State::Tried, None);

    let receipt = |record: &Finished| {
        let id = record.transfer.transfer_id.as_str();
        message_file(Path::new("bridge/receipts"), id)
    };
    let done = finished(p_task.clone(), Outcome::Stored, None);
    let refused = finished(p_task.clone(), Outcome::Refused, no_rule);
    let mut rows = vec![
        // A record in receipts/, and leftovers.
        row("finished, but still prepared", TASK_IN)
            .with(receipt(&done), &done)
            .with(inbox.clone(), &task)
            .prepared(&p_task)
            .published(inbox.clone()),
        row("refused, but still prepared and staged", TASK_IN)
            .with(receipt(&refused), &refused)
            .prepared(&p_task)
            .staged(&task)
            .finished(Outcome::Refused, no_rule),
        // A staging file alone.
        row("only staged", TASK_IN).staged(&task),
        row("only staged, damaged", TASK_IN).damaged(in_bridge(Folder::Staging, &value(TASK_IN))),
        // Prepared and staged, less than 13 days old.
        row("not published yet", TASK_IN)
            .prepared(&p_task)
            .staged(&task)
            .published(inbox.clone()),
        RecoveryRow {
            now: not_old,
            ..row("not published yet, almost 13 days old", TASK_IN)
        }
        .prepared(&p_task)
        .staged(&task)
        .published(inbox.clone()),
        row("a result, not published yet", RESULT_IN)
            .prepared(&p_result)
            .staged(&result)
            .task(&tried, Some(result_note(false)))
            .published(in_queue("inbox", RESULT_IN_ID)),
        RecoveryRow {
            allowed: false,
            ..row("not published, and no longer allowed", TASK_IN)
        }
        .prepared(&p_task)
        .staged(&task)
        .finished(Outcome::Refused, no_rule),
        RecoveryRow {
            allowed: false,
            message: Some(held.clone()),
            ..row("to be held, which needs no rule", RESULT_IN)
        }
        .prepared(&p_held)
        .staged(&result)
        .finished(Outcome::Held, second),
    ];

    // Prepared, and the message is in the queue.
    for (name, folder) in [
        ("published, in the inbox", "inbox"),
        ("published and claimed", "inbox/queue-admin/.processing"),
        ("published and done", "done"),
        ("published and rejected", "rejected"),
        ("published and a dead letter", "dlq"),
    ] {
        let path = match folder.ends_with(".processing") {
            true => message_file(Path::new(folder), TASK_IN_ID),
            false => in_queue(folder, TASK_IN_ID),
        };
        rows.push(
            row(name, TASK_IN)
                .prepared(&p_task)
                .with(path.clone(), &task)
                .published(path),
        );
    }
    let mut renamed = task.clone();
    renamed.message.id = "20261231T101501Z-mac-admin-0f44".to_owned();
    let unreadable = in_queue("inbox", TASK_IN_ID);
    let stored = answered_task(State::Stored, Some(result_note(false)));
    rows.extend([
        RecoveryRow {
            message: Some(held.clone()),
            ..row("already in held/", RESULT_IN)
        }
        .prepared(&p_held)
        .with(held, &result)
        .finished(Outcome::Held, second),
        // The file is gone, but the note proves that it was published.
        row("named in the task entry", RESULT_IN)
            .prepared(&p_result)
            .task(&stored, Some(result_note(false)))
            .finished(Outcome::Stored, None),
        row("in the queue and staged: the queue counts", TASK_IN)
            .prepared(&p_task)
            .staged(&task)
            .with(in_queue("done", TASK_IN_ID), &task)
            .published(in_queue("done", TASK_IN_ID)),
        // Prepared, and no message anywhere.
        row("no message anywhere", TASK_IN)
            .prepared(&p_task)
            .finished(Outcome::Unclear, crash),
        row("a result, no message anywhere", RESULT_IN)
            .prepared(&p_result)
            .task(&tried, Some(result_note(true)))
            .finished(Outcome::Unclear, crash),
        row("a result noted as unclear", RESULT_IN)
            .prepared(&p_result)
            .task(
                &answered_task(State::Stored, Some(result_note(true))),
                Some(result_note(true)),
            )
            .finished(Outcome::Unclear, crash),
        row("a held result, no message anywhere", RESULT_IN)
            .prepared(&p_held)
            .task(&tried, None)
            .finished(Outcome::Unclear, crash),
        RecoveryRow {
            untouched: vec![unreadable.clone()],
            ..row("a damaged message is no proof", TASK_IN)
        }
        .prepared(&p_task)
        .damaged(unreadable)
        .finished(Outcome::Unclear, crash),
        // The same, staged, and at least 13 days old.
        RecoveryRow {
            now: old,
            ..row("staged 13 days ago", TASK_IN)
        }
        .prepared(&p_task)
        .staged(&task)
        .finished(Outcome::Unclear, crash),
        RecoveryRow {
            now: old,
            ..row("a result staged 13 days ago", RESULT_IN)
        }
        .prepared(&p_result)
        .staged(&result)
        .task(&tried, Some(result_note(true)))
        .finished(Outcome::Unclear, crash),
        RecoveryRow {
            now: old,
            ..row("staged 13 days ago, damaged", TASK_IN)
        }
        .prepared(&p_task)
        .damaged(in_bridge(Folder::Staging, &value(TASK_IN)))
        .finished(Outcome::Unclear, crash),
        // A control command.
        row("a control command", CONTROL_IN)
            .prepared(&p_control)
            .finished(Outcome::Unclear, crash),
        // The rules below the table.
        row("the staged file is damaged", TASK_IN)
            .prepared(&p_task)
            .damaged(in_bridge(Folder::Staging, &value(TASK_IN))),
        row("the staged file has a new ID", TASK_IN)
            .prepared(&p_task)
            .staged(&renamed)
            .published(in_queue("inbox", &renamed.message.id)),
    ]);
    rows
}

/// The two ways to pause a queue: the owner's `PAUSE`, and a hold of `mac`.
/// Each returns its file.
pub const PAUSES: [fn(&Root) -> PathBuf; 2] = [
    |root| {
        fs::write(root.pause(), "").unwrap();
        root.pause()
    },
    |root| {
        let bridge = Bridge::of(root);
        bridge.make_durable(&[Folder::Holds]).unwrap();
        let hold = Hold {
            computer: value("mac"),
            by: "mac-admin".to_owned(),
            time: value(QUEUED),
            transfer_id: value(CONTROL_IN),
        };
        bridge.write(&bridge.hold(&mac()), &hold).unwrap();
        bridge.hold(&mac())
    },
];

/// Make every look for a stop flag fail. Returns what must go to end that.
pub fn no_look_for_stops(root: &Root) -> PathBuf {
    let bridge = Bridge::of(root);
    fs::create_dir_all(bridge.dir()).unwrap();
    let stops = bridge.folder(Folder::Stops);
    fs::write(&stops, "").unwrap();
    stops
}

/// The registration of `mac`.
pub fn mac() -> Registration {
    value(MAC)
}
