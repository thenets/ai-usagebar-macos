//! Stitches together: read creds → maybe-refresh → GET usage → cache result.
//!
//! Mirrors claudebar:402-491 — the lock + refresh + fetch state machine.

use std::path::Path;
use std::time::Duration;

use jiff::Timestamp;

use crate::cache::{Cache, acquire_lock, status_message};
use crate::error::{AppError, Result};
use crate::usage::AnthropicSnapshot;

use super::creds::{self, KeychainAccess, OauthCreds};
use super::oauth;
use super::types::UsageResponse;

pub const USAGE_URL: &str = "https://api.anthropic.com/api/oauth/usage";
pub const USAGE_BETA_HEADER: &str = "oauth-2025-04-20";
pub const USAGE_USER_AGENT: &str = crate::http::USER_AGENT;
const HTTP_TIMEOUT: Duration = Duration::from_secs(10);
const REFRESH_TIMEOUT: Duration = Duration::from_secs(25);
const LOCK_TIMEOUT: Duration = Duration::from_secs(45);

/// Endpoints (parameterized for tests).
#[derive(Debug, Clone)]
pub struct Endpoints {
    pub usage: String,
    pub token: String,
}

impl Default for Endpoints {
    fn default() -> Self {
        Self {
            usage: USAGE_URL.into(),
            token: oauth::TOKEN_URL.into(),
        }
    }
}

/// What we ultimately hand back to the renderer.
#[derive(Debug, Clone)]
pub struct FetchOutcome {
    pub snapshot: AnthropicSnapshot,
    /// True if this snapshot came from the on-disk cache because the live
    /// fetch failed — the widget shows a `⏸` indicator in this case.
    pub stale: bool,
    /// Last fetch error, if any — drives the `.last_error` tooltip line.
    pub last_error: Option<(u16, String)>,
    /// When the on-disk cache was written. Drives the "Updated HH:MM" line.
    pub cache_age: Option<Duration>,
}

#[derive(Clone, Copy, Default)]
pub struct FetchPolicy {
    pub allow_token_refresh: bool,
    pub keychain: KeychainAccess,
}

/// Read usage without modifying the CLI's credential store.
pub async fn fetch_snapshot(
    client: &reqwest::Client,
    creds_path: &Path,
    cache: &Cache,
    endpoints: &Endpoints,
    cache_ttl: Duration,
) -> Result<FetchOutcome> {
    fetch_snapshot_with_policy(
        client,
        creds_path,
        cache,
        endpoints,
        cache_ttl,
        FetchPolicy::default(),
    )
    .await
}

/// Only an explicit opt-in allows refresh against the shared CLI session.
pub async fn fetch_snapshot_with_policy(
    client: &reqwest::Client,
    creds_path: &Path,
    cache: &Cache,
    endpoints: &Endpoints,
    cache_ttl: Duration,
    policy: FetchPolicy,
) -> Result<FetchOutcome> {
    cache.ensure_dir()?;
    // Never queue a second interactive request behind an unanswered dialog.
    let timeout = if policy.keychain == KeychainAccess::Authorize {
        Duration::ZERO
    } else {
        LOCK_TIMEOUT
    };
    let _lock = acquire_lock(&cache.lock_path(), timeout)?;

    let mut revision = cache.begin_session()?;
    let result = fetch_locked(
        client,
        creds_path,
        cache,
        endpoints,
        cache_ttl,
        policy,
        &mut revision,
    )
    .await;
    cache.verify_session(&revision)?;
    result
}

