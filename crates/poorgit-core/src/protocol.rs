//! What a session and its frontend say to each other: commands one way, events the other.

pub(crate) mod change_names;

use std::collections::BTreeMap;
#[cfg(feature = "reviews")]
use std::collections::BTreeSet;
#[cfg(feature = "reviews")]
use std::path::PathBuf;

#[cfg(feature = "agents")]
use poorgit_agents::{Agent, Agents, Comment, Delivery};
use poorgit_config as config;
use poorgit_git::bstr::BString;
use poorgit_git::command_log::Logged;
use poorgit_git::{
    Bisect, CommitChanges, Credential, DiscardLoss, File, FixupBase, GitCommand, IgnoreIn,
    LineCounts, LogFilter, MergeStrategy, Resolution, Stop, undo,
};
#[cfg(feature = "reviews")]
use poorgit_hosting::HostedRepo;
#[cfg(feature = "reviews")]
use poorgit_hosting::forge::Fetched;
#[cfg(any(feature = "pull-requests", feature = "reviews"))]
use poorgit_hosting::forge::HostedRemote;
#[cfg(feature = "reviews")]
use poorgit_hosting::pull_request::{
    MergeOffer, ReviewRequest, Reviewable, StackLink, Threads, ViewedState,
};
use poorgit_renderer::Update;
#[cfg(feature = "consumers")]
use poorgit_renderer::{Consumers, ConsumersRequest};

use crate::bisect::BisectOp;
use crate::branches::{BranchComparison, BranchFailure, BranchOp, Checkout, CommitsOf};
use crate::commits::CommitOp;
use crate::copying::TextToCopy;
#[cfg(feature = "agents")]
use crate::diff_selection::DiffSelection;
#[cfg(feature = "reviews")]
use crate::files::DiffRange;
#[cfg(feature = "pull-requests")]
use crate::pull_requests::PullRequests;
use crate::queue::Unfinished;
use crate::rebase::{MergePlan, RebaseFailure, RebaseOp};
use crate::render::{CountedDiff, DiffRequest, DiffSettings, FileLineCounts};
#[cfg(feature = "reviews")]
use crate::review::FetchedCommits;
#[cfg(feature = "reviews")]
use crate::reviews;
use crate::staging::{DiscardOp, EntityStaging, LossFailure, SelectedLines};
use crate::stash::StashOp;
use crate::submodules::SubmoduleOp;
use crate::sync::{RemoteOp, SyncFailure, SyncOp, TagOp};
use crate::{GraphedCommits, Snapshot};

/// What a frontend asks of its session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Command {
    /// Reads the repository's state again, answered by `Event::Refreshed`.
    Refresh,
    /// As `Refresh`, and fetches the branches' pull requests again, which is otherwise done only
    /// when something may have changed them. Every diff of the working tree then has another
    /// `DiffRequest::version`, as one can also depend on what isn't looked at for that, such as
    /// git's config.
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
    /// Reads the first `limit` commits that `filter` leaves of those a refresh reads, answered by
    /// `Event::FilteredCommitsLoaded`. A refresh goes on reading them all.
    LoadFilteredCommits {
        filter: LogFilter,
        limit: Option<usize>,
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
    /// Finds the base branch of `branch`, the checked-out one, for its commits to be moved off,
    /// answered by `Event::MoveCommitsPlanned`.
    PlanMoveCommits(String),
    /// Finds the files with unstaged changes to stage before continuing from this stop, answered by
    /// `Event::UnstagedFound`.
    FindUnstaged(Stop),
    /// Reads the conflicted file at this path relative to the working tree, answered by
    /// `Event::ConflictsLoaded`.
    LoadConflicts(String),
    /// Delivers the answer to the latest `Event::CredentialRequested`.
    AnswerCredential(String),
    /// Asks the pull-request reviews subsystem to load, fetch, or update a review.
    #[cfg(feature = "reviews")]
    Review(ReviewCommand),
    /// Updates the settings used for diffs and patches, and for which files count as renamed. If
    /// that changes, it is answered by `Event::Refreshed`.
    SetDiffSettings(DiffSettings),
    /// Lists commits as this says from now on, answered by `Event::Refreshed`.
    SetLog(config::Log),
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
        /// The commit they are changed from, or none for its first parent.
        since: Option<String>,
    },
    /// Finds the commit that this names, answered by `Event::CommitNamed`.
    FindCommit(String),
    /// Counts the lines commit `hash` changes in each of its files, answered by
    /// `Event::CommitLineCountsLoaded`.
    LoadCommitLineCounts(String),
    /// Counts the lines that a diff between commits changes in each of its files, answered by
    /// `Event::LinesCounted`.
    CountLines(CountedDiff),
    /// Compares local branch `name` with the main branch it came from, answered by
    /// `Event::BranchCompared`.
    CompareBranch(String),
    /// Reads a text to copy to the clipboard, answered by `Event::TextRead` after
    /// `Event::Started`.
    ReadText(TextToCopy),
    /// Finds the commit of the checked-out branch that the uncommitted changes belong to, answered
    /// by `Event::FixupBaseFound`.
    FindFixupBase,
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
    /// Asks the coding-agents subsystem to build, find, or send a comment.
    #[cfg(feature = "agents")]
    Agent(AgentCommand),
}

