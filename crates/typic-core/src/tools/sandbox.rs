//! The sandbox commands run in: bubblewrap.
//!
//! A command started here sees only the chat's folder, read-only copies of the system
//! programs, and a private `/tmp`. Everything else on the machine does not exist inside the
//! sandbox, so there is nothing to read or write outside the folder. The environment is
//! cleared so API keys and other secrets do not reach the command. The network is one of three
//! modes: off, trusted (only the hosts on a list, through a filtering proxy), or full.

use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// What a command may reach on the network.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum Network {
    /// Nothing. The command has no network at all.
    #[default]
    Off,
    /// Only these hosts, and their subdomains, on web ports. Connections go through a filtering
    /// proxy on this computer; anything else is refused.
    Trusted { hosts: Vec<String> },
    /// The network, exactly as any program on this computer has it.
    Full,
}

/// The network mode of a running service, which clients may change. Commands read it each time
/// they start, so a change applies to the next command.
#[derive(Debug, Clone)]
pub struct NetworkSwitch {
    mode: std::sync::Arc<std::sync::RwLock<Network>>,
    /// The hosts trusted mode allows. Fixed when the service starts.
    trusted_hosts: std::sync::Arc<Vec<String>>,
    /// Whether trusted mode can work here, which needs the relay.
    can_trust: bool,
}

impl NetworkSwitch {
    pub fn new(network: Network, trusted_hosts: Vec<String>, can_trust: bool) -> Self {
        Self {
            mode: std::sync::Arc::new(std::sync::RwLock::new(network)),
            trusted_hosts: std::sync::Arc::new(trusted_hosts),
            can_trust,
        }
    }

    pub fn get(&self) -> Network {
        self.mode.read().unwrap_or_else(|p| p.into_inner()).clone()
    }

    /// Sets the mode by its name: `off`, `trusted` or `full`.
    pub fn set_mode(&self, name: &str) -> Result<Network, String> {
        let network = match name {
            "off" => Network::Off,
            "full" => Network::Full,
            "trusted" if self.can_trust => Network::Trusted {
                hosts: self.trusted_hosts.to_vec(),
            },
            "trusted" => {
                return Err(
                    "trusted mode needs the typic relay, which is not available here".into(),
                );
            }
            other => {
                return Err(format!(
                    "the network mode is off, trusted or full, not \"{other}\""
                ));
            }
        };
        *self.mode.write().unwrap_or_else(|p| p.into_inner()) = network.clone();
        Ok(network)
    }
}

impl PartialEq for NetworkSwitch {
    fn eq(&self, other: &Self) -> bool {
        std::sync::Arc::ptr_eq(&self.mode, &other.mode)
    }
}

impl Eq for NetworkSwitch {}

impl Network {
    /// The name the settings and the clients use for this mode.
    pub fn name(&self) -> &'static str {
        match self {
            Network::Off => "off",
            Network::Trusted { .. } => "trusted",
            Network::Full => "full",
        }
    }
}

/// How commands are sandboxed.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SandboxSettings {
    /// When the service can change the mode while it runs, the mode lives here instead of in
    /// `network`.
    pub live: Option<NetworkSwitch>,
    /// The bubblewrap program. `None` means commands are switched off.
    pub program: Option<PathBuf>,
    /// What commands may reach on the network. Off unless configured.
    pub network: Network,
    /// Places that stay invisible to commands when they sit inside the folder: the settings
    /// and key directory, the session store, the service socket, and credential folders.
    pub hidden: Vec<PathBuf>,
    /// The typic program. In Trusted mode it runs inside the sandbox as the relay that carries
    /// connections to the filtering proxy. Without it Trusted mode has no network at all, which
    /// is the safe fallback.
    pub relay: Option<PathBuf>,
}

/// The first argument that makes a typic program act as a sandbox's relay and init.
pub const INIT_FLAG: &str = "--typic-sandbox-init";
/// Where the relay listens inside the sandbox. Commands are told to use it as their proxy.
pub const RELAY_ADDR: &str = "127.0.0.1:3128";
/// Where the proxy's socket directory appears inside the sandbox, and the socket in it.
pub const SANDBOX_SOCKET_DIR: &str = "/run/typic-proxy";
pub const SANDBOX_SOCKET: &str = "/run/typic-proxy/proxy.sock";
/// The variables that tell programs to send their connections through the relay.
const PROXY_VARS: &[&str] = &[
    "HTTP_PROXY",
    "HTTPS_PROXY",
    "ALL_PROXY",
    "http_proxy",
    "https_proxy",
    "all_proxy",
];
const PROXY_URL: &str = "http://127.0.0.1:3128";

