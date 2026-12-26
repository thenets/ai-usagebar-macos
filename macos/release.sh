#!/bin/bash
# Build the release package macos/dist/AIUsageBar-<version>.dmg: a universal
# app (macOS 13+) with the usage engine inside, signed with a Developer ID
# certificate, notarized and stapled. docs/release.md has the whole procedure.
#
#   MACOS_NOTARY_PROFILE=<notarytool keychain profile> macos/release.sh <version> <build>
#
# MACOS_SIGN_IDENTITY names the certificate (default: the keychain's only
# "Developer ID Application" one). There is no unsigned mode on purpose:
# Gatekeeper refuses a download that is not notarized.
set -euo pipefail
unset CDPATH
export PATH="$HOME/.cargo/bin:/usr/bin:/bin:/usr/sbin:/sbin"
DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ROOT="$(dirname "$DIR")"
fail() { echo "release.sh: $*" >&2; exit 1; }

VERSION="${1:-}"
BUILD="${2:-}"
[[ "$VERSION" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]] || fail "the version must be like 1.2.3 (got '$VERSION')"
[[ "$BUILD" =~ ^[1-9][0-9]*$ ]] || fail "the build must be a number (got '$BUILD')"
[[ -n "${MACOS_NOTARY_PROFILE:-}" ]] || fail "set MACOS_NOTARY_PROFILE to a notarytool keychain profile (docs/release.md)"
[[ -z "$(git -C "$ROOT" status --porcelain)" ]] || fail "commit first: the package records the commit it is built from"
export MACOS_SIGN_IDENTITY="${MACOS_SIGN_IDENTITY:-Developer ID Application}"

STAGE=$(mktemp -d "${TMPDIR:-/tmp}/ai-usagebar-release.XXXXXXXX")
trap 'find "$STAGE" -depth -delete' EXIT
trap 'exit 1' HUP INT TERM

echo "=== 1/4 The engine (arm64 and x86_64) ==="
# The deployment target is the app's; the remaps keep this machine's folder
# names out of the public binary's panic messages.
export MACOSX_DEPLOYMENT_TARGET=13.0
export RUSTFLAGS="--remap-path-prefix=$ROOT=/src --remap-path-prefix=${CARGO_HOME:-$HOME/.cargo}=/cargo"
TARGETS=(aarch64-apple-darwin x86_64-apple-darwin)
OUT="$ROOT/target/release-package"
for target in "${TARGETS[@]}"; do
    (cd "$ROOT" && cargo build --locked --release --bins --target "$target" --target-dir "$OUT")
done
mkdir "$STAGE/engine"
for tool in ai-usagebar ai-usagebar-tui; do
    lipo -create "$OUT/${TARGETS[0]}/release/$tool" "$OUT/${TARGETS[1]}/release/$tool" -output "$STAGE/engine/$tool"
done
"$DIR/rust-notices.py" > "$STAGE/RUST_NOTICES.txt"

echo "=== 2/4 The app ==="
mkdir "$STAGE/image"
UNIVERSAL=1 APP_VERSION="$VERSION" APP_BUILD="$BUILD" \
    APP_COMMIT="$(git -C "$ROOT" rev-parse HEAD)" \
    APP_DEST="$STAGE/image/AI Usage Bar.app" \
    ENGINE_DIR="$STAGE/engine" NOTICES_FILE="$STAGE/RUST_NOTICES.txt" "$DIR/bundle.sh"
[[ -f "$STAGE/image/AI Usage Bar.app/Contents/Resources/AppIcon.icns" ]] || fail "the app has no icon"

echo "=== 3/4 The disk image ==="
ln -s /Applications "$STAGE/image/Applications"
DMG="$STAGE/AIUsageBar-$VERSION.dmg"
hdiutil create -quiet -fs HFS+ -format UDZO -volname "AI Usage Bar" -srcfolder "$STAGE/image" "$DMG"
codesign --force --timestamp --sign "$MACOS_SIGN_IDENTITY" "$DMG"

echo "=== 4/4 Notarizing (waits for Apple, usually a few minutes) ==="
xcrun notarytool submit "$DMG" --keychain-profile "$MACOS_NOTARY_PROFILE" --wait --output-format json > "$STAGE/submit.json" || true
if [[ "$(plutil -extract status raw -o - "$STAGE/submit.json" 2>/dev/null)" != Accepted ]]; then
    cat "$STAGE/submit.json" >&2
    id="$(plutil -extract id raw -o - "$STAGE/submit.json" 2>/dev/null)" &&
        xcrun notarytool log "$id" --keychain-profile "$MACOS_NOTARY_PROFILE" >&2
    fail "not notarized"
fi
xcrun stapler staple -q "$DMG"

"$DIR/check-release.sh" "$DMG" "$VERSION" "$BUILD"
mkdir -p "$DIR/dist"
mv -f "$DMG" "$DIR/dist/"
echo "✓ $DIR/dist/AIUsageBar-$VERSION.dmg"
