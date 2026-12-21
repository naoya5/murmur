//! Explicit developer probe of the real Core ML adapter; not available in the normal app.

use std::path::Path;
use std::process::ExitCode;

use murmur_core::Language;
use murmur_core::ports::{CancelToken, ModelSpec, SpeechEngine, TranscribeOptions};
use murmur_runtime::adapters::haas_engine::{EXPERIMENTAL_MODEL, HaasCoreMlEngine};

fn run() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    let [helper, model, fixture] = args.as_slice() else {
        return Err("Usage: haas_probe /absolute/helper /absolute/model synthetic.f32le".into());
    };
    murmur_runtime::adapters::haas_model::verify(Path::new(model))?;
    let file = std::fs::File::open(fixture)?;
    let mut bytes = Vec::new();
    use std::io::Read;
    file.take(30 * 16000 * 4 + 1).read_to_end(&mut bytes)?;
    if bytes.len() % 4 != 0 || bytes.len() > 30 * 16000 * 4 || bytes.is_empty() {
        return Err("invalid synthetic fixture".into());
    }
    let audio: Vec<f32> = bytes
        .as_chunks::<4>()
        .0
        .iter()
        .copied()
        .map(f32::from_le_bytes)
        .collect();
    let spec = ModelSpec {
        entry: &EXPERIMENTAL_MODEL,
        path: Path::new(model).to_path_buf(),
    };
    for mode in ["verbatim", "intended"] {
        let mut engine = HaasCoreMlEngine::new(Path::new(helper).to_path_buf(), mode);
        engine.load(&spec)?;
        assert_eq!(engine.loaded(), Some(EXPERIMENTAL_MODEL.id));
        assert!(engine.capabilities().custom_vocabulary);
        assert_eq!(engine.upstream_extra_capabilities(), (true, true));
        let output = engine.transcribe(
            &audio,
            &TranscribeOptions {
                language: Language::Ja,
                vocabulary: Default::default(),
                cancel: CancelToken::new(),
            },
        )?;
        if output.text.trim().is_empty() {
            return Err("no text produced on the synthetic fixture".into());
        }
        // Deliberately do not print recognized text here.
        println!("{mode}: received {} UTF-8 bytes", output.text.len());
    }
    Ok(())
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(_) => {
            eprintln!("Core ML developer probe failed");
            ExitCode::FAILURE
        }
    }
}
