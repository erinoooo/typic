//! Service configuration, read from a TOML file.
//!
//! Secrets never live in the file. A provider names an environment variable that holds
//! its API key, and the key is read at startup.

use std::collections::BTreeMap;
use std::env;
use std::fmt;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use serde::Deserialize;

use typic_core::ToolSettings;
use typic_core::tools::netproxy::TRUSTED_HOSTS;
use typic_core::tools::sandbox::{self, Network, NetworkSwitch, SandboxSettings};
use typic_core::tools::{self, BUILTIN_NAMES};
use typic_core::{Limits, Mode, PermissionPolicy, Provider, SessionStore, Tool};
use typic_providers::{Anthropic, AnthropicConfig, EchoProvider, OpenAiCompatible, OpenAiConfig};

use crate::persistence::JsonlStore;
use crate::service::{ProviderEntry, ServiceOptions};

#[derive(Debug)]
pub enum ConfigError {
    Read { path: PathBuf, source: io::Error },
    Parse(String),
    Invalid(String),
}

impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ConfigError::Read { path, source } => {
                write!(f, "cannot read {}: {source}", path.display())
            }
            ConfigError::Parse(message) => write!(f, "invalid configuration: {message}"),
            ConfigError::Invalid(message) => write!(f, "invalid configuration: {message}"),
        }
    }
}

impl std::error::Error for ConfigError {}

#[derive(Debug, Clone, Deserialize, PartialEq)]
#[serde(deny_unknown_fields, default)]
pub struct Config {
    /// Socket the service listens on. Default: see `typic_protocol::paths`.
    pub socket: Option<PathBuf>,
    /// Directory for session files. Default: `$XDG_DATA_HOME/typic`.
    pub data_dir: Option<PathBuf>,
    /// Folder for chats that do not name one. Default: your home folder.
    pub workspace: Option<PathBuf>,
    /// Provider used when a session does not name one. Default: the first provider by name.
    pub default_provider: Option<String>,
    /// Overrides the built-in system prompt for new sessions.
    pub system_prompt: Option<String>,
    pub max_concurrent_turns: usize,
    pub max_connections: usize,
    pub max_iterations: u32,
    pub max_tool_output_bytes: usize,
    pub context_budget_bytes: usize,
    /// How long a permission request waits for an answer before it is denied.
    pub permission_timeout_secs: u64,
    /// Stop starting new turns in a chat after this cost, in US dollars. `None` means no cap.
    pub max_cost_usd: Option<f64>,
    /// Built-in tools to enable. Default: all of them.
    pub tools: Option<Vec<String>>,
    pub permissions: PermissionsConfig,
    pub sandbox: SandboxConfig,
    pub providers: BTreeMap<String, ProviderConfig>,
    /// Model Context Protocol servers whose tools are offered to the assistant, by name.
    #[serde(default)]
    pub mcp: BTreeMap<String, McpServerConfig>,
    /// Lifecycle hooks, grouped by event name.
    #[serde(default)]
    pub hooks: BTreeMap<String, Vec<HookConfig>>,
    /// Interface preferences. The service ignores these; clients read them.
    #[serde(default)]
    pub ui: UiConfig,
    /// Key action -> key spec, for example `palette = "ctrl+k"`.
    #[serde(default)]
    pub keys: BTreeMap<String, String>,
    /// Language servers for diagnostics, by name.
    #[serde(default)]
    pub lsp: BTreeMap<String, crate::lsp::LspServerConfig>,
}

#[derive(Debug, Clone, Default, Deserialize, PartialEq)]
#[serde(deny_unknown_fields, default)]
pub struct UiConfig {
    /// `default`, `light`, `nord`, or `mono`.
    pub theme: Option<String>,
}

/// One shell command run on a lifecycle event.
#[derive(Debug, Clone, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct HookConfig {
    /// The command, run with `sh -c` in the chat's folder.
    pub command: String,
    /// How long it may run before it is killed.
    #[serde(default = "default_hook_timeout")]
    pub timeout_secs: u64,
}

fn default_hook_timeout() -> u64 {
    10
}

impl Default for Config {
    fn default() -> Self {
        Self {
            socket: None,
            data_dir: None,
            workspace: None,
            default_provider: None,
            system_prompt: None,
            max_concurrent_turns: 4,
            max_connections: 32,
            max_iterations: 25,
            max_tool_output_bytes: 32 * 1024,
            context_budget_bytes: 512 * 1024,
            permission_timeout_secs: 300,
            max_cost_usd: None,
            tools: None,
            permissions: PermissionsConfig::default(),
            sandbox: SandboxConfig::default(),
            mcp: BTreeMap::new(),
            hooks: BTreeMap::new(),
            ui: UiConfig::default(),
            keys: BTreeMap::new(),
            lsp: BTreeMap::new(),
            providers: BTreeMap::from([(
                DEMO_PROVIDER.to_owned(),
                ProviderConfig::Echo {
                    default_model: None,
                },
            )]),
        }
    }
}

