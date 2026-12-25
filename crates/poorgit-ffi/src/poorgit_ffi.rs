//! UniFFI bridge for non-Rust frontends (such as SwiftUI).
//!
//! Owns the Tokio runtime and a core-side projection of `Snapshot` + `FileTree`
//! so the frontend stays a thin view over ready-to-render rows.

mod review;

use std::collections::BTreeMap;
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock, PoisonError, Weak};

use libghostty_vt::style::{Style as CellStyle, StyleColor, Underline};
use poorgit_agents::{Agent, Agents, Delivery};
use poorgit_config as config;
use poorgit_core::{
    AgentCommand, AgentEvent, Change, Command, CommitLayout, CountedLines, DiffRange, DiffRequest,
    DiffSettings, Event, FetchTimes, FetchedCommits, Review, ReviewCommand, ReviewEvent, Session,
    Settings, ShownDiff, Snapshot, Source, WantedOrder, WorkingTreeFiles, todo_count, wording,
};
use poorgit_filetree::{FileTree, Options as TreeOptions, StatusFilter};
use poorgit_git::bstr::{BStr, BString, ByteSlice, ByteVec};
use poorgit_git::{
    CommitChanges, DiffSide, File, Head, LineCounts, Repo, UpstreamStatus, short_hash,
    short_ref_name,
};
use poorgit_graph::{Pipe, PipeKind, commit_cell};
use poorgit_hosting::forge::{Fetched, Forges};
use poorgit_hosting::pull_request::Reviewable;
use poorgit_term::Row as TermRow;
use tokio::runtime::Runtime;

pub use review::{
    Checks, FfiAgents, FfiComment, FfiCommentTarget, FfiPullRequest, FfiRemark, FfiRowKind,
    FfiRowPlace, FfiThread, FfiThreadRows, RemarkKind, ThreadState, Verdict, ViewedState,
};
use review::{
    Rendering, agent_id, project_agents, project_pull_requests, project_thread_rows,
    project_threads, write_comment,
};

uniffi::setup_scaffolding!();

const DIFF_SLOT: usize = 0;
const NOT_LOADED: &str = "repository has not loaded yet";
const NO_TERMINAL: &str = "This needs a terminal, which the app doesn't have";

#[derive(Debug, uniffi::Error)]
pub enum FfiError {
    Message(String),
}

impl fmt::Display for FfiError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Message(message) => formatter.write_str(message),
        }
    }
}

impl std::error::Error for FfiError {}

#[derive(Debug, Clone, uniffi::Record)]
pub struct FfiFileRow {
    pub index: u32,
    pub path: BString,
    pub display_path: String,
    pub name: String,
    pub depth: u32,
    pub is_dir: bool,
    pub is_expanded: bool,
    pub staged_status: String,
    pub unstaged_status: String,
    pub is_conflicted: bool,
    pub has_staged_changes: bool,
    pub has_unstaged_changes: bool,
}

#[derive(Debug, Clone, uniffi::Record)]
pub struct FfiBranch {
    pub name: String,
    pub hash: String,
    pub is_head: bool,
    pub is_detached: bool,
    pub upstream_name: Option<String>,
    pub ahead: u32,
    pub behind: u32,
}

#[derive(Debug, Clone, uniffi::Record)]
pub struct FfiCommit {
    pub hash: String,
    pub short_hash: String,
    pub author_name: String,
    pub author_email: String,
    pub timestamp: i64,
    pub subject: String,
    pub tags: Vec<String>,
    /// `None` for a todo of the rebase under way, which the graph leaves out.
    pub graph: Option<FfiGraphRow>,
    /// Whole hashes, the first parent first.
    pub parents: Vec<String>,
}

/// A commit's row of the commit graph, in cells counted from the left.
#[derive(Debug, Clone, uniffi::Record)]
pub struct FfiGraphRow {
    pub commit_cell: u32,
    pub is_merge: bool,
    pub pipes: Vec<FfiPipe>,
}

#[derive(Debug, Clone, uniffi::Record)]
pub struct FfiPipe {
    pub kind: PipeKind,
    pub start_cell: u32,
    pub end_cell: u32,
    /// Whether it is the line into the first commit, which starts at no commit.
    pub into_first_commit: bool,
    /// Whether it leads from a root commit to the empty tree, which has no line.
    pub leads_to_empty_tree: bool,
}

#[uniffi::remote(Enum)]
pub enum PipeKind {
    Terminates,
    Starts,
    Continues,
}

#[derive(Debug, Clone, uniffi::Record)]
pub struct FfiRemote {
    pub name: String,
    pub url: String,
    pub branches: Vec<FfiRemoteBranch>,
}

#[derive(Debug, Clone, uniffi::Record)]
pub struct FfiRemoteBranch {
    /// Its name on the remote, such as `main`.
    pub name: String,
    pub hash: String,
}

#[derive(Debug, Clone, uniffi::Record)]
pub struct FfiTag {
    pub name: String,
    pub hash: String,
    pub message: String,
}

#[derive(Debug, Clone, uniffi::Record)]
pub struct FfiCommitFileRow {
    pub index: u32,
    pub path: BString,
    pub display_path: String,
    pub name: String,
    pub depth: u32,
    pub is_dir: bool,
    pub is_expanded: bool,
    /// For display alone, as the frontend doesn't send it back.
    pub previous_path: Option<String>,
    pub status: String,
    /// `None` for a directory, a binary file, or until the counts are loaded.
    pub line_counts: Option<FfiLineCounts>,
    /// Whether the user has viewed it, for a pull request's file, or all the files in a
    /// directory. `None` until that is loaded.
    pub viewed: Option<ViewedState>,
    pub is_generated: bool,
}

#[derive(Debug, Clone, uniffi::Record)]
pub struct FfiLineCounts {
    pub added: u64,
    pub deleted: u64,
}

impl From<LineCounts> for FfiLineCounts {
    fn from(counts: LineCounts) -> Self {
        Self {
            added: counts.added,
            deleted: counts.deleted,
        }
    }
}

pub type Layout = poorgit_filetree::Layout;

#[uniffi::remote(Enum)]
pub enum Layout {
    Tree,
    Flat,
    Ordered,
}

#[derive(Debug, Clone, uniffi::Record)]
pub struct FfiCommitFiles {
    pub hash: String,
    pub layout: Layout,
    /// Whether they are in the order of a renderer, rather than waiting for it.
    pub is_ordered: bool,
    /// How many files the commit changes, collapsed directories' included.
    pub file_count: u32,
    /// The generated ones, collapsed directories' included, as `FfiThread::path` has them.
    pub generated_paths: Vec<String>,
    pub rows: Vec<FfiCommitFileRow>,
}

/// How a branch has moved on from the main branch it came from, and the files it changes since
/// they split, as a commit's files with the merge base as the parent.
#[derive(Debug, Clone, uniffi::Record)]
pub struct FfiBranchComparison {
    /// The main branch's short name, such as `main` or `origin/main`.
    pub main: String,
    pub merge_base: String,
    pub tip: String,
    pub ahead: u32,
    pub behind: u32,
    pub files: FfiCommitFiles,
}

#[derive(Debug, Clone, uniffi::Record)]
pub struct FfiFiles {
    pub layout: Layout,
    /// How many files have changes, collapsed directories' included.
    pub file_count: u32,
    /// Whether the rows leave out files without conflicts, until all conflicts are resolved.
    pub only_conflicted: bool,
    /// Whether any file has staged changes, for `DiffFiles` to have some to show.
    pub has_staged_changes: bool,
    pub has_unstaged_changes: bool,
    pub rows: Vec<FfiFileRow>,
}

#[derive(Debug, Clone, uniffi::Record)]
pub struct FfiSnapshot {
    pub branch_name: String,
    pub head_hash: String,
    pub is_detached: bool,
    pub operation: Option<Operation>,
    pub files: FfiFiles,
    pub branches: Vec<FfiBranch>,
    pub commits: Vec<FfiCommit>,
    pub has_more_commits: bool,
    pub remotes: Vec<FfiRemote>,
    pub tags: Vec<FfiTag>,
}

#[derive(Debug, Clone, uniffi::Enum)]
pub enum FfiColor {
    Default,
    Palette { index: u8 },
    Rgb { r: u8, g: u8, b: u8 },
}

#[derive(Debug, Clone, uniffi::Record)]
pub struct FfiStyle {
    pub fg: FfiColor,
    pub bg: FfiColor,
    pub bold: bool,
    pub italic: bool,
    pub faint: bool,
    pub inverse: bool,
    pub strikethrough: bool,
    pub underline: bool,
}

#[derive(Debug, Clone, uniffi::Record)]
pub struct FfiSpan {
    pub text: String,
    pub style: FfiStyle,
    pub link: Option<String>,
}

#[derive(Debug, Clone, uniffi::Record)]
pub struct FfiDiffLine {
    pub spans: Vec<FfiSpan>,
    pub rest_style: Option<FfiStyle>,
}

#[derive(Debug, Clone, uniffi::Record)]
pub struct FfiDiffRow {
    pub index: u32,
    pub lines: Vec<FfiDiffLine>,
    /// What it shows, or `None` for one that is no line of a file.
    pub place: Option<FfiRowPlace>,
}

/// How a diff is to be drawn.
#[derive(Debug, Clone, uniffi::Record)]
pub struct FfiDiffView {
    /// The frontend's name for the diff, which its updates have, to tell them from those of one
    /// asked for before.
    pub id: u32,
    /// Which of `CoreSession::renderers` draws it, or `None` for git's own.
    pub renderer: Option<u32>,
    pub columns: u16,
    pub rows: u16,
    /// How many rows to read before waiting to be asked for more.
    pub rows_wanted: u32,
    /// Leaves generated files out of a diff between commits, naming them above it with this on how
    /// to have them shown.
    pub hides_generated: Option<String>,
}

#[derive(Debug, Clone, uniffi::Record)]
pub struct FfiDiffUpdate {
    /// That of the `FfiDiffView` it was asked for with.
    pub id: u32,
    pub from: u32,
    pub rows: Vec<FfiDiffRow>,
    pub done: bool,
    /// Where the threads of the pull request it is of are in all that was read so far.
    pub threads: Vec<FfiThreadRows>,
}

// The core's types that cross as they are. Each is restated for UniFFI, which destructures the
// real type with it, so a restatement that drifts from the core fails to compile.

pub type CommitOp = poorgit_core::CommitOp;

#[uniffi::remote(Enum)]
pub enum CommitOp {
    Commit {
        summary: String,
        description: String,
        skip_hooks: bool,
    },
    Amend,
    InEditor {
        message: Option<String>,
        skip_hooks: bool,
    },
    MergeTool,
}

pub type BranchOp = poorgit_core::BranchOp;

#[uniffi::remote(Enum)]
pub enum BranchOp {
    Checkout(String),
    ForceCheckout(String),
    CheckoutPrevious,
    CheckoutRemote(String),
    Create {
        name: String,
        base: Option<String>,
    },
    Rename {
        from: String,
        to: String,
    },
    SetUpstream {
        branch: String,
        upstream: NewUpstream,
    },
    UnsetUpstream(String),
    Delete(BranchDeletion),
}

pub type BranchDeletion = poorgit_core::BranchDeletion;

#[uniffi::remote(Record)]
pub struct BranchDeletion {
    pub names: Vec<String>,
    pub force: bool,
    pub worktrees: LeftWorktrees,
    pub upstreams: Vec<NewUpstream>,
}

