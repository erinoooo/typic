//! The provider page: choose a service, and only then, if nothing else will do, a key; then a
//! model. Everything else is found out rather than asked: the list of online services and their
//! models comes from models.dev, keys from the saved settings or the environment, and a model's
//! context and output sizes from the catalogue or from the server itself.
//!
//! This module only decides what happens next. It returns [`Effect`]s, such as fetching the
//! model list or saving the choice, and the app carries them out. That keeps every step of the
//! flow testable without a terminal.

use std::collections::HashMap;
use std::time::Duration;

use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use super::app::Effect;
use super::input::{TextInput, edit};
use super::picker::Picker;
use crate::catalog::{self, Group, Kind, Model, Provider};
use crate::settings::{KeyChange, Plan, Saved};

/// What the setup page can see of the machine: saved settings and keys, keys in the
/// environment, and the cached catalogue of online services.
#[derive(Debug, Clone, Default)]
pub struct Known {
    pub saved: Vec<Saved>,
    pub saved_keys: HashMap<String, String>,
    pub env: HashMap<String, String>,
    /// The online services from the cache, and how old that copy is.
    pub online: Option<(Vec<Provider>, Duration)>,
}

impl Known {
    /// Reads everything from disk and the environment.
    pub fn load() -> Self {
        let saved = crate::settings::saved_providers();
        let saved_keys = saved
            .iter()
            .filter(|s| s.has_key)
            .filter_map(|s| crate::settings::saved_key(&s.id).map(|k| (s.id.clone(), k)))
            .collect();
        // Only variables that look like credentials are kept; the catalogue names hundreds. A
        // non-Unicode environment entry is ignored rather than panicking after the terminal
        // has already been put into raw mode.
        let env = std::env::vars_os()
            .filter_map(|(name, value)| Some((name.into_string().ok()?, value.into_string().ok()?)))
            .filter(|(name, value)| {
                (name.contains("KEY") || name.contains("TOKEN")) && !value.trim().is_empty()
            })
            .collect();
        Self {
            saved,
            saved_keys,
            env,
            online: catalog::cached(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stage {
    Choose,
    Address,
    Key,
    Models,
    Saving,
}

/// Where the list of online services stands.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Catalog {
    Loading,
    Ready,
    /// It could not be downloaded and there is no saved copy. Holds the reason.
    Offline(String),
}

pub struct Setup {
    pub stage: Stage,
    /// True when opened from a chat with `/model`; Esc then returns to the chat.
    pub switching: bool,
    pub notice: Option<String>,
    /// Every provider on the page, in display order, each in its group.
    pub providers: Vec<Provider>,
    pub picker: Picker<usize>,
    pub catalog: Catalog,
    pub saved: Vec<Saved>,
    pub chosen: Option<Provider>,
    pub address: TextInput,
    pub key: TextInput,
    pub key_hint: String,
    pub key_optional: bool,
    /// Where the key in use came from, such as `OPENAI_API_KEY`, when it was not typed.
    pub key_source: Option<String>,
    pub base_url: String,
    pub key_change: KeyChange,
    pub models: Picker<Option<Model>>,
    pub loading: bool,
    pub typing_model: bool,
    pub typed_model: TextInput,
    pub tick: u64,
    stale: bool,
    known: Known,
}

impl Setup {
    pub fn new(known: Known, switching: bool, notice: Option<String>) -> Self {
        let (online, stale, catalog) = match &known.online {
            Some((providers, age)) => {
                (providers.clone(), *age > catalog::FRESH_FOR, Catalog::Ready)
            }
            None => (Vec::new(), true, Catalog::Loading),
        };
        let mut setup = Self {
            stage: Stage::Choose,
            switching,
            notice,
            providers: Vec::new(),
            picker: Picker::new(Vec::new()),
            catalog,
            saved: known.saved.clone(),
            chosen: None,
            address: TextInput::default(),
            key: TextInput::default(),
            key_hint: String::new(),
            key_optional: false,
            key_source: None,
            base_url: String::new(),
            key_change: KeyChange::Keep,
            models: Picker::new(Vec::new()),
            loading: false,
            typing_model: false,
            typed_model: TextInput::default(),
            tick: 0,
            stale,
            known,
        };
        setup.show_providers(online);
        setup
    }

    /// What to do as soon as the page opens: download the catalogue when the copy on disk is
    /// missing or more than a day old.
    pub fn start(&self) -> Vec<Effect> {
        if self.stale {
            vec![Effect::FetchCatalog]
        } else {
            Vec::new()
        }
    }

    /// Lays out the page: services with a key on this computer first, then the popular ones,
    /// this computer's servers, a custom address, every other online service, and the demo.
    fn show_providers(&mut self, online: Vec<Provider>) {
        let keep = self
            .picker
            .selected()
            .map(|(_, index)| self.providers[*index].id.clone());
        let mut all: Vec<Provider> = online
            .into_iter()
            .map(|mut provider| {
                if self.found_key(&provider).is_some() {
                    provider.group = Group::Ready;
                }
                provider
            })
            .collect();
        all.extend(catalog::builtin());
        let order = [
            Group::Ready,
            Group::Popular,
            Group::Local,
            Group::Custom,
            Group::More,
            Group::Demo,
        ];
        all.sort_by_key(|p| order.iter().position(|g| *g == p.group));
        // Search by name and identifier only, so that a word in a description cannot send
        // someone to the wrong service.
        let items = all
            .iter()
            .enumerate()
            .map(|(index, p)| (format!("{} {}", p.name, p.id), index))
            .collect();
        self.providers = all;
        self.picker.set_items(items);
        if let Some(id) = keep {
            for _ in 0..self.picker.len() {
                if self
                    .picker
                    .selected()
                    .is_some_and(|(_, i)| self.providers[*i].id == id)
                {
                    break;
                }
                self.picker.move_by(1);
            }
        }
    }

    /// The catalogue download finished.
    pub fn on_catalog(&mut self, result: Result<Vec<Provider>, String>) {
        match result {
            Ok(online) => {
                self.catalog = Catalog::Ready;
                self.show_providers(online);
            }
            // A saved copy, even an old one, is better than nothing; keep showing it.
            Err(_) if self.catalog == Catalog::Ready => {}
            Err(reason) => self.catalog = Catalog::Offline(reason),
        }
    }

    pub fn is_saved(&self, id: &str) -> bool {
        self.saved.iter().any(|s| s.id == id)
    }

    /// A key this computer already has for `provider`: the saved one, then the environment.
    /// Returns the key and where it came from.
    pub fn found_key(&self, provider: &Provider) -> Option<(String, String)> {
        if !provider.needs_key {
            return None;
        }
        let same_endpoint = self
            .saved
            .iter()
            .find(|saved| saved.id == provider.id)
            .and_then(|saved| saved.base_url.as_deref())
            .is_some_and(|base_url| base_url == provider.base_url);
        if same_endpoint {
            if let Some(saved) = self.known.saved_keys.get(&provider.id) {
                return Some((saved.clone(), "your saved key".to_owned()));
            }
        }
        provider.key_env.iter().find_map(|name| {
            self.known
                .env
                .get(name)
                .map(|value| (value.clone(), name.clone()))
        })
    }

    pub fn on_key(&mut self, key: KeyEvent) -> Vec<Effect> {
        match self.stage {
            Stage::Choose => self.on_choose(key),
            Stage::Address => self.on_address(key),
            Stage::Key => self.on_key_stage(key),
            Stage::Models => self.on_models_stage(key),
            Stage::Saving => Vec::new(),
        }
    }

    pub fn on_paste(&mut self, text: &str) {
        // These are single-line fields; a newline from a copied key or address would become
        // part of the value and produce a malformed header or URL.
        let single: String = text
            .trim()
            .chars()
            .filter(|c| !matches!(c, '\n' | '\r'))
            .collect();
        match self.stage {
            Stage::Address => self.address.insert_str(&single),
            Stage::Key => self.key.insert_str(&single),
            Stage::Models if self.typing_model => self.typed_model.insert_str(&single),
            Stage::Models => {
                for c in single.chars() {
                    self.models.type_char(c);
                }
            }
            _ => {}
        }
    }

    /// The model list arrived, or failed. Kept for tests that do not care which provider
    /// asked; the app uses the tagged form below.
    #[cfg(test)]
    pub fn on_models(&mut self, result: Result<Vec<Model>, String>) -> Vec<Effect> {
        self.on_models_for("", result)
    }

    /// A model list tagged with the provider it was requested for. A slow reply for the
    /// previously selected provider must not populate the picker for the new one.
    pub fn on_models_for(
        &mut self,
        provider: &str,
        result: Result<Vec<Model>, String>,
    ) -> Vec<Effect> {
        if !provider.is_empty()
            && self
                .chosen
                .as_ref()
                .is_none_or(|chosen| chosen.id != provider)
        {
            return Vec::new();
        }
        if self.stage != Stage::Models {
            return Vec::new();
        }
        self.loading = false;
        let name = self
            .chosen
            .as_ref()
            .map_or("The service", |p| p.name.as_str());
        match result {
            Ok(list) => {
                let saved_model = self
                    .chosen
                    .as_ref()
                    .and_then(|p| self.saved.iter().find(|s| s.id == p.id))
                    .and_then(|s| s.model.clone());
                let mut items: Vec<(String, Option<Model>)> = list
                    .into_iter()
                    .map(|m| (format!("{} {}", m.name, m.id), Some(m)))
                    .collect();
                items.push(("Type a model name…".to_owned(), None));
                self.models = Picker::new(items);
                // The model chosen last time is where the cursor starts.
                if let Some(saved) = saved_model {
                    for _ in 0..self.models.len() {
                        if self
                            .models
                            .selected()
                            .is_some_and(|(_, m)| m.as_ref().is_some_and(|m| m.id == saved))
                        {
                            break;
                        }
                        self.models.move_by(1);
                    }
                }
                self.typing_model = false;
                self.notice = None;
                Vec::new()
            }
            Err(message)
                if crate::models::rejected(&message) && self.key_change == KeyChange::Delete =>
            {
                // The key is being removed; the catalogue can still supply the model list,
                // and an unlisted name can be typed.
                self.models = Picker::new(vec![("Type a model name…".to_owned(), None)]);
                self.typing_model = true;
                self.notice = Some(
                    "The key was removed. Type a model name to finish; chats will need a new key."
                        .to_owned(),
                );
                Vec::new()
            }
            Err(message) if crate::models::rejected(&message) => {
                let source = self.key_source.take();
                self.stage = Stage::Key;
                if source.is_some() {
                    // The key was found, not typed; there is nothing of the user's to keep.
                    self.key.clear();
                }
                self.key_change = KeyChange::Keep;
                self.notice = Some(match source {
                    Some(from) => format!(
                        "{name} did not accept {from}. Paste a key that works, and it is saved for next time."
                    ),
                    None => "That key was not accepted. Check it and try again.".to_owned(),
                });
                Vec::new()
            }
            Err(message) => {
                self.models = Picker::new(vec![("Type a model name…".to_owned(), None)]);
                self.typing_model = true;
                let local = self.chosen.as_ref().is_some_and(|p| p.local.is_some());
                self.notice = Some(if local {
                    format!(
                        "{name} is not answering at {}. Start it and press ctrl+r, or type the model name.",
                        self.base_url
                    )
                } else {
                    format!(
                        "The model list is not available ({message}). Type the model name instead."
                    )
                });
                Vec::new()
            }
        }
    }

    /// Saving failed; the user stays on the page with the reason shown.
    pub fn save_failed(&mut self, message: String) {
        self.stage = Stage::Models;
        self.notice = Some(message);
    }

    pub fn tick(&mut self) {
        self.tick = self.tick.wrapping_add(1);
    }

    /// Whether something here is animating and should be redrawn on a timer.
    pub fn animating(&self) -> bool {
        self.loading || self.stage == Stage::Saving || self.catalog == Catalog::Loading
    }

    fn on_choose(&mut self, key: KeyEvent) -> Vec<Effect> {
        let control = key.modifiers.contains(KeyModifiers::CONTROL);
        match key.code {
            KeyCode::Up => self.picker.move_by(-1),
            KeyCode::Down => self.picker.move_by(1),
            KeyCode::PageUp => self.picker.move_by(-8),
            KeyCode::PageDown => self.picker.move_by(8),
            KeyCode::Enter => {
                if let Some((_, index)) = self.picker.selected() {
                    let provider = self.providers[*index].clone();
                    return self.choose(provider);
                }
            }
            KeyCode::Char('r') if control => {
                self.catalog = Catalog::Loading;
                return vec![Effect::FetchCatalog];
            }
            KeyCode::Esc => {
                return vec![if self.switching {
                    Effect::LeaveSetup
                } else {
                    Effect::Quit
                }];
            }
            KeyCode::Backspace => {
                self.picker.backspace();
                self.notice = None;
            }
            KeyCode::Char(c) if !control => {
                self.picker.type_char(c);
                self.notice = None;
            }
            _ => {}
        }
        Vec::new()
    }

    fn choose(&mut self, provider: Provider) -> Vec<Effect> {
        self.notice = None;
        self.key_source = None;
        self.key.clear();
        self.key_change = KeyChange::Keep;
        let kind = provider.kind;
        let group = provider.group;
        let needs_key = provider.needs_key;
        let found = self.found_key(&provider);
        self.base_url = provider.base_url.clone();
        let name = provider.name.clone();
        self.chosen = Some(provider);
        if kind == Kind::Demo {
            let plan = Plan {
                id: "demo".to_owned(),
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
            self.stage = Stage::Saving;
            return vec![Effect::SavePlan(plan)];
        }
        if group == Group::Custom {
            self.stage = Stage::Address;
            return Vec::new();
        }
        if !needs_key {
            return self.start_fetch(None);
        }
        // A key this computer already has is still shown on the key page, so it can be kept,
        // replaced, or removed. Pressing Enter keeps it, so this is only one extra step.
        if let Some((key, from)) = found {
            self.key_change = if from == "your saved key" {
                KeyChange::Keep
            } else {
                KeyChange::Replace(key)
            };
            self.key_source = Some(from.clone());
            self.key_optional = true;
            self.key_hint = format!(
                "{from} is in use. Press Enter to keep it, paste a new key, or type /delete to remove it."
            );
            self.stage = Stage::Key;
            return Vec::new();
        }
        self.key_optional = false;
        self.key_hint = format!("Paste your {name} API key. It is saved for next time.");
        self.stage = Stage::Key;
        Vec::new()
    }

    fn on_address(&mut self, key: KeyEvent) -> Vec<Effect> {
        match key.code {
            KeyCode::Enter => {
                let address = self.address.text().trim().trim_end_matches('/').to_owned();
                if !(address.starts_with("https://") || address.starts_with("http://"))
                    || address.len() < 10
                {
                    self.notice = Some("The address should start with https:// (or http:// for a service on your own network).".to_owned());
                    return Vec::new();
                }
                self.base_url = address.clone();
                if let Some(chosen) = &mut self.chosen {
                    chosen.base_url = address.clone();
                }
                self.key.clear();
                self.key_optional = true;
                let same_endpoint = self
                    .chosen
                    .as_ref()
                    .and_then(|provider| self.saved.iter().find(|saved| saved.id == provider.id))
                    .and_then(|saved| saved.base_url.as_deref())
                    .is_some_and(|saved_url| saved_url == address);
                // A key belongs to the endpoint it was entered for. Changing the custom
                // address must not send the old key to the new host.
                self.key_change = if same_endpoint {
                    KeyChange::Keep
                } else {
                    KeyChange::Delete
                };
                self.key_hint =
                    "Paste the key if this service needs one, or just press Enter.".to_owned();
                self.notice = None;
                self.stage = Stage::Key;
                Vec::new()
            }
            KeyCode::Esc => {
                self.stage = Stage::Choose;
                self.notice = None;
                Vec::new()
            }
            _ => {
                edit(&mut self.address, key);
                Vec::new()
            }
        }
    }

    fn on_key_stage(&mut self, key: KeyEvent) -> Vec<Effect> {
        match key.code {
            KeyCode::Enter => {
                let typed = self.key.text().trim().to_owned();
                if typed == "/delete" {
                    self.key_change = KeyChange::Delete;
                    self.key_source = None;
                    self.notice =
                        Some("The saved key will be removed when you choose a model.".to_owned());
                    return self.start_fetch(None);
                }
                if typed.is_empty() {
                    if !self.key_optional
                        && matches!(self.key_change, KeyChange::Keep | KeyChange::Delete)
                    {
                        self.notice = Some("Paste your key first.".to_owned());
                        return Vec::new();
                    }
                    // Keep the saved or environment key selected by `choose`.
                    self.notice = None;
                    return self.start_fetch(self.current_key());
                }
                self.key_change = KeyChange::Replace(typed.clone());
                self.key_source = None;
                self.notice = None;
                self.start_fetch(Some(typed))
            }
            KeyCode::Esc => {
                self.notice = None;
                self.stage = if self
                    .chosen
                    .as_ref()
                    .is_some_and(|p| p.group == Group::Custom)
                {
                    Stage::Address
                } else {
                    Stage::Choose
                };
                Vec::new()
            }
            _ => {
                edit(&mut self.key, key);
                Vec::new()
            }
        }
    }

    fn start_fetch(&mut self, key: Option<String>) -> Vec<Effect> {
        let Some(provider) = self.chosen.clone() else {
            return Vec::new();
        };
        self.stage = Stage::Models;
        self.loading = true;
        self.typing_model = false;
        self.notice = None;
        self.models = Picker::new(Vec::new());
        vec![Effect::FetchModels { provider, key }]
    }

    /// The key to ask with again, as it was last used.
    fn current_key(&self) -> Option<String> {
        match &self.key_change {
            KeyChange::Replace(key) => Some(key.clone()),
            KeyChange::Delete => None,
            KeyChange::Keep => self
                .chosen
                .as_ref()
                .and_then(|p| self.found_key(p))
                .map(|(key, _)| key)
                .or_else(|| {
                    let typed = self.key.text().trim().to_owned();
                    (!typed.is_empty()).then_some(typed)
                }),
        }
    }

    fn on_models_stage(&mut self, key: KeyEvent) -> Vec<Effect> {
        let control = key.modifiers.contains(KeyModifiers::CONTROL);
        if self.loading {
            if key.code == KeyCode::Esc {
                self.loading = false;
                self.stage = Stage::Choose;
            }
            return Vec::new();
        }
        if control && key.code == KeyCode::Char('r') {
            let key = self.current_key();
            return self.start_fetch(key);
        }

        if self.typing_model {
            match key.code {
                KeyCode::Enter => {
                    let model = self.typed_model.text().trim().to_owned();
                    if model.is_empty() {
                        self.notice = Some(
                            "Type a model name, or press Esc to go back to the list.".to_owned(),
                        );
                        return Vec::new();
                    }
                    return self.save(Model::named(&model));
                }
                KeyCode::Esc => {
                    if self.models.len() > 1 {
                        self.typing_model = false;
                    } else {
                        self.stage = Stage::Choose;
                    }
                    self.notice = None;
                }
                _ => {
                    edit(&mut self.typed_model, key);
                }
            }
            return Vec::new();
        }

        match key.code {
            KeyCode::Up => self.models.move_by(-1),
            KeyCode::Down => self.models.move_by(1),
            KeyCode::PageUp => self.models.move_by(-8),
            KeyCode::PageDown => self.models.move_by(8),
            KeyCode::Enter => match self.models.selected().map(|(_, m)| m.clone()) {
                Some(Some(model)) => return self.save(model),
                Some(None) => {
                    self.typed_model.set(self.models.query());
                    self.typing_model = true;
                    self.notice = None;
                }
                // Nothing listed matches what was typed: take it as the model's name.
                None if !self.models.query().trim().is_empty() => {
                    let typed = self.models.query().trim().to_owned();
                    return self.save(Model::named(&typed));
                }
                None => {}
            },
            KeyCode::Backspace => self.models.backspace(),
            KeyCode::Esc if !self.models.query().is_empty() => {
                while !self.models.query().is_empty() {
                    self.models.backspace();
                }
            }
            KeyCode::Esc => {
                self.notice = None;
                self.stage = Stage::Choose;
            }
            KeyCode::Char(c) if !control => self.models.type_char(c),
            _ => {}
        }
        Vec::new()
    }

    fn save(&mut self, model: Model) -> Vec<Effect> {
        let Some(provider) = &self.chosen else {
            return Vec::new();
        };
        self.stage = Stage::Saving;
        vec![Effect::SavePlan(Plan {
            id: provider.id.clone(),
            base_url: self.base_url.clone(),
            model: model.id,
            key: self.key_change.clone(),
            demo: false,
            context_window: model.context,
            max_output: model.output,
            input_price: model.input_price,
            output_price: model.output_price,
            anthropic: provider.kind == Kind::Anthropic,
        })]
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::crossterm::event::KeyEventState;

    fn press(code: KeyCode) -> KeyEvent {
        KeyEvent {
            code,
            modifiers: KeyModifiers::NONE,
            kind: ratatui::crossterm::event::KeyEventKind::Press,
            state: KeyEventState::NONE,
        }
    }

    fn type_text(setup: &mut Setup, text: &str) {
        for c in text.chars() {
            setup.on_key(press(KeyCode::Char(c)));
        }
    }

    fn select(setup: &mut Setup, id: &str) {
        for _ in 0..setup.picker.len() {
            if setup
                .picker
                .selected()
                .is_some_and(|(_, i)| setup.providers[*i].id == id)
            {
                return;
            }
            setup.picker.move_by(1);
        }
        panic!("provider {id} is not on the page");
    }

    fn online() -> Vec<Provider> {
        let model = |id: &str, context: u64| Model {
            context: Some(context),
            output: Some(8192),
            tools: true,
            ..Model::named(id)
        };
        let provider = |id: &str, name: &str, env: &str, kind: Kind, group: Group| Provider {
            id: id.into(),
            name: name.into(),
            description: String::new(),
            base_url: format!("https://api.{id}.example/v1"),
            key_env: vec![env.into()],
            needs_key: true,
            group,
            kind,
            models: vec![model("large", 200_000), model("small", 32_000)],
            local: None,
        };
        vec![
            provider(
                "anthropic",
                "Anthropic",
                "ANTHROPIC_API_KEY",
                Kind::Anthropic,
                Group::Popular,
            ),
            provider(
                "openai",
                "OpenAI",
                "OPENAI_API_KEY",
                Kind::OpenAiCompatible,
                Group::Popular,
            ),
            provider(
                "obscure",
                "Obscure",
                "OBSCURE_KEY",
                Kind::OpenAiCompatible,
                Group::More,
            ),
        ]
    }

    fn known() -> Known {
        Known {
            online: Some((online(), Duration::from_secs(60))),
            ..Known::default()
        }
    }

    #[test]
    fn choosing_demo_saves_immediately() {
        let mut setup = Setup::new(known(), false, None);
        select(&mut setup, "demo");
        let effects = setup.on_key(press(KeyCode::Enter));
        assert!(matches!(&effects[..], [Effect::SavePlan(plan)] if plan.demo && plan.id == "demo"));
    }

    #[test]
    fn a_key_in_the_environment_is_used_without_asking_and_its_service_comes_first() {
        let mut known = known();
        known
            .env
            .insert("OPENAI_API_KEY".into(), "sk-from-env".into());
        let mut setup = Setup::new(known, false, None);
        assert_eq!(setup.providers[0].id, "openai");
        assert_eq!(setup.providers[0].group, Group::Ready);
        select(&mut setup, "openai");
        setup.on_key(press(KeyCode::Enter)); // choose the provider
        assert_eq!(
            setup.stage,
            Stage::Key,
            "the key is shown and can be changed"
        );
        let effects = setup.on_key(press(KeyCode::Enter)); // keep the found key
        assert!(
            matches!(&effects[..], [Effect::FetchModels { provider, key: Some(k) }]
            if provider.id == "openai" && k == "sk-from-env")
        );
        assert_eq!(setup.stage, Stage::Models);
        assert_eq!(setup.key_source.as_deref(), Some("OPENAI_API_KEY"));
        assert_eq!(setup.key_change, KeyChange::Replace("sk-from-env".into()));
    }

    #[test]
    fn a_saved_key_is_used_without_asking_and_kept_as_it_is() {
        let mut known = known();
        known
            .saved_keys
            .insert("anthropic".into(), "sk-ant-saved".into());
        known.saved.push(Saved {
            id: "anthropic".into(),
            base_url: Some("https://api.anthropic.example/v1".into()),
            model: Some("small".into()),
            has_key: true,
        });
        let mut setup = Setup::new(known, true, None);
        select(&mut setup, "anthropic");
        setup.on_key(press(KeyCode::Enter));
        assert_eq!(setup.stage, Stage::Key);
        setup.on_key(press(KeyCode::Enter));
        assert_eq!(setup.stage, Stage::Models);
        assert_eq!(setup.key_change, KeyChange::Keep);
    }

    #[test]
    fn a_saved_key_can_be_replaced_from_the_key_page() {
        let mut known = known();
        known.saved_keys.insert("anthropic".into(), "sk-old".into());
        known.saved.push(Saved {
            id: "anthropic".into(),
            base_url: Some("https://api.anthropic.example/v1".into()),
            model: Some("small".into()),
            has_key: true,
        });
        let mut setup = Setup::new(known, true, None);
        select(&mut setup, "anthropic");
        setup.on_key(press(KeyCode::Enter));
        assert_eq!(setup.stage, Stage::Key);
        type_text(&mut setup, "sk-new");
        let effects = setup.on_key(press(KeyCode::Enter));
        assert!(
            matches!(&effects[..], [Effect::FetchModels { key: Some(key), .. }] if key == "sk-new")
        );
        assert_eq!(setup.key_change, KeyChange::Replace("sk-new".into()));
    }

    #[test]
    fn a_saved_key_can_be_deleted_from_the_key_page() {
        let mut known = known();
        known.saved_keys.insert("anthropic".into(), "sk-old".into());
        known.saved.push(Saved {
            id: "anthropic".into(),
            base_url: Some("https://api.anthropic.example/v1".into()),
            model: Some("small".into()),
            has_key: true,
        });
        let mut setup = Setup::new(known, true, None);
        select(&mut setup, "anthropic");
        setup.on_key(press(KeyCode::Enter));
        assert_eq!(setup.stage, Stage::Key);
        type_text(&mut setup, "/delete");
        let effects = setup.on_key(press(KeyCode::Enter));
        assert!(matches!(
            &effects[..],
            [Effect::FetchModels { key: None, .. }]
        ));
        assert_eq!(setup.key_change, KeyChange::Delete);
        setup.on_models(Ok(online()[0].models.clone()));
        let effects = setup.on_key(press(KeyCode::Enter));
        assert!(matches!(&effects[..], [Effect::SavePlan(plan)] if plan.key == KeyChange::Delete));
    }

    #[test]
    fn a_found_key_that_is_rejected_asks_for_one_and_says_which_was_tried() {
        let mut known = known();
        known.env.insert("OPENAI_API_KEY".into(), "sk-old".into());
        let mut setup = Setup::new(known, false, None);
        select(&mut setup, "openai");
        setup.on_key(press(KeyCode::Enter));
        setup.on_key(press(KeyCode::Enter));
        setup.on_models(Err("HTTP 401: the key was not accepted".into()));
        assert_eq!(setup.stage, Stage::Key);
        assert_eq!(setup.key.text(), "", "the found key is not shown");
        assert!(setup.notice.as_deref().unwrap().contains("OPENAI_API_KEY"));
    }

    #[test]
    fn with_no_key_anywhere_the_key_is_asked_for_once_and_kept_when_rejected() {
        let mut setup = Setup::new(known(), false, None);
        select(&mut setup, "openai");
        setup.on_key(press(KeyCode::Enter));
        assert_eq!(setup.stage, Stage::Key);
        type_text(&mut setup, "sk-wrong");
        setup.on_key(press(KeyCode::Enter));
        setup.on_models(Err("HTTP 401: the key was not accepted".into()));
        assert_eq!(setup.stage, Stage::Key);
        assert_eq!(
            setup.key.text(),
            "sk-wrong",
            "a typed key stays for correction"
        );
    }

    #[test]
    fn picking_a_model_saves_it_with_its_context_and_output_and_asks_nothing_more() {
        let mut setup = Setup::new(known(), true, None);
        select(&mut setup, "anthropic");
        setup.on_key(press(KeyCode::Enter));
        type_text(&mut setup, "sk-ant-1");
        setup.on_key(press(KeyCode::Enter));
        let models = online()[0].models.clone();
        setup.on_models(Ok(models));
        setup.on_key(press(KeyCode::Down));
        let effects = setup.on_key(press(KeyCode::Enter));
        match &effects[..] {
            [Effect::SavePlan(plan)] => {
                assert_eq!(plan.id, "anthropic");
                assert_eq!(plan.model, "small");
                assert_eq!(plan.context_window, Some(32_000));
                assert_eq!(plan.max_output, Some(8192));
                assert!(plan.anthropic);
                assert_eq!(plan.key, KeyChange::Replace("sk-ant-1".into()));
            }
            other => panic!("expected a save, got {other:?}"),
        }
    }

    #[test]
    fn typing_filters_the_models_and_an_unlisted_name_is_taken_as_typed() {
        let mut known = known();
        known.env.insert("OPENAI_API_KEY".into(), "sk".into());
        let mut setup = Setup::new(known, false, None);
        select(&mut setup, "openai");
        setup.on_key(press(KeyCode::Enter));
        setup.on_key(press(KeyCode::Enter));
        setup.on_models(Ok(online()[1].models.clone()));
        type_text(&mut setup, "sma");
        assert_eq!(
            setup
                .models
                .selected()
                .and_then(|(_, m)| m.clone())
                .map(|m| m.id),
            Some("small".to_owned())
        );
        for _ in 0..3 {
            setup.on_key(press(KeyCode::Backspace));
        }
        type_text(&mut setup, "gpt-preview-zz");
        let effects = setup.on_key(press(KeyCode::Enter));
        assert!(
            matches!(&effects[..], [Effect::SavePlan(plan)] if plan.model == "gpt-preview-zz" && plan.context_window.is_none())
        );
    }

    #[test]
    fn a_local_server_that_is_not_running_says_so_and_offers_typing() {
        let mut setup = Setup::new(known(), false, None);
        select(&mut setup, "ollama");
        let effects = setup.on_key(press(KeyCode::Enter));
        assert!(matches!(
            &effects[..],
            [Effect::FetchModels { key: None, .. }]
        ));
        setup.on_models(Err("could not reach http://localhost:11434/v1".into()));
        assert!(setup.typing_model);
        let notice = setup.notice.clone().unwrap();
        assert!(notice.contains("Ollama is not answering"), "{notice}");
        setup.typed_model.set("qwen3:8b");
        let effects = setup.on_key(press(KeyCode::Enter));
        assert!(
            matches!(&effects[..], [Effect::SavePlan(plan)] if plan.model == "qwen3:8b" && plan.key == KeyChange::Keep)
        );
    }

    #[test]
    fn the_catalogue_is_fetched_when_missing_or_old_and_the_page_fills_in() {
        let mut setup = Setup::new(Known::default(), false, None);
        assert!(matches!(setup.start().as_slice(), [Effect::FetchCatalog]));
        assert_eq!(setup.catalog, Catalog::Loading);
        assert!(setup.providers.iter().all(|p| p.models.is_empty()));
        setup.on_catalog(Ok(online()));
        assert_eq!(setup.catalog, Catalog::Ready);
        assert!(setup.providers.iter().any(|p| p.id == "anthropic"));

        let fresh = Setup::new(known(), false, None);
        assert!(fresh.start().is_empty(), "a fresh copy is used as it is");
        let mut offline = Setup::new(Known::default(), false, None);
        offline.on_catalog(Err("could not reach models.dev".into()));
        assert!(matches!(offline.catalog, Catalog::Offline(_)));
        assert!(offline.providers.iter().any(|p| p.id == "ollama"));
    }

    #[test]
    fn a_custom_address_must_look_like_a_web_address() {
        let mut setup = Setup::new(known(), false, None);
        select(&mut setup, "custom");
        setup.on_key(press(KeyCode::Enter));
        assert_eq!(setup.stage, Stage::Address);
        type_text(&mut setup, "localhost:1234");
        setup.on_key(press(KeyCode::Enter));
        assert_eq!(setup.stage, Stage::Address, "a bare host is refused");
        setup.address.set("http://localhost:1234/v1");
        setup.on_key(press(KeyCode::Enter));
        assert_eq!(setup.stage, Stage::Key);
        assert!(setup.key_optional, "a custom service may not need a key");
        let effects = setup.on_key(press(KeyCode::Enter));
        assert!(
            matches!(&effects[..], [Effect::FetchModels { provider, key: None }] if provider.base_url == "http://localhost:1234/v1")
        );
    }

    #[test]
    fn escape_when_switching_goes_back_to_the_chat() {
        let mut setup = Setup::new(known(), true, None);
        assert!(matches!(
            setup.on_key(press(KeyCode::Esc)).as_slice(),
            [Effect::LeaveSetup]
        ));
        let mut first_run = Setup::new(known(), false, None);
        assert!(matches!(
            first_run.on_key(press(KeyCode::Esc)).as_slice(),
            [Effect::Quit]
        ));
    }
}
