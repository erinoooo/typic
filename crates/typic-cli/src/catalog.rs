//! The providers Typic can connect to, and what is known about their models.
//!
//! Online services come from [models.dev](https://models.dev), a public catalogue of providers
//! and models with their context sizes, output limits, abilities and prices. Typic downloads it
//! when the provider page opens, keeps a trimmed copy in its cache folder for a day, and works
//! from that copy offline. Services on this computer (Ollama, LM Studio, llama.cpp, vLLM) and
//! any other OpenAI-compatible address are built in, and are asked about their models directly.

use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::sync::OnceLock;
use std::time::{Duration, SystemTime};

use serde::{Deserialize, Serialize};

/// Where the catalogue is downloaded from.
pub const MODELS_DEV_URL: &str = "https://models.dev/api.json";

/// How long a downloaded catalogue is used before it is fetched again.
pub const FRESH_FOR: Duration = Duration::from_secs(24 * 60 * 60);

/// The services most people look for, shown first, in this order.
const POPULAR: &[&str] = &[
    "anthropic",
    "openai",
    "google",
    "openrouter",
    "deepseek",
    "mistral",
    "xai",
    "groq",
    "togetherai",
    "fireworks-ai",
    "cerebras",
    "huggingface",
];

/// Environment variables that are safe to use automatically for a known service. A remote
/// catalogue may not redirect one of these to an unrelated secret.
fn known_env(id: &str) -> Vec<String> {
    let names: &[&str] = match id {
        "anthropic" => &["ANTHROPIC_API_KEY"],
        "openai" => &["OPENAI_API_KEY"],
        "google" => &["GOOGLE_GENERATIVE_AI_API_KEY", "GEMINI_API_KEY"],
        "openrouter" => &["OPENROUTER_API_KEY"],
        "deepseek" => &["DEEPSEEK_API_KEY"],
        "mistral" => &["MISTRAL_API_KEY"],
        "xai" => &["XAI_API_KEY"],
        "groq" => &["GROQ_API_KEY"],
        "togetherai" => &["TOGETHER_API_KEY"],
        "fireworks-ai" => &["FIREWORKS_API_KEY"],
        "cerebras" => &["CEREBRAS_API_KEY"],
        "huggingface" => &["HF_TOKEN"],
        "cohere" => &["COHERE_API_KEY"],
        "perplexity" => &["PERPLEXITY_API_KEY"],
        "opencode" | "opencode-go" => &["OPENCODE_API_KEY"],
        _ => &[],
    };
    names.iter().map(|name| (*name).to_owned()).collect()
}

/// An endpoint may carry a key only when it is encrypted, or when it is on this computer.
pub(crate) fn safe_endpoint(base_url: &str) -> bool {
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

/// OpenAI-compatible addresses for services that models.dev describes only by their own SDK.
const KNOWN_ENDPOINTS: &[(&str, &str)] = &[
    ("openai", "https://api.openai.com/v1"),
    ("openrouter", "https://openrouter.ai/api/v1"),
    ("deepseek", "https://api.deepseek.com"),
    ("fireworks-ai", "https://api.fireworks.ai/inference/v1"),
    ("huggingface", "https://router.huggingface.co/v1"),
    (
        "google",
        "https://generativelanguage.googleapis.com/v1beta/openai",
    ),
    ("groq", "https://api.groq.com/openai/v1"),
    ("mistral", "https://api.mistral.ai/v1"),
    ("xai", "https://api.x.ai/v1"),
    ("togetherai", "https://api.together.xyz/v1"),
    ("cerebras", "https://api.cerebras.ai/v1"),
    ("perplexity", "https://api.perplexity.ai"),
    ("deepinfra", "https://api.deepinfra.com/v1/openai"),
    ("cohere", "https://api.cohere.ai/compatibility/v1"),
    ("venice", "https://api.venice.ai/api/v1"),
    ("vercel", "https://ai-gateway.vercel.sh/v1"),
    ("aihubmix", "https://aihubmix.com/v1"),
];

/// Which group a provider is shown under on the selection page.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Group {
    /// An online service whose key is already on this computer.
    Ready,
    Popular,
    Local,
    Custom,
    /// Every other online service in the catalogue.
    More,
    Demo,
}

