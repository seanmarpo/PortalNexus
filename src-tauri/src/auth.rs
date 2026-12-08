use crate::jagex_env;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use log::{error, info};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

// ---------------------------------------------------------------------------
// Data types
// ---------------------------------------------------------------------------

/// OAuth2 tokens returned by Jagex's auth server.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuthTokens {
    pub access_token: String,
    pub id_token: String,
    pub refresh_token: String,
    /// Unique user ID extracted from the `sub` claim of the id_token JWT.
    pub sub: String,
    /// Token expiry as milliseconds since the UNIX epoch.
    pub expiry: u64,
}

/// A Jagex user's public identity.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct User {
    pub user_id: String,
    pub display_name: String,
    pub suffix: String,
}

/// A single game account linked to a Jagex user.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Account {
    pub account_id: String,
    pub display_name: String,
}

/// A complete authenticated session (user + game accounts + tokens + session id).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Session {
    pub user: User,
    pub accounts: Vec<Account>,
    pub tokens: AuthTokens,
    pub session_id: String,
}

/// A session as persisted to disk (without sensitive tokens).
/// Tokens are stored separately in the OS keyring.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StoredSession {
    pub user: User,
    pub accounts: Vec<Account>,
    /// User's unique ID, used to look up tokens in the keyring.
    pub sub: String,
    pub session_id: String,
}

impl StoredSession {
    /// Create a `StoredSession` from a full `Session`, extracting the `sub`
    /// from tokens so it can be used as the keyring lookup key.
    pub fn from_session(session: &Session) -> Self {
        Self {
            user: session.user.clone(),
            accounts: session.accounts.clone(),
            sub: session.tokens.sub.clone(),
            session_id: session.session_id.clone(),
        }
    }
}

// ---------------------------------------------------------------------------
// Login state shared between the two auth steps
// ---------------------------------------------------------------------------

/// Tracks state across the two-step auth flow (login → consent) for a
/// single login attempt (one auth window).
#[derive(Debug)]
pub struct LoginState {
    /// PKCE code_verifier for step 1; taken when the code is exchanged.
    pub code_verifier: Option<String>,
    /// Tokens obtained in step 1 (initial OAuth2 login).
    pub tokens: Option<AuthTokens>,
    /// Nonce generated for the consent request, validated in step 2.
    pub nonce: Option<String>,
}

impl LoginState {
    pub fn new(code_verifier: String) -> Arc<Mutex<Self>> {
        Arc::new(Mutex::new(Self {
            code_verifier: Some(code_verifier),
            tokens: None,
            nonce: None,
        }))
    }
}

// ---------------------------------------------------------------------------
// PKCE helpers
// ---------------------------------------------------------------------------

const PKCE_CHARSET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789";

/// Generate a random code_verifier string of 43 characters.
pub fn generate_code_verifier() -> String {
    let mut buf = [0u8; 43];
    getrandom::fill(&mut buf).expect("getrandom failed");
    buf.iter()
        .map(|b| PKCE_CHARSET[*b as usize % PKCE_CHARSET.len()] as char)
        .collect()
}

/// Compute the S256 code_challenge from a code_verifier.
pub fn code_challenge(verifier: &str) -> String {
    let hash = Sha256::digest(verifier.as_bytes());
    URL_SAFE_NO_PAD.encode(hash)
}

/// Generate a short random state value.
pub fn random_state() -> String {
    let mut buf = [0u8; 16];
    getrandom::fill(&mut buf).expect("getrandom failed");
    URL_SAFE_NO_PAD.encode(buf)
}

// ---------------------------------------------------------------------------
// Auth URL builders
// ---------------------------------------------------------------------------

/// Build the full Jagex OAuth2 authorization URL (step 1: login).
pub fn build_auth_url(challenge: &str, state: &str) -> String {
    format!(
        "{origin}/oauth2/auth?\
         auth_method=&\
         login_type=&\
         flow=launcher&\
         response_type=code&\
         client_id={client_id}&\
         redirect_uri={redirect}&\
         code_challenge={challenge}&\
         code_challenge_method=S256&\
         prompt=login&\
         scope=openid%20offline%20gamesso.token.create%20user.profile.read&\
         state={state}",
        origin = jagex_env::ORIGIN,
        client_id = jagex_env::CLIENT_ID,
        redirect = urlencoding(jagex_env::REDIRECT),
        challenge = challenge,
        state = state,
    )
}

