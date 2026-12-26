## Know how much of your plan is left

AI Usage Bar shows your weekly **Claude Code** and **Codex** usage next to
the clock. Click it for a gauge per limit and the time until each one resets.

- **In the menu bar:** the percentage of the weekly limit used, for each of
  the two. One that is below 2% is left out.
- **In the dropdown:** the weekly gauges, the limits of individual models and,
  for Claude, how the week splits between products, when your plan reports
  them. Gauges go from green to yellow, orange and red at 50, 75 and 90%.
- **In a terminal:** *Open TUI* opens a full-screen view that also covers
  Z.AI, OpenRouter, DeepSeek and OpenCode Go, if you use them.
- **At login:** turn on *Open at Login* in the dropdown.

## Installing

1. Open the `.dmg` and drag **AI Usage Bar** to Applications.
2. Open it. It has no Dock icon: look next to the clock.
3. Sign in to the tools you use, if you have not yet: run `claude` or
   `codex login` once in a terminal.
4. If the dropdown shows *Authorize Claude…*, choose it and select **Always
   Allow**. Claude Code keeps its login in the macOS Keychain, and macOS asks
   before another app may read it.

The app does not update itself yet. For a new version, download it here and
replace the old one.

## Your logins

The app uses the logins that Claude Code and Codex already keep on your Mac.
It reads them and, by default, never changes them. It sends each one only to
the service it belongs to, to ask for your usage, and keeps no copy of it.
There is no account to create and no analytics.

Usage comes from endpoints that the services do not document, so a change on
their side can stop a reading until the app is updated.

## Credits

The usage engine is adapted from
[ai-usagebar](https://github.com/akitaonrails/ai-usagebar) by Fabio Akita,
itself a port of [claudebar](https://github.com/mryll/claudebar) and
[codexbar](https://github.com/mryll/codexbar) by mryll. This is an independent
project, not affiliated with Anthropic or OpenAI.
