//! The pull requests of the local branches, fetched from their forge in the background, as
//! lazygit's `refreshGithubPullRequests` fetches them (`docs/contributing/internals/pull-requests.md`).

use std::collections::{BTreeMap, HashMap};
use std::ops::RangeInclusive;
use std::path::Path;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

use anyhow::{Context as _, Result};
use poorgit_diff::Kind;
use poorgit_git::command_log::{CommandLog, Logged};
use poorgit_git::{Branch, Commit, CommitStatus, Remote, Repo};
use poorgit_hosting::HostedRepo;
use poorgit_hosting::forge::{Fetched, Forges, HostedRemote};
use poorgit_hosting::pull_request::{self, Cache, DiffLine, PullRequest, State, Tracking};

use crate::protocol::{Event, OnEvent};
use crate::{error_text, lock};

/// Tracks the pull requests of the local branches across refreshes, reading the cache once and
/// fetching from the forge when needed.
pub(crate) struct Follower {
    forges: Forges,
    /// The hosting service of each domain that its name doesn't tell.
    services: BTreeMap<String, String>,
    cache: Option<Cache<Vec<PullRequest>>>,
    log: CommandLog,
    /// Locked while the frontend is told of them, for it to learn of the latest last.
    tracker: Mutex<Tracker>,
    /// Whether to fetch them after the next refresh, whatever it reads. Apart from `tracker`,
    /// as a frontend may send a command while it is told something.
    wanted: AtomicBool,
}

impl Follower {
    pub(crate) fn new(
        forges: Forges,
        services: BTreeMap<String, String>,
        cache: Option<Cache<Vec<PullRequest>>>,
        log: CommandLog,
    ) -> Self {
        Self {
            forges,
            services,
            cache,
            log,
            tracker: Mutex::default(),
            wanted: AtomicBool::new(false),
        }
    }

    pub(crate) fn want(&self) {
        self.wanted.store(true, Ordering::Relaxed);
    }

    /// Makes `remote`'s repository the one pull requests go into, marking it as its forge has it,
    /// and has them fetched again.
    pub(crate) fn set_base_remote(&self, repo: &mut Repo, remote: &str) -> Result<()> {
        self.want();
        let remotes = hosted_remotes(repo, &self.forges, &self.services)?;
        let hosted = (remotes.iter().find(|it| it.name == remote)).with_context(|| {
            format!("No remote {remote} is on a service enabled for pull requests")
        })?;
        let setting = self.forges.for_repo(&hosted.repo)?.base_setting();
        repo.remotes()
            .move_setting(remote, setting.key, setting.value)
    }

    /// Reads the cache the first time, tells the frontend of any news, and returns the fetch to
    /// run in the background if one is needed.
    pub(crate) fn prepare(
        &self,
        workdir: &Path,
        basis: Basis,
        on_event: &OnEvent,
    ) -> Option<Fetch> {
        let mut tracker = lock(&self.tracker);
        if tracker.is_new() {
            match load_cached(workdir, self.cache.as_ref()) {
                Ok(cached) => tracker.cached(cached),
                Err(error) => on_event(Event::PullRequestsFound(Err(error_text(error)))),
            }
        }
        let fetch = tracker.refreshed(basis, &self.wanted, &self.forges, &self.services);
        Self::tell(&mut tracker, on_event);
        fetch
    }

    /// Runs `fetch` against the base remote's forge and tells the frontend what changed.
    pub(crate) fn fetch_and_report(
        &self,
        repo: &Mutex<Repo>,
        workdir: &Path,
        fetch: Fetch,
        on_event: &OnEvent,
    ) {
        let cache = self.cache.as_ref();
        let fetched = self::fetch(repo, workdir, &self.forges, cache, &self.log, fetch);
        let mut tracker = lock(&self.tracker);
        match tracker.fetched(fetched) {
            Ok(Some(remotes)) => on_event(Event::BaseRemoteNeeded(remotes)),
            Ok(None) => {}
            Err(error) => on_event(Event::PullRequestsFound(Err(error_text(error)))),
        }
        Self::tell(&mut tracker, on_event);
    }

    fn tell(tracker: &mut Tracker, on_event: &OnEvent) {
        if let Some(found) = tracker.news().transpose() {
            on_event(Event::PullRequestsFound(found.map_err(error_text)));
        }
    }
}

