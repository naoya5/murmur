//! History: a page of dictations, with search, copy, retry and delete.
//!
//! A port of `src/views/History.tsx` and `src/views/historyPaging.ts`. A row shows when it was
//! dictated, what was delivered, and - for a cleanup or a translation - a badge and a way to see
//! and copy the text behind it (`pre_refine_text`, the Japanese of a translation). A failed or
//! recovered row offers Retry, which transcribes its kept audio again.
//!
//! G7: the transcript is drawn into the view and nowhere else. Nothing here logs it, and the rows
//! it holds are `murmur_runtime`'s redacting type.

pub(crate) mod reformat;

use std::collections::HashSet;

use murmur_core::refine::{RefineKind, RefineStatus};
use murmur_runtime::adapters::store::{TranscriptRow, TranscriptStatus};
use rune::{El, TextEdit, col, el, row, text};
use rune_kit::TextInput;

use crate::format::format_when;
use crate::main_window::{ConfirmAction, Main, Tab};
use crate::theme::{Tokens, Tone, radius, space, text as type_};
use crate::ui::{self, Confirm};

/// The history screen's own state.
#[derive(Default)]
pub struct State {
    /// The search field: typed text, caret and composition all live here.
    pub query: TextEdit,
    /// The query the page on screen was read with.
    pub applied: String,
    /// The first row of the page.
    pub offset: u32,
    /// The rows whose long text is open.
    pub expanded: HashSet<String>,
    /// The rows whose text before cleanup or translation is open.
    pub show_before: HashSet<String>,
    /// The privacy switch has at most one explicit disk write in flight.
    pub(crate) reformat_saving: bool,
    /// One explicitly opened, read-only reformat preview. Never persisted.
    pub(crate) reformat: reformat::Draft,
    /// The row a retry is running for.
    pub retrying: Option<String>,
    /// Why the last retry failed.
    pub retry_error: Option<String>,
}

impl State {
    /// What the next read of the page asks for.
    pub fn page_request(&self) -> crate::views::PageRequest {
        crate::views::PageRequest {
            query: self.applied.clone(),
            offset: self.offset,
        }
    }

    /// Takes the search field's text as the query and goes back to the first page.
    pub fn apply_search(&mut self) {
        self.applied = self.query.text.clone();
        self.offset = 0;
        self.reformat.close();
    }

    /// Records why a retry failed.
    pub fn set_retry_error(&mut self, message: String) {
        self.retry_error = Some(message);
    }

    /// Whether a row's text before the model step is open.
    fn shows_before(&self, row: &TranscriptRow) -> bool {
        self.show_before.contains(&row.id)
    }
}

fn submit_search(main: &mut Main) {
    main.history.apply_search();
    main.refresh();
}