/// Commands for the pull-request reviews subsystem.
#[cfg(feature = "reviews")]
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReviewCommand {
    /// Lists the open pull requests into the base remote's repository, answered by
    /// `ReviewEvent::ReviewsLoaded`.
    LoadReviews,
    /// Finds the remotes whose repositories pull requests can go into, for `Change::SetBaseRemote` to
    /// choose from, answered by `ReviewEvent::BaseRemotesFound`.
    FindBaseRemotes,
    /// Fetches the commits of a pull request to find their merge base and list them, asking for credentials
    /// with `Event::CredentialRequested` if needed, answered by `ReviewEvent::ReviewCommitsFetched`.
    /// If they aren't here yet, `base_tip` comes with them, which saves `LoadReviewConflicts` a
    /// fetch of its own.
    FetchReviewCommits {
        commits: reviews::Commits,
        base_tip: Option<String>,
    },
    /// Finds the files that conflict in merging a pull request, whose `Review::tips` these are,
    /// fetching them as `FetchReviewCommits` does, answered by `ReviewEvent::ReviewConflictsLoaded`.
    LoadReviewConflicts(reviews::Commits),
    /// Reads the threads and remarks on a pull request, answered by `ReviewEvent::ReviewThreadsLoaded`.
    LoadReviewThreads(Box<Reviewable>),
    /// Deletes comment `id` of the pending review of `pull_request`, answered by
    /// `ReviewEvent::CommentDeleted`.
    DeleteComment {
        pull_request: Box<Reviewable>,
        id: String,
    },
    /// Reads what can be done about merging a pull request, answered by `ReviewEvent::MergesLoaded`.
    LoadMerges(Box<Reviewable>),
    /// Reads how to put a pull request in a stack with those that it builds on, answered by
    /// `ReviewEvent::StackLinkLoaded`. `likely_below` has the ids of those that it seems to, which
    /// are asked about in the same request. Any others take one each.
    LoadStackLink {
        pull_request: Box<Reviewable>,
        likely_below: Vec<String>,
    },
    /// Sends a comment, reply, review or merge to its forge, answered by `ReviewEvent::Reviewed`.
    Submit(Box<ReviewRequest>),
    /// Lists the files that a pull request changes in `range`, from its merge base or what
    /// `FindReviewStart` found to its head, once `FetchReviewCommits` has fetched its commits,
    /// answered by `ReviewEvent::ReviewFilesLoaded`.
    LoadReviewFiles { range: DiffRange },
    /// Finds where the diff of pull request `id` starts for it to show only the changes since its
    /// head was the commit `since`, once `FetchReviewCommits` has fetched `commits`, answered by `ReviewEvent::ReviewStartFound`.
    FindReviewStart {
        id: String,
        commits: reviews::Commits,
        merge_base: String,
        since: String,
    },
    /// Reads which files of a pull request the user has viewed, answered by
    /// `ReviewEvent::ViewedFilesLoaded`.
    LoadViewedFiles(Box<Reviewable>),
    /// Loads the image at `url` in the text of a pull request into `repo`, answered by
    /// `ReviewEvent::ImageLoaded`.
    LoadImage { repo: HostedRepo, url: String },
    /// Downloads the video at `url` in the text of a pull request into `repo`, answered by
    /// `ReviewEvent::VideoLoaded`.
    LoadVideo { repo: HostedRepo, url: String },
    /// Marks files of a pull request as viewed, or as not `viewed`, after a moment for others to
    /// be sent with them, answered by `ReviewEvent::MarkedViewed`.
    MarkViewed {
        pull_request: Box<Reviewable>,
        paths: Vec<String>,
        viewed: bool,
    },
}

