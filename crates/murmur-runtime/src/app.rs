//! Services shared by the controller and the IPC commands. Assembly only: no business rules.

use std::path::PathBuf;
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
use crate::host::PillSnapshot;
use crate::inference::Inference;

/// The bundle identifier. macOS also uses it as the folder name under Application Support and
/// Logs, so the data of this app and of every other app stay apart.
pub const BUNDLE_ID: &str = "io.github.naoya5.murmur";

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
            data,
            logs,
        };
        for dir in [&paths.data, &paths.models, &paths.spool, &paths.logs] {
            std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        }
        Ok(paths)
    }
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

pub struct App {
    paths: Paths,
    settings: RwLock<Arc<Settings>>,
    pub(crate) settings_update: Mutex<()>,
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
            view: PillView::Hidden,
            language: settings.language,
            refine: None,
            annotation: None,
        };
        App {
            paths,
            settings: RwLock::new(Arc::new(settings)),
            settings_update: Mutex::new(()),
            store: Arc::new(store),
            models,
            inference,
            refiner,
            hotkeys: OnceLock::new(),
            controller: OnceLock::new(),
            last_text: Mutex::new(None),
            pill_state: Mutex::new(pill_state),
        }
    }

    /// A snapshot of the settings. Read right before use, so changes apply at once.
    pub fn settings(&self) -> Arc<Settings> {
        match self.settings.read() {
            Ok(guard) => Arc::clone(&guard),
            Err(poisoned) => Arc::clone(&poisoned.into_inner()),
        }
    }

    /// Replaces the settings. Only `settings_apply` calls this.
    pub fn replace_settings(&self, settings: Settings) {
        let settings = Arc::new(settings);
        match self.settings.write() {
            Ok(mut guard) => *guard = settings,
            Err(poisoned) => *poisoned.into_inner() = settings,
        }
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
}
