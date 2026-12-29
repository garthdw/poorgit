//! Rebasing, merging, cherry-picking, reverting and applying custom patches.

use std::path::Path;

use anyhow::{Context as _, Result};
use poorgit_config as config;
use poorgit_diff::CustomPatch;
use poorgit_git::bstr::{BStr, BString, ByteSlice};
use poorgit_git::{
    AuthorChange, DiscardLoss, Discards, FastForwardPreference, File, GitCommand, MergeVariant,
    MoveTo, Operation, OperationStep, PatchStep, Ran, RebaseOnto, RebaseStop, Repo, Stop,
    TodoChange, TodoCommand, TodoEdit, TodoTarget, loses_more,
};
use poorgit_renderer::diff_options;

use crate::commits::CommitOp;
use crate::error_text;
use crate::rebase_plan::{Commits, IntoBranch};

/// A change to the commits, as the user chose it: the rebase that makes it, if it takes one, is
/// worked out when it is made.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RebaseOp {
    /// Drops, squashes, fixes up or stops at the commits of `hashes`, newest first, which follow
    /// one another, as their todos' `command` and `flag` do.
    Edit {
        hashes: Vec<String>,
        command: TodoCommand,
        flag: String,
    },
    /// Stops before the first of the checked-out branch's own commits.
    EditBranch,
    /// Moves the commits of `hashes`, newest first, which follow one another, `down` or up `to`
    /// somewhere else, after which they are `by` places down the list of commits, or up it if
    /// negative: none where they only go past a branch.
    Move {
        hashes: Vec<String>,
        to: MoveTo,
        down: bool,
        by: isize,
    },
    /// Rebases the checked-out branch onto another.
    Onto(RebaseOnto),
    /// Changes the todos of the rebase under way.
    ChangeTodos(Vec<TodoChange>),
    /// Takes the changes to the files at `paths` out of commit `hash`.
    DiscardFromCommit { hash: String, paths: Vec<BString> },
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
    /// Moves the commits of the checked-out branch that its upstream doesn't have to a new branch
    /// `name`, and checks it out: where they are, or cherry-picked onto `base`, stashing as
    /// `CherryPick` does.
    MoveCommits { name: String, base: Option<String> },
    /// Reverts these commits, newest first, stashing as `CherryPick` does.
    Revert(Vec<String>),
    /// Squash merges `branch` into the checked-out branch with `message`, either committing it or
    /// leaving the changes uncommitted.
    SquashMerge {
        branch: String,
        message: String,
        after: AfterSquashMerge,
    },
    /// Amends `attribute` in the commits of `hashes`, oldest first.
    AmendAttribute {
        hashes: Vec<String>,
        attribute: AuthorChange,
    },
    /// Gives commit `hash` a new message.
    Reword {
        hash: String,
        summary: String,
        description: String,
    },
    /// Rewords commit `hash` in git's editor, in the terminal, by a rebase unless it is `HEAD`.
    /// The editor starts with `message`, or with the one the commit has.
    RewordInEditor {
        hash: String,
        message: Option<String>,
    },
    /// Amends this commit with the index: `HEAD` in place, and another by melding a fixup in.
    AmendTo(String),
    /// Melds `fixup!` commits into theirs.
    Autosquash(FixupsOf),
    /// Moves todos of the rebase under way `by` places down the panel, or up it if negative.
    MoveTodos { targets: Vec<TodoTarget>, by: isize },
    /// Deletes the update-refs of `references` from the rebase under way, giving the commits
    /// of `changes` their command.
    DeleteUpdateRefs {
        references: Vec<String>,
        changes: Vec<TodoChange>,
    },
    /// Commits the index as a `fixup!` of this commit, at the end of the branch of the stack it is
    /// in, if any.
    CreateFixup(String),
    /// Stages the files at `stage`, then continues what is under way, if it is still at `stop`.
    StageAndContinue { stop: Stop, stage: Vec<BString> },
    /// Does `op` with `patch`.
    Patch { patch: CustomPatch, op: PatchOp },
    /// Takes the steps left once the conflicts a custom patch's move stopped for are resolved,
    /// staging `stage` first.
    Resume {
        stage: Vec<BString>,
        steps: Vec<PatchStep>,
    },
    /// Commits an `amend!` of commit `hash`, where `CreateFixup` would.
    CreateAmend {
        hash: String,
        summary: String,
        description: String,
        content: AmendContent,
    },
}

/// Whether a squash merge commits its changes or leaves them staged.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AfterSquashMerge {
    Commit,
    LeaveUncommitted,
}

/// Whether an `amend!` commit carries the staged changes or only the message.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AmendContent {
    MessageOnly,
    WithChanges,
}

/// Whether applying a custom patch applies it forwards or in reverse.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PatchDirection {
    Forward,
    Reverse,
}

/// Where a new commit created from a custom patch is placed relative to the original commit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CommitPlacement {
    After,
    Before,
}

/// What to do with the changes of a custom patch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PatchOp {
    /// Applies them to the index and working tree in `direction`, staging `stage` first.
    Apply {
        direction: PatchDirection,
        stage: Vec<String>,
    },
    /// Takes them out of their commit.
    Remove,
    /// Takes them out of their commit into the index, stashing any changes to tracked files around
    /// it.
    IntoIndex,
    /// Takes them out of their commit into a new one `placement` it.
    NewCommit {
        placement: CommitPlacement,
        summary: String,
        description: String,
    },
    /// Moves them into the commit of this hash.
    MoveTo(String),
}

/// Which commits to meld the `fixup!` commits of.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FixupsOf {
    /// The checked-out branch's own.
    Branch,
    /// This commit and those above it.
    Above(String),
}

const REBASE_BRANCH: &str = "Rebase branch";

