//! What a frontend that isn't written in Rust needs over the core, however it is reached.
//!
//! Owns the Tokio runtime and a core-side projection of `Snapshot` + `FileTree`
//! so the frontend stays a thin view over ready-to-render rows.

mod offers;
mod review;

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock, PoisonError, Weak};

use anyhow::{Context as _, Result};
use poorgit_agents::{Agent, Agents, Delivery};
use poorgit_config as config;
use poorgit_core::reviews::{Commits, Loaded, Rechecks, TIME_TO_RECHECK};
use poorgit_core::{
    AgentCommand, AgentEvent, BranchFailure, BranchOp, Change, Command, CommitLayout, CommitOp,
    CountedDiff, CountedLines, DiffRange, DiffRequest, DiffSettings, Event, FetchTimes,
    FetchedCommits, FileLineCounts, Review, ReviewCommand, ReviewEvent, Session, Settings,
    ShownDiff, Snapshot, Source, WantedOrder, WorkingTreeFiles, merging, todo_count,
};
use poorgit_diff::{AlignedRow, Alignment};
use poorgit_filetree::{FileTree, Layout, Options as TreeOptions, StatusFilter};
use poorgit_git::bstr::{BStr, BString, ByteSlice, ByteVec};
use poorgit_git::{
    CommitChanges, Credential, DiffSide, File, GitProgram, Head, LineCounts, Operation, Repo,
    UpstreamStatus, short_hash, short_ref_name,
};
use poorgit_graph::{Pipe, PipeKind, commit_cell};
use poorgit_hosting::forge::{Fetched, Forges};
use poorgit_hosting::pull_request::{
    MergeOffer, ReviewChange, ReviewRequest, Reviewable, Verdict, ViewedState, likely_below,
};
use poorgit_term::{Color as CellColor, Row as TermRow, Style as CellStyle, Underline};
use tokio::runtime::Runtime;

use offers::Offered;
pub use offers::{Offer, Question};
pub use review::{
    AgentRow, AgentRows, ChangesChoice, ChangesKind, CommentTarget, ListPlace, PullRequestRow,
    ReviewComment, ReviewRemark, ReviewThread, RowKind, RowPlace, StackPlace, ThreadRows,
};
use review::{
    Rendering, agent_id, project_agents, project_pull_requests, project_thread_rows,
    project_threads, write_comment,
};

const NOT_LOADED: &str = "repository has not loaded yet";
const NO_DIFF: &str = "No diff is shown";
const NOT_A_PULL_REQUEST: &str = "The diff shown isn't of a pull request that is open";
const NO_TERMINAL: &str = "This needs a terminal, which the app doesn't have";

#[derive(Debug, Clone)]
pub struct FileRow {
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

#[derive(Debug, Clone)]
pub struct BranchRow {
    pub name: String,
    pub hash: String,
    pub is_head: bool,
    pub is_detached: bool,
    pub upstream_name: Option<String>,
    pub ahead: u32,
    pub behind: u32,
}

#[derive(Debug, Clone)]
pub struct CommitRow {
    pub hash: String,
    pub short_hash: String,
    pub author_name: String,
    pub author_email: String,
    pub timestamp: i64,
    pub subject: String,
    pub tags: Vec<String>,
    /// `None` for a todo of the rebase under way, which the graph leaves out.
    pub graph: Option<GraphRow>,
    /// Whole hashes, the first parent first.
    pub parents: Vec<String>,
}

/// A commit's row of the commit graph, in cells counted from the left.
#[derive(Debug, Clone)]
pub struct GraphRow {
    pub commit_cell: u32,
    pub is_merge: bool,
    pub pipes: Vec<GraphPipe>,
}

#[derive(Debug, Clone)]
pub struct GraphPipe {
    pub kind: PipeKind,
    pub start_cell: u32,
    pub end_cell: u32,
    /// Whether it is the line into the first commit, which starts at no commit.
    pub into_first_commit: bool,
    /// Whether it leads from a root commit to the empty tree, which has no line.
    pub leads_to_empty_tree: bool,
}

#[derive(Debug, Clone)]
pub struct RemoteRow {
    pub name: String,
    pub url: String,
    pub branches: Vec<RemoteBranchRow>,
}

#[derive(Debug, Clone)]
pub struct RemoteBranchRow {
    /// Its name on the remote, such as `main`.
    pub name: String,
    pub hash: String,
}

#[derive(Debug, Clone)]
pub struct TagRow {
    pub name: String,
    pub hash: String,
    pub message: String,
}

#[derive(Debug, Clone)]
pub struct CommitFileRow {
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
    pub line_counts: Option<LineCounts>,
    /// Whether the user has viewed it, for a pull request's file, or all the files in a
    /// directory. `None` until that is loaded.
    pub viewed: Option<ViewedState>,
    pub is_generated: bool,
}

/// Whose changes a frontend has open. It can have several, each until `BridgeCommand::CloseChanges`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum ChangesOf {
    Commit { hash: String },
    Branch { name: String },
    PullRequest { id: String },
}

#[derive(Debug, Clone)]
pub struct CommitFileRows {
    pub of: ChangesOf,
    pub hash: String,
    pub layout: Layout,
    /// Whether they are in the order of a renderer, rather than waiting for it.
    pub is_ordered: bool,
    /// How many files the commit changes, collapsed directories' included.
    pub file_count: u32,
    /// The generated ones, collapsed directories' included, as `ReviewThread::path` has them.
    pub generated_paths: Vec<String>,
    /// Those of all that conflict in a pull request, once they are found, as
    /// `ReviewThread::path` has them.
    pub conflicting_paths: Vec<String>,
    pub rows: Vec<CommitFileRow>,
}

/// How a branch has moved on from the main branch it came from, and the files it changes since
/// they split, as a commit's files with the merge base as the parent.
#[derive(Debug, Clone)]
pub struct ComparisonRows {
    /// The main branch's short name, such as `main` or `origin/main`.
    pub main: String,
    pub merge_base: String,
    pub tip: String,
    pub ahead: u32,
    pub behind: u32,
    pub files: CommitFileRows,
}

#[derive(Debug, Clone)]
pub struct FileRows {
    pub layout: Layout,
    /// How many files have changes, collapsed directories' included.
    pub file_count: u32,
    /// Whether the rows leave out files without conflicts, until all conflicts are resolved.
    pub only_conflicted: bool,
    /// Whether any file has staged changes, for `DiffFiles` to have some to show.
    pub has_staged_changes: bool,
    pub has_unstaged_changes: bool,
    pub rows: Vec<FileRow>,
}

#[derive(Debug, Clone)]
pub struct SnapshotRows {
    pub branch_name: String,
    pub head_hash: String,
    pub is_detached: bool,
    pub operation: Option<Operation>,
    pub files: FileRows,
    pub branches: Vec<BranchRow>,
    pub commits: Vec<CommitRow>,
    pub has_more_commits: bool,
    pub remotes: Vec<RemoteRow>,
    pub tags: Vec<TagRow>,
}

#[derive(Debug, Clone)]
pub enum Color {
    Default,
    Palette { index: u8 },
    Rgb { r: u8, g: u8, b: u8 },
}

#[derive(Debug, Clone)]
pub struct Style {
    pub fg: Color,
    pub bg: Color,
    pub bold: bool,
    pub italic: bool,
    pub faint: bool,
    pub inverse: bool,
    pub strikethrough: bool,
    pub underline: bool,
}

#[derive(Debug, Clone)]
pub struct Span {
    pub text: String,
    pub style: Style,
    pub link: Option<String>,
}

#[derive(Debug, Clone)]
pub struct DiffRowLine {
    pub spans: Vec<Span>,
    pub rest_style: Option<Style>,
}

#[derive(Debug, Clone)]
pub struct DiffRow {
    pub index: u32,
    pub lines: Vec<DiffRowLine>,
    /// What it shows, or `None` for one that is no line of a file.
    pub place: Option<RowPlace>,
}

/// What to find a row of a diff by once its files have changed.
#[derive(Debug, Clone)]
pub struct RowText {
    pub text: String,
    /// Those of the line it shows, in the new file and the old.
    pub numbers: Vec<u32>,
}

/// A row of a diff, and where it is once the diff is drawn again.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KeptRow {
    pub before: u32,
    pub after: u32,
}

/// The row of `before` nearest `row` that `after` still has, the same diff drawn again once its
/// files have changed. `has_gutter` says whether a renderer may have printed line numbers in the
/// text, which git doesn't.
pub fn nearest_kept_row(
    before: &[RowText],
    after: &[RowText],
    row: u32,
    has_gutter: bool,
) -> Option<KeptRow> {
    let aligned = |row| aligned_row(row, has_gutter);
    let alignment = Alignment::new(before.iter().map(aligned), after.iter().map(aligned));
    let (before, after) = alignment.nearest(row as usize)?;
    Some(KeptRow {
        before: u32::try_from(before).ok()?,
        after: u32::try_from(after).ok()?,
    })
}

fn aligned_row(row: &RowText, has_gutter: bool) -> AlignedRow<'_> {
    AlignedRow {
        text: &row.text,
        numbers: row.numbers.clone(),
        has_gutter,
    }
}

/// What couldn't be loaded or done.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FailureOf {
    Changes {
        of: ChangesOf,
    },
    /// The diff with this id.
    Diff {
        id: u32,
    },
    /// `ShowChangesSince`, `MarkViewed` or `FindNextToView`, which the user asked for.
    Viewing,
    /// What can be offered for this pull request: `LoadStackLink` or `LoadMerges`.
    Offering {
        pull_request: String,
    },
}

/// How a diff is to be drawn.
#[derive(Debug, Clone)]
pub struct DiffView {
    /// Where the frontend shows it, in place of the diff that was there. One that shows a single
    /// diff at a time needs one slot.
    pub slot: u32,
    /// The frontend's name for the diff, which its updates have, to tell them from those of one
    /// asked for before.
    pub id: u32,
    /// Which of `Bridge::renderers` draws it, or `None` for git's own.
    pub renderer: Option<u32>,
    pub columns: u16,
    pub rows: u16,
    /// How many rows to read before waiting to be asked for more.
    pub rows_wanted: u32,
    /// Leaves generated files out of a diff between commits, naming them above it with this on how
    /// to have them shown.
    pub hides_generated: Option<String>,
}

#[derive(Debug, Clone)]
pub struct DiffUpdate {
    /// That of the `DiffView` it was asked for with.
    pub id: u32,
    pub from: u32,
    pub rows: Vec<DiffRow>,
    pub done: bool,
    /// Whether it stays as it is until its files change, so that it can be read on ahead of the
    /// view. Another is outdated by each refresh.
    pub is_settled: bool,
    /// Where the threads of the pull request it is of are in all that was read so far.
    pub threads: Vec<ThreadRows>,
    /// The rows under each heading that a renderer gives an entity, in all that was read so far.
    pub headed: Vec<HeadedRows>,
}

/// The rows of an entity, from the first to the last, and the one that heads it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HeadedRows {
    pub heading: u32,
    pub first_row: u32,
    pub last_row: u32,
}

/// Where the threads of a pull request are in a diff of it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiffThreads {
    /// The diff's id.
    pub diff: u32,
    pub rows: Vec<ThreadRows>,
}

