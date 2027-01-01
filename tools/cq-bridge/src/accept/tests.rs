use std::collections::VecDeque;
use std::io;
use std::path::PathBuf;

use cq::bridge::aliases::{AliasList, State};
use cq::bridge::history::History;
use cq::faults::{Disk, Step};
use cq::fsutil;
use cq::message::MsgType;

use super::*;
use crate::aliases::tests::{fill_history, with_new_sessions};
use crate::change::tests::rights;
use crate::change::{self, Change, Removal};
use crate::fixtures::{COPY, ROOT, Setup, as_accepted, edit, example};
use crate::init;
use crate::rules::computer_name;

const FP: &str =
    "SHA256:6342-E78E-BCBC-30A5-F9F7-AB86-91BE-C794-3069-4973-7177-B54F-BF93-27D0-0349-DE2F";
const FP2: &str =
    "SHA256:0333-A932-52A5-DAC8-20A4-B8F3-D13B-E337-E9DE-4891-636F-E00C-570F-2316-CFE9-AA34";

/// The owner, who types these answers in this order.
#[derive(Default)]
struct Owner {
    away: bool,
    answers: VecDeque<String>,
    shown: String,
    /// What happens while the owner reads.
    meanwhile: Option<Box<dyn FnOnce()>>,
}

fn typing(answers: &[&str]) -> Owner {
    Owner {
        answers: answers.iter().map(|a| format!("{a}\r\n")).collect(),
        ..Owner::default()
    }
}

impl Terminal for Owner {
    fn is_there(&self) -> bool {
        !self.away
    }

    fn show(&mut self, text: &str) -> io::Result<()> {
        self.shown.push_str(text);
        Ok(())
    }

    fn read_line(&mut self) -> io::Result<String> {
        assert!(!self.away, "waits for input without a terminal");
        if let Some(meanwhile) = self.meanwhile.take() {
            meanwhile();
        }
        Ok(self.answers.pop_front().unwrap_or_default())
    }
}

/// With a key of this computer, and no rules file but `text`.
fn with_key(text: impl Fn(&Setup) -> String) -> Setup {
    let setup = Setup::new();
    init::run(&setup.settings(), &setup.init()).unwrap();
    setup.write_edited(&text(&setup));
    setup
}

/// The example is accepted, and `cq` knows it.
fn published() -> Setup {
    let setup = with_key(Setup::pc);
    setup.write_accepted(&setup.pc());
    setup.update().unwrap();
    setup
}

fn run_by(setup: &Setup, owner: &mut Owner) -> Result<String> {
    run(&setup.settings(), Some(&setup.root()), owner)
}

/// What it prints, and what the owner saw.
fn accept(setup: &Setup, answers: &[&str]) -> (String, String) {
    let mut owner = typing(answers);
    let out = run_by(setup, &mut owner);
    let out = out.unwrap_or_else(|e| panic!("{e:?} after\n{}", owner.shown));
    assert!(
        owner.answers.is_empty(),
        "more questions than\n{}",
        owner.shown
    );
    (out, owner.shown)
}

fn refused(setup: &Setup, owner: &mut Owner) -> CqError {
    let before = setup.content();
    let e = run_by(setup, owner).expect_err("refused");
    assert!(setup.content() == before, "{e:?} changed something");
    e
}

/// Nothing waits, `cq` has what is in force, and all of `bridge.toml` is.
fn assert_all_in_force(setup: &Setup) {
    let files = setup.read();
    assert_eq!(check::waiting(&files), 0);
    let in_force = files.in_force.expect("something is in force");
    let accepted = setup.read_accepted();
    assert_eq!(rights(&in_force), rights(&accepted));
    assert_eq!(
        files.edited.unwrap().sessions.len(),
        accepted.sessions.len()
    );
    let root = Root::at(in_force.queue_root.path.clone());
    let list = AliasList::read(&Bridge::of(&root)).unwrap();
    for (alias, s) in &accepted.sessions {
        let listed = &list.aliases[alias];
        assert_eq!(
            (listed.state, &listed.registration),
            (State::Active, &s.registration)
        );
    }
    let active = list.aliases.values().filter(|a| a.state == State::Active);
    assert_eq!(active.count(), accepted.sessions.len());
    let history = History::usable(&Bridge::of(&root)).unwrap().unwrap();
    assert_eq!(history.accepted, accepted.stamp);
    assert!(!accepted.uncompared);
}

fn ids(rules: &Rules) -> Vec<Registration> {
    let computers = rules.computers.values().map(|c| &c.registration);
    let all = computers.chain(rules.sessions.values().map(|s| &s.registration));
    all.map(|r| r.clone().expect("registered")).collect()
}

/// A second queue on this computer.
fn second_root(setup: &Setup) -> PathBuf {
    let root = setup.root().with_file_name("queue2");
    Root::at(root.clone()).init().unwrap();
    root
}

fn pc_in(root: &Path) -> String {
    example("pc", &root.display().to_string().replace('\\', "/"))
}

#[test]
fn the_owner_reads_everything_and_accepts_it() {
    let setup = with_key(|setup| {
        let text = setup.pc();
        let start = text.split("[sessions.mac-builder]").next().unwrap();
        format!(
            "{start}[[allow]]\nfrom = \"mac-admin\"\nto = \"queue-admin\"\ntypes = [\"task\"]\n\n\
             [[allow]]\nfrom = \"queue-admin\"\nto = \"mac-admin\"\ntypes = [\"info\"]\n"
        )
    });
    let (out, shown) = accept(&setup, &["mac", "accept"]);
    let root = setup.root().display().to_string().replace('\\', "/");
    assert_eq!(
        shown.replace(&root, "ROOT"),
        "8 changes wait for you.

1. NEW SETTING: this computer has the name pc

2. NEW SETTING: the queue root is ROOT

3. NEW SETTING: listens on 192.168.1.10

4. NEW SETTING: listens on port 47810

5. NEW COMPUTER mac
     Address:      192.168.1.20 port 47810
     Fingerprint:  SHA256:6342-E78E-BCBC-30A5-F9F7-AB86-91BE-C794-
                          3069-4973-7177-B54F-BF93-27D0-0349-DE2F
   On mac, run: cq-bridge fingerprint
   Compare all 16 groups. If one group differs, press Ctrl+C.

6. NEW SESSION mac-admin, the session \"admin\" on mac

7. NEW RULE: mac-admin may send tasks to queue-admin.
   Anyone who controls mac can use this rule, because the session name is only what mac claims.

8. NEW RULE: queue-admin may send info messages to mac-admin.

Notes:
- queue-admin: may not send results to mac-admin, so it cannot answer its tasks.
- queue-admin: remote sessions have a rule for it, and [scopes] has no note about its queue scope.

Did you compare the fingerprint of mac? Type mac to go on: Type accept to accept all 8 changes: "
    );
    assert_eq!(
        out,
        "8 changes are accepted.\nIn force now. A running bridge uses it at once.\n"
    );
    assert_all_in_force(&setup);
    let first = setup.read_accepted();
    assert_eq!(first.stamp.as_ref().unwrap().revision, 1);
    let [computer, session] = &ids(&first)[..] else {
        panic!("one computer and one session");
    };
    assert_eq!(session.computer(), *computer);

    // A second time there is nothing to ask.
    let (out, shown) = accept(&setup, &[]);
    assert_eq!(
        (out.as_str(), shown.as_str()),
        ("Nothing waits for you.\n", "")
    );
    assert_eq!(setup.read_accepted(), first);
}

