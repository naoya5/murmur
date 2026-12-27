//! Dictionary: the words Murmur should write your way.
//!
//! A port of `src/views/Dictionary.tsx`. An entry is a written form, the readings that sound like
//! it and the language it applies to; the settings file holds them, so adding one saves through
//! `settings_apply` exactly as a toggle does. The fields are `rune-kit`'s `TextInput`, which runs a
//! real IME composition session, so クロードコード can be typed into them.
//!
//! One addition over the React screen: a filter field over the list, which the phase brief asked
//! for.

mod packs;

use murmur_core::Language;
use murmur_core::settings::{DictionaryEntry, DictionaryScope};
use rune::{El, ScrollSpec, TextEdit, col, el, row, text};
use rune_kit::TextInput;

use crate::main_window::{ConfirmAction, Main};
use crate::theme::{Tokens, Tone, radius, space, text as type_};
use crate::ui::{self, Confirm};

/// An entry being written.
pub struct Draft {
    /// The entry being edited, or `None` for a new one.
    pub id: Option<String>,
    pub written: TextEdit,
    /// What is typed into the reading field, before Return adds it.
    pub reading: TextEdit,
    pub readings: Vec<String>,
    pub scope: DictionaryScope,
}

impl Default for Draft {
    fn default() -> Draft {
        Draft {
            id: None,
            written: TextEdit::new(""),
            reading: TextEdit::new(""),
            readings: Vec::new(),
            scope: DictionaryScope::Both,
        }
    }
}

impl Draft {
    fn of(entry: &DictionaryEntry) -> Draft {
        Draft {
            id: Some(entry.id.clone()),
            written: TextEdit::new(entry.written.clone()),
            reading: TextEdit::new(""),
            readings: entry.readings.clone(),
            scope: entry.scope,
        }
    }
}

/// The dictionary screen's own state. The draft is always here, open or not, so a field can bind
/// to it without a fallback.
#[derive(Default)]
pub struct State {
    pub draft: Draft,
    packs: packs::State,
    /// Whether the form is on screen.
    pub open: bool,
    /// A user started explicit correction from a dictation row. No row text is copied.
    correction: bool,
    /// Why the form refused to save.
    pub error: Option<String>,
    /// The list's filter.
    pub filter: TextEdit,
    /// Counts the entries added in this session, so their ids differ within one millisecond.
    created: u64,
}

impl State {
    pub(crate) fn dismiss_pack(&mut self) {
        self.packs.close();
    }

    /// Opens the form for a new entry.
    pub fn start_new(&mut self) {
        self.correction = false;
        self.draft = Draft::default();
        self.open = true;
        self.error = None;
    }

    /// Opens an empty draft for a manual correction. Never replaces an unsaved form.
    pub fn start_correction(&mut self, language: Language) {
        if self.open {
            return;
        }
        self.start_new();
        self.correction = true;
        self.draft.scope = match language {
            Language::Ja => DictionaryScope::Ja,
            Language::En => DictionaryScope::En,
        };
    }

    /// Opens the form on an existing entry.
    pub fn start_edit(&mut self, entry: &DictionaryEntry) {
        self.correction = false;
        self.draft = Draft::of(entry);
        self.open = true;
        self.error = None;
    }

    /// Closes the form, and empties it: a save or a cancel both leave nothing typed behind.
    pub fn cancel(&mut self) {
        self.correction = false;
        self.open = false;
        self.error = None;
        self.draft = Draft::default();
    }

    /// Moves what is typed in the reading field into the entry's readings.
    pub fn add_reading(&mut self) {
        let value = self.draft.reading.text.trim().to_owned();
        if !value.is_empty() && !self.draft.readings.contains(&value) {
            self.draft.readings.push(value);
        }
        self.draft.reading = TextEdit::new("");
    }

    /// Drops one reading.
    pub fn remove_reading(&mut self, reading: &str) {
        self.draft.readings.retain(|value| value != reading);
    }

    /// An id for a new entry, unique within the process and the millisecond.
    pub fn next_id(&mut self) -> String {
        self.created = self.created.wrapping_add(1);
        let millis = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|elapsed| elapsed.as_millis())
            .unwrap_or(0);
        format!("{millis:x}-{}", self.created)
    }

    /// The filter's text, lower-cased for a case-insensitive match.
    pub fn filter_text(&self) -> String {
        self.filter.text.trim().to_lowercase()
    }
}