/// What the frontend asks: the core's commands, and the bridge's own for the file trees, which each
/// frontend keeps for itself.
#[derive(Debug)]
pub enum BridgeCommand {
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
    /// Opens the changes of commit `hash`, and loads their files.
    LoadCommitFiles {
        hash: String,
    },
    /// Counts the lines that each file of a commit that is open adds and deletes.
    LoadCommitLineCounts {
        hash: String,
    },
    /// Counts the lines that each file of a pull request adds and deletes, once `PullRequestReady`
    /// has said which commits it is between.
    LoadPullRequestLineCounts {
        id: String,
    },
    /// Forgets the files and the review of what was open.
    CloseChanges {
        of: ChangesOf,
    },
    /// Opens the changes of local branch `name`, comparing it with the main branch it came from.
    /// `DiffCommit` and `DiffCommitFile` diff them from the merge base to the branch.
    CompareBranch {
        name: String,
    },
    DiffFile {
        path: BString,
        staged: bool,
        view: DiffView,
    },
    /// Diffs the staged changes of every file, or else the unstaged ones, untracked files' included.
    DiffFiles {
        staged: bool,
        view: DiffView,
    },
    /// Diffs every file of the changes open that end at commit `hash`, against `parent`: its first
    /// parent, `None` for a root commit, or the merge base of a branch or pull request. It is
    /// without `git show`'s header, which the frontend shows itself.
    DiffCommit {
        of: ChangesOf,
        hash: String,
        parent: Option<String>,
        view: DiffView,
    },
    /// Diffs the file or directory at `path` of the changes open, whose files were loaded.
    DiffCommitFile {
        of: ChangesOf,
        hash: String,
        path: BString,
        view: DiffView,
    },
    /// Reads the diff in `slot` through row `rows`, for a frontend scrolled near its end.
    ReadDiff {
        slot: u32,
        rows: u32,
    },
    /// Stops reading the diff in `slot`, and forgets it.
    StopDiff {
        slot: u32,
    },
    /// Lays out the files with uncommitted changes. `Layout::Ordered`, here and in
    /// `LayOutCommitFiles`, is only for where `Bridge::can_order_files`.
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
        of: ChangesOf,
        path: BString,
    },
    /// Lists the open pull requests, once a refresh has read the remotes.
    LoadPullRequests,
    /// Chooses the remote that pull requests go into, of those `BaseRemoteNeeded` gave, and lists
    /// them.
    SetBaseRemote {
        name: String,
    },
    /// Answers the latest `CredentialRequested`, or with nothing has git fail.
    AnswerCredential {
        answer: String,
    },
    /// Opens a pull request listed, loading its files, threads and viewed marks, or loads them again
    /// if it is open. Its files come as a commit's, from the merge base to its head.
    OpenPullRequest {
        id: String,
    },
    /// Shows only the changes of a pull request that is open since its head was the commit `since`,
    /// as a `ChangesChoice` has it, or all of them, answered by `PullRequestReady`.
    ShowChangesSince {
        pull_request: String,
        since: Option<String>,
    },
    /// Marks the file or directory at `path` of a pull request that is open.
    MarkViewed {
        pull_request: String,
        path: BString,
        viewed: bool,
        /// Whether to go on to the next file to view, which `NextToView` then gives.
        goes_on: bool,
    },
    /// Finds the next file to view in a pull request that is open, after the file at `after` or
    /// from the first in a directory there, answered by `NextToView`.
    FindNextToView {
        pull_request: String,
        after: Option<BString>,
    },
    /// Adds a comment on rows of the diff in `slot` to the pending review of its pull request.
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
    /// Finds how to put a pull request listed in a stack with those that it builds on, answered by
    /// `ChangesOffered`, or `Failed` with why it can't be.
    LoadStackLink {
        id: String,
    },
    /// Finds how a pull request listed can be merged, now or once it is ready, answered as
    /// `LoadStackLink` is.
    LoadMerges {
        id: String,
    },
    /// Makes one of the changes that `ChangesOffered` gave with this ID, by its index there,
    /// answered by `ReviewChanged`.
    MakeChange {
        offered: u32,
        index: u32,
        /// What the user made of `Question::message`.
        message: Option<String>,
    },
    FindAgents,
    /// Gives a comment on the diff in `slot` to the agent that `AgentsFound` listed by this id.
    SendToAgent {
        agent: String,
        slot: u32,
        target: CommentTarget,
        text: String,
    },
}

/// What the session tells the frontend. A core event whose result is `Result<(), E>` carries
/// `failure: Option<E>`; one with a value to give is sent only on success, and `Failed` otherwise.
#[derive(Debug)]
pub enum BridgeEvent {
    Refreshed {
        snapshot: SnapshotRows,
    },
    /// A refresh found nothing changed in the snapshot.
    RefreshedUnchanged,
    /// The refresh just told of found that the files in diff `id` may have changed.
    DiffOutdated {
        id: u32,
    },
    /// The working tree's files, sent again when their tree changes shape.
    FilesChanged {
        files: FileRows,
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
        update: DiffUpdate,
    },
    /// How many lines diff `id` adds and deletes, `None` where its files are all binary, and how
    /// many the diff of every file between the same commits does. Neither counts generated files
    /// that the diff leaves out.
    DiffLinesCounted {
        id: u32,
        counts: Option<LineCounts>,
        whole: LineCounts,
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
        files: CommitFileRows,
    },
    /// Local branch `branch` compared with its main branch, `None` without one.
    BranchCompared {
        branch: String,
        comparison: Option<ComparisonRows>,
    },
    /// The open pull requests, the last updated first but for those that go together, or why there are none to list. It comes
    /// again by itself while the hosting service has yet to say which conflict, and once one is
    /// changed over the bridge. One that is open is loaded again if its commits changed.
    PullRequestsLoaded {
        pull_requests: Vec<PullRequestRow>,
        problem: Option<String>,
    },
    /// Which of `remotes` pull requests go into isn't known, for `SetBaseRemote` to say.
    BaseRemoteNeeded {
        remotes: Vec<String>,
    },
    /// Git waits for the user to say this, for `AnswerCredential`.
    CredentialRequested {
        credential: Credential,
    },
    /// The commits a pull request's diff is between, once both are fetched, and again for each
    /// `ShowChangesSince`. Its files come after it.
    PullRequestReady {
        id: String,
        head: String,
        /// The merge base, unless only some changes are shown.
        start: String,
        /// What `ShowChangesSince` was given for the changes shown.
        since: Option<String>,
        /// Which changes the user can choose to show, all of them first.
        choices: Vec<ChangesChoice>,
    },
    ThreadsLoaded {
        pull_request: String,
        threads: Vec<ReviewThread>,
        remarks: Vec<ReviewRemark>,
        /// Where they are in the diffs shown of the pull request.
        rows: Vec<DiffThreads>,
    },
    /// Whether marks on the viewed files of a pull request are yet to be made on its hosting service,
    /// and why the last ones couldn't be.
    ViewedMarksChanged {
        pull_request: String,
        is_sending: bool,
        failure: Option<String>,
    },
    /// The next file to view in a pull request, or `None` once the user has viewed them all.
    NextToView {
        pull_request: String,
        path: Option<BString>,
    },
    /// The pending review of a pull request was changed or submitted, or `MakeChange` was done.
    ReviewChanged {
        /// What was done, to tell the user, but for deleting a comment.
        done: Option<String>,
        failure: Option<String>,
    },
    /// What can be done with a pull request, for the user to choose from and confirm.
    ChangesOffered {
        /// What to give `MakeChange` to make one of them.
        id: u32,
        pull_request: String,
        /// What to have the user choose one with, if there are several.
        title: String,
        offers: Vec<Offer>,
    },
    AgentsFound {
        agents: AgentRows,
    },
    /// The comment was given to the agent named `to`, or only typed in its prompt if
    /// `is_pasted`.
    SentToAgent {
        to: String,
        is_pasted: bool,
        failure: Option<String>,
    },
    Failed {
        /// `None` for what the frontend doesn't wait for.
        of: Option<FailureOf>,
        message: String,
    },
}

impl BridgeEvent {
    fn failed_to_load(of: ChangesOf, message: String) -> Self {
        Self::Failed {
            of: Some(FailureOf::Changes { of }),
            message,
        }
    }

    fn cant_offer(pull_request: String, message: String) -> Self {
        Self::Failed {
            of: Some(FailureOf::Offering { pull_request }),
            message,
        }
    }
}

struct BridgeState {
    /// The latest refresh's, but for its files, which `working_tree` holds.
    snapshot: Option<Snapshot>,
    working_tree: WorkingTreeFiles,
    commit_layout: CommitLayout,
    can_order_files: bool,
    asks_for_credentials: bool,
    /// What the frontend has opened and not closed. Commands run at once and can answer late, so an
    /// answer for any other is dropped.
    open: BTreeMap<ChangesOf, OpenChanges>,
    /// By their slots.
    diffs: BTreeMap<u32, Rendering>,
    forges: Forges,
    /// The open pull requests listed last, and the remote they go into.
    pull_requests: Vec<Reviewable>,
    pull_requests_remote: String,
    rechecks: Rechecks,
    /// All that `BridgeEvent::ChangesOffered` gave, by its ID, as the user may take long to choose.
    offered: Vec<Offered>,
    agents: Agents,
    /// Who the comment being written is for.
    writing_to: Option<Agent>,
}

#[derive(Default)]
struct OpenChanges {
    files: Option<CommitFiles>,
    /// They may be loaded before or after the files. A pull request's are only here once asked for,
    /// and empty until they are counted.
    line_counts: Option<CommitLineCounts>,
    /// Those of the diffs of them.
    counted_lines: CountedLines,
    /// Only a pull request has one.
    review: Option<Review>,
}

impl BridgeState {
    fn new(forges: Forges, can_order_files: bool) -> Self {
        Self {
            snapshot: None,
            working_tree: WorkingTreeFiles::new(tree_options()),
            commit_layout: CommitLayout::default(),
            can_order_files,
            asks_for_credentials: false,
            open: BTreeMap::new(),
            diffs: BTreeMap::new(),
            forges,
            pull_requests: Vec::new(),
            pull_requests_remote: String::new(),
            rechecks: Rechecks::default(),
            offered: Vec::new(),
            agents: Agents::default(),
            writing_to: None,
        }
    }

    fn pull_requests_loaded(&mut self, loaded: Loaded) -> Answer {
        let mut answer = Answer::from(BridgeEvent::PullRequestsLoaded {
            pull_requests: project_pull_requests(&loaded),
            problem: None,
        });
        self.pull_requests = loaded.pull_requests;
        self.pull_requests_remote = loaded.remote;
        answer.rechecks = self.rechecks.start(&self.pull_requests);
        for pull_request in self.pull_requests.clone() {
            let id = pull_request.id.clone();
            let of = ChangesOf::PullRequest { id: id.clone() };
            let remote = self.pull_requests_remote.clone();
            let Some(review) = self.review_mut(&of) else {
                continue;
            };
            let commits = review.commits.clone();
            let conflicting = review.conflicting_files().cloned();
            review.reopen(pull_request, remote);
            if review.commits != commits {
                answer.commands.extend(self.load_pull_request(id));
                continue;
            }
            let load_conflicts = review.load_conflicts();
            answer.commands.extend(load_conflicts);
            if review.conflicting_files() != conflicting.as_ref() {
                answer.events.extend(self.commit_files_loaded(&of));
            }
        }
        answer
    }

    fn open_pull_request(&mut self, id: String) -> Result<Vec<Command>, String> {
        let pull_request = self.listed(&id)?.clone();
        let remote = self.pull_requests_remote.clone();
        let of = ChangesOf::PullRequest { id: id.clone() };
        let open = self.open.entry(of).or_default();
        match &mut open.review {
            Some(review) => {
                review.reopen(pull_request, remote);
                review.retry_commits();
            }
            None => open.review = Some(Review::new(pull_request, remote)),
        }
        Ok(self.load_pull_request(id))
    }

    /// Loads the files, threads and viewed marks of pull request `id`, which is open.
    fn load_pull_request(&mut self, id: String) -> Vec<Command> {
        let Some(review) = self.review_mut(&ChangesOf::PullRequest { id }) else {
            return Vec::new();
        };
        let load = [
            review.fetch_commits(),
            Command::Review(ReviewCommand::LoadReviewThreads(Box::new(
                review.pull_request.clone(),
            ))),
        ];
        load.into_iter().chain(review.load_viewed()).collect()
    }

    fn listed(&self, id: &str) -> Result<&Reviewable, String> {
        (self.pull_requests.iter())
            .find(|it| it.id == id)
            .ok_or_else(|| "The pull request is no longer among the open ones".into())
    }