pub type LeftWorktrees = poorgit_core::LeftWorktrees;

#[uniffi::remote(Enum)]
pub enum LeftWorktrees {
    None,
    Detach(Vec<PathBuf>),
    Remove {
        paths: Vec<PathBuf>,
        accepted: Vec<DiscardLoss>,
    },
}

pub type BranchFailure = poorgit_core::BranchFailure;

#[uniffi::remote(Enum)]
pub enum BranchFailure {
    NotFound,
    ChangesInTheWay { accepted: Vec<DiscardLoss> },
    NotMerged,
    Losing(Vec<DiscardLoss>),
    Failed(String),
}

/// What to tell the user of `failure`.
#[uniffi::export]
fn describe_branch_failure(failure: BranchFailure) -> String {
    failure.to_string()
}

pub type NewUpstream = poorgit_git::NewUpstream;

#[uniffi::remote(Record)]
pub struct NewUpstream {
    pub remote: String,
    pub branch: String,
}

pub type DiscardLoss = poorgit_git::DiscardLoss;

#[uniffi::remote(Enum)]
pub enum DiscardLoss {
    History(String),
    Submodules(String),
    Changes(String),
    Commits(String),
    Ignored(Vec<String>),
    Overwritten(Vec<String>),
    Uncommitted(Vec<String>),
    Staged(Vec<String>),
    Untracked(Vec<String>),
    Operation(Operation),
    Lines { paths: Vec<String>, patch: String },
}

pub type Operation = poorgit_git::Operation;

#[uniffi::remote(Enum)]
pub enum Operation {
    Rebase,
    Merge,
    SquashMerge,
    CherryPick,
    Revert,
    ApplyPatches,
}

/// What `operation` is doing, such as `Rebasing`.
#[uniffi::export]
fn operation_status(operation: Operation) -> String {
    wording::operation_status(operation).to_owned()
}

// Git's paths cross as bytes, which a non-UTF-8 path from history survives and which Swift
// compares as git does, rather than by canonical equivalence as it does a `String`.
uniffi::custom_type!(BString, Vec<u8>, {
    remote,
    lower: |path| path.into(),
    try_lift: |bytes| Ok(BString::from(bytes)),
});

// A worktree's path is lossy, as the OS gave it and git doesn't store it.
uniffi::custom_type!(PathBuf, String, {
    remote,
    lower: |path| path.to_string_lossy().into_owned(),
    try_lift: |path| Ok(PathBuf::from(path)),
});

/// What the frontend asks: the core's commands, and the bridge's own for the file trees, which each
/// frontend keeps for itself.
#[derive(Debug, uniffi::Enum)]
pub enum FfiCommand {
    Refresh,
    LoadAllCommits,
    /// Stages the file or directory at `path` as the latest refresh showed it.
    ToggleStaged {
        path: BString,
    },
    StageAll,
    Branch {
        op: BranchOp,
    },
    Commit {
        op: CommitOp,
    },
    LoadCommitMessage {
        hash: String,
    },
    LoadCommitFiles {
        hash: String,
    },
    LoadCommitLineCounts {
        hash: String,
    },
    /// Compares local branch `name` with the main branch it came from, whose files
    /// `DiffCommit` and `DiffCommitFile` then diff, from the merge base to the branch.
    CompareBranch {
        name: String,
    },
    DiffFile {
        path: BString,
        staged: bool,
        view: FfiDiffView,
    },
    /// Diffs the staged changes of every file, or else the unstaged ones, untracked files' included.
    DiffFiles {
        staged: bool,
        view: FfiDiffView,
    },
    /// Diffs every file of commit `hash` against its first parent, `None` for a root commit,
    /// without `git show`'s header, which the frontend shows itself.
    DiffCommit {
        hash: String,
        parent: Option<String>,
        view: FfiDiffView,
    },
    /// Diffs the file or directory at `path` of the commit whose files were loaded last.
    DiffCommitFile {
        hash: String,
        path: BString,
        view: FfiDiffView,
    },
    /// Reads the diff being shown through row `rows`, for a frontend scrolled near its end.
    ReadDiff {
        rows: u32,
    },
    StopDiff,
    /// Lays out the files with uncommitted changes. `Layout::Ordered`, here and in
    /// `LayOutCommitFiles`, is only for where `CoreSession::can_order_files`.
    LayOutFiles {
        layout: Layout,
    },
    /// Lays out the files of a commit, a branch or a pull request, and of those shown next.
    LayOutCommitFiles {
        layout: Layout,
    },
    ToggleDirectory {
        path: BString,
    },
    ToggleCommitDirectory {
        path: BString,
    },
    /// Lists the open pull requests, once a refresh has read the remotes.
    LoadPullRequests,
    /// Chooses the remote that pull requests go into, of those `BaseRemoteNeeded` gave.
    SetBaseRemote {
        name: String,
    },
    /// Loads the files, the threads and the viewed marks of a pull request listed, or again of
    /// the one open. Its files come as a commit's, from the merge base to its head.
    OpenPullRequest {
        id: String,
    },
    /// Marks the file or directory at `path` of the pull request open.
    MarkViewed {
        path: BString,
        viewed: bool,
    },
    /// Adds a comment on rows of the diff shown to the pending review of its pull request.
    CommentInReview {
        first_row: u32,
        last_row: u32,
        body: String,
    },
    ReplyToThread {
        thread: String,
        body: String,
    },
    DeleteReviewComment {
        id: String,
    },
    SubmitReview {
        verdict: Verdict,
        summary: String,
    },
    FindAgents,
    /// Gives a comment to the agent that `AgentsFound` listed by this id.
    SendToAgent {
        agent: String,
        target: FfiCommentTarget,
        text: String,
    },
}

/// What the session tells the frontend. A core event whose result is `Result<(), E>` carries
/// `failure: Option<E>`; one with a value to give is sent only on success, and `Failed` otherwise.
#[derive(Debug, uniffi::Enum)]
pub enum FfiEvent {
    Refreshed {
        snapshot: FfiSnapshot,
    },
    /// A refresh found nothing changed in the snapshot. The contents of a file that already had
    /// changes may have, so the diff shown may be out of date.
    RefreshedUnchanged,
    /// The working tree's files, sent again when their tree changes shape.
    FilesChanged {
        files: FfiFiles,
    },
    Started {
        action: String,
    },
    Staged {
        warnings: Vec<String>,
    },
    StagedAll {
        failure: Option<String>,
    },
    /// Changes will not be made, as one before them failed: no event of their own follows.
    Cancelled {
        message: String,
        /// Whether a commit is one of them.
        cancels_commit: bool,
    },
    BranchDone {
        op: BranchOp,
        failure: Option<BranchFailure>,
    },
    Committed {
        op: CommitOp,
        failure: Option<String>,
    },
    Rendered {
        update: FfiDiffUpdate,
    },
    /// How many lines diff `id` adds and deletes, `None` where its files are all binary, and how
    /// many the diff of every file between the same commits does. Neither counts generated files
    /// that the diff leaves out.
    DiffLinesCounted {
        id: u32,
        counts: Option<FfiLineCounts>,
        whole: FfiLineCounts,
    },
    RenderNotice {
        message: String,
    },
    /// The order of the files of diff `id`, which went ahead without it, is known, for the same
    /// diff to be in it.
    DiffOrderReady {
        id: u32,
    },
    CommitMessageLoaded {
        hash: String,
        message: String,
    },
    /// A commit's files, sent again when their tree changes shape.
    CommitFilesLoaded {
        files: FfiCommitFiles,
    },
    /// Local branch `branch` compared with its main branch, `None` without one.
    BranchCompared {
        branch: String,
        comparison: Option<FfiBranchComparison>,
    },
    /// The open pull requests, the last updated first, or why there are none to list.
    PullRequestsLoaded {
        pull_requests: Vec<FfiPullRequest>,
        problem: Option<String>,
    },
    /// Which of `remotes` pull requests go into isn't known, for `SetBaseRemote` to say.
    BaseRemoteNeeded {
        remotes: Vec<String>,
    },
    /// The commits a pull request's diff is between, once both are fetched.
    PullRequestReady {
        id: String,
        head: String,
        merge_base: String,
    },
    ThreadsLoaded {
        pull_request: String,
        threads: Vec<FfiThread>,
        remarks: Vec<FfiRemark>,
        /// Where they are in the diff shown, if it is the pull request's.
        rows: Vec<FfiThreadRows>,
    },
    /// Whether marks on the viewed files of the pull request open are yet to be made on its hosting
    /// service, and why the last ones couldn't be.
    ViewedMarksChanged {
        is_sending: bool,
        failure: Option<String>,
    },
    /// The pending review was changed or submitted.
    ReviewChanged {
        failure: Option<String>,
    },
    AgentsFound {
        agents: FfiAgents,
    },
    /// The comment was given to the agent named `to`, or only typed in its prompt if
    /// `is_pasted`.
    SentToAgent {
        to: String,
        is_pasted: bool,
        failure: Option<String>,
    },
    Failed {
        message: String,
    },
}

#[uniffi::export(callback_interface)]
pub trait SessionListener: Send + Sync {
    fn on_event(&self, event: FfiEvent);
}

struct BridgeState {
    /// The latest refresh's, but for its files, which `working_tree` holds.
    snapshot: Option<Snapshot>,
    working_tree: WorkingTreeFiles,
    /// The latest commit whose files were loaded.
    commit_files: Option<CommitFiles>,
    /// The latest commit whose line counts were loaded, which may come before or after its files.
    commit_line_counts: Option<CommitLineCounts>,
    commit_layout: CommitLayout,
    can_order_files: bool,
    /// Whose files the frontend asked for last, as commands run at once and can answer out of
    /// order: an older answer would replace the files that `DiffCommitFile` diffs.
    files_wanted: Option<FilesWanted>,
    rendering: Option<Rendering>,
    counted_lines: CountedLines,
    forges: Forges,
    /// The open pull requests listed last, and the remote they go into.
    pull_requests: Vec<Reviewable>,
    pull_requests_remote: String,
    /// The pull request open, which `files_wanted` is then of.
    review: Option<Review>,
    agents: Agents,
    /// Who the comment being written is for.
    writing_to: Option<Agent>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum FilesWanted {
    Commit(String),
    Branch(String),
    PullRequest(String),
}

impl BridgeState {
    fn new(forges: Forges, can_order_files: bool) -> Self {
        Self {
            snapshot: None,
            working_tree: WorkingTreeFiles::new(tree_options()),
            commit_files: None,
            commit_line_counts: None,
            commit_layout: CommitLayout::default(),
            can_order_files,
            files_wanted: None,
            rendering: None,
            counted_lines: CountedLines::default(),
            forges,
            pull_requests: Vec::new(),
            pull_requests_remote: String::new(),
            review: None,
            agents: Agents::default(),
            writing_to: None,
        }
    }

    fn want_files(&mut self, wanted: FilesWanted) {
        if !matches!(wanted, FilesWanted::PullRequest(_)) {
            self.review = None;
        }
        self.files_wanted = Some(wanted);
    }

