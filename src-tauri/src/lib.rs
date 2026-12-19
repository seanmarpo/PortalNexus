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
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use tauri::{Emitter, Manager};

// ---------------------------------------------------------------------------
// App-level managed state
// ---------------------------------------------------------------------------

/// Shared state used by the auth flow and launch guard.
pub struct AuthState {
    /// Incremented each time an auth window is opened.  Background tasks of
    /// a login attempt only touch the auth window while their attempt is
    /// still the current one, so a stale task from a closed window can never
    /// navigate or close a newer one.
    pub login_attempt: AtomicU64,
    /// In-memory cache of sessions (also persisted to disk).
    pub sessions: Mutex<Vec<Session>>,
    /// Prevents concurrent game launches and JRE updates.
    pub launching: AtomicBool,
    /// Messages produced by the background startup refresh.  They are also
    /// emitted as `auth-error` events, but the frontend may not be listening
    /// yet, so it drains this buffer once it has finished initialising.
    pub startup_notices: Mutex<Vec<String>>,
    /// Serialises "mutate sessions → persist snapshot" so that saves hit the
    /// disk in the same order as the mutations they reflect.  This is an
    /// async mutex: it is held across the (blocking-thread) save, while the
    /// `sessions` std mutex is only held for the in-memory update.
    pub save_lock: tokio::sync::Mutex<()>,
}

impl AuthState {
    /// Apply `f` to the in-memory session list, then persist a snapshot.
    ///
    /// The `sessions` lock is held only while `f` runs.  Keyring and file
    /// I/O (which can block for a long time, e.g. a macOS Keychain prompt)
    /// runs on a blocking thread, so it never stalls the async runtime or
    /// other commands such as `get_sessions`.
    ///
    /// `changed_subs` lists the users whose tokens must be (re)written to
    /// the keyring.
    ///
    /// Emits `credential-storage-changed` afterwards so the UI can refresh
    /// its keyring-fallback warning.
    async fn update_sessions<R>(
        &self,
        app: &tauri::AppHandle,
        changed_subs: Vec<String>,
        f: impl FnOnce(&mut Vec<Session>) -> R,
    ) -> Result<R, String> {
        let _save_guard = self.save_lock.lock().await;
        let (result, snapshot) = {
            let mut sessions = self
                .sessions
                .lock()
                .map_err(|e| format!("Mutex poisoned: {e}"))?;
            let result = f(&mut sessions);
            (result, sessions.clone())
        };
        let saved = tauri::async_runtime::spawn_blocking(move || {
            credentials::save_sessions(&snapshot, &changed_subs)
        })
        .await
        .map_err(|e| format!("Session save task failed: {e}"));
        let _ = app.emit("credential-storage-changed", ());
        saved??;
        Ok(result)
    }
}

/// Delete a user's tokens from the keyring on a blocking thread (best-effort).
async fn delete_tokens_in_background(sub: String) {
    let result = tauri::async_runtime::spawn_blocking({
        let sub = sub.clone();
        move || keyring_store::delete_tokens(&sub)
    })
    .await;
    match result {
        Ok(Ok(())) => {}
        Ok(Err(e)) => warn!("Failed to delete keyring tokens for {sub}: {e}"),
        Err(e) => warn!("Keyring delete task failed for {sub}: {e}"),
    }
}

// ---------------------------------------------------------------------------
// Frontend-safe session view (no sensitive tokens)
// ---------------------------------------------------------------------------

/// A session as seen by the frontend — contains only what the UI needs.
/// Credentials (the OAuth tokens *and* the game `session_id`, which is what
/// RuneLite logs in with) are deliberately excluded so they are never
/// exposed to the WebView; the backend looks them up by `sub` instead.
#[derive(Debug, Clone, Serialize)]
struct FrontendSession {
    /// Unique user identifier (the JWT `sub` claim).
    pub sub: String,
    /// User profile information.
    pub user: auth::User,
    /// Game accounts linked to this user.
    pub accounts: Vec<auth::Account>,
}

impl FrontendSession {
    fn from_session(session: &Session) -> Self {
        Self {
            sub: session.tokens.sub.clone(),
            user: session.user.clone(),
            accounts: session.accounts.clone(),
        }
    }
}

// ---------------------------------------------------------------------------
// Tauri commands
// ---------------------------------------------------------------------------

/// Whether `attempt` is still the current login attempt.
fn is_current_attempt(handle: &tauri::AppHandle, attempt: u64) -> bool {
    handle
        .state::<AuthState>()
        .login_attempt
        .load(Ordering::SeqCst)
        == attempt
}