impl RebaseOp {
    /// The action this is for, as lazygit words it, once it has been found to lose nothing that
    /// isn't accepted.
    pub fn action(&self) -> &'static str {
        let edited = |command: TodoCommand, flag: &str| match (command, flag) {
            (TodoCommand::Drop, _) => "Drop commit",
            (TodoCommand::Squash, _) => "Squash commit down",
            (TodoCommand::Fixup, "-C") => "Fixup commit (keep message)",
            (TodoCommand::Fixup, _) => "Fixup commit",
            (TodoCommand::Edit, _) => "Edit commit",
            (TodoCommand::Reword, _) => "Reword commit",
            _ => REBASE_BRANCH,
        };
        let step = |step: &OperationStep| match step {
            OperationStep::Continue => "Merge/Rebase: continue",
            OperationStep::Skip => "Merge/Rebase: skip",
            OperationStep::Abort => "Merge/Rebase: abort",
        };
        match self {
            Self::Edit { command, flag, .. } => edited(*command, flag),
            Self::EditBranch => "Edit commit",
            Self::ChangeTodos(changes) => changes
                .first()
                .map_or(REBASE_BRANCH, |change| edited(change.command, &change.flag)),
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
            Self::MoveCommits { .. } => "Move commits to new branch",
            Self::Revert(_) => "Revert commit",
            Self::AmendAttribute { attribute, .. } => match attribute {
                AuthorChange::Reset => "Reset commit author",
                AuthorChange::Set(_) => "Set commit author",
                AuthorChange::AddCoAuthor(_) => "Add commit co-author",
            },
            Self::Reword { .. } | Self::RewordInEditor { .. } => "Reword commit",
            Self::AmendTo(_) => "Amend commit",
            Self::DiscardFromCommit { .. } => "Discard file changes",
            Self::Onto(_) => REBASE_BRANCH,
            Self::Autosquash(_) => "Squash all above fixup commits",
            Self::Move { down: true, .. } => "Move commit down",
            Self::MoveTodos { by, .. } if *by > 0 => "Move commit down",
            Self::Move { .. } | Self::MoveTodos { .. } => "Move commit up",
            Self::DeleteUpdateRefs { .. } => "Drop commit",
            Self::CreateFixup(_) | Self::CreateAmend { .. } => "Create fixup commit",
            Self::Patch { op, .. } => match op {
                PatchOp::Apply { .. } => "Apply patch",
                PatchOp::Remove => "Remove patch from commit",
                PatchOp::IntoIndex => "Move patch into index",
                PatchOp::NewCommit { .. } => "Move patch into new commit",
                PatchOp::MoveTo(_) => "Move patch to selected commit",
            },
        }
    }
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

/// How `branch` would merge into the checked-out one.
pub fn plan_merge(repo: &Repo, git: &config::Git, branch: &str) -> Result<MergePlan> {
    Ok(MergePlan {
        can_fast_forward: repo.branches().can_fast_forward_to(branch)?,
        preference: repo.merge().fast_forward_preference(&git.merging.args),
    })
}

/// The main branch the checked-out one is based on, after checking that `branch` exists.
pub fn plan_rebase(repo: &Repo, git: &config::Git, branch: &str) -> Result<Option<String>> {
    repo.refs()?.ensure_has(branch)?;
    repo.branches().base_of("HEAD", &git.main_branches)
}

/// What an op comes to, worked out once, so that what runs is what the user accepted the losses of.
struct Plan<'run> {
    /// What it would lose for good.
    losses: Vec<DiscardLoss>,
    /// Whether it stops a rebase to commit at a commit, then continues.
    commits_partway: bool,
    run: Box<dyn FnOnce() -> Result<(), RebaseFailure> + 'run>,
}

impl<'run> Plan<'run> {
    fn new(
        losses: Vec<DiscardLoss>,
        run: impl FnOnce() -> Result<(), RebaseFailure> + 'run,
    ) -> Self {
        Self {
            losses,
            commits_partway: false,
            run: Box::new(run),
        }
    }

    /// Of an op that starts no rebase.
    fn losing_nothing(run: impl FnOnce() -> Result<(), RebaseFailure> + 'run) -> Self {
        Self::new(Vec::new(), run)
    }

    fn committing_partway(self) -> Self {
        Self {
            commits_partway: true,
            ..self
        }
    }
}

/// What ops are planned and run with.
#[derive(Clone, Copy)]
pub(crate) struct Runner<'run> {
    pub(crate) repo: &'run Repo,
    pub(crate) git: &'run config::Git,
    /// What git runs to change the todos, as `Settings::sequence_editor`.
    pub(crate) sequence_editor: Option<&'run Path>,
    /// Runs what needs the terminal.
    pub(crate) run_in_terminal: &'run dyn Fn(GitCommand) -> Result<(), String>,
    /// Commits as `Change::Commit` does.
    pub(crate) commit: &'run dyn Fn(&CommitOp) -> Result<(), String>,
}

impl<'run> Runner<'run> {
    /// Does `op`, saying so with `started`, unless it would lose more than is `accepted`.
    pub(crate) fn rebase(
        self,
        op: &RebaseOp,
        accepted: &[DiscardLoss],
        started: impl FnOnce(),
    ) -> Result<(), RebaseFailure> {
        let plan = self.plan(op)?;
        // As lazygit's `DisabledForGPG`: a commit git signs without the terminal fails partway
        // where gpg asks for a passphrase.
        if plan.commits_partway && signs_in_terminal(self.git, || self.repo.signs_commits())? {
            return Err(RebaseFailure::Failed(DISABLED_FOR_GPG.to_owned()));
        }
        if loses_more(&plan.losses, accepted) {
            return Err(RebaseFailure::WouldLose(plan.losses));
        }
        started();
        (plan.run)()
    }

