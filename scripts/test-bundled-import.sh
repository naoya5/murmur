#!/usr/bin/env bash
# Run the real import pipeline's ignored synthetic-audio test INSIDE a sealed,
# throwaway bundle. Never substitute an unsigned decoder or activate the app.
# MURMUR_TEST_MODELS must explicitly name a directory of already verified public
# Haas v1.0 + Silero VAD weights. No downloading, microphone, or system-audio tap.
set -euo pipefail
: "${MURMUR_TEST_MODELS:?Select the existing verified model fixture directory}"
case "${1:-runtime}" in
  runtime) package=murmur-runtime; exact=meetings::imported::tests::real_japanese_wav_and_aac_import_through_local_asr ;;
  rune) package=murmur-app; exact=main_window::tests::real_import_rune_wav_m4a_consent_error_cancellation_and_delete ;;
  *) printf 'Usage: MURMUR_TEST_MODELS=/... %s [runtime|rune]\n' "$0" >&2; exit 2 ;;
esac
root=$(cd "$(dirname "$0")/.." && pwd)
cd "$root"
umask 077
stage=$(mktemp -d "${TMPDIR:-/tmp}/murmur-import-test.XXXXXX")
trap 'rm -rf -- "$stage"' EXIT
# Physical working paths: the importer's no-symlink policy also applies to tests.
stage=$(cd "$stage" && pwd -P)
app="$stage/MurmurTest.app"
mac="$app/Contents/MacOS"
mkdir -p "$mac" "$stage/home" "$stage/tmp"
# Use Cargo's actual paths (including shared or relative CARGO_TARGET_DIR).
cargo build --offline --locked -p murmur-import-codec --bin murmur-audio-decode --message-format=json > "$stage/decoder.jsonl"
cargo test --offline --locked -p "$package" --lib --no-run --message-format=json > "$stage/test.jsonl"
artifact() {
  python3 - "$1" <<'PY'
import json, sys
paths = {row["executable"] for line in open(sys.argv[1]) if (row := json.loads(line)).get("executable")}
if len(paths) != 1:
    sys.exit("expected one Cargo executable")
print(paths.pop())
PY
}
install -m 755 "$(artifact "$stage/test.jsonl")" "$mac/murmur-app"
install -m 755 "$(artifact "$stage/decoder.jsonl")" "$mac/murmur-audio-decode"
codesign --force --sign - "$mac/murmur-audio-decode"
hash=$(codesign -dvvv "$mac/murmur-audio-decode" 2>&1 | awk -F= '/^CDHash=/{print $2}')
[[ "$hash" =~ ^[[:xdigit:]]{40}$ ]]
cat >"$app/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<plist version="1.0"><dict>
<key>CFBundleExecutable</key><string>murmur-app</string>
<key>CFBundlePackageType</key><string>APPL</string>
<key>CFBundleIdentifier</key><string>io.github.naoya5.murmur.import-fixture</string>
<key>MurmurImportCodecCDHash</key><string>$hash</string>
</dict></plist>
PLIST
codesign --force --sign - "$app"
codesign --verify --deep --strict "$app"
# Ensure a typo/old checkout cannot silently "pass" by matching zero tests.
"$mac/murmur-app" --list --format terse | grep -Fxe "$exact: test" >/dev/null
env -i PATH=/usr/bin:/bin HOME="$stage/home" TMPDIR="$stage/tmp" LANG=en_US.UTF-8 \
  MURMUR_TEST_MODELS="$MURMUR_TEST_MODELS" "$mac/murmur-app" --ignored --exact "$exact" --nocapture
