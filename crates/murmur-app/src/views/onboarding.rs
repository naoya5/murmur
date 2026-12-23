//! Onboarding: four steps on a first run, from the microphone to the first transcript.
//!
//! A port of `src/views/Onboarding.tsx`. The permissions are live reads of macOS (G8): the
//! microphone step asks for it through `macos::request_microphone`, the accessibility step opens
//! System Settings and the state is re-read every time the screen is rebuilt, so a grant shows up
//! as soon as the user comes back. The model step downloads the language's model and the small VAD
//! helper, with the download's progress pushed in from the blocking task that runs it. The last
//! step is a text field to paste a transcript into; the React screen also polled the hotkey, which
//! the pill and the tray already drive, so the field is the manual check.
//!
//! Finishing saves `onboarding_completed = true`, which the shell reads on the next frame and
//! swaps for the sidebar.

use murmur_core::Language;
use murmur_core::catalog::VAD_MODEL;
use murmur_core::settings::{HAAS_V15_COREML_ID, Settings};
use murmur_runtime::adapters::models::ModelStatus;
use murmur_runtime::platform::macos::Permission;
use rune::{El, col, el, row, text};
use rune_kit::Kit;

use crate::format::{format_bytes, format_percent};
use crate::hotkey::display_accelerator;
use crate::main_window::Main;
use crate::theme::{Tokens, radius, space, text as type_};
use crate::ui;

/// How many steps the guide has.
pub const STEPS: usize = 4;

/// The onboarding flow's state: where it is, and what the user typed.
#[derive(Default)]
pub struct State {
    /// The step shown, from zero.
    pub step: usize,
    /// The field of the last step.
    pub test: rune::TextEdit,
    /// Whether the field has anything in it, which is the last step's own check.
    pub tested: bool,
    /// Marks a click synchronously until the downloader reports completion.
    /// It locks onboarding language/model selection without advertising a
    /// not-yet-registered download as cancellable in the Models screen.
    pub queued_downloads: std::collections::HashSet<String>,
}

impl State {
    /// Moves one step on, never past the last.
    pub fn next(&mut self) {
        self.step = (self.step + 1).min(STEPS - 1);
    }

    /// Moves one step back, never before the first.
    pub fn back(&mut self) {
        self.step = self.step.saturating_sub(1);
    }
}

/// The Onboarding screen.
pub fn view(main: &Main, t: Tokens) -> El {
    let state = &main.onboarding;
    let kit = Kit::neutral(true);
    let body = match state.step {
        0 => microphone_step(main, t),
        1 => accessibility_step(main, t),
        2 => model_step(main, t),
        _ => test_step(main, t, &kit),
    };
    let panel = col()
        .key("onboard-panel")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .max_h(640.0)
        .padding(space::S6)
        .gap(space::S4)
        .radius(radius::PANEL)
        .clip_rounded(radius::PANEL)
        .gradient(t.glass_top, t.glass_bottom)
        .border(1.0, t.glass_edge)
        .shadow(18.0, 40.0, t.shadow)
        .child(steps(t, state.step))
        .child(
            col()
                .key("onboard-body")
                .w_full()
                .grow(1.0)
                .min_h(0.0)
                .justify_center()
                .items_center()
                .gap(space::S3)
                .scroll(rune::ScrollSpec::default())
                .child(body),
        )
        .child(footer(main, t));
    col()
        .key("onboard")
        .w_full()
        .h_full()
        .justify_center()
        .pt(36.0)
        .px(space::S6)
        .pb(space::S6)
        .child(panel)
}

/// The four progress dots, centered like `.onboard__steps` in `src/styles.css`.
fn steps(t: Tokens, current: usize) -> El {
    let mut dots = row()
        .key("onboard-steps")
        .w_full()
        .justify_center()
        .items_center()
        .gap(6.0)
        .pt(space::S1)
        .pb(space::S2);
    for index in 0..STEPS {
        let done = index < current;
        let here = index == current;
        dots = dots.child(
            el().key(format!("onboard-step-{index}"))
                .h(6.0)
                .w(if here { 20.0 } else { 6.0 })
                .radius(3.0)
                .fill(if here {
                    t.accent
                } else if done {
                    t.accent_line
                } else {
                    t.fill_active
                })
                .a11y_hidden(),
        );
    }
    dots
}

