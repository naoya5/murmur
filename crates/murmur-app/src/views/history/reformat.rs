//! Explicit, session-local history previews. Only a button press formats text. The draft
//! neither persists a result nor retains text after its page, source or mode goes away.

use std::sync::{
    Arc, Mutex,
    atomic::{AtomicU64, Ordering},
};

use murmur_core::Language;
use murmur_core::refine::{RefineKind, RefineStatus, TRANSLATE_TO};
use murmur_core::settings::{DictationStyle, Settings};
use murmur_core::text::{self as rules, FormatOptions};
use murmur_runtime::adapters::store::{TranscriptRow, TranscriptStatus};
use rune::{El, col, row, text};

use crate::i18n::HistoryReformatText;
use crate::main_window::Main;
use crate::theme::{Tokens, radius, space, text as ty};
use crate::{ui, views};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Choice {
    Builtin(DictationStyle),
    Named(u64),
    ManualSite(u64),
}

impl Default for Choice {
    fn default() -> Self {
        Self::Builtin(DictationStyle::Polished)
    }
}

impl Choice {
    pub(crate) fn resolve(self, settings: &Settings) -> Option<DictationStyle> {
        match self {
            Self::Builtin(style) => Some(style),
            Self::ManualSite(id) => settings.manual_sites.style(id),
            Self::Named(id) => settings
                .dictation_modes
                .entries
                .iter()
                .find(|mode| mode.id == id)
                .map(|mode| mode.style),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Origin {
    Raw,
    BeforeModel,
    Saved,
}

impl Origin {
    fn label(self, words: &HistoryReformatText) -> &'static str {
        match self {
            Self::Raw => words.raw,
            Self::BeforeModel => words.pre_refine,
            Self::Saved => words.delivered,
        }
    }
}

// Don't guess a missing language: the chosen rules depend on it. A successful translation's
// *delivered* text, unlike its raw/before-model input, is in TRANSLATE_TO.
fn source(row: &TranscriptRow) -> Option<(Origin, Language, &str)> {
    if row.status != TranscriptStatus::Ok {
        return None;
    }
    let nonblank = |s: &&str| !s.trim().is_empty();
    if let Some(raw) = row.raw_text.as_deref().filter(nonblank) {
        return Some((Origin::Raw, row.language?, raw));
    }
    if let Some(before) = row.pre_refine_text.as_deref().filter(nonblank) {
        return Some((Origin::BeforeModel, row.language?, before));
    }
    let result = row.text.as_deref().filter(nonblank)?;
    let lang = if row.refine_kind == Some(RefineKind::Translate)
        && row.refine_status == Some(RefineStatus::Ok)
    {
        TRANSLATE_TO
    } else {
        row.language?
    };
    Some((Origin::Saved, lang, result))
}

pub(crate) fn eligible(row: &TranscriptRow, settings: &Settings) -> bool {
    settings.history_reformat_enabled
        && row.created_at_ms >= views::quick_history::cutoff(settings.history_retention)
        && source(row).is_some()
}

/// No Debug/serialization: these are private transcripts, not diagnostics.
pub(crate) struct Preview {
    pub(crate) id: String,
    pub(crate) choice: Choice,
    style: DictationStyle,
    from: Origin,
    language: Language,
    before: String,
    after: String,
    before_pages: Vec<usize>,
    after_pages: Vec<usize>,
}

impl Preview {
    pub(crate) fn build(row: &TranscriptRow, settings: &Settings, choice: Choice) -> Option<Self> {
        if !eligible(row, settings) {
            return None;
        }
        let (from, language, before) = source(row)?;
        let style = choice.resolve(settings)?;
        let (remove_fillers, add_final_punctuation) = style.formatting();
        // This is a style comparison, not a new transcription. Don't apply today's dictionary
        // to yesterday's text, rerun translation/cleanup, or try to restore already-lost words.
        let after = rules::format(
            before,
            language,
            &FormatOptions {
                remove_fillers,
                add_final_punctuation,
                apply_dictionary: false,
            },
            &[],
        );
        let before_pages = pages(before);
        let after_pages = pages(&after);
        Some(Self {
            before_pages,
            after_pages,
            id: row.id.clone(),
            choice,
            style,
            from,
            language,
            before: before.to_owned(),
            after,
        })
    }

    pub(crate) fn matches(&self, row: &TranscriptRow, settings: &Settings) -> bool {
        self.id == row.id
            && eligible(row, settings)
            && self.choice.resolve(settings) == Some(self.style)
            && source(row) == Some((self.from, self.language, self.before.as_str()))
    }

    pub(crate) fn output(&self) -> Option<&str> {
        (!self.after.trim().is_empty()).then_some(self.after.as_str())
    }
}

// Keep the visible Rune tree bounded even when a retained dictation is many pages long.
// Compute UTF-8 boundaries once, on the worker that formats the text.
const PAGE_CHARS: usize = 480;
fn pages(text: &str) -> Vec<usize> {
    text.char_indices()
        .step_by(PAGE_CHARS)
        .map(|(offset, _)| offset)
        .collect()
}
fn page<'a>(text: &'a str, offsets: &[usize], n: usize) -> &'a str {
    offsets
        .get(n)
        .map(|start| &text[*start..offsets.get(n + 1).copied().unwrap_or(text.len())])
        .unwrap_or("")
}