async fn fetch_locked(
    client: &reqwest::Client,
    creds_path: &Path,
    cache: &Cache,
    endpoints: &Endpoints,
    cache_ttl: Duration,
    policy: FetchPolicy,
    revision: &mut Option<String>,
) -> Result<FetchOutcome> {
    if let Some(delay) = cache.rate_limit_remaining() {
        let plan_label = cache.read_plan_hint().unwrap_or_else(|| "Unknown".into());
        return rate_limited(cache, plan_label, delay);
    }
    if let Some(bytes) = cache.fresh_payload(cache_ttl)? {
        let plan_label = cache.read_plan_hint().unwrap_or_else(|| {
            let label = creds::read_from(creds_path)
                .map(|creds| creds.claude_ai_oauth.plan_label())
                .unwrap_or_else(|_| "Unknown".into());
            cache.write_plan_hint(&label);
            label
        });
        return Ok(reuse_cache(bytes, plan_label, cache, cache.is_stale()));
    }

    let (mut creds, store) = creds::read_with_store(creds_path, policy.keychain)?;
    let plan_label = creds.claude_ai_oauth.plan_label();
    cache.write_plan_hint(&plan_label);

    // Maybe refresh.
    let now = Timestamp::now().as_second();
    let stale_token = oauth::needs_refresh(creds.claude_ai_oauth.expires_at_secs(), now);
    let have_refresh = oauth::can_refresh(&creds.claude_ai_oauth.refresh_token);
    if stale_token && !have_refresh {
        // No refresh token to refresh with — the Claude Code client owns token
        // rotation (trusted-device flow) and leaves `refreshToken` empty. Don't
        // POST an empty grant (the token endpoint answers 400 "Invalid request
        // format" and we'd cache a zeroed snapshot). Also clear any stale
        // token-endpoint error from older builds, then continue with the current
        // access token: only the real usage request decides whether to fall
        // back to cache.
        cache.clear_last_error();
    } else if stale_token && policy.allow_token_refresh {
        match tokio::time::timeout(
            REFRESH_TIMEOUT,
            oauth::refresh(
                client,
                &endpoints.token,
                &creds.claude_ai_oauth.refresh_token,
            ),
        )
        .await
        {
            Ok(Ok(rr)) => {
                let mut refreshed = creds.claude_ai_oauth.clone();
                refreshed.access_token = rr.access_token;
                if let Some(new_rt) = rr.refresh_token {
                    refreshed.refresh_token = new_rt;
                }
                let expires_ms = i64::try_from(rr.expires_in)
                    .unwrap_or(i64::MAX)
                    .saturating_mul(1000);
                refreshed.expires_at_ms =
                    Timestamp::now().as_millisecond().saturating_add(expires_ms);
                match store.write_back(&creds.claude_ai_oauth, &refreshed) {
                    Ok(()) => {}
                    Err(AppError::SessionChanged) => {
                        cache.discard_snapshot()?;
                        return Err(AppError::SessionChanged);
                    }
                    Err(_) => return auth_failure(cache),
                }
                *revision = cache.begin_session()?;
                let current = creds::read_from(creds_path)?.claude_ai_oauth;
                if current.access_token != refreshed.access_token
                    || current.refresh_token != refreshed.refresh_token
                {
                    cache.discard_snapshot()?;
                    return Err(AppError::SessionChanged);
                }
                cache.write_plan_hint(&plan_label);
                creds.claude_ai_oauth = refreshed;
            }
            Ok(Err(AppError::RateLimited { retry_after })) => {
                let delay = cache.record_rate_limit(retry_after)?;
                return rate_limited(cache, plan_label, delay);
            }
            Ok(Err(AppError::Http {
                status: 500..=599 | 408,
                ..
            })) => return fallback_to_cache_silent(cache, plan_label),
            Ok(Err(e)) if e.is_transient() => {
                return fallback_to_cache_silent(cache, plan_label);
            }
            Ok(Err(error @ AppError::Schema(_))) => {
                cache.discard_snapshot()?;
                return Err(error);
            }
            Ok(Err(_)) => return auth_failure(cache),
            Err(_) => return fallback_to_cache_silent(cache, plan_label),
        }
    }

    // Fetch usage.
    match tokio::time::timeout(
        HTTP_TIMEOUT,
        fetch_usage(client, &endpoints.usage, &creds.claude_ai_oauth),
    )
    .await
    {
        Ok(Ok(bytes)) => {
            let Ok(snap) = parse_payload(&bytes, plan_label.clone()) else {
                return usage_failure(cache, plan_label, 0);
            };
            cache.write_payload(&bytes)?;
            Ok(FetchOutcome {
                snapshot: snap,
                stale: false,
                last_error: None,
                cache_age: Some(Duration::ZERO),
            })
        }
        Ok(Err(AppError::RateLimited { retry_after })) => {
            let delay = cache.record_rate_limit(retry_after)?;
            rate_limited(cache, plan_label, delay)
        }
        Ok(Err(AppError::Http { status, .. })) => usage_failure(cache, plan_label, status),
        Ok(Err(e)) if e.is_transient() => fallback_to_cache_silent(cache, plan_label),
        Ok(Err(_)) => usage_failure(cache, plan_label, 0),
        Err(_elapsed) => fallback_to_cache_silent(cache, plan_label),
    }
}

fn reuse_cache(bytes: Vec<u8>, plan_label: String, cache: &Cache, stale: bool) -> FetchOutcome {
    let snap =
        parse_payload(&bytes, plan_label).unwrap_or_else(|_| empty_snapshot("Unknown".into()));
    FetchOutcome {
        snapshot: snap,
        stale,
        last_error: cache.read_last_error(),
        cache_age: cache.payload_age(),
    }
}