    /// Offers the user to change `pull_request`, by one of `offers`.
    fn offer(
        &mut self,
        pull_request: Reviewable,
        title: String,
        offers: Vec<(Offer, ReviewChange)>,
    ) -> BridgeEvent {
        let (offers, changes) = offers.into_iter().unzip();
        let event = BridgeEvent::ChangesOffered {
            id: self.offered.len() as u32,
            pull_request: pull_request.id.clone(),
            title,
            offers,
        };
        self.offered.push(Offered {
            pull_request,
            changes,
        });
        event
    }

    /// Offers how to merge `pull_request`, or says why it can't be merged.
    fn offer_merges(
        &mut self,
        pull_request: Reviewable,
        merges: Result<MergeOffer, String>,
    ) -> Answer {
        let mut has_moved = false;
        let (title, offers) = match merges {
            Ok(MergeOffer::Ways(merges)) => {
                let listed = &self.pull_requests;
                let first = merges.first();
                has_moved = first.is_some_and(|it| merging::has_moved(listed, &pull_request, it));
                let title = first.map(|it| merging::merges_title(listed, &pull_request, it));
                let offers = merging::merge_offers(listed, &pull_request, merges);
                (title.unwrap_or_default(), offers)
            }
            Ok(MergeOffer::TurnOffAutoMerge(auto_merge)) => {
                let offer = merging::turning_off_offer(auto_merge);
                (offer.0.label.clone(), vec![offer])
            }
            Err(message) => return BridgeEvent::cant_offer(pull_request.id, message).into(),
        };
        let reload = has_moved.then_some(Command::Review(ReviewCommand::LoadReviews));
        Answer::new([self.offer(pull_request, title, offers)], reload)
    }

    fn make_change(
        &self,
        offered: u32,
        index: u32,
        message: Option<String>,
    ) -> Result<Command, String> {
        let offered = self.offered.get(offered as usize);
        let (pull_request, change) = offered
            .and_then(|it| Some((&it.pull_request, it.changes.get(index as usize)?)))
            .ok_or("That wasn't offered")?;
        let mut change = change.clone();
        if let (ReviewChange::Merge(merge), Some(text)) = (&mut change, message) {
            if text.trim().is_empty() {
                return Err("The commit needs a message".into());
            }
            merge.message = Some(merging::written_message(text.trim()));
        }
        Ok(Command::Review(ReviewCommand::Submit(Box::new(
            ReviewRequest {
                pull_request: pull_request.clone(),
                change,
            },
        ))))
    }

    fn review(&self, id: String) -> Result<&Review, String> {
        self.open
            .get(&ChangesOf::PullRequest { id })
            .and_then(|open| open.review.as_ref())
            .ok_or_else(|| "The pull request isn't open".into())
    }

    fn review_mut(&mut self, of: &ChangesOf) -> Option<&mut Review> {
        self.open.get_mut(of)?.review.as_mut()
    }

    /// The review of the pull request that `shown` is of.
    fn review_of(&self, shown: &Rendering) -> Option<&Review> {
        self.open.get(shown.of.as_ref()?)?.review.as_ref()
    }

    /// Tells of a change to pull request `id` or to the review of it, and loads what it may have
    /// changed.
    fn review_changed(
        &mut self,
        id: String,
        done: Option<String>,
        failure: Option<String>,
        may_have_changed: bool,
    ) -> Answer {
        let mut answer = Answer::from(BridgeEvent::ReviewChanged { done, failure });
        if may_have_changed {
            let review = self.review(id).ok();
            let threads = review.map(|review| {
                let pull_request = Box::new(review.pull_request.clone());
                Command::Review(ReviewCommand::LoadReviewThreads(pull_request))
            });
            answer.commands.extend(threads);
            self.rechecks.renew();
            // The list says how many comments are pending.
            (answer.commands).push(Command::Review(ReviewCommand::LoadReviews));
        }
        answer
    }

    fn mark_viewed(
        &mut self,
        id: String,
        path: &BStr,
        viewed: bool,
        goes_on: bool,
    ) -> Result<Answer, String> {
        let of = ChangesOf::PullRequest { id: id.clone() };
        let open = self.open.get_mut(&of);
        let open = open.ok_or("The pull request isn't open")?;
        let node = (open.files.as_ref())
            .and_then(|files| files.tree.node_at(path))
            .ok_or("file not found in pull request")?;
        let review = open.review.as_mut().ok_or("The pull request isn't open")?;
        let mark = review.mark(node.files(), viewed)?;
        let sending = BridgeEvent::ViewedMarksChanged {
            pull_request: id.clone(),
            is_sending: true,
            failure: None,
        };
        let next = goes_on
            .then(|| self.next_to_view(id, Some(path)))
            .transpose()?;
        let files = self.commit_files_loaded(&of);
        Ok(Answer::new(
            files.into_iter().chain([sending]).chain(next),
            [mark],
        ))
    }

    fn next_to_view(&self, id: String, after: Option<&BStr>) -> Result<BridgeEvent, String> {
        let open = self.open.get(&ChangesOf::PullRequest { id: id.clone() });
        let (review, files) = open
            .and_then(|open| Some((open.review.as_ref()?, open.files.as_ref()?)))
            .ok_or("The pull request isn't open")?;
        if review.viewed_count(files.tree.root().files()).is_none() {
            return Err("Which files you have viewed is still being loaded".into());
        }
        let after = after.and_then(|path| files.tree.node_at(path));
        Ok(BridgeEvent::NextToView {
            path: review.next_to_view(&files.tree, after),
            pull_request: id,
        })
    }

    /// The diff of the changes of `of`, from `parent` to `hash`.
    fn source(
        &self,
        of: &ChangesOf,
        hash: String,
        parent: Option<String>,
    ) -> Result<Source, String> {
        let open = self.open.get(of).ok_or("Those changes aren't open")?;
        let first = match of {
            ChangesOf::Commit { .. } => None,
            ChangesOf::Branch { .. } => parent.clone(),
            ChangesOf::PullRequest { .. } => {
                (open.review.as_ref()).map(|review| review.commits.base.clone())
            }
        };
        Ok(match first {
            Some(first) => Source::CommitRange {
                first,
                parent,
                last: hash,
            },
            None => Source::CommitFile { hash, parent },
        })
    }

    /// What to call the diff of the changes of `of`, unless it is one commit's.
    fn range_name(&self, of: &ChangesOf) -> Option<String> {
        match of {
            ChangesOf::Commit { .. } => None,
            ChangesOf::Branch { name } => Some(format!("branch {name}")),
            ChangesOf::PullRequest { .. } => self.open.get(of)?.review.as_ref().map(Review::name),
        }
    }

    fn thread_rows(&self, shown: &Rendering) -> Vec<ThreadRows> {
        self.review_of(shown)
            .map(|review| project_thread_rows(review.thread_rows(&shown.diff)))
            .unwrap_or_default()
    }

    /// How many lines the diff `shown` changes, once they are counted.
    fn diff_lines_counted(&self, shown: &Rendering) -> Option<BridgeEvent> {
        let counted_lines = &self.open.get(shown.of.as_ref()?)?.counted_lines;
        let request = &shown.diff.request;
        Some(BridgeEvent::DiffLinesCounted {
            id: shown.id,
            counts: counted_lines.of(request),
            whole: counted_lines.of_whole(request)?,
        })
    }

    /// Has the lines of `diff` counted, which is all of pull request `id`.
    fn count_pull_request(&mut self, of: &ChangesOf, diff: CountedDiff) -> Answer {
        let Some(open) = self.open.get_mut(of) else {
            return Answer::default();
        };
        let known = open.counted_lines.all_of(&diff).cloned();
        open.line_counts = Some(CommitLineCounts {
            hash: diff.range.1.clone(),
            counts: known.unwrap_or_default(),
        });
        let count = open.counted_lines.want_all_of(diff);
        // Its lines were counted already, for a diff of it.
        let files = if count.is_none() {
            self.commit_files_loaded(of)
        } else {
            None
        };
        Answer::new(files, count)
    }

    fn lines_counted(
        &mut self,
        diff: &CountedDiff,
        counts: Result<FileLineCounts, String>,
    ) -> Answer {
        let mut events = Vec::new();
        for (of, open) in &mut self.open {
            let range = open.review.as_ref().and_then(Review::range);
            let is_all_of = range.as_ref() == Some(&diff.range) && !diff.hides_generated;
            match &counts {
                Ok(counts) => {
                    open.counted_lines.counted(diff, counts.clone());
                    if is_all_of && let Some(line_counts) = &mut open.line_counts {
                        line_counts.counts.clone_from(counts);
                        let files = project_commit_files(of, open);
                        events.extend(files.map(|files| BridgeEvent::CommitFilesLoaded { files }));
                    }
                }
                Err(error) if is_all_of && open.line_counts.is_some() => {
                    events.push(BridgeEvent::failed_to_load(of.clone(), error.clone()));
                }
                Err(_) => {}
            }
        }
        if let Err(message) = counts {
            if events.is_empty() {
                events.push(BridgeEvent::Failed { of: None, message });
            }
            return Answer::new(events, None);
        }
        let shown = self
            .diffs
            .values()
            .filter(|shown| shown.diff.request.source.range().as_ref() == Some(&diff.range));
        events.extend(shown.filter_map(|shown| self.diff_lines_counted(shown)));
        Answer::new(events, None)
    }

    fn refreshed(&mut self, mut snapshot: Snapshot) -> Answer {
        let files = std::mem::take(&mut snapshot.files);
        // Most refreshes find nothing changed, and the frontend has the last one already.
        let listed = self.working_tree.tree.files();
        let unchanged = listed.len() == files.len()
            && listed.iter().zip(&files).all(|(a, b)| a.is_listed_as(b))
            && self
                .snapshot
                .as_ref()
                .is_some_and(|shown| shows_the_same(shown, &snapshot));
        let order = self.working_tree.refresh(files);
        let event = if unchanged {
            BridgeEvent::RefreshedUnchanged
        } else {
            BridgeEvent::Refreshed {
                snapshot: project_snapshot(&snapshot, &self.working_tree.tree),
            }
        };
        self.snapshot = Some(snapshot);
        let outdated = self.diffs.values().filter(|shown| {
            let request = &shown.diff.request;
            let version = self.working_tree.tree.version(request.path.as_ref());
            matches!(request.source, Source::Side(_))
                && (version.is_none() || version != request.version)
        });
        let outdated = outdated.map(|shown| BridgeEvent::DiffOutdated { id: shown.id });
        Answer::new([event].into_iter().chain(outdated), order)
    }

    fn files_changed(&self) -> Option<BridgeEvent> {
        self.snapshot.as_ref().map(|_| BridgeEvent::FilesChanged {
            files: project_files(&self.working_tree.tree),
        })
    }

    fn tree_ordered(&mut self, paths: Result<Vec<String>, String>) -> Answer {
        let (changed, again) = self.working_tree.ordered(paths);
        let event = match changed {
            Ok(changed) => self.files_changed().filter(|_| changed),
            Err(message) => Some(BridgeEvent::RenderNotice { message }),
        };
        Answer::new(event, again)
    }

    fn lay_out_files(&mut self, layout: Layout) -> Answer {
        let order = self.working_tree.lay_out(layout);
        Answer::new(self.files_changed(), order)
    }

    fn lay_out_commit_files(&mut self, layout: Layout) -> Answer {
        self.commit_layout.choose(layout);
        let mut answer = Answer::default();
        for of in self.open.keys().cloned().collect::<Vec<_>>() {
            let open = self.open.get_mut(&of);
            if let Some(files) = open.and_then(|open| open.files.as_mut()) {
                files.tree.set_layout(layout);
            }
            answer.commands.extend(self.order_commit_files(&of));
            answer.events.extend(self.commit_files_loaded(&of));
        }
        answer
    }

    fn commit_files_loaded(&self, of: &ChangesOf) -> Option<BridgeEvent> {
        let files = self.projected_commit_files(of)?;
        Some(BridgeEvent::CommitFilesLoaded { files })
    }