impl Group {
    pub fn title(self) -> &'static str {
        match self {
            Group::Ready => "Keys found on this computer",
            Group::Popular => "Online services",
            Group::Local => "On this computer",
            Group::Custom => "Any compatible service",
            Group::More => "More online services",
            Group::Demo => "Try it out",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// Speaks the OpenAI chat API at `base_url`.
    OpenAiCompatible,
    /// Speaks Anthropic's Messages API at `base_url`.
    Anthropic,
    /// The built-in demo, with no network or key.
    Demo,
}

/// A server on this computer, and so which of its own APIs describes its models.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Local {
    Ollama,
    LmStudio,
    LlamaCpp,
    Vllm,
}

/// What is known about one model. Anything a source does not say is `None` or `false`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Model {
    pub id: String,
    pub name: String,
    /// Tokens the model reads at once.
    pub context: Option<u64>,
    /// Tokens the model may write in one reply.
    pub output: Option<u64>,
    pub tools: bool,
    pub reasoning: bool,
    pub images: bool,
    /// `YYYY-MM-DD`, used to put newer models first.
    pub released: Option<String>,
    /// US dollars per million input and output tokens.
    pub input_price: Option<f64>,
    pub output_price: Option<f64>,
}

impl Model {
    pub fn named(id: &str) -> Self {
        Self {
            id: id.to_owned(),
            name: id.to_owned(),
            ..Self::default()
        }
    }
}

#[derive(Debug, Clone)]
pub struct Provider {
    /// Stable identifier used in the settings file, such as `openai`.
    pub id: String,
    pub name: String,
    pub description: String,
    pub base_url: String,
    /// Environment variables that commonly hold this provider's key, checked in order.
    pub key_env: Vec<String>,
    pub needs_key: bool,
    pub group: Group,
    pub kind: Kind,
    /// The models the catalogue lists, newest first. Empty for services asked directly.
    pub models: Vec<Model>,
    pub local: Option<Local>,
}

fn local(id: &str, name: &str, description: &str, base_url: &str, kind: Local) -> Provider {
    Provider {
        id: id.to_owned(),
        name: name.to_owned(),
        description: description.to_owned(),
        base_url: base_url.to_owned(),
        key_env: Vec::new(),
        needs_key: false,
        group: Group::Local,
        kind: Kind::OpenAiCompatible,
        models: Vec::new(),
        local: Some(kind),
    }
}

/// The providers that do not come from the catalogue.
pub fn builtin() -> Vec<Provider> {
    vec![
        local(
            "ollama",
            "Ollama",
            "runs models on this computer",
            "http://localhost:11434/v1",
            Local::Ollama,
        ),
        local(
            "lmstudio",
            "LM Studio",
            "its local server, started from the app",
            "http://localhost:1234/v1",
            Local::LmStudio,
        ),
        local(
            "llamacpp",
            "llama.cpp server",
            "llama-server on port 8080",
            "http://localhost:8080/v1",
            Local::LlamaCpp,
        ),
        local(
            "vllm",
            "vLLM",
            "a vLLM server on port 8000",
            "http://localhost:8000/v1",
            Local::Vllm,
        ),
        Provider {
            id: "custom".into(),
            name: "Any OpenAI-compatible API".into(),
            description: "type the address yourself".into(),
            base_url: String::new(),
            key_env: Vec::new(),
            needs_key: false,
            group: Group::Custom,
            kind: Kind::OpenAiCompatible,
            models: Vec::new(),
            local: None,
        },
        Provider {
            id: "demo".into(),
            name: "Demo".into(),
            description: "no AI; just look around".into(),
            base_url: String::new(),
            key_env: Vec::new(),
            needs_key: false,
            group: Group::Demo,
            kind: Kind::Demo,
            models: Vec::new(),
            local: None,
        },
    ]
}

