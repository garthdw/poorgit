//! The files panel: staging, discarding, stashing, conflicts, and how the files are listed.

use poorgit_core::choices::{DiscardChoices, Nested, UnmarkedConflict};
use poorgit_core::{
    Change, Command, DiffRange, DiscardOp, FileVersion, LossFailure, OfDiff, Snapshot, StashOp,
    WantedOrder, stash_label,
};
use poorgit_filetree::{FileTree, Layout, Node, Options, StatusFilter};
use poorgit_git::bstr::BString;
use poorgit_git::{
    ConflictPicker, DiscardLoss, File, IgnoreIn, MergeStrategy, Pick, Reset, ResetMode, Resolution,
    StashKind, Worktree,
};

use super::changes::{discard_status, stash_status};
use super::committing::{is_conflicts_menu, menu_key};
use super::keys::ViewKey;
use super::{Action, App, Effect, MergeKey, View, tree_options};
use crate::layout::Panel;
use crate::list::{ListState, StashEntry, rebuild_tree, rebuild_tree_in_view};
use crate::merge_conflicts::MergeView;
use crate::pane::PaneId;
use crate::popup::{Chosen, Confirmed, Popup, Prompted, radio_label};
use crate::status;
use crate::task::{Going, Leaving, OpenOn, Opening};

impl App {
    pub(super) fn staged(&mut self, result: Result<Vec<String>, String>) -> Vec<Effect> {
        match result {
            Ok(warnings) if !warnings.is_empty() => {
                return vec![self.toast(warnings.join("; "), status::Kind::Toast)];
            }
            Ok(_) => {}
            Err(error) => {
                self.notice = Some(error);
                self.carry_on = None;
            }
        }
        vec![]
    }

    pub(super) fn discarded(
        &mut self,
        op: DiscardOp,
        result: Result<(), LossFailure>,
    ) -> Vec<Effect> {
        self.stop_status(discard_status(&op));
        match result {
            Ok(()) => {
                if let DiscardOp::Files { files, .. } = &op {
                    let nodes = self.selected_nodes();
                    let selected = nodes.iter().flat_map(|node| node.files());
                    if selected
                        .map(|file| &file.path)
                        .eq(files.iter().map(|file| &file.path))
                    {
                        self.files_list.collapse_to_top();
                    }
                }
                // As lazygit's `ResetToRef`.
                if let DiscardOp::Reset(Reset::To { to, .. }) = &op
                    && to != "HEAD"
                {
                    self.commits.listed.list = ListState::default();
                    self.reflog.list = ListState::default();
                }
            }
            Err(LossFailure::Losing(losses)) => {
                self.confirm_losing(Confirmed::Discard {
                    op,
                    accepted: losses,
                });
                return vec![];
            }
            Err(LossFailure::Failed(error)) => {
                self.carry_on = None;
                self.alert(error);
            }
        }
        vec![]
    }

    pub(super) fn stash_done(
        &mut self,
        op: StashOp,
        result: Result<(), LossFailure>,
    ) -> Vec<Effect> {
        self.statuses.stop(stash_status(&op));
        match result {
            Err(LossFailure::Losing(accepted)) => {
                self.confirm_losing(Confirmed::Stash { op, accepted });
                return vec![];
            }
            Ok(()) => match op {
                StashOp::Apply(_) | StashOp::Pop(_)
                    if self.config.gui.switch_to_files_after_stash_apply =>
                {
                    return self.focus_side_panel(Panel::Files);
                }
                // The entry renamed is stored again as the newest.
                StashOp::Rename { .. } => self.stash.list = ListState::default(),
                _ => {}
            },
            Err(LossFailure::Failed(error)) => {
                self.alert(error);
            }
        }
        vec![]
    }

    pub(super) fn act_on_stash(&mut self, action: Action) -> Vec<Effect> {
        let (Some(index), Some(StashEntry(entry))) =
            (self.stash.selected_index(), self.stash.selected())
        else {
            return vec![];
        };
        let hash = entry.hash.clone();
        let (title, prompt, op) = match action {
            Action::StashApply if self.config.gui.skip_stash_warning => {
                return self.change_stash(StashOp::Apply(hash));
            }
            Action::StashApply => (
                "Stash apply",
                "Are you sure you want to apply this stash entry?",
                StashOp::Apply(hash),
            ),
            Action::StashPop => (
                "Stash pop",
                "Are you sure you want to pop this stash entry?",
                StashOp::Pop(hash),
            ),
            Action::StashDrop => (
                "Stash drop",
                "Are you sure you want to drop the selected stash entry(ies)?",
                StashOp::Drop(hash),
            ),
            _ => {
                self.ask(
                    format!("Rename stash: refs/stash@{{{index}}}"),
                    entry.message.clone(),
                    Prompted::RenameStash { hash },
                );
                return vec![];
            }
        };
        self.confirm(
            title,
            prompt,
            Confirmed::Stash {
                op,
                accepted: Vec::new(),
            },
        );
        vec![]
    }

    /// The merge conflicts view, while the main pane shows it in place of the files' diff.
    pub fn shown_merge(&self) -> Option<&MergeView> {
        self.merge.as_ref().filter(|_| self.diffs_files())
    }

    /// Shows the conflicts read from `path`, if it is still selected, or its diff once it has
    /// none left.
    pub(super) fn conflicts_loaded(
        &mut self,
        path: String,
        result: Result<String, String>,
    ) -> Vec<Effect> {
        let marker_size = self
            .selected_node()
            .and_then(|node| node.file.as_ref())
            .filter(|file| file.path == path.as_bytes() && file.has_inline_merge_conflicts())
            .map(|file| file.conflict_marker_size);
        let (content, marker_size) = match (result, marker_size) {
            (Ok(content), Some(marker_size)) if self.diffs_files() => (content, marker_size),
            (Ok(_), _) => return vec![],
            (Err(error), _) => return self.refuse(&error),
        };
        match &mut self.merge {
            Some(merge) if merge.picker.path == path => merge.picker.reload(content),
            _ => {
                let picker = ConflictPicker::new(path.clone(), content, marker_size);
                self.merge = Some(MergeView::new(picker));
            }
        }
        if (self.merge.as_ref()).is_some_and(|merge| merge.picker.has_conflicts()) {
            self.unmarked = None;
            let page = self.page(PaneId::Main);
            if let Some(merge) = &mut self.merge {
                merge.scroll_to_selection(page);
            }
            return vec![];
        }
        self.merge = None;
        self.unmarked = Some(path);
        self.show_selected_diff()
    }

    /// Does `key` in the merge conflicts view, as lazygit's merge conflicts panel does.
    pub(super) fn merge_act(&mut self, key: MergeKey) -> Vec<Effect> {
        let page = self.page(PaneId::Main);
        let diffs_files = self.diffs_files();
        let Some(merge) = self.merge.as_mut().filter(|_| diffs_files) else {
            return vec![];
        };
        let path = merge.picker.path.clone();
        let written = match key {
            MergeKey::PickHunk => merge.picker.resolve(merge.picker.pick()),
            MergeKey::PickBoth => merge.picker.resolve(Pick::Both),
            MergeKey::Undo => merge.picker.undo(),
            MergeKey::PrevHunk | MergeKey::NextHunk => {
                merge.picker.step_hunk(key == MergeKey::NextHunk);
                merge.scroll_to_selection(page);
                return vec![];
            }
            MergeKey::PrevConflict | MergeKey::NextConflict => {
                merge.picker.step_conflict(key == MergeKey::NextConflict);
                merge.scroll_to_selection(page);
                return vec![];
            }
            MergeKey::Edit => {
                let line = Some(merge.picker.selected_line());
                return vec![Effect::Edit {
                    paths: vec![path],
                    line,
                    diff: None,
                }];
            }
            MergeKey::OpenFile => return vec![Effect::OpenFile { path, diff: None }],
            MergeKey::Options => {
                self.open_merge_options(path);
                return vec![];
            }
        };
        let Some(content) = written else {
            return vec![];
        };
        merge.scroll_to_selection(page);
        let resolved = !merge.picker.has_conflicts();
        let mut effects = self.send_change(Change::WriteFile { path, content });
        // As lazygit, the last conflict resolved goes back to the files.
        if resolved {
            effects.extend(self.leave_main());
        }
        effects
    }

    /// lazygit's merge conflict menu: resolving the file at `path` as a whole.
    pub(super) fn open_merge_options(&mut self, path: String) {
        let merge = |strategy| Chosen::MergeFile(path.clone(), strategy);
        self.open_menu(
            "Resolve merge conflicts",
            vec![
                ("Use current changes", Some('c'), merge(MergeStrategy::Ours)),
                (
                    "Use incoming changes",
                    Some('i'),
                    merge(MergeStrategy::Theirs),
                ),
                ("Use both", Some('b'), merge(MergeStrategy::Union)),
                ("Open external merge tool", Some('m'), Chosen::MergeTool),
            ],
        );
    }

