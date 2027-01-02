# Murmur architecture

This is the map of the code: where each part lives, how the parts talk, and the decisions behind
them. The rules for changes (guardrails G1 to G13) are in [`AGENTS.md`](../AGENTS.md); the user-facing
overview is in [`README.md`](../README.md).

## One path through the code

Read in this order. Each step names where to go next.

1. `crates/murmur-app/src/main.rs` -> `lib.rs`: assembly only. The single-instance lock, logging,
   settings, the history store, the inference thread, the Rune app, the controller task, the
   windows, the hotkeys, the tray.
2. `crates/murmur-runtime/src/adapters/hotkeys.rs`: the global hotkey and Esc. Turns key events
   into `session::Event`s for the controller.
3. `crates/murmur-runtime/src/controller.rs`: owns the session `Machine`. Feeds events in, executes
   the effects that come out, tells the shell the pill state after every step.
4. `crates/murmur-core/src/session.rs`: the state machine (pure). The transition table is the spec.
5. The adapters the effects call:
   - `adapters/audio.rs`: microphone -> 16 kHz mono PCM, level meter, spool file.
   - `inference.rs`: the single inference thread. VAD -> `core/pipeline.rs` plan -> engine per chunk.
   - `adapters/engine.rs`: speech.cpp behind the `SpeechEngine` / `VoiceDetector` ports.
   - `core/text.rs`: formatting rules on the raw text.
   - `adapters/output.rs`: clipboard and Cmd+V, with secure-input and accessibility checks.
   - `adapters/store.rs`: SQLite history and per-day totals, after delivery.
6. `crates/murmur-runtime/src/host.rs`: the one port between the runtime and the shell. Windows,
   the tray, the login item and the main-thread hop go through it.
7. `crates/murmur-app/src/host.rs`: `RuneHost`, the implementation of that port.
8. `crates/murmur-app/src/{main_window,pill,overlay,tray,hotkey,autostart}.rs`: the shell's parts,
   built from `ui/` (shared widgets) and `views/` (the six screens). `main_window.rs` holds the
   snapshot the views read; there is no serialization between the shell and the runtime.

## Layers and dependency direction

| Layer | Where | May depend on | Must not |
|---|---|---|---|
| Core | `crates/murmur-core` | std, serde, unicode-segmentation | Tauri, Rune, files, network, OS APIs, SDKs |
| Speech FFI | `crates/speech-sys` | speech.cpp (git submodule, pinned commit) | anything else |
| LLM sidecar | `crates/murmur-llm` (its own executable, copied into the bundle beside the shell; its precompiled `default.metallib` and `ggml-tensor.metallib` are bundle resources) | llama.cpp | the app's code; it only speaks JSON Lines |
| Adapters | `crates/murmur-runtime/src/adapters`, `crates/murmur-runtime/src/platform` | core, one SDK each | other adapters' internals |
| Runtime | `crates/murmur-runtime/src/{app,controller,inference,history,settings_apply,annotations,bundles,refine_session}.rs` | core, adapters, `host::RuntimeHost` | `tauri`, `wry`, `tao`, `rune`, any UI toolkit |
| Shell | `crates/murmur-app/src/{lib,host,main_window,pill,overlay,tray,hotkey,autostart,single_instance,updater}.rs` | the runtime, Rune | business rules |
| UI | `crates/murmur-app/src/{ui,views}` | the shell's snapshot and `theme.rs` / `i18n.rs` | the runtime directly, business rules |

## Threads

| Thread | Owns | Rule |
|---|---|---|
| Main (AppKit, under Rune) | windows, NSPanel, tray | AppKit calls only here, through `RuntimeHost::run` (`crate::host::RuneMainThread` hops from any thread) |
| Controller (tokio task) | the session `Machine`, per-session context | events arrive on one mpsc channel; timers are tokio sleeps that send `TimerFired` |
| Audio owner (OS thread per recording) | the cpal stream (not `Send`) | the cpal callback only writes to a lock-free ring buffer |
| Audio converter (OS thread per recording) | resampler, spool writer, level meter | 30 fps level events; appends 16 kHz PCM |
| Inference (one OS thread) | engine, loaded model, VAD | jobs arrive on a channel; one request at a time |
| Blocking pool | SQLite, file cleanup, paste; refine warm-ups and calls | runs after delivery; a refine call runs before it (experimental) |
| Sidecar reader (OS thread per sidecar process) | the process's stdout | turns each output line into a channel message; ends with the process |
| Rune render (its own loop) | the three windows' element trees | reads the shell's snapshot; never blocks on the runtime |

