//! Exact-ID Core ML engine. The experimental descriptor is not registered in the normal catalog.
mod bridge;

use std::path::PathBuf;

use murmur_core::Language;
use murmur_core::catalog::{Capabilities, Family, ModelEntry, Role, Tier};
use murmur_core::ports::{
    CancelToken, EngineCapabilities, EngineError, ModelSpec, RawTranscript, SpeechEngine,
    TranscribeOptions,
};
use serde_json::json;

use self::bridge::Bridge;
use crate::adapters::haas_model;

const ID: &str = murmur_core::settings::HAAS_V15_COREML_ID;

pub const EXPERIMENTAL_MODEL: ModelEntry = ModelEntry {
    id: ID,
    display_name: "Haas-ja-v1.5 (Core ML)",
    // Only needed to carry ModelSpec through the current trait. This descriptor is deliberately
    // outside catalog::CATALOG; it must not be accepted by the existing FastConformer loader.
    family: Family::FastConformer,
    role: Role::Recognition,
    tier: Tier::Standard,
    languages: &[Language::Ja],
    repository: "third-intelligence/Haas-ja-v1.5-CoreML",
    revision: "d94a9ea278fe0b23d2e4fcc3c4d5e11d547ee061",
    file: "Haas-ja-v1.5-int8",
    bytes: 717_035_892,
    sha256: "",
    license: "Apache-2.0",
    attribution: "Third Intelligence",
    capabilities: Capabilities {
        custom_vocabulary: true,
        prompt_vocabulary: false,
        punctuation: true,
        language_id: false,
    },
    tasks: &[],
    memory_bytes: None,
};

pub struct HaasCoreMlEngine {
    helper: PathBuf,
    child: Option<Bridge>,
    vocabulary: bool,
    streaming: bool,
    enrollment: bool,
    mode: &'static str,
    bundled: bool,
    load_cancel: CancelToken,
}

impl HaasCoreMlEngine {
    pub fn new(helper: PathBuf, mode: &'static str) -> Self {
        Self {
            helper,
            child: None,
            vocabulary: false,
            streaming: false,
            enrollment: false,
            mode,
            bundled: false,
            load_cancel: CancelToken::new(),
        }
    }

    pub(crate) fn bundled(
        output: murmur_core::settings::HaasOutput,
        load_cancel: CancelToken,
    ) -> Result<Self, EngineError> {
        if !cfg!(target_arch = "aarch64") || !crate::platform::macos::meetings_supported() {
            return Err(EngineError::Unsupported(
                "Haas Core ML requires Apple Silicon and macOS 15+".into(),
            ));
        }
        let helper = haas_model::bundled_helper().ok_or_else(|| {
            EngineError::Other("verified bundled Haas Core ML helper unavailable".into())
        })?;
        let mut engine = Self::new(helper, mode_name(output));
        engine.bundled = true;
        engine.load_cancel = load_cancel;
        Ok(engine)
    }

    pub fn upstream_extra_capabilities(&self) -> (bool, bool) {
        (self.streaming, self.enrollment)
    }
}

fn mode_name(output: murmur_core::settings::HaasOutput) -> &'static str {
    use murmur_core::settings::HaasOutput;
    match output {
        HaasOutput::Verbatim => "verbatim",
        HaasOutput::Intended => "intended",
    }
}

impl SpeechEngine for HaasCoreMlEngine {
    fn capabilities(&self) -> EngineCapabilities {
        // Native streaming must be integrated with recording before the app advertises it.
        EngineCapabilities {
            custom_vocabulary: self.vocabulary,
            prompt_vocabulary: false,
            streaming: false,
        }
    }