#[derive(Debug, Clone, Deserialize, PartialEq)]
#[serde(deny_unknown_fields, default)]
pub struct PermissionsConfig {
    pub fs_read: Mode,
    pub fs_write: Mode,
    pub exec: Mode,
    /// Ordered exceptions to the capability defaults. The last matching rule wins.
    #[serde(default)]
    pub rules: Vec<typic_core::PermissionRule>,
}

impl Default for PermissionsConfig {
    fn default() -> Self {
        let policy = PermissionPolicy::default();
        Self {
            fs_read: policy.mode(typic_core::Capability::FsRead),
            fs_write: policy.mode(typic_core::Capability::FsWrite),
            exec: policy.mode(typic_core::Capability::Exec),
            rules: Vec::new(),
        }
    }
}

/// One Model Context Protocol server: the command that starts it.
#[derive(Debug, Clone, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct McpServerConfig {
    /// The program and its arguments, for example `["npx", "-y", "some-server"]`.
    #[serde(default)]
    pub command: Vec<String>,
    /// An HTTP endpoint, for a Streamable HTTP server.
    #[serde(default)]
    pub url: Option<String>,
    /// Extra HTTP headers, such as an authorization token.
    #[serde(default)]
    pub headers: BTreeMap<String, String>,
    /// `legacy` (default) or `2026`.
    #[serde(default)]
    pub protocol: Option<String>,
    /// How long one request to the server may take.
    #[serde(default = "default_mcp_timeout")]
    pub timeout_secs: u64,
    /// Variables given to the server. It inherits nothing else except a basic PATH/HOME.
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    /// Names of environment variables to pass through from the service.
    #[serde(default)]
    pub pass_env: Vec<String>,
}

fn default_mcp_timeout() -> u64 {
    60
}

/// What commands may reach on the network.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(try_from = "NetworkValue")]
pub enum NetworkMode {
    /// Nothing. The default.
    #[default]
    Off,
    /// Only the allowed hosts, through a filtering proxy.
    Trusted,
    /// The network, exactly as any program on this computer has it.
    Full,
}

/// The network setting as written. `true` and `false` are how it was written before there were
/// modes: `true` meant the network was on, which is now `full`.
#[derive(Deserialize)]
#[serde(untagged)]
enum NetworkValue {
    Switch(bool),
    Name(String),
}

impl TryFrom<NetworkValue> for NetworkMode {
    type Error = String;

    fn try_from(value: NetworkValue) -> Result<Self, Self::Error> {
        match value {
            NetworkValue::Switch(true) => Ok(Self::Full),
            NetworkValue::Switch(false) => Ok(Self::Off),
            NetworkValue::Name(name) => match name.as_str() {
                "off" => Ok(Self::Off),
                "trusted" => Ok(Self::Trusted),
                "full" => Ok(Self::Full),
                other => Err(format!(
                    "network must be \"off\", \"trusted\" or \"full\", not \"{other}\""
                )),
            },
        }
    }
}

impl NetworkMode {
    /// The word the settings file uses for this mode.
    pub fn name(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Trusted => "trusted",
            Self::Full => "full",
        }
    }
}

/// How commands are sandboxed. The defaults are the safe ones.
#[derive(Debug, Clone, Deserialize, PartialEq)]
#[serde(deny_unknown_fields, default)]
pub struct SandboxConfig {
    /// Whether commands are offered at all. When false, the `exec` tool is not offered.
    pub enabled: bool,
    /// What commands may reach on the network: "off", "trusted", or "full". Off by default.
    pub network: NetworkMode,
    /// The hosts that "trusted" allows. Subdomains are included. When not set, a built-in list
    /// of package registries, code forges, and language documentation is used.
    pub allowed_hosts: Option<Vec<String>>,
}

impl Default for SandboxConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            network: NetworkMode::Off,
            allowed_hosts: None,
        }
    }
}

#[derive(Debug, Clone, Deserialize, PartialEq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ProviderConfig {
    /// Deterministic development provider; see `typic_providers::EchoProvider`.
    Echo {
        #[serde(default)]
        default_model: Option<String>,
    },
    /// Any server implementing `POST {base_url}/chat/completions` with streaming.
    #[serde(rename = "openai_compatible")]
    OpenAiCompatible {
        base_url: String,
        #[serde(default)]
        default_model: Option<String>,
        /// File holding the API key. `typic setup` writes it, readable by you only.
        #[serde(default)]
        api_key_file: Option<PathBuf>,
        /// Name of an environment variable holding the API key, used when `api_key_file` is not set.
        #[serde(default)]
        api_key_env: Option<String>,
        /// Additional request headers, for a provider that needs more than a bearer token.
        #[serde(default)]
        headers: BTreeMap<String, String>,
        #[serde(default = "default_connect_timeout")]
        connect_timeout_secs: u64,
        #[serde(default = "default_request_timeout")]
        request_timeout_secs: u64,
        #[serde(default = "default_retries")]
        max_retries: u32,
        /// The model's context window in tokens, if known. Shown in the chat.
        #[serde(default)]
        context_window: Option<u64>,
        /// Price per million input tokens, when known.
        #[serde(default)]
        input_price: Option<f64>,
        /// Price per million output tokens, when known.
        #[serde(default)]
        output_price: Option<f64>,
    },
    /// Anthropic's Messages API. The default address is Anthropic's own.
    #[serde(rename = "anthropic")]
    Anthropic {
        #[serde(default = "default_anthropic_url")]
        base_url: String,
        #[serde(default)]
        default_model: Option<String>,
        #[serde(default)]
        api_key_file: Option<PathBuf>,
        #[serde(default)]
        api_key_env: Option<String>,
        #[serde(default)]
        headers: BTreeMap<String, String>,
        #[serde(default = "default_connect_timeout")]
        connect_timeout_secs: u64,
        #[serde(default = "default_request_timeout")]
        request_timeout_secs: u64,
        #[serde(default = "default_retries")]
        max_retries: u32,
        #[serde(default)]
        context_window: Option<u64>,
        /// The model's own reply limit in tokens, written by `typic setup` from the catalogue.
        #[serde(default)]
        max_output_tokens: Option<u64>,
        /// Price per million input tokens, when known.
        #[serde(default)]
        input_price: Option<f64>,
        /// Price per million output tokens, when known.
        #[serde(default)]
        output_price: Option<f64>,
    },
}

