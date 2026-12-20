//! UniFFI bridge for non-Rust frontends (such as SwiftUI).
//!
//! Owns the Tokio runtime and a core-side projection of `Snapshot` + `FileTree`
//! so the frontend stays a thin view over ready-to-render rows.

use std::fmt;
use std::path::Path;
use std::sync::{Arc, Mutex, PoisonError};

use libghostty_vt::style::{Style as CellStyle, StyleColor, Underline};
use poorgit_config as config;
use poorgit_core::{
    BranchOp, Command, CommitOp, DiffRequest, Event, FetchTimes, Session, Settings, Snapshot,
    Source, todo_count,
};
use poorgit_filetree::{FileTree, Options as TreeOptions, SortOrder};
use poorgit_git::bstr::{BStr, BString, ByteSlice};
use poorgit_git::{DiffSide, Head, Repo, UpstreamStatus};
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
    pub path: String,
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
    pub graph_prefix: String,
}

#[derive(Debug, Clone, uniffi::Record)]
pub struct FfiCommitFileRow {
    pub index: u32,
    pub path: String,
    pub name: String,
    pub depth: u32,
    pub is_dir: bool,
    pub is_expanded: bool,
    pub previous_path: Option<String>,
    pub status: String,
}

#[derive(Debug, Clone, uniffi::Record)]
pub struct FfiCommitFiles {
    pub hash: String,
    /// How many files the commit changes, collapsed directories' included.
    pub file_count: u32,
    pub rows: Vec<FfiCommitFileRow>,
}

#[derive(Debug, Clone, uniffi::Record)]
pub struct FfiSnapshot {
    pub branch_name: String,
    pub head_hash: String,
    pub is_detached: bool,
    pub operation: Option<String>,
    /// How many files have changes, collapsed directories' included.
    pub file_count: u32,
    pub files: Vec<FfiFileRow>,
    pub branches: Vec<FfiBranch>,
    pub commits: Vec<FfiCommit>,
    pub has_more_commits: bool,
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
    pub path: String,
    pub from: u32,
    pub rows: Vec<FfiDiffRow>,
    pub done: bool,
    pub image_count: u32,
}

#[uniffi::export(callback_interface)]
pub trait SessionListener: Send + Sync {
    fn on_snapshot(&self, snapshot: FfiSnapshot);
    fn on_diff_update(&self, update: FfiDiffUpdate);
    fn on_commit_message(&self, hash: String, message: String);
    fn on_commit_files(&self, files: FfiCommitFiles);
    fn on_status(&self, message: String);
    fn on_error(&self, message: String);
}

struct BridgeState {
    snapshot: Option<Snapshot>,
    tree: FileTree,
    /// The latest commit whose files were loaded.
    commit_files: Option<CommitFiles>,
}

struct CommitFiles {
    hash: String,
    /// What the files' diffs are against: the first parent, or nothing for a root commit.
    parent: Option<String>,
    tree: FileTree,
}

#[derive(uniffi::Object)]
pub struct CoreSession {
    // Keep the Tokio runtime alive for the session's auto-refresh/auto-fetch timers.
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
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_time()
            .build()
            .map_err(|error| FfiError::Message(format!("failed to start runtime: {error}")))?;

        let repo = Repo::open(Path::new(&repo_path))
            .map_err(|error| FfiError::Message(format!("{error:#}")))?;

        let listener: Arc<dyn SessionListener> = Arc::from(listener);
        let state = Arc::new(Mutex::new(BridgeState {
            snapshot: None,
            commit_files: None,
            tree: FileTree::new(tree_options()),
        }));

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
                handle_event(event, &event_state, event_listener.as_ref());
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

    pub fn refresh(&self) {
        self.send(Command::Refresh);
    }

    pub fn load_all_commits(&self) {
        self.send(Command::LoadAllCommits);
    }

    pub fn toggle_staged(&self, path: String) -> Result<(), FfiError> {
        let target = BString::from(path);
        let files = {
            let guard = lock(&self.state);
            let Some(snapshot) = guard.snapshot.as_ref() else {
                return Err(FfiError::Message("repository has not loaded yet".into()));
            };
            snapshot
                .files
                .iter()
                .filter(|file| file.path == target)
                .cloned()
                .collect::<Vec<_>>()
        };

        if files.is_empty() {
            return Err(FfiError::Message("file not found in current status".into()));
        }

        self.send(Command::ToggleStaged(files));
        Ok(())
    }

    pub fn stage_all(&self) {
        self.send(Command::StageAll);
    }

