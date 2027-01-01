//! The diffs of the main window's panes, and what decides which they show and how.

use std::collections::HashMap;

use poorgit_core::{CountedDiff, CountedLines, DiffRange, FileLineCounts, Source};
use poorgit_diff::selection;
use poorgit_git::LineCounts;

use crate::app::{DiffRequest, Effect};
use crate::merge_conflicts::{Conflicts, MergeView};
use crate::pane::{DiffPane, PaneId};

/// Where the selection carries on once what it covered has been staged: at the change in its
/// place, as the diff renders again.
#[derive(Debug)]
struct CarryOn {
    ordinal: usize,
    mode: selection::Mode,
    /// Each pane's swaps once the refresh after staging has asked for its re-render; `None`
    /// until then.
    swaps: Option<[u64; 2]>,
}

/// Which sides of a diff have changes.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct Sides {
    unstaged: bool,
    staged: bool,
}

/// The log of all branches, which the status panel shows once asked to until another panel has
/// focus.
#[derive(Debug, Default)]
pub struct AllBranchesLog {
    /// Which of the commands shows it.
    index: usize,
    is_asked_for: bool,
}

impl AllBranchesLog {
    pub fn index(&self) -> usize {
        self.index
    }

    pub fn is_asked_for(&self) -> bool {
        self.is_asked_for
    }

    pub fn ask_for(&mut self) {
        self.is_asked_for = true;
    }

    /// Goes on to the next of the `count` commands that show it, or the previous.
    pub fn cycle(&mut self, backward: bool, count: usize) {
        let step = if backward { count - 1 } else { 1 };
        self.index = (self.index + step) % count;
    }

    /// Goes back to what the status panel shows without being asked.
    pub fn leave(&mut self) {
        self.is_asked_for = false;
    }
}

/// Which of `git.diffRenderers` draws the diffs.
#[derive(Default)]
pub struct RendererChoice {
    /// The one that `|` has picked.
    picked: usize,
    /// The one to go back to when the main pane loses focus, after taking focus switched to
    /// `git.focusedDiffRenderer`; `None` once the user cycles.
    browsing: Option<usize>,
    /// What each one's probe found.
    speaks_osc1717: HashMap<usize, bool>,
}

impl RendererChoice {
    pub fn picked(&self) -> usize {
        self.picked
    }

    /// Takes in what the probe of `renderer` found.
    pub fn probed(&mut self, renderer: usize, speaks: bool) {
        self.speaks_osc1717.insert(renderer, speaks);
    }

    pub fn speaks_osc1717(&self, renderer: usize) -> bool {
        self.speaks_osc1717.get(&renderer) == Some(&true)
    }

    /// Whether taking focus has switched it.
    pub fn is_switched(&self) -> bool {
        self.browsing.is_some()
    }

    /// Switches to `focused` until the main pane loses focus.
    pub fn switch_to(&mut self, focused: usize) {
        self.browsing = Some(self.picked);
        self.picked = focused;
    }

    /// Goes back to the one being browsed with, if taking focus switched it.
    pub fn switch_back(&mut self) {
        if let Some(browsing) = self.browsing.take() {
            self.picked = browsing;
        }
    }

    /// Picks the one `step` on from it among `count`.
    pub fn cycle(&mut self, step: usize, count: usize) {
        self.picked = (self.picked + step) % count;
        self.browsing = None;
    }
}

pub struct Diffs {
    /// The selected node's unstaged changes, or the only diff shown.
    main: DiffPane,
    /// Its staged changes.
    secondary: DiffPane,
    /// Which sides of the selected node have changes.
    sides: Sides,
    conflicts: Conflicts,
    carry_on: Option<CarryOn>,
    line_counts: CountedLines,
    /// The commits between which the changes to generated files are shown too.
    generated_shown: Option<DiffRange>,
    /// The main window's width when the diff was last asked for.
    width: u16,
    pub renderer: RendererChoice,
    pub all_branches_log: AllBranchesLog,
}

