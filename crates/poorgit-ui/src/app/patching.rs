//! The files of a commit, and the custom patch built from them.

use poorgit_core::{
    Change, Command, DiffRange, DiscardOp, PatchDirection, PatchOp, RebaseOp, Source, TextToCopy,
    amended, choices,
};
use poorgit_diff::{CustomPatch, FileLines, ToggledFile};
use poorgit_filetree::{FileTree, Node};
use poorgit_git::bstr::BString;
use poorgit_git::{CommitChanges, File, StashKind, short_hash};

use super::keys::ViewKey;
use super::{
    Action, App, CommitFiles, CopyAction, DiffAction, Effect, FileAction, Navigation, PatchSource,
    PatchToggle, RESETS_PATCH, STILL_READING, View,
};
use crate::layout::Panel;
use crate::list::{ListState, rebuild_tree};
use crate::pane::PaneId;
use crate::popup::{Chosen, CommitMessage, Confirmed, Popup, Purpose};
use crate::task::{PatchAction, Task};

/// What to do with the files of a commit once they are read.
#[derive(Debug)]
pub(super) enum FilesFor {
    /// Show them in this panel, as those between the two commits compared or as the commit's own.
    Open {
        panel: Panel,
        compared: Option<DiffRange>,
    },
    /// Show them in place of the ones shown, of the same commit or the one that has become it.
    Reload,
}

/// What a key does to the selected files of a commit, or to the patch built from them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CommitFileAction {
    Checkout,
    Discard,
    TogglePatch,
    TogglePatchAll,
    PatchOptions,
}

impl CommitFileAction {
    pub(super) fn description(self) -> &'static str {
        match self {
            CommitFileAction::Checkout => "Checkout",
            CommitFileAction::Discard => "Discard",
            CommitFileAction::TogglePatch => "Toggle file included in patch",
            CommitFileAction::TogglePatchAll => "Toggle all files",
            CommitFileAction::PatchOptions => "View custom patch options",
        }
    }
}

impl App {
    pub(super) fn act_on_commit_file(&mut self, action: CommitFileAction) -> Vec<Effect> {
        match action {
            CommitFileAction::TogglePatch | CommitFileAction::TogglePatchAll => {
                return self.toggle_patch_files(action == CommitFileAction::TogglePatchAll);
            }
            CommitFileAction::Checkout => return self.checkout_commit_file(),
            CommitFileAction::Discard => self.confirm_discarding_commit_files(),
            CommitFileAction::PatchOptions => return self.open_patch_options(),
        }
        vec![]
    }

    /// Reads the files of commit `hash`, or those changed `since` another one.
    pub(super) fn load_files(
        &mut self,
        hash: String,
        since: Option<String>,
        then: FilesFor,
    ) -> Effect {
        let id = self.asked_files.ask(then);
        Effect::Core(Command::LoadCommitFiles { id, hash, since })
    }

    pub(super) fn commit_files_loaded(
        &mut self,
        id: u32,
        hash: String,
        result: Result<CommitChanges, String>,
    ) -> Vec<Effect> {
        let (panel, compared) = match self.asked_files.answered(id) {
            Some(FilesFor::Open { panel, compared }) => (panel, compared),
            Some(FilesFor::Reload) => return self.commit_files_reloaded(hash, result),
            None => return vec![],
        };
        let view = self.view(panel);
        if self.compared_range() != compared
            || (compared.is_none() && self.selected_hash(view) != Some(&hash))
        {
            return vec![];
        }
        match result {
            Ok(CommitChanges {
                parent,
                files,
                versions,
            }) => {
                let mut tree = FileTree::new(self.commit_tree_options());
                tree.set_files(files);
                let selected = (self.filtered_path())
                    .and_then(|path| tree.reveal(path.as_ref()))
                    .unwrap_or_default();
                self.panels.commit_files = Some(CommitFiles {
                    panel,
                    of_review: view == View::ReviewCommits,
                    parent,
                    hash,
                    can_rebase: view == View::Commits && compared.is_none(),
                    compared: compared.is_some(),
                    branch: self.branch_worked_on().map(str::to_owned),
                    becomes: None,
                    files: tree,
                    versions,
                    list: ListState {
                        selected,
                        ..ListState::default()
                    },
                });
                self.clamp_list(panel);
                return self.show_in_order(View::CommitFiles);
            }
            Err(error) => self.notice = Some(error),
        }
        vec![]
    }

    pub(super) fn toggle_patch_files(&mut self, all: bool) -> Vec<Effect> {
        let Some(commit_files) = &self.panels.commit_files else {
            return vec![];
        };
        let mut files = Vec::new();
        if all {
            files.extend(commit_files.files.root().files());
        } else {
            let nodes = self.selected_commit_nodes();
            files.extend(nodes.into_iter().flat_map(Node::files));
        }
        let toggle = PatchToggle {
            source: PatchSource {
                commit: commit_files.hash.clone(),
                can_rebase: commit_files.can_rebase,
            },
            files: files
                .into_iter()
                .map(|file| ToggledFile {
                    path: file.path.to_string(),
                    lines: None,
                })
                .collect(),
        };
        self.toggle_patch(toggle)
    }

    /// Reads the files shown of a commit again.
    pub(super) fn reload_commit_files(&mut self) -> Option<Effect> {
        let shown = self.panels.commit_files.as_ref()?;
        let hash = shown.becomes.as_ref().unwrap_or(&shown.hash).clone();
        let since = shown.parent.clone().filter(|_| shown.compared);
        Some(self.load_files(hash, since, FilesFor::Reload))
    }

    /// Shows the files of commit `hash`, which the one whose files are shown is or has become,
    /// unless they were closed or it was rewritten again meanwhile. A patch of it is kept only if it is
    /// still of the same changes.
    fn commit_files_reloaded(
        &mut self,
        hash: String,
        result: Result<CommitChanges, String>,
    ) -> Vec<Effect> {
        let Some(shown) = self
            .panels
            .commit_files
            .as_mut()
            .filter(|shown| *shown.becomes.as_ref().unwrap_or(&shown.hash) == hash)
        else {
            return vec![];
        };
        let CommitChanges {
            parent,
            files,
            versions,
        } = match result {
            Ok(changes) => changes,
            Err(error) => {
                self.notice = Some(error);
                return vec![];
            }
        };
        if let Some(patch) = self
            .patch
            .as_mut()
            .filter(|patch| patch.commit == shown.hash)
        {
            if amended::patch_holds(patch, &shown.versions, &versions) {
                patch.commit.clone_from(&hash);
            } else {
                self.patch = None;
                self.notice = Some(
                    "The custom patch was reset, as its commit no longer has the same changes"
                        .into(),
                );
            }
        }
        let panel = shown.panel;
        shown.hash = hash;
        shown.parent = parent;
        shown.versions = versions;
        rebuild_tree(&mut shown.files, &mut shown.list, |tree| {
            tree.set_files(files);
        });
        self.clamp_list(panel);
        self.show_in_order(View::CommitFiles)
    }

    /// The place among the commits of commit `hash`.
    pub(super) fn position_of(&self, hash: &str) -> Option<usize> {
        self.panels
            .commits
            .listed
            .items
            .iter()
            .position(|commit| commit.hash == hash)
    }