## Dictation flow and latency budget

```
hotkey -> controller: Machine::step(HotkeyDown)
  -> StartCapture (mic permission check, open device <= 3 s) ; pill shows (pre-created, just ordered front)
  ... speech ...
hotkey -> StopCapture -> Transcribe
  -> inference thread: VAD regions -> plan -> engine (model is resident) -> raw text
  -> core::text::format (< 2 ms)
  -> Deliver: clipboard + Cmd+V (accessibility + secure input checked first)
  -> Delivered -> SaveSuccess: history row + day totals + spool delete   (after the paste, G9)
```

Each session records `latency_ms` (stop -> clipboard) and `asr_ms` (engine time) in the history.

## Data on disk

`~/Library/Application Support/io.github.naoya5.murmur/`: `murmur.db` (SQLite, WAL), `settings.json`,
`models/`, `spool/` (raw 16 kHz mono s16le, headerless, survives crashes). Logs: `~/Library/Logs/io.github.naoya5.murmur/`
(no transcript text).

Annotations (experimental) add an `annotations` table in `murmur.db` (counts and times, no words) and the folder
`annotations/<YYYYMMDD-HHMMSS-xxxx>/` with `frames/<n>.png` (one per drawn screen, absent when nothing was
drawn), `summary.md` (the pasted text) and `annotation.json` (version 2: pictures, ink groups, spoken segments,
the spans in which speech was heard, the target app's bundle id). The folder is private (0700, files 0600). It is created by the first bundle, never at
start-up.
Retention is a number of days (1 to 90, default 7) plus a 1 GiB cap on the whole folder; the cleanup runs on
blocking threads after a paste and when the setting changes.

Cleanup and translation (experimental) use five columns in `transcripts`: `refine_kind`, `refine_status`,
`pre_refine_text` (the Japanese before the model step), `refine_model_id` (every model that ran, joined with
`+`) and `refine_ms`. `text` stays what went out. The day totals count `pre_refine_text`, what was spoken. The
two models are ordinary catalog entries in `models/`.

Meetings (experimental) add the `meetings`, `meeting_turns` and `meeting_notes` tables in `murmur.db` and the folder
`meetings/<uuid>/` with `manifest.json`, `microphone.pcm` and `mac_audio.pcm` (16 kHz mono s16le,
headerless). A manifest holds the schema version, the times, the language and model the meeting took,
the per-track frame counts, trim, first and last host timestamps, measured drift and the frame gaps
the transport recorded. Only a meeting ID names a folder, and the folder is removed when its record
commits, is deleted or its audio expires.

### Private recording tags

From a saved meeting, open **Recording tags**, enter a project name, and choose **Add**.
Use **Filter by tag** in Past recordings to select an existing label, or **Clear filter**
to return to recent recordings. Removing a tag only removes it from this recording.
Each ready or partial capture can have eight single-line tags of up to 32 characters.
Tag comparisons fold ASCII case; other characters match literally. Tags belong to the
parent capture and expire or are deleted with it. They are not bookmarks, transcript
search terms, agent-access fields, notes, exported text, or labels on imported files.
The recording suggestion/tray shield hides the picker and drops open tag forms.

### Meeting app suggestions (experimental, separate opt-in)

Under **Settings → Recording**, enable Meetings, then **Suggest recording in meeting apps**.
When both are on and the app is idle, the shell checks the frontmost app once a second through
NSWorkspace. After three seconds of sampled focus on native Zoom, Teams or FaceTime, a
non-activating card offers **Not now** or **Open Meetings**. Opening goes to the same notice as
the tray, not to Start. Saved recordings and transcripts stay hidden on that screen until the
user chooses to show them or navigates away. The card hides on focus loss or after 12 seconds. After any offer the
next one requires fresh focus after a 30-minute quiet period. These timers live only in memory
and reset when disabled or relaunched.

This is an app shortcut, not call detection: editing a Teams chat can trigger it. Browsers,
Google Meet tabs, Slack and unknown clients require opening Meetings manually. No audio,
window titles, accessibility elements or calendar data are consulted. No app history is stored
or logged. The allowlist and timing rules live in `murmur-core/src/meeting_prompt.rs`; disabling
either switch drops the sampler and the panel. Disabling Meetings resets the suggestion switch.

## Cleanup (experimental)

`refine_enabled` opts Japanese dictation into the existing model step; English and annotation
sessions keep their ordinary path. Main and alternate-language hotkeys choose from the resolved
spoken language. The core `RefinePlan` snapshots `refine_lists` at the press and carries it through
recording, transcription, warm-up and generation. Translation uses its own fixed lists-on pre-clean.
Failed, timed-out and over-limit cleanup deliver the rule text and emit a short `CleanupSkipped`
notice; the short-text skip stays silent. History keeps the original text and the true status.
Dictation and translation's pre-clean share Qwen3.5-2B Q4_K_M (1.28 GB on disk, about 1400 MiB
resident). Cleanup skips texts over 150 characters: warm generation measured about 12 ms per input
character, and a 196-character input already exceeded 2 seconds at p95. The generation deadline
remains 2.5 seconds plus 10 ms per character (4 seconds at the gate), with separately bounded
loading/warming; the gate is a latency policy, not a longer timeout. Near-limit translation can
still approach 2 seconds before ASR/paste, so native end-to-end latency needs separate verification.

