//! Reads and writes the settings file.
//!
//! Adding or changing one provider leaves the others alone, so several can be set up and
//! switched between later. API keys are written to private files of their own, and the
//! settings file only names them. Every operation takes the file's path, so tests can use
//! a scratch directory; the functions without a path use the real location.

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

use toml::{Table, Value};
use typic_service::config::{Config, default_config_path};

/// Where the settings file lives.
pub fn path() -> PathBuf {
    default_config_path()
}

/// The configured interface theme, if any.
pub fn ui_theme() -> Option<String> {
    Config::load(None).ok()?.ui.theme
}

pub fn exists() -> bool {
    path().exists()
}

/// A short description of why the settings file cannot be used, if it cannot.
pub fn problem() -> Option<String> {
    let path = path();
    if !path.exists() {
        return None;
    }
    match Config::load(None) {
        Ok(_) => None,
        Err(error) => Some(key_fact(&error.to_string())),
    }
}

/// One provider as it is saved.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Saved {
    pub id: String,
    pub base_url: Option<String>,
    pub model: Option<String>,
    pub has_key: bool,
}

pub fn saved_providers() -> Vec<Saved> {
    saved_providers_at(&path())
}

pub fn saved_providers_at(path: &Path) -> Vec<Saved> {
    let Some(table) = read_table(path) else {
        return Vec::new();
    };
    let Some(providers) = table.get("providers").and_then(Value::as_table) else {
        return Vec::new();
    };
    providers
        .iter()
        .map(|(id, value)| {
            let entry = value.as_table();
            let text = |key: &str| {
                entry
                    .and_then(|t| t.get(key))
                    .and_then(Value::as_str)
                    .map(str::to_owned)
            };
            Saved {
                id: id.clone(),
                base_url: text("base_url"),
                model: text("default_model"),
                has_key: entry.is_some_and(|t| t.contains_key("api_key_file")),
            }
        })
        .collect()
}

/// The key saved for a provider, if any.
pub fn saved_key(id: &str) -> Option<String> {
    saved_key_at(&path(), id)
}

pub fn saved_key_at(path: &Path, id: &str) -> Option<String> {
    if !safe_id(id) {
        return None;
    }
    let key = fs::read_to_string(keys_dir(path).join(format!("{id}.key"))).ok()?;
    let key = key.trim().to_owned();
    (!key.is_empty()).then_some(key)
}

/// What to do with a provider's key when it is saved.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KeyChange {
    /// Keep whatever key is already saved for this provider.
    Keep,
    Replace(String),
    /// Remove the provider's saved key.
    Delete,
}

/// A provider to save, with the model chosen for it.
#[derive(Debug, Clone, PartialEq)]
pub struct Plan {
    pub id: String,
    pub base_url: String,
    pub model: String,
    pub key: KeyChange,
    /// The built-in demo, which needs no address, model or key.
    pub demo: bool,
    /// The model's context window in tokens, as the catalogue or the server reported it.
    /// `None` keeps a saved value for the same model, and drops it for a different one.
    pub context_window: Option<u64>,
    /// The most tokens the model writes in one reply, when it is known.
    pub max_output: Option<u64>,
    /// Price per million input tokens, when the catalogue knows it.
    pub input_price: Option<f64>,
    /// Price per million output tokens, when the catalogue knows it.
    pub output_price: Option<f64>,
    /// Anthropic's own API rather than the OpenAI-compatible one.
    pub anthropic: bool,
}

/// Saves a provider as the default, keeping every other provider.
pub fn apply(plan: &Plan) -> Result<(), String> {
    apply_at(&path(), plan)
}

