//! The receiver without a network: the requests come from `mac` and `nas` of
//! the rules, and the clock is that of the example files.

mod power;
mod recovering;
mod steps;

use std::collections::BTreeSet;
use std::fs;
use std::net::SocketAddr;

use cq::bridge::fixtures::{
    MAC, MAC_ADMIN, MAC_BUILDER, QUEUED, SOON, TASK_IN, TASK_IN_DIGEST, TASK_IN_ID, task_in, value,
};
use cq::bridge::incoming::Origin;

use super::*;
use crate::fixtures::{Setup, as_accepted, edit};
use crate::values::Fingerprint;
use crate::wire::Query;

const FP2: &str =
    "SHA256:0333-A932-52A5-DAC8-20A4-B8F3-D13B-E337-E9DE-4891-636F-E00C-570F-2316-CFE9-AA34";
/// Another transfer.
const OTHER: &str = "0d0d0d0d0d0d0d0d0d0d0d0d0d0d0d0d";
const ALLOWED: &str = "from = \"mac-admin\"\nto = \"queue-admin\"\ntypes = [\"task\", \"result\"]";
/// The size of a message frame, when a test does not ask about it.
const BYTES: usize = 500;

/// The PC, with its receiver. Nothing else runs here.
struct Pc {
    setup: Setup,
    root: Root,
    bridge: Bridge,
    receiver: Receiver,
    now: Timestamp,
    /// For the log.
    lines: Vec<String>,
}

impl Pc {
    fn new() -> Self {
        let setup = Setup::new();
        let text = rules(&setup);
        setup.write_edited(&text);
        accept(&setup, &text);
        let root = Root::at(setup.root());
        let bridge = setup.bridge();
        let used = [
            Folder::Locks,
            Folder::Staging,
            Folder::Prepared,
            Folder::Receipts,
            Folder::Limits,
        ];
        bridge.make_durable(&used).unwrap();
        Self {
            receiver: receiver(&setup, &root),
            root,
            bridge,
            setup,
            now: value::<Time>(SOON).get(),
            lines: Vec::new(),
        }
    }

    /// A new bridge, which knows nothing of what the last one had in memory.
    fn restart(&mut self) {
        self.receiver = receiver(&self.setup, &self.root);
    }

    /// Change the rules, and accept that.
    fn accept(&self, old: &str, new: &str) {
        let text = edit(&rules(&self.setup), old, new);
        self.setup.write_edited(&text);
        accept(&self.setup, &text);
    }

    fn try_ask(&mut self, computer: &str, frame: &Frame, bytes: usize) -> Result<Receipt, Stop> {
        let caller = self.caller(computer);
        let request = Request {
            caller: &caller,
            frame,
            bytes,
            check_live: &|| Ok(()),
        };
        let now = self.now;
        self.receiver.take(&request, &|| now, &mut self.lines)
    }

    /// The answer, which must be one that the bridge can send.
    #[track_caller]
    fn ask(&mut self, frame: &Frame) -> Receipt {
        let receipt = self.try_ask("mac", frame, BYTES).unwrap();
        receipt.check().unwrap();
        receipt
    }

    /// The same when there must be no answer, because something failed here.
    #[track_caller]
    fn fail(&mut self, frame: &Frame) -> String {
        match self.try_ask("mac", frame, BYTES) {
            Err(Stop::Failed(why)) => why,
            other => panic!("{other:?}"),
        }
    }

    /// How a connection logs in as `computer`.
    fn caller(&self, computer: &str) -> Caller {
        let (fingerprint, address) = match computer {
            "nas" => (FP2, "192.168.1.30:50000"),
            _ => (MAC_KEY, "192.168.1.20:50000"),
        };
        Caller {
            computer: value(computer),
            fingerprint: Fingerprint::parse(fingerprint).unwrap(),
            address: address.parse::<SocketAddr>().unwrap(),
        }
    }

    /// The file of a transfer of `mac`.
    fn file_of(&self, folder: Folder, id: &str) -> PathBuf {
        self.bridge.transfer(folder, &value("mac"), &value(id))
    }

    fn recover(&mut self) -> Result<(), Stop> {
        let (_rules_lock, rules) = self.receiver.rules()?;
        let mac = value("mac");
        let _lock = locks::computer(&self.bridge, &mac)?;
        Step::new(&self.receiver, &mac, &rules, self.now, &mut self.lines)?.recover()
    }

    /// The messages from other computers in the queue of `queue-admin`, in
    /// every folder, with their paths.
    fn messages(&self) -> Vec<(PathBuf, Received)> {
        let name = "queue-admin";
        let root = &self.root;
        let dirs = [
            root.inbox(name),
            root.processing(name),
            root.done(name),
            root.rejected(name),
            root.dlq(name),
        ];
        let mut all = Vec::new();
        for dir in dirs {
            for stem in fsutil::json_stems(&dir, |_| true) {
                let path = message_file(&dir, &stem);
                let bytes = fs::read(&path).unwrap();
                if matches!(Origin::of(&bytes), Origin::Remote(_)) {
                    all.push((path, serde_json::from_slice(&bytes).unwrap()));
                }
            }
        }
        all
    }

    #[track_caller]
    fn only_message(&self) -> (PathBuf, Received) {
        let mut all = self.messages();
        assert_eq!(all.len(), 1, "{all:?}");
        all.remove(0)
    }

    fn record(&self, id: &str) -> Option<Finished> {
        bridge::read(&self.bridge.receipt(&value(id))).ok()
    }

