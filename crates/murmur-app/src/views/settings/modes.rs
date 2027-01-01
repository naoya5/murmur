//! Local named modes. Creating or editing one does not change the active mode.
use murmur_core::{
    Language,
    settings::{DictationStyle, ModeError, NamedDictationMode},
    text::{FormatOptions, format},
};
use murmur_runtime::settings_apply::ModeChange;
use rune::{El, TextEdit, col, row, text};
use rune_kit::TextInput;

use crate::{
    main_window::Main,
    theme::{Tokens, space, text as type_},
    ui,
};

#[derive(Default)]
pub(super) struct Editor {
    draft: Option<Draft>,
    name_input: TextEdit,
    shortcut_input: TextEdit,
    confirm_remove: Option<u64>,
    busy: bool,
}

#[derive(Default)]
struct Draft {
    id: Option<u64>,
    style: DictationStyle,
    expected: murmur_core::settings::DictationModes,
    development_prompt: bool,
}

const STYLES: [DictationStyle; 3] = [
    DictationStyle::Plain,
    DictationStyle::Casual,
    DictationStyle::Polished,
];

fn begin(main: &mut Main, mode: Option<&NamedDictationMode>) {
    if main.settings_ui.modes.busy {
        return;
    }
    let mut draft = Draft {
        expected: main.settings().dictation_modes.clone(),
        ..Draft::default()
    };
    let mut shortcut_input = TextEdit::default();
    let mut name_input = TextEdit::default();
    if let Some(mode) = mode {
        draft.id = Some(mode.id);
        name_input.replace_text(&mode.name);
        draft.style = mode.style;
        shortcut_input.replace_text(mode.shortcut.as_deref().unwrap_or_default());
        draft.development_prompt = mode.development_prompt;
    }
    main.settings_ui.modes = Editor {
        draft: Some(draft),
        name_input,
        shortcut_input,
        confirm_remove: None,
        busy: false,
    };
}

/// Only one submitted operation is outstanding. The durable catalog stays visible until the
/// worker confirms success, so the new ID cannot be selected or edited before it exists.
fn submit(main: &mut Main, change: ModeChange) {
    if main.settings_ui.modes.busy {
        return;
    }
    main.settings_ui.open = None;
    main.settings_ui.modes.busy = true;
    let reset_editor = !matches!(&change, ModeChange::Select(_));
    let expected = if matches!(change, ModeChange::Save { .. }) {
        main.settings_ui
            .modes
            .draft
            .as_ref()
            .map(|d| d.expected.clone())
    } else {
        None
    }
    .unwrap_or_else(|| main.settings().dictation_modes.clone());
    main.write_mode_change(expected, change, move |main, saved| {
        main.settings_ui.modes.busy = false;
        if saved && reset_editor {
            main.settings_ui.modes = Editor::default();
        }
    });
}

fn save(main: &mut Main) {
    if main.settings_ui.modes.busy {
        return;
    }
    let Some(draft) = &main.settings_ui.modes.draft else {
        return;
    };
    let (id, name, style) = (
        draft.id,
        main.settings_ui.modes.name_input.text.clone(),
        draft.style,
    );
    if let Err(error) = main.settings().dictation_modes.check_edit(id, &name) {
        let words = main.t().modes();
        main.toast(match error {
            ModeError::Name => words.invalid_name,
            ModeError::Duplicate => words.duplicate,
            ModeError::Limit => words.limit,
            ModeError::Missing => words.missing,
        });
        return;
    }
    let value = main.settings_ui.modes.shortcut_input.text.trim();
    let shortcut = (!value.is_empty()).then(|| value.to_owned());
    let development_prompt = draft.development_prompt;
    submit(
        main,
        ModeChange::Save {
            id,
            name,
            style,
            shortcut,
            development_prompt,
        },
    );
}

