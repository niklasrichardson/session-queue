//! Control commands (`docs/BRIDGE.md`, section 11): each changes only the
//! hold or a stop flag of the computer that asks. `PAUSE`, the sleep flag of
//! a session and what another computer set stay as they are.

use std::thread;
use std::time::Duration;

use cq::bridge::aliases::Command;
use cq::bridge::flags::{Hold, Stop as StopFlag};
use cq::sleep;
use cq::watch::Liveness;

use super::*;
use crate::wire::{Control, ControlValues};

/// Below this, the disk takes no command. It is less than for a message, so
/// that the other computer can still pause this one.
const MIN_FREE: u64 = 10 * 1024 * 1024;
const HOUR: i64 = 60 * 60;
/// More than a removal takes.
const MOMENT: Duration = Duration::from_millis(50);

/// What `look` finds. `cq wake` removes a flag without a lock, and Windows
/// can refuse a look at a file at the moment of its removal. So a look that
/// fails for another reason than "not found" gets one more try.
pub(super) fn look_twice<T>(mut look: impl FnMut() -> io::Result<T>) -> io::Result<T> {
    match look() {
        Err(e) if e.kind() != ErrorKind::NotFound => {
            fsutil::step("receive.look_again");
            thread::sleep(MOMENT);
            look()
        }
        found => found,
    }
}

/// Whether `path` is a file. Anything else with that name is a failure.
fn is_there(path: &Path) -> Result<bool, Stop> {
    match look_twice(|| fs::symlink_metadata(path)) {
        Ok(meta) if meta.is_file() => Ok(true),
        Ok(_) => Err(Stop::Failed(format!("{} is no file", path.display()))),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(false),
        Err(e) => Err(failed("look for", path)(e)),
    }
}

/// Who asks, and for what.
struct Asker<'a> {
    alias: &'a str,
    /// Of the computer.
    registration: &'a Registration,
    transfer: &'a TransferId,
}