/// The remotes of `repo` on an enabled forge, as its config has them now. `services` is as
/// `HostedRepo::of_remote` has it.
pub(crate) fn hosted_remotes(
    repo: &mut Repo,
    forges: &Forges,
    services: &BTreeMap<String, String>,
) -> Result<Vec<HostedRemote>> {
    repo.reopen()?;
    let remotes = repo.remotes().urls();
    let remotes = (remotes.iter()).map(|(name, url)| (name.as_str(), url.as_str()));
    Ok(forges.remotes(remotes, services))
}

/// What a fetch asks for: the newest pull requests from each of `branches`, by their names on
/// their remotes, into one of `remotes`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Fetch {
    remotes: Vec<HostedRemote>,
    branches: Vec<String>,
}

/// Reads the pull requests an earlier run cached for `workdir`, if `cache` is given.
pub(crate) fn load_cached(
    workdir: &Path,
    cache: Option<&Cache<Vec<PullRequest>>>,
) -> Result<Vec<PullRequest>> {
    let cached = cache.map(|cache| cache.load(workdir)).transpose()?;
    Ok(cached.flatten().unwrap_or_default())
}

/// Fetches the pull requests `fetch` asks for from the base remote's forge, saving them to
/// `cache` for `workdir` and logging any cache error to `log`.
pub(crate) fn fetch(
    repo: &Mutex<Repo>,
    workdir: &Path,
    forges: &Forges,
    cache: Option<&Cache<Vec<PullRequest>>>,
    log: &CommandLog,
    fetch: Fetch,
) -> Result<Fetched<Vec<PullRequest>>> {
    let fetched = forges.fetch_from_base(
        fetch.remotes,
        |key| lock(repo).remotes().with_setting(key),
        |forge, base| forge.pull_requests(&base.repo, &fetch.branches),
    )?;
    if let Fetched::Found(pull_requests) = &fetched
        && let Some(cache) = cache
    {
        log_cache_error(log, cache.save(workdir, pull_requests.clone()));
    }
    Ok(fetched)
}

/// Logs to `log` why a cache couldn't be read or written, which only makes for a slower start.
pub(crate) fn log_cache_error<T>(log: &CommandLog, result: Result<T>) -> Option<T> {
    result
        .map_err(|error| {
            let error = format!("Error caching pull requests: {error:#}");
            log.log(Logged::Command(error));
        })
        .ok()
}

/// The branch a pull request goes into.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PullRequestInto {
    /// The repository's default branch.
    DefaultBranch,
    /// The upstream of this local branch.
    UpstreamOf(String),
    /// This branch, by its name on the remote.
    Branch(String),
}

/// The name on its remote of the upstream of local branch `name`, which a pull request is made from
/// or into.
pub fn upstream_of<'a>(branches: &'a [Branch], name: &str) -> Result<&'a str, String> {
    branches
        .iter()
        .find(|branch| branch.name == name)
        .and_then(|branch| branch.upstream.as_ref())
        .filter(|upstream| !upstream.is_local())
        .map(|upstream| upstream.branch.as_str())
        .ok_or_else(|| "Cannot open a pull request for a branch with no upstream".into())
}

/// lazygit's `GetPullRequestURL`: the page on `origin`'s hosting service that creates the pull
/// request of local branch `from` into `into`. `services` is as `HostedRepo::of_remote` has it.
pub fn page_to_create(
    from: &str,
    into: &PullRequestInto,
    branches: &[Branch],
    remotes: &[Remote],
    services: &BTreeMap<String, String>,
) -> Result<String, String> {
    let from = upstream_of(branches, from)?;
    let to = match into {
        PullRequestInto::DefaultBranch => None,
        PullRequestInto::UpstreamOf(branch) => Some(upstream_of(branches, branch)?),
        PullRequestInto::Branch(branch) => Some(branch.as_str()),
    };
    Ok(hosted_origin(remotes, services)?.pull_request_url(from, to))
}

/// The page of the commit whose whole hash is `hash` on `origin`'s hosting service. `services` is
/// as `HostedRepo::of_remote` has it.
pub fn commit_page(
    hash: &str,
    remotes: &[Remote],
    services: &BTreeMap<String, String>,
) -> Result<String, String> {
    Ok(hosted_origin(remotes, services)?.commit_url(hash))
}

