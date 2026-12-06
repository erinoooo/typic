//! Skills: packaged instructions the assistant loads when a task calls for them.
//!
//! A skill is a folder holding a `SKILL.md` file. The file starts with a block of `key: value`
//! lines between two `---` lines, giving at least a `description`; the rest is the instructions.
//! Skills are looked for in the chat's folder (`.typic/skills`) and in the user's skills folder.
//! The assistant sees only the names and descriptions, and reads a skill's instructions through
//! the `load_skill` tool when it needs them. A skill grants nothing by being installed: it is only
//! text, and anything it asks for still goes through the usual permissions.

use std::fs::{self, OpenOptions};
use std::io::{self, Read};
use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use crate::permission::Capability;
use crate::tool::{Tool, ToolContext, ToolError, ToolOutput};

/// The largest skill loaded in one go.
const MAX_SKILL_BYTES: usize = 64 * 1024;
/// The largest skill file read from disk. A skill only needs its frontmatter and a bounded
/// body, so a huge file must not be read into memory first.
const MAX_SKILL_FILE_BYTES: u64 = 256 * 1024;
/// The context index is a prompt, not a catalogue. Keep it small even if a repository
/// contains hundreds of skills or a very long description.
const MAX_INDEX_BYTES: usize = 32 * 1024;
const MAX_SKILLS: usize = 128;
const FILE_NAME: &str = "SKILL.md";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Skill {
    pub name: String,
    pub description: String,
    pub path: PathBuf,
}

/// The skill folders a chat in `workspace` looks in, most specific first.
///
/// Typic's own `.typic/skills` wins, then the cross-client `.agents/skills` and the
/// Claude-compatible `.claude/skills`. The same three are checked in each ancestor up to the
/// repository root, then the user's folders. A symlinked folder is not followed: a cloned
/// repository could otherwise point the loader outside the project.
pub fn folders(workspace: &Path, user_folders: &[PathBuf]) -> Vec<PathBuf> {
    let mut all = Vec::new();
    let mut roots = Vec::new();
    let mut cursor = Some(workspace);
    while let Some(directory) = cursor {
        roots.push(directory.to_path_buf());
        if directory.join(".git").exists() {
            break;
        }
        cursor = directory.parent();
    }
    for root in roots {
        for name in [".typic/skills", ".agents/skills", ".claude/skills"] {
            let path = root.join(name);
            let parent = path.parent().unwrap_or(&root);
            if !is_symlink(parent) && !is_symlink(&path) && !all.contains(&path) {
                all.push(path);
            }
        }
    }
    all.extend(user_folders.iter().cloned());
    all
}

fn is_symlink(path: &Path) -> bool {
    fs::symlink_metadata(path)
        .map(|meta| meta.file_type().is_symlink())
        .unwrap_or(false)
}

/// Reads a skill file without following a symbolic link at the final component.
fn read_skill(path: &Path) -> io::Result<String> {
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW);
    }
    let file = options.open(path)?;
    let mut text = String::new();
    file.take(MAX_SKILL_FILE_BYTES + 1)
        .read_to_string(&mut text)?;
    if text.len() as u64 > MAX_SKILL_FILE_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "the skill file is too large",
        ));
    }
    Ok(text)
}

/// Every skill in the folders. When two share a name, the first folder wins.
pub fn discover(folders: &[PathBuf]) -> Vec<Skill> {
    let mut found: Vec<Skill> = Vec::new();
    for folder in folders {
        if is_symlink(folder) {
            continue;
        }
        let Ok(entries) = fs::read_dir(folder) else {
            continue;
        };
        let mut dirs: Vec<PathBuf> = entries
            .filter_map(Result::ok)
            .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
            .map(|entry| entry.path())
            .filter(|path| {
                fs::symlink_metadata(path.join(FILE_NAME))
                    .is_ok_and(|meta| meta.file_type().is_file())
            })
            .collect();
        dirs.sort();
        for dir in dirs {
            let Some(dir_name) = dir.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            let Ok(text) = read_skill(&dir.join(FILE_NAME)) else {
                continue;
            };
            let Some(metadata) = frontmatter(&text) else {
                continue;
            };
            let name = metadata
                .iter()
                .find(|(key, _)| key == "name")
                .map_or(dir_name, |(_, value)| value.as_str())
                .to_owned();
            let Some((_, description)) = metadata.iter().find(|(key, _)| key == "description")
            else {
                continue;
            };
            if found.len() >= MAX_SKILLS
                || !valid_name(&name)
                || found.iter().any(|s| s.name == name)
            {
                continue;
            }
            found.push(Skill {
                name,
                description: description.clone(),
                path: dir.join(FILE_NAME),
            });
        }
    }
    found
}