    fn sequence_editor(self) -> Result<&'run Path> {
        self.sequence_editor
            .context("poorgit has no sequence editor to give git for a rebase")
    }

    fn start(self, stop: &RebaseStop) -> Result<(), RebaseFailure> {
        let editor = self.sequence_editor()?;
        let start = self
            .repo
            .rebase()
            .command(editor, stop.base.as_deref(), &stop.edit)?;
        run_through(self.repo, start)
    }

    fn run_in_terminal(self, command: GitCommand) -> Result<(), RebaseFailure> {
        (self.run_in_terminal)(command).map_err(RebaseFailure::Failed)
    }

    fn run_patch_steps(self, mut steps: Vec<PatchStep>) -> Result<(), RebaseFailure> {
        match (self.repo)
            .patches()
            .run_steps(|| self.sequence_editor(), &mut steps)
        {
            Ok(Ran::Done) => Ok(()),
            Ok(Ran::Conflicts) => Err(stopped_for_conflicts(self.repo, steps)),
            Err(error) => Err(RebaseFailure::StepFailed {
                error: error_text(error),
                left: steps,
            }),
        }
    }

    /// Moves the commit just made, `HEAD`, to the end of the stacked branch `into_branch` names.
    fn move_into_branch(self, into_branch: Option<IntoBranch>) -> Result<(), RebaseFailure> {
        let Some(IntoBranch { base, head }) = into_branch else {
            return Ok(());
        };
        self.start(&RebaseStop {
            base,
            edit: TodoEdit::MoveFixupDown {
                original: head,
                fixup: self.repo.head_hash()?,
                change_to_fixup: false,
            },
        })
    }

    fn plan<'op>(self, op: &'op RebaseOp) -> Result<Plan<'op>>
    where
        'run: 'op,
    {
        let Self { repo, git, .. } = self;
        let commits = &mut Commits::new(repo, git);
        let replaying = |base: &Option<String>| repo.losses().rebasing(base.as_deref(), None);
        let editing = |stop: RebaseStop| -> Result<Plan<'op>> {
            let losses = repo
                .losses()
                .rebasing(stop.base.as_deref(), Some(&stop.edit))?;
            Ok(Plan::new(losses, move || self.start(&stop)))
        };
        Ok(match op {
            RebaseOp::Edit {
                hashes,
                command,
                flag,
            } => editing(commits.edit(hashes, *command, flag)?)?,
            RebaseOp::EditBranch => editing(commits.edit_branch()?)?,
            RebaseOp::Move { hashes, to, .. } => editing(commits.move_to(hashes, to)?)?,
            RebaseOp::Onto(rebase) => Plan::new(repo.rebase().onto_losses(rebase)?, move || {
                let command = repo
                    .rebase()
                    .onto_command(self.sequence_editor()?, rebase)?;
                run_through(repo, command)
            }),
            RebaseOp::ChangeTodos(changes) => {
                Plan::losing_nothing(move || Ok(repo.rebase().change_todos(changes)?))
            }
            RebaseOp::MoveTodos { targets, by } => {
                Plan::losing_nothing(move || Ok(repo.rebase().move_todos(targets, *by)?))
            }
            RebaseOp::DeleteUpdateRefs {
                references,
                changes,
            } => Plan::losing_nothing(move || {
                let editor = self.sequence_editor()?;
                repo.rebase()
                    .delete_update_ref_todos_command(editor, references, changes)?
                    .run()?;
                Ok(())
            }),
            RebaseOp::Step(operation, step) => Plan::new(
                repo.operation().losses(*operation, *step)?,
                move || match step {
                    OperationStep::Continue => continue_operation(repo, *operation),
                    OperationStep::Skip | OperationStep::Abort => {
                        run_through(repo, repo.operation().command(*operation, *step))
                    }
                },
            ),
            RebaseOp::StageAndContinue { stop, stage } => {
                let losses = repo
                    .operation()
                    .losses(stop.operation, OperationStep::Continue)?;
                Plan::new(losses, move || {
                    repo.working_tree().stage_unstaged(stage)?;
                    continue_operation(repo, stop.operation)
                })
            }
            RebaseOp::DiscardAndAbort { operation, files } => {
                let losses = repo.operation().losses(*operation, OperationStep::Abort)?;
                Plan::new(losses, move || {
                    let plan = repo.discard().plan(Discards::Unstaged, files, &[])?;
                    repo.discard().carry_out(&plan)?;
                    let abort = repo.operation().command(*operation, OperationStep::Abort);
                    run_through(repo, abort)
                })
            }
            RebaseOp::Resume { stage, steps } => {
                let step = steps.iter().find_map(|step| match step {
                    PatchStep::Continue => Some(OperationStep::Continue),
                    PatchStep::Skip => Some(OperationStep::Skip),
                    _ => None,
                });
                let losses = step.map_or_else(
                    || Ok(Vec::new()),
                    |step| repo.operation().losses(Operation::Rebase, step),
                )?;
                Plan::new(losses, move || {
                    repo.working_tree().stage_unstaged(stage).map_err(|error| {
                        RebaseFailure::StepFailed {
                            error: error_text(error),
                            left: steps.clone(),
                        }
                    })?;
                    self.run_patch_steps(steps.clone())
                })
            }
            RebaseOp::CherryPick(hashes) => {
                Plan::new(repo.merge().cherry_pick_losses(hashes)?, move || {
                    let message = "Auto-stashing changes for cherry-picking commits";
                    stashed_around(repo, message, || {
                        run_through(repo, repo.merge().cherry_pick_command(hashes)?)
                    })
                })
            }
            RebaseOp::MoveCommits { name, base: None } => {
                let unpushed = repo.sync().unpushed(None)?;
                Plan::losing_nothing(move || {
                    Ok(repo.sync().leave_unpushed(&unpushed, name, None, &[])?)
                })
            }
            RebaseOp::MoveCommits {
                name,
                base: Some(base),
            } => {
                let unpushed = repo.sync().unpushed(Some(base))?;
                let losses = repo.losses().checking_out(base)?;
                Plan::new(losses.clone(), move || {
                    let message = format!("Auto-stashing changes for creating new branch {name}");
                    stashed_around(repo, &message, || {
                        repo.sync()
                            .leave_unpushed(&unpushed, name, Some(base), &losses)?;
                        run_through(repo, repo.merge().cherry_pick_command(&unpushed.hashes)?)
                    })
                })
            }
            RebaseOp::Revert(hashes) => Plan::new(repo.merge().revert_losses(hashes)?, move || {
                stashed_around(repo, "Auto-stashing changes for reverting commits", || {
                    run_through(repo, repo.merge().revert_command(hashes)?)
                })
            }),
            RebaseOp::Merge { branch, variant } => {
                Plan::new(repo.merge().losses(branch)?, move || {
                    let merge = repo.merge().command(branch, *variant, &git.merging.args)?;
                    run_through(repo, merge)
                })
            }
            // As lazygit's `SquashMerge`: the message goes in even if the merge stopped for
            // conflicts, for the commit that finishes it.
            RebaseOp::SquashMerge {
                branch,
                message,
                after,
            } => Plan::new(repo.merge().losses(branch)?, move || {
                let merge =
                    repo.merge()
                        .command(branch, MergeVariant::Squash, &git.merging.args)?;
                let merge = run_through(repo, merge);
                repo.merge().set_squash_message(message)?;
                merge?;
                if *after == AfterSquashMerge::Commit {
                    let finish = repo
                        .operation()
                        .command(Operation::SquashMerge, OperationStep::Continue);
                    run_through(repo, finish)?;
                }
                Ok(())
            }),
            RebaseOp::Patch {
                patch,
                op: PatchOp::Apply { direction, stage },
            } => Plan::losing_nothing(move || {
                let reverse = *direction == PatchDirection::Reverse;
                let text = patch_text(repo, git, patch, reverse)?;
                for path in stage {
                    repo.working_tree().stage_file(path.as_bytes().as_bstr())?;
                }
                Ok(repo.patches().apply(&text, reverse)?)
            }),
            RebaseOp::Patch { patch, op } => {
                let op = commits.patch(op, &patch.commit)?;
                let losses = op
                    .stop()
                    .map_or_else(|| Ok(Vec::new()), |stop| replaying(&stop.base))?;
                Plan::new(losses, move || {
                    let diffs = custom_patch_diffs(repo, git, patch)?;
                    let forward = custom_patch_text(patch, &diffs, false)?;
                    let reverse = custom_patch_text(patch, &diffs, true)?;
                    self.run_patch_steps(op.steps(&patch.commit, forward, reverse))
                })
                .committing_partway()
            }
            RebaseOp::DiscardFromCommit { hash, paths } => {
                let stop = commits.stop_at(hash)?;
                let losses = repo
                    .losses()
                    .taking_back(hash, stop.base.as_deref(), paths)?;
                Plan::new(losses, move || {
                    self.run_patch_steps(PatchStep::discarding_files(hash, &stop, paths))
                })
                .committing_partway()
            }
            // As lazygit's `GenericAmend`: stopped at each commit, it is `HEAD` to amend.
            RebaseOp::AmendAttribute { hashes, attribute } => {
                match commits.stop_at_each(hashes)? {
                    Some(stop) => Plan::new(replaying(&stop.base)?, move || {
                        self.start(&stop)?;
                        for hash in hashes {
                            repo.commits()
                                .amend_attribute_command(hash, attribute)?
                                .run()?;
                            continue_operation(repo, Operation::Rebase)?;
                        }
                        Ok(())
                    })
                    .committing_partway(),
                    None => Plan::losing_nothing(move || {
                        for hash in hashes {
                            repo.commits()
                                .amend_attribute_command(hash, attribute)?
                                .run()?;
                        }
                        Ok(())
                    }),
                }
            }
            RebaseOp::Reword {
                hash,
                summary,
                description,
            } => match commits.stop_below_head(hash)? {
                Some(stop) => Plan::new(replaying(&stop.base)?, move || {
                    let editor = self.sequence_editor()?;
                    ended(
                        repo,
                        repo.rebase().reword(editor, &stop, summary, description),
                    )
                })
                .committing_partway(),
                None => Plan::losing_nothing(move || {
                    let command = repo.commits().reword_head_command(summary, description);
                    if signs_in_terminal(git, || repo.signs_commits())? {
                        self.run_in_terminal(command)
                    } else {
                        Ok(command.run()?)
                    }
                }),
            },
            RebaseOp::RewordInEditor { hash, message } if commits.is_head(hash)? => {
                Plan::losing_nothing(move || {
                    self.run_in_terminal(
                        repo.commits()
                            .reword_head_in_editor_command(message.as_deref()),
                    )
                })
            }
            RebaseOp::RewordInEditor {
                hash,
                message: Some(message),
            } => {
                let stop = commits.stop_at(hash)?;
                Plan::new(replaying(&stop.base)?, move || {
                    self.start(&stop)?;
                    let command = repo.commits().reword_head_in_editor_command(Some(message));
                    let reworded = self.run_in_terminal(command);
                    // The commit keeps its message where the editor gave none, and the rebase
                    // isn't left for the user to finish.
                    let step = OperationStep::Continue;
                    run_through(repo, repo.operation().command(Operation::Rebase, step))?;
                    reworded
                })
                .committing_partway()
            }
            RebaseOp::RewordInEditor {
                hash,
                message: None,
            } => {
                let base = commits.base_of(hash)?;
                Plan::new(replaying(&base)?, move || {
                    let reword = TodoEdit::Change(vec![TodoChange::new(hash, TodoCommand::Reword)]);
                    let editor = self.sequence_editor()?;
                    let command =
                        repo.rebase()
                            .in_editor_command(editor, base.as_deref(), &reword)?;
                    self.run_in_terminal(command)
                })
            }
            RebaseOp::AmendTo(hash) if commits.is_head(hash)? => Plan::losing_nothing(move || {
                (self.commit)(&CommitOp::Amend).map_err(RebaseFailure::Failed)
            }),
            RebaseOp::AmendTo(hash) => {
                let base = commits.base_of(hash)?;
                Plan::new(repo.losses().amending(base.as_deref())?, move || {
                    let editor = self.sequence_editor()?;
                    ended(
                        repo,
                        repo.rebase().amend_into(editor, base.as_deref(), hash),
                    )
                })
            }
            RebaseOp::Autosquash(of) => {
                let base = commits.fixups_base(of)?;
                Plan::new(replaying(&base)?, move || {
                    run_through(repo, repo.rebase().autosquash_command(base.as_deref()))
                })
            }
            RebaseOp::CreateFixup(hash) => {
                let into_branch = commits.fixup_into_branch(hash)?;
                let losses = match &into_branch {
                    Some(IntoBranch { base, .. }) => repo.losses().amending(base.as_deref())?,
                    None => Vec::new(),
                };
                Plan::new(losses, move || {
                    repo.commits().fixup_command(hash).run()?;
                    self.move_into_branch(into_branch)
                })
            }
            RebaseOp::CreateAmend {
                hash,
                summary,
                description,
                content,
            } => {
                let with_changes = *content == AmendContent::WithChanges;
                let into_branch = commits.fixup_into_branch(hash)?;
                let losses = match &into_branch {
                    Some(IntoBranch { base, .. }) if with_changes => {
                        repo.losses().amending(base.as_deref())?
                    }
                    Some(IntoBranch { base, .. }) => replaying(base)?,
                    None => Vec::new(),
                };
                Plan::new(losses, move || {
                    repo.commits()
                        .amend_commit_command(hash, summary, description, with_changes)?
                        .run()?;
                    self.move_into_branch(into_branch)
                })
            }
        })
    }
}

