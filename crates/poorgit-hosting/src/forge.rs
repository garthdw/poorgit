//! The hosting services that pull requests and reviews are read from, each a [`Forge`], and the
//! set of them that is enabled.

use std::collections::hash_map::Entry;
use std::collections::{BTreeMap, HashMap};
use std::fmt;
use std::sync::Arc;

use anyhow::{Context as _, Result};

use crate::pull_request::{
    BuildsOn, DiffLine, MergeOffer, PullRequest, ReviewRequest, Reviewable, Threads, ViewedState,
};
use crate::{HostedRepo, Provider};

/// A remote whose repository is on an enabled forge.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostedRemote {
    pub name: String,
    pub repo: HostedRepo,
}

/// The config of a remote, `remote.<name>.<key>`, that marks it as the one pull requests go into.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BaseSetting {
    pub key: &'static str,
    pub value: &'static str,
}

/// What was fetched from the repository that pull requests go into.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Fetched<T> {
    Found(T),
    /// No remote is on an enabled forge with the user signed in to its host.
    NoRemotes,
    /// Several remotes are, and none of them is known to be the one pull requests go into.
    AskBase(Vec<HostedRemote>),
}

/// A hosting service whose pull requests and reviews poorgit reads and writes.
pub trait Forge: Send + Sync {
    /// The service it is, which repositories and pull requests name.
    fn provider(&self) -> Provider;

    /// What to tell the user when no remote is on it with them signed in.
    fn no_remotes(&self) -> &'static str;

    /// Whether the user is signed in to it at `host`. Not being is no error: there are then just
    /// no pull requests to show. Not being able to tell is one.
    fn is_signed_in(&self, host: &str) -> Result<bool>;

    /// How a remote on it is marked as the one pull requests go into.
    fn base_setting(&self) -> BaseSetting;

    /// The newest few pull requests from each of `branches`, by their names on the remotes they
    /// are on, into `repo`.
    fn pull_requests(&self, repo: &HostedRepo, branches: &[String]) -> Result<Vec<PullRequest>>;

    /// The open pull requests into `repo` to review.
    fn reviewable(&self, repo: &HostedRepo) -> Result<Vec<Reviewable>>;

    fn threads(&self, pull_request: &Reviewable) -> Result<Threads>;

    /// Deletes comment `id` from the user's pending review, if it is still pending.
    fn delete_pending_comment(&self, pull_request: &Reviewable, id: &str) -> Result<()>;

    fn review(&self, request: &ReviewRequest) -> Result<()>;

    /// The ways its repository allows to merge `pull_request`, now or once it is ready, each with
    /// the message suggested for it, or turning off its auto-merge. Fails with why it can't be
    /// merged as it is, if so.
    fn merges(&self, pull_request: &Reviewable) -> Result<MergeOffer>;

    /// What each of the pull requests `ids` into `repo` builds on now, whether or not it is open.
    fn builds_on(&self, repo: &HostedRepo, ids: &[String]) -> Result<Vec<BuildsOn>>;

    /// Which files of `pull_request` the user has viewed, by path.
    fn viewed_files(&self, pull_request: &Reviewable) -> Result<BTreeMap<String, ViewedState>>;

    /// Marks the files of `pull_request` at `paths` as viewed, or as not `viewed`.
    fn mark_viewed(&self, pull_request: &Reviewable, paths: &[String], viewed: bool) -> Result<()>;

    /// The file of the image at `url` in the text of a pull request into `repo`.
    fn image(&self, repo: &HostedRepo, url: &str) -> Result<Vec<u8>>;

    /// The page of `pull_request` that shows the diff of `commits`, at `line` of the file at
    /// `path`, relative to the repository, or at the file.
    fn line_url(
        &self,
        pull_request: &PullRequest,
        commits: &str,
        path: &str,
        line: Option<DiffLine>,
    ) -> String;

    /// The page of `pull_request` that lists its checks.
    fn checks_url(&self, pull_request: &PullRequest) -> String;
}

/// The enabled forges, at most one for each service.
#[derive(Clone)]
pub struct Forges(Vec<Arc<dyn Forge>>);

impl Default for Forges {
    /// Those built in.
    fn default() -> Self {
        Self::new(vec![
            #[cfg(feature = "github")]
            Arc::new(crate::github::Gh::from_env()),
        ])
    }
}

impl fmt::Debug for Forges {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.debug_list()
            .entries(self.0.iter().map(|forge| forge.provider()))
            .finish()
    }
}

impl Forges {
    /// `forges`, of which a later one for the same service as an earlier one is ignored.
    pub fn new(forges: Vec<Arc<dyn Forge>>) -> Self {
        let mut enabled: Vec<Arc<dyn Forge>> = Vec::new();
        for forge in forges {
            if enabled
                .iter()
                .all(|kept| kept.provider() != forge.provider())
            {
                enabled.push(forge);
            }
        }
        Self(enabled)
    }

    /// None: no pull requests or reviews.
    pub fn none() -> Self {
        Self(Vec::new())
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn get(&self, provider: Provider) -> Option<&dyn Forge> {
        self.0
            .iter()
            .find(|forge| forge.provider() == provider)
            .map(|forge| forge.as_ref())
    }

    /// The forge `repo` is on, which must be enabled.
    pub fn for_repo(&self, repo: &HostedRepo) -> Result<&dyn Forge> {
        self.get(repo.provider)
            .with_context(|| format!("Pull requests on {:?} aren't enabled", repo.provider))
    }

    /// Those of `remotes`, by name and URL, that are on an enabled forge, as `services` may also
    /// say.
    pub fn remotes<'a>(
        &self,
        remotes: impl IntoIterator<Item = (&'a str, &'a str)>,
        services: &BTreeMap<String, String>,
    ) -> Vec<HostedRemote> {
        remotes
            .into_iter()
            .filter_map(|(name, url)| {
                // A remote on another service, or none, has no pull requests to show.
                let repo = HostedRepo::of_remote(url, services).ok()?;
                self.get(repo.provider).map(|_| HostedRemote {
                    name: name.to_owned(),
                    repo,
                })
            })
            .collect()
    }

