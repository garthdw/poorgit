//! Committing, rebasing, and the lists of commits.

use std::collections::HashSet;
use std::ops::RangeInclusive;

use poorgit_config::{Log, LogOrder, ScreenMode, ShowGraph};
use poorgit_core::amended::{self, MarkedBase};
use poorgit_core::pull_requests::commit_page;
use poorgit_core::rules::{self, CommitRules};
use poorgit_core::{
    Change, Command, CommitOp, FixupsOf, PatchOp, RebaseFailure, RebaseOp, Source, Unfinished,
    wording,
};
use poorgit_git::bstr::BString;
use poorgit_git::{
    AuthorChange, Commit as GitCommit, Destination, DiscardLoss, File, FixupBase, Operation,
    OperationStep, Stop, TodoChange, TodoCommand, refs_at, short_hash, undo,
};
use ratatui::layout::Position;

use super::changes::{commit_status, in_footer, rebase_status};
use super::keys::ViewKey;
use super::mouse::Drag;
use super::patching::FilesFor;
use super::popups::menu_items;
use super::{
    Action, App, BranchAction, BranchCommits, CONFLICTS, CommitRow, CommitsTab, Copied, CopyAction,
    DiffAction, Effect, FIND_FIXUP_BASE, LOAD_ALL_COMMITS_MARGIN, Mode, PullRequestAction,
    TagAction, View, abort_title, first_row_shown, options_titles,
};
use crate::autoscroll::Autoscroll;
use crate::commits::{self, CommitList};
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

/// What a key does to make a commit, or with the selected ones.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CommitAction {
    Create,
    CreateWithoutHooks,
    CreateInEditor,
    AmendLast,
    FindFixupBase,
    OpenFiles,
    /// Offers to check out the selected commit, or a branch at it.
    Checkout,
    Copy,
    Paste,
    ResetCopied,
    Revert,
    OpenInBrowser,
    /// How the commits are listed.
    LogOptions,
    BisectOptions,
}

impl CommitAction {
    pub(super) fn description(self) -> &'static str {
        match self {
            CommitAction::Create => "Commit",
            CommitAction::CreateWithoutHooks => "Commit changes without pre-commit hook",
            CommitAction::AmendLast => "Amend last commit",
            CommitAction::CreateInEditor => "Commit changes using git editor",
            CommitAction::FindFixupBase => FIND_FIXUP_BASE,
            CommitAction::OpenFiles => "View files",
            CommitAction::Checkout => "Checkout",
            CommitAction::Copy => "Copy (cherry-pick)",
            CommitAction::Paste => "Paste (cherry-pick)",
            CommitAction::ResetCopied => "Reset copied (cherry-picked) commits selection",
            CommitAction::Revert => "Revert",
            CommitAction::OpenInBrowser => "Open commit in browser",
            CommitAction::LogOptions => "View log options",
            CommitAction::BisectOptions => "View bisect options",
        }
    }
}

/// What a key does that rewrites commits.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RebaseAction {
    SquashDown,
    Fixup,
    Edit,
    Drop,
    Pick,
    Options,
    Reword,
    RewordInEditor,
    SetFixupMessage,
    CreateFixupCommit,
    SquashAbove,
    MoveDown,
    MoveUp,
    AmendTo,
    AmendAttribute,
    QuickStart,
    MarkBase,
}

impl RebaseAction {
    pub(super) fn description(self) -> &'static str {
        match self {
            RebaseAction::AmendAttribute => "Amend commit attribute",
            RebaseAction::Drop => "Drop",
            RebaseAction::SquashDown => "Squash",
            RebaseAction::Fixup => "Fixup",
            RebaseAction::Edit => "Edit (start interactive rebase)",
            RebaseAction::Pick => "Pick",
            RebaseAction::Options => "View merge/rebase options",
            RebaseAction::Reword => "Reword",
            RebaseAction::RewordInEditor => "Reword with editor",
            RebaseAction::SetFixupMessage => "Set fixup message",
            RebaseAction::CreateFixupCommit => "Create fixup commit",
            RebaseAction::SquashAbove => "Apply fixup commits",
            RebaseAction::MoveDown => "Move commit down one",
            RebaseAction::MoveUp => "Move commit up one",
            RebaseAction::AmendTo => "Amend",
            RebaseAction::QuickStart => "Start interactive rebase",
            RebaseAction::MarkBase => "Mark as base commit for rebase",
        }
    }
}

