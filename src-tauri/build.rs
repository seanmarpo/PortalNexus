/// Every `#[tauri::command]` registered in `lib.rs`.  Listing them here
/// generates an `allow-<command>` permission for each and makes Tauri
/// enforce the capability files for app commands too: a window can only
/// call the commands its capability grants (see `capabilities/default.json`).
const COMMANDS: &[&str] = &[
    "start_login",
    "get_sessions",
    "take_startup_notices",
    "logout",
    "launch_runelite",
    "check_jre_update",
    "update_jre",
    "get_app_info",
    "reinstall_runelite",
    "fetch_news",
    "fetch_psa",
    "get_config",
    "save_config",
    "open_url",
    "get_credential_storage_status",
    "retry_secure_storage",
];

fn main() {
    tauri_build::try_build(
        tauri_build::Attributes::new()
            .app_manifest(tauri_build::AppManifest::new().commands(COMMANDS)),
    )
    .expect("failed to run tauri-build");
}