Settings changes start no sidecars. After a successful settings save, disabling a feature tells the
controller to fall back, then performs bounded teardown on the settings command's blocking thread.
The adapter has a separate lifecycle per model: disabling translation can stop only translation,
and cleanup stops only when neither feature needs it. The settings update lock prevents an off/on
race with that teardown. The cleanup block under Recording > Experimental uses the same settings
rows as translation, with model readiness, a Models link and the lists switch. The model section
appears when either feature is on. The pill localizes CleanupSkipped and retains the delivery
outcome. History and the tray offer a cleanup original only when it differs from the delivered text,
regardless of cleanup status; translation originals remain available only for successful translations.

## Translation (experimental)

Off by default (`translate_enabled`). While it is off nothing of it runs: no hotkey, no process, no model. A
second hotkey (default Option+Shift+E, same record modes as the main one) records Japanese, and English is
pasted. After the text rules, a text with a filler or self-correction marker (up to 150 characters) is first
cleaned by Qwen3.5-2B, then LFM2-350M-ENJP-MT translates it. A failed cleanup is silent: the rule text is
translated instead. A failed translation pastes nothing: the Japanese goes to the clipboard and the pill says so.
The history keeps the Japanese.

History > Reformat is a separate, explicitly opened, in-memory comparison, off by default.
Settings > Privacy opts in without starting any work. The source is the
first nonblank recognizer output, pre-refine text, or delivered result, in that order. Only
the existing deterministic text rules run (no ASR, model, dictionary mutation, paste or DB
write). A delivered-only translation uses its output language. A named mode is resolved by
stable ID; the selection does not set the live input mode. Copy rechecks the stored source,
retention, selected style and Secure Input, then writes the complete preview on explicit action.

New parts:

| Where | Role |
|---|---|
| `crates/murmur-core/src/refine.rs` | Pure rules: marker gating, prompts and example turns, output cap, post-processing, validation (stage 0 calibration in its tests), time budgets, sidecar timings, the restart budget, and `Run`, which says which model call comes next. |
| `crates/murmur-core/src/{session,catalog,settings,ports}.rs` | The `Refining` state and its rows, the two LLM catalog rows, `Refine*` / `Translate*` settings, the `TextRefiner` port. |
| `crates/murmur-runtime/src/refine_session.rs` | Makes the calls that `Run` asks for (on a blocking thread) and warms the models at recording start. |
| `crates/murmur-runtime/src/adapters/refiner.rs` | The `TextRefiner`: one sidecar process per model, JSON Lines (protocol SOT: `crates/murmur-llm/src/main.rs`) through a writer and a reader thread, every wait bounded, cancel then kill, children reaped (also when dropped), three restarts per ten minutes after crashes, stopped after five idle minutes. Per-model lifecycle tokens end retired model calls before their processes stop. |
| `crates/murmur-app/src/views/{settings,models,history}.rs`, `crate::pill`, `crate::tray` | The translation block under Experimental (hotkey, model state, start failures from the refiner status), the "Cleanup and translation" models section (size, memory, license), the pill's `JA -> EN` mark and "Translating", the history's badges and the Japanese to open and copy, and a menu bar item that copies a translation's Japanese. |