    /// Toggles the tree view of the working tree's files and the commit's files together, as
    /// the frontend has one control for both.
    pub fn toggle_tree_view(&self) {
        let (snapshot, commit_files) = {
            let mut guard = lock(&self.state);
            guard.tree.toggle_show_tree();
            let guard = &mut *guard;
            let commit_files = guard.commit_files.as_mut().map(|commit_files| {
                commit_files.tree.toggle_show_tree();
                project_commit_files(commit_files)
            });
            let snapshot = guard
                .snapshot
                .as_ref()
                .map(|snapshot| project_snapshot(snapshot, &guard.tree));
            (snapshot, commit_files)
        };
        if let Some(snapshot) = snapshot {
            self.listener.on_snapshot(snapshot);
        }
        if let Some(commit_files) = commit_files {
            self.listener.on_commit_files(commit_files);
        }
    }

    pub fn toggle_directory(&self, path: String) {
        let projection = {
            let mut guard = lock(&self.state);
            toggle_collapsed_at(&mut guard.tree, path.as_bytes().as_bstr());
            guard
                .snapshot
                .as_ref()
                .map(|snapshot| project_snapshot(snapshot, &guard.tree))
        };
        if let Some(snapshot) = projection {
            self.listener.on_snapshot(snapshot);
        }
    }

    pub fn request_diff_file(&self, path: String, staged: bool, columns: u16, rows: u16) {
        let target = BString::from(path);
        let side = if staged {
            DiffSide::Staged
        } else {
            let guard = lock(&self.state);
            guard
                .snapshot
                .as_ref()
                .and_then(|snapshot| snapshot.files.iter().find(|file| file.path == target))
                .filter(|file| file.is_untracked())
                .map_or(DiffSide::Unstaged, |_| DiffSide::Untracked)
        };
        let paths = Arc::from([target.clone()]);
        self.render(target, paths, Source::Side(side), columns, rows);
    }

    pub fn request_diff_commit(&self, hash: String, columns: u16, rows: u16) {
        self.render(
            BString::default(),
            Arc::from([]),
            Source::Commit(hash),
            columns,
            rows,
        );
    }

    pub fn load_commit(&self, hash: String) {
        self.send(Command::LoadCommitMessage(hash.clone()));
        self.send(Command::LoadCommitFiles(hash));
    }

    pub fn request_diff_commit_file(
        &self,
        hash: String,
        path: String,
        columns: u16,
        rows: u16,
    ) -> Result<(), FfiError> {
        let target = BString::from(path);
        let (parent, paths) = {
            let guard = lock(&self.state);
            let Some(commit_files) = guard
                .commit_files
                .as_ref()
                .filter(|commit_files| commit_files.hash == hash)
            else {
                return Err(FfiError::Message("commit files have not loaded yet".into()));
            };
            let rows = commit_files.tree.rows();
            let Some(row) = rows.iter().find(|row| row.node.path() == target) else {
                return Err(FfiError::Message("file not found in commit".into()));
            };
            let paths: Arc<[BString]> = commit_files.tree.diff_paths(row.node).into();
            (commit_files.parent.clone(), paths)
        };
        let source = Source::CommitFile { hash, parent };
        self.render(target, paths, source, columns, rows);
        Ok(())
    }

    pub fn toggle_commit_directory(&self, path: String) {
        let projection = {
            let mut guard = lock(&self.state);
            guard.commit_files.as_mut().map(|commit_files| {
                toggle_collapsed_at(&mut commit_files.tree, path.as_bytes().as_bstr());
                project_commit_files(commit_files)
            })
        };
        if let Some(files) = projection {
            self.listener.on_commit_files(files);
        }
    }

    /// Reads the diff being shown through row `rows`, for a frontend scrolled near its end.
    pub fn read_diff(&self, rows: u32) {
        self.send(Command::ReadRender {
            slot: DIFF_SLOT,
            rows: rows as usize,
        });
    }

    pub fn stop_diff(&self) {
        self.send(Command::StopRender(DIFF_SLOT));
    }

    pub fn commit(&self, summary: String, description: Option<String>) {
        self.send(Command::Commit(CommitOp::Commit {
            summary,
            description: description.unwrap_or_default(),
            skip_hooks: false,
        }));
    }

    pub fn checkout_branch(&self, name: String) {
        self.send(Command::Branch(BranchOp::Checkout(name)));
    }
}

impl CoreSession {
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
        self.send(Command::Render {
            slot: DIFF_SLOT,
            request,
            rows_wanted: usize::from(rows) * 4,
        });
    }

    fn send(&self, command: Command) {
        // `Session::send` spawns directly via `tokio::task::spawn_blocking`,
        // so non-Tokio caller threads (such as Swift's main thread) must enter
        // the owned runtime first.
        let _guard = self._runtime.enter();
        self.session.send(command);
    }
}

fn tree_options() -> TreeOptions {
    TreeOptions {
        show_tree: true,
        show_root_item: false,
        sort_order: SortOrder::Mixed,
        sort_case_sensitive: true,
    }
}

fn toggle_collapsed_at(tree: &mut FileTree, path: &BStr) {
    if let Some(index) = tree.rows().iter().position(|row| row.node.path() == path) {
        tree.toggle_collapsed(index);
    }
}

