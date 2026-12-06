//! Filesystem tools, confined to the workspace.

use std::fs::{self, File, OpenOptions};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;

use serde_json::{Value, json};

use super::{optional_str, optional_u64, required_str, resolve_existing, resolve_new};
use crate::permission::Capability;
use crate::tool::{Tool, ToolContext, ToolError, ToolOutput};

const DEFAULT_LINES: u64 = 400;
const MAX_LINES: u64 = 2000;
/// Upper bound on the text a single `read_file` call returns.
const MAX_READ_BYTES: usize = 128 * 1024;
/// Longer lines are cut at this length, so one huge line cannot exhaust memory.
const MAX_LINE_BYTES: u64 = 64 * 1024;
const MAX_LIST_ENTRIES: usize = 1000;
/// A directory is read up to this many entries. Without a bound, listing a huge directory
/// would make the service hold every name in memory before showing the first thousand.
const MAX_LIST_SCAN: usize = 10_000;
const MAX_WRITE_BYTES: usize = 4 * 1024 * 1024;
/// The largest earlier version `write_file` is willing to keep for undo. Reading an arbitrarily
/// large file into memory would let a chat exhaust the service.
const MAX_PREVIOUS_BYTES: u64 = 16 * 1024 * 1024;
/// The largest part of an earlier file shown in an approval preview.
const MAX_PREVIEW_BYTES: u64 = 1024 * 1024;
/// Distinguishes temporary files created by concurrent writes in the same process.
static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);

fn io_error(raw: &str) -> impl Fn(io::Error) -> ToolError + '_ {
    move |e| ToolError::Failed(format!("`{raw}`: {e}"))
}

pub struct ReadFile;

impl Tool for ReadFile {
    fn name(&self) -> &str {
        "read_file"
    }

    fn description(&self) -> &str {
        "Read a UTF-8 text file inside the workspace. Returns numbered lines. \
         Use start_line and max_lines to page through large files."
    }

    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "path": {"type": "string", "description": "Path relative to the workspace root."},
                "start_line": {"type": "integer", "minimum": 1, "description": "First line to return, 1-based. Default 1."},
                "max_lines": {"type": "integer", "minimum": 1, "maximum": MAX_LINES, "description": "Most lines to return. Default 400."}
            },
            "required": ["path"],
            "additionalProperties": false
        })
    }

    fn capability(&self) -> Capability {
        Capability::FsRead
    }

    fn invoke(&self, ctx: &ToolContext<'_>, args: &Value) -> Result<ToolOutput, ToolError> {
        let raw = required_str(args, "path")?;
        let start = optional_u64(args, "start_line")?.unwrap_or(1).max(1);
        let max_lines = optional_u64(args, "max_lines")?
            .unwrap_or(DEFAULT_LINES)
            .clamp(1, MAX_LINES);
        let path = resolve_existing(ctx.workspace, raw, ctx.hidden)?;
        if !path.is_file() {
            return Err(ToolError::Failed(format!("`{raw}` is not a regular file")));
        }
        read_numbered(&path, raw, start, max_lines, ctx)
    }
}

fn read_numbered(
    path: &Path,
    raw: &str,
    start: u64,
    max_lines: u64,
    ctx: &ToolContext<'_>,
) -> Result<ToolOutput, ToolError> {
    let mut reader = BufReader::new(File::open(path).map_err(io_error(raw))?);
    let probe = reader.fill_buf().map_err(io_error(raw))?;
    if probe.contains(&0) {
        return Err(ToolError::Failed(format!(
            "`{raw}` looks like a binary file"
        )));
    }

    let mut out = String::new();
    let mut line = Vec::new();
    let mut line_no: u64 = 0;
    let mut returned: u64 = 0;
    let mut stopped_early = false;

    loop {
        if ctx.cancel.is_cancelled() {
            return Err(ToolError::Cancelled);
        }
        line.clear();
        let read = (&mut reader)
            .take(MAX_LINE_BYTES)
            .read_until(b'\n', &mut line)
            .map_err(io_error(raw))?;
        if read == 0 {
            break;
        }
        let overlong = !line.ends_with(b"\n") && read as u64 == MAX_LINE_BYTES;
        if overlong {
            skip_to_newline(&mut reader, ctx.cancel).map_err(io_error(raw))?;
        }
        line_no += 1;
        if line_no < start {
            continue;
        }
        if returned == max_lines || out.len() >= MAX_READ_BYTES {
            stopped_early = true;
            break;
        }

        let text = String::from_utf8_lossy(&line);
        let text = text.trim_end_matches(['\n', '\r']);
        out.push_str(&format!("{line_no:>6}\t{text}"));
        if overlong {
            out.push_str(" [line truncated]");
        }
        out.push('\n');
        returned += 1;
    }

    if line_no == 0 {
        return Ok(ToolOutput::ok("(empty file)"));
    }
    if start > line_no {
        return Ok(ToolOutput::ok(format!(
            "`{raw}` has {line_no} lines; start_line {start} is past the end."
        )));
    }
    if stopped_early {
        out.push_str(&format!(
            "[truncated: continue with start_line={line_no}]\n"
        ));
    }
    Ok(ToolOutput::ok(out))
}

