use std::time::Duration;

use anyhow::{Context, Result, ensure};
use reqwest::header::{CACHE_CONTROL, LOCATION};
use semver::Version;

pub const VERSION: &str = concat!("v", env!("CARGO_PKG_VERSION"));
const RELEASES: &str = "https://github.com/yulianjie/capterm/releases";
pub const LATEST_RELEASE: &str = "https://github.com/yulianjie/capterm/releases/latest";

pub async fn check() -> Result<Option<Version>> {
    let response = reqwest::Client::builder()
        .https_only(true)
        .redirect_policy(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(12))
        .build()?
        .get(LATEST_RELEASE)
        .header(CACHE_CONTROL, "no-cache")
        .send()
        .await?;
    ensure!(
        response.status().is_redirection(),
        "GitHub HTTP {}",
        response.status()
    );
    let location = response
        .headers()
        .get(LOCATION)
        .context("Missing release URL")?
        .to_str()?;
    newer_release(location, &Version::parse(env!("CARGO_PKG_VERSION"))?)
}

fn newer_release(location: &str, current: &Version) -> Result<Option<Version>> {
    let tag = location
        .strip_prefix(RELEASES)
        .and_then(|path| path.strip_prefix("/tag/v"))
        .context("Unexpected release URL")?;
    let latest = Version::parse(tag)?;
    let is_newer = latest.pre.is_empty() && latest.cmp_precedence(current).is_gt();
    Ok(is_newer.then_some(latest))
}

pub fn release_url(version: &Version) -> String {
    format!("{RELEASES}/tag/v{version}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn latest_release_uses_version_precedence() -> Result<()> {
        let current = Version::parse("0.1.9")?;
        let latest = Version::parse("0.1.10")?;
        assert_eq!(
            newer_release(&release_url(&latest), &current)?,
            Some(latest)
        );
        assert_eq!(newer_release(&release_url(&current), &current)?, None);
        assert_eq!(
            newer_release(&release_url(&Version::parse("0.1.8")?), &current)?,
            None
        );
        assert_eq!(
            newer_release(&release_url(&Version::parse("0.2.0-rc.1")?), &current)?,
            None
        );
        assert!(newer_release("https://example.org/releases/tag/v0.1.10", &current).is_err());
        Ok(())
    }
}
