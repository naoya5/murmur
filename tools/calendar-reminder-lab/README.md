# Calendar reminders: opt-in policy lab

This is a runnable **synthetic experiment**, not a setting in the installed app. Run
`bash tools/calendar-reminder-lab/run.sh` from the repository root. Only a Rust toolchain
is needed. It prints a fixed walkthrough, runs optimized tests, and deletes its temporary
binaries. It does not load EventKit or Notification Center, open a calendar or a microphone,
request permissions, or read Murmur's database.

## Try the flow

1. Off: even if Calendar access was already granted to the app, the lab makes zero status
   or event queries. Think of a future **Connect Calendar** button, not a launch-time prompt.
2. The fixture simulates the user selecting a specific calendar. An accepted, timed meeting
   within five minutes makes a single generic suggestion appear. A declined and an unanswered
   invite produce none; repeated polls do not create more banners. No background notifications
   are scheduled. The only preview copy is "Open Murmur to review a suggestion."
3. The private picker offers a time, not a title. The demo simulates the user explicitly choosing
   that suggestion and an existing synthetic meeting. It checks the grant and fetches the
   candidate again and verifies the selected meeting still exists at its selected revision before
   returning an in-memory association. This cannot start recording,
   join a call, send an invitation, or publish a link. Recording would still require the
   existing, separate manual action and participant consent.
4. Revocation clears the selection and invalidates all choices. Re-grant alone does not opt
   back in. Disconnecting or switching calendars withdraws any visible generic notice.

## Boundary and tradeoffs

- [Hex v3.9.1 CalendarSettings](https://github.com/anomalyco/hex/blob/v3.9.1/src/app_settings/meetings.rs)
  provides explicit connection, a calendar exclusion list, and reminder lead times. This study
  uses a **positive selection** instead: new calendars cannot become sources automatically.
  The fixed five-minute window (plus 30 seconds of late polling) keeps the proof simple.
- Modern macOS [requires full event access to read](https://developer.apple.com/documentation/eventkit/accessing-the-event-store).
  Write-only is not read access. EventKit's system grant is broader than our intended read use;
  it is not a per-calendar or read-only system permission. A production opt-in would need to
  explain this before a request. Runtime reads must use a
  [bounded predicate with concrete selected calendars](https://developer.apple.com/documentation/eventkit/ekeventstore/predicateforevents(withstart:end:calendars:)),
  never nil to mean all. Calendar selection itself and UI for system permission are **not**
  implemented here. No usage description or entitlement was added to Murmur.
- The adapter port accepts only a bounded window, explicit selected calendars, opaque local
  occurrence handles, start/end UTC instants, confirmation and the user's attendance state.
  No title, URL, notes, names, addresses, or invite roster can reach the policy, notice or logs.
  A real adapter must be able to determine self attendance and stable occurrence identity
  without harvesting invitees or reading content; if it cannot, suppress that event. All-day,
  cancelled, tentative and non-meeting items must map to ineligible.
- Conflicting duplicate responses are suppressed. The same stable series at another UTC start
  is a different occurrence, including a repeated local hour during fall-back. A same-start
  collision with unrelated eligible meetings is ambiguous without titles: the lab offers neither.
  Within a selection session, clock rollback withdraws suggestions until the absolute time
  catches up; explicit reselection starts a new session. No heuristic matching by title or URL. The privacy-first picker thus intentionally misses some meetings.
- Unknown/restricted/denied/write-only access disconnects; unavailable or incomplete sources
  remove stale choices while retaining opt-in. No remote fetch or guessed offline data. The demo
  has no caches across launches and persists no association; a real product would need retention,
  explicit unlinking and deletion rules before storing one.
- This lab serializes operations and uses a synchronous fixture read. Permission is checked at read
  and after return, old choice handles are never reused within a session, and clicking revalidates
  against a fresh snapshot. A native integration still needs cancellation with a generation check
  for overlapping async fetches and settings/permission changes, a timeout and a bounded adapter
  query (over 128 rows fails closed), change notifications, active-window gating and OS-level cleanup
  of already delivered/pending notifications. Do not wire this directly to a real store.

## Verification boundary

Optimized Rust tests cover the off switch, re-grant, pre/post-read checks, unavailable/stale
snapshots, conflicting responses, duplicate/recurring events, time-zone equivalence, DST,
out-of-scope rows, exact time limits, ambiguous or expired choices, repeat clicks, meeting deletion/revision changes, and clock rollback.
There has been no real invitation, Calendar prompt, notification delivery, meeting link or
device recording in this experiment. Real-device testing with a dedicated test calendar and the
owner's consent is a separate decision, not a consequence of running the lab.
