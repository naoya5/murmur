//! Models: what is on this Mac, what can be downloaded, and which one each language uses.
//!
//! A port of `src/views/Models.tsx`. A download pushes its progress into this window from the
//! blocking task that runs it (`Main::download_model`), so the meter moves without the UI thread
//! ever waiting on a socket. The cleanup and translation models appear while a related experiment is
//! on, or while one of them still sits on disk to be deleted.

use std::collections::HashMap;

use murmur_core::Language;
use murmur_core::catalog::{Role, Tier};
use murmur_runtime::adapters::models::DownloadProgress;
use rune::{El, col, el, row, text};

use crate::format::{format_attribution, format_bytes, format_percent};
use crate::main_window::{ConfirmAction, Main};
use crate::theme::{Tokens, Tone, radius, space, text as type_};
use crate::ui::{self, Confirm};
use crate::views::ModelInfo;

/// The models screen's own state: the downloads it is watching.
#[derive(Default)]
pub struct State {
    /// The last tick of each download, so the meter moves between snapshots.
    pub progress: HashMap<String, DownloadProgress>,
    /// Why a download failed, until the next one starts.
    pub errors: HashMap<String, String>,
}

impl State {
    /// Takes or clears one model's live progress.
    pub fn set_progress(&mut self, id: &str, progress: Option<DownloadProgress>) {
        match progress {
            Some(progress) => {
                self.errors.remove(id);
                self.progress.insert(id.to_owned(), progress);
            }
            None => {
                self.progress.remove(id);
            }
        }
    }

    /// The progress to show for one model: the live tick if there is one, else the last snapshot.
    fn progress_of<'a>(&'a self, info: &'a ModelInfo) -> Option<&'a DownloadProgress> {
        self.progress
            .get(info.entry.id)
            .or(info.status.downloading.as_ref())
    }
}

/// The Models screen.
pub fn view(main: &Main, t: Tokens) -> El {
    let s = main.t();
    let screen = col()
        .key("screen-models")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .gap(space::S3)
        .child(ui::view_header(t, s.models.title.to_owned(), None))
        .child(ui::lead(t, s.models.lead.to_owned()));
    let Some(snapshot) = main.snapshot() else {
        return screen.child(
            text(s.common.loading.to_owned())
                .key("models-loading")
                .font(type_::SMALL)
                .color(t.ink3),
        );
    };
    let models = &snapshot.models;
    if models.is_empty() {
        return screen.child(
            ui::padded_panel(t).child(
                text(s.models.load_error.to_owned())
                    .key("models-error")
                    .font(type_::BODY)
                    .color(t.ink2),
            ),
        );
    }
    let recognition = |language: Language| -> Vec<&ModelInfo> {
        models
            .iter()
            .filter(|info| {
                info.entry.role == Role::Recognition && info.entry.languages.contains(&language)
            })
            .collect()
    };
    let helpers: Vec<&ModelInfo> = models
        .iter()
        .filter(|info| info.entry.role == Role::VoiceDetection)
        .collect();
    let refiners: Vec<&ModelInfo> = models
        .iter()
        .filter(|info| info.entry.role == Role::Refinement)
        .collect();
    let show_refiners = !refiners.is_empty()
        && (main.settings().refine_enabled
            || main.settings().translate_enabled
            || main.settings().meetings_enabled
            || refiners
                .iter()
                .any(|info| info.status.installed || info.status.downloading.is_some()));
    let mut sections = col()
        .key("models-sections")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .gap(space::S4)
        .scroll(rune::ScrollSpec::default());
    sections = sections.child(group(
        t,
        main,
        s.models.for_japanese,
        recognition(Language::Ja),
    ));
    sections = sections.child(group(
        t,
        main,
        s.models.for_english,
        recognition(Language::En),
    ));
    if show_refiners {
        let mut rows = vec![ui::note_row(
            t,
            "models-refine-hint",
            s.models.refine_hint.to_owned(),
        )];
        for (index, info) in refiners.iter().enumerate() {
            rows.push(model_row(t, main, info, None, index));
        }
        sections = sections.child(ui::group(t, Some(s.models.refine), rows));
    }
    if !helpers.is_empty() {
        let mut rows = vec![ui::note_row(
            t,
            "models-helper-hint",
            s.models.helper_hint.to_owned(),
        )];
        for (index, info) in helpers.iter().enumerate() {
            rows.push(model_row(t, main, info, None, index));
        }
        sections = sections.child(ui::group(t, Some(s.models.helper), rows));
    }
    screen.child(sections)
}

