//! Read and write `~/.codex/auth.json` — the OAuth state the OpenAI Codex CLI
//! maintains. Mirrors codexbar's jq paths.

use std::fmt;
use std::path::{Path, PathBuf};

use base64::Engine;
use jiff::{SignedDuration, Timestamp};
use serde::{Deserialize, Serialize};

use crate::cache::atomic_write;
use crate::error::{AppError, Result};

use super::oauth::RefreshResponse;

#[derive(Clone, Deserialize, Serialize)]
pub struct AuthFile {
    pub tokens: Tokens,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_refresh: Option<String>,
    #[serde(flatten, default)]
    pub extra: serde_json::Map<String, serde_json::Value>,
}

#[derive(Clone, Deserialize, Serialize)]
pub struct Tokens {
    pub access_token: String,
    pub refresh_token: String,
    pub id_token: String,
    #[serde(default)]
    pub account_id: Option<String>,
    /// Optional explicit expiry from the OAuth server. When absent, we infer
    /// from the id_token's `exp` claim.
    #[serde(default)]
    pub expires_at: Option<String>,
    #[serde(flatten, default)]
    pub extra: serde_json::Map<String, serde_json::Value>,
}

impl fmt::Debug for AuthFile {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AuthFile").finish_non_exhaustive()
    }
}

impl fmt::Debug for Tokens {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Tokens").finish_non_exhaustive()
    }
}

/// Default location: `~/.codex/auth.json` (Unix/macOS) or
/// `%USERPROFILE%\.codex\auth.json` (Windows).
///
/// Home is resolved through [`crate::cache::home_dir`] so every platform's
/// convention is honored in one place.
pub fn default_path() -> Result<PathBuf> {
    Ok(crate::cache::home_dir()?.join(".codex").join("auth.json"))
}

pub fn read_from(path: &Path) -> Result<AuthFile> {
    let raw = std::fs::read_to_string(path).map_err(|e| AppError::io_at(path, e))?;
    serde_json::from_str(&raw).map_err(|_| {
        AppError::Credentials(
            "Could not parse Codex credentials. Run `codex login` to re-authenticate.".into(),
        )
    })
}

/// Persist a refresh only if the original session still owns this file.
pub(super) fn write_back(
    path: &Path,
    original: &AuthFile,
    refreshed: RefreshResponse,
    now: Timestamp,
) -> Result<AuthFile> {
    let mut latest = read_from(path)?;
    let tokens = &mut latest.tokens;
    if tokens.access_token != original.tokens.access_token
        || tokens.refresh_token != original.tokens.refresh_token
        || tokens.id_token != original.tokens.id_token
        || tokens.account_id != original.tokens.account_id
        || latest.extra.get("auth_mode") != original.extra.get("auth_mode")
        || latest.extra.get("OPENAI_API_KEY") != original.extra.get("OPENAI_API_KEY")
    {
        return Err(AppError::Credentials(
            "Codex credentials changed during token refresh".into(),
        ));
    }

    tokens.access_token = refreshed.access_token;
    if let Some(refresh_token) = refreshed.refresh_token {
        tokens.refresh_token = refresh_token;
    }
    if let Some(id_token) = refreshed.id_token {
        tokens.id_token = id_token;
        tokens.expires_at = None;
    }
    if let Some(expiry) = refreshed
        .expires_in
        .and_then(|seconds| i64::try_from(seconds).ok())
        .map(SignedDuration::from_secs)
        .and_then(|delta| now.checked_add(delta).ok())
    {
        tokens.expires_at = Some(crate::format::rfc3339(expiry));
    }

    let bytes = serde_json::to_vec_pretty(&latest).map_err(|_| {
        AppError::Credentials("Could not serialize refreshed Codex credentials".into())
    })?;
    atomic_write(path, &bytes)?;
    Ok(latest)
}

