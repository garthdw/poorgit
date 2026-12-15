//! What a list or diff pane is searched for, and the prompt that text is typed in.

use std::ops::Range;

use crate::keybindings::{Key, KeyCode, UniversalKeys};
use poorgit_search::Needle;

use crate::app::View;
use crate::pane::PaneId;
use crate::text_input::TextInput;

/// What is filtered or searched.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Searched {
    View(View),
    Pane(PaneId),
    /// The menu that is open.
    Menu,
}

impl Searched {
    /// Whether only what matches is shown, as lazygit's lists are, less those of commits.
    pub fn is_filtered(self) -> bool {
        !matches!(
            self,
            Self::Pane(_) | Self::View(View::Commits | View::BranchCommits)
        )
    }
}

/// The matches of a search, as gocui's searcher has them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Search {
    pub text: String,
    needle: Needle,
    /// The row each match is on.
    rows: Vec<usize>,
    /// The match gone to last.
    current: usize,
}

/// Which match to go to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Match {
    /// The first from the cursor on.
    Nearest,
    Next,
    Previous,
}

impl Search {
    pub fn new(text: &str) -> Self {
        Self {
            text: text.into(),
            needle: Needle::new(text),
            rows: Vec::new(),
            current: 0,
        }
    }

    /// How many matches there are.
    pub fn len(&self) -> usize {
        self.rows.len()
    }

    /// Finds the rows that have the text in any of their fields.
    pub fn find_rows<'a>(&mut self, rows: impl Iterator<Item = Vec<&'a str>>) {
        self.rows = rows
            .enumerate()
            .filter(|(_, fields)| fields.iter().any(|field| self.needle.is_in(field)))
            .map(|(row, _)| row)
            .collect();
    }

    /// Finds each occurrence of the text in `rows`, which are new from row `from` on.
    pub fn find_occurrences<'a>(&mut self, from: usize, rows: impl Iterator<Item = &'a str>) {
        self.rows
            .truncate(self.rows.partition_point(|&row| row < from));
        for (row, text) in rows.enumerate().skip(from) {
            let count = self.needle.occurrences(text).len();
            self.rows.extend(std::iter::repeat_n(row, count));
        }
    }

    /// Where the text is in that of a row.
    pub fn occurrences(&self, text: &str) -> Vec<Range<usize>> {
        self.needle.occurrences(text)
    }

    /// The match that is current with the cursor on a row, or without one: the last gone to, or if
    /// the cursor has left it, the nearest above.
    pub fn current(&self, cursor: Option<usize>) -> usize {
        let last = self.rows.get(self.current);
        let Some(cursor) = cursor.filter(|cursor| last != Some(cursor)) else {
            return self.current.min(self.len().saturating_sub(1));
        };
        let from = self.rows.partition_point(|&row| row < cursor);
        if self.rows.get(from) == Some(&cursor) {
            from
        } else {
            from.saturating_sub(1)
        }
    }

    /// The row of match `index`, and which of its row's matches that is.
    pub fn place(&self, index: usize) -> Option<(usize, usize)> {
        let row = *self.rows.get(index)?;
        Some((row, index - self.rows.partition_point(|&it| it < row)))
    }

    /// Where the text is in that of row `row`, if the row matches, and which is the match at
    /// `current`.
    pub fn marks(&self, row: usize, text: &str, current: usize) -> Vec<(Range<usize>, bool)> {
        if self.rows.binary_search(&row).is_err() {
            return Vec::new();
        }
        let current = self.place(current);
        self.occurrences(text)
            .into_iter()
            .enumerate()
            .map(|(nth, found)| (found, current == Some((row, nth))))
            .collect()
    }

    /// The match `to` goes to, unless there is none before the end, or the start, it is towards.
    pub fn find(&self, to: Match, cursor: Option<usize>) -> Option<usize> {
        let current = self.current(cursor);
        let row = *self.rows.get(current)?;
        let found = match to {
            Match::Nearest => self
                .rows
                .partition_point(|&row| row < cursor.unwrap_or_default()),
            // The cursor is above the first match.
            Match::Next if cursor.is_some_and(|cursor| cursor < row) => current,
            Match::Next => current + 1,
            Match::Previous if cursor.is_some_and(|cursor| cursor > row) => current,
            Match::Previous => current.checked_sub(1)?,
        };
        (found < self.len()).then_some(found)
    }

    /// Makes another match current, going round past the last or first, and gives its place.
    pub fn go(&mut self, to: Match, cursor: Option<usize>) -> Option<(usize, usize)> {
        self.current = self.find(to, cursor).unwrap_or(match to {
            Match::Nearest | Match::Next => 0,
            Match::Previous => self.len().saturating_sub(1),
        });
        self.place(self.current)
    }
}

/// lazygit's search prompt, on the bottom line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchPrompt {
    pub searched: Searched,
    pub input: TextInput,
    /// Which of the texts searched for before is in the input, the latest first.
    earlier: Option<usize>,
}

/// What a key did to the prompt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Answer {
    Confirm,
    Cancel,
    Typed,
}

impl SearchPrompt {
    pub fn new(searched: Searched) -> Self {
        Self {
            searched,
            input: TextInput::default(),
            earlier: None,
        }
    }

    /// Edits the text, or goes through `history`, whose last is the latest, with the keys that
    /// move through a list. A letter is typed whatever it is bound to.
    pub fn key(&mut self, key: &Key, keys: &UniversalKeys, history: &[String]) -> Answer {
        if key.types_text() {
            self.input.key(key);
        } else if key.code == KeyCode::Enter {
            return Answer::Confirm;
        } else if keys.return_.contains(key) {
            return Answer::Cancel;
        } else if keys.prev_item.contains(key) {
            let earlier = self.earlier.map_or(0, |earlier| earlier + 1);
            if let Some(text) = history.iter().rev().nth(earlier) {
                self.earlier = Some(earlier);
                self.input = TextInput::new(text, false);
            }
        } else if keys.next_item.contains(key) {
            if let Some(earlier) = self.earlier {
                self.earlier = earlier.checked_sub(1);
                let text = self.earlier.and_then(|at| history.iter().rev().nth(at));
                self.input = TextInput::new(text.map_or("", String::as_str), false);
            }
        } else {
            self.input.key(key);
        }
        Answer::Typed
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;

    #[test]
    fn goes_to_the_matches_around_the_cursor() {
        let mut search = Search::new("x");
        search.find_occurrences(0, ["", "x", "xx", "", "x"].into_iter());
        assert_eq!(search.len(), 4);
        assert_eq!(search.go(Match::Nearest, Some(2)), Some((2, 0)));
        assert_eq!(search.go(Match::Next, Some(2)), Some((2, 1)));
        assert_eq!(search.go(Match::Next, Some(2)), Some((4, 0)));
        assert_eq!(search.go(Match::Next, Some(4)), Some((1, 0)), "round again");
        assert_eq!(search.go(Match::Previous, Some(1)), Some((4, 0)));
        assert_eq!(search.go(Match::Next, None), Some((1, 0)), "with no cursor");

        assert_eq!(search.current(Some(3)), 2, "the nearest above");
        assert_eq!(search.go(Match::Previous, Some(3)), Some((2, 1)));
        assert_eq!(search.go(Match::Next, Some(0)), Some((1, 0)));
        assert_eq!(search.go(Match::Nearest, Some(5)), Some((1, 0)));

        search.find_occurrences(2, ["", "x", "", "x"].into_iter());
        assert_eq!((search.len(), search.place(1)), (2, Some((3, 0))));
        assert_eq!(Search::new("x").go(Match::Next, Some(0)), None);
    }
}
