//! The merge, rebase, cherry-pick or revert under way: where it stopped, and going on with it.

use std::path::PathBuf;

use anyhow::{Result, bail};
use gix::bstr::ByteSlice as _;

use crate::rebase::{english_without_editor, read_todos};
use crate::{DiscardLoss, GitCommand, LockRecovery, Repo, TodoCommand};

/// What is under way that stops for the user, and that `--continue` or `--abort` finishes.
/// Where two are under way at once, such as a cherry-pick stopped in a rebase, it is the one
/// that has to be finished first.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Operation {
    Rebase,
    Merge,
    /// `git merge --squash`, whose changes are staged but not committed.
    SquashMerge,
    CherryPick,
    Revert,
    /// `git am`.
    ApplyPatches,
}

impl Operation {
    /// The git command whose `--continue`, `--skip` and `--abort` finish it.
    pub fn command(self) -> &'static str {
        match self {
            Operation::Rebase => "rebase",
            Operation::Merge | Operation::SquashMerge => "merge",
            Operation::CherryPick => "cherry-pick",
            Operation::Revert => "revert",
            Operation::ApplyPatches => "am",
        }
    }

    /// Whether `--skip` can leave out the commit it stopped at.
    pub fn can_skip(self) -> bool {
        !matches!(self, Operation::Merge | Operation::SquashMerge)
    }
}

/// Where what is under way has stopped, to tell once it has moved on or another has started.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stop {
    pub operation: Operation,
    /// The rebase under way, which `operation` may be a step of.
    pub rebase: Option<String>,
    /// What it has done, or is doing, there.
    pub at: String,
}

/// Continuing, skipping or aborting the operation under way.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OperationStep {
    Continue,
    Skip,
    Abort,
}

/// How a rebase, or a step of what is under way, ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ran {
    Done,
    /// It stopped for conflicts to be resolved.
    Conflicts,
}

/// What git prints as it stops for conflicts, as lazygit looks for it.
const CONFLICT_MESSAGES: [&str; 7] = [
    "Failed to merge in the changes",
    "When you have resolved this problem",
    "fix conflicts",
    "Resolve all conflicts manually",
    "Merge conflict in file",
    // Newer versions of git capitalise the "after" before this.
    "resolving the conflicts, mark",
    "CONFLICT (content):",
];

/// Whether git, run in English, failed because it stopped for conflicts.
pub fn stopped_for_conflicts(output: &str) -> bool {
    CONFLICT_MESSAGES
        .iter()
        .any(|message| output.contains(message))
}

/// The merge, rebase, cherry-pick or revert under way.
#[derive(Clone, Copy)]
pub struct RepoOperation<'repo> {
    pub(crate) repo: &'repo Repo,
}

impl Repo {
    /// The merge, rebase, cherry-pick or revert under way.
    pub fn operation(&self) -> RepoOperation<'_> {
        RepoOperation { repo: self }
    }
}

