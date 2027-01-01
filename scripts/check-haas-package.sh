#!/usr/bin/env bash
# Verify the local, just-built distribution artifacts before signing the updater
# metadata or creating a release. The staged upstream license is the reference.
set -euo pipefail

root=$(cd "$(dirname "$0")/.." && pwd)
cd "$root"

host=$(rustc --print host-tuple)
version=$(sed -n '/^\[workspace.package\]/,/^\[/p' Cargo.toml \
  | sed -n 's/^version *= *"\([^"]*\)".*/\1/p' | head -1)
test -n "$version"
artifact="target/bundle/Murmur_${version}_${host%%-*}"
license="$root/target/sidecar/murmur-haas-coreml.Haas-ASR-LICENSE"
test -s "$license"
test -f "$artifact.app.tar.gz"
test -f "$artifact.dmg"

scratch=$(mktemp -d)
mount="$scratch/disk"
mounted=0
cleanup() {
  if [ "$mounted" -eq 1 ] && ! hdiutil detach -quiet "$mount"; then
    printf 'Could not detach test disk at %s\n' "$mount" >&2
    return 1
  fi
  rm -rf "$scratch"
}
trap cleanup EXIT
mkdir -p "$scratch/updater" "$mount"

check_bundle() {
  local app=$1
  local helper="$app/Contents/MacOS/murmur-haas-coreml"
  if [ ! -x "$helper" ]; then
    printf 'Missing executable Haas helper in %s\n' "$app" >&2
    return 1
  fi
  cmp target/bundle/Murmur.app/Contents/MacOS/murmur-haas-coreml "$helper"
  local codec="$app/Contents/MacOS/murmur-audio-decode"
  test -x "$codec"
  cmp target/bundle/Murmur.app/Contents/MacOS/murmur-audio-decode "$codec"
  local codec_hash
  codec_hash=$(/usr/libexec/PlistBuddy -c "Print :MurmurImportCodecCDHash" "$app/Contents/Info.plist")
  [[ "$codec_hash" =~ ^[[:xdigit:]]{40}$ ]]
  codesign --verify --strict -R "=cdhash H\"$codec_hash\"" "$codec"
  codesign --verify --strict -R "=identifier \"io.github.naoya5.murmur.cli.$codec_hash\"" "$app/Contents/MacOS/murmur"
  cmp "$license" "$app/Contents/Resources/Haas-ASR-LICENSE"
  codesign --verify --deep --strict "$app"
  codesign --verify --strict "$helper"
}

tar -xzf "$artifact.app.tar.gz" -C "$scratch/updater"
check_bundle "$scratch/updater/Murmur.app"
hdiutil attach -quiet -readonly -nobrowse -mountpoint "$mount" "$artifact.dmg"
mounted=1
check_bundle "$mount/Murmur.app"
printf 'Both artifacts contain the pinned import decoder, sealed Haas helper and matching license.\n'
