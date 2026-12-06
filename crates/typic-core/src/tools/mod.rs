//! Built-in tools and the argument and path helpers they share.
//!
//! Every built-in tool is optional: the embedding application chooses which to register,
//! so unused tools cost nothing at runtime.

pub mod diff;
pub mod edit;
pub mod exec;
pub mod fs;
pub mod jobs;
pub mod lsp;
pub mod netproxy;
pub mod plan;
pub mod sandbox;
pub mod search;
pub mod shell_policy;
pub mod task;

use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde_json::Value;

use crate::tool::{Tool, ToolError};

/// Names of all built-in tools.
pub const BUILTIN_NAMES: &[&str] = &[
    "read_file",
    "list_dir",
    "write_file",
    "edit_file",
    "apply_patch",
    "grep",
    "glob",
    "update_plan",
    "task",
    "exec_background",
    "job_output",
    "job_kill",
    "job_list",
    "diagnostics",
    "exec",
];

/// What the built-in tools need from the embedding application.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ToolSettings {
    pub sandbox: sandbox::SandboxSettings,
}

/// Instantiates a built-in tool by name.
pub fn builtin(name: &str, settings: &ToolSettings) -> Option<Arc<dyn Tool>> {
    Some(match name {
        "read_file" => Arc::new(fs::ReadFile),
        "list_dir" => Arc::new(fs::ListDir),
        "write_file" => Arc::new(fs::WriteFile),
        "edit_file" => Arc::new(edit::EditFile),
        "apply_patch" => Arc::new(edit::ApplyPatch),
        "grep" => Arc::new(search::Grep),
        "glob" => Arc::new(search::GlobFiles),
        "update_plan" => Arc::new(plan::UpdatePlan),
        "task" => Arc::new(task::Task),
        "exec_background" => Arc::new(jobs::ExecBackground),
        "job_output" => Arc::new(jobs::JobOutput),
        "job_kill" => Arc::new(jobs::JobKill),
        "job_list" => Arc::new(jobs::JobList),
        "diagnostics" => Arc::new(lsp::Diagnostics),
        "exec" => Arc::new(exec::Exec::new(settings.sandbox.clone())),
        _ => return None,
    })
}

pub(crate) fn home_dir() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .filter(|h| !h.is_empty())
        .map(PathBuf::from)
}

pub(crate) fn required_str<'a>(args: &'a Value, key: &str) -> Result<&'a str, ToolError> {
    args.get(key)
        .and_then(Value::as_str)
        .ok_or_else(|| ToolError::InvalidArguments(format!("`{key}` must be a string")))
}

pub(crate) fn optional_str<'a>(args: &'a Value, key: &str) -> Result<Option<&'a str>, ToolError> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(value) => value
            .as_str()
            .map(Some)
            .ok_or_else(|| ToolError::InvalidArguments(format!("`{key}` must be a string"))),
    }
}

pub(crate) fn optional_u64(args: &Value, key: &str) -> Result<Option<u64>, ToolError> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(value) => value.as_u64().map(Some).ok_or_else(|| {
            ToolError::InvalidArguments(format!("`{key}` must be a non-negative integer"))
        }),
    }
}

/// Resolves a path that must already exist inside `workspace`.
///
/// The path is checked lexically first, so the answer is clear even for paths that do not
/// exist, and then canonicalised, so symlinks pointing outside are refused too.
pub(crate) fn resolve_existing(
    workspace: &Path,
    raw: &str,
    hidden: &[PathBuf],
) -> Result<PathBuf, ToolError> {
    let joined = join(workspace, raw);
    ensure_within(workspace, &lexical_normalize(&joined), raw)?;
    let canonical = joined
        .canonicalize()
        .map_err(|e| ToolError::Failed(format!("cannot access `{raw}`: {e}")))?;
    ensure_within(workspace, &canonical, raw)?;
    ensure_not_hidden(&canonical, hidden, raw)?;
    ensure_not_sensitive(&canonical, raw)?;
    Ok(canonical)
}

/// Resolves a path that may not exist yet. Its parent directory must exist inside `workspace`.
pub(crate) fn resolve_new(
    workspace: &Path,
    raw: &str,
    hidden: &[PathBuf],
) -> Result<PathBuf, ToolError> {
    let joined = join(workspace, raw);
    ensure_within(workspace, &lexical_normalize(&joined), raw)?;
    let file_name = joined
        .file_name()
        .ok_or_else(|| ToolError::Failed(format!("`{raw}` does not name a file")))?
        .to_owned();
    let parent = joined
        .parent()
        .unwrap_or(workspace)
        .canonicalize()
        .map_err(|e| ToolError::Failed(format!("cannot access the parent of `{raw}`: {e}")))?;
    ensure_within(workspace, &parent, raw)?;
    let target = parent.join(file_name);
    ensure_not_hidden(&target, hidden, raw)?;
    ensure_not_sensitive(&target, raw)?;
    Ok(target)
}

/// Whether a path is one of the host's private paths or sits inside one.
pub fn is_hidden(path: &Path, hidden: &[PathBuf]) -> bool {
    hidden.iter().any(|private| path.starts_with(private))
}

