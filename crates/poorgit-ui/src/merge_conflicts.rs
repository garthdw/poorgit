//! The merge conflicts view of a file git couldn't merge, as lazygit's `mergeconflicts` state:
//! its conflicts, the hunk of one selected to keep, and what it was before each pick, to undo.

use poorgit_git::{Conflict, find_conflicts};

/// Which part of a conflict to keep.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pick {
    /// Ours, above `=======` (or above the base's `|||||||`).
    Top,
    /// The base, in the diff3 style.
    Middle,
    /// Theirs, below `=======`.
    Bottom,
    /// Ours then theirs, without the base.
    Both,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MergeView {
    /// The file's path in the repository.
    pub path: String,
    /// The file's content as each pick left it, the current last.
    contents: Vec<String>,
    conflicts: Vec<Conflict>,
    /// The selected conflict.
    pub conflict: usize,
    /// The selected hunk of it, among the ones it has: top and bottom, and middle with a base.
    hunk: usize,
    /// The first line shown.
    pub offset: usize,
    /// How many columns the view is scrolled sideways, while it has focus.
    pub left: usize,
    /// How long its conflict markers are.
    marker_size: usize,
}

impl MergeView {
    pub fn new(path: String, content: String, marker_size: usize) -> Self {
        let mut view = Self {
            path,
            contents: Vec::new(),
            conflicts: Vec::new(),
            conflict: 0,
            hunk: 0,
            offset: 0,
            left: 0,
            marker_size,
        };
        view.push(content);
        view
    }

    /// Shows `content`, read again from the file. Unless it is what the view shows already, it
    /// starts afresh, as a change made elsewhere can't be undone here.
    pub fn reload(&mut self, content: String) {
        if self.contents.last() != Some(&content) {
            self.contents.clear();
            self.push(content);
        }
    }

    pub fn content(&self) -> &str {
        self.contents.last().map_or("", String::as_str)
    }

    pub fn lines(&self) -> Vec<&str> {
        self.content().lines().collect()
    }

    pub fn has_conflicts(&self) -> bool {
        !self.conflicts.is_empty()
    }

    pub fn conflicts(&self) -> &[Conflict] {
        &self.conflicts
    }

    /// The hunk selected to keep.
    pub fn pick(&self) -> Pick {
        self.picks().get(self.hunk).copied().unwrap_or(Pick::Top)
    }

    /// The selected hunk's lines, its markers included, to highlight.
    pub fn selected_lines(&self) -> Option<std::ops::RangeInclusive<usize>> {
        let conflict = self.conflicts.get(self.conflict)?;
        let (start, end) = bounds(conflict, self.pick());
        Some(start..=end)
    }

    pub fn step_hunk(&mut self, forward: bool) {
        self.hunk = step(self.hunk, forward, self.picks().len());
    }

    pub fn step_conflict(&mut self, forward: bool) {
        self.conflict = step(self.conflict, forward, self.conflicts.len());
        self.hunk = self.hunk.min(self.picks().len().saturating_sub(1));
    }

    /// Keeps `pick` of the selected conflict, giving the file's content as it leaves it.
    pub fn resolve(&mut self, pick: Pick) -> Option<String> {
        let conflict = *self.conflicts.get(self.conflict)?;
        let kept: String = self
            .content()
            .split_inclusive('\n')
            .enumerate()
            .filter(|&(index, _)| keeps(&conflict, pick, index))
            .map(|(_, line)| line)
            .collect();
        self.push(kept.clone());
        Some(kept)
    }

    /// Goes back to the content before the last pick, giving it, if there was one.
    pub fn undo(&mut self) -> Option<String> {
        if self.contents.len() <= 1 {
            return None;
        }
        self.contents.pop();
        self.conflicts = find_conflicts(&self.lines(), self.marker_size);
        self.conflict = self.conflict.min(self.conflicts.len().saturating_sub(1));
        Some(self.content().to_owned())
    }

    /// The selected line, counting from 1, for the editor to open at.
    pub fn selected_line(&self) -> u32 {
        let line = self.selected_lines().map_or(0, |lines| *lines.start());
        u32::try_from(line + 1).unwrap_or(u32::MAX)
    }

    /// Scrolls so that the selected hunk is in a view `height` rows tall.
    pub fn scroll_to_selection(&mut self, height: usize) {
        let Some(lines) = self.selected_lines() else {
            return;
        };
        self.offset = crate::scrolling::scroll_into_view(
            self.offset,
            height,
            *lines.start()..lines.end() + 1,
        );
    }

