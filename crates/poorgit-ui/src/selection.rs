//! Selecting lines of a diff pane: a line, a range, or a hunk, which is a run of change lines.

use std::collections::HashMap;
use std::ops::Range;

use poorgit_diff::{DiffLine, Kind};

/// What a row of a diff stands for, as far as selecting goes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Row {
    pub kind: RowKind,
    /// The entity the renderer places the row in, where it states entities.
    pub entity: Option<RowEntity>,
    /// Tells the files of a rendering apart, by the order they first come in; `None` for a row
    /// that shows no file's line.
    pub file: Option<usize>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RowEntity {
    /// Tells the entities of a rendering apart by their file and id.
    pub id: usize,
    /// 1-based; `None` for a row outside every unit, such as the entity's header.
    pub unit: Option<u32>,
}

impl Row {
    /// The rows of a rendering, from the diff lines each shows.
    pub fn of_rendering(lines: &[Vec<DiffLine>]) -> Vec<Row> {
        let mut ids: HashMap<(&str, &str), usize> = HashMap::new();
        let mut files: HashMap<&str, usize> = HashMap::new();
        lines
            .iter()
            .map(|shown| {
                let entity = shown.iter().find_map(|line| {
                    let entity = line.entity.as_ref()?;
                    let next = ids.len();
                    let id = *ids.entry((&line.path, &entity.id)).or_insert(next);
                    Some(RowEntity {
                        id,
                        unit: entity.unit,
                    })
                });
                let file = shown
                    .first()
                    .filter(|line| !line.path.is_empty())
                    .map(|line| {
                        let next = files.len();
                        *files.entry(&line.path).or_insert(next)
                    });
                Row {
                    kind: RowKind::of(shown),
                    entity,
                    file,
                }
            })
            .collect()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum RowKind {
    Added,
    Deleted,
    /// A span of changes.
    Span,
    /// A row standing for changes of more than one kind.
    Change,
    /// A line of context, or a row the renderer only places in a unit or entity.
    Context,
    /// A file or hunk header, or the `\ No newline` marker.
    Header,
    /// A row that shows no line of the file.
    Other,
}

impl RowKind {
    pub fn of(lines: &[DiffLine]) -> Self {
        let kinds = lines.iter().map(|line| match line.kind {
            Kind::Added { .. } => RowKind::Added,
            Kind::Deleted { .. } => RowKind::Deleted,
            Kind::Span { .. } => RowKind::Span,
            Kind::Context { .. } => RowKind::Context,
            Kind::FileHeader | Kind::HunkHeader { .. } | Kind::NoNewline => RowKind::Header,
        });
        kinds
            .reduce(|row, line| match (row.is_change(), line.is_change()) {
                _ if row == line => row,
                (true, true) => RowKind::Change,
                (true, false) => row,
                (false, true) => line,
                // Context over a header.
                (false, false) => row.min(line),
            })
            .unwrap_or(RowKind::Other)
    }

    pub fn is_change(self) -> bool {
        matches!(
            self,
            RowKind::Added | RowKind::Deleted | RowKind::Span | RowKind::Change
        )
    }
}

/// What hunk mode selects.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Blocks {
    /// A run of change rows, or a change unit where the renderer states entities.
    Hunks,
    /// A whole entity, where the renderer states entities.
    Entities,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Line,
    /// A `sticky` range, started with `v`, is extended by every move; another, started by
    /// extending with shift, goes back to a line at the next plain move. Extended from hunk mode
    /// where the renderer states entities, it grows by its `blocks`.
    Range {
        sticky: bool,
        blocks: Option<Blocks>,
    },
    /// `user_enabled` when `a` turned it on, rather than `gui.useHunkModeInDiffView` or the
    /// renderer stating entities; only then does escape turn it off before leaving the pane.
    Hunk {
        user_enabled: bool,
        blocks: Blocks,
    },
}

/// The selected rows: from `anchor` to `cursor`, both included, which are the same row in line
/// mode. In hunk mode the cursor is on the hunk's first row and the anchor on its last.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Selection {
    pub cursor: usize,
    pub anchor: usize,
    pub mode: Mode,
}

impl Selection {
    pub fn line(row: usize) -> Self {
        Self {
            cursor: row,
            anchor: row,
            mode: Mode::Line,
        }
    }

    fn hunk(block: Range<usize>, user_enabled: bool, blocks: Blocks) -> Self {
        Self {
            cursor: block.start,
            anchor: block.end - 1,
            mode: Mode::Hunk {
                user_enabled,
                blocks,
            },
        }
    }

    /// The cursor moved to `row`, stretching a sticky range and ending any other.
    fn moved_to(self, row: usize) -> Self {
        match self.mode {
            Mode::Range { sticky: true, .. } => Self {
                cursor: row,
                ..self
            },
            _ => Self::line(row),
        }
    }

    pub fn rows(&self) -> Range<usize> {
        self.cursor.min(self.anchor)..self.cursor.max(self.anchor) + 1
    }

    /// The rows selected, in runs: those of the block selected in hunk mode, which leave out
    /// another unit's rows between a unit's own; otherwise all of them.
    pub fn runs(&self, rows: &[Row]) -> Vec<Range<usize>> {
        let selected = self.rows();
        if let Mode::Hunk { blocks, .. } = self.mode
            && let Some(block) = block_list(rows, blocks)
                .into_iter()
                .find(|block| block.extent == selected)
        {
            return block.runs;
        }
        vec![selected]
    }

    /// The rows to bring on screen having moved from `before`: the end of a range that moved, or
    /// else all of them.
    pub fn rows_moved(&self, before: Option<Self>) -> Option<Range<usize>> {
        let rows = self.rows();
        match self.mode {
            Mode::Range { blocks: None, .. } => Some(self.cursor..self.cursor + 1),
            // Growing by blocks leaves the cursor at the top, whichever end it grows at.
            Mode::Range { .. } => {
                let before = before?.rows();
                if rows.start < before.start {
                    Some(rows.start..rows.start + 1)
                } else {
                    (rows.end > before.end).then_some(rows.end - 1..rows.end)
                }
            }
            _ => Some(rows),
        }
    }

    /// Whether whole blocks are selected: hunks, units or entities, alone or as a range grown a
    /// block at a time.
    pub fn selects_blocks(&self) -> bool {
        matches!(
            self.mode,
            Mode::Hunk { .. }
                | Mode::Range {
                    blocks: Some(_),
                    ..
                }
        )
    }

    /// The mode the selection carries on in once what it selects is acted on: hunk mode stays,
    /// and anything else goes back to a line.
    pub fn carried_mode(&self) -> Mode {
        match self.mode {
            mode @ Mode::Hunk { .. } => mode,
            _ => Mode::Line,
        }
    }

