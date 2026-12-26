//! Access Claude Code's generic-password item in the macOS login Keychain.
//!
//! The item holds the same OAuth JSON as `~/.claude/.credentials.json`.
//! Use Security.framework's file-based Keychain API so the payload stays in
//! process memory and the existing item's access controls are preserved.

use std::ffi::{c_char, c_void};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::ptr::{null, null_mut};

use super::creds::KeychainAccess;
use crate::error::{AppError, Result};

const SERVICE: &[u8] = b"Claude Code-credentials";
const ITEM_NOT_FOUND: i32 = -25300;
const CREATION_DATE: u32 = u32::from_be_bytes(*b"cdat");
const MODIFICATION_DATE: u32 = u32::from_be_bytes(*b"mdat");

#[repr(C)]
struct KeychainAttribute {
    tag: u32,
    length: u32,
    data: *mut c_void,
}

impl KeychainAttribute {
    fn new(tag: u32) -> Self {
        Self {
            tag,
            length: 0,
            data: null_mut(),
        }
    }

    /// The attribute list must still own the buffer.
    unsafe fn date_bytes(&self) -> Result<&[u8]> {
        if !matches!(self.length, 15 | 16) || self.data.is_null() {
            return Err(invalid_revision());
        }
        // SAFETY: The caller ensures the buffer is still live. The framework
        // reported its size, and we read only the documented date format.
        Ok(unsafe { std::slice::from_raw_parts(self.data.cast(), self.length as usize) })
    }
}

#[repr(C)]
struct KeychainAttributeList {
    count: u32,
    attributes: *mut KeychainAttribute,
}

#[link(name = "Security", kind = "framework")]
unsafe extern "C" {
    fn SecKeychainGetUserInteractionAllowed(allowed: *mut u8) -> i32;
    fn SecKeychainSetUserInteractionAllowed(allowed: u8) -> i32;

    fn SecKeychainFindGenericPassword(
        keychain_or_array: *const c_void,
        service_len: u32,
        service: *const c_char,
        account_len: u32,
        account: *const c_char,
        password_len: *mut u32,
        password: *mut *mut c_void,
        item: *mut *mut c_void,
    ) -> i32;

    fn SecKeychainItemModifyAttributesAndData(
        item: *mut c_void,
        attributes: *const c_void,
        password_len: u32,
        password: *const c_void,
    ) -> i32;

    fn SecKeychainItemCopyContent(
        item: *mut c_void,
        item_class: *mut u32,
        attributes: *mut KeychainAttributeList,
        length: *mut u32,
        data: *mut *mut c_void,
    ) -> i32;

    fn SecKeychainItemFreeContent(
        attributes: *mut KeychainAttributeList,
        password: *mut c_void,
    ) -> i32;
}

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    fn CFRelease(object: *const c_void);
}

// Security.framework's legacy Keychain UI switch is shared. Serialize the
// entire operation, including metadata and writes, and restore it on unwind.
// Never proceed with a background lookup if we couldn't disable the UI.
fn with_interaction<T>(access: KeychainAccess, operation: impl FnOnce() -> Result<T>) -> Result<T> {
    static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _guard = LOCK
        .lock()
        .map_err(|_| AppError::Other("Keychain lock failed".into()))?;
    struct Restore(u8);
    impl Drop for Restore {
        fn drop(&mut self) {
            // SAFETY: Restore the Boolean previously returned by the framework.
            unsafe { SecKeychainSetUserInteractionAllowed(self.0) };
        }
    }
    let mut previous = 0;
    // SAFETY: previous is a live macOS Boolean output for this call.
    let status = unsafe { SecKeychainGetUserInteractionAllowed(&mut previous) };
    if status != 0 {
        return Err(keychain_error("inspect interaction policy for", status));
    }
    let allowed = u8::from(access == KeychainAccess::Authorize);
    // SAFETY: Boolean is an unsigned byte in the macOS Security headers.
    let status = unsafe { SecKeychainSetUserInteractionAllowed(allowed) };
    if status != 0 {
        return Err(keychain_error("set interaction policy for", status));
    }
    let _restore = Restore(previous);
    operation()
}

struct KeychainItem {
    item: *mut c_void,
    password: *mut c_void,
    password_len: u32,
}

impl Drop for KeychainItem {
    fn drop(&mut self) {
        // SAFETY: These non-null outputs belong to us. Security.framework
        // allocates the password buffer and returns a retained item reference.
        unsafe {
            if !self.password.is_null() {
                SecKeychainItemFreeContent(null_mut(), self.password);
            }
            if !self.item.is_null() {
                CFRelease(self.item);
            }
        }
    }
}

