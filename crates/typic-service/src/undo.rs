//! Undo records for file changes, kept beside each chat's history.
//!
//! Every change is two files: the previous contents of the file, and a small record saying which
//! file it was and whether it existed before. The record is written last, so a change is only
//! undoable once it is complete. Undoing takes back the most recent change first.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

use serde::{Deserialize, Serialize};
use typic_core::{Message, UndoLog};

static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);

/// The files a redo would restore, captured before a rewind.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RedoFile {
    pub path: PathBuf,
    pub mode: Option<u32>,
    /// Base64 contents, or `None` when the file did not exist after the turn.
    pub data: Option<String>,
}

/// Everything a `/redo` needs: the messages removed by a rewind, the file state after the
/// removed turns, and the checkpoints/plan that were dropped.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RedoState {
    pub messages: Vec<Message>,
    pub files: Vec<RedoFile>,
    pub checkpoints: Vec<typic_core::Checkpoint>,
    pub plan: Vec<typic_core::PlanStep>,
    pub cost_micros: u64,
}

/// The redo record of one chat, stored beside its undo records.
#[derive(Debug)]
pub struct RedoLog {
    path: PathBuf,
}

impl RedoLog {
    pub fn open(dir: PathBuf) -> Self {
        Self {
            path: dir.join("redo.json"),
        }
    }

    pub fn save(&self, state: &RedoState) -> Result<(), String> {
        if let Some(parent) = self.path.parent() {
            crate::private::ensure_dir(parent)
                .map_err(|e| format!("cannot keep a redo record: {e}"))?;
        }
        crate::private::write(
            &self.path,
            &serde_json::to_vec(state).map_err(|e| e.to_string())?,
        )
        .map_err(|e| format!("cannot keep a redo record: {e}"))
    }

    pub fn load(&self) -> Option<RedoState> {
        let bytes = fs::read(&self.path).ok()?;
        serde_json::from_slice(&bytes).ok()
    }

    pub fn clear(&self) {
        let _ = fs::remove_file(&self.path);
    }
}

#[derive(Serialize, Deserialize)]
struct Record {
    path: PathBuf,
    existed: bool,
    /// The file's permission bits before the change. Older records have none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    mode: Option<u32>,
}

/// The undo records of one chat, in a directory of their own.
#[derive(Debug)]
pub struct FileUndoLog {
    dir: PathBuf,
    next: Mutex<u64>,
}

impl FileUndoLog {
    pub fn open(dir: PathBuf) -> Self {
        let next = indices(&dir).last().map_or(0, |last| last + 1);
        Self {
            dir,
            next: Mutex::new(next),
        }
    }

    /// The index the next change will receive. Recorded at the start of a turn so a rewind can
    /// take back every change made since.
    pub fn mark(&self) -> u64 {
        *self
            .next
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
    }

    /// Takes back every change at or after `mark`, newest first. Returns the restored paths.
    pub fn undo_since(&self, mark: u64) -> Result<Vec<PathBuf>, String> {
        self.undo_since_within(mark, None)
    }

    /// As [`undo_since`](Self::undo_since), but refuses records outside `workspace`.
    pub fn undo_since_within(
        &self,
        mark: u64,
        workspace: Option<&Path>,
    ) -> Result<Vec<PathBuf>, String> {
        let mut restored = Vec::new();
        while indices(&self.dir)
            .last()
            .is_some_and(|index| *index >= mark)
        {
            match self.undo_last_within(workspace)? {
                Some(path) => restored.push(path),
                None => break,
            }
        }
        Ok(restored)
    }

    /// The unique paths changed at or after `mark`, newest data included. Used to capture a
    /// redo snapshot before the undo records are consumed.
    pub fn paths_since(&self, mark: u64) -> Vec<PathBuf> {
        let mut paths = Vec::new();
        for index in indices(&self.dir)
            .into_iter()
            .filter(|index| *index >= mark)
        {
            let base = self.dir.join(format!("{index:08}"));
            let Ok(bytes) = fs::read(base.with_extension("json")) else {
                continue;
            };
            let Ok(record) = serde_json::from_slice::<Record>(&bytes) else {
                continue;
            };
            if !paths.contains(&record.path) {
                paths.push(record.path);
            }
        }
        paths
    }

