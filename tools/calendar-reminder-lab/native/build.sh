#!/usr/bin/env bash
# No installation, launch, notification delivery, TCC requests, or real calendar access.
set -euo pipefail
cd "$(dirname "$0")"
mode="${1:-test}"
temp="$(mktemp -d)"
trap 'rm -rf "$temp"' EXIT
case "$mode" in
test) app="$temp/Murmur Calendar QA.app";;
bundle)
  [ "$#" -eq 2 ] && [[ "$2" = /*.app ]] && [[ ! -e "$2" && ! -L "$2" ]] || { echo 'Supply a new absolute .app path (will not overwrite).' >&2; exit 1; }
  app="$2";;
*) exit 1;;
esac
# The demo/tests use additional policy methods; the ABI intentionally exposes only its narrow subset.
rustfmt --edition 2024 --check bridge.rs
rustc --edition 2024 -O -D warnings -A dead_code --crate-type staticlib bridge.rs -o "$temp/libcalendarqa.a"
arch="$(uname -m)"
opts=(-swift-version 5 -warnings-as-errors -O -target "${arch}-apple-macos26.0" -parse-as-library -import-objc-header Bridge.h)
xcrun swiftc "${opts[@]}" Sources.swift Picker.swift Tests.swift "$temp/libcalendarqa.a" -o "$temp/tests"
"$temp/tests"
xcrun swiftc "${opts[@]}" Sources.swift Picker.swift App.swift "$temp/libcalendarqa.a" -o "$temp/CalendarQA"
plutil -lint Info.plist
# mktemp destination in test mode. In bundle mode mkdir is exclusive; even a racing creator is not overwritten.
mkdir "$app"
mkdir -p "$app/Contents/MacOS"
cp "$temp/CalendarQA" "$app/Contents/MacOS/CalendarQA"
cp Info.plist "$app/Contents/Info.plist"
codesign --force --sign - --identifier io.github.naoya5.murmur.qa.calendar "$app"
codesign --verify --strict "$app"
if [[ "$mode" = bundle ]]; then printf 'QA only: %s\n' "$app"; fi
