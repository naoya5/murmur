# AGENTS.md

The working guide for coding agents (Codex, Claude Code and others) and for human contributors.
`CLAUDE.md` imports this file, so both tools read the same rules. Start with
[`docs/ARCHITECTURE.md`](docs/ARCHITECTURE.md), then the source of truth for the area you change.

## What Murmur is

Murmur is local, private speech-to-text for macOS on Apple silicon. The user presses a hotkey,
speaks, and presses it again; the text is pasted at the cursor. Speech recognition (speech.cpp on
Metal) and the optional language-model steps (llama.cpp in a sidecar process) run on the Mac.
Audio and text never leave it.

Stack: Rust (edition 2024) throughout, and [Rune](https://github.com/anomalyco/rune) for the three
windows (the main window, the recording pill, the annotation overlay). No WebView, no JavaScript,
no Node. The design is ports and adapters: a pure core crate holds the rules, one adapter per SDK
or OS API does the I/O, and a shell crate draws it.

## Repository map

| Path | What |
|---|---|
| `crates/murmur-core` | The pure core: session state machine, settings, model catalog, text rules, metrics, refine and annotation rules. |
| `crates/speech-sys` | FFI to [speech.cpp](https://github.com/nyosegawa/speech.cpp) (git submodule, pinned to a commit of the fork [naoya5/speech.cpp](https://github.com/naoya5/speech.cpp); `docs/ARCHITECTURE.md` says why). |
| `crates/murmur-llm` | The LLM sidecar: llama.cpp behind JSON Lines on stdin and stdout. A separate Cargo workspace. |
| `crates/murmur-runtime` | The backend runtime: adapters, controller, inference thread, history, settings, annotations. No UI toolkit: the shell drives it through `host.rs`. |
| `crates/murmur-app` | The Rune shell: assembly, the main window and its views, the recording pill, the annotation overlay, the menu bar tray, the login item and the updater. Its `assets/` holds the bundle icon, the entitlements and the tray image. |
| `scripts/` | `check.sh`, `guardrails.sh`, `build-sidecar.sh`, `bundle-macos.sh`, `e2e.sh`, `make-signing-cert.sh`. |
| `tests/fixtures/` | The WAV files `scripts/e2e.sh` plays as the microphone. |
| `docs/` | `ARCHITECTURE.md`. |
| `.agents/skills/` | Agent skills. `.claude/skills` links here, so Codex and Claude Code share them. |

## Commands

```sh
git submodule update --init --recursive   # speech.cpp, once after cloning
bash scripts/check.sh                     # everything CI runs; must pass before a change is done
cargo run -p murmur-app                   # run the shell from source
cargo test -p murmur-core                 # the core alone, fast
bash scripts/build-sidecar.sh             # build and stage the LLM sidecar (llama.cpp, minutes)
bash scripts/bundle-macos.sh --dmg        # a signed .app, .dmg and updater tarball
bash scripts/check.sh --sidecar           # also check crates/murmur-llm (its own workspace)
```

Cleanup and Translation need the sidecar, and an unbundled `cargo run -p murmur-app` has none
beside its executable: turn those features on in a bundle from `scripts/bundle-macos.sh`.

Tests that need models (not downloaded by any test):

```sh
MURMUR_TEST_MODELS=~/.murmur-dev-models cargo test --workspace with_models -- --ignored --test-threads=1
MURMUR_TEST_MODELS=~/.murmur-dev-models bash scripts/e2e.sh                # end to end in the debug app
MURMUR_TEST_MODELS=~/.murmur-dev-models bash scripts/e2e.sh annotations    # the annotation group
```

`CONTRIBUTING.md` explains how to fill `~/.murmur-dev-models`.

In dev, macOS attaches the microphone and accessibility permissions to the terminal that runs
`cargo run -p murmur-app`, not to Murmur. The E2E script runs the debug app on a scratch data
directory (`MURMUR_DATA_DIR`), so the user's own history and settings stay untouched.

## Guardrails

Every change keeps these. `scripts/guardrails.sh` and the workspace clippy lints enforce the
ones marked as checked; review covers the rest.

| Id | Rule | Checked by |
|---|---|---|
| G1 | `crates/murmur-core` is pure: no Tauri, no Rune, no file or network I/O, no OS APIs or SDKs. `crates/murmur-runtime` holds the OS work and must stay free of `tauri`, `wry`, `tao` and `rune`. | `guardrails.sh` |
| G2 | An SDK is used from one adapter file only (`speech_sys` -> `crates/murmur-runtime/src/adapters/engine.rs`). | `guardrails.sh` |
| G3 | A new setting is a new `SettingKey` plus an arm in `settings_apply.rs` (exhaustive match, no `_`). | compiler |
| G5 | Every wait has a timeout. | review, state machine tests |
| G6 | No `unwrap`, `expect`, `panic!`, `todo!` or `unimplemented!` in production code. Tests may use them. | clippy |
| G7 | Never log or `Debug`-print transcript text. Use the redacting types. | review |
| G8 | Check a permission right before use, through `crates/murmur-runtime/src/platform/macos.rs`. | review |
| G9 | Nothing slow runs before the paste. History, stats and cleanup run after delivery. | review, latency log |
| G10 | A source-of-truth file starts with `//! SOT:` plus What / Why / Where. | `guardrails.sh` |
| G11 | Network only in `crates/murmur-runtime/src/adapters/models.rs` and `crates/murmur-app/src/updater.rs`. No telemetry. | `guardrails.sh` |
| G12 | `bash scripts/check.sh` passes before a change is done. Fix any failing lint or test you see, even if unrelated. | `scripts/check.sh` |
| G13 | A feature is done only when it works end to end in the app on macOS hardware. Say exactly what was and was not verified. | review |

G4 (the generated IPC bindings under `src/ipc/`) was retired with the Tauri shell: the shell and
the runtime are one Rust process, so there is nothing to generate. The ids stay as they were, so
older reviews and notes still line up.

## Sources of truth

```sh
rg "SOT:"    # every source of truth with its What / Why / Where
```

| Area | File |
|---|---|
| Session state machine | `crates/murmur-core/src/session.rs` |
| Settings | `crates/murmur-core/src/settings.rs` |
| Models | `crates/murmur-core/src/catalog.rs` |
| Text rules | `crates/murmur-core/src/text.rs` |
| Cleanup and translation rules | `crates/murmur-core/src/refine.rs` |
| Sidecar protocol | `crates/murmur-llm/src/main.rs` |
| Runtime ports (host, windows, tray, login item) | `crates/murmur-runtime/src/host.rs` |
| Recognition plan | `crates/murmur-core/src/pipeline.rs` |
| Metrics | `crates/murmur-core/src/metrics.rs` |
| Annotations | `crates/murmur-core/src/annotations.rs` |
| Updates (release endpoint, minisign public key, install) | `crates/murmur-app/src/updater.rs` |
| Database schema | `crates/murmur-runtime/src/adapters/store.rs` |
| UI strings (English and Japanese) | `crates/murmur-app/src/i18n.rs` |
| Design tokens | `crates/murmur-app/src/theme.rs` |
| Rune app shell | `crates/murmur-app/src/lib.rs` |
| App version | `Cargo.toml` (`[workspace.package].version`) |

Use the source of truth; do not copy its values into other files.

## Conventions

- English in code, comments, docs and commit messages. `README.ja.md` is the one Japanese page.
- Never use the em dash (U+2014); write a plain `-`. `guardrails.sh` rejects it in every file.
- Never hand-edit generated files: lockfiles.
- UI text goes in `crates/murmur-app/src/i18n.rs`, in English and Japanese. Colours, spacing and
  type come from the tokens in `crates/murmur-app/src/theme.rs`.
- Commits follow Conventional Commits (`feat(scope): ...`, `fix`, `perf`, `refactor`, `test`,
  `docs`, `chore`, `ci`). A body may add `intent(scope): ...`, `decision(scope): ...`,
  `constraint(scope): ...` and `learned(scope): ...` lines that record why.
- New user-facing features are opt-in experiments, off by default. While one is off, nothing of
  it runs: no hotkey, no process, no model, no folder. A new feature needs the maintainer's
  approval before work starts.
- Never commit secrets, keys, `.p12` files, personal data, recordings or transcripts.
- Never run a scaffolding generator in the repository root, and never delete `docs/`.

## Local-only files

The maintainer keeps planning notes, work tickets, internal reviews and investigation logs next to
the code. They are listed in the local-only section of `.gitignore`. Read and update them when
they exist, but never commit them, never `git add -f` them, and never copy their content into
tracked files.

## Skills

| Skill | Use |
|---|---|
| [`murmur-release`](.agents/skills/murmur-release/SKILL.md) | Cut, sign and publish a version from the PRs merged since the last tag. Maintainer only. |