    /// The transfers of `mac` in `staging/` and `prepared/`.
    fn open(&self) -> BTreeSet<String> {
        let folders = [Folder::Staging, Folder::Prepared];
        let dirs = folders.map(|f| self.bridge.folder(f).join("mac"));
        let stems = dirs.iter().flat_map(|d| fsutil::json_stems(d, |_| true));
        stems.collect()
    }

    /// No sign of a transfer, but for the count.
    #[track_caller]
    fn has_nothing(&self) {
        assert!(self.messages().is_empty() && self.open().is_empty());
        let receipts = self.bridge.folder(Folder::Receipts);
        assert_eq!(fsutil::json_stems(&receipts, |_| true).len(), 0);
    }

    /// The sender tries `TASK_IN` again, and then it is in the queue once.
    #[track_caller]
    fn has_it_once_after_a_retry(&mut self) {
        let receipt = self.ask(&task());
        assert_eq!((receipt.outcome, receipt.code), (Outcome::Stored, None));
        self.has_it_once();
    }

    /// The transfer `TASK_IN` is in the queue once, and its record and every
    /// later answer say so.
    #[track_caller]
    fn has_it_once(&mut self) {
        let (path, message) = self.only_message();
        assert_eq!(message.remote.transfer_id.as_str(), TASK_IN);
        assert_eq!(path.file_stem().unwrap(), &*message.message.id);
        let record = self.record(TASK_IN).expect("a record");
        assert_eq!((record.outcome, record.code), (Outcome::Stored, None));
        assert!(self.open().is_empty(), "{:?}", self.open());
        let answer = self.ask(&task());
        assert_eq!(answer, stored(&message.message.id, &answer));
        assert_eq!(self.messages().len(), 1);
    }
}

/// That of the example in the spec.
const MAC_KEY: &str =
    "SHA256:6342-E78E-BCBC-30A5-F9F7-AB86-91BE-C794-3069-4973-7177-B54F-BF93-27D0-0349-DE2F";

fn receiver(setup: &Setup, root: &Root) -> Receiver {
    Receiver::new(&setup.settings(), root, LogFile::of(&setup.bridge()))
}

/// The example for the PC, with a second computer that has an `admin` too.
fn rules(setup: &Setup) -> String {
    let nas = format!(
        "[computers.nas]\naddresses = [\"192.168.1.30\"]\nfingerprints = [\"{FP2}\"]\n\n\
         [sessions.nas-admin]\ncomputer = \"nas\"\nremote_name = \"admin\"\n\n\
         [[allow]]\nfrom = \"nas-admin\"\nto = \"queue-admin\"\ntypes = [\"task\"]\n\n\
         [scopes]\n"
    );
    edit(&setup.pc(), "[scopes]\n", &nas)
}

/// `text` as the accepted copy, with the registrations of the example files
/// for the computer with the key of the Mac.
fn accept(setup: &Setup, text: &str) {
    let mut out = String::new();
    let mut registration = None;
    for line in as_accepted(text).lines() {
        let line = match registration.take() {
            Some(registration) => format!("registration = \"{registration}\""),
            None => line.to_owned(),
        };
        registration = match &*line {
            "[computers.mac]" | "[computers.laptop]" => Some(MAC),
            "[sessions.mac-admin]" | "[sessions.laptop-admin]" => Some(MAC_ADMIN),
            "[sessions.mac-builder]" | "[sessions.laptop-builder]" => Some(MAC_BUILDER),
            _ => None,
        };
        out.push_str(&line);
        out.push('\n');
    }
    setup.write_accepted_raw(&out);
}

/// What `admin` on the Mac has sent: that of the example files, as it was
/// there, after `change`.
fn message(id: &str, change: impl FnOnce(&mut cq::message::Message)) -> Message {
    let received = task_in();
    let mut message = received.message;
    message.id = received.remote.original_id;
    message.from = received.remote.from;
    message.created = QUEUED.to_owned();
    change(&mut message);
    let to = message.to.clone();
    let reply_to = message.reply_to.take().map(|_| value(OTHER));
    Message::new(value(id), &message, &to, reply_to, value(QUEUED)).unwrap()
}

/// `TASK_IN`.
fn task() -> Frame {
    Frame::Message(message(TASK_IN, |_| {}))
}

/// Another transfer with the same message.
fn task_with(id: &str) -> Frame {
    Frame::Message(message(id, |_| {}))
}

fn query(id: &str, kind: QueryKind) -> Frame {
    Frame::Query(Query {
        transfer_id: value(id),
        kind,
        queued_at: value(QUEUED),
    })
}

/// The receipt for `TASK_IN` as `local_id`, with the time of `like`.
fn stored(local_id: &str, like: &Receipt) -> Receipt {
    Receipt {
        digest: Some(value(TASK_IN_DIGEST)),
        local_id: Some(local_id.to_owned()),
        stored_at: like.stored_at,
        ..super::receipt(&value(TASK_IN), Outcome::Stored, None)
    }
}

#[track_caller]
fn assert_is(receipt: &Receipt, outcome: Outcome, code: Code) {
    assert_eq!((receipt.outcome, receipt.code), (outcome, Some(code)));
}

/// The example files have the digest that the two sides agree on.
#[test]
fn the_task_here_is_that_of_the_example_files() {
    let Frame::Message(message) = task() else {
        unreachable!()
    };
    assert_eq!(message.digest(), value(TASK_IN_DIGEST));
    assert!(TASK_IN_ID.contains("mac-admin"));
}