/// System programs and libraries. Mounted read-only.
const SYSTEM_DIRS: &[&str] = &[
    "/usr", "/bin", "/sbin", "/lib", "/lib32", "/lib64", "/libx32",
];
/// The few pieces of `/etc` programs need to start. Not the whole directory.
const ETC_FILES: &[&str] = &[
    "/etc/ld.so.cache",
    "/etc/ld.so.conf",
    "/etc/ld.so.conf.d",
    "/etc/alternatives",
    "/etc/localtime",
    "/etc/terminfo",
];
/// Extra `/etc` entries that only matter when the network is on.
const NETWORK_FILES: &[&str] = &[
    "/etc/resolv.conf",
    "/etc/hosts",
    "/etc/nsswitch.conf",
    // Only public certificate material. `/etc/ssl` as a whole can contain private keys.
    "/etc/ssl/certs",
    "/etc/ssl/cert.pem",
    "/etc/ssl/openssl.cnf",
    "/etc/pki/tls/certs",
    "/etc/pki/ca-trust",
    "/etc/ca-certificates.conf",
];
const SANDBOX_PATH: &str = "/usr/local/bin:/usr/bin:/bin";

/// Finds a program on the `PATH`.
pub fn find_program(name: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .map(|dir| dir.join(name))
        .find(|candidate| candidate.is_file())
}

/// Checks that the sandbox can actually be created on this machine. Installing bubblewrap is
/// not enough: user namespaces must also be allowed.
pub fn probe(program: &Path) -> Result<(), String> {
    let mut command = Command::new(program);
    command
        .env_clear()
        .env("PATH", SANDBOX_PATH)
        .args(["--die-with-parent", "--unshare-pid", "--unshare-net"])
        .args(["--ro-bind-try", "/usr", "/usr"])
        .args(["--ro-bind-try", "/bin", "/bin"])
        .args(["--ro-bind-try", "/lib", "/lib"])
        .args(["--ro-bind-try", "/lib64", "/lib64"])
        .args(["--proc", "/proc", "--dev", "/dev", "--", "/bin/true"])
        .stdin(Stdio::null());
    let output = command
        .output()
        .map_err(|e| format!("cannot run {}: {e}", program.display()))?;
    if output.status.success() {
        Ok(())
    } else {
        let reason = String::from_utf8_lossy(&output.stderr).trim().to_owned();
        Err(if reason.is_empty() {
            format!("{} could not create its sandbox", program.display())
        } else {
            reason
        })
    }
}

/// How a command reaches the network, once the settings and the running filter are known.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Reach<'a> {
    None,
    Host,
    Relay {
        relay: &'a Path,
        socket_dir: &'a Path,
    },
}

fn reach<'a>(settings: &'a SandboxSettings, proxy_dir: Option<&'a Path>) -> Reach<'a> {
    match (&settings.network, settings.relay.as_deref(), proxy_dir) {
        (Network::Full, _, _) => Reach::Host,
        (Network::Trusted { .. }, Some(relay), Some(socket_dir)) => {
            Reach::Relay { relay, socket_dir }
        }
        _ => Reach::None,
    }
}