/// Reads at most `max` bytes from the front of `path`, and says whether more remained.
fn read_prefix(path: &Path, max: u64) -> io::Result<(Vec<u8>, bool)> {
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        // A FIFO or a symlink must never make a preview block or read outside the workspace.
        options.custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW);
    }
    let file = options.open(path)?;
    let metadata = file.metadata()?;
    if !metadata.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "not a regular file",
        ));
    }
    let length = metadata.len();
    let mut bytes = Vec::new();
    file.take(max).read_to_end(&mut bytes)?;
    Ok((bytes, length > max))
}

/// Creates a fresh temporary file beside `target`, never following a name that already exists.
/// A shared fixed name would let two chats writing the same file interfere with each other.
fn create_temp(target: &Path, mode: Option<u32>) -> io::Result<(PathBuf, File)> {
    let dir = target.parent().unwrap_or_else(|| Path::new("."));
    let name = target
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "file".to_owned());
    for _ in 0..16 {
        let serial = NEXT_TEMP.fetch_add(1, Ordering::Relaxed);
        let temporary = dir.join(format!(".{name}.typic-{}-{serial}.tmp", std::process::id()));
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(mode.unwrap_or(0o666));
        }
        match options.open(&temporary) {
            Ok(file) => return Ok((temporary, file)),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error),
        }
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "could not create a temporary file",
    ))
}

/// Discards input through the next newline (or end of file). A line can be huge, so this
/// checks cancellation and stops after a bounded amount of discarded data.
fn skip_to_newline<R: BufRead>(reader: &mut R, cancel: &crate::CancelToken) -> io::Result<()> {
    const MAX_SKIP: usize = 16 * 1024 * 1024;
    let mut skipped = 0usize;
    loop {
        if cancel.is_cancelled() {
            return Err(io::Error::other("cancelled"));
        }
        let buf = reader.fill_buf()?;
        if buf.is_empty() {
            return Ok(());
        }
        match buf.iter().position(|&b| b == b'\n') {
            Some(pos) => {
                reader.consume(pos + 1);
                return Ok(());
            }
            None => {
                let len = buf.len();
                skipped = skipped.saturating_add(len);
                if skipped > MAX_SKIP {
                    return Err(io::Error::other("the line is too long"));
                }
                reader.consume(len);
            }
        }
    }
}

pub struct ListDir;

impl Tool for ListDir {
    fn name(&self) -> &str {
        "list_dir"
    }

