//! Well-known filesystem locations shared by the service and its clients.

use std::env;
use std::ffi::OsString;
use std::path::PathBuf;

/// Longest socket path we are willing to use. The kernel's hard limit is 107 bytes; staying
/// under 100 leaves room for the name and keeps paths readable in error messages.
const MAX_SOCKET_PATH: usize = 100;

/// Where the service listens.
///
/// Resolution order: `$TYPIC_SOCKET`; then `$XDG_RUNTIME_DIR/typic/typic.sock`; then
/// `~/.local/state/typic/typic.sock`. If that path is too long for the kernel, a short
/// per-user path under the temporary directory is used instead.
pub fn default_socket_path() -> PathBuf {
    if let Some(path) = non_empty_env("TYPIC_SOCKET") {
        return PathBuf::from(path);
    }
    let mut candidates = Vec::new();
    if let Some(runtime) = non_empty_env("XDG_RUNTIME_DIR") {
        candidates.push(PathBuf::from(runtime).join("typic").join("typic.sock"));
    }
    candidates.push(state_dir().join("typic.sock"));
    if let Some(path) = candidates
        .into_iter()
        .find(|p| p.as_os_str().len() <= MAX_SOCKET_PATH)
    {
        return path;
    }
    let user: String = non_empty_env("USER")
        .and_then(|u| u.into_string().ok())
        .unwrap_or_default()
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
        .take(32)
        .collect();
    let user = if user.is_empty() { "user" } else { &user };
    env::temp_dir()
        .join(format!("typic-{user}"))
        .join("typic.sock")
}

/// Per-user state: sockets, logs and other things that may be lost without harm.
pub fn state_dir() -> PathBuf {
    let base = non_empty_env("XDG_STATE_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| home_dir().join(".local").join("state"));
    base.join("typic")
}

/// Where the background service writes its log.
pub fn log_path() -> PathBuf {
    state_dir().join("typic.log")
}

fn non_empty_env(name: &str) -> Option<OsString> {
    env::var_os(name).filter(|value| !value.is_empty())
}

fn home_dir() -> PathBuf {
    non_empty_env("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn log_lives_in_the_state_directory() {
        assert_eq!(log_path().file_name().unwrap(), "typic.log");
        assert_eq!(log_path().parent().unwrap(), state_dir());
    }
}
