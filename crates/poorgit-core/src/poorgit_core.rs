//! What any of poorgit's frontends shows of a repository, read without a UI.
//!
//! Each name has one path. The public modules are families of functions, and of the types those
//! take, that read by their module's name, such as `choices::push`. Everything else is at the root.

mod diffs;
mod frontend;
mod integrations;
mod ops;
mod protocol;
mod session;
mod settings;

pub use frontend::{amended, choices, rules, wording};
#[cfg(feature = "pull-requests")]
pub use integrations::pull_requests;
#[cfg(feature = "reviews")]
pub use integrations::{merging, reviews};

use diffs::{diff_selection, files, files_to_open, render, shown_diff};
#[cfg(feature = "agents")]
use integrations::agents;
#[cfg(feature = "reviews")]
use integrations::review;
use ops::{
    bisect, branches, commits, copying, rebase, rebase_plan, staging, stash, submodules, sync,
};
use session::{background_fetch, queue, workflow};

pub use background_fetch::FetchTimes;
pub use bisect::{BisectOp, DefaultBisectTerm};
pub use branches::{
    BranchComparison, BranchDeletion, BranchFailure, BranchOp, Checkout, CheckoutOp, CommitsOf,
    LeftWorktrees,
};
pub use commits::CommitOp;
pub use copying::TextToCopy;
pub use diff_selection::DiffSelection;
pub use files::{CommitLayout, DiffRange, WantedOrder, WorkingTreeFiles};
pub use files_to_open::{FileVersion, OfDiff, edit_command, full_path, paths_to_open};
#[cfg(feature = "agents")]
pub use protocol::{AgentCommand, AgentEvent};
pub use protocol::{CancelReason, Cancelled, Change, Command, Event, UndoDirection};
#[cfg(feature = "reviews")]
pub use protocol::{ReviewCommand, ReviewEvent};
pub use queue::{SentChange, Unfinished};
pub use rebase::{
    AfterSquashMerge, AmendContent, CommitPlacement, FixupsOf, MergePlan, PatchDirection, PatchOp,
    RebaseFailure, RebaseOp,
};
pub use render::{
    CountedDiff, CountedLines, DiffRequest, DiffSettings, FileLineCounts, GeneratedFiles, Source,
    diff_tool_command,
};
#[cfg(feature = "reviews")]
pub use review::{Changes, FetchedCommits, Review};
pub use session::Session;
pub use settings::{Capabilities, Settings, load_config};
pub use shown_diff::{ShownDiff, diff_lines};
pub use staging::{DiscardOp, EntityStaging, LossFailure, PaneFile, SelectedLines};
pub use stash::{StashOp, stash_label};
pub use submodules::SubmoduleOp;
pub use sync::{RemoteOp, SyncFailure, SyncOp, TagOp};

use std::sync::{Mutex, MutexGuard, PoisonError};

use anyhow::Result;
use poorgit_config as config;
use poorgit_git::{
    Bisect, Branch, Commit, File, Head, LogFilter, LogOptions, Operation, ReflogEntry, Refs,
    Remote, Repo, Stop, Submodule, Tag, Worktree,
};
use poorgit_graph::Graph;

fn error_text(error: anyhow::Error) -> String {
    format!("{error:#}")
}

/// lazygit's `commitLimit`: how many commits are read until the user scrolls to them.
pub const COMMIT_LIMIT: usize = 300;

