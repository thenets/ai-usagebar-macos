//! Orchestrate: read ~/.codex/auth.json → maybe refresh → fetch usage → cache.
//!
//! Mirrors `anthropic::fetch::fetch_snapshot` but for the Codex OAuth flow.

use std::path::Path;
use std::time::Duration;

use jiff::Timestamp;

use crate::cache::{Cache, acquire_lock, status_message};
use crate::error::{AppError, Result};
use crate::usage::OpenAiSnapshot;

use super::creds::{self, Tokens};
use super::oauth;
use super::types::UsageResponse;

pub const USAGE_URL: &str = "https://chatgpt.com/backend-api/wham/usage";
const HTTP_TIMEOUT: Duration = Duration::from_secs(10);
const REFRESH_TIMEOUT: Duration = Duration::from_secs(25);
const LOCK_TIMEOUT: Duration = Duration::from_secs(45);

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

#[derive(Debug, Clone)]
pub struct FetchOutcome {
    pub snapshot: OpenAiSnapshot,
    pub stale: bool,
    pub last_error: Option<(u16, String)>,
    pub cache_age: Option<Duration>,
}

/// Read usage without modifying the CLI's credential store.
pub async fn fetch_snapshot(
    client: &reqwest::Client,
    creds_path: &Path,
    cache: &Cache,
    endpoints: &Endpoints,
    cache_ttl: Duration,
) -> Result<FetchOutcome> {
    fetch_snapshot_with_policy(client, creds_path, cache, endpoints, cache_ttl, false).await
}

