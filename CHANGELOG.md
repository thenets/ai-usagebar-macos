# Changelog

All notable changes to **ai-usagebar-macos** are documented here. The format is
based on [Keep a Changelog](https://keepachangelog.com/en/1.0.0/).

Release pages: <https://github.com/thenets/ai-usagebar-macos/releases>.

## [Unreleased]

### Added
- When Claude or Codex credentials stop working, the menu bar keeps the last
  weekly percentage for up to 30 minutes and badges the affected logo with **!**.

## [1.0.0] - 2026-12-26

### Added
- **A signed, notarized download** at <https://dist.thenets.org/ai-usagebar/>:
  a universal app (Apple silicon and Intel) with the usage engine inside.
- **Weekly usage by product** for Claude: the dropdown's "This week by
  product" section splits the weekly window into Claude Code, Chats, Cowork,
  Claude Duet and Other, from the usage endpoint's `seven_day_breakdown`.
  Each bar is that product's part of the weekly limit (they share one limit;
  none has a quota of its own). The engine's `--json` snapshot carries it as
  `weekly_breakdown`; Settings → "Show weekly usage by product" hides it.
- **OpenCode Go** subscription usage (`--vendor opencode`): rolling 5-hour,
  weekly and monthly windows from `opencode.ai/zen/go/v1/usage`, in the
  engine. The API key is read from where `opencode auth login` stored it (no
  setup), or `OPENCODE_GO_API_KEY`. The menu bar app shows only Claude and
  Codex.
- **Native macOS menu bar app** (`macos/AIUsageBar.swift`) built with SwiftUI
  `MenuBarExtra` + `Gauge` (`.accessoryLinearCapacity`). Replaces the previous
  Unicode text-bar renderer with genuine native controls.
- Menu bar label shows the **5-hour usage percentage and time-to-reset**
  (e.g. `42% · 3h 51m`).
- Dropdown with per-window gauges (Session / Weekly / Sonnet / Extra) tinted by
  severity, plus **Refresh now**, **Open TUI**, **Open at Login**, and **Quit**.
- **Open at Login** via `SMAppService` (native macOS Login Item).
- `macos/bundle.sh` — packages a self-contained `AI Usage Bar.app` (generated
  icon, `Info.plist`, `LSUIElement`, ad-hoc code-signed) with no Xcode project.

### Changed
- Replaced chrono with Jiff for local times, reset countdowns and vendor timestamps.
- Project renamed to **ai-usagebar-macos** (`org.thenets.ai-usagebar-macos`) and
  refocused as a **macOS-only, self-contained** project: the cross-platform Rust
  usage engine stays in-repo and builds locally (`cargo install --locked --path .`).
- Removed all Linux-specific content (GNOME Shell extension, Waybar/Hyprland/
  Omarchy docs, Arch AUR packaging, Linux release CI).

### Fixed
- The Codex mark in the menu bar was blurred and distorted.

### Security
- Made access to Claude Code and Codex credentials read-only by default.
  Each provider can opt in to token refresh with `allow_token_refresh`.
- Bound usage caches to the active login or API key. Clear rejected usage
  and discard old results when the engine or terminal configuration changes.
- Moved Claude Keychain access into the engine and removed credential-bearing
  command arguments and upstream error text from diagnostics.
- Guarded OAuth write-back during account changes, isolated profile caches,
  and added persistent rate-limit cooldowns.
- Restricted engine selection and Terminal execution, bounded network and
  subprocess responses, and locked dependency resolution for installs and CI.
- See [the security plan](SECURITY.md) for verification and remaining checks.

### Attribution
- The Rust usage engine is adapted from
  [`ai-usagebar`](https://github.com/akitaonrails/ai-usagebar) by Fabio Akita
  (AkitaOnRails), itself a port of
  [`claudebar`](https://github.com/mryll/claudebar) / `codexbar` by mryll.

[Unreleased]: https://github.com/thenets/ai-usagebar-macos/commits/main
[1.0.0]: https://dist.thenets.org/ai-usagebar/
