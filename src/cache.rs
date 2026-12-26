//! Per-vendor on-disk cache with atomic writes, TTL checks, and inter-process
//! locking.
//!
//! Mirrors claudebar's cache layout but per-vendor:
//!   `~/.cache/ai-usagebar/<vendor>/usage.json`         payload
//!   `~/.cache/ai-usagebar/<vendor>/.stale`             marker (cache is stale)
//!   `~/.cache/ai-usagebar/<vendor>/.last_error`        HTTP code
//!   `~/.cache/ai-usagebar/<vendor>/.retry_after`       Unix deadline in milliseconds
//!   `~/.cache/ai-usagebar/<vendor>/.plan`              usage plan hint
//!   `~/.cache/ai-usagebar/<vendor>/.session`           credential revision
//!   `~/.cache/ai-usagebar/<vendor>/.fetch.lock`        flock target
//!
//! Multi-monitor safety: callers should `acquire_lock()` before the refresh+
//! fetch window, mirroring claudebar:402-407's `exec 9>"$_lockfile" / flock`.

use std::fs::{self, File, OpenOptions};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use fs2::FileExt;
use sha2::{Digest, Sha256};

use crate::error::{AppError, Result};

/// Default TTL — claudebar's `CACHE_TTL=60`.
pub const DEFAULT_TTL: Duration = Duration::from_secs(60);

/// Maximum staleness before we refuse to serve cached data even on failure.
/// Mirrors claudebar's `WEEKLY_WINDOW` (7 days).
pub const MAX_STALE: Duration = Duration::from_secs(7 * 24 * 3600);

const MIN_RETRY_AFTER: Duration = DEFAULT_TTL;
pub(crate) const DEFAULT_RETRY_AFTER: Duration = Duration::from_secs(5 * 60);
const MAX_RETRY_AFTER: Duration = Duration::from_secs(60 * 60);
const MAX_PAYLOAD_BYTES: u64 = 1024 * 1024;
const MAX_PLAN_BYTES: u64 = 256;

/// Per-vendor cache directory and helper API.
///
/// Construct with [`Cache::for_vendor`]; the directory is created lazily.
#[derive(Debug, Clone)]
pub struct Cache {
    dir: PathBuf,
    source: Option<CredentialSource>,
}

#[derive(Debug, Clone)]
enum CredentialSource {
    File { path: PathBuf, canonical: PathBuf },
    Keychain { default_file: PathBuf },
}

impl CredentialSource {
    /// Compare only metadata. Reading a cached usage sample must not require
    /// opening a credential file or copying a password out of the Keychain.
    fn revision(&self) -> Result<String> {
        match self {
            Self::File { path, canonical } => {
                if fs::canonicalize(path).as_ref().ok() != Some(canonical) {
                    return Err(session_changed());
                }
                let meta = fs::metadata(canonical).map_err(|_| session_changed())?;
                if !meta.is_file() {
                    return Err(session_changed());
                }
                let mut hash = DefaultHasher::new();
                canonical.hash(&mut hash);
                meta.len().hash(&mut hash);
                #[cfg(unix)]
                {
                    use std::os::unix::fs::MetadataExt;
                    (
                        meta.dev(),
                        meta.ino(),
                        meta.mtime(),
                        meta.mtime_nsec(),
                        meta.ctime(),
                        meta.ctime_nsec(),
                    )
                        .hash(&mut hash);
                }
                #[cfg(not(unix))]
                {
                    meta.created()
                        .map_err(|_| session_changed())?
                        .hash(&mut hash);
                    meta.modified()
                        .map_err(|_| session_changed())?
                        .hash(&mut hash);
                }
                Ok(format!("file-{:016x}", hash.finish()))
            }
            Self::Keychain { default_file } => {
                // Even a dangling symlink must not silently select Keychain.
                if !matches!(fs::symlink_metadata(default_file), Err(e) if e.kind() == std::io::ErrorKind::NotFound)
                {
                    return Err(session_changed());
                }
                #[cfg(target_os = "macos")]
                {
                    crate::anthropic::keychain::revision()
                }
                #[cfg(not(target_os = "macos"))]
                {
                    Err(session_changed())
                }
            }
        }
    }
}

fn session_changed() -> AppError {
    AppError::Credentials("Credential source changed or is unavailable".into())
}

