//! A repository open in a frontend: it takes commands and answers with events.

use std::collections::{BTreeMap, HashMap};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Condvar, Mutex, OnceLock, PoisonError, Weak};
use std::time::Duration;

#[cfg(feature = "agents")]
use poorgit_agents::{Agent, Comment, Delivery};
use poorgit_config as config;
use poorgit_diff::CustomPatch;
use poorgit_git::bstr::{BString, ByteSlice};
use poorgit_git::command_log::Logged;
use poorgit_git::{
    Commands, CommitChanges, Credential, DiscardLoss, Discards, File, GitCommand, Head, LineCounts,
    MergeStrategy, Operation, OperationStep, PatchStep, Repo, Resolution, Stopper, undo,
};
#[cfg(feature = "reviews")]
use poorgit_hosting::HostedRepo;
#[cfg(feature = "reviews")]
use poorgit_hosting::forge::Fetched;
#[cfg(any(feature = "pull-requests", feature = "reviews"))]
use poorgit_hosting::forge::{Forges, HostedRemote};
#[cfg(feature = "pull-requests")]
use poorgit_hosting::pull_request::Cache;
#[cfg(feature = "reviews")]
use poorgit_hosting::pull_request::{MergeOffer, ReviewRequest, Reviewable, Threads, ViewedState};
#[cfg(feature = "consumers")]
use poorgit_renderer::Consumers;
use poorgit_renderer::{Update, Values, file_order, speaks_osc1717};
use serde::de::DeserializeOwned;
use tokio::runtime::Handle;
use tokio::task::JoinHandle;
use tokio::time::{Instant, Interval, MissedTickBehavior};

#[cfg(feature = "agents")]
use crate::agents::{self, Agents, CommentOn};
use crate::branches::{self, BranchComparison, BranchFailure, BranchOp, Checkout, CommitsOf};
use crate::commits::{self, CommitOp};
#[cfg(feature = "pull-requests")]
use crate::pull_requests::{self, PullRequests};
use crate::queue::{Branches, Queue, Running, Unfinished};
use crate::rebase::{self, MergePlan, RebaseFailure, RebaseOp, Runner};
#[cfg(feature = "consumers")]
use crate::render::ConsumersRequest;
use crate::render::{
    self, Changed, CountedDiff, DiffRequest, FileLineCounts, Hidden, Renders, Wanted,
};
#[cfg(feature = "reviews")]
use crate::reviews;
use crate::staging::{self, DiscardOp, EntityStaging, SelectedLines};
use crate::stash::{self, StashOp};
use crate::sync::{self, RemoteOp, SyncFailure, SyncOp, TagOp};
use crate::{COMMIT_LIMIT, DiffRange, GraphedCommits, Snapshot, error_text, lock, read_snapshot};

/// What a frontend asks of its session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Command {
    /// Reads the repository's state again, answered by `Event::Refreshed`.
    Refresh,
    /// As `Refresh`, and fetches the branches' pull requests again, which is otherwise done only
    /// when something may have changed them.
    RefreshAll,
    /// Refreshes, reading every commit from now on rather than the first `COMMIT_LIMIT`.
    LoadAllCommits,
    /// Changes the repository, answered by the event that the `Change` names.
    Change(Change),
    /// Answers the `question` of an `Event::Asked` with the change to make first, or with `None`
    /// to do without it, which cancels those waiting that depend on it. Each is to be answered, as
    /// the changes waiting are held until then.
    Answer {
        question: u64,
        change: Option<Change>,
    },
    /// Cancels the change with this `SentChange::id` and those waiting that depend on it, answered
    /// by `Event::Cancelled`. One that is running is stopped if it `can_be_stopped`, and its own
    /// event says how it went, as it may have been done already.
    Cancel(u64),
    /// Drops the changes that haven't started, as the user leaves the repository. They get no
    /// events.
    DropWaiting,
    /// Reads the commits `of` a branch or tag, the first `limit` of them unless it is `None`,
    /// answered by `Event::BranchCommitsLoaded`, which gives back `reload`: whether the frontend
    /// is reading them again to refresh what it shows.
    LoadBranchCommits {
        of: CommitsOf,
        limit: Option<usize>,
        reload: bool,
    },
    /// Finds the main branch that the local branch named here is based on, answered by
    /// `Event::BaseBranchFound`.
    FindBaseBranch(String),
    /// Finds whether the commit marked as the base of a rebase is still in the checked-out
    /// branch, answered by `Event::MarkedBaseChecked`.
    CheckMarkedBase(String),
    /// Works out how `branch` merges into the checked-out branch, answered by
    /// `Event::MergePlanned`.
    PlanMerge(String),
    /// Finds the base branch of the checked-out one, after checking `branch` exists, answered by
    /// `Event::RebasePlanned`, which gives back `name`.
    PlanRebase { branch: String, name: String },
    /// Finds the files with unstaged changes to stage before continuing this operation, answered
    /// by `Event::UnstagedFound`.
    FindUnstaged(Operation),
    /// Reads the conflicted file at this path relative to the working tree, answered by
    /// `Event::ConflictsLoaded`.
    LoadConflicts(String),
    /// Delivers the answer to the latest `Event::CredentialRequested`.
    AnswerCredential(String),
    /// Lists the open pull requests into the base remote's repository, answered by
    /// `Event::ReviewsLoaded`.
    #[cfg(feature = "reviews")]
    LoadReviews,
    /// Fetches the commits of a pull request to find their merge base, asking for credentials
    /// with `Event::CredentialRequested` if needed, answered by `Event::ReviewCommitsFetched`.
    #[cfg(feature = "reviews")]
    FetchReviewCommits(reviews::Commits),
    /// Reads the threads and remarks on a pull request, answered by `Event::ReviewThreadsLoaded`.
    #[cfg(feature = "reviews")]
    LoadReviewThreads(Box<Reviewable>),
    /// Deletes comment `id` of the pending review of `pull_request`, answered by
    /// `Event::CommentDeleted`.
    #[cfg(feature = "reviews")]
    DeleteComment {
        pull_request: Box<Reviewable>,
        id: String,
    },
    /// Reads what can be done about merging a pull request, answered by `Event::MergesLoaded`.
    #[cfg(feature = "reviews")]
    LoadMerges(Box<Reviewable>),
    /// Sends a comment, reply, review or merge to its forge, answered by `Event::Reviewed`.
    #[cfg(feature = "reviews")]
    Review(Box<ReviewRequest>),
    /// Lists the files that a pull request changes from `merge_base` to its head, once
    /// `FetchReviewCommits` has fetched `commits`, answered by `Event::ReviewFilesLoaded`.
    #[cfg(feature = "reviews")]
    LoadReviewFiles {
        commits: reviews::Commits,
        merge_base: String,
    },
    /// Reads which files of a pull request the user has viewed, answered by
    /// `Event::ViewedFilesLoaded`.
    #[cfg(feature = "reviews")]
    LoadViewedFiles(Box<Reviewable>),
    /// Loads the image at `url` in the text of a pull request into `repo`, answered by
    /// `Event::ImageLoaded`.
    #[cfg(feature = "reviews")]
    LoadImage { repo: HostedRepo, url: String },
    /// Marks files of a pull request as viewed, or as not `viewed`, answered by
    /// `Event::MarkedViewed`.
    #[cfg(feature = "reviews")]
    MarkViewed {
        pull_request: Box<Reviewable>,
        paths: Vec<String>,
        viewed: bool,
    },
    /// Updates the diff context size and whitespace setting used for diffs and patches.
    SetDiffOptions {
        context: u32,
        ignore_whitespace: bool,
    },
    /// Delivers the outcome of the latest `Event::TerminalRequested`.
    TerminalFinished(Result<(), String>),
    /// Reads commit `hash`'s message, answered by `Event::CommitMessageLoaded`.
    LoadCommitMessage {
        /// Comes back in the event, to tell it from the answers to other requests for the same
        /// commit.
        id: u32,
        hash: String,
    },
    /// Asks the first renderer with a `fileOrderCommand` for the order to read the files that
    /// change from commit `from`, or from nothing, to `to` in, answered by `Event::FilesOrdered`.
    OrderFiles { from: Option<String>, to: String },
    /// Asks it for the order to read the uncommitted changes in, answered by
    /// `Event::UncommittedFilesOrdered`.
    OrderUncommittedFiles,
    /// Reads the files commit `hash` changes, answered by `Event::CommitFilesLoaded`.
    LoadCommitFiles {
        /// Comes back in the event, as `LoadCommitMessage`'s does.
        id: u32,
        hash: String,
    },
    /// Counts the lines commit `hash` changes in each of its files, answered by
    /// `Event::CommitLineCountsLoaded`.
    LoadCommitLineCounts(String),
    /// Counts the lines that a diff between commits changes in each of its files, answered by
    /// `Event::LinesCounted`.
    CountLines(CountedDiff),
    /// Compares local branch `name` with the main branch it came from, answered by
    /// `Event::BranchCompared`.
    CompareBranch(String),
    /// Builds the unified patch text of a custom patch, to copy, answered by `Event::PatchBuilt`
    /// after `Event::Started`.
    BuildPatch(CustomPatch),
    /// Starts rendering `request` in `slot`, reading at least `rows_wanted` rows, answered by
    /// `Event::Rendered` updates and `Event::RenderNotice` if a renderer falls back to git's diff.
    /// One that is `in_order` waits a moment for the order, then goes ahead by path, with
    /// `Event::OrderReady` to come. Uncommitted changes are in the order that
    /// `OrderUncommittedFiles` found last.
    Render {
        slot: usize,
        /// Comes back in its `Event::Rendered`, to tell them from those of an earlier render of the
        /// same request that were on their way.
        id: u32,
        request: DiffRequest,
        rows_wanted: usize,
    },
    /// Asks the active render in `slot` to read through `rows`.
    ReadRender { slot: usize, rows: usize },
    /// Stops any active render in `slot`.
    StopRender(usize),
    /// Checks whether the diff renderer at this index speaks OSC 1717, answered by
    /// `Event::RendererProbed`.
    ProbeRenderer(usize),
    /// Finds what depends on an entity via its renderer's `consumersCommand`, answered by
    /// `Event::ConsumersFound`.
    #[cfg(feature = "consumers")]
    FindConsumers(ConsumersRequest),
    /// Builds a comment with the excerpted diff lines it is on, answered by
    /// `Event::CommentWritten`.
    #[cfg(feature = "agents")]
    WriteComment { on: CommentOn, text: String },
    /// Finds the coding agents that could be sent a comment, answered by `Event::AgentsFound`.
    #[cfg(feature = "agents")]
    FindAgents,
    /// Sends `comment` to `agent`, answered by `Event::CommentSent`.
    #[cfg(feature = "agents")]
    SendComment { agent: Agent, comment: Comment },
}

/// A change to the repository. Commands that only read it, or change what a forge has, aren't one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Change {
    /// Stages these lines, or unstages those on the staged side, answered by `Event::Staged`.
    Stage(Vec<SelectedLines>),
    /// Stages `stagings` with the `entityPatchCommand` of the diff renderer at index `renderer`,
    /// answered by `Event::Staged` with the warnings it gave.
    StageEntities {
        renderer: usize,
        stagings: Vec<EntityStaging>,
    },
    /// Stages these files, or unstages them if there is nothing left to stage, answered by
    /// `Event::Started` and then `Event::Staged`.
    ToggleStaged(Vec<File>),
    /// Stages every change, answered by `Event::StagedAll`.
    StageAll,
    /// Does `op` unless it would lose more than is `accepted`, answered by `Event::Discarded`,
    /// after `Event::Started` if it went ahead.
    Discard {
        op: DiscardOp,
        accepted: Vec<DiscardLoss>,
    },
    /// Changes the branches as `op` says, checking out only with nothing to lose, answered by
    /// `Event::BranchDone`.
    Branch(BranchOp),
    /// Checks out as the questions about it were answered, answered by `Event::BranchDone`.
    Checkout(Checkout),
    /// Adds a worktree at `path`, on a new `branch` from `base` or detached at `base`, answered
    /// by `Event::WorktreeAdded`.
    AddWorktree {
        path: String,
        base: String,
        branch: Option<String>,
    },
    /// Rebases, merges, cherry-picks, reverts or applies a custom patch, unless that would lose
    /// more than is `accepted`, answered by `Event::Rebased`, after `Event::Started` if it went
    /// ahead. It fails if `HEAD` has moved from the commit `head`, if any, that it was planned
    /// on, unless it acts on what is under way.
    Rebase {
        op: RebaseOp,
        accepted: Vec<DiscardLoss>,
        head: Option<String>,
    },
    /// Writes `content` to the file at `path` relative to the working tree, answered by
    /// `Event::FileWritten`.
    WriteFile { path: String, content: String },
    /// Resolves the conflicted file at `path` as a whole with `strategy`, and stages it,
    /// answered by `Event::ConflictResolved`.
    MergeFile {
        path: String,
        strategy: MergeStrategy,
    },
    /// Resolves the conflict in the file at `path`, which has no markers, answered by
    /// `Event::ConflictResolved`.
    ResolveConflict {
        path: BString,
        resolution: Resolution,
    },
    /// Fetches, pulls or pushes, asking for credentials with `Event::CredentialRequested` and
    /// reporting `pre-push` hooks with `Event::HookStarted` and `Event::HookFinished`, answered by
    /// `Event::Synced`.
    Sync(SyncOp),
    /// Changes the stash as `op` says unless it would lose more than is `accepted`, answered by
    /// `Event::StashDone`, after `Event::Started` if it went ahead.
    Stash {
        op: StashOp,
        accepted: Vec<DiscardLoss>,
    },
    /// Creates or deletes a tag, answered by `Event::TagDone`.
    Tag(TagOp),
    /// Adds, edits or removes a remote, answered by `Event::RemoteDone`.
    Remote(RemoteOp),
    /// Makes this remote's repository the one pull requests go into, as `gh repo set-default`,
    /// answered by `Event::GithubBaseRemoteSet`.
    #[cfg(any(feature = "pull-requests", feature = "reviews"))]
    SetGithubBaseRemote(String),
    /// Commits, amends `HEAD` or runs `git mergetool`, asking for the terminal
    /// with `Event::TerminalRequested` when needed and reporting `pre-commit` hooks with
    /// `Event::HookStarted` and `Event::HookFinished`, answered by `Event::Committed`.
    Commit(CommitOp),
    /// Takes an undo or redo `step`, answered by `Event::Undone`. It fails if `HEAD` has moved
    /// from the commit `head`, if any, that it was planned on.
    Undo {
        step: undo::Step,
        redo: bool,
        head: Option<String>,
    },
}

impl Change {
    /// What it does, worded as lazygit's `Actions` word it.
    pub fn action(&self) -> &'static str {
        match self {
            // Lines of a diff, staged or unstaged, as lazygit's staging logs them.
            Self::Stage(_) | Self::StageEntities { .. } => "Apply patch",
            Self::ToggleStaged(_) => "Stage or unstage files",
            Self::StageAll => "Stage all files",
            Self::Discard { op, .. } => op.action(),
            Self::Branch(op) | Self::Checkout(Checkout { op, .. }) => match op {
                BranchOp::Checkout(_)
                | BranchOp::CheckoutPrevious
                | BranchOp::CheckoutRemote(_) => "Checkout branch",
                BranchOp::Create { .. } => "Create branch",
                BranchOp::Rename { .. } => "Rename branch",
                BranchOp::SetUpstream { .. } => "Set branch upstream",
                BranchOp::UnsetUpstream(_) => "Unset branch upstream",
                BranchOp::Delete(_) => "Delete local branch",
            },
            Self::AddWorktree { .. } => "Add worktree",
            Self::Rebase { op, .. } => op.action(),
            Self::WriteFile { .. } | Self::MergeFile { .. } => "Resolve merge conflict",
            Self::ResolveConflict { resolution, .. } => match resolution {
                Resolution::Ours | Resolution::Theirs => "Resolve merge conflict",
                Resolution::Keep => "Resolve by keeping file",
                Resolution::Delete => "Resolve by deleting file",
            },
            Self::Sync(op) => match op {
                SyncOp::Fetch | SyncOp::FetchRemote(_) => "Fetch",
                SyncOp::Pull { .. } => "Pull",
                SyncOp::Push { .. } => "Push",
                SyncOp::PushTag { .. } => "Push tag",
                SyncOp::FastForward(_) => "Fast forward branch",
                SyncOp::DeleteRemoteBranches(_) => "Delete remote branch",
                SyncOp::DeleteBranches(_) => "Delete local and remote branch",
            },
            Self::Stash { op, .. } => op.action(),
            Self::Tag(op) => match op {
                TagOp::Create { message, .. } if message.trim().is_empty() => {
                    "Create lightweight tag"
                }
                TagOp::Create { .. } => "Create annotated tag",
                TagOp::Delete(_) => "Delete local tag",
            },
            Self::Remote(op) => match op {
                RemoteOp::Add { .. } => "Add remote",
                RemoteOp::Edit { .. } => "Update remote",
                RemoteOp::Remove(_) => "Remove remote",
            },
            #[cfg(any(feature = "pull-requests", feature = "reviews"))]
            Self::SetGithubBaseRemote(_) => "Select base repository for pull requests",
            Self::Commit(op) => match op {
                CommitOp::Commit { .. } | CommitOp::InEditor => "Commit",
                CommitOp::Amend => "Amend commit",
                CommitOp::MergeTool => "Open merge tool",
            },
            Self::Undo { redo: false, .. } => "Undo",
            Self::Undo { redo: true, .. } => "Redo",
        }
    }

    /// Whether `Command::Cancel` can stop it once it is running.
    pub fn can_be_stopped(&self) -> bool {
        matches!(self, Self::Sync(op) if op.can_be_stopped())
    }

    /// Whether `Event::Started` says at once that it is being made.
    fn starts_at_once(&self) -> bool {
        !matches!(
            self,
            // These say so themselves once they go ahead, as they may not.
            Self::ToggleStaged(_) | Self::Discard { .. } | Self::Rebase { .. } | Self::Stash { .. }
        )
    }
}

/// Changes that will not be made, as one before them failed, was declined or was cancelled.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cancelled {
    /// The one that failed, by `Change::name`, or that the user cancelled.
    pub after: String,
    /// Whether the user cancelled it, which makes it the first of `changes`.
    pub by_user: bool,
    pub changes: Vec<Change>,
}

impl Cancelled {
    /// What to tell the user, unless they know, having cancelled only the one.
    pub fn message(&self) -> Option<String> {
        let others = self.changes.get(usize::from(self.by_user)..)?;
        if others.is_empty() {
            return None;
        }
        let (what, too) = if self.by_user {
            ("was cancelled", " too")
        } else {
            ("didn't succeed", "")
        };
        let mut message = format!(
            "'{}' {what}. What was queued after it and depends on it was cancelled{too}:\n",
            self.after
        );
        for change in others {
            message.push_str("\n- ");
            message.push_str(&change.name());
        }
        Some(message)
    }
}

/// What a session tells its frontend.
#[derive(Debug)]
pub enum Event {
    /// The repository's state, or why it couldn't be read.
    Refreshed(Result<Box<Snapshot>, String>),
    /// Every conflict that `operation` stopped for at the frontend's asking is resolved, which a
    /// refresh says after `Refreshed`, for the frontend to offer to continue it, as lazygit does.
    /// A squash merge left uncommitted isn't offered: the user asked for its changes alone.
    ConflictsResolved(Operation),
    /// Which changes are running, or wait for those before them, is different. Told while the queue
    /// is locked, so that the latest comes last: a listener that sends a `Change` before it returns
    /// would wait forever.
    QueueChanged(Unfinished),
    /// `event` says that a change stopped to ask the user something, and those waiting are held
    /// until `Command::Answer` answers `question`. With none waiting, `event` comes on its own, and
    /// is answered with a new change, if at all.
    Asked { question: u64, event: Box<Event> },
    /// Changes that waited will not be made, nor answered by their own events. Follows the event
    /// of the change that failed, the answer that declined it, or `Command::Cancel`.
    Cancelled(Cancelled),
    /// A change is being made, by `Change::action`, or a patch copied, before the git commands
    /// that do so. One that would lose something says so only once it goes ahead.
    Started(&'static str),
    /// Staging finished with the warnings it gave, or why it failed.
    Staged(Result<Vec<String>, String>),
    /// Everything was staged, or why it couldn't be.
    StagedAll(Result<(), String>),
    /// `op` was done, or it wasn't because it would lose what it gives, which the frontend may
    /// send again as accepted; or why it failed.
    Discarded {
        op: DiscardOp,
        result: Result<Vec<DiscardLoss>, String>,
    },
    /// The branches were changed as `op` says, or why they weren't.
    BranchDone {
        op: BranchOp,
        result: Result<(), BranchFailure>,
    },
    /// The worktree at `path` was added, or why it couldn't be.
    WorktreeAdded {
        path: String,
        result: Result<(), String>,
    },
    /// The commits a `Command::LoadBranchCommits` asked for, or why they couldn't be read.
    BranchCommitsLoaded {
        of: CommitsOf,
        limit: Option<usize>,
        reload: bool,
        result: Result<GraphedCommits, String>,
    },
    /// The main branch that `branch` is based on, by its full ref name, if any, or why it
    /// couldn't be found.
    BaseBranchFound {
        branch: String,
        result: Result<Option<String>, String>,
    },
    /// A `Change::Rebase` finished, stopped for conflicts or what it would lose, or failed.
    Rebased {
        op: RebaseOp,
        result: Result<(), RebaseFailure>,
    },
    /// Whether commit `hash` is still in the checked-out branch, or why it couldn't be checked.
    MarkedBaseChecked {
        hash: String,
        in_branch: Result<bool, String>,
    },
    /// How `branch` would merge into the checked-out branch, or why it couldn't be planned.
    MergePlanned {
        branch: String,
        plan: Result<MergePlan, String>,
    },
    /// The base branch of the checked-out one, by its full ref name, if any, for a rebase onto
    /// `branch`, named `name`.
    RebasePlanned {
        branch: String,
        name: String,
        base_branch: Result<Option<String>, String>,
    },
    /// The files with unstaged changes to stage before continuing `operation`, or why they
    /// couldn't be found.
    UnstagedFound {
        operation: Operation,
        result: Result<Vec<BString>, String>,
    },
    /// The content of the conflicted file at `path`, or why it couldn't be read.
    ConflictsLoaded {
        path: String,
        result: Result<String, String>,
    },
    /// A `Change::WriteFile` finished, or why it couldn't be written.
    FileWritten(Result<(), String>),
    /// A `Change::MergeFile` or `Change::ResolveConflict` finished, or why it failed.
    ConflictResolved(Result<(), String>),
    /// A git hook started running for a command.
    HookStarted,
    /// A git hook finished running, saying whether the command failed.
    HookFinished { failed: bool },
    /// A sync needs this credential from the user, answered by `Command::AnswerCredential`.
    CredentialRequested(Credential),
    /// A `Change::Sync` finished, or why it failed.
    Synced {
        op: SyncOp,
        result: Result<(), SyncFailure>,
    },
    /// A `Change::Stash` finished, or it wasn't done because it would lose what it gives, which
    /// the frontend may send again as accepted; or why it failed.
    StashDone {
        op: StashOp,
        result: Result<Vec<DiscardLoss>, String>,
    },
    /// A `Change::Tag` finished, or why it failed.
    TagDone {
        op: TagOp,
        result: Result<(), String>,
    },
    /// A `Change::Remote` finished, or why it failed.
    RemoteDone {
        op: RemoteOp,
        result: Result<(), String>,
    },
    /// The local branches' pull requests are now these, or why finding them failed, after which
    /// they are as they were.
    #[cfg(feature = "pull-requests")]
    PullRequestsFound(Result<PullRequests, String>),
    /// The branches' pull requests can't be found until `Change::SetGithubBaseRemote` says which of
    /// these remotes they go into. Told once a session.
    #[cfg(feature = "pull-requests")]
    BaseRemoteNeeded(Vec<HostedRemote>),
    /// The open pull requests to review, or why they couldn't be loaded.
    #[cfg(feature = "reviews")]
    ReviewsLoaded(Result<Fetched<reviews::Loaded>, String>),
    /// Where the diff between a pull request's commits starts, or why that couldn't be found.
    #[cfg(feature = "reviews")]
    ReviewCommitsFetched {
        commits: reviews::Commits,
        merge_base: Result<String, String>,
    },
    /// The threads and remarks on pull request `id`, or why they couldn't be loaded.
    #[cfg(feature = "reviews")]
    ReviewThreadsLoaded {
        id: String,
        threads: Result<Threads, String>,
    },
    /// The files that the pull request between `commits` changes, or why they couldn't be listed.
    #[cfg(feature = "reviews")]
    ReviewFilesLoaded {
        commits: reviews::Commits,
        files: Result<Vec<File>, String>,
    },
    /// Which files of pull request `id` the user has viewed, by path, or why that couldn't be
    /// read.
    #[cfg(feature = "reviews")]
    ViewedFilesLoaded {
        id: String,
        viewed: Result<BTreeMap<String, ViewedState>, String>,
    },
    /// The file of the image at `url`, or why it couldn't be loaded.
    #[cfg(feature = "reviews")]
    ImageLoaded {
        url: String,
        image: Result<Vec<u8>, String>,
    },
    /// Files of pull request `id` were marked, or why they couldn't be.
    #[cfg(feature = "reviews")]
    MarkedViewed {
        id: String,
        result: Result<(), String>,
    },
    /// A comment of the pending review was deleted, or why it couldn't be.
    #[cfg(feature = "reviews")]
    CommentDeleted(Result<(), String>),
    /// What can be done about merging `pull_request`, or why it can't be merged as it is.
    #[cfg(feature = "reviews")]
    MergesLoaded {
        pull_request: Box<Reviewable>,
        merges: Result<MergeOffer, String>,
    },
    /// `request` was sent to its forge, or why it couldn't be.
    #[cfg(feature = "reviews")]
    Reviewed {
        request: Box<ReviewRequest>,
        result: Result<(), String>,
    },
    /// The remote pull requests go into was chosen, or why it couldn't be.
    #[cfg(any(feature = "pull-requests", feature = "reviews"))]
    GithubBaseRemoteSet(Result<(), String>),
    /// A command needs the frontend's terminal to run `GitCommand`, answered by
    /// `Command::TerminalFinished`.
    TerminalRequested(GitCommand),
    /// A `Change::Commit` finished, or why it failed.
    Committed {
        op: CommitOp,
        result: Result<(), String>,
    },
    /// A `Change::Undo` finished, or why it failed.
    Undone {
        redo: bool,
        result: Result<(), String>,
    },
    /// The message of commit `hash`, or why it couldn't be read.
    CommitMessageLoaded {
        id: u32,
        hash: String,
        result: Result<String, String>,
    },
    /// The order to read the files that change from commit `from`, or from nothing, to `to` in, by
    /// path, or why there is none.
    FilesOrdered {
        from: Option<String>,
        to: String,
        paths: Result<Vec<String>, String>,
    },
    /// The order to read the uncommitted changes in, by path, or why there is none.
    UncommittedFilesOrdered(Result<Vec<String>, String>),
    /// The files changed by commit `hash`, or why they couldn't be read.
    CommitFilesLoaded {
        id: u32,
        hash: String,
        result: Result<CommitChanges, String>,
    },
    /// How many lines commit `hash` changes in each of its files, by path, `None` for a binary
    /// one, or why they couldn't be counted.
    CommitLineCountsLoaded {
        hash: String,
        result: Result<BTreeMap<BString, Option<LineCounts>>, String>,
    },
    /// How many lines `diff` changes in each of its files, by path, `None` for a binary one, or
    /// why they couldn't be counted.
    LinesCounted {
        diff: CountedDiff,
        result: Result<FileLineCounts, String>,
    },
    /// How local branch `branch` compares with the main branch it came from, `None` without
    /// one, or why it couldn't be compared.
    BranchCompared {
        branch: String,
        result: Result<Option<BranchComparison>, String>,
    },
    /// The unified patch text of a custom patch, or why it couldn't be built.
    PatchBuilt(Result<String, String>),
    /// Rendered rows for `slot` and `request`, or why rendering failed.
    Rendered {
        slot: usize,
        id: u32,
        request: DiffRequest,
        update: Result<Update, String>,
    },
    /// A configured diff renderer couldn't be used and fell back to git's own diff, or couldn't give
    /// the order of its files.
    RenderNotice(String),
    /// The order that render `id` in `slot` went ahead without is known, for the same request to be
    /// in it.
    OrderReady { slot: usize, id: u32 },
    /// Whether diff renderer `renderer` speaks OSC 1717.
    RendererProbed { renderer: usize, speaks: bool },
    /// What depends on the entity `request` named, or why it couldn't be found.
    #[cfg(feature = "consumers")]
    ConsumersFound {
        request: ConsumersRequest,
        report: Result<Consumers, String>,
    },
    /// A diff comment was built, or why it couldn't be.
    #[cfg(feature = "agents")]
    CommentWritten(Result<Comment, String>),
    #[cfg(feature = "agents")]
    AgentsFound(Agents),
    /// `comment` was sent to agent `to`, or why it couldn't be.
    #[cfg(feature = "agents")]
    CommentSent {
        comment: Comment,
        to: String,
        result: Result<Delivery, String>,
    },
}

impl Event {
    /// Whether the command it answers may have changed the repository, which the session then
    /// reads again: even a failure may have done part of its work. One held back for what it would
    /// lose changed nothing.
    fn changed_repository(&self) -> bool {
        match self {
            Self::Staged(_)
            | Self::StagedAll(_)
            | Self::BranchDone { .. }
            | Self::WorktreeAdded { .. }
            | Self::FileWritten(_)
            | Self::ConflictResolved(_)
            | Self::Synced { .. }
            | Self::TagDone { .. }
            | Self::RemoteDone { .. }
            | Self::Committed { .. }
            | Self::Undone { .. } => true,
            #[cfg(any(feature = "pull-requests", feature = "reviews"))]
            Self::GithubBaseRemoteSet(_) => true,
            Self::Discarded { .. } | Self::StashDone { .. } | Self::Rebased { .. } => {
                !self.is_question()
            }
            _ => false,
        }
    }

