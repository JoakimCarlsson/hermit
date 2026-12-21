#!/usr/bin/env bash
# bundle-macos.sh: wraps a built `hermit` helper into the app bundle CEF needs
# on macOS.
#
# Arguments:
#   $1  directory holding the built `hermit` executable (build/debug,
#       build/release, ...); hermit.app is written next to it.
#   $2  CEF runtime directory holding "Chromium Embedded Framework.framework"
#       (the cef_macos_<arch> directory below $CEF_PATH/<cef-version>/).
#
# Output: <dir>/hermit.app with the helper as Contents/MacOS/hermit, the CEF
# framework in Contents/Frameworks and the five "hermit Helper*.app"
# subprocess bundles next to it, all ad-hoc signed.
#
# Exit status: 0 on success, 1 on a missing input or a failed step.

set -euo pipefail

dir="${1:?usage: bundle-macos.sh <build-dir> <cef-dir>}"
cef="${2:?usage: bundle-macos.sh <build-dir> <cef-dir>}"
framework="Chromium Embedded Framework.framework"
identifier="dev.hermit.hermit"

[ -f "$dir/hermit" ] || { echo "no $dir/hermit; build it first" >&2; exit 1; }
[ -d "$cef/$framework" ] || { echo "no $framework in $cef" >&2; exit 1; }

# write_plist: writes an Info.plist.
#   $1 path of the Info.plist, $2 executable name, $3 bundle identifier.
write_plist() {
  cat >"$1" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleExecutable</key><string>$2</string>
  <key>CFBundleIdentifier</key><string>$3</string>
  <key>CFBundleName</key><string>$2</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleInfoDictionaryVersion</key><string>6.0</string>
  <key>CFBundleShortVersionString</key><string>1.0</string>
  <key>LSMinimumSystemVersion</key><string>11.0</string>
  <key>LSUIElement</key><string>1</string>
  <key>NSSupportsAutomaticGraphicsSwitching</key><true/>
</dict>
</plist>
EOF
}

app="$dir/hermit.app"
rm -rf "$app"
mkdir -p "$app/Contents/MacOS" "$app/Contents/Frameworks" "$app/Contents/Resources"
cp "$dir/hermit" "$app/Contents/MacOS/hermit"
write_plist "$app/Contents/Info.plist" hermit "$identifier"
cp -R "$cef/$framework" "$app/Contents/Frameworks/"

for kind in "" " (GPU)" " (Renderer)" " (Plugin)" " (Alerts)"; do
  name="hermit Helper$kind"
  suffix="$(printf '%s' "$kind" | tr -d ' ()' | tr '[:upper:]' '[:lower:]')"
  helper="$app/Contents/Frameworks/$name.app"
  mkdir -p "$helper/Contents/MacOS"
  cp "$dir/hermit" "$helper/Contents/MacOS/$name"
  write_plist "$helper/Contents/Info.plist" "$name" "$identifier.helper${suffix:+.$suffix}"
done

codesign --force --deep --sign - "$app"
echo "bundled $app"