/// A change of an accepted copy keeps its `id` and every registration.
#[test]
fn what_is_accepted_already_is_not_asked_again() {
    let setup = published();
    let before = setup.read_accepted();
    let text = edit(
        &setup.pc(),
        "[sessions.mac-builder]\ncomputer = \"mac\"\nremote_name = \"builder\"",
        "[sessions.mac-helper]\ncomputer = \"mac\"\nremote_name = \"helper\"",
    );
    let text = text.replace("\"mac-builder\"", "\"mac-helper\"");
    setup.write_edited(&text);
    let (_, shown) = accept(&setup, &["accept"]);
    assert!(
        shown.starts_with("3 changes wait for you.\n\n1. NEW SESSION mac-helper, "),
        "{shown}"
    );
    assert!(
        shown.contains("\nRemoved, and in force already:\n- the session mac-builder (\"builder\" on mac) is removed.\n- queue-admin may no longer put mac-builder to sleep.\n- queue-admin may no longer wake mac-builder.\n"),
        "{shown}"
    );
    assert_all_in_force(&setup);
    let now = setup.read_accepted();
    assert_eq!(now.stamp.as_ref().unwrap().id.as_str(), COPY);
    assert_eq!(ids(&now)[..2], ids(&before)[..2]);
    assert_eq!(now.computers, before.computers);
    assert!(!ids(&before).contains(&ids(&now)[2]));
}

#[test]
fn a_new_key_or_address_shows_every_rule_of_the_computer() {
    let setup = published();
    let before = setup.read_accepted();
    let text = edit(
        &setup.pc(),
        &format!("\"{FP}\""),
        &format!("\"{FP}\", \"{FP2}\""),
    );
    let text = edit(
        &text,
        "[\"192.168.1.20\"]",
        "[\"192.168.1.20\", \"192.168.1.21\"]",
    );
    setup.write_edited(&text);
    let (_, shown) = accept(&setup, &["mac", "accept"]);
    for part in [
        "2 changes wait for you.\n\n1. NEW ADDRESS of mac: 192.168.1.21\n\n2. NEW FINGERPRINT of mac\n     Fingerprint:  SHA256:0333-",
        "\nEvery rule of mac. They all count for its new fingerprint or address too:\n\
         - mac-admin may send tasks and results to queue-admin.\n\
         - queue-admin may send tasks and results to mac-admin.\n\
         - mac-admin may pause the queue of pc.\n\
         - mac-admin may resume the queue of pc.\n\
         - queue-admin may put mac-builder to sleep.\n\
         - queue-admin may wake mac-builder.\n",
        "- mac: has two fingerprints, which is only for a key change.\n",
    ] {
        assert!(shown.contains(part), "{part} in {shown}");
    }
    assert_all_in_force(&setup);
    assert_eq!(ids(&setup.read_accepted()), ids(&before));
}

/// Each new fingerprint asks for itself.
#[test]
fn two_new_fingerprints_are_two_questions() {
    let setup = with_key(|setup| {
        let limits = "limits = { max_waiting = 900 }\nallow_from = [\"10.1.2.0/28\"]";
        edit(
            &setup.pc(),
            &format!("[\"{FP}\"]"),
            &format!("[\"{FP}\", \"{FP2}\"]\n{limits}"),
        )
    });
    let e = refused(&setup, &mut typing(&["mac", "accept"]));
    assert_eq!(e.message, "you did not type mac. Nothing was changed.");
    let (_, shown) = accept(&setup, &["mac", "mac", "accept"]);
    for part in [
        "     May connect from 10.1.2.0/28\n",
        "     Limits:       expire_hours = 24, max_waiting = 900, messages_per_hour = 120\n",
        "fingerprint of mac that starts with SHA256:6342? Type mac",
        "fingerprint of mac that starts with SHA256:0333? Type mac",
    ] {
        assert!(shown.contains(part), "{part} in {shown}");
    }
    assert_all_in_force(&setup);
}

#[test]
fn without_a_terminal_it_reads_and_changes_nothing() {
    let setup = with_key(Setup::pc);
    let mut owner = typing(&["mac", "accept"]);
    owner.away = true;
    let e = refused(&setup, &mut owner);
    assert_eq!(e.code, exit::REFUSED);
    assert!(e.message.contains("needs a terminal"), "{e}");
    // Before it looks at the files.
    std::fs::write(setup.settings().join("bridge.toml"), "x").unwrap();
    assert_eq!(refused(&setup, &mut owner).code, exit::REFUSED);
    assert_eq!(owner.shown, "");
}

#[test]
fn any_other_answer_changes_nothing() {
    let setup = with_key(Setup::pc);
    for answers in [
        &[][..],
        &["", "accept"],
        &["yes", "accept"],
        &["accept"],
        &["MAC", "accept"],
        &["mac"],
        &["mac", ""],
        &["mac", "y"],
        &["mac", "Accept"],
        &["mac", "mac"],
    ] {
        let e = refused(&setup, &mut typing(answers));
        assert_eq!(e.code, exit::REFUSED, "{answers:?}");
        assert!(
            e.message.starts_with("you did not type"),
            "{answers:?}: {e}"
        );
    }
}

