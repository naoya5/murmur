//! A local editor for deliberately chosen development-prompt dictations.

use murmur_core::Language;
use rune::{El, TextEdit, col, el, row, text};
use rune_kit::TextArea;

use crate::i18n::PromptText;
use crate::main_window::Main;
use crate::theme::{Tokens, radius, space, text as ty};
use crate::ui;

/// The draft lives only while the preview is open, and is never logged or saved as history.
pub(crate) struct Draft {
    original: String,
    language: Language,
    pub fields: [TextEdit; 4],
    pub copy_failed: bool,
    pub return_to_other_app: bool,
}

impl Draft {
    pub fn new(original: String, language: Language, return_to_other_app: bool) -> Self {
        Self {
            original,
            language,
            fields: std::array::from_fn(|_| TextEdit::default()),
            copy_failed: false,
            return_to_other_app,
        }
    }

    /// Only explicit user entries and the unmodified original are emitted.
    pub fn prompt(&self) -> String {
        let words = PromptText::for_language(self.language == Language::Ja);
        let mut prompt = String::new();
        for (label, field) in words.fields.iter().zip(&self.fields) {
            if !field.text.trim().is_empty() {
                prompt.push_str("## ");
                prompt.push_str(label);
                prompt.push('\n');
                prompt.push_str(&field.text);
                prompt.push_str("\n\n");
            }
        }
        prompt.push_str("## ");
        prompt.push_str(words.original);
        prompt.push('\n');
        prompt.push_str(&self.original);
        prompt
    }
}

pub(crate) fn view(main: &Main, t: Tokens, draft: &Draft) -> El {
    let s = main.t();
    let words = PromptText::for_language(s.locale.tight());
    let heading = row()
        .w_full()
        .justify_between()
        .items_center()
        .child(text(words.title).font(ty::HEADING).color(t.ink))
        .child(ui::button(
            t,
            "development-prompt-close",
            s.common.close,
            false,
            false,
            Main::close_development_prompt,
        ));
    let mut content = col()
        .key("development-prompt-fields")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .gap(space::S3)
        .scroll(rune::ScrollSpec::default())
        .child(text(words.help).font(ty::SMALL).color(t.ink2).wrap())
        .child(text(words.original).font(ty::BODY_STRONG).color(t.ink))
        .child(
            text(draft.original.as_str())
                .key("development-prompt-original")
                .font(ty::BODY)
                .color(t.ink)
                .wrap(),
        );
    for (index, label) in words.fields.into_iter().enumerate() {
        let editor = TextArea::new(&draft.fields[index])
            .width(None)
            .rows(2)
            .max_height(88.0)
            .scroll_bar(true)
            .label(label)
            .placeholder(words.empty)
            .on_edit(move |main: &mut Main| main.development_prompt_field(index))
            .on_submit(move |main: &mut Main, _| {
                main.development_prompt_field(index).insert("\n");
            })
            .build(&main.kit())
            .key(format!("development-prompt-field-{index}"));
        content = content
            .child(text(label).font(ty::BODY_STRONG).color(t.ink))
            .child(editor);
    }
    let panel = col()
        .key("development-prompt-picker")
        .role("dialog")
        .label(words.title)
        .modal(true, Main::close_development_prompt)
        .w_full()
        .h_full()
        .padding(space::S4)
        .gap(space::S3)
        .radius(radius::SHEET)
        .fill(t.glass_solid)
        .border(1.0, t.glass_edge)
        .child(heading)
        .child(content)
        .child(if draft.copy_failed {
            text(words.error)
                .role("alert")
                .font(ty::SMALL)
                .color(t.red)
                .wrap()
        } else {
            el()
        })
        .child(
            row()
                .w_full()
                .justify_between()
                .child(ui::button(
                    t,
                    "development-prompt-cancel",
                    s.common.cancel,
                    false,
                    false,
                    Main::close_development_prompt,
                ))
                .child(ui::button(
                    t,
                    "development-prompt-copy",
                    words.copy,
                    true,
                    false,
                    Main::copy_development_prompt,
                )),
        );
    el().key("development-prompt-surface")
        .instant_changes()
        .transition(rune::Transition::none())
        .w_full()
        .h_full()
        .padding(space::S3)
        .child(panel)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blanks_never_supply_instructions_and_exact_original_survives() {
        for (lang, original) in [
            (
                Language::Ja,
                "UTF-8の load_model()を確認\n--cache-reuse 🚀\n",
            ),
            (Language::En, "  Fix foo::bar; keep --dry-run exactly.\n"),
        ] {
            let mut draft = Draft::new(original.to_owned(), lang, false);
            let words = PromptText::for_language(lang == Language::Ja);
            assert_eq!(draft.prompt(), format!("## {}\n{original}", words.original));
            draft.fields[0].replace_text("  user-written purpose  ");
            draft.fields[1].replace_text(" \t");
            draft.fields[2].replace_text("EXACT_MATCH");
            assert_eq!(
                draft.prompt(),
                format!(
                    "## {}\n  user-written purpose  \n\n## {}\nEXACT_MATCH\n\n## {}\n{original}",
                    words.fields[0], words.fields[2], words.original
                )
            );
        }
    }
}