/// Only an explicit opt-in allows refresh against the shared CLI session.
pub async fn fetch_snapshot_with_policy(
    client: &reqwest::Client,
    creds_path: &Path,
    cache: &Cache,
    endpoints: &Endpoints,
    cache_ttl: Duration,
    allow_token_refresh: bool,
) -> Result<FetchOutcome> {
    cache.ensure_dir()?;
    let _lock = acquire_lock(&cache.lock_path(), LOCK_TIMEOUT)?;

    let mut revision = cache.begin_session()?;
    let result = fetch_locked(
        client,
        creds_path,
        cache,
        endpoints,
        cache_ttl,
        allow_token_refresh,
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
    allow_token_refresh: bool,
    revision: &mut Option<String>,
) -> Result<FetchOutcome> {
    if let Some(delay) = cache.rate_limit_remaining() {
        let plan_hint = cache.read_plan_hint();
        return rate_limited(cache, plan_hint.as_deref(), delay);
    }
    if let Some(bytes) = cache.fresh_payload(cache_ttl)? {
        let response: UsageResponse = serde_json::from_slice(&bytes).unwrap_or_default();
        let plan_hint = if response.plan_type.is_none() {
            cache.read_plan_hint().or_else(|| {
                let hint = creds::read_from(creds_path)
                    .ok()
                    .and_then(|auth| auth.tokens.plan_type_from_id_token());
                cache.write_plan_hint(hint.as_deref().unwrap_or_default());
                hint
            })
        } else {
            None
        };
        return Ok(FetchOutcome {
            snapshot: response.into_snapshot(nonempty_hint(plan_hint.as_deref())),
            stale: cache.is_stale(),
            last_error: cache.read_last_error(),
            cache_age: cache.payload_age(),
        });
    }

    let mut auth = creds::read_from(creds_path)?;
    let mut plan_hint = auth.tokens.plan_type_from_id_token();
    cache.write_plan_hint(plan_hint.as_deref().unwrap_or_default());

    // Maybe refresh, using the ID token's expiry when no explicit expiry is known.
    let now = Timestamp::now().as_second();
    if allow_token_refresh
        && oauth::needs_refresh(auth.tokens.expires_at_secs(), now)
        && !auth.tokens.refresh_token.trim().is_empty()
    {
        match tokio::time::timeout(
            REFRESH_TIMEOUT,
            oauth::refresh(client, &endpoints.token, &auth.tokens.refresh_token),
        )
        .await
        {
            Ok(Ok(rr)) => {
                let updated = match creds::write_back(creds_path, &auth, rr, Timestamp::now()) {
                    Ok(updated) => updated,
                    Err(AppError::SessionChanged) => {
                        cache.discard_snapshot()?;
                        return Err(AppError::SessionChanged);
                    }
                    Err(_) => return auth_failure(cache),
                };
                *revision = cache.begin_session()?;
                let current = creds::read_from(creds_path)?.tokens;
                if current.access_token != updated.tokens.access_token
                    || current.refresh_token != updated.tokens.refresh_token
                    || current.account_id != updated.tokens.account_id
                    || current.id_token != updated.tokens.id_token
                {
                    cache.discard_snapshot()?;
                    return Err(AppError::SessionChanged);
                }
                auth = updated;
                plan_hint = auth.tokens.plan_type_from_id_token();
                cache.write_plan_hint(plan_hint.as_deref().unwrap_or_default());
            }
            Ok(Err(AppError::RateLimited { retry_after })) => {
                let delay = cache.record_rate_limit(retry_after)?;
                return rate_limited(cache, plan_hint.as_deref(), delay);
            }
            Ok(Err(AppError::Http {
                status: 500..=599 | 408,
                ..
            })) => return fallback_silent(cache, plan_hint.as_deref()),
            Ok(Err(e)) if e.is_transient() => {
                return fallback_silent(cache, plan_hint.as_deref());
            }
            Ok(Err(error @ AppError::Schema(_))) => {
                cache.discard_snapshot()?;
                return Err(error);
            }
            Ok(Err(_)) => return auth_failure(cache),
            Err(_) => return fallback_silent(cache, plan_hint.as_deref()),
        }
    }

    match tokio::time::timeout(
        HTTP_TIMEOUT,
        fetch_usage(client, &endpoints.usage, &auth.tokens),
    )
    .await
    {
        Ok(Ok(bytes)) => {
            let Ok(response) = serde_json::from_slice::<UsageResponse>(&bytes) else {
                return usage_failure(cache, plan_hint.as_deref(), 0);
            };
            let snap = response.into_snapshot(nonempty_hint(plan_hint.as_deref()));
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
            rate_limited(cache, plan_hint.as_deref(), delay)
        }
        Ok(Err(AppError::Http { status, .. })) => {
            usage_failure(cache, plan_hint.as_deref(), status)
        }
        Ok(Err(e)) if e.is_transient() => fallback_silent(cache, plan_hint.as_deref()),
        Ok(Err(_)) => usage_failure(cache, plan_hint.as_deref(), 0),
        Err(_) => fallback_silent(cache, plan_hint.as_deref()),
    }
}

fn nonempty_hint(plan_hint: Option<&str>) -> Option<&str> {
    plan_hint.filter(|hint| !hint.is_empty())
}

fn usage_failure(cache: &Cache, plan_hint: Option<&str>, code: u16) -> Result<FetchOutcome> {
    if matches!(code, 401 | 403) {
        return auth_failure(cache);
    }
    cache.mark_stale();
    cache.write_last_error(code, "");
    fallback(
        cache,
        plan_hint,
        AppError::Other("openai: no usable cache".into()),
    )
}

fn rate_limited(cache: &Cache, plan_hint: Option<&str>, delay: Duration) -> Result<FetchOutcome> {
    let mut outcome = fallback(
        cache,
        plan_hint,
        AppError::RateLimited {
            retry_after: Some(delay),
        },
    )?;
    outcome.last_error = Some((429, status_message(429).into()));
    Ok(outcome)
}

fn fallback_silent(cache: &Cache, plan_hint: Option<&str>) -> Result<FetchOutcome> {
    fallback(
        cache,
        plan_hint,
        AppError::Transport("openai: no cache and network unreachable".into()),
    )
}

fn auth_failure(cache: &Cache) -> Result<FetchOutcome> {
    cache.discard_snapshot()?;
    Err(AppError::Credentials(
        "Codex session unavailable. Run codex login to re-authenticate.".into(),
    ))
}

fn fallback(cache: &Cache, plan_hint: Option<&str>, error: AppError) -> Result<FetchOutcome> {
    let Some(bytes) = cache.maybe_payload()? else {
        return Err(error);
    };
    let response: UsageResponse = serde_json::from_slice(&bytes).unwrap_or_default();
    Ok(FetchOutcome {
        snapshot: response.into_snapshot(nonempty_hint(plan_hint)),
        stale: true,
        last_error: cache.read_last_error(),
        cache_age: cache.payload_age(),
    })
}

async fn fetch_usage(client: &reqwest::Client, url: &str, t: &Tokens) -> Result<Vec<u8>> {
    let mut req = client
        .get(url)
        .header("Authorization", format!("Bearer {}", t.access_token))
        .header("User-Agent", crate::http::USER_AGENT);
    if let Some(aid) = t.account_id.as_deref() {
        req = req.header("ChatGPT-Account-Id", aid);
    }
    let resp = req.send().await?;
    crate::http::usage_body(resp).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::Engine;
    use std::io::Write;
    use tempfile::{NamedTempFile, TempDir};

    fn fake_jwt(claims: serde_json::Value) -> String {
        let h = base64::engine::general_purpose::URL_SAFE_NO_PAD
            .encode(br#"{"alg":"none","typ":"JWT"}"#);
        let p =
            base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(claims.to_string().as_bytes());
        format!("{h}.{p}.sig")
    }

    fn future_creds() -> NamedTempFile {
        // exp 1h in the future.
        let exp = Timestamp::now().as_second() + 3600;
        let jwt = fake_jwt(serde_json::json!({
            "exp": exp,
            "https://api.openai.com/auth": {"chatgpt_plan_type": "plus"}
        }));
        let body = format!(
            r#"{{"tokens":{{"access_token":"AT","refresh_token":"RT","id_token":"{jwt}",
                "account_id":"acc"}}}}"#
        );
        let mut f = NamedTempFile::new().unwrap();
        f.write_all(body.as_bytes()).unwrap();
        f.flush().unwrap();
        f
    }

    fn cache_fixture() -> (TempDir, Cache) {
        let td = TempDir::new().unwrap();
        let c = Cache::at(td.path().join("openai"));
        c.ensure_dir().unwrap();
        (td, c)
    }

    #[tokio::test]
    async fn live_200_returns_snapshot_with_plan_from_id_token() {
        let mut server = mockito::Server::new_async().await;
        let m = server
            .mock("GET", "/backend-api/wham/usage")
            .with_status(200)
            .with_body(
                r#"{"rate_limit":{
                "primary_window":{"used_percent":1,"limit_window_seconds":18000,"reset_at":1779597324},
                "secondary_window":{"used_percent":0,"limit_window_seconds":604800,"reset_at":1780184124}
            }}"#,
            )
            .create_async()
            .await;
        let (_td, cache) = cache_fixture();
        let creds = future_creds();
        let client = reqwest::Client::new();
        let endpoints = Endpoints {
            usage: format!("{}/backend-api/wham/usage", server.url()),
            token: format!("{}/oauth/token", server.url()),
        };
        let out = fetch_snapshot(
            &client,
            creds.path(),
            &cache,
            &endpoints,
            Duration::from_secs(0),
        )
        .await
        .unwrap();
        assert_eq!(out.snapshot.plan, "ChatGPT Plus");
        assert_eq!(out.snapshot.session.unwrap().utilization_pct, 1);
        assert!(!out.stale);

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
        assert_eq!(cached.snapshot.plan, "ChatGPT Plus");
        assert!(!cached.stale);
        m.assert_async().await;
    }

    #[tokio::test]
    async fn http_500_falls_back_to_cache_when_present() {
        let mut server = mockito::Server::new_async().await;
        server
            .mock("GET", "/backend-api/wham/usage")
            .with_status(500)
            .with_body(r#"{"error":{"message":"upstream"}}"#)
            .create_async()
            .await;
        let (_td, cache) = cache_fixture();
        cache
            .write_payload(
                br#"{"plan_type":"pro","rate_limit":{"primary_window":{"used_percent":50,"limit_window_seconds":18000}}}"#,
            )
            .unwrap();
        let creds = future_creds();
        let client = reqwest::Client::new();
        let endpoints = Endpoints {
            usage: format!("{}/backend-api/wham/usage", server.url()),
            token: format!("{}/oauth/token", server.url()),
        };
        let out = fetch_snapshot(
            &client,
            creds.path(),
            &cache,
            &endpoints,
            Duration::from_secs(0),
        )
        .await
        .unwrap();
        assert!(out.stale);
        assert_eq!(out.snapshot.session.unwrap().utilization_pct, 50);
        assert_eq!(out.last_error.as_ref().map(|(c, _)| *c), Some(500));
    }
    #[tokio::test]
    async fn account_change_during_usage_discards_the_response() {
        let mut server = mockito::Server::new_async().await;
        let (_dir, cache) = cache_fixture();
        let creds = future_creds();
        let cache = cache.for_credentials(creds.path(), false).unwrap();
        let path = creds.path().to_owned();
        let usage = server
            .mock("GET", "/usage")
            .with_body_from_request(move |_| {
                std::fs::write(
                    &path,
                    br#"{"tokens":{"access_token":"other","refresh_token":"other","id_token":""}}"#,
                )
                .unwrap();
                br#"{"plan_type":"plus"}"#.to_vec()
            })
            .expect(1)
            .create_async()
            .await;
        let endpoints = Endpoints {
            usage: format!("{}/usage", server.url()),
            token: format!("{}/token", server.url()),
        };
        let out = fetch_snapshot(
            &reqwest::Client::new(),
            creds.path(),
            &cache,
            &endpoints,
            Duration::ZERO,
        )
        .await;
        assert!(matches!(out, Err(AppError::SessionChanged)));
        assert!(!cache.payload_path().exists());
        assert_eq!(cache.read_plan_hint(), None);
        usage.assert_async().await;
    }

    #[tokio::test]
    async fn expired_login_is_read_only_and_rejection_clears_scoped_usage() {
        let mut server = mockito::Server::new_async().await;
        let (_dir, cache) = cache_fixture();
        let creds = future_creds();
        let expired =
            br#"{"tokens":{"access_token":"AT","refresh_token":"RT","id_token":"expired"}}"#;
        std::fs::write(creds.path(), expired).unwrap();
        let cache = cache.for_credentials(creds.path(), false).unwrap();
        cache.ensure_dir().unwrap();
        cache.begin_session().unwrap();
        cache.write_payload(br#"{"plan_type":"plus"}"#).unwrap();
        let refresh = server.mock("POST", "/token").expect(0).create_async().await;
        let usage = server
            .mock("GET", "/usage")
            .with_status(403)
            .expect(1)
            .create_async()
            .await;
        let endpoints = Endpoints {
            usage: format!("{}/usage", server.url()),
            token: format!("{}/token", server.url()),
        };
        let out = fetch_snapshot(
            &reqwest::Client::new(),
            creds.path(),
            &cache,
            &endpoints,
            Duration::ZERO,
        )
        .await;
        assert!(matches!(out, Err(AppError::Credentials(_))));
        assert!(!cache.payload_path().exists());
        assert_eq!(std::fs::read(creds.path()).unwrap(), expired);
        refresh.assert_async().await;
        usage.assert_async().await;
    }

    #[tokio::test]
    async fn opted_in_rotation_rebinds_cache_to_new_credentials() {
        let mut server = mockito::Server::new_async().await;
        let (_dir, cache) = cache_fixture();
        let creds = future_creds();
        std::fs::write(
            creds.path(),
            br#"{"tokens":{"access_token":"AT","refresh_token":"RT","id_token":"expired"}}"#,
        )
        .unwrap();
        let cache = cache.for_credentials(creds.path(), false).unwrap();
        let refresh = server
            .mock("POST", "/token")
            .with_body(r#"{"access_token":"new","refresh_token":"newRT","expires_in":3600}"#)
            .expect(1)
            .create_async()
            .await;
        let usage = server
            .mock("GET", "/usage")
            .match_header("authorization", "Bearer new")
            .with_body(r#"{"plan_type":"plus"}"#)
            .expect(1)
            .create_async()
            .await;
        let endpoints = Endpoints {
            usage: format!("{}/usage", server.url()),
            token: format!("{}/token", server.url()),
        };
        let client = reqwest::Client::new();
        fetch_snapshot_with_policy(
            &client,
            creds.path(),
            &cache,
            &endpoints,
            Duration::ZERO,
            true,
        )
        .await
        .unwrap();
        let previous = fetch_snapshot(
            &client,
            creds.path(),
            &cache,
            &endpoints,
            Duration::from_secs(60),
        )
        .await
        .unwrap();
        assert!(!previous.stale);
        refresh.assert_async().await;
        usage.assert_async().await;
    }

    #[tokio::test]
    async fn cold_cache_rate_limit_applies_to_usage_and_refresh() {
        for (method, route) in [("GET", "/backend-api/wham/usage"), ("POST", "/oauth/token")] {
            let mut server = mockito::Server::new_async().await;
            let limited = server
                .mock(method, route)
                .with_status(429)
                .with_header("retry-after", "600")
                .expect(1)
                .create_async()
                .await;
            let (_td, cache) = cache_fixture();
            let creds = future_creds();
            if method == "POST" {
                std::fs::write(
                    creds.path(),
                    br#"{"tokens":{"access_token":"AT","refresh_token":"RT","id_token":"unparseable"}}"#,
                )
                .unwrap();
            }
            let endpoints = Endpoints {
                usage: format!("{}/backend-api/wham/usage", server.url()),
                token: format!("{}/oauth/token", server.url()),
            };
            let client = reqwest::Client::new();
            for _ in 0..2 {
                let error = fetch_snapshot_with_policy(
                    &client,
                    creds.path(),
                    &cache,
                    &endpoints,
                    Duration::ZERO,
                    method == "POST",
                )
                .await
                .unwrap_err();
                assert!(matches!(
                    error,
                    AppError::RateLimited { retry_after: Some(delay) }
                        if delay > Duration::from_secs(590) && delay <= Duration::from_secs(600)
                ));
                std::fs::write(creds.path(), "invalid credentials").unwrap();
            }
            limited.assert_async().await;
        }
    }
}
