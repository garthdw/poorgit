//! Text typed into a popup, edited with the keys of lazygit's editor (gocui's `SimpleEditor`).

use std::ops::Range;

use crate::keybindings::{Key, KeyCode};
use ratatui::text::Line;
use unicode_width::UnicodeWidthChar as _;

/// Which of the texts typed before is in an input, the latest first, if one is.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Recalled(Option<usize>);

impl Recalled {
    /// Puts the next older text of `history`, whose first is the latest, in `input`, or the next
    /// newer. Past the latest, the input is empty.
    pub fn step<'a>(
        &mut self,
        older: bool,
        mut history: impl Iterator<Item = &'a String>,
        input: &mut TextInput,
    ) {
        if older {
            let index = self.0.map_or(0, |index| index + 1);
            if let Some(text) = history.nth(index) {
                self.0 = Some(index);
                *input = TextInput::new(text, false);
            }
        } else if let Some(index) = self.0 {
            self.0 = index.checked_sub(1);
            let text = self.0.and_then(|index| history.nth(index));
            *input = TextInput::new(text.map_or("", String::as_str), false);
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TextInput {
    text: String,
    /// A byte offset into `text`, always on a character boundary.
    cursor: usize,
    /// Whether enter starts a new line.
    multiline: bool,
}

impl TextInput {
    pub fn new(text: &str, multiline: bool) -> Self {
        Self {
            text: text.to_owned(),
            cursor: text.len(),
            multiline,
        }
    }

    /// `input` with each character shown as `*`, the cursor where it is.
    pub fn masked(input: &TextInput) -> Self {
        let mask = |text: &str| "*".repeat(text.chars().count());
        Self {
            text: mask(&input.text),
            cursor: mask(&input.text[..input.cursor]).len(),
            multiline: input.multiline,
        }
    }

    pub fn text(&self) -> &str {
        &self.text
    }

    /// The cursor's line, and its column in cells.
    pub fn cursor_position(&self) -> (usize, usize) {
        let before = &self.text[..self.cursor];
        let line_start = before.rfind('\n').map_or(0, |newline| newline + 1);
        (
            before.matches('\n').count(),
            Line::raw(&before[line_start..]).width(),
        )
    }

    /// The text in rows of at most `width` cells, broken after a space where there is one, and
    /// the cursor's row and its column in cells.
    pub fn wrapped(&self, width: usize) -> (Vec<&str>, (usize, usize)) {
        let mut starts = Vec::new();
        let mut rows = Vec::new();
        let mut line_start = 0;
        for line in self.text.split('\n') {
            let mut rest = line;
            loop {
                starts.push(line_start + line.len() - rest.len());
                let (row, after) = rest.split_at(row_end(rest, width));
                rows.push(row);
                if after.is_empty() {
                    break;
                }
                rest = after;
            }
            line_start += line.len() + 1;
        }
        let row = starts
            .partition_point(|&start| start <= self.cursor)
            .saturating_sub(1);
        let start = starts.get(row).copied().unwrap_or_default();
        let column = Line::raw(&self.text[start..self.cursor]).width();
        (rows, (row, column))
    }

    /// Types `text` at the cursor.
    pub fn insert(&mut self, text: &str) {
        self.text.insert_str(self.cursor, text);
        self.cursor += text.len();
    }

    /// Edits the text as `key` says, or returns false if `key` doesn't edit.
    pub fn key(&mut self, key: &Key) -> bool {
        let plain = !key.ctrl && !key.alt && !key.meta;
        let ctrl = |character| key.ctrl && !key.alt && key.code == KeyCode::Char(character);
        let alt = |character| key.alt && !key.ctrl && key.code == KeyCode::Char(character);
        match key.code {
            _ if ctrl('w') || (key.ctrl && key.code == KeyCode::Backspace) => {
                self.delete(self.word_start()..self.cursor);
            }
            _ if alt('d') || (key.ctrl && key.code == KeyCode::Delete) => {
                self.delete(self.cursor..self.word_end());
            }
            code if code == KeyCode::Backspace || ctrl('h') => {
                self.delete(self.previous_boundary()..self.cursor);
            }
            code if code == KeyCode::Delete || ctrl('d') => {
                self.delete(self.cursor..self.next_boundary());
            }
            KeyCode::Up if plain => self.move_line(-1),
            KeyCode::Down if plain => self.move_line(1),
            code if (code == KeyCode::Left && key.ctrl) || alt('b') => {
                self.cursor = self.word_start();
            }
            code if code == KeyCode::Left || ctrl('b') => self.cursor = self.previous_boundary(),
            code if (code == KeyCode::Right && key.ctrl) || alt('f') => {
                self.cursor = self.word_end();
            }
            code if code == KeyCode::Right || ctrl('f') => self.cursor = self.next_boundary(),
            KeyCode::Enter if plain && self.multiline => self.insert("\n"),
            _ if ctrl('u') => self.delete(self.line_start()..self.cursor),
            _ if ctrl('k') => self.delete(self.cursor..self.line_end()),
            code if code == KeyCode::Home || ctrl('a') => self.cursor = self.line_start(),
            code if code == KeyCode::End || ctrl('e') => self.cursor = self.line_end(),
            KeyCode::Char(character) if plain => self.insert(character.encode_utf8(&mut [0; 4])),
            _ => return false,
        }
        true
    }

    /// Deletes `range`, which starts or ends at the cursor.
    fn delete(&mut self, range: Range<usize>) {
        self.cursor = range.start;
        self.text.replace_range(range, "");
    }

    fn previous_boundary(&self) -> usize {
        self.text[..self.cursor]
            .char_indices()
            .next_back()
            .map_or(0, |(index, _)| index)
    }

    fn next_boundary(&self) -> usize {
        self.text[self.cursor..]
            .chars()
            .next()
            .map_or(self.cursor, |character| self.cursor + character.len_utf8())
    }

    /// Back over whitespace, then over the word before it.
    fn word_start(&self) -> usize {
        let before = &self.text[..self.cursor];
        let word_end = before.trim_end().len();
        before[..word_end]
            .rfind(char::is_whitespace)
            .map_or(0, |space| {
                space + before[space..].chars().next().map_or(1, char::len_utf8)
            })
    }

    /// On over whitespace, then over the word after it.
    fn word_end(&self) -> usize {
        let after = &self.text[self.cursor..];
        let word_start = after.len() - after.trim_start().len();
        let word = &after[word_start..];
        self.cursor + word_start + word.find(char::is_whitespace).unwrap_or(word.len())
    }

    fn line_start(&self) -> usize {
        self.text[..self.cursor]
            .rfind('\n')
            .map_or(0, |newline| newline + 1)
    }

    fn line_end(&self) -> usize {
        self.text[self.cursor..]
            .find('\n')
            .map_or(self.text.len(), |newline| self.cursor + newline)
    }

    /// Moves the cursor up or down a line, to the same column or the end of a shorter line.
    fn move_line(&mut self, by: isize) {
        let (line, _) = self.cursor_position();
        let column = self.text[self.line_start()..self.cursor].chars().count();
        let Some(target) = line.checked_add_signed(by) else {
            return;
        };
        let mut start = 0;
        for (index, text) in self.text.split('\n').enumerate() {
            if index == target {
                self.cursor = start
                    + text
                        .char_indices()
                        .nth(column)
                        .map_or(text.len(), |(offset, _)| offset);
                return;
            }
            start += text.len() + 1;
        }
    }
}

/// Where the first row of `line`, of at most `width` cells, ends: at least a character in.
fn row_end(line: &str, width: usize) -> usize {
    let mut columns = 0;
    let mut after_space = None;
    for (index, character) in line.char_indices() {
        columns += character.width().unwrap_or_default();
        if columns > width && index > 0 {
            return after_space.unwrap_or(index);
        }
        if character == ' ' {
            after_space = Some(index + 1);
        }
    }
    line.len()
}

#[cfg(test)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;

    fn typed(input: &mut TextInput, labels: &[&str]) {
        for label in labels {
            let key = Key::parse(label).unwrap_or_else(|| panic!("{label} isn't a key"));
            assert!(input.key(&key), "{label} should edit");
        }
    }

    /// The text with `|` at the cursor.
    fn shown(input: &TextInput) -> String {
        let mut text = input.text().to_owned();
        text.insert(input.cursor, '|');
        text
    }

    #[test]
    fn types_and_deletes_characters() {
        let mut input = TextInput::new("", false);
        typed(&mut input, &["a", "é", "<space>", "b", "<left>", "<left>"]);
        assert_eq!(shown(&input), "aé| b");
        typed(&mut input, &["<backspace>", "<delete>"]);
        assert_eq!(shown(&input), "a|b");
        typed(&mut input, &["<home>", "x", "<end>", "y"]);
        assert_eq!(shown(&input), "xaby|");
    }

    #[test]
    fn moves_and_deletes_by_word() {
        let mut input = TextInput::new("one two  three", false);
        typed(&mut input, &["<a-b>"]);
        assert_eq!(shown(&input), "one two  |three");
        typed(&mut input, &["<a-b>", "<a-b>"]);
        assert_eq!(shown(&input), "|one two  three");
        typed(&mut input, &["<a-f>"]);
        assert_eq!(shown(&input), "one| two  three");
        typed(&mut input, &["<a-d>"]);
        assert_eq!(shown(&input), "one|  three");
        typed(&mut input, &["<end>", "<c-w>"]);
        assert_eq!(shown(&input), "one  |");
        typed(&mut input, &["<c-w>"]);
        assert_eq!(shown(&input), "|");
    }

    #[test]
    fn edits_lines() {
        let mut input = TextInput::new("first line\nsecond", true);
        typed(&mut input, &["<up>"]);
        assert_eq!(shown(&input), "first |line\nsecond");
        assert_eq!(input.cursor_position(), (0, 6));
        typed(&mut input, &["<c-k>", "<down>"]);
        assert_eq!(shown(&input), "first \nsecond|");
        typed(&mut input, &["<enter>", "x", "<c-u>"]);
        assert_eq!(shown(&input), "first \nsecond\n|");
        assert_eq!(input.cursor_position(), (2, 0));
    }

    #[test]
    fn wraps_lines_keeping_the_cursor_in_its_place() {
        let mut input = TextInput::new("one two three\n\nabcdefghij", true);
        assert_eq!(
            input.wrapped(8),
            (vec!["one two ", "three", "", "abcdefgh", "ij"], (4, 2))
        );
        typed(&mut input, &["<up>", "<up>"]);
        assert_eq!(input.wrapped(8).1, (0, 0));
        typed(&mut input, &["<end>"]);
        assert_eq!(input.wrapped(8).1, (1, 5));
        assert_eq!(TextInput::new("", true).wrapped(8), (vec![""], (0, 0)));
        assert_eq!(TextInput::new("日本", true).wrapped(3).1, (1, 2));
    }

    #[test]
    fn leaves_enter_and_unknown_keys_to_a_single_line() {
        let mut input = TextInput::new("a", false);
        for label in ["<enter>", "<esc>", "<tab>", "<c-o>"] {
            let key = Key::parse(label).unwrap_or_else(|| panic!("{label}"));
            assert!(!input.key(&key), "{label}");
        }
        assert_eq!(input.text(), "a");
    }
}
