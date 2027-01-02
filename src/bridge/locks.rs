//! The locks around the files in `bridge/`, always taken in this order:
//!
//! 1. The rules lock in the settings folder. Only `cq-bridge` uses it.
//! 2. The claim lock of a local session, when `cq done` or `cq send --type
//!    result` needs it.
//! 3. The computer lock, for every lookup and change in the files of one
//!    remote computer, by both programs, with the exceptions below.
//! 4. The hold lock, for replacing or removing a file in `holds/`, next to the
//!    computer lock. `cq remote lift` can remove a hold of another computer
//!    than the one that it locks, when nobody can read whose it is.
//! 5. The lock of the alias list. It also covers the first folder of a new
//!    local name (`names::make_local`).
//!
//! These need no computer lock:
//!
//! - `cq wake`, which only removes a stop flag.
//! - Reading `receipts/` to see whose record it is. A record is replaced in
//!   one step, and its registration never changes.
//! - Reading `prepared/` of other computers in the lookup of a transfer. Only
//!   the bridge writes there, always under the rules lock too, and the lookup
//!   holds that lock.
//! - `cq remote list` and `show`, and every check for a hold or a stop flag.
//!   They only say what is there at this moment.
//! - Pruning `receipts/`, with `replay.json`, which uses the rules lock.
//!
//! Two programs that take them in another order can wait for each other for
//! ever. That would show only now and then, so each lock remembers its place:
//! taking one that does not come after all that this thread holds fails at
//! once, also when nobody else holds it. That includes a second lock of the
//! same kind. No lock may be held while waiting for the network or the owner.

use std::cell::RefCell;
use std::fs::{File, TryLockError};
use std::io;
use std::marker::PhantomData;
use std::path::Path;
use std::time::{Duration, Instant};

use super::Bridge;
use super::values::ComputerName;
use crate::error::{CqError, Result};
use crate::fsutil;
use crate::names::check_name;
use crate::root::Root;

/// Between two tries of a lock that is waited for with a time limit.
const LOOK: Duration = Duration::from_millis(10);

/// The place in the order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Kind {
    Rules,
    Claim,
    Computer,
    Holds,
    Aliases,
}

thread_local! {
    /// What this thread holds, in the order it was taken.
    static HELD: RefCell<Vec<Kind>> = const { RefCell::new(Vec::new()) };
}

/// A held lock, until it is dropped.
#[derive(Debug)]
#[must_use = "the lock is released when this is dropped"]
pub struct Lock {
    kind: Kind,
    _file: File,
    /// Stays on its thread, because `HELD` is per thread.
    _thread: PhantomData<*const ()>,
}

impl Drop for Lock {
    fn drop(&mut self) {
        // The latest is not always the first to go. No kind is in twice.
        HELD.with_borrow_mut(|held| held.retain(|k| *k != self.kind));
    }
}

/// The rules lock, `state/bridge/rules.lock` in the settings folder.
pub fn rules(path: &Path) -> Result<Lock> {
    take(Kind::Rules, path)
}

/// The claim lock of the local session `name`, the one of `cq claim`.
pub fn claim(root: &Root, name: &str) -> Result<Lock> {
    check_name("session name", name)?;
    take(Kind::Claim, &root.claim_lock(name))
}

/// The lock for the outbox, sent, staging, prepared, receipt, held, hold and
/// stop files of `computer`, but for the exceptions above. `locks/` must
/// exist.
pub fn computer(bridge: &Bridge, computer: &ComputerName) -> Result<Lock> {
    take(Kind::Computer, &bridge.computer_lock(computer))
}

/// The same, or `None` when others have it until then.
pub fn computer_until(
    bridge: &Bridge,
    computer: &ComputerName,
    until: Instant,
) -> Result<Option<Lock>> {
    let path = bridge.computer_lock(computer);
    let try_it = |file: &File| loop {
        match file.try_lock() {
            Ok(()) => return Ok(true),
            Err(TryLockError::Error(e)) => return Err(e),
            Err(TryLockError::WouldBlock) if Instant::now() >= until => return Ok(false),
            Err(TryLockError::WouldBlock) => std::thread::sleep(LOOK),
        }
    };
    take_with(Kind::Computer, &path, try_it)
}

/// The lock for replacing or removing any file in `holds/`, from the last look
/// at it on. `bridge/` must exist.
pub fn holds(bridge: &Bridge) -> Result<Lock> {
    take(Kind::Holds, &bridge.holds_lock())
}