    /// What the selection steps over by block.
    pub fn blocks(&self) -> Blocks {
        match self.mode {
            Mode::Hunk { blocks, .. }
            | Mode::Range {
                blocks: Some(blocks),
                ..
            } => blocks,
            _ => Blocks::Hunks,
        }
    }
}

/// Whether the renderer states the entities of `rows`, so that a hunk is a change unit or an
/// entity rather than a run of changes.
pub fn has_entities(rows: &[Row]) -> bool {
    rows.iter().any(|row| row.entity.is_some())
}

/// A block that hunk mode selects: its runs of rows, which are apart for a unit with another's
/// rows between them, and its extent from the first of them to the end of the last.
#[derive(Debug, PartialEq, Eq)]
struct Block {
    extent: Range<usize>,
    runs: Vec<Range<usize>>,
}

impl Block {
    fn of(row: usize) -> Self {
        let mut block = Block {
            extent: row..row,
            runs: Vec::new(),
        };
        block.push(row);
        block
    }

    /// Adds `row`, which lies past the block's last.
    fn push(&mut self, row: usize) {
        match self.runs.last_mut() {
            Some(run) if run.end == row => run.end += 1,
            _ => self.runs.push(row..row + 1),
        }
        self.extent.end = row + 1;
    }

    fn holds(&self, row: usize) -> bool {
        self.runs.iter().any(|run| run.contains(&row))
    }
}

/// The blocks of `rows`, by where they start.
fn block_list(rows: &[Row], by: Blocks) -> Vec<Block> {
    if !has_entities(rows) {
        let mut blocks: Vec<Block> = Vec::new();
        for (row, current) in rows.iter().enumerate() {
            if !current.kind.is_change() {
                continue;
            }
            match blocks.last_mut() {
                Some(block) if block.extent.end == row => block.push(row),
                _ => blocks.push(Block::of(row)),
            }
        }
        return blocks;
    }
    // Ids are numbered in the order their blocks start.
    let mut blocks: Vec<Block> = Vec::new();
    for (row, id) in entity_blocks(rows, by == Blocks::Entities)
        .into_iter()
        .enumerate()
    {
        let Some(id) = id else {
            continue;
        };
        match blocks.get_mut(id) {
            Some(block) => block.push(row),
            None => blocks.push(Block::of(row)),
        }
    }
    blocks
}

/// The blocks of `rows`, each from its first row to its last, by where they start.
fn blocks(rows: &[Row], by: Blocks) -> Vec<Range<usize>> {
    block_list(rows, by)
        .into_iter()
        .map(|block| block.extent)
        .collect()
}

/// What makes rows one block where the renderer states entities.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Key {
    Entity(usize),
    Unit(usize, u32),
    Run(usize),
}

/// The block each of `rows` is in, where the renderer states entities. A unit is the rows that
/// share an entity and a unit number. Rows of an entity in no unit, such as a collapsed entity or
/// one added or deleted whole, are a block per run of them, and so are the changes a file shows
/// without entities, such as a line diff's: the summaries of two files are not one run. A header
/// standing in for the units below it is in none: staging it is staging the entity. With
/// `by_entity` every row of an entity, its header and context included, is one block.
///
/// Rows between two of a block's own, such as a count of unchanged lines, are in it, so that
/// stepping from block to block never lands inside one; unless a row of another block is among
/// them, as in a unit whose rows are apart (a statement that moved), whose runs stay apart.
fn entity_blocks(rows: &[Row], by_entity: bool) -> Vec<Option<usize>> {
    let mut keys: Vec<Option<Key>> = Vec::with_capacity(rows.len());
    let mut runs = 0;
    for (row, current) in rows.iter().enumerate() {
        let key = match current.entity {
            Some(entity) if by_entity => Some(Key::Entity(entity.id)),
            Some(RowEntity {
                id,
                unit: Some(unit),
            }) => Some(Key::Unit(id, unit)),
            _ if !current.kind.is_change() => None,
            entity => {
                // A context row of the entity, such as a member shown elsewhere, doesn't end its
                // run.
                let before = (0..row).rev().find(|&before| {
                    entity.is_none()
                        || keys[before].is_some()
                        || rows[before].kind != RowKind::Context
                        || rows[before].entity != entity
                });
                let continues = before.is_some_and(|before| {
                    matches!(keys[before], Some(Key::Run(_)))
                        && rows[before].file == current.file
                        && rows[before].entity.map(|entity| entity.id)
                            == entity.map(|entity| entity.id)
                });
                if !continues {
                    runs += 1;
                }
                Some(Key::Run(runs))
            }
        };
        keys.push(key);
    }
    if !by_entity {
        drop_stand_in_headers(rows, &mut keys);
    }

    let mut ids: HashMap<Key, usize> = HashMap::new();
    let mut own: Vec<Option<usize>> = Vec::with_capacity(keys.len());
    for key in &keys {
        own.push(key.map(|key| {
            let next = ids.len();
            *ids.entry(key).or_insert(next)
        }));
    }
    let mut filled = own.clone();
    let mut last_of: HashMap<usize, usize> = HashMap::new();
    for (row, id) in own.iter().enumerate() {
        let Some(id) = *id else {
            continue;
        };
        if let Some(previous) = last_of.insert(id, row) {
            let between = previous + 1..row;
            if own[between.clone()].iter().all(Option::is_none) {
                filled[between].fill(Some(id));
            }
        }
    }
    filled
}

/// Takes out of every block the runs that are only spans of an entity whose next row is in one
/// of its units: that is the entity's header, standing in for the units below it.
fn drop_stand_in_headers(rows: &[Row], keys: &mut [Option<Key>]) {
    let mut start = 0;
    while start < rows.len() {
        let end = (start..rows.len())
            .take_while(|&row| keys[row] == keys[start])
            .last()
            .unwrap_or(start);
        let entity = rows[end].entity.map(|entity| entity.id);
        // Context in no unit, and a count of unchanged lines, may stand between.
        let next = rows[end + 1..].iter().find(|row| {
            !(row.kind == RowKind::Other
                || row.kind == RowKind::Context
                    && row.entity.is_none_or(|entity| entity.unit.is_none()))
        });
        let stand_in = matches!(keys[start], Some(Key::Run(_)))
            && rows[start..=end]
                .iter()
                .all(|row| row.kind == RowKind::Span && row.entity.is_some())
            && next
                .and_then(|next| next.entity)
                .is_some_and(|next| next.unit.is_some() && Some(next.id) == entity);
        if stand_in {
            keys[start..=end].fill(None);
        }
        start = end + 1;
    }
}

