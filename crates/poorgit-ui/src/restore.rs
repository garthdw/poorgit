//! Putting a diff pane back on the line it was showing, and its selection back on the lines it
//! covered, when the same diff renders again: by another renderer, at another width, or with
//! its files changed.

use std::collections::HashMap;
use std::ops::Range;
use std::sync::Arc;

use poorgit_core::Source;
use poorgit_diff::selection::{Mode, Selection};
use poorgit_diff::{AlignedRow, Alignment, DiffLine, Place};

use crate::app::DiffRequest;
use crate::pane::Rendering;

/// How many rows in a row have to be the same as before to go by them before the rest is read. A
/// few, such as closing brackets, may be of another place, with the ones looked for still to come.
const SURE_RUN: usize = 4;

/// What a pane shows, to find again in another rendering of the same diff.
pub struct Shown<'a> {
    pub rendering: &'a Rendering,
    pub offset: usize,
    pub page: usize,
    pub selection: Option<Selection>,
}

/// Where to put the view in the new rendering.
pub struct Restored {
    /// The row found, which is to be on screen.
    pub row: usize,
    pub offset: usize,
    pub selection: Option<Selection>,
}

impl Shown<'_> {
    /// Looks in what is read of `after` for the line the user is looking at, or else those around
    /// it, outward, as when a hunk goes once whitespace stops counting. The line looked at is the
    /// end of the selection on screen, or with none on screen the middle row. Until all of `after`
    /// is read, only what is sure not to be shown better by the rest is found.
    pub fn find_in(&self, after: &Rendering) -> Option<Restored> {
        let changed_files = self.is_of_changed_files(&after.diff.request);
        let looked_at = self.looked_at()?;
        // The same renderer prints a line the same wherever it has moved to. Another prints it
        // otherwise, but its number is the same.
        let by_text = changed_files.then(|| Rows::by_text(self.rendering, after));
        let by_place = || Rows::by_place(self.rendering, after);
        by_text
            .and_then(|rows| self.found(looked_at, after, &rows))
            .or_else(|| {
                (!changed_files || after.done)
                    .then(|| self.found(looked_at, after, &by_place()))
                    .flatten()
            })
    }

    /// Whether there is a line to look for in a rendering of `request`.
    pub fn has_place_in(&self, request: &DiffRequest) -> bool {
        if self.is_of_changed_files(request) {
            // Whoever is at the top is to see what is added there.
            self.offset > 0 || self.selection.is_some()
        } else {
            let mut lines = self.rendering.diff.lines().iter();
            lines.any(|line| !line.is_empty())
        }
    }

    /// Whether `request` can only differ from what is shown by its files having changed. A log is
    /// left out, as times such as "2 minutes ago" change with no commit moving.
    fn is_of_changed_files(&self, request: &DiffRequest) -> bool {
        matches!(request.source, Source::Side(_))
            && (self.rendering.diff.request).same_but_version(request)
    }

    fn looked_at(&self) -> Option<usize> {
        let visible = self.rendering.visible_rows(self.offset, self.page);
        self.selection
            .and_then(|selection| {
                [selection.cursor, selection.anchor]
                    .into_iter()
                    .find(|row| visible.contains(row))
            })
            .or_else(|| {
                let shown = self
                    .rendering
                    .height()
                    .checked_sub(self.offset)?
                    .min(self.page);
                self.rendering.row_at(self.offset + shown / 2)
            })
    }

    fn found(&self, looked_at: usize, after: &Rendering, rows: &Rows) -> Option<Restored> {
        let (before, row) = if after.done {
            self.nearest(looked_at, rows)?
        } else {
            rows.find_early(
                looked_at,
                self.rendering.visible_rows(self.offset, self.page),
            )?
        };
        if !after.done && self.has_end_to_come(looked_at, rows) {
            return None;
        }
        Some(Restored {
            row,
            offset: offset_showing(after, row, self.screen_row(before), self.page),
            selection: self
                .selection
                .map(|selection| self.select_again(selection, looked_at, row, rows)),
        })
    }

    /// Whether an end of the selected range isn't found, which may only not be read yet.
    fn has_end_to_come(&self, looked_at: usize, rows: &Rows) -> bool {
        self.selection
            .filter(|selection| !matches!(selection.mode, Mode::Hunk { .. }))
            .is_some_and(|selection| {
                [selection.cursor, selection.anchor]
                    .into_iter()
                    .any(|end| end != looked_at && rows.find(end).is_none())
            })
    }

    /// The row nearest `row` that is found, and where.
    fn nearest(&self, row: usize, rows: &Rows) -> Option<(usize, usize)> {
        nearby(self.rendering.diff.rows().len(), row).find_map(|row| Some((row, rows.find(row)?)))
    }

    /// The screen row that `row` is on, above the view's top for a wrapped line partly scrolled
    /// off it. A row off screen is put back at the edge it went off.
    fn screen_row(&self, row: usize) -> isize {
        let on_screen = self.rendering.screen_rows(row..row + 1);
        if on_screen.end <= self.offset {
            0
        } else {
            (on_screen.start.cast_signed() - self.offset.cast_signed())
                .min(self.page.saturating_sub(1).cast_signed())
        }
    }

    /// `selection` once the line looked at is found on `row`: the cursor there, or on its own
    /// nearest line, and the far end on its line. A range whose far end is gone becomes a line.
    fn select_again(
        &self,
        selection: Selection,
        looked_at: usize,
        row: usize,
        rows: &Rows,
    ) -> Selection {
        let cursor = if selection.cursor == looked_at {
            row
        } else {
            self.nearest(selection.cursor, rows)
                .map_or(row, |(_, row)| row)
        };
        let far_end = (selection.anchor != selection.cursor)
            .then(|| rows.find_end(selection.anchor, selection.anchor > selection.cursor))
            .flatten();
        let mode = match selection.mode {
            mode @ Mode::Hunk { .. } => mode,
            mode if far_end.is_some() => mode,
            _ => Mode::Line,
        };
        Selection {
            cursor,
            anchor: far_end.unwrap_or(cursor),
            mode,
        }
    }
}

