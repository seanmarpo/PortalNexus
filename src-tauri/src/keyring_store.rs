//! Secure token storage using the OS keyring.
//!
//! On macOS this uses Keychain Services, on Windows the Credential Manager,
//! and on Linux the D-Bus Secret Service (e.g. GNOME Keyring, KWallet).
//!
//! If the keyring is unavailable (e.g. no secret-service daemon on Linux),
//! the app falls back to storing tokens in `credentials.json` as plaintext.
//!
//! ## Storage layout
//!
//! Each token field is stored in its own keyring entry to stay well within
//! platform size limits (Windows Credential Manager caps password values at
//! 2560 UTF-16 characters).
//!
//! | Entry key                  | Value               |
//! |----------------------------|----------------------|
//! | `{sub}.access_token`       | raw access_token     |
//! | `{sub}.id_token`           | raw id_token         |
//! | `{sub}.refresh_token`      | raw refresh_token    |
//! | `{sub}.expiry`             | expiry as decimal    |
//!
//! On load, if the split entries are not found the code falls back to the
//! legacy single-entry format (`{sub}` → JSON blob) and migrates it.

use crate::auth::AuthTokens;
use log::{info, warn};
use std::sync::atomic::{AtomicBool, Ordering};

/// Service name used as the keyring "service" identifier.
const SERVICE_NAME: &str = "com.portalnexus.launcher";

/// Whether the keyring has been successfully initialized.
static KEYRING_AVAILABLE: AtomicBool = AtomicBool::new(false);

/// Initialize the platform-specific keyring credential store.
///
/// Must be called once at app startup, before any load/save operations.
/// If initialization fails, all subsequent operations will indicate that
/// the keyring is unavailable, and the caller should fall back to file storage.
pub fn init() {
    match init_platform_store() {
        Ok(()) => {
            KEYRING_AVAILABLE.store(true, Ordering::SeqCst);
            info!("Keyring credential store initialized successfully");
        }
        Err(e) => {
            warn!("Keyring not available, tokens will be stored in credentials.json: {e}");
            KEYRING_AVAILABLE.store(false, Ordering::SeqCst);
        }
    }
}

/// Returns `true` if the keyring was successfully initialized.
pub fn is_available() -> bool {
    KEYRING_AVAILABLE.load(Ordering::SeqCst)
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
        .map_err(|e| format!("Failed to init D-Bus Secret Service store: {e}"))?;
    keyring_core::set_default_store(store);
    Ok(())
}

#[cfg(target_os = "windows")]
fn init_platform_store() -> Result<(), String> {
    let store = windows_native_keyring_store::Store::new()
        .map_err(|e| format!("Failed to init Windows Credential store: {e}"))?;
    keyring_core::set_default_store(store);
    Ok(())
}

#[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
fn init_platform_store() -> Result<(), String> {
    Err("No supported keyring store for this platform".into())
}

// ---------------------------------------------------------------------------
// Internal helpers
// ---------------------------------------------------------------------------

/// Key suffixes for split-entry storage.
const SUFFIXES: [&str; 4] = [".access_token", ".id_token", ".refresh_token", ".expiry"];

/// Create a keyring entry for the given `sub` and suffix.
fn entry_for(sub: &str, suffix: &str) -> Result<keyring_core::Entry, String> {
    let key = format!("{sub}{suffix}");
    keyring_core::Entry::new(SERVICE_NAME, &key)
        .map_err(|e| format!("Failed to create keyring entry for '{key}': {e}"))
}

/// Set a single keyring entry's password.
fn set_entry(sub: &str, suffix: &str, value: &str) -> Result<(), String> {
    let entry = entry_for(sub, suffix)?;
    entry
        .set_password(value)
        .map_err(|e| format!("Failed to save keyring entry '{sub}{suffix}': {e}"))
}

/// Get a single keyring entry's password.
fn get_entry(sub: &str, suffix: &str) -> Result<String, String> {
    let entry = entry_for(sub, suffix)?;
    entry
        .get_password()
        .map_err(|e| format!("Failed to load keyring entry '{sub}{suffix}': {e}"))
}

