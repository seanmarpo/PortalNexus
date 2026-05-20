mod auth;
mod config;
mod credentials;
mod game_manager;
mod github;
mod http;
mod jagex_env;
mod keyring_store;
mod logging;
mod paths;

use auth::{LoginState, Session};
use config::AppConfig;
use log::{error, info, warn};
use serde::Serialize;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use tauri::{Emitter, Manager};

// ---------------------------------------------------------------------------
// App-level managed state
// ---------------------------------------------------------------------------

/// Shared state used by the auth flow and launch guard.
pub struct AuthState {
    /// PKCE code_verifier generated when the auth window opens.
    pub code_verifier: Mutex<Option<String>>,
    /// In-memory cache of sessions (also persisted to disk).
    pub sessions: Mutex<Vec<Session>>,
    /// Prevents concurrent game launches.
    pub launching: AtomicBool,
}

// ---------------------------------------------------------------------------
// Frontend-safe session view (no sensitive tokens)
// ---------------------------------------------------------------------------

/// A session as seen by the frontend — contains only what the UI needs.
/// Sensitive tokens (`access_token`, `id_token`, `refresh_token`) are
/// deliberately excluded so they are never exposed to the WebView.
#[derive(Debug, Clone, Serialize)]
struct FrontendSession {
    /// Unique user identifier (the JWT `sub` claim).
    pub sub: String,
    /// User profile information.
    pub user: auth::User,
    /// Game accounts linked to this user.
    pub accounts: Vec<auth::Account>,
    /// Game-session ID used to launch the client.
    pub session_id: String,
}

impl FrontendSession {
    fn from_session(session: &Session) -> Self {
        Self {
            sub: session.tokens.sub.clone(),
            user: session.user.clone(),
            accounts: session.accounts.clone(),
            session_id: session.session_id.clone(),
        }
    }
}

// ---------------------------------------------------------------------------
// Tauri commands
// ---------------------------------------------------------------------------