impl RebaseOp {
    /// Whether it was chosen among the commits below `HEAD`, or for the branch there, so that it
    /// isn't what the user chose once that has moved.
    pub(crate) fn plans_on_head(&self) -> bool {
        match self {
            Self::Edit { .. }
            | Self::EditBranch
            | Self::Move { .. }
            | Self::Onto(_)
            | Self::DiscardFromCommit { .. }
            | Self::Merge { .. }
            | Self::CherryPick(_)
            | Self::MoveCommits { .. }
            | Self::Revert(_)
            | Self::SquashMerge { .. }
            | Self::AmendAttribute { .. }
            | Self::Reword { .. }
            | Self::RewordInEditor { .. }
            | Self::AmendTo(_)
            | Self::Autosquash(_)
            | Self::CreateFixup(_)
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
        Operation::CherryPick | Operation::Revert => repo.operation().repeat_current_todo()?,
        Operation::Rebase => return ended(repo, repo.rebase().go_on()),
        _ => None,
    };
    let continued = run_through(
        repo,
        repo.operation().command(operation, OperationStep::Continue),
    );
    if continued.is_err()
        && let Some(repeated) = repeated
    {
        repeated.undo()?;
    }
    continued
}

/// Runs `run` with the changes to tracked files stashed as `message`, if there are any, popping
/// them once it is done, as lazygit's paste and revert do, or failed to start, and leaving them for
/// the user where it stopped partway.
fn stashed_around(
    repo: &Repo,
    message: &str,
    run: impl FnOnce() -> Result<(), RebaseFailure>,
) -> Result<(), RebaseFailure> {
    if !repo.working_tree().has_changes_to_tracked_files()? {
        return run();
    }
    repo.stash().push_tracked(message)?;
    let ran = run();
    if ran.is_err() && repo.operation().current().is_some() {
        return ran;
    }
    match (ran, repo.stash().unstash(message).map_err(error_text)) {
        (ran, Ok(())) => ran,
        (Ok(()), Err(kept)) => Err(RebaseFailure::NotPutBack(kept)),
        (Err(RebaseFailure::Failed(error)), Err(kept)) => {
            Err(RebaseFailure::Failed(format!("{error}\n\n{kept}")))
        }
        (failed, Err(_)) => failed,
    }
}

/// The diff in its commit of each of the custom patch's files.
fn custom_patch_diffs(repo: &Repo, git: &config::Git, patch: &CustomPatch) -> Result<Vec<String>> {
    let paths: Vec<&BStr> = patch
        .files()
        .map(|path| path.as_bytes().as_bstr())
        .collect();
    repo.diffs()
        .plain_of_commit(&patch.commit, &paths, &diff_options(None, git))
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
    ended(repo, repo.operation().run_to_conflicts(command))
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
        operation: repo.operation().current(),
        left,
    }
}