    /// The selected file of the commit's files the commits panel shows.
    pub(super) fn selected_commit_file(&self) -> Option<&File> {
        self.focused_node()
            .filter(|_| self.view(self.panels.focused) == View::CommitFiles)?
            .file
            .as_ref()
    }

    /// The nodes of the commit's files selected, less those inside a directory also selected.
    fn selected_commit_nodes(&self) -> Vec<&Node> {
        self.panels
            .commit_files
            .as_ref()
            .map_or_else(Vec::new, |shown| {
                shown.files.nodes(shown.list.selected_range())
            })
    }

    /// Asks before taking the changes to the selected files out of the commit, as lazygit does.
    pub(super) fn confirm_discarding_commit_files(&mut self) {
        let Some(hash) = self
            .panels
            .commit_files
            .as_ref()
            .map(|shown| shown.hash.clone())
        else {
            return;
        };
        // For a rename, the file goes back to its previous path.
        let paths: Vec<BString> = self
            .selected_commit_nodes()
            .into_iter()
            .flat_map(Node::files)
            .flat_map(File::paths)
            .map(ToOwned::to_owned)
            .collect();
        if paths.is_empty() {
            return;
        }
        let mut prompt = "Are you sure you want to discard changes to the selected file(s) from \
                          this commit?\n\nThis action will start a rebase, reverting these file \
                          changes. Be aware that if subsequent commits depend on these changes, \
                          you may need to resolve conflicts."
            .to_owned();
        if self.patch.is_some() {
            prompt.push_str(RESETS_PATCH);
        }
        self.confirm(
            "Discard file changes",
            prompt,
            Confirmed::Do(Task::Rebase(RebaseOp::DiscardFromCommit { hash, paths })),
        );
    }

    /// Asks before taking the lines the main pane has selected out of the commit at `source`, as
    /// the fork's `CommitDiffActions.DiscardSelection`.
    pub(super) fn confirm_discarding_commit_lines(&mut self, source: PatchSource) {
        let pane = self.pane(PaneId::Main);
        let (Some(selection), Some(shown)) = (pane.selection(), pane.shown()) else {
            return;
        };
        if pane.selects_unread() {
            self.notice = Some(STILL_READING.into());
            return;
        }
        let mut patch = CustomPatch::new(source.commit, source.can_rebase);
        for file in FileLines::of_changes(shown.selected_lines(selection)) {
            patch.set_lines(&file.path, &file.changes, true);
        }
        if patch.is_empty() {
            return;
        }
        let mut prompt =
            "Are you sure you want to discard the selected lines from this commit?".to_owned();
        if self.patch.is_some() {
            prompt.push_str(RESETS_PATCH);
        }
        self.confirm(
            "Discard lines from commit",
            prompt,
            Confirmed::Do(Task::Rebase(RebaseOp::Patch {
                patch,
                op: PatchOp::Remove,
            })),
        );
    }

    /// The commit whose diff `pane` shows, which a custom patch can be built from: a commit, a
    /// reflog or stash entry, or one of their files.
    pub(super) fn patch_source(&self, pane: PaneId) -> Option<PatchSource> {
        let view = self.view(self.panels.focused);
        let can_rebase = match view {
            View::Commits => true,
            View::CommitFiles => self
                .panels
                .commit_files
                .as_ref()
                .is_some_and(|commit_files| commit_files.can_rebase),
            View::BranchCommits | View::ReviewCommits | View::Reflog | View::Stash => false,
            _ => return None,
        };
        if pane != PaneId::Main {
            return None;
        }
        let commit = self.patch_commit(&self.pane(pane).shown()?.diff.request.source)?;
        Some(PatchSource {
            commit: commit.to_owned(),
            can_rebase,
        })
    }

    /// The commit that a custom patch can be built from in a diff of `source`.
    pub(super) fn patch_commit<'a>(&'a self, source: &'a Source) -> Option<&'a str> {
        match source {
            Source::Commit(hash) | Source::CommitFile { hash, .. } => Some(hash),
            Source::Stash(index) => Some(&self.panels.stash.items.get(*index)?.0.hash),
            _ => None,
        }
    }

    /// The custom patch, if a diff of `source` has a gutter for the marks of its lines.
    pub(super) fn marked_patch(&self, source: &Source) -> Option<&CustomPatch> {
        self.patch
            .as_ref()
            .filter(|patch| self.patch_commit(source) == Some(&patch.commit))
    }

    /// Whether each of `rows` of `pane`'s rendering shows a change line in the custom patch, or
    /// `None` when the pane has no gutter for it.
    pub fn patch_marks(&self, pane: PaneId, rows: std::ops::Range<usize>) -> Option<Vec<bool>> {
        let shown = self.pane(pane).shown()?;
        let patch = self.marked_patch(&shown.diff.request.source)?;
        let lines = shown.diff_lines();
        Some(
            rows.map(|row| {
                lines.get(row).is_some_and(|lines| {
                    lines.iter().any(|line| {
                        line.change_lines()
                            .into_iter()
                            .any(|change| patch.includes(&line.path, change))
                    })
                })
            })
            .collect(),
        )
    }

    /// Toggles the selected lines of the commit's diff in the main pane in the custom patch.
    pub(super) fn toggle_patch_lines(&mut self, source: PatchSource) -> Vec<Effect> {
        if self.config.git.diff_context_size == 0 {
            return self.refuse_without_context("Creating custom patches");
        }
        let pane = self.pane(PaneId::Main);
        let (Some(selection), Some(shown)) = (pane.selection(), pane.shown()) else {
            return vec![];
        };
        if pane.selects_unread() {
            return self.refuse(STILL_READING);
        }
        let files: Vec<ToggledFile> = FileLines::of_changes(shown.selected_lines(selection))
            .into_iter()
            .map(|file| ToggledFile {
                path: file.path,
                lines: Some(file.changes),
            })
            .collect();
        if files.is_empty() {
            return vec![];
        }
        self.toggle_patch(PatchToggle { source, files })
    }

    /// Makes `toggle` to the custom patch, as lazygit's patch building does: in, unless what
    /// it toggles is all in already, then out. A patch of another commit is discarded first,
    /// once confirmed.
    pub(super) fn toggle_patch(&mut self, toggle: PatchToggle) -> Vec<Effect> {
        if self
            .patch
            .as_ref()
            .is_some_and(|patch| patch.commit != toggle.source.commit)
        {
            self.confirm(
                "Discard patch",
                "You can only build a patch from one commit/stash-entry at a time. \
                 Discard current patch?",
                Confirmed::DiscardPatch(toggle),
            );
            return vec![];
        }
        let patch = self.patch.get_or_insert_with(|| {
            CustomPatch::new(toggle.source.commit.clone(), toggle.source.can_rebase)
        });
        patch.toggle(&toggle.files);
        if patch.is_empty() {
            self.patch = None;
        }
        let mut effects = Vec::new();
        // As lazygit's, the selection moves on past the lines toggled, which are still there.
        if toggle.files.iter().any(|file| file.lines.is_some()) {
            let page = self.page(PaneId::Main);
            effects = self.diffs.main_mut().select_past_selection(page);
        }
        // The diff makes room for the patch's marks as it starts, and gives it back as it ends.
        effects.extend(self.show_selected_diff());
        effects
    }