/// What a refresh reads from the repository.
#[derive(Debug)]
pub struct Snapshot {
    pub head: Head,
    pub files: Vec<File>,
    pub commits: GraphedCommits,
    /// The most commits that were read, or `None` for all of them.
    pub commit_limit: Option<usize>,
    pub branches: Vec<Branch>,
    pub remotes: Vec<Remote>,
    /// Whether a branch with no upstream is pushed to one of the same name, as
    /// `push.default: current` has it.
    pub pushes_to_current: bool,
    /// Whether a rebase moves the branches pointing at the commits it rebases, as
    /// `rebase.updateRefs` has it.
    pub updates_refs: bool,
    /// The stash's entries, newest first.
    pub stash: Vec<ReflogEntry>,
    /// `HEAD`'s reflog, newest first.
    pub reflog: Vec<ReflogEntry>,
    pub tags: Vec<Tag>,
    /// Where the rebase, merge or the like under way has stopped.
    pub stop: Option<Stop>,
    /// The branch the rebase under way rebases, which `HEAD` is detached from meanwhile.
    pub rebased_branch: Option<String>,
    /// The subject of a merge aborted in the rebase under way, which goes on without it.
    pub aborted_merge: Option<String>,
    /// The bisect under way. The commits are then those it looks through, rather than `HEAD`'s.
    pub bisect: Option<Bisect>,
    pub worktrees: Vec<Worktree>,
    pub submodules: Vec<Submodule>,
}

impl Snapshot {
    /// The rebase, merge or the like under way, derived from `stop`.
    pub fn operation(&self) -> Option<Operation> {
        self.stop.as_ref().map(|stop| stop.operation)
    }
}

/// Commits read from the repository, with the graph worked out from them as they are read, off
/// the UI thread, so that a frame only draws the rows it shows.
#[derive(Debug, Default)]
pub struct GraphedCommits {
    pub commits: Vec<Commit>,
    pub graph: Graph,
    /// Where the local commits start, below the remote ones, if they are of two branches that
    /// diverged.
    pub local_from: Option<usize>,
}

impl GraphedCommits {
    /// Commits of a filtered log, whose parents mostly aren't among them for a graph to join.
    fn without_graph(commits: Vec<Commit>) -> Self {
        Self {
            commits,
            ..Self::default()
        }
    }

    /// The commits that only the remote side of two branches has, and then those that only the
    /// local side has, each with its own graph.
    pub fn diverged(remote: Self, local: Self) -> Self {
        let Self {
            mut commits,
            mut graph,
            ..
        } = remote;
        let local_from = commits.len();
        commits.extend(local.commits);
        graph.append(local.graph);
        Self {
            commits,
            graph,
            local_from: Some(local_from),
        }
    }
}

impl From<Vec<Commit>> for GraphedCommits {
    fn from(commits: Vec<Commit>) -> Self {
        // Todos get no graph, which they would only tangle, as in lazygit.
        let graph = Graph::new(
            commits[todo_count(&commits)..]
                .iter()
                .map(|commit| (commit.hash.as_str(), commit.parents.as_slice())),
        );
        Self {
            commits,
            graph,
            local_from: None,
        }
    }
}

/// How many rebase todos `commits` starts with.
pub fn todo_count(commits: &[Commit]) -> usize {
    commits
        .iter()
        .position(|commit| !commit.is_todo())
        .unwrap_or(commits.len())
}

fn log_options<'a>(
    git: &config::Git,
    filter: Option<&'a LogFilter>,
    from: Option<&'a str>,
) -> LogOptions<'a> {
    LogOptions {
        order: git.log.order.flag(),
        whole_graph: git.log.show_whole_graph,
        filter,
        from,
    }
}

/// Reads the todos of what is under way, then the first `limit` commits that `filter` leaves, or
/// all of them without one: of the log that `bisect`, if any, looks in, or `HEAD`'s.
fn read_log(
    repo: &Repo,
    refs: &Refs,
    git: &config::Git,
    filter: Option<&LogFilter>,
    bisect: Option<&Bisect>,
    limit: Option<usize>,
) -> Result<Vec<Commit>> {
    let from = bisect.and_then(|bisect| bisect.log_from.as_deref());
    let mut commits = Vec::new();
    // Todos aren't filtered, so as in lazygit, a filter by path leaves them out.
    if !matches!(filter, Some(LogFilter::Path(_))) {
        commits.extend(repo.operation().sequencer_commits()?);
        commits.extend(repo.rebase().commits()?);
    }
    commits.extend(repo.history().log(
        refs,
        log_options(git, filter, from),
        limit.unwrap_or(usize::MAX),
        &git.main_branches,
    )?);
    Ok(commits)
}

