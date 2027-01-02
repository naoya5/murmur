#!/bin/bash
# Build into a new private temp directory. Does not run the experiment or emit any sound.
set -euo pipefail
umask 077
cd "$(dirname "$0")"
if [[ "$#" != 0 && !( "$#" == 1 && "$1" == --check ) ]]; then
    echo "Usage: build.sh [--check]" >&2; exit 2
fi
arch="$(uname -m)"
if [[ "$arch" != arm64 ]]; then echo "Experiment currently restricted to Apple Silicon macOS 26+" >&2; exit 2; fi
out="$(mktemp -d "${TMPDIR:-/tmp}/murmur-app-source.XXXXXX")"
if [[ "${1:-}" == --check ]]; then
    # mktemp created this directory solely for this verification run.
    trap 'rm -rf -- "$out"' EXIT
fi
rustc --edition 2024 -D warnings --test src/lib.rs -o "$out/pure-tests"
"$out/pure-tests"
rustc --edition 2024 -D warnings -O --test src/lib.rs -o "$out/pure-tests-release"
"$out/pure-tests-release"
rustc --edition 2024 -D warnings -C opt-level=2 --crate-type staticlib src/lib.rs -o "$out/libpure.a"
for spec in "Harness:source-harness" "EmitterA:source-a" "EmitterB:source-b"; do
    name="${spec%%:*}"; suffix="${spec#*:}"; app="$out/$name.app/Contents"
    mkdir -p "$app/MacOS"
    cat > "$app/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
<key>CFBundleExecutable</key><string>$name</string>
<key>CFBundleIdentifier</key><string>io.github.naoya5.murmur.experiment.$suffix</string>
<key>CFBundleVersion</key><string>1</string>
<key>CFBundlePackageType</key><string>APPL</string>
<key>LSMinimumSystemVersion</key><string>26.0</string>
<key>LSBackgroundOnly</key><true/>
$(if [[ "$name" == Harness ]]; then echo '<key>NSAudioCaptureUsageDescription</key><string>Explicit synthetic A/B source-isolation test. No microphone or saved audio.</string>'; fi)
</dict></plist>
PLIST
    if [[ "$name" == Harness ]]; then
        xcrun clang -fobjc-arc -fblocks -std=gnu11 -O2 -Wall -Wextra -Werror -mmacosx-version-min=26.0 native/harness.m "$out/libpure.a" -framework Foundation -framework CoreAudio -framework Security -o "$app/MacOS/$name"
    else
        xcrun clang -fobjc-arc -std=gnu11 -O2 -Wall -Wextra -Werror -mmacosx-version-min=26.0 native/emitter.m -framework Foundation -framework AudioToolbox -o "$app/MacOS/$name"
    fi
    codesign --force --sign - "$out/$name.app"
    codesign --verify --strict "$out/$name.app"
done
if [[ "${1:-}" == --check ]]; then
    echo 'Offline checks passed; no app, emitter or tap was started.'
    exit 0
fi
printf '\nBuild only; NOT executed. Output: %s\n' "$out"