fn form(main: &Main, t: Tokens, draft: &Draft) -> El {
    let words = main.t().modes();
    let profile = main.t().profiles();
    let common = main.t().common;
    let (remove_fillers, add_final_punctuation) = draft.style.formatting();
    let sample = format(
        words.sample,
        if main.t().locale.tight() {
            Language::Ja
        } else {
            Language::En
        },
        &FormatOptions {
            remove_fillers,
            add_final_punctuation,
            apply_dictionary: false,
        },
        &[],
    );
    let busy = main.settings_ui.modes.busy;
    let name = TextInput::new(&main.settings_ui.modes.name_input)
        .label(words.name)
        .placeholder(words.example)
        .width(None)
        .disabled(busy)
        .on_edit(|main: &mut Main| &mut main.settings_ui.modes.name_input)
        .on_submit(|main: &mut Main, _| save(main))
        .build(&main.kit())
        .key("settings-mode-name");
    col()
        .key("settings-mode-form")
        .w_full()
        .padding(space::S3)
        .gap(space::S2)
        .child(text(words.name).font(type_::SMALL).color(t.ink2))
        .child(name)
        .child(text(words.shortcut).font(type_::SMALL).color(t.ink2))
        .child(
            TextInput::new(&main.settings_ui.modes.shortcut_input)
                .label(words.shortcut)
                .placeholder("Ctrl+Shift+D")
                .width(None)
                .disabled(busy)
                .on_edit(|m: &mut Main| &mut m.settings_ui.modes.shortcut_input)
                .build(&main.kit())
                .key("settings-mode-shortcut"),
        )
        .child(ui::hint(t, words.shortcut_hint))
        .child(ui::segmented(
            t,
            "settings-mode-output",
            words.output,
            &words.outputs,
            usize::from(draft.development_prompt),
            busy,
            |m: &mut Main, i| {
                if !m.settings_ui.modes.busy
                    && let Some(d) = &mut m.settings_ui.modes.draft
                {
                    d.development_prompt = i == 1;
                }
            },
        ))
        .child(if draft.development_prompt {
            ui::hint(t, words.prompt_hint)
        } else {
            col()
                .child(ui::segmented(
                    t,
                    "settings-mode-style",
                    profile.style,
                    &profile.styles,
                    draft.style as usize,
                    busy,
                    |m: &mut Main, i| {
                        if !m.settings_ui.modes.busy
                            && let (Some(d), Some(style)) =
                                (&mut m.settings_ui.modes.draft, STYLES.get(i))
                        {
                            d.style = *style;
                        }
                    },
                ))
                .child(ui::hint(
                    t,
                    format!("{}: {} → {}", words.preview, words.sample, sample),
                ))
        })
        .child(
            row()
                .gap(space::S2)
                .child(ui::button(
                    t,
                    "settings-mode-save",
                    common.save,
                    true,
                    busy,
                    save,
                ))
                .child(ui::button(
                    t,
                    "settings-mode-cancel",
                    common.cancel,
                    false,
                    busy,
                    |m: &mut Main| {
                        if !m.settings_ui.modes.busy {
                            m.settings_ui.modes.draft = None;
                        }
                    },
                )),
        )
}