/// The block `row` is in, or for a row in none the next one below it, or else the last above.
fn block_at(rows: &[Row], row: usize, by: Blocks) -> Option<Range<usize>> {
    let blocks = block_list(rows, by);
    blocks
        .iter()
        .find(|block| block.holds(row))
        .or_else(|| blocks.iter().find(|block| row < block.extent.start))
        .or(blocks.last())
        .map(|block| block.extent.clone())
}

/// Whether the file's diff is a single run of one kind with nothing around it, as a new or
/// deleted file's is: selecting its one hunk would select everything, so a line is selected.
/// A span is a block the renderer drew, such as a reformatted function shown as one row, and no
/// added or deleted file.
fn is_whole_file_one_hunk(rows: &[Row]) -> bool {
    let mut changes = rows
        .iter()
        .map(|row| row.kind)
        .filter(|kind| matches!(kind, RowKind::Added | RowKind::Deleted | RowKind::Change));
    let first = changes.next();
    matches!(first, Some(RowKind::Added | RowKind::Deleted))
        && changes.all(|kind| Some(kind) == first)
        && !rows.iter().any(|row| row.kind == RowKind::Context)
}

/// Whether hunk mode is where a selection starts: as configured, and always where the renderer
/// states change units, which staging from such a diff is built around; unless the file is one
/// hunk, which a rendering not yet `complete` can only seem to be.
pub fn hunk_mode_applies(rows: &[Row], configured: bool, complete: bool) -> bool {
    (configured || has_entities(rows)) && !(complete && is_whole_file_one_hunk(rows))
}

/// The selection a pane starts with when it takes focus, with the `visible` ones of `rows` on
/// screen, without scrolling: in hunk mode the first hunk beginning on screen, else one reaching
/// onto it from above; in line mode the first change on screen; with no change on screen, the
/// middle row. `None` when there is nothing to select.
pub fn establish(rows: &[Row], visible: Range<usize>, hunks: bool) -> Option<Selection> {
    if !rows.iter().any(|row| row.kind.is_change()) {
        return None;
    }
    let blocks = blocks(rows, Blocks::Hunks);
    if hunks {
        let on_screen = blocks
            .iter()
            .find(|block| visible.contains(&block.start))
            .or_else(|| blocks.iter().find(|block| block.contains(&visible.start)));
        if let Some(block) = on_screen {
            return Some(Selection::hunk(block.clone(), false, Blocks::Hunks));
        }
    }
    let change = visible.clone().find(|&row| rows[row].kind.is_change());
    let middle = (visible.start + visible.end.saturating_sub(1)) / 2;
    Some(Selection::line(change.unwrap_or(middle)))
}

/// Selects the row clicked: in hunk mode the hunk of a change row, or within the selected hunk
/// the row alone; otherwise the row.
pub fn click(selection: Option<Selection>, rows: &[Row], row: usize, hunks: bool) -> Selection {
    let blocks = match selection {
        Some(Selection {
            mode: Mode::Hunk { blocks, .. },
            ..
        }) => Some(blocks),
        Some(_) => None,
        None => hunks.then_some(Blocks::Hunks),
    };
    let in_selected_hunk = selection.is_some_and(|selection| {
        matches!(selection.mode, Mode::Hunk { .. })
            && selection.runs(rows).iter().any(|run| run.contains(&row))
    });
    let is_change = rows.get(row).is_some_and(|row| row.kind.is_change());
    match blocks.and_then(|by| Some((by, block_at(rows, row, by)?))) {
        Some((by, block)) if is_change && !in_selected_hunk && block.contains(&row) => {
            Selection::hunk(block, false, by)
        }
        _ => Selection::line(row),
    }
}

/// A drag from `from` to `to`: a range, which the next plain move ends.
pub fn drag(from: usize, to: usize) -> Selection {
    Selection {
        cursor: to,
        anchor: from,
        mode: Mode::Range {
            sticky: false,
            blocks: None,
        },
    }
}

/// Up or down by `rows`: by hunk in hunk mode, else by line, ending a range that isn't sticky.
pub fn step(selection: Selection, rows: &[Row], by: isize) -> Selection {
    if let Mode::Hunk {
        user_enabled,
        blocks,
    } = selection.mode
    {
        return match adjacent_block(rows, selection.cursor, by > 0, blocks) {
            Some(block) => Selection::hunk(block, user_enabled, blocks),
            None => selection,
        };
    }
    selection.moved_to(clamp(rows, selection.cursor.saturating_add_signed(by)))
}

/// By a page of `by` rows, as by line, ending hunk mode too.
pub fn page(selection: Selection, rows: &[Row], by: isize) -> Selection {
    let selection = match selection.mode {
        Mode::Hunk { .. } => Selection::line(selection.cursor),
        _ => selection,
    };
    step(selection, rows, by)
}

/// To the first or last row, ending a range that isn't sticky.
pub fn jump(selection: Selection, rows: &[Row], to_end: bool) -> Selection {
    selection.moved_to(if to_end {
        rows.len().saturating_sub(1)
    } else {
        0
    })
}

/// Extends the selection with shift: by a row, from a hunk growing from its far end; or where
/// the renderer states entities, from a hunk or a range grown from one, by a unit or an entity,
/// so that they can be staged together.
pub fn extend(selection: Selection, rows: &[Row], by: isize) -> Selection {
    if selection.selects_blocks() && has_entities(rows) {
        return extend_by_block(selection, rows, by > 0);
    }
    let sticky = matches!(selection.mode, Mode::Range { sticky: true, .. });
    Selection {
        cursor: clamp(rows, selection.cursor.saturating_add_signed(by)),
        anchor: selection.anchor,
        mode: Mode::Range {
            sticky,
            blocks: None,
        },
    }
}

/// Grows the selection to take in the block beyond its end in that direction. It only grows:
/// the cursor is left at its top and the anchor at its bottom.
fn extend_by_block(selection: Selection, rows: &[Row], forward: bool) -> Selection {
    let blocks = selection.blocks();
    let selected = selection.rows();
    let (mut top, mut bottom) = (selected.start, selected.end - 1);
    if forward {
        if let Some(next) = adjacent_block(rows, bottom, true, blocks) {
            bottom = next.end - 1;
        }
    } else if let Some(previous) = adjacent_block(rows, top, false, blocks) {
        top = previous.start;
    }
    Selection {
        cursor: top,
        anchor: bottom,
        mode: Mode::Range {
            sticky: false,
            blocks: Some(blocks),
        },
    }
}

/// `v`: starts a sticky range at the selection, or ends one.
pub fn toggle_range(selection: Selection) -> Selection {
    match selection.mode {
        Mode::Range { sticky: true, .. } => Selection::line(selection.cursor),
        _ => Selection {
            mode: Mode::Range {
                sticky: true,
                blocks: None,
            },
            ..selection
        },
    }
}

