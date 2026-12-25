//! A popup of text to read: a question to confirm, or an error.

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::text::Line;

use super::Outcome;
use super::frame::{PopupFrame, draw_scrollbar};
use super::scrolling_text::ScrollingText;
use crate::keybindings::{Key, KeyOption, UniversalKeys};
use crate::layout::{popup_of_rows, popup_rows, popup_text_area, popup_text_width};
use crate::scrolling::Scroll;
use crate::text::wrap;
use crate::theme::Theme;

pub struct MessageBox<'a> {
    title: &'a str,
    /// Rows over the text, which fit the popup's width.
    above: Vec<Line<'static>>,
    text: &'a str,
}

impl<'a> MessageBox<'a> {
    pub fn new(title: &'a str, text: &'a str) -> Self {
        Self {
            title,
            above: Vec::new(),
            text,
        }
    }

    pub fn with_rows_above(self, above: Vec<Line<'static>>) -> Self {
        Self { above, ..self }
    }

    /// What `key` does, scrolling the popup over `area` from row `offset` of its text.
    pub fn key(&self, keys: &UniversalKeys, key: &Key, area: Rect, offset: &mut usize) -> Outcome {
        if keys.confirm.contains(key) {
            return Outcome::Confirmed;
        }
        if keys.return_.contains(key) {
            return Outcome::Closed;
        }
        let page = popup_rows(area);
        if let Some(scroll) = Scroll::by_key(keys, key, page) {
            let rows = self.above.len() + wrap(self.text, popup_text_width(area)).len();
            *offset = scroll.apply(*offset, page, rows);
        }
        Outcome::Stays
    }

    pub fn draw(
        &self,
        frame: &mut Frame,
        theme: &Theme,
        options: &[KeyOption],
        area: Rect,
        offset: usize,
    ) {
        let text = wrap(self.text, popup_text_width(area));
        let rows = self.above.len() + text.len();
        let popup = popup_of_rows(area, rows);
        let lines = (self.above.iter().cloned())
            .chain(text.into_iter().map(Line::from))
            .map(|line| line.style(theme.default_text).into());
        let text = ScrollingText::new(popup_text_area(popup), lines.collect(), offset);
        PopupFrame::new(self.title.to_owned(), options, theme.active_border).draw(frame, popup);
        draw_scrollbar(frame, popup, rows, text.offset, theme.active_border);
        text.draw(frame);
    }
}