/// Whether a path looks like it holds a credential rather than ordinary source.
///
/// The list is deliberately short and high-signal. A false positive is recoverable: the user
/// can still read the file themselves or run a command, while a false negative can leak a key
/// to a model provider.
pub fn is_sensitive(path: &Path) -> bool {
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    let lower_path = path.to_string_lossy().to_ascii_lowercase();

    if name.starts_with(".env") {
        return !matches!(
            name.as_str(),
            ".env.example" | ".env.sample" | ".env.template" | ".env.dist"
        );
    }
    if name.ends_with(".pem")
        || name.ends_with(".key")
        || name.ends_with(".p12")
        || name.ends_with(".pfx")
        || name.ends_with(".jks")
    {
        return true;
    }
    if name.starts_with("id_rsa")
        || name.starts_with("id_ed25519")
        || name.starts_with("id_ecdsa")
        || name.starts_with("id_dsa")
        || name == "credentials"
        || name == "credentials.json"
        || name == ".npmrc"
        || name == ".pypirc"
        || name == ".netrc"
    {
        return true;
    }
    [".ssh/", ".aws/", ".gnupg/", ".config/gcloud/"]
        .iter()
        .any(|segment| lower_path.contains(segment))
}

fn ensure_not_sensitive(path: &Path, raw: &str) -> Result<(), ToolError> {
    if is_sensitive(path) {
        Err(ToolError::Failed(format!(
            "`{raw}` looks like a secret-bearing file and is not read or changed by tools by default"
        )))
    } else {
        Ok(())
    }
}

fn ensure_not_hidden(path: &Path, hidden: &[PathBuf], raw: &str) -> Result<(), ToolError> {
    if is_hidden(path, hidden) {
        Err(ToolError::Failed(format!(
            "`{raw}` is kept private by the host"
        )))
    } else {
        Ok(())
    }
}

/// Resolves `.` and `..` without touching the filesystem.
pub(crate) fn lexical_normalize(path: &Path) -> PathBuf {
    use std::path::Component;
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::ParentDir => {
                out.pop();
            }
            Component::CurDir => {}
            other => out.push(other.as_os_str()),
        }
    }
    out
}

fn join(workspace: &Path, raw: &str) -> PathBuf {
    let path = Path::new(raw);
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        workspace.join(path)
    }
}

fn ensure_within(workspace: &Path, path: &Path, raw: &str) -> Result<(), ToolError> {
    if path.starts_with(workspace) {
        Ok(())
    } else {
        Err(ToolError::Failed(format!(
            "`{raw}` is outside the folder this chat works in"
        )))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_util::TempDir;
    use serde_json::json;

    #[test]
    fn rejects_paths_that_escape_the_workspace() {
        let outside = TempDir::new();
        let workspace = TempDir::new();
        std::fs::write(outside.path().join("secret.txt"), "x").unwrap();

        let abs = outside.path().join("secret.txt");
        assert!(resolve_existing(workspace.path(), abs.to_str().unwrap(), &[]).is_err());
        assert!(resolve_existing(workspace.path(), "../secret.txt", &[]).is_err());
        assert!(resolve_new(workspace.path(), "../new.txt", &[]).is_err());
        assert!(resolve_new(workspace.path(), abs.to_str().unwrap(), &[]).is_err());
    }

    #[test]
    fn reports_lexical_escapes_as_outside_the_workspace_even_when_missing() {
        let workspace = TempDir::new();
        let error = resolve_existing(workspace.path(), "../no-such-file", &[]).unwrap_err();
        assert!(error.to_string().contains("outside the folder"), "{error}");
        let error = resolve_new(workspace.path(), "/no/such/dir/file", &[]).unwrap_err();
        assert!(error.to_string().contains("outside the folder"), "{error}");
    }

    #[test]
    fn rejects_symlinks_that_point_outside() {
        let outside = TempDir::new();
        let workspace = TempDir::new();
        std::fs::write(outside.path().join("secret.txt"), "x").unwrap();
        std::os::unix::fs::symlink(
            outside.path().join("secret.txt"),
            workspace.path().join("link.txt"),
        )
        .unwrap();
        assert!(resolve_existing(workspace.path(), "link.txt", &[]).is_err());
    }

    #[test]
    fn accepts_paths_inside_the_workspace() {
        let workspace = TempDir::new();
        std::fs::create_dir(workspace.path().join("sub")).unwrap();
        std::fs::write(workspace.path().join("sub/a.txt"), "x").unwrap();
        assert!(resolve_existing(workspace.path(), "sub/a.txt", &[]).is_ok());
        assert!(resolve_existing(workspace.path(), "sub/../sub/a.txt", &[]).is_ok());
        assert!(resolve_new(workspace.path(), "sub/new.txt", &[]).is_ok());
    }

    #[test]
    fn argument_helpers_validate_types() {
        let args = json!({"s": "x", "n": 3, "bad": -1});
        assert_eq!(required_str(&args, "s").unwrap(), "x");
        assert!(required_str(&args, "n").is_err());
        assert_eq!(optional_u64(&args, "n").unwrap(), Some(3));
        assert_eq!(optional_u64(&args, "missing").unwrap(), None);
        assert!(optional_u64(&args, "bad").is_err());
    }

    #[test]
    fn credential_files_are_not_read_or_written_by_default() {
        let workspace = TempDir::new();
        std::fs::write(workspace.path().join(".env"), "SECRET=1\n").unwrap();
        std::fs::write(workspace.path().join(".env.example"), "SECRET=\n").unwrap();
        std::fs::write(workspace.path().join("id_ed25519"), "key\n").unwrap();
        assert!(resolve_existing(workspace.path(), ".env", &[]).is_err());
        assert!(resolve_existing(workspace.path(), "id_ed25519", &[]).is_err());
        assert!(resolve_existing(workspace.path(), ".env.example", &[]).is_ok());
        assert!(resolve_new(workspace.path(), ".env.local", &[]).is_err());
    }
}