fn usage_failure(cache: &Cache, plan_label: String, code: u16) -> Result<FetchOutcome> {
    if matches!(code, 401 | 403) {
        return auth_failure(cache);
    }
    cache.mark_stale();
    cache.write_last_error(code, "");
    fallback_to_cache(cache, plan_label, AppError::Other("no usable cache".into()))
}

fn rate_limited(cache: &Cache, plan_label: String, delay: Duration) -> Result<FetchOutcome> {
    let mut outcome = fallback_to_cache(
        cache,
        plan_label,
        AppError::RateLimited {
            retry_after: Some(delay),
        },
    )?;
    outcome.last_error = Some((429, status_message(429).into()));
    Ok(outcome)
}

fn fallback_to_cache_silent(cache: &Cache, plan_label: String) -> Result<FetchOutcome> {
    fallback_to_cache(
        cache,
        plan_label,
        AppError::Transport("no cache and network unreachable".into()),
    )
}

fn auth_failure(cache: &Cache) -> Result<FetchOutcome> {
    cache.discard_snapshot()?;
    Err(AppError::Credentials(
        "Claude session unavailable. Sign in again with Claude Code.".into(),
    ))
}

fn fallback_to_cache(cache: &Cache, plan_label: String, error: AppError) -> Result<FetchOutcome> {
    let Some(bytes) = cache.maybe_payload()? else {
        return Err(error);
    };
    let snap = parse_payload(&bytes, plan_label)?;
    Ok(FetchOutcome {
        snapshot: snap,
        stale: true,
        last_error: cache.read_last_error(),
        cache_age: cache.payload_age(),
    })
}

fn parse_payload(bytes: &[u8], plan_label: String) -> Result<AnthropicSnapshot> {
    let resp: UsageResponse = serde_json::from_slice(bytes)
        .map_err(|_| AppError::Schema("invalid Anthropic usage response".into()))?;
    Ok(resp.into_snapshot(plan_label))
}

fn empty_snapshot(plan_label: String) -> AnthropicSnapshot {
    UsageResponse::default().into_snapshot(plan_label)
}

