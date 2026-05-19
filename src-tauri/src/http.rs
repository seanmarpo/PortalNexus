use std::sync::LazyLock;
use std::time::Duration;

/// Shared HTTP client used across the entire application.
///
/// Configured with:
/// - A `User-Agent` header derived from `Cargo.toml`'s package version.
/// - A 30-second default timeout for API calls.
///
/// Large downloads (JRE, RuneLite JAR) should override with
/// [`DOWNLOAD_TIMEOUT`] via `RequestBuilder::timeout()`.
pub static CLIENT: LazyLock<reqwest::Client> = LazyLock::new(|| {
    reqwest::Client::builder()
        .user_agent(concat!("PortalNexus/", env!("CARGO_PKG_VERSION")))
        .timeout(Duration::from_secs(30))
        .build()
        .expect("Failed to build HTTP client")
});

/// Timeout for large file downloads (JRE archive, RuneLite JAR).
pub const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(300);
