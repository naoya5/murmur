//! Exact-ID Core ML engine. The experimental descriptor is not registered in the normal catalog.
mod bridge;

use std::path::PathBuf;

use murmur_core::Language;
use murmur_core::catalog::{Capabilities, Family, ModelEntry, Role, Tier};
use murmur_core::ports::{
    CancelToken, EngineCapabilities, EngineError, ModelSpec, RawTranscript, SpeechEngine,
    TranscribeOptions,
};
use murmur_core::settings::{HaasCompute, HaasLatency, HaasLive, HaasOffline};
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
    compute_units: &'static str,
    boost: Option<f32>,
    bundled: bool,
    load_cancel: CancelToken,
    live_active: bool,
    focus: Option<std::sync::Arc<crate::adapters::haas_profile::Voiceprint>>,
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
            compute_units: "cpuAndGPU",
            boost: None,
            bundled: false,
            load_cancel: CancelToken::new(),
            live_active: false,
            focus: None,
        }
    }

    pub(crate) fn bundled(
        options: HaasOffline,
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
        let mut engine = Self::new(helper, mode_name(options.output)).configured(options);
        engine.bundled = true;
        engine.load_cancel = load_cancel;
        Ok(engine)
    }

    fn configured(mut self, options: HaasOffline) -> Self {
        self.compute_units = compute_name(options.compute);
        self.boost = options.boost();
        self
    }

    pub(crate) fn use_voice_focus(
        &mut self,
        profile: std::sync::Arc<crate::adapters::haas_profile::Voiceprint>,
    ) -> Result<(), EngineError> {
        if !self.enrollment || self.live_active {
            return Err(EngineError::Unsupported(
                "Haas speaker focus unavailable".into(),
            ));
        }
        self.focus = Some(profile);
        Ok(())
    }

    /// Explicit clip enrollment only. No microphone capture or persistence here.
    pub fn enroll(
        &mut self,
        pcm: &[f32],
        cancel: &CancelToken,
    ) -> Result<crate::adapters::haas_profile::Voiceprint, EngineError> {
        if !self.enrollment || self.live_active {
            return Err(EngineError::Unsupported(
                "Haas enrollment unavailable".into(),
            ));
        }
        let values = self
            .child
            .as_mut()
            .ok_or(EngineError::NotLoaded)?
            .enroll(pcm, cancel);
        let result = values.and_then(|values| {
            crate::adapters::haas_profile::Voiceprint::from_values(values)
                .map_err(|_| EngineError::Other("invalid Haas enrollment result".into()))
        });
        if result.is_err() {
            self.unload();
        }
        result
    }

    /// Opens the actual upstream stateful recognizer. No VAD or offline chunking.
    pub fn begin_live(
        &mut self,
        method: HaasLive,
        latency: HaasLatency,
        opts: &TranscribeOptions,
    ) -> Result<(), EngineError> {
        if self.live_active || !self.streaming || opts.language != Language::Ja {
            return Err(EngineError::Unsupported("Haas live unavailable".into()));
        }
        let (name, frames) = match method {
            HaasLive::Off => return Err(EngineError::Unsupported("Haas live is off".into())),
            HaasLive::Stream => ("stream", Some(latency.frames())),
            HaasLive::Draft => ("draft", None),
        };
        let words = self
            .vocabulary
            .then(|| vocabulary_payload(&opts.vocabulary))
            .flatten();
        let boost = words.as_ref().and(self.boost);
        let command = json!({
            "op": "start", "mode": self.mode, "method": name,
            "chunk": frames.map(|x| x.0), "right": frames.map(|x| x.1),
            "words": words, "alpha": boost,
        });
        let result = self
            .child
            .as_mut()
            .ok_or(EngineError::NotLoaded)?
            .live_start(command, &opts.cancel);
        if result.is_ok() {
            self.live_active = true;
        } else {
            self.unload();
        }
        result
    }

    /// Push one bounded converter block. Open text is provisional and never saved or delivered.
    pub fn push_live(
        &mut self,
        pcm: &[f32],
        cancel: &CancelToken,
    ) -> Result<Option<String>, EngineError> {
        if !self.live_active {
            return Err(EngineError::NotLoaded);
        }
        let result = self
            .child
            .as_mut()
            .ok_or(EngineError::NotLoaded)?
            .live_push(pcm, cancel);
        if result.is_err() {
            self.unload();
        }
        result.map(|reply| reply.preview)
    }

    pub fn finish_live(&mut self, cancel: &CancelToken) -> Result<RawTranscript, EngineError> {
        if !self.live_active {
            return Err(EngineError::NotLoaded);
        }
        self.live_active = false;
        let result = self
            .child
            .as_mut()
            .ok_or(EngineError::NotLoaded)?
            .live_finish(cancel);
        if result.is_err() {
            self.unload();
        }
        result.map(|text| RawTranscript {
            text,
            languages: vec![],
        })
    }

    pub fn cancel_live(&mut self) {
        if !self.live_active {
            return;
        }
        if self
            .child
            .as_mut()
            .is_some_and(|child| child.live_cancel().is_ok())
        {
            self.live_active = false;
        } else {
            self.unload();
        }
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

fn compute_name(compute: HaasCompute) -> &'static str {
    match compute {
        HaasCompute::CpuAndGpu => "cpuAndGPU",
        HaasCompute::CpuAndNeuralEngine => "cpuAndNeuralEngine",
        HaasCompute::CpuOnly => "cpuOnly",
        HaasCompute::All => "all",
    }
}

