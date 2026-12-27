//! The commit graph beside each commit of the commits panel, as lazygit's
//! `pkg/gui/presentation/graph` draws it: each commit's line in its own style, and the selected
//! commit's lines highlighted over the others.

mod symbols;

use std::ops::Range;

use md5::{Digest as _, Md5};
use poorgit_config::Background;

pub use symbols::Symbols;
use symbols::{CellType, Course, Lines};

/// A run of text in one style.
pub type Span<S> = (String, S);

/// What a pipe does on its row. Its line is drawn across the row's middle, from its start cell to
/// its end cell.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum PipeKind {
    /// Comes down from the row above at its start cell, and ends at the row's commit.
    Terminates,
    /// Leaves the row's commit, and goes down to the row below at its end cell.
    Starts,
    /// Comes down from the row above at its start cell, and goes on down at its end cell.
    Continues,
}

/// A line from one row of the graph to the next. Its integers are narrow since a long history has
/// hundreds of thousands of pipes, kept from one refresh to the next.
#[derive(Debug, Clone, Copy)]
pub struct Pipe {
    /// The row of the commit it starts at, or `None` for the one into the first commit.
    from: Option<u32>,
    /// Whether it leads from a root commit to the empty tree.
    to_empty_tree: bool,
    from_pos: u32,
    to_pos: u32,
    kind: PipeKind,
}

impl Pipe {
    pub fn kind(&self) -> PipeKind {
        self.kind
    }

    /// The row of the commit it starts at, whose style it takes, or `None` for the one into the
    /// first commit.
    pub fn start_row(&self) -> Option<usize> {
        self.from.map(|row| row as usize)
    }

    pub fn start_cell(&self) -> usize {
        self.from_pos as usize
    }

    pub fn end_cell(&self) -> usize {
        self.to_pos as usize
    }

    /// Whether it leads from a root commit to the empty tree, which has no line.
    pub fn leads_to_empty_tree(&self) -> bool {
        self.to_empty_tree
    }

    /// The pipe on the next row, from where it got to on this one to `to_pos`.
    fn moved(&self, to_pos: u32, kind: PipeKind) -> Self {
        Self {
            from_pos: self.to_pos,
            to_pos,
            kind,
            ..*self
        }
    }

    fn left(&self) -> usize {
        self.start_cell().min(self.end_cell())
    }

    fn right(&self) -> usize {
        self.start_cell().max(self.end_cell())
    }
}

/// Works out the pipes of commits given one at a time, children before parents, as when they are
/// drawn while git still lists them.
#[derive(Debug)]
pub struct Layout<Hash> {
    /// The last row's pipes, each with the commit it leads to, or `None` for the empty tree.
    pipes: Vec<(Pipe, Option<Hash>)>,
    next_row: u32,
}

impl<Hash> Default for Layout<Hash> {
    fn default() -> Self {
        Self {
            pipes: Vec::new(),
            next_row: 0,
        }
    }
}

impl<Hash: Clone + PartialEq> Layout<Hash> {
    /// The pipes of the row of the next commit.
    pub fn push(&mut self, hash: Hash, parents: impl IntoIterator<Item = Hash>) -> Vec<Pipe> {
        if self.next_row == 0 {
            let start = Pipe {
                from: None,
                to_empty_tree: false,
                from_pos: 0,
                to_pos: 0,
                kind: PipeKind::Starts,
            };
            self.pipes.push((start, Some(hash.clone())));
        }
        self.pipes = next_pipes(&self.pipes, self.next_row, hash, parents);
        self.next_row += 1;
        self.pipes.iter().map(|(pipe, _)| *pipe).collect()
    }
}

/// The pipes of each commit's row. They depend only on the commits' hashes and parents, not on
/// how they are drawn.
#[derive(Debug, Default)]
pub struct Graph {
    rows: Vec<Vec<Pipe>>,
}

impl Graph {
    /// The graph of commits given by hash and parents, in the order they are listed, children
    /// before parents.
    pub fn new<'a>(commits: impl IntoIterator<Item = (&'a str, &'a [String])>) -> Self {
        let mut layout = Layout::default();
        let rows = commits
            .into_iter()
            .map(|(hash, parents)| layout.push(hash, parents.iter().map(String::as_str)))
            .collect();
        Self { rows }
    }

    /// Adds the graph of other commits, listed after these, that no line joins to them.
    pub fn append(&mut self, other: Graph) {
        let above = u32::try_from(self.rows.len()).unwrap_or(u32::MAX);
        self.rows.extend(other.rows.into_iter().map(|mut pipes| {
            for pipe in &mut pipes {
                pipe.from = pipe.from.map(|row| row.saturating_add(above));
            }
            pipes
        }));
    }

    /// The pipes of `row`, for a frontend that draws them itself rather than as `render`'s text.
    pub fn pipes(&self, row: usize) -> &[Pipe] {
        self.rows.get(row).map_or(&[], Vec::as_slice)
    }

    /// The lines of the commits in `rows`, as spans of text and style. `commit` gives the hash
    /// of a row's commit and the style of the lines that start at it, for the rows above too.
    /// The lines of `selected`, if it is among them, are drawn in `highlight`.
    pub fn render<'a, S: Copy + PartialEq>(
        &self,
        rows: Range<usize>,
        commit: impl Fn(usize) -> (&'a str, S),
        selected: Option<&str>,
        default: S,
        highlight: S,
        symbols: Symbols,
    ) -> Vec<Vec<Span<S>>> {
        self.rows
            .iter()
            .enumerate()
            .take(rows.end)
            .skip(rows.start)
            .map(|(row, pipes)| {
                render_pipes(pipes, row, &commit, selected, default, highlight, symbols)
            })
            .collect()
    }
}

