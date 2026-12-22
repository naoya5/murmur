# Meeting pause / microphone mute: prerequisites and acceptance

The preceding ownership fix (#41) repairs meeting microphone lease lifetime, reports hardware
close acknowledgment and fences pending microphone opens. This next slice adds a durable
scratch manifest and segment-aware **final** processing; it does **not** reopen devices,
implement or expose pause/mute controls, or support concurrent dictation.

## Current capture audit (v0.3.0)

- `adapters/track.rs`: the existing paused flag discards samples before updating
  the frame count / host clock. This compresses elapsed time and triggers false
  source-loss after the three-second stall threshold. It is not a resumable pause.
- `adapters/audio.rs`: the CPAL stream belongs to the device owner; a detached
  thread following a timeout may still hold it. The owner now retains an Arc
  lease and acknowledgment is separate from track sealing. No confirmation of
  closure means an interrupted draft, not successful completion.
- `adapters/system_audio.rs`: the startup arm gate is not physical tap closure.
  Full stop destroys the IOProc and aggregate.
- `meeting_scratch.rs`: recovery and alignment assume one contiguous PCM file
  per source; neither handles resumed segments. `meetings/preview.rs` and final
  processing likewise assume original continuous frame coordinates.

## Segment persistence and final reader

Scratch versions are independent of the unchanged SQLite/CLI schema. Ordinary captures
keep v1-compatible metadata, with additive fields old readers ignore. Only manifests
containing resumed files require v2. Original two filenames remain implicit segment zero;
its later-first-callback origin is checkpointed once; finalized counts are explicit. Resumed files have a bounded
per-source sequential index, first/last host ns, admitted frame count, transport gaps, and
an offset checked against the fixed original host origin. Additional file paths are derived
from the validated UUID/source/index, not serialized strings. Invalid overlapping or out-of-cap
segments and link substitution are rejected. The original still-running track recovers full
complete frames as before; finalized initial tracks and later files recover at most the
durable admitted count, drop incomplete trailing bytes, and warn if admitted bytes are missing.
A sealed reader fails rather than silently transcribing a shorter-than-durable file.
Unknown files are ignored. Manifest replacement syncs both contents and directory entry.

The final reader isolates each segment's requests and maps turns, bookmark offsets, duration and
transport-gap warnings to the fixed shared timeline. Deliberate holes between files require no
silence allocation or ASR request. Live preview refuses multi-segment state until its reader is
updated. Tests use the production processing and export code with an injected deterministic
recognizer and public synthetic samples; no physical microphone or inference quality claim.
Ordinary single-file drafts remain readable by v0.3.0. Do not open actual v2 multi-file drafts
in older builds that only understand v1; downgrade can discard unrecognized drafts. The future
writer must persist v2 before introducing the first new segment file. This reader logs and
preserves unknown newer schemas and over-cap manifests during scratch cleanup instead of
interpreting them as debris; explicit deletion or known database retention remains available.
A compatible version is needed to inspect or recover those private files.

## Remaining bounded writer and device transitions

Build the additional segment writer before any UI, with 0700/0600 and create-new/no symlinks.
Persist opening intent before arming; durably checkpoint first host clock and admitted prefix
before an additional segment becomes eligible for reading. An uncheckpointed or unlisted
segment's bytes must remain excluded. Finalize the previous source count before admitting
another file for that source; never modify the original clock. Explicitly close/checkpoint
segments on pause/mute. The one-hour cap includes paused time.

Then introduce generation-fenced state transitions bound to meeting UUID, capture
generation and transition sequence. Mute fences and closes **Murmur's own** local mic
before acknowledging, while the Mac track continues. Pause fences and closes both.
Explicit unmute/resume recheck permission/lease/route and open new segments, preserving
previous mic mute preference. Never automatically resume after a failed open or crash.
A missing close acknowledgment or checkpoint failure fails closed and keeps the usable
prefix as an interrupted draft. Stale completions cannot arm a device. Keep Stop
available through pending/paused states. Do not hold a coordinator mutex across device
or disk I/O. Initially retain Meeting lease for the whole session: a separate coexistence
feature can transfer it only after confirmed closure and durable checkpoint.
No actual concurrent mic owners, including timeout and cancellation paths.

Cancel generation-fenced live preview on the first capture-control action; do not
silently reactivate it until its reader understands discontinuities. Already published
pre-cutoff captions may remain, but excluded samples can never reach preview or final
ASR. Intentional inactivity is neither transport loss nor a valid level reading.

## Acceptance before showing controls

- Synthetic two-track PCM: A microphone / B Mac output; mute A at 5 s, resume
  at 10 s. A bytes never admitted in that interval, B continuous, offsets absolute.
  Both paused at 15–20 s: no source writes, final turn timestamps after resume >= 20 s.
- Unacknowledged close, checkpoint error, route loss, timeout, stale UUID/generation,
  duplicate button clicks and stop/disable/quit during transitions: no late activation,
  no competing lease before actual closure, bounded interrupted recovery.
- Crash at each open/close checkpoint, truncated/missing/symlink track: recover only
  admitted frames; cap, privacy, deletion and retention unchanged.
- Preview job racing transition: no new stale caption or excluded ASR buffer.
- Existing continuous and legacy manifest fixture: same transcript coordinates,
  bookmarks, Markdown/subtitle output; transport-gap warnings unchanged.
- Native Rune review: English/Japanese, min 720×480, active meeting toolbar and edge
  status consistent, pending buttons disabled, stale clicks fenced. No private title or
  transcript in the edge. Explain mute affects Murmur recording, **not** call microphone;
  Mac output may contain remote echo. No new settings or silent device activation.
- Real Mac using isolated scratch and consenting synthetic two-device prompts/headphones:
  confirm owner handles actually close, inspect private file counts/time ranges and absence
  of admitted samples; quick toggles, Bluetooth reconnect, sleep/wake, error paths and
  stop while paused. Do not use personal meetings or publish raw audio/transcripts.

Only after these gates can the capture controls be exposed. No physical recording tests
are implied by the channel-controlled owner regressions in this branch.
