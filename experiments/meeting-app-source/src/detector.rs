//! Streaming fixed-memory detector for *synthetic* fixtures, not an ASR or audio store.
//! Distinct frequency pairs, ordered windows, independent channels (no phase cancellation).
pub const TONES: [f64; 4] = [600.0, 850.0, 1450.0, 1850.0];
const MAX_FRAMES: u64 = 384_000 * 20; // safety bound per 3.5s measurement
const MIN_RMS: f64 = 0.004;
const MIN_RATIO: f64 = 0.13; // permits simultaneous equal-amplitude independent tones

#[derive(Debug, Default, Copy, Clone)]
#[repr(C)]
pub struct Metrics {
    pub frames: u64,
    pub windows: u64,
    pub markers_a: u64,
    pub markers_b: u64,
    pub tone_windows_a: u64,
    pub tone_windows_b: u64,
    pub peak_window_rms: f64,
    pub invalid: u32,
}
#[derive(Debug, Default)]
struct Pattern {
    first: u8,
    gap: u8,
    second: u8,
}
impl Pattern {
    fn visit(&mut self, first: bool, second: bool) -> bool {
        if first && !second {
            self.first = self.first.saturating_add(1);
            self.gap = 0;
            self.second = 0;
        } else if self.first >= 3 {
            self.gap = self.gap.saturating_add(1);
            self.second = if second && !first {
                self.second.saturating_add(1)
            } else {
                0
            };
            if self.second >= 3 {
                *self = Self::default();
                return true;
            }
            if self.gap > 16 {
                *self = Self::default();
            }
        } else {
            *self = Self::default();
        }
        false
    }
}
pub struct Detector {
    channels: usize,
    window: u32,
    count: u32,
    coefficients: [f64; 4],
    filters: [[[f64; 2]; 4]; 2],
    energies: [f64; 2],
    patterns: [Pattern; 2],
    pub metrics: Metrics,
}
impl Detector {
    pub fn new(rate: u32, channels: usize) -> Option<Self> {
        if !(8_000..=384_000).contains(&rate) || !matches!(channels, 1 | 2) {
            return None;
        }
        Some(Self {
            channels,
            window: rate / 50,
            count: 0,
            coefficients: TONES
                .map(|hz| 2.0 * (std::f64::consts::TAU * hz / f64::from(rate)).cos()),
            filters: [[[0.0; 2]; 4]; 2],
            energies: [0.0; 2],
            patterns: Default::default(),
            metrics: Metrics::default(),
        })
    }
    pub fn push(&mut self, samples: &[f32]) {
        if samples.len() % self.channels != 0
            || self.metrics.frames + (samples.len() / self.channels) as u64 > MAX_FRAMES
        {
            self.metrics.invalid = 1;
            return;
        }
        for frame in samples.chunks_exact(self.channels) {
            for (ch, &sample) in frame.iter().enumerate() {
                if !sample.is_finite() || sample.abs() > 4.0 {
                    self.metrics.invalid = 1;
                    return;
                }
                let sample = f64::from(sample);
                self.energies[ch] += sample * sample;
                for (filter, coefficient) in self.filters[ch].iter_mut().zip(self.coefficients) {
                    *filter = [sample + coefficient * filter[0] - filter[1], filter[0]];
                }
            }
            self.count += 1;
            self.metrics.frames += 1;
            if self.count == self.window {
                self.finish();
            }
        }
    }
    pub fn into_metrics(mut self) -> Metrics {
        if self.count != 0 {
            // Evaluate the final partial window on the same 20-ms scale as a
            // full window. Zero input contributes no energy and leaves the
            // Goertzel magnitude invariant, so no fictitious frames are needed.
            self.finish();
        }
        self.metrics
    }
    fn finish(&mut self) {
        let n = f64::from(self.window);
        let mut present = [false; 4];
        let mut above_floor = [false; 4];
        for ch in 0..self.channels {
            let energy = self.energies[ch];
            self.metrics.peak_window_rms = self.metrics.peak_window_rms.max((energy / n).sqrt());
            for (i, hit) in present.iter_mut().enumerate() {
                let [a, b] = self.filters[ch][i];
                let power = (a * a + b * b - self.coefficients[i] * a * b).max(0.0);
                // tone RMS inferred from Goertzel power; reject spurious minute signals.
                let audible_bin = (2.0 * power).sqrt() / n >= MIN_RMS;
                // A strong target masks quieter contamination in an energy-ratio test.
                // Reject a foreign bin above the absolute floor regardless of dominance;
                // retain the stricter ratio + sequence only for positive target proof.
                above_floor[i] |= audible_bin;
                *hit |= audible_bin && power >= MIN_RATIO * energy * n;
            }
        }
        self.metrics.windows += 1;
        self.metrics.tone_windows_a += u64::from(above_floor[0] || above_floor[1]);
        self.metrics.tone_windows_b += u64::from(above_floor[2] || above_floor[3]);
        self.metrics.markers_a += u64::from(self.patterns[0].visit(present[0], present[1]));
        self.metrics.markers_b += u64::from(self.patterns[1].visit(present[2], present[3]));
        self.filters = [[[0.0; 2]; 4]; 2];
        self.energies = [0.0; 2];
        self.count = 0;
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    fn signal(rate: u32, a: bool, b: bool, stereo: bool) -> Metrics {
        let channels = if stereo { 2 } else { 1 };
        let mut d = Detector::new(rate, channels).unwrap();
        let mut block = Vec::new();
        for i in 0..(rate * 3) {
            let phase = (i % rate) * 1000 / rate;
            let tone = if phase < 200 {
                Some(0)
            } else if (300..500).contains(&phase) {
                Some(1)
            } else {
                None
            };
            let val = |idx: usize| {
                0.06 * (std::f64::consts::TAU * TONES[idx] * f64::from(i) / f64::from(rate)).sin()
            };
            let x = tone.map_or(
                0.0,
                |j| if a { val(j) } else { 0.0 } + if b { val(j + 2) } else { 0.0 },
            );
            // Non-zero right channel only verifies no channel cancellation/left-only blind spot.
            if stereo {
                block.push(0.0);
            }
            block.push(x as f32);
            if block.len() == channels * 137 {
                d.push(&block);
                block.clear();
            }
        }
        d.push(&block);
        d.metrics
    }
    #[test]
    fn only_a_only_b_simultaneous_and_silence() {
        for rate in [44100, 48000] {
            for stereo in [false, true] {
                for (a, b) in [(true, false), (false, true), (true, true), (false, false)] {
                    let m = signal(rate, a, b, stereo);
                    assert_eq!(m.invalid, 0);
                    assert_eq!(m.markers_a, if a { 3 } else { 0 });
                    assert_eq!(m.markers_b, if b { 3 } else { 0 });
                    assert_eq!(m.tone_windows_a > 0, a);
                    assert_eq!(m.tone_windows_b > 0, b);
                    if !a && !b {
                        assert_eq!(m.peak_window_rms, 0.0);
                    }
                }
            }
        }
    }
    #[test]
    fn quieter_foreign_tone_is_still_evidence_when_target_dominates() {
        for rate in [44_100, 48_000] {
            for (target, foreign) in [(0, 2), (2, 0)] {
                let mut d = Detector::new(rate, 2).unwrap();
                for i in 0..rate {
                    let phase = std::f64::consts::TAU * f64::from(i) / f64::from(rate);
                    let strong = 0.055 * (TONES[target] * phase).sin();
                    let weak = 0.008 * (TONES[foreign] * phase).sin();
                    // Mix only into one channel; a stereo average would dilute this cue.
                    d.push(&[strong as f32, (strong + weak) as f32]);
                }
                assert_eq!(d.metrics.tone_windows_a, d.metrics.windows);
                assert_eq!(d.metrics.tone_windows_b, d.metrics.windows);
                assert_eq!(d.metrics.invalid, 0);
            }
        }
    }

    #[test]
    fn native_finish_checks_foreign_audio_in_the_last_partial_window() {
        let mut samples = vec![0.0_f32; 172_800];
        samples.extend((0..959).map(|i| {
            (0.055 * (std::f64::consts::TAU * TONES[2] * f64::from(i) / 48_000.0).sin()) as f32
        }));
        let d = crate::detector_new(48_000, 1);
        assert!(!d.is_null());
        // SAFETY: this test owns the detector, and the initialized buffer
        // remains alive during the synchronous call. Finish consumes it once.
        let m = unsafe {
            crate::detector_push(d, samples.as_ptr(), samples.len());
            crate::detector_finish(d)
        };
        assert_eq!(m.frames, samples.len() as u64);
        assert_eq!(m.windows, 181);
        assert_eq!(m.tone_windows_b, 1);
        assert!(m.peak_window_rms > 0.001);
        assert_eq!(m.invalid, 0);
    }

    #[test]
    fn invalid_data_and_layout_flag_failure() {
        assert!(Detector::new(0, 1).is_none());
        assert!(Detector::new(48000, 3).is_none());
        let mut detector = Detector::new(48000, 2).unwrap();
        detector.push(&[0.0]);
        assert_eq!(detector.metrics.invalid, 1);
        let mut detector = Detector::new(48000, 1).unwrap();
        detector.push(&[f32::NAN]);
        assert_eq!(detector.metrics.invalid, 1);
    }
    #[test]
    fn reversed_and_isolated_tones_never_make_a_marker() {
        let rate = 48000;
        for reverse in [true, false] {
            let mut d = Detector::new(rate, 1).unwrap();
            for i in 0..rate {
                let hz = if reverse && i < rate / 5 {
                    TONES[1]
                } else if reverse && i < rate / 3 {
                    0.0
                } else {
                    TONES[0]
                };
                let x = if hz == 0.0 {
                    0.0
                } else {
                    0.055 * (std::f64::consts::TAU * hz * f64::from(i) / f64::from(rate)).sin()
                };
                d.push(&[x as f32]);
            }
            assert_eq!(d.metrics.markers_a, 0);
            assert_eq!(d.metrics.markers_b, 0);
            assert!(d.metrics.tone_windows_a > 0);
        }
    }

    #[test]
    fn low_level_noise_does_not_count_as_a_tone() {
        let mut d = Detector::new(48000, 2).unwrap();
        let mut rng = 1u32;
        for _ in 0..48000 {
            rng = rng.wrapping_mul(1664525).wrapping_add(1013904223);
            let v = (f64::from(rng) / f64::from(u32::MAX) - 0.5) * 0.001;
            d.push(&[v as f32, -v as f32]);
        }
        assert_eq!(d.metrics.tone_windows_a, 0);
        assert_eq!(d.metrics.tone_windows_b, 0);
        assert_eq!(d.metrics.windows, 50);
        assert!(d.metrics.peak_window_rms <= 0.001);
    }
}
