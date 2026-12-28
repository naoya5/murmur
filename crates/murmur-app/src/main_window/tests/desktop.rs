//! Workspace access, minimum geometry and opt-in Mac Rune renders on fixture data.

use super::*;

/// Real Rune GPU renders of six desktop screens, with local scratch fixtures only.
#[cfg(target_os = "macos")]
#[test]
#[ignore = "renders PNGs through the native Rune GPU window path"]
fn render_desktop_fixture() {
    let out = std::path::PathBuf::from(std::env::var_os("MURMUR_DESKTOP_SHOTS").unwrap());
    let size = std::env::var("MURMUR_DESKTOP_SIZE").unwrap_or_else(|_| "1040x740".to_owned());
    let screen = meetings_screen("desktop-fixture", true, true, SIZE);
    for (index, words) in [
        "読みやすい画面にするため、設定画面の優先順位を整理しました。",
        "Bring the revised outline to the Friday review, along with two examples.",
        "静かな画面にして、必要なときだけ操作を目立たせる。",
        "Weekly review: check the copy and confirm the next handoff.",
        "参考資料を整理し、明日の打ち合わせまでにメモを共有する。",
        "決定事項と未解決の質問を見返しておきます。",
    ]
    .into_iter()
    .enumerate()
    {
        let transcript = row(&format!("synthetic-{index}"), 15 + index as i64 * 63, words);
        screen.services.store().insert_success(&transcript).unwrap();
    }
    let id = seed_meeting(&screen, 5);
    for (name, tab) in [
        ("home", Tab::Home),
        ("history", Tab::History),
        ("settings", Tab::Settings),
        ("dictionary", Tab::Dictionary),
        ("models", Tab::Models),
        ("meetings", Tab::Meetings),
    ] {
        let args = [
            "--size".into(),
            size.clone(),
            "--theme".into(),
            "dark".into(),
            "--scale".into(),
            "1.5".into(),
            "--snap".into(),
            out.join(format!("{name}.png")).to_str().unwrap().into(),
            "--settle".into(),
        ];
        let host = Arc::downgrade(&screen._host);
        let services = screen.services.clone();
        let id = id.clone();
        rune::try_run_windows_with_args(rune::RunOptions { accessory: true }, args, move |_| {
            let app = rune::App::new(spec())
                .titlebar(rune::Titlebar::new(30.0))
                .init(move || {
                    let mut main = Main::attached(services.clone(), host.clone());
                    main.set_tab(tab);
                    if tab == Tab::Meetings {
                        main.meetings_select(Some(id.clone()));
                    }
                    main
                });
            vec![rune::AnyWindowSpec::from(rune::WindowSpec::from_app(
                "murmur-desktop-fixture",
                app,
            ))]
        })
        .unwrap();
    }
}

