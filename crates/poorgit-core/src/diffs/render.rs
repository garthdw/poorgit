//! Diff and log rendering, renderer probing and entity consumer lookup.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::{Arc, Mutex, OnceLock, mpsc};
use std::time::Duration;

use anyhow::{Result, bail};
use poorgit_config as config;
use poorgit_filetree::parents;
use poorgit_git::bstr::{BStr, BString};
use poorgit_git::{
    Commands, DiffOptions, DiffSide, File, GitCommand, IndexCopy, LineCounts, OrderFile, Repo,
    ToolDiff,
};
use poorgit_graph::Symbols;
use poorgit_renderer::{LogGraph, Render, Update, Values, diff_options, file_order};
use tokio::runtime::Handle;

use crate::protocol::{Command, Event, OnEvent};
use crate::{DiffRange, error_text, lock};

/// What a diff is of.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Source {
    /// A side of the working tree's changes.
    Side(DiffSide),
    /// A commit, by its hash.
    Commit(String),
    /// The log of a branch, beside a graph like that of the commits, under the header of its pull
    /// request, if it has one, as terminal output.
    Log {
        branch: String,
        header: Option<String>,
    },
    /// The log that this command shows, one of `git.allBranchesLogCmds`, or without one, that of
    /// all branches in the look of a branch's.
    AllBranchesLog(Option<String>),
    /// A stash entry, by index.
    Stash(usize),
    /// A path of a commit, against its first parent or nothing for a root commit.
    CommitFile {
        hash: String,
        parent: Option<String>,
    },
    /// The commits from `first` to `last`, as one diff from `first`'s first parent, or nothing
    /// for a root commit. A pull request or branch is one too, from its merge base as `parent`.
    CommitRange {
        first: String,
        parent: Option<String>,
        last: String,
    },
}

impl Source {
    /// The commits it is the changes between, which fix the order to read its files in.
    pub fn range(&self) -> Option<DiffRange> {
        match self {
            Self::CommitFile { hash, parent } => Some((parent.clone(), hash.clone())),
            Self::CommitRange { parent, last, .. } => Some((parent.clone(), last.clone())),
            Self::Side(_)
            | Self::Commit(_)
            | Self::Log { .. }
            | Self::AllBranchesLog(_)
            | Self::Stash(_) => None,
        }
    }

    /// Whether it is the changes of commits, which their hashes fix.
    pub fn is_of_commits(&self) -> bool {
        matches!(
            self,
            Self::Commit(_) | Self::CommitFile { .. } | Self::CommitRange { .. }
        )
    }
}

/// The command that opens a diff in the user's diff tool: that of `source`, limited to `paths` if
/// there are any, which are those of one file or not. A log is no diff, so the tool compares its
/// branch with the files as they are.
pub fn diff_tool_command(
    commands: &Commands,
    source: &Source,
    paths: &[BString],
    is_of_one_file: bool,
) -> Result<GitCommand> {
    let diff = match source.clone() {
        Source::Side(DiffSide::Unstaged) => ToolDiff::Unstaged,
        Source::Side(DiffSide::Staged) => ToolDiff::Staged,
        Source::Side(DiffSide::Untracked) => {
            bail!("git has nothing to compare an untracked file with")
        }
        Source::Commit(hash) => ToolDiff::Commit(hash),
        Source::Log { branch, .. } => ToolDiff::WorkingTreeSince(branch),
        Source::AllBranchesLog(_) => bail!("git's diff tool can't show a log"),
        Source::Stash(_) => bail!("git's diff tool can't show a stash entry"),
        Source::CommitFile { hash, parent } => ToolDiff::Between {
            from: parent,
            to: hash,
        },
        Source::CommitRange { parent, last, .. } => ToolDiff::Between {
            from: parent,
            to: last,
        },
    };
    let paths: Vec<&BStr> = paths.iter().map(AsRef::as_ref).collect();
    commands.difftool_command(&diff, &paths, is_of_one_file)
}

/// What the user can change about every diff while it is shown.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DiffSettings {
    /// How many lines are shown around each change.
    pub context: u32,
    pub ignore_whitespace: bool,
    /// How alike files have to be for a rename, in percent.
    pub rename_threshold: u32,
}