/// The lock for replacing the alias list, from reading the old one on.
pub fn aliases(bridge: &Bridge) -> Result<Lock> {
    take(Kind::Aliases, &bridge.remotes_lock())
}

fn take(kind: Kind, path: &Path) -> Result<Lock> {
    let lock = take_with(kind, path, |file| file.lock().map(|()| true))?;
    Ok(lock.expect("it waits until it has the lock"))
}

/// `wait` says whether it got the lock on the file.
fn take_with(
    kind: Kind,
    path: &Path,
    wait: impl FnOnce(&File) -> io::Result<bool>,
) -> Result<Option<Lock>> {
    if let Some(held) = HELD.with_borrow(|held| held.iter().copied().find(|h| *h >= kind)) {
        return Err(CqError::error(format!(
            "bug: the {kind:?} lock was asked for while the {held:?} lock is held"
        )));
    }
    let file = open(path)?;
    if !wait(&file).map_err(|e| CqError::io(format!("lock {}", path.display()), e))? {
        return Ok(None);
    }
    HELD.with_borrow_mut(|held| held.push(kind));
    Ok(Some(Lock {
        kind,
        _file: file,
        _thread: PhantomData,
    }))
}

/// The lock that a running `cq-bridge` holds for its whole life, or `None`
/// when another process has it. It is outside the order, because nobody waits
/// for it.
pub fn bridge(bridge: &Bridge) -> Result<Option<File>> {
    let path = bridge.bridge_lock();
    let file = open(&path)?;
    match file.try_lock() {
        Ok(()) => Ok(Some(file)),
        Err(TryLockError::WouldBlock) => Ok(None),
        Err(TryLockError::Error(e)) => Err(CqError::io(format!("lock {}", path.display()), e)),
    }
}

/// `bridge`, tried again for a second. `cq remote list` and others take the
/// lock for a moment to look, so one try does not show that a bridge runs.
pub fn bridge_again(of: &Bridge) -> Result<Option<File>> {
    fsutil::step("bridge.lock");
    for _ in 0..fsutil::RETRIES {
        if let Some(lock) = bridge(of)? {
            return Ok(Some(lock));
        }
        std::thread::sleep(fsutil::RETRY_DELAY);
    }
    bridge(of)
}

