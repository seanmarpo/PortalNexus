use crate::credentials;
use log::info;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;

/// Application-level configuration persisted to disk.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppConfig {
    /// The `sub` of the currently selected user, if any.
    pub selected_user_id: Option<String>,
    /// Whether to close the launcher window after launching a game client.
    pub close_after_launch: bool,
    /// Map of user sub → last-selected character account_id.
    #[serde(default)]
    pub selected_characters: HashMap<String, String>,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            selected_user_id: None,
            close_after_launch: false,
            selected_characters: HashMap::new(),
        }
    }
}

/// Full path to the config file (lives next to credentials).
fn config_path() -> Result<PathBuf, String> {
    Ok(credentials::app_data_dir()?.join("config.json"))
}

/// Load the config from disk, falling back to defaults if the file is missing.
pub fn load_config() -> Result<AppConfig, String> {
    let path = config_path()?;
    if !path.exists() {
        info!("No config file found, using defaults");
        return Ok(AppConfig::default());
    }
    let data = fs::read_to_string(&path).map_err(|e| format!("Failed to read config file: {e}"))?;
    let config: AppConfig =
        serde_json::from_str(&data).map_err(|e| format!("Failed to parse config: {e}"))?;
    Ok(config)
}

/// Persist the config to disk.
pub fn save_config(config: &AppConfig) -> Result<(), String> {
    let path = config_path()?;
    let data = serde_json::to_string_pretty(config)
        .map_err(|e| format!("Failed to serialize config: {e}"))?;
    fs::write(&path, data).map_err(|e| format!("Failed to write config file: {e}"))?;
    info!("Config saved");
    Ok(())
}
