//! The folders in the settings folder that `cq-bridge` writes in, and the
//! rules lock (`docs/BRIDGE.md`, sections 3.1 and 3.5).

use std::path::{Path, PathBuf};

use cq::bridge::locks::{self, Lock};
use cq::error::{CqError, Result, exit};
use cq::{fsutil, private, settings_dir};

use crate::files::{Accepted, Files, outside};
use crate::keys;

/// The folders are there and durable, and this program holds the rules lock.
pub struct Folders {
    pub keys: PathBuf,
    _lock: Lock,
}

impl Folders {
    /// Make what is missing. Each folder must be outside every root in
    /// `roots`, where all sessions can write.
    pub fn open(settings: &Path, roots: &[PathBuf]) -> Result<Self> {
        let state = settings.join("state");
        let bridge = state.join("bridge");
        let keys = settings.join(keys::FOLDER);
        for root in roots {
            outside(&bridge, root)
                .and_then(|()| outside(&keys, root))
                .map_err(CqError::refused)?;
        }
        let Some(root) = roots.first() else {
            return Err(CqError::new(
                exit::INVALID,
                "no queue root is known, so nothing shows that the settings folder is outside it; repair bridge.toml",
            ));
        };
        let failed = |dir: &Path, e| CqError::io(format!("create {}", dir.display()), e);
        settings_dir::create(&bridge, root).map_err(|e| failed(&bridge, e))?;
        // Also when they exist: the program that made them may have ended
        // before they were durable.
        for dir in [settings, &state, &bridge] {
            fsutil::durable_dir(dir).map_err(|e| failed(dir, e))?;
        }
        private::durable_dir(&keys).map_err(|e| keys::refused(&keys, e))?;
        let lock = rules_lock(settings)?;
        Ok(Self { keys, _lock: lock })
    }
}

/// The rules lock alone, for a running bridge. It made the folders durable
/// with `Folders::open`, and it writes nothing in them with this.
pub fn rules_lock(settings: &Path) -> Result<Lock> {
    locks::rules(&settings.join("state").join("bridge").join("rules.lock"))
}

/// The queue roots of both rules files, and `cq`'s own.
pub fn roots(files: &Files, own: Option<&Path>) -> Vec<PathBuf> {
    let edited = files.edited.as_ref().ok();
    let accepted = match &files.accepted {
        Accepted::Copy(rules) => Some(&**rules),
        _ => None,
    };
    let named = edited.into_iter().chain(accepted);
    named
        .map(|rules| rules.queue_root.path.clone())
        .chain(own.map(Path::to_owned))
        .collect()
}
