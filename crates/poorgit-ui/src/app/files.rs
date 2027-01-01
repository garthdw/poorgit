//! The files panel: staging, discarding, stashing, conflicts, and how the files are listed.

use poorgit_core::choices::{DiscardChoices, Nested, UnmarkedConflict};
use poorgit_core::{
    Change, Command, DiffRange, DiscardOp, FileVersion, LossFailure, OfDiff, Snapshot, StashOp,
    WantedOrder, stash_label,
};
use poorgit_filetree::{FileTree, Layout, Node, Options, StatusFilter};
use poorgit_git::bstr::BString;
use poorgit_git::{
    DiscardLoss, File, IgnoreIn, MergeStrategy, Pick, Reset, ResetMode, Resolution, StashKind,
    Worktree,
};

use super::changes::{discard_status, stash_status};
use super::committing::{is_conflicts_menu, menu_key};
use super::keys::ViewKey;
use super::{
    Action, App, CommitAction, CopyAction, DiffAction, Effect, RemoteAction, View, tree_options,
};
use crate::layout::Panel;
use crate::list::{ListState, StashEntry, rebuild_tree, rebuild_tree_in_view};
use crate::merge_conflicts::MergeView;
use crate::pane::PaneId;
use crate::popup::{Chosen, Confirmed, Popup, Prompted, radio_label};
use crate::status;
use crate::task::{Going, Leaving, OpenOn, Opening};

/// What a key does to the selected files, or to the tree they are in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileAction {
    /// Stages or unstages the selected files and directories.
    ToggleStaged,
    ToggleStagedAll,
    ToggleDirectory,
    CollapseAll,
    ExpandAll,
    ToggleTreeView,
    Discard,
    /// lazygit's reset menu of the files panel.
    ResetOptions,
    ResetToUpstream,
    IgnoreOptions,
    StatusFilterOptions,
    MergeOptions,
    Edit,
    Open,
}

impl FileAction {
    pub(super) fn description(self) -> &'static str {
        match self {
            FileAction::ToggleStaged => "Stage",
            FileAction::ToggleStagedAll => "Stage all",
            FileAction::ToggleDirectory => "Toggle directory",
            FileAction::CollapseAll => "Collapse all files",
            FileAction::ExpandAll => "Expand all files",
            FileAction::ToggleTreeView => "Switch between file tree and flat list",
            FileAction::Discard => "Discard",
            FileAction::ResetOptions => "Reset",
            FileAction::ResetToUpstream => "View upstream reset options",
            FileAction::IgnoreOptions => "Ignore or exclude file",
            FileAction::StatusFilterOptions => "Filter files by status",
            FileAction::Edit => "Edit",
            FileAction::MergeOptions => "View merge conflict options",
            FileAction::Open => "Open file",
        }
    }
}

/// What a key does with the stash.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StashAction {
    Save(StashKind),
    SaveOptions,
    Apply,
    Pop,
    Drop,
    Rename,
}

impl StashAction {
    pub(super) fn description(self) -> &'static str {
        match self {
            StashAction::Save(_) => "Stash",
            StashAction::SaveOptions => "View stash options",
            StashAction::Apply => "Apply",
            StashAction::Pop => "Pop",
            StashAction::Drop => "Drop",
            StashAction::Rename => "Rename stash",
        }
    }
}

/// What a key does with worktrees.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorktreeAction {
    Switch,
    New,
    Remove,
}

impl WorktreeAction {
    pub(super) fn description(self) -> &'static str {
        match self {
            WorktreeAction::Switch => "Switch",
            WorktreeAction::New => "New worktree",
            WorktreeAction::Remove => "Remove",
        }
    }
}

/// What a key does in the merge conflicts view.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MergeKey {
    PickHunk,
    PickBoth,
    PrevHunk,
    NextHunk,
    PrevConflict,
    NextConflict,
    Undo,
    Edit,
    OpenFile,
    Options,
}