fn remove_if_present(path: PathBuf) -> Result<()> {
    match fs::remove_file(&path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(AppError::io_at(path, e)),
    }
}

impl Cache {
    /// Build a cache rooted at `~/.cache/ai-usagebar/<vendor>` (or under
    /// `$XDG_CACHE_HOME` when set).
    pub fn for_vendor(vendor: &str) -> Result<Self> {
        let base = xdg_cache_dir()?.join("ai-usagebar").join(vendor);
        Ok(Self::at(base))
    }

    /// Cache rooted at an arbitrary directory — for tests.
    pub fn at(path: PathBuf) -> Self {
        Self {
            dir: path,
            source: None,
        }
    }

    /// Keep usage and backoff separate across credential sources. Only the
    /// canonical file path is hashed for naming. No tokens enter the cache key.
    pub(crate) fn for_credentials(mut self, path: &Path, allow_keychain: bool) -> Result<Self> {
        match fs::canonicalize(path) {
            Ok(file) => {
                let mut hash = DefaultHasher::new();
                file.hash(&mut hash);
                self.dir.push(format!("profile-{:016x}", hash.finish()));
                self.source = Some(CredentialSource::File {
                    path: path.to_owned(),
                    canonical: file,
                });
            }
            Err(e) if allow_keychain && e.kind() == std::io::ErrorKind::NotFound => {
                self.dir.push("keychain");
                self.source = Some(CredentialSource::Keychain {
                    default_file: path.to_owned(),
                });
            }
            Err(e) => return Err(AppError::io_at(path, e)),
        }
        Ok(self)
    }

    /// Call under the fetch lock, before examining cached data or backoff.
    /// Unmarked data predates session checks. Replace the marker last so that
    /// a partial cleanup never reassigns the old snapshot to a new account.
    pub(crate) fn begin_session(&self) -> Result<Option<String>> {
        let Some(source) = &self.source else {
            return Ok(None);
        };
        let revision = source.revision()?;
        self.bind_session(&revision)?;
        Ok(Some(revision))
    }

    /// API vendors already hold the key in memory. Bind the cached data to a
    /// domain-separated digest without storing the key itself or a key prefix.
    pub(crate) fn begin_api_session(&self, api_key: &str) -> Result<()> {
        if api_key.trim().is_empty() {
            return Err(session_changed());
        }
        let digest = Sha256::new()
            .chain_update(b"ai-usagebar/api-session/v1\0")
            .chain_update(api_key.as_bytes())
            .finalize();
        self.bind_session(&format!("{digest:x}"))
    }

    fn bind_session(&self, revision: &str) -> Result<()> {
        let marker = self.dir.join(".session");
        if !fs::symlink_metadata(&marker).is_ok_and(|m| m.is_file())
            || read_limited(&marker, 64).as_deref().ok() != Some(revision.as_bytes())
        {
            self.discard_snapshot()?;
            remove_if_present(self.retry_after_path())?;
            atomic_write(&marker, revision.as_bytes())?;
        }
        Ok(())
    }

    /// Check again before returning any result. The vendor CLI doesn't hold
    /// our lock and can replace or delete its login during a fetch.
    pub(crate) fn verify_session(&self, expected: &Option<String>) -> Result<()> {
        let current = self
            .source
            .as_ref()
            .map(CredentialSource::revision)
            .transpose();
        if current.as_ref().ok() != Some(expected) {
            self.discard_snapshot()?;
            return Err(session_changed());
        }
        Ok(())
    }

    /// Invalidate the display on authorization failure without bypassing
    /// backoff for this session. Unlink only the known files, never targets.
    pub(crate) fn discard_snapshot(&self) -> Result<()> {
        remove_if_present(self.payload_path())?;
        remove_if_present(self.plan_path())?;
        remove_if_present(self.last_error_path())?;
        remove_if_present(self.stale_path())
    }