fn handle_event(event: Event, state: &Mutex<BridgeState>, listener: &dyn SessionListener) {
    match event {
        Event::Refreshed(Ok(snapshot)) => {
            let projection = {
                let mut guard = lock(state);
                guard.tree.set_files(snapshot.files.clone());
                let projected = project_snapshot(&snapshot, &guard.tree);
                guard.snapshot = Some(*snapshot);
                projected
            };
            listener.on_snapshot(projection);
        }
        Event::Refreshed(Err(error)) => listener.on_error(error),
        Event::Started(action) => listener.on_status(action.to_string()),
        Event::Staged(Ok(warnings)) => {
            if !warnings.is_empty() {
                listener.on_status(warnings.join("; "));
            }
        }
        Event::Staged(Err(error)) => listener.on_error(error),
        Event::StagedAll(Err(error)) => listener.on_error(error),
        Event::Committed {
            result: Err(error), ..
        } => listener.on_error(error),
        Event::BranchDone {
            result: Err(failure),
            ..
        } => listener.on_error(format!("{failure:?}")),
        Event::Rendered {
            slot,
            request,
            update: Ok(update),
        } => {
            listener.on_diff_update(convert_update(slot, &request, update));
        }
        Event::Rendered {
            update: Err(error), ..
        } => listener.on_error(error),
        Event::RenderNotice(notice) => listener.on_status(notice),
        Event::CommitMessageLoaded {
            hash,
            result: Ok(message),
        } => listener.on_commit_message(hash, message),
        Event::CommitFilesLoaded {
            hash,
            result: Ok(changes),
        } => {
            let projection = {
                let mut guard = lock(state);
                let mut tree = FileTree::new(TreeOptions {
                    show_tree: guard.tree.show_tree(),
                    ..tree_options()
                });
                tree.set_files(changes.files);
                let commit_files = CommitFiles {
                    hash,
                    parent: changes.parent,
                    tree,
                };
                let projection = project_commit_files(&commit_files);
                guard.commit_files = Some(commit_files);
                projection
            };
            listener.on_commit_files(projection);
        }
        Event::CommitMessageLoaded {
            result: Err(error), ..
        }
        | Event::CommitFilesLoaded {
            result: Err(error), ..
        } => listener.on_error(error),
        _ => {}
    }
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

    let files = tree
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
                path: path.to_str_lossy().into_owned(),
                name: row.name().to_str_lossy().into_owned(),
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

    let todos = todo_count(&snapshot.commits.commits);
    let graph_lines = snapshot.commits.graph.render(
        0..snapshot.commits.commits.len().saturating_sub(todos),
        |row| {
            let hash = snapshot
                .commits
                .commits
                .get(todos + row)
                .map_or("", |commit| commit.hash.as_str());
            (hash, ())
        },
        None,
        (),
        (),
    );

    let commits = snapshot
        .commits
        .commits
        .iter()
        .enumerate()
        .map(|(index, commit)| {
            let graph_prefix = index
                .checked_sub(todos)
                .and_then(|graph_index| graph_lines.get(graph_index))
                .map(|spans| spans.iter().map(|span| span.0.as_str()).collect::<String>())
                .unwrap_or_default();
            let short_hash = commit.hash.chars().take(8).collect();
            FfiCommit {
                hash: commit.hash.clone(),
                short_hash,
                author_name: commit.author_name.clone(),
                author_email: commit.author_email.clone(),
                timestamp: commit.timestamp,
                subject: commit.subject.clone(),
                tags: commit.tags.clone(),
                graph_prefix,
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
        operation: snapshot.operation.map(|operation| format!("{operation:?}")),
        file_count: tree.files().len() as u32,
        files,
        branches,
        commits,
        has_more_commits,
    }
}

fn project_commit_files(commit_files: &CommitFiles) -> FfiCommitFiles {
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
                path: node.path().to_str_lossy().into_owned(),
                name: row.name().to_str_lossy().into_owned(),
                depth: row.depth as u32,
                is_dir: !node.is_file(),
                is_expanded: !node.is_file() && !tree.is_collapsed(node),
                previous_path: file
                    .and_then(|entry| entry.previous_path.as_ref())
                    .map(|path| path.to_str_lossy().into_owned()),
                status: file
                    .map(|entry| status_char(entry.short_status[0]))
                    .unwrap_or_default(),
            }
        })
        .collect();
    FfiCommitFiles {
        hash: commit_files.hash.clone(),
        file_count: tree.files().len() as u32,
        rows,
    }
}

fn convert_update(slot: usize, request: &DiffRequest, update: Update) -> FfiDiffUpdate {
    let rows = update
        .rows
        .into_iter()
        .enumerate()
        .map(|(offset, row)| convert_row((update.from + offset) as u32, &row))
        .collect();
    FfiDiffUpdate {
        slot: slot as u32,
        path: request.path.to_str_lossy().into_owned(),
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