/// The pipes of `row`, each with the commit it leads to, or `None` for the empty tree.
fn next_pipes<Hash: Clone + PartialEq>(
    previous: &[(Pipe, Option<Hash>)],
    row: u32,
    hash: Hash,
    parents: impl IntoIterator<Item = Hash>,
) -> Vec<(Pipe, Option<Hash>)> {
    let this = Some(hash);
    let mut parents = parents.into_iter();
    let first_parent = parents.next();
    // A pipe that ended on the previous row has no bearing on this one, and nor does the pipe
    // from a root commit to the empty tree, since no commit comes after a root commit.
    let current: Vec<(Pipe, Option<Hash>)> = previous
        .iter()
        .filter(|(pipe, to)| pipe.kind != PipeKind::Terminates && to.is_some())
        .cloned()
        .collect();
    // A commit no pipe leads to, as in `git log --all`, goes at the far end.
    let pos = current.iter().find(|(_, to)| *to == this).map_or_else(
        || {
            current
                .iter()
                .map(|(pipe, _)| pipe.to_pos + 1)
                .max()
                .unwrap_or(0)
        },
        |(pipe, _)| pipe.to_pos,
    );

    // Where a pipe ends, the one to the first parent included.
    let mut taken = vec![pos];
    // Where a pipe starts, ends or passes through.
    let mut traversed = Vec::<u32>::new();
    let traversed_by_continuing: Vec<u32> = current
        .iter()
        .filter(|(_, to)| *to != this)
        .map(|(pipe, _)| pipe.to_pos)
        .collect();

    let mut pipes = Vec::with_capacity(current.len() + 2);
    let starts = Pipe {
        from: Some(row),
        to_empty_tree: first_parent.is_none(),
        from_pos: pos,
        to_pos: pos,
        kind: PipeKind::Starts,
    };
    pipes.push((starts, first_parent));

    for (pipe, to) in &current {
        let (to_pos, kind) = if *to == this {
            (pos, PipeKind::Terminates)
        } else if pipe.to_pos < pos {
            let available = (0..).find(|spot| !traversed.contains(spot));
            (available.unwrap_or_default(), PipeKind::Continues)
        } else {
            continue;
        };
        pipes.push((pipe.moved(to_pos, kind), to.clone()));
        traversed.extend(pipe.to_pos.min(to_pos)..=pipe.to_pos.max(to_pos));
        taken.push(to_pos);
    }

    for parent in parents {
        // A new pipe can't end where another ends, nor where a continuing pipe passes.
        let available = (0..)
            .find(|spot| !taken.contains(spot) && !traversed_by_continuing.contains(spot))
            .unwrap_or_default();
        let to_parent = Pipe {
            to_pos: available,
            ..starts
        };
        pipes.push((to_parent, Some(parent)));
        taken.push(available);
        traversed.push(available);
    }

    for (pipe, to) in &current {
        if *to != this && pipe.to_pos > pos {
            // Moving left into any free spot it can reach.
            let mut last = pipe.to_pos;
            for spot in (pos + 1..=pipe.to_pos).rev() {
                if traversed.contains(&spot) {
                    break;
                }
                last = spot;
            }
            pipes.push((pipe.moved(last, PipeKind::Continues), to.clone()));
            traversed.extend(last..=pipe.to_pos);
        }
    }

    pipes.sort_by_key(|(pipe, _)| (pipe.to_pos, pipe.kind));
    pipes
}

#[derive(Debug, Clone, Copy)]
struct Cell<S> {
    lines: Lines,
    cell_type: CellType,
    style: S,
    right_style: Option<S>,
}

impl<S: Copy> Cell<S> {
    /// One without lines.
    fn empty(style: S) -> Self {
        Self {
            lines: Lines::default(),
            cell_type: CellType::Connection,
            style,
            right_style: None,
        }
    }

    fn set_up(&mut self, course: Course, style: S) {
        self.lines.up = Some(course);
        self.style = style;
    }

    fn set_down(&mut self, course: Course, style: S) {
        self.lines.down = Some(course);
        self.style = style;
    }

    fn set_left(&mut self, style: S) {
        self.lines.left = true;
        // A vertical line's style wins over a horizontal one's.
        if self.lines.up.is_none() && self.lines.down.is_none() {
            self.style = style;
        }
    }

