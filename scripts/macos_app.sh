#!/usr/bin/env bash
# Install ~/Applications/Herdr.app, which gives herdr an identity macOS can
# attach the Local Network permission to. Without it, programs in panes get
# "No route to host" for LAN addresses and macOS never asks (herdr#808).
#
# macOS matches the app to the running server by the binary's UUID, so this has
# to run again after every build. The app itself does not need to be opened.
#
# Usage: scripts/macos_app.sh SIGNED_BINARY SIGNING_IDENTITY
set -euo pipefail

bin="$1"
identity="$2"
id="${HERDR_CODESIGN_ID:-dev.herdr}"
app="$HOME/Applications/Herdr.app"
version="$("$bin" --version | awk '{print $2}')"

mkdir -p "$app/Contents/MacOS"
# Replace rather than overwrite: the old file may be running.
cp "$bin" "$app/Contents/MacOS/herdr.new"
mv -f "$app/Contents/MacOS/herdr.new" "$app/Contents/MacOS/herdr"
cat >"$app/Contents/Info.plist" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
	<key>CFBundleIdentifier</key><string>$id</string>
	<key>CFBundleName</key><string>Herdr</string>
	<key>CFBundleDisplayName</key><string>Herdr</string>
	<key>CFBundleExecutable</key><string>herdr</string>
	<key>CFBundlePackageType</key><string>APPL</string>
	<key>CFBundleShortVersionString</key><string>$version</string>
	<key>CFBundleVersion</key><string>$version</string>
	<key>LSUIElement</key><true/>
	<key>NSLocalNetworkUsageDescription</key><string>Programs running in Herdr panes connect to devices on your local network.</string>
</dict>
</plist>
EOF
codesign --force --sign "$identity" --identifier "$id" "$app"
codesign --verify --strict "$app"
/System/Library/Frameworks/CoreServices.framework/Frameworks/LaunchServices.framework/Support/lsregister -f "$app"
echo "installed $app"
