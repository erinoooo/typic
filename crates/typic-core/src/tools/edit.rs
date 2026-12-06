//! Surgical editing: replace an exact string, or apply a multi-file patch.
//!
//! Both tools reuse [`WriteFile`] for the actual write, so the same path checks, atomic
//! replacement, approval preview, and undo recording apply.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use super::fs::WriteFile;
use super::{is_hidden, required_str, resolve_existing, resolve_new};
use crate::permission::Capability;
use crate::tool::{Tool, ToolContext, ToolError, ToolOutput};

/// Files larger than this are not edited through the exact-string tool.
const MAX_EDIT_BYTES: u64 = 8 * 1024 * 1024;
/// One patch may not name more files than this.
const MAX_PATCH_FILES: usize = 40;
/// A patch larger than this is refused before parsing.
const MAX_PATCH_BYTES: usize = 4 * 1024 * 1024;
/// Lines of a change shown in the approval question.
const PREVIEW_LINES: usize = 40;

fn read_text(path: &Path, raw: &str) -> Result<String, ToolError> {
    let metadata =
        fs::metadata(path).map_err(|e| ToolError::Failed(format!("cannot read `{raw}`: {e}")))?;
    if !metadata.is_file() {
        return Err(ToolError::Failed(format!("`{raw}` is not a regular file")));
    }
    if metadata.len() > MAX_EDIT_BYTES {
        return Err(ToolError::Failed(format!(
            "`{raw}` is {} bytes; edits are limited to {MAX_EDIT_BYTES} bytes",
            metadata.len()
        )));
    }
    let bytes =
        fs::read(path).map_err(|e| ToolError::Failed(format!("cannot read `{raw}`: {e}")))?;
    if bytes.contains(&0) {
        return Err(ToolError::Failed(format!(
            "`{raw}` looks like a binary file"
        )));
    }
    String::from_utf8(bytes).map_err(|_| ToolError::Failed(format!("`{raw}` is not valid UTF-8")))
}

/// Counts non-overlapping occurrences of `needle` in `haystack`.
fn occurrences(haystack: &str, needle: &str) -> usize {
    if needle.is_empty() {
        return 0;
    }
    haystack.match_indices(needle).count()
}

pub struct EditFile;

impl Tool for EditFile {
    fn name(&self) -> &str {
        "edit_file"
    }

    fn description(&self) -> &str {
        "Replace an exact string in a UTF-8 file inside the workspace. `old_string` must \
         match exactly once unless `replace_all` is true. Prefer this over rewriting a whole \
         file; include enough surrounding text to make the match unique."
    }

    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "path": {"type": "string", "description": "File path relative to the workspace root."},
                "old_string": {"type": "string", "description": "Exact text to replace, including indentation."},
                "new_string": {"type": "string", "description": "Replacement text."},
                "replace_all": {"type": "boolean", "description": "Replace every occurrence. Default false."}
            },
            "required": ["path", "old_string", "new_string"],
            "additionalProperties": false
        })
    }

    fn capability(&self) -> Capability {
        Capability::FsWrite
    }

    fn describe(&self, arguments: &Value) -> String {
        let path = arguments.get("path").and_then(Value::as_str).unwrap_or("?");
        let replacements = arguments
            .get("replace_all")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        if replacements {
            format!("edit {path} (every occurrence)")
        } else {
            format!("edit {path}")
        }
    }

    fn preview(&self, ctx: &ToolContext<'_>, args: &Value) -> Option<String> {
        let raw = args.get("path").and_then(Value::as_str)?;
        let old = args.get("old_string").and_then(Value::as_str)?;
        let new = args.get("new_string").and_then(Value::as_str)?;
        let target = resolve_existing(ctx.workspace, raw, ctx.hidden).ok()?;
        let old_text = read_text(&target, raw).ok()?;
        let replace_all = args
            .get("replace_all")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        if occurrences(&old_text, old) == 0 {
            return Some(format!("`{old}` was not found in {raw}"));
        }
        let updated = if replace_all {
            old_text.replace(old, new)
        } else {
            old_text.replacen(old, new, 1)
        };
        Some(super::diff::unified(&old_text, &updated, 2, PREVIEW_LINES))
    }

    fn invoke(&self, ctx: &ToolContext<'_>, args: &Value) -> Result<ToolOutput, ToolError> {
        if ctx.cancel.is_cancelled() {
            return Err(ToolError::Cancelled);
        }
        let raw = required_str(args, "path")?;
        let old = required_str(args, "old_string")?;
        let new = required_str(args, "new_string")?;
        if old.is_empty() {
            return Err(ToolError::InvalidArguments(
                "`old_string` must not be empty".into(),
            ));
        }
        if old == new {
            return Err(ToolError::InvalidArguments(
                "`old_string` and `new_string` are the same".into(),
            ));
        }
        let target = resolve_existing(ctx.workspace, raw, ctx.hidden)?;
        let text = read_text(&target, raw)?;
        let found = occurrences(&text, old);
        if found == 0 {
            return Err(ToolError::Failed(format!(
                "`{old}` was not found in {raw}; read the file again and copy the exact text"
            )));
        }
        let replace_all = args
            .get("replace_all")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        if found > 1 && !replace_all {
            return Err(ToolError::Failed(format!(
                "`old_string` occurs {found} times in {raw}; include more surrounding text or set replace_all"
            )));
        }
        let updated = if replace_all {
            text.replace(old, new)
        } else {
            text.replacen(old, new, 1)
        };
        WriteFile
            .invoke(ctx, &json!({"path": raw, "content": updated}))
            .map(|_| {
                ToolOutput::ok(format!(
                    "edited {raw}: {} replacement{}",
                    if replace_all { found } else { 1 },
                    if replace_all && found != 1 { "s" } else { "" }
                ))
            })
    }
}

