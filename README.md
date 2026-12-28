# ai-usagebar-macos

A native **macOS menu bar app** that shows weekly usage for **Claude Code**
and **Codex** next to the clock. Click the menu bar icon to see weekly gauges,
reset countdowns, and available model-specific and extra usage details.

This project is **self-contained**: it bundles a small cross-platform Rust
**usage engine** (`ai-usagebar`) that talks to each vendor's API, plus the
native Swift menu bar app that renders it. Everything builds from this repo — no
external services.

> **Attribution.** The usage engine is a lightly-adapted copy of
> **[`ai-usagebar`](https://github.com/akitaonrails/ai-usagebar) by Fabio Akita
> (AkitaOnRails)** — a Rust Waybar widget + TUI for AI plan usage. This project
> keeps his engine as the data source and adds a first-class native macOS menu
> bar frontend. All the vendor/OAuth/endpoint work is his; see
> [Acknowledgements](#acknowledgements). The original engine, in turn, is a port
> of [`claudebar`](https://github.com/mryll/claudebar)/[`codexbar`](https://github.com/mryll/codexbar)
> by mryll.

## What you see

- **Menu bar label** — weekly usage percentages by vendor.
- **Claude without Keychain access** — choose **Use Claude Code status line…**
  to show weekly and five-hour limits from your terminal sessions.
  [Setup, freshness and limitations](macos/README.md#claude-code-status-line).
- **Hybrid mode** — enable **Quota details via Keychain** to show Claude Code’s
  weekly percentage in the menu bar and dropdown when available, alongside
  Claude Duet, Fable and other [detailed quotas](macos/README.md#add-detailed-quotas).
- **Dropdown** — native `Gauge` bars for each window, tinted by severity
  (green → yellow → orange → red at 50/75/90%), with reset countdowns. Plus
  **Refresh now**, **Open TUI**, **Open at Login**, and **Quit**.
- **Open at Login** — a native macOS Login Item toggle via `SMAppService`.

## Requirements

| Need | How |
|---|---|
| **macOS 13+ (Ventura)** | `MenuBarExtra` + `Gauge` are macOS 13.0 APIs |
| **Xcode Command Line Tools** (for `swiftc`) | `xcode-select --install` |
| **Rust toolchain** (to build the engine) | [rustup.rs](https://rustup.rs) |
| **Claude logged in once** | Run `claude`, then choose **Use Claude Code status line…** or authorize the default Keychain source. |

The command line tools and Rust are only needed to build it yourself.

## Install

Download the signed app from **<https://dist.thenets.org/ai-usagebar/>**
(Apple silicon and Intel). It includes the usage engine.

## Build it yourself

Everything is built from this repo — no `cargo install` from crates.io.

```bash
git clone git@github.com:thenets/ai-usagebar-macos.git
cd ai-usagebar-macos

# 1. Build the usage engine (Rust) and install the two binaries to ~/.cargo/bin.
cargo install --locked --path .          # installs ai-usagebar + ai-usagebar-tui

# 2. Log in to Claude once so creds land in the login Keychain.
claude

# 3. Build the native menu bar app and run it.
cd macos
./build.sh                      # swiftc -O -parse-as-library → ai-usagebar-menubar
./ai-usagebar-menubar &
```

Prefer a real `.app` bundle you can drop in `/Applications` and toggle from
Login Items?

```bash
cd macos
./bundle.sh                     # → "AI Usage Bar.app" (icon + Info.plist, ad-hoc signed)
open "AI Usage Bar.app"
```

See **[macos/INSTALL.md](macos/INSTALL.md)** for the step-by-step, and
**[macos/README.md](macos/README.md)** for how the app works and its settings.

## Configuration

Settings live in `UserDefaults` under the app's bundle id
(`org.thenets.ai-usagebar-macos`) and apply live:

```bash
defaults write org.thenets.ai-usagebar-macos showExtra  -bool true   # show the extra-usage ($) gauge
defaults write org.thenets.ai-usagebar-macos showWeekly -bool true   # weekly gauge in the dropdown
defaults write org.thenets.ai-usagebar-macos interval   -int  60     # refresh seconds (5–3600)
defaults write org.thenets.ai-usagebar-macos vendor -string anthropic
```

| Key | Default | Notes |
|---|---|---|
| `showWeekly` / `showSonnet` / `showExtra` | on / on / off | which windows appear as gauges in the dropdown |
| `colorLow` / `colorMid` / `colorHigh` / `colorCritical` | One Dark hexes | gauge tint per severity (≥90 / ≥75 / ≥50 / else) |
| `interval` | 30 | refresh seconds |
| `binaryPath` | auto | absolute path, or leave empty for the engine inside the app, then trusted Cargo and Homebrew locations |

## Authentication

The engine reads Claude Code and Codex credentials **without modifying them by
default**. If a login expires, open the corresponding CLI and sign in again,
then select **Refresh now**. Usage polling continues even with token refresh off.
An **!** on a provider's logo means its credential check failed. The menu bar
keeps its last visible percentage for up to 30 minutes while it retries.

To let the engine rotate tokens for a provider, set `allow_token_refresh = true`
in that provider’s `[anthropic]` or `[openai]` section of
`~/.config/ai-usagebar/config.toml`. This lets the engine update the shared
login and can conflict with refreshes by the CLI. See [the example](config.example.toml).

| Vendor | Method | Action |
|---|---|---|
| **Anthropic (Claude)** | OAuth in the login **Keychain** (service `Claude Code-credentials`), or `~/.claude/.credentials.json` | run `claude` once |
| OpenAI (Codex) | OAuth in `~/.codex/auth.json` | run `codex login` once |
| **OpenCode Go** | API key `opencode auth login` stored (`~/.local/share/opencode`), or `OPENCODE_GO_API_KEY` | run `opencode auth login` once |
| Z.AI / OpenRouter / DeepSeek | API key (env var or `~/.config/ai-usagebar/config.toml`) | set the key |

> The default Claude source reads the login Keychain entry silently. If macOS needs
> permission, open the menu and choose **Authorize Claude…**. Select **Always
> Allow** to let macOS remember your choice for this engine and entry. If
> [Claude Code resets the permission](https://github.com/anthropics/claude-code/issues/96385)
> or you replace the engine, the menu action may return. Background refreshes
> never open a password dialog. The app keeps no separate copy of the login.

See the [security plan and verification checklist](SECURITY.md) for credential
handling, rate limits, dependency checks and how to test without live accounts.

## How it works

The Swift app runs `ai-usagebar --vendor <v> --json`
off the main thread, parses the JSON it returns, and renders each usage window
as a native SwiftUI `Gauge`. The engine handles OAuth access, the Keychain, and
the (undocumented) vendor endpoints. See [macos/README.md](macos/README.md) for
the rendering details and [CLAUDE.md](CLAUDE.md) for repo layout and invariants.

## Command-line tools

The engine binaries also work standalone on macOS:

```bash
ai-usagebar --vendor anthropic --pretty    # human-readable usage in the terminal
ai-usagebar --vendor anthropic --json      # structured usage JSON
ai-usagebar-tui                            # interactive multi-vendor TUI
```

## Acknowledgements

- **[Fabio Akita / AkitaOnRails](https://github.com/akitaonrails/ai-usagebar)** —
  the `ai-usagebar` Rust usage engine this project is built on (all vendor,
  OAuth, and endpoint work). This macOS app is a native frontend for it.
- **[mryll](https://github.com/mryll/claudebar)** — the original `claudebar` /
  `codexbar`, whose endpoint references, severity colors, and pacing math the
  engine ports.

## License

MIT — see [LICENSE](LICENSE). The original engine is © AkitaOnRails; the macOS
app is © thenets.org.
