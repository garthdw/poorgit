//! Lines of text fitted to the columns they are drawn in.

use std::ops::Range;

use ratatui::style::Style;
use ratatui::text::{Line, Span};
use unicode_width::UnicodeWidthStr;

/// `line` with each tab as the spaces to the next tab stop, every `tab_width` columns, as gocui
/// lays one out; ratatui would draw none.
pub fn expand_tabs(line: &str, tab_width: u16) -> String {
    let tab_width = usize::from(tab_width.max(1));
    let mut expanded = String::with_capacity(line.len());
    let mut column = 0;
    for character in line.chars() {
        if character == '\t' {
            let spaces = tab_width - column % tab_width;
            expanded.extend(std::iter::repeat_n(' ', spaces));
            column += spaces;
        } else {
            expanded.push(character);
            column += unicode_width::UnicodeWidthChar::width(character).unwrap_or(0);
        }
    }
    expanded
}

/// `text`'s lines, each broken at spaces to fit `width` columns, and mid-word where a word
/// doesn't fit on a line of its own.
pub fn wrap(text: &str, width: usize) -> Vec<String> {
    wrapped_lines(text, width)
        .into_iter()
        .map(|line| text[line].to_owned())
        .collect()
}

/// Where in `text` each of the lines is that `wrap` breaks it into.
pub fn wrapped_lines(text: &str, width: usize) -> Vec<Range<usize>> {
    let width = width.max(1);
    let columns = |range: Range<usize>| Line::raw(&text[range]).width();
    let mut lines = Vec::new();
    let mut end = 0;
    for line in text.lines() {
        // Past the line break, which `lines` leaves out.
        end += text[end..].find(line).unwrap_or_default();
        let mut start = end;
        for word in line.split_inclusive(' ') {
            let trimmed = end + word.trim_end().len();
            if start < end && columns(start..end) + columns(end..trimmed) > width {
                lines.push(start..end);
                start = end;
            }
            if columns(start..end + word.len()) <= width {
                end += word.len();
                continue;
            }
            for character in word.chars() {
                let next = end + character.len_utf8();
                if columns(start..end) + columns(end..next) > width {
                    lines.push(start..end);
                    // The space a line breaks at ends it rather than starting the next.
                    start = if character == ' ' { next } else { end };
                }
                end = next;
            }
        }
        lines.push(start..end);
    }
    for line in &mut lines {
        line.end = line.start + text[line.clone()].trim_end().len();
    }
    lines
}

/// The `width` columns of `line` from `left`, with a blank for the half of a wide character that
/// an edge cuts off.
pub fn scrolled(line: &Line, left: usize, width: usize) -> Line<'static> {
    let right = left + width;
    let mut end = 0;
    let mut spans = Vec::new();
    for span in &line.spans {
        let mut text = String::new();
        for grapheme in span.styled_graphemes(Style::new()) {
            if end >= right {
                break;
            }
            let start = end;
            end += grapheme.symbol.width();
            if start >= left && end <= right {
                text.push_str(grapheme.symbol);
            } else {
                let blanks = end.min(right).saturating_sub(start.max(left));
                text.extend(std::iter::repeat_n(' ', blanks));
            }
        }
        if !text.is_empty() {
            spans.push(Span::styled(text, span.style));
        }
    }
    Line {
        spans,
        style: line.style,
        alignment: line.alignment,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;

    #[test]
    fn wraps_at_spaces_without_starting_a_line_with_one() {
        assert_eq!(wrap("aaaa bb", 4), ["aaaa", "bb"]);
        assert_eq!(wrap("aa bb cc", 5), ["aa bb", "cc"]);
        assert_eq!(wrap("abcdefgh", 3), ["abc", "def", "gh"]);
        assert_eq!(wrap("one\n\ntwo", 10), ["one", "", "two"]);
    }
}