/// Build the consent URL (step 2). Uses the id_token from step 1 as a hint,
/// and a different client_id. The response comes back to `http://localhost`
/// with `id_token` and `code` in the URL fragment.
///
/// The redirect is bound to this request by the `nonce` (checked in the
/// returned id_token); the `state` parameter is sent only because the
/// authorization server expects one.
pub fn build_consent_url(id_token_hint: &str, nonce: &str) -> String {
    let state = random_state();
    let params = url::form_urlencoded::Serializer::new(String::new())
        .append_pair("id_token_hint", id_token_hint)
        .append_pair("nonce", nonce)
        .append_pair("prompt", "consent")
        .append_pair("redirect_uri", "http://localhost")
        .append_pair("response_type", "id_token code")
        .append_pair("state", &state)
        .append_pair("client_id", jagex_env::CONSENT_CLIENT_ID)
        .append_pair("scope", "openid offline")
        .finish();
    format!("{}/oauth2/auth?{}", jagex_env::ORIGIN, params)
}

/// Minimal percent-encoding for the redirect URI.
fn urlencoding(s: &str) -> String {
    url::form_urlencoded::byte_serialize(s.as_bytes()).collect()
}

// ---------------------------------------------------------------------------
// HTTP response helper
// ---------------------------------------------------------------------------

/// Check an HTTP response status and return a sanitized error if it failed.
/// Logs the full server response body for debugging but returns only a generic
/// user-facing message.
async fn check_response(
    resp: reqwest::Response,
    context: &str,
) -> Result<reqwest::Response, String> {
    if !resp.status().is_success() {
        let status = resp.status();
        let body = resp.text().await.unwrap_or_default();
        error!("{context} failed ({status}): {body}");
        return Err(format!("{context} failed (HTTP {status})"));
    }
    Ok(resp)
}

// ---------------------------------------------------------------------------
// Token exchange
// ---------------------------------------------------------------------------

/// Raw token response from Jagex's OAuth2 /token endpoint.
///
/// `id_token`, `refresh_token` and `expires_in` are optional: OAuth2 servers
/// may omit them on a refresh-token grant (RFC 6749 §6, OIDC Core §12.2).
/// The authorization-code exchange requires the first two; a refresh falls
/// back to the previous values.
#[derive(Debug, Deserialize)]
struct TokenResponse {
    access_token: String,
    #[serde(default)]
    id_token: Option<String>,
    #[serde(default)]
    refresh_token: Option<String>,
    #[serde(default)]
    expires_in: Option<u64>,
}

/// Token lifetime assumed when the server does not send `expires_in`
/// (or sends 0), so we don't force a refresh on every launch.
const DEFAULT_TOKEN_LIFETIME_SECS: u64 = 3600;

/// Compute an absolute expiry (ms since epoch) from an `expires_in` value.
fn expiry_from(expires_in: Option<u64>) -> u64 {
    let secs = match expires_in {
        Some(s) if s > 0 => s,
        _ => DEFAULT_TOKEN_LIFETIME_SECS,
    };
    now_millis() + secs * 1000
}

/// Extract the `sub` claim from an id_token.
fn sub_from_id_token(id_token: &str) -> Result<String, String> {
    let payload = decode_jwt_payload(id_token)?;
    payload["sub"]
        .as_str()
        .map(str::to_string)
        .ok_or_else(|| "id_token JWT missing `sub` claim".to_string())
}

/// Decode the **payload** section of a JWT (no signature verification — we are
/// a first-party client talking directly to Jagex's server over TLS).
fn decode_jwt_payload(token: &str) -> Result<serde_json::Value, String> {
    let parts: Vec<&str> = token.split('.').collect();
    if parts.len() != 3 {
        return Err("id_token is not a valid JWT".into());
    }
    let payload_bytes = URL_SAFE_NO_PAD
        .decode(parts[1])
        .or_else(|_| {
            // Some JWTs use standard base64 with padding
            base64::engine::general_purpose::URL_SAFE.decode(parts[1])
        })
        .map_err(|e| format!("Failed to base64-decode JWT payload: {e}"))?;
    serde_json::from_slice(&payload_bytes).map_err(|e| format!("Failed to parse JWT JSON: {e}"))
}

pub fn now_millis() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

/// Exchange an authorization code for tokens (step 3-4 of the auth flow).
pub async fn exchange_code(code: &str, code_verifier: &str) -> Result<AuthTokens, String> {
    let params = [
        ("grant_type", "authorization_code"),
        ("client_id", jagex_env::CLIENT_ID),
        ("code", code),
        ("code_verifier", code_verifier),
        ("redirect_uri", jagex_env::REDIRECT),
    ];

    info!("Exchanging auth code for tokens…");
    let resp = crate::http::CLIENT
        .post(format!("{}/oauth2/token", jagex_env::ORIGIN))
        .form(&params)
        .send()
        .await
        .map_err(|e| format!("Token exchange request failed: {e}"))?;

    let resp = check_response(resp, "Token exchange").await?;

    let tr: TokenResponse = resp
        .json()
        .await
        .map_err(|e| format!("Failed to parse token response: {e}"))?;

    let id_token = tr.id_token.ok_or("Token response missing id_token")?;
    let refresh_token = tr
        .refresh_token
        .ok_or("Token response missing refresh_token")?;
    let sub = sub_from_id_token(&id_token)?;

    Ok(AuthTokens {
        access_token: tr.access_token,
        id_token,
        refresh_token,
        sub,
        expiry: expiry_from(tr.expires_in),
    })
}

