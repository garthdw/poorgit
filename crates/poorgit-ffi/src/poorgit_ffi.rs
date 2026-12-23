//! UniFFI bridge for non-Rust frontends (such as SwiftUI).
//!
//! Owns the Tokio runtime and a core-side projection of `Snapshot` + `FileTree`
//! so the frontend stays a thin view over ready-to-render rows.

use std::collections::BTreeMap;
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use libghostty_vt::style::{Style as CellStyle, StyleColor, Underline};
use poorgit_config as config;
use poorgit_core::{
    Command, DiffRequest, Event, FetchTimes, Pipe, PipeKind, Session, Settings, Snapshot, Source,
    commit_cell, todo_count,
};
use poorgit_filetree::{FileTree, Node, Options as TreeOptions};
use poorgit_git::bstr::{BStr, BString, ByteSlice, ByteVec};
use poorgit_git::{
    CommitChanges, DiffSide, File, Head, LineCounts, Repo, UpstreamStatus, short_hash,
    short_ref_name,
};
use poorgit_renderer::Update;
use poorgit_term::Row as TermRow;
use tokio::runtime::Runtime;

uniffi::setup_scaffolding!();

const DIFF_SLOT: usize = 0;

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
}

#[derive(Debug, Clone, uniffi::Record)]
pub struct FfiLineCounts {
    pub added: u64,
    pub deleted: u64,
}

#[derive(Debug, Clone, uniffi::Record)]
pub struct FfiCommitFiles {
    pub hash: String,
    /// How many files the commit changes, collapsed directories' included.
    pub file_count: u32,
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
    /// How many files have changes, collapsed directories' included.
    pub file_count: u32,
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
    pub has_records: bool,
}

#[derive(Debug, Clone, uniffi::Record)]
pub struct FfiDiffUpdate {
    pub slot: u32,
    pub path: BString,
    pub from: u32,
    pub rows: Vec<FfiDiffRow>,
    pub done: bool,
    pub image_count: u32,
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
    InEditor,
    RewordHeadInEditor,
    RewordInEditor {
        base: Option<String>,
        hash: String,
    },
    MergeTool,
}

pub type BranchOp = poorgit_core::BranchOp;

#[uniffi::remote(Enum)]
pub enum BranchOp {
    Checkout(String),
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

/// What the frontend asks: the core's commands, and the bridge's own for the file trees it keeps
/// until the core does (#93).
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
        columns: u16,
        rows: u16,
    },
    /// Diffs every file of commit `hash` against its first parent, `None` for a root commit,
    /// without `git show`'s header, which the frontend shows itself.
    DiffCommit {
        hash: String,
        parent: Option<String>,
        columns: u16,
        rows: u16,
    },
    /// Diffs the file or directory at `path` of the commit whose files were loaded last.
    DiffCommitFile {
        hash: String,
        path: BString,
        columns: u16,
        rows: u16,
    },
    /// Reads the diff being shown through row `rows`, for a frontend scrolled near its end.
    ReadDiff {
        rows: u32,
    },
    StopDiff,
    /// Toggles the tree view of the working tree's files and the commit's files together, as
    /// the frontend has one control for both.
    ToggleTreeView,
    ToggleDirectory {
        path: BString,
    },
    ToggleCommitDirectory {
        path: BString,
    },
}

/// What the session tells the frontend. A core event whose result is `Result<(), E>` carries
/// `failure: Option<E>`; one with a value to give is sent only on success, and `Failed` otherwise.
#[derive(Debug, uniffi::Enum)]
pub enum FfiEvent {
    Refreshed {
        snapshot: FfiSnapshot,
    },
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
    RenderNotice {
        message: String,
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
    Failed {
        message: String,
    },
}

#[uniffi::export(callback_interface)]
pub trait SessionListener: Send + Sync {
    fn on_event(&self, event: FfiEvent);
}

struct BridgeState {
    /// The latest refresh's, but for its files, which `tree` holds.
    snapshot: Option<Snapshot>,
    tree: FileTree,
    /// The latest commit whose files were loaded.
    commit_files: Option<CommitFiles>,
    /// The latest commit whose line counts were loaded, which may come before or after its files.
    commit_line_counts: Option<CommitLineCounts>,
    /// Whose files the frontend asked for last, as commands run at once and can answer out of
    /// order: an older answer would replace the files that `DiffCommitFile` diffs.
    files_wanted: Option<FilesWanted>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum FilesWanted {
    Commit(String),
    Branch(String),
}

impl BridgeState {
    fn new() -> Self {
        Self {
            snapshot: None,
            tree: FileTree::new(tree_options()),
            commit_files: None,
            commit_line_counts: None,
            files_wanted: None,
        }
    }

