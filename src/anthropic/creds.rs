//! Read and write `~/.claude/.credentials.json` — the OAuth state the Claude
//! CLI maintains. Mirrors claudebar:330-333 (read) and claudebar:447-452 (write).
//!
//! On macOS the file often doesn't exist: recent Claude Code builds keep the
//! same JSON in the login Keychain instead. When the file is absent, read the
//! existing item through [`keychain`].

use std::fmt;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::cache::atomic_write;
use crate::error::{AppError, Result};

#[cfg(target_os = "macos")]
use super::keychain;

/// Only an explicit, one-shot user action may display Keychain UI.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub enum KeychainAccess {
    #[default]
    Silent,
    Authorize,
}

/// Disk shape (matches claudebar's jq paths).
#[derive(Clone, Deserialize, Serialize)]
pub struct CredentialsFile {
    #[serde(rename = "claudeAiOauth")]
    pub claude_ai_oauth: OauthCreds,
}

#[derive(Clone, Deserialize, Serialize)]
pub struct OauthCreds {
    #[serde(rename = "accessToken")]
    pub access_token: String,
    #[serde(rename = "refreshToken")]
    pub refresh_token: String,
    /// Unix epoch in **milliseconds** (claudebar:445 multiplies seconds × 1000).
    /// May arrive as a float in the wild — claudebar truncates with `%%.*`,
    /// so we accept both.
    #[serde(rename = "expiresAt", deserialize_with = "de_ms_epoch")]
    pub expires_at_ms: i64,
    #[serde(rename = "subscriptionType", default)]
    pub subscription_type: String,
    #[serde(rename = "rateLimitTier", default)]
    pub rate_limit_tier: String,
    /// Optional `scopes` array — preserved through round-trips so we don't
    /// drop information when we write back after a refresh.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scopes: Option<serde_json::Value>,
}

impl fmt::Debug for CredentialsFile {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CredentialsFile").finish_non_exhaustive()
    }
}

impl fmt::Debug for OauthCreds {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OauthCreds").finish_non_exhaustive()
    }
}

fn de_ms_epoch<'de, D>(d: D) -> std::result::Result<i64, D::Error>
where
    D: serde::Deserializer<'de>,
{
    // Accept int or float — float values like 5000.0 are truncated.
    let v = serde_json::Value::deserialize(d)?;
    match v {
        serde_json::Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                Ok(i)
            } else if let Some(f) = n.as_f64() {
                Ok(f as i64)
            } else {
                Err(serde::de::Error::custom("expiresAt not numeric"))
            }
        }
        _ => Err(serde::de::Error::custom("expiresAt must be a number")),
    }
}

impl OauthCreds {
    /// Plan label rendered the way claudebar does (claudebar:547-550):
    ///   "${sub_type^} [5x|20x]" (first letter capitalized, optional tier suffix).
    pub fn plan_label(&self) -> String {
        let mut name = capitalize_first(&self.subscription_type);
        if name.is_empty() {
            name = "Unknown".into();
        }
        if self.rate_limit_tier.contains("5x") {
            name.push_str(" 5x");
        } else if self.rate_limit_tier.contains("20x") {
            name.push_str(" 20x");
        }
        name
    }

    pub fn expires_at_secs(&self) -> i64 {
        self.expires_at_ms / 1000
    }
}

fn capitalize_first(s: &str) -> String {
    let mut chars = s.chars();
    match chars.next() {
        Some(first) => {
            let mut out = String::with_capacity(s.len());
            for c in first.to_uppercase() {
                out.push(c);
            }
            out.push_str(chars.as_str());
            out
        }
        None => String::new(),
    }
}

/// Default location: `~/.claude/.credentials.json` (Unix/macOS) or
/// `%USERPROFILE%\.claude\.credentials.json` (Windows).
///
/// Home is resolved through [`crate::cache::home_dir`] so every platform's
/// convention is honored in one place.
pub fn default_path() -> Result<PathBuf> {
    Ok(crate::cache::home_dir()?
        .join(".claude")
        .join(".credentials.json"))
}

pub fn read_from(path: &Path) -> Result<CredentialsFile> {
    read_with_store(path, KeychainAccess::Silent).map(|(creds, _)| creds)
}

pub(super) enum CredentialStore<'a> {
    File(&'a Path),
    #[cfg(target_os = "macos")]
    Keychain {
        account: String,
        default_file: &'a Path,
    },
}

pub(super) fn read_with_store(
    path: &Path,
    access: KeychainAccess,
) -> Result<(CredentialsFile, CredentialStore<'_>)> {
    #[cfg(not(target_os = "macos"))]
    let _ = access;
    match std::fs::read_to_string(path) {
        Ok(raw) => Ok((parse(&raw)?, CredentialStore::File(path))),
        #[cfg(target_os = "macos")]
        Err(e)
            if e.kind() == std::io::ErrorKind::NotFound
                && default_path().is_ok_and(|default| path == default) =>
        {
            let account = keychain::account()?;
            if let Some(raw) = keychain::read_raw(&account, access)? {
                return Ok((
                    parse(&raw)?,
                    CredentialStore::Keychain {
                        account,
                        default_file: path,
                    },
                ));
            }
            Err(AppError::io_at(path, e))
        }
        Err(e) => Err(AppError::io_at(path, e)),
    }
}