/// Emit an auth error to the frontend and close the auth window — but only
/// if `attempt` is still the current login attempt, so a stale task from a
/// closed window never closes a newer one or shows a misleading error.
fn auth_fail(handle: &tauri::AppHandle, attempt: u64, msg: impl Into<String>) {
    if !is_current_attempt(handle, attempt) {
        warn!(
            "Ignoring failure from a superseded login attempt: {}",
            msg.into()
        );
        return;
    }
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

    // 1. Generate PKCE pair + state.  All per-attempt secrets live in this
    //    attempt's `LoginState`, captured only by this window's closure.
    let verifier = auth::generate_code_verifier();
    let challenge = auth::code_challenge(&verifier);
    let expected_state = auth::random_state();
    let login_state: Arc<Mutex<LoginState>> = LoginState::new(verifier);
    let attempt = app
        .state::<AuthState>()
        .login_attempt
        .fetch_add(1, Ordering::SeqCst)
        + 1;

    // 2. Build auth URL
    let url = auth::build_auth_url(&challenge, &expected_state);
    info!("Opening auth window (attempt {attempt})");

    let app_handle = app.clone();

    let window = tauri::WebviewWindowBuilder::new(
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
        if url_str.starts_with(jagex_env::REDIRECT) {
            info!("[auth step 1] Intercepted login redirect");
            let parsed = nav_url;

            // Surface an explicit OAuth error (e.g. user cancelled) if present.
            if let Some((_, err)) = parsed.query_pairs().find(|(k, _)| k == "error") {
                let desc = parsed
                    .query_pairs()
                    .find(|(k, _)| k == "error_description")
                    .map(|(_, v)| v.to_string())
                    .unwrap_or_else(|| err.to_string());
                error!("[auth step 1] Authorization server returned error: {err} ({desc})");
                auth_fail(&app_handle, attempt, format!("Login failed: {desc}"));
                return false;
            }

            // Validate the OAuth `state` to make sure this redirect belongs
            // to the request we started (CSRF protection).
            let returned_state = parsed
                .query_pairs()
                .find(|(k, _)| k == "state")
                .map(|(_, v)| v.to_string());
            if returned_state.as_deref() != Some(expected_state.as_str()) {
                error!("[auth step 1] OAuth state mismatch in login redirect");
                auth_fail(
                    &app_handle,
                    attempt,
                    "Login failed due to a session mismatch. Please try again.",
                );
                return false;
            }

            let Some(code) = parsed
                .query_pairs()
                .find(|(k, _)| k == "code")
                .map(|(_, v)| v.to_string())
            else {
                error!("[auth step 1] No auth code in redirect URL");
                auth_fail(&app_handle, attempt, "Login failed: no auth code received");
                return false;
            };

            // Take the verifier: a code can only be exchanged once, so a
            // repeated redirect is ignored.
            let verifier = match login_state.lock() {
                Ok(mut ls) => ls.code_verifier.take(),
                Err(e) => {
                    error!("[auth step 1] Login state mutex poisoned: {e}");
                    auth_fail(&app_handle, attempt, format!("Internal error: {e}"));
                    return false;
                }
            };
            let Some(verifier) = verifier else {
                warn!("[auth step 1] Login redirect seen again — ignoring");
                return false;
            };

            let handle = app_handle.clone();
            let ls = Arc::clone(&login_state);

            // Exchange the code for tokens, then navigate to consent
            tauri::async_runtime::spawn(async move {
                let tokens = match auth::exchange_code(&code, &verifier).await {
                    Ok(tokens) => tokens,
                    Err(e) => {
                        error!("[auth step 1] Token exchange failed: {e}");
                        auth_fail(&handle, attempt, e);
                        return;
                    }
                };
                info!("[auth step 1] Token exchange succeeded for sub={}", tokens.sub);

                let nonce = uuid_v4();
                let consent_url = auth::build_consent_url(&tokens.id_token, &nonce);

                // Store tokens + nonce for step 2
                match ls.lock() {
                    Ok(mut state) => {
                        state.tokens = Some(tokens);
                        state.nonce = Some(nonce);
                    }
                    Err(e) => {
                        error!("[auth step 1] Login state mutex poisoned: {e}");
                        auth_fail(&handle, attempt, format!("Internal error: {e}"));
                        return;
                    }
                }

                // The window may have been closed (and possibly reopened for
                // a new attempt) while the exchange was in flight.
                if !is_current_attempt(&handle, attempt) {
                    warn!("[auth step 1] Login attempt {attempt} was superseded — not continuing");
                    return;
                }
                let Some(w) = handle.get_webview_window("auth") else {
                    info!("[auth step 1] Auth window was closed — login abandoned");
                    return;
                };
                info!("[auth step 2] Navigating to consent URL");
                match consent_url.parse::<tauri::Url>() {
                    Ok(url) => {
                        let _ = w.navigate(url);
                    }
                    Err(e) => {
                        error!("[auth step 2] Failed to parse consent URL: {e}");
                        auth_fail(&handle, attempt, format!("Internal error: {e}"));
                    }
                }
            });

            return false; // block the redirect
        }

        // ── Step 2: intercept the consent redirect to localhost ───────
        // Compare the parsed scheme + host exactly so look-alike hosts such
        // as `http://localhost.example.com` are not treated as the redirect.
        if nav_url.scheme() == "http" && nav_url.host_str() == Some("localhost") {
            info!("[auth step 2] Intercepted consent redirect");

            // The consent response uses response_type "id_token code"
            // which puts parameters in the URL fragment: #id_token=…&code=…
            // Query params are checked as a fallback.
            let fragment = nav_url.fragment().unwrap_or("");
            let consent_id_token = url::form_urlencoded::parse(fragment.as_bytes())
                .find(|(k, _)| k == "id_token")
                .or_else(|| nav_url.query_pairs().find(|(k, _)| k == "id_token"))
                .map(|(_, v)| v.into_owned());

            let Some(consent_id_token) = consent_id_token else {
                // Fail fast: a WebView that strips fragments would break
                // every login, so surface it rather than papering over it.
                error!("[auth step 2] No id_token in consent redirect (fragment may have been stripped by WebView)");
                auth_fail(&app_handle, attempt, "Login failed: consent token not received. Please try again.");
                return false;
            };

            // Take tokens + nonce so the login can only complete once even
            // if the redirect is seen twice.
            let (tokens, nonce) = match login_state.lock() {
                Ok(mut ls) => (ls.tokens.take(), ls.nonce.take()),
                Err(e) => {
                    error!("[auth step 2] Login state mutex poisoned: {e}");
                    auth_fail(&app_handle, attempt, format!("Internal error: {e}"));
                    return false;
                }
            };

            let (Some(tokens), Some(nonce)) = (tokens, nonce) else {
                error!("[auth step 2] Consent redirect without completed step 1 (or seen twice)");
                auth_fail(&app_handle, attempt, "Login failed: missing authentication tokens");
                return false;
            };

            if let Err(e) = auth::validate_id_token_nonce(&consent_id_token, &nonce) {
                error!("[auth step 2] Nonce validation failed: {e}");
                auth_fail(&app_handle, attempt, e);
                return false;
            }

            let handle = app_handle.clone();

            // Complete the login with the consent id_token
            tauri::async_runtime::spawn(async move {
                match auth::complete_login_with_consent(tokens, &consent_id_token).await {
                    Ok(session) => {
                        info!("Login succeeded for user {}", session.user.display_name);

                        // Save even if the attempt was superseded: the login
                        // itself is valid and the user completed it.
                        let new_sub = session.tokens.sub.clone();
                        let auth_state = handle.state::<AuthState>();
                        let saved = auth_state
                            .update_sessions(&handle, vec![new_sub.clone()], |sessions| {
                                sessions.retain(|s| s.tokens.sub != new_sub);
                                sessions.push(session);
                            })
                            .await;
                        if let Err(e) = saved {
                            error!("Failed to save session: {e}");
                        }

                        let _ = handle.emit("auth-success", ());

                        if is_current_attempt(&handle, attempt) {
                            if let Some(w) = handle.get_webview_window("auth") {
                                let _ = w.close();
                            }
                        }
                    }
                    Err(e) => {
                        error!("Login failed: {e}");
                        auth_fail(&handle, attempt, e);
                    }
                }
            });

            return false; // block the redirect
        }

        // Only let the login window load web content.  Anything else
        // (plain http, file:, custom schemes that hand off to other apps)
        // is refused.  `about:`/`data:`/`blob:` are allowed because this
        // handler also sees iframe navigations (e.g. captcha widgets).
        // Only the scheme is logged: the URL may carry auth parameters.
        match nav_url.scheme() {
            "https" | "about" | "data" | "blob" => true,
            other => {
                warn!("[auth] Blocked navigation to a '{other}:' URL in the login window");
                false
            }
        }
    })
    .build()
    .map_err(|e| format!("Failed to create auth window: {e}"))?;

    // Tell the frontend when the user closes the window themselves, so it
    // doesn't keep showing "Opening login…".  (After a success or failure
    // the frontend has already received `auth-success` / `auth-error`.)
    let handle = app.clone();
    window.on_window_event(move |event| {
        if matches!(event, tauri::WindowEvent::Destroyed) && is_current_attempt(&handle, attempt) {
            let _ = handle.emit("auth-window-closed", ());
        }
    });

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

