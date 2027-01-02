//! Opt-in comparison of the current caption with the Japanese dictionary. Pixels never enter
//! this path: annotations are display frames, not an attested crop of a non-secret field.
use murmur_core::Language;
use murmur_core::settings::DictionaryEntry;
use std::collections::{BTreeSet, HashSet};

#[derive(Default)]
pub(crate) struct Review {
    pub generation: u64,
    pub rows: Option<Vec<(String, String)>>,
}

impl Review {
    pub fn clear(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        self.rows = None;
    }

    pub fn open(&mut self, caption: &str, dictionary: &[DictionaryEntry]) {
        self.clear();
        self.rows = Some(suggestions(caption, dictionary));
    }
}

fn kana(c: char) -> bool {
    ('ァ'..='ヺ').contains(&c) || c == 'ー'
}

fn phrase_break(c: char) -> bool {
    c.is_whitespace() || matches!(c, '、' | '。' | '「' | '」' | '『' | '』' | '！' | '？')
}

fn suggestions(caption: &str, dictionary: &[DictionaryEntry]) -> Vec<(String, String)> {
    if caption.len() > 4096 || dictionary.len() > 2048 {
        return Vec::new();
    }
    let mut readings = HashSet::new();
    // Skip mixed ASCII/code phrases altogether, including a kana reading in the middle
    // of an otherwise Japanese URL path. A missed offer is preferable to a misleading one.
    for phrase in caption.split(phrase_break) {
        if phrase.is_empty()
            || phrase.bytes().any(|b| b.is_ascii())
            || phrase
                .chars()
                .any(|c| matches!(c, '／' | '＿' | '＠' | '：'))
        {
            continue;
        }
        let boundary = |c: char| matches!(c, ' ' | 'ぁ'..='ゖ' | '一'..='鿿');
        let mut start = None;
        let mut previous = None;
        let mut eligible_start = false;
        for (i, ch) in phrase
            .char_indices()
            .chain(std::iter::once((phrase.len(), ' ')))
        {
            if kana(ch) {
                if start.is_none() {
                    start = Some(i);
                    eligible_start = previous.is_none_or(boundary);
                }
            } else if let Some(a) = start.take()
                && eligible_start
                && boundary(ch)
                && i - a <= 128
            {
                readings.insert(&phrase[a..i]);
            }
            previous = Some(ch);
        }
    }
    let mut rows = BTreeSet::new();
    for e in dictionary {
        if !e.scope.includes(Language::Ja)
            || e.readings.len() > 32
            || e.written.is_empty()
            || e.written.len() > 96
            || !e.written.bytes().any(|b| b.is_ascii_alphabetic())
            || !e
                .written
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b" +#._-".contains(&b))
            || e.written.trim() != e.written
        {
            continue;
        }
        for reading in &e.readings {
            if reading.len() <= 128 && readings.contains(reading.as_str()) {
                rows.insert((reading.clone(), e.written.clone()));
                if rows.len() > 8 {
                    return Vec::new();
                }
            }
        }
    }
    rows.into_iter().collect()
}

pub(crate) enum Action {
    Open,
    Dismiss,
    Copy(usize),
}

#[cfg(test)]
mod tests {
    use super::*;
    use murmur_core::settings::DictionaryScope;

    pub(crate) fn entry(spelling: &str) -> DictionaryEntry {
        DictionaryEntry {
            id: "fixture".into(),
            written: spelling.into(),
            readings: vec!["ラスト".into()],
            scope: DictionaryScope::Ja,
        }
    }

    #[test]
    fn whole_spans_only_and_no_display_based_rewriting() {
        let dictionary = [entry("Rust"), entry("Last"), entry("Rust")];
        let source = "ラストの確認。「ラスト」";
        let mut r = Review::default();
        r.open(source, &dictionary);
        assert_eq!(
            r.rows,
            Some(vec![
                ("ラスト".into(), "Last".into()),
                ("ラスト".into(), "Rust".into())
            ])
        );
        for s in [
            "Rust",
            "myラスト",
            "ラスト_0",
            "x.test/ラスト",
            "https://example.test/日本語ラストです",
            "my_日本ラストです",
            "ラスト・チャンス",
            "ラストスパート",
        ] {
            assert!(suggestions(s, &dictionary).is_empty());
        }
        let mut english = entry("Rust");
        english.scope = DictionaryScope::En;
        assert!(suggestions(source, &[english, entry("a\nb")]).is_empty());
        assert!(
            suggestions(
                source,
                &(0..9).map(|i| entry(&format!("x{i}"))).collect::<Vec<_>>()
            )
            .is_empty()
        );
        let generation = r.generation;
        r.clear();
        assert!(r.rows.is_none() && r.generation != generation);
    }
}
