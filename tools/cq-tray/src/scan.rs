//! The status reader: a thread that reads the queue root, so that slow lock
//! reads never block the tray or the window. `cq status` waits about 0.5 s
//! on each lock file that does not parse, so many names can take seconds.
//!
//! If the thread ends (a panic in a read), the reader says so and starts a
//! new thread, at most once per `RESTART_GAP`.

use std::any::Any;
use std::io;
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::sync::{Mutex, MutexGuard};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use cq::Root;

use cq_tray::model::{Facts, Files};

/// What the root holds, or why it could not be read.
pub type Scan = Result<Facts, String>;

/// One read of the root. Shared by every thread the reader starts.
pub type ScanFn = Arc<dyn Fn() -> Scan + Send + Sync>;
/// Wakes the window after each read.
pub type WakeFn = Arc<dyn Fn() + Send + Sync>;

/// The shortest time between two starts of the scan thread.
pub const RESTART_GAP: Duration = Duration::from_secs(60);

/// Read every member name, and each name in `extra`, from `root`. `files`
/// keeps the member records and the exit log between reads.
pub fn scan(root: &Root, files: &mut Files, extra: &[String]) -> Scan {
    if !root.ready() {
        return Err(format!(
            "Queue root {} not found. Run `cq init` or set `CQ_ROOT`.",
            root.path().display()
        ));
    }
    files.read(root, extra).map_err(|e| {
        format!(
            "Cannot list the members folder {}: {e}",
            root.members().display()
        )
    })
}

/// Lock the cache that the scans share. A panic in a read can leave it
/// half updated, which poisons the lock: the next read then starts with an
/// empty cache, and clears the poison so that later reads keep the cache.
pub fn lock_files(files: &Mutex<Files>) -> MutexGuard<'_, Files> {
    files.lock().unwrap_or_else(|poisoned| {
        let mut guard = poisoned.into_inner();
        *guard = Files::default();
        files.clear_poison();
        guard
    })
}

/// The scan thread, restarted when it ends.
pub struct Reader {
    scan: ScanFn,
    wake: WakeFn,
    /// `None` while the thread has stopped and waits for its restart.
    thread: Option<Thread>,
    /// When the last thread was started, or its start failed.
    started: Instant,
    /// Why the last thread stopped, and when the reader saw it. Cleared
    /// by a read that comes back at least `RESTART_GAP` after that, so
    /// that the owner sees it even when the new thread starts at once.
    error: Option<(String, Instant)>,
}

impl Reader {
    pub fn start(scan: ScanFn, wake: WakeFn, now: Instant) -> io::Result<Self> {
        let thread = Thread::spawn(scan.clone(), wake.clone())?;
        Ok(Self {
            scan,
            wake,
            thread: Some(thread),
            started: now,
            error: None,
        })
    }

    /// Ask for a new read of the root. Nothing while the thread is stopped.
    pub fn ask(&self) {
        if let Some(t) = &self.thread {
            let _ = t.ask.send(());
        }
    }

    /// Why the thread stopped, until a new thread has read the root and
    /// at least `RESTART_GAP` has passed since the stop.
    pub fn error(&self) -> Option<&str> {
        self.error.as_ref().map(|(e, _)| e.as_str())
    }

    /// When the reader saw the stop that `error` names.
    pub fn error_at(&self) -> Option<Instant> {
        self.error.as_ref().map(|(_, at)| *at)
    }

    /// The newest read since the last call, if any. Sees a stopped thread,
    /// and starts a new one when `RESTART_GAP` has passed since the last
    /// start; the new thread reads the root at once.
    pub fn poll(&mut self, now: Instant) -> Option<Scan> {
        let mut latest = None;
        if let Some(t) = &mut self.thread {
            match t.take() {
                Ok(scan) => latest = scan,
                Err(why) => {
                    self.error = Some((format!("The status reader stopped: {why}"), now));
                    self.thread = None;
                }
            }
        }
        if latest.is_some()
            && self
                .error
                .as_ref()
                .is_some_and(|(_, at)| now.duration_since(*at) >= RESTART_GAP)
        {
            self.error = None;
        }
        if self.thread.is_none() && now.duration_since(self.started) >= RESTART_GAP {
            self.started = now;
            match Thread::spawn(self.scan.clone(), self.wake.clone()) {
                Ok(t) => {
                    self.thread = Some(t);
                    self.ask();
                }
                Err(e) => {
                    self.error = Some((format!("Cannot start the status reader: {e}"), now));
                }
            }
        }
        latest
    }
}

