#!/bin/bash
# Write the pictures of the download page: docs/shots/*.png (the app's real
# views at 2x, over demo-engine.sh's made-up usage) and docs/icon.png.
# Look at each one before committing it.
set -euo pipefail
export PATH=/usr/bin:/bin:/usr/sbin:/sbin
unset CDPATH
DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ROOT="$(cd "$DIR/../.." && pwd)"
STAGE=$(mktemp -d "${TMPDIR:-/tmp}/ai-usagebar-shots.XXXXXXXX")
trap 'find "$STAGE" -depth -delete' EXIT
trap 'exit 1' HUP INT TERM

APP_DEST="$STAGE/app.app" "$ROOT/macos/bundle.sh" >/dev/null
cp "$STAGE/app.app/Contents/Resources/"*Mark.png "$STAGE/"
swiftc -parse-as-library -D SECURITY_TESTS "$ROOT/macos/AIUsageBar.swift" "$DIR/Shots.swift" -o "$STAGE/shots"

mkdir -p "$ROOT/docs/shots"
# Arguments override the settings for this process only (NSArgumentDomain).
"$STAGE/shots" "$ROOT/docs/shots" -binaryPath "$DIR/demo-engine.sh" -claudeStatusLineEngine ""

iconutil -c iconset "$STAGE/app.app/Contents/Resources/AppIcon.icns" -o "$STAGE/icon.iconset"
sips -z 512 512 "$STAGE/icon.iconset/icon_512x512.png" --out "$ROOT/docs/icon.png" >/dev/null
ls -l "$ROOT/docs/shots" "$ROOT/docs/icon.png"
