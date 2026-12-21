#!/usr/bin/env bash
# Build the native app and this Mac's daemon in release mode and install the app as ~/Applications/Turtwig.app.
# ABOX_TRIAL=1 (an install tried in a throwaway HOME): the app gets an id of its own and no abox:// links, so macOS never
# takes it for the Turtwig in use.
set -euo pipefail
cd "$(dirname "$0")/.."
export PATH="$HOME/.cargo/bin:$PATH"
# With the extensions this box's layers need, so an update never takes one away (bin/ext).
../bin/ext cargo build --release -p agent-box-app -p agent-boxd || {
  # The app stays the one you have. An updater from before extensions may have left a daemon without them, though.
  ../bin/ext cargo build --release -p agent-boxd && ../bin/ext renew-daemon
  exit 1
}
app="$HOME/Applications/Turtwig.app"
# The app was a.box (and Agent Box) before the fork; clear those bundles too.
rm -rf "$app" "$HOME/Applications/a.box.app" "$HOME/Applications/Agent Box.app"
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"
cp target/release/agent-box "$app/Contents/MacOS/Turtwig"
# Which commit this is, for inspect.json and `bin/core status`.
printf '{"sha": "%s"}\n' "$(git rev-parse HEAD)" > "$app/Contents/Resources/build.json"
# The bundle icon comes from the settings' logo, like the Dock icon the running app shows.
iconset=$(mktemp -d)/AppIcon.iconset
"$app/Contents/MacOS/Turtwig" --iconset "$iconset" && iconutil -c icns "$iconset" -o "$app/Contents/Resources/AppIcon.icns"
cat > "$app/Contents/Info.plist" << 'PLIST'
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleName</key><string>Turtwig</string>
  <key>CFBundleDisplayName</key><string>Turtwig</string>
  <key>CFBundleIdentifier</key><string>com.jarron.turtwig</string>
  <key>CFBundleIconFile</key><string>AppIcon</string>
  <key>CFBundleExecutable</key><string>Turtwig</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleShortVersionString</key><string>2.0</string>
  <key>LSMinimumSystemVersion</key><string>14.0</string>
  <key>NSHighResolutionCapable</key><true/>
  <key>NSMicrophoneUsageDescription</key><string>Turtwig listens while you dictate a message.</string>
  <key>CFBundleURLTypes</key>
  <array>
    <dict>
      <key>CFBundleURLName</key><string>com.jarron.turtwig</string>
      <key>CFBundleURLSchemes</key><array><string>abox</string></array>
    </dict>
  </array>
</dict>
</plist>
PLIST
if [ -n "${ABOX_TRIAL:-}" ]; then
  /usr/libexec/PlistBuddy -c "Set :CFBundleIdentifier com.jarron.turtwig.trial" -c "Delete :CFBundleURLTypes" "$app/Contents/Info.plist"
fi
# A real (even self-signed) signature lets macOS show its notifications and Dock badge; ad-hoc can't.
identity=$(security find-identity -p codesigning 2> /dev/null | awk -F'"' '/Turtwig Local Signing/ {print $2; exit}')
# allow-jit lets wasmtime compile scripts to machine code.
codesign --force --sign "${identity:--}" --entitlements app/entitlements.plist "$app" > /dev/null 2>&1
# Registers the abox:// scheme now, so the store's "Connect your box" link opens this app on first click.
[ -n "${ABOX_TRIAL:-}" ] ||
  /System/Library/Frameworks/CoreServices.framework/Frameworks/LaunchServices.framework/Support/lsregister -f "$app" > /dev/null 2>&1 || true
# A daemon an older updater built first, without the extensions the app now expects of it.
../bin/ext renew-daemon || true
echo "installed $app"
