#!/bin/bash
# Package the menu bar app into a proper "AI Usage Bar.app" bundle — no Xcode.
# The bundle can be dragged to /Applications and toggled from the app's own
# "Open at Login" item (SMAppService) or System Settings › Login Items.
#
# macos/release.sh sets these; a local build needs none of them:
#   APP_VERSION, APP_BUILD   CFBundleShortVersionString and CFBundleVersion
#   APP_COMMIT               the commit it is built from (Info.plist GitCommit)
#   APP_DEST                 where the bundle goes
#   ENGINE_DIR               a folder whose ai-usagebar and ai-usagebar-tui are
#                            embedded beside the app's executable
#   NOTICES_FILE             the licenses of the embedded engine's crates
#   MACOS_SIGN_IDENTITY      a certificate; also turns the hardened runtime on
set -euo pipefail
export PATH=/usr/bin:/bin:/usr/sbin:/sbin
unset CDPATH
DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"

APP_NAME="AI Usage Bar"
BUNDLE_ID="org.thenets.ai-usagebar-macos"
EXEC="ai-usagebar-menubar"
VERSION="1.1.1"   # the app's version; the engine has its own, in Cargo.toml
VERSION="${APP_VERSION:-$VERSION}"
BUILD="${APP_BUILD:-$VERSION}"
IDENTITY="${MACOS_SIGN_IDENTITY:--}"
DEST="${APP_DEST:-$DIR/$APP_NAME.app}"
STAGE=$(mktemp -d "$DIR/.bundle.XXXXXXXX")
trap 'rm -rf "$STAGE"' EXIT
trap 'exit 1' HUP INT TERM
APP="$STAGE/$APP_NAME.app"

# 1. Build the executable.
"$DIR/build.sh"

# 2. Fresh bundle skeleton.
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources"
cp "$DIR/$EXEC" "$APP/Contents/MacOS/$EXEC"

# Vendor marks: 96 px renderings of the SVGs beside them, for reliable AppKit
# template rendering in the menu bar. They are committed because macOS's own
# SVG reader (sips) distorts CodexMark. After changing one:
#   rsvg-convert -w 96 -h 96 CodexMark.svg -o CodexMark.png
cp "$DIR/Resources/ClaudeCodeMark.png" "$DIR/Resources/CodexMark.png" "$APP/Contents/Resources/"
cp "$DIR/Resources/THIRD_PARTY_NOTICES.md" "$APP/Contents/Resources/"
cp "$DIR/../LICENSE" "$APP/Contents/Resources/LICENSE.txt"

# A release carries the engine, so nothing else has to be installed.
ENGINE=()
if [[ -n "${ENGINE_DIR:-}" ]]; then
    ENGINE=(ai-usagebar ai-usagebar-tui)
    for tool in "${ENGINE[@]}"; do
        /usr/bin/install -m 755 "$ENGINE_DIR/$tool" "$APP/Contents/MacOS/$tool"
    done
    cp "$NOTICES_FILE" "$APP/Contents/Resources/RUST_NOTICES.txt"
fi
COMMIT_KEY=''
if [[ -n "${APP_COMMIT:-}" ]]; then
    COMMIT_KEY="<key>GitCommit</key><string>$APP_COMMIT</string>"
fi

# 3. Render an app icon from an SF Symbol (rounded card + tinted gauge glyph),
#    then pack it into AppIcon.icns via iconutil. Pure AppKit, no assets.
ICONSET="$STAGE/AppIcon.iconset"
mkdir -p "$ICONSET"
GEN="$STAGE/mkicon.swift"
cat > "$GEN" <<'SWIFT'
import AppKit

let outDir = CommandLine.arguments[1]
// (filename, pixel size) — the standard macOS iconset matrix.
let variants: [(String, Int)] = [
    ("icon_16x16", 16), ("icon_16x16@2x", 32),
    ("icon_32x32", 32), ("icon_32x32@2x", 64),
    ("icon_128x128", 128), ("icon_128x128@2x", 256),
    ("icon_256x256", 256), ("icon_256x256@2x", 512),
    ("icon_512x512", 512), ("icon_512x512@2x", 1024),
]
let green = NSColor(srgbRed: 0.596, green: 0.765, blue: 0.475, alpha: 1) // #98c379

func tinted(_ symbol: NSImage, _ color: NSColor) -> NSImage {
    let out = NSImage(size: symbol.size)
    out.lockFocus()
    color.set()
    let r = NSRect(origin: .zero, size: symbol.size)
    r.fill()
    symbol.draw(in: r, from: .zero, operation: .destinationIn, fraction: 1)
    out.unlockFocus()
    return out
}