impl Tokens {
    /// Compute the Unix-seconds expiry from the explicit OAuth expiry or the ID token.
    pub fn expires_at_secs(&self) -> i64 {
        self.expires_at
            .as_deref()
            .and_then(|value| value.parse::<Timestamp>().ok())
            .map(|expiry| expiry.as_second())
            .or_else(|| parse_jwt_exp(&self.id_token))
            .unwrap_or(0)
    }

    /// Plan tier from the id_token's nested claim
    /// `https://api.openai.com/auth.chatgpt_plan_type`.
    pub fn plan_type_from_id_token(&self) -> Option<String> {
        let claims = parse_jwt_claims(&self.id_token)?;
        claims
            .get("https://api.openai.com/auth")
            .and_then(|v| v.get("chatgpt_plan_type"))
            .and_then(|v| v.as_str())
            .map(|s| s.to_string())
    }
}

/// Parse a JWT's `exp` claim. Returns None for malformed tokens.
fn parse_jwt_exp(token: &str) -> Option<i64> {
    let claims = parse_jwt_claims(token)?;
    claims
        .get("exp")
        .and_then(|v| v.as_i64())
        .or_else(|| claims.get("exp").and_then(|v| v.as_f64()).map(|f| f as i64))
}

fn parse_jwt_claims(token: &str) -> Option<serde_json::Value> {
    let mut parts = token.split('.');
    let _header = parts.next()?;
    let payload = parts.next()?;
    let decoded = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(payload)
        .or_else(|_| base64::engine::general_purpose::URL_SAFE.decode(payload))
        .ok()?;
    serde_json::from_slice(&decoded).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use tempfile::{NamedTempFile, TempDir};

    fn write_auth(s: &str) -> NamedTempFile {
        let mut f = NamedTempFile::new().unwrap();
        f.write_all(s.as_bytes()).unwrap();
        f.flush().unwrap();
        f
    }

    /// Like `write_auth`, but writes to a named file inside a `TempDir` and
    /// closes the handle, so `write_back`'s atomic rename-over-destination
    /// succeeds on Windows (which refuses to replace a still-open file).
    fn write_auth_closed(s: &str) -> (TempDir, std::path::PathBuf) {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("auth.json");
        std::fs::write(&path, s).unwrap();
        (dir, path)
    }

    /// Build a fake JWT with the given claims (no signature verification).
    fn fake_jwt(claims: serde_json::Value) -> String {
        let header = base64::engine::general_purpose::URL_SAFE_NO_PAD
            .encode(br#"{"alg":"none","typ":"JWT"}"#);
        let payload =
            base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(claims.to_string().as_bytes());
        format!("{header}.{payload}.sig")
    }

    #[test]
    fn parses_minimal_auth_file() {
        let jwt = fake_jwt(serde_json::json!({"exp": 1234567890}));
        let body = format!(
            r#"{{"tokens":{{"access_token":"AT","refresh_token":"RT",
                "id_token":"{jwt}","account_id":"acc"}}}}"#
        );
        let f = write_auth(&body);
        let auth = read_from(f.path()).unwrap();
        assert_eq!(auth.tokens.access_token, "AT");
        assert_eq!(format!("{auth:?}"), "AuthFile { .. }");
        assert_eq!(format!("{:?}", auth.tokens), "Tokens { .. }");
        assert_eq!(auth.tokens.account_id.as_deref(), Some("acc"));
        assert_eq!(auth.tokens.expires_at_secs(), 1234567890);
    }

    #[test]
    fn extracts_plan_type_from_id_token() {
        let jwt = fake_jwt(serde_json::json!({
            "exp": 1234567890,
            "https://api.openai.com/auth": {"chatgpt_plan_type": "plus"}
        }));
        let body = format!(
            r#"{{"tokens":{{"access_token":"AT","refresh_token":"RT","id_token":"{jwt}"}}}}"#
        );
        let f = write_auth(&body);
        let auth = read_from(f.path()).unwrap();
        assert_eq!(
            auth.tokens.plan_type_from_id_token().as_deref(),
            Some("plus")
        );
    }

    #[test]
    fn malformed_jwt_returns_zero_exp() {
        let body = r#"{"tokens":{"access_token":"x","refresh_token":"y","id_token":"not.a.jwt"}}"#;
        let f = write_auth(body);
        let auth = read_from(f.path()).unwrap();
        assert_eq!(auth.tokens.expires_at_secs(), 0);
        assert!(auth.tokens.plan_type_from_id_token().is_none());
    }

    #[test]
    fn malformed_file_returns_credentials_error() {
        let f = write_auth(r#"{"tokens":"mock-secret-in-malformed-creds"}"#);
        let err = read_from(f.path()).unwrap_err();
        assert!(matches!(err, AppError::Credentials(_)));
        assert!(!format!("{err:?}").contains("mock-secret-in-malformed-creds"));
    }

    const ORIGINAL: &str = r#"{"tokens":{"access_token":"old","refresh_token":"old-rt","id_token":"old-id","account_id":"account"}}"#;

    fn refresh_response() -> RefreshResponse {
        RefreshResponse {
            access_token: "new".into(),
            refresh_token: None,
            id_token: None,
            expires_in: Some(3600),
        }
    }

    #[test]
    fn write_back_preserves_latest_fields_and_uses_refresh_expiry_without_id_token() {
        let (_dir, path) = write_auth_closed(ORIGINAL);
        let original = read_from(&path).unwrap();
        let mut latest: serde_json::Value = serde_json::from_str(ORIGINAL).unwrap();
        latest["new_field"] = "keep".into();
        latest["tokens"]["new_token_field"] = "also keep".into();
        std::fs::write(&path, latest.to_string()).unwrap();

        let now = Timestamp::from_second(1_000_000).unwrap();
        write_back(&path, &original, refresh_response(), now).unwrap();
        let updated = read_from(&path).unwrap();
        assert_eq!(updated.extra["new_field"], "keep");
        assert_eq!(updated.tokens.extra["new_token_field"], "also keep");
        assert_eq!(updated.tokens.access_token, "new");
        assert_eq!(updated.tokens.refresh_token, "old-rt");
        assert_eq!(updated.tokens.id_token, "old-id");
        assert_eq!(updated.tokens.expires_at_secs(), now.as_second() + 3600);
    }

    #[test]
    fn write_back_rejects_account_switch_and_logout() {
        let (_dir, path) = write_auth_closed(ORIGINAL);
        let original = read_from(&path).unwrap();
        let now = Timestamp::from_second(1_000_000).unwrap();
        let changed = ORIGINAL.replace(r#""account""#, r#""other-account""#);
        std::fs::write(&path, &changed).unwrap();

        assert!(matches!(
            write_back(&path, &original, refresh_response(), now),
            Err(AppError::Credentials(_))
        ));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), changed);

        std::fs::remove_file(&path).unwrap();
        assert!(write_back(&path, &original, refresh_response(), now).is_err());
        assert!(!path.exists());
    }

    #[test]
    fn default_path_ends_with_codex_auth() {
        let p = default_path().unwrap();
        // Trailing segments are stable across platforms; only the home prefix
        // differs (resolved by directories::BaseDirs).
        assert!(p.ends_with(std::path::Path::new(".codex").join("auth.json")));
    }

    // On Windows the home prefix is %USERPROFILE%, not $HOME.
    #[cfg(windows)]
    #[test]
    fn default_path_uses_userprofile_on_windows() {
        let p = default_path().unwrap();
        let userprofile = std::env::var("USERPROFILE").expect("USERPROFILE set on Windows");
        // directories::BaseDirs resolves the home via SHGetKnownFolderPath, which
        // can differ from %USERPROFILE% in casing or path separator. Compare on a
        // normalized basis (lowercased, backslashes) rather than Path::starts_with,
        // which compares components case-sensitively even on Windows.
        let norm = |s: &str| s.to_lowercase().replace('/', "\\");
        let p_norm = norm(&p.to_string_lossy());
        let up_norm = norm(&userprofile);
        assert!(
            p_norm.starts_with(up_norm.as_str()),
            "{} should live under {}",
            p.display(),
            userprofile
        );
    }
}