// UI actions issue/invalidate without ever waiting for pasteboard I/O. Workers serialize
// the final check + write so an older press cannot land after a newer successful write.
#[derive(Default)]
struct CopyGate {
    generation: AtomicU64,
    write: Mutex<()>,
}

#[derive(Clone)]
pub(crate) struct CopyPermit {
    gate: Arc<CopyGate>,
    generation: u64,
}

impl CopyPermit {
    pub(crate) fn current(&self) -> bool {
        self.gate.generation.load(Ordering::SeqCst) == self.generation
    }

    pub(crate) fn serialized<T>(&self, action: impl FnOnce() -> T) -> Option<T> {
        let _writer = self.gate.write.lock().ok()?;
        self.current().then(action)
    }
}

#[derive(Default)]
pub(crate) struct Draft {
    generation: u64,
    copy_gate: Arc<CopyGate>,
    picker_open: bool,
    page: usize,
    selected: Option<(String, Choice)>,
    pub(crate) preview: Option<Arc<Preview>>,
}

impl Draft {
    pub(crate) fn is_open(&self, id: &str) -> bool {
        self.selected.as_ref().is_some_and(|s| s.0 == id)
    }
    pub(crate) fn copy_permit(&self) -> CopyPermit {
        CopyPermit {
            generation: self
                .copy_gate
                .generation
                .fetch_add(1, Ordering::SeqCst)
                .wrapping_add(1),
            gate: Arc::clone(&self.copy_gate),
        }
    }
    pub(crate) fn close(&mut self) {
        self.copy_gate.generation.fetch_add(1, Ordering::SeqCst);
        self.generation = self.generation.wrapping_add(1);
        self.picker_open = false;
        self.page = 0;
        self.selected = None;
        self.preview = None;
    }
    pub(crate) fn start(&mut self, id: &str, choice: Choice) -> u64 {
        self.close();
        self.selected = Some((id.to_owned(), choice));
        self.generation
    }
    pub(crate) fn accepts(&self, ticket: u64) -> bool {
        self.generation == ticket && self.selected.is_some()
    }
    pub(crate) fn reconcile(&mut self, page: Option<&views::HistoryPage>, settings: &Settings) {
        let Some((id, choice)) = &self.selected else {
            return;
        };
        let valid = page
            .and_then(|p| p.items.iter().find(|r| r.id == *id))
            .is_some_and(|r| {
                eligible(r, settings)
                    && choice.resolve(settings).is_some()
                    && self.preview.as_ref().is_none_or(|p| p.matches(r, settings))
            });
        if !valid {
            self.close();
        }
    }
}

