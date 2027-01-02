#!/usr/bin/env bash
# Package the release `murmur-app` binary as a macOS app bundle, and on request a DMG and the
# updater's tarball.
#
# What it produces: target/bundle/Murmur.app, with
#   Contents/MacOS/murmur-app            the Rune shell
#   Contents/MacOS/murmur                the read-only Meetings CLI and stdio server
#   Contents/MacOS/murmur-audio-decode  one-shot, entitlement-free local file decoder
#   Contents/MacOS/murmur-haas-coreml   optional experimental Core ML helper (macOS 15+)
#   Contents/MacOS/murmur-llm            the LLM sidecar (refiner.rs looks for it beside the shell)
#   Contents/Resources/default.metallib  the precompiled Metal libraries the sidecar requires
#   Contents/Resources/ggml-tensor.metallib
#   Contents/Resources/icon.icns         the app icon (crates/murmur-app/assets/icon.icns)
#   Contents/Info.plist                  the bundle id, the version, LSUIElement and the usage
#                                        descriptions (the microphone, the screen capture)
# The sidecar and the Metal libraries come from target/sidecar/, which scripts/build-sidecar.sh
# stages. The icon and the entitlements come from crates/murmur-app/assets/. This script is the
# whole release packaging path: it replaces the Tauri CLI's bundler for the Rune shell.
#
# Usage:
#   bash scripts/bundle-macos.sh [--dmg] [--updater-tarball] [--skip-build] [--with-haas-coreml] [--help]
#
#   --dmg             also write target/bundle/Murmur_<version>_aarch64.dmg
#   --updater-tarball also write target/bundle/Murmur_<version>_aarch64.app.tar.gz, the artifact the
#                     in-app updater downloads (sign it with the release runbook, step 6)
#   --skip-build      use prebuilt app, CLI and import decoder from target/release
#   --with-haas-coreml include the staged experimental helper and upstream license
#   --help            print this text
#
# Environment:
#   SIGN_IDENTITY  the codesign identity, for example "Murmur Self-Signed" (scripts/make-signing-cert.sh)
#                  or a Developer ID. Unset: the bundle is signed ad hoc, which runs locally only.
#   PROFILE        release (default) or debug; the binary is read from target/$PROFILE.
#
# Signing runs after the bundle is assembled and before the DMG and the tarball are made, so both
# carry the signature. The sidecar is signed too; it is the other executable in the bundle.
set -euo pipefail

root=$(cd "$(dirname "$0")/.." && pwd)
cd "$root"

APP_NAME="Murmur"
BUNDLE_ID="io.github.naoya5.murmur"
EXECUTABLE="murmur-app"
SIDECAR="murmur-llm"
CODEC="murmur-audio-decode"
HAAS="murmur-haas-coreml"
METAL_LIBRARIES="default.metallib ggml-tensor.metallib"
MINIMUM_MACOS="14.0"
# The microphone prompt covers both dictation and explicitly started meetings.
# ScreenCaptureKit asks separately for Screen Recording when annotations are enabled.
MIC_USAGE="Murmur uses the microphone for dictation and for meetings you choose to record. Audio is processed on this Mac and never leaves your computer."
SCREEN_USAGE="Murmur reads the screen only while you record an annotation, and keeps the pictures on this Mac. Nothing leaves your computer."
# Meetings (experimental, macOS 15+) records this Mac's playback through a Core Audio process tap,
# which is the Audio Capture permission: it needs this key, and the microphone key above.
AUDIO_USAGE="Murmur records this Mac's audio only while you record a meeting, and turns it into text on this Mac. Nothing leaves your computer."

PROFILE="${PROFILE:-release}"
SIGN_IDENTITY="${SIGN_IDENTITY:-}"
WANT_DMG=0
WANT_TARBALL=0
SKIP_BUILD=0
WITH_HAAS=0

usage() {
  # The header comment, from the line after the shebang up to the `set` line.
  awk 'NR == 1 { next } /^set -euo/ { exit } { sub(/^# ?/, ""); print }' "$0"
}

while [ "$#" -gt 0 ]; do
  case "$1" in
    --dmg) WANT_DMG=1 ;;
    --updater-tarball) WANT_TARBALL=1 ;;
    --skip-build) SKIP_BUILD=1 ;;
    --with-haas-coreml) WITH_HAAS=1 ;;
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