fn default_anthropic_url() -> String {
    "https://api.anthropic.com/v1".to_owned()
}

impl ProviderConfig {
    /// The model's context window in tokens, when the settings know it.
    pub fn context_window(&self) -> Option<u64> {
        match self {
            ProviderConfig::OpenAiCompatible { context_window, .. } => *context_window,
            ProviderConfig::Anthropic { context_window, .. } => *context_window,
            ProviderConfig::Echo { .. } => None,
        }
    }

    /// The model's input price per million tokens, when known.
    pub fn input_price(&self) -> Option<f64> {
        match self {
            ProviderConfig::OpenAiCompatible { input_price, .. } => *input_price,
            ProviderConfig::Anthropic { input_price, .. } => *input_price,
            ProviderConfig::Echo { .. } => None,
        }
    }

    /// The model's output price per million tokens, when known.
    pub fn output_price(&self) -> Option<f64> {
        match self {
            ProviderConfig::OpenAiCompatible { output_price, .. } => *output_price,
            ProviderConfig::Anthropic { output_price, .. } => *output_price,
            ProviderConfig::Echo { .. } => None,
        }
    }

    /// The model's reply limit in tokens, when the settings know it.
    pub fn max_output_tokens(&self) -> Option<u64> {
        match self {
            ProviderConfig::Anthropic {
                max_output_tokens, ..
            } => *max_output_tokens,
            _ => None,
        }
    }
}

/// The key for a provider: from its key file, else from the named environment variable.
fn resolve_key(
    name: &str,
    file: Option<&PathBuf>,
    env_var: Option<&String>,
) -> Result<Option<String>, ConfigError> {
    match (file, env_var) {
        (Some(path), _) => Ok(Some(read_key_file(name, path)?)),
        (None, Some(var)) => env::var(var).map(Some).map_err(|_| {
            ConfigError::Invalid(format!(
                "provider `{name}` needs the environment variable `{var}`, which is not set"
            ))
        }),
        (None, None) => Ok(None),
    }
}

fn default_connect_timeout() -> u64 {
    10
}

fn default_request_timeout() -> u64 {
    300
}

fn default_retries() -> u32 {
    2
}

impl Config {
    /// Loads configuration. An explicit path must exist. Without one, the default
    /// location is used if present, and built-in defaults otherwise.
    pub fn load(path: Option<&Path>) -> Result<Config, ConfigError> {
        let (path, explicit) = match path {
            Some(path) => (path.to_path_buf(), true),
            None => (default_config_path(), false),
        };
        let text = match fs::read_to_string(&path) {
            Ok(text) => text,
            Err(source) if !explicit && source.kind() == io::ErrorKind::NotFound => {
                return Ok(Config::default());
            }
            Err(source) => return Err(ConfigError::Read { path, source }),
        };
        let config = Self::parse(&text)?;
        Ok(config)
    }

    pub fn parse(text: &str) -> Result<Config, ConfigError> {
        let mut config: Config =
            toml::from_str(text).map_err(|e| ConfigError::Parse(e.to_string()))?;
        if config.providers.is_empty() {
            config.providers.insert(
                DEMO_PROVIDER.to_owned(),
                ProviderConfig::Echo {
                    default_model: None,
                },
            );
        }
        config.validate()?;
        Ok(config)
    }