#[cfg(test)]
mod tests {
    use poorgit_git::PatchText;
    use poorgit_git::test_support::{git, isolate, open_repo, repo_with};
    use pretty_assertions::assert_eq;

    use super::*;

    fn no_terminal(command: GitCommand) -> Result<(), String> {
        Err(format!("{command:?} needs the terminal"))
    }

    fn runner<'run>(repo: &'run Repo, git: &'run config::Git) -> Runner<'run> {
        Runner {
            repo,
            git,
            sequence_editor: None,
            run_in_terminal: &no_terminal,
            commit: &|op| Err(format!("{op:?} is the session's to make")),
        }
    }

    fn run(repo: &Repo, op: &RebaseOp) -> Result<(), RebaseFailure> {
        runner(repo, &config::Git::default()).rebase(op, &[], || ())
    }

    /// A repository whose `file1` each commit writes anew, so that they conflict once one below
    /// them changes.
    struct Conflicting {
        dir: tempfile::TempDir,
        repo: Repo,
    }

    impl Conflicting {
        fn new() -> Result<Self> {
            isolate();
            let (dir, _) = repo_with("base\n", "base\n")?;
            let repo = open_repo(dir.path())?;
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
            run(&self.repo, &op)
        }
    }

    #[test]
    fn finishes_rewording_an_older_commit_whether_or_not_the_editor_gives_a_message() -> Result<()>
    {
        use std::os::unix::fs::PermissionsExt as _;

        let dir = Conflicting::new()?;
        for name in ["older", "newer"] {
            dir.git(&["commit", "-q", "--allow-empty", "-m", name])?;
        }
        let tools = tempfile::tempdir()?;
        let stops_at_first = tools.path().join("stop-at-first");
        let script = "#!/bin/sh\nperl -pi -e 's/^pick/edit/ if /^pick/ && !$done++' \"$2\"\n";
        std::fs::write(&stops_at_first, script)?;
        std::fs::set_permissions(&stops_at_first, std::fs::Permissions::from_mode(0o755))?;
        let reword_with = |editor: &'static str| -> Result<Result<(), RebaseFailure>> {
            let in_terminal = |mut command: GitCommand| {
                command.env.push(("GIT_EDITOR".into(), editor.into()));
                command.run().map_err(error_text)
            };
            let op = RebaseOp::RewordInEditor {
                hash: dir.git(&["rev-parse", "HEAD~1"])?.trim().to_owned(),
                message: Some("typed".into()),
            };
            let git = config::Git::default();
            let runner = Runner {
                sequence_editor: Some(&stops_at_first),
                run_in_terminal: &in_terminal,
                ..runner(&dir.repo, &git)
            };
            Ok(runner.rebase(&op, &[], || ()))
        };
        let subjects = || dir.git(&["log", "--format=%s", "-2"]);

        let unedited = reword_with("false")?;
        assert!(
            matches!(&unedited, Err(RebaseFailure::Failed(error)) if error.contains("editor")),
            "{unedited:?}"
        );
        assert_eq!(
            (subjects()?.as_str(), dir.repo.operation().current()),
            ("newer\nolder\n", None)
        );

        assert_eq!(
            reword_with("perl -pi -e 's/typed/typed and edited/'")?,
            Ok(())
        );
        let edited = "newer\ntyped and edited\n";
        assert_eq!(
            (subjects()?.as_str(), dir.repo.operation().current()),
            (edited, None)
        );
        Ok(())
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