impl KeychainItem {
    fn find(account: &str, with_password: bool) -> Result<Option<Self>> {
        if account.trim().is_empty() {
            return Err(AppError::Credentials(
                "A macOS Keychain account is required".into(),
            ));
        }
        let account_len = u32::try_from(account.len())
            .map_err(|_| AppError::Credentials("Invalid macOS Keychain account length".into()))?;
        let mut item = null_mut();
        let mut password = null_mut();
        let mut password_len = 0;
        let (length_out, password_out): (*mut u32, *mut *mut c_void) = if with_password {
            (&mut password_len, &mut password)
        } else {
            (null_mut(), null_mut())
        };

        // SAFETY: The strings and outputs are live for the call. Passing a
        // null Keychain searches the configured list, as the security CLI did.
        let status = unsafe {
            SecKeychainFindGenericPassword(
                null(),
                SERVICE.len() as u32,
                SERVICE.as_ptr().cast(),
                account_len,
                account.as_ptr().cast(),
                length_out,
                password_out,
                &mut item,
            )
        };

        if status == ITEM_NOT_FOUND {
            return Ok(None);
        }
        if status != 0 {
            return Err(keychain_error("read", status));
        }

        let found = Self {
            item,
            password,
            password_len,
        };
        if found.item.is_null() {
            return Err(AppError::Credentials("Missing macOS Keychain item".into()));
        }
        Ok(Some(found))
    }

    fn raw(&self) -> Result<&str> {
        if self.password.is_null() || self.password_len == 0 {
            return Err(AppError::Credentials(
                "Empty macOS Keychain credentials".into(),
            ));
        }
        // SAFETY: Security.framework reported the size of the non-null
        // buffer. The returned borrow cannot outlive the owning item.
        let bytes = unsafe {
            std::slice::from_raw_parts(self.password.cast::<u8>(), self.password_len as usize)
        };
        std::str::from_utf8(bytes)
            .map_err(|_| AppError::Credentials("macOS Keychain credentials must be UTF-8".into()))
    }

    fn write(&self, json: &str) -> Result<()> {
        let len = u32::try_from(json.len()).map_err(|_| {
            AppError::Credentials("macOS Keychain credentials are too large".into())
        })?;
        // SAFETY: The item reference and JSON bytes remain valid throughout
        // the call. A null attributes argument leaves the metadata untouched.
        let status = unsafe {
            SecKeychainItemModifyAttributesAndData(self.item, null(), len, json.as_ptr().cast())
        };
        if status == 0 {
            Ok(())
        } else {
            Err(keychain_error("update", status))
        }
    }
}

fn keychain_error(operation: &str, status: i32) -> AppError {
    // Interaction not allowed/required, authentication failed, or canceled.
    if matches!(status, -25308 | -25315 | -25293 | -128) {
        return AppError::KeychainRequired;
    }
    AppError::Credentials(format!(
        "Could not {operation} Claude credentials in the macOS Keychain (OSStatus {status})"
    ))
}

pub(super) fn account() -> Result<String> {
    std::env::var("USER")
        .ok()
        .filter(|account| !account.trim().is_empty())
        .ok_or_else(|| AppError::Credentials("A macOS Keychain account is required".into()))
}

/// Return a cache revision for the exact account used by credential reads.
/// File-based Keychain dates have second precision, so this is only a change hint.
pub(crate) fn revision() -> Result<String> {
    with_interaction(KeychainAccess::Silent, read_revision)
}

fn read_revision() -> Result<String> {
    // Capture this before lookup. Two changes in the second we inspect could
    // otherwise produce the same revision for two different sessions.
    let started = jiff::Timestamp::now().as_second();
    let account = account()?;
    let item = KeychainItem::find(&account, false)?
        .ok_or_else(|| keychain_error("inspect", ITEM_NOT_FOUND))?;
    let mut attributes = [
        KeychainAttribute::new(CREATION_DATE),
        KeychainAttribute::new(MODIFICATION_DATE),
    ];
    let mut list = KeychainAttributeList {
        count: attributes.len() as u32,
        attributes: attributes.as_mut_ptr(),
    };

    // SAFETY: The retained item and mutable attribute list remain live.
    // Both payload outputs are null, so the call requests only the dates.
    let status = unsafe {
        SecKeychainItemCopyContent(item.item, null_mut(), &mut list, null_mut(), null_mut())
    };
    if status != 0 {
        return Err(keychain_error("inspect", status));
    }

    // SAFETY: The list owns both attribute buffers following a successful
    // copy. Compute the token before freeing the buffers and keep no borrows.
    let result = unsafe {
        attributes[0].date_bytes().and_then(|creation| {
            revision_before(&account, creation, attributes[1].date_bytes()?, started)
        })
    };
    // SAFETY: Release the buffers allocated by the successful copy above.
    unsafe { SecKeychainItemFreeContent(&mut list, null_mut()) };
    result
}

fn invalid_revision() -> AppError {
    AppError::Credentials("Invalid macOS Keychain revision metadata".into())
}

