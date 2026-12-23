//! Rebasing, merging, cherry-picking, reverting and applying custom patches.

use std::path::PathBuf;

use anyhow::{Context as _, Result};
use poorgit_config as config;
use poorgit_diff::CustomPatch;
use poorgit_git::bstr::{BStr, BString, ByteSlice};
use poorgit_git::{
    AuthorChange, DiscardLoss, Discards, FastForwardPreference, File, GitCommand, MergeVariant,
    Operation, OperationStep, PatchOp, PatchStep, Ran, RebaseOnto, RebaseStop, Repo, StashKind,
    TodoChange, TodoCommand, TodoEdit, TodoTarget, loses_more,
};
use poorgit_renderer::diff_options;

use crate::error_text;

/// A change to the commits through an interactive rebase.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RebaseOp {
    /// Starts an interactive rebase onto `base`, or from the root, changing its todos as `edit`
    /// says.
    Start {
        base: Option<String>,
        edit: TodoEdit,
    },
    /// Moves commits `down` or up by a rebase as `Start` is, after which they are `by` places down
    /// the commits panel, or up it if negative: none where they only go past a branch.
    Move {
        base: Option<String>,
        edit: TodoEdit,
        down: bool,
        by: isize,
    },
    /// Rebases the checked-out branch onto another.
    Onto(RebaseOnto),
    /// Changes the todos of the rebase under way.
    ChangeTodos(Vec<TodoChange>),
    /// Takes the changes to the files at `paths` out of commit `hash`, which a rebase stops at by
    /// `stop`.
    DiscardFromCommit {
        hash: String,
        stop: RebaseStop,
        paths: Vec<BString>,
    },
    /// Continues, skips or aborts what is under way.
    Step(Operation, OperationStep),
    /// Discards the unstaged changes of `files`, which git won't abort over, then aborts
    /// `operation`.
    DiscardAndAbort {
        operation: Operation,
        files: Vec<File>,
    },
    /// Merges `branch` into the checked-out branch as `variant` has it.
    Merge {
        branch: String,
        variant: MergeVariant,
    },
    /// Cherry-picks these commits, oldest first, onto the checked-out branch, stashing any changes
    /// to tracked files first, and popping them after.
    CherryPick(Vec<String>),
    /// Reverts these commits, newest first, stashing as `CherryPick` does.
    Revert(Vec<String>),
    /// Squash merges `branch` into the checked-out branch with `message`, and if `commit`,
    /// commits it.
    SquashMerge {
        branch: String,
        message: String,
        commit: bool,
    },
    /// Amends `attribute` in `target`'s commits.
    AmendAttribute {
        target: AmendTarget,
        attribute: AuthorChange,
    },
    /// Gives `HEAD`, commit `hash`, a new message.
    RewordHead {
        hash: String,
        summary: String,
        description: String,
    },
    /// Gives commit `hash`, which a rebase stops at by `stop`, a new message.
    Reword {
        hash: String,
        stop: RebaseStop,
        summary: String,
        description: String,
    },
    /// Rewords commit `hash` in git's editor, in a rebase onto `base` or from the root, which starts
    /// once the terminal is handed to it.
    RewordInEditor { base: Option<String>, hash: String },
    /// Commits the index as a fixup of `hash` and melds it in with a rebase onto `base`.
    AmendTo { base: Option<String>, hash: String },
    /// Melds the `fixup!` commits above commit `hash`, or above the root, into theirs.
    Autosquash(Option<String>),
    /// Moves todos of the rebase under way `by` places down the panel, or up it if negative.
    MoveTodos { targets: Vec<TodoTarget>, by: isize },
    /// Deletes the update-refs of `references` from the rebase under way, giving the commits
    /// of `changes` their command.
    DeleteUpdateRefs {
        references: Vec<String>,
        changes: Vec<TodoChange>,
    },
    /// Commits the index as a `fixup!` of commit `hash`, moving it `into_branch`.
    CreateFixup {
        hash: String,
        into_branch: Option<IntoBranch>,
    },
    /// Stages the files at `stage`, then continues what is under way.
    StageAndContinue {
        operation: Operation,
        stage: Vec<BString>,
    },
    /// Does `op` with `patch`.
    Patch { patch: CustomPatch, op: PatchOp },
    /// Takes the steps left once the conflicts a custom patch's move stopped for are resolved,
    /// staging `stage` first.
    Resume {
        stage: Vec<BString>,
        steps: Vec<PatchStep>,
    },
    /// Commits an `amend!` of commit `hash`, whose subject is `original_subject`, moving it
    /// `into_branch`.
    CreateAmend {
        hash: String,
        original_subject: String,
        summary: String,
        description: String,
        with_changes: bool,
        into_branch: Option<IntoBranch>,
    },
}

const REBASE_BRANCH: &str = "Rebase branch";

