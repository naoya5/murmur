//! Changing a completed capture policy is always two clicks, never an implicit delete.
use super::{Main, SettingsTab, Tab, Tokens, space, ui};
use crate::theme::text as type_;
use murmur_core::meetings::CompletedRetention;
use murmur_runtime::meetings::RetentionPreview;
use rune::{El, col, row, text};

#[derive(Default)]
pub(super) struct Editor {
    generation: u64,
    preview: Option<RetentionPreview>,
}
impl Editor {
    pub(super) fn clear(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        self.preview = None;
    }
}
fn available(m: &Main) -> bool {
    m.tab() == Tab::Settings
        && m.settings_ui.tab() == SettingsTab::Recording
        && m.settings().meetings_enabled
        && !m.settings_ui.search.open
        && !m.meeting_privacy_saving
}
pub(super) fn view(main: &Main, t: Tokens) -> El {
    let s = main.t();
    let Some(meetings) = main.meetings() else {
        return rune::el();
    };
    let period = meetings.completed_retention();
    let mut pane = col()
        .w_full()
        .padding(space::S3)
        .gap(space::S2)
        .child(
            text(s.settings.capture_retention)
                .font(type_::BODY_STRONG)
                .color(t.ink),
        )
        .child(
            text(s.settings.capture_retention_help)
                .font(type_::SMALL)
                .color(t.ink2)
                .wrap(),
        )
        .child(ui::segmented(
            t,
            "meeting-retention-period",
            s.settings.capture_retention,
            &s.settings.capture_retention_labels,
            CompletedRetention::OPTIONS
                .iter()
                .position(|p| *p == period)
                .unwrap_or(2),
            !available(main),
            |m: &mut Main, idx| {
                let Some(target) = CompletedRetention::OPTIONS.get(idx).copied() else {
                    return;
                };
                if !available(m) {
                    return;
                }
                let Some(meetings) = m.meetings().cloned() else {
                    return;
                };
                m.settings_ui.clear_retention_preview();
                if target == meetings.completed_retention() {
                    return;
                }
                let ticket = m.settings_ui.completed_retention.generation;
                m.run(
                    move || meetings.preview_completed_retention(target),
                    move |m, r| {
                        if available(m) && m.settings_ui.completed_retention.generation == ticket {
                            match r {
                                Ok(token) => {
                                    m.settings_ui.completed_retention.preview = Some(token)
                                }
                                Err(_) => m.toast(m.t().settings.capture_retention_stale),
                            }
                        }
                    },
                );
            },
        ));
    if let Some(p) = main.settings_ui.completed_retention.preview.as_ref() {
        let ticket = main.settings_ui.completed_retention.generation;
        pane = pane
            .child(ui::note_row(
                t,
                "meeting-retention-preview",
                crate::i18n::completed_retention_preview(s.locale, p.target as u8, p.count()),
            ))
            .child(
                row()
                    .gap(space::S2)
                    .child(ui::button(
                        t,
                        "meeting-retention-cancel",
                        s.common.cancel,
                        false,
                        false,
                        move |m: &mut Main| {
                            if m.settings_ui.completed_retention.generation == ticket {
                                m.settings_ui.clear_retention_preview()
                            }
                        },
                    ))
                    .child(ui::button(
                        t,
                        "meeting-retention-confirm",
                        s.common.save,
                        true,
                        !available(main),
                        move |m: &mut Main| {
                            if !available(m)
                                || m.settings_ui.completed_retention.generation != ticket
                            {
                                return;
                            }
                            let Some(meetings) = m.meetings().cloned() else {
                                return;
                            };
                            let Some(p) = m.settings_ui.completed_retention.preview.take() else {
                                return;
                            };
                            m.settings_ui.clear_retention_preview();
                            m.run_settings(
                                move || meetings.apply_completed_retention(&p),
                                |m, r| {
                                    if matches!(r, Ok(true)) {
                                        m.library.clear();
                                        m.toast(m.t().common.saved);
                                        m.refresh()
                                    } else {
                                        m.toast(m.t().settings.capture_retention_stale)
                                    }
                                },
                            );
                        },
                    )),
            );
    }
    pane
}