/// Which rows of a rendering are which of the one before.
enum Rows {
    /// Where the files changed.
    ByText(Alignment),
    /// Where they are as they were, but are shown differently.
    ByPlace {
        before: Arc<[Vec<DiffLine>]>,
        after: Places,
    },
}

impl Rows {
    fn by_text(before: &Rendering, after: &Rendering) -> Self {
        Self::ByText(Alignment::new(aligned_rows(before), aligned_rows(after)))
    }

    fn by_place(before: &Rendering, after: &Rendering) -> Self {
        Self::ByPlace {
            before: before.diff_lines(),
            after: Places::of(&after.diff_lines()),
        }
    }

    fn find(&self, row: usize) -> Option<usize> {
        match self {
            Self::ByText(alignment) => Some(alignment.run_of(row)?.row_after(row)),
            Self::ByPlace { before, after } => before
                .get(row)?
                .iter()
                .flat_map(places)
                .find_map(|place| after.row_of(&place)),
        }
    }

    /// Finds the row that a range ends on. It covers its whole row, which may show two lines: the
    /// outermost of them, the last if it ends `below`, keeps both when they are shown apart again.
    fn find_end(&self, row: usize, below: bool) -> Option<usize> {
        match self {
            Self::ByText(_) => self.find(row),
            Self::ByPlace { before, after } => {
                let mut places = before.get(row)?.iter().filter_map(DiffLine::place);
                let place = if below {
                    places.next_back()
                } else {
                    places.next()
                };
                after.row_of(&place?)
            }
        }
    }