fn open(path: &Path) -> Result<File> {
    fsutil::open_lock_file(path).map_err(|e| CqError::io(format!("open {}", path.display()), e))
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::sync::mpsc;

    use super::super::Folder;
    use super::super::fixtures::value;
    use super::*;

    struct Fx {
        _dir: tempfile::TempDir,
        root: Root,
        bridge: Bridge,
        rules: PathBuf,
    }

    fn fx() -> Fx {
        let dir = tempfile::tempdir().unwrap();
        let root = Root::at(dir.path().to_owned());
        root.init().unwrap();
        let bridge = Bridge::of(&root);
        bridge.make_durable(&[Folder::Locks]).unwrap();
        Fx {
            rules: dir.path().join("rules.lock"),
            _dir: dir,
            root,
            bridge,
        }
    }

    impl Fx {
        fn take(&self, kind: Kind) -> Result<Lock> {
            match kind {
                Kind::Rules => rules(&self.rules),
                Kind::Claim => claim(&self.root, "a"),
                Kind::Computer => computer(&self.bridge, &value("mac")),
                Kind::Holds => holds(&self.bridge),
                Kind::Aliases => aliases(&self.bridge),
            }
        }
    }

    const ALL: [Kind; 5] = [
        Kind::Rules,
        Kind::Claim,
        Kind::Computer,
        Kind::Holds,
        Kind::Aliases,
    ];

    /// Every pair: only a later kind can be taken, and at once.
    #[test]
    fn locks_are_taken_in_one_order_only() {
        let fx = fx();
        for first in ALL {
            for second in ALL {
                let held = fx.take(first).unwrap();
                assert_eq!(
                    fx.take(second).is_ok(),
                    first < second,
                    "{first:?} then {second:?}"
                );
                drop(held);
            }
        }
    }

    #[test]
    fn all_can_be_held_and_a_released_one_taken_again() {
        let fx = fx();
        let mut held: Vec<Lock> = ALL.iter().map(|k| fx.take(*k).unwrap()).collect();
        // Released out of turn: the later ones still count.
        drop(held.remove(0));
        assert!(fx.take(Kind::Rules).is_err());
        held.clear();
        for kind in ALL {
            drop(fx.take(kind).unwrap());
        }
    }

    /// Two computers at once could wait for each other.
    #[test]
    fn only_one_computer_is_locked_at_a_time() {
        let fx = fx();
        let _mac = computer(&fx.bridge, &value("mac")).unwrap();
        let e = computer(&fx.bridge, &value("pc")).unwrap_err();
        assert!(e.message.contains("Computer lock"), "{e}");
    }

    #[test]
    fn a_claim_lock_needs_a_valid_name() {
        let fx = fx();
        let e = claim(&fx.root, "../bridge/x").unwrap_err();
        assert_eq!(e.code, crate::error::exit::REFUSED);
        drop(fx.take(Kind::Claim).unwrap());
    }

    #[test]
    fn a_failed_lock_is_not_counted_as_held() {
        let dir = tempfile::tempdir().unwrap();
        let bridge = Bridge::of(&Root::at(dir.path().join("missing")));
        assert!(aliases(&bridge).is_err());
        drop(fx().take(Kind::Rules).unwrap());
    }

    /// Another thread, as another program would, waits for the same computer
    /// and not for another one. The order is that of each thread alone.
    #[test]
    fn a_lock_keeps_others_out_until_it_is_dropped() {
        let fx = fx();
        let mac = computer(&fx.bridge, &value("mac")).unwrap();
        let (tx, rx) = mpsc::channel();
        let bridge = fx.bridge.clone();
        let other = std::thread::spawn(move || {
            drop(computer(&bridge, &value("pc")).unwrap());
            tx.send("pc").unwrap();
            drop(computer(&bridge, &value("mac")).unwrap());
            tx.send("mac").unwrap();
        });
        let wait = Duration::from_secs(10);
        assert_eq!(rx.recv_timeout(wait).unwrap(), "pc");
        assert!(rx.recv_timeout(Duration::from_millis(200)).is_err());
        drop(mac);
        assert_eq!(rx.recv_timeout(wait).unwrap(), "mac");
        other.join().unwrap();
    }

    #[test]
    fn a_wait_for_a_computer_ends_at_its_time() {
        let fx = fx();
        let mac = value("mac");
        let (taken, is_taken) = mpsc::channel();
        let (release, is_released) = mpsc::channel::<()>();
        let bridge = fx.bridge.clone();
        let other = std::thread::spawn(move || {
            let held = computer(&bridge, &value("mac")).unwrap();
            taken.send(()).unwrap();
            is_released.recv().unwrap();
            drop(held);
        });
        is_taken.recv().unwrap();
        let until = Instant::now() + Duration::from_millis(50);
        assert!(computer_until(&fx.bridge, &mac, until).unwrap().is_none());
        assert!(Instant::now() >= until);
        // What it did not get does not count as held.
        drop(computer(&fx.bridge, &value("pc")).unwrap());

        release.send(()).unwrap();
        let until = Instant::now() + Duration::from_secs(60);
        let held = computer_until(&fx.bridge, &mac, until).unwrap();
        assert!(held.is_some() && computer(&fx.bridge, &value("pc")).is_err());
        other.join().unwrap();
    }

    /// The claim lock is the file that `cq claim` and `cq done` lock today.
    #[test]
    fn the_claim_lock_is_that_of_cq_claim() {
        let fx = fx();
        let _held = claim(&fx.root, "a").unwrap();
        let file = fsutil::open_lock_file(&fx.root.claim_lock("a")).unwrap();
        assert!(matches!(file.try_lock(), Err(TryLockError::WouldBlock)));
    }

    #[test]
    fn a_second_bridge_finds_the_lock_taken() {
        let fx = fx();
        let _computer = computer(&fx.bridge, &value("mac")).unwrap();
        let first = bridge(&fx.bridge).unwrap();
        assert!(first.is_some());
        assert!(bridge(&fx.bridge).unwrap().is_none());
        drop(first);
        assert!(bridge(&fx.bridge).unwrap().is_some());
    }

    /// What `cq remote list` does to a bridge that starts.
    #[test]
    fn a_short_look_at_the_lock_does_not_stop_a_bridge() {
        let fx = fx();
        let looks = bridge(&fx.bridge).unwrap().unwrap();
        let (tx, rx) = mpsc::channel();
        let of = fx.bridge.clone();
        let starts = std::thread::spawn(move || {
            tx.send(bridge(&of).unwrap().is_some()).unwrap();
            bridge_again(&of).unwrap().is_some()
        });
        assert!(!rx.recv().unwrap());
        drop(looks);
        assert!(starts.join().unwrap());
        let _running = bridge(&fx.bridge).unwrap().unwrap();
        assert!(bridge_again(&fx.bridge).unwrap().is_none());
    }
}