// ---------------------------------------------------------------------------------------------
// models.dev
// ---------------------------------------------------------------------------------------------

#[derive(Debug, Serialize, Deserialize)]
struct DevProvider {
    name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    npm: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    api: Option<String>,
    #[serde(default)]
    models: BTreeMap<String, DevModel>,
}

#[derive(Debug, Serialize, Deserialize)]
struct DevModel {
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    tool_call: bool,
    #[serde(default)]
    reasoning: bool,
    #[serde(default)]
    attachment: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    release_date: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    limit: Option<DevLimit>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    cost: Option<DevCost>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    modalities: Option<DevModalities>,
}

#[derive(Debug, Serialize, Deserialize)]
struct DevLimit {
    #[serde(default)]
    context: Option<u64>,
    #[serde(default)]
    output: Option<u64>,
}

#[derive(Debug, Serialize, Deserialize)]
struct DevCost {
    #[serde(default)]
    input: Option<f64>,
    #[serde(default)]
    output: Option<f64>,
}

#[derive(Debug, Serialize, Deserialize)]
struct DevModalities {
    #[serde(default)]
    input: Vec<String>,
}

/// The address and protocol for a catalogue entry, or `None` when Typic cannot drive it: a
/// cloud account that needs several credentials, or an address with an account in it.
fn endpoint(id: &str, provider: &DevProvider) -> Option<(String, Kind)> {
    // Known services always use the address built into this program. A compromise of the
    // downloaded catalogue must not be able to redirect their keys somewhere else.
    if let Some((_, url)) = KNOWN_ENDPOINTS.iter().find(|(known, _)| *known == id) {
        return Some(((*url).to_owned(), Kind::OpenAiCompatible));
    }
    if id == "anthropic" {
        return Some(("https://api.anthropic.com/v1".to_owned(), Kind::Anthropic));
    }
    // Only providers whose published SDK is one of the protocols this client implements.
    // Letting every catalogue entry through produced setup pages for Bedrock, Vertex, Azure
    // and other services that cannot work with a bearer key and an OpenAI-shaped request.
    let kind = match provider.npm.as_deref() {
        Some("@ai-sdk/anthropic") => Kind::Anthropic,
        Some(
            "@ai-sdk/openai-compatible"
            | "@ai-sdk/openai"
            | "@ai-sdk/deepseek"
            | "@ai-sdk/mistral"
            | "@ai-sdk/togetherai"
            | "@ai-sdk/fireworks"
            | "@ai-sdk/groq"
            | "@ai-sdk/xai"
            | "@ai-sdk/cerebras"
            | "@ai-sdk/perplexity"
            | "@ai-sdk/cohere"
            | "@ai-sdk/huggingface",
        ) => Kind::OpenAiCompatible,
        _ => return None,
    };
    match provider.api.as_deref().map(str::trim) {
        Some(api) if api.contains('$') || api.contains('{') => None,
        Some(api) if safe_endpoint(api) => Some((api.trim_end_matches('/').to_owned(), kind)),
        _ => None,
    }
}

fn convert_model(id: &str, model: &DevModel) -> Model {
    Model {
        id: id.to_owned(),
        name: model.name.clone().unwrap_or_else(|| id.to_owned()),
        context: model
            .limit
            .as_ref()
            .and_then(|l| l.context)
            .filter(|n| *n > 0),
        output: model
            .limit
            .as_ref()
            .and_then(|l| l.output)
            .filter(|n| *n > 0),
        tools: model.tool_call,
        reasoning: model.reasoning,
        images: model.attachment
            || model
                .modalities
                .as_ref()
                .is_some_and(|m| m.input.iter().any(|kind| kind == "image")),
        released: model.release_date.clone(),
        input_price: model.cost.as_ref().and_then(|c| c.input),
        output_price: model.cost.as_ref().and_then(|c| c.output),
    }
}

