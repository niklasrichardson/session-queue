//! `cq send` and `cq done` to a remote session, with every crash point and
//! failed write between them and the outbox (docs/BRIDGE.md, 10.2 and 10.3).

use super::*;
use crate::bridge::fixtures::*;
use crate::bridge::incoming::Received;
use crate::bridge::locks;
use crate::done::{self, DoneReport, DoneRequest};
use crate::error::exit;
use crate::faults::{Disk, Step};
use crate::message::{DoneInput, Status};
use crate::send::{self, Hops, Outgoing, Sent};

/// Secret text in every message, which no error may show.
const SECRET: &str = "a-secret-text";

pub struct Fx {
    _dir: tempfile::TempDir,
    pub root: Root,
    pub bridge: Bridge,
}

/// A queue on `pc` with the alias list of the fixtures, and `TASK_IN` claimed
/// by `queue-admin`.
pub fn fx() -> Fx {
    let dir = tempfile::tempdir().unwrap();
    let root = Root::at(dir.path().to_owned());
    root.init().unwrap();
    let bridge = Bridge::of(&root);
    bridge.make_durable(&Folder::ALL).unwrap();
    let fx = Fx {
        _dir: dir,
        root,
        bridge,
    };
    fx.change(|_| ());
    fx.root.ensure_session_dirs("queue-admin").unwrap();
    fx.claimed(&task_in());
    fx
}

/// A change of the queue, and what the error then says.
type Change = (fn(&Fx), &'static str);

/// What can change between the first look and the lock.
pub const CHANGES: [Change; 3] = [
    (Fx::other_session, "changed in the meantime"),
    (
        |fx| fx.change(|list| list.outgoing.clear()),
        "cq-bridge allow",
    ),
    (|fx| fs::write(fx.root.pause(), "").unwrap(), "PAUSE"),
];

impl Fx {
    /// Write the alias list of the fixtures, changed by `change`.
    pub fn change(&self, change: impl FnOnce(&mut AliasList)) {
        let mut list = alias_list();
        change(&mut list);
        self.bridge.write(&self.bridge.remotes(), &list).unwrap();
    }

    /// `mac-admin` now stands for another session of `mac`.
    pub fn other_session(&self) {
        self.change(|list| {
            let other = format!("{MAC}-000000000000000000000000000000ff");
            list.aliases.get_mut("mac-admin").unwrap().registration = Some(value(&other));
        });
    }

    fn claimed(&self, received: &Received) {
        let dir = self.root.processing("queue-admin");
        let path = message_file(&dir, &received.message.id);
        fs::write(path, bridge::file_bytes(received)).unwrap();
    }

    /// Put `entry` where its state belongs. Returns its file.
    pub fn entry(&self, entry: &Entry) -> PathBuf {
        let folder = if entry.state.is_final() {
            Folder::Sent
        } else {
            Folder::Outbox
        };
        let path = self
            .bridge
            .transfer(folder, &entry.computer, &entry.transfer_id);
        self.bridge.write(&path, entry).unwrap();
        path
    }

    /// Every entry in the outbox for `mac`.
    pub fn queued(&self) -> Vec<Entry> {
        let dir = self.bridge.folder(Folder::Outbox).join("mac");
        fsutil::json_stems(&dir, |_| true)
            .iter()
            .map(|stem| bridge::read(&message_file(&dir, stem)).unwrap())
            .collect()
    }

    fn only(&self) -> Entry {
        let mut queued = self.queued();
        assert_eq!(queued.len(), 1);
        queued.remove(0)
    }

    fn temporary(&self) -> usize {
        fs::read_dir(self.bridge.folder(Folder::Tmp))
            .unwrap()
            .count()
    }

    /// Where `TASK_IN` is: `claimed`, `done` or `rejected`.
    fn task(&self) -> Vec<&'static str> {
        let name = "queue-admin";
        [
            ("claimed", self.root.processing(name)),
            ("done", self.root.done(name)),
            ("rejected", self.root.rejected(name)),
        ]
        .into_iter()
        .filter(|(_, dir)| message_file(dir, TASK_IN_ID).is_file())
        .map(|(what, _)| what)
        .collect()
    }

    fn send(&self, out: Outgoing) -> Result<Sent> {
        send::send(&self.root, out, Hops::Lookup)
    }

    fn reply(&self) -> Result<DoneReport> {
        done::done(&self.root, reply())
    }

    fn reject(&self) -> Result<DoneReport> {
        let input = DoneInput {
            reply: None,
            reason: Some(SECRET.into()),
        };
        let request = DoneRequest {
            reply: false,
            reject: true,
            input,
            ..reply()
        };
        done::done(&self.root, request)
    }
}

pub fn out(kind: MsgType) -> Outgoing {
    let result = kind == MsgType::Result;
    Outgoing {
        from: "queue-admin".into(),
        to: "mac-admin".into(),
        kind,
        subject: "s".into(),
        body: SECRET.into(),
        reply_to: result.then(|| TASK_IN_ID.into()),
        parent: None,
        status: result.then_some(Status::Ok),
    }
}

