//! Removing old receipt records (`docs/BRIDGE.md`, section 8.4), once a day
//! in a thread of its own. `replay.json` keeps the time up to which a transfer
//! may have had one.

use std::fs;
use std::io::ErrorKind;
use std::path::Path;
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use cq::bridge::incoming::{Finished, Replay};
use cq::bridge::receipt::Outcome;
use cq::bridge::values::{Time, TransferId};
use cq::bridge::{self, Bridge, Folder, ReadError};
use cq::error::{CqError, Result};
use cq::root::Root;
use cq::timefmt::Timestamp;
use cq::{fsutil, timefmt};

use crate::folders::rules_lock;
use crate::log::LogFile;

const EVERY: Duration = Duration::from_secs(24 * 60 * 60);
/// A record is kept for 30 days, in seconds.
const KEEP: i64 = 30 * 24 * 60 * 60;
/// How many are removed before the rules lock is free again.
const IN_A_ROW: usize = 500;
/// How long it is free then. On some systems a thread that takes a lock again
/// at once gets it before those that wait.
const PAUSE: Duration = Duration::from_millis(100);

/// Ends the thread when it is dropped, after the records that are being
/// removed.
pub struct Pruner {
    stop: Option<Sender<()>>,
    thread: Option<JoinHandle<()>>,
}

impl Pruner {
    pub fn start(settings: &Path, root: &Root, log: LogFile) -> Result<Self> {
        let (stop, stopped) = mpsc::channel();
        let settings = settings.to_owned();
        let bridge = Bridge::of(root);
        let work = move || {
            let is_stopping = |time| stopped.recv_timeout(time) != Err(RecvTimeoutError::Timeout);
            loop {
                match prune(&settings, &bridge, timefmt::now(), &is_stopping) {
                    Ok(0) => {}
                    Ok(count) => log.line(&format!("receipts pruned count={count}")),
                    Err(e) => log.problem("receipts not pruned", &e.message),
                }
                if is_stopping(EVERY) {
                    break;
                }
            }
        };
        let thread = thread::Builder::new().name("prune".to_owned()).spawn(work);
        Ok(Self {
            stop: Some(stop),
            thread: Some(thread.map_err(|e| CqError::io("start a thread", e))?),
        })
    }
}

impl Drop for Pruner {
    fn drop(&mut self) {
        drop(self.stop.take());
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// Remove the records that are old at `now`, and give their number.
/// `is_stopping` waits that long for a stop.
fn prune(
    settings: &Path,
    bridge: &Bridge,
    now: Timestamp,
    is_stopping: &dyn Fn(Duration) -> bool,
) -> Result<usize> {
    let replay = bridge.replay();
    bridge.check_not_redirected([
        bridge.folder(Folder::Receipts),
        bridge.folder(Folder::Tmp),
        replay.clone(),
    ])?;
    let mut count = 0;
    let mut problem = None;
    let old = old(bridge, now, is_stopping)?;
    for (n, records) in old.chunks(IN_A_ROW).enumerate() {
        if is_stopping(if n == 0 { Duration::ZERO } else { PAUSE }) {
            break;
        }
        let _lock = rules_lock(settings)?;
        let (latest, _) = records.last().expect("a part is not empty");
        let time = match bridge::read::<Replay>(&replay) {
            Ok(replay) => replay.time.max(*latest),
            Err(ReadError::Missing) => *latest,
            Err(ReadError::Failed(e)) => {
                return Err(CqError::io(format!("read {}", replay.display()), e));
            }
            Err(ReadError::Damaged(_)) => {
                let path = replay.display();
                return Err(CqError::error(format!("{path} is damaged")));
            }
        };
        // Also when it is not later: the last write may not be on the disk.
        bridge
            .write(&replay, &Replay { time })
            .map_err(|e| CqError::io(format!("write {}", replay.display()), e))?;
        fsutil::step_done("prune.time");
        for (_, id) in records {
            let path = bridge.receipt(id);
            match fs::remove_file(&path) {
                Ok(()) => count += 1,
                Err(e) if e.kind() == ErrorKind::NotFound => {}
                // The others can go.
                Err(e) => problem = Some(CqError::io(format!("remove {}", path.display()), e)),
            }
            fsutil::step_done("prune.removed");
        }
    }
    problem.map_or(Ok(count), Err)
}

/// The records that are old at `now`, by the time when they were queued. This
/// needs no lock, because a record that is not `unclear` never gets other
/// content. One that cannot be read stays. A stop ends it early.
fn old(
    bridge: &Bridge,
    now: Timestamp,
    is_stopping: &dyn Fn(Duration) -> bool,
) -> Result<Vec<(Time, TransferId)>> {
    let dir = bridge.folder(Folder::Receipts);
    let stems = fsutil::try_json_stems(&dir, |_| true)
        .map_err(|e| CqError::io(format!("list {}", dir.display()), e))?;
    let ids = stems.into_iter().flat_map(TransferId::try_from);
    let mut old: Vec<_> = ids
        .take_while(|_| !is_stopping(Duration::ZERO))
        .filter_map(|id| {
            let record = bridge::read::<Finished>(&bridge.receipt(&id)).ok()?;
            let age = now.as_second() - record.stored_at.get().as_second();
            let is_old = age > KEEP && record.outcome != Outcome::Unclear;
            is_old.then_some((record.transfer.queued_at, id))
        })
        .collect();
    old.sort();
    Ok(old)
}

#[cfg(test)]
mod tests;
