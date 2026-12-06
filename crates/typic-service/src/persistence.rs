//! Durable session storage as JSON Lines: one file per session.
//!
//! Layout: `<root>/<session-id>.jsonl`. The first line holds the session metadata;
//! every following line holds one message. Messages are appended as they are
//! committed, so a crash loses at most the write in progress, which is detected and
//! skipped on the next load.

use std::fs::{self, File, OpenOptions};
use std::io::{self, BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

#[cfg(unix)]
use std::os::unix::fs::OpenOptionsExt;
#[cfg(unix)]
use std::os::unix::io::AsRawFd;

use serde::{Deserialize, Serialize};

use typic_core::ids::is_valid_session_id;
use typic_core::{Message, Session, SessionMeta, SessionStore, StoreError};

#[derive(Serialize)]
struct MetaLine<'a> {
    kind: &'static str,
    meta: &'a SessionMeta,
}

#[derive(Serialize)]
struct MessageLine<'a> {
    kind: &'static str,
    message: &'a Message,
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum Record {
    Meta { meta: SessionMeta },
    Message { message: Message },
}

pub struct JsonlStore {
    root: PathBuf,
}

impl JsonlStore {
    /// Opens (creating if needed) a store rooted at `root`. Session files are readable
    /// by the owner only, since they contain conversation data.
    pub fn open(root: &Path) -> io::Result<Self> {
        crate::private::ensure_dir(root)?;
        Ok(Self {
            root: root.to_path_buf(),
        })
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    fn path_for(&self, id: &str) -> Result<PathBuf, StoreError> {
        if !is_valid_session_id(id) {
            return Err(StoreError::InvalidId(id.to_owned()));
        }
        Ok(self.root.join(format!("{id}.jsonl")))
    }
}

fn storage(error: impl std::fmt::Display) -> StoreError {
    StoreError::Storage(error.to_string())
}

impl SessionStore for JsonlStore {
    fn create(&self, meta: &SessionMeta) -> Result<(), StoreError> {
        let path = self.path_for(&meta.id)?;
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options.open(&path).map_err(|e| {
            if e.kind() == io::ErrorKind::AlreadyExists {
                StoreError::AlreadyExists(meta.id.clone())
            } else {
                storage(e)
            }
        })?;
        write_line(&mut file, &MetaLine { kind: "meta", meta })?;
        file.sync_all().map_err(storage)
    }

    fn load(&self, id: &str) -> Result<Session, StoreError> {
        let path = self.path_for(id)?;
        let file = File::open(&path).map_err(|e| match e.kind() {
            io::ErrorKind::NotFound => StoreError::NotFound(id.to_owned()),
            _ => storage(e),
        })?;
        let mut reader = BufReader::new(file);

        let mut line = String::new();
        let read = reader.read_line(&mut line).map_err(storage)?;
        if read == 0 {
            return Err(StoreError::Storage(format!("session `{id}` is empty")));
        }
        let meta = match serde_json::from_str::<Record>(line.trim_end()) {
            Ok(Record::Meta { meta }) if meta.id == id => meta,
            _ => {
                return Err(StoreError::Storage(format!(
                    "session `{id}` has no valid metadata"
                )));
            }
        };
        let mut messages = Vec::new();
        let mut line_no = 1usize;
        loop {
            line.clear();
            let read = reader.read_line(&mut line).map_err(storage)?;
            if read == 0 {
                break;
            }
            line_no += 1;
            let text = line.trim_end();
            if text.is_empty() {
                continue;
            }
            match serde_json::from_str::<Record>(text) {
                Ok(Record::Message { message }) => {
                    messages.push(message);
                }
                Ok(Record::Meta { .. }) => {
                    return Err(StoreError::Storage(format!(
                        "session `{id}` line {line_no}: unexpected metadata record"
                    )));
                }
                Err(error) => {
                    // A line without its newline is the signature of a crash mid-append. A
                    // read must not repair it: another writer may be appending, and a search
                    // can read a session while its turn is running. `append` repairs the tail
                    // under the writer's file lock before adding the next record.
                    if line.ends_with('\n') || line.ends_with("\r\n") {
                        return Err(StoreError::Storage(format!(
                            "session `{id}` line {line_no} is corrupt: {error}"
                        )));
                    }
                    break;
                }
            }
        }

        Ok(Session { meta, messages })
    }