    /// lazygit's patch options menu.
    pub(super) fn open_patch_options(&mut self) -> Vec<Effect> {
        let Some(patch) = &self.patch else {
            return self.refuse(
                "No patch created yet. To start building a patch, use 'space' on a commit file \
                 or enter to add specific lines",
            );
        };
        let short = short_hash(&patch.commit);
        let remove = format!("Remove patch from original commit ({short})");
        let mut items: Vec<(String, Option<char>, Chosen)> = vec![
            (
                "Reset patch".into(),
                Some('c'),
                Chosen::Patch(PatchAction::Reset),
            ),
            (
                "Apply patch".into(),
                Some('a'),
                Chosen::Patch(PatchAction::Apply { reverse: false }),
            ),
            (
                "Apply patch in reverse".into(),
                Some('r'),
                Chosen::Patch(PatchAction::Apply { reverse: true }),
            ),
        ];
        let refused = (self.commit_rules()).take_from(&patch.commit, patch.can_rebase);
        if refused.is_none() {
            items.extend([
                (remove, Some('d'), Chosen::Patch(PatchAction::Remove)),
                (
                    "Move patch out into index".into(),
                    Some('i'),
                    Chosen::Patch(PatchAction::IntoIndex),
                ),
                (
                    "Move patch into new commit after the original commit".into(),
                    Some('n'),
                    Chosen::Patch(PatchAction::NewCommit { before: false }),
                ),
                (
                    "Move patch into new commit before the original commit".into(),
                    Some('N'),
                    Chosen::Patch(PatchAction::NewCommit { before: true }),
                ),
            ]);
            if self.view(self.panels.focused) == View::Commits
                && let Some(commit) = self.panels.commits.listed.selected()
                && commit.hash != patch.commit
            {
                let short = short_hash(&commit.hash);
                items.insert(
                    1,
                    (
                        format!("Move patch to selected commit ({short})"),
                        Some('m'),
                        Chosen::Patch(PatchAction::MoveTo(commit.hash.clone())),
                    ),
                );
            }
        }
        items.push((
            "Copy patch to clipboard".into(),
            Some('y'),
            Chosen::Patch(PatchAction::Copy),
        ));
        self.open_menu("Patch options", items);
        vec![]
    }

    /// Does `action` with the custom patch, first asking to stage or stash what it would
    /// otherwise clash with unless `confirmed`.
    pub(super) fn patch_action(&mut self, action: PatchAction, confirmed: bool) -> Vec<Effect> {
        let Some(patch) = &self.patch else {
            return vec![];
        };
        let op = match action {
            PatchAction::Reset => {
                self.patch = None;
                return self.show_selected_diff();
            }
            PatchAction::Copy => {
                return vec![Effect::Core(Command::ReadText(TextToCopy::Patch(
                    patch.clone(),
                )))];
            }
            PatchAction::Apply { reverse } => {
                let stage = choices::files_to_stage_for(patch, self.panels.files.tree.files());
                if !stage.is_empty() && !confirmed {
                    self.confirm(
                        "Must stage files",
                        "Applying a patch to the index requires staging the unstaged \
                         files that are affected by the patch. Note that you might get \
                         conflicts when applying the patch. Continue?",
                        Confirmed::Patch(action),
                    );
                    return vec![];
                }
                let direction = if reverse {
                    PatchDirection::Reverse
                } else {
                    PatchDirection::Forward
                };
                PatchOp::Apply { direction, stage }
            }
            PatchAction::NewCommit { before } => {
                if before
                    && let Some(refused) = self.commit_rules().split_patch_before(&patch.commit)
                {
                    return self.refuse(refused);
                }
                self.popups.show(Popup::CommitMessage(CommitMessage::new(
                    "",
                    "",
                    Purpose::PatchCommit { before },
                )));
                return vec![];
            }
            PatchAction::Remove => PatchOp::Remove,
            PatchAction::MoveTo(hash) => {
                if let Some(refused) = self.commit_rules().move_patch(&patch.commit, &hash) {
                    return self.refuse(refused);
                }
                PatchOp::MoveTo(hash)
            }
            PatchAction::IntoIndex => {
                let has_changes = self
                    .nested()
                    .has_changes_to_stash(StashKind::Tracked, self.panels.files.tree.files());
                if has_changes && !confirmed {
                    self.confirm(
                        "Must stash",
                        "Pulling a patch out into the index requires stashing and unstashing \
                         your changes. If something goes wrong, you'll be able to access your \
                         files from the stash. Continue?",
                        Confirmed::Patch(action),
                    );
                    return vec![];
                }
                PatchOp::IntoIndex
            }
        };
        self.start_rebase(RebaseOp::Patch {
            patch: patch.clone(),
            op,
        })
    }

    /// Whether `panel` shows a commit's files, opened from its commits.
    pub(super) fn commit_files_in(&self, panel: Panel) -> bool {
        self.panels
            .commit_files
            .as_ref()
            .is_some_and(|commit_files| {
                commit_files.panel == panel
                    && (panel != Panel::Commits
                        || commit_files.of_review == self.lists_review_commits())
            })
    }

    pub(super) fn checkout_commit_file(&mut self) -> Vec<Effect> {
        let (Some(commit_files), Some(node)) = (&self.panels.commit_files, self.focused_node())
        else {
            return vec![];
        };
        self.send_change(Change::Discard {
            op: DiscardOp::Checkout {
                hash: commit_files.hash.clone(),
                path: node.path().to_owned(),
            },
            accepted: Vec::new(),
        })
    }

    pub(super) fn open_commit_files(&mut self) -> Vec<Effect> {
        let panel = self.panels.focused;
        let Some(hash) = self.selected_hash(self.view(panel)) else {
            return vec![];
        };
        let compared = self.compared_range();
        let (since, hash) = match &compared {
            Some((since, to)) => (since.clone(), to.clone()),
            None => (None, hash.to_owned()),
        };
        vec![self.load_files(hash, since, FilesFor::Open { panel, compared })]
    }

    pub(super) fn close_files(&mut self) -> Vec<Effect> {
        if matches!(
            self.view(self.panels.focused),
            View::ReviewFiles | View::ReviewCommits
        ) {
            self.reviews.close_files();
            let mut effects = self.show_selected_diff();
            effects.extend(self.recheck_reviews_listed());
            return effects;
        }
        self.panels.commit_files = None;
        self.show_selected_diff()
    }

    pub(super) fn commit_files_keys(&self) -> Vec<ViewKey<'_>> {
        let keys = &self.config.keybinding;
        let universal = &keys.universal;
        let mut view_keys = vec![
            (
                &keys.commit_files.checkout_commit_file,
                Action::CommitFile(CommitFileAction::Checkout),
                Some("Checkout"),
            ),
            (
                &universal.remove,
                Action::CommitFile(CommitFileAction::Discard),
                Some("Discard"),
            ),
            (
                &universal.edit,
                Action::File(FileAction::Edit),
                Some("Edit"),
            ),
            (
                &universal.select,
                Action::CommitFile(CommitFileAction::TogglePatch),
                Some("Toggle file included in patch"),
            ),
            (
                &keys.files.toggle_tree_view,
                Action::File(FileAction::ToggleTreeView),
                (self.config.git.file_orderer())
                    .and_then(|_| self.describe(Action::File(FileAction::ToggleTreeView))),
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
                &universal.return_,
                Action::Navigate(Navigation::CloseFiles),
                None,
            ),
        ];
        view_keys.extend(self.tree_keys());
        view_keys.push((
            &keys.files.toggle_staged_all,
            Action::CommitFile(CommitFileAction::TogglePatchAll),
            None,
        ));
        view_keys
    }
}

