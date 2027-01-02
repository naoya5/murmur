# Focused spelling review: synthetic benchmark and optional PNG lab

**Decision: do not enable live capture or automatic rewriting.** The lab in
[Hex v3.9.1](https://github.com/anomalyco/hex/releases/tag/v3.9.1) uses local OCR
of the focused window as dictation context. Here we test a narrower question:
can Apple Vision, without another speech/language model, suggest a spelling that
is already in a local dictionary? A screen with a plausible but unrelated term
still produced a false suggestion.

The original `run.sh` is a standalone synthetic benchmark. Neither Swift program is linked into
Murmur, installed, or enabled. The benchmark has no screen, AX, clipboard,
microphone, TCC, network, file-image or database adapter. The benchmark does not
open a window, request permissions or load a user dictionary. CoreText draws
only the fixed samples in memory. No pixels, recognized lines, or fixture spans
are written by the probe; only aggregate numbers and test failure locations are
printed. This is not a secure memory-erasure or OS-level retention guarantee.

## 手元で試す: 表記確認ラボ（Mac、製品には未搭載）

```sh
experiments/focused-ocr/review.sh
```

1. 「製品名: SwiftUI」などの例を選ぶと、1枚のテスト画像と変更されない原文が表示されます。まだOCRは動きません。
2. 「この画像だけOCR」でApple Visionがこの1枚をローカルで照合します。原文に対応する小さな固定辞書の候補1件に絞れる場合だけ候補を表示します。OCRが見つけた自由文は使いません。
3. 「候補を試す」はこのウィンドウのプレビューに選択結果を出すだけです。発話原文、録音、クリップボード、他のアプリは変更しません。「誤候補」の例では、最後という意味の「ラスト」に `Rust` が提示されても「原文を残す」を選べます。
4. 任意: 秘密情報を含まない小さなテスト用静止PNGを自分で切り抜いて用意し、**先に例（読みと固定辞書）を選んで**「手元のPNGを選ぶ…」。ローカルファイル、960×144px以内、1MiB以内、1フレームに限定。バイト数・画像寸法の上限はImageIO/Visionの内部メモリ使用量を保証しません。不明な送信元のPNGは使用しないでください。ファイル選択だけではOCRせず、読取ボタンを押した時の表示画像を使います。
5. 「画像と結果を消す」、アプリ切り替え、終了でラボのプレビューは消えます。処理中に消したり画像を替えたりしても完了結果は復活しません。実行中のVisionが終了するまで元画像がメモリに残ること、macOSのファイル選択パネルが直前のディレクトリを覚える可能性はあります。

テスト: `experiments/focused-ocr/review.sh --self-test` は画面を表示せず、合成PNGのデコード、テスト用一時ファイルのサイズ・形式・リンク拒否、実Vision、非表示AppKitコントロールと採否の状態遷移を検証します。ラボには画面取得・外部アプリの入力欄検査・辞書の自動読み込み・共有・録音・クリップボード・永続化機能はありません。

## Product: local dictionary lookup, not OCR

In **Screen annotations → review before sharing**, select the card, then **Check dictionary spellings**. This optional action compares only the displayed spoken caption with the Japanese/both-language dictionary captured for the current review. It does not inspect the frame, an external field, or the clipboard. Select a term to copy **only that word** or dismiss the list. Copying the original caption still yields the original caption. Switching cards, closing, expiry, session invalidation or permission loss clears the review. Nothing changes the saved bundle or inserts text into another app. No global dictation setting was added.

Examples concern exact, complete katakana readings of short technical spellings in the Japanese dictionary. No displayed suggestions for unsuitable text, out-of-bounds input, or an excessive candidate set. A dictionary match is not evidence that the speaker meant a particular word.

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
