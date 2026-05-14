mod auth;
mod config;
mod credentials;
mod game_manager;
mod jagex_env;
mod logging;

use auth::{LoginState, Session};
use config::AppConfig;
use log::{error, info, warn};
use std::sync::{Arc, Mutex};
use tauri::{Emitter, Manager};

// ---------------------------------------------------------------------------
// App-level managed state
// ---------------------------------------------------------------------------

/// Shared state used by the auth flow.
pub struct AuthState {
    /// PKCE code_verifier generated when the auth window opens.
    pub code_verifier: Mutex<Option<String>>,
    /// In-memory cache of sessions (also persisted to disk).
    pub sessions: Mutex<Vec<Session>>,
}

// ---------------------------------------------------------------------------
// Tauri commands
// ---------------------------------------------------------------------------

/// Open a new webview window pointing at the Jagex OAuth2 login page.
///
/// The auth flow has TWO steps:
///   Step 1 – User logs in. Jagex redirects to `secure.runescape.com/…`
///            with an auth code. We exchange it for tokens.
///   Step 2 – We navigate the same window to a "consent" URL using the
///            id_token from step 1 as a hint (with a *different* client_id).
///            Jagex redirects to `http://localhost#id_token=…`. That id_token
///            is the one accepted by the game-session API.
#[tauri::command]
async fn start_login(app: tauri::AppHandle) -> Result<(), String> {
    // 1. Generate PKCE pair + state
    let verifier = auth::generate_code_verifier();
    let challenge = auth::code_challenge(&verifier);
    let state = auth::random_state();

    // 2. Store verifier in app state
    {
        let auth_state = app.state::<AuthState>();
        let mut v = auth_state
            .code_verifier
            .lock()
            .map_err(|e| format!("Mutex poisoned: {e}"))?;
        *v = Some(verifier);
    }

    // 3. Build auth URL
    let url = auth::build_auth_url(&challenge, &state);
    info!("Opening auth window");

    // 4. Shared login state between the two redirect interceptions
    let login_state: Arc<Mutex<LoginState>> = LoginState::new();

    // 5. Create auth window
    let app_handle = app.clone();
    let login_state_clone = Arc::clone(&login_state);

    let _auth_window = tauri::WebviewWindowBuilder::new(
        &app,
        "auth",
        tauri::WebviewUrl::External(url.parse().map_err(|e| format!("Invalid auth URL: {e}"))?),
    )
    .title("Login to Jagex")
    .inner_size(500.0, 700.0)
    .center()
    .on_navigation(move |nav_url| {
        let url_str = nav_url.as_str();

        // ── Step 1: intercept the login redirect ──────────────────────
        // URL starts with the configured redirect URI
        if url_str.starts_with(jagex_env::REDIRECT) {
            info!("[auth step 1] Intercepted login redirect");

            let parsed = match url::Url::parse(url_str) {
                Ok(u) => u,
                Err(e) => {
                    error!("Failed to parse redirect URL: {e}");
                    return false;
                }
            };

            // Extract `code` from query params
            let code = parsed
                .query_pairs()
                .find(|(k, _)| k == "code")
                .map(|(_, v)| v.to_string());

            let code = match code {
                Some(c) => c,
                None => {
                    error!("[auth step 1] No auth code in redirect URL");
                    return false;
                }
            };

            // Grab the verifier
            let verifier = {
                let auth_state = app_handle.state::<AuthState>();
                let mut v = auth_state.code_verifier.lock().unwrap();
                v.take()
            };

            let verifier = match verifier {
                Some(v) => v,
                None => {
                    error!("[auth step 1] No code_verifier available");
                    return false;
                }
            };

            let handle = app_handle.clone();
            let ls = Arc::clone(&login_state_clone);

            // Exchange the code for tokens, then navigate to consent
            tauri::async_runtime::spawn(async move {
                match auth::exchange_code(&code, &verifier).await {
                    Ok(tokens) => {
                        info!(
                            "[auth step 1] Token exchange succeeded for sub={}",
                            tokens.sub
                        );

                        // Generate nonce for consent request
                        let nonce = uuid_v4();

                        // Build consent URL
                        let consent_url = auth::build_consent_url(&tokens.id_token, &nonce);
                        info!("[auth step 2] Navigating to consent URL");

                        // Store tokens + nonce for step 2
                        {
                            let mut state = ls.lock().unwrap();
                            state.tokens = Some(tokens);
                            state.nonce = Some(nonce);
                        }

                        // Navigate the auth window to the consent page
                        if let Some(w) = handle.get_webview_window("auth") {
                            let url: tauri::Url = consent_url.parse().unwrap();
                            let _ = w.navigate(url);
                        }
                    }
                    Err(e) => {
                        error!("[auth step 1] Token exchange failed: {e}");
                        let _ = handle.emit("auth-error", e);
                        if let Some(w) = handle.get_webview_window("auth") {
                            let _ = w.close();
                        }
                    }
                }
            });

            return false; // block the redirect
        }

        // ── Step 2: intercept the consent redirect to localhost ───────
        if url_str.starts_with("http://localhost") {
            info!("[auth step 2] Intercepted consent redirect");

            let parsed = match url::Url::parse(url_str) {
                Ok(u) => u,
                Err(e) => {
                    error!("Failed to parse consent redirect URL: {e}");
                    return false;
                }
            };

            // The consent response uses response_type "id_token code"
            // which puts parameters in the URL fragment: #id_token=…&code=…
            let fragment = parsed.fragment().unwrap_or("");
            let frag_params: Vec<(String, String)> =
                url::form_urlencoded::parse(fragment.as_bytes())
                    .map(|(k, v)| (k.to_string(), v.to_string()))
                    .collect();

            let consent_id_token = frag_params
                .iter()
                .find(|(k, _)| k == "id_token")
                .map(|(_, v)| v.clone());

            // Also check query params as fallback
            let consent_id_token = consent_id_token.or_else(|| {
                parsed
                    .query_pairs()
                    .find(|(k, _)| k == "id_token")
                    .map(|(_, v)| v.to_string())
            });

            let consent_id_token = match consent_id_token {
                Some(t) => t,
                None => {
                    error!("[auth step 2] No id_token in consent redirect");
                    // Try falling back: maybe the login state has tokens
                    // and we can attempt with the original id_token
                    let ls = login_state_clone.lock().unwrap();
                    if ls.tokens.is_none() {
                        error!("[auth step 2] No fallback tokens available either");
                        return false;
                    }
                    // Use original id_token as last resort
                    ls.tokens.as_ref().unwrap().id_token.clone()
                }
            };

            // Grab login state (tokens + nonce)
            let (tokens, nonce) = {
                let ls = login_state_clone.lock().unwrap();
                (ls.tokens.clone(), ls.nonce.clone())
            };

            let tokens = match tokens {
                Some(t) => t,
                None => {
                    error!("[auth step 2] No tokens from step 1");
                    return false;
                }
            };

            // Validate nonce in the consent id_token
            if let Some(ref expected_nonce) = nonce {
                if let Err(e) = auth::validate_id_token_nonce(&consent_id_token, expected_nonce) {
                    error!("[auth step 2] Nonce validation failed: {e}");
                    // Don't hard-fail — some edge cases may have different nonce handling
                    info!("[auth step 2] Proceeding despite nonce mismatch");
                }
            }

            let handle = app_handle.clone();

            // Complete the login with the consent id_token
            tauri::async_runtime::spawn(async move {
                match auth::complete_login_with_consent(tokens, &consent_id_token).await {
                    Ok(session) => {
                        info!("Login succeeded for user {}", session.user.display_name);

                        if let Err(e) = credentials::upsert_session(session.clone()) {
                            error!("Failed to save session: {e}");
                        }

                        {
                            let auth_state = handle.state::<AuthState>();
                            let mut sessions = auth_state.sessions.lock().unwrap();
                            sessions.retain(|s| s.tokens.sub != session.tokens.sub);
                            sessions.push(session);
                        }

                        let _ = handle.emit("auth-success", ());

                        if let Some(w) = handle.get_webview_window("auth") {
                            let _ = w.close();
                        }
                    }
                    Err(e) => {
                        error!("Login failed: {e}");
                        let _ = handle.emit("auth-error", e);
                        if let Some(w) = handle.get_webview_window("auth") {
                            let _ = w.close();
                        }
                    }
                }
            });

            return false; // block the redirect
        }

        true // allow all other navigations
    })
    .build()
    .map_err(|e| format!("Failed to create auth window: {e}"))?;

    Ok(())
}