Flow at a glance:

```
translation hotkey -> StartCapture (language fixed to ja) + WarmRefiner: start, load and warm both models
  ... speech ...
hotkey -> StopCapture -> Transcribe -> text rules
  -> Refining (timer: the steps' budgets + slack; a cold model load extends it once)
     marker? -> cleanup (rejected or failed: the rule text) -> translation -> validation
  -> Deliver: English pasted; on failure the Japanese copied, not pasted
  -> Delivered -> SaveSuccess: row with the refine columns                    (after the paste, G9)
```

Esc during refining behaves like dictation (3 s undo). Switching the feature off drops a recording in progress;
once the recording has ended, the Japanese is copied as a failed translation.

## Annotations (experimental)

Off by default (`annotations_enabled`). While it is off nothing of it runs: no hotkey, no overlay window, no
Screen Recording check, no folder. One hotkey (default Option+Shift+S) records the voice and the screen together.
Holding Shift and dragging draws on the screen. At the stop, every screen that was drawn on becomes one picture
with the lines on it, and the words are pasted with a mark such as `[画像 1 ①]` at the place where that line
was drawn (estimated from the spoken time inside the segment, then moved to a sentence or word boundary; the
engine gives no per-word times with a dictionary). Nothing drawn: the words alone, as a dictation. The bundle goes to the app that was in front when
the hotkey was pressed, not to whatever is in front at the stop.

**Optional review** (Settings → Recording, defaults off) replaces that last delivery with an ephemeral, copy-only window. Grouping is by the actual sample immediately preceding each stroke, in chronological order, not a grid similarity estimate. Up to six sampled scenes are supported. If an exact sample is missing or a group exceeds the limit, save words only (the review record has no image references), rather than exporting a substitute frame. A copied image uses the exact saved full-resolution PNG; only the in-window thumbnail is reduced to 800 px. Review never activates a paste destination. Clipboard writes require a fresh explicit selection while settings, capture epoch, screen permission and privacy state are still current. Closing the window clears the preview, not the existing locally retained recording.

New parts:

| Where | Role |
|---|---|
| `crates/murmur-core/src/annotations.rs` | Pure rules: strokes into groups (1.5 s apart, same screen), one picture per group (the screen right before the first stroke; a group on an unchanged screen joins the previous picture; at most 6), marks numbered in order, the pasted text (ja/en, with absolute picture paths for a terminal), terminal bundle ids, all tuning constants. |
| `crates/murmur-core/src/{session,pipeline,settings}.rs` | The annotation rows of the state machine (`Composing`, words-only delivery, the longer bundle delivery timer), speech segments grouped by picture (never cut inside a speech region; everything before the first picture belongs to it, so no word is lost), the three `Annotations*` settings. |
| `crates/murmur-runtime/src/annotation_session.rs` | Per-session work beside the controller: screen samples and strokes in recording time, which pictures to keep (the newest one when Shift goes down, the one before each group), the plan at stop, the compose step, the bundle folder. |
| `crates/murmur-runtime/src/bundles.rs` | Folder and file modes, recording clock, `summary.md` / `annotation.json`, retention and the size cap. |
| `crates/murmur-runtime/src/adapters/screen.rs` | ScreenCaptureKit (the only file that uses it): 2 fps, long edge 1568 px, Murmur's windows excluded; the last four pictures stay in memory for `keep_frame`. |
| `crates/murmur-runtime/src/adapters/pointer.rs` | The Shift key (CoreGraphics, 30 Hz) and the cursor position at the start (which display). No clicks, no tracking, no app names. |
| `crates/murmur-runtime/src/adapters/frontmost.rs` | The app in front at the hotkey (pid, bundle id, its focused element through accessibility), brought back before the paste; checked again right before every Cmd+V. |
| `crates/murmur-runtime/src/adapters/draw.rs`, `adapters/image.rs` | Draws each picture at its captured size with its ink groups and number badges (CoreGraphics, CoreText, ImageIO). |
| `crates/murmur-runtime/src/adapters/output.rs` | `deliver_bundle`: each picture (PNG on the pasteboard, Cmd+V, 160 ms), then the text; a terminal gets the text alone. |
| `crates/murmur-app/src/overlay.rs` | The drawing layer's window: a transparent, non-activating panel over the recorded display, all Spaces, click-through until Shift is held, never captured. The strokes, the 0.65 s hold and the 0.85 s fade are the same layer's `Rune` view, and every point goes back as 0..1. |
| `crates/murmur-app/src/host.rs` | Creates and destroys that panel with the feature and while a recording runs (`RuntimeHost::overlay_*`). |