    /// The row nearest `row` that is found for sure in what is read so far, and where.
    fn find_early(&self, row: usize, visible: Range<usize>) -> Option<(usize, usize)> {
        match self {
            Self::ByText(alignment) => nearby(visible.end, row)
                .filter(|row| visible.contains(row))
                .find_map(|row| {
                    let run = alignment.run_of(row)?;
                    (run.before.len() >= SURE_RUN).then(|| (row, run.row_after(row)))
                }),
            // Only the nearest: a farther one can arrive first, and landing on it while the
            // nearest may still come would be settling for worse.
            Self::ByPlace { before, after } => {
                let (row, place) = nearby(before.len(), row)
                    .find_map(|row| Some((row, before[row].iter().flat_map(places).next()?)))?;
                Some((row, *after.shown.get(&place)?))
            }
        }
    }
}

fn aligned_rows(rendering: &Rendering) -> impl Iterator<Item = AlignedRow<'_>> {
    let (rows, lines) = (rendering.diff.rows(), rendering.diff.lines());
    // Without records, lines are only read from a diff as git prints it.
    let has_gutter =
        rows.iter().any(|row| !row.records.is_empty()) || lines.iter().all(Vec::is_empty);
    rows.iter()
        .zip(lines.iter())
        .map(move |(row, lines)| AlignedRow {
            text: &row.text,
            numbers: lines.iter().flat_map(DiffLine::numbers).collect(),
            has_gutter,
        })
}

/// The first row showing each line of a rendering.
struct Places {
    shown: HashMap<Place, usize>,
    /// For a line, the narrowest span standing for it: a unit's rather than its entity's header
    /// when both cover the same lines.
    spanned: HashMap<Place, usize>,
}

impl Places {
    fn of(lines: &[Vec<DiffLine>]) -> Self {
        let mut shown_on = HashMap::new();
        let mut narrowest = HashMap::new();
        for (row, shown) in lines.iter().enumerate() {
            for line in shown {
                if let Some(place) = line.place() {
                    shown_on.entry(place).or_insert(row);
                }
                let covered = line.covered_places();
                let header = line
                    .entity
                    .as_ref()
                    .is_none_or(|entity| entity.unit.is_none());
                let span = (covered.len(), header, row);
                for place in covered {
                    narrowest
                        .entry(place)
                        .and_modify(|best: &mut (usize, bool, usize)| *best = span.min(*best))
                        .or_insert(span);
                }
            }
        }
        Self {
            shown: shown_on,
            spanned: narrowest
                .into_iter()
                .map(|(place, (_, _, row))| (place, row))
                .collect(),
        }
    }

    fn row_of(&self, place: &Place) -> Option<usize> {
        self.shown.get(place).or(self.spanned.get(place)).copied()
    }
}

/// A line's own place, then for a span those of the lines it stands for, which another renderer
/// shows one by one.
fn places(line: &DiffLine) -> impl Iterator<Item = Place> {
    line.place().into_iter().chain(line.covered_places())
}

/// The offset that puts `row` on `screen_row` of a view `page` rows tall, with some of it on
/// screen, below any heading pinned there.
fn offset_showing(rendering: &Rendering, row: usize, screen_row: isize, page: usize) -> usize {
    let on_screen = rendering.screen_rows(row..row + 1);
    if screen_row == 0 {
        return rendering.offset_at_top(on_screen.start, page);
    }
    on_screen
        .start
        .saturating_add_signed(-screen_row)
        .min(on_screen.end.saturating_sub(1))
}

/// The rows of `len` from `row` outward, at or below first on ties.
fn nearby(len: usize, row: usize) -> impl Iterator<Item = usize> {
    let around = interleave(row + 1..len, (0..row).rev());
    std::iter::once(row)
        .chain(around)
        .filter(move |&row| row < len)
}

fn interleave<T>(
    first: impl Iterator<Item = T>,
    second: impl Iterator<Item = T>,
) -> impl Iterator<Item = T> {
    let (mut first, mut second) = (first.fuse(), second.fuse());
    std::iter::from_fn(move || {
        let pair = [first.next(), second.next()];
        (pair.iter().any(Option::is_some)).then_some(pair)
    })
    .flatten()
    .flatten()
}