pub(super) fn panel(main: &Main, t: Tokens) -> El {
    const KEY: &str = "settings-modes";
    let words = main.t().modes();
    let common = main.t().common;
    let modes = &main.settings().dictation_modes;
    let busy = main.settings_ui.modes.busy;
    let ids: Vec<_> = std::iter::once(None)
        .chain(modes.entries.iter().map(|m| Some(m.id)))
        .collect();
    let selected = ids
        .iter()
        .position(|id| *id == modes.active_id)
        .unwrap_or(0);
    let options: Vec<_> = std::iter::once(("auto".to_owned(), words.automatic.to_owned()))
        .chain(
            modes
                .entries
                .iter()
                .map(|m| (m.id.to_string(), m.name.clone())),
        )
        .collect();
    let picker = ui::select(
        t,
        "settings-modes-dropdown".to_owned(),
        words.active,
        &options,
        selected,
        main.settings_ui.open == Some(KEY),
        busy || modes.entries.is_empty(),
        |m: &mut Main| {
            if !m.settings_ui.modes.busy {
                m.settings_ui.open = (m.settings_ui.open != Some(KEY)).then_some(KEY);
            }
        },
        move |m: &mut Main, index| {
            m.settings_ui.open = None;
            if let Some(id) = ids.get(index).copied() {
                submit(m, ModeChange::Select(id));
            }
        },
    );
    let mut rows = vec![super::row_plain(
        t,
        None,
        KEY,
        words.active,
        Some(words.hint),
        picker,
    )];
    if busy {
        rows.push(ui::hint(t, words.saving));
    }
    let styles = main.t().profiles().styles;
    for mode in &modes.entries {
        let id = mode.id;
        let buttons = if main.settings_ui.modes.confirm_remove == Some(id) {
            row()
                .gap(space::S2)
                .flex_wrap()
                .child(ui::button(
                    t,
                    format!("mode-confirm-{id}"),
                    words.confirm_remove,
                    false,
                    busy,
                    move |m: &mut Main| {
                        if m.settings_ui.modes.confirm_remove == Some(id) {
                            submit(m, ModeChange::Remove(id));
                        }
                    },
                ))
                .child(ui::button(
                    t,
                    format!("mode-keep-{id}"),
                    common.cancel,
                    false,
                    busy,
                    |m: &mut Main| {
                        if !m.settings_ui.modes.busy {
                            m.settings_ui.modes.confirm_remove = None;
                        }
                    },
                ))
        } else {
            row()
                .gap(space::S2)
                .flex_wrap()
                .child(
                    ui::button(
                        t,
                        format!("mode-edit-{id}"),
                        common.edit,
                        false,
                        busy,
                        move |m: &mut Main| {
                            let found = m
                                .settings()
                                .dictation_modes
                                .entries
                                .iter()
                                .find(|x| x.id == id)
                                .cloned();
                            if let Some(entry) = found {
                                begin(m, Some(&entry));
                            }
                        },
                    )
                    .label(format!("{}: {}", common.edit, mode.name)),
                )
                .child(
                    ui::button(
                        t,
                        format!("mode-remove-{id}"),
                        common.delete,
                        false,
                        busy,
                        move |m: &mut Main| {
                            if !m.settings_ui.modes.busy {
                                m.settings_ui.modes.draft = None;
                                m.settings_ui.modes.confirm_remove = Some(id);
                            }
                        },
                    )
                    .label(format!("{}: {}", common.delete, mode.name)),
                )
        };
        rows.push(ui::setting_row(
            t,
            format!("mode-row-{id}"),
            mode.name.clone(),
            Some(
                [
                    if mode.development_prompt {
                        words.outputs[1]
                    } else {
                        styles[mode.style as usize]
                    }
                    .to_owned(),
                    mode.shortcut
                        .as_deref()
                        .map(crate::hotkey::display_accelerator)
                        .unwrap_or_default(),
                ]
                .into_iter()
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>()
                .join(" · "),
            ),
            None,
            None,
            buttons,
            super::no_press::<Main>(),
        ));
        if mode
            .shortcut
            .as_deref()
            .is_some_and(|key| main.mode_shortcut_unavailable(id, key))
        {
            rows.push(ui::hint(t, words.shortcut_unavailable));
        }
    }
    if let Some(draft) = &main.settings_ui.modes.draft {
        rows.push(form(main, t, draft));
    } else {
        rows.push(row().padding(space::S3).child(ui::button(
            t,
            "settings-mode-new",
            words.new,
            false,
            busy,
            |m: &mut Main| begin(m, None),
        )));
    }
    ui::group(t, Some(words.title), rows)
}
