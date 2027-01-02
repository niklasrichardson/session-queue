//! The sender without a network. The entries go from the example for the PC
//! to that for the Mac, and the clock is the one of the example files.

mod delivery;
mod notices;
mod results;
mod shared;

use cq::bridge::fixtures::{
    Event, MAC_ADMIN, SOON, TASK_OUT, in_state, receipt_for, result_out, state_rows, task_out,
    value,
};
use cq::bridge::receipt;
use cq::faults::{Disk, Step};
use cq::message;
use cq::root::message_file;

use super::*;
use crate::fixtures::{FP2, MAC_KEY, Setup, accept, as_accepted, edit, example, rules};
use crate::values::Fingerprint;

const ALLOWED: &str = "from = \"queue-admin\"\nto = \"mac-admin\"\ntypes = [\"task\", \"result\"]";
const ON_MAC: &str = "from = \"pc-queue-admin\"\nto = \"admin\"\ntypes = [\"task\", \"result\"]";

/// The PC, with its sender. Nothing else runs here.
struct Pc {
    setup: Setup,
    root: Root,
    bridge: Bridge,
    receiver: Arc<Receiver>,
    sender: Sender,
    now: Timestamp,
}

impl Pc {
    fn new() -> Self {
        let setup = Setup::new();
        let root = Root::at(setup.root());
        let bridge = setup.bridge();
        bridge.make_durable(&Folder::ALL).unwrap();
        let (receiver, sender) = sender(&setup, &root);
        let new = Self {
            receiver,
            sender,
            root,
            bridge,
            setup,
            now: value::<Time>(SOON).get(),
        };
        new.write_edited(&new.rules());
        accept(&new.setup, &new.rules());
        new
    }

    /// `queue-admin` may send tasks and infos to both computers.
    fn rules(&self) -> String {
        let types = |rule: &str| rule.replace("\"result\"", "\"info\", \"result\"");
        let to_mac = types(ALLOWED);
        let to_nas = to_mac.replace("mac-admin", "nas-admin");
        let both = format!("{to_mac}\n\n[[allow]]\n{to_nas}");
        edit(&rules(&self.setup), ALLOWED, &both)
    }

    fn write_edited(&self, text: &str) {
        self.setup.write_edited(text);
    }

    /// Change the rules, and accept that.
    fn accept(&self, old: &str, new: &str) {
        let text = edit(&self.rules(), old, new);
        self.write_edited(&text);
        accept(&self.setup, &text);
    }

    /// No rule lets a message go to the Mac.
    fn forbid(&self) {
        let rule = ALLOWED.replace("\"result\"", "\"info\", \"result\"");
        self.accept(&rule, &rule.replace("\"task\", \"info\", ", ""));
    }

    /// A new bridge, which knows nothing of what the last one had in memory.
    fn restart(&mut self) {
        (self.receiver, self.sender) = sender(&self.setup, &self.root);
    }

    fn after(&mut self, seconds: i64) {
        self.now = Timestamp::from_second(self.now.as_second() + seconds).unwrap();
    }

    fn put_in(&self, folder: Folder, entry: &Entry) {
        let path = self
            .bridge
            .transfer(folder, &entry.computer, &entry.transfer_id);
        self.bridge.write(&path, entry).unwrap();
    }

    fn put(&self, entry: &Entry) {
        self.put_in(Folder::Outbox, entry);
    }

    fn caller(&self, computer: &str) -> Caller {
        let (key, ip) = match computer {
            "nas" => (FP2, "192.168.1.30"),
            _ => (MAC_KEY, "192.168.1.20"),
        };
        let port = self.setup.read_accepted().computers[&value::<ComputerName>(computer)].port;
        Caller {
            computer: value(computer),
            fingerprint: Fingerprint::parse(key).unwrap(),
            address: format!("{ip}:{port}").parse().unwrap(),
        }
    }

    fn try_next(&self, computer: &str) -> Result<Option<Frame>, Stop> {
        let caller = self.caller(computer);
        self.sender.take_next(&caller, &|| Ok(()), &|| self.now)
    }

    #[track_caller]
    fn next(&self) -> Option<Frame> {
        self.try_next("mac").unwrap()
    }

    /// What the next request is about.
    #[track_caller]
    fn next_id(&self) -> Option<String> {
        self.next().map(|frame| id_of(&frame).to_string())
    }