    /// Whether it says that a change stopped for the user to say how to go ahead, if at all.
    fn is_question(&self) -> bool {
        match self {
            Self::Discarded { result, .. } | Self::StashDone { result, .. } => {
                matches!(result, Ok(losses) if !losses.is_empty())
            }
            Self::BranchDone { result, .. } => {
                matches!(result, Err(failure) if failure.is_question())
            }
            Self::Synced { result, .. } => match result {
                Err(SyncFailure::Rejected(_) | SyncFailure::Diverged) => true,
                Err(SyncFailure::Deleting(failure)) => failure.is_question(),
                Ok(()) | Err(SyncFailure::Failed(_) | SyncFailure::Stopped) => false,
            },
            Self::Rebased { result, .. } => matches!(result, Err(RebaseFailure::WouldLose(_))),
            _ => false,
        }
    }

    /// Whether it says that a change wasn't made as asked, be it to ask the user something first.
    fn is_failure(&self) -> bool {
        match self {
            Self::Staged(result) => result.is_err(),
            Self::StagedAll(result)
            | Self::FileWritten(result)
            | Self::ConflictResolved(result)
            | Self::WorktreeAdded { result, .. }
            | Self::TagDone { result, .. }
            | Self::RemoteDone { result, .. }
            | Self::Committed { result, .. }
            | Self::Undone { result, .. } => result.is_err(),
            Self::BranchDone { result, .. } => result.is_err(),
            Self::Synced { result, .. } => result.is_err(),
            Self::Rebased { result, .. } => result.is_err(),
            Self::Discarded { result, .. } | Self::StashDone { result, .. } => {
                !matches!(result, Ok(losses) if losses.is_empty())
            }
            #[cfg(any(feature = "pull-requests", feature = "reviews"))]
            Self::GithubBaseRemoteSet(result) => result.is_err(),
            _ => false,
        }
    }
}

/// What the operation under way has left the session to do, as refreshes see it through.
#[derive(Debug, Default)]
struct Workflow {
    /// Whether the operation under way stopped for conflicts at the frontend's asking, so that
    /// `Event::ConflictsResolved` says when they are resolved.
    stopped_here: bool,
    /// Whether the last refresh found conflicted files.
    had_conflicts: bool,
    /// What a custom patch's move has left to do once the conflicts it stopped for are resolved,
    /// in place of continuing the rebase.
    steps_left: Vec<PatchStep>,
    /// Whether every change of something was just discarded, for the refresh after to end a
    /// squash merge left with none.
    discarded_all: bool,
}

/// What a refresh leaves the session to do.
#[derive(Debug, Default, PartialEq, Eq)]
struct AfterRefresh {
    /// The operation whose conflicts are all resolved, to offer to continue.
    resolved: Option<Operation>,
    /// Whether to abort the squash merge under way, as lazygit's
    /// `AbortSquashMergeIfNoChangesAreLeft`.
    aborts_squash_merge: bool,
}

impl Workflow {
    /// What to run in place of `op`, if anything: continuing or skipping a rebase that a custom
    /// patch's move stopped takes the steps it has left, as lazygit's `onSuccessfulContinue`.
    fn resume(&mut self, op: &RebaseOp) -> Result<Option<RebaseOp>, RebaseFailure> {
        if self.steps_left.is_empty() {
            return Ok(None);
        }
        let (stage, skip) = match op {
            RebaseOp::Step(Operation::Rebase, OperationStep::Continue) => (Vec::new(), false),
            RebaseOp::StageAndContinue {
                operation: Operation::Rebase,
                stage,
            } => (stage.clone(), false),
            RebaseOp::Step(Operation::Rebase, OperationStep::Skip) => (Vec::new(), true),
            _ => return Ok(None),
        };
        if skip {
            match self.steps_left.first_mut() {
                Some(step) if *step == PatchStep::Continue => *step = PatchStep::Skip,
                _ => {
                    return Err(RebaseFailure::Failed(
                        "Can't skip: the patch being moved would be lost".into(),
                    ));
                }
            }
        }
        let steps = std::mem::take(&mut self.steps_left);
        Ok(Some(RebaseOp::Resume { stage, steps }))
    }

    /// Takes in what `event` says the operation under way has become.
    fn saw(&mut self, event: &Event) {
        match event {
            Event::Rebased {
                op,
                result: Err(RebaseFailure::Conflicts { left, .. }),
            } => {
                self.stopped_here = !matches!(op, RebaseOp::SquashMerge { commit: false, .. });
                // Others can stop for conflicts in a rebase that a patch's move has stopped.
                if !left.is_empty() {
                    self.steps_left.clone_from(left);
                }
            }
            Event::Rebased {
                result: Err(RebaseFailure::StepFailed { left, .. }),
                ..
            } => self.steps_left.clone_from(left),
            Event::Discarded {
                op: DiscardOp::Files { discards, .. },
                result: Ok(losses),
            } if losses.is_empty() => self.discarded_all = *discards == Discards::All,
            _ => {}
        }
    }

    /// Takes in a refresh finding `files` while `operation` is under way.
    fn refreshed(&mut self, files: &[File], operation: Option<Operation>) -> AfterRefresh {
        if operation.is_none() {
            self.stopped_here = false;
            self.steps_left.clear();
        }
        let conflicted = files.iter().any(File::has_merge_conflicts);
        let resolved = self.had_conflicts && !conflicted && self.stopped_here;
        self.had_conflicts = conflicted;
        // A squash merge whose changes are all discarded is kept under way by its `SQUASH_MSG`,
        // and would give the next commit its message. Untracked files don't count, as it stages
        // those it adds.
        let aborts_squash_merge = std::mem::take(&mut self.discarded_all)
            && operation == Some(Operation::SquashMerge)
            && !files
                .iter()
                .any(|file| file.is_tracked() || file.has_staged_changes());
        AfterRefresh {
            resolved: operation.filter(|_| resolved),
            aborts_squash_merge,
        }
    }
}

/// Which optional subsystems a session has enabled: both compiled in and turned on in settings.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Capabilities {
    pub pull_requests: bool,
    pub reviews: bool,
    pub agents: bool,
    pub consumers: bool,
}

impl Capabilities {
    /// Combines compile-time cargo features, runtime switches and whether any forge is registered.
    pub fn resolve(features: config::Features, has_forges: bool) -> Self {
        Self {
            pull_requests: cfg!(feature = "pull-requests") && features.pull_requests && has_forges,
            reviews: cfg!(feature = "reviews") && features.reviews && has_forges,
            agents: cfg!(feature = "agents") && features.agents,
            consumers: cfg!(feature = "consumers") && features.consumers,
        }
    }
}

/// The settings a session works by.
#[derive(Debug, Clone)]
pub struct Settings {
    pub git: config::Git,
    pub refresher: config::Refresher,
    pub features: config::Features,
    #[cfg(any(feature = "pull-requests", feature = "reviews"))]
    pub forges: Forges,
    /// The hosting service of each domain that its name doesn't tell, as lazygit's `services`.
    #[cfg(any(feature = "pull-requests", feature = "reviews"))]
    pub services: BTreeMap<String, String>,
    /// Where pull requests are cached between runs, or `None` to cache nothing.
    #[cfg(feature = "pull-requests")]
    pub pull_request_cache: Option<Cache>,
    #[cfg(feature = "agents")]
    pub agents: Vec<config::AgentCommand>,
    pub background: config::Background,
    pub tab_width: u16,
    pub wrap_diffs: bool,
    /// The program git runs as the sequence editor of a rebase: one that hands what follows
    /// `poorgit_git::EDIT_TODO_ARG` to `poorgit_git::edit_todo_file`. Without it, what needs a
    /// rebase fails.
    pub sequence_editor: Option<PathBuf>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            git: config::Git::default(),
            refresher: config::Refresher::default(),
            features: config::Features::default(),
            #[cfg(any(feature = "pull-requests", feature = "reviews"))]
            forges: Forges::default(),
            #[cfg(any(feature = "pull-requests", feature = "reviews"))]
            services: BTreeMap::new(),
            #[cfg(feature = "pull-requests")]
            pull_request_cache: None,
            #[cfg(feature = "agents")]
            agents: Vec::new(),
            background: config::Background::Dark,
            tab_width: 4,
            wrap_diffs: true,
            sequence_editor: None,
        }
    }
}

impl Settings {
    /// The settings that `config` has, and the defaults of what it doesn't say.
    pub fn from_config<K>(config: &config::Config<K>) -> Self {
        Self {
            git: config.git.clone(),
            refresher: config.refresher.clone(),
            features: config.features,
            #[cfg(any(feature = "pull-requests", feature = "reviews"))]
            services: config.services.clone(),
            #[cfg(feature = "agents")]
            agents: config.agents.clone(),
            tab_width: config.gui.tab_width,
            wrap_diffs: config.gui.wrap_lines_in_diff_view,
            ..Self::default()
        }
    }
}

/// Loads `config.yml` from `config_dir`, or without one from where `config::config_path` finds it,
/// and has its `git.path` be the git that is run, so before anything runs git.
pub fn load_config<K: DeserializeOwned + Default>(
    config_dir: Option<&Path>,
) -> anyhow::Result<config::Loaded<K>> {
    let loaded = match config::config_path(config_dir) {
        Some(path) => config::load(&path)?,
        None => config::Loaded::default(),
    };
    let git = &loaded.config.git.path;
    if !git.is_empty() {
        poorgit_git::use_git(git)?;
    }
    Ok(loaded)
}

/// When each working tree was last fetched in the background, shared by the sessions of one
/// process so that a repository opened again isn't fetched again within the interval.
#[derive(Debug, Clone, Default)]
pub struct FetchTimes(Arc<Mutex<HashMap<PathBuf, Instant>>>);

impl FetchTimes {
    /// When the working tree at `workdir` is next fetched: at once, unless it was within
    /// `period`, as lazygit's `onSwitchToNewRepo` has it.
    fn next(&self, workdir: &Path, period: Duration) -> Instant {
        let now = Instant::now();
        lock(&self.0)
            .get(workdir)
            .map_or(now, |fetched| (*fetched + period).max(now))
    }

    fn fetching(&self, workdir: &Path) {
        lock(&self.0).insert(workdir.to_owned(), Instant::now());
    }
}

type Answer<T> = Mutex<Option<Sender<T>>>;

/// One repository open in a frontend. It refreshes and fetches in the background as its
/// settings say, on the tokio runtime it was opened on, until it is dropped.
pub struct Session {
    shared: Arc<Shared>,
    timers: Vec<JoinHandle<()>>,
    /// Where the answer to what a fetch, pull or push asked for goes.
    credential_answer: Arc<Answer<String>>,
    /// Where the outcome of a command run in the frontend's terminal goes.
    terminal_answer: Arc<Answer<Result<(), String>>>,
}

/// The order to read files in, or why there is none, once whoever asked for it first has found it.
type Order = Arc<OnceLock<Result<Vec<String>, String>>>;

/// How long a diff waits for the order of its files, so that most show in it from the start.
const ORDER_WAIT: Duration = Duration::from_millis(300);

/// A `Command::Render`, and which of its slot's it is.
struct RenderJob {
    slot: usize,
    generation: u64,
    id: u32,
    request: DiffRequest,
    rows_wanted: usize,
}

struct Shared {
    repo: Mutex<Repo>,
    commands: Commands,
    /// Behind an `Arc` for the many reads, which `SetDiffOptions`'s rare writes copy on.
    git: Mutex<Arc<config::Git>>,
    capabilities: Capabilities,
    #[cfg(any(feature = "pull-requests", feature = "reviews"))]
    forges: Forges,
    #[cfg(any(feature = "pull-requests", feature = "reviews"))]
    services: BTreeMap<String, String>,
    #[cfg(feature = "pull-requests")]
    pull_request_cache: Option<Cache>,
    /// Locked while the frontend is told of them, for it to learn of the latest last.
    #[cfg(feature = "pull-requests")]
    pull_requests: Mutex<pull_requests::Tracker>,
    /// Whether to fetch them after the next refresh, whatever it reads. Apart from
    /// `pull_requests`, as a frontend may send a command while it is told something.
    #[cfg(feature = "pull-requests")]
    pull_requests_wanted: AtomicBool,
    #[cfg(feature = "agents")]
    agents: Vec<config::AgentCommand>,
    background: config::Background,
    tab_width: u16,
    wrap_diffs: bool,
    sequence_editor: Option<PathBuf>,
    changes: Mutex<Queue>,
    /// What stops the background fetch under way, if any.
    fetching: Mutex<Option<Arc<Stopper>>>,
    /// Told once `fetching` is none.
    fetch_ended: Condvar,
    /// To read what is checked out as a change starts, and what else can't wait for a command to
    /// end, since `repo` is held across them.
    head_repo: Mutex<Repo>,
    renders: Mutex<Renders>,
    orders: Mutex<HashMap<DiffRange, Order>>,
    /// The files of the range rendered last, for the renders of each that follow.
    changed: Mutex<Option<(DiffRange, Arc<Changed>)>>,
    /// The latest order of the uncommitted changes.
    uncommitted_order: Mutex<Option<Vec<String>>>,
    /// Held while a comment or review is sent: GitHub allows one pending review, which two
    /// comments sent at once would both try to start.
    #[cfg(feature = "reviews")]
    reviewing: Mutex<()>,
    on_event: Box<dyn Fn(Event) + Send + Sync>,
    runtime: Handle,
    /// Whether a refresh reads only the first commits.
    limit_commits: AtomicBool,
    /// Whether a refresh is waiting to start, which any refresh asked for meanwhile can join:
    /// timer ticks pile up while a command in the terminal holds the repository.
    refresh_queued: AtomicBool,
    /// Never locked while waiting for `repo`, which is held across commands.
    workflow: Mutex<Workflow>,
    /// The session's, weak for dropping it to drop the senders of answers that will never come.
    credential_answer: Weak<Answer<String>>,
    terminal_answer: Weak<Answer<Result<(), String>>>,
}

impl Session {
    /// Opens `repo`, telling `on_event` what happens, from whichever thread it happens on.
    pub fn open(
        repo: Repo,
        settings: Settings,
        fetched: FetchTimes,
        on_event: impl Fn(Event) + Send + Sync + 'static,
    ) -> Self {
        let Settings {
            git,
            refresher,
            features,
            #[cfg(any(feature = "pull-requests", feature = "reviews"))]
            forges,
            #[cfg(any(feature = "pull-requests", feature = "reviews"))]
            services,
            #[cfg(feature = "pull-requests")]
            pull_request_cache,
            #[cfg(feature = "agents")]
            agents,
            background,
            tab_width,
            wrap_diffs,
            sequence_editor,
        } = settings;
        #[cfg(any(feature = "pull-requests", feature = "reviews"))]
        let has_forges = !forges.is_empty();
        #[cfg(not(any(feature = "pull-requests", feature = "reviews")))]
        let has_forges = false;
        let capabilities = Capabilities::resolve(features, has_forges);
        let refresh_every = (git.auto_refresh && refresher.refresh_interval > 0)
            .then(|| Duration::from_secs(refresher.refresh_interval));
        let fetch_every = (git.auto_fetch && refresher.fetch_interval > 0)
            .then(|| Duration::from_secs(refresher.fetch_interval));
        let commands = repo.commands();
        let workdir = repo.workdir().to_owned();
        let credential_answer = Arc::default();
        let terminal_answer = Arc::default();
        let shared = Arc::new(Shared {
            head_repo: Mutex::new(repo.clone()),
            repo: Mutex::new(repo),
            commands,
            git: Mutex::new(Arc::new(git)),
            capabilities,
            #[cfg(any(feature = "pull-requests", feature = "reviews"))]
            forges,
            #[cfg(any(feature = "pull-requests", feature = "reviews"))]
            services,
            #[cfg(feature = "pull-requests")]
            pull_request_cache,
            #[cfg(feature = "pull-requests")]
            pull_requests: Mutex::default(),
            #[cfg(feature = "pull-requests")]
            pull_requests_wanted: AtomicBool::new(false),
            #[cfg(feature = "agents")]
            agents,
            background,
            tab_width,
            wrap_diffs,
            sequence_editor,
            changes: Mutex::default(),
            fetching: Mutex::default(),
            fetch_ended: Condvar::new(),
            renders: Mutex::default(),
            orders: Mutex::default(),
            changed: Mutex::default(),
            uncommitted_order: Mutex::default(),
            #[cfg(feature = "reviews")]
            reviewing: Mutex::new(()),
            on_event: Box::new(on_event),
            runtime: Handle::current(),
            limit_commits: AtomicBool::new(true),
            refresh_queued: AtomicBool::new(false),
            workflow: Mutex::default(),
            credential_answer: Arc::downgrade(&credential_answer),
            terminal_answer: Arc::downgrade(&terminal_answer),
        });
        let mut timers = Vec::new();
        if let Some(period) = refresh_every {
            let shared = shared.clone();
            timers.push(tokio::spawn(async move {
                let mut ticks = every(Instant::now() + period, period);
                loop {
                    ticks.tick().await;
                    shared.refresh();
                }
            }));
        }
        // As lazygit's `startBackgroundFetch`.
        if let Some(period) = fetch_every {
            let shared = shared.clone();
            timers.push(tokio::spawn(async move {
                let mut ticks = every(fetched.next(&workdir, period), period);
                loop {
                    ticks.tick().await;
                    fetched.fetching(&workdir);
                    shared.fetch_in_background();
                }
            }));
        }
        Self {
            shared,
            timers,
            credential_answer,
            terminal_answer,
        }
    }

    /// Which optional subsystems this session has enabled.
    pub fn capabilities(&self) -> Capabilities {
        self.shared.capabilities
    }