/// The History screen.
pub fn view(main: &Main, t: Tokens) -> El {
    let s = main.t();
    let mut kit = main.kit();
    kit.c.bg_base = t.well;
    let state = &main.history;
    let search = TextInput::new(&state.query)
        .label(s.desktop().search_prompt)
        .placeholder(s.desktop().search_prompt)
        .width(None)
        .clear_button()
        .on_edit(|main: &mut Main| &mut main.history.query)
        .on_submit(|main: &mut Main, _tx| submit_search(main))
        .build(&kit);
    let total = main
        .snapshot()
        .and_then(|snapshot| snapshot.history.as_ref())
        .map(|page| page.total)
        .unwrap_or(0);
    let searching = !state.applied.trim().is_empty();
    let clear = ui::button(
        t,
        "history-clear",
        s.history.clear_all,
        false,
        total == 0 && !searching,
        |main: &mut Main| {
            main.ask(
                Confirm {
                    key: "confirm-clear-history",
                    title: main.t().history.clear_title.to_owned(),
                    body: main.t().history.clear_body.to_owned(),
                    confirm_label: main.t().history.clear_confirm.to_owned(),
                    cancel_label: main.t().common.cancel.to_owned(),
                    destructive: true,
                },
                ConfirmAction::ClearHistory,
            );
        },
    );
    let mut screen = col()
        .key("screen-history")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .gap(space::S3)
        .child(ui::view_header(t, s.history.title.to_owned(), Some(clear)))
        .child(
            row()
                .key("history-actions")
                .w_full()
                .gap(space::S2)
                .items_center()
                .child(
                    el().key("history-search")
                        .grow(1.0)
                        .min_w(0.0)
                        .radius(radius::SM)
                        .border(1.0, t.hairline)
                        .child(search),
                )
                .child(ui::button(
                    t,
                    "history-search-submit",
                    s.desktop().search_action,
                    false,
                    state.query.text.trim() == state.applied.trim(),
                    submit_search,
                )),
        );
    let Some(snapshot) = main.snapshot() else {
        return screen.child(loading(t, s.common.loading));
    };
    if let Some(error) = &snapshot.error {
        return screen.child(
            ui::padded_panel(t)
                .child(
                    text(s.history.load_error.to_owned())
                        .key("history-error")
                        .font(type_::BODY)
                        .color(t.ink2),
                )
                .child(
                    text(error.clone())
                        .key("history-error-detail")
                        .font(type_::SMALL)
                        .color(t.ink3)
                        .selectable(true),
                ),
        );
    }
    let Some(page) = &snapshot.history else {
        return screen.child(loading(t, s.common.loading));
    };
    if page.total == 0 {
        return screen.child(ui::padded_panel(t).child(if searching {
            ui::empty_state(
                t,
                s.history.no_match.to_owned(),
                Some(s.history.no_match_body),
            )
        } else {
            ui::empty_state(
                t,
                s.history.empty_title.to_owned(),
                Some(s.history.empty_body),
            )
        }));
    }
    let rows: Vec<El> = page
        .items
        .iter()
        .enumerate()
        .map(|(index, entry)| row_view(t, main, entry, index))
        .collect();
    screen = screen.child(
        col()
            .key("history-list")
            .w_full()
            .grow(1.0)
            .min_h(0.0)
            .scroll(rune::ScrollSpec::default())
            .child(ui::panel(t).children(rows)),
    );
    let (from, to) = crate::views::page_range(state.offset, page.items.len(), page.total);
    screen.child(
        row()
            .key("history-pager")
            .w_full()
            .items_center()
            .justify_between()
            .child(
                text(s.page_of(from, to, page.total))
                    .key("pager-range")
                    .font(type_::NUMERIC_SMALL)
                    .color(t.ink3),
            )
            .child(
                row()
                    .key("pager-buttons")
                    .gap(space::S2)
                    .child(ui::button(
                        t,
                        "pager-newer",
                        s.history.prev,
                        false,
                        !crate::views::has_newer(state.offset),
                        |main: &mut Main| {
                            main.history.reformat.close();
                            main.history.offset =
                                main.history.offset.saturating_sub(crate::views::PAGE_SIZE);
                            main.refresh();
                        },
                    ))
                    .child(ui::button(
                        t,
                        "pager-older",
                        s.history.next,
                        false,
                        !crate::views::has_older(state.offset, page.total),
                        |main: &mut Main| {
                            main.history.reformat.close();
                            main.history.offset =
                                main.history.offset.saturating_add(crate::views::PAGE_SIZE);
                            main.refresh();
                        },
                    )),
            ),
    )
}

fn loading(t: Tokens, message: &str) -> El {
    text(message.to_owned())
        .key("history-loading")
        .font(type_::SMALL)
        .color(t.ink3)
}

