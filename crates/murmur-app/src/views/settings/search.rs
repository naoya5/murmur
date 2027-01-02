//! Local settings navigation. Search indexes static labels, never settings values or user data.

use rune::{El, Key, KeyEvent, TextEdit, Tx, col, text};
use rune_kit::TextInput;

use super::SettingsTab::{self, About, General, Output, Privacy, Recording};
use crate::i18n::{EN, JA, Strings};
use crate::main_window::{Main, Tab};
use crate::theme::{Tokens, space, text as type_};
use crate::ui;

#[derive(Default)]
pub(crate) struct Search {
    pub(super) open: bool,
    query: TextEdit,
    selected: usize,
}

impl Search {
    pub(crate) fn close(&mut self) {
        *self = Self::default();
    }

    #[cfg(all(test, target_os = "macos"))]
    pub(crate) fn show_fixture(&mut self, query: &str) {
        self.open = true;
        self.query.replace_text(query);
    }
}

#[derive(Clone, Copy)]
struct Entry {
    tab: SettingsTab,
    key: &'static str,
    label: fn(&Strings) -> &'static str,
    aliases: &'static str,
}

macro_rules! entry {
    ($tab:ident, $key:literal, $field:ident, $aliases:literal) => {
        Entry {
            tab: $tab,
            key: $key,
            label: |s| s.settings.$field,
            aliases: $aliases,
        }
    };
}

