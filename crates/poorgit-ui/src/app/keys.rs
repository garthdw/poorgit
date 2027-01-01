//! The keys of what has focus, the hints that name them, and why one is refused.

use std::collections::HashSet;

use poorgit_core::{pull_requests, rules};
use poorgit_diff::selection;
use poorgit_filetree::Layout;
use poorgit_git::{File, ignore_refusal};

use super::committing::rebase_command;
use super::{
    Action, App, BranchAction, CommitAction, CommitFileAction, CopyAction, DiffAction, FileAction,
    Focus, GlobalAction, Mode, Move, NO_COMMENTS, Navigation, PullRequestAction, RebaseAction,
    RemoteAction, ReviewAction, TagAction, View, abort_title,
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
pub(super) type ViewKey<'a> = (&'a Keybinding, Action, Option<&'static str>);

/// Keys with the action each takes, in the order they are looked up.
type Bindings<'a> = Vec<(&'a Keybinding, Action)>;

pub(super) const ONLY_ONE: &str =
    "Action does not support range selection, please select a single item";

impl App {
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
            (&universal.quit, Action::Global(GlobalAction::Quit)),
            (
                &universal.quit_without_changing_directory,
                Action::Global(GlobalAction::QuitInStartingDirectory),
            ),
            (&universal.prev_item, Action::Navigate(Navigation::PrevItem)),
            (&universal.next_item, Action::Navigate(Navigation::NextItem)),
            (
                &universal.prev_page,
                Action::Navigate(Navigation::Select(Move::PrevPage)),
            ),
            (
                &universal.next_page,
                Action::Navigate(Navigation::Select(Move::NextPage)),
            ),
            (
                &universal.goto_top,
                Action::Navigate(Navigation::Select(Move::Top)),
            ),
            (
                &universal.goto_bottom,
                Action::Navigate(Navigation::Select(Move::Bottom)),
            ),
            (
                &universal.prev_block,
                Action::Navigate(Navigation::PrevBlock),
            ),
            (
                &universal.next_block,
                Action::Navigate(Navigation::NextBlock),
            ),
            (
                &universal.scroll_up_main,
                Action::Navigate(Navigation::ScrollUpMain),
            ),
            (
                &universal.scroll_down_main,
                Action::Navigate(Navigation::ScrollDownMain),
            ),
            (
                &universal.scroll_left,
                Action::Navigate(Navigation::ScrollLeft),
            ),
            (
                &universal.scroll_right,
                Action::Navigate(Navigation::ScrollRight),
            ),
            (&universal.refresh, Action::Global(GlobalAction::Refresh)),
            (
                &universal.open_recent_repos,
                Action::Global(GlobalAction::RecentRepositories),
            ),
            (
                &universal.execute_shell_command,
                Action::Global(GlobalAction::ShellCommand),
            ),
            (
                &universal.edit_config,
                Action::Global(GlobalAction::EditConfig),
            ),
            (
                &universal.suspend_app,
                Action::Global(GlobalAction::Suspend),
            ),
            (&universal.undo, Action::Global(GlobalAction::Undo)),
            (&universal.redo, Action::Global(GlobalAction::Redo)),
            (&universal.push, Action::Remote(RemoteAction::Push)),
            (&universal.pull, Action::Remote(RemoteAction::Pull)),
            (
                &universal.focus_main_view,
                Action::Navigate(Navigation::FocusMainView),
            ),
            (
                &universal.create_rebase_options_menu,
                Action::Rebase(RebaseAction::Options),
            ),
            (
                &universal.extras_menu,
                Action::Global(GlobalAction::CommandLogMenu),
            ),
            (
                &universal.queue_menu,
                Action::Global(GlobalAction::QueueMenu),
            ),
            (
                &universal.start_search,
                Action::Navigate(Navigation::StartSearch),
            ),
            (
                &universal.create_patch_options_menu,
                Action::CommitFile(CommitFileAction::PatchOptions),
            ),
            (
                &universal.filtering_menu,
                Action::Global(GlobalAction::FilterLogOptions),
            ),
            (
                &universal.diffing_menu,
                Action::Global(GlobalAction::CompareOptions),
            ),
            (&universal.return_, Action::Navigate(Navigation::Return)),
            (
                &universal.option_menu,
                Action::Global(GlobalAction::KeybindingsMenu),
            ),
            (
                &universal.cycle_diff_renderers,
                Action::Diff(DiffAction::CycleRenderers),
            ),
            (
                &universal.cycle_diff_renderers_reverse,
                Action::Diff(DiffAction::CycleRenderersReverse),
            ),
            (
                &universal.increase_context_in_diff_view,
                Action::Diff(DiffAction::ChangeContext(1)),
            ),
            (
                &universal.decrease_context_in_diff_view,
                Action::Diff(DiffAction::ChangeContext(-1)),
            ),
            (
                &universal.increase_rename_similarity_threshold,
                Action::Diff(DiffAction::ChangeRenameThreshold(5)),
            ),
            (
                &universal.decrease_rename_similarity_threshold,
                Action::Diff(DiffAction::ChangeRenameThreshold(-5)),
            ),
            (
                &universal.toggle_whitespace_in_diff_view,
                Action::Diff(DiffAction::ToggleWhitespace),
            ),
            (
                &universal.toggle_generated_in_diff_view,
                Action::Diff(DiffAction::ToggleGenerated),
            ),
            (
                &universal.next_screen_mode,
                Action::Navigate(Navigation::NextScreenMode),
            ),
            (
                &universal.prev_screen_mode,
                Action::Navigate(Navigation::PrevScreenMode),
            ),
        ];
        let jumps = universal_jumps(&self.config.keybinding.universal.jump_to_block);
        (focused, universal.into_iter().chain(jumps).collect())
    }

    /// The keys what has focus takes, those the options bar names first, in the order it names
    /// them.
    fn focused_keys(&self) -> Vec<ViewKey<'_>> {
        let mut focused = if self.panels.focus() == Focus::CommandLog {
            let universal = &self.config.keybinding.universal;
            vec![(
                &universal.return_,
                Action::Navigate(Navigation::LeaveCommandLog),
                None,
            )]
        } else if !self.main_focused() {
            self.view_keys(self.view(self.panels.focused()))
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

    /// Whether the key of `action` is for it: with a rebase or merge under way, the one that merges
    /// a pull request is for the options of that.
    fn offers(&self, action: Action) -> bool {
        action != Action::PullRequest(PullRequestAction::Merge) || self.operation().is_none()
    }

    /// What the keybindings menu calls `action` where focus is now.
    pub(super) fn describe(&self, action: Action) -> Option<&'static str> {
        let staged = self.focused_pane() == Some(PaneId::Secondary);
        match action {
            Action::Navigate(
                Navigation::Return
                | Navigation::CloseRemote
                | Navigation::CloseBranchCommits
                | Navigation::CloseFiles,
            ) => self.escape_hint().or(action.description()),
            Action::Diff(DiffAction::Stage) if self.patch_source(PaneId::Main).is_some() => {
                Some("Toggle lines in patch")
            }
            Action::Diff(DiffAction::Stage | DiffAction::DiscardLines) if staged => Some("Unstage"),
            Action::Diff(DiffAction::DiscardLines) if !self.diffs_files() => {
                Some("Remove lines from commit")
            }
            Action::Diff(DiffAction::StageEntity) if staged => Some("Unstage entity"),
            Action::Diff(DiffAction::StageChangeUnit) if staged => Some("Unstage change unit"),
            Action::File(FileAction::ToggleTreeView) => match self.next_layout() {
                Some(Layout::Tree) => Some("Show file tree"),
                Some(Layout::Flat) => Some("Show flat list"),
                Some(Layout::Ordered) => Some("Show dependency order"),
                None => action.description(),
            },
            Action::Copy(CopyAction::Selected) => Some(match self.view(self.panels.focused()) {
                View::Files | View::CommitFiles | View::ReviewFiles => "Copy path to clipboard",
                View::LocalBranches | View::RemoteBranches => "Copy branch name to clipboard",
                View::Tags => "Copy tag to clipboard",
                View::Submodules => "Copy submodule name to clipboard",
                _ => "Copy commit hash to clipboard",
            }),
            Action::Navigate(Navigation::StartSearch)
                if self.searched().is_some_and(Searched::is_filtered) =>
            {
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
        if self.panels.focus() == Focus::CommandLog {
            return Vec::new();
        }
        let selects_nothing = !self.main_focused() && self.list_len(self.panels.focused()) == 0;
        let names_escape = !self.main_focused() || self.shown_merge().is_none();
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
    pub(super) fn escape_hint(&self) -> Option<&'static str> {
        const DISMISS_RANGE: &str = "Dismiss range select";
        if let Some(pane) = self.focused_pane() {
            let selection = self.pane(pane).selection();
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
            .list(self.panels.focused())
            .is_some_and(|list| list.range.is_some())
        {
            return Some(DISMISS_RANGE);
        }
        match self.view(self.panels.focused()) {
            view if view.is_subview() => Some("Exit subview"),
            _ => match self.mode() {
                Some(Mode::Comparing) => Some("Exit diff mode"),
                Some(Mode::Patch) => Some("Reset custom patch"),
                Some(Mode::Filtering) => Some("Stop filtering"),
                Some(Mode::MarkedBase) => Some("Cancel marked base commit"),
                Some(Mode::Copied) => Some("Reset copied commits"),
                Some(Mode::Stopped(operation)) => Some(abort_title(operation)),
                Some(Mode::Bisecting) => Some("Reset bisect"),
                None => (!self.parent_repos.is_empty()).then_some("Back to parent repo"),
            },
        }
    }

    /// Whether escape goes back from what `panel` shows to what that was opened from.
    pub fn goes_back(&self, panel: Panel) -> bool {
        let view = self.view(panel);
        let searched = Searched::View(view);
        view.is_subview()
            && self.panels.focused() == panel
            && self.panels.focus() == Focus::SidePanel
            && self.list(panel).is_none_or(|list| list.range.is_none())
            && self.filter(searched).is_none()
            && self.search(searched).is_none()
    }

    /// The keys `view` takes while its panel has focus, those the options bar names first, in
    /// the order it names them.
    fn view_keys(&self, view: View) -> Vec<ViewKey<'_>> {
        let keys = &self.config.keybinding;
        let universal = &keys.universal;
        let mut view_keys = match view {
            View::Status => vec![
                (
                    &universal.edit,
                    Action::Global(GlobalAction::EditConfig),
                    Some("Edit config file"),
                ),
                (
                    &keys.status.recent_repos,
                    Action::Global(GlobalAction::RecentRepositories),
                    Some("Switch to a recent repo"),
                ),
                (
                    &keys.status.all_branches_log_graph,
                    Action::Diff(DiffAction::ShowAllBranchesLog { backward: false }),
                    None,
                ),
                (
                    &keys.status.all_branches_log_graph_reverse,
                    Action::Diff(DiffAction::ShowAllBranchesLog { backward: true }),
                    None,
                ),
            ],
            View::Files => self.files_keys(),
            View::Worktrees => self.worktrees_keys(),
            View::Submodules => self.submodules_keys(),
            View::LocalBranches => self.local_branches_keys(),
            View::Remotes => self.remotes_keys(),
            View::RemoteBranches => self.remote_branches_keys(),
            View::BranchCommits => {
                self.listed_commits_keys(Action::Navigate(Navigation::CloseBranchCommits))
            }
            View::ReviewCommits => self.review_commits_keys(),
            View::Tags => self.tags_keys(),
            View::PullRequests => self.pull_requests_keys(),
            View::ReviewFiles => self.review_files_keys(),
            View::Commits => self.commits_keys(),
            View::CommitFiles => self.commit_files_keys(),
            View::Reflog => self.reflog_keys(),
            View::Stash => self.stash_keys(),
        };
        if view.selects_ranges() {
            view_keys.extend([
                (
                    &universal.toggle_range_select,
                    Action::Navigate(Navigation::Select(Move::ToggleRange)),
                    None,
                ),
                (
                    &universal.range_select_up,
                    Action::Navigate(Navigation::Select(Move::ExtendUp)),
                    None,
                ),
                (
                    &universal.range_select_down,
                    Action::Navigate(Navigation::Select(Move::ExtendDown)),
                    None,
                ),
            ]);
        }
        if view.switches_tabs() {
            view_keys.extend([
                (
                    &universal.next_tab,
                    Action::Navigate(Navigation::NextTab),
                    None,
                ),
                (
                    &universal.prev_tab,
                    Action::Navigate(Navigation::PrevTab),
                    None,
                ),
            ]);
        }
        view_keys
    }

    /// Why `action` can't be done to what is selected, which leaves its key out of the options
    /// bar.
    pub(super) fn refusal(&self, action: Action) -> Option<&'static str> {
        let acts_on_one = matches!(
            action,
            Action::Rebase(
                RebaseAction::Reword
                    | RebaseAction::RewordInEditor
                    | RebaseAction::AmendTo
                    | RebaseAction::SetFixupMessage
                    | RebaseAction::CreateFixupCommit
                    | RebaseAction::MarkBase
            ) | Action::Commit(
                CommitAction::OpenFiles | CommitAction::Checkout | CommitAction::OpenInBrowser
            ) | Action::CommitFile(CommitFileAction::Checkout)
                | Action::File(
                    FileAction::Open
                        | FileAction::ToggleDirectory
                        | FileAction::MergeOptions
                        | FileAction::IgnoreOptions
                )
                | Action::Tag(TagAction::TagCommit)
                | Action::Branch(
                    BranchAction::ResetToSelected
                        | BranchAction::UpstreamOptions
                        | BranchAction::SetAsUpstream
                        | BranchAction::Checkout
                        | BranchAction::ForceCheckout
                        | BranchAction::New
                        | BranchAction::Rename
                        | BranchAction::RebaseOnto
                        | BranchAction::MergeIntoCurrent
                        | BranchAction::OpenCommits
                )
                | Action::PullRequest(
                    PullRequestAction::Create
                        | PullRequestAction::CreateOptions
                        | PullRequestAction::CopyUrl
                )
                | Action::Copy(CopyAction::Selected | CopyAction::CommitMenu)
        ) || action == Action::PullRequest(PullRequestAction::Open)
            && matches!(
                self.view(self.panels.focused()),
                View::LocalBranches | View::PullRequests
            );
        if acts_on_one
            && !self.main_focused()
            && self
                .list(self.panels.focused())
                .is_some_and(ListState::selects_several)
        {
            return Some(ONLY_ONE);
        }
        // It would overwrite the files hidden too.
        if action == Action::CommitFile(CommitFileAction::Checkout)
            && self.selected_commit_file().is_none()
            && self
                .tree(View::CommitFiles)
                .is_some_and(|(tree, _)| tree.hides_files())
        {
            return Some("A directory can't be checked out while its files are filtered");
        }
        match action {
            Action::Rebase(
                action @ (RebaseAction::SquashDown
                | RebaseAction::Fixup
                | RebaseAction::Edit
                | RebaseAction::Drop
                | RebaseAction::Pick),
            ) => (self.commit_rules()).edit(
                &self.panels.commits().listed.list.selected_range(),
                rebase_command(action),
            ),
            Action::Rebase(RebaseAction::Reword | RebaseAction::RewordInEditor) => self
                .commit_rules()
                .reword(self.panels.commits().listed.list.selected),
            Action::Rebase(RebaseAction::AmendTo) => self
                .commit_rules()
                .amend(self.panels.commits().listed.list.selected),
            Action::Commit(CommitAction::Copy)
                if self.view(self.panels.focused()) == View::Commits =>
            {
                (self.commit_rules()).copy(&self.panels.commits().listed.list.selected_range())
            }
            Action::Rebase(RebaseAction::MarkBase) => {
                (self.commit_rules()).mark_base(self.panels.commits().listed.list.selected)
            }
            Action::Branch(BranchAction::ResetToSelected)
                if self.view(self.panels.focused()) == View::Commits =>
            {
                (self.commit_rules()).reset_to(self.panels.commits().listed.list.selected)
            }
            Action::Commit(CommitAction::Checkout) | Action::Branch(BranchAction::New)
                if self.view(self.panels.focused()) == View::Commits =>
            {
                (self.commit_rules()).check_out(self.panels.commits().listed.list.selected)
            }
            Action::Branch(BranchAction::MoveCommitsToNew) => {
                rules::move_commits_refusal(self.checked_out_branch())
            }
            Action::File(FileAction::ResetToUpstream) => {
                rules::reset_to_upstream_refusal(self.checked_out_branch())
            }
            Action::Branch(BranchAction::Delete | BranchAction::FastForward)
                if self.view(self.panels.focused()) == View::LocalBranches =>
            {
                (self.panels.branches().selected_items().into_iter())
                    .find_map(rules::branch_refusal)
            }
            Action::Branch(
                BranchAction::ResetToSelected
                | BranchAction::Rename
                | BranchAction::UpstreamOptions,
            ) if self.view(self.panels.focused()) == View::LocalBranches => {
                rules::branch_refusal(self.panels.branches().selected()?)
            }
            Action::Branch(BranchAction::SetAsUpstream) => {
                rules::set_upstream_refusal(self.checked_out_branch())
            }
            Action::File(FileAction::Discard) => {
                let nodes = self.selected_nodes();
                let files: Vec<&File> = nodes.iter().flat_map(|node| node.files()).collect();
                self.nested().discard_refusal(&files)
            }
            Action::CommitFile(
                CommitFileAction::Discard
                | CommitFileAction::TogglePatch
                | CommitFileAction::TogglePatchAll,
            ) if self.panels.commit_files()?.compared => {
                Some("Not available for the files of a comparison")
            }
            Action::CommitFile(CommitFileAction::Discard) => {
                let commit_files = self.panels.commit_files()?;
                (self.commit_rules()).take_from(&commit_files.hash, commit_files.can_rebase)
            }
            Action::Diff(DiffAction::DiscardLines) if !self.diffs_files() => match self
                .patch_source(PaneId::Main)
            {
                Some(source) => (self.commit_rules()).take_from(&source.commit, source.can_rebase),
                None => Some("Changes cannot be discarded from a multiselection of commits"),
            },
            Action::File(FileAction::Edit) if self.list_len(self.panels.focused()) > 0 => self
                .selected_files()
                .is_empty()
                .then_some("Cannot edit directories: you can only edit individual files"),
            Action::File(FileAction::IgnoreOptions) => ignore_refusal(self.selected_node()?.path()),
            Action::File(FileAction::MergeOptions) => self
                .selected_conflict()
                .is_none()
                .then_some("The selected file has no merge conflicts"),
            Action::Branch(BranchAction::RebaseOnto) => {
                let is_local = self.view(self.panels.focused()) == View::LocalBranches;
                let branch = self.panels.branches().selected().filter(|_| is_local);
                rules::rebase_onto_refusal(self.operation(), branch)
            }
            Action::Review(ReviewAction::ReadComments) => self
                .threads_under_review()
                .iter()
                .all(|thread| thread.is_outdated)
                .then_some(NO_COMMENTS),
            Action::Review(ReviewAction::GoToComment | ReviewAction::Comment)
                if self.review_page() == Some(reviews::Tab::Comments) =>
            {
                match self.reviews.selected_item() {
                    None => Some(NO_COMMENTS),
                    Some(reviews::Item::Remark(_))
                        if action == Action::Review(ReviewAction::Comment) =>
                    {
                        Some("Only comments on the diff can be replied to here")
                    }
                    Some(reviews::Item::Remark(_)) => Some("This is not on a line of the diff"),
                    Some(reviews::Item::Thread(thread)) => (action
                        == Action::Review(ReviewAction::GoToComment)
                        && thread.is_outdated)
                        .then_some("Its lines have changed since, so the diff no longer has them"),
                }
            }
            Action::Review(ReviewAction::DeleteComment) => self
                .selected_pending_comments()
                .is_empty()
                .then_some("There is no pending comment here"),
            Action::PullRequest(PullRequestAction::Open) => self
                .pull_request_to_open()
                .is_none()
                .then_some(pull_requests::NO_PULL_REQUEST),
            Action::PullRequest(PullRequestAction::OpenAtLine) => self
                .repository
                .pull_requests()
                .line_refusal(self.pull_request_diff().as_ref()),
            Action::Branch(BranchAction::MergeIntoCurrent)
                if self.view(self.panels.focused()) != View::RemoteBranches =>
            {
                rules::merge_refusal(self.panels.branches().selected()?)
            }
            _ => None,
        }
    }
}