pub fn reply() -> DoneRequest {
    DoneRequest {
        name: "queue-admin".into(),
        id: TASK_IN_ID.into(),
        status: None,
        reply: true,
        reject: false,
        no_answer: false,
        input: DoneInput {
            reply: Some(SECRET.into()),
            reason: None,
        },
    }
}

/// `entry`, whose time is not over on any day that this test runs.
fn in_time(mut entry: Entry) -> Entry {
    entry.expires_at = value("2099-01-01T00:00:00Z");
    entry
}

/// `entry`, whose time is over.
fn overdue(mut entry: Entry) -> Entry {
    entry.expires_at = value(QUEUED);
    entry.queued_at = value("2026-12-30T10:15:00Z");
    entry
}

fn message(entry: &Entry) -> &Message {
    match &entry.content {
        Content::Message { message, .. } => message,
        Content::Control { .. } => panic!("a control command"),
    }
}

#[track_caller]
fn assert_error<T: std::fmt::Debug>(result: Result<T>, code: i32, text: &str) {
    let e = result.unwrap_err();
    assert_eq!(e.code, code, "{e}");
    assert!(e.message.contains(text), "{e}");
    assert!(!e.message.contains(SECRET), "{e}");
}

const CLAIMED: &str = "Nothing was moved; the message is still claimed.";

/// Refused, with `text`, and `TASK_IN` is still claimed.
#[track_caller]
fn assert_claimed<T: std::fmt::Debug>(fx: &Fx, result: Result<T>, code: i32, text: &str) {
    let e = result.unwrap_err();
    assert_eq!(e.code, code, "{e}");
    assert!(e.message.contains(text), "{e}");
    assert!(e.message.ends_with(CLAIMED), "{e}");
    assert!(!e.message.contains(SECRET), "{e}");
    assert_eq!(fx.task(), ["claimed"]);
    assert_eq!(fx.temporary(), 0);
}

#[test]
fn a_task_waits_in_the_outbox() {
    let fx = fx();
    let sent = fx.send(out(MsgType::Task)).unwrap();
    let entry = fx.only();
    assert_eq!(message(&entry).id, sent.id);
    assert_eq!(message(&entry).to, "mac-admin");
    assert_eq!(message(&entry).body, SECRET);
    assert_eq!(message(&entry).hops, 0);
    assert_eq!(entry.registration, value(MAC_ADMIN));
    assert_eq!(entry.state, State::Waiting);
    let life = entry.expires_at.get().duration_since(entry.queued_at.get());
    assert_eq!(life.as_hours(), 24);
    assert_eq!(
        sent.notes,
        ["queued for mac, not delivered yet. To follow it: cq list --as queue-admin --outgoing"]
    );
    assert_eq!(fx.temporary(), 0);
    assert!(!fx.root.inbox("mac-admin").exists());
}

#[test]
fn a_result_names_the_transfer_of_its_task_and_lives_longer() {
    let fx = fx();
    fx.send(out(MsgType::Result)).unwrap();
    let entry = fx.only();
    let Content::Message {
        message,
        reply_to_transfer,
        ..
    } = &entry.content
    else {
        panic!("a control command");
    };
    assert_eq!(*reply_to_transfer, Some(value(TASK_IN)));
    assert_eq!(message.reply_to.as_deref(), Some(TASK_IN_ID));
    assert_eq!(message.hops, 1);
    let life = entry.expires_at.get().duration_since(entry.queued_at.get());
    assert_eq!(life.as_hours(), 7 * 24);
}

/// Each refusal of `cq send`, in the order of the checks. Each case also has
/// the faults of the cases after it.
#[test]
fn send_is_refused_in_order() {
    let fx = fx();
    let long = |kind| Outgoing {
        subject: "x".repeat(1025),
        ..out(kind)
    };
    let send = |out: Outgoing| fx.send(out);
    fs::write(fx.root.pause(), "").unwrap();
    fx.change(|list| {
        list.outgoing.clear();
        list.aliases.get_mut("mac-admin").unwrap().state = InForce::Removed;
    });
    assert_error(
        send(long(MsgType::Task)),
        exit::REFUSED,
        "not registered any more",
    );
    fx.change(|list| list.outgoing.clear());
    assert_error(send(long(MsgType::Task)), exit::REFUSED, "PAUSE");
    fs::remove_file(fx.root.pause()).unwrap();
    let parent = Outgoing {
        parent: Some(TASK_IN_ID.into()),
        ..long(MsgType::Task)
    };
    assert_error(send(parent), exit::REFUSED, "--parent");
    let without = Outgoing {
        reply_to: None,
        ..long(MsgType::Result)
    };
    assert_error(send(without), exit::REFUSED, "needs --reply-to");
    let info = Outgoing {
        reply_to: Some(TASK_IN_ID.into()),
        ..long(MsgType::Info)
    };
    assert_error(send(info), exit::REFUSED, "only for --type result");
    assert_error(
        send(long(MsgType::Task)),
        exit::REFUSED,
        "cq-bridge allow queue-admin to mac-admin --types task",
    );
    fx.change(|_| ());
    assert_error(send(long(MsgType::Task)), exit::REFUSED, "1025 bytes");
    assert!(fx.queued().is_empty());
    assert_eq!(fx.temporary(), 0);
}