fn hosted_origin(
    remotes: &[Remote],
    services: &BTreeMap<String, String>,
) -> Result<HostedRepo, String> {
    let origin = (remotes.iter())
        .find(|remote| remote.name == "origin")
        .ok_or("A remote named 'origin' does not exist")?;
    HostedRepo::of_remote(&origin.url, services).map_err(|error| format!("{error:#}"))
}

/// What the branches' pull requests follow from: each local branch's upstream, as its name,
/// its remote and its name there, and the remotes' URLs.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Basis {
    upstreams: Vec<(String, String, String)>,
    remotes: Vec<(String, String)>,
}

impl Basis {
    pub fn of(branches: &[Branch], remotes: &[Remote]) -> Self {
        Self {
            upstreams: branches
                .iter()
                .filter_map(|branch| {
                    let upstream = branch.upstream.as_ref().filter(|up| !up.is_local())?;
                    Some((
                        branch.name.clone(),
                        upstream.remote.clone(),
                        upstream.branch.clone(),
                    ))
                })
                .collect(),
            remotes: remotes
                .iter()
                .map(|remote| (remote.name.clone(), remote.url.clone()))
                .collect(),
        }
    }

    /// The remotes, by name and URL.
    fn remotes(&self) -> impl Iterator<Item = (&str, &str)> {
        let remotes = self.remotes.iter();
        remotes.map(|(name, url)| (name.as_str(), url.as_str()))
    }
}

/// The diff of commits of a branch, as its pull request shows it: lazygit's `PullRequestDiff`.
#[derive(Debug, PartialEq, Eq)]
pub struct PullRequestDiff<'a> {
    /// The local branch whose pull request would show the diff: in a stack of branches, each
    /// with a pull request of its own, the one the newest of the commits is on.
    pub branch: &'a str,
    /// Whether the commits are on more than one branch of such a stack, so that `branch`'s pull
    /// request doesn't hold them all.
    pub spans_branches: bool,
    /// Newest first, as their panel lists them.
    pub commits: &'a [Commit],
    /// The commit the diff starts after, where the pull request has it as one of its own; else
    /// it starts where the pull request does.
    pub base: Option<&'a str>,
}

impl PullRequestDiff<'_> {
    /// lazygit's `githubCommitRange`: the commits as a pull request's `/changes/` page names
    /// them, one by its hash, several as the commit they start after, then the newest. Where they
    /// start where the pull request does, that is `BASE`, as naming the commit it was opened
    /// against by its hash gets a page that can't find them.
    pub fn commit_range(&self) -> Option<String> {
        let newest = &self.commits.first()?.hash;
        Some(pull_request::commit_range(
            newest,
            self.base,
            self.commits.len() == 1,
        ))
    }
}

/// The line of its file a row of a diff is, as a pull request's page names it, as lazygit's
/// `githubDiffLineSuffix`: none for a row that is no line of the file, such as the header naming
/// it, which then stands for the file.
pub fn pull_request_line(kind: &Kind) -> Option<DiffLine> {
    match *kind {
        Kind::Deleted { old_line, .. } => Some(DiffLine::Old(old_line)),
        Kind::Added { new_line }
        | Kind::HunkHeader { new_line }
        | Kind::Context {
            new_line: Some(new_line),
        } => Some(DiffLine::New(new_line)),
        Kind::FileHeader
        | Kind::Context { new_line: None }
        | Kind::Span { .. }
        | Kind::NoNewline => None,
    }
}

/// Why a branch's pull request can't be acted on, as lazygit's `NoPullRequestForBranch`.
pub const NO_PULL_REQUEST: &str = "No pull request found for this branch";

/// The pull requests of the local branches, by their names.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PullRequests(HashMap<String, PullRequest>);

impl FromIterator<(String, PullRequest)> for PullRequests {
    fn from_iter<T: IntoIterator<Item = (String, PullRequest)>>(by_branch: T) -> Self {
        Self(by_branch.into_iter().collect())
    }
}

impl PullRequests {
    /// The pull request local branch `branch` is the head of.
    pub fn of(&self, branch: &str) -> Option<&PullRequest> {
        self.0.get(branch)
    }