impl From<&config::Git> for DiffSettings {
    fn from(git: &config::Git) -> Self {
        Self {
            context: git.diff_context_size,
            ignore_whitespace: git.ignore_whitespace_in_diff_view,
            rename_threshold: git.rename_similarity_threshold,
        }
    }
}

impl Default for DiffSettings {
    fn default() -> Self {
        Self::from(&config::Git::default())
    }
}

/// What `Command::CountLines` counts the changed lines of, for every file of it at once.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CountedDiff {
    pub range: DiffRange,
    pub ignore_whitespace: bool,
    /// How alike files have to be for a rename, in percent.
    pub rename_threshold: u32,
    /// Whether generated files are left out.
    pub hides_generated: bool,
}

/// How many lines each file changes, by path, `None` for a binary one.
pub type FileLineCounts = BTreeMap<BString, Option<LineCounts>>;

/// What `files` add and delete in all, or `None` if they have no lines to count.
fn total<'a>(files: impl Iterator<Item = &'a Option<LineCounts>>) -> Option<LineCounts> {
    files.flatten().copied().reduce(|total, file| LineCounts {
        added: total.added + file.added,
        deleted: total.deleted + file.deleted,
    })
}

/// The lines counted last, for what a frontend shows of the diff to say how many it changes.
#[derive(Debug, Default)]
pub struct CountedLines {
    /// Without any files until they are counted.
    last: Option<(CountedDiff, FileLineCounts)>,
}

impl CountedLines {
    /// Counts the lines of the diff between commits that `request` shows some or all of, unless
    /// they were the last counted.
    pub fn want(&mut self, request: &DiffRequest) -> Option<Command> {
        self.want_all_of(request.counted()?)
    }

    /// Counts the lines of `diff`, unless they were the last counted.
    pub fn want_all_of(&mut self, diff: CountedDiff) -> Option<Command> {
        if (self.last.as_ref()).is_some_and(|(last, _)| *last == diff) {
            return None;
        }
        self.last = Some((diff.clone(), BTreeMap::new()));
        Some(Command::CountLines(diff))
    }

    /// How many lines each file of `diff` changes, once they are counted.
    pub fn all_of(&self, diff: &CountedDiff) -> Option<&FileLineCounts> {
        let (last, counts) = self.last.as_ref()?;
        (last == diff).then_some(counts)
    }

    /// Takes what `Event::LinesCounted` gives, unless others are wanted by now.
    pub fn counted(&mut self, diff: &CountedDiff, counts: FileLineCounts) {
        if let Some((last, known)) = &mut self.last
            && last == diff
        {
            *known = counts;
        }
    }

    /// How many lines the diff of `request` adds and deletes, once they are counted.
    pub fn of(&self, request: &DiffRequest) -> Option<LineCounts> {
        request.line_counts(self.files_of(request)?)
    }

    /// How many lines all of the diff that `request` shows some of adds and deletes, once they are
    /// counted.
    pub fn of_whole(&self, request: &DiffRequest) -> Option<LineCounts> {
        total(self.files_of(request)?.values())
    }

    fn files_of(&self, request: &DiffRequest) -> Option<&FileLineCounts> {
        self.all_of(&request.counted()?)
    }
}

/// Whether a diff between commits leaves out generated files.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum GeneratedFiles {
    #[default]
    Show,
    /// Leaves them out, naming them above the diff with `hint` on how to show them.
    Hide { hint: String },
}

impl GeneratedFiles {
    pub fn is_hidden(&self) -> bool {
        matches!(self, Self::Hide { .. })
    }

    pub fn hint(&self) -> Option<&str> {
        match self {
            Self::Show => None,
            Self::Hide { hint } => Some(hint.as_str()),
        }
    }
}

/// What a render is asked to show and at what size.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiffRequest {
    /// The file or directory selected, if it is the diff of one.
    pub path: BString,
    /// What to limit the diff to, if anything. Each update of a render has the request.
    pub paths: Arc<[BString]>,
    pub source: Source,
    /// The renderer in `git.diffRenderers`, or none for git's own diff.
    pub renderer: Option<usize>,
    /// The pane's size, which the renderer lays its output out to.
    pub columns: u16,
    pub rows: u16,
    /// These are here for the diff to render again when one is changed.
    pub settings: DiffSettings,
    /// Whether its files are in the order that a renderer's `fileOrderCommand` gives, rather than
    /// by path.
    pub in_order: bool,
    /// Whether generated files are left out of a diff between commits.
    pub generated: GeneratedFiles,
    /// That of the working tree's files it shows, as `FileTree::version` has it, for the diff to
    /// render again once they may have changed.
    pub version: Option<u64>,
}

