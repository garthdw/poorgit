//! Integrations with hosting services and coding agents.

#[cfg(feature = "agents")]
pub(crate) mod agents;
#[cfg(feature = "reviews")]
pub mod merging;
#[cfg(feature = "pull-requests")]
pub mod pull_requests;
#[cfg(feature = "reviews")]
pub(crate) mod review;
#[cfg(feature = "reviews")]
pub mod reviews;

/// Makes `remote`'s repository the one pull requests go into, marking it as its forge has it.
#[cfg(any(feature = "pull-requests", feature = "reviews"))]
pub(crate) fn set_base_remote(
    repo: &mut poorgit_git::Repo,
    forges: &poorgit_hosting::forge::Forges,
    services: &std::collections::BTreeMap<String, String>,
    remote: &str,
) -> anyhow::Result<()> {
    use anyhow::Context as _;

    repo.reopen()?;
    let remotes = repo.remote_urls();
    let (_, url) = (remotes.iter().find(|(name, _)| name == remote))
        .with_context(|| format!("There is no remote {remote}"))?;
    let setting = forges.base_setting(url, services)?;
    repo.move_remote_setting(remote, setting.key, setting.value)
}