/// The Dictionary screen.
pub fn view(main: &Main, t: Tokens) -> El {
    let s = main.t();
    let kit = main.kit();
    let mut screen = col()
        .key("screen-dictionary")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .gap(space::S3)
        .child(ui::view_header(
            t,
            s.dictionary.title.to_owned(),
            Some(
                row()
                    .key("dictionary-actions")
                    .gap(space::S2)
                    .child(
                        el().key("dictionary-search").w(200.0).child(
                            TextInput::new(&main.dictionary.filter)
                                .label(s.history.search)
                                .placeholder(s.history.search)
                                .width(Some(200.0))
                                .clear_button()
                                .on_edit(|main: &mut Main| &mut main.dictionary.filter)
                                .build(&kit),
                        ),
                    )
                    .child(ui::button(
                        t,
                        "dictionary-add",
                        s.dictionary.add_entry,
                        true,
                        main.dictionary.open,
                        |main: &mut Main| main.dictionary.start_new(),
                    )),
            ),
        ))
        .child(ui::lead(t, s.dictionary.explain.to_owned()))
        .child(packs::view(main, t));
    if main.dictionary.open {
        screen = screen.child(form(t, main));
    }
    let filter = main.dictionary.filter_text();
    let entries: Vec<&DictionaryEntry> = main
        .settings()
        .dictionary
        .iter()
        .filter(|entry| {
            filter.is_empty()
                || entry.written.to_lowercase().contains(&filter)
                || entry
                    .readings
                    .iter()
                    .any(|reading| reading.to_lowercase().contains(&filter))
        })
        .collect();
    if entries.is_empty() && !main.dictionary.open {
        return screen.child(ui::padded_panel(t).child(if filter.is_empty() {
            ui::empty_state(
                t,
                s.dictionary.empty_title.to_owned(),
                Some(s.dictionary.empty_body),
            )
        } else {
            ui::empty_state(
                t,
                s.history.no_match.to_owned(),
                Some(s.history.no_match_body),
            )
        }));
    }
    if entries.is_empty() {
        return screen;
    }
    let mut list = ui::panel(t);
    for (index, entry) in entries.iter().enumerate() {
        if index > 0 {
            list = list.child(
                el().key(format!("dictionary-separator-{index}"))
                    .w_full()
                    .h(1.0)
                    .ml(space::S3)
                    .mr(space::S3)
                    .fill(t.hairline)
                    .a11y_hidden(),
            );
        }
        list = list.child(entry_row(t, main, entry, index));
    }
    screen.child(
        col()
            .key("dictionary-list-viewport")
            .w_full()
            .grow(1.0)
            .min_h(0.0)
            .scroll(ScrollSpec::default())
            .child(list),
    )
}

/// One saved entry.
fn entry_row(t: Tokens, main: &Main, entry: &DictionaryEntry, index: usize) -> El {
    let s = main.t();
    let scope = match entry.scope {
        DictionaryScope::Ja => s.common.japanese,
        DictionaryScope::En => s.common.english,
        DictionaryScope::Both => s.common.both,
    };
    let mut chips = row().key("dictionary-chips").gap(space::S1);
    for (chip_index, reading) in entry.readings.iter().enumerate() {
        chips = chips.child(ui::badge(
            t,
            format!("dictionary-reading-{index}-{chip_index}"),
            reading.clone(),
            Tone::Default,
        ));
    }
    let mut body = col()
        .key("dictionary-body")
        .gap(space::S1)
        .min_w(0.0)
        .grow(1.0)
        .child(
            text(entry.written.clone())
                .key("dictionary-row-written")
                .font(type_::BODY_STRONG)
                .color(t.ink),
        );
    if !entry.readings.is_empty() {
        body = body.child(chips);
    }
    let edit = entry.clone();
    let remove = entry.clone();
    col()
        .key(format!("dictionary-row-{index}"))
        .w_full()
        .padding(space::S3)
        .child(
            row()
                .key("dictionary-line")
                .w_full()
                .items_center()
                .gap(space::S3)
                .child(body)
                .child(
                    row()
                        .key("dictionary-controls")
                        .items_center()
                        .gap(space::S2)
                        .child(ui::badge(
                            t,
                            format!("dictionary-scope-{index}"),
                            scope,
                            Tone::Default,
                        ))
                        .child(ui::icon_button(
                            t,
                            format!("dictionary-edit-{index}"),
                            "✎",
                            s.common.edit,
                            main.dictionary.open,
                            move |main: &mut Main| main.dictionary.start_edit(&edit),
                        ))
                        .child(ui::icon_button(
                            t,
                            format!("dictionary-delete-{index}"),
                            "⌫",
                            s.common.delete,
                            false,
                            move |main: &mut Main| {
                                let overlay = Confirm {
                                    key: "confirm-delete-word",
                                    title: main.t().dictionary_delete_title(&remove.written),
                                    body: main.t().dictionary.delete_body.to_owned(),
                                    confirm_label: main.t().common.delete.to_owned(),
                                    cancel_label: main.t().common.cancel.to_owned(),
                                    destructive: true,
                                };
                                main.ask(
                                    overlay,
                                    ConfirmAction::DeleteDictionary(remove.id.clone()),
                                );
                            },
                        )),
                ),
        )
}