/// Return (and clear) any notices produced by the startup token refresh.
#[tauri::command]
async fn take_startup_notices(state: tauri::State<'_, AuthState>) -> Result<Vec<String>, String> {
    let mut notices = state
        .startup_notices
        .lock()
        .map_err(|e| format!("Mutex poisoned: {e}"))?;
    Ok(std::mem::take(&mut *notices))
}

/// Remove a session by its `sub` (unique user id).
#[tauri::command]
async fn logout(
    app: tauri::AppHandle,
    sub: String,
    state: tauri::State<'_, AuthState>,
) -> Result<(), String> {
    {
        let sessions = state
            .sessions
            .lock()
            .map_err(|e| format!("Mutex poisoned: {e}"))?;
        if !sessions.iter().any(|s| s.tokens.sub == sub) {
            return Err(format!("No session found with sub={sub}"));
        }
    }
    state
        .update_sessions(&app, Vec::new(), |sessions| {
            sessions.retain(|s| s.tokens.sub != sub);
        })
        .await?;
    // Remove tokens from keyring (best-effort — don't fail logout if keyring errors)
    delete_tokens_in_background(sub.clone()).await;
    info!("Logged out user {sub}");
    Ok(())
}

/// RAII guard that resets the `launching` flag when dropped (even on panic).
struct LaunchGuard<'a>(&'a AtomicBool);

impl Drop for LaunchGuard<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::SeqCst);
    }
}

/// Download (if necessary) and launch RuneLite as `character_id` of the
/// signed-in user `sub`.
///
/// The session ID and character display name are looked up here rather than
/// accepted from the frontend, so the WebView never handles the session ID
/// and can only launch characters that belong to a signed-in account.
///
/// Guarded by an `AtomicBool` to prevent concurrent launches from rapid
/// clicks — the frontend disables the button, but this is the definitive
/// check on the backend side.
#[tauri::command]
async fn launch_runelite(
    app: tauri::AppHandle,
    sub: String,
    character_id: String,
    safe_mode: Option<bool>,
    state: tauri::State<'_, AuthState>,
) -> Result<String, String> {
    let safe_mode = safe_mode.unwrap_or(false);
    // Atomically set launching=true; if it was already true, reject.
    if state
        .launching
        .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
        .is_err()
    {
        return Err("A launch is already in progress".to_string());
    }
    // Guard resets launching=false when dropped, even on panic.
    let _guard = LaunchGuard(&state.launching);

    // Fail fast on an unknown account/character before touching the network.
    let initial_session_id = lookup_launch_target(&state, &sub, &character_id)?.0;

    // Pre-launch: ensure the session's tokens are still valid.
    // If the user left the launcher open and tokens expired, this
    // refreshes them before we hand a stale session to RuneLite.
    ensure_session_valid(&app, &initial_session_id, &state).await?;

    // Pre-launch: ensure the *game* session ID is still accepted.  This is
    // separate from the OAuth tokens — a token refresh never renews it, and
    // RuneLite fails with "Login authentication error ... 401" if it has
    // expired.  Renews it in place when needed.
    ensure_game_session_valid(&app, &sub, &state).await?;

    // Re-read: the session ID (and the account list) may have been renewed.
    let (session_id, display_name) = lookup_launch_target(&state, &sub, &character_id)?;

    game_manager::launch_runelite(&app, &session_id, &character_id, &display_name, safe_mode).await
}

