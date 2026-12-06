//! Project instructions: the `AGENTS.md` convention plus Typic's own files.
//!
//! Discovery is intentionally boring and bounded. A global file applies everywhere; project
//! files are read from the repository root down to the workspace, with the closest file last.
//! Nothing outside the repository root is read, and the combined text is capped.

use std::env;
use std::fs;
use std::path::{Path, PathBuf};

/// The most instruction text sent to the model.
pub const MAX_INSTRUCTIONS_BYTES: usize = 32 * 1024;

/// Files checked in each directory, in order. The first match in a directory wins.
const PROJECT_FILES: &[&str] = &["AGENTS.override.md", "AGENTS.md", "TYPIC.md", "CLAUDE.md"];

/// The loaded instruction text and where it came from.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Instructions {
    pub text: String,
    pub sources: Vec<PathBuf>,
    pub truncated: bool,
}

impl Instructions {
    pub fn is_empty(&self) -> bool {
        self.text.is_empty()
    }
}

/// Finds the instruction files that apply to `workspace`.
///
/// `global_dir` is usually `$XDG_CONFIG_HOME/typic`; when `None`, the standard location is
/// used. The result is empty when no file exists, so unused projects cost a handful of
/// `stat` calls and nothing else.
pub fn discover(workspace: &Path, global_dir: Option<&Path>) -> Instructions {
    let mut candidates: Vec<PathBuf> = Vec::new();

    let global = global_dir
        .map(Path::to_path_buf)
        .unwrap_or_else(default_config_dir);
    for name in ["AGENTS.override.md", "AGENTS.md", "TYPIC.md"] {
        let path = global.join(name);
        if path.is_file() {
            candidates.push(path);
            break;
        }
    }

    let root = repository_root(workspace).unwrap_or_else(|| workspace.to_path_buf());
    let mut directories: Vec<PathBuf> = Vec::new();
    let mut cursor = Some(workspace);
    while let Some(directory) = cursor {
        directories.push(directory.to_path_buf());
        if directory == root {
            break;
        }
        cursor = directory
            .parent()
            .filter(|parent| parent.starts_with(&root));
    }
    directories.reverse();
    if directories.first() != Some(&root) {
        directories.insert(0, root);
    }

    for directory in directories {
        for name in PROJECT_FILES {
            let path = directory.join(name);
            if path.is_file() {
                candidates.push(path);
                break;
            }
        }
    }

    let mut out = String::new();
    let mut sources = Vec::new();
    let mut truncated = false;
    for path in candidates {
        if out.len() >= MAX_INSTRUCTIONS_BYTES {
            truncated = true;
            break;
        }
        let Ok(text) = fs::read_to_string(&path) else {
            continue;
        };
        let text = text.trim();
        if text.is_empty() {
            continue;
        }
        let remaining = MAX_INSTRUCTIONS_BYTES.saturating_sub(out.len());
        let label = format!("Project instructions from {}:\n", path.display());
        if label.len() >= remaining {
            truncated = true;
            break;
        }
        out.push_str(&label);
        if text.len() > remaining - label.len() {
            let mut cut = remaining - label.len();
            while cut > 0 && !text.is_char_boundary(cut) {
                cut -= 1;
            }
            out.push_str(&text[..cut]);
            out.push_str("\n[project instructions truncated]\n");
            truncated = true;
            sources.push(path);
            break;
        }
        out.push_str(text);
        out.push_str("\n\n");
        sources.push(path);
    }

    Instructions {
        text: out.trim_end().to_owned(),
        sources,
        truncated,
    }
}

/// The nearest ancestor containing a `.git` entry, including `workspace` itself.
pub fn repository_root(workspace: &Path) -> Option<PathBuf> {
    let mut cursor = Some(workspace);
    while let Some(directory) = cursor {
        if directory.join(".git").exists() {
            return Some(directory.to_path_buf());
        }
        cursor = directory.parent();
    }
    None
}

fn default_config_dir() -> PathBuf {
    if let Some(path) = env::var_os("TYPIC_CONFIG") {
        let path = PathBuf::from(path);
        return path.parent().map(Path::to_path_buf).unwrap_or(path);
    }
    if let Some(path) = env::var_os("XDG_CONFIG_HOME") {
        return PathBuf::from(path).join("typic");
    }
    env::var_os("HOME")
        .map(|home| PathBuf::from(home).join(".config/typic"))
        .unwrap_or_else(|| PathBuf::from(".typic"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_util::TempDir;

    #[test]
    fn loads_root_and_nested_files_in_order() {
        let dir = TempDir::new();
        fs::create_dir(dir.path().join(".git")).unwrap();
        fs::write(dir.path().join("AGENTS.md"), "root rules").unwrap();
        fs::create_dir(dir.path().join("sub")).unwrap();
        fs::write(dir.path().join("sub/AGENTS.md"), "sub rules").unwrap();
        let found = discover(&dir.path().join("sub"), None);
        assert_eq!(found.sources.len(), 2);
        assert!(found.text.contains("root rules"));
        assert!(found.text.contains("sub rules"));
        assert!(found.text.find("root rules") < found.text.find("sub rules"));
    }

    #[test]
    fn override_wins_in_a_directory() {
        let dir = TempDir::new();
        fs::write(dir.path().join("AGENTS.md"), "ordinary").unwrap();
        fs::write(dir.path().join("AGENTS.override.md"), "override").unwrap();
        let found = discover(dir.path(), None);
        assert!(found.text.contains("override"));
        assert!(!found.text.contains("ordinary"));
    }

    #[test]
    fn claude_md_is_a_fallback() {
        let dir = TempDir::new();
        fs::write(dir.path().join("CLAUDE.md"), "claude rules").unwrap();
        let found = discover(dir.path(), None);
        assert!(found.text.contains("claude rules"));
    }

    #[test]
    fn a_directory_with_agents_does_not_also_load_claude_md() {
        let dir = TempDir::new();
        fs::write(dir.path().join("AGENTS.md"), "agents rules").unwrap();
        fs::write(dir.path().join("CLAUDE.md"), "claude rules").unwrap();
        let found = discover(dir.path(), None);
        assert!(found.text.contains("agents rules"));
        assert!(!found.text.contains("claude rules"));
    }

    #[test]
    fn the_total_is_capped() {
        let dir = TempDir::new();
        fs::write(
            dir.path().join("AGENTS.md"),
            "x".repeat(MAX_INSTRUCTIONS_BYTES + 10),
        )
        .unwrap();
        let found = discover(dir.path(), None);
        assert!(found.truncated);
        assert!(found.text.len() <= MAX_INSTRUCTIONS_BYTES + 64);
    }

    #[test]
    fn an_empty_project_loads_nothing() {
        let dir = TempDir::new();
        assert!(discover(dir.path(), None).is_empty());
    }
}
