//! What a side panel or menu lists, and which of it is selected and shown.

use std::ops::RangeInclusive;

use poorgit_filetree::FileTree;
use poorgit_git::bstr::BString;
use poorgit_git::{
    Branch, Commit, ReflogEntry, Remote, RemoteBranch, Submodule, Tag, Worktree, short_hash,
};
use poorgit_hosting::pull_request::Reviewable;
use poorgit_search::Filter;

use crate::popup::MenuItem;
use crate::scrolling;
use crate::search::{Match, Search};

/// A side panel's list: its items, and which is selected and which are shown.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Listed<T> {
    pub items: Vec<T>,
    /// By row, which is an item's index unless the list is filtered.
    pub list: ListState,
    /// What the items shown match, in what, and the index of each.
    filter: Option<(Filter, FilterOn, Vec<usize>)>,
    search: Option<Search>,
    /// Whether the rest of the items are being read.
    reading: bool,
}

/// What a list lists.
pub trait Entry {
    /// What filtering or searching the list looks through, as lazygit's views have it.
    fn fields(&self) -> Vec<&str>;

    /// The labels of the keys that pick it, for a filter of keys to look through.
    fn keys(&self) -> Vec<String> {
        Vec::new()
    }
}

/// What a filter looks through in each item.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FilterOn {
    Fields,
    Keys,
}

impl Entry for Worktree {
    fn fields(&self) -> Vec<&str> {
        std::iter::once(&self.name)
            .chain(&self.branch)
            .map(String::as_str)
            .collect()
    }
}

impl Entry for Submodule {
    fn fields(&self) -> Vec<&str> {
        vec![&self.name]
    }
}

impl Entry for Branch {
    fn fields(&self) -> Vec<&str> {
        vec![&self.name]
    }
}

impl Entry for Remote {
    fn fields(&self) -> Vec<&str> {
        vec![&self.name]
    }
}

impl Entry for RemoteBranch {
    fn fields(&self) -> Vec<&str> {
        vec![&self.name]
    }
}

impl Entry for Tag {
    fn fields(&self) -> Vec<&str> {
        vec![&self.name, &self.message]
    }
}

impl Entry for Reviewable {
    fn fields(&self) -> Vec<&str> {
        let pull_request = &self.summary;
        // Its URL ends in its number.
        let number = pull_request.url.rsplit('/').next();
        [&pull_request.title, &self.author]
            .into_iter()
            .map(String::as_str)
            .chain(number)
            .collect()
    }
}

impl Entry for Commit {
    fn fields(&self) -> Vec<&str> {
        [&self.hash, &self.subject]
            .into_iter()
            .chain(&self.tags)
            .map(String::as_str)
            .collect()
    }
}

impl Entry for ReflogEntry {
    fn fields(&self) -> Vec<&str> {
        vec![short_hash(&self.hash), &self.message]
    }
}

/// An entry of the stash, which is a reflog.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StashEntry(pub ReflogEntry);

impl Entry for StashEntry {
    fn fields(&self) -> Vec<&str> {
        vec![&self.0.message]
    }
}

impl Entry for MenuItem {
    fn fields(&self) -> Vec<&str> {
        vec![&self.label]
    }

    fn keys(&self) -> Vec<String> {
        self.keys.iter().map(ToString::to_string).collect()
    }
}

impl<T> Default for Listed<T> {
    fn default() -> Self {
        Vec::new().into()
    }
}

impl<T> From<Vec<T>> for Listed<T> {
    fn from(items: Vec<T>) -> Self {
        Self {
            items,
            list: ListState::default(),
            filter: None,
            search: None,
            reading: false,
        }
    }
}

/// A `Listed`, whatever its items are.
pub trait List {
    fn state(&self) -> &ListState;
    fn state_mut(&mut self) -> &mut ListState;
    /// How many rows it has.
    fn len(&self) -> usize;
    fn filter(&self) -> Option<&Filter>;
    /// Shows only the items that match `filter`, or all of them, keeping the selected item
    /// selected if it is among them.
    fn set_filter(&mut self, filter: Option<Filter>);
    fn search(&self) -> Option<&Search>;
    /// Finds the rows with `text`, or ends the search.
    fn set_search(&mut self, text: Option<&str>);
    /// Makes a match current, giving its row, unless it may be among the items still being read.
    fn go_to_match(&mut self, to: Match) -> Option<usize>;
    fn is_reading(&self) -> bool;
    /// The rest of the items are being read, until they are set.
    fn start_reading(&mut self);
}