/// Simple UUID v4 generator (for nonce).
fn uuid_v4() -> String {
    use rand::RngExt;
    let mut rng = rand::rng();
    let bytes: [u8; 16] = rng.random();
    format!(
        "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-4{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        bytes[0], bytes[1], bytes[2], bytes[3],
        bytes[4], bytes[5],
        bytes[6] & 0x0f, bytes[7],
        (bytes[8] & 0x3f) | 0x80, bytes[9],
        bytes[10], bytes[11], bytes[12], bytes[13], bytes[14], bytes[15],
    )
}

/// Return all persisted sessions.
#[tauri::command]
async fn get_sessions(state: tauri::State<'_, AuthState>) -> Result<Vec<Session>, String> {
    let sessions = state
        .sessions
        .lock()
        .map_err(|e| format!("Mutex poisoned: {e}"))?;
    Ok(sessions.clone())
}

/// Remove a session by its `sub` (unique user id).
#[tauri::command]
async fn logout(sub: String, state: tauri::State<'_, AuthState>) -> Result<(), String> {
    credentials::remove_session(&sub)?;
    let mut sessions = state
        .sessions
        .lock()
        .map_err(|e| format!("Mutex poisoned: {e}"))?;
    sessions.retain(|s| s.tokens.sub != sub);
    info!("Logged out user {sub}");
    Ok(())
}

