# Haas-ja-v1.5 Core ML runtime spike (not bundled)

[Official release](https://third-intelligence.com/ja/posts/haas-ja-v1-5-release) ·
[Core ML source and options](https://github.com/third-intelligence/Haas-ASR/tree/b4c7a4febb51c91ca8ec9d11e1851ae61022866c/ondevice/coreml) ·
[Core ML model bundles](https://huggingface.co/third-intelligence/Haas-ja-v1.5-CoreML)

Build on Apple Silicon macOS 15+ with Swift 6, Git and Python 3:

```sh
tools/haas-coreml/build.sh /tmp/murmur-haas-coreml
python3 tools/haas-coreml/smoke.py /tmp/murmur-haas-coreml
```

The build fetches an exact revision; the only upstream code patch splits a UInt32
expression into equivalent steps because Swift fails to type-check the original.
There is no model download, installation, recording, cloud inference, TCP port,
or change to Murmur's normal builds, model selection or legacy speech.cpp runtime.

## Local protocol

One UTF-8 JSON request and one JSON response per line, sequentially on private
child-process pipes. PCM is base64 float32 little-endian mono at 16 kHz, within
[-1, 1]; requests are bounded to 5,200,000 bytes. Pass only a signed bundled helper
and a hash-verified model directory in a production integration.

| Operation | Inputs |
|---|---|
| `load` | `model` (absolute Core ML bundle directory), `computeUnits` |
| `transcribe` | `pcm` (≤30 s), optional `mode`, `voiceprint`, `words`, `alpha` |
| `enroll` | `pcm` (≤60 s), returns a voiceprint; stores nothing |
| `start` | `method` (`stream` or `draft`), optional `mode`, `voiceprint`, `words`, `alpha`, and `chunk`/`right` for Stream |
| `push` | `pcm` (≤2 s per message); returns text and current open preview |
| `finish` | flushes a live session |
| `cancel` | discards live state between requests |
| `reset` | drops loaded model/live state |

For immediate inference cancellation or deadlines, kill only the child process
owned by the caller. Do not log PCM, voiceprints or transcript messages. No
message sends audio to a remote service; model resources and compiled Core ML
cache are distinct from user audio and voiceprints. The renderer must explicitly
ask for an enrollment clip and say how to delete its voiceprint before storing it.
Noise robustness is a characteristic of the model, not a toggle; voice focus
is not diarization and should not be default-on for Meetings.

## Remaining app integration

This branch does not make v1.5 selectable in the application. Wire a verified
bundle manifest/atomic installer and child lifecycle in runtime; only then show
settings on the v1.5 model row. Test official weights, both output modes on the
same fixture, exact mode/latency propagation, stream cancellation, voiceprint
deletion, dictionary boost, and regression coverage for the legacy model.

With the verified official int8 bundle installed locally for a developer test
and a **synthetic** 16 kHz mono float32le PCM fixture, exercise both the Swift
protocol and the Rust client directly:

```sh
python3 tools/haas-coreml/model_smoke.py /tmp/murmur-haas-coreml /absolute/model /absolute/synthetic.f32le
cargo run -p murmur-runtime --example haas_probe -- /tmp/murmur-haas-coreml /absolute/model /absolute/synthetic.f32le
```

The Core ML int8 fixture was downloaded and precompiled from model revision
`d94a9ea278fe0b23d2e4fcc3c4d5e11d547ee061` (717 MB of source assets plus compiled
Core ML models). First inference was stopped when the test Mac ran out of spare
disk space; the supplied model smoke is not claimed to pass. A production
installer must verify all bundle files (see the checked-in manifest), not just
an encoder weight, and install atomically into a dedicated app-owned directory.