    fn files_changed(&self) -> Option<FfiEvent> {
        self.snapshot.as_ref().map(|_| FfiEvent::FilesChanged {
            files: project_files(&self.tree),
        })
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
            .filter(|line_counts| line_counts.hash == commit_files.hash)
            .map(|line_counts| &line_counts.counts);
        Some(project_commit_files(commit_files, line_counts))
    }

    fn set_commit_files(&mut self, hash: String, changes: CommitChanges) {
        let mut tree = FileTree::new(TreeOptions {
            layout: self.tree.layout(),
            ..tree_options()
        });
        tree.set_files(changes.files);
        self.commit_files = Some(CommitFiles {
            hash,
            parent: changes.parent,
            tree,
        });
    }
}

struct CommitFiles {
    hash: String,
    /// What the files' diffs are against: the first parent, or nothing for a root commit.
    parent: Option<String>,
    tree: FileTree,
}

struct CommitLineCounts {
    hash: String,
    counts: BTreeMap<BString, Option<LineCounts>>,
}

#[derive(uniffi::Object)]
pub struct CoreSession {
    // Keep the Tokio runtime alive: the session runs its timers and commands on it.
    _runtime: Runtime,
    session: Session,
    state: Arc<Mutex<BridgeState>>,
    listener: Arc<dyn SessionListener>,
    diff_context: u32,
}

#[uniffi::export]
impl CoreSession {
    #[uniffi::constructor]
    pub fn open(
        repo_path: String,
        listener: Box<dyn SessionListener>,
    ) -> Result<Arc<Self>, FfiError> {
        // One worker drives the session's timers; its git work runs on the blocking pool.
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_time()
            .build()
            .map_err(|error| FfiError::Message(format!("failed to start runtime: {error}")))?;

        let repo = Repo::open(Path::new(&repo_path))
            .map_err(|error| FfiError::Message(format!("{error:#}")))?;

        let listener: Arc<dyn SessionListener> = Arc::from(listener);
        let state = Arc::new(Mutex::new(BridgeState::new()));

        let settings = Settings {
            features: config::Features {
                pull_requests: false,
                reviews: false,
                agents: false,
                consumers: false,
            },
            wrap_diffs: false,
            ..Settings::default()
        };

        let diff_context = settings.git.diff_context_size;

        let event_state = Arc::clone(&state);
        let event_listener = Arc::clone(&listener);
        let session = {
            let _guard = runtime.enter();
            Session::open(repo, settings, FetchTimes::default(), move |event| {
                if let Some(event) = convert_event(event, &event_state) {
                    event_listener.on_event(event);
                }
            })
        };

        Ok(Arc::new(Self {
            _runtime: runtime,
            session,
            state,
            listener,
            diff_context,
        }))
    }

    pub fn send(&self, command: FfiCommand) {
        if let Err(message) = self.dispatch(command) {
            self.listener.on_event(FfiEvent::Failed { message });
        }
    }
}

impl CoreSession {
    fn dispatch(&self, command: FfiCommand) -> Result<(), String> {
        match command {
            FfiCommand::Refresh => self.session.send(Command::Refresh),
            FfiCommand::LoadAllCommits => self.session.send(Command::LoadAllCommits),
            FfiCommand::ToggleStaged { path } => self.toggle_staged(path)?,
            FfiCommand::StageAll => self.session.send(Command::StageAll),
            FfiCommand::Branch { op } => self.session.send(Command::Branch(op)),
            FfiCommand::Commit { op } => self.session.send(Command::Commit(op)),
            FfiCommand::LoadCommitMessage { hash } => {
                self.session.send(Command::LoadCommitMessage(hash));
            }
            FfiCommand::LoadCommitFiles { hash } => {
                lock(&self.state).files_wanted = Some(FilesWanted::Commit(hash.clone()));
                self.session.send(Command::LoadCommitFiles(hash))
            }
            FfiCommand::CompareBranch { name } => {
                lock(&self.state).files_wanted = Some(FilesWanted::Branch(name.clone()));
                self.session.send(Command::CompareBranch(name))
            }
            FfiCommand::LoadCommitLineCounts { hash } => {
                self.session.send(Command::LoadCommitLineCounts(hash))
            }
            FfiCommand::DiffFile {
                path,
                staged,
                columns,
                rows,
            } => self.diff_file(path, staged, columns, rows)?,
            FfiCommand::DiffCommit {
                hash,
                parent,
                columns,
                rows,
            } => self.render(
                BString::default(),
                Arc::from([]),
                Source::CommitFile { hash, parent },
                columns,
                rows,
            ),
            FfiCommand::DiffCommitFile {
                hash,
                path,
                columns,
                rows,
            } => self.diff_commit_file(hash, path, columns, rows)?,
            FfiCommand::ReadDiff { rows } => self.session.send(Command::ReadRender {
                slot: DIFF_SLOT,
                rows: rows as usize,
            }),
            FfiCommand::StopDiff => self.session.send(Command::StopRender(DIFF_SLOT)),
            FfiCommand::ToggleTreeView => self.toggle_tree_view(),
            FfiCommand::ToggleDirectory { path } => self.toggle_directory(path),
            FfiCommand::ToggleCommitDirectory { path } => self.toggle_commit_directory(path),
        }
        Ok(())
    }

