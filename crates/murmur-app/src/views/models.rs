//! Models: what is on this Mac, what can be downloaded, and which one each language uses.
//!
//! A port of `src/views/Models.tsx`. A download pushes its progress into this window from the
//! blocking task that runs it (`Main::download_model`), so the meter moves without the UI thread
//! ever waiting on a socket. The cleanup and translation models appear while a related experiment is
//! on, or while one of them still sits on disk to be deleted.

use std::collections::HashMap;

use murmur_core::Language;
use murmur_core::catalog::{Role, Tier};
use murmur_core::settings::{
    HAAS_V15_COREML_ID, HaasCompute, HaasLatency, HaasLive, HaasOutput, HaasV15Settings,
};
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
    haas_menu: Option<&'static str>,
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
    let enabled = main.settings().haas_v15.dictation_enabled;
    if snapshot.haas_ready || snapshot.haas_helper || enabled {
        let ja = main.t().locale.tight();
        let label = |en, jp| if ja { jp } else { en };
        let helper = label(
            "Japanese dictation only. Meetings, translation and annotations keep your other Japanese model.",
            "日本語の音声入力のみ。会議・翻訳・画面アノテーションでは従来の日本語モデルを使います。",
        );
        let action = if enabled {
            label("Use other Japanese model", "従来の日本語モデルを使う")
        } else {
            label(
                "Use Haas-ja v1.5 for dictation",
                "音声入力に Haas-ja v1.5 を使う",
            )
        };
        let mut rows = vec![ui::note_row(t, "haas-dictation-hint", helper.to_owned())];
        if enabled && snapshot.haas_ready {
            rows.insert(
                0,
                ui::note_row(
                    t,
                    "haas-dictation-active",
                    label(
                        "Selected for Japanese dictation",
                        "日本語の音声入力で選択中",
                    )
                    .to_owned(),
                ),
            );
        }
        if enabled && !snapshot.haas_ready {
            rows.push(ui::note_row(
                t,
                "haas-dictation-unavailable",
                if snapshot.haas_helper {
                    label("Selected, but a required model is not installed. Download Haas-ja v1.5 and voice detection, or choose the other Japanese model.",
                          "選択されていますが、必要なモデルが未取得です。Haas-ja v1.5 と音声検出モデルを取得するか、従来の日本語モデルを選んでください。")
                } else {
                    label("The verified helper is unavailable. Choose the other Japanese model or install a compatible build.",
                          "検証済みエンジンを利用できません。従来の日本語モデルを選ぶか、対応版をインストールしてください。")
                }
                .to_owned(),
            ));
        }
        if let Some(progress) = main
            .models
            .progress
            .get(HAAS_V15_COREML_ID)
            .or(snapshot.haas_progress.as_ref())
        {
            let portion = progress.received as f64 / progress.total.max(1) as f64;
            rows.push(ui::note_row(
                t,
                "haas-install-progress",
                format_percent(portion, ja),
            ));
            rows.push(ui::button(
                t,
                "haas-install-cancel",
                s.models.cancel,
                false,
                false,
                |main: &mut Main| main.cancel_download(HAAS_V15_COREML_ID.to_owned()),
            ));
        } else if snapshot.haas_helper && !snapshot.haas_installed {
            rows.push(ui::note_row(
                t, "haas-install-hint",
                label("Official Hugging Face weights (717 MB). At least 5 GiB free is required; audio stays on this Mac.",
                      "公式モデルを Hugging Face から取得します（717 MB）。空き容量は5 GiB以上必要です。音声はMacの外に送りません。").to_owned(),
            ));
            rows.push(ui::button(
                t,
                "haas-install",
                label("Download Haas-ja v1.5", "Haas-ja v1.5をダウンロード"),
                false,
                false,
                |main: &mut Main| main.download_model(HAAS_V15_COREML_ID.to_owned()),
            ));
        } else if snapshot.haas_installed && !snapshot.haas_ready {
            rows.push(ui::note_row(
                t,
                "haas-install-vad",
                label(
                    "Download the voice detection model below to use Haas for dictation.",
                    "音声入力で使うには、下の音声検出モデルをダウンロードしてください。",
                )
                .to_owned(),
            ));
        }
        if let Some(error) = main.models.errors.get(HAAS_V15_COREML_ID) {
            rows.push(ui::note_row(t, "haas-install-error", error.clone()));
        }
        if enabled || snapshot.haas_ready {
            rows.push(ui::button(
                t,
                "haas-dictation-select",
                action,
                false,
                false,
                move |main: &mut Main| {
                    main.save(move |settings| settings.haas_v15.dictation_enabled = !enabled);
                },
            ));
        }
        sections = sections.child(ui::group(t, Some("Haas-ja v1.5 · Core ML"), rows));
    }
    let selected = if enabled {
        HAAS_V15_COREML_ID
    } else {
        main.settings().models.ja.as_str()
    };
    if let Some(capabilities) = selected_haas(selected, snapshot.haas_v15) {
        sections = sections.child(haas_settings(main, t, capabilities));
    }
    if (enabled && snapshot.haas_voice_ready) || snapshot.haas_profile_exists {
        let ja = main.t().locale.tight();
        let label = |en, jp| if ja { jp } else { en };
        let focus = main.settings().haas_v15.focus_enabled;
        let mut rows = vec![ui::note_row(
            t, "haas-voice-scope",
            label(
                "Speaker focus uses offline processing after Stop, even if a live mode is selected. It applies only to Japanese dictation, not Meetings or speaker separation.",
                "ライブモードを選んでいても、停止後にこのMacで処理します。日本語の音声入力専用で、会議や話者分離には使いません。",
            ).to_owned(),
        )];
        if snapshot.haas_profile_exists {
            if !snapshot.haas_profile_usable {
                rows.push(ui::note_row(
                    t,
                    "haas-voice-invalid",
                    label(
                        "This profile cannot be read. Delete it before creating another.",
                        "このプロファイルを読み込めません。削除してから作り直してください。",
                    )
                    .to_owned(),
                ));
            }
            if enabled && (focus || snapshot.haas_profile_usable) {
                rows.push(ui::button(
                    t,
                    "haas-voice-toggle",
                    if focus {
                        label("Turn off speaker focus", "話者フォーカスをオフ")
                    } else {
                        label("Use speaker focus", "話者フォーカスを使う")
                    },
                    false,
                    false,
                    move |main: &mut Main| {
                        main.save(move |settings| settings.haas_v15.focus_enabled = !focus)
                    },
                ));
            }
            rows.push(ui::button(
                t,
                "haas-voice-forget",
                label("Delete voice profile", "声のプロファイルを削除"),
                false,
                false,
                Main::ask_forget_haas_voice,
            ));
        } else if main.haas_enrollment_busy {
            rows.push(ui::note_row(
                t,
                "haas-voice-progress",
                label(
                    "Creating voice profile on this Mac…",
                    "このMacで声のプロファイルを作成中…",
                )
                .to_owned(),
            ));
            rows.push(ui::button(
                t,
                "haas-voice-cancel",
                s.common.cancel,
                false,
                false,
                Main::cancel_haas_voice_enrollment,
            ));
        } else {
            rows.push(ui::button(
                t,
                "haas-voice-choose",
                label("Choose a WAV clip", "WAVファイルを選ぶ"),
                false,
                false,
                Main::choose_haas_voice,
            ));
        }
        sections = sections.child(ui::group(
            t,
            Some(label("Speaker focus", "話者フォーカス")),
            rows,
        ));
    }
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

