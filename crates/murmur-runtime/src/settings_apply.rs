//! Applies settings changes. Guardrail G3: `apply` matches `SettingKey` exhaustively with no `_`,
//! so a new setting does not compile until this file says how it takes effect.
//!
//! Most settings are read right before use and need no action here; their arm says
//! where they are read. Settings with side effects (hotkeys, model, autostart, retention) act now.

use std::sync::Arc;

use murmur_core::refine::RefineKind;
use murmur_core::session::Event;
use murmur_core::settings::{
    DictionaryEntry, SettingKey, Settings, SettingsError, same_accelerator,
};
use serde::Serialize;

use crate::adapters::settings_file;
use crate::app::App;
use crate::host::RuntimeHost;
use crate::task;

mod exit;
mod modes;
mod recipes;
pub use exit::{PendingWrite, SettingsExitGate};
pub use modes::{ModeChange, ModeSaveError, edit_dictation_modes};
pub use recipes::save_recipe;

#[derive(Debug, thiserror::Error, Serialize)]
#[serde(tag = "kind", content = "message", rename_all = "snake_case")]
pub enum ApplyError {
    #[error("{0}")]
    Invalid(String),
    #[error("the dictionary changed since it was displayed")]
    DictionaryChanged,
    #[error("the output rule or its target changed")]
    RecipeChanged,
    #[error("hotkey: {0}")]
    Hotkey(String),
    #[error("launch at login: {0}")]
    Autostart(String),
    #[error("could not save settings: {0}")]
    Save(String),
}

impl From<SettingsError> for ApplyError {
    fn from(error: SettingsError) -> Self {
        ApplyError::Invalid(error.to_string())
    }
}

/// Apply the requested edit to the *committed* settings, under the update lock. Never
/// accept a window or tray snapshot: an unrelated late write could otherwise restore
/// consent after the user revoked it. Only a reviewed dictionary edit may change words.
pub fn edit(
    host: &dyn RuntimeHost,
    services: &Arc<App>,
    dictionary_base: Option<&[DictionaryEntry]>,
    change: impl FnOnce(&mut Settings),
) -> Result<Settings, ApplyError> {
    update_with(host, services, |old| {
        if dictionary_base.is_some_and(|expected| expected != old.dictionary) {
            return Err(ApplyError::DictionaryChanged);
        }
        let mut next = old.clone();
        change(&mut next);
        if dictionary_base.is_none() && next.dictionary != old.dictionary {
            return Err(ApplyError::DictionaryChanged);
        }
        Ok(next)
    })
}

/// Apply exactly the dictionary reviewed on screen. Other settings may have changed meanwhile.
pub fn replace_dictionary(
    host: &dyn RuntimeHost,
    services: &Arc<App>,
    expected: &[DictionaryEntry],
    next: Vec<DictionaryEntry>,
) -> Result<Settings, ApplyError> {
    update_with(host, services, move |old| {
        if old.dictionary != expected {
            return Err(ApplyError::DictionaryChanged);
        }
        let mut edited = old.clone();
        edited.dictionary = next;
        Ok(edited)
    })
}

/// A Save answer authorizes exactly the displayed vocabulary snapshot. Take it from the
/// published settings under the same lock as writes, not a window's optimistic/stale cache.
/// The lock ends before writing the destination (which might be a slow or synced filesystem).
pub fn export_reviewed_dictionary(
    services: &Arc<App>,
    expected: &[DictionaryEntry],
    path: &std::path::Path,
) -> Result<(), murmur_core::dictionary_pack::Error> {
    use murmur_core::dictionary_pack::Error;

    let committed = {
        let _update = match services.settings_update.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        let current = services.settings();
        if current.dictionary != expected {
            return Err(Error::Changed);
        }
        current
    };
    crate::adapters::dictionary_pack::export(path, &committed.dictionary)
}

