//! Looks for a newer HomeLib on GitHub. Nothing is downloaded: the user gets a link.

use std::time::Duration;

use anyhow::{Context as _, Result};
use serde::Deserialize;

use super::torrserve::http_config;

/// This version of HomeLib.
pub const CURRENT: &str = env!("CARGO_PKG_VERSION");
/// The page of the latest release.
pub const PAGE: &str = concat!(env!("CARGO_PKG_REPOSITORY"), "/releases/latest");

#[derive(Deserialize)]
struct Release {
    tag_name: String,
}

/// The latest released version, if it is newer than `current`.
pub fn check(current: &str) -> Result<Option<String>> {
    // Drafts and pre-releases are never the latest.
    let url = PAGE.replacen("https://github.com/", "https://api.github.com/repos/", 1);
    let agent = http_config().timeout_global(Some(Duration::from_secs(15))).build().new_agent();
    let response = agent.get(url).call().context("GitHub не ответил")?;
    let release: Release =
        serde_json::from_reader(response.into_body().into_reader()).context("Непонятный ответ GitHub")?;
    Ok(newer(&release.tag_name, current))
}

/// The version in `tag` if it is higher than `current`. Tags look like `v1.2.3`.
fn newer(tag: &str, current: &str) -> Option<String> {
    let version = tag.strip_prefix('v').unwrap_or(tag);
    (parse(version)? > parse(current)?).then(|| version.to_owned())
}

fn parse(version: &str) -> Option<[u64; 3]> {
    let numbers: Vec<u64> = version.split('.').map(|part| part.parse().ok()).collect::<Option<_>>()?;
    numbers.try_into().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_higher_version_is_newer() {
        assert_eq!(newer("v0.1.10", "0.1.9").as_deref(), Some("0.1.10"));
        assert_eq!(newer("v1.0.0", "0.9.9").as_deref(), Some("1.0.0"));
        assert_eq!(newer("0.2.0", "0.1.9").as_deref(), Some("0.2.0"));
        assert_eq!(newer("v0.1.4", "0.1.4"), None);
        assert_eq!(newer("v0.1.4", "0.2.0"), None);
    }

    #[test]
    fn an_unknown_tag_is_not_an_update() {
        for tag in ["", "v", "nightly", "v9.9", "v9.9.9.9", "v9.9.9-beta"] {
            assert_eq!(newer(tag, "0.1.4"), None, "{tag}");
        }
    }

    #[test]
    fn the_current_version_can_be_compared() {
        assert!(parse(CURRENT).is_some());
    }
}