    pub fn send(&self, command: Command) {
        let Some(command) = self.unless_disabled(command) else {
            return;
        };
        match command {
            Command::Refresh => self.shared.refresh(),
            Command::RefreshAll => {
                #[cfg(feature = "pull-requests")]
                self.shared.wants_pull_requests();
                self.shared.refresh();
            }
            Command::LoadAllCommits => {
                self.shared.limit_commits.store(false, Ordering::Relaxed);
                self.shared.refresh();
            }
            Command::Change(change) => self.shared.enqueue(change),
            Command::Answer { question, change } => self.shared.answer(question, change),
            Command::Cancel(id) => self.shared.cancel(id),
            Command::DropWaiting => self.shared.update_queue(Queue::drop_waiting),
            Command::LoadBranchCommits { of, limit, reload } => {
                self.shared.run(move |shared, repo| {
                    let result = branches::read_commits(repo, &shared.git(), &of, limit);
                    Event::BranchCommitsLoaded {
                        result: result.map_err(error_text),
                        of,
                        limit,
                        reload,
                    }
                });
            }
            Command::FindBaseBranch(branch) => self.shared.run(move |shared, repo| {
                let reference = format!("refs/heads/{branch}");
                let result = repo.base_branch(&reference, &shared.git().main_branches);
                Event::BaseBranchFound {
                    result: result.map_err(error_text),
                    branch,
                }
            }),
            Command::CheckMarkedBase(hash) => self.shared.run(move |_, repo| {
                let in_branch = repo.is_in_head(&hash).map_err(error_text);
                Event::MarkedBaseChecked {
                    in_branch: in_branch.map(|in_branch| in_branch == Some(true)),
                    hash,
                }
            }),
            Command::PlanMerge(branch) => self.shared.run(move |shared, repo| {
                let plan = rebase::plan_merge(repo, &shared.git(), &branch).map_err(error_text);
                Event::MergePlanned { branch, plan }
            }),
            Command::PlanRebase { branch, name } => self.shared.run(move |shared, repo| {
                let base_branch =
                    rebase::plan_rebase(repo, &shared.git(), &branch).map_err(error_text);
                Event::RebasePlanned {
                    branch,
                    name,
                    base_branch,
                }
            }),
            Command::FindUnstaged(operation) => self.shared.run(move |_, repo| {
                let result = repo.unstaged_files().map_err(error_text);
                Event::UnstagedFound { operation, result }
            }),
            Command::LoadConflicts(path) => self.shared.spawn(move |shared| {
                let result = std::fs::read(shared.workdir().join(&path))
                    .map(|content| String::from_utf8_lossy(&content).into_owned())
                    .map_err(|error| format!("couldn't read {path}: {error}"));
                Event::ConflictsLoaded { path, result }
            }),
            Command::AnswerCredential(credential) => answer(&self.credential_answer, credential),
            #[cfg(feature = "reviews")]
            Command::LoadReviews => self.shared.spawn_detached(|shared| {
                let loaded = shared
                    .hosted_remotes()
                    .and_then(|remotes| reviews::load(&shared.repo, &shared.forges, remotes));
                Event::ReviewsLoaded(loaded.map_err(error_text))
            }),
            #[cfg(feature = "reviews")]
            Command::FetchReviewCommits(commits) => {
                self.shared.spawn_detached(move |shared| {
                    let reviews::Commits { remote, base, head } = &commits;
                    let merge_base = shared
                        .commands
                        .fetch_merge_base(remote, base, head, |credential| {
                            shared.ask_for_credential(credential)
                        })
                        .map_err(error_text);
                    Event::ReviewCommitsFetched {
                        commits,
                        merge_base,
                    }
                });
            }
            #[cfg(feature = "reviews")]
            Command::LoadReviewThreads(pull_request) => {
                self.shared.spawn_detached(move |shared| {
                    let threads =
                        reviews::threads(&shared.forges, &pull_request).map_err(error_text);
                    let id = pull_request.id;
                    Event::ReviewThreadsLoaded { id, threads }
                });
            }
            #[cfg(feature = "reviews")]
            Command::DeleteComment { pull_request, id } => self.shared.spawn(move |shared| {
                let result =
                    reviews::delete_comment(&shared.reviewing, &shared.forges, &pull_request, &id)
                        .map_err(error_text);
                Event::CommentDeleted(result)
            }),
            #[cfg(feature = "reviews")]
            Command::LoadMerges(pull_request) => self.shared.spawn_detached(move |shared| {
                let merges = reviews::merges(&shared.forges, &pull_request).map_err(error_text);
                Event::MergesLoaded {
                    pull_request,
                    merges,
                }
            }),
            #[cfg(feature = "reviews")]
            Command::Review(request) => self.shared.spawn(move |shared| {
                let result = reviews::review(&shared.reviewing, &shared.forges, &request)
                    .map_err(error_text);
                Event::Reviewed { request, result }
            }),
            #[cfg(feature = "reviews")]
            Command::LoadReviewFiles {
                commits,
                merge_base,
            } => self.shared.run(move |shared, repo| {
                let threshold = shared.git().rename_similarity_threshold;
                let files = repo
                    .changes_between(Some(&merge_base), &commits.head, threshold)
                    .and_then(|mut changes| {
                        repo.mark_generated(&commits.head, &mut changes.files)?;
                        Ok(changes.files)
                    })
                    .map_err(error_text);
                Event::ReviewFilesLoaded { commits, files }
            }),
            #[cfg(feature = "reviews")]
            Command::LoadViewedFiles(pull_request) => {
                self.shared.spawn_detached(move |shared| {
                    let viewed =
                        reviews::viewed_files(&shared.forges, &pull_request).map_err(error_text);
                    let id = pull_request.id;
                    Event::ViewedFilesLoaded { id, viewed }
                });
            }
            #[cfg(feature = "reviews")]
            Command::LoadImage { repo, url } => {
                self.shared.spawn_detached(move |shared| {
                    let image = reviews::image(&shared.forges, &repo, &url).map_err(error_text);
                    Event::ImageLoaded { url, image }
                });
            }
            #[cfg(feature = "reviews")]
            Command::MarkViewed {
                pull_request,
                paths,
                viewed,
            } => self.shared.spawn(move |shared| {
                let (reviewing, forges) = (&shared.reviewing, &shared.forges);
                let result = reviews::mark_viewed(reviewing, forges, &pull_request, &paths, viewed)
                    .map_err(error_text);
                let id = pull_request.id;
                Event::MarkedViewed { id, result }
            }),
            Command::SetDiffOptions {
                context,
                ignore_whitespace,
            } => {
                let mut git = lock(&self.shared.git);
                let git = Arc::make_mut(&mut git);
                git.diff_context_size = context;
                git.ignore_whitespace_in_diff_view = ignore_whitespace;
            }
            Command::TerminalFinished(result) => answer(&self.terminal_answer, result),
            Command::LoadCommitMessage { id, hash } => self.shared.run(move |_, repo| {
                let result = repo.commit_message(&hash).map_err(error_text);
                Event::CommitMessageLoaded { id, hash, result }
            }),
            Command::OrderFiles { from, to } => self.shared.spawn_detached(move |shared| {
                let paths = shared.order_between(&(from.clone(), to.clone()));
                Event::FilesOrdered { from, to, paths }
            }),
            Command::OrderUncommittedFiles => self.shared.spawn_detached(|shared| {
                let head = lock(&shared.repo).head_or_empty_tree();
                let paths = head.and_then(|head| shared.order_files(&head, None));
                if let Ok(paths) = &paths {
                    *lock(&shared.uncommitted_order) = Some(paths.clone());
                }
                Event::UncommittedFilesOrdered(paths.map_err(error_text))
            }),
            Command::LoadCommitFiles { id, hash } => self.shared.run(move |shared, repo| {
                let result = repo
                    .commit_files(&hash, shared.git().rename_similarity_threshold)
                    .and_then(|mut changes| {
                        repo.mark_generated(&hash, &mut changes.files)?;
                        Ok(changes)
                    })
                    .map_err(error_text);
                Event::CommitFilesLoaded { id, hash, result }
            }),
            Command::LoadCommitLineCounts(hash) => self.shared.run(move |shared, repo| {
                let result = repo
                    .commit_line_counts(&hash, shared.git().rename_similarity_threshold)
                    .map_err(error_text);
                Event::CommitLineCountsLoaded { hash, result }
            }),
            Command::CountLines(diff) => self.shared.run(move |shared, repo| {
                let result = shared.count_lines(repo, &diff).map_err(error_text);
                Event::LinesCounted { diff, result }
            }),
            Command::CompareBranch(branch) => self.shared.run(move |shared, repo| {
                let result = branches::compare(repo, &shared.git(), &branch).map_err(error_text);
                Event::BranchCompared { branch, result }
            }),
            Command::BuildPatch(patch) => self.shared.run(move |shared, repo| {
                (shared.on_event)(Event::Started("Copy patch to clipboard"));
                let result =
                    rebase::patch_text(repo, &shared.git(), &patch, false).map_err(error_text);
                Event::PatchBuilt(result)
            }),
            Command::Render {
                slot,
                id,
                request,
                rows_wanted,
            } => {
                let job = RenderJob {
                    slot,
                    generation: lock(&self.shared.renders).begin(slot),
                    id,
                    request,
                    rows_wanted,
                };
                let shared = self.shared.clone();
                match job.request.source.range().filter(|_| job.request.in_order) {
                    // Off the blocking pool, as in `spawn_detached`: the order can take long.
                    Some(range) => {
                        std::thread::spawn(move || shared.render_in_order(&job, range));
                    }
                    None => {
                        self.shared.runtime.spawn_blocking(move || {
                            let order = (job.request.in_order)
                                .then(|| lock(&shared.uncommitted_order).clone())
                                .flatten();
                            shared.render(&job, order.as_deref());
                        });
                    }
                }
            }
            Command::ReadRender { slot, rows } => {
                lock(&self.shared.renders).read_until(slot, rows);
            }
            Command::StopRender(slot) => {
                lock(&self.shared.renders).stop(slot);
            }
            Command::ProbeRenderer(renderer) => self.shared.spawn_detached(move |shared| {
                let speaks = shared
                    .git()
                    .diff_renderers
                    .get(renderer)
                    .is_some_and(speaks_osc1717);
                Event::RendererProbed { renderer, speaks }
            }),
            #[cfg(feature = "consumers")]
            Command::FindConsumers(request) => self.shared.spawn_detached(move |shared| {
                let report = render::find_consumers(&shared.git(), shared.workdir(), &request)
                    .map_err(error_text);
                Event::ConsumersFound { request, report }
            }),
            #[cfg(feature = "agents")]
            Command::WriteComment { on, text } => self.shared.run(move |shared, repo| {
                let result =
                    agents::write_comment(repo, &shared.git(), &on, text).map_err(error_text);
                Event::CommentWritten(result)
            }),
            #[cfg(feature = "agents")]
            Command::FindAgents => self.shared.spawn_detached(|shared| {
                let worktrees = lock(&shared.head_repo).worktrees();
                let (worktrees, problem) = match worktrees {
                    Ok(worktrees) => (worktrees, None),
                    Err(error) => (Vec::new(), Some(error_text(error))),
                };
                let worktrees: Vec<PathBuf> = worktrees
                    .into_iter()
                    .map(|worktree| worktree.path)
                    .collect();
                let mut found = agents::find_agents(shared.workdir(), &worktrees, &shared.agents);
                found.problems.extend(problem);
                Event::AgentsFound(found)
            }),
            #[cfg(feature = "agents")]
            Command::SendComment { agent, comment } => self.shared.spawn(move |_| {
                let result = poorgit_agents::send(&agent, &comment).map_err(error_text);
                Event::CommentSent {
                    comment,
                    to: agent.name,
                    result,
                }
            }),
        }
    }

    /// `command`, unless it needs a subsystem that is off: then the frontend is told so instead.
    fn unless_disabled(&self, command: Command) -> Option<Command> {
        let checked: Result<Command, Event> = match command {
            #[cfg(any(feature = "pull-requests", feature = "reviews"))]
            Command::Change(Change::SetGithubBaseRemote(_))
                if !(self.shared.capabilities.pull_requests
                    || self.shared.capabilities.reviews) =>
            {
                Err(Event::GithubBaseRemoteSet(Err(
                    "Pull requests are disabled".into(),
                )))
            }
            #[cfg(feature = "reviews")]
            Command::LoadReviews if !self.shared.capabilities.reviews => {
                Err(Event::ReviewsLoaded(Err("Reviews are disabled".into())))
            }
            #[cfg(feature = "reviews")]
            Command::FetchReviewCommits(commits) if !self.shared.capabilities.reviews => {
                Err(Event::ReviewCommitsFetched {
                    commits,
                    merge_base: Err("Reviews are disabled".into()),
                })
            }
            #[cfg(feature = "reviews")]
            Command::LoadReviewThreads(pull_request) if !self.shared.capabilities.reviews => {
                Err(Event::ReviewThreadsLoaded {
                    id: pull_request.id,
                    threads: Err("Reviews are disabled".into()),
                })
            }
            #[cfg(feature = "reviews")]
            Command::DeleteComment { .. } if !self.shared.capabilities.reviews => {
                Err(Event::CommentDeleted(Err("Reviews are disabled".into())))
            }
            #[cfg(feature = "reviews")]
            Command::LoadMerges(pull_request) if !self.shared.capabilities.reviews => {
                Err(Event::MergesLoaded {
                    pull_request,
                    merges: Err("Reviews are disabled".into()),
                })
            }
            #[cfg(feature = "reviews")]
            Command::Review(request) if !self.shared.capabilities.reviews => Err(Event::Reviewed {
                request,
                result: Err("Reviews are disabled".into()),
            }),
            #[cfg(feature = "reviews")]
            Command::LoadReviewFiles { commits, .. } if !self.shared.capabilities.reviews => {
                Err(Event::ReviewFilesLoaded {
                    commits,
                    files: Err("Reviews are disabled".into()),
                })
            }
            #[cfg(feature = "reviews")]
            Command::LoadViewedFiles(pull_request) if !self.shared.capabilities.reviews => {
                Err(Event::ViewedFilesLoaded {
                    id: pull_request.id,
                    viewed: Err("Reviews are disabled".into()),
                })
            }
            #[cfg(feature = "reviews")]
            Command::LoadImage { url, .. } if !self.shared.capabilities.reviews => {
                Err(Event::ImageLoaded {
                    url,
                    image: Err("Reviews are disabled".into()),
                })
            }
            #[cfg(feature = "reviews")]
            Command::MarkViewed { pull_request, .. } if !self.shared.capabilities.reviews => {
                Err(Event::MarkedViewed {
                    id: pull_request.id,
                    result: Err("Reviews are disabled".into()),
                })
            }
            #[cfg(feature = "consumers")]
            Command::FindConsumers(request) if !self.shared.capabilities.consumers => {
                Err(Event::ConsumersFound {
                    request,
                    report: Err("Consumers are disabled".into()),
                })
            }
            #[cfg(feature = "agents")]
            Command::WriteComment { .. } if !self.shared.capabilities.agents => {
                Err(Event::CommentWritten(Err("Agents are disabled".into())))
            }
            #[cfg(feature = "agents")]
            Command::FindAgents if !self.shared.capabilities.agents => {
                Err(Event::AgentsFound(Agents::default()))
            }
            #[cfg(feature = "agents")]
            Command::SendComment { agent, comment } if !self.shared.capabilities.agents => {
                Err(Event::CommentSent {
                    comment,
                    to: agent.name,
                    result: Err("Agents are disabled".into()),
                })
            }
            command => Ok(command),
        };
        checked
            .map_err(|refusal| (self.shared.on_event)(refusal))
            .ok()
    }
}

fn answer<T>(answers: &Answer<T>, value: T) {
    if let Some(answers) = lock(answers).take()
        && answers.send(value).is_err()
    {
        // What asked has stopped already, and its result says why.
    }
}

/// Whether git runs a hook for `event` in `repo`, logging why if it can't tell.
fn has_hook(repo: &Repo, event: &str) -> bool {
    repo.has_hook(event).unwrap_or_else(|error| {
        let error = format!("Error finding {event} hooks: {error:#}");
        poorgit_git::command_log::log(Logged::Command(error));
        false
    })
}

impl Drop for Session {
    fn drop(&mut self) {
        for timer in &self.timers {
            timer.abort();
        }
    }
}

fn every(start: Instant, period: Duration) -> Interval {
    let mut interval = tokio::time::interval_at(start, period);
    interval.set_missed_tick_behavior(MissedTickBehavior::Skip);
    interval
}

impl Shared {
    fn git(&self) -> Arc<config::Git> {
        lock(&self.git).clone()
    }

    fn workdir(&self) -> &Path {
        self.commands.workdir()
    }

    /// Runs `job` on the repository, off the runtime's threads, and tells the frontend what it
    /// gives.
    fn run(self: &Arc<Self>, job: impl FnOnce(&Self, &Repo) -> Event + Send + 'static) {
        self.spawn(move |shared| job(shared, &lock(&shared.repo)));
    }

    /// Runs `job` off the runtime's threads, and tells the frontend what it gives.
    fn spawn(self: &Arc<Self>, job: impl FnOnce(&Self) -> Event + Send + 'static) {
        let shared = self.clone();
        self.runtime
            .spawn_blocking(move || shared.tell(job(&shared)));
    }

    /// Makes `change` once those sent before it allow, and tells the frontend how it went.
    fn enqueue(self: &Arc<Self>, change: Change) {
        self.update_queue(|queue| queue.push(change));
        self.make_changes();
    }

    fn answer(self: &Arc<Self>, question: u64, change: Option<Change>) {
        let cancelled = self.update_queue(|queue| match change {
            Some(change) => {
                queue.answer(question, change);
                None
            }
            None => queue.decline(question),
        });
        if let Some(cancelled) = cancelled {
            self.tell(Event::Cancelled(cancelled));
        }
        self.make_changes();
    }

    fn cancel(self: &Arc<Self>, id: u64) {
        if let Some(cancelled) = self.update_queue(|queue| queue.cancel(id)) {
            self.tell(Event::Cancelled(cancelled));
            // Those left may have waited for it alone.
            self.make_changes();
        }
    }

    /// Makes the changes waiting, off the runtime's threads, until none may start. The thread that
    /// made one goes on to the next, as quitting waits for threads that run but starts no more.
    fn make_changes(self: &Arc<Self>) {
        let shared = self.clone();
        self.runtime.spawn_blocking(move || {
            loop {
                let started = shared.update_queue(|queue| queue.start(|| shared.checked_out()));
                let Some(running) = started else {
                    return;
                };
                // Another may be able to run beside it.
                shared.make_changes();
                let told = catch_unwind(AssertUnwindSafe(|| shared.make(&running)));
                shared.update_queue(|queue| queue.finish(&running));
                if told.is_err() {
                    // The panic hook has said why, and those waiting can still be made.
                }
            }
        });
    }

    /// Makes `running`, and tells the frontend how it went. If it failed, those waiting that depend
    /// on it are cancelled first, as what the frontend sends once it knows doesn't. If it asks
    /// something, those waiting are held instead.
    fn make(self: &Arc<Self>, running: &Running) {
        let made = catch_unwind(AssertUnwindSafe(|| {
            self.change(Change::clone(&running.sent.change), &running.stopper)
        }));
        let asks = made.as_ref().is_ok_and(Event::is_question);
        let failed = made.as_ref().map_or(true, Event::is_failure);
        let (question, cancelled) = self.update_queue(|queue| {
            queue.made(running);
            let question = asks.then(|| queue.hold(running)).flatten();
            let cancels = failed && question.is_none();
            let cancelled = cancels.then(|| queue.cancel_after(running)).flatten();
            (question, cancelled)
        });
        if let Ok(event) = made {
            self.tell(match question {
                Some(question) => Event::Asked {
                    question,
                    event: Box::new(event),
                },
                None => event,
            });
        }
        if let Some(cancelled) = cancelled {
            self.tell(Event::Cancelled(cancelled));
        }
    }

    /// The branch checked out, or being rebased, if any.
    fn checked_out(&self) -> Branches {
        let repo = lock(&self.head_repo);
        match repo.head() {
            Ok(Head::Branch(name)) => Branches::only([&name]),
            Ok(Head::Detached(_)) => Branches::only(&repo.rebased_branch()),
            Err(_) => Branches::Any,
        }
    }

    /// Does `update` to the queue, and tells the frontend if other changes run or wait after it.
    fn update_queue<T>(&self, update: impl FnOnce(&mut Queue) -> T) -> T {
        let mut queue = lock(&self.changes);
        let before = queue.unfinished();
        let updated = update(&mut queue);
        let unfinished = queue.unfinished();
        if unfinished != before {
            (self.on_event)(Event::QueueChanged(unfinished));
        }
        updated
    }

    /// As `spawn`, on a thread of its own, unlike tokio's blocking pool, which quitting would
    /// wait for: for what can take as long as the network.
    fn spawn_detached(self: &Arc<Self>, job: impl FnOnce(&Self) -> Event + Send + 'static) {
        let shared = self.clone();
        std::thread::spawn(move || shared.tell(job(&shared)));
    }

    /// The remotes on an enabled forge.
    #[cfg(feature = "reviews")]
    fn hosted_remotes(&self) -> anyhow::Result<Vec<HostedRemote>> {
        let mut repo = lock(&self.head_repo);
        repo.reopen()?;
        let remotes = repo.remote_urls();
        let remotes = (remotes.iter()).map(|(name, url)| (name.as_str(), url.as_str()));
        Ok(self.forges.remotes(remotes, &self.services))
    }

    /// Asks the frontend for a credential through `Event::CredentialRequested`, and waits for
    /// `Command::AnswerCredential`, or for nothing if another command asks meanwhile or the
    /// session is dropped.
    fn ask_for_credential(&self, credential: Credential) -> Option<String> {
        self.ask(
            &self.credential_answer,
            Event::CredentialRequested(credential),
        )
    }

    /// Asks the frontend to run `command` in its terminal through `Event::TerminalRequested`, and
    /// waits for `Command::TerminalFinished`, or fails if the session is dropped meanwhile.
    fn run_in_terminal(&self, command: GitCommand) -> Result<(), String> {
        self.ask(&self.terminal_answer, Event::TerminalRequested(command))
            .unwrap_or_else(|| Err("the session closed".into()))
    }

    /// Tells the frontend `question`, and waits for its answer through `answers`, or for nothing
    /// if the session is dropped or another question replaces this one meanwhile.
    fn ask<T>(&self, answers: &Weak<Answer<T>>, question: Event) -> Option<T> {
        let (answer, answered) = std::sync::mpsc::channel();
        *lock(&*answers.upgrade()?) = Some(answer);
        (self.on_event)(question);
        answered.recv().ok()
    }

    fn commit(&self, repo: &Repo, op: &CommitOp) -> Result<(), String> {
        let (command, needs_terminal) =
            commits::commit_command(repo, &self.git(), op).map_err(error_text)?;
        if needs_terminal {
            return self.run_in_terminal(command);
        }
        let hooked = op.runs_pre_commit_hook() && has_hook(repo, "pre-commit");
        self.with_hook(hooked, || command.run().map_err(error_text))
    }

    /// Makes `change`, and gives the event that answers it. `stopper` stops one that
    /// `can_be_stopped`.
    fn change(&self, change: Change, stopper: &Stopper) -> Event {
        if change.starts_at_once() {
            (self.on_event)(Event::Started(change.action()));
        }
        match change {
            Change::Stage(files) => {
                let repo = &lock(&self.repo);
                let staged = staging::stage(repo, &self.git(), &files).map(|()| Vec::new());
                Event::Staged(staged.map_err(error_text))
            }
            Change::StageEntities { renderer, stagings } => {
                let repo = &lock(&self.repo);
                let staged = staging::stage_entities(repo, &self.git(), renderer, &stagings);
                Event::Staged(staged.map_err(error_text))
            }
            Change::ToggleStaged(shown) => {
                let repo = &lock(&self.repo);
                let started = |action| (self.on_event)(Event::Started(action));
                let staged = staging::toggle_staged(repo, &self.git(), &shown, started);
                Event::Staged(staged.map(|()| Vec::new()).map_err(error_text))
            }
            Change::StageAll => {
                let repo = &lock(&self.repo);
                Event::StagedAll(repo.stage_all().map_err(error_text))
            }
            Change::Discard { op, accepted } => {
                let repo = &lock(&self.repo);
                let started = || (self.on_event)(Event::Started(op.action()));
                let result = staging::discard(repo, &self.git(), &op, &accepted, started);
                Event::Discarded {
                    result: result.map_err(error_text),
                    op,
                }
            }
            Change::Branch(op) => {
                let repo = &lock(&self.repo);
                Event::BranchDone {
                    result: branches::change_branches(repo, &op),
                    op,
                }
            }
            Change::Checkout(Checkout {
                op,
                stashes,
                accepted,
            }) => {
                let repo = &lock(&self.repo);
                Event::BranchDone {
                    result: branches::check_out(repo, &op, stashes, accepted),
                    op,
                }
            }
            Change::AddWorktree { path, base, branch } => {
                let repo = &lock(&self.repo);
                let result = repo.add_worktree(&path, &base, branch.as_deref());
                Event::WorktreeAdded {
                    result: result.map_err(error_text),
                    path,
                }
            }
            Change::Rebase { op, accepted, head } => {
                let repo = &lock(&self.repo);
                if op.plans_on_head()
                    && let Err(error) = repo.check_head_is_still(head.as_deref())
                {
                    let result = Err(error.into());
                    return Event::Rebased { op, result };
                }
                let git = self.git();
                let started = || (self.on_event)(Event::Started(op.action()));
                let resumed = lock(&self.workflow).resume(&op);
                let result = resumed.and_then(|resumed| {
                    let run = resumed.as_ref().unwrap_or(&op);
                    let runner = Runner {
                        repo,
                        git: &git,
                        sequence_editor: self.sequence_editor.as_deref(),
                        run_in_terminal: &|command| self.run_in_terminal(command),
                        commit: &|op| self.commit(repo, op),
                    };
                    runner.rebase(run, &accepted, started)
                });
                Event::Rebased { op, result }
            }
            Change::WriteFile { path, content } => {
                let result = std::fs::write(self.workdir().join(&path), content)
                    .map_err(|error| format!("couldn't write {path}: {error}"));
                Event::FileWritten(result)
            }
            Change::MergeFile { path, strategy } => {
                let repo = &lock(&self.repo);
                let result = repo
                    .merge_file(path.as_bytes().as_bstr(), strategy)
                    .map_err(error_text);
                Event::ConflictResolved(result)
            }
            Change::ResolveConflict { path, resolution } => {
                let repo = &lock(&self.repo);
                let result = repo
                    .resolve_whole(path.as_bstr(), resolution)
                    .map_err(error_text);
                Event::ConflictResolved(result)
            }
            Change::Sync(op) => {
                self.stop_background_fetch();
                let hooked = op.runs_pre_push_hook() && has_hook(&lock(&self.repo), "pre-push");
                let fetch_all = lock(&self.git).fetch_all;
                let result = self.with_hook(hooked, || {
                    sync::sync(&self.repo, &op, fetch_all, stopper, |credential| {
                        self.ask_for_credential(credential)
                    })
                });
                // However git put it.
                let result = result.map_err(|failure| match stopper.is_stopped() {
                    true => SyncFailure::Stopped,
                    false => failure,
                });
                // As lazygit's `PostFetchRefresh`, whatever the sync did.
                #[cfg(feature = "pull-requests")]
                self.wants_pull_requests();
                Event::Synced { op, result }
            }
            Change::Stash { op, accepted } => {
                let repo = &lock(&self.repo);
                let started = || (self.on_event)(Event::Started(op.action()));
                let result = stash::change_stash(repo, &op, &accepted, started).map_err(error_text);
                Event::StashDone { op, result }
            }
            Change::Tag(op) => {
                let repo = &lock(&self.repo);
                let in_terminal = match &op {
                    TagOp::Create { message, .. } if !message.trim().is_empty() => {
                        rebase::signs_in_terminal(&self.git(), || repo.signs_tags())
                    }
                    _ => Ok(false),
                };
                let result = match (&op, in_terminal) {
                    (_, Err(error)) => Err(error_text(error)),
                    (TagOp::Create { name, at, message }, Ok(true)) => {
                        self.run_in_terminal(repo.create_tag_command(name, at.as_deref(), message))
                    }
                    _ => sync::change_tag(repo, &op).map_err(error_text),
                };
                Event::TagDone { op, result }
            }
            Change::Remote(op) => {
                let repo = &lock(&self.repo);
                let result = sync::change_remote(repo, &op).map_err(error_text);
                Event::RemoteDone { op, result }
            }
            #[cfg(any(feature = "pull-requests", feature = "reviews"))]
            Change::SetGithubBaseRemote(remote) => {
                let repo = &lock(&self.repo);
                let result = repo.set_github_base_remote(&remote).map_err(error_text);
                self.wants_pull_requests();
                Event::GithubBaseRemoteSet(result)
            }
            Change::Commit(op) => {
                let result = self.commit(&lock(&self.repo), &op);
                Event::Committed { op, result }
            }
            Change::Undo { step, redo, head } => {
                let repo = &lock(&self.repo);
                let result = repo
                    .check_head_is_still(head.as_deref())
                    .and_then(|()| repo.take_undo_step(&step, redo))
                    .map_err(error_text);
                Event::Undone { redo, result }
            }
        }
    }

