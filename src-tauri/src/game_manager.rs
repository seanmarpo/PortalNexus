use log::{error, info, warn};
use serde::Deserialize;
use std::fs;
use std::path::PathBuf;
use std::process::Command;

// ---------------------------------------------------------------------------
// Game data directory (used only by the java -jar fallback path)
// ---------------------------------------------------------------------------

/// Returns a short, space-free directory for game client data.
///
/// Only used when launching via `java -jar runelite.jar` (fallback path).
/// The primary path (standalone RuneLite.app) uses the user's real HOME.
fn game_data_dir() -> Result<PathBuf, String> {
    let home = dirs::home_dir().ok_or("Could not determine home directory")?;
    let dir = home.join(".nexusportal");
    if !dir.exists() {
        fs::create_dir_all(&dir)
            .map_err(|e| format!("Failed to create game data directory: {e}"))?;
    }
    Ok(dir)
}

// ---------------------------------------------------------------------------
// Java discovery
// ---------------------------------------------------------------------------

/// Find a compatible Java binary for RuneLite.
///
/// RuneLite requires Java 11 or 17.  LWJGL 3.3.2's native libraries crash
/// on Java 21+ (dispatch.c LOAD_ERROR assertion).  We therefore try hard to
/// find Java 17 first, then 11, before falling back to whatever is available.
///
/// Search order:
/// 1. JRE bundled with the standalone RuneLite.app (macOS only, guaranteed compatible)
/// 2. `/usr/libexec/java_home -v 17` (macOS – request Java 17 specifically)
/// 3. `/usr/libexec/java_home -v 11` (macOS – request Java 11 as fallback)
/// 2–3. `/usr/lib/jvm/java-{17,11}-openjdk*/bin/java` (Linux – Debian/Ubuntu/Arch/Fedora)
/// 4. `JAVA_HOME/bin/java` if set
/// 5. `/usr/libexec/java_home` (macOS – system default, last resort)
/// 5. `/usr/lib/jvm/default{,-java}/bin/java` (Linux – system default symlinks)
/// 6. Common Homebrew paths (macOS) / Snap + system paths (Linux)
/// 7. `java` in PATH
fn find_compatible_java() -> Result<String, String> {
    // 1. JRE bundled with RuneLite.app (macOS only, Java 17, guaranteed compatible)
    #[cfg(target_os = "macos")]
    {
        let runelite_jre =
            PathBuf::from("/Applications/RuneLite.app/Contents/Resources/jre/bin/java");
        if runelite_jre.exists() {
            info!(
                "Found compatible Java from RuneLite.app bundle: {}",
                runelite_jre.display()
            );
            return Ok(runelite_jre.to_string_lossy().into_owned());
        }
    }

    // 2–3. macOS: request a specific compatible version via /usr/libexec/java_home
    #[cfg(target_os = "macos")]
    {
        for version in &["17", "11"] {
            if let Ok(output) = Command::new("/usr/libexec/java_home")
                .args(["-v", version])
                .output()
            {
                if output.status.success() {
                    let home = String::from_utf8_lossy(&output.stdout).trim().to_string();
                    let candidate = PathBuf::from(&home).join("bin").join("java");
                    if candidate.exists() {
                        info!(
                            "Found Java {} via /usr/libexec/java_home: {}",
                            version,
                            candidate.display()
                        );
                        return Ok(candidate.to_string_lossy().into_owned());
                    }
                }
            }
        }
    }

    // 2–3. Linux: check well-known JVM paths for Java 17 and 11
    #[cfg(target_os = "linux")]
    {
        let linux_jvm_paths = [
            "/usr/lib/jvm/java-17-openjdk-amd64/bin/java",
            "/usr/lib/jvm/java-17-openjdk/bin/java",
            "/usr/lib/jvm/java-17/bin/java",
            "/usr/lib/jvm/java-11-openjdk-amd64/bin/java",
            "/usr/lib/jvm/java-11-openjdk/bin/java",
            "/usr/lib/jvm/java-11/bin/java",
        ];
        for path in &linux_jvm_paths {
            let p = PathBuf::from(path);
            if p.exists() {
                info!("Found compatible Java at: {path}");
                return Ok(path.to_string());
            }
        }
    }

    // 4. JAVA_HOME (user override – they presumably know what they're doing)
    if let Ok(java_home) = std::env::var("JAVA_HOME") {
        let candidate = PathBuf::from(&java_home).join("bin").join("java");
        if candidate.exists() {
            warn!(
                "Using JAVA_HOME ({java_home}) – may not be compatible with RuneLite if not Java 11/17"
            );
            return Ok(candidate.to_string_lossy().into_owned());
        }
        warn!("JAVA_HOME is set ({java_home}) but bin/java not found there");
    }

    // 5. macOS: system default (might be Java 21+, which can cause issues)
    #[cfg(target_os = "macos")]
    {
        if let Ok(output) = Command::new("/usr/libexec/java_home").output() {
            if output.status.success() {
                let home = String::from_utf8_lossy(&output.stdout).trim().to_string();
                let candidate = PathBuf::from(&home).join("bin").join("java");
                if candidate.exists() {
                    warn!(
                        "Falling back to system default Java: {} – RuneLite may crash if this is Java 21+",
                        candidate.display()
                    );
                    return Ok(candidate.to_string_lossy().into_owned());
                }
            }
        }
    }

    // 5. Linux: system default JVM symlinks (version unknown)
    #[cfg(target_os = "linux")]
    {
        let linux_defaults = [
            "/usr/lib/jvm/default-java/bin/java",
            "/usr/lib/jvm/default/bin/java",
        ];
        for path in &linux_defaults {
            let p = PathBuf::from(path);
            if p.exists() {
                warn!("Falling back to system default Java: {path} – RuneLite may crash if this is Java 21+");
                return Ok(path.to_string());
            }
        }
    }

    // 6. Well-known paths (Homebrew on Apple Silicon, Homebrew on Intel, system)
    #[cfg(target_os = "macos")]
    let well_known: &[&str] = &[
        "/opt/homebrew/opt/openjdk@17/bin/java",
        "/opt/homebrew/opt/openjdk@11/bin/java",
        "/opt/homebrew/opt/openjdk/bin/java",
        "/opt/homebrew/bin/java",
        "/usr/local/opt/openjdk@17/bin/java",
        "/usr/local/opt/openjdk@11/bin/java",
        "/usr/local/opt/openjdk/bin/java",
        "/usr/local/bin/java",
        "/usr/bin/java",
    ];
    // 6. Well-known paths (Snap, system binary)
    #[cfg(target_os = "linux")]
    let well_known: &[&str] = &["/snap/openjdk/current/jdk/bin/java", "/usr/bin/java"];
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    let well_known: &[&str] = &["/usr/bin/java"];
    for path in well_known {
        let p = PathBuf::from(path);
        if p.exists() {
            // Skip shim scripts (real binaries are > 100 KB)
            if let Ok(meta) = fs::metadata(&p) {
                if meta.len() > 1024 {
                    info!("Found Java at well-known path: {path}");
                    return Ok(path.to_string());
                }
            }
        }
    }

    // 7. Last resort
    warn!("Falling back to 'java' from PATH – version unknown");
    Ok("java".to_string())
}