/// Reads the first `limit` commits that `filter` leaves of those a refresh shows, or all of them
/// without one.
fn read_filtered_commits(
    repo: &Repo,
    git: &config::Git,
    filter: &LogFilter,
    limit: Option<usize>,
) -> Result<GraphedCommits> {
    let refs = repo.refs()?;
    let bisect = repo.bisect().current(&refs)?;
    let commits = read_log(repo, &refs, git, Some(filter), bisect.as_ref(), limit)?;
    Ok(GraphedCommits::without_graph(commits))
}

/// Whether a refresh may lock the index, to stage resolved conflicts and to save what it learned
/// of the files.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Locks {
    /// For a refresh that may come in the middle of a git command run elsewhere, which would fail
    /// if it found the index locked.
    Avoided,
    Allowed,
}

/// Reads what a refresh shows, the first `commit_limit` commits, or all of them without one. While
/// bisecting, as many more as it takes to have the commit to look at. `reading` stamps its files, as
/// `RepoWorkingTree::stamp_files` has it.
pub fn read_snapshot(
    repo: &Mutex<Repo>,
    git: &config::Git,
    commit_limit: Option<usize>,
    locks: Locks,
    reading: u64,
) -> Result<Snapshot> {
    let mut repo = lock(repo);
    repo.reopen()?;
    let workdir = repo.workdir().to_owned();
    let git_program = repo.git().clone();
    // Status, the slowest read, runs beside the others, on a repository of its own.
    let (snapshot, commits) = std::thread::scope(|scope| -> Result<_> {
        let status = scope.spawn(|| -> Result<Vec<File>> {
            let repo = Repo::open(&workdir, &git_program)?;
            let threshold = git.rename_similarity_threshold;
            let mut files = if locks == Locks::Avoided {
                repo.working_tree().status_without_locks(threshold)?
            } else {
                let files = repo.working_tree().status(threshold)?;
                if git.auto_stage_resolved_conflicts && repo.conflicts().stage_resolved(&files)? {
                    repo.working_tree().status(threshold)?
                } else {
                    files
                }
            };
            repo.working_tree().stamp_files(&mut files, reading)?;
            Ok(files)
        });
        let refs = repo.refs()?;
        let bisect = repo.bisect().current(&refs)?;
        let from = bisect
            .as_ref()
            .and_then(|bisect| bisect.log_from.as_deref());
        let look_at = bisect.as_ref().and_then(Bisect::commit_to_look_at);
        let above = match (from.zip(look_at), commit_limit) {
            (Some((from, commit)), Some(_)) => repo.history().commits_above(&refs, from, commit)?,
            _ => 0,
        };
        let commit_limit = commit_limit.map(|limit| limit + above);
        let commits = read_log(&repo, &refs, git, None, bisect.as_ref(), commit_limit)?;
        let stop = repo.operation().stop();
        let snapshot = Snapshot {
            head: refs.head().clone(),
            files: Vec::new(),
            commits: GraphedCommits::default(),
            commit_limit,
            branches: repo.branches().list(&refs)?,
            remotes: repo.remotes().list(&refs)?,
            pushes_to_current: repo.sync().pushes_to_current(),
            updates_refs: repo.rebase().updates_refs(),
            stash: repo.history().reflog("refs/stash")?,
            reflog: repo.history().reflog("HEAD")?,
            tags: repo.tags().list()?,
            stop,
            rebased_branch: repo.rebase().branch(),
            aborted_merge: repo.rebase().aborted_merge()?,
            bisect,
            worktrees: repo.worktrees().list()?,
            submodules: repo.submodules().list()?,
        };
        let files = status
            .join()
            .map_err(|_| anyhow::anyhow!("reading the status panicked"))??;
        Ok((Snapshot { files, ..snapshot }, commits))
    })?;
    // Working out the graph of a long history takes a while, and needs no repository.
    drop(repo);
    Ok(Snapshot {
        commits: commits.into(),
        ..snapshot
    })
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}
