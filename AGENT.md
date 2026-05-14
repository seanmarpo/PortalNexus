# AGENT.md — PortalNexus Development Reference

> Machine-readable project context for AI-assisted development.
> Human developers: see [CONTRIBUTING.md](CONTRIBUTING.md) for setup and workflow.

## Project Overview

PortalNexus is an open-source alternative launcher for Old School RuneScape (OSRS), built with **Tauri v2** (Rust backend + vanilla JS frontend). It is inspired by [Bolt](https://codeberg.org/Adamcake/Bolt) but reimplemented from scratch using Tauri instead of CEF (Chromium Embedded Framework).

Key differences from Bolt:

- macOS support (Bolt has none)
- ~10 MB app vs ~150 MB+ (native WebView, no bundled Chromium)
- Rust backend instead of C++
- Tauri IPC instead of internal HTTP API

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
│   │   ├── credentials.rs        # Load/save sessions as JSON
│   │   ├── config.rs             # AppConfig persistence
│   │   ├── game_manager.rs       # Java discovery, RuneLite/OSRS download & launch, game_data_dir()
│   │   ├── jagex_env.rs          # Jagex API URL constants
│   │   └── logging.rs            # Dual-output logging (stderr + file) with rotation
│   ├── capabilities/default.json # Tauri permissions for main + auth windows
│   ├── Cargo.toml                # Rust dependencies
│   └── tauri.conf.json           # Tauri app config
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

### Jagex API Endpoints

Decoded from Bolt's base64-encoded values.

| Constant | Value |
|---|---|
| `ORIGIN` | `https://account.jagex.com` |
| `ORIGIN_2FA` | `https://secure.runescape.com` |
| `REDIRECT` | `https://secure.runescape.com/m=weblogin/launcher-redirect` |
| `CLIENT_ID` | `com_jagex_auth_desktop_launcher` |
| `CONSENT_CLIENT_ID` | `1fddee4e-b100-4f4e-b2b0-097f9088f9d2` |
| `API` | `https://api.jagex.com/v1` |
| `AUTH_API` | `https://auth.jagex.com/game-session/v1` |
| `PROFILE_API` | `https://secure.jagex.com/rs-profile/v1` |
| `SHIELD_URL` | `https://auth.jagex.com/shield/oauth/token` |
| `DIRECT6_URL` | `https://jagex.akamaized.net/direct6/` |

### API Call Chain

After obtaining the auth code:

1. `POST {ORIGIN}/oauth2/token` — exchange code for tokens (`access_token`, `id_token`, `refresh_token`).
2. Navigate to consent URL with `id_token` as hint → receive consent `id_token`.
3. `POST {AUTH_API}/sessions` with `{"idToken": consent_id_token}` → receive `sessionId`.
4. `GET {API}/users/{sub}/displayName` with `Authorization: Bearer {access_token}` → user profile.
5. `GET {AUTH_API}/accounts` with `Authorization: Bearer {sessionId}` → game accounts.

### Java Discovery

RuneLite supports Java 11, 17, and 21. Bolt's Flatpak bundles OpenJDK 21, confirming that the older LWJGL 3.3.2 Java 21+ incompatibility has been resolved.

The `find_compatible_java()` function searches in priority order:

0. Previously auto-downloaded JRE in `~/.portalnexus/jre/`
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

If no Java is found, `download_jre()` automatically downloads a portable JRE 21 from Eclipse Adoptium (Temurin) to `~/.portalnexus/jre/`. This is a ~45 MB one-time download, cached for subsequent launches. On Windows, the download is a `.zip` extracted via the built-in `tar.exe`; on Unix, it's a `.tar.gz`. Essential for immutable distros (Bazzite, SteamOS) and Windows machines without a system Java.

### RuneLite Launch Strategies

**Strategy 1a — Standalone RuneLite.app** (macOS only, preferred):

- Requires `/Applications/RuneLite.app`. Launches the native binary directly: `/Applications/RuneLite.app/Contents/MacOS/RuneLite`.
- The `.app` is a native Mach-O binary that bundles JRE 17 and uses `-Drunelite.launcher.nojvm=true` (client runs in-process, no child JVM).
- Only `JX_*` env vars are set — no arguments, no `user.home` override.
- Child process is detached via `setsid()`.
- This matches the official Jagex Launcher behavior (confirmed via its logs).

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
- `HOME` is set on Unix (matching Bolt's `setenv("HOME", user_home, true)`).
- Stdin is closed (matching Bolt's `close(STDIN_FILENO)`).
- Child process is detached via `setsid()` on Unix, `CREATE_NEW_PROCESS_GROUP` on Windows.
- On Linux, GTK/D-Bus env vars are stripped to prevent the child from triggering D-Bus activation of the PortalNexus window.

### Data Storage

**Launcher data** — platform-specific app data directory:
- macOS: `~/Library/Application Support/com.portalnexus.app/`
- Linux: `~/.local/share/com.portalnexus.app/`
- Windows: `C:\Users\<user>\AppData\Roaming\com.portalnexus.app\`

Contents:

- `credentials.json` — persisted sessions (tokens, user, accounts)
- `config.json` — app settings
- `osrs/` — extracted OSRS official client (`.app` bundle)

**Game data** (Strategy 2 / `java -jar` only) — `~/.portalnexus/`:

- `jre/` — auto-downloaded JRE 21 from Adoptium (if no system Java found)
- `runelite.jar` — cached RuneLite launcher JAR
- `runelite_asset_id.txt` — GitHub asset ID for update checking
- `.runelite/` — RuneLite's own data (created by RuneLite when `user.home` points here)

When using Strategy 1 (standalone RuneLite.app), RuneLite stores its data in the user's real `~/.runelite/` directory (no `user.home` override needed).

## Data Structures

### Session (`auth::Session`)

```
{
  user: { id, user_id, display_name, suffix },
  accounts: [{ account_id, display_name }],
  tokens: { access_token, id_token, refresh_token, sub, expiry },
  session_id: string
}
```

### AppConfig (`config::AppConfig`)

```
{
  selected_user_id: Option<String>,
  close_after_launch: bool
}
```

## IPC Interface

### Commands (frontend → backend)

| Command | Description |
|---|---|
| `start_login` | Opens auth WebView window, handles two-step OAuth2 flow |
| `get_sessions` | Returns all persisted sessions from memory |
| `logout(sub)` | Removes a session by user ID |
| `launch_runelite(sessionId, characterId, displayName)` | Downloads + launches RuneLite |
| `fetch_news` | Fetches OSRS news RSS feed, returns raw XML string |
| `fetch_psa` | Fetches OSRS PSA JSON, returns raw JSON string |
| `get_config` | Returns app configuration |
| `save_config(config)` | Saves app configuration |

### Events (backend → frontend)

| Event | Payload | Description |
|---|---|---|
| `auth-success` | `()` | Login completed; frontend should call `get_sessions()` |
| `auth-error` | `String` | Login failed with error message |

## Rust Dependencies

```toml
tauri = "2"
tauri-plugin-opener = "2"
serde = { version = "1", features = ["derive"] }
serde_json = "1"
reqwest = { version = "0.12", features = ["json"] }
base64 = "0.22"
sha2 = "0.10"
rand = "0.8"
url = "2"
dirs = "6"
log = "0.4"
fern = "0.7"
humantime = "2"
```

## Known Issues

1. **Session re-establishment after token refresh** — When tokens are refreshed on startup, `access_token`/`id_token`/`refresh_token` are updated but the old `session_id` is kept. The game-session API requires a *consent* `id_token` (from the two-step OAuth2 flow) which cannot be obtained from a token refresh alone. If the old `session_id` has expired, the user must re-login. A future improvement could attempt to re-obtain the `session_id` after refresh.

2. **`on_navigation` fragment handling** — Some WebView implementations may strip URL fragments before passing them to `on_navigation`. If step 2 consent redirect fails to capture the `id_token`, this could be the cause. Fallback logic exists but may need additional testing.

3. **RuneLite not installed** — If the standalone RuneLite.app (macOS) or RuneLite.exe (Windows) is not found, the launcher falls back to `java -jar`. If no system Java is found, JRE 21 is auto-downloaded from Adoptium.

## Reference: Bolt Source Code

Bolt repository: https://codeberg.org/Adamcake/Bolt
GitHub mirror (archived): https://github.com/Adamcake/Bolt

Key source files referenced during implementation:

- `app/src/lib/Services/AuthService.ts` — OAuth2 PKCE flow
- `app/src/lib/Services/BoltService.ts` — session management
- `app/src/lib/Services/UserService.ts` — user profile/accounts API
- `app/src/lib/Util/Functions.ts` — game client download & launch logic
- `app/src/AuthApp.svelte` — two-step auth popup logic
- `app/src/lib/State/Bolt.ts` — environment config
- `src/browser/app.cxx` — base64-encoded Jagex API URLs (the `Execute` function)
- `src/browser/window_launcher.cxx` — internal API routing, URL building
- `src/browser/window_launcher_posix.cxx` — game launching (fork+exec), Java discovery (Unix)
- `src/browser/window_launcher_win.cxx` — game launching (CreateProcess), Java discovery (Windows)
- `app/README.md` — documents the internal API between frontend and backend

## Lessons Learned

- **Java 21 works with RuneLite.** Bolt's Flatpak bundles OpenJDK 21, confirming the older LWJGL 3.3.2 incompatibility has been resolved. JRE 21 is auto-downloaded when no system Java is available.
- **Child process detachment is critical.** On Linux, without `setsid()` and stripping GTK/D-Bus env vars, RuneLite's process can trigger D-Bus activation of the PortalNexus GTK app, opening duplicate windows. On Windows, `CREATE_NEW_PROCESS_GROUP` is used for process independence. Bolt handles this via `fork()` + `setsid()` in the SETUPCHILD macro (Unix) and `CreateProcessW` flags (Windows).
- **`--launch-mode=REFLECT`** tells RuneLite to load the client in the same JVM via reflection instead of spawning a child JVM. This simplifies process management and avoids a second process inheriting problematic environment variables.
- **The official Jagex Launcher does not use `java -jar`.** On macOS, it detects the standalone RuneLite.app in `/Applications/` and launches the native binary directly. On Windows, it launches RuneLite.exe from `%LOCALAPPDATA%`. Confirmed via Jagex Launcher logs.
- **Windows uses `javaw.exe` instead of `java`.** The `javaw.exe` binary doesn't open a console window, matching Bolt's behavior.
