# Ordinary dictation during a muted meeting

This change depends on the acknowledged microphone close and segmented timeline
of the microphone mute branch, and the dictation owner-lifetime fix (#39).
It does not automatically mute or resume a meeting, open an additional input
stream, request new permissions, or change the existing output/paste policy.

## User flow

1. Start a meeting; both sources record and ordinary dictation remains unavailable.
2. Mute the meeting microphone and wait for the acknowledged mute status.
   Mac/system audio keeps recording; the normal or alternate dictation hotkey
   is now available. Translation, annotation, enrollment and a second meeting remain blocked.
3. Dictate as usual. The meeting microphone remains closed; no mic samples
   from dictation are written into that meeting track.
4. Resume manually once dictation is finished. The resume action is unavailable
   while dictation still owns the lease, including its opening/closing work.
   There is no deferred reopen after a rejected resume.

This is local microphone exclusion, not a confidentiality guarantee against
other devices: the call microphone is unaffected, and Mac/system audio can
contain playback, remote echo, or dictation sounds. The meeting timeline
continues, including the muted interval. The existing live-caption limit
after a microphone change still applies.

## Ownership and failures

The meeting keeps a primary reservation, with an ordinary-dictation-only
borrow enabled atomically after its mic owner has acknowledged physical close
and the checkpoint has been written. A resume first disables the borrow
atomically and succeeds only without a live borrower. A successful close with
an unusable checkpoint does not enable a borrow. Stop or disable revokes
admission but never releases an already-active borrower. A pending, stale,
timed-out or cancelled dictation keeps the device lease until its owner
actually exits. No UI snapshot is authoritative for transfer.

## Tests

- Arbitration: all other feature attempts refused; resume/dictation race;
  owner clone retained during a cancelled/blocked close; stop during a loan
  leaves its physical ownership in force.
- Synthetic native recorder WAV and two meeting tracks: excluded sentinel
  from the microphone track, intact Mac samples, preserved segment offsets,
  explicit resume only.
- Rune headless English/Japanese: active borrower state, resume unavailable,
  privacy notice and minimum window layout.

Real hardware acceptance remains separate: explicitly authorize a synthetic
or voluntary two-source session on Mac; verify mute close, dictation from
normal and alternate hotkeys, stop/disable and route change during dictation,
resume after release, exact transcript/source alignment and no local mic
dictation samples in the recovered meeting files. Do not test on private calls.