/// One dictation.
fn row_view(t: Tokens, main: &Main, entry: &TranscriptRow, index: usize) -> El {
    let s = main.t();
    let ja = s.locale.tight();
    let state = &main.history;
    let failed = entry.status == TranscriptStatus::Failed;
    let text_body = entry.text.clone().unwrap_or_default();
    let long = needs_clamp(&text_body);
    let open = state.expanded.contains(&entry.id);
    let refine = entry.refine_kind;
    let refined = refine.is_some() && entry.refine_status == Some(RefineStatus::Ok);
    // Cleanup offers its original whatever its status; translation keeps the success-only rule,
    // because a failed translation's Japanese was never what got pasted.
    let before = match refine {
        Some(RefineKind::Clean) => entry
            .pre_refine_text
            .as_deref()
            .filter(|before| *before != text_body.as_str())
            .map(str::to_owned),
        Some(RefineKind::Translate) if refined => entry.pre_refine_text.clone(),
        _ => None,
    };
    let refine_failed = matches!(
        entry.refine_status,
        Some(RefineStatus::Failed | RefineStatus::Timeout)
    );
    let mut meta = row().key("hist-meta").items_center().gap(space::S2).child(
        text(format_when(entry.created_at_ms, ja))
            .key("hist-when")
            .font(type_::CAPTION)
            .color(t.ink3),
    );
    if failed {
        meta = meta.child(ui::badge(
            t,
            "hist-failed",
            s.history.status_failed,
            Tone::Warn,
        ));
    }
    if let (Some(kind), true) = (refine, refined) {
        meta = meta.child(ui::badge(
            t,
            "hist-refined",
            refine_name(s, kind),
            Tone::Accent,
        ));
    }
    if refine == Some(RefineKind::Clean) && entry.refine_status == Some(RefineStatus::Skipped) {
        meta = meta.child(ui::badge(
            t,
            "hist-skipped",
            s.history.refine_skipped,
            Tone::Default,
        ));
    }
    if let (Some(kind), true) = (refine, refine_failed) {
        meta = meta.child(ui::badge(
            t,
            "hist-refine-failed",
            refine_failed_name(s, kind),
            Tone::Warn,
        ));
    }
    if entry.status == TranscriptStatus::Recovered {
        meta = meta.child(ui::badge(
            t,
            "hist-recovered",
            s.history.status_recovered,
            Tone::Ok,
        ));
    }
    if state.retrying.as_deref() == Some(entry.id.as_str()) {
        meta = meta.child(
            text(s.history.retrying.to_owned())
                .key("hist-retrying")
                .font(type_::CAPTION)
                .color(t.ink2),
        );
    }
    let body = if failed {
        text(failure_text(s, entry.error.as_deref()))
            .key("hist-text")
            .font(type_::BODY)
            .color(t.yellow)
            .wrap()
            .max_w(560.0)
    } else if long && !open {
        // Two lines until the row is opened, as the page's clamp did.
        text(text_body.clone())
            .key("hist-text")
            .font(type_::BODY)
            .color(t.ink)
            .selectable(true)
            .wrap()
            .max_w(560.0)
            .max_lines(2)
    } else {
        text(text_body.clone())
            .key("hist-text")
            .font(type_::BODY)
            .color(t.ink)
            .selectable(true)
            .wrap()
            .max_w(560.0)
    };
    let mut middle = col()
        .key("hist-body")
        .grow(1.0)
        .min_w(0.0)
        .gap(space::S1)
        .child(meta)
        .child(body);
    let correction_language = entry.language.filter(|_| {
        !failed && !text_body.trim().is_empty() && refine != Some(RefineKind::Translate)
    });
    let can_reformat = reformat::eligible(entry, main.settings());
    if !failed && (long || before.is_some() || correction_language.is_some() || can_reformat) {
        let id = entry.id.clone();
        let mut links = row().key("hist-links").gap(space::S3).flex_wrap();
        if long {
            links = links.child(
                el().key("hist-expand")
                    .role("button")
                    .label(if open {
                        s.history.collapse
                    } else {
                        s.history.expand
                    })
                    .focusable(true)
                    .on_press(move |main: &mut Main| {
                        if !main.history.expanded.remove(&id) {
                            main.history.expanded.insert(id.clone());
                        }
                    })
                    .child(
                        text(if open {
                            s.history.collapse.to_owned()
                        } else {
                            s.history.expand.to_owned()
                        })
                        .key("label")
                        .font(type_::SMALL)
                        .color(t.accent)
                        .a11y_hidden(),
                    ),
            );
        }
        if let Some(kind) = refine
            && before.is_some()
        {
            let id = entry.id.clone();
            let open_before = state.shows_before(entry);
            links = links.child(
                el().key("hist-before-toggle")
                    .role("button")
                    .label(if open_before {
                        before_hide_label(s, kind)
                    } else {
                        before_show_label(s, kind)
                    })
                    .focusable(true)
                    .on_press(move |main: &mut Main| {
                        if !main.history.show_before.remove(&id) {
                            main.history.show_before.insert(id.clone());
                        }
                    })
                    .child(
                        text(if open_before {
                            before_hide_label(s, kind).to_owned()
                        } else {
                            before_show_label(s, kind).to_owned()
                        })
                        .key("label")
                        .font(type_::SMALL)
                        .color(t.accent)
                        .a11y_hidden(),
                    ),
            );
        }
        if let Some(language) = correction_language {
            links = links.child(ui::button(
                t,
                "hist-dictionary-correction",
                s.history.dictionary_correction,
                false,
                main.dictionary.open,
                move |main: &mut Main| {
                    if main.dictionary.open {
                        return;
                    }
                    main.dictionary.start_correction(language);
                    main.set_tab(Tab::Dictionary);
                },
            ));
        }
        if can_reformat {
            let id = entry.id.clone();
            let words = s.history_reformat();
            let open = state.reformat.is_open(&id);
            links = links.child(ui::button(
                t,
                "hist-reformat",
                if open { s.common.close } else { words.open },
                false,
                false,
                move |main: &mut Main| {
                    if main.history.reformat.is_open(&id) {
                        main.history.reformat.close();
                    } else {
                        main.start_reformat(&id, reformat::Choice::default());
                    }
                },
            ));
        }
        middle = middle.child(links);
        if can_reformat && state.reformat.is_open(&entry.id) {
            middle = middle.child(reformat::view(main, t, entry));
        }
    }
    if let (Some(kind), Some(original)) = (refine, before.clone())
        && state.shows_before(entry)
    {
        middle = middle.child(
            col()
                .key("hist-before")
                .gap(space::S1)
                .padding(space::S2)
                .radius(radius::SM)
                .fill(t.well)
                .child(
                    text(original.clone())
                        .key("hist-before-text")
                        .font(type_::BODY)
                        .color(t.ink2)
                        .selectable(true)
                        .wrap()
                        .max_w(540.0),
                )
                .child(ui::button(
                    t,
                    "hist-copy-before",
                    before_copy_label(s, kind),
                    false,
                    false,
                    move |main: &mut Main| main.copy(&original),
                )),
        );
    }
    if let Some(message) = &state.retry_error
        && state.retrying.is_none()
    {
        middle = middle.child(
            text(message.clone())
                .key("hist-retry-error")
                .role("alert")
                .font(type_::SMALL)
                .color(t.red)
                .wrap()
                .max_w(520.0),
        );
    }
    let row_id = entry.id.clone();
    let copy_id = entry.id.clone();
    let mut actions = row().key("hist-actions").gap(space::S1).items_center();
    if failed {
        let id = row_id.clone();
        actions = actions.child(ui::button(
            t,
            "hist-retry",
            s.common.retry,
            false,
            state.retrying.is_some(),
            move |main: &mut Main| main.retry_row(id.clone()),
        ));
    } else {
        let delivered = entry.text.clone().unwrap_or_default();
        actions = actions.child(ui::icon_button(
            t,
            "hist-copy",
            "⧉",
            s.common.copy,
            false,
            move |main: &mut Main| main.copy(&delivered),
        ));
    }
    let delete_target = copy_id;
    actions = actions.child(ui::icon_button(
        t,
        "hist-delete",
        "⌫",
        s.common.delete,
        false,
        move |main: &mut Main| {
            let mut overlay = crate::ui::Confirm {
                key: "confirm-delete-history",
                title: main.t().common.delete.to_owned(),
                body: String::new(),
                confirm_label: main.t().common.delete.to_owned(),
                cancel_label: main.t().common.cancel.to_owned(),
                destructive: true,
            };
            overlay.body = main
                .snapshot()
                .and_then(|snapshot| snapshot.history.as_ref())
                .and_then(|page| {
                    page.items
                        .iter()
                        .find(|row| row.id == delete_target)
                        .map(|row| format_when(row.created_at_ms, true))
                })
                .unwrap_or_default();
            main.ask(overlay, ConfirmAction::DeleteHistory(delete_target.clone()));
        },
    ));
    let language = match entry.language {
        Some(murmur_core::Language::Ja) => ui::lang_badge(t, true, s.common.japanese),
        Some(murmur_core::Language::En) => ui::lang_badge(t, false, s.common.english),
        None => el()
            .key("hist-lang-none")
            .size(20.0, 20.0)
            .center()
            .radius(radius::SM)
            .fill(t.well)
            .child(
                text("-".to_owned())
                    .font(type_::NUMERIC_SMALL)
                    .color(t.ink3),
            ),
    };
    col()
        .key(format!("hist-row-{index}"))
        .w_full()
        .padding(space::S3)
        .child(
            row()
                .key("hist-line")
                .w_full()
                .items_start()
                .gap(space::S3)
                .child(language)
                .child(middle)
                .child(actions),
        )
}