/// Reported after the exact bundled Core ML backend successfully loads this model.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HaasCapabilities {
    pub intended: bool,
    pub streaming: bool,
    pub compute: bool,
    pub vocabulary: bool,
}

fn selected_haas(model: &str, caps: Option<HaasCapabilities>) -> Option<HaasCapabilities> {
    (model == HAAS_V15_COREML_ID).then_some(caps).flatten()
}

fn haas_settings(main: &Main, t: Tokens, caps: HaasCapabilities) -> El {
    let settings = main.settings();
    let cfg = settings.haas_v15;
    let ja = main.t().locale.tight();
    let label = |en, jp| if ja { jp } else { en };
    let mut rows = vec![ui::note_row(
        t,
        "haas-v15-note",
        label(
            "These settings apply only to Haas-ja v1.5.",
            "この設定は Haas-ja v1.5 にだけ適用されます。",
        ),
    )];
    if caps.intended {
        rows.push(haas_choice(
            t,
            main,
            "haas-output",
            label("Transcript style", "文字起こしのスタイル"),
            vec![
                label("Verbatim", "発話どおり").into(),
                label("Intended", "言いよどみを除く").into(),
            ],
            (cfg.output == HaasOutput::Intended) as usize,
            |cfg, index| cfg.output = [HaasOutput::Verbatim, HaasOutput::Intended][index],
        ));
    }
    if caps.streaming {
        rows.push(ui::note_row(
            t, "haas-live-hint",
            label(
                "Native live modes process audio during recording. Text is delivered only after Stop; no preview is shown.",
                "ライブモードは録音中に処理します。テキストの出力は停止後のみで、暫定字幕は表示しません。",
            ).to_owned(),
        ));
        let methods = [HaasLive::Off, HaasLive::Stream, HaasLive::Draft];
        rows.push(haas_choice(
            t,
            main,
            "haas-live",
            label("Live recognition", "リアルタイム認識"),
            vec![
                label("Off", "オフ").into(),
                label("Stream", "ストリーミング").into(),
                label("Draft", "速報（暫定）").into(),
            ],
            methods.iter().position(|v| *v == cfg.live).unwrap_or(0),
            move |cfg, index| cfg.live = methods[index],
        ));
        if cfg.live == HaasLive::Stream {
            let latencies = [
                HaasLatency::Fast,
                HaasLatency::Balanced,
                HaasLatency::Stable,
            ];
            rows.push(haas_choice(
                t,
                main,
                "haas-latency",
                label("Stream context", "ストリームの先読み"),
                vec![
                    label("Fast · 560 ms", "高速 · 560 ms").into(),
                    label("Balanced · 800 ms", "標準 · 800 ms").into(),
                    label("Stable · 1120 ms", "安定 · 1120 ms").into(),
                ],
                latencies
                    .iter()
                    .position(|v| *v == cfg.latency)
                    .unwrap_or(1),
                move |cfg, index| cfg.latency = latencies[index],
            ));
        }
    }
    if caps.compute {
        rows.push(ui::note_row(
            t,
            "haas-compute-hint",
            label(
                "Core ML chooses the actual units within this preference.",
                "実際に使うデバイスは、この指定の範囲内でCore MLが決めます。",
            )
            .to_owned(),
        ));
        let devices = HaasCompute::VERIFIED;
        let names = devices
            .iter()
            .map(|device| match device {
                HaasCompute::CpuAndGpu => "CPU + GPU".into(),
                HaasCompute::CpuAndNeuralEngine => "CPU + Neural Engine".into(),
                HaasCompute::CpuOnly => label("CPU only", "CPUのみ").into(),
                HaasCompute::All => label("Automatic", "自動").into(),
            })
            .collect();
        rows.push(haas_choice(
            t,
            main,
            "haas-compute",
            label("Compute units", "処理デバイス"),
            names,
            devices.iter().position(|v| *v == cfg.compute).unwrap_or(0),
            move |cfg, index| cfg.compute = devices[index],
        ));
    }
    if caps.vocabulary
        && settings
            .dictionary
            .iter()
            .any(|entry| entry.scope.includes(Language::Ja))
    {
        let values = std::iter::once(label("Automatic", "自動").into())
            .chain((1..=20).map(|q| format!("{:.2}", f32::from(q as u8) / 4.0)))
            .collect();
        rows.push(ui::note_row(
            t,
            "haas-boost-hint",
            label(
                "A higher value favors Japanese dictionary entries, but does not force a replacement.",
                "値を上げると日本語辞書の語句が優先されますが、必ず置き換わるわけではありません。",
            ).to_owned(),
        ));
        rows.push(haas_choice(
            t,
            main,
            "haas-boost",
            label("Dictionary boost", "辞書の優先度"),
            values,
            usize::from(cfg.vocabulary_boost_quarters.unwrap_or(0)),
            |cfg, index| cfg.vocabulary_boost_quarters = (index != 0).then_some(index as u8),
        ));
    }
    ui::group(
        t,
        Some(label("Haas-ja v1.5 settings", "Haas-ja v1.5 の設定")),
        rows,
    )
}

