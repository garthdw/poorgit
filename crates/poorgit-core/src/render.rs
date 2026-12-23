//! Diff and log rendering, renderer probing and entity consumer lookup.

use std::collections::HashMap;
#[cfg(feature = "consumers")]
use std::path::Path;
use std::sync::Arc;

#[cfg(feature = "consumers")]
use anyhow::Context as _;
use anyhow::Result;
use poorgit_config as config;
use poorgit_git::Commands;
use poorgit_git::bstr::{BStr, BString};
use poorgit_git::{DiffOptions, DiffSide, IndexCopy, OrderFile};
#[cfg(feature = "consumers")]
use poorgit_renderer::{
    Consumers, ConsumersValues, consumers_command, next_depth, run_consumers_command,
};
use poorgit_renderer::{Render, Update, Values, diff_options};

use crate::{DiffRange, error_text};

/// What a diff is of.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Source {
    /// A side of the working tree's changes.
    Side(DiffSide),
    /// A commit, by its hash.
    Commit(String),
    /// The log of a branch, as lazygit shows it, under the header of its pull request, if it
    /// has one, as terminal output.
    Log {
        branch: String,
        header: Option<String>,
    },
    /// A stash entry, by index.
    Stash(usize),
    /// A path of a commit, against its first parent or nothing for a root commit.
    CommitFile {
        hash: String,
        parent: Option<String>,
    },
    /// The commits from `first` to `last`, as one diff from `first`'s first parent, or nothing
    /// for a root commit.
    CommitRange {
        first: String,
        parent: Option<String>,
        last: String,
    },
}

impl Source {
    /// The commits it is the changes between, which fix the order to read its files in.
    pub(crate) fn range(&self) -> Option<DiffRange> {
        match self {
            Self::CommitFile { hash, parent } => Some((parent.clone(), hash.clone())),
            Self::CommitRange { parent, last, .. } => Some((parent.clone(), last.clone())),
            Self::Side(_) | Self::Commit(_) | Self::Log { .. } | Self::Stash(_) => None,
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
    /// The lines of context, and whether whitespace is ignored, so that changing either renders
    /// the diff again.
    pub context: u32,
    pub ignore_whitespace: bool,
    /// Whether its files are in the order that a renderer's `fileOrderCommand` gives, rather than
    /// by path.
    pub in_order: bool,
}

impl DiffRequest {
    /// Whether the two show the same diff, so that a re-render of one keeps the other's place:
    /// the line it showed, wherever another layout puts it, or failing that its offset, which
    /// still lands nearer that line than the top does.
    pub fn same_content(&self, other: &DiffRequest) -> bool {
        self.path == other.path && self.source == other.source && self.in_order == other.in_order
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

    /// Whether its long lines wrap, with `wrap_diffs` as `gui.wrapLinesInDiffView`. As in lazygit,
    /// the setting is for diffs, and a log always wraps.
    pub fn wraps(&self, wrap_diffs: bool) -> bool {
        wrap_diffs || matches!(self.source, Source::Log { .. })
    }
}

/// What the consumers were asked of.
#[cfg(feature = "consumers")]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConsumersRequest {
    /// The renderer in `git.diffRenderers` whose `consumersCommand` is asked.
    pub renderer: usize,
    pub entity: String,
    /// Relative to the repo root.
    pub path: String,
    /// How many steps of dependents; 0 for all of them.
    pub depth: u32,
}

#[cfg(feature = "consumers")]
impl ConsumersRequest {
    /// The same, at the next depth.
    pub fn deeper(&self) -> Self {
        Self {
            depth: next_depth(self.depth),
            ..self.clone()
        }
    }
}

/// The active renders, keyed by the frontend's pane/slot identifier.
#[derive(Default)]
pub(crate) struct Renders {
    slots: HashMap<usize, RenderSlot>,
}

/// A slot's render. One that finishes starting after a newer one was asked for is stopped rather
/// than kept.
#[derive(Default)]
struct RenderSlot {
    generation: u64,
    current: Option<Running>,
}

/// A render, and the files its git command reads, if any, which go once it stops.
pub(crate) struct Running {
    render: Render,
    _index: Option<IndexCopy>,
    _order: Option<Arc<OrderFile>>,
}

impl Renders {
    /// Cancels any render in `slot` and returns its new generation.
    pub(crate) fn begin(&mut self, slot: usize) -> u64 {
        let entry = self.slots.entry(slot).or_default();
        entry.generation += 1;
        entry.current = None;
        entry.generation
    }

    /// Whether no newer render has started in `slot` since `generation`, nor was it stopped.
    pub(crate) fn is_current(&self, slot: usize, generation: u64) -> bool {
        (self.slots.get(&slot)).is_some_and(|entry| entry.generation == generation)
    }

    /// Stores `render` in `slot` if no newer render has started since `generation`.
    pub(crate) fn install(&mut self, slot: usize, generation: u64, render: Running) {
        let entry = self.slots.entry(slot).or_default();
        if entry.generation == generation {
            entry.current = Some(render);
        }
    }

    /// Asks the render in `slot`, if any, to read at least `rows` rows.
    pub(crate) fn read_until(&self, slot: usize, rows: usize) {
        if let Some(render) = self
            .slots
            .get(&slot)
            .and_then(|entry| entry.current.as_ref())
        {
            render.render.read_until(rows);
        }
    }

    /// Stops any render in `slot`.
    pub(crate) fn stop(&mut self, slot: usize) {
        let entry = self.slots.entry(slot).or_default();
        entry.generation += 1;
        entry.current = None;
    }
}

/// What a render is to show.
pub(crate) struct Wanted<'a> {
    pub request: &'a DiffRequest,
    /// The paths of its files in the order to show them, any others after them.
    pub order: Option<&'a [String]>,
    pub rows: usize,
}

/// Starts rendering what is `wanted`, falling back to git's own diff if a configured renderer fails to
/// start, reporting that fallback through `on_notice`.
pub(crate) fn start_render(
    commands: &Commands,
    git: &config::Git,
    values: &Values,
    wanted: &Wanted,
    on_update: impl Fn(Result<Update, String>) + Clone + Send + 'static,
    on_notice: impl FnOnce(String),
) -> Result<Running> {
    let request = wanted.request;
    let order = wanted.order.map(OrderFile::new).transpose()?.map(Arc::new);
    let renderer = request
        .renderer
        .and_then(|index| git.diff_renderers.get(index));
    let paths: Vec<&BStr> = request.paths.iter().map(AsRef::as_ref).collect();
    let command = |renderer| {
        let options = DiffOptions {
            context: request.context,
            ignore_whitespace: request.ignore_whitespace,
            order: order.clone(),
            ..diff_options(renderer, git)
        };
        let command = match &request.source {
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
            Source::Log { branch, .. } => commands.branch_log_command(branch),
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
        _ => Vec::new(),
    };
    let start = |(command, index), renderer| {
        let on_update = on_update.clone();
        let render = Render::start(
            command,
            prefix.clone(),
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

/// What depends on the entity `request` names, as its renderer's `consumersCommand` reports.
#[cfg(feature = "consumers")]
pub fn find_consumers(
    git: &config::Git,
    workdir: &Path,
    request: &ConsumersRequest,
) -> Result<Consumers> {
    let renderer = git
        .diff_renderers
        .get(request.renderer)
        .context("The diff renderer has no consumersCommand")?;
    let command = consumers_command(
        renderer,
        &ConsumersValues {
            entity: &request.entity,
            path: &request.path,
            depth: request.depth,
        },
    )?;
    run_consumers_command(&command, workdir)
}
