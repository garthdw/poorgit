//! Committing, rebasing, and the lists of commits.

use std::collections::HashSet;
use std::ops::RangeInclusive;

use poorgit_config::{Log, LogOrder, ScreenMode, ShowGraph};
use poorgit_core::amended::{self, MarkedBase};
use poorgit_core::pull_requests::commit_page;
use poorgit_core::{
    Change, Command, CommitOp, CommitRules, FixupsOf, PatchOp, RebaseFailure, RebaseOp, Source,
    Unfinished, rules, wording,
};
use poorgit_git::bstr::BString;
use poorgit_git::{
    AuthorChange, Commit as GitCommit, Destination, DiscardLoss, File, FixupBase, Operation,
    OperationStep, Stop, TodoChange, TodoCommand, refs_at, short_hash, undo,
};
use ratatui::layout::Position;

use super::changes::{commit_status, in_footer, rebase_status};
use super::keys::ViewKey;
use super::patching::FilesFor;
use super::popups::menu_items;
use super::{
    Action, App, BranchCommits, CONFLICTS, CommitRow, CommitsTab, Copied, Effect, FIND_FIXUP_BASE,
    LOAD_ALL_COMMITS_MARGIN, Mode, View, abort_title, first_row_shown, options_titles,
};
use crate::autoscroll::Autoscroll;
use crate::commits;
use crate::keybindings::{KeyCode, Keybinding};
use crate::layout::{self, Panel};
use crate::list::ListState;
use crate::list::{List, Listed};
use crate::popup::{
    Chosen, CommitMessage, Confirmed, Menu, MessageAction, Popup, Prompted, Purpose, radio_label,
};
use crate::task::{Commit, MessageFor, PatchAction, Task};

const ADD_CO_AUTHOR: &str = "Add co-author (must look like 'Name <Email>')";

const PASTE_MESSAGE: &str = "Paste commit message from clipboard";

const LOG_MENU: &str = "Commit Log Options";

const NOT_LISTED: &str = "Base commit is not in current view";

/// A drag of the selected commits, as the lazygit fork's `commitDragState`.
#[derive(Debug)]
pub(super) struct CommitDrag {
    /// The commit pressed, which a release without moving selects, as a click would.
    pressed: usize,
    /// The selection's first and last commit at the press.
    start: usize,
    end: usize,
    dragged: Vec<DraggedCommit>,
    /// The highest and lowest places they can go.
    min: Destination,
    max: Destination,
    /// Where they go if dropped now, or `None` where they would stay put.
    destination: Option<Destination>,
    /// Whether the pointer moved since the press, which tells a drag from a click.
    moved: bool,
    /// Whether the pointer left the row pressed: only then do the stack's branches show, or a
    /// click that moved a little could make rows appear and offer somewhere to drop.
    left_pressed_row: bool,
    autoscroll: Autoscroll,
}

impl CommitDrag {
    pub(super) fn can_scroll(&self, direction: isize) -> bool {
        can_scroll_drag((self.min, self.max, self.destination), direction)
    }
}

/// What tells a dragged commit apart, to find it again once a refresh has moved it.
#[derive(Debug, PartialEq, Eq)]
struct DraggedCommit {
    hash: String,
    subject: String,
    action: Option<poorgit_git::TodoAction>,
}

impl DraggedCommit {
    pub(super) fn of(commit: &GitCommit) -> Self {
        Self {
            hash: commit.hash.clone(),
            subject: commit.subject.clone(),
            action: commit.action.clone(),
        }
    }
}

impl App {
    pub(super) fn load_message(&mut self, hash: String, then: MessageFor) -> Effect {
        let id = self.asked_messages.ask(then);
        Effect::Core(Command::LoadCommitMessage { id, hash })
    }

    /// Opens the popup that message `id`, commit `hash`'s, was asked for.
    pub(super) fn commit_message_loaded(
        &mut self,
        id: u32,
        hash: String,
        result: Result<String, String>,
    ) {
        let Some(then) = self.asked_messages.answered(id) else {
            return;
        };
        match result {
            Ok(message) => {
                let (summary, description) = split_message(&message);
                let purpose = match then {
                    MessageFor::Reword => Purpose::Reword { hash },
                    MessageFor::Amend { with_changes } => {
                        Purpose::AmendCommit { hash, with_changes }
                    }
                };
                self.open(Popup::CommitMessage(CommitMessage::new(
                    summary,
                    description,
                    purpose,
                )));
            }
            Err(error) => self.notice = Some(error),
        }
    }

    pub(super) fn rebased(
        &mut self,
        op: RebaseOp,
        result: Result<(), RebaseFailure>,
    ) -> Vec<Effect> {
        self.stop_status(rebase_status(&op).map(in_footer));
        if let Err(RebaseFailure::WouldLose(accepted)) = result {
            self.confirm_losing(Confirmed::LosingRebase {
                op,
                accepted,
                head: self.head_commit(),
            });
            return vec![];
        }
        let result = match result {
            Err(RebaseFailure::NotPutBack(said)) => {
                self.alert(said);
                Ok(())
            }
            result => result,
        };
        // As lazygit, a patch moved is done with, though its move stopped for conflicts.
        let resets_patch = match &op {
            RebaseOp::Patch { op, .. } => !matches!(op, PatchOp::Apply { .. }),
            RebaseOp::DiscardFromCommit { .. } => true,
            _ => false,
        };
        if resets_patch && matches!(result, Ok(()) | Err(RebaseFailure::Conflicts { .. })) {
            self.patch = None;
        }
        // As lazygit's `selectRebaseResultCommit`: the first selected commit is gone,
        // and the one left in its place is selected.
        if let RebaseOp::Edit {
            command: TodoCommand::Drop | TodoCommand::Squash | TodoCommand::Fixup,
            ..
        } = &op
        {
            self.commits.listed.list.collapse_to_top();
        }
        if let RebaseOp::Onto(_) = &op
            && matches!(result, Ok(()) | Err(RebaseFailure::Conflicts { .. }))
        {
            self.marked_base = None;
        }
        let (len, height) = (
            self.commits.listed.items.len(),
            self.panel_height(Panel::Commits),
        );
        match result {
            Ok(()) => {
                // Its todos are there to be changed.
                if let RebaseOp::Onto(rebase) = &op
                    && rebase.interactive
                {
                    return self.focus_commits(|_, _, _| {});
                }
                // The new branch, which is checked out, comes first.
                if let RebaseOp::MoveCommits { .. } = &op {
                    self.branches.list = ListState::default();
                }
                if let RebaseOp::Move { by, .. } | RebaseOp::MoveTodos { by, .. } = op {
                    self.commits.listed.list.shift(by, len, height);
                }
                if let RebaseOp::DeleteUpdateRefs { references, .. } = &op {
                    self.commits.listed.list.shrink_range(references.len());
                }
                // The lines taken out of the commit are gone from its diff.
                if self.main_focused
                    && matches!(
                        &op,
                        RebaseOp::Patch {
                            op: PatchOp::Remove,
                            ..
                        }
                    )
                {
                    self.carry_on_from(None);
                }
                // As lazygit, pasted commits are no longer marked once the paste lands;
                // one that stopped for conflicts leaves them, to paste again if aborted.
                if matches!(op, RebaseOp::CherryPick(_)) {
                    self.copied.pasted = true;
                }
                // As lazygit's `CheckMergeOrRebaseAndSelectHeadCommit`.
                if matches!(op, RebaseOp::Merge { .. } | RebaseOp::SquashMerge { .. }) {
                    self.commits.listed.list.select_only(0, len, height);
                }
            }
            Err(RebaseFailure::Conflicts { operation, .. }) => {
                let abort = operation.map(|operation| {
                    (
                        abort_title(operation).to_owned(),
                        Some('a'),
                        Chosen::Step(operation, OperationStep::Abort),
                    )
                });
                let view = ("View conflicts".to_owned(), None, Chosen::ViewConflicts);
                // The one for an earlier stop is out of date.
                self.popups.close_if(is_conflicts_menu);
                self.open_menu(CONFLICTS, std::iter::once(view).chain(abort));
            }
            Err(RebaseFailure::StepFailed { error, .. }) => {
                self.alert(error);
                self.reopen_message(op);
            }
            // Seen to above.
            Err(RebaseFailure::WouldLose(_) | RebaseFailure::NotPutBack(_)) => {}
            Err(RebaseFailure::Failed(error)) => {
                self.alert(error);
                self.reopen_message(op);
            }
        }
        vec![]
    }

    pub(super) fn open_fixup_menu(&mut self) {
        if let Some(commit) = self.selected_commit() {
            let hash = commit.hash.clone();
            self.open_menu(
                "Create fixup commit",
                vec![
                    (
                        "fixup! commit",
                        Some('f'),
                        Chosen::Do(Task::Commit(Commit::Fixup(hash.clone()))),
                    ),
                    (
                        "amend! commit with changes",
                        Some('a'),
                        Chosen::Do(Task::Commit(Commit::AmendOf(hash.clone()))),
                    ),
                    (
                        "amend! commit without changes (pure reword)",
                        Some('r'),
                        Chosen::EditMessage {
                            hash,
                            then: MessageFor::Amend {
                                with_changes: false,
                            },
                        },
                    ),
                ],
            );
        }
    }

    pub(super) fn quick_start_rebase(&mut self) -> Vec<Effect> {
        if let Some(refused) = self.commit_rules().rebase() {
            return self.refuse(refused);
        }
        let Some(refused) = self.commit_rules().rebase_branch() else {
            return self.start_rebase(RebaseOp::EditBranch);
        };
        let edit = &self.config.keybinding.universal.edit;
        let edit_key = edit.first().map(ToString::to_string).unwrap_or_default();
        self.refuse(format!(
            "{refused} You can start an interactive rebase from a specific commit by selecting \
             the commit and pressing `{edit_key}`."
        ))
    }

    pub(super) fn confirm_undo(&mut self, redo: bool) -> Vec<Effect> {
        if let Some(refused) = self.commit_rules().undo(redo) {
            return self.refuse(refused);
        }
        let planned = if redo {
            undo::redo(&self.reflog.items)
        } else {
            undo::undo(&self.reflog.items)
        };
        if let Some(step) = planned {
            let prompt = match &step {
                undo::Step::SoftReset(to) => {
                    format!(
                        "Are you sure you want to soft reset to '{}'?",
                        short_hash(to)
                    )
                }
                undo::Step::HardReset(to) => format!(
                    "Are you sure you want to hard reset to '{}'? An auto-stash will be \
                     performed if necessary.",
                    short_hash(to)
                ),
                undo::Step::ResetBack(to) => format!(
                    "Are you sure you want to reset to '{}'? Uncommitted changes are kept.",
                    short_hash(to)
                ),
                undo::Step::Checkout(to) => format!(
                    "Are you sure you want to checkout '{to}'? An auto-stash will be \
                     performed if necessary."
                ),
            };
            self.confirm(
                if redo { "Redo" } else { "Undo" },
                prompt,
                Confirmed::Undo {
                    step,
                    redo,
                    head: self.head_commit(),
                },
            );
        }
        vec![]
    }

    /// Acts on the selected commits as lazygit's commits panel does: while rebasing, by giving
    /// their todos the action's command, and otherwise by starting an interactive rebase that
    /// does.
    pub(super) fn rebase_commit(&mut self, action: Action) -> Vec<Effect> {
        let range = self.commits.listed.list.selected_range();
        let command = rebase_command(action);
        let edit = |flag: &str| self.commit_rules().edit_op(&range, command, flag);
        let op = match edit("") {
            Ok(op) => op,
            Err(refused) => return self.refuse(refused),
        };
        let commits = self
            .commits
            .listed
            .items
            .get(range.clone())
            .unwrap_or_default();
        let (title, prompt) = match (&op, command, commits) {
            (_, _, []) => return vec![],
            (RebaseOp::DeleteUpdateRefs { .. }, ..) => (
                "Drop commit",
                "Are you sure you want to delete the selected update-ref todo(s)? This \
                 is irreversible except by aborting the rebase.",
            ),
            (RebaseOp::ChangeTodos(_), ..) => return self.start_rebase(op),
            (_, TodoCommand::Squash, _) => (
                "Squash",
                "Are you sure you want to squash the selected commit(s) into the commit below?",
            ),
            (_, TodoCommand::Fixup, _) => {
                let with_message = match edit("-C") {
                    Ok(op) => Chosen::Do(Task::Rebase(op)),
                    Err(refused) => Chosen::Refused(refused.into()),
                };
                self.open_menu(
                    "Fixup",
                    vec![
                        ("Fixup", Some('f'), Chosen::Do(Task::Rebase(op))),
                        (
                            "Fixup and use this commit's message",
                            Some('c'),
                            with_message,
                        ),
                    ],
                );
                return vec![];
            }
            (_, TodoCommand::Drop, [merge]) if merge.is_merge() => (
                "Drop commit",
                "Are you sure you want to drop the selected merge commit? Note that it will also \
                 drop all the commits that were merged in by it.",
            ),
            (_, TodoCommand::Drop, _) => (
                "Drop commit",
                "Are you sure you want to drop the selected commit(s)?",
            ),
            _ => return self.start_rebase(op),
        };
        self.confirm(title, prompt, Confirmed::Do(Task::Rebase(op)));
        vec![]
    }

    /// Offers to continue from `stop`, where the conflicts are all resolved.
    pub(super) fn offer_to_continue(&mut self, stop: Stop) {
        self.open(Popup::confirm(
            "Continue",
            self.aborted_merge.as_deref().map_or_else(
                || {
                    format!(
                        "All merge conflicts resolved. Continue {}?",
                        wording::operation_name(stop.operation)
                    )
                },
                without_merge_prompt,
            ),
            Confirmed::ContinueAfterConflicts(stop),
        ));
    }

    /// Marks what the marked base was amended to, or finds whether it is still in the branch where
    /// it isn't among the commits, which may not all be loaded.
    pub(super) fn follow_marked_base(&mut self) -> Option<Effect> {
        let marked = self.marked_base.as_ref()?;
        match amended::marked_base(
            &self.all_commits().listed.items,
            &self.reflog.items,
            self.operation,
            marked,
        ) {
            MarkedBase::Stays => None,
            MarkedBase::Became(hash) => {
                self.marked_base = Some(hash);
                None
            }
            MarkedBase::NotListed => Some(Effect::Core(Command::CheckMarkedBase(marked.clone()))),
        }
    }

    /// Reads the files of what the commit whose files are shown was amended to, if it is no longer
    /// among the commits, or of what it was before, if that was undone. It is followed only on the
    /// same branch, as discarding changes the one shown.
    pub(super) fn follow_amended_commit(&mut self) -> Option<Effect> {
        let shown = self.commit_files.as_ref()?;
        let branch = self.branch_worked_on();
        let is_followed = shown.can_rebase && branch.is_some() && branch == shown.branch.as_deref();
        let becomes = amended::version_among(
            &self.all_commits().listed.items,
            &self.reflog.items,
            &shown.hash,
        )
        .filter(|hash| is_followed && *hash != shown.hash);
        let shown = self.commit_files.as_mut()?;
        shown.becomes.clone_from(&becomes);
        Some(self.load_files(becomes?, None, FilesFor::Reload))
    }

    /// lazygit's reword: the selected commit's message to edit in the commit message popup, or
    /// in git's editor.
    pub(super) fn reword(&mut self, in_editor: bool) -> Vec<Effect> {
        let Some(commit) = self
            .commits
            .listed
            .items
            .get(self.commits.listed.list.selected)
        else {
            return vec![];
        };
        let hash = commit.hash.clone();
        if !in_editor {
            return vec![self.load_message(hash, MessageFor::Reword)];
        }
        let op = RebaseOp::RewordInEditor {
            hash,
            message: None,
        };
        if self.config.gui.skip_reword_in_editor_warning {
            return self.start_rebase(op);
        }
        self.confirm(
            "Reword in editor",
            "Are you sure you want to reword this commit in your editor?",
            Confirmed::Do(Task::Rebase(op)),
        );
        vec![]
    }

    /// Moves the selected commits past the one below or above them, as lazygit's `moveDown` and
    /// `moveUp` do: mid-rebase by moving their todos, otherwise by rebasing.
    pub(super) fn move_commit(&mut self, down: bool) -> Vec<Effect> {
        let range = self.commits.listed.list.selected_range();
        if let Some(refused) = self.commit_rules().move_past(&range, down) {
            return self.refuse(refused);
        }
        let stack = self.update_ref_branches();
        let Some(destination) = Destination::next(&stack, *range.start(), *range.end(), down)
        else {
            return vec![];
        };
        self.move_commits_to(&range, destination, &stack)
    }

    /// Moves the commits at `range` to `destination`, among the branches of the `stack`.
    fn move_commits_to(
        &mut self,
        range: &RangeInclusive<usize>,
        destination: Destination,
        stack: &[Vec<String>],
    ) -> Vec<Effect> {
        match self.commit_rules().move_op(range, destination, stack) {
            Ok(op) => self.start_rebase(op),
            Err(refused) => self.refuse(refused),
        }
    }

    /// The branch that is checked out, or being rebased.
    pub(super) fn branch_worked_on(&self) -> Option<&str> {
        self.current_branch().or(self.rebased_branch.as_deref())
    }

    /// The branches of the stack below the checked-out one at each commit, which a rebase moves:
    /// none unless `rebase.updateRefs` is set, nor while something is under way.
    pub fn update_ref_branches(&self) -> Vec<Vec<String>> {
        if !self.updates_refs || self.operation.is_some() {
            return Vec::new();
        }
        poorgit_git::update_ref_branches(
            &self.commits.listed.items,
            &self.branches.items,
            self.current_branch(),
            &self.config.git.main_branches,
            &self.worktrees.items,
        )
    }

    /// lazygit's set-fixup-message menu, for a fixup todo of the rebase under way.
    pub(super) fn set_fixup_message(&mut self) -> Vec<Effect> {
        let selected = self.commits.listed.list.selected;
        if let Some(refused) = self.commit_rules().set_fixup_message(selected) {
            return self.refuse(refused);
        }
        let Some(commit) = self.commits.listed.selected() else {
            return vec![];
        };
        let fixup = |flag: &str| {
            Chosen::Do(Task::Rebase(RebaseOp::ChangeTodos(vec![TodoChange {
                hash: commit.hash.clone(),
                command: TodoCommand::Fixup,
                flag: flag.to_owned(),
            }])))
        };
        let items = vec![
            (
                "Fixup and discard this commit's message",
                Some('f'),
                fixup(""),
            ),
            (
                "Fixup and use this commit's message",
                Some('c'),
                fixup("-C"),
            ),
        ];
        self.open_menu("Set fixup message", items);
        vec![]
    }