#[cfg(test)]
mod tests {
    use poorgit_core::CommitPlacement;
    use pretty_assertions::assert_eq;

    use super::*;
    use poorgit_core::{Change, DiscardOp, Event, FileVersion, OfDiff, RebaseFailure, Snapshot};
    use poorgit_diff::{ChangeLine, FileInPatch};
    use poorgit_git::{Commit as GitCommit, DiffSide, DiscardLoss, Operation};

    use crate::app::tests::{
        FILE1_DIFF, HUNK, TWO_ADDITIONS_AND_A_CHANGE, added_prose, app_reviewing, app_with,
        app_with_commits, app_with_reflog_and_tags, app_with_stash, changes, commit_file_render,
        commit_files_app, commit_popup, commits_panel, confirm_title, diff_request, discard,
        empty_snapshot, file, file_rows, files_read, files_row, git_commit, hint_names,
        into_commit_file, key, key_at_once, key_with_heads, menu_labels, merging_app, mouse,
        patch_status, patched_app, pending_request, rebase_effect, rebasing, refresh_commits,
        render_into, rendered, renders, review_diff, selected, shown_status, text_rows, type_text,
        wrapped_rows,
    };
    use crate::app::{Action, Message, Mouse};
    use crate::layout;
    use crate::view;

    #[test]
    fn drops_the_files_of_a_commit_no_longer_selected() {
        let mut app = app_with_commits(3, Some(300));
        key(&mut app, "4");
        key(&mut app, "<enter>");
        key(&mut app, "j");
        files_read(&mut app, "c0", Ok(changes("c1", vec![file(b"M ", "a")])));
        assert!(app.panels.commit_files.is_none());
    }

    #[test]
    fn jumps_to_the_file_a_diffstat_entry_names() {
        let mut app = app_with_commits(1, Some(300));
        let effects = key(&mut app, "4");
        let Some(Effect::Render { request, .. }) = effects.iter().find(|effect| {
            matches!(
                effect,
                Effect::Render {
                    pane: PaneId::Main,
                    ..
                }
            )
        }) else {
            panic!("no render in {effects:?}");
        };
        let request = request.clone();
        let mut lines = vec![
            "commit c0",
            "",
            "    subject",
            "---",
            " a.rs | 1 +",
            " b.rs | 1 +",
            " 2 files changed, 2 insertions(+)",
            "",
            "diff --git a/a.rs b/a.rs",
            "--- a/a.rs",
            "+++ b/a.rs",
            "@@ -1 +1,2 @@",
            " x",
            "+y",
        ];
        lines.extend(std::iter::repeat_n(" x", 60));
        let b_starts = lines.len();
        lines.extend([
            "diff --git a/b.rs b/b.rs",
            "--- a/b.rs",
            "+++ b/b.rs",
            "@@ -1 +1,2 @@",
            " x",
            "+y",
        ]);
        let page = app.page(PaneId::Main);
        rendered(
            &mut app,
            &request,
            0,
            text_rows(&lines[..page * 2].join("\n")),
            false,
        );
        let main = layout::inner(app.areas().main);
        let click = mouse(&mut app, Mouse::Click, main.x + 2, main.y + 5);
        assert_eq!(
            click,
            [Effect::ReadRender {
                pane: PaneId::Main,
                rows: usize::MAX
            }]
        );
        assert_eq!(app.diffs.main().offset(), 0, "not yet read to b.rs");
        rendered(
            &mut app,
            &request,
            page * 2,
            text_rows(&lines[page * 2..].join("\n")),
            true,
        );
        assert_eq!(app.diffs.main().offset(), b_starts);
    }

    #[test]
    fn reverts_the_selected_commits_once_confirmed() {
        let mut app = commits_panel(3);
        key(&mut app, "t");
        assert_eq!(confirm_title(&app), Some("Revert commit"));
        let prompt = |app: &App| match app.popups.shown() {
            Some(Popup::Confirm { prompt, .. }) => prompt.clone(),
            _ => String::new(),
        };
        assert_eq!(prompt(&app), "Are you sure you want to revert c0?");
        key(&mut app, "<esc>");
        key(&mut app, "v");
        key(&mut app, "j");
        key(&mut app, "t");
        assert_eq!(
            prompt(&app),
            "Are you sure you want to revert the selected commits?"
        );
        assert_eq!(
            key(&mut app, "<enter>"),
            rebase_effect(RebaseOp::Revert(vec!["c0".into(), "c1".into()]))
        );
        assert_eq!(shown_status(&app).as_deref(), Some("Reverting"));
    }

    #[test]
    fn takes_no_other_commit_for_the_one_whose_files_are_shown() {
        let refused = |app: &mut App, effects: &[Effect]| {
            let loads =
                |effect: &Effect| matches!(effect, Effect::Core(Command::LoadCommitFiles { .. }));
            assert!(!effects.iter().any(loads), "{effects:?}");
            assert_eq!(key(app, "d"), []);
            assert_eq!(app.popups.shown(), None);
        };
        let mut app = commit_files_app();
        let alike = GitCommit {
            hash: "other".into(),
            ..git_commit("c1", &[])
        };
        let effects = app.update(Message::Core(Event::Refreshed(Ok(Box::new(Snapshot {
            commits: vec![alike].into(),
            commit_limit: None,
            ..empty_snapshot(Vec::new())
        })))));
        refused(&mut app, &effects);

        let mut app = commit_files_app();
        if let Some(shown) = &mut app.panels.commit_files {
            shown.branch = Some("another".into());
        }
        let effects = refresh_commits(&mut app, &["new1"], &[("c1", "new1")]);
        refused(&mut app, &effects);

        let mut app = commit_files_app();
        let both = [("c1", "new1"), ("c1", "newer1")];
        let effects = refresh_commits(&mut app, &["new1", "newer1"], &both);
        refused(&mut app, &effects);
    }

    #[test]
    fn follows_a_commit_rewritten_again_before_its_files_are_read() {
        let mut app = commit_files_app();
        let amended = [("new1", "newer1"), ("c1", "new1")];
        let become_ = |app: &mut App, hash: &str| refresh_commits(app, &[hash], &amended);
        let reloads = |id, hash: &str| {
            let hash = hash.into();
            Effect::Core(Command::LoadCommitFiles {
                id,
                hash,
                since: None,
            })
        };
        assert!(become_(&mut app, "new1").contains(&reloads(2, "new1")));
        assert!(become_(&mut app, "newer1").contains(&reloads(3, "newer1")));
        let mut read = |id, hash: &str, result| {
            let hash = hash.into();
            app.update(Message::Core(Event::CommitFilesLoaded { id, hash, result }));
            app.panels
                .commit_files
                .as_ref()
                .map(|shown| shown.hash.clone())
        };
        let files = || Ok(changes("c2", vec![file(b"M ", "file1")]));
        assert_eq!(read(2, "new1", files()), Some("c1".into()), "out of date");
        assert_eq!(read(3, "newer1", Err("failed".into())), Some("c1".into()));
        assert!(become_(&mut app, "newer1").contains(&reloads(4, "newer1")));
        files_read(&mut app, "newer1", files());
        assert!(
            become_(&mut app, "c1").contains(&reloads(5, "c1")),
            "undone"
        );
    }

