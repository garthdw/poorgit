//! Text to read, scrolled by row.

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::widgets::Paragraph;

use crate::markdown::TextRow;

pub struct ScrollingText {
    pub area: Rect,
    pub rows: Vec<TextRow>,
    /// The first of them in view.
    pub offset: usize,
}

impl ScrollingText {
    /// `rows` in `area`, from row `offset` or as near as fills it.
    pub fn new(area: Rect, rows: Vec<TextRow>, offset: usize) -> Self {
        let last = rows.len().saturating_sub(area.height.into());
        Self {
            area,
            rows,
            offset: offset.min(last),
        }
    }

    pub fn draw(self, frame: &mut Frame) {
        let rows = self.rows.into_iter().skip(self.offset);
        let lines: Vec<_> = rows.map(|row| row.line).collect();
        frame.render_widget(Paragraph::new(lines), self.area);
    }
}
