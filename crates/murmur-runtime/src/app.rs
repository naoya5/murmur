//! Services shared by the controller and the IPC commands. Assembly only: no business rules.

use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, RwLock};

use murmur_core::Language;
use murmur_core::catalog;
use murmur_core::ports::ModelSpec;
use murmur_core::session::PillView;
use murmur_core::settings::Settings;

use crate::adapters::hotkeys::Hotkeys;
use crate::adapters::models::ModelStore;
use crate::adapters::refiner::{self, Refiner};
use crate::adapters::store::Store;
use crate::controller::ControllerHandle;
use crate::host::{Host, PillSnapshot};
use crate::inference::Inference;
use crate::meetings::Meetings;
use crate::mic_lease::MicArbiter;

/// The bundle identifier. macOS also uses it as the folder name under Application Support and
/// Logs, so the data of this app and of every other app stay apart.
pub use murmur_core::BUNDLE_ID;

/// Where Murmur keeps its data.
#[derive(Debug, Clone)]
pub struct Paths {
    pub data: PathBuf,
    pub models: PathBuf,
    pub spool: PathBuf,
    pub db: PathBuf,
    pub settings: PathBuf,
    pub logs: PathBuf,
    /// Annotation bundles (experimental). Not created at start: the folder appears with the
    /// first bundle, and never while the feature is off.
    pub annotations: PathBuf,
    /// Meeting drafts (experimental). Never created at start: only an enabled capture does.
    pub meetings: PathBuf,
}

impl Paths {
    /// Resolves the paths without a UI toolkit: `~/Library/Application Support/<bundle id>` for
    /// the data and `~/Library/Logs/<bundle id>` for the logs, which is what the Tauri shell
    /// resolved before. Debug builds may run on a scratch data dir (`MURMUR_DATA_DIR`, fresh
    /// onboarding tests); an isolated instance keeps its logs beside its data, so parallel runs
    /// stay apart.
    pub fn resolve() -> Result<Paths, String> {
        let override_dir = cfg!(debug_assertions)
            .then(|| std::env::var_os("MURMUR_DATA_DIR"))
            .flatten()
            .map(PathBuf::from);
        let data = match &override_dir {
            Some(dir) => dir.clone(),
            None => support_dir("Application Support")?,
        };
        let logs = match &override_dir {
            Some(dir) => dir.join("logs"),
            None => support_dir("Logs")?,
        };
        let paths = Paths {
            models: data.join("models"),
            spool: data.join("spool"),
            db: data.join("murmur.db"),
            settings: data.join("settings.json"),
            annotations: data.join("annotations"),
            meetings: data.join("meetings"),
            data,
            logs,
        };
        for dir in [&paths.data, &paths.models, &paths.spool, &paths.logs] {
            std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        }
        Ok(paths)
    }

    /// A missing settings file is not enough to identify a first install.
    /// Only empty model/spool directories and the just-created debug log
    /// directory are expected before opening the database. Any unexpected
    /// entry (including profiles, drafts, backups and database sidecars)
    /// conservatively preserves the legacy route.
    pub fn clean_install_data(&self) -> bool {
        clean_install_root(&self.data)
    }
}

fn clean_install_root(root: &std::path::Path) -> bool {
    let Ok(mut entries) = std::fs::read_dir(root) else {
        return false;
    };
    entries.all(|entry| {
        let Ok(entry) = entry else {
            return false;
        };
        if !entry.file_type().is_ok_and(|kind| kind.is_dir()) {
            return false;
        }
        match entry.file_name().to_str() {
            Some("logs") => true,
            Some("models" | "spool") => {
                std::fs::read_dir(entry.path()).is_ok_and(|mut contents| contents.next().is_none())
            }
            _ => false,
        }
    })
}