    fn toggle_staged(&self, target: BString) -> Result<(), String> {
        let files = {
            let guard = lock(&self.state);
            if guard.snapshot.is_none() {
                return Err("repository has not loaded yet".into());
            }
            files_to_stage(&guard.tree, target.as_bstr())
        };
        if files.is_empty() {
            return Err("file not found in current status".into());
        }
        self.session.send(Command::ToggleStaged(files));
        Ok(())
    }

    fn toggle_tree_view(&self) {
        let events = {
            let mut guard = lock(&self.state);
            let layout = guard.tree.layout().toggled();
            guard.tree.set_layout(layout);
            if let Some(commit_files) = &mut guard.commit_files {
                commit_files.tree.set_layout(layout);
            }
            [guard.files_changed(), guard.commit_files_loaded()]
        };
        for event in events.into_iter().flatten() {
            self.listener.on_event(event);
        }
    }

    fn toggle_directory(&self, path: BString) {
        let event = {
            let mut guard = lock(&self.state);
            toggle_collapsed_at(&mut guard.tree, path.as_bstr());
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
                toggle_collapsed_at(&mut commit_files.tree, path.as_bstr());
            }
            guard.commit_files_loaded()
        };
        if let Some(event) = event {
            self.listener.on_event(event);
        }
    }

    fn diff_file(
        &self,
        target: BString,
        staged: bool,
        columns: u16,
        rows: u16,
    ) -> Result<(), String> {
        let (paths, unstaged) = working_tree_diff(&lock(&self.state).tree, target.as_bstr())
            .ok_or("file not found in current status")?;
        let side = if staged { DiffSide::Staged } else { unstaged };
        self.render(target, paths, Source::Side(side), columns, rows);
        Ok(())
    }

    fn diff_commit_file(
        &self,
        hash: String,
        target: BString,
        columns: u16,
        rows: u16,
    ) -> Result<(), String> {
        let (parent, paths) = {
            let guard = lock(&self.state);
            let commit_files = guard
                .commit_files
                .as_ref()
                .filter(|commit_files| commit_files.hash == hash)
                .ok_or("commit files have not loaded yet")?;
            let node =
                node_at(&commit_files.tree, target.as_bstr()).ok_or("file not found in commit")?;
            let paths: Arc<[BString]> = commit_files.tree.diff_paths(node).into();
            (commit_files.parent.clone(), paths)
        };
        let source = Source::CommitFile { hash, parent };
        self.render(target, paths, source, columns, rows);
        Ok(())
    }

    fn render(
        &self,
        path: BString,
        paths: Arc<[BString]>,
        source: Source,
        columns: u16,
        rows: u16,
    ) {
        let rows = rows.max(10);
        let request = DiffRequest {
            path,
            paths,
            source,
            renderer: None,
            columns: columns.max(20),
            rows,
            context: self.diff_context,
            ignore_whitespace: false,
        };
        self.session.send(Command::Render {
            slot: DIFF_SLOT,
            request,
            rows_wanted: usize::from(rows) * 4,
        });
    }
}

fn tree_options() -> TreeOptions {
    TreeOptions {
        show_root_item: false,
        ..TreeOptions::default()
    }
}

fn node_at<'a>(tree: &'a FileTree, path: &BStr) -> Option<&'a Node> {
    tree.rows()
        .into_iter()
        .find(|row| row.node.path() == path)
        .map(|row| row.node)
}

/// The files to stage or unstage for the row at `path`.
fn files_to_stage(tree: &FileTree, path: &BStr) -> Vec<File> {
    node_at(tree, path).map_or_else(Vec::new, |node| node.files().cloned().collect())
}