impl Default for Diffs {
    fn default() -> Self {
        Self {
            main: DiffPane::new(PaneId::Main),
            secondary: DiffPane::new(PaneId::Secondary),
            sides: Sides::default(),
            conflicts: Conflicts::default(),
            carry_on: None,
            line_counts: CountedLines::default(),
            generated_shown: None,
            width: 0,
            renderer: RendererChoice::default(),
            all_branches_log: AllBranchesLog::default(),
        }
    }
}

impl Diffs {
    pub fn main(&self) -> &DiffPane {
        &self.main
    }

    pub fn main_mut(&mut self) -> &mut DiffPane {
        &mut self.main
    }

    pub fn pane(&self, pane: PaneId) -> &DiffPane {
        match pane {
            PaneId::Main => &self.main,
            PaneId::Secondary => &self.secondary,
        }
    }

    pub fn pane_mut(&mut self, pane: PaneId) -> &mut DiffPane {
        match pane {
            PaneId::Main => &mut self.main,
            PaneId::Secondary => &mut self.secondary,
        }
    }

    /// Whether the side of the selected node that `pane` is for has changes.
    pub fn has_changes(&self, pane: PaneId) -> bool {
        match pane {
            PaneId::Main => self.sides.unstaged,
            PaneId::Secondary => self.sides.staged,
        }
    }

    /// Takes note of the main window's `width`, which the diffs are about to be laid out to.
    pub fn lay_out_to(&mut self, width: u16) {
        self.width = width;
    }

    pub fn is_laid_out_to(&self, width: u16) -> bool {
        self.width == width
    }

    /// Goes back to the start of the lines, as the focus moves.
    pub fn scroll_to_start_of_lines(&mut self) {
        self.main.scroll_to_start_of_lines();
        self.secondary.scroll_to_start_of_lines();
        if let Some(merge) = self.conflicts.shown_mut() {
            merge.scroll_to_start_of_lines();
        }
    }

    /// The repository may have changed, and with it what the renders under way are of.
    pub fn refreshed(&mut self) {
        self.main.refreshed();
        self.secondary.refreshed();
    }

    /// Shows nothing in either pane.
    pub fn clear(&mut self) -> Vec<Effect> {
        let mut effects = self.main.clear();
        effects.extend(self.secondary.clear());
        effects
    }

    /// Leaves the main pane as the only one shown, for the diff of something without sides.
    pub fn show_main_only(&mut self) -> Vec<Effect> {
        self.sides = Sides {
            unstaged: true,
            staged: false,
        };
        self.secondary.clear()
    }

    /// Takes note of which sides of the files selected have changes, as their diff is shown.
    pub fn show_sides(&mut self, unstaged: bool, staged: bool) {
        self.conflicts.stop_showing();
        self.sides = Sides { unstaged, staged };
    }

    /// Makes way for the conflicts of the file at `path`, which are still to be read.
    pub fn await_conflicts(&mut self, path: &str) -> Vec<Effect> {
        if (self.conflicts.shown()).is_some_and(|merge| merge.picker.path != path) {
            self.conflicts.stop_showing();
        }
        self.sides = Sides {
            unstaged: true,
            staged: false,
        };
        self.clear()
    }

    /// Shows the conflicts in `content`, read from the file at `path`, in a view `page` rows tall,
    /// and says whether it has any.
    pub fn conflicts_read(
        &mut self,
        path: String,
        content: String,
        marker_size: usize,
        page: usize,
    ) -> bool {
        self.conflicts.read(path, content, marker_size, page)
    }

    /// The conflicts shown in place of a file's diff.
    pub fn merge(&self) -> Option<&MergeView> {
        self.conflicts.shown()
    }

    pub fn merge_mut(&mut self) -> Option<&mut MergeView> {
        self.conflicts.shown_mut()
    }