/// `a`: steps from a line to the hunk around the cursor, then where the renderer states
/// entities from the change unit to the entity, and back to the line.
pub fn toggle_hunk(selection: Selection, rows: &[Row]) -> Selection {
    match selection.mode {
        Mode::Hunk {
            blocks: Blocks::Hunks,
            ..
        } if has_entities(rows) => hunk_around(selection, rows, Blocks::Entities),
        Mode::Hunk { .. } => Selection::line(selection.cursor),
        _ => hunk_around(selection, rows, Blocks::Hunks),
    }
}

/// Hunk mode the user chose in the other pane, carried over to `selection`: by entity only
/// where this pane's renderer states entities too.
pub fn carry_hunk_mode(selection: Selection, rows: &[Row], blocks: Blocks) -> Selection {
    let blocks = if has_entities(rows) {
        blocks
    } else {
        Blocks::Hunks
    };
    hunk_around(selection, rows, blocks)
}

/// The hunk mode the user chose, around the selection's cursor.
fn hunk_around(selection: Selection, rows: &[Row], blocks: Blocks) -> Selection {
    block_at(rows, selection.cursor, blocks)
        .map_or(selection, |block| Selection::hunk(block, true, blocks))
}

/// To the start of the next or previous hunk: reselecting the hunk in hunk mode, extending a
/// sticky range, and otherwise selecting that row.
pub fn next_hunk(selection: Selection, rows: &[Row], forward: bool) -> Selection {
    let blocks = match selection.mode {
        Mode::Hunk { blocks, .. } => blocks,
        _ => Blocks::Hunks,
    };
    let Some(block) = adjacent_block(rows, selection.cursor, forward, blocks) else {
        return selection;
    };
    match selection.mode {
        Mode::Hunk { user_enabled, .. } => Selection::hunk(block, user_enabled, blocks),
        _ => selection.moved_to(block.start),
    }
}

/// The row the file after or before the one `anchor` is in starts at, as the fork's
/// `fileStart`. The anchor's file is the first at or below it, since the anchor is often a file's
/// header, which may name no file, and the file above it would be the one just left.
pub fn file_start(rows: &[Row], anchor: usize, forward: bool) -> Option<usize> {
    let file = rows
        .get(anchor..)?
        .iter()
        .find_map(|row| row.file)
        .or_else(|| rows[..anchor].iter().rev().find_map(|row| row.file))?;
    let mut previous = None;
    let starts: Vec<(usize, usize)> = rows
        .iter()
        .enumerate()
        .filter_map(|(at, row)| {
            let file = row.file.filter(|&file| previous != Some(file))?;
            previous = Some(file);
            Some((file, at))
        })
        .collect();
    let at = starts.iter().position(|&(start, _)| start == file)?;
    let target = if forward { at + 1 } else { at.checked_sub(1)? };
    starts.get(target).map(|&(_, row)| row)
}

/// The selection going to the file starting at `row`, as the fork's `PlaceNavigationTarget`: in
/// hunk mode the file's first block, a sticky range stretched to the row, and otherwise the row.
pub fn at_file(selection: Selection, rows: &[Row], row: usize) -> Selection {
    match selection.mode {
        Mode::Hunk {
            user_enabled,
            blocks: by,
        } => blocks(rows, by)
            .into_iter()
            .find(|block| block.end > row)
            .map_or(Selection::line(row), |block| {
                Selection::hunk(block, user_enabled, by)
            }),
        _ => selection.moved_to(row),
    }
}

/// Escape: ends a range or hunk mode the user started, giving `None` when there is neither
/// and escape leaves the pane instead.
pub fn escape(selection: Selection) -> Option<Selection> {
    match selection.mode {
        Mode::Range { .. }
        | Mode::Hunk {
            user_enabled: true, ..
        } => Some(Selection::line(selection.cursor)),
        Mode::Line
        | Mode::Hunk {
            user_enabled: false,
            ..
        } => None,
    }
}

/// The rows a selection in `mode` carries on from after acting on it, which are what it steps
/// over: change rows, spans included, or in hunk mode where the renderer states entities the
/// first rows of units or entities. An entity's header with rows below it is none: it stands in
/// for them and goes when they do.
fn steps(rows: &[Row], mode: Mode) -> Vec<usize> {
    if let Mode::Hunk { blocks: by, .. } = mode
        && has_entities(rows)
    {
        return blocks(rows, by)
            .into_iter()
            .map(|block| block.start)
            .collect();
    }
    let is_header = |row: usize| {
        rows[row].kind == RowKind::Span
            && rows[row].entity.is_some_and(|entity| {
                entity.unit.is_none()
                    && rows
                        .get(row + 1)
                        .and_then(|next| next.entity)
                        .is_some_and(|next| next.id == entity.id)
            })
    };
    (0..rows.len())
        .filter(|&row| rows[row].kind.is_change() && !is_header(row))
        .collect()
}

/// How many of the rows a selection in `mode` steps over come before `row`: its place among the
/// changes, which outlasts the lines themselves when acting on them takes them out of the diff.
pub fn change_ordinal(rows: &[Row], row: usize, mode: Mode) -> usize {
    steps(rows, mode).partition_point(|&step| step < row)
}

/// How many rows a selection in `mode` steps over.
pub fn change_count(rows: &[Row], mode: Mode) -> usize {
    steps(rows, mode).len()
}

/// The first row of what staging by entity from `row` acts on: its change unit `by_unit`, or its
/// entity. The rows of it above `row`, such as a `~` row, go with it.
pub fn entity_target_start(rows: &[Row], row: usize, by_unit: bool) -> usize {
    let Some(target) = rows.get(row).and_then(|row| row.entity) else {
        return row;
    };
    let in_target = |row: &Row| {
        row.entity.is_some_and(|entity| {
            entity.id == target.id
                && (!by_unit || target.unit.is_none() || entity.unit == target.unit)
        })
    };
    (0..row)
        .rev()
        .take_while(|&above| in_target(&rows[above]))
        .last()
        .unwrap_or(row)
}

/// The selection carrying on from a change acted on, at the change with its `ordinal`, which
/// is the one that moved up into its place, or at the last change when there are fewer: a line,
/// or in hunk mode the hunk it is in. `None` when there is no change left.
pub fn at_change(rows: &[Row], ordinal: usize, mode: Mode) -> Option<Selection> {
    let steps = steps(rows, mode);
    let row = *steps.get(ordinal).or(steps.last())?;
    Some(match mode {
        Mode::Hunk {
            user_enabled,
            blocks,
        } => block_at(rows, row, blocks).map_or(Selection::line(row), |block| {
            Selection::hunk(block, user_enabled, blocks)
        }),
        _ => Selection::line(row),
    })
}