fn invalid_credentials() -> AppError {
    AppError::Credentials(
        "Could not parse Claude credentials. Run `claude` to re-authenticate.".into(),
    )
}

fn parse(raw: &str) -> Result<CredentialsFile> {
    serde_json::from_str(raw).map_err(|_| invalid_credentials())
}

fn credentials_changed() -> AppError {
    AppError::Credentials("Claude credentials changed during token refresh".into())
}

/// Merge only refreshed fields into the latest document for the original session.
fn merge_oauth(
    existing: &str,
    original: &OauthCreds,
    refreshed: &OauthCreds,
) -> Result<serde_json::Value> {
    let mut doc: serde_json::Value =
        serde_json::from_str(existing).map_err(|_| invalid_credentials())?;
    let oauth = doc
        .get_mut("claudeAiOauth")
        .and_then(serde_json::Value::as_object_mut)
        .ok_or_else(invalid_credentials)?;
    if oauth.get("accessToken").and_then(serde_json::Value::as_str) != Some(&original.access_token)
        || oauth
            .get("refreshToken")
            .and_then(serde_json::Value::as_str)
            != Some(&original.refresh_token)
    {
        return Err(credentials_changed());
    }

    oauth.insert("accessToken".into(), refreshed.access_token.clone().into());
    oauth.insert(
        "refreshToken".into(),
        refreshed.refresh_token.clone().into(),
    );
    oauth.insert("expiresAt".into(), refreshed.expires_at_ms.into());
    Ok(doc)
}

