use crate::auth::Session;
use log::{error, info};
use std::fs;
use std::path::PathBuf;

/// Returns the application data directory.
/// On macOS: `~/Library/Application Support/com.portalnexus.app/`
/// On Linux: `~/.local/share/com.portalnexus.app/`
/// On Windows: `C:\Users\<user>\AppData\Roaming\com.portalnexus.app\`
fn data_dir() -> Result<PathBuf, String> {
    let base = dirs::data_dir().ok_or("Could not determine data directory")?;
    let dir = base.join("com.portalnexus.app");
    if !dir.exists() {
        fs::create_dir_all(&dir).map_err(|e| format!("Failed to create data directory: {e}"))?;
    }
    Ok(dir)
}

/// Returns the path to the application data directory (public helper for other modules).
pub fn app_data_dir() -> Result<PathBuf, String> {
    data_dir()
}

/// Full path to the credentials file.
fn credentials_path() -> Result<PathBuf, String> {
    Ok(data_dir()?.join("credentials.json"))
}

/// Load all saved sessions from disk.
pub fn load_sessions() -> Result<Vec<Session>, String> {
    let path = credentials_path()?;
    if !path.exists() {
        return Ok(Vec::new());
    }
    let data =
        fs::read_to_string(&path).map_err(|e| format!("Failed to read credentials file: {e}"))?;
    let sessions: Vec<Session> =
        serde_json::from_str(&data).map_err(|e| format!("Failed to parse credentials: {e}"))?;
    info!("Loaded {} session(s) from disk", sessions.len());
    Ok(sessions)
}

/// Save sessions to disk, overwriting any previous data.
pub fn save_sessions(sessions: &[Session]) -> Result<(), String> {
    let path = credentials_path()?;
    let data = serde_json::to_string_pretty(sessions)
        .map_err(|e| format!("Failed to serialize sessions: {e}"))?;
    fs::write(&path, data).map_err(|e| format!("Failed to write credentials file: {e}"))?;
    info!("Saved {} session(s) to disk", sessions.len());
    Ok(())
}

/// Remove the session whose `user.id` (the `sub` claim) matches the given id.
pub fn remove_session(sub: &str) -> Result<(), String> {
    let mut sessions = load_sessions()?;
    let before = sessions.len();
    sessions.retain(|s| s.tokens.sub != sub);
    if sessions.len() == before {
        error!("No session found with sub={sub}");
        return Err(format!("No session found with sub={sub}"));
    }
    save_sessions(&sessions)
}

/// Upsert a session: if a session with the same `sub` already exists, replace it.
pub fn upsert_session(session: Session) -> Result<(), String> {
    let mut sessions = load_sessions()?;
    sessions.retain(|s| s.tokens.sub != session.tokens.sub);
    sessions.push(session);
    save_sessions(&sessions)
}
