//! Moving the focus, the selections and what the views show.

use super::{App, Effect, Focus, cycle};
use crate::layout::Panel;
use crate::reviews;
use crate::scrolling::Scroll;
use crate::search::Match;

/// A move of the focus, of a selection or of what a view shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Navigation {
    PrevItem,
    NextItem,
    PrevBlock,
    NextBlock,
    JumpToBlock(Panel),
    TogglePanel,
    Select(Move),
    ScrollUpMain,
    ScrollDownMain,
    ScrollLeft,
    ScrollRight,
    FocusMainView,
    Return,
    NextScreenMode,
    PrevScreenMode,
    /// Goes back from the files of a commit or a pull request.
    CloseFiles,
    NextTab,
    PrevTab,
    CloseRemote,
    CloseBranchCommits,
    /// A move through the focused command log.
    LeaveCommandLog,
    /// Opens the prompt that filters or searches what has focus.
    StartSearch,
}

impl Navigation {
    pub(super) fn description(self) -> Option<&'static str> {
        Some(match self {
            Navigation::PrevItem
            | Navigation::NextItem
            | Navigation::PrevBlock
            | Navigation::NextBlock
            | Navigation::JumpToBlock(_)
            | Navigation::Select(Move::Match(_)) => return None,
            Navigation::TogglePanel => "Switch diff pane",
            Navigation::Select(Move::PrevHunk) => "Go to previous hunk",
            Navigation::Select(Move::NextHunk) => "Go to next hunk",
            Navigation::Select(Move::PrevFile) => "Go to previous file",
            Navigation::Select(Move::NextFile) => "Go to next file",
            Navigation::Select(Move::ToggleHunk) => "Toggle hunk selection",
            Navigation::Select(Move::ToggleRange) => "Toggle range select",
            Navigation::Select(Move::ExtendUp) => "Range select up",
            Navigation::Select(Move::ExtendDown) => "Range select down",
            Navigation::Select(Move::PrevPage) => "Previous page",
            Navigation::Select(Move::NextPage) => "Next page",
            Navigation::Select(Move::Top) => "Scroll to top",
            Navigation::Select(Move::Bottom) => "Scroll to bottom",
            Navigation::ScrollUpMain => "Scroll up main window",
            Navigation::ScrollDownMain => "Scroll down main window",
            Navigation::ScrollLeft => "Scroll left",
            Navigation::ScrollRight => "Scroll right",
            Navigation::FocusMainView => "Focus main view",
            Navigation::Return
            | Navigation::LeaveCommandLog
            | Navigation::CloseRemote
            | Navigation::CloseBranchCommits
            | Navigation::CloseFiles => "Cancel",
            Navigation::NextScreenMode => "Next screen mode (normal/half/fullscreen)",
            Navigation::PrevScreenMode => "Prev screen mode",
            Navigation::NextTab => "Next tab",
            Navigation::PrevTab => "Previous tab",
            Navigation::StartSearch => "Search the current view by text",
        })
    }

    /// How it scrolls a view `page` rows tall that has nothing to select, if it moves.
    pub(super) fn scroll(self, page: usize) -> Option<Scroll> {
        Some(match self {
            Navigation::PrevItem => Scroll::Up(1),
            Navigation::NextItem => Scroll::Down(1),
            Navigation::Select(Move::PrevPage) => Scroll::Up(page),
            Navigation::Select(Move::NextPage) => Scroll::Down(page),
            Navigation::Select(Move::Top) => Scroll::Up(usize::MAX),
            Navigation::Select(Move::Bottom) => Scroll::Down(usize::MAX),
            _ => return None,
        })
    }
}

/// A move of the selection in the focused diff pane.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Move {
    PrevHunk,
    NextHunk,
    PrevFile,
    NextFile,
    ToggleHunk,
    ToggleRange,
    ExtendUp,
    ExtendDown,
    PrevPage,
    NextPage,
    Top,
    Bottom,
    Match(Match),
}