host=$(rustc --print host-tuple)
version=$(sed -n '/^\[workspace.package\]/,/^\[/p' Cargo.toml \
  | sed -n 's/^version *= *"\([^"]*\)".*/\1/p' | head -1)
if [ -z "$version" ]; then
  printf 'Could not read the version from Cargo.toml ([workspace.package].version)\n' >&2
  exit 1
fi

out="$root/target/bundle"
app="$out/$APP_NAME.app"
staged="$root/target/sidecar"
binary="$root/target/$PROFILE/$EXECUTABLE"
cli="$root/target/$PROFILE/murmur"
codec="$root/target/$PROFILE/$CODEC"
sidecar_source="$staged/$SIDECAR"
haas_source="$staged/$HAAS"
icon_source="$root/crates/murmur-app/assets/icon.icns"
entitlements="$root/crates/murmur-app/assets/Entitlements.plist"

if [ "$SKIP_BUILD" -eq 0 ]; then
  printf 'Building %s (%s)\n' "$EXECUTABLE" "$PROFILE"
  if [ "$PROFILE" = "release" ]; then
    cargo build --locked --release -p murmur-app -p murmur-cli -p murmur-import-codec
  else
    cargo build -p murmur-app -p murmur-cli -p murmur-import-codec
  fi
fi

for required in "$binary" "$codec" "$cli" "$sidecar_source" "$icon_source"; do
  if [ ! -f "$required" ]; then
    printf 'Missing %s\n' "${required#"$root/"}" >&2
    printf 'Run scripts/build-sidecar.sh first for the sidecar and the Metal libraries.\n' >&2
    exit 1
  fi
done
for library in $METAL_LIBRARIES; do
  if [ ! -f "$staged/$library" ]; then
    printf 'Missing target/sidecar/%s\n' "$library" >&2
    printf 'Run scripts/build-sidecar.sh first for the sidecar and the Metal libraries.\n' >&2
    exit 1
  fi
done
if [ ! -x "$binary" ]; then
  printf '%s is not executable; build it first\n' "${binary#"$root/"}" >&2
  exit 1
fi

if [ "$WITH_HAAS" -eq 1 ]; then
  if [ ! -f "$haas_source" ] || [ ! -x "$haas_source" ] || [ ! -s "$haas_source.Haas-ASR-LICENSE" ]; then
    printf 'Missing staged Haas executable or license. Run tools/haas-coreml/build.sh target/sidecar/%s\n' "$HAAS" >&2
    exit 1
  fi
fi

# A fresh bundle every time: a stale file from an older layout must never ship.
rm -rf "$app"
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"

install -m 755 "$binary" "$app/Contents/MacOS/$EXECUTABLE"
install -m 755 "$codec" "$app/Contents/MacOS/$CODEC"
install -m 755 "$cli" "$app/Contents/MacOS/murmur"
install -m 755 "$sidecar_source" "$app/Contents/MacOS/$SIDECAR"
if [ "$WITH_HAAS" -eq 1 ]; then
  install -m 755 "$haas_source" "$app/Contents/MacOS/$HAAS"
  install -m 644 "$haas_source.Haas-ASR-LICENSE" "$app/Contents/Resources/Haas-ASR-LICENSE"
fi
for library in $METAL_LIBRARIES; do
  install -m 644 "$staged/$library" "$app/Contents/Resources/$library"
done
install -m 644 "$icon_source" "$app/Contents/Resources/icon.icns"
printf 'APPL????' >"$app/Contents/PkgInfo"

# Info.plist: the identity LaunchServices, the updater (bundle_of) and the permissions read.
cat >"$app/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
	<key>CFBundleName</key>
	<string>$APP_NAME</string>
	<key>CFBundleDisplayName</key>
	<string>$APP_NAME</string>
	<key>CFBundleIdentifier</key>
	<string>$BUNDLE_ID</string>
	<key>CFBundleExecutable</key>
	<string>$EXECUTABLE</string>
	<key>CFBundleIconFile</key>
	<string>icon.icns</string>
	<key>CFBundlePackageType</key>
	<string>APPL</string>
	<key>CFBundleInfoDictionaryVersion</key>
	<string>6.0</string>
	<key>CFBundleVersion</key>
	<string>$version</string>
	<key>CFBundleShortVersionString</key>
	<string>$version</string>
	<key>LSMinimumSystemVersion</key>
	<string>$MINIMUM_MACOS</string>
	<key>LSUIElement</key>
	<true/>
	<key>NSHighResolutionCapable</key>
	<true/>
	<key>NSMicrophoneUsageDescription</key>
	<string>$MIC_USAGE</string>
	<key>NSAudioCaptureUsageDescription</key>
	<string>$AUDIO_USAGE</string>
	<key>NSScreenCaptureUsageDescription</key>
	<string>$SCREEN_USAGE</string>
