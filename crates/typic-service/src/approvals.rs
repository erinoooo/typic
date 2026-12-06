//! Approvals that outlast a chat: "always, for this folder" is remembered in a small file, so the
//! next chat in the same folder does not ask again. Approvals are kept per folder, and each
//! capability can be forgotten for a folder as a whole.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use typic_core::Capability;

#[derive(Debug)]
pub struct Approvals {
    /// Where the approvals are kept, or `None` when they live only in memory.
    path: Option<PathBuf>,
    /// Folder path to the capabilities approved there.
    folders: Mutex<BTreeMap<String, BTreeSet<String>>>,
}

impl Approvals {
    /// Reads the approvals file. A missing or unreadable file means nothing is approved yet.
    pub fn load(path: Option<PathBuf>) -> Self {
        let folders = path
            .as_deref()
            .and_then(|p| fs::read(p).ok())
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default();
        Self {
            path,
            folders: Mutex::new(folders),
        }
    }

    /// The capabilities approved for a folder.
    pub fn grants(&self, folder: &Path) -> HashSet<Capability> {
        let folders = self.folders.lock().unwrap_or_else(|p| p.into_inner());
        folders
            .get(&folder.display().to_string())
            .map(|names| names.iter().filter_map(|n| Capability::parse(n)).collect())
            .unwrap_or_default()
    }

    pub fn remember(&self, folder: &Path, capability: Capability) -> io::Result<()> {
        let mut folders = self.folders.lock().unwrap_or_else(|p| p.into_inner());
        folders
            .entry(folder.display().to_string())
            .or_default()
            .insert(capability.as_str().to_owned());
        self.save(&folders)
    }

    /// Forgets every approval for a folder. Returns the capabilities that were forgotten.
    pub fn forget(&self, folder: &Path) -> io::Result<Vec<Capability>> {
        let mut folders = self.folders.lock().unwrap_or_else(|p| p.into_inner());
        let removed = folders
            .remove(&folder.display().to_string())
            .unwrap_or_default();
        self.save(&folders)?;
        Ok(removed
            .iter()
            .filter_map(|n| Capability::parse(n))
            .collect())
    }

    fn save(&self, folders: &BTreeMap<String, BTreeSet<String>>) -> io::Result<()> {
        let Some(path) = &self.path else {
            return Ok(());
        };
        if let Some(parent) = path.parent() {
            // The data directory may be shared (for example, a custom `data_dir`), so only the
            // approvals file itself is made private; do not change the parent's permissions.
            fs::create_dir_all(parent)?;
        }
        let bytes = serde_json::to_vec_pretty(folders).map_err(io::Error::other)?;
        let temporary = path.with_extension("json.tmp");
        crate::private::write(&temporary, &bytes)?;
        fs::rename(&temporary, path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn approvals_survive_a_restart_and_can_be_forgotten_per_folder() {
        let dir = std::env::temp_dir().join(format!("typic-approvals-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let path = dir.join("approvals.json");
        let folder = dir.join("project");

        let first = Approvals::load(Some(path.clone()));
        first.remember(&folder, Capability::Exec).unwrap();
        first.remember(&folder, Capability::FsWrite).unwrap();
        drop(first);

        let second = Approvals::load(Some(path.clone()));
        let granted = second.grants(&folder);
        assert!(granted.contains(&Capability::Exec) && granted.contains(&Capability::FsWrite));
        assert!(
            second.grants(&dir.join("other")).is_empty(),
            "other folders are not affected"
        );

        let forgotten = second.forget(&folder).unwrap();
        assert_eq!(forgotten.len(), 2);
        assert!(
            Approvals::load(Some(path.clone()))
                .grants(&folder)
                .is_empty()
        );

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                fs::metadata(&path).unwrap().permissions().mode() & 0o777,
                0o600,
                "the approvals file must not be readable by others"
            );
        }
        let _ = fs::remove_dir_all(&dir);
    }
}