#[cfg(test)]
#[test]
fn clean_install_gate_preserves_existing_profile_draft_model_or_settings_backup() {
    let root = std::env::temp_dir().join(format!("murmur-clean-data-{}", uuid::Uuid::new_v4()));
    for dir in ["models", "spool", "logs"] {
        std::fs::create_dir_all(root.join(dir)).unwrap();
    }
    assert!(clean_install_root(&root));
    for name in [
        "models/old.gguf",
        "spool/interrupted.pcm",
        "settings.json.bak",
        "murmur.db-wal",
    ] {
        let path = root.join(name);
        std::fs::write(&path, b"fixture").unwrap();
        assert!(!clean_install_root(&root), "{name}");
        std::fs::remove_file(path).unwrap();
    }
    for dir in ["haas-speaker", "meetings", "annotations"] {
        let path = root.join(dir);
        std::fs::create_dir(&path).unwrap();
        assert!(!clean_install_root(&root), "{dir}");
        std::fs::remove_dir(path).unwrap();
    }
    std::fs::remove_dir_all(root).unwrap();
}

/// `~/Library/<folder>/<bundle id>`: where macOS keeps one app's data (Application Support) and
/// logs (Logs).
fn support_dir(folder: &str) -> Result<PathBuf, String> {
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .filter(|path| !path.as_os_str().is_empty())
        .ok_or_else(|| "HOME is not set".to_owned())?;
    Ok(home.join("Library").join(folder).join(BUNDLE_ID))
}

/// A fresh installation must have the same verified helper and platform
/// support as an explicit model installation; no model is fetched here.
pub fn haas_platform_helper_available() -> bool {
    #[cfg(target_os = "macos")]
    {
        crate::platform::macos::meetings_supported()
            && crate::adapters::haas_model::bundled_helper().is_some()
    }
    #[cfg(not(target_os = "macos"))]
    false
}

/// A capability for the physical input pair approved at recording start. A disable/re-enable
/// is a new grant even when both devices have identical names and IDs.
#[derive(Clone)]
pub(crate) struct MicSelectionGeneration {
    serial: Arc<AtomicU64>,
    observed: u64,
}

impl MicSelectionGeneration {
    pub(crate) fn current(&self) -> bool {
        self.serial.load(Ordering::Acquire) == self.observed
    }
}

struct PublishedSettings {
    value: RwLock<Arc<Settings>>,
    mic_generation: Arc<AtomicU64>,
}

impl PublishedSettings {
    fn new(settings: Settings) -> Self {
        Self {
            value: RwLock::new(Arc::new(settings)),
            mic_generation: Arc::new(AtomicU64::new(0)),
        }
    }

    fn read(&self) -> std::sync::RwLockReadGuard<'_, Arc<Settings>> {
        self.value.read().unwrap_or_else(|p| p.into_inner())
    }

    fn for_capture(&self) -> (Arc<Settings>, MicSelectionGeneration) {
        let settings = self.read();
        let token = MicSelectionGeneration {
            serial: Arc::clone(&self.mic_generation),
            observed: self.mic_generation.load(Ordering::Acquire),
        };
        (Arc::clone(&settings), token)
    }

    fn replace(&self, next: Settings) {
        let mut current = self.value.write().unwrap_or_else(|p| p.into_inner());
        if current.microphone != next.microphone
            || current.backup_microphone != next.backup_microphone
        {
            self.mic_generation.fetch_add(1, Ordering::AcqRel);
        }
        *current = Arc::new(next);
    }
}

pub struct App {
    #[cfg(target_os = "macos")]
    haas_focus: crate::haas_focus::FocusManager,
    haas_dictation: OnceLock<Option<PathBuf>>,
    haas_helper: OnceLock<bool>,
    haas_just_installed: OnceLock<PathBuf>,
    paths: Paths,
    settings: PublishedSettings,
    review_epoch: RwLock<u64>,
    pub(crate) settings_update: Mutex<()>,
    pub settings_exit: crate::settings_apply::SettingsExitGate,
    store: Arc<Store>,
    models: ModelStore,
    inference: Inference,
    /// The local models of the refine step (experimental). Nothing runs until a recording asks.
    refiner: Refiner,
    hotkeys: OnceLock<Hotkeys>,
    controller: OnceLock<ControllerHandle>,
    /// The last delivered text, for "copy last result" (S6). Memory only.
    last_text: Mutex<Option<String>>,
    /// What the pill shows now; the pill reads it when its page loads.
    pill_state: Mutex<PillSnapshot>,
    /// The shell that shows runtime state. Set once, by the shell's assembly.
    host: OnceLock<Host>,
    /// The microphone lease shared by dictation, translation, annotations and Meetings.
    mic_lease: Arc<MicArbiter>,
    /// The Meetings experiment, once the shell installs it.
    meetings: OnceLock<Arc<Meetings>>,
}

