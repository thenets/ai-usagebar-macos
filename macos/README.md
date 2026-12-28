# AI Usage Bar — macOS menu bar app

The native macOS menu bar app of
[`ai-usagebar-macos`](../README.md). It shows weekly usage for **Claude Code**
and **Codex** next to the clock. Click to see gauges and reset countdowns.

Built with **native macOS UI components**: SwiftUI
[`MenuBarExtra`](https://developer.apple.com/documentation/swiftui/menubarextra)
with a `.window` popover, and per-window
[`Gauge`](https://developer.apple.com/documentation/swiftui/gauge)s in the
`.accessoryLinearCapacity` style — real system controls, not text bars. A single
Swift file (`AIUsageBar.swift`); no Xcode project.

> **Installing?** Follow the step-by-step in **[INSTALL.md](INSTALL.md)**.

## Requirements

- **macOS 13+ (Ventura)** — `MenuBarExtra` and `Gauge` are macOS 13.0 APIs.
- **Command Line Tools** (`xcode-select --install`) for `swiftc`.
- The `ai-usagebar` engine binary on the Mac. Build it from this repo:
  `cargo install --locked --path ..` (lands in `~/.cargo/bin`) — see the
  [main README](../README.md).
- Sign in with `claude`. Choose the [status line](#claude-code-status-line)
  for credential-free usage or grant Keychain access for detailed usage.

## Build & run

```bash
cd macos
./build.sh                 # swiftc -O -parse-as-library AIUsageBar.swift → ./ai-usagebar-menubar
./ai-usagebar-menubar &    # appears in the menu bar (no Dock icon)
```

### As a proper `.app` bundle

```bash
./bundle.sh                # → "AI Usage Bar.app" (generated icon + Info.plist, ad-hoc signed)
open "AI Usage Bar.app"
cp -R "AI Usage Bar.app" /Applications/    # optional — then toggle "Open at Login"
```

Start at login: use the **Open at Login** item in the dropdown (native
`SMAppService` Login Item — works from the `.app` bundle), or the LaunchAgent:

```bash
./install-agent.sh         # installs a LaunchAgent (RunAtLoad)
```

> This build uses an ad-hoc signature. If Gatekeeper raises an alert, stop and
> verify the source and build environment before trying to launch the app again.

## Configuration

Settings persist in `UserDefaults` under `org.thenets.ai-usagebar-macos` and
apply **live** — gauges re-tint and windows show/hide the moment you change a
setting:

```bash
defaults write org.thenets.ai-usagebar-macos showExtra -bool true
defaults write org.thenets.ai-usagebar-macos interval  -int  60
```

| Key | Default | Notes |
|---|---|---|
| `showWeekly` / `showSonnet` / `showExtra` | on / on / off | which windows appear as gauges |
| `colorLow` / `colorMid` / `colorHigh` / `colorCritical` | One Dark | gauge tint per severity (≥90 / ≥75 / ≥50 / else) |
| `interval` | 30 | refresh seconds (5–3600) |
| `binaryPath` | auto | empty = the engine inside a downloaded app, then `~/.cargo/bin`, `/opt/homebrew/bin`, `/usr/local/bin` |

Set `binaryPath` to an absolute path to a trusted `ai-usagebar` executable
for a custom install location. The executable and directories in its path
(including symlink targets) must be owned by you or root and must have group
and other write permissions disabled. The app also rejects ACL entries that
grant permission to modify the executable or route to it. An invalid configured
path produces an error in the menu bar. **Open TUI** uses the same search directories for
`ai-usagebar-tui`.

The menu-bar logos and percentages adapt to a light or dark menu bar
automatically. The configurable colors tint the gauge fills in the dropdown.

## How it works

Runs `ai-usagebar --vendor <v> --json`, parses the
JSON snapshot, and renders each usage window as a native SwiftUI `Gauge`
(`.accessoryLinearCapacity`) tinted by severity. The subprocess runs **off the
main thread** (`DispatchQueue.global` → back to `@MainActor` for UI), so the UI
never blocks. The app is a `MenuBarExtra` scene with
`.setActivationPolicy(.accessory)` — a menu-bar agent with no Dock icon.

The two providers poll independently. If a login expires, credentials go
missing or Claude needs Keychain access, a small **!** appears on the affected
logo. The menu bar keeps the last visible weekly percentage in memory for
30 minutes from the first failed credential check. Retries do not restart the
timer. A successful reading removes the badge and updates the percentage.

The dropdown clears that provider's details immediately. Other failures and
detected session changes clear the percentage too. The app accepts cached
fallback snapshots only when the engine verifies the session and the data is
less than two minutes old. Replacing the engine clears both readings. Update
the engine and the menu bar together for the full set of checks.

## Claude Code status line

1. Install the app and engine together. Open the menu bar and select
   **Use Claude Code status line…**. Confirm **Use Status Line**.
2. Send a message in a trusted Claude Code terminal session. Claude supplies
   [rate limits](https://code.claude.com/docs/en/statusline#rate-limit-usage)
   after the first response on supported plans. A project or managed setting
   can override your user status line.
3. Open the menu to see the last observation time and available weekly and
   five-hour gauges. Only the weekly value appears next to the clock.

The app updates the `statusLine` command in `~/.claude/settings.json`. If
you already have a command, the helper passes its input through unchanged.
Otherwise you get a simple terminal line with both available percentages.
Choose **Use Keychain for all Claude usage…** to undo the integration before moving or
uninstalling the app. Setup expects the default user settings path and a
regular JSON file owned by you.

By default, status line mode skips Claude login access. **Refresh now** rereads
the local observation. Codex continues to poll normally. The standalone CLI
and TUI keep their own login behavior.

Each window disappears at its reset or 30 minutes after the last valid
observation, whichever comes first. Claude may report either window alone.
The latest reporting session wins across terminals. The status line cannot
verify account changes or track usage from other clients while the terminal
is idle.

### Add detailed quotas

With the status line enabled, check **Quota details via Keychain** in the
menu to use hybrid mode. While the status line has a weekly reading, the
menu bar and weekly gauge show the percentage of the weekly limit used by
**Claude Code**. If that product reading is missing or stale, both fall back
to the status line’s weekly total. The reset countdown and five-hour gauge
still come from the status line.

The engine silently checks Claude's login for extra
details, even when no recent status line reading is available. Claude Duet
shows its contribution to the weekly limit. Fable has its own weekly quota.
Hybrid mode shows all reported products and model quotas, including values
below 2%. The display settings still apply.

If macOS needs permission, **Authorize quota details…** requests access
without removing the status line. Only clicking that button can open a
Keychain dialog. Previously available details stay in memory with a stale
label for up to 30 minutes after access is lost. Silent retries cannot
extend this deadline. A successful read replaces them. Signing out, a
detected session change or unchecking **Quota details via Keychain** clears
the details. Unchecking it also stops Claude engine polling.

## Claude Keychain access

Startup, timers, **Refresh now**, and `--watch` all run silently. If macOS
requires consent, select **Authorize Claude…**. The app waits for the system
dialog without restarting the request every 30 seconds. Codex keeps polling.
Denying or canceling lets you try again from the menu. The app does not edit
the Keychain access list or save your password.

The command line equivalent is `ai-usagebar --vendor anthropic --keychain authorize`.
In the TUI, press lowercase `r` on the Claude tab. macOS can treat the TUI
and menu bar engine as separate executables.

## Swift security regression checks

From `macos/`, compile and run the local fixture checks. The test entry point
does not open the menu bar app, contact APIs, or read usage credentials.

```bash
scratch=$(mktemp -d "$PWD/.security-checks.XXXXXXXX")
swiftc -parse-as-library -D SECURITY_TESTS AIUsageBar.swift Tests/SecurityChecks.swift -o "$scratch/security-checks"
"$scratch/security-checks" "$scratch"
rm "$scratch/security-checks"
rmdir "$scratch"
```