/// Emit an auth error to the frontend and close the auth window.
fn auth_fail(handle: &tauri::AppHandle, msg: impl Into<String>) {
    let _ = handle.emit("auth-error", msg.into());
    if let Some(w) = handle.get_webview_window("auth") {
        let _ = w.close();
    }
}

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
    // If an auth window is already open, focus it instead of creating a new one.
    if let Some(existing) = app.get_webview_window("auth") {
        info!("Auth window already open — focusing existing window");
        let _ = existing.set_focus();
        return Ok(());
    }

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
                    auth_fail(&app_handle, format!("Login failed: {e}"));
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
                    auth_fail(&app_handle, "Login failed: no auth code received".to_string());
                    return false;
                }
            };

            // Grab the verifier
            let verifier = {
                let auth_state = app_handle.state::<AuthState>();
                let mut v = match auth_state.code_verifier.lock() {
                    Ok(v) => v,
                    Err(e) => {
                        error!("[auth step 1] Code verifier mutex poisoned: {e}");
                        auth_fail(&app_handle, format!("Internal error: {e}"));
                        return false;
                    }
                };
                v.take()
            };

            let verifier = match verifier {
                Some(v) => v,
                None => {
                    error!("[auth step 1] No code_verifier available");
                    auth_fail(&app_handle, "Login failed: missing code verifier".to_string());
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
                        match ls.lock() {
                            Ok(mut state) => {
                                state.tokens = Some(tokens);
                                state.nonce = Some(nonce);
                            }
                            Err(e) => {
                                error!("[auth step 1] Login state mutex poisoned: {e}");
                                auth_fail(&handle, format!("Internal error: {e}"));
                                return;
                            }
                        }

                        // Navigate the auth window to the consent page
                        if let Some(w) = handle.get_webview_window("auth") {
                            match consent_url.parse::<tauri::Url>() {
                                Ok(url) => {
                                    let _ = w.navigate(url);
                                }
                                Err(e) => {
                                    error!("[auth step 2] Failed to parse consent URL: {e}");
                                    auth_fail(&handle, format!("Internal error: {e}"));
                                }
                            }
                        }
                    }
                    Err(e) => {
                        error!("[auth step 1] Token exchange failed: {e}");
                        auth_fail(&handle, e);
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
                    auth_fail(&app_handle, format!("Login failed: {e}"));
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
                    // The step-1 id_token is NOT accepted by the game-session
                    // API, so there is no viable fallback here.  Fail fast.
                    error!("[auth step 2] No id_token in consent redirect (fragment may have been stripped by WebView)");
                    auth_fail(&app_handle, "Login failed: consent token not received. Please try again.".to_string());
                    return false;
                }
            };

            // Grab login state (tokens + nonce)
            let (tokens, nonce) = match login_state_clone.lock() {
                Ok(ls) => (ls.tokens.clone(), ls.nonce.clone()),
                Err(e) => {
                    error!("[auth step 2] Login state mutex poisoned: {e}");
                    auth_fail(&app_handle, format!("Internal error: {e}"));
                    return false;
                }
            };

            let tokens = match tokens {
                Some(t) => t,
                None => {
                    error!("[auth step 2] No tokens from step 1");
                    auth_fail(&app_handle, "Login failed: missing authentication tokens".to_string());
                    return false;
                }
            };

            // Validate nonce in the consent id_token
            if let Some(ref expected_nonce) = nonce {
                if let Err(e) = auth::validate_id_token_nonce(&consent_id_token, expected_nonce) {
                    error!("[auth step 2] Nonce validation failed: {e}");
                    auth_fail(&app_handle, format!("Nonce validation failed: {e}"));
                    return false;
                }
            } else {
                error!("[auth step 2] No nonce available to validate consent id_token");
                auth_fail(&app_handle, "Login failed: missing nonce for consent validation".to_string());
                return false;
            }

            let handle = app_handle.clone();

            // Complete the login with the consent id_token
            tauri::async_runtime::spawn(async move {
                match auth::complete_login_with_consent(tokens, &consent_id_token).await {
                    Ok(session) => {
                        info!("Login succeeded for user {}", session.user.display_name);

                        {
                            let auth_state = handle.state::<AuthState>();
                            let lock_result = auth_state.sessions.lock();
                            match lock_result {
                                Ok(mut sessions) => {
                                    let new_sub = session.tokens.sub.clone();
                                    sessions.retain(|s| s.tokens.sub != new_sub);
                                    sessions.push(session);
                                    if let Err(e) = credentials::save_sessions(&sessions, &[new_sub]) {
                                        error!("Failed to save session: {e}");
                                    }
                                }
                                Err(e) => {
                                    error!("Sessions mutex poisoned: {e}");
                                    auth_fail(&handle, format!("Internal error: {e}"));
                                }
                            }
                        }

                        let _ = handle.emit("auth-success", ());

                        if let Some(w) = handle.get_webview_window("auth") {
                            let _ = w.close();
                        }
                    }
                    Err(e) => {
                        error!("Login failed: {e}");
                        auth_fail(&handle, e);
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
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes).expect("getrandom failed");
    // Set version nibble (4) and variant bits (10xx) per RFC 4122
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    format!(
        "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        bytes[0], bytes[1], bytes[2], bytes[3],
        bytes[4], bytes[5],
        bytes[6], bytes[7],
        bytes[8], bytes[9],
        bytes[10], bytes[11], bytes[12], bytes[13], bytes[14], bytes[15],
    )
}

/// Return all persisted sessions (with sensitive tokens stripped).
#[tauri::command]
async fn get_sessions(state: tauri::State<'_, AuthState>) -> Result<Vec<FrontendSession>, String> {
    let sessions = state
        .sessions
        .lock()
        .map_err(|e| format!("Mutex poisoned: {e}"))?;
    Ok(sessions.iter().map(FrontendSession::from_session).collect())
}

/// Remove a session by its `sub` (unique user id).
#[tauri::command]
async fn logout(sub: String, state: tauri::State<'_, AuthState>) -> Result<(), String> {
    let mut sessions = state
        .sessions
        .lock()
        .map_err(|e| format!("Mutex poisoned: {e}"))?;
    let before = sessions.len();
    sessions.retain(|s| s.tokens.sub != sub);
    if sessions.len() == before {
        return Err(format!("No session found with sub={sub}"));
    }
    // Remove tokens from keyring (best-effort — don't fail logout if keyring errors)
    if let Err(e) = keyring_store::delete_tokens(&sub) {
        warn!("Failed to delete tokens from keyring for {sub}: {e}");
    }
    credentials::save_sessions(&sessions, &[])?;
    info!("Logged out user {sub}");
    Ok(())
}

/// Download (if necessary) and launch RuneLite.
///
/// Guarded by an `AtomicBool` to prevent concurrent launches from rapid
/// clicks — the frontend disables the button, but this is the definitive
/// check on the backend side.
/// RAII guard that resets the `launching` flag when dropped (even on panic).
struct LaunchGuard<'a>(&'a AtomicBool);

impl Drop for LaunchGuard<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::SeqCst);
    }
}