/// Delete a single keyring entry, ignoring "not found" errors.
fn delete_entry(sub: &str, suffix: &str) -> Result<(), String> {
    let entry = entry_for(sub, suffix)?;
    match entry.delete_credential() {
        Ok(()) | Err(keyring_core::Error::NoEntry) => Ok(()),
        Err(e) => Err(format!(
            "Failed to delete keyring entry '{sub}{suffix}': {e}"
        )),
    }
}

// ---------------------------------------------------------------------------
// Token CRUD operations
// ---------------------------------------------------------------------------

/// Save tokens for a user (identified by `sub`) to the keyring.
///
/// Each token field is stored in its own entry to avoid hitting the
/// Windows Credential Manager size limit.
pub fn save_tokens(sub: &str, tokens: &AuthTokens) -> Result<(), String> {
    if !is_available() {
        return Err("Keyring not available".into());
    }

    set_entry(sub, ".access_token", &tokens.access_token)?;
    set_entry(sub, ".id_token", &tokens.id_token)?;
    set_entry(sub, ".refresh_token", &tokens.refresh_token)?;
    set_entry(sub, ".expiry", &tokens.expiry.to_string())?;

    // Clean up any legacy single-entry blob that may still exist
    let _ = delete_entry(sub, "");

    Ok(())
}

/// Load tokens for a user (identified by `sub`) from the keyring.
///
/// Tries the split-entry format first.  If that fails, falls back to the
/// legacy single-entry JSON blob and migrates it to the new format.
pub fn load_tokens(sub: &str) -> Result<AuthTokens, String> {
    if !is_available() {
        return Err("Keyring not available".into());
    }

    // ── Try split-entry format (current) ─────────────────────────────
    if let Ok(tokens) = load_tokens_split(sub) {
        return Ok(tokens);
    }

    // ── Fall back to legacy single-entry format ──────────────────────
    let tokens = load_tokens_legacy(sub)?;

    // Migrate to split entries so subsequent loads use the new format
    info!("Migrating keyring tokens for '{sub}' from legacy to split-entry format");
    if let Err(e) = save_tokens(sub, &tokens) {
        warn!("Failed to migrate keyring tokens for '{sub}': {e}");
        // Migration failure is non-fatal — we still have the tokens
    }

    Ok(tokens)
}

/// Load tokens from the split-entry format.
fn load_tokens_split(sub: &str) -> Result<AuthTokens, String> {
    let access_token = get_entry(sub, ".access_token")?;
    let id_token = get_entry(sub, ".id_token")?;
    let refresh_token = get_entry(sub, ".refresh_token")?;
    let expiry_str = get_entry(sub, ".expiry")?;
    let expiry: u64 = expiry_str
        .parse()
        .map_err(|e| format!("Failed to parse expiry '{expiry_str}': {e}"))?;

    Ok(AuthTokens {
        access_token,
        id_token,
        refresh_token,
        sub: sub.to_string(),
        expiry,
    })
}

/// Load tokens from the legacy single-entry JSON blob format.
fn load_tokens_legacy(sub: &str) -> Result<AuthTokens, String> {
    let entry = keyring_core::Entry::new(SERVICE_NAME, sub)
        .map_err(|e| format!("Failed to create keyring entry: {e}"))?;
    let json = entry
        .get_password()
        .map_err(|e| format!("Failed to load tokens from keyring: {e}"))?;
    let tokens: AuthTokens = serde_json::from_str(&json)
        .map_err(|e| format!("Failed to deserialize tokens from keyring: {e}"))?;
    Ok(tokens)
}

/// Delete tokens for a user (identified by `sub`) from the keyring.
///
/// Removes both split-entry and legacy single-entry formats.
pub fn delete_tokens(sub: &str) -> Result<(), String> {
    if !is_available() {
        return Err("Keyring not available".into());
    }

    // Delete all split entries
    for suffix in &SUFFIXES {
        delete_entry(sub, suffix)?;
    }

    // Also delete any legacy single-entry blob
    delete_entry(sub, "")?;

    Ok(())
}