    /// The menu for the selected file, if its conflict has no markers to resolve: the sides to
    /// choose from, or if one deleted or moved it, lazygit's keeping or deleting it, the likelier
    /// first.
    pub(super) fn open_unmarked_menu(&mut self) -> bool {
        let selects_one = self.view(self.focused) == View::Files
            && !self.main_focused
            && !self.files_list.selects_several();
        let Some(file) = self.selected_conflict().filter(|_| selects_one) else {
            return false;
        };
        let Some(conflict) = self.nested().unmarked_conflict(file) else {
            return false;
        };
        let UnmarkedConflict {
            resolutions,
            is_submodule,
            both_have_it,
        } = conflict;
        let resolve = |&resolution: &Resolution| {
            let (label, key) = match resolution {
                Resolution::Ours => ("Use current changes", 'c'),
                Resolution::Theirs => ("Use incoming changes", 'i'),
                Resolution::Keep if is_submodule => ("Use the commit checked out", 'k'),
                Resolution::Keep if both_have_it => ("Keep file as it is", 'k'),
                Resolution::Keep => ("Keep file", 'k'),
                Resolution::Delete if is_submodule => ("Remove submodule", 'd'),
                Resolution::Delete => ("Delete file", 'd'),
            };
            let path = file.path.clone();
            (
                label,
                Some(key),
                Chosen::ResolveConflict { path, resolution },
            )
        };
        let merge_tool = ("Open external merge tool", Some('m'), Chosen::MergeTool);
        let items: Vec<_> = resolutions
            .iter()
            .map(resolve)
            .chain(both_have_it.then_some(merge_tool))
            .collect();
        let title = if both_have_it {
            "Resolve merge conflicts"
        } else {
            "Merge conflicts"
        };
        self.open_menu(title, items);
        true
    }

    /// Tells the user where their uncommitted changes are if git, having stashed them around a
    /// rebase or the like, stashed them for good as they conflicted. It doesn't fail over that.
    pub(super) fn say_what_stayed_stashed(&mut self, snapshot: &Snapshot) {
        let Some(newest) = snapshot.stash.first() else {
            return;
        };
        let is_known = |StashEntry(known): &StashEntry| known.hash == newest.hash;
        // Only a later refresh can tell whether it is new.
        if self.head.is_none()
            || newest.message != "autostash"
            || self.stash.items.iter().any(is_known)
        {
            return;
        }
        let message = if snapshot.files.iter().any(File::has_merge_conflicts) {
            "Your uncommitted changes conflicted when git put them back. They are also in the \
             stash, as 'autostash'."
        } else {
            "Git couldn't put your uncommitted changes back. They are in the stash, as 'autostash'."
        };
        self.alert(message.into());
    }

    /// Takes in what a refresh says of the conflicts: an offer to continue is withdrawn once
    /// the operation has moved on or has conflicts again.
    pub(super) fn conflicts_refreshed(&mut self, snapshot: &Snapshot) {
        self.unmarked = None;
        let had_conflicts = self.has_conflicts();
        let conflicted = snapshot.files.iter().any(File::has_merge_conflicts);
        let conflicts_again = conflicted && !had_conflicts;
        self.popups.close_if(|popup| match popup {
            Popup::Confirm {
                then:
                    Confirmed::ContinueAfterConflicts(stop)
                    | Confirmed::StageAndContinue { stop, .. },
                ..
            } => conflicts_again || snapshot.stop.as_ref() != Some(stop),
            _ => false,
        });
        if had_conflicts && !conflicted {
            self.popups.forget_waiting(is_conflicts_menu);
        }
    }

    /// Whether the last refresh found conflicted files.
    pub(super) fn has_conflicts(&self) -> bool {
        self.files
            .tree
            .files()
            .iter()
            .any(File::has_merge_conflicts)
    }

    /// Those of the focused panel's selected rows that are files.
    pub(super) fn selected_files(&self) -> Vec<&File> {
        let Some((tree, list)) = self.tree(self.view(self.focused)) else {
            return Vec::new();
        };
        let selected = list.selected_range();
        tree.rows()
            .into_iter()
            .take(selected.end() + 1)
            .skip(*selected.start())
            .filter_map(|row| row.node.file.as_ref())
            .collect()
    }

    /// The diff the focused panel's files are of, unless they are the working tree's own.
    fn diff_of_files(&self) -> Option<OfDiff> {
        let commit_files = self
            .commit_files
            .as_ref()
            .filter(|_| self.view(self.focused) == View::CommitFiles)?;
        Some(self.of_diff(FileVersion::Commit(commit_files.hash.clone())))
    }

    pub(super) fn of_diff(&self, version: FileVersion) -> OfDiff {
        OfDiff {
            worktree: self
                .other_worktree_of_diff()
                .map(|worktree| worktree.path.clone()),
            version,
        }
    }

    /// The other worktree that has the branch whose commit is shown checked out, and so the files
    /// as the branch has them, as lazygit's `otherWorktreeOfDiff`.
    pub(super) fn other_worktree_of_diff(&self) -> Option<&Worktree> {
        let branch_commits = self
            .branch_commits
            .as_ref()
            .filter(|_| self.focused == Panel::Branches)?;
        self.branches
            .items
            .iter()
            .find(|branch| branch_commits.of.reference == format!("refs/heads/{}", branch.name))?
            .other_worktree(&self.worktrees.items)
            .filter(|worktree| !worktree.missing)
    }

    pub(super) fn change_stash(&mut self, op: StashOp) -> Vec<Effect> {
        self.change_stash_losing(op, Vec::new())
    }

    /// Does `op`, which asks first if it would lose more than is `accepted`.
    pub(super) fn change_stash_losing(
        &mut self,
        op: StashOp,
        accepted: Vec<DiscardLoss>,
    ) -> Vec<Effect> {
        self.send_change(Change::Stash { op, accepted })
    }

    /// lazygit's discard menu for the selected files and directories: every change, or only the
    /// unstaged ones where there are staged ones too, or for a submodule, its uncommitted ones, or
    /// for a worktree, all of it.
    pub(super) fn discard_changes(&mut self) {
        let nodes = self.selected_nodes();
        let files: Vec<File> = nodes
            .iter()
            .flat_map(|node| node.files())
            .cloned()
            .collect();
        let directories: Vec<BString> = nodes
            .iter()
            .filter(|node| !node.is_file())
            .map(|node| node.path().to_owned())
            .collect();
        let (all, unstaged) = match self.nested().discards(files, directories) {
            DiscardChoices::Submodule { path, reset } => {
                let label = "Stash uncommitted submodule changes and update";
                self.open_menu(path, [(label, None, Chosen::Discard(reset))]);
                return;
            }
            DiscardChoices::Worktree(worktree, remove) => {
                self.open_menu(
                    format!("Remove worktree '{}'?", worktree.name),
                    [("Remove worktree", Some('w'), Chosen::Discard(remove))],
                );
                return;
            }
            DiscardChoices::Files { all, unstaged } => (all, unstaged),
        };
        let unstaged = unstaged.map_or_else(|why| Chosen::Refused(why.into()), Chosen::Discard);
        let confirm = menu_key(&self.config.keybinding.files.confirm_discard);
        self.open_menu(
            "Discard changes",
            [
                ("Discard all changes", confirm, Chosen::Discard(all)),
                ("Discard unstaged changes", Some('u'), unstaged),
            ],
        );
    }

    /// lazygit's `createResetMenu`.
    pub(super) fn open_reset_options(&mut self) {
        let to_head = |mode| Reset::To {
            to: "HEAD".into(),
            mode,
            head: self.head_commit(),
        };
        let everything = if self.submodules.items.is_empty() {
            "Nuke working tree"
        } else {
            "Nuke working tree (and reset submodules)"
        };
        let items = [
            (everything, 'x', Reset::Everything),
            ("Discard unstaged changes", 'u', Reset::Unstaged),
            ("Discard untracked files", 'c', Reset::Untracked),
            ("Discard staged changes", 'S', Reset::Staged),
            ("Soft reset", 's', to_head(ResetMode::Soft)),
            ("Mixed reset", 'm', to_head(ResetMode::Mixed)),
            ("Hard reset", 'h', to_head(ResetMode::Hard)),
        ];
        self.open_menu("Reset", items.map(reset_item));
    }

    /// Starts `op`, which asks first if it would lose more than is `accepted`.
    pub(super) fn discard(&mut self, op: DiscardOp, accepted: Vec<DiscardLoss>) -> Vec<Effect> {
        if let DiscardOp::Lines { ask, .. } = &op
            && (!ask || !accepted.is_empty())
        {
            self.carry_on_from(None);
        }
        self.send_change(Change::Discard { op, accepted })
    }