    /// lazygit's apply-fixup-commits menu: melding the `fixup!` commits of the current branch,
    /// or above the selected commit, into theirs.
    pub(super) fn squash_above(&mut self) -> Vec<Effect> {
        if let Some(refused) = self.commit_rules().rebase() {
            return self.refuse(refused);
        }
        let Some(selected) = self.selected_commit() else {
            return vec![];
        };
        let above_selected = Chosen::Do(Task::Rebase(RebaseOp::Autosquash(FixupsOf::Above(
            selected.hash.clone(),
        ))));
        let in_branch = match self.commit_rules().squash_branch() {
            Some(refused) => Chosen::Refused(refused.into()),
            None => Chosen::Do(Task::Rebase(RebaseOp::Autosquash(FixupsOf::Branch))),
        };
        self.open_menu(
            "Apply fixup commits",
            vec![
                ("In current branch", Some('b'), in_branch),
                ("Above the selected commit", Some('a'), above_selected),
            ],
        );
        vec![]
    }

    pub(super) fn commit_rules(&self) -> CommitRules<'_> {
        CommitRules::new(&self.commits.listed.items, self.operation)
            .filtered_from(&self.all_commits().listed.items)
    }

    pub(super) fn head_commit(&self) -> Option<String> {
        self.commit_rules().head().map(|commit| commit.hash.clone())
    }

    pub(super) fn start_rebase(&mut self, op: RebaseOp) -> Vec<Effect> {
        self.start_losing_rebase(op, Vec::new(), self.head_commit())
    }

    /// Starts `op`, planned on the commit `head`, which asks first if it would lose more than is
    /// `accepted`.
    pub(super) fn start_losing_rebase(
        &mut self,
        op: RebaseOp,
        accepted: Vec<DiscardLoss>,
        head: Option<String>,
    ) -> Vec<Effect> {
        self.send_change(Change::Rebase { op, accepted, head })
    }

    /// The mode under way, or the one to reset first, as lazygit's `GetActiveMode`.
    pub fn mode(&self) -> Option<Mode> {
        if self.comparison.is_some() {
            Some(Mode::Comparing)
        } else if self.patch.is_some() {
            Some(Mode::Patch)
        } else if self.filtering.is_some() {
            Some(Mode::Filtering)
        } else if self.marked_base.is_some() {
            Some(Mode::MarkedBase)
        } else if !self.copied.shown().is_empty() {
            Some(Mode::Copied)
        } else {
            self.operation
                .filter(|_| !self.is_rebasing())
                .map(Mode::Stopped)
                .or(self.bisect.as_ref().map(|_| Mode::Bisecting))
        }
    }

    /// Whether a rebase, or another change like it, runs or waits. A refresh meanwhile can find an
    /// operation under way that isn't the user's to abort.
    fn is_rebasing(&self) -> bool {
        self.is_unfinished(|change| matches!(change, Change::Rebase { .. }))
    }

    /// Whether a change that `is_wanted` runs or waits.
    pub(super) fn is_unfinished(&self, is_wanted: impl Fn(&Change) -> bool) -> bool {
        let Unfinished { running, waiting } = &self.unfinished;
        (running.iter().chain(waiting)).any(|sent| is_wanted(&sent.change))
    }

    pub(super) fn reset_mode(&mut self) -> Vec<Effect> {
        match self.mode() {
            Some(Mode::Comparing) => return self.compare_with(None),
            Some(Mode::Patch) => return self.patch_action(PatchAction::Reset, false),
            Some(Mode::Filtering) => return self.stop_filtering(),
            Some(Mode::MarkedBase) => self.marked_base = None,
            Some(Mode::Copied) => self.copied = Copied::default(),
            Some(Mode::Stopped(operation)) => return self.abort(operation, true),
            Some(Mode::Bisecting) => {
                self.confirm_bisect_reset();
            }
            None => {}
        }
        vec![]
    }

    /// As lazygit's `abortMergeOrRebase`: asks first if it discards changes, or if `asks`.
    pub(super) fn abort(&mut self, operation: Operation, asks: bool) -> Vec<Effect> {
        let files = self
            .nested()
            .files_to_discard_before_abort(operation, self.files.tree.files());
        let name = wording::operation_name(operation);
        let (prompt, op) = if files.is_empty() {
            let abort = RebaseOp::Step(operation, OperationStep::Abort);
            if !asks {
                return self.start_rebase(abort);
            }
            (format!("Are you sure you want to abort {name}?"), abort)
        } else {
            let paths: Vec<String> = files.iter().map(|file| file.path.to_string()).collect();
            (
                format!(
                    "Aborting {name} also discards the unstaged changes of these files. Are \
                     you sure?\n\n- {}",
                    paths.join("\n- ")
                ),
                RebaseOp::DiscardAndAbort { operation, files },
            )
        };
        self.confirm(
            abort_title(operation),
            prompt,
            Confirmed::Do(Task::Rebase(op)),
        );
        vec![]
    }

    /// lazygit's `CopyRange`: copies the selected commits, or uncopies them if all are copied,
    /// starting afresh when copying from another list, or once the last copied were pasted.
    pub(super) fn copy_commits(&mut self) {
        let from = self.view(self.focused);
        fn commits(listed: &Listed<GitCommit>) -> (Vec<&String>, Vec<&String>) {
            let hashes: Vec<&String> = listed.items.iter().map(|commit| &commit.hash).collect();
            let selected = hashes.get(listed.list.selected_range());
            (hashes.clone(), selected.unwrap_or_default().to_vec())
        }
        let (hashes, selected) = match (from, &self.branch_commits) {
            (View::Reflog, _) => (
                self.reflog.items.iter().map(|entry| &entry.hash).collect(),
                self.reflog
                    .selected()
                    .map(|entry| &entry.hash)
                    .into_iter()
                    .collect(),
            ),
            (View::BranchCommits, Some(branch_commits)) => commits(&branch_commits.commits.listed),
            _ => commits(&self.commits.listed),
        };
        if self.copied.from != Some(from) || self.copied.pasted {
            self.copied = Copied {
                from: Some(from),
                ..Copied::default()
            };
        }
        let mut copied: HashSet<&String> = self.copied.hashes.iter().collect();
        if selected.iter().all(|hash| copied.contains(hash)) {
            for hash in &selected {
                copied.remove(hash);
            }
        } else {
            copied.extend(selected);
        }
        // In the list's order, newest first, as they are picked in reverse.
        let mut in_order = Vec::new();
        for hash in hashes {
            if copied.remove(hash) {
                in_order.push(hash.clone());
            }
        }
        self.copied.hashes = in_order;
    }

    /// lazygit's paste: cherry-picks the copied commits onto the checked-out branch, once
    /// confirmed, stashing the changes in the working tree around it.
    pub(super) fn paste_commits(&mut self) {
        if self.copied.hashes.is_empty() {
            self.notice = Some("No copied commits".into());
            return;
        }
        self.confirm(
            "Cherry-pick",
            format!(
                "Are you sure you want to cherry-pick the {} copied commit(s) onto this branch?",
                self.copied.hashes.len()
            ),
            Confirmed::Do(Task::Rebase(RebaseOp::CherryPick(
                self.copied.hashes.iter().rev().cloned().collect(),
            ))),
        );
    }

    /// lazygit's revert of the selected commits, once confirmed, stashing the changes in the
    /// working tree around it.
    pub(super) fn revert_commits(&mut self) -> Vec<Effect> {
        let range = self.commits.listed.list.selected_range();
        if let Some(refused) = self.commit_rules().revert(&range) {
            return self.refuse(refused);
        }
        let Some(commits) = self.commits.listed.items.get(range) else {
            return vec![];
        };
        let prompt = match commits {
            [commit] => format!(
                "Are you sure you want to revert {}?",
                short_hash(&commit.hash)
            ),
            _ => "Are you sure you want to revert the selected commits?".to_owned(),
        };
        let hashes = commits.iter().map(|commit| commit.hash.clone()).collect();
        self.confirm(
            "Revert commit",
            prompt,
            Confirmed::Do(Task::Rebase(RebaseOp::Revert(hashes))),
        );
        vec![]
    }

    /// lazygit's amend attribute menu for the selected commits: resetting or setting their
    /// author, or adding a co-author, `HEAD` alone by amending it, the rest by a rebase that stops
    /// at each in turn, as its `GenericAmend`.
    pub(super) fn amend_attribute(&mut self) -> Vec<Effect> {
        let range = self.commits.listed.list.selected_range();
        if let Some(refused) = self.commit_rules().amend_attribute(&range) {
            return self.refuse(refused);
        }
        let Some(commits) = self.commits.listed.items.get(range) else {
            return vec![];
        };
        let oldest_first = commits.iter().rev();
        let hashes: Vec<String> = oldest_first.map(|commit| commit.hash.clone()).collect();
        let keys = &self.config.keybinding.amend_attribute;
        let prompt = |co_author: bool| Chosen::Prompt {
            title: if co_author {
                ADD_CO_AUTHOR
            } else {
                "Set author (must look like 'Name <Email>')"
            }
            .into(),
            then: Prompted::Author {
                co_author,
                hashes: hashes.clone(),
            },
        };
        let items = [
            (
                "Reset author",
                menu_key(&keys.reset_author),
                Chosen::Do(Task::Rebase(RebaseOp::AmendAttribute {
                    hashes: hashes.clone(),
                    attribute: AuthorChange::Reset,
                })),
            ),
            ("Set author", menu_key(&keys.set_author), prompt(false)),
            ("Add co-author", menu_key(&keys.add_co_author), prompt(true)),
        ];
        self.open_menu("Amend commit attribute", items);
        vec![]
    }

    pub(super) fn stage_all_then(&mut self, commit: Commit) -> Vec<Effect> {
        self.commit_once_staged = Some(commit);
        self.send_change(Change::StageAll)
    }

    /// Commits as `commit` says, as lazygit's `WithEnsureCommittableFiles` does: with nothing
    /// staged, it stages everything first, asking unless `gui.skipNoStagedFilesWarning`.
    pub(super) fn commit(&mut self, commit: Commit) -> Vec<Effect> {
        let files = self.files.tree.files();
        if files.is_empty() {
            return self.refuse("No files staged");
        }
        if files.iter().any(File::has_staged_changes) {
            return self.start_commit(commit);
        }
        if self.config.gui.skip_no_staged_files_warning {
            return self.stage_all_then(commit);
        }
        self.confirm(
            "No files staged",
            "You have not staged any files. Commit all files?",
            Confirmed::StageAllThen(commit),
        );
        vec![]
    }

    /// Commits the staged changes as `commit` says.
    fn start_commit(&mut self, commit: Commit) -> Vec<Effect> {
        match commit {
            Commit::Message { skip_hooks } => {
                let (summary, description) = match &self.preserved_message {
                    (summary, description) if !summary.is_empty() || !description.is_empty() => {
                        (summary.clone(), description.clone())
                    }
                    _ if skip_hooks => (self.config.git.skip_hook_prefix.clone(), String::new()),
                    _ => (String::new(), String::new()),
                };
                self.open(Popup::CommitMessage(CommitMessage::new(
                    &summary,
                    &description,
                    Purpose::Commit { skip_hooks },
                )));
                vec![]
            }
            Commit::Amend => self.send_change(Change::Commit(CommitOp::Amend)),
            Commit::InEditor => {
                // What is written in the editor can't be told apart from what was preserved.
                self.preserved_message = (String::new(), String::new());
                self.send_change(Change::Commit(CommitOp::InEditor {
                    message: None,
                    skip_hooks: false,
                }))
            }
            Commit::AmendTo(hash) => self.start_rebase(RebaseOp::AmendTo(hash)),
            Commit::Fixup(hash) => self.start_rebase(RebaseOp::CreateFixup(hash)),
            Commit::AmendOf(hash) => {
                vec![self.load_message(hash, MessageFor::Amend { with_changes: true })]
            }
        }
    }

    /// Reads the rest of the commits that `view` lists, if there may be more, once `row` is near
    /// the last one read, as lazygit does.
    pub(super) fn load_all_commits(&mut self, view: View, row: usize) -> Option<Effect> {
        let commits = match view {
            View::Commits => &mut self.commits,
            View::BranchCommits => &mut self.branch_commits.as_mut()?.commits,
            _ => return None,
        };
        let len = commits.listed.len();
        let near_end = |limit: &mut usize| len >= *limit && row + LOAD_ALL_COMMITS_MARGIN > *limit;
        commits.limit.take_if(near_end)?;
        commits.listed.start_reading();
        match view {
            View::Commits if self.filtering.is_some() => self.load_all_filtered(),
            View::Commits => Some(Effect::Core(Command::LoadAllCommits)),
            _ => self.branch_commits.as_ref().map(BranchCommits::reload),
        }
    }

    /// Those of `commits` that are the head of a branch of the stack below `branch`.
    pub(super) fn stack_branch_heads_in(
        &self,
        commits: &[GitCommit],
        branch: Option<&str>,
    ) -> HashSet<String> {
        poorgit_git::stack_branch_heads(
            commits,
            &self.branches.items,
            branch,
            &self.config.git.main_branches,
            self.updates_refs,
        )
    }

    /// Starts dragging the selected commits from the pressed `row`, as the fork's
    /// `handleCommitDragPress`: only on the selection of the focused commits, and only of commits
    /// that can move, so that any other press is a click.
    pub(super) fn start_commit_drag(&mut self, row: usize) -> bool {
        let range = self.commits.listed.list.selected_range();
        let (start, end) = (*range.start(), *range.end());
        let Some(commits) = self.commits.listed.items.get(range.clone()) else {
            return false;
        };
        let movable = if self.operation.is_some() {
            self.commit_rules().move_commits(&range).is_none()
        } else {
            commits.iter().all(|commit| !commit.hash.is_empty())
        };
        if self.focused != Panel::Commits
            || self.main_focused
            || self.filtering.is_some()
            || self.view(Panel::Commits) != View::Commits
            || !range.contains(&row)
            || !movable
        {
            return false;
        }
        let (min, max) = self.drag_bounds(start, end);
        self.commit_drag = Some(CommitDrag {
            pressed: row,
            start,
            end,
            dragged: commits.iter().map(DraggedCommit::of).collect(),
            min,
            max,
            destination: None,
            moved: false,
            left_pressed_row: false,
            autoscroll: Autoscroll::default(),
        });
        true
    }

    /// The highest and lowest places the commits from `start` to `end` can be dropped: anywhere,
    /// or mid-rebase among the todos around them, as the fork's `commitDragInsertionBounds`.
    fn drag_bounds(&self, start: usize, end: usize) -> (Destination, Destination) {
        let items = &self.commits.listed.items;
        let at = |index| Destination {
            index,
            refs_above: 0,
        };
        if self.operation.is_none() {
            return (at(0), at(items.len()));
        }
        let movable = |index: &usize| rules::is_movable_todo(&items[*index]);
        let min = (0..start).rev().take_while(movable).last().unwrap_or(start);
        let max = (end + 1..items.len())
            .take_while(movable)
            .last()
            .map_or(end + 1, |last| last + 1);
        (at(min), at(max))
    }

    /// The rows of the commits `panel` lists while there are others among them, which there are
    /// while commits are dragged, and in a divergence.
    pub fn commit_rows(&self, panel: Panel) -> Option<Vec<CommitRow>> {
        match self.view(panel) {
            View::Commits => self
                .commit_drag
                .as_ref()
                .map(|drag| self.rows_while_dragging(drag)),
            View::BranchCommits => {
                let branch_commits = self.branch_commits.as_ref()?;
                let local_from = branch_commits.local_from?;
                let mut rows: Vec<CommitRow> = (0..branch_commits.commits.listed.items.len())
                    .map(CommitRow::Commit)
                    .collect();
                let headings = [(local_from, "Local"), (0, "Remote")];
                for (index, name) in headings {
                    rows.insert(index, CommitRow::Heading { index, name });
                }
                Some(rows)
            }
            _ => None,
        }
    }

    /// The commits, and once the pointer has left the row pressed, a row above each commit for
    /// each of the stack's branches at it, to drop between, with the row the commits would be
    /// dropped at, as the fork's `updateRefRows` and `addCommitDropIndicator`.
    fn rows_while_dragging(&self, drag: &CommitDrag) -> Vec<CommitRow> {
        let stack = if drag.left_pressed_row {
            self.update_ref_branches()
        } else {
            Vec::new()
        };
        let len = self.commits.listed.items.len();
        let mut rows = Vec::new();
        for index in 0..=len {
            let branches = refs_at(&stack, index).len();
            for row in 0..=branches {
                if drag.destination
                    == Some(Destination {
                        index,
                        refs_above: row,
                    })
                {
                    rows.push(CommitRow::Drop(index));
                }
                if row < branches {
                    rows.push(CommitRow::Branch { index, row });
                }
            }
            if index < len {
                rows.push(CommitRow::Commit(index));
            }
        }
        rows
    }

    /// Where the commits of `drag` go if dropped with the pointer `pointer` rows below the
    /// commits panel's top, as the fork's `commitDragDestination`: above the row pointed at if
    /// it is above them, below it if below, `None` where they would stay where they are.
    fn drag_destination(&self, drag: &CommitDrag, pointer: isize) -> Option<Destination> {
        let stack = self.update_ref_branches();
        let rows = self.rows_while_dragging(drag);
        let first = first_row_shown(&rows, self.commits.listed.list.offset);
        let row = usize::try_from(isize::try_from(first).unwrap_or(isize::MAX) + pointer).ok();
        // A drop row counts as the row below it.
        let pointed = row.map(|row| {
            rows.get(row..)
                .unwrap_or_default()
                .iter()
                .find_map(|row| match *row {
                    CommitRow::Commit(index) => Some((index, None)),
                    CommitRow::Branch { index, row } => Some((index, Some(row))),
                    CommitRow::Drop(_) | CommitRow::Heading { .. } => None,
                })
        });
        let destination = match pointed {
            None => drag.min,
            Some(None) => drag.max,
            Some(Some((index, branch)))
                if index < drag.start || (index == drag.start && branch.is_some()) =>
            {
                match branch {
                    Some(row) => Destination {
                        index,
                        refs_above: row,
                    },
                    None => Destination::below_refs(&stack, index),
                }
            }
            Some(Some((index, branch))) if index > drag.end => match branch {
                Some(row) => Destination {
                    index,
                    refs_above: row + 1,
                },
                None => Destination {
                    index: index + 1,
                    refs_above: 0,
                },
            },
            Some(Some(_)) => return None,
        };
        let destination = if destination.is_above(drag.min) {
            drag.min
        } else if drag.max.is_above(destination) {
            drag.max
        } else {
            destination
        };
        (!destination.leaves_in_place(&stack, drag.start, drag.end)).then_some(destination)
    }

    /// Follows the pointer with the dragged commits, as the fork's `handleCommitDrag`, scrolling
    /// once it is held at the panel's edge.
    pub(super) fn drag_commits(&mut self, position: Position) -> Vec<Effect> {
        let Some(mut drag) = self.commit_drag.take() else {
            return vec![];
        };
        let inner = layout::inner(self.areas().panel(Panel::Commits));
        let pointer = isize::from(i16::try_from(position.y).unwrap_or(i16::MAX))
            - isize::from(i16::try_from(inner.y).unwrap_or(i16::MAX));
        let pressed = isize::try_from(drag.pressed).unwrap_or(isize::MAX)
            - isize::try_from(self.commits.listed.list.offset).unwrap_or(0);
        drag.moved = true;
        drag.left_pressed_row |= pointer != pressed;
        drag.destination = self.drag_destination(&drag, pointer);
        let edges = (drag.min, drag.max, drag.destination);
        let tick = drag
            .autoscroll
            .update(pointer, usize::from(inner.height), |direction| {
                can_scroll_drag(edges, direction)
            });
        self.commit_drag = Some(drag);
        tick.map(Effect::Autoscroll).into_iter().collect()
    }

    /// Scrolls the commits panel a row for the drag's autoscroll tick `generation`, as the fork's
    /// `handleCommitDragAutoscroll`, until there is nowhere further to drop them that way.
    pub(super) fn autoscroll_drag(&mut self, generation: u64) -> Vec<Effect> {
        let Some(mut drag) = self.commit_drag.take() else {
            return vec![];
        };
        let mut effects = Vec::new();
        if let Some(direction) = drag.autoscroll.direction(generation) {
            let (len, height) = (
                self.commits.listed.items.len(),
                self.panel_height(Panel::Commits),
            );
            let before = self.commits.listed.list.offset;
            if drag.can_scroll(direction) {
                self.commits.listed.list.scroll(direction, len, height);
            }
            if self.commits.listed.list.offset == before {
                drag.autoscroll.cancel();
            } else {
                drag.destination = self.drag_destination(&drag, drag.autoscroll.pointer());
                if drag.can_scroll(direction) {
                    effects.push(Effect::Autoscroll(drag.autoscroll.next()));
                } else {
                    drag.autoscroll.cancel();
                }
            }
        }
        self.commit_drag = Some(drag);
        effects
    }

    /// Moves the dragged commits where they are dropped, as the fork's
    /// `handleCommitDragRelease`, finding them again in case a refresh moved them; released
    /// without moving, the commit pressed is selected, as a click would.
    pub(super) fn drop_commits(&mut self) -> Vec<Effect> {
        let Some(drag) = self.commit_drag.take() else {
            return vec![];
        };
        let (len, height) = (
            self.commits.listed.items.len(),
            self.panel_height(Panel::Commits),
        );
        if !drag.moved {
            let list = &mut self.commits.listed.list;
            list.select_only(drag.pressed, len, height);
            return self.show_selected_diff();
        }
        let Some(destination) = drag.destination else {
            return vec![];
        };
        // Where they are found only once, together, as they were dragged; else nothing is guessed.
        let mut found = (0..len).filter(|&start| {
            self.commits
                .listed
                .items
                .get(start..start + drag.dragged.len())
                .is_some_and(|commits| {
                    commits
                        .iter()
                        .zip(&drag.dragged)
                        .all(|(commit, dragged)| DraggedCommit::of(commit) == *dragged)
                })
        });
        let (Some(start), None) = (found.next(), found.next()) else {
            return vec![];
        };
        let end = start + drag.dragged.len() - 1;
        let moved = isize::try_from(start).unwrap_or(isize::MAX)
            - isize::try_from(drag.start).unwrap_or(isize::MAX);
        if moved != 0 {
            self.commits.listed.list.shift(moved, len, height);
        }
        let destination = Destination {
            index: destination.index.saturating_add_signed(moved),
            ..destination
        };
        let stack = self.update_ref_branches();
        self.move_commits_to(&(start..=end), destination, &stack)
    }

    /// Renders the selected commit's stat and patch in the main pane, or the diff of the
    /// selected one of its files.
    pub(super) fn show_selected_commit(&mut self) -> Vec<Effect> {
        let renderer = self.rendering_renderer();
        let shown = match (self.view(self.focused), &self.commit_files) {
            (View::Reflog, _) => self.reflog.selected().map(|entry| {
                let source = Source::Commit(entry.hash.clone());
                (BString::default(), Vec::new(), source)
            }),
            (View::CommitFiles, Some(commit_files)) => commit_files
                .files
                .rows()
                .get(commit_files.list.selected)
                .map(|row| {
                    (
                        row.node.path().to_owned(),
                        commit_files.files.diff_paths(row.node),
                        commit_files.source(),
                    )
                }),
            (View::BranchCommits, _) => self.branch_commits.as_ref().and_then(|branch_commits| {
                commit_range(&branch_commits.commits.listed)
                    .filter(|_| !branch_commits.selects_both_sides())
                    .or_else(|| {
                        let commit = branch_commits.commits.listed.selected()?;
                        Some(Source::Commit(commit.hash.clone()))
                    })
                    .map(|source| {
                        let paths = self.filtered_paths(&branch_commits.commits);
                        (BString::default(), paths, source)
                    })
            }),
            _ => self
                .selected_commit_range()
                .or_else(|| {
                    self.selected_commit()
                        .map(|commit| Source::Commit(commit.hash.clone()))
                })
                .map(|source| {
                    let paths = self.filtered_paths(&self.commits);
                    (BString::default(), paths, source)
                }),
        };
        self.show_in_main(shown, renderer)
    }

    fn selected_commit_range(&self) -> Option<Source> {
        commit_range(&self.commits.listed)
    }

    /// How the commits panel draws its lines.
    pub fn commit_line_options(&self) -> commits::LineOptions<'_> {
        commits::LineOptions {
            copied: self.copied.shown(),
            marked_base: self
                .marked_base
                .as_ref()
                .and_then(|hash| self.position_of(hash)),
            local_from: None,
            theme: &self.theme,
            background: self.background,
            parse_emoji: self.config.git.parse_emoji,
            hash_length: self.config.gui.commit_hash_length,
            icons: self.icons(),
            bisect: self.bisect.as_ref(),
            shows_graph: match self.config.git.log.show_graph {
                _ if self.filtering.is_some() => false,
                ShowGraph::Always => true,
                ShowGraph::Never => false,
                ShowGraph::WhenMaximised => self.screen_mode != ScreenMode::Normal,
            },
            graph_symbols: self.graph_symbols,
        }
    }

    /// The selected commit, unless it is an update-ref or exec todo, which has none.
    pub(super) fn selected_commit(&self) -> Option<&GitCommit> {
        self.commits
            .listed
            .selected()
            .filter(|commit| !commit.hash.is_empty())
    }

    /// The hash of the commit, reflog entry or stash entry `view` has selected, whose files it
    /// can open.
    pub(super) fn selected_hash(&self, view: View) -> Option<&str> {
        let hash = match view {
            View::Commits => &self.selected_commit()?.hash,
            View::BranchCommits => {
                &self
                    .branch_commits
                    .as_ref()?
                    .commits
                    .listed
                    .selected()?
                    .hash
            }
            View::Reflog => &self.reflog.selected()?.hash,
            View::Stash => &self.stash.selected()?.0.hash,
            _ => return None,
        };
        Some(hash)
    }

    /// The hash and subject of the commit that `view` has selected, or the message of a reflog
    /// entry.
    pub(super) fn selected_commit_name(&self, view: View) -> Option<(&str, &str)> {
        let hash = self.selected_hash(view)?;
        let subject = match view {
            View::Commits => &self.selected_commit()?.subject,
            View::BranchCommits => {
                &(self.branch_commits.as_ref()?.commits.listed.selected()?).subject
            }
            View::Reflog => &self.reflog.selected()?.message,
            _ => return None,
        };
        Some((hash, subject))
    }

    pub(super) fn amend_last_commit(&mut self) -> Vec<Effect> {
        self.amend(
            Commit::Amend,
            "Amend last commit",
            "Are you sure you want to amend last commit? Afterwards, you can \
             change the commit message from the commits panel.",
        )
    }

    pub(super) fn amend_to(&mut self) -> Vec<Effect> {
        let Some(commit) = self.selected_commit() else {
            return vec![];
        };
        self.amend(
            Commit::AmendTo(commit.hash.clone()),
            "Amend commit",
            "Are you sure you want to amend this commit with your staged files?",
        )
    }

    /// Amends as `amend` says, once confirmed unless `gui.skipAmendWarning` is set.
    fn amend(&mut self, amend: Commit, title: &str, prompt: &str) -> Vec<Effect> {
        if self.config.gui.skip_amend_warning {
            return self.commit(amend);
        }
        self.confirm(title, prompt, Confirmed::Do(Task::Commit(amend)));
        vec![]
    }

    pub(super) fn open_rebase_options(&mut self) -> Vec<Effect> {
        let Some(operation) = self.operation else {
            return self.refuse("You are currently neither rebasing nor merging");
        };
        let steps = [
            ("continue", 'c', OperationStep::Continue),
            ("abort", 'a', OperationStep::Abort),
            ("skip", 's', OperationStep::Skip),
        ];
        let items = steps
            .into_iter()
            .filter(|&(_, _, step)| step != OperationStep::Skip || operation.can_skip())
            .map(|(label, key, step)| (label, Some(key), Chosen::Step(operation, step)));
        let (title, _) = options_titles(operation);
        self.open_menu(title, items);
        vec![]
    }

    /// As lazygit, marking it again unmarks it.
    pub(super) fn mark_rebase_base(&mut self) {
        let selected = self.selected_commit().map(|commit| commit.hash.clone());
        self.marked_base = selected.filter(|hash| self.marked_base.as_ref() != Some(hash));
    }

    pub(super) fn staged_all(&mut self, result: Result<(), String>) -> Vec<Effect> {
        match result {
            Ok(()) => match self.commit_once_staged.take() {
                Some(then) => self.start_commit(then),
                // Asked for twice, and the first has started the commit.
                None => vec![],
            },
            Err(error) => {
                self.notice = Some(error);
                vec![]
            }
        }
    }

    /// Shows the branch's commits in their panel and focuses it, changing the selection as
    /// `focus_side_panel_at` does.
    pub(super) fn focus_commits(
        &mut self,
        change: impl FnOnce(&mut ListState, usize, usize),
    ) -> Vec<Effect> {
        self.commits_tab = CommitsTab::Commits;
        if self.commit_files_in(Panel::Commits) {
            self.commit_files = None;
        }
        self.focus_side_panel_at(Panel::Commits, change)
    }

    /// lazygit's `HandleFindBaseCommitForFixupPress`, once the commit is found.
    pub(super) fn fixup_base_found(&mut self, found: Result<FixupBase, String>) -> Vec<Effect> {
        let FixupBase {
            hash,
            is_staged,
            has_additions,
        } = match found {
            Ok(base) => base,
            Err(error) => {
                self.alert(error);
                return vec![];
            }
        };
        if !self.is_known_commit(&hash) {
            self.alert(NOT_LISTED.into());
            return vec![];
        }
        let stage_all = !is_staged;
        if !has_additions {
            return self.select_fixup_base(&hash, stage_all);
        }
        self.open(Popup::confirm(
            FIND_FIXUP_BASE,
            "There are ranges of only added lines in the diff; be careful to check that these \
             belong in the found base commit.\n\nProceed?",
            Confirmed::SelectFixupBase { hash, stage_all },
        ));
        vec![]
    }

    pub(super) fn select_fixup_base(&mut self, hash: &str, stage_all: bool) -> Vec<Effect> {
        if !self.is_known_commit(hash) {
            return self.refuse(NOT_LISTED);
        }
        let mut effects = Vec::new();
        if self.position_of(hash).is_none() {
            effects.extend(self.stop_filtering());
        }
        let Some(position) = self.position_of(hash) else {
            return effects;
        };
        if stage_all {
            effects.extend(self.send_change(Change::StageAll));
        }
        effects.extend(self.focus_commits(|list, len, height| {
            list.select_only(position, len, height);
        }));
        effects
    }

    pub(super) fn open_commit_in_browser(&mut self) -> Vec<Effect> {
        let hash = self.selected_hash(self.view(self.focused));
        // Some todo items of a rebase have no commit.
        let Some(hash) = hash.filter(|hash| !hash.is_empty()) else {
            return vec![];
        };
        match commit_page(hash, &self.remotes.items, &self.config.services) {
            Ok(url) => vec![Effect::OpenLink(url)],
            Err(error) => self.refuse(error),
        }
    }

    /// lazygit's `handleOpenLogMenu`.
    pub(super) fn open_log_menu(&mut self) {
        let log = self.config.git.log;
        let items = [
            (
                "Toggle show whole git graph (pass the `--all` flag to `git log`)",
                None,
                Chosen::SetLog(Log {
                    show_whole_graph: !log.show_whole_graph,
                    ..log
                }),
            ),
            ("Show git graph", None, Chosen::GraphOptions),
            ("Commit sort order", None, Chosen::LogOrderOptions),
        ];
        self.open_menu(LOG_MENU, items);
    }

    pub(super) fn open_graph_menu(&mut self) {
        let log = self.config.git.log;
        let items = [
            ("always", ShowGraph::Always),
            ("never", ShowGraph::Never),
            ("when maximised", ShowGraph::WhenMaximised),
        ]
        .map(|(label, show_graph)| {
            let label = radio_label(label, show_graph == log.show_graph);
            (label, None, Chosen::SetLog(Log { show_graph, ..log }))
        });
        self.open_menu(LOG_MENU, items);
    }

    pub(super) fn open_log_order_menu(&mut self) {
        let log = self.config.git.log;
        let items = [
            ("topological (topo-order)", LogOrder::TopoOrder),
            ("date-order", LogOrder::DateOrder),
            ("author-date-order", LogOrder::AuthorDateOrder),
            ("default", LogOrder::Default),
        ]
        .map(|(label, order)| {
            let label = radio_label(label, order == log.order);
            (label, None, Chosen::SetLog(Log { order, ..log }))
        });
        self.open_menu(LOG_MENU, items);
    }

    /// Lists the commits as `log` says until poorgit quits.
    pub(super) fn set_log(&mut self, log: Log) -> Vec<Effect> {
        let before = std::mem::replace(&mut self.config.git.log, log);
        let is_read_the_same = Log {
            show_graph: before.show_graph,
            ..log
        } == before;
        if is_read_the_same {
            return vec![];
        }
        self.filter_again_after_refresh();
        let mut effects = vec![Effect::Core(Command::SetLog(log))];
        // As lazygit, or the newest commits of other branches could leave out the branch's own.
        let commits = self.all_commits_mut();
        if log.show_whole_graph && commits.limit.take().is_some() {
            commits.listed.start_reading();
            effects.push(Effect::Core(Command::LoadAllCommits));
        }
        effects
    }

    /// lazygit's `OpenCommitMenu`, over the commit message popup.
    pub(super) fn open_commit_message_menu(&mut self) {
        let Some(Popup::CommitMessage(popup)) = self.popups.shown() else {
            return;
        };
        let open_in_editor = match popup.purpose {
            Purpose::Commit { .. } | Purpose::Reword { .. } => {
                Chosen::Message(MessageAction::OpenInEditor)
            }
            Purpose::Tag { .. } | Purpose::AmendCommit { .. } | Purpose::PatchCommit { .. } => {
                Chosen::Refused("This command doesn't support switching to the editor".into())
            }
        };
        let items = [
            ("Open in editor", 'e', open_in_editor),
            (
                "Add co-author",
                'c',
                Chosen::Message(MessageAction::AddCoAuthor),
            ),
            (
                "Copy commit message to clipboard",
                'C',
                Chosen::Message(MessageAction::Copy),
            ),
            (PASTE_MESSAGE, 'V', Chosen::Message(MessageAction::Paste)),
            (
                "Clear commit message",
                'd',
                Chosen::Message(MessageAction::Clear),
            ),
        ];
        let items = menu_items(items.map(|(label, key, then)| (label, Some(key), then)));
        self.popups
            .show_over(Popup::Menu(Menu::new("Commit Menu", items)));
    }

    pub(super) fn act_on_message(&mut self, action: MessageAction) -> Vec<Effect> {
        let Some(Popup::CommitMessage(popup)) = self.popups.shown_mut() else {
            return vec![];
        };
        match action {
            MessageAction::OpenInEditor => return self.open_message_in_editor(),
            MessageAction::AddCoAuthor => {
                self.popups
                    .show_over(Popup::prompt(ADD_CO_AUTHOR, "", Prompted::CoAuthor))
            }
            MessageAction::Copy => {
                return vec![Effect::Copy {
                    text: popup.whole_message(),
                    what: "Commit message".into(),
                }];
            }
            MessageAction::Paste => return vec![Effect::ReadClipboard],
            MessageAction::Clear => popup.clear(),
        }
        vec![]
    }

    /// Goes on in git's editor with the message typed into the commit message popup.
    fn open_message_in_editor(&mut self) -> Vec<Effect> {
        let Some(Popup::CommitMessage(popup)) = self.popups.close() else {
            return vec![];
        };
        let message = Some(popup.whole_message()).filter(|message| !message.is_empty());
        if let Purpose::Reword { hash } = popup.purpose {
            return self.start_rebase(RebaseOp::RewordInEditor { hash, message });
        }
        // Kept until the commit succeeds, as when it is made from the popup.
        self.preserved_message = popup.message();
        let skip_hooks = popup.skips_hooks(&self.config.git.skip_hook_prefix);
        self.send_change(Change::Commit(CommitOp::InEditor {
            message,
            skip_hooks,
        }))
    }

    /// Pastes the text read from the clipboard over the message in the commit message popup, if
    /// that is still open, asking first if there is one.
    pub(super) fn clipboard_read(&mut self, result: Result<String, String>) {
        let text = match result {
            Ok(text) => text,
            Err(error) => {
                self.notice = Some(error);
                return;
            }
        };
        let Some(Popup::CommitMessage(popup)) = self.popups.shown() else {
            return;
        };
        let message = text.trim_matches(['\r', '\n']);
        if message.is_empty() {
            return;
        }
        if popup.whole_message().is_empty() {
            self.replace_message(message);
            return;
        }
        self.popups.show_over(Popup::confirm(
            PASTE_MESSAGE,
            "Pasting will overwrite the current commit message, continue?",
            Confirmed::ReplaceMessage(message.to_owned()),
        ));
    }

    pub(super) fn replace_message(&mut self, message: &str) {
        if let Some(Popup::CommitMessage(popup)) = self.popups.shown_mut() {
            popup.clear();
            popup.paste(message);
        }
    }

    pub(super) fn unstaged_found(
        &mut self,
        stop: Stop,
        result: Result<Vec<BString>, String>,
    ) -> Vec<Effect> {
        match result {
            Ok(stage) if stage.is_empty() => {
                return self.start_rebase(RebaseOp::StageAndContinue { stop, stage });
            }
            Ok(stage) => {
                let paths: Vec<String> = stage.iter().map(|path| format!("- {path}")).collect();
                self.open(Popup::confirm(
                    "Continue",
                    format!(
                        "These files have unstaged changes. Stage them and continue?\n\n{}",
                        wording::first_of(&paths, "\n")
                    ),
                    Confirmed::StageAndContinue { stop, stage },
                ));
            }
            Err(error) => self.notice = Some(error),
        }
        vec![]
    }

    pub(super) fn committed(&mut self, op: &CommitOp, result: Result<(), String>) {
        self.stop_status(commit_status(op).map(in_footer));
        match result {
            Ok(()) => self.preserved_message = (String::new(), String::new()),
            Err(error) => {
                self.alert(error);
            }
        }
    }

    pub(super) fn commits_keys(&self) -> Vec<ViewKey<'_>> {
        let keys = &self.config.keybinding;
        let universal = &keys.universal;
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
            (&keys.commits.checkout_commit, Action::CheckoutCommit, None),
            (&universal.new, Action::NewBranch, None),
            (
                &keys.branches.move_commits_to_new_branch,
                Action::MoveCommitsToNewBranch,
                None,
            ),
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
            (&universal.copy_to_clipboard, Action::CopySelected, None),
            (&universal.open_diff_tool, Action::OpenDiffTool, None),
            (
                &keys.commits.copy_commit_attribute_to_clipboard,
                Action::CopyCommitMenu,
                None,
            ),
            (
                &keys.commits.open_in_browser,
                Action::OpenCommitInBrowser,
                None,
            ),
            (&keys.commits.open_log_menu, Action::LogOptions, None),
            (
                &keys.commits.view_bisect_options,
                Action::BisectOptions,
                None,
            ),
        ];
        // As lazygit, the key picks a todo while rebasing, and pulls otherwise.
        if self.operation.is_some() {
            view_keys.push((&keys.commits.pick_commit, Action::PickCommit, None));
        }
        view_keys
    }

    pub(super) fn reflog_keys(&self) -> Vec<ViewKey<'_>> {
        let keys = &self.config.keybinding;
        let universal = &keys.universal;
        vec![
            (
                &keys.commits.checkout_commit,
                Action::CheckoutCommit,
                Some("Checkout"),
            ),
            (&universal.new, Action::NewBranch, None),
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
            (&universal.copy_to_clipboard, Action::CopySelected, None),
            (&universal.open_diff_tool, Action::OpenDiffTool, None),
            (
                &keys.commits.copy_commit_attribute_to_clipboard,
                Action::CopyCommitMenu,
                None,
            ),
            (
                &keys.commits.open_in_browser,
                Action::OpenCommitInBrowser,
                None,
            ),
            (
                &keys.commits.view_bisect_options,
                Action::BisectOptions,
                None,
            ),
        ]
    }
}