#[tauri::command]
async fn launch_runelite(
    app: tauri::AppHandle,
    session_id: String,
    character_id: String,
    display_name: String,
    state: tauri::State<'_, AuthState>,
) -> Result<String, String> {
    // Atomically set launching=true; if it was already true, reject.
    if state.launching.swap(true, Ordering::SeqCst) {
        return Err("A launch is already in progress".to_string());
    }
    // Guard resets launching=false when dropped, even on panic.
    let _guard = LaunchGuard(&state.launching);

    // Pre-launch: ensure the session's tokens are still valid.
    // If the user left the launcher open and tokens expired, this
    // refreshes them before we hand a stale session to RuneLite.
    ensure_session_valid(&app, &session_id, &state).await?;

    game_manager::launch_runelite(&app, &session_id, &character_id, &display_name).await
}

/// Ensure a session's tokens are still valid before launching.
///
/// If tokens are expired or within 60 s of expiry, attempt a refresh
/// using the stored `refresh_token`.  On success the in-memory session
/// and persisted credentials are updated.  On failure the dead session
/// is removed and the user is told to sign in again.
///
/// Note: a token refresh cannot produce a *new* `session_id` — that
/// requires the two-step consent flow.  If the old `session_id` has
/// also expired server-side, the user must re-login (Known Issue #1).
async fn ensure_session_valid(
    app: &tauri::AppHandle,
    session_id: &str,
    state: &AuthState,
) -> Result<(), String> {
    let now = auth::now_millis();
    let threshold_ms: u64 = 60 * 1000; // refresh if < 60 s remaining

    // Check if the session exists and whether its tokens need refreshing.
    // Hold the mutex only long enough to read — not across the async call.
    let refresh_info: Option<(String, String, String)> = {
        let sessions = state
            .sessions
            .lock()
            .map_err(|e| format!("Mutex poisoned: {e}"))?;
        let session = sessions
            .iter()
            .find(|s| s.session_id == session_id)
            .ok_or_else(|| "Session not found \u{2014} please sign in again".to_string())?;

        if session.tokens.expiry <= now + threshold_ms {
            Some((
                session.tokens.refresh_token.clone(),
                session.tokens.sub.clone(),
                session.user.display_name.clone(),
            ))
        } else {
            None // tokens still valid
        }
    };

    // Fast path: tokens are still valid — nothing to do.
    let (refresh_token, sub, user_display_name) = match refresh_info {
        Some(info) => info,
        None => return Ok(()),
    };

    info!(
        "Pre-launch: tokens for '{user_display_name}' are expired or expiring, attempting refresh\u{2026}"
    );
    let _ = app.emit("launch-status", "Refreshing session\u{2026}");

    match auth::refresh_tokens(&refresh_token).await {
        Ok(new_tokens) => {
            info!(
                "Pre-launch token refresh succeeded for '{user_display_name}' (new expiry in {}s)",
                new_tokens.expiry.saturating_sub(auth::now_millis()) / 1000
            );
            let mut sessions = state
                .sessions
                .lock()
                .map_err(|e| format!("Mutex poisoned: {e}"))?;
            if let Some(session) = sessions.iter_mut().find(|s| s.session_id == session_id) {
                session.tokens = new_tokens;
            }
            credentials::save_sessions(&sessions, &[sub])?;
            Ok(())
        }
        Err(e) => {
            error!("Pre-launch token refresh failed for '{user_display_name}': {e}");

            // Remove the dead session from state and disk.
            {
                let mut sessions = state
                    .sessions
                    .lock()
                    .map_err(|e| format!("Mutex poisoned: {e}"))?;
                sessions.retain(|s| s.tokens.sub != sub);
                if let Err(save_err) = credentials::save_sessions(&sessions, &[]) {
                    error!("Failed to save sessions after removing expired session: {save_err}");
                }
            }

            // Clean up keyring tokens (best-effort).
            if let Err(ke) = keyring_store::delete_tokens(&sub) {
                warn!("Failed to clean up keyring tokens for {sub}: {ke}");
            }

            // Tell the frontend to re-fetch sessions so the dead one
            // disappears from the UI and Play is disabled.
            let _ = app.emit("auth-success", ());

            Err(format!(
                "Session expired for '{user_display_name}' \u{2014} please sign in again"
            ))
        }
    }
}

