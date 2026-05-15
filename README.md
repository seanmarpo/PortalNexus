<p align="center">
  <img src="src/portalnexus-logo.png" alt="PortalNexus" width="128" />
</p>

# PortalNexus

An open-source alternative launcher for Old School RuneScape (OSRS) via [RuneLite](https://runelite.net/), built with [Tauri v2](https://tauri.app/) (Rust backend + vanilla JS frontend). Inspired by [Bolt](https://codeberg.org/Adamcake/Bolt), but reimplemented from scratch using Tauri instead of CEF.

## Why PortalNexus?

- **Lightweight.** Uses the native system WebView instead of bundling Chromium. ~10MB app vs ~150MB+ for CEF-based launchers.
- **Cross-platform.** First-class support for macOS, Linux, and Windows.
- **Rust backend.** Tauri IPC for a fast, memory-safe backend with no C++ dependencies.
- **Portable Java.** If no system Java is found, a JRE 21 is automatically downloaded from [Eclipse Adoptium](https://adoptium.net/). Works out of the box on immutable distros like Bazzite and SteamOS, or Windows machines without Java.

## Features

- Jagex Account login via OAuth2 PKCE (two-step flow handled automatically)
- Multi-account support with character selection
- Session persistence and automatic token refresh on startup
- RuneLite download and launch (RuneLite.app on macOS, RuneLite.exe on Windows, java -jar fallback on all platforms)
- Automatic JRE 21 download if no system Java is found
- JRE update checking via Adoptium API
- SHA-256 integrity verification for downloaded JRE and RuneLite files
- OSRS news feed with thumbnail cards (6-hour cache)
- PSA banner for maintenance/downtime messages
- Dark-themed UI with arrow-key navigable news carousel
- Configurable "close after launch" behavior

## Privacy

PortalNexus is built with user privacy as a core principle:

- **No telemetry.** PortalNexus does not collect, transmit, or store any analytics, usage data, or telemetry of any kind.
- **RuneLite telemetry disabled.** When launching RuneLite, PortalNexus passes the `--disable-telemetry` flag to opt out of RuneLite's built-in telemetry.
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

See [CONTRIBUTING.md](CONTRIBUTING.md) for development setup, building, project structure, and release workflow.

## Roadmap

- [x] Jagex OAuth2 login with PKCE
- [x] Multi-account support and session persistence
- [x] RuneLite download and launch (macOS + Linux)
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

All PortalNexus data is stored in `~/.portalnexus/` on every platform. This includes saved sessions, app configuration, logs, the auto-downloaded JRE, and cached RuneLite files. To completely remove PortalNexus data from your system, uninstall the app and delete this directory.

## Disclaimer

PortalNexus is an unofficial third-party project. It is not affiliated with Jagex or any of the games it interacts with. It does not modify or automate gameplay. It downloads and runs unmodified game clients.

## License

MIT