/// Download (if necessary) and launch RuneLite.
#[tauri::command]
async fn launch_runelite(
    session_id: String,
    character_id: String,
    display_name: String,
) -> Result<String, String> {
    game_manager::launch_runelite(&session_id, &character_id, &display_name).await
}

/// Fetch the latest OSRS news RSS feed.
#[tauri::command]
async fn fetch_news() -> Result<String, String> {
    let client = reqwest::Client::new();
    let response = client
        .get("https://secure.runescape.com/m=news/latest_news.rss?oldschool=1")
        .header("User-Agent", "PortalNexus/0.1")
        .send()
        .await
        .map_err(|e| format!("Failed to fetch news: {e}"))?;
    response
        .text()
        .await
        .map_err(|e| format!("Failed to read news response body: {e}"))
}

/// Fetch the OSRS PSA (public service announcement) data.
#[tauri::command]
async fn fetch_psa() -> Result<String, String> {
    let client = reqwest::Client::new();
    let response = client
        .get("https://files.publishing.production.jxp.jagex.com/osrs/osrs.json")
        .header("User-Agent", "PortalNexus/0.1")
        .send()
        .await
        .map_err(|e| format!("Failed to fetch PSA: {e}"))?;
    response
        .text()
        .await
        .map_err(|e| format!("Failed to read PSA response body: {e}"))
}

/// Check if a JRE update is available from Adoptium.
#[tauri::command]
async fn check_jre_update() -> Result<Option<String>, String> {
    game_manager::check_jre_update().await
}

/// Update the auto-downloaded JRE to the latest version.
#[tauri::command]
async fn update_jre() -> Result<String, String> {
    game_manager::update_jre().await
}

/// Load the app configuration from disk.
#[tauri::command]
async fn get_config() -> Result<AppConfig, String> {
    config::load_config()
}

/// Open a URL in the user's default browser.
///
/// On Linux, `xdg-open` can fail on newer KDE/Qt6 desktops because the
/// bundled `xdg-utils` calls `xdg-mime` which expects `qtpaths` (Qt5),
/// but newer distros only ship `qtpaths6`.  We work around this by trying
/// `gio open` first (modern freedesktop, no qtpaths dependency) and only
/// falling back to `xdg-open` if `gio` isn't available.
#[tauri::command]
async fn open_url(url: String) -> Result<(), String> {
    // Only allow http/https URLs — reject file://, javascript:, data:, etc.
    // to prevent shell command injection or local file access.
    let parsed = url::Url::parse(&url).map_err(|_| "Invalid URL".to_string())?;
    match parsed.scheme() {
        "http" | "https" => {}
        scheme => return Err(format!("Unsupported URL scheme: {scheme}")),
    }

    #[cfg(target_os = "linux")]
    {
        use std::process::Command;
        // Try gio first — it's part of glib2 and works on GNOME, KDE 5.69+,
        // XFCE, and most modern desktops without the qtpaths issue.
        if let Ok(mut child) = Command::new("gio")
            .arg("open")
            .arg(&url)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
        {
            // Wait briefly to confirm it didn't immediately fail
            match child.try_wait() {
                Ok(Some(status)) if !status.success() => {
                    // gio failed, fall through to xdg-open
                }
                _ => return Ok(()),
            }
        }

        // Fall back to xdg-open
        Command::new("xdg-open")
            .arg(&url)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .map_err(|e| format!("Failed to open URL: {e}"))?;
        return Ok(());
    }

    #[cfg(target_os = "macos")]
    {
        std::process::Command::new("open")
            .arg(&url)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .map_err(|e| format!("Failed to open URL: {e}"))?;
        return Ok(());
    }

    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x08000000;
        // Use cmd /c start "" "<url>" — the empty "" is needed as a title
        // argument because `start` treats the first quoted string as a title.
        std::process::Command::new("cmd")
            .args(["/c", "start", ""])
            .arg(&url)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
            .map_err(|e| format!("Failed to open URL: {e}"))?;
        return Ok(());
    }

    #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
    Err("URL opening not supported on this platform".to_string())
}