impl MergeKey {
    pub(super) fn description(self) -> &'static str {
        match self {
            MergeKey::Undo => "Undo",
            MergeKey::Options => "View merge conflict options",
            MergeKey::OpenFile => "Open file",
            MergeKey::Edit => "Edit file",
            MergeKey::PickHunk => "Pick hunk",
            MergeKey::PickBoth => "Pick both hunks",
            MergeKey::PrevHunk => "Previous hunk",
            MergeKey::NextHunk => "Next hunk",
            MergeKey::PrevConflict => "Previous conflict",
            MergeKey::NextConflict => "Next conflict",
        }
    }
}

impl App {
    pub(super) fn act_on_file(&mut self, action: FileAction) -> Vec<Effect> {
        let resolves = matches!(
            action,
            FileAction::ToggleStaged | FileAction::ToggleDirectory | FileAction::MergeOptions
        );
        if resolves && self.open_unmarked_menu() {
            return vec![];
        }
        match action {
            FileAction::ToggleStaged => return self.toggle_staged(&self.selected_nodes()),
            FileAction::ToggleStagedAll => {
                return self.toggle_staged(&[self.panels.files.tree.root()]);
            }
            // As lazygit, a conflicted file opens its merge conflicts view, another its diff to
            // stage its lines, and a commit's file its diff to build a patch from. A pull
            // request's opens its diff to comment on.
            FileAction::ToggleDirectory if self.shown_merge().is_some() => {
                return self.focus_pane(PaneId::Main);
            }
            FileAction::ToggleDirectory if self.focused_node().is_some_and(Node::is_file) => {
                return self.focus_pane(self.main_view_pane());
            }
            FileAction::Edit => return self.edit_files(),
            FileAction::Open => return self.open_file(),
            FileAction::ToggleDirectory => self.toggle_directory(),
            FileAction::CollapseAll => return self.change_tree(FileTree::collapse_all),
            FileAction::ExpandAll => return self.change_tree(FileTree::expand_all),
            FileAction::ToggleTreeView => return self.change_layout(),
            FileAction::MergeOptions => {
                if let Some(file) = self.selected_conflict() {
                    self.open_merge_options(file.path.to_string());
                }
            }
            FileAction::IgnoreOptions => self.open_ignore_options(),
            FileAction::StatusFilterOptions => self.open_status_filter_options(),
            FileAction::Discard => self.discard_changes(),
            FileAction::ResetOptions => self.open_reset_options(),
            FileAction::ResetToUpstream => self.reset_to_upstream(),
        }
        vec![]
    }

    pub(super) fn act_on_stash(&mut self, action: StashAction) -> Vec<Effect> {
        match action {
            StashAction::Save(kind)
                if !self
                    .nested()
                    .has_changes_to_stash(kind, self.panels.files.tree.files()) =>
            {
                return self.refuse(match kind {
                    StashKind::Staged => "You have no tracked/staged files to stash",
                    _ => "You have no files to stash",
                });
            }
            StashAction::Save(kind) => {
                self.ask("Stash changes", "", Prompted::Stash(kind));
            }
            StashAction::SaveOptions => self.open_stash_options(),
            StashAction::Apply | StashAction::Pop | StashAction::Drop | StashAction::Rename => {
                return self.act_on_stash_entry(action);
            }
        }
        vec![]
    }

    pub(super) fn act_on_worktree(&mut self, action: WorktreeAction) -> Vec<Effect> {
        match action {
            WorktreeAction::Switch => return self.switch_worktree(),
            WorktreeAction::New => {
                self.ask("New worktree for branch", "", Prompted::NewWorktreeBranch);
            }
            WorktreeAction::Remove => return self.remove_worktree(),
        }
        vec![]
    }

