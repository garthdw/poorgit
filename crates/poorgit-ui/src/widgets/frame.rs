//! The border of a panel or popup, and what is drawn on it.

use std::ops::Range;

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::symbols::border;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Borders, Clear, Paragraph};
use unicode_width::UnicodeWidthStr;

use crate::keybindings::KeyOption;
use crate::layout::inner;
use crate::theme::Palette;

/// The border of a popup, with its title, and on the bottom what its keys do.
pub struct PopupFrame<'a> {
    title: Line<'static>,
    /// The most important first.
    options: &'a [KeyOption],
    place: Option<String>,
    border: Style,
}

impl<'a> PopupFrame<'a> {
    pub fn new(title: impl Into<Line<'static>>, options: &'a [KeyOption], border: Style) -> Self {
        Self {
            title: title.into(),
            options,
            place: None,
            border,
        }
    }

    /// Says how far through what it shows it is, such as `1 of 7`.
    pub fn with_place(self, place: Option<String>) -> Self {
        Self { place, ..self }
    }

    /// Clears `area` and draws it there.
    pub fn draw(self, frame: &mut Frame, area: Rect) {
        let block = Block::bordered()
            .border_type(BorderType::Rounded)
            .border_style(self.border);
        frame.render_widget(Clear, area);
        frame.render_widget(block, area);
        // Within the corners, and a column of the border by each.
        let footer = self.footer(area.width.saturating_sub(4).into());
        draw_list_footer(frame, area, &footer, self.border);
        draw_title(frame, area, self.title, self.border);
    }

    /// The options that fit in `width`, the first of them nearest the corner, then the place.
    fn footer(&self, width: usize) -> String {
        let mut footer = self.place.clone().unwrap_or_default();
        for option in self.options {
            if option.keys.first().is_none() {
                continue;
            }
            let hint = format!("{} {}", option.keys.all(), option.does);
            let longer = if footer.is_empty() {
                hint
            } else {
                format!("{hint}─{footer}")
            };
            if longer.width() > width {
                break;
            }
            footer = longer;
        }
        footer
    }
}

/// Draws `title` on `area`'s top border as gocui does: after a line, and cut a column short of
/// the corner so that a line is left before it.
pub fn draw_title(frame: &mut Frame, area: Rect, title: Line<'static>, border: Style) {
    if area.width < 4 || area.height == 0 {
        return;
    }
    let mut spans = vec![Span::raw("─")];
    spans.extend(title.spans);
    let row = Rect::new(area.x + 1, area.y, area.width - 3, 1);
    frame.render_widget(Paragraph::new(Line::from(spans)).style(border), row);
}

/// Draws `subtitle` on `area`'s top border as gocui's `drawSubtitle` does: five columns short of
/// the corner, over the end of a title too long for both.
pub fn draw_subtitle<'a>(
    frame: &mut Frame,
    area: Rect,
    subtitle: impl Into<Line<'a>>,
    border: Style,
) {
    let subtitle = subtitle.into();
    let width = u16::try_from(subtitle.width()).unwrap_or(u16::MAX);
    // gocui's `x1 - 5 - width`, `x1` being the corner's column.
    let Some(start) = area.right().checked_sub(6 + width).filter(|&x| x >= area.x) else {
        return;
    };
    let row = Rect::new(start, area.y, width, 1);
    frame.render_widget(Paragraph::new(subtitle).style(border), row);
}

/// gocui's list footer, such as `1 of 7`, on `area`'s bottom border, ending a column short of the
/// corner; on a squashed panel's only row, that is over its title.
pub fn draw_list_footer(frame: &mut Frame, area: Rect, footer: &str, border: Style) {
    let width = u16::try_from(Span::raw(footer).width()).unwrap_or(u16::MAX);
    let Some(x) = area
        .right()
        .checked_sub(width.saturating_add(2))
        .filter(|&x| x >= area.x)
    else {
        return;
    };
    let row = Rect::new(x, area.bottom().saturating_sub(1), width, 1);
    frame.render_widget(Paragraph::new(footer).style(border), row);
}

/// gocui's `calcScrollbar`: where the thumb starts in a scroll area `area` rows tall, and how
/// tall it is, for a view `page` rows tall at `position` in `list` rows.
fn scrollbar(list: usize, page: usize, position: usize, area: usize) -> (usize, usize) {
    let height = if page >= list {
        area
    } else {
        (page as f64 / list as f64 * area as f64) as usize
    };
    let max_position = list.saturating_sub(page);
    if max_position == 0 {
        return (0, height);
    }
    if position >= max_position {
        return (area.saturating_sub(height), height);
    }
    // Ceil, over a range a row short, so that the thumb reaches the end only at the end.
    let range = area.saturating_sub(height + 1) as f64;
    let start = (position as f64 / max_position as f64 * range).ceil() as usize;
    (start, height)
}