impl RebaseOp {
    /// The action this is for, as lazygit words it, once it has been found to lose nothing that
    /// isn't accepted.
    pub fn action(&self) -> &'static str {
        let changed = |changes: &[TodoChange]| -> &'static str {
            match changes
                .first()
                .map(|change| (change.command, change.flag.as_str()))
            {
                Some((TodoCommand::Drop, _)) => "Drop commit",
                Some((TodoCommand::Squash, _)) => "Squash commit down",
                Some((TodoCommand::Fixup, "-C")) => "Fixup commit (keep message)",
                Some((TodoCommand::Fixup, _)) => "Fixup commit",
                Some((TodoCommand::Edit, _)) => "Edit commit",
                Some((TodoCommand::Reword, _)) => "Reword commit",
                _ => REBASE_BRANCH,
            }
        };
        let step = |step: &OperationStep| match step {
            OperationStep::Continue => "Merge/Rebase: continue",
            OperationStep::Skip => "Merge/Rebase: skip",
            OperationStep::Abort => "Merge/Rebase: abort",
        };
        match self {
            Self::Start { edit, .. } => match edit {
                TodoEdit::Change(changes) | TodoEdit::Break(changes) if !changes.is_empty() => {
                    changed(changes)
                }
                TodoEdit::Break(_) => "Edit commit",
                TodoEdit::DropMerge(_) => "Drop commit",
                TodoEdit::MoveFixupDown { .. } => "Create fixup commit",
                _ => REBASE_BRANCH,
            },
            Self::ChangeTodos(changes) => changed(changes),
            Self::Step(_, operation_step) => step(operation_step),
            Self::DiscardAndAbort { .. } => step(&OperationStep::Abort),
            Self::StageAndContinue { .. } => step(&OperationStep::Continue),
            Self::Resume { steps, .. } if steps.first() == Some(&PatchStep::Skip) => {
                step(&OperationStep::Skip)
            }
            Self::Resume { .. } => step(&OperationStep::Continue),
            Self::Merge { .. } => "Merge",
            Self::SquashMerge { .. } => "Squash merge",
            Self::CherryPick(_) => "(Cherry-pick) paste commits",
            Self::Revert(_) => "Revert commit",
            Self::AmendAttribute { attribute, .. } => match attribute {
                AuthorChange::Reset => "Reset commit author",
                AuthorChange::Set(_) => "Set commit author",
                AuthorChange::AddCoAuthor(_) => "Add commit co-author",
            },
            Self::RewordHead { .. } | Self::Reword { .. } | Self::RewordInEditor { .. } => {
                "Reword commit"
            }
            Self::AmendTo { .. } => "Amend commit",
            Self::DiscardFromCommit { .. } => "Discard file changes",
            Self::Onto(_) => REBASE_BRANCH,
            Self::Autosquash(_) => "Squash all above fixup commits",
            Self::Move { down: true, .. } => "Move commit down",
            Self::MoveTodos { by, .. } if *by > 0 => "Move commit down",
            Self::Move { .. } | Self::MoveTodos { .. } => "Move commit up",
            Self::DeleteUpdateRefs { .. } => "Drop commit",
            Self::CreateFixup { .. } | Self::CreateAmend { .. } => "Create fixup commit",
            Self::Patch { op, .. } => match op {
                PatchOp::Apply { .. } => "Apply patch",
                PatchOp::Remove(_) => "Remove patch from commit",
                PatchOp::IntoIndex(_) => "Move patch into index",
                PatchOp::NewCommit { .. } | PatchOp::NewCommitBefore { .. } => {
                    "Move patch into new commit"
                }
                PatchOp::MoveDown(_) | PatchOp::MoveUp { .. } => "Move patch to selected commit",
            },
        }
    }
}

/// Where a new `fixup!` or `amend!` commit goes, as the fork of lazygit's
/// `moveFixupCommitToOwnerStackedBranch` has it: to the end of the stacked branch whose commit
/// it fixes, after its `head`, by a rebase onto `base`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IntoBranch {
    pub base: Option<String>,
    pub head: String,
}

/// The commits an attribute is amended in: `HEAD` alone, or `hashes`, oldest first, which a
/// rebase onto `base` stops at in turn.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AmendTarget {
    Head(String),
    Range {
        base: Option<String>,
        hashes: Vec<String>,
    },
}

/// How a branch would merge into the checked-out one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MergePlan {
    /// Whether the checked-out branch is an ancestor of the branch, so that it can fast-forward.
    pub can_fast_forward: bool,
    pub preference: FastForwardPreference,
}

/// Why a rebase, or a step of what is under way, stopped short.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RebaseFailure {
    /// It stopped for conflicts to be resolved, with these steps `left` to take once they are, as
    /// a custom patch's move has. `operation` is what is then under way: a merge, for one a
    /// rebase is making again, or nothing, for a patch applied once its rebase was done.
    Conflicts {
        operation: Option<Operation>,
        left: Vec<PatchStep>,
    },
    /// A step of a custom patch's move failed, with it and those after it `left` to take.
    StepFailed {
        error: String,
        left: Vec<PatchStep>,
    },
    /// It wasn't started, as it would lose these.
    WouldLose(Vec<DiscardLoss>),
    /// It was done, but as this says, the changes stashed around it weren't all put back.
    NotPutBack(String),
    Failed(String),
}

impl From<anyhow::Error> for RebaseFailure {
    fn from(error: anyhow::Error) -> Self {
        Self::Failed(error_text(error))
    }
}

const DISABLED_FOR_GPG: &str = "Feature not available for users using GPG.\n\nIf you are \
    using a passphrase agent (e.g. gpg-agent) so that you don't have to type your passphrase when \
    signing, you can enable this feature by adding\n\ngit:\n  overrideGpg: true\n\nto your \
    poorgit config file.";

/// Whether git signs, as `signs` says, where gpg asks for a passphrase in the terminal, as
/// lazygit's `NeedsGpgSubprocess`: not with `git.overrideGpg`, which says an agent has it.
pub fn signs_in_terminal(git: &config::Git, signs: impl FnOnce() -> Result<bool>) -> Result<bool> {
    Ok(!git.override_gpg && signs()?)
}

/// What git runs as the sequence editor: poorgit itself.
pub fn sequence_editor() -> Result<PathBuf> {
    std::env::current_exe().context("couldn't find poorgit's executable for git to run")
}

/// How `branch` would merge into the checked-out one.
pub fn plan_merge(repo: &Repo, git: &config::Git, branch: &str) -> Result<MergePlan> {
    Ok(MergePlan {
        can_fast_forward: repo.can_fast_forward_to(branch)?,
        preference: repo.fast_forward_preference(&git.merging.args),
    })
}

/// The main branch the checked-out one is based on, after checking that `branch` exists.
pub fn plan_rebase(repo: &Repo, git: &config::Git, branch: &str) -> Result<Option<String>> {
    repo.refs()?.ensure_has(branch)?;
    repo.base_branch("HEAD", &git.main_branches)
}