    /// Starts `job`, with its files in `order` or else by path, unless a newer one took its place.
    fn render(self: &Arc<Self>, job: &RenderJob, order: Option<&[String]>) {
        let &RenderJob {
            slot,
            generation,
            id,
            ref request,
            rows_wanted,
        } = job;
        if !lock(&self.renders).is_current(slot, generation) {
            return;
        }
        let values = Values {
            width: request.columns,
            height: request.rows,
            tab_width: self.tab_width,
            wrap: request.wraps(self.wrap_diffs),
            background: self.background,
            diff_context: request.context,
        };
        let on_update = {
            // Weak, since `self.renders` owns the render that keeps this: dropping the session drops
            // the render, which stops it.
            let shared = Arc::downgrade(self);
            let request = request.clone();
            move |update| {
                let Some(shared) = shared.upgrade() else {
                    return;
                };
                (shared.on_event)(Event::Rendered {
                    slot,
                    id,
                    request: request.clone(),
                    update,
                });
            }
        };
        let hidden = self.hidden_in(request).unwrap_or_else(|error| {
            (self.on_event)(Event::RenderNotice(error_text(error)));
            None
        });
        let wanted = Wanted {
            request,
            order,
            hidden,
            rows: rows_wanted,
        };
        let on_notice = |notice| (self.on_event)(Event::RenderNotice(notice));
        match render::start_render(
            &self.commands,
            &self.git(),
            &values,
            &wanted,
            on_update,
            on_notice,
        ) {
            Ok(render) => lock(&self.renders).install(slot, generation, render),
            Err(error) => (self.on_event)(Event::Rendered {
                slot,
                id,
                request: request.clone(),
                update: Err(error_text(error)),
            }),
        }
    }

    /// The generated files to leave out of the diff `request` is for, if any.
    fn hidden_in(&self, request: &DiffRequest) -> anyhow::Result<Option<Hidden>> {
        let Some((hint, range)) = (request.hides_generated.as_ref()).zip(request.source.range())
        else {
            return Ok(None);
        };
        Ok(Hidden::of(request, hint, &*self.changed_in(range)?))
    }

    /// The files of `range`, read again only where the last ones were of another.
    fn changed_in(&self, range: DiffRange) -> anyhow::Result<Arc<Changed>> {
        let known = lock(&self.changed).clone();
        Ok(match known.filter(|(of, _)| *of == range) {
            Some((_, changed)) => changed,
            None => {
                let changed = Arc::new(self.changed_between(&range)?);
                *lock(&self.changed) = Some((range, changed.clone()));
                changed
            }
        })
    }

    /// How many lines `diff` changes in each file that it doesn't leave out.
    fn count_lines(&self, repo: &Repo, diff: &CountedDiff) -> anyhow::Result<FileLineCounts> {
        let (from, to) = &diff.range;
        let from = from.clone().unwrap_or_else(|| repo.empty_tree());
        let threshold = self.git().rename_similarity_threshold;
        let mut counts =
            repo.line_counts_between(&from, to, &[], threshold, diff.ignore_whitespace)?;
        if diff.hides_generated {
            let changed = self.changed_in(diff.range.clone())?;
            for file in changed.files.iter().filter(|file| file.is_generated) {
                counts.remove(&file.path);
            }
        }
        Ok(counts)
    }

    fn changed_between(&self, (from, to): &DiffRange) -> anyhow::Result<Changed> {
        let threshold = self.git().rename_similarity_threshold;
        let repo = lock(&self.head_repo).clone();
        let mut files = repo.changes_between(from.as_deref(), to, threshold)?.files;
        repo.mark_generated(to, &mut files)?;
        let generated: Vec<_> = (files.iter())
            .filter(|file| file.is_generated)
            .flat_map(File::paths)
            .collect();
        let generated = if generated.is_empty() {
            BTreeMap::new()
        } else {
            let from = from.clone().unwrap_or_else(|| repo.empty_tree());
            repo.line_counts_between(&from, to, &generated, threshold, false)?
        };
        Ok(Changed { files, generated })
    }

    /// Starts `job` with its files in the order of `range`, or by path if that takes longer than
    /// `ORDER_WAIT`, and then tells the frontend once it is known.
    fn render_in_order(self: &Arc<Self>, job: &RenderJob, range: DiffRange) {
        let (sender, receiver) = mpsc::channel();
        std::thread::spawn({
            let shared = self.clone();
            // The receiver waits for it, however long it takes.
            move || sender.send(shared.order_between(&range)).ok()
        });
        let in_time = receiver.recv_timeout(ORDER_WAIT).ok();
        let is_late = in_time.is_none();
        if is_late {
            self.render(job, None);
        }
        let Some(order) = in_time.or_else(|| receiver.recv().ok()) else {
            return;
        };
        if !lock(&self.renders).is_current(job.slot, job.generation) {
            return;
        }
        match order {
            Ok(_) if is_late => (self.on_event)(Event::OrderReady {
                slot: job.slot,
                id: job.id,
            }),
            Ok(order) => self.render(job, Some(&order)),
            Err(error) => {
                (self.on_event)(Event::RenderNotice(error));
                if !is_late {
                    self.render(job, None);
                }
            }
        }
    }

    /// The order to read the files that change over `range` in. The list of them and their diff can
    /// both ask for it at once, and share an answer. One that failed is worked out again when it is
    /// next asked for.
    fn order_between(&self, range: &DiffRange) -> Result<Vec<String>, String> {
        let order = lock(&self.orders).entry(range.clone()).or_default().clone();
        let paths = order.get_or_init(|| {
            let (from, to) = range;
            let start = (from.clone()).unwrap_or_else(|| lock(&self.repo).empty_tree());
            self.order_files(&start, Some(to)).map_err(error_text)
        });
        if paths.is_err() {
            let mut orders = lock(&self.orders);
            if (orders.get(range)).is_some_and(|known| Arc::ptr_eq(known, &order)) {
                orders.remove(range);
            }
        }
        paths.clone()
    }

    fn order_files(&self, from: &str, to: Option<&str>) -> anyhow::Result<Vec<String>> {
        let git = self.git();
        let renderer = git
            .file_orderer()
            .ok_or_else(|| anyhow::anyhow!("No diff renderer has a fileOrderCommand"))?;
        file_order(renderer, self.workdir(), from, to)
    }

    /// Tells the frontend `event`, then what the repository has become if it changed.
    fn tell(self: &Arc<Self>, event: Event) {
        let answer = match &event {
            Event::Asked { event, .. } => event,
            event => event,
        };
        lock(&self.workflow).saw(answer);
        let changed = answer.changed_repository();
        (self.on_event)(event);
        if changed {
            self.refresh();
        }
    }

    /// Runs `job`, telling the frontend that a hook runs and how it went, if `hooked`.
    fn with_hook<T, E>(&self, hooked: bool, job: impl FnOnce() -> Result<T, E>) -> Result<T, E> {
        if hooked {
            (self.on_event)(Event::HookStarted);
        }
        let result = job();
        if hooked {
            let failed = result.is_err();
            (self.on_event)(Event::HookFinished { failed });
        }
        result
    }

    fn refresh(self: &Arc<Self>) {
        if self.refresh_queued.swap(true, Ordering::Relaxed) {
            return;
        }
        let shared = self.clone();
        self.runtime.spawn_blocking(move || shared.refresh_now());
    }

    fn refresh_now(self: &Arc<Self>) {
        self.refresh_queued.store(false, Ordering::Relaxed);
        let commit_limit = self
            .limit_commits
            .load(Ordering::Relaxed)
            .then_some(COMMIT_LIMIT);
        let snapshot = read_snapshot(&self.repo, &self.git(), commit_limit)
            .map(Box::new)
            .map_err(error_text);
        let after = snapshot
            .as_ref()
            .ok()
            .map(|snapshot| lock(&self.workflow).refreshed(&snapshot.files, snapshot.operation));
        #[cfg(feature = "pull-requests")]
        let basis = snapshot
            .as_ref()
            .ok()
            .filter(|_| self.capabilities.pull_requests)
            .map(|snapshot| pull_requests::Basis::of(&snapshot.branches, &snapshot.remotes));
        (self.on_event)(Event::Refreshed(snapshot));
        #[cfg(feature = "pull-requests")]
        if let Some(basis) = basis {
            self.follow_pull_requests(basis);
        }
        let Some(after) = after else {
            return;
        };
        if let Some(operation) = after.resolved {
            (self.on_event)(Event::ConflictsResolved(operation));
        }
        if after.aborts_squash_merge {
            self.enqueue(Change::Rebase {
                op: RebaseOp::Step(Operation::SquashMerge, OperationStep::Abort),
                accepted: Vec::new(),
                head: None,
            });
        }
    }

    #[cfg(feature = "pull-requests")]
    fn wants_pull_requests(&self) {
        self.pull_requests_wanted.store(true, Ordering::Relaxed);
    }

    /// Finds the pull requests of the branches that a refresh read: in the cache at first, then
    /// from their forge when that may have others.
    #[cfg(feature = "pull-requests")]
    fn follow_pull_requests(self: &Arc<Self>, basis: pull_requests::Basis) {
        let fetch = {
            let mut tracker = lock(&self.pull_requests);
            if tracker.is_new() {
                let cache = self.pull_request_cache.as_ref();
                match pull_requests::load_cached(self.workdir(), cache) {
                    Ok(cached) => tracker.cached(cached),
                    Err(error) => {
                        (self.on_event)(Event::PullRequestsFound(Err(error_text(error))));
                    }
                }
            }
            let wanted = &self.pull_requests_wanted;
            let fetch = tracker.refreshed(basis, wanted, &self.forges, &self.services);
            self.tell_of_pull_requests(&mut tracker);
            fetch
        };
        let Some(fetch) = fetch else {
            return;
        };
        let shared = self.clone();
        // A thread of its own, unlike tokio's blocking pool, which quitting would wait for.
        std::thread::spawn(move || {
            let fetched = pull_requests::fetch(
                &shared.repo,
                shared.workdir(),
                &shared.forges,
                shared.pull_request_cache.as_ref(),
                fetch,
            );
            let mut tracker = lock(&shared.pull_requests);
            match tracker.fetched(fetched) {
                Ok(Some(remotes)) => (shared.on_event)(Event::BaseRemoteNeeded(remotes)),
                Ok(None) => {}
                Err(error) => {
                    (shared.on_event)(Event::PullRequestsFound(Err(error_text(error))));
                }
            }
            shared.tell_of_pull_requests(&mut tracker);
        });
    }

    #[cfg(feature = "pull-requests")]
    fn tell_of_pull_requests(&self, tracker: &mut pull_requests::Tracker) {
        if let Some(found) = tracker.news().transpose() {
            (self.on_event)(Event::PullRequestsFound(found.map_err(error_text)));
        }
    }

    /// Fetches without asking for credentials, then refreshes, as lazygit's background fetch
    /// does: a fetch that would need them is stopped. Does nothing if the last is still under way.
    fn fetch_in_background(self: &Arc<Self>) {
        let stopper = Arc::new(Stopper::default());
        match &mut *lock(&self.fetching) {
            Some(_) => return,
            fetching => *fetching = Some(stopper.clone()),
        }
        let shared = self.clone();
        // A thread of its own, unlike tokio's blocking pool, which quitting would wait for.
        std::thread::spawn(move || {
            // As lazygit's `FetchBackgroundCmdObj`, which isn't logged.
            let command = GitCommand {
                logged: false,
                ..lock(&shared.repo).fetch_command(lock(&shared.git).fetch_all)
            };
            if command.run_stoppable(&stopper, |_| None).is_err() {
                // As lazygit, a background fetch that fails, offline say, says nothing: the
                // next one may succeed, and the user can fetch to see why.
            }
            *lock(&shared.fetching) = None;
            shared.fetch_ended.notify_all();
            // The sync that stopped it says how it went, and refreshes.
            if !stopper.is_stopped() {
                #[cfg(feature = "pull-requests")]
                shared.wants_pull_requests();
                shared.refresh_now();
            }
        });
    }

