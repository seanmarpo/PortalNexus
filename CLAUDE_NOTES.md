# NexusPortal — Development Notes

> These notes exist to provide context for future Claude sessions working on this project.
> Last updated: 2026-05-12

## What This Project Is

NexusPortal is an **open-source alternative launcher for Old School RuneScape (OSRS)**, built with **Tauri v2** (Rust backend + vanilla JS frontend). It's inspired by [Bolt](https://codeberg.org/Adamcake/Bolt) but reimplemented from scratch using Tauri instead of CEF (Chromium Embedded Framework).

**Key advantages over Bolt:**
- macOS support (Bolt has none)
- ~10MB app vs ~150MB+ (no bundled Chromium — uses native WebView)
- Rust backend instead of C++
- Tauri IPC instead of internal HTTP API

## Current State (Phase 1 — Complete)

### What works:
- ✅ Jagex OAuth2 login with PKCE (two-step flow: login → consent)
- ✅ Multi-account session management
- ✅ Credential persistence (JSON file)
- ✅ App configuration persistence
- ✅ RuneLite launch via standalone .app (preferred) or java -jar fallback with Java 17 discovery
- ✅ OSRS news feed (RSS) with thumbnail cards, 6-hour cache, click-to-open-in-browser
- ✅ PSA (Public Service Announcement) banner for maintenance/downtime messages (60s refresh)
- ✅ Dark-themed UI with cyan-blue portal accents
- ✅ macOS builds (.app + .dmg)
- ✅ Linux builds (.AppImage) with platform-specific Java discovery
- ✅ GitHub Actions CI for macOS + Linux builds

### What's NOT done yet:
- ✅ Auto token refresh on startup (skips if >60s remaining; refreshes silently in background)
- ❌ Game client update checking (RuneLite checks on each launch, but OSRS official only checks existence)
- ❌ Official OSRS client (removed — Direct6 CDN flow too complex for now)
- ❌ Windows support
- ❌ RS3 / HDOS support
- ❌ Flatpak packaging (would allow bundling JRE as a shared runtime extension, like Bolt does)
- ❌ Plugin system
- ❌ Auto-updates for the launcher itself

## Architecture

```
NexusPortal/
├── src/                          # Frontend (vanilla JS, no framework)
│   ├── index.html                # Main UI layout
│   ├── main.js                   # All app logic (state, rendering, IPC calls)
│   └── styles.css                # Dark theme with cyan-blue portal accents
├── src-tauri/                    # Rust backend (Tauri v2)
│   ├── src/
│   │   ├── main.rs               # Binary entry point (just calls lib::run)
│   │   ├── lib.rs                # Tauri setup, state management, all 7 IPC commands
│   │   ├── auth.rs               # OAuth2 PKCE, token exchange, session/profile fetching
│   │   ├── credentials.rs        # Load/save sessions as JSON
│   │   ├── config.rs             # AppConfig persistence
│   │   ├── game_manager.rs       # Java discovery, RuneLite/OSRS download & launch, game_data_dir()
│   │   ├── jagex_env.rs          # Jagex API URL constants
│   │   └── logging.rs            # Dual-output logging (stderr + file) with rotation
│   ├── capabilities/default.json # Tauri permissions for main + auth windows
│   ├── Cargo.toml                # Rust dependencies
│   └── tauri.conf.json           # Tauri app config
├── package.json                  # Just has @tauri-apps/cli as dev dep
└── CLAUDE_NOTES.md               # This file
```

## Critical Implementation Details

### The Two-Step OAuth2 Flow

This was the biggest gotcha. Jagex uses a **two-step** OAuth2 flow, not a standard single-step one:

**Step 1 — Login:**
- Opens a Tauri WebView window to `https://account.jagex.com/oauth2/auth` with PKCE
- User authenticates
- Jagex redirects to `https://secure.runescape.com/m=weblogin/launcher-redirect?code=...`
- We intercept this in `on_navigation`, extract the code, exchange it for tokens
- The `id_token` from this step is **NOT** accepted by the game-session API

**Step 2 — Consent:**
- We navigate the same auth window to a SECOND OAuth2 request:
  - Uses `id_token_hint` = the id_token from step 1
  - Uses a **DIFFERENT** `client_id`: `1fddee4e-b100-4f4e-b2b0-097f9088f9d2`
  - Uses `response_type=id_token code`, `prompt=consent`, `redirect_uri=http://localhost`