impl App {
    pub fn new(paths: Paths, settings: Settings, store: Store, inference: Inference) -> App {
        let models = ModelStore::new(paths.models.clone());
        let model_store = models.clone();
        let refiner = Refiner::new(
            refiner::bundled_sidecar(),
            Box::new(move |step| {
                model_store
                    .spec(catalog::refine_model(step).id)
                    .map(|spec| spec.path)
            }),
        );
        let pill_state = PillSnapshot {
            using_backup: false,
            mic_interrupted: false,
            waiting_for_meeting_mic: false,
            view: PillView::Hidden,
            language: settings.language,
            refine: None,
            annotation: None,
        };
        App {
            #[cfg(target_os = "macos")]
            haas_focus: crate::haas_focus::FocusManager::new(&paths.data),
            haas_dictation: OnceLock::new(),
            haas_helper: OnceLock::new(),
            haas_just_installed: OnceLock::new(),
            paths,
            settings: PublishedSettings::new(settings),
            review_epoch: RwLock::new(0),
            settings_update: Mutex::new(()),
            settings_exit: Default::default(),
            store: Arc::new(store),
            models,
            inference,
            refiner,
            hotkeys: OnceLock::new(),
            controller: OnceLock::new(),
            last_text: Mutex::new(None),
            pill_state: Mutex::new(pill_state),
            host: OnceLock::new(),
            mic_lease: Arc::new(MicArbiter::new()),
            meetings: OnceLock::new(),
        }
    }

    /// A snapshot of the settings. Read right before use, so changes apply at once.
    pub fn settings(&self) -> Arc<Settings> {
        Arc::clone(&self.settings.read())
    }

    /// Fence old preview actions immediately when a new capture starts.
    pub fn begin_review_epoch(&self, session: u64) {
        *self.review_epoch.write().unwrap_or_else(|p| p.into_inner()) = session;
    }

    /// Serialize an explicit annotation copy against revocation (including off/on ABA).
    pub fn with_annotation_review(
        &self,
        expected: &Arc<Settings>,
        session: u64,
        action: impl FnOnce(),
    ) -> bool {
        let epoch = self.review_epoch.read().unwrap_or_else(|p| p.into_inner());
        let current = self.settings.read();
        if *epoch == session
            && Arc::ptr_eq(&current, expected)
            && current.annotations_enabled
            && current.annotations_review
        {
            action();
            true
        } else {
            false
        }
    }

    pub(crate) fn capture_settings(&self) -> (Arc<Settings>, MicSelectionGeneration) {
        self.settings.for_capture()
    }

    /// Replaces the settings. Only `settings_apply` calls this after a successful save.
    pub fn replace_settings(&self, settings: Settings) {
        self.settings.replace(settings);
    }

    pub fn paths(&self) -> &Paths {
        &self.paths
    }

    pub fn store(&self) -> &Arc<Store> {
        &self.store
    }

    pub fn models(&self) -> &ModelStore {
        &self.models
    }

    pub fn inference(&self) -> &Inference {
        &self.inference
    }

    pub fn refiner(&self) -> &Refiner {
        &self.refiner
    }

    pub fn set_hotkeys(&self, hotkeys: Hotkeys) {
        let _ = self.hotkeys.set(hotkeys);
    }

    pub fn hotkeys(&self) -> Option<&Hotkeys> {
        self.hotkeys.get()
    }