/// Look up the game session ID for `sub` and the display name of
/// `character_id`, which must be linked to that account.
fn lookup_launch_target(
    state: &AuthState,
    sub: &str,
    character_id: &str,
) -> Result<(String, String), String> {
    let sessions = state
        .sessions
        .lock()
        .map_err(|e| format!("Mutex poisoned: {e}"))?;
    let session = sessions
        .iter()
        .find(|s| s.tokens.sub == sub)
        .ok_or_else(|| "Session not found \u{2014} please sign in again".to_string())?;
    let character = session
        .accounts
        .iter()
        .find(|a| a.account_id == character_id)
        .ok_or_else(|| "That character is not linked to this account".to_string())?;
    Ok((session.session_id.clone(), character.display_name.clone()))
}

/// Label of the window used to renew an expired game session.
const RENEW_WINDOW: &str = "renew-session";

/// How long the renewal window stays hidden waiting for Jagex to complete
/// the consent step on its own (it does when the WebView still holds a
/// Jagex login cookie) before it is shown so the user can sign in.
const SILENT_RENEW_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(15);

/// How long to wait for the user to sign in once the window is shown.
const INTERACTIVE_RENEW_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(300);

/// Make sure the game session ID for `sub` is still accepted by Jagex, and
/// obtain a new one if it has expired.
///
/// A network failure while checking is not treated as expiry: the launch
/// goes ahead with the existing session ID.
async fn ensure_game_session_valid(
    app: &tauri::AppHandle,
    sub: &str,
    state: &AuthState,
) -> Result<(), String> {
    let (old_session_id, tokens, user_display_name, old_accounts) = {
        let sessions = state
            .sessions
            .lock()
            .map_err(|e| format!("Mutex poisoned: {e}"))?;
        let session = sessions
            .iter()
            .find(|s| s.tokens.sub == sub)
            .ok_or_else(|| "Session not found \u{2014} please sign in again".to_string())?;
        (
            session.session_id.clone(),
            session.tokens.clone(),
            session.user.display_name.clone(),
            session
                .accounts
                .iter()
                .map(|a| a.account_id.clone())
                .collect::<Vec<_>>(),
        )
    };

    match auth::check_game_session(&old_session_id).await {
        Ok(_) => return Ok(()),
        Err(auth::AccountsError::Other(e)) => {
            warn!(
                "Pre-launch: could not verify game session for '{user_display_name}': {e} \u{2014} launching with existing session"
            );
            return Ok(());
        }
        Err(auth::AccountsError::SessionExpired(e)) => {
            info!("Pre-launch: game session for '{user_display_name}' has expired ({e}), renewing\u{2026}");
        }
    }

    let _ = app.emit("launch-status", "Renewing game session\u{2026}");

    // Each id_token can be exchanged for a game session only once (HTTP 409
    // ID_TOKEN_ALREADY_USED), so get a fresh one with a token refresh.  The
    // refreshed tokens are persisted immediately: the server may rotate the
    // refresh token, and losing the new one would sign the user out.
    let old_id_token = tokens.id_token.clone();
    let tokens = match auth::refresh_tokens(&tokens).await {
        Ok(new_tokens) => {
            let to_store = new_tokens.clone();
            state
                .update_sessions(app, vec![sub.to_string()], |sessions| {
                    if let Some(session) = sessions
                        .iter_mut()
                        .find(|s| s.tokens.sub == sub && s.session_id == old_session_id)
                    {
                        session.tokens = to_store;
                    }
                })
                .await?;
            new_tokens
        }
        Err(e) => {
            warn!(
                "Token refresh before game session renewal for '{user_display_name}' failed: {e}"
            );
            tokens
        }
    };

    // 1. Exchange the fresh launcher id_token for a new game session.  This
    //    needs no browser and no Jagex login cookie.
    // 2. Fall back to re-running the consent step in a WebView (silent if
    //    the Jagex login cookie is still alive, otherwise the user signs in).
    let direct = if tokens.id_token == old_id_token {
        Err("no fresh id_token available".to_string())
    } else {
        renew_with_launcher_token(&tokens).await
    };
    let (new_session_id, new_accounts) = match direct {
        Ok(renewed) => {
            info!("Game session for '{user_display_name}' renewed from the launcher id_token");
            renewed
        }
        Err(e) => {
            warn!(
                "Renewing game session for '{user_display_name}' from the launcher id_token failed: {e} \u{2014} falling back to the consent step"
            );
            renew_with_consent(app, &tokens, &user_display_name).await?
        }
    };

    // The renewal window may have been completed by signing in to a
    // different Jagex account.  Make sure the new session belongs to the
    // same user by checking that it still owns the same characters.
    let same_user = (old_accounts.is_empty() && new_accounts.is_empty())
        || new_accounts
            .iter()
            .any(|a| old_accounts.contains(&a.account_id));
    if !same_user {
        error!("Renewed game session for '{user_display_name}' belongs to a different account \u{2014} discarding");
        return Err(format!(
            "The account signed in to does not match '{user_display_name}' \u{2014} please sign in again"
        ));
    }

    info!(
        "Game session renewed for '{user_display_name}' ({} character(s))",
        new_accounts.len()
    );

    // Match on the old session ID too, so a concurrent full re-login (which
    // already has its own fresh session) is not overwritten.
    state
        .update_sessions(app, Vec::new(), |sessions| {
            if let Some(session) = sessions
                .iter_mut()
                .find(|s| s.tokens.sub == sub && s.session_id == old_session_id)
            {
                session.session_id = new_session_id;
                session.accounts = new_accounts;
            }
        })
        .await?;
    let _ = app.emit("sessions-changed", ());
    Ok(())
}