#[derive(Debug)]
enum PatchOp {
    Update { path: String, hunks: Vec<Hunk> },
    Add { path: String, content: String },
    Delete { path: String },
}

#[derive(Debug)]
struct Hunk {
    old: Vec<String>,
    new: Vec<String>,
}

pub struct ApplyPatch;

impl ApplyPatch {
    fn parse(patch: &str) -> Result<Vec<PatchOp>, ToolError> {
        let mut ops: Vec<PatchOp> = Vec::new();
        let mut current_update: Option<(String, Vec<Hunk>)> = None;
        let mut current_add: Option<(String, Vec<String>)> = None;
        let mut current_hunk: Option<(Vec<String>, Vec<String>)> = None;

        fn finish_hunk(
            current_update: &mut Option<(String, Vec<Hunk>)>,
            current_hunk: &mut Option<(Vec<String>, Vec<String>)>,
        ) {
            if let (Some((_, hunks)), Some((old, new))) = (current_update, current_hunk.take()) {
                if !old.is_empty() || !new.is_empty() {
                    hunks.push(Hunk { old, new });
                }
            }
        }

        for line in patch.lines() {
            if line.starts_with("*** Begin Patch") || line.starts_with("*** End Patch") {
                continue;
            }
            if line.starts_with("*** Update File: ") {
                finish_hunk(&mut current_update, &mut current_hunk);
                if let Some((path, hunks)) = current_update.take() {
                    ops.push(PatchOp::Update { path, hunks });
                }
                if let Some((path, lines)) = current_add.take() {
                    ops.push(PatchOp::Add {
                        path,
                        content: lines.join("\n"),
                    });
                }
                current_update = Some((
                    line.strip_prefix("*** Update File: ")
                        .unwrap_or("")
                        .trim()
                        .to_owned(),
                    Vec::new(),
                ));
                continue;
            }
            if line.starts_with("*** Add File: ") {
                finish_hunk(&mut current_update, &mut current_hunk);
                if let Some((path, hunks)) = current_update.take() {
                    ops.push(PatchOp::Update { path, hunks });
                }
                if let Some((path, lines)) = current_add.take() {
                    ops.push(PatchOp::Add {
                        path,
                        content: lines.join("\n"),
                    });
                }
                current_add = Some((
                    line.strip_prefix("*** Add File: ")
                        .unwrap_or("")
                        .trim()
                        .to_owned(),
                    Vec::new(),
                ));
                continue;
            }
            if line.starts_with("*** Delete File: ") {
                finish_hunk(&mut current_update, &mut current_hunk);
                if let Some((path, hunks)) = current_update.take() {
                    ops.push(PatchOp::Update { path, hunks });
                }
                if let Some((path, lines)) = current_add.take() {
                    ops.push(PatchOp::Add {
                        path,
                        content: lines.join("\n"),
                    });
                }
                ops.push(PatchOp::Delete {
                    path: line
                        .strip_prefix("*** Delete File: ")
                        .unwrap_or("")
                        .trim()
                        .to_owned(),
                });
                continue;
            }
            if line.starts_with("*** Move to:") {
                return Err(ToolError::InvalidArguments(
                    "`*** Move to:` is not supported; use a delete and an add".into(),
                ));
            }
            if line.starts_with("@@") {
                finish_hunk(&mut current_update, &mut current_hunk);
                if current_update.is_some() {
                    current_hunk = Some((Vec::new(), Vec::new()));
                }
                continue;
            }
            if let Some((_, lines)) = current_add.as_mut() {
                if let Some(rest) = line.strip_prefix('+') {
                    lines.push(rest.to_owned());
                } else if line.is_empty() {
                    lines.push(String::new());
                } else {
                    return Err(ToolError::InvalidArguments(
                        "added-file lines must start with `+`".into(),
                    ));
                }
                continue;
            }
            if let Some((old, new)) = current_hunk.as_mut() {
                if let Some(rest) = line.strip_prefix('-') {
                    old.push(rest.to_owned());
                } else if let Some(rest) = line.strip_prefix('+') {
                    new.push(rest.to_owned());
                } else if let Some(rest) = line.strip_prefix(' ') {
                    old.push(rest.to_owned());
                    new.push(rest.to_owned());
                } else if line.is_empty() {
                    old.push(String::new());
                    new.push(String::new());
                } else {
                    return Err(ToolError::InvalidArguments(format!(
                        "unrecognised patch line: {line}"
                    )));
                }
            } else if !line.trim().is_empty() && current_update.is_none() {
                return Err(ToolError::InvalidArguments(
                    "a patch line appeared before any file header".into(),
                ));
            }
        }
        finish_hunk(&mut current_update, &mut current_hunk);
        if let Some((path, hunks)) = current_update.take() {
            ops.push(PatchOp::Update { path, hunks });
        }
        if let Some((path, lines)) = current_add.take() {
            ops.push(PatchOp::Add {
                path,
                content: lines.join("\n"),
            });
        }
        if ops.is_empty() {
            return Err(ToolError::InvalidArguments(
                "the patch names no files".into(),
            ));
        }
        if ops.len() > MAX_PATCH_FILES {
            return Err(ToolError::Failed(format!(
                "the patch names {} files; the limit is {MAX_PATCH_FILES}",
                ops.len()
            )));
        }
        Ok(ops)
    }