const ENTRIES: &[Entry] = &[
    entry!(
        General,
        "settings-ui-language",
        ui_language,
        "locale 表示 言語"
    ),
    entry!(
        General,
        "settings-launch-at-login",
        launch_at_login,
        "startup 自動起動"
    ),
    entry!(
        General,
        "settings-auto-check-updates",
        auto_check_updates,
        "update 自動更新"
    ),
    entry!(General, "settings-sounds", sounds, "audio sound 効果音"),
    entry!(
        General,
        "settings-typing-wpm",
        typing_wpm,
        "wpm typing speed 入力速度"
    ),
    entry!(
        General,
        "settings-typing-cpm",
        typing_cpm,
        "cpm typing speed 入力速度"
    ),
    entry!(
        General,
        "settings-reset-stats",
        reset_stats,
        "statistics reset 統計"
    ),
    entry!(
        Recording,
        "settings-hotkey",
        hotkey,
        "shortcut keyboard ショートカット キー"
    ),
    entry!(
        Recording,
        "settings-alternate-hotkey",
        alternate_hotkey,
        "shortcut alternate 別言語"
    ),
    entry!(
        Recording,
        "settings-record-mode",
        record_mode,
        "toggle push to talk 録音方式"
    ),
    entry!(
        Recording,
        "settings-microphone",
        microphone,
        "input device マイク"
    ),
    entry!(
        Recording,
        "settings-backup-microphone",
        backup_microphone,
        "input backup microphone 予備マイク"
    ),
    entry!(
        Recording,
        "settings-language",
        language,
        "speech language 音声認識"
    ),
    entry!(
        Recording,
        "settings-model",
        model,
        "asr speech model 音声モデル"
    ),
    entry!(
        Recording,
        "settings-unload-model",
        unload_model,
        "memory idle メモリ"
    ),
    Entry {
        tab: Recording,
        key: "settings-meetings-export-folder",
        label: |s| s.meetings.export_folder,
        aliases: "meeting export directory folder markdown 保存先 書き出し",
    },
    entry!(
        Recording,
        "settings-meetings",
        meetings,
        "meeting recording 会議"
    ),
    entry!(
        Recording,
        "settings-meeting-suggestions",
        suggestion,
        "meeting prompt notification 会議 通知"
    ),
    Entry {
        tab: Recording,
        key: "settings-agent-setup",
        label: |s| s.agent_setup().title,
        aliases: "agents setup mcp codex claude code opencode cli エージェント 連携 接続",
    },
    entry!(
        Recording,
        "settings-meetings-agent-access",
        meetings_agent_access,
        "mcp cli meeting agent"
    ),
    entry!(
        Recording,
        "settings-annotations",
        annotations_toggle,
        "screen annotation 画面 注釈"
    ),
    entry!(
        Recording,
        "settings-annotations-hotkey",
        annotations_hotkey,
        "annotation shortcut 注釈 キー"
    ),
    entry!(
        Recording,
        "settings-annotations-retention",
        annotations_retention,
        "annotation retention 画像 保存"
    ),
    entry!(
        Recording,
        "settings-annotations-permission",
        annotations_permission,
        "screen recording permission 画面収録 権限"
    ),
    entry!(Recording, "settings-refine", refine, "cleanup llm 整形"),
    entry!(
        Recording,
        "settings-refine-lists",
        refine_lists,
        "cleanup lists list 箇条書き"
    ),
    Entry {
        tab: Recording,
        key: "settings-cleanup-model",
        label: |s| s.settings_search().cleanup_model,
        aliases: "cleanup model 整形 モデル",
    },
    entry!(
        Recording,
        "settings-translate",
        translate,
        "translation 翻訳"
    ),
    entry!(
        Recording,
        "settings-translate-hotkey",
        translate_hotkey,
        "translation shortcut 翻訳 キー"
    ),
    Entry {
        tab: Recording,
        key: "settings-translate-models",
        label: |s| s.settings_search().translation_models,
        aliases: "translation model 翻訳 モデル",
    },
    entry!(
        Output,
        "settings-auto-paste",
        auto_paste,
        "clipboard paste 貼り付け"
    ),
    entry!(
        Output,
        "settings-restore-clipboard",
        restore_clipboard,
        "clipboard 復元"
    ),
    entry!(
        Output,
        "settings-remove-fillers",
        remove_fillers,
        "filler フィラー"
    ),
    entry!(
        Output,
        "settings-final-punctuation",
        final_punctuation,
        "punctuation 句読点"
    ),
    entry!(
        Output,
        "settings-dictionary",
        dictionary,
        "vocabulary 単語 辞書"
    ),
    Entry {
        tab: Output,
        key: "settings-output-rules",
        label: |s| s.rules().title,
        aliases: "recipe steps preview sample 試す 原文 改行 出力ルール",
    },
    Entry {
        tab: Output,
        key: "settings-profiles",
        label: |s| s.profiles().title,
        aliases: "app profile per app application アプリ別 プロファイル",
    },
    Entry {
        tab: Output,
        key: "settings-modes",
        label: |s| s.modes().title,
        aliases: "custom named mode preset dictation カスタム モード 音声入力",
    },
    entry!(
        Privacy,
        "settings-retention",
        retention,
        "retention history keep days 保持期間 保存期間 履歴"
    ),
    entry!(
        Privacy,
        "settings-retention-days",
        days,
        "history day count 日数"
    ),
    Entry {
        tab: Privacy,
        key: "settings-quick-history",
        label: |s| s.history.quick_history,
        aliases: "paste last quick history 履歴",
    },
    Entry {
        tab: Privacy,
        key: "manual-site-settings",
        label: |s| s.manual_site().title,
        aliases: "manual site host hostname website サイト別 ホスト名 手動",
    },
    Entry {
        tab: Privacy,
        key: "settings-history-reformat",
        label: |s| s.history_reformat().enabled,
        aliases: "history rewrite style preview 履歴 書き直し 再整形",
    },
    entry!(
        Privacy,
        "settings-mic-permission",
        mic_permission,
        "microphone permission 権限"
    ),
    entry!(
        Privacy,
        "settings-accessibility-permission",
        accessibility_permission,
        "permission accessibility 権限"
    ),
    entry!(
        Privacy,
        "settings-data-dir",
        data_dir,
        "storage data directory データ"
    ),
    entry!(About, "settings-updates", updates, "version update 更新"),
    entry!(
        About,
        "settings-show-onboarding",
        show_onboarding,
        "setup tutorial 初期設定"
    ),
    entry!(About, "about-version", version, "version バージョン"),
];

fn tab_label(s: &Strings, tab: SettingsTab) -> &'static str {
    match tab {
        General => s.settings.general,
        Recording => s.settings.recording,
        Output => s.settings.output,
        Privacy => s.settings.privacy_tab,
        About => s.settings.about,
    }
}