    /// Whether the file at `path` was found to have no conflict markers left.
    pub fn is_unmarked(&self, path: &str) -> bool {
        self.conflicts.is_unmarked(path)
    }

    /// Has a file with no conflict markers looked at again, as it may have some by now.
    pub fn forget_unmarked(&mut self) {
        self.conflicts.forget_unmarked();
    }

    /// Renders `request` in the main pane, a view `page` rows tall, and counts its lines.
    pub fn render_in_main(&mut self, request: DiffRequest, page: usize) -> Vec<Effect> {
        let counting = self.line_counts.want(&request).map(Effect::Core);
        let mut effects: Vec<Effect> = counting.into_iter().collect();
        effects.extend(self.main.render(request, page));
        effects
    }

    /// Takes in how many lines `diff` changes.
    pub fn lines_counted(&mut self, diff: &CountedDiff, counts: FileLineCounts) {
        self.line_counts.counted(diff, counts);
    }

    /// How many lines the diff in `pane` adds and deletes, once they are counted.
    pub fn line_counts(&self, pane: PaneId) -> Option<LineCounts> {
        self.line_counts.of(self.pane(pane).latest_request()?)
    }

    /// Whether the diff of `source` leaves out the changes to generated files.
    pub fn hides_generated(&self, source: &Source) -> bool {
        (source.range()).is_some_and(|range| self.generated_shown.as_ref() != Some(&range))
    }

    /// Shows the changes to generated files in the diff that the main pane has, or leaves them out
    /// again, and says whether it is one that leaves them out.
    pub fn toggle_generated(&mut self) -> bool {
        let Some(range) = (self.main.latest_request()).and_then(|request| request.source.range())
        else {
            return false;
        };
        self.generated_shown =
            Some(range).filter(|range| self.generated_shown.as_ref() != Some(range));
        true
    }

    /// Whether what was staged last is still to land.
    pub fn is_carrying_on(&self) -> bool {
        self.carry_on.is_some()
    }

    /// Remembers the place among the changes of `pane` of the row `from`, or else of the first
    /// one selected, for the selection to carry on there once the changes selected are gone.
    pub fn carry_on_from(&mut self, pane: PaneId, from: Option<usize>) {
        let pane = self.pane(pane);
        self.carry_on = pane.selection().map(|selection| {
            let mode = selection.carried_mode();
            let from = from.unwrap_or(selection.rows().start);
            CarryOn {
                ordinal: selection::change_ordinal(&pane.select_rows(), from, mode),
                mode,
                swaps: None,
            }
        });
    }

    /// Leaves the selection as it is, as nothing was staged.
    pub fn stop_carrying_on(&mut self) {
        self.carry_on = None;
    }

    /// Has the selection carry on in the renders under way, which show what staging did.
    pub fn carry_on_in_latest(&mut self) {
        let swaps = [&self.main, &self.secondary].map(DiffPane::swaps_before_latest);
        if let Some(carry_on) = &mut self.carry_on {
            carry_on.swaps.get_or_insert(swaps);
        }
    }

    /// Once the focused `pane`, `page` rows tall, shows the diff as staging left it, puts the
    /// selection on the change that took the place of the one staged.
    pub fn carry_on_in(&mut self, pane: PaneId, page: usize) -> Vec<Effect> {
        let Some(CarryOn {
            ordinal,
            mode,
            swaps: Some(swaps),
        }) = self.carry_on
        else {
            return vec![];
        };
        let index = match pane {
            PaneId::Main => 0,
            PaneId::Secondary => 1,
        };
        let current = self.pane(pane);
        let Some(rendering) = current.shown().filter(|_| current.swaps() > swaps[index]) else {
            return vec![];
        };
        if !selection::is_change_read(&current.select_rows(), ordinal, mode, rendering.done) {
            let rows = 2 * rendering.height().max(page);
            return vec![Effect::ReadRender { pane, rows }];
        }
        self.carry_on = None;
        self.pane_mut(pane).select_change(ordinal, mode, page)
    }
}