    fn set_right(&mut self, style: S, override_style: bool) {
        self.lines.right = true;
        if self.right_style.is_none() || override_style {
            self.right_style = Some(style);
        }
    }

    fn set_across(&mut self, style: S, override_right: bool) {
        self.lines.across = true;
        self.set_left(style);
        self.set_right(style, override_right);
    }

    /// The cell's two characters, each with its style.
    fn spans(&self, symbols: Symbols) -> [Span<S>; 2] {
        let (first, second) = symbols.characters(self.cell_type, self.lines);
        [
            (first.to_owned(), self.style),
            (second.to_owned(), self.right_style.unwrap_or(self.style)),
        ]
    }
}

/// The cell of the commit of a row with `pipes`, and whether it is a merge: every line that
/// starts or ends on a row starts or ends at its commit, and a merge starts one per parent.
pub fn commit_cell(pipes: &[Pipe]) -> (usize, bool) {
    let cell = pipes
        .iter()
        .find_map(|pipe| match pipe.kind {
            PipeKind::Starts => Some(pipe.start_cell()),
            PipeKind::Terminates => Some(pipe.end_cell()),
            PipeKind::Continues => None,
        })
        .unwrap_or_default();
    let starts = pipes
        .iter()
        .filter(|pipe| pipe.kind == PipeKind::Starts)
        .count();
    (cell, starts > 1)
}

/// The last cell that a row with `pipes` draws in.
fn last_cell(pipes: &[Pipe]) -> usize {
    pipes.iter().map(Pipe::right).max().unwrap_or(0)
}

/// The line of a commit with `pipes`, where `style` gives the style of the lines that start at a
/// row.
pub fn render_commit<S: Copy + PartialEq>(
    pipes: &[Pipe],
    style: impl Fn(usize) -> S,
    default: S,
    symbols: Symbols,
) -> Vec<Span<S>> {
    let commit = |row| ("", style(row));
    render_pipes(pipes, 0, commit, None, default, default, symbols)
}

/// The lines that go on down from a commit with `pipes`, as wide as its own line, for the rest of
/// what is shown of it.
pub fn render_below<S: Copy + PartialEq>(
    pipes: &[Pipe],
    style: impl Fn(usize) -> S,
    default: S,
    symbols: Symbols,
) -> Vec<Span<S>> {
    let mut cells = vec![Cell::empty(default); last_cell(pipes) + 1];
    for pipe in pipes {
        if pipe.kind != PipeKind::Terminates && !pipe.to_empty_tree {
            let style = pipe.start_row().map_or(default, &style);
            let cell = &mut cells[pipe.end_cell()];
            cell.set_up(Course::Straight, style);
            cell.set_down(Course::Straight, style);
        }
    }
    joined(&cells, symbols)
}

/// The text of `cells`, in as few spans as their styles allow.
fn joined<S: Copy + PartialEq>(cells: &[Cell<S>], symbols: Symbols) -> Vec<Span<S>> {
    let mut spans: Vec<Span<S>> = Vec::with_capacity(cells.len() * 2);
    for span in cells.iter().flat_map(|cell| cell.spans(symbols)) {
        match spans.last_mut() {
            Some((text, style)) if *style == span.1 => text.push_str(&span.0),
            _ => spans.push(span),
        }
    }
    spans
}