impl App {
    pub(super) fn act_on_commit(&mut self, action: CommitAction) -> Vec<Effect> {
        match action {
            CommitAction::Create => return self.commit(Commit::Message { skip_hooks: false }),
            CommitAction::CreateWithoutHooks => {
                return self.commit(Commit::Message { skip_hooks: true });
            }
            CommitAction::CreateInEditor => return self.commit(Commit::InEditor),
            CommitAction::FindFixupBase => return vec![Effect::Core(Command::FindFixupBase)],
            CommitAction::AmendLast => return self.amend_last_commit(),
            CommitAction::OpenFiles => return self.open_commit_files(),
            CommitAction::Checkout => self.offer_commit_checkout(),
            CommitAction::OpenInBrowser => return self.open_commit_in_browser(),
            CommitAction::LogOptions => self.open_log_menu(),
            CommitAction::BisectOptions => return self.open_bisect_menu(),
            CommitAction::Copy => self.copy_commits(),
            CommitAction::Paste => self.paste_commits(),
            CommitAction::ResetCopied => self.copied = Copied::default(),
            CommitAction::Revert => return self.revert_commits(),
        }
        vec![]
    }

    pub(super) fn act_on_rebase(&mut self, action: RebaseAction) -> Vec<Effect> {
        match action {
            RebaseAction::SquashDown
            | RebaseAction::Fixup
            | RebaseAction::Edit
            | RebaseAction::Drop
            | RebaseAction::Pick => return self.rebase_commit(action),
            RebaseAction::Reword | RebaseAction::RewordInEditor => {
                return self.reword(action == RebaseAction::RewordInEditor);
            }
            RebaseAction::MoveDown | RebaseAction::MoveUp => {
                return self.move_commit(action == RebaseAction::MoveDown);
            }
            RebaseAction::SetFixupMessage => return self.set_fixup_message(),
            RebaseAction::CreateFixupCommit => self.open_fixup_menu(),
            RebaseAction::SquashAbove => return self.squash_above(),
            RebaseAction::AmendTo => return self.amend_to(),
            RebaseAction::QuickStart => return self.quick_start_rebase(),
            RebaseAction::Options => return self.open_rebase_options(),
            RebaseAction::AmendAttribute => return self.amend_attribute(),
            RebaseAction::MarkBase => self.mark_rebase_base(),
        }
        vec![]
    }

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
            self.panels.commits.listed.list.collapse_to_top();
        }
        if let RebaseOp::Onto(_) = &op
            && matches!(result, Ok(()) | Err(RebaseFailure::Conflicts { .. }))
        {
            self.marked_base = None;
        }
        let (len, height) = (
            self.panels.commits.listed.items.len(),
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
                    self.panels.branches.list = ListState::default();
                }
                if let RebaseOp::Move { by, .. } | RebaseOp::MoveTodos { by, .. } = op {
                    self.panels.commits.listed.list.shift(by, len, height);
                }
                if let RebaseOp::DeleteUpdateRefs { references, .. } = &op {
                    self.panels
                        .commits
                        .listed
                        .list
                        .shrink_range(references.len());
                }
                // The lines taken out of the commit are gone from its diff.
                if self.main_focused()
                    && matches!(
                        &op,
                        RebaseOp::Patch {
                            op: PatchOp::Remove,
                            ..
                        }
                    )
                {
                    self.diffs.carry_on_from(self.current_pane(), None);
                }
                // As lazygit, pasted commits are no longer marked once the paste lands;
                // one that stopped for conflicts leaves them, to paste again if aborted.
                if matches!(op, RebaseOp::CherryPick(_)) {
                    self.copied.pasted = true;
                }
                // As lazygit's `CheckMergeOrRebaseAndSelectHeadCommit`.
                if matches!(op, RebaseOp::Merge { .. } | RebaseOp::SquashMerge { .. }) {
                    self.panels.commits.listed.list.select_only(0, len, height);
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
            undo::redo(&self.panels.reflog.items)
        } else {
            undo::undo(&self.panels.reflog.items)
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
    pub(super) fn rebase_commit(&mut self, action: RebaseAction) -> Vec<Effect> {
        let range = self.panels.commits.listed.list.selected_range();
        let command = rebase_command(action);
        let edit = |flag: &str| self.commit_rules().edit_op(&range, command, flag);
        let op = match edit("") {
            Ok(op) => op,
            Err(refused) => return self.refuse(refused),
        };
        let commits = self
            .panels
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
            self.repository.aborted_merge().map_or_else(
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
            &self.panels.reflog.items,
            self.operation(),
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
        let shown = self.panels.commit_files.as_ref()?;
        let branch = self.branch_worked_on();
        let is_followed = shown.can_rebase && branch.is_some() && branch == shown.branch.as_deref();
        let becomes = amended::version_among(
            &self.all_commits().listed.items,
            &self.panels.reflog.items,
            &shown.hash,
        )
        .filter(|hash| is_followed && *hash != shown.hash);
        let shown = self.panels.commit_files.as_mut()?;
        shown.becomes.clone_from(&becomes);
        Some(self.load_files(becomes?, None, FilesFor::Reload))
    }

    /// lazygit's reword: the selected commit's message to edit in the commit message popup, or
    /// in git's editor.
    pub(super) fn reword(&mut self, in_editor: bool) -> Vec<Effect> {
        let Some(commit) = self
            .panels
            .commits
            .listed
            .items
            .get(self.panels.commits.listed.list.selected)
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
        let range = self.panels.commits.listed.list.selected_range();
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
        self.current_branch().or(self.repository.rebased_branch())
    }

    /// The branches of the stack below the checked-out one at each commit, which a rebase moves:
    /// none unless `rebase.updateRefs` is set, nor while something is under way.
    pub fn update_ref_branches(&self) -> Vec<Vec<String>> {
        if !self.repository.updates_refs() || self.operation().is_some() {
            return Vec::new();
        }
        poorgit_git::update_ref_branches(
            &self.panels.commits.listed.items,
            &self.panels.branches.items,
            self.current_branch(),
            &self.config.git.main_branches,
            &self.panels.worktrees.items,
        )
    }

    /// lazygit's set-fixup-message menu, for a fixup todo of the rebase under way.
    pub(super) fn set_fixup_message(&mut self) -> Vec<Effect> {
        let selected = self.panels.commits.listed.list.selected;
        if let Some(refused) = self.commit_rules().set_fixup_message(selected) {
            return self.refuse(refused);
        }
        let Some(commit) = self.panels.commits.listed.selected() else {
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
        CommitRules::new(&self.panels.commits.listed.items, self.operation())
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
        } else if self.panels.filtering.is_some() {
            Some(Mode::Filtering)
        } else if self.marked_base.is_some() {
            Some(Mode::MarkedBase)
        } else if !self.copied.shown().is_empty() {
            Some(Mode::Copied)
        } else {
            self.operation()
                .filter(|_| !self.is_rebasing())
                .map(Mode::Stopped)
                .or(self.repository.bisect().map(|_| Mode::Bisecting))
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
            .files_to_discard_before_abort(operation, self.panels.files.tree.files());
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
        let from = self.view(self.panels.focused);
        if self.copied.from != Some(from) || self.copied.pasted {
            self.copied = Copied {
                from: Some(from),
                ..Copied::default()
            };
        }
        fn commits(listed: &Listed<GitCommit>) -> (Vec<&String>, Vec<&String>) {
            let hashes: Vec<&String> = listed.items.iter().map(|commit| &commit.hash).collect();
            let selected = hashes.get(listed.list.selected_range());
            (hashes.clone(), selected.unwrap_or_default().to_vec())
        }
        let (hashes, selected) = match from {
            View::Reflog => (
                self.panels
                    .reflog
                    .items
                    .iter()
                    .map(|entry| &entry.hash)
                    .collect(),
                self.panels
                    .reflog
                    .selected()
                    .map(|entry| &entry.hash)
                    .into_iter()
                    .collect(),
            ),
            view => (self.commits_in(view))
                .map(|list| commits(&list.listed))
                .unwrap_or_default(),
        };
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
        let range = self.panels.commits.listed.list.selected_range();
        if let Some(refused) = self.commit_rules().revert(&range) {
            return self.refuse(refused);
        }
        let Some(commits) = self.panels.commits.listed.items.get(range) else {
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
        let range = self.panels.commits.listed.list.selected_range();
        if let Some(refused) = self.commit_rules().amend_attribute(&range) {
            return self.refuse(refused);
        }
        let Some(commits) = self.panels.commits.listed.items.get(range) else {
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
        let files = self.panels.files.tree.files();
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
                let (summary, description) = match self.popups.kept_message() {
                    Some(message) => message.clone(),
                    None if skip_hooks => (self.config.git.skip_hook_prefix.clone(), String::new()),
                    None => (String::new(), String::new()),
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
                // What is written in the editor can't be told apart from what was kept.
                self.popups.forget_message();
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
            View::Commits => &mut self.panels.commits,
            View::BranchCommits => &mut self.panels.branch_commits.as_mut()?.commits,
            _ => return None,
        };
        let len = commits.listed.len();
        let near_end = |limit: &mut usize| len >= *limit && row + LOAD_ALL_COMMITS_MARGIN > *limit;
        commits.limit.take_if(near_end)?;
        commits.listed.start_reading();
        match view {
            View::Commits if self.panels.filtering.is_some() => self.load_all_filtered(),
            View::Commits => Some(Effect::Core(Command::LoadAllCommits)),
            _ => self
                .panels
                .branch_commits
                .as_ref()
                .map(BranchCommits::reload),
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
            &self.panels.branches.items,
            branch,
            &self.config.git.main_branches,
            self.repository.updates_refs(),
        )
    }

    /// Starts dragging the selected commits from the pressed `row`, as the fork's
    /// `handleCommitDragPress`: only on the selection of the focused commits, and only of commits
    /// that can move, so that any other press is a click.
    pub(super) fn start_commit_drag(&mut self, row: usize) -> bool {
        let range = self.panels.commits.listed.list.selected_range();
        let (start, end) = (*range.start(), *range.end());
        let Some(commits) = self.panels.commits.listed.items.get(range.clone()) else {
            return false;
        };
        let movable = if self.operation().is_some() {
            self.commit_rules().move_commits(&range).is_none()
        } else {
            commits.iter().all(|commit| !commit.hash.is_empty())
        };
        if self.panels.focused != Panel::Commits
            || self.main_focused()
            || self.panels.filtering.is_some()
            || self.view(Panel::Commits) != View::Commits
            || !range.contains(&row)
            || !movable
        {
            return false;
        }
        let (min, max) = self.drag_bounds(start, end);
        self.drag = Some(Drag::Commits(CommitDrag {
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
        }));
        true
    }

    /// The highest and lowest places the commits from `start` to `end` can be dropped: anywhere,
    /// or mid-rebase among the todos around them, as the fork's `commitDragInsertionBounds`.
    fn drag_bounds(&self, start: usize, end: usize) -> (Destination, Destination) {
        let items = &self.panels.commits.listed.items;
        let at = |index| Destination {
            index,
            refs_above: 0,
        };
        if self.operation().is_none() {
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
            View::Commits => match &self.drag {
                Some(Drag::Commits(drag)) => Some(self.rows_while_dragging(drag)),
                _ => None,
            },
            View::BranchCommits => {
                let branch_commits = self.panels.branch_commits.as_ref()?;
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
        let len = self.panels.commits.listed.items.len();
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

    /// How many rows dragging commits adds at most. The commits panel keeps room for them even with
    /// none dragged, since its rows would otherwise move under the pointer.
    pub(super) fn rows_to_drag_among(&self) -> usize {
        // A panel this long has no room to keep, and finding the branches takes a while.
        if self.panels.commits.listed.items.len() >= self.height.into() {
            return 0;
        }
        let branches: usize = self.update_ref_branches().iter().map(Vec::len).sum();
        branches + 1
    }

    /// Where the commits of `drag` go if dropped with the pointer `pointer` rows below the
    /// commits panel's top, as the fork's `commitDragDestination`: above the row pointed at if
    /// it is above them, below it if below, `None` where they would stay where they are.
    fn drag_destination(&self, drag: &CommitDrag, pointer: isize) -> Option<Destination> {
        let stack = self.update_ref_branches();
        let rows = self.rows_while_dragging(drag);
        let first = first_row_shown(&rows, self.panels.commits.listed.list.offset);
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
        let Some(Drag::Commits(mut drag)) = self.drag.take() else {
            return vec![];
        };
        let inner = layout::inner(self.areas().panel(Panel::Commits));
        let pointer = isize::from(i16::try_from(position.y).unwrap_or(i16::MAX))
            - isize::from(i16::try_from(inner.y).unwrap_or(i16::MAX));
        let pressed = isize::try_from(drag.pressed).unwrap_or(isize::MAX)
            - isize::try_from(self.panels.commits.listed.list.offset).unwrap_or(0);
        drag.moved = true;
        drag.left_pressed_row |= pointer != pressed;
        drag.destination = self.drag_destination(&drag, pointer);
        let edges = (drag.min, drag.max, drag.destination);
        let tick = drag
            .autoscroll
            .update(pointer, usize::from(inner.height), |direction| {
                can_scroll_drag(edges, direction)
            });
        self.drag = Some(Drag::Commits(drag));
        tick.map(Effect::Autoscroll).into_iter().collect()
    }

    /// Scrolls the commits panel a row for the drag's autoscroll tick `generation`, as the fork's
    /// `handleCommitDragAutoscroll`, until there is nowhere further to drop them that way.
    pub(super) fn autoscroll_drag(&mut self, generation: u64) -> Vec<Effect> {
        let Some(Drag::Commits(mut drag)) = self.drag.take() else {
            return vec![];
        };
        let mut effects = Vec::new();
        if let Some(direction) = drag.autoscroll.direction(generation) {
            let (len, height) = (
                self.panels.commits.listed.items.len(),
                self.panel_height(Panel::Commits),
            );
            let before = self.panels.commits.listed.list.offset;
            if drag.can_scroll(direction) {
                self.panels
                    .commits
                    .listed
                    .list
                    .scroll(direction, len, height);
            }
            if self.panels.commits.listed.list.offset == before {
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
        self.drag = Some(Drag::Commits(drag));
        effects
    }

    /// Moves the dragged commits where they are dropped, as the fork's
    /// `handleCommitDragRelease`, finding them again in case a refresh moved them; released
    /// without moving, the commit pressed is selected, as a click would.
    pub(super) fn drop_commits(&mut self) -> Vec<Effect> {
        let Some(Drag::Commits(drag)) = self.drag.take() else {
            return vec![];
        };
        let (len, height) = (
            self.panels.commits.listed.items.len(),
            self.panel_height(Panel::Commits),
        );
        if !drag.moved {
            let list = &mut self.panels.commits.listed.list;
            list.select_only(drag.pressed, len, height);
            return self.show_selected_diff();
        }
        let Some(destination) = drag.destination else {
            return vec![];
        };
        // Where they are found only once, together, as they were dragged; else nothing is guessed.
        let mut found = (0..len).filter(|&start| {
            self.panels
                .commits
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
            self.panels.commits.listed.list.shift(moved, len, height);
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
        let shown = match (self.view(self.panels.focused), &self.panels.commit_files) {
            (View::Reflog, _) => self.panels.reflog.selected().map(|entry| {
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
            (view, _) => self.commits_in(view).and_then(|commits| {
                let selects_both_sides = view == View::BranchCommits
                    && (self.panels.branch_commits.as_ref())
                        .is_some_and(BranchCommits::selects_both_sides);
                let source = commit_range(&commits.listed)
                    .filter(|_| !selects_both_sides)
                    .or_else(|| Some(Source::Commit(self.selected_hash(view)?.to_owned())))?;
                // The filter of the log isn't of a pull request's commits.
                let paths = if view == View::ReviewCommits {
                    Vec::new()
                } else {
                    self.filtered_paths(commits)
                };
                Some((BString::default(), paths, source))
            }),
        };
        self.show_in_main(shown, renderer)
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
            bisect: self.repository.bisect(),
            shows_graph: match self.config.git.log.show_graph {
                _ if self.panels.filtering.is_some() => false,
                ShowGraph::Always => true,
                ShowGraph::Never => false,
                ShowGraph::WhenMaximised => self.panels.screen_mode != ScreenMode::Normal,
            },
            graph_symbols: self.graph_symbols,
        }
    }

    /// The commits that `view` lists, if it does.
    pub fn commits_in(&self, view: View) -> Option<&CommitList> {
        match view {
            View::Commits => Some(&self.panels.commits),
            View::BranchCommits => Some(&self.panels.branch_commits.as_ref()?.commits),
            View::ReviewCommits => Some(&self.reviews.files()?.commits),
            _ => None,
        }
    }

    /// Where the local commits that `view` lists start, below the remote ones, if they are of two
    /// branches that diverged.
    pub fn local_from(&self, view: View) -> Option<usize> {
        (self.panels.branch_commits.as_ref())
            .filter(|_| view == View::BranchCommits)?
            .local_from
    }

    /// The commit that `view` has selected, unless it is an update-ref or exec todo, which has
    /// none.
    fn selected_commit_in(&self, view: View) -> Option<&GitCommit> {
        (self.commits_in(view)?.listed.selected()).filter(|commit| !commit.hash.is_empty())
    }

    /// The commit selected of those of the branch.
    pub(super) fn selected_commit(&self) -> Option<&GitCommit> {
        self.selected_commit_in(View::Commits)
    }

    /// The hash of the commit, reflog entry or stash entry `view` has selected, whose files it
    /// can open.
    pub(super) fn selected_hash(&self, view: View) -> Option<&str> {
        let hash = match view {
            View::Reflog => &self.panels.reflog.selected()?.hash,
            View::Stash => &self.panels.stash.selected()?.0.hash,
            view => &self.selected_commit_in(view)?.hash,
        };
        Some(hash)
    }

    /// The hash and subject of the commit that `view` has selected, or the message of a reflog
    /// entry.
    pub(super) fn selected_commit_name(&self, view: View) -> Option<(&str, &str)> {
        let hash = self.selected_hash(view)?;
        let subject = match view {
            View::Reflog => &self.panels.reflog.selected()?.message,
            view => &self.selected_commit_in(view)?.subject,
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
        let Some(operation) = self.operation() else {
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

    /// Shows the branch's commits in their panel, closing a pull request whose commits it would
    /// list, and focuses it, changing the selection as `focus_side_panel_at` does.
    pub(super) fn focus_commits(
        &mut self,
        change: impl FnOnce(&mut ListState, usize, usize),
    ) -> Vec<Effect> {
        self.panels.commits_tab = CommitsTab::Commits;
        if self.lists_review_commits() {
            self.reviews.close_files();
        }
        if self.commit_files_in(Panel::Commits) {
            self.panels.commit_files = None;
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
        let hash = self.selected_hash(self.view(self.panels.focused));
        // Some todo items of a rebase have no commit.
        let Some(hash) = hash.filter(|hash| !hash.is_empty()) else {
            return vec![];
        };
        match commit_page(hash, &self.panels.remotes.items, &self.config.services) {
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
        let Some(Popup::CommitMessage(popup)) = self.popups.shown() else {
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
            MessageAction::Clear => self.popups.replace_message(""),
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
        self.popups.keep_message(popup.message());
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
            self.popups.replace_message(message);
            return;
        }
        self.popups.show_over(Popup::confirm(
            PASTE_MESSAGE,
            "Pasting will overwrite the current commit message, continue?",
            Confirmed::ReplaceMessage(message.to_owned()),
        ));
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
            Ok(()) => self.popups.forget_message(),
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
                Action::Rebase(RebaseAction::SquashDown),
                Some("Squash"),
            ),
            (
                &keys.commits.mark_commit_as_fixup,
                Action::Rebase(RebaseAction::Fixup),
                Some("Fixup"),
            ),
            (
                &keys.commits.rename_commit,
                Action::Rebase(RebaseAction::Reword),
                Some("Reword"),
            ),
            (
                &universal.remove,
                Action::Rebase(RebaseAction::Drop),
                Some("Drop"),
            ),
            (
                &universal.edit,
                Action::Rebase(RebaseAction::Edit),
                Some("Edit"),
            ),
            (
                &keys.commits.amend_to_commit,
                Action::Rebase(RebaseAction::AmendTo),
                Some("Amend"),
            ),
            (
                &universal.go_into,
                Action::Commit(CommitAction::OpenFiles),
                None,
            ),
            (
                &keys.commits.checkout_commit,
                Action::Commit(CommitAction::Checkout),
                None,
            ),
            (&universal.new, Action::Branch(BranchAction::New), None),
            (
                &keys.branches.move_commits_to_new_branch,
                Action::Branch(BranchAction::MoveCommitsToNew),
                None,
            ),
            (
                &keys.commits.tag_commit,
                Action::Tag(TagAction::TagCommit),
                None,
            ),
            (
                &keys.commits.open_pull_request_in_browser,
                Action::PullRequest(PullRequestAction::Open),
                None,
            ),
            (
                &keys.commits.rename_commit_with_editor,
                Action::Rebase(RebaseAction::RewordInEditor),
                None,
            ),
            (
                &keys.commits.set_fixup_message,
                Action::Rebase(RebaseAction::SetFixupMessage),
                None,
            ),
            (
                &keys.commits.create_fixup_commit,
                Action::Rebase(RebaseAction::CreateFixupCommit),
                None,
            ),
            (
                &keys.commits.squash_above_commits,
                Action::Rebase(RebaseAction::SquashAbove),
                None,
            ),
            (
                &keys.commits.move_down_commit,
                Action::Rebase(RebaseAction::MoveDown),
                None,
            ),
            (
                &keys.commits.move_up_commit,
                Action::Rebase(RebaseAction::MoveUp),
                None,
            ),
            (
                &keys.commits.start_interactive_rebase,
                Action::Rebase(RebaseAction::QuickStart),
                None,
            ),
            (
                &keys.commits.mark_commit_as_base_for_rebase,
                Action::Rebase(RebaseAction::MarkBase),
                None,
            ),
            (
                &keys.commits.view_reset_options,
                Action::Branch(BranchAction::ResetToSelected),
                Some("Reset"),
            ),
            (
                &keys.commits.cherry_pick_copy,
                Action::Commit(CommitAction::Copy),
                Some("Copy (cherry-pick)"),
            ),
            (
                &keys.commits.paste_commits,
                Action::Commit(CommitAction::Paste),
                None,
            ),
            (
                &keys.commits.revert_commit,
                Action::Commit(CommitAction::Revert),
                None,
            ),
            (
                &keys.commits.reset_commit_author,
                Action::Rebase(RebaseAction::AmendAttribute),
                None,
            ),
            (
                &keys.commits.reset_cherry_pick,
                Action::Commit(CommitAction::ResetCopied),
                None,
            ),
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
                &keys.commits.copy_commit_attribute_to_clipboard,
                Action::Copy(CopyAction::CommitMenu),
                None,
            ),
            (
                &keys.commits.open_in_browser,
                Action::Commit(CommitAction::OpenInBrowser),
                None,
            ),
            (
                &keys.commits.open_log_menu,
                Action::Commit(CommitAction::LogOptions),
                None,
            ),
            (
                &keys.commits.view_bisect_options,
                Action::Commit(CommitAction::BisectOptions),
                None,
            ),
        ];
        // As lazygit, the key picks a todo while rebasing, and pulls otherwise.
        if self.operation().is_some() {
            view_keys.push((
                &keys.commits.pick_commit,
                Action::Rebase(RebaseAction::Pick),
                None,
            ));
        }
        view_keys
    }

    pub(super) fn reflog_keys(&self) -> Vec<ViewKey<'_>> {
        let keys = &self.config.keybinding;
        let universal = &keys.universal;
        vec![
            (
                &keys.commits.checkout_commit,
                Action::Commit(CommitAction::Checkout),
                Some("Checkout"),
            ),
            (&universal.new, Action::Branch(BranchAction::New), None),
            (
                &universal.go_into,
                Action::Commit(CommitAction::OpenFiles),
                None,
            ),
            (
                &keys.commits.view_reset_options,
                Action::Branch(BranchAction::ResetToSelected),
                Some("Reset"),
            ),
            (
                &keys.commits.cherry_pick_copy,
                Action::Commit(CommitAction::Copy),
                Some("Copy (cherry-pick)"),
            ),
            (
                &keys.commits.reset_cherry_pick,
                Action::Commit(CommitAction::ResetCopied),
                None,
            ),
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
                &keys.commits.copy_commit_attribute_to_clipboard,
                Action::Copy(CopyAction::CommitMenu),
                None,
            ),
            (
                &keys.commits.open_in_browser,
                Action::Commit(CommitAction::OpenInBrowser),
                None,
            ),
            (
                &keys.commits.view_bisect_options,
                Action::Commit(CommitAction::BisectOptions),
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
pub(super) fn rebase_command(action: RebaseAction) -> TodoCommand {
    match action {
        RebaseAction::SquashDown => TodoCommand::Squash,
        RebaseAction::Fixup => TodoCommand::Fixup,
        RebaseAction::Edit => TodoCommand::Edit,
        RebaseAction::Drop => TodoCommand::Drop,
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
mod tests;
