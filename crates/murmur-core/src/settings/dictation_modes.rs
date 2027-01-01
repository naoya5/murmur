//! Named, deterministic dictation presets. IDs survive renames and are never recycled.

use super::DictationStyle;
use serde::{Deserialize, Serialize};

const MAX_MODES: usize = 32;
const MAX_NAME_CHARS: usize = 48;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NamedDictationMode {
    pub id: u64,
    pub name: String,
    pub style: DictationStyle,
    /// Opt-in. Old catalogs do not reserve any additional system shortcuts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shortcut: Option<String>,
    #[serde(default)]
    pub development_prompt: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DictationModes {
    pub entries: Vec<NamedDictationMode>,
    /// None keeps the prior app-profile/global behavior (Automatic).
    pub active_id: Option<u64>,
    /// A high-water mark, not an array index. Deleting a mode never decrements it.
    last_id: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModeError {
    Name,
    Duplicate,
    Limit,
    Missing,
}

impl DictationModes {
    pub fn active(&self) -> Option<&NamedDictationMode> {
        self.active_id
            .and_then(|id| self.entries.iter().find(|mode| mode.id == id))
    }

    pub fn check_edit(&self, id: Option<u64>, name: &str) -> Result<(), ModeError> {
        let name = name.trim();
        if name.is_empty() || name.chars().count() > MAX_NAME_CHARS || name.chars().any(|c|
            c.is_control() || matches!(c, '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
        ) {
            return Err(ModeError::Name);
        }
        if let Some(id) = id {
            if !self.entries.iter().any(|mode| mode.id == id) {
                return Err(ModeError::Missing);
            }
        } else if self.entries.len() >= MAX_MODES || self.last_id == u64::MAX {
            return Err(ModeError::Limit);
        }
        if self
            .entries
            .iter()
            .any(|m| Some(m.id) != id && m.name.eq_ignore_ascii_case(name))
        {
            return Err(ModeError::Duplicate);
        }
        Ok(())
    }

    /// Return a new ID only after validation; editing never implicitly selects a mode.
    pub fn save_mode(
        &mut self,
        id: Option<u64>,
        name: &str,
        style: DictationStyle,
    ) -> Result<u64, ModeError> {
        self.check_edit(id, name)?;
        let name = name.trim().to_owned();
        if let Some(id) = id {
            let entry = self
                .entries
                .iter_mut()
                .find(|m| m.id == id)
                .ok_or(ModeError::Missing)?;
            entry.name = name;
            entry.style = style;
            Ok(id)
        } else {
            let id = self.last_id.checked_add(1).ok_or(ModeError::Limit)?;
            self.entries.push(NamedDictationMode {
                id,
                name,
                style,
                shortcut: None,
                development_prompt: false,
            });
            self.last_id = id;
            Ok(id)
        }
    }

    pub fn select(&mut self, id: Option<u64>) {
        if id.is_none_or(|id| self.entries.iter().any(|m| m.id == id)) {
            self.active_id = id;
        }
    }

    pub fn remove(&mut self, id: u64) {
        self.entries.retain(|m| m.id != id);
        if self.active_id == Some(id) {
            self.active_id = None;
        }
    }

    pub(super) fn valid(&self) -> bool {
        self.entries.len() <= MAX_MODES
            && self.entries.iter().enumerate().all(|(i, m)| {
                m.id > 0
                    && m.id <= self.last_id
                    && self.entries[..i].iter().all(|other| other.id != m.id)
                    && m.name == m.name.trim()
                    && self.check_edit(Some(m.id), &m.name).is_ok()
            })
            && (self.active_id.is_none() || self.active().is_some())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::{SettingKey, Settings};

    #[test]
    fn legacy_settings_are_automatic_and_names_roundtrip() {
        let old = Settings::migrate(r#"{"schema_version":1,"remove_fillers":false}"#).unwrap();
        assert_eq!(old.dictation_modes, DictationModes::default());
        assert!(!old.remove_fillers);
        let mut next = old.clone();
        let modes = &mut next.dictation_modes;
        let id = modes
            .save_mode(None, "  開発  ", DictationStyle::Casual)
            .unwrap();
        assert!(modes.active().is_none());
        modes.select(Some(id));
        modes
            .save_mode(Some(id), "仕事", DictationStyle::Plain)
            .unwrap();
        let encoded = serde_json::to_string(&next).unwrap();
        let loaded = Settings::migrate(&encoded).unwrap();
        assert_eq!(loaded.diff(&old), [SettingKey::DictationModes]);
        assert_eq!(loaded.dictation_modes.active().unwrap().name, "仕事");
        assert_eq!(
            loaded.dictation_modes.active().unwrap().style,
            DictationStyle::Plain
        );
        let modes = &mut next.dictation_modes;
        modes.select(Some(id + 5));
        assert_eq!(modes.active_id, Some(id));
        modes.remove(id);
        assert_eq!(modes.active_id, None);
        assert!(
            modes
                .save_mode(None, "仕事", DictationStyle::Polished)
                .unwrap()
                > id
        );
        assert!(modes.valid());
    }

    #[test]
    fn optional_shortcuts_respect_all_active_registrations_in_both_directions() {
        let mut s = Settings::default();
        s.dictation_modes
            .save_mode(None, "Mail", DictationStyle::Plain)
            .unwrap();
        s.dictation_modes
            .save_mode(None, "Dev", DictationStyle::Plain)
            .unwrap();
        s.alternate_language_hotkey = Some("Ctrl+F2".into());
        s.quick_history_enabled = true;
        s.annotations_enabled = true;
        s.translate_enabled = true;
        for key in [
            s.hotkey.clone(),
            s.alternate_language_hotkey.clone().unwrap(),
            s.annotations_hotkey.clone(),
            s.translate_hotkey.clone(),
            crate::settings::QUICK_HISTORY_HOTKEY.into(),
            "Escape".into(),
        ] {
            s.dictation_modes.entries[0].shortcut = Some(key);
            assert!(s.validate().is_err());
        }
        s.dictation_modes.entries[0].shortcut = Some("Ctrl+Shift+D".into());
        assert!(s.validate().is_ok());
        s.dictation_modes.entries[1].shortcut = Some("Shift+Control+KeyD".into());
        assert!(s.validate().is_err());
        s.dictation_modes.entries[0].shortcut = None;
        assert!(s.validate().is_ok());
        s.hotkey = "Ctrl+Shift+D".into();
        assert!(
            s.validate().is_err(),
            "changing the main key cannot steal a mode shortcut"
        );
        let legacy: NamedDictationMode =
            serde_json::from_str(r#"{"id":1,"name":"Mail","style":"plain"}"#).unwrap();
        assert!(!legacy.development_prompt && legacy.shortcut.is_none());
    }

    #[test]
    fn names_and_capacity_checked_without_mutation() {
        let mut m = DictationModes::default();
        let id = m.save_mode(None, "Mail", DictationStyle::Plain).unwrap();
        for bad in [" ", "a\nb", "a\u{202e}b", &"語".repeat(49)] {
            assert_eq!(
                m.save_mode(None, bad, DictationStyle::Plain),
                Err(ModeError::Name)
            );
        }
        assert_eq!(
            m.save_mode(None, " mail ", DictationStyle::Plain),
            Err(ModeError::Duplicate)
        );
        assert_eq!(
            m.save_mode(Some(3), "Ghost", DictationStyle::Plain),
            Err(ModeError::Missing)
        );
        for i in 1..MAX_MODES {
            m.save_mode(None, &i.to_string(), DictationStyle::Plain)
                .unwrap();
        }
        assert_eq!(
            m.save_mode(None, "extra", DictationStyle::Plain),
            Err(ModeError::Limit)
        );
        assert_eq!(
            m.save_mode(Some(id), "MAIL", DictationStyle::Casual),
            Ok(id)
        );
        assert!(m.valid());
        m.entries[1].id = id;
        assert!(!m.valid());
    }
}
