//! Whether the queue is paused, and by whom. Every check for a pause goes
//! through here.

use crate::error::{CqError, Result};
use crate::root::Root;

/// Who paused the queue.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PausedBy {
    /// The owner: `PAUSE` exists in the queue root.
    Owner,
}

/// Who paused the queue, or `None` when it is not paused.
pub fn paused_by(root: &Root) -> Option<PausedBy> {
    root.pause().exists().then_some(PausedBy::Owner)
}

pub fn is_paused(root: &Root) -> bool {
    paused_by(root).is_some()
}

/// Refuse (exit 5) while the queue is paused. `what` is the refused action,
/// for example `send`.
pub fn check(root: &Root, what: &str) -> Result<()> {
    match paused_by(root) {
        None => Ok(()),
        Some(PausedBy::Owner) => Err(CqError::refused(format!(
            "queue paused: remove PAUSE to {what} ({})",
            root.pause().display()
        ))),
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;
    use crate::error::exit;

    #[test]
    fn the_owner_pauses_with_the_pause_file() {
        let dir = tempfile::tempdir().unwrap();
        let root = Root::at(dir.path().to_owned());
        assert_eq!(paused_by(&root), None);
        assert!(!is_paused(&root));
        check(&root, "send").unwrap();

        fs::write(root.pause(), "").unwrap();
        assert_eq!(paused_by(&root), Some(PausedBy::Owner));
        assert!(is_paused(&root));
        let e = check(&root, "send").unwrap_err();
        assert_eq!(e.code, exit::REFUSED);
        assert_eq!(
            e.message,
            format!(
                "queue paused: remove PAUSE to send ({})",
                root.pause().display()
            )
        );
    }
}