#[test]
fn desktop_navigation_and_history_search_at_minimum_size_in_both_languages() {
    fn node<'a>(value: &'a serde_json::Value, key: &str) -> Option<&'a serde_json::Value> {
        if value["key"] == key {
            return Some(value);
        }
        value["children"]
            .as_array()?
            .iter()
            .find_map(|child| node(child, key))
    }

    for japanese in [false, true] {
        let mut screen = meetings_screen("desktop-minimum", true, japanese, (720.0, 480.0));
        let store = screen.services.store();
        store
            .insert_success(&row("search-match", 5, "青いりんご"))
            .unwrap();
        store
            .insert_success(&row("search-excluded", 4, "other entry"))
            .unwrap();
        screen.update(Main::reload);
        screen.settle();

        // Default Rune focus remains visible on keyboard traversal; click areas fit the viewport.
        screen.key(Key::Tab);
        assert!(screen.rt.elements().iter().any(|element| {
            element.key.as_deref() == Some("nav-home") && element.focus_visible
        }));
        for (tab, target) in [
            (Tab::Home, "screen-home"),
            (Tab::History, "screen-history"),
            (Tab::Meetings, "screen-meetings"),
            (Tab::Dictionary, "screen-dictionary"),
            (Tab::Models, "screen-models"),
            (Tab::Settings, "screen-settings"),
        ] {
            assert!(screen.rt.elements().iter().any(|element| {
                let [x, y, w, h] = element.visible;
                element.key.as_deref() == Some(tab.key())
                    && w >= 100.0
                    && h >= 28.0
                    && x + w <= 720.0
                    && y + h <= 480.0
            }));
            screen.press(tab.key());
            assert!(screen.has(target), "{target} is visible");
            let elements = screen.rt.elements();
            let selected_row = elements
                .iter()
                .find(|item| item.key.as_deref() == Some(tab.key()))
                .unwrap()
                .visible;
            let mut markers = elements
                .iter()
                .filter(|item| item.key.as_deref() == Some("nav-current-marker"));
            let [mx, my, mw, mh] = markers.next().unwrap().visible;
            let [rx, ry, _, rh] = selected_row;
            assert!(markers.next().is_none());
            assert!(mw > 0.0 && mh > 0.0 && mx > rx && mx + mw < rx + space::S2);
            assert!(my > ry && my + mh < ry + rh);
            let tree = screen.rt.accessibility_json();
            assert!(node(&tree, "nav-current-marker").is_none());
            assert_eq!(node(&tree, "sidebar").unwrap()["role"], "navigation");
            assert_eq!(node(&tree, tab.key()).unwrap()["current"], "page");
            assert_eq!(
                Tab::ALL
                    .iter()
                    .filter(|other| {
                        node(&tree, other.key()).is_some_and(|item| item["current"] == "page")
                    })
                    .count(),
                1
            );
        }
        assert!(
            screen
                .text()
                .contains(screen.rt.state.t().desktop().general_behavior)
        );
        screen.press("nav-history");
        for key in ["history-search", "history-search-submit", "history-clear"] {
            assert!(
                screen.rt.elements().iter().any(|element| {
                    let [x, y, w, h] = element.visible;
                    element.key.as_deref() == Some(key)
                        && w >= 28.0
                        && h >= 25.0
                        && x + w <= 720.0
                        && y + h <= 480.0
                }),
                "{key} is not reachable at minimum size"
            );
        }
        screen.press("history-search");
        screen.rt.ime(Ime::Commit("青い".into()));
        screen.settle();
        screen.press("history-search-submit");
        assert!(screen.text().contains("青いりんご"));
        assert!(!screen.text().contains("other entry"));
        screen.press("history-search");
        screen.rt.key(KeyEvent {
            key: Key::Command('a'),
            mods: rune::Mods {
                cmd: true,
                ..Default::default()
            },
        });
        screen.rt.ime(Ime::Commit("other".into()));
        screen.settle();
        screen.key(Key::Enter);
        screen.settle();
        assert!(screen.text().contains("other entry"));
        assert!(!screen.text().contains("青いりんご"));
    }
}