/// The summary and the description of a commit's `message`.
pub(super) fn split_message(message: &str) -> (&str, &str) {
    message
        .split_once('\n')
        .map_or((message, ""), |(summary, rest)| {
            (summary, rest.trim_start_matches('\n'))
        })
}

/// Asks whether to continue a rebase that goes on without `merge`, aborted in it.
pub(super) fn without_merge_prompt(merge: &str) -> String {
    format!(
        "The merge \"{merge}\" was aborted. Continuing the rebase leaves it out, along with the \
         commits it merged. Continue anyway?"
    )
}

/// The range of `commits` selected, as lazygit's `GetSelectedRefRangeForDiffFiles`: none for
/// one commit, nor where either end is a todo.
pub(super) fn commit_range(commits: &Listed<GitCommit>) -> Option<Source> {
    if !commits.list.selects_several() {
        return None;
    }
    let range = commits.list.selected_range();
    let last = commits.items.get(*range.start())?;
    let first = commits.items.get(*range.end())?;
    if first.is_todo() || last.is_todo() {
        return None;
    }
    Some(Source::CommitRange {
        first: first.hash.clone(),
        parent: first.parents.first().cloned(),
        last: last.hash.clone(),
    })
}

/// The command `action` gives a commit's todo.
pub(super) fn rebase_command(action: Action) -> TodoCommand {
    match action {
        Action::SquashDown => TodoCommand::Squash,
        Action::Fixup => TodoCommand::Fixup,
        Action::EditCommit => TodoCommand::Edit,
        Action::DropCommit => TodoCommand::Drop,
        _ => TodoCommand::Pick,
    }
}

