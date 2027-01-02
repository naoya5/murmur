//! Set up labels for the manual, copy-only History preview. This has no browser adapter.
use murmur_core::settings::{DictationStyle, manual_sites};
use murmur_runtime::settings_apply::SiteEdit;
use rune::{El, TextEdit, col, row, text};
use rune_kit::TextInput;

use crate::main_window::Main;
use crate::theme::{Tokens, space, text as ty};
use crate::ui;

#[derive(Default)]
pub(crate) struct Editor {
    host: TextEdit,
    style: DictationStyle,
}

fn add(main: &mut Main) {
    if !main.settings().history_reformat_enabled || main.history.reformat_saving {
        return;
    }
    let host = main
        .settings_ui
        .site_editor
        .host
        .text
        .trim()
        .to_ascii_lowercase();
    if !manual_sites::valid_host(&host) {
        main.toast(main.t().manual_site().invalid);
        return;
    }
    let sites = main.settings().manual_sites.entries();
    if sites.len() >= manual_sites::LIMIT || sites.iter().any(|s| s.host == host) {
        main.toast(main.t().manual_site().failed);
        return;
    }
    let style = main.settings_ui.site_editor.style;
    main.settings_ui.site_editor = Editor::default();
    main.write_manual_site(SiteEdit::Add(host, style));
}

pub(super) fn panel(main: &Main, t: Tokens) -> El {
    let words = main.t().manual_site();
    let profiles = main.t().profiles();
    let mut rows = vec![ui::hint(t, words.hint)];
    if main.settings().history_reformat_enabled && !main.history.reformat_saving {
        let editor = &main.settings_ui.site_editor;
        rows.push(
            col()
                .w_full()
                .padding(space::S3)
                .gap(space::S2)
                .child(text(words.host).font(ty::SMALL).color(t.ink2))
                .child(
                    TextInput::new(&editor.host)
                        .label(words.host)
                        .placeholder("docs.example.com")
                        .width(None)
                        .on_edit(|m: &mut Main| &mut m.settings_ui.site_editor.host)
                        .on_submit(|m: &mut Main, _| add(m))
                        .build(&main.kit())
                        .key("site-host-input"),
                )
                .child(
                    row()
                        .flex_wrap()
                        .gap(space::S2)
                        .child(ui::segmented(
                            t,
                            "site-style",
                            profiles.style,
                            &profiles.styles,
                            editor.style as usize,
                            false,
                            |m: &mut Main, i| {
                                if let Some(&style) = [
                                    DictationStyle::Plain,
                                    DictationStyle::Casual,
                                    DictationStyle::Polished,
                                ]
                                .get(i)
                                {
                                    m.settings_ui.site_editor.style = style;
                                }
                            },
                        ))
                        .child(ui::button(
                            t,
                            "site-add",
                            profiles.add,
                            false,
                            main.settings().manual_sites.entries().len() >= manual_sites::LIMIT,
                            add,
                        )),
                ),
        );
    }
    for site in main.settings().manual_sites.entries() {
        let id = site.id;
        let delete = main.t().common.delete;
        rows.push(
            row()
                .w_full()
                .flex_wrap()
                .padding(space::S3)
                .gap(space::S2)
                .child(
                    text(format!(
                        "{} · {}",
                        site.host, profiles.styles[site.style as usize]
                    ))
                    .color(t.ink)
                    .wrap(),
                )
                .child(
                    ui::button(
                        t,
                        format!("site-remove-{id}"),
                        delete,
                        false,
                        false,
                        move |m: &mut Main| m.write_manual_site(SiteEdit::Remove(id)),
                    )
                    .label(format!("{delete}: {}", site.host)),
                ),
        );
    }
    ui::group(t, Some(words.title), rows).key("manual-site-settings")
}