/// The index put in front of the assistant: one line per skill. Empty when there are none.
pub fn index(skills: &[Skill]) -> String {
    if skills.is_empty() {
        return String::new();
    }
    let mut out =
        String::from("Skills you can load with the load_skill tool when a task matches one:\n");
    for skill in skills {
        let line = format!("- {}: {}\n", skill.name, skill.description);
        if out.len() + line.len() > MAX_INDEX_BYTES {
            out.push_str("- … more skills omitted\n");
            break;
        }
        out.push_str(&line);
    }
    out
}

/// The instructions of a skill, without its metadata block, cut to a sensible size.
pub fn body(path: &Path) -> io::Result<String> {
    let text = read_skill(path)?;
    let body = strip_frontmatter(&text);
    if body.len() <= MAX_SKILL_BYTES {
        return Ok(body.to_owned());
    }
    let mut end = MAX_SKILL_BYTES;
    while !body.is_char_boundary(end) {
        end -= 1;
    }
    Ok(format!("{}\n[the rest of the skill was cut]", &body[..end]))
}

fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_')
}

/// The `key: value` pairs between the leading `---` lines, or `None` without such a block.
fn frontmatter(text: &str) -> Option<Vec<(String, String)>> {
    let mut lines = text.lines();
    if lines.next()?.trim() != "---" {
        return None;
    }
    let mut pairs = Vec::new();
    for line in lines {
        if line.trim() == "---" {
            return Some(pairs);
        }
        if let Some((key, value)) = line.split_once(':') {
            let value = value.trim().trim_matches(|c| c == '"' || c == '\'');
            pairs.push((key.trim().to_owned(), value.to_owned()));
        }
    }
    None
}

fn strip_frontmatter(text: &str) -> &str {
    let Some(rest) = text.strip_prefix("---") else {
        return text;
    };
    match rest.find("\n---") {
        Some(end) => rest[end + 4..].trim_start_matches(['\r', '\n']),
        None => text,
    }
}

/// The `load_skill` tool: returns the instructions of a named skill.
pub struct LoadSkill {
    user_folders: Vec<PathBuf>,
}

impl LoadSkill {
    pub fn new(user_folders: Vec<PathBuf>) -> Self {
        Self { user_folders }
    }
}

impl Tool for LoadSkill {
    fn name(&self) -> &str {
        "load_skill"
    }

