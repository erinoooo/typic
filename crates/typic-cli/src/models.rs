//! Asks a service which models it offers and everything it will say about them, which is also
//! how a key gets checked. Nothing here asks the user: what a service does not report stays
//! unknown.

use std::time::Duration;

use serde_json::Value;

use crate::catalog::{Kind, Local, Model, Provider};

fn agent() -> ureq::Agent {
    ureq::Agent::config_builder()
        .timeout_connect(Some(Duration::from_secs(8)))
        .timeout_global(Some(Duration::from_secs(15)))
        .http_status_as_error(false)
        .build()
        .into()
}

/// The models to offer for `provider`, with what is known about each.
///
/// For a catalogue service, the live list checks the key and narrows the catalogue to what this
/// account can use; the catalogue supplies the details. A service that does not list its models
/// still gets the catalogue. A rejected key is an error with its HTTP status, so the setup page
/// can ask for the key again. Services on this computer, and custom addresses, are asked
/// directly, including their own APIs for the context size.
pub fn for_provider(provider: &Provider, key: Option<&str>) -> Result<Vec<Model>, String> {
    let anthropic = provider.kind == Kind::Anthropic;
    let live = list(&provider.base_url, key, anthropic);
    if !provider.models.is_empty() {
        return match live {
            Ok(listed) => {
                let offered: Vec<Model> = provider
                    .models
                    .iter()
                    .filter(|m| listed.iter().any(|l| l.id == m.id))
                    .cloned()
                    .collect();
                // When the names do not line up at all, the catalogue is the better list.
                Ok(if offered.is_empty() {
                    provider.models.clone()
                } else {
                    offered
                })
            }
            Err(e) if rejected(&e) => Err(e),
            Err(_) => Ok(provider.models.clone()),
        };
    }
    let mut models = live?;
    if let Some(kind) = provider.local {
        describe_local(kind, &provider.base_url, &mut models);
    } else {
        // A custom address may be any of the local servers; asking costs little.
        for kind in [Local::Ollama, Local::LlamaCpp, Local::LmStudio] {
            if models.iter().all(|m| m.context.is_some()) {
                break;
            }
            describe_local(kind, &provider.base_url, &mut models);
        }
    }
    Ok(models)
}

/// Whether an error means the key was refused, as opposed to the service being unreachable.
pub fn rejected(error: &str) -> bool {
    error.contains("HTTP 401") || error.contains("HTTP 403")
}

/// Lists the models at `base_url`, with any context and output sizes the list carries.
pub fn list(base_url: &str, key: Option<&str>, anthropic: bool) -> Result<Vec<Model>, String> {
    if key.is_some() && !crate::catalog::safe_endpoint(base_url) {
        return Err(
            "a key is only sent to an HTTPS address, or to a service on this computer".to_owned(),
        );
    }
    let url = format!("{}/models", base_url.trim_end_matches('/'));
    let mut request = agent()
        .get(&url)
        .header("Accept", "application/json")
        .header("User-Agent", concat!("typic/", env!("CARGO_PKG_VERSION")));
    if anthropic {
        // The version the provider crate speaks (typic_providers::anthropic::API_VERSION).
        request = request.header("anthropic-version", "2023-06-01");
        if let Some(key) = key {
            request = request.header("x-api-key", key);
        }
    } else if let Some(key) = key {
        request = request.header("Authorization", format!("Bearer {key}"));
    }
    let mut response = request
        .call()
        .map_err(|_| format!("could not reach {base_url}"))?;
    let status = response.status().as_u16();
    if status == 401 || status == 403 {
        return Err(format!("HTTP {status}: the key was not accepted"));
    }
    if !(200..300).contains(&status) {
        return Err(format!(
            "HTTP {status}: the service did not list its models"
        ));
    }
    let body = response
        .body_mut()
        .with_config()
        .limit(32 * 1024 * 1024)
        .read_to_string()
        .map_err(|_| "the model list could not be read".to_owned())?;
    parse(&body)
}

/// The first of `keys` that holds a positive number, in `value` or its `top_provider`.
fn number(value: &Value, keys: &[&str]) -> Option<u64> {
    keys.iter()
        .find_map(|key| {
            value
                .get(*key)
                .or_else(|| value.get("top_provider").and_then(|t| t.get(*key)))
                .and_then(Value::as_u64)
        })
        .filter(|n| *n > 0)
}

const CONTEXT_KEYS: &[&str] = &[
    "context_length",
    "context_window",
    "max_context_length",
    "max_model_len",
    "context_size",
    "input_token_limit",
];
const OUTPUT_KEYS: &[&str] = &[
    "max_completion_tokens",
    "max_output_tokens",
    "output_token_limit",
];

