#!/bin/bash
# Build the experimental Core ML protocol bridge from the reviewed upstream revision.
set -euo pipefail
revision=b4c7a4febb51c91ca8ec9d11e1851ae61022866c
tools_dir="$(cd "$(dirname "$0")" && pwd)"
out="$(cd "$(dirname "${1:?Usage: build.sh /path/to/output-binary}")" && pwd)/$(basename "$1")"
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
git -C "$work" init --quiet
git -C "$work" sparse-checkout set ondevice/coreml/swift
git -C "$work" fetch --quiet --depth=1 https://github.com/third-intelligence/Haas-ASR.git "$revision"
git -C "$work" checkout --quiet --detach "$revision"
cd "$work/ondevice/coreml/swift"
mkdir Sources/murmur-haas-coreml
cp "$tools_dir/main.swift" Sources/murmur-haas-coreml/
python3 - <<'PY'
from pathlib import Path
p = Path("Package.swift")
manifest = p.read_text()
anchor = "    targets: ["
assert manifest.count(anchor) == 1
p.write_text(manifest.replace(anchor, anchor + '\n        .executableTarget(name: "murmur-haas-coreml", dependencies: ["HaasCoreML"]),'))
# Split the upstream equivalent UInt32 OR expression for Swift's type checker.
p = Path("Sources/HaasCoreML/TextEncoder.swift")
source = p.read_text()
old = "UInt32(bytes[i]) | UInt32(bytes[i + 1]) << 8 | UInt32(bytes[i + 2]) << 16 | UInt32(bytes[i + 3]) << 24"
assert source.count(old) == 1
p.write_text(source.replace(old, """let lo = UInt32(bytes[i]) | (UInt32(bytes[i + 1]) << 8)
            let hi = (UInt32(bytes[i + 2]) << 16) | (UInt32(bytes[i + 3]) << 24)
            return lo | hi"""))
PY
swift build -c release -j 2 --product murmur-haas-coreml
cp .build/release/murmur-haas-coreml "$out"
cp "$work/LICENSE" "$out.Haas-ASR-LICENSE"