    /// Ensure the directory exists. Safe to call repeatedly.
    pub fn ensure_dir(&self) -> Result<()> {
        ensure_private_dir(&self.dir)
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    pub fn payload_path(&self) -> PathBuf {
        self.dir.join("usage.json")
    }
    pub fn stale_path(&self) -> PathBuf {
        self.dir.join(".stale")
    }
    pub fn last_error_path(&self) -> PathBuf {
        self.dir.join(".last_error")
    }
    fn retry_after_path(&self) -> PathBuf {
        self.dir.join(".retry_after")
    }
    fn plan_path(&self) -> PathBuf {
        self.dir.join(".plan")
    }
    pub fn lock_path(&self) -> PathBuf {
        self.dir.join(".fetch.lock")
    }

    /// Age of the payload (`None` if it doesn't exist). Used by the widget to
    /// decide whether the 60s cache window applies.
    pub fn payload_age(&self) -> Option<Duration> {
        let meta = fs::metadata(self.payload_path()).ok()?;
        let mtime = meta.modified().ok()?;
        if let Some(CredentialSource::File { path, .. }) = &self.source
            && fs::metadata(path).ok()?.modified().ok()? > mtime
        {
            return None;
        }
        SystemTime::now().duration_since(mtime).ok()
    }

    /// Returns the cached payload only if it is younger than `ttl`. Used as
    /// the fast path in `_fetch_usage` (claudebar:343-349).
    pub fn fresh_payload(&self, ttl: Duration) -> Result<Option<Vec<u8>>> {
        let Some(age) = self.payload_age() else {
            return Ok(None);
        };
        if age < ttl.min(MAX_STALE) {
            self.read_payload().map(Some)
        } else {
            Ok(None)
        }
    }

    /// Allow stale fallback only within the retention window and for an
    /// unchanged credential source.
    pub fn maybe_payload(&self) -> Result<Option<Vec<u8>>> {
        if self.payload_age().is_none_or(|age| age > MAX_STALE) {
            return Ok(None);
        }
        self.read_payload().map(Some)
    }

    fn read_payload(&self) -> Result<Vec<u8>> {
        read_limited(&self.payload_path(), MAX_PAYLOAD_BYTES)
    }

    /// Atomically write a new payload. Uses `tempfile + persist` (POSIX
    /// rename), matching claudebar's `mktemp + mv` invariant.
    pub fn write_payload(&self, bytes: &[u8]) -> Result<()> {
        self.ensure_dir()?;
        let mut tmp = tempfile::Builder::new()
            .prefix(".usage.")
            .tempfile_in(&self.dir)
            .map_err(|e| AppError::io_at(&self.dir, e))?;
        tmp.write_all(bytes)
            .map_err(|e| AppError::io_at(tmp.path(), e))?;
        tmp.as_file_mut()
            .sync_all()
            .map_err(|e| AppError::io_at(tmp.path(), e))?;
        tmp.persist(self.payload_path())
            .map_err(|e| AppError::io_at(self.payload_path(), e.error))?;
        // A successful write clears any stale and rate limit markers.
        let _ = fs::remove_file(self.retry_after_path());
        let _ = fs::remove_file(self.stale_path());
        let _ = fs::remove_file(self.last_error_path());
        Ok(())
    }

    /// Mark the cache as stale. Idempotent.
    pub fn mark_stale(&self) {
        let _ = atomic_write(&self.stale_path(), b"");
    }

    pub fn is_stale(&self) -> bool {
        self.stale_path().exists()
    }

    /// Record only the status. Older versions wrote arbitrary upstream text to
    /// this file, so readers must ignore everything after the status line.
    pub fn write_last_error(&self, code: u16, _message: &str) {
        let _ = atomic_write(&self.last_error_path(), code.to_string().as_bytes());
    }

    /// Best-effort removal of the `.last_error` marker.
    pub fn clear_last_error(&self) {
        let _ = fs::remove_file(self.last_error_path());
    }

    pub fn read_last_error(&self) -> Option<(u16, String)> {
        use std::io::{BufRead, BufReader};

        let mut status = String::new();
        BufReader::new(File::open(self.last_error_path()).ok()?)
            .take(8)
            .read_line(&mut status)
            .ok()?;
        let code = status.trim().parse().ok()?;
        Some((code, status_message(code).into()))
    }

    /// Call with the vendor fetch lock held. The deadline is independent of the
    /// usage payload so a first request can enforce backoff too.
    pub(crate) fn record_rate_limit(&self, retry_after: Option<Duration>) -> Result<Duration> {
        let delay = retry_after
            .unwrap_or(DEFAULT_RETRY_AFTER)
            .clamp(MIN_RETRY_AFTER, MAX_RETRY_AFTER);
        let deadline = unix_millis() + delay.as_millis();
        atomic_write(&self.retry_after_path(), deadline.to_string().as_bytes())?;
        self.mark_stale();
        self.write_last_error(429, "");
        Ok(delay)
    }

    pub(crate) fn rate_limit_remaining(&self) -> Option<Duration> {
        let bytes = read_limited(&self.retry_after_path(), 39).ok()?;
        let deadline = std::str::from_utf8(&bytes).ok()?.parse::<u128>().ok()?;
        let millis = deadline.checked_sub(unix_millis())?;
        if millis == 0 || millis > MAX_RETRY_AFTER.as_millis() {
            return None;
        }
        Some(Duration::from_millis(millis as u64))
    }

    pub(crate) fn read_plan_hint(&self) -> Option<String> {
        let bytes = read_limited(&self.plan_path(), MAX_PLAN_BYTES).ok()?;
        String::from_utf8(bytes).ok()
    }

    /// Store the display label alone so normal cache hits need no credentials.
    /// An empty string records that the credentials had no plan hint.
    pub(crate) fn write_plan_hint(&self, plan_hint: &str) {
        let bytes = if plan_hint.len() as u64 <= MAX_PLAN_BYTES {
            plan_hint.as_bytes()
        } else {
            b""
        };
        let _ = atomic_write(&self.plan_path(), bytes);
    }
}

pub(crate) fn status_message(code: u16) -> &'static str {
    match code {
        0 => "Unexpected response",
        401 | 403 => "Authorization failed",
        429 => "Rate limited",
        500..=599 => "Service unavailable",
        _ => "Request failed",
    }
}