struct Thread {
    ask: Sender<()>,
    scans: Receiver<Scan>,
    /// Taken when the thread has ended, to read its panic.
    handle: Option<JoinHandle<()>>,
}

impl Thread {
    /// Each send on `ask` asks for one read. Asks that come in during a
    /// read wait in the channel and are folded into one more read, so at
    /// most one read runs and at most one more is queued. Each result goes
    /// back on `scans`, and wakes the window; so does the thread's end, so
    /// that a panic shows at once. The thread is never joined
    /// while it runs: Quit does not wait for a read, and the thread ends
    /// with the process.
    fn spawn(scan: ScanFn, wake: WakeFn) -> io::Result<Self> {
        let (ask_tx, ask_rx) = mpsc::channel::<()>();
        let (scan_tx, scans) = mpsc::channel();
        let handle = thread::Builder::new()
            .name("cq-tray-scan".to_owned())
            .spawn(move || {
                // Declared first, so it drops last: the wake comes after
                // `scan_tx` is dropped, and the window sees the end.
                let _wake_at_end = WakeOnDrop(wake.clone());
                let scan_tx = scan_tx;
                // Ends when the app drops its `Sender`.
                while ask_rx.recv().is_ok() {
                    while ask_rx.try_recv().is_ok() {}
                    if scan_tx.send(scan()).is_err() {
                        return;
                    }
                    wake();
                }
            })?;
        Ok(Self {
            ask: ask_tx,
            scans,
            handle: Some(handle),
        })
    }

    /// The newest read, if any; `Err` with the reason once the thread has
    /// ended and every read is taken.
    fn take(&mut self) -> Result<Option<Scan>, String> {
        let mut latest = None;
        loop {
            match self.scans.try_recv() {
                Ok(scan) => latest = Some(scan),
                Err(TryRecvError::Empty) => return Ok(latest),
                Err(TryRecvError::Disconnected) if latest.is_some() => return Ok(latest),
                Err(TryRecvError::Disconnected) => {
                    // The thread has dropped its `Sender`, so it has ended
                    // or is unwinding: the join is short.
                    let why = match self.handle.take().map(JoinHandle::join) {
                        Some(Err(panic)) => panic_text(panic.as_ref()),
                        _ => "it ended".to_owned(),
                    };
                    return Err(why);
                }
            }
        }
    }
}

/// Calls the wake when dropped, also while a panic unwinds.
struct WakeOnDrop(WakeFn);

impl Drop for WakeOnDrop {
    fn drop(&mut self) {
        (self.0)();
    }
}