pub fn apply_at(path: &Path, plan: &Plan) -> Result<(), String> {
    if !plan.demo && !safe_id(&plan.id) {
        return Err(format!(
            "the provider id `{}` is not a safe file name",
            plan.id
        ));
    }
    let dir = path
        .parent()
        .ok_or_else(|| format!("cannot write to {}", path.display()))?
        .to_path_buf();
    fs::create_dir_all(&dir).map_err(|e| format!("cannot create {}: {e}", dir.display()))?;

    let mut table = read_table_for_write(path)?;
    if !table.contains_key("providers") {
        table.insert("providers".to_owned(), Value::Table(Table::new()));
    }
    let providers = table
        .get_mut("providers")
        .and_then(Value::as_table_mut)
        .ok_or_else(|| "the settings file has an unexpected shape".to_owned())?;

    let mut entry = Table::new();
    if plan.demo {
        entry.insert("kind".into(), Value::String("echo".into()));
    } else {
        let kind = if plan.anthropic {
            "anthropic"
        } else {
            "openai_compatible"
        };
        entry.insert("kind".into(), Value::String(kind.into()));
        entry.insert("base_url".into(), Value::String(plan.base_url.clone()));
        entry.insert("default_model".into(), Value::String(plan.model.clone()));
        let previous = providers.get(&plan.id).and_then(Value::as_table);
        let same_endpoint = previous.and_then(|t| t.get("kind")).and_then(Value::as_str)
            == Some(kind)
            && previous
                .and_then(|t| t.get("base_url"))
                .and_then(Value::as_str)
                == Some(plan.base_url.as_str());
        let same_model = previous
            .and_then(|t| t.get("default_model"))
            .and_then(Value::as_str)
            == Some(plan.model.as_str());
        let window = plan.context_window.or_else(|| {
            previous
                .filter(|_| same_model)
                .and_then(|t| t.get("context_window"))
                .and_then(Value::as_integer)
                .and_then(|n| u64::try_from(n).ok())
        });
        if let Some(window) = window {
            entry.insert("context_window".into(), Value::Integer(window as i64));
        }
        // Anthropic's API needs a reply limit on every request; the model's own is the right one.
        if plan.anthropic
            && let Some(output) = plan.max_output
        {
            entry.insert("max_output_tokens".into(), Value::Integer(output as i64));
        }
        let price = |value: Option<f64>, key: &str, entry: &mut Table| {
            let kept = previous
                .filter(|_| same_model)
                .and_then(|t| t.get(key))
                .and_then(Value::as_float)
                .or(value);
            if let Some(price) = kept {
                entry.insert(key.to_owned(), Value::Float(price));
            }
        };
        price(plan.input_price, "input_price", &mut entry);
        price(plan.output_price, "output_price", &mut entry);
        // Keep advanced settings the setup page does not edit: custom headers, timeouts and
        // retry policy, and an environment-variable key source.
        for key in [
            "headers",
            "connect_timeout_secs",
            "request_timeout_secs",
            "max_retries",
            "api_key_env",
        ] {
            // A custom header may carry a credential. It belongs to the endpoint it was
            // configured for, just like the key.
            if matches!(key, "headers" | "api_key_env") && !same_endpoint {
                continue;
            }
            if let Some(value) = previous.and_then(|table| table.get(key)) {
                entry.insert(key.to_owned(), value.clone());
            }
        }
        if plan.key == KeyChange::Delete {
            entry.remove("api_key_env");
        }
        let key_file = match &plan.key {
            KeyChange::Replace(_) => Some(keys_dir(path).join(format!("{}.key", plan.id))),
            KeyChange::Delete => None,
            KeyChange::Keep => previous
                .filter(|_| same_endpoint)
                .and_then(|t| t.get("api_key_file"))
                .and_then(Value::as_str)
                .map(PathBuf::from),
        };
        if let Some(file) = key_file {
            entry.insert(
                "api_key_file".into(),
                Value::String(file.display().to_string()),
            );
        }
    }
    providers.insert(plan.id.clone(), Value::Table(entry));
    table.insert("default_provider".into(), Value::String(plan.id.clone()));

    // Validate and write the settings first. A key is only replaced once the new settings are
    // known to load, so a typo in another setting cannot destroy the old key.
    write_settings(path, &table)?;
    match &plan.key {
        KeyChange::Replace(key) => {
            write_key(path, &plan.id, key)?;
        }
        KeyChange::Delete => {
            let _ = fs::remove_file(keys_dir(path).join(format!("{}.key", plan.id)));
        }
        KeyChange::Keep => {}
    }
    Ok(())
}