/// The icon-and-title header every step shares, centered like `Onboarding.tsx`.
fn heading(t: Tokens, icon: ui::Icon, title: &str, body: &str) -> Vec<El> {
    vec![
        ui::icon_badge(t, icon),
        text(title.to_owned())
            .key("onboard-title")
            .font(type_::HEADING)
            .color(t.ink)
            .align(rune::Align::Center)
            .wrap()
            .max_w(440.0),
        text(body.to_owned())
            .key("onboard-text")
            .font(type_::BODY)
            .color(t.ink2)
            .align(rune::Align::Center)
            .wrap()
            .max_w(440.0),
    ]
}

/// Step one: the microphone, which macOS only grants once.
fn microphone_step(main: &Main, t: Tokens) -> El {
    let s = main.t();
    let permission = main
        .snapshot()
        .map(|snapshot| snapshot.permissions.microphone)
        .unwrap_or(Permission::NotDetermined);
    let mut column = col()
        .key("onboard-mic")
        .w_full()
        .items_center()
        .gap(space::S3)
        .children(heading(
            t,
            ui::Icon::Mic,
            s.onboarding.welcome,
            s.onboarding.welcome_text,
        ));
    column = column.child(
        text(s.onboarding.step_mic_text.to_owned())
            .key("onboard-mic-text")
            .font(type_::BODY)
            .color(t.ink2)
            .align(rune::Align::Center)
            .wrap()
            .max_w(440.0),
    );
    column = column.child(permission_state(
        t,
        "onboard-mic-state",
        permission,
        s.onboarding.mic_granted,
        s.onboarding.mic_denied,
    ));
    match permission {
        Permission::Granted => {}
        Permission::Denied => {
            column = column.child(ui::button(
                t,
                "onboard-mic-open",
                s.settings.open_system_settings,
                false,
                false,
                |main: &mut Main| {
                    main.open_pane(murmur_runtime::platform::macos::PrivacyPane::Microphone)
                },
            ));
        }
        Permission::NotDetermined => {
            column = column.child(
                row()
                    .key("onboard-mic-actions")
                    .items_center()
                    .gap(space::S2)
                    .child(ui::button(
                        t,
                        "onboard-mic-allow",
                        s.onboarding.allow_mic,
                        true,
                        false,
                        |main: &mut Main| main.request_microphone(),
                    ))
                    .child(ui::button(
                        t,
                        "onboard-mic-open",
                        s.settings.open_system_settings,
                        false,
                        false,
                        |main: &mut Main| {
                            main.open_pane(murmur_runtime::platform::macos::PrivacyPane::Microphone)
                        },
                    )),
            );
        }
    }
    column
}

/// Step two: accessibility, which is granted in System Settings and cannot be prompted.
fn accessibility_step(main: &Main, t: Tokens) -> El {
    let s = main.t();
    let granted = main
        .snapshot()
        .is_some_and(|snapshot| snapshot.permissions.accessibility);
    let mut column = col()
        .key("onboard-ax")
        .w_full()
        .items_center()
        .gap(space::S3)
        .children(heading(
            t,
            ui::Icon::MousePointerClick,
            s.onboarding.step_ax,
            s.onboarding.step_ax_text,
        ));
    column = column.child(
        row()
            .key("onboard-ax-state")
            .items_center()
            .gap(space::S1)
            .children(granted.then(|| ui::icon(ui::Icon::Check, 14.0, t.green)))
            .child(
                text(if granted {
                    s.onboarding.ax_granted.to_owned()
                } else {
                    s.onboarding.ax_pending.to_owned()
                })
                .font(type_::SMALL)
                .color(if granted { t.green } else { t.ink3 }),
            ),
    );
    if !granted {
        column = column.child(ui::button(
            t,
            "onboard-ax-allow",
            s.onboarding.allow_ax,
            true,
            false,
            |main: &mut Main| main.request_accessibility(),
        ));
    }
    column
}

/// The state line of a permission step.
fn permission_state(
    t: Tokens,
    key: &'static str,
    permission: Permission,
    granted: &'static str,
    denied: &'static str,
) -> El {
    match permission {
        Permission::Granted => row()
            .key(key)
            .items_center()
            .gap(space::S1)
            .child(ui::icon(ui::Icon::Check, 14.0, t.green))
            .child(text(granted.to_owned()).font(type_::SMALL).color(t.green)),
        Permission::Denied => text(denied.to_owned())
            .key(key)
            .font(type_::SMALL)
            .color(t.yellow)
            .align(rune::Align::Center),
        Permission::NotDetermined => col().key(key).w_full(),
    }
}