/// Takes in the rest of a selected block, now that more of the rendering is read into `rows`. A
/// hunk that turns out to be the whole file, once they are `complete`, becomes a line, as
/// `hunk_mode_applies` has it.
pub fn take_in_rest(selection: Selection, rows: &[Row], complete: bool) -> Selection {
    if !selection.selects_blocks() {
        return selection;
    }
    let last = selection.rows().end - 1;
    let block = block_list(rows, selection.blocks())
        .into_iter()
        .find(|block| match selection.mode {
            Mode::Hunk { .. } => block.extent.start == selection.cursor,
            _ => block.holds(last),
        });
    match block {
        Some(block) if block.extent.end - 1 > last => {
            let by_itself = matches!(
                selection.mode,
                Mode::Hunk {
                    user_enabled: false,
                    ..
                }
            );
            if by_itself && !hunk_mode_applies(rows, true, complete) {
                return Selection::line(selection.cursor);
            }
            Selection {
                anchor: block.extent.end - 1,
                ..selection
            }
        }
        _ => selection,
    }
}

/// The rows of the block selected in hunk mode to read before the next is stepped to: up to where
/// that starts, which is inside a unit whose rows are apart.
pub fn rows_to_read(selection: Selection, rows: &[Row]) -> Option<Range<usize>> {
    let Mode::Hunk { blocks, .. } = selection.mode else {
        return None;
    };
    let selected = selection.rows();
    let next = adjacent_block(rows, selected.start, true, blocks);
    let end = next.map_or(selected.end, |next| next.start.min(selected.end));
    Some(selected.start..end)
}

/// Keeps the selection within `rows` after they change under it.
pub fn clamp_to(selection: Selection, len: usize) -> Selection {
    let last = len.saturating_sub(1);
    Selection {
        cursor: selection.cursor.min(last),
        anchor: selection.anchor.min(last),
        ..selection
    }
}

/// The block after the one `row` is in, or after it when it is in none; or before. Blocks go by
/// where they start, so a unit whose rows are apart is passed once, at its first run.
fn adjacent_block(rows: &[Row], row: usize, forward: bool, by: Blocks) -> Option<Range<usize>> {
    let blocks = block_list(rows, by);
    if forward {
        return blocks
            .into_iter()
            .find(|block| block.extent.start > row)
            .map(|block| block.extent);
    }
    let from = blocks
        .iter()
        .find(|block| block.holds(row))
        .map_or(row, |block| block.extent.start);
    blocks
        .into_iter()
        .rev()
        .find(|block| block.extent.start < from)
        .map(|block| block.extent)
}

fn clamp(rows: &[Row], row: usize) -> usize {
    row.min(rows.len().saturating_sub(1))
}

/// The offset that brings `rows` of a view `page` tall into it from `offset`, its start first.
pub fn scroll_into_view(offset: usize, page: usize, rows: Range<usize>) -> usize {
    if rows.start < offset {
        rows.start
    } else if rows.end > offset + page {
        (rows.end - page).min(rows.start)
    } else {
        offset
    }
}

/// The offset that puts the start of `rows` halfway down a view `page` tall of `len` rows, or as
/// near as the last of them allows, as gocui's `calculateNewOrigin`, unless they are on screen
/// already.
pub fn centre_into_view(offset: usize, page: usize, len: usize, rows: Range<usize>) -> usize {
    if rows.start >= offset && rows.end <= offset + page {
        offset
    } else {
        let above = (page / 2).min(page.saturating_sub(rows.len()));
        let last = len.saturating_sub(page);
        rows.start.saturating_sub(above).min(last)
    }
}

/// The offset that a view `page` tall of `len` rows scrolls to as the selection steps from the
/// rows `before` to `after`, as lazygit's `checkScrollUp` and `checkScrollDown`: with
/// `scroll_off` rows beyond it on screen, or without, once it leaves the view, in the middle.
pub fn step_into_view(
    offset: usize,
    page: usize,
    len: usize,
    before: Range<usize>,
    after: Range<usize>,
    scroll_off: Option<usize>,
) -> usize {
    let was_visible = before.start < offset + page && before.end > offset;
    let Some(margin) = scroll_off.filter(|_| was_visible) else {
        return centre_into_view(offset, page, len, after);
    };
    let spare = page.saturating_sub(after.len());
    // At most half the view, so that a large margin keeps the selection in the middle, and no
    // more than fits beside `after` so a tall block isn't pushed off screen.
    let rows = if after.start < before.start {
        let margin = margin.min(page / 2).min(spare);
        after.start.saturating_sub(margin)..after.end
    } else if after.start > before.start {
        let margin = margin.min(page.saturating_sub(1) / 2).min(spare);
        after.start..(after.end + margin).min(len.max(after.end))
    } else {
        after
    };
    scroll_into_view(offset, page, rows)
}

#[cfg(test)]
mod tests {
    use super::*;
    use RowKind::*;
    use pretty_assertions::assert_eq;

    /// A header, then two hunks: a deletion and addition, and an addition, among context.
    const KINDS: [RowKind; 11] = [
        Header, Header, Context, Deleted, Added, Context, Context, Header, Context, Added, Context,
    ];

    fn rows(kinds: &[RowKind]) -> Vec<Row> {
        kinds
            .iter()
            .map(|&kind| Row {
                kind,
                entity: None,
                file: None,
            })
            .collect()
    }

    const LINE_MODE: Mode = Mode::Line;
    const HUNK_MODE: Mode = Mode::Hunk {
        user_enabled: false,
        blocks: Blocks::Hunks,
    };

    fn line(row: usize) -> Selection {
        Selection::line(row)
    }

    fn hunk(rows: Range<usize>) -> Selection {
        Selection::hunk(rows, false, Blocks::Hunks)
    }

    #[test]
    fn a_hunk_is_a_run_of_change_rows() {
        assert_eq!(blocks(&rows(&KINDS), Blocks::Hunks), [3..5, 9..10]);
        assert_eq!(
            blocks(&rows(&[Added, Deleted, Added]), Blocks::Hunks),
            vec![0..3]
        );
        assert_eq!(block_at(&rows(&KINDS), 4, Blocks::Hunks), Some(3..5));
        assert_eq!(
            block_at(&rows(&KINDS), 6, Blocks::Hunks),
            Some(9..10),
            "the next one below"
        );
        assert_eq!(
            block_at(&rows(&KINDS), 10, Blocks::Hunks),
            Some(9..10),
            "else the last above"
        );
    }

