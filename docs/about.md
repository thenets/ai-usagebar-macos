## Know how much of your plan is left

AI Usage Bar shows your weekly **Claude Code** and **Codex** usage next to
the clock. Click it for a gauge per limit and the time until each one resets.

- The menu bar shows weekly usage of 2% or more. If a login stops working,
  a **!** marks the last percentage for up to 30 minutes.
- The dropdown shows weekly gauges, model quotas and Claude usage by
  product when your plan reports them. The gauges change from green to
  yellow, orange and red at 50, 75 and 90%.
- *Open TUI* opens a full-screen terminal view that also covers
  Z.AI, OpenRouter, DeepSeek and OpenCode Go, if you use them.
- Turn on *Open at Login* to start the app automatically.

## Installing

1. Open the `.dmg` and drag **AI Usage Bar** to Applications.
2. Open it from Applications. Look next to the clock for its icon.
3. Sign in to the tools you use by running `claude` or `codex login` in a terminal.

The app does not update itself yet. For a new version, download it here and
replace the old one.

## Choose how to read Claude usage

Choose **Use Claude Code status line…** to see weekly and five-hour usage
without granting Keychain access. The app wraps your existing terminal
status command and saves only percentages and times. Send a message in
Claude Code to update the reading. Each window disappears at reset or
after 30 minutes without a new observation.

Turn on **Quota details via Keychain** to see how much of your weekly
limit Claude Code has used, both next to the clock and in the weekly
gauge. If that reading is missing or stale, both show the status line’s
weekly total. You can also see usage by product and separate model quotas
such as Fable. If access expires, the app marks those details stale for
up to 30 minutes.

The default mode reads Claude usage directly through your existing login.
If macOS needs permission, choose **Authorize Claude…** or **Authorize quota
details…** in the menu. Background refreshes never open a password dialog.

## Your logins

The app uses the logins that Claude Code and Codex already keep on your Mac.
It reads them and, by default, never changes them. It sends each one only to
the service it belongs to, to ask for your usage, and keeps no copy of it.
There is no account to create and no analytics.

Direct usage checks rely on undocumented service endpoints. Changes to
those endpoints can interrupt readings until the app is updated.

## Credits

The usage engine is adapted from
[ai-usagebar](https://github.com/akitaonrails/ai-usagebar) by Fabio Akita,
itself a port of [claudebar](https://github.com/mryll/claudebar) and
[codexbar](https://github.com/mryll/codexbar) by mryll. This is an independent
project, not affiliated with Anthropic or OpenAI.
