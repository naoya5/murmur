//! Synthetic, no-microphone acceptance driver for the production inference worker.
//! Run only as Contents/MacOS/murmur-app within a signed fixture app bundle.
use std::fs::File;
use std::io::Read;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

use murmur_core::Language;
use murmur_core::ports::{CancelToken, EngineError, ModelSpec};
use murmur_core::settings::{HaasOutput, HaasV15Settings};
use murmur_runtime::adapters::{engine, haas_engine::EXPERIMENTAL_MODEL};
use murmur_runtime::inference::{Inference, TranscribeRequest};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    let [model, fixture] = args.as_slice() else {
        return Err("usage: murmur-app /absolute/verified-model /absolute/synthetic.f32le".into());
    };
    let mut data = Vec::new();
    File::open(fixture)?
        .take(30 * 16_000 * 4 + 1)
        .read_to_end(&mut data)?;
    let (frames, remainder) = data.as_chunks::<4>();
    if !remainder.is_empty() || frames.is_empty() {
        return Err("invalid synthetic PCM fixture".into());
    }
    let pcm = frames.iter().copied().map(f32::from_le_bytes).collect();
    let Some(vad_entry) = murmur_core::catalog::find(murmur_core::catalog::VAD_MODEL) else {
        return Err("VAD descriptor missing".into());
    };
    // Isolate recognition from the legacy VAD file. The normal worker supports
    // a whole-input transcription when the detector cannot be loaded.
    let inference = Inference::spawn(engine::create_engine, |_| Err(EngineError::NotLoaded));
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let start = Instant::now();
    let output = runtime.block_on(
        inference.transcribe(TranscribeRequest {
            haas_offline: HaasV15Settings {
                output: HaasOutput::Intended,
                ..Default::default()
            }
            .offline(),
            pcm: Arc::new(pcm),
            language: Language::Ja,
            model: ModelSpec {
                entry: &EXPERIMENTAL_MODEL,
                path: PathBuf::from(model),
            },
            vad: ModelSpec {
                entry: vad_entry,
                path: PathBuf::new(),
            },
            vocabulary: Arc::from([]),
            cancel: CancelToken::new(),
        }),
    )?;
    if output.model_id != EXPERIMENTAL_MODEL.id || inference.loaded_model() != Some(output.model_id)
    {
        return Err("unexpected loaded model".into());
    }
    let text = output.raw.ok_or("no recognized text")?.text;
    if !text.contains("午前10時") || text.contains("えっと") || text.contains("あの") {
        return Err(
            "unexpected intended-mode output for the fixed synthetic Japanese fixture".into(),
        );
    }
    println!(
        "{}: cold request {:.2}s; ASR body {}ms; intended fixture matched",
        output.model_id,
        start.elapsed().as_secs_f64(),
        output.asr_ms,
    );
    Ok(())
}
