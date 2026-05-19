use std::fs;
use std::path::PathBuf;

/// Returns the application data directory: `~/.portalnexus/`
///
/// All PortalNexus data (credentials, config, JRE, RuneLite, logs) lives
/// under a single directory in the user's home folder, consistent across
/// all platforms.
///
/// Creates the directory (and parents) if it does not already exist.
/// On Unix, the directory is created with mode 0700 (owner-only access).
pub fn data_dir() -> Result<PathBuf, String> {
    let home = dirs::home_dir().ok_or("Could not determine home directory")?;
    let dir = home.join(".portalnexus");
    if !dir.exists() {
        create_private_dir(&dir).map_err(|e| format!("Failed to create data directory: {e}"))?;
    }
    Ok(dir)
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

/// Write data to a file with restrictive permissions.
///
/// On Unix the file is created with mode 0600 (owner-only read/write).
/// On Windows, default ACLs (inherited from the parent directory) are used.
pub fn write_private_file(path: &std::path::Path, data: &[u8]) -> std::io::Result<()> {
    use std::io::Write;

    let mut opts = fs::OpenOptions::new();
    opts.write(true).create(true).truncate(true);

    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }

    let mut file = opts.open(path)?;
    file.write_all(data)
}

/// Open (or create) a file for appending with restrictive permissions.
///
/// On Unix the file is created with mode 0600 (owner-only read/write).
/// If the file already exists, its permissions are left unchanged.
pub fn open_private_append(path: &std::path::Path) -> std::io::Result<fs::File> {
    let mut opts = fs::OpenOptions::new();
    opts.create(true).append(true);

    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }

    opts.open(path)
}

/// Create (or truncate) a file for writing with restrictive permissions.
///
/// On Unix the file is created with mode 0600 (owner-only read/write).
/// Returns the opened `File` handle so callers can stream data into it.
pub fn create_private_file(path: &std::path::Path) -> std::io::Result<fs::File> {
    let mut opts = fs::OpenOptions::new();
    opts.write(true).create(true).truncate(true);

    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }

    opts.open(path)
}