    #[test]
    fn keeps_the_patch_of_a_rewritten_commit_only_if_it_still_is_of_its_changes() {
        for (version, commit) in [("as it was", Some("new1")), ("changed", None)] {
            let mut app = commit_files_app();
            key(&mut app, "<space>");
            refresh_commits(&mut app, &["new1"], &[("c1", "new1")]);
            let mut rewritten = changes("c2", vec![file(b"M ", "file1")]);
            rewritten.versions.insert("file1".into(), version.into());
            files_read(&mut app, "new1", Ok(rewritten));
            let patch = app.patch.as_ref().map(|patch| patch.commit.as_str());
            assert_eq!(patch, commit, "{version}");
            assert_eq!(app.notice.is_some(), commit.is_none());
        }
    }

    #[test]
    fn puts_a_commits_files_in_the_patch_and_takes_them_out() {
        let mut app = commit_files_app();
        key(&mut app, "<space>");
        assert_eq!(patch_status(&app, "file1"), FileInPatch::Whole);
        assert_eq!(
            app.patch.as_ref().map(|patch| patch.commit.as_str()),
            Some("c1")
        );
        key(&mut app, "a");
        assert_eq!(
            patch_status(&app, "file2"),
            FileInPatch::Whole,
            "all of them"
        );
        key(&mut app, "a");
        assert_eq!(app.patch, None, "and out again once all are in");
    }

    #[test]
    fn puts_a_range_of_a_commits_files_in_the_patch() {
        let mut app = commit_files_app();
        key(&mut app, "v");
        key(&mut app, "j");
        key(&mut app, "<space>");
        assert_eq!(patch_status(&app, "file1"), FileInPatch::Whole);
        assert_eq!(patch_status(&app, "file2"), FileInPatch::Whole);
        key(&mut app, "<esc>");
        assert_eq!(
            app.view(Panel::Commits),
            View::CommitFiles,
            "ends the range"
        );
        key(&mut app, "<esc>");
        assert_eq!(app.view(Panel::Commits), View::Commits);
    }

    #[test]
    fn checks_a_file_out_of_its_commit_asking_before_it_overwrites_others() {
        let mut app = commit_files_app();
        let op = |path: &str| DiscardOp::Checkout {
            hash: "c1".into(),
            path: path.into(),
        };
        assert_eq!(key(&mut app, "c"), [discard(op("file1"))]);
        let losses = vec![DiscardLoss::Overwritten(vec!["file1".into()])];
        let effects = app.update(Message::Core(Event::Discarded {
            op: op("file1"),
            result: Err(poorgit_core::LossFailure::Losing(losses.clone())),
        }));
        let Some(Popup::Confirm { title, prompt, .. }) = app.popups.shown() else {
            panic!("{:?}", app.popups.shown());
        };
        assert_eq!(title, "Checkout file");
        assert_eq!(
            prompt,
            "Checking this out also discards the following. Are you sure?\n\n\
             - overwritten, with no copy in git: file1"
        );
        assert_eq!(effects, [Effect::GiveTimeToRead(1)]);
        app.update(Message::PopupRead(1));
        assert_eq!(
            key(&mut app, "<enter>"),
            [Effect::Core(Command::Change(Change::Discard {
                op: op("file1"),
                accepted: losses,
            }))]
        );
        key(&mut app, "v");
        key(&mut app, "k");
        assert_eq!(key(&mut app, "c"), [], "one at a time");
        key(&mut app, "<esc>");
        assert_eq!(key(&mut app, "c"), [discard(op("."))], "all of the commit");
    }

    fn discard_from_c1(paths: &[&str]) -> RebaseOp {
        RebaseOp::DiscardFromCommit {
            hash: "c1".into(),
            paths: paths.iter().map(|&path| path.into()).collect(),
        }
    }

    #[test]
    fn discards_a_commits_changes_to_the_selected_files() {
        let mut app = commit_files_app();
        key(&mut app, "<space>");
        key(&mut app, "d");
        let Some(Popup::Confirm { title, prompt, .. }) = app.popups.shown() else {
            panic!("{:?}", app.popups.shown());
        };
        assert_eq!(title, "Discard file changes");
        assert!(prompt.ends_with("\n\nNote: This will reset the active custom patch!"));
        let op = discard_from_c1(&["file1"]);
        assert_eq!(key(&mut app, "<enter>"), rebase_effect(op.clone()));
        app.update(Message::Core(Event::Rebased {
            op: op.clone(),
            result: Err(RebaseFailure::Failed("no".into())),
        }));
        assert!(app.patch.is_some(), "nothing was discarded");
        key(&mut app, "<esc>");
        app.update(Message::Core(Event::Rebased { op, result: Ok(()) }));
        assert_eq!(app.patch, None);

        key(&mut app, "k");
        key(&mut app, "v");
        key(&mut app, "j");
        key(&mut app, "d");
        assert!(
            matches!(app.popups.shown(), Some(Popup::Confirm { prompt, .. }) if !prompt.contains("Note"))
        );
        assert_eq!(
            key(&mut app, "<enter>"),
            rebase_effect(discard_from_c1(&["file1", "file2"])),
            "the directory's, each once"
        );
    }

    #[test]
    fn discards_both_paths_of_a_renamed_file() {
        let mut app = commits_panel(3);
        key(&mut app, "j");
        key(&mut app, "<enter>");
        let renamed = File {
            previous_path: Some("from".into()),
            ..file(b"R ", "to")
        };
        files_read(&mut app, "c1", Ok(changes("c2", vec![renamed])));
        key(&mut app, "d");
        assert_eq!(
            key(&mut app, "<enter>"),
            rebase_effect(discard_from_c1(&["to", "from"]))
        );
    }

    #[test]
    fn asks_before_discarding_from_a_commit_loses_ignored_files() {
        let mut app = commit_files_app();
        key(&mut app, "d");
        key(&mut app, "<enter>");
        let losses = vec![DiscardLoss::Ignored(vec![".env".into()])];
        let effects = app.update(Message::Core(Event::Rebased {
            op: discard_from_c1(&["file1"]),
            result: Err(RebaseFailure::WouldLose(losses.clone())),
        }));
        assert_eq!(effects, [Effect::GiveTimeToRead(1)]);
        assert!(
            matches!(app.popups.shown(), Some(Popup::Confirm { prompt, .. }) if prompt.ends_with("- ignored: .env"))
        );
        assert_eq!(key_at_once(&mut app, "<enter>"), [], "not read yet");
        app.update(Message::PopupRead(1));
        assert_eq!(
            key(&mut app, "<enter>"),
            [Effect::Core(Command::Change(Change::Rebase {
                op: discard_from_c1(&["file1"]),
                accepted: losses.clone(),
                head: None,
            }))]
        );
        app.update(Message::Core(Event::Rebased {
            op: discard_from_c1(&["file1"]),
            result: Err(RebaseFailure::WouldLose(losses)),
        }));
        app.update(Message::PopupRead(2));
        app.panels.commits.listed.items.remove(0);
        assert!(
            matches!(
                &key_with_heads(&mut app, "<enter>")[..],
                [Effect::Core(Command::Change(Change::Rebase { head: Some(head), .. }))]
                    if head == "c0"
            ),
            "refused by the session, as the branch has moved since"
        );
    }