    /// The answer of the Mac. Gives the lines for the log.
    #[track_caller]
    fn answer(&self, request: &Frame, receipt: &Receipt) -> Vec<String> {
        receipt.check().unwrap();
        let (mac, mut lines) = (value("mac"), Vec::new());
        let result = self
            .sender
            .take_answer(&mac, request, receipt, &|| self.now, &mut lines);
        result.unwrap();
        lines
    }

    /// One request, and what the Mac made of it.
    #[track_caller]
    fn deliver(&self, mac: &Mac) -> Option<Receipt> {
        let request = self.next()?;
        let receipt = mac.take(&request, self.now);
        self.answer(&request, &receipt);
        Some(receipt)
    }

    /// As the running bridge does each second.
    fn look(&self) -> Vec<Ready> {
        let rules = self.setup.read_accepted();
        self.sender.look(Some(&rules), &|| self.now)
    }

    /// The copies of an entry of `mac`, with their folders.
    fn all(&self, id: &str) -> Vec<(Folder, Entry)> {
        let found = [Folder::Outbox, Folder::Sent].map(|folder| {
            let path = self.bridge.transfer(folder, &value("mac"), &value(id));
            Some((folder, bridge::read(&path).ok()?))
        });
        found.into_iter().flatten().collect()
    }

    /// The only copy, which must be in the folder for its state.
    #[track_caller]
    fn entry(&self, id: &str) -> Entry {
        let mut all = self.all(id);
        assert_eq!(all.len(), 1, "{all:?}");
        let (folder, entry) = all.remove(0);
        let is_final = entry.state.is_final();
        assert_eq!(folder == Folder::Sent, is_final, "{entry:?}");
        entry
    }

    #[track_caller]
    fn is(&self, id: &str, state: State, code: Option<Code>) {
        let entry = self.entry(id);
        assert_eq!((entry.state, entry.code), (state, code));
    }

    /// The notices to `queue-admin`, oldest first.
    fn notices(&self) -> Vec<message::Message> {
        let inbox = self.root.inbox("queue-admin");
        let read = |stem: String| {
            let bytes = fs::read(message_file(&inbox, &stem)).unwrap();
            serde_json::from_slice::<message::Message>(&bytes).unwrap()
        };
        let all = fsutil::json_stems(&inbox, |_| true).into_iter().map(read);
        let mut all: Vec<_> = all.filter(|m| m.from == "cq-bridge").collect();
        all.sort_by(|a, b| a.created.cmp(&b.created));
        all
    }

    /// The events in the log, without their times.
    fn log(&self) -> Vec<String> {
        let text = fs::read_to_string(self.bridge.log()).unwrap_or_default();
        let event = |line: &str| line.split_once(' ').unwrap().1.to_owned();
        text.lines().map(event).collect()
    }
}

fn sender(setup: &Setup, root: &Root) -> (Arc<Receiver>, Sender) {
    let log = LogFile::of(&setup.bridge());
    let receiver = Arc::new(Receiver::new(&setup.settings(), root, log.clone()));
    (receiver.clone(), Sender::new(receiver, root, log))
}

/// The Mac of the example, with the real receiver.
struct Mac {
    setup: Setup,
    root: Root,
    receiver: Receiver,
}

impl Mac {
    fn new() -> Self {
        Self::with(|text| text)
    }

    fn with(change: impl FnOnce(String) -> String) -> Self {
        let setup = Setup::new();
        let path = setup.root().display().to_string().replace('\\', "/");
        let types = ON_MAC.replace("\"result\"", "\"info\", \"result\"");
        let text = change(edit(&example("mac", &path), ON_MAC, &types));
        setup.write_edited(&text);
        setup.write_accepted_raw(&as_accepted(&text));
        setup.bridge().make_durable(&Folder::ALL).unwrap();
        let root = Root::at(setup.root());
        let log = LogFile::of(&setup.bridge());
        Self {
            receiver: Receiver::new(&setup.settings(), &root, log),
            root,
            setup,
        }
    }

    #[track_caller]
    fn take(&self, frame: &Frame, now: Timestamp) -> Receipt {
        let caller = Caller {
            computer: value("pc"),
            fingerprint: Fingerprint::parse(FP2).unwrap(),
            address: "192.168.1.10:50000".parse().unwrap(),
        };
        let request = Request {
            caller: &caller,
            frame,
            bytes: 500,
            check_live: &|| Ok(()),
        };
        let receipt = self.receiver.take(&request, &|| now, &mut Vec::new());
        receipt.unwrap()
    }

