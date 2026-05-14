use log::{error, info, warn};
use serde::Deserialize;
use sha2::{Digest, Sha256};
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
    let dir = home.join(".portalnexus");
    if !dir.exists() {
        fs::create_dir_all(&dir)
            .map_err(|e| format!("Failed to create game data directory: {e}"))?;
    }
    Ok(dir)
}

// ---------------------------------------------------------------------------
// Integrity hashing helpers
// ---------------------------------------------------------------------------

/// Compute the SHA-256 hash of a file, returning the hex-encoded digest.
fn compute_file_sha256(path: &PathBuf) -> Result<String, String> {
    let bytes = fs::read(path).map_err(|e| format!("Failed to read file for hashing: {e}"))?;
    let hash = Sha256::digest(&bytes);
    let hex_str: String = hash.iter().map(|b| format!("{:02x}", b)).collect();
    Ok(hex_str)
}

/// Verify a file's SHA-256 hash matches the expected hash stored in a companion `.sha256` file.
/// Returns Ok(true) if verified, Ok(false) if hash mismatch, Err if files can't be read.
fn verify_file_hash(file_path: &PathBuf, hash_path: &PathBuf) -> Result<bool, String> {
    if !hash_path.exists() {
        return Ok(false); // No stored hash — treat as unverified
    }
    let expected = fs::read_to_string(hash_path)
        .map_err(|e| format!("Failed to read hash file: {e}"))?
        .trim()
        .to_string();
    let actual = compute_file_sha256(file_path)?;
    Ok(actual == expected)
}

/// Compute and store the SHA-256 hash of a file in a companion `.sha256` file.
fn store_file_hash(file_path: &PathBuf, hash_path: &PathBuf) -> Result<String, String> {
    let hash = compute_file_sha256(file_path)?;
    fs::write(hash_path, &hash).map_err(|e| format!("Failed to write hash file: {e}"))?;
    info!("Stored SHA-256 hash for {}: {}", file_path.display(), hash);
    Ok(hash)
}

/// Try to extract the JRE version string from the directory structure.
/// Adoptium names the extracted directory like `jdk-21.0.7+6-jre`.
fn extract_jre_version(jre_dir: &PathBuf) -> Option<String> {
    // The version.txt might already exist from a previous download
    let version_path = jre_dir.join("version.txt");
    if version_path.exists() {
        return fs::read_to_string(&version_path)
            .ok()
            .map(|s| s.trim().to_string());
    }

    // Try to read the release file that Adoptium includes
    let release_path = jre_dir.join("release");
    if release_path.exists() {
        if let Ok(content) = fs::read_to_string(&release_path) {
            for line in content.lines() {
                if line.starts_with("JAVA_VERSION=") {
                    return Some(
                        line.trim_start_matches("JAVA_VERSION=")
                            .trim_matches('"')
                            .to_string(),
                    );
                }
            }
        }
    }
    None
}

// ---------------------------------------------------------------------------
// Java discovery
// ---------------------------------------------------------------------------

/// Returns the platform-specific Java binary filename.
/// On Windows we use `javaw.exe` (no console window); on Unix, `java`.
fn java_binary_name() -> &'static str {
    if cfg!(target_os = "windows") {
        "javaw.exe"
    } else {
        "java"
    }
}