/// One language's section, or the helper ones.
fn group<'a>(t: Tokens, main: &'a Main, title: &'a str, models: Vec<&'a ModelInfo>) -> El {
    let rows: Vec<El> = models
        .iter()
        .enumerate()
        .map(|(index, info)| {
            let language = info.entry.languages.first().copied();
            model_row(t, main, info, language, index)
        })
        .collect();
    ui::group(t, Some(title), rows)
}

/// One catalog entry.
fn model_row(
    t: Tokens,
    main: &Main,
    info: &ModelInfo,
    language: Option<Language>,
    index: usize,
) -> El {
    let s = main.t();
    let ja = s.locale.tight();
    let entry = info.entry;
    let in_use = !info.selected_for.is_empty();
    let used_here = language.is_some_and(|language| info.selected_for.contains(&language));
    let progress = main.models.progress_of(info);
    let error = main
        .models
        .errors
        .get(entry.id)
        .cloned()
        .or_else(|| info.status.error.clone());
    let tier = match entry.tier {
        Tier::Internal => None,
        Tier::Standard => Some(s.models.tier_standard),
        Tier::Light => Some(s.models.tier_light),
        Tier::Multilingual => Some(s.models.tier_multilingual),
    };
    let active = in_use && entry.tier != Tier::Internal;
    let attribution = format_attribution(entry.attribution, entry.license);
    let mut badges = row().key("model-badges").items_center().gap(space::S1);
    if let Some(tier) = tier {
        badges = badges.child(ui::badge(
            t,
            format!("model-tier-{index}"),
            tier,
            Tone::Default,
        ));
    }
    for task in entry.tasks {
        let label = match task {
            murmur_core::refine::RefineKind::Clean => s.models.task_clean,
            murmur_core::refine::RefineKind::Translate => s.models.task_translate,
        };
        badges = badges.child(ui::badge(
            t,
            format!("model-task-{index}-{}", task.code()),
            label,
            Tone::Default,
        ));
    }
    if active {
        let used = info
            .selected_for
            .iter()
            .map(|language| s.used_for(s.language_name(*language)))
            .collect::<Vec<_>>()
            .join(", ");
        badges = badges.child(ui::badge(
            t,
            format!("model-in-use-{index}"),
            used,
            Tone::Accent,
        ));
    }
    let mut head = col()
        .key("model-head")
        .gap(space::S1)
        .min_w(0.0)
        .grow(1.0)
        .child(
            row()
                .key("model-name")
                .items_center()
                .gap(space::S2)
                .child(
                    text(entry.display_name.to_owned())
                        .key("model-title")
                        .font(type_::BODY_STRONG)
                        .color(t.ink),
                )
                .child(badges),
        )
        .child(
            row()
                .key("model-meta")
                .items_center()
                .gap(space::S3)
                .child(
                    text(format_bytes(entry.bytes, ja))
                        .key("model-size")
                        .font(type_::NUMERIC_SMALL)
                        .color(t.ink3),
                )
                .child(
                    text(entry.license.to_owned())
                        .key("model-license")
                        .font(type_::CAPTION)
                        .color(t.ink3),
                )
                .child(
                    text(if info.status.installed {
                        s.models.installed.to_owned()
                    } else {
                        s.models.not_installed.to_owned()
                    })
                    .key("model-installed")
                    .font(type_::CAPTION)
                    .color(if info.status.installed {
                        t.green
                    } else {
                        t.ink3
                    }),
                ),
        );
    if let Some(memory) = entry.memory_bytes {
        head = head.child(
            text(s.memory(&format_bytes(memory, ja)))
                .key("model-memory")
                .font(type_::CAPTION)
                .color(t.ink3),
        );
    }
    let mut actions = row().key("model-actions").items_center().gap(space::S2);
    let id = entry.id.to_owned();
    if progress.is_some() {
        let cancel_id = id.clone();
        actions = actions.child(ui::button(
            t,
            format!("model-cancel-{index}"),
            s.models.cancel,
            false,
            false,
            move |main: &mut Main| main.cancel_download(cancel_id.clone()),
        ));
    } else if info.status.installed {
        if let Some(language) = language
            && !used_here
        {
            let choose_id = id.clone();
            actions = actions.child(ui::button(
                t,
                format!("model-use-{index}"),
                s.choose_for(s.language_name(language)),
                false,
                false,
                move |main: &mut Main| {
                    let choose_id = choose_id.clone();
                    main.save(move |settings| match language {
                        Language::Ja => settings.models.ja = choose_id,
                        Language::En => settings.models.en = choose_id,
                    });
                },
            ));
        }
        if entry.tier != Tier::Internal {
            let delete_id = id.clone();
            let name = entry.display_name.to_owned();
            actions = actions.child(ui::icon_button(
                t,
                format!("model-delete-{index}"),
                "⌫",
                s.models.delete,
                in_use,
                move |main: &mut Main| {
                    let overlay = Confirm {
                        key: "confirm-delete-model",
                        title: main.t().model_delete_title(&name),
                        body: main.t().models.delete_body.to_owned(),
                        confirm_label: main.t().common.delete.to_owned(),
                        cancel_label: main.t().common.cancel.to_owned(),
                        destructive: true,
                    };
                    main.ask(overlay, ConfirmAction::DeleteModel(delete_id.clone()));
                },
            ));
        }
    } else {
        let download_id = id.clone();
        actions = actions.child(ui::button(
            t,
            format!("model-download-{index}"),
            s.models.download,
            true,
            false,
            move |main: &mut Main| main.download_model(download_id.clone()),
        ));
    }
    let mut card = col()
        .key(format!("model-row-{index}"))
        .w_full()
        .padding(space::S3)
        .gap(space::S2)
        .radius(radius::SM)
        .fill(if active {
            t.accent_soft
        } else {
            t.fill.alpha(0.0)
        })
        .child(
            row()
                .key("model-line")
                .w_full()
                .items_center()
                .gap(space::S3)
                .child(head)
                .child(actions),
        );
    if let Some(progress) = progress {
        let fraction = if progress.total > 0 {
            progress.received as f32 / progress.total as f32
        } else {
            0.0
        };
        card = card.child(
            row()
                .key("model-progress")
                .w_full()
                .items_center()
                .gap(space::S2)
                .child(
                    el().key("model-meter")
                        .grow(1.0)
                        .min_w(0.0)
                        .child(ui::progress(
                            t,
                            if progress.total > 0 {
                                Some(fraction)
                            } else {
                                None
                            },
                            format!("{}: {}", s.models.downloading, entry.display_name),
                        )),
                )
                .child(
                    text(if progress.total > 0 {
                        format_percent(f64::from(fraction), ja)
                    } else {
                        String::new()
                    })
                    .key("model-percent")
                    .font(type_::NUMERIC_SMALL)
                    .color(t.ink2),
                )
                .child(
                    text(s.rate(&format_bytes(progress.bytes_per_sec.max(0.0) as u64, ja)))
                        .key("model-rate")
                        .font(type_::NUMERIC_SMALL)
                        .color(t.ink3),
                ),
        );
    }
    if let Some(error) = error {
        card = card.child(ui::error_text(t, main.download_error(&error)));
    }
    if let Some(attribution) = attribution {
        card = card.child(
            text(attribution)
                .key("model-attribution")
                .font(type_::CAPTION)
                .color(t.ink3)
                .wrap()
                .max_w(560.0),
        );
    }
    card
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_live_tick_wins_over_the_last_snapshot() {
        let mut state = State::default();
        state.set_progress(
            "haas-ja-v1.0-q8_0",
            Some(DownloadProgress {
                received: 10,
                total: 100,
                bytes_per_sec: 1.0,
            }),
        );
        assert_eq!(
            state
                .progress
                .get("haas-ja-v1.0-q8_0")
                .map(|progress| progress.received),
            Some(10)
        );
        state.set_progress("haas-ja-v1.0-q8_0", None);
        assert!(state.progress.is_empty(), "the tick is dropped when done");
    }
}
