//! `cq list`: unclaimed, stale claimed and dead-lettered messages, after a
//! `HOLD` line for each remote computer that paused the queue and an
//! `ASLEEP` line for each flag that keeps the name asleep. `cq list --rejected`: rejected
//! messages, both ways.

use std::fs;
use std::time::{Duration, SystemTime};

use jiff::Timestamp;
use serde_json::Value;

use crate::bridge::names::check_local;
use crate::error::Result;
use crate::fsutil;
use crate::message::{EVENT_SUBJECT_MAX, event_text, header};
use crate::names::{id_parts, is_valid_id, is_valid_name};
use crate::overdue::{CLAIM_LOCK_WAIT, Settled, settled_age};
use crate::pause;
use crate::root::{Root, message_file, reason_file};
use crate::sleep;
use crate::timefmt::{self, local_hhmm, parse_rfc3339_z, rfc3339};

/// Reason text in a `DLQ` line, in characters.
const REASON_MAX: usize = 200;

/// `HOLD by=... since=...` for each hold of a remote computer, `ASLEEP
/// by=... reason="..."` for each sleep and stop flag of the name, then one
/// line per message, oldest first (by creation time), then a total. Never prints
/// bodies. A claimed message is checked for STALE under the claim lock, as
/// in `overdue`; if the lock stays held or cannot be taken, the claimed
/// messages are skipped and one line on stderr says so.
pub fn list(root: &Root, name: &str, stale_minutes: u64) -> Result<Vec<String>> {
    let (out, skipped) = list_waiting(root, name, stale_minutes, CLAIM_LOCK_WAIT)?;
    if let Some(why) = skipped {
        eprintln!("{}", skip_note(name, why));
    }
    Ok(out)
}

/// Why the claimed messages of a name were not checked for STALE.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Skipped {
    /// The claim lock stayed held for the whole wait.
    Busy,
    /// The claim lock file exists but cannot be opened or locked.
    NoLock,
}

/// `list`, waiting up to `wait` for the claim lock, and why the claimed
/// messages were skipped, if they were.
fn list_waiting(
    root: &Root,
    name: &str,
    stale_minutes: u64,
    wait: Duration,
) -> Result<(Vec<String>, Option<Skipped>)> {
    check_local(root, "--as", name)?;
    let now = SystemTime::now();
    let stale_after = Duration::from_secs(stale_minutes.saturating_mul(60));
    let mut rows: Vec<(Timestamp, String)> = Vec::new();
    let (mut unclaimed, mut stale, mut dead) = (0, 0, 0);

    let inbox = root.inbox(name);
    for id in fsutil::json_stems(&inbox, is_valid_id) {
        let path = message_file(&inbox, &id);
        let Ok(bytes) = fsutil::read_with_retry(&path) else {
            continue;
        };
        let created = created_of(&id);
        let h = header(&bytes);
        unclaimed += 1;
        rows.push((
            created,
            format!(
                "UNCLAIMED {} ({}) from={} type={} id={id} subject={}",
                rfc3339(created),
                local_hhmm(created),
                h.from,
                h.kind,
                event_text(&h.subject, EVENT_SUBJECT_MAX)
            ),
        ));
    }

    let processing = root.processing(name);
    // Set once the claim lock was busy or unusable: the rest of the folder
    // is skipped.
    let mut skipped = None;
    for id in fsutil::json_stems(&processing, is_valid_id) {
        let path = message_file(&processing, &id);
        let Some(claimed) = fsutil::modified(&path) else {
            continue;
        };
        // Check the age first, so a young message never waits for the lock.
        if now.duration_since(claimed).unwrap_or_default() < stale_after {
            continue;
        }
        // A claim in progress has moved the file but not yet set its time.
        let age = match settled_age(root, name, &path, now, wait) {
            Settled::Age(a) if a >= stale_after => a,
            Settled::Busy => {
                skipped = Some(Skipped::Busy);
                break;
            }
            Settled::NoLock => {
                skipped = Some(Skipped::NoLock);
                break;
            }
            _ => continue,
        };
        let claimed = now.checked_sub(age).unwrap_or(claimed);
        let Ok(bytes) = fsutil::read_with_retry(&path) else {
            continue;
        };
        let created = created_of(&id);
        let claimed_ts = timefmt::from_system_time(claimed).unwrap_or(created);
        let h = header(&bytes);
        stale += 1;
        rows.push((
            created,
            format!(
                "STALE {} ({}) claimed={} age={}m from={} type={} id={id} subject={}",
                rfc3339(created),
                local_hhmm(created),
                rfc3339(claimed_ts),
                age.as_secs() / 60,
                h.from,
                h.kind,
                event_text(&h.subject, EVENT_SUBJECT_MAX)
            ),
        ));
    }

    let dlq = root.dlq(name);
    for id in fsutil::json_stems(&dlq, is_valid_id) {
        let created = created_of(&id);
        let reason = fsutil::read_with_retry(&reason_file(&dlq, &id))
            .ok()
            .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
            .and_then(|v| v.get("reason").and_then(Value::as_str).map(str::to_owned))
            .unwrap_or_else(|| "no reason file".to_owned());
        dead += 1;
        rows.push((
            created,
            format!(
                "DLQ {} ({}) id={id} reason={}",
                rfc3339(created),
                local_hhmm(created),
                event_text(&reason, REASON_MAX)
            ),
        ));
    }

    rows.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
    let holds = pause::holds(root);
    let flags = sleep::flags(root, name);
    let mut out: Vec<String> = holds
        .iter()
        .map(|held| format!("HOLD {}", held.describe()))
        .chain(flags.iter().map(|rec| format!("ASLEEP {}", rec.describe())))
        .chain(rows.into_iter().map(|(_, line)| line))
        .collect();
    out.push(format!(
        "TOTAL unclaimed={unclaimed} stale={stale} dlq={dead}"
    ));
    Ok((out, skipped))
}

