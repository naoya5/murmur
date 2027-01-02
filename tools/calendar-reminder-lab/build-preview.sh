#!/usr/bin/env bash
# Export the static Japanese walkthrough from actual fixture execution, not live data.
set -euo pipefail
if [ "$#" -ne 1 ]; then
  printf 'Usage: %s OUTPUT.html\n' "$0" >&2
  exit 2
fi
output="$1"
case "$output" in
  /*) ;;
  *) output="$(pwd)/$output" ;;
esac
cd "$(dirname "$0")"
tmp=$(mktemp -d)
trap 'rm -f "$tmp/demo" "$tmp/trace.json"; rmdir "$tmp"' EXIT
rustc --edition 2024 -D warnings -O demo.rs -o "$tmp/demo"
"$tmp/demo" --walkthrough > "$tmp/trace.json"
awk -v data="$tmp/trace.json" '/^\/\* FIXTURE_TRACE \*\/$/ {while((getline line < data)>0) print line;close(data);next} {print}' preview.template.html > "$output"
