use std::sync::LazyLock;
use std::time::Duration;

/// User-Agent sent with every request.
const USER_AGENT: &str = concat!("PortalNexus/", env!("CARGO_PKG_VERSION"));

/// Shared HTTP client for API calls (30-second total timeout).
pub static CLIENT: LazyLock<reqwest::Client> = LazyLock::new(|| {
    reqwest::Client::builder()
        .user_agent(USER_AGENT)
        .timeout(Duration::from_secs(30))
        .build()
        .expect("Failed to build HTTP client")
});

/// HTTP client for large downloads (JRE archive, RuneLite JAR).
///
/// Has no total timeout, so slow-but-working connections can finish; instead
/// the request fails if connecting takes over 30 s or no data arrives for
/// 60 s.
pub static DOWNLOAD_CLIENT: LazyLock<reqwest::Client> = LazyLock::new(|| {
    reqwest::Client::builder()
        .user_agent(USER_AGENT)
        .connect_timeout(Duration::from_secs(30))
        .read_timeout(Duration::from_secs(60))
        .build()
        .expect("Failed to build download HTTP client")
});