    fn apply_hunks(text: &str, hunks: &[Hunk], raw: &str) -> Result<String, ToolError> {
        let trailing_newline = text.ends_with('\n');
        let mut lines: Vec<String> = text.lines().map(str::to_owned).collect();
        for hunk in hunks {
            if hunk.old.is_empty() {
                return Err(ToolError::Failed(format!(
                    "an update to {raw} has no context or removed lines"
                )));
            }
            let mut matches = Vec::new();
            if hunk.old.len() > lines.len() {
                // No match.
            } else {
                for start in 0..=lines.len() - hunk.old.len() {
                    if lines[start..start + hunk.old.len()] == hunk.old[..] {
                        matches.push(start);
                    }
                }
            }
            let start = match matches.as_slice() {
                [] => {
                    return Err(ToolError::Failed(format!(
                        "a patch hunk for {raw} did not match the file; read it again"
                    )));
                }
                [start] => *start,
                _ => {
                    return Err(ToolError::Failed(format!(
                        "a patch hunk for {raw} matches {} places; include more context",
                        matches.len()
                    )));
                }
            };
            lines.splice(start..start + hunk.old.len(), hunk.new.iter().cloned());
        }
        let mut result = lines.join("\n");
        if trailing_newline && !result.is_empty() {
            result.push('\n');
        }
        Ok(result)
    }
}

impl Tool for ApplyPatch {
    fn name(&self) -> &str {
        "apply_patch"
    }

