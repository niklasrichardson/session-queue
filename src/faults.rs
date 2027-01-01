//! A pretend disk for tests, under the file functions of `fsutil`. It can
//! fail a chosen flush, act at a chosen step, and cut the power, which undoes
//! every change that was not durable. It can also end the program after a
//! named durable step (`fsutil::step_done`).
//!
//! It exists only in the unit tests of this crate and with the Cargo feature
//! `faults`, for the tests of another crate. That feature does not build
//! without debug assertions, so no release build has any of this. It does
//! nothing until a test calls `Disk::watch`, or, with the feature, sets
//! `CQ_CRASH_AFTER`.
//!
//! What it assumes:
//!
//! - A rename is one change: after a power cut it has happened or it has
//!   not. It is durable once one of its two folders is flushed.
//! - On Windows, only a write-through move makes itself and the earlier
//!   changes in its folders durable. A plain rename is not durable there.
//! - On Windows, the flush of a file found in place counts as a flush of its
//!   folder. That is more than Windows documents.
//! - A new folder is lost with everything in it, also with files that are
//!   durable themselves, until its parent folder is flushed. On Windows it is
//!   durable once a write-through move into it is, or one into a folder below
//!   it.
//! - Only renames, new files and new folders made by `fsutil`, on the thread
//!   of the test, can be undone. Any other change counts as durable.
//!
//! A temporary file goes by its name without `.PID.RANDOM.tmp`.

use std::cell::RefCell;
use std::fs;
use std::io;
use std::panic::{AssertUnwindSafe, catch_unwind, resume_unwind};
use std::path::{Path, PathBuf};

/// Names the durable step after which the program ends, for a test that
/// starts a program built with the feature `faults`.
#[cfg(feature = "faults")]
pub const ENV_CRASH_AFTER: &str = "CQ_CRASH_AFTER";
/// The exit code of a program that ended there.
#[cfg(feature = "faults")]
pub const CRASHED: i32 = 99;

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
type Act = Box<dyn FnOnce()>;
/// Paths with their contents; `None` for no file.
type Files = Vec<(PathBuf, Option<Vec<u8>>)>;

struct Change {
    folders: Vec<PathBuf>,
    /// The files as they were before.
    before: Files,
    /// Made by a write-through move.
    through: bool,
    /// The change is a new folder, the only path in `before`.
    new_folder: bool,
}

#[derive(Default)]
struct State {
    hooks: Vec<(Step, PathBuf, Hook)>,
    /// What to do at a named step (`Disk::at_step`).
    acts: Vec<(String, Act)>,
    /// What is not durable, oldest first.
    changes: Vec<Change>,
    /// The change that `changed` is about to add is a write-through move.
    through: bool,
    /// The named steps that `Disk::crash_after` still waits for. It ends the
    /// code it runs at the last one.
    crash_after: Vec<String>,
}

/// What `step_done` unwinds with, instead of a panic.
struct Crash;

thread_local! {
    static STATE: RefCell<Option<State>> = const { RefCell::new(None) };
}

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

    /// Run `act` the next time that the named step `name` is reached, once:
    /// what another program does at that moment.
    pub fn at_step(&self, name: &str, act: impl FnOnce() + 'static) {
        STATE.with_borrow_mut(|s| {
            let acts = &mut s.as_mut().expect("watched").acts;
            acts.push((name.to_owned(), Box::new(act)));
        });
    }

    /// Fail the next flush of `path`.
    pub fn fail_flush(&self, path: &Path) {
        self.at(Step::Flush, path, || Err(io::Error::other("flush failed")));
    }

    /// Undo every change that is not durable, the latest first.
    pub fn power_cut(&self) {
        let changes = STATE.with_borrow_mut(|s| std::mem::take(&mut s.as_mut().unwrap().changes));
        for (path, before) in changes.into_iter().rev().flat_map(|c| c.before) {
            match before {
                Some(bytes) => fs::write(path, bytes).unwrap(),
                None if path.is_dir() => fs::remove_dir_all(path).unwrap(),
                None if path.exists() => fs::remove_file(path).unwrap(),
                None => {}
            }
        }
    }

    /// Run `f` as a program that ends after the durable step `name`. `None`
    /// when it ended there, else what `f` returned. `"a > b"` is the first
    /// `b` after an `a`, for a step that is done more than once. Unlike a
    /// real end, this drops the values of `f`, so its locks are released
    /// here.
    pub fn crash_after<T>(&self, name: &str, f: impl FnOnce() -> T) -> Option<T> {
        let set = |names| STATE.with_borrow_mut(|s| s.as_mut().unwrap().crash_after = names);
        set(name.split(" > ").map(str::to_owned).collect());
        let ended = catch_unwind(AssertUnwindSafe(f));
        set(Vec::new());
        match ended {
            Ok(value) => Some(value),
            Err(panic) if panic.is::<Crash>() => None,
            Err(panic) => resume_unwind(panic),
        }
    }
}