impl DiffRequest {
    /// Whether the two show the same diff, so that a re-render of one keeps the other's place:
    /// the line it showed, wherever another layout puts it, or failing that its offset, which
    /// still lands nearer that line than the top does.
    pub fn same_content(&self, other: &DiffRequest) -> bool {
        self.path == other.path && self.source == other.source && self.in_order == other.in_order
    }

    /// Whether the two would render alike but for changes to the working tree's files.
    pub fn same_but_version(&self, other: &DiffRequest) -> bool {
        let unversioned = |request: &Self| Self {
            version: None,
            ..request.clone()
        };
        unversioned(self) == unversioned(other)
    }

    /// Whether rendering it again would give the same, as far as can be told.
    pub fn is_settled(&self) -> bool {
        self.source.is_of_commits() || self.version.is_some()
    }

    /// Whether it opens with a diffstat: what `git show` and `git stash show` give, and the whole
    /// diff of a range.
    pub fn opens_with_stat(&self) -> bool {
        match self.source {
            Source::Commit(_) | Source::Stash(_) => true,
            Source::CommitRange { .. } => self.paths.is_empty(),
            _ => false,
        }
    }

    /// What to count for `line_counts`, if it is between commits.
    fn counted(&self) -> Option<CountedDiff> {
        Some(CountedDiff {
            range: self.source.range()?,
            ignore_whitespace: self.settings.ignore_whitespace,
            rename_threshold: self.settings.rename_threshold,
            hides_generated: self.generated.is_hidden(),
        })
    }

    /// How many lines the files it shows add and delete, out of `counts` of all that `counted`
    /// gives. `None` if they have no lines to count, as where all are binary.
    fn line_counts(&self, counts: &FileLineCounts) -> Option<LineCounts> {
        let paths: HashSet<&BStr> = self.paths.iter().map(AsRef::as_ref).collect();
        let is_shown = |path: &BStr| {
            paths.is_empty()
                || paths.contains(BStr::new("."))
                || paths.contains(path)
                || parents(path).any(|parent| paths.contains(parent))
        };
        let shown = counts.iter().filter(|(path, _)| is_shown(path.as_ref()));
        total(shown.map(|(_, counts)| counts))
    }

    /// Whether its long lines wrap, with `wrap_diffs` as `gui.wrapLinesInDiffView`. As in lazygit,
    /// the setting is for diffs, and a log always wraps.
    pub fn wraps(&self, wrap_diffs: bool) -> bool {
        wrap_diffs || matches!(self.source, Source::Log { .. } | Source::AllBranchesLog(_))
    }
}

/// The active renders, keyed by the frontend's pane/slot identifier.
#[derive(Default)]
struct Renders {
    slots: HashMap<usize, RenderSlot>,
}

/// A slot's render. One that finishes starting after a newer one was asked for is stopped rather
/// than kept.
#[derive(Default)]
struct RenderSlot {
    generation: u64,
    current: Option<Running>,
    /// How many rows it was asked to read, which may be before it has started.
    rows_wanted: usize,
}

/// A render, and the files its git command reads, if any, which go once it stops.
struct Running {
    render: Render,
    _index: Option<IndexCopy>,
    _order: Option<Arc<OrderFile>>,
}

impl Renders {
    /// Cancels any render in `slot` and returns its new generation.
    fn begin(&mut self, slot: usize) -> u64 {
        let entry = self.slots.entry(slot).or_default();
        entry.generation += 1;
        entry.current = None;
        entry.rows_wanted = 0;
        entry.generation
    }

    /// Whether no newer render has started in `slot` since `generation`, nor was it stopped.
    fn is_current(&self, slot: usize, generation: u64) -> bool {
        (self.slots.get(&slot)).is_some_and(|entry| entry.generation == generation)
    }

    /// Stores `render` in `slot` if no newer render has started since `generation`.
    fn install(&mut self, slot: usize, generation: u64, render: Running) {
        let entry = self.slots.entry(slot).or_default();
        if entry.generation == generation {
            render.render.read_until(entry.rows_wanted);
            entry.current = Some(render);
        }
    }

