#!/bin/sh
set -eu
cd "$(dirname "$0")"
build=$(mktemp -d)
trap 'rm -f "$build/probe"; rmdir "$build"' EXIT
swiftc -warnings-as-errors -O Policy.swift SyntheticVision.swift main.swift -o "$build/probe"
# Bound a stalled Vision request in this standalone test process.
/usr/bin/perl -e 'alarm 120; exec @ARGV or die "could not start probe"' "$build/probe"
