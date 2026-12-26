//! Update check against the releases on GitHub. Runs only when chosen in menu.

use anyhow::{Context, Result, anyhow};
use std::time::Duration;
use ureq::ResponseExt;

/// GitHub redirects this to the page of the newest release. Drafts and pre-releases don't count.
const LATEST: &str = concat!(env!("CARGO_PKG_REPOSITORY"), "/releases/latest");

/// Update check as its popup shows it.
pub enum Update {
    Checking,
    Available(Release),
    UpToDate,
    /// Why the check failed.
    Failed(String),
}

/// A release newer than this stackrr.
#[derive(Debug, PartialEq)]
pub struct Release {
    pub version: String,
    /// Page with the release notes and downloads.
    pub url: String,
}

/// Ask GitHub for the latest release. `None` when this stackrr is up to date.
pub fn check() -> Result<Option<Release>> {
    let config = ureq::Agent::config_builder().https_only(true).timeout_global(Some(Duration::from_secs(10))).user_agent("stackrr");
    #[cfg(any(target_os = "macos", windows))]
    let config = {
        use ureq::tls::{RootCerts, TlsConfig, TlsProvider};
        config.tls_config(TlsConfig::builder().provider(TlsProvider::NativeTls).root_certs(RootCerts::PlatformVerifier).build())
    };
    let page = config.build().new_agent().head(LATEST).call().map_err(|e| match e {
        ureq::Error::StatusCode(code) => anyhow!("GitHub answered with status {code}."),
        _ => anyhow!("Can't reach GitHub. Check your internet connection."),
    })?;
    newer(&page.get_uri().to_string(), env!("CARGO_PKG_VERSION"))
}

/// The release at `page`, such as `.../releases/tag/v0.7.0`, if it is newer than `current`.
fn newer(page: &str, current: &str) -> Result<Option<Release>> {
    let version = page.split_once("/releases/tag/v").map_or("", |(_, v)| v);
    let latest = numbers(version).with_context(|| format!("No version in {page}"))?;
    let current = numbers(current).with_context(|| format!("{current} is not a release version"))?;
    Ok((latest > current).then(|| Release { version: version.into(), url: page.into() }))
}

/// Major, minor and patch number of a version such as `0.7.0`.
fn numbers(version: &str) -> Option<[u64; 3]> {
    let parts: Vec<u64> = version.split('.').map(|p| p.parse().ok()).collect::<Option<_>>()?;
    parts.try_into().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn found(tag: &str, current: &str) -> Option<String> {
        newer(&format!("https://github.com/bj4rnee/stackrr/releases/tag/{tag}"), current).unwrap().map(|r| r.version)
    }

    #[test]
    fn only_newer_releases_are_updates() {
        assert_eq!(found("v0.7.0", "0.6.9").as_deref(), Some("0.7.0"));
        assert_eq!(found("v1.0.0", "0.9.9").as_deref(), Some("1.0.0"));
        assert_eq!(found("v0.6.9", "0.6.9"), None);
        // a build from source ahead of the last release
        assert_eq!(found("v0.6.7", "0.6.9"), None);
        // by number, as text 0.6.10 sorts before 0.6.9
        assert_eq!(found("v0.6.10", "0.6.9").as_deref(), Some("0.6.10"));
        assert_eq!(found("v0.6.9", "0.6.10"), None);
    }

    #[test]
    fn the_link_is_the_release_page() {
        let page = "https://github.com/bj4rnee/stackrr/releases/tag/v0.7.0";
        assert_eq!(newer(page, "0.6.9").unwrap(), Some(Release { version: "0.7.0".into(), url: page.into() }));
    }

    #[test]
    fn pages_without_a_version_are_errors() {
        // where GitHub sends LATEST while there is no release
        let e = newer("https://github.com/bj4rnee/stackrr/releases", "0.6.9").unwrap_err().to_string();
        assert_eq!(e, "No version in https://github.com/bj4rnee/stackrr/releases");
        for tag in ["nightly", "v0.7", "v0.7.0-rc.1", "v0.7.0.1", "v"] {
            assert!(newer(&format!("https://github.com/bj4rnee/stackrr/releases/tag/{tag}"), "0.6.9").is_err(), "{tag}");
        }
    }

    /// The check fails for every release if this version is not three numbers.
    #[test]
    fn this_version_can_be_compared() {
        assert!(numbers(env!("CARGO_PKG_VERSION")).is_some());
    }
}