/// The menu key `binding` gives, the first of its keys if that is a character.
pub(super) fn menu_key(binding: &Keybinding) -> Option<char> {
    binding.first().and_then(|key| match key.code {
        KeyCode::Char(char) if !key.ctrl && !key.alt && !key.meta => Some(char),
        _ => None,
    })
}

pub(super) fn is_conflicts_menu(popup: &Popup) -> bool {
    matches!(popup, Popup::Menu(menu) if menu.title == CONFLICTS)
}

/// Whether scrolling `direction`, up if negative, could find somewhere further to drop dragged
/// commits, as far as `min` and `max` and they are at `destination`.
fn can_scroll_drag(
    (min, max, destination): (Destination, Destination, Option<Destination>),
    direction: isize,
) -> bool {
    let edge = if direction < 0 { min } else { max };
    destination != Some(edge)
}

#[cfg(test)]
mod tests {
    use poorgit_core::{AfterSquashMerge, AmendContent};
    use pretty_assertions::assert_eq;

    use super::*;
    use poorgit_core::{BranchOp, CheckoutOp, DiscardOp, Event, MergePlan, Snapshot, SyncOp};
    use poorgit_diff::CustomPatch;
    use poorgit_git::{
        Branch, CommitStatus, DiffSide, Discards, FastForwardPreference, Head, MergeVariant,
        MoveTo, Operation, Remote, Reset, TodoTarget, UpstreamStatus,
    };

    use crate::Config;
    use crate::app::tests::{
        above, answer, app_with, app_with_branches, app_with_commits, app_with_reflog_and_tags,
        app_with_worktrees, below, branch, branch_not_found, changes, commit_effect,
        commit_file_render, commit_files_app, commit_popup, commit_render, commits_panel,
        configured_app, confirm_title, conflicts, diff_app, diff_request, discard, edit, empty_app,
        empty_snapshot, file, files_read, git_commit, key, key_with_heads, labels_shown,
        menu_labels, merge_planned, merging_app, message_read, mouse, patched_app, queue_changed,
        rebase_effect, rebasing, rebasing_app, refresh_commits, refresh_during, rendered, renders,
        rows, screen, shown_status, stopped_at, type_text, without_heads,
    };
    use crate::app::{AMENDING, FilesTab, Message, Mouse};
    use crate::keybindings::Key;
    use crate::pane::PaneId;
    use crate::status::Item;
    use crate::task::{Going, OpenOn, Opening};

    #[test]
    fn commits_a_description_typed_after_toggling_focus() {
        let (mut app, _) = app_with(vec![file(b"M ", "a")]);
        key(&mut app, "c");
        type_text(&mut app, "summary");
        key(&mut app, "<tab>");
        type_text(&mut app, "line one");
        key(&mut app, "<enter>");
        type_text(&mut app, "line two");
        assert_eq!(
            key(&mut app, "<c-s>"),
            [commit_effect("summary", "line one\nline two", false)]
        );
    }

    #[test]
    fn needs_a_summary_to_commit() {
        let (mut app, _) = app_with(vec![file(b"M ", "a")]);
        key(&mut app, "c");
        type_text(&mut app, "  ");
        assert_eq!(key(&mut app, "<enter>"), []);
        assert_eq!(
            app.notice.as_deref(),
            Some("You cannot commit without a commit message")
        );
        assert!(commit_popup(&app).is_some());
    }

    #[test]
    fn skips_hooks_when_asked_to_or_by_the_summarys_prefix() {
        let (mut app, _) = app_with(vec![file(b"M ", "a")]);
        key(&mut app, "w");
        assert_eq!(
            commit_popup(&app).map(|popup| popup.summary.text()),
            Some("WIP"),
            "starts with git.skipHookPrefix"
        );
        type_text(&mut app, " try");
        assert_eq!(
            key(&mut app, "<enter>"),
            [commit_effect("WIP try", "", true)]
        );
        app.update(Message::Core(Event::Committed {
            op: CommitOp::Commit {
                summary: String::new(),
                description: String::new(),
                skip_hooks: false,
            },
            result: Ok(()),
        }));
        key(&mut app, "c");
        type_text(&mut app, "WIP again");
        assert_eq!(
            key(&mut app, "<enter>"),
            [commit_effect("WIP again", "", true)]
        );
    }

    fn typed_message(app: &App) -> Option<(String, String)> {
        commit_popup(app).map(CommitMessage::message)
    }

    #[test]
    fn goes_back_to_the_commit_message_from_its_menu() {
        let (mut app, _) = app_with(vec![file(b"M ", "a")]);
        key(&mut app, "c");
        type_text(&mut app, "Fix it");
        key(&mut app, "<ctrl+o>");
        assert_eq!(
            labels_shown(&app),
            [
                "Open in editor",
                "Add co-author",
                "Copy commit message to clipboard",
                "Paste commit message from clipboard",
                "Clear commit message",
            ]
        );
        key(&mut app, "<esc>");
        let typed = |description: &str| Some(("Fix it".to_owned(), description.to_owned()));
        assert_eq!(typed_message(&app), typed(""));

        key(&mut app, "<ctrl+o>");
        key(&mut app, "c");
        key(&mut app, "<esc>");
        assert_eq!(typed_message(&app), typed(""));

        for author in ["Ada <ada@example.com>", "Bo <bo@example.com>"] {
            key(&mut app, "<ctrl+o>");
            key(&mut app, "c");
            type_text(&mut app, author);
            key(&mut app, "<enter>");
        }
        let authors = "Co-authored-by: Ada <ada@example.com>\nCo-authored-by: Bo <bo@example.com>";
        assert_eq!(typed_message(&app), typed(authors));

        key(&mut app, "<ctrl+o>");
        assert_eq!(
            key(&mut app, "C"),
            [Effect::Copy {
                text: format!("Fix it\n\n{authors}"),
                what: "Commit message".into(),
            }]
        );
        key(&mut app, "<ctrl+o>");
        key(&mut app, "d");
        assert_eq!(typed_message(&app), Some(Default::default()));
    }

    #[test]
    fn asks_before_pasting_over_a_commit_message() {
        let (mut app, _) = app_with(vec![file(b"M ", "a")]);
        key(&mut app, "c");
        let paste = |app: &mut App, text: &str| {
            key(app, "<ctrl+o>");
            assert_eq!(key(app, "V"), [Effect::ReadClipboard]);
            app.update(Message::ClipboardRead(Ok(text.into())));
        };
        paste(&mut app, "\n");
        assert_eq!(typed_message(&app), Some(Default::default()));
        paste(&mut app, "One\n\nWhy\n");
        let one = Some(("One".to_owned(), "Why".to_owned()));
        assert_eq!(typed_message(&app), one);

        paste(&mut app, "Two");
        assert_eq!(confirm_title(&app), Some(PASTE_MESSAGE));
        key(&mut app, "<esc>");
        assert_eq!(typed_message(&app), one);
        paste(&mut app, "Two");
        key(&mut app, "<enter>");
        assert_eq!(typed_message(&app), Some(("Two".into(), String::new())));

        key(&mut app, "<esc>");
        app.update(Message::ClipboardRead(Ok("late".into())));
        assert_eq!(app.popups.shown(), None);
    }

    #[test]
    fn goes_on_with_a_typed_message_in_the_editor() {
        let (mut app, _) = app_with(vec![file(b"M ", "a")]);
        key(&mut app, "w");
        type_text(&mut app, ": fix it");
        key(&mut app, "<ctrl+o>");
        let op = CommitOp::InEditor {
            message: Some("WIP: fix it".into()),
            skip_hooks: true,
        };
        assert_eq!(
            key(&mut app, "e"),
            [Effect::Core(Command::Change(Change::Commit(op.clone())))]
        );
        app.update(Message::Core(Event::Committed {
            op,
            result: Err("no message".into()),
        }));
        key(&mut app, "<esc>");
        key(&mut app, "c");
        let kept = ("WIP: fix it".into(), String::new());
        assert_eq!(typed_message(&app), Some(kept));
    }

    #[test]
    fn rewords_in_the_editor_from_a_typed_message() {
        let mut app = commits_panel(2);
        key(&mut app, "r");
        message_read(&mut app, "c0", "Old\n\nbody\n");
        key(&mut app, "<ctrl+o>");
        let op = RebaseOp::RewordInEditor {
            hash: "c0".into(),
            message: Some("Old\n\nbody".into()),
        };
        assert_eq!(key(&mut app, "e"), rebase_effect(op.clone()));
        app.update(Message::Core(Event::Rebased {
            op,
            result: Err(RebaseFailure::Failed("no message".into())),
        }));
        key(&mut app, "<esc>");
        assert_eq!(typed_message(&app), Some(("Old".into(), "body".into())));

        key(&mut app, "<esc>");
        key(&mut app, "T");
        key(&mut app, "<ctrl+o>");
        key(&mut app, "e");
        assert_eq!(
            app.notice.as_deref(),
            Some("This command doesn't support switching to the editor")
        );
        assert!(commit_popup(&app).is_some(), "the tag's");
    }

    #[test]
    fn selects_the_commit_that_the_changes_belong_to() {
        let found = |has_additions, is_staged, hash: &str| {
            Message::Core(Event::FixupBaseFound(Ok(FixupBase {
                hash: hash.into(),
                is_staged,
                has_additions,
            })))
        };
        let stages =
            |effects: &[Effect]| effects.contains(&Effect::Core(Command::Change(Change::StageAll)));
        let mut app = commits_panel(3);
        key(&mut app, "]");
        key(&mut app, "2");
        assert_eq!(
            key(&mut app, "<ctrl+f>"),
            [Effect::Core(Command::FindFixupBase)]
        );
        let effects = app.update(found(false, true, "c1"));
        assert!(!stages(&effects));
        assert_eq!(app.view(app.focused), View::Commits);
        assert_eq!(app.commits.listed.list.selected, 1);

        key(&mut app, "2");
        app.update(found(true, false, "c2"));
        assert_eq!(confirm_title(&app), Some(FIND_FIXUP_BASE));
        assert_eq!(app.focused, Panel::Files);
        app.popups.read_all();
        assert!(stages(&key(&mut app, "<enter>")));
        assert_eq!(app.focused, Panel::Commits);
        assert_eq!(app.commits.listed.list.selected, 2);

        app.update(found(false, false, "older"));
        assert!(matches!(
            app.popups.shown(),
            Some(Popup::Alert { message, .. }) if message == NOT_LISTED
        ));
    }

    #[test]
    fn opens_a_commit_in_the_browser() {
        let mut app = commits_panel(2);
        assert_eq!(key(&mut app, "o"), []);
        assert_eq!(
            app.notice.as_deref(),
            Some("A remote named 'origin' does not exist")
        );
        app.remotes.items = vec![Remote {
            name: "origin".into(),
            url: "git@github.com:me/repo.git".into(),
            branches: Vec::new(),
        }];
        assert_eq!(
            key(&mut app, "o"),
            [Effect::OpenLink(
                "https://github.com/me/repo/commit/c0".into()
            )]
        );
    }

    #[test]
    fn changes_how_commits_are_listed() {
        let mut app = commits_panel(2);
        // The items have no keys of their own.
        let pick = |app: &mut App, keys: &[&str]| {
            key(app, "<ctrl+l>");
            for label in keys {
                key(app, label);
            }
            key(app, "<enter>")
        };
        let log = Log {
            order: LogOrder::DateOrder,
            ..Log::default()
        };
        assert_eq!(
            pick(&mut app, &["j", "j", "<enter>", "j"]),
            [Effect::Core(Command::SetLog(log))]
        );
        pick(&mut app, &["j", "j"]);
        assert_eq!(
            labels_shown(&app),
            [
                "( ) topological (topo-order)",
                "(•) date-order",
                "( ) author-date-order",
                "( ) default",
            ]
        );
        key(&mut app, "<esc>");

        assert!(app.commit_line_options().shows_graph);
        assert_eq!(
            pick(&mut app, &["j", "<enter>", "j", "j"]),
            [],
            "only drawn differently"
        );
        assert!(!app.commit_line_options().shows_graph);
        app.screen_mode = ScreenMode::Half;
        assert!(app.commit_line_options().shows_graph);

        app.commits.limit = Some(300);
        let log = Log {
            show_whole_graph: true,
            show_graph: ShowGraph::WhenMaximised,
            ..log
        };
        assert_eq!(
            pick(&mut app, &[]),
            [
                Effect::Core(Command::SetLog(log)),
                Effect::Core(Command::LoadAllCommits)
            ]
        );
    }

    #[test]
    fn preserves_a_message_closed_without_committing() {
        let (mut app, _) = app_with(vec![file(b"M ", "a")]);
        key(&mut app, "c");
        type_text(&mut app, "kept");
        key(&mut app, "<esc>");
        assert_eq!(app.popups.shown(), None);
        key(&mut app, "w");
        assert_eq!(
            commit_popup(&app).map(|popup| popup.summary.text()),
            Some("kept"),
            "the preserved message rather than the prefix"
        );
        key(&mut app, "<enter>");
        app.update(Message::Core(Event::Committed {
            op: CommitOp::Commit {
                summary: String::new(),
                description: String::new(),
                skip_hooks: false,
            },
            result: Err("hook failed".into()),
        }));
        assert_eq!(
            app.popups.shown(),
            Some(&Popup::Alert {
                title: "Error".into(),
                message: "hook failed".into(),
                offset: 0
            })
        );
        key(&mut app, "<esc>");
        key(&mut app, "c");
        assert_eq!(
            commit_popup(&app).map(|popup| popup.summary.text()),
            Some("kept"),
            "a failed commit's message stays"
        );
    }

