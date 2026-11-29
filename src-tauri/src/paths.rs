use std::fs;
use std::path::PathBuf;
use std::sync::Once;

/// Returns the application data directory: `~/.portalnexus/`
///
/// All PortalNexus data (credentials, config, JRE, RuneLite, logs) lives
/// under a single directory in the user's home folder, consistent across
/// all platforms.
///
/// Creates the directory (and parents) if it does not already exist.
/// On Unix, the directory is created with mode 0700 (owner-only access), and
/// an existing directory is tightened to 0700 once per run.
pub fn data_dir() -> Result<PathBuf, String> {
    let home = dirs::home_dir().ok_or("Could not determine home directory")?;
    let dir = home.join(".portalnexus");
    if !dir.exists() {
        create_private_dir(&dir).map_err(|e| format!("Failed to create data directory: {e}"))?;
    }

    static HARDEN: Once = Once::new();
    HARDEN.call_once(|| harden_existing_dir(&dir));
    Ok(dir)
}

/// Restrict an existing directory to its owner if group/other have access.
/// Runs before logging is set up, so problems are printed to stderr.
#[cfg(unix)]
fn harden_existing_dir(dir: &std::path::Path) {
    use std::os::unix::fs::PermissionsExt;
    match fs::metadata(dir) {
        Ok(meta) if meta.permissions().mode() & 0o077 != 0 => {
            if let Err(e) = fs::set_permissions(dir, fs::Permissions::from_mode(0o700)) {
                eprintln!(
                    "[paths] Could not restrict {} to mode 0700: {e}",
                    dir.display()
                );
            }
        }
        Ok(_) => {}
        Err(e) => eprintln!("[paths] Could not stat {}: {e}", dir.display()),
    }
}

#[cfg(not(unix))]
fn harden_existing_dir(_dir: &std::path::Path) {}

/// Force mode 0600 on an opened file (Unix).  `OpenOptions::mode` only
/// applies when the file is *created*, so a pre-existing file would keep
/// whatever permissions it had.
#[cfg(unix)]
fn restrict_file(file: &fs::File) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    file.set_permissions(fs::Permissions::from_mode(0o600))
}

#[cfg(not(unix))]
fn restrict_file(_file: &fs::File) -> std::io::Result<()> {
    Ok(())
}

/// Create a directory (and parents) with restrictive permissions.
///
/// On Unix the directory is set to mode 0700 (owner-only access).
/// On Windows, default ACLs (inherited from the parent) are used —
/// these are typically user-only.
pub fn create_private_dir(path: &std::path::Path) -> std::io::Result<()> {
    fs::create_dir_all(path)?;

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o700))?;
    }

    Ok(())
}

/// Write data to a file with restrictive permissions (atomic).
///
/// Writes to a sibling `.tmp` file, fsyncs, then renames into place.
/// This prevents data loss if the process crashes mid-write.
///
/// On Unix the file is created with mode 0600 (owner-only read/write).
/// On Windows, default ACLs (inherited from the parent directory) are used.
pub fn write_private_file(path: &std::path::Path, data: &[u8]) -> std::io::Result<()> {
    use std::io::Write;

    // Write to a sibling temp file (same directory = same filesystem for
    // atomic rename).  `.tmp` is appended to the full file name, so files
    // that share a stem (e.g. `runelite.jar` and `runelite.jar.sha256`)
    // never share a temp file.
    let mut tmp_name = path.file_name().unwrap_or_default().to_os_string();
    tmp_name.push(".tmp");
    let tmp_path = path.with_file_name(tmp_name);

    {
        let mut opts = fs::OpenOptions::new();
        opts.write(true).create(true).truncate(true);

        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }

        let mut file = opts.open(&tmp_path)?;
        restrict_file(&file)?;
        file.write_all(data)?;
        file.sync_all()?;
    }

    fs::rename(&tmp_path, path)
}

/// Open (or create) a file for appending with restrictive permissions.
///
/// On Unix the file is set to mode 0600 (owner-only read/write).
pub fn open_private_append(path: &std::path::Path) -> std::io::Result<fs::File> {
    let mut opts = fs::OpenOptions::new();
    opts.create(true).append(true);

    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }

    let file = opts.open(path)?;
    restrict_file(&file)?;
    Ok(file)
}

/// Create (or truncate) a file for writing with restrictive permissions.
///
/// On Unix the file is set to mode 0600 (owner-only read/write).
/// Returns the opened `File` handle so callers can stream data into it.
pub fn create_private_file(path: &std::path::Path) -> std::io::Result<fs::File> {
    let mut opts = fs::OpenOptions::new();
    opts.write(true).create(true).truncate(true);

    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }

    let file = opts.open(path)?;
    restrict_file(&file)?;
    Ok(file)
}

/// Strip AppImage-injected environment variables from a Command and restore
/// the original values that were saved by the AppImage runtime.
///
/// AppImage modifies `LD_LIBRARY_PATH`, `PATH`, and injects variables like
/// `GIO_MODULE_DIR`, `APPIMAGE`, `APPDIR`, `OWD` that can break system tools
/// (xdg-open, gio) and child processes (Java/RuneLite via D-Bus activation).
///
/// This function is a no-op if the process is not running inside an AppImage.
#[cfg(target_os = "linux")]
pub fn strip_appimage_env(cmd: &mut std::process::Command) {
    if std::env::var_os("APPIMAGE").is_none() {
        return;
    }

    // Restore original LD_LIBRARY_PATH (AppImage saves it before modification).
    match std::env::var_os("LD_LIBRARY_PATH_ORIG") {
        Some(orig) => {
            cmd.env("LD_LIBRARY_PATH", orig);
        }
        None => {
            cmd.env_remove("LD_LIBRARY_PATH");
        }
    }

    // Restore original PATH if AppImage modified it.
    if let Some(orig) = std::env::var_os("PATH_ORIG") {
        cmd.env("PATH", orig);
    }

    // Remove AppImage-specific variables.
    cmd.env_remove("GIO_MODULE_DIR");
    cmd.env_remove("APPIMAGE");
    cmd.env_remove("APPDIR");
    cmd.env_remove("OWD");
}