#[test]
fn a_file_that_changes_while_the_owner_reads_is_not_accepted() {
    fn settings(setup: &Setup) -> PathBuf {
        setup.settings().join("bridge.toml")
    }
    type Change = fn(&Setup) -> (PathBuf, String);
    let changes: [(&str, Change); 5] = [
        ("one more right", |s| {
            (
                settings(s),
                edit(&s.pc(), "\"192.168.1.20\"", "\"192.168.1.66\""),
            )
        }),
        ("only a comment", |s| {
            (settings(s), format!("{}# x\n", s.pc()))
        }),
        ("not valid any more", |s| (settings(s), "x".to_owned())),
        ("an accepted copy", |s| {
            (s.accepted_path(), as_accepted(&s.pc()))
        }),
        ("the queue of another folder", |s| {
            let history = History {
                accepted: Some(Stamp::first().unwrap()),
                ..History::default()
            };
            let text = serde_json::to_string(&history).unwrap();
            (s.bridge().names(), text)
        }),
    ];
    for (what, change) in changes {
        let setup = with_key(Setup::pc);
        setup.bridge().make_durable(&[]).unwrap();
        let (path, text) = change(&setup);
        let mut owner = typing(&["mac", "accept"]);
        let there = path.clone();
        owner.meanwhile = Some(Box::new(move || std::fs::write(there, text).unwrap()));
        let e = run_by(&setup, &mut owner).expect_err(what);
        assert_eq!(e.code, exit::REFUSED, "{what}: {e:?}");
        assert_eq!(
            e.message,
            "the files changed while you were reading. Nothing was accepted. Run accept again",
            "{what}"
        );
        assert!(
            what == "an accepted copy" || !setup.accepted_path().exists(),
            "{what}"
        );
        assert!(!setup.bridge().remotes().exists(), "{what}");
    }
}

#[test]
fn what_it_needs_is_there_first() {
    let setup = with_key(Setup::pc);
    setup.write_edited(&format!("{}\nbad\n", setup.pc()));
    let e = refused(&setup, &mut typing(&[]));
    assert_eq!(e.code, exit::INVALID);
    assert!(
        e.message.starts_with("bridge.toml has an error in line "),
        "{e}"
    );

    setup.write_edited(&setup.pc());
    let key = setup.settings().join("keys/bridge.pem");
    setup.open_up(&key);
    assert_eq!(refused(&setup, &mut typing(&[])).code, exit::REFUSED);
    std::fs::remove_file(&key).unwrap();
    let e = refused(&setup, &mut typing(&[]));
    assert_eq!(e.code, exit::INVALID, "{e:?}");
    assert!(e.message.contains("cq-bridge key new"), "{e}");
}

/// Text from a file cannot end a line, hide, turn around or look like
/// another text.
#[test]
fn text_from_a_file_shows_what_it_is() {
    for (text, shown) in [
        ("C:/Users/Zoë/cq-data", "C:/Users/Zoë/cq-data"),
        ("a\nb\r\x1b[2J\x07", "a\\u{a}b\\u{d}\\u{1b}[2J\\u{7}"),
        ("\u{9b}2J", "\\u{9b}2J"),
        (
            "a\u{202e}b\u{2066}c\u{200f}",
            "a\\u{202e}b\\u{2066}c\\u{200f}",
        ),
        ("a\u{200b}\u{3164}\u{ad}", "a\\u{200b}\\u{3164}\\u{ad}"),
        ("e\u{301} \u{a0}", "e\\u{301} \\u{a0}"),
        ("d\u{430}ta \u{5d0}", "d\\u{430}ta \\u{5d0}"),
        ("a   b", "a \\u{20} b"),
        ("\u{d7}\u{2028}", "\\u{d7}\\u{2028}"),
        // Latin letters without an accent that look like l, f, i, | and !.
        ("\u{131}\u{17f}\u{196}", "\\u{131}\\u{17f}\\u{196}"),
        ("\u{1c0}\u{1c3}\u{1c9}", "\\u{1c0}\\u{1c3}\\u{1c9}"),
        (
            "\u{138}\u{18d}\u{21d}\u{237}",
            "\\u{138}\\u{18d}\\u{21d}\\u{237}",
        ),
        ("\u{132}\u{133}", "\\u{132}\\u{133}"),
        ("Łódź, ſ", "Łódź, \\u{17f}"),
        ("Großmann Ørsted ơ ǎ ș ȳ", "Großmann Ørsted ơ ǎ ș ȳ"),
    ] {
        assert_eq!(plain(text), shown, "{text:?}");
    }
}

/// The folder is real, and its name is meant to fool the owner.
#[test]
fn a_queue_root_cannot_change_what_the_owner_sees() {
    let setup = with_key(Setup::pc);
    let root = setup.root().with_file_name("q\u{202e}1     2. NEW");
    Root::at(root.clone()).init().unwrap();
    setup.write_edited(&pc_in(&root));
    let (_, shown) = accept(&setup, &["mac", "accept"]);
    assert!(
        shown.contains("/q\\u{202e}1 \\u{20} \\u{20} 2. NEW\n"),
        "{shown}"
    );
    assert!(
        shown
            .chars()
            .all(|c| c == '\n' || !c.is_control() && c != '\u{202e}')
    );
    assert_all_in_force(&setup);
}

fn as_second_folder(setup: &Setup) -> String {
    let second = std::fs::read_to_string(setup.accepted_path()).unwrap();
    let second = second.replace(COPY, &"e".repeat(32));
    setup.write_accepted_raw(&second);
    second
}