impl CredentialStore<'_> {
    pub(super) fn write_back(&self, original: &OauthCreds, refreshed: &OauthCreds) -> Result<()> {
        match self {
            Self::File(path) => {
                let existing =
                    std::fs::read_to_string(path).map_err(|e| AppError::io_at(*path, e))?;
                let doc = merge_oauth(&existing, original, refreshed)?;
                let bytes = serde_json::to_vec_pretty(&doc).map_err(|_| invalid_credentials())?;
                atomic_write(path, &bytes)
            }
            #[cfg(target_os = "macos")]
            Self::Keychain {
                account,
                default_file,
            } => keychain::update_raw(account, |raw| {
                match std::fs::symlink_metadata(default_file) {
                    Ok(_) => return Err(credentials_changed()),
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                    Err(e) => return Err(AppError::io_at(*default_file, e)),
                }
                let doc = merge_oauth(raw, original, refreshed)?;
                serde_json::to_string(&doc).map_err(|_| invalid_credentials())
            }),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use tempfile::{NamedTempFile, TempDir};

    fn write_creds(s: &str) -> NamedTempFile {
        let mut f = NamedTempFile::new().unwrap();
        f.write_all(s.as_bytes()).unwrap();
        f.flush().unwrap();
        f
    }

    /// Like `write_creds`, but writes to a named file inside a `TempDir` and
    /// closes the handle. `write_back` rewrites the file via an atomic
    /// rename-over-destination, which on Windows fails if the destination is
    /// still open (as a live `NamedTempFile` handle would be). Returns the dir
    /// (kept alive by the caller) and the closed file's path.
    fn write_creds_closed(s: &str) -> (TempDir, std::path::PathBuf) {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("credentials.json");
        std::fs::write(&path, s).unwrap();
        (dir, path)
    }

    #[test]
    fn parses_canonical_shape() {
        let f = write_creds(
            r#"{"claudeAiOauth":{
                "accessToken":"AT",
                "refreshToken":"RT",
                "expiresAt": 1735000000000,
                "subscriptionType":"max",
                "rateLimitTier":"default_claude_max_5x"
            }}"#,
        );
        let creds = read_from(f.path()).unwrap();
        assert_eq!(creds.claude_ai_oauth.access_token, "AT");
        assert_eq!(format!("{creds:?}"), "CredentialsFile { .. }");
        assert_eq!(format!("{:?}", creds.claude_ai_oauth), "OauthCreds { .. }");
        assert_eq!(creds.claude_ai_oauth.expires_at_ms, 1735000000000);
        assert_eq!(creds.claude_ai_oauth.plan_label(), "Max 5x");
    }

    #[test]
    fn accepts_float_expires_at() {
        // claudebar truncates `5000.0 → 5000`; we do the same.
        let f = write_creds(
            r#"{"claudeAiOauth":{
                "accessToken":"A","refreshToken":"R",
                "expiresAt": 5000.0,
                "subscriptionType":"pro","rateLimitTier":""
            }}"#,
        );
        let creds = read_from(f.path()).unwrap();
        assert_eq!(creds.claude_ai_oauth.expires_at_ms, 5000);
    }

    #[test]
    fn plan_label_pro_no_tier() {
        let f = write_creds(
            r#"{"claudeAiOauth":{
                "accessToken":"A","refreshToken":"R","expiresAt": 0,
                "subscriptionType":"pro","rateLimitTier":""
            }}"#,
        );
        let creds = read_from(f.path()).unwrap();
        assert_eq!(creds.claude_ai_oauth.plan_label(), "Pro");
    }

    #[test]
    fn plan_label_max_20x() {
        let f = write_creds(
            r#"{"claudeAiOauth":{
                "accessToken":"A","refreshToken":"R","expiresAt": 0,
                "subscriptionType":"max","rateLimitTier":"default_claude_max_20x"
            }}"#,
        );
        let creds = read_from(f.path()).unwrap();
        assert_eq!(creds.claude_ai_oauth.plan_label(), "Max 20x");
    }

    #[test]
    fn plan_label_empty_subscription_falls_back() {
        let f = write_creds(
            r#"{"claudeAiOauth":{
                "accessToken":"A","refreshToken":"R","expiresAt": 0,
                "subscriptionType":"","rateLimitTier":""
            }}"#,
        );
        let creds = read_from(f.path()).unwrap();
        assert_eq!(creds.claude_ai_oauth.plan_label(), "Unknown");
    }

    #[test]
    fn malformed_file_returns_credentials_error() {
        let f = write_creds(r#"{"claudeAiOauth":"mock-secret-in-malformed-creds"}"#);
        let err = read_from(f.path()).unwrap_err();
        assert!(matches!(err, AppError::Credentials(_)));
        assert!(!format!("{err:?}").contains("mock-secret-in-malformed-creds"));
    }

    #[test]
    fn explicit_missing_file_returns_io_error() {
        let dir = TempDir::new().unwrap();
        let err = read_from(&dir.path().join("explicit.json")).unwrap_err();
        assert!(matches!(err, AppError::Io { .. }));
    }

    #[test]
    fn default_path_ends_with_claude_credentials() {
        let p = default_path().unwrap();
        // The trailing two segments are stable across platforms; only the home
        // prefix differs (resolved by directories::BaseDirs).
        assert!(p.ends_with(std::path::Path::new(".claude").join(".credentials.json")));
    }

    // On Windows the home prefix is %USERPROFILE%, not $HOME — assert the
    // resolver honors it so the credential file is found natively.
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

    const ORIGINAL: &str =
        r#"{"claudeAiOauth":{"accessToken":"old","refreshToken":"old-rt","expiresAt":0}}"#;

    fn refreshed_oauth(original: &OauthCreds) -> OauthCreds {
        let mut refreshed = original.clone();
        refreshed.access_token = "new".into();
        refreshed.refresh_token = "new-rt".into();
        refreshed.expires_at_ms = 4321;
        refreshed
    }

    #[test]
    fn write_back_preserves_latest_metadata() {
        let (_dir, path) = write_creds_closed(ORIGINAL);
        let (creds, store) = read_with_store(&path, KeychainAccess::Silent).unwrap();
        let latest = r#"{"claudeAiOauth":{
            "accessToken":"old","refreshToken":"old-rt","expiresAt":0,
            "subscriptionType":"max","newField":true
        },"mcpOAuth":{"x":1}}"#;
        std::fs::write(&path, latest).unwrap();

        let original = creds.claude_ai_oauth;
        store
            .write_back(&original, &refreshed_oauth(&original))
            .unwrap();
        let doc: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(doc["mcpOAuth"]["x"], 1);
        assert_eq!(doc["claudeAiOauth"]["newField"], true);
        assert_eq!(doc["claudeAiOauth"]["subscriptionType"], "max");
        assert_eq!(doc["claudeAiOauth"]["accessToken"], "new");
        assert_eq!(doc["claudeAiOauth"]["refreshToken"], "new-rt");
        assert_eq!(doc["claudeAiOauth"]["expiresAt"], 4321);
    }

    #[test]
    fn write_back_rejects_switched_session_and_logout() {
        let (_dir, path) = write_creds_closed(ORIGINAL);
        let (creds, store) = read_with_store(&path, KeychainAccess::Silent).unwrap();
        let original = creds.claude_ai_oauth;
        let refreshed = refreshed_oauth(&original);

        let latest = ORIGINAL.replace("old-rt", "other-rt");
        std::fs::write(&path, &latest).unwrap();
        assert!(matches!(
            store.write_back(&original, &refreshed),
            Err(AppError::Credentials(_))
        ));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), latest);

        std::fs::remove_file(&path).unwrap();
        assert!(store.write_back(&original, &refreshed).is_err());
        assert!(!path.exists());
    }
}
