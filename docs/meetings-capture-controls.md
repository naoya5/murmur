# Meeting pause / microphone mute: prerequisites and acceptance

This branch repairs meeting microphone lease lifetime and reports hardware close
acknowledgment, and fences a pending microphone open when its session is stopped,
disabled, stale or timed out. It does **not** implement or expose pause, mute, or concurrent dictation.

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

## Next bounded slice

Implement a versioned segment manifest, segment writer, and reader before any UI:
one source, monotonic index, accepted first/last host ns, frame count, transport gaps,
offset on the fixed original shared host time. File names derived from validated UUID,
source, and bounded index; private 0700/0600, create-new/no symlinks. Persist intent before
arming and admitted counts/close checkpoint on seal. Legacy one-file manifests remain
readable. Crash recovery accepts admitted complete frames only, never reopens capture.
Validate original continuous-audio turn/export/marker offsets exactly against baseline.
New segment offsets remain absolute elapsed time; clip overlapping timestamps, reject
overflow, and never send intentionally excluded intervals to ASR. The one-hour cap
includes paused time.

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
