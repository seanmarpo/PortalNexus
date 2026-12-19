# AGENT.md — PortalNexus Development Reference

> Machine-readable project context for AI-assisted development.
> Human developers: see [CONTRIBUTING.md](CONTRIBUTING.md) for setup and workflow.

## Project Overview

PortalNexus is an open-source alternative launcher for Old School RuneScape (OSRS), built with **Tauri v2** (Rust backend + vanilla JS frontend).

Key characteristics:

- **Lightweight** — uses the native system WebView (~10 MB app, no bundled Chromium)
- **Cross-platform** — first-class support for macOS, Linux, and Windows
- **Rust backend** — Tauri IPC for a fast, memory-safe backend
- **Secure by default** — OS keyring for tokens, strict CSP, file permission hardening

## Architecture

```
PortalNexus/
├── src/                          # Frontend (vanilla JS, no framework)
│   ├── index.html                # Main UI layout
│   ├── main.js                   # All app logic (state, rendering, IPC calls)
│   └── styles.css                # Dark theme with cyan-blue portal accents
├── src-tauri/                    # Rust backend (Tauri v2)
│   ├── src/
│   │   ├── main.rs               # Binary entry point (calls lib::run)
│   │   ├── lib.rs                # Tauri setup, state management, all IPC commands
│   │   ├── auth.rs               # OAuth2 PKCE, token exchange, session/profile fetching
│   │   ├── credentials.rs        # Load/save sessions (JSON on disk + tokens in OS keyring)
│   │   ├── keyring_store.rs      # Secure token storage via OS keyring (Keychain/SecretService/WinCred)
│   │   ├── config.rs             # AppConfig persistence (with corrupt-file recovery)
│   │   ├── game_manager.rs       # Java discovery, RuneLite/OSRS download & launch
│   │   ├── github.rs             # GitHub Releases API client (RuneLite updates)
│   │   ├── http.rs               # Shared reqwest HTTP client and timeout constants
│   │   ├── jagex_env.rs          # Jagex API URL constants
│   │   ├── logging.rs            # Dual-output logging (stderr + file) with rotation
│   │   └── paths.rs              # Data directory, permission-hardened file I/O helpers
│   ├── capabilities/default.json # Tauri permissions (main window only; auth window has none)
│   ├── Cargo.toml                # Rust dependencies
│   └── tauri.conf.json           # Tauri app config (CSP, window settings, bundling)
├── package.json                  # @tauri-apps/cli as dev dependency
└── AGENT.md                      # This file
```

## Key Concepts

### OAuth2 Two-Step Flow

Jagex uses a **two-step** OAuth2 flow, not a standard single-step one.

**Step 1 — Login:**

1. Open a Tauri WebView window to `https://account.jagex.com/oauth2/auth` with PKCE.
2. User authenticates.
3. Jagex redirects to `https://secure.runescape.com/m=weblogin/launcher-redirect?code=...`.
4. Intercept in `on_navigation`, extract the code, exchange it for tokens.
5. The `id_token` from this step is **not** accepted by the game-session API.

**Step 2 — Consent:**

1. Navigate the same auth window to a second OAuth2 request:
   - `id_token_hint` = the `id_token` from step 1
   - A **different** `client_id`: `1fddee4e-b100-4f4e-b2b0-097f9088f9d2`
   - `response_type=id_token code`, `prompt=consent`, `redirect_uri=http://localhost`
2. Jagex auto-consents and redirects to `http://localhost#id_token=...&code=...`.
3. Intercept this, extract the **consent `id_token`** from the URL fragment.
4. This `id_token` is what gets posted to `https://auth.jagex.com/game-session/v1/sessions`.

**State sharing between steps:** Uses `Arc<Mutex<LoginState>>` captured by the `on_navigation` closure.

**Error handling:** The `auth_fail(handle, msg)` helper function centralises the emit-error-and-close-window pattern used throughout the `on_navigation` closure.

### Jagex API Endpoints

| Constant | Value |
|---|---|
| `ORIGIN` | `https://account.jagex.com` |
| `REDIRECT` | `https://secure.runescape.com/m=weblogin/launcher-redirect` |
| `CLIENT_ID` | `com_jagex_auth_desktop_launcher` |
| `CONSENT_CLIENT_ID` | `1fddee4e-b100-4f4e-b2b0-097f9088f9d2` |
| `API` | `https://api.jagex.com/v1` |
| `AUTH_API` | `https://auth.jagex.com/game-session/v1` |

