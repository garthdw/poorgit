//! UniFFI bindings of `poorgit-bridge` for non-Rust frontends (such as SwiftUI).

mod review;

use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use poorgit_bridge::{Bridge, Options};
use poorgit_core::wording;
use poorgit_git::bstr::BString;
use poorgit_graph::PipeKind;

pub use review::{
    Checks, FfiAgent, FfiAgents, FfiChangesChoice, FfiChangesKind, FfiComment, FfiCommentTarget,
    FfiOffer, FfiPullRequest, FfiRemark, FfiRowKind, FfiRowPlace, FfiThread, FfiThreadRows,
    RemarkKind, ThreadState, Verdict, ViewedState,
};

uniffi::setup_scaffolding!();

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

// The types that cross as they are. Each is restated for UniFFI, which destructures the real type
// with it, so a restatement that drifts from it fails to compile.

pub type Credential = poorgit_git::Credential;

#[uniffi::remote(Enum)]
pub enum Credential {
    Username,
    Password,
    Passphrase,
    Pin,
    Token,
}

#[uniffi::remote(Enum)]
pub enum PipeKind {
    Terminates,
    Starts,
    Continues,
}

pub type Layout = poorgit_filetree::Layout;

#[uniffi::remote(Enum)]
pub enum Layout {
    Tree,
    Flat,
    Ordered,
}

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
    Checkout(CheckoutOp),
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

pub type CheckoutOp = poorgit_core::CheckoutOp;