    /// The pull request to show for local branch `branch`, unless it is one of `main_branches`
    /// and the pull request is done with, which lazygit takes for a mistake.
    pub fn shown(&self, branch: &str, main_branches: &[String]) -> Option<&PullRequest> {
        self.of(branch).filter(|pull_request| {
            !main_branches.iter().any(|main| main == branch)
                || matches!(pull_request.state, State::Open | State::Draft)
        })
    }

    /// Whether any branch is the head of a pull request, shown or not, which gives every branch's
    /// line a column for one, as in lazygit.
    pub fn any(&self) -> bool {
        !self.0.is_empty()
    }

    /// Why no pull request can be opened at a line of `diff`.
    pub fn line_refusal(&self, diff: Option<&PullRequestDiff>) -> Option<&'static str> {
        let Some(diff) = diff else {
            return Some(NO_PULL_REQUEST);
        };
        if diff.spans_branches {
            return Some("These commits are not all in the same pull request");
        }
        if self.of(diff.branch).is_none() {
            return Some(NO_PULL_REQUEST);
        }
        let mut commits = diff.commits.iter();
        if commits.all(|commit| commit.status == CommitStatus::Pushed) {
            return None;
        }
        Some(match diff.commits {
            [_] => "This commit is not part of the pull request",
            _ => "Not all of these commits are part of the pull request",
        })
    }

    /// lazygit's `pullRequestDiff`: which branch's pull request would show the diff of
    /// `commits[range]`, of a panel listing the commits of local branch `listed`, and which
    /// commit that diff starts after.
    ///
    /// That commit is the parent of the oldest of them, unless the pull request doesn't hold it:
    /// it holds only the commits of its branch that are pushed, and a parent on the branch below
    /// in a stack is the branch the pull request was opened against.
    pub fn diff<'a>(
        &self,
        commits: &'a [Commit],
        range: RangeInclusive<usize>,
        listed: &'a str,
        branches: &'a [Branch],
    ) -> Option<PullRequestDiff<'a>> {
        // Where branches share a head, the first listed wins, which is the checked-out one.
        let mut heads: HashMap<&str, &str> = HashMap::new();
        for branch in branches {
            if self.of(&branch.name).is_some() && !branch.hash.is_empty() {
                heads.entry(&branch.hash).or_insert(&branch.name);
            }
        }
        // The nearest branch with a pull request whose head is the commit or one listed above
        // it, skipping those on a main branch, as a branch whose head is one has been merged.
        let branch_at = |index: usize| {
            commits
                .iter()
                .take(index + 1)
                .rev()
                .filter(|commit| commit.status != CommitStatus::Merged && !commit.off_head)
                .find_map(|commit| heads.get(commit.hash.as_str()).copied())
                .unwrap_or(listed)
        };
        // Another branch's, listed in the whole graph, are of none of these.
        let shown = commits.get(range.clone())?;
        if shown.iter().any(|commit| commit.off_head) {
            return None;
        }
        let branch = branch_at(*range.start());
        let base = shown.last()?.parents.first().filter(|parent| {
            commits
                .iter()
                .enumerate()
                .find(|(_, commit)| &commit.hash == *parent)
                .is_some_and(|(index, commit)| {
                    commit.status == CommitStatus::Pushed && branch_at(index) == branch
                })
        });
        Some(PullRequestDiff {
            branch,
            spans_branches: branch_at(*range.end()) != branch,
            commits: shown,
            base: base.map(String::as_str),
        })
    }
}

/// When a session fetches the pull requests, and those it has found.
#[derive(Debug, Default)]
pub(crate) struct Tracker {
    found: Vec<PullRequest>,
    /// What the last refresh read, if any has.
    basis: Option<Basis>,
    /// What the last fetch asked for, to fetch again once it changes.
    fetched_for: Option<Basis>,
    in_flight: bool,
    /// Whether the user has been asked which remote pull requests go into, which is asked once
    /// a session, as lazygit asks.
    asked_for_base: bool,
    /// What the frontend was last told.
    told: PullRequests,
}

impl Tracker {
    /// Whether no refresh has read anything yet, for the cache to be read first.
    pub fn is_new(&self) -> bool {
        self.basis.is_none()
    }

    /// Takes the pull requests cached by an earlier run.
    pub fn cached(&mut self, pull_requests: Vec<PullRequest>) {
        self.found = pull_requests;
    }