    fn list(&self) -> Result<Vec<SessionMeta>, StoreError> {
        let mut metas = Vec::new();
        for entry in fs::read_dir(&self.root).map_err(storage)? {
            let path = entry.map_err(storage)?.path();
            if path.extension().and_then(|e| e.to_str()) != Some("jsonl") {
                continue;
            }
            match read_meta(&path) {
                Some(meta) => metas.push(meta),
                None => eprintln!("typic: skipping unreadable session file {}", path.display()),
            }
        }
        metas.sort_by(|a, b| {
            b.created_ms
                .cmp(&a.created_ms)
                .then_with(|| a.id.cmp(&b.id))
        });
        Ok(metas)
    }

    fn append(&self, id: &str, message: &Message) -> Result<(), StoreError> {
        let path = self.path_for(id)?;
        // The lock is a separate file because `set_title` replaces the session file by rename;
        // locking the old inode would not stop an append racing its replacement.
        let _lock = lock_file(&path).map_err(storage)?;
        let mut file = OpenOptions::new()
            .read(true)
            .append(true)
            .open(&path)
            .map_err(|e| match e.kind() {
                io::ErrorKind::NotFound => StoreError::NotFound(id.to_owned()),
                _ => storage(e),
            })?;
        (|| -> Result<(), StoreError> {
            repair_tail(&mut file).map_err(storage)?;
            let before = file.metadata().map_err(storage)?.len();
            let result = write_line(
                &mut file,
                &MessageLine {
                    kind: "message",
                    message,
                },
            );
            if result.is_err() {
                // A failed write may have left a fragment. Remove it, so the next append does
                // not turn a recoverable tail into corruption in the middle of the file.
                let _ = file.set_len(before);
            }
            result
        })()
    }

    fn set_title(&self, id: &str, title: &str) -> Result<(), StoreError> {
        let path = self.path_for(id)?;
        let _lock = lock_file(&path).map_err(storage)?;
        let mut meta = read_header(&path)?;
        meta.title = Some(title.to_owned());
        write_header(&path, &meta)
    }

    fn update_meta(&self, meta: &SessionMeta) -> Result<(), StoreError> {
        let path = self.path_for(&meta.id)?;
        let _lock = lock_file(&path).map_err(storage)?;
        // A checkpoint update must never change the title. The title has its own writer
        // (`set_title`), so preserve whatever is already on disk even if the caller's snapshot
        // predates a rename.
        let mut meta = meta.clone();
        if let Ok(existing) = read_header(&path) {
            if existing.title.is_some() {
                meta.title = existing.title;
            }
        }
        write_header(&path, &meta)
    }

    fn truncate(&self, id: &str, len: usize) -> Result<(), StoreError> {
        let path = self.path_for(id)?;
        let _lock = lock_file(&path).map_err(storage)?;
        let text = fs::read_to_string(&path).map_err(|e| match e.kind() {
            io::ErrorKind::NotFound => StoreError::NotFound(id.to_owned()),
            _ => storage(e),
        })?;
        let mut lines = text.lines();
        let header = lines
            .next()
            .ok_or_else(|| StoreError::Storage(format!("session `{id}` is empty")))?;
        let kept: Vec<&str> = lines
            .filter(|line| !line.trim().is_empty())
            .take(len)
            .collect();
        let mut updated = String::with_capacity(
            header.len() + 1 + kept.iter().map(|l| l.len() + 1).sum::<usize>(),
        );
        updated.push_str(header);
        updated.push('\n');
        for line in kept {
            updated.push_str(line);
            updated.push('\n');
        }
        let temporary = path.with_extension("jsonl.tmp");
        let mode = crate::private::mode_of(&path).unwrap_or(0o600);
        crate::private::write_with_mode(&temporary, updated.as_bytes(), mode).map_err(storage)?;
        fs::rename(&temporary, &path).map_err(storage)
    }