    fn projected_commit_files(&self, of: &ChangesOf) -> Option<CommitFileRows> {
        project_commit_files(of, self.open.get(of)?)
    }

    /// Whether the files of `of` are already those from `parent` to `hash`. Setting them again
    /// would expand the directories collapsed.
    fn has_files_between(&self, of: &ChangesOf, parent: &str, hash: &str) -> bool {
        let files = self.open.get(of).and_then(|open| open.files.as_ref());
        files.is_some_and(|files| files.hash == hash && files.parent.as_deref() == Some(parent))
    }

    fn commit_tree_options(&self) -> TreeOptions {
        self.commit_layout
            .options(tree_options(), self.can_order_files)
    }

    /// Gives the command for their order, if they are laid out by one that isn't known.
    fn set_commit_files(
        &mut self,
        of: &ChangesOf,
        hash: String,
        changes: CommitChanges,
    ) -> Option<Command> {
        let mut tree = FileTree::new(self.commit_tree_options());
        tree.set_files(changes.files);
        self.open.get_mut(of)?.files = Some(CommitFiles {
            hash,
            parent: changes.parent,
            tree,
        });
        self.order_commit_files(of)
    }

    fn order_commit_files(&mut self, of: &ChangesOf) -> Option<Command> {
        let files = self.open.get_mut(of)?.files.as_mut()?;
        let range = files.range();
        match self.commit_layout.want_order(files.tree.layout(), &range)? {
            WantedOrder::Known(paths) => {
                files.tree.set_order(paths);
                None
            }
            WantedOrder::Ask(command) => Some(*command),
        }
    }

    fn files_ordered(&mut self, range: DiffRange, paths: Result<Vec<String>, String>) -> Answer {
        let paths = match self.commit_layout.ordered(range.clone(), paths) {
            Ok(paths) => paths,
            Err(message) => return BridgeEvent::RenderNotice { message }.into(),
        };
        let mut answer = Answer::default();
        for (of, open) in &mut self.open {
            let files = open.files.as_mut().filter(|files| files.range() == range);
            let Some(files) = files else {
                continue;
            };
            files.tree.set_order(paths.clone());
            let files = project_commit_files(of, open);
            (answer.events).extend(files.map(|files| BridgeEvent::CommitFilesLoaded { files }));
        }
        answer
    }

    /// Takes the commits of each pull request open that `fetched` is of, and loads its files.
    fn review_commits_fetched(
        &mut self,
        commits: &Commits,
        fetched: &Result<FetchedCommits, String>,
    ) -> Answer {
        let mut fetched_of = Vec::new();
        for (of, open) in &mut self.open {
            if let Some(review) = &mut open.review
                && review.fetched(commits, fetched)
            {
                fetched_of.push(of.clone());
            }
        }
        if let Err(error) = fetched {
            let failed = fetched_of
                .into_iter()
                .map(|of| BridgeEvent::failed_to_load(of, error.clone()));
            return Answer::new(failed, None);
        }
        let mut answer = Answer::default();
        for of in fetched_of {
            answer.extend(self.changes_ready(&of));
            let conflicts = self.review_mut(&of).and_then(Review::load_conflicts);
            answer.commands.extend(conflicts);
        }
        answer
    }

    fn review_conflicts_loaded(
        &mut self,
        tips: &Commits,
        files: Result<BTreeSet<BString>, String>,
    ) -> Answer {
        let (files, failure) = match files {
            Ok(files) => (Some(files), None),
            Err(message) => (None, Some(BridgeEvent::Failed { of: None, message })),
        };
        let mut answer = Answer::new(failure, None);
        for (of, open) in &mut self.open {
            let review = open.review.as_mut();
            if review.is_some_and(|review| review.conflicts_loaded(tips, files.clone())) {
                let files = project_commit_files(of, open);
                (answer.events).extend(files.map(|files| BridgeEvent::CommitFilesLoaded { files }));
            }
        }
        answer
    }

    /// Shows only the changes since the head of pull request `id` was the commit `since`, or all.
    fn show_changes_since(&mut self, id: String, since: Option<String>) -> Result<Answer, String> {
        let of = ChangesOf::PullRequest { id };
        let review = self.review_mut(&of).ok_or("The pull request isn't open")?;
        review.show_since(since);
        Ok(self.changes_ready(&of))
    }

    fn review_start_found(
        &mut self,
        id: String,
        commits: &Commits,
        since: &str,
        start: Result<String, String>,
    ) -> Answer {
        let of = ChangesOf::PullRequest { id };
        let Some(review) = self.review_mut(&of) else {
            return Answer::default();
        };
        let failed = review.start_found(commits, since, start).err();
        let mut answer = Answer::new(
            failed.map(|message| BridgeEvent::Failed {
                of: Some(FailureOf::Viewing),
                message,
            }),
            None,
        );
        answer.extend(self.changes_ready(&of));
        answer
    }

    /// Loads the files of the changes shown of a pull request, once its commits are fetched, or
    /// finds where those changes start first.
    fn changes_ready(&mut self, of: &ChangesOf) -> Answer {
        let Some(review) = self.review_mut(of) else {
            return Answer::default();
        };
        if let Some(find) = review.find_start() {
            return find.into();
        }
        let Some((Some(start), head)) = review.range() else {
            return Answer::default();
        };
        let load = review.load_files();
        let ready = BridgeEvent::PullRequestReady {
            id: review.pull_request.id.clone(),
            head: head.clone(),
            start: start.clone(),
            since: review.since().map(str::to_owned),
            choices: review::project_changes(review),
        };
        let mut answer = Answer::new([ready], load);
        if !self.has_files_between(of, &start, &head) {
            if let Some(open) = self.open.get_mut(of) {
                open.line_counts = None;
            }
            // Kept for the files, which come without it.
            let files = CommitChanges {
                parent: Some(start),
                files: Vec::new(),
                versions: BTreeMap::new(),
            };
            (answer.commands).extend(self.set_commit_files(of, head, files));
        }
        answer
    }

    fn review_files_loaded(
        &mut self,
        range: &DiffRange,
        files: &Result<Vec<File>, String>,
    ) -> Answer {
        let mut answer = Answer::default();
        for (of, open) in &mut self.open {
            let review = open.review.as_mut();
            let review = review.filter(|review| review.range().as_ref() == Some(range));
            let (Some(review), Some(shown)) = (review, &mut open.files) else {
                continue;
            };
            match files {
                Ok(files) => {
                    shown.tree.set_files(files.clone());
                    review.listed = Some(range.clone());
                    let files = project_commit_files(of, open);
                    (answer.events)
                        .extend(files.map(|files| BridgeEvent::CommitFilesLoaded { files }));
                }
                Err(error) => {
                    (answer.events).push(BridgeEvent::failed_to_load(of.clone(), error.clone()));
                }
            }
        }
        answer
    }
}

struct CommitFiles {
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
    hash: String,
    counts: BTreeMap<BString, Option<LineCounts>>,
}

type Listener = Arc<dyn Fn(BridgeEvent) + Send + Sync>;

/// What a frontend chooses when it opens a repository.
pub struct Options {
    /// What git runs for a rebase, which has to edit the todo file as
    /// `poorgit_git::edit_todo_file` does; without it, a rebase fails.
    pub sequence_editor: Option<PathBuf>,
    /// Whether diffs are drawn for a dark background.
    pub is_dark: bool,
    /// Whether to refresh and fetch by itself, as the user's config says, for a frontend that
    /// shows the state of the repository.
    pub follows_repository: bool,
    /// Whether to ask with `CredentialRequested` what git asks for. Git fails without an answer.
    pub asks_for_credentials: bool,
}

/// A repository open for a frontend, which sends it commands and is told of events.
pub struct Bridge {
    /// The session runs its timers and commands on it. Only `drop` takes it.
    runtime: Option<Runtime>,
    session: Arc<Session>,
    state: Arc<Mutex<BridgeState>>,
    listener: Listener,
    diff_settings: DiffSettings,
    renderers: Vec<String>,
    can_order_files: bool,
}

impl Drop for Bridge {
    fn drop(&mut self) {
        // Dropping a runtime waits for its commands, such as a commit whose hooks are running.
        if let Some(runtime) = self.runtime.take() {
            runtime.shutdown_background();
        }
    }
}

impl Bridge {
    /// Opens the repository at `path` with the user's `config.yml`.
    pub fn open(
        path: &Path,
        options: Options,
        listener: impl Fn(BridgeEvent) + Send + Sync + 'static,
    ) -> Result<Self> {
        let config = poorgit_core::load_config(None)?.config;
        Self::open_with(config, path, options, listener)
    }

    /// The names of the diff renderers in the user's config, which `DiffView` picks from.
    pub fn renderers(&self) -> &[String] {
        &self.renderers
    }

    /// Whether a diff renderer has a `fileOrderCommand`, for `Layout::Ordered`.
    pub fn can_order_files(&self) -> bool {
        self.can_order_files
    }

    /// Waits until the marks on viewed files that are held back are sent, for when the app quits.
    pub fn finish_viewed_marks(&self) {
        self.session.finish_viewed_marks();
    }

    pub fn send(&self, command: BridgeCommand) {
        let changes_review = matches!(
            command,
            BridgeCommand::CommentInReview { .. }
                | BridgeCommand::ReplyToThread { .. }
                | BridgeCommand::DeleteReviewComment { .. }
                | BridgeCommand::SubmitReview { .. }
                | BridgeCommand::MakeChange { .. }
        );
        let of = waited_for(&command);
        if let Err(message) = self.dispatch(command) {
            (self.listener)(if changes_review {
                BridgeEvent::ReviewChanged {
                    done: None,
                    failure: Some(message),
                }
            } else {
                BridgeEvent::Failed { of, message }
            });
        }
    }

    fn open_with(
        config: config::Config,
        path: &Path,
        Options {
            sequence_editor,
            is_dark,
            follows_repository,
            asks_for_credentials,
        }: Options,
        listener: impl Fn(BridgeEvent) + Send + Sync + 'static,
    ) -> Result<Self> {
        // One worker drives the session's timers; its git work runs on the blocking pool.
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_time()
            .build()
            .context("failed to start runtime")?;
        let repo = Repo::open(path, &GitProgram::configured(&config.git.path)?)?;

        let mut settings = Settings {
            background: if is_dark {
                config::Background::Dark
            } else {
                config::Background::Light
            },
            wrap_diffs: false,
            sequence_editor,
            ..Settings::from_config(&config)
        };
        // There is no terminal for gpg to ask in, so an agent has to have the passphrase.
        settings.git.override_gpg = true;
        settings.git.auto_refresh &= follows_repository;
        settings.git.auto_fetch &= follows_repository;
        settings.features.pull_requests = false;
        settings.features.consumers = false;

        let can_order_files = settings.git.file_orderer().is_some();
        let listener: Listener = Arc::new(listener);
        let mut state = BridgeState::new(settings.forges.clone(), can_order_files);
        state.asks_for_credentials = asks_for_credentials;
        let state = Arc::new(Mutex::new(state));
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
            let timers = runtime.handle().clone();
            Session::open(repo, settings, FetchTimes::default(), move |event| {
                let Answer {
                    events,
                    commands,
                    rechecks,
                } = answer_event(event, &event_state);
                for event in events {
                    event_listener(event);
                }
                if let Some(session) = answering.get().and_then(Weak::upgrade) {
                    for command in commands {
                        session.send(command);
                    }
                }
                if rechecks {
                    let answering = Arc::clone(&answering);
                    timers.spawn(async move {
                        tokio::time::sleep(TIME_TO_RECHECK).await;
                        if let Some(session) = answering.get().and_then(Weak::upgrade) {
                            session.send(Command::Review(ReviewCommand::LoadReviews));
                        }
                    });
                }
            })
        };
        let session = Arc::new(session);
        answering.get_or_init(|| Arc::downgrade(&session));