/// Obtain a new game session by posting the launcher's own `id_token` to
/// the game-session API, and fetch its accounts to confirm it is usable.
/// The `id_token` must not have been exchanged before (each one is
/// single-use), so pass freshly refreshed tokens.
async fn renew_with_launcher_token(
    tokens: &auth::AuthTokens,
) -> Result<(String, Vec<auth::Account>), String> {
    let session_id = auth::get_session_id(&tokens.id_token).await?;
    let accounts = auth::check_game_session(&session_id)
        .await
        .map_err(|e| e.to_string())?;
    Ok((session_id, accounts))
}

/// Obtain a new game session through the consent step (see
/// [`obtain_consent_id_token`]).
async fn renew_with_consent(
    app: &tauri::AppHandle,
    tokens: &auth::AuthTokens,
    user_display_name: &str,
) -> Result<(String, Vec<auth::Account>), String> {
    let expired_msg = |e: String| {
        format!(
            "Game session expired for '{user_display_name}' \u{2014} please sign in again ({e})"
        )
    };
    let consent_id_token = obtain_consent_id_token(app, &tokens.id_token, user_display_name)
        .await
        .map_err(|e| {
            error!("Game session renewal for '{user_display_name}' failed: {e}");
            expired_msg(e)
        })?;
    let session_id = auth::get_session_id(&consent_id_token)
        .await
        .map_err(expired_msg)?;
    let accounts = auth::check_game_session(&session_id)
        .await
        .map_err(|e| expired_msg(e.to_string()))?;
    Ok((session_id, accounts))
}

/// Re-run step 2 of the login flow (the consent request) to obtain a fresh
/// consent `id_token`, which the game-session API exchanges for a new
/// session ID.
///
/// The consent page is loaded in a hidden window first: if the WebView still
/// holds a Jagex login cookie, Jagex redirects straight back with the token
/// and the user sees nothing.  Otherwise the window is shown so the user can
/// sign in.  Closing the window cancels the renewal.
async fn obtain_consent_id_token(
    app: &tauri::AppHandle,
    id_token_hint: &str,
    user_display_name: &str,
) -> Result<String, String> {
    if let Some(existing) = app.get_webview_window(RENEW_WINDOW) {
        let _ = existing.close();
    }

    let nonce = uuid_v4();
    let consent_url = auth::build_consent_url(id_token_hint, &nonce)
        .parse::<tauri::Url>()
        .map_err(|e| format!("Invalid consent URL: {e}"))?;

    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<Result<String, String>>();
    let nav_tx = tx.clone();

    let window = tauri::WebviewWindowBuilder::new(
        app,
        RENEW_WINDOW,
        tauri::WebviewUrl::External(consent_url),
    )
    .title(format!(
        "Sign in to Jagex \u{2014} renew session for {user_display_name}"
    ))
    .inner_size(500.0, 700.0)
    .center()
    .visible(false)
    .on_navigation(move |nav_url| {
        if nav_url.scheme() == "http" && nav_url.host_str() == Some("localhost") {
            info!("[session renewal] Intercepted consent redirect");
            let fragment = nav_url.fragment().unwrap_or("");
            let param = |name: &str| {
                url::form_urlencoded::parse(fragment.as_bytes())
                    .find(|(k, _)| k == name)
                    .or_else(|| nav_url.query_pairs().find(|(k, _)| k == name))
                    .map(|(_, v)| v.into_owned())
            };
            let result = match param("id_token") {
                Some(token) => Ok(token),
                None => {
                    let err = param("error_description")
                        .or_else(|| param("error"))
                        .unwrap_or_else(|| "consent token not received".to_string());
                    Err(err)
                }
            };
            let _ = nav_tx.send(result);
            return false;
        }
        // The step-1 redirect should never occur here; block it regardless.
        if nav_url.as_str().starts_with(jagex_env::REDIRECT) {
            return false;
        }
        matches!(nav_url.scheme(), "https" | "about" | "data" | "blob")
    })
    .build()
    .map_err(|e| format!("Failed to create session renewal window: {e}"))?;

    window.on_window_event(move |event| {
        if matches!(event, tauri::WindowEvent::Destroyed) {
            let _ = tx.send(Err("sign-in window was closed".to_string()));
        }
    });

    let result = match tokio::time::timeout(SILENT_RENEW_TIMEOUT, rx.recv()).await {
        Ok(r) => r,
        Err(_) => {
            info!("[session renewal] Jagex needs the user to sign in \u{2014} showing window");
            let _ = app.emit(
                "launch-status",
                "Game session expired \u{2014} please sign in to continue\u{2026}",
            );
            let _ = window.show();
            let _ = window.set_focus();
            tokio::time::timeout(INTERACTIVE_RENEW_TIMEOUT, rx.recv())
                .await
                .unwrap_or_else(|_| Some(Err("timed out waiting for sign-in".to_string())))
        }
    };
    let _ = window.close();

    let consent_id_token =
        result.unwrap_or_else(|| Err("sign-in window was closed".to_string()))?;
    auth::validate_id_token_nonce(&consent_id_token, &nonce)?;
    Ok(consent_id_token)
}

