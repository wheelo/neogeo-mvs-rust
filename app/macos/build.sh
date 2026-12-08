#!/bin/bash
# Build a macOS app for one cartridge:  app/macos/build.sh kof98|kof97
#
# One presenter for every cartridge. The bundle identity (and therefore which cartridge the app prefers
# and where it keeps its state) is the only thing that changes: see the Info.plist written below and
# `supportName()` in presenter.m.
set -euo pipefail

title=${1:-kof98}
case "$title" in
  kof98) cart="KOF '98"; bundle=org.portablekof98.rust; support=kof98-rust ;;
  kof97) cart="KOF '97"; bundle=org.portablekof97.rust; support=kof97-rust ;;
  *) echo "usage: $0 kof98|kof97" >&2; exit 2 ;;
esac

here=$(cd "$(dirname "$0")" && pwd)                  # neogeo-mvs-rust/app/macos
root=$(cd "$here/../.." && pwd)                      # neogeo-mvs-rust
name="$title-rust"
dist="$root/dist/macos"; app="$dist/$name.app"

echo "== cargo (board staticlib + the cartridge binary)"
(cd "$root" && cargo build --release --offline)
lib="$root/target/release/libneogeo_mvs.a"
[ -f "$lib" ] || { echo "missing $lib"; exit 1; }

echo "== metal shaders"
tmp=$(mktemp -d)
xcrun -sdk macosx metal -c "$root/gpu/filters.metal" -o "$tmp/filters.air"
xcrun -sdk macosx metallib "$tmp/filters.air" -o "$tmp/filters.metallib"

echo "== app bundle ($cart)"
rm -rf "$app"; mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"
cp "$tmp/filters.metallib" "$app/Contents/Resources/filters.metallib"

printf '%s\n' '<?xml version="1.0" encoding="UTF-8"?>' \
  '<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">' \
  '<plist version="1.0"><dict>' \
  "<key>CFBundleExecutable</key><string>$name</string>" \
  "<key>CFBundleIdentifier</key><string>$bundle</string>" \
  "<key>CFBundleName</key><string>$name</string>" \
  "<key>CFBundleDisplayName</key><string>$name</string>" \
  '<key>CFBundlePackageType</key><string>APPL</string>' \
  '<key>CFBundleShortVersionString</key><string>0.2.0</string>' \
  '<key>CFBundleVersion</key><string>1</string>' \
  '<key>LSMinimumSystemVersion</key><string>14.0</string>' \
  '<key>LSApplicationCategoryType</key><string>public.app-category.action-games</string>' \
  '<key>NSHighResolutionCapable</key><true/>' \
  '<key>NSSupportsAutomaticGraphicsSwitching</key><true/>' \
  '<key>NSPrincipalClass</key><string>NSApplication</string>' \
  '</dict></plist>' > "$app/Contents/Info.plist"

xcrun clang -fobjc-arc -O2 -Wall \
    -framework Cocoa -framework Metal -framework QuartzCore -framework Carbon -framework AVFAudio \
    -framework GameController \
    -I"$root/crates/neogeo" "$here/presenter.m" "$lib" \
    -o "$app/Contents/MacOS/$name"
codesign --force --sign - "$app" 2>/dev/null || echo "note: ad-hoc signing skipped"
rm -rf "$tmp"

echo
echo "built: $app"
echo "run:   open \"$app\"   (ROMs: ~/Library/Application Support/$support/roms, or pass a directory)"