    pub fn set_controller(&self, controller: ControllerHandle) {
        let _ = self.controller.set(controller);
    }

    pub fn controller(&self) -> Option<&ControllerHandle> {
        self.controller.get()
    }

    /// The installed recognition model chosen for `language` and the installed VAD.
    pub fn model_specs(&self, language: Language) -> Option<(ModelSpec, ModelSpec)> {
        let settings = self.settings();
        let model = self.models.spec(settings.models.for_language(language))?;
        let vad = self.models.spec(catalog::VAD_MODEL)?;
        Some((model, vad))
    }

    /// Check the helper once from a blocking settings/view task.
    pub fn haas_helper_available(&self) -> bool {
        *self.haas_helper.get_or_init(haas_platform_helper_available)
    }

    fn haas_model_path(&self) -> Option<&PathBuf> {
        self.haas_just_installed
            .get()
            .or_else(|| self.haas_dictation.get()?.as_ref())
    }

    /// Verify an existing local bundle on a blocking settings or view task.
    pub fn check_haas_bundle(&self) -> bool {
        self.haas_dictation.get_or_init(|| {
            #[cfg(target_os = "macos")]
            if self.haas_helper_available() {
                return crate::adapters::haas_model::verified_installed_model(
                    &self.paths.models.join("haas-coreml"),
                )
                .ok();
            }
            None
        });
        self.haas_model_path().is_some()
    }

    pub fn check_haas_dictation(&self) -> bool {
        self.check_haas_bundle() && self.models.spec(catalog::VAD_MODEL).is_some()
    }

    #[cfg(target_os = "macos")]
    pub async fn download_haas(
        &self,
        progress: impl Fn(crate::adapters::models::DownloadProgress) + Send + Sync,
    ) -> Result<PathBuf, crate::adapters::models::ModelError> {
        let path = self.models.download_haas(progress).await?;
        let _ = self.haas_just_installed.set(path.clone());
        Ok(path)
    }

    #[cfg(target_os = "macos")]
    pub fn has_haas_focus_profile(&self) -> bool {
        self.haas_focus.has_entry()
    }

    #[cfg(target_os = "macos")]
    pub fn has_usable_haas_focus_profile(&self) -> bool {
        self.haas_focus.has_profile()
    }

    #[cfg(target_os = "macos")]
    pub fn interrupt_haas_enrollment(&self) {
        self.haas_focus.interrupt_enrollment();
    }

    /// Call only after the user explicitly confirms importing the selected clip.
    #[cfg(target_os = "macos")]
    pub async fn enroll_haas_clip(
        &self,
        clip: PathBuf,
        cancel: murmur_core::ports::CancelToken,
    ) -> Result<(), String> {
        if !self.settings().haas_v15.dictation_enabled {
            return Err("Haas v1.5 is not selected for dictation".into());
        }
        let (model, _) = self
            .dictation_model_specs(Language::Ja, true)
            .ok_or_else(|| "Verified Haas model unavailable".to_owned())?;
        // Reserve against dictation and Meetings, but never start a microphone.
        let _lease = self
            .mic_lease
            .try_acquire(crate::mic_lease::Holder::HaasEnrollment)
            .ok_or_else(|| {
                "Stop the active recording before creating a voice profile".to_owned()
            })?;
        let ticket = self
            .haas_focus
            .begin_enrollment(cancel)
            .map_err(|error| error.to_string())?;
        let cancel = ticket.cancel.clone();
        let audio = tokio::task::spawn_blocking(move || {
            crate::adapters::haas_profile::read_enrollment_clip(&clip)
        })
        .await;
        let result = match audio {
            Ok(Ok(pcm)) => self
                .inference
                .enroll_haas(model, pcm, cancel)
                .await
                .map_err(|error| error.to_string()),
            _ => Err(
                "Choose a 2–20 second, 16 kHz mono PCM16 WAV with one consenting speaker".into(),
            ),
        };
        self.haas_focus
            .complete_enrollment(ticket, result.as_ref().ok())
            .map_err(|error| error.to_string())?;
        result.map(|_| ())
    }