func makePNG(_ px: Int) -> Data? {
    let side = CGFloat(px)
    let img = NSImage(size: NSSize(width: side, height: side))
    img.lockFocus()
    // Rounded "card" background with a subtle vertical gradient.
    let inset = side * 0.06
    let rect = NSRect(x: inset, y: inset, width: side - 2 * inset, height: side - 2 * inset)
    let path = NSBezierPath(roundedRect: rect, xRadius: side * 0.22, yRadius: side * 0.22)
    let grad = NSGradient(colors: [
        NSColor(srgbRed: 0.17, green: 0.19, blue: 0.23, alpha: 1),
        NSColor(srgbRed: 0.10, green: 0.11, blue: 0.13, alpha: 1),
    ])!
    grad.draw(in: path, angle: -90)
    // Centered, tinted gauge glyph.
    let cfg = NSImage.SymbolConfiguration(pointSize: side * 0.52, weight: .semibold)
    if let base = NSImage(systemSymbolName: "gauge.with.dots.needle.50percent",
                          accessibilityDescription: nil)?.withSymbolConfiguration(cfg) {
        let glyph = tinted(base, green)
        let gs = glyph.size
        glyph.draw(in: NSRect(x: (side - gs.width) / 2, y: (side - gs.height) / 2,
                              width: gs.width, height: gs.height))
    }
    img.unlockFocus()
    guard let tiff = img.tiffRepresentation, let rep = NSBitmapImageRep(data: tiff) else { return nil }
    return rep.representation(using: .png, properties: [:])
}

for (name, px) in variants {
    guard let data = makePNG(px) else { continue }
    try? data.write(to: URL(fileURLWithPath: "\(outDir)/\(name).png"))
}
SWIFT

if /usr/bin/swiftc -O "$GEN" -o "$GEN.bin" 2>/dev/null && "$GEN.bin" "$ICONSET" \
   && iconutil -c icns "$ICONSET" -o "$APP/Contents/Resources/AppIcon.icns" 2>/dev/null; then
    ICON_KEY='<key>CFBundleIconFile</key><string>AppIcon</string>'
    echo "› Icon generated"
else
    ICON_KEY=''
    echo "! Icon generation skipped (bundle still works, just no custom icon)"
fi

# 4. Info.plist — LSUIElement makes it a menu-bar agent (no Dock icon), matching
#    setActivationPolicy(.accessory).
cat > "$APP/Contents/Info.plist" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>CFBundleName</key><string>$APP_NAME</string>
    <key>CFBundleDisplayName</key><string>$APP_NAME</string>
    <key>CFBundleIdentifier</key><string>$BUNDLE_ID</string>
    <key>CFBundleExecutable</key><string>$EXEC</string>
    <key>CFBundlePackageType</key><string>APPL</string>
    <key>CFBundleShortVersionString</key><string>$VERSION</string>
    <key>CFBundleVersion</key><string>$BUILD</string>
    <key>LSMinimumSystemVersion</key><string>13.0</string>
    <key>LSUIElement</key><true/>
    <key>NSHighResolutionCapable</key><true/>
    <key>NSAppleEventsUsageDescription</key><string>Open TUI opens the terminal view of your usage in Terminal.</string>
    $COMMIT_KEY
    $ICON_KEY
</dict>
</plist>
EOF

# 5. PkgInfo + code signature (required for SMAppService login items): ad hoc,
#    or MACOS_SIGN_IDENTITY with the hardened runtime and a secure timestamp,
#    which notarization needs. The embedded engine is signed before the app.
printf 'APPL????' > "$APP/Contents/PkgInfo"
/usr/bin/plutil -lint "$APP/Contents/Info.plist" >/dev/null
if [[ "$IDENTITY" == - ]]; then
    for tool in ${ENGINE[@]+"${ENGINE[@]}"}; do
        /usr/bin/codesign --force --sign - "$APP/Contents/MacOS/$tool"
    done
    /usr/bin/codesign --force --sign - "$APP"
else
    for tool in ${ENGINE[@]+"${ENGINE[@]}"}; do
        /usr/bin/codesign --force --options runtime --timestamp --sign "$IDENTITY" \
            --identifier "$BUNDLE_ID.$tool" "$APP/Contents/MacOS/$tool"
    done
    /usr/bin/codesign --force --options runtime --timestamp --sign "$IDENTITY" \
        --entitlements "$DIR/Resources/AIUsageBar.entitlements" "$APP"
fi
/usr/bin/codesign --verify --deep --strict "$APP"
echo "› Signed: ${IDENTITY/#-/ad hoc}"

rm -rf "$DEST"
mv -fh "$APP" "$DEST"
echo "✓ Built: $DEST"
echo
echo "Run now:            open \"$DEST\""
echo "Install:            cp -R \"$DEST\" /Applications/   # then 'Open at Login' from the dropdown"