fn render_pipes<'a, S: Copy + PartialEq>(
    pipes: &[Pipe],
    row: usize,
    commit: impl Fn(usize) -> (&'a str, S),
    selected: Option<&str>,
    default: S,
    highlight: S,
    symbols: Symbols,
) -> Vec<Span<S>> {
    let (commit_pos, is_merge) = commit_cell(pipes);
    let max_pos = last_cell(pipes);
    let mut cells = vec![Cell::empty(default); max_pos + 1];

    let render_pipe = |cells: &mut [Cell<S>], pipe: &Pipe, style: S, override_right: bool| {
        let (left, right) = (pipe.left(), pipe.right());
        if left != right {
            for cell in &mut cells[left + 1..right] {
                cell.set_across(style, override_right);
            }
            cells[left].set_right(style, override_right);
            cells[right].set_left(style);
        }
        if matches!(pipe.kind, PipeKind::Starts | PipeKind::Continues) {
            let course = Course::towards(pipe.end_cell(), pipe.start_cell());
            cells[pipe.end_cell()].set_down(course, style);
        }
        if matches!(pipe.kind, PipeKind::Terminates | PipeKind::Continues) {
            let course = Course::towards(pipe.start_cell(), pipe.end_cell());
            cells[pipe.start_cell()].set_up(course, style);
        }
    };

    // Two selected commits one above the other are highlighted only where a visible pipe joins
    // them.
    let is_selected_row = |row: usize| selected.is_some_and(|selected| commit(row).0 == selected);
    let from_selected = |pipe: &Pipe| pipe.start_row().is_some_and(is_selected_row);
    let highlight_pipes = !row.checked_sub(1).is_some_and(is_selected_row)
        || pipes.iter().any(|pipe| {
            from_selected(pipe)
                && (pipe.kind != PipeKind::Terminates || pipe.from_pos != pipe.to_pos)
        });
    let is_selected = |pipe: &Pipe| highlight_pipes && from_selected(pipe);
    let style = |pipe: &Pipe| pipe.start_row().map_or(default, |row| commit(row).1);

    for pipe in pipes.iter().filter(|pipe| !is_selected(pipe)) {
        if pipe.kind == PipeKind::Starts {
            render_pipe(&mut cells, pipe, style(pipe), true);
        }
    }
    for pipe in pipes.iter().filter(|pipe| !is_selected(pipe)) {
        if pipe.kind == PipeKind::Starts {
            continue;
        }
        if pipe.kind == PipeKind::Terminates
            && pipe.start_cell() == commit_pos
            && pipe.end_cell() == commit_pos
        {
            // Only the line is kept, so that the commit symbol has the commit's own style. The pipe
            // into the first commit has no line.
            if pipe.from.is_some() {
                cells[commit_pos].lines.up = Some(Course::Straight);
            }
            continue;
        }
        render_pipe(&mut cells, pipe, style(pipe), false);
    }
    // Box drawing characters can't show every combination of lines in a cell, so the cells the
    // selected commit's lines run through sideways show only those lines. A line that only runs
    // down goes with any other, and the commit's symbol takes the place of the lines in its cell.
    // Branch drawing symbols show every combination.
    let selected_pipes: Vec<&Pipe> = pipes.iter().filter(|pipe| is_selected(pipe)).collect();
    for pipe in selected_pipes
        .iter()
        .filter(|pipe| symbols == Symbols::BoxDrawing && pipe.left() != pipe.right())
    {
        for index in (pipe.left()..=pipe.right()).filter(|&index| index != commit_pos) {
            cells[index].lines = Lines::default();
        }
    }
    for pipe in &selected_pipes {
        render_pipe(&mut cells, pipe, highlight, true);
        if pipe.end_cell() == commit_pos {
            cells[pipe.end_cell()].style = highlight;
        }
    }
    // A root commit's pipe to the empty tree gives its symbol the commit's style, but no line.
    for pipe in pipes {
        if pipe.kind == PipeKind::Starts && pipe.to_empty_tree {
            cells[pipe.end_cell()].lines.down = None;
        }
    }
    // So that a selected commit's line reads as one, it goes over those of others that it crosses,
    // which are seen to go on above and below.
    if symbols == Symbols::BranchDrawing {
        for pipe in &selected_pipes {
            let crossed = cells.iter_mut().take(pipe.right()).skip(pipe.left() + 1);
            for cell in crossed.filter(|cell| cell.style != highlight) {
                let Lines { up, down, .. } = cell.lines;
                if (up, down) == (Some(Course::Straight), Some(Course::Straight)) {
                    cell.lines.across_on_top = true;
                    cell.style = highlight;
                }
            }
        }
    }

    cells[commit_pos].cell_type = if is_merge {
        CellType::Merge
    } else {
        CellType::Commit
    };
    joined(&cells, symbols)
}

/// lazygit's colour for an author, as red, green and blue: a hue, saturation and lightness picked
/// by a hash of the name, in HSLuv so that every author reads about as well against the background.
pub fn author_color(name: &str, background: Background) -> [u8; 3] {
    let hash = Md5::digest(name.as_bytes());
    // lazygit's `randFloat`: the bytes summed modulo 100, as a fraction.
    let fraction = |bytes: &[u8]| {
        f64::from(
            bytes
                .iter()
                .fold(0u32, |sum, &byte| (sum + u32::from(byte)) % 100),
        ) / 100.0
    };
    let (hue, saturation, lightness) = (
        fraction(&hash[0..4]),
        fraction(&hash[4..8]),
        fraction(&hash[8..12]),
    );
    let min_lightness = match background {
        Background::Dark => 0.57,
        Background::Light => 0.31,
    };
    let (red, green, blue) = hsluv::hsluv_to_rgb(
        hue * 360.0,
        (0.8 + 0.2 * saturation) * 100.0,
        (min_lightness + 0.15 * lightness) * 100.0,
    );
    // Clamped to 0–1 first, each fits a byte.
    let byte = |channel: f64| (channel.clamp(0.0, 1.0) * 255.0) as u8;
    [red, green, blue].map(byte)
}