// ---------------------------------------------------------------------------
// Refresh tokens
// ---------------------------------------------------------------------------

/// Why a token refresh failed.
///
/// Only [`RefreshError::Rejected`] means the session is dead and should be
/// removed.  Everything else (offline, DNS failure, timeout, 5xx, unexpected
/// response body) is treated as transient so a flaky network never signs the
/// user out.
#[derive(Debug)]
pub enum RefreshError {
    /// The auth server explicitly rejected the refresh token (HTTP 400/401,
    /// e.g. `invalid_grant`).  The user must sign in again.
    Rejected(String),
    /// Any other failure.  The session should be kept.
    Transient(String),
}

impl std::fmt::Display for RefreshError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            RefreshError::Rejected(m) | RefreshError::Transient(m) => f.write_str(m),
        }
    }
}

/// Refresh an expired token set.
///
/// Any field the server omits (`id_token`, `refresh_token`) is carried over
/// from `old`.  `sub` is always kept from `old`; if a new id_token is
/// returned for a *different* user, the refresh is treated as rejected.
pub async fn refresh_tokens(old: &AuthTokens) -> Result<AuthTokens, RefreshError> {
    let params = [
        ("grant_type", "refresh_token"),
        ("client_id", jagex_env::CLIENT_ID),
        ("refresh_token", old.refresh_token.as_str()),
    ];

    info!("Refreshing tokens…");
    let resp = crate::http::CLIENT
        .post(format!("{}/oauth2/token", jagex_env::ORIGIN))
        .form(&params)
        .send()
        .await
        .map_err(|e| RefreshError::Transient(format!("Token refresh request failed: {e}")))?;

    let status = resp.status();
    if !status.is_success() {
        let body = resp.text().await.unwrap_or_default();
        error!("Token refresh failed ({status}): {body}");
        let msg = format!("Token refresh failed (HTTP {status})");
        return Err(
            if status == reqwest::StatusCode::BAD_REQUEST
                || status == reqwest::StatusCode::UNAUTHORIZED
            {
                RefreshError::Rejected(msg)
            } else {
                RefreshError::Transient(msg)
            },
        );
    }

    let tr: TokenResponse = resp
        .json()
        .await
        .map_err(|e| RefreshError::Transient(format!("Failed to parse refresh response: {e}")))?;

    let id_token = match tr.id_token {
        Some(new_id_token) => {
            let sub = sub_from_id_token(&new_id_token).map_err(RefreshError::Transient)?;
            if sub != old.sub {
                return Err(RefreshError::Rejected(
                    "Refreshed id_token belongs to a different user".into(),
                ));
            }
            new_id_token
        }
        None => old.id_token.clone(),
    };

    Ok(AuthTokens {
        access_token: tr.access_token,
        id_token,
        refresh_token: tr
            .refresh_token
            .unwrap_or_else(|| old.refresh_token.clone()),
        sub: old.sub.clone(),
        expiry: expiry_from(tr.expires_in),
    })
}

// ---------------------------------------------------------------------------
// Session & profile helpers
// ---------------------------------------------------------------------------

/// Obtain a game-session ID by posting the id_token to the auth API.
pub async fn get_session_id(id_token: &str) -> Result<String, String> {
    #[derive(Serialize)]
    struct Body<'a> {
        #[serde(rename = "idToken")]
        id_token: &'a str,
    }

    #[derive(Deserialize)]
    struct Resp {
        #[serde(rename = "sessionId")]
        session_id: String,
    }

    info!("Requesting game session ID…");
    let resp = crate::http::CLIENT
        .post(format!("{}/sessions", jagex_env::AUTH_API))
        .json(&Body { id_token })
        .send()
        .await
        .map_err(|e| format!("Session ID request failed: {e}"))?;

    let resp = check_response(resp, "Session ID request").await?;

    let r: Resp = resp
        .json()
        .await
        .map_err(|e| format!("Failed to parse session response: {e}"))?;
    Ok(r.session_id)
}