    #[cfg(target_os = "macos")]
    pub fn forget_haas_focus(&self) -> Result<(), String> {
        self.haas_focus.forget().map_err(|error| error.to_string())
    }

    #[cfg(target_os = "macos")]
    pub(crate) fn begin_haas_focus_use(&self) -> Option<crate::haas_focus::FocusUse> {
        // Serialize against settings revocation. A capture that started just
        // before disable cannot register a fresh use after the revocation.
        let _settings = self.settings_update.lock().ok()?;
        let options = self.settings().haas_v15;
        if !options.dictation_enabled || !options.focus_enabled {
            return None;
        }
        self.haas_focus.begin_use().ok()
    }

    #[cfg(target_os = "macos")]
    pub(crate) fn revoke_haas_focus_use(&self) {
        self.haas_focus.revoke_use();
    }

    /// Dictation does not change the saved legacy model used by other workflows.
    /// Once v1.5 is selected, a missing artifact does not fall back silently.
    pub fn dictation_model_specs(
        &self,
        language: Language,
        use_haas: bool,
    ) -> Option<(ModelSpec, ModelSpec)> {
        if !use_haas || language != Language::Ja {
            return self.model_specs(language);
        }
        #[cfg(target_os = "macos")]
        {
            let path = self.haas_model_path()?.clone();
            let vad = self.models.spec(catalog::VAD_MODEL)?;
            Some((
                ModelSpec {
                    entry: &crate::adapters::haas_engine::EXPERIMENTAL_MODEL,
                    path,
                },
                vad,
            ))
        }
        #[cfg(not(target_os = "macos"))]
        None
    }

    /// Performs startup readiness off the UI thread when this route was selected.
    pub fn prepare_haas_dictation(&self) {
        let settings = self.settings();
        if settings.haas_v15.dictation_enabled
            // Verify even with English primary, for the Japanese alternate hotkey.
            && self.check_haas_dictation()
            && settings.language == Language::Ja
            && let Some((model, vad)) = self.dictation_model_specs(Language::Ja, true)
            && self.inference.loaded_model() != Some(model.entry.id)
        {
            self.inference.preload(model, vad);
        }
    }

    /// Preload only the route selected for ordinary dictation. Legacy callers
    /// (Meetings, translation, annotations) keep using model_specs separately.
    pub fn ensure_dictation_model_loaded(&self, language: Language, use_haas: bool) {
        if let Some((model, vad)) = self.dictation_model_specs(language, use_haas)
            && self.inference.loaded_model() != Some(model.entry.id)
        {
            self.inference.preload(model, vad);
        }
    }

    /// Loads the model for `language` in the background if it is installed.
    pub fn ensure_model_loaded(&self, language: Language) {
        if let Some((model, vad)) = self.model_specs(language)
            && self.inference.loaded_model() != Some(model.entry.id)
        {
            self.inference.preload(model, vad);
        }
    }

    pub fn remember_last(&self, text: String) {
        if let Ok(mut guard) = self.last_text.lock() {
            *guard = Some(text);
        }
    }

    pub fn last_text(&self) -> Option<String> {
        self.last_text.lock().ok().and_then(|guard| guard.clone())
    }

    pub fn set_pill_state(&self, state: PillSnapshot) {
        if let Ok(mut guard) = self.pill_state.lock() {
            *guard = state;
        }
    }

    pub fn pill_state(&self) -> PillSnapshot {
        match self.pill_state.lock() {
            Ok(guard) => guard.clone(),
            Err(poisoned) => poisoned.into_inner().clone(),
        }
    }

    /// The shell that shows runtime state, once the shell has installed itself.
    pub fn host(&self) -> Option<Host> {
        self.host.get().cloned()
    }

    pub fn set_host(&self, host: Host) {
        let _ = self.host.set(host);
    }

    /// The microphone lease: dictation, translation, annotations and Meetings share one.
    pub fn mic_lease(&self) -> &MicArbiter {
        &self.mic_lease
    }

