//! Fast, bounded repository search: regular-expression grep and glob file discovery.
//!
//! Both tools walk with the `ignore` crate, so `.gitignore`, `.ignore`, and hidden-directory
//! rules behave the way developers expect. Results are capped before they reach the model.

use std::fs;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};

use globset::{Glob, GlobMatcher};
use ignore::WalkBuilder;
use regex::RegexBuilder;
use serde_json::{Value, json};

use super::{is_hidden, is_sensitive, optional_str, optional_u64, required_str, resolve_existing};
use crate::permission::Capability;
use crate::tool::{Tool, ToolContext, ToolError, ToolOutput};

const MAX_MATCHES: usize = 200;
const MAX_FILES_SCANNED: usize = 20_000;
const MAX_FILE_BYTES: u64 = 2 * 1024 * 1024;
const MAX_OUTPUT_BYTES: usize = 96 * 1024;
const MAX_GLOB_RESULTS: usize = 2_000;

fn walker(root: &Path, include_ignored: bool) -> WalkBuilder {
    let mut builder = WalkBuilder::new(root);
    builder
        .hidden(true)
        .ignore(!include_ignored)
        .git_ignore(!include_ignored)
        .git_global(!include_ignored)
        .git_exclude(!include_ignored)
        .require_git(false)
        .follow_links(false)
        .max_filesize(Some(MAX_FILE_BYTES));
    builder
}

fn glob_matcher(pattern: Option<&str>) -> Result<Option<GlobMatcher>, ToolError> {
    match pattern {
        None | Some("") => Ok(None),
        Some(pattern) => Glob::new(pattern)
            .map(|glob| Some(glob.compile_matcher()))
            .map_err(|e| ToolError::InvalidArguments(format!("invalid glob `{pattern}`: {e}"))),
    }
}

fn display_path(root: &Path, path: &Path) -> String {
    path.strip_prefix(root)
        .unwrap_or(path)
        .display()
        .to_string()
}

fn skip_file(path: &Path, hidden: &[PathBuf]) -> bool {
    is_hidden(path, hidden)
        || is_sensitive(path)
        || path
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.starts_with(".typic-"))
}

pub struct Grep;

impl Tool for Grep {
    fn name(&self) -> &str {
        "grep"
    }