/// Reads a model list in the OpenAI style (`{"data":[{"id":...}]}`), or the `{"models":[...]}`
/// style some services use, keeping any sizes it gives.
pub fn parse(body: &str) -> Result<Vec<Model>, String> {
    let value: Value =
        serde_json::from_str(body).map_err(|_| "the model list was not understood".to_owned())?;
    let entries = value
        .get("data")
        .or_else(|| value.get("models"))
        .and_then(Value::as_array)
        .ok_or_else(|| "the model list was not understood".to_owned())?;
    let mut models: Vec<Model> = entries
        .iter()
        .filter_map(|entry| {
            let id = entry
                .get("id")
                .or_else(|| entry.get("name"))
                .and_then(Value::as_str)?
                .trim_start_matches("models/")
                .to_owned();
            if id.is_empty() {
                return None;
            }
            let name = entry
                .get("display_name")
                .or_else(|| entry.get("displayName"))
                .and_then(Value::as_str)
                .filter(|n| !n.is_empty())
                .unwrap_or(&id)
                .to_owned();
            Some(Model {
                context: number(entry, CONTEXT_KEYS),
                output: number(entry, OUTPUT_KEYS),
                name,
                id,
                ..Model::default()
            })
        })
        .collect();
    models.sort_by(|a, b| a.id.cmp(&b.id));
    models.dedup_by(|a, b| a.id == b.id);
    if models.is_empty() {
        return Err("the service listed no models".to_owned());
    }
    Ok(models)
}

/// The server's own address, without the `/v1` its OpenAI-compatible API sits under.
fn root(base_url: &str) -> &str {
    let trimmed = base_url.trim_end_matches('/');
    trimmed.strip_suffix("/v1").unwrap_or(trimmed)
}

/// Fills in what a server on this computer says about its models through its own API. Any
/// request that fails leaves the models as they were.
pub fn describe_local(kind: Local, base_url: &str, models: &mut Vec<Model>) {
    let root = root(base_url);
    match kind {
        Local::Ollama => {
            // One question per model; a local server answers in milliseconds.
            models.retain_mut(|model| {
                let Some(info) = ollama_show(root, &model.id) else {
                    return true;
                };
                apply_ollama(model, &info)
            });
        }
        Local::LmStudio => {
            if let Some(body) = get(&format!("{root}/api/v0/models")) {
                apply_lmstudio(models, &body);
            }
        }
        Local::LlamaCpp => {
            if let Some(body) = get(&format!("{root}/props")) {
                apply_llamacpp(models, &body);
            }
        }
        // vLLM puts max_model_len in its model list, which `parse` already reads.
        Local::Vllm => {}
    }
}

/// The largest description a local server may send about its models.
const MAX_LOCAL_BODY: u64 = 4 * 1024 * 1024;

fn get(url: &str) -> Option<Value> {
    let mut response = agent().get(url).call().ok()?;
    if !response.status().is_success() {
        return None;
    }
    let text = response
        .body_mut()
        .with_config()
        .limit(MAX_LOCAL_BODY)
        .read_to_string()
        .ok()?;
    serde_json::from_str(&text).ok()
}

fn ollama_show(root: &str, model: &str) -> Option<Value> {
    let mut response = agent()
        .post(&format!("{root}/api/show"))
        .header("Content-Type", "application/json")
        .send(serde_json::json!({ "model": model }).to_string())
        .ok()?;
    if !response.status().is_success() {
        return None;
    }
    let text = response
        .body_mut()
        .with_config()
        .limit(MAX_LOCAL_BODY)
        .read_to_string()
        .ok()?;
    serde_json::from_str(&text).ok()
}

/// Applies Ollama's description of one model. Returns false for a model that cannot chat,
/// such as an embedding model, so it is left off the list.
fn apply_ollama(model: &mut Model, info: &Value) -> bool {
    if let Some(context) = info
        .get("model_info")
        .and_then(Value::as_object)
        .and_then(|m| {
            m.iter()
                .find(|(key, _)| key.ends_with(".context_length"))
                .and_then(|(_, v)| v.as_u64())
        })
    {
        model.context = Some(context);
    }
    let Some(abilities) = info.get("capabilities").and_then(Value::as_array) else {
        return true;
    };
    let has = |name: &str| abilities.iter().any(|a| a.as_str() == Some(name));
    model.tools = has("tools");
    model.reasoning = has("thinking");
    model.images = has("vision");
    has("completion")
}

fn apply_lmstudio(models: &mut Vec<Model>, body: &Value) {
    let Some(entries) = body.get("data").and_then(Value::as_array) else {
        return;
    };
    models.retain_mut(|model| {
        let Some(entry) = entries
            .iter()
            .find(|e| e.get("id").and_then(Value::as_str) == Some(model.id.as_str()))
        else {
            return true;
        };
        if let Some(context) = number(entry, &["max_context_length", "loaded_context_length"]) {
            model.context = Some(context);
        }
        let abilities = entry.get("capabilities").and_then(Value::as_array);
        model.tools = abilities.is_some_and(|a| a.iter().any(|c| c.as_str() == Some("tool_use")));
        let kind = entry.get("type").and_then(Value::as_str).unwrap_or("llm");
        model.images = kind == "vlm";
        kind != "embeddings"
    });
}