fn unix_millis() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
}

/// Acquire an exclusive flock on `path`, blocking up to `timeout`.
/// Returned guard releases the lock on drop.
///
/// The flock file is created if missing, but its content is unused — only
/// the lock matters.
pub fn acquire_lock(path: &Path, timeout: Duration) -> Result<LockGuard> {
    if let Some(parent) = path.parent() {
        ensure_private_dir(parent)?;
    }
    let f = OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .open(path)
        .map_err(|e| AppError::io_at(path, e))?;

    let deadline = std::time::Instant::now() + timeout;
    loop {
        match f.try_lock_exclusive() {
            Ok(()) => return Ok(LockGuard { file: f }),
            Err(_) => {
                if std::time::Instant::now() >= deadline {
                    return Err(AppError::Other(format!(
                        "cache lock timeout after {:?}",
                        timeout
                    )));
                }
                std::thread::sleep(Duration::from_millis(50));
            }
        }
    }
}

/// Releases the flock on drop. Holding this across an `.await` is fine as
/// long as you don't move it across tasks (we always use it in `tokio::main`
/// on a single thread).
pub struct LockGuard {
    file: File,
}

impl Drop for LockGuard {
    fn drop(&mut self) {
        let _ = FileExt::unlock(&self.file);
    }
}

/// Atomic write helper used by `write_last_error`. Public for vendors that
/// need to write small sidecar files (credentials, etc.).
pub fn atomic_write(path: &Path, bytes: &[u8]) -> Result<()> {
    let dir = path.parent().ok_or_else(|| {
        AppError::Other(format!(
            "atomic_write: path has no parent: {}",
            path.display()
        ))
    })?;
    ensure_private_dir(dir)?;
    let mut tmp = tempfile::Builder::new()
        .prefix(".tmp.")
        .tempfile_in(dir)
        .map_err(|e| AppError::io_at(dir, e))?;
    tmp.write_all(bytes)
        .map_err(|e| AppError::io_at(tmp.path(), e))?;
    tmp.as_file_mut()
        .sync_all()
        .map_err(|e| AppError::io_at(tmp.path(), e))?;
    tmp.persist(path)
        .map_err(|e| AppError::io_at(path, e.error))?;
    Ok(())
}

fn ensure_private_dir(path: &Path) -> Result<()> {
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(path).map_err(|e| AppError::io_at(path, e))
}

fn read_limited(path: &Path, limit: u64) -> Result<Vec<u8>> {
    let file = File::open(path).map_err(|e| AppError::io_at(path, e))?;
    let mut bytes = Vec::new();
    file.take(limit + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| AppError::io_at(path, e))?;
    if bytes.len() as u64 > limit {
        return Err(AppError::Schema("cache file exceeds size limit".into()));
    }
    Ok(bytes)
}

