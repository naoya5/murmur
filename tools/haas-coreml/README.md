# Haas-ja-v1.5 Core ML runtime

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

## Opt-in bundle packaging

After building the normal Murmur app and sidecar, stage the reviewed helper and
its upstream license together, then opt in to embedding it:

```sh
bash tools/haas-coreml/build.sh target/sidecar/murmur-haas-coreml
bash scripts/bundle-macos.sh --skip-build --with-haas-coreml
```

Packaging signs the helper without the main app's entitlements and seals the
outer bundle afterwards. Local builds that omit the flag still omit the helper.
The tag-triggered release workflow stages the pinned helper and license, opts in
to bundling, and runs `bash scripts/check-haas-package.sh` on both the DMG and
updater tarball before making a draft. To run the same check locally, pass
`--dmg --updater-tarball --with-haas-coreml` to the bundler. Embedding the helper does not install any weights. A genuinely fresh compatible
installation selects v1.5; existing saved choices are not changed.

## Remaining app integration

The Models screen offers v1.5 for Japanese dictation only with the verified signed
helper, after verification of the exact int8 directory under
`models/haas-coreml` (the private root must be mode 0700) and an installed
Silero VAD. Click Download in Models on an opt-in build to request the pinned
717 MB model from Hugging Face. The app checks for 5 GiB free before any request,
stops a staged download if free storage falls below 3 GiB, bounds each response
and verifies per-file SHA-256. Cancel discards only private staging. A verified install enables selection, but never changes an existing explicit model
selection automatically. Fresh supported installations select v1.5 before the first-run
guide; the guide explicitly offers the v1.5 weights and VAD and a legacy alternative.
On older platforms or builds without the helper, the fresh default remains the legacy
model. No model download is automatic.
The shared inference worker rechecks the helper and pinned artifact and does
not fall back to speech.cpp on a load failure. Meetings, translation and
annotations continue to use the separate older Japanese model choice.
Offline output style appears only after the exact backend loads. An optional
Japanese-dictionary strength (automatic or 0.25–5.00) appears when the loaded
helper reports vocabulary capability and the app has Japanese dictionary
entries. It changes bias, not a forced substitution. Native Stream and Draft are also exposed only after the loaded helper reports
support. They process during recording but deliver text only on Stop; they do
not show a preview. The processing options use Core ML's allowed compute
units; they do not prove which accelerator ran a given operation.

With the verified official int8 bundle installed locally for a developer test
and a **synthetic** 16 kHz mono float32le PCM fixture, exercise both the Swift
protocol and the Rust client directly. The Rust probe checks source asset sizes
and SHA-256 before starting the developer helper. This preflight is not an
installer; run it only against a stable, developer-owned fixture directory.

```sh
python3 tools/haas-coreml/model_smoke.py /tmp/murmur-haas-coreml /absolute/model /absolute/synthetic.f32le
cargo run -p murmur-runtime --example haas_probe -- /tmp/murmur-haas-coreml /absolute/model /absolute/synthetic.f32le
```

### Apple Silicon smoke result

On the development Mac, the CPU+GPU helper loaded the official int8 files
at revision `d94a9ea278fe0b23d2e4fcc3c4d5e11d547ee061`. All 12 files
(717 MB) matched the pinned sizes and digests before loading. One locally
synthesized Japanese sentence produced:

- Verbatim: えっと、明日の会議は、あの、午前10時からです。資料を確認してください。
- Intended: 明日の会議は午前10時からです。資料を確認してください。
- Stream, intended (chunk 2/right 8): 明日の会議は、あの午前10時からです。資料を確認してください。
- Draft, first second only: えっと、明日の

Local enrollment returned a 192-value voiceprint, which was not persisted.
The single cold helper sequence (load, both offline passes, enrollment,
Stream, Draft and reset) took 43.43 seconds, with a minimum of 4.14 GiB
free. This is aggregate smoke timing, not per-mode latency, an accuracy
benchmark, or evidence that streaming and offline intended outputs match.
No voices were recorded. The source weights and synthetic audio were deleted
from the private scratch directory after the test. Voice conditioning,
dictionary boost, cancellation with loaded weights, native UI wiring and
comparative latency remain unverified.

In an additional CPU+GPU check, the official helper accepted a Japanese
dictionary candidate with an explicit strength of 5.0. Both the baseline and
boosted result matched on this one sentence; the run does not establish an
accuracy benefit. The sequence took 13.11 seconds, and the remaining device
modes were skipped when scratch free space dropped below the 5 GiB start gate.

### Production worker acceptance

The Mac additionally ran `Inference::transcribe` through the actual runtime
adapter, packaged in a signed scratch app with the Swift helper. With the
same hash-verified official artifacts and synthesized sentence, the exact
v1.5 model ID was both loaded and returned and Intended preserved the
meeting time but removed both fillers. The first request in the test
process took 18.01 seconds total (15,126 ms inside the ASR body), with
4.60 GiB as the minimum free space. The OS Core ML cache may have been warm.
The test deliberately used the documented VAD-unavailable whole-audio
fallback and used no microphone, real app profile, or Rune window.