/// Fetch the user's display name from the Jagex user API.
pub async fn get_user_display_name(sub: &str, access_token: &str) -> Result<User, String> {
    info!("Fetching user display name for sub={sub}…");
    let resp = crate::http::CLIENT
        .get(format!("{}/users/{sub}/displayName", jagex_env::API))
        .header("Authorization", format!("Bearer {access_token}"))
        .send()
        .await
        .map_err(|e| format!("User display name request failed: {e}"))?;

    // The endpoint may return 404 if the user has no display name set.
    if resp.status() == reqwest::StatusCode::NOT_FOUND {
        info!("User has no display name set, using fallback");
        return Ok(User {
            user_id: sub.to_string(),
            display_name: "Jagex User".to_string(),
            suffix: String::new(),
        });
    }
    let resp = check_response(resp, "User display name request").await?;

    /// Intermediate response shape from the Jagex API.
    #[derive(Deserialize)]
    struct DisplayNameResp {
        #[serde(default, rename = "displayName")]
        display_name: Option<String>,
        #[serde(default)]
        suffix: Option<String>,
        #[serde(default, rename = "userId")]
        user_id: Option<String>,
    }

    let r: DisplayNameResp = resp
        .json()
        .await
        .map_err(|e| format!("Failed to parse user display name response: {e}"))?;

    Ok(User {
        user_id: r.user_id.unwrap_or_else(|| sub.to_string()),
        display_name: r.display_name.unwrap_or_else(|| "Jagex User".to_string()),
        suffix: r.suffix.unwrap_or_default(),
    })
}

/// Why fetching the accounts for a game session failed.
#[derive(Debug)]
pub enum AccountsError {
    /// The game-session API rejected the session ID (HTTP 401/403): the
    /// session has expired server-side and RuneLite would fail to log in
    /// with it.
    SessionExpired(String),
    /// Anything else (offline, timeout, 5xx, unexpected body).
    Other(String),
}

impl std::fmt::Display for AccountsError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            AccountsError::SessionExpired(m) | AccountsError::Other(m) => f.write_str(m),
        }
    }
}

/// Fetch the list of game accounts associated with a game session.
pub async fn get_accounts(session_id: &str) -> Result<Vec<Account>, String> {
    check_game_session(session_id)
        .await
        .map_err(|e| e.to_string())
}

/// Fetch the game accounts for `session_id`, distinguishing an expired
/// session from other failures.  This doubles as a validity check for the
/// session ID that RuneLite receives as `JX_SESSION_ID`.
pub async fn check_game_session(session_id: &str) -> Result<Vec<Account>, AccountsError> {
    info!("Fetching game accounts…");
    let resp = crate::http::CLIENT
        .get(format!("{}/accounts", jagex_env::AUTH_API))
        .header("Authorization", format!("Bearer {session_id}"))
        .send()
        .await
        .map_err(|e| AccountsError::Other(format!("Accounts request failed: {e}")))?;

    let status = resp.status();
    if status == reqwest::StatusCode::UNAUTHORIZED || status == reqwest::StatusCode::FORBIDDEN {
        let body = resp.text().await.unwrap_or_default();
        info!("Game session rejected ({status}): {body}");
        return Err(AccountsError::SessionExpired(format!(
            "Game session expired (HTTP {status})"
        )));
    }
    let resp = check_response(resp, "Accounts request")
        .await
        .map_err(AccountsError::Other)?;

    /// Shape of each account entry returned by the API.
    #[derive(Deserialize)]
    struct AccountEntry {
        #[serde(rename = "accountId")]
        account_id: String,
        #[serde(rename = "displayName")]
        display_name: String,
    }

    let entries: Vec<AccountEntry> = resp
        .json()
        .await
        .map_err(|e| AccountsError::Other(format!("Failed to parse accounts response: {e}")))?;

    Ok(entries
        .into_iter()
        .map(|e| Account {
            account_id: e.account_id,
            display_name: e.display_name,
        })
        .collect())
}

/// Validate that a JWT id_token contains the expected nonce.
pub fn validate_id_token_nonce(token: &str, expected_nonce: &str) -> Result<(), String> {
    let payload = decode_jwt_payload(token)?;
    let nonce = payload["nonce"]
        .as_str()
        .ok_or("id_token JWT missing `nonce` claim")?;
    if nonce != expected_nonce {
        error!("Consent nonce mismatch — possible session corruption");
        return Err("Authentication was not successful due to a session mismatch. Please try logging in again.".to_string());
    }
    Ok(())
}

/// Complete login using the two-step flow:
/// - `tokens` are from step 1 (initial OAuth2 login)
/// - `consent_id_token` is the id_token from step 2 (consent redirect)
pub async fn complete_login_with_consent(
    tokens: AuthTokens,
    consent_id_token: &str,
) -> Result<Session, String> {
    // The consent id_token is what the sessions API accepts
    let session_id = get_session_id(consent_id_token).await?;
    // Fetch user profile and game accounts in parallel — they are independent
    let (user, accounts) = tokio::try_join!(
        get_user_display_name(&tokens.sub, &tokens.access_token),
        get_accounts(&session_id),
    )?;

    Ok(Session {
        user,
        accounts,
        tokens,
        session_id,
    })
}