/// Step three: the two models a first dictation needs.
fn model_step(main: &Main, t: Tokens) -> El {
    let s = main.t();
    let settings = main.settings();
    let ja = s.locale.tight();
    let language = settings.language;
    let needed = needed_models(main);
    let installed = needed
        .iter()
        .all(|(_, status)| status.as_ref().is_some_and(|status| status.installed))
        && needed.len() == 2;
    let downloading = needed.iter().any(|(_, status)| {
        status
            .as_ref()
            .is_some_and(|status| status.downloading.is_some())
    });
    let mut column = col()
        .key("onboard-model")
        .w_full()
        .items_center()
        .gap(space::S3)
        .children(heading(
            t,
            ui::Icon::Download,
            s.onboarding.step_model,
            &s.step_model_text(s.language_name(language)),
        ));
    let labels = [s.common.japanese, s.common.english];
    let index = match language {
        Language::Ja => 0,
        Language::En => 1,
    };
    column = column.child(
        row()
            .key("onboard-language")
            .w_full()
            .items_center()
            .justify_center()
            .gap(space::S3)
            .child(
                text(s.onboarding.choose_language.to_owned())
                    .key("onboard-language-label")
                    .font(type_::BODY)
                    .color(t.ink2),
            )
            .child(ui::segmented(
                t,
                "onboard-language-control",
                s.onboarding.choose_language,
                &labels,
                index,
                downloading,
                |main: &mut Main, index: usize| {
                    let language = if index == 1 {
                        Language::En
                    } else {
                        Language::Ja
                    };
                    main.save(move |settings: &mut Settings| settings.language = language);
                },
            )),
    );
    let haas_selected = language == Language::Ja && settings.haas_v15.dictation_enabled;
    let haas_available = main.snapshot().is_some_and(|s| s.haas_helper);
    if haas_selected {
        let note = if !haas_available {
            if ja {
                "Haas-ja v1.5 の検証済みエンジンが利用できません。従来のモデルを選ぶか、対応版をインストールしてください。"
            } else {
                "The verified Haas-ja v1.5 helper is unavailable. Choose the legacy model or install a compatible build."
            }
        } else if ja {
            "日本語の音声入力は Haas-ja v1.5 です。空き容量は5 GiB以上必要です。会議・翻訳・画面アノテーションには別途従来のモデルが必要です。"
        } else {
            "Haas-ja v1.5 is selected for dictation. At least 5 GiB free is required. Meetings, translation and annotations need the separate legacy model."
        };
        column = column.child(
            text(note)
                .key("onboard-haas-scope")
                .font(type_::SMALL)
                .color(t.ink2)
                .align(rune::Align::Center)
                .wrap()
                .max_w(460.0),
        );
        column = column.child(ui::button(
            t,
            "onboard-use-legacy",
            if ja {
                "従来の日本語モデルを使う"
            } else {
                "Use other Japanese model"
            },
            false,
            downloading,
            |main: &mut Main| {
                main.save(|settings| {
                    settings.haas_v15.dictation_enabled = false;
                    settings.haas_v15.focus_enabled = false;
                })
            },
        ));
    }
    let mut rows = col()
        .key("onboard-model-rows")
        .w_full()
        .max_w(460.0)
        .padding(space::S3)
        .gap(space::S2)
        .radius(radius::SM)
        .fill(t.well);
    for (entry_index, (entry, status)) in needed.iter().enumerate() {
        let mut row_column = col()
            .key(format!("onboard-model-{entry_index}"))
            .w_full()
            .gap(space::S1)
            .child(
                row()
                    .key("onboard-model-line")
                    .w_full()
                    .items_center()
                    .gap(space::S2)
                    .child(
                        text(entry.display_name.to_owned())
                            .key("onboard-model-name")
                            .font(type_::BODY)
                            .color(t.ink)
                            .grow(1.0),
                    )
                    .child(
                        text(format_bytes(entry.bytes, ja))
                            .key("onboard-model-size")
                            .font(type_::NUMERIC_SMALL)
                            .color(t.ink3),
                    )
                    .child(ui::badge(
                        t,
                        format!("onboard-model-state-{entry_index}"),
                        if status.as_ref().is_some_and(|status| status.installed) {
                            s.models.installed
                        } else {
                            s.models.not_installed
                        },
                        if status.as_ref().is_some_and(|status| status.installed) {
                            crate::theme::Tone::Ok
                        } else {
                            crate::theme::Tone::Default
                        },
                    )),
            );
        if let Some(progress) = status
            .as_ref()
            .and_then(|status| status.downloading.as_ref())
        {
            let fraction = if progress.total > 0 {
                progress.received as f32 / progress.total as f32
            } else {
                0.0
            };
            row_column = row_column
                .child(ui::progress(
                    t,
                    if progress.total > 0 {
                        Some(fraction)
                    } else {
                        None
                    },
                    entry.display_name,
                ))
                .child(
                    text(format_percent(f64::from(fraction), ja))
                        .key("onboard-model-percent")
                        .font(type_::NUMERIC_SMALL)
                        .color(t.ink2),
                );
        }
        rows = rows.child(row_column);
    }
    column = column.child(rows);
    if installed {
        column = column.child(
            row()
                .key("onboard-model-ready")
                .items_center()
                .gap(space::S1)
                .child(ui::icon(ui::Icon::Check, 14.0, t.green))
                .child(
                    text(s.onboarding.model_ready.to_owned())
                        .font(type_::SMALL)
                        .color(t.green),
                ),
        );
    } else {
        let ids: Vec<String> = needed
            .iter()
            .filter(|(_, status)| !status.as_ref().is_some_and(|status| status.installed))
            .map(|(entry, _)| entry.id.to_owned())
            .collect();
        column = column.child(ui::button(
            t,
            "onboard-download",
            if downloading {
                s.models.downloading
            } else {
                s.onboarding.download_all
            },
            true,
            downloading || (haas_selected && !haas_available),
            move |main: &mut Main| {
                for id in &ids {
                    main.download_model(id.clone());
                }
            },
        ));
        let errors: Vec<String> = needed
            .iter()
            .filter_map(|(entry, status)| {
                main.models.errors.get(entry.id).cloned().or_else(|| {
                    status.as_ref().and_then(|status| {
                        status
                            .error
                            .as_ref()
                            .map(|error| main.download_error(error))
                    })
                })
            })
            .collect();
        if let Some(error) = errors.first() {
            column = column.child(ui::error_text(t, error.clone()));
        }
    }
    column
}