    #[test]
    fn pastes_a_message_into_the_summary_and_description() {
        let (mut app, _) = app_with(vec![file(b"M ", "a")]);
        key(&mut app, "c");
        app.update(Message::Paste("subject\n\nbody".into()));
        assert_eq!(
            commit_popup(&app).map(CommitMessage::message),
            Some(("subject".into(), "body".into()))
        );
    }

    #[test]
    fn offers_to_stage_everything_when_nothing_is_staged() {
        let (mut app, _) = app_with(vec![file(b" M", "a")]);
        key(&mut app, "c");
        assert!(matches!(app.popups.shown(), Some(Popup::Confirm { .. })));
        assert_eq!(
            key(&mut app, "<enter>"),
            [Effect::Core(Command::Change(Change::StageAll))]
        );
        assert_eq!(app.update(Message::Core(Event::StagedAll(Ok(())))), []);
        assert!(commit_popup(&app).is_some());
        assert_eq!(
            app.update(Message::Core(Event::StagedAll(Ok(())))),
            [],
            "asked for twice, the commit is started once"
        );

        let (mut app, _) = app_with(vec![file(b" M", "a")]);
        key(&mut app, "c");
        key(&mut app, "<esc>");
        assert_eq!(app.popups.shown(), None, "cancelled");

        let mut app = diff_app(|config| config.gui.skip_no_staged_files_warning = true);
        app.update(Message::Core(Event::Refreshed(Ok(Box::new(
            empty_snapshot(vec![file(b" M", "a")]),
        )))));
        app.update(Message::Key(
            Key::parse("<esc>").unwrap_or_else(|| panic!()),
        ));
        assert_eq!(
            key(&mut app, "C"),
            [Effect::Core(Command::Change(Change::StageAll))],
            "without asking"
        );
        assert_eq!(app.commit_once_staged, Some(Commit::InEditor));
    }

    #[test]
    fn answers_the_question_that_a_popup_asks() {
        let mut app = app_with_branches();
        assert_eq!(app.update(branch_not_found()), [Effect::GiveTimeToRead(1)]);
        app.update(Message::PopupRead(1));
        assert_eq!(key(&mut app, "x"), [], "still asked");
        let base = app.branches.selected().and_then(Branch::revision);
        let create = Change::Branch(BranchOp::Checkout(CheckoutOp::Create {
            name: "new".into(),
            base,
        }));
        assert_eq!(key(&mut app, "<enter>"), [answer(Some(create))]);
        assert_eq!(key(&mut app, "<esc>"), [], "answered once");
    }

    #[test]
    fn asks_before_amending() {
        let (mut app, _) = app_with(vec![file(b"M ", "a")]);
        assert_eq!(key(&mut app, "A"), []);
        assert!(matches!(
            app.popups.shown(),
            Some(Popup::Confirm { title, .. }) if title == "Amend last commit"
        ));
        assert_eq!(
            key(&mut app, "<enter>"),
            [Effect::Core(Command::Change(Change::Commit(
                CommitOp::Amend
            )))]
        );

        let mut config = Config::default();
        config.gui.skip_amend_warning = true;
        let mut app = configured_app(config);
        app.update(Message::Core(Event::Refreshed(Ok(Box::new(
            empty_snapshot(vec![file(b"M ", "a")]),
        )))));
        assert_eq!(
            key(&mut app, "A"),
            [Effect::Core(Command::Change(Change::Commit(
                CommitOp::Amend
            )))]
        );
    }

    #[test]
    fn a_commit_finishing_leaves_an_amend_under_way() {
        let (mut app, _) = app_with(vec![file(b"M ", "a")]);
        key(&mut app, "A");
        assert_eq!(
            key(&mut app, "<enter>"),
            [Effect::Core(Command::Change(Change::Commit(
                CommitOp::Amend
            )))]
        );
        key(&mut app, "c");
        type_text(&mut app, "fix");
        assert_eq!(key(&mut app, "<enter>"), [commit_effect("fix", "", false)]);
        app.update(Message::Core(Event::Committed {
            op: CommitOp::Commit {
                summary: String::new(),
                description: String::new(),
                skip_hooks: false,
            },
            result: Ok(()),
        }));
        assert_eq!(shown_status(&app).as_deref(), Some(AMENDING));
    }

    #[test]
    fn commits_from_the_diff_too() {
        let (mut app, _) = app_with(vec![file(b"M ", "a")]);
        key(&mut app, "0");
        assert!(app.main_focused);
        assert_eq!(
            key(&mut app, "C"),
            [Effect::Core(Command::Change(Change::Commit(
                CommitOp::InEditor {
                    message: None,
                    skip_hooks: false,
                }
            )))]
        );
    }

    #[test]
    fn scrolls_a_long_error_to_its_end_and_no_further() {
        let (mut app, _) = app_with(vec![file(b"M ", "a")]);
        let message: Vec<String> = (0..100).map(|line| format!("line {line}")).collect();
        app.update(Message::Core(Event::Committed {
            op: CommitOp::Commit {
                summary: String::new(),
                description: String::new(),
                skip_hooks: false,
            },
            result: Err(message.join("\n")),
        }));
        for _ in 0..200 {
            key(&mut app, "j");
        }
        let limit = message.len() - layout::popup_rows(app.body_area());
        assert!(limit > 0);
        assert!(
            matches!(app.popups.shown(), Some(Popup::Alert { offset, .. }) if *offset == limit)
        );

        // A taller popup reaches the end sooner.
        let (width, height) = (app.width, app.height + 10);
        app.update(Message::Resize { width, height });
        key(&mut app, "k");
        let above = limit - 10 - 1;
        assert!(
            matches!(app.popups.shown(), Some(Popup::Alert { offset, .. }) if *offset == above)
        );
    }

    #[test]
    fn shows_the_selected_commits_patch_alone() {
        let mut app = app_with_commits(3, Some(300));
        let effects = key(&mut app, "4");
        assert_eq!(commit_render(&effects).as_deref(), Some("c0"));
        assert!(
            effects.contains(&Effect::StopRender(PaneId::Secondary)),
            "the staged side goes"
        );
        assert!(!app.shows(PaneId::Secondary));
        assert_eq!(app.pane_title(PaneId::Main), "Patch");
        assert_eq!(commit_render(&key(&mut app, "j")).as_deref(), Some("c1"));
        assert_eq!(
            renders(&key(&mut app, "1")),
            [
                diff_request("a", DiffSide::Unstaged),
                diff_request("a", DiffSide::Staged)
            ],
            "the status panel shows the files again"
        );
    }

    #[test]
    fn leaves_a_commits_patch_shown_through_a_refresh() {
        let mut app = app_with_commits(3, Some(300));
        let effects = key(&mut app, "4");
        let request = effects
            .iter()
            .find_map(|effect| match effect {
                Effect::Render { request, .. } => Some(request.clone()),
                _ => None,
            })
            .expect("the commit's patch renders");
        rendered(&mut app, &request, 0, rows(3, "patch"), true);
        let effects = app.update(Message::Core(Event::Refreshed(Ok(Box::new(Snapshot {
            commits: app.commits.listed.items.clone().into(),
            ..empty_snapshot(vec![file(b"MM", "a")])
        })))));
        assert_eq!(
            commit_render(&effects),
            None,
            "a commit's patch can't change"
        );
    }

    #[test]
    fn goes_back_to_the_files_diff_from_the_commits_panel() {
        let mut app = app_with_commits(3, Some(300));
        key(&mut app, "4");
        let effects = key(&mut app, "2");
        assert_eq!(
            renders(&effects),
            [
                diff_request("a", DiffSide::Unstaged),
                diff_request("a", DiffSide::Staged)
            ]
        );
    }

    #[test]
    fn neither_stages_nor_commits_from_a_commits_patch() {
        let mut app = app_with_commits(3, Some(300));
        key(&mut app, "4");
        key(&mut app, "0");
        assert!(app.main_focused);
        assert_eq!(key(&mut app, "<space>"), []);
        assert_eq!(key(&mut app, "c"), []);
        assert_eq!(app.popups.shown(), None);
    }

    #[test]
    fn pages_and_jumps_through_side_panels() {
        let mut app = app_with_commits(100, None);
        key(&mut app, "4");
        let selected = |app: &mut App, label: &str| {
            key(app, label);
            app.commits.listed.list.selected
        };
        let height = app.panel_height(Panel::Commits);
        assert_eq!(selected(&mut app, "."), height - 1);
        assert_eq!(selected(&mut app, ","), 0);
        assert_eq!(selected(&mut app, "<end>"), 99);
        assert_eq!(selected(&mut app, "<home>"), 0);
        key(&mut app, "v");
        key(&mut app, ">");
        assert_eq!(app.commits.listed.list.selected_range(), 0..=99);
        key(&mut app, "<");
        assert_eq!(app.commits.listed.list.selected_range(), 0..=0);
    }

    #[test]
    fn reads_every_commit_from_the_bottom_of_those_read() {
        let mut app = app_with_commits(300, Some(300));
        key(&mut app, "4");
        assert!(key(&mut app, ">").contains(&Effect::Core(Command::LoadAllCommits)));
        assert_eq!(app.commits.listed.list.selected, 299);
    }

    #[test]
    fn stops_at_the_end_of_the_branch_before_the_bottom() {
        let mut app = app_with_commits(5, None);
        for commit in &mut app.commits.listed.items[3..] {
            commit.status = CommitStatus::Merged;
        }
        key(&mut app, "4");
        key(&mut app, ">");
        assert_eq!(app.commits.listed.list.selected, 2);
        key(&mut app, ">");
        assert_eq!(app.commits.listed.list.selected, 4);
    }

    #[test]
    fn reads_every_commit_once_the_selection_nears_the_last_read() {
        let mut app = app_with_commits(300, Some(300));
        key(&mut app, "4");
        let mut loads = 0;
        for _ in 0..250 {
            loads += key(&mut app, "j")
                .iter()
                .filter(|effect| **effect == Effect::Core(Command::LoadAllCommits))
                .count();
        }
        assert_eq!(loads, 1);
        assert_eq!(app.commits.listed.list.selected, 250);
        let stale: Vec<GitCommit> = (0..300)
            .map(|index| git_commit(&format!("s{index}"), &[]))
            .collect();
        app.update(Message::Core(Event::Refreshed(Ok(Box::new(Snapshot {
            commits: stale.into(),
            ..empty_snapshot(vec![])
        })))));
        assert_eq!(
            app.commits
                .listed
                .items
                .first()
                .map(|commit| commit.hash.as_str()),
            Some("c0"),
            "a limited refresh started before asking for all is ignored"
        );
    }

    #[test]
    fn opens_a_commits_files_and_diffs_the_one_selected() {
        let mut app = app_with_commits(3, Some(300));
        key(&mut app, "4");
        key(&mut app, "j");
        assert_eq!(
            key(&mut app, "<enter>"),
            [Effect::Core(Command::LoadCommitFiles {
                id: 1,
                hash: "c1".into(),
                since: None,
            })]
        );
        let effects = files_read(
            &mut app,
            "c1",
            Ok(changes(
                "c2",
                vec![file(b"M ", "dir/changed"), file(b"A ", "added")],
            )),
        );
        assert_eq!(app.panel_title(Panel::Commits), "Commit files");
        let in_c1 = Source::CommitFile {
            hash: "c1".into(),
            parent: Some("c2".into()),
        };
        assert_eq!(
            commit_file_render(&effects),
            Some((".".into(), in_c1.clone())),
            "the root first"
        );
        assert_eq!(
            commit_file_render(&key(&mut app, "j")),
            Some(("added".into(), in_c1.clone()))
        );
        assert_eq!(
            commit_file_render(&key(&mut app, "j")),
            Some(("dir".into(), in_c1))
        );
        key(&mut app, "<enter>");
        assert_eq!(
            app.list_len(Panel::Commits),
            3,
            "enter collapses a directory rather than opening anything"
        );
        let effects = key(&mut app, "<esc>");
        assert!(app.commit_files.is_none());
        assert_eq!(app.panel_title(Panel::Commits), "Commits");
        assert_eq!(
            commit_file_render(&effects),
            Some((String::new(), Source::Commit("c1".into()))),
            "back to the commit's patch"
        );
    }

    #[test]
    fn amends_an_attribute_of_head_or_of_a_range() {
        let mut app = commits_panel(4);
        key(&mut app, "a");
        assert_eq!(
            menu_labels(&app),
            [
                (Some('a'), "Reset author".into()),
                (Some('A'), "Set author".into()),
                (Some('c'), "Add co-author".into()),
            ]
        );
        assert_eq!(
            key(&mut app, "a"),
            rebase_effect(RebaseOp::AmendAttribute {
                hashes: vec!["c0".into()],
                attribute: AuthorChange::Reset,
            })
        );
        key(&mut app, "j");
        key(&mut app, "v");
        key(&mut app, "j");
        key(&mut app, "a");
        key(&mut app, "c");
        assert!(matches!(
            app.popups.shown(),
            Some(Popup::Prompt { title, .. }) if title == "Add co-author (must look like 'Name <Email>')"
        ));
        type_text(&mut app, "Co <co@example.com>");
        assert_eq!(
            key(&mut app, "<enter>"),
            rebase_effect(RebaseOp::AmendAttribute {
                hashes: vec!["c2".into(), "c1".into()],
                attribute: AuthorChange::AddCoAuthor("Co <co@example.com>".into()),
            }),
            "oldest first"
        );
        assert_eq!(shown_status(&app).as_deref(), Some("Amending"));
        app.operation = Some(Operation::Rebase);
        assert_eq!(key(&mut app, "a"), []);
        assert_eq!(
            app.notice.as_deref(),
            Some("Can't perform this action during a rebase")
        );
    }

    #[test]
    fn asks_to_move_a_patch_into_the_index_only_over_what_git_stashes() {
        for (status, asks) in [(b"??", false), (b" M", true), (b"A ", true)] {
            let mut app = patched_app();
            app.files.tree.set_files(vec![file(status, "file")]);
            key(&mut app, "<c-p>");
            key(&mut app, "i");
            let title = asks.then_some("Must stash");
            assert_eq!(confirm_title(&app), title, "{status:?}");
        }
    }

    #[test]
    fn refuses_to_revert_a_todo_that_isnt_a_commit() {
        let mut app = rebasing_app();
        assert_eq!(key(&mut app, "t"), []);
        assert_eq!(app.popups.shown(), None);
        assert_eq!(
            app.notice.as_deref(),
            Some("Can't revert an update-ref or exec todo")
        );
    }

    #[test]
    fn resets_the_copied_commits_by_a_click_on_reset() {
        let mut app = commits_panel(2);
        key(&mut app, "C");
        let footer = app.areas().footer;
        let click = |app: &mut App, column| {
            app.update(Message::Mouse {
                kind: Mouse::Click,
                column,
                row: footer.y,
            })
        };
        click(&mut app, footer.right() - 8);
        assert_eq!(app.copied.shown(), ["c0"], "left of (Reset)");
        click(&mut app, footer.right() - 1);
        assert_eq!(app.copied, Copied::default());
    }

    #[test]
    fn escape_resets_the_mode_under_way_once_nothing_is_left_to_leave() {
        let mut app = commits_panel(3);
        key(&mut app, "C");
        key(&mut app, "v");
        key(&mut app, "<esc>");
        assert_eq!(app.copied.shown(), ["c0"], "the range goes first");
        assert_eq!(app.escape_hint(), Some("Reset copied commits"));
        key(&mut app, "<esc>");
        assert_eq!(app.copied, Copied::default());
        assert_eq!(app.escape_hint(), None);
    }

    #[test]
    fn keeps_the_marked_base_to_the_branch() {
        let mut app = commits_panel(3);
        key(&mut app, "j");
        key(&mut app, "B");
        let check = |hash: &str| Effect::Core(Command::CheckMarkedBase(hash.into()));
        let effects = refresh_commits(&mut app, &["c0", "new1", "c2"], &[("c1", "new1")]);
        assert_eq!(app.marked_base.as_deref(), Some("new1"), "amended");
        assert!(!effects.contains(&check("new1")));

        let effects = refresh_commits(&mut app, &["c0"], &[]);
        assert!(effects.contains(&check("new1")), "it may not be loaded");
        assert_eq!(app.marked_base.as_deref(), Some("new1"));
        let checked = |hash: &str, in_branch| {
            Message::Core(Event::MarkedBaseChecked {
                hash: hash.into(),
                in_branch: Ok(in_branch),
            })
        };
        app.update(checked("new1", true));
        app.update(checked("marked before", false));
        assert_eq!(app.marked_base.as_deref(), Some("new1"));
        app.update(checked("new1", false));
        assert_eq!(app.marked_base, None);

        app.marked_base = Some("c1".into());
        let effects = app.update(Message::Core(Event::Refreshed(Ok(Box::new(Snapshot {
            stop: Some(stopped_at(Operation::Rebase)),
            ..empty_snapshot(Vec::new())
        })))));
        assert!(!effects.contains(&check("c1")), "aborting gives it back");
    }

    #[test]
    fn marks_the_base_commit_of_the_next_rebase_until_reset() {
        let mut app = commits_panel(3);
        key(&mut app, "j");
        key(&mut app, "B");
        assert_eq!(app.marked_base.as_deref(), Some("c1"));
        key(&mut app, "j");
        key(&mut app, "B");
        assert_eq!(app.marked_base.as_deref(), Some("c2"), "one at a time");
        key(&mut app, "B");
        assert_eq!(app.marked_base, None, "marked again");
        key(&mut app, "C");
        key(&mut app, "B");
        assert_eq!(app.escape_hint(), Some("Cancel marked base commit"));
        key(&mut app, "<esc>");
        assert_eq!(app.marked_base, None);
        assert_eq!(app.mode(), Some(Mode::Copied), "the other mode stays");
    }

    #[test]
    fn escape_resets_what_is_under_way_one_at_a_time() {
        let mut app = patched_app();
        key(&mut app, "B");
        key(&mut app, "C");
        app.operation = Some(Operation::Rebase);
        for (hint, mode) in [
            ("Reset custom patch", Mode::Patch),
            ("Cancel marked base commit", Mode::MarkedBase),
            ("Reset copied commits", Mode::Copied),
        ] {
            assert_eq!((app.escape_hint(), app.mode()), (Some(hint), Some(mode)));
            key(&mut app, "<esc>");
        }
        assert_eq!(app.patch, None);
        assert_eq!(app.mode(), Some(Mode::Stopped(Operation::Rebase)));
    }