    #[test]
    fn discards_only_from_the_branchs_commits() {
        let refused = |app: &mut App| {
            assert_eq!(key(app, "d"), []);
            assert_eq!(app.popups.shown(), None);
            assert!(!hint_names(app).contains(&"Discard"));
            app.notice.clone().unwrap_or_default()
        };
        let mut app = commit_files_app();
        app.stop_in(Operation::Merge);
        assert!(refused(&mut app).contains("merging or rebasing state"));
        let local = "Changes can only be discarded from local commits";
        let mut app = commit_files_app();
        app.panels.commits.listed.items.remove(1);
        assert_eq!(refused(&mut app), local, "no longer on the branch");
        let mut app = app_with_stash();
        key(&mut app, "5");
        key(&mut app, "<enter>");
        files_read(
            &mut app,
            "On main: newest-hash",
            Ok(changes("c0", vec![file(b"M ", "file1")])),
        );
        assert_eq!(refused(&mut app), local);
    }

    #[test]
    fn edits_a_commits_files() {
        let mut app = commit_files_app();
        let edit = |paths: &[&str]| {
            [Effect::Edit {
                paths: paths.iter().map(ToString::to_string).collect(),
                line: None,
                diff: Some(OfDiff {
                    worktree: None,
                    version: FileVersion::Commit("c1".into()),
                }),
            }]
        };
        assert_eq!(key(&mut app, "e"), edit(&["file1"]));
        key(&mut app, "k");
        assert_eq!(key(&mut app, "e"), []);
        assert_eq!(
            app.notice.as_deref(),
            Some("Cannot edit directories: you can only edit individual files")
        );
        key(&mut app, "v");
        key(&mut app, "j");
        key(&mut app, "j");
        assert_eq!(
            key(&mut app, "e"),
            edit(&["file1", "file2"]),
            "leaving out the directory selected with them"
        );
    }

    #[test]
    fn edits_files_in_the_files_panel() {
        let (mut app, _) = app_with(vec![
            file(b" M", "dir/a"),
            file(b" D", "dir/gone"),
            file(b"??", "z"),
        ]);
        let edit = |paths: &[&str]| {
            [Effect::Edit {
                paths: paths.iter().map(ToString::to_string).collect(),
                line: None,
                diff: None,
            }]
        };
        key(&mut app, "<");
        assert!(!hint_names(&app).contains(&"Edit"), "a directory");
        assert_eq!(key(&mut app, "e"), []);
        assert_eq!(
            app.notice.take().as_deref(),
            Some("Cannot edit directories: you can only edit individual files")
        );
        key(&mut app, "j");
        key(&mut app, "j");
        assert_eq!(
            hint_names(&app),
            ["Stage", "Commit", "Edit", "Stash", "Discard", "Reset"],
            "in lazygit's order"
        );
        assert_eq!(key(&mut app, "e"), edit(&["dir/a"]));
        key(&mut app, "v");
        key(&mut app, ">");
        assert_eq!(key(&mut app, "e"), edit(&["dir/a", "dir/gone", "z"]));
    }

    #[test]
    fn opens_a_link_beside_the_patchs_marks() {
        let mut app = commit_files_app();
        into_commit_file(&mut app, FILE1_DIFF);
        let effects = key(&mut app, "<space>");
        let request = render_into(&effects, PaneId::Main);
        let mut linked = text_rows(FILE1_DIFF);
        linked[0].link(0..4, "https://example.com");
        rendered(&mut app, &request, 0, linked, true);
        app.diffs.main_mut().set_offset(0);
        let main = layout::inner(app.areas().main);
        let open = [Effect::OpenLink("https://example.com".into())];
        for (column, links) in [(1, false), (2, true), (5, true), (6, false)] {
            let effects = mouse(&mut app, Mouse::Click, main.x + column, main.y);
            assert_eq!(effects == open, links, "column {column}");
        }
    }

