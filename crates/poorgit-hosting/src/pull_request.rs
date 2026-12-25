//! Pull requests and the reviews of them, whichever hosting service they are on.

use std::collections::hash_map::Entry;
use std::collections::{BTreeMap, HashMap};
use std::io::Write as _;
use std::marker::PhantomData;
use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result};
use regex::Regex;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use crate::{HostedRepo, OWNER_REPO_URLS, Provider};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum State {
    Open,
    /// Open, but not yet ready for review.
    Draft,
    Merged,
    Closed,
}

/// The state of a pull request's checks taken together, which are those of GitHub's
/// `StatusState`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum Checks {
    Success,
    Pending,
    Failure,
    Error,
    Expected,
}

/// A line of a file in a diff: of its new version, or for a deleted line, of its old one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiffLine {
    New(u32),
    Old(u32),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PullRequest {
    /// The branch it is from, by its name in the repository it is from.
    pub head_ref_name: String,
    /// The owner of the repository it is from: a fork's, for a pull request from one.
    pub head_owner: String,
    pub number: u64,
    pub title: String,
    pub state: State,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checks: Option<Checks>,
    pub url: String,
    /// The service it is on. A cache without it holds GitHub's, the only service whose pull
    /// requests poorgit read when it was written.
    #[serde(default = "github")]
    pub provider: Provider,
}

fn github() -> Provider {
    Provider::GitHub
}

/// An open pull request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Reviewable {
    pub repo: HostedRepo,
    /// What its hosting service knows it by.
    pub id: String,
    pub summary: PullRequest,
    /// Empty once the account is deleted.
    pub author: String,
    /// Its description, as Markdown.
    pub body: String,
    /// The branch it goes into.
    pub base_ref_name: String,
    /// The number of the open pull request whose branch that is, unless they are in a stack
    /// together.
    pub based_on: Option<u64>,
    pub stack: Option<StackEntry>,
    /// The commit of that branch which its hosting service compares it with. GitHub moves it only
    /// with a push to the pull request, so it may be behind `base_tip`.
    pub base: String,
    /// That branch's tip, which it would be merged into.
    pub base_tip: String,
    pub head: String,
    /// Whether it can't be merged as both branches changed the same lines: none while its hosting
    /// service works that out, as after a push to either.
    pub conflicts: Option<bool>,
    /// Whether its hosting service will merge it by itself once it is ready.
    pub auto_merge: bool,
    /// How many comments the user's pending review of it has.
    pub pending: usize,
}

impl Reviewable {
    /// Whether its branch is in another repository than the one it goes into.
    pub fn is_from_fork(&self) -> bool {
        !(self.summary.head_owner).eq_ignore_ascii_case(&self.repo.owner)
    }
}

/// The place of a pull request in the stack that its hosting service keeps it in.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StackEntry {
    /// The stack's own number in its repository.
    pub number: u64,
    /// The branch that the stack goes into.
    pub base: String,
    /// From 1, the lowest, counting those merged already, as `size` does.
    pub position: usize,
    pub size: usize,
}

/// Where in a pull request's diff a comment goes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Place {
    pub path: String,
    /// The first and last line it is on, or none for the file.
    pub lines: Option<(DiffLine, DiffLine)>,
}

/// The comments on a pull request.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Threads {
    /// The commit whose lines they are on.
    pub head: String,
    pub threads: Vec<Thread>,
    /// The oldest first.
    pub remarks: Vec<Remark>,
}

/// A comment on a pull request as a whole, or a review of it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Remark {
    /// Empty once the account is deleted.
    pub author: String,
    /// When it was written, in seconds since the Unix epoch.
    pub created: i64,
    /// Markdown.
    pub body: String,
    pub kind: RemarkKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum RemarkKind {
    #[serde(skip)]
    Comment,
    Commented,
    Approved,
    ChangesRequested,
    Dismissed,
}

/// A comment and the replies to it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Thread {
    /// What its hosting service knows it by.
    pub id: String,
    pub place: Place,
    /// Whether commits since changed its lines, so that `place` is where they were.
    pub is_outdated: bool,
    /// The hunk it was written on, down to its last line; empty for one on a file.
    pub code: String,
    pub is_resolved: bool,
    /// The oldest first.
    pub comments: Vec<Comment>,
}