impl<T: Entry> List for Listed<T> {
    fn state(&self) -> &ListState {
        &self.list
    }

    fn state_mut(&mut self) -> &mut ListState {
        &mut self.list
    }

    fn len(&self) -> usize {
        match &self.filter {
            Some((_, _, shown)) => shown.len(),
            None => self.items.len(),
        }
    }

    fn filter(&self) -> Option<&Filter> {
        self.filter.as_ref().map(|(filter, ..)| filter)
    }

    fn set_filter(&mut self, filter: Option<Filter>) {
        self.set_filter_on(filter, FilterOn::Fields);
    }

    fn search(&self) -> Option<&Search> {
        self.search.as_ref()
    }

    fn set_search(&mut self, text: Option<&str>) {
        self.search = text.map(Search::new);
        self.find_matches();
    }

    fn go_to_match(&mut self, to: Match) -> Option<usize> {
        let search = self.search.as_mut()?;
        let cursor = Some(self.list.selected);
        if self.reading && search.find(to, cursor).is_none() {
            return None;
        }
        let (row, _) = search.go(to, cursor)?;
        Some(row)
    }

    fn is_reading(&self) -> bool {
        self.reading
    }

    fn start_reading(&mut self) {
        self.reading = true;
    }
}

impl<T> Listed<T> {
    /// The index of the item on `row`.
    fn index_at(&self, row: usize) -> Option<usize> {
        match &self.filter {
            Some((_, _, shown)) => shown.get(row).copied(),
            None => Some(row).filter(|&row| row < self.items.len()),
        }
    }

    /// The index of the selected item, if one is.
    pub fn selected_index(&self) -> Option<usize> {
        self.index_at(self.list.selected)
    }

    pub fn selected(&self) -> Option<&T> {
        self.items.get(self.selected_index()?)
    }

    /// The items in the selected range, the first first.
    pub fn selected_items(&self) -> Vec<&T> {
        self.list
            .selected_range()
            .filter_map(|row| self.items.get(self.index_at(row)?))
            .collect()
    }

    /// The items a view `height` rows tall shows.
    pub fn visible(&self, height: usize) -> impl Iterator<Item = &T> {
        self.shown_from(self.list.offset).take(height)
    }

    /// The items on `row` and those below.
    pub fn shown_from(&self, row: usize) -> impl Iterator<Item = &T> {
        (row..).map_while(|row| self.items.get(self.index_at(row)?))
    }
}

impl<T: Entry> Listed<T> {
    /// Replaces the items, keeping the selection and a view `height` rows tall within them.
    pub fn set(&mut self, items: Vec<T>, height: usize) {
        self.items = items;
        self.reading = false;
        self.find_matches();
        let len = self.len();
        self.list.clamp_selection(len);
        self.list.clamp(len, height);
    }

    /// Replaces the items, keeping the one selected, by its `key`, wherever it is now.
    pub fn set_keeping<K: PartialEq>(
        &mut self,
        items: Vec<T>,
        height: usize,
        key: impl Fn(&T) -> K,
    ) {
        let selected = self.selected().map(&key);
        self.set(items, height);
        let row = self
            .shown_from(0)
            .position(|item| Some(key(item)) == selected);
        if let Some(row) = row {
            let len = self.len();
            self.list.select(row, len, height);
        }
    }

    /// Shows only the items whose `on` match `filter`, or all of them, keeping the selected item
    /// selected if it is among them.
    pub fn set_filter_on(&mut self, filter: Option<Filter>, on: FilterOn) {
        let selected = self.selected_index();
        self.filter = filter.map(|filter| (filter, on, Vec::new()));
        self.find_matches();
        self.list = ListState {
            selected: (0..self.len())
                .find(|&row| self.index_at(row) == selected)
                .unwrap_or(0),
            ..ListState::default()
        };
    }