/// What `op` would lose for good.
pub fn rebase_losses(repo: &Repo, op: &RebaseOp) -> Result<Vec<DiscardLoss>> {
    let replaying = |base: &Option<String>| repo.replay_losses(base.as_deref(), None);
    match op {
        RebaseOp::Onto(rebase) => repo.rebase_onto_losses(rebase),
        RebaseOp::DiscardFromCommit { hash, stop, paths } => {
            repo.rebase_losses(hash, stop.base.as_deref(), paths)
        }
        RebaseOp::Start { base, edit } | RebaseOp::Move { base, edit, .. } => {
            repo.replay_losses(base.as_deref(), Some(edit))
        }
        RebaseOp::Reword { stop, .. } => replaying(&stop.base),
        RebaseOp::Patch { op, .. } => op
            .stop()
            .map_or_else(|| Ok(Vec::new()), |stop| replaying(&stop.base)),
        RebaseOp::Autosquash(commit) => {
            replaying(&commit.as_ref().map(|commit| format!("{commit}^")))
        }
        RebaseOp::RewordInEditor { base, .. }
        | RebaseOp::AmendAttribute {
            target: AmendTarget::Range { base, .. },
            ..
        }
        | RebaseOp::CreateAmend {
            with_changes: false,
            into_branch: Some(IntoBranch { base, .. }),
            ..
        } => replaying(base),
        RebaseOp::AmendTo { base, .. }
        | RebaseOp::CreateFixup {
            into_branch: Some(IntoBranch { base, .. }),
            ..
        }
        | RebaseOp::CreateAmend {
            into_branch: Some(IntoBranch { base, .. }),
            ..
        } => repo.amending_losses(base.as_deref()),
        RebaseOp::Merge { branch, .. } | RebaseOp::SquashMerge { branch, .. } => {
            repo.merge_losses(branch)
        }
        RebaseOp::CherryPick(hashes) => repo.cherry_pick_losses(hashes),
        RebaseOp::Revert(hashes) => repo.revert_losses(hashes),
        // These start no rebase.
        RebaseOp::ChangeTodos(_)
        | RebaseOp::MoveTodos { .. }
        | RebaseOp::DeleteUpdateRefs { .. }
        | RebaseOp::Step(..)
        | RebaseOp::StageAndContinue { .. }
        | RebaseOp::DiscardAndAbort { .. }
        | RebaseOp::Resume { .. }
        | RebaseOp::RewordHead { .. }
        | RebaseOp::AmendAttribute {
            target: AmendTarget::Head(_),
            ..
        }
        | RebaseOp::CreateFixup {
            into_branch: None, ..
        }
        | RebaseOp::CreateAmend {
            into_branch: None, ..
        } => Ok(Vec::new()),
    }
}

impl RebaseOp {
    /// Whether it was planned on the commits below `HEAD`, or the branch there, so that it isn't
    /// what the user chose once that has moved.
    pub(crate) fn plans_on_head(&self) -> bool {
        match self {
            Self::Start { .. }
            | Self::Move { .. }
            | Self::Onto(_)
            | Self::DiscardFromCommit { .. }
            | Self::Merge { .. }
            | Self::CherryPick(_)
            | Self::Revert(_)
            | Self::SquashMerge { .. }
            | Self::AmendAttribute { .. }
            | Self::RewordHead { .. }
            | Self::Reword { .. }
            | Self::RewordInEditor { .. }
            | Self::AmendTo { .. }
            | Self::Autosquash(_)
            | Self::CreateFixup { .. }
            | Self::CreateAmend { .. } => true,
            Self::Patch { op, .. } => !matches!(op, PatchOp::Apply { .. }),
            // These act on what is under way, whose `HEAD` moves as it goes.
            Self::ChangeTodos(_)
            | Self::Step(..)
            | Self::DiscardAndAbort { .. }
            | Self::MoveTodos { .. }
            | Self::DeleteUpdateRefs { .. }
            | Self::StageAndContinue { .. }
            | Self::Resume { .. } => false,
        }
    }
}

