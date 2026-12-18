# Validate macOS Meetings capture

Use an isolated test profile with synthetic audio, not a real work or personal call.
No network audio needs to be shared beyond a test call with a consenting second endpoint.
Obtain consent before starting capture, keep unrelated apps and notifications closed, and
delete the test record afterward. Never attach raw recordings to a PR.

## Automated check

```sh
cargo test -p murmur-runtime --lib admitted_silent_callbacks
bash scripts/check.sh
```

The fixture injects timestamped PCM straight into the real track writer. It checks that a
silent block counts as a callback, that missing frames hit the 3-second stall threshold
without relying on wall-clock sleeps, and that a hard track error is immediate. A live session
checks these signals once a second. Playback device metadata alone cannot make the
coordinator stop: a definitely stalled track or an output/converter error still produces the
existing source warning; if both tracks stop, Murmur preserves usable audio as a draft.

The fixture does not open a microphone or tap and does not publish a claim about real calls,
device handoffs, echo cancellation, seamless reconnection, or transcript alignment after a
callback gap.

## Physical release checks

Use two devices in separate rooms or use headphones on the remote device to avoid a feedback
loop. Label each endpoint A (Murmur's Mac) or B. Each endpoint reads unique short prompts
(e.g. "alpha one" and "bravo one") in alternating 5-second slots. Include 10 seconds of mutual
silence and read another phrase afterwards. Capture before/after every route change: note the
time and actual input/output names from macOS Sound settings, not just the selected call app.
Record macOS build, Murmur commit, conferencing app/version, route and result for each row.

| Case | Procedure | Observe at the two endpoints and in Murmur |
| --- | --- | --- |
| Meet / wired headphones | Use wired headphones and a stationary input. Read alternating phrases, then insert the silent interval. | Recording continues through silence. Confirm both source labels, final timestamps and no missing phrases. |
| Zoom / wired headphones | Repeat the same calls and timing in Zoom. | Compare against Meet with the same route. Waiting quietly must not be interpreted as loss where callbacks continue. |
| Meet / built-in speakers | Repeat at a moderate fixed volume with built-in mic and speakers. | Count duplicate B phrases in the microphone and Mac output tracks. A duplicate is expected if speakers reach the mic; do not claim echo suppression. |
| Zoom / built-in speakers | Repeat the built-in-speaker case in Zoom. | Separate the conferencing app's own echo behavior from Murmur's two tracks. |
| Bluetooth output switch | Hold the Mac microphone selection fixed; switch output to Bluetooth and back during the call. | Log whether valid captions/meters and both final tracks persist or a source warning appears. Keep working audio from the unaffected source; no silent reset or unexpected normal completion. |
| Bluetooth input disconnect | Use headset microphone, disconnect mid-sentence, then reconnect. Change one route at a time. | Confirm the lost-source warning and kept Mac-output prefix. Record whether the original stream resumes; reconnect is not guaranteed. Repeat with available alternative hardware. |
| Both sources fail | In an isolated call, remove the active input and output routes where hardware and drivers allow it; do not cut the app process. | Confirm no successful-looking completed record, and that a usable prefix is recoverable as a draft. If macOS silently falls back to another route, label the case unexercised. |
| Screen/window share | In Meet and Zoom, test window share, full-screen share and a second display if present. With the timer/edge branch installed, switch apps then return from the edge. | Verify content at B, not only in A's own preview. No old transcript, meeting title, or memo should be revealed by the return control. Tab preservation and edge placement are separate UI checks. |
| Foreground dictation | During a live call, deliberately trigger the ordinary dictation hotkey on a blank document. | Log whether it is blocked without interrupting Meetings. Do not treat simultaneous dictation as supported. |

Mark each row Pass, Fail, or Unexercised; a matrix is not evidence that a row was run. Retain
only timings, counts, versions and observations, never actual transcripts or audio exports.