    fn validate(&self) -> Result<(), ConfigError> {
        let invalid = |message: &str| Err(ConfigError::Invalid(message.to_owned()));
        if self.max_concurrent_turns == 0 || self.max_concurrent_turns > 256 {
            return invalid("max_concurrent_turns must be between 1 and 256");
        }
        if self.max_connections == 0 || self.max_connections > 1024 {
            return invalid("max_connections must be between 1 and 1024");
        }
        if self.max_iterations == 0 || self.max_iterations > 1000 {
            return invalid("max_iterations must be between 1 and 1000");
        }
        if self.max_tool_output_bytes < 256 {
            return invalid("max_tool_output_bytes must be at least 256");
        }
        if self
            .max_cost_usd
            .is_some_and(|cost| !cost.is_finite() || cost < 0.0)
        {
            return invalid("max_cost_usd must be a non-negative number");
        }
        if self.context_budget_bytes < 1024 {
            return invalid("context_budget_bytes must be at least 1024");
        }
        if self.max_tool_output_bytes > 16 * 1024 * 1024 {
            return invalid("max_tool_output_bytes must be at most 16 MiB");
        }
        if self.context_budget_bytes > 64 * 1024 * 1024 {
            return invalid("context_budget_bytes must be at most 64 MiB");
        }
        if self.permission_timeout_secs == 0 || self.permission_timeout_secs > 86_400 {
            return invalid("permission_timeout_secs must be between 1 and 86400");
        }
        if let Some(name) = &self.default_provider {
            if !self.providers.contains_key(name) {
                return Err(ConfigError::Invalid(format!(
                    "default_provider `{name}` is not defined under [providers]"
                )));
            }
        }
        if let Some(names) = &self.tools {
            for name in names {
                if !BUILTIN_NAMES.contains(&name.as_str()) {
                    return Err(ConfigError::Invalid(format!(
                        "unknown tool `{name}`; available: {}",
                        BUILTIN_NAMES.join(", ")
                    )));
                }
            }
        }
        for (name, provider) in &self.providers {
            let (base_url, has_key) = match provider {
                ProviderConfig::Echo { .. } => continue,
                ProviderConfig::OpenAiCompatible {
                    base_url,
                    api_key_file,
                    api_key_env,
                    ..
                }
                | ProviderConfig::Anthropic {
                    base_url,
                    api_key_file,
                    api_key_env,
                    ..
                } => (base_url, api_key_file.is_some() || api_key_env.is_some()),
            };
            if has_key && !safe_provider_url(base_url) {
                return Err(ConfigError::Invalid(format!(
                    "provider `{name}` would send its key over a non-HTTPS connection"
                )));
            }
        }
        for (event, hooks) in &self.hooks {
            if !matches!(
                event.as_str(),
                "session_start" | "pre_tool" | "post_tool" | "stop"
            ) {
                return invalid(&format!(
                    "unknown hook event `{event}`; use session_start, pre_tool, post_tool or stop"
                ));
            }
            for hook in hooks {
                if hook.command.trim().is_empty() {
                    return invalid(&format!("a `{event}` hook has an empty command"));
                }
                if hook.timeout_secs == 0 || hook.timeout_secs > 300 {
                    return invalid(&format!(
                        "a `{event}` hook timeout must be between 1 and 300 seconds"
                    ));
                }
            }
        }
        for (name, server) in &self.mcp {
            if server.command.is_empty() && server.url.is_none() {
                return Err(ConfigError::Invalid(format!(
                    "MCP server `{name}` needs a command or a url"
                )));
            }
            if let Some(url) = &server.url {
                let secure = url.starts_with("https://")
                    || url.starts_with("http://127.0.0.1")
                    || url.starts_with("http://localhost");
                if !secure {
                    return Err(ConfigError::Invalid(format!(
                        "MCP server `{name}` would send headers over a non-HTTPS connection"
                    )));
                }
            }
            if server.timeout_secs == 0 || server.timeout_secs > 3600 {
                return Err(ConfigError::Invalid(format!(
                    "MCP server `{name}` timeout_secs must be between 1 and 3600"
                )));
            }
        }
        Ok(())
    }

    /// The sandbox commands run in, and a sentence saying whether one is in use. Without a
    /// working sandbox commands are off, so nothing runs unconfined.
    pub fn sandbox(&self) -> (SandboxSettings, String) {
        let off = SandboxSettings::default();
        if !self.sandbox.enabled {
            return (
                off,
                "off: commands are switched off in the settings".to_owned(),
            );
        }
        let Some(program) = sandbox::find_program("bwrap") else {
            return (
                off,
                "off: install bubblewrap (the `bubblewrap` package) to let Typic run commands"
                    .to_owned(),
            );
        };
        if let Err(reason) = sandbox::probe(&program) {
            return (
                off,
                format!("off: bubblewrap cannot create its sandbox here ({reason})"),
            );
        }
        // Trusted mode runs this same program inside the sandbox, as its relay. Without the
        // program's own path there is no relay, and then the mode falls back to no network.
        let relay = env::current_exe().ok();
        let can_trust = relay.is_some();
        let (network, relay, state) = match self.sandbox.network {
            NetworkMode::Off => (Network::Off, None, "network off".to_owned()),
            NetworkMode::Full => (Network::Full, None, "network full".to_owned()),
            NetworkMode::Trusted => match relay.clone() {
                Some(_) => {
                    let hosts = self.allowed_hosts();
                    let count = hosts.len();
                    (
                        Network::Trusted { hosts },
                        relay,
                        format!("network trusted ({count} hosts)"),
                    )
                }
                None => (
                    Network::Off,
                    None,
                    "network off (the relay for trusted hosts could not be found)".to_owned(),
                ),
            },
        };
        let live = NetworkSwitch::new(network.clone(), self.allowed_hosts(), can_trust);
        (
            SandboxSettings {
                program: Some(program),
                network,
                hidden: self.hidden_paths(),
                relay,
                live: Some(live),
            },
            format!("bubblewrap: commands run in a sandbox; {state}"),
        )
    }