#[test]
fn a_result_answers_only_a_task_of_the_session_that_gets_it() {
    let fx = fx();
    let to = |id: &str| Outgoing {
        reply_to: Some(id.into()),
        ..out(MsgType::Result)
    };
    assert_error(fx.send(to(TASK_OUT_ID)), exit::REFUSED, "is not in");
    // A result, and a task from a local session.
    fx.claimed(&result_in());
    assert_error(fx.send(to(RESULT_IN_ID)), exit::REFUSED, "is a result");
    let local = send::file_bytes(&task_in().message);
    let path = message_file(&fx.root.done("queue-admin"), "20261231T101501Z-a-0001");
    fs::write(path, local).unwrap();
    assert_error(
        fx.send(to("20261231T101501Z-a-0001")),
        exit::REFUSED,
        "mac-admin is not the session that sent",
    );
    fx.other_session();
    assert_error(
        fx.send(to(TASK_IN_ID)),
        exit::REFUSED,
        "mac-admin is not the session that sent",
    );
    assert!(fx.queued().is_empty());
}

/// The limits count what waits for a remote session and what was sent there.
#[test]
fn the_hourly_limits_count_the_outbox() {
    let fx = fx();
    for _ in 0..39 {
        fx.send(out(MsgType::Info)).unwrap();
    }
    let mut sent = in_state(task_out(), State::Stored);
    sent.queued_at = timefmt::now().into();
    let path = fx.entry(&sent);
    assert_error(fx.send(out(MsgType::Info)), exit::REFUSED, "rate limit");
    assert_claimed(&fx, fx.reply(), exit::REFUSED, "rate limit");
    fs::remove_file(path).unwrap();
    fx.send(out(MsgType::Info)).unwrap();
}

#[test]
fn a_full_outbox_refuses_and_keeps_the_task() {
    let fx = fx();
    fx.change(|list| list.computers.get_mut(&value("mac")).unwrap().max_waiting = 1);
    fx.entry(&in_time(task_out()));
    assert_error(
        fx.send(out(MsgType::Task)),
        exit::REFUSED,
        "1 of at most 1 entries",
    );
    assert_claimed(&fx, fx.reply(), exit::REFUSED, "Run the same command again");
    // By size: files that `cq` cannot read count too.
    fx.change(|_| ());
    let big = fx.bridge.folder(Folder::Outbox).join("mac").join("x.json");
    fs::write(&big, vec![b' '; MAX_OUTBOX_BYTES as usize - 300]).unwrap();
    assert_error(fx.send(out(MsgType::Task)), exit::REFUSED, "8388608 bytes");
    fs::remove_file(big).unwrap();
    fx.reply().unwrap();
}

#[test]
fn done_queues_the_answer_and_says_so() {
    let fx = fx();
    let report = fx.reply().unwrap();
    assert_eq!(fx.task(), ["done"]);
    let entry = fx.only();
    assert_eq!(report.reply_id.as_deref(), Some(&*message(&entry).id));
    assert_eq!(message(&entry).subject, "Re: Run the tests");
    assert_eq!(message(&entry).status, Some(Status::Ok));
    assert_eq!(message(&entry).hops, 1);
    assert!(report.note.unwrap().starts_with("queued for mac"));
}

#[test]
fn a_rejection_goes_to_the_sender_and_keeps_its_reason_file() {
    let fx = fx();
    fx.reject().unwrap();
    assert_eq!(fx.task(), ["rejected"]);
    let dir = fx.root.rejected("queue-admin");
    assert!(crate::root::reason_file(&dir, TASK_IN_ID).is_file());
    let entry = fx.only();
    assert_eq!(message(&entry).subject, "Rejected: Run the tests");
    assert_eq!(message(&entry).status, Some(Status::Rejected));
}

/// `Re: ` makes the longest subject too long. The cut never splits a
/// character.
#[test]
fn a_long_subject_is_cut_between_characters() {
    let fx = fx();
    let mut task = task_in();
    task.message.subject = "\u{e9}".repeat(512);
    fx.claimed(&task);
    fx.reply().unwrap();
    let entry = fx.only();
    let subject = &message(&entry).subject;
    assert_eq!(subject.len(), 1024);
    task.message.subject = format!("x{}", "\u{e9}".repeat(511));
    fx.claimed(&task);
    fs::remove_file(message_file(&fx.root.done("queue-admin"), TASK_IN_ID)).unwrap();
    fs::remove_dir_all(fx.bridge.folder(Folder::Outbox).join("mac")).unwrap();
    fx.reply().unwrap();
    let entry = fx.only();
    assert_eq!(message(&entry).subject.len(), 1023);
}