fn update_with(
    host: &dyn RuntimeHost,
    services: &Arc<App>,
    build: impl FnOnce(&Settings) -> Result<Settings, ApplyError>,
) -> Result<Settings, ApplyError> {
    // Updates run one at a time; a second one (a quick double toggle in the UI) waits for the
    // first instead of failing. The section is short: validation, side effects, one file write.
    let _update = match services.settings_update.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    };
    let old = services.settings();
    let mut requested = build(&old)?;
    // Only the field-specific editors change modes and recipes. Deleting their target
    // also drops an assignment in the same durable transaction.
    requested.dictation_modes.clone_from(&old.dictation_modes);
    requested.output_rules.clone_from(&old.output_rules);
    requested.manual_sites.clone_from(&old.manual_sites);
    requested.prune_output_rules();
    if let Some(error) = hotkey_clash(&old, &requested) {
        return Err(error);
    }
    requested.validate()?;
    let mut next = requested;
    // Re-enabling Meetings must not silently resume foreground-app sampling.
    if !next.meetings_enabled {
        next.meeting_app_suggestions = false;
        next.meetings_export_folder = None;
    }
    // Only an explicit Privacy toggle can change this consent. A delayed tray/UI save
    // (even one prepared before the opt-out) must retain the latest committed value.
    next.history_reformat_enabled = old.history_reformat_enabled;
    next.schema_version = old.schema_version;
    // Re-enabling Meetings must never silently restore agent access.
    next.meetings_agent_access &= old.meetings_enabled && next.meetings_enabled;
    let mut first_error = None;
    let keys = old.diff(&next);
    for &key in &keys {
        if let Err(error) = apply(key, &old, &mut next, host, services) {
            tracing::warn!(?key, %error, "setting not applied");
            first_error.get_or_insert(error);
        }
    }
    save_and_publish(
        &services.paths().settings,
        &next,
        || services.replace_settings(next.clone()),
        || {
            if let Some(hotkeys) = services.hotkeys() {
                if keys.contains(&SettingKey::QuickHistoryEnabled)
                    && let Err(error) = hotkeys.set_quick_history(old.quick_history_enabled)
                {
                    tracing::error!(%error, "could not restore the quick history hotkey");
                }
                if keys.contains(&SettingKey::Hotkey)
                    && let Err(error) = hotkeys.set_main(&old.hotkey)
                {
                    tracing::error!(%error, "could not restore the main hotkey");
                }
                if keys.contains(&SettingKey::AlternateLanguageHotkey)
                    && let Err(error) =
                        hotkeys.set_alternate(old.alternate_language_hotkey.as_deref())
                {
                    tracing::error!(%error, "could not restore the alternate hotkey");
                }
                if keys.iter().any(|k| {
                    matches!(
                        k,
                        SettingKey::AnnotationsEnabled | SettingKey::AnnotationsHotkey
                    )
                }) && let Err(error) = hotkeys.set_annotations(
                    old.annotations_enabled
                        .then_some(old.annotations_hotkey.as_str()),
                ) {
                    tracing::error!(%error, "could not restore the annotations hotkey");
                }
                if keys.iter().any(|k| {
                    matches!(
                        k,
                        SettingKey::TranslateEnabled | SettingKey::TranslateHotkey
                    )
                }) && let Err(error) = hotkeys.set_translate(
                    old.translate_enabled
                        .then_some(old.translate_hotkey.as_str()),
                ) {
                    tracing::error!(%error, "could not restore the translation hotkey");
                }
            }
            if keys.contains(&SettingKey::LaunchAtLogin) {
                sync_autostart(host, old.launch_at_login);
            }
            if keys.contains(&SettingKey::AnnotationsEnabled) {
                set_overlay_present(host, old.annotations_enabled);
            }
        },
    )?;
    // Refiner teardown happens only after the new settings are durable and published.
    for (was_on, is_on, kind) in [
        (old.refine_enabled, next.refine_enabled, RefineKind::Clean),
        (
            old.translate_enabled,
            next.translate_enabled,
            RefineKind::Translate,
        ),
    ] {
        if was_on
            && !is_on
            && let Some(controller) = services.controller()
        {
            controller.event(Event::RefineDisabled { kind });
        }
    }
    // update_settings already runs on the blocking pool. Keep the update lock through the
    // bounded stop, so a quick off/on cannot retire a newly enabled recording's lifecycle.
    for step in refine_shutdown_steps(&old, &next) {
        services.refiner().stop(step);
    }
    if keys.contains(&SettingKey::AnnotationsRetentionDays) {
        spawn_bundle_cleanup(services, next.annotations_retention_days);
    }
    if keys.contains(&SettingKey::HistoryRetention) {
        let store = services.store().clone();
        let retention = next.history_retention;
        task::spawn_blocking(move || crate::history::apply_retention(&store, retention));
    }
    if keys
        .iter()
        .any(|k| matches!(k, SettingKey::Language | SettingKey::Models))
        || old.haas_v15.dictation_enabled != next.haas_v15.dictation_enabled
    {
        if next.haas_v15.dictation_enabled && next.language == murmur_core::Language::Ja {
            services.prepare_haas_dictation();
        } else {
            services.ensure_model_loaded(next.language);
        }
    }
    host.settings_changed(&next);
    host.refresh_tray();
    match first_error {
        Some(error) => Err(error),
        None => Ok(next),
    }
}

