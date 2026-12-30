//! A portable vocabulary, not a settings backup: never accept IDs or unrelated settings.
//! JA and EN scopes and every reading stay intact; normalization is for collision checks only.

use std::collections::{HashMap, HashSet};

use serde::{Deserialize, Serialize};

use crate::Language;
use crate::settings::{DictionaryEntry, DictionaryScope};

pub const MAX_BYTES: usize = 256 * 1024;
const MAX_TERMS: usize = 256;
const MAX_READINGS: usize = 16;
const MAX_CHARS: usize = 128;
const FORMAT: &str = "murmur.dictionary";

#[derive(Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Term {
    pub written: String,
    pub readings: Vec<String>,
    pub scope: DictionaryScope,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Pack {
    format: String,
    version: u32,
    terms: Vec<Term>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    Invalid,
    Limit,
    File,
    NameTaken,
    Changed,
}

impl Term {
    fn validate(&self) -> Result<(), Error> {
        if self.readings.len() > MAX_READINGS {
            return Err(Error::Limit);
        }
        for s in std::iter::once(&self.written).chain(&self.readings) {
            if s.chars().count() > MAX_CHARS {
                return Err(Error::Limit);
            }
            if s.is_empty() || s.trim() != s || s.chars().any(|c| c.is_control() || matches!(c, '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}' | '\u{061c}' | '\u{200e}' | '\u{200f}')) {
                return Err(Error::Invalid);
            }
        }
        Ok(())
    }

    pub fn entry(&self, id: String) -> DictionaryEntry {
        DictionaryEntry {
            id,
            written: self.written.clone(),
            readings: self.readings.clone(),
            scope: self.scope,
        }
    }
}

pub fn decode(bytes: &[u8]) -> Result<Vec<Term>, Error> {
    if bytes.len() > MAX_BYTES {
        return Err(Error::Limit);
    }
    let pack: Pack = serde_json::from_slice(bytes).map_err(|_| Error::Invalid)?;
    if pack.format != FORMAT || pack.version != 1 {
        return Err(Error::Invalid);
    }
    if pack.terms.len() > MAX_TERMS {
        return Err(Error::Limit);
    }
    for term in &pack.terms {
        term.validate()?;
    }
    Ok(pack.terms)
}

pub fn encode(entries: &[DictionaryEntry]) -> Result<Vec<u8>, Error> {
    if entries.len() > MAX_TERMS {
        return Err(Error::Limit);
    }
    let mut terms = Vec::with_capacity(entries.len());
    for entry in entries {
        // Fail cleanly rather than truncating a dictionary that cannot fit a portable pack.
        if entry.readings.len() > MAX_READINGS
            || entry.written.len() > MAX_CHARS * 4
            || entry.readings.iter().any(|r| r.len() > MAX_CHARS * 4)
        {
            return Err(Error::Limit);
        }
        let term = Term {
            written: entry.written.clone(),
            readings: entry.readings.clone(),
            scope: entry.scope,
        };
        term.validate()?;
        terms.push(term);
    }
    let bytes = serde_json::to_vec_pretty(&Pack {
        format: FORMAT.into(),
        version: 1,
        terms,
    })
    .map_err(|_| Error::Invalid)?;
    if bytes.len() > MAX_BYTES {
        Err(Error::Limit)
    } else {
        Ok(bytes)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Disposition {
    Add,
    Duplicate,
    Conflict,
}

pub struct Review {
    pub rows: Vec<(Term, Disposition)>,
}

impl Review {
    pub fn additions(&self) -> impl Iterator<Item = &Term> {
        self.rows
            .iter()
            .filter(|(_, d)| *d == Disposition::Add)
            .map(|(term, _)| term)
    }
}

type Form = (Language, String);

fn forms<'a>(
    scope: DictionaryScope,
    written: &'a str,
    readings: &'a [String],
) -> impl Iterator<Item = Form> + 'a {
    Language::ALL
        .into_iter()
        .filter(move |lang| scope.includes(*lang))
        .flat_map(move |lang| {
            std::iter::once(written)
                .chain(readings.iter().map(String::as_str))
                .map(move |form| (lang, form.trim().to_ascii_lowercase()))
        })
}

// Preserve the spelling of replacement output and distinguish JA/EN/Both. For comparing
// equivalent alias sets only, the formatter already ignores ASCII case and alias order.
fn signature(
    scope: DictionaryScope,
    written: &str,
    readings: &[String],
) -> (u8, String, Vec<String>) {
    let mut aliases: Vec<_> = readings
        .iter()
        .map(|s| s.trim().to_ascii_lowercase())
        .collect();
    aliases.sort_unstable();
    aliases.dedup();
    (
        match scope {
            DictionaryScope::Ja => 0,
            DictionaryScope::En => 1,
            DictionaryScope::Both => 2,
        },
        written.into(),
        aliases,
    )
}