/// One answer for one task, whatever its state, except one that was
/// certainly not delivered.
#[test]
fn a_second_answer_needs_a_first_one_that_was_not_delivered() {
    for state in [
        State::Waiting,
        State::Tried,
        State::Unclear,
        State::Stored,
        State::Held,
    ] {
        let fx = fx();
        fx.entry(&in_time(in_state(result_out(), state)));
        let text = format!("transfer {RESULT_OUT}, state {}", word(state));
        assert_error(fx.send(out(MsgType::Result)), exit::REFUSED, &text);
        assert_claimed(&fx, fx.reply(), exit::REFUSED, &text);
        assert_claimed(
            &fx,
            fx.reject(),
            exit::REFUSED,
            &format!("cq done --as queue-admin {TASK_IN_ID}"),
        );
    }
    for state in [State::Refused, State::Expired] {
        let fx = fx();
        let mut earlier = in_state(result_out(), state);
        if state == State::Refused {
            earlier.code = Some(crate::bridge::receipt::Code::NoRule);
        }
        let path = fx.entry(&earlier);
        // A crash can leave a final entry in the outbox.
        fx.reply().unwrap();
        assert_eq!(fx.task(), ["done"]);
        assert_eq!(fx.queued().len(), 1);
        assert!(path.exists());
    }
}

/// An answer whose time is over while it waits was never sent, so another
/// may follow it. The first one is `expired` before that, for good.
#[test]
fn an_overdue_waiting_answer_expires_and_makes_way() {
    let fx = fx();
    let mut earlier = overdue(result_out());
    earlier.next_try = Some(earlier.expires_at);
    let path = fx.entry(&earlier);
    let sent = fx
        .bridge
        .transfer(Folder::Sent, &earlier.computer, &earlier.transfer_id);
    let disk = Disk::watch();
    assert!(
        disk.crash_after("outbox.expired", || fx.reply().map(drop))
            .is_none()
    );
    disk.power_cut();
    assert_eq!(fx.task(), ["claimed"]);
    let expired: Entry = bridge::read(&path).unwrap();
    assert_eq!(expired.state, State::Expired);
    assert!(!expired.noticed && expired.finished_at.is_some());

    // The move to `sent/` is left to the bridge, or done by the next run.
    fx.entry(&earlier);
    fx.reply().unwrap();
    disk.power_cut();
    assert_eq!(fx.task(), ["done"]);
    assert!(!path.exists());
    let expired: Entry = bridge::read(&sent).unwrap();
    assert_eq!(expired.state, State::Expired);
    // The bridge needs it after a restart.
    assert_eq!(expired.next_try, earlier.next_try);
    let answer = fx.only();
    assert_ne!(answer.transfer_id, earlier.transfer_id);
}

/// The other computer may have an answer that was tried, whatever the time.
/// The error has the state that `cq list --outgoing` shows.
#[test]
fn an_overdue_answer_that_was_tried_does_not_make_way() {
    let fx = fx();
    let earlier = overdue(in_state(result_out(), State::Tried));
    let path = fx.entry(&earlier);
    let text = format!("transfer {RESULT_OUT}, state unclear");
    assert_error(fx.send(out(MsgType::Result)), exit::REFUSED, &text);
    assert_claimed(&fx, fx.reply(), exit::REFUSED, &text);
    assert_eq!(bridge::read::<Entry>(&path).unwrap(), earlier);
}

#[test]
fn an_overdue_answer_that_cannot_be_written_queues_nothing() {
    let fx = fx();
    let earlier = overdue(result_out());
    let path = fx.entry(&earlier);
    let disk = Disk::watch();
    disk.at(Step::Renamed, &path, || {
        Err(std::io::Error::other("no flush"))
    });
    assert_claimed(&fx, fx.reply(), exit::ERROR, "nothing was queued");
    disk.power_cut();
    assert_eq!(bridge::read::<Entry>(&path).unwrap(), earlier);
}

/// Only what still waits takes room in the outbox.
#[test]
fn an_overdue_or_finished_entry_takes_no_room() {
    let fx = fx();
    fx.change(|list| list.computers.get_mut(&value("mac")).unwrap().max_waiting = 1);
    let waits = fx.entry(&overdue(task_out()));
    // A crash left it in the outbox.
    let finished = in_state(control_out(), State::Applied);
    let mac = value("mac");
    let path = fx
        .bridge
        .transfer(Folder::Outbox, &mac, &finished.transfer_id);
    fx.bridge.write(&path, &finished).unwrap();
    let tried = fx.entry(&overdue(in_state(result_out(), State::Tried)));
    assert_error(
        fx.send(out(MsgType::Task)),
        exit::REFUSED,
        "1 of at most 1 entries",
    );
    assert!(!waits.exists());
    fs::remove_file(tried).unwrap();
    fx.send(out(MsgType::Task)).unwrap();
}