#[uniffi::remote(Enum)]
pub enum CheckoutOp {
    Checkout(String),
    ForceCheckout(String),
    CheckoutPrevious,
    CheckoutRemote(String),
    Create { name: String, base: Option<String> },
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

/// What to tell the user of `failure`.
#[uniffi::export]
fn describe_branch_failure(failure: BranchFailure) -> String {
    failure.to_string()
}

/// What `operation` is doing, such as `Rebasing`.
#[uniffi::export]
fn operation_status(operation: Operation) -> String {
    wording::operation_status(operation).to_owned()
}

pub type FfiFileRow = poorgit_bridge::FileRow;

#[uniffi::remote(Record)]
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

pub type FfiBranch = poorgit_bridge::BranchRow;

#[uniffi::remote(Record)]
pub struct FfiBranch {
    pub name: String,
    pub hash: String,
    pub is_head: bool,
    pub is_detached: bool,
    pub upstream_name: Option<String>,
    pub ahead: u32,
    pub behind: u32,
}

pub type FfiCommit = poorgit_bridge::CommitRow;

#[uniffi::remote(Record)]
pub struct FfiCommit {
    pub hash: String,
    pub short_hash: String,
    pub author_name: String,
    pub author_email: String,
    pub timestamp: i64,
    pub subject: String,
    pub tags: Vec<String>,
    pub graph: Option<FfiGraphRow>,
    pub parents: Vec<String>,
}

pub type FfiGraphRow = poorgit_bridge::GraphRow;

#[uniffi::remote(Record)]
pub struct FfiGraphRow {
    pub commit_cell: u32,
    pub is_merge: bool,
    pub pipes: Vec<FfiPipe>,
}

pub type FfiPipe = poorgit_bridge::GraphPipe;

#[uniffi::remote(Record)]
pub struct FfiPipe {
    pub kind: PipeKind,
    pub start_cell: u32,
    pub end_cell: u32,
    pub into_first_commit: bool,
    pub leads_to_empty_tree: bool,
}

pub type FfiRemote = poorgit_bridge::RemoteRow;

#[uniffi::remote(Record)]
pub struct FfiRemote {
    pub name: String,
    pub url: String,
    pub branches: Vec<FfiRemoteBranch>,
}

pub type FfiRemoteBranch = poorgit_bridge::RemoteBranchRow;

#[uniffi::remote(Record)]
pub struct FfiRemoteBranch {
    pub name: String,
    pub hash: String,
}

pub type FfiTag = poorgit_bridge::TagRow;

#[uniffi::remote(Record)]
pub struct FfiTag {
    pub name: String,
    pub hash: String,
    pub message: String,
}

pub type FfiCommitFileRow = poorgit_bridge::CommitFileRow;

#[uniffi::remote(Record)]
pub struct FfiCommitFileRow {
    pub index: u32,
    pub path: BString,
    pub display_path: String,
    pub name: String,
    pub depth: u32,
    pub is_dir: bool,
    pub is_expanded: bool,
    pub previous_path: Option<String>,
    pub status: String,
    pub line_counts: Option<FfiLineCounts>,
    pub viewed: Option<ViewedState>,
    pub is_generated: bool,
}

pub type FfiLineCounts = poorgit_git::LineCounts;

#[uniffi::remote(Record)]
pub struct FfiLineCounts {
    pub added: u64,
    pub deleted: u64,
}

pub type FailureOf = poorgit_bridge::FailureOf;

#[uniffi::remote(Enum)]
pub enum FailureOf {
    Changes { of: ChangesOf },
    Diff { id: u32 },
    Viewing,
    Offering { pull_request: String },
}

pub type ChangesOf = poorgit_bridge::ChangesOf;

#[uniffi::remote(Enum)]
pub enum ChangesOf {
    Commit { hash: String },
    Branch { name: String },
    PullRequest { id: String },
}

pub type FfiCommitFiles = poorgit_bridge::CommitFileRows;

#[uniffi::remote(Record)]
pub struct FfiCommitFiles {
    pub of: ChangesOf,
    pub hash: String,
    pub layout: Layout,
    pub is_ordered: bool,
    pub file_count: u32,
    pub generated_paths: Vec<String>,
    pub conflicting_paths: Vec<String>,
    pub rows: Vec<FfiCommitFileRow>,
}

pub type FfiBranchComparison = poorgit_bridge::ComparisonRows;

#[uniffi::remote(Record)]
pub struct FfiBranchComparison {
    pub main: String,
    pub merge_base: String,
    pub tip: String,
    pub ahead: u32,
    pub behind: u32,
    pub files: FfiCommitFiles,
}

pub type FfiFiles = poorgit_bridge::FileRows;

#[uniffi::remote(Record)]
pub struct FfiFiles {
    pub layout: Layout,
    pub file_count: u32,
    pub only_conflicted: bool,
    pub has_staged_changes: bool,
    pub has_unstaged_changes: bool,
    pub rows: Vec<FfiFileRow>,
}

pub type FfiSnapshot = poorgit_bridge::SnapshotRows;

#[uniffi::remote(Record)]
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

pub type FfiColor = poorgit_bridge::Color;

#[uniffi::remote(Enum)]
pub enum FfiColor {
    Default,
    Palette { index: u8 },
    Rgb { r: u8, g: u8, b: u8 },
}

pub type FfiStyle = poorgit_bridge::Style;

#[uniffi::remote(Record)]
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

pub type FfiSpan = poorgit_bridge::Span;

#[uniffi::remote(Record)]
pub struct FfiSpan {
    pub text: String,
    pub style: FfiStyle,
    pub link: Option<String>,
}

pub type FfiDiffLine = poorgit_bridge::DiffRowLine;

#[uniffi::remote(Record)]
pub struct FfiDiffLine {
    pub spans: Vec<FfiSpan>,
    pub rest_style: Option<FfiStyle>,
}

pub type FfiDiffRow = poorgit_bridge::DiffRow;

#[uniffi::remote(Record)]
pub struct FfiDiffRow {
    pub index: u32,
    pub lines: Vec<FfiDiffLine>,
    pub place: Option<FfiRowPlace>,
}

pub type FfiRowText = poorgit_bridge::RowText;

#[uniffi::remote(Record)]
pub struct FfiRowText {
    pub text: String,
    pub numbers: Vec<u32>,
}

pub type FfiKeptRow = poorgit_bridge::KeptRow;

#[uniffi::remote(Record)]
pub struct FfiKeptRow {
    pub before: u32,
    pub after: u32,
}

/// The row of `before` nearest `row` that `after` still has, the same diff drawn again once its
/// files have changed. `has_gutter` is for a renderer's output, which may have line numbers in it.
#[uniffi::export]
fn nearest_kept_row(
    before: &[FfiRowText],
    after: &[FfiRowText],
    row: u32,
    has_gutter: bool,
) -> Option<FfiKeptRow> {
    poorgit_bridge::nearest_kept_row(before, after, row, has_gutter)
}

pub type FfiDiffView = poorgit_bridge::DiffView;

#[uniffi::remote(Record)]
pub struct FfiDiffView {
    pub slot: u32,
    pub id: u32,
    pub renderer: Option<u32>,
    pub columns: u16,
    pub rows: u16,
    pub rows_wanted: u32,
    pub hides_generated: Option<String>,
}

pub type FfiDiffUpdate = poorgit_bridge::DiffUpdate;

#[uniffi::remote(Record)]
pub struct FfiDiffUpdate {
    pub id: u32,
    pub from: u32,
    pub rows: Vec<FfiDiffRow>,
    pub done: bool,
    pub is_settled: bool,
    pub threads: Vec<FfiThreadRows>,
    pub headed: Vec<FfiHeadedRows>,
}

pub type FfiHeadedRows = poorgit_bridge::HeadedRows;

#[uniffi::remote(Record)]
pub struct FfiHeadedRows {
    pub heading: u32,
    pub first_row: u32,
    pub last_row: u32,
}

pub type FfiDiffThreads = poorgit_bridge::DiffThreads;

#[uniffi::remote(Record)]
pub struct FfiDiffThreads {
    pub diff: u32,
    pub rows: Vec<FfiThreadRows>,
}

pub type FfiCommand = poorgit_bridge::BridgeCommand;

#[uniffi::remote(Enum)]
pub enum FfiCommand {
    Refresh,
    LoadAllCommits,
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
    LoadPullRequestLineCounts {
        id: String,
    },
    CloseChanges {
        of: ChangesOf,
    },
    CompareBranch {
        name: String,
    },
    DiffFile {
        path: BString,
        staged: bool,
        view: FfiDiffView,
    },
    DiffFiles {
        staged: bool,
        view: FfiDiffView,
    },
    DiffCommit {
        of: ChangesOf,
        hash: String,
        parent: Option<String>,
        view: FfiDiffView,
    },
    DiffCommitFile {
        of: ChangesOf,
        hash: String,
        path: BString,
        view: FfiDiffView,
    },
    ReadDiff {
        slot: u32,
        rows: u32,
    },
    StopDiff {
        slot: u32,
    },
    LayOutFiles {
        layout: Layout,
    },
    LayOutCommitFiles {
        layout: Layout,
    },
    ToggleDirectory {
        path: BString,
    },
    ToggleCommitDirectory {
        of: ChangesOf,
        path: BString,
    },
    LoadPullRequests,
    SetBaseRemote {
        name: String,
    },
    AnswerCredential {
        answer: String,
    },
    OpenPullRequest {
        id: String,
    },
    ShowChangesSince {
        pull_request: String,
        since: Option<String>,
    },
    MarkViewed {
        pull_request: String,
        path: BString,
        viewed: bool,
        goes_on: bool,
    },
    FindNextToView {
        pull_request: String,
        after: Option<BString>,
    },
    CommentInReview {
        slot: u32,
        first_row: u32,
        last_row: u32,
        body: String,
    },
    ReplyToThread {
        pull_request: String,
        thread: String,
        body: String,
    },
    DeleteReviewComment {
        pull_request: String,
        id: String,
    },
    SubmitReview {
        pull_request: String,
        verdict: Verdict,
        summary: String,
    },
    LoadStackLink {
        id: String,
    },
    LoadMerges {
        id: String,
    },
    MakeChange {
        offered: u32,
        index: u32,
        message: Option<String>,
    },
    FindAgents,
    SendToAgent {
        agent: String,
        slot: u32,
        target: FfiCommentTarget,
        text: String,
    },
}

pub type FfiEvent = poorgit_bridge::BridgeEvent;

#[uniffi::remote(Enum)]
pub enum FfiEvent {
    Refreshed {
        snapshot: FfiSnapshot,
    },
    RefreshedUnchanged,
    DiffOutdated {
        id: u32,
    },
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
    Cancelled {
        message: String,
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
    DiffLinesCounted {
        id: u32,
        counts: Option<FfiLineCounts>,
        whole: FfiLineCounts,
    },
    RenderNotice {
        message: String,
    },
    DiffOrderReady {
        id: u32,
    },
    CommitMessageLoaded {
        hash: String,
        message: String,
    },
    CommitFilesLoaded {
        files: FfiCommitFiles,
    },
    BranchCompared {
        branch: String,
        comparison: Option<FfiBranchComparison>,
    },
    PullRequestsLoaded {
        pull_requests: Vec<FfiPullRequest>,
        problem: Option<String>,
    },
    BaseRemoteNeeded {
        remotes: Vec<String>,
    },
    CredentialRequested {
        credential: Credential,
    },
    PullRequestReady {
        id: String,
        head: String,
        start: String,
        since: Option<String>,
        choices: Vec<FfiChangesChoice>,
    },
    ThreadsLoaded {
        pull_request: String,
        threads: Vec<FfiThread>,
        remarks: Vec<FfiRemark>,
        rows: Vec<FfiDiffThreads>,
    },
    ViewedMarksChanged {
        pull_request: String,
        is_sending: bool,
        failure: Option<String>,
    },
    NextToView {
        pull_request: String,
        path: Option<BString>,
    },
    ReviewChanged {
        done: Option<String>,
        failure: Option<String>,
    },
    ChangesOffered {
        id: u32,
        pull_request: String,
        title: String,
        offers: Vec<FfiOffer>,
    },
    AgentsFound {
        agents: FfiAgents,
    },
    SentToAgent {
        to: String,
        is_pasted: bool,
        failure: Option<String>,
    },
    Failed {
        of: Option<FailureOf>,
        message: String,
    },
}

#[uniffi::export(callback_interface)]
pub trait SessionListener: Send + Sync {
    fn on_event(&self, event: FfiEvent);
}

#[derive(uniffi::Object)]
pub struct CoreSession(Bridge);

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
        let options = Options {
            sequence_editor: sequence_editor.map(PathBuf::from),
            is_dark,
            follows_repository: true,
            asks_for_credentials: false,
        };
        let on_event = move |event| listener.on_event(event);
        Bridge::open(Path::new(&repo_path), options, on_event)
            .map(|bridge| Arc::new(Self(bridge)))
            .map_err(|error| FfiError::Message(format!("{error:#}")))
    }

    /// The names of the diff renderers in the user's config, which `FfiDiffView` picks from.
    pub fn renderers(&self) -> Vec<String> {
        self.0.renderers().to_vec()
    }

    /// Whether a diff renderer has a `fileOrderCommand`, for `Layout::Ordered`.
    pub fn can_order_files(&self) -> bool {
        self.0.can_order_files()
    }

    /// Waits until the marks on viewed files that are held back are sent, for when the app quits.
    pub fn finish_viewed_marks(&self) {
        self.0.finish_viewed_marks();
    }

    pub fn send(&self, command: FfiCommand) {
        self.0.send(command);
    }
}