#[test]
fn settings_search_navigation_never_changes_settings() {
    for japanese in [false, true] {
        let mut screen = meetings_screen("settings-find", true, japanese, (720.0, 480.0));
        screen.press("nav-settings");
        let before = serde_json::to_value(&*screen.services.settings()).unwrap();
        let open = |screen: &mut Screen| {
            screen.rt.key(KeyEvent {
                key: Key::Command('k'),
                mods: rune::Mods {
                    cmd: true,
                    ..Default::default()
                },
            });
            screen.settle();
            assert!(screen.has("settings-search-input"));
        };
        open(&mut screen);
        screen
            .rt
            .ime(Ime::Preedit("ほぞんさき".into(), None, Vec::new()));
        screen.key(Key::Enter);
        assert!(
            screen.has("settings-search-input"),
            "IME Enter must not navigate"
        );
        screen.key(Key::Escape);
        assert!(
            screen.has("settings-search-input"),
            "IME Escape must not dismiss the search"
        );
        screen.rt.ime(Ime::Commit("保存先".into()));
        screen.settle();
        assert!(screen.has("setting-result-settings-meetings-export-folder"));
        screen.key(Key::Enter);
        screen.settle();
        assert!(!screen.has("settings-search-input"));
        assert_eq!(
            screen.rt.state.settings_ui.tab(),
            settings::SettingsTab::Recording
        );
        let supported = screen
            .rt
            .state
            .snapshot()
            .and_then(|s| s.meetings.as_ref())
            .is_some_and(|view| view.snapshot.supported);
        #[cfg(target_os = "macos")]
        assert!(
            supported,
            "Mac fixture must exercise the real enabled export destination"
        );
        let expected = if supported {
            "settings-meetings-export-choose"
        } else {
            "settings-meetings"
        };
        let elements = screen.rt.elements();
        assert!(
            elements.iter().any(|el| {
                el.key.as_deref() == Some(expected) && el.focused && el.focus_visible
            }),
            "setting destination did not receive visible focus: {expected}"
        );
        for (query, tab, key) in [
            (
                "Markdown",
                settings::SettingsTab::Recording,
                "settings-meetings",
            ),
            (
                "保持期間",
                settings::SettingsTab::Privacy,
                "settings-retention",
            ),
            (
                "アプリ別",
                settings::SettingsTab::Output,
                "settings-profiles",
            ),
        ] {
            open(&mut screen);
            screen.rt.ime(Ime::Commit(query.into()));
            screen.settle();
            screen.key(Key::Enter);
            screen.settle();
            assert_eq!(screen.rt.state.settings_ui.tab(), tab);
            assert!(screen.has(key));
        }
        open(&mut screen);
        screen.key(Key::Escape);
        screen.settle();
        assert!(!screen.has("settings-search-input"));
        assert!(screen.has("settings-profiles"));

        open(&mut screen);
        screen.rt.ime(Ime::Commit("model".into()));
        screen.settle();
        screen.key(Key::Down);
        screen.key(Key::Enter);
        screen.settle();
        assert!(
            screen.rt.elements().iter().any(|el| {
                el.key.as_deref() == Some("settings-unload-dropdown-trigger")
                    && el.focused
                    && el.focus_visible
            }),
            "Down then Enter must jump to the second search result"
        );
        assert!(
            screen.rt.state.settings_ui.open.is_none(),
            "navigation must not open the model dropdown"
        );
        open(&mut screen);
        screen.rt.ime(Ime::Commit("アプリ別".into()));
        screen.settle();
        screen.press("setting-result-settings-profiles");
        assert!(screen.has("settings-profiles"));
        assert!(
            !screen.has("settings-profile-add-form"),
            "clicking the result must not enable app profiles"
        );

        open(&mut screen);
        screen.rt.ime(Ime::Commit("data directory".into()));
        screen.settle();
        screen.key(Key::Enter);
        screen.settle();
        assert!(
            screen.rt.elements().iter().any(|el| {
                el.key.as_deref() == Some("settings-data-dir") && el.focused && el.focus_visible
            }),
            "read-only row must still be keyboard-focusable"
        );
        assert_eq!(
            serde_json::to_value(&*screen.services.settings()).unwrap(),
            before
        );
    }
}

/// Synthetic native captures: no live app, recording, personal settings or paths.
#[cfg(target_os = "macos")]
#[test]
#[ignore = "renders PNGs through the native Rune GPU window path"]
fn render_settings_search_fixture() {
    let out = std::path::PathBuf::from(std::env::var_os("MURMUR_DESKTOP_SHOTS").unwrap());
    for (name, size, japanese, query) in [
        ("settings-search-ja", "1040x740", true, "保存先"),
        ("settings-search-en-minimum", "720x480", false, "model"),
        ("settings-search-ja-minimum", "720x480", true, "アプリ別"),
    ] {
        let screen = meetings_screen("search-fixture", true, japanese, SIZE);
        let args = [
            "--size".into(),
            size.to_owned(),
            "--theme".into(),
            "dark".into(),
            "--scale".into(),
            "1.5".into(),
            "--snap".into(),
            out.join(format!("{name}.png")).to_str().unwrap().into(),
            "--settle".into(),
        ];
        let host = Arc::downgrade(&screen._host);
        let services = screen.services.clone();
        rune::try_run_windows_with_args(rune::RunOptions { accessory: true }, args, move |_| {
            let app = rune::App::new(spec())
                .titlebar(rune::Titlebar::new(30.0))
                .init(move || {
                    let mut main = Main::attached(services.clone(), host.clone());
                    main.set_tab(Tab::Settings);
                    main.settings_ui.search.show_fixture(query);
                    main
                });
            vec![rune::AnyWindowSpec::from(rune::WindowSpec::from_app(
                "murmur-search-fixture",
                app,
            ))]
        })
        .unwrap();
    }
}

#[test]
fn settings_search_unavailable_meetings_does_not_enable_them() {
    let mut screen = meetings_screen("settings-find-disabled", false, true, (720.0, 480.0));
    screen.press("nav-settings");
    screen.press("settings-search-open");
    screen.rt.ime(Ime::Commit("Markdown".into()));
    screen.settle();
    screen.key(Key::Enter);
    screen.settle();
    assert!(!screen.services.settings().meetings_enabled);
    assert!(!screen.has("settings-meetings-export-folder"));
    assert!(screen.rt.elements().iter().any(|el| {
        el.key.as_deref() == Some("settings-meetings") && el.focused && el.focus_visible
    }));
}