    #[test]
    fn starts_on_what_is_on_screen_without_scrolling() {
        assert_eq!(establish(&rows(&KINDS), 0..11, true), Some(hunk(3..5)));
        assert_eq!(establish(&rows(&KINDS), 0..11, false), Some(line(3)));
        assert_eq!(
            establish(&rows(&KINDS), 4..11, true),
            Some(hunk(9..10)),
            "the first hunk beginning on screen"
        );
        assert_eq!(
            establish(&rows(&KINDS), 4..6, true),
            Some(hunk(3..5)),
            "else one reaching onto it from above"
        );
        assert_eq!(
            establish(&rows(&KINDS), 5..8, false),
            Some(line(6)),
            "the middle row without a change on screen"
        );
        assert_eq!(establish(&rows(&[Other, Context]), 0..2, true), None);
    }

    #[test]
    fn a_new_file_is_selected_by_line() {
        let new_file = rows(&[Other, Other, Added, Added]);
        assert!(!hunk_mode_applies(&new_file, true, true));
        assert!(
            hunk_mode_applies(&new_file, true, false),
            "the rest may not be additions"
        );
        assert!(hunk_mode_applies(
            &rows(&[Other, Deleted, Added]),
            true,
            true
        ));
        assert!(hunk_mode_applies(&rows(&KINDS), true, true));
        assert!(!hunk_mode_applies(&rows(&KINDS), false, true));
    }

    #[test]
    fn moves_by_line_or_by_hunk() {
        assert_eq!(step(line(3), &rows(&KINDS), 1), line(4));
        assert_eq!(
            step(line(10), &rows(&KINDS), 1),
            line(10),
            "the last row stays"
        );
        assert_eq!(step(line(0), &rows(&KINDS), -1), line(0));
        assert_eq!(
            page(hunk(3..5), &rows(&KINDS), 4),
            line(7),
            "a page ends hunk mode"
        );
        assert_eq!(step(hunk(3..5), &rows(&KINDS), 1), hunk(9..10));
        assert_eq!(
            step(hunk(9..10), &rows(&KINDS), 1),
            hunk(9..10),
            "no hunk below"
        );
        assert_eq!(step(hunk(9..10), &rows(&KINDS), -1), hunk(3..5));
        let shifted = extend(line(3), &rows(&KINDS), 1);
        assert_eq!(shifted.rows(), 3..5);
        assert_eq!(
            step(shifted, &rows(&KINDS), 1),
            line(5),
            "a plain move ends it"
        );
        let sticky = step(toggle_range(line(3)), &rows(&KINDS), 2);
        assert_eq!(sticky.rows(), 3..6, "a sticky range is extended");
        assert_eq!(toggle_range(sticky), line(5));
        assert_eq!(
            extend(hunk(3..5), &rows(&KINDS), -1).rows(),
            2..5,
            "growing from the hunk's far end"
        );
    }

    #[test]
    fn jumps_between_hunks() {
        assert_eq!(next_hunk(line(0), &rows(&KINDS), true), line(3));
        assert_eq!(next_hunk(line(4), &rows(&KINDS), true), line(9));
        assert_eq!(
            next_hunk(line(9), &rows(&KINDS), true),
            line(9),
            "none after"
        );
        assert_eq!(
            next_hunk(line(4), &rows(&KINDS), false),
            line(4),
            "from within the first, none before it"
        );
        assert_eq!(next_hunk(line(9), &rows(&KINDS), false), line(3));
        assert_eq!(next_hunk(line(7), &rows(&KINDS), false), line(3));
        assert_eq!(next_hunk(hunk(3..5), &rows(&KINDS), true), hunk(9..10));
        let sticky = next_hunk(toggle_range(line(3)), &rows(&KINDS), true);
        assert_eq!(sticky.rows(), 3..10);
    }

    #[test]
    fn toggles_hunk_mode() {
        assert_eq!(
            toggle_hunk(line(4), &rows(&KINDS)),
            Selection::hunk(3..5, true, Blocks::Hunks)
        );
        assert_eq!(
            toggle_hunk(line(6), &rows(&KINDS)),
            Selection::hunk(9..10, true, Blocks::Hunks),
            "the next hunk below context"
        );
        assert_eq!(
            toggle_hunk(Selection::hunk(3..5, true, Blocks::Hunks), &rows(&KINDS)),
            line(3)
        );
    }

    #[test]
    fn escape_ends_what_the_user_started_first() {
        assert_eq!(escape(extend(line(3), &rows(&KINDS), 1)), Some(line(4)));
        assert_eq!(
            escape(Selection::hunk(3..5, true, Blocks::Hunks)),
            Some(line(3))
        );
        assert_eq!(escape(hunk(3..5)), None, "hunk mode by default");
        assert_eq!(escape(line(3)), None);
    }

    #[test]
    fn clicks() {
        assert_eq!(click(None, &rows(&KINDS), 4, true), hunk(3..5));
        assert_eq!(click(Some(hunk(3..5)), &rows(&KINDS), 4, true), line(4));
        assert_eq!(click(Some(hunk(3..5)), &rows(&KINDS), 9, true), hunk(9..10));
        assert_eq!(click(Some(hunk(3..5)), &rows(&KINDS), 6, true), line(6));
        assert_eq!(click(Some(line(3)), &rows(&KINDS), 9, true), line(9));
    }

    #[test]
    fn carries_on_at_the_change_in_the_same_place() {
        assert_eq!(change_ordinal(&rows(&KINDS), 9, LINE_MODE), 2);
        assert_eq!(at_change(&rows(&KINDS), 2, LINE_MODE), Some(line(9)));
        assert_eq!(
            at_change(&rows(&KINDS), 7, LINE_MODE),
            Some(line(9)),
            "the last change"
        );
        assert_eq!(at_change(&rows(&KINDS), 1, HUNK_MODE), Some(hunk(3..5)));
        assert_eq!(at_change(&rows(&[Other, Context]), 0, LINE_MODE), None);
    }

    #[test]
    fn brings_the_end_of_a_range_that_moved_into_view() {
        let range = |cursor, anchor, blocks| Selection {
            cursor,
            anchor,
            mode: Mode::Range {
                sticky: false,
                blocks,
            },
        };
        let before = Some(range(3, 6, None));
        assert_eq!(range(9, 3, None).rows_moved(before), Some(9..10));
        assert_eq!(range(1, 3, None).rows_moved(before), Some(1..2));
        let grown = |top, bottom| range(top, bottom, Some(Blocks::Hunks)).rows_moved(before);
        assert_eq!(grown(3, 9), Some(9..10));
        assert_eq!(grown(1, 6), Some(1..2));
        assert_eq!(grown(3, 6), None, "with no more to grow by");
    }

    #[test]
    fn scrolls_a_selection_into_view() {
        assert_eq!(scroll_into_view(5, 10, 2..3), 2);
        assert_eq!(scroll_into_view(0, 10, 12..14), 4);
        assert_eq!(scroll_into_view(0, 10, 3..5), 0);
        assert_eq!(
            scroll_into_view(0, 3, 2..12),
            2,
            "a hunk taller than the view shows its start"
        );
    }