/// Commands for the coding-agents subsystem.
#[cfg(feature = "agents")]
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AgentCommand {
    /// Builds a comment with the excerpted diff lines it is on, answered by
    /// `AgentEvent::CommentWritten`.
    WriteComment { on: DiffSelection, text: String },
    /// Finds the coding agents that could be sent a comment, answered by `AgentEvent::AgentsFound`.
    FindAgents,
    /// Sends `comment` to `agent`, answered by `AgentEvent::CommentSent`.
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
    /// Has git ignore the file or directory at `path`, taking it out of the index first if
    /// `untrack`, answered by `Event::FileWritten`.
    Ignore {
        path: BString,
        untrack: bool,
        ignore_in: IgnoreIn,
    },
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
    /// Takes a step of a bisect, answered by `Event::Bisected`.
    Bisect(BisectOp),
    /// Creates or deletes a tag, answered by `Event::TagDone`.
    Tag(TagOp),
    /// Adds, updates or edits submodules, asking for credentials with `Event::CredentialRequested`,
    /// answered by `Event::SubmoduleDone`.
    Submodule(SubmoduleOp),
    /// Adds, edits or removes a remote, answered by `Event::RemoteDone`.
    Remote(RemoteOp),
    /// Makes this remote's repository the one pull requests go into, as `gh repo set-default`,
    /// answered by `Event::BaseRemoteSet`.
    #[cfg(any(feature = "pull-requests", feature = "reviews"))]
    SetBaseRemote(String),
    /// Commits, amends `HEAD` or runs `git mergetool`, asking for the terminal
    /// with `Event::TerminalRequested` when needed and reporting `pre-commit` hooks with
    /// `Event::HookStarted` and `Event::HookFinished`, answered by `Event::Committed`.
    Commit(CommitOp),
    /// Takes an undo or redo `step`, answered by `Event::Undone`. It fails if `HEAD` has moved
    /// from the commit `head`, if any, that it was planned on.
    Undo {
        step: undo::Step,
        direction: UndoDirection,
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
            Self::Ignore { ignore_in, .. } => match ignore_in {
                IgnoreIn::Gitignore => "Ignore file",
                IgnoreIn::Exclude => "Exclude file",
            },
            Self::Discard { op, .. } => op.action(),
            Self::Checkout(Checkout { op, .. }) => op.action(),
            Self::Branch(op) => match op {
                BranchOp::Checkout(op) => op.action(),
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
            Self::Bisect(op) => op.action(),
            Self::Submodule(op) => op.action(),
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
            Self::SetBaseRemote(_) => "Select base repository for pull requests",
            Self::Commit(op) => match op {
                CommitOp::Commit { .. } | CommitOp::InEditor { .. } => "Commit",
                CommitOp::Amend => "Amend commit",
                CommitOp::MergeTool => "Open merge tool",
            },
            Self::Undo {
                direction: UndoDirection::Undo,
                ..
            } => "Undo",
            Self::Undo {
                direction: UndoDirection::Redo,
                ..
            } => "Redo",
        }
    }

    /// Whether `Command::Cancel` can stop it once it is running.
    pub fn can_be_stopped(&self) -> bool {
        matches!(self, Self::Sync(op) if op.can_be_stopped())
    }

    /// Whether `Event::Started` says at once that it is being made.
    pub(crate) fn starts_at_once(&self) -> bool {
        !matches!(
            self,
            // These say so themselves once they go ahead, as they may not.
            Self::ToggleStaged(_) | Self::Discard { .. } | Self::Rebase { .. } | Self::Stash { .. }
        )
    }
}

