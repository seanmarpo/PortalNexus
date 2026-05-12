# NexusPortal

An open-source alternative launcher for Old School RuneScape, built with [Tauri](https://tauri.app/) (Rust + vanilla JS). macOS first, with cross-platform support planned.

Inspired by [Bolt](https://codeberg.org/Adamcake/Bolt), but reimplemented from scratch using Tauri instead of CEF.

## Features

- **Jagex Account Login** — OAuth2 PKCE authentication via Jagex's official auth flow
- **Multi-Account Support** — Sign into multiple Jagex accounts, switch between them
- **RuneLite** — Automatically downloads and launches the latest RuneLite
- **Session Persistence** — Credentials are saved locally and restored on restart
- **Lightweight** — No bundled Chromium; uses the native system WebView (~10MB vs ~150MB+)

## Screenshots

_Coming soon_

## Getting Started

### Prerequisites

- [Rust](https://rustup.rs/) (stable)
- [Node.js](https://nodejs.org/) (v18+)
- [Java 17+](https://adoptium.net/) (required to run RuneLite)

### Development

```bash
# Install JS dependencies
npm install

# Run in development mode (hot-reload)
npm run tauri dev
```

### Building

```bash
# Build a release .app and .dmg
npm run tauri build
```

The built app will be at `src-tauri/target/release/bundle/macos/NexusPortal.app`.

## Project Structure

```
NexusPortal/
├── src/                        # Frontend (vanilla JS)
│   ├── index.html              # Main UI
│   ├── main.js                 # App logic
│   └── styles.css              # Dark theme styles
├── src-tauri/                  # Rust backend
│   ├── src/
│   │   ├── lib.rs              # Tauri entry point & commands
│   │   ├── auth.rs             # OAuth2 PKCE flow
│   │   ├── credentials.rs      # Session persistence
│   │   ├── config.rs           # App configuration
│   │   ├── game_manager.rs     # Game download & launch
│   │   └── jagex_env.rs        # Jagex API constants
│   ├── Cargo.toml
│   └── tauri.conf.json
└── package.json
```

## Architecture

```
┌────────────────────────────────────────────────┐
│              NexusPortal (Tauri v2)              │
├──────────────────┬─────────────────────────────┤
│   Frontend       │   Backend (Rust)            │
│   (WebView)      │                             │
│                  │   auth.rs ─── OAuth2 PKCE   │
│   index.html     │   credentials.rs ─── Store  │
│   main.js    ◄──►│   config.rs ─── Settings    │
│   styles.css IPC │   game_manager.rs ─ Launch  │
│                  │   jagex_env.rs ── Constants  │
└──────────────────┴─────────────────────────────┘
```

## How It Works

1. **Login**: Opens a WebView window to Jagex's OAuth2 page. After authentication, the redirect is intercepted and the auth code is exchanged for tokens entirely in Rust.

2. **Session**: The tokens are used to obtain a game session ID and fetch the user's characters/accounts from Jagex's API.

3. **Launch**: When you click "Play", the selected game client is downloaded (if needed) and launched with the appropriate Jagex session variables.

## Roadmap

- [x] Phase 1: Project scaffold + Jagex OAuth2 login + RuneLite/OSRS launching
- [x] Phase 2: Token refresh on startup, update checking for game clients
- [ ] Phase 3: RS3 support, HDOS support
- [ ] Phase 4: Windows/Linux support, auto-updates
- [ ] Phase 5: Plugin system (optional)

## Disclaimer

NexusPortal is an unofficial third-party project and is not affiliated with Jagex or any of the games it interacts with. It does NOT modify or automate gameplay — it simply downloads and runs unmodified game clients.

## License

MIT