- Jagex auto-consents and redirects to `http://localhost#id_token=...&code=...`
- We intercept this, extract the **consent id_token** from the URL fragment
- THIS id_token is what gets posted to `https://auth.jagex.com/game-session/v1/sessions`

**State sharing between steps:** Uses `Arc<Mutex<LoginState>>` captured by the `on_navigation` closure.

### Jagex API Endpoints (decoded from Bolt's base64)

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

### API Call Chain (after getting auth code)

1. `POST {ORIGIN}/oauth2/token` — exchange code for tokens (access_token, id_token, refresh_token)
2. Navigate to consent URL with id_token as hint → get consent id_token
3. `POST {AUTH_API}/sessions` with `{"idToken": consent_id_token}` → get `sessionId`
4. `GET {API}/users/{sub}/displayName` with `Authorization: Bearer {access_token}` → user profile
5. `GET {AUTH_API}/accounts` with `Authorization: Bearer {sessionId}` → game accounts

### Java Discovery

RuneLite supports Java 11, 17, and 21.  Bolt's Flatpak bundles OpenJDK 21,
confirming that the older LWJGL 3.3.2 Java 21+ incompatibility has been resolved.

Our `find_compatible_java()` function searches in priority order:
0. Previously auto-downloaded JRE in `~/.nexusportal/jre/`
1. JRE bundled with RuneLite.app (macOS only)
2–3. Platform-specific versioned JVM paths:
   - macOS: `/usr/libexec/java_home -v {17,11}`
   - Linux: `/usr/lib/jvm/java-{21,17,11}-openjdk*/bin/java`
4. `JAVA_HOME/bin/java` (user override)
5. Platform-specific system defaults:
   - macOS: `/usr/libexec/java_home`
   - Linux: `/usr/lib/jvm/default{,-java}/bin/java`
6. Well-known paths (macOS: Homebrew, Linux: Snap + /usr/bin)
7. `java` in PATH

If no Java is found at all, `download_jre()` automatically downloads a
portable JRE 21 from Eclipse Adoptium (Temurin) to `~/.nexusportal/jre/`.
This is a ~45 MB one-time download, cached for subsequent launches.
Essential for immutable distros like Bazzite where system Java isn't available.

### RuneLite Launch (two-strategy approach)

**Strategy 1 — Standalone RuneLite.app** (macOS only, preferred, matches official Jagex Launcher):
- If `/Applications/RuneLite.app` exists, launch its native binary directly:
  `/Applications/RuneLite.app/Contents/MacOS/RuneLite`
- The .app is a native Mach-O binary that bundles JRE 17 and uses
  `-Drunelite.launcher.nojvm=true` (client runs in-process, no child JVM)
- Only JX_* env vars are set — no arguments, no `user.home` override
- Child process is detached via `setsid()` (matches Bolt)
- This is exactly what the official Jagex Launcher does (confirmed via its logs)

**Strategy 2 — `java -jar runelite.jar`** (fallback on macOS, only strategy on Linux):
```
{java_binary} -Duser.home={game_data_dir} -jar {runelite.jar} --launch-mode=REFLECT
```
Environment: `HOME={game_data_dir}`, `JX_SESSION_ID`, `JX_CHARACTER_ID`, `JX_DISPLAY_NAME`