fn vocabulary_payload(
    entries: &[murmur_core::settings::DictionaryEntry],
) -> Option<serde_json::Value> {
    // The helper enforces per-term limits. Reserve room for worst-case escaped
    // dictionary text while leaving the largest allowed PCM frame below its cap.
    const MAX_WIRE_DICTIONARY: usize = 96 * 1024;
    let mut wire = 2;
    let mut words = Vec::new();
    for entry in entries {
        if words.len() == 500 {
            break;
        }
        if entry.written.trim().is_empty()
            || entry.written.len() > 256
            || entry.readings.len() > 16
            || entry.readings.iter().any(|read| read.len() > 256)
        {
            continue;
        }
        let word = json!({"written": entry.written, "readings": entry.readings});
        let size = word.to_string().len() + 1;
        if wire + size > MAX_WIRE_DICTIONARY {
            break;
        }
        wire += size;
        words.push(word);
    }
    (!words.is_empty()).then_some(serde_json::Value::Array(words))
}

impl SpeechEngine for HaasCoreMlEngine {
    fn capabilities(&self) -> EngineCapabilities {
        EngineCapabilities {
            custom_vocabulary: self.vocabulary,
            prompt_vocabulary: false,
            streaming: self.streaming,
        }
    }

    fn supports_speaker_focus(&self) -> bool {
        self.enrollment && self.child.is_some()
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
        let reply = child.load(&model.path, self.compute_units, &self.load_cancel)?;
        self.vocabulary = reply.vocabulary.unwrap_or(false);
        self.streaming = reply.streaming.unwrap_or(false);
        self.enrollment = reply.enrollment.unwrap_or(false);
        self.child = Some(child);
        Ok(())
    }

    fn unload(&mut self) {
        self.child = None;
        self.focus = None;
        self.live_active = false;
        self.vocabulary = false;
        self.streaming = false;
        self.enrollment = false;
    }