/// The models a first dictation needs: the language's own and the VAD helper, in that order.
fn needed_models(
    main: &Main,
) -> Vec<(
    &'static murmur_core::catalog::ModelEntry,
    Option<ModelStatus>,
)> {
    let language = main.settings().language;
    let use_haas = language == Language::Ja && main.settings().haas_v15.dictation_enabled;
    let want = [
        if use_haas {
            HAAS_V15_COREML_ID
        } else {
            main.settings().models.for_language(language)
        },
        VAD_MODEL,
    ];
    let mut out = Vec::new();
    for id in want {
        if id == HAAS_V15_COREML_ID {
            #[cfg(target_os = "macos")]
            {
                let entry = &murmur_runtime::adapters::haas_engine::EXPERIMENTAL_MODEL;
                let status = main.snapshot().map(|snapshot| ModelStatus {
                    id: id.to_owned(),
                    installed: snapshot.haas_helper && snapshot.haas_installed,
                    downloading: main
                        .models
                        .progress
                        .get(id)
                        .cloned()
                        .or_else(|| snapshot.haas_progress.clone())
                        .or_else(|| queued_progress(main, id, entry.bytes)),
                    error: main.models.errors.get(id).cloned(),
                });
                out.push((entry, status));
            }
            continue;
        }
        let Some(entry) = murmur_core::catalog::find(id) else {
            continue;
        };
        let status = main.snapshot().and_then(|snapshot| {
            snapshot
                .models
                .iter()
                .find(|info| info.entry.id == entry.id)
                .map(|info| {
                    let mut status = info.status.clone();
                    status.downloading = main
                        .models
                        .progress
                        .get(id)
                        .cloned()
                        .or(status.downloading)
                        .or_else(|| queued_progress(main, id, entry.bytes));
                    status
                })
        });
        out.push((entry, status));
    }
    out
}

fn queued_progress(
    main: &Main,
    id: &str,
    total: u64,
) -> Option<murmur_runtime::adapters::models::DownloadProgress> {
    main.onboarding.queued_downloads.contains(id).then_some(
        murmur_runtime::adapters::models::DownloadProgress {
            received: 0,
            total,
            bytes_per_sec: 0.0,
        },
    )
}

