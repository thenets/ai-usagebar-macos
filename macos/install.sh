#!/bin/bash
# Full install: build Rust engine, bundle macOS app, deploy to /Applications, restart.
set -euo pipefail
export PATH=/usr/bin:/bin:/usr/sbin:/sbin
unset CDPATH
DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ROOT="$(dirname "$DIR")"
APP="/Applications/AI Usage Bar.app"

if (( EUID == 0 )); then
    echo "Run the installer as the user who will use AI Usage Bar." >&2
    exit 1
fi

CARGO=
for candidate in "$HOME/.cargo/bin/cargo" /opt/homebrew/bin/cargo /usr/local/bin/cargo; do
    if [[ -f "$candidate" && -x "$candidate" ]]; then
        CARGO=$candidate
        break
    fi
done
if [[ -z "$CARGO" ]]; then
    echo "Cargo was not found in ~/.cargo/bin or the standard Homebrew locations." >&2
    exit 1
fi

echo "=== 1/4 Installing Rust engine ==="
PATH="$PATH:${CARGO%/*}" "$CARGO" install --locked --path "$ROOT"

echo "=== 2/4 Bundling AI Usage Bar.app ==="
"$DIR/bundle.sh"

echo "=== 3/4 Deploying to /Applications ==="
STAGE=$(mktemp -d /Applications/.ai-usagebar-install.XXXXXXXX)
launched=false
cleanup() {
    if [[ -e "$STAGE/previous.app" && "$launched" != true ]]; then
        if [[ -e "$APP" || -L "$APP" ]] || ! mv -fh "$STAGE/previous.app" "$APP"; then
            echo "Previous application retained at $STAGE/previous.app" >&2
            return
        fi
    fi
    rm -rf "$STAGE"
}
trap cleanup EXIT
trap 'exit 1' HUP INT TERM

/usr/bin/ditto "$DIR/AI Usage Bar.app" "$STAGE/new.app"
/usr/bin/codesign --verify --strict "$STAGE/new.app"
if [[ -L "$APP" || ( -e "$APP" && ! -d "$APP" ) ]]; then
    echo "Expected an application bundle at $APP." >&2
    exit 1
fi
if [[ -d "$APP" ]]; then
    mv -fh "$APP" "$STAGE/previous.app"
fi
mv -fh "$STAGE/new.app" "$APP"

echo "=== 4/4 Restarting ==="
pkill -x -f -u "$EUID" '/Applications/AI Usage Bar[.]app/Contents/MacOS/ai-usagebar-menubar' 2>/dev/null || true
sleep 1
open "$APP"
launched=true
echo "✓ Done"