/// Does `op`, saying so with `started`, unless it would lose more than is `accepted`.
pub fn rebase(
    repo: &Repo,
    git: &config::Git,
    op: &RebaseOp,
    accepted: &[DiscardLoss],
    started: impl FnOnce(),
) -> Result<(), RebaseFailure> {
    let start = |base: &Option<String>, edit: &TodoEdit| {
        Ok(repo.rebase_command(&sequence_editor()?, base.as_deref(), edit)?)
    };
    // As lazygit's `DisabledForGPG`: these stop a rebase to commit at a commit, then continue,
    // and a commit git signs without the terminal fails partway where gpg asks for a passphrase.
    let steps = matches!(
        op,
        RebaseOp::Reword { .. }
            | RebaseOp::AmendAttribute {
                target: AmendTarget::Range { .. },
                ..
            }
            | RebaseOp::DiscardFromCommit { .. }
    ) || matches!(op, RebaseOp::Patch { op, .. } if !matches!(op, PatchOp::Apply { .. }));
    if steps && signs_in_terminal(git, || repo.signs_commits())? {
        return Err(RebaseFailure::Failed(DISABLED_FOR_GPG.to_owned()));
    }
    let losses = rebase_losses(repo, op)?;
    if loses_more(&losses, accepted) {
        return Err(RebaseFailure::WouldLose(losses));
    }
    started();
    match op {
        RebaseOp::Start { base, edit } | RebaseOp::Move { base, edit, .. } => {
            run_through(repo, start(base, edit)?)
        }
        RebaseOp::Onto(rebase) => {
            run_through(repo, repo.rebase_onto_command(&sequence_editor()?, rebase)?)
        }
        RebaseOp::ChangeTodos(changes) => Ok(repo.change_rebase_todos(changes)?),
        RebaseOp::MoveTodos { targets, by } => Ok(repo.move_rebase_todos(targets, *by)?),
        RebaseOp::Step(operation, OperationStep::Continue) => continue_operation(repo, *operation),
        RebaseOp::Step(operation, step) => {
            run_through(repo, repo.operation_command(*operation, *step))
        }
        RebaseOp::DiscardAndAbort { operation, files } => {
            let plan = repo.plan_discard(Discards::Unstaged, files, &[])?;
            repo.carry_out(&plan)?;
            run_through(
                repo,
                repo.operation_command(*operation, OperationStep::Abort),
            )
        }
        RebaseOp::CherryPick(hashes) => stashed_around(
            repo,
            "Auto-stashing changes for cherry-picking commits",
            || run_through(repo, repo.cherry_pick_command(hashes)?),
        ),
        RebaseOp::Revert(hashes) => {
            stashed_around(repo, "Auto-stashing changes for reverting commits", || {
                run_through(repo, repo.revert_command(hashes)?)
            })
        }
        RebaseOp::Merge { branch, variant } => {
            let merge = repo.merge_command(branch, *variant, &git.merging.args);
            run_through(repo, merge?)
        }
        // As lazygit's `SquashMerge`: the message goes in even if the merge stopped for
        // conflicts, for the commit that finishes it.
        RebaseOp::SquashMerge {
            branch,
            message,
            commit,
        } => {
            let merge = repo.merge_command(branch, MergeVariant::Squash, &git.merging.args);
            let merge = run_through(repo, merge?);
            repo.set_squash_message(message)?;
            merge?;
            if *commit {
                let finish =
                    repo.operation_command(Operation::SquashMerge, OperationStep::Continue);
                run_through(repo, finish)?;
            }
            Ok(())
        }
        RebaseOp::Patch {
            patch,
            op: PatchOp::Apply { reverse, stage },
        } => {
            let text = patch_text(repo, git, patch, *reverse)?;
            for path in stage {
                repo.stage_file(path.as_bytes().as_bstr())?;
            }
            Ok(repo.apply_patch(&text, *reverse)?)
        }
        RebaseOp::Patch { patch, op } => {
            let diffs = custom_patch_diffs(repo, git, patch)?;
            let forward = custom_patch_text(patch, &diffs, false)?;
            let reverse = custom_patch_text(patch, &diffs, true)?;
            run_patch_steps(repo, op.steps(&patch.commit, forward, reverse))
        }
        RebaseOp::DiscardFromCommit { hash, stop, paths } => {
            run_patch_steps(repo, Repo::discard_steps(hash, stop, paths))
        }
        RebaseOp::Resume { stage, steps } => {
            repo.stage_unstaged(stage)
                .map_err(|error| RebaseFailure::StepFailed {
                    error: error_text(error),
                    left: steps.clone(),
                })?;
            run_patch_steps(repo, steps.clone())
        }
        RebaseOp::StageAndContinue { operation, stage } => {
            repo.stage_unstaged(stage)?;
            continue_operation(repo, *operation)
        }
        RebaseOp::AmendAttribute { target, attribute } => match target {
            AmendTarget::Head(hash) => Ok(repo.amend_attribute_command(hash, attribute)?.run()?),
            // As lazygit's `GenericAmend`: stopped at each commit, it is `HEAD` to amend.
            AmendTarget::Range { base, hashes } => {
                let stop_at_each = TodoEdit::Change(
                    hashes
                        .iter()
                        .map(|hash| TodoChange::new(hash.clone(), TodoCommand::Edit))
                        .collect(),
                );
                run_through(repo, start(base, &stop_at_each)?)?;
                for hash in hashes {
                    repo.amend_attribute_command(hash, attribute)?.run()?;
                    continue_operation(repo, Operation::Rebase)?;
                }
                Ok(())
            }
        },
        RebaseOp::RewordHead {
            summary,
            description,
            ..
        } => Ok(repo.reword_head_command(summary, description).run()?),
        RebaseOp::Reword {
            stop,
            summary,
            description,
            ..
        } => ended(
            repo,
            repo.reword_commit(&sequence_editor()?, stop, summary, description),
        ),
        // Run in the terminal, now that there is nothing to ask.
        RebaseOp::RewordInEditor { .. } => Ok(()),
        RebaseOp::AmendTo { base, hash } => ended(
            repo,
            repo.amend_into_commit(&sequence_editor()?, base.as_deref(), hash),
        ),
        RebaseOp::Autosquash(commit) => {
            run_through(repo, repo.autosquash_command(commit.as_deref()))
        }
        RebaseOp::DeleteUpdateRefs {
            references,
            changes,
        } => Ok(repo
            .delete_update_ref_todos_command(&sequence_editor()?, references, changes)?
            .run()?),
        RebaseOp::CreateFixup { hash, into_branch } => {
            repo.fixup_commit_command(hash).run()?;
            move_into_branch(repo, into_branch.as_ref(), start)
        }
        RebaseOp::CreateAmend {
            original_subject,
            summary,
            description,
            with_changes,
            into_branch,
            ..
        } => {
            repo.amend_commit_command(original_subject, summary, description, *with_changes)
                .run()?;
            move_into_branch(repo, into_branch.as_ref(), start)
        }
    }
}

/// The custom patch's text, for `git apply`, or with `reverse`, `git apply --reverse`.
pub fn patch_text(
    repo: &Repo,
    git: &config::Git,
    patch: &CustomPatch,
    reverse: bool,
) -> Result<String> {
    let diffs = custom_patch_diffs(repo, git, patch)?;
    custom_patch_text(patch, &diffs, reverse)
}

/// Continues `operation` as lazygit's `GenericMergeOrRebaseAction` does, readying a cherry-pick
/// or revert of several commits so that git doesn't skip the commit it stopped before.
fn continue_operation(repo: &Repo, operation: Operation) -> Result<(), RebaseFailure> {
    let repeated = match operation {
        Operation::CherryPick | Operation::Revert => repo.repeat_current_sequencer_todo()?,
        Operation::Rebase => return ended(repo, repo.continue_rebase()),
        _ => None,
    };
    let continued = run_through(
        repo,
        repo.operation_command(operation, OperationStep::Continue),
    );
    if continued.is_err()
        && let Some(repeated) = repeated
    {
        repeated.undo()?;
    }
    continued
}