/// The stderr note of `cq list` when the claimed messages of `name` were
/// not checked for STALE.
fn skip_note(name: &str, why: Skipped) -> String {
    let why = match why {
        Skipped::Busy => format!(
            "the claim lock stayed held for {}s",
            CLAIM_LOCK_WAIT.as_secs()
        ),
        Skipped::NoLock => "the claim lock cannot be opened or locked".to_owned(),
    };
    format!("cq list: claimed messages not checked for {name}: {why}; run again")
}

/// Creation time from the ID, which `cq` generates.
pub(crate) fn created_of(id: &str) -> Timestamp {
    id_parts(id)
        .and_then(|(stamp, _)| timefmt::parse_id_stamp(stamp))
        .unwrap_or(Timestamp::UNIX_EPOCH)
}

/// `cq list --rejected`: one line per message that `name` rejected
/// (`REJECTED-IN`, from `rejected/<name>/`), and per message from `name`
/// that another session rejected (`REJECTED-OUT`, by the sender in the
/// file name), oldest first (by creation time), then a total. Never prints
/// bodies.
pub fn rejected(root: &Root, name: &str) -> Result<Vec<String>> {
    check_local(root, "--as", name)?;
    let mut rows: Vec<(Timestamp, String)> = Vec::new();
    let (mut rejected_in, mut rejected_out) = (0, 0);

    for by in rejecters(root) {
        let dir = root.rejected(&by);
        for id in fsutil::json_stems(&dir, is_valid_id) {
            let label = if by == name {
                "REJECTED-IN"
            } else if id_parts(&id).is_some_and(|(_, from)| from == name) {
                "REJECTED-OUT"
            } else {
                continue;
            };
            let Ok(bytes) = fsutil::read_with_retry(&message_file(&dir, &id)) else {
                continue;
            };
            let h = header(&bytes);
            let reason = fsutil::read_with_retry(&reason_file(&dir, &id))
                .ok()
                .and_then(|b| serde_json::from_slice::<Value>(&b).ok());
            let field = |k: &str| {
                reason
                    .as_ref()
                    .and_then(|v| v.get(k).and_then(Value::as_str).map(str::to_owned))
            };
            let created = created_of(&id);
            if by == name {
                rejected_in += 1;
            } else {
                rejected_out += 1;
            }
            rows.push((
                created,
                format!(
                    "{label} {} ({}) rejected={} by={by} from={} type={} id={id} subject={} reason={}",
                    rfc3339(created),
                    local_hhmm(created),
                    // Any session can write the reason file: print only a
                    // UTC time, in the form cq writes.
                    field("time")
                        .and_then(|t| parse_rfc3339_z(&t))
                        .map_or_else(|| "?".to_owned(), rfc3339),
                    h.from,
                    h.kind,
                    event_text(&h.subject, EVENT_SUBJECT_MAX),
                    event_text(
                        &field("reason").unwrap_or_else(|| "no reason file".to_owned()),
                        REASON_MAX
                    )
                ),
            ));
        }
    }

    rows.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
    let mut out: Vec<String> = rows.into_iter().map(|(_, line)| line).collect();
    out.push(format!(
        "TOTAL rejected_in={rejected_in} rejected_out={rejected_out}"
    ));
    Ok(out)
}

