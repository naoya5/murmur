#!/bin/sh
set -eu
cd "$(dirname "$0")"
build=$(mktemp -d)
trap 'rm -f "$build/review"; rmdir "$build"' EXIT
swiftc -O -warnings-as-errors Policy.swift SyntheticVision.swift review/Review.swift review/main.swift -o "$build/review"
if [ "$#" -eq 1 ] && [ "$1" = --self-test ]; then
  /usr/bin/perl -e 'alarm 120; exec @ARGV or die "could not start fixture"' "$build/review" --self-test
elif [ "$#" -eq 0 ]; then
  "$build/review"
else
  exit 2
fi