/// Runs `run` with the changes to tracked files stashed as `message`, if there are any, popping
/// them once it is done, as lazygit's paste and revert do, and leaving them for the user where it
/// stopped for conflicts.
fn stashed_around(
    repo: &Repo,
    message: &str,
    run: impl FnOnce() -> Result<(), RebaseFailure>,
) -> Result<(), RebaseFailure> {
    if !repo.has_changes_to_tracked_files()? {
        return run();
    }
    repo.stash_push(StashKind::Tracked, message)?;
    run()?;
    repo.unstash(message)
        .map_err(|error| RebaseFailure::NotPutBack(error_text(error)))
}

/// Moves the commit just made, `HEAD`, to the end of the stacked branch `into_branch` names.
fn move_into_branch(
    repo: &Repo,
    into_branch: Option<&IntoBranch>,
    start: impl Fn(&Option<String>, &TodoEdit) -> Result<GitCommand, RebaseFailure>,
) -> Result<(), RebaseFailure> {
    let Some(into_branch) = into_branch else {
        return Ok(());
    };
    let fixup = repo.head_hash()?;
    let edit = TodoEdit::MoveFixupDown {
        original: into_branch.head.clone(),
        fixup,
        change_to_fixup: false,
    };
    run_through(repo, start(&into_branch.base, &edit)?)
}

fn run_patch_steps(repo: &Repo, mut steps: Vec<PatchStep>) -> Result<(), RebaseFailure> {
    match repo.run_patch_steps(sequence_editor, &mut steps) {
        Ok(Ran::Done) => Ok(()),
        Ok(Ran::Conflicts) => Err(stopped_for_conflicts(repo, steps)),
        Err(error) => Err(RebaseFailure::StepFailed {
            error: error_text(error),
            left: steps,
        }),
    }
}

/// The diff in its commit of each of the custom patch's files.
fn custom_patch_diffs(repo: &Repo, git: &config::Git, patch: &CustomPatch) -> Result<Vec<String>> {
    let paths: Vec<&BStr> = patch
        .files()
        .map(|path| path.as_bytes().as_bstr())
        .collect();
    repo.commit_plain_diffs(&patch.commit, &paths, &diff_options(None, git))
}

/// The custom patch's text, for `git apply`, or with `reverse`, `git apply --reverse`: each of
/// its files' part of that file's diff among `diffs`.
fn custom_patch_text(patch: &CustomPatch, diffs: &[String], reverse: bool) -> Result<String> {
    let mut text = String::new();
    for (path, diff) in patch.files().zip(diffs) {
        let file_patch = patch.file_patch(path, diff, reverse).with_context(|| {
            format!(
                "{path} has changed in {} since the patch was built",
                patch.commit
            )
        })?;
        text.push_str(&file_patch);
    }
    anyhow::ensure!(
        !text.is_empty(),
        "Patch is still empty. Add some files or lines to your patch first."
    );
    Ok(text)
}

/// Runs `command`, a rebase or a step of what is under way, through to the conflicts it may
/// stop for.
fn run_through(repo: &Repo, command: GitCommand) -> Result<(), RebaseFailure> {
    ended(repo, repo.run_to_conflicts(command))
}

fn ended(repo: &Repo, ran: Result<Ran>) -> Result<(), RebaseFailure> {
    match ran {
        Ok(Ran::Done) => Ok(()),
        Ok(Ran::Conflicts) => Err(stopped_for_conflicts(repo, Vec::new())),
        Err(error) => Err(error.into()),
    }
}

fn stopped_for_conflicts(repo: &Repo, left: Vec<PatchStep>) -> RebaseFailure {
    RebaseFailure::Conflicts {
        operation: repo.operation(),
        left,
    }
}

#[cfg(test)]
mod tests {
    use poorgit_git::PatchText;
    use poorgit_git::test_support::{git, repo_with};
    use pretty_assertions::assert_eq;

    use super::*;

    /// A repository whose `file1` each commit writes anew, so that they conflict once one below
    /// them changes.
    struct Conflicting {
        dir: tempfile::TempDir,
        repo: Repo,
    }

    impl Conflicting {
        fn new() -> Result<Self> {
            let (dir, _) = repo_with("base\n", "base\n")?;
            git(dir.path(), &["config", "user.name", "poorgit"])?;
            git(dir.path(), &["config", "user.email", "poorgit@example.com"])?;
            let repo = Repo::open(dir.path())?;
            Ok(Self { dir, repo })
        }

        fn git(&self, args: &[&str]) -> Result<String> {
            git(self.dir.path(), args)
        }

        fn commit(&self, name: &str) -> Result<()> {
            std::fs::write(self.dir.path().join("file1"), name)?;
            self.git(&["commit", "-q", "-am", name])?;
            Ok(())
        }

        /// Starts a rebase onto `base` whose todos `perl` edits.
        fn start_rebase(&self, base: &str, perl: &str) -> Result<()> {
            let editor = format!("sequence.editor=perl -ni -e '{perl}; print'");
            self.git(&["-c", &editor, "rebase", "-i", "--rebase-merges", base])?;
            Ok(())
        }

        fn step(&self, operation: Operation, step: OperationStep) -> Result<(), RebaseFailure> {
            let op = RebaseOp::Step(operation, step);
            rebase(&self.repo, &config::Git::default(), &op, &[], || ())
        }
    }

    fn conflicts(operation: Operation) -> Result<(), RebaseFailure> {
        Err(RebaseFailure::Conflicts {
            operation: Some(operation),
            left: Vec::new(),
        })
    }