### API Call Chain

After obtaining the auth code:

1. `POST {ORIGIN}/oauth2/token` — exchange code for tokens (`access_token`, `id_token`, `refresh_token`).
2. Navigate to consent URL with `id_token` as hint → receive consent `id_token`.
3. `POST {AUTH_API}/sessions` with `{"idToken": consent_id_token}` → receive `sessionId`.
4. `GET {API}/users/{sub}/displayName` with `Authorization: Bearer {access_token}` → user profile.
5. `GET {AUTH_API}/accounts` with `Authorization: Bearer {sessionId}` → game accounts.

### Java Discovery

RuneLite supports Java 11, 17, and 21. The older LWJGL 3.3.2 Java 21+ incompatibility has been resolved, so JRE 21 is safe to auto-download.

The `find_compatible_java()` function searches in priority order:

0. Previously auto-downloaded JRE in `~/.portalnexus/jre/` (integrity-verified via stored SHA-256 hash)
1–2. Platform-specific versioned JVM paths:
   - macOS: `/usr/libexec/java_home -v {21,17,11}`
   - Linux: `/usr/lib/jvm/java-{21,17,11}-openjdk*/bin/java`
   - Windows: `C:\Program Files\Eclipse Adoptium\jre-{21,17,11}*\bin\javaw.exe`, `C:\Program Files\Java\...`
3. `JAVA_HOME/bin/java` (or `javaw.exe` on Windows)
4. Platform-specific system defaults:
   - macOS: `/usr/libexec/java_home`
   - Linux: `/usr/lib/jvm/default{,-java}/bin/java`
5. Well-known paths (macOS: Homebrew, Linux: Snap + `/usr/bin`)
6. `java` in `PATH` (`which` on Unix, `where.exe javaw.exe` on Windows)

If no Java is found, `download_jre()` automatically downloads a portable JRE 21 from Eclipse Adoptium (Temurin) to `~/.portalnexus/jre/`. This is a ~45 MB one-time download, streamed to disk with incremental SHA-256 verification against the Adoptium-provided checksum. On Windows, the download is a `.zip` extracted via the built-in `tar.exe`; on Unix, it's a `.tar.gz`. Essential for immutable distros (Bazzite, SteamOS) and Windows machines without a system Java.

### RuneLite Launch Strategies

**Strategy 1a — Standalone RuneLite.app** (macOS only, preferred):

- Requires `/Applications/RuneLite.app`. Launches the native binary directly: `/Applications/RuneLite.app/Contents/MacOS/RuneLite`.
- The `.app` is a native Mach-O binary that bundles JRE 17 and uses `-Drunelite.launcher.nojvm=true` (client runs in-process, no child JVM).
- Only `JX_*` env vars are set — no arguments, no `user.home` override.
- Child process is detached via `setsid()`.
- This matches the official Jagex Launcher behavior.

**Strategy 1b — Installed RuneLite.exe** (Windows only, preferred):

- Checks for `%LOCALAPPDATA%\RuneLite\RuneLite.exe`.
- Launches directly with `JX_*` env vars and `--disable-telemetry`.
- Child process is detached via `CREATE_NEW_PROCESS_GROUP`.

**Strategy 2 — `java -jar runelite.jar`** (fallback on all platforms):

```
{java_binary} -Duser.home={game_data_dir} -jar {runelite.jar} --launch-mode=REFLECT
```

- Environment: `HOME={game_data_dir}` (Unix only), `JX_SESSION_ID`, `JX_CHARACTER_ID`, `JX_DISPLAY_NAME`.
- `--launch-mode=REFLECT` runs the client in the same JVM via reflection (no child JVM).
- `HOME` is overridden on Unix so native libraries (LWJGL, Vulkan, etc.) resolve paths within our data directory. On Windows, only `JX_*` env vars are set — `HOME`/`USERPROFILE` are not overridden.
- Stdin is closed so the child has no input channel back to the launcher.
- Child process is detached via `setsid()` on Unix, `CREATE_NEW_PROCESS_GROUP` on Windows.
- On Linux, GTK/D-Bus env vars are stripped to prevent the child from triggering D-Bus activation of the PortalNexus window.

