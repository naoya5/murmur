//! Private child-process bridge for the optional Haas v1.5 Core ML runtime.
//! Not registered in the default engine factory until model installation and routing are wired.

use std::io::{BufRead, BufReader, Read, Write};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use murmur_core::ports::{CancelToken, EngineError};
use serde::Deserialize;
use serde_json::{Value, json};

const MAX_REPLY: u64 = 128 * 1024;

#[derive(Deserialize)]
pub(crate) struct Reply {
    pub ok: bool,
    pub error: Option<String>,
    pub text: Option<String>,
    pub preview: Option<String>,
    pub modes: Option<Vec<String>>,
    pub streaming: Option<bool>,
    pub vocabulary: Option<bool>,
    pub enrollment: Option<bool>,
    pub voiceprint: Option<Vec<f32>>,
}

pub(crate) struct Bridge {
    process: Child,
    sender: Option<mpsc::SyncSender<Vec<u8>>>,
    replies: Receiver<Option<Reply>>,
    worker: Option<JoinHandle<()>>,
}

fn valid_reply(reply: Reply) -> Result<Reply, EngineError> {
    if reply.ok && reply.error.is_none() {
        Ok(reply)
    } else {
        Err(unavailable())
    }
}

fn unavailable() -> EngineError {
    EngineError::Other("Haas Core ML runtime unavailable".into())
}

