//! Conservative proof gate: no short fragment of silence qualifies as isolation.
#[derive(Debug, Clone, Copy, Default)]
#[repr(C)]
pub struct OutputDelta {
    pub frames: u64,
    pub first_tone_frames: u64,
    pub second_tone_frames: u64,
}
#[derive(Debug, Clone, Copy)]
#[repr(C)]
pub struct Coverage {
    pub rate: u32,
    pub exit_case: u32,
    pub expected_seconds: f64,
    pub max_gap_seconds: f64,
    pub capture_frames: u64,
    pub total_gap_seconds: f64,
    pub total_overlap_seconds: f64,
    pub target: OutputDelta,
    pub other: OutputDelta,
    pub target_on: u32,
    pub other_on: u32,
}
pub fn qualifies(c: Coverage) -> bool {
    let interval = if c.exit_case == 1 {
        1.5..=2.3
    } else {
        3.4..=4.5
    };
    if !matches!(c.exit_case, 0 | 1)
        || !(8_000..=384_000).contains(&c.rate)
        || !interval.contains(&c.expected_seconds)
        || !(0.0..=0.04).contains(&c.max_gap_seconds)
        // Repeated short gaps or overlaps can hide entire bursts even when their
        // counts cancel out and no individual discontinuity exceeds 40 ms.
        || !(0.0..=c.expected_seconds * 0.05).contains(&c.total_gap_seconds)
        || !(0.0..=c.expected_seconds * 0.05).contains(&c.total_overlap_seconds)
        || (c.capture_frames as f64) < c.expected_seconds * f64::from(c.rate) * 0.95
        || (c.capture_frames as f64) > (c.expected_seconds * 1.05 + 0.05) * f64::from(c.rate)
    {
        return false;
    }
    // AudioQueue emits at 48 kHz regardless of the tap's delivered sample rate.
    let emitted_min = c.expected_seconds * 48_000.0 * 0.90;
    let emitted_max = (c.expected_seconds * 1.10 + 0.15) * 48_000.0;
    let each_tone_min = if c.exit_case == 1 { 6_000 } else { 14_000 };
    let valid_output = |o: OutputDelta, on: u32| {
        (o.frames as f64) >= emitted_min
            && (o.frames as f64) <= emitted_max
            && o.first_tone_frames <= o.frames
            && o.second_tone_frames <= o.frames - o.first_tone_frames
            && match on {
                0 => o.first_tone_frames == 0 && o.second_tone_frames == 0,
                1 => o.first_tone_frames >= each_tone_min && o.second_tone_frames >= each_tone_min,
                _ => false,
            }
    };
    valid_output(c.target, c.target_on) && valid_output(c.other, c.other_on)
}
#[cfg(test)]
mod tests {
    use super::*;
    fn negative() -> Coverage {
        Coverage {
            rate: 48000,
            exit_case: 0,
            expected_seconds: 3.6,
            max_gap_seconds: 0.005,
            capture_frames: 172800,
            total_gap_seconds: 0.005,
            total_overlap_seconds: 0.0,
            target: OutputDelta {
                frames: 172800,
                ..Default::default()
            },
            other: OutputDelta {
                frames: 172800,
                first_tone_frames: 28000,
                second_tone_frames: 28000,
            },
            target_on: 0,
            other_on: 1,
        }
    }
    #[test]
    fn whole_interval_and_emitted_tones_required() {
        assert!(qualifies(negative()));
        assert!(!qualifies(Coverage {
            capture_frames: 24000,
            ..negative()
        }));
        assert!(!qualifies(Coverage {
            capture_frames: 160000,
            ..negative()
        }));
        assert!(!qualifies(Coverage {
            max_gap_seconds: 0.041,
            ..negative()
        }));
        assert!(!qualifies(Coverage {
            max_gap_seconds: f64::NAN,
            ..negative()
        }));
        assert!(!qualifies(Coverage {
            other: OutputDelta {
                frames: 172800,
                ..Default::default()
            },
            ..negative()
        }));
        assert!(!qualifies(Coverage {
            other: OutputDelta {
                frames: 172800,
                first_tone_frames: 28000,
                second_tone_frames: 1
            },
            ..negative()
        }));
        assert!(!qualifies(Coverage {
            other: OutputDelta {
                frames: 25000,
                first_tone_frames: 15000,
                second_tone_frames: 15000
            },
            ..negative()
        }));
    }
    #[test]
    fn individually_small_discontinuities_cannot_cancel_each_other() {
        let c = negative();
        for (gaps, overlaps) in [(0.19, 0.0), (0.0, 0.19), (0.20, 0.20), (0.0, f64::NAN)] {
            assert!(!qualifies(Coverage {
                total_gap_seconds: gaps,
                total_overlap_seconds: overlaps,
                ..c
            }));
        }
        assert!(qualifies(Coverage {
            total_gap_seconds: 0.02,
            total_overlap_seconds: 0.02,
            ..c
        }));
    }
    #[test]
    fn silence_requires_emitter_off_and_exit_is_separate_window() {
        let c = negative();
        assert!(!qualifies(Coverage {
            target: c.other,
            ..c
        }));
        assert!(qualifies(Coverage {
            exit_case: 1,
            expected_seconds: 1.7,
            capture_frames: 81600,
            target: OutputDelta {
                frames: 81600,
                ..Default::default()
            },
            other: OutputDelta {
                frames: 81600,
                first_tone_frames: 9000,
                second_tone_frames: 9000
            },
            ..c
        }));
        assert!(!qualifies(Coverage {
            exit_case: 1,
            expected_seconds: 1.7,
            capture_frames: 16000,
            ..c
        }));
    }
}