    /// Stops the background fetch, if one is under way, so that what the user asked for has the
    /// remote and the refs to itself.
    fn stop_background_fetch(&self) {
        let fetching = lock(&self.fetching);
        let Some(stopper) = &*fetching else {
            return;
        };
        stopper.stop();
        // git lets go of its locks as it ends. Something that it left behind, such as ssh sharing
        // its connection, may keep the terminal open for longer, and isn't worth waiting for.
        let ended =
            self.fetch_ended
                .wait_timeout_while(fetching, Duration::from_secs(1), |fetching| {
                    fetching.is_some()
                });
        drop(ended.unwrap_or_else(PoisonError::into_inner));
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::time::Duration;

    use crate::{PaneFile, SentChange};
    use anyhow::{Context as _, Result};
    use poorgit_diff::ChangeLine;
    use poorgit_git::test_support::{git, isolate, repo_with_commits};
    use poorgit_git::{DiffSide, Head, Reset, ResetMode};
    #[cfg(any(feature = "pull-requests", feature = "reviews"))]
    use poorgit_hosting::pull_request::PullRequest;
    use pretty_assertions::assert_eq;
    use tokio::sync::mpsc::{self, UnboundedReceiver};

    use super::*;

    /// Settings that neither refresh nor fetch on their own.
    fn quiet() -> Settings {
        Settings {
            git: config::Git {
                auto_refresh: false,
                auto_fetch: false,
                ..config::Git::default()
            },
            #[cfg(any(feature = "pull-requests", feature = "reviews"))]
            forges: Forges::none(),
            ..Settings::default()
        }
    }

    fn auto_refreshing() -> Settings {
        Settings {
            git: config::Git {
                auto_fetch: false,
                ..config::Git::default()
            },
            ..quiet()
        }
    }

    fn auto_fetching() -> Settings {
        Settings {
            git: config::Git {
                auto_refresh: false,
                ..config::Git::default()
            },
            ..quiet()
        }
    }

    /// A session of the repository at `path`, and its events.
    fn open(
        path: &Path,
        settings: Settings,
        fetched: FetchTimes,
    ) -> Result<(Session, UnboundedReceiver<Event>)> {
        open_with(path, settings, fetched, |_| {})
    }

    /// As `open`, calling `before` with each event before passing it on.
    fn open_with(
        path: &Path,
        settings: Settings,
        fetched: FetchTimes,
        before: impl Fn(&Event) + Send + Sync + 'static,
    ) -> Result<(Session, UnboundedReceiver<Event>)> {
        isolate();
        let (events, received) = mpsc::unbounded_channel();
        let session = Session::open(Repo::open(path)?, settings, fetched, move |event| {
            before(&event);
            if events.send(event).is_err() {
                // The test is over.
            }
        });
        Ok((session, received))
    }

    /// The next event, but for `Event::QueueChanged`, which comes with every change.
    async fn next(events: &mut UnboundedReceiver<Event>) -> Result<Event> {
        loop {
            let event = next_of_all(events).await?;
            if !matches!(event, Event::QueueChanged(_)) {
                return Ok(event);
            }
        }
    }

    async fn next_of_all(events: &mut UnboundedReceiver<Event>) -> Result<Event> {
        tokio::time::timeout(Duration::from_secs(60), events.recv())
            .await?
            .context("the session went away")
    }

    /// The event after the one that says a change started, which is to be next.
    async fn made(events: &mut UnboundedReceiver<Event>) -> Result<Event> {
        match next(events).await? {
            Event::Started(_) => next(events).await,
            event => anyhow::bail!("{event:?} before a change started"),
        }
    }

    async fn refreshed(events: &mut UnboundedReceiver<Event>) -> Result<Box<Snapshot>> {
        match next(events).await? {
            Event::Refreshed(snapshot) => snapshot.map_err(anyhow::Error::msg),
            event => anyhow::bail!("{event:?} rather than a refresh"),
        }
    }

    #[tokio::test]
    async fn refreshes_with_the_repositorys_state() -> Result<()> {
        let dir = repo_with_commits(2)?;
        git(dir.path(), &["branch", "topic"])?;
        std::fs::write(dir.path().join("new"), "new")?;
        let (session, mut events) = open(dir.path(), quiet(), FetchTimes::default())?;

        session.send(Command::Refresh);
        let snapshot = refreshed(&mut events).await?;

        assert_eq!(snapshot.head, Head::Branch("main".into()));
        let branches: Vec<_> = snapshot.branches.iter().map(|b| b.name.as_str()).collect();
        assert_eq!(branches, ["main", "topic"]);
        let files: Vec<_> = snapshot.files.iter().map(|f| f.path.to_string()).collect();
        assert_eq!(files, ["new"]);
        assert_eq!(snapshot.commits.commits.len(), 2);
        Ok(())
    }

    #[tokio::test]
    async fn reads_the_first_commits_until_asked_for_all() -> Result<()> {
        let dir = repo_with_commits(COMMIT_LIMIT + 1)?;
        let (session, mut events) = open(dir.path(), quiet(), FetchTimes::default())?;

        session.send(Command::Refresh);
        let limited = refreshed(&mut events).await?;
        assert_eq!(limited.commits.commits.len(), COMMIT_LIMIT);
        assert_eq!(limited.commit_limit, Some(COMMIT_LIMIT));

        session.send(Command::LoadAllCommits);
        let all = refreshed(&mut events).await?;
        assert_eq!(all.commits.commits.len(), COMMIT_LIMIT + 1);
        assert_eq!(all.commit_limit, None);

        session.send(Command::Refresh);
        let still_all = refreshed(&mut events).await?;
        assert_eq!(still_all.commits.commits.len(), COMMIT_LIMIT + 1);
        Ok(())
    }

    #[tokio::test(start_paused = true)]
    async fn refreshes_at_the_interval() -> Result<()> {
        let dir = repo_with_commits(1)?;
        let started = Instant::now();
        let (_session, mut events) = open(dir.path(), auto_refreshing(), FetchTimes::default())?;
        refreshed(&mut events).await?;
        assert_eq!(started.elapsed(), Duration::from_secs(10));
        refreshed(&mut events).await?;
        assert_eq!(started.elapsed(), Duration::from_secs(20));
        Ok(())
    }

    #[tokio::test(start_paused = true)]
    async fn refreshes_only_when_asked_without_auto_refresh() -> Result<()> {
        let dir = repo_with_commits(1)?;
        let (_session, mut events) = open(dir.path(), quiet(), FetchTimes::default())?;
        let event = tokio::time::timeout(Duration::from_secs(60), events.recv()).await;
        assert!(event.is_err(), "{event:?}");
        Ok(())
    }

    #[tokio::test(start_paused = true)]
    async fn stops_refreshing_once_closed() -> Result<()> {
        let dir = repo_with_commits(1)?;
        let (session, mut events) = open(dir.path(), auto_refreshing(), FetchTimes::default())?;
        drop(session);
        let event = tokio::time::timeout(Duration::from_secs(60), events.recv()).await;
        assert!(matches!(event, Err(_) | Ok(None)), "{event:?}");
        Ok(())
    }

    #[tokio::test]
    async fn fetches_at_once_then_refreshes() -> Result<()> {
        let (remote, dir) = behind_its_remote()?;
        let (_session, mut events) = open(dir.path(), auto_fetching(), FetchTimes::default())?;

        let snapshot = refreshed(&mut events).await?;

        let origin = snapshot
            .remotes
            .iter()
            .find(|remote| remote.name == "origin");
        let main = origin.and_then(|origin| origin.branches.iter().find(|b| b.name == "main"));
        let new = git(remote.path(), &["rev-parse", "main"])?;
        assert_eq!(main.map(|main| main.hash.as_str()), Some(new.trim()));
        Ok(())
    }

    #[tokio::test(start_paused = true)]
    async fn waits_to_fetch_a_repository_fetched_within_the_interval() -> Result<()> {
        let dir = repo_with_commits(1)?;
        let workdir = Repo::open(dir.path())?.workdir().to_owned();
        let fetched = FetchTimes::default();
        fetched.fetching(&workdir);
        let last = Instant::now();
        tokio::time::advance(Duration::from_secs(1)).await;
        let (_session, _events) = open(dir.path(), auto_fetching(), fetched.clone())?;
        let last_fetched = || lock(&fetched.0).get(&workdir).copied();

        tokio::time::sleep(Duration::from_secs(30)).await;
        assert_eq!(last_fetched(), Some(last));
        tokio::time::sleep(Duration::from_secs(30)).await;
        assert_eq!(last_fetched(), Some(last + Duration::from_secs(60)));
        Ok(())
    }

    #[tokio::test(start_paused = true)]
    async fn fetches_a_repository_opened_again_an_interval_after_it_last_was() {
        let period = Duration::from_secs(60);
        let (repo, submodule) = (Path::new("repo"), Path::new("repo/submodule"));
        let fetched = FetchTimes::default();
        let started = Instant::now();
        assert_eq!(fetched.next(repo, period), started, "at once, at first");
        fetched.fetching(repo);

        tokio::time::advance(Duration::from_secs(20)).await;
        let now = Instant::now();
        assert_eq!(
            fetched.next(submodule, period),
            now,
            "at once, never fetched"
        );
        assert_eq!(fetched.next(repo, period), started + period);

        tokio::time::advance(Duration::from_secs(50)).await;
        let now = Instant::now();
        assert_eq!(
            fetched.next(repo, period),
            now,
            "at once, the interval is up"
        );
    }

    #[tokio::test]
    async fn stops_the_background_fetch_for_a_sync_but_not_for_another_change() -> Result<()> {
        let (_remote, dir) = behind_its_remote()?;
        hold_fetches(dir.path())?;
        let (session, mut events) = open(dir.path(), auto_fetching(), FetchTimes::default())?;
        let is_fetching = || lock(&session.shared.fetching).is_some();
        until_exists(&dir.path().join("fetching")).await?;

        session.send(create_tag("v1"));
        let tagged = made(&mut events).await?;
        assert!(!tagged.is_failure(), "{tagged:?}");
        assert!(is_fetching());

        session.send(Command::Change(Change::Sync(SyncOp::PushTag {
            remote: "origin".into(),
            tag: "v1".into(),
        })));
        let pushed = done(&mut events).await?;
        assert!(
            matches!(pushed, Event::Synced { result: Ok(()), .. }),
            "{pushed:?}"
        );
        assert!(!is_fetching(), "nothing let it finish");
        Ok(())
    }

    #[test]
    fn quits_while_fetching_in_the_background() -> Result<()> {
        let dir = repo_with_commits(1)?;
        git(dir.path(), &["remote", "add", "origin", "."])?;
        let slow = "touch fetching; sleep 3;";
        git(dir.path(), &["config", "remote.origin.uploadpack", slow])?;
        let runtime = tokio::runtime::Runtime::new()?;
        let _session = runtime.block_on(async {
            let opened = open(dir.path(), auto_fetching(), FetchTimes::default())?;
            until_exists(&dir.path().join("fetching")).await?;
            anyhow::Ok(opened)
        })?;
        let quitting = std::time::Instant::now();
        drop(runtime);
        assert!(quitting.elapsed() < Duration::from_secs(2));
        Ok(())
    }

    /// A repository with `file1` committed as `before`, then changed to `after`.
    fn repo_with_file(before: &str, after: &str) -> Result<tempfile::TempDir> {
        let dir = repo_with_commits(1)?;
        std::fs::write(dir.path().join("file1"), before)?;
        git(dir.path(), &["add", "file1"])?;
        git(dir.path(), &["commit", "-q", "-m", "file1"])?;
        std::fs::write(dir.path().join("file1"), after)?;
        Ok(dir)
    }

    fn unstaged_lines(lines: &[u32]) -> Vec<SelectedLines> {
        let lines = lines.iter().map(|&line| ChangeLine {
            line,
            deleted: false,
        });
        vec![SelectedLines {
            file: PaneFile {
                path: "file1".into(),
                previous_path: None,
                side: DiffSide::Unstaged,
            },
            lines: lines.collect(),
        }]
    }

    fn index(dir: &tempfile::TempDir) -> Result<String> {
        git(dir.path(), &["show", ":file1"])
    }

    #[tokio::test]
    async fn stages_lines() -> Result<()> {
        let dir = repo_with_file("one\n", "one\ntwo\nthree\n")?;
        let (session, mut events) = open(dir.path(), quiet(), FetchTimes::default())?;

        session.send(Command::Change(Change::Stage(unstaged_lines(&[2]))));

        let staged = made(&mut events).await?;
        assert!(
            matches!(&staged, Event::Staged(Ok(warnings)) if warnings.is_empty()),
            "{staged:?}"
        );
        assert_eq!(index(&dir)?, "one\ntwo\n");
        Ok(())
    }

    #[tokio::test]
    async fn toggles_whether_files_are_staged() -> Result<()> {
        let dir = repo_with_file("one\n", "two\n")?;
        let (session, mut events) = open(dir.path(), quiet(), FetchTimes::default())?;
        session.send(Command::Refresh);
        let files = refreshed(&mut events).await?.files;

        for (action, in_index) in [("Stage file", "two\n"), ("Unstage file", "one\n")] {
            session.send(Command::Change(Change::ToggleStaged(files.clone())));
            let started = next(&mut events).await?;
            assert!(
                matches!(started, Event::Started(started) if started == action),
                "{started:?}"
            );
            let staged = next(&mut events).await?;
            assert!(matches!(staged, Event::Staged(Ok(_))), "{staged:?}");
            assert_eq!(index(&dir)?, in_index);
            refreshed(&mut events).await?;
        }
        Ok(())
    }

    #[tokio::test]
    async fn stages_everything() -> Result<()> {
        let dir = repo_with_file("one\n", "two\n")?;
        std::fs::write(dir.path().join("new"), "new\n")?;
        let (session, mut events) = open(dir.path(), quiet(), FetchTimes::default())?;

        session.send(Command::Change(Change::StageAll));

        let staged = made(&mut events).await?;
        assert!(matches!(staged, Event::StagedAll(Ok(()))), "{staged:?}");
        assert_eq!(
            git(dir.path(), &["status", "--short"])?,
            "M  file1\nA  new\n"
        );
        Ok(())
    }

    #[tokio::test]
    async fn discards_once_what_it_loses_is_accepted() -> Result<()> {
        let dir = repo_with_file("one\n", "one\ntwo\n")?;
        let (session, mut events) = open(dir.path(), quiet(), FetchTimes::default())?;
        let op = DiscardOp::Lines {
            files: unstaged_lines(&[2]),
            ask: true,
        };

        session.send(Command::Change(Change::Discard {
            op: op.clone(),
            accepted: Vec::new(),
        }));
        let Event::Discarded {
            result: Ok(losses), ..
        } = next(&mut events).await?
        else {
            anyhow::bail!("not asked what it loses");
        };
        assert!(!losses.is_empty());
        assert_eq!(
            std::fs::read_to_string(dir.path().join("file1"))?,
            "one\ntwo\n"
        );

        session.send(Command::Change(Change::Discard {
            op: op.clone(),
            accepted: losses,
        }));
        let started = next(&mut events).await?;
        assert!(
            matches!(started, Event::Started("Apply patch")),
            "{started:?}"
        );
        let discarded = next(&mut events).await?;
        assert!(
            matches!(&discarded, Event::Discarded { op: done, result: Ok(losses) } if *done == op && losses.is_empty()),
            "{discarded:?}"
        );
        assert_eq!(std::fs::read_to_string(dir.path().join("file1"))?, "one\n");
        refreshed(&mut events).await?;
        Ok(())
    }

    /// The result of a change to the branches, after which the session refreshes.
    async fn branch_done(
        events: &mut UnboundedReceiver<Event>,
    ) -> Result<Result<(), BranchFailure>> {
        let result = match made(events).await? {
            Event::BranchDone { result, .. } => result,
            event => anyhow::bail!("{event:?} rather than a branch change"),
        };
        refreshed(events).await?;
        Ok(result)
    }

    fn head(dir: &tempfile::TempDir) -> Result<String> {
        Ok(git(dir.path(), &["branch", "--show-current"])?
            .trim()
            .to_owned())
    }

    #[tokio::test]
    async fn creates_and_checks_out_branches() -> Result<()> {
        let dir = repo_with_commits(1)?;
        let (session, mut events) = open(dir.path(), quiet(), FetchTimes::default())?;

        session.send(Command::Change(Change::Branch(BranchOp::Create {
            name: "topic".into(),
            base: None,
        })));
        assert_eq!(branch_done(&mut events).await?, Ok(()));
        assert_eq!(head(&dir)?, "topic");

        session.send(Command::Change(Change::Branch(BranchOp::Checkout(
            "main".into(),
        ))));
        assert_eq!(branch_done(&mut events).await?, Ok(()));
        assert_eq!(head(&dir)?, "main");

        session.send(Command::Change(Change::Branch(BranchOp::Checkout(
            "gone".into(),
        ))));
        assert_eq!(
            branch_done(&mut events).await?,
            Err(BranchFailure::NotFound)
        );
        Ok(())
    }

    #[tokio::test]
    async fn checks_out_stashing_changes_around_it() -> Result<()> {
        let dir = repo_with_file("one\n", "one\n")?;
        git(dir.path(), &["branch", "topic"])?;
        std::fs::write(dir.path().join("file1"), "two\n")?;
        let (session, mut events) = open(dir.path(), quiet(), FetchTimes::default())?;

        session.send(Command::Change(Change::Checkout(Checkout {
            op: BranchOp::Checkout("topic".into()),
            stashes: true,
            accepted: Vec::new(),
        })));

        assert_eq!(branch_done(&mut events).await?, Ok(()));
        assert_eq!(head(&dir)?, "topic");
        assert_eq!(std::fs::read_to_string(dir.path().join("file1"))?, "two\n");
        Ok(())
    }

    #[tokio::test]
    async fn checks_out_over_what_is_in_the_way_once_accepted() -> Result<()> {
        let dir = repo_with_file("1\n2\n3\n4\n5\n", "1\n2\n3\n4\n5\n")?;
        let write = |name: &str, content: &str| std::fs::write(dir.path().join(name), content);
        git(dir.path(), &["switch", "-q", "-c", "topic"])?;
        write("file1", "topic\n2\n3\n4\n5\n")?;
        write("local.conf", "theirs\n")?;
        git(dir.path(), &["add", "."])?;
        git(dir.path(), &["commit", "-q", "-m", "topic"])?;
        git(dir.path(), &["switch", "-q", "main"])?;
        write(".git/info/exclude", "local.conf\n")?;
        write("local.conf", "mine\n")?;
        write("file1", "1\n2\n3\n4\nmine\n")?;
        let (session, mut events) = open(dir.path(), quiet(), FetchTimes::default())?;
        let checkout = BranchOp::Checkout("topic".into());
        let accepted = vec![DiscardLoss::Ignored(vec!["local.conf".into()])];
        let answered = |stashes| {
            Change::Checkout(Checkout {
                op: checkout.clone(),
                stashes,
                accepted: accepted.clone(),
            })
        };

        for (change, expected) in [
            (
                Change::Branch(checkout.clone()),
                Err(BranchFailure::Losing(accepted.clone())),
            ),
            (
                answered(false),
                Err(BranchFailure::ChangesInTheWay {
                    accepted: accepted.clone(),
                }),
            ),
            (answered(true), Ok(())),
        ] {
            session.send(Command::Change(change));
            assert_eq!(branch_done(&mut events).await?, expected);
        }

        assert_eq!(
            std::fs::read_to_string(dir.path().join("file1"))?,
            "topic\n2\n3\n4\nmine\n"
        );
        assert_eq!(git(dir.path(), &["stash", "list"])?, "");
        Ok(())
    }

    #[tokio::test]
    async fn adds_a_worktree() -> Result<()> {
        let dir = repo_with_commits(1)?;
        let worktree = tempfile::tempdir()?;
        let path = worktree.path().join("added").to_string_lossy().into_owned();
        let (session, mut events) = open(dir.path(), quiet(), FetchTimes::default())?;

        session.send(Command::Change(Change::AddWorktree {
            path: path.clone(),
            base: "main".into(),
            branch: Some("added".into()),
        }));

        match made(&mut events).await? {
            Event::WorktreeAdded {
                path: added,
                result,
            } => {
                assert_eq!(added, path);
                assert_eq!(result, Ok(()));
            }
            event => anyhow::bail!("{event:?} rather than a worktree added"),
        }
        let branch = git(Path::new(&path), &["branch", "--show-current"])?;
        assert_eq!(branch.trim(), "added");
        Ok(())
    }

    #[tokio::test]
    async fn reads_a_branchs_commits() -> Result<()> {
        let dir = repo_with_commits(3)?;
        git(dir.path(), &["branch", "topic", "main~1"])?;
        let (session, mut events) = open(dir.path(), quiet(), FetchTimes::default())?;
        let of = CommitsOf::new("refs/heads/topic");

        session.send(Command::LoadBranchCommits {
            of: of.clone(),
            limit: Some(1),
            reload: true,
        });

        match next(&mut events).await? {
            Event::BranchCommitsLoaded {
                of: read,
                limit,
                reload,
                result,
            } => {
                assert_eq!((read, limit, reload), (of, Some(1), true));
                let commits = result.map_err(anyhow::Error::msg)?.commits;
                let names: Vec<_> = commits.iter().map(|c| c.subject.as_str()).collect();
                assert_eq!(names, ["2"]);
            }
            event => anyhow::bail!("{event:?} rather than commits"),
        }
        Ok(())
    }

    #[tokio::test]
    async fn finds_a_branchs_base_branch() -> Result<()> {
        let dir = repo_with_commits(1)?;
        git(dir.path(), &["checkout", "-q", "-b", "topic"])?;
        let (session, mut events) = open(dir.path(), quiet(), FetchTimes::default())?;

        session.send(Command::FindBaseBranch("topic".into()));

        match next(&mut events).await? {
            Event::BaseBranchFound { branch, result } => {
                assert_eq!(branch, "topic");
                assert_eq!(result, Ok(Some("refs/heads/main".into())));
            }
            event => anyhow::bail!("{event:?} rather than a base branch"),
        }
        Ok(())
    }

    /// How the change sent went, whether or not it started.
    async fn done(events: &mut UnboundedReceiver<Event>) -> Result<Event> {
        loop {
            match next(events).await? {
                Event::Started(_) | Event::Refreshed(_) => {}
                event => return Ok(event),
            }
        }
    }

    #[tokio::test]
    async fn changes_nothing_planned_on_a_head_that_moved() -> Result<()> {
        let dir = repo_with_commits(3)?;
        let rev = |name: &str| git(dir.path(), &["rev-parse", name]);
        let planned_on = rev("HEAD")?.trim().to_owned();
        let parent = rev("HEAD~1")?.trim().to_owned();
        git(
            dir.path(),
            &["commit", "-q", "--allow-empty", "-m", "since"],
        )?;
        let moved_to = rev("HEAD")?;
        let (session, mut events) = open(dir.path(), quiet(), FetchTimes::default())?;
        let changes = |head: &str| {
            let head = Some(head.to_owned());
            [
                Change::Rebase {
                    op: RebaseOp::Reword {
                        hash: moved_to.trim().to_owned(),
                        summary: "reworded".into(),
                        description: String::new(),
                    },
                    accepted: Vec::new(),
                    head: head.clone(),
                },
                Change::Undo {
                    step: undo::Step::SoftReset(parent.clone()),
                    redo: false,
                    head: head.clone(),
                },
                Change::Discard {
                    op: DiscardOp::Reset(Reset::To {
                        to: parent.clone(),
                        mode: ResetMode::Hard,
                        head,
                    }),
                    accepted: Vec::new(),
                },
            ]
        };
        for change in changes(&planned_on) {
            let action = change.action();
            session.send(Command::Change(change));
            let error = match done(&mut events).await? {
                Event::Rebased {
                    result: Err(RebaseFailure::Failed(error)),
                    ..
                }
                | Event::Undone {
                    result: Err(error), ..
                }
                | Event::Discarded {
                    result: Err(error), ..
                } => error,
                event => anyhow::bail!("{event:?} rather than a failure to {action}"),
            };
            assert!(error.starts_with("HEAD has moved"), "{action}: {error}");
            assert_eq!(rev("HEAD")?, moved_to, "{action}");
            // Which may hold the index's lock.
            refreshed(&mut events).await?;
        }

        for change in changes(moved_to.trim()) {
            let action = change.action();
            git(dir.path(), &["reset", "-q", "--hard", moved_to.trim()])?;
            session.send(Command::Change(change));
            let event = done(&mut events).await?;
            assert!(!event.is_failure(), "{action}: {event:?}");
            assert_ne!(rev("HEAD")?, moved_to, "{action}");
            refreshed(&mut events).await?;
        }
        Ok(())
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn amends_the_head_it_was_chosen_for_and_no_other() -> Result<()> {
        let dir = repo_with_commits(2)?;
        let path = dir.path();
        git(path, &["config", "commit.gpgSign", "false"])?;
        let hook = path.join(".git/hooks/pre-commit");
        poorgit_git::test_support::write_executable(&hook, "#!/bin/sh\nexit 0\n")?;
        let rev = |name: &str| git(path, &["rev-parse", name]);
        let head = rev("HEAD")?.trim().to_owned();
        let parent = rev("HEAD~1")?;
        let (session, mut events) = open(path, quiet(), FetchTimes::default())?;
        let amend = |hash: &str| {
            Command::Change(Change::Rebase {
                op: RebaseOp::AmendTo(hash.to_owned()),
                accepted: Vec::new(),
                head: Some(hash.to_owned()),
            })
        };
        std::fs::write(path.join("amended"), "")?;
        git(path, &["add", "amended"])?;
        session.send(amend(&head));
        assert!(matches!(
            next(&mut events).await?,
            Event::Started("Amend commit")
        ));
        assert!(matches!(next(&mut events).await?, Event::HookStarted));
        assert!(matches!(
            next(&mut events).await?,
            Event::HookFinished { failed: false }
        ));
        assert!(matches!(
            next(&mut events).await?,
            Event::Rebased { result: Ok(()), .. }
        ));
        refreshed(&mut events).await?;
        assert_eq!(rev("HEAD~1")?, parent, "without a commit of its own");
        assert!(git(path, &["show", "--name-only", "HEAD"])?.contains("amended"));

        let head = rev("HEAD")?.trim().to_owned();
        std::fs::write(path.join("committed"), "")?;
        git(path, &["add", "committed"])?;
        session.send(Command::Change(Change::Commit(CommitOp::Commit {
            summary: "newer".into(),
            description: String::new(),
            skip_hooks: true,
        })));
        session.send(amend(&head));
        let answers = answers(&mut events, 2).await?;
        assert!(
            matches!(
                &answers[..],
                [
                    Event::Committed { result: Ok(()), .. },
                    Event::Rebased { result: Err(RebaseFailure::Failed(error)), .. }
                ] if error.starts_with("HEAD has moved")
            ),
            "{answers:?}"
        );
        assert_eq!(rev("HEAD~1")?.trim(), head);
        Ok(())
    }

    #[tokio::test]
    async fn rewords_head_in_the_editor_without_a_rebase() -> Result<()> {
        let dir = repo_with_commits(2)?;
        let head = git(dir.path(), &["rev-parse", "HEAD"])?.trim().to_owned();
        let (session, mut events) = open(dir.path(), quiet(), FetchTimes::default())?;
        session.send(Command::Change(Change::Rebase {
            op: RebaseOp::RewordInEditor(head.clone()),
            accepted: Vec::new(),
            head: Some(head),
        }));
        let Event::TerminalRequested(command) = made(&mut events).await? else {
            anyhow::bail!("the editor needs the terminal");
        };
        assert!(
            command.args.iter().any(|arg| arg == "--amend"),
            "{command:?}"
        );
        session.send(Command::TerminalFinished(Ok(())));
        assert!(matches!(
            next(&mut events).await?,
            Event::Rebased { result: Ok(()), .. }
        ));
        Ok(())
    }

    #[tokio::test]
    async fn steps_through_what_is_under_way_wherever_head_is() -> Result<()> {
        let dir = repo_with_commits(2)?;
        let before = git(dir.path(), &["rev-parse", "HEAD"])?.trim().to_owned();
        let (session, mut events) = open(dir.path(), quiet(), FetchTimes::default())?;
        // Stops at the last commit, for one to be made on top.
        git(
            dir.path(),
            &["rebase", "-q", "--no-ff", "--exec", "false", "HEAD~1"],
        )
        .expect_err("stops where the command fails");
        git(
            dir.path(),
            &["commit", "-q", "--allow-empty", "-m", "since"],
        )?;
        session.send(Command::Change(Change::Rebase {
            op: RebaseOp::Step(Operation::Rebase, OperationStep::Abort),
            accepted: Vec::new(),
            head: Some("0".repeat(40)),
        }));
        let event = made(&mut events).await?;
        assert!(!event.is_failure(), "{event:?}");
        assert_eq!(git(dir.path(), &["rev-parse", "HEAD"])?.trim(), before);
        Ok(())
    }

    #[tokio::test]
    async fn plans_a_merge_and_merges_once_what_it_loses_is_accepted() -> Result<()> {
        let dir = repo_with_commits(1)?;
        git(dir.path(), &["switch", "-q", "-c", "topic"])?;
        std::fs::write(dir.path().join("ignored"), "theirs\n")?;
        git(dir.path(), &["add", "ignored"])?;
        git(dir.path(), &["commit", "-q", "-m", "topic"])?;
        git(dir.path(), &["switch", "-q", "main"])?;
        std::fs::write(dir.path().join(".git/info/exclude"), "ignored\n")?;
        std::fs::write(dir.path().join("ignored"), "mine\n")?;
        let (session, mut events) = open(dir.path(), quiet(), FetchTimes::default())?;

        session.send(Command::PlanMerge("topic".into()));
        match next(&mut events).await? {
            Event::MergePlanned { branch, plan } => {
                assert_eq!(branch, "topic");
                let plan = plan.map_err(anyhow::Error::msg)?;
                assert!(plan.can_fast_forward);
            }
            event => anyhow::bail!("{event:?} rather than a merge plan"),
        }

        let op = RebaseOp::Merge {
            branch: "topic".into(),
            variant: poorgit_git::MergeVariant::FastForward,
        };
        session.send(Command::Change(Change::Rebase {
            op: op.clone(),
            accepted: Vec::new(),
            head: None,
        }));
        let losses = match next(&mut events).await? {
            Event::Rebased {
                op: done,
                result: Err(RebaseFailure::WouldLose(losses)),
            } => {
                assert_eq!(done, op);
                losses
            }
            event => anyhow::bail!("{event:?} rather than what it would lose"),
        };
        assert_eq!(losses, [DiscardLoss::Ignored(vec!["ignored".into()])]);

        session.send(Command::Change(Change::Rebase {
            op: op.clone(),
            accepted: losses,
            head: None,
        }));
        assert!(matches!(next(&mut events).await?, Event::Started("Merge")));
        assert!(matches!(
            next(&mut events).await?,
            Event::Rebased {
                op: done,
                result: Ok(()),
            } if done == op
        ));
        assert_eq!(
            std::fs::read_to_string(dir.path().join("ignored"))?,
            "theirs\n"
        );
        Ok(())
    }

    #[tokio::test]
    async fn plans_a_rebase_and_checks_a_marked_base() -> Result<()> {
        let dir = repo_with_commits(2)?;
        let on_main = git(dir.path(), &["rev-parse", "main~1"])?.trim().to_owned();
        git(dir.path(), &["switch", "-q", "-c", "topic"])?;
        git(
            dir.path(),
            &["commit", "-q", "--allow-empty", "-m", "topic"],
        )?;
        let on_topic = git(dir.path(), &["rev-parse", "HEAD"])?.trim().to_owned();
        let (session, mut events) = open(dir.path(), quiet(), FetchTimes::default())?;

        session.send(Command::PlanRebase {
            branch: "refs/heads/main".into(),
            name: "main".into(),
        });
        match next(&mut events).await? {
            Event::RebasePlanned {
                branch,
                name,
                base_branch,
            } => {
                assert_eq!(branch, "refs/heads/main");
                assert_eq!(name, "main");
                assert_eq!(base_branch, Ok(Some("refs/heads/main".into())));
            }
            event => anyhow::bail!("{event:?} rather than a rebase plan"),
        }

        session.send(Command::CheckMarkedBase(on_main.clone()));
        assert!(matches!(
            next(&mut events).await?,
            Event::MarkedBaseChecked { hash, in_branch: Ok(true) } if hash == on_main
        ));

        git(dir.path(), &["switch", "-q", "main"])?;
        session.send(Command::CheckMarkedBase(on_topic.clone()));
        assert!(matches!(
            next(&mut events).await?,
            Event::MarkedBaseChecked { hash, in_branch: Ok(false) } if hash == on_topic
        ));
        Ok(())
    }

    #[tokio::test]
    async fn reads_writes_and_resolves_a_conflicted_file() -> Result<()> {
        let dir = repo_with_file("base\n", "base\n")?;
        git(dir.path(), &["switch", "-q", "-c", "topic"])?;
        std::fs::write(dir.path().join("file1"), "theirs\n")?;
        git(dir.path(), &["commit", "-q", "-am", "theirs"])?;
        git(dir.path(), &["switch", "-q", "main"])?;
        std::fs::write(dir.path().join("file1"), "ours\n")?;
        git(dir.path(), &["commit", "-q", "-am", "ours"])?;
        assert!(git(dir.path(), &["merge", "topic"]).is_err());
        let (session, mut events) = open(dir.path(), quiet(), FetchTimes::default())?;

        session.send(Command::LoadConflicts("file1".into()));
        let text = match next(&mut events).await? {
            Event::ConflictsLoaded { path, result } => {
                assert_eq!(path, "file1");
                result.map_err(anyhow::Error::msg)?
            }
            event => anyhow::bail!("{event:?} rather than conflicts"),
        };
        assert!(text.contains("<<<<<<<"), "{text}");

        // Still conflicted, as the refresh after it would stage a file with no markers left.
        let content = format!("edited\n{text}");
        session.send(Command::Change(Change::WriteFile {
            path: "file1".into(),
            content: content.clone(),
        }));
        assert!(matches!(
            made(&mut events).await?,
            Event::FileWritten(Ok(()))
        ));
        refreshed(&mut events).await?;
        assert_eq!(std::fs::read_to_string(dir.path().join("file1"))?, content);

        session.send(Command::Change(Change::MergeFile {
            path: "file1".into(),
            strategy: MergeStrategy::Ours,
        }));
        assert!(matches!(
            made(&mut events).await?,
            Event::ConflictResolved(Ok(()))
        ));
        assert_eq!(index(&dir)?, "ours\n");
        refreshed(&mut events).await?;

        std::fs::write(dir.path().join("file1"), "edited\n")?;
        session.send(Command::FindUnstaged(Operation::Merge));
        match next(&mut events).await? {
            Event::UnstagedFound { operation, result } => {
                assert_eq!(operation, Operation::Merge);
                assert_eq!(result, Ok(vec!["file1".into()]));
            }
            event => anyhow::bail!("{event:?} rather than unstaged files"),
        }
        Ok(())
    }

    #[tokio::test]
    async fn says_when_the_conflicts_it_stopped_for_are_resolved() -> Result<()> {
        let dir = repo_with_file("base\n", "base\n")?;
        git(dir.path(), &["switch", "-q", "-c", "topic"])?;
        std::fs::write(dir.path().join("file1"), "theirs\n")?;
        git(dir.path(), &["commit", "-q", "-am", "theirs"])?;
        git(dir.path(), &["switch", "-q", "main"])?;
        std::fs::write(dir.path().join("file1"), "ours\n")?;
        git(dir.path(), &["commit", "-q", "-am", "ours"])?;
        let (session, mut events) = open(dir.path(), quiet(), FetchTimes::default())?;
        session.send(Command::Change(Change::Rebase {
            op: RebaseOp::Merge {
                branch: "topic".into(),
                variant: poorgit_git::MergeVariant::Regular,
            },
            accepted: Vec::new(),
            head: None,
        }));
        assert!(matches!(next(&mut events).await?, Event::Started("Merge")));
        assert!(matches!(
            next(&mut events).await?,
            Event::Rebased {
                result: Err(RebaseFailure::Conflicts { .. }),
                ..
            }
        ));
        let snapshot = refreshed(&mut events).await?;
        assert!(snapshot.files.iter().any(File::has_merge_conflicts));

        std::fs::write(dir.path().join("file1"), "both\n")?;
        git(dir.path(), &["add", "file1"])?;
        session.send(Command::Refresh);
        refreshed(&mut events).await?;
        assert!(matches!(
            next(&mut events).await?,
            Event::ConflictsResolved(Operation::Merge)
        ));
        Ok(())
    }

    /// Has a session make the change that `start` readies, which stops for conflicts in `file1`
    /// that `topic` has with `main`, resolves them beside an untracked file, changes `file1` to
    /// `fixed`, if given, and continues with what is unstaged. Gives that, `git status` and the
    /// file committed.
    async fn continued(
        start: fn(&Path) -> Result<RebaseOp>,
        fixed: Option<&str>,
    ) -> Result<(Vec<BString>, String, String)> {
        let dir = repo_with_file("base", "base")?;
        let write = |name: &str, content: &str| std::fs::write(dir.path().join(name), content);
        git(dir.path(), &["switch", "-q", "-c", "topic"])?;
        write("file1", "theirs")?;
        git(dir.path(), &["commit", "-q", "-am", "theirs"])?;
        git(dir.path(), &["switch", "-q", "main"])?;
        write("file1", "ours")?;
        git(dir.path(), &["commit", "-q", "-am", "ours"])?;
        let op = start(dir.path())?;
        let (session, mut events) = open(dir.path(), quiet(), FetchTimes::default())?;
        let rebase = |op| {
            session.send(Command::Change(Change::Rebase {
                op,
                accepted: Vec::new(),
                head: None,
            }));
        };
        rebase(op);
        assert!(matches!(
            done(&mut events).await?,
            Event::Rebased {
                result: Err(RebaseFailure::Conflicts { .. }),
                ..
            }
        ));
        refreshed(&mut events).await?;

        write("untracked", "precious")?;
        write("file1", "resolved")?;
        session.send(Command::Refresh);
        let operation = match done(&mut events).await? {
            Event::ConflictsResolved(operation) => operation,
            event => anyhow::bail!("{event:?} rather than resolved conflicts"),
        };
        if let Some(fixed) = fixed {
            write("file1", fixed)?;
        }
        session.send(Command::FindUnstaged(operation));
        let stage = match done(&mut events).await? {
            Event::UnstagedFound { result, .. } => result.map_err(anyhow::Error::msg)?,
            event => anyhow::bail!("{event:?} rather than unstaged files"),
        };
        rebase(RebaseOp::StageAndContinue {
            operation,
            stage: stage.clone(),
        });
        assert!(matches!(
            done(&mut events).await?,
            Event::Rebased { result: Ok(()), .. }
        ));
        Ok((
            stage,
            git(dir.path(), &["status", "--porcelain"])?,
            git(dir.path(), &["show", "HEAD:file1"])?,
        ))
    }

    #[tokio::test]
    async fn continues_without_committing_untracked_files() -> Result<()> {
        let merge: fn(&Path) -> Result<RebaseOp> = |_| {
            Ok(RebaseOp::Merge {
                branch: "topic".into(),
                variant: poorgit_git::MergeVariant::Regular,
            })
        };
        // Continuing past the first of two commits that conflict.
        let rebase: fn(&Path) -> Result<RebaseOp> = |path| {
            std::fs::write(path.join("file1"), "ours again")?;
            git(path, &["commit", "-q", "-am", "ours again"])?;
            assert!(git(path, &["rebase", "topic"]).is_err());
            std::fs::write(path.join("file1"), "first")?;
            git(path, &["add", "file1"])?;
            Ok(RebaseOp::Step(Operation::Rebase, OperationStep::Continue))
        };
        for start in [merge, rebase] {
            let (staged, status, committed) = continued(start, None).await?;
            assert_eq!(staged, [""; 0]);
            assert_eq!(status, "?? untracked\n");
            assert_eq!(committed, "resolved");

            let (staged, status, committed) = continued(start, Some("fixed")).await?;
            assert_eq!(staged, ["file1"]);
            assert_eq!(status, "?? untracked\n");
            assert_eq!(committed, "fixed");
        }
        Ok(())
    }

    #[tokio::test]
    async fn aborts_a_squash_merge_whose_changes_are_all_discarded() -> Result<()> {
        let dir = repo_with_file("base\n", "base\n")?;
        git(dir.path(), &["switch", "-q", "-c", "topic"])?;
        std::fs::write(dir.path().join("file1"), "theirs\n")?;
        git(dir.path(), &["commit", "-q", "-am", "theirs"])?;
        git(dir.path(), &["switch", "-q", "main"])?;
        let (session, mut events) = open(dir.path(), quiet(), FetchTimes::default())?;
        session.send(Command::Change(Change::Rebase {
            op: RebaseOp::SquashMerge {
                branch: "topic".into(),
                message: "squashed".into(),
                commit: false,
            },
            accepted: Vec::new(),
            head: None,
        }));
        assert!(matches!(next(&mut events).await?, Event::Started(_)));
        assert!(matches!(
            next(&mut events).await?,
            Event::Rebased { result: Ok(()), .. }
        ));
        let snapshot = refreshed(&mut events).await?;
        assert_eq!(snapshot.operation, Some(Operation::SquashMerge));

        session.send(Command::Change(Change::Discard {
            op: DiscardOp::Files {
                discards: poorgit_git::Discards::All,
                files: snapshot.files.clone(),
                directories: Vec::new(),
            },
            accepted: Vec::new(),
        }));
        assert!(matches!(next(&mut events).await?, Event::Started(_)));
        assert!(matches!(
            next(&mut events).await?,
            Event::Discarded { result: Ok(_), .. }
        ));
        refreshed(&mut events).await?;
        assert!(matches!(
            next(&mut events).await?,
            Event::Started("Merge/Rebase: abort")
        ));
        assert!(matches!(
            next(&mut events).await?,
            Event::Rebased {
                op: RebaseOp::Step(Operation::SquashMerge, OperationStep::Abort),
                result: Ok(()),
            }
        ));
        assert_eq!(refreshed(&mut events).await?.operation, None);
        Ok(())
    }

    fn file_a(status: &[u8; 2]) -> Vec<File> {
        vec![File {
            path: "a".into(),
            previous_path: None,
            short_status: *status,
            conflict_marker_size: poorgit_git::MARKER_SIZE,
            is_generated: false,
        }]
    }

    fn stopped(op: RebaseOp, operation: Operation, left: Vec<PatchStep>) -> Event {
        Event::Rebased {
            op,
            result: Err(RebaseFailure::Conflicts {
                operation: Some(operation),
                left,
            }),
        }
    }

    fn resume(stage: &[&str], steps: Vec<PatchStep>) -> Option<RebaseOp> {
        Some(RebaseOp::Resume {
            stage: stage.iter().map(|&path| path.into()).collect(),
            steps,
        })
    }

    const CONTINUE: RebaseOp = RebaseOp::Step(Operation::Rebase, OperationStep::Continue);
    const SKIP: RebaseOp = RebaseOp::Step(Operation::Rebase, OperationStep::Skip);

    #[test]
    fn resumes_a_patchs_move_once_its_conflicts_are_resolved() -> Result<()> {
        let mut workflow = Workflow::default();
        let left = vec![PatchStep::AmendHead, PatchStep::Continue];
        workflow.saw(&stopped(CONTINUE, Operation::Rebase, left.clone()));
        assert_eq!(workflow.resume(&CONTINUE), Ok(resume(&[], left.clone())));
        assert_eq!(workflow.resume(&CONTINUE), Ok(None), "taken once");

        workflow.saw(&stopped(CONTINUE, Operation::Rebase, left.clone()));
        let stage = RebaseOp::StageAndContinue {
            operation: Operation::Rebase,
            stage: vec!["a".into()],
        };
        assert_eq!(workflow.resume(&stage), Ok(resume(&["a"], left.clone())));

        workflow.saw(&stopped(CONTINUE, Operation::Rebase, left));
        let merge = RebaseOp::Step(Operation::Merge, OperationStep::Continue);
        assert_eq!(workflow.resume(&merge), Ok(None), "a merge has no steps");
        workflow.refreshed(&[], None);
        assert_eq!(
            workflow.resume(&CONTINUE),
            Ok(None),
            "aborting forgets them"
        );
        Ok(())
    }

    #[test]
    fn keeps_what_a_patchs_move_has_left_as_continuing_fails() {
        let mut workflow = Workflow::default();
        let left = vec![PatchStep::Continue, PatchStep::StashPop(None)];
        workflow.saw(&Event::Rebased {
            op: CONTINUE,
            result: Err(RebaseFailure::StepFailed {
                error: "file: needs merge".into(),
                left: left.clone(),
            }),
        });
        workflow.refreshed(&file_a(b"UU"), Some(Operation::Rebase));
        assert_eq!(workflow.resume(&CONTINUE), Ok(resume(&[], left)));
    }

    #[test]
    fn keeps_what_a_patchs_move_has_left_through_another_operation() {
        let mut workflow = Workflow::default();
        let left = vec![PatchStep::Continue, PatchStep::StashPop(None)];
        workflow.saw(&stopped(CONTINUE, Operation::Rebase, left.clone()));
        let merge = RebaseOp::Merge {
            branch: "feature".into(),
            variant: poorgit_git::MergeVariant::Regular,
        };
        workflow.saw(&stopped(merge, Operation::Merge, Vec::new()));
        workflow.refreshed(&[], Some(Operation::Rebase));
        assert_eq!(workflow.resume(&CONTINUE), Ok(resume(&[], left)));
    }

    #[test]
    fn skips_a_commit_a_patchs_move_stopped_at() {
        let mut workflow = Workflow::default();
        workflow.saw(&stopped(
            CONTINUE,
            Operation::Rebase,
            vec![PatchStep::Continue, PatchStep::StashPop(None)],
        ));
        assert_eq!(
            workflow.resume(&SKIP),
            Ok(resume(
                &[],
                vec![PatchStep::Skip, PatchStep::StashPop(None)]
            ))
        );

        let left = vec![PatchStep::AmendHead, PatchStep::Continue];
        workflow.saw(&stopped(CONTINUE, Operation::Rebase, left.clone()));
        assert!(
            matches!(workflow.resume(&SKIP), Err(RebaseFailure::Failed(_))),
            "the patch itself conflicts"
        );
        assert_eq!(workflow.resume(&CONTINUE), Ok(resume(&[], left)));
    }

    #[test]
    fn offers_to_continue_once_the_conflicts_it_stopped_for_are_resolved() {
        let mut workflow = Workflow::default();
        workflow.saw(&stopped(CONTINUE, Operation::Rebase, Vec::new()));
        let rebase = Some(Operation::Rebase);
        assert_eq!(
            workflow.refreshed(&file_a(b"UU"), rebase),
            AfterRefresh::default()
        );
        assert_eq!(workflow.refreshed(&file_a(b"M "), rebase).resolved, rebase);
        assert_eq!(workflow.refreshed(&file_a(b"M "), rebase).resolved, None);
    }

    #[test]
    fn leaves_conflicts_it_didnt_stop_for_to_be_continued_by_hand() {
        let mut workflow = Workflow::default();
        let merge = Some(Operation::Merge);
        workflow.refreshed(&file_a(b"UU"), merge);
        assert_eq!(workflow.refreshed(&file_a(b"M "), merge).resolved, None);
    }

    #[test]
    fn leaves_a_squash_merge_left_uncommitted_to_the_user() {
        for (commit, offered) in [(false, None), (true, Some(Operation::SquashMerge))] {
            let mut workflow = Workflow::default();
            let squash = RebaseOp::SquashMerge {
                branch: "feature".into(),
                message: String::new(),
                commit,
            };
            workflow.saw(&stopped(squash, Operation::SquashMerge, Vec::new()));
            workflow.refreshed(&file_a(b"UU"), Some(Operation::SquashMerge));
            let refreshed = workflow.refreshed(&file_a(b"M "), Some(Operation::SquashMerge));
            assert_eq!(refreshed.resolved, offered);
        }
    }

    #[test]
    fn ends_a_squash_merge_whose_changes_are_all_discarded() {
        let mut workflow = Workflow::default();
        let squash = Some(Operation::SquashMerge);
        workflow.saw(&Event::Discarded {
            op: DiscardOp::Files {
                discards: poorgit_git::Discards::All,
                files: file_a(b"A "),
                directories: Vec::new(),
            },
            result: Ok(Vec::new()),
        });
        assert!(
            workflow
                .refreshed(&file_a(b"??"), squash)
                .aborts_squash_merge
        );
        assert!(
            !workflow.refreshed(&[], squash).aborts_squash_merge,
            "only on the refresh after a discard"
        );
    }

    #[tokio::test]
    async fn answers_and_cancels_credential_requests() -> Result<()> {
        let dir = repo_with_commits(1)?;
        let (session, mut events) = open(dir.path(), quiet(), FetchTimes::default())?;
        let shared = session.shared.clone();
        let (answered, answers) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            for _ in 0..3 {
                if answered
                    .send(shared.ask_for_credential(Credential::Password))
                    .is_err()
                {
                    return;
                }
            }
        });

        assert!(matches!(
            next(&mut events).await?,
            Event::CredentialRequested(Credential::Password)
        ));
        session.send(Command::AnswerCredential("secret".into()));
        assert_eq!(
            answers.recv_timeout(Duration::from_secs(5))?,
            Some("secret".into())
        );

        // The second request is cancelled when the session is dropped, and the third arrives
        // after it is gone.
        assert!(matches!(
            next(&mut events).await?,
            Event::CredentialRequested(Credential::Password)
        ));
        drop(session);
        for _ in 0..2 {
            assert_eq!(answers.recv_timeout(Duration::from_secs(5))?, None);
        }
        Ok(())
    }