/// The arguments that start `command` inside the sandbox for `workspace`. `proxy_dir` is the
/// directory of the filtering proxy that Trusted mode needs. Without it, Trusted mode gets no
/// network rather than more.
pub fn build_args(
    settings: &SandboxSettings,
    workspace: &Path,
    command: &str,
    proxy_dir: Option<&Path>,
) -> Vec<OsString> {
    let reach = reach(settings, proxy_dir);
    let mut args: Vec<OsString> = Vec::new();
    let mut add = |items: &[&str]| args.extend(items.iter().map(OsString::from));

    add(&[
        "--die-with-parent",
        "--new-session",
        "--unshare-pid",
        "--unshare-ipc",
        "--unshare-uts",
    ]);
    if reach != Reach::Host {
        add(&["--unshare-net"]);
    }
    add(&[
        "--clearenv",
        "--setenv",
        "PATH",
        SANDBOX_PATH,
        "--setenv",
        "HOME",
        "/tmp",
        "--setenv",
        "LANG",
        "C.UTF-8",
        "--setenv",
        "TERM",
        "xterm",
        "--setenv",
        "USER",
        "typic",
        "--setenv",
        "TYPIC_SANDBOX",
        "1",
    ]);
    if matches!(reach, Reach::Relay { .. }) {
        for var in PROXY_VARS {
            add(&["--setenv", var, PROXY_URL]);
        }
    }
    // A command can write to its temporary directory, but it cannot use an unbounded tmpfs to
    // consume the host's memory.
    add(&[
        "--proc",
        "/proc",
        "--dev",
        "/dev",
        "--size",
        "268435456",
        "--tmpfs",
        "/tmp",
    ]);

    let bind_existing = |args: &mut Vec<OsString>, path: &str| {
        if Path::new(path).exists() {
            args.extend(["--ro-bind", path, path].iter().map(OsString::from));
        }
    };
    for dir in SYSTEM_DIRS {
        bind_existing(&mut args, dir);
    }
    for file in ETC_FILES {
        bind_existing(&mut args, file);
    }
    if reach != Reach::None {
        for file in NETWORK_FILES {
            bind_existing(&mut args, file);
        }
    }

    // Mount the workspace at a neutral path. Binding it at its host path would let a workspace
    // such as `/tmp`, `/proc` or `/dev` replace the private mounts made above with host paths.
    args.extend(
        [
            OsStr::new("--dir"),
            OsStr::new("/work"),
            OsStr::new("--bind"),
            workspace.as_os_str(),
            OsStr::new("/work"),
            OsStr::new("--chdir"),
            OsStr::new("/work"),
        ]
        .iter()
        .map(|s| s.to_os_string()),
    );

    // The relay program and the proxy's socket directory, when Trusted mode needs them. The
    // program is mounted after the folder, so it stays read-only even inside the folder.
    if let Reach::Relay { relay, socket_dir } = reach {
        args.extend([
            OsString::from("--ro-bind"),
            relay.as_os_str().to_owned(),
            relay.as_os_str().to_owned(),
        ]);
        // The directory is read-only, so a command cannot replace or remove the socket. The
        // socket itself is writable, which is what connecting to it needs.
        args.extend([
            OsString::from("--ro-bind"),
            socket_dir.as_os_str().to_owned(),
            OsString::from(SANDBOX_SOCKET_DIR),
        ]);
        args.extend([
            OsString::from("--bind"),
            socket_dir.join("proxy.sock").into_os_string(),
            OsString::from(SANDBOX_SOCKET),
        ]);
    }

    // Secrets that happen to sit inside the folder are hidden behind an empty directory or
    // an empty file, so commands cannot read or replace them. The path inside the sandbox is
    // under `/work`, where the workspace is mounted.
    for hidden in &settings.hidden {
        let Ok(relative) = hidden.strip_prefix(workspace) else {
            continue;
        };
        if relative.as_os_str().is_empty() || !hidden.exists() {
            continue;
        }
        let target = Path::new("/work").join(relative);
        if hidden.is_dir() {
            args.extend([
                OsString::from("--size"),
                OsString::from("1048576"),
                OsString::from("--tmpfs"),
                target.into_os_string(),
            ]);
        } else {
            args.extend([
                OsString::from("--ro-bind"),
                OsString::from("/dev/null"),
                target.into_os_string(),
            ]);
        }
    }

    match reach {
        // The relay starts first inside the sandbox, then runs the command as a child.
        Reach::Relay { relay, .. } => args.extend([
            OsString::from("--"),
            relay.as_os_str().to_owned(),
            OsString::from(INIT_FLAG),
            OsString::from(SANDBOX_SOCKET),
            OsString::from("--"),
            OsString::from("/bin/sh"),
            OsString::from("-c"),
            OsString::from(command),
        ]),
        Reach::Host | Reach::None => {
            args.extend(["--", "/bin/sh", "-c", command].iter().map(OsString::from));
        }
    }
    // Apply limits before the command starts. The shell stays as PID 1's child and `exec`s
    // the real command, so its exit status is preserved. Memory is not limited with `ulimit`
    // because large builds legitimately need it; process count, CPU time and file size are.
    if let Some(separator) = args.iter().position(|arg| arg == OsStr::new("--")) {
        let command: Vec<OsString> = args.drain(separator..).skip(1).collect();
        if command.len() >= 3 {
            args.extend([
                OsString::from("--"),
                OsString::from("/bin/sh"),
                OsString::from("-c"),
                OsString::from(
                    "ulimit -t 900 2>/dev/null; ulimit -u 512 2>/dev/null; \
                     ulimit -f 1073741824 2>/dev/null; exec \"$@\"",
                ),
                OsString::from("typic-sandbox"),
            ]);
            args.extend(command);
        }
    }
    args
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_util::TempDir;

    fn has_pair(args: &[OsString], flag: &str, value: &str) -> bool {
        args.windows(2)
            .any(|w| w[0] == OsStr::new(flag) && w[1] == OsStr::new(value))
    }

    #[test]
    fn the_folder_is_the_only_writable_place_and_the_network_is_off() {
        let dir = TempDir::new();
        let args = build_args(&SandboxSettings::default(), dir.path(), "ls", None);
        assert!(args.contains(&OsString::from("--unshare-net")));
        assert!(args.contains(&OsString::from("--clearenv")));
        assert!(args.contains(&OsString::from("--new-session")));
        assert!(args.windows(3).any(|window| {
            window[0] == OsStr::new("--bind")
                && window[1] == dir.path().as_os_str()
                && window[2] == OsStr::new("/work")
        }));
        assert!(has_pair(&args, "--chdir", "/work"));
        assert!(
            !args.iter().any(|a| a == "/etc"),
            "all of /etc must not be mounted"
        );
        assert!(
            !args.iter().any(|a| a == "/home"),
            "home must not be mounted"
        );
    }

    #[test]
    fn full_network_shares_the_hosts_network() {
        let dir = TempDir::new();
        let settings = SandboxSettings {
            network: Network::Full,
            ..Default::default()
        };
        let args = build_args(&settings, dir.path(), "ls", None);
        assert!(!args.contains(&OsString::from("--unshare-net")));
        assert!(!args.iter().any(|a| a.to_string_lossy().starts_with("HTTP")));
        assert!(!args.contains(&OsString::from(INIT_FLAG)));
    }

    #[test]
    fn trusted_network_goes_through_the_relay_and_nothing_else() {
        let dir = TempDir::new();
        let relay = PathBuf::from("/opt/typic/bin/typic");
        let socket_dir = dir.path().join(".proxy");
        let settings = SandboxSettings {
            network: Network::Trusted {
                hosts: vec!["github.com".into()],
            },
            relay: Some(relay.clone()),
            ..Default::default()
        };
        let args = build_args(&settings, dir.path(), "cargo test", Some(&socket_dir));
        assert!(
            args.contains(&OsString::from("--unshare-net")),
            "no route out"
        );
        assert!(has_pair(&args, "--setenv", "HTTPS_PROXY"));
        assert!(has_pair(&args, "--setenv", "http_proxy"));
        assert!(args.contains(&OsString::from(PROXY_URL)));
        assert!(has_pair(&args, "--ro-bind", &relay.display().to_string()));
        assert!(has_pair(
            &args,
            "--ro-bind",
            &socket_dir.display().to_string()
        ));
        assert!(has_pair(
            &args,
            "--bind",
            &socket_dir.join("proxy.sock").display().to_string()
        ));
        assert!(args.contains(&OsString::from(INIT_FLAG)));
        assert!(args.contains(&OsString::from("typic-sandbox")));
        assert_eq!(args.last(), Some(&OsString::from("cargo test")));
        assert!(args.windows(5).any(|window| {
            window[0] == OsStr::new("typic-sandbox")
                && window[1] == relay.as_os_str()
                && window[2] == OsStr::new(INIT_FLAG)
        }));
    }

    #[test]
    fn secrets_inside_the_folder_are_hidden() {
        let dir = TempDir::new();
        let secrets = dir.path().join(".keys");
        std::fs::create_dir_all(&secrets).unwrap();
        let outside = dir.path().parent().unwrap().join("typic-not-inside");
        let settings = SandboxSettings {
            hidden: vec![secrets.clone(), outside],
            ..Default::default()
        };
        let args = build_args(&settings, dir.path(), "ls", None);
        assert!(has_pair(&args, "--tmpfs", "/work/.keys"));
        assert_eq!(
            args.iter()
                .filter(|a| a.to_string_lossy().contains("typic-not-inside"))
                .count(),
            0,
            "paths outside the folder need no hiding"
        );
    }

    #[test]
    fn the_command_is_passed_to_a_shell_after_the_separator() {
        let dir = TempDir::new();
        let args = build_args(&SandboxSettings::default(), dir.path(), "echo hi", None);
        assert_eq!(args.last(), Some(&OsString::from("echo hi")));
        assert!(args.contains(&OsString::from("typic-sandbox")));
        assert!(args.windows(4).any(|window| {
            window[0] == OsStr::new("typic-sandbox")
                && window[1] == OsStr::new("/bin/sh")
                && window[2] == OsStr::new("-c")
                && window[3] == OsStr::new("echo hi")
        }));
    }
}
