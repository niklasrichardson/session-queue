//! What in `bridge/` needs a person, for `cq-bridge doctor`
//! (`docs/BRIDGE.md`, section 13). It only reads, like `cq remote list`, and
//! gives no subject and no text of a message.

use std::cell::Cell;
use std::thread::sleep;

use super::*;
use crate::bridge::incoming::{Prepared, Replay};

/// Everything of the queue in `bridge/` that is not as it should be, or that
/// somebody waits for.
#[derive(Debug, Default)]
pub struct Troubles {
    /// Every computer that something in `bridge/` names.
    pub computers: BTreeMap<ComputerName, Trouble>,
    /// Incoming transfers with an unknown outcome, of no known computer.
    pub strays: usize,
    /// Each sleep flag that a remote computer has set.
    pub stops: Vec<StopFlag>,
    /// Files and folders that cannot be used, with the reason.
    pub broken: Vec<(PathBuf, String)>,
}

/// Of one remote computer.
#[derive(Debug, Default)]
pub struct Trouble {
    /// Entries that are not finished.
    pub waiting: usize,
    /// When the oldest of them was queued.
    pub oldest: Option<Time>,
    /// The latest time of one that was queued more than a minute later than
    /// now, by the clock of this computer.
    pub ahead: Option<Time>,
    /// Entries of this computer with an unknown outcome.
    pub unclear_sent: usize,
    /// The same of transfers that came from there.
    pub unclear_received: usize,
    /// Results that were put in `held/`.
    pub held: usize,
}

/// A file in `stops/`.
#[derive(Debug, PartialEq, Eq)]
pub struct StopFlag {
    /// The local session that sleeps because of it.
    pub name: String,
    pub path: PathBuf,
    /// `None` when neither the file nor its folder says it.
    pub computer: Option<ComputerName>,
    /// `None` when the file cannot be read.
    pub since: Option<Time>,
}

/// A time that is this far ahead of the clock shows that it was set back.
/// Control commands that are asked for quickly have times of some seconds
/// ahead, because each is later than the one before.
const AHEAD: Duration = Duration::from_secs(60);

/// A file that another program has open for a moment is looked at again. All
/// wait together, so many that cannot be read take no longer than one.
pub fn troubles(root: &Root) -> Troubles {
    for _ in 0..fsutil::RETRIES {
        let look = Look::default();
        let found = look.troubles(root);
        if !look.has_failed.get() {
            return found;
        }
        sleep(fsutil::RETRY_DELAY);
    }
    Look::default().troubles(root)
}

/// One look, which reads every file once and with one try.
#[derive(Default)]
struct Look {
    /// A file could not be read.
    has_failed: Cell<bool>,
}

impl Look {
    fn troubles(&self, root: &Root) -> Troubles {
        let bridge = Bridge::of(root);
        let receipts = self.read_all(&bridge.folder(Folder::Receipts));
        let (holds, mut broken) = self.read_all::<Hold>(&bridge.folder(Folder::Holds));
        let holds = holds.into_iter().map(|(registration, hold)| Held {
            path: message_file(&bridge.folder(Folder::Holds), &registration),
            hold: Some(hold),
        });
        let view = View::with(root, receipts, holds.collect());
        broken.extend(view.broken_receipts.iter().cloned());
        // By folder, so that one of a computer that nothing names counts too.
        let outgoing = self.by_computer::<Entry>(&bridge, Folder::Outbox, &mut broken);
        let held = self.by_computer::<Received>(&bridge, Folder::Held, &mut broken);
        self.by_computer::<Entry>(&bridge, Folder::Sent, &mut broken);
        self.by_computer::<Prepared>(&bridge, Folder::Prepared, &mut broken);
        let replay = bridge.replay();
        if let Err(e @ (ReadError::Failed(_) | ReadError::Damaged(_))) =
            self.read::<Replay>(&replay)
        {
            broken.push(Broken {
                file: replay,
                problem: problem_of(&e),
            });
        }
        let of = |name: &ComputerName| {
            let entries = outgoing.get(name.as_str()).map_or(&[][..], |all| all);
            let held = held.get(name.as_str()).map_or(0, Vec::len);
            trouble(&view, name, entries, held)
        };
        let computers = view.computers().into_iter();
        let mut out = Troubles {
            computers: computers.map(|name| (name.clone(), of(&name))).collect(),
            strays: view.strays().count(),
            stops: self.stops(&view, &mut broken),
            broken: broken.into_iter().map(|b| (b.file, b.problem)).collect(),
        };
        out.broken.sort();
        out
    }

