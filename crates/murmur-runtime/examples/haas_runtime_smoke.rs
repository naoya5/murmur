//! Synthetic, no-microphone acceptance driver for the production inference worker.
//! Run only as Contents/MacOS/murmur-app within a signed fixture app bundle.
use std::fs::File;
use std::io::Read;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use murmur_core::Language;
use murmur_core::ports::{CancelToken, EngineError, ModelSpec};
use murmur_core::settings::{HaasLatency, HaasLive, HaasOutput, HaasV15Settings};
use murmur_runtime::adapters::{engine, haas_engine::EXPERIMENTAL_MODEL};
use murmur_runtime::inference::{
    HaasLiveOptions, Inference, InferenceError, StreamId, StreamRequest, TranscribeRequest,
};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    let (model, fixture, live) = match args.as_slice() {
        [model, fixture] => (model, fixture, false),
        [model, fixture, mode] if mode == "live" => (model, fixture, true),
        _ => {
            return Err(
                "usage: murmur-app /absolute/verified-model /absolute/synthetic.f32le [live]"
                    .into(),
            );
        }
    };
    let mut data = Vec::new();
    File::open(fixture)?
        .take(30 * 16_000 * 4 + 1)
        .read_to_end(&mut data)?;
    let (frames, remainder) = data.as_chunks::<4>();
    if !remainder.is_empty() || frames.is_empty() {
        return Err("invalid synthetic PCM fixture".into());
    }
    let pcm = Arc::new(
        frames
            .iter()
            .copied()
            .map(f32::from_le_bytes)
            .collect::<Vec<_>>(),
    );
    let Some(vad_entry) = murmur_core::catalog::find(murmur_core::catalog::VAD_MODEL) else {
        return Err("VAD descriptor missing".into());
    };
    // Deliberately unavailable VAD: offline uses the whole-input fallback, and a
    // successful native stream must never invoke this detector.
    let inference = Inference::spawn(engine::create_engine, |_| Err(EngineError::NotLoaded));
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let offline = HaasV15Settings {
        output: HaasOutput::Intended,
        ..Default::default()
    }
    .offline();
    let model = ModelSpec {
        entry: &EXPERIMENTAL_MODEL,
        path: PathBuf::from(model),
    };
    let vad = ModelSpec {
        entry: vad_entry,
        path: PathBuf::new(),
    };
    let request_for = |cancel| TranscribeRequest {
        haas_offline: offline,
        pcm: pcm.clone(),
        language: Language::Ja,
        model: model.clone(),
        vad: vad.clone(),
        vocabulary: Arc::from([]),
        cancel,
    };
    let stream_for = |method, cancel| StreamRequest {
        haas_live: Some(HaasLiveOptions {
            method,
            latency: HaasLatency::Balanced,
            offline,
        }),
        language: Language::Ja,
        model: model.clone(),
        vad: vad.clone(),
        vocabulary: Arc::from([]),
        cancel,
    };
    for (id, method) in if live {
        vec![
            (StreamId(1), HaasLive::Stream),
            (StreamId(2), HaasLive::Draft),
        ]
    } else {
        vec![(StreamId(1), HaasLive::Off)]
    } {
        let start = Instant::now();
        let cancel = CancelToken::new();
        let output = if method == HaasLive::Off {
            runtime.block_on(inference.transcribe(request_for(cancel)))?
        } else {
            inference.stream_start(id, stream_for(method, cancel.clone()));
            let tap = inference.stream_tap(id);
            if !inference.wait_idle(Duration::from_secs(120)) {
                return Err("native model load timed out".into());
            }
            for chunk in pcm.chunks(4000) {
                tap(chunk);
                if !inference.wait_idle(Duration::from_secs(45)) {
                    return Err("native push timed out".into());
                }
            }
            runtime.block_on(inference.stream_finish(id, request_for(cancel)))?
        };
        if output.model_id != EXPERIMENTAL_MODEL.id
            || inference.loaded_model() != Some(output.model_id)
            || output.native_haas_live != (method != HaasLive::Off)
        {
            return Err("unexpected loaded model or native fallback".into());
        }
        let text = output.raw.ok_or("no recognized text")?.text;
        if !text.contains("午前10時")
            || (method == HaasLive::Off && (text.contains("えっと") || text.contains("あの")))
        {
            return Err(
                format!("unexpected output for synthetic fixture in {method:?}: {text}").into(),
            );
        }
        println!(
            "{method:?}: total {:.2}s; final ASR stage {}ms; intended fixture matched",
            start.elapsed().as_secs_f64(),
            output.asr_ms
        );
    }
    if live {
        let id = StreamId(3);
        let cancel = CancelToken::new();
        inference.stream_start(id, stream_for(HaasLive::Stream, cancel.clone()));
        if !inference.wait_idle(Duration::from_secs(30)) {
            return Err("cancel fixture did not start".into());
        }
        inference.stream_tap(id)(&pcm[..pcm.len().min(4000)]);
        cancel.cancel();
        inference.stream_cancel(id);
        if !matches!(
            runtime.block_on(inference.stream_finish(id, request_for(cancel))),
            Err(InferenceError::Cancelled)
        ) {
            return Err("cancelled stream unexpectedly completed".into());
        }
        println!("cancelled synthetic stream returned Cancelled; no final text");
    }
    Ok(())
}