impl Bridge {
    // This is not a locator: production caller must supply its signed bundled helper and verified model.
    pub fn start(helper: &Path) -> Result<Self, EngineError> {
        if !helper.is_absolute() || !helper.is_file() {
            return Err(unavailable());
        }
        let mut process = Command::new(helper)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|_| unavailable())?;
        let (Some(mut stdin), Some(stdout)) = (process.stdin.take(), process.stdout.take()) else {
            let _ = process.kill();
            let _ = process.wait();
            return Err(unavailable());
        };
        let mut stdout = BufReader::new(stdout);
        let (sender, incoming) = mpsc::sync_channel::<Vec<u8>>(1);
        let (outgoing, replies) = mpsc::channel();
        let worker = thread::spawn(move || {
            while let Ok(request) = incoming.recv() {
                let response = (|| {
                    stdin.write_all(&request).ok()?;
                    stdin.write_all(b"\n").ok()?;
                    let mut data = Vec::new();
                    (&mut stdout)
                        .take(MAX_REPLY)
                        .read_until(b'\n', &mut data)
                        .ok()?;
                    if data.last() != Some(&b'\n') {
                        return None;
                    }
                    serde_json::from_slice(&data).ok()
                })();
                let failed = response.is_none();
                if outgoing.send(response).is_err() || failed {
                    break;
                }
            }
        });
        Ok(Self {
            process,
            sender: Some(sender),
            replies,
            worker: Some(worker),
        })
    }

    fn request(
        &mut self,
        body: Value,
        cancel: &CancelToken,
        timeout: Duration,
    ) -> Result<Reply, EngineError> {
        if cancel.is_cancelled() {
            return Err(EngineError::Cancelled);
        }
        let encoded = serde_json::to_vec(&body).map_err(|_| unavailable())?;
        if encoded.len() > 5_200_000 {
            return Err(EngineError::Unsupported(
                "Haas request exceeds local IPC limit".into(),
            ));
        }
        self.sender
            .as_ref()
            .ok_or_else(unavailable)?
            .try_send(encoded)
            .map_err(|_| unavailable())?;
        let start = Instant::now();
        loop {
            if cancel.is_cancelled() || start.elapsed() >= timeout {
                self.stop();
                return Err(if cancel.is_cancelled() {
                    EngineError::Cancelled
                } else {
                    unavailable()
                });
            }
            match self.replies.recv_timeout(Duration::from_millis(10)) {
                Ok(Some(reply)) => return Ok(reply),
                Ok(None) | Err(mpsc::RecvTimeoutError::Disconnected) => {
                    self.stop();
                    return Err(unavailable());
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {}
            }
        }
    }

    pub fn load(
        &mut self,
        model: &Path,
        units: &str,
        cancel: &CancelToken,
    ) -> Result<Reply, EngineError> {
        let model = model
            .to_str()
            .filter(|_| model.is_absolute())
            .ok_or_else(unavailable)?;
        let reply = self.request(
            json!({"op":"load","model":model,"computeUnits":units}),
            cancel,
            Duration::from_secs(150),
        )?;
        if !reply.ok
            || reply.modes.as_ref().is_none_or(|modes| {
                !modes.iter().any(|m| m == "verbatim") || !modes.iter().any(|m| m == "intended")
            })
            || reply.streaming != Some(true)
        {
            return Err(EngineError::ModelFile(
                "Haas v1.5 Core ML bundle could not be loaded".into(),
            ));
        }
        Ok(reply)
    }

    pub fn offline(
        &mut self,
        pcm: &[f32],
        mode: &str,
        words: Option<Value>,
        alpha: Option<f32>,
        voiceprint: Option<&[f32]>,
        cancel: &CancelToken,
    ) -> Result<String, EngineError> {
        if pcm.is_empty() {
            return Ok(String::new());
        }
        if pcm.len() > 30 * 16_000 || pcm.iter().any(|x| !x.is_finite() || x.abs() > 1.0) {
            return Err(EngineError::Unsupported("invalid Haas audio".into()));
        }
        let pcm = encode_pcm(pcm);
        let reply = self.request(
            json!({"op":"transcribe","mode":mode,"words":words,"alpha":alpha,"voiceprint":voiceprint,"pcm":pcm}),
            cancel,
            Duration::from_secs(60),
        )?;
        if !reply.ok || reply.error.is_some() {
            return Err(unavailable());
        }
        reply.text.ok_or_else(unavailable)
    }

    pub fn enroll(&mut self, pcm: &[f32], cancel: &CancelToken) -> Result<Vec<f32>, EngineError> {
        if !(32_000..=320_000).contains(&pcm.len())
            || pcm.iter().any(|x| !x.is_finite() || x.abs() > 1.0)
        {
            return Err(EngineError::Unsupported(
                "invalid Haas enrollment clip".into(),
            ));
        }
        self.request(
            json!({"op":"enroll", "pcm":encode_pcm(pcm)}),
            cancel,
            Duration::from_secs(60),
        )
        .and_then(valid_reply)?
        .voiceprint
        .ok_or_else(unavailable)
    }

    pub fn live_start(&mut self, body: Value, cancel: &CancelToken) -> Result<(), EngineError> {
        self.live_reply(body, cancel).map(|_| ())
    }

    pub fn live_push(&mut self, pcm: &[f32], cancel: &CancelToken) -> Result<Reply, EngineError> {
        if pcm.is_empty()
            || pcm.len() > 32_000
            || pcm.iter().any(|x| !x.is_finite() || x.abs() > 1.0)
        {
            return Err(EngineError::Unsupported(
                "invalid Haas live audio block".into(),
            ));
        }
        self.live_reply(json!({"op":"push", "pcm":encode_pcm(pcm)}), cancel)
    }

    pub fn live_finish(&mut self, cancel: &CancelToken) -> Result<String, EngineError> {
        self.live_reply(json!({"op":"finish"}), cancel)?
            .text
            .ok_or_else(unavailable)
    }

    pub fn live_cancel(&mut self) -> Result<(), EngineError> {
        self.request(
            json!({"op":"cancel"}),
            &CancelToken::new(),
            Duration::from_secs(2),
        )
        .and_then(valid_reply)
        .map(|_| ())
    }

    fn live_reply(&mut self, value: Value, cancel: &CancelToken) -> Result<Reply, EngineError> {
        self.request(value, cancel, Duration::from_secs(30))
            .and_then(valid_reply)
    }

    fn stop(&mut self) {
        self.sender.take();
        let _ = self.process.kill();
        let _ = self.process.wait();
        if let Some(thread) = self.worker.take() {
            let _ = thread.join();
        }
    }
}

impl Drop for Bridge {
    fn drop(&mut self) {
        // Only the child spawned by this instance is terminated and reaped.
        self.stop();
    }
}

fn encode_pcm(pcm: &[f32]) -> String {
    const BASE64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let bytes: Vec<u8> = pcm.iter().flat_map(|sample| sample.to_le_bytes()).collect();
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let a = chunk[0];
        let b = chunk.get(1).copied().unwrap_or_default();
        let c = chunk.get(2).copied().unwrap_or_default();
        out.push(BASE64[usize::from(a >> 2)] as char);
        out.push(BASE64[usize::from((a & 3) << 4 | b >> 4)] as char);
        out.push(if chunk.len() > 1 {
            BASE64[usize::from((b & 15) << 2 | c >> 6)] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            BASE64[usize::from(c & 63)] as char
        } else {
            '='
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pcm_encoding_is_little_endian_and_padded() {
        assert_eq!(encode_pcm(&[]), "");
        assert_eq!(encode_pcm(&[0.0]), "AAAAAA==");
        assert_eq!(encode_pcm(&[1.0, -1.0]), "AACAPwAAgL8=");
        assert_eq!(encode_pcm(&[1.0, -1.0, 0.5]), "AACAPwAAgL8AAAA/");
    }
}
