//! Real Rune controls and the macOS plist parser; the chooser answers use synthetic packages.
use super::*;
use std::fs;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};

use murmur_core::settings::DictationStyle;
use murmur_runtime::adapters::profile_bundle::selected_bundle_id;

fn package(root: &Path, name: &str, kind: &str, id: &str) -> PathBuf {
    let app = root.join(name);
    let contents = app.join("Contents");
    fs::create_dir_all(&contents).unwrap();
    fs::write(
        contents.join("Info.plist"),
        format!(
            r#"<?xml version="1.0" encoding="UTF-8"?><plist version="1.0"><dict>
<key>CFBundlePackageType</key><string>{kind}</string>
<key>CFBundleIdentifier</key>{id}</dict></plist>"#
        ),
    )
    .unwrap();
    app
}

fn choose(screen: &mut Screen, answer: Option<PathBuf>) {
    screen.press("settings-profile-choose");
    let (kind, options) = screen.rt.file_dialog().expect("native open request");
    assert_eq!(kind, rune::FileDialogKind::Open);
    assert_eq!(options.filters[0].1, ["app"]);
    screen.rt.resolve_file_dialog(answer).unwrap();
    screen.settle();
}

#[test]
fn picker_drafts_then_saves_exact_profiles_without_paths_in_both_languages() {
    for language in [UiLanguage::Ja, UiLanguage::En] {
        let mut screen = Screen::sized(
            "profile-picker",
            Settings {
                ui_language: language,
                onboarding_completed: true,
                ..Settings::default()
            },
            &[],
            (980., 1300.),
        );
        let mail = package(
            screen._scratch.path(),
            "Fixture Mail.app",
            "APPL",
            "<string>com.apple.mail</string>",
        );
        let slack = package(
            screen._scratch.path(),
            "Fixture Chat.app",
            "APPL",
            "<string>com.tinyspeck.slackmacgap</string>",
        );
        screen.press("nav-settings");
        screen.press(&format!("tab-{}", screen.rt.state.t().settings.output));
        assert!(!screen.has("settings-profile-choose"));
        screen.press("settings-profiles");
        screen.press("settings-profile-bundle");
        screen.rt.ime(Ime::Commit("example.Manual".into()));
        choose(&mut screen, None);
        assert!(screen.text().contains("example.Manual"));
        choose(&mut screen, Some(slack.with_extension("txt")));
        assert!(screen.text().contains("example.Manual"));
        let before = fs::read(&screen.services.paths().settings).unwrap();
        choose(&mut screen, Some(mail.clone()));
        assert!(screen.text().contains("com.apple.mail"));
        assert_eq!(
            before,
            fs::read(&screen.services.paths().settings).unwrap(),
            "picking alone never saves a setting"
        );
        let style_key = |s: &Screen, i: usize| {
            format!(
                "settings-profile-draft-style/segments/segment-{}",
                s.rt.state.t().profiles().styles[i]
            )
        };
        screen.press(&style_key(&screen, 2));
        screen.press("settings-profile-add");
        let renamed = mail.with_file_name("Renamed Mail.app");
        fs::rename(&mail, &renamed).unwrap();
        screen.press("settings-profile-bundle");
        screen.rt.ime(Ime::Commit("example.Manual".into()));
        choose(&mut screen, Some(renamed));
        assert!(
            screen
                .text()
                .contains(screen.rt.state.t().profiles().already_added)
        );
        assert!(
            screen.text().contains("example.Manual"),
            "duplicate selection preserves draft"
        );
        choose(&mut screen, Some(slack.clone()));
        screen.press(&style_key(&screen, 1));
        screen.press("settings-profile-add");
        let bytes = fs::read_to_string(&screen.services.paths().settings).unwrap();
        let settings = Settings::migrate(&bytes).unwrap();
        assert_eq!(settings.dictation_profiles.len(), 2);
        assert_eq!(
            settings.dictation_style("com.apple.mail"),
            Some(DictationStyle::Polished)
        );
        assert_eq!(
            settings.dictation_style("com.tinyspeck.slackmacgap"),
            Some(DictationStyle::Casual)
        );
        assert_eq!(settings.dictation_style("com.apple.Mail"), None);
        assert!(!bytes.contains("Fixture Chat") && !bytes.contains("Renamed Mail"));
        // A stale dialog answer, even after opt-in is turned back on, is not a new choice.
        let other = package(
            screen._scratch.path(),
            "Other.app",
            "APPL",
            "<string>example.Late</string>",
        );
        screen.press("settings-profile-choose");
        // Model two optimistic switch clicks before *either* disk write acknowledges them.
        // Main::save uses this exact display path synchronously, before starting its worker.
        screen.update(|main| {
            let mut settings = main.settings().clone();
            settings.dictation_profiles_enabled = false;
            main.display_settings(&settings);
            settings.dictation_profiles_enabled = true;
            main.display_settings(&settings);
        });
        screen.rt.resolve_file_dialog(Some(other)).unwrap();
        screen.settle();
        assert!(!screen.text().contains("example.Late"));
    }
}