#[test]
fn a_queue_of_another_settings_folder_is_taken_over_only_by_the_owner() {
    let setup = published();
    let first = std::fs::read_to_string(setup.accepted_path()).unwrap();
    as_second_folder(&setup);
    assert!(setup.read().in_force.is_none());

    // Both files have the same content, and still it waits.
    assert_eq!(refused(&setup, &mut typing(&["y"])).code, exit::REFUSED);
    let (_, shown) = accept(&setup, &["mac", "accept"]);
    assert!(
        shown.starts_with(
            "14 changes wait for you.\n\n1. TAKE OVER THE QUEUE: another settings folder manages it"
        ),
        "{shown}"
    );
    assert!(
        shown.ends_with("Type accept to accept all 14 changes: "),
        "{shown}"
    );
    assert_all_in_force(&setup);
    let second = setup.read_accepted().stamp.unwrap();
    assert_eq!((second.id.as_str(), second.revision), (&*"e".repeat(32), 2));

    // The second one removes mac. Then the first one takes the queue back:
    // mac was removed, so the owner compares it again.
    let second = std::fs::read_to_string(setup.accepted_path()).unwrap();
    setup.write_edited(
        pc_in(&setup.root())
            .split("[computers.mac]")
            .next()
            .unwrap(),
    );
    setup.update().unwrap();
    let old = ids(&{
        setup.write_accepted_raw(&first);
        setup.read_accepted()
    });
    setup.write_edited(&setup.pc());
    let e = setup.update().err().expect("not followed");
    assert_eq!(e.code, exit::REFUSED);
    let (_, shown) = accept(&setup, &["mac", "accept"]);
    assert!(shown.contains("\n6. NEW COMPUTER mac\n"), "{shown}");
    assert_all_in_force(&setup);
    let accepted = setup.read_accepted();
    assert_eq!(accepted.stamp.as_ref().unwrap().id.as_str(), COPY);
    assert!(ids(&accepted).iter().all(|id| !old.contains(id)));

    // And nothing is in force in the second one now.
    setup.write_accepted_raw(&second);
    assert!(setup.read().in_force.is_none());
}

/// Everything is new then: the `id`, every registration, every question.
#[test]
fn it_starts_from_an_empty_copy_when_the_accepted_one_is_no_good() {
    type Spoil = fn(&Setup);
    let cases: [(&str, bool, Spoil); 3] = [
        ("1. TAKE OVER THE QUEUE", true, |s| {
            std::fs::remove_file(s.accepted_path()).unwrap();
        }),
        ("The accepted copy cannot be used (line 1: ", true, |s| {
            s.write_accepted_raw("\u{1b}[2J = ");
        }),
        ("The accepted copy is out of date, ", false, |s| {
            let old = std::fs::read_to_string(s.accepted_path()).unwrap();
            s.write_edited(&edit(
                &s.pc(),
                "\"task\", \"result\"]\n\n[[control]]",
                "\"task\"]\n\n[[control]]",
            ));
            s.update().unwrap();
            s.write_edited(&s.pc());
            s.write_accepted_raw(&old);
        }),
    ];
    for (text, takes_over, spoil) in cases {
        let setup = published();
        let old = ids(&setup.read_accepted());
        spoil(&setup);
        assert!(setup.read().in_force.is_none(), "{text}");
        let (_, shown) = accept(&setup, &["mac", "accept"]);
        assert!(shown.contains(text), "{text} in {shown}");
        assert_eq!(shown.contains("TAKE OVER"), takes_over, "{shown}");
        assert!(shown.contains("NEW COMPUTER mac\n"), "{shown}");
        assert!(!shown.contains('\u{1b}'), "{shown}");
        assert_all_in_force(&setup);
        let now = setup.read_accepted();
        let stamp = now.stamp.as_ref().unwrap();
        assert_eq!(stamp.revision, 1);
        assert_ne!(stamp.id.as_str(), COPY);
        assert!(ids(&now).iter().all(|id| !old.contains(id)), "{text}");
        let history = setup.history();
        assert!(old.iter().all(|id| history.is_removed(id)), "{text}");
    }
}

#[test]
fn a_new_queue_root_leaves_nothing_active_in_the_old_one() {
    let setup = published();
    let before = setup.read_accepted();
    let root = second_root(&setup);
    setup.write_edited(&pc_in(&root));
    let (out, shown) = accept(&setup, &["accept"]);
    assert!(
        shown.starts_with("1 change waits for you.\n\n1. NEW SETTING: the queue root is "),
        "{shown}"
    );
    assert!(
        shown.contains("\n   In the old queue root, every remote session is marked as removed.\n"),
        "{shown}"
    );
    assert!(
        out.contains("If a bridge runs, restart it: until then nothing is in force.\n"),
        "{out}"
    );
    assert_all_in_force(&setup);
    assert_eq!(ids(&setup.read_accepted()), ids(&before));

    let old = setup.list();
    assert!(old.aliases.values().all(|a| a.state == State::Removed));
    assert!(old.computers.values().all(|c| c.state == State::Removed));
    assert!(old.outgoing.is_empty() && old.outgoing_control.is_empty());
    assert!(old.reserved.contains(&"mac-admin".to_owned()));
    assert!(ids(&before).iter().all(|id| setup.history().is_removed(id)));

    // Back again: there, all of it was removed.
    setup.write_edited(&setup.pc());
    let (_, shown) = accept(&setup, &["mac", "accept"]);
    assert!(!shown.contains("TAKE OVER"), "{shown}");
    assert_all_in_force(&setup);
}

/// The way out for more computers that the error of a full history names. What
/// is removed there stays out when the move ends early and the list is lost.
#[test]
fn a_queue_root_with_a_full_history_can_be_left() {
    for ends_early in [false, true] {
        let setup = published();
        let before = ids(&setup.read_accepted());
        let full = fill_history(&setup);
        setup.write_edited(&pc_in(&second_root(&setup)));
        if ends_early {
            let disk = Disk::watch();
            let run = || run_by(&setup, &mut typing(&["accept"]));
            assert!(disk.crash_after("leave.list", run).is_none());
            std::fs::remove_file(setup.bridge().remotes()).unwrap();
            setup.write_edited(&setup.pc());
            let in_force = setup.read().in_force;
            assert!(in_force.is_none_or(|r| r.computers.is_empty()));
        } else {
            accept(&setup, &["accept"]);
            assert_all_in_force(&setup);
            let old = setup.list();
            assert!(old.aliases.values().all(|a| a.state == State::Removed));
            assert!(old.computers.values().all(|c| c.state == State::Removed));
        }
        let history = setup.history();
        assert!(history.reserved == full.reserved);
        assert!(before.iter().all(|id| history.removed.contains_key(id)));
    }
}