    pub(super) fn staged(&mut self, result: Result<Vec<String>, String>) -> Vec<Effect> {
        match result {
            Ok(warnings) if !warnings.is_empty() => {
                return vec![self.toast(warnings.join("; "), status::Kind::Toast)];
            }
            Ok(_) => {}
            Err(error) => {
                self.notice = Some(error);
                self.diffs.stop_carrying_on();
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
                        self.panels.files_list.collapse_to_top();
                    }
                }
                // As lazygit's `ResetToRef`.
                if let DiscardOp::Reset(Reset::To { to, .. }) = &op
                    && to != "HEAD"
                {
                    self.panels.commits.listed.list = ListState::default();
                    self.panels.reflog.list = ListState::default();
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
                self.diffs.stop_carrying_on();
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
                StashOp::Rename { .. } => self.panels.stash.list = ListState::default(),
                _ => {}
            },
            Err(LossFailure::Failed(error)) => {
                self.alert(error);
            }
        }
        vec![]
    }

    pub(super) fn act_on_stash_entry(&mut self, action: StashAction) -> Vec<Effect> {
        let (Some(index), Some(StashEntry(entry))) = (
            self.panels.stash.selected_index(),
            self.panels.stash.selected(),
        ) else {
            return vec![];
        };
        let hash = entry.hash.clone();
        let (title, prompt, op) = match action {
            StashAction::Apply if self.config.gui.skip_stash_warning => {
                return self.change_stash(StashOp::Apply(hash));
            }
            StashAction::Apply => (
                "Stash apply",
                "Are you sure you want to apply this stash entry?",
                StashOp::Apply(hash),
            ),
            StashAction::Pop => (
                "Stash pop",
                "Are you sure you want to pop this stash entry?",
                StashOp::Pop(hash),
            ),
            StashAction::Drop => (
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
        self.diffs.merge().filter(|_| self.diffs_files())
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
        let page = self.page(PaneId::Main);
        if (self.diffs).conflicts_read(path, content, marker_size, page) {
            return vec![];
        }
        self.show_selected_diff()
    }

    /// Does `key` in the merge conflicts view, as lazygit's merge conflicts panel does.
    pub(super) fn merge_act(&mut self, key: MergeKey) -> Vec<Effect> {
        let page = self.page(PaneId::Main);
        let diffs_files = self.diffs_files();
        let Some(merge) = self.diffs.merge_mut().filter(|_| diffs_files) else {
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
        let selects_one = self.view(self.panels.focused) == View::Files
            && !self.main_focused()
            && !self.panels.files_list.selects_several();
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
        if self.repository.head().is_none()
            || newest.message != "autostash"
            || self.panels.stash.items.iter().any(is_known)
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
        self.diffs.forget_unmarked();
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
        self.panels
            .files
            .tree
            .files()
            .iter()
            .any(File::has_merge_conflicts)
    }

    /// Those of the focused panel's selected rows that are files.
    pub(super) fn selected_files(&self) -> Vec<&File> {
        let Some((tree, list)) = self.tree(self.view(self.panels.focused)) else {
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
            .panels
            .commit_files
            .as_ref()
            .filter(|_| self.view(self.panels.focused) == View::CommitFiles)?;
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
            .panels
            .branch_commits
            .as_ref()
            .filter(|_| self.panels.focused == Panel::Branches)?;
        self.panels
            .branches
            .items
            .iter()
            .find(|branch| branch_commits.of.reference == format!("refs/heads/{}", branch.name))?
            .other_worktree(&self.panels.worktrees.items)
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
        let everything = if self.panels.submodules.items.is_empty() {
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
            self.diffs.carry_on_from(self.current_pane(), None);
        }
        self.send_change(Change::Discard { op, accepted })
    }

    pub(super) fn nested(&self) -> Nested<'_> {
        Nested {
            submodules: &self.panels.submodules.items,
            worktrees: &self.panels.worktrees.items,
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
        match self.view(self.panels.focused) {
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
        let view = self.view(self.panels.focused);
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
        let view = self.view(self.panels.focused);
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
        let ordering = rebuild_tree_in_view(
            &mut self.panels.files,
            &mut self.panels.files_list,
            height,
            |files| files.lay_out(layout),
        );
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
        let (changed, again) = rebuild_tree(
            &mut self.panels.files,
            &mut self.panels.files_list,
            |files| files.ordered(paths),
        );
        match changed {
            Ok(true) => {
                let height = self.panel_height(Panel::Files);
                let rows = self.panels.files.tree.row_count();
                self.panels.files_list.scroll_to_selection(rows, height);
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
                let shown = self.panels.commit_files.as_ref()?;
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
        let panel = match &self.panels.commit_files {
            Some(commit_files) if view == View::CommitFiles => commit_files.panel,
            _ => Panel::Branches,
        };
        let height = self.panel_height(panel);
        let is_reading = self.main_focused();
        let Some((tree, list)) = self.tree_mut(view) else {
            return;
        };
        let is_untouched = !is_reading && list.selected == 0 && list.range.is_none();
        rebuild_tree_in_view(tree, list, height, |tree| {
            tree.set_order(paths);
        });
        if is_untouched {
            list.selected = 0;
            list.scroll_to_selection(tree.row_count(), height);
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
        if self.range_of(self.view(self.panels.focused)).is_some() {
            self.show_selected_diff()
        } else {
            vec![]
        }
    }

    /// Changes the focused panel's tree with `change`, keeping the selected path where it is still
    /// shown, and in view.
    pub(super) fn change_tree(&mut self, change: impl FnOnce(&mut FileTree)) -> Vec<Effect> {
        let height = self.panel_height(self.panels.focused);
        let Some((tree, list)) = self.tree_mut(self.view(self.panels.focused)) else {
            return vec![];
        };
        rebuild_tree_in_view(tree, list, height, change);
        self.show_selected_diff()
    }

    /// The tree of files `view` shows, and its selection.
    pub(super) fn tree(&self, view: View) -> Option<(&FileTree, &ListState)> {
        match view {
            View::Files => Some((&self.panels.files.tree, &self.panels.files_list)),
            View::CommitFiles => self
                .panels
                .commit_files
                .as_ref()
                .map(|commit_files| (&commit_files.files, &commit_files.list)),
            View::ReviewFiles => self.reviews.files().map(|files| (&files.tree, &files.list)),
            _ => None,
        }
    }

    pub(super) fn tree_mut(&mut self, view: View) -> Option<(&mut FileTree, &mut ListState)> {
        match view {
            View::Files => Some((&mut self.panels.files.tree, &mut self.panels.files_list)),
            View::CommitFiles => self
                .panels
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
        let (tree, list) = self.tree(self.view(self.panels.focused))?;
        Some(tree.rows().get(list.selected)?.node)
    }

    pub fn selected_node(&self) -> Option<&Node> {
        self.panels
            .files
            .tree
            .rows()
            .get(self.panels.files_list.selected)
            .map(|row| row.node)
    }

    /// The selected files and directories, less those inside a directory also selected.
    pub(super) fn selected_nodes(&self) -> Vec<&Node> {
        self.panels
            .files
            .tree
            .nodes(self.panels.files_list.selected_range())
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
        if self.list_len(self.panels.focused) == 0 {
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
        let height = self.panel_height(self.panels.focused);
        if let Some((tree, list)) = self.tree_mut(self.view(self.panels.focused)) {
            tree.toggle_collapsed(list.selected);
            list.scroll_to_selection(tree.row_count(), height);
        }
    }

    pub(super) fn switch_worktree(&mut self) -> Vec<Effect> {
        let Some(worktree) = self.panels.worktrees.selected() else {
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
        let Some(worktree) = self.panels.worktrees.selected() else {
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
        let Some(submodule) = self.panels.submodules.selected() else {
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
                let then = Chosen::Act(Action::Stash(StashAction::Save(kind)));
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
        if !self.panels.files.tree.is_tracked(path.as_ref()) {
            return self.send_change(Change::Ignore {
                path,
                untrack: false,
                ignore_in,
            });
        }
        let is_directory =
            (self.panels.files.tree.node_at(path.as_ref())).is_some_and(|node| !node.is_file());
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
        let current = self.panels.files.tree.status_filter();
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
            Ok(()) if self.popups.in_use() => {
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
            (
                &universal.select,
                Action::File(FileAction::ToggleStaged),
                Some("Stage"),
            ),
            (
                &keys.files.toggle_staged_all,
                Action::File(FileAction::ToggleStagedAll),
                None,
            ),
        ];
        view_keys.extend(self.commit_keys());
        view_keys.extend([
            (
                &universal.edit,
                Action::File(FileAction::Edit),
                Some("Edit"),
            ),
            (
                &keys.files.stash_all_changes,
                Action::Stash(StashAction::Save(StashKind::Tracked)),
                Some("Stash"),
            ),
            (
                &keys.files.view_stash_options,
                Action::Stash(StashAction::SaveOptions),
                None,
            ),
            (
                &keys.files.ignore_file,
                Action::File(FileAction::IgnoreOptions),
                None,
            ),
            (
                &keys.files.open_status_filter,
                Action::File(FileAction::StatusFilterOptions),
                None,
            ),
            (
                &universal.remove,
                Action::File(FileAction::Discard),
                Some("Discard"),
            ),
            (
                &keys.commits.view_reset_options,
                Action::File(FileAction::ResetToUpstream),
                None,
            ),
            (
                &keys.files.view_reset_options,
                Action::File(FileAction::ResetOptions),
                Some("Reset"),
            ),
            (
                &keys.files.open_merge_options,
                Action::File(FileAction::MergeOptions),
                Some("View merge conflict options"),
            ),
            (&universal.open_file, Action::File(FileAction::Open), None),
            (
                &universal.copy_to_clipboard,
                Action::Copy(CopyAction::Selected),
                None,
            ),
            (
                &universal.open_diff_tool,
                Action::Diff(DiffAction::OpenTool),
                None,
            ),
            (
                &keys.files.copy_file_info_to_clipboard,
                Action::Copy(CopyAction::FileMenu),
                None,
            ),
            (
                &keys.files.toggle_tree_view,
                Action::File(FileAction::ToggleTreeView),
                None,
            ),
        ]);
        view_keys.extend(self.tree_keys());
        view_keys.push((&keys.files.fetch, Action::Remote(RemoteAction::Fetch), None));
        view_keys
    }

    /// The keys folding the directories of any tree of files.
    pub(super) fn tree_keys(&self) -> [ViewKey<'_>; 3] {
        let keys = &self.config.keybinding;
        [
            (
                &keys.files.collapse_all,
                Action::File(FileAction::CollapseAll),
                None,
            ),
            (
                &keys.files.expand_all,
                Action::File(FileAction::ExpandAll),
                None,
            ),
            (
                &keys.universal.go_into,
                Action::File(FileAction::ToggleDirectory),
                None,
            ),
        ]
    }

    pub(super) fn worktrees_keys(&self) -> Vec<ViewKey<'_>> {
        let universal = &self.config.keybinding.universal;
        vec![
            (
                &universal.new,
                Action::Worktree(WorktreeAction::New),
                Some("New worktree"),
            ),
            (
                &universal.select,
                Action::Worktree(WorktreeAction::Switch),
                Some("Switch"),
            ),
            (
                &universal.remove,
                Action::Worktree(WorktreeAction::Remove),
                Some("Remove"),
            ),
            (
                &universal.go_into,
                Action::Worktree(WorktreeAction::Switch),
                None,
            ),
        ]
    }

    pub(super) fn stash_keys(&self) -> Vec<ViewKey<'_>> {
        let keys = &self.config.keybinding;
        let universal = &keys.universal;
        vec![
            (
                &universal.select,
                Action::Stash(StashAction::Apply),
                Some("Apply"),
            ),
            (
                &keys.stash.pop_stash,
                Action::Stash(StashAction::Pop),
                Some("Pop"),
            ),
            (
                &universal.remove,
                Action::Stash(StashAction::Drop),
                Some("Drop"),
            ),
            (
                &keys.stash.rename_stash,
                Action::Stash(StashAction::Rename),
                None,
            ),
            (
                &universal.go_into,
                Action::Commit(CommitAction::OpenFiles),
                None,
            ),
        ]
    }

    /// The keys committing the staged changes take, the first named in the options bar.
    pub(super) fn commit_keys(&self) -> [ViewKey<'_>; 5] {
        let keys = &self.config.keybinding.files;
        [
            (
                &keys.commit_changes,
                Action::Commit(CommitAction::Create),
                Some("Commit"),
            ),
            (
                &keys.commit_changes_without_hook,
                Action::Commit(CommitAction::CreateWithoutHooks),
                None,
            ),
            (
                &keys.amend_last_commit,
                Action::Commit(CommitAction::AmendLast),
                None,
            ),
            (
                &keys.commit_changes_with_editor,
                Action::Commit(CommitAction::CreateInEditor),
                None,
            ),
            (
                &keys.find_base_commit_for_fixup,
                Action::Commit(CommitAction::FindFixupBase),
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
mod tests;