    #[tokio::test]
    async fn syncs_with_a_remote_and_reports_pre_push_hooks() -> Result<()> {
        let upstream = tempfile::tempdir()?;
        git(upstream.path(), &["init", "-q", "--bare", "-b", "main"])?;
        let dir = repo_with_commits(1)?;
        let url = upstream.path().to_string_lossy().into_owned();
        git(dir.path(), &["remote", "add", "origin", &url])?;

        #[cfg(unix)]
        {
            let hook = dir.path().join(".git/hooks/pre-push");
            poorgit_git::test_support::write_executable(&hook, "#!/bin/sh\nexit 0\n")?;
        }

        let (session, mut events) = open(dir.path(), quiet(), FetchTimes::default())?;
        let push = SyncOp::Push {
            branch: "main".into(),
            lease: None,
            target: poorgit_git::PushTarget::New(poorgit_git::NewUpstream {
                remote: "origin".into(),
                branch: "main".into(),
            }),
        };
        session.send(Command::Change(Change::Sync(push.clone())));

        assert!(matches!(next(&mut events).await?, Event::Started("Push")));
        #[cfg(unix)]
        {
            assert!(matches!(next(&mut events).await?, Event::HookStarted));
            assert!(matches!(
                next(&mut events).await?,
                Event::HookFinished { failed: false }
            ));
        }
        match next(&mut events).await? {
            Event::Synced { op, result } => {
                assert_eq!(op, push);
                assert_eq!(result, Ok(()));
            }
            event => anyhow::bail!("{event:?} rather than a sync result"),
        }
        refreshed(&mut events).await?;

        session.send(Command::Change(Change::Sync(SyncOp::Fetch)));
        match made(&mut events).await? {
            Event::Synced { op, result } => {
                assert_eq!(op, SyncOp::Fetch);
                assert_eq!(result, Ok(()));
            }
            event => anyhow::bail!("{event:?} rather than a fetch result"),
        }
        Ok(())
    }

    /// The next `count` events that answer a change.
    async fn answers(events: &mut UnboundedReceiver<Event>, count: usize) -> Result<Vec<Event>> {
        let mut answers = Vec::new();
        while answers.len() < count {
            let event = next(events).await?;
            if event.changed_repository() {
                answers.push(event);
            }
        }
        Ok(answers)
    }

    async fn until_exists(path: &Path) -> Result<()> {
        let exists = async {
            while !path.exists() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        };
        Ok(tokio::time::timeout(Duration::from_secs(60), exists).await?)
    }

    /// A clone, on `main` and with `other` at the same commit, whose remote's `main` has moved on.
    fn behind_its_remote() -> Result<(tempfile::TempDir, tempfile::TempDir)> {
        let remote = repo_with_commits(1)?;
        let dir = tempfile::tempdir()?;
        let url = remote.path().to_string_lossy();
        git(dir.path(), &["clone", "-q", &url, "."])?;
        git(dir.path(), &["branch", "-q", "--no-track", "other"])?;
        let commit = ["commit", "-q", "--allow-empty", "-m", "new"];
        git(remote.path(), &commit)?;
        Ok((remote, dir))
    }

    /// Has fetches in `dir` make the file `fetching`, then wait for `let_go`.
    fn hold_fetches(dir: &Path) -> Result<()> {
        // Stops too once a failing test has removed the repository.
        let slow = "touch fetching; while [ -e fetching -a ! -e go ]; do sleep 0.02; done; git-upload-pack";
        git(dir, &["config", "remote.origin.uploadpack", slow])?;
        Ok(())
    }

    fn let_go(dir: &Path) -> Result<()> {
        Ok(std::fs::write(dir.join("go"), "")?)
    }

    /// A session of `dir` where `fetching` runs until `let_go`.
    async fn open_held(
        dir: &Path,
        fetching: Command,
    ) -> Result<(Session, UnboundedReceiver<Event>)> {
        hold_fetches(dir)?;
        let (session, events) = open(dir, quiet(), FetchTimes::default())?;
        session.send(fetching);
        until_exists(&dir.join("fetching")).await?;
        Ok((session, events))
    }

    fn pull(branch: &str) -> Command {
        Command::Change(Change::Sync(SyncOp::Pull {
            branch: branch.into(),
            upstream: None,
            reconcile: None,
        }))
    }

    fn create_tag(name: &str) -> Command {
        Command::Change(Change::Tag(TagOp::Create {
            name: name.into(),
            at: None,
            message: String::new(),
        }))
    }

    #[tokio::test]
    async fn makes_changes_in_the_order_sent() -> Result<()> {
        let dir = repo_with_commits(1)?;
        let (session, mut events) = open(dir.path(), quiet(), FetchTimes::default())?;
        let names: Vec<_> = (0..40).map(|tag| format!("v{tag}")).collect();
        for name in &names {
            session.send(create_tag(name));
        }
        let made: Vec<_> = answers(&mut events, names.len())
            .await?
            .into_iter()
            .filter_map(|event| match event {
                Event::TagDone {
                    op: TagOp::Create { name, .. },
                    result: Ok(()),
                } => Some(name),
                _ => None,
            })
            .collect();
        assert_eq!(made, names);
        Ok(())
    }

    #[tokio::test]
    async fn tells_which_changes_wait_for_a_pull() -> Result<()> {
        let (_remote, dir) = behind_its_remote()?;
        let (session, mut events) = open_held(dir.path(), pull("main")).await?;
        session.send(create_tag("v1"));
        session.send(Command::Change(Change::StageAll));
        let_go(dir.path())?;

        let mut told = Vec::new();
        loop {
            match next_of_all(&mut events).await? {
                Event::QueueChanged(Unfinished { running, waiting }) => {
                    let actions = |changes: Vec<SentChange>| {
                        let actions: Vec<_> =
                            (changes.iter()).map(|sent| sent.change.action()).collect();
                        actions.join(", ")
                    };
                    told.push(format!("{} | {}", actions(running), actions(waiting)));
                }
                Event::StagedAll(result) => {
                    assert_eq!(result, Ok(()));
                    break;
                }
                _ => {}
            }
        }
        assert_eq!(
            told,
            [
                "Pull | ",
                "Pull | Create lightweight tag",
                "Pull | Create lightweight tag, Stage all files",
                "Create lightweight tag | Stage all files",
                "Stage all files | ",
                " | ",
            ]
        );
        Ok(())
    }

    #[tokio::test]
    async fn says_that_a_change_started_once_those_before_it_are_done() -> Result<()> {
        let (_remote, dir) = behind_its_remote()?;
        let (session, mut events) = open_held(dir.path(), pull("main")).await?;
        session.send(create_tag("v1"));
        let_go(dir.path())?;

        let mut told = Vec::new();
        loop {
            match next(&mut events).await? {
                Event::Started(action) => told.push(action),
                Event::Synced { result, .. } => {
                    assert_eq!(result, Ok(()));
                    told.push("pulled");
                }
                Event::TagDone { result, .. } => {
                    assert_eq!(result, Ok(()));
                    break;
                }
                _ => {}
            }
        }
        assert_eq!(told, ["Pull", "pulled", "Create lightweight tag"]);
        Ok(())
    }

    fn push_to_origin(branch: &str) -> Command {
        Command::Change(Change::Sync(SyncOp::Push {
            branch: branch.into(),
            lease: None,
            target: poorgit_git::PushTarget::New(poorgit_git::NewUpstream {
                remote: "origin".into(),
                branch: branch.into(),
            }),
        }))
    }

    fn commit(summary: &str) -> Command {
        Command::Change(Change::Commit(CommitOp::Commit {
            summary: summary.into(),
            description: String::new(),
            skip_hooks: false,
        }))
    }

    /// What answered or cancelled each change until `count` are, by `Change::name`, those
    /// cancelled together in one.
    async fn outcomes(events: &mut UnboundedReceiver<Event>, count: usize) -> Result<Vec<String>> {
        let mut outcomes = Vec::new();
        let mut seen = 0;
        while seen < count {
            let event = next(events).await?;
            if let Event::Cancelled(Cancelled { after, changes, .. }) = &event {
                seen += changes.len();
                let names: Vec<_> = changes.iter().map(Change::name).collect();
                outcomes.push(format!("{after} cancelled {}", names.join(", ")));
            } else if event.changed_repository() {
                seen += 1;
                let went = if event.is_failure() { "failed" } else { "done" };
                outcomes.push(went.into());
            }
        }
        Ok(outcomes)
    }

    #[tokio::test]
    async fn cancels_the_push_of_a_commit_that_fails_but_not_of_another_branch() -> Result<()> {
        let (remote, dir) = behind_its_remote()?;
        let (session, mut events) = open_held(dir.path(), pull("main")).await?;
        session.send(commit("with nothing staged"));
        session.send(push_to_origin("main"));
        session.send(push_to_origin("other"));
        let_go(dir.path())?;

        assert_eq!(
            outcomes(&mut events, 4).await?,
            [
                "done",
                "failed",
                "Commit \"with nothing staged\" cancelled Push main",
                "done"
            ]
        );
        let pushed = git(remote.path(), &["branch", "--list", "other"])?;
        assert_eq!(pushed.trim(), "other");
        Ok(())
    }

    #[tokio::test]
    async fn commits_nothing_on_the_branch_that_a_checkout_failed_to_leave() -> Result<()> {
        let (_remote, dir) = behind_its_remote()?;
        std::fs::write(dir.path().join("new"), "new\n")?;
        git(dir.path(), &["add", "new"])?;
        let (session, mut events) = open_held(dir.path(), pull("main")).await?;
        session.send(Command::Change(Change::Branch(BranchOp::Create {
            name: "other".into(),
            base: None,
        })));
        session.send(commit("on the other branch"));
        let_go(dir.path())?;

        assert_eq!(
            outcomes(&mut events, 3).await?,
            [
                "done",
                "failed",
                "Create branch other cancelled Commit \"on the other branch\""
            ]
        );
        let subject = git(dir.path(), &["log", "-1", "--format=%s"])?;
        assert_eq!(subject.trim(), "new");
        Ok(())
    }

    /// The ids of the changes that run or wait, once `count` do.
    async fn unfinished(events: &mut UnboundedReceiver<Event>, count: usize) -> Result<Vec<u64>> {
        loop {
            if let Event::QueueChanged(Unfinished { running, waiting }) =
                next_of_all(events).await?
                && running.len() + waiting.len() == count
            {
                return Ok(running.iter().chain(&waiting).map(|sent| sent.id).collect());
            }
        }
    }

    #[tokio::test]
    async fn stops_a_fetch_and_goes_on_to_what_waited() -> Result<()> {
        let (_remote, dir) = behind_its_remote()?;
        let (session, mut events) =
            open_held(dir.path(), Command::Change(Change::Sync(SyncOp::Fetch))).await?;
        session.send(create_tag("v1"));
        let [fetch, _] = unfinished(&mut events, 2).await?[..] else {
            anyhow::bail!("two were sent");
        };
        session.send(Command::Cancel(fetch));

        let done = answers(&mut events, 2).await?;
        assert!(
            matches!(
                done[..],
                [
                    Event::Synced {
                        result: Err(SyncFailure::Stopped),
                        ..
                    },
                    Event::TagDone { result: Ok(()), .. }
                ]
            ),
            "{done:?}"
        );
        Ok(())
    }

    #[tokio::test]
    async fn starts_what_waited_only_for_a_change_cancelled() -> Result<()> {
        let (_remote, dir) = behind_its_remote()?;
        let (session, mut events) =
            open_held(dir.path(), Command::Change(Change::Sync(SyncOp::Fetch))).await?;
        session.send(create_tag("v1"));
        session.send(Command::Change(Change::StageAll));
        let [_, tag, _] = unfinished(&mut events, 3).await?[..] else {
            anyhow::bail!("three were sent");
        };
        session.send(Command::Cancel(tag));

        let tag = "Create lightweight tag v1";
        assert_eq!(
            outcomes(&mut events, 2).await?,
            [format!("{tag} cancelled {tag}"), "done".into()],
            "while the fetch is held"
        );
        let_go(dir.path())?;
        assert_eq!(outcomes(&mut events, 1).await?, ["done"]);
        assert_eq!(git(dir.path(), &["tag"])?, "");
        Ok(())
    }

    /// A repository on `main` with a change to `file` in the way of checking out `other`, and a
    /// session of it where that checkout asks about it, with a commit and a tag waiting.
    async fn asked_about_a_checkout()
    -> Result<(tempfile::TempDir, Session, UnboundedReceiver<Event>, u64)> {
        let (_remote, dir) = behind_its_remote()?;
        let write = |content: &str| std::fs::write(dir.path().join("file"), content);
        write("one\n")?;
        git(dir.path(), &["add", "file"])?;
        git(dir.path(), &["commit", "-qm", "on main"])?;
        git(dir.path(), &["checkout", "-q", "other"])?;
        write("other\n")?;
        git(dir.path(), &["add", "file"])?;
        git(dir.path(), &["commit", "-qm", "on other"])?;
        git(dir.path(), &["checkout", "-q", "main"])?;
        write("changed\n")?;
        std::fs::write(dir.path().join("staged"), "staged\n")?;
        git(dir.path(), &["add", "staged"])?;
        let (session, mut events) =
            open_held(dir.path(), Command::Change(Change::Sync(SyncOp::Fetch))).await?;
        session.send(create_tag("first"));
        session.send(Command::Change(Change::Branch(BranchOp::Checkout(
            "other".into(),
        ))));
        session.send(commit("meant for the other branch"));
        session.send(create_tag("v1"));
        let_go(dir.path())?;
        loop {
            if let Event::Asked { question, event } = next(&mut events).await? {
                assert!(
                    matches!(
                        *event,
                        Event::BranchDone {
                            result: Err(BranchFailure::ChangesInTheWay { .. }),
                            ..
                        }
                    ),
                    "{event:?}"
                );
                return Ok((dir, session, events, question));
            }
        }
    }

    #[tokio::test]
    async fn makes_an_answer_before_what_waited_for_it() -> Result<()> {
        let (dir, session, mut events, question) = asked_about_a_checkout().await?;
        let main = git(dir.path(), &["rev-parse", "main"])?;
        session.send(Command::Answer {
            question,
            change: Some(Change::Branch(BranchOp::Create {
                name: "new".into(),
                base: None,
            })),
        });
        assert_eq!(outcomes(&mut events, 3).await?, ["done", "done", "done"]);
        assert_eq!(head(&dir)?, "new");
        assert_eq!(git(dir.path(), &["rev-parse", "main"])?, main);
        assert_eq!(git(dir.path(), &["tag", "--points-at", "new"])?, "v1\n");
        Ok(())
    }

