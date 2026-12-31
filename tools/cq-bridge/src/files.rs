//! The two rules files on the disk, and what is in force because of them.
//! Nothing here writes or takes a lock: a reader sees the old or the new
//! content of each file, and every mix of the two allows only what both
//! allow.

use std::io;
use std::path::{Path, PathBuf};

use cq::root::Root;
use cq::{fsutil, members, settings_dir};

use crate::force;
use crate::rules::{File, MAX_BYTES, Problem, Rules, parse};

pub const EDITED: &str = "bridge.toml";

/// The accepted copy.
pub enum Accepted {
    /// Nothing was ever accepted.
    Missing,
    Unusable(Vec<Problem>),
    Copy(Box<Rules>),
}

/// Both files, read once.
pub struct Files {
    pub edited_path: PathBuf,
    pub accepted_path: PathBuf,
    pub edited: Result<Rules, Vec<Problem>>,
    pub accepted: Accepted,
    /// What is wrong with the accepted queue root, when `bridge.toml` names
    /// another one.
    pub accepted_root: Vec<Problem>,
    /// `None` when nothing is.
    pub in_force: Option<Rules>,
}

impl Files {
    /// Read both files in the settings folder.
    pub fn read(settings: &Path) -> Self {
        let edited_path = settings.join(EDITED);
        let accepted_path = settings.join("state").join("bridge").join("accepted.toml");
        let edited = match read(&edited_path) {
            Ok(Some(bytes)) => parse(&bytes, File::Edited).and_then(|rules| {
                let problems = place_problems(&rules, settings);
                if problems.is_empty() {
                    Ok(rules)
                } else {
                    Err(problems)
                }
            }),
            Ok(None) => Err(vec![Problem::file("does not exist")]),
            Err(p) => Err(vec![p]),
        };
        let accepted = match read(&accepted_path) {
            Ok(Some(bytes)) => match parse(&bytes, File::Accepted) {
                Ok(rules) => Accepted::Copy(Box::new(rules)),
                Err(problems) => Accepted::Unusable(problems),
            },
            Ok(None) => Accepted::Missing,
            Err(p) => Accepted::Unusable(vec![p]),
        };
        let mut accepted_root = Vec::new();
        let mut in_force = None;
        if let (Ok(edited), Accepted::Copy(accepted)) = (&edited, &accepted) {
            let rules = force::in_force(edited, accepted);
            if rules.queue_root.path != edited.queue_root.path {
                accepted_root = place_problems(&rules, settings);
            }
            if accepted_root.is_empty() {
                in_force = Some(rules);
            }
        }
        Self {
            edited_path,
            accepted_path,
            edited,
            accepted,
            accepted_root,
            in_force,
        }
    }
}

/// `None` when the file does not exist.
fn read(path: &Path) -> Result<Option<Vec<u8>>, Problem> {
    let failed = |e: io::Error| Problem::file(format!("cannot be read: {e}"));
    match std::fs::metadata(path) {
        // The parser refuses it too, but a huge file is not read first.
        Ok(m) if m.len() > MAX_BYTES as u64 => {
            return Err(Problem::file(format!(
                "must be at most {} KiB",
                MAX_BYTES / 1024
            )));
        }
        Ok(_) => {}
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(failed(e)),
    }
    match fsutil::read_with_retry(path) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(failed(e)),
    }
}