/// What `cq` relies on is durable with its folder, also in `sent/`.
#[test]
fn the_folder_of_an_earlier_answer_is_made_durable_too() {
    let fx = fx();
    let disk = Disk::watch();
    let earlier = in_state(result_out(), State::Expired);
    let dir = fx.bridge.folder(Folder::Sent).join("mac");
    let path = message_file(&dir, RESULT_OUT);
    fsutil::durable_dir(&dir).unwrap();
    fs::write(&path, bridge::file_bytes(&earlier)).unwrap();
    disk.fail_flush(&fx.bridge.folder(Folder::Sent));
    let e = fx.send(out(MsgType::Result)).unwrap_err();
    assert_eq!(e.code, exit::ERROR, "{e}");
    fx.send(out(MsgType::Result)).unwrap();
    disk.power_cut();
    assert_eq!(bridge::read::<Entry>(&path).unwrap(), earlier);
}

/// A junction would put the entry into the outbox of another computer.
#[test]
fn a_redirected_outbox_takes_nothing() {
    let fx = fx();
    for folder in [Folder::Outbox, Folder::Sent] {
        let top = fx.bridge.folder(folder);
        let (mac, pc) = (top.join("mac"), top.join("pc"));
        fs::create_dir(&pc).unwrap();
        redirect(&mac, &pc);
        assert_error(
            fx.send(out(MsgType::Task)),
            exit::REFUSED,
            "link or a junction",
        );
        assert_claimed(&fx, fx.reply(), exit::REFUSED, "link or a junction");
        assert_eq!(fs::read_dir(&pc).unwrap().count(), 0);
        fs::remove_dir(&mac)
            .or_else(|_| fs::remove_file(&mac))
            .unwrap();
    }
    fx.reply().unwrap();
}

/// The new answer relies on the state of the earlier one, so that state must
/// survive a power cut.
#[test]
fn an_earlier_answer_is_made_durable_first() {
    let fx = fx();
    let mut earlier = in_state(result_out(), State::Expired);
    let path = fx.entry(&earlier);
    earlier.noticed = true;
    let disk = Disk::watch();
    // As the bridge left it: written, but not flushed.
    disk.at(Step::Renamed, &path, || {
        Err(std::io::Error::other("no flush"))
    });
    assert!(fx.bridge.write(&path, &earlier).is_err());
    let tmp = fx.bridge.folder(Folder::Tmp);
    disk.fail_flush(&message_file(&tmp, &format!(".{RESULT_OUT}")));
    assert_claimed(&fx, fx.reply(), exit::ERROR, "nothing was queued");
    assert!(fx.queued().is_empty());
    fx.reply().unwrap();
    disk.power_cut();
    assert_eq!(bridge::read::<Entry>(&path).unwrap(), earlier);
}

/// Nobody can tell whether a file that cannot be read is an answer.
#[test]
fn a_damaged_entry_stops_a_result_but_no_task() {
    let fx = fx();
    let path = fx.entry(&task_out());
    fs::write(&path, "{").unwrap();
    assert_error(fx.send(out(MsgType::Result)), exit::ERROR, "cannot be read");
    assert_claimed(&fx, fx.reply(), exit::ERROR, "cq done --as queue-admin");
    fx.send(out(MsgType::Task)).unwrap();
}

#[test]
fn a_crash_of_send_leaves_nothing_or_one_message() {
    for (step, queued) in [("send.staged", 0), ("send.queued", 1)] {
        let fx = fx();
        let disk = Disk::watch();
        assert!(
            disk.crash_after(step, || fx.send(out(MsgType::Task)))
                .is_none()
        );
        assert_eq!(fx.queued().len(), queued, "{step}");
        assert_eq!(fx.temporary(), 1 - queued, "{step}");
        // A power cut after a move that was durable changes nothing.
        disk.power_cut();
        assert_eq!(fx.queued().len(), queued, "{step}");
        // The next one works.
        fx.send(out(MsgType::Task)).unwrap();
        assert_eq!(fx.queued().len(), queued + 1, "{step}");
    }
}

/// A crash never runs a finished task again, and never loses the answer
/// without a trace (R16): the task is claimed, or the answer can be sent, or
/// it is queued and a second one is refused.
#[test]
fn a_crash_of_done_never_runs_the_task_again_or_loses_the_answer() {
    for (step, task, queued) in [
        ("done.staged", "claimed", 0),
        ("done.moved", "done", 0),
        ("done.queued", "done", 1),
    ] {
        let fx = fx();
        let disk = Disk::watch();
        assert!(disk.crash_after(step, || fx.reply()).is_none());
        disk.power_cut();
        assert_eq!(fx.task(), [task], "{step}");
        assert_eq!(fx.queued().len(), queued, "{step}");
        let answer = |out| fx.send(out).map(|sent| sent.id);
        match step {
            // The same command again.
            "done.staged" => {
                fx.reply().unwrap();
                assert_eq!(fx.task(), ["done"]);
            }
            "done.moved" => {
                let again = fx.reply();
                assert_error(again, exit::NOT_FOUND, "not claimed");
                answer(out(MsgType::Result)).unwrap();
            }
            _ => {}
        }
        assert_eq!(fx.queued().len(), 1, "{step}");
        assert_error(
            answer(out(MsgType::Result)),
            exit::REFUSED,
            "an answer to this task",
        );
    }
}