/// Every name with a directory under `rejected/`, sorted.
fn rejecters(root: &Root) -> Vec<String> {
    let Ok(rd) = fs::read_dir(root.path().join("rejected")) else {
        return Vec::new();
    };
    let mut out: Vec<String> = rd
        .filter_map(|e| e.ok())
        .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
        .filter_map(|e| e.file_name().into_string().ok())
        .filter(|n| is_valid_name(n))
        .collect();
    out.sort();
    out
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;

    const MIN: Duration = Duration::from_secs(60);

    struct Fixture {
        _dir: tempfile::TempDir,
        root: Root,
    }

    impl Fixture {
        fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            let root = Root::at(dir.path().to_path_buf());
            root.init().unwrap();
            root.ensure_session_dirs("worker-a").unwrap();
            Self { _dir: dir, root }
        }

        fn put(&self, dir: &Path, n: u32, age: Duration) -> String {
            let id = format!("20261028T0910{n:02}Z-lead-00{n:02}");
            let path = message_file(dir, &id);
            let body = format!(
                r#"{{"id":"{id}","from":"lead","to":"worker-a","type":"task","subject":"s{n}","body":"BODY"}}"#
            );
            fs::write(&path, body).unwrap();
            let f = fs::OpenOptions::new().write(true).open(&path).unwrap();
            f.set_modified(SystemTime::now() - age).unwrap();
            id
        }

        /// The STALE lines, and why claimed messages were skipped.
        fn stale_lines(&self, wait: Duration) -> (Vec<String>, Option<Skipped>) {
            let (lines, skipped) = list_waiting(&self.root, "worker-a", 60, wait).unwrap();
            let stale = lines
                .into_iter()
                .filter(|l| l.starts_with("STALE "))
                .collect();
            (stale, skipped)
        }
    }

    #[test]
    fn an_old_claim_is_stale_and_the_lock_is_not_created() {
        let fx = Fixture::new();
        let id = fx.put(&fx.root.processing("worker-a"), 1, 90 * MIN);
        fx.put(&fx.root.processing("worker-a"), 2, 10 * MIN);
        let (lines, skipped) = fx.stale_lines(CLAIM_LOCK_WAIT);
        assert_eq!(skipped, None);
        assert_eq!(lines.len(), 1);
        assert!(lines[0].contains(&format!("id={id}")), "{lines:?}");
        assert!(lines[0].contains(" age=90m "), "{lines:?}");
        assert!(!fx.root.claim_lock("worker-a").exists());
    }

    /// `cq claim` renames a file into `.processing/`, then sets its modified
    /// time, both under the claim lock. A list between the two must wait for
    /// the lock, not show a message sent long ago as STALE (#129).
    #[test]
    fn a_claim_in_progress_is_not_stale() {
        let fx = Fixture::new();
        let processing = fx.root.processing("worker-a");
        let lock = fsutil::open_lock_file(&fx.root.claim_lock("worker-a")).unwrap();
        lock.lock().unwrap();
        // Renamed, not yet touched: it still has the time it was sent.
        let id = fx.put(&processing, 1, 90 * MIN);
        std::thread::scope(|s| {
            // A wait far longer than the sleep, so a slow machine cannot end
            // it before the touch.
            let listing = s.spawn(|| fx.stale_lines(Duration::from_secs(120)));
            std::thread::sleep(Duration::from_millis(300));
            assert!(!listing.is_finished(), "the list waits for the claim lock");
            fsutil::touch(&message_file(&processing, &id)).unwrap();
            lock.unlock().unwrap();
            assert_eq!(listing.join().unwrap(), (Vec::new(), None));
        });
    }

    /// A claim lock held for longer than `CLAIM_LOCK_WAIT` skips the claimed
    /// messages; unclaimed messages are still listed.
    #[test]
    fn a_claim_lock_held_too_long_skips_the_claimed_messages() {
        let fx = Fixture::new();
        let lock = fsutil::open_lock_file(&fx.root.claim_lock("worker-a")).unwrap();
        lock.lock().unwrap();
        fx.put(&fx.root.inbox("worker-a"), 1, 5 * MIN);
        for n in 2..6 {
            fx.put(&fx.root.processing("worker-a"), n, 90 * MIN);
        }
        let started = std::time::Instant::now();
        let (lines, skipped) = list_waiting(&fx.root, "worker-a", 60, CLAIM_LOCK_WAIT).unwrap();
        // One wait for the folder, not one per message. Loose, for a loaded
        // machine.
        assert!(
            started.elapsed() < 3 * CLAIM_LOCK_WAIT,
            "{:?}",
            started.elapsed()
        );
        lock.unlock().unwrap();
        assert_eq!(skipped, Some(Skipped::Busy));
        assert_eq!(lines.last().unwrap(), "TOTAL unclaimed=1 stale=0 dlq=0");
        assert_eq!(
            skip_note("worker-a", Skipped::Busy),
            "cq list: claimed messages not checked for worker-a: the claim lock stayed held for 1s; run again"
        );
    }

    /// A claim lock that exists but cannot be opened is not "no claim": the
    /// old claimed message is skipped with a note, not listed or dropped
    /// silently. The lock is never created. Windows: a directory cannot be
    /// opened as a file.
    #[cfg(windows)]
    #[test]
    fn a_claim_lock_that_cannot_be_opened_skips_with_a_note() {
        let fx = Fixture::new();
        let lock = fx.root.claim_lock("worker-a");
        fs::create_dir(&lock).unwrap();
        assert!(fs::File::open(&lock).is_err());
        fx.put(&fx.root.processing("worker-a"), 1, 90 * MIN);
        assert_eq!(
            fx.stale_lines(CLAIM_LOCK_WAIT),
            (Vec::new(), Some(Skipped::NoLock))
        );
        assert!(lock.is_dir());
        assert_eq!(
            skip_note("worker-a", Skipped::NoLock),
            "cq list: claimed messages not checked for worker-a: the claim lock cannot be opened or locked; run again"
        );
    }
}
