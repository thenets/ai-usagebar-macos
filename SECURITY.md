# AI Usage Bar security plan

This plan covers the Swift launcher, the Rust usage engine and the release process. Account recovery and device malware investigation are separate from an app update. Treat unexpected account activity as a possible compromise until the provider confirms its origin.

## 1. Protect sign-in credentials

- [x] Read and update Claude’s existing Keychain entry through Security.framework. Keep OAuth credentials out of command arguments, debug output and error messages. A missing custom file must never select the default Keychain entry.
- [x] Validate refresh responses. Before saving, compare the current store and session with the original, preserve unrelated fields, and stop if the file was deleted or the login changed.
- [x] Use HTTPS, disable redirects for credential-bearing requests and cap each response at 1 MiB. Identify the requesting app by its own name and version.
- [x] Store only a status code in error markers. Ignore text left in legacy error markers. Use private temporary files for atomic replacement.
- [x] Stop on an invalid configuration so a parsing error cannot enable a disabled provider.
- [x] Leave token refresh to Claude Code and Codex by default. The engine still reads the existing access token for live requests.

Each provider has a separate `allow_token_refresh` setting. Enabling it permits writes to the shared login. A CLI can change the credential store between the final comparison and write because the two programs do not share a lock. Keep the default for read-only access.

The optional [Claude Code status line](macos/README.md#claude-code-status-line) bypasses Claude authentication in the menu bar. Its filter forwards Claude's full status line input only to the existing terminal command. It stores only percentages, reset times and observation time in a private file at `~/Library/Caches/org.thenets.ai-usagebar-macos/claude-statusline.json`. It cannot verify the active account. A sign-out or account switch can leave the previous observation visible for up to 30 minutes. The file can remain on disk after expiry. Remove it when retiring an account.

The optional **Quota details via Keychain** setting adds silent Claude engine reads to status line mode. Only **Authorize quota details…** can request an interactive read in this mode. A Keychain permission failure can leave previously displayed quota details in memory for up to 30 minutes, marked stale. A detected session change or rejected login clears them. The status line has no account identifier to compare with the engine login, so the two sources may reflect different accounts when using multiple profiles. Turn off the setting to stop detailed reads and discard the in-memory details.

## 2. Limit background activity

- [x] Reuse fresh snapshots and display labels before loading credentials. Keep file-backed OAuth profiles and the Claude Keychain cache separate. Reject snapshots older than a changed credential file. Limit stale fallback to seven days.
- [x] Persist HTTP 429 cooldowns across processes, including when there is no cached data. Respect Retry-After dates and durations within one minute to one hour. Use five minutes if the header is missing or invalid.
- [x] Allow one request per provider at a time. Limit background processes to 30 seconds and all output to 1 MiB per request.
- [x] Disable Keychain dialogs during background work. Only explicit authorization may wait beyond 30 seconds. Keep the fetch lock while waiting and reject concurrent authorization attempts.
- [x] Check the credential source before cache reuse and after OAuth requests. Invalidate snapshots, plan labels and cooldowns when the session changes. Discard cached usage after HTTP 401 or 403.
- [x] Clear detailed readings on a failed poll. Limit cached fallback snapshots to verified sessions and data under two minutes old. Clear all readings on engine replacement and ignore terminal results from superseded configurations.

For engine-backed totals, a credential failure, including a missing login after sign-out, can leave the last visible weekly percentage in the menu bar for up to 30 minutes. A badge marks it as disconnected. This value lives only in memory and may belong to the previous login if credentials were replaced between polls. An explicit session change reported during a request clears it immediately. Quitting the app also clears it.

Sign-out takes effect on the next poll. OAuth checks compare file identity and timestamps or the Keychain entry’s account and date metadata. The engine defers Keychain results from the current second because the dates have one-second precision. These checks detect local changes but cannot detect remote revocation until a live request fails. API-key caches use a SHA-256 digest of the resolved key as a local marker. Treat the marker and cached usage as private.

Signing out or uninstalling the app can leave old cache directories on disk. When retiring an account, remove cached usage and legacy error markers after preserving any evidence needed for an investigation.

## 3. Secure the launcher and builds

- [x] Require an absolute, trusted executable path. Validate ownership, permissions, ACLs and symlink targets. Pass the TUI executable as data to a fixed script.
- [x] Sign, harden and notarize the downloadable app. Use the engine inside the bundle first, and only if the file and its folder are writable by their owner alone.
- [x] Build and install with Cargo.lock, stage deployment in private directories, verify the app signature, and use a protected, stable path for the optional LaunchAgent.
- [x] Pin CI actions and the Rust toolchain, use a read-only checkout without stored credentials, and run the launcher regression checks.
- [x] Review the resolved packages against the [OSV advisory database](https://osv.dev/). The December 2026 scan matched all 343 locked dependency versions to the crates.io index and returned no OSV advisories. All 343 package archives matched the published checksums. The 329 unpacked source trees in the isolated build cache matched those archives across 18,431 files. This check cannot establish that a package is free of malicious code.
- [x] Replace chrono with Jiff and remove the affected dependency from the lockfile. Test local times, daylight saving changes, countdowns, extreme values and vendor timestamps.

A trusted path or an ad-hoc signature cannot establish who wrote a binary. Use a reviewed local build and avoid granting Keychain access to unfamiliar executables.

## 4. Verify before deployment

Run the following with a clean test environment and no production credentials. The ordinary suite uses synthetic fixtures and loopback servers. Leave the ignored live tests disabled.

```sh
cargo test --locked --all-targets
cargo clippy --locked --all-targets -- -D warnings
cargo build --locked --release --bins
```

Run the [Swift security checks](macos/README.md#swift-security-regression-checks) and compile the production Swift target. Before rolling out, use a disposable macOS account to check Keychain access allowed and denied, sign-out during refresh, and opt-in login startup. Confirm that each provider accepts the app's user agent with a test account. Stop on unexpected authentication requests or access to a different account.

If an earlier version may have exposed credentials, replacing it cannot revoke them. Use a trusted device to review account activity, terminate sessions, and rotate affected API keys. Avoid including account identifiers, credentials, full error files or authentication headers in bug reports.