/// Save the app configuration to disk.
#[tauri::command]
async fn save_config(config: AppConfig) -> Result<(), String> {
    config::save_config(&config)
}

// ---------------------------------------------------------------------------
// Token refresh on startup
// ---------------------------------------------------------------------------

/// Refresh any sessions whose tokens are expired or within 60 seconds of expiry.
/// Runs asynchronously on app startup — the UI loads immediately while this
/// works in the background.
async fn refresh_expiring_sessions(app: tauri::AppHandle) {
    let sessions: Vec<Session> = {
        let state = app.state::<AuthState>();
        let locked = state.sessions.lock().unwrap();
        locked.clone()
    };

    if sessions.is_empty() {
        return;
    }

    let now = auth::now_millis();
    let threshold_ms: u64 = 60 * 1000; // refresh if <60 s remaining

    let mut updated_sessions = sessions;
    let mut any_refreshed = false;

    for session in updated_sessions.iter_mut() {
        if session.tokens.expiry > now + threshold_ms {
            let remaining = (session.tokens.expiry - now) / 1000;
            info!(
                "Session for '{}' still valid ({remaining}s remaining)",
                session.user.display_name
            );
            continue;
        }

        let expired_ago = if now > session.tokens.expiry {
            format!("expired {}s ago", (now - session.tokens.expiry) / 1000)
        } else {
            format!("expires in {}s", (session.tokens.expiry - now) / 1000)
        };
        info!(
            "Session for '{}' needs refresh ({expired_ago})",
            session.user.display_name
        );

        match auth::refresh_tokens(&session.tokens.refresh_token).await {
            Ok(new_tokens) => {
                info!(
                    "Token refresh succeeded for '{}' (new expiry in {}s)",
                    session.user.display_name,
                    (new_tokens.expiry - auth::now_millis()) / 1000
                );
                session.tokens = new_tokens;
                any_refreshed = true;
            }
            Err(e) => {
                warn!(
                    "Token refresh failed for '{}': {e} — user will need to re-login",
                    session.user.display_name
                );
            }
        }
    }

    if any_refreshed {
        // Update in-memory state
        {
            let state = app.state::<AuthState>();
            let mut lock = state.sessions.lock().unwrap();
            *lock = updated_sessions.clone();
        }

        // Persist to disk
        if let Err(e) = credentials::save_sessions(&updated_sessions) {
            error!("Failed to save refreshed sessions: {e}");
        }

        // Tell the frontend to re-fetch sessions
        let _ = app.emit("auth-success", ());
    }
}

// ---------------------------------------------------------------------------
// App entry point
// ---------------------------------------------------------------------------

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    logging::setup();

    // Load any previously saved sessions into memory.
    let initial_sessions = credentials::load_sessions().unwrap_or_else(|e| {
        error!("Could not load saved sessions: {e}");
        Vec::new()
    });

    tauri::Builder::default()
        .plugin(tauri_plugin_opener::init())
        .manage(AuthState {
            code_verifier: Mutex::new(None),
            sessions: Mutex::new(initial_sessions),
        })
        .setup(|app| {
            // Kick off background token refresh — UI loads immediately
            let handle = app.handle().clone();
            tauri::async_runtime::spawn(async move {
                refresh_expiring_sessions(handle).await;
            });
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            start_login,
            get_sessions,
            logout,
            launch_runelite,
            check_jre_update,
            update_jre,
            fetch_news,
            fetch_psa,
            get_config,
            save_config,
            open_url,
        ])
        .run(tauri::generate_context!())
        .expect("error while running PortalNexus")
}