    #[test]
    fn steps_blocks_into_view_with_scroll_off() {
        assert_eq!(
            step_into_view(0, 10, 40, 6..8, 8..10, Some(3)),
            3,
            "stepping down near the bottom keeps margin below the block"
        );
        assert_eq!(
            step_into_view(10, 10, 40, 12..14, 10..12, Some(3)),
            7,
            "stepping up near the top keeps margin above the block"
        );
        assert_eq!(
            step_into_view(20, 10, 40, 22..24, 10..19, Some(3)),
            9,
            "stepping up to a tall block trims the margin so the whole block fits"
        );
        assert_eq!(
            step_into_view(0, 10, 40, 2..4, 10..19, Some(3)),
            10,
            "stepping down to a tall block trims the margin so the whole block fits"
        );
        assert_eq!(
            step_into_view(20, 10, 40, 22..24, 10..25, Some(3)),
            10,
            "a block taller than the view shows its start"
        );
        assert_eq!(
            step_into_view(0, 10, 40, 2..4, 12..15, None),
            12 - 5,
            "jump mode centres a block that left the view"
        );
    }

    fn row(kind: RowKind, entity: Option<usize>, unit: Option<u32>) -> Row {
        Row {
            kind,
            entity: entity.map(|id| RowEntity { id, unit }),
            file: None,
        }
    }

    /// The fork's block numbers, -1 for none.
    fn ids(blocks: &[i32]) -> Vec<Option<usize>> {
        blocks
            .iter()
            .map(|&block| usize::try_from(block).ok())
            .collect()
    }

    const A: Option<usize> = Some(0);
    const B: Option<usize> = Some(1);
    const C: Option<usize> = Some(2);

    #[test]
    fn units_and_entities_are_blocks() {
        let rows = [
            row(Span, A, None),       // a header with units under it
            row(Span, A, Some(1)),    // a `~` unit
            row(Deleted, A, Some(2)), // unit 2
            row(Context, A, Some(2)), // context in unit 2
            row(Other, None, None),   // a row showing no line
            row(Span, B, None),       // a collapsed entity
            row(Span, C, None),       // the header of c...
            row(Added, C, None),      // ...whose body is an added line
            row(Span, None, None),    // a file's summary
            row(Context, C, None),    // context stands for nothing
        ];
        assert_eq!(
            entity_blocks(&rows, false),
            ids(&[-1, 0, 1, 1, -1, 2, 3, 3, 4, -1])
        );
        assert_eq!(
            entity_blocks(&rows, true),
            ids(&[0, 0, 0, 0, -1, 1, 2, 2, 3, 2])
        );
    }

    #[test]
    fn a_span_in_no_entity_is_in_the_run_of_its_file() {
        let in_file = |kind, file| Row {
            file: Some(file),
            ..row(kind, None, None)
        };
        let rows = [
            row(Deleted, A, Some(1)), // another file's unit
            in_file(Span, 1),         // a `~` row of a line diff...
            in_file(Added, 1),        // ...and the line added below it
            in_file(Context, 1),
            in_file(Span, 1), // a `~` row alone
            in_file(Span, 2), // the summary of one file...
            in_file(Span, 3), // ...and of the next
        ];
        assert_eq!(entity_blocks(&rows, false), ids(&[0, 1, 1, -1, 2, 3, 4]));
    }

    #[test]
    fn a_run_of_an_entity_carries_on_across_a_row_of_it() {
        let rows = [
            row(Deleted, A, None),    // a deleted entity's line
            row(Context, A, None),    // a member of it shown elsewhere
            row(Deleted, A, None),    // the rest of the entity
            row(Context, B, None),    // another entity's row...
            row(Deleted, A, None),    // ...ends the run
            row(Deleted, None, None), // lines in no entity...
            row(Context, None, None), // ...keep context
            row(Deleted, None, None), // between their runs
        ];
        assert_eq!(
            entity_blocks(&rows, false),
            ids(&[0, 0, 0, -1, 1, 2, -1, 3])
        );
    }

    #[test]
    fn a_header_stands_in_for_units_below_a_count_of_unchanged_lines() {
        let rows = [
            row(Span, A, None),
            row(Other, None, None),
            row(Deleted, A, Some(1)),
        ];
        assert_eq!(entity_blocks(&rows, false), ids(&[-1, -1, 0]));
    }

    #[test]
    fn a_unit_of_unchanged_lines_is_a_block() {
        let rows = [
            row(Context, A, Some(1)), // a unit whose line git sees as unchanged
            row(Deleted, A, Some(2)),
            row(Context, A, Some(3)),
            row(Added, A, Some(4)),
        ];
        assert_eq!(entity_blocks(&rows, false), ids(&[0, 1, 2, 3]));
    }

    /// The fork's renderer for selecting units: an entity whose unit 1 is a deletion and an
    /// addition and whose unit 2 is a `~` row alone, then an entity of one unit.
    fn units() -> Vec<Row> {
        vec![
            row(Header, None, None),
            row(Span, A, None),
            row(Deleted, A, Some(1)),
            row(Added, A, Some(1)),
            row(Span, A, Some(2)),
            row(Span, B, None),
            row(Deleted, B, Some(1)),
            row(Added, B, Some(1)),
        ]
    }

    fn unit(rows: Range<usize>, user_enabled: bool) -> Selection {
        Selection::hunk(rows, user_enabled, Blocks::Hunks)
    }

    fn entity(rows: Range<usize>) -> Selection {
        Selection::hunk(rows, true, Blocks::Entities)
    }

    #[test]
    fn steps_by_unit_from_the_first_one_on_focusing() {
        let rows = units();
        assert!(
            hunk_mode_applies(&rows, false, true),
            "whatever the config says"
        );
        let selection = establish(&rows, 0..rows.len(), true);
        assert_eq!(selection, Some(unit(2..4, false)));
        let selection = step(unit(2..4, false), &rows, 1);
        assert_eq!(selection, unit(4..5, false), "a `~` row alone");
        assert_eq!(step(selection, &rows, 1), unit(6..8, false));
        assert_eq!(step(unit(6..8, false), &rows, -1), unit(4..5, false));
        assert_eq!(
            next_hunk(line(0), &rows, true),
            line(2),
            "a header is no stop"
        );
    }