/// Cleanup is shared with translation. Stop it only after both features are off.
fn refine_shutdown_steps(old: &Settings, next: &Settings) -> Vec<RefineKind> {
    let mut steps = Vec::new();
    if old.translate_enabled && !next.translate_enabled {
        steps.push(RefineKind::Translate);
    }
    if (old.refine_enabled || old.translate_enabled)
        && !next.refine_enabled
        && !next.translate_enabled
    {
        steps.push(RefineKind::Clean);
    }
    steps
}

/// Publish only after the atomic file replacement; undo external changes on save failure.
fn save_and_publish(
    path: &std::path::Path,
    next: &Settings,
    publish: impl FnOnce(),
    rollback: impl FnOnce(),
) -> Result<(), ApplyError> {
    if let Err(error) = settings_file::save(path, next) {
        rollback();
        return Err(ApplyError::Save(error.to_string()));
    }
    publish();
    Ok(())
}

/// Change only History reformat consent, serialized with all settings writers. The editor
/// submits one explicit toggle at a time and never hands in an entire settings snapshot.
pub fn set_history_reformat_enabled(services: &App, enabled: bool) -> Result<(), ApplyError> {
    let _update = services
        .settings_update
        .lock()
        .unwrap_or_else(|p| p.into_inner());
    let old = services.settings();
    if old.history_reformat_enabled == enabled {
        return Ok(());
    }
    let mut next = (*old).clone();
    next.history_reformat_enabled = enabled;
    next.validate()?;
    save_and_publish(
        &services.paths().settings,
        &next,
        || services.replace_settings(next.clone()),
        || {},
    )
}

/// Only explicit Privacy actions can register a host. No general settings or tray snapshot
/// can bring a removed host back. History opt-out does not prevent forgetting saved hosts.
pub fn edit_manual_site(services: &App, change: SiteEdit) -> Result<(), ApplyError> {
    let _update = services
        .settings_update
        .lock()
        .unwrap_or_else(|p| p.into_inner());
    let mut next = (*services.settings()).clone();
    let applied = match change {
        SiteEdit::Add(host, style) => {
            next.history_reformat_enabled && next.manual_sites.add(&host, style).is_some()
        }
        SiteEdit::Remove(id) => next.manual_sites.remove(id),
    };
    if !applied {
        return Err(ApplyError::Invalid("site preset unavailable".to_owned()));
    }
    save_and_publish(
        &services.paths().settings,
        &next,
        || services.replace_settings(next.clone()),
        || {},
    )
}

pub enum SiteEdit {
    Add(String, murmur_core::settings::DictationStyle),
    Remove(u64),
}

/// A clash between a feature hotkey (annotations, translation; each while its feature is on) and
/// another hotkey, worded for the field the user changed. `validate` reports the same clash under
/// the feature's own key, which fits only when that field changed.
fn hotkey_clash(old: &Settings, next: &Settings) -> Option<ApplyError> {
    let changed = old.diff(next);
    let changed_any = |keys: &[SettingKey]| keys.iter().any(|k| changed.contains(k));
    let features = [
        (
            next.annotations_enabled,
            next.annotations_hotkey.as_str(),
            "this key is the annotations hotkey",
        ),
        (
            next.translate_enabled,
            next.translate_hotkey.as_str(),
            "this key is the translation hotkey",
        ),
    ];
    for (on, feature_key, message) in features {
        if !on {
            continue;
        }
        let clashes = |other: &str| same_accelerator(feature_key, other);
        let hotkey = changed_any(&[SettingKey::Hotkey]) && clashes(&next.hotkey);
        let alternate = changed_any(&[SettingKey::AlternateLanguageHotkey])
            && next
                .alternate_language_hotkey
                .as_deref()
                .is_some_and(clashes);
        if hotkey || alternate {
            return Some(ApplyError::Hotkey(message.to_owned()));
        }
    }
    // The annotations hotkey moved onto the translation hotkey (`validate` words it the other
    // way round, for a change of the translation hotkey).
    if next.annotations_enabled
        && next.translate_enabled
        && changed_any(&[
            SettingKey::AnnotationsEnabled,
            SettingKey::AnnotationsHotkey,
        ])
        && !changed_any(&[SettingKey::TranslateEnabled, SettingKey::TranslateHotkey])
        && same_accelerator(&next.annotations_hotkey, &next.translate_hotkey)
    {
        return Some(ApplyError::Hotkey(
            "this key is the translation hotkey".to_owned(),
        ));
    }
    None
}

