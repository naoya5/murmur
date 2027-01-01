//! SOT: output-recipes
//! What: bounded, ordered, local text rules attached to an existing mode or app profile.
//! Why: the Try editor and recording output must not disagree, or execute user-written code.
//! Where: Settings > Output and the controller's session-start snapshot.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::Language;
use crate::settings::{DictationStyle, DictionaryEntry, Settings};
use crate::text::{self, FormatOptions};

pub const MAX_INPUT_BYTES: usize = 32 * 1024;
const MAX_OUTPUT_BYTES: usize = 2 * MAX_INPUT_BYTES;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Step {
    Dictionary,
    Style,
    SentenceLines,
}

impl Step {
    pub const ALL: [Self; 3] = [Self::Dictionary, Self::Style, Self::SentenceLines];
}

/// Compact value that can be captured at hotkey-down without cloning arbitrary lists.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "Vec<Step>", into = "Vec<Step>")]
pub struct Recipe([Option<Step>; Step::ALL.len()]);

impl TryFrom<Vec<Step>> for Recipe {
    type Error = &'static str;

    fn try_from(steps: Vec<Step>) -> Result<Self, Self::Error> {
        let mut this = Self::default();
        for step in steps {
            if !this.append(step) {
                return Err("duplicate or excessive output steps");
            }
        }
        Ok(this)
    }
}

impl From<Recipe> for Vec<Step> {
    fn from(recipe: Recipe) -> Self {
        recipe.steps().collect()
    }
}

impl Recipe {
    pub fn steps(self) -> impl Iterator<Item = Step> {
        self.0.into_iter().flatten()
    }

    pub fn empty(self) -> bool {
        self.0[0].is_none()
    }

    pub fn append(&mut self, step: Step) -> bool {
        if self.steps().any(|s| s == step) {
            return false;
        }
        if let Some(slot) = self.0.iter_mut().find(|s| s.is_none()) {
            *slot = Some(step);
            true
        } else {
            false
        }
    }

    pub fn remove(&mut self, i: usize) {
        if i < self.steps().count() {
            self.0[i..].rotate_left(1);
            if let Some(last) = self.0.last_mut() {
                *last = None;
            }
        }
    }

    pub fn move_up(&mut self, i: usize) {
        if i > 0 && i < self.steps().count() {
            self.0.swap(i, i - 1);
        }
    }

    pub fn run(
        self,
        raw: &str,
        lang: Language,
        style: DictationStyle,
        dictionary: &[DictionaryEntry],
    ) -> String {
        if raw.len() > MAX_INPUT_BYTES || self.empty() {
            return raw.to_owned();
        }
        let mut result = raw.to_owned();
        for step in self.steps() {
            let next = match step {
                Step::Dictionary => {
                    text::replace_dictionary_bounded(&result, lang, dictionary, MAX_OUTPUT_BYTES)
                }
                Step::Style => {
                    let (remove_fillers, add_final_punctuation) = style.formatting();
                    Some(text::format(
                        &result,
                        lang,
                        &FormatOptions {
                            remove_fillers,
                            add_final_punctuation,
                            apply_dictionary: false,
                        },
                        &[],
                    ))
                }
                Step::SentenceLines => Some(sentence_lines(&result)),
            };
            // Never truncate speech, drop an identifier, or publish partial dictionary output.
            if let Some(next) = next
                && next.len() <= MAX_OUTPUT_BYTES
                && preserves_literals(&result, &next)
            {
                result = next;
            }
        }
        result
    }
}

/// Keep decimal numbers, version strings, paths, backticked code and visibly technical tokens
/// intact. A plain lowercase word is indistinguishable from prose without backticks.
fn preserves_literals(before: &str, after: &str) -> bool {
    fn atom(c: char) -> bool {
        c.is_ascii_alphanumeric()
            || c.is_numeric()
            || matches!(
                c,
                '_' | '-'
                    | '.'
                    | '/'
                    | ':'
                    | '+'
                    | '#'
                    | '@'
                    | '%'
                    | '％'
                    | '$'
                    | '¥'
                    | '￥'
                    | '€'
                    | '−'
                    | '－'
                    | '＋'
            )
    }
    fn protected(s: &str) -> impl Iterator<Item = &str> {
        s.split(|c| !atom(c))
            .map(|x| x.trim_end_matches(['.', ':']))
            .filter(|x| {
                x.bytes().skip(1).any(|b| b.is_ascii_uppercase())
                    || x.chars().any(char::is_numeric)
                    || x.contains([
                        '_', '/', '-', '+', '#', '@', '.', ':', '%', '％', '$', '¥', '￥', '€',
                        '−', '－', '＋',
                    ])
            })
    }
    // Grouping/decimal separators are data too: "1,200" must not become "1 200".
    fn numbers(s: &str) -> impl Iterator<Item = &str> {
        let mut iter = s.char_indices().peekable();
        std::iter::from_fn(move || {
            let (start, first) = iter.by_ref().find(|(_, c)| c.is_numeric())?;
            let mut end = start + first.len_utf8();
            while let Some(&(i, c)) = iter.peek() {
                if c.is_numeric() {
                    end = i + c.len_utf8();
                    iter.next();
                } else if matches!(c, '.' | ',' | '．' | '，' | '٫' | '٬' | '\u{2019}' | '\'')
                    && iter.clone().nth(1).is_some_and(|(_, v)| v.is_numeric())
                {
                    iter.next();
                } else {
                    break;
                }
            }
            Some(&s[start..end])
        })
    }
    fn code(s: &str) -> impl Iterator<Item = &str> {
        s.split('`').skip(1).step_by(2)
    }
    fn subsequence<'a>(
        a: impl Iterator<Item = &'a str>,
        mut b: impl Iterator<Item = &'a str>,
    ) -> bool {
        a.into_iter().all(|v| b.any(|candidate| v == candidate))
    }
    subsequence(protected(before), protected(after))
        && subsequence(numbers(before), numbers(after))
        && subsequence(code(before), code(after))
}

