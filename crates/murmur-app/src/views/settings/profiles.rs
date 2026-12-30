//! The opt-in app dictation profile editor. Only explicitly added bundle IDs are persisted.

use murmur_core::settings::{
    AppDictationProfile, DictationStyle, MAX_DICTATION_PROFILES, valid_profile_bundle_id,
};
use rune::{El, col, row, text};
use rune_kit::TextInput;

use crate::main_window::Main;
use crate::theme::{Tokens, space, text as type_};
use crate::ui;

const STYLES: [DictationStyle; 3] = [
    DictationStyle::Plain,
    DictationStyle::Casual,
    DictationStyle::Polished,
];

fn add_profile(main: &mut Main) {
    let words = main.t().profiles();
    let id = main.settings_ui.profile_bundle.text.trim();
    let settings = main.settings();
    if !settings.dictation_profiles_enabled {
        return;
    }
    if !valid_profile_bundle_id(id) {
        main.toast(words.invalid_id);
        return;
    }
    if settings
        .dictation_profiles
        .iter()
        .any(|p| p.bundle_id == id)
    {
        main.toast(words.already_added);
        return;
    }
    if settings.dictation_profiles.len() >= MAX_DICTATION_PROFILES {
        main.toast(words.limit);
        return;
    }
    let profile = AppDictationProfile {
        bundle_id: id.to_owned(),
        style: main.settings_ui.profile_style,
    };
    main.settings_ui.invalidate_profile_pick();
    main.settings_ui.profile_bundle.replace_text("");
    main.save(move |settings| settings.dictation_profiles.push(profile));
}

#[cfg(target_os = "macos")]
fn choose_app(main: &mut Main, tx: &mut rune::Tx) {
    use super::SettingsTab;
    use crate::main_window::Tab;
    use murmur_runtime::adapters::profile_bundle::selected_bundle_id;

    main.settings_ui.invalidate_profile_pick();
    let generation = main.settings_ui.profile_pick_generation;
    let current = move |main: &Main| {
        main.settings_ui.profile_pick_generation == generation
            && main.tab() == Tab::Settings
            && main.settings_ui.tab() == SettingsTab::Output
            && main.settings().dictation_profiles_enabled
    };
    tx.open_file(
        rune::FileDialogOptions {
            title: main.t().profiles().choose.to_owned(),
            directory: Some("/Applications".into()),
            ..Default::default()
        }
        .filter(".app", &["app"]),
        move |main: &mut Main, answer, _| {
            if !current(main) {
                return;
            }
            let path = match answer {
                Ok(Some(path)) => path,
                Ok(None) => return,
                Err(_) => return main.toast(main.t().profiles().invalid_app),
            };
            main.run(
                move || selected_bundle_id(&path),
                move |main, id| {
                    if !current(main) {
                        return;
                    }
                    match id {
                        None => main.toast(main.t().profiles().invalid_app),
                        Some(id)
                            if main
                                .settings()
                                .dictation_profiles
                                .iter()
                                .any(|p| p.bundle_id == id) =>
                        {
                            main.toast(main.t().profiles().already_added)
                        }
                        Some(id) => main.settings_ui.profile_bundle.replace_text(id),
                    }
                },
            );
        },
    );
}

pub(super) fn panel(main: &Main, t: Tokens) -> El {
    let words = main.t().profiles();
    let settings = main.settings();
    let mut rows = vec![super::switch_row(
        t,
        Some(ui::Icon::Keyboard),
        "settings-profiles",
        words.enabled,
        Some(words.hint),
        settings.dictation_profiles_enabled,
        |settings, on| settings.dictation_profiles_enabled = on,
    )];
    if settings.dictation_profiles_enabled {
        let draft = TextInput::new(&main.settings_ui.profile_bundle)
            .label(words.bundle)
            .placeholder("com.apple.TextEdit")
            .width(None)
            .on_edit(|main: &mut Main| {
                main.settings_ui.invalidate_profile_pick();
                &mut main.settings_ui.profile_bundle
            })
            .on_submit(|main: &mut Main, _| add_profile(main))
            .build(&main.kit())
            .key("settings-profile-bundle");
        let label = text(words.bundle).font(type_::SMALL).color(t.ink2);
        #[cfg(target_os = "macos")]
        let label = row()
            .w_full()
            .items_center()
            .justify_between()
            .flex_wrap()
            .gap(space::S2)
            .child(label)
            .child(ui::button_tx(
                t,
                "settings-profile-choose",
                words.choose,
                false,
                false,
                choose_app,
            ));
        rows.push(
            col()
                .key("settings-profile-add-form")
                .w_full()
                .padding(space::S3)
                .gap(space::S2)
                .child(label)
                .child(draft)
                .child(
                    row()
                        .w_full()
                        .flex_wrap()
                        .gap(space::S2)
                        .child(ui::segmented(
                            t,
                            "settings-profile-draft-style",
                            words.style,
                            &words.styles,
                            main.settings_ui.profile_style as usize,
                            false,
                            |main: &mut Main, index| {
                                if let Some(style) = STYLES.get(index) {
                                    main.settings_ui.profile_style = *style;
                                }
                            },
                        ))
                        .child(ui::button(
                            t,
                            "settings-profile-add",
                            words.add,
                            false,
                            false,
                            add_profile,
                        )),
                ),
        );
        for (index, profile) in settings.dictation_profiles.iter().enumerate() {
            let id = profile.bundle_id.clone();
            let for_style = id.clone();
            let remove = main.t().common.delete;
            let remove_label = format!("{remove}: {}", profile.bundle_id);
            rows.push(
                col()
                    .key(format!("settings-profile-row-{index}"))
                    .w_full()
                    .padding(space::S3)
                    .gap(space::S2)
                    .child(
                        text(profile.bundle_id.clone())
                            .font(type_::BODY_STRONG)
                            .color(t.ink)
                            .wrap(),
                    )
                    .child(
                        row()
                            .w_full()
                            .flex_wrap()
                            .gap(space::S2)
                            .child(ui::segmented(
                                t,
                                format!("settings-profile-style-{index}"),
                                words.style,
                                &words.styles,
                                profile.style as usize,
                                false,
                                move |main: &mut Main, index| {
                                    let Some(style) = STYLES.get(index).copied() else {
                                        return;
                                    };
                                    let target = for_style.clone();
                                    main.save(move |settings| {
                                        if let Some(profile) = settings
                                            .dictation_profiles
                                            .iter_mut()
                                            .find(|p| p.bundle_id == target)
                                        {
                                            profile.style = style;
                                        }
                                    });
                                },
                            ))
                            .child(
                                ui::button(
                                    t,
                                    format!("settings-profile-remove-{index}"),
                                    remove,
                                    false,
                                    false,
                                    move |main: &mut Main| {
                                        let target = id.clone();
                                        main.save(move |settings| {
                                            settings
                                                .dictation_profiles
                                                .retain(|p| p.bundle_id != target)
                                        });
                                    },
                                )
                                .label(remove_label),
                            ),
                    ),
            );
        }
    }
    ui::group(t, Some(words.title), rows)
}
