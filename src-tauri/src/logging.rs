use log::LevelFilter;
use std::fs;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

/// Return the current time as an RFC 3339 string (`YYYY-MM-DDTHH:MM:SSZ`).
fn rfc3339_now() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("system clock before UNIX epoch")
        .as_secs();

    let sec_of_day = (secs % 86400) as u32;
    let hh = sec_of_day / 3600;
    let mm = (sec_of_day % 3600) / 60;
    let ss = sec_of_day % 60;

    // Days since 1970-01-01
    let mut days = (secs / 86400) as i64;

    // Civil date from day count (algorithm from Howard Hinnant)
    days += 719_468; // shift epoch from 1970-01-01 to 0000-03-01
    let era = (if days >= 0 { days } else { days - 146_096 }) / 146_097;
    let doe = (days - era * 146_097) as u32; // day of era [0, 146096]
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365; // year of era
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100); // day of year [0, 365]
    let mp = (5 * doy + 2) / 153; // [0, 11]
    let d = doy - (153 * mp + 2) / 5 + 1; // day [1, 31]
    let m = if mp < 10 { mp + 3 } else { mp - 9 }; // month [1, 12]
    let y = if m <= 2 { y + 1 } else { y };

    format!("{y:04}-{m:02}-{d:02}T{hh:02}:{mm:02}:{ss:02}Z")
}

/// Maximum log file size before rotation (5 MB).
const MAX_LOG_SIZE: u64 = 5 * 1024 * 1024;

/// Returns the logs directory: `~/.portalnexus/logs/`
fn logs_dir() -> Result<PathBuf, String> {
    let dir = crate::paths::data_dir()?.join("logs");
    if !dir.exists() {
        crate::paths::create_private_dir(&dir)
            .map_err(|e| format!("Failed to create logs directory: {e}"))?;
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
                rfc3339_now(),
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

    let file = crate::paths::open_private_append(&log_path)
        .map_err(|e| format!("Failed to open log file: {e}"))?;

    Ok(fern::Dispatch::new()
        .format(|out, message, record| {
            out.finish(format_args!(
                "[{} {} {}] {}",
                rfc3339_now(),
                record.level(),
                record.target(),
                message,
            ))
        })
        .chain(file))
}
