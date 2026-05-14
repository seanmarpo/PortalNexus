use log::LevelFilter;
use std::fs;
use std::path::PathBuf;

/// Maximum log file size before rotation (5 MB).
const MAX_LOG_SIZE: u64 = 5 * 1024 * 1024;

/// Returns the logs directory.
/// On macOS: `~/Library/Application Support/com.portalnexus.app/logs/`
/// On Linux: `~/.local/share/com.portalnexus.app/logs/`
/// On Windows: `C:\Users\<user>\AppData\Roaming\com.portalnexus.app\logs\`
fn logs_dir() -> Result<PathBuf, String> {
    let base = dirs::data_dir().ok_or("Could not determine data directory")?;
    let dir = base.join("com.portalnexus.app").join("logs");
    if !dir.exists() {
        fs::create_dir_all(&dir).map_err(|e| format!("Failed to create logs directory: {e}"))?;
    }
    Ok(dir)
}

/// Initialise dual-output logging: stderr (for `tauri dev`) **and** a
/// persistent log file for post-mortem debugging.
///
/// * Default level is `info`.  Override with `RUST_LOG=debug` etc.
/// * Noisy third-party crates (`reqwest`, `hyper`, `tao`, `wry`) are capped at
///   `warn` to keep the output readable.
/// * On startup the log file is rotated if it exceeds [`MAX_LOG_SIZE`].
pub fn setup() {
    let level = std::env::var("RUST_LOG")
        .ok()
        .and_then(|v| v.parse::<LevelFilter>().ok())
        .unwrap_or(LevelFilter::Info);

    // ---- console (stderr) ----
    let stderr_dispatch = fern::Dispatch::new()
        .format(|out, message, record| {
            out.finish(format_args!(
                "[{} {} {}] {}",
                humantime::format_rfc3339_seconds(std::time::SystemTime::now()),
                record.level(),
                record.target(),
                message,
            ))
        })
        .chain(std::io::stderr());

    // ---- file ----
    let file_dispatch = match build_file_dispatch() {
        Ok(d) => Some(d),
        Err(e) => {
            // Can't log yet (logger not initialised), so just print to stderr.
            eprintln!("[logging] Could not set up log file: {e}");
            None
        }
    };

    let mut dispatch = fern::Dispatch::new()
        .level(level)
        // Quieten noisy crates
        .level_for("reqwest", LevelFilter::Warn)
        .level_for("hyper", LevelFilter::Warn)
        .level_for("hyper_util", LevelFilter::Warn)
        .level_for("tao", LevelFilter::Warn)
        .level_for("wry", LevelFilter::Warn)
        .level_for("tracing", LevelFilter::Warn)
        .chain(stderr_dispatch);

    if let Some(fd) = file_dispatch {
        dispatch = dispatch.chain(fd);
    }

    dispatch.apply().expect("Failed to initialise logger");
}

/// Build the file-logging dispatch: rotate if necessary, open the log file for
/// appending, and return a configured `fern::Dispatch`.
fn build_file_dispatch() -> Result<fern::Dispatch, String> {
    let dir = logs_dir()?;
    let log_path = dir.join("portalnexus.log");

    // Simple rotation: rename current log to .old if it's too large.
    if log_path.exists() {
        if let Ok(meta) = fs::metadata(&log_path) {
            if meta.len() > MAX_LOG_SIZE {
                let old_path = dir.join("portalnexus.log.old");
                let _ = fs::rename(&log_path, &old_path);
            }
        }
    }

    let file = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&log_path)
        .map_err(|e| format!("Failed to open log file: {e}"))?;

    Ok(fern::Dispatch::new()
        .format(|out, message, record| {
            out.finish(format_args!(
                "[{} {} {}] {}",
                humantime::format_rfc3339_seconds(std::time::SystemTime::now()),
                record.level(),
                record.target(),
                message,
            ))
        })
        .chain(file))
}