/// The paths a diff of the working tree's row at `path` is limited to, and the side its unstaged
/// changes are on.
fn working_tree_diff(tree: &FileTree, path: &BStr) -> Option<(Arc<[BString]>, DiffSide)> {
    let node = node_at(tree, path)?;
    let side = if node.is_file() && node.files().any(File::is_untracked) {
        DiffSide::Untracked
    } else {
        DiffSide::Unstaged
    };
    Some((tree.diff_paths(node).into(), side))
}

fn toggle_collapsed_at(tree: &mut FileTree, path: &BStr) {
    if let Some(index) = tree.rows().iter().position(|row| row.node.path() == path) {
        tree.toggle_collapsed(index);
    }
}

/// The frontend's form of `event`, or `None` for one it has no use for yet. Each of the core's
/// events is named, so that a new one's arm is decided here, though the catch-all for the
/// optional features' events means the compiler doesn't insist.
fn convert_event(event: Event, state: &Mutex<BridgeState>) -> Option<FfiEvent> {
    match event {
        Event::Refreshed(Ok(mut snapshot)) => {
            let mut guard = lock(state);
            let files = std::mem::take(&mut snapshot.files);
            // Most refreshes find nothing changed, and the frontend has the last one already.
            let unchanged = guard.tree.files() == files.as_slice()
                && guard
                    .snapshot
                    .as_ref()
                    .is_some_and(|shown| shows_the_same(shown, &snapshot));
            guard.tree.set_files(files);
            let event = (!unchanged).then(|| FfiEvent::Refreshed {
                snapshot: project_snapshot(&snapshot, &guard.tree),
            });
            guard.snapshot = Some(*snapshot);
            event
        }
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
        Event::Rendered {
            slot,
            request,
            update: Ok(update),
        } => Some(FfiEvent::Rendered {
            update: convert_update(slot, request.path, update),
        }),
        Event::RenderNotice(message) => Some(FfiEvent::RenderNotice { message }),
        Event::CommitMessageLoaded {
            hash,
            result: Ok(message),
        } => Some(FfiEvent::CommitMessageLoaded { hash, message }),
        Event::CommitFilesLoaded {
            hash,
            result: Ok(changes),
        } => {
            let mut guard = lock(state);
            if guard.files_wanted != Some(FilesWanted::Commit(hash.clone())) {
                return None;
            }
            guard.set_commit_files(hash, changes);
            guard.commit_files_loaded()
        }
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
            guard.commit_line_counts = Some(CommitLineCounts { hash, counts });
            if shown {
                guard.commit_files_loaded()
            } else {
                None
            }
        }
        Event::BranchCompared {
            branch,
            result: Ok(compared),
        } => {
            let mut guard = lock(state);
            if guard.files_wanted != Some(FilesWanted::Branch(branch.clone())) {
                return None;
            }
            let Some(compared) = compared else {
                guard.commit_files = None;
                return Some(FfiEvent::BranchCompared {
                    branch,
                    comparison: None,
                });
            };
            let comparison = compared.comparison;
            // A refresh compares again, and keeps the directories collapsed unless an end moved.
            let unmoved = guard.commit_files.as_ref().is_some_and(|commit_files| {
                commit_files.hash == comparison.tip
                    && commit_files.parent.as_ref() == Some(&comparison.merge_base)
            });
            if !unmoved {
                guard.set_commit_files(comparison.tip.clone(), compared.changes);
            }
            guard.commit_line_counts = Some(CommitLineCounts {
                hash: comparison.tip.clone(),
                counts: compared.line_counts,
            });
            let files = guard.projected_commit_files()?;
            Some(FfiEvent::BranchCompared {
                branch,
                comparison: Some(FfiBranchComparison {
                    main: short_ref_name(&comparison.main).to_owned(),
                    merge_base: comparison.merge_base,
                    tip: comparison.tip,
                    ahead: comparison.ahead as u32,
                    behind: comparison.behind as u32,
                    files,
                }),
            })
        }
        Event::Refreshed(Err(error))
        | Event::Staged(Err(error))
        | Event::Rendered {
            update: Err(error), ..
        }
        | Event::CommitMessageLoaded {
            result: Err(error), ..
        }
        | Event::CommitFilesLoaded {
            result: Err(error), ..
        }
        | Event::CommitLineCountsLoaded {
            result: Err(error), ..
        }
        | Event::BranchCompared {
            result: Err(error), ..
        } => Some(FfiEvent::Failed { message: error }),
        Event::ConflictsResolved(_)
        | Event::Fetched
        | Event::Discarded { .. }
        | Event::WorktreeAdded { .. }
        | Event::BranchCommitsLoaded { .. }
        | Event::BaseBranchFound { .. }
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
        | Event::CredentialRequested(_)
        | Event::Synced { .. }
        | Event::StashDone { .. }
        | Event::TagDone { .. }
        | Event::RemoteDone { .. }
        | Event::TerminalRequested(_)
        | Event::Undone { .. }
        | Event::PatchBuilt(_)
        | Event::RendererProbed { .. } => None,
        // The events of the core's optional features, which it has when another crate in the
        // same build turns them on, though this one doesn't.
        #[allow(unreachable_patterns)]
        _ => None,
    }
}

