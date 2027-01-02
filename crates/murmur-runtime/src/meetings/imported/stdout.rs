//! Explicit file-only recognition. No App, store, microphone, settings writes,
//! or scratch directory. A failed or cancelled run publishes no partial turns.
use super::*;
use crate::adapters::{engine, import_audio, models::ModelStore};
use murmur_core::catalog;
use std::path::Path;

#[derive(Clone)]
pub struct FileTranscription(Job);

impl Default for FileTranscription {
    fn default() -> Self {
        Self(Job::new())
    }
}

impl FileTranscription {
    pub fn cancel(&self) {
        self.0.cancel();
    }

    pub fn run(
        &self,
        path: &Path,
        model_dir: PathBuf,
        language: Language,
        model_id: &str,
    ) -> Result<Vec<String>, ImportError> {
        let selection = import_audio::inspect(path).map_err(decode_error)?;
        if self.0.cancelled() {
            return Err(ImportError::Cancelled);
        }
        let models = ModelStore::new(model_dir);
        let model = models
            .spec(model_id)
            .filter(|m| {
                m.entry.role == catalog::Role::Recognition && m.entry.languages.contains(&language)
            })
            .ok_or(ImportError::ModelMissing)?;
        let vad = models
            .spec(catalog::VAD_MODEL)
            .ok_or(ImportError::ModelMissing)?;
        let pipeline = Pipeline {
            language,
            model,
            vad,
            vocabulary: Arc::from([]),
            dictionary: Vec::new(),
            apply_dictionary: false,
            remove_fillers: false,
            final_punctuation: false,
        };

        // Keep at most one hour of i16, not one hour of f32 plus a named file.
        // Decode and authenticate to completion before the first ASR call.
        let mut samples = Vec::new();
        let max = meetings::frame_at(meetings::MAX_CAPTURE_MS) as usize;
        let frames = import_audio::decode_isolated(&selection, &self.0.decode_cancel, |chunk| {
            let next = samples
                .len()
                .checked_add(chunk.len())
                .filter(|&n| n <= max)
                .ok_or(import_audio::DecodeError::Limit)?;
            if next > samples.capacity() {
                let target = samples.capacity().saturating_mul(2).max(next).min(max);
                samples
                    .try_reserve_exact(target - samples.len())
                    .map_err(|_| import_audio::DecodeError::Limit)?;
            }
            samples.extend_from_slice(chunk);
            Ok(())
        })
        .map_err(decode_error)?;
        if frames != samples.len() as u64 {
            return Err(ImportError::InvalidFile);
        }
        if self.0.cancelled() {
            return Err(ImportError::Cancelled);
        }
        let inference = Inference::spawn(engine::create_engine, engine::create_vad);
        let result = transcribe_pcm(
            frames,
            &pipeline,
            &self.0,
            |start, end| {
                Ok(samples[start as usize..end as usize]
                    .iter()
                    .map(|&s| f32::from(s) / 32768.0)
                    .collect())
            },
            &mut |_| {},
            |request| inference.meeting_window(request),
        );
        inference.shutdown(Duration::from_secs(5));
        result.map(|turns| turns.into_iter().map(|t| t.text).collect())
    }
}
