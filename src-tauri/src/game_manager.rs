use log::{error, info, warn};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;
use tauri::Emitter;

/// Encode a byte slice as a lowercase hex string without per-byte allocation.
fn hex_encode(bytes: &[u8]) -> String {
    use std::fmt::Write;
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        let _ = write!(s, "{:02x}", b);
    }
    s
}

// ---------------------------------------------------------------------------
// Integrity hashing helpers
// ---------------------------------------------------------------------------

/// Compute the SHA-256 hash of a file, returning the hex-encoded digest.
fn compute_file_sha256(path: &Path) -> Result<String, String> {
    use std::io::Read;
    let file = fs::File::open(path).map_err(|e| format!("Failed to open file for hashing: {e}"))?;
    let mut reader = std::io::BufReader::new(file);
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 8192];
    loop {
        let n = reader
            .read(&mut buf)
            .map_err(|e| format!("Failed to read file for hashing: {e}"))?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    let hash = hasher.finalize();
    Ok(hex_encode(&hash))
}

/// Verify a file's SHA-256 hash matches the expected hash stored in a companion `.sha256` file.
/// Returns Ok(true) if verified, Ok(false) if hash mismatch, Err if files can't be read.
fn verify_file_hash(file_path: &Path, hash_path: &Path) -> Result<bool, String> {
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
fn store_file_hash(file_path: &Path, hash_path: &Path) -> Result<String, String> {
    let hash = compute_file_sha256(file_path)?;
    crate::paths::write_private_file(hash_path, hash.as_bytes())
        .map_err(|e| format!("Failed to write hash file: {e}"))?;
    info!("Stored SHA-256 hash for {}: {}", file_path.display(), hash);
    Ok(hash)
}

/// Try to extract the JRE version string from the directory structure.
/// Adoptium names the extracted directory like `jdk-21.0.7+6-jre`.
fn extract_jre_version(jre_dir: &Path) -> Option<String> {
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
    if let Ok(data_dir) = crate::paths::data_dir() {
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
    if let Ok(data_dir) = crate::paths::data_dir() {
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
async fn download_jre(app: &tauri::AppHandle) -> Result<String, String> {
    let data_dir = crate::paths::data_dir()?;
    let jre_dir = data_dir.join("jre");
    let java_bin = jre_dir.join("bin").join(java_binary_name());

    // Already downloaded?
    if java_bin.exists() {
        info!("Cached JRE found: {}", java_bin.display());
        return Ok(java_bin.to_string_lossy().into_owned());
    }

    // Determine platform
    let (os, arch) = platform_for_adoptium()?;

    // Fetch asset metadata to get the upstream checksum and download link
    let metadata_url = format!(
        "https://api.adoptium.net/v3/assets/latest/21/hotspot?os={os}&architecture={arch}&image_type=jre&vendor=eclipse"
    );

    info!("Fetching JRE 21 metadata from Adoptium ({os}/{arch})\u{2026}");

    let assets: Vec<AdoptiumAsset> = crate::http::CLIENT
        .get(&metadata_url)
        .send()
        .await
        .map_err(|e| format!("Adoptium metadata request failed: {e}"))?
        .error_for_status()
        .map_err(|e| format!("Adoptium metadata API returned error: {e}"))?
        .json()
        .await
        .map_err(|e| format!("Failed to parse Adoptium metadata: {e}"))?;

    let asset = assets.first().ok_or("No JRE assets found from Adoptium")?;
    let expected_checksum = &asset.binary.package.checksum;
    let download_url = &asset.binary.package.link;

    if !download_url.starts_with("https://") {
        return Err(format!(
            "Refusing to download JRE from non-HTTPS URL: {download_url}"
        ));
    }

    let _ = app.emit("launch-status", "Downloading Java Runtime\u{2026}");
    info!("Downloading JRE 21 from Adoptium ({os}/{arch})\u{2026}");

    let mut response = crate::http::CLIENT
        .get(download_url)
        .timeout(crate::http::DOWNLOAD_TIMEOUT)
        .send()
        .await
        .map_err(|e| format!("JRE download request failed: {e}"))?
        .error_for_status()
        .map_err(|e| format!("JRE download failed: {e}"))?;

    // On Windows, Adoptium serves .zip; on Unix, .tar.gz
    // Windows 10+ has built-in tar.exe that handles both formats
    #[cfg(target_os = "windows")]
    let archive_path = data_dir.join("jre-download.zip");
    #[cfg(not(target_os = "windows"))]
    let archive_path = data_dir.join("jre-download.tar.gz");

    // Stream the download to disk while computing SHA-256 incrementally.
    // This avoids holding the entire ~45 MB archive in memory.
    let mut archive_file = crate::paths::create_private_file(&archive_path)
        .map_err(|e| format!("Failed to create JRE archive file: {e}"))?;
    let mut hasher = Sha256::new();
    let mut total_bytes: u64 = 0;

    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|e| format!("JRE download stream error: {e}"))?
    {
        hasher.update(&chunk);
        archive_file
            .write_all(&chunk)
            .map_err(|e| format!("Failed to write JRE archive chunk: {e}"))?;
        total_bytes += chunk.len() as u64;
    }

    archive_file
        .flush()
        .map_err(|e| format!("Failed to flush JRE archive: {e}"))?;
    drop(archive_file);

    let actual_checksum = hex_encode(&hasher.finalize());
    if actual_checksum != *expected_checksum {
        let _ = fs::remove_file(&archive_path);
        return Err(format!(
            "JRE archive checksum mismatch: expected {expected_checksum}, got {actual_checksum}"
        ));
    }
    info!("JRE archive checksum verified (SHA-256: {expected_checksum})");

    info!(
        "Downloaded JRE ({} MB), extracting\u{2026}",
        total_bytes / (1024 * 1024)
    );

    // Extract to a temp directory first, then move into place.
    // Adoptium archives contain a top-level directory like `jdk-21.0.3+9-jre/`.
    let extract_tmp = data_dir.join("jre-extract-tmp");
    if extract_tmp.exists() {
        let _ = fs::remove_dir_all(&extract_tmp);
    }
    fs::create_dir_all(&extract_tmp)
        .map_err(|e| format!("Failed to create temp extract dir: {e}"))?;

    let _ = app.emit("launch-status", "Extracting Java Runtime\u{2026}");

    let extract_tmp_for_tar = extract_tmp.clone();
    let archive_path_for_tar = archive_path.clone();
    let status = tauri::async_runtime::spawn_blocking(move || {
        #[cfg(target_os = "windows")]
        {
            Command::new("tar")
                .args(["xf"])
                .arg(&archive_path_for_tar)
                .arg("-C")
                .arg(&extract_tmp_for_tar)
                .status()
        }
        #[cfg(not(target_os = "windows"))]
        {
            Command::new("tar")
                .args(["xzf"])
                .arg(&archive_path_for_tar)
                .arg("-C")
                .arg(&extract_tmp_for_tar)
                .status()
        }
    })
    .await
    .map_err(|e| format!("JRE extraction task failed: {e}"))?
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

    // Store hash of the java binary for local integrity verification on
    // subsequent launches (detects on-disk corruption / partial writes).
    let hash_path = jre_dir.join("java.sha256");
    store_file_hash(&java_bin, &hash_path)?;

    // Extract and store version from the extracted directory name
    if let Some(version) = extract_jre_version(&jre_dir) {
        let version_path = jre_dir.join("version.txt");
        crate::paths::write_private_file(&version_path, version.as_bytes())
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
    binary: AdoptiumBinary,
    version: AdoptiumVersion,
}

#[derive(Debug, Deserialize)]
struct AdoptiumBinary {
    package: AdoptiumPackage,
}

#[derive(Debug, Deserialize)]
struct AdoptiumPackage {
    /// SHA-256 checksum of the archive, provided by Adoptium.
    checksum: String,
    /// Direct download URL for the archive.
    link: String,
}

#[derive(Debug, Deserialize)]
struct AdoptiumVersion {
    semver: String,
}

/// Parse a version string into comparable numeric components.
/// Handles formats like "21.0.3", "21.0.3+9", "21.0.3+9-LTS".
/// Build metadata (after `+`) and pre-release tags (after `-`) are stripped.
fn parse_semver(version: &str) -> Vec<u64> {
    let base = version.split('+').next().unwrap_or(version);
    base.split('.')
        .filter_map(|part| {
            // Strip any pre-release suffix (e.g. "3-beta" → "3")
            let numeric = part.split('-').next().unwrap_or(part);
            numeric.parse::<u64>().ok()
        })
        .collect()
}

/// Returns `true` if `latest` is a newer version than `current`.
fn is_newer_version(current: &str, latest: &str) -> bool {
    let cur = parse_semver(current);
    let lat = parse_semver(latest);
    for (c, l) in cur.iter().zip(lat.iter()) {
        if l > c {
            return true;
        }
        if l < c {
            return false;
        }
    }
    // If all shared components equal, longer version is newer (e.g. 21.0 < 21.0.1)
    lat.len() > cur.len()
}

/// Check if a newer JRE is available from Adoptium.
/// Returns `Some(latest_version)` if an update is available, `None` if up to date.
pub async fn check_jre_update() -> Result<Option<String>, String> {
    let data_dir = crate::paths::data_dir()?;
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

    let assets: Vec<AdoptiumAsset> = crate::http::CLIENT
        .get(&url)
        .send()
        .await
        .map_err(|e| format!("Adoptium API request failed: {e}"))?
        .json()
        .await
        .map_err(|e| format!("Failed to parse Adoptium response: {e}"))?;

    let latest = assets.first().ok_or("No JRE assets found from Adoptium")?;

    let latest_version = &latest.version.semver;

    if is_newer_version(&current, latest_version) {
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
pub async fn update_jre(app: &tauri::AppHandle) -> Result<String, String> {
    let data_dir = crate::paths::data_dir()?;
    let jre_dir = data_dir.join("jre");

    // Remove existing JRE
    if jre_dir.exists() {
        info!("Removing existing JRE for update…");
        fs::remove_dir_all(&jre_dir).map_err(|e| format!("Failed to remove existing JRE: {e}"))?;
    }

    // Download fresh JRE
    let java_path = download_jre(app).await?;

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
    Ok(crate::paths::data_dir()?.join("runelite.jar"))
}

/// Path where we persist the last-seen RuneLite release asset ID.
fn runelite_asset_id_path() -> Result<PathBuf, String> {
    Ok(crate::paths::data_dir()?.join("runelite_asset_id.txt"))
}

/// Ensure the RuneLite jar is on disk and return its path.
///
/// RuneLite auto-updates itself at startup, so we only need to download the
/// jar once from GitHub.  On subsequent launches, if the jar exists and
/// passes its local integrity check we use it directly — no network call.
async fn ensure_runelite_jar(app: &tauri::AppHandle) -> Result<PathBuf, String> {
    let jar = runelite_jar_path()?;
    let id_file = runelite_asset_id_path()?;
    let hash_path = jar.with_extension("jar.sha256");

    // ── Fast path: jar already on disk with a valid hash ────────────
    if jar.exists() {
        match verify_file_hash(&jar, &hash_path) {
            Ok(true) => {
                info!("RuneLite jar found and integrity verified — skipping GitHub check");
                return Ok(jar);
            }
            Ok(false) => {
                warn!("RuneLite jar hash mismatch — re-downloading");
            }
            Err(e) => {
                warn!("Could not verify RuneLite jar hash: {e} — re-downloading");
            }
        }
    }

    // ── Slow path: download from GitHub (first launch or corrupt jar) ──
    let _ = app.emit("launch-status", "Checking for RuneLite updates\u{2026}");
    info!("Fetching RuneLite release from GitHub\u{2026}");
    let latest = crate::github::get_latest_release("runelite", "launcher").await?;

    let asset = latest
        .assets
        .iter()
        .find(|a| a.name.eq_ignore_ascii_case("RuneLite.jar"))
        .ok_or("RuneLite.jar asset not found in latest release")?;

    let remote_id = asset.id.to_string();

    if !asset.browser_download_url.starts_with("https://") {
        return Err(format!(
            "Refusing to download RuneLite from non-HTTPS URL: {}",
            asset.browser_download_url
        ));
    }

    let _ = app.emit("launch-status", "Downloading RuneLite\u{2026}");
    info!("Downloading RuneLite.jar (asset id {remote_id})\u{2026}");
    let mut response = crate::http::CLIENT
        .get(&asset.browser_download_url)
        .timeout(crate::http::DOWNLOAD_TIMEOUT)
        .send()
        .await
        .map_err(|e| format!("RuneLite download failed: {e}"))?
        .error_for_status()
        .map_err(|e| format!("RuneLite download returned error: {e}"))?;

    // Stream the download to disk while computing SHA-256 incrementally.
    let jar_tmp = jar.with_extension("jar.tmp");
    let mut jar_file = crate::paths::create_private_file(&jar_tmp)
        .map_err(|e| format!("Failed to create RuneLite jar temp file: {e}"))?;
    let mut hasher = Sha256::new();
    let mut total_bytes: u64 = 0;

    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|e| format!("RuneLite download stream error: {e}"))?
    {
        hasher.update(&chunk);
        jar_file
            .write_all(&chunk)
            .map_err(|e| format!("Failed to write RuneLite jar chunk: {e}"))?;
        total_bytes += chunk.len() as u64;
    }

    jar_file
        .flush()
        .map_err(|e| format!("Failed to flush RuneLite jar: {e}"))?;
    drop(jar_file);

    let download_hash = hex_encode(&hasher.finalize());

    if let Some(ref digest) = asset.digest {
        // GitHub's digest format is "sha256:<hex>"
        let expected = digest
            .strip_prefix("sha256:")
            .ok_or_else(|| format!("Unexpected digest format from GitHub: {digest}"))?;
        if download_hash != expected {
            let _ = fs::remove_file(&jar_tmp);
            return Err(format!(
                "RuneLite.jar integrity check failed: expected SHA-256 {expected}, got {download_hash}"
            ));
        }
        info!("RuneLite.jar download integrity verified (SHA-256 matches GitHub digest)");
    } else {
        warn!("GitHub release did not include a digest — skipping download verification");
    }

    // Atomically move verified jar into place
    fs::rename(&jar_tmp, &jar)
        .map_err(|e| format!("Failed to move RuneLite jar into place: {e}"))?;
    crate::paths::write_private_file(&id_file, remote_id.as_bytes())
        .map_err(|e| format!("Failed to write asset id file: {e}"))?;

    // Store the verified hash for local integrity checks on subsequent launches.
    crate::paths::write_private_file(&hash_path, download_hash.as_bytes())
        .map_err(|e| format!("Failed to write hash file: {e}"))?;
    info!(
        "Stored SHA-256 hash for {}: {}",
        jar.display(),
        download_hash
    );

    info!("RuneLite.jar downloaded ({total_bytes} bytes)");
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
///   `~/.portalnexus/`.
pub async fn launch_runelite(
    app: &tauri::AppHandle,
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
    launch_runelite_jar(app, session_id, character_id, display_name).await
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
        // Close stdin so the child has no input channel back to the launcher
        .stdin(std::process::Stdio::null());

    // Detach the child into its own session so it is independent of PortalNexus
    {
        use std::os::unix::process::CommandExt;
        unsafe {
            cmd.pre_exec(|| {
                libc::setsid();
                Ok(())
            });
        }
    }

    let mut child = cmd.spawn().map_err(|e| {
        error!("Failed to launch RuneLite.app: {e}");
        format!("Failed to launch RuneLite.app: {e}")
    })?;

    let pid = child.id();
    info!("RuneLite.app launched (pid {pid})");

    // Reap the child in a background thread to prevent zombie processes.
    std::thread::spawn(move || {
        let _ = child.wait();
    });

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

    let mut child = cmd.spawn().map_err(|e| {
        error!("Failed to launch RuneLite.exe: {e}");
        format!("Failed to launch RuneLite.exe: {e}")
    })?;

    let pid = child.id();
    info!("RuneLite.exe launched (pid {pid})");

    // Reap the child in a background thread to prevent zombie processes.
    std::thread::spawn(move || {
        let _ = child.wait();
    });

    Ok(format!("RuneLite launched via RuneLite.exe (pid {pid})"))
}

/// **Strategy 2**: Download RuneLite.jar and launch via `java -jar`.
///
/// Runs:
///   java -Duser.home={data_dir} -jar runelite.jar -J-Duser.home={data_dir}
///
/// The `-J-Duser.home=X` arg is forwarded by RuneLite to the child JVM it
/// spawns, ensuring the child also uses our data directory.
///
/// Also sets `HOME={data_dir}` so native libraries resolve paths correctly.
///
/// If no system Java is found, automatically downloads a portable JRE 21
/// from Eclipse Adoptium and caches it in `~/.portalnexus/jre/`.
async fn launch_runelite_jar(
    app: &tauri::AppHandle,
    session_id: &str,
    character_id: &str,
    display_name: &str,
) -> Result<String, String> {
    let jar = ensure_runelite_jar(app).await?;

    // Try to find system Java; if not found, auto-download JRE 21
    let _ = app.emit("launch-status", "Finding Java\u{2026}");
    let java = match find_compatible_java() {
        Ok(path) => path,
        Err(e) => {
            info!("No system Java found ({e}), downloading JRE 21\u{2026}");
            download_jre(app).await?
        }
    };

    let data_dir = crate::paths::data_dir()?;
    let user_home = data_dir.to_string_lossy().to_string();

    let _ = app.emit("launch-status", "Launching RuneLite\u{2026}");
    info!("Launching RuneLite JAR with java={java}, user.home={user_home}");

    let mut cmd = Command::new(&java);
    cmd
        // Java system property: redirect user.home so RuneLite stores data in our dir
        .arg(format!("-Duser.home={user_home}"))
        .arg("-jar")
        .arg(&jar)
        // Forward user.home override to the child JVM that RuneLite spawns.
        // RuneLite strips the `-J` prefix and passes `-Duser.home=X` to its
        // child JVM.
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
        // Set the working directory to our data dir
        .current_dir(&data_dir)
        // Close stdin so the child has no input channel back to the launcher
        .stdin(std::process::Stdio::null());

    // Override HOME so native libraries (LWJGL, Vulkan, OpenCL dispatch)
    // also use our data dir.
    // On Windows, only JX_* env vars are needed — HOME/USERPROFILE are not overridden.
    #[cfg(not(target_os = "windows"))]
    cmd.env("HOME", &user_home);

    // On Linux, strip GTK/GDK and AppImage env vars inherited from the
    // Tauri process.  Without this, the Java child can trigger D-Bus
    // activation of the PortalNexus GTK application, opening duplicate
    // launcher windows.  We also restore the original LD_LIBRARY_PATH
    // so that system tools (xdg-open, xdg-mime) called by RuneLite/Java
    // load the correct system libraries instead of AppImage-bundled ones.
    #[cfg(target_os = "linux")]
    {
        let dominated_prefixes = ["GTK_", "GDK_", "WEBKIT_"];
        let dominated_exact = ["APPIMAGE", "APPDIR", "OWD"];
        for (key, _) in std::env::vars() {
            if dominated_prefixes.iter().any(|p| key.starts_with(p))
                || dominated_exact.contains(&key.as_str())
            {
                cmd.env_remove(&key);
            }
        }
        // Restore original LD_LIBRARY_PATH if it was modified by AppImage.
        if std::env::var_os("APPIMAGE").is_some() {
            match std::env::var_os("LD_LIBRARY_PATH_ORIG") {
                Some(orig) => {
                    cmd.env("LD_LIBRARY_PATH", orig);
                }
                None => {
                    cmd.env_remove("LD_LIBRARY_PATH");
                }
            }
        }
    }

    // On Unix, detach the child into its own session (setsid) so it is fully
    // independent of PortalNexus's process group.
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

    let mut child = cmd.spawn().map_err(|e| {
        error!("Failed to launch RuneLite: {e}");
        format!("Failed to launch RuneLite: {e}. Is Java installed?")
    })?;

    let pid = child.id();
    info!("RuneLite launched via java -jar (pid {pid})");

    // Reap the child in a background thread to prevent zombie processes.
    std::thread::spawn(move || {
        let _ = child.wait();
    });

    Ok(format!("RuneLite launched via java -jar (pid {pid})"))
}