    fn open_pull_request(&mut self, id: &str) -> Result<Vec<Command>, String> {
        let pull_request = self.pull_requests.iter().find(|it| it.id == id);
        let pull_request = pull_request
            .ok_or("The pull request is no longer among the open ones")?
            .clone();
        let remote = self.pull_requests_remote.clone();
        self.want_files(FilesWanted::PullRequest(id.to_owned()));
        match self.review.as_mut().filter(|it| it.pull_request.id == id) {
            Some(review) => review.reopen(pull_request.clone(), remote),
            None => self.review = Some(Review::new(pull_request.clone(), remote)),
        }
        let review = self.open_review()?;
        let load = [
            Command::Review(ReviewCommand::FetchReviewCommits {
                commits: review.commits.clone(),
                base_tip: None,
            }),
            Command::Review(ReviewCommand::LoadReviewThreads(Box::new(pull_request))),
        ];
        Ok(load.into_iter().chain(review.load_viewed()).collect())
    }

    fn open_review(&mut self) -> Result<&mut Review, String> {
        self.review
            .as_mut()
            .ok_or_else(|| "No pull request is open".into())
    }

    /// Tells of a change to the review, and loads its threads again if it may have changed.
    fn review_changed(&self, failure: Option<String>, may_have_changed: bool) -> Answer {
        // The list says how many comments are pending.
        let commands = match &self.review {
            Some(review) if may_have_changed => vec![
                Command::Review(ReviewCommand::LoadReviewThreads(Box::new(
                    review.pull_request.clone(),
                ))),
                Command::Review(ReviewCommand::LoadReviews),
            ],
            _ => Vec::new(),
        };
        Answer {
            event: Some(FfiEvent::ReviewChanged { failure }),
            commands,
        }
    }

    /// The diff from `parent` to `hash` of the commit, branch or pull request whose files are
    /// shown.
    fn source(&self, hash: String, parent: Option<String>) -> Source {
        let first = match &self.files_wanted {
            Some(FilesWanted::Branch(_)) => parent.clone(),
            Some(FilesWanted::PullRequest(_)) => self
                .review
                .as_ref()
                .map(|review| review.commits.base.clone()),
            Some(FilesWanted::Commit(_)) | None => None,
        };
        match first {
            Some(first) => Source::CommitRange {
                first,
                parent,
                last: hash,
            },
            None => Source::CommitFile { hash, parent },
        }
    }

    /// What to call the diff between the commits whose files are shown, unless it is one commit's.
    fn range_name(&self) -> Option<String> {
        match self.files_wanted.as_ref()? {
            FilesWanted::Commit(_) => None,
            FilesWanted::Branch(name) => Some(format!("branch {name}")),
            FilesWanted::PullRequest(_) => self.review.as_ref().map(Review::name),
        }
    }

    fn thread_rows(&self) -> Vec<FfiThreadRows> {
        match (&self.review, &self.rendering) {
            (Some(review), Some(rendering)) => {
                project_thread_rows(review.thread_rows(&rendering.diff))
            }
            _ => Vec::new(),
        }
    }

    /// How many lines the diff shown changes, once they are counted.
    fn diff_lines_counted(&self) -> Option<FfiEvent> {
        let rendering = self.rendering.as_ref()?;
        let request = &rendering.diff.request;
        Some(FfiEvent::DiffLinesCounted {
            id: rendering.id,
            counts: self.counted_lines.of(request).map(Into::into),
            whole: self.counted_lines.of_whole(request)?.into(),
        })
    }

    fn refreshed(&mut self, mut snapshot: Snapshot) -> Answer {
        let files = std::mem::take(&mut snapshot.files);
        // Most refreshes find nothing changed, and the frontend has the last one already.
        let unchanged = self.working_tree.tree.files() == files.as_slice()
            && self
                .snapshot
                .as_ref()
                .is_some_and(|shown| shows_the_same(shown, &snapshot));
        let order = self.working_tree.refresh(files);
        let event = if unchanged {
            FfiEvent::RefreshedUnchanged
        } else {
            FfiEvent::Refreshed {
                snapshot: project_snapshot(&snapshot, &self.working_tree.tree),
            }
        };
        self.snapshot = Some(snapshot);
        Answer {
            event: Some(event),
            commands: order.into_iter().collect(),
        }
    }

    fn files_changed(&self) -> Option<FfiEvent> {
        self.snapshot.as_ref().map(|_| FfiEvent::FilesChanged {
            files: project_files(&self.working_tree.tree),
        })
    }

    fn tree_ordered(&mut self, paths: Result<Vec<String>, String>) -> Answer {
        let (changed, again) = self.working_tree.ordered(paths);
        let event = match changed {
            Ok(changed) => self.files_changed().filter(|_| changed),
            Err(message) => Some(FfiEvent::RenderNotice { message }),
        };
        Answer {
            event,
            commands: again.into_iter().collect(),
        }
    }

    fn commit_files_loaded(&self) -> Option<FfiEvent> {
        let files = self.projected_commit_files()?;
        Some(FfiEvent::CommitFilesLoaded { files })
    }

    fn projected_commit_files(&self) -> Option<FfiCommitFiles> {
        let commit_files = self.commit_files.as_ref()?;
        let line_counts = self
            .commit_line_counts
            .as_ref()
            .filter(|counts| counts.of == commit_files.of && counts.hash == commit_files.hash)
            .map(|line_counts| &line_counts.counts);
        Some(project_commit_files(
            commit_files,
            line_counts,
            self.review.as_ref(),
        ))
    }

    /// Whether the files shown are already those wanted, from `parent` to `hash`. Setting them again
    /// would expand the directories collapsed.
    fn shows_files_between(&self, parent: &str, hash: &str) -> bool {
        self.commit_files.as_ref().is_some_and(|commit_files| {
            commit_files.of == self.files_wanted
                && commit_files.hash == hash
                && commit_files.parent.as_deref() == Some(parent)
        })
    }

    fn commit_tree_options(&self) -> TreeOptions {
        self.commit_layout
            .options(tree_options(), self.can_order_files)
    }

    /// Gives the command for their order, if they are laid out by one that isn't known.
    fn set_commit_files(&mut self, hash: String, changes: CommitChanges) -> Option<Command> {
        let mut tree = FileTree::new(self.commit_tree_options());
        tree.set_files(changes.files);
        self.commit_files = Some(CommitFiles {
            of: self.files_wanted.clone(),
            hash,
            parent: changes.parent,
            tree,
        });
        self.order_commit_files()
    }

    fn order_commit_files(&mut self) -> Option<Command> {
        let shown = self.commit_files.as_mut()?;
        let range = shown.range();
        match self.commit_layout.want_order(shown.tree.layout(), &range)? {
            WantedOrder::Known(paths) => {
                shown.tree.set_order(paths);
                None
            }
            WantedOrder::Ask(command) => Some(*command),
        }
    }

    fn files_ordered(
        &mut self,
        range: DiffRange,
        paths: Result<Vec<String>, String>,
    ) -> Option<FfiEvent> {
        let paths = match self.commit_layout.ordered(range.clone(), paths) {
            Ok(paths) => paths,
            Err(message) => return Some(FfiEvent::RenderNotice { message }),
        };
        let shown = self.commit_files.as_mut();
        let shown = shown.filter(|shown| shown.range() == range)?;
        shown.tree.set_order(paths);
        // A pull request's may not be listed yet, and come in this order once they are.
        if shown.tree.files().is_empty() {
            return None;
        }
        self.commit_files_loaded()
    }
}

struct CommitFiles {
    /// Whose they are, as a commit, a branch and a pull request can all end at the same commit.
    of: Option<FilesWanted>,
    hash: String,
    /// What the files' diffs are against: the first parent, or nothing for a root commit.
    parent: Option<String>,
    tree: FileTree,
}

impl CommitFiles {
    fn range(&self) -> DiffRange {
        (self.parent.clone(), self.hash.clone())
    }
}

struct CommitLineCounts {
    of: Option<FilesWanted>,
    hash: String,
    counts: BTreeMap<BString, Option<LineCounts>>,
}

fn ffi_error(error: anyhow::Error) -> FfiError {
    FfiError::Message(format!("{error:#}"))
}

#[derive(uniffi::Object)]
pub struct CoreSession {
    /// The session runs its timers and commands on it. Only `drop` takes it.
    runtime: Option<Runtime>,
    session: Arc<Session>,
    state: Arc<Mutex<BridgeState>>,
    listener: Arc<dyn SessionListener>,
    diff_settings: DiffSettings,
    renderers: Vec<String>,
    can_order_files: bool,
}

impl Drop for CoreSession {
    fn drop(&mut self) {
        // Dropping a runtime waits for its commands, such as a commit whose hooks are running.
        if let Some(runtime) = self.runtime.take() {
            runtime.shutdown_background();
        }
    }
}

#[uniffi::export]
impl CoreSession {
    /// Opens the repository at `repo_path` with the user's `config.yml`, drawing diffs for a dark
    /// or light background. Git runs `sequence_editor`, the path of this crate's
    /// `poorgit-sequence-editor`, for a rebase; without it, a rebase fails.
    #[uniffi::constructor]
    pub fn open(
        repo_path: String,
        sequence_editor: Option<String>,
        is_dark: bool,
        listener: Box<dyn SessionListener>,
    ) -> Result<Arc<Self>, FfiError> {
        let config = poorgit_core::load_config(None).map_err(ffi_error)?.config;
        Self::open_with(config, repo_path, sequence_editor, is_dark, listener)
    }

    /// The names of the diff renderers in the user's config, which `FfiDiffView` picks from.
    pub fn renderers(&self) -> Vec<String> {
        self.renderers.clone()
    }

    /// Whether a diff renderer has a `fileOrderCommand`, for `Layout::Ordered`.
    pub fn can_order_files(&self) -> bool {
        self.can_order_files
    }

    /// Waits until the marks on viewed files that are held back are sent, for when the app quits.
    pub fn finish_viewed_marks(&self) {
        self.session.finish_viewed_marks();
    }

    pub fn send(&self, command: FfiCommand) {
        let changes_review = matches!(
            command,
            FfiCommand::CommentInReview { .. }
                | FfiCommand::ReplyToThread { .. }
                | FfiCommand::DeleteReviewComment { .. }
                | FfiCommand::SubmitReview { .. }
        );
        if let Err(message) = self.dispatch(command) {
            self.listener.on_event(if changes_review {
                FfiEvent::ReviewChanged {
                    failure: Some(message),
                }
            } else {
                FfiEvent::Failed { message }
            });
        }
    }
}

impl CoreSession {
    fn open_with(
        config: config::Config,
        repo_path: String,
        sequence_editor: Option<String>,
        is_dark: bool,
        listener: Box<dyn SessionListener>,
    ) -> Result<Arc<Self>, FfiError> {
        // One worker drives the session's timers; its git work runs on the blocking pool.
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_time()
            .build()
            .map_err(|error| FfiError::Message(format!("failed to start runtime: {error}")))?;
        let repo = Repo::open(Path::new(&repo_path)).map_err(ffi_error)?;

        let mut settings = Settings {
            background: if is_dark {
                config::Background::Dark
            } else {
                config::Background::Light
            },
            wrap_diffs: false,
            sequence_editor: sequence_editor.map(PathBuf::from),
            ..Settings::from_config(&config)
        };
        // There is no terminal for gpg to ask in, so an agent has to have the passphrase.
        settings.git.override_gpg = true;
        settings.features.pull_requests = false;
        settings.features.consumers = false;

        let can_order_files = settings.git.file_orderer().is_some();
        let listener: Arc<dyn SessionListener> = Arc::from(listener);
        let state = Arc::new(Mutex::new(BridgeState::new(
            settings.forges.clone(),
            can_order_files,
        )));
        let diff_settings = DiffSettings::from(&settings.git);
        let renderers = settings.git.diff_renderers.iter();
        let renderers = renderers
            .map(|renderer| renderer.display_name().to_owned())
            .collect();

        let event_state = Arc::clone(&state);
        let event_listener = Arc::clone(&listener);
        // Weak, as the session owns the callback that answers through it.
        let answering: Arc<OnceLock<Weak<Session>>> = Arc::default();
        let session = {
            let _guard = runtime.enter();
            let answering = Arc::clone(&answering);
            Session::open(repo, settings, FetchTimes::default(), move |event| {
                let Answer { event, commands } = answer_event(event, &event_state);
                if let Some(event) = event {
                    event_listener.on_event(event);
                }
                if let Some(session) = answering.get().and_then(Weak::upgrade) {
                    for command in commands {
                        session.send(command);
                    }
                }
            })
        };
        let session = Arc::new(session);
        answering.get_or_init(|| Arc::downgrade(&session));

        Ok(Arc::new(Self {
            runtime: Some(runtime),
            session,
            state,
            listener,
            diff_settings,
            renderers,
            can_order_files,
        }))
    }

