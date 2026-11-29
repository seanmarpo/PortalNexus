use crate::auth::{Session, StoredSession};
use crate::keyring_store::{self, LoadError};
use log::{error, info, warn};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex};

/// Full path to the credentials file.
pub fn credentials_path() -> Result<PathBuf, String> {
    Ok(crate::paths::data_dir()?.join("credentials.json"))
}

/// A stored record whose tokens could not be read from the keyring.
struct Preserved {
    record: StoredSession,
    reason: String,
}

/// Book-keeping that lets saves preserve data the in-memory session list
/// cannot represent, and lets the UI tell the user where tokens live.
#[derive(Default)]
struct CredState {
    /// Subs whose *current* tokens are known to be stored in the keyring.
    /// Sessions not in this set get their tokens written on the next save,
    /// so a session is never written as token-less metadata unless its
    /// tokens really are in the keyring.
    in_keyring: HashSet<String>,
    /// Subs whose tokens are stored inline in `credentials.json`, with the
    /// reason the keyring could not be used.  Every save retries the keyring
    /// for these.
    in_file: HashMap<String, String>,
    /// Records whose tokens could not be read at startup because the keyring
    /// was unavailable or temporarily inaccessible (locked, prompt denied,
    /// D-Bus timeout…).  They are not usable until [`retry_preserved`]
    /// succeeds, but they are written back on every save so a transient
    /// keyring problem never deletes an account.
    preserved: Vec<Preserved>,
}

impl CredState {
    /// Record that `session`'s tokens are in the keyring.
    fn mark_in_keyring(&mut self, session: &Session) {
        let sub = &session.tokens.sub;
        self.in_keyring.insert(sub.clone());
        if self.in_file.remove(sub).is_some() {
            info!(
                "Tokens for '{}' are now stored in the OS keyring (no longer in credentials.json)",
                session.user.display_name
            );
        }
    }

    /// Record that `session`'s tokens had to be written to the file.
    /// Logs only when the situation changes, not on every save.
    fn mark_in_file(&mut self, session: &Session, reason: String) {
        let sub = &session.tokens.sub;
        self.in_keyring.remove(sub);
        if self.in_file.get(sub) != Some(&reason) {
            warn!(
                "Tokens for '{}' are stored UNENCRYPTED in credentials.json because the OS keyring could not be used: {reason}. {}",
                session.user.display_name,
                keyring_store::platform_hint()
            );
            self.in_file.insert(sub.clone(), reason);
        }
    }
}

static STATE: LazyLock<Mutex<CredState>> = LazyLock::new(|| Mutex::new(CredState::default()));

fn lock_state() -> std::sync::MutexGuard<'static, CredState> {
    // The state is plain data; a poisoned lock still holds a usable value.
    STATE.lock().unwrap_or_else(|e| e.into_inner())
}