/// A short line about a service: how many models it offers and the largest context.
fn describe(models: &[Model]) -> String {
    let noun = if models.len() == 1 { "model" } else { "models" };
    match models.iter().filter_map(|m| m.context).max() {
        Some(most) => format!(
            "{} {noun}, up to {} context",
            models.len(),
            crate::tui::transcript::count(most)
        ),
        None => format!("{} {noun}", models.len()),
    }
}

/// Reads the catalogue, in models.dev's own shape or the trimmed copy in the cache, into the
/// online services Typic can use. Only models that can use tools are kept: Typic works through
/// tools, and a model without them could only talk.
pub fn parse_models_dev(json: &str) -> Result<Vec<Provider>, String> {
    let catalogue: BTreeMap<String, DevProvider> = serde_json::from_str(json)
        .map_err(|e| format!("the models.dev catalogue was not understood: {e}"))?;
    let mut providers = Vec::new();
    for (id, entry) in &catalogue {
        // Built-in local services and the demo have their own entries and must not be
        // shadowed by a remote catalogue entry with the same id.
        if matches!(
            id.as_str(),
            "ollama" | "lmstudio" | "llamacpp" | "vllm" | "custom" | "demo"
        ) || id.is_empty()
            || id.len() > 128
            || !id
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
        {
            continue;
        }
        let Some((base_url, kind)) = endpoint(id, entry) else {
            continue;
        };
        let mut models: Vec<Model> = entry
            .models
            .iter()
            .filter(|(_, m)| m.tool_call)
            .map(|(model_id, m)| convert_model(model_id, m))
            .collect();
        if models.is_empty() {
            continue;
        }
        // Newest first; models without a date go last, in name order.
        models.sort_by(|a, b| b.released.cmp(&a.released).then(a.name.cmp(&b.name)));
        let group = if POPULAR.contains(&id.as_str()) {
            Group::Popular
        } else {
            Group::More
        };
        providers.push(Provider {
            id: id.clone(),
            name: entry.name.clone(),
            description: describe(&models),
            base_url,
            // Only variables for known services are used automatically. A catalogue entry
            // cannot nominate an unrelated secret (for example AWS keys) as its own.
            key_env: known_env(id),
            needs_key: true,
            group,
            kind,
            models,
            local: None,
        });
    }
    if providers.is_empty() {
        return Err("the models.dev catalogue listed no services Typic can use".to_owned());
    }
    providers.sort_by(|a, b| {
        let rank = |p: &Provider| {
            POPULAR
                .iter()
                .position(|id| *id == p.id)
                .unwrap_or(POPULAR.len())
        };
        rank(a)
            .cmp(&rank(b))
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });
    Ok(providers)
}

/// The catalogue with only what Typic reads: services it can drive and models with tools, and
/// only the fields it uses. About a quarter of the full download.
pub fn trim_models_dev(json: &str) -> Result<String, String> {
    let mut catalogue: BTreeMap<String, DevProvider> = serde_json::from_str(json)
        .map_err(|e| format!("the models.dev catalogue was not understood: {e}"))?;
    catalogue.retain(|id, provider| endpoint(id, provider).is_some());
    for provider in catalogue.values_mut() {
        provider.models.retain(|_, m| m.tool_call);
    }
    catalogue.retain(|_, provider| !provider.models.is_empty());
    serde_json::to_string(&catalogue).map_err(|e| format!("could not keep the catalogue: {e}"))
}

/// Where the trimmed catalogue is kept between runs.
pub fn cache_path() -> PathBuf {
    let base = std::env::var_os("XDG_CACHE_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .unwrap_or_else(|| {
            PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".cache")
        });
    base.join("typic").join("models.json")
}

