//! A pretend disk for unit tests, under the file functions of `fsutil`. It
//! can fail a chosen flush, stop at a chosen step, and cut the power, which
//! undoes every change that was not durable. It exists only in unit test
//! builds, and does nothing until a test calls `Disk::watch`.
//!
//! What it assumes:
//!
//! - A rename is one change: after a power cut it has happened or it has
//!   not. It is durable once one of its two folders is flushed.
//! - On Windows, a write-through move and the flush of a file found in place
//!   count as a flush of the folder. For the second, that is more than
//!   Windows documents.
//! - Only renames and new files made by `fsutil`, on the thread of the test,
//!   can be undone. Any other change counts as durable.
//!
//! A temporary file goes by its name without `.PID.RANDOM.tmp`.

use std::cell::RefCell;
use std::fs;
use std::io;
use std::panic::{AssertUnwindSafe, catch_unwind, resume_unwind};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    /// Before a rename to the path.
    Rename,
    /// After a rename to the path. An error here is a call that failed
    /// although it moved the file.
    Renamed,
    /// Before a flush of the path, a file or a folder.
    Flush,
}

type Hook = Box<dyn FnOnce() -> io::Result<()>>;
/// Paths with their contents; `None` for no file.
type Files = Vec<(PathBuf, Option<Vec<u8>>)>;

#[derive(Default)]
struct State {
    hooks: Vec<(Step, PathBuf, Hook)>,
    /// What is not durable, oldest first: the folders, and the files as
    /// they were before.
    changes: Vec<(Vec<PathBuf>, Files)>,
}

thread_local! {
    static STATE: RefCell<Option<State>> = const { RefCell::new(None) };
}

/// What `Disk::stop_at` unwinds with.
struct Stopped;

/// The pretend disk of this thread, until it is dropped.
pub struct Disk(());

impl Disk {
    pub fn watch() -> Self {
        STATE.set(Some(State::default()));
        Self(())
    }

    /// Run `hook` the next time `step` is reached for `path`, once. An
    /// error from it is the error of that step.
    pub fn at(&self, step: Step, path: &Path, hook: impl FnOnce() -> io::Result<()> + 'static) {
        STATE.with_borrow_mut(|s| {
            let hooks = &mut s.as_mut().expect("watched").hooks;
            hooks.push((step, path.to_owned(), Box::new(hook)));
        });
    }

    /// Fail the next flush of `path`.
    pub fn fail_flush(&self, path: &Path) {
        self.at(Step::Flush, path, || Err(io::Error::other("flush failed")));
    }

    /// End the run at `step`, as a crash does. `stops` catches it.
    pub fn stop_at(&self, step: Step, path: &Path) {
        self.at(step, path, || resume_unwind(Box::new(Stopped)));
    }

    /// Undo every change that is not durable, the latest first.
    pub fn power_cut(&self) {
        let changes = STATE.with_borrow_mut(|s| std::mem::take(&mut s.as_mut().unwrap().changes));
        for (path, before) in changes.into_iter().rev().flat_map(|(_, files)| files) {
            match before {
                Some(bytes) => fs::write(path, bytes).unwrap(),
                None if path.exists() => fs::remove_file(path).unwrap(),
                None => {}
            }
        }
    }
}

impl Drop for Disk {
    fn drop(&mut self) {
        STATE.set(None);
    }
}

/// Run `f`. True when it ended at a `stop_at` step.
pub fn stops(f: impl FnOnce()) -> bool {
    match catch_unwind(AssertUnwindSafe(f)) {
        Ok(()) => false,
        Err(e) if e.is::<Stopped>() => true,
        Err(e) => resume_unwind(e),
    }
}

/// `fsutil` has reached `step` for `path`.
pub fn reached(step: Step, path: &Path) -> io::Result<()> {
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let path = match name.strip_suffix(".tmp").map(|n| n.rsplitn(3, '.').last()) {
        Some(Some(stem)) => path.with_file_name(stem),
        _ => path.to_owned(),
    };
    // Out of the list before it runs: it may use `fsutil` itself.
    let hook = STATE.with_borrow_mut(|s| {
        let hooks = &mut s.as_mut()?.hooks;
        let i = hooks
            .iter()
            .position(|(s, p, _)| *s == step && *p == path)?;
        Some(hooks.remove(i).2)
    });
    hook.map_or(Ok(()), |hook| hook())
}

/// The files as they are now, for `changed`. `None` when no test watches.
pub fn files(paths: &[&Path]) -> Option<Files> {
    STATE.with_borrow(Option::is_some).then(|| {
        let read = |p: &&Path| (p.to_path_buf(), fs::read(p).ok());
        paths.iter().map(read).collect()
    })
}

/// The files were changed, and none of their folders is flushed yet.
pub fn changed(before: Option<Files>) {
    let Some(before) = before else { return };
    let folder = |(p, _): &(PathBuf, _)| p.parent().expect("a folder").to_owned();
    let folders = before.iter().map(folder).collect();
    STATE.with_borrow_mut(|s| s.as_mut().unwrap().changes.push((folders, before)));
}

/// `folder` was flushed.
pub fn flushed(folder: &Path) {
    STATE.with_borrow_mut(|s| {
        if let Some(s) = s {
            s.changes.retain(|(f, _)| !f.iter().any(|f| f == folder));
        }
    });
}
