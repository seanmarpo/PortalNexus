//! Secure token storage using the OS keyring.
//!
//! On macOS this uses Keychain Services, on Windows the Credential Manager,
//! and on Linux the D-Bus Secret Service (e.g. GNOME Keyring, KWallet).
//!
//! If the keyring is unavailable (e.g. no secret-service daemon on Linux),
//! callers fall back to storing tokens in `credentials.json`; see
//! `credentials.rs`, which also surfaces that fallback to the user.
//!
//! ## Storage formats
//!
//! **Single** (primary on macOS + Linux): one entry `{sub}` holding the whole
//! token set as JSON.  Neither Keychain nor Secret Service imposes a practical
//! size limit, and a single entry minimises macOS Keychain prompts.
//!
//! **Chunked** (primary on Windows): Credential Manager caps each entry at
//! 2560 *bytes* (`CRED_MAX_CREDENTIAL_BLOB_SIZE`), and passwords are stored as
//! UTF-16, so a single entry holds at most 1280 characters, which is less than
//! one JWT.  The JSON blob is therefore split into raw-byte chunks:
//!
//! | Entry key             | Value                                   |
//! |-----------------------|-----------------------------------------|
//! | `{sub}.manifest`      | `"{generation}:{chunk_count}"`          |
//! | `{sub}.c{gen}.{i}`    | bytes `i*CHUNK..` of the JSON blob      |
//!
//! Writes alternate between generation 0 and 1: the new generation's chunks
//! are written first and the manifest is switched last, so a crash or failed
//! write mid-save always leaves the previous token set readable.
//!
//! **Split** (legacy Windows format): one entry per token field
//! (`{sub}.access_token`, …).  Only read for migration: individual JWTs can
//! exceed the per-entry limit, which made saves fail.
//!
//! On load every format is tried (primary first); tokens found in a
//! non-primary format are migrated to the primary one.

use crate::auth::AuthTokens;
use log::{error, info, warn};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;

/// Service name used as the keyring "service" identifier.
const SERVICE_NAME: &str = "com.portalnexus.launcher";

/// Whether the keyring has been successfully initialized.
static KEYRING_AVAILABLE: AtomicBool = AtomicBool::new(false);

/// Why the keyring is unavailable (set when initialisation fails).
static UNAVAILABLE_REASON: Mutex<Option<String>> = Mutex::new(None);

/// Initialize the platform-specific keyring credential store.
///
/// Called at app startup, and again by [`ensure_available`] when the store
/// could not be initialised earlier (e.g. the Secret Service daemon started
/// after PortalNexus did).
pub fn init() {
    match init_platform_store() {
        Ok(()) => {
            KEYRING_AVAILABLE.store(true, Ordering::SeqCst);
            *lock_reason() = None;
            info!("Keyring credential store initialized successfully");
        }
        Err(e) => {
            warn!("Keyring not available: {e}");
            KEYRING_AVAILABLE.store(false, Ordering::SeqCst);
            *lock_reason() = Some(e);
        }
    }
}

/// Returns `true` if the keyring was successfully initialized.
pub fn is_available() -> bool {
    KEYRING_AVAILABLE.load(Ordering::SeqCst)
}

/// Return `true` if the keyring is usable, re-trying initialisation first if
/// it previously failed.
pub fn ensure_available() -> bool {
    if !is_available() {
        info!("Retrying keyring initialisation…");
        init();
    }
    is_available()
}

/// Why the keyring is unavailable, if it is.
pub fn unavailable_reason() -> Option<String> {
    if is_available() {
        return None;
    }
    Some(
        lock_reason()
            .clone()
            .unwrap_or_else(|| "Keyring not available".into()),
    )
}

fn lock_reason() -> std::sync::MutexGuard<'static, Option<String>> {
    UNAVAILABLE_REASON.lock().unwrap_or_else(|e| e.into_inner())
}