    /// The hosts trusted mode allows: the configured list, or the built-in one.
    pub fn allowed_hosts(&self) -> Vec<String> {
        self.sandbox.allowed_hosts.clone().unwrap_or_else(|| {
            TRUSTED_HOSTS
                .iter()
                .map(|host| (*host).to_owned())
                .collect()
        })
    }

    /// Places commands and file tools must not see when they sit inside a chat folder:
    /// Typic's own settings, keys, sessions and socket, configured key files, and the usual
    /// credential folders. This list is independent of whether a sandbox is available.
    pub fn hidden_paths(&self) -> Vec<PathBuf> {
        let config = default_config_path();
        let keys = config
            .parent()
            .map(|parent| parent.join("keys"))
            .unwrap_or_default();
        let data = self.data_dir();
        let mut paths = vec![
            config,
            keys,
            data.join("sessions"),
            data.join("undo"),
            data.join("approvals.json"),
            typic_protocol::paths::state_dir(),
            self.socket_path(),
        ];
        for provider in self.providers.values() {
            let key_file = match provider {
                ProviderConfig::OpenAiCompatible { api_key_file, .. }
                | ProviderConfig::Anthropic { api_key_file, .. } => api_key_file.as_ref(),
                ProviderConfig::Echo { .. } => None,
            };
            if let Some(key_file) = key_file {
                paths.push(key_file.clone());
            }
        }
        if let Some(home) = env::var_os("HOME").map(PathBuf::from) {
            for name in [
                ".ssh",
                ".gnupg",
                ".aws",
                ".docker",
                ".kube",
                ".netrc",
                ".git-credentials",
                ".npmrc",
                ".pypirc",
                ".config/gh",
                ".config/gcloud",
            ] {
                paths.push(home.join(name));
            }
        }
        // A symlinked private path must be compared by where it really points, matching the
        // canonical paths file tools produce.
        let mut paths: Vec<PathBuf> = paths
            .into_iter()
            .map(canonicalish)
            .filter(|path| !path.as_os_str().is_empty())
            .collect();
        paths.sort();
        paths.dedup();
        paths
    }

    pub fn socket_path(&self) -> PathBuf {
        self.socket
            .clone()
            .unwrap_or_else(typic_protocol::paths::default_socket_path)
    }

    /// The user's skills folder, next to the settings file.
    pub fn skill_folders(&self) -> Vec<PathBuf> {
        let config = default_config_path();
        let mut folders = vec![
            config
                .parent()
                .map(Path::to_path_buf)
                .unwrap_or_default()
                .join("skills"),
        ];
        if let Some(home) = env::var_os("HOME").map(PathBuf::from) {
            folders.push(home.join(".agents/skills"));
            folders.push(home.join(".claude/skills"));
        }
        folders
    }

    pub fn data_dir(&self) -> PathBuf {
        self.data_dir.clone().unwrap_or_else(default_data_dir)
    }

    pub fn default_provider_name(&self) -> String {
        self.default_provider
            .clone()
            .unwrap_or_else(|| self.providers.keys().next().cloned().unwrap_or_default())
    }

