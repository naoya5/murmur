# Manual site styles for History

Use the same dictation in two places where the writing style differs. For example, save
`chat.example.com` as Casual and `docs.example.com` as Polished. A preset is a label you
choose, not evidence that a site is open. No change to normal dictation or its delivery.

1. In Settings > Privacy, turn on History reformatting. Under Manual site styles enter a
   hostname, select the style and press Add profile. Only this explicit action saves it.
2. Open a retained dictation in History and choose its reformat preview. In the style
   picker choose **Manual site: chat.example.com**. Compare the source and the result.
   Switch to the docs preset and compare punctuation. Nothing is pasted as you switch.
3. To use the result, press Copy. Switch to the intended destination yourself and paste.
   The site is not stored on the history row and cannot be recovered from it later.
4. To forget a host, open Settings > Privacy and remove it. You can also remove hosts
   after turning History reformatting off. To change its style, remove it and add it again.

## Boundaries

- Presets are explicit local settings, not browsing history. Store at most 16 ASCII
  hostnames. Do not supply full URLs, paths, ports, credentials, or wildcards.
- The feature does not read tabs (normal or private), URLs, window titles, page text,
  fields, pasteboard contents, Accessibility, or browser history. It neither installs a
  browser extension nor connects to a browser. It cannot tell whether a tab is private.
- This is **not** an automatic rule when dictation starts or stops. An application bundle
  ID cannot establish the URL, private browsing state or a stable input field. This
  implementation never authorizes capture, automatic copy, paste or send to any site.
  The original History preview's explicit copy rechecks Secure Input and the underlying
  history row, retention, consent and preset. Paste the copied text only where intended.
- The normal history retention policy still applies; no extra transcript, site-to-history
  association, remote telemetry, or browser permission is added.

## Manual acceptance (scratch profile, synthetic speech only)

Register the two examples, choose them on the same English or Japanese test dictation,
and compare the visible output. Switch to another browser tab before returning to Murmur:
nothing should be inserted, and no suggestion should change. Try a URL with a path:
nothing should be saved. Remove a preset and check it no longer appears. Turn History
reformatting off and confirm the action disappears while removing saved labels remains
possible. No actual browsing or microphone access is required if a test dictation exists.