// ---------------------------------------------------------------------------
// RuneLite
// ---------------------------------------------------------------------------

/// Well-known location for the standalone RuneLite.app on macOS.
#[cfg(target_os = "macos")]
const RUNELITE_APP_PATH: &str = "/Applications/RuneLite.app";

/// Path where we cache the RuneLite jar (fallback path only).
fn runelite_jar_path() -> Result<PathBuf, String> {
    Ok(game_data_dir()?.join("runelite.jar"))
}

/// Path where we persist the last-seen RuneLite release asset ID.
fn runelite_asset_id_path() -> Result<PathBuf, String> {
    Ok(game_data_dir()?.join("runelite_asset_id.txt"))
}

#[derive(Debug, Deserialize)]
struct GitHubAsset {
    id: u64,
    name: String,
    browser_download_url: String,
}

#[derive(Debug, Deserialize)]
struct GitHubRelease {
    assets: Vec<GitHubAsset>,
}

/// Ensure the latest RuneLite jar is on disk and return its path.
async fn ensure_runelite_jar() -> Result<PathBuf, String> {
    let jar = runelite_jar_path()?;
    let id_file = runelite_asset_id_path()?;

    let client = reqwest::Client::builder()
        .user_agent("NexusPortal/0.1")
        .build()
        .map_err(|e| format!("Failed to build HTTP client: {e}"))?;

    info!("Checking RuneLite releases on GitHub…");
    let releases: Vec<GitHubRelease> = client
        .get("https://api.github.com/repos/runelite/launcher/releases")
        .send()
        .await
        .map_err(|e| format!("GitHub releases request failed: {e}"))?
        .json()
        .await
        .map_err(|e| format!("Failed to parse GitHub releases: {e}"))?;

    let latest = releases
        .first()
        .ok_or("No releases found for runelite/launcher")?;

    let asset = latest
        .assets
        .iter()
        .find(|a| a.name.eq_ignore_ascii_case("RuneLite.jar"))
        .ok_or("RuneLite.jar asset not found in latest release")?;

    let remote_id = asset.id.to_string();

    // Check whether we already have the latest version.
    let local_id = if id_file.exists() {
        fs::read_to_string(&id_file).unwrap_or_default()
    } else {
        String::new()
    };

    if jar.exists() && local_id.trim() == remote_id {
        info!("RuneLite jar is up to date (asset id {remote_id})");
        return Ok(jar);
    }

    // Download the jar.
    info!("Downloading RuneLite.jar (asset id {remote_id})…");
    let bytes = client
        .get(&asset.browser_download_url)
        .send()
        .await
        .map_err(|e| format!("RuneLite download failed: {e}"))?
        .bytes()
        .await
        .map_err(|e| format!("Failed to read RuneLite download: {e}"))?;

    fs::write(&jar, &bytes).map_err(|e| format!("Failed to write RuneLite jar: {e}"))?;
    fs::write(&id_file, &remote_id).map_err(|e| format!("Failed to write asset id file: {e}"))?;

    info!("RuneLite.jar downloaded ({} bytes)", bytes.len());
    Ok(jar)
}

