//! The real Recording settings screen over a synthetic bundle and an isolated empty store.
use super::*;

#[cfg(unix)]
fn fake_bundle(screen: &mut Screen, name: &str) -> std::path::PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let bin = screen._scratch.path().join(name).join("Contents/MacOS");
    std::fs::create_dir_all(&bin).unwrap();
    let helper = bin.join("murmur");
    // Not a real program. Setup only inspects the entry; it must never launch the helper.
    std::fs::write(&helper, b"not an executable program").unwrap();
    std::fs::set_permissions(&helper, std::fs::Permissions::from_mode(0o755)).unwrap();
    let exe = bin.join("murmur-app");
    screen.update(|m| {
        m.settings_ui.device_fixture = Some(Vec::new());
        m.settings_ui.agent_setup.fixture_exe = Some(exe);
    });
    helper
}

#[test]
#[cfg(unix)]
fn read_only_setup_renders_copies_exact_preview_and_rechecks_published_grant() {
    use serde_json::{Value, json};
    let mut screen = meetings_screen("setup-guide", true, false, (1100., 2400.));
    let helper = fake_bundle(&mut screen, "試験 'a' \"b\"\\c.app");
    let path = helper.to_str().unwrap();
    screen.press("nav-settings");
    screen.press(&format!("tab-{}", i18n::EN.settings.recording));
    screen.press("settings-agent-setup");
    let en = i18n::EN.agent_setup();
    assert!(screen.text().contains(en.off));
    assert!(screen.text().contains(en.client_status));
    assert!(!screen.services.settings().meetings_agent_access);
    screen.press("agent-setup-copy");
    assert!(screen.rt.state.settings_ui.agent_setup.clipboard.is_empty());
    screen.press("agent-setup-back");
    screen.press("settings-meetings-agent-access");
    screen.press("settings-agent-setup");
    assert!(screen.text().contains(en.allowed));
    for (i, button) in ["Codex", "Claude Code", "OpenCode v2", "CLI"]
        .iter()
        .enumerate()
    {
        screen.press(&format!("segment-{button}"));
        let preview = screen.text();
        screen.press("agent-setup-copy");
        let copied = &screen.rt.state.settings_ui.agent_setup.clipboard[i];
        assert!(preview.contains(copied.as_str()));
        match i {
            0 => {
                assert_eq!(
                    copied,
                    &format!(
                        "[mcp_servers.murmur-meetings]\ncommand = {}\nargs = [\"mcp\"]",
                        serde_json::to_string(path).unwrap()
                    )
                );
            }
            1 => {
                let value: Value = serde_json::from_str(copied).unwrap();
                assert_eq!(
                    value["mcpServers"]["murmur-meetings"],
                    json!({"type":"stdio","command":path,"args":["mcp"]})
                );
            }
            2 => {
                let value: Value = serde_json::from_str(copied).unwrap();
                assert_eq!(
                    value["mcp"]["servers"]["murmur-meetings"],
                    json!({"type":"local","command":[path,"mcp"],"protocol":"legacy"})
                );
            }
            _ => assert_eq!(
                copied,
                &format!(
                    "'{}' meetings list --since 1d --limit 5 --json",
                    path.replace('\'', "'\\''")
                )
            ),
        }
    }
    use crate::views::settings::agent_setup::deferred_publication;
    let old_preview = deferred_publication(&screen.rt.state);
    screen.press("segment-Codex");
    screen.press("segment-CLI");
    screen.update(old_preview);
    assert_eq!(screen.rt.state.settings_ui.agent_setup.clipboard.len(), 4);
    let prior_visit = deferred_publication(&screen.rt.state);
    screen.press("agent-setup-back");
    screen.press("settings-agent-setup");
    screen.update(prior_visit);
    assert_eq!(screen.rt.state.settings_ui.agent_setup.clipboard.len(), 4);
    let behind_private_editor = deferred_publication(&screen.rt.state);
    screen.update_tx(|m, tx| {
        assert!(m.load_development_prompt("fixture".to_owned(), Language::En, tx, false));
    });
    screen.update(Main::close_development_prompt);
    screen.press("settings-agent-setup");
    screen.update(behind_private_editor);
    assert_eq!(screen.rt.state.settings_ui.agent_setup.clipboard.len(), 4);
    // A queued guide copy must not replace what an annotation user chose even after
    // the private reviewer is closed and the same guide reopened.
    let behind_annotation = deferred_publication(&screen.rt.state);
    let mut settings = (*screen.services.settings()).clone();
    settings.annotations_enabled = true;
    settings.annotations_review = true;
    screen.services.replace_settings(settings);
    screen.services.begin_review_epoch(7);
    let settings = screen.services.settings();
    screen.update_tx(|m, tx| {
        let review = murmur_runtime::host::AnnotationReview {
            session: 7,
            cards: vec![murmur_runtime::host::AnnotationCard {
                number: 0,
                picture: None,
                caption: "Synthetic fixture".into(),
            }],
        };
        let admission = crate::views::annotation_review::Admission::new(
            std::time::Instant::now() + std::time::Duration::from_secs(2),
        );
        assert!(m.load_annotation_review(review, settings, tx, &admission, || true));
    });
    screen.press("annotation-review-close");
    screen.press("settings-agent-setup");
    screen.update(behind_annotation);
    assert_eq!(screen.rt.state.settings_ui.agent_setup.clipboard.len(), 4);
    let before_revoke = deferred_publication(&screen.rt.state);
    // Change the actual runtime grant before the window has processed its notification.
    settings_apply::edit(&SilentHost, &screen.services, None, |s| {
        s.meetings_agent_access = false
    })
    .unwrap();
    assert!(screen.rt.state.settings().meetings_agent_access);
    screen.update(before_revoke);
    screen.press("agent-setup-copy");
    assert_eq!(screen.rt.state.settings_ui.agent_setup.clipboard.len(), 4);
    assert!(!screen.services.settings().meetings_agent_access);
}