To build the test driver, run
`cargo build -p murmur-runtime --example haas_runtime_smoke`. In a private
scratch fixture app with an Info.plist, place that driver at
`Contents/MacOS/murmur-app` and the reviewed helper at
`Contents/MacOS/murmur-haas-coreml`; sign the helper and then sign the
outer app. Pass the driver the absolute pinned asset directory under a
mode-0700 owned parent, then the synthesized Japanese fixture in 16 kHz
mono float32le. The example checks the specific sentence documented above
and is not an interactive transcription tool. Add the optional final argument
`live` to run direct Stream and Draft worker acceptance, feeding the same
bounded PCM tap as dictation and refusing any offline fallback. It also tests
cancellation without returning transcript content.

#### Native live acceptance

In the signed Apple Silicon fixture, the official model returned native final
text through both Stream and Draft without falling back to offline. The exact
PCM was fed through the production tap; the expected meeting time appeared in
both final outputs. The third capture was cancelled with no final text.
Stream took 19.36 s including cold setup and all incremental work (67 ms final
stage); Draft reused the helper and took 24.22 s of staged work (90 ms final
stage). These are one synthetic sequence and not real-time latency or
comparative speed claims. Disk free remained above 3.98 GiB; all scratch
weights and generated audio were cleaned. No microphone or live Rune window
was used for this acceptance.

### Core ML device preferences

The exact official int8 bundle, checked against all 12 pinned sizes and SHA-256
digests, produced the expected Intended text with CPU + GPU, CPU only,
CPU + Neural Engine, and Automatic on the Apple Silicon development Mac.
The separately supervised CPU-only, CPU + Neural Engine, and Automatic
sequences (load, one short synthetic utterance, reset) took 9.93 s, 22.34 s,
and 24.04 s respectively. These are isolated smoke observations, not a speed
ranking: OS cache state was not controlled. No user audio or profile was
used. The UI offers these preferences only after the exact helper loads.

### Local speaker focus

When the exact loaded helper reports a speaker network, the Models screen
can choose an existing WAV for enrollment. The chooser does not read the
clip. A separate confirmation asks for one consenting speaker before the
user-approved file is read: 2–20 seconds, 16 kHz mono PCM16 WAV. Enrollment
does not open the microphone or copy the source audio. The only saved
enrollment data is a validated 192-value voiceprint (0700 directory, 0600
file, atomic no-replace publication). Creation never enables focus. Cancel
or deletion invalidates an in-flight enrollment generation; deletion
also revokes active use and removes the profile plus private staging
residue, not the source. Copies made by an external backup are not erased.

The opt-in profile conditions offline processing after Stop for normal
Japanese v1.5 dictation only, never Meetings, translation, annotation, or
legacy recognition. Focused helpers are not reused after the request.
This is one-person bias, not speaker separation. No enrollment audio,
profile values or source path are logged or exported.

In an official model smoke on Apple Silicon with two overlapping synthetic
Japanese voices, unconditioned recognition returned the dinner sentence
from one voice; conditioning on the other voice returned that speaker's
meeting-time sentence on the identical mixed PCM. This is a one-fixture
demonstration, not a general source-separation or accuracy benchmark. The
real-model smoke kept the enrollment vector in memory only and used no
microphone or personal voice.

### Production handoff

1. **Discover and install:** optional signed helper packaging is in place.
   `haas_model::bundled_helper` resolves the exact executable in the sealed
   app bundle, not a terminal or PATH fallback. `verified_installed_model`
   rechecks the pinned assets in the private model root before use.
   `murmur-runtime::adapters::haas_model::install_verified` can now publish a
   local source into an existing app-owned 0700 directory. It checks free
   space, verifies all staged sizes and SHA-256 hashes, and atomically
   publishes without replacing an in-use directory. It is not hooked up to
   the model picker or download flow. Keep only app-owned compiled Core ML caches; the
   upstream shared cache scavenger is not appropriate inside a production
   Murmur helper.
2. **Select and route:** define a separate Japanese-only
   `haas-ja-v1.5-coreml` ID. Keep v1.0 the default and selectable. The engine
   factory should distinguish Core ML from speech.cpp, with immutable
   capability flags read on successful load. In `App::model_specs` preserve
   exact selected identity; an explicit v1.5 selection that cannot load must
   report that fact, not silently fall back to v1.0. The controller snapshots the
   offline output style and live method at capture start. The inference worker
   uses a separate native path for exact v1.5 while the previous Japanese model
   keeps the existing VAD stream. Final output requires the same PCM as the
   sealed capture; incomplete or failed native streams retry using exact v1.5
   offline, unless cancelled. Partial results are not saved or output.
3. **Wire real controls:** use the separately staged settings schema, expose
   output style/compute/dictionary boost only for the selected, verified
   engine; route `Stream` and `Draft` through the foreground recorder's
   start/chunk/finish/cancel flow, not a finished-file approximation. Treat
   focus enroll and deletion as explicit operations scoped to a consented
   one-speaker clip. A voiceprint is sensitive: it needs private atomic local
   persistence, no transcript/export/log/telemetry, and a verifiable Delete.
   Do not enable voice focus for Meetings by default, and do not present it as
   speaker separation.
4. **Test before enabling:** a fresh install then same synthetic Japanese
   fixture in legacy and both v1.5 output styles, native streaming ticks,
   interrupted capture, local enrollment/forget, restart/retention, unsupported
   platform and missing/corrupt model behavior, and cold vs warm resource
   measurements on the actual Mac. The public card describes noise robustness,
   not a noise-suppression control, so no toggle belongs in the UI.