fn panic_text(panic: &(dyn Any + Send)) -> String {
    if let Some(s) = panic.downcast_ref::<&str>() {
        (*s).to_owned()
    } else if let Some(s) = panic.downcast_ref::<String>() {
        s.clone()
    } else {
        "it panicked".to_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn no_wake() -> WakeFn {
        Arc::new(|| {})
    }

    /// A scan that panics on its first call only.
    fn panics_once(calls: Arc<AtomicUsize>) -> ScanFn {
        Arc::new(move || {
            if calls.fetch_add(1, Ordering::SeqCst) == 0 {
                panic!("test scan failed");
            }
            empty()
        })
    }

    /// Poll until a read comes back or the thread has stopped, for at most
    /// 5 s, with the time given as `now`.
    fn wait(reader: &mut Reader, now: Instant) -> Option<Scan> {
        let end = Instant::now() + Duration::from_secs(5);
        while Instant::now() < end {
            if let Some(scan) = reader.poll(now) {
                return Some(scan);
            }
            // Stopped: no read will come.
            reader.thread.as_ref()?;
            thread::sleep(Duration::from_millis(10));
        }
        panic!("no read and no error within 5 s");
    }

    fn empty() -> Scan {
        Ok(Facts::default())
    }

    #[test]
    fn a_read_comes_back() {
        let t0 = Instant::now();
        let mut reader = Reader::start(Arc::new(empty), no_wake(), t0).unwrap();
        reader.ask();
        assert!(matches!(wait(&mut reader, t0), Some(Ok(_))));
        assert_eq!(reader.error(), None);
    }

    #[test]
    fn a_panic_in_a_read_gives_the_error_and_a_restart_a_minute_later() {
        let calls = Arc::new(AtomicUsize::new(0));
        let scan = panics_once(calls.clone());
        let t0 = Instant::now();
        let mut reader = Reader::start(scan, no_wake(), t0).unwrap();
        reader.ask();
        assert!(wait(&mut reader, t0).is_none());
        assert_eq!(
            reader.error(),
            Some("The status reader stopped: test scan failed")
        );

        // Not restarted within the gap: the error stays, and asks do nothing.
        reader.ask();
        assert!(reader.poll(t0 + RESTART_GAP / 2).is_none());
        assert!(reader.thread.is_none());
        assert_eq!(calls.load(Ordering::SeqCst), 1);

        // Restarted after the gap; the new thread reads at once, and its
        // read clears the error, a gap after the stop.
        let t1 = t0 + RESTART_GAP;
        assert!(reader.poll(t1).is_none());
        assert!(reader.thread.is_some());
        assert!(matches!(wait(&mut reader, t1), Some(Ok(_))));
        assert_eq!(reader.error(), None);
        assert_eq!(calls.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn a_poisoned_cache_is_reset_once_and_then_kept() {
        let files = Mutex::new(Files::default());
        let _ = thread::scope(|s| {
            s.spawn(|| {
                let _guard = files.lock().unwrap();
                panic!("test read failed");
            })
            .join()
        });
        assert!(files.is_poisoned());
        drop(lock_files(&files));
        assert!(!files.is_poisoned());
    }

    #[test]
    fn a_root_that_is_not_initialised_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        let root = Root::at(dir.path().to_path_buf());
        let mut files = Files::default();
        let err = scan(&root, &mut files, &[]).err().unwrap();
        assert!(
            err.starts_with("Queue root ")
                && err.ends_with("not found. Run `cq init` or set `CQ_ROOT`."),
            "{err}"
        );
        root.init().unwrap();
        assert!(scan(&root, &mut files, &[]).is_ok());
    }

    #[test]
    fn a_late_panic_restarts_at_once_but_its_error_stays_for_a_gap() {
        let calls = Arc::new(AtomicUsize::new(0));
        let t0 = Instant::now();
        let mut reader = Reader::start(panics_once(calls.clone()), no_wake(), t0).unwrap();
        reader.ask();
        // The panic is seen a gap after the start, so the same poll starts
        // a new thread, whose read comes back. It does not clear the error.
        let t1 = t0 + RESTART_GAP;
        assert!(matches!(wait(&mut reader, t1), Some(Ok(_))));
        assert_eq!(calls.load(Ordering::SeqCst), 2);
        assert_eq!(
            reader.error(),
            Some("The status reader stopped: test scan failed")
        );
        assert_eq!(reader.error_at(), Some(t1));

        // A read a gap after the stop clears it.
        let t2 = t1 + RESTART_GAP;
        reader.ask();
        assert!(matches!(wait(&mut reader, t2), Some(Ok(_))));
        assert_eq!(reader.error(), None);
        assert_eq!(calls.load(Ordering::SeqCst), 3);
    }

    #[test]
    fn the_end_of_the_thread_wakes_the_window() {
        let woken = Arc::new(AtomicUsize::new(0));
        let counted = woken.clone();
        let wake: WakeFn = Arc::new(move || {
            counted.fetch_add(1, Ordering::SeqCst);
        });
        let t0 = Instant::now();
        let mut reader =
            Reader::start(panics_once(Arc::new(AtomicUsize::new(0))), wake, t0).unwrap();
        reader.ask();
        assert!(wait(&mut reader, t0).is_none());
        // No read came back, so only the end woke it.
        assert_eq!(woken.load(Ordering::SeqCst), 1);
    }
}