/// A platform-specific hint telling the user how to get a working keyring.
pub fn platform_hint() -> &'static str {
    if cfg!(target_os = "linux") {
        "Make sure a Secret Service provider such as GNOME Keyring or KWallet is installed, running and unlocked, then click Retry."
    } else if cfg!(target_os = "macos") {
        "If macOS asked for keychain access, choose \u{201c}Always Allow\u{201d}. Make sure your login keychain is unlocked, then click Retry."
    } else if cfg!(target_os = "windows") {
        "Make sure Windows Credential Manager is available for your user account, then click Retry."
    } else {
        "This platform has no supported keyring."
    }
}

// ---------------------------------------------------------------------------
// Platform-specific store initialization
// ---------------------------------------------------------------------------

#[cfg(target_os = "macos")]
fn init_platform_store() -> Result<(), String> {
    let store = apple_native_keyring_store::keychain::Store::new()
        .map_err(|e| format!("Failed to init macOS Keychain store: {e}"))?;
    keyring_core::set_default_store(store);
    Ok(())
}

#[cfg(target_os = "linux")]
fn init_platform_store() -> Result<(), String> {
    let store = dbus_secret_service_keyring_store::Store::new()
        .map_err(|e| format!("Failed to connect to the D-Bus Secret Service: {e}"))?;
    keyring_core::set_default_store(store);
    Ok(())
}

#[cfg(target_os = "windows")]
fn init_platform_store() -> Result<(), String> {
    let store = windows_native_keyring_store::Store::new()
        .map_err(|e| format!("Failed to init Windows Credential Manager store: {e}"))?;
    keyring_core::set_default_store(store);
    Ok(())
}

#[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
fn init_platform_store() -> Result<(), String> {
    Err("No supported keyring store for this platform".into())
}

// ---------------------------------------------------------------------------
// Errors
// ---------------------------------------------------------------------------

/// Why tokens could not be loaded from the keyring.
///
/// The distinction matters: only [`LoadError::Missing`] means the tokens are
/// gone for good.  [`LoadError::Unavailable`] and [`LoadError::Access`] are
/// usually temporary (keychain locked, user clicked "Deny", Secret Service
/// daemon not running yet, D-Bus timeout) and must never cause data to be
/// deleted.
#[derive(Debug)]
pub enum LoadError {
    /// The keyring store was not initialised at startup.
    Unavailable,
    /// No usable tokens exist: the entry is absent or its contents are corrupt.
    Missing(String),
    /// The keyring exists but could not be read right now.
    Access(String),
}

impl std::fmt::Display for LoadError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            LoadError::Unavailable => f.write_str("Keyring not available"),
            LoadError::Missing(m) | LoadError::Access(m) => f.write_str(m),
        }
    }
}

/// Classify a keyring-core error for a read operation.
fn classify_read_error(key: &str, e: keyring_core::Error) -> LoadError {
    match e {
        keyring_core::Error::NoEntry => LoadError::Missing(format!("No keyring entry '{key}'")),
        keyring_core::Error::BadEncoding(_) | keyring_core::Error::BadDataFormat(..) => {
            LoadError::Missing(format!("Keyring entry '{key}' is corrupt: {e}"))
        }
        other => LoadError::Access(format!("Failed to read keyring entry '{key}': {other}")),
    }
}

// ---------------------------------------------------------------------------
// Entry helpers
// ---------------------------------------------------------------------------

fn entry(key: &str) -> Result<keyring_core::Entry, keyring_core::Error> {
    keyring_core::Entry::new(SERVICE_NAME, key)
}

fn set_password(key: &str, value: &str) -> Result<(), String> {
    entry(key)
        .and_then(|e| e.set_password(value))
        .map_err(|e| format!("Failed to save keyring entry '{key}': {e}"))
}

fn set_secret(key: &str, value: &[u8]) -> Result<(), String> {
    entry(key)
        .and_then(|e| e.set_secret(value))
        .map_err(|e| format!("Failed to save keyring entry '{key}': {e}"))
}

