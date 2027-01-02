#!/usr/bin/env bash
# The gate for every change (G12): everything CI runs, in one command.
#
# What it runs, in order, stopping at the first failure:
#   1. cargo fmt --all --check
#   2. cargo clippy --workspace --all-targets -- -D warnings
#   3. cargo test --workspace
#   4. bash scripts/guardrails.sh
#   5. On ARM Macs with the macOS 26+ SDK: build the app-audio lab without opening a tap.
#
# By default it does not build llama.cpp. The sidecar is its own Cargo workspace
# (`crates/murmur-llm/Cargo.toml`), and its checks are the slow ones, so they run only when asked.
# Bundling needs the built sidecar, not checked: that is `scripts/build-sidecar.sh`.
#
# Usage:
#   bash scripts/check.sh [--sidecar] [--help]
#
#   --sidecar  also run fmt, clippy and the tests of crates/murmur-llm (a llama.cpp build: minutes
#              on a cold target directory, seconds once it is warm)
#   --help     print this text
set -euo pipefail

root=$(cd "$(dirname "$0")/.." && pwd)
cd "$root"

WANT_SIDECAR=0

usage() {
  awk 'NR == 1 { next } /^set -euo/ { exit } { sub(/^# ?/, ""); print }' "$0"
}

while [ "$#" -gt 0 ]; do
  case "$1" in
    --sidecar) WANT_SIDECAR=1 ;;
    --help|-h)
      usage
      exit 0
      ;;
    *)
      printf 'Unknown option: %s\n\n' "$1" >&2
      usage >&2
      exit 2
      ;;
  esac
  shift
done

step() {
  printf '\n==> %s\n' "$*"
}

step 'cargo fmt --all --check'
cargo fmt --all --check

step 'cargo clippy --workspace --all-targets -- -D warnings'
cargo clippy --workspace --all-targets -- -D warnings

step 'cargo test --workspace'
cargo test --workspace

step 'scripts/guardrails.sh'
bash scripts/guardrails.sh

if [[ "$(uname -s)" == Darwin && "$(uname -m)" == arm64 ]]; then
  sdk_version="$(xcrun --sdk macosx --show-sdk-version)"
  if (( ${sdk_version%%.*} >= 26 )); then
    step 'app audio lab (build and pure checks only; no playback or capture)'
    bash experiments/meeting-app-source/build.sh --check
  fi
fi

if [ "$WANT_SIDECAR" -eq 1 ]; then
  llm=(--manifest-path crates/murmur-llm/Cargo.toml)
  step 'cargo fmt --check (crates/murmur-llm)'
  cargo fmt "${llm[@]}" --check

  step 'cargo clippy --all-targets -- -D warnings (crates/murmur-llm)'
  cargo clippy "${llm[@]}" --all-targets -- -D warnings

  step 'cargo test (crates/murmur-llm)'
  cargo test "${llm[@]}"
fi

printf '\ncheck: all checks passed\n'
