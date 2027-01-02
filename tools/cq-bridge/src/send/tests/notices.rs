//! What a session hears of its message (section 15.3).

use cq::bridge::fixtures::control_out;

use super::*;

/// The Mac has refused the first entry, and its notice is still to come.
fn refused() -> Pc {
    let pc = Pc::new();
    pc.put(&entry(1));
    let request = pc.next().unwrap();
    let receipt = a_receipt(&id(1), Outcome::Refused, Some(Code::NoRule));
    pc.answer(&request, &receipt);
    pc.is(&id(1), State::Refused, Some(Code::NoRule));
    pc
}

#[test]
fn a_session_hears_what_was_not_delivered() {
    let pc = refused();
    pc.look();
    pc.look();
    let notices = pc.notices();
    assert_eq!(notices.len(), 1);
    let notice = &notices[0];
    assert_eq!((&*notice.from, &*notice.to), ("cq-bridge", "queue-admin"));
    assert_eq!((notice.kind, notice.hops), (MsgType::Info, 0));
    assert_eq!(notice.subject, "Not delivered: Task 1");
    assert_eq!(notice.from_session_id, None);
    let expected = format!(
        "Your task to mac-admin, ID 20261231T101500Z-queue-admin-0001\n\
         Computer: mac\n\
         State: refused, code no-rule\n\
         Transfer: {}\n\n\
         The other session did not get it.\n\
         To see more: cq list --as queue-admin --outgoing --all\n",
        id(1)
    );
    assert_eq!(notice.body, expected);
    assert!(pc.entry(&id(1)).noticed);
}

#[test]
fn the_notice_says_what_is_not_known_and_never_has_the_body() {
    let mut pc = Pc::new();
    pc.put(&entry(1));
    pc.next().unwrap();
    pc.put(&control_out());
    pc.next().unwrap();
    pc.after(DAY);
    pc.look();
    let notices = pc.notices();
    let find = |subject: &str| {
        let found = notices.iter().find(|n| n.subject == subject);
        found.unwrap_or_else(|| panic!("{notices:?}"))
    };
    let unclear = find("Delivery unclear: Task 1");
    assert!(
        unclear.body.contains("State: unclear\n"),
        "{}",
        unclear.body
    );
    assert!(
        unclear
            .body
            .contains("Do not send it again without asking.")
    );
    let command = find("Delivery unclear: stop mac-builder");
    assert!(
        command
            .body
            .starts_with("Your command stop for mac-builder\n")
    );
    assert!(
        command
            .body
            .contains("may have done it. Do not send it again without asking.\n")
    );
    assert!(command.body.contains("To see more: cq remote show mac\n"));
    assert_eq!(notices.len(), 2);
    assert!(notices.iter().all(|n| !n.body.contains("Please review")));
}

#[test]
fn a_subject_cannot_make_another_line() {
    let mut pc = Pc::new();
    let mut entry = entry(1);
    change(&mut entry, |m| {
        m.subject = format!("a\u{2028}b {}", "x".repeat(400))
    });
    pc.put(&entry);
    pc.after(2 * DAY);
    pc.look();
    let subject = &pc.notices()[0].subject;
    assert!(subject.chars().count() <= 220, "{subject}");
    assert!(!subject.chars().any(message::breaks_line), "{subject:?}");
}

/// After a crash between the notice and the note of it, it comes twice: that
/// is better than never.
#[test]
fn a_bridge_that_ends_at_any_step_still_gives_the_notice() {
    for (step, count) in [("send.notice", 2), ("send.noticed", 1)] {
        let mut pc = refused();
        let disk = Disk::watch();
        assert!(disk.crash_after(step, || pc.look()).is_none());
        disk.power_cut();
        pc.restart();
        pc.look();
        assert_eq!(pc.notices().len(), count, "{step}");
        assert!(pc.entry(&id(1)).noticed);
        pc.restart();
        pc.look();
        assert_eq!(pc.notices().len(), count, "{step}");
    }
}

/// The same for the state that the notice is about.
#[test]
fn a_bridge_that_ends_while_an_entry_expires_goes_on() {
    for step in ["send.changed", "send.moved", "send.notice", "send.noticed"] {
        let mut pc = Pc::new();
        pc.put(&entry(1));
        pc.after(2 * DAY);
        let disk = Disk::watch();
        assert!(disk.crash_after(step, || pc.look()).is_none(), "{step}");
        disk.power_cut();
        pc.restart();
        pc.look();
        pc.is(&id(1), State::Expired, None);
        let count = if step == "send.notice" { 2 } else { 1 };
        assert_eq!(pc.notices().len(), count, "{step}");
    }
}

/// Only the note fails: the session has the notice, and gets no second one.
#[test]
fn a_note_that_cannot_be_written_makes_no_second_notice() {
    let mut pc = refused();
    let disk = Disk::watch();
    fail_the_note(&disk, &pc, Folder::Sent);
    pc.look();
    drop(disk);
    assert_eq!(pc.notices().len(), 1);
    assert!(!pc.entry(&id(1)).noticed);
    let log = pc.log();
    assert!(
        log[0].starts_with("outbox failed computer=mac problem="),
        "{log:?}"
    );
    pc.after(61);
    pc.look();
    assert_eq!(pc.notices().len(), 1);
    assert!(pc.entry(&id(1)).noticed);
}

#[test]
fn a_notice_that_a_limit_stops_comes_later() {
    let mut pc = refused();
    fsutil::durable_dir(&pc.root.inbox("queue-admin")).unwrap();
    let full: Vec<_> = (0..message::RATE_LIMIT)
        .map(|n| {
            let mut message = pc.sender.notice(&entry(2), pc.now);
            message.id = format!("20261231T101600Z-cq-bridge-{n:04x}");
            let path = message_file(&pc.root.inbox("queue-admin"), &message.id);
            fs::write(&path, send::file_bytes(&message)).unwrap();
            path
        })
        .collect();
    pc.look();
    assert_eq!(pc.notices().len(), full.len());
    assert!(!pc.entry(&id(1)).noticed);
    full.iter().for_each(|path| fs::remove_file(path).unwrap());
    // Not at each look.
    pc.after(1);
    pc.look();
    assert!(pc.notices().is_empty());
    pc.after(60);
    pc.look();
    assert_eq!(pc.notices().len(), 1);
    assert!(pc.log().is_empty(), "{:?}", pc.log());
}

/// The limits are counted once for a look, and its own notices count too.
#[test]
fn the_notices_of_one_look_stay_within_the_limit() {
    let mut pc = Pc::new();
    let limit = u32::try_from(message::RATE_LIMIT).unwrap();
    for n in 1..=limit + 2 {
        pc.put(&entry(n));
    }
    pc.after(2 * DAY);
    pc.look();
    assert_eq!(pc.notices().len(), message::RATE_LIMIT);
}

#[test]
fn a_notice_replaces_no_message() {
    let mut pc = refused();
    fn taken(from: &str, now: Timestamp) -> String {
        let id = send::new_id(from, now);
        format!("{}0001", &id[..id.len() - 4])
    }
    pc.sender.new_id = taken;
    let first = pc.sender.notice(&entry(2), pc.now);
    pc.sender.publish(first.clone(), pc.now).unwrap();
    // The same ID again: then it takes the one of `taken`.
    pc.sender.publish(first, pc.now).unwrap();
    assert_eq!(pc.notices().len(), 2);
    let ids = pc.notices().into_iter().map(|n| n.id);
    assert_eq!(ids.filter(|id| id.ends_with("-0001")).count(), 1);
}