    /// Asks the render in `slot`, if any, to read at least `rows` rows.
    fn read_until(&mut self, slot: usize, rows: usize) {
        if let Some(entry) = self.slots.get_mut(&slot) {
            entry.rows_wanted = entry.rows_wanted.max(rows);
            if let Some(render) = &entry.current {
                render.render.read_until(rows);
            }
        }
    }

    /// Stops any render in `slot`.
    fn stop(&mut self, slot: usize) {
        let entry = self.slots.entry(slot).or_default();
        entry.generation += 1;
        entry.current = None;
    }
}

/// The files that change between two commits.
struct Changed {
    files: Vec<File>,
    /// How many lines change in the generated ones, by path, `None` for a binary one.
    generated: FileLineCounts,
}

/// The diff without its generated files.
struct Hidden {
    /// Names those left out, as terminal output.
    notice: String,
    /// What there is besides them.
    paths: Vec<BString>,
}

impl Hidden {
    /// What to show for `request`, a diff of files `changed`, or `None` if none of those is
    /// generated.
    fn of(request: &DiffRequest, hint: &str, changed: &Changed) -> Option<Self> {
        let is_shown = |file: &&File| {
            request.paths.is_empty()
                || (file.paths()).any(|path| {
                    request.paths.iter().any(|shown| {
                        shown == "."
                            || path == shown.as_slice()
                            || parents(path).any(|parent| parent == shown.as_slice())
                    })
                })
        };
        let (generated, mut rest): (Vec<&File>, Vec<&File>) = (changed.files.iter())
            .filter(is_shown)
            .partition(|file| file.is_generated);
        if generated.is_empty() {
            return None;
        }
        let mut notice = format!("Generated files not shown ({hint}):\r\n");
        for file in generated.iter().take(NAMED) {
            let counts = match changed.generated.get(&file.path) {
                Some(Some(LineCounts { added, deleted })) => {
                    format!("\x1b[32m+{added}\x1b[m \x1b[31m-{deleted}\x1b[m")
                }
                _ => "binary".to_owned(),
            };
            // A path is whatever its author made it, escape sequences included.
            let path = (file.path.to_string()).replace(char::is_control, "\u{fffd}");
            notice.push_str(&format!("  {path}  {counts}\r\n"));
        }
        if let Some(more) = generated.len().checked_sub(NAMED).filter(|&more| more > 0) {
            notice.push_str(&format!("  and {more} more\r\n"));
        }
        notice.push_str("\r\n");
        // Renames first, as `FileTree::diff_paths` has them.
        rest.sort_by_key(|file| file.previous_path.is_none());
        let paths = rest.into_iter().flat_map(File::paths);
        Some(Self {
            notice,
            paths: paths.map(ToOwned::to_owned).collect(),
        })
    }
}

/// How many generated files are named above a diff without them.
const NAMED: usize = 10;

/// What a render is to show.
struct Wanted<'a> {
    request: &'a DiffRequest,
    /// The paths of its files in the order to show them, any others after them.
    order: Option<&'a [String]>,
    hidden: Option<Hidden>,
    rows: usize,
}