    #[test]
    fn a_block_takes_in_its_rest_once_read() {
        let read = |selection, rows: &[Row]| take_in_rest(selection, rows, false);
        let rows = units();
        assert_eq!(read(unit(2..3, true), &rows), unit(2..4, true));
        assert_eq!(read(entity(1..3), &rows), entity(1..5));
        assert_eq!(read(line(2), &rows), line(2));
        let range = |end| extend(unit(4..5, false), &rows[..end], 1);
        assert_eq!(range(7).rows(), 4..7);
        assert_eq!(read(range(7), &rows), range(8));
        assert_eq!(
            read(unit(1..2, false), &unit_apart()),
            unit(1..8, false),
            "its other end, past another unit"
        );
    }

    /// An entity whose unit 1 is a statement that moved, its two ends apart with unit 2 between
    /// them.
    fn unit_apart() -> Vec<Row> {
        vec![
            row(Span, A, None),
            row(Added, A, Some(1)),
            row(Added, A, Some(1)),
            row(Context, A, None),
            row(Span, A, Some(2)),
            row(Context, A, None),
            row(Deleted, A, Some(1)),
            row(Deleted, A, Some(1)),
            row(Context, A, None),
        ]
    }

    #[test]
    fn a_unit_whose_rows_are_apart_selects_its_own_rows() {
        let rows = unit_apart();
        let first = unit(1..8, false);
        assert_eq!(establish(&rows, 0..rows.len(), true), Some(first));
        assert_eq!(first.runs(&rows), [1..3, 6..8], "not the rows between");
        let second = step(first, &rows, 1);
        assert_eq!(second, unit(4..5, false));
        assert_eq!(second.runs(&rows), vec![second.rows()]);
        assert_eq!(second.rows(), 4..5);
        assert_eq!(
            step(second, &rows, 1),
            second,
            "never the second run of a unit already passed"
        );
        assert_eq!(step(second, &rows, -1), first);
        assert_eq!(click(None, &rows, 7, true), first, "a row of either run");
        assert_eq!(click(None, &rows, 4, true), second);
    }

    #[test]
    fn a_unit_is_read_only_as_far_as_the_next_one() {
        let rows = unit_apart();
        assert_eq!(rows_to_read(unit(1..8, false), &rows), Some(1..4));
        assert_eq!(rows_to_read(unit(4..5, false), &rows), Some(4..5));
        assert_eq!(rows_to_read(entity(0..9), &rows), Some(0..9));
        assert_eq!(rows_to_read(line(1), &rows), None);
    }

    #[test]
    fn toggles_from_line_to_unit_to_entity() {
        let units = units();
        let selection = toggle_hunk(line(3), &units);
        assert_eq!(selection, unit(2..4, true));
        let selection = toggle_hunk(selection, &units);
        assert_eq!(selection, entity(1..5), "with its header");
        assert_eq!(step(selection, &units, 1), entity(5..8));
        assert_eq!(step(entity(5..8), &units, -1), entity(1..5));
        assert_eq!(toggle_hunk(entity(1..5), &units), line(1));
        assert_eq!(
            toggle_hunk(Selection::hunk(3..5, true, Blocks::Hunks), &rows(&KINDS)),
            line(3),
            "without entities, from hunk back to line"
        );
    }

    #[test]
    fn grows_a_range_by_unit_or_entity() {
        let rows = units();
        let grown = extend(unit(2..4, false), &rows, 1);
        assert_eq!(grown.rows(), 2..5);
        assert!(grown.selects_blocks());
        assert_eq!(extend(grown, &rows, 1).rows(), 2..8);
        assert_eq!(extend(unit(4..5, false), &rows, -1).rows(), 2..5);
        assert_eq!(extend(entity(5..8), &rows, -1).rows(), 1..8);
        assert_eq!(
            extend(unit(6..8, false), &rows, 1).rows(),
            6..8,
            "none below"
        );
        assert_eq!(
            extend(line(2), &rows, 1).rows(),
            2..4,
            "a line grows by a line"
        );
    }

    #[test]
    fn clicks_select_a_unit_but_not_a_header_standing_in_for_one() {
        let rows = units();
        assert_eq!(click(None, &rows, 4, true), unit(4..5, false));
        assert_eq!(click(None, &rows, 1, true), line(1));
        assert_eq!(
            click(Some(entity(1..5)), &rows, 6, true),
            Selection::hunk(5..8, false, Blocks::Entities)
        );
    }

    #[test]
    fn a_collapsed_entity_row_is_a_unit_and_a_new_file_a_line() {
        let collapsed = [row(Header, None, None), row(Span, A, None)];
        assert!(hunk_mode_applies(&collapsed, false, true));
        assert_eq!(
            establish(&collapsed, 0..collapsed.len(), true),
            Some(unit(1..2, false))
        );
        let new_file = [
            row(Header, None, None),
            row(Span, A, None),
            row(Added, A, Some(1)),
            row(Added, A, Some(1)),
        ];
        assert!(!hunk_mode_applies(&new_file, true, true));
    }

    #[test]
    fn carries_entity_mode_only_into_a_pane_stating_entities() {
        assert_eq!(
            carry_hunk_mode(unit(2..4, false), &units(), Blocks::Entities),
            entity(1..5)
        );
        assert_eq!(
            carry_hunk_mode(line(4), &rows(&KINDS), Blocks::Entities),
            Selection::hunk(3..5, true, Blocks::Hunks)
        );
    }

    #[test]
    fn carries_on_from_changes_spans_or_blocks() {
        let stated = [
            row(Span, A, None),       // the header of an entity with rows under it
            row(Deleted, A, Some(1)), // a change
            row(Context, A, None),    // context
            row(Span, A, Some(2)),    // a `~` unit
            row(Other, None, None),   // a row showing no line
            row(Span, B, None),       // a collapsed entity: nothing under it
            row(Span, C, None),       // the header of c...
            row(Added, C, None),      // ...whose body is an added line
        ];
        assert_eq!(steps(&stated, LINE_MODE), [1, 3, 5, 7]);
        assert_eq!(
            steps(&stated, HUNK_MODE),
            [1, 3, 5, 6],
            "the starts of units"
        );
        let without_entities = stated.map(|row| Row {
            entity: None,
            ..row
        });
        assert_eq!(
            steps(&without_entities, HUNK_MODE),
            [0, 1, 3, 5, 6, 7],
            "every change row, spans included"
        );
    }

    #[test]
    fn staging_by_entity_goes_from_the_first_row_of_the_unit_or_entity() {
        let stated = [
            row(Span, A, None),
            row(Span, A, Some(1)),
            row(Deleted, A, Some(1)),
            row(Added, A, Some(2)),
            row(Deleted, B, Some(1)),
        ];
        assert_eq!(entity_target_start(&stated, 2, true), 1);
        assert_eq!(entity_target_start(&stated, 3, false), 0);
        assert_eq!(entity_target_start(&stated, 4, false), 4);
        assert_eq!(entity_target_start(&rows(&KINDS), 4, true), 4);
    }
}
