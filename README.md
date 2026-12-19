<p align="center">
  <img src="src/portalnexus-logo.png" alt="PortalNexus" width="128" />
</p>

# PortalNexus

An open-source alternative launcher for Old School RuneScape (OSRS) via [RuneLite](https://runelite.net/), built with [Tauri v2](https://tauri.app/) (Rust backend + vanilla JS frontend). Inspired by [Bolt](https://codeberg.org/Adamcake/Bolt).

## Why PortalNexus?

- **Lightweight.** Uses the native system WebView instead of bundling Chromium. ~10MB app vs ~150MB+ for CEF-based launchers.
- **Cross-platform.** First-class support for macOS, Linux, and Windows.
- **Rust backend.** Tauri IPC for a fast, memory-safe backend with no C++ dependencies.
- **Portable Java.** If no system Java is found, a JRE 21 is automatically downloaded from [Eclipse Adoptium](https://adoptium.net/). Works out of the box on immutable distros like Bazzite and SteamOS, or Windows machines without Java.

## Features

- Jagex Account login via OAuth2 PKCE (two-step flow handled automatically)
- Multi-account support with character selection
- Session persistence with secure OS keyring storage and automatic token refresh on startup
- RuneLite download and launch (RuneLite.app on macOS, RuneLite.exe on Windows, java -jar fallback on all platforms)
- Automatic JRE 21 download if no system Java is found
- JRE update checking via Adoptium API
- SHA-256 integrity verification for all downloaded files (JRE archives, RuneLite JAR)
- Streaming downloads with incremental checksum validation
- OSRS news feed with thumbnail cards (6-hour cache)
- PSA banner for maintenance/downtime messages (visibility-aware polling)
- Dark-themed UI with GPU-accelerated, arrow-key navigable news carousel
- Configurable "close after launch" behavior
- Maintenance tools in Settings: reinstall RuneLite or Java, and launch RuneLite in safe mode
- Single instance: opening PortalNexus again focuses the window that's already running

## Security

PortalNexus takes security seriously. Below is an overview of the measures in place to protect your credentials and data.

### Credential Storage

- **OS keyring for tokens.** OAuth2 tokens (`access_token`, `id_token`, `refresh_token`) are stored in your operating system's native credential store — macOS Keychain, Windows Credential Manager, or Linux Secret Service (GNOME Keyring / KWallet). Tokens are never written to disk in plaintext when a keyring is available.
- **Visible fallback.** If the keyring is unavailable (e.g., headless Linux, missing secret-service daemon) or refuses a write, tokens fall back to the on-disk `credentials.json` file (owner-only permissions, but unencrypted). PortalNexus shows a warning banner when this happens, explains how to fix it for your OS, and moves the tokens back into the keyring as soon as it works again (or when you click **Retry**).
- **Automatic migration.** Sessions saved in the legacy format (tokens in JSON) are automatically migrated to the keyring on first load.

### Token Isolation

- **Credentials never reach the frontend.** The Rust backend strips OAuth tokens and the game session ID before sending session data to the WebView. The frontend only receives non-secret identifiers needed for the UI.
- **Auth window sandboxed.** The OAuth2 login window has no IPC capabilities — Jagex's login page cannot invoke any Tauri commands or access app state.

### Download Integrity

- **Streaming SHA-256 verification.** Both the JRE archive and RuneLite JAR are downloaded as a stream, with SHA-256 computed incrementally during the download. The checksum is verified against the upstream-provided digest before the file is moved into place.
- **Local integrity checks.** On subsequent launches, cached files are re-verified against stored SHA-256 hashes. If a hash mismatch is detected (corruption, partial write), the file is automatically re-downloaded.
- **HTTPS-only downloads.** The app explicitly rejects any download URL that does not use HTTPS.
- **HTTPS-only external links.** News article links from the RSS feed are only opened in the system browser if they use HTTPS.

### File System Hardening

- **Restrictive directory permissions.** The `~/.portalnexus/` data directory is created with mode `0700` on Unix (owner-only access).
- **Restrictive file permissions.** All files (credentials, config, logs, hashes) are created with mode `0600` on Unix (owner-only read/write).
- **Windows.** Default ACLs inherited from the user's home directory are used, which are typically user-only.

### Content Security Policy

- The main window enforces a strict CSP: `default-src 'self'`, `script-src 'self'`, `img-src 'self' https://cdn.runescape.com`, `base-uri 'self'`. No inline scripts, no external script sources, no data URIs.

### Process Isolation

- **Child process detachment.** Launched game clients are fully detached from PortalNexus (`setsid()` on Unix, `CREATE_NEW_PROCESS_GROUP` on Windows) so the launcher can be closed independently.
- **Stdin closed.** Game client stdin is closed to prevent any interaction channel back to the launcher.
- **Environment sanitized.** On Linux, GTK/GDK and AppImage environment variables are stripped from the child process to prevent D-Bus activation of duplicate launcher windows.

### OAuth2

- **PKCE (S256).** The login flow uses Proof Key for Code Exchange with SHA-256 challenges, preventing authorization code interception.
- **Nonce validation.** The consent step's `id_token` is validated against a cryptographically random nonce to prevent replay attacks.

## Privacy

PortalNexus is built with user privacy as a core principle:

- **No telemetry.** PortalNexus does not collect, transmit, or store any analytics, usage data, or telemetry of any kind.
- **RuneLite telemetry disabled.** Every RuneLite launch, including safe mode, passes the `--disable-telemetry` flag to opt out of RuneLite's built-in telemetry.
- **No third-party tracking.** There are no analytics SDKs, tracking pixels, or external data collection services.
- **Local-only data.** All session data, credentials, and configuration are stored locally on your machine — nothing is sent to any server other than Jagex's own authentication and game servers.
- **Open source.** Every line of code is auditable. You can verify exactly what the launcher does.

## Supported Platforms

| Platform | Status | Build Output |
|----------|--------|--------------|
| macOS    | Supported | `.dmg` |
| Linux    | Supported | `.AppImage` |
| Windows  | Supported | `.exe` (NSIS installer) |

## Download

Grab the latest release for your platform from the [releases page](https://github.com/seanmarpo/PortalNexus/releases).

- **macOS** - download the `.dmg`
- **Linux** - download the `.AppImage`
- **Windows** - download the `.exe` installer

## Contributing

See [CONTRIBUTING.md](CONTRIBUTING.md) for development setup, building, project structure, and release workflow. To report a security issue, see [SECURITY.md](SECURITY.md).

## Roadmap

- [x] Jagex OAuth2 login with PKCE
- [x] Multi-account support and session persistence
- [x] RuneLite download and launch
- [x] Token refresh on startup
- [x] OSRS news feed and PSA banner
- [x] GitHub Actions CI with automated releases
- [x] SHA-256 integrity verification for downloaded files
- [x] JRE update support
- [x] Windows support
- [ ] RS3 / HDOS support
- [ ] Flatpak packaging
- [ ] Auto-updates for the launcher itself

## Data Location

All PortalNexus data is stored in `~/.portalnexus/` on every platform. This includes saved sessions, app configuration, logs, the auto-downloaded JRE, and cached RuneLite files.

Sensitive OAuth2 tokens are stored separately in the OS keyring (macOS Keychain, Windows Credential Manager, Linux Secret Service) under the service name `com.portalnexus.launcher`.

To completely remove PortalNexus data from your system:
1. Uninstall the app.
2. Delete `~/.portalnexus/`.
3. Remove keyring entries for the service `com.portalnexus.launcher` (Keychain Access on macOS, Credential Manager on Windows, Seahorse or `secret-tool` on Linux). Signing out of each account in the app first removes them for you. These entries hold login tokens, so delete them rather than leaving them behind.

## Disclaimers

### No Affiliation with Jagex

PortalNexus is an unofficial third-party project. It is not affiliated with Jagex or any of the games it interacts with. It does not modify or automate gameplay. It downloads and runs unmodified game clients.

### AI Generated Code

PortalNexus was developed using AI-assisted tools. You are welcome and encouraged to review the codebase for transparency.

## License

[MIT](LICENSE)