    fn find_matches(&mut self) {
        if let Some((filter, on, shown)) = &mut self.filter {
            *shown = filter.matches(self.items.iter().map(|item| match on {
                FilterOn::Fields => item.fields().join(" "),
                FilterOn::Keys => item.keys().join(" "),
            }));
        }
        if let Some(search) = &mut self.search {
            search.find_rows(self.items.iter().map(T::fields));
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ListState {
    /// The selected row, or with a range selected, the end of it that moves.
    pub selected: usize,
    /// The first visible row.
    pub offset: usize,
    pub range: Option<RangeStart>,
}

/// Where a range selection starts, as lazygit's `ListCursor` has it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RangeStart {
    pub index: usize,
    /// Started with `v`, it lasts until `v` or escape; with shift and an arrow, until the
    /// selection moves without shift.
    pub sticky: bool,
}

impl ListState {
    /// Moves the selection to `index`, or the last of `len` rows if it is past them, and brings
    /// it into a view `height` rows tall. Only a sticky range lasts.
    pub fn select(&mut self, index: usize, len: usize, height: usize) {
        self.move_to(index, len);
        self.scroll_to_selection(len, height);
    }

    /// As `select`, ending even a sticky range.
    pub fn select_only(&mut self, index: usize, len: usize, height: usize) {
        self.range = None;
        self.select(index, len, height);
    }

    fn move_to(&mut self, index: usize, len: usize) {
        if self.range.is_some_and(|range| !range.sticky) {
            self.range = None;
        }
        self.selected = index.min(len.saturating_sub(1));
    }

    /// Moves the selection down a row, or up one, keeping `scroll_off` rows beyond it in view.
    pub fn step(&mut self, down: bool, len: usize, height: usize, scroll_off: Option<usize>) {
        let height = height.max(1);
        let before = self.selected;
        let to = if down {
            before + 1
        } else {
            before.saturating_sub(1)
        };
        self.move_to(to, len);
        self.offset = scrolling::step_into_view(
            self.offset,
            height,
            len,
            before..before + 1,
            self.selected..self.selected + 1,
            scroll_off,
        );
        self.clamp(len, height);
    }

    /// Moves the selection to the edge of a view `height` rows tall, or from there by a page
    /// less the row it was on.
    pub fn page(&mut self, down: bool, len: usize, height: usize) {
        let height = height.max(1);
        let edge = if down {
            (self.offset + height - 1).min(len.saturating_sub(1))
        } else {
            self.offset
        };
        let by = (height - 1).max(1);
        let to = match down {
            _ if self.selected != edge => edge,
            true => self.selected + by,
            false => self.selected.saturating_sub(by),
        };
        self.move_to(to, len);
        self.scroll_as_little(len, height);
    }

    /// Moves the selection's end as `step` does, starting a range that lasts until the selection
    /// moves otherwise if none is under way.
    pub fn extend(&mut self, down: bool, len: usize, height: usize, scroll_off: Option<usize>) {
        let start = self.range.map_or(self.selected, |range| range.index);
        self.range = None;
        self.step(down, len, height, scroll_off);
        self.range = Some(RangeStart {
            index: start,
            sticky: false,
        });
    }

    /// `v`: starts a range that lasts, or ends the one under way.
    pub fn toggle_range(&mut self) {
        self.range = match self.range {
            Some(_) => None,
            None => Some(RangeStart {
                index: self.selected,
                sticky: true,
            }),
        };
    }

    /// The rows selected, the first first.
    pub fn selected_range(&self) -> RangeInclusive<usize> {
        let start = self.range.map_or(self.selected, |range| range.index);
        start.min(self.selected)..=start.max(self.selected)
    }

    /// Whether more than one row is selected.
    pub fn selects_several(&self) -> bool {
        self.range.is_some_and(|range| range.index != self.selected)
    }

    /// Moves the selection and the start of its range by `by` rows, as after the selected
    /// items moved.
    pub fn shift(&mut self, by: isize, len: usize, height: usize) {
        let last = len.saturating_sub(1);
        if let Some(range) = &mut self.range {
            range.index = range.index.saturating_add_signed(by).min(last);
        }
        self.selected = self.selected.saturating_add_signed(by).min(last);
        self.scroll_to_selection(len, height);
    }

    /// Selects only the first row of the range, as after the range's items were taken out.
    pub fn collapse_to_top(&mut self) {
        self.selected = *self.selected_range().start();
        self.range = None;
    }

    /// Moves the selection's moving end `rows` towards its start, as after that many of the
    /// selected items were taken out.
    pub fn shrink_range(&mut self, rows: usize) {
        let Some(range) = &mut self.range else {
            return;
        };
        if self.selected > range.index {
            self.selected = self.selected.saturating_sub(rows).max(range.index);
        } else {
            range.index = range.index.saturating_sub(rows).max(self.selected);
        }
    }

    /// Keeps the selection and its range within `len` rows, as the list shrinks.
    pub fn clamp_selection(&mut self, len: usize) {
        let last = len.saturating_sub(1);
        self.selected = self.selected.min(last);
        if let Some(range) = &mut self.range {
            range.index = range.index.min(last);
        }
    }

    /// Brings the selection to the middle of the view unless it is on screen.
    pub fn scroll_to_selection(&mut self, len: usize, height: usize) {
        self.offset = scrolling::centre_into_view(
            self.offset,
            height.max(1),
            len,
            self.selected..self.selected + 1,
        );
        self.clamp(len, height);
    }

    /// Brings the selection to the edge of the view unless it is on screen.
    pub fn scroll_as_little(&mut self, len: usize, height: usize) {
        self.offset = scrolling::scroll_into_view(
            self.offset,
            height.max(1),
            self.selected..self.selected + 1,
        );
        self.clamp(len, height);
    }

    /// Keeps the view from scrolling past the last of `len` rows.
    pub fn clamp(&mut self, len: usize, height: usize) {
        self.offset = self.offset.min(len.saturating_sub(height.max(1)));
    }

    /// Scrolls the view by `rows`, leaving the selection where it is, as the wheel does.
    pub fn scroll(&mut self, rows: isize, len: usize, height: usize) {
        self.offset = self.offset.saturating_add_signed(rows);
        self.clamp(len, height);
    }
}

/// As `rebuild_tree`, keeping the selection in view in a panel `height` rows tall.
pub fn rebuild_tree_in_view<T: AsRef<FileTree> + AsMut<FileTree>, R>(
    files: &mut T,
    list: &mut ListState,
    height: usize,
    rebuild: impl FnOnce(&mut T) -> R,
) -> R {
    let result = rebuild_tree(files, list, rebuild);
    list.scroll_to_selection(files.as_ref().rows().len(), height);
    result
}

/// Rebuilds the tree of `files` with `rebuild`, keeping the selected path where it is still shown.
/// A range lasts only while it selects the same paths, so that what is done to it is done to no
/// others.
pub fn rebuild_tree<T: AsRef<FileTree> + AsMut<FileTree>, R>(
    files: &mut T,
    list: &mut ListState,
    rebuild: impl FnOnce(&mut T) -> R,
) -> R {
    let selected_paths = |tree: &FileTree, list: &ListState| -> Vec<BString> {
        let selected = list.selected_range();
        tree.rows()
            .iter()
            .take(selected.end() + 1)
            .skip(*selected.start())
            .map(|row| row.node.path().to_owned())
            .collect()
    };
    let tree = files.as_mut();
    let before = selected_paths(tree, list);
    let selected_path = tree
        .rows()
        .get(list.selected)
        .map(|row| row.node.path().to_owned());
    // What is hidden by then would leave another path selected.
    tree.expand_to(list.selected);
    let result = rebuild(files);
    let tree = files.as_ref();
    let rows = tree.rows();
    let selected = selected_path
        .and_then(|path| rows.iter().position(|row| row.node.path() == path))
        .unwrap_or(list.selected)
        .min(rows.len().saturating_sub(1));
    if let Some(range) = &mut list.range {
        range.index = (range.index + selected).saturating_sub(list.selected);
    }
    list.selected = selected;
    if selected_paths(tree, list) != before {
        list.range = None;
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;

    #[test]
    fn brings_the_selection_to_the_middle_of_the_view() {
        let mut list = ListState::default();
        for (to, selected, offset) in [(12, 12, 10), (13, 13, 10), (3, 3, 1), (99, 19, 15)] {
            list.select(to, 20, 5);
            assert_eq!((list.selected, list.offset), (selected, offset));
        }
    }

    #[test]
    fn steps_with_rows_beyond_the_selection_in_view() {
        let steps = |mut list: ListState, down, count, scroll_off| -> Vec<usize> {
            (0..count)
                .map(|_| {
                    list.step(down, 20, 9, scroll_off);
                    list.offset
                })
                .collect()
        };
        let top = ListState::default();
        assert_eq!(steps(top, true, 8, Some(2)), [0, 0, 0, 0, 0, 0, 1, 2]);
        assert_eq!(steps(top, true, 8, Some(0)), [0; 8]);
        assert_eq!(
            steps(top, true, 6, Some(99)),
            [0, 0, 0, 0, 1, 2],
            "no further than the middle"
        );
        assert_eq!(steps(top, true, 9, None), [0, 0, 0, 0, 0, 0, 0, 0, 5]);
        let bottom = ListState {
            selected: 19,
            offset: 11,
            range: None,
        };
        assert_eq!(
            steps(bottom, false, 8, Some(2)),
            [11, 11, 11, 11, 11, 11, 10, 9]
        );
        let scrolled_away = ListState {
            selected: 1,
            offset: 11,
            range: None,
        };
        assert_eq!(steps(scrolled_away, true, 1, Some(2)), [0]);
    }

    #[test]
    fn scrolls_no_further_than_the_last_row() {
        let mut list = ListState::default();
        list.scroll(30, 20, 5);
        assert_eq!(
            list,
            ListState {
                selected: 0,
                offset: 15,
                range: None,
            }
        );
        list.scroll(-40, 20, 5);
        assert_eq!(list.offset, 0);
    }

    #[test]
    fn selects_a_range_as_lazygit() {
        let mut list = ListState::default();
        list.select(2, 20, 5);
        list.extend(true, 20, 5, None);
        list.extend(true, 20, 5, None);
        assert_eq!(list.selected_range(), 2..=4);
        for _ in 0..3 {
            list.extend(false, 20, 5, None);
        }
        assert_eq!(list.selected_range(), 1..=2);
        list.select(5, 20, 5);
        assert_eq!(list.range, None, "moving without shift ends it");

        list.toggle_range();
        list.select(3, 20, 5);
        assert_eq!(list.selected_range(), 3..=5, "v's range lasts");
        assert!(list.selects_several());
        list.shift(-2, 20, 5);
        assert_eq!(list.selected_range(), 1..=3);
        list.toggle_range();
        assert_eq!(list.selected_range(), 1..=1);
        assert!(!list.selects_several());
    }

    #[test]
    fn pages_to_the_edge_of_the_view_before_scrolling() {
        let mut list = ListState::default();
        let mut page = |down, expected: (usize, usize)| {
            list.page(down, 20, 5);
            assert_eq!((list.selected, list.offset), expected);
        };
        page(true, (4, 0));
        page(true, (8, 4));
        page(false, (4, 4));
        page(false, (0, 0));
        for _ in 0..4 {
            list.page(true, 20, 5);
        }
        assert_eq!((list.selected, list.offset), (16, 12));
        list.page(true, 20, 5);
        assert_eq!((list.selected, list.offset), (19, 15), "no further");

        list.select(0, 3, 5);
        list.toggle_range();
        list.page(true, 3, 5);
        assert_eq!(list.selected_range(), 0..=2, "v's range grows");
    }

    #[test]
    fn keeps_a_range_within_a_shrunk_list() {
        let mut list = ListState::default();
        list.select(9, 20, 5);
        list.toggle_range();
        list.select(12, 20, 5);
        list.clamp_selection(10);
        assert_eq!(list.selected_range(), 9..=9);
    }
}