    fn stops(&self, view: &View, broken: &mut Vec<Broken>) -> Vec<StopFlag> {
        let mut out = Vec::new();
        for folder in subfolders(&view.bridge.folder(Folder::Stops), broken) {
            let (found, bad) = self.read_all::<Stop>(&folder);
            let registered = folder
                .file_name()
                .and_then(|stem| view.registered_name(&stem.to_string_lossy()));
            // An alias starts with its computer.
            let of =
                |stop: &Stop| ComputerName::try_from(stop.by.split('-').next()?.to_owned()).ok();
            out.extend(found.iter().map(|(name, stop)| StopFlag {
                name: name.clone(),
                path: message_file(&folder, name),
                computer: of(stop).or_else(|| registered.clone()),
                since: Some(stop.time),
            }));
            // The folder itself is no flag, when it cannot be listed.
            let files = bad.iter().filter(|b| b.file != folder);
            let unread = files.filter_map(|b| {
                let name = b.file.file_stem()?.to_str()?.to_owned();
                is_valid_name(&name).then(|| StopFlag {
                    name,
                    path: b.file.clone(),
                    computer: registered.clone(),
                    since: None,
                })
            });
            out.extend(unread);
            broken.extend(bad);
        }
        out
    }

    fn read<T: Record>(&self, path: &Path) -> Read<T> {
        let read = bridge::read_once(path);
        if matches!(read, Err(ReadError::Failed(_))) {
            self.has_failed.set(true);
        }
        read
    }

    fn read_all<T: Record>(&self, dir: &Path) -> Files<T> {
        read_all_with(dir, |path| self.read(path))
    }

    /// The records in each subfolder of `folder`, by the name of the subfolder.
    fn by_computer<T: Record>(
        &self,
        bridge: &Bridge,
        folder: Folder,
        broken: &mut Vec<Broken>,
    ) -> BTreeMap<String, Vec<T>> {
        let mut out = BTreeMap::new();
        for dir in subfolders(&bridge.folder(folder), broken) {
            let (found, bad) = self.read_all(&dir);
            broken.extend(bad);
            let name = dir.file_name().unwrap_or_default().to_string_lossy();
            let records = found.into_iter().map(|(_, record)| record).collect();
            out.insert(name.into_owned(), records);
        }
        out
    }
}

fn trouble(view: &View, name: &ComputerName, outgoing: &[Entry], held: usize) -> Trouble {
    let in_state = |states: &'static [State]| {
        let now = view.now;
        let is = move |e: &&Entry| states.contains(&shown_state(e, now));
        outgoing.iter().filter(is)
    };
    let times = || in_state(&[State::Waiting, State::Tried]).map(|e| e.queued_at);
    let is_ahead = |t: &Time| t.get() > view.now.get() + AHEAD;
    let unclear = view.unclear.iter();
    Trouble {
        waiting: times().count(),
        oldest: times().min(),
        ahead: times().max().filter(is_ahead),
        unclear_sent: in_state(&[State::Unclear]).count(),
        unclear_received: unclear
            .filter(|r| view.computer_of(r).as_ref() == Some(name))
            .count(),
        held,
    }
}

fn problem_of(e: &ReadError) -> String {
    let text = match e {
        ReadError::Missing => "is missing".to_owned(),
        ReadError::Failed(e) => e.to_string(),
        ReadError::Damaged(e) => e.clone(),
    };
    line_text(&text, PROBLEM_MAX)
}