    /// How to mark the remote at `url` as the one pull requests go into. `services` is as
    /// `HostedRepo::of_remote` has it.
    pub fn base_setting(
        &self,
        url: &str,
        services: &BTreeMap<String, String>,
    ) -> Result<BaseSetting> {
        let repo = HostedRepo::of_remote(url, services)?;
        Ok(self.for_repo(&repo)?.base_setting())
    }

    /// lazygit's `refreshGithubPullRequests`: what `fetch` gets from the one of `remotes` that
    /// pull requests go into, of those whose hosts the user is signed in to. `marked` finds the
    /// remote that has a setting.
    pub fn fetch_from_base<T>(
        &self,
        remotes: Vec<HostedRemote>,
        marked: impl Fn(BaseSetting) -> Result<Option<String>>,
        fetch: impl FnOnce(&dyn Forge, &HostedRemote) -> Result<T>,
    ) -> Result<Fetched<T>> {
        let remotes = self.signed_in(remotes)?;
        if remotes.is_empty() {
            return Ok(Fetched::NoRemotes);
        }
        let mut chosen = None;
        for forge in &self.0 {
            let has_remotes = (remotes.iter()).any(|it| it.repo.provider == forge.provider());
            if chosen.is_none() && has_remotes {
                chosen = marked(forge.base_setting())?;
            }
        }
        let Some(base) = base_remote(&remotes, chosen.as_deref()) else {
            return Ok(Fetched::AskBase(remotes));
        };
        match self.get(base.repo.provider) {
            Some(forge) => Ok(Fetched::Found(fetch(forge, base)?)),
            None => Ok(Fetched::NoRemotes),
        }
    }

    /// Those of `remotes` whose hosts the user is signed in to, asking once for each host.
    pub fn signed_in(&self, remotes: Vec<HostedRemote>) -> Result<Vec<HostedRemote>> {
        let mut hosts = HashMap::new();
        let mut signed_in = Vec::new();
        for remote in remotes {
            let repo = &remote.repo;
            let is_signed_in = match hosts.entry((repo.provider, repo.web_domain.clone())) {
                Entry::Occupied(known) => *known.get(),
                Entry::Vacant(unknown) => *unknown.insert(match self.get(repo.provider) {
                    Some(forge) => forge.is_signed_in(&repo.web_domain)?,
                    None => false,
                }),
            };
            if is_signed_in {
                signed_in.push(remote);
            }
        }
        Ok(signed_in)
    }

    /// What to tell the user when no remote is on an enabled forge with them signed in.
    pub fn no_remotes(&self) -> String {
        if self.is_empty() {
            return "No hosting service is enabled for pull requests".into();
        }
        self.0
            .iter()
            .map(|forge| forge.no_remotes())
            .collect::<Vec<_>>()
            .join("; ")
    }
}

/// lazygit's `getGithubBaseRemote`: the remote whose repository pull requests are made into.
/// That is the one `chosen` by the user, else the only one, else `upstream`, as the parent of a
/// fork is often called.
fn base_remote<'a>(remotes: &'a [HostedRemote], chosen: Option<&str>) -> Option<&'a HostedRemote> {
    let named = |name: &str| remotes.iter().find(|remote| remote.name == name);
    match (chosen, remotes) {
        (Some(name), _) => named(name),
        (None, [only]) => Some(only),
        (None, _) => named("upstream"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;

    fn remote(name: &str, url: &str) -> Result<HostedRemote> {
        Ok(HostedRemote {
            name: name.into(),
            repo: HostedRepo::of_remote(url, &BTreeMap::new())?,
        })
    }

    /// lazygit's `TestGetGithubBaseRemote`.
    #[test]
    fn takes_the_base_remote_chosen_else_the_only_one_else_upstream() -> Result<()> {
        let origin = remote("origin", "git@github.com:me/repo.git")?;
        let upstream = remote("upstream", "git@github.com:them/repo.git")?;
        let other = remote("other", "git@github.com:other/repo.git")?;
        let names = |remotes: &[HostedRemote], chosen| {
            base_remote(remotes, chosen).map(|remote| remote.name.clone())
        };
        let both = [origin.clone(), upstream.clone()];
        assert_eq!(names(&both, Some("origin")), Some("origin".into()));
        assert_eq!(names(&both, Some("gone")), None);
        assert_eq!(names(&both, None), Some("upstream".into()));
        assert_eq!(
            names(std::slice::from_ref(&origin), None),
            Some("origin".into())
        );
        assert_eq!(names(&[origin, other], None), None);
        assert_eq!(names(&[], None), None);
        Ok(())
    }

    #[test]
    fn has_no_remotes_without_forges() -> Result<()> {
        let forges = Forges::none();
        let remotes = forges.remotes([("origin", "git@github.com:me/repo.git")], &BTreeMap::new());
        assert_eq!(remotes, []);
        let origin = remote("origin", "git@github.com:me/repo.git")?;
        let fetched = forges.fetch_from_base(vec![origin], |_| Ok(None), |_, _| Ok(()))?;
        assert_eq!(fetched, Fetched::NoRemotes);
        assert_eq!(
            forges.no_remotes(),
            "No hosting service is enabled for pull requests"
        );
        Ok(())
    }
}