    pub(super) fn nested(&self) -> Nested<'_> {
        Nested {
            submodules: &self.submodules.items,
            worktrees: &self.worktrees.items,
        }
    }

    /// The selected file, if it has merge conflicts.
    pub(super) fn selected_conflict(&self) -> Option<&File> {
        self.selected_node()?
            .file
            .as_ref()
            .filter(|file| file.has_merge_conflicts())
    }

    /// Stages the files of `nodes`, or unstages them if there is nothing left to stage.
    pub(super) fn toggle_staged(&self, nodes: &[&Node]) -> Vec<Effect> {
        let files: Vec<File> = nodes
            .iter()
            .flat_map(|node| node.files())
            .cloned()
            .collect();
        if files.is_empty() {
            return vec![];
        }
        vec![Effect::Core(Command::Change(Change::ToggleStaged(files)))]
    }

    /// Whether the main pane shows the files panel's selected changes, rather than what the
    /// commits panel has selected.
    pub(super) fn diffs_files(&self) -> bool {
        match self.view(self.focused) {
            View::Files => true,
            View::Status => !self.shows_all_branches_log(),
            _ => false,
        }
    }

    pub(super) fn commit_tree_options(&self) -> Options {
        let can_order = self.config.git.file_orderer().is_some();
        self.commit_layout
            .options(tree_options(&self.config), can_order)
    }

    /// What `ToggleTreeView` lays the focused panel's files out as.
    pub(super) fn next_layout(&self) -> Option<Layout> {
        let view = self.view(self.focused);
        let (tree, _) = self.tree(view)?;
        let can_order = self.config.git.file_orderer().is_some();
        Some(match tree.layout() {
            Layout::Flat if can_order => Layout::Ordered,
            layout => layout.toggled(),
        })
    }

    pub(super) fn change_layout(&mut self) -> Vec<Effect> {
        let Some(layout) = self.next_layout() else {
            return vec![];
        };
        let view = self.view(self.focused);
        if view == View::Files {
            return self.lay_out_files(layout);
        }
        let effects = self.change_tree(|tree| tree.set_layout(layout));
        self.commit_layout.choose(layout);
        let ordering = self.show_in_order(view);
        effects.into_iter().chain(ordering).collect()
    }

    fn lay_out_files(&mut self, layout: Layout) -> Vec<Effect> {
        let height = self.panel_height(Panel::Files);
        let ordering =
            rebuild_tree_in_view(&mut self.files, &mut self.files_list, height, |files| {
                files.lay_out(layout)
            });
        let shown = self.show_selected_diff();
        let ordering = ordering.map(Effect::Core);
        shown.into_iter().chain(ordering).collect()
    }

    /// Unlike a commit's files, the selected path stays selected even on the first row: the order
    /// may come while the user is about to stage it.
    pub(super) fn uncommitted_files_ordered(
        &mut self,
        paths: Result<Vec<String>, String>,
    ) -> Vec<Effect> {
        let (changed, again) = rebuild_tree(&mut self.files, &mut self.files_list, |files| {
            files.ordered(paths)
        });
        match changed {
            Ok(true) => {
                let height = self.panel_height(Panel::Files);
                let rows = self.files.tree.rows().len();
                self.files_list.scroll_to_selection(rows, height);
            }
            Ok(false) => {}
            Err(error) => self.notice = Some(error),
        }
        again.map(Effect::Core).into_iter().collect()
    }

    /// The commits that the files `view` shows change between.
    pub(super) fn range_of(&self, view: View) -> Option<DiffRange> {
        match view {
            View::CommitFiles => {
                let shown = self.commit_files.as_ref()?;
                Some((shown.parent.clone(), shown.hash.clone()))
            }
            View::ReviewFiles => self.reviews.review()?.range(),
            _ => None,
        }
    }

    /// Shows the diff of what is selected in `view`, with its files in the renderer's order if they
    /// are laid out by it, which is asked for if it isn't known yet.
    pub(super) fn show_in_order(&mut self, view: View) -> Vec<Effect> {
        let range = self
            .range_of(view)
            .filter(|_| self.config.git.file_orderer().is_some());
        let layout = self.tree(view).map(|(tree, _)| tree.layout());
        let wanted = range
            .zip(layout)
            .and_then(|(range, layout)| self.commit_layout.want_order(layout, &range));
        let mut ordering = None;
        match wanted {
            Some(WantedOrder::Known(paths)) => self.put_in_order(view, paths),
            Some(WantedOrder::Ask(command)) => ordering = Some(Effect::Core(*command)),
            None => {}
        }
        let shown = self.show_selected_diff();
        shown.into_iter().chain(ordering).collect()
    }

    /// Keeps the selected path selected, or the first row until the user has moved from it.
    fn put_in_order(&mut self, view: View, paths: Vec<BString>) {
        let panel = match &self.commit_files {
            Some(commit_files) if view == View::CommitFiles => commit_files.panel,
            _ => Panel::Branches,
        };
        let height = self.panel_height(panel);
        let is_reading = self.main_focused;
        let Some((tree, list)) = self.tree_mut(view) else {
            return;
        };
        let is_untouched = !is_reading && list.selected == 0 && list.range.is_none();
        rebuild_tree_in_view(tree, list, height, |tree| {
            tree.set_order(paths);
        });
        if is_untouched {
            list.selected = 0;
            list.scroll_to_selection(tree.rows().len(), height);
        }
    }

    pub(super) fn files_ordered(
        &mut self,
        range: DiffRange,
        paths: Result<Vec<String>, String>,
    ) -> Vec<Effect> {
        let paths = match self.commit_layout.ordered(range.clone(), paths) {
            Ok(paths) => paths,
            Err(error) => {
                self.notice = Some(error);
                return vec![];
            }
        };
        for view in [View::CommitFiles, View::ReviewFiles] {
            if self.range_of(view).as_ref() == Some(&range) {
                self.put_in_order(view, paths.clone());
            }
        }
        if self.range_of(self.view(self.focused)).is_some() {
            self.show_selected_diff()
        } else {
            vec![]
        }
    }

    /// Changes the focused panel's tree with `change`, keeping the selected path where it is still
    /// shown, and in view.
    pub(super) fn change_tree(&mut self, change: impl FnOnce(&mut FileTree)) -> Vec<Effect> {
        let height = self.panel_height(self.focused);
        let Some((tree, list)) = self.tree_mut(self.view(self.focused)) else {
            return vec![];
        };
        rebuild_tree_in_view(tree, list, height, change);
        self.show_selected_diff()
    }

    /// The tree of files `view` shows, and its selection.
    pub(super) fn tree(&self, view: View) -> Option<(&FileTree, &ListState)> {
        match view {
            View::Files => Some((&self.files.tree, &self.files_list)),
            View::CommitFiles => self
                .commit_files
                .as_ref()
                .map(|commit_files| (&commit_files.files, &commit_files.list)),
            View::ReviewFiles => self.reviews.files().map(|files| (&files.tree, &files.list)),
            _ => None,
        }
    }

    pub(super) fn tree_mut(&mut self, view: View) -> Option<(&mut FileTree, &mut ListState)> {
        match view {
            View::Files => Some((&mut self.files.tree, &mut self.files_list)),
            View::CommitFiles => self
                .commit_files
                .as_mut()
                .map(|commit_files| (&mut commit_files.files, &mut commit_files.list)),
            View::ReviewFiles => self
                .reviews
                .files_mut()
                .map(|files| (&mut files.tree, &mut files.list)),
            _ => None,
        }
    }

    /// The file or directory selected in the focused panel, if it shows a tree of files.
    pub(super) fn focused_node(&self) -> Option<&Node> {
        let (tree, list) = self.tree(self.view(self.focused))?;
        Some(tree.rows().get(list.selected)?.node)
    }

    pub fn selected_node(&self) -> Option<&Node> {
        self.files
            .tree
            .rows()
            .get(self.files_list.selected)
            .map(|row| row.node)
    }

    /// The selected files and directories, less those inside a directory also selected.
    pub(super) fn selected_nodes(&self) -> Vec<&Node> {
        self.files.tree.nodes(self.files_list.selected_range())
    }

    /// As lazygit, escape in a submodule goes back to the repository it was entered from.
    pub(super) fn return_to_parent(&mut self) -> Vec<Effect> {
        let Some(parent) = self.parent_repos.last() else {
            return vec![];
        };
        self.leave(Leaving::Open(Opening {
            path: parent.clone(),
            going: Going::Back,
            open_on: None,
        }))
    }

    pub(super) fn edit_files(&mut self) -> Vec<Effect> {
        if self.list_len(self.focused) == 0 {
            return vec![];
        }
        let paths = self
            .selected_files()
            .into_iter()
            .map(|file| file.path.to_string())
            .collect();
        vec![Effect::Edit {
            paths,
            line: None,
            diff: self.diff_of_files(),
        }]
    }

    pub(super) fn open_file(&mut self) -> Vec<Effect> {
        let Some(node) = self.focused_node() else {
            return vec![];
        };
        vec![Effect::OpenFile {
            path: node.path().to_string(),
            diff: self.diff_of_files(),
        }]
    }

    pub(super) fn toggle_directory(&mut self) {
        let height = self.panel_height(self.focused);
        if let Some((tree, list)) = self.tree_mut(self.view(self.focused)) {
            tree.toggle_collapsed(list.selected);
            list.scroll_to_selection(tree.rows().len(), height);
        }
    }

    pub(super) fn switch_worktree(&mut self) -> Vec<Effect> {
        let Some(worktree) = self.worktrees.selected() else {
            return vec![];
        };
        if worktree.current {
            return self.refuse("You are already in the selected worktree");
        }
        self.leave(Leaving::Open(Opening {
            path: worktree.path.clone(),
            going: Going::Across,
            open_on: Some(OpenOn::Worktrees),
        }))
    }

    pub(super) fn remove_worktree(&mut self) -> Vec<Effect> {
        let Some(worktree) = self.worktrees.selected() else {
            return vec![];
        };
        if worktree.main {
            return self.refuse("You cannot remove the main worktree!");
        }
        if worktree.current {
            return self.refuse("You cannot remove the current worktree!");
        }
        let path = worktree.path.clone();
        self.discard(DiscardOp::Worktree(path), Vec::new())
    }

    pub(super) fn enter_submodule(&mut self) -> Vec<Effect> {
        let Some(submodule) = self.submodules.selected() else {
            return vec![];
        };
        if !submodule.checked_out {
            let name = &submodule.name;
            return self.refuse(format!("{name} isn't checked out. Update it first"));
        }
        self.leave(Leaving::Open(Opening {
            path: submodule.path.clone(),
            going: Going::Into,
            open_on: None,
        }))
    }

    pub(super) fn open_stash_options(&mut self) {
        let items = [
            ('a', StashKind::Tracked),
            ('i', StashKind::KeepIndex),
            ('U', StashKind::IncludeUntracked),
            ('s', StashKind::Staged),
            ('u', StashKind::Unstaged),
            ('p', StashKind::Snapshot),
        ];
        self.open_menu(
            "Stash options",
            items.map(|(key, kind)| {
                let then = Chosen::Act(Action::Stash(kind));
                (stash_label(kind), Some(key), then)
            }),
        );
    }

    pub(super) fn open_ignore_options(&mut self) {
        let Some(path) = self.selected_node().map(|node| node.path().to_owned()) else {
            return;
        };
        let items = [
            ("Add to .gitignore", 'i', IgnoreIn::Gitignore),
            ("Add to .git/info/exclude", 'e', IgnoreIn::Exclude),
        ];
        self.open_menu(
            "Ignore or exclude file",
            items.map(|(label, key, ignore_in)| {
                let path = path.clone();
                (label, Some(key), Chosen::Ignore { path, ignore_in })
            }),
        );
    }

    pub(super) fn ignore(&mut self, path: BString, ignore_in: IgnoreIn) -> Vec<Effect> {
        if !self.files.tree.is_tracked(path.as_ref()) {
            return self.send_change(Change::Ignore {
                path,
                untrack: false,
                ignore_in,
            });
        }
        let is_directory =
            (self.files.tree.node_at(path.as_ref())).is_some_and(|node| !node.is_file());
        let what = if is_directory {
            "a directory with tracked files"
        } else {
            "a tracked file"
        };
        let (title, verb) = match ignore_in {
            IgnoreIn::Gitignore => ("Ignore tracked file", "ignore"),
            IgnoreIn::Exclude => ("Exclude tracked file", "exclude"),
        };
        self.confirm(
            title,
            format!("Are you sure you want to {verb} {what}?"),
            Confirmed::IgnoreTracked { path, ignore_in },
        );
        vec![]
    }

    pub(super) fn open_status_filter_options(&mut self) {
        let current = self.files.tree.status_filter();
        let items = [
            ("Show only staged files", 's', Some(StatusFilter::Staged)),
            (
                "Show only unstaged files",
                'u',
                Some(StatusFilter::Unstaged),
            ),
            ("Show only tracked files", 't', Some(StatusFilter::Tracked)),
            (
                "Show only untracked files",
                'T',
                Some(StatusFilter::Untracked),
            ),
            ("No filter", 'r', None),
        ];
        self.open_menu(
            "Filtering",
            items.map(|(label, key, filter)| {
                let label = radio_label(label, filter == current);
                (label, Some(key), Chosen::FilterFiles(filter))
            }),
        );
    }

    pub(super) fn worktree_added(
        &mut self,
        path: String,
        result: Result<(), String>,
    ) -> Vec<Effect> {
        match result {
            // Switching would close the popup in use.
            Ok(()) if self.in_use() => {
                let toast = format!("Added worktree {path}");
                vec![self.toast(toast, status::Kind::Toast)]
            }
            // As lazygit, a new worktree is switched to.
            Ok(()) => self.leave(Leaving::Open(Opening {
                path: path.into(),
                going: Going::Across,
                open_on: Some(OpenOn::Worktrees),
            })),
            Err(error) => {
                self.alert(error);
                vec![]
            }
        }
    }

    pub(super) fn files_keys(&self) -> Vec<ViewKey<'_>> {
        let keys = &self.config.keybinding;
        let universal = &keys.universal;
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
            (&keys.files.ignore_file, Action::IgnoreOptions, None),
            (
                &keys.files.open_status_filter,
                Action::StatusFilterOptions,
                None,
            ),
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
            (&universal.copy_to_clipboard, Action::CopySelected, None),
            (&universal.open_diff_tool, Action::OpenDiffTool, None),
            (
                &keys.files.copy_file_info_to_clipboard,
                Action::CopyFileMenu,
                None,
            ),
            (&keys.files.toggle_tree_view, Action::ToggleTreeView, None),
        ]);
        view_keys.extend(self.tree_keys());
        view_keys.push((&keys.files.fetch, Action::Fetch, None));
        view_keys
    }

    /// The keys folding the directories of any tree of files.
    pub(super) fn tree_keys(&self) -> [ViewKey<'_>; 3] {
        let keys = &self.config.keybinding;
        [
            (&keys.files.collapse_all, Action::CollapseAll, None),
            (&keys.files.expand_all, Action::ExpandAll, None),
            (&keys.universal.go_into, Action::ToggleDirectory, None),
        ]
    }

    pub(super) fn worktrees_keys(&self) -> Vec<ViewKey<'_>> {
        let universal = &self.config.keybinding.universal;
        vec![
            (&universal.new, Action::NewWorktree, Some("New worktree")),
            (&universal.select, Action::SwitchWorktree, Some("Switch")),
            (&universal.remove, Action::RemoveWorktree, Some("Remove")),
            (&universal.go_into, Action::SwitchWorktree, None),
        ]
    }

    pub(super) fn stash_keys(&self) -> Vec<ViewKey<'_>> {
        let keys = &self.config.keybinding;
        let universal = &keys.universal;
        vec![
            (&universal.select, Action::StashApply, Some("Apply")),
            (&keys.stash.pop_stash, Action::StashPop, Some("Pop")),
            (&universal.remove, Action::StashDrop, Some("Drop")),
            (&keys.stash.rename_stash, Action::StashRename, None),
            (&universal.go_into, Action::OpenCommitFiles, None),
        ]
    }

    /// The keys committing the staged changes take, the first named in the options bar.
    pub(super) fn commit_keys(&self) -> [ViewKey<'_>; 5] {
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
            (
                &keys.find_base_commit_for_fixup,
                Action::FindFixupBase,
                None,
            ),
        ]
    }

    pub(super) fn merge_keys(&self) -> [ViewKey<'_>; 10] {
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
}

