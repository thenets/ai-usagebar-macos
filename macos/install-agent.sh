#!/bin/bash
# Install the menu bar app as a LaunchAgent so it starts at login.
set -euo pipefail
export PATH=/usr/bin:/bin:/usr/sbin:/sbin
unset CDPATH
DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
BIN="$DIR/ai-usagebar-menubar"
LABEL="org.thenets.ai-usagebar-macos"
AGENT_DIR="$HOME/Library/LaunchAgents"
PLIST="$AGENT_DIR/$LABEL.plist"
SUPPORT_DIR="$HOME/Library/Application Support/$LABEL"
INSTALLED_BIN="$SUPPORT_DIR/ai-usagebar-menubar"
DOMAIN="gui/$EUID"

if (( EUID == 0 )); then
    echo "Run this script as the user who will use AI Usage Bar." >&2
    exit 1
fi
[[ -f "$BIN" && -x "$BIN" && ! -L "$BIN" ]] || {
    echo "Compile primeiro: $DIR/build.sh" >&2
    exit 1
}

umask 077
mkdir -p "$AGENT_DIR" "$SUPPORT_DIR"
check_directory_chain() {
    local directory=$1 owner mode listing
    while [[ -n "$directory" ]]; do
        if [[ ! -d "$directory" || -L "$directory" ]]; then
            return 1
        fi
        read -r owner mode < <(/usr/bin/stat -f '%u %Lp' "$directory")
        if (( (owner != 0 && owner != EUID) || (8#$mode & 022) )); then
            return 1
        fi
        listing=$(LC_ALL=C /bin/ls -lde "$directory") || return 1
        if /usr/bin/grep -Eq '^[[:space:]]*[0-9]+:.* allow ([^,]+,)*(write|append|add_file|add_subdirectory|delete|delete_child|writeattr|writeextattr|writesecurity|chown)(,|$)' <<< "$listing"; then
            return 1
        fi
        directory=${directory%/*}
    done
}
for directory in "$AGENT_DIR" "$SUPPORT_DIR"; do
    if [[ ! -O "$directory" ]] || ! check_directory_chain "$directory"; then
        echo "Expected a protected, user-owned directory at $directory." >&2
        exit 1
    fi
done

STAGE=$(mktemp -d "$AGENT_DIR/.ai-usagebar-agent.XXXXXXXX")
trap 'rm -rf "$STAGE"' EXIT
trap 'exit 1' HUP INT TERM
BINARY_STAGE=$(mktemp -d "$SUPPORT_DIR/.install.XXXXXXXX")
trap 'rm -rf "$STAGE" "$BINARY_STAGE"' EXIT
/usr/bin/install -m 700 "$BIN" "$BINARY_STAGE/ai-usagebar-menubar"
NEW_PLIST="$STAGE/$LABEL.plist"
/usr/bin/plutil -create xml1 "$NEW_PLIST"
/usr/bin/plutil -insert Label -string "$LABEL" "$NEW_PLIST"
/usr/bin/plutil -insert ProgramArguments -xml '<array/>' "$NEW_PLIST"
/usr/bin/plutil -insert ProgramArguments.0 -string "$INSTALLED_BIN" "$NEW_PLIST"
/usr/bin/plutil -insert RunAtLoad -bool YES "$NEW_PLIST"
/usr/bin/plutil -insert ProcessType -string Interactive "$NEW_PLIST"
/usr/bin/plutil -lint "$NEW_PLIST" >/dev/null

if [[ -d "$PLIST" && ! -L "$PLIST" ]]; then
    echo "Expected a plist file at $PLIST." >&2
    exit 1
fi
if [[ -d "$INSTALLED_BIN" && ! -L "$INSTALLED_BIN" ]]; then
    echo "Expected an executable file at $INSTALLED_BIN." >&2
    exit 1
fi
mv -fh "$BINARY_STAGE/ai-usagebar-menubar" "$INSTALLED_BIN"
mv -fh "$NEW_PLIST" "$PLIST"
/bin/launchctl bootout "$DOMAIN/$LABEL" 2>/dev/null || true
/bin/launchctl enable "$DOMAIN/$LABEL"
/bin/launchctl bootstrap "$DOMAIN" "$PLIST"

echo "✓ $LABEL carregado (sobe no login)."
echo "  Parar:     launchctl bootout $DOMAIN/$LABEL"
echo "  Logs:      log stream --predicate 'process == \"ai-usagebar-menubar\"'"