/// Fetch the latest OSRS news RSS feed.
#[tauri::command]
async fn fetch_news() -> Result<String, String> {
    let response = http::CLIENT
        .get("https://secure.runescape.com/m=news/latest_news.rss?oldschool=1")
        .send()
        .await
        .map_err(|e| format!("Failed to fetch news: {e}"))?
        .error_for_status()
        .map_err(|e| format!("News feed returned error: {e}"))?;
    response
        .text()
        .await
        .map_err(|e| format!("Failed to read news response body: {e}"))
}

/// Fetch the OSRS PSA (public service announcement) data.
#[tauri::command]
async fn fetch_psa() -> Result<String, String> {
    let response = http::CLIENT
        .get("https://files.publishing.production.jxp.jagex.com/osrs/osrs.json")
        .send()
        .await
        .map_err(|e| format!("Failed to fetch PSA: {e}"))?
        .error_for_status()
        .map_err(|e| format!("PSA endpoint returned error: {e}"))?;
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
async fn update_jre(app: tauri::AppHandle) -> Result<String, String> {
    game_manager::update_jre(&app).await
}

/// Load the app configuration from disk.
#[tauri::command]
async fn get_config() -> Result<AppConfig, String> {
    config::load_config()
}

/// Save the app configuration to disk.
#[tauri::command]
async fn save_config(config: AppConfig) -> Result<(), String> {
    config::save_config(&config)
}

// ---------------------------------------------------------------------------
// URL opening
// ---------------------------------------------------------------------------

/// Open an HTTPS URL in the user's default browser.
///
/// We use direct process spawning rather than `tauri-plugin-opener` because
/// the plugin delegates to the `open` crate, which captures stderr and checks
/// exit codes.  On Linux, `xdg-open` can print spurious warnings (e.g.
/// "xdg-mime: qtpaths not found") and return non-zero even when the URL was
/// opened successfully, causing the plugin to report an error.
///
/// By spawning the opener ourselves with stderr suppressed, we avoid surfacing
/// harmless system warnings to the user.
#[tauri::command]
async fn open_url(url: String) -> Result<(), String> {
    if !url.starts_with("https://") {
        return Err("Only HTTPS URLs are supported".into());
    }
    open_url_platform(&url)
}

#[cfg(target_os = "macos")]
fn open_url_platform(url: &str) -> Result<(), String> {
    use std::process::{Command, Stdio};
    let mut child = Command::new("open")
        .arg(url)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("Failed to open URL: {e}"))?;
    // Reap in background to avoid zombie.
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(())
}