    /// The transfers in the inbox of `admin`, in the order of their subjects.
    fn has(&self) -> Vec<cq::bridge::incoming::Received> {
        let inbox = self.root.inbox("admin");
        let read = |stem: String| {
            let bytes = fs::read(message_file(&inbox, &stem)).unwrap();
            serde_json::from_slice::<cq::bridge::incoming::Received>(&bytes).unwrap()
        };
        let stems = fsutil::json_stems(&inbox, |_| true);
        let mut all: Vec<_> = stems.into_iter().map(read).collect();
        all.sort_by(|a, b| a.message.subject.cmp(&b.message.subject));
        all
    }

    fn subjects(&self) -> Vec<String> {
        let all = self.has().into_iter();
        all.map(|received| received.message.subject).collect()
    }
}

fn id_of(frame: &Frame) -> &TransferId {
    transfer_id(frame).unwrap()
}

/// For a loop whose end is what the test is about.
fn rounds() -> impl FnMut() {
    let mut count = 0;
    move || {
        count += 1;
        assert!(count <= 100, "it does not end");
    }
}

/// The ID of the entry that `entry(n)` gives.
fn id(n: u32) -> String {
    format!("{n:032x}")
}

/// A new task like `TASK_OUT`, queued `n` seconds after that.
fn entry(n: u32) -> Entry {
    let mut entry = task_out();
    entry.transfer_id = value(&id(n));
    entry.queued_at = in_seconds(entry.queued_at.get(), n.into());
    entry.expires_at = in_seconds(entry.expires_at.get(), n.into());
    change(&mut entry, |m| {
        m.id = format!("20261231T101500Z-queue-admin-{n:04x}");
        m.subject = format!("Task {n}");
    });
    entry
}

fn change(entry: &mut Entry, change: impl FnOnce(&mut message::Message)) {
    let Content::Message { message, .. } = &mut entry.content else {
        panic!("not a message");
    };
    change(message);
}

fn info(n: u32) -> Entry {
    let mut entry = entry(n);
    change(&mut entry, |m| m.kind = MsgType::Info);
    entry
}

/// For the session on the other computer.
fn to_nas(pc: &Pc, n: u32) -> Entry {
    let mut entry = entry(n);
    change(&mut entry, |m| m.to = "nas-admin".to_owned());
    let rules = pc.setup.read_accepted();
    Entry {
        computer: value("nas"),
        registration: rules.sessions["nas-admin"].registration.clone().unwrap(),
        ..entry
    }
}

/// Not one that says what was stored: it would have another digest.
fn a_receipt(id: &str, outcome: Outcome, code: Option<Code>) -> Receipt {
    Receipt {
        transfer_id: value(id),
        ..receipt_for(&task_out(), outcome, code)
    }
}

/// The request whose answer the event of a row is. Slice 13 sends the
/// commands, so `next` does not give those.
fn request(pc: &Pc, entry: &Entry, outcome: Outcome) -> Frame {
    let message = message(entry, &pc.setup.read_accepted()).map(|m| m.unwrap());
    let asked = Asked {
        transfer_id: entry.transfer_id.clone(),
        original: original(entry),
        digest: message.as_ref().map(|m| m.digest()),
    };
    let mut talks = locked(&pc.sender.talks);
    talks.entry(entry.computer.clone()).or_default().asked = Some(asked);
    match message {
        // `later` never answers a query: it is late for an attempt.
        Some(message) if entry.state != State::Unclear || outcome == Outcome::Later => {
            Frame::Message(message)
        }
        _ => Frame::Query(Query {
            transfer_id: entry.transfer_id.clone(),
            kind: original(entry).kind(),
            queued_at: entry.queued_at,
        }),
    }
}

/// Every try of the next rename to `path` fails.
fn fail_renames(disk: &Disk, path: &Path) {
    for _ in 0..=fsutil::RETRIES {
        disk.at(Step::Rename, path, || {
            Err(io::Error::other("the disk fails"))
        });
    }
}

/// Entry 1 of the Mac gets its notice, but cannot say so.
fn fail_the_note(disk: &Disk, pc: &Pc, folder: Folder) {
    let path = pc.bridge.transfer(folder, &value("mac"), &value(&id(1)));
    // The first write makes the state durable, before the notice.
    disk.at(Step::Rename, &path, || Ok(()));
    fail_renames(disk, &path);
}