impl Step<'_> {
    /// The steps of section 11.2. Nothing looks for a pause.
    pub(super) fn take_control(
        &mut self,
        control: &Control,
        transfer: &Transfer,
        later: Option<No>,
    ) -> Result<Receipt, Stop> {
        let (command, kind) = (control.command, QueryKind::Control);
        let values = match control.check_values() {
            Ok(values) => values,
            Err(code) => {
                // Not the names: one of them can be what is wrong.
                let about = format!("command={} transfer={}", word(command), transfer.id);
                return Ok(self.refuse(kind, transfer.id, &code.into(), &about));
            }
        };
        let about = self.about_control(values.from, command, values.target);
        let about = format!("{about} transfer={}", transfer.id);
        let allowed = self.check_control(control, &values);
        let allowed = allowed.and_then(|sender| match later {
            Some(no) => Err(no),
            None => Ok(sender),
        });
        let sender = match allowed {
            Ok(sender) => sender,
            Err(no) => return Ok(self.refuse(kind, transfer.id, &no, &about)),
        };
        if self.free_space()? < MIN_FREE {
            let no = No::later(Code::StorageFull, AFTER_FULL);
            return Ok(self.refuse(kind, transfer.id, &no, &about));
        }
        let asker = Asker {
            alias: sender.alias,
            registration: self.registration()?,
            transfer: transfer.id,
        };
        let holds = self.bridge.folder(Folder::Holds);
        let stops = self.bridge.folder(Folder::Stops);
        let stops = stops.join(asker.registration.as_str());
        self.bridge.check_not_redirected([holds, stops])?;
        let record = Prepared {
            transfer_id: transfer.id.clone(),
            registration: sender.registration.clone(),
            digest: control.digest(),
            queued_at: control.queued_at,
            from: values.from.to_owned(),
            content: Content::Control {
                command,
                target: values.target.map(str::to_owned),
            },
        };
        self.prepare(&record)?;
        fsutil::step_done("receive.prepared");
        // A failure from here on leaves the record. Then nobody can tell
        // whether this was done, and it is never done again.
        let (outcome, code) = match (command, values.target) {
            (Command::Pause, None) => self.pause(&asker)?,
            (Command::Resume, None) => self.resume(&asker)?,
            (Command::Stop, Some(name)) => self.stop(&asker, name)?,
            (Command::Wake, Some(name)) => self.wake(&asker, name)?,
            _ => unreachable!("the frame was checked for this"),
        };
        fsutil::step_done("receive.carried_out");
        let record = self.finish(record, outcome, code)?;
        self.say_finished(&record, "");
        Ok(receipt_of(&record))
    }

    /// A target that the frame does not say is this computer.
    pub(super) fn about_control(&self, from: &str, command: Command, to: Option<&str>) -> String {
        format!(
            "{} target={} command={}",
            self.who(from),
            to.unwrap_or(self.rules.name.as_str()),
            word(command)
        )
    }

    /// Step 2, but for the limit and the storage.
    fn check_control(&self, control: &Control, values: &ControlValues) -> Result<Sender<'_>, No> {
        let (alias, session) = self.session(values.from).ok_or(Code::NoRule)?;
        let registration = session.registration.as_ref().ok_or(Code::NoRule)?;
        let target = values.target.unwrap_or(self.rules.name.as_str());
        let mut rules = self.rules.control.iter();
        if !rules.any(|r| r.from == alias && r.command == control.command && r.target == target) {
            return Err(Code::NoRule.into());
        }
        let age = self.now.as_second() - control.queued_at.get().as_second();
        if !(-HOUR..=HOUR).contains(&age) {
            return Err(Code::Time.into());
        }
        Ok(Sender {
            alias,
            registration,
        })
    }

    /// A hold that cannot be read counts too, and stays as it is.
    fn pause(&self, asker: &Asker) -> Result<(Outcome, Option<Code>), Stop> {
        let path = self.bridge.hold(asker.registration);
        let _lock = locks::holds(self.bridge)?;
        if is_there(&path)? {
            self.make_durable(&path)?;
            return Ok((Outcome::Applied, Some(Code::Already)));
        }
        let hold = Hold {
            computer: self.computer.clone(),
            by: asker.alias.to_owned(),
            time: self.now.into(),
            transfer_id: asker.transfer.clone(),
        };
        let result = self.bridge.write(&path, &hold);
        result.map_err(failed("write", &path))?;
        Ok((Outcome::Applied, None))
    }

    /// Its name says whose hold it is, also when it cannot be read.
    fn resume(&self, asker: &Asker) -> Result<(Outcome, Option<Code>), Stop> {
        let path = self.bridge.hold(asker.registration);
        let _lock = locks::holds(self.bridge)?;
        let was_there = is_there(&path)?;
        // For one that is gone, this flushes the folder.
        self.remove(&path)?;
        Ok((Outcome::Applied, (!was_there).then_some(Code::Already)))
    }

    /// `cq wake` removes a flag without a lock. So a flag that was there is
    /// never written here: that could bring back one that has just gone.
    fn stop(&self, asker: &Asker, name: &str) -> Result<(Outcome, Option<Code>), Stop> {
        let path = self.bridge.stop(asker.registration, name)?;
        if is_there(&path)? {
            fsutil::step("receive.flag_found");
            match fsutil::flush_found(&path) {
                Ok(()) => {}
                // Somebody ended this stop, and that counts.
                Err(e) if e.kind() == ErrorKind::NotFound => self.remove(&path)?,
                Err(e) => return Err(failed("make durable", &path)(e)),
            }
            return Ok((Outcome::Applied, Some(Code::Already)));
        }
        let stop = StopFlag {
            by: asker.alias.to_owned(),
            time: self.now.into(),
            transfer_id: asker.transfer.clone(),
            reason: format!("asked by {}", self.computer),
        };
        let result = self.bridge.write(&path, &stop);
        result.map_err(failed("write", &path))?;
        Ok((Outcome::Applied, None))
    }

    /// What is left to do there, the code says.
    fn wake(&self, asker: &Asker, name: &str) -> Result<(Outcome, Option<Code>), Stop> {
        let path = self.bridge.stop(asker.registration, name)?;
        let was_there = is_there(&path)?;
        self.remove(&path)?;
        let root = &self.of.root;
        fsutil::step("receive.flag_gone");
        // Its own flag is gone, so this is about the others. What nobody can
        // tell counts as one.
        let asleep = !matches!(look_twice(|| sleep::look(root, name)), Ok(None));
        Ok(match (was_there, asleep) {
            (false, true) => (Outcome::Refused, Some(Code::NotYours)),
            (false, false) => (Outcome::Applied, Some(Code::Already)),
            (true, true) => (Outcome::Applied, Some(Code::StillAsleep)),
            (true, false) if Liveness::read(root, name).running() => (Outcome::Applied, None),
            (true, false) => (Outcome::Applied, Some(Code::FlagOnly)),
        })
    }
}