fn get_password(key: &str) -> Result<String, LoadError> {
    entry(key)
        .and_then(|e| e.get_password())
        .map_err(|e| classify_read_error(key, e))
}

fn get_secret(key: &str) -> Result<Vec<u8>, LoadError> {
    entry(key)
        .and_then(|e| e.get_secret())
        .map_err(|e| classify_read_error(key, e))
}

/// Delete an entry.  Returns `Ok(true)` if it existed, `Ok(false)` if not.
fn delete(key: &str) -> Result<bool, String> {
    match entry(key).and_then(|e| e.delete_credential()) {
        Ok(()) => Ok(true),
        Err(keyring_core::Error::NoEntry) => Ok(false),
        Err(e) => Err(format!("Failed to delete keyring entry '{key}': {e}")),
    }
}

// ---------------------------------------------------------------------------
// Public token API
// ---------------------------------------------------------------------------

/// The storage formats, see the module docs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Format {
    Single,
    Chunked,
    Split,
}

/// Format new tokens are written in on this platform.
const PRIMARY: Format = if cfg!(windows) {
    Format::Chunked
} else {
    Format::Single
};

/// Save tokens for a user (identified by `sub`) to the keyring.
pub fn save_tokens(sub: &str, tokens: &AuthTokens) -> Result<(), String> {
    if !is_available() {
        return Err(unavailable_reason().unwrap_or_else(|| "Keyring not available".into()));
    }
    save_in(PRIMARY, sub, tokens)?;
    remove_other_formats(PRIMARY, sub);
    Ok(())
}

/// Load tokens for a user (identified by `sub`) from the keyring.
///
/// Every format is tried, primary first.  Entries are only cleaned up when
/// all formats are definitively missing or corrupt.  If any read fails with
/// an access error (locked keychain, denied prompt, D-Bus timeout…) nothing
/// is deleted and [`LoadError::Access`] is returned so the caller can keep
/// the session.
pub fn load_tokens(sub: &str) -> Result<AuthTokens, LoadError> {
    if !is_available() {
        return Err(LoadError::Unavailable);
    }

    let order = [PRIMARY].into_iter().chain(
        [Format::Single, Format::Chunked, Format::Split]
            .into_iter()
            .filter(|f| *f != PRIMARY),
    );

    let mut missing = Vec::new();
    for format in order {
        match load_in(format, sub) {
            Ok(tokens) => {
                if format != PRIMARY {
                    info!("Migrating keyring tokens for '{sub}' from {format:?} to {PRIMARY:?} format");
                    if let Err(e) = save_tokens(sub, &tokens) {
                        warn!("Failed to migrate keyring tokens for '{sub}': {e}");
                    }
                }
                return Ok(tokens);
            }
            Err(e @ (LoadError::Access(_) | LoadError::Unavailable)) => return Err(e),
            Err(LoadError::Missing(m)) => missing.push(m),
        }
    }

    error!(
        "No usable keyring tokens for '{sub}' ({}) — cleaning up leftover entries",
        missing.join("; ")
    );
    remove_all_formats(sub);
    Err(LoadError::Missing(format!(
        "Keyring tokens for '{sub}' are missing or corrupt"
    )))
}

/// Delete tokens for a user (identified by `sub`) from the keyring, in every
/// format.
pub fn delete_tokens(sub: &str) -> Result<(), String> {
    if !is_available() {
        return Err(unavailable_reason().unwrap_or_else(|| "Keyring not available".into()));
    }
    for format in [Format::Single, Format::Chunked, Format::Split] {
        delete_in(format, sub)?;
    }
    Ok(())
}

/// Best-effort removal of every format except `keep`.
fn remove_other_formats(keep: Format, sub: &str) {
    for format in [Format::Single, Format::Chunked, Format::Split] {
        if format != keep {
            if let Err(e) = delete_in(format, sub) {
                warn!("Failed to remove {format:?}-format keyring entries for '{sub}': {e}");
            }
        }
    }
}