    /// Captures the current contents of the paths changed since `mark`, for redo.
    pub fn capture_since(&self, mark: u64) -> Result<Vec<RedoFile>, String> {
        use base64::Engine;
        let mut files = Vec::new();
        for path in self.paths_since(mark) {
            let data = match fs::read(&path) {
                Ok(bytes) => Some(base64::engine::general_purpose::STANDARD.encode(bytes)),
                Err(error) if error.kind() == io::ErrorKind::NotFound => None,
                Err(error) => {
                    return Err(format!(
                        "cannot capture {} for redo: {error}",
                        path.display()
                    ));
                }
            };
            files.push(RedoFile {
                mode: crate::private::mode_of(&path),
                path,
                data,
            });
        }
        Ok(files)
    }

    /// Restores a redo snapshot. Paths are limited to `workspace`.
    pub fn restore(files: &[RedoFile], workspace: &Path) -> Result<(), String> {
        use base64::Engine;
        for file in files {
            if !file.path.starts_with(workspace) {
                return Err("the redo record points outside the chat's folder".to_owned());
            }
            match &file.data {
                Some(data) => {
                    let bytes = base64::engine::general_purpose::STANDARD
                        .decode(data)
                        .map_err(|_| "the redo record is damaged".to_owned())?;
                    write_atomically(&file.path, &bytes, file.mode)
                        .map_err(|e| format!("cannot redo {}: {e}", file.path.display()))?;
                }
                None => {
                    if file.path.exists() {
                        fs::remove_file(&file.path)
                            .map_err(|e| format!("cannot redo {}: {e}", file.path.display()))?;
                    }
                }
            }
        }
        Ok(())
    }

    /// Takes back the most recent change. Returns the file that was restored, or `None` when
    /// there is nothing to undo.
    pub fn undo_last(&self) -> Result<Option<PathBuf>, String> {
        self.undo_last_within(None)
    }

    /// Takes back the most recent change, but only when its recorded path is inside
    /// `workspace`. Callers that know the chat's folder should use this form, so a damaged or
    /// edited record cannot make the service write outside it.
    pub fn undo_last_within(&self, workspace: Option<&Path>) -> Result<Option<PathBuf>, String> {
        let Some(index) = indices(&self.dir).last().copied() else {
            return Ok(None);
        };
        let base = self.dir.join(format!("{index:08}"));
        let record: Record = fs::read(base.with_extension("json"))
            .map_err(|e| format!("cannot read the undo record: {e}"))
            .and_then(|bytes| {
                serde_json::from_slice(&bytes)
                    .map_err(|e| format!("the undo record is damaged: {e}"))
            })?;
        // Resolve the parent at restore time. A directory entry that was later replaced by a
        // symlink must not make the restore write outside the chat's folder.
        let (Some(parent), Some(name)) = (record.path.parent(), record.path.file_name()) else {
            return Err("the undo record does not name a file".to_owned());
        };
        let parent = parent.canonicalize().map_err(|e| {
            format!(
                "cannot resolve the folder of {}: {e}",
                record.path.display()
            )
        })?;
        let target = parent.join(name);
        if let Some(workspace) = workspace {
            if !target.starts_with(workspace) {
                return Err("the undo record points outside the chat's folder".to_owned());
            }
        }
        if record.existed {
            let previous = fs::read(base.with_extension("bak"))
                .map_err(|e| format!("cannot read the earlier contents: {e}"))?;
            write_atomically(&target, &previous, record.mode)
                .map_err(|e| format!("cannot restore {}: {e}", target.display()))?;
        } else if target.exists() {
            fs::remove_file(&target)
                .map_err(|e| format!("cannot remove {}: {e}", target.display()))?;
        }
        let _ = fs::remove_file(base.with_extension("json"));
        let _ = fs::remove_file(base.with_extension("bak"));
        Ok(Some(target))
    }
}

impl UndoLog for FileUndoLog {
    fn record(&self, path: &Path, previous: Option<&[u8]>) -> io::Result<()> {
        crate::private::ensure_dir(&self.dir)?;
        let mut next = self
            .next
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        let base = self.dir.join(format!("{:08}", *next));
        if let Some(bytes) = previous {
            crate::private::write(&base.with_extension("bak"), bytes)?;
        }
        let record = Record {
            path: path.to_path_buf(),
            existed: previous.is_some(),
            mode: crate::private::mode_of(path),
        };
        crate::private::write(
            &base.with_extension("json"),
            &serde_json::to_vec(&record).map_err(io::Error::other)?,
        )?;
        *next += 1;
        Ok(())
    }
}

/// The indices of the complete records in `dir`, oldest first.
fn indices(dir: &Path) -> Vec<u64> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut found: Vec<u64> = entries
        .filter_map(Result::ok)
        .filter_map(|entry| {
            entry
                .file_name()
                .to_str()
                .and_then(|name| name.strip_suffix(".json"))
                .and_then(|index| index.parse().ok())
        })
        .collect();
    found.sort_unstable();
    found
}