/// The accepted copy has new sessions that did not fit there. The error of
/// the move has a way out.
#[test]
fn a_full_queue_root_can_be_left_after_new_sessions_did_not_fit() {
    let setup = published();
    let before = ids(&setup.read_accepted());
    fill_history(&setup);
    setup.write_edited(&with_new_sessions(&setup.pc()));
    let e = run_by(&setup, &mut typing(&["accept"])).unwrap_err();
    assert!(e.message.contains("New here are: mac-new0"), "{e}");
    assert!(setup.read_accepted().sessions.contains_key("mac-new0"));

    let moved = with_new_sessions(&pc_in(&second_root(&setup)));
    setup.write_edited(&moved);
    let e = run_by(&setup, &mut typing(&["accept"])).unwrap_err();
    for part in ["names.json: it is full", "Nothing was accepted. Put the"] {
        assert!(e.message.contains(part), "{part}: {e}");
    }

    setup.write_edited(&setup.pc());
    accept(&setup, &[]);
    setup.write_edited(&moved);
    accept(&setup, &["accept"]);
    let in_force = setup.read().in_force.unwrap();
    assert!(in_force.is_alias("mac-new0"));
    let history = setup.history();
    assert!(before.iter().all(|id| history.is_removed(id)));
}

/// The list there is lost or damaged, and the history is not. What was
/// accepted is marked as removed all the same, for when the move ends early
/// and the old text comes back.
#[test]
fn an_old_queue_root_without_its_list_is_left_with_everything_removed() {
    for (step, damaged) in [
        ("leave.history", false),
        ("leave.history", true),
        ("leave.list", false),
        ("leave.list", true),
    ] {
        let setup = published();
        let before = ids(&setup.read_accepted());
        setup.write_edited(&pc_in(&second_root(&setup)));
        let list = setup.bridge().remotes();
        if damaged {
            std::fs::write(&list, "{").unwrap();
        } else {
            std::fs::remove_file(&list).unwrap();
        }
        let disk = Disk::watch();
        let ended = disk.crash_after(step, || run_by(&setup, &mut typing(&["accept"])));
        assert!(ended.is_none(), "{step}: {ended:?}");
        disk.power_cut();

        setup.write_edited(&setup.pc());
        let in_force = setup.read().in_force.unwrap();
        assert!(in_force.computers.is_empty(), "{step}, {damaged}");
        let (_, shown) = accept(&setup, &["mac", "accept"]);
        for new in ["NEW COMPUTER mac\n", "NEW SESSION mac-admin, "] {
            assert!(shown.contains(new), "{shown}");
        }
        assert_all_in_force(&setup);
        let now = ids(&setup.read_accepted());
        assert!(now.iter().all(|id| !before.contains(id)));
    }
}

/// The first run ended before it could say so.
#[test]
fn a_second_accept_after_a_move_says_that_a_bridge_needs_a_restart() {
    for takes_over in [false, true] {
        let setup = published();
        let root = second_root(&setup);
        if takes_over {
            another_manager(&root);
        }
        setup.write_edited(&pc_in(&root));
        let answers: &[&str] = if takes_over {
            &["mac", "accept"]
        } else {
            &["accept"]
        };
        let disk = Disk::watch();
        let ended = disk.crash_after("accept.saved", || run_by(&setup, &mut typing(answers)));
        assert!(ended.is_none(), "{ended:?}");
        let (out, _) = accept(&setup, if takes_over { answers } else { &[] });
        assert!(
            out.contains("If a bridge runs that was started with another queue root, restart it: until then nothing is in force.\n"),
            "{out}"
        );
        assert_all_in_force(&setup);
    }
}

/// Its own list would be marked as removed else.
#[test]
fn another_name_of_the_same_queue_root_removes_nothing() {
    let setup = published();
    let before = setup.read_accepted();
    #[cfg(windows)]
    let other = setup.root().with_file_name("QUEUE");
    #[cfg(unix)]
    let other = {
        let link = setup.root().with_file_name("link");
        std::os::unix::fs::symlink(setup.root(), &link).unwrap();
        link
    };
    setup.write_edited(&pc_in(&other));
    let (_, shown) = accept(&setup, &["accept"]);
    assert!(!shown.contains("old queue root"), "{shown}");
    assert_all_in_force(&setup);
    assert_eq!(ids(&setup.read_accepted()), ids(&before));
}

#[test]
fn an_old_queue_root_that_is_gone_makes_everything_new() {
    let setup = published();
    let root = second_root(&setup);
    let text = std::fs::read_to_string(setup.accepted_path()).unwrap();
    let old = setup.root().display().to_string().replace('\\', "/");
    let gone = text.lines().map(|l| {
        let root = l
            .starts_with("queue_root")
            .then(|| format!("queue_root = \"{ROOT}\""));
        root.unwrap_or_else(|| l.to_owned()) + "\n"
    });
    setup.write_accepted_raw(&gone.collect::<String>());
    setup.write_edited(&pc_in(&root));
    let (_, shown) = accept(&setup, &["mac", "accept"]);
    assert!(
        shown.starts_with(&format!(
            "The old queue root {ROOT} cannot be used (must be the folder of a queue)"
        )),
        "{shown}"
    );
    assert!(shown.contains("it may go on to accept messages"), "{shown}");
    assert_all_in_force(&setup);
    assert_ne!(
        setup.read_accepted().stamp.unwrap().id.as_str(),
        COPY,
        "{old}"
    );
}

fn remove_mac() -> Change {
    Change::Remove(Removal::Computer(computer_name("mac").unwrap()))
}

/// The same name again is another stay, which the owner compares again.
#[test]
fn a_computer_that_was_removed_and_added_again_gets_a_new_registration() {
    let setup = published();
    let before = ids(&setup.read_accepted());
    change::run(&setup.settings(), None, &remove_mac()).unwrap();
    setup.write_edited(&setup.pc());
    setup.update().unwrap();
    assert!(setup.read().in_force.unwrap().computers.is_empty());
    let (_, shown) = accept(&setup, &["mac", "accept"]);
    assert!(shown.contains("NEW COMPUTER mac\n"), "{shown}");
    assert_all_in_force(&setup);
    let now = ids(&setup.read_accepted());
    assert!(now.iter().all(|id| !before.contains(id)));
}

/// A new queue root, in a settings folder that takes the new one over. It has
/// every step.
fn everything_at_once() -> Setup {
    let setup = published();
    let root = second_root(&setup);
    let bridge = Bridge::of(&Root::at(root.clone()));
    bridge.make_durable(&[]).unwrap();
    let history = History {
        accepted: Some(Stamp::first().unwrap()),
        ..History::default()
    };
    bridge.write(&bridge.names(), &history).unwrap();
    let text = edit(&pc_in(&root), "\"192.168.1.20\"", "\"192.168.1.21\"");
    setup.write_edited(&text);
    setup
}