/// Best-effort removal of every format (used for corrupt leftovers).
fn remove_all_formats(sub: &str) {
    for format in [Format::Single, Format::Chunked, Format::Split] {
        let _ = delete_in(format, sub);
    }
}

fn save_in(format: Format, sub: &str, tokens: &AuthTokens) -> Result<(), String> {
    match format {
        Format::Single => single::save(sub, tokens),
        Format::Chunked => chunked::save(sub, tokens),
        Format::Split => unreachable!("the split format is read-only"),
    }
}

fn load_in(format: Format, sub: &str) -> Result<AuthTokens, LoadError> {
    match format {
        Format::Single => single::load(sub),
        Format::Chunked => chunked::load(sub),
        Format::Split => split::load(sub),
    }
}

fn delete_in(format: Format, sub: &str) -> Result<(), String> {
    match format {
        Format::Single => delete(sub).map(drop),
        Format::Chunked => chunked::delete_all(sub),
        Format::Split => split::delete(sub),
    }
}

/// Parse a JSON token blob, making sure it belongs to `sub`.
fn parse_blob(sub: &str, json: &[u8]) -> Result<AuthTokens, LoadError> {
    let tokens: AuthTokens = serde_json::from_slice(json).map_err(|e| {
        LoadError::Missing(format!("Failed to deserialize tokens from keyring: {e}"))
    })?;
    if tokens.sub != sub {
        return Err(LoadError::Missing(format!(
            "Keyring tokens stored for '{sub}' belong to a different user"
        )));
    }
    Ok(tokens)
}

// ---------------------------------------------------------------------------
// Single-entry format
// ---------------------------------------------------------------------------

mod single {
    use super::*;

    pub fn save(sub: &str, tokens: &AuthTokens) -> Result<(), String> {
        let json = serde_json::to_string(tokens)
            .map_err(|e| format!("Failed to serialize tokens: {e}"))?;
        set_password(sub, &json)
    }

    pub fn load(sub: &str) -> Result<AuthTokens, LoadError> {
        parse_blob(sub, get_password(sub)?.as_bytes())
    }
}

// ---------------------------------------------------------------------------
// Chunked format
// ---------------------------------------------------------------------------

mod chunked {
    use super::*;

    /// Chunk size in bytes.  Comfortably below Credential Manager's 2560-byte
    /// blob limit.
    pub const CHUNK_SIZE: usize = 2048;

    /// Sanity cap on the chunk count read from a manifest (≈128 KiB).
    const MAX_CHUNKS: usize = 64;

    fn manifest_key(sub: &str) -> String {
        format!("{sub}.manifest")
    }

    fn chunk_key(sub: &str, generation: u8, index: usize) -> String {
        format!("{sub}.c{generation}.{index}")
    }

    /// Read the manifest: `Ok(None)` if there is none.
    fn read_manifest(sub: &str) -> Result<Option<(u8, usize)>, LoadError> {
        let raw = match get_password(&manifest_key(sub)) {
            Ok(raw) => raw,
            Err(LoadError::Missing(_)) => return Ok(None),
            Err(e) => return Err(e),
        };
        let parsed = raw.split_once(':').and_then(|(g, n)| {
            let generation: u8 = g.parse().ok().filter(|g| *g <= 1)?;
            let count: usize = n.parse().ok().filter(|n| (1..=MAX_CHUNKS).contains(n))?;
            Some((generation, count))
        });
        parsed.map(Some).ok_or_else(|| {
            LoadError::Missing(format!("Corrupt keyring manifest for '{sub}': {raw:?}"))
        })
    }

    /// Delete chunks of `generation` from `start` upwards until one is absent.
    fn delete_chunks_from(sub: &str, generation: u8, start: usize) -> Result<(), String> {
        for index in start..MAX_CHUNKS {
            if !delete(&chunk_key(sub, generation, index))? {
                break;
            }
        }
        Ok(())
    }