/// Whether a `Change::Undo` undoes or redoes its step.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UndoDirection {
    Undo,
    Redo,
}

impl UndoDirection {
    pub fn is_redo(self) -> bool {
        self == Self::Redo
    }
}

/// Why queued changes were cancelled.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CancelReason {
    ByUser,
    AfterFailure,
}

/// Changes that will not be made, as one before them failed, was declined or was cancelled.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cancelled {
    /// The one that failed, by `Change::name`, or that the user cancelled.
    pub after: String,
    /// Why they were cancelled. `ByUser` makes the cancelled change the first of `changes`.
    pub reason: CancelReason,
    pub changes: Vec<Change>,
}

impl Cancelled {
    /// What to tell the user, unless they know, having cancelled only the one.
    pub fn message(&self) -> Option<String> {
        let by_user = self.reason == CancelReason::ByUser;
        let others = self.changes.get(usize::from(by_user)..)?;
        if others.is_empty() {
            return None;
        }
        let (what, too) = if by_user {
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

/// How a session tells its frontend something, from whichever thread it happens on.
pub(crate) type OnEvent = dyn Fn(Event) + Send + Sync;

/// What a session tells its frontend.
#[derive(Debug)]
pub enum Event {
    /// The repository's state, or why it couldn't be read.
    Refreshed(Result<Box<Snapshot>, String>),
    /// Every conflict that an operation stopped for here at the frontend's asking is resolved, which
    /// a refresh says after `Refreshed`, for the frontend to offer to continue it, as lazygit does.
    /// A squash merge left uncommitted isn't offered: the user asked for its changes alone.
    ConflictsResolved(Stop),
    /// The changes stashed around moving a custom patch won't be put back, as it stopped for
    /// conflicts and its rebase has ended since. They are in the stash entry with this message.
    LeftStashed(String),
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
    /// What goes in the session's command log: a git command that changes something, as it starts,
    /// what it prints, or an error that stops nothing. Told while the repository is locked, and
    /// from whichever thread runs the command.
    CommandLogged(Logged),
    /// A change is being made, by `Change::action`, or a text copied, before the git commands
    /// that do so. One that would lose something says so only once it goes ahead.
    Started(&'static str),
    /// Staging finished with the warnings it gave, or why it failed.
    Staged(Result<Vec<String>, String>),
    /// A fetch on the session's timer succeeded, so the network is there for a frontend to load again
    /// what it shows of a hosting service. The refresh for it follows.
    FetchedInBackground,
    /// Everything was staged, or why it couldn't be.
    StagedAll(Result<(), String>),
    /// `op` was done, or it wasn't because it would lose what it gives, which the frontend may
    /// send again as accepted; or why it failed.
    Discarded {
        op: DiscardOp,
        result: Result<(), LossFailure>,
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
    /// The commits a `Command::LoadFilteredCommits` asked for, or why they couldn't be read.
    FilteredCommitsLoaded {
        filter: LogFilter,
        limit: Option<usize>,
        result: Result<GraphedCommits, String>,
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
    /// The base branch of the checked-out `branch`, by its full ref name, if any, for its commits
    /// to be moved to a new branch.
    MoveCommitsPlanned {
        branch: String,
        base_branch: Result<Option<String>, String>,
    },
    /// The files with unstaged changes to stage before continuing from `stop`, or why they
    /// couldn't be found.
    UnstagedFound {
        stop: Stop,
        result: Result<Vec<BString>, String>,
    },
    /// The content of the conflicted file at `path`, or why it couldn't be read.
    ConflictsLoaded {
        path: String,
        result: Result<String, String>,
    },
    /// A `Change::WriteFile` or `Change::Ignore` finished, or why it couldn't be written.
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
        result: Result<(), LossFailure>,
    },
    /// A `Change::Bisect` finished, leaving this bisect under way if any, or why it failed.
    Bisected {
        op: BisectOp,
        result: Result<Option<Bisect>, String>,
    },
    /// A `Change::Tag` finished, or why it failed.
    TagDone {
        op: TagOp,
        result: Result<(), String>,
    },
    /// A `Change::Submodule` finished, or why it failed.
    SubmoduleDone {
        op: SubmoduleOp,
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
    /// The branches' pull requests can't be found until `Change::SetBaseRemote` says which of
    /// these remotes they go into. Told once a session.
    #[cfg(feature = "pull-requests")]
    BaseRemoteNeeded(Vec<HostedRemote>),
    /// An answer from the pull-request reviews subsystem.
    #[cfg(feature = "reviews")]
    Review(ReviewEvent),
    /// The remote pull requests go into was chosen, or why it couldn't be.
    #[cfg(any(feature = "pull-requests", feature = "reviews"))]
    BaseRemoteSet(Result<(), String>),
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
        direction: UndoDirection,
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
    /// The hash of the commit that `name` names, or why there is none.
    CommitNamed {
        name: String,
        result: Result<String, String>,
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
    /// The text of a `Command::ReadText`, with `TextToCopy::what` it is, or why it couldn't be
    /// read.
    TextRead {
        what: &'static str,
        result: Result<String, String>,
    },
    /// The commit that the uncommitted changes belong to, or why there isn't one.
    FixupBaseFound(Result<FixupBase, String>),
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
    /// An answer from the coding-agents subsystem.
    #[cfg(feature = "agents")]
    Agent(AgentEvent),
}

/// Events from the pull-request reviews subsystem.
#[cfg(feature = "reviews")]
#[derive(Debug)]
pub enum ReviewEvent {
    /// The open pull requests to review as an earlier run left them, to show until the
    /// `ReviewsLoaded` that follows. Told at most once a session.
    ReviewsCached(reviews::Loaded),
    /// The open pull requests to review, or why they couldn't be loaded.
    ReviewsLoaded(Result<Fetched<reviews::Loaded>, String>),
    /// The remotes whose repositories pull requests can go into, or why there are none.
    BaseRemotesFound(Result<Vec<HostedRemote>, String>),
    /// What was found in fetching a pull request's commits, or why they couldn't be.
    ReviewCommitsFetched {
        commits: reviews::Commits,
        fetched: Result<FetchedCommits, String>,
    },
    /// The files that conflict in merging a pull request between `tips`, or why they couldn't be
    /// found.
    ReviewConflictsLoaded {
        tips: reviews::Commits,
        files: Result<BTreeSet<BString>, String>,
    },
    /// The threads and remarks on pull request `id`, or why they couldn't be loaded.
    ReviewThreadsLoaded {
        id: String,
        threads: Result<Threads, String>,
    },
    /// The files that a pull request changes in `range`, or why they couldn't be listed.
    ReviewFilesLoaded {
        range: DiffRange,
        files: Result<Vec<File>, String>,
    },
    /// The commit that the diff of pull request `id` starts from for it to show only the changes
    /// since the commit `since`, or why that couldn't be found.
    ReviewStartFound {
        id: String,
        commits: reviews::Commits,
        since: String,
        start: Result<String, String>,
    },
    /// Which files of pull request `id` the user has viewed, by path, or why that couldn't be
    /// read.
    ViewedFilesLoaded {
        id: String,
        viewed: Result<BTreeMap<String, ViewedState>, String>,
    },
    /// The file of the image at `url`, or why it couldn't be loaded.
    ImageLoaded {
        url: String,
        image: Result<Vec<u8>, String>,
    },
    /// Where the video at `url` was saved, until the session closes, or why it couldn't be.
    VideoLoaded {
        url: String,
        video: Result<PathBuf, String>,
    },
    /// Files of pull request `id` were marked, or why they couldn't be, which answers as many
    /// `ReviewCommand::MarkViewed` as `marks`.
    MarkedViewed {
        id: String,
        marks: usize,
        result: Result<(), String>,
    },
    /// A comment of the pending review of pull request `id` was deleted, or why it couldn't be.
    CommentDeleted {
        id: String,
        result: Result<(), String>,
    },
    /// What can be done about merging `pull_request`, or why it can't be merged as it is.
    MergesLoaded {
        pull_request: Box<Reviewable>,
        merges: Result<MergeOffer, String>,
    },
    /// How to put `pull_request` in a stack, or why it can't be in one.
    StackLinkLoaded {
        pull_request: Box<Reviewable>,
        link: Result<StackLink, String>,
    },
    /// `request` was sent to its forge, or why it couldn't be.
    Reviewed {
        request: Box<ReviewRequest>,
        result: Result<(), String>,
    },
}

/// Events from the coding-agents subsystem.
#[cfg(feature = "agents")]
#[derive(Debug)]
pub enum AgentEvent {
    /// A diff comment was built, or why it couldn't be.
    CommentWritten(Result<Comment, String>),
    AgentsFound(Agents),
    /// `comment` was sent to agent `to`, or why it couldn't be.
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
    pub(crate) fn changed_repository(&self) -> bool {
        match self {
            Self::Staged(_)
            | Self::StagedAll(_)
            | Self::BranchDone { .. }
            | Self::WorktreeAdded { .. }
            | Self::FileWritten(_)
            | Self::ConflictResolved(_)
            | Self::Synced { .. }
            | Self::Bisected { .. }
            | Self::TagDone { .. }
            | Self::SubmoduleDone { .. }
            | Self::RemoteDone { .. }
            | Self::Committed { .. }
            | Self::Undone { .. } => true,
            #[cfg(any(feature = "pull-requests", feature = "reviews"))]
            Self::BaseRemoteSet(_) => true,
            Self::Discarded { .. } | Self::StashDone { .. } | Self::Rebased { .. } => {
                !self.is_question()
            }
            _ => false,
        }
    }

    /// Whether it says that a change stopped for the user to say how to go ahead, if at all.
    pub(crate) fn is_question(&self) -> bool {
        match self {
            Self::Discarded { result, .. } | Self::StashDone { result, .. } => {
                matches!(result, Err(failure) if failure.is_question())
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
    pub(crate) fn is_failure(&self) -> bool {
        match self {
            Self::Staged(result) => result.is_err(),
            Self::StagedAll(result)
            | Self::FileWritten(result)
            | Self::ConflictResolved(result)
            | Self::WorktreeAdded { result, .. }
            | Self::TagDone { result, .. }
            | Self::SubmoduleDone { result, .. }
            | Self::RemoteDone { result, .. }
            | Self::Committed { result, .. }
            | Self::Undone { result, .. } => result.is_err(),
            Self::BranchDone { result, .. } => result.is_err(),
            Self::Synced { result, .. } => result.is_err(),
            Self::Rebased { result, .. } => result.is_err(),
            Self::Bisected { result, .. } => result.is_err(),
            Self::Discarded { result, .. } | Self::StashDone { result, .. } => result.is_err(),
            #[cfg(any(feature = "pull-requests", feature = "reviews"))]
            Self::BaseRemoteSet(result) => result.is_err(),
            _ => false,
        }
    }
}
