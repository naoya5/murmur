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

## Second iteration: delayed receipts and visual walkthrough

`coordinator.rs` adds a second, serial fake-platform layer without replacing the original
policy. Give it an explicit selection, then begin a refresh. A single-use ticket authorizes
a read of the selected calendar handles within the narrow UTC interval. The fixture may finish
that read later. The coordinator checks the ticket again, including a five-second deadline in
both absolute seconds and simulated monotonic ticks, plus a session high-water fence at query
begin, actual read, and publication. Rewound clocks refuse new reads and old receipts cannot
advance the fence. Store changes, selection changes,
revocation, unavailable access, disconnect, and overlapping reads invalidate old work.
The original policy still filters every returned row and checks duplicate/conflicting responses.

Only the newest generic notice has a usable action. Tapping it starts a fresh scoped lookup;
there is no recording or event deep link action. The private picker does not expose choices
while that lookup is pending. Explicit association triggers another fresh lookup and validates
the pinned existing meeting ID/revision before creating the temporary Link. The two-phase
fixture adds nine tests: pre-read invalidation, reverse/duplicate completion and notification
actions, deadline and clock fences, capability gating, scoped receipts, stale meeting selection,
and revocation/deletion/decline while associating. These tests operate exclusively on fake
status observations, fake rows, and a fake meeting registry. The tokens are process-local;
a real delivery system cannot reuse them across restarts.

Build a standalone Japanese click-through with:

```sh
bash tools/calendar-reminder-lab/build-preview.sh /tmp/calendar-preview.html
```

The HTML is a mock UI, not an app window. Its scene outcomes and aggregate counters come from
the compiled Rust fixture (`demo --walkthrough`), so it can replay observed results without a
second policy implementation in JavaScript. The fixed illustrative labels and times are
synthetic. It shows the usual connection/selection/notification/picker/association flow,
permission revocation during a pending read, an unavailable store, and a changed event store.
The HTML runs offline, has no external assets, and writes no data.

### Native adapter feasibility (not an integration decision)

- Apple's [TN3153](https://developer.apple.com/documentation/technotes/tn3153-adopting-api-changes-for-eventkit-in-ios-macos-and-watchos)
  covers the access-level change in macOS 14. An eventual adapter must explicitly distinguish
  full event access from write-only or any unknown authorization. A status check is not a grant;
  even a pre-existing full grant must leave application selection off. Use an explicitly
  selected calendar predicate. Do not instantiate a store or enumerate calendars while off.
- [EKEventStoreChanged](https://developer.apple.com/documentation/eventkit/ekeventstorechangednotification)
  invalidates previously fetched objects. A real observer must discard its cached objects, fence
  pending reads on its serial executor and freshly check permission on both sides of the
  EventKit operation. This lab assumes trustworthy status/change signals delivered to that
  executor; it does not demonstrate timely delivery or an atomic OS-level revocation fence.
  No guarantee that a disconnected account cannot expose cached data follows from the
  synchronous API. If freshness or scope cannot be established, return no candidate.
- [isCurrentUser](https://developer.apple.com/documentation/eventkit/ekparticipant/iscurrentuser)
  describes the participant that represents the owner of the account, not arbitrary attendees.
  [Event status](https://developer.apple.com/documentation/eventkit/ekevent/status) alone does not
  establish the user's RSVP or prove that an item is a meeting. A full EventKit object can
  contain much more data than this experiment needs. Do not harvest an invite roster, use titles
  or URLs to classify events, or guess attendance. If self attendance and eligibility cannot be
  established through a suitably narrow interface, suppress the event instead of broadening
  collection; this may severely limit useful coverage.
- [eventIdentifier](https://developer.apple.com/documentation/eventkit/ekevent/eventidentifier)
  and [occurrenceDate](https://developer.apple.com/documentation/eventkit/ekevent/occurrencedate)
  are different notions of identity. The latter describes the original recurring occurrence
  even if a detached occurrence moves. Our fake series handles and current absolute start are
  not proof of a stable native identity across store synchronization or rescheduling. A first
  native design should refuse unresolved identities rather than silently associating by time.
  Edited/deleted/recreated meeting records need non-reused incarnations and revision fencing.
- Prefer a replaceable in-app or menu-bar suggestion before considering system notifications.
  A generic banner may still expose the timing/existence of a private event. The
  [pending notification removal API](https://developer.apple.com/documentation/usernotifications/unusernotificationcenter/removependingnotificationrequests%28withidentifiers%3A%29)
  is asynchronous. Delivered banners, mirrored devices, and previously seen previews cannot be
  made unseen. This lab's single in-process notice is not a guarantee of OS notification cleanup.
  No delayed notification is scheduled, and no native notification action is registered.

**Recommendation:** Keep this in the lab. The synthesized interaction is plausible, but real
provider freshness, permission-change races, privacy-preserving attendance/meeting classification,
and stable recurring identity are unresolved. Start with an owner-approved dedicated synthetic
test calendar only if those design gates are resolved; no permission prompt or new entitlement
is justified just to view the prototype.

## Native QA candidate

The original Rust lab above is unchanged in scope. A separate **macOS 26+ test
app**, not a Murmur setting, now runs its actual Rust coordinator with either a
synthetic source or an explicitly opted-in, one-calendar EventKit adapter.
[Native QA build and acceptance steps (日本語)](native/README.md).