    #[test]
    fn escape_leaves_a_range_before_it_resets_a_patch() {
        let mut app = patched_app();
        key(&mut app, "v");
        key(&mut app, "<esc>");
        assert!(app.patch.is_some());
        key(&mut app, "<esc>");
        assert_eq!(app.patch, None);
    }

    #[test]
    fn escape_asks_before_it_aborts() {
        let mut app = commits_panel(3);
        app.files.tree.set_files(Vec::new());
        app.operation = Some(Operation::CherryPick);
        assert_eq!(app.escape_hint(), Some("Abort the cherry-pick"));
        assert_eq!(key(&mut app, "<esc>"), []);
        assert!(matches!(
            app.popups.shown(),
            Some(Popup::Confirm { title, prompt, .. })
                if title == "Abort the cherry-pick"
                    && prompt == "Are you sure you want to abort the cherry-pick?"
        ));
        assert_eq!(key(&mut app, "<esc>"), []);
        assert_eq!(app.popups.shown(), None);
        key(&mut app, "<esc>");
        assert_eq!(
            key(&mut app, "<enter>"),
            rebase_effect(RebaseOp::Step(Operation::CherryPick, OperationStep::Abort))
        );
    }

    #[test]
    fn escape_asks_once_about_an_abort_that_discards_changes() {
        let mut app = commits_panel(3);
        app.operation = Some(Operation::Merge);
        let both = file(b"MM", "both");
        app.files.tree.set_files(vec![both.clone()]);
        key(&mut app, "<esc>");
        assert!(matches!(
            app.popups.shown(),
            Some(Popup::Confirm { prompt, .. }) if prompt.ends_with("- both")
        ));
        assert_eq!(
            key(&mut app, "<enter>"),
            rebase_effect(RebaseOp::DiscardAndAbort {
                operation: Operation::Merge,
                files: vec![both],
            })
        );
    }

    #[test]
    fn offers_no_abort_of_a_rebase_that_still_runs() {
        let mut app = commits_panel(3);
        app.operation = Some(Operation::Rebase);
        let rebase = || Change::Rebase {
            op: RebaseOp::EditBranch,
            accepted: Vec::new(),
            head: None,
        };
        for (running, waiting) in [(vec![rebase()], vec![]), (vec![], vec![rebase()])] {
            app.update(queue_changed(running, waiting));
            assert_eq!((app.mode(), app.escape_hint()), (None, None));
        }
        app.update(queue_changed(vec![Change::StageAll], vec![]));
        assert_eq!(app.mode(), Some(Mode::Stopped(Operation::Rebase)));
    }

    #[test]
    fn marks_no_todo_as_the_base_of_a_rebase() {
        let mut app = rebasing_app();
        key(&mut app, "j");
        key(&mut app, "B");
        assert_eq!(app.marked_base, None);
        assert_eq!(
            app.notice.as_deref(),
            Some("Cannot rebase from a todo: select a commit below them")
        );
    }

    #[test]
    fn plans_a_menu_again_once_what_was_opened_since_is_closed() {
        let plan = MergePlan {
            can_fast_forward: true,
            preference: FastForwardPreference::Either,
        };
        let merge = || {
            Message::Core(Event::MergePlanned {
                branch: "feature".into(),
                plan: Ok(plan),
            })
        };
        let rebase = || {
            Message::Core(Event::RebasePlanned {
                branch: "refs/heads/feature".into(),
                name: "feature".into(),
                base_branch: Ok(None),
            })
        };
        let upstream = || {
            Message::Core(Event::BaseBranchFound {
                branch: "feature".into(),
                result: Ok(None),
            })
        };
        let planned: [(&dyn Fn() -> Message, Effect); 3] = [
            (&merge, Effect::Core(Command::PlanMerge("feature".into()))),
            (
                &rebase,
                Effect::Core(Command::PlanRebase {
                    branch: "refs/heads/feature".into(),
                    name: "feature".into(),
                }),
            ),
            (
                &upstream,
                Effect::Core(Command::FindBaseBranch("feature".into())),
            ),
        ];
        for (message, plan) in planned {
            let mut app = app_with_branches();
            key(&mut app, "n");
            let opened = app.popups.shown().cloned();
            assert!(opened.is_some());
            app.update(message());
            assert_eq!(app.popups.shown(), opened.as_ref());
            assert_eq!(key(&mut app, "<esc>"), [plan]);
            app.update(message());
            assert!(matches!(app.popups.shown(), Some(Popup::Menu(_))));
            app.update(message());
            assert_eq!(key(&mut app, "<esc>"), [], "asked for twice");
        }
    }

    #[test]
    fn merges_a_branch_into_the_checked_out_one_as_lazygit() {
        let mut app = app_with_branches();
        assert_eq!(key(&mut app, "M"), []);
        assert_eq!(
            app.notice.as_deref(),
            Some("You cannot merge a branch into itself")
        );
        key(&mut app, "j");
        assert_eq!(
            key(&mut app, "M"),
            [Effect::Core(Command::PlanMerge("feature".into()))]
        );
        merge_planned(&mut app, true, FastForwardPreference::Either);
        assert_eq!(
            menu_labels(&app),
            [
                (Some('m'), "Regular merge (fast-forward)".into()),
                (Some('n'), "Regular merge (with merge commit)".into()),
                (Some('s'), "Squash merge and leave uncommitted".into()),
                (Some('S'), "Squash merge and commit".into()),
            ]
        );
        assert_eq!(
            key(&mut app, "n"),
            rebase_effect(RebaseOp::Merge {
                branch: "feature".into(),
                variant: MergeVariant::NonFastForward,
            })
        );
        assert_eq!(shown_status(&app).as_deref(), Some("Merging"));

        merge_planned(&mut app, false, FastForwardPreference::Either);
        assert_eq!(
            menu_labels(&app)[..2],
            [
                (Some('m'), "Regular merge (with merge commit)".into()),
                (Some('f'), "Regular merge (fast-forward)".into()),
            ]
        );
        assert_eq!(key(&mut app, "f"), []);
        assert_eq!(
            app.notice.as_deref(),
            Some("Cannot fast-forward 'main' to 'feature'")
        );

        merge_planned(&mut app, true, FastForwardPreference::NonFastForward);
        assert_eq!(
            menu_labels(&app)[0],
            (Some('m'), "Regular merge (with merge commit)".into()),
            "as merge.ff or git.merging.args prefer"
        );
        assert_eq!(
            key(&mut app, "S"),
            rebase_effect(RebaseOp::SquashMerge {
                branch: "feature".into(),
                message: "Squash merge feature into main".into(),
                after: AfterSquashMerge::Commit,
            })
        );
    }

    #[test]
    fn switches_to_and_removes_worktrees_but_not_the_main_or_current_one() {
        let mut app = app_with_worktrees();
        assert_eq!(app.files_tab, FilesTab::Worktrees);
        assert_eq!(key(&mut app, "<space>"), []);
        assert_eq!(
            app.notice.as_deref(),
            Some("You are already in the selected worktree")
        );
        assert_eq!(key(&mut app, "d"), []);
        assert_eq!(
            app.notice.as_deref(),
            Some("You cannot remove the main worktree!")
        );
        key(&mut app, "j");
        assert_eq!(
            key(&mut app, "<enter>"),
            [Effect::OpenRepo {
                opening: Opening {
                    path: "/code/linked".into(),
                    going: Going::Across,
                    open_on: Some(OpenOn::Worktrees)
                },
                drop_waiting: false,
            }]
        );
        let remove = DiscardOp::Worktree("/code/linked".into());
        assert_eq!(key(&mut app, "d"), [discard(remove.clone())]);
        let linked = Item::Worktree("/code/linked".into());
        assert_eq!(app.operation_on(&linked), Some("Deleting"));
        assert_eq!(shown_status(&app), None, "shown on the worktree instead");
        app.update(Message::Core(Event::Discarded {
            op: remove,
            result: Ok(()),
        }));
        assert_eq!(app.operation_on(&linked), None);
    }

    fn move_commits(hashes: &[&str], to: MoveTo, down: bool, by: isize) -> RebaseOp {
        RebaseOp::Move {
            hashes: hashes.iter().map(|&hash| hash.into()).collect(),
            to,
            down,
            by,
        }
    }

    fn todo_change(hash: &str, command: TodoCommand, flag: &str) -> TodoChange {
        TodoChange {
            hash: hash.into(),
            command,
            flag: flag.into(),
        }
    }

    #[test]
    fn squashes_the_second_last_commit_from_the_root_and_not_the_last() {
        let mut app = commits_panel(2);
        key(&mut app, "s");
        assert_eq!(
            key(&mut app, "<enter>"),
            [edit(&["c0"], TodoCommand::Squash, "")]
        );
        key(&mut app, "j");
        assert_eq!(key(&mut app, "s"), []);
        assert_eq!(
            app.notice.as_deref(),
            Some("There's no commit below to squash into")
        );
        assert_eq!(app.popups.shown(), None);
    }

    #[test]
    fn fixes_up_keeping_either_message() {
        let mut app = commits_panel(3);
        key(&mut app, "f");
        assert_eq!(
            menu_labels(&app),
            [
                (Some('f'), "Fixup".into()),
                (Some('c'), "Fixup and use this commit's message".into())
            ]
        );
        assert_eq!(
            key(&mut app, "c"),
            [edit(&["c0"], TodoCommand::Fixup, "-C")]
        );
        assert_eq!(shown_status(&app).as_deref(), Some("Fixing up"));
        key(&mut app, "f");
        key(&mut app, "<down>");
        key(&mut app, "<up>");
        assert_eq!(
            key(&mut app, "<enter>"),
            [edit(&["c0"], TodoCommand::Fixup, "")],
            "the first item, by enter"
        );
    }

    #[test]
    fn drops_a_commit_or_a_merge_with_what_it_merged() {
        let mut app = commits_panel(3);
        key(&mut app, "d");
        assert_eq!(confirm_title(&app), Some("Drop commit"));
        assert_eq!(
            key(&mut app, "<enter>"),
            [edit(&["c0"], TodoCommand::Drop, "")]
        );
        assert_eq!(shown_status(&app).as_deref(), Some("Dropping"));

        let mut app = commits_panel(3);
        app.commits.listed.items[0].parents.push("other".into());
        key(&mut app, "d");
        assert!(
            matches!(app.popups.shown(), Some(Popup::Confirm { prompt, .. }) if prompt.contains("merge commit"))
        );
        assert_eq!(
            key(&mut app, "<enter>"),
            [edit(&["c0"], TodoCommand::Drop, "")]
        );
    }

    #[test]
    fn edits_a_commit_at_once() {
        let mut app = commits_panel(3);
        key(&mut app, "j");
        assert_eq!(key(&mut app, "e"), [edit(&["c1"], TodoCommand::Edit, "")]);
        assert_eq!(shown_status(&app).as_deref(), Some("Rebasing"));
    }

    #[test]
    fn changes_the_todos_of_a_rebase_under_way() {
        let mut app = rebasing_app();
        key(&mut app, "j");
        assert_eq!(
            key(&mut app, "d"),
            [rebasing(RebaseOp::ChangeTodos(vec![todo_change(
                "c0",
                TodoCommand::Drop,
                ""
            )]))]
        );
        assert_eq!(app.popups.shown(), None, "without asking");
        for (label, command) in [
            ("s", TodoCommand::Squash),
            ("f", TodoCommand::Fixup),
            ("e", TodoCommand::Edit),
            ("p", TodoCommand::Pick),
        ] {
            assert_eq!(
                key(&mut app, label),
                [rebasing(RebaseOp::ChangeTodos(vec![todo_change(
                    "c0", command, ""
                )]))],
                "{label}"
            );
        }
    }

    #[test]
    fn changes_only_the_todos_it_may() {
        let mut app = rebasing_app();
        assert_eq!(key(&mut app, "s"), []);
        assert_eq!(
            app.notice.as_deref(),
            Some("Changing this kind of rebase todo entry is not allowed")
        );
        for _ in 0..3 {
            key(&mut app, "j");
        }
        assert_eq!(key(&mut app, "s"), []);
        assert_eq!(
            app.notice.as_deref(),
            Some("When rebasing, this action only works on a selection of TODO commits.")
        );
        app.operation = Some(Operation::CherryPick);
        key(&mut app, "k");
        assert_eq!(key(&mut app, "d"), []);
        assert_eq!(
            app.notice.as_deref(),
            Some("This action is not allowed while cherry-picking or reverting")
        );
    }

    #[test]
    fn pulls_rather_than_picking_when_not_rebasing() {
        let mut app = commits_panel(3);
        app.branches.items = vec![Branch {
            upstream: Some(poorgit_git::Upstream {
                reference: "refs/remotes/origin/main".into(),
                remote: "origin".into(),
                branch: "main".into(),
                status: UpstreamStatus::Tracking {
                    ahead: 0,
                    behind: 0,
                },
                push_replaces: None,
            }),
            ..branch("main", true)
        }];
        assert_eq!(
            key(&mut app, "p"),
            [Effect::Core(Command::Change(Change::Sync(SyncOp::Pull {
                branch: "main".into(),
                upstream: None,
                reconcile: None
            })))]
        );
    }

    #[test]
    fn continues_aborts_or_skips_what_is_under_way() {
        let mut app = commits_panel(3);
        assert_eq!(key(&mut app, "m"), []);
        assert_eq!(
            app.notice.as_deref(),
            Some("You are currently neither rebasing nor merging")
        );
        app.operation = Some(Operation::Rebase);
        key(&mut app, "m");
        assert!(
            matches!(app.popups.shown(), Some(Popup::Menu(menu)) if menu.title == "Rebase options")
        );
        assert_eq!(
            menu_labels(&app),
            [
                (Some('c'), "continue".into()),
                (Some('a'), "abort".into()),
                (Some('s'), "skip".into())
            ]
        );
        assert_eq!(
            key(&mut app, "c"),
            [rebasing(RebaseOp::Step(
                Operation::Rebase,
                OperationStep::Continue
            ))]
        );
        assert_eq!(shown_status(&app).as_deref(), Some("Rebasing"));
        app.operation = Some(Operation::Merge);
        key(&mut app, "m");
        assert_eq!(
            menu_labels(&app),
            [(Some('c'), "continue".into()), (Some('a'), "abort".into())],
            "a merge has nothing to skip"
        );
        key(&mut app, "<esc>");
        assert_eq!(app.popups.shown(), None);
    }

    #[test]
    fn offers_to_view_or_abort_conflicts_a_rebase_stopped_for() {
        let mut app = commits_panel(3);
        let op = RebaseOp::Step(Operation::CherryPick, OperationStep::Continue);
        let effects = app.update(Message::Core(Event::Rebased {
            op,
            result: conflicts(Operation::CherryPick),
        }));
        assert_eq!(effects, [Effect::GiveTimeToRead(1)]);
        assert_eq!(
            menu_labels(&app),
            [
                (None, "View conflicts".into()),
                (Some('a'), "Abort the cherry-pick".into())
            ]
        );
        key(&mut app, "<enter>");
        assert_eq!(app.focused, Panel::Files);
        assert_eq!(app.popups.shown(), None);

        app.update(Message::Core(Event::Rebased {
            op: RebaseOp::ChangeTodos(Vec::new()),
            result: Err(RebaseFailure::Failed("fatal: no".into())),
        }));
        assert!(
            matches!(app.popups.shown(), Some(Popup::Alert { message, .. }) if message == "fatal: no")
        );
    }

    #[test]
    fn offers_to_abort_only_a_merge_that_conflicts_in_a_rebase() {
        let mut app = commits_panel(3);
        app.update(Message::Core(Event::Rebased {
            op: RebaseOp::Step(Operation::Rebase, OperationStep::Continue),
            result: conflicts(Operation::Merge),
        }));
        refresh_during(&mut app, vec![file(b"UU", "a")], Some(Operation::Merge));
        assert_eq!(menu_labels(&app)[1], (Some('a'), "Abort the merge".into()));
        assert_eq!(
            key(&mut app, "a"),
            rebase_effect(RebaseOp::Step(Operation::Merge, OperationStep::Abort))
        );
    }

    #[test]
    fn warns_that_the_rebase_goes_on_without_a_merge_aborted_in_it() {
        let warning = "The merge \"Merge branch 'topic'\" was aborted. Continuing the rebase \
                       leaves it out, along with the commits it merged. Continue anyway?";
        let warns = |app: &App| matches!(app.popups.shown(), Some(Popup::Confirm { prompt, .. }) if prompt == warning);
        let go_on = rebase_effect(RebaseOp::StageAndContinue {
            stop: stopped_at(Operation::Rebase),
            stage: Vec::new(),
        });
        let mut app = commits_panel(3);
        app.update(Message::Core(Event::Rebased {
            op: RebaseOp::Step(Operation::Rebase, OperationStep::Continue),
            result: conflicts(Operation::Merge),
        }));
        refresh_during(&mut app, vec![file(b"UU", "a")], Some(Operation::Merge));
        key(&mut app, "a");
        app.update(Message::Core(Event::Refreshed(Ok(Box::new(Snapshot {
            stop: Some(stopped_at(Operation::Rebase)),
            aborted_merge: Some("Merge branch 'topic'".into()),
            ..empty_snapshot(Vec::new())
        })))));
        app.update(Message::Core(Event::ConflictsResolved(stopped_at(
            Operation::Rebase,
        ))));
        assert!(warns(&app));
        key(&mut app, "<esc>");
        key(&mut app, "m");
        assert_eq!(key(&mut app, "c"), []);
        assert!(warns(&app), "later, from the options menu");
        assert_eq!(key(&mut app, "<enter>"), go_on);
    }

    #[test]
    fn opens_the_popup_each_message_was_asked_for_whichever_is_read_first() {
        let mut app = commits_panel(3);
        let reword = key(&mut app, "r");
        key(&mut app, "F");
        let amend = key(&mut app, "r");
        let mut read = |effects: &[Effect]| {
            let [Effect::Core(Command::LoadCommitMessage { id, hash })] = effects else {
                panic!("expected a message to be read: {effects:?}");
            };
            app.update(Message::Core(Event::CommitMessageLoaded {
                id: *id,
                hash: hash.clone(),
                result: Ok("subject".into()),
            }));
            let (title, _) = commit_popup(&app).map(CommitMessage::titles)?;
            key(&mut app, "<esc>");
            Some(title)
        };
        assert_eq!(read(&amend), Some("Create \"amend!\" commit"));
        assert_eq!(read(&reword), Some("Reword commit"));
        assert_eq!(read(&reword), None, "answered already");
    }

