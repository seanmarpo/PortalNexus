//! Secure token storage using the OS keyring.
//!
//! On macOS this uses Keychain Services, on Windows the Credential Manager,
//! and on Linux the D-Bus Secret Service (e.g. GNOME Keyring, KWallet).
//!
//! If the keyring is unavailable (e.g. no secret-service daemon on Linux),
//! the app falls back to storing tokens in `credentials.json` as plaintext.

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
// Token CRUD operations
// ---------------------------------------------------------------------------

/// Save tokens for a user (identified by `sub`) to the keyring.
pub fn save_tokens(sub: &str, tokens: &AuthTokens) -> Result<(), String> {
    if !is_available() {
        return Err("Keyring not available".into());
    }
    let entry = keyring_core::Entry::new(SERVICE_NAME, sub)
        .map_err(|e| format!("Failed to create keyring entry: {e}"))?;
    let json =
        serde_json::to_string(tokens).map_err(|e| format!("Failed to serialize tokens: {e}"))?;
    entry
        .set_password(&json)
        .map_err(|e| format!("Failed to save tokens to keyring: {e}"))?;
    Ok(())
}

/// Load tokens for a user (identified by `sub`) from the keyring.
pub fn load_tokens(sub: &str) -> Result<AuthTokens, String> {
    if !is_available() {
        return Err("Keyring not available".into());
    }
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
pub fn delete_tokens(sub: &str) -> Result<(), String> {
    if !is_available() {
        return Err("Keyring not available".into());
    }
    let entry = keyring_core::Entry::new(SERVICE_NAME, sub)
        .map_err(|e| format!("Failed to create keyring entry: {e}"))?;
    match entry.delete_credential() {
        Ok(()) => Ok(()),
        Err(keyring_core::Error::NoEntry) => Ok(()), // already gone
        Err(e) => Err(format!("Failed to delete tokens from keyring: {e}")),
    }
}