impl Thread {
    pub fn state(&self) -> ThreadState {
        if self.comments.iter().any(|comment| comment.is_pending) {
            ThreadState::Pending
        } else if self.is_resolved {
            ThreadState::Resolved
        } else {
            ThreadState::Open
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Comment {
    /// What its hosting service knows it by.
    pub id: String,
    /// Empty once the account is deleted.
    pub author: String,
    /// When it was written, in seconds since the Unix epoch.
    pub created: i64,
    /// Markdown.
    pub body: String,
    /// Whether it is in the user's pending review.
    pub is_pending: bool,
}

/// Whether the user has viewed a file of a pull request, as its hosting service remembers it.
/// Ordered by which matters most among the files of a directory.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ViewedState {
    Viewed,
    Unviewed,
    /// Viewed, but changed by commits since.
    #[serde(rename = "DISMISSED")]
    ChangedSince,
}

/// Ordered by which matters most where several are on a line.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum ThreadState {
    Resolved,
    Open,
    /// With a comment in the user's pending review.
    Pending,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    Comment,
    Approve,
    RequestChanges,
}

/// How a pull request's commits get into the branch it goes into.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum MergeMethod {
    Merge,
    Squash,
    Rebase,
    /// That of the merge queue of its branch, which merges it in turn.
    Queue,
}

/// What can be done about merging a pull request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MergeOffer {
    /// Merging it in one of these ways, the user's usual one first.
    Ways(Vec<Merge>),
    /// Having it no longer merged by itself.
    TurnOffAutoMerge(AutoMerge),
}

/// Pull requests that their hosting service will merge by itself once they are all ready.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AutoMerge {
    /// Their numbers, the lowest in their stack first.
    pub covers: Vec<u64>,
    pub is_stack: bool,
}

/// A way to merge a pull request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Merge {
    pub method: MergeMethod,
    /// The branch that all it merges go into, which may have changed since the pull request was
    /// listed.
    pub base: String,
    /// The pull request that `base` was the branch of, if it is merged already and the branch is as
    /// it was then, so that what goes into it now gets no further by itself.
    pub base_merged: Option<MergedBase>,
    /// That of the commit it makes: none for a rebase, whose commits keep theirs, for a queue,
    /// which writes its own, or where others merge with it, each by a commit of its own.
    pub message: Option<MergeMessage>,
    pub stack: Option<Stack>,
    /// Whether it waits for the checks and reviews that the branch requires, rather than being
    /// done at once.
    pub when_ready: bool,
}

impl Merge {
    /// Whether the pull request is merged once this is done, not some time later.
    pub fn is_immediate(&self) -> bool {
        !self.when_ready && self.method != MergeMethod::Queue
    }

    /// The numbers of `pull_request` and those that merge with it, the lowest in its stack first.
    pub fn numbers(&self, pull_request: &Reviewable) -> Vec<u64> {
        let below = self.stack.iter().flat_map(|stack| &stack.below);
        below
            .map(|it| it.number)
            .chain([pull_request.summary.number])
            .collect()
    }
}

/// A merged pull request whose branch another still goes into.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MergedBase {
    pub number: u64,
    /// The branch that it was merged into.
    pub into: String,
}

/// Pull requests that each go into the branch of the one below, as their hosting service keeps
/// them together. One merges with all of those below it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stack {
    /// The open ones below a pull request, the lowest first.
    pub below: Vec<StackMember>,
    /// The open ones above it, the lowest first, which stay open once it merges.
    pub above: Vec<StackMember>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StackMember {
    pub number: u64,
    pub title: String,
}

/// A pull request, and what it builds on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BuildsOn {
    /// It as it is now.
    pub pull_request: Reviewable,
    /// The open ones whose branch it goes into. Several can be of one branch, into different ones.
    pub open: Vec<Reviewable>,
    /// The merged one whose branch it goes into, if the branch is as it was then.
    pub merged: Option<MergedBase>,
}

/// Pull requests to keep in a stack from now on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StackLink {
    /// The top of the stack to add them to, or none to make one of them.
    pub on: Option<StackTop>,
    /// The branch that the stack goes into.
    pub base: String,
    /// The lowest first, each going into the branch of the one before.
    pub pull_requests: Vec<StackMember>,
}

impl StackLink {
    /// The numbers of those that it puts in the stack, the lowest first.
    pub fn numbers(&self) -> Vec<u64> {
        self.pull_requests.iter().map(|it| it.number).collect()
    }
}

/// The highest pull request of a stack.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StackTop {
    /// The stack's own number in its repository.
    pub stack: u64,
    pub pull_request: u64,
    pub position: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MergeMessage {
    pub headline: String,
    /// Perhaps empty.
    pub body: String,
}

/// A change to a pull request: to the user's pending review of it, which is started if there is
/// none, merging it now or later, or what it goes into or with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReviewRequest {
    pub pull_request: Reviewable,
    pub change: ReviewChange,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReviewChange {
    Comment {
        place: Place,
        body: String,
    },
    Reply {
        /// The ID of the thread it is to.
        thread: String,
        body: String,
    },
    Submit {
        verdict: Verdict,
        /// Perhaps empty.
        summary: String,
    },
    Merge(Merge),
    TurnOffAutoMerge(AutoMerge),
    /// Having it go into this branch instead.
    ChangeBase(String),
    /// Putting it in a stack with others.
    LinkStack(StackLink),
}