fn sentence_lines(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    let mut in_code = false;
    while let Some(c) = chars.next() {
        out.push(c);
        if c == '`' {
            in_code = !in_code;
        }
        if in_code || !matches!(c, '.' | '?' | '!' | '。' | '？' | '！') {
            continue;
        }
        // Consume the end punctuation and its closing quotes as one boundary. Leave
        // ASCII periods inside numbers, identifiers and URLs alone.
        let mut wide = !c.is_ascii();
        while let Some(end) = chars.next_if(|c| matches!(c, '.' | '!' | '?' | '。' | '！' | '？'))
        {
            wide |= !end.is_ascii();
            out.push(end);
        }
        while let Some(quote) = chars.next_if(|c| {
            matches!(
                c,
                '」' | '』' | '”' | '’' | '"' | '\'' | ')' | '）' | ']' | '】'
            )
        }) {
            out.push(quote);
        }
        if !wide && !chars.peek().is_some_and(|c| c.is_whitespace()) {
            continue;
        }
        while chars.peek().is_some_and(|c| matches!(c, ' ' | '\t')) {
            chars.next();
        }
        if chars.peek().is_some_and(|c| !matches!(c, '\n' | '\r')) {
            out.push('\n');
        }
    }
    out
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Target {
    Mode(u64),
    App(String),
}

impl Target {
    /// App assignments are only editable when the owner has enabled app profiles.
    pub fn style(&self, s: &Settings) -> Option<DictationStyle> {
        match self {
            Self::Mode(id) => s
                .dictation_modes
                .entries
                .iter()
                .find(|m| m.id == *id && !m.development_prompt)
                .map(|m| m.style),
            Self::App(id) => s.dictation_style(id),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Assignments {
    modes: BTreeMap<u64, Recipe>,
    apps: BTreeMap<String, Recipe>,
}

impl Assignments {
    pub fn mode(&self, id: u64) -> Recipe {
        self.modes.get(&id).copied().unwrap_or_default()
    }
    pub fn app(&self, id: &str) -> Recipe {
        self.apps.get(id).copied().unwrap_or_default()
    }
    pub fn get(&self, target: &Target) -> Recipe {
        match target {
            Target::Mode(id) => self.mode(*id),
            Target::App(id) => self.app(id),
        }
    }

    pub fn set(&mut self, target: &Target, recipe: Recipe) {
        match target {
            Target::Mode(id) => {
                if recipe.empty() {
                    self.modes.remove(id);
                } else {
                    self.modes.insert(*id, recipe);
                }
            }
            Target::App(id) => {
                if recipe.empty() {
                    self.apps.remove(id);
                } else {
                    self.apps.insert(id.clone(), recipe);
                }
            }
        }
    }
}

impl Settings {
    /// Removal drops the assignment too. Merely switching profiles off keeps the configuration.
    pub fn prune_output_rules(&mut self) {
        self.output_rules
            .modes
            .retain(|id, r| !r.empty() && self.dictation_modes.entries.iter().any(|m| m.id == *id));
        self.output_rules.apps.retain(|id, r| {
            !r.empty() && self.dictation_profiles.iter().any(|p| p.bundle_id == *id)
        });
    }

    pub(crate) fn valid_output_rules(&self) -> bool {
        self.output_rules
            .modes
            .iter()
            .all(|(id, r)| !r.empty() && self.dictation_modes.entries.iter().any(|m| m.id == *id))
            && self.output_rules.apps.iter().all(|(id, r)| {
                !r.empty() && self.dictation_profiles.iter().any(|p| p.bundle_id == *id)
            })
    }
}

/// A malformed recipe must not reset unrelated settings, including privacy choices.
pub(crate) fn decode<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Assignments, D::Error> {
    let v = serde_json::Value::deserialize(d)?;
    Ok(serde_json::from_value(v).unwrap_or_default())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::{AppDictationProfile, DictionaryScope};

    fn entry(reading: &str, written: &str) -> DictionaryEntry {
        DictionaryEntry {
            id: "0".into(),
            written: written.into(),
            readings: vec![reading.into()],
            scope: DictionaryScope::Both,
        }
    }

    #[test]
    fn order_is_meaningful_and_matches_both_languages() {
        let mut r =
            Recipe::try_from(vec![Step::Dictionary, Step::Style, Step::SentenceLines]).unwrap();
        let raw = "えっと、まーまーです。次に進む";
        let dict = [entry("まーまー", "Murmur")];
        assert_eq!(
            r.run(raw, Language::Ja, DictationStyle::Polished, &dict),
            "Murmurです。\n次に進む。"
        );
        r.move_up(2);
        assert_eq!(
            r.run(raw, Language::Ja, DictationStyle::Polished, &dict),
            "Murmurです。次に進む。"
        );
        r.remove(0);
        assert!(!r.append(Step::Style));
        r.move_up(1);
        assert_eq!(
            r.run(
                "um, check this. then ship v1.5",
                Language::En,
                DictationStyle::Polished,
                &[]
            ),
            "Check this.\nThen ship v1.5."
        );
        assert!(Recipe::try_from(vec![Step::Style, Step::Style]).is_err());
    }

    #[test]
    fn protected_tokens_and_literal_code_survive_rewrites_and_breaks() {
        let r = Recipe::try_from(Step::ALL.to_vec()).unwrap();
        for word in [
            "snake_case",
            "getURL",
            "/tmp/a.b",
            "3.1415",
            "123",
            "v1.5",
            "HTTP",
        ] {
            let result = r.run(
                word,
                Language::En,
                DictationStyle::Polished,
                &[entry(word, "wrong")],
            );
            assert!(result.contains(word), "protected token: {word}");
        }
        assert_eq!(
            r.run(
                "`foo  foo. bar`。次",
                Language::Ja,
                DictationStyle::Plain,
                &[]
            ),
            "`foo  foo. bar`。\n次"
        );
        assert_eq!(
            sentence_lines("v0.4.1. next!\nもう一文。🙂"),
            "v0.4.1.\nnext!\nもう一文。\n🙂"
        );
    }

    #[test]
    fn scoped_replacements_preserve_numeric_spelling_and_unquoted_dotfiles() {
        let rule = Recipe::try_from(vec![Step::Dictionary, Step::SentenceLines]).unwrap();
        for (before, reading, wrong) in [
            ("1,234", "1,234", "1 234"),
            ("１２３", "１２３", "例"),
            (".env", "env", "環境"),
            ("２．５", "２．５", "２ ５"),
            ("−３％", "−３％", "３"),
        ] {
            assert_eq!(
                rule.run(
                    before,
                    Language::Ja,
                    DictationStyle::Plain,
                    &[entry(reading, wrong)]
                ),
                before
            );
        }
        assert_eq!(
            rule.run(
                "「終了。」次の議題です。『質問！？』詳細。",
                Language::Ja,
                DictationStyle::Plain,
                &[]
            ),
            "「終了。」\n次の議題です。\n『質問！？』\n詳細。"
        );
        assert_eq!(
            rule.run(
                "Done!” Next is v1.2.3.",
                Language::En,
                DictationStyle::Plain,
                &[]
            ),
            "Done!”\nNext is v1.2.3."
        );
    }

    #[test]
    fn oversized_output_is_not_partially_applied_or_truncated() {
        let r = Recipe::try_from(vec![Step::Dictionary]).unwrap();
        let raw = "あ".repeat(2000);
        let dict = [entry("あ", &"x".repeat(512))];
        assert_eq!(r.run(&raw, Language::Ja, DictationStyle::Plain, &dict), raw);
        let long = "あ".repeat(MAX_INPUT_BYTES / 3 + 1);
        assert_eq!(
            r.run(
                &long,
                Language::Ja,
                DictationStyle::Plain,
                &[entry("あ", "z")]
            ),
            long
        );
    }

    #[test]
    fn legacy_malformed_and_roundtrip_do_not_overwrite_other_settings() {
        let mut s =
            Settings::migrate(r#"{"auto_paste":false,"output_rules":{"modes":{"1":["unknown"]}}}"#)
                .unwrap();
        assert!(!s.auto_paste);
        assert_eq!(s.output_rules, Assignments::default());
        let r = Recipe::try_from(vec![Step::Style]).unwrap();
        s.dictation_profiles.push(AppDictationProfile {
            bundle_id: "org.example.Editor".into(),
            style: DictationStyle::Plain,
        });
        let app = Target::App("org.example.Editor".into());
        s.output_rules.set(&app, r);
        assert!(s.validate().is_ok());
        assert_eq!(app.style(&s), None);
        s.dictation_profiles_enabled = true;
        let loaded = Settings::migrate(&serde_json::to_string(&s).unwrap()).unwrap();
        assert_eq!(loaded.output_rules, s.output_rules);
        assert_eq!(app.style(&loaded), Some(DictationStyle::Plain));
        s.dictation_profiles.clear();
        s.prune_output_rules();
        assert!(s.output_rules.get(&app).empty());
    }
}