/// Starts rendering what is `wanted`, falling back to git's own diff if a configured renderer fails to
/// start, reporting that fallback through `on_notice`.
fn start_render(
    commands: &Commands,
    git: &config::Git,
    values: &Values,
    graph_symbols: Symbols,
    wanted: &Wanted,
    on_update: impl Fn(Result<Update, String>) + Clone + Send + 'static,
    on_notice: impl FnOnce(String),
) -> Result<Running> {
    let request = wanted.request;
    let order = wanted.order.map(OrderFile::new).transpose()?.map(Arc::new);
    let renderer = request
        .renderer
        .and_then(|index| git.diff_renderers.get(index));
    let hidden = wanted.hidden.as_ref();
    let paths: Vec<&BStr> = hidden
        .map_or(&*request.paths, |hidden| &hidden.paths)
        .iter()
        .map(AsRef::as_ref)
        .collect();
    let hides_all = hidden.is_some() && paths.is_empty();
    let command = |renderer| {
        let options = DiffOptions {
            context: request.settings.context,
            ignore_whitespace: request.settings.ignore_whitespace,
            rename_threshold: request.settings.rename_threshold,
            order: order.clone(),
            ..diff_options(renderer, git)
        };
        let command = match &request.source {
            // No paths would be all of them, where a commit against itself has no diff.
            Source::CommitFile { hash, .. } | Source::CommitRange { last: hash, .. }
                if hides_all =>
            {
                commands.commit_diff_command(hash, Some(hash), &[], &options)?
            }
            Source::Side(DiffSide::Unstaged) => {
                return commands.unstaged_diff_command(&paths, &options);
            }
            Source::Side(side) => {
                let directory = match side {
                    DiffSide::Untracked => {
                        commands.untracked_directory_command(request.path.as_ref())?
                    }
                    DiffSide::Unstaged | DiffSide::Staged => None,
                };
                match directory {
                    Some(command) => command,
                    None => commands.diff_command(&paths, *side, &options)?,
                }
            }
            Source::Commit(hash) => commands.show_command(hash, &paths, &options)?,
            Source::Log { branch, .. } => commands.log_command(Some(branch)),
            Source::AllBranchesLog(Some(command)) => commands.configured_log_command(command)?,
            Source::AllBranchesLog(None) => commands.log_command(None),
            Source::Stash(index) => commands.stash_show_command(*index, &options),
            Source::CommitFile { hash, parent } => {
                commands.commit_diff_command(hash, parent.as_deref(), &paths, &options)?
            }
            Source::CommitRange { parent, last, .. } => {
                let opens_with_stat = request.opens_with_stat();
                commands.range_diff_command(
                    parent.as_deref(),
                    last,
                    &paths,
                    opens_with_stat,
                    &options,
                )?
            }
        };
        Ok((command, None))
    };
    // As lazygit's `PrefixForWidth`, a rule under a log's header spans the pane.
    let prefix = match &request.source {
        Source::Log {
            header: Some(header),
            ..
        } => format!("{header}\r\n{}\r\n", "─".repeat(values.width.into())).into_bytes(),
        _ => hidden.map_or_else(Vec::new, |hidden| hidden.notice.clone().into_bytes()),
    };
    let has_log_graph = matches!(
        request.source,
        Source::Log { .. } | Source::AllBranchesLog(None)
    );
    let start = |(command, index), renderer| {
        let on_update = on_update.clone();
        let render = Render::start(
            command,
            prefix.clone(),
            has_log_graph.then(|| LogGraph::new(values.background, graph_symbols)),
            renderer,
            values,
            wanted.rows,
            move |update: Result<Update>| on_update(update.map_err(error_text)),
        )?;
        Ok(Running {
            render,
            _index: index,
            _order: order.clone(),
        })
    };
    match start(command(renderer)?, renderer) {
        // As lazygit does, git's own diff stands in for a renderer whose command can't be used.
        Err(error) if renderer.is_some() => {
            on_notice(error_text(error));
            start(command(None)?, None)
        }
        result => result,
    }
}

/// The order to read files in, or why there is none, once whoever asked for it first has found it.
type Order = Arc<OnceLock<Result<Vec<String>, String>>>;

/// How long a diff waits for the order of its files, so that most show in it from the start.
const ORDER_WAIT: Duration = Duration::from_millis(300);

/// A `Command::Render`, and which of its slot's it is.
struct RenderJob {
    slot: usize,
    generation: u64,
    git: Arc<config::Git>,
    id: u32,
    request: DiffRequest,
    rows_wanted: usize,
}

/// How a session's diffs look, whatever each is of.
pub(crate) struct DiffLook {
    pub background: config::Background,
    pub graph_symbols: Symbols,
    pub tab_width: u16,
    pub wrap_diffs: bool,
}

/// The diffs a session renders, and what it has read of their files.
pub(crate) struct Diffs {
    commands: Commands,
    /// One that isn't held across commands, which a diff can't wait for.
    repo: Arc<Mutex<Repo>>,
    look: DiffLook,
    renders: Mutex<Renders>,
    orders: Mutex<HashMap<DiffRange, Order>>,
    /// The files of the range rendered last, by its rename threshold too, for the renders of each
    /// that follow.
    changed: Mutex<Option<(DiffRange, u32, Arc<Changed>)>>,
    /// The latest order of the uncommitted changes.
    uncommitted_order: Mutex<Option<Vec<String>>>,
    on_event: Arc<OnEvent>,
    runtime: Handle,
}

