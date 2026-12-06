//! Capabilities and the permission policy enforced by the runtime.
//!
//! Permissions are enforced here, in the runtime, rather than by asking the model to
//! behave. A tool declares its [`Capability`]; the policy maps each capability to a
//! [`Mode`]; `Ask` defers to the host.

use serde::{Deserialize, Serialize};

/// A category of side effect a tool can have.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Capability {
    /// Reading files or listing directories inside the workspace.
    FsRead,
    /// Creating or modifying files inside the workspace.
    FsWrite,
    /// Running external commands.
    Exec,
}

impl Capability {
    pub const ALL: [Capability; 3] = [Capability::FsRead, Capability::FsWrite, Capability::Exec];

    pub fn as_str(self) -> &'static str {
        match self {
            Capability::FsRead => "fs_read",
            Capability::FsWrite => "fs_write",
            Capability::Exec => "exec",
        }
    }

    /// The capability with this name, as `as_str` writes it.
    pub fn parse(text: &str) -> Option<Capability> {
        Capability::ALL.into_iter().find(|c| c.as_str() == text)
    }

    fn index(self) -> usize {
        match self {
            Capability::FsRead => 0,
            Capability::FsWrite => 1,
            Capability::Exec => 2,
        }
    }
}

/// How a capability is authorised.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    Allow,
    /// Ask the host, which fails closed if no one answers.
    #[default]
    Ask,
    Deny,
}

/// One ordered permission rule. The last matching rule wins, so a broad rule can be followed
/// by a narrower exception.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PermissionRule {
    /// A tool name, a capability (`fs_read`, `fs_write`, `exec`), or `*`.
    pub action: String,
    /// A glob matched against the command or path involved. `*` or absent matches anything.
    #[serde(default)]
    pub resource: Option<String>,
    pub effect: Mode,
}

/// Maps every capability to a [`Mode`]. Defaults: reads allowed, writes and
/// execution require confirmation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PermissionPolicy {
    modes: [Mode; 3],
    rules: Vec<PermissionRule>,
}

impl PermissionPolicy {
    pub fn new(fs_read: Mode, fs_write: Mode, exec: Mode) -> Self {
        Self {
            modes: [fs_read, fs_write, exec],
            rules: Vec::new(),
        }
    }

    pub fn with_rules(mut self, rules: Vec<PermissionRule>) -> Self {
        self.rules = rules;
        self
    }

    /// The mode for a concrete call. An ordered rule that matches the tool and resource
    /// overrides the capability default; the last match wins.
    pub fn mode_for(&self, capability: Capability, tool: &str, resource: &str) -> Mode {
        for rule in self.rules.iter().rev() {
            if rule.action != "*" && rule.action != tool && rule.action != capability.as_str() {
                continue;
            }
            if let Some(pattern) = rule.resource.as_deref().filter(|p| *p != "*") {
                if !resource_matches(pattern, resource) {
                    continue;
                }
            }
            return rule.effect;
        }
        self.mode(capability)
    }

    pub fn mode(&self, capability: Capability) -> Mode {
        self.modes[capability.index()]
    }

    pub fn set(&mut self, capability: Capability, mode: Mode) {
        self.modes[capability.index()] = mode;
    }

    pub fn rules(&self) -> &[PermissionRule] {
        &self.rules
    }
}

/// A small glob matcher for rules: `*` matches any run of characters.
fn resource_matches(pattern: &str, text: &str) -> bool {
    if pattern == text {
        return true;
    }
    let pattern = pattern.as_bytes();
    let text = text.as_bytes();
    let (mut p, mut t) = (0usize, 0usize);
    let mut star: Option<usize> = None;
    let mut star_text = 0usize;
    while t < text.len() {
        if p < pattern.len() && pattern[p] == text[t] {
            p += 1;
            t += 1;
        } else if p < pattern.len() && pattern[p] == b'*' {
            star = Some(p);
            star_text = t;
            p += 1;
        } else if let Some(star_index) = star {
            p = star_index + 1;
            star_text += 1;
            t = star_text;
        } else {
            return false;
        }
    }
    while p < pattern.len() && pattern[p] == b'*' {
        p += 1;
    }
    p == pattern.len()
}

impl Default for PermissionPolicy {
    fn default() -> Self {
        Self::new(Mode::Allow, Mode::Ask, Mode::Ask)
    }
}

/// A question the runtime asks the host before running a gated tool call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PermissionRequest {
    pub call_id: String,
    pub tool: String,
    pub capability: Capability,
    pub summary: String,
    /// What the call would change, when the tool can show it. Shown below the question.
    pub preview: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_last_matching_rule_wins() {
        let policy = PermissionPolicy::new(Mode::Ask, Mode::Ask, Mode::Ask).with_rules(vec![
            PermissionRule {
                action: "exec".into(),
                resource: Some("cargo *".into()),
                effect: Mode::Deny,
            },
            PermissionRule {
                action: "exec".into(),
                resource: Some("cargo test*".into()),
                effect: Mode::Allow,
            },
        ]);
        assert_eq!(
            policy.mode_for(Capability::Exec, "exec", "cargo test --all"),
            Mode::Allow
        );
        assert_eq!(
            policy.mode_for(Capability::Exec, "exec", "cargo build"),
            Mode::Deny
        );
        assert_eq!(
            policy.mode_for(Capability::Exec, "exec", "npm test"),
            Mode::Ask
        );
    }

    #[test]
    fn rules_can_target_a_tool_or_a_capability() {
        let policy = PermissionPolicy::new(Mode::Ask, Mode::Ask, Mode::Ask).with_rules(vec![
            PermissionRule {
                action: "fs_write".into(),
                resource: Some("src/*".into()),
                effect: Mode::Allow,
            },
        ]);
        assert_eq!(
            policy.mode_for(Capability::FsWrite, "edit_file", "src/lib.rs"),
            Mode::Allow
        );
        assert_eq!(
            policy.mode_for(Capability::FsWrite, "edit_file", "README.md"),
            Mode::Ask
        );
    }
}