    fn loaded(&self) -> Option<&'static str> {
        self.child.as_ref().map(|_| ID)
    }

    fn load(&mut self, model: &ModelSpec) -> Result<(), EngineError> {
        self.unload();
        if model.entry.id != ID || model.entry.role != Role::Recognition || !model.path.is_dir() {
            return Err(EngineError::Unsupported(
                "not a Haas v1.5 Core ML directory".into(),
            ));
        }
        if self.bundled {
            let root = model.path.parent().ok_or(EngineError::NotLoaded)?;
            let path = haas_model::verified_installed_model(root).map_err(|_| {
                EngineError::ModelFile("Haas Core ML artifact failed verification".into())
            })?;
            if model.path != path {
                return Err(EngineError::ModelFile(
                    "unexpected Haas Core ML artifact path".into(),
                ));
            }
        }
        let mut child = Bridge::start(&self.helper)?;
        let reply = child.load(&model.path, "cpuAndGPU", &self.load_cancel)?;
        self.vocabulary = reply.vocabulary.unwrap_or(false);
        self.streaming = reply.streaming.unwrap_or(false);
        self.enrollment = reply.enrollment.unwrap_or(false);
        self.child = Some(child);
        Ok(())
    }

    fn unload(&mut self) {
        self.child = None;
        self.vocabulary = false;
        self.streaming = false;
        self.enrollment = false;
    }

    fn transcribe(
        &mut self,
        pcm: &[f32],
        opts: &TranscribeOptions,
    ) -> Result<RawTranscript, EngineError> {
        if opts.language != Language::Ja {
            return Err(EngineError::Unsupported(
                "Haas v1.5 only recognizes Japanese".into(),
            ));
        }
        let words = (self.vocabulary && !opts.vocabulary.is_empty()).then(|| {
            json!(
                opts.vocabulary
                    .iter()
                    .map(|w| json!({
                        "written": w.written,
                        "readings": w.readings,
                    }))
                    .collect::<Vec<_>>()
            )
        });
        let result = self.child.as_mut().ok_or(EngineError::NotLoaded)?.offline(
            pcm,
            self.mode,
            words,
            None,
            &opts.cancel,
        );
        if result.is_err() {
            // A pipe deadline/cancel can have killed the helper: do not advertise a stale load.
            self.unload();
        }
        result.map(|text| RawTranscript {
            text,
            languages: vec![],
        })
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)] // Test fixture setup failures should fail the test.
mod tests {
    use super::*;
    use std::fs;
    use std::os::unix::fs::PermissionsExt;
    use std::time::{SystemTime, UNIX_EPOCH};

    struct Fixture(PathBuf);

    impl Fixture {
        fn new() -> Self {
            let clock = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            let root = std::env::temp_dir()
                .join(format!("murmur-haas-mock-{}-{clock}", std::process::id()));
            fs::create_dir(&root).unwrap();
            let helper = root.join("helper");
            fs::write(&helper, r#"#!/bin/sh
while IFS= read -r line; do
  case "$line" in
    *'"op":"load"'*) printf '%s\n' '{"ok":true,"modes":["verbatim","intended"],"streaming":true,"enrollment":true,"vocabulary":true}' ;;
    *'"mode":"intended"'*'"op":"transcribe"'*) printf '%s\n' '{"ok":true,"text":"整文"}' ;;
    *) printf '%s\n' '{"ok":false,"error":"invalid"}' ;;
  esac
done
"#).unwrap();
            fs::set_permissions(&helper, fs::Permissions::from_mode(0o700)).unwrap();
            Self(root)
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn exact_model_route_propagates_intended_mode_and_never_falls_back() {
        let fixture = Fixture::new();
        let mut engine = HaasCoreMlEngine::new(
            fixture.0.join("helper"),
            mode_name(murmur_core::settings::HaasOutput::Intended),
        );
        let spec = ModelSpec {
            entry: &EXPERIMENTAL_MODEL,
            path: fixture.0.clone(),
        };
        engine.load(&spec).unwrap();
        assert_eq!(engine.loaded(), Some(ID));
        assert!(engine.capabilities().custom_vocabulary);
        assert!(!engine.capabilities().streaming);
        let opts = TranscribeOptions {
            language: Language::Ja,
            vocabulary: Default::default(),
            cancel: CancelToken::new(),
        };
        let result = engine.transcribe(&[0.5; 1600], &opts).unwrap();
        assert_eq!(result.text, "整文");
        opts.cancel.cancel();
        assert_eq!(
            engine.transcribe(&[0.5; 1600], &opts),
            Err(EngineError::Cancelled)
        );
        assert_eq!(engine.loaded(), None);
        let legacy = murmur_core::catalog::find(murmur_core::catalog::DEFAULT_JA_MODEL).unwrap();
        let wrong = ModelSpec {
            entry: legacy,
            path: fixture.0.clone(),
        };
        assert!(matches!(
            engine.load(&wrong),
            Err(EngineError::Unsupported(_))
        ));
        assert_eq!(engine.loaded(), None);
    }
}
