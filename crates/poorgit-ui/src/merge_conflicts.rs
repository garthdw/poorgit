//! The merge conflicts view: a file's conflicts to pick from, and where the view is in it.

use poorgit_git::ConflictPicker;

use crate::scrolling::scroll_into_view;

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
    pub offset: usize,
    /// How many columns the view is scrolled sideways, while it has focus.
    pub left: usize,
}

impl MergeView {
    pub fn new(picker: ConflictPicker) -> Self {
        Self {
            picker,
            offset: 0,
            left: 0,
        }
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