/// `jumpToBlock`'s keys, in the side panels' order.
fn universal_jumps(keys: &[Keybinding]) -> impl Iterator<Item = (&Keybinding, Action)> {
    keys.iter()
        .zip(Panel::ALL)
        .map(|(binding, panel)| (binding, Action::Navigate(Navigation::JumpToBlock(panel))))
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;
    use poorgit_config::Background;
    use poorgit_core::{BranchOp, Capabilities, Change, CheckoutOp, Command, CommitsOf};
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
            "Changes since",
            "Exit back to side panel",
        ];
        assert_eq!(hint_names(&app), at_rest);
        app.stop_in(Operation::Rebase);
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
                    (View::Submodules, vec!["New submodule"]),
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
                assert_eq!(app.view(app.panels.focused()), view);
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
        app.panels.remotes_mut().items.push(Remote {
            name: "origin".into(),
            url: String::new(),
            branches: Vec::new(),
        });
        key(&mut app, "<enter>");
        assert_eq!(app.view(app.panels.focused()), View::RemoteBranches);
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
        assert_eq!(
            hint_names(&app),
            ["Drop", "Abort the rebase"],
            "of an update-ref"
        );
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
                "Copy (cherry-pick)",
                "Abort the rebase"
            ],
            "of a pick"
        );
        key(&mut app, "j");
        key(&mut app, "j");
        assert_eq!(
            hint_names(&app),
            [
                "Reword",
                "Amend",
                "Reset",
                "Copy (cherry-pick)",
                "Abort the rebase"
            ],
            "of the head commit"
        );
        key(&mut app, "j");
        assert_eq!(
            hint_names(&app),
            ["Reset", "Copy (cherry-pick)", "Abort the rebase"],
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
            app.panels.branches_mut().items[1] = item;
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
        app.panels.branches_mut().items[0].hash.clear();
        key(&mut app, "j");
        assert_eq!(log_render(&key(&mut app, "k")), None);
        for upstream in [None, tracking(0, 3)] {
            app.panels.branches_mut().items[0].upstream = upstream;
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
                BranchOp::Checkout(CheckoutOp::Create {
                    name: "next".into(),
                    base: None,
                })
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
        app.panels.reflog_mut().items = vec![ReflogEntry {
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
        app.panels.show_branch_commits(BranchCommits {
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
            ["Checkout", "Reset", "Copy (cherry-pick)", "Exit subview"]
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
            ("Status", View::Status),
            ("Files", View::Files),
            ("Worktrees", View::Worktrees),
            ("Submodules", View::Submodules),
            ("Local branches", View::LocalBranches),
            ("Remotes", View::Remotes),
            ("Branches of a remote", View::RemoteBranches),
            ("Tags", View::Tags),
            ("Pull requests", View::PullRequests),
            ("Files of a pull request", View::ReviewFiles),
            ("Commits of a pull request", View::ReviewCommits),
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
        app.panels.set_focus(Focus::Pane(PaneId::Main));
        let mut commits = app_over_a_pull_requests_diff();
        commits.panels.set_focus(Focus::Pane(PaneId::Main));
        let mut reviewing = app_reviewing(&[7]);
        reviewing.reviews.show_tab(reviews::Tab::Diff);
        reviewing.panels.set_focus(Focus::Pane(PaneId::Main));
        let mut reviewing_files = app_with_review_files(&UNVIEWED);
        reviewing_files.panels.set_focus(Focus::Pane(PaneId::Main));
        let diff = [&app, &commits, &reviewing, &reviewing_files]
            .into_iter()
            .flat_map(|app| app.bindings().0);
        tables.push(keybindings_table("Diff", diff.collect()));
        reviewing.reviews.show_tab(reviews::Tab::Comments);
        let comments = reviewing.bindings().0;
        tables.push(keybindings_table("Comments of a pull request", comments));
        let mut merging = merging_app();
        merging.panels.set_focus(Focus::Pane(PaneId::Main));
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
            Some(Chosen::Act(Action::File(FileAction::ToggleStagedAll)))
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
        assert!(app.popups.shown().is_none() && app.popups.prompt().is_none());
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
        assert!(app.popups.prompt().is_none());
        key(&mut app, "s");
        key(&mut app, "j");
        assert_eq!(
            app.popups.prompt().map(|prompt| prompt.input.text()),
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
            app.popups.prompt().map(|prompt| prompt.input.text()),
            Some("s")
        );
        key(&mut app, "<esc>");
        assert!(app.popups.prompt().is_none());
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

        app.panels.focus_panel(Panel::Branches);
        for expected in [BranchesTab::Remotes, BranchesTab::Tags, BranchesTab::Local] {
            key(&mut app, "]");
            assert_eq!(app.panels.branches_tab(), expected);
        }

        app.panels.focus_panel(Panel::Files);
        app.panels.set_focus(Focus::Pane(PaneId::Main));
        key(&mut app, "t");
        assert_eq!(app.notice.as_deref(), Some("Agents are disabled"));
        key(&mut app, "i");
        assert_eq!(app.notice.as_deref(), Some("Consumers are disabled"));
    }
}