/// Whether `project_snapshot` makes the same of both, but for the files, which the tree holds.
fn shows_the_same(old: &Snapshot, new: &Snapshot) -> bool {
    old.head == new.head
        && old.branches == new.branches
        && old.commits.commits == new.commits.commits
        && old.commit_limit == new.commit_limit
        && old.operation == new.operation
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
        operation: snapshot.operation,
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
                has_staged_changes: file.is_some_and(|entry| entry.has_staged_changes()),
                has_unstaged_changes: file.is_some_and(|entry| entry.has_unstaged_changes()),
            }
        })
        .collect();
    FfiFiles {
        file_count: tree.files().len() as u32,
        rows,
    }
}

fn project_commit_files(
    commit_files: &CommitFiles,
    line_counts: Option<&BTreeMap<BString, Option<LineCounts>>>,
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
                    .map(|counts| FfiLineCounts {
                        added: counts.added,
                        deleted: counts.deleted,
                    }),
            }
        })
        .collect();
    FfiCommitFiles {
        hash: commit_files.hash.clone(),
        file_count: tree.files().len() as u32,
        rows,
    }
}

fn convert_update(slot: usize, path: BString, update: Update) -> FfiDiffUpdate {
    let rows = update
        .rows
        .into_iter()
        .enumerate()
        .map(|(offset, row)| convert_row((update.from + offset) as u32, &row))
        .collect();
    FfiDiffUpdate {
        slot: slot as u32,
        path,
        from: update.from as u32,
        rows,
        done: update.done,
        image_count: update.images.len() as u32,
    }
}

fn convert_row(index: u32, row: &TermRow) -> FfiDiffRow {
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
        has_records: !row.records.is_empty(),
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
    use super::*;

    fn file(status: &[u8; 2], path: &str) -> File {
        File {
            path: path.into(),
            previous_path: None,
            short_status: *status,
            conflict_marker_size: poorgit_git::MARKER_SIZE,
        }
    }

    fn tree(files: Vec<File>) -> FileTree {
        let mut tree = FileTree::new(tree_options());
        tree.set_files(files);
        tree
    }

    fn refreshed(head: &str, files: Vec<File>) -> Event {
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
            operation: None,
            rebased_branch: None,
            aborted_merge: None,
            worktrees: Vec::new(),
            submodules: Vec::new(),
        })))
    }

    #[test]
    fn sends_a_refresh_only_when_what_it_shows_changed() {
        let state = Mutex::new(BridgeState::new());
        let sent = |event| convert_event(event, &state).is_some();
        assert!(sent(refreshed("main", vec![file(b" M", "a")])));
        assert!(!sent(refreshed("main", vec![file(b" M", "a")])));
        assert!(sent(refreshed("main", vec![file(b"M ", "a")])));
        assert!(sent(refreshed("topic", vec![file(b"M ", "a")])));
    }

    #[test]
    fn keeps_the_files_asked_for_last_when_an_earlier_ask_answers_after_it() {
        let state = Mutex::new(BridgeState::new());
        let loaded = |hash: &str, path: &str| Event::CommitFilesLoaded {
            hash: hash.into(),
            result: Ok(CommitChanges {
                parent: None,
                files: vec![file(b"M ", path)],
                versions: BTreeMap::new(),
            }),
        };
        lock(&state).files_wanted = Some(FilesWanted::Commit("second".into()));
        assert!(convert_event(loaded("second", "b"), &state).is_some());
        assert!(convert_event(loaded("first", "a"), &state).is_none());
        let guard = lock(&state);
        let commit_files = guard.commit_files.as_ref();
        assert_eq!(
            commit_files.map(|files| files.hash.as_str()),
            Some("second")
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

    #[test]
    fn diffs_an_untracked_file_that_replaces_a_deleted_one_as_untracked() {
        let tree = tree(vec![file(b" D", "a"), file(b"??", "a")]);
        let side = working_tree_diff(&tree, b"a".as_bstr()).map(|(_, side)| side);
        assert_eq!(side, Some(DiffSide::Untracked));
    }
}