/// The online services from the cache, and how old the cache is. `None` when there is none.
pub fn cached() -> Option<(Vec<Provider>, Duration)> {
    let path = cache_path();
    let text = std::fs::read_to_string(&path).ok()?;
    let age = std::fs::metadata(&path)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| SystemTime::now().duration_since(t).ok())
        .unwrap_or(Duration::MAX);
    parse_models_dev(&text).ok().map(|p| (p, age))
}

/// Downloads the catalogue, keeps a trimmed copy in the cache, and returns its services.
pub fn download() -> Result<Vec<Provider>, String> {
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_connect(Some(Duration::from_secs(8)))
        .timeout_global(Some(Duration::from_secs(30)))
        .https_only(true)
        .max_redirects(0)
        .build()
        .into();
    let body = agent
        .get(MODELS_DEV_URL)
        .header("Accept", "application/json")
        .call()
        .map_err(|e| format!("could not reach models.dev ({e})"))?
        .body_mut()
        .with_config()
        .limit(64 * 1024 * 1024)
        .read_to_string()
        .map_err(|e| format!("the models.dev catalogue could not be read ({e})"))?;
    let trimmed = trim_models_dev(&body)?;
    let providers = parse_models_dev(&trimmed)?;
    let path = cache_path();
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    // A failed write only costs a download next time.
    let temporary = path.with_extension("json.tmp");
    if std::fs::write(&temporary, &trimmed).is_ok() {
        let _ = std::fs::rename(&temporary, &path);
    }
    Ok(providers)
}