### Download Integrity

All downloaded files (JRE archive, RuneLite JAR) are streamed to disk with incremental SHA-256 verification:

1. Response body is read chunk-by-chunk; each chunk is fed into a `Sha256` hasher and written to a temp file.
2. After download completes, the computed hash is compared against the upstream-provided checksum (Adoptium API for JRE, GitHub digest for RuneLite).
3. On mismatch, the temp file is deleted and an error is returned.
4. On success, the temp file is atomically renamed into place.
5. The verified hash is stored in a companion `.sha256` file for local integrity checks on subsequent launches.

Download URLs are validated to use HTTPS before any request is made.

### Data Storage

All PortalNexus data lives in a single directory: `~/.portalnexus/`

This path is consistent across all platforms (macOS, Linux, Windows).

Contents:

- `credentials.json` — persisted sessions (user, accounts, session metadata; **tokens are NOT stored here** when keyring is available)
- `config.json` — app settings (falls back to defaults and overwrites if corrupt)
- `logs/` — log files (`portalnexus.log`, rotated at 5 MB)
- `jre/` — auto-downloaded JRE 21 from Adoptium (if no system Java found)
- `runelite.jar` — cached RuneLite launcher JAR
- `.runelite/` — RuneLite's own data (created by RuneLite when `user.home` points here)

**Sensitive tokens** (`access_token`, `id_token`, `refresh_token`) are stored in the OS keyring:
- macOS: Keychain Services (`com.portalnexus.launcher` service entries)
- Linux: D-Bus Secret Service (GNOME Keyring, KWallet, etc.)
- Windows: Credential Manager

Keyring layout (see `keyring_store.rs` module docs for details):
- **macOS / Linux:** one entry `{sub}` holding the token set as JSON (one entry keeps Keychain prompts to a minimum).
- **Windows:** Credential Manager caps entries at 2560 *bytes* and stores passwords as UTF-16 (1280 chars), which is less than a JWT. The JSON blob is split into ≤2048-byte raw-secret chunks `{sub}.c{gen}.{i}` plus a `{sub}.manifest` entry (`"{gen}:{count}"`). Writes alternate between generation 0 and 1 and switch the manifest last, so an interrupted save keeps the previous tokens.
- Legacy formats (single entry on Windows, per-field split entries) are read and migrated automatically.

If the keyring is unavailable (e.g., headless Linux, missing secret-service daemon) or a keyring write fails, that session's tokens are stored inline in `credentials.json` instead. The file may mix inline records and token-less records (tokens in keyring). This fallback is never silent:
- It is logged once per change (`warn` when tokens move to the file, `info` when they move back), with the reason and an OS-specific hint.
- The UI shows a warning banner (`get_credential_storage_status`), with a Retry button (`retry_secure_storage`).
- Every save re-tries keyring initialisation and re-writes file-stored tokens to the keyring, so the fallback heals itself once the keyring works.

Data is only deleted when it is definitively dead:
- A token refresh failure removes a session only if Jagex rejects the refresh token (HTTP 400/401). Network errors, timeouts and 5xx responses keep the session.
- A keyring read removes entries only if they are missing or corrupt. Access errors (locked keychain, denied prompt, D-Bus timeout) keep the record in `credentials.json`; the UI warns that the account couldn't be read, and Retry (or the next launch) tries again.

When using Strategy 1a/1b (standalone RuneLite.app or RuneLite.exe), RuneLite stores its data in the user's real `~/.runelite/` directory (no `user.home` override needed).

### Security Model