    #[test]
    fn refuses_to_abort_over_what_replaced_a_file() -> Result<()> {
        let (dir, _) = repo_with("base\n", "base\n")?;
        let path = dir.path();
        let commit = |name: &str, contents: &str| -> Result<()> {
            std::fs::write(path.join(name), contents)?;
            git(path, &["add", "."])?;
            git(path, &["commit", "-q", "-m", name])?;
            Ok(())
        };
        commit("merged", "base\n")?;
        git(path, &["switch", "-q", "-c", "topic"])?;
        commit("merged", "topic\n")?;
        commit("file1", "topic\n")?;
        git(path, &["switch", "-q", "main"])?;
        commit("file1", "main\n")?;
        assert!(git(path, &["merge", "topic"]).is_err());
        std::fs::remove_file(path.join("merged"))?;
        std::fs::create_dir(path.join("merged"))?;
        std::fs::write(path.join("merged/mine"), "mine\n")?;

        let repo = Repo::open(path)?;
        let mut files = repo.status(50)?;
        files.retain(|file| &file.short_status == b"MD");
        let abort = RebaseOp::DiscardAndAbort {
            operation: Operation::Merge,
            files,
        };
        assert!(rebase(&repo, &config::Git::default(), &abort, &[], || ()).is_err());
        assert!(path.join("merged/mine").exists());
        Ok(())
    }

    #[test]
    fn stops_for_a_merge_in_a_rebase_and_then_for_the_rebase_itself() -> Result<()> {
        let stopped = Conflicting::new()?;
        stopped.commit("older")?;
        stopped.git(&["switch", "-q", "-c", "topic", "HEAD~1"])?;
        stopped.commit("topic")?;
        stopped.git(&["switch", "-q", "main"])?;
        assert!(stopped.git(&["merge", "topic"]).is_err());
        stopped.commit("merge")?;
        stopped.commit("newer")?;
        let head = stopped.repo.head_hash()?;
        stopped.start_rebase("HEAD~3", "s/^pick (.* older)$/edit $1/")?;
        stopped.git(&["commit", "-q", "--amend", "-m", "reworded"])?;

        let go_on = || stopped.step(Operation::Rebase, OperationStep::Continue);
        assert_eq!(go_on(), conflicts(Operation::Merge));
        assert_eq!(stopped.step(Operation::Merge, OperationStep::Abort), Ok(()));
        assert_eq!(stopped.repo.operation(), Some(Operation::Rebase));
        assert_eq!(
            go_on(),
            conflicts(Operation::Rebase),
            "`newer`, without the merge"
        );
        assert_eq!(
            stopped.step(Operation::Rebase, OperationStep::Abort),
            Ok(())
        );
        assert_eq!(stopped.repo.operation(), None);
        assert_eq!(stopped.repo.head_hash()?, head);
        Ok(())
    }

    #[test]
    fn gives_back_a_patchs_steps_where_conflicts_arent_resolved_yet() -> Result<()> {
        let stopped = Conflicting::new()?;
        stopped.commit("dropped")?;
        stopped.commit("newer")?;
        assert!(
            stopped
                .start_rebase("HEAD~2", "next if / dropped$/")
                .is_err()
        );
        let steps = vec![PatchStep::Continue, PatchStep::StashPop(None)];
        let resume = RebaseOp::Resume {
            stage: Vec::new(),
            steps: steps.clone(),
        };
        let result = rebase(&stopped.repo, &config::Git::default(), &resume, &[], || ());
        assert!(
            matches!(&result, Err(RebaseFailure::StepFailed { left, .. }) if *left == steps),
            "{result:?}"
        );
        Ok(())
    }

    #[test]
    fn gives_back_a_patchs_steps_where_staging_fails() -> Result<()> {
        let stopped = Conflicting::new()?;
        stopped.git(&["config", "filter.broken.clean", "false"])?;
        stopped.git(&["config", "filter.broken.required", "true"])?;
        let attributes = stopped.dir.path().join(".git/info/attributes");
        std::fs::write(attributes, "file1 filter=broken")?;
        std::fs::write(stopped.dir.path().join("file1"), "changed")?;
        let steps = vec![PatchStep::Continue, PatchStep::StashPop(None)];
        let resume = RebaseOp::Resume {
            stage: vec!["file1".into()],
            steps: steps.clone(),
        };
        let result = rebase(&stopped.repo, &config::Git::default(), &resume, &[], || ());
        assert!(
            matches!(
                &result,
                Err(RebaseFailure::StepFailed { error, left })
                    if *left == steps && error.contains("clean filter 'broken' failed")
            ),
            "{result:?}"
        );
        Ok(())
    }

    #[test]
    fn stops_for_a_patch_that_conflicts_once_its_rebase_is_done() -> Result<()> {
        let stopped = Conflicting::new()?;
        stopped.commit("older\n")?;
        stopped.commit("newer\n")?;
        let patch = stopped.git(&["diff", "--no-color", "HEAD~2", "HEAD~1"])?;
        let resume = RebaseOp::Resume {
            stage: Vec::new(),
            steps: vec![PatchStep::Apply {
                patch: PatchText::Text(patch),
                reverse: false,
            }],
        };
        assert_eq!(
            rebase(&stopped.repo, &config::Git::default(), &resume, &[], || ()),
            Err(RebaseFailure::Conflicts {
                operation: None,
                left: Vec::new(),
            })
        );
        Ok(())
    }

    #[test]
    fn stops_for_a_cherry_pick_that_conflicts_again_once_continued() -> Result<()> {
        let stopped = Conflicting::new()?;
        stopped.git(&["switch", "-q", "-c", "topic"])?;
        stopped.commit("one")?;
        stopped.commit("two")?;
        stopped.git(&["switch", "-q", "main"])?;
        stopped.commit("ours")?;
        assert!(stopped.git(&["cherry-pick", "topic~2..topic"]).is_err());
        std::fs::write(stopped.dir.path().join("file1"), "resolved")?;
        stopped.git(&["add", "file1"])?;
        assert_eq!(
            stopped.step(Operation::CherryPick, OperationStep::Continue),
            conflicts(Operation::CherryPick)
        );
        Ok(())
    }

