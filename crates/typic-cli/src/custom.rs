//! User-defined slash commands, loaded from Markdown files.
//!
//! A command is a prompt template. `$ARGUMENTS` is the whole argument string, and `$1`…`$9`
//! are positional arguments (quoted groups are kept together). Project commands live in
//! `.typic/commands`, user commands in the Typic config directory. Files are instructions, not
//! executable code; anything they ask for still goes through the normal tools and permissions.

use std::fs;
use std::path::{Path, PathBuf};

const MAX_COMMAND_BYTES: u64 = 64 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Command {
    /// The name typed after `/`, without the slash. Nested files use `/` in the name.
    pub name: String,
    pub description: String,
    pub template: String,
    pub path: PathBuf,
}

/// Loads every command that applies to `workspace`, with project commands overriding user
/// commands of the same name.
pub fn discover(workspace: &Path, user_dir: Option<&Path>) -> Vec<Command> {
    let mut found: Vec<Command> = Vec::new();
    let mut roots = Vec::new();
    let mut cursor = Some(workspace);
    while let Some(directory) = cursor {
        roots.push(directory.to_path_buf());
        if directory.join(".git").exists() {
            break;
        }
        cursor = directory.parent();
    }
    // Farthest ancestor first, so a nearer project file overrides it.
    roots.reverse();
    for root in roots {
        load_tree(&root.join(".typic/commands"), "", &mut found);
    }
    if let Some(user) = user_dir {
        load_tree(&user.join("commands"), "", &mut found);
    }
    found
}

/// Finds one command by name; the last loaded definition wins.
pub fn find(workspace: &Path, user_dir: Option<&Path>, name: &str) -> Option<Command> {
    discover(workspace, user_dir)
        .into_iter()
        .rev()
        .find(|command| command.name == name)
}

fn load_tree(directory: &Path, prefix: &str, found: &mut Vec<Command>) {
    let Ok(entries) = fs::read_dir(directory) else {
        return;
    };
    let mut paths: Vec<PathBuf> = entries
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .collect();
    paths.sort();
    for path in paths {
        let Ok(kind) = fs::symlink_metadata(&path) else {
            continue;
        };
        if kind.file_type().is_symlink() {
            continue;
        }
        if kind.is_dir() {
            let name = path
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or("");
            let prefix = if prefix.is_empty() {
                name.to_owned()
            } else {
                format!("{prefix}/{name}")
            };
            load_tree(&path, &prefix, found);
            continue;
        }
        if path.extension().and_then(|ext| ext.to_str()) != Some("md") {
            continue;
        }
        let Some(stem) = path.file_stem().and_then(|name| name.to_str()) else {
            continue;
        };
        if stem.is_empty() {
            continue;
        }
        let name = if prefix.is_empty() {
            stem.to_owned()
        } else {
            format!("{prefix}/{stem}")
        };
        let Ok(metadata) = fs::metadata(&path) else {
            continue;
        };
        if metadata.len() > MAX_COMMAND_BYTES {
            continue;
        }
        let Ok(text) = fs::read_to_string(&path) else {
            continue;
        };
        let (front, body) = split_frontmatter(&text);
        let description = front
            .iter()
            .find(|(key, _)| key == "description")
            .map(|(_, value)| value.clone())
            .unwrap_or_default();
        if body.trim().is_empty() {
            continue;
        }
        found.push(Command {
            name,
            description,
            template: body.trim().to_owned(),
            path,
        });
    }
}

/// Expands a command with the argument text after its name.
pub fn expand(template: &str, arguments: &str) -> String {
    let positional = split_arguments(arguments);
    let mut out = template.replace("$ARGUMENTS", arguments.trim());
    for index in (1..=9).rev() {
        let value = positional.get(index - 1).cloned().unwrap_or_default();
        out = out.replace(&format!("${index}"), &value);
    }
    // A template with no placeholder still receives the arguments, as a new paragraph.
    if !template.contains("$ARGUMENTS")
        && !(1..=9).any(|index| template.contains(&format!("${index}")))
        && !arguments.trim().is_empty()
    {
        out.push_str("\n\n");
        out.push_str(arguments.trim());
    }
    out
}

/// Splits arguments on whitespace, keeping single- or double-quoted groups together.
fn split_arguments(arguments: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut current = String::new();
    let mut quote: Option<char> = None;
    for character in arguments.chars() {
        match (quote, character) {
            (Some(q), c) if c == q => quote = None,
            (None, '"' | '\'') => quote = Some(character),
            (None, c) if c.is_whitespace() => {
                if !current.is_empty() {
                    out.push(std::mem::take(&mut current));
                }
            }
            _ => current.push(character),
        }
    }
    if !current.is_empty() {
        out.push(current);
    }
    out
}

fn split_frontmatter(text: &str) -> (Vec<(String, String)>, &str) {
    let Some(rest) = text.strip_prefix("---") else {
        return (Vec::new(), text);
    };
    let Some(end) = rest.find("\n---") else {
        return (Vec::new(), text);
    };
    let front = &rest[..end];
    let body = rest[end + 4..].trim_start_matches(['\r', '\n']);
    let pairs = front
        .lines()
        .filter_map(|line| line.split_once(':'))
        .map(|(key, value)| {
            (
                key.trim().to_owned(),
                value
                    .trim()
                    .trim_matches(|c| c == '"' || c == '\'')
                    .to_owned(),
            )
        })
        .collect();
    (pairs, body)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "typic-custom-{name}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn loads_project_commands_and_arguments() {
        let dir = scratch("load");
        fs::create_dir_all(dir.join(".typic/commands")).unwrap();
        fs::write(
            dir.join(".typic/commands/review.md"),
            "---\ndescription: review code\n---\nReview $1 for $2.",
        )
        .unwrap();
        let commands = discover(&dir, None);
        assert_eq!(commands.len(), 1);
        assert_eq!(commands[0].name, "review");
        assert_eq!(commands[0].description, "review code");
        let expanded = expand(&commands[0].template, "src/lib.rs \"error handling\"");
        assert_eq!(expanded, "Review src/lib.rs for error handling.");
    }

    #[test]
    fn a_nearer_project_command_overrides_an_ancestor() {
        let dir = scratch("override");
        fs::create_dir_all(dir.join(".git")).unwrap();
        fs::create_dir_all(dir.join(".typic/commands")).unwrap();
        fs::write(dir.join(".typic/commands/a.md"), "outer").unwrap();
        let sub = dir.join("sub");
        fs::create_dir_all(sub.join(".typic/commands")).unwrap();
        fs::write(sub.join(".typic/commands/a.md"), "inner").unwrap();
        let found = find(&sub, None, "a").unwrap();
        assert_eq!(found.template, "inner");
    }

    #[test]
    fn arguments_are_appended_when_the_template_has_no_placeholder() {
        assert_eq!(
            expand("Explain this.", "src/lib.rs"),
            "Explain this.\n\nsrc/lib.rs"
        );
    }
}
