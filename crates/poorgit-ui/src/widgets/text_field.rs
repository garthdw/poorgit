//! Text to type, in a line or a box.

use ratatui::Frame;
use ratatui::layout::{Constraint, Rect};
use ratatui::style::Style;
use ratatui::text::Line;
use ratatui::widgets::Paragraph;

use super::Outcome;
use super::frame::draw_popup_frame;
use crate::keybindings::{Key, Keybinding};
use crate::layout::{inner, popup_width};
use crate::text_input::TextInput;
use crate::theme::Theme;

/// What `key` does as `input` is typed, where `confirm` and `close` don't edit it.
pub fn key(input: &mut TextInput, key: &Key, confirm: &Keybinding, close: &Keybinding) -> Outcome {
    if confirm.contains(key) {
        return Outcome::Confirmed;
    }
    if close.contains(key) {
        return Outcome::Closed;
    }
    input.key(key);
    Outcome::Stays
}

/// A popup over `area` with a line of text to type.
pub fn draw_prompt(frame: &mut Frame, theme: &Theme, title: &str, input: &TextInput, area: Rect) {
    let popup = area.centered(
        Constraint::Length(popup_width(area)),
        Constraint::Length(3.min(area.height)),
    );
    draw_popup_frame(frame, popup, title.to_owned(), theme.active_border);
    draw_text_input(frame, input, inner(popup), theme.default_text, true);
}

/// `input`'s text, scrolled to keep its cursor in view, with the terminal's cursor on it if
/// `focused`.
pub fn draw_text_input(
    frame: &mut Frame,
    input: &TextInput,
    area: Rect,
    style: Style,
    focused: bool,
) {
    let (line, column) = input.cursor_position();
    let scroll = |at: usize, size: u16| {
        u16::try_from((at + 1).saturating_sub(usize::from(size.max(1)))).unwrap_or(u16::MAX)
    };
    let (top, left) = (scroll(line, area.height), scroll(column, area.width));
    let lines: Vec<Line> = input.text().split('\n').map(Line::raw).collect();
    frame.render_widget(Paragraph::new(lines).style(style).scroll((top, left)), area);
    if focused && let (Ok(y), Ok(x)) = (u16::try_from(line), u16::try_from(column)) {
        frame.set_cursor_position((area.x + x - left, area.y + y - top));
    }
}

/// `input`'s text wrapped, scrolled to keep its cursor in view, with the terminal's cursor on it.
pub fn draw_wrapped_input(frame: &mut Frame, input: &TextInput, area: Rect, style: Style) {
    // A column is left for the cursor after a full row.
    let (rows, (row, column)) = input.wrapped(area.width.saturating_sub(1).into());
    let top = (row + 1).saturating_sub(area.height.into());
    let rows: Vec<Line> = rows.into_iter().skip(top).map(Line::raw).collect();
    frame.render_widget(Paragraph::new(rows).style(style), area);
    if let (Ok(y), Ok(x)) = (u16::try_from(row - top), u16::try_from(column)) {
        frame.set_cursor_position((area.x + x, area.y + y));
    }
}