/// A local branch's upstream, as its config names it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Tracking<'a> {
    pub branch: &'a str,
    /// A remote's name, or a URL, as `gh pr checkout` gives a fork's branch.
    pub remote: &'a str,
    /// The upstream's name on that remote.
    pub remote_branch: &'a str,
}

/// lazygit's `GenerateGithubPullRequestMap`: the pull request of each local branch whose upstream
/// is the head of one, by the upstream's name and the owner of its remote's repository, which is
/// a fork's for a pull request from one. The newest of several wins, as they come newest first.
pub fn by_branch<'a>(
    pull_requests: &[PullRequest],
    tracking: impl IntoIterator<Item = Tracking<'a>>,
    remotes: &[(&str, &str)],
) -> Result<HashMap<String, PullRequest>> {
    let mut by_head = HashMap::new();
    for pull_request in pull_requests {
        let key = (
            pull_request.head_owner.to_lowercase(),
            pull_request.head_ref_name.as_str(),
        );
        by_head.entry(key).or_insert(pull_request);
    }
    let mut by_branch = HashMap::new();
    // Reading an owner compiles regexes, and most branches share a remote.
    let mut owners: HashMap<&str, Option<String>> = HashMap::new();
    for tracking in tracking {
        let url = remotes
            .iter()
            .find(|(name, _)| *name == tracking.remote)
            .map_or(tracking.remote, |(_, url)| url);
        let owner = match owners.entry(url) {
            Entry::Occupied(owner) => owner.into_mut(),
            Entry::Vacant(unread) => unread.insert(owner_of_url(url)?),
        };
        let Some(owner) = owner else {
            continue;
        };
        if let Some(pull_request) = by_head.get(&(owner.to_lowercase(), tracking.remote_branch)) {
            by_branch.insert(tracking.branch.to_owned(), (*pull_request).clone());
        }
    }
    Ok(by_branch)
}

/// The owner of the repository at `url`, as lazygit's `GetRepoInfoFromURL` reads it.
fn owner_of_url(url: &str) -> Result<Option<String>> {
    for pattern in OWNER_REPO_URLS {
        if let Some(captures) = Regex::new(pattern)?.captures(url) {
            return Ok(captures
                .name("owner")
                .map(|owner| owner.as_str().to_owned()));
        }
    }
    Ok(None)
}

/// The pull requests last fetched for each repository, by its path, so that they show at
/// startup before a fetch is back.
#[derive(Debug, Clone)]
pub struct Cache<T> {
    path: PathBuf,
    of: PhantomData<fn() -> T>,
}

impl<T: Serialize + DeserializeOwned> Cache<T> {
    /// The file `name` in poorgit's directory of the platform's cache directory.
    pub fn named(name: &str) -> Option<Self> {
        Some(Self::at(poorgit_platform::cache_dir()?.join(name)))
    }

    pub fn at(path: PathBuf) -> Self {
        Self {
            path,
            of: PhantomData,
        }
    }

    /// What was saved last for the repository at `repo`, if anything.
    pub fn load(&self, repo: &Path) -> Result<Option<T>> {
        Ok(self.read()?.remove(&repo_key(repo)))
    }

    pub fn save(&self, repo: &Path, value: T) -> Result<()> {
        // What can't be read is replaced, as it would never be read otherwise.
        let mut by_repo = self.read().unwrap_or_default();
        // Otherwise those of every repository ever opened stay.
        by_repo.retain(|repo, _| Path::new(repo).exists());
        by_repo.insert(repo_key(repo), value);
        let mut json = serde_json::to_string_pretty(&by_repo)?;
        json.push('\n');
        match self.replace(&json) {
            // As lazygit, which users with a read-only cache asked to fail quietly.
            Err(error) if error.kind() == std::io::ErrorKind::PermissionDenied => Ok(()),
            written => written.with_context(|| format!("writing {}", self.path.display())),
        }
    }

    /// Writes `json` beside the cache first, for quitting meanwhile not to leave half of it.
    fn replace(&self, json: &str) -> std::io::Result<()> {
        let dir = self.path.parent().unwrap_or(Path::new("."));
        std::fs::create_dir_all(dir)?;
        let mut file = tempfile::NamedTempFile::new_in(dir)?;
        file.write_all(json.as_bytes())?;
        file.persist(&self.path)?;
        Ok(())
    }

