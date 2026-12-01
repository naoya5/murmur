# Contributing to Murmur

Thank you for helping. This guide covers how to report problems, set up a development machine, run
the checks, and send a pull request. The rules that every change keeps are in
[AGENTS.md](AGENTS.md); coding agents and people follow the same file.

## Before you start

| You want to | Do this |
|---|---|
| Report a bug | Open an issue with the [bug report form](https://github.com/naoya5/murmur/issues/new/choose). |
| Suggest a feature | Open a feature request first and wait for a reply before you write code. New features ship as opt-in experiments, off by default, and the maintainer decides what goes in. |
| Report a security problem | Do not open a public issue. Follow [SECURITY.md](SECURITY.md). |
| Fix a typo or a small bug | Send a pull request directly. |

Issues and pull requests can be written in English or Japanese.

Never post transcripts, recordings or screen pictures that you do not want to make public. Murmur's
logs contain no transcript text, but read them before you attach them.

## Development setup

Murmur is Rust and Rune, end to end: no Node, no WebView, no TypeScript. One
[Cargo workspace](Cargo.toml) holds the app and the runtime, and `crates/murmur-llm` is a second
workspace for the language-model sidecar.

### Requirements

| Tool | Version | Notes |
|---|---|---|
| macOS | 14 or later, on Apple silicon | |
| Xcode | 26 or later, with the Metal Toolchain | The sidecar's tensor shaders need the macOS 26 SDK. |
| Rust | 1.90 or later | `rust-toolchain.toml` selects stable with rustfmt and clippy. |
| CMake | any recent | speech.cpp and llama.cpp build with CMake. |

### First run

```sh
git clone --recurse-submodules https://github.com/naoya5/murmur.git
cd murmur
brew install cmake
xcrun -sdk macosx metal --version || xcodebuild -downloadComponent MetalToolchain
cargo test -p murmur-core                    # the pure core, seconds
bash scripts/check.sh                        # the gate (see below)
cargo run -p murmur-app                      # run the app
```

The first build compiles speech.cpp and takes several minutes. `cargo run -p murmur-app` gives you
dictation, the tray, the main window and the updater. Cleanup, Translation and a signed bundle need
the sidecar: run `bash scripts/build-sidecar.sh` once (it builds llama.cpp, several more minutes) and
then `bash scripts/bundle-macos.sh --dmg`, which assembles and signs `Murmur.app`.

In development, macOS attaches the microphone and accessibility permissions to the terminal that
runs `cargo run -p murmur-app`, not to the app. Grant them to that terminal.

If you cloned without `--recurse-submodules`, run `git submodule update --init --recursive`. A clone from before
speech.cpp moved to the fork [naoya5/speech.cpp](https://github.com/naoya5/speech.cpp) runs
`git submodule sync --recursive` first, so that the submodule fetches from the fork.

## Checks

```sh
bash scripts/check.sh
```

This is the gate for every change. It runs, in order and stopping at the first failure:

1. `cargo fmt --all --check`
2. `cargo clippy --workspace --all-targets -- -D warnings`
3. `cargo test --workspace`
4. `bash scripts/guardrails.sh` (architecture rules, no em dash, sources of truth)

`cargo test -p murmur-core` is the fast loop while you work on the rules.

The sidecar is its own workspace and its tests build llama.cpp, so they are not in the gate. Run
them when you touch `crates/murmur-llm`:

```sh
bash scripts/check.sh --sidecar
```

If a check fails, fix it, even if your change did not cause it.

## Tests

Unit tests run without models as part of `bash scripts/check.sh`. Tests that need models are
`#[ignore]`d and never download anything. Put the model files in `~/.murmur-dev-models` (or point
`MURMUR_TEST_MODELS` somewhere else):

```text
~/.murmur-dev-models/
  Haas-616M-ja-v1.0-Q8_0.gguf
  parakeet-tdt-0.6B-v3-Q8_0.gguf
  silero-vad-309K-v6.2-F32.gguf
  llm/                              # only for the sidecar's real-model checks
    Qwen3.5-2B-Q4_K_M.gguf
    LFM2-350M-ENJP-MT-Q4_K_M.gguf
```

The easiest way to get them is to download the models in the app, then copy the `.gguf` files from
`~/Library/Application Support/io.github.naoya5.murmur/models/`.

| Test | Command |
|---|---|
| Engine tests | `MURMUR_TEST_MODELS=~/.murmur-dev-models cargo test -p murmur-runtime with_models -- --ignored --test-threads=1` |
| End to end (dictation, `Esc`, undo, crash recovery, long audio) | `MURMUR_TEST_MODELS=~/.murmur-dev-models bash scripts/e2e.sh` |
| End to end, screen annotations | `MURMUR_TEST_MODELS=~/.murmur-dev-models bash scripts/e2e.sh annotations` |
| Sidecar with real models | See [crates/murmur-llm/README.md](crates/murmur-llm/README.md). |

The end-to-end script drives the real debug app. A WAV file plays as the microphone and Unix
signals act as the hotkey, so no voice or key presses are needed. The app runs on a scratch data
folder with automatic paste off. The script saves and restores your text clipboard. The header
of `scripts/e2e.sh` lists every case and option.

The Rune shell does not install those signal handlers yet, so the end-to-end script still expects
the Tauri-era debug shell. Until that lands (G13 in `plan/rune-migration.md`), verify a change by
hand in `cargo run -p murmur-app` or in a bundle, and say in the pull request what you did.

A change to a feature is done only when it works end to end in the app on macOS hardware. In your
pull request, say what you verified in the app and what you did not.

## Code style

- Rust: rustfmt and the workspace clippy lints. Production code never panics: no `unwrap`,
  `expect`, `panic!`, `todo!` or `unimplemented!`.
- UI text goes in `crates/murmur-app/src/i18n.rs`, in English and Japanese. Colours, sizes and
  motion come from the tokens in `crates/murmur-app/src/theme.rs`.
- A screen is a `view` in `crates/murmur-app/src/views/`; shared widgets are in
  `crates/murmur-app/src/ui/`. A screen reads the shell's snapshot and never talks to the runtime
  directly.
- Code, comments, docs and commit messages are in English.
- Never use the em dash (U+2014). `scripts/guardrails.sh` rejects it.
- Never edit lockfiles by hand.
- Never log transcript text.

[docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) explains where each kind of change goes ("How to
extend").

## Commits and pull requests

- Branch from `main` and keep one topic per pull request.
- Write commit messages in the [Conventional Commits](https://www.conventionalcommits.org/) form:
  `feat(scope): ...`, `fix(scope): ...`, `perf`, `refactor`, `test`, `docs`, `chore`, `ci`.
- Fill in the pull request template: what changed and why, how you verified it, and screenshots
  for UI changes.
- CI runs `bash scripts/check.sh`, and the sidecar's checks beside it, on every pull request on a
  macOS 26 runner. Run them locally first.

## Signing and release builds

```sh
bash scripts/build-sidecar.sh
SIGN_IDENTITY="Murmur Self-Signed" bash scripts/bundle-macos.sh --dmg --updater-tarball
```

This writes `target/bundle/Murmur.app`, its DMG and `Murmur_<version>_aarch64.app.tar.gz`, the
artifact the in-app updater downloads. Without more setup, the bundle is signed ad hoc with the
hardened runtime.

- macOS keeps the microphone and accessibility permissions across updates only when every build is
  signed with the same identity. Set `SIGN_IDENTITY` to a stable identity, for example the one that
  `scripts/make-signing-cert.sh` creates.
- The updater artifact is signed with minisign. The public key is a constant in
  `crates/murmur-app/src/updater.rs`; the release skill signs with its secret key.

Releases are cut by the maintainer with the runbook in
[.agents/skills/murmur-release/SKILL.md](.agents/skills/murmur-release/SKILL.md). Merging a pull
request never updates anyone; only a published release does.

## License

By contributing, you agree that your contributions are licensed under the [MIT License](LICENSE).