#[test]
fn a_crash_in_accept_leaves_the_old_rules_or_the_new_ones() {
    const STEPS: [&str; 7] = [
        "leave.history",
        "leave.list",
        "accept.saved",
        "take-over.history",
        "update.accepted",
        "update.history",
        "update.list",
    ];
    for step in STEPS {
        let setup = everything_at_once();
        let before = rights(&setup.read_accepted());
        let old = std::fs::read(setup.accepted_path()).unwrap();
        let disk = Disk::watch();
        let ended = disk.crash_after(step, || run_by(&setup, &mut typing(&["mac", "accept"])));
        assert!(ended.is_none(), "{step}: {ended:?}");
        disk.power_cut();

        // The accepted copy is one of the two, and only what it has is in
        // force. Before the last steps the queue does not follow it.
        let saved = std::fs::read(setup.accepted_path()).unwrap() != old;
        assert_eq!(saved, !step.starts_with("leave"), "{step}");
        let files = setup.read();
        let in_force = files.in_force.as_ref().map(rights).unwrap_or_default();
        assert!(
            in_force.is_subset(&rights(&setup.read_accepted())),
            "{step}"
        );
        if !saved {
            assert!(in_force.is_subset(&before), "{step}");
        }
        if step == "accept.saved" {
            assert!(files.in_force.is_none());
        }
        if step != "leave.history" {
            assert!(
                setup
                    .list()
                    .aliases
                    .values()
                    .all(|a| a.state == State::Removed)
            );
        }

        // A second accept, or after the last question only an update, ends it.
        let mut owner = typing(&["mac", "accept"]);
        if run_by(&setup, &mut owner).is_err() {
            assert!(saved, "{step}: {}", owner.shown);
            accept(&setup, &["mac", "accept"]);
        }
        disk.power_cut();
        assert_all_in_force(&setup);
    }
}

#[test]
fn a_write_that_fails_says_which_copy_is_there() {
    let setup = published();
    let text = edit(
        &setup.pc(),
        "[\"192.168.1.10\"]",
        "[\"192.168.1.10\", \"192.168.1.11\"]",
    );
    setup.write_edited(&text);
    let path = setup.accepted_path();
    let old = std::fs::read(&path).unwrap();
    let disk = Disk::watch();
    for _ in 0..=fsutil::RETRIES {
        disk.at(Step::Rename, &path, || {
            Err(io::ErrorKind::PermissionDenied.into())
        });
    }
    let e = run_by(&setup, &mut typing(&["accept"])).unwrap_err();
    assert_eq!(e.code, exit::ERROR, "{e:?}");
    assert!(
        e.message
            .ends_with("Nothing was accepted. Run accept again"),
        "{e}"
    );
    assert!(std::fs::read(&path).unwrap() == old);

    disk.at(Step::Renamed, &path, || {
        Err(io::Error::other("flush failed"))
    });
    let e = run_by(&setup, &mut typing(&["accept"])).unwrap_err();
    assert_eq!(e.code, exit::ERROR, "{e:?}");
    assert!(
        e.message
            .ends_with("nothing shows that they are saved. Run accept again, which saves them"),
        "{e}"
    );
    let (out, shown) = accept(&setup, &[]);
    assert_eq!(
        (out.as_str(), shown.as_str()),
        (&*format!("Nothing waits for you.\n{RESTART}"), "")
    );
    disk.power_cut();
    assert_all_in_force(&setup);
    assert_eq!(setup.read_accepted().listen.addresses.len(), 2);

    // The same for the files in the queue, after the accepted copy.
    for name in [setup.bridge().names(), setup.bridge().remotes()] {
        let text = std::fs::read_to_string(setup.settings().join("bridge.toml")).unwrap();
        let limit = if name.ends_with("names.json") { 30 } else { 40 };
        let kept: Vec<&str> = text.lines().filter(|l| !l.starts_with("limits")).collect();
        let text = kept.join("\n");
        let at = "addresses = [\"192.168.1.20\"]";
        setup.write_edited(&edit(
            &text,
            at,
            &format!("{at}\nlimits = {{ expire_hours = {limit} }}"),
        ));
        disk.at(Step::Renamed, &name, || {
            Err(io::Error::other("flush failed"))
        });
        let e = run_by(&setup, &mut typing(&["accept"])).unwrap_err();
        assert_eq!(e.code, exit::ERROR, "{e:?}");
        assert!(
            e.message
                .starts_with("the new rules are accepted and saved, but: write "),
            "{e}"
        );
        accept(&setup, &[]);
        disk.power_cut();
        assert_all_in_force(&setup);
    }
}

/// Two programs at once: a removal that exits 0 is never undone, and what is
/// accepted is what the owner saw.
#[test]
fn a_removal_at_the_same_time_wins() {
    // While the owner reads.
    let setup = published();
    setup.write_edited(&format!(
        "{}\n[[allow]]\nfrom = \"mac-builder\"\nto = \"queue-admin\"\ntypes = [\"info\"]\n",
        setup.pc()
    ));
    let settings = setup.settings();
    let mut owner = typing(&["accept"]);
    owner.meanwhile = Some(Box::new(move || {
        change::run(&settings, None, &remove_mac()).unwrap();
    }));
    let e = run_by(&setup, &mut owner).unwrap_err();
    assert_eq!(e.message, changed().message);
    assert!(setup.read().in_force.unwrap().computers.is_empty());

    // In the middle of the write: then it waits for the lock.
    for _ in 0..3 {
        let setup = published();
        let text = edit(
            &setup.pc(),
            "[\"192.168.1.10\"]",
            "[\"192.168.1.10\", \"192.168.1.11\"]",
        );
        setup.write_edited(&text);
        let settings = setup.settings();
        std::thread::scope(|s| {
            let removal = s.spawn(|| {
                let deny = Change::Remove(Removal::Allow {
                    from: "mac-admin".to_owned(),
                    to: "queue-admin".to_owned(),
                    types: vec![MsgType::Task],
                });
                change::run(&settings, None, &deny).unwrap();
            });
            let accepted = run_by(&setup, &mut typing(&["accept"]));
            if let Err(e) = accepted {
                assert_eq!(e.code, exit::REFUSED, "{e:?}");
            }
            removal.join().unwrap();
        });
        let rule = &setup.read().in_force.unwrap().allow[0];
        assert_eq!(rule.types, [MsgType::Result]);
    }
}