    fn dispatch(&self, command: FfiCommand) -> Result<(), String> {
        match command {
            FfiCommand::Refresh => self.session.send(Command::Refresh),
            FfiCommand::LoadAllCommits => self.session.send(Command::LoadAllCommits),
            FfiCommand::ToggleStaged { path } => self.toggle_staged(path)?,
            FfiCommand::StageAll => self.session.send(Command::Change(Change::StageAll)),
            FfiCommand::Branch { op } => self.session.send(Command::Change(Change::Branch(op))),
            FfiCommand::Commit { op } => self.session.send(Command::Change(Change::Commit(op))),
            // The frontend tells the answers to these two apart by their hash.
            FfiCommand::LoadCommitMessage { hash } => {
                self.session
                    .send(Command::LoadCommitMessage { id: 0, hash });
            }
            FfiCommand::LoadCommitFiles { hash } => {
                lock(&self.state).want_files(FilesWanted::Commit(hash.clone()));
                self.session.send(Command::LoadCommitFiles {
                    id: 0,
                    hash,
                    since: None,
                })
            }
            FfiCommand::CompareBranch { name } => {
                lock(&self.state).want_files(FilesWanted::Branch(name.clone()));
                self.session.send(Command::CompareBranch(name))
            }
            FfiCommand::LoadCommitLineCounts { hash } => {
                self.session.send(Command::LoadCommitLineCounts(hash))
            }
            FfiCommand::DiffFile { path, staged, view } => self.diff_file(path, staged, view),
            FfiCommand::DiffFiles { staged, view } => {
                let side = if staged {
                    DiffSide::Staged
                } else {
                    DiffSide::Unstaged
                };
                // Untracked files are shown only for a directory given.
                let root = BString::from(".");
                let in_order = lock(&self.state).working_tree.tree.layout() == Layout::Ordered;
                let paths = Arc::from([root.clone()]);
                self.render(root, paths, Source::Side(side), in_order, view)
            }
            FfiCommand::DiffCommit { hash, parent, view } => {
                let (in_order, source) = {
                    let guard = lock(&self.state);
                    let in_order = guard.commit_tree_options().layout == Layout::Ordered;
                    (in_order, guard.source(hash, parent))
                };
                // With no paths, that of a range opens with a stat, which the app shows itself.
                let paths = Arc::from([BString::from(".")]);
                self.render(BString::default(), paths, source, in_order, view)
            }
            FfiCommand::DiffCommitFile { hash, path, view } => {
                self.diff_commit_file(hash, path, view)?
            }
            FfiCommand::ReadDiff { rows } => self.session.send(Command::ReadRender {
                slot: DIFF_SLOT,
                rows: rows as usize,
            }),
            FfiCommand::StopDiff => self.session.send(Command::StopRender(DIFF_SLOT)),
            FfiCommand::LayOutFiles { layout } => self.lay_out_files(layout),
            FfiCommand::LayOutCommitFiles { layout } => self.lay_out_commit_files(layout),
            FfiCommand::ToggleDirectory { path } => self.toggle_directory(path),
            FfiCommand::ToggleCommitDirectory { path } => self.toggle_commit_directory(path),
            FfiCommand::LoadPullRequests => self
                .session
                .send(Command::Review(ReviewCommand::LoadReviews)),
            FfiCommand::SetBaseRemote { name } => self
                .session
                .send(Command::Change(Change::SetGithubBaseRemote(name))),
            FfiCommand::OpenPullRequest { id } => {
                let commands = lock(&self.state).open_pull_request(&id)?;
                for command in commands {
                    self.session.send(command);
                }
            }
            FfiCommand::MarkViewed { path, viewed } => self.mark_viewed(path, viewed)?,
            FfiCommand::CommentInReview {
                first_row,
                last_row,
                body,
            } => {
                let comment = {
                    let mut guard = lock(&self.state);
                    let state = &mut *guard;
                    let review = state.review.as_ref().ok_or("No pull request is open")?;
                    let rendering = state.rendering.as_ref().ok_or("No diff is shown")?;
                    review.comment(
                        &rendering.diff,
                        first_row as usize..=last_row as usize,
                        body,
                    )?
                };
                self.session.send(comment);
            }
            FfiCommand::ReplyToThread { thread, body } => {
                let reply = lock(&self.state).open_review()?.reply(thread, body);
                self.session.send(reply);
            }
            FfiCommand::DeleteReviewComment { id } => {
                let pull_request = lock(&self.state).open_review()?.pull_request.clone();
                self.session
                    .send(Command::Review(ReviewCommand::DeleteComment {
                        pull_request: Box::new(pull_request),
                        id,
                    }));
            }
            FfiCommand::SubmitReview { verdict, summary } => {
                let submit = lock(&self.state).open_review()?.submit(verdict, summary);
                self.session.send(submit);
            }
            FfiCommand::FindAgents => self.session.send(Command::Agent(AgentCommand::FindAgents)),
            FfiCommand::SendToAgent {
                agent,
                target,
                text,
            } => {
                let write = self.write_to_agent(&agent, target, text);
                match write {
                    Ok(write) => self.session.send(write),
                    Err(failure) => self.listener.on_event(FfiEvent::SentToAgent {
                        to: String::new(),
                        is_pasted: false,
                        failure: Some(failure),
                    }),
                }
            }
        }
        Ok(())
    }

    fn write_to_agent(
        &self,
        agent: &str,
        target: FfiCommentTarget,
        text: String,
    ) -> Result<Command, String> {
        let mut guard = lock(&self.state);
        let state = &mut *guard;
        if state.writing_to.is_some() {
            return Err("The last comment is still being sent".into());
        }
        let agent = state.agents.iter().find(|it| agent_id(it) == agent);
        let agent = agent.ok_or("The agent is no longer running")?.clone();
        let rendering = state.rendering.as_ref().ok_or("No diff is shown")?;
        let write = write_comment(
            target,
            text,
            &rendering.diff,
            state.review.as_ref(),
            state.working_tree.tree.files(),
        )?;
        state.writing_to = Some(agent);
        Ok(write)
    }

    fn mark_viewed(&self, path: BString, viewed: bool) -> Result<(), String> {
        let (mark, files) = {
            let mut guard = lock(&self.state);
            let state = &mut *guard;
            let commit_files = state.commit_files.as_ref();
            let node = commit_files
                .and_then(|commit_files| commit_files.tree.node_at(path.as_bstr()))
                .ok_or("file not found in pull request")?;
            let review = state.review.as_mut().ok_or("No pull request is open")?;
            (
                review.mark(node.files(), viewed)?,
                state.commit_files_loaded(),
            )
        };
        if let Some(files) = files {
            self.listener.on_event(files);
        }
        self.listener.on_event(FfiEvent::ViewedMarksChanged {
            is_sending: true,
            failure: None,
        });
        self.session.send(mark);
        Ok(())
    }

    fn toggle_staged(&self, target: BString) -> Result<(), String> {
        let files = {
            let guard = lock(&self.state);
            if guard.snapshot.is_none() {
                return Err(NOT_LOADED.into());
            }
            files_to_stage(&guard.working_tree.tree, target.as_bstr())
        };
        if files.is_empty() {
            return Err("file not found in current status".into());
        }
        self.session
            .send(Command::Change(Change::ToggleStaged(files)));
        Ok(())
    }

    fn lay_out_files(&self, layout: Layout) {
        let (event, command) = {
            let mut guard = lock(&self.state);
            let command = guard.working_tree.lay_out(layout);
            (guard.files_changed(), command)
        };
        if let Some(event) = event {
            self.listener.on_event(event);
        }
        if let Some(command) = command {
            self.session.send(command);
        }
    }

    fn lay_out_commit_files(&self, layout: Layout) {
        let (event, command) = {
            let mut guard = lock(&self.state);
            guard.commit_layout.choose(layout);
            if let Some(shown) = &mut guard.commit_files {
                shown.tree.set_layout(layout);
            }
            let command = guard.order_commit_files();
            (guard.commit_files_loaded(), command)
        };
        if let Some(event) = event {
            self.listener.on_event(event);
        }
        if let Some(command) = command {
            self.session.send(command);
        }
    }

    fn toggle_directory(&self, path: BString) {
        let event = {
            let mut guard = lock(&self.state);
            guard.working_tree.tree.toggle_collapsed_at(path.as_bstr());
            guard.files_changed()
        };
        if let Some(event) = event {
            self.listener.on_event(event);
        }
    }

    fn toggle_commit_directory(&self, path: BString) {
        let event = {
            let mut guard = lock(&self.state);
            if let Some(commit_files) = &mut guard.commit_files {
                commit_files.tree.toggle_collapsed_at(path.as_bstr());
            }
            guard.commit_files_loaded()
        };
        if let Some(event) = event {
            self.listener.on_event(event);
        }
    }

    fn diff_file(&self, target: BString, staged: bool, view: FfiDiffView) {
        let diff = working_tree_diff(&lock(&self.state).working_tree.tree, target.as_bstr());
        // The frontend is about to hear that one that isn't there has gone.
        if let Some((paths, unstaged)) = diff {
            let side = if staged { DiffSide::Staged } else { unstaged };
            self.render(target, paths, Source::Side(side), false, view);
        }
    }

    fn diff_commit_file(
        &self,
        hash: String,
        target: BString,
        view: FfiDiffView,
    ) -> Result<(), String> {
        let (source, paths) = {
            let guard = lock(&self.state);
            let commit_files = guard
                .commit_files
                .as_ref()
                .filter(|commit_files| commit_files.hash == hash)
                .ok_or("commit files have not loaded yet")?;
            let node = commit_files.tree.node_at(target.as_bstr());
            let node = node.ok_or("file not found in commit")?;
            let paths: Arc<[BString]> = commit_files.tree.diff_paths(node).into();
            (guard.source(hash, commit_files.parent.clone()), paths)
        };
        self.render(target, paths, source, false, view);
        Ok(())
    }

