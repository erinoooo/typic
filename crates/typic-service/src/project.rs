//! Project-local settings: `.typic/config.toml`.
//!
//! Only a deliberately small, safe subset is accepted. Project settings can tighten the
//! global permission policy and shrink limits, but they can never grant a capability the user
//! has not already allowed, and they cannot add tools or providers.

use std::fs;
use std::path::Path;

use serde::Deserialize;
use typic_core::{Capability, Limits, Mode, PermissionPolicy, PermissionRule};

const MAX_PROJECT_CONFIG: u64 = 64 * 1024;

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct ProjectConfig {
    pub permissions: Permissions,
    pub max_iterations: Option<u32>,
    pub context_budget_bytes: Option<usize>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Permissions {
    pub fs_read: Option<Mode>,
    pub fs_write: Option<Mode>,
    pub exec: Option<Mode>,
    pub rules: Vec<PermissionRule>,
}

/// Loads `.typic/config.toml` from the workspace. A missing or invalid file is ignored with a
/// log line, so a broken project config cannot stop every chat in that folder.
pub fn load(workspace: &Path) -> ProjectConfig {
    let path = workspace.join(".typic/config.toml");
    let Ok(metadata) = fs::metadata(&path) else {
        return ProjectConfig::default();
    };
    if metadata.len() > MAX_PROJECT_CONFIG {
        eprintln!(
            "typic: {} is too large; project settings ignored",
            path.display()
        );
        return ProjectConfig::default();
    }
    let Ok(text) = fs::read_to_string(&path) else {
        eprintln!(
            "typic: cannot read {}; project settings ignored",
            path.display()
        );
        return ProjectConfig::default();
    };
    match toml::from_str(&text) {
        Ok(config) => config,
        Err(error) => {
            eprintln!("typic: {} is invalid: {error}", path.display());
            ProjectConfig::default()
        }
    }
}

/// Merges project settings into the global policy. A project can only make a mode stricter:
/// deny beats ask beats allow. Project rules that would allow something are dropped.
pub fn merge_policy(global: &PermissionPolicy, project: &ProjectConfig) -> PermissionPolicy {
    let mut policy = global.clone();
    for (capability, requested) in [
        (Capability::FsRead, project.permissions.fs_read),
        (Capability::FsWrite, project.permissions.fs_write),
        (Capability::Exec, project.permissions.exec),
    ] {
        if let Some(requested) = requested {
            if stricter(requested, policy.mode(capability)) {
                policy.set(capability, requested);
            }
        }
    }
    let mut rules = policy.rules().to_vec();
    rules.extend(
        project
            .permissions
            .rules
            .iter()
            .filter(|rule| rule.effect != Mode::Allow)
            .cloned(),
    );
    policy.with_rules(rules)
}

/// Merges the shrinkable limits. Missing values keep the global setting.
pub fn merge_limits(global: Limits, project: &ProjectConfig) -> Limits {
    Limits {
        max_iterations: project
            .max_iterations
            .map_or(global.max_iterations, |value| {
                value.min(global.max_iterations).max(1)
            }),
        max_tool_output_bytes: global.max_tool_output_bytes,
        context_budget_bytes: project
            .context_budget_bytes
            .map_or(global.context_budget_bytes, |value| {
                value.min(global.context_budget_bytes).max(1024)
            }),
    }
}

fn stricter(candidate: Mode, current: Mode) -> bool {
    rank(candidate) > rank(current)
}

fn rank(mode: Mode) -> u8 {
    match mode {
        Mode::Allow => 0,
        Mode::Ask => 1,
        Mode::Deny => 2,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn project_settings_cannot_loosen_permissions() {
        let global = PermissionPolicy::default(); // read allow, write/exec ask
        let project = ProjectConfig {
            permissions: Permissions {
                exec: Some(Mode::Allow),
                fs_read: Some(Mode::Deny),
                ..Default::default()
            },
            ..Default::default()
        };
        let merged = merge_policy(&global, &project);
        assert_eq!(merged.mode(Capability::Exec), Mode::Ask, "cannot loosen");
        assert_eq!(merged.mode(Capability::FsRead), Mode::Deny, "can tighten");
    }

    #[test]
    fn project_limits_cannot_grow() {
        let global = Limits::default();
        let project = ProjectConfig {
            max_iterations: Some(1000),
            context_budget_bytes: Some(10 * 1024 * 1024),
            ..Default::default()
        };
        let merged = merge_limits(global, &project);
        assert_eq!(merged.max_iterations, global.max_iterations);
        assert_eq!(merged.context_budget_bytes, global.context_budget_bytes);
    }
}
