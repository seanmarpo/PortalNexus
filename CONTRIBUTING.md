# Contributing to PortalNexus

## Prerequisites

- [Rust](https://rustup.rs/) (stable)
- [Node.js](https://nodejs.org/) (LTS, managed via `.nvmrc`)
- [Java 11+](https://adoptium.net/) (for RuneLite; auto-downloaded if not found)

## Development

```bash
# Use the correct Node version
nvm use

# Install JS dependencies (exact versions from package-lock.json)
npm ci

# Run in development mode
npm run tauri dev

# Check Rust compilation only
cd src-tauri && cargo check
```

## Building

```bash
npm run tauri build
```

Build outputs:
- macOS: `src-tauri/target/release/bundle/macos/PortalNexus.app`
- macOS DMG: `src-tauri/target/release/bundle/dmg/PortalNexus_<version>_aarch64.dmg`
- Linux: `src-tauri/target/release/bundle/appimage/PortalNexus_<version>_amd64.AppImage`
- Windows: `src-tauri/target/release/bundle/nsis/PortalNexus_<version>_x64-setup.exe`

## Project Structure

```
PortalNexus/
├── src/                          # Frontend (vanilla JS, no framework)
│   ├── index.html                # Main UI layout
│   ├── main.js                   # App logic, state, rendering, IPC calls
│   └── styles.css                # Dark theme styles
├── src-tauri/                    # Rust backend (Tauri v2)
│   ├── src/
│   │   ├── lib.rs                # Tauri setup, state management, IPC commands
│   │   ├── auth.rs               # OAuth2 PKCE, token exchange, session management
│   │   ├── credentials.rs        # Session metadata (credentials.json) + keyring fallback tracking
│   │   ├── keyring_store.rs      # OS keyring token storage (single / chunked formats)
│   │   ├── config.rs             # App configuration persistence
│   │   ├── game_manager.rs       # Java discovery, RuneLite download and launch
│   │   ├── github.rs             # GitHub Releases API client (RuneLite downloads)
│   │   ├── http.rs               # Shared HTTP clients and timeouts
│   │   ├── paths.rs              # Data directory and private (0600) file helpers
│   │   ├── jagex_env.rs          # Jagex API URL constants
│   │   └── logging.rs            # Dual-output logging (stderr + file) with rotation
│   ├── capabilities/default.json # Tauri permissions
│   ├── Cargo.toml
│   └── tauri.conf.json
├── scripts/                      # Development and release scripts
│   ├── bump-version.sh           # Bump version across all manifest files
│   ├── update-deps.sh            # Update dependencies within safe semver ranges
│   └── release.sh                # Bump version, commit, tag, and push
├── .github/workflows/build.yml   # CI: builds on tagged releases, publishes to GitHub Releases
├── .nvmrc                        # Node.js version (LTS)
└── package.json
```

## Adding a Tauri command

App commands are permission-checked. When you add a `#[tauri::command]`:

1. Register it in `generate_handler!` in `src-tauri/src/lib.rs`.
2. Add its name to `COMMANDS` in `src-tauri/build.rs`.
3. Grant it to the main window in `src-tauri/capabilities/default.json` as `allow-<command-name>` (underscores become dashes, e.g. `get_sessions` → `allow-get-sessions`).

If you skip step 2 or 3, calls from the UI fail with a "not allowed" error.

Never return tokens or the game session ID to the frontend. Look them up in the backend instead.

## Scripts

### `./scripts/update-deps.sh`

Updates all Cargo and npm dependencies within their existing semver-compatible ranges. Does not modify `Cargo.toml` or `package.json`, only the lockfiles. If breaking upgrades are available, an info message is printed.

```bash
./scripts/update-deps.sh            # update everything
./scripts/update-deps.sh --cargo    # Cargo only
./scripts/update-deps.sh --npm      # npm only
```

### `./scripts/bump-version.sh`

Bumps the version in `package.json`, `src-tauri/Cargo.toml`, and `src-tauri/tauri.conf.json` simultaneously.

```bash
./scripts/bump-version.sh patch     # 0.1.0 -> 0.1.1
./scripts/bump-version.sh minor     # 0.1.0 -> 0.2.0
./scripts/bump-version.sh major     # 0.1.0 -> 1.0.0
./scripts/bump-version.sh 2.0.0     # set an explicit version
```

### `./scripts/release.sh`

Bumps the version, runs `cargo check`, commits, tags with `v<version>`, and pushes. The tag push triggers CI to build and publish a GitHub Release.

```bash
./scripts/release.sh patch
```

## CI / Releases

The GitHub Actions workflow (`.github/workflows/build.yml`) runs when a version tag matching `v*` is pushed. It:

1. Builds the Linux AppImage on `ubuntu-24.04`
2. Builds the macOS DMG on `macos-latest` (with ad-hoc code signing)
3. Builds the Windows NSIS installers (x64 and ARM64) on `windows-latest`
4. Creates a GitHub Release with auto-generated release notes, attaches all artifacts, and publishes a `SHA256SUMS` file

The workflow can also be run manually from the Actions tab (`workflow_dispatch`); manual runs build artifacts but do not publish a release.

Typical release flow:

```bash
./scripts/release.sh patch
# CI picks up the v* tag automatically
```

## How It Works

**Login.** Opens a WebView to Jagex's OAuth2 page. After the user authenticates, the redirect is intercepted and the auth code is exchanged for tokens in Rust. A second consent step obtains the game-session token. All of this happens automatically.

**Session management.** Tokens are persisted locally and refreshed on startup if they're close to expiry. Multiple Jagex accounts can be signed in at once.

**Game launch.** When you click Play, RuneLite is downloaded (if needed) and launched with the selected account's session credentials. On macOS, the standalone RuneLite.app is preferred if installed. On Linux (or as a fallback), `java -jar runelite.jar` is used. If no system Java is found, a portable JRE 21 is downloaded automatically from Adoptium (~45 MB, one-time).

**Integrity verification.** Downloaded files (RuneLite.jar and the auto-downloaded JRE) are verified using SHA-256 checksums. After each download, a hash is computed and stored alongside the file. On subsequent launches, the hash is re-verified to detect any on-disk tampering. If a mismatch is detected, the file is re-downloaded automatically.
