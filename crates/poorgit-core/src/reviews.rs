//! Reading and writing reviews of open pull requests on their forge.

use std::sync::Mutex;

use anyhow::Result;
use poorgit_git::Repo;
use poorgit_hosting::forge::{Fetched, Forges, HostedRemote};
use poorgit_hosting::pull_request::{ReviewRequest, Reviewable, Threads};

use crate::lock;

/// The open pull requests, and the remote they go into.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Loaded {
    pub remote: String,
    pub pull_requests: Vec<Reviewable>,
}

/// The tips of a pull request's branches, and the remote to fetch them from.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Commits {
    pub remote: String,
    pub base: String,
    pub head: String,
}

/// Lists the open pull requests into the base remote's repository.
pub fn load(
    repo: &Mutex<Repo>,
    forges: &Forges,
    remotes: Vec<HostedRemote>,
) -> Result<Fetched<Loaded>> {
    forges.fetch_from_base(
        remotes,
        || lock(repo).github_base_remote(),
        |forge, base| {
            Ok(Loaded {
                remote: base.name.clone(),
                pull_requests: forge.reviewable(&base.repo)?,
            })
        },
    )
}

/// Reads the threads and remarks on `pull_request`.
pub fn threads(forges: &Forges, pull_request: &Reviewable) -> Result<Threads> {
    forges.for_repo(&pull_request.repo)?.threads(pull_request)
}

/// Deletes comment `id` of the pending review of `pull_request`, serialized by `reviewing`.
pub fn delete_comment(
    reviewing: &Mutex<()>,
    forges: &Forges,
    pull_request: &Reviewable,
    id: &str,
) -> Result<()> {
    let _one_at_a_time = lock(reviewing);
    forges
        .for_repo(&pull_request.repo)?
        .delete_pending_comment(pull_request, id)
}

/// Sends `request` to its forge, serialized by `reviewing`.
pub fn review(reviewing: &Mutex<()>, forges: &Forges, request: &ReviewRequest) -> Result<()> {
    let _one_at_a_time = lock(reviewing);
    forges.for_repo(&request.pull_request.repo)?.review(request)
}
