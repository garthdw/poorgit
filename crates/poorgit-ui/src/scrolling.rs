//! Where a view scrolls to, to show rows of it.

use std::ops::Range;

use crate::keybindings::{Key, UniversalKeys};

#[derive(Debug, Clone, Copy)]
pub enum Scroll {
    Up(usize),
    Down(usize),
}

impl Scroll {
    /// What `key` does to text that is only read, in a view `page` rows tall.
    pub fn by_key(keys: &UniversalKeys, key: &Key, page: usize) -> Option<Self> {
        [
            (&keys.prev_item, Self::Up(1)),
            (&keys.next_item, Self::Down(1)),
            (&keys.prev_page, Self::Up(page)),
            (&keys.next_page, Self::Down(page)),
            (&keys.goto_top, Self::Up(usize::MAX)),
            (&keys.goto_bottom, Self::Down(usize::MAX)),
        ]
        .into_iter()
        .find(|(binding, _)| binding.contains(key))
        .map(|(_, scroll)| scroll)
    }

    /// Where a view `page` tall of `len` rows scrolls to from `offset`, which may be past the end
    /// of a view that has grown since.
    pub fn apply(self, offset: usize, page: usize, len: usize) -> usize {
        let last = len.saturating_sub(page);
        match self {
            Self::Up(rows) => offset.min(last).saturating_sub(rows),
            Self::Down(rows) => offset.saturating_add(rows).min(last),
        }
    }
}

/// The least offset that has `row` in a view `page` tall.
pub fn offset_showing(row: usize, page: usize) -> usize {
    (row + 1).saturating_sub(page.max(1))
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
    use pretty_assertions::assert_eq;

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
}