/// A rejected task whose answer was lost in a crash.
#[test]
fn the_rejection_can_be_sent_after_a_crash() {
    let fx = fx();
    let disk = Disk::watch();
    assert!(disk.crash_after("done.moved", || fx.reject()).is_none());
    assert_eq!(fx.task(), ["rejected"]);
    let rejected = Outgoing {
        status: Some(Status::Rejected),
        ..out(MsgType::Result)
    };
    fx.send(rejected).unwrap();
    assert_eq!(message(&fx.only()).status, Some(Status::Rejected));
}

/// The rename of the entry with the given transfer ID cannot be hooked by
/// name, because the ID is new. So the folder is what fails.
fn outbox_folder_fails(fx: &Fx) {
    let dir = fx.bridge.folder(Folder::Outbox).join("mac");
    fs::create_dir_all(dir.parent().unwrap()).unwrap();
    let _ = fs::remove_dir_all(&dir);
    fs::write(dir, "").unwrap();
}

#[test]
fn a_folder_that_cannot_be_made_queues_nothing() {
    let fx = fx();
    outbox_folder_fails(&fx);
    let e = fx.send(out(MsgType::Task)).unwrap_err();
    assert_eq!(e.code, exit::ERROR, "{e}");
    let e = fx.reply().unwrap_err();
    assert_eq!(e.code, exit::ERROR, "{e}");
    assert!(e.message.ends_with(CLAIMED), "{e}");
    assert_eq!(fx.task(), ["claimed"]);
    assert_eq!(fx.temporary(), 0);
}

/// An entry that is ready, and the outbox that it goes to.
fn staged(fx: &Fx) -> (Staged, PathBuf) {
    let route = Route::to_session(&alias_list(), "mac-admin").unwrap();
    let outbox = Outbox::open(&fx.root, route).unwrap();
    let mut entry = task_out();
    entry.queued_at = timefmt::now().into();
    let staged = outbox.stage(&entry).unwrap();
    let path = staged.path.clone();
    (staged, path)
}

#[test]
fn a_failed_move_leaves_nothing_behind() {
    let fx = fx();
    let (staged, path) = staged(&fx);
    let disk = Disk::watch();
    for _ in 0..10 {
        disk.at(Step::Rename, &path, || {
            Err(std::io::Error::other("no rename"))
        });
    }
    let e = staged.queue().unwrap_err();
    assert!(!e.unknown, "{e:?}");
    assert!(!path.exists());
    assert_eq!(fx.temporary(), 0);
}

/// The move worked, but a power cut can undo it: queued, with a warning.
#[test]
fn a_move_that_is_not_durable_counts_as_queued() {
    let fx = fx();
    let (staged, path) = staged(&fx);
    let disk = Disk::watch();
    disk.at(Step::Renamed, &path, || {
        Err(std::io::Error::other("no flush"))
    });
    let warning = staged.queue().unwrap().expect("a warning");
    assert!(warning.contains("a power cut could undo that"), "{warning}");
    assert_eq!(fx.queued().len(), 1);
}

/// The file is at neither place, so nobody can tell.
#[test]
fn an_entry_that_is_nowhere_is_not_reported_as_unsent() {
    let fx = fx();
    let (staged, path) = staged(&fx);
    fs::remove_file(&staged.tmp).unwrap();
    let e = staged.queue().unwrap_err();
    assert!(e.unknown, "{e:?}");
    assert!(!path.exists());
}

/// The task cannot be moved: it stays claimed, and no answer is queued.
#[test]
fn a_task_that_cannot_move_gets_no_answer() {
    let fx = fx();
    let moved = message_file(&fx.root.done("queue-admin"), TASK_IN_ID);
    fs::write(&moved, "").unwrap();
    let e = fx.reply().unwrap_err();
    assert!(e.message.contains("already exists"), "{e}");
    assert!(fx.queued().is_empty());
    assert_eq!(fx.temporary(), 0);
    fs::remove_file(moved).unwrap();
    fx.reply().unwrap();
}

/// The move of the task is not durable at once. The second flush works, so
/// no power cut brings the task back after its answer is queued.
#[test]
fn a_task_whose_move_is_flushed_again_gets_its_answer() {
    let fx = fx();
    let moved = message_file(&fx.root.done("queue-admin"), TASK_IN_ID);
    let disk = Disk::watch();
    disk.at(Step::Renamed, &moved, || {
        Err(std::io::Error::other("no flush"))
    });
    fx.reply().unwrap();
    disk.power_cut();
    assert_eq!(fx.task(), ["done"]);
    assert_eq!(fx.queued().len(), 1);
}