    #[tokio::test]
    async fn goes_on_once_a_question_is_declined() -> Result<()> {
        let (dir, session, mut events, question) = asked_about_a_checkout().await?;
        let main = git(dir.path(), &["rev-parse", "main"])?;
        session.send(Command::Answer {
            question,
            change: None,
        });
        assert_eq!(
            outcomes(&mut events, 2).await?,
            [
                "Checkout branch other cancelled Commit \"meant for the other branch\"",
                "done"
            ]
        );
        assert_eq!(git(dir.path(), &["rev-parse", "main"])?, main);
        assert_eq!(git(dir.path(), &["tag"])?, "first\nv1\n");
        Ok(())
    }

    #[test]
    fn quits_without_an_answer() -> Result<()> {
        let runtime = tokio::runtime::Runtime::new()?;
        let (dir, session, ..) = runtime.block_on(asked_about_a_checkout())?;
        drop(session);
        drop(runtime);
        assert_eq!(git(dir.path(), &["tag"])?, "first\n");
        Ok(())
    }

    #[tokio::test]
    async fn queues_nothing_sent_in_answer_to_the_last_change() -> Result<()> {
        let dir = repo_with_commits(1)?;
        isolate();
        let (told, mut events) = mpsc::unbounded_channel();
        let repo = Repo::open(dir.path())?;
        let session = Session::open(repo, quiet(), FetchTimes::default(), move |event| {
            let answers = matches!(event, Event::TagDone { .. });
            told.send(event).ok();
            if answers {
                // Long enough for the next change to be sent before this returns.
                std::thread::sleep(Duration::from_millis(100));
            }
        });
        session.send(create_tag("v1"));
        while !matches!(next(&mut events).await?, Event::TagDone { .. }) {}
        session.send(Command::Change(Change::StageAll));
        loop {
            match next_of_all(&mut events).await? {
                Event::QueueChanged(Unfinished { waiting, .. }) if !waiting.is_empty() => {
                    anyhow::bail!("{waiting:?} waits for nothing")
                }
                Event::StagedAll(result) => {
                    assert_eq!(result, Ok(()));
                    return Ok(());
                }
                _ => {}
            }
        }
    }

    #[tokio::test]
    async fn goes_on_to_the_next_change_after_one_that_panics() -> Result<()> {
        let dir = repo_with_commits(1)?;
        let (session, mut events) =
            open_with(dir.path(), quiet(), FetchTimes::default(), |event| {
                if matches!(event, Event::TagDone { .. }) {
                    std::thread::sleep(Duration::from_millis(100));
                    panic!("as the test has it");
                }
            })?;
        session.send(create_tag("v1"));
        session.send(Command::Change(Change::StageAll));
        let done = answers(&mut events, 1).await?;
        assert!(matches!(done[..], [Event::StagedAll(Ok(()))]), "{done:?}");
        Ok(())
    }

    /// The tags made of two sent while everything is being staged, once the session is closed, by
    /// `leave` first.
    fn tags_made_once_left(leave: impl FnOnce(&Session)) -> Result<String> {
        let dir = repo_with_commits(1)?;
        let runtime = tokio::runtime::Runtime::new()?;
        let (started, has_started) = std::sync::mpsc::channel();
        let (session, _events) = runtime.block_on(async {
            let (session, events) =
                open_with(dir.path(), quiet(), FetchTimes::default(), move |event| {
                    if matches!(event, Event::StagedAll(_)) {
                        started.send(()).ok();
                        std::thread::sleep(Duration::from_millis(200));
                    }
                })?;
            session.send(Command::Change(Change::StageAll));
            for name in ["v1", "v2"] {
                session.send(create_tag(name));
            }
            anyhow::Ok((session, events))
        })?;
        has_started.recv_timeout(Duration::from_secs(60))?;
        leave(&session);
        drop(session);
        drop(runtime);
        git(dir.path(), &["tag"])
    }

    #[test]
    fn quits_once_the_changes_sent_are_made() -> Result<()> {
        assert_eq!(tags_made_once_left(|_| {})?, "v1\nv2\n");
        Ok(())
    }

    #[test]
    fn quits_without_the_changes_dropped() -> Result<()> {
        assert_eq!(
            tags_made_once_left(|session| session.send(Command::DropWaiting))?,
            ""
        );
        Ok(())
    }

    #[tokio::test]
    async fn checks_out_only_once_a_pull_is_done() -> Result<()> {
        let (remote, dir) = behind_its_remote()?;
        let before = git(dir.path(), &["rev-parse", "other"])?;
        let (session, mut events) = open_held(dir.path(), pull("main")).await?;
        session.send(Command::Change(Change::Branch(BranchOp::Checkout(
            "other".into(),
        ))));
        // Long enough for a checkout that doesn't wait.
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert_eq!(head(&dir)?, "main");
        let_go(dir.path())?;

        let done = answers(&mut events, 2).await?;
        assert!(
            matches!(
                &done[..],
                [
                    Event::Synced { result: Ok(()), .. },
                    Event::BranchDone { result: Ok(()), .. }
                ]
            ),
            "{done:?}"
        );
        assert_eq!(head(&dir)?, "other");
        assert_eq!(git(dir.path(), &["rev-parse", "other"])?, before);
        assert_eq!(
            git(dir.path(), &["rev-parse", "main"])?,
            git(remote.path(), &["rev-parse", "main"])?
        );
        Ok(())
    }

    #[tokio::test]
    async fn pulls_into_no_branch_but_the_one_asked_for() -> Result<()> {
        let (_remote, dir) = behind_its_remote()?;
        let before = git(dir.path(), &["rev-parse", "other"])?;
        let (session, mut events) = open(dir.path(), quiet(), FetchTimes::default())?;

        session.send(Command::Change(Change::Branch(BranchOp::Checkout(
            "other".into(),
        ))));
        session.send(pull("main"));

        let done = answers(&mut events, 2).await?;
        let Some(Event::Synced { result, .. }) = done.last() else {
            anyhow::bail!("{done:?} rather than a pull last");
        };
        let refused = "Cannot pull 'main', as it is no longer checked out";
        assert_eq!(result, &Err(SyncFailure::Failed(refused.into())));
        assert_eq!(git(dir.path(), &["rev-parse", "other"])?, before);
        Ok(())
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn commits_while_a_push_runs() -> Result<()> {
        let (_remote, dir) = behind_its_remote()?;
        let hook = dir.path().join(".git/hooks/pre-push");
        let slow =
            "#!/bin/sh\ntouch pushing\nwhile [ -e pushing -a ! -e go ]; do sleep 0.02; done\n";
        poorgit_git::test_support::write_executable(&hook, slow)?;
        std::fs::write(dir.path().join("new"), "new\n")?;
        let (session, mut events) = open(dir.path(), quiet(), FetchTimes::default())?;

        session.send(push_to_origin("other"));
        until_exists(&dir.path().join("pushing")).await?;
        session.send(Command::Change(Change::StageAll));
        session.send(commit("meanwhile"));
        let local = answers(&mut events, 2).await?;
        assert!(
            matches!(
                &local[..],
                [
                    Event::StagedAll(Ok(())),
                    Event::Committed { result: Ok(()), .. }
                ]
            ),
            "{local:?}"
        );
        let_go(dir.path())?;
        let pushed = answers(&mut events, 1).await?;
        assert!(
            matches!(&pushed[..], [Event::Synced { result: Ok(()), .. }]),
            "{pushed:?}"
        );
        Ok(())
    }

    #[tokio::test]
    async fn stashes_and_applies_once_what_it_loses_is_accepted() -> Result<()> {
        let dir = repo_with_file("one\n", "one\n")?;
        std::fs::write(dir.path().join("ignored"), "stashed\n")?;
        git(dir.path(), &["add", "ignored"])?;
        let (session, mut events) = open(dir.path(), quiet(), FetchTimes::default())?;

        let push = StashOp::Push {
            kind: poorgit_git::StashKind::Tracked,
            message: "wip".into(),
        };
        session.send(Command::Change(Change::Stash {
            op: push.clone(),
            accepted: Vec::new(),
        }));
        assert!(matches!(
            next(&mut events).await?,
            Event::Started("Stash all changes")
        ));
        assert!(matches!(
            next(&mut events).await?,
            Event::StashDone { op, result: Ok(losses) } if op == push && losses.is_empty()
        ));
        refreshed(&mut events).await?;

        // Recreate the file as ignored so applying the stash would overwrite it.
        std::fs::write(dir.path().join(".git/info/exclude"), "ignored\n")?;
        std::fs::write(dir.path().join("ignored"), "mine\n")?;
        let hash = git(dir.path(), &["rev-parse", "stash@{0}"])?
            .trim()
            .to_owned();
        let apply = StashOp::Apply(hash);
        session.send(Command::Change(Change::Stash {
            op: apply.clone(),
            accepted: Vec::new(),
        }));
        let losses = match next(&mut events).await? {
            Event::StashDone {
                op,
                result: Ok(losses),
            } => {
                assert_eq!(op, apply);
                losses
            }
            event => anyhow::bail!("{event:?} rather than what applying loses"),
        };
        assert_eq!(losses, [DiscardLoss::Ignored(vec!["ignored".into()])]);

        session.send(Command::Change(Change::Stash {
            op: apply.clone(),
            accepted: losses,
        }));
        assert!(matches!(
            next(&mut events).await?,
            Event::Started("Apply stash")
        ));
        assert!(matches!(
            next(&mut events).await?,
            Event::StashDone { op, result: Ok(losses) } if op == apply && losses.is_empty()
        ));
        assert_eq!(
            std::fs::read_to_string(dir.path().join("ignored"))?,
            "stashed\n"
        );
        Ok(())
    }

    #[tokio::test]
    async fn creates_and_deletes_tags() -> Result<()> {
        let dir = repo_with_commits(1)?;
        git(dir.path(), &["config", "tag.gpgSign", "false"])?;
        let (session, mut events) = open(dir.path(), quiet(), FetchTimes::default())?;

        let create = TagOp::Create {
            name: "v1.0".into(),
            at: None,
            message: String::new(),
        };
        session.send(Command::Change(Change::Tag(create.clone())));
        assert!(matches!(
            made(&mut events).await?,
            Event::TagDone { op, result: Ok(()) } if op == create
        ));
        assert_eq!(git(dir.path(), &["tag", "--list"])?, "v1.0\n");
        refreshed(&mut events).await?;

        let delete = TagOp::Delete("v1.0".into());
        session.send(Command::Change(Change::Tag(delete.clone())));
        assert!(matches!(
            made(&mut events).await?,
            Event::TagDone { op, result: Ok(()) } if op == delete
        ));
        assert_eq!(git(dir.path(), &["tag", "--list"])?, "");
        Ok(())
    }

    #[tokio::test]
    async fn adds_edits_and_removes_remotes() -> Result<()> {
        let dir = repo_with_commits(1)?;
        let (session, mut events) = open(dir.path(), quiet(), FetchTimes::default())?;

        let add = RemoteOp::Add {
            name: "origin".into(),
            url: "https://example.com/one.git".into(),
        };
        session.send(Command::Change(Change::Remote(add.clone())));
        assert!(matches!(
            made(&mut events).await?,
            Event::RemoteDone { op, result: Ok(()) } if op == add
        ));
        refreshed(&mut events).await?;
        assert_eq!(
            git(dir.path(), &["remote", "get-url", "origin"])?.trim(),
            "https://example.com/one.git"
        );

        let edit = RemoteOp::Edit {
            name: "origin".into(),
            new_name: "upstream".into(),
            url: "https://example.com/two.git".into(),
        };
        session.send(Command::Change(Change::Remote(edit.clone())));
        assert!(matches!(
            made(&mut events).await?,
            Event::RemoteDone { op, result: Ok(()) } if op == edit
        ));
        refreshed(&mut events).await?;
        assert_eq!(
            git(dir.path(), &["remote", "get-url", "upstream"])?.trim(),
            "https://example.com/two.git"
        );

        let remove = RemoteOp::Remove("upstream".into());
        session.send(Command::Change(Change::Remote(remove.clone())));
        assert!(matches!(
            made(&mut events).await?,
            Event::RemoteDone { op, result: Ok(()) } if op == remove
        ));
        assert_eq!(git(dir.path(), &["remote"])?, "");
        Ok(())
    }

    #[cfg(any(feature = "pull-requests", feature = "reviews"))]
    #[derive(Default)]
    struct FakeForge {
        /// None while offline.
        pull_requests: Option<Vec<poorgit_hosting::pull_request::PullRequest>>,
        reviewable: Vec<poorgit_hosting::pull_request::Reviewable>,
        threads: poorgit_hosting::pull_request::Threads,
        reviewed: Mutex<Vec<poorgit_hosting::pull_request::ReviewRequest>>,
        viewed: Mutex<BTreeMap<String, poorgit_hosting::pull_request::ViewedState>>,
        deleted: Mutex<Vec<String>>,
    }

    #[cfg(any(feature = "pull-requests", feature = "reviews"))]
    impl poorgit_hosting::forge::Forge for FakeForge {
        fn provider(&self) -> poorgit_hosting::Provider {
            poorgit_hosting::Provider::GitHub
        }

        fn no_remotes(&self) -> &'static str {
            "no remotes"
        }

        fn is_signed_in(&self, _host: &str) -> bool {
            true
        }

        fn pull_requests(
            &self,
            _repo: &poorgit_hosting::HostedRepo,
            _branches: &[String],
        ) -> Result<Vec<poorgit_hosting::pull_request::PullRequest>> {
            self.pull_requests.clone().context("offline")
        }

        fn reviewable(
            &self,
            _repo: &poorgit_hosting::HostedRepo,
        ) -> Result<Vec<poorgit_hosting::pull_request::Reviewable>> {
            Ok(self.reviewable.clone())
        }

        fn threads(
            &self,
            _pull_request: &poorgit_hosting::pull_request::Reviewable,
        ) -> Result<poorgit_hosting::pull_request::Threads> {
            Ok(self.threads.clone())
        }

        fn delete_pending_comment(
            &self,
            _pull_request: &poorgit_hosting::pull_request::Reviewable,
            id: &str,
        ) -> Result<()> {
            lock(&self.deleted).push(id.to_owned());
            Ok(())
        }

        fn review(&self, request: &poorgit_hosting::pull_request::ReviewRequest) -> Result<()> {
            lock(&self.reviewed).push(request.clone());
            Ok(())
        }

        fn merges(
            &self,
            _pull_request: &poorgit_hosting::pull_request::Reviewable,
        ) -> Result<poorgit_hosting::pull_request::MergeOffer> {
            Ok(poorgit_hosting::pull_request::MergeOffer::Ways(Vec::new()))
        }

        fn viewed_files(
            &self,
            _pull_request: &poorgit_hosting::pull_request::Reviewable,
        ) -> Result<BTreeMap<String, poorgit_hosting::pull_request::ViewedState>> {
            Ok(lock(&self.viewed).clone())
        }

        fn mark_viewed(
            &self,
            _pull_request: &poorgit_hosting::pull_request::Reviewable,
            paths: &[String],
            viewed: bool,
        ) -> Result<()> {
            use poorgit_hosting::pull_request::ViewedState;
            let state = if viewed {
                ViewedState::Viewed
            } else {
                ViewedState::Unviewed
            };
            lock(&self.viewed).extend(paths.iter().map(|path| (path.clone(), state)));
            Ok(())
        }

        fn image(&self, _repo: &poorgit_hosting::HostedRepo, url: &str) -> Result<Vec<u8>> {
            Ok(url.into())
        }

        fn line_url(
            &self,
            _pull_request: &poorgit_hosting::pull_request::PullRequest,
            _commits: &str,
            _path: &str,
            _line: Option<poorgit_hosting::pull_request::DiffLine>,
        ) -> String {
            String::new()
        }

        fn checks_url(&self, _pull_request: &poorgit_hosting::pull_request::PullRequest) -> String {
            String::new()
        }
    }

    #[cfg(feature = "reviews")]
    fn hosted_remote(name: &str, url: &str) -> Result<poorgit_hosting::forge::HostedRemote> {
        Ok(poorgit_hosting::forge::HostedRemote {
            name: name.into(),
            repo: poorgit_hosting::HostedRepo::of_remote(url, &std::collections::BTreeMap::new())?,
        })
    }

    #[cfg(feature = "pull-requests")]
    #[tokio::test]
    async fn fetches_and_caches_pull_requests_and_sets_the_base_remote() -> Result<()> {
        let dir = repo_with_commits(1)?;
        git(
            dir.path(),
            &["remote", "add", "origin", "git@github.com:me/repo.git"],
        )?;
        git(
            dir.path(),
            &["remote", "add", "other", "git@github.com:them/repo.git"],
        )?;
        let pr = PullRequest {
            head_ref_name: "topic".into(),
            head_owner: "me".into(),
            number: 7,
            title: "Topic".into(),
            state: poorgit_hosting::pull_request::State::Open,
            checks: None,
            url: "https://github.com/me/repo/pull/7".into(),
            provider: poorgit_hosting::Provider::GitHub,
        };
        let forge = Arc::new(FakeForge {
            pull_requests: Some(vec![pr.clone()]),
            ..FakeForge::default()
        });
        let cache = tempfile::tempdir()?;
        let settings = Settings {
            forges: Forges::new(vec![forge]),
            pull_request_cache: Some(Cache::at(cache.path().join("prs.json"))),
            ..quiet()
        };
        git(dir.path(), &["config", "branch.main.remote", "origin"])?;
        git(
            dir.path(),
            &["config", "branch.main.merge", "refs/heads/topic"],
        )?;
        let (session, mut events) = open(dir.path(), settings.clone(), FetchTimes::default())?;

        session.send(Command::Refresh);
        refreshed(&mut events).await?;
        assert!(matches!(
            next(&mut events).await?,
            Event::BaseRemoteNeeded(remotes) if remotes.len() == 2
        ));

        session.send(Command::Change(Change::SetGithubBaseRemote(
            "origin".into(),
        )));
        assert!(matches!(
            made(&mut events).await?,
            Event::GithubBaseRemoteSet(Ok(()))
        ));

        let found: PullRequests = [("main".into(), pr)].into_iter().collect();
        refreshed(&mut events).await?;
        assert!(matches!(
            next(&mut events).await?,
            Event::PullRequestsFound(Ok(told)) if told == found
        ));

        let offline = Settings {
            forges: Forges::new(vec![Arc::new(FakeForge {
                pull_requests: None,
                ..FakeForge::default()
            })]),
            ..settings
        };
        let (session, mut events) = open(dir.path(), offline, FetchTimes::default())?;
        session.send(Command::Refresh);
        refreshed(&mut events).await?;
        assert!(matches!(
            next(&mut events).await?,
            Event::PullRequestsFound(Ok(cached)) if cached == found
        ));
        assert!(matches!(
            next(&mut events).await?,
            Event::PullRequestsFound(Err(error)) if error.contains("offline")
        ));
        Ok(())
    }

    #[cfg(feature = "reviews")]
    #[tokio::test]
    async fn loads_reviews_threads_and_sends_and_deletes_review_comments() -> Result<()> {
        let dir = repo_with_commits(1)?;
        let url = "git@github.com:me/repo.git";
        let origin = hosted_remote("origin", url)?;
        let pr = Reviewable {
            repo: origin.repo.clone(),
            id: "PR_1".into(),
            summary: PullRequest {
                head_ref_name: "topic".into(),
                head_owner: "me".into(),
                number: 7,
                title: "Topic".into(),
                state: poorgit_hosting::pull_request::State::Open,
                checks: None,
                url: "https://github.com/me/repo/pull/7".into(),
                provider: poorgit_hosting::Provider::GitHub,
            },
            author: "me".into(),
            body: String::new(),
            base_ref_name: "main".into(),
            based_on: None,
            stack: None,
            base: "base".into(),
            head: "head".into(),
            conflicts: Some(false),
            auto_merge: false,
            pending: 1,
        };
        let threads = Threads {
            head: "head".into(),
            threads: Vec::new(),
            remarks: Vec::new(),
        };
        let forge = Arc::new(FakeForge {
            pull_requests: Some(Vec::new()),
            reviewable: vec![pr.clone()],
            threads: threads.clone(),
            ..FakeForge::default()
        });
        let settings = Settings {
            forges: Forges::new(vec![forge.clone()]),
            ..quiet()
        };
        let (session, mut events) = open(dir.path(), settings, FetchTimes::default())?;

        session.send(Command::LoadReviews);
        assert!(matches!(
            next(&mut events).await?,
            Event::ReviewsLoaded(Ok(Fetched::NoRemotes))
        ));

        git(dir.path(), &["remote", "add", "origin", url])?;
        session.send(Command::LoadReviews);
        assert!(matches!(
            next(&mut events).await?,
            Event::ReviewsLoaded(Ok(Fetched::Found(loaded)))
                if loaded.remote == "origin" && loaded.pull_requests == [pr.clone()]
        ));

        session.send(Command::LoadReviewThreads(Box::new(pr.clone())));
        assert!(matches!(
            next(&mut events).await?,
            Event::ReviewThreadsLoaded { id, threads: Ok(loaded) }
                if id == "PR_1" && loaded == threads
        ));

        let request = ReviewRequest {
            pull_request: pr.clone(),
            change: poorgit_hosting::pull_request::ReviewChange::Submit {
                verdict: poorgit_hosting::pull_request::Verdict::Approve,
                summary: "LGTM".into(),
            },
        };
        session.send(Command::Review(Box::new(request.clone())));
        assert!(matches!(
            next(&mut events).await?,
            Event::Reviewed { request: sent, result: Ok(()) } if *sent == request
        ));
        assert_eq!(*lock(&forge.reviewed), [request]);

        session.send(Command::LoadMerges(Box::new(pr.clone())));
        assert!(matches!(
            next(&mut events).await?,
            Event::MergesLoaded { pull_request, merges: Ok(MergeOffer::Ways(_)) }
                if *pull_request == pr
        ));

        session.send(Command::MarkViewed {
            pull_request: Box::new(pr.clone()),
            paths: vec!["file1".into()],
            viewed: true,
        });
        assert!(matches!(
            next(&mut events).await?,
            Event::MarkedViewed { id, result: Ok(()) } if id == "PR_1"
        ));
        session.send(Command::LoadViewedFiles(Box::new(pr.clone())));
        assert!(matches!(
            next(&mut events).await?,
            Event::ViewedFilesLoaded { id, viewed: Ok(viewed) }
                if id == "PR_1" && viewed == BTreeMap::from([("file1".into(), ViewedState::Viewed)])
        ));

        session.send(Command::LoadImage {
            repo: pr.repo.clone(),
            url: "https://a.dev/cat".into(),
        });
        assert!(matches!(
            next(&mut events).await?,
            Event::ImageLoaded { url, image: Ok(image) }
                if url == "https://a.dev/cat" && image == url.as_bytes()
        ));

        session.send(Command::DeleteComment {
            pull_request: Box::new(pr),
            id: "C_1".into(),
        });
        assert!(matches!(
            next(&mut events).await?,
            Event::CommentDeleted(Ok(()))
        ));
        assert_eq!(*lock(&forge.deleted), ["C_1"]);
        Ok(())
    }

