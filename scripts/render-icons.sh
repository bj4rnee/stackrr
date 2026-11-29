#!/bin/sh
# Renders the flat icons from assets/stackrr-icon.svg with rsvg-convert (brew install librsvg):
#   stackrr-icon-512.png          with the macOS margin: About window, Dock icon of `cargo run`
#   stackrr-icon-square-256.png   the squircle without margin: window icon on Windows and Linux
#   stackrr.icns                  bundle icon when actool (Xcode 26) is missing
# The layers of the glass icon (assets/stackrr.icon) carry the same mark transform. This script
# stops if one of them differs, so both icons keep the mark at the same size.
set -eu
cd "$(dirname "$0")/../assets"
command -v rsvg-convert >/dev/null || { echo "rsvg-convert not found: brew install librsvg" >&2; exit 1; }

mark=$(grep -o 'matrix([^)]*)' stackrr-icon.svg)
for f in stackrr.icon/Assets/*.svg; do
    grep -qF "$mark" "$f" || { echo "$f: mark transform differs from stackrr-icon.svg ($mark)" >&2; exit 1; }
done
grep -qF 'viewBox="0 0 1024 1024"' stackrr-icon.svg || { echo "stackrr-icon.svg: expected a 1024 viewBox" >&2; exit 1; }

rsvg-convert -w 512 -h 512 stackrr-icon.svg -o stackrr-icon-512.png
# The squircle body spans 100 to 924 on the 1024 canvas.
sed 's/viewBox="0 0 1024 1024"/viewBox="100 100 824 824"/' stackrr-icon.svg |
    rsvg-convert -w 256 -h 256 -o stackrr-icon-square-256.png

tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
mkdir "$tmp/stackrr.iconset"
for s in 16 32 128 256 512; do
    # iconutil stores 16 and 32 px at 1x in an old lossy format, and macOS 27 then draws those
    # sizes in a gray box. Without them it scales the 2x images down instead.
    if [ $s -ge 128 ]; then
        rsvg-convert -w $s -h $s stackrr-icon.svg -o "$tmp/stackrr.iconset/icon_${s}x${s}.png"
    fi
    rsvg-convert -w $((s * 2)) -h $((s * 2)) stackrr-icon.svg -o "$tmp/stackrr.iconset/icon_${s}x${s}@2x.png"
done
iconutil -c icns -o stackrr.icns "$tmp/stackrr.iconset"
echo "rendered stackrr-icon-512.png, stackrr-icon-square-256.png, stackrr.icns"