    #[test]
    fn rewords_a_commit_in_the_popup() {
        let mut app = commits_panel(3);
        key(&mut app, "j");
        assert_eq!(
            key(&mut app, "r"),
            [Effect::Core(Command::LoadCommitMessage {
                id: 1,
                hash: "c1".into()
            })]
        );
        message_read(&mut app, "c1", "subject\n\nbody\nmore");
        let Some(popup) = commit_popup(&app) else {
            panic!("expected the message to edit");
        };
        assert_eq!(popup.message(), ("subject".into(), "body\nmore".into()));
        assert_eq!(popup.titles(), ("Reword commit", "Commit description"));
        type_text(&mut app, " reworded");
        assert_eq!(
            key(&mut app, "<enter>"),
            rebase_effect(RebaseOp::Reword {
                hash: "c1".into(),
                summary: "subject reworded".into(),
                description: "body\nmore".into(),
            })
        );
        assert_eq!(shown_status(&app).as_deref(), Some("Rewording"));
        app.asked_messages.ask(MessageFor::Reword);
        message_read(&mut app, "c0", "head");
        assert_eq!(
            key(&mut app, "<enter>"),
            rebase_effect(RebaseOp::Reword {
                hash: "c0".into(),
                summary: "head".into(),
                description: String::new(),
            })
        );
    }

    #[test]
    fn keeps_a_message_typed_for_what_is_not_done() {
        let purposes = [
            Purpose::Reword { hash: "c0".into() },
            Purpose::Reword { hash: "c1".into() },
            Purpose::AmendCommit {
                hash: "c1".into(),
                with_changes: true,
            },
            Purpose::PatchCommit { before: false },
            Purpose::PatchCommit { before: true },
        ];
        for purpose in purposes {
            let mut app = commits_panel(4);
            app.patch = Some(CustomPatch::new("c1".into(), true));
            app.open(Popup::CommitMessage(CommitMessage::new(
                "typed",
                "for it",
                purpose.clone(),
            )));
            let submit = |app: &mut App| {
                let Some(Effect::Core(Command::Change(Change::Rebase { op, .. }))) =
                    key(app, "<enter>").pop()
                else {
                    panic!("{purpose:?}: {:?}", app.notice);
                };
                assert_eq!(app.popups.shown(), None);
                op
            };
            let is_back = |app: &App, after: &str| {
                let popup = commit_popup(app);
                let kept = popup.map(|popup| (&popup.purpose, popup.message()));
                let typed = ("typed".to_owned(), "for it".to_owned());
                assert_eq!(kept, Some((&purpose, typed)), "after {after}");
            };
            let asked = |app: &mut App, op| {
                let lost = vec![DiscardLoss::Staged(vec!["file1".into()])];
                let result = Err(RebaseFailure::WouldLose(lost));
                app.update(Message::Core(Event::Rebased { op, result }));
            };

            let op = submit(&mut app);
            asked(&mut app, op);
            app.popups.read_all();
            key(&mut app, "<esc>");
            is_back(&app, "answering no");

            let op = submit(&mut app);
            app.alert("in use".into());
            asked(&mut app, op);
            let checked_out = app.head.replace(Head::Branch("other".into()));
            app.popups.read_all();
            key(&mut app, "<esc>");
            is_back(&app, "another checkout");
            app.head = checked_out;

            let op = submit(&mut app);
            app.update(Message::Core(Event::Rebased {
                op,
                result: Err(RebaseFailure::Failed("refused".into())),
            }));
            app.popups.read_all();
            key(&mut app, "<esc>");
            is_back(&app, "a failure");

            let op = submit(&mut app);
            asked(&mut app, op);
            app.popups.read_all();
            app.commits.listed.items.drain(..2);
            let effects = key_with_heads(&mut app, "<enter>");
            let [Effect::Core(Command::Change(Change::Rebase { op, head, .. }))] = &effects[..]
            else {
                panic!("{purpose:?}: {effects:?}");
            };
            assert_eq!(head.as_deref(), Some("c0"), "what it was asked about on");
            app.update(Message::Core(Event::Rebased {
                op: op.clone(),
                result: Err(RebaseFailure::Failed("`HEAD` has moved".into())),
            }));
            app.popups.read_all();
            key(&mut app, "<esc>");
            is_back(&app, "answering yes once `HEAD` has moved");
        }
    }

    #[test]
    fn plans_on_the_head_that_shows() {
        let head_of = |effects: &[Effect]| match effects {
            [
                Effect::Core(Command::Change(
                    Change::Rebase { head, .. }
                    | Change::Undo { head, .. }
                    | Change::Discard {
                        op: DiscardOp::Reset(Reset::To { head, .. }),
                        ..
                    },
                )),
            ] => head.clone(),
            effects => panic!("{effects:?}"),
        };
        let come_above = |app: &mut App| {
            let mut newer = app.commits.listed.items[0].clone();
            newer.hash = "newer".into();
            app.commits.listed.items.insert(0, newer);
        };
        for (keys, asked_on) in [
            // A rebase changes the commit asked about, whatever has come above it since.
            (["d", "<enter>"], "newer"),
            // These would lose what has.
            (["g", "h"], "c0"),
            (["z", "<enter>"], "c0"),
        ] {
            let mut app = app_with_reflog_and_tags();
            key(&mut app, "4");
            assert_eq!(key(&mut app, keys[0]), [], "{keys:?} asks first");
            come_above(&mut app);
            let effects = key_with_heads(&mut app, keys[1]);
            assert_eq!(head_of(&effects).as_deref(), Some(asked_on), "{keys:?}");
        }
    }

    #[test]
    fn changes_the_commit_asked_about_once_others_come_above_it() {
        let amend = RebaseOp::AmendTo("c1".into());
        let reword = reword_in_editor("c1");
        for (label, op) in [("A", amend), ("R", reword)] {
            let mut app = commits_panel(3);
            key(&mut app, "j");
            key(&mut app, label);
            let mut newer = app.commits.listed.items[0].clone();
            newer.hash = "newer".into();
            app.commits.listed.items.insert(0, newer);
            assert_eq!(key(&mut app, "<enter>"), rebase_effect(op));
        }
    }

    fn reword_in_editor(hash: &str) -> RebaseOp {
        RebaseOp::RewordInEditor {
            hash: hash.into(),
            message: None,
        }
    }

    #[test]
    fn rewords_in_the_editor_once_confirmed() {
        let mut app = commits_panel(3);
        key(&mut app, "R");
        assert_eq!(confirm_title(&app), Some("Reword in editor"));
        assert_eq!(
            key(&mut app, "<enter>"),
            rebase_effect(reword_in_editor("c0"))
        );
        key(&mut app, "j");
        key(&mut app, "R");
        assert_eq!(
            key(&mut app, "<enter>"),
            rebase_effect(reword_in_editor("c1"))
        );
    }

    #[test]
    fn rewords_only_head_while_rebasing() {
        let mut app = rebasing_app();
        key(&mut app, "j");
        assert_eq!(key(&mut app, "r"), []);
        assert_eq!(
            app.notice.as_deref(),
            Some("Rewording commits while interactively rebasing is not currently supported")
        );
        key(&mut app, "j");
        key(&mut app, "j");
        assert!(matches!(
            &key(&mut app, "r")[..],
            [Effect::Core(Command::LoadCommitMessage { .. })]
        ));
        key(&mut app, "j");
        assert_eq!(key(&mut app, "r"), []);
        assert_eq!(
            app.notice.as_deref(),
            Some("Can't perform this action during a rebase")
        );
    }

    #[test]
    fn moves_a_commit_down_and_up_by_rebasing() {
        let mut app = commits_panel(4);
        key(&mut app, "j");
        let down = move_commits(&["c1"], below("c2"), true, 1);
        assert_eq!(key(&mut app, "<c-j>"), rebase_effect(down.clone()));
        assert_eq!(shown_status(&app).as_deref(), Some("Moving"));
        app.update(Message::Core(Event::Rebased {
            op: down,
            result: Ok(()),
        }));
        assert_eq!(
            app.commits.listed.list.selected, 2,
            "the selection follows the commit"
        );
        assert_eq!(
            key(&mut app, "<c-k>"),
            rebase_effect(move_commits(&["c2"], below("c0"), false, -1))
        );
        key(&mut app, "k");
        key(&mut app, "k");
        assert_eq!(key(&mut app, "<c-k>"), []);
        assert_eq!(app.notice.as_deref(), Some("Cannot move any further"));
        app.commits.listed.items[0].parents.push("other".into());
        assert_eq!(key(&mut app, "<c-j>"), []);
        assert_eq!(app.notice.as_deref(), Some("Cannot move a merge commit"));
    }

    #[test]
    fn moves_a_todo_among_the_others_while_rebasing() {
        let mut app = rebasing_app();
        assert_eq!(
            key(&mut app, "<c-j>"),
            rebase_effect(RebaseOp::MoveTodos {
                targets: vec![TodoTarget::UpdateRef("refs/heads/topic".into())],
                by: 1
            })
        );
        key(&mut app, "j");
        assert_eq!(
            key(&mut app, "<c-k>"),
            rebase_effect(RebaseOp::MoveTodos {
                targets: vec![TodoTarget::Commit("c0".into())],
                by: -1
            })
        );
        app.update(Message::Core(Event::Rebased {
            op: RebaseOp::MoveTodos {
                targets: vec![TodoTarget::Commit("c0".into())],
                by: -1,
            },
            result: Ok(()),
        }));
        assert_eq!(app.commits.listed.list.selected, 0);
        key(&mut app, "j");
        key(&mut app, "j");
        assert_eq!(key(&mut app, "<c-j>"), [], "not past the commit stopped at");
        assert_eq!(app.notice.as_deref(), Some("Cannot move any further"));
    }

    #[test]
    fn follows_a_moved_commit_with_another_tab_shown() {
        let mut app = commits_panel(4);
        key(&mut app, "j");
        key(&mut app, "]");
        app.update(Message::Core(Event::Rebased {
            op: move_commits(&["c1"], below("c2"), true, 1),
            result: Ok(()),
        }));
        assert_eq!(app.view(Panel::Commits), View::Reflog);
        assert_eq!(app.commits.listed.list.selected, 2);
    }

    #[test]
    fn drops_an_update_ref_through_git_once_confirmed() {
        let mut app = rebasing_app();
        key(&mut app, "d");
        assert_eq!(confirm_title(&app), Some("Drop commit"));
        assert_eq!(
            key(&mut app, "<enter>"),
            rebase_effect(RebaseOp::DeleteUpdateRefs {
                references: vec!["refs/heads/topic".into()],
                changes: Vec::new(),
            })
        );
    }

    #[test]
    fn selects_a_range_of_commits_as_lazygit() {
        let mut app = commits_panel(5);
        key(&mut app, "v");
        key(&mut app, "j");
        assert_eq!(app.commits.listed.list.selected_range(), 0..=1);
        key(&mut app, "<esc>");
        assert_eq!(
            app.commits.listed.list.selected_range(),
            1..=1,
            "escape ends it"
        );
        key(&mut app, "<s-down>");
        key(&mut app, "<s-down>");
        assert_eq!(app.commits.listed.list.selected_range(), 1..=3);
        key(&mut app, "k");
        assert_eq!(
            app.commits.listed.list.selected_range(),
            2..=2,
            "moving without shift ends it"
        );
        key(&mut app, "<s-up>");
        assert_eq!(key(&mut app, "r"), []);
        assert_eq!(
            app.notice.as_deref(),
            Some("Action does not support range selection, please select a single item")
        );
    }

    #[test]
    fn acts_on_a_range_of_commits_by_rebasing() {
        let mut app = commits_panel(5);
        key(&mut app, "v");
        key(&mut app, "j");
        key(&mut app, "s");
        assert_eq!(
            key(&mut app, "<enter>"),
            [edit(&["c0", "c1"], TodoCommand::Squash, "")]
        );
        app.update(Message::Core(Event::Rebased {
            op: RebaseOp::Edit {
                hashes: vec!["c0".into(), "c1".into()],
                command: TodoCommand::Squash,
                flag: String::new(),
            },
            result: Ok(()),
        }));
        assert_eq!(
            (
                app.commits.listed.list.selected,
                app.commits.listed.list.range
            ),
            (0, None),
            "the commit left in the first one's place is selected"
        );

        key(&mut app, "j");
        key(&mut app, "<s-down>");
        key(&mut app, "d");
        assert_eq!(
            key(&mut app, "<enter>"),
            [edit(&["c1", "c2"], TodoCommand::Drop, "")]
        );
        assert_eq!(
            key(&mut app, "e"),
            [edit(&["c1", "c2"], TodoCommand::Edit, "")]
        );
        key(&mut app, "<s-down>");
        key(&mut app, "<s-down>");
        assert_eq!(key(&mut app, "s"), []);
        assert_eq!(
            app.notice.as_deref(),
            Some("There's no commit below to squash into")
        );
    }

    #[test]
    fn acts_on_a_range_ending_at_a_merge_as_lazygit() {
        let mut app = commits_panel(5);
        app.commits.listed.items[2].parents.push("other".into());
        key(&mut app, "v");
        key(&mut app, "j");
        key(&mut app, "j");
        assert_eq!(
            key(&mut app, "e"),
            [edit(&["c0", "c1", "c2"], TodoCommand::Edit, "")]
        );
        assert_eq!(key(&mut app, "d"), []);
        assert_eq!(
            app.notice.as_deref(),
            Some("Dropping a merge commit requires a single selected item")
        );
        assert_eq!(key(&mut app, "f"), []);
        assert_eq!(
            app.notice.as_deref(),
            Some("Cannot squash or fixup a merge commit")
        );
        assert_eq!(key(&mut app, "<c-j>"), []);
        assert_eq!(app.notice.as_deref(), Some("Cannot move a merge commit"));
    }

    /// Commits `c0` to `c4` on `main`, with `rebase.updateRefs` set and branch `lower` at `c2`.
    fn stacked_commits_panel() -> App {
        let mut app = commits_panel(5);
        app.updates_refs = true;
        app.branches.items.push(Branch {
            hash: "c2".into(),
            ..branch("lower", false)
        });
        app
    }

    /// Does `kind` with the pointer on the commits panel's `row`th visible row.
    fn on_commit_row(app: &mut App, kind: Mouse, row: u16) -> Vec<Effect> {
        let inner = layout::inner(app.areas().panel(Panel::Commits));
        without_heads(mouse(app, kind, inner.x + 1, inner.y + row))
    }

    #[test]
    fn drags_a_commit_into_a_stacked_branch() {
        let mut app = stacked_commits_panel();
        assert_eq!(
            on_commit_row(&mut app, Mouse::Click, 0),
            [],
            "the selection"
        );
        assert_eq!(
            app.commit_rows(Panel::Commits),
            Some(commit_rows(0..5)),
            "none yet"
        );
        on_commit_row(&mut app, Mouse::Drag, 1);
        let lower = CommitRow::Branch { index: 2, row: 0 };
        assert_eq!(
            app.commit_rows(Panel::Commits),
            Some(vec![
                CommitRow::Commit(0),
                CommitRow::Commit(1),
                CommitRow::Drop(2),
                lower,
                CommitRow::Commit(2),
                CommitRow::Commit(3),
                CommitRow::Commit(4),
            ]),
            "below c1, above lower's branch, which shows to drop either side of"
        );
        on_commit_row(&mut app, Mouse::Drag, 3);
        assert_eq!(
            app.commit_rows(Panel::Commits)
                .map(|rows| rows[2..4].to_vec()),
            Some(vec![lower, CommitRow::Drop(2)]),
            "below lower's name, into it"
        );
        assert_eq!(
            on_commit_row(&mut app, Mouse::Release, 2),
            [rebasing(move_commits(
                &["c0"],
                above("c2", &["lower"]),
                true,
                1
            ))]
        );
        assert_eq!(app.commit_rows(Panel::Commits), None);
    }

    fn commit_rows(indices: std::ops::Range<usize>) -> Vec<CommitRow> {
        indices.map(CommitRow::Commit).collect()
    }

    #[test]
    fn selects_the_commit_pressed_when_the_selection_is_released_unmoved() {
        let mut app = commits_panel(4);
        key(&mut app, "<shift+down>");
        assert_eq!(on_commit_row(&mut app, Mouse::Click, 0), []);
        assert!(
            app.commits.listed.list.selects_several(),
            "pressing keeps it"
        );
        on_commit_row(&mut app, Mouse::Release, 0);
        assert_eq!(app.commits.listed.list.selected_range(), 0..=0);
        on_commit_row(&mut app, Mouse::Click, 2);
        assert_eq!(
            app.commit_rows(Panel::Commits),
            None,
            "elsewhere, a click as ever"
        );
        assert_eq!(app.commits.listed.list.selected, 2);
        assert_eq!(on_commit_row(&mut app, Mouse::Release, 2), []);
    }

    #[test]
    fn drags_todos_only_among_the_todos() {
        let mut app = rebasing_app();
        key(&mut app, "j");
        on_commit_row(&mut app, Mouse::Click, 1);
        on_commit_row(&mut app, Mouse::Drag, 0);
        assert_eq!(
            on_commit_row(&mut app, Mouse::Release, 0),
            rebase_effect(RebaseOp::MoveTodos {
                targets: vec![TodoTarget::Commit("c0".into())],
                by: -1,
            })
        );
        on_commit_row(&mut app, Mouse::Click, 1);
        on_commit_row(&mut app, Mouse::Drag, 4);
        assert_eq!(
            app.commit_rows(Panel::Commits).map(|rows| rows[3]),
            Some(CommitRow::Drop(3)),
            "no further than the last todo"
        );
        assert_eq!(
            on_commit_row(&mut app, Mouse::Release, 4),
            rebase_effect(RebaseOp::MoveTodos {
                targets: vec![TodoTarget::Commit("c0".into())],
                by: 1,
            })
        );
    }

    #[test]
    fn cancels_a_drag_with_escape() {
        let mut app = stacked_commits_panel();
        on_commit_row(&mut app, Mouse::Click, 0);
        on_commit_row(&mut app, Mouse::Drag, 4);
        assert_eq!(key(&mut app, "<esc>"), []);
        assert_eq!(app.commit_rows(Panel::Commits), None);
        assert_eq!(on_commit_row(&mut app, Mouse::Release, 4), []);
        assert_eq!(app.commits.listed.list.selected, 0);
    }