/// Creates or destroys the drawing layer to match the feature switch.
fn set_overlay_present(host: &dyn RuntimeHost, present: bool) {
    if present {
        if let Err(error) = host.create_overlay() {
            tracing::error!(%error, "could not create the annotations drawing layer");
        }
    } else {
        host.destroy_overlay();
    }
}

/// Retention and size cap of the annotation bundles, on the blocking pool (G9).
fn spawn_bundle_cleanup(services: &Arc<App>, retention_days: u32) {
    let store = services.store().clone();
    let root = services.paths().annotations.clone();
    task::spawn_blocking(move || {
        let now = chrono::Utc::now().timestamp_millis();
        crate::bundles::cleanup(&store, &root, retention_days, now);
    });
}

/// Side effects at startup, for keys whose state lives outside the settings file.
pub fn apply_at_start(host: &dyn RuntimeHost, services: &Arc<App>) {
    let settings = services.settings();
    if let Some(hotkeys) = services.hotkeys() {
        if let Err(error) = hotkeys.set_main(&settings.hotkey) {
            tracing::error!(%error, "could not register the hotkey at start");
        }
        if let Err(error) = hotkeys.set_alternate(settings.alternate_language_hotkey.as_deref()) {
            tracing::warn!(%error, "could not register the alternate hotkey at start");
        }
        if settings.annotations_enabled
            && let Err(error) = hotkeys.set_annotations(Some(&settings.annotations_hotkey))
        {
            tracing::warn!(%error, "could not register the annotations hotkey at start");
        }
        if settings.quick_history_enabled
            && let Err(error) = hotkeys.set_quick_history(true)
        {
            tracing::warn!(%error, "could not register the quick history hotkey at start");
        }
        // No sidecar starts here: the first translation recording starts it (D3).
        if settings.translate_enabled
            && let Err(error) = hotkeys.set_translate(Some(&settings.translate_hotkey))
        {
            tracing::warn!(%error, "could not register the translation hotkey at start");
        }
        hotkeys.restore_modes(&settings.dictation_modes);
    }
    // Off: no window, no hotkey, no permission check, no folder (spec rule for experiments).
    if settings.annotations_enabled {
        set_overlay_present(host, true);
    }
    // A no-op while the annotations folder does not exist.
    spawn_bundle_cleanup(services, settings.annotations_retention_days);
    sync_autostart(host, settings.launch_at_login);
    // The shell launches verified v1.5 readiness on its blocking worker.
    // Do not race it by preloading an unrelated legacy Japanese model.
    if !settings.haas_v15.dictation_enabled || settings.language != murmur_core::Language::Ja {
        services.ensure_model_loaded(settings.language);
    }
    let store = services.store().clone();
    let retention = settings.history_retention;
    task::spawn_blocking(move || crate::history::apply_retention(&store, retention));
}