Flow at a glance:

```
annotations hotkey -> remember the app in front -> Screen Recording check
  -> StartCapture (mic) + StartScreen + overlay shown
  ... speech, Shift+drag strokes ; the pictures before each stroke group kept in the bundle folder ...
hotkey -> StopCapture + StopScreen + overlay hidden -> PlanKeyframes (core: pictures, marks)
  -> speech regions grouped by picture -> one transcription per group (inference thread)
  -> Composing (<= 5 s): draw the pictures, write summary.md and annotation.json
  -> Deliver: bring the app back, pictures one by one, then the text (a terminal: the text with paths)
  -> Delivered -> SaveAnnotation: row + cleanup                                  (after the paste, G9)
```

Esc during recording or processing behaves like dictation (3 s undo, nothing is saved on cancel). If the screen
capture fails nothing can be drawn, so the words go out alone. If a picture was drawn on but could not be made,
the words go out alone with a notice. If the remembered app cannot be brought back to the front, nothing is
pasted anywhere: the text goes to the clipboard and the pill says why.

## Meetings (experimental)

Off by default (`meetings_enabled`). While it is off nothing of it runs: no sidebar row, no tray
item, no startup scan, no `meetings/` folder, no permission or model request, no capture. It is opt-in
under Settings > Recording > Experimental, and the screen still needs an explicit Start and confirmation of the two-source consent notice. macOS 15+ and Apple silicon only (the bundle minimum stays 14.0); on an older system the
screen says so and no unavailable symbol is resolved. One meeting at a time, started and stopped by
hand: there is no meeting hotkey and nothing guesses that a call began.

Two sources on one clock: the configured microphone (`adapters/audio.rs`) and this Mac's playback,
captured through a public Core Audio process tap, private aggregate device and IOProc
(`adapters/system_audio.rs`, the only file that uses Core Audio directly and the only one that is
not CPAL). CPAL 0.18.2's loopback builds a device-specific tap for the output device, with no format
or lifetime control, so it does not meet the declared scope. Both sources write through the same
bounded transport (`adapters/track.rs`): the real-time callback only pushes into a lock-free ring,
one converter thread downsamples to 16 kHz mono s16le, flushes as it goes, computes levels at 10 Hz
and records a gap where the ring overflowed. The session's origin is the later of the two first
timestamps (`mach_absolute_time`), and each track's leading frames before it are trimmed, so frame 0
is the same instant in both files.

**Create notes** is a separate, explicit action on a saved transcript. It uses the bundled
cleanup sidecar and the installed cleanup model; the cleanup setting need not be on. No
download, agent, calendar or external action runs on this path. The core's `meeting_notes.rs`
selects explicit cues in Japanese or English, then asks the model to classify bounded,
numbered sentences. A label is accepted only if it agrees with the source cue. The transcript
is untrusted: no generated free text is used, no speaker identity is inferred and timestamps
always refer to the start of the original turn. Long sentences over the encoded input budget
are skipped, not truncated. These are reviewable extracts, not a comprehensive summary;
implicit decisions and questions resolved later still need human review.

The coordinator's `meetings/notes.rs` cancels classification on selection changes, disabling,
shutdown or a foreground recording. The model runtime keeps its existing idle and cancellation
policy. Only a complete result is inserted, once. Migration 5 stores a transcript fingerprint and
source references (turn ordinal, UTF-8 byte range and category), not a second copy of the words.
Removing or expiring a meeting cascades to its notes. **Copy notes** resolves quotes again and
does not modify **Copy transcript**. No audio paths or retention rules change.