    #[test]
    fn scrolls_while_dragging_past_the_panels_edge() {
        let mut app = commits_panel(60);
        let height = u16::try_from(app.panel_height(Panel::Commits)).unwrap_or(u16::MAX);
        on_commit_row(&mut app, Mouse::Click, 0);
        let effects = on_commit_row(&mut app, Mouse::Drag, height);
        let Some(&Effect::Autoscroll(tick)) = effects.first() else {
            panic!("expected scrolling to be scheduled, got {effects:?}");
        };
        assert_eq!(tick.after, std::time::Duration::from_millis(300));
        let next = app.update(Message::Autoscroll(tick.generation));
        assert_eq!(app.commits.listed.list.offset, 1);
        assert!(
            matches!(next[..], [Effect::Autoscroll(next)] if next.after < tick.after),
            "{next:?}"
        );
        on_commit_row(&mut app, Mouse::Drag, 3);
        assert_eq!(
            app.update(Message::Autoscroll(tick.generation)),
            [],
            "back inside, it stops"
        );
    }

    #[test]
    fn moves_a_commit_into_and_out_of_a_stacked_branch() {
        let mut app = stacked_commits_panel();
        key(&mut app, "j");
        assert_eq!(
            key(&mut app, "<c-j>"),
            [rebasing(move_commits(
                &["c1"],
                above("c2", &["lower"]),
                true,
                0
            ))],
            "to the end of lower first, staying where it is"
        );
        key(&mut app, "j");
        assert_eq!(
            key(&mut app, "<c-k>"),
            [rebasing(move_commits(&["c2"], below("c1"), false, 0))],
            "out of lower, staying where it is"
        );
        app.updates_refs = false;
        assert_eq!(
            key(&mut app, "<c-k>"),
            [rebasing(move_commits(&["c2"], below("c0"), false, -1))],
            "past the commit above, without rebase.updateRefs"
        );
    }

    #[test]
    fn moves_a_range_of_commits_by_rebasing() {
        let mut app = commits_panel(5);
        key(&mut app, "j");
        key(&mut app, "v");
        key(&mut app, "j");
        let down = move_commits(&["c1", "c2"], below("c3"), true, 1);
        assert_eq!(key(&mut app, "<c-j>"), rebase_effect(down.clone()));
        app.update(Message::Core(Event::Rebased {
            op: down,
            result: Ok(()),
        }));
        assert_eq!(
            app.commits.listed.list.selected_range(),
            2..=3,
            "the range follows the commits"
        );
        assert_eq!(
            key(&mut app, "<c-j>"),
            [rebasing(move_commits(&["c2", "c3"], below("c4"), true, 1))],
            "below the root"
        );
        key(&mut app, "<s-down>");
        assert_eq!(key(&mut app, "<c-j>"), []);
        assert_eq!(app.notice.as_deref(), Some("Cannot move any further"));
        key(&mut app, "<s-up>");
        assert_eq!(
            key(&mut app, "<c-k>"),
            [rebasing(move_commits(
                &["c2", "c3"],
                below("c0"),
                false,
                -1
            ))]
        );
    }

    #[test]
    fn acts_on_a_range_of_todos_while_rebasing() {
        let mut app = rebasing_app();
        key(&mut app, "j");
        key(&mut app, "v");
        key(&mut app, "j");
        assert_eq!(
            key(&mut app, "d"),
            rebase_effect(RebaseOp::ChangeTodos(vec![
                todo_change("c0", TodoCommand::Drop, ""),
                todo_change("c1", TodoCommand::Drop, ""),
            ]))
        );
        let up = RebaseOp::MoveTodos {
            targets: vec![
                TodoTarget::Commit("c0".into()),
                TodoTarget::Commit("c1".into()),
            ],
            by: -1,
        };
        assert_eq!(key(&mut app, "<c-k>"), rebase_effect(up.clone()));
        app.update(Message::Core(Event::Rebased {
            op: up,
            result: Ok(()),
        }));
        assert_eq!(app.commits.listed.list.selected_range(), 0..=1);
        key(&mut app, "<esc>");
        key(&mut app, "j");
        key(&mut app, "<s-down>");
        assert_eq!(key(&mut app, "s"), [], "c1 and c2, which isn't a todo");
        assert_eq!(
            app.notice.as_deref(),
            Some("When rebasing, this action only works on a selection of TODO commits.")
        );
    }

    #[test]
    fn drops_update_refs_among_a_range_of_todos_through_git() {
        let mut app = rebasing_app();
        key(&mut app, "v");
        key(&mut app, "j");
        assert_eq!(key(&mut app, "d"), []);
        assert_eq!(confirm_title(&app), Some("Drop commit"));
        let drop = RebaseOp::DeleteUpdateRefs {
            references: vec!["refs/heads/topic".into()],
            changes: vec![todo_change("c0", TodoCommand::Drop, "")],
        };
        assert_eq!(key(&mut app, "<enter>"), rebase_effect(drop.clone()));
        app.update(Message::Core(Event::Rebased {
            op: drop,
            result: Ok(()),
        }));
        assert_eq!(
            app.commits.listed.list.selected_range(),
            0..=0,
            "the range is short of the update-ref"
        );
    }

    #[test]
    fn amends_the_staged_changes_into_a_commit() {
        let mut app = commits_panel(3);
        key(&mut app, "j");
        key(&mut app, "A");
        assert_eq!(confirm_title(&app), Some("Amend commit"));
        assert_eq!(
            key(&mut app, "<enter>"),
            rebase_effect(RebaseOp::AmendTo("c1".into()))
        );
        assert_eq!(shown_status(&app).as_deref(), Some("Amending"));
        key(&mut app, "k");
        key(&mut app, "A");
        assert_eq!(
            key(&mut app, "<enter>"),
            rebase_effect(RebaseOp::AmendTo("c0".into())),
            "head, which the core amends in place"
        );
    }

    #[test]
    fn creates_fixup_and_amend_commits() {
        let mut app = commits_panel(3);
        key(&mut app, "j");
        key(&mut app, "F");
        assert_eq!(
            menu_labels(&app),
            [
                (Some('f'), "fixup! commit".into()),
                (Some('a'), "amend! commit with changes".into()),
                (
                    Some('r'),
                    "amend! commit without changes (pure reword)".into()
                )
            ]
        );
        assert_eq!(
            key(&mut app, "f"),
            rebase_effect(RebaseOp::CreateFixup("c1".into()))
        );
        assert_eq!(shown_status(&app).as_deref(), Some("Creating fixup commit"));
        key(&mut app, "F");
        assert_eq!(
            key(&mut app, "r"),
            [Effect::Core(Command::LoadCommitMessage {
                id: 1,
                hash: "c1".into()
            })]
        );
        message_read(&mut app, "c1", "old subject");
        assert_eq!(
            commit_popup(&app).map(CommitMessage::titles),
            Some(("Create \"amend!\" commit", "Commit description"))
        );
        type_text(&mut app, "!");
        assert_eq!(
            key(&mut app, "<enter>"),
            rebase_effect(RebaseOp::CreateAmend {
                hash: "c1".into(),
                summary: "old subject!".into(),
                description: String::new(),
                content: AmendContent::MessageOnly,
            })
        );
    }

    #[test]
    fn applies_fixup_commits_above_the_selection_or_in_the_branch() {
        let mut app = commits_panel(4);
        key(&mut app, "j");
        key(&mut app, "S");
        assert_eq!(
            key(&mut app, "a"),
            rebase_effect(RebaseOp::Autosquash(FixupsOf::Above("c1".into())))
        );
        key(&mut app, "S");
        assert_eq!(key(&mut app, "b"), []);
        assert!(
            app.notice
                .as_deref()
                .is_some_and(|notice| notice.starts_with("Cannot squash commits in current branch"))
        );
        app.commits.listed.items[2].status = CommitStatus::Merged;
        key(&mut app, "S");
        assert_eq!(
            key(&mut app, "b"),
            rebase_effect(RebaseOp::Autosquash(FixupsOf::Branch))
        );
    }

    #[test]
    fn sets_whose_message_a_fixup_todo_keeps() {
        let mut app = commits_panel(3);
        assert_eq!(key(&mut app, "c"), []);
        assert_eq!(
            app.notice.as_deref(),
            Some("This action only works during an interactive rebase")
        );
        let mut app = rebasing_app();
        key(&mut app, "j");
        assert_eq!(key(&mut app, "c"), []);
        assert_eq!(
            app.notice.as_deref(),
            Some("This action only works on fixup commits")
        );
        if let Some(todo) = &mut app.commits.listed.items[1].action {
            todo.command = TodoCommand::Fixup;
        }
        key(&mut app, "c");
        assert_eq!(
            key(&mut app, "c"),
            rebase_effect(RebaseOp::ChangeTodos(vec![todo_change(
                "c0",
                TodoCommand::Fixup,
                "-C"
            )]))
        );
    }

    #[test]
    fn starts_a_rebase_from_the_branchs_first_commit() {
        let mut app = commits_panel(4);
        assert_eq!(key(&mut app, "i"), []);
        assert!(
            app.notice
                .as_deref()
                .is_some_and(|notice| notice.ends_with("by selecting the commit and pressing `e`."))
        );
        app.commits.listed.items[2].status = CommitStatus::Merged;
        assert_eq!(key(&mut app, "i"), rebase_effect(RebaseOp::EditBranch));
    }

    #[test]
    fn discards_the_selected_files_changes_as_lazygit() {
        let (mut app, _) = app_with(vec![file(b"MM", "a"), file(b"M ", "dir/b")]);
        // The root, then a.
        key(&mut app, "j");
        key(&mut app, "d");
        assert_eq!(
            menu_labels(&app),
            [
                (Some('x'), "Discard all changes".into()),
                (Some('u'), "Discard unstaged changes".into()),
            ]
        );
        assert_eq!(
            key(&mut app, "x"),
            [discard(DiscardOp::Files {
                discards: Discards::All,
                files: vec![file(b"MM", "a")],
                directories: Vec::new(),
            })]
        );
        key(&mut app, "j");
        key(&mut app, "d");
        assert_eq!(key(&mut app, "u"), []);
        assert_eq!(
            app.notice.as_deref(),
            Some("The selected items don't have both staged and unstaged changes.")
        );
        key(&mut app, "<esc>");
        assert_eq!(key(&mut app, "x"), [], "the menu closed, x is no discard");
        key(&mut app, "d");
        assert_eq!(
            key(&mut app, "x"),
            [discard(DiscardOp::Files {
                discards: Discards::All,
                files: vec![file(b"M ", "dir/b")],
                directories: vec!["dir".into()],
            })]
        );
    }

    #[test]
    fn scrolls_through_every_file_an_abort_discards() {
        let mut app = empty_app();
        let files: Vec<File> = (0..60)
            .map(|index| file(b"MM", &format!("file-{index:02}")))
            .collect();
        refresh_during(&mut app, files, Some(Operation::Merge));
        key(&mut app, "m");
        key(&mut app, "a");
        let lists = |app: &App, name: &str| {
            let item = format!("- {name}");
            screen(app).iter().any(|row| row.contains(&item))
        };
        assert!(lists(&app, "file-00"));
        assert!(!lists(&app, "file-59"));
        assert!(
            screen(&app).iter().any(|row| row.contains('▐')),
            "shows that there is more"
        );
        key(&mut app, ">");
        assert!(lists(&app, "file-59"));
        for up in ["k", ",", "<"] {
            key(&mut app, up);
        }
        assert!(lists(&app, "file-00"));
        assert_eq!(confirm_title(&app), Some("Abort the merge"));
        assert_ne!(key(&mut app, "<enter>"), []);
    }

    /// The files at `paths` found to have unstaged changes on the way to continuing a merge.
    fn unstaged_found(paths: &[&str]) -> Message {
        Message::Core(Event::UnstagedFound {
            stop: stopped_at(Operation::Merge),
            result: Ok(paths.iter().map(|&path| path.into()).collect()),
        })
    }

    #[test]
    fn names_the_files_to_stage_before_continuing() {
        let mut app = merging_app();
        refresh_during(&mut app, vec![file(b"MM", "a")], Some(Operation::Merge));
        app.update(unstaged_found(&["a", "b"]));
        assert!(matches!(
            app.popups.shown(),
            Some(Popup::Confirm { prompt, .. }) if prompt.ends_with("continue?\n\n- a\n- b")
        ));
    }

    #[test]
    fn asks_to_stage_once_what_was_opened_while_finding_the_files_is_closed() {
        let mut app = merging_app();
        refresh_during(&mut app, vec![file(b"MM", "a")], Some(Operation::Merge));
        key(&mut app, "c");
        type_text(&mut app, "fix");
        assert_eq!(app.update(unstaged_found(&["a"])), []);
        assert_eq!(
            commit_popup(&app).map(|popup| popup.summary.text()),
            Some("fix")
        );
        key(&mut app, "<esc>");
        assert_eq!(confirm_title(&app), Some("Continue"));
    }

    #[test]
    fn continues_nothing_that_has_moved_on_while_finding_the_files_to_stage() {
        for (files, operation) in [
            (vec![file(b"UU", "a")], Some(Operation::Merge)),
            (vec![file(b"MM", "a")], Some(Operation::Rebase)),
            (vec![], None),
        ] {
            for unstaged in [&[][..], &["a"]] {
                let mut app = merging_app();
                refresh_during(&mut app, files.clone(), operation);
                assert_eq!(app.update(unstaged_found(unstaged)), []);
                assert_eq!(app.popups.shown(), None, "{files:?} {operation:?}");
            }
        }
    }

    #[test]
    fn offers_to_continue_once_the_conflicts_it_stopped_for_are_resolved() {
        let mut app = merging_app();
        refresh_during(&mut app, vec![file(b"M ", "a")], Some(Operation::Rebase));
        app.update(Message::Core(Event::ConflictsResolved(stopped_at(
            Operation::Rebase,
        ))));
        assert!(matches!(
            app.popups.shown(),
            Some(Popup::Confirm { prompt, .. })
                if prompt == "All merge conflicts resolved. Continue the rebase?"
        ));
        assert_eq!(
            key(&mut app, "<enter>"),
            [Effect::Core(Command::FindUnstaged(stopped_at(
                Operation::Rebase
            )))]
        );
        let found = |files: &[&str]| {
            Message::Core(Event::UnstagedFound {
                stop: stopped_at(Operation::Rebase),
                result: Ok(files.iter().map(|&file| file.into()).collect()),
            })
        };
        assert_eq!(
            app.update(found(&[])),
            rebase_effect(RebaseOp::StageAndContinue {
                stop: stopped_at(Operation::Rebase),
                stage: Vec::new(),
            })
        );
        app.update(found(&["a"]));
        assert_eq!(
            key(&mut app, "<enter>"),
            rebase_effect(RebaseOp::StageAndContinue {
                stop: stopped_at(Operation::Rebase),
                stage: vec!["a".into()],
            })
        );
    }

    #[test]
    fn stops_offering_to_continue_what_has_moved_on() {
        let merge = Some(Operation::Merge);
        for (files, operation, offers) in [
            (vec![file(b"MM", "a")], merge, true),
            (vec![file(b"UU", "a")], merge, false),
            (vec![file(b"MM", "a")], Some(Operation::Rebase), false),
            (vec![], None, false),
        ] {
            for modified in [false, true] {
                let mut app = merging_app();
                refresh_during(&mut app, vec![file(b"M ", "a")], merge);
                app.update(Message::Core(Event::ConflictsResolved(stopped_at(
                    Operation::Merge,
                ))));
                if modified {
                    key(&mut app, "<enter>");
                    app.update(unstaged_found(&["a"]));
                }
                assert_eq!(confirm_title(&app), Some("Continue"));
                refresh_during(&mut app, files.clone(), operation);
                assert_eq!(
                    app.popups.shown().is_some(),
                    offers,
                    "{files:?} {operation:?}"
                );
            }
        }
    }

    #[test]
    fn stops_offering_to_continue_a_rebase_continued_to_another_stop() {
        let mut app = merging_app();
        refresh_during(&mut app, vec![file(b"M ", "a")], Some(Operation::Rebase));
        app.update(Message::Core(Event::ConflictsResolved(stopped_at(
            Operation::Rebase,
        ))));
        assert_eq!(confirm_title(&app), Some("Continue"));
        app.update(Message::Core(Event::Refreshed(Ok(Box::new(Snapshot {
            stop: Some(Stop {
                at: "edit".into(),
                ..stopped_at(Operation::Rebase)
            }),
            ..empty_snapshot(vec![file(b" M", "a")])
        })))));
        assert_eq!(app.popups.shown(), None);
    }

    #[test]
    fn stops_warning_of_an_aborted_merge_once_its_rebase_has_moved_on() {
        let rebase = Some(Operation::Rebase);
        for (before, after, operation, warns) in [
            (b"M ", b"M ", rebase, true),
            (b"UU", b"UU", rebase, true),
            (b"M ", b"UU", rebase, false),
            (b"M ", b"M ", None, false),
        ] {
            let mut app = merging_app();
            refresh_during(&mut app, vec![file(before, "a")], rebase);
            app.aborted_merge = Some("Merge branch 'topic'".into());
            key(&mut app, "m");
            key(&mut app, "c");
            assert_eq!(confirm_title(&app), Some("Continue"));
            refresh_during(&mut app, vec![file(after, "a")], operation);
            assert_eq!(
                app.popups.shown().is_some(),
                warns,
                "{after:?} {operation:?}"
            );
        }
    }

    #[test]
    fn shows_the_files_of_a_commit_as_it_is_once_rewritten() {
        let mut app = commit_files_app();
        let amended = [("c1", "new1")];
        let effects = refresh_commits(&mut app, &["new0", "moved", "new1", "c2"], &amended);
        let reload = Effect::Core(Command::LoadCommitFiles {
            id: 2,
            hash: "new1".into(),
            since: None,
        });
        assert!(effects.contains(&reload), "{effects:?}");
        let files = || Ok(changes("c2", vec![file(b"M ", "file2")]));
        files_read(&mut app, "new1", files());
        let shown = |app: &App| {
            app.commit_files
                .as_ref()
                .map(|shown| (shown.hash.clone(), shown.files.files().len()))
        };
        assert_eq!(shown(&app), Some(("new1".into(), 1)));
        assert_eq!(app.list(Panel::Commits).map(|list| list.selected), Some(0));

        refresh_commits(&mut app, &["unrelated"], &amended);
        assert_eq!(shown(&app), Some(("new1".into(), 1)), "dropped");
        refresh_commits(&mut app, &["newer1"], &[("new1", "newer1")]);
        key(&mut app, "<esc>");
        files_read(&mut app, "newer1", files());
        assert_eq!(shown(&app), None, "closed meanwhile");
    }
}