impl Drop for Disk {
    fn drop(&mut self) {
        STATE.set(None);
    }
}

/// The durable step `name` is done: the end of the program, if a test wants
/// that.
pub fn step_done(name: &str) {
    let last = STATE.with_borrow_mut(|s| {
        let names = &mut s.as_mut()?.crash_after;
        (names.first()? == name).then(|| names.remove(0))?;
        names.is_empty().then_some(())
    });
    if last.is_some() {
        resume_unwind(Box::new(Crash));
    }
    #[cfg(feature = "faults")]
    if std::env::var_os(ENV_CRASH_AFTER).is_some_and(|n| n == name) {
        std::process::exit(CRASHED);
    }
}

/// The named step `name` is reached: act, if a test wants that.
pub fn act_at(name: &str) {
    let act = STATE.with_borrow_mut(|s| {
        let acts = &mut s.as_mut()?.acts;
        let at = acts.iter().position(|(n, _)| n == name)?;
        Some(acts.remove(at).1)
    });
    if let Some(act) = act {
        act();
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
    STATE.with_borrow_mut(|s| {
        let s = s.as_mut().unwrap();
        let through = std::mem::take(&mut s.through);
        s.changes.push(Change {
            folders,
            before,
            through,
            new_folder: false,
        });
    });
}

/// The folder `dir` is new, and its parent folder is not flushed yet.
pub fn made_folder(dir: &Path) {
    STATE.with_borrow_mut(|s| {
        let Some(s) = s else { return };
        s.changes.push(Change {
            folders: vec![dir.parent().expect("a folder").to_owned()],
            before: vec![(dir.to_owned(), None)],
            through: false,
            new_folder: true,
        });
    });
}

/// A write-through move worked. `changed` follows.
#[cfg(windows)]
pub fn moved_through() {
    STATE.with_borrow_mut(|s| {
        if let Some(s) = s {
            s.through = true;
        }
    });
}

/// `folder` was flushed: its changes can no longer be undone. With
/// `through_only`, that holds only up to its latest write-through move.
pub fn flushed(folder: &Path, through_only: bool) {
    let inside = |c: &Change| {
        c.folders.iter().any(|f| f == folder)
            || (cfg!(windows) && c.new_folder && folder.starts_with(&c.before[0].0))
    };
    STATE.with_borrow_mut(|s| {
        let Some(s) = s else { return };
        let durable = |c: &Change| inside(c) && (c.through || !through_only);
        let Some(last) = s.changes.iter().rposition(durable) else {
            return;
        };
        let later = s.changes.split_off(last + 1);
        s.changes.retain(|c| !inside(c));
        s.changes.extend(later);
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fsutil::{step_done, write_durable};

    /// A step that is not durable is lost with the crash and the power.
    #[test]
    fn a_crash_ends_the_code_after_the_named_step() {
        let dir = tempfile::tempdir().unwrap();
        let file = |name: &str| dir.path().join(name);
        let run = || {
            write_durable(&file("a"), b"a").unwrap();
            step_done("test.a");
            write_durable(&file("b"), b"b").unwrap();
            step_done("test.b");
        };
        let disk = Disk::watch();
        assert_eq!(disk.crash_after("test.a", run), None);
        disk.power_cut();
        assert!(file("a").exists() && !file("b").exists());
        // The second time, and never when the order is another one.
        let twice = || {
            step_done("test.b");
            run();
        };
        assert_eq!(disk.crash_after("test.b > test.b", twice), None);
        assert_eq!(disk.crash_after("test.b > test.a", run), Some(()));
        fs::remove_file(file("b")).unwrap();
        // Only the named step, and only while it is set.
        assert_eq!(disk.crash_after("test.c", run), Some(()));
        run();
        assert!(file("b").exists());
    }

    #[test]
    #[should_panic(expected = "a real one")]
    fn a_panic_is_not_a_crash() {
        Disk::watch().crash_after("test.a", || panic!("a real one"));
    }

    /// Runs this test again as a program of its own, which ends early.
    #[cfg(feature = "faults")]
    #[test]
    fn the_environment_names_the_step_that_ends_a_program() {
        const CHILD: &str = "CQ_TEST_CRASH_CHILD";
        if std::env::var_os(CHILD).is_some() {
            step_done("test.a");
            step_done("test.b");
            return;
        }
        let run = |step: &str| {
            let name = "faults::tests::the_environment_names_the_step_that_ends_a_program";
            let mut program = std::process::Command::new(std::env::current_exe().unwrap());
            program.args([name, "--exact"]).env(CHILD, "1");
            program.env(ENV_CRASH_AFTER, step);
            program.output().unwrap().status.code()
        };
        assert_eq!(run("test.b"), Some(CRASHED));
        assert_eq!(run("test.c"), Some(0));
    }
}
