//! Text typed into a popup, edited with the keys of lazygit's editor (gocui's `SimpleEditor`).

use poorgit_config::{Key, KeyCode};
use ratatui::text::Line;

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
                let start = self.word_start();
                self.text.replace_range(start..self.cursor, "");
                self.cursor = start;
            }
            _ if alt('d') || (key.ctrl && key.code == KeyCode::Delete) => {
                let end = self.word_end();
                self.text.replace_range(self.cursor..end, "");
            }
            KeyCode::Backspace => self.delete_before(),
            _ if ctrl('h') => self.delete_before(),
            KeyCode::Delete => self.delete_after(),
            _ if ctrl('d') => self.delete_after(),
            KeyCode::Up if plain => self.move_line(-1),
            KeyCode::Down if plain => self.move_line(1),
            KeyCode::Left if key.ctrl => self.cursor = self.word_start(),
            _ if alt('b') => self.cursor = self.word_start(),
            KeyCode::Left => self.cursor = self.previous_boundary(),
            _ if ctrl('b') => self.cursor = self.previous_boundary(),
            KeyCode::Right if key.ctrl => self.cursor = self.word_end(),
            _ if alt('f') => self.cursor = self.word_end(),
            KeyCode::Right => self.cursor = self.next_boundary(),
            _ if ctrl('f') => self.cursor = self.next_boundary(),
            KeyCode::Enter if plain && self.multiline => self.insert("\n"),
            _ if ctrl('u') => {
                let start = self.line_start();
                self.text.replace_range(start..self.cursor, "");
                self.cursor = start;
            }
            _ if ctrl('k') => {
                let end = self.line_end();
                self.text.replace_range(self.cursor..end, "");
            }
            KeyCode::Home => self.cursor = self.line_start(),
            _ if ctrl('a') => self.cursor = self.line_start(),
            KeyCode::End => self.cursor = self.line_end(),
            _ if ctrl('e') => self.cursor = self.line_end(),
            KeyCode::Char(character) if plain => self.insert(character.encode_utf8(&mut [0; 4])),
            _ => return false,
        }
        true
    }

    fn delete_before(&mut self) {
        let start = self.previous_boundary();
        self.text.replace_range(start..self.cursor, "");
        self.cursor = start;
    }

    fn delete_after(&mut self) {
        let end = self.next_boundary();
        self.text.replace_range(self.cursor..end, "");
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
    fn leaves_enter_and_unknown_keys_to_a_single_line() {
        let mut input = TextInput::new("a", false);
        for label in ["<enter>", "<esc>", "<tab>", "<c-o>"] {
            let key = Key::parse(label).unwrap_or_else(|| panic!("{label}"));
            assert!(!input.key(&key), "{label}");
        }
        assert_eq!(input.text(), "a");
    }
}
