#!/usr/bin/env bash
# Standalone synthetic proof; no Cargo workspace, OS account, database or network.
set -euo pipefail
cd "$(dirname "$0")"
out=$(mktemp -d)
trap 'rm -f "$out/demo" "$out/tests" "$out/preview.html"; rmdir "$out"' EXIT
rustfmt --edition 2024 --check demo.rs
rustc --edition 2024 -D warnings -O demo.rs -o "$out/demo"
"$out/demo"
rustc --edition 2024 -D warnings -O --test demo.rs -o "$out/tests"
"$out/tests"
# Smoke the exported preview against the same compiled fixture sources. Browser UX
# is tested separately; this gate checks that the generator inserts its four traces.
bash build-preview.sh "$out/preview.html"
for scenario in normal revoke offline change; do
  grep -Fq '"scenario":"'"$scenario"'"' "$out/preview.html"
done
if grep -Fq '/* FIXTURE_TRACE */' "$out/preview.html"; then
  printf 'Preview fixture marker was not replaced\n' >&2
  exit 1
fi
