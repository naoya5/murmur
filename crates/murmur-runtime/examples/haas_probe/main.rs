//! Explicit developer probe of the real Core ML adapter; not available in the normal app.
mod bridge;

use std::path::Path;
use std::process::ExitCode;

use bridge::Bridge;
use murmur_core::ports::CancelToken;

fn run() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    let [helper, model, fixture] = args.as_slice() else {
        return Err("Usage: haas_probe /absolute/helper /absolute/model synthetic.f32le".into());
    };
    let file = std::fs::File::open(fixture)?;
    let mut bytes = Vec::new();
    use std::io::Read;
    file.take(30 * 16000 * 4 + 1).read_to_end(&mut bytes)?;
    if bytes.len() % 4 != 0 || bytes.len() > 30 * 16000 * 4 || bytes.is_empty() {
        return Err("invalid synthetic fixture".into());
    }
    let audio: Vec<f32> = bytes
        .chunks_exact(4)
        .map(|x| f32::from_le_bytes(x.try_into().expect("four bytes")))
        .collect();
    let mut bridge = Bridge::start(Path::new(helper))?;
    let cancel = CancelToken::new();
    let capabilities = bridge.load(Path::new(model), "cpuAndGPU", &cancel)?;
    assert_eq!(capabilities.vocabulary, Some(true));
    assert_eq!(capabilities.enrollment, Some(true));
    for mode in ["verbatim", "intended"] {
        let output = bridge.offline(&audio, mode, None, None, &cancel)?;
        if output.trim().is_empty() {
            return Err("no text produced on the synthetic fixture".into());
        }
        // Deliberately do not print recognized text here.
        println!("{mode}: received {} UTF-8 bytes", output.len());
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