- **Credential isolation:** The `FrontendSession` struct strips `access_token`, `id_token`, `refresh_token` *and* the game `session_id` before sending session data across the IPC boundary. The frontend only receives non-secret identifiers; `launch_runelite(sub, characterId)` looks the session up in the backend and checks the character belongs to it.
- **Command permissions:** `build.rs` declares every app command in an app manifest, so Tauri enforces capabilities for app commands too. `capabilities/default.json` grants the `"main"` window exactly the commands and core permissions it uses. **When adding a command, add it to `build.rs` (`COMMANDS`) and to `capabilities/default.json` (`allow-<command-name>`), or calls to it will be denied.**
- **Auth window sandboxing:** No capability targets the auth window, so Jagex's login page cannot invoke Tauri commands. Its navigation handler only allows web schemes (`https`, `about`, `data`, `blob`); `http`, `file:` and custom schemes are refused.
- **File permissions:** All files are created with `0o600` and directories with `0o700` on Unix (owner-only). See `paths.rs`.
- **CSP:** The main window enforces `default-src 'self'; img-src 'self' https://cdn.runescape.com; script-src 'self'; base-uri 'self'`.
- **HTTPS enforcement:** Download URLs are validated to use HTTPS before use. `open_url` only opens HTTPS links on `runescape.com` / `jagex.com` (and subdomains).
- **PKCE + nonce:** Login uses PKCE with S256 challenges; consent uses a cryptographically random nonce validated against the returned `id_token`.

## Data Structures

### Session (`auth::Session`)

```
{
  user: { user_id, display_name, suffix },
  accounts: [{ account_id, display_name }],
  tokens: { access_token, id_token, refresh_token, sub, expiry },
  session_id: string
}
```

### AppConfig (`config::AppConfig`)

```
{
  selected_user_id: Option<String>,
  close_after_launch: bool,
  selected_characters: HashMap<String, String>   // user sub → last-selected character account_id
}
```

## Single instance

`tauri-plugin-single-instance` is registered as the first plugin: a second launch focuses the existing window and exits. Keyring init, session loading (which may migrate legacy data) and creation of the `main` window (`"create": false` in `tauri.conf.json`) all happen in `setup`, after that check, so a second process never touches credentials and the frontend can't call a command before `AuthState` is managed.

`launch_runelite`, `update_jre` and `reinstall_runelite` share the `launching` guard, so only one runs at a time.

## IPC Interface

### Commands (frontend → backend)

| Command | Description |
|---|---|
| `start_login` | Opens auth WebView window, handles two-step OAuth2 flow |
| `get_sessions` | Returns all persisted sessions (tokens stripped) |
| `take_startup_notices` | Returns and clears messages from the background startup refresh (emitted before the frontend was listening) |
| `logout(sub)` | Removes a session by user ID, cleans up keyring |
| `launch_runelite(sub, characterId, safeMode?)` | Looks up the user's session, checks the character belongs to it, refreshes tokens if needed, downloads if needed, launches RuneLite. `safeMode` adds `--safe-mode`; `--disable-telemetry` is always passed (`runelite_args`) |
| `fetch_news` | Fetches OSRS news RSS feed, returns raw XML string |
| `fetch_psa` | Fetches OSRS PSA JSON, returns raw JSON string |
| `check_jre_update` | Checks Adoptium for a newer version of the auto-downloaded JRE (returns `null` if none was downloaded); shown in Settings |
| `update_jre` | Downloads and installs the latest JRE from Adoptium (Settings → Update Java / Reinstall Java); the old JRE is kept until the new one is verified |
| `get_app_info` | Returns the app version plus install state for Settings → Maintenance: installed RuneLite path (if one takes priority over the jar), whether the jar and JRE are downloaded, JRE version |
| `reinstall_runelite` | Force-redownloads `runelite.jar`, then clears `~/.portalnexus/.runelite/repository2` (client files; settings, profiles and plugins are kept). Refused when an installed RuneLite.app/RuneLite.exe is in use |
| `get_config` | Returns app configuration |
| `save_config(config)` | Saves app configuration |
| `open_url(url)` | Opens an HTTPS URL on an allow-listed host (`runescape.com`, `jagex.com` and subdomains) in the default browser (direct process spawn, no plugin) |
| `get_credential_storage_status` | Reports accounts whose tokens are in `credentials.json` instead of the keyring, or couldn't be read from it, plus an OS-specific hint |
| `retry_secure_storage` | Re-initialises the keyring, recovers unreadable accounts and moves file-stored tokens into the keyring; returns the new status |

### Events (backend → frontend)