/// The second flush fails too: no answer is queued, neither by `cq done` nor
/// by `cq send`, until the task stays where it is.
#[test]
fn a_task_that_could_come_back_gets_no_answer() {
    for reject in [false, true] {
        let command = format!(
            "cq send --from queue-admin --to mac-admin --type result --status {} --reply-to {TASK_IN_ID}",
            if reject { "rejected" } else { "ok" }
        );
        let undone = |fx: &Fx, disk: &Disk| {
            let name = "queue-admin";
            let dir = if reject {
                fx.root.rejected(name)
            } else {
                fx.root.done(name)
            };
            let moved = message_file(&dir, TASK_IN_ID);
            disk.at(Step::Renamed, &moved, || {
                Err(std::io::Error::other("no flush"))
            });
            disk.fail_flush(&moved);
            let run = || if reject { fx.reject() } else { fx.reply() };
            let e = run().unwrap_err();
            assert_eq!(e.code, exit::REPLY_NOT_SENT, "{e}");
            assert!(e.message.contains("a power cut could undo that"), "{e}");
            assert!(e.message.contains(&command), "{e}");
            assert!(!e.message.contains(SECRET), "{e}");
            assert_eq!(fx.queued().len(), 0);
            assert_eq!(fx.temporary(), 0);
            moved
        };
        let again = || {
            let status = if reject { Status::Rejected } else { Status::Ok };
            Outgoing {
                status: Some(status),
                ..out(MsgType::Result)
            }
        };

        // The task comes back, and it has no answer.
        let fx = fx();
        let disk = Disk::watch();
        undone(&fx, &disk);
        disk.power_cut();
        assert_eq!(fx.task(), ["claimed"]);
        assert!(fx.queued().is_empty());
        drop(disk);

        // The command from the error makes the move durable first.
        let fx = self::fx();
        let disk = Disk::watch();
        let moved = undone(&fx, &disk);
        disk.fail_flush(&moved);
        let e = fx.send(again()).unwrap_err();
        assert_eq!(e.code, exit::ERROR, "{e}");
        assert!(e.message.contains("bring the task"), "{e}");
        assert!(fx.queued().is_empty());
        fx.send(again()).unwrap();
        disk.power_cut();
        assert_eq!(fx.task(), [if reject { "rejected" } else { "done" }]);
        assert_eq!(fx.queued().len(), 1);
    }
}

/// `cq done` without `--reply` does not flush. The answer that follows does.
#[test]
fn an_answer_by_hand_makes_the_task_stay_finished() {
    let fx = fx();
    let disk = Disk::watch();
    let plain = DoneRequest {
        reply: false,
        input: DoneInput {
            reply: None,
            reason: None,
        },
        ..reply()
    };
    done::done(&fx.root, plain).unwrap();
    fx.send(out(MsgType::Result)).unwrap();
    disk.power_cut();
    assert_eq!(fx.task(), ["done"]);
    assert_eq!(fx.queued().len(), 1);
}

/// `cq requeue` brings the task back between the first look and the lock of
/// the session.
#[test]
fn an_answer_by_hand_looks_for_its_task_under_the_claim_lock() {
    let fx = fx();
    fx.reject().unwrap();
    fs::remove_dir_all(fx.bridge.folder(Folder::Outbox).join("mac")).unwrap();
    let lock = locks::claim(&fx.root, "queue-admin").unwrap();
    let root = fx.root.path().to_owned();
    let sender = std::thread::spawn(move || {
        let sent = send::send(&Root::at(root), out(MsgType::Result), Hops::Lookup);
        sent.map(|sent| sent.id).map_err(|e| (e.code, e.message))
    });
    // It has looked, and waits for the lock.
    std::thread::sleep(Duration::from_millis(500));
    assert!(!sender.is_finished());
    let name = "queue-admin";
    let from = message_file(&fx.root.rejected(name), TASK_IN_ID);
    fs::rename(from, message_file(&fx.root.inbox(name), TASK_IN_ID)).unwrap();
    drop(lock);
    let (code, text) = sender.join().unwrap().unwrap_err();
    assert_eq!(code, exit::REFUSED, "{text}");
    assert!(text.contains("is not in"), "{text}");
    assert!(fx.queued().is_empty());
    assert_eq!(fx.temporary(), 0);
}

/// Another task with the same ID, from the same session, takes the place of
/// the first one between the first look and the lock of the session.
#[test]
fn an_answer_by_hand_is_only_for_the_task_that_it_found_first() {
    let fx = fx();
    let path = message_file(&fx.root.done("queue-admin"), TASK_IN_ID);
    fs::rename(
        message_file(&fx.root.processing("queue-admin"), TASK_IN_ID),
        &path,
    )
    .unwrap();
    let lock = locks::claim(&fx.root, "queue-admin").unwrap();
    let root = fx.root.path().to_owned();
    let sender = std::thread::spawn(move || {
        let sent = send::send(&Root::at(root), out(MsgType::Result), Hops::Lookup);
        sent.map(|sent| sent.id).map_err(|e| (e.code, e.message))
    });
    // It has looked, and waits for the lock.
    std::thread::sleep(Duration::from_millis(500));
    assert!(!sender.is_finished());
    let mut other = task_in();
    other.remote.transfer_id = value(&"e".repeat(32));
    fs::write(&path, bridge::file_bytes(&other)).unwrap();
    drop(lock);
    let (code, text) = sender.join().unwrap().unwrap_err();
    assert_eq!(code, exit::REFUSED, "{text}");
    assert!(text.contains("was replaced by another one"), "{text}");
    assert!(fx.queued().is_empty());
    assert_eq!(fx.temporary(), 0);
}