    fn render(
        &self,
        path: BString,
        paths: Arc<[BString]>,
        source: Source,
        in_order: bool,
        view: FfiDiffView,
    ) {
        let rows = view.rows.max(10);
        let request = DiffRequest {
            path,
            paths,
            source,
            renderer: view.renderer.map(|renderer| renderer as usize),
            columns: view.columns.max(20),
            rows,
            settings: self.diff_settings,
            in_order,
            generated: view
                .hides_generated
                .map_or(poorgit_core::GeneratedFiles::Show, |hint| {
                    poorgit_core::GeneratedFiles::Hide { hint }
                }),
        };
        let (event, count) = {
            let mut guard = lock(&self.state);
            let range_name = guard.range_name();
            guard.rendering = Some(Rendering {
                id: view.id,
                diff: ShownDiff::new(request.clone(), range_name),
            });
            let count = guard.counted_lines.want(&request);
            (guard.diff_lines_counted(), count)
        };
        if let Some(event) = event {
            self.listener.on_event(event);
        }
        if let Some(count) = count {
            self.session.send(count);
        }
        self.session.send(Command::Render {
            slot: DIFF_SLOT,
            id: view.id,
            request,
            rows_wanted: view.rows_wanted as usize,
        });
    }
}

/// What an event of the session's leads to.
#[derive(Default)]
struct Answer {
    event: Option<FfiEvent>,
    commands: Vec<Command>,
}

impl From<FfiEvent> for Answer {
    fn from(event: FfiEvent) -> Self {
        Self {
            event: Some(event),
            commands: Vec::new(),
        }
    }
}

impl From<Command> for Answer {
    fn from(command: Command) -> Self {
        Self {
            event: None,
            commands: vec![command],
        }
    }
}

/// What to tell the frontend of `event`, and what to do next for it, so that no frontend has to
/// take a review or a comment for an agent through its steps itself.
fn answer_event(event: Event, state: &Mutex<BridgeState>) -> Answer {
    let failed = |message| Answer::from(FfiEvent::Failed { message });
    // No change can start while this is told, so it doesn't wait for `state`.
    if matches!(event, Event::QueueChanged(_)) {
        return Answer::default();
    }
    // Nor can it ask the user this yet.
    if let Event::Asked { question, event } = event {
        let mut answer = answer_event(*event, state);
        answer.commands.push(Command::Answer {
            question,
            change: None,
        });
        return answer;
    }
    let mut guard = lock(state);
    match event {
        // There is nothing to ask the user with, and git waits for an answer. It fails without.
        Event::CredentialRequested(_) => Command::AnswerCredential(String::new()).into(),
        Event::TerminalRequested(_) => Command::TerminalFinished(Err(NO_TERMINAL.into())).into(),
        Event::Review(ReviewEvent::ReviewsLoaded(loaded)) => match loaded {
            Ok(Fetched::Found(loaded)) => {
                let pull_requests = project_pull_requests(&loaded);
                guard.pull_requests = loaded.pull_requests;
                guard.pull_requests_remote = loaded.remote;
                Answer::from(FfiEvent::PullRequestsLoaded {
                    pull_requests,
                    problem: None,
                })
            }
            Ok(Fetched::AskBase(remotes)) => Answer::from(FfiEvent::BaseRemoteNeeded {
                remotes: remotes.into_iter().map(|remote| remote.name).collect(),
            }),
            Ok(Fetched::NoRemotes) => Answer::from(FfiEvent::PullRequestsLoaded {
                pull_requests: Vec::new(),
                problem: Some(guard.forges.no_remotes()),
            }),
            Err(error) => Answer::from(FfiEvent::PullRequestsLoaded {
                pull_requests: Vec::new(),
                problem: Some(error),
            }),
        },
        Event::GithubBaseRemoteSet(Ok(())) => Command::Review(ReviewCommand::LoadReviews).into(),
        Event::Review(ReviewEvent::ReviewCommitsFetched { commits, fetched }) => {
            let Some(review) = &mut guard.review else {
                return Answer::default();
            };
            if !review.fetched(&commits, &fetched) {
                return Answer::default();
            }
            match fetched {
                Ok(FetchedCommits { merge_base, .. }) => {
                    let id = review.pull_request.id.clone();
                    let load = review.load_files();
                    // Kept for the files, which come without it.
                    let files = CommitChanges {
                        parent: Some(merge_base.clone()),
                        files: Vec::new(),
                        versions: BTreeMap::new(),
                    };
                    let order = if guard.shows_files_between(&merge_base, &commits.head) {
                        None
                    } else {
                        guard.set_commit_files(commits.head.clone(), files)
                    };
                    Answer {
                        event: Some(FfiEvent::PullRequestReady {
                            id,
                            head: commits.head,
                            merge_base,
                        }),
                        commands: [load, order].into_iter().flatten().collect(),
                    }
                }
                Err(error) => failed(error),
            }
        }
        Event::Review(ReviewEvent::ReviewFilesLoaded { range, files }) => {
            let state = &mut *guard;
            let review = (state.review.as_mut()).filter(|it| it.range().as_ref() == Some(&range));
            let (Some(review), Some(commit_files)) = (review, &mut state.commit_files) else {
                return Answer::default();
            };
            match files {
                Ok(files) => {
                    commit_files.tree.set_files(files);
                    review.listed = Some(range);
                    Answer {
                        event: guard.commit_files_loaded(),
                        ..Answer::default()
                    }
                }
                Err(error) => failed(error),
            }
        }
        Event::CommitFilesLoaded {
            hash,
            result: Ok(changes),
            ..
        } => {
            if guard.files_wanted != Some(FilesWanted::Commit(hash.clone())) {
                return Answer::default();
            }
            let order = guard.set_commit_files(hash, changes);
            Answer {
                event: guard.commit_files_loaded(),
                commands: order.into_iter().collect(),
            }
        }
        Event::BranchCompared {
            branch,
            result: Ok(compared),
        } => {
            if guard.files_wanted != Some(FilesWanted::Branch(branch.clone())) {
                return Answer::default();
            }
            let Some(compared) = compared else {
                guard.commit_files = None;
                return Answer::from(FfiEvent::BranchCompared {
                    branch,
                    comparison: None,
                });
            };
            let comparison = compared.comparison;
            // A refresh compares again, and keeps the directories collapsed unless an end moved.
            let is_shown = guard.shows_files_between(&comparison.merge_base, &comparison.tip);
            let order = if is_shown {
                None
            } else {
                guard.set_commit_files(comparison.tip.clone(), compared.changes)
            };
            guard.commit_line_counts = Some(CommitLineCounts {
                of: guard.files_wanted.clone(),
                hash: comparison.tip.clone(),
                counts: compared.line_counts,
            });
            let event = guard
                .projected_commit_files()
                .map(|files| FfiEvent::BranchCompared {
                    branch,
                    comparison: Some(FfiBranchComparison {
                        main: short_ref_name(&comparison.main).to_owned(),
                        merge_base: comparison.merge_base,
                        tip: comparison.tip,
                        ahead: comparison.ahead as u32,
                        behind: comparison.behind as u32,
                        files,
                    }),
                });
            Answer {
                event,
                commands: order.into_iter().collect(),
            }
        }
        Event::FilesOrdered { from, to, paths } => Answer {
            event: guard.files_ordered((from, to), paths),
            commands: Vec::new(),
        },
        Event::UncommittedFilesOrdered(paths) => guard.tree_ordered(paths),
        Event::Review(ReviewEvent::ReviewThreadsLoaded { id, threads }) => {
            let state = &mut *guard;
            let review = state.review.as_mut().filter(|it| it.pull_request.id == id);
            let Some(review) = review else {
                return Answer::default();
            };
            match threads {
                Ok(loaded) => {
                    let (threads, remarks) = project_threads(&loaded);
                    review.threads = Some(loaded);
                    FfiEvent::ThreadsLoaded {
                        pull_request: id,
                        threads,
                        remarks,
                        rows: guard.thread_rows(),
                    }
                    .into()
                }
                Err(error) => failed(error),
            }
        }
        Event::Review(ReviewEvent::ViewedFilesLoaded { id, viewed }) => {
            let state = &mut *guard;
            let review = state.review.as_mut().filter(|it| it.pull_request.id == id);
            let Some(review) = review else {
                return Answer::default();
            };
            let (viewed, error) = match viewed {
                Ok(viewed) => (Some(viewed), None),
                Err(error) => (None, Some(error)),
            };
            let commands = review.viewed_loaded(viewed).into_iter().collect();
            match error {
                None => {
                    let is_listed = guard
                        .commit_files
                        .as_ref()
                        .is_some_and(|it| !it.tree.files().is_empty());
                    Answer {
                        event: is_listed.then(|| guard.commit_files_loaded()).flatten(),
                        commands,
                    }
                }
                Some(message) => Answer {
                    event: Some(FfiEvent::Failed { message }),
                    commands,
                },
            }
        }
        Event::Review(ReviewEvent::MarkedViewed { id, marks, result }) => {
            let review = guard.review.as_mut().filter(|it| it.pull_request.id == id);
            let reload = review.and_then(|review| review.marked(marks, result.is_ok()));
            Answer {
                event: Some(FfiEvent::ViewedMarksChanged {
                    is_sending: guard.review.as_ref().is_some_and(Review::is_marking),
                    failure: result.err(),
                }),
                commands: reload.into_iter().collect(),
            }
        }
        // It may be gone already, or submitted.
        Event::Review(ReviewEvent::CommentDeleted(result)) => {
            guard.review_changed(result.err(), true)
        }
        Event::Review(ReviewEvent::Reviewed { result, .. }) => {
            let has_changed = result.is_ok();
            guard.review_changed(result.err(), has_changed)
        }
        Event::Agent(AgentEvent::AgentsFound(found)) => {
            let agents = project_agents(&found);
            guard.agents = found;
            FfiEvent::AgentsFound { agents }.into()
        }
        Event::Agent(AgentEvent::CommentWritten(written)) => {
            match (guard.writing_to.take(), written) {
                (Some(agent), Ok(comment)) => {
                    Command::Agent(AgentCommand::SendComment { agent, comment }).into()
                }
                (agent, Err(failure)) => FfiEvent::SentToAgent {
                    to: agent.map(|agent| agent.name).unwrap_or_default(),
                    is_pasted: false,
                    failure: Some(failure),
                }
                .into(),
                (None, Ok(_)) => Answer::default(),
            }
        }
        Event::Agent(AgentEvent::CommentSent { to, result, .. }) => FfiEvent::SentToAgent {
            to,
            is_pasted: result == Ok(Delivery::Pasted),
            failure: result.err(),
        }
        .into(),
        Event::GithubBaseRemoteSet(Err(error)) => failed(error),
        Event::Refreshed(Ok(snapshot)) => guard.refreshed(*snapshot),
        event => {
            drop(guard);
            Answer {
                event: convert_event(event, state),
                commands: Vec::new(),
            }
        }
    }
}

fn tree_options() -> TreeOptions {
    TreeOptions {
        show_root_item: false,
        ..TreeOptions::default()
    }
}

/// The files to stage or unstage for the row at `path`.
fn files_to_stage(tree: &FileTree, path: &BStr) -> Vec<File> {
    tree.node_at(path)
        .map_or_else(Vec::new, |node| node.files().cloned().collect())
}

/// The paths a diff of the working tree's row at `path` is limited to, and the side its unstaged
/// changes are on.
fn working_tree_diff(tree: &FileTree, path: &BStr) -> Option<(Arc<[BString]>, DiffSide)> {
    let node = tree.node_at(path)?;
    Some((tree.diff_paths(node).into(), node.unstaged_side()))
}

/// The frontend's form of `event`, or `None` for one it has no use for yet. Each of the core's
/// events is named, so that a new one's arm is decided here, though the catch-all for the
/// optional features' events means the compiler doesn't insist.
fn convert_event(event: Event, state: &Mutex<BridgeState>) -> Option<FfiEvent> {
    match event {
        Event::Started(action) => Some(FfiEvent::Started {
            action: action.to_owned(),
        }),
        Event::Staged(Ok(warnings)) => Some(FfiEvent::Staged { warnings }),
        Event::StagedAll(result) => Some(FfiEvent::StagedAll {
            failure: result.err(),
        }),
        Event::BranchDone { op, result } => Some(FfiEvent::BranchDone {
            op,
            failure: result.err(),
        }),
        Event::Committed { op, result } => Some(FfiEvent::Committed {
            op,
            failure: result.err(),
        }),
        Event::Rendered { id, update, .. } => {
            let mut guard = lock(state);
            let rendering = guard.rendering.as_mut();
            let rendering = rendering.filter(|rendering| rendering.id == id)?;
            let update = match update {
                Ok(update) => update,
                Err(message) => return Some(FfiEvent::Failed { message }),
            };
            let from = rendering.diff.update(&update);
            let threads = guard.thread_rows();
            let rendering = guard.rendering.as_ref()?;
            Some(FfiEvent::Rendered {
                update: convert_update(rendering, from, update.done, threads),
            })
        }
        Event::LinesCounted {
            diff,
            result: Ok(counts),
        } => {
            let mut guard = lock(state);
            guard.counted_lines.counted(&diff, counts);
            guard.diff_lines_counted()
        }
        Event::Cancelled(cancelled) => Some(FfiEvent::Cancelled {
            message: cancelled.message()?,
            cancels_commit: (cancelled.changes.iter())
                .any(|change| matches!(change, Change::Commit(_))),
        }),
        Event::RenderNotice(message) => Some(FfiEvent::RenderNotice { message }),
        Event::OrderReady { id, .. } => Some(FfiEvent::DiffOrderReady { id }),
        Event::CommitMessageLoaded {
            hash,
            result: Ok(message),
            ..
        } => Some(FfiEvent::CommitMessageLoaded { hash, message }),
        Event::CommitLineCountsLoaded {
            hash,
            result: Ok(counts),
        } => {
            let mut guard = lock(state);
            if guard.files_wanted != Some(FilesWanted::Commit(hash.clone())) {
                return None;
            }
            let shown = guard
                .commit_files
                .as_ref()
                .is_some_and(|commit_files| commit_files.hash == hash);
            guard.commit_line_counts = Some(CommitLineCounts {
                of: guard.files_wanted.clone(),
                hash,
                counts,
            });
            if shown {
                guard.commit_files_loaded()
            } else {
                None
            }
        }
        Event::Refreshed(Err(error))
        | Event::Staged(Err(error))
        | Event::CommitMessageLoaded {
            result: Err(error), ..
        }
        | Event::CommitFilesLoaded {
            result: Err(error), ..
        }
        | Event::CommitLineCountsLoaded {
            result: Err(error), ..
        }
        | Event::LinesCounted {
            result: Err(error), ..
        }
        | Event::BranchCompared {
            result: Err(error), ..
        } => Some(FfiEvent::Failed { message: error }),
        Event::ConflictsResolved(_)
        | Event::LeftStashed(_)
        | Event::QueueChanged(_)
        | Event::Discarded { .. }
        | Event::WorktreeAdded { .. }
        | Event::BranchCommitsLoaded { .. }
        | Event::FilteredCommitsLoaded { .. }
        | Event::BaseBranchFound { .. }
        | Event::MoveCommitsPlanned { .. }
        | Event::Rebased { .. }
        | Event::MarkedBaseChecked { .. }
        | Event::MergePlanned { .. }
        | Event::RebasePlanned { .. }
        | Event::UnstagedFound { .. }
        | Event::ConflictsLoaded { .. }
        | Event::FileWritten(_)
        | Event::ConflictResolved(_)
        | Event::HookStarted
        | Event::HookFinished { .. }
        | Event::Synced { .. }
        | Event::StashDone { .. }
        | Event::Bisected { .. }
        | Event::SubmoduleDone { .. }
        | Event::TagDone { .. }
        | Event::RemoteDone { .. }
        | Event::Undone { .. }
        | Event::TextRead { .. }
        | Event::FixupBaseFound(_)
        | Event::CommitNamed { .. }
        | Event::RendererProbed { .. } => None,
        // `answer_event`'s own, and the events of the core's optional features, which it has when
        // another crate in the same build turns them on, though this one doesn't.
        _ => None,
    }
}

/// Whether `project_snapshot` makes the same of both, but for the files, which the tree holds.
fn shows_the_same(old: &Snapshot, new: &Snapshot) -> bool {
    old.head == new.head
        && old.branches == new.branches
        && old.commits.commits == new.commits.commits
        && old.commit_limit == new.commit_limit
        && old.operation() == new.operation()
        && old.remotes == new.remotes
        && old.tags == new.tags
}

fn project_snapshot(snapshot: &Snapshot, tree: &FileTree) -> FfiSnapshot {
    let (branch_name, head_hash, is_detached) = match &snapshot.head {
        Head::Branch(name) => {
            let hash = snapshot
                .branches
                .iter()
                .find(|branch| branch.head)
                .map(|branch| branch.hash.clone())
                .unwrap_or_default();
            (name.clone(), hash, false)
        }
        Head::Detached(hash) => (format!("HEAD ({hash})"), hash.clone(), true),
    };

    let branches = snapshot
        .branches
        .iter()
        .map(|branch| {
            let (upstream_name, ahead, behind) = match &branch.upstream {
                Some(upstream) => {
                    let (ahead, behind) = match upstream.status {
                        UpstreamStatus::Tracking { ahead, behind } => (ahead as u32, behind as u32),
                        UpstreamStatus::Gone | UpstreamStatus::NotStored => (0, 0),
                    };
                    (Some(upstream.reference.clone()), ahead, behind)
                }
                None => (None, 0, 0),
            };
            FfiBranch {
                name: branch.name.clone(),
                hash: branch.hash.clone(),
                is_head: branch.head,
                is_detached: branch.detached,
                upstream_name,
                ahead,
                behind,
            }
        })
        .collect();

    // The graph's rows are the commits' after the rebase's todos.
    let todos = todo_count(&snapshot.commits.commits);
    let commits = snapshot
        .commits
        .commits
        .iter()
        .enumerate()
        .map(|(index, commit)| {
            let graph = index
                .checked_sub(todos)
                .map(|row| project_graph_row(snapshot.commits.graph.pipes(row)));
            FfiCommit {
                hash: commit.hash.clone(),
                short_hash: short_hash(&commit.hash).to_owned(),
                author_name: commit.author_name.clone(),
                author_email: commit.author_email.clone(),
                timestamp: commit.timestamp,
                subject: commit.subject.clone(),
                tags: commit.tags.clone(),
                graph,
                parents: commit.parents.clone(),
            }
        })
        .collect();

    let has_more_commits = snapshot
        .commit_limit
        .is_some_and(|limit| snapshot.commits.commits.len() >= limit);

    FfiSnapshot {
        branch_name,
        head_hash,
        is_detached,
        operation: snapshot.operation(),
        files: project_files(tree),
        branches,
        commits,
        has_more_commits,
        remotes: snapshot
            .remotes
            .iter()
            .map(|remote| FfiRemote {
                name: remote.name.clone(),
                url: remote.url.clone(),
                branches: remote
                    .branches
                    .iter()
                    .map(|branch| FfiRemoteBranch {
                        name: branch.name.clone(),
                        hash: branch.hash.clone(),
                    })
                    .collect(),
            })
            .collect(),
        tags: snapshot
            .tags
            .iter()
            .map(|tag| FfiTag {
                name: tag.name.clone(),
                hash: tag.hash.clone(),
                message: tag.message.clone(),
            })
            .collect(),
    }
}

fn project_graph_row(pipes: &[Pipe]) -> FfiGraphRow {
    let (cell, is_merge) = commit_cell(pipes);
    FfiGraphRow {
        commit_cell: cell as u32,
        is_merge,
        pipes: pipes
            .iter()
            .map(|pipe| FfiPipe {
                kind: pipe.kind(),
                start_cell: pipe.start_cell() as u32,
                end_cell: pipe.end_cell() as u32,
                into_first_commit: pipe.start_row().is_none(),
                leads_to_empty_tree: pipe.leads_to_empty_tree(),
            })
            .collect(),
    }
}

fn project_files(tree: &FileTree) -> FfiFiles {
    let rows = tree
        .rows()
        .into_iter()
        .enumerate()
        .map(|(index, row)| {
            let node = row.node;
            let file = node.file.as_ref();
            let staged_status = file
                .map(|entry| status_char(entry.short_status[0]))
                .unwrap_or_default();
            let unstaged_status = file
                .map(|entry| status_char(entry.short_status[1]))
                .unwrap_or_default();
            let path = node.path();
            FfiFileRow {
                index: index as u32,
                path: path.to_owned(),
                display_path: path.to_str_lossy().into_owned(),
                name: Vec::from(row.name()).into_string_lossy(),
                depth: row.depth as u32,
                is_dir: !node.is_file(),
                is_expanded: !node.is_file() && !tree.is_collapsed(node),
                staged_status,
                unstaged_status,
                is_conflicted: file.is_some_and(|entry| entry.has_merge_conflicts()),
                has_staged_changes: node.files().any(File::has_staged_changes),
                has_unstaged_changes: node.files().any(File::has_unstaged_changes),
            }
        })
        .collect();
    FfiFiles {
        layout: tree.layout(),
        file_count: tree.files().len() as u32,
        only_conflicted: tree.status_filter() == Some(StatusFilter::Conflicted),
        has_staged_changes: tree.files().iter().any(File::has_staged_changes),
        has_unstaged_changes: tree.files().iter().any(File::has_unstaged_changes),
        rows,
    }
}

fn project_commit_files(
    commit_files: &CommitFiles,
    line_counts: Option<&BTreeMap<BString, Option<LineCounts>>>,
    review: Option<&Review>,
) -> FfiCommitFiles {
    let tree = &commit_files.tree;
    let rows = tree
        .rows()
        .into_iter()
        .enumerate()
        .map(|(index, row)| {
            let node = row.node;
            let file = node.file.as_ref();
            FfiCommitFileRow {
                index: index as u32,
                path: node.path().to_owned(),
                display_path: node.path().to_str_lossy().into_owned(),
                name: Vec::from(row.name()).into_string_lossy(),
                depth: row.depth as u32,
                is_dir: !node.is_file(),
                is_expanded: !node.is_file() && !tree.is_collapsed(node),
                previous_path: file
                    .and_then(|entry| entry.previous_path.as_ref())
                    .map(|path| path.to_str_lossy().into_owned()),
                status: file
                    .map(|entry| status_char(entry.short_status[0]))
                    .unwrap_or_default(),
                line_counts: line_counts
                    .and_then(|counts| counts.get(node.path()).copied().flatten())
                    .map(FfiLineCounts::from),
                viewed: review.and_then(|review| review.viewed(node.files())),
                is_generated: file.is_some_and(|entry| entry.is_generated),
            }
        })
        .collect();
    FfiCommitFiles {
        hash: commit_files.hash.clone(),
        layout: tree.layout(),
        is_ordered: tree.is_ordered(),
        file_count: tree.files().len() as u32,
        generated_paths: (tree.files().iter())
            .filter(|file| file.is_generated)
            .map(|file| file.path.to_str_lossy().into_owned())
            .collect(),
        rows,
    }
}

fn convert_update(
    rendering: &Rendering,
    from: usize,
    done: bool,
    threads: Vec<FfiThreadRows>,
) -> FfiDiffUpdate {
    let rows = rendering.diff.rows().iter().enumerate().skip(from);
    let rows = rows
        .map(|(index, row)| convert_row(index as u32, row, rendering.place_at(index)))
        .collect();
    FfiDiffUpdate {
        id: rendering.id,
        from: from as u32,
        rows,
        done,
        threads,
    }
}

fn convert_row(index: u32, row: &TermRow, place: Option<FfiRowPlace>) -> FfiDiffRow {
    let line_count = row.height().max(1);
    let lines = (0..line_count)
        .map(|line_index| {
            let spans = row
                .line(line_index)
                .map(|(text, format)| FfiSpan {
                    text: text.to_owned(),
                    style: convert_style(format.style),
                    link: format.link.as_deref().map(str::to_owned),
                })
                .collect();
            let rest_style = row.rest(line_index).map(convert_style);
            FfiDiffLine { spans, rest_style }
        })
        .collect();
    FfiDiffRow {
        index,
        lines,
        place,
    }
}

fn convert_style(style: CellStyle) -> FfiStyle {
    FfiStyle {
        fg: convert_color(style.fg_color),
        bg: convert_color(style.bg_color),
        bold: style.bold,
        italic: style.italic,
        faint: style.faint,
        inverse: style.inverse,
        strikethrough: style.strikethrough,
        underline: style.underline != Underline::None,
    }
}

fn convert_color(color: StyleColor) -> FfiColor {
    match color {
        StyleColor::None => FfiColor::Default,
        StyleColor::Palette(index) => FfiColor::Palette { index: index.0 },
        StyleColor::Rgb(rgb) => FfiColor::Rgb {
            r: rgb.r,
            g: rgb.g,
            b: rgb.b,
        },
    }
}

fn status_char(byte: u8) -> String {
    if byte == b' ' {
        String::new()
    } else {
        (byte as char).to_string()
    }
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc::{Receiver, Sender, channel};
    use std::time::{Duration, Instant};

    use poorgit_git::test_support::{git, isolate};

    use super::*;

    struct Recorder(Mutex<Sender<FfiEvent>>);

    impl SessionListener for Recorder {
        fn on_event(&self, event: FfiEvent) {
            if lock(&self.0).send(event).is_err() {
                // The test has what it waited for.
            }
        }
    }

    fn repository() -> anyhow::Result<tempfile::TempDir> {
        let dir = tempfile::tempdir()?;
        git(dir.path(), &["init", "-q", "-b", "main"])?;
        Ok(dir)
    }

    fn open(dir: &Path) -> anyhow::Result<(Arc<CoreSession>, Receiver<FfiEvent>)> {
        open_with(config::Config::default(), dir, None)
    }

    fn open_with(
        config: config::Config,
        dir: &Path,
        sequence_editor: Option<String>,
    ) -> anyhow::Result<(Arc<CoreSession>, Receiver<FfiEvent>)> {
        isolate();
        let (sender, events) = channel();
        let listener = Box::new(Recorder(Mutex::new(sender)));
        let path = dir.to_string_lossy().into_owned();
        let session = CoreSession::open_with(config, path, sequence_editor, true, listener)
            .map_err(|error| anyhow::anyhow!("{error}"))?;
        Ok((session, events))
    }

    /// What `pick` takes from the first event that it does from.
    fn wait_for<T>(
        events: &Receiver<FfiEvent>,
        pick: impl Fn(FfiEvent) -> Option<T>,
    ) -> anyhow::Result<T> {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            if let Some(picked) = pick(events.recv_timeout(left)?) {
                return Ok(picked);
            }
        }
    }