/// Conflicting definitions in the pack cannot win just because they appeared first.
pub fn review(terms: Vec<Term>, existing: &[DictionaryEntry]) -> Review {
    let mut signatures = HashMap::new();
    let mut occupied = HashMap::<Form, Option<usize>>::new();
    let mut saved = HashSet::new();
    let mut intern = |scope, written: &str, readings: &[String]| {
        let next = signatures.len();
        *signatures
            .entry(signature(scope, written, readings))
            .or_insert(next)
    };
    let mut index = |id, scope, written: &str, readings: &[String]| {
        for key in forms(scope, written, readings) {
            occupied
                .entry(key)
                .and_modify(|owner| {
                    if *owner != Some(id) {
                        *owner = None;
                    }
                })
                .or_insert(Some(id));
        }
    };
    for e in existing {
        let id = intern(e.scope, &e.written, &e.readings);
        index(id, e.scope, &e.written, &e.readings);
        saved.insert(id);
    }
    let mut indexed = Vec::with_capacity(terms.len());
    for term in terms {
        let id = intern(term.scope, &term.written, &term.readings);
        index(id, term.scope, &term.written, &term.readings);
        indexed.push((term, id));
    }
    let rows = indexed
        .into_iter()
        .map(|(term, id)| {
            let clash = forms(term.scope, &term.written, &term.readings)
                .any(|key| occupied.get(&key) != Some(&Some(id)));
            let disposition = if saved.contains(&id) {
                Disposition::Duplicate
            } else if clash {
                Disposition::Conflict
            } else {
                saved.insert(id);
                Disposition::Add
            };
            (term, disposition)
        })
        .collect();
    Review { rows }
}

/// Never restore a previous whole settings snapshot. A manually edited or removed row stays so.
pub fn undo(entries: &[DictionaryEntry], added: &[DictionaryEntry]) -> Vec<DictionaryEntry> {
    let originals: HashMap<_, _> = added.iter().map(|e| (e.id.as_str(), e)).collect();
    entries
        .iter()
        .filter(|e| originals.get(e.id.as_str()) != Some(e))
        .cloned()
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use DictionaryScope::{Both, En, Ja};
    use Disposition::{Add, Conflict, Duplicate};

    fn term(w: &str, scope: DictionaryScope, r: &[&str]) -> Term {
        Term {
            written: w.into(),
            scope,
            readings: r.iter().map(|s| (*s).into()).collect(),
        }
    }

    #[test]
    fn round_trip_quotes_emoji_japanese_and_all_scopes_without_ids() {
        let terms = [
            term("世界 🍵", Ja, &["せかい"]),
            term("A,\"B\"", En, &["hey"]),
            term("Rune", Both, &[]),
        ];
        let entries: Vec<_> = terms.iter().map(|t| t.entry("private-id".into())).collect();
        let bytes = encode(&entries).unwrap();
        assert!(!String::from_utf8_lossy(&bytes).contains("private-id"));
        assert!(decode(&bytes).unwrap() == terms);
        assert!(decode(&encode(&[]).unwrap()).unwrap().is_empty());
    }

    #[test]
    fn malformed_files_are_rejected_entirely() {
        for json in [
            r#"{"format":"hex.words","version":1,"terms":[]}"#,
            r#"{"format":"murmur.dictionary","version":2,"terms":[]}"#,
            r#"{"format":"murmur.dictionary","version":1,"version":1,"terms":[]}"#,
            r#"{"format":"murmur.dictionary","version":1,"other":true,"terms":[]}"#,
            r#"{"format":"murmur.dictionary","version":1,"terms":[{"scope":"both","written":"A","readings":[]},{"scope":"de","written":"B","readings":[]}]}"#,
            r#"{"format":"murmur.dictionary","version":1,"terms":[{"scope":"ja","id":"external","written":"A","readings":[]}]}"#,
            r#"{"format":"murmur.dictionary","version":1,"terms":[{"scope":"ja","written":"A","readings":["\n"]}]}"#,
        ] {
            assert!(matches!(decode(json.as_bytes()), Err(Error::Invalid)));
        }
        assert!(matches!(decode(&[0xff]), Err(Error::Invalid)));
        assert!(matches!(
            decode(&vec![b' '; MAX_BYTES + 1]),
            Err(Error::Limit)
        ));
        let too_long = term(&"あ".repeat(MAX_CHARS + 1), Ja, &[]).entry("1".into());
        assert!(matches!(encode(&[too_long]), Err(Error::Limit)));
        let too_many = vec![term("A", Both, &[]).entry("1".into()); MAX_TERMS + 1];
        assert!(matches!(encode(&too_many), Err(Error::Limit)));
    }

    #[test]
    fn review_uses_scoped_formatter_forms_and_neither_conflicting_file_row_wins() {
        let existing = [term("A", En, &["first", "second"]).entry("old".into())];
        let review = review(
            vec![
                term("A", En, &["SECOND", "FIRST"]),
                term("A", Ja, &[]),
                term("Apple", Both, &["first"]),
                term("Free", Both, &[]),
                term("Free", Both, &[]),
                term("New", Ja, &["word"]),
                term("Other", Ja, &["WORD"]),
            ],
            &existing,
        );
        assert_eq!(
            review.rows.iter().map(|(_, d)| *d).collect::<Vec<_>>(),
            // Keep the existing equivalent; the other incoming definition is a conflict.
            [Duplicate, Add, Conflict, Add, Duplicate, Conflict, Conflict]
        );
        let exact = super::review(vec![term("A", En, &["SECOND", "FIRST"])], &existing);
        assert_eq!(exact.rows[0].1, Duplicate);
    }

    #[test]
    fn undo_only_removes_untouched_rows_from_the_last_apply() {
        let a = term("A", Both, &[]).entry("A1".into());
        let b = term("B", Ja, &[]).entry("B2".into());
        let c = term("C", Ja, &[]).entry("C3".into());
        let edit = term("B!", Ja, &[]).entry("B2".into());
        let same_with_new_id = term("C", Ja, &[]).entry("C4".into());
        let actual = undo(
            &[edit.clone(), a.clone(), same_with_new_id.clone()],
            &[a, b, c],
        );
        assert!(actual == [edit, same_with_new_id]);
    }
}
