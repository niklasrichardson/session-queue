//! Recovery (`docs/BRIDGE.md`, section 8.3): finish what an earlier step has
//! left, before anything else happens for that computer. It looks in the
//! queue first and in `staging/` second, because one rename moves a message
//! from there into the queue.

use std::io::ErrorKind;

use cq::bridge::values::Digest;

use super::*;

/// How often it looks for a message that a session is moving.
const LOOKS: usize = 3;
/// `cq` removes a message that is done after 14 days. Before that, its file
/// proves that it was published.
const PROOF: i64 = 13 * DAY;

/// How long a result that could not be finished is left alone, in seconds.
/// Another try can take as long as the retries of a file that is open, with
/// both locks held.
const AGAIN: i64 = 5;

/// Far more than a message has.
const MAX_BYTES: usize = 4 * 1024 * 1024;

/// The file in `staging/`.
enum Staged {
    No,
    /// Nobody can read it, or it is not the message of the record.
    Damaged,
    Yes(Box<Received>),
}

/// The digest that the message in `staging/` had as a frame. With the record,
/// it has every field of that.
fn digest(received: &Received, record: &Prepared) -> Option<Digest> {
    let Content::Message {
        reply_to_transfer, ..
    } = &record.content
    else {
        return None;
    };
    let remote = &received.remote;
    let sent = cq::message::Message {
        id: remote.original_id.clone(),
        from: remote.from.clone(),
        created: remote.created.into(),
        ..received.message.clone()
    };
    let message = Message::new(
        remote.transfer_id.clone(),
        &sent,
        &sent.to,
        reply_to_transfer.clone(),
        record.queued_at,
    );
    message.ok().map(|m| m.digest())
}

/// The message is the one of the record. Its local ID can be another one.
fn is_of(received: &Received, record: &Prepared) -> bool {
    let (Content::Message { kind, to, .. }, message) = (&record.content, &received.message) else {
        return false;
    };
    message.kind == *kind
        && message.to == *to
        && received.remote.transfer_id == record.transfer_id
        && received.remote.registration == record.registration
        && digest(received, record).as_ref() == Some(&record.digest)
}

/// A result that the recovery could not finish, and why.
#[derive(Clone)]
pub(super) struct Open {
    pub id: TransferId,
    pub why: String,
    /// When it was tried, in seconds.
    at: i64,
}