    fn transcribe(
        &mut self,
        pcm: &[f32],
        opts: &TranscribeOptions,
    ) -> Result<RawTranscript, EngineError> {
        if self.live_active || opts.language != Language::Ja {
            return Err(EngineError::Unsupported(
                "Haas v1.5 only recognizes Japanese".into(),
            ));
        }
        let words = self
            .vocabulary
            .then(|| vocabulary_payload(&opts.vocabulary))
            .flatten();
        let boost = words.as_ref().and(self.boost);
        let result = self.child.as_mut().ok_or(EngineError::NotLoaded)?.offline(
            pcm,
            self.mode,
            words,
            boost,
            self.focus
                .as_deref()
                .map(crate::adapters::haas_profile::Voiceprint::values),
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
    *'"computeUnits":"cpuOnly"'*'"op":"load"'*) printf '%s\n' '{"ok":true,"modes":["verbatim","intended"],"streaming":true,"enrollment":true,"vocabulary":true}' ;;
    *'"computeUnits":"cpuAndGPU"'*'"op":"load"'*) printf '%s\n' '{"ok":true,"modes":["verbatim","intended"],"streaming":true,"enrollment":true,"vocabulary":true}' ;;
    *'"alpha":1.25'*'"mode":"intended"'*'"op":"transcribe"'*'"written":"朝霧時報"'*) printf '%s\n' '{"ok":true,"text":"辞書を受け取った"}' ;;
    *'"alpha":null'*'"mode":"intended"'*'"op":"transcribe"'*'"voiceprint":[1.0,'*'"words":null'*) printf '%s\n' '{"ok":true,"text":"話者指定"}' ;;
    *'"alpha":null'*'"mode":"intended"'*'"op":"transcribe"'*'"words":null'*) printf '%s\n' '{"ok":true,"text":"整文"}' ;;
    *'"chunk":1'*'"method":"stream"'*'"op":"start"'*'"right":6'*) printf '%s\n' '{"ok":true}' ;;
    *'"chunk":null'*'"method":"draft"'*'"op":"start"'*'"right":null'*) printf '%s\n' '{"ok":true}' ;;
    *'"op":"push"'*) printf '%s\n' '{"ok":true,"text":"確定途中","preview":"暫定"}' ;;
    *'"op":"finish"'*) printf '%s\n' '{"ok":true,"text":"最終"}' ;;
    *'"op":"cancel"'*) printf '%s\n' '{"ok":true}' ;;
    *'"op":"enroll"'*) printf '%s' '{"ok":true,"voiceprint":[1'
      i=1; while [ "$i" -lt 192 ]; do printf ',0'; i=$((i+1)); done
      printf '%s\n' ']}' ;;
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
        assert!(engine.capabilities().streaming);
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
    #[test]
    fn offline_compute_dictionary_and_quarter_strength_reach_swift_protocol() {
        use murmur_core::settings::{
            DictionaryEntry, DictionaryScope, HaasOutput, HaasV15Settings,
        };
        let fixture = Fixture::new();
        let options = HaasV15Settings {
            output: HaasOutput::Intended,
            compute: HaasCompute::CpuOnly,
            vocabulary_boost_quarters: Some(5),
            ..Default::default()
        }
        .offline();
        let mut engine = HaasCoreMlEngine::new(fixture.0.join("helper"), mode_name(options.output))
            .configured(options);
        engine
            .load(&ModelSpec {
                entry: &EXPERIMENTAL_MODEL,
                path: fixture.0.clone(),
            })
            .unwrap();
        let entry = DictionaryEntry {
            id: "haas-fixture-word".into(),

            written: "朝霧時報".into(),
            readings: vec!["あしたのかいぎ".into()],
            scope: DictionaryScope::Ja,
        };
        let opts = TranscribeOptions {
            language: Language::Ja,
            vocabulary: std::sync::Arc::from([entry]),
            cancel: CancelToken::new(),
        };
        let output = engine.transcribe(&[0.5; 1600], &opts).unwrap();
        assert_eq!(output.text, "辞書を受け取った");
        let empty = TranscribeOptions {
            vocabulary: Default::default(),
            ..opts
        };
        let output = engine.transcribe(&[0.5; 1600], &empty).unwrap();
        assert_eq!(output.text, "整文");
    }
    #[test]
    fn dictionary_payload_bounds_serialized_size_and_drops_invalid_entries() {
        use murmur_core::settings::{DictionaryEntry, DictionaryScope};
        let repeated = DictionaryEntry {
            id: "escaped".into(),
            written: "短語".into(),
            readings: vec!["\u{0001}".repeat(256); 16],
            scope: DictionaryScope::Ja,
        };
        let mut entries = vec![DictionaryEntry {
            written: "長".repeat(257),
            ..repeated.clone()
        }];
        entries.extend(std::iter::repeat_n(repeated, 500));
        let words = vocabulary_payload(&entries).unwrap();
        assert!(words.to_string().len() <= 96 * 1024);
        let words = words.as_array().unwrap();
        assert!(!words.is_empty() && words.len() < 500);
        assert!(words.iter().all(|word| word["written"] == "短語"));
    }
    #[test]
    fn native_stream_draft_finish_and_cancel_are_distinct_protocol_operations() {
        let fixture = Fixture::new();
        let mut engine = HaasCoreMlEngine::new(fixture.0.join("helper"), "intended");
        engine
            .load(&ModelSpec {
                entry: &EXPERIMENTAL_MODEL,
                path: fixture.0.clone(),
            })
            .unwrap();
        let opts = TranscribeOptions {
            language: Language::Ja,
            vocabulary: Default::default(),
            cancel: CancelToken::new(),
        };
        engine
            .begin_live(HaasLive::Stream, HaasLatency::Fast, &opts)
            .unwrap();
        assert!(
            engine
                .begin_live(HaasLive::Draft, HaasLatency::Fast, &opts)
                .is_err()
        );
        assert_eq!(
            engine
                .push_live(&[0.5; 1600], &opts.cancel)
                .unwrap()
                .as_deref(),
            Some("暫定")
        );
        assert!(engine.transcribe(&[0.5; 1600], &opts).is_err());
        assert_eq!(engine.finish_live(&opts.cancel).unwrap().text, "最終");

        engine
            .begin_live(HaasLive::Draft, HaasLatency::Fast, &opts)
            .unwrap();
        engine.cancel_live();
        assert!(engine.finish_live(&opts.cancel).is_err());
        engine
            .begin_live(HaasLive::Draft, HaasLatency::Fast, &opts)
            .unwrap();
        opts.cancel.cancel();
        assert!(matches!(
            engine.push_live(&[0.5; 1600], &opts.cancel),
            Err(EngineError::Cancelled)
        ));
        assert_eq!(engine.loaded(), None);
    }
    #[test]
    fn enrollment_uses_explicit_bounded_pcm_and_validates_the_result() {
        let fixture = Fixture::new();
        let mut engine = HaasCoreMlEngine::new(fixture.0.join("helper"), "intended");
        let cancel = CancelToken::new();
        assert!(engine.enroll(&[0.5; 32_000], &cancel).is_err());
        engine
            .load(&ModelSpec {
                entry: &EXPERIMENTAL_MODEL,
                path: fixture.0.clone(),
            })
            .unwrap();
        let embedding = engine.enroll(&[0.5; 32_000], &cancel).unwrap();
        assert_eq!(embedding.values().len(), 192);
        assert!(engine.enroll(&[0.5; 1599], &cancel).is_err());
    }
    #[test]
    fn private_profile_is_sent_only_for_explicitly_focused_transcription() {
        let fixture = Fixture::new();
        let model = ModelSpec {
            entry: &EXPERIMENTAL_MODEL,
            path: fixture.0.clone(),
        };
        let mut engine = HaasCoreMlEngine::new(fixture.0.join("helper"), "intended");
        engine.load(&model).unwrap();
        let cancel = CancelToken::new();
        let voice = engine.enroll(&[0.5; 32_000], &cancel).unwrap();
        engine.use_voice_focus(std::sync::Arc::new(voice)).unwrap();
        let options = TranscribeOptions {
            language: Language::Ja,
            vocabulary: Default::default(),
            cancel,
        };
        assert_eq!(
            engine.transcribe(&[0.5; 1600], &options).unwrap().text,
            "話者指定"
        );
        engine.load(&model).unwrap();
        assert_eq!(
            engine.transcribe(&[0.5; 1600], &options).unwrap().text,
            "整文"
        );
    }
}
