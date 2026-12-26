#!/bin/bash
# Build the ai-usagebar menu bar app (single-file, no Xcode project).
# UNIVERSAL=1 builds arm64 + x86_64 for macOS 13 and later (macos/release.sh);
# the default is this Mac's architecture and macOS version.
set -euo pipefail
export PATH=/usr/bin:/bin:/usr/sbin:/sbin
unset CDPATH
DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"

/usr/bin/xcode-select -p >/dev/null 2>&1 || {
    echo "swiftc não encontrado. Instale as Command Line Tools:" >&2
    echo "  xcode-select --install" >&2
    exit 1
}

STAGE=$(mktemp -d "$DIR/.build.XXXXXXXX")
trap 'rm -rf "$STAGE"' EXIT
trap 'exit 1' HUP INT TERM

echo "› Building (swiftc -O)…"
# -parse-as-library: single-file SwiftUI @main app (no top-level script code).
if [[ "${UNIVERSAL:-}" == 1 ]]; then
    for arch in arm64 x86_64; do
        /usr/bin/swiftc -O -parse-as-library -target "$arch-apple-macos13.0" \
            "$DIR/AIUsageBar.swift" -o "$STAGE/$arch"
    done
    /usr/bin/lipo -create "$STAGE/arm64" "$STAGE/x86_64" -output "$STAGE/ai-usagebar-menubar"
else
    /usr/bin/swiftc -O -parse-as-library "$DIR/AIUsageBar.swift" -o "$STAGE/ai-usagebar-menubar"
fi
if [[ -d "$DIR/ai-usagebar-menubar" && ! -L "$DIR/ai-usagebar-menubar" ]]; then
    echo "Expected a file at $DIR/ai-usagebar-menubar" >&2
    exit 1
fi
mv -fh "$STAGE/ai-usagebar-menubar" "$DIR/ai-usagebar-menubar"
echo "✓ Built: $DIR/ai-usagebar-menubar"
echo
echo "Rodar agora:        $DIR/ai-usagebar-menubar &"
echo "Subir no login:     $DIR/install-agent.sh"