impl Step<'_> {
    /// Each transfer has its own files, so a result that fails is given back
    /// and does not stop the others. Any other failure does. One that failed
    /// a moment ago is given back without another try.
    pub(super) fn recover(&mut self) -> Result<Vec<Open>, Stop> {
        let folders = [Folder::Staging, Folder::Prepared];
        let folders = folders.map(|f| self.bridge.folder(f).join(self.computer.as_str()));
        let mut ids = Vec::new();
        for dir in &folders {
            let found = fsutil::try_json_stems(dir, |_| true).map_err(failed("list", dir))?;
            // Another name is not a file of the bridge.
            ids.extend(found.into_iter().flat_map(TransferId::try_from));
        }
        ids.sort();
        ids.dedup();
        if !ids.is_empty() {
            for dir in &folders {
                fsutil::durable_dir(dir).map_err(failed("make durable", dir))?;
            }
        }
        let now = self.now.as_second();
        let mut last = self.of.open().remove(self.computer).unwrap_or_default();
        last.retain(|o| (0..AGAIN).contains(&now.saturating_sub(o.at)));
        let mut open = Vec::new();
        for id in ids {
            if let Some(known) = last.iter().find(|o| o.id == id) {
                open.push(known.clone());
                continue;
            }
            match self.recover_one(&id) {
                Ok(()) => {}
                Err(Stop::Failed(why)) if self.is_result(&id) => {
                    open.push(Open { id, why, at: now });
                }
                Err(stop) => return Err(stop),
            }
        }
        if !open.is_empty() {
            self.of.open().insert(self.computer.clone(), open.clone());
        }
        Ok(open)
    }

    /// Its prepared record says so.
    fn is_result(&self, id: &TransferId) -> bool {
        let record = bridge::read_once::<Prepared>(&self.prepared(id));
        record.is_ok_and(
            |r| matches!(r.content, Content::Message { kind, .. } if kind == MsgType::Result),
        )
    }

    fn recover_one(&mut self, id: &TransferId) -> Result<(), Stop> {
        let receipt = self.bridge.receipt(id);
        if read::<Finished>(&receipt)?.is_some() {
            self.make_durable(&receipt)?;
            return self.clear(id);
        }
        let path = self.prepared(id);
        let Some(mut record) = read::<Prepared>(&path)? else {
            // It was not published, and the sender got no answer.
            return self.clear(id);
        };
        self.make_durable(&path)?;
        let (kind, to, target, local_id) = match &record.content {
            Content::Message {
                kind,
                to,
                target,
                local_id,
                ..
            } => (*kind, to.clone(), *target, local_id.clone()),
            // Nobody can tell whether it was carried out.
            Content::Control { .. } => return self.give_up(record),
        };
        let staged = self.read_staged(&record)?;
        // That of the staging file counts, when a new one was being chosen.
        let id_now = match &staged {
            Staged::Yes(received) => received.message.id.clone(),
            _ => local_id.clone(),
        };
        for local_id in [&id_now, &local_id] {
            if self.is_published(&record, target, &to, local_id)? {
                set_local_id(&mut record, local_id);
                return self.end_published(record);
            }
        }
        // The task says so, also when the message is gone.
        if let Some(note) = self.noted(&record)? {
            set_local_id(&mut record, &note.local_id);
            return self.end_published(record);
        }
        match staged {
            Staged::No => self.give_up(record),
            _ if self.is_old(&id_now) => self.give_up(record),
            Staged::Damaged => {
                // Not published. In this order, the next attempt finds no
                // record without a file, which would be unclear.
                self.remove(&path)?;
                fsutil::step_done("receive.unprepared");
                self.remove(&self.staged(id))
            }
            Staged::Yes(received) => {
                self.make_durable(&self.staged(id))?;
                if id_now != local_id {
                    set_local_id(&mut record, &id_now);
                    self.prepare(&record)?;
                    fsutil::step_done("receive.reprepared");
                }
                // What is held needs no rule.
                let is_in_force = target == Target::Held
                    || self.is_in_force(&record, &received.message.from, &to, kind);
                if !is_in_force {
                    return self.end(record, Outcome::Refused, Some(Code::NoRule));
                }
                self.make_target(target, &to)?;
                let record = self.publish(record, *received)?;
                self.end_published(record)
            }
        }
    }

    fn end(&mut self, record: Prepared, outcome: Outcome, code: Option<Code>) -> Result<(), Stop> {
        let record = self.finish(record, outcome, code)?;
        self.say_finished(&record, " recovered");
        Ok(())
    }

    /// From step 9.
    fn end_published(&mut self, record: Prepared) -> Result<(), Stop> {
        self.note(&record, false)?;
        let (outcome, code) = published(&record);
        self.end(record, outcome, code)
    }

    /// A person has to look.
    fn give_up(&mut self, record: Prepared) -> Result<(), Stop> {
        self.note(&record, true)?;
        self.end(record, Outcome::Unclear, Some(Code::Crash))
    }

    fn read_staged(&self, record: &Prepared) -> Result<Staged, Stop> {
        let path = self.staged(&record.transfer_id);
        Ok(match bridge::read::<Received>(&path) {
            Ok(r) if is_of(&r, record) => Staged::Yes(Box::new(r)),
            Ok(_) | Err(ReadError::Damaged(_)) => Staged::Damaged,
            Err(ReadError::Missing) => Staged::No,
            Err(e) => return Err(unreadable(&path, e)),
        })
    }

    /// The message of the record is in the queue as `local_id`, or in `held/`
    /// when that is its `target`, and now on the disk. Sessions move it while
    /// this looks, mostly in the order of the folders.
    fn is_published(
        &self,
        record: &Prepared,
        target: Target,
        to: &str,
        local_id: &str,
    ) -> Result<bool, Stop> {
        let root = &self.of.root;
        let paths = match target {
            Target::Held => {
                let id = &record.transfer_id;
                vec![self.bridge.transfer(Folder::Held, self.computer, id)]
            }
            Target::Inbox => [
                root.inbox(to),
                root.processing(to),
                root.done(to),
                root.rejected(to),
                root.dlq(to),
            ]
            .map(|dir| message_file(&dir, local_id))
            .to_vec(),
        };
        let staging = self.bridge.folder(Folder::Staging);
        let staging = staging.join(self.computer.as_str());
        for look in 0..LOOKS {
            if look > 0 {
                fsutil::step("receive.look_again");
            }
            for path in &paths {
                let bytes = match fsutil::read_regular(path, MAX_BYTES) {
                    Ok(bytes) => bytes,
                    Err(e) if e.kind() == ErrorKind::NotFound => continue,
                    Err(e) => return Err(failed("read", path)(e)),
                };
                // Another message can have the name, in `held/` also one with
                // the same transfer ID.
                let found = serde_json::from_slice::<Received>(&bytes);
                if !found.is_ok_and(|r| r.message.id == local_id && is_of(&r, record)) {
                    continue;
                }
                match fsutil::flush_moved(&staging, path) {
                    Ok(()) => return Ok(true),
                    // It was moved on.
                    Err(e) if e.kind() == ErrorKind::NotFound => {}
                    Err(e) => return Err(failed("make durable", path)(e)),
                }
            }
        }
        Ok(false)
    }

    /// Its proof in the queue may be gone. An ID from the future is not old.
    fn is_old(&self, local_id: &str) -> bool {
        let stamp = cq::names::id_parts(local_id).map(|(stamp, _)| stamp);
        let time = stamp.and_then(timefmt::parse_id_stamp);
        time.is_none_or(|t| self.now.as_second() - t.as_second() >= PROOF)
    }

    /// The sender is still registered as it was, and a rule still allows its
    /// message.
    fn is_in_force(&self, record: &Prepared, alias: &str, to: &str, kind: MsgType) -> bool {
        let session = self.rules.sessions.get(alias);
        session.is_some_and(|s| {
            s.computer == *self.computer && s.registration.as_ref() == Some(&record.registration)
        }) && self.allows(alias, to, kind)
    }
}
