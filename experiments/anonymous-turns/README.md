# Anonymous turns: an offline falsification experiment

Murmur's meeting transcript labels the microphone and Mac audio. Those are
capture sources, not people. This lab asks whether a cheap acoustic cue could
justify displaying anonymous speaker numbers instead. **No: keep the current
source labels.** Nothing here is imported by the app, accepts an audio file
argument, requests a permission, downloads models, stores identities or joins
a call. This is not source separation (it does not produce isolated audio).

## Follow-up: review-only switch cues

A second falsification pass adds an [offline Japanese listening/QA screen](REVIEW.md),
with conservative acoustic-change markers rather than speaker numbers. It
reduces false cues but misses more switches: **not fit for automatic diarization**.
No change to the shipping app. See the [per-condition results and QA steps](REVIEW.md).

## Run

From the repository root, use Python 3.8+ with its standard library:

```sh
python3 -B experiments/anonymous-turns/test_lab.py
python3 -B experiments/anonymous-turns/lab.py
# Optional, on a Mac with two available Japanese system voices:
python3 -B experiments/anonymous-turns/lab.py --system-speech
```

The lab prints JSON: reference, source and candidate bitmasks per 40 ms
interval, score components, and local timing/memory measurements. Numeric IDs
are meaningful within one synthetic meeting only. There is no audio, recognized
text, enrolled speaker or computed acoustic feature in the output. The optional
probe synthesizes two fixed neutral phrases to a temporary directory, reads
them into memory and removes the directory on exit; it does not play them.
System voice availability can vary; the deterministic CI checks do not depend
on these voices.

## Comparison and scoring

1. Both baselines receive the same two 16 kHz PCM streams, not their ground
   truth. A common energy gate defines activity. **Source** treats each active
   source as one label solely for this comparison; Murmur itself does not claim
   that a channel is a person.
2. **Probe** averages groups of four samples, estimates periodicity by normalized
   autocorrelation, then puts voiced frames in one of two arbitrary pitch bands
   per source. A new band requires three consecutive confident frames after an
   initial assignment. Silence resets state. Unvoiced activity abstains; a missed
   reference still incurs an error. This fixed 170 Hz rule is not a speaker
   model. It has no cross-meeting memory and cannot distinguish two people
   with similar pitch.
3. For each complete meeting, choose one best one-to-one mapping of anonymous
   output tracks to reference tracks, including dummy IDs. Do not remap per
   turn. Score (missed + false-alarm + confused speaker-time) / reference
   speaker-time. Count overlapping speakers separately, no forgiveness collar.
   The eight generated voiced-signal cases have independent authored reference
   activity. They deliberately stress the rule, not the distribution of a
   population; the combined score is not an estimate of meeting quality.

## Results on one Apple M4

| Synthetic case | Source error | Probe error | Why it matters |
| --- | ---: | ---: | --- |
| Two distant pitches, one channel | 30/60 | 0/60 | Idealized alternating tones favor the rule |
| Two nearby pitches | 30/60 | 30/60 | A person cannot be inferred from a pitch band |
| One speaker, changing intonation | 0/60 | 20/60 | A false new speaker appears |
| Switches every 80 ms | 28/56 | 28/56 | Turn changes are shorter than confirmation |
| Same source with two overlapping voices | 40/80 | 22/80 | 20 overlapping speaker-frames still missed |
| Overlap across known sources | 0/80 | 0/80 | Two capture streams already retain both |
| Periodic non-speech | 15/20 | 15/20 | Both gates falsely label a tone as speech |
| Quiet speaker | 20/40 | 20/40 | Both gates lose low-energy speech |

The combined denominator is 456 reference speaker-frames: source 163/456
(35.7%), probe 135/456 (29.6%). The improved aggregate hides a harmful split
from a **single** speaker, plus unchanged short-turn and similar-pitch failures.

One separate system-voice fixture (Kyoko and a second available Japanese
voice, partially overlapping on the Mac channel) used known isolated stems.
Clean-stem energy-gated activity is a proxy reference, not a human annotation.
Source: 3 missed, 0 extra, 26 confused / 64. Probe: 20 missed, 0 extra,
3 confused / 64. Less confusion came at the cost of discarding more speech.
Results depend on the OS voices; do not combine this with the deterministic
cases or infer results for real meetings.

With the eight fixed cases and the optional fixture on this M4, the
Python estimator (including the common source baseline) processed a pair of
40 ms frames in 0.383 ms median / 0.445 ms p95 over three measured passes
after warm-up. This is wall time for both channels, not app or end-to-end
latency. The first estimate needs a full 40 ms frame; confirmation of a voiced
change without silence needs three frames (120 ms from an aligned onset), and
a short turn can disappear entirely. Traced Python allocations while processing
the two-source case peaked at 15,616 bytes beyond preallocated PCM. Whole
fixture run peak RSS reported by macOS time: 37,699,584 bytes (interpreter,
fixtures and test harness included). No production latency or memory claim.

## Decision and next evidence

Keep the lab out of recording, storage, export, summary, CLI and MCP. Do not
display its IDs to users or translate them into names, demographics, or
persistent profiles. No CAM++ implementation or model was installed or tested.
A separate proposal would need consented diverse speech with turn/overlap
annotations, a stronger local method, per-condition misses/confusions and
an abstain/manual correction UI before any production adoption.