        let repo = open_repo(path)?;
        let mut files = repo.working_tree().status(50)?;
        files.retain(|file| &file.short_status == b"MD");
        let abort = RebaseOp::DiscardAndAbort {
            operation: Operation::Merge,
            files,
        };
        assert!(run(&repo, &abort).is_err());
        assert!(path.join("merged/mine").exists());
        Ok(())
    }

    /// `main`, which has another `file1` than `topic`, whose next commit adds `conf`, and `drops`,
    /// which deletes it from `topic`. `conf` is ignored.
    fn beside_ignored() -> Result<Conflicting> {
        let stopped = Conflicting::new()?;
        stopped.git(&["switch", "-q", "-c", "topic"])?;
        stopped.commit("topic")?;
        std::fs::write(stopped.dir.path().join("conf"), "theirs\n")?;
        stopped.git(&["add", "conf"])?;
        stopped.git(&["commit", "-q", "-m", "conf"])?;
        stopped.git(&["switch", "-q", "-c", "drops"])?;
        stopped.git(&["rm", "-q", "conf"])?;
        stopped.commit("drops")?;
        stopped.git(&["switch", "-q", "main"])?;
        stopped.commit("main")?;
        std::fs::write(stopped.dir.path().join(".git/info/exclude"), "conf\n")?;
        Ok(stopped)
    }

    #[test]
    fn asks_before_a_step_overwrites_an_ignored_file() -> Result<()> {
        use OperationStep::{Abort, Continue, Skip};
        for (checked_out, start, operation, step) in [
            ("topic", "rebase main", Operation::Rebase, Abort),
            ("topic", "rebase main", Operation::Rebase, Skip),
            ("topic", "rebase main", Operation::Rebase, Continue),
            (
                "main",
                "cherry-pick main..topic",
                Operation::CherryPick,
                Skip,
            ),
            (
                "main",
                "cherry-pick main..topic",
                Operation::CherryPick,
                Continue,
            ),
        ] {
            let stopped = beside_ignored()?;
            stopped.git(&["switch", "-q", checked_out])?;
            let args: Vec<&str> = start.split(' ').collect();
            assert!(stopped.git(&args).is_err(), "{start} conflicts");
            check_asks(&stopped, operation, step)?;
        }
        for (start, operation) in [
            ("merge drops", Operation::Merge),
            ("cherry-pick drops", Operation::CherryPick),
        ] {
            let stopped = beside_ignored()?;
            stopped.git(&["switch", "-q", "topic"])?;
            stopped.commit("changed")?;
            let args: Vec<&str> = start.split(' ').collect();
            assert!(stopped.git(&args).is_err(), "{start} conflicts");
            check_asks(&stopped, operation, Abort)?;
        }
        Ok(())
    }

    /// Checks that `step` of `operation`, which has stopped over `file1`, asks before it overwrites
    /// `conf`, and does once that is accepted.
    fn check_asks(stopped: &Conflicting, operation: Operation, step: OperationStep) -> Result<()> {
        let conf = stopped.dir.path().join("conf");
        assert!(!conf.exists());
        std::fs::write(&conf, "mine\n")?;
        if step == OperationStep::Continue {
            stopped.git(&["add", "file1"])?;
        }
        let what = format!("{operation:?}, {step:?}");
        let Err(RebaseFailure::WouldLose(losses)) = stopped.step(operation, step) else {
            anyhow::bail!("{what} didn't ask");
        };
        assert!(format!("{losses:?}").contains("\"conf\""), "{losses:?}");
        assert_eq!(std::fs::read_to_string(&conf)?, "mine\n", "{what}");
        let op = RebaseOp::Step(operation, step);
        let done = runner(&stopped.repo, &config::Git::default()).rebase(&op, &losses, || ());
        assert_eq!(done, Ok(()), "{what}");
        assert_eq!(std::fs::read_to_string(&conf)?, "theirs\n", "{what}");
        Ok(())
    }

    #[test]
    fn asks_before_a_step_resets_edits_git_doesnt_show() -> Result<()> {
        for step in [OperationStep::Abort, OperationStep::Skip] {
            let stopped = beside_ignored()?;
            let path = stopped.dir.path();
            std::fs::write(path.join("hidden"), "committed\n")?;
            stopped.git(&["add", "hidden"])?;
            stopped.git(&["commit", "-q", "-m", "hidden"])?;
            stopped.git(&["switch", "-q", "-c", "mine"])?;
            stopped.commit("mine")?;
            stopped.git(&["switch", "-q", "main"])?;
            stopped.commit("main again")?;
            stopped.git(&["switch", "-q", "mine"])?;
            assert!(stopped.git(&["rebase", "main"]).is_err());
            stopped.git(&["update-index", "--assume-unchanged", "hidden"])?;
            std::fs::write(path.join("hidden"), "edited\n")?;
            assert_eq!(
                stopped.step(Operation::Rebase, step),
                Err(RebaseFailure::WouldLose(vec![DiscardLoss::Overwritten(
                    vec!["hidden".into()]
                )]))
            );

            stopped.git(&["update-index", "--no-assume-unchanged", "hidden"])?;
            std::fs::remove_file(path.join("hidden"))?;
            stopped.git(&["init", "-q", "hidden"])?;
            let refused = stopped.step(Operation::Rebase, step);
            assert!(
                matches!(refused, Err(RebaseFailure::Failed(_))),
                "{refused:?}"
            );
            assert!(path.join("hidden/.git").exists());
        }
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
        assert_eq!(stopped.repo.operation().current(), Some(Operation::Rebase));
        assert_eq!(
            go_on(),
            conflicts(Operation::Rebase),
            "`newer`, without the merge"
        );
        assert_eq!(
            stopped.step(Operation::Rebase, OperationStep::Abort),
            Ok(())
        );
        assert_eq!(stopped.repo.operation().current(), None);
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
        let result = run(&stopped.repo, &resume);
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
        let result = run(&stopped.repo, &resume);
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
            run(&stopped.repo, &resume),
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
        let reword = |revision: &str| -> Result<RebaseOp> {
            Ok(RebaseOp::Reword {
                hash: git(dir.path(), &["rev-parse", revision])?.trim().to_owned(),
                summary: "reworded".into(),
                description: String::new(),
            })
        };
        let reword_head = reword("HEAD")?;
        let reword = reword("HEAD~1")?;
        let discard = RebaseOp::DiscardFromCommit {
            hash: repo.head_hash()?,
            paths: vec!["file1".into()],
        };
        let refused = Err(RebaseFailure::Failed(DISABLED_FOR_GPG.to_owned()));
        assert_eq!(run(&repo, &discard), refused);
        assert_eq!(run(&repo, &reword), refused);
        let git_config = config::Git::default();
        let with_terminal = Runner {
            run_in_terminal: &|_| Ok(()),
            ..runner(&repo, &git_config)
        };
        assert_eq!(with_terminal.rebase(&reword_head, &[], || ()), Ok(()));
        let override_gpg = config::Git {
            override_gpg: true,
            ..config::Git::default()
        };
        assert_ne!(
            runner(&repo, &override_gpg).rebase(&reword, &[], || ()),
            refused,
            "with git.overrideGpg, git is left to sign it"
        );
        Ok(())
    }

    #[test]
    fn starts_discarding_from_a_commit_once_it_loses_only_what_is_accepted() -> Result<()> {
        isolate();
        let (dir, repo) = repo_with("one\n", "two\n")?;
        git(dir.path(), &["commit", "-q", "-am", "two"])?;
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
                paths: vec!["ignored".into()],
            };
            let git = config::Git::default();
            let result = runner(&repo, &git).rebase(&op, accepted, || started = true);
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
        let base = repo.head_hash()?;
        git(path, &["rm", "-q", "--cached", ".env"])?;
        git(path, &["commit", "-q", "-m", "ignored"])?;
        std::fs::write(path.join(".git/info/exclude"), ".env\n")?;
        let hash = repo.head_hash()?;
        git(path, &["commit", "-q", "--allow-empty", "-m", "top"])?;
        let head = repo.head_hash()?;
        std::fs::write(path.join("file1"), "staged\n")?;
        git(path, &["add", "file1"])?;
        std::fs::write(path.join("file1"), "two\n")?;
        git(path, &["config", "rebase.updateRefs", "true"])?;
        let repo = open_repo(path)?;
        let ignored = DiscardLoss::Ignored(vec![".env".into()]);
        let staged = DiscardLoss::Staged(vec!["file1".into()]);
        let config = config::Git {
            main_branches: Vec::new(),
            ..config::Git::default()
        };
        let losses_of = |op: &RebaseOp| -> Result<Vec<DiscardLoss>> {
            Ok(runner(&repo, &config).plan(op)?.losses)
        };
        let reword = |hash: &str| RebaseOp::Reword {
            hash: hash.to_owned(),
            summary: String::new(),
            description: String::new(),
        };
        let amend_attribute = |hash: &str| RebaseOp::AmendAttribute {
            hashes: vec![hash.to_owned()],
            attribute: AuthorChange::Reset,
        };
        let reword_in_editor = |hash: &str, message: Option<&str>| RebaseOp::RewordInEditor {
            hash: hash.to_owned(),
            message: message.map(str::to_owned),
        };
        let patch = |op| RebaseOp::Patch {
            patch: CustomPatch::new(hash.clone(), true),
            op,
        };
        let create_amend = |content| RebaseOp::CreateAmend {
            hash: hash.clone(),
            summary: String::new(),
            description: String::new(),
            content,
        };
        for op in [
            reword(&head),
            reword_in_editor(&head, None),
            reword_in_editor(&head, Some("typed")),
            RebaseOp::AmendTo(head.clone()),
            RebaseOp::ChangeTodos(Vec::new()),
            RebaseOp::CreateFixup(hash.clone()),
            amend_attribute(&head),
            patch(PatchOp::Apply {
                direction: PatchDirection::Forward,
                stage: Vec::new(),
            }),
            create_amend(AmendContent::MessageOnly),
            create_amend(AmendContent::WithChanges),
        ] {
            assert_eq!(losses_of(&op)?, [], "{op:?}");
        }
        // A fixup of its commit is now moved to its end.
        git(path, &["branch", "lower", &hash])?;
        let root = git(path, &["rev-parse", "HEAD~3"])?.trim().to_owned();
        let stashing = [
            RebaseOp::Edit {
                hashes: vec![hash.clone()],
                command: TodoCommand::Edit,
                flag: String::new(),
            },
            RebaseOp::Move {
                hashes: vec![head],
                to: MoveTo::Below(hash.clone()),
                down: true,
                by: 1,
            },
            reword(&hash),
            reword_in_editor(&hash, None),
            reword_in_editor(&hash, Some("typed")),
            RebaseOp::Autosquash(FixupsOf::Above(root)),
            RebaseOp::Autosquash(FixupsOf::Above(hash.clone())),
            amend_attribute(&hash),
            patch(PatchOp::Remove),
            patch(PatchOp::IntoIndex),
            create_amend(AmendContent::MessageOnly),
        ];
        for op in stashing {
            assert_eq!(losses_of(&op)?, [ignored.clone(), staged.clone()], "{op:?}");
        }
        let committing = [
            RebaseOp::AmendTo(hash.clone()),
            RebaseOp::CreateFixup(hash.clone()),
            create_amend(AmendContent::WithChanges),
            RebaseOp::CherryPick(vec![base]),
            RebaseOp::Revert(vec![hash]),
        ];
        for op in committing {
            assert_eq!(losses_of(&op)?, std::slice::from_ref(&ignored), "{op:?}");
        }
        Ok(())
    }

    #[test]
    fn keeps_staged_changes_around_a_paste_or_revert() -> Result<()> {
        isolate();
        for reverts in [false, true] {
            let (dir, repo) = repo_with("one\n", "one\n")?;
            let path = dir.path();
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
            assert_eq!(run(&repo, &op), Ok(()));
            assert_eq!(git(path, &["show", ":file1"])?, "staged\n");
            let on_disk = std::fs::read_to_string(path.join("file1"))?;
            assert_eq!(on_disk, "changed since\n");
            assert_eq!(path.join("file2").exists(), !reverts);
        }
        Ok(())
    }

    #[test]
    fn pastes_or_reverts_in_a_clean_tree_leaving_the_stash() -> Result<()> {
        isolate();
        for reverts in [false, true] {
            let (dir, repo) = repo_with("one\n", "stashed earlier\n")?;
            let path = dir.path();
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
            assert_eq!(run(&repo, &op), Ok(()));
            assert_eq!(path.join("file2").exists(), !reverts);
            assert_eq!(git(path, &["status", "--porcelain"])?, "");
            assert_eq!(git(path, &["stash", "list"])?.lines().count(), 1);
        }
        Ok(())
    }

    #[test]
    fn puts_changes_back_where_a_paste_cannot_start() -> Result<()> {
        isolate();
        let (dir, repo) = repo_with("one\n", "one\n")?;
        let path = dir.path();
        std::fs::write(path.join("file2"), "two\n")?;
        git(path, &["add", "."])?;
        git(path, &["commit", "-q", "-m", "two"])?;
        let hashes = vec![repo.head_hash()?];
        git(path, &["reset", "-q", "--hard", "HEAD~1"])?;
        std::fs::write(path.join("file2"), "mine, untracked\n")?;
        std::fs::write(path.join("file1"), "changed\n")?;
        let result = run(&repo, &RebaseOp::CherryPick(hashes));
        assert!(
            matches!(result, Err(RebaseFailure::Failed(_))),
            "{result:?}"
        );
        assert_eq!(
            git(path, &["status", "--porcelain"])?,
            " M file1\n?? file2\n"
        );
        assert_eq!(git(path, &["stash", "list"])?, "");
        Ok(())
    }

    /// A repository on `topic`, two commits ahead of its upstream, which has one of its own over
    /// `main`, with `file1` changed and staged.
    fn repo_with_unpushed() -> Result<(tempfile::TempDir, Repo)> {
        isolate();
        let (dir, _) = repo_with("one\n", "one\n")?;
        let path = dir.path();
        git(path, &["switch", "-q", "-c", "topic"])?;
        for name in ["pushed", "two", "three"] {
            std::fs::write(path.join(name), name)?;
            git(path, &["add", name])?;
            git(path, &["commit", "-q", "-m", name])?;
            if name == "pushed" {
                git(path, &["update-ref", "refs/remotes/origin/topic", "HEAD"])?;
            }
        }
        git(path, &["config", "remote.origin.url", "."])?;
        git(
            path,
            &[
                "config",
                "remote.origin.fetch",
                "+refs/heads/*:refs/remotes/origin/*",
            ],
        )?;
        git(path, &["branch", "-q", "-u", "origin/topic"])?;
        std::fs::write(path.join("file1"), "changed\n")?;
        git(path, &["add", "file1"])?;
        let repo = open_repo(path)?;
        Ok((dir, repo))
    }

    fn move_commits(base: Option<&str>) -> RebaseOp {
        RebaseOp::MoveCommits {
            name: "new".into(),
            base: base.map(str::to_owned),
        }
    }

    #[test]
    fn moves_unpushed_commits_to_a_new_branch() -> Result<()> {
        for (base, on_new) in [
            (None, "three\ntwo\npushed\none\n"),
            (Some("refs/heads/main"), "three\ntwo\none\n"),
        ] {
            let (dir, repo) = repo_with_unpushed()?;
            let path = dir.path();
            assert_eq!(run(&repo, &move_commits(base)), Ok(()));
            let subjects = |branch| git(path, &["log", "--format=%s", branch]);
            assert_eq!(git(path, &["branch", "--show-current"])?, "new\n");
            assert_eq!(subjects("new")?, on_new);
            assert_eq!(subjects("topic")?, "pushed\none\n");
            assert_eq!(
                git(path, &["status", "--porcelain"])?,
                "M  file1\n",
                "{base:?}"
            );
            assert_eq!(git(path, &["stash", "list"])?, "");
            let upstream = ["for-each-ref", "--format=%(upstream)", "refs/heads/new"];
            assert_eq!(git(path, &upstream)?, "\n", "it tracks nothing");
        }
        Ok(())
    }

    #[test]
    fn stops_moving_commits_for_conflicts_with_the_branch_already_moved() -> Result<()> {
        let (dir, repo) = repo_with_unpushed()?;
        let path = dir.path();
        git(path, &["stash", "-q"])?;
        std::fs::write(path.join("pushed"), "changed since")?;
        git(path, &["commit", "-q", "-am", "conflicts"])?;
        let result = run(&repo, &move_commits(Some("refs/heads/main")));
        assert!(
            matches!(
                result,
                Err(RebaseFailure::Conflicts {
                    operation: Some(Operation::CherryPick),
                    ..
                })
            ),
            "{result:?}"
        );
        assert_eq!(git(path, &["branch", "--show-current"])?, "new\n");
        assert_eq!(
            git(path, &["log", "-1", "--format=%s", "topic"])?,
            "pushed\n"
        );
        Ok(())
    }

    #[test]
    fn moves_no_commits_where_it_cannot() -> Result<()> {
        for (setup, reason) in [
            (&["switch", "-q", "--detach"][..], "detached head"),
            (&["branch", "-q", "--unset-upstream"], "no upstream branch"),
            (
                &["update-ref", "refs/remotes/origin/topic", "topic"],
                "no unpushed commits",
            ),
            (&["reset", "-q", "--soft", "HEAD~3"], "behind its upstream"),
            (&["branch", "-q", "new"], "already exists"),
        ] {
            for base in [None, Some("refs/heads/main")] {
                let (dir, _) = repo_with_unpushed()?;
                let path = dir.path();
                git(path, setup)?;
                let state = || -> Result<[String; 3]> {
                    Ok([
                        git(path, &["status", "--porcelain", "--branch"])?,
                        git(path, &["for-each-ref"])?,
                        git(path, &["stash", "list"])?,
                    ])
                };
                let before = state()?;
                let result = run(&open_repo(path)?, &move_commits(base));
                assert!(
                    matches!(&result, Err(RebaseFailure::Failed(error)) if error.contains(reason)),
                    "{setup:?} {base:?}: {result:?}"
                );
                assert_eq!(state()?, before, "{setup:?} {base:?}");
            }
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
            isolate();
            std::fs::write(path.join("file1"), lines("pasted", "3"))?;
            git(path, &["commit", "-q", "-a", "-m", "two"])?;
            let hashes = vec![repo.head_hash()?];
            git(path, &["reset", "-q", "--hard", "HEAD~1"])?;
            std::fs::write(path.join("file1"), lines(first, third))?;
            git(path, &["add", "."])?;
            std::fs::write(path.join("file1"), lines("1", on_disk))?;
            let op = RebaseOp::CherryPick(hashes);
            let result = run(&repo, &op);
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