    #[test]
    fn refuses_rebases_that_commit_partway_where_git_signs_in_the_terminal() -> Result<()> {
        let (dir, repo) = repo_with("one\n", "two\n")?;
        git(dir.path(), &["commit", "-q", "-am", "two"])?;
        git(dir.path(), &["config", "commit.gpgSign", "true"])?;
        // Signing fails at once, whatever key the user's own config signs with.
        git(dir.path(), &["config", "gpg.format", "openpgp"])?;
        git(dir.path(), &["config", "gpg.program", "false"])?;
        let base = git(dir.path(), &["rev-parse", "HEAD~1"])?.trim().to_owned();
        let stop = RebaseStop {
            base: Some(base),
            edit: TodoEdit::Break(Vec::new()),
        };
        let reword = RebaseOp::Reword {
            hash: repo.head_hash()?,
            stop: stop.clone(),
            summary: "reworded".into(),
            description: String::new(),
        };
        let discard = RebaseOp::DiscardFromCommit {
            hash: repo.head_hash()?,
            stop,
            paths: vec!["file1".into()],
        };
        let refused = Err(RebaseFailure::Failed(DISABLED_FOR_GPG.to_owned()));
        assert_eq!(
            rebase(&repo, &config::Git::default(), &discard, &[], || ()),
            refused
        );
        assert_eq!(
            rebase(&repo, &config::Git::default(), &reword, &[], || ()),
            refused
        );
        let override_gpg = config::Git {
            override_gpg: true,
            ..config::Git::default()
        };
        assert_ne!(
            rebase(&repo, &override_gpg, &reword, &[], || ()),
            refused,
            "with git.overrideGpg, git is left to sign it"
        );
        Ok(())
    }

    #[test]
    fn starts_discarding_from_a_commit_once_it_loses_only_what_is_accepted() -> Result<()> {
        let (dir, repo) = repo_with("one\n", "two\n")?;
        git(dir.path(), &["config", "commit.gpgSign", "false"])?;
        git(dir.path(), &["commit", "-q", "-am", "two"])?;
        let base = git(dir.path(), &["rev-parse", "HEAD~1"])?.trim().to_owned();
        std::fs::write(dir.path().join("ignored"), "")?;
        git(dir.path(), &["add", "ignored"])?;
        git(dir.path(), &["commit", "-q", "-m", "added"])?;
        let hash = repo.head_hash()?;
        git(dir.path(), &["rm", "-q", "ignored"])?;
        git(dir.path(), &["commit", "-q", "-m", "deleted"])?;
        std::fs::write(dir.path().join("ignored"), "")?;
        std::fs::write(dir.path().join(".git/info/exclude"), "ignored")?;
        let losses = vec![DiscardLoss::Ignored(vec!["ignored".into()])];
        let discard = |accepted: &[DiscardLoss]| {
            let mut started = false;
            let op = RebaseOp::DiscardFromCommit {
                hash: hash.clone(),
                stop: RebaseStop {
                    base: Some(base.clone()),
                    edit: TodoEdit::Break(Vec::new()),
                },
                paths: vec!["ignored".into()],
            };
            let result = rebase(&repo, &config::Git::default(), &op, accepted, || {
                started = true
            });
            (result, started)
        };
        let would_lose = Err(RebaseFailure::WouldLose(losses.clone()));
        assert_eq!(discard(&[]), (would_lose, false));
        assert!(discard(&losses).1);
        Ok(())
    }

    #[test]
    fn finds_what_each_rebase_would_lose() -> Result<()> {
        let (dir, repo) = repo_with("one\n", "one\n")?;
        let path = dir.path();
        std::fs::write(path.join(".env"), "tracked\n")?;
        git(path, &["add", ".env"])?;
        git(path, &["commit", "-q", "-m", "tracked"])?;
        let base = Some(repo.head_hash()?);
        git(path, &["rm", "-q", "--cached", ".env"])?;
        git(path, &["commit", "-q", "-m", "ignored"])?;
        std::fs::write(path.join(".git/info/exclude"), ".env\n")?;
        let hash = repo.head_hash()?;
        std::fs::write(path.join("file1"), "staged\n")?;
        git(path, &["add", "file1"])?;
        std::fs::write(path.join("file1"), "two\n")?;
        let ignored = DiscardLoss::Ignored(vec![".env".into()]);
        let staged = DiscardLoss::Staged(vec!["file1".into()]);
        let edit = TodoEdit::Break(Vec::new());
        let stop = RebaseStop {
            base: base.clone(),
            edit: edit.clone(),
        };
        let (summary, description) = (String::new(), String::new());
        let amend_attribute = |target| RebaseOp::AmendAttribute {
            target,
            attribute: AuthorChange::Reset,
        };
        let patch = |op| RebaseOp::Patch {
            patch: CustomPatch::new(hash.clone(), true),
            op,
        };
        let into_branch = IntoBranch {
            base: base.clone(),
            head: hash.clone(),
        };
        let create_amend = |with_changes, moves: bool| RebaseOp::CreateAmend {
            hash: hash.clone(),
            original_subject: String::new(),
            summary: summary.clone(),
            description: description.clone(),
            with_changes,
            into_branch: moves.then(|| into_branch.clone()),
        };
        let stashing = [
            RebaseOp::Start {
                base: base.clone(),
                edit: edit.clone(),
            },
            RebaseOp::Move {
                base: base.clone(),
                edit,
                down: true,
                by: 1,
            },
            RebaseOp::Reword {
                hash: hash.clone(),
                stop: stop.clone(),
                summary: summary.clone(),
                description: description.clone(),
            },
            RebaseOp::RewordInEditor {
                base: base.clone(),
                hash: hash.clone(),
            },
            RebaseOp::Autosquash(None),
            RebaseOp::Autosquash(Some(hash.clone())),
            amend_attribute(AmendTarget::Range {
                base: base.clone(),
                hashes: Vec::new(),
            }),
            patch(PatchOp::Remove(stop.clone())),
            patch(PatchOp::IntoIndex(stop)),
            create_amend(false, true),
        ];
        for op in stashing {
            let losses = [ignored.clone(), staged.clone()];
            assert_eq!(rebase_losses(&repo, &op)?, losses, "{op:?}");
        }
        let committing = [
            RebaseOp::AmendTo {
                base: base.clone(),
                hash: hash.clone(),
            },
            RebaseOp::CreateFixup {
                hash: hash.clone(),
                into_branch: Some(into_branch.clone()),
            },
            create_amend(true, true),
            RebaseOp::CherryPick(base.iter().cloned().collect()),
            RebaseOp::Revert(vec![hash.clone()]),
        ];
        for op in committing {
            assert_eq!(
                rebase_losses(&repo, &op)?,
                std::slice::from_ref(&ignored),
                "{op:?}"
            );
        }
        for op in [
            RebaseOp::RewordHead {
                hash: hash.clone(),
                summary: summary.clone(),
                description: description.clone(),
            },
            RebaseOp::ChangeTodos(Vec::new()),
            RebaseOp::CreateFixup {
                hash: hash.clone(),
                into_branch: None,
            },
            amend_attribute(AmendTarget::Head(hash.clone())),
            patch(PatchOp::Apply {
                reverse: false,
                stage: Vec::new(),
            }),
            create_amend(false, false),
            create_amend(true, false),
        ] {
            assert_eq!(rebase_losses(&repo, &op)?, [], "{op:?}");
        }
        Ok(())
    }