/// Find a compatible Java binary for RuneLite.
///
/// RuneLite supports Java 11, 17, and 21.  We prefer newer versions.
///
/// This function is only called from the `java -jar` fallback path
/// (Strategy 2).  When the standalone RuneLite.app is present on macOS,
/// it is launched directly and this function is never invoked.
///
/// Search order:
/// 0. Previously downloaded JRE in `~/.portalnexus/jre/` (auto-downloaded)
/// 1–2. Platform-specific versioned JVM paths (macOS: java_home, Linux: /usr/lib/jvm/)
/// 3. `JAVA_HOME/bin/java` if set
/// 4. Platform-specific system default JVM
/// 5. Common well-known paths (Homebrew on macOS, Snap on Linux)
/// 6. `java` in PATH
///
/// Returns `Err` if no Java is found anywhere (caller should auto-download).
fn find_compatible_java() -> Result<String, String> {
    let java_bin_name = java_binary_name();

    // 0-pre. Verify integrity of cached JRE before using it
    if let Ok(data_dir) = game_data_dir() {
        let cached_java_check = data_dir.join("jre").join("bin").join(java_bin_name);
        let hash_path = data_dir.join("jre").join("java.sha256");
        if cached_java_check.exists() && hash_path.exists() {
            match verify_file_hash(&cached_java_check, &hash_path) {
                Ok(true) => info!("Cached JRE integrity verified"),
                Ok(false) => {
                    warn!("Cached JRE hash mismatch — will re-download");
                    let _ = fs::remove_dir_all(data_dir.join("jre"));
                }
                Err(e) => warn!("Could not verify cached JRE hash: {e}"),
            }
        }
    }

    // 0. Check for previously auto-downloaded JRE
    if let Ok(data_dir) = game_data_dir() {
        let cached_java = data_dir.join("jre").join("bin").join(java_bin_name);
        if cached_java.exists() {
            info!("Using cached JRE: {}", cached_java.display());
            return Ok(cached_java.to_string_lossy().into_owned());
        }
    }

    // 1–2. macOS: request a specific compatible version via /usr/libexec/java_home
    #[cfg(target_os = "macos")]
    {
        for version in &["21", "17", "11"] {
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

    // 1–2. Linux: check well-known JVM paths (prefer 21, then 17, then 11)
    #[cfg(target_os = "linux")]
    {
        let linux_jvm_paths = [
            "/usr/lib/jvm/java-21-openjdk-amd64/bin/java",
            "/usr/lib/jvm/java-21-openjdk/bin/java",
            "/usr/lib/jvm/java-21/bin/java",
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

    // 1–2. Windows: check well-known Java installation directories
    #[cfg(target_os = "windows")]
    {
        let program_files_dirs = [
            "C:\\Program Files\\Eclipse Adoptium",
            "C:\\Program Files\\Java",
            "C:\\Program Files (x86)\\Java",
        ];
        for version_prefix in &["jre-21", "jdk-21", "jre-17", "jdk-17", "jre-11", "jdk-11"] {
            for base in &program_files_dirs {
                let base_path = PathBuf::from(base);
                if !base_path.exists() {
                    continue;
                }
                if let Ok(entries) = fs::read_dir(&base_path) {
                    let mut matches: Vec<_> = entries
                        .filter_map(|e| e.ok())
                        .filter(|e| e.file_name().to_string_lossy().starts_with(version_prefix))
                        .collect();
                    // Sort descending so we get the newest patch version first
                    matches.sort_by(|a, b| b.file_name().cmp(&a.file_name()));
                    for entry in matches {
                        let candidate = entry.path().join("bin").join(java_bin_name);
                        if candidate.exists() {
                            info!("Found Java at: {}", candidate.display());
                            return Ok(candidate.to_string_lossy().into_owned());
                        }
                    }
                }
            }
        }
    }

    // 3. JAVA_HOME (user override)
    if let Ok(java_home) = std::env::var("JAVA_HOME") {
        let candidate = PathBuf::from(&java_home).join("bin").join(java_bin_name);
        if candidate.exists() {
            info!("Using JAVA_HOME: {}", candidate.display());
            return Ok(candidate.to_string_lossy().into_owned());
        }
        warn!("JAVA_HOME is set ({java_home}) but bin/{java_bin_name} not found there");
    }

    // 4. macOS: system default
    #[cfg(target_os = "macos")]
    {
        if let Ok(output) = Command::new("/usr/libexec/java_home").output() {
            if output.status.success() {
                let home = String::from_utf8_lossy(&output.stdout).trim().to_string();
                let candidate = PathBuf::from(&home).join("bin").join("java");
                if candidate.exists() {
                    info!("Using system default Java: {}", candidate.display());
                    return Ok(candidate.to_string_lossy().into_owned());
                }
            }
        }
    }

    // 4. Linux: system default JVM symlinks
    #[cfg(target_os = "linux")]
    {
        let linux_defaults = [
            "/usr/lib/jvm/default-java/bin/java",
            "/usr/lib/jvm/default/bin/java",
        ];
        for path in &linux_defaults {
            let p = PathBuf::from(path);
            if p.exists() {
                info!("Using system default Java: {path}");
                return Ok(path.to_string());
            }
        }
    }

    // 5. Well-known paths (Homebrew on Apple Silicon, Homebrew on Intel, system)
    #[cfg(target_os = "macos")]
    let well_known: &[&str] = &[
        "/opt/homebrew/opt/openjdk@21/bin/java",
        "/opt/homebrew/opt/openjdk@17/bin/java",
        "/opt/homebrew/opt/openjdk@11/bin/java",
        "/opt/homebrew/opt/openjdk/bin/java",
        "/opt/homebrew/bin/java",
        "/usr/local/opt/openjdk@21/bin/java",
        "/usr/local/opt/openjdk@17/bin/java",
        "/usr/local/opt/openjdk@11/bin/java",
        "/usr/local/opt/openjdk/bin/java",
        "/usr/local/bin/java",
        "/usr/bin/java",
    ];
    // 5. Well-known paths (Snap, system binary)
    #[cfg(target_os = "linux")]
    let well_known: &[&str] = &["/snap/openjdk/current/jdk/bin/java", "/usr/bin/java"];
    #[cfg(target_os = "windows")]
    let well_known: &[&str] = &[];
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

    // 6. Check if java exists in PATH
    #[cfg(not(target_os = "windows"))]
    {
        if let Ok(output) = Command::new("which").arg("java").output() {
            if output.status.success() {
                let path = String::from_utf8_lossy(&output.stdout).trim().to_string();
                if !path.is_empty() {
                    info!("Found java in PATH: {path}");
                    return Ok(path);
                }
            }
        }
    }
    #[cfg(target_os = "windows")]
    {
        if let Ok(output) = Command::new("where.exe").arg("javaw.exe").output() {
            if output.status.success() {
                let path = String::from_utf8_lossy(&output.stdout)
                    .lines()
                    .next()
                    .unwrap_or("")
                    .trim()
                    .to_string();
                if !path.is_empty() {
                    info!("Found javaw.exe via where.exe: {path}");
                    return Ok(path);
                }
            }
        }
    }

    Err("No Java installation found".to_string())
}

// ---------------------------------------------------------------------------
// JRE auto-download
// ---------------------------------------------------------------------------

/// Download a portable JRE 21 from Eclipse Adoptium (Temurin) and cache it
/// in `~/.portalnexus/jre/`.  Returns the path to the java binary.
async fn download_jre() -> Result<String, String> {
    let data_dir = game_data_dir()?;
    let jre_dir = data_dir.join("jre");
    let java_bin = jre_dir.join("bin").join(java_binary_name());

    // Already downloaded?
    if java_bin.exists() {
        info!("Cached JRE found: {}", java_bin.display());
        return Ok(java_bin.to_string_lossy().into_owned());
    }

    // Determine platform
    let (os, arch) = platform_for_adoptium()?;

    let url = format!(
        "https://api.adoptium.net/v3/binary/latest/21/ga/{os}/{arch}/jre/hotspot/normal/eclipse"
    );

    info!("Downloading JRE 21 from Adoptium ({os}/{arch})…");

    let client = reqwest::Client::builder()
        .user_agent("PortalNexus/0.1")
        .build()
        .map_err(|e| format!("Failed to build HTTP client: {e}"))?;

    let response = client
        .get(&url)
        .send()
        .await
        .map_err(|e| format!("JRE download request failed: {e}"))?;

    if !response.status().is_success() {
        return Err(format!(
            "JRE download failed with status: {}",
            response.status()
        ));
    }

    // On Windows, Adoptium serves .zip; on Unix, .tar.gz
    // Windows 10+ has built-in tar.exe that handles both formats
    #[cfg(target_os = "windows")]
    let archive_path = data_dir.join("jre-download.zip");
    #[cfg(not(target_os = "windows"))]
    let archive_path = data_dir.join("jre-download.tar.gz");

    let bytes = response
        .bytes()
        .await
        .map_err(|e| format!("Failed to read JRE download: {e}"))?;

    info!(
        "Downloaded JRE ({} MB), extracting…",
        bytes.len() / (1024 * 1024)
    );

    fs::write(&archive_path, &bytes).map_err(|e| format!("Failed to write JRE archive: {e}"))?;

    // Extract to a temp directory first, then move into place.
    // Adoptium archives contain a top-level directory like `jdk-21.0.3+9-jre/`.
    let extract_tmp = data_dir.join("jre-extract-tmp");
    if extract_tmp.exists() {
        let _ = fs::remove_dir_all(&extract_tmp);
    }
    fs::create_dir_all(&extract_tmp)
        .map_err(|e| format!("Failed to create temp extract dir: {e}"))?;

    #[cfg(target_os = "windows")]
    let status = Command::new("tar")
        .args(["xf"])
        .arg(&archive_path)
        .arg("-C")
        .arg(&extract_tmp)
        .status()
        .map_err(|e| format!("Failed to run tar: {e}"))?;

    #[cfg(not(target_os = "windows"))]
    let status = Command::new("tar")
        .args(["xzf"])
        .arg(&archive_path)
        .arg("-C")
        .arg(&extract_tmp)
        .status()
        .map_err(|e| format!("Failed to run tar: {e}"))?;

    if !status.success() {
        return Err("tar extraction failed".to_string());
    }

    // Find the extracted top-level directory (e.g. `jdk-21.0.3+9-jre`)
    let extracted_dir = fs::read_dir(&extract_tmp)
        .map_err(|e| format!("Failed to read extract dir: {e}"))?
        .filter_map(|e| e.ok())
        .find(|e| e.path().is_dir())
        .ok_or("No directory found in extracted JRE tarball")?;

    // Move into final location
    if jre_dir.exists() {
        let _ = fs::remove_dir_all(&jre_dir);
    }
    fs::rename(extracted_dir.path(), &jre_dir)
        .map_err(|e| format!("Failed to move extracted JRE into place: {e}"))?;

    // Clean up
    let _ = fs::remove_dir_all(&extract_tmp);
    let _ = fs::remove_file(&archive_path);

    if !java_bin.exists() {
        return Err(format!(
            "JRE extracted but {} not found at {}",
            java_binary_name(),
            java_bin.display()
        ));
    }

    info!("JRE 21 installed to {}", jre_dir.display());

    // Store hash of java binary for integrity verification
    let hash_path = jre_dir.join("java.sha256");
    store_file_hash(&java_bin, &hash_path)?;

    // Extract and store version from the extracted directory name
    if let Some(version) = extract_jre_version(&jre_dir) {
        let version_path = jre_dir.join("version.txt");
        fs::write(&version_path, &version)
            .map_err(|e| format!("Failed to write JRE version file: {e}"))?;
        info!("JRE version: {version}");
    }

    Ok(java_bin.to_string_lossy().into_owned())
}

/// Map the current platform to Adoptium API values.
fn platform_for_adoptium() -> Result<(&'static str, &'static str), String> {
    let os = if cfg!(target_os = "linux") {
        "linux"
    } else if cfg!(target_os = "macos") {
        "mac"
    } else if cfg!(target_os = "windows") {
        "windows"
    } else {
        return Err("Unsupported OS for JRE auto-download".to_string());
    };

    let arch = if cfg!(target_arch = "x86_64") {
        "x64"
    } else if cfg!(target_arch = "aarch64") {
        "aarch64"
    } else {
        return Err("Unsupported architecture for JRE auto-download".to_string());
    };

    Ok((os, arch))
}

// ---------------------------------------------------------------------------
// JRE update support
// ---------------------------------------------------------------------------

/// Adoptium API response for latest asset info.
#[derive(Debug, Deserialize)]
struct AdoptiumAsset {
    version: AdoptiumVersion,
}

#[derive(Debug, Deserialize)]
struct AdoptiumVersion {
    semver: String,
}

/// Check if a newer JRE is available from Adoptium.
/// Returns `Some(latest_version)` if an update is available, `None` if up to date.
pub async fn check_jre_update() -> Result<Option<String>, String> {
    let data_dir = game_data_dir()?;
    let version_path = data_dir.join("jre").join("version.txt");

    if !version_path.exists() {
        return Ok(None); // No JRE installed, nothing to update
    }

    let current = fs::read_to_string(&version_path)
        .map_err(|e| format!("Failed to read JRE version: {e}"))?
        .trim()
        .to_string();

    let (os, arch) = platform_for_adoptium()?;
    let url = format!(
        "https://api.adoptium.net/v3/assets/latest/21/hotspot?os={os}&architecture={arch}&image_type=jre&vendor=eclipse"
    );

    let client = reqwest::Client::builder()
        .user_agent("PortalNexus/0.1")
        .build()
        .map_err(|e| format!("Failed to build HTTP client: {e}"))?;

    let assets: Vec<AdoptiumAsset> = client
        .get(&url)
        .send()
        .await
        .map_err(|e| format!("Adoptium API request failed: {e}"))?
        .json()
        .await
        .map_err(|e| format!("Failed to parse Adoptium response: {e}"))?;

    let latest = assets.first().ok_or("No JRE assets found from Adoptium")?;

    let latest_version = &latest.version.semver;

    if latest_version != &current {
        info!("JRE update available: {current} → {latest_version}");
        Ok(Some(latest_version.clone()))
    } else {
        info!("JRE is up to date ({current})");
        Ok(None)
    }
}

/// Update the JRE to the latest version from Adoptium.
/// Removes the existing JRE and downloads a fresh copy.
/// Returns the new version string.
pub async fn update_jre() -> Result<String, String> {
    let data_dir = game_data_dir()?;
    let jre_dir = data_dir.join("jre");

    // Remove existing JRE
    if jre_dir.exists() {
        info!("Removing existing JRE for update…");
        fs::remove_dir_all(&jre_dir).map_err(|e| format!("Failed to remove existing JRE: {e}"))?;
    }

    // Download fresh JRE
    let java_path = download_jre().await?;

    // Read the version that was just installed
    let version_path = jre_dir.join("version.txt");
    let version = if version_path.exists() {
        fs::read_to_string(&version_path)
            .unwrap_or_else(|_| "unknown".to_string())
            .trim()
            .to_string()
    } else {
        "unknown".to_string()
    };

    info!("JRE updated to version {version} (java: {java_path})");
    Ok(version)
}

// ---------------------------------------------------------------------------
// RuneLite
// ---------------------------------------------------------------------------

/// Well-known location for the standalone RuneLite.app on macOS.
#[cfg(target_os = "macos")]
const RUNELITE_APP_PATH: &str = "/Applications/RuneLite.app";

/// Well-known location for the installed RuneLite on Windows.
#[cfg(target_os = "windows")]
fn runelite_exe_path() -> Option<PathBuf> {
    std::env::var("LOCALAPPDATA")
        .ok()
        .map(|local| PathBuf::from(local).join("RuneLite").join("RuneLite.exe"))
}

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
        .user_agent("PortalNexus/0.1")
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
        // Verify integrity of cached jar
        let hash_path = jar.with_extension("jar.sha256");
        match verify_file_hash(&jar, &hash_path) {
            Ok(true) => {
                info!("RuneLite jar integrity verified");
                return Ok(jar);
            }
            Ok(false) => {
                warn!("RuneLite jar hash mismatch — re-downloading");
                // Fall through to download
            }
            Err(e) => {
                warn!("Could not verify RuneLite jar hash: {e} — re-downloading");
                // Fall through to download
            }
        }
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

    // Compute and store SHA-256 hash for integrity verification
    let hash_path = jar.with_extension("jar.sha256");
    store_file_hash(&jar, &hash_path)?;

    info!("RuneLite.jar downloaded ({} bytes)", bytes.len());
    Ok(jar)
}

// ---------------------------------------------------------------------------
// RuneLite launch — two-strategy approach
// ---------------------------------------------------------------------------

/// Launch RuneLite with Jagex session credentials.
///
/// **Strategy 1a — Standalone RuneLite.app** (macOS only, preferred, matches Jagex Launcher):
///   If `/Applications/RuneLite.app` exists, launch its native binary directly.
///   The .app bundles its own JRE 17 and handles everything — no Java discovery
///   or user.home overrides needed.
///
/// **Strategy 1b — Installed RuneLite.exe** (Windows only):
///   If `%LOCALAPPDATA%\RuneLite\RuneLite.exe` exists, launch it directly.
///   Like the macOS .app strategy, only JX_* env vars are set.
///
/// **Strategy 2 — `java -jar runelite.jar`** (fallback on all platforms):
///   Download the RuneLite launcher JAR from GitHub and run it with a compatible
///   Java.  Overrides `user.home` and `HOME` to isolate RuneLite data in
///   `~/.portalnexus/`.  This matches Bolt's behaviour on Linux.
pub async fn launch_runelite(
    session_id: &str,
    character_id: &str,
    display_name: &str,
) -> Result<String, String> {
    // Strategy 1a: Standalone RuneLite.app (macOS only, matches official Jagex Launcher)
    #[cfg(target_os = "macos")]
    {
        let runelite_bin = PathBuf::from(RUNELITE_APP_PATH).join("Contents/MacOS/RuneLite");

        if runelite_bin.exists() {
            info!("Found standalone RuneLite.app — launching directly (Jagex Launcher mode)");
            return launch_runelite_app(&runelite_bin, session_id, character_id, display_name);
        }

        info!("RuneLite.app not found at {RUNELITE_APP_PATH} — falling back to java -jar");
    }

    // Strategy 1b: Installed RuneLite.exe (Windows only)
    #[cfg(target_os = "windows")]
    {
        if let Some(exe_path) = runelite_exe_path() {
            if exe_path.exists() {
                info!("Found installed RuneLite.exe — launching directly");
                return launch_runelite_exe(&exe_path, session_id, character_id, display_name);
            }
            info!(
                "RuneLite.exe not found at {} — falling back to java -jar",
                exe_path.display()
            );
        }
    }

    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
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
        // Disable Runelite telemetry
        .arg("--disable-telemetry")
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

/// **Strategy 1b (Windows)**: Launch the installed RuneLite.exe.
///
/// RuneLite installs to `%LOCALAPPDATA%\RuneLite\RuneLite.exe`.
/// Like the macOS .app strategy, we launch the binary directly and
/// only pass JX_* env vars for session auth.
#[cfg(target_os = "windows")]
fn launch_runelite_exe(
    runelite_exe: &PathBuf,
    session_id: &str,
    character_id: &str,
    display_name: &str,
) -> Result<String, String> {
    info!("Launching RuneLite.exe: {}", runelite_exe.display());

    let mut cmd = Command::new(runelite_exe);
    cmd.arg("--disable-telemetry")
        .env("JX_SESSION_ID", session_id)
        .env("JX_CHARACTER_ID", character_id)
        .env("JX_DISPLAY_NAME", display_name)
        .stdin(std::process::Stdio::null());

    // Create the child in a new process group so it's independent of PortalNexus.
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x00000200;
        cmd.creation_flags(CREATE_NEW_PROCESS_GROUP);
    }

    let child = cmd.spawn().map_err(|e| {
        error!("Failed to launch RuneLite.exe: {e}");
        format!("Failed to launch RuneLite.exe: {e}")
    })?;

    let pid = child.id();
    info!("RuneLite.exe launched (pid {pid})");
    Ok(format!("RuneLite launched via RuneLite.exe (pid {pid})"))
}

/// **Strategy 2**: Download RuneLite.jar and launch via `java -jar`.
///
/// Mirrors Bolt's `LaunchRuneliteJar` in `window_launcher_posix.cxx`:
///   java -Duser.home={data_dir} -jar runelite.jar -J-Duser.home={data_dir}
///
/// The `-J-Duser.home=X` arg is forwarded by RuneLite to the child JVM it
/// spawns, ensuring the child also uses our data directory.
///
/// Also sets `HOME={data_dir}` (matching Bolt's `setenv("HOME", ..., true)`).
///
/// If no system Java is found, automatically downloads a portable JRE 21
/// from Eclipse Adoptium and caches it in `~/.portalnexus/jre/`.
async fn launch_runelite_jar(
    session_id: &str,
    character_id: &str,
    display_name: &str,
) -> Result<String, String> {
    let jar = ensure_runelite_jar().await?;

    // Try to find system Java; if not found, auto-download JRE 21
    let java = match find_compatible_java() {
        Ok(path) => path,
        Err(e) => {
            info!("No system Java found ({e}), downloading JRE 21…");
            download_jre().await?
        }
    };

    let data_dir = game_data_dir()?;
    let user_home = data_dir.to_string_lossy().to_string();

    info!("Launching RuneLite JAR with java={java}, user.home={user_home}");

    let mut cmd = Command::new(&java);
    cmd
        // Java system property: redirect user.home so RuneLite stores data in our dir
        .arg(format!("-Duser.home={user_home}"))
        .arg("-jar")
        .arg(&jar)
        // Forward user.home override to the child JVM that RuneLite spawns.
        // Bolt passes this as `-J-Duser.home=X` which RuneLite strips the `-J`
        // prefix from and passes as `-Duser.home=X` to its child JVM.
        .arg(format!("-J-Duser.home={user_home}"))
        // Run the client in the same JVM via reflection.  RuneLite's default
        // AUTO mode tries FORK then JVM, but JVM mode explicitly crashes when
        // the APPIMAGE env var is set (inherited from our AppImage packaging).
        // REFLECT side-steps this entirely — no child process is spawned.
        .arg("--launch-mode=REFLECT")
        // Disable RuneLite telemetry
        .arg("--disable-telemetry")
        // Set JX environment variables for Jagex session auth
        .env("JX_SESSION_ID", session_id)
        .env("JX_CHARACTER_ID", character_id)
        .env("JX_DISPLAY_NAME", display_name)
        // Set the working directory to our data dir (matches Bolt's chdir behaviour)
        .current_dir(&data_dir)
        // Close stdin (matches Bolt's close(STDIN_FILENO))
        .stdin(std::process::Stdio::null());

    // Override HOME so native libraries (LWJGL, Vulkan, OpenCL dispatch)
    // also use our data dir.  Matches Bolt's
    // `setenv("HOME", user_home, true)` in window_launcher_posix.cxx.
    // On Windows, Bolt does NOT override HOME or USERPROFILE — only JX_* vars.
    #[cfg(not(target_os = "windows"))]
    cmd.env("HOME", &user_home);

    // On Unix, detach the child into its own session (setsid) so it is fully
    // independent of PortalNexus's process group.  This matches Bolt's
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

    // On Windows, create the child in a new process group.
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x00000200;
        cmd.creation_flags(CREATE_NEW_PROCESS_GROUP);
    }

    let child = cmd.spawn().map_err(|e| {
        error!("Failed to launch RuneLite: {e}");
        format!("Failed to launch RuneLite: {e}. Is Java installed?")
    })?;

    let pid = child.id();
    info!("RuneLite launched via java -jar (pid {pid})");
    Ok(format!("RuneLite launched via java -jar (pid {pid})"))
}