impl Diffs {
    /// Renders on the tokio runtime this is called on.
    pub(crate) fn new(
        commands: Commands,
        repo: Arc<Mutex<Repo>>,
        look: DiffLook,
        on_event: Arc<OnEvent>,
    ) -> Self {
        Self {
            commands,
            repo,
            look,
            renders: Mutex::default(),
            orders: Mutex::default(),
            changed: Mutex::default(),
            uncommitted_order: Mutex::default(),
            on_event,
            runtime: Handle::current(),
        }
    }

    /// Renders `request` in `slot`, in place of what it renders now.
    pub(crate) fn render(
        self: &Arc<Self>,
        git: Arc<config::Git>,
        slot: usize,
        id: u32,
        request: DiffRequest,
        rows_wanted: usize,
    ) {
        let job = RenderJob {
            slot,
            generation: lock(&self.renders).begin(slot),
            git,
            id,
            request,
            rows_wanted,
        };
        let diffs = self.clone();
        match job.request.source.range().filter(|_| job.request.in_order) {
            // A thread of its own, unlike tokio's blocking pool, which quitting would wait for:
            // the order can take long.
            Some(range) => {
                std::thread::spawn(move || diffs.start_in_order(&job, range));
            }
            None => {
                self.runtime.spawn_blocking(move || {
                    let order = (job.request.in_order)
                        .then(|| lock(&diffs.uncommitted_order).clone())
                        .flatten();
                    diffs.start(&job, order.as_deref());
                });
            }
        }
    }

    /// Asks the render in `slot`, if any, to read at least `rows` rows.
    pub(crate) fn read_until(&self, slot: usize, rows: usize) {
        lock(&self.renders).read_until(slot, rows);
    }

    /// Stops any render in `slot`.
    pub(crate) fn stop(&self, slot: usize) {
        lock(&self.renders).stop(slot);
    }