/// The entry form: written form, readings and scope.
fn form(t: Tokens, main: &Main) -> El {
    let s = main.t();
    let kit = main.kit();
    let words = s.dictionary;
    let correcting = main.dictionary.correction;
    let written_label = if correcting {
        words.correction_written
    } else {
        words.written
    };
    let reading_label = if correcting {
        words.correction_reading
    } else {
        words.readings
    };
    let written = TextInput::new(&main.dictionary.draft.written)
        .label(written_label)
        .placeholder(s.dictionary.written_placeholder)
        .width(None)
        .invalid(main.dictionary.error.is_some())
        .on_edit(|main: &mut Main| &mut main.dictionary.draft.written)
        .on_change(|main: &mut Main, _| main.dictionary.error = None)
        .build(&kit);
    let reading = TextInput::new(&main.dictionary.draft.reading)
        .label(reading_label)
        .placeholder(s.dictionary.readings_placeholder)
        .width(None)
        .on_edit(|main: &mut Main| &mut main.dictionary.draft.reading)
        .on_change(|main: &mut Main, _| main.dictionary.error = None)
        .on_submit(|main: &mut Main, _tx| main.dictionary.add_reading())
        .build(&kit);
    let mut card = ui::padded_panel(t);
    if correcting {
        card = card.child(ui::hint(t, words.correction_hint.to_owned()));
    }
    card = card
        .child(
            text(written_label.to_owned())
                .key("form-written-label")
                .font(type_::SMALL)
                .color(t.ink2),
        )
        .child(el().key("dictionary-written").w_full().child(written));
    if !main.dictionary.draft.readings.is_empty() {
        let mut chips = row().key("form-readings").gap(space::S1).items_center();
        for (index, value) in main.dictionary.draft.readings.iter().enumerate() {
            let remove = value.clone();
            chips = chips.child(
                row()
                    .key(format!("form-reading-{index}"))
                    .items_center()
                    .gap(space::S1)
                    .padding(space::S1)
                    .radius(radius::FULL)
                    .fill(t.fill)
                    .border(1.0, t.hairline)
                    .child(
                        text(value.clone())
                            .key("value")
                            .font(type_::NUMERIC_SMALL)
                            .color(t.ink2),
                    )
                    .child(ui::icon_button(
                        t,
                        format!("form-reading-remove-{index}"),
                        "×",
                        format!("{}: {value}", s.common.delete),
                        false,
                        move |main: &mut Main| main.dictionary.remove_reading(&remove),
                    )),
            );
        }
        card = card.child(chips);
    }
    card = card
        .child(
            text(reading_label.to_owned())
                .key("form-readings-label")
                .font(type_::SMALL)
                .color(t.ink2),
        )
        .child(el().key("dictionary-reading").w_full().child(reading))
        .child(ui::hint(t, s.dictionary.readings_hint.to_owned()))
        .child(
            row()
                .key("form-scope")
                .items_center()
                .gap(space::S3)
                .child(
                    text(s.dictionary.scope.to_owned())
                        .key("form-scope-label")
                        .font(type_::SMALL)
                        .color(t.ink2),
                )
                .child(ui::segmented(
                    t,
                    "dictionary-scope",
                    s.dictionary.scope,
                    &[s.common.japanese, s.common.english, s.common.both],
                    scope_index(main.dictionary.draft.scope),
                    false,
                    |main: &mut Main, index| {
                        main.dictionary.draft.scope = scope_of(index);
                        main.dictionary.error = None;
                    },
                )),
        );
    if let Some(error) = &main.dictionary.error {
        card = card.child(ui::error_text(t, error.clone()));
    }
    card.child(
        row()
            .key("form-actions")
            .w_full()
            .justify_end()
            .gap(space::S2)
            .child(ui::button(
                t,
                "form-cancel",
                s.common.cancel,
                false,
                false,
                |main: &mut Main| main.dictionary.cancel(),
            ))
            .child(ui::button(
                t,
                "form-save",
                s.common.save,
                true,
                false,
                save_entry,
            )),
    )
}

