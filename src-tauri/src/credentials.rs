use crate::auth::{Session, StoredSession};
use crate::keyring_store;
use log::{error, info, warn};
use std::fs;
use std::path::PathBuf;

/// Full path to the credentials file.
fn credentials_path() -> Result<PathBuf, String> {
    Ok(crate::paths::data_dir()?.join("credentials.json"))
}

/// Load all saved sessions from disk + keyring.
///
/// **New format:** `credentials.json` contains `Vec<StoredSession>` (no tokens);
/// tokens are loaded from the OS keyring keyed by `sub`.
///
/// **Legacy format:** `credentials.json` contains `Vec<Session>` with tokens
/// embedded.  On first load the tokens are migrated to the keyring and the
/// file is rewritten in the new format.
///
/// **Fallback:** If the keyring is unavailable, the legacy format is used
/// transparently (tokens remain in the JSON file).
pub fn load_sessions() -> Result<Vec<Session>, String> {
    let path = credentials_path()?;
    if !path.exists() {
        return Ok(Vec::new());
    }
    let data =
        fs::read_to_string(&path).map_err(|e| format!("Failed to read credentials file: {e}"))?;

    // ── Try new format first (StoredSession — no tokens in JSON) ─────
    if let Ok(stored_sessions) = serde_json::from_str::<Vec<StoredSession>>(&data) {
        // New format has a top-level `sub` field that Session does not,
        // so if deserialization succeeds we know it's the new format.
        let mut sessions = Vec::new();
        for ss in stored_sessions {
            match keyring_store::load_tokens(&ss.sub) {
                Ok(tokens) => {
                    sessions.push(Session {
                        user: ss.user,
                        accounts: ss.accounts,
                        tokens,
                        session_id: ss.session_id,
                    });
                }
                Err(e) => {
                    warn!(
                        "Failed to load tokens for '{}' from keyring: {e} — skipping session",
                        ss.user.display_name
                    );
                }
            }
        }
        info!("Loaded {} session(s) from disk + keyring", sessions.len());
        return Ok(sessions);
    }

    // ── Try legacy format (full Session with embedded tokens) ────────
    if let Ok(legacy_sessions) = serde_json::from_str::<Vec<Session>>(&data) {
        info!(
            "Found {} session(s) in legacy format",
            legacy_sessions.len()
        );

        if keyring_store::is_available() {
            info!("Migrating tokens from credentials.json to keyring…");
            let mut all_migrated = true;
            for session in &legacy_sessions {
                if let Err(e) = keyring_store::save_tokens(&session.tokens.sub, &session.tokens) {
                    error!(
                        "Failed to migrate tokens for '{}' to keyring: {e}",
                        session.user.display_name
                    );
                    all_migrated = false;
                }
            }

            if all_migrated {
                // Rewrite the file without tokens
                let stored: Vec<StoredSession> = legacy_sessions
                    .iter()
                    .map(StoredSession::from_session)
                    .collect();
                match serde_json::to_string_pretty(&stored) {
                    Ok(new_data) => {
                        if let Err(e) = crate::paths::write_private_file(&path, new_data.as_bytes())
                        {
                            error!("Failed to rewrite credentials file after migration: {e}");
                        } else {
                            info!("Migration complete — tokens moved to keyring, credentials.json updated");
                        }
                    }
                    Err(e) => {
                        error!("Failed to serialize migrated sessions: {e}");
                    }
                }
            } else {
                warn!("Some tokens failed to migrate — keeping legacy format");
            }
        } else {
            info!("Keyring not available — using legacy format (tokens in credentials.json)");
        }

        return Ok(legacy_sessions);
    }

    error!("Failed to parse credentials file in any known format");
    Ok(Vec::new())
}

/// Save sessions to disk (+ keyring when available).
///
/// When the keyring is available, tokens are stored there and
/// `credentials.json` only contains non-sensitive session metadata.
/// Otherwise, the full session (with tokens) is written to disk.
///
/// `changed_subs` lists the user IDs whose tokens need to be written
/// to the keyring.  Pass an empty slice when only the metadata file
/// needs updating (e.g. after logout).
pub fn save_sessions(sessions: &[Session], changed_subs: &[String]) -> Result<(), String> {
    let path = credentials_path()?;

    if keyring_store::is_available() {
        // Only save tokens to keyring for sessions whose tokens changed
        for session in sessions {
            if changed_subs.contains(&session.tokens.sub) {
                if let Err(e) = keyring_store::save_tokens(&session.tokens.sub, &session.tokens) {
                    error!(
                        "Failed to save tokens for '{}' to keyring: {e} — falling back to legacy format",
                        session.user.display_name
                    );
                    return save_sessions_legacy(sessions, &path);
                }
            }
        }

        // Always rewrite the JSON metadata file (it's small and fast)
        let stored: Vec<StoredSession> = sessions.iter().map(StoredSession::from_session).collect();
        let data = serde_json::to_string_pretty(&stored)
            .map_err(|e| format!("Failed to serialize sessions: {e}"))?;
        crate::paths::write_private_file(&path, data.as_bytes())
            .map_err(|e| format!("Failed to write credentials file: {e}"))?;
        info!(
            "Saved {} session(s) to disk + keyring ({} token(s) updated)",
            sessions.len(),
            changed_subs.len()
        );
    } else {
        save_sessions_legacy(sessions, &path)?;
    }

    Ok(())
}

/// Fallback: save full sessions (with tokens) to JSON when keyring is unavailable.
fn save_sessions_legacy(sessions: &[Session], path: &PathBuf) -> Result<(), String> {
    let data = serde_json::to_string_pretty(sessions)
        .map_err(|e| format!("Failed to serialize sessions: {e}"))?;
    crate::paths::write_private_file(path, data.as_bytes())
        .map_err(|e| format!("Failed to write credentials file: {e}"))?;
    info!(
        "Saved {} session(s) to disk (legacy format, keyring unavailable)",
        sessions.len()
    );
    Ok(())
}
