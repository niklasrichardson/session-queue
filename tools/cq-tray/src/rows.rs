//! The window's list: every name with a member record in the queue root,
//! with its `cq status` state. A watcher without a member record is not
//! listed. It only reads the root.

use std::fs;
use std::io;

use cq::Root;
use cq::status::{self, State};

/// One watcher name and its state.
pub struct Row {
    pub name: String,
    pub state: State,
    /// The `cq status` line, shown on hover.
    pub line: String,
}

/// One row per name in `members/`, sorted by name. A name that more than
/// one session key records is listed once. A missing `members/` gives no
/// rows; any other error listing it is returned, so that the window does
/// not show it as an empty list.
pub fn read(root: &Root) -> io::Result<Vec<Row>> {
    // `members()` treats a listing error as no members, so list it here
    // first to see the error.
    match fs::read_dir(root.members()) {
        Ok(_) => {}
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e),
    }
    let mut names: Vec<String> = cq::members::members(root)
        .into_iter()
        .map(|(_, n)| n)
        .collect();
    names.sort();
    names.dedup();
    Ok(names
        .into_iter()
        .map(|name| {
            let s = status::read(root, &name);
            Row {
                name,
                state: s.state,
                line: s.line,
            }
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    /// A temporary queue root. `Root` can only be made from `CQ_ROOT`, so
    /// tests take a lock while they set it; the root keeps its own copy of
    /// the path afterwards.
    fn temp_queue() -> (tempfile::TempDir, Root) {
        static ENV: std::sync::Mutex<()> = std::sync::Mutex::new(());
        let _guard = ENV.lock().unwrap_or_else(|e| e.into_inner());
        let dir = tempfile::tempdir().unwrap();
        // SAFETY: every test that sets CQ_ROOT holds `ENV`, and nothing else reads it.
        unsafe { std::env::set_var("CQ_ROOT", dir.path()) };
        let root = Root::from_env().unwrap();
        root.init().unwrap();
        (dir, root)
    }

    /// A member record as `cq session-start` writes it: name, time, folder,
    /// mode.
    fn member(root: &Root, key: &str, name: &str) {
        fs::create_dir_all(root.members()).unwrap();
        fs::write(
            root.members().join(key),
            format!("{name}\n2026-12-14T10:00:00Z\nD:/x\ninbox\n"),
        )
        .unwrap();
    }

    #[test]
    fn no_members_gives_no_rows() {
        let (_dir, root) = temp_queue();
        assert!(read(&root).unwrap().is_empty());
    }

    #[test]
    fn a_missing_members_folder_gives_no_rows() {
        let (_dir, root) = temp_queue();
        fs::remove_dir(root.members()).unwrap();
        assert!(read(&root).unwrap().is_empty());
    }

    #[test]
    fn a_members_listing_error_is_returned_not_shown_as_empty() {
        let (_dir, root) = temp_queue();
        // A file where the folder should be: listing it fails.
        fs::remove_dir(root.members()).unwrap();
        fs::write(root.members(), "not a folder").unwrap();
        assert!(read(&root).is_err());
    }

    #[test]
    fn rows_are_sorted_listed_once_and_carry_the_status() {
        let (_dir, root) = temp_queue();
        member(&root, "k1", "web");
        member(&root, "k2", "api");
        member(&root, "k3", "web");
        cq::sleep::sleep(&root, "api", "api", Some("lunch")).unwrap();

        let rows = read(&root).unwrap();
        let names: Vec<&str> = rows.iter().map(|r| r.name.as_str()).collect();
        assert_eq!(names, ["api", "web"]);
        assert_eq!(rows[0].state, State::Asleep);
        assert!(
            rows[0].line.starts_with("asleep name=api "),
            "{}",
            rows[0].line
        );
        // No watcher has ever run for `web`.
        assert_eq!(rows[1].state, State::Stopped);
        assert!(
            rows[1].line.starts_with("stopped name=web "),
            "{}",
            rows[1].line
        );
    }
}