        Ok(Self {
            runtime: Some(runtime),
            session,
            state,
            listener,
            diff_settings,
            renderers,
            can_order_files,
        })
    }

    fn dispatch(&self, command: BridgeCommand) -> Result<(), String> {
        match command {
            BridgeCommand::Refresh => self.session.send(Command::RefreshAll),
            BridgeCommand::LoadAllCommits => self.session.send(Command::LoadAllCommits),
            BridgeCommand::ToggleStaged { path } => self.toggle_staged(path)?,
            BridgeCommand::StageAll => self.session.send(Command::Change(Change::StageAll)),
            BridgeCommand::Branch { op } => self.session.send(Command::Change(Change::Branch(op))),
            BridgeCommand::Commit { op } => self.session.send(Command::Change(Change::Commit(op))),
            // The frontend tells the answers to these two apart by their hash.
            BridgeCommand::LoadCommitMessage { hash } => {
                self.session
                    .send(Command::LoadCommitMessage { id: 0, hash });
            }
            BridgeCommand::LoadCommitFiles { hash } => {
                let of = ChangesOf::Commit { hash: hash.clone() };
                lock(&self.state).open.entry(of).or_default();
                self.session.send(Command::LoadCommitFiles {
                    id: 0,
                    hash,
                    since: None,
                })
            }
            BridgeCommand::CompareBranch { name } => {
                let of = ChangesOf::Branch { name: name.clone() };
                lock(&self.state).open.entry(of).or_default();
                self.session.send(Command::CompareBranch(name))
            }
            BridgeCommand::LoadCommitLineCounts { hash } => {
                self.session.send(Command::LoadCommitLineCounts(hash))
            }
            BridgeCommand::LoadPullRequestLineCounts { id } => {
                let answer = {
                    let mut guard = lock(&self.state);
                    let range = guard.review(id.clone())?.range();
                    let diff = CountedDiff {
                        range: range.ok_or("Its commits aren't fetched yet")?,
                        ignore_whitespace: self.diff_settings.ignore_whitespace,
                        rename_threshold: self.diff_settings.rename_threshold,
                        hides_generated: false,
                    };
                    guard.count_pull_request(&ChangesOf::PullRequest { id }, diff)
                };
                self.tell(answer);
            }
            BridgeCommand::CloseChanges { of } => {
                lock(&self.state).open.remove(&of);
            }
            BridgeCommand::DiffFile { path, staged, view } => self.diff_file(path, staged, view),
            BridgeCommand::DiffFiles { staged, view } => {
                let side = if staged {
                    DiffSide::Staged
                } else {
                    DiffSide::Unstaged
                };
                // Untracked files are shown only for a directory given.
                let root = BString::from(".");
                let in_order = lock(&self.state).working_tree.tree.layout() == Layout::Ordered;
                let paths = Arc::from([root.clone()]);
                self.render(None, root, paths, Source::Side(side), in_order, view)
            }
            BridgeCommand::DiffCommit {
                of,
                hash,
                parent,
                view,
            } => {
                let (in_order, source) = {
                    let guard = lock(&self.state);
                    let in_order = guard.commit_tree_options().layout == Layout::Ordered;
                    (in_order, guard.source(&of, hash, parent)?)
                };
                // With no paths, that of a range opens with a stat, which the app shows itself.
                let paths = Arc::from([BString::from(".")]);
                self.render(Some(of), BString::default(), paths, source, in_order, view)
            }
            BridgeCommand::DiffCommitFile {
                of,
                hash,
                path,
                view,
            } => self.diff_commit_file(of, hash, path, view)?,
            BridgeCommand::ReadDiff { slot, rows } => self.session.send(Command::ReadRender {
                slot: slot as usize,
                rows: rows as usize,
            }),
            BridgeCommand::StopDiff { slot } => {
                lock(&self.state).diffs.remove(&slot);
                self.session.send(Command::StopRender(slot as usize));
            }
            BridgeCommand::LayOutFiles { layout } => {
                let answer = lock(&self.state).lay_out_files(layout);
                self.tell(answer);
            }
            BridgeCommand::LayOutCommitFiles { layout } => {
                let answer = lock(&self.state).lay_out_commit_files(layout);
                self.tell(answer);
            }
            BridgeCommand::ToggleDirectory { path } => {
                let files = {
                    let mut guard = lock(&self.state);
                    guard.working_tree.tree.toggle_collapsed_at(path.as_bstr());
                    guard.files_changed()
                };
                self.tell(Answer::new(files, None));
            }
            BridgeCommand::ToggleCommitDirectory { of, path } => {
                let files = {
                    let mut guard = lock(&self.state);
                    let open = guard.open.get_mut(&of);
                    if let Some(files) = open.and_then(|open| open.files.as_mut()) {
                        files.tree.toggle_collapsed_at(path.as_bstr());
                    }
                    guard.commit_files_loaded(&of)
                };
                self.tell(Answer::new(files, None));
            }
            BridgeCommand::LoadPullRequests => {
                lock(&self.state).rechecks.renew();
                self.session
                    .send(Command::Review(ReviewCommand::LoadReviews));
            }
            BridgeCommand::AnswerCredential { answer } => {
                self.session.send(Command::AnswerCredential(answer));
            }
            BridgeCommand::SetBaseRemote { name } => self
                .session
                .send(Command::Change(Change::SetBaseRemote(name))),
            BridgeCommand::OpenPullRequest { id } => {
                let commands = lock(&self.state).open_pull_request(id)?;
                self.tell(Answer::new(None, commands));
            }
            BridgeCommand::ShowChangesSince {
                pull_request,
                since,
            } => {
                let answer = lock(&self.state).show_changes_since(pull_request, since)?;
                self.tell(answer);
            }
            BridgeCommand::MarkViewed {
                pull_request,
                path,
                viewed,
                goes_on,
            } => {
                let answer =
                    lock(&self.state).mark_viewed(pull_request, path.as_bstr(), viewed, goes_on)?;
                self.tell(answer);
            }
            BridgeCommand::FindNextToView {
                pull_request,
                after,
            } => {
                let after = after.as_ref().map(|path| path.as_bstr());
                let next = lock(&self.state).next_to_view(pull_request, after)?;
                (self.listener)(next);
            }
            BridgeCommand::CommentInReview {
                slot,
                first_row,
                last_row,
                body,
            } => {
                let comment = {
                    let guard = lock(&self.state);
                    let shown = guard.diffs.get(&slot).ok_or(NO_DIFF)?;
                    let review = guard.review_of(shown).ok_or(NOT_A_PULL_REQUEST)?;
                    review.comment(&shown.diff, first_row as usize..=last_row as usize, body)?
                };
                self.session.send(comment);
            }
            BridgeCommand::ReplyToThread {
                pull_request,
                thread,
                body,
            } => {
                let reply = lock(&self.state).review(pull_request)?.reply(thread, body);
                self.session.send(reply);
            }
            BridgeCommand::DeleteReviewComment { pull_request, id } => {
                let pull_request = lock(&self.state).review(pull_request)?.pull_request.clone();
                self.session
                    .send(Command::Review(ReviewCommand::DeleteComment {
                        pull_request: Box::new(pull_request),
                        id,
                    }));
            }
            BridgeCommand::SubmitReview {
                pull_request,
                verdict,
                summary,
            } => {
                let submit = lock(&self.state)
                    .review(pull_request)?
                    .submit(verdict, summary);
                self.session.send(submit);
            }
            BridgeCommand::LoadStackLink { id } => {
                let load = {
                    let state = lock(&self.state);
                    let pull_request = state.listed(&id)?;
                    ReviewCommand::LoadStackLink {
                        likely_below: likely_below(&state.pull_requests, pull_request),
                        pull_request: Box::new(pull_request.clone()),
                    }
                };
                self.session.send(Command::Review(load));
            }
            BridgeCommand::LoadMerges { id } => {
                let pull_request = lock(&self.state).listed(&id)?.clone();
                self.session
                    .send(Command::Review(ReviewCommand::LoadMerges(Box::new(
                        pull_request,
                    ))));
            }
            BridgeCommand::MakeChange {
                offered,
                index,
                message,
            } => {
                let change = lock(&self.state).make_change(offered, index, message)?;
                self.session.send(change);
            }
            BridgeCommand::FindAgents => {
                self.session.send(Command::Agent(AgentCommand::FindAgents))
            }
            BridgeCommand::SendToAgent {
                agent,
                slot,
                target,
                text,
            } => {
                let write = self.write_to_agent(&agent, slot, target, text);
                match write {
                    Ok(write) => self.session.send(write),
                    Err(failure) => (self.listener)(BridgeEvent::SentToAgent {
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
        slot: u32,
        target: CommentTarget,
        text: String,
    ) -> Result<Command, String> {
        let mut guard = lock(&self.state);
        let state = &mut *guard;
        if state.writing_to.is_some() {
            return Err("The last comment is still being sent".into());
        }
        let agent = state.agents.iter().find(|it| agent_id(it) == agent);
        let agent = agent.ok_or("The agent is no longer running")?.clone();
        let shown = state.diffs.get(&slot).ok_or(NO_DIFF)?;
        let write = write_comment(
            target,
            text,
            &shown.diff,
            state.review_of(shown),
            state.working_tree.tree.files(),
        )?;
        state.writing_to = Some(agent);
        Ok(write)
    }

    fn tell(&self, answer: Answer) {
        for event in answer.events {
            (self.listener)(event);
        }
        for command in answer.commands {
            self.session.send(command);
        }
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

    fn diff_file(&self, target: BString, staged: bool, view: DiffView) {
        let diff = working_tree_diff(&lock(&self.state).working_tree.tree, target.as_bstr());
        // The frontend is about to hear that one that isn't there has gone.
        if let Some((paths, unstaged)) = diff {
            let side = if staged { DiffSide::Staged } else { unstaged };
            self.render(None, target, paths, Source::Side(side), false, view);
        }
    }

    fn diff_commit_file(
        &self,
        of: ChangesOf,
        hash: String,
        target: BString,
        view: DiffView,
    ) -> Result<(), String> {
        let (source, paths) = {
            let guard = lock(&self.state);
            let files = guard.open.get(&of).and_then(|open| open.files.as_ref());
            let files = files
                .filter(|files| files.hash == hash)
                .ok_or("commit files have not loaded yet")?;
            let node = files.tree.node_at(target.as_bstr());
            let node = node.ok_or("file not found in commit")?;
            let paths: Arc<[BString]> = files.tree.diff_paths(node).into();
            (guard.source(&of, hash, files.parent.clone())?, paths)
        };
        self.render(Some(of), target, paths, source, false, view);
        Ok(())
    }

    fn render(
        &self,
        of: Option<ChangesOf>,
        path: BString,
        paths: Arc<[BString]>,
        source: Source,
        in_order: bool,
        view: DiffView,
    ) {
        let rows = view.rows.max(10);
        let version = matches!(source, Source::Side(_))
            .then(|| lock(&self.state).working_tree.tree.version(path.as_ref()))
            .flatten();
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
            version,
        };
        let answer = {
            let mut guard = lock(&self.state);
            let state = &mut *guard;
            let open = of.as_ref().and_then(|of| state.open.get_mut(of));
            let count = open.and_then(|open| open.counted_lines.want(&request));
            let name = of.as_ref().and_then(|of| state.range_name(of));
            let rendering = Rendering {
                id: view.id,
                of,
                diff: ShownDiff::new(request.clone(), name),
            };
            let counted = state.diff_lines_counted(&rendering);
            state.diffs.insert(view.slot, rendering);
            Answer::new(counted, count)
        };
        self.tell(answer);
        self.session.send(Command::Render {
            slot: view.slot as usize,
            id: view.id,
            request,
            rows_wanted: view.rows_wanted as usize,
        });
    }
}

/// What the frontend waits for that `command` loads or does.
fn waited_for(command: &BridgeCommand) -> Option<FailureOf> {
    match command {
        BridgeCommand::DiffFile { view, .. }
        | BridgeCommand::DiffFiles { view, .. }
        | BridgeCommand::DiffCommit { view, .. }
        | BridgeCommand::DiffCommitFile { view, .. } => Some(FailureOf::Diff { id: view.id }),
        BridgeCommand::OpenPullRequest { id } | BridgeCommand::LoadPullRequestLineCounts { id } => {
            Some(FailureOf::Changes {
                of: ChangesOf::PullRequest { id: id.clone() },
            })
        }
        BridgeCommand::ShowChangesSince { .. }
        | BridgeCommand::MarkViewed { .. }
        | BridgeCommand::FindNextToView { .. } => Some(FailureOf::Viewing),
        BridgeCommand::LoadStackLink { id } | BridgeCommand::LoadMerges { id } => {
            Some(FailureOf::Offering {
                pull_request: id.clone(),
            })
        }
        _ => None,
    }
}

/// What an event of the session's, or a command, leads to.
#[derive(Default)]
struct Answer {
    events: Vec<BridgeEvent>,
    commands: Vec<Command>,
    /// Whether to load the pull requests again after `TIME_TO_RECHECK`.
    rechecks: bool,
}

impl Answer {
    fn new(
        events: impl IntoIterator<Item = BridgeEvent>,
        commands: impl IntoIterator<Item = Command>,
    ) -> Self {
        Self {
            events: events.into_iter().collect(),
            commands: commands.into_iter().collect(),
            rechecks: false,
        }
    }

    fn extend(&mut self, other: Self) {
        self.events.extend(other.events);
        self.commands.extend(other.commands);
        self.rechecks |= other.rechecks;
    }
}

impl From<BridgeEvent> for Answer {
    fn from(event: BridgeEvent) -> Self {
        Self::new([event], None)
    }
}

impl From<Command> for Answer {
    fn from(command: Command) -> Self {
        Self::new(None, [command])
    }
}

/// What to tell the frontend of `event`, and what to do next for it, so that no frontend has to
/// take a review or a comment for an agent through its steps itself.
fn answer_event(event: Event, state: &Mutex<BridgeState>) -> Answer {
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
        Event::CredentialRequested(credential) if guard.asks_for_credentials => {
            BridgeEvent::CredentialRequested { credential }.into()
        }
        // There is nothing to ask the user with, and git waits for an answer. It fails without.
        Event::CredentialRequested(_) => Command::AnswerCredential(String::new()).into(),
        Event::TerminalRequested(_) => Command::TerminalFinished(Err(NO_TERMINAL.into())).into(),
        Event::Review(ReviewEvent::ReviewsLoaded(loaded)) => match loaded {
            Ok(Fetched::Found(loaded)) => guard.pull_requests_loaded(loaded),
            Ok(Fetched::AskBase(remotes)) => Answer::from(BridgeEvent::BaseRemoteNeeded {
                remotes: remotes.into_iter().map(|remote| remote.name).collect(),
            }),
            Ok(Fetched::NoRemotes) => Answer::from(BridgeEvent::PullRequestsLoaded {
                pull_requests: Vec::new(),
                problem: Some(guard.forges.no_remotes()),
            }),
            Err(error) => Answer::from(BridgeEvent::PullRequestsLoaded {
                pull_requests: Vec::new(),
                problem: Some(error),
            }),
        },
        Event::BaseRemoteSet(Ok(())) => Command::Review(ReviewCommand::LoadReviews).into(),
        Event::Review(ReviewEvent::ReviewCommitsFetched { commits, fetched }) => {
            guard.review_commits_fetched(&commits, &fetched)
        }
        Event::Review(ReviewEvent::ReviewConflictsLoaded { tips, files }) => {
            guard.review_conflicts_loaded(&tips, files)
        }
        Event::Review(ReviewEvent::ReviewStartFound {
            id,
            commits,
            since,
            start,
        }) => guard.review_start_found(id, &commits, &since, start),
        Event::Review(ReviewEvent::ReviewFilesLoaded { range, files }) => {
            guard.review_files_loaded(&range, &files)
        }
        Event::CommitFilesLoaded {
            hash,
            result: Ok(changes),
            ..
        } => {
            let of = ChangesOf::Commit { hash: hash.clone() };
            let order = guard.set_commit_files(&of, hash, changes);
            Answer::new(guard.commit_files_loaded(&of), order)
        }
        Event::BranchCompared {
            branch,
            result: Ok(compared),
        } => {
            let of = ChangesOf::Branch {
                name: branch.clone(),
            };
            let Some(open) = guard.open.get_mut(&of) else {
                return Answer::default();
            };
            let Some(compared) = compared else {
                open.files = None;
                return Answer::from(BridgeEvent::BranchCompared {
                    branch,
                    comparison: None,
                });
            };
            let comparison = compared.comparison;
            open.line_counts = Some(CommitLineCounts {
                hash: comparison.tip.clone(),
                counts: compared.line_counts,
            });
            // A refresh compares again, and keeps the directories collapsed unless an end moved.
            let order = if guard.has_files_between(&of, &comparison.merge_base, &comparison.tip) {
                None
            } else {
                guard.set_commit_files(&of, comparison.tip.clone(), compared.changes)
            };
            let event =
                guard
                    .projected_commit_files(&of)
                    .map(|files| BridgeEvent::BranchCompared {
                        branch,
                        comparison: Some(ComparisonRows {
                            main: short_ref_name(&comparison.main).to_owned(),
                            merge_base: comparison.merge_base,
                            tip: comparison.tip,
                            ahead: comparison.ahead as u32,
                            behind: comparison.behind as u32,
                            files,
                        }),
                    });
            Answer::new(event, order)
        }
        Event::FilesOrdered { from, to, paths } => guard.files_ordered((from, to), paths),
        Event::LinesCounted { diff, result } => guard.lines_counted(&diff, result),
        Event::UncommittedFilesOrdered(paths) => guard.tree_ordered(paths),
        Event::Review(ReviewEvent::ReviewThreadsLoaded { id, threads }) => {
            let of = ChangesOf::PullRequest { id: id.clone() };
            let Some(review) = guard.review_mut(&of) else {
                return Answer::default();
            };
            match threads {
                Ok(loaded) => {
                    let (threads, remarks) = project_threads(&loaded);
                    review.threads = Some(loaded);
                    let shown = guard.diffs.values();
                    let shown = shown.filter(|shown| shown.of.as_ref() == Some(&of));
                    let rows = shown
                        .map(|shown| DiffThreads {
                            diff: shown.id,
                            rows: guard.thread_rows(shown),
                        })
                        .collect();
                    BridgeEvent::ThreadsLoaded {
                        pull_request: id,
                        threads,
                        remarks,
                        rows,
                    }
                    .into()
                }
                Err(error) => BridgeEvent::failed_to_load(of, error).into(),
            }
        }
        Event::Review(ReviewEvent::ViewedFilesLoaded { id, viewed }) => {
            let of = ChangesOf::PullRequest { id };
            let Some(review) = guard.review_mut(&of) else {
                return Answer::default();
            };
            let (viewed, error) = match viewed {
                Ok(viewed) => (Some(viewed), None),
                Err(error) => (None, Some(error)),
            };
            let again = review.viewed_loaded(viewed);
            let event = match error {
                None => guard.commit_files_loaded(&of),
                Some(message) => Some(BridgeEvent::Failed { of: None, message }),
            };
            Answer::new(event, again)
        }
        Event::Review(ReviewEvent::MarkedViewed { id, marks, result }) => {
            let mut review = guard.review_mut(&ChangesOf::PullRequest { id: id.clone() });
            let reload = (review.as_mut()).and_then(|review| review.marked(marks, result.is_ok()));
            let marked = BridgeEvent::ViewedMarksChanged {
                pull_request: id,
                is_sending: review.is_some_and(|review| review.is_marking()),
                failure: result.err(),
            };
            Answer::new([marked], reload)
        }
        // It may be gone already, or submitted.
        Event::Review(ReviewEvent::CommentDeleted { id, result }) => {
            guard.review_changed(id, None, result.err(), true)
        }
        Event::Review(ReviewEvent::Reviewed { request, result }) => {
            let done = result.is_ok().then(|| merging::done(&request));
            let has_changed = done.is_some();
            if let ReviewChange::Merge(merge) = &request.change
                && has_changed
                && merge.is_immediate()
            {
                let merged = merge.numbers(&request.pull_request);
                let state = &mut *guard;
                (state.rechecks).await_retargeting(
                    &state.pull_requests,
                    &request.pull_request,
                    &merged,
                );
            }
            guard.review_changed(request.pull_request.id, done, result.err(), has_changed)
        }
        Event::Review(ReviewEvent::StackLinkLoaded { pull_request, link }) => match link {
            Ok(link) => {
                let (offer, change) = merging::stacking_offer(link);
                let title = offer.label.clone();
                guard
                    .offer(*pull_request, title, vec![(offer, change)])
                    .into()
            }
            Err(message) => BridgeEvent::cant_offer(pull_request.id, message).into(),
        },
        Event::Review(ReviewEvent::MergesLoaded {
            pull_request,
            merges,
        }) => guard.offer_merges(*pull_request, merges),
        Event::Agent(AgentEvent::AgentsFound(found)) => {
            let agents = project_agents(&found);
            guard.agents = found;
            BridgeEvent::AgentsFound { agents }.into()
        }
        Event::Agent(AgentEvent::CommentWritten(written)) => {
            match (guard.writing_to.take(), written) {
                (Some(agent), Ok(comment)) => {
                    Command::Agent(AgentCommand::SendComment { agent, comment }).into()
                }
                (agent, Err(failure)) => BridgeEvent::SentToAgent {
                    to: agent.map(|agent| agent.name).unwrap_or_default(),
                    is_pasted: false,
                    failure: Some(failure),
                }
                .into(),
                (None, Ok(_)) => Answer::default(),
            }
        }
        Event::Agent(AgentEvent::CommentSent { to, result, .. }) => BridgeEvent::SentToAgent {
            to,
            is_pasted: result == Ok(Delivery::Pasted),
            failure: result.err(),
        }
        .into(),
        Event::BaseRemoteSet(Err(problem)) => BridgeEvent::PullRequestsLoaded {
            pull_requests: Vec::new(),
            problem: Some(problem),
        }
        .into(),
        Event::Refreshed(Ok(snapshot)) => guard.refreshed(*snapshot),
        event => {
            drop(guard);
            Answer::new(convert_event(event, state), None)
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
fn convert_event(event: Event, state: &Mutex<BridgeState>) -> Option<BridgeEvent> {
    match event {
        Event::Started(action) => Some(BridgeEvent::Started {
            action: action.to_owned(),
        }),
        Event::Staged(Ok(warnings)) => Some(BridgeEvent::Staged { warnings }),
        Event::StagedAll(result) => Some(BridgeEvent::StagedAll {
            failure: result.err(),
        }),
        Event::BranchDone { op, result } => Some(BridgeEvent::BranchDone {
            op,
            failure: result.err(),
        }),
        Event::Committed { op, result } => Some(BridgeEvent::Committed {
            op,
            failure: result.err(),
        }),
        Event::Rendered {
            slot, id, update, ..
        } => {
            let mut guard = lock(state);
            let slot = u32::try_from(slot).ok()?;
            let shown = guard.diffs.get_mut(&slot).filter(|shown| shown.id == id)?;
            let update = match update {
                Ok(update) => update,
                Err(message) => {
                    // For the next refresh to have it tried again.
                    shown.diff.request.version = None;
                    return Some(BridgeEvent::Failed {
                        of: Some(FailureOf::Diff { id }),
                        message,
                    });
                }
            };
            let from = shown.diff.update(&update);
            let shown = guard.diffs.get(&slot)?;
            Some(BridgeEvent::Rendered {
                update: convert_update(shown, from, update.done, guard.thread_rows(shown)),
            })
        }
        Event::Cancelled(cancelled) => Some(BridgeEvent::Cancelled {
            message: cancelled.message()?,
            cancels_commit: (cancelled.changes.iter())
                .any(|change| matches!(change, Change::Commit(_))),
        }),
        Event::RenderNotice(message) => Some(BridgeEvent::RenderNotice { message }),
        Event::OrderReady { id, .. } => Some(BridgeEvent::DiffOrderReady { id }),
        Event::CommitMessageLoaded {
            hash,
            result: Ok(message),
            ..
        } => Some(BridgeEvent::CommitMessageLoaded { hash, message }),
        Event::CommitLineCountsLoaded {
            hash,
            result: Ok(counts),
        } => {
            let mut guard = lock(state);
            let of = ChangesOf::Commit { hash: hash.clone() };
            guard.open.get_mut(&of)?.line_counts = Some(CommitLineCounts { hash, counts });
            guard.commit_files_loaded(&of)
        }
        Event::Refreshed(Err(error))
        | Event::Staged(Err(error))
        | Event::CommitMessageLoaded {
            result: Err(error), ..
        } => Some(BridgeEvent::Failed {
            of: None,
            message: error,
        }),
        Event::CommitFilesLoaded {
            hash,
            result: Err(error),
            ..
        }
        | Event::CommitLineCountsLoaded {
            hash,
            result: Err(error),
        } => Some(BridgeEvent::failed_to_load(
            ChangesOf::Commit { hash },
            error,
        )),
        Event::BranchCompared {
            branch,
            result: Err(error),
        } => Some(BridgeEvent::failed_to_load(
            ChangesOf::Branch { name: branch },
            error,
        )),
        Event::ConflictsResolved(_)
        | Event::FetchedInBackground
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

fn project_snapshot(snapshot: &Snapshot, tree: &FileTree) -> SnapshotRows {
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
            BranchRow {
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
            CommitRow {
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

    SnapshotRows {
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
            .map(|remote| RemoteRow {
                name: remote.name.clone(),
                url: remote.url.clone(),
                branches: remote
                    .branches
                    .iter()
                    .map(|branch| RemoteBranchRow {
                        name: branch.name.clone(),
                        hash: branch.hash.clone(),
                    })
                    .collect(),
            })
            .collect(),
        tags: snapshot
            .tags
            .iter()
            .map(|tag| TagRow {
                name: tag.name.clone(),
                hash: tag.hash.clone(),
                message: tag.message.clone(),
            })
            .collect(),
    }
}

fn project_graph_row(pipes: &[Pipe]) -> GraphRow {
    let (cell, is_merge) = commit_cell(pipes);
    GraphRow {
        commit_cell: cell as u32,
        is_merge,
        pipes: pipes
            .iter()
            .map(|pipe| GraphPipe {
                kind: pipe.kind(),
                start_cell: pipe.start_cell() as u32,
                end_cell: pipe.end_cell() as u32,
                into_first_commit: pipe.start_row().is_none(),
                leads_to_empty_tree: pipe.leads_to_empty_tree(),
            })
            .collect(),
    }
}

fn project_files(tree: &FileTree) -> FileRows {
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
            FileRow {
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
    FileRows {
        layout: tree.layout(),
        file_count: tree.files().len() as u32,
        only_conflicted: tree.status_filter() == Some(StatusFilter::Conflicted),
        has_staged_changes: tree.files().iter().any(File::has_staged_changes),
        has_unstaged_changes: tree.files().iter().any(File::has_unstaged_changes),
        rows,
    }
}

fn project_commit_files(of: &ChangesOf, open: &OpenChanges) -> Option<CommitFileRows> {
    let commit_files = open.files.as_ref()?;
    let review = open.review.as_ref();
    // A pull request's are empty until those between its commits are listed.
    if review.is_some_and(|review| review.listed != Some(commit_files.range())) {
        return None;
    }
    let line_counts = (open.line_counts.as_ref())
        .filter(|line_counts| line_counts.hash == commit_files.hash)
        .map(|line_counts| &line_counts.counts);
    let tree = &commit_files.tree;
    let rows = tree
        .rows()
        .into_iter()
        .enumerate()
        .map(|(index, row)| {
            let node = row.node;
            let file = node.file.as_ref();
            CommitFileRow {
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
                    .and_then(|counts| counts.get(node.path()).copied().flatten()),
                viewed: review.and_then(|review| review.viewed(node.files())),
                is_generated: file.is_some_and(|entry| entry.is_generated),
            }
        })
        .collect();
    Some(CommitFileRows {
        of: of.clone(),
        hash: commit_files.hash.clone(),
        layout: tree.layout(),
        is_ordered: tree.is_ordered(),
        file_count: tree.files().len() as u32,
        generated_paths: (tree.files().iter())
            .filter(|file| file.is_generated)
            .map(|file| file.path.to_str_lossy().into_owned())
            .collect(),
        conflicting_paths: (review.and_then(Review::conflicting_files).into_iter())
            .flatten()
            .map(|path| path.to_str_lossy().into_owned())
            .collect(),
        rows,
    })
}

fn convert_update(
    rendering: &Rendering,
    from: usize,
    done: bool,
    threads: Vec<ThreadRows>,
) -> DiffUpdate {
    let rows = rendering.diff.rows().iter().enumerate().skip(from);
    let rows = rows
        .map(|(index, row)| convert_row(index as u32, row, rendering.place_at(index)))
        .collect();
    DiffUpdate {
        id: rendering.id,
        from: from as u32,
        rows,
        done,
        is_settled: rendering.diff.request.is_settled(),
        threads,
        headed: rendering.headed_rows(),
    }
}

fn convert_row(index: u32, row: &TermRow, place: Option<RowPlace>) -> DiffRow {
    let line_count = row.height().max(1);
    let lines = (0..line_count)
        .map(|line_index| {
            let spans = row
                .line(line_index)
                .map(|(text, format)| Span {
                    text: text.to_owned(),
                    style: convert_style(format.style),
                    link: format.link.as_deref().map(str::to_owned),
                })
                .collect();
            let rest_style = row.rest(line_index).map(convert_style);
            DiffRowLine { spans, rest_style }
        })
        .collect();
    DiffRow {
        index,
        lines,
        place,
    }
}

fn convert_style(style: CellStyle) -> Style {
    Style {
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

fn convert_color(color: CellColor) -> Color {
    match color {
        CellColor::Default => Color::Default,
        CellColor::Palette(index) => Color::Palette { index },
        CellColor::Rgb { r, g, b } => Color::Rgb { r, g, b },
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
    use std::collections::BTreeSet;
    use std::sync::mpsc::{Receiver, channel};
    use std::time::{Duration, Instant};

    use poorgit_core::CheckoutOp;
    use poorgit_git::test_support::{git, isolate};

    use super::*;

    fn repository() -> Result<tempfile::TempDir> {
        let dir = tempfile::tempdir()?;
        git(dir.path(), &["init", "-q", "-b", "main"])?;
        Ok(dir)
    }

    fn open(dir: &Path) -> Result<(Bridge, Receiver<BridgeEvent>)> {
        open_with(config::Config::default(), dir, None)
    }

    fn open_with(
        config: config::Config,
        dir: &Path,
        sequence_editor: Option<PathBuf>,
    ) -> Result<(Bridge, Receiver<BridgeEvent>)> {
        isolate();
        let (sender, events) = channel();
        let sender = Mutex::new(sender);
        let options = Options {
            sequence_editor,
            is_dark: true,
            follows_repository: true,
            asks_for_credentials: true,
        };
        let session = Bridge::open_with(config, dir, options, move |event| {
            if lock(&sender).send(event).is_err() {
                // The test has what it waited for.
            }
        })?;
        Ok((session, events))
    }

    /// What `pick` takes from the first event that it does from.
    fn wait_for<T>(
        events: &Receiver<BridgeEvent>,
        pick: impl Fn(BridgeEvent) -> Option<T>,
    ) -> Result<T> {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            if let Some(picked) = pick(events.recv_timeout(left)?) {
                return Ok(picked);
            }
        }
    }

    /// The text of every row of diff `id`, once all are read.
    fn rendered(events: &Receiver<BridgeEvent>, id: u32) -> Result<Vec<String>> {
        let mut rows: Vec<String> = Vec::new();
        loop {
            let update = wait_for(events, |event| match event {
                BridgeEvent::Rendered { update } if update.id == id => Some(update),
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

    fn commit(summary: &str) -> BridgeCommand {
        BridgeCommand::Commit {
            op: CommitOp::Commit {
                summary: summary.into(),
                description: String::new(),
                skip_hooks: false,
            },
        }
    }

    fn write_script(path: &Path, script: &str) -> Result<()> {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::write(path, format!("#!/bin/sh\n{script}\n"))?;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755))?;
        Ok(())
    }

    #[test]
    fn rebases_with_the_sequence_editor_it_is_given() -> Result<()> {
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
    fn diffs_every_file_in_the_order_they_are_listed() -> Result<()> {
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
        session.send(BridgeCommand::LoadCommitFiles { hash: hash.clone() });
        let diffed = |id, command: fn(DiffView, String) -> BridgeCommand| {
            let view = DiffView {
                slot: 0,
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
        let of_commit = |view, hash: String| BridgeCommand::DiffCommit {
            of: ChangesOf::Commit { hash: hash.clone() },
            hash,
            parent: None,
            view,
        };
        let uncommitted = |view, _| BridgeCommand::DiffFiles {
            staged: false,
            view,
        };

        assert_eq!(diffed(1, of_commit)?, ["b", "a"], "ordered by default");
        let layout = Layout::Tree;
        session.send(BridgeCommand::LayOutCommitFiles { layout });
        assert_eq!(diffed(2, of_commit)?, ["a", "b"]);

        assert_eq!(diffed(3, uncommitted)?, ["a", "b"]);
        session.send(BridgeCommand::Refresh);
        wait_for(&events, |event| {
            let refreshed = matches!(
                event,
                BridgeEvent::Refreshed { .. } | BridgeEvent::RefreshedUnchanged
            );
            refreshed.then_some(())
        })?;
        let layout = Layout::Ordered;
        session.send(BridgeCommand::LayOutFiles { layout });
        wait_for(&events, |event| match event {
            BridgeEvent::FilesChanged { files } => (files.rows.first()?.name == "b").then_some(()),
            _ => None,
        })?;
        assert_eq!(diffed(4, uncommitted)?, ["b", "a"]);
        Ok(())
    }

    #[test]
    fn leaves_generated_files_out_when_asked() -> Result<()> {
        let dir = repository()?;
        std::fs::create_dir(dir.path().join("sub"))?;
        for name in ["a", "sub/Cargo.lock"] {
            std::fs::write(dir.path().join(name), "one\n")?;
        }
        git(dir.path(), &["add", "."])?;
        git(dir.path(), &["commit", "-qm", "files"])?;
        let hash = git(dir.path(), &["rev-parse", "HEAD"])?.trim().to_owned();
        let (session, events) = open(dir.path())?;

        session.send(BridgeCommand::LoadCommitFiles { hash: hash.clone() });
        let files = wait_for(&events, |event| match event {
            BridgeEvent::CommitFilesLoaded { files } => Some(files),
            _ => None,
        })?;
        assert_eq!(files.generated_paths, ["sub/Cargo.lock"]);
        let marked = files.rows.iter().filter(|row| row.is_generated);
        let marked: Vec<_> = marked.map(|row| row.display_path.as_str()).collect();
        assert_eq!(marked, ["sub/Cargo.lock"]);

        let diffed = |id, hides_generated| {
            session.send(BridgeCommand::DiffCommit {
                of: ChangesOf::Commit { hash: hash.clone() },
                hash: hash.clone(),
                parent: None,
                view: DiffView {
                    slot: 0,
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
    fn signs_a_commit_without_a_terminal() -> Result<()> {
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
            BridgeEvent::Committed { failure, .. } => Some(failure),
            _ => None,
        })?;
        assert_eq!(failure, None);
        let commit = git(dir.path(), &["cat-file", "commit", "HEAD"])?;
        assert!(commit.contains("gpgsig signature"), "{commit}");
        Ok(())
    }

    #[test]
    fn refuses_what_needs_a_terminal() -> Result<()> {
        let dir = repository()?;
        let (session, events) = open(dir.path())?;
        session.send(BridgeCommand::Commit {
            op: CommitOp::InEditor {
                message: None,
                skip_hooks: false,
            },
        });
        let failure = wait_for(&events, |event| match event {
            BridgeEvent::Committed { failure, .. } => Some(failure),
            _ => None,
        })?;
        assert_eq!(failure.as_deref(), Some(NO_TERMINAL));
        Ok(())
    }

    #[test]
    fn answers_a_review_it_refuses_as_one_that_failed() -> Result<()> {
        let dir = repository()?;
        let (session, events) = open(dir.path())?;
        let not_open = "The pull request isn't open";
        let pull_request = || "PR".to_owned();
        for (command, refusal) in [
            (
                BridgeCommand::CommentInReview {
                    slot: 0,
                    first_row: 0,
                    last_row: 0,
                    body: "Why?".into(),
                },
                NO_DIFF,
            ),
            (
                BridgeCommand::ReplyToThread {
                    pull_request: pull_request(),
                    thread: "thread".into(),
                    body: "Because".into(),
                },
                not_open,
            ),
            (
                BridgeCommand::DeleteReviewComment {
                    pull_request: pull_request(),
                    id: "comment".into(),
                },
                not_open,
            ),
            (
                BridgeCommand::SubmitReview {
                    pull_request: pull_request(),
                    verdict: Verdict::Comment,
                    summary: String::new(),
                },
                not_open,
            ),
        ] {
            session.send(command);
            let failure = wait_for(&events, |event| match event {
                BridgeEvent::ReviewChanged { failure, .. } => Some(failure),
                _ => None,
            })?;
            assert_eq!(failure.as_deref(), Some(refusal));
        }
        for command in [
            BridgeCommand::MarkViewed {
                pull_request: pull_request(),
                path: "file".into(),
                viewed: true,
                goes_on: true,
            },
            BridgeCommand::FindNextToView {
                pull_request: pull_request(),
                after: None,
            },
        ] {
            session.send(command);
            let failure = wait_for(&events, |event| match event {
                BridgeEvent::Failed { of, message } => Some((of, message)),
                _ => None,
            })?;
            assert_eq!(failure, (Some(FailureOf::Viewing), not_open.to_owned()));
        }
        Ok(())
    }

    #[test]
    fn reads_as_many_rows_of_a_diff_as_are_wanted() -> Result<()> {
        let dir = repository()?;
        std::fs::write(dir.path().join("a"), "line\n".repeat(2000))?;
        let (session, events) = open(dir.path())?;
        session.send(BridgeCommand::DiffFiles {
            staged: false,
            view: DiffView {
                slot: 0,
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
                BridgeEvent::Rendered { update } => Some((update.from as usize, update.rows.len())),
                _ => None,
            })?;
            rows = from + more;
        }
        Ok(())
    }

    #[test]
    fn closes_without_waiting_for_a_commit() -> Result<()> {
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
    fn diffs_a_file_that_the_frontend_has_yet_to_hear_is_hidden_or_gone() -> Result<()> {
        let dir = repository()?;
        std::fs::create_dir(dir.path().join("dir"))?;
        for name in ["dir/a", "dir/b"] {
            std::fs::write(dir.path().join(name), "line\n")?;
        }
        let (session, events) = open(dir.path())?;
        session.send(BridgeCommand::Refresh);
        wait_for(&events, |event| {
            matches!(event, BridgeEvent::Refreshed { .. }).then_some(())
        })?;
        session.send(BridgeCommand::ToggleDirectory { path: "dir".into() });
        for (id, path) in [(1, "gone"), (2, "dir/a")] {
            session.send(BridgeCommand::DiffFile {
                path: path.into(),
                staged: false,
                view: DiffView {
                    slot: 0,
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
            BridgeEvent::Rendered { update } => Some(Ok(update.id)),
            BridgeEvent::Failed { message, .. } => Some(Err(message)),
            _ => None,
        })?;
        assert_eq!(answer, Ok(2));
        Ok(())
    }

    #[test]
    fn says_which_diffs_a_refresh_may_have_changed() -> Result<()> {
        let dir = repository()?;
        for name in ["a", "b"] {
            std::fs::write(dir.path().join(name), "one\n")?;
        }
        let (session, events) = open(dir.path())?;
        let state = &session.state;
        let refresh = |stamps: [u64; 2]| -> Vec<u32> {
            let files = ["a", "b"]
                .into_iter()
                .zip(stamps)
                .map(|(path, stamp)| File {
                    stamp: Some(stamp),
                    ..file(b"??", path)
                });
            let answer = answer_event(refreshed("main", files.collect()), state);
            let outdated = answer.events.iter().filter_map(|event| match event {
                BridgeEvent::DiffOutdated { id } => Some(*id),
                _ => None,
            });
            outdated.collect()
        };
        assert_eq!(refresh([1, 1]), [0; 0]);
        for (slot, path) in [(0, "a"), (1, "b")] {
            session.send(BridgeCommand::DiffFile {
                path: path.into(),
                staged: false,
                view: DiffView {
                    slot,
                    id: slot + 10,
                    renderer: None,
                    columns: 80,
                    rows: 40,
                    rows_wanted: 400,
                    hides_generated: None,
                },
            });
        }
        assert_eq!(refresh([1, 1]), [0; 0]);
        assert_eq!(refresh([1, 2]), [11]);
        assert_eq!(refresh([1, 2]), [11], "until it is asked for again");

        let failed = Event::Rendered {
            slot: 0,
            id: 10,
            request: lock(state).diffs[&0].diff.request.clone(),
            update: Err("no renderer".into()),
        };
        answer_event(failed, state);
        let mut outdated = refresh([1, 2]);
        outdated.sort_unstable();
        assert_eq!(outdated, [10, 11], "one that failed is tried again");
        drop(events);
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
            stamp: None,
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
                op: BranchOp::Checkout(CheckoutOp::Checkout("gone".into())),
                result: Err(BranchFailure::NotFound),
            }),
        };
        let answer = answer_event(asked, &state());
        assert!(matches!(
            answer.events[..],
            [BridgeEvent::BranchDone { .. }]
        ));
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
            let events = answer_event(event, &state).events;
            matches!(events[..], [BridgeEvent::Refreshed { .. }])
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
        let [BridgeEvent::FilesChanged { files }] = &answer_event(ordered, &state).events[..]
        else {
            return Err("no files".into());
        };
        let names: Vec<_> = files.rows.iter().map(|row| row.name.as_str()).collect();
        assert_eq!(names, ["b", "a"]);
        Ok(())
    }

    #[test]
    fn answers_a_remote_that_cant_be_chosen_as_a_list_that_cant_be_loaded() {
        let answer = answer_event(Event::BaseRemoteSet(Err("read-only".into())), &state());
        assert!(matches!(
            &answer.events[..],
            [BridgeEvent::PullRequestsLoaded { problem: Some(problem), .. }] if problem == "read-only"
        ));
    }

    #[test]
    fn asks_for_credentials_only_where_the_frontend_can() {
        let state = state();
        let requested = || Event::CredentialRequested(Credential::Password);
        assert!(matches!(
            &answer_event(requested(), &state).commands[..],
            [Command::AnswerCredential(answer)] if answer.is_empty()
        ));
        lock(&state).asks_for_credentials = true;
        let answer = answer_event(requested(), &state);
        assert!(answer.commands.is_empty());
        assert!(matches!(
            answer.events[..],
            [BridgeEvent::CredentialRequested {
                credential: Credential::Password
            }]
        ));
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
    fn drops_the_files_of_a_commit_that_was_closed_as_they_loaded() {
        let state = state();
        let of = |hash: &str| ChangesOf::Commit { hash: hash.into() };
        let loaded = |hash: &str| {
            let event = Event::CommitFilesLoaded {
                id: 0,
                hash: hash.into(),
                result: Ok(CommitChanges {
                    parent: None,
                    files: vec![file(b"M ", "a")],
                    versions: BTreeMap::new(),
                }),
            };
            let events = answer_event(event, &state).events;
            events.into_iter().find_map(|event| match event {
                BridgeEvent::CommitFilesLoaded { files } => Some(files.of),
                _ => None,
            })
        };
        for hash in ["first", "second"] {
            lock(&state).open.entry(of(hash)).or_default();
        }
        assert_eq!(loaded("first"), Some(of("first")));
        lock(&state).open.remove(&of("first"));
        assert_eq!(loaded("first"), None);
        assert_eq!(loaded("second"), Some(of("second")));
    }

    #[test]
    fn reads_several_diffs_at_once_until_each_is_stopped() -> Result<()> {
        let dir = repository()?;
        for name in ["a", "b"] {
            std::fs::write(dir.path().join(name), format!("{name}\n"))?;
        }
        let (session, events) = open(dir.path())?;
        session.send(BridgeCommand::Refresh);
        wait_for(&events, |event| {
            matches!(event, BridgeEvent::Refreshed { .. }).then_some(())
        })?;
        for (slot, path) in [(0, "a"), (1, "b")] {
            session.send(BridgeCommand::DiffFile {
                path: path.into(),
                staged: false,
                view: DiffView {
                    slot,
                    id: slot + 10,
                    renderer: None,
                    columns: 80,
                    rows: 40,
                    rows_wanted: 400,
                    hides_generated: None,
                },
            });
        }
        let mut done = BTreeSet::new();
        while done.len() < 2 {
            done.insert(wait_for(&events, |event| match event {
                BridgeEvent::Rendered { update } => update.done.then_some(update.id),
                _ => None,
            })?);
        }
        let text = |slot| -> Option<String> {
            let guard = lock(&session.state);
            let rows = guard.diffs.get(&slot)?.diff.rows();
            Some(rows.iter().map(|row| row.text.as_str()).collect())
        };
        assert!(text(0).is_some_and(|text| text.contains("+a") && !text.contains("+b")));
        assert!(text(1).is_some_and(|text| text.contains("+b")));
        session.send(BridgeCommand::StopDiff { slot: 0 });
        assert_eq!(text(0), None);
        assert!(text(1).is_some());
        Ok(())
    }

    #[test]
    fn keeps_line_counts_that_come_once_their_diff_is_stopped() -> Result<()> {
        let dir = repository()?;
        std::fs::write(dir.path().join("a"), "a\n")?;
        git(dir.path(), &["add", "a"])?;
        git(dir.path(), &["commit", "-qm", "files"])?;
        let hash = git(dir.path(), &["rev-parse", "HEAD"])?.trim().to_owned();
        let of = ChangesOf::Commit { hash: hash.clone() };
        let (session, _events) = open(dir.path())?;
        session.send(BridgeCommand::LoadCommitFiles { hash: hash.clone() });
        session.send(BridgeCommand::DiffCommit {
            of: of.clone(),
            hash,
            parent: None,
            view: DiffView {
                slot: 0,
                id: 1,
                renderer: None,
                columns: 80,
                rows: 40,
                rows_wanted: 400,
                hides_generated: None,
            },
        });
        let request = {
            let guard = lock(&session.state);
            guard.diffs.get(&0).context("no diff")?.diff.request.clone()
        };
        session.send(BridgeCommand::StopDiff { slot: 0 });
        let one_line = LineCounts {
            added: 1,
            deleted: 0,
        };
        answer_event(
            Event::LinesCounted {
                diff: CountedDiff {
                    range: request.source.range().context("not between commits")?,
                    ignore_whitespace: request.settings.ignore_whitespace,
                    rename_threshold: request.settings.rename_threshold,
                    hides_generated: false,
                },
                result: Ok(BTreeMap::from([("a".into(), Some(one_line))])),
            },
            &session.state,
        );
        let guard = lock(&session.state);
        let open = guard.open.get(&of).context("not open")?;
        assert_eq!(open.counted_lines.of_whole(&request), Some(one_line));
        Ok(())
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