    fn description(&self) -> &str {
        "Search file contents inside the workspace with a regular expression. Respects \
         .gitignore and skips binary files. Returns path, line number, and context lines. \
         Use this instead of running grep through a shell."
    }

    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "pattern": {"type": "string", "description": "Regular expression to search for."},
                "path": {"type": "string", "description": "File or directory to search, relative to the workspace. Default \".\"."},
                "glob": {"type": "string", "description": "Only search files whose relative path matches this glob, for example `**/*.rs`."},
                "case_sensitive": {"type": "boolean", "description": "Match case exactly. Default true."},
                "fixed_strings": {"type": "boolean", "description": "Treat the pattern as literal text. Default false."},
                "context_lines": {"type": "integer", "minimum": 0, "maximum": 5, "description": "Lines of context around each match. Default 0."},
                "max_results": {"type": "integer", "minimum": 1, "maximum": 500, "description": "Most matching lines to return. Default 200."},
                "include_ignored": {"type": "boolean", "description": "Also search files ignored by .gitignore. Default false."}
            },
            "required": ["pattern"],
            "additionalProperties": false
        })
    }

    fn capability(&self) -> Capability {
        Capability::FsRead
    }

    fn describe(&self, arguments: &Value) -> String {
        let pattern = arguments
            .get("pattern")
            .and_then(Value::as_str)
            .unwrap_or("?");
        let path = arguments.get("path").and_then(Value::as_str).unwrap_or(".");
        format!("search for `{pattern}` in {path}")
    }

    fn invoke(&self, ctx: &ToolContext<'_>, args: &Value) -> Result<ToolOutput, ToolError> {
        if ctx.cancel.is_cancelled() {
            return Err(ToolError::Cancelled);
        }
        let pattern = required_str(args, "pattern")?;
        if pattern.is_empty() {
            return Err(ToolError::InvalidArguments(
                "`pattern` must not be empty".into(),
            ));
        }
        let case_sensitive = args
            .get("case_sensitive")
            .and_then(Value::as_bool)
            .unwrap_or(true);
        let fixed = args
            .get("fixed_strings")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let regex_text = if fixed {
            regex::escape(pattern)
        } else {
            pattern.to_owned()
        };
        let regex = RegexBuilder::new(&regex_text)
            .case_insensitive(!case_sensitive)
            .build()
            .map_err(|e| ToolError::InvalidArguments(format!("invalid regular expression: {e}")))?;
        let context = optional_u64(args, "context_lines")?.unwrap_or(0).min(5) as usize;
        let max_results = optional_u64(args, "max_results")?
            .unwrap_or(MAX_MATCHES as u64)
            .clamp(1, 500) as usize;
        let include_ignored = args
            .get("include_ignored")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let root_raw = optional_str(args, "path")?.unwrap_or(".");
        let root = resolve_existing(ctx.workspace, root_raw, ctx.hidden)?;
        let wanted = glob_matcher(optional_str(args, "glob")?)?;

        let mut out = String::new();
        let mut matches = 0usize;
        let mut files = 0usize;
        let mut capped = false;

        let mut search_one = |path: &Path, out: &mut String| -> Result<bool, ToolError> {
            if skip_file(path, ctx.hidden) {
                return Ok(true);
            }
            if let Some(matcher) = &wanted {
                let relative = path.strip_prefix(ctx.workspace).unwrap_or(path);
                if !matcher.is_match(relative) {
                    return Ok(true);
                }
            }
            let file = match fs::File::open(path) {
                Ok(file) => file,
                Err(_) => return Ok(true),
            };
            let reader = BufReader::new(file);
            let mut lines: Vec<String> = Vec::new();
            for line in reader.lines() {
                if ctx.cancel.is_cancelled() {
                    return Err(ToolError::Cancelled);
                }
                match line {
                    Ok(line) => lines.push(line),
                    Err(_) => break,
                }
            }
            if lines.iter().any(|line| line.contains('\0')) {
                return Ok(true);
            }
            let display = display_path(ctx.workspace, path);
            let mut last_printed: Option<usize> = None;
            for (index, line) in lines.iter().enumerate() {
                if !regex.is_match(line) {
                    continue;
                }
                if matches >= max_results || out.len() >= MAX_OUTPUT_BYTES {
                    capped = true;
                    return Ok(false);
                }
                let start = index.saturating_sub(context);
                let end = (index + context + 1).min(lines.len());
                for (context_index, line) in lines.iter().enumerate().take(end).skip(start) {
                    if last_printed.is_some_and(|last| context_index <= last) {
                        continue;
                    }
                    if context_index == index {
                        out.push_str(&format!("{display}:{}: {line}\n", context_index + 1,));
                    } else {
                        out.push_str(&format!("{display}-{}- {line}\n", context_index + 1,));
                    }
                    last_printed = Some(context_index);
                }
                matches += 1;
            }
            Ok(true)
        };

        if root.is_file() {
            search_one(&root, &mut out)?;
        } else {
            for entry in walker(&root, include_ignored).build() {
                if ctx.cancel.is_cancelled() {
                    return Err(ToolError::Cancelled);
                }
                let Ok(entry) = entry else { continue };
                if !entry.file_type().is_some_and(|kind| kind.is_file()) {
                    continue;
                }
                files += 1;
                if files > MAX_FILES_SCANNED {
                    capped = true;
                    break;
                }
                if !search_one(entry.path(), &mut out)? {
                    break;
                }
            }
        }

        if matches == 0 {
            return Ok(ToolOutput::ok(format!("no matches for `{pattern}`")));
        }
        if capped {
            out.push_str(&format!(
                "[stopped after {matches} matches; narrow the pattern or path]\n"
            ));
        }
        Ok(ToolOutput::ok(out))
    }
}

pub struct GlobFiles;

impl Tool for GlobFiles {
    fn name(&self) -> &str {
        "glob"
    }

