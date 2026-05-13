<p align="center">
  <img src="src/nexusportal-logo.png" alt="NexusPortal" width="128" />
</p>

# NexusPortal

An open-source alternative launcher for Old School RuneScape (OSRS), built with [Tauri v2](https://tauri.app/) (Rust backend + vanilla JS frontend). Inspired by [Bolt](https://codeberg.org/Adamcake/Bolt), but reimplemented from scratch using Tauri instead of CEF.

## Why NexusPortal?

- **Lightweight.** Uses the native system WebView instead of bundling Chromium. ~10MB app vs ~150MB+ for CEF-based launchers.
- **macOS support.** Bolt doesn't support macOS. NexusPortal does.
- **Rust backend.** Tauri IPC instead of an internal HTTP API. No C++.
- **Portable Java.** If no system Java is found, a JRE 21 is automatically downloaded from [Eclipse Adoptium](https://adoptium.net/). Works out of the box on immutable distros like Bazzite and SteamOS.

## Features

- Jagex Account login via OAuth2 PKCE (two-step flow handled automatically)
- Multi-account support with character selection
- Session persistence and automatic token refresh on startup
- RuneLite download and launch (standalone .app on macOS, java -jar on Linux)
- OSRS news feed with thumbnail cards (6-hour cache)
- PSA banner for maintenance/downtime messages
- Dark-themed UI
- Configurable "close after launch" behavior

## Supported Platforms

| Platform | Status | Build Output |
|----------|--------|--------------|
| macOS    | Supported | `.app` / `.dmg` |
| Linux    | Supported | `.AppImage` |
| Windows  | Not yet | Planned |

## Download

Grab the latest release for your platform from the [releases page](https://github.com/seanmarpo/NexusPortal/releases).

- **macOS** - download the `.dmg`
- **Linux** - download the `.AppImage`

## Contributing

See [CONTRIBUTING.md](CONTRIBUTING.md) for development setup, building, project structure, and release workflow.

## Roadmap

- [x] Jagex OAuth2 login with PKCE
- [x] Multi-account support and session persistence
- [x] RuneLite download and launch (macOS + Linux)
- [x] Token refresh on startup
- [x] OSRS news feed and PSA banner
- [x] GitHub Actions CI with automated releases
- [ ] Windows support
- [ ] RS3 / HDOS support
- [ ] Flatpak packaging
- [ ] Auto-updates for the launcher itself

## Disclaimer

NexusPortal is an unofficial third-party project. It is not affiliated with Jagex or any of the games it interacts with. It does not modify or automate gameplay. It downloads and runs unmodified game clients.

## License

MIT
