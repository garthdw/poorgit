//! The pull requests of the local branches, fetched from their forge in the background, as
//! lazygit's `refreshGithubPullRequests` fetches them (`docs/contributing/internals/pull-requests.md`).

use std::collections::{BTreeMap, HashMap};
use std::ops::RangeInclusive;
use std::path::Path;
use std::sync::Mutex;

use anyhow::Result;
use poorgit_diff::Kind;
use poorgit_git::command_log::Logged;
use poorgit_git::{Branch, Commit, CommitStatus, Remote, Repo};
use poorgit_hosting::forge::{Fetched, Forges, HostedRemote};
use poorgit_hosting::pull_request::{self, Cache, DiffLine, PullRequest, State, Tracking};

use crate::lock;

/// What a fetch asks for: the newest pull requests from each of `branches`, by their names on
/// their remotes, into one of `remotes`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fetch {
    pub remotes: Vec<HostedRemote>,
    pub branches: Vec<String>,
}

/// Reads the pull requests an earlier run cached for `workdir`, if `cache` is given.
pub fn load_cached(workdir: &Path, cache: Option<&Cache>) -> Result<Vec<PullRequest>> {
    cache.map_or(Ok(Vec::new()), |cache| cache.load(workdir))
}

/// Fetches the pull requests `fetch` asks for from the base remote's forge, saving them to
/// `cache` for `workdir` and logging any cache error.
pub fn fetch(
    repo: &Mutex<Repo>,
    workdir: &Path,
    forges: &Forges,
    cache: Option<&Cache>,
    fetch: Fetch,
) -> Result<Fetched<Vec<PullRequest>>> {
    let fetched = forges.fetch_from_base(
        fetch.remotes,
        || lock(repo).github_base_remote(),
        |forge, base| forge.pull_requests(&base.repo, &fetch.branches),
    )?;
    if let Fetched::Found(pull_requests) = &fetched
        && let Some(cache) = cache
        && let Err(error) = cache.save(workdir, pull_requests)
    {
        let error = format!("Error caching pull requests: {error:#}");
        poorgit_git::command_log::log(Logged::Command(error));
    }
    Ok(fetched)
}

/// What the branches' pull requests follow from: each local branch's upstream, as its name,
/// its remote and its name there, and the remotes' URLs.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Basis {
    upstreams: Vec<(String, String, String)>,
    remotes: Vec<(String, String)>,
}