    /// The fetch for what a refresh read, unless one is under way or the last was for the same.
    /// lazygit fetches whatever a refresh reads after a fetch, pull or push, and on a refresh asked
    /// for, for which `wanted` is set. It is left so until a fetch starts.
    pub fn refreshed(
        &mut self,
        basis: Basis,
        wanted: &AtomicBool,
        forges: &Forges,
        services: &BTreeMap<String, String>,
    ) -> Option<Fetch> {
        let basis = self.basis.insert(basis);
        if self.in_flight
            || !wanted.swap(false, Ordering::Relaxed) && self.fetched_for.as_ref() == Some(basis)
        {
            return None;
        }
        self.fetched_for = Some(basis.clone());
        self.in_flight = true;
        Some(Fetch {
            remotes: forges.remotes(basis.remotes(), services),
            branches: basis
                .upstreams
                .iter()
                .map(|(_, _, remote_branch)| remote_branch.clone())
                .collect(),
        })
    }

    /// Takes what a fetch found, giving the remotes to ask the user to choose from if it found
    /// no base remote.
    ///
    /// After one that failed, the next one asked for tries again, not the next refresh, which comes
    /// every few seconds and would fill the command log while the network is down.
    pub fn fetched(
        &mut self,
        fetched: Result<Fetched<Vec<PullRequest>>>,
    ) -> Result<Option<Vec<HostedRemote>>> {
        self.in_flight = false;
        let (found, ask) = match fetched? {
            Fetched::Found(pull_requests) => (pull_requests, None),
            Fetched::NoRemotes => (Vec::new(), None),
            Fetched::AskBase(remotes) => {
                let asked = std::mem::replace(&mut self.asked_for_base, true);
                (Vec::new(), (!asked).then_some(remotes))
            }
        };
        self.found = found;
        Ok(ask)
    }

