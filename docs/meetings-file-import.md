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
and audio are not saved to the database. The decoder writes private PCM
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

## Remaining production gate

The native AudioToolbox decoder has cooperative, not forcible, cancellation
and a cooperative two-minute decoding deadline. A native codec call can
stall before returning to a cancellation checkpoint; the UI must show
"Cancelling" rather than claim it finished. The reservation is not
released while that worker owns PCM or inference. If stuck, quitting and
reopening the app frees anonymous PCM and leaves no incomplete DB record.
In debug/unwind builds a worker panic is converted to a failure and releases
the reservation. Release's panic=abort terminates the process, with the
same anonymous-descriptor and SQLite atomicity protections on exit.

Before exposing imports in a public release, assess a small isolated,
signed decoder helper with a read-only descriptor and bounded IPC,
termination/exit acknowledgement and restart recovery. This would provide
a hard timeout/resource containment not achievable inside the current
native library call. Real Voice Memos, network volumes, file-provider
placeholders and malformed native decoder stalls are not verified.
Do not treat the draft as a release-ready security sandbox.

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
