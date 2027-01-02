//! SOT: settings
//! What: the settings type, its defaults, the schema version, migration from older files,
//!       validation, and `SettingKey` (one key per field).
//! Why: a setting that the UI shows but nothing applies was the most common defect of the
//!      reference implementation. `Settings::diff` destructures every field without `..`, so a
//!      new field does not compile until it has a `SettingKey`; the app's `apply(key)` matches
//!      `SettingKey` exhaustively, so the new key does not compile until it is applied (G3).
//! Where: the file adapter is `crates/murmur-runtime/src/adapters/settings_file.rs`; side effects are applied
//!        in `crates/murmur-runtime/src/settings_apply.rs`; the UI edits them in
//!        `crates/murmur-app/src/views/settings.rs`.

mod dictation_modes;
pub mod manual_sites;
pub use dictation_modes::{DictationModes, ModeError, NamedDictationMode};

use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::{Language, Millis};

/// Current schema version of `settings.json`. Raise it and add a step to `migrate` when a
/// change is not backward compatible (renames, meaning changes). Added fields only need
/// `#[serde(default)]`.
pub const SCHEMA_VERSION: u32 = 1;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RecordMode {
    /// Press to start, press again to stop.
    Toggle,
    /// Record while the hotkey is held.
    PushToTalk,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UiLanguage {
    System,
    En,
    Ja,
}

/// Which language a dictionary entry applies to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DictionaryScope {
    Ja,
    En,
    Both,
}

impl DictionaryScope {
    pub fn includes(self, lang: Language) -> bool {
        matches!(
            (self, lang),
            (DictionaryScope::Both, _)
                | (DictionaryScope::Ja, Language::Ja)
                | (DictionaryScope::En, Language::En)
        )
    }
}

/// A custom vocabulary entry: how to write a term, and how it sounds.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DictionaryEntry {
    /// Stable id (UUID string) so the UI can edit entries in place.
    pub id: String,
    /// The written form, for example "Claude Code".
    pub written: String,
    /// Readings in kana, for example ["クロードコード"]. Empty when the model already writes it.
    /// English entries use readings as "heard as" spellings to replace, for example ["cloud code"].
    pub readings: Vec<String>,
    pub scope: DictionaryScope,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum HistoryRetention {
    Forever,
    Days { days: u32 },
}

/// Model chosen for each language (catalog ids).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelChoice {
    pub ja: String,
    pub en: String,
}

impl ModelChoice {
    pub fn for_language(&self, lang: Language) -> &str {
        match lang {
            Language::Ja => &self.ja,
            Language::En => &self.en,
        }
    }
}

