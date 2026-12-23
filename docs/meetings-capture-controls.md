# Meeting pause / microphone mute: prerequisites and acceptance

The preceding ownership fix (#41) repairs meeting microphone lease lifetime, reports hardware
close acknowledgment and fences pending microphone opens. The segment reader (#42) added
durable metadata and final processing. This draft adds explicit local microphone mute/resume
to the active meeting toolbar. It does not pause the Mac/system recording, mute a call app,
or grant the microphone lease to dictation. Physical audio hardware still requires review.

## Historical capture audit (v0.3.0)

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

## Local microphone writer and device transitions (historical mic-only stage)

A microphone-only mute synchronously fences the input callback and asynchronously closes
the actual CPAL owner, seals its current segment and writes a durable manifest. Muted status
is acknowledged only after both close and checkpoint. Reopening requires an explicit request,
durably reserves the next v2 index, checks current permission and opens CPAL disarmed. An explicitly selected named input must
still exist and have a unique name; it never silently falls back. A system-default selection
intentionally follows the system default. Physical route behavior remains to be tested.
Only the current recording accepts and arms it; the badge remains Resuming until a flushed
and synced count and accepted first host clock are persisted. The converter publishes
resumed counts atomically after periodic sync, without disk reads under the session mutex.
Uncheckpointed reserved files are excluded from recovery and never overwritten. Final or
periodic admitted counts cannot regress; explicit interrupted recovery may clamp to actual
complete bytes. The Mac track keeps running and
the microphone lease remains held by this meeting. Stop/disable fences in-flight opens;
a missing acknowledgement or failed checkpoint interrupts rather than claims successful control.
Preview explicitly stays disabled after the first microphone operation; final transcription
reads admitted segments. The one-hour cap includes the muted interval.

At the mic-only stage, all-source pause/resume still required symmetric physical close/ack and
reopen for the system tap; dictation coexistence remains a separate feature.

Target generation-fenced state transitions for future all-source pause are: bound to meeting UUID, capture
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

The mic-only toolbar is present in this draft for review, not released. Before adoption,
run the physical mic-only rows: use an isolated synthetic call, speak on mic, click Mute
and wait for the acknowledged status; verify local mic stream is closed and Mac playback
continues, click Resume and wait for Recording, speak again and Stop. Compare source
labels/absolute timestamps; also Stop while Resuming and while muted, and test permission
denial/route change. Verify preview remains explicitly disabled and no personal audio
is touched. No physical recording tests are implied by synthetic owner/PCM regressions.

## Historical system audio lifecycle prerequisite

The playback opener now has its own generation-bound cancellation fence, independent
of microphone mute. Cancellation is checked between HAL setup calls and before probe
or recording admission. A HAL call already executing cannot be interrupted by an
atomic flag; the still-running owner remains reserved. Start, Stop, disable, a stale
generation and the outer open timeout cannot authorize late capture.

Stop fences callbacks immediately, waits at most five seconds for the private HAL
close worker, and separately seals the admitted PCM with the existing converter
deadline. Require successful status from DeviceStop, DestroyIOProcID, DestroyAggregate,
and DestroyProcessTap (skipping resources never acquired). Stop is required even
if the preceding Start call was attempted but returned an error. An error or timeout is
not an acknowledgement; an otherwise usable prefix remains an interrupted draft.
A DeviceStop or DestroyIOProcID failure, or registration without a usable returned ID, keeps the
fenced callback Box allocated until process exit, rather than freeing potentially
HAL-owned user data. Only one process-local tap attempt is admitted at a time;
a failed teardown quarantines the reservation until restart. A late successful
close after timeout can release the reservation but cannot relabel the interrupted
record as a success. A failed worker launch likewise leaves the fenced owner
quarantined. No permissions are requested by these regression tests.

Apple documents that aggregate destruction itself can complete asynchronously
after a successful return; the close acknowledgement here is specifically successful
I/O stop, IOProc removal, aggregate destroy request and tap destruction, not proof
that an asynchronous aggregate object already disappeared from the device list.
See [AudioDeviceStop](https://developer.apple.com/documentation/coreaudio/audiodevicestop(_:_:)),
[AudioDeviceDestroyIOProcID](https://developer.apple.com/documentation/coreaudio/audiodevicedestroyioprocid(_:_:)),
[AudioHardwareDestroyAggregateDevice](https://developer.apple.com/documentation/coreaudio/audiohardwaredestroyaggregatedevice(_:)),
and [AudioHardwareDestroyProcessTap](https://developer.apple.com/documentation/coreaudio/audiohardwaredestroyprocesstap(_:)).
Real device-close behavior remains a manual Mac acceptance requirement.

At the system lifecycle stage, all-source Pause/Resume was deliberately hidden. Unlike the microphone,
a new process tap may deliver silent buffers when authorization is refused.
The existing initial consent flow verifies the tap using an audible, known signal;
a resumed source must not silently replay that signal or pretend silent buffers
prove permission. Future work needs an explicit user-authorized verification
flow for Resume, source-symmetric durable reservations/checkpoints, atomic
both-source admission, and generation-fenced pause status across every surface.

## All-source pause/resume draft

The active Meetings toolbar adds Pause recording and Resume recording. Mic-only
mute still has separate semantics. Pause is unavailable while the local mic is
muted or changing state. While muted, the localized hint offers Stop to halt both sources without reopening the microphone. Explicitly resuming the mic records it again.
The session retains its primary mic reservation throughout; ordinary dictation can borrow it only after acknowledged mic-only mute. An active meeting cannot grant ordinary dictation while both sources are paused. There is no auto-resume.

Pause fences both inputs before queuing closure. Only both owner acknowledgements
and a durable sealed checkpoint publish Paused. A failed close interrupts with
the admitted prefixes. Resume opens a confirmation naming the audible verification
tone, bound to the exact recording UUID and pause epoch, so an old confirmation
cannot restart a later pause. The confirmation authorizes a short known signal
through existing playback verification; no output volume or mute change is made.
Neither source is armed until both checked source opens return to the current
session. The verification signal is not written. A denied/failed reopen or
unacknowledged close interrupts instead of claiming successful resumption.

The durable v2 reservation records both next source indices before either file is
opened. Both initial durable resumed counts must be available and valid against
the original host origin before one atomic manifest replacement admits them.
Stop during a pending resume excludes unadmitted files. If Stop wins the race with the durable checkpoint publication, both new prefixes can be excluded together; never report a partial pair. Recovery never infers
a reserved segment's audio from file length. A crash after atomic pair checkpoint
recovers the admitted prefixes of both sources; it does not restart recording.
Normal one-segment v1 captures remain unchanged. As before, old v1-only builds
must not open a multi-segment recovery draft.

The clock keeps advancing through an intentional pause and counts toward the
one-hour cap. Each later source retains its absolute offset from meeting start;
the excluded interval contains no audio and no ASR request. Final transcript
duration is the last admitted sample, so a trailing pause does not add silence
to the file. Bookmarks during the acknowledged pause keep absolute offsets and
can remain unmatched to a turn; transition-time markers are temporarily disabled.
The toolbar, status-item clock and edge indicator distinguish paused/transitional
states; Stop stays available. The bounded pending-operation wait can take up to forty seconds on a blocked device call; a timeout is not a close acknowledgement. Live preview remains disabled after the first
capture-control action, with a visible explanation.

No real audio devices, permission prompts, or signal playback are used in the
synthetic tests. Manual acceptance on isolated test data is required before
adoption: use headphones and explicit personal test consent; speak and play a
known phrase before Pause, wait for Paused, make distinct excluded mic and Mac
sounds, confirm Resume (the short verification tone will play), wait for the
Recording status, speak/play again, and Stop. Check physical owner closure,
transcript source labels and absolute gaps, and that the excluded sounds/tone
are absent. Repeat Stop while paused, cancel confirmation (no restart), late
or refused audio permission/route, and Stop during verification. Do not record
a personal meeting for this test.