/// Saves the draft: a new entry is appended, an edited one keeps its id.
fn save_entry(main: &mut Main) {
    let written = main.dictionary.draft.written.text.trim().to_owned();
    if written.is_empty() {
        let sentence = main.t().dictionary.need_written;
        main.dictionary.error = Some(sentence.to_owned());
        return;
    }
    let correcting = main.dictionary.correction;
    if correcting {
        let draft = &main.dictionary.draft;
        let words = main.t().dictionary;
        let mut readings = draft.readings.clone();
        let pending = draft.reading.text.trim();
        if !pending.is_empty() && !readings.iter().any(|r| r.eq_ignore_ascii_case(pending)) {
            readings.push(pending.to_owned());
        }
        if readings.is_empty() || readings.contains(&written) {
            main.dictionary.error = Some(words.correction_required.to_owned());
            return;
        }
        if correction_conflicts(
            &main.settings().dictionary,
            draft.scope,
            &written,
            &readings,
        ) {
            main.dictionary.error = Some(words.correction_conflict.to_owned());
            return;
        }
        main.dictionary.draft.readings = readings;
    }
    let id = match &main.dictionary.draft.id {
        Some(id) => id.clone(),
        None => main.dictionary.next_id(),
    };
    let entry = DictionaryEntry {
        id: id.clone(),
        written,
        readings: main.dictionary.draft.readings.clone(),
        scope: main.dictionary.draft.scope,
    };
    let mut next: Vec<DictionaryEntry> = main
        .settings()
        .dictionary
        .iter()
        .filter(|existing| existing.id != id)
        .cloned()
        .collect();
    next.push(entry);
    main.dictionary.cancel();
    main.save(move |settings| settings.dictionary = next);
    if !correcting {
        let sentence = main.t().common.saved;
        main.toast(sentence);
    }
}

/// Match the formatter's ASCII folding and implicit written-form pattern. Do not append a
/// silent losing replacement or expand an existing bilingual entry to an unintended language.
fn correction_conflicts(
    entries: &[DictionaryEntry],
    scope: DictionaryScope,
    written: &str,
    readings: &[String],
) -> bool {
    entries.iter().any(|entry| {
        [Language::Ja, Language::En]
            .into_iter()
            .any(|language| scope.includes(language) && entry.scope.includes(language))
            && entry
                .readings
                .iter()
                .chain(std::iter::once(&entry.written))
                .any(|existing| {
                    let existing = existing.trim();
                    existing.eq_ignore_ascii_case(written)
                        || readings
                            .iter()
                            .any(|candidate| candidate.eq_ignore_ascii_case(existing))
                })
    })
}

fn scope_index(scope: DictionaryScope) -> usize {
    match scope {
        DictionaryScope::Ja => 0,
        DictionaryScope::En => 1,
        DictionaryScope::Both => 2,
    }
}

fn scope_of(index: usize) -> DictionaryScope {
    match index {
        0 => DictionaryScope::Ja,
        1 => DictionaryScope::En,
        _ => DictionaryScope::Both,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_reading_is_taken_once_and_its_field_empties() {
        let mut state = State::default();
        state.start_new();
        state.draft.reading = TextEdit::new("クロードコード");
        state.add_reading();
        assert_eq!(state.draft.readings, vec!["クロードコード".to_owned()]);
        assert!(state.draft.reading.text.is_empty());
        // The same reading twice adds nothing.
        state.draft.reading = TextEdit::new("クロードコード");
        state.add_reading();
        assert_eq!(state.draft.readings.len(), 1);
    }

    #[test]
    fn correction_checks_implicit_forms_and_ascii_aliases_only_in_overlapping_scopes() {
        let entries = [DictionaryEntry {
            id: "existing".to_owned(),
            written: "Claude Code".to_owned(),
            readings: vec!["Cloud Code".to_owned()],
            scope: DictionaryScope::En,
        }];
        let explicit = ["cloud code".to_owned()];
        assert!(correction_conflicts(
            &entries,
            DictionaryScope::En,
            "Different",
            &explicit
        ));
        assert!(correction_conflicts(
            &entries,
            DictionaryScope::Both,
            "cloud code",
            &[]
        ));
        assert!(correction_conflicts(
            &entries,
            DictionaryScope::En,
            "Different",
            &["claude code".to_owned()]
        ));
        assert!(!correction_conflicts(
            &entries,
            DictionaryScope::Ja,
            "Different",
            &explicit
        ));
    }

    #[test]
    fn an_id_differs_within_one_millisecond() {
        let mut state = State::default();
        let first = state.next_id();
        let second = state.next_id();
        assert_ne!(first, second);
    }
}
