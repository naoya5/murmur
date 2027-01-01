//! Passing a single path is consent for that file. Keep OsStrings through parsing:
//! even a non-UTF8 basename must not be echoed in a diagnostic.
use std::ffi::{OsStr, OsString};
use std::io::{self, Write};
use std::path::PathBuf;
use std::process::ExitCode;

use murmur_core::{Language, catalog};

const HELP: &str = "murmur transcribe <file> [--language ja|en] [--model <catalog-id>]
Transcribe one local WAV (PCM) or M4A (AAC-LC/ALAC) to stdout; maximum one hour.
Japanese is the default. Only installed recognition and Silero VAD models are used.
No recording, downloads, clipboard, history, or saved meeting. Ctrl-C cancels.
Use -- before a filename starting with -. Errors go to stderr; no partial transcript.";
type Failure = (u8, &'static str);
const USAGE: Failure = (2, "Invalid arguments. Run murmur transcribe --help.");

struct Input {
    file: PathBuf,
    language: Language,
    model: &'static str,
}

fn parse(args: Vec<OsString>) -> Result<Input, Failure> {
    let mut file = None;
    let mut language = None;
    let mut model = None;
    let mut args = args.into_iter();
    let mut literal = false;
    while let Some(arg) = args.next() {
        if !literal && arg == "--" {
            literal = true;
        } else if !literal && arg == "--language" && language.is_none() {
            language = Some(match args.next().as_deref().and_then(OsStr::to_str) {
                Some("ja") => Language::Ja,
                Some("en") => Language::En,
                _ => return Err(USAGE),
            });
        } else if !literal && arg == "--model" && model.is_none() {
            model = Some(args.next().ok_or(USAGE)?);
        } else if (!literal && arg.as_encoded_bytes().starts_with(b"-"))
            || file.is_some()
            || arg.is_empty()
        {
            return Err(USAGE);
        } else {
            file = Some(PathBuf::from(arg));
        }
    }
    let language = language.unwrap_or(Language::Ja);
    let model = match model {
        Some(id) => catalog::for_language(language)
            .find(|e| Some(e.id) == id.to_str())
            .map(|e| e.id)
            .ok_or(USAGE)?,
        None => match language {
            Language::En => catalog::DEFAULT_EN_MODEL,
            Language::Ja => catalog::DEFAULT_JA_MODEL,
        },
    };
    let file = file.ok_or(USAGE)?;
    if !file
        .extension()
        .and_then(OsStr::to_str)
        .is_some_and(|ext| ["wav", "m4a"].iter().any(|v| ext.eq_ignore_ascii_case(v)))
    {
        return Err((2, "Choose a local WAV or M4A file."));
    }
    Ok(Input {
        file,
        language,
        model,
    })
}

pub fn command(args: Vec<OsString>) -> ExitCode {
    if args.len() == 1 && (args[0] == "--help" || args[0] == "-h") {
        return if writeln!(io::stdout().lock(), "{HELP}").is_ok() {
            ExitCode::SUCCESS
        } else {
            ExitCode::FAILURE
        };
    }
    match parse(args).and_then(run) {
        Ok(()) => ExitCode::SUCCESS,
        Err((code, message)) => {
            let _ = writeln!(io::stderr().lock(), "{message}");
            ExitCode::from(code)
        }
    }
}

#[cfg(not(target_os = "macos"))]
fn run(input: Input) -> Result<(), Failure> {
    let _ = (input.file, input.language, input.model);
    Err((1, "File transcription requires the signed macOS bundle."))
}

#[cfg(target_os = "macos")]
fn run(input: Input) -> Result<(), Failure> {
    use murmur_runtime::meetings::{FileTranscription, ImportError as E};
    use std::sync::atomic::{AtomicI32, Ordering};
    use std::time::{Duration, Instant};

    static SIGNAL: AtomicI32 = AtomicI32::new(0);
    extern "C" fn stop(signal: i32) {
        SIGNAL.store(signal, Ordering::Relaxed);
    }
    // This standalone invocation owns these dispositions until it exits. The
    // signal handler must never allocate, lock, kill a PID or call the engine.
    for signal in [libc::SIGINT, libc::SIGTERM] {
        let mut a: libc::sigaction = unsafe { std::mem::zeroed() };
        a.sa_sigaction = stop as *const () as usize;
        if unsafe { libc::sigemptyset(&mut a.sa_mask) } != 0
            || unsafe { libc::sigaction(signal, &a, std::ptr::null_mut()) } != 0
        {
            return Err((1, "Could not initialize cancellation."));
        }
    }
    let path = std::path::absolute(input.file).map_err(|_| (1, "File unavailable."))?;
    let dir = super::store::data_dir()
        .ok_or((3, "Local model folder unavailable."))?
        .join("models");
    let job = FileTranscription::default();
    let worker_job = job.clone();
    let (tx, rx) = std::sync::mpsc::sync_channel(1);
    let _worker = std::thread::Builder::new()
        .name("murmur-file".into())
        .spawn(move || {
            let _ = tx.send(worker_job.run(&path, dir, input.language, input.model));
        })
        .map_err(|_| (1, "Could not start local transcription."))?;
    let start = Instant::now();
    let interrupted = || match SIGNAL.load(Ordering::Relaxed) {
        libc::SIGINT => Some((130, "File transcription interrupted.")),
        libc::SIGTERM => Some((143, "File transcription terminated.")),
        _ if start.elapsed() >= Duration::from_secs(7200) => {
            Some((1, "File transcription timed out."))
        }
        _ => None,
    };
    let turns = loop {
        if let Some(reason) = interrupted() {
            job.cancel();
            // The decoder kills and reaps its own child; ASR is cooperative.
            // Do not wait indefinitely for an uninterruptible native/VFS call.
            let _ = rx.recv_timeout(Duration::from_secs(5));
            return Err(reason);
        }
        match rx.recv_timeout(Duration::from_millis(25)) {
            Ok(result) => break result,
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
            Err(_) => return Err((1, "Local transcription worker stopped.")),
        }
    };
    if let Some(reason) = interrupted() {
        return Err(reason);
    }
    let turns = turns.map_err(|e| match e {
        E::ModelMissing => (
            3,
            "Install the selected recognition model and Silero VAD in Murmur first.",
        ),
        E::NoSpeech => (4, "No speech detected."),
        E::Limit => (1, "File exceeds local import limits."),
        E::Unsupported => (1, "Use the CLI inside a matching signed Murmur.app bundle."),
        E::Changed => (1, "The selected file changed."),
        E::InvalidFile => (1, "Invalid or unavailable local audio file."),
        E::Timeout => (1, "Local transcription timed out."),
        _ => (1, "Local transcription failed."),
    })?;
    let mut out = io::BufWriter::new(io::stdout().lock());
    for turn in turns {
        writeln!(out, "{turn}").map_err(|_| (1, "Could not write transcript."))?;
    }
    out.flush().map_err(|_| (1, "Could not write transcript."))
}