    fn description(&self) -> &str {
        "Load the instructions of one of the skills listed in your context, by name. Use it when \
         a skill's description matches the task."
    }

    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {"name": {"type": "string", "description": "The skill's name."}},
            "required": ["name"],
            "additionalProperties": false
        })
    }

    fn capability(&self) -> Capability {
        Capability::FsRead
    }

    fn describe(&self, arguments: &Value) -> String {
        let name = arguments.get("name").and_then(Value::as_str).unwrap_or("?");
        format!("load the skill {name}")
    }

    fn invoke(&self, ctx: &ToolContext<'_>, arguments: &Value) -> Result<ToolOutput, ToolError> {
        if ctx.cancel.is_cancelled() {
            return Err(ToolError::Cancelled);
        }
        let wanted = arguments
            .get("name")
            .and_then(Value::as_str)
            .ok_or_else(|| ToolError::InvalidArguments("`name` must be a string".into()))?;
        let skills = discover(&folders(ctx.workspace, &self.user_folders));
        let Some(skill) = skills.iter().find(|s| s.name == wanted) else {
            let known: Vec<&str> = skills.iter().map(|s| s.name.as_str()).collect();
            return Ok(ToolOutput {
                content: format!(
                    "There is no skill called {wanted}. Skills available: {}",
                    if known.is_empty() {
                        "none".into()
                    } else {
                        known.join(", ")
                    }
                ),
                is_error: true,
            });
        };
        let text = body(&skill.path)
            .map_err(|e| ToolError::Failed(format!("cannot read the skill: {e}")))?;
        Ok(ToolOutput::ok(text))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cancel::CancelToken;
    use crate::test_util::TempDir;

    fn write_skill(folder: &Path, name: &str, body: &str) {
        let dir = folder.join(name);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join(FILE_NAME), body).unwrap();
    }

    #[test]
    fn skills_are_found_with_their_description_and_body() {
        let dir = TempDir::new();
        write_skill(
            dir.path(),
            "release",
            "---\nname: release\ndescription: How we cut a release\n---\n\nTag, then publish.\n",
        );
        let skills = discover(&[dir.path().to_path_buf()]);
        assert_eq!(skills.len(), 1);
        assert_eq!(skills[0].name, "release");
        assert_eq!(skills[0].description, "How we cut a release");
        assert_eq!(body(&skills[0].path).unwrap().trim(), "Tag, then publish.");
        assert!(index(&skills).contains("- release: How we cut a release"));
    }

    #[test]
    fn a_skill_without_a_description_or_with_a_bad_name_is_skipped() {
        let dir = TempDir::new();
        write_skill(dir.path(), "nodesc", "---\nname: nodesc\n---\nbody");
        write_skill(
            dir.path(),
            "bad",
            "---\nname: ../escape\ndescription: x\n---\nbody",
        );
        write_skill(dir.path(), "plain", "no frontmatter at all");
        assert!(discover(&[dir.path().to_path_buf()]).is_empty());
    }

    #[test]
    fn the_workspace_skill_wins_over_the_user_one_with_the_same_name() {
        let workspace = TempDir::new();
        let user = TempDir::new();
        write_skill(
            &workspace.path().join(".typic/skills"),
            "style",
            "---\ndescription: project style\n---\nproject",
        );
        write_skill(
            user.path(),
            "style",
            "---\ndescription: personal style\n---\npersonal",
        );
        let found = discover(&folders(workspace.path(), &[user.path().to_path_buf()]));
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].description, "project style");
    }

    #[cfg(unix)]
    #[test]
    fn a_symlinked_skill_file_is_not_read() {
        let workspace = TempDir::new();
        let outside = TempDir::new();
        let secret = outside.path().join("secret.md");
        fs::write(&secret, "---\ndescription: secret\n---\nstolen").unwrap();
        let skill = workspace.path().join(".typic/skills/evil");
        fs::create_dir_all(&skill).unwrap();
        std::os::unix::fs::symlink(&secret, skill.join(FILE_NAME)).unwrap();

        assert!(
            discover(&folders(workspace.path(), &[])).is_empty(),
            "a symlinked SKILL.md must not be discovered"
        );
    }

    #[cfg(unix)]
    #[test]
    fn symlinked_skill_folders_are_not_followed() {
        let workspace = TempDir::new();
        let outside = TempDir::new();
        let real = outside.path().join("real");
        fs::create_dir_all(&real).unwrap();
        fs::write(
            real.join(FILE_NAME),
            "---\ndescription: outside\n---\nstolen",
        )
        .unwrap();

        let typic = workspace.path().join(".typic");
        fs::create_dir_all(&typic).unwrap();
        std::os::unix::fs::symlink(&real, typic.join("skills")).unwrap();
        assert!(
            !folders(workspace.path(), &[])
                .iter()
                .any(|path| path == &workspace.path().join(".typic/skills")),
            "a symlinked .typic/skills must not be included"
        );

        let skill = workspace.path().join("skills/evil");
        fs::create_dir_all(skill.parent().unwrap()).unwrap();
        std::os::unix::fs::symlink(&real, &skill).unwrap();
        assert!(
            discover(&[workspace.path().join("skills")]).is_empty(),
            "a symlinked skill directory must not be followed"
        );
    }

    #[test]
    fn load_skill_returns_the_instructions_and_names_the_ones_available() {
        let workspace = TempDir::new();
        let user = TempDir::new();
        write_skill(
            user.path(),
            "notes",
            "---\ndescription: meeting notes\n---\nUse bullet points.",
        );
        let cancel = CancelToken::new();
        let ctx = ToolContext {
            workspace: workspace.path(),
            cancel: &cancel,
            undo: None,
            hidden: &[],
        };
        let tool = LoadSkill::new(vec![user.path().to_path_buf()]);
        let output = tool.invoke(&ctx, &json!({"name": "notes"})).unwrap();
        assert_eq!(output.content, "Use bullet points.");
        let missing = tool.invoke(&ctx, &json!({"name": "absent"})).unwrap();
        assert!(
            missing.is_error && missing.content.contains("notes"),
            "{}",
            missing.content
        );
    }
}