| Where | Role |
|---|---|
| `crates/murmur-core/src/meetings.rs` | Pure rules: the state machine (Off, Idle, Starting, Recording, Stopping, Processing, Interrupted), typed error codes and warnings, limits (one hour, disk budget), retention, `frame_at`/`clock`, the frame ordering of turns, the Markdown of a transcript (ja/en labels), the deterministic window split. |
| `crates/murmur-runtime/src/meetings.rs` | The single coordinator: consent, the lease, permission then data plane, the seal, the processing run on its own thread, retries, retention, deletes, the snapshot the shell draws. |
| `crates/murmur-runtime/src/mic_lease.rs` | The microphone is one resource: dictation, translation, annotations and Meetings take the lease before opening a device, and a refusal is a notice, never a second stream. |
| `crates/murmur-runtime/src/meeting_scratch.rs` | `meetings/<uuid>/` with `manifest.json` and one 16 kHz mono file per source; 0700/0600, no symlinks, UUID names only. Created by an enabled capture, never at start-up. |
| `crates/murmur-runtime/src/adapters/system_audio.rs` | The tap, the private aggregate and the IOProc, destroyed in reverse order; `alive()` reads `kAudioDevicePropertyDeviceIsAlive`, so a route change shows instead of a quiet track. |
| `crates/murmur-runtime/src/inference.rs` | `Job::MeetingWindow` on a background lane that is drained only after the foreground queue, so a dictation still wins at every job boundary. |
| `crates/murmur-app/src/views/meetings.rs` | The screen: the notice, the two levels and the clock, the recordings, one transcript, copy and delete. |
| `crates/murmur-app/src/{main_window,host,tray,views/settings}.rs` | The conditional sidebar row, the pushes (level ticks bounded to 8 a second, state changes sent immediately), the tray's state line and Stop, the switch and its disable confirmation. |

Flow at a glance:

```
Settings > Recording: on -> Meetings row appears, Idle
Start -> mic permission -> tap opens without saving -> known output sound verified through tap
      -> mic opens + tap armed -> Recording (levels, clock); failed verification keeps nothing
Stop  -> both streams sealed, manifest written -> Processing: bounded windows read from disk,
         one VAD pass and one transcription each, foreground first -> turns committed in one
         transaction -> audio deleted -> Ready/Partial (or Interrupted, retryable)
Quit or disable -> seal what was captured, keep it as an interrupted recording
```

During recording, **Show live captions** starts a per-capture preview
(`murmur-runtime/src/meetings/preview.rs`). It checks complete two-second hops
flushed to the existing tracks, from activation onward. Each source has its own open passage:
in the absence of a trailing speech pause the next hop re-recognizes the same bounded audio
prefix and replaces the provisional text in place. A trailing VAD gap, a sentence ending
with a shorter gap, or the eight-second cap closes the passage. The shell shows at most
twelve recent passages tagged by source on the shared clock. No inferred punctuation or
word-level overlap matching is applied. After an empty result, only the most recent
unpublished, non-silent hop can be retried with the next contiguous hop. One preview request may be queued or running
across activations. Slow readers skip older windows; silence, clipped words and incomplete tails
can leave gaps. Hiding captions cancels the reader, not the recording. Stop, quit and disable
also discard the preview. No captions go to storage, export or the final pass: the sealed
transcription starts from the beginning and remains the authority.

The library starts with the newest recordings. Submitting a search (Return or Find) scans
all retained meetings by stored title, local date (YYYY-MM-DD) or literal text within a turn,
with ASCII case folding and no wildcard syntax. Results show the first matching timestamp;
opening a match shows those turns, with a switch to the full conversation. Editing the query
or pressing Escape restores the recent list. No transcript index or query history is written.

Copy and Save always use the whole transcript, even when only matches are visible. Save opens
the system picker via Rune and writes a **new** private Markdown file only when requested.
Files outside the library are not subject to Murmur's retention or delete actions. A chosen
folder may be synced by another service; there is no automatic folder export.

A turn's interval is the voice activity span the engine actually read, moved onto the track's frame
origin (`process` -> `turn_interval`), not the whole window: a window may hold six seconds of
silence before the other side speaks, and the timeline says where the speech was. Nothing finer than
that span is claimed.

