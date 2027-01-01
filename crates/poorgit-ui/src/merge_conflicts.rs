//! The merge conflicts view: a file's conflicts to pick from, and where the view is in it.

use poorgit_git::ConflictPicker;

use crate::scrolling::{Scroll, scroll_into_view};

/// What is known of the conflicts in the selected file.
#[derive(Debug, Default, PartialEq, Eq)]
pub enum Conflicts {
    #[default]
    None,
    /// The main pane shows them in place of the file's diff.
    Shown(MergeView),
    /// git calls the file at this path conflicted, but it has no markers left, so its diff is
    /// shown.
    Unmarked(String),
}

impl Conflicts {
    pub fn shown(&self) -> Option<&MergeView> {
        match self {
            Self::Shown(merge) => Some(merge),
            Self::None | Self::Unmarked(_) => None,
        }
    }

    pub fn shown_mut(&mut self) -> Option<&mut MergeView> {
        match self {
            Self::Shown(merge) => Some(merge),
            Self::None | Self::Unmarked(_) => None,
        }
    }

    /// Takes in the `content` of the file at `path`, showing its conflicts in a view `page` rows
    /// tall where it has any left, and says whether it has.
    pub fn read(&mut self, path: String, content: String, marker_size: usize, page: usize) -> bool {
        let mut merge = match std::mem::take(self) {
            Self::Shown(mut merge) if merge.picker.path == path => {
                merge.picker.reload(content);
                merge
            }
            _ => MergeView::new(ConflictPicker::new(path.clone(), content, marker_size)),
        };
        let has_conflicts = merge.picker.has_conflicts();
        *self = if has_conflicts {
            merge.scroll_to_selection(page);
            Self::Shown(merge)
        } else {
            Self::Unmarked(path)
        };
        has_conflicts
    }

    pub fn is_unmarked(&self, path: &str) -> bool {
        matches!(self, Self::Unmarked(unmarked) if unmarked == path)
    }

    /// Forgets those shown, but not that a file has no markers.
    pub fn stop_showing(&mut self) {
        if let Self::Shown(_) = self {
            *self = Self::None;
        }
    }

    /// Has a file with no markers looked at again, as it may have some by now.
    pub fn forget_unmarked(&mut self) {
        if let Self::Unmarked(_) = self {
            *self = Self::None;
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MergeView {
    pub picker: ConflictPicker,
    /// The first line shown.
    offset: usize,
    /// How many columns the view is scrolled sideways, while it has focus.
    left: usize,
}

impl MergeView {
    pub fn new(picker: ConflictPicker) -> Self {
        Self {
            picker,
            offset: 0,
            left: 0,
        }
    }

    pub fn offset(&self) -> usize {
        self.offset
    }

    pub fn left(&self) -> usize {
        self.left
    }

    /// Scrolls a view `page` rows tall.
    pub fn scroll(&mut self, scroll: Scroll, page: usize) {
        self.offset = scroll.apply(self.offset, page, self.picker.lines().len());
    }

    /// Scrolls sideways to what `scroll` makes of the columns scrolled by.
    pub fn scroll_sideways(&mut self, scroll: impl FnOnce(usize) -> usize) {
        self.left = scroll(self.left);
    }

    pub fn scroll_to_start_of_lines(&mut self) {
        self.left = 0;
    }

    /// Scrolls so that the selected hunk is in a view `height` rows tall.
    pub fn scroll_to_selection(&mut self, height: usize) {
        if let Some(lines) = self.picker.selected_lines() {
            self.offset = scroll_into_view(self.offset, height, *lines.start()..lines.end() + 1);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;

    #[test]
    fn scrolls_the_selected_hunk_into_view() {
        const TWO: &str = "a\n<<<<<<< HEAD\nours\n=======\ntheirs\n>>>>>>> topic\nb\n\
                           <<<<<<< HEAD\nours 2\n=======\ntheirs 2\n>>>>>>> topic\n";
        let picker = ConflictPicker::new("file".into(), TWO.into(), poorgit_git::MARKER_SIZE);
        let mut view = MergeView::new(picker);
        view.picker.step_conflict(true);
        view.scroll_to_selection(4);
        assert_eq!(view.offset, 6);
        view.picker.step_conflict(false);
        view.scroll_to_selection(4);
        assert_eq!(view.offset, 1);
    }
}
