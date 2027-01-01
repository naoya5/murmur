# Focused OCR: a fixture-only feasibility check

**Decision: do not enable live capture or automatic rewriting.** The lab in
[Hex v3.9.1](https://github.com/anomalyco/hex/releases/tag/v3.9.1) uses local OCR
of the focused window as dictation context. Here we test a narrower question:
can Apple Vision, without another speech/language model, suggest a spelling that
is already in a local dictionary? A screen with a plausible but unrelated term
still produced a false suggestion.

This directory builds a standalone, synthetic benchmark. Nothing is linked into
Murmur, installed, or enabled. It has no command-line inputs, screen, AX, clipboard,
microphone, TCC, network, file-image or database adapter. The experiment does not
open a window, request permissions or load a user dictionary. CoreText draws
only the fixed samples in memory. No pixels, recognized lines, or fixture spans
are written by the probe; only aggregate numbers and test failure locations are
printed. This is not a secure memory-erasure or OS-level retention guarantee.

## Run

On an Apple silicon Mac with Xcode command-line tools and Vision:

```sh
experiments/focused-ocr/run.sh
```

The script builds with `swiftc -O -warnings-as-errors` in a temporary directory,
runs the probe with a 120-second wall-clock cap and removes the executable.
Normal Murmur builds and release packaging are unchanged. On Apple silicon
macOS, the existing `scripts/check.sh` test entry point also runs this fixture
(including hosted workspace CI). The independent sidecar check is unchanged.

## What is being tested?

- A single explicit invocation may consume a grant for one opted-in window.
  Unknown focus/Secure Input state, active Secure Input, password or unclassified
  fields are denied. Match process instance and PID, window, field and a monotonic
  focus/consent epoch before capture, on the attributed frame, after capture and
  before returning a suggestion. This is a **simulated** trustworthy source, not
  an OS assertion. Expiration, errors or attempted reuse do not grant a second read.
- Recognize a single generated 920 x 96 strip, not a display. Limit accepted image
  dimensions to 960 x 144, results to four lines, each accepted line to 256 UTF-8
  bytes, and accept only whitespace-delimited whole dictionary spellings from
  high-confidence candidates. No arbitrary OCR text is provided to ASR or an LLM.
- Only a complete katakana span (at most 128 bytes) with an exact dictionary
  reading and one matching visible spelling gets a **review suggestion**. Partial
  terms, already typed identifiers and ambiguous spellings are left alone. Unknown
  readings and sets of over eight candidate spellings skip capture altogether.
  Only spellings for the current reading are passed to the OCR filter. There
  is no automatic replacement or insertion. Dictionary entries and the bounds
  of the candidate span are fixture inputs, not inferred from real audio.
- The 85 policy assertions exercise a spent grant, active/unknown Secure Input,
  password/unknown fields, expiry during OCR, mismatched frame provenance,
  process/window/field switches, consent revocation and leave-and-return epochs
  at different points in the request. They do not test macOS permission behavior.

## A/B: exact spelling, not speech-recognition accuracy

18 different generated cases (8 requesting a spelling change, 10 that should
keep their original) were each scored three times in identical order. A uses
the authored post-ASR span unchanged. B compares the result **if every
suggestion were accepted**, or the original when none was offered. `intended`
is used only for scoring after the request. Repeats test reproducibility, not
independent evidence. A/B share identical spans; no real audio, full sentences,
capture time, user feedback or model inference is represented.

| Release fixture on Apple M4, macOS 26.5.2, Swift 6.3.3 | A: no OCR | B: Vision + dictionary |
| --- | ---: | ---: |
| Exact across 18 distinct spans, per pass | 10/18 | 15/18 |
| Changed a wrong span to right / right to wrong, per pass | 0 / 0 | 6 / 1 |
| Warm p50 time (54 scored trials) | <0.001 ms | 31.13 ms |
| Warm p95 time | not reported | 46.89 ms |
| First standalone OCR request (process cold, not OS cold) | n/a | 188.87 ms |

A times an equality score with no work, not an ASR latency baseline. B includes the
gate plus Vision and ranking for eligible spans on already-rendered pixels. Synthetic rows include
mixed Japanese/ASCII, product names, an already-correct identifier, a URL,
a lookalike identifier and an ambiguous spelling pair. Three repeats gave
30/54 exact vs 45/54, with 21 suggestions, 18 helpful and 3 harmful. For example,
a visible `Rust` cannot distinguish a spoken programming-language name from
the Japanese word meaning "last". Timings and OCR availability/results can vary
by OS, SDK, image and host load. These numbers are not a production benchmark.

## What would block a real integration?

The current [frontmost adapter](../../crates/murmur-runtime/src/adapters/frontmost.rs)
remembers an app/AX element for focus restoration. It does not attest that an
ordinary non-secret field produced a particular window frame. The existing
[annotation capture](../../crates/murmur-runtime/src/adapters/screen.rs) selects
a display, not a consent-bound field crop. A known PID, Screen Recording consent,
Secure Input being off, or the same AX role before and after are not proof that
a captured region contains no private text. Polls can miss an A -> B -> A switch;
even an ordinary window can contain other apps' content or adjacent passwords.

There is deliberately **no implementation of a live provider**. Any future experiment
with actual data would need separate explicit permission, a bounded user-selected
non-sensitive region and trustworthy frame-to-focus provenance, including
in-flight switches and concurrent sensitive fields. No evidence here establishes
that macOS can guarantee all of that across arbitrary apps. If classification,
region safety, event continuity or identity cannot be established, return no
hint and do not capture. Don't substitute display capture, an AX text dump,
or a permissive "best effort" fallback. Even with authorization, benchmark real
Japanese dictation/false suggestions and an end-to-end latency budget separately.