    #[test]
    fn keeps_staged_changes_around_a_paste_or_revert() -> Result<()> {
        for reverts in [false, true] {
            let (dir, repo) = repo_with("one\n", "one\n")?;
            let path = dir.path();
            git(path, &["config", "user.name", "poorgit"])?;
            git(path, &["config", "user.email", "poorgit@example.com"])?;
            git(path, &["config", "commit.gpgSign", "false"])?;
            std::fs::write(path.join("file2"), "two\n")?;
            git(path, &["add", "."])?;
            git(path, &["commit", "-q", "-m", "two"])?;
            let hashes = vec![repo.head_hash()?];
            if !reverts {
                git(path, &["reset", "-q", "--hard", "HEAD~1"])?;
            }
            std::fs::write(path.join("file1"), "staged\n")?;
            git(path, &["add", "."])?;
            std::fs::write(path.join("file1"), "changed since\n")?;
            let op = if reverts {
                RebaseOp::Revert(hashes)
            } else {
                RebaseOp::CherryPick(hashes)
            };
            assert_eq!(
                rebase(&repo, &config::Git::default(), &op, &[], || ()),
                Ok(())
            );
            assert_eq!(git(path, &["show", ":file1"])?, "staged\n");
            let on_disk = std::fs::read_to_string(path.join("file1"))?;
            assert_eq!(on_disk, "changed since\n");
            assert_eq!(path.join("file2").exists(), !reverts);
        }
        Ok(())
    }

    #[test]
    fn pastes_or_reverts_in_a_clean_tree_leaving_the_stash() -> Result<()> {
        for reverts in [false, true] {
            let (dir, repo) = repo_with("one\n", "stashed earlier\n")?;
            let path = dir.path();
            git(path, &["config", "user.name", "poorgit"])?;
            git(path, &["config", "user.email", "poorgit@example.com"])?;
            git(path, &["config", "commit.gpgSign", "false"])?;
            git(path, &["stash", "push", "-q", "-m", "earlier"])?;
            std::fs::write(path.join("file2"), "two\n")?;
            git(path, &["add", "."])?;
            git(path, &["commit", "-q", "-m", "two"])?;
            let hashes = vec![repo.head_hash()?];
            if !reverts {
                git(path, &["reset", "-q", "--hard", "HEAD~1"])?;
            }
            let op = if reverts {
                RebaseOp::Revert(hashes)
            } else {
                RebaseOp::CherryPick(hashes)
            };
            assert_eq!(
                rebase(&repo, &config::Git::default(), &op, &[], || ()),
                Ok(())
            );
            assert_eq!(path.join("file2").exists(), !reverts);
            assert_eq!(git(path, &["status", "--porcelain"])?, "");
            assert_eq!(git(path, &["stash", "list"])?.lines().count(), 1);
        }
        Ok(())
    }

    #[test]
    fn pastes_beside_what_is_staged() -> Result<()> {
        for (staged, on_disk, is_kept) in [
            (["1", "staged"], "staged", false),
            (["1", "staged"], "staged\nand more", false),
            // On the line that the commit changes, so that it can't be staged again and would only
            // be in the stash.
            (["mine", "3"], "changed since", true),
        ] {
            let [first, third] = staged;
            let lines =
                |first: &str, third: &str| format!("{first}\n2\n{third}\n4\n5\n6\n7\n8\n9\n");
            let (dir, repo) = repo_with(&lines("1", "3"), &lines("1", "3"))?;
            let path = dir.path();
            git(path, &["config", "user.name", "poorgit"])?;
            git(path, &["config", "user.email", "poorgit@example.com"])?;
            git(path, &["config", "commit.gpgSign", "false"])?;
            std::fs::write(path.join("file1"), lines("pasted", "3"))?;
            git(path, &["commit", "-q", "-a", "-m", "two"])?;
            let hashes = vec![repo.head_hash()?];
            git(path, &["reset", "-q", "--hard", "HEAD~1"])?;
            std::fs::write(path.join("file1"), lines(first, third))?;
            git(path, &["add", "."])?;
            std::fs::write(path.join("file1"), lines("1", on_disk))?;
            let op = RebaseOp::CherryPick(hashes);
            let result = rebase(&repo, &config::Git::default(), &op, &[], || ());
            assert_eq!(result.is_err(), is_kept, "{on_disk}: {result:?}");
            assert!(
                matches!(result, Ok(()) | Err(RebaseFailure::NotPutBack(_))),
                "{on_disk}: {result:?}"
            );
            assert_eq!(git(path, &["log", "-1", "--format=%s"])?, "two\n");
            let merged = std::fs::read_to_string(path.join("file1"))?;
            assert_eq!(merged, lines("pasted", on_disk));
            assert_eq!(
                git(path, &["stash", "list"])?.lines().count(),
                usize::from(is_kept)
            );
        }
        Ok(())
    }
}