    fn description(&self) -> &str {
        "List the entries of a directory inside the workspace. Directories are marked with a trailing slash."
    }

    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "path": {"type": "string", "description": "Directory relative to the workspace root. Default \".\"."}
            },
            "additionalProperties": false
        })
    }

    fn capability(&self) -> Capability {
        Capability::FsRead
    }

    fn invoke(&self, ctx: &ToolContext<'_>, args: &Value) -> Result<ToolOutput, ToolError> {
        let raw = optional_str(args, "path")?.unwrap_or(".");
        let dir = resolve_existing(ctx.workspace, raw, ctx.hidden)?;
        if !dir.is_dir() {
            return Err(ToolError::Failed(format!("`{raw}` is not a directory")));
        }

        let mut entries: Vec<(bool, String)> = Vec::new();
        let mut capped = false;
        for entry in fs::read_dir(&dir).map_err(io_error(raw))? {
            if ctx.cancel.is_cancelled() {
                return Err(ToolError::Cancelled);
            }
            if entries.len() >= MAX_LIST_SCAN {
                capped = true;
                break;
            }
            let entry = entry.map_err(io_error(raw))?;
            if super::is_hidden(&entry.path(), ctx.hidden) {
                continue;
            }
            let is_dir = entry.file_type().map(|t| t.is_dir()).unwrap_or(false);
            entries.push((is_dir, entry.file_name().to_string_lossy().into_owned()));
        }
        let total = entries.len();
        entries.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));

        if entries.is_empty() {
            return Ok(ToolOutput::ok("(empty directory)"));
        }
        let mut out = String::new();
        for (is_dir, name) in entries.iter().take(MAX_LIST_ENTRIES) {
            out.push_str(name);
            if *is_dir {
                out.push('/');
            }
            out.push('\n');
        }
        if capped {
            out.push_str(&format!(
                "[the directory is very large; only the first {MAX_LIST_SCAN} entries were read]\n"
            ));
        } else if total > MAX_LIST_ENTRIES {
            out.push_str(&format!(
                "[{} more entries not shown]\n",
                total - MAX_LIST_ENTRIES
            ));
        }
        Ok(ToolOutput::ok(out))
    }
}

/// Lines of a change shown in the approval question.
const PREVIEW_LINES: usize = 30;

pub struct WriteFile;

impl Tool for WriteFile {
    fn name(&self) -> &str {
        "write_file"
    }