fn xdg_cache_dir() -> Result<PathBuf> {
    directories::BaseDirs::new()
        .map(|b| b.cache_dir().to_path_buf())
        .ok_or_else(|| AppError::Other("could not resolve XDG cache dir (no HOME?)".into()))
}

/// The user's home directory, resolved cross-platform via `directories`
/// (`$HOME` on Unix/macOS, `%USERPROFILE%` / the Known Folder on Windows).
///
/// The OAuth-credential vendors (`anthropic`, `openai`) read their CLI-managed
/// files from fixed dotfiles under `$HOME`; they share this resolver the same
/// way they already share [`atomic_write`], so home resolution lives in one
/// place rather than being reimplemented per vendor.
pub fn home_dir() -> Result<PathBuf> {
    directories::BaseDirs::new()
        .map(|b| b.home_dir().to_path_buf())
        .ok_or_else(|| AppError::Other("could not resolve home directory (no HOME?)".into()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn fixture() -> (TempDir, Cache) {
        let td = TempDir::new().unwrap();
        let cache = Cache::at(td.path().join("anthropic"));
        cache.ensure_dir().unwrap();
        (td, cache)
    }

    #[test]
    fn profile_switch_and_logout_do_not_reuse_payloads() {
        let (td, base) = fixture();
        let a = td.path().join("a");
        let b = td.path().join("b");
        fs::write(&a, b"one").unwrap();
        fs::write(&b, b"two").unwrap();
        let first = base.clone().for_credentials(&a, false).unwrap();
        let second = base.clone().for_credentials(&b, false).unwrap();
        first.write_payload(b"first").unwrap();
        first.record_rate_limit(None).unwrap();
        assert!(second.maybe_payload().unwrap().is_none());
        assert!(second.rate_limit_remaining().is_none());
        assert!(first.fresh_payload(DEFAULT_TTL).unwrap().is_some());
        fs::remove_file(&a).unwrap();
        assert!(first.maybe_payload().unwrap().is_none());
        assert!(base.clone().for_credentials(&a, false).is_err());
        assert_ne!(base.for_credentials(&a, true).unwrap().dir(), first.dir());
    }

    #[test]
    fn api_key_switch_isolates_cached_usage_and_cooldown() {
        let (_td, cache) = fixture();
        let _lock = acquire_lock(&cache.lock_path(), Duration::from_secs(1)).unwrap();
        assert!(cache.begin_api_session("  ").is_err());
        cache.begin_api_session("first-fixture").unwrap();
        let marker = fs::read_to_string(cache.dir().join(".session")).unwrap();
        assert_eq!(marker.len(), 64);
        assert!(!marker.contains("first-fixture"));
        cache.write_payload(b"first").unwrap();
        cache.record_rate_limit(None).unwrap();
        cache.begin_api_session("first-fixture").unwrap();
        assert!(cache.maybe_payload().unwrap().is_some());
        assert!(cache.rate_limit_remaining().is_some());
        cache.begin_api_session("second-fixture").unwrap();
        assert!(cache.maybe_payload().unwrap().is_none());
        assert!(cache.rate_limit_remaining().is_none());
        assert!(cache.read_last_error().is_none());
    }

    #[test]
    fn backdated_replacement_cannot_inherit_usage_plan_or_backoff() {
        let (td, base) = fixture();
        let path = td.path().join("login");
        fs::write(&path, b"one").unwrap();
        let cache = base.for_credentials(&path, false).unwrap();
        let _lock = acquire_lock(&cache.lock_path(), Duration::from_secs(1)).unwrap();
        let first = cache.begin_session().unwrap();
        assert!(first.is_some());
        cache.write_payload(b"usage").unwrap();
        cache.write_plan_hint("plan");
        cache.record_rate_limit(None).unwrap();
        assert_eq!(cache.begin_session().unwrap(), first);
        assert!(cache.rate_limit_remaining().is_some());
        assert!(cache.maybe_payload().unwrap().is_some());

        let replacement = td.path().join("replacement");
        fs::write(&replacement, b"two").unwrap();
        File::options()
            .write(true)
            .open(&replacement)
            .unwrap()
            .set_modified(UNIX_EPOCH + Duration::from_secs(1))
            .unwrap();
        fs::rename(replacement, &path).unwrap();
        let second = cache.begin_session().unwrap();
        assert_ne!(second, first);
        assert!(cache.maybe_payload().unwrap().is_none());
        assert!(cache.read_plan_hint().is_none());
        assert!(cache.read_last_error().is_none());
        assert!(!cache.is_stale());
        assert!(cache.rate_limit_remaining().is_none());

        cache.write_payload(b"new usage").unwrap();
        fs::remove_file(&path).unwrap();
        assert!(cache.verify_session(&second).is_err());
        assert!(!cache.payload_path().exists());
        assert!(cache.begin_session().is_err());
    }

    #[test]
    fn unmarked_cache_is_cold_and_failed_cleanup_cannot_advance_session() {
        let (td, base) = fixture();
        let path = td.path().join("login");
        fs::write(&path, b"one").unwrap();
        let cache = base.for_credentials(&path, false).unwrap();
        let _lock = acquire_lock(&cache.lock_path(), Duration::from_secs(1)).unwrap();
        cache.write_payload(b"legacy").unwrap();
        fs::create_dir(cache.plan_path()).unwrap();
        assert!(cache.begin_session().is_err());
        assert!(!cache.dir().join(".session").exists());
        fs::remove_dir(cache.plan_path()).unwrap();
        cache.write_payload(b"legacy").unwrap();
        cache.write_plan_hint("old plan");
        let revision = cache.begin_session().unwrap();
        assert!(cache.read_plan_hint().is_none());
        assert!(cache.maybe_payload().unwrap().is_none());
        cache.verify_session(&revision).unwrap();
        cache.record_rate_limit(None).unwrap();
        cache.discard_snapshot().unwrap();
        assert!(cache.rate_limit_remaining().is_some());
    }

    #[cfg(unix)]
    #[test]
    fn retargeted_login_and_file_appearing_before_keychain_access_fail_closed() {
        use std::os::unix::fs::symlink;
        let (td, base) = fixture();
        let path = td.path().join("login");
        let keychain = base.clone().for_credentials(&path, true).unwrap();
        let a = td.path().join("a");
        let b = td.path().join("b");
        symlink(&a, &path).unwrap();
        // The symlink already exists, so no live Keychain lookup can occur.
        assert!(keychain.begin_session().is_err());
        fs::write(&a, b"one").unwrap();
        fs::write(&b, b"two").unwrap();
        let file = base.for_credentials(&path, false).unwrap();
        let _lock = acquire_lock(&file.lock_path(), Duration::from_secs(1)).unwrap();
        let revision = file.begin_session().unwrap();
        fs::remove_file(&path).unwrap();
        symlink(&b, &path).unwrap();
        assert!(file.verify_session(&revision).is_err());
        assert!(file.begin_session().is_err());
    }

    #[test]
    fn refuses_expired_stale_fallback() {
        let (_td, cache) = fixture();
        cache.write_payload(b"expired").unwrap();
        File::options()
            .write(true)
            .open(cache.payload_path())
            .unwrap()
            .set_modified(SystemTime::now() - MAX_STALE - Duration::from_secs(2))
            .unwrap();
        assert!(cache.maybe_payload().unwrap().is_none());
    }

    #[test]
    fn ensure_dir_is_idempotent() {
        let (_td, cache) = fixture();
        cache.ensure_dir().unwrap();
        cache.ensure_dir().unwrap();
        assert!(cache.dir().is_dir());
    }

    #[test]
    fn write_then_read_round_trip() {
        let (_td, cache) = fixture();
        cache.write_payload(b"hello world").unwrap();
        let got = cache.maybe_payload().unwrap();
        assert_eq!(got.as_deref(), Some(&b"hello world"[..]));
    }

    #[test]
    fn maybe_payload_returns_none_when_missing() {
        let (_td, cache) = fixture();
        assert!(cache.maybe_payload().unwrap().is_none());
    }

    #[test]
    fn rejects_oversized_cached_payload_and_plan_hint() {
        let (_td, cache) = fixture();
        fs::write(
            cache.payload_path(),
            vec![b'x'; MAX_PAYLOAD_BYTES as usize + 1],
        )
        .unwrap();
        fs::write(cache.plan_path(), vec![b'x'; MAX_PLAN_BYTES as usize + 1]).unwrap();
        assert!(matches!(cache.maybe_payload(), Err(AppError::Schema(_))));
        assert!(cache.read_plan_hint().is_none());
    }

    #[cfg(unix)]
    #[test]
    fn cache_directory_is_private_and_stale_marker_replaces_symlink() {
        use std::os::unix::fs::{PermissionsExt, symlink};

        let (td, cache) = fixture();
        assert_eq!(
            fs::metadata(cache.dir()).unwrap().permissions().mode() & 0o077,
            0
        );
        let target = td.path().join("other");
        fs::write(&target, "untouched").unwrap();
        symlink(&target, cache.stale_path()).unwrap();
        cache.mark_stale();
        assert!(cache.is_stale());
        assert!(
            !fs::symlink_metadata(cache.stale_path())
                .unwrap()
                .is_symlink()
        );
        assert_eq!(fs::read_to_string(target).unwrap(), "untouched");
    }

    #[test]
    fn fresh_payload_respects_ttl() {
        let (_td, cache) = fixture();
        cache.write_payload(b"x").unwrap();
        // Fresh = within a generous TTL.
        assert!(
            cache
                .fresh_payload(Duration::from_secs(10))
                .unwrap()
                .is_some()
        );
        // Force "stale" by passing a zero TTL — payload is older than 0s.
        assert!(
            cache
                .fresh_payload(Duration::from_secs(0))
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn write_clears_stale_marker_and_last_error() {
        let (_td, cache) = fixture();
        cache.mark_stale();
        cache.write_last_error(429, "rate limited");
        assert!(cache.is_stale());
        assert!(cache.read_last_error().is_some());

        cache.write_payload(b"fresh").unwrap();
        assert!(!cache.is_stale());
        assert!(cache.read_last_error().is_none());
    }

    #[test]
    fn last_error_round_trip() {
        let (_td, cache) = fixture();
        cache.write_last_error(503, "service unavailable");
        let (code, msg) = cache.read_last_error().unwrap();
        assert_eq!(code, 503);
        assert_eq!(msg, "Service unavailable");
    }

    #[test]
    fn last_error_drops_upstream_text_and_redacts_legacy_markers() {
        let (_td, cache) = fixture();
        cache.write_last_error(429, "synthetic private upstream data");
        assert_eq!(fs::read_to_string(cache.last_error_path()).unwrap(), "429");
        fs::write(cache.last_error_path(), b"429\nlegacy upstream data\xff").unwrap();
        assert_eq!(cache.read_last_error(), Some((429, "Rate limited".into())));
    }

    #[test]
    fn rate_limit_persists_on_cold_cache_and_bounds_retry_after() {
        let (_td, cache) = fixture();
        assert_eq!(cache.record_rate_limit(None).unwrap(), DEFAULT_RETRY_AFTER);
        assert_eq!(
            cache.record_rate_limit(Some(Duration::ZERO)).unwrap(),
            MIN_RETRY_AFTER
        );
        assert_eq!(
            cache
                .record_rate_limit(Some(Duration::from_secs(24 * 3600)))
                .unwrap(),
            MAX_RETRY_AFTER
        );

        let reopened = Cache::at(cache.dir().to_path_buf());
        assert!(reopened.maybe_payload().unwrap().is_none());
        assert!(reopened.rate_limit_remaining().unwrap() > MIN_RETRY_AFTER);
        fs::write(cache.retry_after_path(), "1").unwrap();
        assert!(reopened.rate_limit_remaining().is_none());
        reopened.record_rate_limit(None).unwrap();
        reopened.write_payload(b"fresh").unwrap();
        assert!(reopened.rate_limit_remaining().is_none());
    }

    #[test]
    fn lock_serializes_concurrent_acquirers() {
        // First lock succeeds; while held, a second non-blocking attempt
        // should time out quickly.
        let (_td, cache) = fixture();
        let lock_path = cache.lock_path();
        let _guard = acquire_lock(&lock_path, Duration::from_millis(500)).unwrap();

        let res = acquire_lock(&lock_path, Duration::from_millis(100));
        assert!(matches!(res, Err(AppError::Other(_))));
    }

    #[test]
    fn atomic_write_creates_parent_dirs() {
        let td = TempDir::new().unwrap();
        let nested = td.path().join("a/b/c/file.txt");
        atomic_write(&nested, b"abc").unwrap();
        assert_eq!(fs::read(&nested).unwrap(), b"abc");
    }
}
