//! Putting a diff pane back on the line it was showing, and its selection back on the lines it
//! covered, when the same diff renders again laid out differently: by another renderer, at
//! another width, or with lines added or removed above.

use std::collections::HashMap;

use poorgit_diff::{DiffLine, Place};
use poorgit_term::Row;

use crate::pane::Rendering;
use crate::selection::{Mode, Selection};

#[derive(Debug)]
pub struct Restore {
    /// The lines of the shown rendering, nearest the one being read first, each with the screen
    /// row it was on, above the view's top for a wrapped line partly scrolled off it.
    candidates: Vec<(Place, isize)>,
    /// The re-render's row showing the nearest candidate, once it has arrived.
    found: Option<usize>,
    selection: Option<SelectionRestore>,
}

/// What a selection covered, to cover it again.
#[derive(Debug)]
struct SelectionRestore {
    mode: Mode,
    /// The lines around the cursor, nearest first, when the view is restored by another line;
    /// the cursor lands on the view's line otherwise.
    cursor: Option<Vec<Place>>,
    /// The line the selection's other end is on, when it has one.
    far_end: Option<Place>,
}

impl Restore {
    /// Remembers where the view showing `rendering` from `offset` is: the line the user is looking
    /// at, and the lines around it, outward, to fall back on when the re-render doesn't have it,
    /// as when a hunk goes once whitespace stops counting. The line looked at is the end of the
    /// `selection` on screen, or with none on screen the middle row. `None` when no row can be
    /// looked for again.
    pub fn new(
        rendering: &Rendering,
        offset: usize,
        page: usize,
        selection: Option<Selection>,
    ) -> Option<Self> {
        let lines = diff_lines(&rendering.rows);
        let visible = rendering.visible_rows(offset, page);
        let anchor = selection
            .and_then(|selection| {
                [selection.cursor, selection.anchor]
                    .into_iter()
                    .find(|row| visible.contains(row))
            })
            .or_else(|| {
                let shown = rendering.height().checked_sub(offset)?.min(page);
                rendering.row_at(offset + shown / 2)
            })?;
        let candidates: Vec<(Place, isize)> = nearby(&lines, anchor)
            .flat_map(|(row, shown)| {
                // A row off screen is put back at the edge it went off.
                let on_screen = rendering.screen_rows(row..row + 1);
                let screen_row = if on_screen.end <= offset {
                    0
                } else {
                    (on_screen.start.cast_signed() - offset.cast_signed())
                        .min(page.saturating_sub(1).cast_signed())
                };
                shown
                    .iter()
                    .flat_map(places)
                    .map(move |place| (place, screen_row))
            })
            .collect();
        if candidates.is_empty() {
            return None;
        }
        let selection = selection.map(|selection| SelectionRestore {
            mode: selection.mode,
            cursor: (selection.cursor != anchor).then(|| {
                nearby(&lines, selection.cursor)
                    .flat_map(|(_, shown)| shown.iter().flat_map(places))
                    .collect()
            }),
            far_end: (selection.anchor != selection.cursor)
                .then(|| {
                    // An end covers its whole row, which may show two lines: the outermost of
                    // them keeps both when they are shown apart again.
                    let shown = lines.get(selection.anchor)?;
                    let mut places = shown.iter().filter_map(DiffLine::place);
                    if selection.anchor > selection.cursor {
                        places.next_back()
                    } else {
                        places.next()
                    }
                })
                .flatten(),
        });
        Some(Self {
            candidates,
            found: None,
            selection,
        })
    }

    /// Looks for the nearest candidate in the part of the re-render that has arrived, giving the
    /// row it is on and the offset that puts it back on its screen row. Only the nearest: a
    /// farther one can arrive first, and landing on it while the nearest may still come would be
    /// settling for worse.
    pub fn find_early(&mut self, rendering: &Rendering) -> Option<(usize, usize)> {
        let (nearest, screen_row) = self.candidates.first()?;
        if self.found.is_none() {
            self.found = diff_lines(&rendering.rows).iter().position(|shown| {
                shown
                    .iter()
                    .any(|line| line.place().as_ref() == Some(nearest))
            });
        }
        self.found
            .map(|row| (row, offset_showing(rendering, row, *screen_row)))
    }