/// The folders in `dir`, and a line in `broken` when it cannot be listed.
fn subfolders(dir: &Path, broken: &mut Vec<Broken>) -> Vec<PathBuf> {
    match fsutil::try_folders(dir) {
        Ok(names) => names.into_iter().map(|name| dir.join(name)).collect(),
        Err(e) => {
            broken.push(Broken {
                file: dir.to_owned(),
                problem: line_text(&e.to_string(), PROBLEM_MAX),
            });
            Vec::new()
        }
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::time::SystemTime;

    use super::*;
    use crate::bridge::fixtures::*;
    use crate::bridge::receipt::Code;
    use crate::remote::tests::{OLD, fx};

    /// `entry`, queued `ago` seconds before now.
    fn queued(entry: Entry, ago: i64) -> Entry {
        let now = timefmt::now();
        let by = now.as_second() - ago - entry.queued_at.get().as_second();
        let later = |t: Time| Time::from(t.get() + jiff::SignedDuration::from_secs(by));
        Entry {
            queued_at: later(entry.queued_at),
            expires_at: later(entry.expires_at),
            ..entry
        }
    }

    #[test]
    fn a_queue_without_a_bridge_has_no_trouble() {
        let dir = tempfile::tempdir().unwrap();
        let root = Root::at(dir.path().to_owned());
        root.init().unwrap();
        let t = troubles(&root);
        assert!(t.computers.is_empty() && t.stops.is_empty() && t.broken.is_empty());
        assert_eq!(t.strays, 0);
    }

    #[test]
    fn it_counts_what_waits_and_what_is_unclear() {
        let fx = fx();
        let old = queued(task_out(), 2 * 3600);
        fx.outbox(&old);
        let ahead = queued(control_out(), -300);
        fx.outbox(&ahead);
        fx.outbox(&in_state(result_out(), State::Unclear));
        fx.held();
        fx.receipt(&finished(
            task_in_prepared(),
            Outcome::Unclear,
            Some(Code::Crash),
        ));
        let t = troubles(&fx.root);
        assert_eq!(t.broken, []);
        let mac = &t.computers[&value::<ComputerName>("mac")];
        assert_eq!(mac.waiting, 2);
        assert_eq!(mac.oldest, Some(old.queued_at));
        assert_eq!(mac.ahead, Some(ahead.queued_at));
        assert_eq!(
            (mac.unclear_sent, mac.unclear_received, mac.held),
            (1, 1, 1)
        );
    }

    /// Each gets a later time than the one before.
    #[test]
    fn commands_in_the_same_second_are_no_clock_that_was_set_back() {
        let fx = fx();
        fx.outbox(&queued(control_out(), -5));
        let t = troubles(&fx.root);
        let mac = &t.computers[&value::<ComputerName>("mac")];
        assert_eq!((mac.waiting, mac.ahead), (1, None));
    }

    /// Nobody else can open the file.
    #[cfg(windows)]
    fn lock(path: &Path) -> fs::File {
        use std::os::windows::fs::OpenOptionsExt;
        let mut alone = fs::OpenOptions::new();
        alone.read(true).share_mode(0).open(path).unwrap()
    }

    /// Each with its own tries would take 30 seconds and more.
    #[cfg(windows)]
    #[test]
    fn many_files_that_cannot_be_read_take_no_longer_than_one() {
        let fx = fx();
        let dir = fx.bridge.folder(Folder::Outbox).join("mac");
        fs::create_dir_all(&dir).unwrap();
        let files: Vec<fs::File> = (0..30)
            .map(|n| {
                let path = message_file(&dir, &format!("{n}"));
                fs::write(&path, "{}").unwrap();
                lock(&path)
            })
            .collect();
        let start = std::time::Instant::now();
        assert_eq!(troubles(&fx.root).broken.len(), 30);
        let took = start.elapsed();
        assert!(took < Duration::from_secs(15), "{took:?}");
        drop(files);
    }

    #[cfg(windows)]
    #[test]
    fn a_file_that_is_in_use_for_a_moment_is_not_broken() {
        let fx = fx();
        fx.outbox(&queued(task_out(), 60));
        let file = fx
            .bridge
            .transfer(Folder::Outbox, &value("mac"), &value(TASK_OUT));
        let in_use = lock(&file);
        let root = fx.root.clone();
        let look = std::thread::spawn(move || troubles(&root));
        sleep(Duration::from_millis(100));
        drop(in_use);
        let t = look.join().unwrap();
        assert_eq!(t.broken, []);
        assert_eq!(t.computers[&value::<ComputerName>("mac")].waiting, 1);
    }

    #[test]
    fn a_stop_flag_of_a_computer_that_is_gone_has_its_name() {
        let fx = fx();
        let registration: Registration = value(OLD);
        let dir = fx.bridge.folder(Folder::Stops).join(registration.as_str());
        fs::create_dir_all(&dir).unwrap();
        let stop = Stop {
            by: "gone-admin".to_owned(),
            time: value(QUEUED),
            transfer_id: value(CONTROL_IN),
            reason: "asked by gone".to_owned(),
        };
        let path = message_file(&dir, "worker-a");
        fx.bridge.write(&path, &stop).unwrap();
        fs::write(message_file(&dir, "worker-b"), "{").unwrap();
        let t = troubles(&fx.root);
        let gone = StopFlag {
            name: "worker-a".to_owned(),
            path,
            computer: Some(value("gone")),
            since: Some(value(QUEUED)),
        };
        assert_eq!(t.stops[0], gone);
        // Nobody can tell whose this one is, and it counts.
        assert_eq!(t.stops[1].name, "worker-b");
        assert_eq!((&t.stops[1].computer, t.stops[1].since), (&None, None));
        assert_eq!(t.broken.len(), 1);
    }

    /// One file in each folder, also below the name of a computer that
    /// nothing else names, and nothing of their content is given back.
    #[test]
    fn every_file_that_cannot_be_used_is_there() {
        let fx = fx();
        let mut all = vec![fx.bridge.replay(), fx.bridge.receipt(&value(TASK_IN))];
        all.push(fx.bridge.hold(&value(MAC)));
        for folder in [Folder::Outbox, Folder::Sent, Folder::Held, Folder::Prepared] {
            let gone = value::<ComputerName>("gone");
            all.push(fx.bridge.transfer(folder, &gone, &value(TASK_OUT)));
        }
        for path in &all {
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, "{\"subject\": \"secret words\"}").unwrap();
        }
        let t = troubles(&fx.root);
        all.sort();
        let found: Vec<PathBuf> = t.broken.iter().map(|(path, _)| path.clone()).collect();
        assert_eq!(found, all);
        assert!(!format!("{t:?}").contains("secret words"));
    }

    #[test]
    fn a_look_changes_nothing() {
        let fx = fx();
        fx.held();
        fx.outbox(&queued(task_out(), 2 * 24 * 3600));
        let all = || -> Vec<(PathBuf, SystemTime)> {
            let mut open = vec![fx.root.path().to_owned()];
            let mut out = Vec::new();
            while let Some(path) = open.pop() {
                let meta = fs::metadata(&path).unwrap();
                if meta.is_dir() {
                    open.extend(fs::read_dir(&path).unwrap().map(|e| e.unwrap().path()));
                }
                out.push((path, meta.modified().unwrap()));
            }
            out.sort();
            out
        };
        let before = all();
        // An entry whose time is over, which a command would write as that.
        assert_eq!(
            troubles(&fx.root).computers[&value::<ComputerName>("mac")].waiting,
            0
        );
        assert_eq!(all(), before);
    }

    #[test]
    fn a_transfer_with_a_known_outcome_is_no_trouble() {
        let fx = fx();
        fx.receipt(&finished(
            task_in_prepared(),
            Outcome::Refused,
            Some(Code::NoRule),
        ));
        let t = troubles(&fx.root);
        assert_eq!(t.broken, []);
        let mac = &t.computers[&value::<ComputerName>("mac")];
        assert_eq!((mac.unclear_received, mac.held), (0, 0));
    }
}