/// `requeue` cannot run while the entry of the answer is on its way.
#[test]
fn an_answer_by_hand_holds_the_claim_lock_until_it_is_queued() {
    let fx = fx();
    let path = fx.root.claim_lock("queue-admin");
    let disk = Disk::watch();
    let tried = std::rc::Rc::new(std::cell::Cell::new(None));
    let seen = tried.clone();
    // Directly after the rename of the entry, whose name is not known here.
    let folder = fx.bridge.folder(Folder::Outbox).join("mac");
    disk.at(Step::Flush, &folder, move || {
        let free = fsutil::open_lock_file(&path).unwrap().try_lock().is_ok();
        seen.set(Some(free));
        Ok(())
    });
    fx.send(out(MsgType::Result)).unwrap();
    assert_eq!(tried.get(), Some(false));
}

/// Exit 4 after the move, through `cq done`: the rename of the entry fails,
/// or nobody can tell whether it worked. The command in the error sends the
/// answer, once.
#[test]
fn an_answer_that_is_not_queued_can_be_sent_by_hand() {
    for unknown in [false, true] {
        let fx = fx();
        let name = "queue-admin";
        let moved = message_file(&fx.root.done(name), TASK_IN_ID);
        let folder = fx.bridge.folder(Folder::Outbox).join("mac");
        let tmp = fx.bridge.folder(Folder::Tmp);
        let disk = Disk::watch();
        let mac = folder.clone();
        disk.at(Step::Renamed, &moved, move || {
            if unknown {
                for file in fs::read_dir(tmp)? {
                    fs::remove_file(file?.path())?;
                }
                Ok(())
            } else {
                fs::remove_dir(mac)
            }
        });
        let e = fx.reply().unwrap_err();
        assert_eq!(e.code, exit::REPLY_NOT_SENT, "{e}");
        let what = if unknown {
            "nobody can tell whether the answer is queued"
        } else {
            "the answer was not queued"
        };
        assert!(e.message.contains(what), "{e}");
        assert!(
            e.message.contains(&format!(
                "cq send --from {name} --to mac-admin --type result --status ok --reply-to {TASK_IN_ID}"
            )),
            "{e}"
        );
        assert!(!e.message.contains(SECRET), "{e}");
        assert_eq!(fx.task(), ["done"]);
        assert_eq!(fx.temporary(), 0);
        assert!(fx.queued().is_empty());

        fx.send(out(MsgType::Result)).unwrap();
        assert_eq!(fx.queued().len(), 1);
        assert_error(
            fx.send(out(MsgType::Result)),
            exit::REFUSED,
            "an answer to this task",
        );
    }
}

/// The task is at neither place after the move, for example because its
/// folder cannot be read.
#[test]
fn a_task_that_is_nowhere_gets_no_answer() {
    let fx = fx();
    let moved = message_file(&fx.root.done("queue-admin"), TASK_IN_ID);
    let disk = Disk::watch();
    let gone = moved.clone();
    disk.at(Step::Renamed, &moved, move || {
        fs::remove_file(gone)?;
        Err(std::io::Error::other("no answer"))
    });
    let e = fx.reply().unwrap_err();
    assert_eq!(e.code, exit::ERROR, "{e}");
    assert!(e.message.contains("could not tell whether"), "{e}");
    assert!(e.message.contains("--type result --status ok"), "{e}");
    assert!(fx.queued().is_empty());
    assert_eq!(fx.temporary(), 0);
}

/// The lock is held from the last checks until the entry is queued.
#[test]
fn nobody_else_gets_the_lock_before_the_entry_is_queued() {
    let fx = fx();
    let (staged, _) = staged(&fx);
    let path = fx.bridge.computer_lock(&value("mac"));
    let free = || fsutil::open_lock_file(&path).unwrap().try_lock().is_ok();
    assert!(!free());
    staged.queue().unwrap();
    assert!(free());
    drop(locks::computer(&fx.bridge, &value("mac")).unwrap());
}

/// Without a time, no number of minutes ends it, so the text may not say one.
#[test]
fn a_file_with_no_time_that_can_be_read_has_a_way_out_too() {
    let now = Time::from(timefmt::now());
    let text = way_out(Err(std::io::Error::other("no time")), now).unwrap();
    assert!(text.contains("move it out of bridge/"), "{text}");
    assert!(!text.contains("minutes"), "{text}");
    let written = |ago: i64| Ok((now.get() - jiff::SignedDuration::from_secs(ago)).into());
    assert!(way_out(written(590), now).unwrap().contains("10 minutes"));
    assert_eq!(way_out(written(700), now), None);
}