// ---------------------------------------------------------------------------
// RuneLite launch — two-strategy approach
// ---------------------------------------------------------------------------

/// Launch RuneLite with Jagex session credentials.
///
/// **Strategy 1 — Standalone RuneLite.app** (macOS only, preferred, matches Jagex Launcher):
///   If `/Applications/RuneLite.app` exists, launch its native binary directly.
///   The .app bundles its own JRE 17 and handles everything — no Java discovery
///   or user.home overrides needed.
///
/// **Strategy 2 — `java -jar runelite.jar`** (fallback, only strategy on Linux):
///   Download the RuneLite launcher JAR from GitHub and run it with a compatible
///   Java (preferring 17, then 11).  Overrides `user.home` and `HOME` to isolate
///   RuneLite data in `~/.nexusportal/`.  This matches Bolt's behaviour on Linux.
pub async fn launch_runelite(
    session_id: &str,
    character_id: &str,
    display_name: &str,
) -> Result<String, String> {
    // Strategy 1: Standalone RuneLite.app (macOS only, matches official Jagex Launcher)
    #[cfg(target_os = "macos")]
    {
        let runelite_bin = PathBuf::from(RUNELITE_APP_PATH).join("Contents/MacOS/RuneLite");

        if runelite_bin.exists() {
            info!("Found standalone RuneLite.app — launching directly (Jagex Launcher mode)");
            return launch_runelite_app(&runelite_bin, session_id, character_id, display_name);
        }

        info!("RuneLite.app not found at {RUNELITE_APP_PATH} — falling back to java -jar");
    }

    #[cfg(not(target_os = "macos"))]
    info!("Using java -jar strategy (no RuneLite.app on this platform)");

    // Strategy 2: java -jar fallback
    launch_runelite_jar(session_id, character_id, display_name).await
}