/// Load all saved sessions from disk + keyring.
///
/// `credentials.json` is a JSON array.  Each element is either:
///
/// * a **stored** record (`StoredSession`, no tokens) whose tokens live in
///   the OS keyring keyed by `sub`, or
/// * an **inline** record (`Session`, tokens embedded), used when the
///   keyring is unavailable or a keyring write failed.
///
/// The two may be mixed in one file.  Inline records are migrated to the
/// keyring when possible.  Stored records whose tokens cannot be read due to
/// a transient keyring problem are preserved (see [`CredState::preserved`]);
/// only records whose tokens are definitively missing or corrupt are dropped.
pub fn load_sessions() -> Result<Vec<Session>, String> {
    let path = credentials_path()?;
    if !path.exists() {
        return Ok(Vec::new());
    }
    let data =
        fs::read_to_string(&path).map_err(|e| format!("Failed to read credentials file: {e}"))?;

    let entries: Vec<serde_json::Value> = match serde_json::from_str(&data) {
        Ok(v) => v,
        Err(e) => {
            error!("Failed to parse credentials file ({e}) — backing up corrupt file and starting fresh");
            let backup_path = path.with_extension("json.corrupt");
            let _ = fs::rename(&path, &backup_path);
            let _ = crate::paths::write_private_file(&path, b"[]");
            return Ok(Vec::new());
        }
    };

    let mut sessions = Vec::new();
    let mut state = lock_state();
    let mut migrated_any = false;

    for value in entries {
        // Inline records carry a `tokens` object; stored records do not.
        if value.get("tokens").is_some() {
            match serde_json::from_value::<Session>(value) {
                Ok(session) => {
                    let result = if keyring_store::is_available() {
                        keyring_store::save_tokens(&session.tokens.sub, &session.tokens)
                    } else {
                        Err(keyring_store::unavailable_reason().unwrap_or_default())
                    };
                    match result {
                        Ok(()) => {
                            info!(
                                "Migrated tokens for '{}' from credentials.json to keyring",
                                session.user.display_name
                            );
                            state.in_keyring.insert(session.tokens.sub.clone());
                            migrated_any = true;
                        }
                        Err(reason) => state.mark_in_file(&session, reason),
                    }
                    sessions.push(session);
                }
                Err(e) => warn!("Skipping unreadable session record in credentials.json: {e}"),
            }
            continue;
        }

        let stored = match serde_json::from_value::<StoredSession>(value) {
            Ok(s) => s,
            Err(e) => {
                warn!("Skipping unreadable session record in credentials.json: {e}");
                continue;
            }
        };

        match keyring_store::load_tokens(&stored.sub) {
            Ok(tokens) => {
                state.in_keyring.insert(stored.sub.clone());
                sessions.push(Session {
                    user: stored.user,
                    accounts: stored.accounts,
                    tokens,
                    session_id: stored.session_id,
                });
            }
            Err(LoadError::Missing(e)) => {
                // Tokens are gone for good — the record is unusable.
                warn!(
                    "No tokens for '{}' in keyring ({e}) — dropping session, please sign in again",
                    stored.user.display_name
                );
            }
            Err(e @ (LoadError::Access(_) | LoadError::Unavailable)) => {
                warn!(
                    "Could not read tokens for '{}' from keyring ({e}) — keeping the account on disk and retrying later",
                    stored.user.display_name
                );
                state.preserved.push(Preserved {
                    record: stored,
                    reason: describe_load_error(&e),
                });
            }
        }
    }

    info!(
        "Loaded {} session(s) ({} preserved for retry, {} with tokens in credentials.json)",
        sessions.len(),
        state.preserved.len(),
        state.in_file.len()
    );

    if migrated_any {
        if let Err(e) = write_file(&path, &sessions, &state) {
            error!("Failed to rewrite credentials file after migration: {e}");
        }
    }

    Ok(sessions)
}

/// Save sessions to disk (+ keyring when available).
///
/// Tokens for every sub in `changed_subs`, and for any session whose tokens
/// are not yet known to be in the keyring, are written to the keyring.  A
/// session whose keyring write fails (or when the keyring is unavailable) is
/// written to `credentials.json` with its tokens inline instead, so tokens
/// are never lost.  Preserved records are always written back.
pub fn save_sessions(sessions: &[Session], changed_subs: &[String]) -> Result<(), String> {
    let path = credentials_path()?;
    let mut state = lock_state();

    let needs_keyring = sessions
        .iter()
        .any(|s| changed_subs.contains(&s.tokens.sub) || !state.in_keyring.contains(&s.tokens.sub));

    // Only (re)initialise the keyring when there is something to write, so a
    // missing keyring is not re-probed on every unrelated save.
    let available = !needs_keyring || keyring_store::ensure_available();

    for session in sessions {
        let sub = &session.tokens.sub;
        if !changed_subs.contains(sub) && state.in_keyring.contains(sub) {
            continue;
        }
        let result = if available {
            keyring_store::save_tokens(sub, &session.tokens)
        } else {
            Err(keyring_store::unavailable_reason().unwrap_or_default())
        };
        match result {
            Ok(()) => state.mark_in_keyring(session),
            Err(reason) => state.mark_in_file(session, reason),
        }
    }

    // Forget accounts that are no longer signed in.
    let live: HashSet<&String> = sessions.iter().map(|s| &s.tokens.sub).collect();
    state.in_file.retain(|sub, _| live.contains(sub));
    state.in_keyring.retain(|sub| live.contains(sub));

    // A live session supersedes any preserved record for the same account.
    state.preserved.retain(|p| !live.contains(&p.record.sub));

    write_file(&path, sessions, &state)?;
    info!(
        "Saved {} session(s) ({} preserved, {} in credentials.json, {} token set(s) updated)",
        sessions.len(),
        state.preserved.len(),
        state.in_file.len(),
        changed_subs.len()
    );
    Ok(())
}