    fn description(&self) -> &str {
        "Apply a multi-file patch. Use the `*** Begin Patch` format with `*** Update File:`, \
         `*** Add File:` and `*** Delete File:` sections. Update hunks use `@@`, then lines \
         prefixed with `-`, `+` or a space for context. Every path is checked before writing."
    }

    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "patch": {"type": "string", "description": "The patch text."}
            },
            "required": ["patch"],
            "additionalProperties": false
        })
    }

    fn capability(&self) -> Capability {
        Capability::FsWrite
    }

    fn describe(&self, arguments: &Value) -> String {
        let bytes = arguments
            .get("patch")
            .and_then(Value::as_str)
            .map(str::len)
            .unwrap_or(0);
        format!("apply patch ({bytes} bytes)")
    }

    fn preview(&self, ctx: &ToolContext<'_>, args: &Value) -> Option<String> {
        let patch = args.get("patch").and_then(Value::as_str)?;
        let ops = Self::parse(patch).ok()?;
        let mut out = String::new();
        for op in &ops {
            match op {
                PatchOp::Update { path, hunks } => {
                    out.push_str(&format!("update {path} ({} hunk(s))\n", hunks.len()));
                    if let Ok(target) = resolve_existing(ctx.workspace, path, ctx.hidden) {
                        if let Ok(old) = read_text(&target, path) {
                            if let Ok(new) = Self::apply_hunks(&old, hunks, path) {
                                out.push_str(&super::diff::unified(&old, &new, 1, PREVIEW_LINES));
                                out.push('\n');
                            }
                        }
                    }
                }
                PatchOp::Add { path, content } => {
                    out.push_str(&format!("add {path} ({} bytes)\n", content.len()));
                }
                PatchOp::Delete { path } => out.push_str(&format!("delete {path}\n")),
            }
        }
        Some(out)
    }

    fn invoke(&self, ctx: &ToolContext<'_>, args: &Value) -> Result<ToolOutput, ToolError> {
        if ctx.cancel.is_cancelled() {
            return Err(ToolError::Cancelled);
        }
        let patch = required_str(args, "patch")?;
        if patch.len() > MAX_PATCH_BYTES {
            return Err(ToolError::Failed(format!(
                "the patch is {} bytes; the limit is {MAX_PATCH_BYTES}",
                patch.len()
            )));
        }
        let ops = Self::parse(patch)?;

        // Compute every final state first, so a bad path or hunk fails before any write.
        let mut changes: BTreeMap<PathBuf, Option<String>> = BTreeMap::new();
        let mut names: BTreeMap<PathBuf, String> = BTreeMap::new();
        for op in ops {
            match op {
                PatchOp::Update { path, hunks } => {
                    let target = resolve_existing(ctx.workspace, &path, ctx.hidden)?;
                    if is_hidden(&target, ctx.hidden) {
                        return Err(ToolError::Failed(format!(
                            "`{path}` is kept private by the host"
                        )));
                    }
                    let current = changes
                        .get(&target)
                        .and_then(|state| state.clone())
                        .unwrap_or(read_text(&target, &path)?);
                    let updated = Self::apply_hunks(&current, &hunks, &path)?;
                    names.insert(target.clone(), path);
                    changes.insert(target, Some(updated));
                }
                PatchOp::Add { path, content } => {
                    let target = resolve_new(ctx.workspace, &path, ctx.hidden)?;
                    if target.exists() {
                        return Err(ToolError::Failed(format!(
                            "`{path}` already exists; use an update instead"
                        )));
                    }
                    names.insert(target.clone(), path);
                    changes.insert(target, Some(content));
                }
                PatchOp::Delete { path } => {
                    let target = resolve_existing(ctx.workspace, &path, ctx.hidden)?;
                    if !target.is_file() {
                        return Err(ToolError::Failed(format!("`{path}` is not a regular file")));
                    }
                    names.insert(target.clone(), path);
                    changes.insert(target, None);
                }
            }
        }

        let total = changes.len();
        for (target, content) in changes {
            let raw = names.get(&target).cloned().unwrap_or_else(|| {
                target
                    .strip_prefix(ctx.workspace)
                    .unwrap_or(&target)
                    .display()
                    .to_string()
            });
            match content {
                Some(content) => {
                    WriteFile.invoke(ctx, &json!({"path": raw, "content": content}))?;
                }
                None => {
                    let previous = fs::read(&target).map_err(|e| {
                        ToolError::Failed(format!("cannot read `{raw}` before deleting it: {e}"))
                    })?;
                    if let Some(undo) = ctx.undo {
                        undo.record(&target, Some(&previous)).map_err(|error| {
                            ToolError::Failed(format!(
                                "could not keep an undo copy of `{raw}`, so it was not deleted: {error}"
                            ))
                        })?;
                    }
                    fs::remove_file(&target)
                        .map_err(|e| ToolError::Failed(format!("cannot delete `{raw}`: {e}")))?;
                }
            }
        }
        Ok(ToolOutput::ok(format!(
            "applied a patch to {total} file(s)"
        )))
    }
}

