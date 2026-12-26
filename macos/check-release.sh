#!/bin/bash
# Check a release package before it is published: the version, the build and
# the commit inside it, both architectures, the signatures, the notarization
# and that the embedded engine starts. Changes nothing.
#
#   macos/check-release.sh <file.dmg> <version> <build>
set -euo pipefail
export PATH=/usr/bin:/bin:/usr/sbin:/sbin
DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
fail() { echo "check-release.sh: $*" >&2; exit 1; }

DMG="${1:?usage: check-release.sh <file.dmg> <version> <build>}"
VERSION="${2:?version}"
BUILD="${3:?build}"
[[ -f "$DMG" ]] || fail "no $DMG; run make release-build"
COMMIT="$(git -C "$DIR" rev-parse HEAD)"

xcrun stapler validate -q "$DMG" || fail "the image has no notarization ticket"
spctl --assess --type open --context context:primary-signature --verbose=2 "$DMG"

MOUNT=$(mktemp -d "${TMPDIR:-/tmp}/ai-usagebar-check.XXXXXXXX")
cleanup() { hdiutil detach -quiet "$MOUNT" 2>/dev/null || true; rmdir "$MOUNT"; }
trap cleanup EXIT
hdiutil attach -quiet -nobrowse -readonly -mountpoint "$MOUNT" "$DMG"
APP="$MOUNT/AI Usage Bar.app"
spctl --assess --type execute --verbose=2 "$APP"
codesign --verify --deep --strict "$APP"

plist() { plutil -extract "$1" raw -o - "$APP/Contents/Info.plist"; }
expect() { [[ "$2" == "$3" ]] || fail "$1 is '$2', expected '$3'"; }
expect "the version" "$(plist CFBundleShortVersionString)" "$VERSION"
expect "the build" "$(plist CFBundleVersion)" "$BUILD"
expect "the commit" "$(plist GitCommit)" "$COMMIT"
for tool in ai-usagebar-menubar ai-usagebar ai-usagebar-tui; do
    file="$APP/Contents/MacOS/$tool"
    for arch in arm64 x86_64; do
        lipo "$file" -verify_arch "$arch" || fail "$tool has no $arch code"
        minimum="$(vtool -arch "$arch" -show-build "$file" | awk '$1 == "minos" { print $2 }')"
        expect "$tool's minimum macOS ($arch)" "$minimum" 13.0
    done
    if strings -a -arch all "$file" | grep -F -m1 "$HOME/" >/dev/null; then fail "$tool names a folder of this Mac"; fi
done
# Prefer native code even if the caller runs under Rosetta. Both slices were
# verified above, so only an Intel Mac needs the x86_64 fallback.
/usr/bin/arch -arm64 -x86_64 "$APP/Contents/MacOS/ai-usagebar" --help >/dev/null \
    || fail "the engine does not start"
echo "✓ ${DMG##*/}: $VERSION (build $BUILD), universal, notarized, built from ${COMMIT:0:12}"