/// Retry loading the tokens of records preserved at startup.
///
/// Returns the sessions that could now be read; those records are removed
/// from the preserved list (the caller adds them to the live list and saves).
/// Records whose tokens turn out to be definitively missing are dropped.
pub fn retry_preserved() -> Vec<Session> {
    let mut state = lock_state();
    if state.preserved.is_empty() || !keyring_store::ensure_available() {
        return Vec::new();
    }

    let mut recovered = Vec::new();
    let mut still_preserved = Vec::new();
    for mut p in std::mem::take(&mut state.preserved) {
        match keyring_store::load_tokens(&p.record.sub) {
            Ok(tokens) => {
                info!(
                    "Recovered tokens for '{}' from keyring",
                    p.record.user.display_name
                );
                state.in_keyring.insert(p.record.sub.clone());
                recovered.push(Session {
                    user: p.record.user,
                    accounts: p.record.accounts,
                    tokens,
                    session_id: p.record.session_id,
                });
            }
            Err(LoadError::Missing(e)) => warn!(
                "No tokens for '{}' in keyring ({e}) — dropping session, please sign in again",
                p.record.user.display_name
            ),
            Err(e) => {
                warn!(
                    "Still cannot read tokens for '{}' from keyring: {e}",
                    p.record.user.display_name
                );
                p.reason = describe_load_error(&e);
                still_preserved.push(p);
            }
        }
    }
    state.preserved = still_preserved;
    recovered
}

/// Where tokens currently live, for the UI.
pub struct StorageReport {
    /// `(sub, reason)` for sessions whose tokens are in `credentials.json`.
    pub in_file: Vec<(String, String)>,
    /// `(display_name, reason)` for saved accounts whose tokens could not be
    /// read from the keyring.
    pub unreadable: Vec<(String, String)>,
}

pub fn storage_report() -> StorageReport {
    let state = lock_state();
    StorageReport {
        in_file: state
            .in_file
            .iter()
            .map(|(sub, reason)| (sub.clone(), reason.clone()))
            .collect(),
        unreadable: state
            .preserved
            .iter()
            .map(|p| (p.record.user.display_name.clone(), p.reason.clone()))
            .collect(),
    }
}

fn describe_load_error(e: &LoadError) -> String {
    match e {
        LoadError::Unavailable => {
            keyring_store::unavailable_reason().unwrap_or_else(|| e.to_string())
        }
        other => other.to_string(),
    }
}

/// Serialise sessions + preserved records to `credentials.json`.
fn write_file(path: &Path, sessions: &[Session], state: &CredState) -> Result<(), String> {
    let mut out: Vec<serde_json::Value> =
        Vec::with_capacity(sessions.len() + state.preserved.len());
    for session in sessions {
        let value = if state.in_keyring.contains(&session.tokens.sub) {
            serde_json::to_value(StoredSession::from_session(session))
        } else {
            serde_json::to_value(session)
        };
        out.push(value.map_err(|e| format!("Failed to serialize session: {e}"))?);
    }
    for p in &state.preserved {
        out.push(
            serde_json::to_value(&p.record)
                .map_err(|e| format!("Failed to serialize session: {e}"))?,
        );
    }
    let data = serde_json::to_string_pretty(&out)
        .map_err(|e| format!("Failed to serialize sessions: {e}"))?;
    crate::paths::write_private_file(path, data.as_bytes())
        .map_err(|e| format!("Failed to write credentials file: {e}"))
}
