#!/bin/sh
# Builds target/release/stackrr.app.
#
# The icon comes from assets/stackrr.icon (Icon Composer, one layer per part of the mark), so macOS
# draws the squircle, glass and the dark, tinted and clear looks itself. Compiling it needs actool
# from Xcode 26 or newer; without it the bundle falls back to the pre-drawn assets/stackrr.icns.
#
# UNIVERSAL=1 builds one binary for Apple Silicon and Intel Macs. It needs both Rust targets:
# rustup target add aarch64-apple-darwin x86_64-apple-darwin
set -eu
cd "$(dirname "$0")/.."

# The Info.plist's minimum, also for the C code in dependencies.
export MACOSX_DEPLOYMENT_TARGET=11.0
if [ "${UNIVERSAL:-0}" = 1 ]; then
    for target in aarch64-apple-darwin x86_64-apple-darwin; do
        cargo build --release -p stackrr-gui --target $target
    done
    bin=target/release/stackrr-universal
    lipo -create -output "$bin" target/aarch64-apple-darwin/release/stackrr-gui target/x86_64-apple-darwin/release/stackrr-gui
else
    cargo build --release -p stackrr-gui
    bin=target/release/stackrr-gui
fi
version=$(cargo pkgid -p stackrr-gui | sed 's/.*[#@]//')
app=target/release/stackrr.app
rm -rf "$app"
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"
cp "$bin" "$app/Contents/MacOS/stackrr"

# When xcode-select points at the Command Line Tools, take actool from /Applications/Xcode.app
# (cargo has already run, so only actool sees this).
xcode=/Applications/Xcode.app/Contents/Developer
if ! xcrun --find actool >/dev/null 2>&1 && DEVELOPER_DIR=$xcode xcrun --find actool >/dev/null 2>&1; then
    export DEVELOPER_DIR=$xcode
fi
if xcrun --find actool >/dev/null 2>&1; then
    # actool prints its errors on stdout
    if ! out=$(xcrun actool assets/stackrr.icon --compile "$app/Contents/Resources" \
        --app-icon stackrr --include-all-app-icons --enable-on-demand-resources NO \
        --development-region en --target-device mac --platform macosx --minimum-deployment-target 11.0 \
        --output-partial-info-plist target/release/stackrr-icon.plist \
        --output-format human-readable-text --warnings --errors 2>&1); then
        echo "$out" >&2
        exit 1
    fi
else
    echo "actool not found (Xcode 26 or newer, license accepted): using the pre-drawn assets/stackrr.icns" >&2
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
    <key>NSHumanReadableCopyright</key><string>&#xA9; 2026 bj4rnee</string>
    <key>UTExportedTypeDeclarations</key>
    <array>
        <dict>
            <key>UTTypeIdentifier</key><string>io.github.bj4rnee.stackrr.project</string>
            <key>UTTypeDescription</key><string>stackrr Project</string>
            <key>UTTypeConformsTo</key><array><string>public.data</string><string>public.content</string></array>
            <key>UTTypeTagSpecification</key>
            <dict><key>public.filename-extension</key><array><string>stackrr</string></array></dict>
        </dict>
    </array>
    <key>CFBundleDocumentTypes</key>
    <array>
        <dict>
            <key>CFBundleTypeName</key><string>stackrr Project</string>
            <key>CFBundleTypeRole</key><string>Editor</string>
            <key>CFBundleTypeIconSystemGenerated</key><true/>
            <key>LSHandlerRank</key><string>Owner</string>
            <key>LSItemContentTypes</key><array><string>io.github.bj4rnee.stackrr.project</string></array>
        </dict>
    </array>
</dict>
</plist>
PLIST

# License texts. package-release.sh writes the third-party notices before it calls this script.
cp LICENSE "$app/Contents/Resources/LICENSE.txt"
if [ -f target/THIRD-PARTY-LICENSES.txt ]; then
    cp target/THIRD-PARTY-LICENSES.txt "$app/Contents/Resources/"
fi

# Ad hoc sign, without a Developer ID: macOS asks once ("Open Anyway") instead of calling a copy from
# elsewhere damaged.
codesign --force --sign - "$app"
echo "$app"
