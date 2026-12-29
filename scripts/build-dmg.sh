#!/usr/bin/env bash
# Builds dist/ARM_x86_x64.dmg: the app and a link to Applications, to drag
# the one onto the other. Signed ad hoc, as the app is: macOS stops it the
# first time (System Settings > Privacy & Security > Open Anyway).
set -euo pipefail
cd "$(dirname "$0")/.."
scripts/build-app.sh
version="$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)"
dmg="dist/ARM_x86_x64.dmg"
stage="$(mktemp -d)"
trap 'rm -rf "$stage"' EXIT
ditto "dist/CardBox ARM.app" "$stage/CardBox ARM.app"
chmod 755 "$stage"
ln -s /Applications "$stage/Applications"
rm -f "$dmg"
hdiutil create -quiet -volname "CardBox ARM $version" -srcfolder "$stage" -fs HFS+ -format UDZO "$dmg"
hdiutil verify -quiet "$dmg"
shasum -a 256 "$dmg"