/// Parses a simple `old`/`new` pair, used by tests and future callers.
#[allow(dead_code)]
fn _pair(old: &str, new: &str) -> Hunk {
    Hunk {
        old: old.lines().map(str::to_owned).collect(),
        new: new.lines().map(str::to_owned).collect(),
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
    fn edit_replaces_one_exact_string() {
        let dir = TempDir::new();
        fs::write(dir.path().join("f.txt"), "alpha\nbeta\ngamma\n").unwrap();
        let cancel = CancelToken::new();
        let out = EditFile
            .invoke(
                &ctx(dir.path(), &cancel),
                &json!({"path": "f.txt", "old_string": "beta", "new_string": "BETA"}),
            )
            .unwrap();
        assert!(out.content.contains("edited f.txt"));
        assert_eq!(
            fs::read_to_string(dir.path().join("f.txt")).unwrap(),
            "alpha\nBETA\ngamma\n"
        );
    }

    #[test]
    fn edit_refuses_an_ambiguous_match() {
        let dir = TempDir::new();
        fs::write(dir.path().join("f.txt"), "x\nx\n").unwrap();
        let cancel = CancelToken::new();
        let error = EditFile
            .invoke(
                &ctx(dir.path(), &cancel),
                &json!({"path": "f.txt", "old_string": "x", "new_string": "y"}),
            )
            .unwrap_err();
        assert!(error.to_string().contains("occurs 2 times"), "{error}");
    }

    #[test]
    fn edit_replace_all_replaces_every_occurrence() {
        let dir = TempDir::new();
        fs::write(dir.path().join("f.txt"), "x x x\n").unwrap();
        let cancel = CancelToken::new();
        EditFile
            .invoke(
                &ctx(dir.path(), &cancel),
                &json!({"path": "f.txt", "old_string": "x", "new_string": "y", "replace_all": true}),
            )
            .unwrap();
        assert_eq!(
            fs::read_to_string(dir.path().join("f.txt")).unwrap(),
            "y y y\n"
        );
    }

    #[test]
    fn patch_updates_and_adds_files() {
        let dir = TempDir::new();
        fs::write(dir.path().join("a.txt"), "one\ntwo\nthree\n").unwrap();
        let cancel = CancelToken::new();
        let patch = "*** Begin Patch\n*** Update File: a.txt\n@@\n one\n-two\n+TWO\n three\n*** Add File: b.txt\n+hello\n+world\n*** End Patch\n";
        ApplyPatch
            .invoke(&ctx(dir.path(), &cancel), &json!({"patch": patch}))
            .unwrap();
        assert_eq!(
            fs::read_to_string(dir.path().join("a.txt")).unwrap(),
            "one\nTWO\nthree\n"
        );
        assert_eq!(
            fs::read_to_string(dir.path().join("b.txt")).unwrap(),
            "hello\nworld"
        );
    }

    #[test]
    fn patch_rejects_a_path_outside_the_workspace() {
        let dir = TempDir::new();
        let cancel = CancelToken::new();
        let patch = "*** Begin Patch\n*** Add File: ../escape.txt\n+x\n*** End Patch\n";
        let error = ApplyPatch
            .invoke(&ctx(dir.path(), &cancel), &json!({"patch": patch}))
            .unwrap_err();
        assert!(error.to_string().contains("outside"), "{error}");
    }

    #[test]
    fn patch_removes_a_file() {
        let dir = TempDir::new();
        fs::write(dir.path().join("gone.txt"), "bye\n").unwrap();
        let cancel = CancelToken::new();
        let patch = "*** Begin Patch\n*** Delete File: gone.txt\n*** End Patch\n";
        ApplyPatch
            .invoke(&ctx(dir.path(), &cancel), &json!({"patch": patch}))
            .unwrap();
        assert!(!dir.path().join("gone.txt").exists());
    }
}