impl App {
    pub(super) fn navigate(&mut self, action: Navigation) -> Vec<Effect> {
        if self.focus == Focus::CommandLog {
            let height = usize::from(self.command_log_height());
            if let Some(scroll) = action.scroll(height) {
                self.command_log.scroll(scroll, height);
                return vec![];
            }
        }
        match action {
            Navigation::PrevItem
            | Navigation::NextItem
            | Navigation::Select(Move::Top | Move::Bottom)
                if self.main_focused() && self.review_page() == Some(reviews::Tab::Comments) =>
            {
                self.step_through_review(action)
            }
            Navigation::PrevItem | Navigation::NextItem | Navigation::Select(_)
                if self.main_focused() && self.review_page().is_some() =>
            {
                return self.scroll_review_page(action);
            }
            Navigation::PrevItem | Navigation::NextItem if self.main_focused() => {
                return self.step_in_pane(action == Navigation::NextItem);
            }
            Navigation::Select(to) if !self.main_focused() => return self.select_in_panel(to),
            Navigation::Select(to) => return self.select_in_pane(to),
            Navigation::PrevItem | Navigation::NextItem => {
                return self.step_in_panel(action == Navigation::NextItem);
            }
            Navigation::PrevBlock | Navigation::NextBlock => {
                let forward = action == Navigation::NextBlock;
                return self.focus_side_panel(cycle(&Panel::ALL, self.focused, forward));
            }
            // As lazygit, only from the panel itself: from the main view, it goes back to it.
            Navigation::JumpToBlock(panel)
                if panel == self.focused
                    && !self.main_focused()
                    && self.config.gui.switch_tabs_with_panel_jump_keys
                    && self.view(panel).switches_tabs() =>
            {
                return self.switch_tab(true);
            }
            Navigation::JumpToBlock(panel) => return self.focus_side_panel(panel),
            Navigation::FocusMainView => return self.focus_pane(self.main_view_pane()),
            Navigation::TogglePanel => self.switch_pane(),
            // As lazygit, escape ends a range before it leaves.
            Navigation::Return | Navigation::CloseBranchCommits | Navigation::CloseFiles
                if !self.main_focused()
                    && self
                        .list(self.focused)
                        .is_some_and(|list| list.range.is_some()) =>
            {
                if let Some(list) = self.list_mut(self.focused) {
                    list.range = None;
                }
                return self.show_selected_diff();
            }
            // Then a filter.
            Navigation::Return
            | Navigation::CloseBranchCommits
            | Navigation::CloseFiles
            | Navigation::CloseRemote
                if let Some(searched) = self.searched()
                    && self.filter(searched).is_some() =>
            {
                return self.set_filter(searched, "", false);
            }
            Navigation::StartSearch => return self.start_search(),
            Navigation::Return if !self.main_focused() && self.mode().is_some() => {
                return self.reset_mode();
            }
            Navigation::Return if !self.main_focused() => return self.return_to_parent(),
            Navigation::Return if self.review_page().is_some() => return self.leave_main(),
            Navigation::Return => return self.leave_selection(),
            Navigation::NextScreenMode | Navigation::PrevScreenMode => {
                return self.change_screen_mode(action == Navigation::NextScreenMode);
            }
            Navigation::ScrollUpMain | Navigation::ScrollDownMain => {
                return self.scroll_main(action == Navigation::ScrollDownMain);
            }
            Navigation::ScrollLeft => self.scroll_sideways(usize::saturating_sub),
            Navigation::ScrollRight => self.scroll_sideways(usize::saturating_add),
            Navigation::CloseFiles => return self.close_files(),
            Navigation::NextTab | Navigation::PrevTab => {
                return self.switch_tab(action == Navigation::NextTab);
            }
            Navigation::LeaveCommandLog => self.leave_command_log(),
            Navigation::CloseRemote => {
                self.remote_branches = None;
                return self.show_selected_diff();
            }
            Navigation::CloseBranchCommits => {
                self.branch_commits = None;
                return self.show_selected_diff();
            }
        }
        vec![]
    }
}
