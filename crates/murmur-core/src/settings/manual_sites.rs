//! Explicit labels for local History reformatting. Never populated from a browser.

use super::DictationStyle;
use serde::{Deserialize, Serialize};

pub const LIMIT: usize = 16;

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SitePreset {
    pub id: u64,
    pub host: String,
    pub style: DictationStyle,
}

#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ManualSites {
    serial: u64,
    entries: Vec<SitePreset>,
}

// Hosts can describe personal sites or employers. Don't dump them with Settings.
impl std::fmt::Debug for ManualSites {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ManualSites")
            .field("count", &self.entries.len())
            .finish()
    }
}

pub fn valid_host(host: &str) -> bool {
    host.len() <= 253
        && host.split_once('.').is_some()
        && host
            .rsplit('.')
            .next()
            .is_some_and(|tld| tld.len() >= 2 && tld.bytes().all(|b| b.is_ascii_lowercase()))
        && host.split('.').all(|part| {
            !part.is_empty()
                && part.len() <= 63
                && !part.starts_with('-')
                && !part.ends_with('-')
                && part
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        })
}

impl ManualSites {
    pub fn entries(&self) -> &[SitePreset] {
        &self.entries
    }

    pub fn style(&self, id: u64) -> Option<DictationStyle> {
        Some(self.entries.iter().find(|p| p.id == id)?.style)
    }

    fn valid(&self) -> bool {
        self.entries.len() <= LIMIT
            && self.entries.iter().enumerate().all(|(i, p)| {
                p.id != 0
                    && p.id <= self.serial
                    && valid_host(&p.host)
                    && !self.entries[..i]
                        .iter()
                        .any(|q| q.id == p.id || q.host == p.host)
            })
    }

    pub fn add(&mut self, host: &str, style: DictationStyle) -> Option<u64> {
        if self.entries.len() >= LIMIT
            || !valid_host(host)
            || self.entries.iter().any(|p| p.host == host)
        {
            return None;
        }
        self.serial = self.serial.checked_add(1)?;
        self.entries.push(SitePreset {
            id: self.serial,
            host: host.to_owned(),
            style,
        });
        Some(self.serial)
    }

    pub fn remove(&mut self, id: u64) -> bool {
        let Some(i) = self.entries.iter().position(|p| p.id == id) else {
            return false;
        };
        self.entries.remove(i);
        true
    }
}

// A broken optional field shouldn't wipe unrelated settings on startup.
pub fn decode<'de, D: serde::Deserializer<'de>>(input: D) -> Result<ManualSites, D::Error> {
    let value = serde_json::Value::deserialize(input)?;
    Ok(serde_json::from_value::<ManualSites>(value)
        .ok()
        .filter(ManualSites::valid)
        .unwrap_or_default())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_literal_hosts_no_urls_credentials_or_patterns() {
        for bad in [
            "",
            "example",
            "com.",
            "*.example.com",
            "https://example.com",
            "example.com/path",
            "user@example.com",
            "example.com?key=x",
            "example.com:443",
            "127.0.0.1",
            "[::1]",
            "-bad.example",
            "example..com",
            "notes．example",
            "notes.example\n",
            "bad-.test",
            "ex ample.test",
        ] {
            assert!(!valid_host(bad));
        }
        assert!(valid_host("letters-2.docs.example"));
        assert!(!valid_host(&format!("{}.test", "a".repeat(64))));
    }

    #[test]
    fn ids_survive_reload_and_deletion_cannot_retarget_a_pending_copy() {
        let mut sites = ManualSites::default();
        let first = sites.add("docs.example", DictationStyle::Plain).unwrap();
        assert!(sites.add("docs.example", DictationStyle::Casual).is_none());
        assert!(sites.remove(first));
        let mut sites: ManualSites =
            serde_json::from_str(&serde_json::to_string(&sites).unwrap()).unwrap();
        assert_ne!(
            sites.add("docs.example", DictationStyle::Plain),
            Some(first)
        );
        assert!(sites.style(first).is_none());
        for i in 1..LIMIT {
            assert!(
                sites
                    .add(&format!("x{i}.test"), DictationStyle::Plain)
                    .is_some()
            );
        }
        assert!(sites.add("extra.test", DictationStyle::Plain).is_none());
        assert!(!format!("{sites:?}").contains("docs.example"));
    }

    #[test]
    fn damaged_field_does_not_reset_unrelated_preferences() {
        let s: super::super::Settings = serde_json::from_str(r#"{"language":"en","manual_sites":{"serial":2,"entries":[{"id":1,"host":"https://unsafe.test?secret","style":"casual"}]}}"#).unwrap();
        assert_eq!(s.language, crate::Language::En);
        assert!(s.manual_sites.entries().is_empty());
    }
}
