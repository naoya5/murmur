//! Known-signal check for a tap that may open without delivering authorized playback.

use std::fs::OpenOptions;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

const TONES: [f64; 2] = [780.0, 1170.0];
const TONE_MS: u32 = 140;
const SILENCE_MS: u32 = 60;
const WINDOW_MS: u32 = 20;

/// Two narrow, ordered tones distinguish the check from quiet or unrelated playback. Only
/// filter accumulators are kept; no pre-recording audio is stored anywhere.
pub(super) struct Detector {
    coefficients: [f64; 2],
    filters: [[f64; 2]; 2],
    energy: f64,
    count: u32,
    window: u32,
    streak: u32,
    gap: u32,
    first_seen: bool,
    channels: usize,
}

impl Detector {
    pub(super) fn new(rate: u32, channels: usize) -> Self {
        Self {
            coefficients: TONES
                .map(|hz| 2.0 * (std::f64::consts::TAU * hz / f64::from(rate)).cos()),
            filters: [[0.0; 2]; 2],
            energy: 0.0,
            count: 0,
            window: (rate * WINDOW_MS / 1000).max(1),
            streak: 0,
            gap: 0,
            first_seen: false,
            channels: channels.max(1),
        }
    }

    pub(super) fn push(&mut self, samples: &[f32]) -> bool {
        for frame in samples.chunks_exact(self.channels) {
            let sample = f64::from(frame[0]);
            self.energy += sample * sample;
            for (state, coefficient) in self.filters.iter_mut().zip(self.coefficients) {
                *state = [sample + coefficient * state[0] - state[1], state[0]];
            }
            self.count += 1;
            if self.count == self.window && self.finish_window() {
                return true;
            }
        }
        false
    }

    fn finish_window(&mut self) -> bool {
        let present = |index: usize| {
            let [a, b] = self.filters[index];
            let power = a * a + b * b - self.coefficients[index] * a * b;
            power > self.energy * f64::from(self.window) * 0.27
                && self.energy > f64::from(self.window) * 1e-8
        };
        let first = present(0);
        let second = present(1);
        self.energy = 0.0;
        self.filters = [[0.0; 2]; 2];
        self.count = 0;
        if self.first_seen {
            if first {
                self.gap = 0;
            } else {
                self.gap += 1;
            }
            self.streak = if second { self.streak + 1 } else { 0 };
            if self.streak >= 3 {
                return true;
            }
            if self.gap > 15 {
                self.first_seen = false;
                self.streak = 0;
            }
        } else {
            self.streak = if first { self.streak + 1 } else { 0 };
            if self.streak >= 3 {
                self.first_seen = true;
                self.gap = 0;
                self.streak = 0;
            }
        }
        false
    }
}

const PLAY_RATE: u32 = 48_000;
fn signal() -> impl Iterator<Item = i16> {
    let frames = PLAY_RATE * TONE_MS / 1000;
    let gap = PLAY_RATE * SILENCE_MS / 1000;
    TONES.into_iter().flat_map(move |hz| {
        (0..frames)
            .map(move |i| {
                let edge = i.min(frames - 1 - i);
                let gain = (f64::from(edge) / 480.0).min(1.0);
                let phase = std::f64::consts::TAU * hz * f64::from(i) / f64::from(PLAY_RATE);
                (phase.sin() * gain * 3900.0) as i16
            })
            .chain(std::iter::repeat_n(0, gap as usize))
    })
}

/// Plays the synthetic sound via the normal output route. `afplay` exits after playback; its
/// timeout/cancellation kills the child. A user who took longer to grant access can retry.
pub(super) fn verify(path: &Path, seen: &AtomicBool, cancelled: impl Fn() -> bool) -> bool {
    if cancelled() {
        return false;
    }
    let Ok(file) = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
    else {
        return false;
    };
    let result = (|| {
        let mut writer = hound::WavWriter::new(
            file,
            hound::WavSpec {
                channels: 1,
                sample_rate: PLAY_RATE,
                bits_per_sample: 16,
                sample_format: hound::SampleFormat::Int,
            },
        )
        .ok()?;
        for sample in signal() {
            writer.write_sample(sample).ok()?;
        }
        writer.finalize().ok()?;
        if cancelled() {
            return None;
        }
        let mut player = Command::new("/usr/bin/afplay")
            .arg(path)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .ok()?;
        let until = Instant::now() + Duration::from_secs(4);
        let mut exited_at = None;
        while !cancelled() && Instant::now() < until {
            if exited_at.is_none() {
                match player.try_wait() {
                    Ok(Some(status)) if status.success() => exited_at = Some(Instant::now()),
                    Ok(Some(_)) | Err(_) => break,
                    Ok(None) => {}
                }
            }
            // Let the last buffered output (and the trailing guard silence) clear the tap.
            if exited_at.is_some_and(|t| t.elapsed() >= Duration::from_millis(150)) {
                return seen.load(Ordering::Acquire).then_some(());
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        if exited_at.is_none() {
            let _ = player.kill();
            let deadline = Instant::now() + Duration::from_millis(200);
            while matches!(player.try_wait(), Ok(None)) && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(10));
            }
        }
        None
    })();
    let _ = std::fs::remove_file(path);
    result.is_some()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_ordered_probe_unlocks_capture() {
        let samples: Vec<_> = signal().map(|sample| f32::from(sample) / 32768.0).collect();
        let mut detector = Detector::new(PLAY_RATE, 1);
        assert!(!detector.push(&vec![0.0; samples.len()]));
        assert!(!detector.push(&samples[..samples.len() / 2]));
        assert!(detector.push(&samples[samples.len() / 2..]));
        let mut detector = Detector::new(PLAY_RATE, 1);
        let half = samples.len() / 2;
        assert!(!detector.push(&samples[half..]));
        assert!(!detector.push(&samples[..half]));
    }

    #[test]
    fn a_44100_hz_stereo_route_uses_its_delivered_rate() {
        let stereo: Vec<_> = TONES
            .into_iter()
            .flat_map(|hz| {
                (0..6_174).flat_map(move |i| {
                    let sample =
                        (std::f64::consts::TAU * hz * f64::from(i) / 44_100.0).sin() as f32;
                    [sample, sample]
                })
            })
            .collect();
        let mut detector = Detector::new(44_100, 2);
        assert!(stereo.chunks(256).any(|chunk| detector.push(chunk)));
        assert!(!Detector::new(48_000, 2).push(&stereo));
    }
}