/// gocui's scrollbar: `▐` on the rows of `area`'s right border that show where in `content` rows
/// a view scrolled to `offset` is.
pub fn draw_scrollbar(frame: &mut Frame, area: Rect, content: usize, offset: usize, border: Style) {
    let inner = inner(area);
    let height = usize::from(inner.height);
    if height < 2 || height >= content {
        return;
    }
    let (start, size) = scrollbar(content, height, offset, height - 1);
    let x = area.right().saturating_sub(1);
    // As gocui's, the thumb takes a row more than its height.
    for row in (start..=start + size).take_while(|&row| row < height) {
        let Ok(row) = u16::try_from(row) else {
            break;
        };
        if let Some(cell) = frame.buffer_mut().cell_mut((x, inner.y + row)) {
            cell.set_symbol("▐").set_style(border);
        }
    }
}

/// Draws row `row` of `area` in `style`, if it has that many.
pub fn highlight_row(frame: &mut Frame, area: Rect, row: usize, style: Style) {
    if let Some(line) = area.rows().nth(row) {
        frame.buffer_mut().set_style(line, style);
    }
}

pub fn panel_block(border: Style, height: u16) -> Block<'static> {
    // A squashed panel is only its title row, drawn as gocui draws a frame with no inside.
    let block = if height == 1 {
        Block::new()
            .borders(Borders::TOP | Borders::LEFT | Borders::RIGHT)
            .border_set(border::Set {
                top_left: "╶",
                top_right: "╴",
                ..border::ROUNDED
            })
    } else {
        Block::bordered().border_type(BorderType::Rounded)
    };
    block.border_style(border)
}

/// Highlights the `marks` in `text`, which `area` shows from column `left`: what was found, in
/// order, and whether it is current. They are drawn over the selection, as the match gone to is
/// selected.
pub fn highlight_matches(
    frame: &mut Frame,
    palette: Palette,
    area: Rect,
    left: usize,
    text: &str,
    marks: impl Iterator<Item = (Range<usize>, bool)>,
) {
    let width = |range| text.get(range).map_or(0, str::width);
    let right = left + usize::from(area.width);
    // Where the last match ends, and on which column: a line can have thousands.
    let (mut measured, mut column) = (0, 0);
    for (found, is_current) in marks {
        let start = column + width(measured..found.start);
        if start >= right {
            break;
        }
        measured = found.end;
        column = start + width(found);
        let columns = start.max(left)..column.min(right);
        if columns.is_empty() {
            continue;
        }
        let color = if is_current {
            palette.cyan
        } else {
            palette.yellow
        };
        if let (Ok(x), Ok(width)) = (
            u16::try_from(columns.start - left),
            u16::try_from(columns.len()),
        ) {
            let cells = Rect::new(area.x + x, area.y, width, 1);
            let style = Style::new().fg(Color::Black).bg(color);
            frame
                .buffer_mut()
                .set_style(cells, style.remove_modifier(Modifier::REVERSED));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::keybindings::keys;
    use pretty_assertions::assert_eq;

    #[test]
    fn leaves_out_the_last_options_of_a_narrow_popup() {
        let option = |does, labels| KeyOption {
            does,
            keys: keys(labels),
        };
        let options = [
            option("merge", &["y", "<ctrl+s>"]),
            option("unbound", &[]),
            option("close", &["<esc>"]),
        ];
        let footer = |width| {
            PopupFrame::new("", &options, Style::new())
                .with_place(Some("1 of 7".into()))
                .footer(width)
        };
        let all = "<esc> close─y or <ctrl+s> merge─1 of 7";
        assert_eq!(footer(all.width()), all);
        assert_eq!(footer(all.width() - 1), "y or <ctrl+s> merge─1 of 7");
        assert_eq!(footer(10), "1 of 7");
    }

    #[test]
    fn places_the_scrollbar_as_gocui_does() {
        // gocui's `TestCalcScrollbar`: (list, page, position, scroll area) → (start, height).
        let cases = [
            ((5, 10, 0, 20), (0, 20)),
            ((10, 10, 0, 20), (0, 20)),
            ((10, 5, 0, 20), (0, 10)),
            ((10, 5, 5, 20), (10, 10)),
            ((15, 5, 5, 21), (7, 7)),
            ((15, 5, 10, 21), (14, 7)),
            ((15, 5, 1, 21), (2, 7)),
            ((15, 5, 9, 21), (12, 7)),
        ];
        for ((list, page, position, area), expected) in cases {
            assert_eq!(
                scrollbar(list, page, position, area),
                expected,
                "{list} {page} {position} {area}"
            );
        }
    }
}