/// **Strategy 1**: Launch the standalone RuneLite.app binary (macOS only).
///
/// This is exactly what the official Jagex Launcher does:
///   - Validates the game session
///   - Clears old game launch env vars
///   - Launches `/Applications/RuneLite.app/Contents/MacOS/RuneLite`
///   - Passes JX_* env vars for session auth
///   - No arguments, no user.home override
///
/// The RuneLite.app is a native Mach-O binary that uses its bundled JRE 17.
/// It reads `Contents/Resources/config.json` for JVM args including
/// `-Drunelite.launcher.nojvm=true` (runs client in-process, no child JVM).
#[cfg(target_os = "macos")]
fn launch_runelite_app(
    runelite_bin: &PathBuf,
    session_id: &str,
    character_id: &str,
    display_name: &str,
) -> Result<String, String> {
    info!("Launching RuneLite.app binary: {}", runelite_bin.display());

    let mut cmd = Command::new(runelite_bin);
    cmd
        // Set JX environment variables for Jagex session auth
        .env("JX_SESSION_ID", session_id)
        .env("JX_CHARACTER_ID", character_id)
        .env("JX_DISPLAY_NAME", display_name)
        // Close stdin (matches Bolt's close(STDIN_FILENO))
        .stdin(std::process::Stdio::null());

    // Detach the child into its own session (matches Bolt's setsid())
    {
        use std::os::unix::process::CommandExt;
        unsafe {
            cmd.pre_exec(|| {
                libc::setsid();
                Ok(())
            });
        }
    }

    let child = cmd.spawn().map_err(|e| {
        error!("Failed to launch RuneLite.app: {e}");
        format!("Failed to launch RuneLite.app: {e}")
    })?;

    let pid = child.id();
    info!("RuneLite.app launched (pid {pid})");
    Ok(format!("RuneLite launched via RuneLite.app (pid {pid})"))
}

/// **Strategy 2**: Download RuneLite.jar and launch via `java -jar`.
///
/// Mirrors Bolt's approach:
///   java -Duser.home={data_dir} -jar runelite.jar -J-Duser.home={data_dir}
///
/// Also sets `HOME={data_dir}` (matching Bolt's `setenv("HOME", ..., true)`).
async fn launch_runelite_jar(
    session_id: &str,
    character_id: &str,
    display_name: &str,
) -> Result<String, String> {
    let jar = ensure_runelite_jar().await?;
    let java = find_compatible_java()?;
    let data_dir = game_data_dir()?;
    let user_home = data_dir.to_string_lossy().to_string();

    info!("Launching RuneLite JAR with java={java}, user.home={user_home}");

    let mut cmd = Command::new(&java);
    cmd
        // Java system property: redirect user.home so RuneLite stores data in our dir
        .arg(format!("-Duser.home={user_home}"))
        .arg("-jar")
        .arg(&jar)
        // Run the client in the same JVM via reflection instead of spawning
        // a child JVM.  This avoids a second process that could inherit
        // problematic env vars or trigger desktop activation issues.
        .arg("--launch-mode=REFLECT")
        // Override HOME so native libraries (LWJGL, Vulkan, OpenCL dispatch)
        // also use our short, space-free path.  This matches Bolt's
        // `setenv("HOME", user_home, true)` in window_launcher_posix.cxx.
        .env("HOME", &user_home)
        // Set JX environment variables for Jagex session auth
        .env("JX_SESSION_ID", session_id)
        .env("JX_CHARACTER_ID", character_id)
        .env("JX_DISPLAY_NAME", display_name)
        // Set the working directory to our data dir (matches Bolt's chdir behaviour)
        .current_dir(&data_dir)
        // Close stdin (matches Bolt's close(STDIN_FILENO))
        .stdin(std::process::Stdio::null());

    // Strip GTK/GDK/D-Bus env vars so RuneLite doesn't inherit NexusPortal's
    // desktop session identity.  Without this, the child process can trigger
    // D-Bus activation of the GTK app, opening a duplicate NexusPortal window.
    for var in [
        "GDK_BACKEND",
        "GTK_IM_MODULE",
        "GIO_LAUNCHED_DESKTOP_FILE",
        "GIO_LAUNCHED_DESKTOP_FILE_PID",
        "DESKTOP_STARTUP_ID",
        "XDG_ACTIVATION_TOKEN",
    ] {
        cmd.env_remove(var);
    }

    // On Unix, detach the child into its own session (setsid) so it is fully
    // independent of NexusPortal's process group.  This matches Bolt's
    // `setsid()` call in the SETUPCHILD macro.
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        // SAFETY: setsid() is async-signal-safe and has no failure mode
        // that would leave the child in a broken state.
        unsafe {
            cmd.pre_exec(|| {
                libc::setsid();
                Ok(())
            });
        }
    }

    let child = cmd.spawn().map_err(|e| {
        error!("Failed to launch RuneLite: {e}");
        format!("Failed to launch RuneLite: {e}. Is Java 17 installed?")
    })?;

    let pid = child.id();
    info!("RuneLite launched via java -jar (pid {pid})");
    Ok(format!("RuneLite launched via java -jar (pid {pid})"))
}