    fn description(&self) -> &str {
        "List files inside the workspace whose paths match a glob, such as `**/*.rs` or \
         `src/**/test_*.py`. Respects .gitignore and skips hidden directories. Use this to \
         find files by name."
    }

    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "pattern": {"type": "string", "description": "Glob pattern matched against paths relative to the workspace."},
                "path": {"type": "string", "description": "Directory to search, relative to the workspace. Default \".\"."},
                "include_dirs": {"type": "boolean", "description": "Include matching directories. Default false."},
                "include_ignored": {"type": "boolean", "description": "Also list files ignored by .gitignore. Default false."}
            },
            "required": ["pattern"],
            "additionalProperties": false
        })
    }

    fn capability(&self) -> Capability {
        Capability::FsRead
    }

    fn describe(&self, arguments: &Value) -> String {
        let pattern = arguments
            .get("pattern")
            .and_then(Value::as_str)
            .unwrap_or("?");
        format!("find files matching `{pattern}`")
    }

    fn invoke(&self, ctx: &ToolContext<'_>, args: &Value) -> Result<ToolOutput, ToolError> {
        if ctx.cancel.is_cancelled() {
            return Err(ToolError::Cancelled);
        }
        let pattern = required_str(args, "pattern")?;
        let matcher = Glob::new(pattern)
            .map_err(|e| ToolError::InvalidArguments(format!("invalid glob `{pattern}`: {e}")))?
            .compile_matcher();
        let root_raw = optional_str(args, "path")?.unwrap_or(".");
        let root = resolve_existing(ctx.workspace, root_raw, ctx.hidden)?;
        let include_dirs = args
            .get("include_dirs")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let include_ignored = args
            .get("include_ignored")
            .and_then(Value::as_bool)
            .unwrap_or(false);

        let mut found: Vec<(bool, String)> = Vec::new();
        let add = |path: &Path, is_dir: bool, found: &mut Vec<(bool, String)>| {
            if skip_file(path, ctx.hidden) {
                return;
            }
            let relative = path.strip_prefix(ctx.workspace).unwrap_or(path);
            if matcher.is_match(relative) {
                found.push((is_dir, display_path(ctx.workspace, path)));
            }
        };

        if root.is_file() {
            add(&root, false, &mut found);
        } else {
            for entry in walker(&root, include_ignored).build() {
                if ctx.cancel.is_cancelled() {
                    return Err(ToolError::Cancelled);
                }
                let Ok(entry) = entry else { continue };
                let is_dir = entry.file_type().is_some_and(|kind| kind.is_dir());
                if is_dir && !include_dirs {
                    continue;
                }
                if !entry
                    .file_type()
                    .is_some_and(|kind| kind.is_file() || kind.is_dir())
                {
                    continue;
                }
                add(entry.path(), is_dir, &mut found);
                if found.len() >= MAX_GLOB_RESULTS {
                    break;
                }
            }
        }

        found.sort_by(|a, b| a.1.cmp(&b.1));
        if found.is_empty() {
            return Ok(ToolOutput::ok(format!("no files match `{pattern}`")));
        }
        let mut out = String::new();
        for (is_dir, path) in found.iter().take(MAX_GLOB_RESULTS) {
            out.push_str(path);
            if *is_dir {
                out.push('/');
            }
            out.push('\n');
        }
        if found.len() >= MAX_GLOB_RESULTS {
            out.push_str(&format!(
                "[stopped after {MAX_GLOB_RESULTS} matches; narrow the pattern]\n"
            ));
        }
        Ok(ToolOutput::ok(out))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cancel::CancelToken;
    use crate::test_util::TempDir;
    use std::fs;

    fn ctx<'a>(workspace: &'a Path, cancel: &'a CancelToken) -> ToolContext<'a> {
        ToolContext {
            workspace,
            cancel,
            undo: None,
            hidden: &[],
        }
    }

    #[test]
    fn grep_finds_lines_with_numbers_and_context() {
        let dir = TempDir::new();
        fs::write(dir.path().join("a.txt"), "one\ntwo\nthree\n").unwrap();
        let cancel = CancelToken::new();
        let out = Grep
            .invoke(
                &ctx(dir.path(), &cancel),
                &json!({"pattern": "two", "context_lines": 1}),
            )
            .unwrap();
        assert!(out.content.contains("a.txt:2: two"), "{}", out.content);
        assert!(out.content.contains("a.txt-1- one"), "{}", out.content);
        assert!(out.content.contains("a.txt-3- three"), "{}", out.content);
    }

    #[test]
    fn grep_respects_gitignore() {
        let dir = TempDir::new();
        fs::write(dir.path().join(".gitignore"), "ignored.txt\n").unwrap();
        fs::write(dir.path().join("ignored.txt"), "needle\n").unwrap();
        fs::write(dir.path().join("kept.txt"), "needle\n").unwrap();
        let cancel = CancelToken::new();
        let out = Grep
            .invoke(&ctx(dir.path(), &cancel), &json!({"pattern": "needle"}))
            .unwrap();
        assert!(out.content.contains("kept.txt"));
        assert!(!out.content.contains("ignored.txt"));
    }

    #[test]
    fn grep_skips_secret_bearing_files() {
        let dir = TempDir::new();
        fs::write(dir.path().join(".env"), "TOKEN=needle\n").unwrap();
        fs::write(dir.path().join("notes.txt"), "needle\n").unwrap();
        let cancel = CancelToken::new();
        let out = Grep
            .invoke(&ctx(dir.path(), &cancel), &json!({"pattern": "needle"}))
            .unwrap();
        assert!(out.content.contains("notes.txt"));
        assert!(!out.content.contains(".env"));
    }

    #[test]
    fn grep_understands_regex_and_glob_filters() {
        let dir = TempDir::new();
        fs::create_dir(dir.path().join("src")).unwrap();
        fs::write(dir.path().join("src/lib.rs"), "fn main() {}\n").unwrap();
        fs::write(dir.path().join("src/lib.py"), "def main():\n").unwrap();
        let cancel = CancelToken::new();
        let out = Grep
            .invoke(
                &ctx(dir.path(), &cancel),
                &json!({"pattern": "fn\\s+main", "glob": "**/*.rs"}),
            )
            .unwrap();
        assert!(out.content.contains("lib.rs"));
        assert!(!out.content.contains("lib.py"));
    }

    #[test]
    fn glob_lists_matching_files() {
        let dir = TempDir::new();
        fs::create_dir(dir.path().join("src")).unwrap();
        fs::write(dir.path().join("src/a.rs"), "").unwrap();
        fs::write(dir.path().join("src/b.py"), "").unwrap();
        let cancel = CancelToken::new();
        let out = GlobFiles
            .invoke(&ctx(dir.path(), &cancel), &json!({"pattern": "**/*.rs"}))
            .unwrap();
        assert_eq!(out.content.trim(), "src/a.rs");
    }
}
