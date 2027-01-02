# Site-scoped output profiles: policy lab, not an app feature

Can a speaker choose Polished for one enrolled site and Casual for another, without inferring a mode from the page or delivering text to the wrong tab? This test-only lab models the **decision**, not a browser connection. It reuses Murmur's real three dictation styles. No settings, runtime, app UI, permissions, or existing application rules change. No extension or OS APIs, network, storage, clipboard or paste. All browser observations come from in-memory fixtures.

Run on the same pinned tree:

```sh
cargo test -p murmur-core --test site_profiles_lab
cargo clippy -p murmur-core --test site_profiles_lab -- -D warnings
```

`cargo test --workspace` runs this target in the standard macOS CI. A regular app build does not link it.

## Decision boundary

1. Off by default. Only the user's explicit list of exact ASCII DNS hostnames is remembered, in memory. The lab is restricted to a **verified stable Google Chrome** identity. A manual dictation mode or an empty list skips **all** browser probes. Reject invalid/duplicate rules and clear any previous candidate.
2. Ask the fixture for the focused surface: granted permission, known regular tab, Secure Input OFF, a known nonsecret editable field, complete opaque identity. If any fact is missing/unsafe, do not ask for a hostname. App-name guesses or an address-bar string are not evidence.
3. The browser-side contract provides just the parsed committed authority (HTTPS, default/443, hostname), independent proof that URL userinfo is absent, and the target it describes. Missing/false proof is rejected: a parsed hostname on its own cannot establish absence of credentials. The adapter must atomically ensure current eligibility and target before acquiring even a hostname. If they changed, return no observation and perform zero hostname reads; post-read revalidation alone cannot prevent that read. Compare whole DNS labels case-insensitively, allowing a single terminal root dot. Never parse a URL or accept wildcards, credentials, IPs, Unicode, punycode, paths, ports other than 443, queries or fragments. No automatic inheritance by subdomains. Re-read the safe surface after the probe to discard stale results.
4. Hold the enrolled rule index and the opaque target: browser process instance, window, tab, document, editable field, and continuous focus/permission generation. No observed site string, text, recording, or URL lives in the recording ticket.
5. At completion, re-read the context, with the same restrictions. If still the same target and rule, return the **chosen style for preview only**. If focus, document, field, grant or authority changed, discard site formatting and require a separate, deliberate manual copy of the original in a safe UI. The lab does not copy anything. Stale/revoked/replaced tickets return no result and cannot consume a later recording.

## What is actually tested

| Synthetic observation | At start | At finish |
|---|---|---|
| Stable normal Chrome, committed `Docs.Example.Test.`, enrolled `docs.example.test` | Match | Polished preview |
| Unregistered host, subdomain, lookalike suffix, non-HTTPS or other port | No site override | No promotion |
| Private/unknown tab, secure/unknown input, missing/denied permission, unknown identity | No hostname read | No site formatting |
| A different tab, window, document, editable field, process or away-and-back generation | Old target invalid | Original for deliberate copy, no new hostname read |
| A different enrolled site under a faulty unchanged target identity | Do not switch styles mid-capture | Original for deliberate copy |
| User revokes/re-enrols or replaces rule list; stale/foreign ticket arrives | Candidate invalid | No result or new probe |

## Why not enable it yet?

The existing native capture path in `crates/murmur-runtime/src/controller.rs` snapshots an app bundle/PID. It cannot prove a browser's tab privacy, document and editable target or uninterrupted continuity; two different tabs share the same app PID. **The gate is synthetic**, not an assertion that focused browser context can actually be acquired safely. No real browser/extension, Accessibility data, live tab, user content, OS permission prompt or signed bundle was exercised. This does not improve speech recognition or run formatting itself.

Chrome's [tabs API](https://developer.chrome.com/docs/extensions/reference/api/tabs) documents tab identity and incognito state, but sensitive URL properties need permission. [activeTab](https://developer.chrome.com/docs/extensions/develop/concepts/activeTab) is temporary access after a user gesture; a global Mac dictation shortcut alone is not evidence of such a grant. Neither source proves native focused-field identity or that the checks are atomic with delivery. Do not request broad tabs access or infer normal browsing from an empty private indicator. No adapter is proposed for deployment here.

**Recommendation:** keep the decision engine in Labs. Before a product PR, a disposable, explicitly granted test profile must prove authenticated browser/session identity, private/unknown refusal, minimal authority-only transport, revocation and ABA transitions including same-origin history changes, focused-field security, and native focus continuity. Unknown means unchanged app behavior at start or manual-only after a matched start. No real page data or permission is needed to run this PR.
