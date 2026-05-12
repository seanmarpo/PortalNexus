/// Jagex API environment constants.
/// These mirror the values used by the Bolt open-source launcher.

/// Primary Jagex account origin (OAuth2 endpoints).
pub const ORIGIN: &str = "https://account.jagex.com";

/// OAuth2 redirect URI the auth flow returns to.
pub const REDIRECT: &str = "https://secure.runescape.com/m=weblogin/launcher-redirect";

/// OAuth2 client ID for the desktop launcher (used in step 1: login).
pub const CLIENT_ID: &str = "com_jagex_auth_desktop_launcher";

/// OAuth2 client ID for the consent flow (used in step 2: game-session).
pub const CONSENT_CLIENT_ID: &str = "1fddee4e-b100-4f4e-b2b0-097f9088f9d2";

/// Jagex public user API base.
pub const API: &str = "https://api.jagex.com/v1";

/// Game-session auth API base.
pub const AUTH_API: &str = "https://auth.jagex.com/game-session/v1";