impl RepoOperation<'_> {
    /// What is under way, as lazygit's `GetWorkingTreeState` finds it.
    pub fn current(&self) -> Option<Operation> {
        let git_dir = self.repo.gix.git_dir();
        let has = |path: &str| git_dir.join(path).exists();
        let sequencer = self.sequencer_command();
        if self.stopped_at("REVERT_HEAD").is_some() || sequencer == Some(TodoCommand::Revert) {
            Some(Operation::Revert)
        } else if self
            .stopped_at("CHERRY_PICK_HEAD")
            .is_some_and(|head| !self.belongs_to_rebase(&head))
            || sequencer == Some(TodoCommand::Pick)
        {
            Some(Operation::CherryPick)
        } else if has("MERGE_HEAD") {
            Some(Operation::Merge)
        } else if has("SQUASH_MSG") && !self.squash_belongs_to_rebase() {
            Some(Operation::SquashMerge)
        } else if has("rebase-apply/applying") {
            Some(Operation::ApplyPatches)
        } else if has("rebase-merge") || has("rebase-apply") {
            Some(Operation::Rebase)
        } else {
            None
        }
    }

    /// Where what is under way has stopped, if anything is.
    pub fn stop(&self) -> Option<Stop> {
        let operation = self.current()?;
        let read = |path: &str| {
            let content = std::fs::read(self.repo.gix.git_dir().join(path)).unwrap_or_default();
            content.as_bstr().to_string()
        };
        let picking = |head| format!("{:?} {}", self.stopped_at(head), read("sequencer/todo"));
        let rebase = self.repo.rebase().id();
        let of_operation = match operation {
            // A merge that a rebase makes again is a step of it.
            Operation::Merge if rebase.is_none() => read("MERGE_HEAD"),
            Operation::SquashMerge => read("SQUASH_MSG"),
            Operation::CherryPick => picking("CHERRY_PICK_HEAD"),
            Operation::Revert => picking("REVERT_HEAD"),
            Operation::Merge | Operation::Rebase | Operation::ApplyPatches => String::new(),
        };
        let of_rebase = [read("rebase-merge/done"), read("rebase-apply/next")].concat();
        Some(Stop {
            operation,
            rebase,
            at: of_rebase + &of_operation,
        })
    }

    /// The commit that `head`, `CHERRY_PICK_HEAD` or `REVERT_HEAD`, names, if git stopped at
    /// one. It is a file, or in a reftable repository a ref.
    pub(crate) fn stopped_at(&self, head: &str) -> Option<String> {
        if self.repo.uses_reftable() {
            return Some(self.repo.cli_root_ref(head).ok()??.to_string());
        }
        let commit = std::fs::read_to_string(self.repo.gix.git_dir().join(head)).ok()?;
        Some(commit.trim().to_owned())
    }

    pub(crate) fn check_nothing_under_way(&self) -> Result<()> {
        if let Some(operation) = self.current() {
            let name = match operation {
                Operation::ApplyPatches => "patch series",
                _ => operation.command(),
            };
            bail!("a {name} is under way: continue or abort it first");
        }
        Ok(())
    }

    /// Whether `CHERRY_PICK_HEAD`, `head`, is a pick of the rebase under way rather than a
    /// cherry-pick, as lazygit's `cherryPickHeadBelongsToRebase`: a rebase writes it once it has
    /// applied a pick, and removes it once it has committed it. It is left where the pick
    /// conflicted, which `stopped-sha` names, and where git couldn't commit it, as a lock error
    /// stops it, without writing `stopped-sha`, which the last todo done names.
    pub(crate) fn belongs_to_rebase(&self, head: &str) -> bool {
        let rebase = self.repo.rebase().merge_dir();
        let names = |hash: &str| !hash.is_empty() && head.starts_with(hash);
        if std::fs::read_to_string(rebase.join("stopped-sha"))
            .is_ok_and(|stopped| names(stopped.trim()))
        {
            return true;
        }
        let done = self
            .repo
            .rebase()
            .done_todos()
            .ok()
            .flatten()
            .unwrap_or_default();
        done.last().is_some_and(|todo| names(&todo.commit))
    }

    /// Whether `SQUASH_MSG` is of a squash that conflicted in the rebase under way, which git
    /// copies it from `message-squash` for, rather than of a squash merge.
    fn squash_belongs_to_rebase(&self) -> bool {
        let read = |path: PathBuf| std::fs::read(path).ok();
        read(self.repo.rebase().merge_dir().join("message-squash")).is_some_and(|message| {
            read(self.repo.gix.git_dir().join("SQUASH_MSG")) == Some(message)
        })
    }

    /// `git <operation> --continue`, `--skip` or `--abort`, keeping the messages git suggests
    /// rather than opening an editor for them.
    pub fn command(&self, operation: Operation, step: OperationStep) -> GitCommand {
        let step = match step {
            OperationStep::Continue => "--continue",
            OperationStep::Skip => "--skip",
            OperationStep::Abort => "--abort",
        };
        // `git merge --continue` and `--abort` need the `MERGE_HEAD` a squash merge doesn't
        // write, as lazygit's `squashMergeActionArgs` has it.
        let args: &[&str] = match (operation, step) {
            (Operation::SquashMerge, "--continue") => &["commit"],
            (Operation::SquashMerge, "--abort") => &["reset", "--merge"],
            _ => &[operation.command(), step],
        };
        let mut command = self.repo.writing(args);
        command.env.extend(english_without_editor());
        let progress = |file: &str| LockRecovery::RetryUntilProgress {
            progress: self.repo.gix.git_dir().join(file),
        };
        command.on_lock_error = match (operation, step) {
            (_, "--abort") | (Operation::Merge | Operation::SquashMerge, _) => LockRecovery::Retry,
            (Operation::Rebase, _) => self.repo.rebase().resume(),
            (Operation::CherryPick | Operation::Revert, _) => progress("sequencer/todo"),
            (Operation::ApplyPatches, _) => progress("rebase-apply/next"),
        };
        command
    }

    /// Runs `command`, a rebase or a step of what is under way, skipping on past commits that
    /// become empty as lazygit's `CheckMergeOrRebaseWithRefreshOptions` does. Fails with what
    /// git printed, unless it stopped for conflicts.
    pub fn run_to_conflicts(&self, mut command: GitCommand) -> Result<Ran> {
        loop {
            let Err(error) = command.run() else {
                return Ok(Ran::Done);
            };
            let message = format!("{error:#}");
            let operation = self.current();
            let emptied = (message.contains("No changes - did you forget to use")
                // `git am` says so too of a patch that didn't apply, which skipping would lose.
                && operation != Some(Operation::ApplyPatches))
                || message.contains("The previous cherry-pick is now empty");
            match operation {
                Some(operation) if emptied => {
                    command = self.command(operation, OperationStep::Skip);
                }
                // Finished already.
                _ if message.contains("No rebase in progress?") => return Ok(Ran::Done),
                _ if stopped_for_conflicts(&message) => return Ok(Ran::Conflicts),
                _ => return Err(error),
            }
        }
    }

    /// What `step` of `operation` would lose for good. To abort or skip, git resets the working tree
    /// over ignored files, and for a rebase over all else that is in the way. To go on, it writes
    /// the files of the commits left, over ignored ones too.
    pub fn losses(&self, operation: Operation, step: OperationStep) -> Result<Vec<DiscardLoss>> {
        if !self.repo.has_commits()? {
            return Ok(Vec::new());
        }
        let mut losses = match (operation, step) {
            (_, OperationStep::Continue) => Vec::new(),
            (Operation::Rebase, OperationStep::Skip) => self.repo.reset().hard_losses("HEAD")?,
            (Operation::Rebase, OperationStep::Abort) => match self.repo.rebase().orig_head() {
                Some(from) => self.repo.reset().hard_losses(&from)?,
                None => Vec::new(),
            },
            (Operation::ApplyPatches, OperationStep::Abort) => {
                self.repo.losses().restoring("ORIG_HEAD")?
            }
            (Operation::CherryPick | Operation::Revert, OperationStep::Abort) => {
                let from = self.sequencer_head();
                self.repo
                    .losses()
                    .restoring(from.as_deref().unwrap_or("HEAD"))?
            }
            _ => self.repo.losses().restoring("HEAD")?,
        };
        let left = match (operation, step) {
            (_, OperationStep::Abort) => Vec::new(),
            (Operation::Rebase, _) => read_todos(
                &self.repo.rebase().todo_path(),
                self.repo.rebase().comment_char(),
            )?
            .unwrap_or_default(),
            (Operation::CherryPick | Operation::Revert, _) => self.sequencer_todos_left(step)?,
            _ => Vec::new(),
        };
        let (mut picked, mut reverted) = (Vec::new(), Vec::new());
        for todo in left.into_iter().filter(|todo| !todo.commit.is_empty()) {
            match todo.command {
                TodoCommand::Pick
                | TodoCommand::Edit
                | TodoCommand::Reword
                | TodoCommand::Fixup
                | TodoCommand::Squash
                | TodoCommand::Merge => picked.push(todo.commit),
                TodoCommand::Revert => reverted.push(todo.commit),
                _ => {}
            }
        }
        losses.extend(self.repo.losses().replaying(&picked, false)?);
        losses.extend(self.repo.losses().replaying(&reverted, true)?);
        Ok(losses)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recognises_conflicts_in_what_git_prints() {
        assert!(stopped_for_conflicts(
            "Auto-merging a\nCONFLICT (content): Merge conflict in a\nerror: could not apply 1a2b3c4"
        ));
        for after in ["after", "After"] {
            let deleted = format!(
                "CONFLICT (modify/delete): a deleted in HEAD and modified in b.\n\
                 hint: {after} resolving the conflicts, mark them with"
            );
            assert!(stopped_for_conflicts(&deleted), "{deleted}");
        }
        assert!(!stopped_for_conflicts("fatal: invalid upstream 'nope'"));
    }
}