    /// The text of every row of diff `id`, once all are read.
    fn rendered(events: &Receiver<FfiEvent>, id: u32) -> anyhow::Result<Vec<String>> {
        let mut rows: Vec<String> = Vec::new();
        loop {
            let update = wait_for(events, |event| match event {
                FfiEvent::Rendered { update } if update.id == id => Some(update),
                _ => None,
            })?;
            rows.truncate(update.from as usize);
            rows.extend(update.rows.iter().map(|row| {
                let spans = row.lines.iter().flat_map(|line| &line.spans);
                spans.map(|span| span.text.as_str()).collect()
            }));
            if update.done {
                return Ok(rows);
            }
        }
    }

    fn commit(summary: &str) -> FfiCommand {
        FfiCommand::Commit {
            op: CommitOp::Commit {
                summary: summary.into(),
                description: String::new(),
                skip_hooks: false,
            },
        }
    }

    fn write_script(path: &Path, script: &str) -> anyhow::Result<()> {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::write(path, format!("#!/bin/sh\n{script}\n"))?;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755))?;
        Ok(())
    }

    #[test]
    fn rebases_with_the_sequence_editor_it_is_given() -> anyhow::Result<()> {
        let dir = repository()?;
        for subject in ["one", "two"] {
            git(
                dir.path(),
                &["commit", "-q", "--allow-empty", "-m", subject],
            )?;
        }
        let hash = git(dir.path(), &["rev-parse", "HEAD~1"])?.trim().to_owned();
        let editor = dir.path().join("editor");
        let ran = dir.path().join("ran");
        write_script(&editor, &format!("echo \"$1\" >'{}'", ran.display()))?;
        let editor = editor.to_string_lossy().into_owned();
        let (session, _events) = open_with(config::Config::default(), dir.path(), Some(editor))?;

        session.session.send(Command::Change(Change::Rebase {
            op: poorgit_core::RebaseOp::Reword {
                hash,
                summary: "reworded".into(),
                description: String::new(),
            },
            accepted: Vec::new(),
            head: None,
        }));

        let deadline = Instant::now() + Duration::from_secs(10);
        while std::fs::read_to_string(&ran).unwrap_or_default().trim() != poorgit_git::EDIT_TODO_ARG
        {
            anyhow::ensure!(Instant::now() < deadline, "git never ran the editor");
            std::thread::sleep(Duration::from_millis(10));
        }
        Ok(())
    }

    #[test]
    fn diffs_every_file_in_the_order_they_are_listed() -> anyhow::Result<()> {
        let dir = repository()?;
        let write = |text: &str| {
            ["a", "b"]
                .map(|name| std::fs::write(dir.path().join(name), text))
                .into_iter()
                .collect::<Result<(), _>>()
        };
        write("one\n")?;
        git(dir.path(), &["add", "."])?;
        git(dir.path(), &["commit", "-qm", "files"])?;
        write("two\n")?;
        let hash = git(dir.path(), &["rev-parse", "HEAD"])?.trim().to_owned();
        let mut config = config::Config::default();
        config.git.diff_renderers = vec![config::DiffRenderer {
            file_order_command: r#"echo '{"files": [{"path": "b"}, {"path": "a"}]}'"#.into(),
            ..config::DiffRenderer::default()
        }];
        let (session, events) = open_with(config, dir.path(), None)?;
        let diffed = |id, command: fn(FfiDiffView, String) -> FfiCommand| {
            let view = FfiDiffView {
                id,
                renderer: None,
                columns: 80,
                rows: 40,
                rows_wanted: 400,
                hides_generated: None,
            };
            session.send(command(view, hash.clone()));
            let rows = rendered(&events, id)?;
            let names = rows.iter().filter_map(|row| row.strip_prefix("+++ b/"));
            anyhow::Ok(names.map(str::to_owned).collect::<Vec<_>>())
        };
        let of_commit = |view, hash| FfiCommand::DiffCommit {
            hash,
            parent: None,
            view,
        };
        let uncommitted = |view, _| FfiCommand::DiffFiles {
            staged: false,
            view,
        };

        assert_eq!(diffed(1, of_commit)?, ["b", "a"], "ordered by default");
        let layout = Layout::Tree;
        session.send(FfiCommand::LayOutCommitFiles { layout });
        assert_eq!(diffed(2, of_commit)?, ["a", "b"]);

        assert_eq!(diffed(3, uncommitted)?, ["a", "b"]);
        session.send(FfiCommand::Refresh);
        wait_for(&events, |event| {
            let refreshed = matches!(
                event,
                FfiEvent::Refreshed { .. } | FfiEvent::RefreshedUnchanged
            );
            refreshed.then_some(())
        })?;
        let layout = Layout::Ordered;
        session.send(FfiCommand::LayOutFiles { layout });
        wait_for(&events, |event| match event {
            FfiEvent::FilesChanged { files } => (files.rows.first()?.name == "b").then_some(()),
            _ => None,
        })?;
        assert_eq!(diffed(4, uncommitted)?, ["b", "a"]);
        Ok(())
    }

    #[test]
    fn leaves_generated_files_out_when_asked() -> anyhow::Result<()> {
        let dir = repository()?;
        std::fs::create_dir(dir.path().join("sub"))?;
        for name in ["a", "sub/Cargo.lock"] {
            std::fs::write(dir.path().join(name), "one\n")?;
        }
        git(dir.path(), &["add", "."])?;
        git(dir.path(), &["commit", "-qm", "files"])?;
        let hash = git(dir.path(), &["rev-parse", "HEAD"])?.trim().to_owned();
        let (session, events) = open(dir.path())?;

        session.send(FfiCommand::LoadCommitFiles { hash: hash.clone() });
        let files = wait_for(&events, |event| match event {
            FfiEvent::CommitFilesLoaded { files } => Some(files),
            _ => None,
        })?;
        assert_eq!(files.generated_paths, ["sub/Cargo.lock"]);
        let marked = files.rows.iter().filter(|row| row.is_generated);
        let marked: Vec<_> = marked.map(|row| row.display_path.as_str()).collect();
        assert_eq!(marked, ["sub/Cargo.lock"]);

        let diffed = |id, hides_generated| {
            session.send(FfiCommand::DiffCommit {
                hash: hash.clone(),
                parent: None,
                view: FfiDiffView {
                    id,
                    renderer: None,
                    columns: 80,
                    rows: 40,
                    rows_wanted: 400,
                    hides_generated,
                },
            });
            rendered(&events, id)
        };
        let hidden = diffed(1, Some("look up".to_owned()))?;
        assert_eq!(
            hidden[..2],
            [
                "Generated files not shown (look up):",
                "  sub/Cargo.lock  +1 -0"
            ]
        );
        assert!(hidden.contains(&"+++ b/a".to_owned()));
        assert!(!hidden.contains(&"+++ b/sub/Cargo.lock".to_owned()));
        assert!(diffed(2, None)?.contains(&"+++ b/sub/Cargo.lock".to_owned()));
        Ok(())
    }

    #[test]
    fn signs_a_commit_without_a_terminal() -> anyhow::Result<()> {
        let dir = repository()?;
        let gpg = dir.path().join(".git/gpg");
        write_script(
            &gpg,
            "cat >/dev/null; printf '\\n[GNUPG:] SIG_CREATED \\n' >&2; echo signature",
        )?;
        git(dir.path(), &["config", "commit.gpgSign", "true"])?;
        git(
            dir.path(),
            &["config", "gpg.program", &gpg.to_string_lossy()],
        )?;
        std::fs::write(dir.path().join("a"), "a")?;
        git(dir.path(), &["add", "a"])?;

        let (session, events) = open(dir.path())?;
        session.send(commit("signed"));
        let failure = wait_for(&events, |event| match event {
            FfiEvent::Committed { failure, .. } => Some(failure),
            _ => None,
        })?;
        assert_eq!(failure, None);
        let commit = git(dir.path(), &["cat-file", "commit", "HEAD"])?;
        assert!(commit.contains("gpgsig signature"), "{commit}");
        Ok(())
    }

    #[test]
    fn refuses_what_needs_a_terminal() -> anyhow::Result<()> {
        let dir = repository()?;
        let (session, events) = open(dir.path())?;
        session.send(FfiCommand::Commit {
            op: CommitOp::InEditor {
                message: None,
                skip_hooks: false,
            },
        });
        let failure = wait_for(&events, |event| match event {
            FfiEvent::Committed { failure, .. } => Some(failure),
            _ => None,
        })?;
        assert_eq!(failure.as_deref(), Some(NO_TERMINAL));
        Ok(())
    }

    #[test]
    fn answers_a_review_it_refuses_as_one_that_failed() -> anyhow::Result<()> {
        let dir = repository()?;
        let (session, events) = open(dir.path())?;
        for command in [
            FfiCommand::CommentInReview {
                first_row: 0,
                last_row: 0,
                body: "Why?".into(),
            },
            FfiCommand::ReplyToThread {
                thread: "thread".into(),
                body: "Because".into(),
            },
            FfiCommand::DeleteReviewComment {
                id: "comment".into(),
            },
            FfiCommand::SubmitReview {
                verdict: Verdict::Comment,
                summary: String::new(),
            },
        ] {
            session.send(command);
            let failure = wait_for(&events, |event| match event {
                FfiEvent::ReviewChanged { failure } => Some(failure),
                _ => None,
            })?;
            assert_eq!(failure.as_deref(), Some("No pull request is open"));
        }
        Ok(())
    }

    #[test]
    fn reads_as_many_rows_of_a_diff_as_are_wanted() -> anyhow::Result<()> {
        let dir = repository()?;
        std::fs::write(dir.path().join("a"), "line\n".repeat(2000))?;
        let (session, events) = open(dir.path())?;
        session.send(FfiCommand::DiffFiles {
            staged: false,
            view: FfiDiffView {
                id: 1,
                renderer: None,
                columns: 80,
                rows: 40,
                rows_wanted: 1000,
                hides_generated: None,
            },
        });
        let mut rows = 0;
        while rows < 1000 {
            let (from, more) = wait_for(&events, |event| match event {
                FfiEvent::Rendered { update } => Some((update.from as usize, update.rows.len())),
                _ => None,
            })?;
            rows = from + more;
        }
        Ok(())
    }

    #[test]
    fn closes_without_waiting_for_a_commit() -> anyhow::Result<()> {
        let dir = repository()?;
        let started = dir.path().join(".git/started");
        write_script(
            &dir.path().join(".git/hooks/pre-commit"),
            "touch .git/started; sleep 5",
        )?;
        std::fs::write(dir.path().join("a"), "a")?;
        git(dir.path(), &["add", "a"])?;
        let (session, _events) = open(dir.path())?;
        session.send(commit("slow"));
        let deadline = Instant::now() + Duration::from_secs(4);
        while !started.exists() {
            anyhow::ensure!(Instant::now() < deadline, "the hook didn't start");
            std::thread::sleep(Duration::from_millis(10));
        }
        let closing = Instant::now();
        drop(session);
        assert!(closing.elapsed() < Duration::from_secs(2));
        Ok(())
    }

    #[test]
    fn diffs_a_file_that_the_frontend_has_yet_to_hear_is_hidden_or_gone() -> anyhow::Result<()> {
        let dir = repository()?;
        std::fs::create_dir(dir.path().join("dir"))?;
        for name in ["dir/a", "dir/b"] {
            std::fs::write(dir.path().join(name), "line\n")?;
        }
        let (session, events) = open(dir.path())?;
        session.send(FfiCommand::Refresh);
        wait_for(&events, |event| {
            matches!(event, FfiEvent::Refreshed { .. }).then_some(())
        })?;
        session.send(FfiCommand::ToggleDirectory { path: "dir".into() });
        for (id, path) in [(1, "gone"), (2, "dir/a")] {
            session.send(FfiCommand::DiffFile {
                path: path.into(),
                staged: false,
                view: FfiDiffView {
                    id,
                    renderer: None,
                    columns: 80,
                    rows: 40,
                    rows_wanted: 40,
                    hides_generated: None,
                },
            });
        }
        let answer = wait_for(&events, |event| match event {
            FfiEvent::Rendered { update } => Some(Ok(update.id)),
            FfiEvent::Failed { message } => Some(Err(message)),
            _ => None,
        })?;
        assert_eq!(answer, Ok(2));
        Ok(())
    }

    #[test]
    fn says_which_changes_a_directory_has() {
        let sides = |files| {
            let rows = project_files(&tree(files)).rows;
            let directory = rows.iter().find(|row| row.is_dir);
            directory.map(|row| (row.has_staged_changes, row.has_unstaged_changes))
        };
        let sides = |a, b| sides(vec![file(a, "dir/a"), file(b, "dir/b")]);
        assert_eq!(sides(b"M ", b"A "), Some((true, false)));
        assert_eq!(sides(b" M", b"??"), Some((false, true)));
        assert_eq!(sides(b"M ", b"??"), Some((true, true)));
    }

    fn file(status: &[u8; 2], path: &str) -> File {
        File {
            path: path.into(),
            previous_path: None,
            short_status: *status,
            conflict_marker_size: poorgit_git::MARKER_SIZE,
            is_generated: false,
        }
    }

    fn tree(files: Vec<File>) -> FileTree {
        let mut tree = FileTree::new(tree_options());
        tree.set_files(files);
        tree
    }

    fn state() -> Mutex<BridgeState> {
        Mutex::new(BridgeState::new(Forges::none(), false))
    }

    #[test]
    fn declines_what_it_cannot_ask() {
        let asked = Event::Asked {
            question: 7,
            event: Box::new(Event::BranchDone {
                op: BranchOp::Checkout("gone".into()),
                result: Err(BranchFailure::NotFound),
            }),
        };
        let answer = answer_event(asked, &state());
        assert!(matches!(answer.event, Some(FfiEvent::BranchDone { .. })));
        assert!(matches!(
            answer.commands[..],
            [Command::Answer {
                question: 7,
                change: None
            }]
        ));
    }

    pub(crate) fn refreshed(head: &str, files: Vec<File>) -> Event {
        Event::Refreshed(Ok(Box::new(Snapshot {
            head: Head::Branch(head.into()),
            files,
            commits: poorgit_core::GraphedCommits::default(),
            commit_limit: None,
            branches: Vec::new(),
            remotes: Vec::new(),
            pushes_to_current: false,
            updates_refs: false,
            stash: Vec::new(),
            reflog: Vec::new(),
            tags: Vec::new(),
            rebased_branch: None,
            aborted_merge: None,
            bisect: None,
            stop: None,
            worktrees: Vec::new(),
            submodules: Vec::new(),
        })))
    }

    #[test]
    fn sends_a_snapshot_only_when_what_it_shows_changed() {
        let state = state();
        let sent = |event| {
            let event = answer_event(event, &state).event;
            matches!(event, Some(FfiEvent::Refreshed { .. }))
        };
        assert!(sent(refreshed("main", vec![file(b" M", "a")])));
        assert!(!sent(refreshed("main", vec![file(b" M", "a")])));
        assert!(sent(refreshed("main", vec![file(b"M ", "a")])));
        assert!(sent(refreshed("topic", vec![file(b"M ", "a")])));
    }

    #[test]
    fn sends_the_changed_files_again_once_their_order_comes() -> Result<(), String> {
        let state = state();
        let refresh = || refreshed("main", vec![file(b" M", "a"), file(b" M", "b")]);
        assert!(answer_event(refresh(), &state).commands.is_empty());
        lock(&state).working_tree.tree.set_layout(Layout::Ordered);
        let answer = answer_event(refresh(), &state);
        assert!(matches!(
            answer.commands[..],
            [Command::OrderUncommittedFiles]
        ));
        let ordered = Event::UncommittedFilesOrdered(Ok(vec!["b".into(), "a".into()]));
        let Some(FfiEvent::FilesChanged { files }) = answer_event(ordered, &state).event else {
            return Err("no files".into());
        };
        let names: Vec<_> = files.rows.iter().map(|row| row.name.as_str()).collect();
        assert_eq!(names, ["b", "a"]);
        Ok(())
    }

    #[test]
    fn says_when_it_shows_only_conflicted_files() {
        let mut tree = tree(vec![file(b" M", "a")]);
        assert!(!project_files(&tree).only_conflicted);
        tree.refresh(vec![file(b" M", "a"), file(b"UU", "b")]);
        let files = project_files(&tree);
        assert!(files.only_conflicted);
        assert_eq!((files.rows.len(), files.file_count), (1, 2));
    }

    #[test]
    fn keeps_the_files_asked_for_last_when_an_earlier_ask_answers_after_it() {
        let state = state();
        let loaded = |hash: &str, path: &str| Event::CommitFilesLoaded {
            id: 0,
            hash: hash.into(),
            result: Ok(CommitChanges {
                parent: None,
                files: vec![file(b"M ", path)],
                versions: BTreeMap::new(),
            }),
        };
        lock(&state).files_wanted = Some(FilesWanted::Commit("second".into()));
        assert!(answer_event(loaded("second", "b"), &state).event.is_some());
        assert!(answer_event(loaded("first", "a"), &state).event.is_none());
        let guard = lock(&state);
        let commit_files = guard.commit_files.as_ref();
        assert_eq!(
            commit_files.map(|files| files.hash.as_str()),
            Some("second")
        );
    }

    #[test]
    fn says_which_sides_have_changes() {
        let sides = |files| {
            let files = project_files(&tree(files));
            (files.has_staged_changes, files.has_unstaged_changes)
        };
        assert_eq!(sides(vec![]), (false, false));
        assert_eq!(sides(vec![file(b"M ", "a")]), (true, false));
        assert_eq!(sides(vec![file(b"??", "a")]), (false, true));
        assert_eq!(
            sides(vec![file(b"M ", "a"), file(b" M", "b")]),
            (true, true)
        );
    }

    #[test]
    fn stages_a_directorys_files() {
        let tree = tree(vec![
            file(b" M", "dir/a"),
            file(b" M", "dir/b"),
            file(b" M", "c"),
        ]);
        let staged = files_to_stage(&tree, b"dir".as_bstr());
        let paths: Vec<&BStr> = staged.iter().map(|file| file.path.as_bstr()).collect();
        assert_eq!(paths, ["dir/a", "dir/b"]);
    }

    #[test]
    fn diffs_both_ends_of_a_rename() {
        let tree = tree(vec![File {
            previous_path: Some("old".into()),
            ..file(b"R ", "new")
        }]);
        let paths = working_tree_diff(&tree, b"new".as_bstr()).map(|(paths, _)| paths.to_vec());
        assert_eq!(paths, Some(vec!["new".into(), "old".into()]));
    }
}
