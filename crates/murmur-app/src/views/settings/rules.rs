//! Edit one assignment at a time. The sample never comes from History or the clipboard.
use murmur_core::Language;
use murmur_core::output_rules::{Recipe, Step, Target};
use murmur_core::settings::{DictationStyle, Settings};
use rune::{El, TextEdit, col, row, text};
use rune_kit::TextInput;

use crate::main_window::Main;
use crate::theme::{Tokens, space, text as type_};
use crate::ui;

const KEY: &str = "settings-output-rules-target";
const MAX_SAMPLE_BYTES: usize = 4096;

struct Draft {
    target: Target,
    style: DictationStyle,
    original: Recipe,
    steps: Recipe,
    language: Language,
}

#[derive(Default)]
pub(crate) struct Editor {
    draft: Option<Draft>,
    sample: TextEdit,
    result: Option<String>,
}

impl Editor {
    pub(crate) fn close(&mut self) {
        *self = Self::default();
    }

    pub(crate) fn reconcile(&mut self, old: &Settings, new: &Settings) {
        if let Some(draft) = &self.draft {
            if draft.target.style(new) != Some(draft.style)
                || new.output_rules.get(&draft.target) != draft.original
            {
                self.close();
            } else if old.dictionary != new.dictionary {
                self.result = None;
            }
        }
    }
}

fn begin(main: &mut Main, target: Target) {
    let s = main.settings();
    let Some(style) = target.style(s) else {
        return;
    };
    let original = s.output_rules.get(&target);
    let language = s.language;
    let example = main.t().rules().example[usize::from(language == Language::En)];
    let editor = &mut main.settings_ui.rules;
    editor.close();
    editor.draft = Some(Draft {
        target,
        style,
        original,
        steps: original,
        language,
    });
    editor.sample.replace_text(example);
}

fn edit_steps(main: &mut Main, f: impl FnOnce(&mut Recipe)) {
    let editor = &mut main.settings_ui.rules;
    if let Some(draft) = &mut editor.draft {
        editor.result = None;
        f(&mut draft.steps);
    }
}

fn try_rules(main: &mut Main) {
    let editor = &main.settings_ui.rules;
    let Some(draft) = &editor.draft else {
        return;
    };
    if draft.steps.empty() {
        return;
    }
    if editor.sample.text.len() > MAX_SAMPLE_BYTES {
        main.toast(main.t().rules().size);
        return;
    }
    let result = draft.steps.run(
        &editor.sample.text,
        draft.language,
        draft.style,
        &main.settings().dictionary,
    );
    main.settings_ui.rules.result = Some(result);
}

fn save(main: &mut Main) {
    let Some(draft) = main.settings_ui.rules.draft.take() else {
        return;
    };
    main.settings_ui.rules.close();
    main.write_recipe(draft.target, draft.style, draft.original, draft.steps);
}