    /// The nearest candidate the whole re-render still has: the row it is on, and the offset
    /// that puts it back on the screen row it was on.
    pub fn find_complete(&self, rendering: &Rendering) -> Option<(usize, usize)> {
        let first_row = first_rows(&rendering.rows);
        self.candidates.iter().find_map(|(place, screen_row)| {
            let row = *first_row.get(place)?;
            Some((row, offset_showing(rendering, row, *screen_row)))
        })
    }

    /// The selection over `rows` once the view's line is found on `row`: the cursor there, or on
    /// its own nearest line, and the far end on its line. A range whose far end is gone becomes
    /// a line.
    pub fn selection_at(&self, rows: &[Row], row: usize) -> Option<Selection> {
        let restore = self.selection.as_ref()?;
        let first_row = first_rows(rows);
        let cursor = restore
            .cursor
            .as_ref()
            .and_then(|places| {
                places
                    .iter()
                    .find_map(|place| first_row.get(place).copied())
            })
            .unwrap_or(row);
        let far_end = restore
            .far_end
            .as_ref()
            .and_then(|place| first_row.get(place).copied());
        Some(match (far_end, restore.mode) {
            (Some(anchor), mode) => Selection {
                cursor,
                anchor,
                mode,
            },
            (None, mode @ Mode::Hunk { .. }) => Selection {
                cursor,
                anchor: cursor,
                mode,
            },
            (None, _) => Selection {
                cursor,
                anchor: cursor,
                mode: Mode::Line,
            },
        })
    }
}

/// The offset that puts `row` on `screen_row`, with some of it on screen.
fn offset_showing(rendering: &Rendering, row: usize, screen_row: isize) -> usize {
    let on_screen = rendering.screen_rows(row..row + 1);
    on_screen
        .start
        .saturating_add_signed(-screen_row)
        .min(on_screen.end.saturating_sub(1))
}

/// The rows of `lines` from `row` outward, at or below first on ties.
fn nearby(lines: &[Vec<DiffLine>], row: usize) -> impl Iterator<Item = (usize, &Vec<DiffLine>)> {
    let around = interleave(row + 1..lines.len(), (0..row).rev());
    std::iter::once(row)
        .chain(around)
        .filter_map(|row| Some((row, lines.get(row)?)))
}

/// A line's own place, then for a span those of the lines it stands for, which another renderer
/// shows one by one.
fn places(line: &DiffLine) -> impl Iterator<Item = Place> {
    line.place().into_iter().chain(line.covered_places())
}

/// The first row showing each line, or for a line no row shows on its own, the narrowest span
/// standing for it: a unit's rather than its entity's header when both cover the same lines.
fn first_rows(rows: &[Row]) -> HashMap<Place, usize> {
    let lines = diff_lines(rows);
    let mut first_row = HashMap::new();
    for (row, shown) in lines.iter().enumerate() {
        for place in shown.iter().filter_map(DiffLine::place) {
            first_row.entry(place).or_insert(row);
        }
    }
    let mut narrowest = HashMap::new();
    for (row, shown) in lines.iter().enumerate() {
        for line in shown {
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
    for (place, (_, _, row)) in narrowest {
        first_row.entry(place).or_insert(row);
    }
    first_row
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

pub fn diff_lines(rows: &[Row]) -> Vec<Vec<poorgit_diff::DiffLine>> {
    let records: Vec<_> = rows.iter().map(|row| &row.records).collect();
    poorgit_diff::diff_lines(&records, || {
        rows.iter()
            .map(|row| row.text.trim_end().to_owned())
            .collect()
    })
}
