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
- Run `claude` once so its OAuth creds are in the login **Keychain**; the engine
  reads them there after you grant access.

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