fn haas_choice(
    t: Tokens,
    main: &Main,
    key: &'static str,
    label: &str,
    values: Vec<String>,
    selected: usize,
    update: impl Fn(&mut HaasV15Settings, usize) + Clone + Send + Sync + 'static,
) -> El {
    let options = values
        .into_iter()
        .enumerate()
        .map(|(i, v)| (i.to_string(), v))
        .collect::<Vec<_>>();
    let open = main.models.haas_menu == Some(key);
    col()
        .key(key)
        .gap(space::S1)
        .padding(space::S2)
        .child(text(label.to_owned()).font(type_::SMALL).color(t.ink2))
        .child(ui::select(
            t,
            format!("{key}-select"),
            label,
            &options,
            selected,
            open,
            false,
            move |main: &mut Main| main.models.haas_menu = if open { None } else { Some(key) },
            move |main: &mut Main, index| {
                main.models.haas_menu = None;
                let update = update.clone();
                main.save(move |settings| {
                    if settings.haas_v15.dictation_enabled {
                        update(&mut settings.haas_v15, index);
                    }
                });
            },
        ))
}

#[cfg(test)]
mod haas_gate_tests {
    use super::*;

    #[test]
    fn settings_require_the_exact_model_and_loaded_capabilities() {
        let caps = Some(HaasCapabilities {
            intended: true,
            streaming: true,
            compute: true,
            vocabulary: true,
        });
        assert_eq!(selected_haas(HAAS_V15_COREML_ID, caps), caps);
        assert_eq!(selected_haas(HAAS_V15_COREML_ID, None), None);
        assert_eq!(selected_haas("haas-ja-v1.0", caps), None);
    }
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
            .map(|language| {
                if *language == Language::Ja && main.settings().haas_v15.dictation_enabled {
                    if ja {
                        "会議・翻訳などで使用中"
                    } else {
                        "Other Japanese workflows"
                    }
                    .to_owned()
                } else {
                    s.used_for(s.language_name(*language))
                }
            })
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
                if language == Language::Ja && main.settings().haas_v15.dictation_enabled {
                    if ja {
                        "会議・翻訳などで使う"
                    } else {
                        "Use for other Japanese workflows"
                    }
                    .to_owned()
                } else {
                    s.choose_for(s.language_name(language))
                },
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