    fn push(&mut self, content: String) {
        self.contents.push(content);
        self.conflicts = find_conflicts(&self.lines(), self.marker_size);
        self.conflict = self.conflict.min(self.conflicts.len().saturating_sub(1));
        self.hunk = self.hunk.min(self.picks().len().saturating_sub(1));
    }

    fn picks(&self) -> &'static [Pick] {
        match self.conflicts.get(self.conflict) {
            Some(conflict) if conflict.ancestor.is_some() => {
                &[Pick::Top, Pick::Middle, Pick::Bottom]
            }
            Some(_) => &[Pick::Top, Pick::Bottom],
            None => &[],
        }
    }
}

fn step(index: usize, forward: bool, len: usize) -> usize {
    if forward {
        (index + 1).min(len.saturating_sub(1))
    } else {
        index.saturating_sub(1)
    }
}

/// The marker lines around `pick`'s hunk of `conflict`.
fn bounds(conflict: &Conflict, pick: Pick) -> (usize, usize) {
    match pick {
        Pick::Top => (conflict.start, conflict.ancestor.unwrap_or(conflict.target)),
        Pick::Middle => (conflict.ancestor.unwrap_or(conflict.start), conflict.target),
        Pick::Bottom => (conflict.target, conflict.end),
        Pick::Both => (conflict.start, conflict.end),
    }
}

/// Whether line `index` stays once `pick` of `conflict` is kept: lines outside it do, its
/// markers don't, and of its hunks only those picked.
fn keeps(conflict: &Conflict, pick: Pick, index: usize) -> bool {
    if index < conflict.start || index > conflict.end {
        return true;
    }
    if conflict.is_marker(index) {
        return false;
    }
    let within = |pick| {
        let (start, end) = bounds(conflict, pick);
        start < index && index < end
    };
    match pick {
        Pick::Both => within(Pick::Top) || within(Pick::Bottom),
        pick => within(pick),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;

    const TWO: &str = "a\n<<<<<<< HEAD\nours\n=======\ntheirs\n>>>>>>> topic\nb\n\
                       <<<<<<< HEAD\nours 2\n||||||| base\nbase 2\n=======\ntheirs 2\n>>>>>>> topic\n";

    fn view() -> MergeView {
        MergeView::new("file".into(), TWO.into(), poorgit_git::MARKER_SIZE)
    }

    #[test]
    fn keeps_the_hunk_picked_of_the_selected_conflict() {
        let mut view = view();
        assert_eq!(view.selected_lines(), Some(1..=3));
        view.step_hunk(true);
        assert_eq!(view.pick(), Pick::Bottom);
        assert_eq!(view.selected_lines(), Some(3..=5));
        let resolved = view.resolve(view.pick());
        assert_eq!(
            resolved.as_deref(),
            Some(
                "a\ntheirs\nb\n<<<<<<< HEAD\nours 2\n||||||| base\nbase 2\n=======\ntheirs 2\n\
                 >>>>>>> topic\n"
            )
        );
        assert_eq!(view.conflicts().len(), 1);
    }

    #[test]
    fn offers_the_base_of_a_diff3_conflict_and_keeps_both_sides_without_it() {
        let mut view = view();
        view.step_conflict(true);
        view.step_hunk(true);
        assert_eq!(view.pick(), Pick::Middle);
        view.step_hunk(true);
        view.step_hunk(true);
        assert_eq!(view.pick(), Pick::Bottom, "no further than the last");
        let resolved = view.resolve(Pick::Both);
        assert_eq!(
            resolved.as_deref(),
            Some("a\n<<<<<<< HEAD\nours\n=======\ntheirs\n>>>>>>> topic\nb\nours 2\ntheirs 2\n")
        );
    }

    #[test]
    fn undoes_a_pick_and_keeps_its_history_across_the_same_content() {
        let mut view = view();
        let resolved = view.resolve(Pick::Top).unwrap_or_default();
        view.reload(resolved);
        assert_eq!(view.undo().as_deref(), Some(TWO));
        assert_eq!(view.conflicts().len(), 2);
        assert_eq!(view.undo(), None);
        view.resolve(Pick::Top);
        view.reload("changed elsewhere\n".into());
        assert_eq!(view.undo(), None, "a change made elsewhere starts afresh");
        assert!(!view.has_conflicts());
    }

    #[test]
    fn scrolls_the_selected_hunk_into_view() {
        let mut view = view();
        view.step_conflict(true);
        view.scroll_to_selection(4);
        assert_eq!(view.offset, 6);
        assert_eq!(view.selected_line(), 8);
        view.step_conflict(false);
        view.scroll_to_selection(4);
        assert_eq!(view.offset, 1);
    }
}