    /// Starts `job`, with its files in `order` or else by path, unless a newer one took its place.
    fn start(&self, job: &RenderJob, order: Option<&[String]>) {
        let &RenderJob {
            slot,
            generation,
            ref git,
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
            tab_width: self.look.tab_width,
            wrap: request.wraps(self.look.wrap_diffs),
            background: self.look.background,
            diff_context: request.settings.context,
        };
        let on_update = {
            // Weak, for a session that was dropped to tell nothing more.
            let on_event = Arc::downgrade(&self.on_event);
            let request = request.clone();
            move |update| {
                let Some(on_event) = on_event.upgrade() else {
                    return;
                };
                on_event(Event::Rendered {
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
        let symbols = self.look.graph_symbols;
        match start_render(
            &self.commands,
            git,
            &values,
            symbols,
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
    fn hidden_in(&self, request: &DiffRequest) -> Result<Option<Hidden>> {
        let Some((hint, range)) = (request.generated.hint()).zip(request.source.range()) else {
            return Ok(None);
        };
        let changed = self.changed_in(range, request.settings.rename_threshold)?;
        Ok(Hidden::of(request, hint, &changed))
    }

    /// The files of `range`, read again only where the last ones were of another.
    fn changed_in(&self, range: DiffRange, rename_threshold: u32) -> Result<Arc<Changed>> {
        let known = lock(&self.changed).clone();
        let known = known.filter(|(of, by, _)| (of, *by) == (&range, rename_threshold));
        Ok(match known {
            Some((_, _, changed)) => changed,
            None => {
                let changed = Arc::new(self.changed_between(&range, rename_threshold)?);
                *lock(&self.changed) = Some((range, rename_threshold, changed.clone()));
                changed
            }
        })
    }

    /// How many lines `diff` changes in each file that it doesn't leave out.
    pub(crate) fn count_lines(&self, repo: &Repo, diff: &CountedDiff) -> Result<FileLineCounts> {
        let (from, to) = &diff.range;
        let from = from.clone().unwrap_or_else(|| repo.empty_tree());
        let threshold = diff.rename_threshold;
        let mut counts = repo.history().line_counts_between(
            &from,
            to,
            &[],
            threshold,
            diff.ignore_whitespace,
        )?;
        if diff.hides_generated {
            let changed = self.changed_in(diff.range.clone(), threshold)?;
            for file in changed.files.iter().filter(|file| file.is_generated) {
                counts.remove(&file.path);
            }
        }
        Ok(counts)
    }

    fn changed_between(&self, (from, to): &DiffRange, threshold: u32) -> Result<Changed> {
        let repo = lock(&self.repo).clone();
        let changes = repo
            .history()
            .changes_between(from.as_deref(), to, threshold)?;
        let files = repo.history().mark_generated(to, changes)?.files;
        let generated: Vec<_> = (files.iter())
            .filter(|file| file.is_generated)
            .flat_map(File::paths)
            .collect();
        let generated = if generated.is_empty() {
            BTreeMap::new()
        } else {
            let from = from.clone().unwrap_or_else(|| repo.empty_tree());
            repo.history()
                .line_counts_between(&from, to, &generated, threshold, false)?
        };
        Ok(Changed { files, generated })
    }

    /// Starts `job` with its files in the order of `range`, or by path if that takes longer than
    /// `ORDER_WAIT`, and then tells the frontend once it is known.
    fn start_in_order(self: &Arc<Self>, job: &RenderJob, range: DiffRange) {
        let (sender, receiver) = mpsc::channel();
        std::thread::spawn({
            let (diffs, git) = (self.clone(), job.git.clone());
            // The receiver waits for it, however long it takes.
            move || sender.send(diffs.order_between(&git, &range)).ok()
        });
        let in_time = receiver.recv_timeout(ORDER_WAIT).ok();
        let is_late = in_time.is_none();
        if is_late {
            self.start(job, None);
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
            Ok(order) => self.start(job, Some(&order)),
            Err(error) => {
                (self.on_event)(Event::RenderNotice(error));
                if !is_late {
                    self.start(job, None);
                }
            }
        }
    }

    /// The order to read the files that change over `range` in. The list of them and their diff can
    /// both ask for it at once, and share an answer. One that failed is worked out again when it is
    /// next asked for.
    pub(crate) fn order_between(
        &self,
        git: &config::Git,
        range: &DiffRange,
    ) -> Result<Vec<String>, String> {
        let order = lock(&self.orders).entry(range.clone()).or_default().clone();
        let paths = order.get_or_init(|| {
            let (from, to) = range;
            let start = (from.clone()).unwrap_or_else(|| lock(&self.repo).empty_tree());
            self.order_files(git, &start, Some(to)).map_err(error_text)
        });
        if paths.is_err() {
            let mut orders = lock(&self.orders);
            if (orders.get(range)).is_some_and(|known| Arc::ptr_eq(known, &order)) {
                orders.remove(range);
            }
        }
        paths.clone()
    }

    /// The order to read the uncommitted changes in, against `head`, which their diffs then have.
    pub(crate) fn order_uncommitted(&self, git: &config::Git, head: &str) -> Result<Vec<String>> {
        let paths = self.order_files(git, head, None)?;
        *lock(&self.uncommitted_order) = Some(paths.clone());
        Ok(paths)
    }

    fn order_files(&self, git: &config::Git, from: &str, to: Option<&str>) -> Result<Vec<String>> {
        let renderer = git
            .file_orderer()
            .ok_or_else(|| anyhow::anyhow!("No diff renderer has a fileOrderCommand"))?;
        file_order(renderer, self.commands.workdir(), from, to)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;

    #[test]
    fn counts_the_lines_of_the_files_a_diff_shows() {
        let lines = |added, deleted| Some(LineCounts { added, deleted });
        let counts = BTreeMap::from([
            ("image.png".into(), None),
            ("src/a".into(), lines(1, 2)),
            ("src/deep/b".into(), lines(10, 20)),
            ("src2/c".into(), lines(100, 200)),
        ]);
        let counted = |paths: &[&str]| {
            let request = DiffRequest {
                path: BString::default(),
                paths: paths.iter().map(|&path| path.into()).collect(),
                source: Source::Commit("c".into()),
                renderer: None,
                columns: 80,
                rows: 40,
                settings: DiffSettings::default(),
                in_order: false,
                generated: GeneratedFiles::Show,
                version: None,
            };
            request.line_counts(&counts)
        };
        assert_eq!(counted(&[]), lines(111, 222), "the whole diff");
        assert_eq!(counted(&["src/a"]), lines(1, 2));
        assert_eq!(counted(&["src"]), lines(11, 22), "not `src2`");
        assert_eq!(
            counted(&["src", "src/a"]),
            lines(11, 22),
            "a file two paths cover counts once"
        );
        assert_eq!(counted(&["image.png"]), None);
    }
}
