//! Local named modes. Creating or editing one does not change the active mode.
use murmur_core::{
    Language,
    settings::{DictationStyle, ModeError, NamedDictationMode},
    text::{FormatOptions, format},
};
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
    confirm_remove: Option<u64>,
}

#[derive(Default)]
struct Draft {
    id: Option<u64>,
    style: DictationStyle,
}

const STYLES: [DictationStyle; 3] = [
    DictationStyle::Plain,
    DictationStyle::Casual,
    DictationStyle::Polished,
];

fn begin(main: &mut Main, mode: Option<&NamedDictationMode>) {
    let mut draft = Draft::default();
    let mut name_input = TextEdit::default();
    if let Some(mode) = mode {
        draft.id = Some(mode.id);
        name_input.replace_text(&mode.name);
        draft.style = mode.style;
    }
    main.settings_ui.modes = Editor {
        draft: Some(draft),
        name_input,
        confirm_remove: None,
    };
}

fn save(main: &mut Main) {
    let Some(draft) = &main.settings_ui.modes.draft else {
        return;
    };
    let (id, name, style) = (
        draft.id,
        main.settings_ui.modes.name_input.text.clone(),
        draft.style,
    );
    let mut modes = main.settings().dictation_modes.clone();
    if let Err(error) = modes.save_mode(id, &name, style) {
        let words = main.t().modes();
        main.toast(match error {
            ModeError::Name => words.invalid_name,
            ModeError::Duplicate => words.duplicate,
            ModeError::Limit => words.limit,
            ModeError::Missing => words.missing,
        });
        return;
    }
    main.settings_ui.modes.draft = None;
    main.save(move |settings| settings.dictation_modes = modes);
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
    let name = TextInput::new(&main.settings_ui.modes.name_input)
        .label(words.name)
        .placeholder(words.example)
        .width(None)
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
        .child(ui::segmented(
            t,
            "settings-mode-style",
            profile.style,
            &profile.styles,
            draft.style as usize,
            false,
            |m: &mut Main, i| {
                if let (Some(d), Some(style)) = (&mut m.settings_ui.modes.draft, STYLES.get(i)) {
                    d.style = *style;
                }
            },
        ))
        .child(ui::hint(
            t,
            format!("{}: {} → {}", words.preview, words.sample, sample),
        ))
        .child(
            row()
                .gap(space::S2)
                .child(ui::button(
                    t,
                    "settings-mode-save",
                    common.save,
                    true,
                    false,
                    save,
                ))
                .child(ui::button(
                    t,
                    "settings-mode-cancel",
                    common.cancel,
                    false,
                    false,
                    |m: &mut Main| m.settings_ui.modes.draft = None,
                )),
        )
}

pub(super) fn panel(main: &Main, t: Tokens) -> El {
    const KEY: &str = "settings-modes";
    let words = main.t().modes();
    let common = main.t().common;
    let modes = &main.settings().dictation_modes;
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
        modes.entries.is_empty(),
        |m: &mut Main| {
            m.settings_ui.open = (m.settings_ui.open != Some(KEY)).then_some(KEY);
        },
        move |m: &mut Main, index| {
            m.settings_ui.open = None;
            if let Some(id) = ids.get(index).copied() {
                m.save(move |settings| settings.dictation_modes.select(id));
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
                    false,
                    move |m: &mut Main| {
                        m.settings_ui.modes = Editor::default();
                        m.save(move |settings| settings.dictation_modes.remove(id));
                    },
                ))
                .child(ui::button(
                    t,
                    format!("mode-keep-{id}"),
                    common.cancel,
                    false,
                    false,
                    |m: &mut Main| m.settings_ui.modes.confirm_remove = None,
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
                        false,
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
                        false,
                        move |m: &mut Main| {
                            m.settings_ui.modes.draft = None;
                            m.settings_ui.modes.confirm_remove = Some(id);
                        },
                    )
                    .label(format!("{}: {}", common.delete, mode.name)),
                )
        };
        rows.push(ui::setting_row(
            t,
            format!("mode-row-{id}"),
            mode.name.clone(),
            Some(styles[mode.style as usize].to_owned()),
            None,
            None,
            buttons,
            super::no_press::<Main>(),
        ));
    }
    if let Some(draft) = &main.settings_ui.modes.draft {
        rows.push(form(main, t, draft));
    } else {
        rows.push(row().padding(space::S3).child(ui::button(
            t,
            "settings-mode-new",
            words.new,
            false,
            false,
            |m: &mut Main| begin(m, None),
        )));
    }
    ui::group(t, Some(words.title), rows)
}