/// Section 7.2. What `cq` does is tested there.
#[test]
fn every_row_of_the_table_of_states_holds() {
    let mut count = 0;
    for row in state_rows() {
        let name = row.name;
        let Some(before) = row.before else { continue };
        let mut pc = Pc::new();
        pc.now = row.now.get();
        let folder = if before.state.is_final() {
            Folder::Sent
        } else {
            Folder::Outbox
        };
        pc.put_in(folder, &before);
        match &row.event {
            Event::Created | Event::Settled(_) => continue,
            Event::ResultArrived => {
                assert_eq!(results::arrive(&pc, TASK_OUT), Outcome::Stored, "{name}");
            }
            Event::Sending => assert!(matches!(pc.next(), Some(Frame::Message(_))), "{name}"),
            Event::TimePassed | Event::NoAnswer => {}
            Event::RuleRemoved => pc.forbid(),
            Event::RegistrationRemoved => {
                let text = fs::read_to_string(pc.setup.accepted_path()).unwrap();
                let other = MAC_ADMIN.replace("1d7c90ab", "1d7c90ac");
                pc.setup.write_accepted_raw(&edit(&text, MAC_ADMIN, &other));
            }
            Event::Answer(receipt) => {
                let request = request(&pc, &before, receipt.outcome);
                let lines = pc.answer(&request, receipt);
                let is_late = lines.iter().any(|l| l.starts_with("out receipt late"));
                assert_eq!(is_late, before.state.is_final(), "{name}");
            }
        }
        count += 1;
        pc.look();
        let id = before.transfer_id.as_str();
        let after = pc.entry(id);
        assert_eq!((after.state, after.code), (row.state, row.code), "{name}");
        assert_eq!(after.finished_at.is_some(), after.state.is_final());
        let is_due = notice::is_due_for(row.state) && !before.noticed;
        assert_eq!(pc.notices().len(), usize::from(is_due), "{name}");
        // Nothing more happens by itself.
        pc.look();
        assert_eq!(pc.entry(id), after, "{name}");
        assert_eq!(pc.notices().len(), usize::from(is_due), "{name}");
    }
    assert!(count >= 25, "{count}");
}

/// Section 6.5: each answer that fits a task, to an attempt and to a query.
#[test]
fn every_outcome_and_code_does_what_the_spec_says() {
    use Outcome::*;
    let codes = [
        Code::NoRule,
        Code::BadValue,
        Code::Time,
        Code::NotStored,
        Code::IdReused,
        Code::Pruned,
        Code::Crash,
        Code::Paused,
        Code::Limit,
        Code::StorageFull,
    ];
    let with_code = codes.map(|c| (c.outcome().unwrap(), Some(c)));
    let for_results = [
        Code::NoTask,
        Code::TaskExpired,
        Code::SecondResult,
        Code::ResultUnclear,
    ];
    let without = [(Stored, None), (Unknown, None)];
    let all = with_code.into_iter().chain(without);
    let all: Vec<_> = all
        .chain(for_results.map(|c| (Held, Some(c))))
        .flat_map(|answer| [(task_out(), answer), (result_out(), answer)])
        .collect();
    for state in [State::Waiting, State::Unclear] {
        for (original, (outcome, code)) in &all {
            let (id, outcome, code) = (original.transfer_id.as_str(), *outcome, *code);
            receipt::check_code(outcome, code).unwrap();
            let pc = Pc::new();
            pc.put(&in_state(original.clone(), state));
            let request = pc.next().unwrap();
            let receipt = receipt_for(original, outcome, code);
            let (mac, mut lines) = (value("mac"), Vec::new());
            let sender = &pc.sender;
            let result = sender.take_answer(&mac, &request, &receipt, &|| pc.now, &mut lines);
            let is_query = state == State::Unclear;
            let expected = match outcome {
                Stored => State::Stored,
                Refused => State::Refused,
                Unclear => State::Unclear,
                Later => State::Waiting,
                Held => State::Held,
                _ => State::Expired,
            };
            let fits = match outcome {
                Later => !is_query,
                Unknown => is_query,
                Held => is_result(original),
                Refused => !is_query || matches!(code, Some(Code::NoRule | Code::NotStored)),
                _ => true,
            };
            let what = format!("{id} {state:?} {outcome:?} {code:?}");
            if fits {
                result.unwrap();
                pc.is(id, expected, code);
                assert_eq!(pc.entry(id).receipt, Some(receipt), "{what}");
            } else {
                assert!(matches!(result, Err(Stop::End(End::Broken(_)))), "{what}");
                let now = if is_query { state } else { State::Tried };
                pc.is(id, now, None);
            }
        }
    }
}