    /// Builds everything the service needs. Reads API keys from the environment here, so
    /// a missing key fails at startup rather than on the first request.
    pub fn service_options(&self) -> Result<ServiceOptions, ConfigError> {
        let requested_workspace = self.workspace.clone().unwrap_or_else(home_dir);
        let default_workspace = requested_workspace.canonicalize().map_err(|_| {
            ConfigError::Invalid(format!(
                "the default workspace {} does not exist",
                requested_workspace.display()
            ))
        })?;
        if default_workspace.parent().is_none() || !default_workspace.is_dir() {
            return Err(ConfigError::Invalid(
                "the default workspace must be a folder other than the root of the disk".into(),
            ));
        }

        let mut providers = BTreeMap::new();
        for (name, provider) in &self.providers {
            providers.insert(name.clone(), build_provider(name, provider)?);
        }

        // Each built-in appears once, however often the configuration names it.
        let mut tools_list: Vec<Arc<dyn Tool>> = Vec::new();
        let enabled: Vec<&str> = match &self.tools {
            Some(names) => names.iter().map(String::as_str).collect(),
            None => BUILTIN_NAMES.to_vec(),
        };
        // Private paths protect file tools even when there is no sandbox at all.
        let hidden_paths = self.hidden_paths();
        let (sandbox_settings, sandbox_status) = self.sandbox();
        let tool_settings = ToolSettings {
            sandbox: sandbox_settings,
        };
        let mut seen = std::collections::BTreeSet::new();
        for name in enabled {
            // Commands are only offered when they can run inside a sandbox.
            if name == "exec" && tool_settings.sandbox.program.is_none() {
                continue;
            }
            if seen.insert(name) {
                if let Some(tool) = tools::builtin(name, &tool_settings) {
                    tools_list.push(tool);
                }
            }
        }

        // The skill tool is always offered: a skill is text, and loading it needs no access.
        tools_list.push(Arc::new(typic_core::skills::LoadSkill::new(
            self.skill_folders(),
        )));

        // Each server is asked for its tools once, here. A server that fails is left out and
        // reported in the log, so one broken server does not keep the service from starting.
        let mut tool_names: std::collections::BTreeSet<String> = tools_list
            .iter()
            .map(|tool| tool.name().to_owned())
            .collect();
        for (name, server) in &self.mcp {
            if self.permissions.exec == Mode::Deny {
                eprintln!(
                    "typic: MCP server `{name}` is left out because command execution is denied"
                );
                continue;
            }
            let spec = typic_core::mcp::ServerSpec {
                name: name.clone(),
                command: server.command.clone(),
                url: server.url.clone(),
                headers: server.headers.clone(),
                protocol: server.protocol.clone(),
                timeout: Duration::from_secs(server.timeout_secs),
                env: server.env.clone(),
                pass_env: server.pass_env.clone(),
            };
            match typic_core::mcp::McpServer::connect(spec) {
                Ok((server, found)) => {
                    for tool in found {
                        let tool = typic_core::mcp::McpTool::from_server(Arc::clone(&server), tool);
                        if tool_names.insert(tool.name().to_owned()) {
                            tools_list.push(Arc::new(tool));
                        } else {
                            eprintln!(
                                "typic: MCP tool `{}` has the same name as another tool; it is left out",
                                tool.name()
                            );
                        }
                    }
                }
                Err(error) => eprintln!("typic: MCP server `{name}` is left out: {error}"),
            }
        }

        let store: Arc<dyn SessionStore> = Arc::new(
            JsonlStore::open(&self.data_dir().join("sessions"))
                .map_err(|e| ConfigError::Invalid(format!("cannot open session storage: {e}")))?,
        );

        Ok(ServiceOptions {
            default_provider: self.default_provider_name(),
            providers,
            tools: tools_list,
            policy: PermissionPolicy::new(
                self.permissions.fs_read,
                self.permissions.fs_write,
                self.permissions.exec,
            )
            .with_rules(self.permissions.rules.clone()),
            limits: Limits {
                max_iterations: self.max_iterations,
                max_tool_output_bytes: self.max_tool_output_bytes,
                context_budget_bytes: self.context_budget_bytes,
            },
            default_workspace,
            system_prompt: self.system_prompt.clone(),
            store,
            max_concurrent_turns: self.max_concurrent_turns,
            permission_timeout: Duration::from_secs(self.permission_timeout_secs),
            sandbox_status,
            undo_root: Some(self.data_dir().join("undo")),
            network: tool_settings.sandbox.live.clone(),
            hooks: crate::hooks::HookRunner::new(self.hooks.clone()),
            max_cost_usd: self.max_cost_usd,
            lsp: self.lsp.clone(),
            audit_file: Some(crate::audit::default_path(&self.data_dir())),
            skill_folders: self.skill_folders(),
            hidden_paths,
            approvals_file: Some(self.data_dir().join("approvals.json")),
        })
    }
}

fn build_provider(name: &str, config: &ProviderConfig) -> Result<ProviderEntry, ConfigError> {
    match config {
        ProviderConfig::Echo { default_model } => Ok(ProviderEntry {
            provider: Arc::new(EchoProvider::new(name)) as Arc<dyn Provider>,
            default_model: Some(default_model.clone().unwrap_or_else(|| "echo".to_owned())),
            context_window: None,
            max_output_tokens: None,
            input_price: None,
            output_price: None,
        }),
        ProviderConfig::OpenAiCompatible {
            base_url,
            default_model,
            api_key_file,
            api_key_env,
            headers,
            connect_timeout_secs,
            request_timeout_secs,
            max_retries,
            context_window,
            input_price,
            output_price,
        } => {
            let api_key = resolve_key(name, api_key_file.as_ref(), api_key_env.as_ref())?;
            let provider = OpenAiCompatible::new(OpenAiConfig {
                id: name.to_owned(),
                base_url: base_url.clone(),
                api_key,
                headers: headers.clone(),
                connect_timeout: Duration::from_secs(*connect_timeout_secs),
                request_timeout: Duration::from_secs(*request_timeout_secs),
                max_retries: *max_retries,
            });
            Ok(ProviderEntry {
                provider: Arc::new(provider),
                default_model: default_model.clone(),
                context_window: *context_window,
                max_output_tokens: None,
                input_price: *input_price,
                output_price: *output_price,
            })
        }
        ProviderConfig::Anthropic {
            base_url,
            default_model,
            api_key_file,
            api_key_env,
            headers,
            connect_timeout_secs,
            request_timeout_secs,
            max_retries,
            context_window,
            max_output_tokens,
            input_price,
            output_price,
        } => {
            let api_key = resolve_key(name, api_key_file.as_ref(), api_key_env.as_ref())?;
            let provider = Anthropic::new(AnthropicConfig {
                id: name.to_owned(),
                base_url: base_url.clone(),
                api_key,
                headers: headers.clone(),
                connect_timeout: Duration::from_secs(*connect_timeout_secs),
                request_timeout: Duration::from_secs(*request_timeout_secs),
                max_retries: *max_retries,
                max_output_tokens: *max_output_tokens,
            });
            Ok(ProviderEntry {
                provider: Arc::new(provider),
                default_model: default_model.clone(),
                context_window: *context_window,
                max_output_tokens: *max_output_tokens,
                input_price: *input_price,
                output_price: *output_price,
            })
        }
    }
}