    /// The branches' pull requests, if they aren't what this last gave.
    pub fn news(&mut self) -> Result<Option<PullRequests>> {
        let Some(basis) = &self.basis else {
            return Ok(None);
        };
        let upstreams = basis.upstreams.iter();
        let tracking = upstreams.map(|(branch, remote, remote_branch)| Tracking {
            branch,
            remote,
            remote_branch,
        });
        let remotes: Vec<_> = basis.remotes().collect();
        let matched = PullRequests(pull_request::by_branch(&self.found, tracking, &remotes)?);
        if matched == self.told {
            return Ok(None);
        }
        self.told.clone_from(&matched);
        Ok(Some(matched))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use poorgit_git::test_support::{blank_branch as branch, blank_commit};
    use pretty_assertions::assert_eq;

    fn commit(hash: &str, parent: Option<&str>, status: CommitStatus) -> Commit {
        Commit {
            status,
            ..blank_commit(hash, parent.as_slice())
        }
    }

    fn pull_request(branch: &str) -> PullRequest {
        PullRequest {
            head_ref_name: branch.into(),
            head_owner: "owner".into(),
            number: 1,
            title: String::new(),
            state: State::Open,
            checks: None,
            url: String::new(),
            provider: poorgit_hosting::Provider::GitHub,
        }
    }

    /// What a refresh reads of `branches`, each tracking the branch of its name on `origin`.
    fn basis(branches: &[&str]) -> Basis {
        let upstream = |&name: &&str| (name.into(), "origin".into(), name.into());
        Basis {
            upstreams: branches.iter().map(upstream).collect(),
            remotes: vec![("origin".into(), "git@github.com:owner/repo.git".into())],
        }
    }

    /// The branches that the fetch after a refresh asks for, if there is one.
    fn refresh(
        tracker: &mut Tracker,
        branches: &[&str],
        wanted: &AtomicBool,
    ) -> Option<Vec<String>> {
        let services = BTreeMap::new();
        let fetch = tracker.refreshed(basis(branches), wanted, &Forges::default(), &services)?;
        let remotes: Vec<_> = fetch.remotes.iter().map(|remote| &remote.name).collect();
        assert_eq!(remotes, ["origin"]);
        Some(fetch.branches)
    }

    #[test]
    fn fetches_once_the_branches_are_read_and_again_once_their_upstreams_change() -> Result<()> {
        let mut tracker = Tracker::default();
        let wanted = AtomicBool::new(false);
        let both = Some(vec!["main".into(), "topic".into()]);
        assert_eq!(refresh(&mut tracker, &["main", "topic"], &wanted), both);
        assert_eq!(refresh(&mut tracker, &["main"], &wanted), None, "under way");
        tracker.fetched(Ok(Fetched::Found(vec![pull_request("topic")])))?;
        let main = Some(vec!["main".into()]);
        assert_eq!(refresh(&mut tracker, &["main"], &wanted), main);
        tracker.fetched(Ok(Fetched::NoRemotes))?;
        assert_eq!(refresh(&mut tracker, &["main"], &wanted), None);
        Ok(())
    }

    #[test]
    fn fetches_again_when_wanted_even_after_failing() -> Result<()> {
        let mut tracker = Tracker::default();
        let wanted = AtomicBool::new(false);
        assert!(refresh(&mut tracker, &["main"], &wanted).is_some());
        wanted.store(true, Ordering::Relaxed);
        assert_eq!(refresh(&mut tracker, &["main"], &wanted), None, "under way");
        assert!(tracker.fetched(Err(anyhow::anyhow!("no network"))).is_err());
        assert!(refresh(&mut tracker, &["main"], &wanted).is_some());
        assert!(tracker.fetched(Err(anyhow::anyhow!("no network"))).is_err());
        assert_eq!(refresh(&mut tracker, &["main"], &wanted), None);
        Ok(())
    }

    #[test]
    fn tells_of_a_branchs_pull_request_only_when_it_changes() -> Result<()> {
        let mut tracker = Tracker::default();
        let wanted = AtomicBool::new(false);
        let topic = || pull_request("topic");
        let of_topic: PullRequests = [("topic".into(), topic())].into_iter().collect();
        tracker.cached(vec![topic()]);
        assert_eq!(tracker.news()?, None, "of no branch yet");
        refresh(&mut tracker, &["topic"], &wanted);
        assert_eq!(tracker.news()?, Some(of_topic.clone()), "the cached one");
        tracker.fetched(Ok(Fetched::Found(vec![topic()])))?;
        assert_eq!(tracker.news()?, None, "the same one");
        refresh(&mut tracker, &["main"], &wanted);
        assert_eq!(tracker.news()?, Some(PullRequests::default()));
        refresh(&mut tracker, &["topic"], &wanted);
        assert_eq!(tracker.news()?, Some(of_topic), "without another fetch");
        Ok(())
    }

    #[test]
    fn asks_once_which_remote_pull_requests_go_into() -> Result<()> {
        let mut tracker = Tracker::default();
        let ask = || Ok(Fetched::AskBase(Vec::new()));
        assert_eq!(tracker.fetched(ask())?, Some(Vec::new()));
        assert_eq!(tracker.fetched(ask())?, None);
        Ok(())
    }

    /// lazygit's `TestGithubCommitRange`.
    #[test]
    fn names_the_commits_of_a_pull_requests_page() {
        let commits = [
            commit("newest", Some("oldest"), CommitStatus::Pushed),
            commit("oldest", Some("parent"), CommitStatus::Pushed),
        ];
        let diff = |commits, base| PullRequestDiff {
            branch: "topic",
            spans_branches: false,
            commits,
            base,
        };
        let range = |commits, base| diff(commits, base).commit_range();
        assert_eq!(
            range(&commits[..1], Some("parent")).as_deref(),
            Some("newest")
        );
        assert_eq!(
            range(&commits, Some("parent")).as_deref(),
            Some("parent..newest")
        );
        assert_eq!(range(&commits, None).as_deref(), Some("BASE..newest"));
        assert_eq!(range(&[], None), None);
    }

    #[test]
    fn leaves_out_the_other_branches_of_the_whole_graph() {
        let commits = [
            commit("own", Some("base"), CommitStatus::Pushed),
            Commit {
                off_head: true,
                ..commit("other", Some("base"), CommitStatus::Pushed)
            },
            commit("base", None, CommitStatus::Pushed),
        ];
        let branches = [branch("topic", "own"), branch("elsewhere", "other")];
        let pull_requests = PullRequests(
            ["topic", "elsewhere"]
                .map(|branch| (branch.to_owned(), pull_request(branch)))
                .into(),
        );
        let diff = |index| pull_requests.diff(&commits, index..=index, "topic", &branches);
        assert_eq!(diff(2).map(|diff| diff.branch), Some("topic"));
        assert!(diff(1).is_none());
    }

    /// lazygit's `TestPullRequestDiff`.
    #[test]
    fn finds_the_pull_request_that_shows_a_diff_of_commits() {
        use CommitStatus::{Merged, Pushed, Unpushed};
        // A stack of two branches, newest first. The checked-out branch "upper" has had its tip
        // amended since it was pushed; it is based on "lower", which is based on a commit that
        // is in a main branch already.
        let all = [
            commit("upper-amended", Some("upper-2"), Unpushed),
            commit("upper-2", Some("upper-1"), Pushed),
            commit("upper-1", Some("lower-2"), Pushed),
            commit("lower-2", Some("lower-1"), Pushed),
            commit("lower-1", Some("merged"), Pushed),
            commit("merged", Some("ancient"), Merged),
            commit("ancient", None, Merged),
        ];
        let elsewhere = [commit("elsewhere", Some("unlisted"), Pushed)];
        let branches = [
            branch("upper", "upper-amended"),
            branch("lower", "lower-2"),
            // One without a pull request in the middle of "upper", and one whose pull request
            // was merged.
            branch("no-pull-request", "upper-1"),
            branch("merged-feature", "merged"),
        ];
        let with: PullRequests = ["upper", "lower", "merged-feature"]
            .map(|name| (name.to_owned(), pull_request(name)))
            .into_iter()
            .collect();
        let without = PullRequests::default();
        /// A case's name, the commits listed, the range shown and the pull requests, then the
        /// branch the diff is of, whether it spans branches, its commits and its base, if any.
        type Case<'a> = (
            &'a str,
            &'a [Commit],
            RangeInclusive<usize>,
            &'a PullRequests,
            Option<(&'a str, bool, RangeInclusive<usize>, Option<&'a str>)>,
        );
        let cases: [Case; 13] = [
            (
                "a commit of the checked-out branch starts after its parent",
                &all,
                1..=1,
                &with,
                Some(("upper", false, 1..=1, Some("upper-1"))),
            ),
            (
                "a range starts after the parent of its oldest commit",
                &all,
                0..=1,
                &with,
                Some(("upper", false, 0..=1, Some("upper-1"))),
            ),
            (
                "a commit of the branch below is in that branch's pull request",
                &all,
                3..=3,
                &with,
                Some(("lower", false, 3..=3, Some("lower-1"))),
            ),
            (
                "the first commit of a branch starts where its pull request does",
                &all,
                4..=4,
                &with,
                Some(("lower", false, 4..=4, None)),
            ),
            (
                "and so does the first commit of a branch based on another",
                &all,
                2..=2,
                &with,
                Some(("upper", false, 2..=2, None)),
            ),
            (
                "so does a range reaching down to it",
                &all,
                1..=2,
                &with,
                Some(("upper", false, 1..=2, None)),
            ),
            (
                "a range reaching down into the branch below spans both",
                &all,
                2..=3,
                &with,
                Some(("upper", true, 2..=3, None)),
            ),
            (
                "a range down from the head of the branch below is that branch's",
                &all,
                3..=4,
                &with,
                Some(("lower", false, 3..=4, None)),
            ),
            (
                "the head of a branch that is in a main branch already doesn't count",
                &all,
                5..=5,
                &with,
                Some(("lower", false, 5..=5, None)),
            ),
            (
                "the first commit of the repository starts where the pull request does",
                &all,
                6..=6,
                &with,
                Some(("lower", false, 6..=6, None)),
            ),
            (
                "a parent the panel doesn't list is none of the pull request's",
                &elsewhere,
                0..=0,
                &with,
                Some(("upper", false, 0..=0, None)),
            ),
            (
                "without any pull request, a commit is the listed branch's",
                &all,
                3..=3,
                &without,
                Some(("upper", false, 3..=3, Some("lower-1"))),
            ),
            ("nothing is shown", &[], 0..=0, &with, None),
        ];
        for (name, commits, range, pull_requests, expected) in cases {
            let expected = expected.map(|(branch, spans_branches, shown, base)| PullRequestDiff {
                branch,
                spans_branches,
                commits: &commits[shown],
                base,
            });
            assert_eq!(
                pull_requests.diff(commits, range, "upper", &branches),
                expected,
                "{name}"
            );
        }
    }
}