fn write_atomically(path: &Path, bytes: &[u8], mode: Option<u32>) -> io::Result<()> {
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let serial = NEXT_TEMP.fetch_add(1, Ordering::Relaxed);
    let temporary = path.with_file_name(format!(
        ".{name}.typic-undo-{}-{serial}.tmp",
        std::process::id()
    ));
    crate::private::write(&temporary, bytes)?;
    crate::private::set_mode(&temporary, mode.map(|mode| mode & 0o777).or(Some(0o600)))?;
    fs::rename(&temporary, path).inspect_err(|_| {
        let _ = fs::remove_file(&temporary);
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("typic-undo-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn changes_are_undone_newest_first_and_restore_the_earlier_contents() {
        let root = scratch("order");
        let file = root.join("note.txt");
        fs::write(&file, "first").unwrap();
        let log = FileUndoLog::open(root.join("undo"));
        log.record(&file, Some(b"first")).unwrap();
        fs::write(&file, "second").unwrap();
        log.record(&file, Some(b"second")).unwrap();
        fs::write(&file, "third").unwrap();

        assert_eq!(log.undo_last().unwrap(), Some(file.clone()));
        assert_eq!(fs::read_to_string(&file).unwrap(), "second");
        log.undo_last().unwrap();
        assert_eq!(fs::read_to_string(&file).unwrap(), "first");
        assert_eq!(log.undo_last().unwrap(), None, "nothing is left to undo");
    }

    #[test]
    fn undoing_a_new_file_removes_it() {
        let root = scratch("new");
        let file = root.join("fresh.txt");
        let log = FileUndoLog::open(root.join("undo"));
        log.record(&file, None).unwrap();
        fs::write(&file, "made").unwrap();
        log.undo_last().unwrap();
        assert!(!file.exists());
    }

    #[cfg(unix)]
    #[test]
    fn undo_records_are_private_and_the_restored_mode_is_kept() {
        use std::os::unix::fs::PermissionsExt;
        let root = scratch("private");
        let file = root.join("script");
        fs::write(&file, "old").unwrap();
        fs::set_permissions(&file, fs::Permissions::from_mode(0o755)).unwrap();
        let log = FileUndoLog::open(root.join("undo"));
        log.record(&file, Some(b"old")).unwrap();

        let undo_dir = root.join("undo");
        assert_eq!(
            fs::metadata(&undo_dir).unwrap().permissions().mode() & 0o777,
            0o700
        );
        for entry in fs::read_dir(&undo_dir).unwrap().flatten() {
            assert_eq!(
                fs::metadata(entry.path()).unwrap().permissions().mode() & 0o777,
                0o600,
                "{} is not private",
                entry.path().display()
            );
        }

        fs::set_permissions(&file, fs::Permissions::from_mode(0o600)).unwrap();
        fs::write(&file, "new").unwrap();
        log.undo_last().unwrap();
        assert_eq!(fs::read_to_string(&file).unwrap(), "old");
        assert_eq!(
            fs::metadata(&file).unwrap().permissions().mode() & 0o777,
            0o755
        );
    }

    #[test]
    fn the_log_picks_up_where_an_earlier_one_stopped() {
        let root = scratch("reopen");
        let file = root.join("a.txt");
        fs::write(&file, "x").unwrap();
        FileUndoLog::open(root.join("undo"))
            .record(&file, Some(b"x"))
            .unwrap();
        let reopened = FileUndoLog::open(root.join("undo"));
        assert!(
            reopened.undo_last().unwrap().is_some(),
            "the earlier change is still there"
        );
    }

    #[test]
    fn every_change_since_a_mark_is_restored() {
        let root = scratch("since");
        let file = root.join("a.txt");
        fs::write(&file, "first").unwrap();
        let log = FileUndoLog::open(root.join("undo"));
        log.record(&file, Some(b"first")).unwrap();
        let mark = log.mark();
        fs::write(&file, "second").unwrap();
        log.record(&file, Some(b"second")).unwrap();
        fs::write(&file, "third").unwrap();
        log.record(&file, Some(b"third")).unwrap();
        fs::write(&file, "fourth").unwrap();

        let restored = log.undo_since(mark).unwrap();
        assert_eq!(restored, vec![file.clone(), file.clone()]);
        assert_eq!(fs::read_to_string(&file).unwrap(), "second");
        assert_eq!(log.undo_since(mark).unwrap(), Vec::<PathBuf>::new());
    }
}