/// `cq remote clean` does not take the rules lock.
#[test]
fn a_clean_in_the_middle_of_accept_wins() {
    let setup = published();
    setup.write_edited(&edit(
        &setup.pc(),
        "[\"192.168.1.10\"]",
        "[\"192.168.1.10\", \"192.168.1.11\"]",
    ));
    let disk = Disk::watch();
    let (bridge, mut list) = (setup.bridge(), setup.list());
    disk.at(Step::Renamed, &setup.accepted_path(), move || {
        list.aliases.get_mut("mac-builder").unwrap().state = State::Removed;
        list.outgoing_control.clear();
        bridge.write(&bridge.remotes(), &list).unwrap();
        Ok(())
    });
    let (out, _) = accept(&setup, &["accept"]);
    assert!(
        out.contains("something else was changed at the same time"),
        "{out}"
    );
    let in_force = setup.read().in_force.unwrap();
    assert_eq!(in_force.sessions.keys().collect::<Vec<_>>(), ["mac-admin"]);
}

/// The accepted copy as it was before a later removal, which `names.json`
/// knows of.
fn make_out_of_date(setup: &Setup) {
    let old = std::fs::read_to_string(setup.accepted_path()).unwrap();
    change::run(&setup.settings(), None, &remove_mac()).unwrap();
    setup.write_accepted_raw(&old);
}

/// Let another settings folder manage the queue at `root`, with a list of
/// its own. Returns its two files there.
fn another_manager(root: &Path) -> [(PathBuf, Vec<u8>); 2] {
    let bridge = Bridge::of(&Root::at(root.to_owned()));
    bridge.make_durable(&[]).unwrap();
    let (computer, id) = (
        Registration::new_computer().unwrap(),
        Stamp::first().unwrap(),
    );
    let list = serde_json::json!({
        "format": 1,
        "written_by": "cq-bridge 0.1.0",
        "reserved": ["cq-bridge"],
        "computers": { "nas": {
            "registration": computer, "state": "active", "expire_hours": 24, "max_waiting": 200
        } },
        "aliases": {},
        "outgoing": [],
        "outgoing_control": []
    });
    let list: AliasList = serde_json::from_value(list).unwrap();
    bridge.write(&bridge.remotes(), &list).unwrap();
    let history = History {
        accepted: Some(id),
        ..History::default()
    };
    bridge.write(&bridge.names(), &history).unwrap();
    queue_files(root)
}

fn queue_files(root: &Path) -> [(PathBuf, Vec<u8>); 2] {
    let bridge = Bridge::of(&Root::at(root.to_owned()));
    [bridge.names(), bridge.remotes()].map(|path| {
        let bytes = std::fs::read(&path).unwrap();
        (path, bytes)
    })
}

/// What the old queue root says about the copy does not hide that the new
/// one has another manager.
#[test]
fn a_take_over_of_the_new_queue_root_is_shown_also_for_an_old_copy() {
    let setup = published();
    make_out_of_date(&setup);
    let root = second_root(&setup);
    another_manager(&root);
    setup.write_edited(&pc_in(&root));
    let (_, shown) = accept(&setup, &["mac", "accept"]);
    assert!(
        shown.contains("The accepted copy is out of date, "),
        "{shown}"
    );
    assert!(shown.contains("\n1. TAKE OVER THE QUEUE: "), "{shown}");
    assert_all_in_force(&setup);
    assert!(
        setup
            .list()
            .aliases
            .values()
            .all(|a| a.state == State::Removed)
    );
}

/// Between the last look at the old queue root and the lock there, another
/// settings folder can take it over, and `cq remote clean` can run.
#[test]
fn an_old_queue_root_that_changed_is_not_left() {
    type Meanwhile = fn(&Setup);
    let cases: [(&str, Meanwhile); 3] = [
        ("taken over", |s| {
            another_manager(&s.root());
        }),
        ("a newer copy", |s| {
            let mut history = s.history();
            history.accepted = Some(history.accepted.unwrap().next());
            s.bridge().write(&s.bridge().names(), &history).unwrap();
        }),
        ("cleaned", |s| s.mark_removed("mac-builder")),
    ];
    for (what, meanwhile) in cases {
        let setup = std::rc::Rc::new(published());
        let root = second_root(&setup);
        setup.write_edited(&pc_in(&root));
        let before = setup.read_accepted();
        let disk = Disk::watch();
        let (there, seen) = (setup.clone(), std::rc::Rc::default());
        let after = std::rc::Rc::clone(&seen);
        // Reached before the lock is taken, and by nothing before that.
        disk.at(Step::Flush, &setup.root(), move || {
            meanwhile(&there);
            *std::cell::RefCell::borrow_mut(&after) = Some(queue_files(&there.root()));
            Ok(())
        });
        let e = run_by(&setup, &mut typing(&["accept"])).expect_err(what);
        assert_eq!((e.code, &e.message), (exit::REFUSED, &changed().message));
        let seen = seen.take().expect("it was reached");
        assert!(queue_files(&setup.root()) == seen, "{what}");
        assert_eq!(setup.read_accepted(), before, "{what}");
        drop(disk);

        // The next one shows what is true now.
        let mut owner = typing(&["mac", "accept"]);
        if what == "cleaned" {
            owner = typing(&["accept"]);
        }
        run_by(&setup, &mut owner).unwrap_or_else(|e| panic!("{what}: {e:?}"));
        let shown = &owner.shown;
        assert!(shown.contains("NEW SESSION mac-builder"), "{what}: {shown}");
        assert_all_in_force(&setup);
        if what == "taken over" {
            assert!(queue_files(&setup.root()) == seen);
        }
    }
}

/// The same when the old queue root is not left, because another settings
/// folder manages it.
#[test]
fn a_clean_in_a_queue_root_that_stays_is_seen() {
    let setup = published();
    let mut history = setup.history();
    history.accepted = Some(Stamp::first().unwrap());
    let bridge = setup.bridge();
    bridge.write(&bridge.names(), &history).unwrap();
    setup.write_edited(&pc_in(&second_root(&setup)));
    let settings = setup.settings();
    let before = setup.read_accepted();
    let plan = Plan::read(&settings).unwrap();
    setup.mark_removed("mac-builder");
    let lock = Folders::open(&settings, &roots(&plan.files, None)).unwrap();
    let e = plan.carry_out(&settings, &lock).unwrap_err();
    assert_eq!(e.message, changed().message);
    assert_eq!(setup.read_accepted(), before);
}

