//! The keys of what has focus, the hints that name them, and why one is refused.

use std::collections::HashSet;

use poorgit_core::rules;
use poorgit_diff::selection;
use poorgit_filetree::Layout;
use poorgit_git::{CommitStatus, File, StashKind};

use super::committing::rebase_command;
use super::{
    Action, App, LogMove, MergeKey, Mode, Move, NO_BRANCH_CHECKED_OUT, NO_COMMENTS,
    NO_PULL_REQUEST, View,
};
use crate::keybindings::{Key, Keybinding};
use crate::layout::Panel;
use crate::list::ListState;
use crate::pane::PaneId;
use crate::popup::{Chosen, Menu, MenuItem, Popup};
use crate::reviews;
use crate::search::Searched;

/// A key a view takes: its binding, the action it takes, and the options bar's name for it if
/// the bar names it.
type ViewKey<'a> = (&'a Keybinding, Action, Option<&'static str>);

/// Keys with the action each takes, in the order they are looked up.
type Bindings<'a> = Vec<(&'a Keybinding, Action)>;

impl App {
    /// The select toggle's hint in the options bar while a diff pane has a selection: what it
    /// does, or where the renderer states entities, which of its three ways the selection is
    /// made.
    pub fn select_mode_hint(&self) -> Option<&'static str> {
        let pane = self.pane(self.focused_pane);
        let mode = pane.selection.filter(|_| self.main_focused)?.mode;
        Some(match mode {
            _ if !selection::has_entities(&pane.select_rows()) => match mode {
                selection::Mode::Hunk { .. } => "Select line-by-line",
                _ => "Select hunks",
            },
            selection::Mode::Hunk {
                blocks: selection::Blocks::Entities,
                ..
            } => "Selecting entities",
            selection::Mode::Hunk { .. } => "Selecting change units",
            _ => "Selecting lines",
        })
    }

    /// What `key` does, as lazygit looks it up: the focused panel's keys before the universal ones.
    pub(super) fn action(&self, key: &Key) -> Option<Action> {
        let (focused, universal) = self.bindings();
        focused
            .into_iter()
            .chain(universal)
            .find(|(binding, _)| binding.contains(key))
            .map(|(_, action)| action)
    }

    /// The keys of what has focus, and the universal keys, with what each does.
    pub(super) fn bindings(&self) -> (Bindings<'_>, Bindings<'_>) {
        let focused = (self.focused_keys().into_iter())
            .map(|(binding, action, _)| (binding, action))
            .collect();
        let universal = &self.config.keybinding.universal;
        let universal = [
            (&universal.quit, Action::Quit),
            (&universal.prev_item, Action::PrevItem),
            (&universal.next_item, Action::NextItem),
            (&universal.prev_page, Action::Select(Move::PrevPage)),
            (&universal.next_page, Action::Select(Move::NextPage)),
            (&universal.goto_top, Action::Select(Move::Top)),
            (&universal.goto_bottom, Action::Select(Move::Bottom)),
            (&universal.prev_block, Action::PrevBlock),
            (&universal.next_block, Action::NextBlock),
            (&universal.scroll_up_main, Action::ScrollUpMain),
            (&universal.scroll_down_main, Action::ScrollDownMain),
            (&universal.scroll_left, Action::ScrollLeft),
            (&universal.scroll_right, Action::ScrollRight),
            (&universal.refresh, Action::Refresh),
            (&universal.undo, Action::Undo),
            (&universal.redo, Action::Redo),
            (&universal.push, Action::Push),
            (&universal.pull, Action::Pull),
            (&universal.focus_main_view, Action::FocusMainView),
            (&universal.create_rebase_options_menu, Action::RebaseOptions),
            (&universal.extras_menu, Action::CommandLogMenu),
            (&universal.queue_menu, Action::QueueMenu),
            (&universal.start_search, Action::StartSearch),
            (&universal.create_patch_options_menu, Action::PatchOptions),
            (&universal.return_, Action::Return),
            (&universal.option_menu, Action::KeybindingsMenu),
            (&universal.cycle_diff_renderers, Action::CycleDiffRenderers),
            (
                &universal.cycle_diff_renderers_reverse,
                Action::CycleDiffRenderersReverse,
            ),
            (
                &universal.increase_context_in_diff_view,
                Action::ChangeContext(1),
            ),
            (
                &universal.decrease_context_in_diff_view,
                Action::ChangeContext(-1),
            ),
            (
                &universal.toggle_whitespace_in_diff_view,
                Action::ToggleWhitespace,
            ),
            (
                &universal.toggle_generated_in_diff_view,
                Action::ToggleGenerated,
            ),
            (&universal.next_screen_mode, Action::NextScreenMode),
            (&universal.prev_screen_mode, Action::PrevScreenMode),
        ];
        let jumps = universal_jumps(&self.config.keybinding.universal.jump_to_block);
        (focused, universal.into_iter().chain(jumps).collect())
    }

    /// The keys what has focus takes, those the options bar names first, in the order it names
    /// them.
    fn focused_keys(&self) -> Vec<ViewKey<'_>> {
        let mut focused = if self.command_log.focused {
            self.command_log_keys()
        } else if !self.main_focused {
            self.view_keys(self.view(self.focused))
        } else if let Some(tab) = self.review_page() {
            self.review_page_keys(tab)
        } else if self.shown_merge().is_some() {
            let beneath = self.pane_keys().into_iter();
            (self.merge_keys().into_iter())
                .chain(beneath.map(|(binding, action, _)| (binding, action, None)))
                .collect()
        } else {
            self.pane_keys()
        };
        focused.retain(|(_, action, _)| self.offers(*action));
        focused
    }

    fn command_log_keys(&self) -> Vec<ViewKey<'_>> {
        let universal = &self.config.keybinding.universal;
        [
            (&universal.prev_item, LogMove::Up),
            (&universal.next_item, LogMove::Down),
            (&universal.prev_page, LogMove::PageUp),
            (&universal.next_page, LogMove::PageDown),
            (&universal.goto_top, LogMove::Top),
            (&universal.goto_bottom, LogMove::Bottom),
        ]
        .map(|(binding, to)| (binding, Action::ScrollCommandLog(to), None))
        .into_iter()
        .chain([(&universal.return_, Action::LeaveCommandLog, None)])
        .collect()
    }

    fn merge_keys(&self) -> [ViewKey<'_>; 10] {
        let keys = &self.config.keybinding;
        let universal = &keys.universal;
        [
            (&universal.select, MergeKey::PickHunk, Some("Pick hunk")),
            (
                &keys.main.pick_both_hunks,
                MergeKey::PickBoth,
                Some("Pick both hunks"),
            ),
            (
                &universal.prev_item,
                MergeKey::PrevHunk,
                Some("Previous hunk"),
            ),
            (&universal.next_item, MergeKey::NextHunk, Some("Next hunk")),
            (
                &keys.main.prev_hunk,
                MergeKey::PrevConflict,
                Some("Previous conflict"),
            ),
            (
                &keys.main.next_hunk,
                MergeKey::NextConflict,
                Some("Next conflict"),
            ),
            (&universal.undo, MergeKey::Undo, Some("Undo")),
            (&universal.edit, MergeKey::Edit, Some("Edit file")),
            (&universal.open_file, MergeKey::OpenFile, None),
            (
                &keys.files.open_merge_options,
                MergeKey::Options,
                Some("View merge conflict options"),
            ),
        ]
        .map(|(binding, key, hint)| (binding, Action::Merge(key), hint))
    }

    /// The keys of `tab`, shown in place of a pull request's diff.
    fn review_page_keys(&self, tab: reviews::Tab) -> Vec<ViewKey<'_>> {
        let keys = &self.config.keybinding;
        let universal = &keys.universal;
        let of_comments = [
            (&keys.main.comment, Action::Comment, Some("Reply")),
            (&universal.go_into, Action::GoToComment, Some("Go to lines")),
            (
                &universal.remove,
                Action::DeleteComment,
                Some("Delete comment"),
            ),
        ];
        of_comments
            .into_iter()
            .filter(|_| tab == reviews::Tab::Comments)
            .chain([
                (&universal.next_tab, Action::NextTab, Some("Next tab")),
                (&universal.prev_tab, Action::PrevTab, None),
                (
                    &keys.branches.submit_review,
                    Action::SubmitReview,
                    Some("Submit review"),
                ),
                (
                    &keys.branches.merge_pull_request,
                    Action::MergePullRequest,
                    Some("Merge"),
                ),
                (
                    &keys.branches.open_pull_request_in_browser,
                    Action::OpenPullRequest,
                    Some("Open in browser"),
                ),
            ])
            .collect()
    }

    /// The keys of a focused diff pane.
    fn pane_keys(&self) -> Vec<ViewKey<'_>> {
        let keys = &self.config.keybinding;
        let universal = &keys.universal;
        let pane = self.pane(self.focused_pane);
        let selects = pane.selection.is_some();
        let of_files = self.diffs_files();
        let of_patch = self.patch_source(PaneId::Main).is_some();
        let of_commits = self.shows_commit_diff();
        let has_entities = selection::has_entities(&pane.select_rows());
        let has_consumers = has_entities
            && (pane.shown.as_ref())
                .and_then(|shown| shown.diff.request.renderer)
                .and_then(|renderer| self.config.git.diff_renderers.get(renderer))
                .is_some_and(|renderer| !renderer.consumers_command.trim().is_empty());
        let named = |action, is_named: bool| is_named.then(|| self.describe(action)).flatten();

        let mut pane_keys = vec![(
            &universal.toggle_panel,
            Action::TogglePanel,
            (self.shows(PaneId::Secondary)).then_some("Switch diff pane"),
        )];
        if self.is_reviewing() {
            pane_keys.push((
                &universal.go_into,
                Action::ReadComments,
                selects.then_some("Read comments"),
            ));
            if self.view(self.focused) == View::ReviewFiles {
                pane_keys.push((
                    &universal.select,
                    Action::ToggleFileViewed,
                    Some("Toggle viewed"),
                ));
            }
            pane_keys.extend([
                (
                    &keys.main.comment,
                    Action::Comment,
                    selects.then_some("Comment"),
                ),
                (
                    &universal.remove,
                    Action::DeleteComment,
                    selects.then_some("Delete comment"),
                ),
            ]);
        }
        pane_keys.push((
            &keys.main.toggle_select_hunk,
            Action::Select(Move::ToggleHunk),
            self.select_mode_hint(),
        ));
        if self.is_reviewing() {
            pane_keys.extend([
                (
                    &keys.branches.submit_review,
                    Action::SubmitReview,
                    selects.then_some("Submit review"),
                ),
                (
                    &keys.branches.merge_pull_request,
                    Action::MergePullRequest,
                    None,
                ),
            ]);
        }
        if self.view(self.focused) != View::ReviewFiles {
            pane_keys.push((
                &universal.select,
                Action::Stage,
                named(Action::Stage, of_files || of_patch),
            ));
        }
        if of_files || of_patch || of_commits {
            // In the staged pane it does what staging's key does.
            let discards = self.focused_pane == PaneId::Main;
            pane_keys.push((
                &universal.remove,
                Action::DiscardLines,
                named(Action::DiscardLines, discards),
            ));
        }
        pane_keys.extend([
            (
                &keys.main.stage_entity,
                Action::StageEntity,
                named(Action::StageEntity, of_files && has_entities),
            ),
            (
                &keys.main.stage_change_unit,
                Action::StageChangeUnit,
                named(Action::StageChangeUnit, of_files && has_entities),
            ),
            (
                &keys.main.show_consumers,
                Action::ShowConsumers,
                has_consumers.then_some("Show consumers"),
            ),
        ]);
        if !self.is_reviewing() {
            pane_keys.push((
                &keys.main.comment,
                Action::Comment,
                Some("Comment to agent"),
            ));
        }
        pane_keys.push((&universal.edit, Action::EditLine, None));
        pane_keys.extend(
            [
                (&keys.main.prev_hunk, Move::PrevHunk),
                (&keys.main.next_hunk, Move::NextHunk),
                (&keys.main.prev_file, Move::PrevFile),
                (&keys.main.next_file, Move::NextFile),
                (&universal.toggle_range_select, Move::ToggleRange),
                (&universal.range_select_up, Move::ExtendUp),
                (&universal.range_select_down, Move::ExtendDown),
            ]
            .map(|(binding, to)| (binding, Action::Select(to), None)),
        );
        if of_files {
            // As in lazygit, the files' diff commits as the files panel does.
            let commit_keys = self.commit_keys();
            pane_keys.extend(commit_keys.map(|(binding, action, _)| (binding, action, None)));
        }
        if self.review_tab().is_some() {
            pane_keys.extend([
                (&universal.next_tab, Action::NextTab, None),
                (&universal.prev_tab, Action::PrevTab, None),
            ]);
        }
        if of_commits {
            pane_keys.push((
                &keys.commits.open_pull_request_in_browser,
                Action::OpenPullRequestAtLine,
                None,
            ));
        }
        pane_keys
    }

    /// Whether the key of `action` is for it: with a rebase or merge under way, the one that merges
    /// a pull request is for the options of that.
    fn offers(&self, action: Action) -> bool {
        action != Action::MergePullRequest || self.operation.is_none()
    }

    /// What the keybindings menu calls `action` where focus is now.
    pub fn describe(&self, action: Action) -> Option<&'static str> {
        let staged = self.focused_pane == PaneId::Secondary;
        match action {
            Action::Return
            | Action::CloseRemote
            | Action::CloseBranchCommits
            | Action::CloseFiles => self.escape_hint().or(action.description()),
            Action::Stage if self.patch_source(PaneId::Main).is_some() => {
                Some("Toggle lines in patch")
            }
            Action::Stage | Action::DiscardLines if staged => Some("Unstage"),
            Action::DiscardLines if !self.diffs_files() => Some("Remove lines from commit"),
            Action::StageEntity if staged => Some("Unstage entity"),
            Action::StageChangeUnit if staged => Some("Unstage change unit"),
            Action::ToggleTreeView => match self.next_layout() {
                Some(Layout::Tree) => Some("Show file tree"),
                Some(Layout::Flat) => Some("Show flat list"),
                Some(Layout::Ordered) => Some("Show dependency order"),
                None => action.description(),
            },
            Action::StartSearch if self.searched().is_some_and(Searched::is_filtered) => {
                Some("Filter the current view by text")
            }
            _ => action.description(),
        }
    }

    /// lazygit's keybindings menu: the keys of what has focus, the universal ones, and the
    /// moves among them, each section without repeats; picking one does what it does.
    pub(super) fn open_keybindings_menu(&mut self) {
        let (focused, universal) = self.bindings();
        let (focused_moves, local): (Vec<_>, Vec<_>) = focused
            .into_iter()
            .partition(|(_, action)| action.navigates());
        let (universal_moves, global): (Vec<_>, Vec<_>) = universal
            .into_iter()
            .partition(|(_, action)| action.navigates());
        let navigation = focused_moves.into_iter().chain(universal_moves).collect();
        let mut items = Vec::new();
        for (section, bindings) in [
            ("Local", local),
            ("Global", global),
            ("Navigation", navigation),
        ] {
            let mut described = HashSet::new();
            for (binding, action) in bindings {
                let Some(label) = self.describe(action) else {
                    continue;
                };
                if !described.insert(label) {
                    continue;
                }
                let then = match self.refusal(action) {
                    Some(why) => Chosen::Refused(why.into()),
                    None => Chosen::Act(action),
                };
                items.push(MenuItem {
                    label: label.into(),
                    keys: binding.0.clone(),
                    then,
                    section: Some(section),
                });
            }
        }
        self.open(Popup::Menu(Menu {
            title: "Keybindings".into(),
            items: items.into(),
            left: 0,
            filters_as_typed: true,
        }));
    }

    /// The options bar's names for the keys of what has focus, with their bindings, left out where
    /// they wouldn't do anything, as lazygit leaves out disabled ones.
    pub fn focused_hints(&self) -> Vec<(&'static str, &Keybinding)> {
        if self.command_log.focused {
            return Vec::new();
        }
        let selects_nothing = !self.main_focused && self.list_len(self.focused) == 0;
        let names_escape = !self.main_focused || self.shown_merge().is_none();
        self.focused_keys()
            .into_iter()
            .filter_map(|(binding, action, hint)| Some((hint?, binding, action)))
            .filter(|(_, _, action)| !(selects_nothing && action.needs_selection()))
            .filter(|(_, _, action)| self.refusal(*action).is_none())
            .map(|(hint, binding, _)| (hint, binding))
            .chain(
                self.escape_hint()
                    .filter(|_| names_escape)
                    .map(|hint| (hint, &self.config.keybinding.universal.return_)),
            )
            .collect()
    }

    /// What escape does in the focused side panel or diff pane, as lazygit's `EscapeDescription`.
    pub fn escape_hint(&self) -> Option<&'static str> {
        const DISMISS_RANGE: &str = "Dismiss range select";
        if self.main_focused {
            let selection = self.pane(self.focused_pane).selection;
            let selection = selection.filter(|_| self.review_page().is_none());
            return Some(match selection.map(|selection| selection.mode) {
                Some(selection::Mode::Range { .. }) => DISMISS_RANGE,
                Some(selection::Mode::Hunk {
                    user_enabled: true, ..
                }) => "Select line-by-line",
                _ => "Exit back to side panel",
            });
        }
        if self
            .list(self.focused)
            .is_some_and(|list| list.range.is_some())
        {
            return Some(DISMISS_RANGE);
        }
        match self.view(self.focused) {
            view if view.is_subview() => Some("Exit subview"),
            _ => match self.mode() {
                Some(Mode::MarkedBase) => Some("Cancel marked base commit"),
                Some(Mode::Copied) => Some("Reset copied commits"),
                None => (!self.parent_repos.is_empty()).then_some("Back to parent repo"),
            },
        }
    }

    /// Whether escape goes back from what `panel` shows to what that was opened from.
    pub fn goes_back(&self, panel: Panel) -> bool {
        let view = self.view(panel);
        let searched = Searched::View(view);
        view.is_subview()
            && self.focused == panel
            && !self.main_focused
            && !self.command_log.focused
            && self.list(panel).is_none_or(|list| list.range.is_none())
            && self.filter(searched).is_none()
            && self.search(searched).is_none()
    }

    /// The keys committing the staged changes take, the first named in the options bar.
    fn commit_keys(&self) -> [ViewKey<'_>; 4] {
        let keys = &self.config.keybinding.files;
        [
            (&keys.commit_changes, Action::CommitChanges, Some("Commit")),
            (
                &keys.commit_changes_without_hook,
                Action::CommitWithoutHooks,
                None,
            ),
            (&keys.amend_last_commit, Action::AmendLastCommit, None),
            (
                &keys.commit_changes_with_editor,
                Action::CommitInEditor,
                None,
            ),
        ]
    }

    /// The keys `view` takes while its panel has focus, those the options bar names first, in
    /// the order it names them.
    fn view_keys(&self, view: View) -> Vec<ViewKey<'_>> {
        let keys = &self.config.keybinding;
        let universal = &keys.universal;
        let mut view_keys = match view {
            View::Status => return Vec::new(),
            View::Files => {
                let mut view_keys = vec![
                    (&universal.select, Action::ToggleStaged, Some("Stage")),
                    (&keys.files.toggle_staged_all, Action::ToggleStagedAll, None),
                ];
                view_keys.extend(self.commit_keys());
                view_keys.extend([
                    (&universal.edit, Action::EditFiles, Some("Edit")),
                    (
                        &keys.files.stash_all_changes,
                        Action::Stash(StashKind::Tracked),
                        Some("Stash"),
                    ),
                    (&keys.files.view_stash_options, Action::StashOptions, None),
                    (&universal.remove, Action::DiscardChanges, Some("Discard")),
                    (
                        &keys.commits.view_reset_options,
                        Action::ResetToUpstream,
                        None,
                    ),
                    (
                        &keys.files.view_reset_options,
                        Action::ResetOptions,
                        Some("Reset"),
                    ),
                    (
                        &keys.files.open_merge_options,
                        Action::MergeOptions,
                        Some("View merge conflict options"),
                    ),
                    (&universal.open_file, Action::OpenFile, None),
                    (&keys.files.toggle_tree_view, Action::ToggleTreeView, None),
                    (&keys.files.collapse_all, Action::CollapseAll, None),
                    (&keys.files.expand_all, Action::ExpandAll, None),
                    (&universal.go_into, Action::ToggleDirectory, None),
                    (&keys.files.fetch, Action::Fetch, None),
                ]);
                view_keys
            }
            View::Worktrees => vec![
                (&universal.new, Action::NewWorktree, Some("New worktree")),
                (&universal.select, Action::SwitchWorktree, Some("Switch")),
                (&universal.remove, Action::RemoveWorktree, Some("Remove")),
                (&universal.go_into, Action::SwitchWorktree, None),
            ],
            View::Submodules => vec![(&universal.go_into, Action::EnterSubmodule, Some("Enter"))],
            View::LocalBranches => vec![
                (&universal.select, Action::CheckoutBranch, Some("Checkout")),
                (&universal.new, Action::NewBranch, Some("New branch")),
                (&universal.remove, Action::DeleteBranch, Some("Delete")),
                (
                    &keys.branches.checkout_branch_by_name,
                    Action::CheckoutByName,
                    None,
                ),
                (
                    &keys.branches.checkout_previous_branch,
                    Action::CheckoutPrevious,
                    None,
                ),
                (&keys.branches.rename_branch, Action::RenameBranch, None),
                (&keys.branches.fast_forward, Action::FastForward, None),
                (
                    &keys.branches.rebase_branch,
                    Action::RebaseOntoBranch,
                    Some("Rebase"),
                ),
                (
                    &keys.branches.merge_into_current_branch,
                    Action::MergeIntoCurrentBranch,
                    Some("Merge"),
                ),
                (
                    &keys.commits.view_reset_options,
                    Action::ResetToSelected,
                    Some("Reset"),
                ),
                (
                    &keys.branches.set_upstream,
                    Action::UpstreamOptions,
                    Some("Upstream"),
                ),
                (
                    &keys.branches.create_pull_request,
                    Action::CreatePullRequest,
                    None,
                ),
                (
                    &keys.branches.view_pull_request_options,
                    Action::PullRequestOptions,
                    None,
                ),
                (
                    &keys.branches.copy_pull_request_url,
                    Action::CopyPullRequestUrl,
                    None,
                ),
                (
                    &keys.branches.open_pull_request_in_browser,
                    Action::OpenPullRequest,
                    None,
                ),
                (&universal.go_into, Action::OpenBranchCommits, None),
            ],
            View::Remotes => vec![
                (
                    &universal.go_into,
                    Action::OpenRemote,
                    Some("View branches"),
                ),
                (&universal.new, Action::NewRemote, Some("New remote")),
                (&universal.remove, Action::RemoveRemote, Some("Remove")),
                (&universal.edit, Action::EditRemote, Some("Edit")),
                (
                    &keys.branches.fetch_remote,
                    Action::FetchRemote,
                    Some("Fetch"),
                ),
            ],
            View::RemoteBranches => vec![
                (&universal.select, Action::CheckoutBranch, Some("Checkout")),
                (
                    &keys.branches.rebase_branch,
                    Action::RebaseOntoBranch,
                    Some("Rebase"),
                ),
                (
                    &keys.branches.merge_into_current_branch,
                    Action::MergeIntoCurrentBranch,
                    Some("Merge"),
                ),
                (
                    &keys.commits.view_reset_options,
                    Action::ResetToSelected,
                    None,
                ),
                (
                    &universal.remove,
                    Action::DeleteRemoteBranches,
                    Some("Delete"),
                ),
                (
                    &keys.branches.set_upstream,
                    Action::SetAsUpstream,
                    Some("Set as upstream"),
                ),
                (&universal.return_, Action::CloseRemote, None),
                (&universal.go_into, Action::OpenBranchCommits, None),
            ],
            View::BranchCommits => vec![
                (&universal.go_into, Action::OpenCommitFiles, None),
                (
                    &keys.commits.view_reset_options,
                    Action::ResetToSelected,
                    Some("Reset"),
                ),
                (
                    &keys.commits.cherry_pick_copy,
                    Action::CopyCommits,
                    Some("Copy (cherry-pick)"),
                ),
                (
                    &keys.commits.reset_cherry_pick,
                    Action::ResetCopiedCommits,
                    None,
                ),
                (&universal.return_, Action::CloseBranchCommits, None),
            ],
            View::Tags => vec![
                (&universal.select, Action::CheckoutBranch, Some("Checkout")),
                (&universal.new, Action::NewTag, Some("New tag")),
                (&universal.remove, Action::DeleteTag, Some("Delete")),
                (&keys.branches.push_tag, Action::PushTag, Some("Push tag")),
                (
                    &keys.commits.view_reset_options,
                    Action::ResetToSelected,
                    Some("Reset"),
                ),
                (&universal.go_into, Action::OpenBranchCommits, None),
            ],
            View::PullRequests => vec![
                (&universal.go_into, Action::Review, Some("Review")),
                (
                    &keys.branches.submit_review,
                    Action::SubmitReview,
                    Some("Submit review"),
                ),
                (
                    &keys.branches.merge_pull_request,
                    Action::MergePullRequest,
                    Some("Merge"),
                ),
                (
                    &keys.branches.open_pull_request_in_browser,
                    Action::OpenPullRequest,
                    Some("Open in browser"),
                ),
            ],
            View::ReviewFiles => vec![
                (
                    &universal.select,
                    Action::ToggleViewed,
                    Some("Toggle viewed"),
                ),
                (
                    &keys.branches.next_unviewed_file,
                    Action::NextUnviewed,
                    Some("Next unviewed"),
                ),
                (
                    &keys.files.toggle_tree_view,
                    Action::ToggleTreeView,
                    self.describe(Action::ToggleTreeView),
                ),
                (
                    &keys.branches.submit_review,
                    Action::SubmitReview,
                    Some("Submit review"),
                ),
                (
                    &keys.branches.merge_pull_request,
                    Action::MergePullRequest,
                    Some("Merge"),
                ),
                (
                    &keys.branches.open_pull_request_in_browser,
                    Action::OpenPullRequest,
                    Some("Open in browser"),
                ),
                (&universal.return_, Action::CloseFiles, None),
                (&keys.files.collapse_all, Action::CollapseAll, None),
                (&keys.files.expand_all, Action::ExpandAll, None),
                (&universal.go_into, Action::ToggleDirectory, None),
            ],
            View::Commits => {
                let mut view_keys = vec![
                    (
                        &keys.commits.squash_down,
                        Action::SquashDown,
                        Some("Squash"),
                    ),
                    (
                        &keys.commits.mark_commit_as_fixup,
                        Action::Fixup,
                        Some("Fixup"),
                    ),
                    (&keys.commits.rename_commit, Action::Reword, Some("Reword")),
                    (&universal.remove, Action::DropCommit, Some("Drop")),
                    (&universal.edit, Action::EditCommit, Some("Edit")),
                    (
                        &keys.commits.amend_to_commit,
                        Action::AmendTo,
                        Some("Amend"),
                    ),
                    (&universal.go_into, Action::OpenCommitFiles, None),
                    (&keys.commits.tag_commit, Action::TagCommit, None),
                    (
                        &keys.commits.open_pull_request_in_browser,
                        Action::OpenPullRequest,
                        None,
                    ),
                    (
                        &keys.commits.rename_commit_with_editor,
                        Action::RewordInEditor,
                        None,
                    ),
                    (
                        &keys.commits.set_fixup_message,
                        Action::SetFixupMessage,
                        None,
                    ),
                    (
                        &keys.commits.create_fixup_commit,
                        Action::CreateFixupCommit,
                        None,
                    ),
                    (
                        &keys.commits.squash_above_commits,
                        Action::SquashAbove,
                        None,
                    ),
                    (&keys.commits.move_down_commit, Action::MoveCommitDown, None),
                    (&keys.commits.move_up_commit, Action::MoveCommitUp, None),
                    (
                        &keys.commits.start_interactive_rebase,
                        Action::QuickStartRebase,
                        None,
                    ),
                    (
                        &keys.commits.mark_commit_as_base_for_rebase,
                        Action::MarkRebaseBase,
                        None,
                    ),
                    (
                        &keys.commits.view_reset_options,
                        Action::ResetToSelected,
                        Some("Reset"),
                    ),
                    (
                        &keys.commits.cherry_pick_copy,
                        Action::CopyCommits,
                        Some("Copy (cherry-pick)"),
                    ),
                    (&keys.commits.paste_commits, Action::PasteCommits, None),
                    (&keys.commits.revert_commit, Action::RevertCommits, None),
                    (
                        &keys.commits.reset_commit_author,
                        Action::AmendAttribute,
                        None,
                    ),
                    (
                        &keys.commits.reset_cherry_pick,
                        Action::ResetCopiedCommits,
                        None,
                    ),
                ];
                // As lazygit, the key picks a todo while rebasing, and pulls otherwise.
                if self.operation.is_some() {
                    view_keys.push((&keys.commits.pick_commit, Action::PickCommit, None));
                }
                view_keys
            }
            View::CommitFiles => vec![
                (
                    &keys.commit_files.checkout_commit_file,
                    Action::CheckoutCommitFile,
                    Some("Checkout"),
                ),
                (
                    &universal.remove,
                    Action::DiscardCommitFiles,
                    Some("Discard"),
                ),
                (&universal.edit, Action::EditFiles, Some("Edit")),
                (
                    &universal.select,
                    Action::TogglePatchFile,
                    Some("Toggle file included in patch"),
                ),
                (
                    &keys.files.toggle_tree_view,
                    Action::ToggleTreeView,
                    (self.config.git.file_orderer())
                        .and_then(|_| self.describe(Action::ToggleTreeView)),
                ),
                (&universal.open_file, Action::OpenFile, None),
                (&universal.return_, Action::CloseFiles, None),
                (&keys.files.collapse_all, Action::CollapseAll, None),
                (&keys.files.expand_all, Action::ExpandAll, None),
                (&universal.go_into, Action::ToggleDirectory, None),
                (&keys.files.toggle_staged_all, Action::TogglePatchAll, None),
            ],
            View::Reflog => vec![
                (
                    &universal.select,
                    Action::CheckoutReflogCommit,
                    Some("Checkout"),
                ),
                (&universal.go_into, Action::OpenCommitFiles, None),
                (
                    &keys.commits.view_reset_options,
                    Action::ResetToSelected,
                    Some("Reset"),
                ),
                (
                    &keys.commits.cherry_pick_copy,
                    Action::CopyCommits,
                    Some("Copy (cherry-pick)"),
                ),
                (
                    &keys.commits.reset_cherry_pick,
                    Action::ResetCopiedCommits,
                    None,
                ),
            ],
            View::Stash => vec![
                (&universal.select, Action::StashApply, Some("Apply")),
                (&keys.stash.pop_stash, Action::StashPop, Some("Pop")),
                (&universal.remove, Action::StashDrop, Some("Drop")),
                (&keys.stash.rename_stash, Action::StashRename, None),
                (&universal.go_into, Action::OpenCommitFiles, None),
            ],
        };
        if view.selects_ranges() {
            view_keys.extend([
                (
                    &universal.toggle_range_select,
                    Action::Select(Move::ToggleRange),
                    None,
                ),
                (
                    &universal.range_select_up,
                    Action::Select(Move::ExtendUp),
                    None,
                ),
                (
                    &universal.range_select_down,
                    Action::Select(Move::ExtendDown),
                    None,
                ),
            ]);
        }
        if view.switches_tabs() {
            view_keys.extend([
                (&universal.next_tab, Action::NextTab, None),
                (&universal.prev_tab, Action::PrevTab, None),
            ]);
        }
        view_keys
    }

    /// Why `action` can't be done to what is selected, which leaves its key out of the options
    /// bar.
    pub fn refusal(&self, action: Action) -> Option<&'static str> {
        let acts_on_one = matches!(
            action,
            Action::Reword
                | Action::RewordInEditor
                | Action::AmendTo
                | Action::OpenCommitFiles
                | Action::CheckoutCommitFile
                | Action::OpenFile
                | Action::TagCommit
                | Action::SetFixupMessage
                | Action::CreateFixupCommit
                | Action::ToggleDirectory
                | Action::MergeOptions
                | Action::ResetToSelected
                | Action::MarkRebaseBase
                | Action::UpstreamOptions
                | Action::SetAsUpstream
                | Action::CheckoutBranch
                | Action::NewBranch
                | Action::RenameBranch
                | Action::RebaseOntoBranch
                | Action::MergeIntoCurrentBranch
                | Action::OpenBranchCommits
                | Action::CreatePullRequest
                | Action::PullRequestOptions
                | Action::CopyPullRequestUrl
        ) || action == Action::OpenPullRequest
            && matches!(
                self.view(self.focused),
                View::LocalBranches | View::PullRequests
            );
        if acts_on_one
            && !self.main_focused
            && self
                .list(self.focused)
                .is_some_and(ListState::selects_several)
        {
            return Some("Action does not support range selection, please select a single item");
        }
        // It would overwrite the files hidden too.
        if action == Action::CheckoutCommitFile
            && self.selected_commit_file().is_none()
            && self
                .tree(View::CommitFiles)
                .is_some_and(|(tree, _)| tree.hides_files())
        {
            return Some("A directory can't be checked out while its files are filtered");
        }
        match action {
            Action::SquashDown
            | Action::Fixup
            | Action::EditCommit
            | Action::DropCommit
            | Action::PickCommit => (self.commit_rules()).edit(
                &self.commits.listed.list.selected_range(),
                rebase_command(action),
            ),
            Action::Reword | Action::RewordInEditor => self
                .commit_rules()
                .reword(self.commits.listed.list.selected),
            Action::AmendTo => self.commit_rules().amend(self.commits.listed.list.selected),
            Action::CopyCommits if self.view(self.focused) == View::Commits => {
                (self.commit_rules()).copy(&self.commits.listed.list.selected_range())
            }
            Action::MarkRebaseBase => {
                (self.commit_rules()).mark_base(self.commits.listed.list.selected)
            }
            Action::ResetToSelected if self.view(self.focused) == View::Commits => {
                (self.commit_rules()).reset_to(self.commits.listed.list.selected)
            }
            Action::ResetToUpstream => rules::reset_to_upstream_refusal(self.checked_out_branch()),
            Action::DeleteBranch | Action::FastForward
                if self.view(self.focused) == View::LocalBranches =>
            {
                (self.branches.selected_items().into_iter()).find_map(rules::branch_refusal)
            }
            Action::ResetToSelected | Action::RenameBranch | Action::UpstreamOptions
                if self.view(self.focused) == View::LocalBranches =>
            {
                rules::branch_refusal(self.branches.selected()?)
            }
            Action::SetAsUpstream => match self.checked_out_branch() {
                None => Some(NO_BRANCH_CHECKED_OUT),
                Some(branch) => (!branch.is_real()).then_some(rules::NO_COMMITS_YET),
            },
            Action::DiscardChanges => {
                let nodes = self.selected_nodes();
                let files: Vec<&File> = nodes.iter().flat_map(|node| node.files()).collect();
                self.nested().discard_refusal(&files)
            }
            Action::DiscardCommitFiles => {
                let commit_files = self.commit_files.as_ref()?;
                (self.commit_rules()).take_from(&commit_files.hash, commit_files.can_rebase)
            }
            Action::DiscardLines if !self.diffs_files() => match self.patch_source(PaneId::Main) {
                Some(source) => (self.commit_rules()).take_from(&source.commit, source.can_rebase),
                None => Some("Changes cannot be discarded from a multiselection of commits"),
            },
            Action::EditFiles if self.list_len(self.focused) > 0 => self
                .selected_files()
                .is_empty()
                .then_some("Cannot edit directories: you can only edit individual files"),
            Action::MergeOptions => self
                .selected_conflict()
                .is_none()
                .then_some("The selected file has no merge conflicts"),
            Action::RebaseOntoBranch => {
                let is_local = self.view(self.focused) == View::LocalBranches;
                let branch = self.branches.selected().filter(|_| is_local);
                rules::rebase_onto_refusal(self.operation, branch)
            }
            Action::ReadComments => self
                .threads_under_review()
                .iter()
                .all(|thread| thread.is_outdated)
                .then_some(NO_COMMENTS),
            Action::GoToComment | Action::Comment
                if self.review_page() == Some(reviews::Tab::Comments) =>
            {
                match self.reviews.selected_item() {
                    None => Some(NO_COMMENTS),
                    Some(reviews::Item::Remark(_)) if action == Action::Comment => {
                        Some("Only comments on the diff can be replied to here")
                    }
                    Some(reviews::Item::Remark(_)) => Some("This is not on a line of the diff"),
                    Some(reviews::Item::Thread(thread)) => (action == Action::GoToComment
                        && thread.is_outdated)
                        .then_some("Its lines have changed since, so the diff no longer has them"),
                }
            }
            Action::DeleteComment => self
                .selected_pending_comments()
                .is_empty()
                .then_some("There is no pending comment here"),
            Action::OpenPullRequest => self
                .pull_request_to_open()
                .is_none()
                .then_some(NO_PULL_REQUEST),
            Action::OpenPullRequestAtLine => {
                let Some(diff) = self.pull_request_diff() else {
                    return Some(NO_PULL_REQUEST);
                };
                if diff.spans_branches {
                    Some("These commits are not all in the same pull request")
                } else if self.pull_requests.of(diff.branch).is_none() {
                    Some(NO_PULL_REQUEST)
                } else if diff
                    .commits
                    .iter()
                    .all(|commit| commit.status == CommitStatus::Pushed)
                {
                    None
                } else if let [_] = diff.commits {
                    Some("This commit is not part of the pull request")
                } else {
                    Some("Not all of these commits are part of the pull request")
                }
            }
            Action::MergeIntoCurrentBranch if self.view(self.focused) != View::RemoteBranches => {
                rules::merge_refusal(self.branches.selected()?)
            }
            _ => None,
        }
    }
}

