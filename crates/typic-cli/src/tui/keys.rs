//! Configurable keybindings. `[keys]` in the settings file maps an action name to a key
//! such as `"ctrl+k"`, `"f2"` or `"shift+tab"`.

use std::collections::BTreeMap;

use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyBindings {
    bindings: BTreeMap<String, KeyEvent>,
}

impl Default for KeyBindings {
    fn default() -> Self {
        let mut bindings = BTreeMap::new();
        for (action, key) in [
            ("palette", "ctrl+k"),
            ("help", "f1"),
            ("verbose", "f2"),
            ("expand", "ctrl+t"),
            ("sessions", "ctrl+o"),
            ("mode", "shift+tab"),
            ("editor", "ctrl+g"),
            ("new", "ctrl+n"),
            ("model", "ctrl+l"),
        ] {
            if let Some(event) = parse(key) {
                bindings.insert(action.to_owned(), event);
            }
        }
        Self { bindings }
    }
}

impl KeyBindings {
    /// Loads the defaults and applies `[keys]` from the settings file.
    pub fn load() -> Self {
        let mut keys = Self::default();
        let Ok(config) = typic_service::config::Config::load(None) else {
            return keys;
        };
        for (action, spec) in config.keys {
            match parse(&spec) {
                Some(event) => {
                    keys.bindings.insert(action, event);
                }
                None => eprintln!("typic: unknown key `{spec}` for `{action}`"),
            }
        }
        keys
    }

    /// The action bound to this key, if any.
    pub fn action(&self, key: KeyEvent) -> Option<&str> {
        self.bindings.iter().find_map(|(action, bound)| {
            (bound.code == key.code && bound.modifiers == key.modifiers).then_some(action.as_str())
        })
    }
}

/// Parses `ctrl+k`, `alt+enter`, `shift+tab`, `f1`, or a single character.
pub fn parse(spec: &str) -> Option<KeyEvent> {
    let mut modifiers = KeyModifiers::NONE;
    let mut parts: Vec<&str> = spec.split('+').map(str::trim).collect();
    let key = parts.pop()?;
    for modifier in parts {
        match modifier.to_ascii_lowercase().as_str() {
            "ctrl" | "control" => modifiers |= KeyModifiers::CONTROL,
            "alt" | "meta" => modifiers |= KeyModifiers::ALT,
            "shift" => modifiers |= KeyModifiers::SHIFT,
            _ => return None,
        }
    }
    let code = match key.to_ascii_lowercase().as_str() {
        "esc" | "escape" => KeyCode::Esc,
        "enter" | "return" => KeyCode::Enter,
        "tab" => KeyCode::Tab,
        "backspace" => KeyCode::Backspace,
        "delete" => KeyCode::Delete,
        "up" => KeyCode::Up,
        "down" => KeyCode::Down,
        "left" => KeyCode::Left,
        "right" => KeyCode::Right,
        "home" => KeyCode::Home,
        "end" => KeyCode::End,
        "pageup" => KeyCode::PageUp,
        "pagedown" => KeyCode::PageDown,
        f if f.starts_with('f') && f[1..].parse::<u8>().is_ok() => KeyCode::F(f[1..].parse().ok()?),
        other if other.chars().count() == 1 => KeyCode::Char(other.chars().next()?),
        _ => return None,
    };
    Some(KeyEvent::new(code, modifiers))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_modifiers_and_function_keys() {
        let event = parse("ctrl+k").unwrap();
        assert_eq!(event.code, KeyCode::Char('k'));
        assert!(event.modifiers.contains(KeyModifiers::CONTROL));
        let event = parse("shift+tab").unwrap();
        assert_eq!(event.code, KeyCode::Tab);
        assert!(event.modifiers.contains(KeyModifiers::SHIFT));
        assert_eq!(parse("f12").unwrap().code, KeyCode::F(12));
        assert!(parse("hyper+x").is_none());
    }

    #[test]
    fn a_binding_can_be_replaced() {
        let mut keys = KeyBindings::default();
        let old = keys.action(parse("f1").unwrap()).unwrap().to_owned();
        assert_eq!(old, "help");
        keys.bindings.insert("help".into(), parse("f4").unwrap());
        assert!(keys.action(parse("f1").unwrap()).is_none());
        assert_eq!(keys.action(parse("f4").unwrap()), Some("help"));
    }
}