/// "Cleaned up" or "Translated".
fn refine_name(s: &crate::i18n::Strings, kind: RefineKind) -> &'static str {
    match kind {
        RefineKind::Clean => s.history.refine_clean,
        RefineKind::Translate => s.history.refine_translate,
    }
}

/// "Not cleaned up" or "Not translated".
fn refine_failed_name(s: &crate::i18n::Strings, kind: RefineKind) -> &'static str {
    match kind {
        RefineKind::Clean => s.history.refine_failed_clean,
        RefineKind::Translate => s.history.refine_failed_translate,
    }
}

fn before_show_label(s: &crate::i18n::Strings, kind: RefineKind) -> &'static str {
    match kind {
        RefineKind::Clean => s.history.show_before_clean,
        RefineKind::Translate => s.history.show_before_translate,
    }
}

fn before_hide_label(s: &crate::i18n::Strings, kind: RefineKind) -> &'static str {
    match kind {
        RefineKind::Clean => s.history.hide_before_clean,
        RefineKind::Translate => s.history.hide_before_translate,
    }
}

fn before_copy_label(s: &crate::i18n::Strings, kind: RefineKind) -> &'static str {
    match kind {
        RefineKind::Clean => s.history.copy_before_clean,
        RefineKind::Translate => s.history.copy_before_translate,
    }
}

/// The sentence for a failed dictation, by the kind of failure the row stored.
fn failure_text(s: &crate::i18n::Strings, error: Option<&str>) -> String {
    match error {
        Some("timeout") => s.history.failure_timeout.to_owned(),
        Some("empty_result") => s.history.failure_empty_result.to_owned(),
        Some("model_missing") => s.history.failure_model_missing.to_owned(),
        Some("model_load_failed") => s.history.failure_model_load_failed.to_owned(),
        Some("engine") => s.history.failure_engine.to_owned(),
        Some("audio") => s.history.failure_audio.to_owned(),
        Some(other) => other.to_owned(),
        None => s.common.failed.to_owned(),
    }
}

/// Whether a row's text needs the "Show more" link: over 110 characters or more than one line.
fn needs_clamp(body: &str) -> bool {
    body.chars().count() > 110 || body.contains('\n')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_long_or_wrapped_row_needs_the_show_more_link() {
        assert!(!needs_clamp("short"));
        assert!(needs_clamp("two\nlines"));
        assert!(needs_clamp(&"x".repeat(111)));
        assert!(!needs_clamp(&"x".repeat(110)));
    }
}