#[test]
fn selected_app_requires_bounded_regular_native_application_metadata() {
    let screen = Screen::open("profile-package", &[]);
    let root = screen._scratch.path();
    let valid = package(
        root,
        "Valid.app",
        "APPL",
        "<string>example.Calculator</string>",
    );
    let plist = valid.join("Contents/Info.plist");
    // Native apps use binary plists as well as XML. Convert only our synthetic fixture.
    assert!(
        std::process::Command::new("/usr/bin/plutil")
            .args(["-convert", "binary1"])
            .arg(&plist)
            .status()
            .unwrap()
            .success()
    );
    assert_eq!(
        selected_bundle_id(&valid).as_deref(),
        Some("example.Calculator")
    );
    for (name, kind, id) in [
        ("Plugin.app", "BNDL", "<string>example.Plugin</string>"),
        ("WrongType.app", "APPL", "<integer>123</integer>"),
        ("InvalidID.app", "APPL", "<string>example/bad</string>"),
        ("NotAnApp.bundle", "APPL", "<string>example.NonApp</string>"),
    ] {
        assert_eq!(selected_bundle_id(&package(root, name, kind, id)), None);
    }
    let implicit = root.join("Implicit.app");
    fs::create_dir_all(implicit.join("Contents")).unwrap();
    let implicit_plist = implicit.join("Contents/Info.plist");
    fs::write(&implicit_plist, br#"<plist version="1.0"><dict><key>CFBundleIdentifier</key><string>example.Implicit</string></dict></plist>"#).unwrap();
    assert_eq!(
        selected_bundle_id(&implicit).as_deref(),
        Some("example.Implicit")
    );
    fs::write(&implicit_plist, br#"<plist version="1.0"><dict><key>CFBundleIdentifier</key><string>example.Implicit</string><key>CFBundlePackageType</key><integer>1</integer></dict></plist>"#).unwrap();
    assert_eq!(selected_bundle_id(&implicit), None);
    let link = root.join("Link.app");
    symlink(&valid, &link).unwrap();
    assert_eq!(selected_bundle_id(&link), None);
    let redirect = root.join("Redirect.app");
    fs::create_dir(&redirect).unwrap();
    symlink(valid.join("Contents"), redirect.join("Contents")).unwrap();
    assert_eq!(selected_bundle_id(&redirect), None);
    let other = root.join("Metadata.app");
    fs::create_dir_all(other.join("Contents")).unwrap();
    symlink(&plist, other.join("Contents/Info.plist")).unwrap();
    assert_eq!(selected_bundle_id(&other), None);
    fs::write(&plist, b"not a plist").unwrap();
    assert_eq!(selected_bundle_id(&valid), None);
    fs::File::create(&plist)
        .unwrap()
        .set_len(3 * 1024 * 1024)
        .unwrap();
    assert_eq!(selected_bundle_id(&valid), None);
}

#[test]
fn picker_is_reachable_at_minimum_size_with_no_clipped_button() {
    for language in [UiLanguage::En, UiLanguage::Ja] {
        let mut screen = Screen::sized(
            "profile-picker-minimum",
            Settings {
                ui_language: language,
                onboarding_completed: true,
                dictation_profiles_enabled: true,
                ..Settings::default()
            },
            &[],
            (720., 480.),
        );
        screen.press("nav-settings");
        screen.press(&format!("tab-{}", screen.rt.state.t().settings.output));
        screen.rt.update(|_, tx| {
            tx.scroll_into_view_in("settings-tab-panel", "settings-profile-choose");
            tx.focus("settings-profile-choose", true);
        });
        screen.settle();
        assert!(screen.rt.elements().iter().any(|el| {
            let [x, y, w, h] = el.visible;
            el.key.as_deref() == Some("settings-profile-choose")
                && el.focused
                && el.focus_visible
                && w >= 65.
                && h >= 24.
                && x >= 0.
                && y >= 0.
                && x + w <= 720.
                && y + h <= 480.
        }));
        // On macOS Space presses the focused button; Return activates the default button.
        screen.key(Key::Text(" ".into()));
        assert!(screen.rt.file_dialog().is_some());
        screen.rt.resolve_file_dialog(None).unwrap();
    }
}

/// An opt-in, GPU-rendered screen with synthetic settings, not a screenshot of the user's apps.
#[test]
#[ignore = "renders profile picker UI to MURMUR_DESKTOP_SHOTS"]
fn render_profile_picker_fixture() {
    use murmur_core::settings::AppDictationProfile;
    let out = PathBuf::from(std::env::var_os("MURMUR_DESKTOP_SHOTS").unwrap());
    let screen = Screen::sized(
        "profile-picker-preview",
        Settings {
            ui_language: UiLanguage::Ja,
            onboarding_completed: true,
            dictation_profiles_enabled: true,
            dictation_profiles: vec![
                AppDictationProfile {
                    bundle_id: "com.apple.mail".into(),
                    style: DictationStyle::Polished,
                },
                AppDictationProfile {
                    bundle_id: "com.tinyspeck.slackmacgap".into(),
                    style: DictationStyle::Casual,
                },
            ],
            ..Settings::default()
        },
        &[],
        SIZE,
    );
    let host = Arc::downgrade(&screen._host);
    let services = screen.services.clone();
    let args = [
        "--size".into(),
        "980x1180".into(),
        "--theme".into(),
        "dark".into(),
        "--scale".into(),
        "1.5".into(),
        "--snap".into(),
        out.join("profile-picker-ja.png").to_str().unwrap().into(),
        "--settle".into(),
    ];
    rune::try_run_windows_with_args(rune::RunOptions { accessory: true }, args, move |_| {
        let app = rune::App::new(spec())
            .titlebar(rune::Titlebar::new(30.))
            .init(move || {
                let mut main = Main::attached(services.clone(), host.clone());
                main.set_tab(Tab::Settings);
                main.settings_ui.select_tab(settings::SettingsTab::Output);
                main
            });
        vec![rune::AnyWindowSpec::from(rune::WindowSpec::from_app(
            "profiles-preview",
            app,
        ))]
    })
    .unwrap();
}