The tap needs the Audio Capture permission, and a refused tap reads as a quiet room rather than as
an error. `tccd` attributes the request to the responsible process, so the bundle must carry
`NSAudioCaptureUsageDescription` (`scripts/bundle-macos.sh`); without it the tap still opens and
every buffer is zero. Measured on macOS 26.5.2 arm64 inside an ad-hoc-signed bundle carrying the
key: `tests/fixtures/en.wav` played through the default output arrives as 39 424 frames of 16 kHz
mono at peak 20 313 with 11 ms of drift. An open tap alone does not verify capture. Each explicit
start plays a brief synthetic two-tone sound through the normal output route; the same tap must
hear both tones in sequence before any meeting samples are written or the microphone is opened.
The verification measures delivery, not TCC state. If the prompt outlasts the check, allow access
and try again. During recording, capture health comes from the stream status (`alive()`), never
from loudness. The detector and converter use the aggregate's actual float PCM rate, not
the rate requested at creation. Three seconds without callbacks or a stream error marks that
source lost once; the other side continues. A successful seal persists these warnings.

Permission checks happen in a separate Preparing phase; a crash there never produces a recording.
Once both sources are ready, the capture writes a Recording manifest and checkpoints the initial
callback clocks. If the process exits before the normal seal, the next enabled scan uses complete
s16 frames from the private files and the available timestamps to rebuild an interrupted draft.
The unflushed tail may be lost, and a crash before the first clock checkpoint leaves no pre-roll
alignment. Recovery never transcribes by itself; a retry owns the processing lane just like a new
recording and uses the recovered language, not the last recording's model.

Rows live in their own tables (`meetings`, `meeting_turns`), never in the dictation history or its
totals. Completed captures age out at their chosen 1/3/7/30-day window (default 7 days, inclusive start-time boundary). Interrupted audio independently expires after 24 hours; both
are pruned by the scan
that runs when the experiment is enabled, never while it is off. Deleting a record deletes its audio
with it. The Markdown the copy button puts on the clipboard is built in the core from the stored
turns, so both languages word it the same way.

## Updates

`crates/murmur-app/src/updater.rs` is the source of truth: the `latest.json` endpoint, the minisign
public key, the version comparison, the signature check and the bundle swap. It replaces
`tauri-plugin-updater`, so it downloads `Murmur_<version>_aarch64.app.tar.gz` (written by
`scripts/bundle-macos.sh --updater-tarball`) and checks it against the pinned key before anything is
written. The check runs at start and every six hours, only while `auto_check_updates` is on.
`.agents/skills/murmur-release/SKILL.md` produces and signs the release.

## Packaging

`scripts/build-sidecar.sh` builds `crates/murmur-llm` and stages it with `default.metallib` and
`ggml-tensor.metallib` in `target/sidecar/`. `scripts/bundle-macos.sh` then assembles
`target/bundle/Murmur.app` from `target/release/murmur-app`, that staged sidecar and the assets in
`crates/murmur-app/assets/` (the icon and the entitlements), writes the `Info.plist`, signs inside out,
and on request the DMG and the updater tarball. No Tauri CLI and no Node are involved.

## How to extend

| Task | Touch |
|---|---|
| Add a model | `core/catalog.rs` only (a refine model also needs a `tasks` entry) |
| Add an engine | a new adapter implementing `core/ports.rs` + catalog entries + one factory arm in `inference.rs` |
| Add a setting | `core/settings.rs` -> the compiler asks for a `SettingKey` and an `apply` arm -> `views/settings.rs` |
| Add a text rule | `core/text.rs` + its tests |
| Add a shell operation | `runtime/host.rs` (a port method) + `murmur-app/src/host.rs` (the Rune side) |
| Add a screen | `murmur-app/src/views/*.rs` + the sidebar entry in `main_window.rs` |

## Recorded decisions

- `daily_stats` is keyed by (day, language) and does not store saved time; saved time is derived when read so
  that a typing-speed change applies to the whole history.
- Debug builds accept a device name `wav:<path>` that plays a WAV file as the microphone, and SIGUSR1 / SIGUSR2
  as hotkey / Esc, for end-to-end tests without real keys or a real voice.