/// Writes the settings file, after checking that it still loads. The file it replaces is kept
/// beside it as a `.bak`.
fn write_settings(path: &Path, table: &Table) -> Result<(), String> {
    let text =
        toml::to_string_pretty(table).map_err(|e| format!("could not write the settings: {e}"))?;
    Config::parse(&text).map_err(|e| {
        format!(
            "the new settings would not load: {}",
            key_fact(&e.to_string())
        )
    })?;

    if path.exists() {
        let backup = path.with_extension("toml.bak");
        fs::copy(path, &backup).map_err(|e| format!("cannot back up the settings: {e}"))?;
    }
    let temporary = path.with_extension("toml.tmp");
    let mut options = OpenOptions::new();
    options.write(true).create(true).truncate(true).mode(0o600);
    #[cfg(unix)]
    {
        options.custom_flags(libc::O_NOFOLLOW);
    }
    let mut file = options
        .open(&temporary)
        .map_err(|e| format!("cannot write the settings: {e}"))?;
    file.write_all(text.as_bytes())
        .and_then(|()| file.sync_all())
        .map_err(|e| {
            let _ = fs::remove_file(&temporary);
            format!("cannot write the settings: {e}")
        })?;
    drop(file);
    fs::rename(&temporary, path).map_err(|e| {
        let _ = fs::remove_file(&temporary);
        format!("cannot save the settings: {e}")
    })?;
    Ok(())
}

/// The network mode the settings give: `off` unless they say otherwise.
pub fn network_at(path: &Path) -> String {
    let table = read_table(path).unwrap_or_default();
    let network = table
        .get("sandbox")
        .and_then(Value::as_table)
        .and_then(|sandbox| sandbox.get("network"));
    match network {
        Some(Value::String(name)) => name.clone(),
        Some(Value::Boolean(true)) => "full".to_owned(),
        _ => "off".to_owned(),
    }
}

/// Saves the network mode, keeping every other setting.
pub fn set_network_at(path: &Path, mode: &str) -> Result<(), String> {
    let mut table = read_table_for_write(path)?;
    let sandbox = table
        .entry("sandbox".to_owned())
        .or_insert_with(|| Value::Table(Table::new()))
        .as_table_mut()
        .ok_or_else(|| "the settings file has an unexpected shape".to_owned())?;
    sandbox.insert("network".into(), Value::String(mode.to_owned()));
    write_settings(path, &table)
}

fn keys_dir(path: &Path) -> PathBuf {
    path.parent().unwrap_or_else(|| Path::new(".")).join("keys")
}

fn safe_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
}

/// Writes a key to its own file, readable only by the owner.
fn write_key(settings: &Path, id: &str, key: &str) -> Result<PathBuf, String> {
    if !safe_id(id) {
        return Err(format!("the provider id `{id}` is not a safe file name"));
    }
    let dir = keys_dir(settings);
    fs::create_dir_all(&dir).map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o700))
        .map_err(|e| format!("cannot protect {}: {e}", dir.display()))?;
    let file = dir.join(format!("{id}.key"));
    let temporary = dir.join(format!(".{id}.key.{}.tmp", std::process::id()));
    let _ = fs::remove_file(&temporary);
    let mut options = OpenOptions::new();
    options.write(true).create_new(true).mode(0o600);
    #[cfg(unix)]
    {
        options.custom_flags(libc::O_NOFOLLOW);
    }
    let mut handle = options
        .open(&temporary)
        .map_err(|e| format!("cannot save the key: {e}"))?;
    handle
        .write_all(key.trim().as_bytes())
        .and_then(|()| handle.sync_all())
        .map_err(|e| {
            let _ = fs::remove_file(&temporary);
            format!("cannot save the key: {e}")
        })?;
    fs::rename(&temporary, &file).map_err(|e| {
        let _ = fs::remove_file(&temporary);
        format!("cannot save the key: {e}")
    })?;
    Ok(file)
}

/// Reads the settings before changing them. A missing file is an empty table, but a file that
/// exists and cannot be read or parsed is an error: silently replacing it would discard every
/// other provider and setting the user has.
fn read_table_for_write(path: &Path) -> Result<Table, String> {
    match fs::read_to_string(path) {
        Ok(text) => toml::from_str::<Table>(&text).map_err(|error| {
            format!(
                "the settings file could not be changed because it cannot be parsed: {}",
                key_fact(&error.to_string())
            )
        }),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Table::new()),
        Err(error) => Err(format!("the settings file could not be read: {error}")),
    }
}