    pub fn save(sub: &str, tokens: &AuthTokens) -> Result<(), String> {
        let json =
            serde_json::to_vec(tokens).map_err(|e| format!("Failed to serialize tokens: {e}"))?;
        let chunks: Vec<&[u8]> = json.chunks(CHUNK_SIZE).collect();
        if chunks.len() > MAX_CHUNKS {
            return Err(format!(
                "Token set too large for the keyring ({} bytes)",
                json.len()
            ));
        }

        // A manifest we cannot read means we cannot know which generation is
        // live; refuse rather than risk overwriting it.
        let old = read_manifest(sub).or_else(|e| match e {
            LoadError::Missing(_) => Ok(None), // corrupt manifest: nothing to protect
            other => Err(other.to_string()),
        })?;
        let generation = old.map_or(0, |(g, _)| g ^ 1);

        for (index, chunk) in chunks.iter().enumerate() {
            if let Err(e) = set_secret(&chunk_key(sub, generation, index), chunk) {
                let _ = delete_chunks_from(sub, generation, 0);
                return Err(e);
            }
        }

        // Commit: switch the manifest to the new generation.
        if let Err(e) = set_password(
            &manifest_key(sub),
            &format!("{generation}:{}", chunks.len()),
        ) {
            let _ = delete_chunks_from(sub, generation, 0);
            return Err(e);
        }

        // Clean up the previous generation and any stale chunks beyond the
        // new count (left by an earlier interrupted save).
        if let Err(e) = delete_chunks_from(sub, generation ^ 1, 0)
            .and_then(|()| delete_chunks_from(sub, generation, chunks.len()))
        {
            warn!("Failed to clean up old keyring chunks for '{sub}': {e}");
        }
        Ok(())
    }

    pub fn load(sub: &str) -> Result<AuthTokens, LoadError> {
        let (generation, count) = read_manifest(sub)?
            .ok_or_else(|| LoadError::Missing(format!("No keyring manifest for '{sub}'")))?;
        let mut blob = Vec::with_capacity(count * CHUNK_SIZE);
        for index in 0..count {
            blob.extend(get_secret(&chunk_key(sub, generation, index))?);
        }
        parse_blob(sub, &blob)
    }

    pub fn delete_all(sub: &str) -> Result<(), String> {
        // Manifest first, so a partial delete never leaves a manifest
        // pointing at missing chunks.
        delete(&manifest_key(sub))?;
        delete_chunks_from(sub, 0, 0)?;
        delete_chunks_from(sub, 1, 0)
    }
}

// ---------------------------------------------------------------------------
// Legacy split format (read + delete only)
// ---------------------------------------------------------------------------

mod split {
    use super::*;

    const SUFFIXES: [&str; 4] = [".access_token", ".id_token", ".refresh_token", ".expiry"];

    pub fn load(sub: &str) -> Result<AuthTokens, LoadError> {
        let get = |suffix: &str| get_password(&format!("{sub}{suffix}"));
        let access_token = get(".access_token")?;
        let id_token = get(".id_token")?;
        let refresh_token = get(".refresh_token")?;
        let expiry_str = get(".expiry")?;
        let expiry: u64 = expiry_str.parse().map_err(|e| {
            LoadError::Missing(format!("Failed to parse expiry '{expiry_str}': {e}"))
        })?;
        Ok(AuthTokens {
            access_token,
            id_token,
            refresh_token,
            sub: sub.to_string(),
            expiry,
        })
    }