pub const HAAS_V15_COREML_ID: &str = "haas-ja-v1.5-coreml";

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HaasOutput {
    #[default]
    Verbatim,
    Intended,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HaasLive {
    #[default]
    Off,
    Stream,
    Draft,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HaasLatency {
    Fast,
    #[default]
    Balanced,
    Stable,
}

impl HaasLatency {
    /// Encoder chunk and right-context settings, in 80 ms frames.
    pub const fn frames(self) -> (u8, u8) {
        match self {
            Self::Fast => (1, 6),
            Self::Balanced => (2, 8),
            Self::Stable => (2, 12),
        }
    }
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum HaasCompute {
    #[serde(rename = "cpuAndGPU")]
    #[default]
    CpuAndGpu,
    #[serde(rename = "cpuAndNeuralEngine")]
    CpuAndNeuralEngine,
    #[serde(rename = "cpuOnly")]
    CpuOnly,
    #[serde(rename = "all")]
    All,
}

impl HaasCompute {
    /// Modes that have completed the official v1.5 fixture on Apple Silicon.
    pub const VERIFIED: &'static [Self] = &[
        Self::CpuAndGpu,
        Self::CpuOnly,
        Self::CpuAndNeuralEngine,
        Self::All,
    ];

    fn verified_or_default(self) -> Self {
        if Self::VERIFIED.contains(&self) {
            self
        } else {
            Self::default()
        }
    }
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct HaasV15Settings {
    /// Uses the private local Core ML bundle only for Japanese dictation.
    pub dictation_enabled: bool,
    pub focus_enabled: bool,
    pub output: HaasOutput,
    pub live: HaasLive,
    pub latency: HaasLatency,
    pub compute: HaasCompute,
    /// Overrides automatic vocabulary boosting in exact quarter units (1…20).
    pub vocabulary_boost_quarters: Option<u8>,
}

/// Settings the offline recognizer actually consumes, frozen for one capture.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct HaasOffline {
    pub output: HaasOutput,
    pub compute: HaasCompute,
    boost_quarters: Option<u8>,
}

impl HaasOffline {
    pub fn boost(self) -> Option<f32> {
        self.boost_quarters
            .filter(|value| (1..=20).contains(value))
            .map(|value| f32::from(value) / 4.0)
    }
}

impl HaasV15Settings {
    pub fn offline(self) -> HaasOffline {
        HaasOffline {
            output: self.output,
            compute: self.compute.verified_or_default(),
            boost_quarters: self.vocabulary_boost_quarters,
        }
    }

    pub fn boost(self) -> Option<f32> {
        self.vocabulary_boost_quarters.map(|v| f32::from(v) / 4.0)
    }
}

/// Formatting presets for an exact macOS app bundle identifier, not a window or website.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DictationStyle {
    Plain,
    #[default]
    Casual,
    Polished,
}

impl DictationStyle {
    /// Whether the preset strips fillers and supplies final punctuation.
    pub fn formatting(self) -> (bool, bool) {
        match self {
            Self::Plain => (false, false),
            Self::Casual => (true, false),
            Self::Polished => (true, true),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AppDictationProfile {
    pub bundle_id: String,
    pub style: DictationStyle,
}

pub const MAX_DICTATION_PROFILES: usize = 32;

pub fn valid_profile_bundle_id(value: &str) -> bool {
    value.len() <= 255
        && value.contains('.')
        && value.split('.').all(|segment| {
            !segment.is_empty()
                && segment
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-')
                && segment.bytes().any(|b| b.is_ascii_alphanumeric())
        })
}

/// The two physical inputs explicitly authorized for dictation. Labels are for display;
/// only stable device IDs authorize capture, never a name or the current system default.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BackupMicrophone {
    pub primary_name: String,
    pub primary_id: String,
    pub backup_name: String,
    pub backup_id: String,
}

impl BackupMicrophone {
    pub fn valid_for(&self, primary: Option<&str>) -> bool {
        let field =
            |s: &str| !s.trim().is_empty() && s.len() <= 1024 && !s.chars().any(char::is_control);
        primary == Some(&self.primary_name)
            && field(&self.primary_name)
            && field(&self.backup_name)
            && field(&self.primary_id)
            && field(&self.backup_id)
            && self.primary_id != self.backup_id
    }
}

// A damaged optional route must not reset the user's unrelated settings or silently
// switch a named primary back to the system default at the next start.
fn read_backup_microphone<'de, D: serde::Deserializer<'de>>(
    input: D,
) -> Result<Option<BackupMicrophone>, D::Error> {
    let value = serde_json::Value::deserialize(input)?;
    Ok(if value.is_object() {
        serde_json::from_value(value).ok()
    } else {
        None
    })
}

/// All user settings. Stored in `settings.json`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub schema_version: u32,
    /// Global hotkey as a Tauri accelerator string, for example "Alt+Space".
    pub hotkey: String,
    pub record_mode: RecordMode,
    /// Input device name. `None` follows the system default.
    pub microphone: Option<String>,
    #[serde(default, deserialize_with = "read_backup_microphone")]
    pub backup_microphone: Option<BackupMicrophone>,
    pub language: Language,
    pub models: ModelChoice,
    pub haas_v15: HaasV15Settings,
    pub auto_paste: bool,
    pub restore_clipboard: bool,
    pub remove_fillers: bool,
    pub add_final_punctuation: bool,
    pub dictionary: Vec<DictionaryEntry>,
    pub dictation_profiles_enabled: bool,
    pub dictation_profiles: Vec<AppDictationProfile>,
    #[serde(default, deserialize_with = "manual_sites::decode")]
    pub manual_sites: manual_sites::ManualSites,
    pub dictation_modes: DictationModes,
    #[serde(default, deserialize_with = "crate::output_rules::decode")]
    pub output_rules: crate::output_rules::Assignments,
    pub typing_wpm_en: u32,
    pub typing_cpm_ja: u32,
    pub history_retention: HistoryRetention,
    /// Opt-in shortcut for the local, copy-only history picker.
    pub quick_history_enabled: bool,
    /// Opt-in, local-only text previews in the History screen.
    pub history_reformat_enabled: bool,
    pub launch_at_login: bool,
    pub auto_check_updates: bool,
    pub ui_language: UiLanguage,
    /// Start and stop sounds.
    pub sounds: bool,
    /// Unload the model after this many idle minutes. `None` keeps it loaded.
    pub unload_model_after_min: Option<u32>,
    /// Optional second hotkey that records in the other language.
    pub alternate_language_hotkey: Option<String>,
    pub onboarding_completed: bool,
    /// Experimental: screen annotations (pictures of the screen plus the spoken words). Off by
    /// default; while off, nothing of the feature runs.
    pub annotations_enabled: bool,
    /// Open a private, copy-only preview instead of delivering a recording automatically.
    pub annotations_review: bool,
    /// Hotkey that starts and stops an annotation recording (accelerator string).
    pub annotations_hotkey: String,
    /// How many days an annotation bundle is kept on disk.
    pub annotations_retention_days: u32,
    /// Experimental: translation (speak Japanese, English is pasted) by local models
    /// (`refine.rs`). Off by default; while off, no hotkey, no process, no model runs.
    pub translate_enabled: bool,
    /// Hotkey that records Japanese for translation (accelerator string), same record modes as
    /// the main hotkey. Registered only while translation is on.
    pub translate_hotkey: String,
    /// Experimental: light cleanup of Japanese dictation by a local model.
    pub refine_enabled: bool,
    /// Convert spoken enumerations into bullet lists. Snapshotted at recording start.
    pub refine_lists: bool,
    /// The local read-only CLI and MCP tools. Requires Meetings and a separate opt-in.
    pub meetings_agent_access: bool,
    /// Experimental: Meetings (the microphone and the Mac's playback, transcribed locally).
    /// Off by default; while off there is no tab, no folder, no permission prompt, no capture
    /// and no model work (`core/meetings.rs`).
    pub meetings_enabled: bool,
    /// Suggest opening Meetings for selected foreground apps. Never starts a recording.
    pub meeting_app_suggestions: bool,
    /// Starting folder for the manual Meetings Markdown Save dialog. Never authorizes a write.
    pub meetings_export_folder: Option<String>,
}

/// Default accelerator of the annotations hotkey.
pub const DEFAULT_ANNOTATIONS_HOTKEY: &str = "Option+Shift+KeyS";
pub const DEFAULT_ANNOTATIONS_RETENTION_DAYS: u32 = 7;
pub const ANNOTATIONS_RETENTION_DAYS_RANGE: std::ops::RangeInclusive<u32> = 1..=90;
/// Default accelerator of the translation hotkey.
pub const DEFAULT_TRANSLATE_HOTKEY: &str = "Alt+Shift+KeyE";
/// Fixed accelerator for the optional history picker.
pub const QUICK_HISTORY_HOTKEY: &str = "Alt+Shift+KeyV";

impl Default for Settings {
    fn default() -> Self {
        Self {
            schema_version: SCHEMA_VERSION,
            hotkey: "Alt+Space".to_owned(),
            record_mode: RecordMode::Toggle,
            microphone: None,
            backup_microphone: None,
            language: Language::Ja,
            models: ModelChoice {
                ja: crate::catalog::DEFAULT_JA_MODEL.to_owned(),
                en: crate::catalog::DEFAULT_EN_MODEL.to_owned(),
            },
            haas_v15: HaasV15Settings::default(),
            auto_paste: true,
            restore_clipboard: false,
            remove_fillers: true,
            add_final_punctuation: true,
            dictionary: Vec::new(),
            dictation_profiles_enabled: false,
            dictation_profiles: Vec::new(),
            manual_sites: Default::default(),
            dictation_modes: DictationModes::default(),
            output_rules: Default::default(),
            typing_wpm_en: 40,
            typing_cpm_ja: 80,
            history_retention: HistoryRetention::Forever,
            quick_history_enabled: false,
            history_reformat_enabled: false,
            launch_at_login: false,
            auto_check_updates: true,
            ui_language: UiLanguage::System,
            sounds: false,
            unload_model_after_min: None,
            alternate_language_hotkey: None,
            onboarding_completed: false,
            annotations_enabled: false,
            annotations_review: false,
            annotations_hotkey: DEFAULT_ANNOTATIONS_HOTKEY.to_owned(),
            annotations_retention_days: DEFAULT_ANNOTATIONS_RETENTION_DAYS,
            translate_enabled: false,
            translate_hotkey: DEFAULT_TRANSLATE_HOTKEY.to_owned(),
            refine_enabled: false,
            refine_lists: true,
            meetings_agent_access: false,
            meetings_enabled: false,
            meeting_app_suggestions: false,
            meetings_export_folder: None,
        }
    }
}

/// One key per settings field. `apply` in the app matches this exhaustively (no `_`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SettingKey {
    Hotkey,
    RecordMode,
    Microphone,
    BackupMicrophone,
    Language,
    Models,
    HaasV15,
    AutoPaste,
    RestoreClipboard,
    RemoveFillers,
    AddFinalPunctuation,
    Dictionary,
    DictationProfilesEnabled,
    DictationProfiles,
    ManualSites,
    DictationModes,
    OutputRules,
    TypingWpmEn,
    TypingCpmJa,
    HistoryRetention,
    QuickHistoryEnabled,
    HistoryReformatEnabled,
    LaunchAtLogin,
    AutoCheckUpdates,
    UiLanguage,
    Sounds,
    UnloadModelAfterMin,
    AlternateLanguageHotkey,
    OnboardingCompleted,
    AnnotationsEnabled,
    AnnotationsReview,
    AnnotationsHotkey,
    AnnotationsRetentionDays,
    TranslateEnabled,
    TranslateHotkey,
    RefineEnabled,
    RefineLists,
    MeetingsAgentAccess,
    MeetingsEnabled,
    MeetingAppSuggestions,
    MeetingsExportFolder,
}

#[derive(Debug, Error, PartialEq, Eq)]
pub enum SettingsError {
    #[error("settings file is not valid JSON: {0}")]
    Parse(String),
    #[error("settings schema version {0} is newer than this app supports")]
    FutureVersion(u32),
    #[error("invalid value for {key:?}: {reason}")]
    Invalid { key: SettingKey, reason: String },
}

/// Lexical check only. The native Save panel still owns path resolution and user approval.
pub fn valid_meetings_export_folder(value: &str) -> bool {
    let path = std::path::Path::new(value);
    !value.contains('\0')
        && path.is_absolute()
        && !path
            .components()
            .any(|part| part == std::path::Component::ParentDir)
}

impl Settings {
    /// Frontmost metadata is queried by the caller only when profiles are on and configured.
    pub fn dictation_style(&self, bundle_id: &str) -> Option<DictationStyle> {
        if !self.dictation_profiles_enabled {
            return None;
        }
        self.dictation_profiles
            .iter()
            .find(|profile| profile.bundle_id == bundle_id)
            .map(|profile| profile.style)
    }

    /// The optional cleanup plan for a dictation in its resolved spoken language. Translation
    /// chooses its own plan; English dictation never uses the Japanese-only cleanup rules.
    pub fn dictation_refine(&self, language: Language) -> Option<crate::refine::RefinePlan> {
        (self.refine_enabled && language == Language::Ja).then_some(crate::refine::RefinePlan::new(
            crate::refine::RefineKind::Clean,
            self.refine_lists,
        ))
    }

    /// Whether a model that has gone unused for `unused_ms` is unloaded now. The time counts from
    /// the model's last use, so every dictation restarts it, however short.
    pub fn model_unload_due(&self, unused_ms: Millis) -> bool {
        self.unload_model_after_min
            .is_some_and(|minutes| unused_ms >= Millis::from(minutes) * 60_000)
    }

    /// The keys whose values differ between `self` (old) and `new`.
    ///
    /// Destructures every field without `..`: adding a field breaks the build here until it gets
    /// a `SettingKey` (guardrail G3).
    pub fn diff(&self, new: &Settings) -> Vec<SettingKey> {
        let Settings {
            schema_version: _,
            hotkey,
            record_mode,
            microphone,
            backup_microphone,
            language,
            models,
            haas_v15,
            auto_paste,
            restore_clipboard,
            remove_fillers,
            add_final_punctuation,
            dictionary,
            dictation_profiles_enabled,
            dictation_profiles,
            manual_sites,
            dictation_modes,
            output_rules,
            typing_wpm_en,
            typing_cpm_ja,
            history_retention,
            quick_history_enabled,
            history_reformat_enabled,
            launch_at_login,
            auto_check_updates,
            ui_language,
            sounds,
            unload_model_after_min,
            alternate_language_hotkey,
            onboarding_completed,
            annotations_enabled,
            annotations_review,
            annotations_hotkey,
            annotations_retention_days,
            translate_enabled,
            translate_hotkey,
            refine_enabled,
            refine_lists,
            meetings_agent_access,
            meetings_enabled,
            meeting_app_suggestions,
            meetings_export_folder,
        } = self;
        let mut keys = Vec::new();
        let mut check = |changed: bool, key: SettingKey| {
            if changed {
                keys.push(key);
            }
        };
        check(*hotkey != new.hotkey, SettingKey::Hotkey);
        check(*record_mode != new.record_mode, SettingKey::RecordMode);
        check(*microphone != new.microphone, SettingKey::Microphone);
        check(
            *backup_microphone != new.backup_microphone,
            SettingKey::BackupMicrophone,
        );
        check(*language != new.language, SettingKey::Language);
        check(*models != new.models, SettingKey::Models);
        check(*haas_v15 != new.haas_v15, SettingKey::HaasV15);
        check(*auto_paste != new.auto_paste, SettingKey::AutoPaste);
        check(
            *restore_clipboard != new.restore_clipboard,
            SettingKey::RestoreClipboard,
        );
        check(
            *remove_fillers != new.remove_fillers,
            SettingKey::RemoveFillers,
        );
        check(
            *add_final_punctuation != new.add_final_punctuation,
            SettingKey::AddFinalPunctuation,
        );
        check(*dictionary != new.dictionary, SettingKey::Dictionary);
        check(
            *dictation_profiles_enabled != new.dictation_profiles_enabled,
            SettingKey::DictationProfilesEnabled,
        );
        check(
            *dictation_profiles != new.dictation_profiles,
            SettingKey::DictationProfiles,
        );
        check(
            *dictation_modes != new.dictation_modes,
            SettingKey::DictationModes,
        );
        check(*manual_sites != new.manual_sites, SettingKey::ManualSites);
        check(*output_rules != new.output_rules, SettingKey::OutputRules);
        check(*typing_wpm_en != new.typing_wpm_en, SettingKey::TypingWpmEn);
        check(*typing_cpm_ja != new.typing_cpm_ja, SettingKey::TypingCpmJa);
        check(
            *history_retention != new.history_retention,
            SettingKey::HistoryRetention,
        );
        check(
            *quick_history_enabled != new.quick_history_enabled,
            SettingKey::QuickHistoryEnabled,
        );
        check(
            *history_reformat_enabled != new.history_reformat_enabled,
            SettingKey::HistoryReformatEnabled,
        );
        check(
            *launch_at_login != new.launch_at_login,
            SettingKey::LaunchAtLogin,
        );
        check(
            *auto_check_updates != new.auto_check_updates,
            SettingKey::AutoCheckUpdates,
        );
        check(*ui_language != new.ui_language, SettingKey::UiLanguage);
        check(*sounds != new.sounds, SettingKey::Sounds);
        check(
            *unload_model_after_min != new.unload_model_after_min,
            SettingKey::UnloadModelAfterMin,
        );
        check(
            *alternate_language_hotkey != new.alternate_language_hotkey,
            SettingKey::AlternateLanguageHotkey,
        );
        check(
            *onboarding_completed != new.onboarding_completed,
            SettingKey::OnboardingCompleted,
        );
        check(
            *annotations_enabled != new.annotations_enabled,
            SettingKey::AnnotationsEnabled,
        );
        check(
            *annotations_review != new.annotations_review,
            SettingKey::AnnotationsReview,
        );
        check(
            *annotations_hotkey != new.annotations_hotkey,
            SettingKey::AnnotationsHotkey,
        );
        check(
            *annotations_retention_days != new.annotations_retention_days,
            SettingKey::AnnotationsRetentionDays,
        );
        check(
            *translate_enabled != new.translate_enabled,
            SettingKey::TranslateEnabled,
        );
        check(
            *translate_hotkey != new.translate_hotkey,
            SettingKey::TranslateHotkey,
        );
        check(
            *refine_enabled != new.refine_enabled,
            SettingKey::RefineEnabled,
        );
        check(*refine_lists != new.refine_lists, SettingKey::RefineLists);
        check(
            *meetings_agent_access != new.meetings_agent_access,
            SettingKey::MeetingsAgentAccess,
        );
        check(
            *meetings_enabled != new.meetings_enabled,
            SettingKey::MeetingsEnabled,
        );
        check(
            *meeting_app_suggestions != new.meeting_app_suggestions,
            SettingKey::MeetingAppSuggestions,
        );
        check(
            *meetings_export_folder != new.meetings_export_folder,
            SettingKey::MeetingsExportFolder,
        );
        keys
    }

    /// Checks values that the type system cannot. Hotkey syntax is checked by the hotkey adapter
    /// when it registers the key.
    pub fn validate(&self) -> Result<(), SettingsError> {
        let invalid = |key, reason: &str| {
            Err(SettingsError::Invalid {
                key,
                reason: reason.into(),
            })
        };
        if self
            .backup_microphone
            .as_ref()
            .is_some_and(|pair| !pair.valid_for(self.microphone.as_deref()))
        {
            return invalid(
                SettingKey::BackupMicrophone,
                "select two distinct inputs for the configured microphone",
            );
        }
        if self
            .haas_v15
            .vocabulary_boost_quarters
            .is_some_and(|v| !(1..=20).contains(&v))
        {
            return invalid(SettingKey::HaasV15, "vocabulary boost must be 0.25 to 5");
        }
        if self
            .meetings_export_folder
            .as_deref()
            .is_some_and(|folder| !valid_meetings_export_folder(folder))
        {
            return invalid(
                SettingKey::MeetingsExportFolder,
                "must be an absolute folder path",
            );
        }
        if self.hotkey.trim().is_empty() {
            return invalid(SettingKey::Hotkey, "empty");
        }
        if !(5..=300).contains(&self.typing_wpm_en) {
            return invalid(SettingKey::TypingWpmEn, "must be 5 to 300");
        }
        if !(10..=600).contains(&self.typing_cpm_ja) {
            return invalid(SettingKey::TypingCpmJa, "must be 10 to 600");
        }
        if let HistoryRetention::Days { days: 0 } = self.history_retention {
            return invalid(SettingKey::HistoryRetention, "days must be at least 1");
        }
        if self.unload_model_after_min == Some(0) {
            return invalid(
                SettingKey::UnloadModelAfterMin,
                "minutes must be at least 1",
            );
        }
        for (lang, id) in [
            (Language::Ja, &self.models.ja),
            (Language::En, &self.models.en),
        ] {
            // Only a recognition model transcribes; the refine models list languages too.
            match crate::catalog::find(id) {
                Some(m)
                    if m.role == crate::catalog::Role::Recognition
                        && m.languages.contains(&lang) => {}
                _ => return invalid(SettingKey::Models, "unknown model for language"),
            }
        }
        for entry in &self.dictionary {
            if entry.written.trim().is_empty() {
                return invalid(SettingKey::Dictionary, "written form is empty");
            }
        }
        for (i, mode) in self.dictation_modes.entries.iter().enumerate() {
            let Some(key) = mode.shortcut.as_deref() else {
                continue;
            };
            let reserved = [
                Some(self.hotkey.as_str()),
                self.alternate_language_hotkey.as_deref(),
                self.annotations_enabled
                    .then_some(self.annotations_hotkey.as_str()),
                self.translate_enabled
                    .then_some(self.translate_hotkey.as_str()),
                self.quick_history_enabled.then_some(QUICK_HISTORY_HOTKEY),
                Some("Escape"),
            ];
            if key.is_empty()
                || key.len() > 80
                || reserved
                    .into_iter()
                    .flatten()
                    .chain(
                        self.dictation_modes.entries[..i]
                            .iter()
                            .filter_map(|m| m.shortcut.as_deref()),
                    )
                    .any(|other| same_accelerator(key, other))
            {
                return invalid(
                    SettingKey::DictationModes,
                    "mode shortcut is empty, too long or already in use",
                );
            }
        }
        if !self.valid_output_rules() {
            return invalid(SettingKey::OutputRules, "unknown output rule target");
        }
        if !self.dictation_modes.valid() {
            return invalid(SettingKey::DictationModes, "invalid mode list or selection");
        }
        if self.dictation_profiles.len() > MAX_DICTATION_PROFILES {
            return invalid(SettingKey::DictationProfiles, "too many profiles");
        }
        for (i, profile) in self.dictation_profiles.iter().enumerate() {
            if !valid_profile_bundle_id(&profile.bundle_id) {
                return invalid(SettingKey::DictationProfiles, "invalid bundle identifier");
            }
            if self.dictation_profiles[..i]
                .iter()
                .any(|p| p.bundle_id == profile.bundle_id)
            {
                return invalid(SettingKey::DictationProfiles, "duplicate bundle identifier");
            }
        }
        if self.annotations_hotkey.trim().is_empty() {
            return invalid(SettingKey::AnnotationsHotkey, "empty");
        }
        if !ANNOTATIONS_RETENTION_DAYS_RANGE.contains(&self.annotations_retention_days) {
            return invalid(SettingKey::AnnotationsRetentionDays, "must be 1 to 90");
        }
        if self.quick_history_enabled {
            let clashes = |key: &str| same_accelerator(QUICK_HISTORY_HOTKEY, key);
            if clashes(&self.hotkey)
                || self
                    .alternate_language_hotkey
                    .as_deref()
                    .is_some_and(clashes)
                || (self.annotations_enabled && clashes(&self.annotations_hotkey))
                || (self.translate_enabled && clashes(&self.translate_hotkey))
            {
                return invalid(
                    SettingKey::QuickHistoryEnabled,
                    "Shift+Option+V is already used by another Murmur shortcut",
                );
            }
        }
        if self.translate_hotkey.trim().is_empty() {
            return invalid(SettingKey::TranslateHotkey, "empty");
        }
        // The annotations and translation hotkeys are registered only while their feature is on,
        // so a clash with an unused key must not make the settings file invalid (the loader would
        // reset the field).
        if self.annotations_enabled {
            let clashes = |other: &str| same_accelerator(&self.annotations_hotkey, other);
            if clashes(&self.hotkey) {
                return invalid(
                    SettingKey::AnnotationsHotkey,
                    "same key as the dictation hotkey",
                );
            }
            if self
                .alternate_language_hotkey
                .as_deref()
                .is_some_and(clashes)
            {
                return invalid(
                    SettingKey::AnnotationsHotkey,
                    "same key as the alternate language hotkey",
                );
            }
        }
        if self.translate_enabled {
            let clashes = |other: &str| same_accelerator(&self.translate_hotkey, other);
            if clashes(&self.hotkey) {
                return invalid(
                    SettingKey::TranslateHotkey,
                    "same key as the dictation hotkey",
                );
            }
            if self
                .alternate_language_hotkey
                .as_deref()
                .is_some_and(clashes)
            {
                return invalid(
                    SettingKey::TranslateHotkey,
                    "same key as the alternate language hotkey",
                );
            }
            if self.annotations_enabled && clashes(&self.annotations_hotkey) {
                return invalid(
                    SettingKey::TranslateHotkey,
                    "same key as the annotations hotkey",
                );
            }
        }
        Ok(())
    }

    /// Reads a settings file of any known schema version and returns current settings.
    /// Unknown fields are ignored; missing fields take defaults.
    pub fn migrate(json: &str) -> Result<Settings, SettingsError> {
        let value: serde_json::Value =
            serde_json::from_str(json).map_err(|e| SettingsError::Parse(e.to_string()))?;
        if !value.is_object() {
            // serde would also accept a positional array; a settings file is always an object.
            return Err(SettingsError::Parse("not a JSON object".to_owned()));
        }
        let version = value
            .get("schema_version")
            .and_then(serde_json::Value::as_u64)
            .unwrap_or(0) as u32;
        if version > SCHEMA_VERSION {
            return Err(SettingsError::FutureVersion(version));
        }
        // Version 0 (no field) and 1 share the same shape. Add steps here as `match version`.
        let mut settings: Settings =
            serde_json::from_value(value).map_err(|e| SettingsError::Parse(e.to_string()))?;
        settings.schema_version = SCHEMA_VERSION;
        if !settings.meetings_enabled {
            settings.meetings_export_folder = None;
        }
        Ok(settings)
    }
}

/// Whether two accelerator strings name the same key combination.
///
/// The hotkey adapter accepts several spellings for one key ("Option" and "Alt", "Cmd" and
/// "Command", "S" and "KeyS", any order of modifiers, any case). Two hotkeys clash when their
/// normalised forms are equal. Syntax is not checked here; the adapter does that when it registers.
pub fn same_accelerator(a: &str, b: &str) -> bool {
    normalise_accelerator(a) == normalise_accelerator(b)
}

fn normalise_accelerator(accelerator: &str) -> (Vec<String>, String) {
    let mut modifiers: Vec<String> = Vec::new();
    let mut key = String::new();
    for part in accelerator
        .split('+')
        .map(str::trim)
        .filter(|p| !p.is_empty())
    {
        let lower = part.to_ascii_lowercase();
        let modifier = match lower.as_str() {
            "alt" | "option" => Some("alt"),
            "ctrl" | "control" => Some("ctrl"),
            "cmd" | "command" | "super" | "meta" => Some("meta"),
            "shift" => Some("shift"),
            "commandorcontrol" | "cmdorctrl" | "cmdorcontrol" | "commandorctrl" => {
                Some("cmdorctrl")
            }
            _ => None,
        };
        match modifier {
            Some(m) => modifiers.push(m.to_owned()),
            None => key = canonical_key(&lower),
        }
    }
    modifiers.sort();
    modifiers.dedup();
    (modifiers, key)
}

/// "s" and "keys" are the same key; "5" and "digit5" too.
fn canonical_key(lower: &str) -> String {
    let mut chars = lower.chars();
    match (chars.next(), chars.next()) {
        (Some(c), None) if c.is_ascii_lowercase() => format!("key{c}"),
        (Some(c), None) if c.is_ascii_digit() => format!("digit{c}"),
        _ => lower.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(written: &str) -> DictionaryEntry {
        DictionaryEntry {
            id: "11111111-2222-3333-4444-555555555555".to_owned(),
            written: written.to_owned(),
            readings: vec!["クロードコード".to_owned()],
            scope: DictionaryScope::Both,
        }
    }

    /// A change to apply to default settings, and the key it must be reported under.
    type Case = (Box<dyn Fn(&mut Settings)>, SettingKey);

    #[test]
    fn meetings_export_folder_defaults_to_none_and_rejects_nonabsolute_or_parent_paths() {
        assert!(
            Settings::migrate("{}")
                .unwrap()
                .meetings_export_folder
                .is_none()
        );
        for path in ["", "relative/path", "/folder/../other", "/nul\0invalid"] {
            let settings = Settings {
                meetings_enabled: true,
                meetings_export_folder: Some(path.to_owned()),
                ..Settings::default()
            };
            assert!(matches!(
                settings.validate(),
                Err(SettingsError::Invalid {
                    key: SettingKey::MeetingsExportFolder,
                    ..
                })
            ));
        }
        let disabled =
            Settings::migrate(r#"{"meetings_enabled":false,"meetings_export_folder":"/chosen"}"#)
                .unwrap();
        assert!(!disabled.meetings_enabled);
        assert!(disabled.meetings_export_folder.is_none());
    }

    // --- model unloading ---

    #[test]
    fn quick_history_reserves_its_accelerator_only_while_enabled() {
        let mut settings = Settings {
            hotkey: "Option+Shift+KeyV".to_owned(),
            ..Settings::default()
        };
        assert!(settings.validate().is_ok());
        settings.quick_history_enabled = true;
        assert!(matches!(
            settings.validate(),
            Err(SettingsError::Invalid {
                key: SettingKey::QuickHistoryEnabled,
                ..
            })
        ));
        settings.hotkey = Settings::default().hotkey;
        assert!(settings.validate().is_ok());
        let previous = Settings {
            quick_history_enabled: false,
            ..settings.clone()
        };
        assert_eq!(
            previous.diff(&settings),
            vec![SettingKey::QuickHistoryEnabled]
        );
    }

    #[test]
    fn model_unload_counts_from_the_last_use() {
        let keep = Settings::default();
        assert_eq!(keep.unload_model_after_min, None);
        assert!(!keep.model_unload_due(Millis::MAX));

        let ten = Settings {
            unload_model_after_min: Some(10),
            ..Settings::default()
        };
        assert!(!ten.model_unload_due(0));
        assert!(!ten.model_unload_due(10 * 60_000 - 1));
        assert!(ten.model_unload_due(10 * 60_000));
        assert!(ten.model_unload_due(Millis::MAX));
    }

    // --- defaults and validation ---

    #[test]
    fn defaults_validate() {
        let s = Settings::default();
        assert_eq!(s.validate(), Ok(()));
        assert_eq!(s.schema_version, SCHEMA_VERSION);
        assert_eq!(s.hotkey, "Alt+Space");
        assert_eq!(s.record_mode, RecordMode::Toggle);
        assert_eq!(s.language, Language::Ja);
        assert_eq!(s.models.ja, crate::catalog::DEFAULT_JA_MODEL);
        assert_eq!(s.models.en, crate::catalog::DEFAULT_EN_MODEL);
        assert!(s.auto_paste);
        assert!(!s.restore_clipboard);
        assert!(s.remove_fillers);
        assert!(s.add_final_punctuation);
        assert_eq!(s.typing_wpm_en, 40);
        assert_eq!(s.typing_cpm_ja, 80);
        assert_eq!(s.history_retention, HistoryRetention::Forever);
        assert!(!s.launch_at_login);
        assert!(s.auto_check_updates);
        assert_eq!(s.ui_language, UiLanguage::System);
        assert!(!s.onboarding_completed);
        assert!(!s.annotations_enabled);
        assert!(!s.annotations_review);
        assert_eq!(s.annotations_hotkey, "Option+Shift+KeyS");
        assert_eq!(s.annotations_retention_days, 7);
        assert!(!s.translate_enabled);
        assert_eq!(s.translate_hotkey, "Alt+Shift+KeyE");
        assert!(!s.refine_enabled);
        assert!(s.refine_lists);
    }

    #[test]
    fn annotations_hotkey_may_not_clash_while_enabled() {
        let clash = |mutate: &dyn Fn(&mut Settings)| {
            let mut s = Settings {
                annotations_enabled: true,
                ..Settings::default()
            };
            mutate(&mut s);
            s.validate()
        };
        // Same key, other spelling and order: refused under the annotations key.
        assert_eq!(
            clash(&|s| s.hotkey = "Shift+Alt+S".to_owned()),
            Err(SettingsError::Invalid {
                key: SettingKey::AnnotationsHotkey,
                reason: "same key as the dictation hotkey".to_owned(),
            })
        );
        assert!(matches!(
            clash(&|s| s.alternate_language_hotkey = Some("option+shift+keys".to_owned())),
            Err(SettingsError::Invalid {
                key: SettingKey::AnnotationsHotkey,
                ..
            })
        ));
        // A different key is fine.
        assert_eq!(
            clash(&|s| s.alternate_language_hotkey = Some("Alt+Shift+Space".to_owned())),
            Ok(())
        );
        // While the feature is off the clash is not an error: the key is not registered.
        let s = Settings {
            hotkey: "Option+Shift+KeyS".to_owned(),
            ..Settings::default()
        };
        assert_eq!(s.validate(), Ok(()));
    }

    #[test]
    fn a_refine_model_cannot_be_the_speech_model() {
        let mut s = Settings::default();
        s.models.ja = crate::catalog::DEFAULT_CLEAN_MODEL.to_owned();
        assert!(matches!(
            s.validate(),
            Err(SettingsError::Invalid {
                key: SettingKey::Models,
                ..
            })
        ));
    }

    #[test]
    fn translate_hotkey_may_not_clash_while_enabled() {
        let clash = |mutate: &dyn Fn(&mut Settings)| {
            let mut s = Settings {
                translate_enabled: true,
                ..Settings::default()
            };
            mutate(&mut s);
            s.validate()
        };
        assert_eq!(clash(&|_| {}), Ok(()));
        assert_eq!(
            clash(&|s| s.hotkey = "Shift+Option+E".to_owned()),
            Err(SettingsError::Invalid {
                key: SettingKey::TranslateHotkey,
                reason: "same key as the dictation hotkey".to_owned(),
            })
        );
        assert!(matches!(
            clash(&|s| s.alternate_language_hotkey = Some("alt+shift+keye".to_owned())),
            Err(SettingsError::Invalid {
                key: SettingKey::TranslateHotkey,
                ..
            })
        ));
        // The annotations hotkey counts only while annotations are on too.
        assert_eq!(
            clash(&|s| s.annotations_hotkey = "Alt+Shift+KeyE".to_owned()),
            Ok(())
        );
        assert_eq!(
            clash(&|s| {
                s.annotations_enabled = true;
                s.translate_hotkey = "Option+Shift+KeyS".to_owned();
            }),
            Err(SettingsError::Invalid {
                key: SettingKey::TranslateHotkey,
                reason: "same key as the annotations hotkey".to_owned(),
            })
        );
        assert!(matches!(
            clash(&|s| s.translate_hotkey = " ".to_owned()),
            Err(SettingsError::Invalid {
                key: SettingKey::TranslateHotkey,
                ..
            })
        ));
        // While translation is off the clash is not an error: the key is not registered.
        let s = Settings {
            hotkey: "Alt+Shift+KeyE".to_owned(),
            ..Settings::default()
        };
        assert_eq!(s.validate(), Ok(()));
    }

    #[test]
    fn same_accelerator_ignores_spelling_case_and_order() {
        assert!(same_accelerator("Option+Shift+KeyS", "Shift+Alt+S"));
        assert!(same_accelerator("Cmd+Shift+D", "shift+command+keyd"));
        assert!(same_accelerator("CommandOrControl+5", "CmdOrCtrl+Digit5"));
        assert!(same_accelerator(" Alt + Space ", "alt+space"));
        assert!(!same_accelerator("Alt+Space", "Alt+Shift+Space"));
        assert!(!same_accelerator("Alt+KeyS", "Ctrl+KeyS"));
        assert!(!same_accelerator("F5", "F6"));
    }

    #[test]
    fn validate_rejects_bad_values() {
        let cases: Vec<Case> = vec![
            (
                Box::new(|s| s.hotkey = "   ".to_owned()),
                SettingKey::Hotkey,
            ),
            (Box::new(|s| s.typing_wpm_en = 4), SettingKey::TypingWpmEn),
            (Box::new(|s| s.typing_wpm_en = 301), SettingKey::TypingWpmEn),
            (Box::new(|s| s.typing_cpm_ja = 9), SettingKey::TypingCpmJa),
            (Box::new(|s| s.typing_cpm_ja = 601), SettingKey::TypingCpmJa),
            (
                Box::new(|s| s.history_retention = HistoryRetention::Days { days: 0 }),
                SettingKey::HistoryRetention,
            ),
            (
                Box::new(|s| s.unload_model_after_min = Some(0)),
                SettingKey::UnloadModelAfterMin,
            ),
            (
                Box::new(|s| s.models.ja = "no-such-model".to_owned()),
                SettingKey::Models,
            ),
            // A real model, but for the other language.
            (
                Box::new(|s| s.models.en = crate::catalog::DEFAULT_JA_MODEL.to_owned()),
                SettingKey::Models,
            ),
            (
                Box::new(|s| s.models.ja = crate::catalog::VAD_MODEL.to_owned()),
                SettingKey::Models,
            ),
            (
                Box::new(|s| s.dictionary = vec![entry("  ")]),
                SettingKey::Dictionary,
            ),
            (
                Box::new(|s| s.annotations_hotkey = " ".to_owned()),
                SettingKey::AnnotationsHotkey,
            ),
            (
                Box::new(|s| s.annotations_retention_days = 0),
                SettingKey::AnnotationsRetentionDays,
            ),
            (
                Box::new(|s| s.annotations_retention_days = 91),
                SettingKey::AnnotationsRetentionDays,
            ),
        ];
        for (i, (mutate, key)) in cases.iter().enumerate() {
            let mut s = Settings::default();
            mutate(&mut s);
            match s.validate() {
                Err(SettingsError::Invalid { key: k, .. }) => assert_eq!(k, *key, "case {i}"),
                other => panic!("case {i}: expected Invalid {key:?}, got {other:?}"),
            }
        }
    }

    #[test]
    fn validate_accepts_edge_values() {
        let s = Settings {
            typing_wpm_en: 5,
            typing_cpm_ja: 600,
            history_retention: HistoryRetention::Days { days: 1 },
            unload_model_after_min: Some(1),
            models: ModelChoice {
                ja: "qwen3-asr-0.6b-q8_0".to_owned(),
                en: "qwen3-asr-0.6b-q8_0".to_owned(),
            },
            dictionary: vec![entry("Claude Code")],
            annotations_retention_days: 90,
            ..Settings::default()
        };
        assert_eq!(s.validate(), Ok(()));
        let s = Settings {
            annotations_retention_days: 1,
            ..Settings::default()
        };
        assert_eq!(s.validate(), Ok(()));
    }

    // --- diff ---

    #[test]
    fn app_profiles_use_exact_ids_and_validate_bounds() {
        let profile = AppDictationProfile {
            bundle_id: "com.example.My-app".into(),
            style: DictationStyle::Polished,
        };
        let mut s = Settings {
            dictation_profiles: vec![profile.clone()],
            ..Settings::default()
        };
        assert!(s.dictation_style(&profile.bundle_id).is_none());
        let base = s.clone();
        s.dictation_profiles_enabled = true;
        assert_eq!(base.diff(&s), [SettingKey::DictationProfilesEnabled]);
        assert_eq!(
            s.dictation_style(&profile.bundle_id),
            Some(DictationStyle::Polished)
        );
        assert!(s.dictation_style("com.example.My").is_none());
        assert!(s.dictation_style("com.example.my-app").is_none());
        assert_eq!(
            serde_json::from_str::<Settings>(&serde_json::to_string(&s).unwrap()).unwrap(),
            s
        );
        s.dictation_profiles.push(profile.clone());
        assert!(matches!(
            s.validate(),
            Err(SettingsError::Invalid {
                key: SettingKey::DictationProfiles,
                ..
            })
        ));
        s.dictation_profiles = (0..MAX_DICTATION_PROFILES)
            .map(|i| AppDictationProfile {
                bundle_id: format!("com.example.App{i}"),
                ..profile.clone()
            })
            .collect();
        assert!(s.validate().is_ok());
        s.dictation_profiles.push(profile);
        assert!(s.validate().is_err());
        for invalid in [
            "Window title",
            "https://example.com",
            ".app",
            "com..app",
            "com.-.app",
            "com.a_",
        ] {
            assert!(
                !valid_profile_bundle_id(invalid),
                "invalid bundle ID accepted"
            );
        }
    }

    #[test]
    fn diff_of_equal_settings_is_empty() {
        let s = Settings::default();
        assert!(s.diff(&s.clone()).is_empty());
        let mut other = s.clone();
        other.schema_version = 99; // not a user setting
        assert!(s.diff(&other).is_empty());
    }

    #[test]
    fn diff_reports_each_changed_key() {
        let cases: Vec<Case> = vec![
            (
                Box::new(|s| s.hotkey = "Cmd+Shift+Space".to_owned()),
                SettingKey::Hotkey,
            ),
            (
                Box::new(|s| s.record_mode = RecordMode::PushToTalk),
                SettingKey::RecordMode,
            ),
            (
                Box::new(|s| s.microphone = Some("USB Mic".to_owned())),
                SettingKey::Microphone,
            ),
            (
                Box::new(|s| s.language = Language::En),
                SettingKey::Language,
            ),
            (
                Box::new(|s| s.models.ja = "haas-ja-v1.0-q5_k".to_owned()),
                SettingKey::Models,
            ),
            (Box::new(|s| s.auto_paste = false), SettingKey::AutoPaste),
            (
                Box::new(|s| s.restore_clipboard = true),
                SettingKey::RestoreClipboard,
            ),
            (
                Box::new(|s| s.remove_fillers = false),
                SettingKey::RemoveFillers,
            ),
            (
                Box::new(|s| s.add_final_punctuation = false),
                SettingKey::AddFinalPunctuation,
            ),
            (
                Box::new(|s| s.dictionary = vec![entry("Claude Code")]),
                SettingKey::Dictionary,
            ),
            (Box::new(|s| s.typing_wpm_en = 60), SettingKey::TypingWpmEn),
            (Box::new(|s| s.typing_cpm_ja = 100), SettingKey::TypingCpmJa),
            (
                Box::new(|s| s.history_retention = HistoryRetention::Days { days: 30 }),
                SettingKey::HistoryRetention,
            ),
            (
                Box::new(|s| s.history_reformat_enabled = true),
                SettingKey::HistoryReformatEnabled,
            ),
            (
                Box::new(|s| s.launch_at_login = true),
                SettingKey::LaunchAtLogin,
            ),
            (
                Box::new(|s| s.auto_check_updates = false),
                SettingKey::AutoCheckUpdates,
            ),
            (
                Box::new(|s| s.ui_language = UiLanguage::Ja),
                SettingKey::UiLanguage,
            ),
            (Box::new(|s| s.sounds = true), SettingKey::Sounds),
            (
                Box::new(|s| s.unload_model_after_min = Some(10)),
                SettingKey::UnloadModelAfterMin,
            ),
            (
                Box::new(|s| s.alternate_language_hotkey = Some("Alt+Shift+Space".to_owned())),
                SettingKey::AlternateLanguageHotkey,
            ),
            (
                Box::new(|s| s.onboarding_completed = true),
                SettingKey::OnboardingCompleted,
            ),
            (
                Box::new(|s| s.annotations_enabled = true),
                SettingKey::AnnotationsEnabled,
            ),
            (
                Box::new(|s| s.annotations_hotkey = "Option+Shift+KeyA".to_owned()),
                SettingKey::AnnotationsHotkey,
            ),
            (
                Box::new(|s| s.annotations_retention_days = 30),
                SettingKey::AnnotationsRetentionDays,
            ),
            (
                Box::new(|s| s.translate_enabled = true),
                SettingKey::TranslateEnabled,
            ),
            (
                Box::new(|s| s.translate_hotkey = "Alt+Shift+KeyT".to_owned()),
                SettingKey::TranslateHotkey,
            ),
            (
                Box::new(|s| s.refine_enabled = true),
                SettingKey::RefineEnabled,
            ),
            (
                Box::new(|s| s.refine_lists = false),
                SettingKey::RefineLists,
            ),
        ];
        let old = Settings::default();
        let mut seen = Vec::new();
        for (mutate, key) in &cases {
            let mut new = old.clone();
            mutate(&mut new);
            assert_eq!(old.diff(&new), vec![*key], "{key:?}");
            assert_eq!(new.diff(&old), vec![*key], "{key:?} reversed");
            seen.push(*key);
        }
        // Every key is exercised exactly once (keep this list in step with `SettingKey`).
        seen.sort_by_key(|k| format!("{k:?}"));
        seen.dedup();
        assert_eq!(seen.len(), 28);
    }

    #[test]
    fn diff_reports_several_keys_in_field_order() {
        let old = Settings::default();
        let mut new = old.clone();
        new.sounds = true;
        new.hotkey = "F5".to_owned();
        new.language = Language::En;
        assert_eq!(
            old.diff(&new),
            vec![SettingKey::Hotkey, SettingKey::Language, SettingKey::Sounds]
        );
    }

    // --- migrate ---

    #[test]
    fn migrate_from_empty_object_gives_defaults() {
        let s = Settings::migrate("{}").unwrap();
        assert_eq!(s, Settings::default());
        assert_eq!(s.schema_version, SCHEMA_VERSION);
    }

    #[test]
    fn migrate_keeps_known_fields_and_ignores_unknown_ones() {
        let json = r#"{
            "schema_version": 1,
            "hotkey": "Cmd+Shift+D",
            "record_mode": "push_to_talk",
            "language": "en",
            "typing_wpm_en": 70,
            "history_retention": { "kind": "days", "days": 14 },
            "dictionary": [
                { "id": "a", "written": "Claude Code", "readings": ["cloud code"], "scope": "en" }
            ],
            "some_future_field": true,
            "another": { "nested": [1, 2, 3] }
        }"#;
        let s = Settings::migrate(json).unwrap();
        assert_eq!(s.hotkey, "Cmd+Shift+D");
        assert_eq!(s.record_mode, RecordMode::PushToTalk);
        assert_eq!(s.language, Language::En);
        assert_eq!(s.typing_wpm_en, 70);
        assert_eq!(s.history_retention, HistoryRetention::Days { days: 14 });
        assert_eq!(s.dictionary.len(), 1);
        assert_eq!(s.dictionary[0].scope, DictionaryScope::En);
        // Everything else is the default.
        assert_eq!(s.typing_cpm_ja, 80);
        assert_eq!(s.models, Settings::default().models);
        assert_eq!(s.validate(), Ok(()));
    }

    #[test]
    fn migrate_version_zero_file() {
        // A file without `schema_version` is version 0 and gets the current version.
        let s = Settings::migrate(r#"{ "auto_paste": false }"#).unwrap();
        assert!(!s.auto_paste);
        assert_eq!(s.schema_version, SCHEMA_VERSION);
    }

    #[test]
    fn migrate_refuses_a_future_version() {
        let future = SCHEMA_VERSION + 1;
        let json = format!(r#"{{ "schema_version": {future} }}"#);
        assert_eq!(
            Settings::migrate(&json),
            Err(SettingsError::FutureVersion(future))
        );
    }

    #[test]
    fn migrate_reports_broken_json() {
        for bad in [
            "",
            "not json",
            "{ \"hotkey\": ",
            "[]",
            "{ \"typing_wpm_en\": \"fast\" }",
        ] {
            match Settings::migrate(bad) {
                Err(SettingsError::Parse(_)) => {}
                other => panic!("{bad:?}: expected Parse, got {other:?}"),
            }
        }
    }

    #[test]
    fn backup_is_opt_in_and_bound_to_two_distinct_devices_and_the_named_primary() {
        let old = Settings::migrate(r#"{"microphone":"USB","sounds":true}"#).unwrap();
        assert!(old.backup_microphone.is_none());
        let pair = BackupMicrophone {
            primary_name: "USB".into(),
            primary_id: "coreaudio:usb".into(),
            backup_name: "Built-in".into(),
            backup_id: "coreaudio:internal".into(),
        };
        let mut next = old.clone();
        next.backup_microphone = Some(pair.clone());
        assert_eq!(old.diff(&next), vec![SettingKey::BackupMicrophone]);
        assert!(next.validate().is_ok());
        assert_eq!(
            Settings::migrate(&serde_json::to_string(&next).unwrap()).unwrap(),
            next
        );
        next.microphone = None;
        assert!(next.validate().is_err());
        for bad in [
            String::new(),
            pair.primary_id.clone(),
            "x".repeat(1025),
            "a\nb".into(),
        ] {
            assert!(
                !BackupMicrophone {
                    backup_id: bad,
                    ..pair.clone()
                }
                .valid_for(Some("USB"))
            );
        }
    }

    #[test]
    fn json_round_trip() {
        let s = Settings {
            hotkey: "Ctrl+Alt+M".to_owned(),
            record_mode: RecordMode::PushToTalk,
            microphone: Some("Built-in".to_owned()),
            language: Language::En,
            dictionary: vec![entry("Claude Code")],
            history_retention: HistoryRetention::Days { days: 7 },
            ui_language: UiLanguage::En,
            unload_model_after_min: Some(15),
            alternate_language_hotkey: Some("Alt+Shift+Space".to_owned()),
            annotations_enabled: true,
            annotations_retention_days: 14,
            translate_enabled: true,
            translate_hotkey: "Ctrl+Alt+KeyT".to_owned(),
            ..Settings::default()
        };
        let json = serde_json::to_string_pretty(&s).unwrap();
        let back: Settings = serde_json::from_str(&json).unwrap();
        assert_eq!(back, s);
        assert_eq!(Settings::migrate(&json).unwrap(), s);
        // Enum spellings are snake_case on disk.
        assert!(json.contains("\"record_mode\": \"push_to_talk\""));
        assert!(json.contains("\"kind\": \"days\""));
        assert!(json.contains("\"language\": \"en\""));
    }

    #[test]
    fn cleanup_settings_validate_and_round_trip_in_every_combination() {
        for enabled in [false, true] {
            for lists in [false, true] {
                for language in [Language::Ja, Language::En] {
                    let s = Settings {
                        refine_enabled: enabled,
                        refine_lists: lists,
                        language,
                        ..Settings::default()
                    };
                    assert_eq!(s.validate(), Ok(()));
                    assert_eq!(
                        s.dictation_refine(language),
                        (enabled && language == Language::Ja).then_some(
                            crate::refine::RefinePlan::new(crate::refine::RefineKind::Clean, lists)
                        )
                    );
                    let json = serde_json::to_string(&s).unwrap();
                    assert_eq!(Settings::migrate(&json).unwrap(), s);
                }
            }
        }
        for bad in [r#"{"refine_enabled":"true"}"#, r#"{"refine_lists":0}"#] {
            assert!(matches!(
                Settings::migrate(bad),
                Err(SettingsError::Parse(_))
            ));
        }
    }

    #[test]
    fn meeting_suggestions_require_separate_opt_in() {
        let old = Settings::migrate(r#"{"meetings_enabled":true}"#).unwrap();
        assert!(!Settings::default().meeting_app_suggestions);
        assert!(!old.meeting_app_suggestions);
        let mut on = old.clone();
        on.meeting_app_suggestions = true;
        assert_eq!(old.diff(&on), vec![SettingKey::MeetingAppSuggestions]);
        assert_eq!(
            Settings::migrate(&serde_json::to_string(&on).unwrap()).unwrap(),
            on
        );
    }

    #[test]
    fn agent_access_requires_an_independent_opt_in() {
        let old = Settings::migrate(r#"{"meetings_enabled":true}"#).unwrap();
        assert!(!old.meetings_agent_access);
        let mut next = old.clone();
        next.meetings_agent_access = true;
        assert_eq!(old.diff(&next), vec![SettingKey::MeetingsAgentAccess]);
        assert_eq!(
            Settings::migrate(&serde_json::to_string(&next).unwrap()).unwrap(),
            next
        );
    }

    #[test]
    fn meetings_are_off_by_default_and_an_old_file_keeps_them_off() {
        assert!(!Settings::default().meetings_enabled);
        assert!(!Settings::migrate("{}").unwrap().meetings_enabled);
        assert!(
            !Settings::migrate(r#"{"annotations_enabled":true}"#)
                .unwrap()
                .meetings_enabled,
            "an older file never turns the experiment on"
        );
        let on = Settings {
            meetings_enabled: true,
            ..Settings::default()
        };
        assert_eq!(
            Settings::default().diff(&on),
            vec![SettingKey::MeetingsEnabled]
        );
        let json = serde_json::to_string(&on).unwrap();
        assert!(json.contains("\"meetings_enabled\":true"));
        assert_eq!(Settings::migrate(&json).unwrap(), on);
    }

    #[test]
    fn old_settings_keep_cleanup_off_and_lists_on() {
        let s = Settings::migrate(r#"{"translate_enabled":true}"#).unwrap();
        assert!(!s.refine_enabled);
        assert!(s.refine_lists);
        assert!(s.translate_enabled);
    }

    #[test]
    fn dictionary_scope_includes() {
        assert!(DictionaryScope::Both.includes(Language::Ja));
        assert!(DictionaryScope::Both.includes(Language::En));
        assert!(DictionaryScope::Ja.includes(Language::Ja));
        assert!(!DictionaryScope::Ja.includes(Language::En));
        assert!(DictionaryScope::En.includes(Language::En));
        assert!(!DictionaryScope::En.includes(Language::Ja));
    }

    #[test]
    fn model_choice_for_language() {
        let m = ModelChoice {
            ja: "a".to_owned(),
            en: "b".to_owned(),
        };
        assert_eq!(m.for_language(Language::Ja), "a");
        assert_eq!(m.for_language(Language::En), "b");
    }
}

#[cfg(test)]
mod haas_v15_tests {
    use super::*;

    #[test]
    fn only_device_modes_with_verified_inference_are_useable_in_offline_requests() {
        for requested in [
            HaasCompute::CpuAndGpu,
            HaasCompute::CpuOnly,
            HaasCompute::CpuAndNeuralEngine,
            HaasCompute::All,
        ] {
            let offline = HaasV15Settings {
                compute: requested,
                ..Default::default()
            }
            .offline();
            let expected = if HaasCompute::VERIFIED.contains(&requested) {
                requested
            } else {
                HaasCompute::CpuAndGpu
            };
            assert_eq!(offline.compute, expected);
        }
    }

    #[test]
    fn settings_round_trip_and_validate_boost_range() {
        let mut s: Settings = serde_json::from_str("{}").unwrap();
        assert_eq!(s.haas_v15, HaasV15Settings::default());
        let old = s.clone();
        for quarters in [1, 20] {
            s.haas_v15.vocabulary_boost_quarters = Some(quarters);
            assert_eq!(s.haas_v15.boost(), Some(f32::from(quarters) / 4.0));
            assert_eq!(
                s.haas_v15.offline().boost(),
                Some(f32::from(quarters) / 4.0)
            );
            s.validate().unwrap();
            assert_eq!(old.diff(&s), vec![SettingKey::HaasV15]);
            let decoded: Settings =
                serde_json::from_str(&serde_json::to_string(&s).unwrap()).unwrap();
            assert_eq!(decoded.haas_v15, s.haas_v15);
        }
        for quarters in [0, 21] {
            s.haas_v15.vocabulary_boost_quarters = Some(quarters);
            assert!(matches!(
                s.validate(),
                Err(SettingsError::Invalid {
                    key: SettingKey::HaasV15,
                    ..
                })
            ));
        }
        assert_eq!(HaasLatency::Balanced.frames(), (2, 8));
    }
}