#[deny(clippy::wildcard_enum_match_arm)]
fn apply(
    key: SettingKey,
    old: &Settings,
    next: &mut Settings,
    host: &dyn RuntimeHost,
    services: &Arc<App>,
) -> Result<(), ApplyError> {
    match key {
        SettingKey::Hotkey => {
            let Some(hotkeys) = services.hotkeys() else {
                return Ok(());
            };
            hotkeys.set_main(&next.hotkey).map_err(|error| {
                // The adapter keeps the old key registered on failure; keep the settings in step.
                next.hotkey = old.hotkey.clone();
                ApplyError::Hotkey(error.to_string())
            })
        }
        SettingKey::AlternateLanguageHotkey => {
            let Some(hotkeys) = services.hotkeys() else {
                return Ok(());
            };
            hotkeys
                .set_alternate(next.alternate_language_hotkey.as_deref())
                .map_err(|error| {
                    next.alternate_language_hotkey = old.alternate_language_hotkey.clone();
                    ApplyError::Hotkey(error.to_string())
                })
        }
        SettingKey::HaasV15 => {
            if next.haas_v15.dictation_enabled
                && !old.haas_v15.dictation_enabled
                && !services.check_haas_dictation()
            {
                next.haas_v15 = old.haas_v15;
                return Err(ApplyError::Invalid(
                    "Haas Core ML is not ready for Japanese dictation".into(),
                ));
            }
            if next.haas_v15.focus_enabled
                && (!next.haas_v15.dictation_enabled
                    || (!old.haas_v15.focus_enabled && !services.has_usable_haas_focus_profile()))
            {
                next.haas_v15.focus_enabled = false;
            }
            if old.haas_v15.dictation_enabled && !next.haas_v15.dictation_enabled {
                services.interrupt_haas_enrollment();
            }
            if old.haas_v15.focus_enabled && !next.haas_v15.focus_enabled {
                services.revoke_haas_focus_use();
            }
            Ok(())
        }
        SettingKey::Language | SettingKey::Models => {
            // The model is preloaded in `update` once the new settings are in place; the old model
            // serves until then. Language is read at the start of each recording.
            Ok(())
        }
        SettingKey::LaunchAtLogin => {
            if sync_autostart(host, next.launch_at_login) {
                Ok(())
            } else {
                next.launch_at_login = old.launch_at_login;
                Err(ApplyError::Autostart(
                    "the login item could not be changed".into(),
                ))
            }
        }
        // Destructive retention work starts only after the settings commit in `update`.
        SettingKey::HistoryRetention => Ok(()),
        SettingKey::UnloadModelAfterMin => {
            // Read by the idle check in lib.rs every minute.
            Ok(())
        }
        // Read when the hotkey is pressed (controller translate / hotkeys callback).
        SettingKey::RecordMode => Ok(()),
        // Read when the next recording opens the microphone (controller::start_capture).
        SettingKey::Microphone | SettingKey::BackupMicrophone => Ok(()),
        // Read at delivery (controller::deliver).
        SettingKey::AutoPaste | SettingKey::RestoreClipboard => Ok(()),
        // Read when the text is formatted (controller::on_inferred, history::retry).
        SettingKey::RemoveFillers | SettingKey::AddFinalPunctuation | SettingKey::Dictionary => {
            Ok(())
        }
        // Read when the dashboard is computed (ipc::get_dashboard); the UI refetches on SettingsChanged.
        SettingKey::TypingWpmEn | SettingKey::TypingCpmJa => Ok(()),
        // Read by the update scheduler before each check (updater.rs).
        SettingKey::AutoCheckUpdates => Ok(()),
        // The UI listens to SettingsChanged; the tray is rebuilt in `update`.
        SettingKey::UiLanguage => Ok(()),
        // Read when a recording starts or stops (controller).
        SettingKey::Sounds => Ok(()),
        // Read by the main window on start.
        SettingKey::OnboardingCompleted => Ok(()),
        // Annotations (experimental). On: the drawing layer and the hotkey. Off: both go, and a
        // recording in progress is dropped. Permissions and the folder are never touched here.
        SettingKey::AnnotationsEnabled => {
            if next.annotations_enabled {
                set_overlay_present(host, true);
                let Some(hotkeys) = services.hotkeys() else {
                    return Ok(());
                };
                hotkeys
                    .set_annotations(Some(&next.annotations_hotkey))
                    .map_err(|error| {
                        next.annotations_enabled = false;
                        set_overlay_present(host, false);
                        ApplyError::Hotkey(error.to_string())
                    })
            } else {
                if let Some(hotkeys) = services.hotkeys()
                    && let Err(error) = hotkeys.set_annotations(None)
                {
                    tracing::warn!(%error, "could not unregister the annotations hotkey");
                }
                if let Some(controller) = services.controller() {
                    controller.event(Event::AnnotationsDisabled);
                }
                set_overlay_present(host, false);
                Ok(())
            }
        }
        SettingKey::AnnotationsHotkey => {
            // Registered only while the feature is on; otherwise the value is stored for later.
            let Some(hotkeys) = services.hotkeys().filter(|_| next.annotations_enabled) else {
                return Ok(());
            };
            hotkeys
                .set_annotations(Some(&next.annotations_hotkey))
                .map_err(|error| {
                    next.annotations_hotkey = old.annotations_hotkey.clone();
                    ApplyError::Hotkey(error.to_string())
                })
        }
        // The cleanup runs after the settings commit in `update`.
        SettingKey::AnnotationsRetentionDays | SettingKey::AnnotationsReview => Ok(()),
        // Cleanup starts no process on enable. The UI guides to Models if its model is missing;
        // disable is applied after save, keeping a shared cleanup sidecar while translation is on.
        SettingKey::RefineEnabled => Ok(()),
        // Carried by the core RefinePlan from the next hotkey press, including warm-up.
        SettingKey::RefineLists => Ok(()),
        SettingKey::DictationProfilesEnabled
        | SettingKey::DictationProfiles
        | SettingKey::ManualSites
        | SettingKey::OutputRules
        | SettingKey::DictationModes
        | SettingKey::HistoryReformatEnabled => Ok(()),
        // The shell starts or drops its focus sampler after the settings are durable.
        SettingKey::MeetingAppSuggestions => Ok(()),
        // Only the next manually opened Save panel uses this preference.
        SettingKey::MeetingsExportFolder => Ok(()),
        // No service to start: standalone clients check the persisted choice on every call.
        SettingKey::MeetingsAgentAccess => Ok(()),
        // Meetings (experimental). The coordinator owns the transition: on, it scans and cleans
        // old drafts; off, it stops a live capture, keeps committed records and hides the tab.
        // No permission prompt and no folder is created here.
        SettingKey::MeetingsEnabled => {
            if let Some(meetings) = services.meetings() {
                meetings.set_enabled(next.meetings_enabled);
            }
            Ok(())
        }
        // Translation registers only its hotkey here. Teardown is applied after save and keeps
        // the shared cleanup model while dictation cleanup is on.
        SettingKey::QuickHistoryEnabled => {
            if let Some(hotkeys) = services.hotkeys() {
                hotkeys
                    .set_quick_history(next.quick_history_enabled)
                    .map_err(|error| {
                        next.quick_history_enabled = old.quick_history_enabled;
                        ApplyError::Hotkey(error.to_string())
                    })
            } else {
                Ok(())
            }
        }
        SettingKey::TranslateEnabled => {
            if next.translate_enabled {
                let Some(hotkeys) = services.hotkeys() else {
                    return Ok(());
                };
                hotkeys
                    .set_translate(Some(&next.translate_hotkey))
                    .map_err(|error| {
                        next.translate_enabled = false;
                        ApplyError::Hotkey(error.to_string())
                    })
            } else {
                if let Some(hotkeys) = services.hotkeys()
                    && let Err(error) = hotkeys.set_translate(None)
                {
                    tracing::warn!(%error, "could not unregister the translation hotkey");
                }
                Ok(())
            }
        }
        SettingKey::TranslateHotkey => {
            // Registered only while the feature is on; otherwise the value is stored for later.
            let Some(hotkeys) = services.hotkeys().filter(|_| next.translate_enabled) else {
                return Ok(());
            };
            hotkeys
                .set_translate(Some(&next.translate_hotkey))
                .map_err(|error| {
                    next.translate_hotkey = old.translate_hotkey.clone();
                    ApplyError::Hotkey(error.to_string())
                })
        }
    }
}

