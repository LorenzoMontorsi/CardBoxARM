#!/usr/bin/env bash
# Builds "dist/CardBox ARM.app" and a zip of it, signed ad hoc (free: no
# Apple developer account), and the CD of the Guest Additions: both go in
# the release.
set -euo pipefail
cd "$(dirname "$0")/.."
version="$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)"
app="dist/CardBox ARM.app"
# Without the folders of who builds it in the programs.
export RUSTFLAGS="--remap-path-prefix=$PWD=cardbox_arm --remap-path-prefix=$HOME=home"
cargo build --release --locked --target-dir target/app
rm -rf "$app"
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"
sed "s/@VERSION@/$version/" packaging/Info.plist > "$app/Contents/Info.plist"
cp target/app/release/cardbox_arm target/app/release/cardbox_arm-manager \
    target/app/release/cardbox_arm-window "$app/Contents/MacOS/"
cp LICENSE-MIT LICENSE-APACHE firmware/aavmf-licenses.txt firmware/ovmf-licenses.txt "$app/Contents/Resources/"
# Where the firmware comes from, SeaBIOS and its licence included.
cp firmware/README.md "$app/Contents/Resources/firmware.md"

icons="$(mktemp -d)/cardbox.iconset"
mkdir "$icons"
for size in 16 32 128 256; do
    sips -z $size $size assets/cardbox-256.png --out "$icons/icon_${size}x$size.png" >/dev/null
done
sips -z 32 32 assets/cardbox-256.png --out "$icons/icon_16x16@2x.png" >/dev/null
sips -z 256 256 assets/cardbox-256.png --out "$icons/icon_128x128@2x.png" >/dev/null
iconutil -c icns "$icons" -o "$app/Contents/Resources/cardbox.icns"
rm -rf "$(dirname "$icons")"

# Only the program that runs machines needs the hypervisor.
codesign --force --sign - "$app/Contents/MacOS/cardbox_arm-window"
codesign --force --sign - --entitlements packaging/cardbox_arm.entitlements "$app/Contents/MacOS/cardbox_arm"
codesign --force --sign - "$app"
codesign --verify --strict --deep "$app"

zip="dist/CardBox_arm-$version-macos-arm64.zip"
rm -f "$zip"
ditto -c -k --keepParent "$app" "$zip"
# The programs download it if they cannot use the one inside them.
iso="dist/CardBox-ARM-Guest-Additions-$version.iso"
cargo run --quiet --release --locked --target-dir target/app -p cardbox-additions --example write_cd "$iso"
shasum -a 256 "$zip" "$iso"
