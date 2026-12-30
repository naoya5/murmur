# Imported audio files (draft)

This is a separate local library within Meetings, not a recording mode. The
user chooses a single local WAV (PCM) or M4A (AAC-LC/ALAC) file, optionally
enters a title, and confirms local transcription before reading any audio.
The selected path and metadata-only FD are ephemeral; the read FD after
confirmation must be the same unchanged inode. Files replaced or changed
while the confirmation is open are refused. No mic, Mac playback tap, model
download, live recording indicator or guessed speaker names.

The existing selected local recognition model and VAD, vocabulary, format
options and bounded recognition windows are shared with recorded meetings.
The result is a single mixed-audio transcript on the original audio clock.
The source file is opened only for reading; its original name/path/metadata
and audio are not saved to the database. The parent writes decoded PCM
into an anonymous file unlinked before the first byte is written, reserving
the existing one-hour and scratch/disk budget. No partial transcript is
published on failure or cancellation. To retry, choose the file again.

Schema migration 9 adds separate `imported_meetings` and `imported_turns`
tables, with immutable import IDs distinct from captured-meeting IDs and
stable turn ordinals. Captured rows/sources, summaries, dictionary,
daily statistics, CLI and MCP grants are unchanged. Import records are
not exposed under existing CLI/MCP access, including records whose UUID
matches a captured meeting. An older app rejects the newer database
schema rather than misreading a third capture source. Imported data is
subject to seven-day transcript retention, with cutoff checks at read
and publication and physical purge in the existing enabled scan.
Deleting a record deletes its turns. Explicit user copy is local
clipboard only; a copy pasted elsewhere cannot be revoked.

Selection/consent and cancel are generation-fenced. A stale picker or
consent after disabling/re-enabling the feature cannot start a new job.
Cancellation is addressed to only its original import job, and a late
completion cannot reinsert a cancelled record. Result commit and
cancellation are ordered under the same state lock; old copy/delete
actions require the current import epoch and origin-scoped record ID.

## Decoder process boundary

Only the explicit import path starts a one-shot `Contents/MacOS/murmur-audio-decode`.
The metadata-only selection stays pinned in the parent; after consent, the parent
reopens the file read-only and checks its identity before and after the decode.
There is no lookup via PATH, an environment override or unsigned fallback.
The helper is signed without the app's entitlements, then its CDHash is sealed
into the parent app's Info.plist. At import time Murmur checks the sealed
bundle and its own running process' signed requirement, and verifies the
specific child PID before passing a read-only input descriptor via SCM_RIGHTS.
The child starts at / with an empty environment, a local protocol socket,
stderr discarded, and core dumps disabled. It does not get a source pathname,
the database, model files, scratch storage or user settings.

The versioned local stream carries only bounded 16 kHz mono signed PCM chunks,
an explicit final frame count or an error code. The parent alone writes
anonymous PCM. Valid chunks, correct nonzero count (at most one hour), no
trailing data, EOF, successful exit and unchanged input must ALL hold before
transcription. The import job remains reserved while the worker cancels.
Cancellation or the two-minute deadline terminates **only the child it
spawned** and reaps it before returning; partial PCM is discarded. UI/SQLite
publication is still governed by the existing job and epoch fences.
A separate child alarm bounds orphan lifetime in normal OS conditions.

This is process/timeout isolation, **not an OS security sandbox**. It does
not promise hard bounds for kernel-level file I/O, scheduling, ASR, or OS
crash reporting/swap. File-provider metadata access before the media check
cannot be guaranteed network-free. The packaged hash targets the current
single-slice macOS distribution; a universal binary would need separate
per-architecture hash admission. Test actual Voice Memo variants before
promising compatibility with every encoder.

## Validation

The Mac runtime and CLI test suites exercise schema 8 to 9 migration,
reopen, stable IDs, same-ID origin isolation, cancellation/late completion,
file selection inode substitution, source unchanged, expiry/deletion,
and CLI/MCP import exclusion. The opt-in real-ASR test uses the checked-in
synthetic Japanese fixture and an AAC copy created with macOS afconvert.
With already-downloaded catalog-verified Haas-ja-v1.0 and Silero VAD,
both formats produce 88,701 frames and one identical recognized turn
containing the expected fixture word. No user recording or model
download is involved.

The separate UI stage must additionally test actual Rune navigation,
consent/title/selection/cancel, stale UI actions, and detail/deletion
independent of captured meetings.


Run the real synthetic-audio test in a temporary ad-hoc-signed test bundle
without touching the installed app or a release:

```sh
MURMUR_TEST_MODELS="$verified_test_model_dir" bash scripts/test-bundled-import.sh runtime
# Once the separate Rune import view is integrated:
MURMUR_TEST_MODELS="$verified_test_model_dir" bash scripts/test-bundled-import.sh rune
```

The default workspace gate also uses a synthetic signed app to check
WAV/AAC/ALAC, exact lossless PCM, input preservation and rejection of a
different signed helper. Protocol tests simulate silence, partial and
post-terminal stalls, early exits, failed authentication and cancellation,
and verify the owned PID is reaped on every path.
## UI

In Meetings, first explicitly reveal the library if arriving from a private
tray/suggestion entry, then choose **Audio files**. Click **Choose audio…**,
select a downloaded source in the native AppKit NSOpenPanel, optionally
enter a title and confirm **Transcribe locally**. The original basename is
shown only in the confirmation (abbreviated), never used as a default title.
The UI uses the existing Meetings speech model, which may differ from the
dictation default. Record detail uses mixed audio labels and source-clock
time ranges. The library is paged in 50-record blocks so older retained
imports remain accessible for reading or explicit deletion. No summary,
markers, captured-meeting search or CLI/MCP grant is introduced by this UI.

The AppKit import picker has its own cancellable lease and is independent of
the Rune native-file-dialog feature change (#52) and the Haas enrollment
panel. Leaving the import view, opening a shielded tray/suggestion entry
or Quick History invalidates old results and cancels only the owned import
panel. A stale confirmation, cancelled deletion sheet or replaced selection
cannot act on a different record or dismiss a newer sheet.

The native panel completion starts one background metadata-only descriptor
pin directly, without an intermediate Rune event hop. No audio is read then,
and no consent view appears until the identity is pinned. AppKit itself
returns a path at completion: if another process replaces that path in the
small interval between the OS selection and the background pin, the old
click-time inode cannot be guaranteed. The actual processing consent is
against the pinned descriptor; subsequent replacements or modifications
are refused. Only one such metadata pin may be outstanding in the app; a
cooperative ten-second deadline rejects a late result after VFS returns,
and UI cancellation discards late results. A stalled filesystem metadata
call can delay a future pin until it returns (or safe app restart), but does
not hold the capture/PCM lane or the AppKit main queue. Remote/placeholder
selection and hard metadata cancellation remain additional release-gate
tests, not a claim of strict filesystem-network isolation.

Copy is an explicit system clipboard action; platform clipboard syncing
cannot be ruled out after copying, and the user decides where to paste.

The opt-in real Rune test exercises both Japanese and English UI at 720×480
with synthetic local WAV/AAC, local verified models, title entry, positive
and negative consent, error/cancel, inode substitution, stale delete sheets,
privacy-shield navigation and long-basename confirmation. Separate synthetic
Rune/SQLite tests exercise older-page navigation, deletion and retention cutoff. It drives the actual picker-result/metadata-pin boundary in
the headless Rune runtime, not a physical desktop panel click. Native
panel lease logic is separately unit tested. No microphone, system audio,
personal files, settings or system clipboard changes are made. The physical
OS consent/picker click remains a release QA item.