fn apply_llamacpp(models: &mut [Model], body: &Value) {
    let context = body
        .get("default_generation_settings")
        .and_then(|s| s.get("n_ctx"))
        .or_else(|| body.get("n_ctx"))
        .and_then(Value::as_u64)
        .filter(|n| *n > 0);
    // llama-server runs one model, so its context is every listed model's.
    for model in models {
        if model.context.is_none() {
            model.context = context;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_openai_style_lists_with_any_sizes_they_carry() {
        let models = parse(
            r#"{"object":"list","data":[
                {"id":"b","context_length":32768,"top_provider":{"max_completion_tokens":8192}},
                {"id":"a","max_model_len":4096},{"id":"a"}]}"#,
        )
        .unwrap();
        let ids: Vec<&str> = models.iter().map(|m| m.id.as_str()).collect();
        assert_eq!(ids, ["a", "b"]);
        assert_eq!(models[0].context, Some(4096));
        assert_eq!(models[1].context, Some(32768));
        assert_eq!(models[1].output, Some(8192));
    }

    #[test]
    fn reads_gemini_style_names() {
        let models = parse(r#"{"models":[{"name":"models/gemini-pro","displayName":"Gemini Pro","inputTokenLimit":1}]}"#).unwrap();
        assert_eq!(models[0].id, "gemini-pro");
        assert_eq!(models[0].name, "Gemini Pro");
    }

    #[test]
    fn rejects_empty_and_unknown_shapes() {
        assert!(parse(r#"{"data":[]}"#).is_err());
        assert!(parse("<html>").is_err());
    }

    #[test]
    fn ollama_says_the_context_and_abilities_and_embedders_drop_out() {
        let mut chat = Model::named("qwen3:8b");
        let info = serde_json::json!({
            "model_info": {"qwen3.context_length": 40960, "general.architecture": "qwen3"},
            "capabilities": ["completion", "tools", "thinking"]
        });
        assert!(apply_ollama(&mut chat, &info));
        assert_eq!(chat.context, Some(40960));
        assert!(chat.tools && chat.reasoning && !chat.images);
        let mut embedder = Model::named("nomic-embed-text");
        let info = serde_json::json!({"model_info": {}, "capabilities": ["embedding"]});
        assert!(!apply_ollama(&mut embedder, &info));
    }

    #[test]
    fn lm_studio_and_llama_cpp_report_their_context() {
        let mut models = vec![Model::named("qwen"), Model::named("nomic-embed")];
        apply_lmstudio(
            &mut models,
            &serde_json::json!({"data": [
                {"id": "qwen", "type": "llm", "max_context_length": 32768, "capabilities": ["tool_use"]},
                {"id": "nomic-embed", "type": "embeddings", "max_context_length": 2048}
            ]}),
        );
        assert_eq!(models.len(), 1);
        assert_eq!(models[0].context, Some(32768));
        assert!(models[0].tools);

        let mut served = vec![Model::named("model.gguf")];
        apply_llamacpp(
            &mut served,
            &serde_json::json!({"default_generation_settings": {"n_ctx": 8192}}),
        );
        assert_eq!(served[0].context, Some(8192));
    }

    /// Serves one canned answer per request, in order.
    fn serve(replies: Vec<(u16, String)>) -> (String, std::thread::JoinHandle<()>) {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let handle = std::thread::spawn(move || {
            for (status, body) in replies {
                let (mut stream, _) = listener.accept().unwrap();
                let mut buffer = [0u8; 4096];
                let _ = stream.read(&mut buffer);
                let reply = format!(
                    "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                stream.write_all(reply.as_bytes()).unwrap();
            }
        });
        (format!("http://{address}/v1"), handle)
    }

    fn online(base_url: String) -> Provider {
        Provider {
            id: "example".into(),
            name: "Example".into(),
            description: String::new(),
            base_url,
            key_env: vec!["EXAMPLE_API_KEY".into()],
            needs_key: true,
            group: crate::catalog::Group::Popular,
            kind: Kind::OpenAiCompatible,
            models: vec![
                Model {
                    context: Some(200_000),
                    ..Model::named("big")
                },
                Model::named("retired"),
            ],
            local: None,
        }
    }

    #[test]
    fn a_rejected_key_is_reported_with_its_status() {
        let (url, server) = serve(vec![(401, "{}".into())]);
        let error = for_provider(&online(url), Some("bad")).unwrap_err();
        server.join().unwrap();
        assert!(rejected(&error), "{error}");
    }

    #[test]
    fn the_live_list_narrows_the_catalogue_which_keeps_its_details() {
        let (url, server) = serve(vec![(
            200,
            r#"{"data":[{"id":"big"},{"id":"unknown-extra"}]}"#.into(),
        )]);
        let models = for_provider(&online(url), Some("good")).unwrap();
        server.join().unwrap();
        assert_eq!(models.len(), 1);
        assert_eq!(models[0].id, "big");
        assert_eq!(models[0].context, Some(200_000));
    }

    #[test]
    fn a_service_that_does_not_list_its_models_still_gets_the_catalogue() {
        let (url, server) = serve(vec![(404, "{}".into())]);
        let models = for_provider(&online(url), Some("good")).unwrap();
        server.join().unwrap();
        assert_eq!(models.len(), 2);
    }
}
