//! Lightweight GitHub Releases API client.
//!
//! Centralises GitHub interactions behind a single function so that
//! every request carries the recommended `Accept` header and future
//! calls (rate-limit handling, pagination, etc.) only need to change
//! one place.

use serde::Deserialize;

// ---------------------------------------------------------------------------
// Response types
// ---------------------------------------------------------------------------

/// A single asset attached to a GitHub release.
#[derive(Debug, Deserialize)]
pub struct Asset {
    pub id: u64,
    pub name: String,
    pub browser_download_url: String,
    /// GitHub-provided digest, e.g. `"sha256:abcdef..."`.
    #[serde(default)]
    pub digest: Option<String>,
}

/// A GitHub release (we only need the `assets` list).
#[derive(Debug, Deserialize)]
pub struct Release {
    pub assets: Vec<Asset>,
}

// ---------------------------------------------------------------------------
// API helpers
// ---------------------------------------------------------------------------

/// Fetch the latest release for a GitHub repository.
///
/// Sends the recommended `Accept` header so the response format is
/// stable and the request is not deprioritised by GitHub's CDN.
pub async fn get_latest_release(owner: &str, repo: &str) -> Result<Release, String> {
    let url = format!("https://api.github.com/repos/{owner}/{repo}/releases/latest");

    let resp = crate::http::CLIENT
        .get(&url)
        .header("Accept", "application/vnd.github+json")
        .send()
        .await
        .map_err(|e| format!("GitHub API request failed: {e}"))?
        .error_for_status()
        .map_err(|e| format!("GitHub API returned error: {e}"))?;

    resp.json::<Release>()
        .await
        .map_err(|e| format!("Failed to parse GitHub release: {e}"))
}