async fn fetch_usage(client: &reqwest::Client, url: &str, creds: &OauthCreds) -> Result<Vec<u8>> {
    let resp = client
        .get(url)
        .header("Authorization", format!("Bearer {}", creds.access_token))
        .header("anthropic-beta", USAGE_BETA_HEADER)
        .header("User-Agent", USAGE_USER_AGENT)
        .header("Content-Type", "application/json")
        .send()
        .await?;

    crate::http::usage_body(resp).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use tempfile::{NamedTempFile, TempDir};

    #[tokio::test]
    async fn interactive_requests_dont_queue_behind_a_pending_prompt() {
        let dir = TempDir::new().unwrap();
        let cache = Cache::at(dir.path().to_owned());
        let _pending = acquire_lock(&cache.lock_path(), Duration::ZERO).unwrap();
        let creds = future_creds();
        let client = reqwest::Client::new();
        let endpoints = Endpoints {
            usage: "invalid".into(),
            token: "invalid".into(),
        };
        let result = fetch_snapshot_with_policy(
            &client,
            creds.path(),
            &cache,
            &endpoints,
            Duration::ZERO,
            FetchPolicy {
                keychain: KeychainAccess::Authorize,
                ..Default::default()
            },
        )
        .await;
        assert!(
            matches!(result, Err(AppError::Other(message)) if message.contains("lock timeout after 0ns"))
        );
    }

    fn future_creds() -> NamedTempFile {
        let mut f = NamedTempFile::new().unwrap();
        // Expires 1 hour from now → no refresh needed in tests.
        let expires_ms = (Timestamp::now().as_millisecond()) + 3_600_000;
        let s = format!(
            r#"{{"claudeAiOauth":{{
                "accessToken":"AT","refreshToken":"RT",
                "expiresAt": {expires_ms},
                "subscriptionType":"max","rateLimitTier":"default_claude_max_5x"
            }}}}"#
        );
        f.write_all(s.as_bytes()).unwrap();
        f.flush().unwrap();
        f
    }

    /// Expired access token AND an empty `refreshToken` — the trusted-device
    /// shape recent Claude Code builds leave in the shared credential blob.
    fn expired_creds_no_refresh() -> NamedTempFile {
        let mut f = NamedTempFile::new().unwrap();
        let expires_ms = (Timestamp::now().as_millisecond()) - 3_600_000; // 1h ago
        let s = format!(
            r#"{{"claudeAiOauth":{{
                "accessToken":"AT","refreshToken":"",
                "expiresAt": {expires_ms},
                "subscriptionType":"max","rateLimitTier":"default_claude_max_5x"
            }}}}"#
        );
        f.write_all(s.as_bytes()).unwrap();
        f.flush().unwrap();
        f
    }

    fn cache_fixture() -> (TempDir, Cache) {
        let td = TempDir::new().unwrap();
        let cache = Cache::at(td.path().join("anthropic"));
        cache.ensure_dir().unwrap();
        (td, cache)
    }

    #[tokio::test]
    async fn fresh_cache_skips_network() {
        let (_td, cache) = cache_fixture();
        cache
            .write_payload(
                br#"{"five_hour":{"utilization":42,"resets_at":"2026-05-23T17:30:00Z"},
                     "seven_day":{"utilization":15,"resets_at":"2026-05-30T12:00:00Z"}}"#,
            )
            .unwrap();

        let creds = future_creds();
        let client = reqwest::Client::new();
        let endpoints = Endpoints {
            usage: "http://localhost:1/should-not-be-called".into(),
            token: "http://localhost:1/should-not-be-called".into(),
        };
        let outcome = fetch_snapshot(
            &client,
            creds.path(),
            &cache,
            &endpoints,
            Duration::from_secs(60),
        )
        .await
        .unwrap();
        assert_eq!(outcome.snapshot.session.utilization_pct, 42);
        assert!(!outcome.stale);
    }

    #[tokio::test]
    async fn live_fetch_writes_cache_and_returns_snapshot() {
        let mut server = mockito::Server::new_async().await;
        let m = server
            .mock("GET", "/api/oauth/usage")
            .with_status(200)
            .with_body(
                r#"{"five_hour":{"utilization":50,"resets_at":"2026-05-23T17:30:00Z"},
                    "seven_day":{"utilization":25,"resets_at":"2026-05-30T12:00:00Z"}}"#,
            )
            .create_async()
            .await;

        let (_td, cache) = cache_fixture();
        let creds = future_creds();
        let client = reqwest::Client::new();
        let endpoints = Endpoints {
            usage: format!("{}/api/oauth/usage", server.url()),
            token: format!("{}/v1/oauth/token", server.url()),
        };
        let outcome = fetch_snapshot(
            &client,
            creds.path(),
            &cache,
            &endpoints,
            Duration::from_secs(0),
        )
        .await
        .unwrap();
        assert_eq!(outcome.snapshot.session.utilization_pct, 50);
        assert!(!outcome.stale);
        m.assert_async().await;
        // Cache should now exist.
        assert!(cache.maybe_payload().unwrap().is_some());

        // Use an existing invalid file so the test cannot access Keychain even
        // if credential lookup regresses.
        std::fs::write(creds.path(), "invalid credentials").unwrap();
        let cached = fetch_snapshot(
            &client,
            creds.path(),
            &cache,
            &endpoints,
            Duration::from_secs(60),
        )
        .await
        .unwrap();
        assert_eq!(cached.snapshot.plan, "Max 5x");
        assert!(!cached.stale);
    }

    #[tokio::test]
    async fn http_429_falls_back_to_stale_cache() {
        let mut server = mockito::Server::new_async().await;
        server
            .mock("GET", "/api/oauth/usage")
            .with_status(429)
            .with_body(r#"{"error":{"type":"rate_limit_error","message":"slow down"}}"#)
            .create_async()
            .await;

        let (_td, cache) = cache_fixture();
        cache
            .write_payload(
                br#"{"five_hour":{"utilization":12,"resets_at":"2026-05-23T17:30:00Z"},
                     "seven_day":{"utilization":5,"resets_at":"2026-05-30T12:00:00Z"}}"#,
            )
            .unwrap();
        // Force the cache to be considered stale by setting TTL = 0.
        let creds = future_creds();
        let client = reqwest::Client::new();
        let endpoints = Endpoints {
            usage: format!("{}/api/oauth/usage", server.url()),
            token: format!("{}/v1/oauth/token", server.url()),
        };
        let outcome = fetch_snapshot(
            &client,
            creds.path(),
            &cache,
            &endpoints,
            Duration::from_secs(0),
        )
        .await
        .unwrap();
        assert!(outcome.stale);
        assert_eq!(outcome.snapshot.session.utilization_pct, 12);
        assert_eq!(outcome.last_error.as_ref().map(|(c, _)| *c), Some(429));
        assert_eq!(
            outcome.last_error.as_ref().map(|(_, m)| m.as_str()),
            Some("Rate limited")
        );
    }

    #[tokio::test]
    async fn empty_refresh_token_skips_refresh_and_fetches_usage() {
        // Expired token, empty refresh token. `.expect(0)` is the assertion: an
        // empty grant must never be POSTed (it would 400 and poison the cache).
        let mut server = mockito::Server::new_async().await;
        let refresh = server
            .mock("POST", "/v1/oauth/token")
            .with_status(400)
            .with_body(
                r#"{"error":{"type":"invalid_request_error","message":"Invalid request format"}}"#,
            )
            .expect(0)
            .create_async()
            .await;
        let usage = server
            .mock("GET", "/api/oauth/usage")
            .match_header("authorization", "Bearer AT")
            .match_header("user-agent", USAGE_USER_AGENT)
            .match_header("anthropic-beta", USAGE_BETA_HEADER)
            .with_status(200)
            .with_body(
                r#"{"five_hour":{"utilization":61,"resets_at":"2026-06-25T17:30:00Z"},
                    "seven_day":{"utilization":31,"resets_at":"2026-06-26T12:00:00Z"}}"#,
            )
            .create_async()
            .await;

        let (_td, cache) = cache_fixture();
        cache
            .write_payload(
                br#"{"five_hour":{"utilization":17,"resets_at":"2026-06-25T17:30:00Z"},
                     "seven_day":{"utilization":77,"resets_at":"2026-06-26T12:00:00Z"}}"#,
            )
            .unwrap();

        let creds = expired_creds_no_refresh();
        let client = reqwest::Client::new();
        let endpoints = Endpoints {
            usage: format!("{}/api/oauth/usage", server.url()),
            token: format!("{}/v1/oauth/token", server.url()),
        };
        let outcome = fetch_snapshot(
            &client,
            creds.path(),
            &cache,
            &endpoints,
            Duration::from_secs(0),
        )
        .await
        .unwrap();

        assert!(!outcome.stale);
        assert_eq!(outcome.snapshot.session.utilization_pct, 61);
        assert!(
            outcome.last_error.is_none(),
            "empty-refresh path must not poison .last_error, got {:?}",
            outcome.last_error
        );
        refresh.assert_async().await; // refresh endpoint was never called
        usage.assert_async().await; // usage endpoint was still called
    }

    #[tokio::test]
    async fn empty_refresh_token_clears_old_last_error_on_transient_fallback() {
        let mut server = mockito::Server::new_async().await;
        let refresh = server
            .mock("POST", "/v1/oauth/token")
            .expect(0)
            .create_async()
            .await;

        let (_td, cache) = cache_fixture();
        cache
            .write_payload(
                br#"{"five_hour":{"utilization":17,"resets_at":"2026-06-25T17:30:00Z"},
                     "seven_day":{"utilization":77,"resets_at":"2026-06-26T12:00:00Z"}}"#,
            )
            .unwrap();
        cache.write_last_error(400, "Invalid request format");

        let creds = expired_creds_no_refresh();
        let client = reqwest::Client::builder()
            .timeout(Duration::from_millis(200))
            .build()
            .unwrap();
        let endpoints = Endpoints {
            usage: "http://127.0.0.1:1/api/oauth/usage".into(),
            token: format!("{}/v1/oauth/token", server.url()),
        };
        let outcome = fetch_snapshot(
            &client,
            creds.path(),
            &cache,
            &endpoints,
            Duration::from_secs(0),
        )
        .await
        .unwrap();

        assert!(outcome.stale);
        assert_eq!(outcome.snapshot.session.utilization_pct, 17);
        assert!(outcome.last_error.is_none());
        assert!(cache.read_last_error().is_none());
        refresh.assert_async().await;
    }

    #[tokio::test]
    async fn no_cache_and_no_network_returns_error() {
        // Point at a closed port so we get a transport error.
        let (_td, cache) = cache_fixture();
        let creds = future_creds();
        let client = reqwest::Client::builder()
            .timeout(Duration::from_millis(200))
            .build()
            .unwrap();
        let endpoints = Endpoints {
            usage: "http://127.0.0.1:1/api/oauth/usage".into(),
            token: "http://127.0.0.1:1/v1/oauth/token".into(),
        };
        let err = fetch_snapshot(
            &client,
            creds.path(),
            &cache,
            &endpoints,
            Duration::from_secs(0),
        )
        .await
        .unwrap_err();
        assert!(err.is_transient(), "expected transient error, got {err:?}");
    }
}