    pub fn delete(sub: &str) -> Result<(), String> {
        for suffix in SUFFIXES {
            super::delete(&format!("{sub}{suffix}"))?;
        }
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Once;

    /// Install an in-memory store shared by every test.  Each test uses its
    /// own `sub`, so tests can run in parallel.
    fn setup() {
        static INIT: Once = Once::new();
        INIT.call_once(|| {
            keyring_core::set_default_store(keyring_core::sample::Store::new().unwrap());
            KEYRING_AVAILABLE.store(true, Ordering::SeqCst);
        });
    }

    fn tokens(sub: &str, len: usize) -> AuthTokens {
        AuthTokens {
            access_token: "a".repeat(len),
            id_token: "i".repeat(len),
            refresh_token: "r".repeat(len),
            sub: sub.into(),
            expiry: 42,
        }
    }

    fn exists(key: &str) -> bool {
        entry(key).unwrap().get_secret().is_ok()
    }

    #[test]
    fn chunked_round_trip_respects_size_limit() {
        setup();
        let sub = "chunk-roundtrip";
        let t = tokens(sub, 3000); // ~9 KB blob → several chunks
        chunked::save(sub, &t).unwrap();
        for i in 0.. {
            match get_secret(&format!("{sub}.c0.{i}")) {
                Ok(chunk) => assert!(chunk.len() <= chunked::CHUNK_SIZE),
                Err(_) => {
                    assert!(i > 1);
                    break;
                }
            }
        }
        let loaded = chunked::load(sub).unwrap();
        assert_eq!(loaded.access_token, t.access_token);
        assert_eq!(loaded.refresh_token, t.refresh_token);
    }

    #[test]
    fn chunked_save_alternates_generations_and_cleans_up() {
        setup();
        let sub = "chunk-generations";
        chunked::save(sub, &tokens(sub, 3000)).unwrap(); // gen 0, many chunks
        chunked::save(sub, &tokens(sub, 10)).unwrap(); // gen 1, one chunk
        assert_eq!(get_password(&format!("{sub}.manifest")).unwrap(), "1:1");
        assert!(!exists(&format!("{sub}.c0.0")), "old generation removed");
        assert_eq!(chunked::load(sub).unwrap().access_token, "a".repeat(10));
    }

    #[test]
    fn interrupted_chunked_save_keeps_previous_tokens() {
        setup();
        let sub = "chunk-interrupted";
        chunked::save(sub, &tokens(sub, 10)).unwrap(); // committed gen 0
                                                       // Simulate a crash after writing gen-1 chunks but before the manifest.
        set_secret(&format!("{sub}.c1.0"), b"garbage").unwrap();
        assert_eq!(chunked::load(sub).unwrap().access_token, "a".repeat(10));
        // The next save overwrites the stale generation cleanly.
        chunked::save(sub, &tokens(sub, 20)).unwrap();
        assert_eq!(chunked::load(sub).unwrap().access_token, "a".repeat(20));
    }

    #[test]
    fn legacy_formats_migrate_to_primary() {
        setup();
        let sub = "legacy-split";
        let t = tokens(sub, 50);
        for (suffix, value) in [
            (".access_token", t.access_token.clone()),
            (".id_token", t.id_token.clone()),
            (".refresh_token", t.refresh_token.clone()),
            (".expiry", t.expiry.to_string()),
        ] {
            set_password(&format!("{sub}{suffix}"), &value).unwrap();
        }
        assert_eq!(load_tokens(sub).unwrap().id_token, t.id_token);
        assert!(
            !exists(&format!("{sub}.access_token")),
            "legacy entries removed"
        );
        assert_eq!(load_in(PRIMARY, sub).unwrap().id_token, t.id_token);
    }

    #[test]
    fn missing_tokens_are_reported_as_missing() {
        setup();
        assert!(matches!(load_tokens("nobody"), Err(LoadError::Missing(_))));
    }

    #[test]
    fn delete_removes_every_format() {
        setup();
        let sub = "delete-all";
        single::save(sub, &tokens(sub, 10)).unwrap();
        chunked::save(sub, &tokens(sub, 10)).unwrap();
        delete_tokens(sub).unwrap();
        assert!(!exists(sub));
        assert!(!exists(&format!("{sub}.manifest")));
        assert!(!exists(&format!("{sub}.c0.0")));
    }

    #[test]
    fn tokens_for_another_user_are_rejected() {
        setup();
        single::save("user-a", &tokens("user-b", 10)).unwrap();
        assert!(matches!(single::load("user-a"), Err(LoadError::Missing(_))));
    }
}