| Event | Payload | Description |
|---|---|---|
| `auth-success` | `()` | Login completed; frontend should call `get_sessions()` |
| `sessions-changed` | `()` | Sessions changed without a login (background refresh, expired session removed); re-fetch silently |
| `auth-error` | `String` | Login failed with error message |
| `launch-status` | `String` | Progress update during launch (e.g., "Downloading Java Runtime…") |
| `auth-window-closed` | `()` | The current login window closed; if no `auth-success`/`auth-error` arrived first, the user cancelled |
| `credential-storage-changed` | `()` | Sessions were saved; re-fetch `get_credential_storage_status()` to update the keyring warning |

## Rust Dependencies

```toml
tauri = "2"
serde = { version = "1", features = ["derive"] }
serde_json = "1"
reqwest = { version = "0.13", features = ["native-tls", "json", "form", "http2", "charset", "system-proxy"] }
base64 = "0.23"
sha2 = "0.11"
getrandom = "0.4"
tokio = { version = "1", features = ["macros"] }
url = "2"
dirs = "7"
log = "0.4"
fern = "0.7"
keyring-core = "1.0"

# Platform-specific:
# Unix: libc = "0.2"
# macOS: apple-native-keyring-store = { version = "1.0", features = ["keychain"] }
# Linux: dbus-secret-service-keyring-store = { version = "1.0", features = ["crypto-rust"] }
# Windows: windows-native-keyring-store = "1.0"
```

## Known Issues

1. **Game session expiry** — The game `session_id` (passed to RuneLite as `JX_SESSION_ID`) expires server-side (after roughly 1–2 days) independently of the OAuth tokens. Before every launch, `ensure_game_session_valid` checks it via `GET {AUTH_API}/accounts`; on 401/403 it renews it in place: first by doing a token refresh and posting the launcher client's fresh `id_token` to `POST {AUTH_API}/sessions` (accepted as of Dec 2026 — no browser needed; each `id_token` is single-use, a reused one gets `409 ID_TOKEN_ALREADY_USED`), falling back to re-running the consent step in a hidden `renew-session` window (shown if Jagex needs the user to sign in). Without this, RuneLite fails with "Login authentication error. Response code: 401". Note: the consent client is confidential (`invalid_client` on code exchange), so its `code` cannot be exchanged for a refresh token.

2. **`on_navigation` fragment handling** — Some WebView implementations may strip URL fragments before passing them to `on_navigation`. If step 2 consent redirect fails to capture the `id_token`, this could be the cause. Fallback logic exists but may need additional testing.

3. **RuneLite not installed** — If the standalone RuneLite.app (macOS) or RuneLite.exe (Windows) is not found, the launcher falls back to `java -jar`. If no system Java is found, JRE 21 is auto-downloaded from Adoptium.

## Lessons Learned

- **Java 21 works with RuneLite.** The older LWJGL 3.3.2 incompatibility has been resolved. JRE 21 is auto-downloaded when no system Java is available.
- **Child process detachment is critical.** On Linux, without `setsid()` and stripping GTK/D-Bus env vars, RuneLite's process can trigger D-Bus activation of the PortalNexus GTK app, opening duplicate windows. On Windows, `CREATE_NEW_PROCESS_GROUP` is used for process independence.
- **`--launch-mode=REFLECT`** tells RuneLite to load the client in the same JVM via reflection instead of spawning a child JVM. This simplifies process management and avoids a second process inheriting problematic environment variables.
- **The official Jagex Launcher does not use `java -jar`.** On macOS, it detects the standalone RuneLite.app in `/Applications/` and launches the native binary directly. On Windows, it launches RuneLite.exe from `%LOCALAPPDATA%`.
- **Windows uses `javaw.exe` instead of `java`.** The `javaw.exe` binary doesn't open a console window.
- **Streaming downloads with incremental hashing** avoids holding large files (~45 MB JRE, ~12 MB RuneLite JAR) entirely in memory. Chunks are written to a temp file and hashed on the fly, then atomically moved into place after verification.
- **Corrupt config files should not block startup.** If `config.json` is malformed, the app falls back to defaults and overwrites the corrupt file.
- **PSA polling should be visibility-aware.** Polling Jagex's PSA endpoint every 10 minutes is wasteful when the launcher window is hidden. The `visibilitychange` event is used to pause/resume polling, with the last fetch timestamp tracked to respect the interval on resume.