    #[test]
    fn marks_each_row_of_a_wrapped_line_in_the_patch() -> Result<(), Box<dyn std::error::Error>> {
        let mut app = commit_files_app();
        let diff = added_prose(2, 10);
        into_commit_file(&mut app, &diff);
        // Out of hunk mode, to take only +000.
        key(&mut app, "a");
        let effects = key(&mut app, "<space>");
        let request = render_into(&effects, PaneId::Main);
        rendered(&mut app, &request, 0, wrapped_rows(&diff, 20), true);
        let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(120, 40))?;
        terminal.draw(|frame| view::draw(frame, &app))?;
        let main = layout::inner(app.pane_area(PaneId::Main).ok_or("the main pane")?);
        let buffer = terminal.backend().buffer();
        let marked: Vec<u16> = (0..main.height)
            .filter(|y| buffer[(main.x, main.y + y)].symbol() == "✓")
            .collect();
        assert_eq!(
            marked,
            [3, 4, 5],
            "+000, above +001 on the row it was selected on"
        );
        Ok(())
    }

    #[test]
    fn carries_on_at_the_next_change_once_lines_are_toggled() {
        let mut app = commit_files_app();
        into_commit_file(&mut app, TWO_ADDITIONS_AND_A_CHANGE);
        assert_eq!(selected(&app, PaneId::Main), Some((6..8, HUNK)));
        let effects = key(&mut app, "<space>");
        let narrower = render_into(&effects, PaneId::Main);
        rendered(
            &mut app,
            &narrower,
            0,
            text_rows(TWO_ADDITIONS_AND_A_CHANGE),
            true,
        );
        assert_eq!(
            selected(&app, PaneId::Main),
            Some((14..16, HUNK)),
            "-nine and +NINE"
        );
        key(&mut app, "<space>");
        assert_eq!(
            app.patch_marks(PaneId::Main, 6..16),
            Some(vec![
                true, true, false, false, false, false, false, false, true, true
            ])
        );
        assert_eq!(
            selected(&app, PaneId::Main),
            Some((14..16, HUNK)),
            "the last change stays selected"
        );
    }

    /// The patch options lazygit offers for a patch it can't move out of its commit.
    fn patch_options_without_moves() -> Vec<(Option<char>, String)> {
        vec![
            (Some('c'), "Reset patch".into()),
            (Some('a'), "Apply patch".into()),
            (Some('r'), "Apply patch in reverse".into()),
            (Some('y'), "Copy patch to clipboard".into()),
        ]
    }

    #[test]
    fn builds_a_patch_of_a_reflog_commits_files_which_it_does_not_move() {
        let mut app = app_with_reflog_and_tags();
        // Of the branch too, which lazygit doesn't move a patch out of from the reflog either.
        app.panels.reflog.items[1].hash = "c1".into();
        key(&mut app, "4");
        key(&mut app, "]");
        key(&mut app, "j");
        assert_eq!(
            key(&mut app, "<enter>"),
            [Effect::Core(Command::LoadCommitFiles {
                id: 1,
                hash: "c1".into(),
                since: None,
            })]
        );
        files_read(
            &mut app,
            "c1",
            Ok(CommitChanges {
                parent: None,
                ..changes("", vec![file(b"A ", "file1")])
            }),
        );
        assert_eq!(app.view(Panel::Commits), View::CommitFiles);
        key(&mut app, "j");
        key(&mut app, "<space>");
        assert_eq!(patch_status(&app, "file1"), FileInPatch::Whole);
        key(&mut app, "<c-p>");
        assert_eq!(menu_labels(&app), patch_options_without_moves());
        key(&mut app, "<esc>");
        key(&mut app, "<esc>");
        assert_eq!(app.view(Panel::Commits), View::Reflog);
    }

    #[test]
    fn builds_a_patch_of_a_stash_entry_from_its_files_or_its_diff() {
        let mut app = app_with_stash();
        key(&mut app, "5");
        let stash = "On main: newest-hash".to_owned();
        assert_eq!(
            key(&mut app, "<enter>"),
            [Effect::Core(Command::LoadCommitFiles {
                id: 1,
                hash: stash.clone(),
                since: None,
            })]
        );
        let effects = files_read(
            &mut app,
            &stash,
            Ok(changes("c0", vec![file(b"M ", "file1")])),
        );
        assert_eq!(app.view(Panel::Stash), View::CommitFiles);
        assert_eq!(
            commit_file_render(&effects),
            Some((
                "file1".into(),
                Source::CommitFile {
                    hash: stash.clone(),
                    parent: Some("c0".into())
                }
            ))
        );
        key(&mut app, "<space>");
        assert_eq!(
            app.patch.as_ref().map(|patch| patch.commit.as_str()),
            Some(stash.as_str())
        );
        key(&mut app, "<c-p>");
        assert_eq!(menu_labels(&app), patch_options_without_moves());
        key(&mut app, "<esc>");
        key(&mut app, "c");
        let effects = key(&mut app, "<esc>");
        assert_eq!(app.view(Panel::Stash), View::Stash);
        let request = render_into(&effects, PaneId::Main);
        assert_eq!(request.source, Source::Stash(0));
        assert_eq!(
            request.columns + layout::GUTTER_WIDTH,
            layout::inner(app.areas().main).width,
            "the diff makes room for the patch's marks"
        );
        rendered(&mut app, &request, 0, text_rows(FILE1_DIFF), true);
        let request = render_into(&key(&mut app, "0"), PaneId::Main);
        rendered(&mut app, &request, 0, text_rows(FILE1_DIFF), true);
        key(&mut app, "<space>");
        assert_eq!(
            app.patch.as_ref().map(|patch| patch.commit.as_str()),
            Some(stash.as_str()),
            "lines of the entry's diff"
        );
        assert_eq!(patch_status(&app, "file1"), FileInPatch::Part);
    }

    #[test]
    fn names_the_keys_of_a_focused_diff() {
        let mut app = merging_app();
        key(&mut app, "0");
        assert_eq!(
            hint_names(&app),
            [
                "Pick hunk",
                "Pick both hunks",
                "Previous hunk",
                "Next hunk",
                "Previous conflict",
                "Next conflict",
                "Undo",
                "Edit file",
                "View merge conflict options"
            ]
        );

        let mut app = app_reviewing(&[7]);
        review_diff(&mut app);
        assert_eq!(
            hint_names(&app),
            [
                "Comment",
                "Select line-by-line",
                "Submit review",
                "Changes since",
                "Exit back to side panel"
            ]
        );
    }

    /// `app` with the diff of the commit or file selected focused, its first hunk selected.
    fn commit_diff_focused(mut app: App) -> App {
        let request = pending_request(&app);
        rendered(&mut app, &request, 0, text_rows(FILE1_DIFF), true);
        let effects = key(&mut app, "0");
        if effects
            .iter()
            .any(|effect| matches!(effect, Effect::Render { .. }))
        {
            let request = render_into(&effects, PaneId::Main);
            rendered(&mut app, &request, 0, text_rows(FILE1_DIFF), true);
        }
        app
    }

    #[test]
    fn discards_the_selected_lines_from_a_commit_once_confirmed() {
        let commit = || {
            let mut app = commits_panel(3);
            key(&mut app, "j");
            app
        };
        for app in [commit(), commit_files_app()] {
            let mut app = commit_diff_focused(app);
            assert_eq!(
                app.describe(Action::Diff(DiffAction::DiscardLines)),
                Some("Remove lines from commit")
            );
            app.patch = Some(CustomPatch::new("c0".into(), true));
            assert_eq!(key(&mut app, "d"), []);
            let Some(Popup::Confirm { title, prompt, .. }) = app.popups.shown() else {
                panic!("{:?}", app.popups.shown());
            };
            assert_eq!(title, "Discard lines from commit");
            assert_eq!(
                prompt,
                "Are you sure you want to discard the selected lines from this commit?\n\n\
                 Note: This will reset the active custom patch!"
            );
            let mut lines = CustomPatch::new("c1".into(), true);
            let line = |deleted| ChangeLine { line: 2, deleted };
            lines.set_lines("file1", &[line(true), line(false)], true);
            let op = RebaseOp::Patch {
                patch: lines,
                op: PatchOp::Remove,
            };
            assert_eq!(key(&mut app, "<enter>"), [rebasing(op.clone())]);
            app.update(Message::Core(Event::Rebased { op, result: Ok(()) }));
            assert_eq!(app.patch, None);
            assert!(app.diffs.is_carrying_on(), "at the change in their place");
            key(&mut app, "<esc>");
            assert!(!app.diffs.is_carrying_on(), "nothing is to be staged there");
        }
    }

    #[test]
    fn discards_no_lines_from_what_isnt_a_commit_to_rewrite() {
        let refused = |app: &mut App| {
            assert_eq!(key(app, "d"), []);
            assert_eq!(app.popups.shown(), None);
            app.notice.clone().unwrap_or_default()
        };
        let mut stash = app_with_stash();
        key(&mut stash, "5");
        let mut stash = commit_diff_focused(stash);
        let only_local = "Changes can only be discarded from local commits";
        assert_eq!(refused(&mut stash), only_local);

        let mut rebasing = commit_diff_focused(commits_panel(3));
        rebasing.stop_in(Operation::Rebase);
        assert!(refused(&mut rebasing).starts_with("You cannot build a patch"));

        let mut range = commits_panel(3);
        key(&mut range, "v");
        key(&mut range, "j");
        let mut range = commit_diff_focused(range);
        assert_eq!(
            refused(&mut range),
            "Changes cannot be discarded from a multiselection of commits"
        );

        let mut without_context = commit_diff_focused(commits_panel(3));
        without_context.config.git.diff_context_size = 0;
        assert!(
            refused(&mut without_context)
                .starts_with("Removing lines from a commit is not possible")
        );
    }

    fn patch_effect(app: &App, op: PatchOp) -> Vec<Effect> {
        vec![rebasing(RebaseOp::Patch {
            patch: app
                .patch
                .clone()
                .unwrap_or_else(|| CustomPatch::new(String::new(), true)),
            op,
        })]
    }

    #[test]
    fn offers_what_to_do_with_the_patch() {
        let mut app = commits_panel(3);
        assert_eq!(key(&mut app, "<c-p>"), []);
        assert!(
            app.notice
                .as_deref()
                .is_some_and(|notice| notice.starts_with("No patch"))
        );
        let mut app = patched_app();
        key(&mut app, "<c-p>");
        assert_eq!(
            menu_labels(&app),
            [
                (Some('c'), "Reset patch".into()),
                (Some('m'), "Move patch to selected commit (c0)".into()),
                (Some('a'), "Apply patch".into()),
                (Some('r'), "Apply patch in reverse".into()),
                (Some('d'), "Remove patch from original commit (c1)".into()),
                (Some('i'), "Move patch out into index".into()),
                (
                    Some('n'),
                    "Move patch into new commit after the original commit".into()
                ),
                (
                    Some('N'),
                    "Move patch into new commit before the original commit".into()
                ),
                (Some('y'), "Copy patch to clipboard".into()),
            ]
        );
        let patch = app.patch.clone().expect("c1's file1 is in it");
        assert_eq!(
            key(&mut app, "y"),
            [Effect::Core(Command::ReadText(TextToCopy::Patch(patch)))]
        );
        let effects = app.update(Message::Copied {
            what: "Patch".into(),
            result: Ok(()),
        });
        assert_eq!(
            shown_status(&app).as_deref(),
            Some("Patch copied to clipboard")
        );
        assert!(matches!(effects[..], [Effect::ExpireStatus { .. }]));
        key(&mut app, "<c-p>");
        key(&mut app, "c");
        assert_eq!(app.patch, None);
    }

    #[test]
    fn removes_the_patch_from_its_commit_and_moves_it_to_another() {
        let mut app = patched_app();
        key(&mut app, "<c-p>");
        let expected = patch_effect(&app, PatchOp::Remove);
        assert_eq!(key(&mut app, "d"), expected);
        assert_eq!(shown_status(&app).as_deref(), Some("Rebasing"));

        key(&mut app, "<c-p>");
        let expected = patch_effect(&app, PatchOp::MoveTo("c0".into()));
        assert_eq!(key(&mut app, "m"), expected);

        key(&mut app, "j");
        key(&mut app, "j");
        key(&mut app, "<c-p>");
        let expected = patch_effect(&app, PatchOp::MoveTo("c2".into()));
        assert_eq!(key(&mut app, "m"), expected);
    }

    #[test]
    fn moves_the_patch_into_the_index_stashing_changes_first() {
        let mut app = patched_app();
        key(&mut app, "<c-p>");
        key(&mut app, "i");
        assert_eq!(confirm_title(&app), Some("Must stash"));
        let expected = patch_effect(&app, PatchOp::IntoIndex);
        assert_eq!(key(&mut app, "<enter>"), expected);
    }

    #[test]
    fn moves_the_patch_into_a_new_commit_after_or_before_its_own() {
        let mut app = patched_app();
        key(&mut app, "<c-p>");
        key(&mut app, "n");
        assert_eq!(
            commit_popup(&app).map(CommitMessage::titles),
            Some(("Commit summary", "Commit description"))
        );
        type_text(&mut app, "split");
        let expected = patch_effect(
            &app,
            PatchOp::NewCommit {
                placement: CommitPlacement::After,
                summary: "split".into(),
                description: String::new(),
            },
        );
        assert_eq!(key(&mut app, "<enter>"), expected);
        key(&mut app, "<c-p>");
        key(&mut app, "N");
        type_text(&mut app, "first");
        let expected = patch_effect(
            &app,
            PatchOp::NewCommit {
                placement: CommitPlacement::Before,
                summary: "first".into(),
                description: String::new(),
            },
        );
        assert_eq!(key(&mut app, "<enter>"), expected);
    }

    #[test]
    fn applies_the_patch_staging_the_files_it_touches_first() {
        let mut app = patched_app();
        app.update(Message::Core(Event::Refreshed(Ok(Box::new(Snapshot {
            commits: app.panels.commits.listed.items.clone().into(),
            ..empty_snapshot(vec![file(b" M", "file1")])
        })))));
        key(&mut app, "<c-p>");
        key(&mut app, "r");
        assert_eq!(confirm_title(&app), Some("Must stage files"));
        let expected = patch_effect(
            &app,
            PatchOp::Apply {
                direction: PatchDirection::Reverse,
                stage: vec!["file1".into()],
            },
        );
        assert_eq!(key(&mut app, "<enter>"), expected);
        assert!(app.patch.is_some(), "an applied patch is kept");
    }

    #[test]
    fn is_done_with_a_moved_patch_that_stopped_for_conflicts() {
        let mut app = patched_app();
        let op = RebaseOp::Patch {
            patch: CustomPatch::new("c1".into(), true),
            op: PatchOp::Remove,
        };
        app.update(Message::Core(Event::Rebased {
            op,
            result: Err(RebaseFailure::Conflicts {
                operation: Some(Operation::Rebase),
                left: Vec::new(),
            }),
        }));
        assert_eq!(app.patch, None);
    }

    /// lazygit's `FilterFiles`, `FilterFilesStageAll` and `FilterFilesStageDirectory`.
    #[test]
    fn acts_only_on_the_files_a_filter_shows() {
        let files = [
            file(b" M", "dir/apple"),
            file(b" M", "dir/banana"),
            file(b" M", "dir/pineapple"),
            file(b" M", "orange"),
        ];
        let (mut app, _) = app_with(files.to_vec());
        key(&mut app, ">");
        key(&mut app, "/");
        assert_eq!(app.panels.files_list.selected, 0);
        type_text(&mut app, "apple");
        assert_eq!(
            file_rows(&app),
            ["dir", "dir/apple", "dir/pineapple"],
            "as it is typed"
        );
        key(&mut app, "<enter>");
        let shown = Effect::Core(Command::Change(Change::ToggleStaged(vec![
            files[0].clone(),
            files[2].clone(),
        ])));
        assert_eq!(key(&mut app, "a"), [shown]);
        let shown = Effect::Core(Command::Change(Change::ToggleStaged(vec![
            files[0].clone(),
            files[2].clone(),
        ])));
        assert_eq!(key(&mut app, "<space>"), [shown], "in the directory");
        key(&mut app, "d");
        let effects = key(&mut app, "x");
        assert!(
            matches!(
                &effects[..],
                [Effect::Core(Command::Change(Change::Discard { op: DiscardOp::Files { files: discarded, .. }, .. }))]
                    if *discarded == [files[0].clone(), files[2].clone()]
            ),
            "{effects:?}"
        );

        let (column, row) = files_row(&app, 2);
        let effects = mouse(&mut app, Mouse::Click, column, row);
        assert_eq!(
            renders(&effects),
            [diff_request("dir/pineapple", DiffSide::Unstaged)]
        );
        key(&mut app, "<esc>");
        assert_eq!(file_rows(&app).len(), 6, "all of them, and the root");
        assert_eq!(
            app.selected_node().map(|node| node.path().to_string()),
            Some("dir/pineapple".into()),
            "still selected"
        );
    }
}