`--launch-mode=REFLECT` runs the client in the same JVM via reflection (no child JVM).
`HOME` must be set (matching Bolt's `setenv("HOME", user_home, true)`).
Stdin is closed (matching Bolt's `close(STDIN_FILENO)`).
Child process is detached via `setsid()` and GTK/D-Bus env vars are stripped
to prevent the child from triggering D-Bus activation of the NexusPortal window.

### Data Storage

**Launcher data** lives in `~/Library/Application Support/com.nexusportal.app/`:
- `credentials.json` — persisted sessions (tokens, user, accounts)
- `config.json` — app settings
- `osrs/` — extracted OSRS official client (.app bundle)

**Game data** (fallback java -jar only) lives in `~/.nexusportal/`:
- `jre/` — auto-downloaded JRE 21 from Adoptium (if no system Java found)
- `runelite.jar` — cached RuneLite launcher JAR
- `runelite_asset_id.txt` — GitHub asset ID for update checking
- `.runelite/` — RuneLite's own data (created by RuneLite when `user.home` points here)

When using the standalone RuneLite.app (Strategy 1), RuneLite stores its data
in the user's real `~/.runelite/` directory (no `user.home` override needed).

## Data Structures

### Session (Rust: `auth::Session`)
```
{
  user: { id, user_id, display_name, suffix },
  accounts: [{ account_id, display_name }],
  tokens: { access_token, id_token, refresh_token, sub, expiry },
  session_id: string
}
```

### AppConfig (Rust: `config::AppConfig`)
```
{
  selected_user_id: Option<String>,
  close_after_launch: bool
}
```

## Tauri IPC Commands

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

## Tauri Events (backend → frontend)

| Event | Payload | Description |
|---|---|---|
| `auth-success` | `()` | Login completed; frontend should call `get_sessions()` |
| `auth-error` | `String` | Login failed with error message |

## Reference: Bolt Source Code

Bolt has moved to Codeberg: https://codeberg.org/Adamcake/Bolt
The GitHub mirror (archived): https://github.com/Adamcake/Bolt

Key Bolt source files we referenced:
- `app/src/lib/Services/AuthService.ts` — OAuth2 PKCE flow
- `app/src/lib/Services/BoltService.ts` — session management
- `app/src/lib/Services/UserService.ts` — user profile/accounts API
- `app/src/lib/Util/Functions.ts` — game client download & launch logic
- `app/src/AuthApp.svelte` — the two-step auth popup logic
- `app/src/lib/State/Bolt.ts` — environment config
- `src/browser/app.cxx` — contains base64-encoded Jagex API URLs (the `Execute` function)
- `src/browser/window_launcher.cxx` — internal API routing, URL building
- `src/browser/window_launcher_posix.cxx` — game launching (fork+exec), Java discovery
- `app/README.md` — documents the internal API between frontend and backend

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

## Known Issues / Bugs to Fix

1. **Session re-establishment after token refresh** — When tokens are refreshed on startup, we update the `access_token`/`id_token`/`refresh_token` but keep the old `session_id`. The game-session API requires a *consent* `id_token` (from the two-step OAuth2 flow) which can’t be obtained from a token refresh alone. If the old `session_id` has expired, the user will need to re-login. A future improvement could attempt to re-obtain the session_id after refresh.

2. **`on_navigation` fragment handling** — Some WebView implementations may strip URL fragments before passing them to `on_navigation`. If step 2 consent redirect fails to capture the id_token, this could be the cause. Fallback logic exists but may need testing.

3. **RuneLite.app not installed** — If the user doesn't have the standalone RuneLite.app in `/Applications/`, we fall back to `java -jar`. If no system Java is found, we auto-download JRE 21 from Adoptium.

## Lessons Learned

- **Java 21 now works with RuneLite.** Bolt's Flatpak bundles OpenJDK 21, confirming the older LWJGL 3.3.2 incompatibility has been resolved. We auto-download JRE 21 when no system Java is available.
- **Child process detachment is critical on Linux.** Without `setsid()` and stripping GTK/D-Bus env vars, RuneLite's process can trigger D-Bus activation of the NexusPortal GTK app, opening duplicate windows. Bolt handles this via `fork()` + `setsid()` in the SETUPCHILD macro.
- **`--launch-mode=REFLECT`** tells RuneLite to load the client in the same JVM via reflection instead of spawning a child JVM. This simplifies process management and avoids a second process inheriting problematic environment.
- **The official Jagex Launcher doesn't use `java -jar`.** It detects the standalone RuneLite.app in `/Applications/` and launches the native binary directly. Confirmed via Jagex Launcher logs at `~/Library/Application Support/Jagex Launcher/logs/`.
- **Immutable Linux distros (Bazzite, SteamOS) don't have system Java.** Auto-downloading a portable JRE is essential for these platforms.

## Roadmap

- **Phase 2**: Token refresh on startup ✅, game client updates handled by RuneLite itself ✅
- **Phase 3**: Official OSRS client via Direct6 CDN, RS3 support, HDOS support  
- **Phase 4**: Windows/Linux support, auto-updates
- **Phase 5**: Plugin system (optional, low priority)

## Dev Commands

```bash
# Install dependencies
npm install

# Run in dev mode
npm run tauri dev

# Build release
npm run tauri build

# Check Rust compilation only
cd src-tauri && cargo check

# View logs (set RUST_LOG for verbosity)
RUST_LOG=info npm run tauri dev
```