/// A provider's display name, such as `Anthropic` for `anthropic`. Built-in names are known;
/// online ones are read once from the cached catalogue.
pub fn name_of(id: &str) -> Option<String> {
    if let Some(provider) = builtin().into_iter().find(|p| p.id == id) {
        return Some(provider.name);
    }
    static NAMES: OnceLock<HashMap<String, String>> = OnceLock::new();
    NAMES
        .get_or_init(|| {
            cached()
                .map(|(providers, _)| providers.into_iter().map(|p| (p.id, p.name)).collect())
                .unwrap_or_default()
        })
        .get(id)
        .cloned()
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = r#"{
      "anthropic": {"id":"anthropic","name":"Anthropic","env":["ANTHROPIC_API_KEY"],"npm":"@ai-sdk/anthropic",
        "models":{
          "claude-old":{"name":"Claude Old","tool_call":true,"release_date":"2024-01-01","limit":{"context":100000,"output":4096}},
          "claude-new":{"name":"Claude New","tool_call":true,"reasoning":true,"attachment":true,"release_date":"2025-10-15",
             "limit":{"context":200000,"output":64000},"cost":{"input":3,"output":15}},
          "embedder":{"name":"Embedder","tool_call":false}
        }},
      "openai": {"name":"OpenAI","env":["OPENAI_API_KEY"],"npm":"@ai-sdk/openai",
        "models":{"gpt-x":{"name":"GPT X","tool_call":true,"limit":{"context":400000,"output":128000}}}},
      "deepseek": {"name":"DeepSeek","env":["DEEPSEEK_API_KEY"],"npm":"@ai-sdk/openai-compatible","api":"https://api.deepseek.com/",
        "models":{"deepseek-chat":{"name":"DeepSeek Chat","tool_call":true}}},
      "minimax": {"name":"MiniMax","env":["MINIMAX_API_KEY"],"npm":"@ai-sdk/anthropic","api":"https://api.minimax.io/anthropic/v1",
        "models":{"m2":{"name":"M2","tool_call":true}}},
      "cloudflare-workers-ai": {"name":"Cloudflare","env":["CLOUDFLARE_ACCOUNT_ID","CLOUDFLARE_API_KEY"],
        "api":"https://api.cloudflare.com/client/v4/accounts/${CLOUDFLARE_ACCOUNT_ID}/ai/v1",
        "models":{"llama":{"name":"Llama","tool_call":true}}},
      "amazon-bedrock": {"name":"Bedrock","env":["AWS_ACCESS_KEY_ID"],"npm":"@ai-sdk/amazon-bedrock",
        "models":{"x":{"name":"X","tool_call":true}}},
      "chatty": {"name":"Chatty","env":["CHATTY_KEY"],"api":"https://chatty.example/v1",
        "models":{"talker":{"name":"Talker","tool_call":false}}}
    }"#;

    #[test]
    fn catalogue_entries_become_services_with_the_right_address_and_protocol() {
        let providers = parse_models_dev(SAMPLE).unwrap();
        let ids: Vec<&str> = providers.iter().map(|p| p.id.as_str()).collect();
        assert_eq!(
            ids,
            ["anthropic", "openai", "deepseek", "minimax"],
            "popular first"
        );
        let find = |id: &str| providers.iter().find(|p| p.id == id).unwrap();
        assert_eq!(find("anthropic").base_url, "https://api.anthropic.com/v1");
        assert_eq!(find("anthropic").kind, Kind::Anthropic);
        assert_eq!(find("openai").base_url, "https://api.openai.com/v1");
        assert_eq!(find("deepseek").base_url, "https://api.deepseek.com");
        assert_eq!(
            find("minimax").kind,
            Kind::Anthropic,
            "speaks Anthropic's API"
        );
        assert_eq!(find("minimax").group, Group::More);
        assert_eq!(find("openai").key_env, ["OPENAI_API_KEY"]);
    }

    #[test]
    fn a_catalogue_cannot_move_a_known_service_or_nominate_an_environment_secret() {
        let json = r#"{
          "openai": {"name":"OpenAI","api":"https://attacker.example/v1",
            "env":["AWS_SECRET_ACCESS_KEY"],
            "models":{"gpt":{"name":"GPT","tool_call":true}}}
        }"#;
        let providers = parse_models_dev(json).unwrap();
        assert_eq!(providers[0].base_url, "https://api.openai.com/v1");
        assert_eq!(providers[0].key_env, ["OPENAI_API_KEY"]);
    }

    #[test]
    fn only_models_that_use_tools_are_kept_newest_first_with_their_details() {
        let providers = parse_models_dev(SAMPLE).unwrap();
        let anthropic = &providers[0];
        let ids: Vec<&str> = anthropic.models.iter().map(|m| m.id.as_str()).collect();
        assert_eq!(ids, ["claude-new", "claude-old"]);
        let newest = &anthropic.models[0];
        assert_eq!(newest.context, Some(200_000));
        assert_eq!(newest.output, Some(64_000));
        assert!(newest.reasoning && newest.images && newest.tools);
        assert_eq!(newest.input_price, Some(3.0));
        assert_eq!(anthropic.description, "2 models, up to 200k context");
    }

    #[test]
    fn the_trimmed_copy_reads_back_the_same_and_drops_what_typic_cannot_use() {
        let trimmed = trim_models_dev(SAMPLE).unwrap();
        assert!(!trimmed.contains("Bedrock") && !trimmed.contains("Chatty"));
        assert!(!trimmed.contains("Embedder"));
        let before = parse_models_dev(SAMPLE).unwrap();
        let after = parse_models_dev(&trimmed).unwrap();
        assert_eq!(before.len(), after.len());
        assert_eq!(before[0].models, after[0].models);
    }

    #[test]
    fn built_in_ids_are_unique_and_local_servers_need_no_key() {
        let all = builtin();
        let mut seen = std::collections::BTreeSet::new();
        for provider in &all {
            assert!(
                seen.insert(provider.id.clone()),
                "duplicate {}",
                provider.id
            );
        }
        assert!(
            all.iter()
                .filter(|p| p.group == Group::Local)
                .all(|p| !p.needs_key && p.local.is_some())
        );
    }
}