    #[tokio::test]
    async fn orders_files_by_a_renderer() -> Result<()> {
        let dir = repo_with_commits(1)?;
        let order = |command: &str| {
            let mut settings = quiet();
            settings.git.diff_renderers = vec![config::DiffRenderer {
                file_order_command: command.into(),
                ..config::DiffRenderer::default()
            }];
            open(dir.path(), settings, FetchTimes::default())
        };
        let empty_tree = Repo::open(dir.path())?.empty_tree();
        let (session, mut events) =
            order(r#"echo '{"files": [{"path": "'{{ from }}..{{ to }}'"}]}'"#)?;
        for (from, start) in [(Some("a".to_owned()), "a"), (None, &empty_tree)] {
            session.send(Command::OrderFiles {
                from: from.clone(),
                to: "b".into(),
            });
            let range = format!("{start}..b");
            assert!(matches!(
                next(&mut events).await?,
                Event::FilesOrdered { from: of, to, paths: Ok(paths) }
                    if of == from && to == "b" && paths == [range]
            ));
        }
        let (session, mut events) = order("")?;
        session.send(Command::OrderFiles {
            from: None,
            to: "b".into(),
        });
        assert!(matches!(
            next(&mut events).await?,
            Event::FilesOrdered { paths: Err(error), .. }
                if error == "No diff renderer has a fileOrderCommand"
        ));
        Ok(())
    }

    #[tokio::test]
    async fn orders_uncommitted_files_against_head_or_nothing() -> Result<()> {
        let committed = repo_with_commits(1)?;
        let head = Repo::open(committed.path())?.head_hash()?;
        let unborn = repo_with_commits(0)?;
        let empty_tree = Repo::open(unborn.path())?.empty_tree();
        for (dir, start) in [(&committed, head), (&unborn, empty_tree)] {
            let mut settings = quiet();
            settings.git.diff_renderers = vec![config::DiffRenderer {
                file_order_command:
                    r#"echo '{"files": [{"path": "'{{ from }}{% if to %}..{% endif %}'"}]}'"#.into(),
                ..config::DiffRenderer::default()
            }];
            let (session, mut events) = open(dir.path(), settings, FetchTimes::default())?;
            session.send(Command::OrderUncommittedFiles);
            assert!(matches!(
                next(&mut events).await?,
                Event::UncommittedFilesOrdered(Ok(paths)) if paths == [start]
            ));
        }
        Ok(())
    }

    #[cfg(feature = "reviews")]
    #[tokio::test]
    async fn fetches_a_pull_requests_commits_to_find_their_merge_base() -> Result<()> {
        let remote = repo_with_commits(1)?;
        let base = git(remote.path(), &["rev-parse", "main"])?
            .trim()
            .to_owned();
        let dir = tempfile::tempdir()?;
        let url = remote.path().to_string_lossy();
        git(dir.path(), &["clone", "-q", &url, "."])?;

        git(remote.path(), &["switch", "-q", "-c", "topic"])?;
        std::fs::write(remote.path().join("added"), "")?;
        git(remote.path(), &["add", "added"])?;
        git(remote.path(), &["commit", "-q", "-m", "pr commit"])?;
        let head = git(remote.path(), &["rev-parse", "topic"])?
            .trim()
            .to_owned();
        git(remote.path(), &["switch", "-q", "main"])?;
        git(
            remote.path(),
            &["commit", "-q", "--allow-empty", "-m", "main moved"],
        )?;
        let new_base = git(remote.path(), &["rev-parse", "main"])?
            .trim()
            .to_owned();

        let forge = Arc::new(FakeForge {
            pull_requests: Some(Vec::new()),
            ..FakeForge::default()
        });
        let settings = Settings {
            forges: Forges::new(vec![forge]),
            ..quiet()
        };
        let (session, mut events) = open(dir.path(), settings, FetchTimes::default())?;
        let commits = reviews::Commits {
            remote: "origin".into(),
            base: new_base,
            head,
        };
        session.send(Command::FetchReviewCommits(commits.clone()));
        assert!(matches!(
            next(&mut events).await?,
            Event::ReviewCommitsFetched {
                commits: fetched,
                merge_base: Ok(found),
            } if fetched == commits && found == base
        ));
        session.send(Command::LoadReviewFiles {
            commits: commits.clone(),
            merge_base: base,
        });
        assert!(matches!(
            next(&mut events).await?,
            Event::ReviewFilesLoaded { commits: listed, files: Ok(files) }
                if listed == commits && matches!(&files[..], [file] if file.path == "added" && file.short_status == *b"A ")
        ));
        Ok(())
    }

    #[tokio::test]
    async fn commits_and_requests_terminal_when_needed() -> Result<()> {
        let dir = repo_with_file("one\n", "two\n")?;
        git(dir.path(), &["config", "user.name", "poorgit"])?;
        git(dir.path(), &["config", "user.email", "poorgit@example.com"])?;
        git(dir.path(), &["config", "commit.gpgSign", "false"])?;
        git(dir.path(), &["add", "file1"])?;
        let (session, mut events) = open(dir.path(), quiet(), FetchTimes::default())?;

        let commit = CommitOp::Commit {
            summary: "update file1".into(),
            description: String::new(),
            skip_hooks: false,
        };
        session.send(Command::Change(Change::Commit(commit.clone())));
        assert!(matches!(
            made(&mut events).await?,
            Event::Committed { op, result: Ok(()) } if op == commit
        ));
        refreshed(&mut events).await?;
        assert_eq!(
            git(dir.path(), &["log", "-1", "--format=%s"])?.trim(),
            "update file1"
        );

        session.send(Command::Change(Change::Commit(CommitOp::InEditor)));
        assert!(matches!(
            made(&mut events).await?,
            Event::TerminalRequested(_)
        ));
        session.send(Command::TerminalFinished(Ok(())));
        assert!(matches!(
            next(&mut events).await?,
            Event::Committed {
                op: CommitOp::InEditor,
                result: Ok(()),
            }
        ));
        refreshed(&mut events).await?;

        git(dir.path(), &["config", "tag.gpgSign", "true"])?;
        let lightweight = TagOp::Create {
            name: "light".into(),
            at: None,
            message: String::new(),
        };
        session.send(Command::Change(Change::Tag(lightweight.clone())));
        assert!(matches!(
            made(&mut events).await?,
            Event::TagDone { op, result: Ok(()) } if op == lightweight
        ));
        refreshed(&mut events).await?;

        let tag = TagOp::Create {
            name: "v1".into(),
            at: None,
            message: "notes".into(),
        };
        session.send(Command::Change(Change::Tag(tag.clone())));
        assert!(matches!(
            made(&mut events).await?,
            Event::TerminalRequested(_)
        ));
        session.send(Command::TerminalFinished(Ok(())));
        assert!(matches!(
            next(&mut events).await?,
            Event::TagDone { op, result: Ok(()) } if op == tag
        ));
        refreshed(&mut events).await?;

        git(dir.path(), &["config", "commit.gpgSign", "true"])?;
        let head = git(dir.path(), &["rev-parse", "HEAD"])?.trim().to_owned();
        let reword = RebaseOp::Reword {
            hash: head,
            summary: "reworded".into(),
            description: String::new(),
        };
        session.send(Command::Change(Change::Rebase {
            op: reword.clone(),
            accepted: Vec::new(),
            head: None,
        }));
        assert!(matches!(next(&mut events).await?, Event::Started(_)));
        assert!(matches!(
            next(&mut events).await?,
            Event::TerminalRequested(_)
        ));
        session.send(Command::TerminalFinished(Ok(())));
        assert!(matches!(
            next(&mut events).await?,
            Event::Rebased { op, result: Ok(()) } if op == reword
        ));
        Ok(())
    }

    #[tokio::test]
    async fn compares_a_branch_with_its_main_branch() -> Result<()> {
        let dir = repo_with_commits(1)?;
        let base = git(dir.path(), &["rev-parse", "HEAD"])?.trim().to_owned();
        git(dir.path(), &["checkout", "-q", "-b", "topic"])?;
        std::fs::write(dir.path().join("topic"), "one\ntwo\n")?;
        git(dir.path(), &["add", "topic"])?;
        git(dir.path(), &["commit", "-q", "-m", "topic"])?;
        let tip = git(dir.path(), &["rev-parse", "HEAD"])?.trim().to_owned();
        let (session, mut events) = open(dir.path(), quiet(), FetchTimes::default())?;

        session.send(Command::CompareBranch("topic".into()));
        let Event::BranchCompared {
            branch,
            result: Ok(Some(compared)),
        } = next(&mut events).await?
        else {
            anyhow::bail!("topic compared with main");
        };
        assert_eq!(branch, "topic");
        assert_eq!(
            (
                compared.comparison.merge_base.as_str(),
                compared.comparison.tip.as_str()
            ),
            (base.as_str(), tip.as_str())
        );
        let files: Vec<_> = compared
            .changes
            .files
            .iter()
            .map(|file| &file.path)
            .collect();
        assert_eq!(files, ["topic"]);
        assert_eq!(
            compared.line_counts.get(b"topic".as_bstr()),
            Some(&Some(LineCounts {
                added: 2,
                deleted: 0
            }))
        );

        session.send(Command::CompareBranch("main".into()));
        assert!(matches!(
            next(&mut events).await?,
            Event::BranchCompared { branch, result: Ok(None) } if branch == "main"
        ));
        Ok(())
    }

    #[tokio::test]
    async fn loads_commit_details_builds_patches_and_undoes() -> Result<()> {
        let dir = repo_with_file("one\n", "one\n")?;
        let head = git(dir.path(), &["rev-parse", "HEAD"])?.trim().to_owned();
        let parent = git(dir.path(), &["rev-parse", "HEAD~1"])?.trim().to_owned();
        let (session, mut events) = open(dir.path(), quiet(), FetchTimes::default())?;

        session.send(Command::LoadCommitMessage {
            id: 1,
            hash: head.clone(),
        });
        assert!(matches!(
            next(&mut events).await?,
            Event::CommitMessageLoaded { id: 1, hash, result: Ok(message) }
                if hash == head && message.trim() == "file1"
        ));

        session.send(Command::LoadCommitFiles {
            id: 2,
            hash: head.clone(),
        });
        assert!(matches!(
            next(&mut events).await?,
            Event::CommitFilesLoaded { id: 2, hash, result: Ok(changes) }
                if hash == head && changes.files.iter().any(|file| file.path == "file1")
        ));

        for from in [Some(parent.clone()), None] {
            let diff = CountedDiff {
                range: (from, head.clone()),
                ignore_whitespace: false,
                hides_generated: false,
            };
            session.send(Command::CountLines(diff.clone()));
            assert!(matches!(
                next(&mut events).await?,
                Event::LinesCounted { diff: counted, result: Ok(counts) }
                    if counted == diff && counts.contains_key(b"file1".as_bstr())
            ));
        }

        let mut patch = CustomPatch::new(head.clone(), true);
        patch.set_file("file1", true);
        session.send(Command::BuildPatch(patch));
        assert!(matches!(
            next(&mut events).await?,
            Event::Started("Copy patch to clipboard")
        ));
        assert!(matches!(
            next(&mut events).await?,
            Event::PatchBuilt(Ok(text)) if text.contains("file1")
        ));

        session.send(Command::Change(Change::Undo {
            step: undo::Step::SoftReset(parent.clone()),
            redo: false,
            head: None,
        }));
        assert!(matches!(
            made(&mut events).await?,
            Event::Undone {
                redo: false,
                result: Ok(()),
            }
        ));
        assert_eq!(git(dir.path(), &["rev-parse", "HEAD"])?.trim(), parent);
        Ok(())
    }

    #[tokio::test]
    async fn renders_diffs_probes_renderers_and_finds_agents() -> Result<()> {
        let dir = repo_with_file("1\n2\n3\n4\n5\n", "1\n2\nthree\n4\n5\n")?;
        let settings = Settings {
            #[cfg(feature = "agents")]
            agents: vec![config::AgentCommand {
                name: "custom".into(),
                command: "cat".into(),
            }],
            ..quiet()
        };
        let (session, mut events) = open(dir.path(), settings, FetchTimes::default())?;

        session.send(Command::SetDiffOptions {
            context: 1,
            ignore_whitespace: false,
        });
        let request = DiffRequest {
            path: "file1".into(),
            paths: ["file1".into()].into(),
            source: render::Source::Side(DiffSide::Unstaged),
            renderer: None,
            columns: 80,
            rows: 20,
            context: 1,
            ignore_whitespace: false,
            in_order: false,
            hides_generated: None,
        };
        session.send(Command::Render {
            slot: 0,
            id: 0,
            request: request.clone(),
            rows_wanted: usize::MAX,
        });
        loop {
            if let Event::Rendered {
                slot: 0,
                request: of,
                update,
                ..
            } = next(&mut events).await?
                && of == request
            {
                let update = update.map_err(anyhow::Error::msg)?;
                if update.done {
                    break;
                }
            }
        }
        session.send(Command::StopRender(0));

        session.send(Command::ProbeRenderer(0));
        assert!(matches!(
            next(&mut events).await?,
            Event::RendererProbed {
                renderer: 0,
                speaks: false,
            }
        ));

        #[cfg(feature = "agents")]
        {
            let on = CommentOn::Changes(vec![(
                PaneFile {
                    path: "file1".into(),
                    previous_path: None,
                    side: DiffSide::Unstaged,
                },
                poorgit_diff::FileLines {
                    path: "file1".into(),
                    changes: vec![ChangeLine {
                        line: 3,
                        deleted: false,
                    }],
                    context: Vec::new(),
                },
            )]);
            session.send(Command::WriteComment {
                on,
                text: "note".into(),
            });
            let comment = match next(&mut events).await? {
                Event::CommentWritten(Ok(comment)) => comment,
                event => anyhow::bail!("expected CommentWritten, got {event:?}"),
            };
            assert_eq!(comment.text, "note");

            session.send(Command::FindAgents);
            assert!(matches!(
                next(&mut events).await?,
                Event::AgentsFound(found)
                    if found.in_repository.iter().any(|agent| agent.name == "custom")
            ));
        }
        Ok(())
    }

    /// A request for git's own diff of `path` in `source`, 40 columns wide.
    fn plain_diff(source: render::Source, path: &str) -> DiffRequest {
        DiffRequest {
            path: path.into(),
            paths: [path.into()].into(),
            source,
            renderer: None,
            columns: 40,
            rows: 20,
            context: 3,
            ignore_whitespace: false,
            in_order: false,
            hides_generated: None,
        }
    }

    /// Each row of the diff that `request` asks for, and how many lines it takes on screen.
    async fn rendered(
        session: &Session,
        events: &mut UnboundedReceiver<Event>,
        request: DiffRequest,
    ) -> Result<Vec<(String, usize)>> {
        session.send(Command::Render {
            slot: 0,
            id: 0,
            request: request.clone(),
            rows_wanted: usize::MAX,
        });
        let mut rows = Vec::new();
        loop {
            if let Event::Rendered {
                request: of,
                update,
                ..
            } = next(events).await?
                && of == request
            {
                let update = update.map_err(anyhow::Error::msg)?;
                rows.extend(
                    update
                        .rows
                        .iter()
                        .map(|row| (row.text.clone(), row.height())),
                );
                if update.done {
                    return Ok(rows);
                }
            }
        }
    }

    #[tokio::test]
    async fn renders_a_directorys_untracked_files_with_its_changes() -> Result<()> {
        let dir = repo_with_commits(1)?;
        std::fs::create_dir(dir.path().join("dir"))?;
        std::fs::write(dir.path().join("dir/new"), "untracked line\n")?;
        let (session, mut events) = open(dir.path(), quiet(), FetchTimes::default())?;
        let request = plain_diff(render::Source::Side(DiffSide::Unstaged), "dir");
        let rows = rendered(&session, &mut events, request).await?;
        assert!(
            rows.iter()
                .any(|(text, _)| text.contains("+untracked line")),
            "{rows:?}"
        );
        Ok(())
    }

    #[tokio::test]
    async fn wraps_a_branchs_log_whether_or_not_diffs_wrap() -> Result<()> {
        let long = "word ".repeat(50);
        let dir = repo_with_file("one\n", &long)?;
        git(dir.path(), &["commit", "-q", "--allow-empty", "-m", &long])?;
        let settings = Settings {
            wrap_diffs: false,
            ..quiet()
        };
        let (session, mut events) = open(dir.path(), settings, FetchTimes::default())?;
        let log = render::Source::Log {
            branch: "main".into(),
            header: None,
        };
        let unstaged = render::Source::Side(DiffSide::Unstaged);
        for (source, path, wraps) in [(log, "", true), (unstaged, "file1", false)] {
            let request = plain_diff(source, path);
            let rows = rendered(&session, &mut events, request).await?;
            let wrapped = rows.iter().any(|(_, height)| *height > 1);
            assert_eq!(wrapped, wraps, "{rows:?}");
        }
        Ok(())
    }

    #[tokio::test]
    async fn renders_with_the_context_the_request_asks_for() -> Result<()> {
        let before: String = (1..=9).map(|line| format!("{line}\n")).collect();
        let dir = repo_with_file(&before, &before.replace("5\n", "five\n"))?;
        let (session, mut events) = open(dir.path(), quiet(), FetchTimes::default())?;
        let request = DiffRequest {
            context: 1,
            ..plain_diff(render::Source::Side(DiffSide::Unstaged), "file1")
        };
        let rows = rendered(&session, &mut events, request).await?;
        assert!(
            rows.iter()
                .any(|(text, _)| text.starts_with("@@ -4,3 +4,3 @@")),
            "{rows:?}"
        );
        Ok(())
    }

    /// The files of the diff rendered next, in its order.
    async fn next_diff(events: &mut UnboundedReceiver<Event>) -> Result<Vec<String>> {
        let mut text = String::new();
        loop {
            if let Event::Rendered { update, .. } = next(events).await? {
                let update = update.map_err(anyhow::Error::msg)?;
                text.extend(update.rows.iter().map(|row| format!("{}\n", row.text)));
                if update.done {
                    let files = text.lines().filter_map(|line| line.strip_prefix("+++ b/"));
                    return Ok(files.map(str::to_owned).collect());
                }
            }
        }
    }

    #[tokio::test]
    async fn renders_files_in_order_once_it_is_known() -> Result<()> {
        let dir = repo_with_commits(1)?;
        for name in ["a", "b", "c"] {
            std::fs::write(dir.path().join(name), "new\n")?;
        }
        git(dir.path(), &["add", "."])?;
        git(dir.path(), &["commit", "-qm", "files"])?;
        let head = Repo::open(dir.path())?.head_hash()?;
        let parent = git(dir.path(), &["rev-parse", "HEAD~"])?.trim().to_owned();
        for name in ["a", "b", "c"] {
            std::fs::write(dir.path().join(name), "changed\n")?;
        }
        let open_ordered = |delay: &str| {
            let mut settings = quiet();
            settings.git.diff_renderers = vec![config::DiffRenderer {
                file_order_command: format!(
                    r#"{delay} echo '{{"files": [{{"path": "c"}}, {{"path": "a"}}]}}'"#
                ),
                ..config::DiffRenderer::default()
            }];
            open(dir.path(), settings, FetchTimes::default())
        };
        let render = |source, in_order| Command::Render {
            slot: 0,
            id: 7,
            request: DiffRequest {
                path: BString::default(),
                paths: [].into(),
                source,
                renderer: None,
                columns: 80,
                rows: 20,
                context: 3,
                ignore_whitespace: false,
                in_order,
                hides_generated: None,
            },
            rows_wanted: usize::MAX,
        };
        let commit = render::Source::CommitFile {
            hash: head,
            parent: Some(parent),
        };

        let (session, mut events) = open_ordered("")?;
        session.send(render(commit.clone(), true));
        assert_eq!(next_diff(&mut events).await?, ["c", "a", "b"]);
        session.send(render(commit.clone(), false));
        assert_eq!(next_diff(&mut events).await?, ["a", "b", "c"]);

        let unstaged = render::Source::Side(DiffSide::Unstaged);
        session.send(render(unstaged.clone(), true));
        assert_eq!(
            next_diff(&mut events).await?,
            ["a", "b", "c"],
            "not asked for"
        );
        session.send(Command::OrderUncommittedFiles);
        while !matches!(
            next(&mut events).await?,
            Event::UncommittedFilesOrdered(Ok(_))
        ) {}
        session.send(render(unstaged, true));
        assert_eq!(next_diff(&mut events).await?, ["c", "a", "b"]);

        let (session, mut events) = open_ordered("sleep 1;")?;
        session.send(render(commit.clone(), true));
        assert_eq!(next_diff(&mut events).await?, ["a", "b", "c"], "goes ahead");
        assert!(matches!(
            next(&mut events).await?,
            Event::OrderReady { slot: 0, id: 7 }
        ));
        session.send(render(commit.clone(), true));
        assert_eq!(next_diff(&mut events).await?, ["c", "a", "b"]);

        let (session, mut events) = open_ordered("echo broken >&2; exit 1;")?;
        session.send(render(commit, true));
        assert!(matches!(
            next(&mut events).await?,
            Event::RenderNotice(error) if error == "The fileOrderCommand failed: broken"
        ));
        assert_eq!(next_diff(&mut events).await?, ["a", "b", "c"]);
        Ok(())
    }

    #[tokio::test]
    async fn leaves_generated_files_out_of_a_diff_between_commits() -> Result<()> {
        let dir = repo_with_commits(1)?;
        std::fs::create_dir(dir.path().join("made"))?;
        for name in ["a.rs", "made/b\u{1b}c", "Cargo.lock"] {
            std::fs::write(dir.path().join(name), "new line\n")?;
        }
        std::fs::write(
            dir.path().join(".gitattributes"),
            "made/** linguist-generated\n",
        )?;
        git(dir.path(), &["add", "."])?;
        git(dir.path(), &["commit", "-qm", "files"])?;
        let (session, mut events) = open(dir.path(), quiet(), FetchTimes::default())?;
        let last = Repo::open(dir.path())?.head_hash()?;
        let parent = git(dir.path(), &["rev-parse", "HEAD~"])?.trim().to_owned();
        let whole = |parent| render::Source::CommitRange {
            first: last.clone(),
            parent,
            last: last.clone(),
        };
        let file = render::Source::CommitFile {
            hash: last.clone(),
            parent: Some(parent.clone()),
        };
        for hides_generated in [false, true] {
            session.send(Command::CountLines(CountedDiff {
                range: (Some(parent.clone()), last.clone()),
                ignore_whitespace: false,
                hides_generated,
            }));
            let Event::LinesCounted { result, .. } = next(&mut events).await? else {
                anyhow::bail!("the lines weren't counted");
            };
            let counts = result.map_err(anyhow::Error::msg)?;
            assert!(counts.contains_key(b"a.rs".as_bstr()));
            assert_eq!(
                counts.contains_key(b"Cargo.lock".as_bstr()),
                !hides_generated
            );
        }
        let mut diff = async |source, paths: &[&str], hides: bool| -> Result<String> {
            session.send(Command::Render {
                slot: 0,
                id: 0,
                request: DiffRequest {
                    path: BString::default(),
                    paths: paths.iter().map(|path| (*path).into()).collect(),
                    source,
                    renderer: None,
                    columns: 80,
                    rows: 20,
                    context: 3,
                    ignore_whitespace: false,
                    in_order: false,
                    hides_generated: hides.then(|| "press x".to_owned()),
                },
                rows_wanted: usize::MAX,
            });
            let mut rows = Vec::new();
            loop {
                if let Event::Rendered { update, .. } = next(&mut events).await? {
                    let update = update.map_err(anyhow::Error::msg)?;
                    rows.truncate(update.from);
                    rows.extend(update.rows.into_iter().map(|row| row.text));
                    if update.done {
                        return Ok(rows.join("\n"));
                    }
                }
            }
        };

        for parent in [Some(parent), None] {
            let text = diff(whole(parent), &[], true).await?;
            assert!(
                text.starts_with(
                    "Generated files not shown (press x):\n  Cargo.lock  +1 -0\n  made/b\u{fffd}c  +1 -0\n"
                ),
                "{text}"
            );
            assert!(text.contains(" a.rs "), "the stat: {text}");
            assert!(text.contains("+++ b/a.rs"), "{text}");
            assert!(!text.contains("+++ b/Cargo.lock"), "{text}");
            assert!(!text.contains("+++ b/made"), "{text}");
        }
        let text = diff(file.clone(), &["Cargo.lock"], true).await?;
        assert_eq!(
            text.trim_end(),
            "Generated files not shown (press x):\n  Cargo.lock  +1 -0"
        );
        let text = diff(file.clone(), &["Cargo.lock"], false).await?;
        assert!(text.contains("+new line"), "{text}");
        let text = diff(file, &["a.rs"], true).await?;
        assert!(text.starts_with("diff --git"), "{text}");
        Ok(())
    }

    #[tokio::test]
    async fn dropping_the_session_stops_a_paused_render() -> Result<()> {
        let old: String = (1..=500).map(|line| format!("{line}\n")).collect();
        let new: String = (1..=500).map(|line| format!("line {line}\n")).collect();
        let dir = repo_with_file(&old, &new)?;
        let (session, mut events) = open(dir.path(), quiet(), FetchTimes::default())?;
        session.send(Command::Render {
            slot: 0,
            id: 0,
            request: DiffRequest {
                path: "file1".into(),
                paths: ["file1".into()].into(),
                source: render::Source::Side(DiffSide::Unstaged),
                renderer: None,
                columns: 80,
                rows: 20,
                context: 3,
                ignore_whitespace: false,
                in_order: false,
                hides_generated: None,
            },
            rows_wanted: 1,
        });
        match next(&mut events).await? {
            Event::Rendered {
                update: Ok(update), ..
            } => assert!(!update.done, "the render should wait for more rows"),
            event => anyhow::bail!("{event:?} rather than a render"),
        }

        let shared = Arc::downgrade(&session.shared);
        drop(session);

        let deadline = Instant::now() + Duration::from_secs(10);
        while shared.strong_count() > 0 {
            anyhow::ensure!(
                Instant::now() < deadline,
                "the paused render kept the session"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        Ok(())
    }

    #[tokio::test]
    async fn reports_capabilities_and_enforces_runtime_switches() -> Result<()> {
        let dir = repo_with_file("1\n", "2\n")?;
        let disabled = config::Features {
            pull_requests: false,
            reviews: false,
            agents: false,
            consumers: false,
        };
        let settings = Settings {
            features: disabled,
            ..quiet()
        };
        let (session, mut events) = open(dir.path(), settings, FetchTimes::default())?;
        assert_eq!(session.capabilities(), Capabilities::default());

        #[cfg(feature = "reviews")]
        {
            session.send(Command::LoadReviews);
            assert!(matches!(
                next(&mut events).await?,
                Event::ReviewsLoaded(Err(error)) if error.contains("disabled")
            ));
        }
        #[cfg(feature = "consumers")]
        {
            let request = ConsumersRequest {
                renderer: 0,
                entity: "e".into(),
                path: "file1".into(),
                depth: 1,
            };
            session.send(Command::FindConsumers(request.clone()));
            assert!(matches!(
                next(&mut events).await?,
                Event::ConsumersFound {
                    request: got,
                    report: Err(error),
                } if got == request && error.contains("disabled")
            ));
        }
        #[cfg(feature = "agents")]
        {
            session.send(Command::WriteComment {
                on: CommentOn::Changes(Vec::new()),
                text: "hi".into(),
            });
            assert!(matches!(
                next(&mut events).await?,
                Event::CommentWritten(Err(error)) if error.contains("disabled")
            ));
        }
        let _ = &mut events;
        Ok(())
    }

    #[tokio::test]
    async fn send_works_from_a_thread_without_a_tokio_runtime() -> Result<()> {
        let dir = repo_with_commits(1)?;
        let (session, mut events) = open(dir.path(), quiet(), FetchTimes::default())?;
        let sent = std::thread::spawn(move || {
            session.send(Command::Refresh);
            session
        })
        .join()
        .map_err(|_| anyhow::anyhow!("thread panicked while calling Session::send"))?;
        assert!(matches!(next(&mut events).await?, Event::Refreshed(Ok(_))));
        drop(sent);
        Ok(())
    }
}