fn form(main: &Main, t: Tokens, draft: &Draft) -> El {
    let words = main.t().rules();
    let common = main.t().common;
    let mut content = col()
        .w_full()
        .padding(space::S3)
        .gap(space::S2)
        .key("rules-form");
    for (i, step) in draft.steps.steps().enumerate() {
        content = content.child(
            row()
                .w_full()
                .flex_wrap()
                .gap(space::S2)
                .child(
                    text(format!("{}. {}", i + 1, words.steps[step as usize]))
                        .font(type_::BODY_STRONG)
                        .color(t.ink),
                )
                .child(ui::button(
                    t,
                    format!("rules-up-{i}"),
                    words.earlier,
                    false,
                    i == 0,
                    move |m: &mut Main| edit_steps(m, |r| r.move_up(i)),
                ))
                .child(ui::button(
                    t,
                    format!("rules-remove-{i}"),
                    common.delete,
                    false,
                    false,
                    move |m: &mut Main| edit_steps(m, |r| r.remove(i)),
                )),
        );
    }
    if draft.steps.empty() {
        content = content.child(ui::hint(t, words.off));
    }
    let mut add = row().flex_wrap().gap(space::S2);
    for step in Step::ALL {
        let label = words.steps[step as usize];
        add = add.child(
            ui::button(
                t,
                format!("rules-add-{}", step as usize),
                label,
                false,
                draft.steps.steps().any(|s| s == step),
                move |m: &mut Main| {
                    edit_steps(m, |r| {
                        r.append(step);
                    })
                },
            )
            .label(format!("{}: {label}", words.add)),
        );
    }
    let editor = &main.settings_ui.rules;
    let sample = TextInput::new(&editor.sample)
        .label(words.sample)
        .width(None)
        .on_edit(|m: &mut Main| {
            m.settings_ui.rules.result = None;
            &mut m.settings_ui.rules.sample
        })
        .on_submit(|m: &mut Main, _| try_rules(m))
        .build(&main.kit())
        .key("rules-input");
    content = content
        .child(add)
        .child(ui::segmented(
            t,
            "rules-language",
            words.language,
            &[common.japanese, common.english],
            usize::from(draft.language == Language::En),
            false,
            |m: &mut Main, index| {
                let r = &mut m.settings_ui.rules;
                if let Some(d) = &mut r.draft {
                    d.language = if index == 0 {
                        Language::Ja
                    } else {
                        Language::En
                    };
                    r.result = None;
                }
            },
        ))
        .child(text(words.sample).font(type_::SMALL).color(t.ink2))
        .child(sample)
        .child(ui::button(
            t,
            "rules-try",
            words.run,
            false,
            draft.steps.empty(),
            try_rules,
        ));
    if let Some(result) = &editor.result {
        content = content
            .child(text(words.result).font(type_::SMALL).color(t.ink2))
            .child(text(result.clone()).key("rules-result").color(t.ink).wrap());
    }
    content.child(
        row()
            .gap(space::S2)
            .child(ui::button(
                t,
                "rules-save",
                common.save,
                true,
                draft.steps == draft.original,
                save,
            ))
            .child(ui::button(
                t,
                "rules-cancel",
                common.cancel,
                false,
                false,
                |m: &mut Main| m.settings_ui.rules.close(),
            )),
    )
}

pub(super) fn panel(main: &Main, t: Tokens) -> El {
    let words = main.t().rules();
    let s = main.settings();
    let targets: Vec<_> = s
        .dictation_modes
        .entries
        .iter()
        .filter(|m| !m.development_prompt)
        .map(|m| (Target::Mode(m.id), format!("{}: {}", words.mode, m.name)))
        .chain(
            s.dictation_profiles
                .iter()
                .filter(|_| s.dictation_profiles_enabled)
                .map(|p| {
                    (
                        Target::App(p.bundle_id.clone()),
                        format!("{}: {}", words.app, p.bundle_id),
                    )
                }),
        )
        .collect();
    let draft = main.settings_ui.rules.draft.as_ref();
    let mut rows = vec![ui::hint(t, words.hint)];
    if targets.is_empty() {
        rows.push(ui::hint(t, words.empty));
    } else {
        let selected = draft
            .and_then(|d| targets.iter().position(|(target, _)| *target == d.target))
            .map_or(0, |i| i + 1);
        let options = std::iter::once(("none".to_owned(), words.choose.to_owned()))
            .chain(
                targets
                    .iter()
                    .enumerate()
                    .map(|(i, (_, name))| (i.to_string(), name.clone())),
            )
            .collect::<Vec<_>>();
        rows.push(super::row_plain(
            t,
            None,
            KEY,
            words.target,
            None,
            ui::select(
                t,
                KEY.into(),
                words.target,
                &options,
                selected,
                main.settings_ui.open == Some(KEY),
                false,
                |m: &mut Main| {
                    m.settings_ui.open = (m.settings_ui.open != Some(KEY)).then_some(KEY)
                },
                move |m: &mut Main, i| {
                    m.settings_ui.open = None;
                    if let Some((target, _)) = i.checked_sub(1).and_then(|i| targets.get(i)) {
                        begin(m, target.clone());
                    } else {
                        m.settings_ui.rules.close();
                    }
                },
            ),
        ));
    }
    if let Some(draft) = draft {
        rows.push(form(main, t, draft));
    }
    ui::group(t, Some(words.title), rows).key("settings-output-rules")
}
