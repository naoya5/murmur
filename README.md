<p align="center">
  <img src="crates/murmur-app/assets/app-icon.svg" width="112" height="112" alt="Murmur app icon">
</p>

<h1 align="center">Murmur</h1>

<p align="center">
  <strong>Local, private speech-to-text for macOS.</strong><br>
  Press a hotkey, speak, press it again. Your words are pasted where your cursor is.
</p>

<p align="center">
  <a href="https://github.com/naoya5/murmur/releases/latest"><img alt="Latest release" src="https://img.shields.io/github/v/release/naoya5/murmur?sort=semver&label=release"></a>
  <img alt="macOS 14 or later on Apple silicon" src="https://img.shields.io/badge/macOS-14%2B%20%C2%B7%20Apple%20silicon-1f1f1f">
  <a href="LICENSE"><img alt="MIT license" src="https://img.shields.io/badge/license-MIT-blue"></a>
</p>

<p align="center">
  English | <a href="README.ja.md">日本語</a>
</p>

---

Murmur turns speech into text locally on your Mac. No account, subscription or usage limit.
Recognition runs on-device; you control where pasted, copied or exported text goes. Latency
depends on the chosen model, device, recording and whether the model is already loaded.

- **Japanese and English.** New compatible installations use
  [Haas-ja-v1.5 Core ML](https://huggingface.co/third-intelligence/Haas-ja-v1.5-CoreML) for
  Japanese dictation. The separate [Haas-ja-v1.0](https://huggingface.co/third-intelligence/Haas-ja-v1.0)
  route remains available and supports the other Japanese workflows. English uses
  [NVIDIA Parakeet TDT 0.6B v3](https://huggingface.co/nvidia/parakeet-tdt-0.6b-v3) with
  [speech.cpp](https://github.com/nyosegawa/speech.cpp) on Metal.
- **Stays out of your way.** A small glass pill shows that you are recording. It never takes focus
  from the app you type in.
- **Local history and recovery.** Results are kept locally, subject to your retention settings.
  If transcription fails, saved audio may be retried. Press `Esc` to cancel, and `Esc`
  again within 3 seconds to undo the cancel.
- **Learns your words.** A dictionary teaches it names and terms such as "Claude Code" or "Tauri".
  For a misrecognized name, choose **History > Correct in dictionary** on the dictation,
  enter both forms, and save. It applies to future dictation without editing the past entry
  or learning from edits automatically.
- **Shows your progress.** A dashboard shows the time you saved, your speaking rate, latency and
  streak.

> [!NOTE]
> Murmur is at version 0.x. It runs on Apple silicon Macs only and is not notarized by Apple
> (see [Install](#install)).

## Contents

- [Requirements](#requirements)
- [Install](#install)
- [Use](#use)
- [Models](#models)
- [Experimental features](#experimental-features)
- [Privacy](#privacy)
- [Troubleshooting](#troubleshooting)
- [Uninstall](#uninstall)
- [Build from source](#build-from-source)
- [Contributing](#contributing)
- [License and credits](#license-and-credits)

## Requirements

- macOS 14 Sonoma or later, Apple silicon (M1 or newer)
- Haas-ja v1.5 and Meetings require macOS 15 or later; v1.5 also requires the verified packaged
  Core ML helper. macOS 14 uses the legacy speech.cpp route.
- Each language model needs its listed storage. Haas-ja v1.5 needs at least 5 GiB free before
  download (717 MB weights plus working space); the other local models are separate downloads.

## Install

1. Download `Murmur_<version>_aarch64.dmg` from the
   [latest release](https://github.com/naoya5/murmur/releases/latest) and drag Murmur to
   Applications.
2. Open Murmur. macOS says that it cannot verify the developer, because the app is not notarized
   (notarization needs a paid Apple Developer account). Open **System Settings > Privacy &
   Security**, scroll down and click **Open Anyway**. You do this once; in-app updates do not ask
   again.
3. The welcome window walks you through four steps: microphone permission, accessibility
   permission, model selection and explicit download, and a test recording. A genuinely fresh
   supported installation selects Haas-ja v1.5 for Japanese dictation; the guide downloads it
   and Silero VAD only after you click Download. Choose the legacy Japanese model instead if
   desired. Existing settings, installed models and selections are not changed on update.

**Updating an existing Mac:** Settings > About can check for updates manually. Prepare the update outside recording or transcription. The banner shows download, signature verification, and preparation. When it says **Update ready**, finish your work and choose **Quit Murmur** from the menu bar to install and open the new version. You can cancel a prepared update in Settings > About. An update never stops a meeting just because its download finished.

If an older build shows an update but its button does nothing, quit after recording ends and drag the new Murmur.app from the [official release DMG](https://github.com/naoya5/murmur/releases/latest) over the old app in Applications. Replace only the app, not its data folder. Confirm the version in Settings > About.

Murmur asks only for the permissions it uses, right before it uses them:

| Permission | Why | When |
|---|---|---|
| Microphone | To record your voice | Setup |
| Accessibility | To paste with `Cmd + V` into the app in front. Without it, Murmur copies the text and you paste it yourself. | Setup |
| Screen Recording | Only for screen annotations, an experimental feature | When you turn that feature on |
| System Audio Recording | Capture all Mac playback for Meetings (macOS 15+) | When you confirm a recording |

## Use

| Action | Default |
|---|---|
| Start and stop recording | `Option + Space`. Change it in Settings, or switch to push-to-talk (record while held). |
| Cancel | `Esc` while recording or transcribing. `Esc` again within 3 s undoes the cancel. |
| Switch language | Menu bar icon > Language, or Settings. You can also set a second hotkey that records in the other language. |
| Copy a past result | Menu bar icon > Recent, or the History window |
| Reformat a saved dictation | Enable Settings > Privacy > History reformat previews, then History > Reformat… > choose a style or named mode, compare and copy; the history entry does not change |
| Site-specific writing styles (manual) | Register only the desired host labels under Settings > Privacy. In History > Reformat, select a site, review, and copy if desired. No browser monitoring or automatic site-specific paste. [Details and walkthrough](docs/MANUAL_SITE_STYLES.md) |

If a text field does not accept the paste (password fields and other secure input), Murmur copies
the text and tells you to press `Cmd + V`.

Enable **Quick history** in **Settings > Privacy**, then press `Option + Shift + V`.
Type to search saved dictations (original or processed), eight results per page, or narrow
the dates to the last 24 hours or seven days. Use ↑/↓ in the search field to preview a result,
switch Original/Processed, then press Return in the search field or click Copy. Paste it yourself.
The app and custom mode of old dictations are not recorded or inferred. The picker stays off
by default and is unavailable during macOS Secure Input.

Vocabulary can be moved between Murmur installations through
[Dictionary → Transfer vocabulary](docs/dictionary-packs.md), with a local preview before adding words.

## Models

You choose and download models in the app. Each download comes from a pinned revision on Hugging
Face and is verified with SHA-256 before use.

| Model | Use | Download | License |
|---|---|---|---|
| Haas-ja-v1.5 (Core ML, int8) | Japanese dictation, fresh compatible default | 717 MB | Apache-2.0 |
| Haas-ja-v1.0 (Q8_0) | Japanese legacy default; Meetings, translation and annotations | 656 MB | Apache-2.0 |
| Haas-ja-v1.0 Light (Q5_K) | Japanese, smaller | 428 MB | Apache-2.0 |
| Parakeet TDT 0.6B v3 (Q8_0) | English (default) | 668 MB | CC-BY-4.0 |
| Qwen3-ASR 0.6B (Q8_0) | Japanese and English, optional | 842 MB | Apache-2.0 |
| Silero VAD v6.2 | Finds speech, so silence never reaches a model | 1.2 MB | MIT |
| Qwen3.5-2B (Q4_K_M) | Cleanup (experimental) | 1.28 GB | Apache-2.0 |
| LFM2-350M-ENJP-MT (Q4_K_M) | Translation (experimental) | 229 MB | LFM Open License v1.0 |

### Japanese dictation with Haas-ja v1.5

On Apple silicon with macOS 15+ and a verified helper in the signed package, a fresh installation
selects v1.5 without downloading weights automatically. In **Models**, explicitly download
Haas-ja v1.5 and Silero VAD if needed. Existing users can select **Use Haas-ja v1.5 for dictation**
after both assets are verified, or choose **Use other Japanese model** to return to the legacy
route. A missing or failed v1.5 model is not silently replaced by v1.0. Downloading weights does
not change a saved explicit selection.

After the exact backend loads, the model-specific settings appear as supported by that backend:

- Verbatim (default) or Intended output style. Intended can remove fillers; output depends on the audio.
- Live processing Off (default), Stream or Draft. Stream offers Fast, Balanced and Stable
  latency presets. These modes return the text when you stop, not live subtitles.
- Core ML compute options (CPU + GPU, CPU only, CPU + Neural Engine, Automatic) and optional
  Japanese dictionary bias. Compute settings express permitted units, not proof of accelerator use;
  vocabulary bias does not guarantee a specific word.
- Optional speaker focus from an explicitly chosen, consenting 2–20 second 16 kHz mono PCM16
  WAV clip. Create, enable and delete the local voice profile manually. Focus is offline after
  Stop even when Stream/Draft is selected, and is not diarization or a Meetings feature.

The v1.5 route is specific to Japanese dictation. Meetings, translation and screen annotations
use the separately selected legacy Japanese model; install it before using those features.
English and alternate-language routing remain independent. See the
[Core ML helper documentation](tools/haas-coreml/README.md) for packaging and test details.

## Experimental features

### Backup microphone for dictation

In **Settings → Recording**, choose a named microphone, then a **Backup for dictation**.
The backup is off by default. New ordinary dictations prefer the primary; when it is
absent, the recording pill says **Backup mic**. Both devices are matched by local device
ID, not interchangeable display names. If neither is available, capture does not start.
Only **System default** follows macOS; an absent named input no longer silently opens it.
A disconnect ends the recording and transcribes the audio captured so far. Start a new
dictation to retry; reconnecting a device never starts another recording. Changing the
primary clears the backup. This does not change Meetings, translations or annotations
to the backup device.

### Custom dictation modes

In **Settings → Output → Custom dictation modes**, choose **New mode**, name it (for example
"Development" or "Mail"), pick Plain, Casual or Polished and compare the example. Saving does
not activate it. Choose the name under **Active mode** to use it starting with the next
dictation. Edit or delete it here; deleting the selected mode returns to **Automatic**.

A named mode overrides app profiles and uses deterministic text rules on the recognized text,
without AI cleanup or a new model. The recognizer can already have omitted words. Translation,
screen annotations and Meetings are unchanged. The foreground PID at recording start is used
only to guard pasting; if the target is unknown or no longer in front, Murmur copies instead.
Choose **Automatic** (the default) to restore the app-specific and general settings.

To give a mode its own global shortcut, **type** a combination such as `Ctrl+Shift+D` in its optional shortcut field and save. Conflicts are rejected. Clear the field and save to remove it. Using that shortcut overrides the active mode only for that recording; release the same key for push-to-talk, or press it again for toggle.

Choose **After recording → Development prompt** to open a review instead of pasting. The recognized original is kept verbatim. Add your own purpose, constraints, checks and questions, then explicitly copy the draft if wanted. No inferred instructions, command execution, automatic clipboard write or sending.

### Ordered output rules

Under **Settings → Output → Output rules**, select an existing named mode or an enabled app profile.
Add dictionary replacements, the target's Plain/Casual/Polished formatter and/or sentence breaks,
then use **Move up** to change the order. For example, put the style before sentence breaks to keep
one sentence per line, rather than folding the breaks back into spaces. **Try rules** uses the
sample and language you enter, not your history, mic or clipboard. It does not save the sample.
**Save** applies to future dictations for that target. Saving zero steps restores normal output;
deleting the target removes its assignment. Named modes still take precedence over app profiles.
Development prompt modes retain the original text and temporarily bypass (but do not delete) saved rules. A mode shortcut uses only that mode’s rule assignment.

These three deterministic steps replace the usual text formatter for assigned targets only;
they never start AI cleanup, download a model, run scripts, or read the current website. The
dictionary step uses the Dictionary page's language-scoped readings even if the recognizer
already uses custom vocabulary. Rules run on recognized words, not on the audio. Detectable
identifiers, numbers and backticked code are guarded: an unsafe or oversized step is skipped
rather than cutting text. Try accepts 4 KiB; recordings over 32 KiB of recognized text pass through
without recipe processing. Meetings, translation, annotations and the existing delivery checks
are unaffected.

### App dictation profiles

Enable **Settings → Output → App dictation profiles** and click **Choose app…**. Select an
installed `.app` in the Mac file picker, check its bundle ID, select a style, and click
**Add profile**. Picking an app only fills the draft; cancel leaves it unchanged. The app's path is never saved; a profile stores its bundle ID and style, and can optionally have output rules. You can still enter the exact ID manually.

- **Plain:** keeps fillers and does not add final punctuation.
- **Casual:** removes fillers without adding final punctuation.
- **Polished:** removes fillers, adds final punctuation and honors the global Japanese cleanup
  switch. Plain and Casual do not use that cleanup model.

The dictionary and base formatting rules still apply. Unmatched apps use global settings.
Profiles apply to regular and alternate-language dictation, not translation, annotations or
Meetings. The profile is selected at the start, not when you stop. If the matched process is not
in front at delivery, Murmur copies the result without refocusing that app or pasting. This is
off by default, and Murmur only checks a foreground bundle ID when enabled and configured. It
does not read the screen, window title, website, or focused field for matching. Turning off
profiles keeps your saved choices but stops looking up matches.


These features are off by default. While a feature is off, nothing of it runs: no hotkey, no
process, no model. Turn them on in **Settings > Recording > Experimental**.

| Feature | What it does |
|---|---|
| Cleanup (LLM) | Lightly cleans up Japanese dictation (fillers, self-corrections, optional bullet lists) with a local model before the paste. Texts over 150 characters, and very short texts without fillers or corrections, skip it. If cleanup fails, the rule-formatted text is pasted. |
| Translation (Japanese to English) | A second hotkey (default `Option + Shift + E`) records Japanese and pastes English. If a translation fails, nothing is pasted and the Japanese is copied. |
| Screen annotations | A hotkey (default `Option + Shift + S`) records your voice and your screen. Hold `Shift` and drag to draw. At the stop, Murmur pastes the screens you drew on and your words, with marks that point to each drawing. For copy-only review instead, turn on **Settings → Recording → Screen annotations → Review before sharing** before starting. Stop, select a frame, then copy that image or its time-assigned words yourself. No automatic paste in review mode. Closing review does not delete the bundle; pictures are kept on your Mac for 7 days by default. |

**Meetings (macOS 15 or later):** Enable Meetings above. Get everyone's consent first:
Murmur does not notify participants. Choose **Meetings > Start recording** and confirm. A brief
sound checks playback capture before the microphone opens. Use headphones: all Mac playback,
including notifications, is recorded separately from the microphone. If the check fails, allow
system audio recording under **System Settings > Privacy & Security**, then try again.

The recording opens on **Live transcript**. Showing the pane does not enable captions: choose
**Show live captions** if you want provisional text. **Memo** is for your own draft; choose
**Show both** to keep text and notes side by side. **Back to edge** hides the window without
stopping. After **Stop and transcribe**, use **Past recordings** to read the finished transcript
and generate a local summary with links to its sources. An optional foreground-app
suggestion may offer to open Meetings for selected calling apps; it never starts capture.
Search completed recordings by title, local date or utterance. For example, **API ガイド**
also finds **ＡＰＩ がいど** or **ｶﾞｲﾄﾞ for API** in a single turn. Original phrases rank
first; the list shows the best match's time. Open the result to read the original words
with their time and source first, or choose **Show full transcript** for chronological order.
Separate up to 8 terms with spaces (256 characters total). No search index or history is saved.
CLI/MCP search remains literal; its opt-in and file scope do not change. Open a completed recording's
**Recording tags** to add a local tag, then use **Filter by tag** on its own or alongside text in the recordings list.
Tags are not added to exports, CLI/MCP responses or imported audio files.

Already have an authorized local WAV or M4A? Use **Meetings > Audio files > Choose audio…**,
then **Transcribe locally**. This does not open the mic or start a live recording. Imports
have a separate library and are not exposed to CLI/MCP.
See [supported files, limits and retention](docs/meetings-file-import.md).

**Recording controls:** Mic-only mute closes Murmur's meeting microphone, while Mac playback
continues recording. Once mute is confirmed, ordinary dictation is available; its own output
settings still apply. Complete or cancel dictation before manually resuming the meeting mic.
Call participants can still hear your call-app microphone, and playback or echo can still be
recorded on the Mac audio track. Whole-source Pause closes both recording inputs, not the call.
It is unavailable during mic-only mute; choose Stop to halt both without recording the mic again.
Whole-source Resume requires explicit confirmation of a short audible verification signal.
Dictation is unavailable while both sources are paused. Live captions stop after the first
capture-control transition; the final transcript preserves admitted audio's original timing.
Elapsed time continues through pauses and counts toward the one-hour cap. Device/route/TCC
behavior may vary; real-device acceptance remains pending. Meetings still require the separate
legacy recognition model for the chosen language (Haas-ja v1.0 for Japanese), even with v1.5
dictation enabled.

When the meeting window is in the background, the right edge of the primary display
shows the elapsed time and what is being captured: **Mic + Mac**, **Mac audio only**, or
**Paused**. Click the clock to return to this meeting without revealing earlier ones.
Click **⋯** to mute just the microphone, pause both sources, or end the recording.
Resuming or ending from the edge opens the meeting for explicit confirmation.
Unavailable actions stay disabled. Keyboard users can reach the same controls in Meetings.
The indicator disappears when recording ends.

While recording, the menu bar shows a dot and the elapsed time. A warning replaces
the dot if a source drops out. Open the menu to see which source stopped or choose
**Stop meeting and transcribe** without switching windows. **Open Meetings** hides prior
recordings until you reveal them or leave the tab.

While recording, use **Bookmark time** to bookmark an important point (up to 32 per meeting).
After transcription, **Bookmarks** preserves each bookmark's capture-clock time (including milliseconds).
Choose **Rename** to add or clear a short private label, or jump to the utterance at that time.
A nearby utterance is explicitly labelled as such; a moment in distant silence shows only its time.
Markers and names stay on this Mac, expire with their meeting and are not included in transcript
exports, AI summaries or CLI/MCP results.

To remove sensitive speech from a saved meeting, choose **Select utterances**, select whole
turns and confirm **Delete selected utterances**. The retained transcript, search, future
exports and read-only agent results use the remaining turns; existing generated notes are
cleared and can be generated again. The action cannot be undone. A copy or export already
in progress must finish before you can delete those utterances; try again if it is busy.
This does not revoke previous exports, copied text, agent responses already in flight or sent,
handwritten notes, marker names, or backups. It is logical deletion from the app's store,
not a guarantee of erasing all traces in SQLite/WAL or residual audio.

Choose **Stop and transcribe** within an hour. Successful transcription removes the audio.
After an interruption, re-open Meetings and retry from the audio that made it to disk. Cleanup
runs when you enable Meetings or launch with it on: unfinished audio older than 24 hours and
completed transcripts past the selected period are removed. In **Settings → Recording**, choose 1, 3, 7 (default), or 30 days from capture start. Review the additional meetings that would expire before saving. Extending cannot restore expired transcripts. Imports remain at 7 days and exported files are not removed. Use the CLI/MCP helper from this version: older helpers return no meetings after migration. Turning Meetings off pauses cleanup; it does not
erase your recordings.

In Meetings, select a completed recording and choose **Topic chapters → Create outline**. With the local cleanup model installed, Murmur suggests time ranges from turn openings. Select a time to jump to the original turn. This temporary outline is not saved, copied or shared. No recording starts.

Open a finished meeting to save the full transcript as Markdown, SRT or WebVTT, even when
search shows only matching lines. Subtitles use recognition-window times, not word timings.
Choose a new filename. Saved copies do not expire with the meeting and may sync with your folder.

The language models of cleanup and translation run in a separate helper process (llama.cpp),
which stops after 5 minutes without use.

In **Settings > Recording > Meetings**, choose a **Markdown save folder** to start the manual
Save dialog there. Choose the final location each time; the preference never saves automatically.
Forgetting the folder or disabling Meetings clears the preference, not existing exports.
Exported copies can sync with the destination and do not expire with the local transcript.

With Meetings on, a separate **Allow CLI and MCP access** switch lets local tools read all
saved captured-meeting transcripts, not imported audio files. A connected agent may send them off this Mac. See the
[read-only CLI and MCP guide](docs/meetings-cli.md) before enabling it.

To transcribe a local file **without saving a meeting**:

```sh
/Applications/Murmur.app/Contents/MacOS/murmur transcribe ./interview.m4a --language ja
```

The bundled CLI prints the transcript to stdout. It uses an already installed
recognizer and Silero VAD; no downloads, microphone, history, or clipboard.
This does not grant access to meeting records or add an MCP tool.
[File formats, model selection and exit codes](docs/file-transcription-cli.md).


To hand off only a relevant part, select a saved meeting and choose **Share excerpt**.
Enter start and end times up to five minutes apart, review the quoted turns, then choose
**Copy this excerpt**. A turn that crosses a boundary is omitted, not clipped. The excerpt
contains no title, notes, audio, or other meetings. No destination is opened or sent anything
by Murmur. This uses the system clipboard, which clipboard tools may retain; review the words
and your destination before pasting. CLI and MCP can stay off.

## Privacy

Murmur makes exactly two kinds of network request:

1. Downloading a model that you chose, from Hugging Face.
2. Checking GitHub Releases for updates. You can turn this off in Settings. Updates are signed,
   and Murmur verifies the signature before it installs one.

There is no telemetry, no analytics and no crash reporting. The language-model helper opens no
network sockets. Logs never contain transcript text.

Everything Murmur keeps stays on your Mac:

| What | Where |
|---|---|
| History, statistics and settings | `~/Library/Application Support/io.github.naoya5.murmur/` |
| Downloaded models | `models/` in the same folder |
| Optional Haas speaker profile | Private app-owned data, created only by explicit enrollment |
| Audio of an unfinished recording, kept for recovery | `spool/` in the same folder |
| Unfinished meeting audio | `meetings/` in the same folder, private to your user account |
| Screen annotations | `annotations/` in the same folder, private to your user account |
| Logs (no transcript text, 7 days) | `~/Library/Logs/io.github.naoya5.murmur/` |

History is kept until you delete it, unless you set a retention period in Settings.

## Troubleshooting

| Problem | What to do |
|---|---|
| macOS says Murmur cannot be opened | Open **System Settings > Privacy & Security** and click **Open Anyway** (see [Install](#install)). |
| The text is copied but not pasted | Allow Murmur in **System Settings > Privacy & Security > Accessibility**. Secure input fields such as passwords never accept a paste; press `Cmd + V` yourself. |
| Nothing is recorded | Allow Murmur in **System Settings > Privacy & Security > Microphone**, and check the microphone that Settings uses. |
| Japanese v1.5 unavailable | In Models, install the verified v1.5 weights and Silero VAD, or explicitly choose the other Japanese model. macOS 15+ and the packaged helper are required. |
| A result failed | Open History and retry if saved audio is available. |

When you [report a bug](https://github.com/naoya5/murmur/issues/new/choose), the logs help. They
contain no transcript text, but read them before you attach them.

## Uninstall

1. If **Launch at login** is on, turn it off in Settings. Then quit Murmur from the menu bar icon.
2. Move `/Applications/Murmur.app` to the Trash.
3. Delete your data and logs (this also deletes the downloaded models and your history):

   ```sh
   rm -rf ~/Library/Application\ Support/io.github.naoya5.murmur \
          ~/Library/Logs/io.github.naoya5.murmur \
          ~/Library/Caches/io.github.naoya5.murmur \
          ~/Library/WebKit/io.github.naoya5.murmur
   ```

4. Remove the permissions that you granted:

   ```sh
   tccutil reset All io.github.naoya5.murmur
   ```

## Build from source

Murmur is Rust and [Rune](https://github.com/anomalyco/rune) throughout: no Node, no WebView. You
need Xcode 26 or later with the Metal Toolchain, Rust 1.90 or later and CMake.

```sh
git clone --recurse-submodules https://github.com/naoya5/murmur.git
cd murmur
brew install cmake
xcodebuild -downloadComponent MetalToolchain   # if `xcrun metal --version` fails
bash scripts/build-sidecar.sh                  # the language-model sidecar (Cleanup, Translation)
bash scripts/check.sh                          # fmt, clippy, tests and guardrails
cargo run -p murmur-app                        # run the app
bash scripts/bundle-macos.sh --dmg             # locally signed app/DMG without Core ML helper
```

For a compatible v1.5 build, stage the reviewed helper and license, then bundle them:

```sh
bash tools/haas-coreml/build.sh target/sidecar/murmur-haas-coreml
bash scripts/bundle-macos.sh --dmg --with-haas-coreml
```

This needs Apple silicon/macOS 15+ for the helper. The signed releases package it; an unbundled
developer run cannot select the verified native route.

[CONTRIBUTING.md](CONTRIBUTING.md) covers signing, end-to-end tests and the pull request flow.
[docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) is the map of the code.

## Contributing

Bug reports, fixes and ideas are welcome. Read [CONTRIBUTING.md](CONTRIBUTING.md) first. Coding
agents (Codex, Claude Code and others) follow [AGENTS.md](AGENTS.md). Please follow the
[Code of Conduct](CODE_OF_CONDUCT.md), and report security issues privately as described in
[SECURITY.md](SECURITY.md).

## License and credits

Murmur is [MIT licensed](LICENSE). It bundles or downloads:

| Component | License |
|---|---|
| [speech.cpp](https://github.com/nyosegawa/speech.cpp) and its ggml fork, built from the fork [naoya5/speech.cpp](https://github.com/naoya5/speech.cpp) | MIT |
| [llama.cpp](https://github.com/ggml-org/llama.cpp), through the [llama-cpp-2](https://crates.io/crates/llama-cpp-2) crate | MIT |
| [Haas-ja-v1.0](https://huggingface.co/third-intelligence/Haas-ja-v1.0) and [Haas-ja-v1.5 Core ML](https://huggingface.co/third-intelligence/Haas-ja-v1.5-CoreML) by Third Intelligence | Apache-2.0 |
| [parakeet-tdt-0.6b-v3](https://huggingface.co/nvidia/parakeet-tdt-0.6b-v3) by NVIDIA | CC-BY-4.0 |
| [Qwen3-ASR](https://huggingface.co/Qwen) by the Qwen team (optional) | Apache-2.0 |
| [Silero VAD](https://github.com/snakers4/silero-vad) by Silero Team | MIT |
| [Qwen3.5-2B](https://huggingface.co/Qwen) by the Qwen team, GGUF by Unsloth (experimental) | Apache-2.0 |
| [LFM2-350M-ENJP-MT](https://huggingface.co/LiquidAI/LFM2-350M-ENJP-MT) by Liquid AI (experimental) | LFM Open License v1.0 |

GGUF conversions of the speech models by [sakasegawa](https://huggingface.co/sakasegawa).
Parakeet TDT 0.6B v3 is used under CC-BY-4.0; attribution: NVIDIA. The full list is in the app
under **Settings > About**.
