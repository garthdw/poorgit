//! Text to type, in a line or a box.

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::text::Line;
use ratatui::widgets::Paragraph;

use super::Outcome;
use super::frame::PopupFrame;
use crate::keybindings::{Key, KeyOption, Keybinding};
use crate::layout::{inner, popup_of_rows};
use crate::scrolling::offset_showing;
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
pub fn draw_prompt(
    frame: &mut Frame,
    theme: &Theme,
    title: &str,
    options: &[KeyOption],
    input: &TextInput,
    area: Rect,
) {
    let popup = popup_of_rows(area, 1);
    PopupFrame::new(title.to_owned(), options, theme.active_border).draw(frame, popup);
    draw_text_input(frame, theme, input, inner(popup), true);
}

/// `input`'s text, scrolled to keep its cursor in view, with the terminal's cursor on it if
/// `focused`.
pub fn draw_text_input(
    frame: &mut Frame,
    theme: &Theme,
    input: &TextInput,
    area: Rect,
    focused: bool,
) {
    let (line, column) = input.cursor_position();
    let scroll =
        |at: usize, size: u16| u16::try_from(offset_showing(at, size.into())).unwrap_or(u16::MAX);
    let (top, left) = (scroll(line, area.height), scroll(column, area.width));
    let lines: Vec<Line> = input.text().split('\n').map(Line::raw).collect();
    let text = Paragraph::new(lines).style(theme.default_text);
    frame.render_widget(text.scroll((top, left)), area);
    if focused && let (Ok(y), Ok(x)) = (u16::try_from(line), u16::try_from(column)) {
        frame.set_cursor_position((area.x + x - left, area.y + y - top));
    }
}

/// `input`'s text wrapped, scrolled to keep its cursor in view, with the terminal's cursor on it.
pub fn draw_wrapped_input(frame: &mut Frame, theme: &Theme, input: &TextInput, area: Rect) {
    // A column is left for the cursor after a full row.
    let (rows, (row, column)) = input.wrapped(area.width.saturating_sub(1).into());
    let top = offset_showing(row, area.height.into());
    let rows: Vec<Line> = rows.into_iter().skip(top).map(Line::raw).collect();
    frame.render_widget(Paragraph::new(rows).style(theme.default_text), area);
    if let (Ok(y), Ok(x)) = (u16::try_from(row - top), u16::try_from(column)) {
        frame.set_cursor_position((area.x + x, area.y + y));
    }
}