</dict>
</plist>
PLIST

# Sign inside out: the sidecar is a nested executable and must be sealed before the bundle.
# Ad-hoc signing takes no timestamp (codesign refuses one), so the two paths carry their own flags.
sign() {
  local target=$1
  if [ -n "$SIGN_IDENTITY" ]; then
    if [ -f "$entitlements" ]; then
      codesign --force --timestamp --options runtime --entitlements "$entitlements" \
        --sign "$SIGN_IDENTITY" "$target"
    else
      codesign --force --timestamp --options runtime --sign "$SIGN_IDENTITY" "$target"
    fi
  else
    codesign --force --sign - "$target"
  fi
}

if [ -n "$SIGN_IDENTITY" ]; then
  printf 'Signing with %s\n' "$SIGN_IDENTITY"
else
  printf 'SIGN_IDENTITY is unset: signing ad hoc (the bundle runs on this Mac only)\n'
fi
# Only this one-shot, entitlement-free decoder is trusted by the signed parent.
codec_path="$app/Contents/MacOS/$CODEC"
if [ -n "$SIGN_IDENTITY" ]; then
  codesign --force --timestamp --options runtime --sign "$SIGN_IDENTITY" "$codec_path"
else
  codesign --force --sign - "$codec_path"
fi
codec_hash=$(codesign -dvvv "$codec_path" 2>&1 | awk -F= '/^CDHash=/{print $2}')
if ! [[ "$codec_hash" =~ ^[[:xdigit:]]{40}$ ]]; then
  printf 'Missing import decoder CDHash\n' >&2; exit 1
fi
/usr/libexec/PlistBuddy -c "Add :MurmurImportCodecCDHash string $codec_hash" "$app/Contents/Info.plist"
# The standalone CLI is not the main app. Bind its live code identity to the
# expected decoder, without granting the CLI any app entitlements.
cli_id="io.github.naoya5.murmur.cli.$codec_hash"
if [ -n "$SIGN_IDENTITY" ]; then
  codesign --force --identifier "$cli_id" --timestamp --options runtime --sign "$SIGN_IDENTITY" "$app/Contents/MacOS/murmur"
else
  codesign --force --identifier "$cli_id" --sign - "$app/Contents/MacOS/murmur"
fi
sign "$app/Contents/MacOS/$SIDECAR"
if [ "$WITH_HAAS" -eq 1 ]; then
  # This helper reads stdin and approved local model assets, never microphone or screen.
  # Do not inherit the main app's entitlements.
  if [ -n "$SIGN_IDENTITY" ]; then
    codesign --force --timestamp --options runtime --sign "$SIGN_IDENTITY" "$app/Contents/MacOS/$HAAS"
  else
    codesign --force --sign - "$app/Contents/MacOS/$HAAS"
  fi
fi
sign "$app"
codesign --verify --deep --strict "$app"
printf 'Bundled %s %s at %s\n' "$APP_NAME" "$version" "${app#"$root/"}"

if [ "$WANT_TARBALL" -eq 1 ]; then
  tarball="$out/Murmur_${version}_${host%%-*}.app.tar.gz"
  rm -f "$tarball"
  # One `.app` folder at the top of the archive: updater.rs unpacks it and finds the bundle there.
  tar -czf "$tarball" -C "$out" "$APP_NAME.app"
  printf 'Created %s (sign it, see the release runbook)\n' "${tarball#"$root/"}"
fi

if [ "$WANT_DMG" -eq 1 ]; then
  dmg="$out/Murmur_${version}_${host%%-*}.dmg"
  rm -f "$dmg"
  # The volume holds the app and a link to /Applications, so the user installs by dragging one
  # onto the other.
  stage="$out/dmg-stage"
  rm -rf "$stage"
  mkdir -p "$stage"
  cp -R "$app" "$stage/"
  ln -s /Applications "$stage/Applications"
  hdiutil create -quiet -volname "$APP_NAME" -srcfolder "$stage" -ov -format UDZO "$dmg"
  rm -rf "$stage"
  printf 'Created %s\n' "${dmg#"$root/"}"
fi