/// Makes the login item match `enabled`. Returns false if it could not.
fn sync_autostart(host: &dyn RuntimeHost, enabled: bool) -> bool {
    match host.set_autostart(enabled) {
        Ok(()) => true,
        Err(error) => {
            tracing::warn!(%error, enabled, "autostart change failed");
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    #[test]
    fn save_failure_restores_effects_without_publishing() {
        let dir = std::env::temp_dir().join(format!("murmur-apply-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("settings.json");
        let old = Settings::default();
        settings_file::save(&path, &old).unwrap();
        let next = Settings {
            hotkey: "F14".into(),
            launch_at_login: !old.launch_at_login,
            ..old.clone()
        };
        let memory = RefCell::new(old.clone());
        let effects = RefCell::new(next.clone());
        // Blocking the temporary file forces a real save failure while preserving the old file.
        std::fs::create_dir(dir.join("settings.json.tmp")).unwrap();
        let result = save_and_publish(
            &path,
            &next,
            || *memory.borrow_mut() = next.clone(),
            || *effects.borrow_mut() = old.clone(),
        );
        assert!(matches!(result, Err(ApplyError::Save(_))));
        assert_eq!(*memory.borrow(), old);
        assert_eq!(*effects.borrow(), old);
        assert_eq!(settings_file::load(&path).settings, old);
        std::fs::remove_dir(dir.join("settings.json.tmp")).unwrap();
        save_and_publish(
            &path,
            &next,
            || {
                assert_eq!(
                    settings_file::load(&path).settings,
                    next,
                    "persist before publishing"
                );
                *memory.borrow_mut() = next.clone();
            },
            || panic!("successful save must not roll back"),
        )
        .unwrap();
        assert_eq!(*memory.borrow(), next);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn shared_cleanup_stops_only_when_both_features_are_off() {
        for old_clean in [false, true] {
            for old_translate in [false, true] {
                for clean in [false, true] {
                    for translate in [false, true] {
                        let old = Settings {
                            refine_enabled: old_clean,
                            translate_enabled: old_translate,
                            ..Settings::default()
                        };
                        let next = Settings {
                            refine_enabled: clean,
                            translate_enabled: translate,
                            ..Settings::default()
                        };
                        let stops = refine_shutdown_steps(&old, &next);
                        assert_eq!(
                            stops.contains(&RefineKind::Translate),
                            old_translate && !translate
                        );
                        assert_eq!(
                            stops.contains(&RefineKind::Clean),
                            (old_clean || old_translate) && !clean && !translate
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn hotkey_clash_is_reported_for_the_field_the_user_changed() {
        let on = Settings {
            annotations_enabled: true,
            ..Settings::default()
        };
        // The dictation hotkey takes the annotations key.
        let next = Settings {
            hotkey: "Alt+Shift+S".into(),
            ..on.clone()
        };
        assert!(matches!(
            hotkey_clash(&on, &next),
            Some(ApplyError::Hotkey(_))
        ));
        // The alternate hotkey takes it.
        let next = Settings {
            alternate_language_hotkey: Some("option+shift+keys".into()),
            ..on.clone()
        };
        assert!(matches!(
            hotkey_clash(&on, &next),
            Some(ApplyError::Hotkey(_))
        ));
        // The annotations hotkey itself moved onto the dictation key: `validate` reports that.
        let next = Settings {
            annotations_hotkey: "Alt+Space".into(),
            ..on.clone()
        };
        assert!(hotkey_clash(&on, &next).is_none());
        assert!(next.validate().is_err());
        // No clash, or the feature off: nothing to report.
        let next = Settings {
            hotkey: "Alt+Shift+D".into(),
            ..on.clone()
        };
        assert!(hotkey_clash(&on, &next).is_none());
        let off = Settings::default();
        let next = Settings {
            hotkey: "Alt+Shift+S".into(),
            ..off.clone()
        };
        assert!(hotkey_clash(&off, &next).is_none());
    }

    #[test]
    fn translation_hotkey_clash_is_reported_for_the_field_the_user_changed() {
        let on = Settings {
            translate_enabled: true,
            ..Settings::default()
        };
        let translation = |e: Option<ApplyError>| matches!(e, Some(ApplyError::Hotkey(m)) if m == "this key is the translation hotkey");
        // The dictation or alternate hotkey takes the translation key.
        let next = Settings {
            hotkey: "Shift+Alt+E".into(),
            ..on.clone()
        };
        assert!(translation(hotkey_clash(&on, &next)));
        let next = Settings {
            alternate_language_hotkey: Some("alt+shift+keye".into()),
            ..on.clone()
        };
        assert!(translation(hotkey_clash(&on, &next)));
        // Annotations switched on with its key on the translation key.
        let next = Settings {
            annotations_enabled: true,
            annotations_hotkey: "Alt+Shift+KeyE".into(),
            ..on.clone()
        };
        assert!(translation(hotkey_clash(&on, &next)));
        // The translation hotkey itself moved onto the dictation key: `validate` reports that.
        let next = Settings {
            translate_hotkey: "Alt+Space".into(),
            ..on.clone()
        };
        assert!(hotkey_clash(&on, &next).is_none());
        assert!(next.validate().is_err());
        // Translation off: no clash.
        let off = Settings::default();
        let next = Settings {
            hotkey: "Alt+Shift+KeyE".into(),
            ..off.clone()
        };
        assert!(hotkey_clash(&off, &next).is_none());
    }
}