pub(super) fn view(main: &Main, t: Tokens, entry: &TranscriptRow) -> El {
    let strings = main.t();
    let words = strings.history_reformat();
    let draft = &main.history.reformat;
    let mut card = col()
        .key("hist-reformat-panel")
        .w_full()
        .padding(space::S2)
        .gap(space::S2)
        .radius(radius::SM)
        .fill(t.well)
        .child(text(words.hint).font(ty::SMALL).color(t.ink2).wrap());
    let labels = strings.profiles().styles;
    let mut choices = Vec::new();
    let mut options = Vec::new();
    for (i, style) in [
        DictationStyle::Plain,
        DictationStyle::Casual,
        DictationStyle::Polished,
    ]
    .into_iter()
    .enumerate()
    {
        choices.push(Choice::Builtin(style));
        options.push((format!("history-style-{i}"), labels[i].to_owned()));
    }
    for mode in &main.settings().dictation_modes.entries {
        choices.push(Choice::Named(mode.id));
        options.push((
            format!("history-mode-{}", mode.id),
            format!("{} · {}", mode.name, labels[mode.style as usize]),
        ));
    }
    for site in main.settings().manual_sites.entries() {
        choices.push(Choice::ManualSite(site.id));
        options.push((
            format!("history-site-{}", site.id),
            format!(
                "{}: {} · {}",
                strings.manual_site().prefix,
                site.host,
                labels[site.style as usize]
            ),
        ));
    }
    let selected = choices
        .iter()
        .position(|choice| draft.selected.as_ref().is_some_and(|s| s.1 == *choice))
        .unwrap_or(0);
    let id = entry.id.clone();
    card = card.child(ui::select(
        t,
        "hist-reformat-modes".to_owned(),
        strings.profiles().style,
        &options,
        selected,
        draft.picker_open,
        false,
        |m: &mut Main| m.history.reformat.picker_open = !m.history.reformat.picker_open,
        move |m: &mut Main, i| {
            if let Some(choice) = choices.get(i) {
                m.start_reformat(&id, *choice);
            }
        },
    ));
    let Some(p) = &draft.preview else {
        return card.child(text(strings.common.loading).color(t.ink2));
    };
    if !p.matches(entry, main.settings()) {
        return card.child(text(words.unavailable).color(t.ink2));
    }
    if matches!(p.choice, Choice::ManualSite(_)) {
        card = card.child(ui::hint(t, strings.manual_site().manual));
    }
    let section = |key: &str, label: &str, body: &str| {
        col()
            .key(key.to_owned())
            .gap(space::S1)
            .child(text(label.to_owned()).font(ty::CAPTION).color(t.ink2))
            .child(text(body.to_owned()).font(ty::BODY).color(t.ink).wrap())
    };
    let preview = Arc::clone(p);
    let n = draft.page;
    let count = p.before_pages.len().max(p.after_pages.len());
    card = card
        .child(section(
            "hist-reformat-source",
            p.from.label(&words),
            page(&p.before, &p.before_pages, n),
        ))
        .child(section(
            "hist-reformat-result",
            words.result,
            if p.output().is_none() {
                words.empty
            } else {
                page(&p.after, &p.after_pages, n)
            },
        ));
    if count > 1 {
        card = card.child(
            row()
                .key("hist-reformat-pages")
                .gap(space::S2)
                .child(ui::button(
                    t,
                    "hist-reformat-prev",
                    strings.common.back,
                    false,
                    n == 0,
                    |m: &mut Main| {
                        m.history.reformat.page = m.history.reformat.page.saturating_sub(1);
                    },
                ))
                .child(
                    text(format!("{} / {}", n + 1, count))
                        .font(ty::SMALL)
                        .color(t.ink2),
                )
                .child(ui::button(
                    t,
                    "hist-reformat-next",
                    strings.common.next,
                    false,
                    n + 1 >= count,
                    move |m: &mut Main| {
                        m.history.reformat.page = (m.history.reformat.page + 1).min(count - 1);
                    },
                )),
        );
    }
    card.child(ui::button(
        t,
        "hist-reformat-copy",
        words.copy,
        true,
        p.output().is_none(),
        move |m: &mut Main| m.copy_history_reformat(Arc::clone(&preview)),
    ))
}