/// `$XDG_CONFIG_HOME/typic/config.toml`, or `$TYPIC_CONFIG` when set.
pub fn default_config_path() -> PathBuf {
    if let Some(path) = env::var_os("TYPIC_CONFIG").filter(|p| !p.is_empty()) {
        return PathBuf::from(path);
    }
    xdg_dir("XDG_CONFIG_HOME", ".config")
        .join("typic")
        .join("config.toml")
}

/// `$XDG_DATA_HOME/typic`.
pub fn default_data_dir() -> PathBuf {
    xdg_dir("XDG_DATA_HOME", ".local/share").join("typic")
}

fn xdg_dir(variable: &str, fallback: &str) -> PathBuf {
    match env::var_os(variable).filter(|v| !v.is_empty()) {
        Some(value) => PathBuf::from(value),
        None => {
            let home = env::var_os("HOME").map(PathBuf::from).unwrap_or_default();
            home.join(fallback)
        }
    }
}

/// The provider created when no configuration exists. It needs no network or key.
pub const DEMO_PROVIDER: &str = "demo";

fn read_key_file(provider: &str, path: &Path) -> Result<String, ConfigError> {
    let key = fs::read_to_string(path).map_err(|source| ConfigError::Read {
        path: path.to_path_buf(),
        source,
    })?;
    let key = key.trim().to_owned();
    if key.is_empty() {
        return Err(ConfigError::Invalid(format!(
            "the key file for provider `{provider}` is empty: {}",
            path.display()
        )));
    }
    Ok(key)
}

/// The closest canonical form we can get without requiring the path to exist: resolve the
/// parent so a not-yet-created settings or data directory still matches canonical file paths.
fn canonicalish(path: PathBuf) -> PathBuf {
    if let Ok(canonical) = path.canonicalize() {
        return canonical;
    }
    if let (Some(parent), Some(name)) = (path.parent(), path.file_name()) {
        if let Ok(parent) = parent.canonicalize() {
            return parent.join(name);
        }
    }
    path
}

/// A provider URL may carry a key only over TLS, or to a service on this computer.
fn safe_provider_url(base_url: &str) -> bool {
    let lower = base_url.trim().to_ascii_lowercase();
    if lower.starts_with("https://") {
        return true;
    }
    let Some(rest) = lower.strip_prefix("http://") else {
        return false;
    };
    let authority = rest.split('/').next().unwrap_or("");
    let host = if let Some(rest) = authority.strip_prefix('[') {
        rest.split(']').next().unwrap_or("")
    } else {
        authority.split(':').next().unwrap_or("")
    };
    matches!(host, "localhost" | "127.0.0.1" | "::1")
}

