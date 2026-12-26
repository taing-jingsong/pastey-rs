#!/usr/bin/env bash
# Build Pastey, wrap it in a signed app bundle, and optionally launch it.
#
# Usage:  scripts/bundle-macos.sh [--run | --release]
#   --run      also start it
#   --release  the real app, optimised, in target/macos-release/
# Env:    PASTEY_SIGN_IDENTITY  signing identity (default: first Apple Development certificate)
set -euo pipefail
cd "$(dirname "$0")/.."

# "Pastey Dev" has its own ID, so it can run next to the installed app. settings.rs checks the ID.
NAME="Pastey Dev" ID=com.pastey.app.dev FOLDER=target/macos PROFILE=dev BIN=target/debug/pastey
if [[ "${1:-}" == "--release" ]]; then
    NAME=Pastey ID=com.pastey.app FOLDER=target/macos-release PROFILE=release BIN=target/release/pastey
fi
APP="$FOLDER/$NAME.app"
VERSION=$(sed -n 's/^version = "\([0-9.]*\).*/\1/p' Cargo.toml | head -1)

cargo build --bin pastey --profile $PROFILE
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources"
# A new file, not an overwrite: macOS caches signatures per file.
rm -f "$APP/Contents/MacOS/pastey"
cp $BIN "$APP/Contents/MacOS/pastey"
cp assets/Pastey.icns "$APP/Contents/Resources/Pastey.icns"

cat > "$APP/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>CFBundleIdentifier</key>         <string>$ID</string>
    <key>CFBundleName</key>               <string>$NAME</string>
    <key>CFBundleExecutable</key>         <string>pastey</string>
    <key>CFBundleIconFile</key>           <string>Pastey</string>
    <key>CFBundlePackageType</key>        <string>APPL</string>
    <key>CFBundleShortVersionString</key> <string>$VERSION</string>
    <key>CFBundleVersion</key>            <string>1</string>
    <key>LSMinimumSystemVersion</key>     <string>13.0</string>
    <key>LSUIElement</key>                <true/>
</dict>
</plist>
PLIST
plutil -lint -s "$APP/Contents/Info.plist"

# Always the same certificate: a different signature makes macOS drop granted permissions.
SIGN_ID="${PASTEY_SIGN_IDENTITY:-$(security find-identity -v -p codesigning | awk '/"Apple Development:/{print $2; exit}')}"
if [[ -z "$SIGN_ID" ]]; then
    SIGN_ID=-
    echo "WARNING: no certificate, signed ad hoc: macOS forgets permissions on every build." >&2
fi
codesign --force --sign "$SIGN_ID" --identifier "$ID" "$APP"
echo "Built $APP"

if [[ "${1:-}" == "--run" ]]; then
    # Outside ~/Documents: macOS refuses to launch an app whose output goes to a protected folder.
    LOG="${TMPDIR:-/tmp/}pastey-dev.log"
    : > "$LOG"
    open -n --stdout "$LOG" --stderr "$LOG" "$APP"
    echo "Log: $LOG"
fi