/// Step four: type into a field, or dictate into it, and finish.
fn test_step(main: &Main, t: Tokens, kit: &Kit) -> El {
    let s = main.t();
    let state = &main.onboarding;
    let hotkey = display_accelerator(&main.settings().hotkey);
    let accessible = main
        .snapshot()
        .is_some_and(|snapshot| snapshot.permissions.accessibility);
    let mut column = col()
        .key("onboard-test")
        .w_full()
        .items_center()
        .gap(space::S3)
        .children(heading(
            t,
            ui::Icon::Keyboard,
            s.onboarding.step_test,
            &s.step_test_text(&hotkey),
        ));
    if !accessible {
        column = column.child(
            text(s.onboarding.test_copy_only.to_owned())
                .key("onboard-test-copy-only")
                .font(type_::SMALL)
                .color(t.ink3)
                .align(rune::Align::Center)
                .wrap()
                .max_w(460.0),
        );
    }
    column = column.child(
        rune_kit::TextInput::new(&state.test)
            .label(s.onboarding.step_test)
            .placeholder(s.onboarding.test_placeholder)
            .width(Some(460.0))
            .on_edit(|state: &mut Main| &mut state.onboarding.test)
            .build(kit),
    );
    column = column.child(
        row()
            .key("onboard-test-actions")
            .items_center()
            .justify_center()
            .gap(space::S2)
            .child(ui::badge(
                t,
                "onboard-test-hotkey",
                hotkey.clone(),
                crate::theme::Tone::Default,
            ))
            .child(ui::button(
                t,
                "onboard-test-start",
                s.onboarding.start_with_button,
                false,
                false,
                |main: &mut Main| main.toggle_recording(),
            )),
    );
    if state.tested || !state.test.text.trim().is_empty() {
        column = column.child(
            row()
                .key("onboard-test-done")
                .items_center()
                .gap(space::S1)
                .child(ui::icon(ui::Icon::Check, 14.0, t.green))
                .child(
                    text(s.onboarding.test_success.to_owned())
                        .font(type_::SMALL)
                        .color(t.green),
                ),
        );
    }
    column
}

/// Back, skip and next, as the React footer words them.
fn footer(main: &Main, t: Tokens) -> El {
    let s = main.t();
    let step = main.onboarding.step;
    let blocked = match step {
        0 => !main
            .snapshot()
            .is_some_and(|snapshot| snapshot.permissions.microphone == Permission::Granted),
        1 => !main
            .snapshot()
            .is_some_and(|snapshot| snapshot.permissions.accessibility),
        2 => {
            let needed = needed_models(main);
            !(needed.len() == 2
                && needed
                    .iter()
                    .all(|(_, status)| status.as_ref().is_some_and(|status| status.installed)))
        }
        _ => false,
    };
    let mut end = row()
        .key("onboard-footer-end")
        .items_center()
        .gap(space::S2);
    if blocked && (step == 1 || step == 2) {
        end = end.child(ui::button(
            t,
            "onboard-skip",
            s.common.skip,
            false,
            false,
            |main: &mut Main| main.onboarding.next(),
        ));
    }
    if step + 1 < STEPS {
        end = end.child(ui::button(
            t,
            "onboard-next",
            s.common.next,
            true,
            blocked,
            |main: &mut Main| main.onboarding.next(),
        ));
    } else {
        end = end.child(ui::button(
            t,
            "onboard-finish",
            s.onboarding.finish,
            true,
            false,
            |main: &mut Main| {
                main.save(|settings: &mut Settings| settings.onboarding_completed = true);
            },
        ));
    }
    row()
        .key("onboard-footer")
        .w_full()
        .pt(space::S4)
        .border_sides([1.0, 0.0, 0.0, 0.0], t.hairline)
        .items_center()
        .justify_between()
        .child(if step > 0 {
            ui::button(
                t,
                "onboard-back",
                s.common.back,
                false,
                false,
                |main: &mut Main| main.onboarding.back(),
            )
        } else {
            col().key("onboard-footer-start").w_fit()
        })
        .child(end)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_steps_stop_at_both_ends() {
        let mut state = State::default();
        state.back();
        assert_eq!(state.step, 0, "the first step has nothing before it");
        for _ in 0..10 {
            state.next();
        }
        assert_eq!(state.step, STEPS - 1, "the last step has nothing after it");
    }
}