/// All terms must match. Exact localized labels outrank prefixes, substrings and aliases.
fn matches(query: &str) -> Vec<Entry> {
    let query = query.trim().to_lowercase();
    let mut found: Vec<_> = ENTRIES
        .iter()
        .filter_map(|entry| {
            let en = (entry.label)(&EN).to_lowercase();
            let ja = (entry.label)(&JA).to_lowercase();
            let haystack = format!(
                "{en} {ja} {} {} {}",
                entry.aliases,
                tab_label(&EN, entry.tab),
                tab_label(&JA, entry.tab)
            )
            .to_lowercase();
            let rank = if query.is_empty() {
                4
            } else if en == query || ja == query {
                0
            } else if en.starts_with(&query) || ja.starts_with(&query) {
                1
            } else if en.contains(&query) || ja.contains(&query) {
                2
            } else if entry.aliases.starts_with(&query) {
                3
            } else if query.split_whitespace().all(|word| haystack.contains(word)) {
                4
            } else {
                return None;
            };
            Some((rank, *entry))
        })
        .collect();
    found.sort_by_key(|(rank, _)| *rank);
    found.into_iter().map(|(_, entry)| entry).collect()
}

fn meetings_supported(main: &Main) -> bool {
    main.settings().meetings_enabled
        && main
            .snapshot()
            .and_then(|s| s.meetings.as_ref())
            .is_some_and(|view| view.snapshot.supported)
}

fn destination(main: &Main, entry: Entry) -> &'static str {
    match entry.key {
        "settings-meetings-export-folder" | "settings-meeting-suggestions"
            if !meetings_supported(main) =>
        {
            "settings-meetings"
        }
        "settings-meetings-agent-access" if !main.settings().meetings_enabled => {
            "settings-meetings"
        }
        "settings-annotations-hotkey"
        | "settings-annotations-retention"
        | "settings-annotations-permission"
            if !main.settings().annotations_enabled =>
        {
            "settings-annotations"
        }
        "settings-refine-lists" | "settings-cleanup-model" if !main.settings().refine_enabled => {
            "settings-refine"
        }
        "settings-translate-hotkey" | "settings-translate-models"
            if !main.settings().translate_enabled =>
        {
            "settings-translate"
        }
        "settings-retention-days"
            if !matches!(
                main.settings().history_retention,
                murmur_core::settings::HistoryRetention::Days { .. }
            ) =>
        {
            "settings-retention"
        }
        _ => entry.key,
    }
}

fn jump(main: &mut Main, tx: &mut Tx, entry: Entry) {
    let key = destination(main, entry);
    main.settings_ui.search.close();
    main.settings_ui.select_tab(entry.tab);
    tx.scroll_into_view_in("settings-tab-panel", key);
    tx.focus(
        if key == "settings-meetings-export-folder" {
            "settings-meetings-export-choose"
        } else {
            key
        },
        true,
    );
}

fn open(main: &mut Main, tx: &mut Tx) {
    main.settings_ui.agent_setup.close();
    main.settings_ui.open = None;
    main.settings_ui.listening = None;
    main.settings_ui.clear_retention_preview();
    main.settings_ui.search.open = true;
    tx.focus("settings-search-input", true);
}

fn close(main: &mut Main, tx: &mut Tx) {
    main.settings_ui.search.close();
    tx.focus("settings-search-open", true);
}

pub(crate) fn shortcut(main: &mut Main, event: &KeyEvent, tx: &mut Tx) -> bool {
    if main.tab() != Tab::Settings
        || main.private_editor_open()
        || !main.settings().onboarding_completed
        || main.confirm().is_some()
        || main.settings_ui.listening.is_some()
    {
        return false;
    }
    if event.key == Key::Command('k')
        && event.mods.cmd
        && !event.mods.shift
        && !event.mods.alt
        && !event.mods.ctrl
    {
        open(main, tx);
        return true;
    }
    if main.settings_ui.search.open
        && main.settings_ui.search.query.preedit().is_none()
        && event.key == Key::Escape
    {
        close(main, tx);
        return true;
    }
    false
}

pub(super) fn trigger(main: &Main, t: Tokens) -> El {
    ui::button_tx(
        t,
        "settings-search-open",
        main.t().settings_search().open,
        false,
        false,
        open,
    )
}