/// `jumpToBlock`'s keys, in the side panels' order.
fn universal_jumps(keys: &[Keybinding]) -> impl Iterator<Item = (&Keybinding, Action)> {
    keys.iter()
        .zip(Panel::ALL)
        .map(|(binding, panel)| (binding, Action::JumpToBlock(panel)))
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;
    use poorgit_config::Background;
    use poorgit_core::{BranchOp, Capabilities, Change, Command, CommitsOf};
    use poorgit_diff::{CustomPatch, FileInPatch};
    use poorgit_git::{Branch, Operation, ReflogEntry, Remote};

    use crate::Config;
    use crate::app::tests::{
        UNVIEWED, app_over_a_pull_requests_diff, app_reviewing, app_with, app_with_branches,
        app_with_review_files, branch, changes, commit_files_app, commits_panel, confirm_title,
        empty_app, file, files_read, git_commit, hint_names, key, keybindings, log_render,
        merging_app, patch_status, rebasing_app, tracking, type_text,
    };
    use crate::app::{BranchCommits, BranchesTab, Effect, Message};
    use crate::commits::CommitList;
    use crate::list::List;

    #[test]
    fn names_the_key_that_merges_a_pull_request_only_while_it_does() {
        let mut app = app_reviewing(&[7]);
        key(&mut app, "0");
        assert_eq!(app.review_page(), Some(reviews::Tab::Description));
        let at_rest = [
            "Next tab",
            "Submit review",
            "Merge",
            "Open in browser",
            "Exit back to side panel",
        ];
        assert_eq!(hint_names(&app), at_rest);
        app.operation = Some(Operation::Rebase);
        assert!(!hint_names(&app).contains(&"Merge"));
    }

    #[test]
    fn names_the_keys_of_a_commits_files_while_it_has_any() {
        let mut app = commit_files_app();
        assert_eq!(
            hint_names(&app),
            [
                "Checkout",
                "Discard",
                "Edit",
                "Toggle file included in patch",
                "Exit subview"
            ]
        );
        key(&mut app, "k");
        assert_eq!(
            hint_names(&app),
            [
                "Checkout",
                "Discard",
                "Toggle file included in patch",
                "Exit subview"
            ],
            "a directory can't be edited"
        );
        key(&mut app, "<esc>");
        key(&mut app, "<enter>");
        files_read(&mut app, "c1", Ok(changes("c2", Vec::new())));
        assert_eq!(hint_names(&app), ["Exit subview"]);
        assert_eq!(key(&mut app, "e"), []);
        assert_eq!(app.notice, None, "there is no directory to refuse to edit");
    }

    #[test]
    fn names_only_the_keys_that_need_no_selection_in_empty_panels() {
        let mut app = empty_app();
        for (panel, tabs) in [
            (
                "2",
                vec![
                    (View::Files, vec!["Commit", "Stash", "Reset"]),
                    (View::Worktrees, vec!["New worktree"]),
                    (View::Submodules, vec![]),
                ],
            ),
            (
                "3",
                vec![
                    (View::LocalBranches, vec![]),
                    (View::Remotes, vec!["New remote"]),
                    (View::Tags, vec!["New tag"]),
                    (View::PullRequests, vec![]),
                ],
            ),
            ("4", vec![(View::Commits, vec![]), (View::Reflog, vec![])]),
            ("5", vec![(View::Stash, vec![])]),
        ] {
            key(&mut app, panel);
            for (view, hints) in tabs {
                assert_eq!(app.view(app.focused), view);
                assert_eq!(hint_names(&app), hints, "{view:?}");
                key(&mut app, "]");
            }
        }
    }

    #[test]
    fn names_only_the_way_out_of_a_remote_without_branches() {
        let mut app = empty_app();
        key(&mut app, "3");
        key(&mut app, "]");
        app.remotes.items.push(Remote {
            name: "origin".into(),
            url: String::new(),
            branches: Vec::new(),
        });
        key(&mut app, "<enter>");
        assert_eq!(app.view(app.focused), View::RemoteBranches);
        assert_eq!(hint_names(&app), ["Exit subview"]);
    }

    #[test]
    fn leaves_out_the_keys_refused_for_the_selected_commits() {
        let mut app = commits_panel(3);
        key(&mut app, "j");
        key(&mut app, "v");
        key(&mut app, "k");
        assert_eq!(
            hint_names(&app),
            [
                "Squash",
                "Fixup",
                "Drop",
                "Edit",
                "Copy (cherry-pick)",
                "Dismiss range select"
            ],
            "one commit at a time is reworded or amended"
        );
        key(&mut app, "v");
        key(&mut app, ">");
        assert_eq!(
            hint_names(&app),
            [
                "Reword",
                "Drop",
                "Edit",
                "Amend",
                "Reset",
                "Copy (cherry-pick)"
            ],
            "nothing is below the oldest commit to squash it into"
        );
    }

    #[test]
    fn leaves_out_the_keys_refused_mid_rebase() {
        let mut app = rebasing_app();
        assert_eq!(hint_names(&app), ["Drop"], "of an update-ref");
        assert_eq!(key(&mut app, "C"), []);
        assert_eq!(
            app.notice.as_deref(),
            Some("Cannot cherry-pick this kind of todo item")
        );
        key(&mut app, "j");
        assert_eq!(
            hint_names(&app),
            [
                "Squash",
                "Fixup",
                "Drop",
                "Edit",
                "Reset",
                "Copy (cherry-pick)"
            ],
            "of a pick"
        );
        key(&mut app, "j");
        key(&mut app, "j");
        assert_eq!(
            hint_names(&app),
            ["Reword", "Amend", "Reset", "Copy (cherry-pick)"],
            "of the head commit"
        );
        key(&mut app, "j");
        assert_eq!(
            hint_names(&app),
            ["Reset", "Copy (cherry-pick)"],
            "below it"
        );
    }

    #[test]
    fn leaves_out_the_keys_refused_for_the_selected_branch() {
        let mut app = app_with_branches();
        assert_eq!(
            hint_names(&app),
            [
                "Checkout",
                "New branch",
                "Delete",
                "Rebase",
                "Reset",
                "Upstream"
            ]
        );
        key(&mut app, "j");
        assert_eq!(
            hint_names(&app),
            [
                "Checkout",
                "New branch",
                "Delete",
                "Rebase",
                "Merge",
                "Reset",
                "Upstream"
            ]
        );
        let detached = Branch {
            detached: true,
            ..branch("detached", false)
        };
        let unborn = Branch {
            hash: String::new(),
            ..branch("unborn", false)
        };
        for item in [detached, unborn] {
            let name = item.name.clone();
            let mut hints = vec!["Checkout", "New branch", "Merge"];
            if item.detached {
                hints.insert(2, "Rebase");
            }
            app.branches.items[1] = item;
            assert_eq!(hint_names(&app), hints);
            for label in ["d", "R", "f", "g"] {
                assert_eq!(key(&mut app, label), []);
                assert_eq!(
                    app.notice.take().as_deref(),
                    Some("Selected item is not a branch"),
                    "{label} on {name}"
                );
            }
        }
    }

    #[test]
    fn expects_no_commits_of_an_unborn_branch() {
        let mut app = app_with_branches();
        app.branches.items[0].hash.clear();
        key(&mut app, "j");
        assert_eq!(log_render(&key(&mut app, "k")), None);
        for upstream in [None, tracking(0, 3)] {
            app.branches.items[0].upstream = upstream;
            assert_eq!(key(&mut app, "P"), []);
            assert_eq!(app.popups.shown(), None);
            assert_eq!(
                app.notice.take().as_deref(),
                Some("There is nothing to push yet")
            );
        }
        key(&mut app, "n");
        type_text(&mut app, "next");
        assert_eq!(
            key(&mut app, "<enter>"),
            [Effect::Core(Command::Change(Change::Branch(
                BranchOp::Create {
                    name: "next".into(),
                    base: None,
                }
            )))]
        );
    }

    #[test]
    fn names_the_copy_key_wherever_commits_are_listed() {
        let mut app = commits_panel(3);
        assert_eq!(
            hint_names(&app),
            [
                "Squash",
                "Fixup",
                "Reword",
                "Drop",
                "Edit",
                "Amend",
                "Reset",
                "Copy (cherry-pick)"
            ]
        );
        app.reflog.items = vec![ReflogEntry {
            hash: "r0".into(),
            timestamp: 0,
            message: String::new(),
            amends: None,
        }];
        key(&mut app, "]");
        assert_eq!(
            hint_names(&app),
            ["Checkout", "Reset", "Copy (cherry-pick)"]
        );
        app.branch_commits = Some(BranchCommits {
            local_from: None,
            of: CommitsOf::new("refs/heads/topic"),
            commits: CommitList {
                listed: vec![git_commit("c0", &[])].into(),
                ..CommitList::default()
            },
        });
        key(&mut app, "3");
        assert_eq!(
            hint_names(&app),
            ["Reset", "Copy (cherry-pick)", "Exit subview"]
        );
    }

    #[test]
    fn names_the_way_out_of_a_remotes_branches_last() {
        let mut app = app_with_branches();
        key(&mut app, "]");
        key(&mut app, "<enter>");
        assert_eq!(
            hint_names(&app),
            [
                "Checkout",
                "Rebase",
                "Merge",
                "Delete",
                "Set as upstream",
                "Exit subview"
            ]
        );
    }

    #[test]
    fn discards_another_commits_patch_once_confirmed() {
        let mut app = commit_files_app();
        app.patch = Some(CustomPatch::new("c0".into(), true));
        key(&mut app, "<space>");
        assert_eq!(confirm_title(&app), Some("Discard patch"));
        key(&mut app, "<enter>");
        assert_eq!(patch_status(&app, "file1"), FileInPatch::Whole);
        assert_eq!(
            app.patch.as_ref().map(|patch| patch.commit.as_str()),
            Some("c1")
        );
    }

    /// A table of `bindings` for `docs/keybindings.md`, each description once.
    fn keybindings_table(heading: &str, bindings: Vec<(&Keybinding, Action)>) -> String {
        let mut described = HashSet::new();
        let rows: String = bindings
            .into_iter()
            .filter_map(|(binding, action)| {
                let label = action.description()?;
                let keys: Vec<_> = binding
                    .0
                    .iter()
                    .map(|key| match key.to_string().as_str() {
                        "`" => "`` ` ``".to_owned(),
                        key => format!("`{}`", key.replace('|', "\\|")),
                    })
                    .collect();
                (!keys.is_empty() && described.insert(label))
                    .then(|| format!("| {} | {label} |\n", keys.join(", ")))
            })
            .collect();
        format!("## {heading}\n\n| Key | Action |\n|-----|--------|\n{rows}")
    }

    /// Run with `UPDATE_DOCS=1` to write the tables after changing a key or its description.
    #[test]
    fn documents_the_default_keybindings() -> Result<(), Box<dyn std::error::Error>> {
        const START: &str = "<!-- Generated by `documents_the_default_keybindings`. -->\n";
        let (mut app, _) = app_with(vec![file(b" M", "a")]);
        let mut tables = vec![keybindings_table("Everywhere", app.bindings().1)];
        for (heading, view) in [
            ("Files", View::Files),
            ("Worktrees", View::Worktrees),
            ("Submodules", View::Submodules),
            ("Local branches", View::LocalBranches),
            ("Remotes", View::Remotes),
            ("Branches of a remote", View::RemoteBranches),
            ("Tags", View::Tags),
            ("Pull requests", View::PullRequests),
            ("Files of a pull request", View::ReviewFiles),
            ("Commits", View::Commits),
            ("Commits of a branch or tag", View::BranchCommits),
            ("Files of a commit", View::CommitFiles),
            ("Reflog", View::Reflog),
            ("Stash", View::Stash),
        ] {
            let keys = app.view_keys(view).into_iter();
            let bindings = keys.map(|(binding, action, _)| (binding, action)).collect();
            tables.push(keybindings_table(heading, bindings));
        }
        app.main_focused = true;
        let mut commits = app_over_a_pull_requests_diff();
        commits.main_focused = true;
        let mut reviewing = app_reviewing(&[7]);
        reviewing.reviews.tab = reviews::Tab::Diff;
        reviewing.main_focused = true;
        let mut reviewing_files = app_with_review_files(&UNVIEWED);
        reviewing_files.main_focused = true;
        let diff = [&app, &commits, &reviewing, &reviewing_files]
            .into_iter()
            .flat_map(|app| app.bindings().0);
        tables.push(keybindings_table("Diff", diff.collect()));
        reviewing.reviews.tab = reviews::Tab::Comments;
        let comments = reviewing.bindings().0;
        tables.push(keybindings_table("Comments of a pull request", comments));
        let mut merging = merging_app();
        merging.main_focused = true;
        let conflicts = merging.bindings().0.into_iter();
        tables.push(keybindings_table(
            "Merge conflicts",
            conflicts
                .filter(|(_, action)| matches!(action, Action::Merge(_)))
                .collect(),
        ));
        let generated = tables.join("\n");

        let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../../docs/keybindings.md");
        let page = std::fs::read_to_string(path)?;
        let (written, documented) = page.split_once(START).ok_or("no generated part")?;
        if std::env::var_os("UPDATE_DOCS").is_some() {
            std::fs::write(path, format!("{written}{START}\n{generated}"))?;
        } else {
            assert_eq!(documented.trim_start(), generated, "run with UPDATE_DOCS=1");
        }
        Ok(())
    }

    #[test]
    fn strikes_out_the_keybindings_that_would_be_refused() {
        let (mut app, _) = app_with(vec![file(b" M", "a")]);
        key(&mut app, "?");
        let Some(Popup::Menu(menu)) = app.popups.shown() else {
            panic!("no menu");
        };
        let then = |label: &str| {
            menu.items
                .items
                .iter()
                .find(|item| item.label == label)
                .map(|item| item.then.clone())
        };
        assert_eq!(
            then("Stage all"),
            Some(Chosen::Act(Action::ToggleStagedAll))
        );
        assert!(
            matches!(
                then("View upstream reset options"),
                Some(Chosen::Refused(_))
            ),
            "no upstream to reset to"
        );
    }

    /// The fork's keybindings menu, which filters as it is typed rather than taking its items'
    /// keys.
    #[test]
    fn filters_the_keybindings_as_they_are_typed() {
        let (mut app, _) = app_with(vec![file(b" M", "a")]);
        key(&mut app, "?");
        for label in ["s", "t", "a", "g", "e", "<space>", "a", "l", "l"] {
            assert_eq!(key(&mut app, label), [], "{label} only filters");
        }
        let labels: Vec<_> = keybindings(&app)
            .into_iter()
            .map(|(_, _, label)| label)
            .collect();
        assert_eq!(labels, ["Stage all"]);
        let effects = key(&mut app, "<enter>");
        assert!(
            matches!(
                &effects[..],
                [Effect::Core(Command::Change(Change::ToggleStaged(_)))]
            ),
            "{effects:?}"
        );
        assert!(app.popups.shown().is_none() && app.prompt.is_none());
    }

    /// The fork's `PasteIntoKeybindingsMenu`.
    #[test]
    fn filters_the_keybindings_by_what_is_pasted_without_running_one() {
        let (mut app, _) = app_with(vec![file(b" M", "a")]);
        key(&mut app, "?");
        assert_eq!(app.update(Message::Paste("stage all\n".into())), []);
        let labels: Vec<_> = keybindings(&app)
            .into_iter()
            .map(|(_, _, label)| label)
            .collect();
        assert_eq!(labels, ["Stage all"]);
    }

    /// The fork's `@` in the keybindings menu's filter, which looks through every key of each
    /// binding, not only the one shown.
    #[test]
    fn filters_the_keybindings_by_key_after_an_at_sign() {
        let (mut app, _) = app_with(vec![file(b" M", "a")]);
        key(&mut app, "?");
        app.update(Message::Paste("@<ctrl+c>".into()));
        assert_eq!(keybindings(&app), [("Global", "q".into(), "Quit".into())]);
    }

    /// As the fork's `KeybindOnEdit`: until the filtering starts, the menu's printable keys
    /// still move through it.
    #[test]
    fn moves_through_the_keybindings_with_letters_until_filtering() {
        let (mut app, _) = app_with(vec![file(b" M", "a")]);
        key(&mut app, "?");
        key(&mut app, "j");
        let selected = |app: &App| match app.popups.shown() {
            Some(Popup::Menu(menu)) => Some(menu.items.list.selected),
            _ => None,
        };
        assert_eq!(selected(&app), Some(1));
        assert!(app.prompt.is_none());
        key(&mut app, "s");
        key(&mut app, "j");
        assert_eq!(
            app.prompt.as_ref().map(|prompt| prompt.input.text()),
            Some("sj")
        );
    }

    #[test]
    fn moves_through_the_filtered_keybindings_and_escapes_the_filter_first() {
        let (mut app, _) = app_with(vec![file(b" M", "a")]);
        key(&mut app, "?");
        key(&mut app, "s");
        assert!(keybindings(&app).len() > 1);
        key(&mut app, "<down>");
        let selected = |app: &App| match app.popups.shown() {
            Some(Popup::Menu(menu)) => Some(menu.items.list.selected),
            _ => None,
        };
        assert_eq!(selected(&app), Some(1));
        assert_eq!(
            app.prompt.as_ref().map(|prompt| prompt.input.text()),
            Some("s")
        );
        key(&mut app, "<esc>");
        assert!(app.prompt.is_none());
        let Some(Popup::Menu(menu)) = app.popups.shown() else {
            panic!("the menu stays open");
        };
        assert!(menu.items.filter().is_none());
        key(&mut app, "<esc>");
        assert!(app.popups.shown().is_none());
    }

    #[test]
    fn hides_and_refuses_subsystems_disabled_in_features() {
        let mut config = Config::default();
        config.features.pull_requests = false;
        config.features.reviews = false;
        config.features.agents = false;
        config.features.consumers = false;
        let mut app = App::new("repo".into(), config, Background::Dark);
        assert_eq!(app.capabilities, Capabilities::default());

        assert_eq!(app.start(), [Effect::Core(Command::Refresh)]);

        app.focused = Panel::Branches;
        for expected in [BranchesTab::Remotes, BranchesTab::Tags, BranchesTab::Local] {
            key(&mut app, "]");
            assert_eq!(app.branches_tab, expected);
        }

        app.focused = Panel::Files;
        app.main_focused = true;
        key(&mut app, "t");
        assert_eq!(app.notice.as_deref(), Some("Agents are disabled"));
        key(&mut app, "i");
        assert_eq!(app.notice.as_deref(), Some("Consumers are disabled"));
    }
}
