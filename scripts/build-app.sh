#!/bin/sh
# Build the harness Mac app (harness.app) from source.
#
#   scripts/build-app.sh            build it into target/release/bundle/harness.app
#   scripts/build-app.sh --install  …and install it in /Applications (or ~/Applications)
#
# The app bundle also carries the `harness` command-line program, which it uses to start
# the background daemon, so it always matches the app's version.
set -eu
cd "$(dirname "$0")/.."

cargo build --release -p harness -p harness-app

VERSION=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
APP=target/release/bundle/harness.app
rm -rf "$APP"
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources"
cp target/release/harness-app "$APP/Contents/MacOS/harness-app"
cp target/release/harness "$APP/Contents/MacOS/harness"
cp crates/harness-app/icons/icon.icns "$APP/Contents/Resources/icon.icns"
cat > "$APP/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleName</key><string>harness</string>
  <key>CFBundleDisplayName</key><string>harness</string>
  <key>CFBundleIdentifier</key><string>dev.harness.app</string>
  <key>CFBundleExecutable</key><string>harness-app</string>
  <key>CFBundleIconFile</key><string>icon</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleShortVersionString</key><string>$VERSION</string>
  <key>CFBundleVersion</key><string>$VERSION</string>
  <key>LSMinimumSystemVersion</key><string>11.0</string>
  <key>LSApplicationCategoryType</key><string>public.app-category.developer-tools</string>
  <key>NSHighResolutionCapable</key><true/>
  <key>NSSupportsAutomaticGraphicsSwitching</key><true/>
</dict>
</plist>
PLIST
# Ad-hoc signature: enough to run on this Mac (and for notifications).
codesign --force --deep --sign - "$APP" >/dev/null
echo "built $APP"

if [ "${1:-}" = "--install" ]; then
  if [ -w /Applications ]; then DEST=/Applications; else DEST="$HOME/Applications"; mkdir -p "$DEST"; fi
  # Replace a running copy: quitting the app never stops a session.
  if pgrep -f "$DEST/harness.app/Contents/MacOS/harness-app" >/dev/null 2>&1; then
    osascript -e 'tell application id "dev.harness.app" to quit' >/dev/null 2>&1 || true
    sleep 1
  fi
  rm -rf "$DEST/harness.app"
  ditto "$APP" "$DEST/harness.app"
  echo "installed $DEST/harness.app — open it with: harness app"
fi
