#!/bin/sh
# Builds target/release/stackrr.app.
#
# The icon comes from assets/stackrr.icon (Icon Composer, the mark as its only layer), so macOS
# draws the squircle, glass and the dark, tinted and clear looks itself. Compiling it needs actool
# from Xcode 26 or newer; without it the bundle falls back to the pre-drawn assets/stackrr.icns.
set -eu
cd "$(dirname "$0")/.."

cargo build --release -p stackrr-gui
version=$(cargo pkgid -p stackrr-gui | sed 's/.*[#@]//')
app=target/release/stackrr.app
rm -rf "$app"
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"
cp target/release/stackrr-gui "$app/Contents/MacOS/stackrr"

if xcrun --find actool >/dev/null 2>&1; then
    xcrun actool assets/stackrr.icon --compile "$app/Contents/Resources" \
        --app-icon stackrr --include-all-app-icons --enable-on-demand-resources NO \
        --development-region en --target-device mac --platform macosx --minimum-deployment-target 11.0 \
        --output-partial-info-plist target/release/stackrr-icon.plist \
        --output-format human-readable-text --warnings --errors >/dev/null
else
    echo "actool not found (it comes with Xcode 26): using the pre-drawn assets/stackrr.icns" >&2
    cp assets/stackrr.icns "$app/Contents/Resources/stackrr.icns"
fi

cat > "$app/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>CFBundleDevelopmentRegion</key><string>en</string>
    <key>CFBundleExecutable</key><string>stackrr</string>
    <key>CFBundleIconFile</key><string>stackrr</string>
    <key>CFBundleIconName</key><string>stackrr</string>
    <key>CFBundleIdentifier</key><string>io.github.bj4rnee.stackrr</string>
    <key>CFBundleInfoDictionaryVersion</key><string>6.0</string>
    <key>CFBundleName</key><string>stackrr</string>
    <key>CFBundlePackageType</key><string>APPL</string>
    <key>CFBundleShortVersionString</key><string>$version</string>
    <key>CFBundleVersion</key><string>$version</string>
    <key>LSApplicationCategoryType</key><string>public.app-category.photography</string>
    <key>LSMinimumSystemVersion</key><string>11.0</string>
    <key>NSHighResolutionCapable</key><true/>
    <key>NSHumanReadableCopyright</key><string>© 2026 bj4rnee</string>
</dict>
</plist>
PLIST

echo "$app"