#[cfg(target_os = "linux")]
fn open_url_platform(url: &str) -> Result<(), String> {
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};
    // Prefer `gio open` — GLib/GIO is always present because Tauri depends on
    // WebKitGTK which pulls in GTK/GLib.  Fall back to xdg-open for the rare
    // case where gio is somehow unavailable.
    let strategies: &[(&str, &[&str])] = &[("gio", &["open", url]), ("xdg-open", &[url])];
    let mut last_err = String::new();
    for (cmd, args) in strategies {
        let mut command = Command::new(cmd);
        command
            .args(*args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());

        // When running inside an AppImage, the runtime modifies
        // LD_LIBRARY_PATH, GIO_MODULE_DIR, and other env vars to point at
        // bundled libraries.  System tools like `gio` and `xdg-open` break
        // when they load the wrong libraries.  Restore the pre-AppImage
        // environment so the opener works against system libs.
        if std::env::var_os("APPIMAGE").is_some() {
            // Restore original LD_LIBRARY_PATH (AppImage saves it).
            match std::env::var_os("LD_LIBRARY_PATH_ORIG") {
                Some(orig) => {
                    command.env("LD_LIBRARY_PATH", orig);
                }
                None => {
                    command.env_remove("LD_LIBRARY_PATH");
                }
            }
            command.env_remove("GIO_MODULE_DIR");
            command.env_remove("APPIMAGE");
            command.env_remove("APPDIR");
            command.env_remove("OWD");
            // Restore original PATH if AppImage modified it.
            if let Some(orig) = std::env::var_os("PATH_ORIG") {
                command.env("PATH", orig);
            }
        }

        match command.spawn() {
            Ok(mut child) => {
                // Wait briefly to see if the command exits with an error.
                // xdg-open and gio typically exit quickly after delegating to a
                // browser.  If the process is still running after the deadline
                // we assume it succeeded (some implementations block until the
                // browser closes).
                let deadline = Instant::now() + Duration::from_secs(3);
                loop {
                    match child.try_wait() {
                        Ok(Some(status)) if status.success() => return Ok(()),
                        Ok(Some(status)) => {
                            last_err = format!("{cmd} exited with {status}");
                            break; // try next strategy
                        }
                        Ok(None) => {
                            if Instant::now() >= deadline {
                                // Still running — most likely working. Reap in
                                // the background so we don't leak a zombie.
                                std::thread::spawn(move || {
                                    let _ = child.wait();
                                });
                                return Ok(());
                            }
                            std::thread::sleep(Duration::from_millis(50));
                        }
                        Err(e) => {
                            last_err = format!("{cmd}: {e}");
                            break;
                        }
                    }
                }
            }
            Err(e) => {
                last_err = format!("{cmd}: {e}");
            }
        }
    }
    Err(format!("Could not open URL: {last_err}"))
}