    fn read(&self) -> Result<BTreeMap<String, T>> {
        match std::fs::read(&self.path) {
            Ok(json) if json.is_empty() => Ok(BTreeMap::new()),
            Ok(json) => serde_json::from_slice(&json)
                .with_context(|| format!("reading {}", self.path.display())),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(BTreeMap::new()),
            Err(error) => Err(error).with_context(|| format!("reading {}", self.path.display())),
        }
    }
}

fn repo_key(repo: &Path) -> String {
    repo.to_string_lossy().into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;

    fn pull_request(head: &str, owner: &str, number: u64) -> PullRequest {
        PullRequest {
            head_ref_name: head.into(),
            head_owner: owner.into(),
            number,
            title: format!("PR {number}"),
            state: State::Open,
            checks: None,
            url: format!("https://github.com/jesseduffield/lazygit/pull/{number}"),
            provider: Provider::GitHub,
        }
    }

    /// lazygit's `TestGenerateGithubPullRequestMap`.
    #[test]
    fn matches_pull_requests_to_branches_by_upstream_and_owner() -> Result<()> {
        let remotes = [
            ("origin", "git@github.com:jesseduffield/lazygit.git"),
            ("contributor", "git@github.com:contributor/lazygit.git"),
        ];
        let tracking = |branch, remote, remote_branch| Tracking {
            branch,
            remote,
            remote_branch,
        };
        let pull_requests = [
            pull_request("feature-branch", "jesseduffield", 42),
            pull_request("fix-bug", "Contributor", 99),
            pull_request("other", "someone-else", 7),
            pull_request("my-branch", "contributor", 55),
            pull_request("renamed", "jesseduffield", 61),
            pull_request("renamed", "jesseduffield", 60),
        ];
        let by_branch = by_branch(
            &pull_requests,
            [
                tracking("feature-branch", "origin", "feature-branch"),
                tracking("fix-bug", "contributor", "fix-bug"),
                tracking("other", "origin", "other"),
                tracking(
                    "my-branch",
                    "https://github.com/contributor/lazygit.git",
                    "my-branch",
                ),
                tracking("local-name", "origin", "renamed"),
            ],
            &remotes,
        )?;
        let mut numbers: Vec<_> = by_branch
            .iter()
            .map(|(branch, pull_request)| (branch.as_str(), pull_request.number))
            .collect();
        numbers.sort();
        assert_eq!(
            numbers,
            [
                ("feature-branch", 42),
                ("fix-bug", 99),
                ("local-name", 61),
                ("my-branch", 55),
            ]
        );
        Ok(())
    }

    #[test]
    fn caches_each_repositorys_pull_requests() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let cache = Cache::at(dir.path().join("poorgit").join("github_pull_requests.json"));
        let (one, two) = (dir.path().join("one"), dir.path().join("two"));
        let (one, two) = (one.as_path(), two.as_path());
        std::fs::create_dir(one)?;
        std::fs::create_dir(two)?;
        assert_eq!(cache.load(one)?, None);
        cache.save(one, vec![pull_request("a", "me", 1)])?;
        cache.save(two, vec![pull_request("b", "me", 2)])?;
        assert_eq!(cache.load(one)?, Some(vec![pull_request("a", "me", 1)]));
        assert_eq!(cache.load(two)?, Some(vec![pull_request("b", "me", 2)]));
        std::fs::write(&cache.path, "{")?;
        assert!(cache.load(one).is_err());
        cache.save(one, Vec::new())?;
        assert_eq!(cache.load(one)?, Some(Vec::new()));
        Ok(())
    }

    #[test]
    fn reads_a_cached_pull_request_without_its_service_as_githubs() -> Result<()> {
        let cached: PullRequest = serde_json::from_str(
            r#"{"headRefName": "a", "headOwner": "me", "number": 1, "title": "PR 1",
                "state": "OPEN", "url": "https://github.com/jesseduffield/lazygit/pull/1"}"#,
        )?;
        assert_eq!(cached, pull_request("a", "me", 1));
        Ok(())
    }

    #[test]
    fn forgets_the_pull_requests_of_repositories_that_are_gone() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let cache = Cache::at(dir.path().join("github_pull_requests.json"));
        let (kept, gone) = (dir.path().join("kept"), dir.path().join("gone"));
        std::fs::create_dir(&kept)?;
        std::fs::create_dir(&gone)?;
        cache.save(&gone, vec![pull_request("a", "me", 1)])?;
        std::fs::remove_dir(&gone)?;
        cache.save(&kept, vec![pull_request("b", "me", 2)])?;
        assert_eq!(
            cache.read()?.into_keys().collect::<Vec<_>>(),
            [repo_key(&kept)]
        );
        Ok(())
    }
}