/// The rules of section 2.1 that need a look at the disk: the queue root
/// holds a queue, the settings folder is outside it, and no alias is the
/// name of a session on this computer.
fn place_problems(rules: &Rules, settings: &Path) -> Vec<Problem> {
    let at_root = |rule: String| Problem {
        line: Some(rules.queue_root.line),
        field: "queue_root".to_owned(),
        rule,
    };
    let root = Root::at(rules.queue_root.path.clone());
    if !root.ready() {
        return vec![at_root("must be the folder of a queue".to_owned())];
    }
    let mut out = Vec::new();
    if let Err(e) = settings_dir::check_outside(settings, root.path()) {
        out.push(at_root(format!("cannot be used: {e}")));
    }
    let members = members::members(&root);
    for (alias, session) in &rules.sessions {
        // A look that fails counts as a session: it does not show that there
        // is none.
        let has_inbox = root.inbox(alias).try_exists().unwrap_or(true);
        if has_inbox || members.iter().any(|(_, name)| name == alias) {
            out.push(Problem {
                line: Some(session.line),
                field: format!("sessions.{alias}"),
                rule: "is the name of a session on this computer".to_owned(),
            });
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fixtures::{Setup, as_accepted, edit};

    fn edited_problems(files: &Files) -> Vec<String> {
        let problems = files.edited.as_ref().expect_err("a problem");
        problems.iter().map(Problem::to_string).collect()
    }

    #[test]
    fn the_same_content_in_both_files_is_in_force() {
        let files = Setup::accepted().read();
        let rules = files.in_force.unwrap();
        assert_eq!((rules.allow.len(), rules.control.len()), (2, 4));
        assert_eq!((rules.computers.len(), rules.sessions.len()), (1, 2));
    }

    #[test]
    fn nothing_is_in_force_before_the_first_accept() {
        let t = Setup::new();
        t.write_edited(&t.pc());
        let files = t.read();
        assert!(files.edited.is_ok());
        assert!(matches!(files.accepted, Accepted::Missing));
        assert!(files.in_force.is_none());
        // Reading makes no file.
        assert!(!files.accepted_path.exists());
    }

    #[test]
    fn nothing_is_in_force_without_a_usable_edited_file() {
        let t = Setup::accepted();
        let path = t.settings().join(EDITED);
        std::fs::remove_file(&path).unwrap();
        let files = t.read();
        assert_eq!(edited_problems(&files), ["does not exist"]);
        assert!(files.in_force.is_none());

        // Half saved: the start of the file, cut at every line.
        let text = t.pc();
        for (i, _) in text.match_indices('\n') {
            t.write_edited(&text[..i]);
            let files = t.read();
            if let Some(rules) = &files.in_force {
                // A part that is valid gives less, never more.
                assert!(files.edited.is_ok());
                assert!(rules.allow.len() <= 2 && rules.control.len() <= 4);
            }
        }
        for broken in ["", "format = 1\n", "\u{0}", "format = 2\n"] {
            t.write_edited(broken);
            assert!(t.read().in_force.is_none(), "{broken:?}");
        }
        std::fs::write(&path, [t.pc().as_bytes(), b"#\xff"].concat()).unwrap();
        assert!(t.read().in_force.is_none());

        // Not a file at all, so it cannot be read.
        std::fs::remove_file(&path).unwrap();
        std::fs::create_dir(&path).unwrap();
        let files = t.read();
        assert!(edited_problems(&files)[0].starts_with("cannot be read: "));
        assert!(files.in_force.is_none());
    }

    #[test]
    fn nothing_is_in_force_with_a_damaged_accepted_copy() {
        let t = Setup::accepted();
        let good = as_accepted(&t.pc());
        for bad in [
            String::new(),
            good[..good.len() / 2].to_owned(),
            format!("{good}\n[new]\n"),
            t.pc(),
        ] {
            t.write_accepted_raw(&bad);
            let files = t.read();
            assert!(matches!(files.accepted, Accepted::Unusable(_)));
            assert!(files.edited.is_ok() && files.in_force.is_none());
        }
    }

    #[test]
    fn a_huge_file_is_refused() {
        let t = Setup::accepted();
        t.write_edited(&format!("{}#{}", t.pc(), "x".repeat(MAX_BYTES)));
        let files = t.read();
        assert_eq!(edited_problems(&files), ["must be at most 256 KiB"]);
    }

    #[test]
    fn the_queue_root_must_hold_a_queue_and_not_the_settings() {
        let t = Setup::accepted();
        std::fs::remove_dir(t.root().join("inbox")).unwrap();
        let files = t.read();
        assert_eq!(
            edited_problems(&files),
            ["line 3: queue_root must be the folder of a queue"]
        );
        assert!(files.in_force.is_none());

        let t = Setup::accepted();
        let inside = t.root().join("settings");
        std::fs::create_dir(&inside).unwrap();
        std::fs::copy(t.settings().join(EDITED), inside.join(EDITED)).unwrap();
        let problems = edited_problems(&Files::read(&inside));
        assert_eq!(problems.len(), 1);
        assert!(
            problems[0].contains("is inside the queue root"),
            "{problems:?}"
        );
    }

    #[test]
    fn an_alias_must_not_be_a_session_on_this_computer() {
        let t = Setup::accepted();
        std::fs::create_dir(t.root().join("inbox/mac-admin")).unwrap();
        let expected = "sessions.mac-admin is the name of a session on this computer";
        assert_eq!(edited_problems(&t.read()), [format!("line 12: {expected}")]);
        assert!(t.read().in_force.is_none());

        let t = Setup::accepted();
        std::fs::write(t.root().join("members/key"), "mac-admin\n").unwrap();
        assert_eq!(edited_problems(&t.read()), [format!("line 12: {expected}")]);
    }

    #[test]
    fn a_new_queue_root_waits_and_the_accepted_one_must_still_be_good() {
        let t = Setup::accepted();
        let new = Setup::new();
        t.write_edited(&new.pc());
        let files = t.read();
        assert_eq!(files.in_force.as_ref().unwrap().queue_root.path, t.root());

        // The alias is a session in the accepted queue only.
        std::fs::create_dir(t.root().join("inbox/mac-admin")).unwrap();
        let files = t.read();
        assert!(files.edited.is_ok());
        assert_eq!(files.accepted_root.len(), 1);
        assert!(files.in_force.is_none());
    }

    #[test]
    fn a_removal_by_hand_works_without_accept() {
        let t = Setup::accepted();
        t.write_edited(&edit(
            &t.pc(),
            "from = \"mac-admin\"\nto = \"queue-admin\"\ntypes = [\"task\", \"result\"]",
            "from = \"mac-admin\"\nto = \"queue-admin\"\ntypes = [\"result\"]",
        ));
        let rules = t.read().in_force.unwrap();
        assert_eq!(rules.allow[0].types, [cq::message::MsgType::Result]);
    }
}