    /// The Meetings experiment, once the shell has installed it. `None` before that, and in the
    /// tests that build an `App` without it.
    pub fn meetings(&self) -> Option<&Arc<Meetings>> {
        self.meetings.get()
    }

    /// Installs the Meetings coordinator. Once: a second call keeps the first.
    pub fn install_meetings(self: &Arc<Self>) -> Arc<Meetings> {
        if let Some(existing) = self.meetings.get() {
            return Arc::clone(existing);
        }
        let meetings = Meetings::new(
            Arc::downgrade(self),
            self.paths.meetings.clone(),
            Arc::clone(&self.store),
        );
        if self.meetings.set(Arc::clone(&meetings)).is_err()
            && let Some(existing) = self.meetings.get()
        {
            return Arc::clone(existing);
        }
        meetings
    }

    /// Whether the volume that holds the data folder has `needed` bytes to spare, with a
    /// headroom margin. Used before a meeting starts; a metered read of the volume, not the file.
    pub fn meetings_disk_room(&self, needed: u64) -> bool {
        match free_bytes(&self.paths.data) {
            Some(free) => free >= needed.saturating_add(murmur_core::meetings::DISK_HEADROOM_BYTES),
            // A volume that cannot answer is not a reason to refuse: the writer reports ENOSPC.
            None => true,
        }
    }

    /// The dictionary entries that apply to `language`, snapshot at a session's start. One copy
    /// for dictation and meetings, so a vocabulary edit applies from the next session.
    pub fn scoped_vocabulary(
        &self,
        language: Language,
    ) -> Arc<[murmur_core::settings::DictionaryEntry]> {
        let settings = self.settings();
        settings
            .dictionary
            .iter()
            .filter(|entry| entry.scope.includes(language))
            .cloned()
            .collect::<Vec<_>>()
            .into()
    }
}

/// Free bytes on the volume that holds `path`, or `None` when the volume cannot say.
fn free_bytes(path: &std::path::Path) -> Option<u64> {
    use std::os::unix::ffi::OsStrExt;
    let mut raw: libc::statvfs = unsafe { std::mem::zeroed() };
    let c_path = std::ffi::CString::new(path.as_os_str().as_bytes()).ok()?;
    // SAFETY: `statvfs` fills the struct it is given; the path is a valid C string.
    let status = unsafe { libc::statvfs(c_path.as_ptr(), &mut raw) };
    if status != 0 {
        return None;
    }
    #[allow(clippy::unnecessary_cast)]
    let available = (raw.f_bavail as u64).saturating_mul(raw.f_frsize as u64);
    Some(available)
}

#[cfg(test)]
mod mic_grant_tests {
    use super::*;
    use murmur_core::settings::BackupMicrophone;

    #[test]
    fn quick_disable_and_reselect_does_not_resurrect_open_or_live_capture() {
        let settings = Settings {
            microphone: Some("Primary".into()),
            backup_microphone: Some(BackupMicrophone {
                primary_name: "Primary".into(),
                primary_id: "p".into(),
                backup_name: "Backup".into(),
                backup_id: "b".into(),
            }),
            ..Default::default()
        };
        let published = PublishedSettings::new(settings.clone());
        let (before, old_grant) = published.for_capture();
        let mut unrelated = settings.clone();
        unrelated.meetings_enabled = !settings.meetings_enabled;
        published.replace(unrelated.clone());
        assert!(old_grant.current());
        let mut off = unrelated.clone();
        off.backup_microphone = None;
        published.replace(off);
        published.replace(unrelated);
        // Both writes happened before the next owner poll or pending physical open.
        let (after, new_grant) = published.for_capture();
        assert_eq!(before.backup_microphone, after.backup_microphone);
        assert!(!old_grant.current());
        assert!(new_grant.current());
        let mut another_primary = settings;
        another_primary.microphone = None;
        another_primary.backup_microphone = None;
        published.replace(another_primary);
        assert!(!new_grant.current());
    }
}
