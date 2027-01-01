#!/usr/bin/env bash
# Standalone synthetic proof; no Cargo workspace, OS account, database or network.
set -euo pipefail
cd "$(dirname "$0")"
out=$(mktemp -d)
trap 'rm -f "$out/demo" "$out/tests"; rmdir "$out"' EXIT
rustfmt --edition 2024 --check demo.rs
rustc --edition 2024 -D warnings -O demo.rs -o "$out/demo"
"$out/demo"
rustc --edition 2024 -D warnings -O --test demo.rs -o "$out/tests"
"$out/tests"