fn revision_before(
    account: &str,
    creation: &[u8],
    modification: &[u8],
    started: i64,
) -> Result<String> {
    fn parse_date(bytes: &[u8]) -> Result<jiff::civil::DateTime> {
        let bytes = bytes.strip_suffix(b"\0").unwrap_or(bytes);
        let Some((b'Z', digits)) = bytes.split_last() else {
            return Err(invalid_revision());
        };
        if digits.len() != 14 || !digits.iter().all(u8::is_ascii_digit) {
            return Err(invalid_revision());
        }
        jiff::civil::DateTime::strptime("%Y%m%d%H%M%S", digits).map_err(|_| invalid_revision())
    }

    let creation = parse_date(creation)?;
    let modification = parse_date(modification)?;
    let latest = creation
        .max(modification)
        .to_zoned(jiff::tz::TimeZone::UTC)
        .map_err(|_| invalid_revision())?
        .timestamp();
    if latest.as_second() >= started {
        return Err(AppError::Credentials(
            "Keychain login changed recently. Retry on the next poll.".into(),
        ));
    }
    let mut hash = DefaultHasher::new();
    (SERVICE, account, creation, modification).hash(&mut hash);
    Ok(format!("keychain-{:016x}", hash.finish()))
}

pub(super) fn read_raw(account: &str, access: KeychainAccess) -> Result<Option<String>> {
    with_interaction(access, || KeychainItem::find(account, true))?
        .map(|item| item.raw().map(str::to_owned))
        .transpose()
}

/// Modify the same item from which the existing JSON was read.
pub(super) fn update_raw(account: &str, update: impl FnOnce(&str) -> Result<String>) -> Result<()> {
    with_interaction(KeychainAccess::Silent, || {
        let item = KeychainItem::find(account, true)?
            .ok_or_else(|| keychain_error("update", ITEM_NOT_FOUND))?;
        item.write(&update(item.raw()?)?)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    // These tests only query the UI flag in the test process. No items or
    // Keychain databases are opened.
    fn interaction_allowed() -> bool {
        let mut allowed = 0;
        // SAFETY: allowed is a live Boolean output.
        assert_eq!(
            unsafe { SecKeychainGetUserInteractionAllowed(&mut allowed) },
            0
        );
        allowed != 0
    }

    #[test]
    fn background_reads_stay_silent_after_a_cancelled_authorization() {
        let original = interaction_allowed();
        for _ in 0..25 {
            let allowed = with_interaction(KeychainAccess::Silent, || Ok(interaction_allowed()));
            assert!(!allowed.unwrap());
        }
        let result: Result<()> = with_interaction(KeychainAccess::Authorize, || {
            assert!(interaction_allowed());
            Err(keychain_error("read", -128))
        });
        assert!(matches!(result, Err(AppError::KeychainRequired)));
        assert_eq!(interaction_allowed(), original);
        assert!(!with_interaction(KeychainAccess::Silent, || Ok(interaction_allowed())).unwrap());
        for status in [-25308, -25315, -25293, -128] {
            assert!(matches!(
                keychain_error("read", status),
                AppError::KeychainRequired
            ));
        }
        assert!(matches!(
            keychain_error("read", ITEM_NOT_FOUND),
            AppError::Credentials(_)
        ));
    }

    fn revision_token(account: &str, creation: &[u8], modification: &[u8]) -> Result<String> {
        revision_before(account, creation, modification, i64::MAX)
    }

    #[test]
    fn keychain_requires_a_completed_second_before_reuse() {
        let timestamp = b"20261222090807Z";
        let start = "2026-12-22T09:08:07Z"
            .parse::<jiff::Timestamp>()
            .unwrap()
            .as_second();
        assert!(revision_before("test", timestamp, timestamp, start - 1).is_err());
        assert!(revision_before("test", timestamp, timestamp, start).is_err());
        assert!(revision_before("test", timestamp, timestamp, start + 1).is_ok());
    }

    #[test]
    fn revision_token_changes_with_account_or_either_timestamp() {
        let creation = b"20261222090807Z";
        let modification = b"20261222101112Z";
        let token = revision_token("first", creation, modification).unwrap();
        assert_eq!(token.len(), "keychain-".len() + 16);
        assert_eq!(
            token,
            revision_token("first", b"20261222090807Z\0", modification).unwrap()
        );
        assert_ne!(
            token,
            revision_token("second", creation, modification).unwrap()
        );
        assert_ne!(
            token,
            revision_token("first", b"20261222090808Z", modification).unwrap()
        );
        assert_ne!(
            token,
            revision_token("first", creation, b"20261222101113Z").unwrap()
        );
    }

    #[test]
    fn revision_token_rejects_missing_or_invalid_dates() {
        let date = b"20261222090807Z";
        for invalid in [
            b"".as_slice(),
            b"20261222090807",
            b"20261322090807Z",
            b"20261222xx0807Z",
        ] {
            assert!(revision_token("first", invalid, date).is_err());
            assert!(revision_token("first", date, invalid).is_err());
        }
    }
}