/// Ensure a session's tokens are still valid before launching.
///
/// If tokens are expired or within 60 s of expiry, attempt a refresh
/// using the stored `refresh_token`.  On success the in-memory session
/// and persisted credentials are updated.  On failure the dead session
/// is removed and the user is told to sign in again.
///
/// Note: a token refresh cannot produce a *new* `session_id` — that
/// is handled separately by `ensure_game_session_valid`.
async fn ensure_session_valid(
    app: &tauri::AppHandle,
    session_id: &str,
    state: &AuthState,
) -> Result<(), String> {
    let now = auth::now_millis();
    let threshold_ms: u64 = 60 * 1000; // refresh if < 60 s remaining

    // Check if the session exists and whether its tokens need refreshing.
    // Hold the mutex only long enough to read — not across the async call.
    let refresh_info: Option<(auth::AuthTokens, String)> = {
        let sessions = state
            .sessions
            .lock()
            .map_err(|e| format!("Mutex poisoned: {e}"))?;
        let session = sessions
            .iter()
            .find(|s| s.session_id == session_id)
            .ok_or_else(|| "Session not found \u{2014} please sign in again".to_string())?;

        if session.tokens.expiry <= now + threshold_ms {
            Some((session.tokens.clone(), session.user.display_name.clone()))
        } else {
            None // tokens still valid
        }
    };

    // Fast path: tokens are still valid — nothing to do.
    let (old_tokens, user_display_name) = match refresh_info {
        Some(info) => info,
        None => return Ok(()),
    };

    info!(
        "Pre-launch: tokens for '{user_display_name}' are expired or expiring, attempting refresh\u{2026}"
    );
    let _ = app.emit("launch-status", "Refreshing session\u{2026}");

    let sub = old_tokens.sub.clone();
    match auth::refresh_tokens(&old_tokens).await {
        Ok(new_tokens) => {
            info!(
                "Pre-launch token refresh succeeded for '{user_display_name}' (new expiry in {}s)",
                new_tokens.expiry.saturating_sub(auth::now_millis()) / 1000
            );
            state
                .update_sessions(app, vec![sub], |sessions| {
                    if let Some(session) = sessions.iter_mut().find(|s| s.session_id == session_id)
                    {
                        session.tokens = new_tokens;
                    }
                })
                .await
        }
        Err(auth::RefreshError::Transient(e)) => {
            // Network/server hiccup — keep the session.  RuneLite only needs
            // the game session_id, which may well still be valid, so let the
            // launch proceed rather than blocking the user.
            warn!(
                "Pre-launch token refresh for '{user_display_name}' failed transiently: {e} \u{2014} launching with existing session"
            );
            Ok(())
        }
        Err(auth::RefreshError::Rejected(e)) => {
            error!("Pre-launch token refresh rejected for '{user_display_name}': {e}");

            // Remove the dead session from state and disk.  Match on
            // session_id too so a concurrent re-login is not removed.
            let removed = state
                .update_sessions(app, Vec::new(), |sessions| {
                    sessions.retain(|s| !(s.tokens.sub == sub && s.session_id == session_id));
                })
                .await;
            if let Err(save_err) = removed {
                error!("Failed to save sessions after removing expired session: {save_err}");
            }

            // Clean up keyring tokens (best-effort) unless the user has
            // already signed in again with a fresh session.
            let still_present = state
                .sessions
                .lock()
                .map(|s| s.iter().any(|s| s.tokens.sub == sub))
                .unwrap_or(true);
            if !still_present {
                delete_tokens_in_background(sub.clone()).await;
            }

            // Tell the frontend to re-fetch sessions so the dead one
            // disappears from the UI and Play is disabled.
            let _ = app.emit("sessions-changed", ());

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
///
/// Shares the launch guard so an update can't swap the JRE out from under
/// a RuneLite launch (and vice versa).
#[tauri::command]
async fn update_jre(
    app: tauri::AppHandle,
    state: tauri::State<'_, AuthState>,
) -> Result<String, String> {
    if state
        .launching
        .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
        .is_err()
    {
        return Err("Can't update Java while a launch is in progress".to_string());
    }
    let _guard = LaunchGuard(&state.launching);
    game_manager::update_jre(&app).await
}

/// App version and install state for the Settings panel.
#[derive(Debug, Serialize)]
struct AppInfo {
    version: String,
    #[serde(flatten)]
    maintenance: game_manager::MaintenanceInfo,
}

/// Report the app version and what RuneLite/Java installs are in use.
#[tauri::command]
async fn get_app_info(app: tauri::AppHandle) -> Result<AppInfo, String> {
    Ok(AppInfo {
        version: app.package_info().version.to_string(),
        maintenance: game_manager::maintenance_info()?,
    })
}

/// Redownload RuneLite and clear its downloaded client files.
///
/// Shares the launch guard so it can't run during a launch or Java update.
#[tauri::command]
async fn reinstall_runelite(
    app: tauri::AppHandle,
    state: tauri::State<'_, AuthState>,
) -> Result<(), String> {
    if state
        .launching
        .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
        .is_err()
    {
        return Err("Can't reinstall RuneLite while a launch or update is in progress".to_string());
    }
    let _guard = LaunchGuard(&state.launching);
    game_manager::reinstall_runelite(&app).await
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
// Credential storage status
// ---------------------------------------------------------------------------

/// An account whose tokens are not safely in the OS keyring.
#[derive(Debug, Serialize)]
struct StorageIssue {
    display_name: String,
    reason: String,
}

/// Where credentials are stored, so the UI can warn about keyring fallbacks.
#[derive(Debug, Serialize)]
struct CredentialStorageStatus {
    /// Accounts whose tokens are stored unencrypted in `credentials.json`.
    in_file: Vec<StorageIssue>,
    /// Saved accounts that are unusable because their tokens could not be
    /// read from the keyring (locked, access denied…).
    unreadable: Vec<StorageIssue>,
    /// What the user can do about it on this OS.
    hint: String,
    /// Path of the credentials file.
    credentials_path: String,
}

fn credential_storage_status(state: &AuthState) -> Result<CredentialStorageStatus, String> {
    let report = credentials::storage_report();
    let sessions = state
        .sessions
        .lock()
        .map_err(|e| format!("Mutex poisoned: {e}"))?;
    let name_of = |sub: &str| {
        sessions
            .iter()
            .find(|s| s.tokens.sub == sub)
            .map(|s| s.user.display_name.clone())
    };
    Ok(CredentialStorageStatus {
        in_file: report
            .in_file
            .into_iter()
            .filter_map(|(sub, reason)| {
                name_of(&sub).map(|display_name| StorageIssue {
                    display_name,
                    reason,
                })
            })
            .collect(),
        unreadable: report
            .unreadable
            .into_iter()
            .map(|(display_name, reason)| StorageIssue {
                display_name,
                reason,
            })
            .collect(),
        hint: keyring_store::platform_hint().to_string(),
        credentials_path: credentials::credentials_path()
            .map(|p| p.display().to_string())
            .unwrap_or_default(),
    })
}

/// Report whether any credentials are stored outside the OS keyring.
#[tauri::command]
async fn get_credential_storage_status(
    state: tauri::State<'_, AuthState>,
) -> Result<CredentialStorageStatus, String> {
    credential_storage_status(&state)
}

/// Retry the OS keyring: re-read accounts whose tokens could not be read at
/// startup, and move any file-stored tokens into the keyring.
#[tauri::command]
async fn retry_secure_storage(
    app: tauri::AppHandle,
    state: tauri::State<'_, AuthState>,
) -> Result<CredentialStorageStatus, String> {
    info!("User requested a keyring retry");
    let recovered = tauri::async_runtime::spawn_blocking(credentials::retry_preserved)
        .await
        .map_err(|e| format!("Keyring retry task failed: {e}"))?;
    let recovered_any = !recovered.is_empty();

    // Saving retries the keyring for every session whose tokens are not in
    // it yet; recovered sessions are added unless the user has signed in to
    // the same account again in the meantime.
    state
        .update_sessions(&app, Vec::new(), |sessions| {
            for session in recovered {
                if !sessions.iter().any(|s| s.tokens.sub == session.tokens.sub) {
                    sessions.push(session);
                }
            }
        })
        .await?;

    if recovered_any {
        let _ = app.emit("sessions-changed", ());
    }
    credential_storage_status(&state)
}

// ---------------------------------------------------------------------------
// URL opening
// ---------------------------------------------------------------------------

/// Hosts (and their subdomains) `open_url` may open.  The UI only opens
/// news articles, so anything else is refused: if the webview were ever
/// compromised, this keeps `open_url` from being used to send data to an
/// arbitrary site.
const OPEN_URL_ALLOWED_HOSTS: &[&str] = &["runescape.com", "jagex.com"];

/// Validate a URL for `open_url`: HTTPS, no credentials, allowed host.
/// Returns the normalised URL string to hand to the OS.
fn validate_open_url(raw: &str) -> Result<String, String> {
    let url = url::Url::parse(raw).map_err(|_| "Invalid URL".to_string())?;
    if url.scheme() != "https" {
        return Err("Only HTTPS URLs are supported".into());
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err("URLs with credentials are not supported".into());
    }
    let host = match url.host() {
        Some(url::Host::Domain(h)) => h.to_ascii_lowercase(),
        _ => return Err("URL host is not allowed".into()),
    };
    let allowed = OPEN_URL_ALLOWED_HOSTS
        .iter()
        .any(|a| host == *a || host.ends_with(&format!(".{a}")));
    if !allowed {
        warn!("Refusing to open URL with disallowed host: {host}");
        return Err("URL host is not allowed".into());
    }
    Ok(url.into())
}

/// Open an allow-listed HTTPS URL in the user's default browser.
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
    let url = validate_open_url(&url)?;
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

        // When running inside an AppImage, restore the pre-AppImage
        // environment so system tools load the correct libraries.
        crate::paths::strip_appimage_env(&mut command);

        match command.spawn() {
            Ok(child) => {
                // Reap in a background thread so we don't leak a zombie.
                std::thread::spawn(move || {
                    let _ = child.wait_with_output();
                });
                return Ok(());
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
    type RefreshTask = (
        usize,
        String,
        tauri::async_runtime::JoinHandle<Result<auth::AuthTokens, auth::RefreshError>>,
    );
    let mut refresh_tasks: Vec<RefreshTask> = Vec::new();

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

        let old_tokens = session.tokens.clone();
        let display_name = session.user.display_name.clone();
        let handle =
            tauri::async_runtime::spawn(async move { auth::refresh_tokens(&old_tokens).await });
        refresh_tasks.push((idx, display_name, handle));
    }

    if refresh_tasks.is_empty() {
        return;
    }

    // Await all refresh results
    let mut refreshed_subs: Vec<String> = Vec::new();
    let mut refresh_failures: Vec<String> = Vec::new();
    let mut failed_sessions: Vec<(String, String)> = Vec::new(); // (sub, session_id)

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
            Ok(Err(auth::RefreshError::Rejected(e))) => {
                warn!("Token refresh rejected for '{display_name}': {e} — removing session");
                failed_sessions.push((
                    updated_sessions[idx].tokens.sub.clone(),
                    updated_sessions[idx].session_id.clone(),
                ));
                refresh_failures.push(display_name);
            }
            Ok(Err(auth::RefreshError::Transient(e))) => {
                // Offline / server error — keep the session and retry next time.
                warn!(
                    "Token refresh for '{display_name}' failed transiently: {e} — keeping session"
                );
            }
            Err(e) => {
                // A panicked task says nothing about the token's validity.
                error!("Token refresh task panicked for '{display_name}': {e} — keeping session");
            }
        }
    }

    if !refreshed_subs.is_empty() || !failed_sessions.is_empty() {
        let state = app.state::<AuthState>();
        // Merge into the *live* list rather than overwriting it, so sessions
        // added or replaced concurrently (e.g. a new login) are preserved.
        // Everything is matched on sub AND session_id so a concurrent
        // re-login of the same account is never touched.
        let saved = state
            .update_sessions(&app, refreshed_subs.clone(), |live| {
                for updated in &updated_sessions {
                    if !refreshed_subs.contains(&updated.tokens.sub) {
                        continue;
                    }
                    if let Some(existing) = live.iter_mut().find(|s| {
                        s.tokens.sub == updated.tokens.sub && s.session_id == updated.session_id
                    }) {
                        existing.tokens = updated.tokens.clone();
                    }
                }
                live.retain(|s| {
                    !failed_sessions
                        .iter()
                        .any(|(sub, sid)| s.tokens.sub == *sub && s.session_id == *sid)
                });
            })
            .await;
        match saved {
            Ok(()) if !failed_sessions.is_empty() => info!(
                "Removed {} session(s) with expired tokens",
                failed_sessions.len()
            ),
            Ok(()) => {}
            Err(e) => error!("Failed to save refreshed sessions: {e}"),
        }

        // Clean up keyring tokens for removed sessions (best-effort), unless
        // the user has already signed in again with a fresh session.
        for (sub, _) in &failed_sessions {
            let still_present = state
                .sessions
                .lock()
                .map(|s| s.iter().any(|s| s.tokens.sub == *sub))
                .unwrap_or(true);
            if !still_present {
                delete_tokens_in_background(sub.clone()).await;
            }
        }

        // Tell the frontend to re-fetch sessions
        let _ = app.emit("sessions-changed", ());
    }

    // Notify the frontend about any sessions that failed to refresh.  The
    // notice is buffered as well as emitted in case the frontend has not
    // registered its listeners yet.
    for name in &refresh_failures {
        let msg = format!("Session expired for '{name}' — please sign in again");
        if let Ok(mut notices) = app.state::<AuthState>().startup_notices.lock() {
            notices.push(msg.clone());
        }
        let _ = app.emit("auth-error", msg);
    }
}

// ---------------------------------------------------------------------------
// App entry point
// ---------------------------------------------------------------------------

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    logging::setup();

    tauri::Builder::default()
        // Must be the first plugin.  If PortalNexus is already running, the
        // new process hands off to it (which focuses its window) and exits
        // here, before `setup` touches the keyring, sessions or config.
        .plugin(tauri_plugin_single_instance::init(|app, _args, _cwd| {
            info!("Another PortalNexus instance was started \u{2014} focusing this one");
            if let Some(window) = app.get_webview_window("main") {
                let _ = window.unminimize();
                let _ = window.show();
                let _ = window.set_focus();
            }
        }))
        .setup(|app| {
            // Initialize the OS keyring for secure token storage.
            keyring_store::init();

            // Load any previously saved sessions into memory.  This may
            // migrate legacy sessions (writing to disk and the keyring), so
            // it only runs once the single-instance check has passed.
            let initial_sessions = credentials::load_sessions().unwrap_or_else(|e| {
                error!("Could not load saved sessions: {e}");
                Vec::new()
            });
            app.manage(AuthState {
                login_attempt: AtomicU64::new(0),
                sessions: Mutex::new(initial_sessions),
                launching: AtomicBool::new(false),
                startup_notices: Mutex::new(Vec::new()),
                save_lock: tokio::sync::Mutex::new(()),
            });

            // The main window has `"create": false` in tauri.conf.json and is
            // created here, so the frontend can never call a command before
            // `AuthState` is managed.
            let window_config = app
                .config()
                .app
                .windows
                .iter()
                .find(|w| w.label == "main")
                .ok_or("Main window configuration missing from tauri.conf.json")?
                .clone();
            tauri::WebviewWindowBuilder::from_config(app.handle(), &window_config)?.build()?;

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
            take_startup_notices,
            logout,
            launch_runelite,
            check_jre_update,
            update_jre,
            get_app_info,
            reinstall_runelite,
            fetch_news,
            fetch_psa,
            get_config,
            save_config,
            open_url,
            get_credential_storage_status,
            retry_secure_storage,
        ])
        .run(tauri::generate_context!())
        .expect("error while running PortalNexus")
}

#[cfg(test)]
mod tests {
    use super::validate_open_url;

    #[test]
    fn open_url_allows_only_jagex_hosts() {
        for ok in [
            "https://secure.runescape.com/m=news/some-article?oldschool=1",
            "https://runescape.com/",
            "https://www.jagex.com/en-GB",
        ] {
            assert!(validate_open_url(ok).is_ok(), "{ok}");
        }
        for bad in [
            "http://secure.runescape.com/",
            "https://evil.example/?runescape.com",
            "https://runescape.com.evil.example/",
            "https://evilrunescape.com/",
            "https://user:pw@secure.runescape.com/",
            "https://203.0.113.1/",
            "javascript:alert(1)",
            "not a url",
        ] {
            assert!(validate_open_url(bad).is_err(), "{bad}");
        }
    }
}