pub(super) fn reset_item((label, key, reset): (&str, char, Reset)) -> (&str, Option<char>, Chosen) {
    (label, Some(key), Chosen::Discard(DiscardOp::Reset(reset)))
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;
    use poorgit_config::Background;
    use poorgit_core::{CommitsOf, DiffRequest, Event, RebaseOp, Source};
    use poorgit_git::{DiffSide, Discards, Head, Operation, OperationStep, StashKind};

    use crate::Config;
    use crate::app::tests::{
        CONFLICTED, FILE1_DIFF, NEWEST_STASH, OLDER_STASH, app_on_branch, app_with,
        app_with_branches, app_with_reflog_and_tags, app_with_stash, app_with_worktrees, changes,
        commit_files_app, commits_panel, confirm_title, diff_request, discard, empty_app,
        empty_snapshot, file, files_read, files_row, git_commit, into_commit_file, key,
        key_at_once, labels_shown, listed_paths, menu_labels, merging_app, mouse, order_files,
        rebase_effect, refresh_during, render_request, rendered, renders, rows, shown_status,
        stash_effect, tracking, type_text,
    };
    use crate::app::{Message, Mouse};

    #[test]
    fn diffs_staged_untracked_and_directory_changes() {
        let (mut app, _) = app_with(vec![file(b"M ", "dir/staged"), file(b"??", "untracked")]);
        assert_eq!(
            app.selected_node().map(|node| node.path().to_string()),
            Some(".".into())
        );
        assert_eq!(
            renders(&key(&mut app, "j")),
            [diff_request("dir", DiffSide::Staged)]
        );
        assert_eq!(
            renders(&key(&mut app, "j")),
            [diff_request("dir/staged", DiffSide::Staged)]
        );
        assert_eq!(
            renders(&key(&mut app, "j")),
            [diff_request("untracked", DiffSide::Untracked)]
        );
        assert_eq!(key(&mut app, "j"), [], "the last row stays selected");
    }

    #[test]
    fn keeps_the_selected_path_when_switching_to_a_flat_list() {
        let (mut app, _) = app_with(vec![file(b"??", "a"), file(b" M", "dir/b")]);
        key(&mut app, "j");
        key(&mut app, "j");
        key(&mut app, "j");
        assert_eq!(
            app.selected_node().map(|node| node.path().to_string()),
            Some("dir/b".into())
        );
        key(&mut app, "`");
        assert_eq!(
            app.selected_node().map(|node| node.path().to_string()),
            Some("dir/b".into())
        );
    }

    #[test]
    fn orders_the_files_again_on_every_refresh_and_keeps_the_selected_path() {
        let changed = || ["a", "b", "c"].map(|path| file(b" M", path)).to_vec();
        let asks = Effect::Core(Command::OrderUncommittedFiles);
        let ordered = |app: &mut App, paths: Result<[&str; 3], &str>| {
            app.update(Message::Core(Event::UncommittedFilesOrdered(
                paths
                    .map(|paths| paths.map(String::from).to_vec())
                    .map_err(str::to_owned),
            )))
        };
        let by_path = ["a", "b", "c"].map(String::from).to_vec();
        let (mut app, effects) = app_with(changed());
        order_files(&mut app);
        assert!(!effects.contains(&asks), "it opens as a tree");

        assert!(!key(&mut app, "`").contains(&asks), "a flat list");
        assert!(key(&mut app, "`").contains(&asks));
        assert_eq!(listed_paths(&app), (by_path.clone(), 0));
        assert_eq!(ordered(&mut app, Ok(["c", "b", "a"])), []);
        let by_order = ["c", "b", "a"].map(String::from).to_vec();
        assert_eq!(listed_paths(&app), (by_order.clone(), 2), "stays on a");

        assert!(refresh_during(&mut app, changed(), None).contains(&asks));
        assert!(!refresh_during(&mut app, changed(), None).contains(&asks));
        assert_eq!(ordered(&mut app, Err("no order")), [asks], "outdated");
        assert_eq!(app.notice.take().as_deref(), Some("no order"));
        assert_eq!(listed_paths(&app), (by_order, 2), "as it last was");
        ordered(&mut app, Ok(["b", "a", "c"]));
        let by_order = ["b", "a", "c"].map(String::from).to_vec();
        assert_eq!(listed_paths(&app), (by_order, 1));

        key(&mut app, "`");
        assert_eq!(app.files.tree.layout(), Layout::Tree);
    }

    #[test]
    fn selects_the_file_row_clicked() {
        let (mut app, _) = app_with(vec![file(b" M", "a"), file(b" M", "b")]);
        let (column, row) = files_row(&app, 2);
        assert_eq!(
            renders(&mouse(&mut app, Mouse::Click, column, row)),
            [diff_request("b", DiffSide::Unstaged)]
        );
        let (column, row) = files_row(&app, 7);
        assert_eq!(
            mouse(&mut app, Mouse::Click, column, row),
            [],
            "below the last row"
        );
        assert_eq!(app.files_list.selected, 2);
    }

    #[test]
    fn drops_a_rendering_for_a_file_no_longer_selected() {
        let (mut app, effects) = app_with(vec![file(b" M", "a"), file(b" M", "b")]);
        let stale = render_request(&effects);
        key(&mut app, "j");
        rendered(&mut app, &stale, 0, rows(5, "a"), true);
        assert!(app.main.shown.is_none());
        assert!(
            app.main.pending_request().is_some(),
            "b's rendering is still awaited"
        );
    }

    #[test]
    fn moves_between_panels() {
        let (mut app, _) = app_with(vec![]);
        key(&mut app, "l");
        assert_eq!(app.focused, Panel::Branches);
        key(&mut app, "5");
        key(&mut app, "l");
        assert_eq!(app.focused, Panel::Status, "wraps around");
        key(&mut app, "h");
        assert_eq!(app.focused, Panel::Stash);
    }

    #[test]
    fn shows_and_applies_pops_drops_and_renames_stash_entries() {
        let mut app = app_with_stash();
        let effects = key(&mut app, "5");
        assert!(
            effects.iter().any(|effect| matches!(
                effect,
                Effect::Render {
                    pane: PaneId::Main,
                    request: DiffRequest {
                        source: Source::Stash(0),
                        ..
                    },
                    ..
                }
            )),
            "{effects:?}"
        );
        key(&mut app, "j");
        for (label, op) in [
            ("<space>", StashOp::Apply(OLDER_STASH.into())),
            ("g", StashOp::Pop(OLDER_STASH.into())),
            ("d", StashOp::Drop(OLDER_STASH.into())),
        ] {
            assert_eq!(key(&mut app, label), [], "{label} asks first");
            assert_eq!(key(&mut app, "<enter>"), [stash_effect(op)], "{label}");
        }
        key(&mut app, "r");
        assert!(matches!(
            app.popups.shown(),
            Some(Popup::Prompt { title, input, .. })
                if title == "Rename stash: refs/stash@{1}" && input.text() == "On main: older"
        ));
        key(&mut app, "<c-u>");
        type_text(&mut app, "kept");
        assert_eq!(
            key(&mut app, "<enter>"),
            [stash_effect(StashOp::Rename {
                hash: OLDER_STASH.into(),
                message: "kept".into()
            })]
        );
        app.update(Message::Core(Event::StashDone {
            op: StashOp::Rename {
                hash: OLDER_STASH.into(),
                message: "kept".into(),
            },
            result: Ok(()),
        }));
        assert_eq!(app.stash.list.selected, 0, "the renamed entry is newest");
    }

    #[test]
    fn goes_to_the_files_once_a_stash_entry_is_applied() {
        let mut app = app_with_stash();
        key(&mut app, "5");
        let effects = app.update(Message::Core(Event::StashDone {
            op: StashOp::Pop(NEWEST_STASH.into()),
            result: Ok(()),
        }));
        assert_eq!(app.focused, Panel::Files);
        assert!(!effects.is_empty(), "the files' diff is shown");
    }

    #[test]
    fn stashes_every_change_with_a_message() {
        let mut app = app_with_stash();
        key(&mut app, "s");
        type_text(&mut app, "wip");
        assert_eq!(
            key(&mut app, "<enter>"),
            [stash_effect(StashOp::Push {
                kind: StashKind::Tracked,
                message: "wip".into()
            })]
        );
        assert_eq!(shown_status(&app).as_deref(), Some("Stashing"));
        let (mut clean, _) = app_with(vec![]);
        assert_eq!(key(&mut clean, "s"), []);
        assert_eq!(clean.notice.as_deref(), Some("You have no files to stash"));
    }

    #[test]
    fn stashes_the_kind_of_changes_picked_from_the_stash_options() {
        for (picked, kind) in [
            ("a", StashKind::Tracked),
            ("i", StashKind::KeepIndex),
            ("U", StashKind::IncludeUntracked),
            ("s", StashKind::Staged),
            ("u", StashKind::Unstaged),
            ("p", StashKind::Snapshot),
        ] {
            let (mut app, _) = app_with(vec![file(b"MM", "a")]);
            key(&mut app, "S");
            key(&mut app, picked);
            type_text(&mut app, "wip");
            assert_eq!(
                key(&mut app, "<enter>"),
                [stash_effect(StashOp::Push {
                    kind,
                    message: "wip".into()
                })]
            );
        }
    }

    #[test]
    fn has_git_ignore_a_file_asking_first_if_it_is_tracked() {
        let ignore = |path: &str, untrack, ignore_in| {
            Effect::Core(Command::Change(Change::Ignore {
                path: path.into(),
                untrack,
                ignore_in,
            }))
        };
        let files = vec![
            file(b"??", "new"),
            file(b" M", "old"),
            file(b" M", "src/old"),
            file(b"??", "src/zzz"),
        ];
        let (mut app, _) = app_with(files);
        app.files
            .tree
            .set_status_filter(Some(StatusFilter::Untracked));
        let rows = |app: &App| -> Vec<String> {
            let rows = app.files.tree.rows();
            (rows.iter().map(|row| row.node.path().to_string())).collect()
        };
        assert_eq!(rows(&app), [".", "new", "src", "src/zzz"]);
        assert_eq!(key(&mut app, "i"), []);
        assert_eq!(
            app.notice.as_deref(),
            Some("Cannot ignore the whole repository")
        );

        app.files_list.selected = 2;
        key(&mut app, "i");
        assert_eq!(key(&mut app, "e"), []);
        assert_eq!(confirm_title(&app), Some("Exclude tracked file"));
        assert_eq!(
            key(&mut app, "<enter>"),
            [ignore("src", true, IgnoreIn::Exclude)],
            "for the tracked file hidden in it"
        );

        app.files_list.selected = 1;
        key(&mut app, "i");
        assert_eq!(
            key(&mut app, "i"),
            [ignore("new", false, IgnoreIn::Gitignore)]
        );
    }

    #[test]
    fn filters_the_files_by_status() {
        let (mut app, _) = app_with(vec![file(b"M ", "a"), file(b" M", "b"), file(b"??", "c")]);
        let shown = |app: &App| -> Vec<String> {
            let files = app.files.tree.root().files();
            files.map(|file| file.path.to_string()).collect()
        };
        for (picked, files) in [
            ("s", vec!["a"]),
            ("u", vec!["b", "c"]),
            ("t", vec!["a", "b"]),
            ("T", vec!["c"]),
            ("r", vec!["a", "b", "c"]),
        ] {
            key(&mut app, "<ctrl+b>");
            key(&mut app, picked);
            assert_eq!(shown(&app), files, "{picked}");
        }
        key(&mut app, "<ctrl+b>");
        assert_eq!(
            labels_shown(&app),
            [
                "( ) Show only staged files",
                "( ) Show only unstaged files",
                "( ) Show only tracked files",
                "( ) Show only untracked files",
                "(•) No filter",
            ]
        );
    }

    #[test]
    fn refuses_to_stash_only_untracked_files_without_including_them() {
        let (mut app, _) = app_with(vec![file(b"??", "new")]);
        key(&mut app, "s");
        assert_eq!(app.notice.as_deref(), Some("You have no files to stash"));
        assert_eq!(app.popups.shown(), None);
        key(&mut app, "S");
        key(&mut app, "s");
        assert_eq!(
            app.notice.as_deref(),
            Some("You have no tracked/staged files to stash")
        );
        key(&mut app, "S");
        key(&mut app, "U");
        assert!(matches!(
            app.popups.shown(),
            Some(Popup::Prompt {
                then: Prompted::Stash(StashKind::IncludeUntracked),
                ..
            })
        ));
    }

    #[test]
    fn switches_tabs_with_a_focused_panels_jump_key_once_set() {
        let mut config = Config::default();
        config.gui.switch_tabs_with_panel_jump_keys = true;
        let mut app = App::new("repo".into(), config, Background::Dark);
        app.update(Message::Core(Event::Refreshed(Ok(Box::new(
            empty_snapshot(Vec::new()),
        )))));
        assert_eq!(app.focused, Panel::Files);
        key(&mut app, "]");
        assert_eq!(app.view(Panel::Files), View::Worktrees);
        key(&mut app, "3");
        assert_eq!(app.view(Panel::Branches), View::LocalBranches);
        key(&mut app, "3");
        assert_eq!(app.view(Panel::Branches), View::Remotes);
        key(&mut app, "3");
        assert_eq!(app.view(Panel::Branches), View::Tags);
        key(&mut app, "3");
        assert_eq!(app.view(Panel::Branches), View::PullRequests);
        key(&mut app, "3");
        assert_eq!(app.view(Panel::Branches), View::LocalBranches);
        key(&mut app, "2");
        assert_eq!(
            (app.focused, app.view(Panel::Files)),
            (Panel::Files, View::Worktrees),
            "jumping from another panel keeps its tab"
        );
        app.main_focused = true;
        key(&mut app, "2");
        assert_eq!(
            (app.main_focused, app.view(Panel::Files)),
            (false, View::Worktrees),
            "from the main view, it goes back to the panel"
        );
        key(&mut app, "5");
        key(&mut app, "5");
        assert_eq!(app.view(Panel::Stash), View::Stash, "which has no tabs");
    }

    /// The files panel of a repository with a submodule at `lib` and a linked worktree at `tree`.
    fn app_with_repositories(files: Vec<File>) -> App {
        let mut app = app_with_worktrees();
        key(&mut app, "[");
        let mut worktrees = app.worktrees.items.clone();
        worktrees[1].path = "/code/repo/tree".into();
        let snapshot = Snapshot {
            worktrees,
            submodules: app.submodules.items.clone(),
            ..empty_snapshot(files)
        };
        app.update(Message::Core(Event::Refreshed(Ok(Box::new(snapshot)))));
        app
    }

    #[test]
    fn discards_a_submodule_or_worktree_on_its_own() {
        for (path, menu_key, op) in [
            ("lib", "<enter>", DiscardOp::Submodule("lib".into())),
            ("tree", "w", DiscardOp::Worktree("/code/repo/tree".into())),
        ] {
            let mut app = app_with_repositories(vec![file(b"??", path)]);
            key(&mut app, "d");
            assert_eq!(key(&mut app, menu_key), [discard(op)]);
        }
        for (path, refused) in [
            ("lib", "Multiselection not supported for submodules"),
            ("tree", "Multiselection not supported for worktrees"),
        ] {
            let mut app = app_with_repositories(vec![file(b"D ", path), file(b"??", path)]);
            key(&mut app, "d");
            assert!(app.popups.shown().is_some(), "one, with two changes");
            let mut app = app_with_repositories(vec![file(b" M", "a"), file(b" M", path)]);
            assert_eq!(key(&mut app, "d"), []);
            assert_eq!(app.notice.as_deref(), Some(refused));
            assert_eq!(app.popups.shown(), None);
        }
    }

    #[test]
    fn stages_the_selected_files_and_directories_or_all() {
        let files = || {
            vec![
                file(b" M", "a"),
                file(b"??", "dir/new"),
                file(b"UU", "dir/x"),
                file(b"M ", "z"),
            ]
        };
        let toggle = |files: &[File]| {
            [Effect::Core(Command::Change(Change::ToggleStaged(
                files.to_vec(),
            )))]
        };
        let (mut app, _) = app_with(files());
        // The conflict shows alone until it's resolved.
        assert_eq!(key(&mut app, "a"), toggle(&files()[2..3]));
        app.files.tree.set_status_filter(None);
        key(&mut app, "<");
        assert_eq!(key(&mut app, "a"), toggle(&files()));
        assert_eq!(key(&mut app, "<space>"), toggle(&files()));
        key(&mut app, "j");
        assert_eq!(key(&mut app, "<space>"), toggle(&files()[..1]));
        key(&mut app, "v");
        key(&mut app, "j");
        key(&mut app, "j");
        assert_eq!(key(&mut app, "<space>"), toggle(&files()[..3]));

        let (mut app, _) = app_with(Vec::new());
        assert_eq!(key(&mut app, "a"), []);
        assert_eq!(key(&mut app, "<space>"), []);
    }

    #[test]
    fn resolves_a_conflict_without_markers_from_the_menu() {
        let binary = File {
            conflict_marker_size: 0,
            ..file(b"UU", "a")
        };
        for open in ["<space>", "<enter>", "M"] {
            let (mut app, effects) = app_with(vec![binary.clone()]);
            assert_eq!(
                renders(&effects).len(),
                1,
                "its diff, as there are no markers"
            );
            assert_eq!(key(&mut app, open), []);
            assert_eq!(
                menu_labels(&app),
                [
                    (Some('c'), "Use current changes".into()),
                    (Some('i'), "Use incoming changes".into()),
                    (Some('k'), "Keep file as it is".into()),
                    (Some('d'), "Delete file".into()),
                    (Some('m'), "Open external merge tool".into()),
                ]
            );
            assert_eq!(
                key(&mut app, "i"),
                [Effect::Core(Command::Change(Change::ResolveConflict {
                    path: "a".into(),
                    resolution: Resolution::Theirs
                }))]
            );
        }
    }

    #[test]
    fn resolves_a_submodules_conflict_as_the_commit_checked_out() {
        let conflict = File {
            conflict_marker_size: 0,
            ..file(b"UU", "lib")
        };
        let (mut app, _) = app_with(vec![conflict]);
        let with_submodule = app_with_worktrees();
        app.worktrees.items = with_submodule.worktrees.items;
        app.submodules.items = with_submodule.submodules.items;
        assert_eq!(key(&mut app, "<space>"), []);
        assert_eq!(
            menu_labels(&app),
            [
                (Some('k'), "Use the commit checked out".into()),
                (Some('m'), "Open external merge tool".into()),
            ]
        );
        assert_eq!(
            key(&mut app, "k"),
            [Effect::Core(Command::Change(Change::ResolveConflict {
                path: "lib".into(),
                resolution: Resolution::Keep
            }))]
        );
    }

    #[test]
    fn keeps_or_deletes_a_file_one_side_deleted() {
        let keep = (Some('k'), "Keep file".to_owned());
        let delete = (Some('d'), "Delete file".to_owned());
        for (status, labels) in [
            (b"UD", vec![delete.clone(), keep.clone()]),
            (b"AU", vec![keep, delete.clone()]),
            (b"DD", vec![delete]),
        ] {
            for open in ["<space>", "<enter>", "M"] {
                let (mut app, _) = app_with(vec![file(status, "a")]);
                assert_eq!(key(&mut app, open), []);
                assert_eq!(menu_labels(&app), labels);
                assert_eq!(
                    key(&mut app, "d"),
                    [Effect::Core(Command::Change(Change::ResolveConflict {
                        path: "a".into(),
                        resolution: Resolution::Delete
                    }))]
                );
            }
        }
    }

    #[test]
    fn discards_no_unstaged_changes_of_a_conflict() {
        for status in [b"AA", b"AU", b"DD", b"DU"] {
            let (mut app, _) = app_with(vec![file(b"MM", "a"), file(status, "conflict")]);
            // All of them, rather than the conflict alone.
            app.files.tree.set_status_filter(None);
            app.files_list.selected = 0;
            key(&mut app, "d");
            assert_eq!(key(&mut app, "u"), []);
            assert_eq!(
                app.notice.as_deref(),
                Some("Files with merge conflicts have no staged version to go back to.")
            );
        }
    }

    #[test]
    fn shows_the_new_file_where_one_is_staged_as_deleted() {
        let (mut app, _) = app_with(vec![file(b"D ", "x"), file(b"??", "x")]);
        let effects = key(&mut app, "j");
        let sides: Vec<&Source> = effects
            .iter()
            .filter_map(|effect| match effect {
                Effect::Render { request, .. } => Some(&request.source),
                _ => None,
            })
            .collect();
        assert_eq!(
            sides,
            [
                &Source::Side(DiffSide::Untracked),
                &Source::Side(DiffSide::Staged)
            ]
        );
    }

    #[test]
    fn asks_before_discarding_what_would_be_lost_for_good() {
        let (mut app, _) = app_with(vec![file(b"??", "nested")]);
        key(&mut app, "d");
        let effects = key(&mut app, "x");
        let [Effect::Core(Command::Change(Change::Discard { op, accepted }))] = &effects[..] else {
            panic!("{effects:?}");
        };
        assert_eq!(accepted, &[]);
        let losses = vec![
            DiscardLoss::History("nested".into()),
            DiscardLoss::Changes("in/tree".into()),
            DiscardLoss::Commits("in/tree".into()),
            DiscardLoss::Submodules("in/tree".into()),
            DiscardLoss::Ignored((0..12).map(|index| format!("in/tree/{index}")).collect()),
        ];
        let would_lose = || {
            Message::Core(Event::Discarded {
                op: op.clone(),
                result: Err(LossFailure::Losing(losses.clone())),
            })
        };
        assert_eq!(app.update(would_lose()), [Effect::GiveTimeToRead(1)]);
        let Some(Popup::Confirm { title, prompt, .. }) = app.popups.shown() else {
            panic!("{:?}", app.popups.shown());
        };
        assert_eq!(title, "Discard changes");
        assert_eq!(
            prompt,
            "Discarding this also discards the following. Are you sure?\n\n\
             - 'nested': the repository with all of its history\n\
             - 'in/tree': uncommitted changes\n\
             - 'in/tree': commits that are on no branch\n\
             - 'in/tree': the history of its submodules\n\
             - ignored: in/tree/0, in/tree/1, in/tree/2, in/tree/3, in/tree/4, in/tree/5, \
             in/tree/6, in/tree/7, in/tree/8, in/tree/9, and 2 more"
        );
        assert_eq!(key(&mut app, "<esc>"), []);
        assert_eq!(app.popups.shown(), None);

        app.update(would_lose());
        app.update(Message::PopupRead(1));
        assert_eq!(key_at_once(&mut app, "<enter>"), [], "meant for the panel");
        assert!(app.popups.shown().is_some());
        app.update(Message::PopupRead(2));
        assert_eq!(
            key(&mut app, "<enter>"),
            [Effect::Core(Command::Change(Change::Discard {
                op: op.clone(),
                accepted: losses.clone(),
            }))]
        );
        assert!(
            !app.command_log
                .entries
                .iter()
                .any(|entry| matches!(entry, crate::command_log::Entry::Action(_))),
            "only once it starts discarding"
        );
    }

    fn reset_to(to: &str, mode: ResetMode) -> Effect {
        let to = to.to_owned();
        discard(DiscardOp::Reset(Reset::To {
            to,
            mode,
            head: None,
        }))
    }

    #[test]
    fn offers_to_reset_to_the_selected_commit_branch_or_tag() {
        let mut branches = app_with_branches();
        key(&mut branches, "j");
        let mut remote_branches = app_with_branches();
        key(&mut remote_branches, "]");
        key(&mut remote_branches, "<enter>");
        let mut tags = app_with_reflog_and_tags();
        key(&mut tags, "3");
        key(&mut tags, "[");
        key(&mut tags, "[");
        let mut reflog = app_with_reflog_and_tags();
        key(&mut reflog, "4");
        key(&mut reflog, "]");
        let mut commits = commits_panel(3);
        key(&mut commits, "j");
        for (mut app, title, to) in [
            (branches, "Reset 'main' to feature", "refs/heads/feature"),
            (
                remote_branches,
                "Reset 'main' to origin/topic",
                "refs/remotes/origin/topic",
            ),
            (tags, "Reset 'main' to v1", "refs/tags/v1"),
            (reflog, "Reset 'main' to r0", "r0"),
            (commits, "Reset 'main' to c1", "c1"),
            (
                app_on_branch(tracking(0, 1), false),
                "Reset 'topic' to fork/topic",
                "refs/remotes/fork/topic",
            ),
        ] {
            assert_eq!(key(&mut app, "g"), []);
            let Some(Popup::Menu(menu)) = app.popups.shown() else {
                panic!("no menu for {to}");
            };
            assert_eq!(menu.title, title);
            assert_eq!(
                menu_labels(&app),
                [
                    (Some('m'), "Mixed reset".into()),
                    (Some('s'), "Soft reset".into()),
                    (Some('h'), "Hard reset".into()),
                ]
            );
            assert_eq!(key(&mut app, "h"), [reset_to(to, ResetMode::Hard)]);
            assert_eq!(shown_status(&app).as_deref(), Some("Resetting"));
        }
    }

    #[test]
    fn asks_what_discarding_loses_once_what_was_opened_since_is_closed() {
        let (mut app, _) = app_with(vec![file(b"??", "nested"), file(b"M ", "staged")]);
        key(&mut app, "j");
        key(&mut app, "d");
        let effects = key(&mut app, "x");
        let [Effect::Core(Command::Change(Change::Discard { op, .. }))] = &effects[..] else {
            panic!("{effects:?}");
        };
        key(&mut app, "c");
        let popup = app.popups.shown().cloned();
        assert!(matches!(popup, Some(Popup::CommitMessage(_))), "{popup:?}");
        let would_lose = |app: &mut App| {
            let result = Err(LossFailure::Losing(vec![DiscardLoss::History(
                "nested".into(),
            )]));
            app.update(Message::Core(Event::Discarded {
                op: op.clone(),
                result,
            }))
        };
        assert_eq!(would_lose(&mut app), []);
        assert_eq!(app.popups.shown(), popup.as_ref());
        assert_eq!(key(&mut app, "<esc>"), [Effect::GiveTimeToRead(1)]);
        assert_eq!(confirm_title(&app), Some("Discard changes"));

        would_lose(&mut app);
        app.popups.show(popup.expect("the commit message popup"));
        would_lose(&mut app);
        app.head = Some(Head::Branch("other".into()));
        assert_eq!(key(&mut app, "<esc>"), []);
        assert_eq!(
            app.popups.shown(),
            None,
            "what it was about is no longer there"
        );
        assert!(app.notice.is_some());
    }

    #[test]
    fn refreshes_the_files_behind_another_tab() {
        let (mut app, _) = app_with(vec![file(b" M", "a")]);
        key(&mut app, "]");
        app.update(Message::Core(Event::Refreshed(Ok(Box::new(
            empty_snapshot(vec![file(b"??", "b")]),
        )))));
        key(&mut app, "[");
        assert_eq!(
            app.selected_node().map(|node| node.path().to_string()),
            Some("b".into())
        );
    }

    fn selected_paths(app: &App) -> Vec<String> {
        let rows = app.files.tree.rows();
        rows[app.files_list.selected_range()]
            .iter()
            .map(|row| row.node.path().to_string())
            .collect()
    }

    #[test]
    fn discards_a_range_of_files_each_once() {
        let files = || {
            vec![
                file(b"M ", "dir/a"),
                file(b"??", "dir/sub/b"),
                file(b"UU", "other/c"),
                file(b" M", "other/d"),
                file(b"??", "z"),
            ]
        };
        let (mut app, _) = app_with(files());
        // The conflict shows alone until it's resolved.
        app.files.tree.set_status_filter(None);
        key(&mut app, "j");
        key(&mut app, "v");
        for _ in 0..5 {
            key(&mut app, "j");
        }
        assert_eq!(
            selected_paths(&app),
            ["dir", "dir/a", "dir/sub", "dir/sub/b", "other", "other/c"]
        );
        key(&mut app, "d");
        let op = DiscardOp::Files {
            discards: Discards::All,
            files: files()[..4].to_vec(),
            directories: vec!["dir".into(), "other".into()],
        };
        assert_eq!(key(&mut app, "x"), [discard(op.clone())]);

        let would_lose = Err(LossFailure::Losing(vec![DiscardLoss::Changes(
            "dir/sub/b".into(),
        )]));
        app.update(Message::Core(Event::Discarded {
            op: op.clone(),
            result: would_lose,
        }));
        key(&mut app, "<esc>");
        assert!(app.files_list.selects_several(), "answering no keeps it");
        let discarded = |op: &DiscardOp| {
            Message::Core(Event::Discarded {
                op: op.clone(),
                result: Ok(()),
            })
        };
        app.update(discarded(&DiscardOp::Worktree("/code/linked".into())));
        key(&mut app, "j");
        key(&mut app, "j");
        app.update(discarded(&op));
        assert!(app.files_list.selects_several(), "another range");
        key(&mut app, "k");
        app.update(discarded(&op));
        assert_eq!(selected_paths(&app), ["dir"]);
    }

    #[test]
    fn keeps_a_range_of_files_only_while_it_selects_the_same_ones() {
        let files =
            |names: &[&str]| -> Vec<File> { names.iter().map(|name| file(b" M", name)).collect() };
        let range = |app: &mut App| {
            let names = ["b", "d", "f"];
            app.update(Message::Core(Event::Refreshed(Ok(Box::new(
                empty_snapshot(files(&names)),
            )))));
            app.files_list = ListState::default();
            key(app, "j");
            key(app, "<s-down>");
            assert_eq!(selected_paths(app), ["b", "d"]);
        };
        let (mut app, _) = app_with(Vec::new());
        for (after, selected) in [
            (&["a", "b", "d", "f"][..], &["b", "d"][..]),
            (&["b", "c", "d", "f"], &["d"]),
            (&["d", "f"], &["d"]),
            (&["b", "f"], &["f"]),
        ] {
            range(&mut app);
            app.update(Message::Core(Event::Refreshed(Ok(Box::new(
                empty_snapshot(files(after)),
            )))));
            assert_eq!(selected_paths(&app), selected, "{after:?}");
        }
        range(&mut app);
        key(&mut app, "-");
        assert!(!app.files_list.selects_several(), "collapsed");
    }

    #[test]
    fn refuses_a_range_of_files_for_what_acts_on_one() {
        let (mut app, _) = app_with(vec![file(b" M", "a"), file(b" M", "b")]);
        key(&mut app, "j");
        key(&mut app, "<s-down>");
        for one in ["<enter>", "M"] {
            assert_eq!(key(&mut app, one), []);
            assert_eq!(
                app.notice.as_deref(),
                Some("Action does not support range selection, please select a single item"),
                "{one}"
            );
        }
        key(&mut app, "<esc>");
        assert_eq!(selected_paths(&app), ["b"]);
    }

    #[test]
    fn shows_only_the_conflicted_files_while_there_are_some() {
        let mut app = App::new("repo".into(), Config::default(), Background::Dark);
        let shown = |app: &App| -> Vec<String> {
            app.files
                .tree
                .rows()
                .iter()
                .map(|row| row.node.path().to_string())
                .collect()
        };
        refresh_during(&mut app, vec![file(b"M ", "b")], None);
        assert_eq!(shown(&app), ["b"]);
        refresh_during(
            &mut app,
            vec![file(b"UU", "a"), file(b"M ", "b")],
            Some(Operation::Merge),
        );
        assert_eq!(shown(&app), ["a"]);
        refresh_during(
            &mut app,
            vec![file(b"M ", "a"), file(b"M ", "b"), file(b"AA", "c")],
            Some(Operation::Merge),
        );
        assert_eq!(shown(&app), [".", "a", "c"], "a, resolved, stays to check");
        refresh_during(
            &mut app,
            vec![file(b"M ", "a"), file(b"M ", "b"), file(b"M ", "c")],
            Some(Operation::Merge),
        );
        assert_eq!(shown(&app), [".", "a", "b", "c"]);
    }

    #[test]
    fn finds_conflicts_by_the_files_marker_size() {
        let (mut app, _) = app_with(vec![File {
            conflict_marker_size: 10,
            ..file(b"UU", "a")
        }]);
        key(&mut app, "j");
        app.update(Message::Core(Event::ConflictsLoaded {
            path: "a".into(),
            result: Ok("<<<<<<<<<< HEAD\nours\n==========\ntheirs\n>>>>>>>>>> topic\n".into()),
        }));
        assert!((app.merge.as_ref()).is_some_and(|merge| merge.picker.has_conflicts()));
        app.update(Message::Core(Event::ConflictsLoaded {
            path: "a".into(),
            result: Ok(CONFLICTED.into()),
        }));
        assert_eq!(
            app.merge, None,
            "7-character markers aren't this file's, and it shows as resolved"
        );
        assert_eq!(app.unmarked.as_deref(), Some("a"));
    }

    #[test]
    fn shows_a_conflicted_files_conflicts_and_resolves_them_a_hunk_at_a_time() {
        let mut app = merging_app();
        assert_eq!(app.pane_title(PaneId::Main), "Merge conflicts");
        assert!(!app.shows(PaneId::Secondary));
        key(&mut app, "<enter>");
        assert!(app.main_focused, "enter goes into the conflicts");
        key(&mut app, "<down>");
        let pick = app.merge.as_ref().map(|merge| merge.picker.pick());
        assert_eq!(pick, Some(Pick::Bottom));
        let effects = key(&mut app, "<space>");
        assert_eq!(
            effects[0],
            Effect::Core(Command::Change(Change::WriteFile {
                path: "a".into(),
                content: "a\ntheirs\nb\n".into()
            }))
        );
        assert!(
            !app.main_focused,
            "the last conflict resolved goes back to the files"
        );
    }

    #[test]
    fn scrolls_conflicts_sideways_until_they_are_left() {
        let mut app = merging_app();
        let left = |app: &App| app.merge.as_ref().map(|merge| merge.left);
        key(&mut app, "0");
        key(&mut app, "L");
        assert!(left(&app) > Some(0));
        key(&mut app, "<down>");
        assert!(left(&app) > Some(0), "selecting a hunk keeps it");
        key(&mut app, "<esc>");
        assert_eq!(left(&app), Some(0));
    }

    #[test]
    fn picks_both_hunks_and_undoes_a_pick() {
        let mut app = merging_app();
        key(&mut app, "0");
        let effects = key(&mut app, "b");
        assert_eq!(
            effects.first(),
            Some(&Effect::Core(Command::Change(Change::WriteFile {
                path: "a".into(),
                content: "a\nours\ntheirs\nb\n".into()
            })))
        );
        key(&mut app, "0");
        assert_eq!(
            key(&mut app, "z"),
            [Effect::Core(Command::Change(Change::WriteFile {
                path: "a".into(),
                content: CONFLICTED.into()
            }))]
        );
        assert_eq!(
            key(&mut app, "e"),
            [Effect::Edit {
                paths: vec!["a".into()],
                line: Some(2),
                diff: None,
            }]
        );
    }

    #[test]
    fn resolves_the_conflicts_shown_while_the_status_panel_is_focused() {
        let mut app = merging_app();
        key(&mut app, "]");
        key(&mut app, "1");
        assert!(app.shown_merge().is_some());
        key(&mut app, "0");
        let effects = key(&mut app, "b");
        assert_eq!(
            effects.first(),
            Some(&Effect::Core(Command::Change(Change::WriteFile {
                path: "a".into(),
                content: "a\nours\ntheirs\nb\n".into()
            })))
        );
    }

    #[test]
    fn shows_the_diff_of_a_conflicted_file_without_markers() {
        let (mut app, _) = app_with(vec![file(b"UU", "a"), file(b"M ", "b")]);
        key(&mut app, "j");
        let effects = app.update(Message::Core(Event::ConflictsLoaded {
            path: "a".into(),
            result: Ok("resolved\n".into()),
        }));
        assert_eq!(renders(&effects), [diff_request("a", DiffSide::Unstaged)]);
        assert_eq!(app.merge, None);
    }

    #[test]
    fn resolves_a_whole_file_from_the_menu() {
        let mut app = merging_app();
        key(&mut app, "M");
        assert_eq!(
            menu_labels(&app),
            [
                (Some('c'), "Use current changes".into()),
                (Some('i'), "Use incoming changes".into()),
                (Some('b'), "Use both".into()),
                (Some('m'), "Open external merge tool".into())
            ]
        );
        assert_eq!(
            key(&mut app, "i"),
            [Effect::Core(Command::Change(Change::MergeFile {
                path: "a".into(),
                strategy: MergeStrategy::Theirs
            }))]
        );
        // `a` resolved stays shown while `c` has conflicts.
        refresh_during(
            &mut app,
            vec![file(b"M ", "a"), file(b"UU", "c")],
            Some(Operation::Merge),
        );
        assert_eq!(
            app.selected_node()
                .map(|node| node.path().to_string())
                .as_deref(),
            Some("a")
        );
        assert_eq!(key(&mut app, "M"), []);
        assert_eq!(
            app.notice.as_deref(),
            Some("The selected file has no merge conflicts")
        );
    }

    #[test]
    fn discards_what_git_wont_abort_over_once_confirmed() {
        let mut app = App::new("repo".into(), Config::default(), Background::Dark);
        let files = || vec![file(b"UU", "a"), file(b"MM", "b"), file(b"M ", "c")];
        refresh_during(&mut app, files(), Some(Operation::Merge));
        key(&mut app, "m");
        assert_eq!(key(&mut app, "a"), []);
        assert_eq!(confirm_title(&app), Some("Abort the merge"));
        assert!(matches!(
            app.popups.shown(),
            Some(Popup::Confirm { prompt, .. }) if prompt.ends_with("Are you sure?\n\n- b")
        ));
        assert_eq!(
            key(&mut app, "<enter>"),
            rebase_effect(RebaseOp::DiscardAndAbort {
                operation: Operation::Merge,
                files: vec![file(b"MM", "b")],
            })
        );
        refresh_during(&mut app, files(), Some(Operation::Rebase));
        key(&mut app, "m");
        assert_eq!(
            key(&mut app, "a"),
            rebase_effect(RebaseOp::Step(Operation::Rebase, OperationStep::Abort)),
            "a rebase's abort discards them itself"
        );
    }

    #[test]
    fn opens_a_file_or_directory() {
        let open = |path: &str, diff| {
            [Effect::OpenFile {
                path: path.into(),
                diff,
            }]
        };
        let (mut app, _) = app_with(vec![file(b" M", "dir/a"), file(b"??", "z")]);
        key(&mut app, "<");
        assert_eq!(key(&mut app, "o"), open(".", None), "the repository");
        key(&mut app, "j");
        assert_eq!(key(&mut app, "o"), open("dir", None));
        key(&mut app, "j");
        assert_eq!(key(&mut app, "o"), open("dir/a", None));
        key(&mut app, "v");
        key(&mut app, "j");
        assert_eq!(key(&mut app, "o"), []);
        assert!(
            app.notice
                .as_deref()
                .is_some_and(|notice| notice.contains("range selection"))
        );

        let mut app = commit_files_app();
        let diff = OfDiff {
            worktree: None,
            version: FileVersion::Commit("c1".into()),
        };
        assert_eq!(key(&mut app, "o"), open("file1", Some(diff)));

        assert_eq!(key(&mut empty_app(), "o"), []);

        let mut app = merging_app();
        key(&mut app, "0");
        assert_eq!(key(&mut app, "o"), open("a", None));
    }

    #[test]
    fn edits_files_where_their_branch_is_checked_out() {
        let mut app = app_with_branches();
        app.worktrees.items = vec![Worktree {
            name: "linked".into(),
            path: "/code/linked".into(),
            branch: Some("feature".into()),
            rebasing_or_bisecting: false,
            head: String::new(),
            main: false,
            current: false,
            missing: false,
        }];
        key(&mut app, "j");
        key(&mut app, "<enter>");
        app.update(Message::Core(Event::BranchCommitsLoaded {
            of: CommitsOf::new("refs/heads/feature"),
            limit: Some(300),
            reload: false,
            result: Ok(vec![git_commit("f1", &[])].into()),
        }));
        key(&mut app, "<enter>");
        files_read(&mut app, "f1", Ok(changes("f0", vec![file(b"M ", "a")])));
        assert_eq!(
            key(&mut app, "e"),
            [Effect::Edit {
                paths: vec!["a".into()],
                line: None,
                diff: Some(OfDiff {
                    worktree: Some("/code/linked".into()),
                    version: FileVersion::Commit("f1".into()),
                }),
            }]
        );
        app.worktrees.items[0].missing = true;
        assert_eq!(
            key(&mut app, "e"),
            [Effect::Edit {
                paths: vec!["a".into()],
                line: None,
                diff: Some(OfDiff {
                    worktree: None,
                    version: FileVersion::Commit("f1".into()),
                }),
            }]
        );
    }

    #[test]
    fn edits_the_selected_line_of_a_diff() {
        let mut app = commit_files_app();
        into_commit_file(&mut app, FILE1_DIFF);
        let edit = |line| {
            [Effect::Edit {
                paths: vec!["file1".into()],
                line,
                diff: Some(OfDiff {
                    worktree: None,
                    version: FileVersion::Commit("c1".into()),
                }),
            }]
        };
        key(&mut app, "a");
        key(&mut app, ">");
        assert_eq!(key(&mut app, "e"), edit(Some(3)), "three");
        key(&mut app, "<");
        assert_eq!(key(&mut app, "e"), edit(None), "the file's header");
        app.main.selection = None;
        assert_eq!(key(&mut app, "e"), []);
    }
}