/// Only a queue root whose history has the `id` of this copy is left. And
/// what was in force nowhere is shown as new.
#[test]
fn a_queue_root_that_may_follow_another_copy_stays_as_it_is() {
    for other in [false, true] {
        let setup = published();
        let mut history = setup.history();
        let bridge = setup.bridge();
        history.accepted = other.then(|| Stamp::first().unwrap());
        bridge.write(&bridge.names(), &history).unwrap();
        if !other {
            std::fs::remove_file(bridge.names()).unwrap();
        }
        let before = std::fs::read(bridge.remotes()).unwrap();
        setup.write_edited(&pc_in(&second_root(&setup)));
        let answers: &[&str] = if other {
            &["mac", "accept"]
        } else {
            &["accept"]
        };
        let (_, shown) = accept(&setup, answers);
        assert!(!shown.contains("is marked as removed"), "{shown}");
        assert!(!shown.contains("TAKE OVER"), "{shown}");
        assert_eq!(shown.contains("so it stays as it is"), !other, "{shown}");
        for new in [
            "listens on 192.168.1.10\n",
            "NEW COMPUTER mac\n",
            "NEW RULE: ",
        ] {
            assert_eq!(shown.contains(new), other, "{new} in {shown}");
        }
        assert!(std::fs::read(bridge.remotes()).unwrap() == before);
        assert_eq!(bridge.names().exists(), other);
        assert_all_in_force(&setup);
    }
}

/// Nothing of the accepted copy was in force before, so the owner sees all
/// of it, and compares again.
#[test]
fn a_take_over_shows_everything_that_comes_into_force() {
    let setup = published();
    as_second_folder(&setup);
    let before = ids(&setup.read_accepted());
    let (_, shown) = accept(&setup, &["mac", "accept"]);
    let root = setup.root().display().to_string().replace('\\', "/");
    for part in [
        "14 changes wait for you.\n\n1. TAKE OVER THE QUEUE: ",
        "\n2. NEW SETTING: this computer has the name pc\n",
        &format!("\n3. NEW SETTING: the queue root is {root}\n"),
        "\n4. NEW SETTING: listens on 192.168.1.10\n",
        "\n5. NEW SETTING: listens on port 47810\n",
        "\n6. NEW COMPUTER mac\n",
        "\n7. NEW SESSION mac-admin, ",
        "\n8. NEW SESSION mac-builder, ",
        "\n9. NEW RULE: mac-admin may send tasks and results to queue-admin.\n",
        "\n14. NEW RULE: queue-admin may wake mac-builder.\n",
    ] {
        assert!(shown.contains(part), "{part} in {shown}");
    }
    assert_all_in_force(&setup);
    // The same computers as before, for the messages that wait.
    assert_eq!(ids(&setup.read_accepted()), before);
}

/// Nothing of this copy was in force, so nothing of it stopped.
#[test]
fn a_take_over_names_no_removal_that_is_in_force() {
    let setup = published();
    as_second_folder(&setup);
    setup.write_edited(&edit(
        &setup.pc(),
        "\"task\", \"result\"]\n\n[[control]]",
        "\"task\"]\n\n[[control]]",
    ));
    let (_, shown) = accept(&setup, &["mac", "accept"]);
    assert!(shown.contains("TAKE OVER THE QUEUE"), "{shown}");
    assert!(!shown.contains("in force already"), "{shown}");
    assert_all_in_force(&setup);
}

/// An error after the old queue root was left says that nothing is in force.
#[test]
fn an_error_after_the_old_queue_root_was_left_says_so() {
    for late in [false, true] {
        let setup = published();
        let root = second_root(&setup);
        setup.write_edited(&pc_in(&root));
        let before = setup.read_accepted();
        let (list, disk) = (setup.bridge().remotes(), Disk::watch());
        let id = ids(&before)[0].clone();
        disk.at(Step::Renamed, &list, move || {
            if !late {
                return Err(io::Error::other("flush failed"));
            }
            // cq remote clean in the new one.
            let bridge = Bridge::of(&Root::at(root));
            bridge.make_durable(&[]).unwrap();
            let mut history = serde_json::to_value(History::default()).unwrap();
            history["removed"][id.to_string()] = serde_json::json!({ "computer": "mac" });
            let history: History = serde_json::from_value(history).unwrap();
            bridge.write(&bridge.names(), &history)
        });
        let e = run_by(&setup, &mut typing(&["accept"])).unwrap_err();
        assert_eq!(e.code, if late { exit::REFUSED } else { exit::ERROR });
        for words in ["Nothing was accepted", LEFT] {
            assert!(e.message.contains(words), "{e}");
        }
        assert_eq!(setup.read_accepted(), before);
        assert!(setup.read().in_force.unwrap().computers.is_empty());
        accept(&setup, &["mac", "accept"]);
        assert_all_in_force(&setup);
    }
}

/// Also when nobody can read what the accepted copy has now.
#[test]
fn an_unreadable_copy_after_a_move_says_that_the_old_queue_root_was_left() {
    for moves in [false, true] {
        let setup = published();
        let before = setup.read_accepted();
        setup.write_edited(&if moves {
            pc_in(&second_root(&setup))
        } else {
            edit(&setup.pc(), "[listen]\n", "[listen]\nport = 5000\n")
        });
        let (path, disk) = (setup.accepted_path(), Disk::watch());
        let gone = path.clone();
        disk.at(Step::Renamed, &path, move || {
            std::fs::remove_file(gone)?;
            Err(io::Error::other("the drive is away"))
        });
        let e = run_by(&setup, &mut typing(&["accept"])).unwrap_err();
        assert_eq!(e.code, exit::ERROR, "{e}");
        let unknown = "Nothing shows which rules the file has now";
        assert!(e.message.contains(unknown), "{e}");
        assert!(e.message.ends_with(". Run accept again"), "{e}");
        assert_eq!(e.message.contains(LEFT), moves, "{e}");
        let removed = ids(&before).iter().all(|id| setup.history().is_removed(id));
        assert_eq!(removed, moves);
    }
}