#[cfg(target_os = "windows")]
fn open_url_platform(url: &str) -> Result<(), String> {
    use std::process::{Command, Stdio};
    // `rundll32 url.dll,FileProtocolHandler <url>` is the standard way to
    // open a URL on Windows without going through `cmd /c start` which has
    // shell-escaping pitfalls.
    let mut child = Command::new("rundll32")
        .args(["url.dll,FileProtocolHandler", url])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("Failed to open URL: {e}"))?;
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(())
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
        let lock_result = state.sessions.lock();
        match lock_result {
            Ok(locked) => locked.clone(),
            Err(e) => {
                error!("Sessions mutex poisoned, cannot refresh: {e}");
                return;
            }
        }
    };

    if sessions.is_empty() {
        return;
    }

    let now = auth::now_millis();
    let threshold_ms: u64 = 60 * 1000; // refresh if <60 s remaining

    // Identify sessions needing refresh and spawn parallel tasks
    let mut refresh_tasks: Vec<(
        usize,
        String,
        tauri::async_runtime::JoinHandle<Result<auth::AuthTokens, String>>,
    )> = Vec::new();

    let mut updated_sessions = sessions;

    for (idx, session) in updated_sessions.iter().enumerate() {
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

        let refresh_token = session.tokens.refresh_token.clone();
        let display_name = session.user.display_name.clone();
        let handle =
            tauri::async_runtime::spawn(async move { auth::refresh_tokens(&refresh_token).await });
        refresh_tasks.push((idx, display_name, handle));
    }

    if refresh_tasks.is_empty() {
        return;
    }

    // Await all refresh results
    let mut refreshed_subs: Vec<String> = Vec::new();
    let mut refresh_failures: Vec<String> = Vec::new();
    let mut failed_subs: Vec<String> = Vec::new();

    for (idx, display_name, handle) in refresh_tasks {
        match handle.await {
            Ok(Ok(new_tokens)) => {
                info!(
                    "Token refresh succeeded for '{display_name}' (new expiry in {}s)",
                    new_tokens.expiry.saturating_sub(auth::now_millis()) / 1000
                );
                updated_sessions[idx].tokens = new_tokens;
                refreshed_subs.push(updated_sessions[idx].tokens.sub.clone());
            }
            Ok(Err(e)) => {
                warn!("Token refresh failed for '{display_name}': {e} — removing session");
                failed_subs.push(updated_sessions[idx].tokens.sub.clone());
                refresh_failures.push(display_name);
            }
            Err(e) => {
                error!("Token refresh task panicked for '{display_name}': {e}");
                failed_subs.push(updated_sessions[idx].tokens.sub.clone());
                refresh_failures.push(display_name);
            }
        }
    }

    if !refreshed_subs.is_empty() || !failed_subs.is_empty() {
        let state = app.state::<AuthState>();
        match state.sessions.lock() {
            Ok(mut lock) => {
                // Merge refreshed tokens into the live session list.
                // This preserves any sessions added concurrently (e.g. a new login).
                for updated in &updated_sessions {
                    if refreshed_subs.contains(&updated.tokens.sub) {
                        if let Some(existing) =
                            lock.iter_mut().find(|s| s.tokens.sub == updated.tokens.sub)
                        {
                            existing.tokens = updated.tokens.clone();
                        }
                    }
                }

                // Remove sessions whose tokens could not be refreshed.
                if !failed_subs.is_empty() {
                    lock.retain(|s| !failed_subs.contains(&s.tokens.sub));
                    info!(
                        "Removed {} session(s) with expired tokens",
                        failed_subs.len()
                    );
                }

                if let Err(e) = credentials::save_sessions(&lock, &refreshed_subs) {
                    error!("Failed to save refreshed sessions: {e}");
                }
            }
            Err(e) => {
                error!("Sessions mutex poisoned during refresh write-back: {e}");
            }
        }

        // Clean up keyring tokens for removed sessions (best-effort)
        for sub in &failed_subs {
            if let Err(e) = keyring_store::delete_tokens(sub) {
                warn!("Failed to clean up keyring tokens for {sub}: {e}");
            }
        }

        // Tell the frontend to re-fetch sessions
        let _ = app.emit("auth-success", ());
    }

    // Notify the frontend about any sessions that failed to refresh
    for name in &refresh_failures {
        let _ = app.emit(
            "auth-error",
            format!("Session expired for '{name}' — please sign in again"),
        );
    }
}

// ---------------------------------------------------------------------------
// App entry point
// ---------------------------------------------------------------------------

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    logging::setup();

    // Initialize the OS keyring for secure token storage.
    keyring_store::init();

    // Load any previously saved sessions into memory.
    let initial_sessions = credentials::load_sessions().unwrap_or_else(|e| {
        error!("Could not load saved sessions: {e}");
        Vec::new()
    });

    tauri::Builder::default()
        .manage(AuthState {
            code_verifier: Mutex::new(None),
            sessions: Mutex::new(initial_sessions),
            launching: AtomicBool::new(false),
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