    fn description(&self) -> &str {
        "Create or overwrite a UTF-8 text file inside the workspace. The parent directory must \
         already exist. The write is atomic: the old file is replaced only once the new one is complete."
    }

    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "path": {"type": "string", "description": "File path relative to the workspace root."},
                "content": {"type": "string", "description": "Complete new contents of the file."}
            },
            "required": ["path", "content"],
            "additionalProperties": false
        })
    }

    fn capability(&self) -> Capability {
        Capability::FsWrite
    }

    fn describe(&self, arguments: &Value) -> String {
        let path = arguments.get("path").and_then(Value::as_str).unwrap_or("?");
        let bytes = arguments
            .get("content")
            .and_then(Value::as_str)
            .map(str::len)
            .unwrap_or(0);
        format!("write {path} ({bytes} bytes)")
    }

    fn preview(&self, ctx: &ToolContext<'_>, args: &Value) -> Option<String> {
        let raw = args.get("path").and_then(Value::as_str)?;
        let content = args.get("content").and_then(Value::as_str)?;
        if content.len() > MAX_WRITE_BYTES {
            return Some(format!(
                "the new contents are {} bytes; the limit is {MAX_WRITE_BYTES}",
                content.len()
            ));
        }
        let target = resolve_new(ctx.workspace, raw, ctx.hidden).ok()?;
        let (old, truncated) = match read_prefix(&target, MAX_PREVIEW_BYTES) {
            Ok((bytes, truncated)) => (String::from_utf8(bytes).ok()?, truncated),
            Err(_) => (String::new(), false),
        };
        let mut preview = super::diff::unified(&old, content, 2, PREVIEW_LINES);
        if truncated {
            preview.push_str("\n[the earlier file is too large to show in full]");
        }
        Some(preview)
    }

    fn invoke(&self, ctx: &ToolContext<'_>, args: &Value) -> Result<ToolOutput, ToolError> {
        if ctx.cancel.is_cancelled() {
            return Err(ToolError::Cancelled);
        }
        let raw = required_str(args, "path")?;
        let content = required_str(args, "content")?;
        if content.len() > MAX_WRITE_BYTES {
            return Err(ToolError::Failed(format!(
                "content is {} bytes; the limit is {MAX_WRITE_BYTES}",
                content.len()
            )));
        }

        let target = resolve_new(ctx.workspace, raw, ctx.hidden)?;
        let metadata = match fs::symlink_metadata(&target) {
            Ok(metadata) => Some(metadata),
            Err(error) if error.kind() == io::ErrorKind::NotFound => None,
            Err(error) => return Err(io_error(raw)(error)),
        };
        if let Some(metadata) = &metadata {
            if metadata.file_type().is_symlink() {
                return Err(ToolError::Failed(format!(
                    "`{raw}` is a symbolic link; write to the file it names instead"
                )));
            }
            if !metadata.file_type().is_file() {
                return Err(ToolError::Failed(format!("`{raw}` is not a regular file")));
            }
            if metadata.len() > MAX_PREVIOUS_BYTES {
                return Err(ToolError::Failed(format!(
                    "`{raw}` is {} bytes; files larger than {MAX_PREVIOUS_BYTES} are not changed",
                    metadata.len()
                )));
            }
        }
        // Keep the previous state first: a change that cannot be undone is not made.
        let previous = match &metadata {
            Some(_) => {
                let (bytes, truncated) =
                    read_prefix(&target, MAX_PREVIOUS_BYTES).map_err(io_error(raw))?;
                if truncated {
                    return Err(ToolError::Failed(format!(
                        "`{raw}` grew while it was being read; it was not changed"
                    )));
                }
                Some(bytes)
            }
            None => None,
        };
        if let Some(undo) = ctx.undo {
            undo.record(&target, previous.as_deref()).map_err(|error| {
                ToolError::Failed(format!(
                    "could not keep an undo copy of `{raw}`, so the change was not made: {error}"
                ))
            })?;
        }
        let previous_mode = metadata.as_ref().map(|m| m.permissions().mode() & 0o777);
        if ctx.cancel.is_cancelled() {
            return Err(ToolError::Cancelled);
        }

        let result = (|| -> io::Result<()> {
            let (temp, mut file) = create_temp(&target, previous_mode)?;
            let written = (|| -> io::Result<()> {
                file.write_all(content.as_bytes())?;
                file.sync_all()?;
                drop(file);
                fs::rename(&temp, &target)
            })();
            if written.is_err() {
                let _ = fs::remove_file(&temp);
            }
            written
        })();
        if let Err(e) = result {
            return Err(io_error(raw)(e));
        }
        Ok(ToolOutput::ok(format!(
            "wrote {} bytes to {raw}",
            content.len()
        )))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cancel::CancelToken;
    use crate::test_util::TempDir;

    fn ctx<'a>(workspace: &'a Path, cancel: &'a CancelToken) -> ToolContext<'a> {
        ToolContext {
            workspace,
            cancel,
            undo: None,
            hidden: &[],
        }
    }

    #[test]
    fn read_file_pages_with_line_numbers() {
        let dir = TempDir::new();
        let body: String = (1..=10).map(|i| format!("line {i}\n")).collect();
        fs::write(dir.path().join("f.txt"), body).unwrap();
        let cancel = CancelToken::new();

        let first = ReadFile
            .invoke(
                &ctx(dir.path(), &cancel),
                &json!({"path": "f.txt", "max_lines": 3}),
            )
            .unwrap();
        assert!(first.content.contains("     1\tline 1"));
        assert!(first.content.contains("     3\tline 3"));
        assert!(!first.content.contains("line 4\n"));
        assert!(first.content.contains("continue with start_line=4"));

        let second = ReadFile
            .invoke(
                &ctx(dir.path(), &cancel),
                &json!({"path": "f.txt", "start_line": 9}),
            )
            .unwrap();
        assert!(second.content.contains("     9\tline 9"));
        assert!(second.content.contains("    10\tline 10"));
        assert!(!second.content.contains("truncated"));
    }

    #[test]
    fn read_file_rejects_binary_and_directories() {
        let dir = TempDir::new();
        fs::write(dir.path().join("b.bin"), [0u8, 1, 2]).unwrap();
        fs::create_dir(dir.path().join("d")).unwrap();
        let cancel = CancelToken::new();
        assert!(
            ReadFile
                .invoke(&ctx(dir.path(), &cancel), &json!({"path": "b.bin"}))
                .is_err()
        );
        assert!(
            ReadFile
                .invoke(&ctx(dir.path(), &cancel), &json!({"path": "d"}))
                .is_err()
        );
    }

    #[test]
    fn hidden_paths_are_invisible_to_every_file_tool() {
        let dir = TempDir::new();
        let hidden = dir.path().join(".private");
        fs::create_dir_all(&hidden).unwrap();
        fs::write(hidden.join("key"), "secret").unwrap();
        let cancel = CancelToken::new();
        let hidden_list = vec![hidden.clone()];
        let ctx = ToolContext {
            workspace: dir.path(),
            cancel: &cancel,
            undo: None,
            hidden: &hidden_list,
        };

        assert!(
            ReadFile
                .invoke(&ctx, &json!({"path": ".private/key"}))
                .is_err()
        );
        assert!(
            WriteFile
                .invoke(&ctx, &json!({"path": ".private/key", "content": "new"}))
                .is_err()
        );
        let listing = ListDir.invoke(&ctx, &json!({})).unwrap();
        assert_eq!(listing.content, "(empty directory)");
    }

    #[test]
    fn write_then_read_round_trip_and_atomic_temp_cleanup() {
        let dir = TempDir::new();
        let cancel = CancelToken::new();
        WriteFile
            .invoke(
                &ctx(dir.path(), &cancel),
                &json!({"path": "out.txt", "content": "hello\n"}),
            )
            .unwrap();
        let read = ReadFile
            .invoke(&ctx(dir.path(), &cancel), &json!({"path": "out.txt"}))
            .unwrap();
        assert!(read.content.contains("hello"));
        let leftovers: Vec<_> = fs::read_dir(dir.path())
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().ends_with(".tmp"))
            .collect();
        assert!(leftovers.is_empty());
    }

    #[test]
    fn write_file_cannot_escape_the_workspace() {
        let workspace = TempDir::new();
        let outside = TempDir::new();
        let cancel = CancelToken::new();
        let target = outside.path().join("pwned.txt");
        let result = WriteFile.invoke(
            &ctx(workspace.path(), &cancel),
            &json!({"path": target.to_str().unwrap(), "content": "x"}),
        );
        assert!(result.is_err());
        assert!(!target.exists());
    }

    #[test]
    fn list_dir_marks_directories_and_sorts() {
        let dir = TempDir::new();
        fs::write(dir.path().join("b.txt"), "").unwrap();
        fs::write(dir.path().join("a.txt"), "").unwrap();
        fs::create_dir(dir.path().join("zdir")).unwrap();
        let cancel = CancelToken::new();
        let out = ListDir
            .invoke(&ctx(dir.path(), &cancel), &json!({}))
            .unwrap();
        assert_eq!(out.content, "zdir/\na.txt\nb.txt\n");
    }

    /// Remembers what it was asked to keep, and can be made to fail.
    #[derive(Debug, Default)]
    struct Recorder {
        kept: std::sync::Mutex<Vec<(std::path::PathBuf, Option<Vec<u8>>)>>,
        fail: bool,
    }

    impl crate::undo::UndoLog for Recorder {
        fn record(&self, path: &Path, previous: Option<&[u8]>) -> io::Result<()> {
            if self.fail {
                return Err(io::Error::other("disk full"));
            }
            self.kept
                .lock()
                .unwrap()
                .push((path.to_path_buf(), previous.map(<[u8]>::to_vec)));
            Ok(())
        }
    }

    #[test]
    fn a_write_keeps_the_previous_contents_for_undo() {
        let dir = TempDir::new();
        std::fs::write(dir.path().join("a.txt"), "old").unwrap();
        let cancel = CancelToken::new();
        let recorder = Recorder::default();
        let ctx = ToolContext {
            workspace: dir.path(),
            cancel: &cancel,
            undo: Some(&recorder),
            hidden: &[],
        };
        WriteFile
            .invoke(&ctx, &json!({"path": "a.txt", "content": "new"}))
            .unwrap();
        let kept = recorder.kept.lock().unwrap();
        assert_eq!(kept[0].1.as_deref(), Some(&b"old"[..]));
        assert_eq!(
            std::fs::read_to_string(dir.path().join("a.txt")).unwrap(),
            "new"
        );
    }

    #[test]
    fn a_new_file_is_recorded_as_having_no_previous_state() {
        let dir = TempDir::new();
        let cancel = CancelToken::new();
        let recorder = Recorder::default();
        let ctx = ToolContext {
            workspace: dir.path(),
            cancel: &cancel,
            undo: Some(&recorder),
            hidden: &[],
        };
        WriteFile
            .invoke(&ctx, &json!({"path": "fresh.txt", "content": "hi"}))
            .unwrap();
        assert_eq!(recorder.kept.lock().unwrap()[0].1, None);
    }

    #[cfg(unix)]
    #[test]
    fn write_file_keeps_the_previous_permission_bits() {
        use std::os::unix::fs::PermissionsExt;
        let dir = TempDir::new();
        let path = dir.path().join("run.sh");
        fs::write(&path, "#!/bin/sh\n").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        WriteFile
            .invoke(
                &ctx(dir.path(), &CancelToken::new()),
                &json!({"path": "run.sh", "content": "#!/bin/sh\necho hi\n"}),
            )
            .unwrap();
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o755
        );
    }

    #[cfg(unix)]
    #[test]
    fn write_file_refuses_a_symbolic_link_target() {
        let dir = TempDir::new();
        let outside = TempDir::new();
        let secret = outside.path().join("secret.txt");
        fs::write(&secret, "do not replace").unwrap();
        std::os::unix::fs::symlink(&secret, dir.path().join("link.txt")).unwrap();
        let result = WriteFile.invoke(
            &ctx(dir.path(), &CancelToken::new()),
            &json!({"path": "link.txt", "content": "new"}),
        );
        assert!(result.is_err());
        assert_eq!(fs::read_to_string(&secret).unwrap(), "do not replace");
    }

    #[cfg(unix)]
    #[test]
    fn write_file_refuses_a_named_pipe_instead_of_blocking() {
        use std::ffi::CString;
        use std::os::unix::ffi::OsStrExt;
        let dir = TempDir::new();
        let path = dir.path().join("pipe");
        let name = CString::new(path.as_os_str().as_bytes()).unwrap();
        // SAFETY: `name` is a valid NUL-terminated path and `mkfifo` only creates a file.
        assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
        let result = WriteFile.invoke(
            &ctx(dir.path(), &CancelToken::new()),
            &json!({"path": "pipe", "content": "x"}),
        );
        assert!(result.is_err(), "a FIFO must be refused, not opened");
    }

    #[test]
    fn write_file_refuses_a_file_too_large_to_keep_for_undo() {
        let dir = TempDir::new();
        let path = dir.path().join("huge.bin");
        let file = fs::File::create(&path).unwrap();
        file.set_len(MAX_PREVIOUS_BYTES + 1).unwrap();
        let result = WriteFile.invoke(
            &ctx(dir.path(), &CancelToken::new()),
            &json!({"path": "huge.bin", "content": "small"}),
        );
        assert!(result.is_err());
        assert_eq!(fs::metadata(&path).unwrap().len(), MAX_PREVIOUS_BYTES + 1);
    }

    #[test]
    fn a_write_that_cannot_be_undone_is_not_made() {
        let dir = TempDir::new();
        std::fs::write(dir.path().join("a.txt"), "keep me").unwrap();
        let cancel = CancelToken::new();
        let recorder = Recorder {
            fail: true,
            ..Default::default()
        };
        let ctx = ToolContext {
            workspace: dir.path(),
            cancel: &cancel,
            undo: Some(&recorder),
            hidden: &[],
        };
        let error = WriteFile
            .invoke(&ctx, &json!({"path": "a.txt", "content": "changed"}))
            .unwrap_err();
        assert!(error.to_string().contains("not made"), "{error}");
        assert_eq!(
            std::fs::read_to_string(dir.path().join("a.txt")).unwrap(),
            "keep me"
        );
    }

    #[test]
    fn the_approval_preview_shows_what_the_write_changes() {
        let dir = TempDir::new();
        std::fs::write(dir.path().join("a.txt"), "one\ntwo\n").unwrap();
        let cancel = CancelToken::new();
        let ctx = ToolContext {
            workspace: dir.path(),
            cancel: &cancel,
            undo: None,
            hidden: &[],
        };
        let preview = WriteFile
            .preview(&ctx, &json!({"path": "a.txt", "content": "one\n2\n"}))
            .unwrap();
        assert!(
            preview.contains("-two") && preview.contains("+2"),
            "{preview}"
        );
    }
}