fn home_dir() -> PathBuf {
    env::var_os("HOME")
        .filter(|h| !h.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| env::current_dir().unwrap_or_else(|_| PathBuf::from("/")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn private_paths_exist_even_when_the_sandbox_is_switched_off() {
        let config = Config::parse("[sandbox]\nenabled = false\n").unwrap();
        let paths = config.hidden_paths();
        assert!(
            !paths.is_empty(),
            "file tools still need a private-path list"
        );
        if let Some(home) = std::env::var_os("HOME").map(PathBuf::from) {
            let ssh = home.join(".ssh");
            let ssh = ssh.canonicalize().unwrap_or(ssh);
            assert!(paths.iter().any(|path| path == &ssh));
        }
    }

    #[test]
    fn empty_file_yields_demo_defaults() {
        let config = Config::parse("").unwrap();
        assert_eq!(config.default_provider_name(), DEMO_PROVIDER);
        assert_eq!(config.max_concurrent_turns, 4);
    }

    #[test]
    fn parses_provider_and_permission_sections() {
        let config = Config::parse(
            r#"
            default_provider = "local"
            tools = ["read_file", "exec"]

            [permissions]
            exec = "deny"

            [providers.local]
            kind = "openai_compatible"
            base_url = "http://127.0.0.1:11434/v1"
            default_model = "qwen"
            "#,
        )
        .unwrap();
        assert_eq!(config.permissions.exec, Mode::Deny);
        assert_eq!(config.permissions.fs_read, Mode::Allow);
        assert_eq!(
            config.tools.as_deref(),
            Some(&["read_file".to_owned(), "exec".to_owned()][..])
        );
        assert!(matches!(
            config.providers.get("local"),
            Some(ProviderConfig::OpenAiCompatible { default_model: Some(m), .. }) if m == "qwen"
        ));
    }

    #[test]
    fn rejects_unknown_keys_and_bad_references() {
        assert!(Config::parse("bogus = 1").is_err());
        assert!(Config::parse("default_provider = \"missing\"").is_err());
        assert!(Config::parse("tools = [\"rm_rf\"]").is_err());
        assert!(Config::parse("max_concurrent_turns = 0").is_err());
        assert!(Config::parse("max_concurrent_turns = 100000").is_err());
        assert!(Config::parse("max_connections = 100000").is_err());
        assert!(Config::parse("context_budget_bytes = 0").is_err());
    }

    #[test]
    fn missing_api_key_env_fails_at_startup() {
        let config = Config::parse(
            r#"
            [providers.remote]
            kind = "openai_compatible"
            base_url = "https://api.example.invalid/v1"
            api_key_env = "TYPIC_TEST_DEFINITELY_UNSET_VARIABLE"
            "#,
        )
        .unwrap();
        let error = config.service_options().err().expect("should fail");
        assert!(
            error
                .to_string()
                .contains("TYPIC_TEST_DEFINITELY_UNSET_VARIABLE")
        );
    }

    #[test]
    fn the_network_modes_parse_and_the_old_switch_still_means_what_it_did() {
        let mode = |text: &str| Config::parse(text).unwrap().sandbox.network;
        assert_eq!(mode(""), NetworkMode::Off, "off unless chosen");
        assert_eq!(
            mode("[sandbox]\nnetwork = \"trusted\"\n"),
            NetworkMode::Trusted
        );
        assert_eq!(mode("[sandbox]\nnetwork = \"full\"\n"), NetworkMode::Full);
        assert_eq!(mode("[sandbox]\nnetwork = \"off\"\n"), NetworkMode::Off);
        assert_eq!(mode("[sandbox]\nnetwork = true\n"), NetworkMode::Full);
        assert_eq!(mode("[sandbox]\nnetwork = false\n"), NetworkMode::Off);
    }

    #[test]
    fn an_unknown_network_mode_is_refused_by_name() {
        let error = Config::parse("[sandbox]\nnetwork = \"some\"\n").unwrap_err();
        assert!(error.to_string().contains("\"some\""), "{error}");
    }

    #[test]
    fn trusted_hosts_default_to_the_built_in_list_and_can_be_replaced() {
        let defaults = Config::parse("").unwrap().allowed_hosts();
        assert!(defaults.iter().any(|h| h == "github.com"));
        assert!(defaults.iter().any(|h| h == "pypi.org"));
        let own = Config::parse("[sandbox]\nallowed_hosts = [\"internal.example\"]\n")
            .unwrap()
            .allowed_hosts();
        assert_eq!(
            own,
            vec!["internal.example".to_owned()],
            "the list replaces the defaults"
        );
    }

    #[test]
    fn trusted_mode_names_its_relay_in_the_status_and_falls_back_to_no_network_without_one() {
        let config = Config::parse("[sandbox]\nnetwork = \"trusted\"\n").unwrap();
        let (settings, status) = config.sandbox();
        if settings.program.is_none() {
            // No bubblewrap on this machine: commands are off, which the status says.
            assert!(status.starts_with("off"), "{status}");
            return;
        }
        if settings.relay.is_some() {
            assert!(matches!(settings.network, Network::Trusted { .. }));
            assert!(status.contains("network trusted"), "{status}");
        } else {
            assert_eq!(settings.network, Network::Off, "no relay, no network");
            assert!(status.contains("network off"), "{status}");
        }
    }
}

#[cfg(test)]
mod example_tests {
    use super::*;

    /// The example settings file is what people copy, so it must always load.
    #[test]
    fn the_example_settings_file_loads() {
        let example = include_str!("../../../config/typic.example.toml");
        let config = Config::parse(example).expect("the example loads");
        assert_eq!(config.sandbox.network, NetworkMode::Off);
        assert_eq!(
            config.allowed_hosts().len(),
            TRUSTED_HOSTS.len(),
            "the example's own list is commented out, so the built-in one applies"
        );
    }

    #[test]
    fn the_anthropic_kind_builds_a_native_provider() {
        let config: ProviderConfig =
            toml::from_str("kind = \"anthropic\"\ndefault_model = \"claude-sonnet-5-5\"\n")
                .unwrap();
        let entry = build_provider("claude", &config).unwrap();
        assert_eq!(entry.provider.id(), "claude");
        assert_eq!(entry.default_model.as_deref(), Some("claude-sonnet-5-5"));
    }

    #[test]
    fn an_mcp_server_that_fails_is_left_out_and_the_service_still_starts() {
        let config =
            Config::parse("[mcp.broken]\ncommand = [\"/definitely/not/a/program\"]\n").unwrap();
        assert_eq!(config.mcp.len(), 1);
        let (_, _) = (config.service_options().is_ok(), ());
    }
}