#[cfg(test)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;

    /// Every commit's line, in the style `d`, with `selected`'s highlighted in `h`.
    fn rendered(commits: &[(&str, &[&str])], selected: Option<&str>) -> Vec<Vec<Span<char>>> {
        render_rows(&graph(commits), 0..commits.len(), commits, selected)
    }

    fn graph(commits: &[(&str, &[&str])]) -> Graph {
        let parents: Vec<Vec<String>> = commits
            .iter()
            .map(|(_, parents)| parents.iter().map(|&parent| parent.to_owned()).collect())
            .collect();
        Graph::new(
            commits
                .iter()
                .zip(&parents)
                .map(|((hash, _), parents)| (*hash, parents.as_slice())),
        )
    }

    fn render_rows(
        graph: &Graph,
        rows: Range<usize>,
        commits: &[(&str, &[&str])],
        selected: Option<&str>,
    ) -> Vec<Vec<Span<char>>> {
        let commit = |row: usize| (commits[row].0, 'd');
        graph.render(rows, commit, selected, 'd', 'h', Symbols::BoxDrawing)
    }

    /// Each commit's hash and its graph's text, as lazygit's `TestRenderCommitGraph` writes
    /// them.
    fn drawn(commits: &[(&str, &[&str])], selected: Option<&str>) -> String {
        rendered(commits, selected)
            .iter()
            .zip(commits)
            .map(|(spans, (hash, _))| {
                let line: String = spans.iter().map(|(text, _)| text.as_str()).collect();
                format!("{hash} {line}").trim_end().to_owned() + "\n"
            })
            .collect()
    }

    fn expected(text: &str) -> String {
        text.lines()
            .map(str::trim)
            .filter(|line| !line.is_empty())
            .map(|line| format!("{line}\n"))
            .collect()
    }

    #[test]
    fn draws_graphs_apart() {
        let commits: &[(&str, &[&str])] = &[("1", &["0"]), ("2", &["0"]), ("3", &["2"])];
        let merge: &[(&str, &[&str])] = &[("4", &["5", "6"]), ("6", &["0"]), ("5", &["0"])];
        let mut appended = graph(commits);
        appended.append(graph(merge));
        let all = [commits, merge].concat();
        let apart = [rendered(commits, Some("4")), rendered(merge, Some("4"))].concat();
        assert_eq!(render_rows(&appended, 0..all.len(), &all, Some("4")), apart);
    }

    #[test]
    fn draws_merges() {
        assert_eq!(
            drawn(
                &[
                    ("1", &["2"]),
                    ("2", &["3"]),
                    ("3", &["4"]),
                    ("4", &["5", "7"]),
                    ("7", &["5"]),
                    ("5", &["8"]),
                    ("8", &["9"]),
                    ("9", &["A", "B"]),
                    ("B", &["D"]),
                    ("D", &["D"]),
                    ("A", &["E"]),
                    ("E", &["F"]),
                    ("F", &["D"]),
                    ("D", &["G"]),
                ],
                None
            ),
            expected(
                "1 ○
                 2 ○
                 3 ○
                 4 ◎─╮
                 7 │ ○
                 5 ○─╯
                 8 ○
                 9 ◎─╮
                 B │ ○
                 D │ ○
                 A ○ │
                 E ○ │
                 F ○ │
                 D ○─╯"
            )
        );
    }

    #[test]
    fn draws_from_a_row_as_the_whole_graph_has_it() {
        let commits: [(&str, &[&str]); 5] = [
            ("1", &["2"]),
            ("2", &["3", "5"]),
            ("5", &["4"]),
            ("3", &["4"]),
            ("4", &[]),
        ];
        let graph = graph(&commits);
        let whole = rendered(&commits, Some("2"));
        for start in 0..commits.len() {
            for end in start..=commits.len() {
                assert_eq!(
                    render_rows(&graph, start..end, &commits, Some("2")),
                    whole[start..end],
                    "{start}..{end}"
                );
            }
        }
    }

    #[test]
    fn moves_a_path_left_into_room() {
        assert_eq!(
            drawn(
                &[
                    ("1", &["2"]),
                    ("2", &["3", "4"]),
                    ("4", &["3", "5"]),
                    ("3", &["5"]),
                    ("5", &["6"]),
                    ("6", &["7"]),
                ],
                None
            ),
            expected(
                "1 ○
                 2 ◎─╮
                 4 │ ◎─╮
                 3 ○─╯ │
                 5 ○───╯
                 6 ○"
            )
        );
    }

    #[test]
    fn puts_an_unrelated_commit_at_the_far_end() {
        assert_eq!(
            drawn(
                &[
                    ("1", &["2"]),
                    ("2", &["3", "4"]),
                    ("4", &["3", "5"]),
                    ("Z", &["Z"]),
                    ("3", &["5"]),
                    ("5", &["6"]),
                    ("6", &["7"]),
                ],
                None
            ),
            expected(
                "1 ○
                 2 ◎─╮
                 4 │ ◎─╮
                 Z │ │ │ ○
                 3 ○─╯ │ │
                 5 ○───╯ │
                 6 ○ ╭───╯"
            )
        );
    }

    #[test]
    fn ends_root_commits_and_merged_unrelated_histories() {
        assert_eq!(
            drawn(
                &[("1", &["2"]), ("2", &[]), ("A", &["B"]), ("B", &[])],
                None
            ),
            expected(
                "1 ○
                 2 ○
                 A ○
                 B ○"
            )
        );
        assert_eq!(
            drawn(
                &[("1", &["2", "A"]), ("2", &["3"]), ("A", &[]), ("3", &[])],
                None
            ),
            expected(
                "1 ◎─╮
                 2 ○ │
                 A │ ○
                 3 ○"
            )
        );
    }

    #[test]
    fn continues_paths_past_crossings() {
        assert_eq!(
            drawn(
                &[
                    ("1", &["2"]),
                    ("2", &["3", "4"]),
                    ("3", &["5", "4"]),
                    ("5", &["7", "G"]),
                    ("7", &["8", "A"]),
                    ("8", &["4", "E"]),
                    ("4", &["B"]),
                    ("B", &["C"]),
                    ("C", &["D"]),
                    ("D", &["F"]),
                ],
                None
            ),
            expected(
                "1 ○
                 2 ◎─╮
                 3 ◎─│─╮
                 5 ◎─│─│─╮
                 7 ◎─│─│─│─╮
                 8 ◎─│─│─│─│─╮
                 4 ○─┴─╯ │ │ │
                 B ○ ╭───╯ │ │
                 C ○ │ ╭───╯ │
                 D ○ │ │ ╭───╯"
            )
        );
        assert_eq!(
            drawn(
                &[
                    ("1", &["2", "3", "4", "5"]),
                    ("4", &["2"]),
                    ("2", &["A"]),
                    ("A", &["6", "B"]),
                    ("B", &["C"]),
                ],
                None
            ),
            expected(
                "1 ◎─┬─┬─╮
                 4 │ │ ○ │
                 2 ○─│─╯ │
                 A ◎─│─╮ │
                 B │ │ ○ │"
            )
        );
    }

    #[test]
    fn styles_each_cell_by_the_line_it_shows() {
        let pipe = |from_pos, to_pos, from, kind| Pipe {
            from: Some(from),
            to_empty_tree: false,
            from_pos,
            to_pos,
            kind,
        };
        // The rows of `b1`, `e1`, `a1` and `a2`, whose pipes are drawn.
        let commits = [("b1", 'm'), ("e1", 'g'), ("a1", 'r'), ("a2", 'y')];
        let pipes = [
            pipe(0, 0, 2, PipeKind::Terminates),
            pipe(0, 0, 3, PipeKind::Starts),
            pipe(1, 1, 0, PipeKind::Continues),
            pipe(3, 0, 1, PipeKind::Terminates),
            pipe(0, 2, 3, PipeKind::Starts),
        ];
        let spans = render_pipes(
            &pipes,
            3,
            |row| commits[row],
            None,
            'd',
            'h',
            Symbols::BoxDrawing,
        );
        let styled: Vec<(String, char)> = spans
            .iter()
            .flat_map(|(text, style)| text.chars().map(|c| (c.to_string(), *style)))
            .collect();
        let text: String = styled.iter().map(|(c, _)| c.as_str()).collect();
        let styles: String = styled.iter().map(|(_, style)| *style).collect();
        assert_eq!(text.trim_end(), "◎─│─┬─╯");
        assert_eq!(&styles[..7], "yymyygg");
    }

    /// Each line's characters in the highlight style, others as spaces.
    fn highlighted(commits: &[(&str, &[&str])], selected: &str) -> Vec<String> {
        rendered(commits, Some(selected))
            .iter()
            .map(|spans| {
                let line: String = spans
                    .iter()
                    .map(|(text, style)| {
                        if *style == 'h' {
                            text.clone()
                        } else {
                            " ".repeat(text.chars().count())
                        }
                    })
                    .collect();
                line.trim_end().to_owned()
            })
            .collect()
    }

    #[test]
    fn highlights_the_selected_commits_lines() {
        assert_eq!(
            highlighted(
                &[
                    ("1", &["2"]),
                    ("2", &["3", "4"]),
                    ("4", &["3"]),
                    ("3", &["5"]),
                ],
                "2"
            ),
            ["", "◎─╮", "│ ○", "○"],
            "4's line into 3 stays 4's"
        );
        assert_eq!(
            highlighted(&[("1", &["2"]), ("2", &["3"]), ("3", &[])], "1"),
            ["○", "", ""],
            "a straight line to the next commit isn't highlighted twice"
        );
    }

    #[test]
    fn keeps_other_lines_beside_the_selected_commits() {
        let commits: &[(&str, &[&str])] = &[
            ("P", &["C"]),
            ("A", &["Q"]),
            ("B", &["C"]),
            ("C", &["D"]),
            ("D", &["Q"]),
            ("Q", &[]),
        ];
        let crossing = |selected| {
            let drawn = drawn(commits, Some(selected));
            drawn.lines().nth(3).map(str::to_owned)
        };
        for selected in ["P", "A", "C"] {
            assert_eq!(crossing(selected).as_deref(), Some("C ○─│─╯"), "{selected}");
        }
        assert_eq!(
            crossing("B").as_deref(),
            Some("C ○───╯"),
            "its own line goes over the one it crosses"
        );
    }

    /// The graph in branch drawing symbols, written with the box drawing characters most like them:
    /// `┤` and `┼` are the symbols of two lines that bend, and `○` and `◎` commits with any lines.
    fn detailed(commits: &[(&str, &[&str])], selected: Option<&str>) -> String {
        let look_alike = |symbol| match symbol {
            '\u{f5d0}' => '─',
            '\u{f5d1}' => '│',
            '\u{f5d6}' => '╭',
            '\u{f5d7}' => '╮',
            '\u{f5d8}' => '╰',
            '\u{f5d9}' => '╯',
            '\u{f5e0}' => '┬',
            '\u{f5e3}' => '┴',
            '\u{f5df}' => '┤',
            '\u{f5e8}' => '┼',
            '\u{f5ee}'..='\u{f60d}' if u32::from(symbol) % 2 == 0 => '◎',
            '\u{f5ee}'..='\u{f60d}' => '○',
            other => other,
        };
        let commit = |row: usize| (commits[row].0, 'd');
        let symbols = Symbols::BranchDrawing;
        graph(commits)
            .render(0..commits.len(), commit, selected, 'd', 'h', symbols)
            .iter()
            .zip(commits)
            .map(|(spans, (hash, _))| {
                let symbols = spans.iter().flat_map(|(text, _)| text.chars());
                let line: String = symbols.map(look_alike).collect();
                format!("{hash} {line}").trim_end().to_owned() + "\n"
            })
            .collect()
    }

    #[test]
    fn shows_where_a_branch_leaves_a_merge_with_branch_drawing_symbols() {
        let crossed: &[(&str, &[&str])] = &[
            ("1", &["2", "3"]),
            ("3", &["5"]),
            ("2", &["5", "4"]),
            ("4", &["5"]),
            ("5", &["6", "7"]),
            ("7", &["6"]),
            ("6", &["8"]),
        ];
        for selected in [None, Some("5")] {
            assert_eq!(
                detailed(crossed, selected),
                expected(
                    "1 ◎─╮
                     3 │ ○
                     2 ◎─│─╮
                     4 │ │ ○
                     5 ◎─┼─╯
                     7 │ ○
                     6 ○─╯"
                )
            );
        }
        assert_eq!(
            detailed(crossed, Some("2")).lines().nth(2),
            Some("2 ◎───╮"),
            "the selected commit's line goes over the one it crosses"
        );
        assert_eq!(
            detailed(
                &[
                    ("1", &["2", "3"]),
                    ("3", &["2"]),
                    ("2", &["4", "5"]),
                    ("4", &["6", "7"]),
                    ("6", &["8"]),
                ],
                None
            ),
            expected(
                "1 ◎─╮
                 3 │ ○
                 2 ◎─┤
                 4 ◎─│─╮
                 6 ○ │ │"
            )
        );
        assert_eq!(
            detailed(
                &[
                    ("1", &["2"]),
                    ("2", &["3", "4"]),
                    ("3", &["5", "4"]),
                    ("5", &["7", "8"]),
                    ("7", &["4", "A"]),
                    ("4", &["B"]),
                    ("B", &["C"]),
                ],
                None
            ),
            expected(
                "1 ○
                 2 ◎─╮
                 3 ◎─│─╮
                 5 ◎─│─│─╮
                 7 ◎─│─│─│─╮
                 4 ○─┴─╯ │ │
                 B ○ ╭───╯ │"
            )
        );
    }

    #[test]
    fn joins_commits_to_their_lines_with_branch_drawing_symbols() {
        let mut layout = Layout::default();
        let mut shown = Vec::new();
        for (hash, parents) in [("1", vec!["2", "3"]), ("3", vec!["2"]), ("2", vec![])] {
            let pipes = layout.push(hash, parents);
            let spans = render_commit(&pipes, |_| 'd', 'd', Symbols::BranchDrawing);
            shown.push(spans.into_iter().map(|(text, _)| text).collect::<String>());
        }
        assert_eq!(
            shown,
            [
                // Lines down and to the right, but none up as it is the first.
                "\u{f5fc}\u{f5d0}\u{f5d7} ",
                // Lines up and down.
                "\u{f5d1} \u{f5fb} ",
                // Lines up and to the right, but none down as it is a root.
                "\u{f601}\u{f5d0}\u{f5d9} ",
            ]
        );
    }

    #[test]
    fn styles_the_selected_commits_lines_over_others_with_branch_drawing_symbols() {
        let pipe = |from_pos, to_pos, from, kind| Pipe {
            from: Some(from),
            to_empty_tree: false,
            from_pos,
            to_pos,
            kind,
        };
        let rendered = |commits: &[(&str, char)], pipes: &[Pipe]| -> (String, String) {
            let row = commits.len() - 1;
            let selected = Some("selected");
            let symbols = Symbols::BranchDrawing;
            render_pipes(pipes, row, |row| commits[row], selected, 'd', 'h', symbols)
                .iter()
                .flat_map(|(text, style)| text.chars().map(|symbol| (symbol, *style)))
                .filter(|(symbol, _)| *symbol != ' ')
                .unzip()
        };
        assert_eq!(
            rendered(
                &[("b1", 'm'), ("e1", 'g'), ("a1", 'r'), ("selected", 'y')],
                &[
                    pipe(0, 0, 2, PipeKind::Terminates),
                    pipe(0, 0, 3, PipeKind::Starts),
                    pipe(1, 1, 0, PipeKind::Continues),
                    pipe(3, 0, 1, PipeKind::Terminates),
                    pipe(0, 2, 3, PipeKind::Starts),
                ]
            ),
            (
                "\u{f604}\u{f5d0}\u{f5d0}\u{f5d0}\u{f5e0}\u{f5d0}\u{f5d9}".into(),
                "hhhhhgg".into()
            ),
            "crossing another line"
        );
        assert_eq!(
            rendered(
                &[("b1", 'm'), ("selected", 'c'), ("a1", 'r'), ("a2", 'g')],
                &[
                    pipe(0, 0, 2, PipeKind::Terminates),
                    pipe(1, 0, 0, PipeKind::Terminates),
                    pipe(2, 0, 1, PipeKind::Terminates),
                    pipe(0, 0, 3, PipeKind::Starts),
                    pipe(0, 1, 3, PipeKind::Starts),
                ]
            ),
            (
                "\u{f604}\u{f5d0}\u{f5e8}\u{f5d0}\u{f5d9}".into(),
                "hhmhh".into()
            ),
            "through a cell in which others bend"
        );
    }

    #[test]
    fn describes_each_rows_lines_for_frontends_that_draw_them() {
        let commits: [(&str, &[&str]); 3] = [("1", &["2", "3"]), ("3", &["2"]), ("2", &[])];
        let graph = graph(&commits);
        let described = |row: usize| {
            let pipes = graph.pipes(row);
            let lines: Vec<String> = pipes
                .iter()
                .map(|pipe| {
                    let (kind, from) = (pipe.kind(), pipe.start_row());
                    format!(
                        "{kind:?} {from:?} {}→{}",
                        pipe.start_cell(),
                        pipe.end_cell()
                    )
                })
                .collect();
            (commit_cell(pipes), lines)
        };
        assert_eq!(
            described(0),
            (
                (0, true),
                [
                    "Terminates None 0→0",
                    "Starts Some(0) 0→0",
                    "Starts Some(0) 0→1"
                ]
                .map(String::from)
                .to_vec()
            ),
            "a merge starts a line to each parent"
        );
        assert_eq!(
            described(1),
            (
                (1, false),
                [
                    "Continues Some(0) 0→0",
                    "Terminates Some(0) 1→1",
                    "Starts Some(1) 1→1"
                ]
                .map(String::from)
                .to_vec()
            )
        );
        assert_eq!(
            described(2),
            (
                (0, false),
                [
                    "Terminates Some(0) 0→0",
                    "Terminates Some(1) 1→0",
                    "Starts Some(2) 0→0"
                ]
                .map(String::from)
                .to_vec()
            )
        );
        assert!(
            graph.pipes(2)[2].leads_to_empty_tree(),
            "a root commit's line leads nowhere"
        );
        assert!(
            graph.pipes(3).is_empty(),
            "a row past the graph has no lines"
        );
    }

    #[test]
    fn carries_lines_on_below_a_commit() {
        let commits: [(&str, &[&str]); 5] = [
            ("1", &["2", "3"]),
            ("3", &["4"]),
            ("2", &["4"]),
            ("4", &["5"]),
            ("5", &[]),
        ];
        let mut layout = Layout::default();
        let mut lines = Vec::new();
        for (hash, parents) in commits {
            let pipes = layout.push(hash, parents.iter().copied());
            for spans in [
                render_commit(&pipes, |_| 'd', 'd', Symbols::BoxDrawing),
                render_below(&pipes, |_| 'd', 'd', Symbols::BoxDrawing),
            ] {
                lines.push(spans.into_iter().map(|(text, _)| text).collect::<String>());
            }
        }
        assert_eq!(
            lines,
            [
                "◎─╮ ",
                "│ │ ",
                "│ ○ ",
                "│ │ ",
                "○ │ ",
                "│ │ ",
                "○─╯ ",
                "│   ",
                "○ ",
                "  "
            ]
        );
    }

    #[test]
    fn a_merge_no_line_leads_to_starts_a_line_to_each_parent() {
        assert_eq!(
            drawn(&[("1", &["2"]), ("3", &["2", "4"])], None),
            expected(
                "1 ○
                 3 │ ◎─╮"
            )
        );
    }

    #[test]
    fn gives_each_author_a_lasting_colour_of_their_own() {
        let colour = author_color("Jesse Duffield", Background::Dark);
        assert_eq!(colour, author_color("Jesse Duffield", Background::Dark));
        assert_ne!(colour, author_color("Stefan Haller", Background::Dark));
        assert_ne!(colour, author_color("Jesse Duffield", Background::Light));
    }
}