impl Basis {
    fn of(branches: &[Branch], remotes: &[Remote]) -> Self {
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
        Some(match self.commits {
            [_] => newest.clone(),
            _ => format!("{}..{newest}", self.base.unwrap_or("BASE")),
        })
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

#[derive(Debug, Default)]
pub struct PullRequests {
    fetched: Vec<PullRequest>,
    by_branch: HashMap<String, PullRequest>,
    /// What the last fetch asked for, to fetch again once it changes.
    fetched_for: Option<Basis>,
    /// Whether to fetch at the next refresh whatever it reads, as lazygit does after a fetch,
    /// pull or push, and on a refresh asked for.
    wanted: bool,
    in_flight: bool,
    /// Whether a fetch has answered, after which the cache, if it is read later, is stale.
    answered: bool,
    /// Whether the user has been asked which remote pull requests go into, which is asked once
    /// a session, as lazygit asks.
    asked_for_base: bool,
}

impl PullRequests {
    /// The pull request local branch `branch` is the head of.
    pub fn of(&self, branch: &str) -> Option<&PullRequest> {
        self.by_branch.get(branch)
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
        !self.by_branch.is_empty()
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
                .filter(|commit| commit.status != CommitStatus::Merged)
                .find_map(|commit| heads.get(commit.hash.as_str()).copied())
                .unwrap_or(listed)
        };
        let shown = commits.get(range.clone())?;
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

    /// Fetches again at the next refresh, even if no branch's upstream has changed.
    pub fn want(&mut self) {
        self.wanted = true;
    }

    /// The fetch for the branches and remotes a refresh read, unless one is under way or the
    /// last was for the same. The pull requests are matched to them again either way.
    pub fn refreshed(
        &mut self,
        branches: &[Branch],
        remotes: &[Remote],
        forges: &Forges,
        services: &BTreeMap<String, String>,
    ) -> Result<Option<Fetch>, String> {
        self.match_branches(branches, remotes)?;
        let basis = Basis::of(branches, remotes);
        if self.in_flight || !self.wanted && self.fetched_for.as_ref() == Some(&basis) {
            return Ok(None);
        }
        let fetch = Fetch {
            remotes: forges.remotes(
                remotes
                    .iter()
                    .map(|remote| (remote.name.as_str(), remote.url.as_str())),
                services,
            ),
            branches: basis
                .upstreams
                .iter()
                .map(|(_, _, remote_branch)| remote_branch.clone())
                .collect(),
        };
        self.fetched_for = Some(basis);
        self.wanted = false;
        self.in_flight = true;
        Ok(Some(fetch))
    }

    /// Takes what a fetch found, giving the remotes to ask the user to choose from if it found
    /// no base remote.
    pub fn fetched(
        &mut self,
        fetched: Fetched<Vec<PullRequest>>,
        branches: &[Branch],
        remotes: &[Remote],
    ) -> Result<Option<Vec<HostedRemote>>, String> {
        self.in_flight = false;
        self.answered = true;
        let ask = match fetched {
            Fetched::Found(pull_requests) => {
                self.fetched = pull_requests;
                None
            }
            Fetched::NoRemotes => {
                self.fetched.clear();
                None
            }
            Fetched::AskBase(remotes) => {
                self.fetched.clear();
                (!std::mem::replace(&mut self.asked_for_base, true)).then_some(remotes)
            }
        };
        self.match_branches(branches, remotes)?;
        Ok(ask)
    }

    /// The fetch failed. The next one asked for tries again, not the next refresh, which comes
    /// every few seconds and would fill the command log while the network is down.
    pub fn failed(&mut self) {
        self.in_flight = false;
    }

    /// Takes the pull requests cached by an earlier run, unless a fetch has answered since.
    pub fn cached(
        &mut self,
        pull_requests: Vec<PullRequest>,
        branches: &[Branch],
        remotes: &[Remote],
    ) -> Result<(), String> {
        if self.answered {
            return Ok(());
        }
        self.fetched = pull_requests;
        self.match_branches(branches, remotes)
    }

    fn match_branches(&mut self, branches: &[Branch], remotes: &[Remote]) -> Result<(), String> {
        let tracking = branches.iter().filter_map(|branch| {
            let upstream = branch.upstream.as_ref().filter(|up| !up.is_local())?;
            Some(Tracking {
                branch: &branch.name,
                remote: &upstream.remote,
                remote_branch: &upstream.branch,
            })
        });
        let remotes: Vec<_> = remotes
            .iter()
            .map(|remote| (remote.name.as_str(), remote.url.as_str()))
            .collect();
        self.by_branch = pull_request::by_branch(&self.fetched, tracking, &remotes)
            .map_err(|error| format!("{error:#}"))?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;

    fn commit(hash: &str, parent: Option<&str>, status: CommitStatus) -> Commit {
        Commit {
            hash: hash.into(),
            parents: parent.into_iter().map(Into::into).collect(),
            author_name: String::new(),
            author_email: String::new(),
            timestamp: 0,
            subject: String::new(),
            tags: Vec::new(),
            status,
            action: None,
        }
    }

    fn branch(name: &str, hash: &str) -> Branch {
        Branch {
            name: name.into(),
            hash: hash.into(),
            head: false,
            detached: false,
            timestamp: 0,
            upstream: None,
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
        let with = PullRequests {
            by_branch: ["upper", "lower", "merged-feature"]
                .map(|name| (name.to_owned(), pull_request(name)))
                .into(),
            ..PullRequests::default()
        };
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
