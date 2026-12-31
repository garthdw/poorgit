//! A side panel's rows, and how far through them the selection is.

use std::ops::Range;

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::Style;
use ratatui::text::Line;
use ratatui::widgets::Paragraph;
use unicode_width::UnicodeWidthStr;

use super::frame::{
    draw_list_footer, draw_scrollbar, draw_subtitle, draw_title, highlight_matches, highlight_row,
    panel_block,
};
use crate::layout::inner;
use crate::text::scrolled;
use crate::theme::Theme;

pub struct PanelList<'a> {
    pub border: Style,
    pub subtitle: Option<&'static str>,
    /// The rows in view, however wide they are, and the columns they are scrolled sideways.
    pub lines: Vec<Line<'a>>,
    pub left: usize,
    /// Nothing to select from, such as the status, has none.
    pub selection: Option<Selection>,
    /// Where each of `lines` has what is searched for, and whether that is the current match.
    pub matches: Vec<Vec<(Range<usize>, bool)>>,
}

pub struct Selection {
    /// How far through the items it is, such as `1 of 7`.
    pub count: String,
    /// The key that leaves the view, if it was opened from another.
    pub go_back: Option<String>,
    /// How many rows there are, and the first in view.
    pub rows: usize,
    pub offset: usize,
    /// Those in view that are selected, from the top of the view.
    pub selected: Vec<usize>,
    pub style: Style,
}

impl PanelList<'_> {
    /// Draws the list in `area`, under what `title` gives for the columns there are for it.
    pub fn draw(
        &self,
        frame: &mut Frame,
        theme: &Theme,
        area: Rect,
        title: impl FnOnce(usize) -> Line<'static>,
    ) {
        let inside = inner(area);
        let lines: Vec<Line> = (self.lines.iter())
            .map(|line| scrolled(line, self.left, inside.width.into()))
            .collect();
        let text = Paragraph::new(lines).style(theme.default_text);
        frame.render_widget(text.block(panel_block(self.border, area.height)), area);
        // On a squashed panel's only row, the count follows the title.
        let covered = (self.selection.as_ref())
            .filter(|_| area.height == 1)
            .map_or(0, |selection| selection.count.len() + 1);
        let room = usize::from(area.width).saturating_sub(4 + covered);
        let mut title = title(room);
        if covered > 0 && title.width() > room {
            title = scrolled(&title, 0, room.saturating_sub(1));
            title.push_span("…");
        }
        draw_title(frame, area, title, self.border);
        if let Some(subtitle) = self.subtitle {
            draw_subtitle(frame, area, subtitle, self.border);
        }
        if let Some(selection) = &self.selection {
            let count = &selection.count;
            draw_list_footer(frame, area, count, self.border);
            if let Some(key) = &selection.go_back {
                draw_go_back(frame, key, area, count.len(), self.border);
            }
            draw_scrollbar(frame, area, selection.rows, selection.offset, self.border);
            for &row in &selection.selected {
                highlight_row(frame, inside, row, selection.style);
            }
        }
        for ((line, area), matches) in self.lines.iter().zip(inside.rows()).zip(&self.matches) {
            if matches.is_empty() {
                continue;
            }
            let text = line.to_string();
            let matches = matches.iter().cloned();
            highlight_matches(frame, theme.palette, area, self.left, &text, matches);
        }
    }
}

/// Says how to leave a view opened in a panel, on the start of `area`'s bottom border, if there is
/// room beside the list's footer of `footer` columns.
fn draw_go_back(frame: &mut Frame, key: &str, area: Rect, footer: usize, border: Style) {
    let hint = format!("Go back: {key}");
    // Each corner and a line beside it, and a line between the two.
    let width = u16::try_from(hint.width()).unwrap_or(u16::MAX);
    if area.height < 2 || usize::from(width) + footer + 5 > area.width.into() {
        return;
    }
    let row = Rect::new(area.x + 2, area.bottom() - 1, width, 1);
    frame.render_widget(Paragraph::new(hint).style(border), row);
}