#[test]
#[cfg(unix)]
fn guide_withholds_unsafe_or_removed_helpers_and_never_enables_meetings() {
    let mut screen = meetings_screen("guide-ja", false, true, (1100., 2400.));
    fake_bundle(&mut screen, "Fixture{env:HOME}.app");
    screen.press("nav-settings");
    screen.press(&format!("tab-{}", i18n::JA.settings.recording));
    screen.press("settings-agent-setup");
    let ja = i18n::JA.agent_setup();
    assert!(screen.text().contains(ja.off));
    assert!(screen.text().contains(ja.helper_missing));
    assert!(!screen.has("agent-setup-copy"));
    assert!(!screen.services.settings().meetings_enabled);
    screen.press("agent-setup-back");
    screen.press("settings-meetings");
    screen.press("settings-meetings-agent-access");
    let helper = fake_bundle(&mut screen, "Murmur.app");
    screen.press("settings-agent-setup");
    assert!(screen.text().contains(ja.allowed));
    std::fs::remove_file(helper).unwrap();
    screen.press("agent-setup-copy");
    assert!(screen.text().contains(ja.helper_missing));
    assert!(!screen.has("agent-setup-copy"));
    assert!(screen.rt.state.settings_ui.agent_setup.clipboard.is_empty());
}

#[test]
#[cfg(unix)]
fn preview_rejects_bidi_controls_symlinks_and_non_executable_helpers() {
    use std::os::unix::fs::{PermissionsExt, symlink};
    let mut screen = meetings_screen("setup-paths", false, false, (1100., 2400.));
    screen.update(|m| m.settings_ui.device_fixture = Some(Vec::new()));
    screen.press("nav-settings");
    screen.press(&format!("tab-{}", i18n::EN.settings.recording));
    for name in [
        "a\u{061c}b.app",
        "a\u{200e}b.app",
        "a\u{200f}b.app",
        "a\u{2067}b.app",
        "a\u{202e}b.app",
        "Non-executable.app",
        "Linked.app",
    ] {
        let helper = fake_bundle(&mut screen, name);
        if name == "Non-executable.app" {
            std::fs::set_permissions(&helper, std::fs::Permissions::from_mode(0o644)).unwrap();
        } else if name == "Linked.app" {
            let target = helper.with_file_name("unrelated");
            std::fs::rename(&helper, &target).unwrap();
            symlink(target, &helper).unwrap();
        }
        screen.press("settings-agent-setup");
        assert!(
            screen
                .text()
                .contains(i18n::EN.agent_setup().helper_missing)
        );
        assert!(!screen.has("agent-setup-copy"));
        screen.press("agent-setup-back");
    }
}
