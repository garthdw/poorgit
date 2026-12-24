//! Diff and log rendering, renderer probing and entity consumer lookup.

use std::collections::{BTreeMap, HashMap, HashSet};
#[cfg(feature = "consumers")]
use std::path::Path;
use std::sync::Arc;

#[cfg(feature = "consumers")]
use anyhow::Context as _;
use anyhow::Result;
use poorgit_config as config;
use poorgit_filetree::parents;
use poorgit_git::Commands;
use poorgit_git::bstr::{BStr, BString};
use poorgit_git::{DiffOptions, DiffSide, File, IndexCopy, LineCounts, OrderFile};
#[cfg(feature = "consumers")]
use poorgit_renderer::{
    Consumers, ConsumersValues, consumers_command, next_depth, run_consumers_command,
};
use poorgit_renderer::{Render, Update, Values, diff_options};

use crate::{Command, DiffRange, error_text};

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
            Self::Side(_) | Self::Commit(_) | Self::Log { .. } | Self::Stash(_) => None,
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

/// What `Command::CountLines` counts the changed lines of, for every file of it at once.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CountedDiff {
    pub range: DiffRange,
    pub ignore_whitespace: bool,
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
        let diff = request.counted()?;
        if (self.last.as_ref()).is_some_and(|(last, _)| *last == diff) {
            return None;
        }
        self.last = Some((diff.clone(), BTreeMap::new()));
        Some(Command::CountLines(diff))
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
        let (last, counts) = self.last.as_ref()?;
        (request.counted().as_ref() == Some(last)).then_some(counts)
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
    /// Leaves out the changes to generated files between commits, naming the files above the diff
    /// with this on how to have them shown.
    pub hides_generated: Option<String>,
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

    /// What to count for `line_counts`, if it is between commits.
    fn counted(&self) -> Option<CountedDiff> {
        Some(CountedDiff {
            range: self.source.range()?,
            ignore_whitespace: self.ignore_whitespace,
            hides_generated: self.hides_generated.is_some(),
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

/// The files that change between two commits.
pub(crate) struct Changed {
    pub files: Vec<File>,
    /// How many lines change in the generated ones, by path, `None` for a binary one.
    pub generated: FileLineCounts,
}

/// The diff without its generated files.
pub(crate) struct Hidden {
    /// Names those left out, as terminal output.
    notice: String,
    /// What there is besides them.
    paths: Vec<BString>,
}

impl Hidden {
    /// What to show for `request`, a diff of files `changed`, or `None` if none of those is
    /// generated.
    pub(crate) fn of(request: &DiffRequest, hint: &str, changed: &Changed) -> Option<Self> {
        let is_shown = |file: &&File| {
            request.paths.is_empty()
                || (file.paths()).any(|path| request.paths.iter().any(|shown| is_in(path, shown)))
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

/// Whether `path` is `of`, or in it, `.` being everything.
fn is_in(path: &BStr, of: &BString) -> bool {
    of == "."
        || path
            .strip_prefix(of.as_slice())
            .is_some_and(|rest| rest.is_empty() || rest.starts_with(b"/"))
}

/// What a render is to show.
pub(crate) struct Wanted<'a> {
    pub request: &'a DiffRequest,
    /// The paths of its files in the order to show them, any others after them.
    pub order: Option<&'a [String]>,
    pub hidden: Option<Hidden>,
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
    let hidden = wanted.hidden.as_ref();
    let paths: Vec<&BStr> = hidden
        .map_or(&*request.paths, |hidden| &hidden.paths)
        .iter()
        .map(AsRef::as_ref)
        .collect();
    let hides_all = hidden.is_some() && paths.is_empty();
    let command = |renderer| {
        let options = DiffOptions {
            context: request.context,
            ignore_whitespace: request.ignore_whitespace,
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
        _ => hidden.map_or_else(Vec::new, |hidden| hidden.notice.clone().into_bytes()),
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
                context: 3,
                ignore_whitespace: false,
                in_order: false,
                hides_generated: None,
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