fn submit(main: &mut Main, tx: &mut Tx) {
    if let Some(entry) = matches(&main.settings_ui.search.query.text)
        .get(main.settings_ui.search.selected)
        .copied()
    {
        jump(main, tx, entry);
    }
}

pub(super) fn view(main: &Main, t: Tokens) -> El {
    let s = main.t();
    let words = s.settings_search();
    let search = &main.settings_ui.search;
    let entries = matches(&search.query.text);
    let input = TextInput::new(&search.query)
        .label(words.placeholder)
        .placeholder(words.placeholder)
        .width(None)
        .active_descendant(
            entries
                .get(search.selected)
                .map(|entry| format!("setting-result-{}", entry.key)),
        )
        .on_edit(|main: &mut Main| &mut main.settings_ui.search.query)
        .on_change(|main: &mut Main, tx| {
            main.settings_ui.search.selected = 0;
            if let Some(entry) = matches(&main.settings_ui.search.query.text).first() {
                tx.scroll_into_view_in(
                    "settings-search-results",
                    format!("setting-result-{}", entry.key),
                );
            }
        })
        .on_key(|main: &mut Main, event, tx| {
            if main.settings_ui.search.query.preedit().is_some() {
                return false;
            }
            if matches!(event.key, Key::Down | Key::Up) {
                let state = &mut main.settings_ui.search;
                let results = matches(&state.query.text);
                state.selected = if event.key == Key::Down {
                    (state.selected + 1).min(results.len().saturating_sub(1))
                } else {
                    state.selected.saturating_sub(1)
                };
                if let Some(entry) = results.get(state.selected) {
                    tx.scroll_into_view_in(
                        "settings-search-results",
                        format!("setting-result-{}", entry.key),
                    );
                }
                return true;
            }
            false
        })
        .on_submit(submit)
        .build(&main.kit())
        .key("settings-search-input");
    let mut results = col()
        .key("settings-search-results")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .gap(space::S1)
        .scroll(rune::ScrollSpec::default());
    if entries.is_empty() {
        results = results.child(text(words.empty).font(type_::BODY).color(t.ink2));
    }
    for (index, entry) in entries.into_iter().enumerate() {
        let selected = index == search.selected;
        let detail = if destination(main, entry) != entry.key {
            if entry.key == "settings-meetings-export-folder" {
                words.unavailable
            } else {
                words.parent_setting
            }
        } else {
            tab_label(s, entry.tab)
        };
        results = results.child(
            col()
                .key(format!("setting-result-{}", entry.key))
                .w_full()
                .padding(space::S2)
                .gap(space::S1)
                .radius(crate::theme::radius::SM)
                .fill(if selected { t.fill_hover } else { t.fill })
                .border(1.0, if selected { t.accent_line } else { t.hairline })
                .hover(t.fill_hover)
                .focusable(true)
                .role("button")
                .label(format!("{} · {detail}", (entry.label)(s)))
                .on_press_tx(move |main: &mut Main, tx| jump(main, tx, entry))
                .child(
                    text((entry.label)(s))
                        .font(type_::BODY_STRONG)
                        .color(t.ink)
                        .wrap(),
                )
                .child(text(detail).font(type_::SMALL).color(t.ink2).wrap()),
        );
    }
    col()
        .key("screen-settings")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .gap(space::S3)
        .child(ui::view_header(
            t,
            s.settings.title,
            Some(ui::button_tx(
                t,
                "settings-search-close",
                words.close,
                false,
                false,
                close,
            )),
        ))
        .child(input)
        .child(text(words.hint).font(type_::CAPTION).color(t.ink3))
        .child(results)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bilingual_queries_match_the_same_existing_setting() {
        for query in ["保存先", "Markdown", "meeting export"] {
            assert_eq!(matches(query)[0].key, "settings-meetings-export-folder");
        }
        for query in ["保持期間", "retention"] {
            assert_eq!(matches(query)[0].key, "settings-retention");
        }
        for query in ["アプリ別", "app profile"] {
            assert_eq!(matches(query)[0].key, "settings-profiles");
        }
        for query in ["ホスト名", "hostname"] {
            assert_eq!(matches(query)[0].key, "manual-site-settings");
        }
        assert!(matches("not-a-setting-zxq").is_empty());
    }
}
