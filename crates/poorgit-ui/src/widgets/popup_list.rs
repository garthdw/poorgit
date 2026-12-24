//! A popup's rows to select from, among others that only say something, such as headings.

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::Style;
use ratatui::text::Line;
use ratatui::widgets::Paragraph;

use super::frame::{draw_scrollbar, highlight_row};
use crate::keybindings::{Key, UniversalKeys};
use crate::layout::popup_text_area;
use crate::list::ListState;
use crate::scrolling::offset_showing;
use crate::theme::Theme;

pub struct PopupList {
    /// The rows that can be selected, in order.
    selectable: Vec<usize>,
}

impl PopupList {
    /// A list of as many rows as there are in `selectable`, which says of each if it can be
    /// selected.
    pub fn new(selectable: impl IntoIterator<Item = bool>) -> Self {
        let rows = selectable.into_iter().enumerate();
        Self {
            selectable: rows
                .filter_map(|(row, selectable)| selectable.then_some(row))
                .collect(),
        }
    }

    /// The row of the item at `index` of those that can be selected.
    pub fn row(&self, index: usize) -> Option<usize> {
        self.selectable.get(index).copied()
    }

    /// Which of the items that can be selected is on `row`.
    pub fn index(&self, row: usize) -> Option<usize> {
        self.selectable.binary_search(&row).ok()
    }

    /// The row that `key` selects with `row` selected, `page` of them being shown at once, if it is
    /// a key that moves the selection.
    pub fn key(&self, keys: &UniversalKeys, key: &Key, row: usize, page: usize) -> Option<usize> {
        let len = self.selectable.last()? + 1;
        let mut list = ListState {
            selected: row,
            offset: offset_showing(row, page),
            range: None,
        };
        if keys.prev_item.contains(key) {
            list.selected = row.saturating_sub(1);
        } else if keys.next_item.contains(key) {
            list.selected = row + 1;
        } else if keys.prev_page.contains(key) {
            list.page(false, len, page);
        } else if keys.next_page.contains(key) {
            list.page(true, len, page);
            // Going on past a heading would scroll by more than a page, and miss a row.
            let on_page = self.selectable.iter().rev();
            let mut on_page = on_page.skip_while(|&&to| to > list.selected);
            if let Some(&last) = on_page.next().filter(|&&to| to > row) {
                return Some(last);
            }
        } else if keys.goto_top.contains(key) {
            list.selected = 0;
        } else if keys.goto_bottom.contains(key) {
            list.selected = len;
        } else {
            return None;
        }
        // Past a row that can't be selected, the way the selection is going.
        let to = if list.selected > row {
            let next = self.selectable.iter().find(|&&to| to >= list.selected);
            next.or(self.selectable.last())
        } else {
            let mut before = self.selectable.iter().rev();
            let previous = before.find(|&&to| to <= list.selected);
            previous.or(self.selectable.first())
        };
        to.copied()
    }
}

/// Draws `lines` in the popup, scrolled as little as keeps the `selected` one in view.
pub fn draw_list(
    frame: &mut Frame,
    theme: &Theme,
    popup: Rect,
    lines: Vec<Line>,
    selected: usize,
    border: Style,
) {
    let area = popup_text_area(popup);
    let offset = offset_showing(selected, area.height.into());
    draw_scrollbar(frame, popup, lines.len(), offset, border);
    let visible: Vec<Line> = lines.into_iter().skip(offset).collect();
    frame.render_widget(Paragraph::new(visible).style(theme.default_text), area);
    highlight_row(frame, area, selected - offset, theme.selected_line);
}

#[cfg(test)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;

    /// Two headings, each over two items: rows 1, 2, 4 and 5 can be selected.
    fn press(label: &str, row: usize, page: usize) -> Option<usize> {
        let list = PopupList::new([false, true, true, false, true, true]);
        let key = Key::parse(label).unwrap_or_else(|| panic!("{label} is a key"));
        list.key(&UniversalKeys::default(), &key, row, page)
    }

    #[test]
    fn steps_over_what_cannot_be_selected() {
        assert_eq!(press("j", 2, 10), Some(4));
        assert_eq!(press("k", 4, 10), Some(2));
        assert_eq!(press("j", 5, 10), Some(5), "the last stays");
        assert_eq!(press("k", 1, 10), Some(1), "the first stays");
        assert_eq!(press("x", 1, 10), None);
    }

    #[test]
    fn pages_by_rows_and_past_what_cannot_be_selected() {
        assert_eq!(press(".", 1, 4), Some(2), "the heading is at the bottom");
        assert_eq!(press(".", 2, 4), Some(4), "nothing else is on the page");
        assert_eq!(press(",", 5, 3), Some(2), "the heading is at the top");
        assert_eq!(press(">", 1, 3), Some(5));
        assert_eq!(press("<", 5, 3), Some(1));
    }
}