    fn delete(&self, id: &str) -> Result<(), StoreError> {
        let path = self.path_for(id)?;
        let _lock = lock_file(&path).map_err(storage)?;
        fs::remove_file(&path).map_err(|e| match e.kind() {
            io::ErrorKind::NotFound => StoreError::NotFound(id.to_owned()),
            _ => storage(e),
        })?;
        let _ = fs::remove_file(path.with_extension("lock"));
        Ok(())
    }
}

/// Reads the metadata line of an existing session.
fn read_header(path: &Path) -> Result<SessionMeta, StoreError> {
    let text = fs::read_to_string(path).map_err(|e| match e.kind() {
        io::ErrorKind::NotFound => {
            StoreError::Storage(format!("session file {} is missing", path.display()))
        }
        _ => storage(e),
    })?;
    let (first, _) = text
        .split_once('\n')
        .ok_or_else(|| StoreError::Storage("session is empty".to_owned()))?;
    let Ok(Record::Meta { meta }) = serde_json::from_str::<Record>(first) else {
        return Err(StoreError::Storage("session has no header".to_owned()));
    };
    Ok(meta)
}

/// Replaces the first line of a session file, keeping the messages and the private mode.
fn write_header(path: &Path, meta: &SessionMeta) -> Result<(), StoreError> {
    let text = fs::read_to_string(path).map_err(|e| match e.kind() {
        io::ErrorKind::NotFound => StoreError::NotFound(meta.id.clone()),
        _ => storage(e),
    })?;
    let (_, rest) = text
        .split_once('\n')
        .ok_or_else(|| StoreError::Storage(format!("session `{}` is empty", meta.id)))?;
    let mut updated = serde_json::to_vec(&MetaLine { kind: "meta", meta }).map_err(storage)?;
    updated.push(b'\n');
    updated.extend_from_slice(rest.as_bytes());
    let temporary = path.with_extension("jsonl.tmp");
    let mode = crate::private::mode_of(path).unwrap_or(0o600);
    crate::private::write_with_mode(&temporary, &updated, mode).map_err(storage)?;
    fs::rename(&temporary, path).map_err(storage)
}

/// Takes an exclusive lock for one session's file. The lock lives in a separate file, so it
/// survives the rename used by `set_title`, and it serializes writers across processes.
fn lock_file(path: &Path) -> io::Result<File> {
    let lock_path = path.with_extension("lock");
    let mut options = OpenOptions::new();
    options.read(true).write(true).create(true).truncate(false);
    #[cfg(unix)]
    {
        options.mode(0o600).custom_flags(libc::O_NOFOLLOW);
    }
    let file = options.open(&lock_path)?;
    #[cfg(unix)]
    {
        // SAFETY: `flock` only operates on the open file descriptor.
        if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX) } != 0 {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(file)
}

/// Makes the file end at a record boundary before the next append.
///
/// A crash can leave a partial record, or a complete record whose final newline never reached
/// the disk. This runs under the append lock, and only while writing; reads never mutate the
/// file, so searching a session during a turn cannot truncate the turn's output.
fn repair_tail(file: &mut File) -> io::Result<()> {
    let length = file.metadata()?.len();
    if length == 0 {
        return Ok(());
    }
    let mut end = length;
    let mut last_newline = None;
    let mut buffer = [0u8; 8192];
    while end > 0 {
        let start = end.saturating_sub(buffer.len() as u64);
        let take = (end - start) as usize;
        file.seek(SeekFrom::Start(start))?;
        file.read_exact(&mut buffer[..take])?;
        if let Some(position) = buffer[..take].iter().rposition(|byte| *byte == b'\n') {
            last_newline = Some(start + position as u64);
            break;
        }
        end = start;
    }

    let tail_start = last_newline.map_or(0, |position| position + 1);
    file.seek(SeekFrom::Start(tail_start))?;
    let mut tail = Vec::new();
    file.read_to_end(&mut tail)?;
    if tail.is_empty() {
        return Ok(());
    }
    if serde_json::from_slice::<Record>(&tail).is_ok() {
        // The record is complete; only its terminator was lost.
        file.seek(SeekFrom::End(0))?;
        file.write_all(b"\n")?;
    } else {
        // The partial record cannot be trusted. Drop it so the next record starts cleanly.
        file.set_len(tail_start)?;
    }
    Ok(())
}

/// Reads only the first line of a session file.
fn read_meta(path: &Path) -> Option<SessionMeta> {
    let stem = path.file_stem()?.to_str()?;
    let mut line = String::new();
    BufReader::new(File::open(path).ok()?)
        .read_line(&mut line)
        .ok()?;
    match serde_json::from_str::<Record>(line.trim_end()).ok()? {
        Record::Meta { meta } if meta.id == stem => Some(meta),
        _ => None,
    }
}

/// Encodes a record and writes it with one call, so concurrent readers never see a
/// partially formatted line from this process.
fn write_line<T: Serialize>(file: &mut File, record: &T) -> Result<(), StoreError> {
    let mut line = serde_json::to_vec(record).map_err(storage)?;
    line.push(b'\n');
    file.write_all(&line).map_err(storage)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static COUNTER: AtomicU64 = AtomicU64::new(0);

    struct Scratch(PathBuf);
    impl Scratch {
        fn new() -> Self {
            let path = std::env::temp_dir().join(format!(
                "typic-store-test-{}-{}",
                std::process::id(),
                COUNTER.fetch_add(1, Ordering::Relaxed)
            ));
            let _ = fs::remove_dir_all(&path);
            Scratch(path)
        }
    }
    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn meta(id: &str, created_ms: u64) -> SessionMeta {
        SessionMeta {
            id: id.into(),
            title: Some("t".into()),
            provider: "echo".into(),
            model: "echo".into(),
            created_ms,
            workspace: std::path::PathBuf::from("/"),
            system_prompt: Some("sys".into()),
            mode: typic_core::AgentMode::Build,
            plan: Vec::new(),
            parent_id: None,
            checkpoints: Vec::new(),
            cost_micros: 0,
        }
    }

    #[test]
    fn round_trips_metadata_and_messages() {
        let scratch = Scratch::new();
        let store = JsonlStore::open(&scratch.0).unwrap();
        store.create(&meta("abc", 1)).unwrap();
        store
            .append(
                "abc",
                &Message::User {
                    content: "hi".into(),
                    attachments: Vec::new(),
                },
            )
            .unwrap();
        store
            .append(
                "abc",
                &Message::Assistant {
                    content: "hello".into(),
                    reasoning: String::new(),
                    tool_calls: vec![],
                    stats: None,
                },
            )
            .unwrap();

        let session = store.load("abc").unwrap();
        assert_eq!(session.meta, meta("abc", 1));
        assert_eq!(session.messages.len(), 2);
        assert_eq!(
            session.messages[0],
            Message::User {
                content: "hi".into(),
                attachments: Vec::new()
            }
        );
    }

    #[test]
    fn create_refuses_to_overwrite() {
        let scratch = Scratch::new();
        let store = JsonlStore::open(&scratch.0).unwrap();
        store.create(&meta("dup", 1)).unwrap();
        assert_eq!(
            store.create(&meta("dup", 2)),
            Err(StoreError::AlreadyExists("dup".into()))
        );
    }

    #[test]
    fn rejects_path_traversal_ids() {
        let scratch = Scratch::new();
        let store = JsonlStore::open(&scratch.0).unwrap();
        assert!(matches!(
            store.load("../evil"),
            Err(StoreError::InvalidId(_))
        ));
        assert!(matches!(
            store.create(&meta("../evil", 1)),
            Err(StoreError::InvalidId(_))
        ));
    }

    #[test]
    fn lists_newest_first_and_skips_junk() {
        let scratch = Scratch::new();
        let store = JsonlStore::open(&scratch.0).unwrap();
        store.create(&meta("old", 1)).unwrap();
        store.create(&meta("new", 5)).unwrap();
        fs::write(scratch.0.join("junk.jsonl"), "not json\n").unwrap();
        fs::write(scratch.0.join("notes.txt"), "ignored").unwrap();

        let ids: Vec<String> = store.list().unwrap().into_iter().map(|m| m.id).collect();
        assert_eq!(ids, vec!["new", "old"]);
    }

    #[test]
    fn tolerates_a_torn_final_line() {
        let scratch = Scratch::new();
        let store = JsonlStore::open(&scratch.0).unwrap();
        store.create(&meta("torn", 1)).unwrap();
        store
            .append(
                "torn",
                &Message::User {
                    content: "ok".into(),
                    attachments: Vec::new(),
                },
            )
            .unwrap();
        let path = scratch.0.join("torn.jsonl");
        let mut file = OpenOptions::new().append(true).open(&path).unwrap();
        file.write_all(b"{\"kind\":\"message\",\"message\":{\"role\":\"us")
            .unwrap();

        let session = store.load("torn").unwrap();
        assert_eq!(session.messages.len(), 1);
    }

    #[cfg(unix)]
    #[test]
    fn a_title_update_keeps_the_private_mode_and_contents() {
        use std::os::unix::fs::PermissionsExt;
        let scratch = Scratch::new();
        let store = JsonlStore::open(&scratch.0).unwrap();
        store.create(&meta("titled", 1)).unwrap();
        store
            .append(
                "titled",
                &Message::User {
                    content: "hello".into(),
                    attachments: Vec::new(),
                },
            )
            .unwrap();
        store.set_title("titled", "new title").unwrap();
        let path = scratch.0.join("titled.jsonl");
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        let session = store.load("titled").unwrap();
        assert_eq!(session.meta.title.as_deref(), Some("new title"));
        assert_eq!(session.messages.len(), 1);
    }

    #[test]
    fn a_torn_tail_is_repaired_before_the_next_append() {
        let scratch = Scratch::new();
        let store = JsonlStore::open(&scratch.0).unwrap();
        store.create(&meta("torn2", 1)).unwrap();
        store
            .append(
                "torn2",
                &Message::User {
                    content: "first".into(),
                    attachments: Vec::new(),
                },
            )
            .unwrap();
        let path = scratch.0.join("torn2.jsonl");
        let valid_len = fs::metadata(&path).unwrap().len();
        let mut file = OpenOptions::new().append(true).open(&path).unwrap();
        file.write_all(b"{\"kind\":\"message\",\"message\":{\"role\":\"us")
            .unwrap();
        drop(file);

        let loaded = store.load("torn2").unwrap();
        assert_eq!(loaded.messages.len(), 1);
        assert!(
            fs::metadata(&path).unwrap().len() > valid_len,
            "reading must not repair the tail; the writer does that under its lock"
        );

        store
            .append(
                "torn2",
                &Message::Assistant {
                    content: "second".into(),
                    reasoning: String::new(),
                    tool_calls: vec![],
                    stats: None,
                },
            )
            .unwrap();
        assert_eq!(store.load("torn2").unwrap().messages.len(), 2);
    }

    #[test]
    fn a_complete_record_without_its_newline_is_kept_and_terminated() {
        let scratch = Scratch::new();
        let store = JsonlStore::open(&scratch.0).unwrap();
        store.create(&meta("noeol", 1)).unwrap();
        store
            .append(
                "noeol",
                &Message::User {
                    content: "first".into(),
                    attachments: Vec::new(),
                },
            )
            .unwrap();
        let path = scratch.0.join("noeol.jsonl");
        let file = OpenOptions::new().write(true).open(&path).unwrap();
        let length = file.metadata().unwrap().len();
        file.set_len(length - 1).unwrap();
        drop(file);

        assert_eq!(store.load("noeol").unwrap().messages.len(), 1);
        store
            .append(
                "noeol",
                &Message::Assistant {
                    content: "second".into(),
                    reasoning: String::new(),
                    tool_calls: vec![],
                    stats: None,
                },
            )
            .unwrap();
        assert_eq!(store.load("noeol").unwrap().messages.len(), 2);
    }

    #[test]
    fn a_complete_but_invalid_final_line_is_reported() {
        let scratch = Scratch::new();
        let store = JsonlStore::open(&scratch.0).unwrap();
        store.create(&meta("badend", 1)).unwrap();
        let path = scratch.0.join("badend.jsonl");
        let mut file = OpenOptions::new().append(true).open(&path).unwrap();
        file.write_all(b"garbage\n").unwrap();
        drop(file);
        assert!(matches!(store.load("badend"), Err(StoreError::Storage(_))));
    }

    #[test]
    fn refuses_corruption_in_the_middle() {
        let scratch = Scratch::new();
        let store = JsonlStore::open(&scratch.0).unwrap();
        store.create(&meta("bad", 1)).unwrap();
        let path = scratch.0.join("bad.jsonl");
        let mut content = fs::read_to_string(&path).unwrap();
        content.push_str("garbage\n");
        content
            .push_str("{\"kind\":\"message\",\"message\":{\"role\":\"user\",\"content\":\"x\"}}\n");
        fs::write(&path, content).unwrap();

        assert!(matches!(store.load("bad"), Err(StoreError::Storage(_))));
    }
}