- Debug builds also read the annotation inputs in `debug.rs`: `MURMUR_DEBUG_HOTKEY=annotations` makes SIGUSR1
  the annotations hotkey; `MURMUR_DEBUG_SCREEN=png-dir:<dir>` plays PNGs as the screen; `MURMUR_DEBUG_POINTER=<json>`
  plays Shift presses and strokes from a script instead of the real keys;
  `MURMUR_DEBUG_COMPOSE_DELAY_MS=<n>` delays the compose step to hit its timeout; SIGINFO flips the
  `annotations_enabled` setting. Release builds ignore all of them. The signal triggers are the shell's
  (`crates/murmur-app/src/debug.rs`), as is `MURMUR_DEBUG_VIEW=<screen>`, which opens the main window on
  that screen at start.
- speech.cpp comes from the fork [naoya5/speech.cpp](https://github.com/naoya5/speech.cpp), branch
  `murmur/mapped-weights-0.10.0`: release 0.10.0 plus one commit that keeps a loaded model's weights in the model
  file's mapped pages on Metal and the CPU instead of copying them. The copy was 641 MB of the app's 744 MB footprint
  with Haas loaded; with the map it stays under 200 MB with the model loaded (`scripts/e2e.sh memory`). Once a release
  of nyosegawa/speech.cpp carries the same change, the submodule returns to that tag. The model files are replaced by
  renaming over them, which a mapped file allows.
- S1 (stream transcription): for recordings over 30 s, closed speech regions are transcribed while recording;
  at stop only the tail is processed. Recordings up to 30 s keep the whole-buffer path. Any streaming error
  falls back to the offline path. The dictionary is read once at the start of a recording, so an edit applies
  from the next recording.
- Phase 4B removed the Tauri shell, the React frontend and the Phase 0 Rune PoC crate. The design tokens
  (`SOT: design-tokens`, `crates/murmur-app/src/theme.rs`) and the UI strings (`SOT: ui-strings`,
  `crates/murmur-app/src/i18n.rs`) are now the only copies; they were ported value for value from
  `src/styles.css` and `src/i18n.ts`.

Schema 11 stores the completed-capture policy and generation alongside its data. Shrinking compares identities and revisions at confirmation, then removes newly expired captured rows and cascades their local children atomically. Extension first removes already-expired captures. Imports, unfinished audio, settings-file consent, and exports are independent. Captured rows migrate from format 1 to 2, so even a running, previously authorized legacy CLI/MCP cannot apply the old seven-day visibility rule to this database. Scratch manifest formats do not change. The bundled CLI/MCP reads the same policy inside its short read-only snapshots and revalidates before publication.

### Topic outline (saved Meetings UI only)

**Create outline** explicitly runs the existing local cleanup model on a finished or partial
captured meeting, never on a live session or imported file. It reads short opening excerpts
from up to 512 turns, six per call with one preceding turn for context. The response must
classify every numbered row as continuing or starting a topic. All-or-nothing validation
rejects truncated, missing, or unexpected output. The UI uses a literal excerpt of the first
turn as each heading, its stable ID for the jump, and real turn offsets for the chapter span.
Topic boundaries are suggestions, not a summary of everything said.

The outline is kept as references in the current view only. Leaving the library, switching
meetings, hiding recordings, editing utterances or starting another recording invalidates the
preview or cancels its job. Publication rechecks selection, content revision and retention.
No database migration, CLI/MCP access, clipboard, export, model download or live processing
is added; existing decision/action/question notes are independent.

### Dictating during a meeting (per-recording opt-in)

In an active meeting, turn on **Allow mic switching for this meeting**. Press the ordinary
dictation hotkey and wait for the recording pill, not the switching indicator, before speaking.
The Mac playback track stays live. This excludes the microphone track, not a copy of your voice
that a conferencing app may play through the Mac. The option resets for every new meeting.
Manual mic mute keeps its original semantics: dictation may borrow a manually muted mic but
never unmutes it.

A switch fences incoming meeting mic frames first. Only the OS owner close acknowledgment plus
a durable segment checkpoint grants a single loan to that gesture. Release before admission,
cancel, source failure, withdrawing consent, a stopped meeting or a lost session never grants an
automatic return. Normal dictation stop must release the physical owner and flush healthy audio.
The return uses the still-live meeting and its original input device ID, current permission and
a fresh disarmed segment. No shared preferences, clipboard state, agent access or transcript
metadata are added. A failed automatic device open cannot retry or lend an uncertain device:
the Mac track continues alone. Use the meeting's controls to see which sources remain active.