/// The settings as a table. A missing file is an empty table; an unreadable one is `None`.
fn read_table(path: &Path) -> Option<Table> {
    match fs::read_to_string(path) {
        Ok(text) => toml::from_str::<Table>(&text).ok(),
        Err(_) => Some(Table::new()),
    }
}

/// The one line of a settings error that says what is wrong, without parser decoration.
pub fn key_fact(detail: &str) -> String {
    let line = detail
        .lines()
        .map(str::trim)
        .find(|line| line.starts_with("unknown field") || line.starts_with("missing field"))
        .or_else(|| {
            detail.lines().map(str::trim).find(|l| {
                !l.is_empty() && !l.contains("TOML parse error") && !l.starts_with(['|', '^'])
            })
        })
        .unwrap_or(detail);
    line.split(", expected ").next().unwrap_or(line).to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn scratch(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("typic-settings-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir.join("config.toml")
    }

    fn openai(key: KeyChange) -> Plan {
        Plan {
            id: "openai".into(),
            base_url: "https://api.openai.com/v1".into(),
            model: "gpt-4o-mini".into(),
            key,
            demo: false,
            context_window: None,
            max_output: None,
            input_price: None,
            output_price: None,
            anthropic: false,
        }
    }

    #[test]
    fn saving_a_provider_keeps_the_others_and_keeps_keys_private() {
        let path = scratch("keep");
        apply_at(&path, &openai(KeyChange::Replace("sk-one".into()))).unwrap();
        let groq = Plan {
            id: "groq".into(),
            base_url: "https://api.groq.com/openai/v1".into(),
            model: "llama".into(),
            key: KeyChange::Replace("gsk-two".into()),
            demo: false,
            context_window: None,
            max_output: None,
            input_price: None,
            output_price: None,
            anthropic: false,
        };
        apply_at(&path, &groq).unwrap();

        let saved = saved_providers_at(&path);
        assert_eq!(saved.len(), 2, "{saved:?}");
        assert!(saved.iter().all(|s| s.has_key));
        assert_eq!(
            read_table(&path).unwrap()["default_provider"].as_str(),
            Some("groq")
        );
        let text = fs::read_to_string(&path).unwrap();
        assert!(
            !text.contains("sk-one") && !text.contains("gsk-two"),
            "keys must stay out of the file"
        );

        let key_file = keys_dir(&path).join("openai.key");
        assert_eq!(saved_key_at(&path, "openai").as_deref(), Some("sk-one"));
        assert_eq!(
            fs::metadata(&key_file).unwrap().permissions().mode() & 0o777,
            0o600
        );

        // The result must load with the same parser the service uses.
        assert!(Config::load(Some(&path)).is_ok());
    }

    #[test]
    fn a_saved_key_can_be_removed() {
        let path = scratch("delete-key");
        apply_at(&path, &openai(KeyChange::Replace("sk-old".into()))).unwrap();
        let mut remove = openai(KeyChange::Delete);
        remove.model = "gpt-4o-mini".into();
        apply_at(&path, &remove).unwrap();

        let saved = saved_providers_at(&path);
        assert!(!saved[0].has_key, "{saved:?}");
        assert!(!keys_dir(&path).join("openai.key").exists());
        assert!(Config::load(Some(&path)).is_ok());
    }

    #[test]
    fn a_malformed_settings_file_is_not_silently_replaced() {
        let path = scratch("malformed");
        let original = "this is not toml [";
        fs::write(&path, original).unwrap();
        let error = apply_at(&path, &openai(KeyChange::Replace("sk-new".into()))).unwrap_err();
        assert!(error.contains("cannot be parsed"), "{error}");
        assert_eq!(fs::read_to_string(&path).unwrap(), original);
    }

    #[test]
    fn keep_retains_the_saved_key_reference() {
        let path = scratch("keep-key");
        apply_at(&path, &openai(KeyChange::Replace("sk-kept".into()))).unwrap();
        apply_at(&path, &openai(KeyChange::Keep)).unwrap();
        assert_eq!(saved_key_at(&path, "openai").as_deref(), Some("sk-kept"));
    }

    #[test]
    fn saving_a_provider_keeps_custom_headers_and_timeouts() {
        let path = scratch("keep-headers");
        fs::write(
            &path,
            r#"
            [providers.custom]
            kind = "openai_compatible"
            base_url = "https://a.example/v1"
            default_model = "m"
            headers = { "x-custom" = "value" }
            request_timeout_secs = 42
            "#,
        )
        .unwrap();
        let mut plan = openai(KeyChange::Replace("sk".into()));
        plan.id = "custom".into();
        plan.base_url = "https://a.example/v1".into();
        plan.model = "m".into();
        apply_at(&path, &plan).unwrap();
        let saved = fs::read_to_string(&path).unwrap();
        assert!(saved.contains("x-custom"), "{saved}");
        assert!(saved.contains("42"), "{saved}");
    }

    #[test]
    fn a_key_is_not_reused_when_the_endpoint_changes() {
        let path = scratch("endpoint-change");
        let mut first = openai(KeyChange::Replace("sk-one".into()));
        first.id = "custom".into();
        first.base_url = "https://a.example/v1".into();
        apply_at(&path, &first).unwrap();
        let mut second = first.clone();
        second.base_url = "https://b.example/v1".into();
        second.key = KeyChange::Keep;
        apply_at(&path, &second).unwrap();
        let saved = saved_providers_at(&path);
        let custom = saved
            .iter()
            .find(|provider| provider.id == "custom")
            .unwrap();
        assert!(
            !custom.has_key,
            "a key for another endpoint must not follow the URL"
        );
    }

    #[test]
    fn demo_needs_no_address_or_key() {
        let path = scratch("demo");
        let demo = Plan {
            id: "demo".into(),
            base_url: String::new(),
            model: String::new(),
            key: KeyChange::Keep,
            demo: true,
            context_window: None,
            max_output: None,
            input_price: None,
            output_price: None,
            anthropic: false,
        };
        apply_at(&path, &demo).unwrap();
        assert!(Config::load(Some(&path)).is_ok());
        assert_eq!(
            read_table(&path).unwrap()["default_provider"].as_str(),
            Some("demo")
        );
    }

    #[test]
    fn key_facts_drop_the_parser_decoration() {
        let detail = "TOML parse error at line 1, column 1\n  |\n1 | bogus = 1\n  | ^^^\nunknown field `bogus`, expected one of `a`, `b`";
        assert_eq!(key_fact(detail), "unknown field `bogus`");
    }

    #[test]
    fn the_network_mode_is_saved_and_read_back_without_touching_anything_else() {
        let path = scratch("network");
        let _ = fs::remove_file(&path);
        assert_eq!(network_at(&path), "off", "off until chosen");
        set_network_at(&path, "trusted").unwrap();
        assert_eq!(network_at(&path), "trusted");
        set_network_at(&path, "full").unwrap();
        assert_eq!(network_at(&path), "full");
        let saved = fs::read_to_string(&path).unwrap();
        assert!(saved.contains("[sandbox]"), "{saved}");
        Config::parse(&saved).expect("the saved settings still load");
    }

    #[test]
    fn a_settings_file_written_before_modes_still_reads_as_it_meant() {
        let path = scratch("network-old");
        fs::write(&path, "[sandbox]\nnetwork = true\n").unwrap();
        assert_eq!(network_at(&path), "full", "true meant the network was on");
        fs::write(&path, "[sandbox]\nnetwork = false\n").unwrap();
        assert_eq!(network_at(&path), "off");
    }

    #[test]
    fn saving_a_provider_keeps_the_sandbox_settings() {
        let path = scratch("keep-sandbox");
        fs::write(
            &path,
            "[sandbox]\nnetwork = \"trusted\"\nallowed_hosts = [\"example.org\"]\n",
        )
        .unwrap();
        apply_at(&path, &openai(KeyChange::Replace("test-key".into()))).unwrap();
        let saved = fs::read_to_string(&path).unwrap();
        assert!(
            saved.contains("allowed_hosts"),
            "the sandbox list was lost:\n{saved}"
        );
        assert!(
            saved.contains("trusted"),
            "the network mode was lost:\n{saved}"
        );
    }
}
