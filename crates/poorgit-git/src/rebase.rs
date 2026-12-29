//! Interactive rebases, as lazygit runs them: poorgit is git's sequence editor, and changes the
//! todo list git hands it as the rebase it started asks. See `docs/contributing/internals/rebase.md`.

use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result, bail, ensure};
use gix::bstr::ByteSlice as _;
use poorgit_platform::shell::quote_for_sh;
use serde::{Deserialize, Serialize};

use crate::history::{Commit, CommitStatus, TodoAction};
use crate::{DiscardLoss, ENGLISH, GitCommand, LockRecovery, RebaseStop, Repo};

/// The argument that runs poorgit as git's sequence editor, followed by the todo file's path.
pub const EDIT_TODO_ARG: &str = "--edit-rebase-todo";

/// Where the sequence editor finds how to change the todo list, as JSON.
const TODO_EDIT_VAR: &str = "POORGIT_TODO_EDIT";

/// A command of a rebase's todo list.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum TodoCommand {
    Pick,
    Revert,
    Edit,
    Reword,
    Fixup,
    Squash,
    Exec,
    Break,
    Label,
    Reset,
    Merge,
    NoOp,
    Drop,
    UpdateRef,
    Comment,
}

impl TodoCommand {
    /// Each command, with its name and the one-letter nickname git also reads.
    const NAMES: [(TodoCommand, &'static str, &'static str); 14] = [
        (TodoCommand::Pick, "pick", "p"),
        (TodoCommand::Revert, "revert", ""),
        (TodoCommand::Edit, "edit", "e"),
        (TodoCommand::Reword, "reword", "r"),
        (TodoCommand::Fixup, "fixup", "f"),
        (TodoCommand::Squash, "squash", "s"),
        (TodoCommand::Exec, "exec", "x"),
        (TodoCommand::Break, "break", "b"),
        (TodoCommand::Label, "label", "l"),
        (TodoCommand::Reset, "reset", "t"),
        (TodoCommand::Merge, "merge", "m"),
        (TodoCommand::NoOp, "noop", ""),
        (TodoCommand::Drop, "drop", "d"),
        (TodoCommand::UpdateRef, "update-ref", "u"),
    ];

    pub fn name(self) -> &'static str {
        Self::NAMES
            .iter()
            .find(|(command, ..)| *command == self)
            .map_or("comment", |(_, name, _)| name)
    }

    fn parse(word: &str) -> Option<Self> {
        Self::NAMES
            .iter()
            .find(|(_, name, nickname)| {
                word == *name || (!nickname.is_empty() && word == *nickname)
            })
            .map(|(command, ..)| *command)
    }

    /// Whether lazygit lets a todo of this command be given another: the commands a commit is
    /// picked, dropped or melded with, as opposed to merges, update-refs and the like.
    pub fn is_changeable(self) -> bool {
        matches!(
            self,
            TodoCommand::Pick
                | TodoCommand::Drop
                | TodoCommand::Edit
                | TodoCommand::Fixup
                | TodoCommand::Squash
                | TodoCommand::Reword
        )
    }
}

/// A line of the todo list, as git-todo-parser reads it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Todo {
    pub command: TodoCommand,
    /// The commit it acts on, abbreviated as the file has it, or empty.
    pub commit: String,
    /// A fixup's or merge's `-C` or `-c`, or empty.
    pub flag: String,
    /// The rest of the line, kept as it was: a pick's subject, a label, a ref, an exec's
    /// command, or a comment.
    pub text: String,
}

/// How the sequence editor changes the todo list.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum TodoEdit {
    /// Gives each of these commits its command.
    Change(Vec<TodoChange>),
    /// Stops before the first todo, so that the rebase's base can be amended, giving these
    /// commits their command.
    Break(Vec<TodoChange>),
    /// Takes out the merge of this commit, and with it the commits it merged.
    DropMerge(String),
    /// Moves the todos of `hashes`, which follow one another but for update-refs, to just
    /// after that of `after`, or to the start, past the update-refs there but those of
    /// `refs_after`, as lazygit's `MoveCommitTodos`.
    MoveCommits {
        hashes: Vec<String>,
        after: Option<String>,
        /// Refs, such as `refs/heads/topic`, to point at the last moved commit rather than the
        /// one it goes above.
        refs_after: Vec<String>,
    },
    /// Moves the pick of `fixup` to just after `original`, as a fixup of it if
    /// `change_to_fixup`, as lazygit's `MoveFixupCommitDown`.
    MoveFixupDown {
        original: String,
        fixup: String,
        change_to_fixup: bool,
    },
    /// Writes this list in place of the todos, as lazygit's `WriteRebaseTodo`.
    Write(String),
}

/// A todo the commits panel shows, which moves among the others.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TodoTarget {
    /// The todo of the commit by a hash its abbreviation is a prefix of.
    Commit(String),
    /// The update-ref of this ref.
    UpdateRef(String),
}

/// A commit, by a hash its todo's abbreviation is a prefix of, to give a command and flag.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TodoChange {
    pub hash: String,
    pub command: TodoCommand,
    pub flag: String,
}

impl TodoChange {
    pub fn new(hash: impl Into<String>, command: TodoCommand) -> Self {
        Self {
            hash: hash.into(),
            command,
            flag: String::new(),
        }
    }
}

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

/// A rebase of the checked-out branch onto another, as lazygit's `RebaseOntoRef` offers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RebaseOnto {
    /// The full name of the other branch, which a tag can't be taken for.
    pub branch: String,
    /// The commit that is left behind with those below it, rather than those `branch` has.
    pub marked_base: Option<String>,
    /// Whether it stops before the first todo, for them to be changed.
    pub interactive: bool,
}

impl RebaseOnto {
    /// The commit or branch whose commits aren't rebased.
    fn base(&self) -> &str {
        self.marked_base.as_ref().unwrap_or(&self.branch)
    }
}

/// How a rebase, or a step of what is under way, ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ran {
    Done,
    /// It stopped for conflicts to be resolved.
    Conflicts,
}

impl Repo {
    /// `git rebase --interactive` onto `base`, or from the root, as lazygit's
    /// `PrepareInteractiveRebaseCommand`, with `editor`, poorgit's executable, as the sequence
    /// editor making `edit`.
    pub fn rebase_command(
        &self,
        editor: &Path,
        base: Option<&str>,
        edit: &TodoEdit,
    ) -> Result<GitCommand> {
        let mut command = GitCommand::writing(
            &self.workdir,
            [
                "rebase",
                "--interactive",
                "--autostash",
                "--keep-empty",
                "--no-autosquash",
                "--rebase-merges",
                base.unwrap_or("--root"),
            ],
        );
        command.env.extend(english_without_editor());
        command.env.extend(sequence_editor(editor, edit)?);
        command.on_lock_error = self.resume_rebase();
        Ok(command)
    }

    /// The command that does `rebase`, as `rebase_command`.
    pub fn rebase_onto_command(&self, editor: &Path, rebase: &RebaseOnto) -> Result<GitCommand> {
        let edit = if rebase.interactive {
            TodoEdit::Break(Vec::new())
        } else {
            TodoEdit::Change(Vec::new())
        };
        let mut command = self.rebase_command(editor, Some(rebase.base()), &edit)?;
        // Before the base, which comes last.
        let at = command.args.len().saturating_sub(1);
        let onto = ["--onto", &rebase.branch].map(Into::into);
        command.args.splice(at..at, onto);
        Ok(command)
    }

    /// What `rebase` would lose for good. Fails where it would end what is under way, or drop the
    /// branch's commits rather than rebase them.
    pub fn rebase_onto_losses(&self, rebase: &RebaseOnto) -> Result<Vec<DiscardLoss>> {
        // `--autostash` has git rebase over a merge or the like, and forget it.
        self.check_nothing_under_way()?;
        if let Some(marked) = &rebase.marked_base {
            if self.is_in_head(marked)? != Some(true) {
                bail!(
                    "{} is marked as the base commit, and isn't in the checked-out branch",
                    crate::short_hash(marked)
                );
            }
            if *marked == self.head_hash()? {
                bail!("there are no commits above the marked base commit to rebase");
            }
        }
        let mut written = self.deleted_between(&rebase.branch, "HEAD")?;
        written.extend(self.deleted_since(Some(rebase.base()))?);
        self.losses_stashing(written)
    }

    /// What resumes a rebase a lock stopped partway through.
    fn resume_rebase(&self) -> LockRecovery {
        LockRecovery::ResumeRebase {
            git_dir: self.repo.git_dir().to_owned(),
            comment_char: self.comment_char(),
        }
    }

    /// `git rebase --interactive` as `rebase_command`, but with git's editor open on the
    /// messages it asks for, as rewording in the editor does.
    pub fn rebase_in_editor_command(
        &self,
        editor: &Path,
        base: Option<&str>,
        edit: &TodoEdit,
    ) -> Result<GitCommand> {
        let mut command = self.rebase_command(editor, base, edit)?;
        command.env.retain(|(name, _)| name != "GIT_EDITOR");
        Ok(command)
    }

    /// `git rebase --interactive` as `rebase_command`, keeping the commits that become empty,
    /// as one does that a patch moved below it already has.
    pub fn rebase_keeping_emptied_command(
        &self,
        editor: &Path,
        base: Option<&str>,
        edit: &TodoEdit,
    ) -> Result<GitCommand> {
        let mut command = self.rebase_command(editor, base, edit)?;
        // Before the base, which comes last.
        let at = command.args.len().saturating_sub(1);
        command.args.insert(at, "--empty=keep".into());
        Ok(command)
    }

    /// `git rebase --edit-todo`, writing `todos` in place of the stopped rebase's, for git to
    /// tidy up after, such as the update-refs it was to make.
    fn rewrite_rebase_todos_command(&self, editor: &Path, todos: &[Todo]) -> Result<GitCommand> {
        let mut command = GitCommand::writing(&self.workdir, ["rebase", "--edit-todo"]);
        let content = write_todos(todos, self.comment_char());
        command.env.extend(english_without_editor());
        command
            .env
            .extend(sequence_editor(editor, &TodoEdit::Write(content))?);
        Ok(command)
    }

    /// Deletes the update-refs of `references` from the stopped rebase's todos, as lazygit's
    /// `DeleteUpdateRefTodos`, giving the commits of `changes` their command.
    pub fn delete_update_ref_todos_command(
        &self,
        editor: &Path,
        references: &[String],
        changes: &[TodoChange],
    ) -> Result<GitCommand> {
        let mut todos = self.rebase_todos()?;
        for reference in references {
            let index = todos
                .iter()
                .position(|todo| todo.command == TodoCommand::UpdateRef && &todo.text == reference)
                .with_context(|| format!("{reference} isn't in the rebase's todos"))?;
            todos.remove(index);
        }
        let todos = edit_todos(todos, &TodoEdit::Change(changes.to_vec()))?;
        self.rewrite_rebase_todos_command(editor, &todos)
    }

    /// `git rebase --autosquash` onto `base`, or from the root, melding the
    /// `fixup!`, `squash!` and `amend!` commits above it into theirs, as lazygit's
    /// `SquashAllAboveFixupCommits`.
    pub fn autosquash_command(&self, base: Option<&str>) -> GitCommand {
        let mut command = GitCommand::writing(
            &self.workdir,
            [
                "rebase",
                "--interactive",
                "--rebase-merges",
                "--autostash",
                "--autosquash",
                base.unwrap_or("--root"),
            ],
        );
        command.env.extend(english_without_editor());
        // The todos git lines up are the ones wanted.
        command
            .env
            .push(("GIT_SEQUENCE_EDITOR".to_owned(), "true".to_owned()));
        command.on_lock_error = self.resume_rebase();
        command
    }

    /// Rewords `HEAD`, keeping what it changes, as lazygit's `RewordLastCommit`.
    pub fn reword_head_command(&self, summary: &str, description: &str) -> GitCommand {
        let mut args = vec![
            "commit",
            "--allow-empty",
            "--amend",
            "--only",
            "-m",
            summary,
        ];
        if !description.is_empty() {
            args.extend(["-m", description]);
        }
        GitCommand::writing(&self.workdir, &args)
    }

    /// Rewords `HEAD` in git's editor, which starts with `message`, or with the one it has.
    pub fn reword_head_in_editor_command(&self, message: Option<&str>) -> GitCommand {
        let mut args = vec!["commit", "--allow-empty", "--amend", "--only"];
        args.extend(crate::editing(message));
        GitCommand::writing(&self.workdir, args)
    }

    /// Commits the index as a `fixup!` of `hash`.
    pub fn fixup_commit_command(&self, hash: &str) -> GitCommand {
        GitCommand::writing(&self.workdir, ["commit", &format!("--fixup={hash}")])
    }

    /// Commits an `amend!` of commit `hash`, giving it the message `summary` and `description`,
    /// with the index's changes if `with_changes`, as lazygit's `CreateAmendCommit`.
    pub fn amend_commit_command(
        &self,
        hash: &str,
        summary: &str,
        description: &str,
        with_changes: bool,
    ) -> Result<GitCommand> {
        let original = self.commit_message(hash)?;
        let amend = format!("amend! {}", original.lines().next().unwrap_or_default());
        let message = if description.is_empty() {
            summary.to_owned()
        } else {
            format!("{summary}\n\n{description}")
        };
        let mut args = vec!["commit", "-m", &amend, "-m", &message];
        if !with_changes {
            args.extend(["--only", "--allow-empty"]);
        }
        Ok(GitCommand::writing(&self.workdir, &args))
    }

    /// Whether a rebase moves the branches pointing at the commits it rebases, as
    /// `rebase.updateRefs` has it.
    pub fn updates_refs(&self) -> bool {
        self.repo
            .config_snapshot()
            .boolean("rebase.updateRefs")
            .unwrap_or(false)
    }

    /// The commit `HEAD` is at, in full.
    pub fn head_hash(&self) -> Result<String> {
        let id = self.head_id()?.context("there are no commits yet")?;
        Ok(id.to_string())
    }

    /// Fails if `HEAD` has moved from the commit `head`, if any, that something was planned on.
    pub fn check_head_is_still(&self, head: Option<&str>) -> Result<()> {
        if head.is_some() {
            let now = self.head_id()?.map(|id| id.to_string());
            ensure!(
                now.as_deref() == head,
                "HEAD has moved since you chose this, so nothing was done. Look at the commits \
                 again before you retry."
            );
        }
        Ok(())
    }

    /// The first paragraph of commit `hash`'s message, on one line.
    pub fn commit_subject(&self, hash: &str) -> Result<String> {
        let commit = self.find_commit(hash)?;
        Ok(commit.message()?.summary().to_str_lossy().into_owned())
    }

    /// The author of commit `hash`, as `Name <email>`.
    pub fn commit_author(&self, hash: &str) -> Result<String> {
        let commit = self.find_commit(hash)?;
        let author = commit.author()?;
        Ok(format!("{} <{}>", author.name, author.email))
    }

    /// Commit `hash`'s whole message, with its line breaks as `\n`.
    pub fn commit_message(&self, hash: &str) -> Result<String> {
        Ok(self
            .find_commit(hash)?
            .message_raw()?
            .to_str_lossy()
            .trim()
            .replace("\r\n", "\n"))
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
            let operation = self.operation();
            let emptied = (message.contains("No changes - did you forget to use")
                // `git am` says so too of a patch that didn't apply, which skipping would lose.
                && operation != Some(Operation::ApplyPatches))
                || message.contains("The previous cherry-pick is now empty");
            match operation {
                Some(operation) if emptied => {
                    command = self.operation_command(operation, OperationStep::Skip);
                }
                // Finished already.
                _ if message.contains("No rebase in progress?") => return Ok(Ran::Done),
                _ if stopped_for_conflicts(&message) => return Ok(Ran::Conflicts),
                _ => return Err(error),
            }
        }
    }

    /// Continues the rebase under way, first committing a pick it stopped before committing,
    /// which `--continue` won't.
    pub fn continue_rebase(&self) -> Result<Ran> {
        if self.commit_stopped_pick()? == Ran::Conflicts {
            return Ok(Ran::Conflicts);
        }
        self.run_to_conflicts(self.operation_command(Operation::Rebase, OperationStep::Continue))
    }

    /// Continues the rebase under way, or skips the commit it stopped at, to where it stops to
    /// edit commit `hash`. Fails rather than go on where it won't.
    pub(crate) fn go_on_to_edit(&self, step: OperationStep, hash: &str) -> Result<Ran> {
        if step == OperationStep::Continue {
            if self.commit_stopped_pick()? == Ran::Conflicts {
                return Ok(Ran::Conflicts);
            }
            if self.rebase_reached(hash) {
                return Ok(Ran::Done);
            }
        }
        let stops =
            |todo: &Todo| todo.command == TodoCommand::Edit && same_commit(&todo.commit, hash);
        if !self.rebase_todos()?.iter().any(stops) {
            bail!("the rebase won't stop to edit {}", crate::short_hash(hash));
        }
        let ran = self.run_to_conflicts(self.operation_command(Operation::Rebase, step))?;
        if ran == Ran::Done && !self.rebase_reached(hash) {
            bail!("the rebase stopped before {}", crate::short_hash(hash));
        }
        Ok(ran)
    }

    fn commit_stopped_pick(&self) -> Result<Ran> {
        let Some(commit) = self.commit_pick_rebase_stopped_at_command() else {
            return Ok(Ran::Done);
        };
        let ran = self.run_to_conflicts(commit)?;
        if ran == Ran::Done {
            // Picked again, it would be empty, which the rebase may keep.
            self.drop_rescheduled_todo()?;
        }
        Ok(ran)
    }

    fn drop_rescheduled_todo(&self) -> Result<()> {
        let Some(done) = self.done_todos()? else {
            return Ok(());
        };
        self.edit_rebase_todos(|mut todos| {
            if was_rescheduled(&done, &todos) {
                todos.remove(0);
            }
            Ok(todos)
        })
    }

    /// Rewords the commit a rebase stops at by `stop`, as lazygit's `RewordCommit`: stopped at,
    /// it is `HEAD` to amend. `editor` is poorgit's executable.
    pub fn reword_commit(
        &self,
        editor: &Path,
        stop: &RebaseStop,
        summary: &str,
        description: &str,
    ) -> Result<Ran> {
        let start = self.rebase_command(editor, stop.base.as_deref(), &stop.edit)?;
        let ran = self.run_to_conflicts(start)?;
        if ran == Ran::Conflicts {
            return Ok(ran);
        }
        self.reword_head_command(summary, description).run()?;
        self.run_to_conflicts(self.operation_command(Operation::Rebase, OperationStep::Continue))
    }

    /// Amends commit `hash` with the index by a rebase onto `base`, or from the root, as
    /// lazygit's `AmendTo`: a fixup commit is moved down to its commit and melded in. `editor` is
    /// poorgit's executable.
    pub fn amend_into_commit(&self, editor: &Path, base: Option<&str>, hash: &str) -> Result<Ran> {
        self.fixup_commit_command(hash).run()?;
        let edit = TodoEdit::MoveFixupDown {
            original: hash.to_owned(),
            fixup: self.head_hash()?,
            change_to_fixup: true,
        };
        self.run_to_conflicts(self.rebase_command(editor, base, &edit)?)
    }

    /// `git <operation> --continue`, `--skip` or `--abort`, keeping the messages git suggests
    /// rather than opening an editor for them.
    pub fn operation_command(&self, operation: Operation, step: OperationStep) -> GitCommand {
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
        let mut command = GitCommand::writing(&self.workdir, args);
        command.env.extend(english_without_editor());
        let progress = |file: &str| LockRecovery::RetryUntilProgress {
            progress: self.repo.git_dir().join(file),
        };
        command.on_lock_error = match (operation, step) {
            (_, "--abort") | (Operation::Merge | Operation::SquashMerge, _) => LockRecovery::Retry,
            (Operation::Rebase, _) => self.resume_rebase(),
            (Operation::CherryPick | Operation::Revert, _) => progress("sequencer/todo"),
            (Operation::ApplyPatches, _) => progress("rebase-apply/next"),
        };
        command
    }

    /// What `step` of `operation` would lose for good. To abort or skip, git resets the working tree
    /// over ignored files, and for a rebase over all else that is in the way. To go on, it writes
    /// the files of the commits left, over ignored ones too.
    pub fn step_losses(
        &self,
        operation: Operation,
        step: OperationStep,
    ) -> Result<Vec<DiscardLoss>> {
        if !self.has_commits()? {
            return Ok(Vec::new());
        }
        let mut losses = match (operation, step) {
            (_, OperationStep::Continue) => Vec::new(),
            (Operation::Rebase, OperationStep::Skip) => self.hard_reset_losses("HEAD")?,
            (Operation::Rebase, OperationStep::Abort) => match self.rebase_orig_head() {
                Some(from) => self.hard_reset_losses(&from)?,
                None => Vec::new(),
            },
            (Operation::ApplyPatches, OperationStep::Abort) => {
                self.losses_restoring("ORIG_HEAD")?
            }
            (Operation::CherryPick | Operation::Revert, OperationStep::Abort) => {
                let from = self.sequencer_head();
                self.losses_restoring(from.as_deref().unwrap_or("HEAD"))?
            }
            _ => self.losses_restoring("HEAD")?,
        };
        let left = match (operation, step) {
            (_, OperationStep::Abort) => Vec::new(),
            (Operation::Rebase, _) => {
                read_todos(&self.rebase_todo_path(), self.comment_char())?.unwrap_or_default()
            }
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
        losses.extend(self.losses_replaying(&picked, false)?);
        losses.extend(self.losses_replaying(&reverted, true)?);
        Ok(losses)
    }

    /// Where what is under way has stopped, if anything is.
    pub fn stop(&self) -> Option<Stop> {
        let operation = self.operation()?;
        let read = |path: &str| {
            let content = std::fs::read(self.repo.git_dir().join(path)).unwrap_or_default();
            content.as_bstr().to_string()
        };
        let picking = |head| format!("{:?} {}", self.stopped_at(head), read("sequencer/todo"));
        let rebase = self.rebase_id();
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

    /// What tells the rebase under way from others: where it started, what it is onto, and when it
    /// started, where the filesystem says, as the same rebase can be started again.
    fn rebase_id(&self) -> Option<String> {
        ["rebase-merge", "rebase-apply"]
            .into_iter()
            .find_map(|dir| {
                let dir = self.repo.git_dir().join(dir);
                let from = std::fs::read_to_string(dir.join("orig-head")).ok()?;
                let onto = std::fs::read_to_string(dir.join("onto")).ok()?;
                let started = dir.metadata().and_then(|metadata| metadata.created()).ok();
                Some(format!("{} {} {started:?}", from.trim(), onto.trim()))
            })
    }

    /// The commit that the rebase under way started from.
    fn rebase_orig_head(&self) -> Option<String> {
        ["rebase-merge", "rebase-apply"]
            .into_iter()
            .find_map(|dir| {
                let path = self.repo.git_dir().join(dir).join("orig-head");
                Some(std::fs::read_to_string(path).ok()?.trim().to_owned())
            })
    }

    /// What is under way, as lazygit's `GetWorkingTreeState` finds it.
    pub fn operation(&self) -> Option<Operation> {
        let git_dir = self.repo.git_dir();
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

    /// Whether `SQUASH_MSG` is of a squash that conflicted in the rebase under way, which git
    /// copies it from `message-squash` for, rather than of a squash merge.
    fn squash_belongs_to_rebase(&self) -> bool {
        let read = |path: PathBuf| std::fs::read(path).ok();
        read(self.rebase_merge_dir().join("message-squash"))
            .is_some_and(|message| read(self.repo.git_dir().join("SQUASH_MSG")) == Some(message))
    }

    /// The commit that `head`, `CHERRY_PICK_HEAD` or `REVERT_HEAD`, names, if git stopped at
    /// one. It is a file, or in a reftable repository a ref.
    pub(crate) fn stopped_at(&self, head: &str) -> Option<String> {
        if self.uses_reftable() {
            return Some(self.cli_root_ref(head).ok()??.to_string());
        }
        let commit = std::fs::read_to_string(self.repo.git_dir().join(head)).ok()?;
        Some(commit.trim().to_owned())
    }

    /// Whether `CHERRY_PICK_HEAD`, `head`, is a pick of the rebase under way rather than a
    /// cherry-pick, as lazygit's `cherryPickHeadBelongsToRebase`: a rebase writes it once it has
    /// applied a pick, and removes it once it has committed it. It is left where the pick
    /// conflicted, which `stopped-sha` names, and where git couldn't commit it, as a lock error
    /// stops it, without writing `stopped-sha`, which the last todo done names.
    fn belongs_to_rebase(&self, head: &str) -> bool {
        let rebase = self.rebase_merge_dir();
        let names = |hash: &str| !hash.is_empty() && head.starts_with(hash);
        if std::fs::read_to_string(rebase.join("stopped-sha"))
            .is_ok_and(|stopped| names(stopped.trim()))
        {
            return true;
        }
        let done = self.done_todos().ok().flatten().unwrap_or_default();
        done.last().is_some_and(|todo| names(&todo.commit))
    }

    /// Whether the rebase under way applied a pick but stopped before committing it, as
    /// lazygit's `rebaseStoppedBeforeCommittingPick`. `git rebase --continue` won't commit it,
    /// with no `message` file such as git writes where a pick conflicts. git 2.56 writes one
    /// here too, and does commit it.
    pub fn rebase_stopped_before_committing_pick(&self) -> bool {
        !self.rebase_merge_dir().join("message").exists()
            && self
                .stopped_at("CHERRY_PICK_HEAD")
                .is_some_and(|head| self.belongs_to_rebase(&head))
    }

    /// The todos of the interactive rebase under way, the last first as the commits panel lists
    /// them, each with its commit; below them the commit the rebase stopped at for conflicts,
    /// as lazygit's `getRebasingCommits` has them.
    pub fn rebasing_commits(&self) -> Result<Vec<Commit>> {
        let Some(todos) = read_todos(&self.rebase_todo_path(), self.comment_char())? else {
            return Ok(Vec::new());
        };
        let mut commits = Vec::new();
        // A merge that conflicts in a rebase is under way too, and is the todo it stopped at.
        if matches!(
            self.operation(),
            Some(Operation::Rebase | Operation::Merge | Operation::SquashMerge)
        ) && let Some(conflicted) = self.conflicted_todo(&todos)?
            && let Some(commit) = self.todo_commit(&conflicted, CommitStatus::Conflicted)?
        {
            commits.push(commit);
        }
        for todo in &todos {
            if let Some(commit) = self.todo_commit(todo, CommitStatus::Rebasing)? {
                commits.push(commit);
            }
        }
        commits.reverse();
        Ok(commits)
    }

    /// The subject of the merge the rebase under way stopped for, where it was aborted rather
    /// than finished: the rebase then goes on without the commits it merged.
    pub fn aborted_merge(&self) -> Result<Option<String>> {
        if self.operation() != Some(Operation::Rebase) {
            return Ok(None);
        }
        let Some(todos) = read_todos(&self.rebase_todo_path(), self.comment_char())? else {
            return Ok(None);
        };
        let Some(merge) = self
            .conflicted_todo(&todos)?
            .filter(|todo| todo.command == TodoCommand::Merge)
        else {
            return Ok(None);
        };
        // The labels of what it merges, then `# ` and the subject.
        for label in merge
            .text
            .split_whitespace()
            .take_while(|word| *word != "#")
        {
            // git labels the commits it rebases, and names the others by their hash.
            let mut merged = self.is_in_head(&format!("refs/rewritten/{label}"))?;
            if merged.is_none() {
                merged = self.is_in_head(label)?;
            }
            if merged == Some(false) {
                let commit = self.todo_commit(&merge, CommitStatus::Rebasing)?;
                return Ok(Some(match (commit, merge.text.split_once("# ")) {
                    (Some(commit), _) => commit.subject,
                    (None, Some((_, subject))) => subject.to_owned(),
                    (None, None) => merge.text,
                }));
            }
        }
        Ok(None)
    }

    pub(crate) fn check_nothing_under_way(&self) -> Result<()> {
        if let Some(operation) = self.operation() {
            let name = match operation {
                Operation::ApplyPatches => "patch series",
                _ => operation.command(),
            };
            bail!("a {name} is under way: continue or abort it first");
        }
        Ok(())
    }

    /// Whether `HEAD` has `revision` among its ancestors, or `None` if there is no such revision.
    pub fn is_in_head(&self, revision: &str) -> Result<Option<bool>> {
        if self.uses_reftable() {
            return self.cli_is_in_head(revision);
        }
        let commit = format!("{revision}^{{commit}}");
        let (Ok(commit), Some(head)) =
            (self.repo.rev_parse_single(commit.as_str()), self.head_id()?)
        else {
            return Ok(None);
        };
        Ok(Some(self.repo.is_ancestor(commit, head)?))
    }

    fn cli_is_in_head(&self, revision: &str) -> Result<Option<bool>> {
        let output = self
            .reading(&["merge-base", "--is-ancestor", revision, "HEAD"])
            .output()?;
        Ok(match output.status.code() {
            Some(0) => Some(true),
            Some(1) => Some(false),
            _ => None,
        })
    }

    /// Changes the todos of the interactive rebase under way, as lazygit's `EditRebaseTodo`.
    pub fn change_rebase_todos(&self, changes: &[TodoChange]) -> Result<()> {
        let edit = TodoEdit::Change(changes.to_vec());
        self.edit_rebase_todos(|todos| edit_todos(todos, &edit))
    }

    /// Moves `targets` past `by` of the todos the commits panel shows, down the panel (earlier
    /// in the list) for a positive `by` and up it for a negative one, as lazygit's `MoveTodos`.
    pub fn move_rebase_todos(&self, targets: &[TodoTarget], by: isize) -> Result<()> {
        self.edit_rebase_todos(|mut todos| {
            for _ in 0..by.unsigned_abs() {
                todos = move_todos(todos, targets, by < 0)?;
            }
            Ok(todos)
        })
    }

    /// Makes the stopped rebase's todo of commit `hash` act on `replacement` instead, as
    /// lazygit's `ChangeTodoCommit`.
    pub fn replace_rebase_todo_commit(&self, hash: &str, replacement: &str) -> Result<()> {
        self.edit_rebase_todos(|mut todos| {
            let todo = todos
                .iter_mut()
                .find(|todo| same_commit(&todo.commit, hash))
                .with_context(|| format!("{hash} isn't in the rebase's todos"))?;
            replacement.clone_into(&mut todo.commit);
            Ok(todos)
        })
    }

    fn edit_rebase_todos(&self, change: impl FnOnce(Vec<Todo>) -> Result<Vec<Todo>>) -> Result<()> {
        edit_todos_at(&self.rebase_todo_path(), self.comment_char(), change)
    }

    /// Whether commit `hash` is the last the rebase under way got to, not to be done again.
    pub(crate) fn rebase_reached(&self, hash: &str) -> bool {
        let todos = read_todos(&self.rebase_todo_path(), self.comment_char());
        let (Ok(Some(done)), Ok(Some(todos))) = (self.done_todos(), todos) else {
            return false;
        };
        done.last()
            .is_some_and(|last| same_commit(&last.commit, hash))
            && !was_rescheduled(&done, &todos)
    }

    fn rebase_todos(&self) -> Result<Vec<Todo>> {
        let path = self.rebase_todo_path();
        let content = std::fs::read_to_string(&path)
            .with_context(|| format!("couldn't read {}", path.display()))?;
        parse_todos(&content, self.comment_char())
    }

    /// The todos that the rebase under way is done with, if it has got to any.
    fn done_todos(&self) -> Result<Option<Vec<Todo>>> {
        read_todos(&self.rebase_merge_dir().join("done"), self.comment_char())
    }

    fn rebase_todo_path(&self) -> PathBuf {
        self.rebase_merge_dir().join("git-rebase-todo")
    }

    /// The branch the rebase under way rebases, as lazygit's `NameOfBranchBeingRebased`:
    /// `None` for one started on a detached `HEAD`.
    pub fn rebased_branch(&self) -> Option<String> {
        rebased_branch_in(self.repo.git_dir())
    }

    fn rebase_merge_dir(&self) -> PathBuf {
        self.repo.git_dir().join("rebase-merge")
    }

    /// The commit git stopped at as it failed to apply it, as lazygit's
    /// `getConflictedCommitImpl` finds it in the todos done.
    fn conflicted_todo(&self, todos: &[Todo]) -> Result<Option<Todo>> {
        let dir = self.rebase_merge_dir();
        let done = self.done_todos()?.unwrap_or_default();
        let Some(last) = done.last() else {
            return Ok(None);
        };
        let stopped_without_conflicts = match last.command {
            TodoCommand::Break | TodoCommand::Exec | TodoCommand::Reword => true,
            // The `amend` file is written once an edit's commit has been picked, and a
            // multi-commit cherry-pick since takes away `message` too.
            TodoCommand::Edit => dir.join("amend").exists() || !dir.join("message").exists(),
            _ => false,
        };
        // A merge made anew has no commit.
        let applies = !last.commit.is_empty() || last.command == TodoCommand::Merge;
        if stopped_without_conflicts || !applies || was_rescheduled(&done, todos) {
            return Ok(None);
        }
        Ok(Some(last.clone()))
    }

    /// `todo` as a commit of the commits panel: the commit it acts on, or for an update-ref or
    /// exec, one with no hash named after what it does. `None` for labels, resets and the like.
    pub(crate) fn todo_commit(&self, todo: &Todo, status: CommitStatus) -> Result<Option<Commit>> {
        let action = Some(TodoAction {
            command: todo.command,
            flag: todo.flag.clone(),
        });
        match todo.command {
            TodoCommand::UpdateRef | TodoCommand::Exec => {
                return Ok(Some(Commit {
                    hash: String::new(),
                    parents: Vec::new(),
                    author_name: String::new(),
                    author_email: String::new(),
                    timestamp: 0,
                    subject: todo.text.clone(),
                    tags: Vec::new(),
                    status,
                    action,
                    off_head: false,
                    renamed_paths: Vec::new(),
                }));
            }
            _ if todo.commit.is_empty() => return Ok(None),
            _ => {}
        }
        // A commit that can't be found, rewritten since say, is left out as lazygit does.
        let Some(commit) = self.todo_commit_object(&todo.commit) else {
            return Ok(None);
        };
        let id = commit.id;
        let author = commit.author()?;
        Ok(Some(Commit {
            hash: id.to_string(),
            parents: commit.parent_ids().map(|id| id.to_string()).collect(),
            author_name: author.name.to_str_lossy().into_owned(),
            author_email: author.email.to_str_lossy().into_owned(),
            timestamp: author.time()?.seconds,
            subject: commit.message()?.summary().to_str_lossy().into_owned(),
            tags: Vec::new(),
            status,
            action,
            off_head: false,
            renamed_paths: Vec::new(),
        }))
    }

    /// The commit a todo names. git writes whole hashes to `rebase-merge` once its sequence
    /// editor is done, so an abbreviated one, written by hand, is the rare one asked of git.
    fn todo_commit_object(&self, commit: &str) -> Option<gix::Commit<'_>> {
        let id = match gix::ObjectId::from_hex(commit.as_bytes()) {
            Ok(id) => id,
            Err(_) => {
                let output = self
                    .reading(&[
                        "rev-parse",
                        "--verify",
                        format!("{commit}^{{commit}}").as_str(),
                    ])
                    .output()
                    .ok()
                    .filter(|output| output.status.success())?;
                gix::ObjectId::from_hex(output.stdout.trim()).ok()?
            }
        };
        self.repo.find_commit(id).ok()
    }

    /// `core.commentChar`, which git starts the todo list's comments with: `#` unless set to a
    /// single other character.
    pub(crate) fn comment_char(&self) -> char {
        comment_char_from(
            self.repo
                .config_snapshot()
                .string("core.commentChar")
                .map(|value| value.to_str_lossy().into_owned()),
        )
    }
}

/// Changes the todo list at `path` as the rebase that started poorgit as its sequence editor
/// asks, in the environment it was started with.
pub fn edit_todo_file(path: &Path) -> Result<()> {
    let edit = std::env::var(TODO_EDIT_VAR).with_context(|| {
        format!("poorgit edits a rebase's todos only when {TODO_EDIT_VAR} says how")
    })?;
    let edit: TodoEdit = serde_json::from_str(&edit).context("reading how to edit the todos")?;
    // git runs the sequence editor in the repository, with its config, and variables that name it.
    // It also puts its own programs first on `PATH`, so a plain `git` is the one that rebases,
    // while this process hasn't read poorgit's config to know its `git.path`.
    let output = std::process::Command::new("git")
        .args(["config", "--get", "core.commentChar"])
        .output()
        .context("couldn't run git config")?;
    let configured = output
        .status
        .success()
        .then(|| output.stdout.to_str_lossy().trim().to_owned());
    let comment_char = comment_char_from(configured);
    edit_todos_at(path, comment_char, |todos| {
        edit_todos(without_copied_branch_refs(todos), &edit)
    })
}

/// The branch a rebase under way in the worktree of `git_dir` rebases.
pub(crate) fn rebased_branch_in(git_dir: &Path) -> Option<String> {
    ["rebase-merge", "rebase-apply"]
        .into_iter()
        .find_map(|dir| {
            let head_name = std::fs::read_to_string(git_dir.join(dir).join("head-name")).ok()?;
            head_name
                .trim()
                .strip_prefix("refs/heads/")
                .map(str::to_owned)
        })
}

fn comment_char_from(configured: Option<String>) -> char {
    let configured = configured.unwrap_or_default();
    let mut chars = configured.chars();
    match (chars.next(), chars.next()) {
        (Some(only), None) => only,
        _ => '#',
    }
}

/// The todo list at `path`, if it can be read.
pub(crate) fn read_todos(path: &Path, comment_char: char) -> Result<Option<Vec<Todo>>> {
    match std::fs::read_to_string(path) {
        Ok(content) => parse_todos(&content, comment_char).map(Some),
        Err(_) => Ok(None),
    }
}

/// Rewrites the todo list at `path` as `change` has it.
fn edit_todos_at(
    path: &Path,
    comment_char: char,
    change: impl FnOnce(Vec<Todo>) -> Result<Vec<Todo>>,
) -> Result<()> {
    let content = std::fs::read_to_string(path)
        .with_context(|| format!("couldn't read {}", path.display()))?;
    let todos = change(parse_todos(&content, comment_char)?)?;
    std::fs::write(path, write_todos(&todos, comment_char))
        .with_context(|| format!("couldn't write {}", path.display()))
}

/// A new rebase's todos without the comments, nor the update-refs at the end, as lazygit's
/// `RemoveUpdateRefsForCopiedBranch`: those branches aren't part of a stack, and leaving them
/// be lets a copy of a branch be rebased without moving the original.
fn without_copied_branch_refs(todos: Vec<Todo>) -> Vec<Todo> {
    let mut todos: Vec<Todo> = todos
        .into_iter()
        .filter(|todo| todo.command != TodoCommand::Comment)
        .collect();
    let kept = todos
        .iter()
        .rposition(|todo| todo.command != TodoCommand::UpdateRef)
        .map_or(0, |last| last + 1);
    todos.truncate(kept);
    todos
}

/// The todos as `edit` leaves them.
fn edit_todos(mut todos: Vec<Todo>, edit: &TodoEdit) -> Result<Vec<Todo>> {
    match edit {
        TodoEdit::MoveCommits {
            hashes,
            after,
            refs_after,
        } => move_commits(&mut todos, hashes, after.as_deref(), refs_after)?,
        TodoEdit::MoveFixupDown {
            original,
            fixup,
            change_to_fixup,
        } => {
            let mut moved = todos.remove(find_todo(&todos, fixup, |command| {
                command == TodoCommand::Pick
            })?);
            let index = find_todo(&todos, original, |command| {
                matches!(command, TodoCommand::Pick | TodoCommand::Merge)
            })?;
            if *change_to_fixup {
                moved.command = TodoCommand::Fixup;
            }
            todos.insert(index + 1, moved);
        }
        TodoEdit::Write(content) => {
            // Comments are left out of what is written, so the character doesn't matter.
            todos = parse_todos(content, '#')?;
        }
        TodoEdit::Change(changes) => change_todos(&mut todos, changes)?,
        TodoEdit::Break(changes) => {
            change_todos(&mut todos, changes)?;
            todos.insert(
                0,
                Todo {
                    command: TodoCommand::Break,
                    commit: String::new(),
                    flag: String::new(),
                    text: String::new(),
                },
            );
        }
        TodoEdit::DropMerge(hash) => {
            let merges: Vec<usize> = todos
                .iter()
                .enumerate()
                .filter(|(_, todo)| {
                    todo.command == TodoCommand::Merge
                        && todo.flag == "-C"
                        && same_commit(&todo.commit, hash)
                })
                .map(|(index, _)| index)
                .collect();
            let [index] = merges[..] else {
                bail!(
                    "expected one merge of {hash} in the rebase's todos, found {}",
                    merges.len()
                );
            };
            todos.remove(index);
        }
    }
    Ok(todos)
}

fn find_todo(todos: &[Todo], hash: &str, is: impl Fn(TodoCommand) -> bool) -> Result<usize> {
    todos
        .iter()
        .position(|todo| is(todo.command) && same_commit(&todo.commit, hash))
        .with_context(|| format!("{hash} isn't in the rebase's todos"))
}

/// Moves the todos of commits `hashes` after that of `after`, or to the start.
fn move_commits(
    todos: &mut Vec<Todo>,
    hashes: &[String],
    after: Option<&str>,
    refs_after: &[String],
) -> Result<()> {
    let indices = hashes
        .iter()
        .map(|hash| find_todo(todos, hash, |_| true))
        .collect::<Result<Vec<_>>>()?;
    let (Some(&start), Some(&end)) = (indices.iter().min(), indices.iter().max()) else {
        return Ok(());
    };
    // The update-refs between them move along, so each commit stays on its branch.
    let between = todos.get(start..=end).unwrap_or_default();
    let commits = between
        .iter()
        .filter(|todo| !todo.commit.is_empty())
        .count();
    if commits != hashes.len()
        || between.iter().any(|todo| {
            todo.commit.is_empty()
                && !matches!(todo.command, TodoCommand::UpdateRef | TodoCommand::Comment)
        })
    {
        bail!("the commits to move don't follow one another in the rebase's todos");
    }
    let moved: Vec<Todo> = todos.drain(start..=end).collect();
    let start = match after {
        Some(after) => find_todo(todos, after, |_| true)? + 1,
        // At the start, after the labels and resets that set up for the commits.
        None => todos
            .iter()
            .position(|todo| !todo.commit.is_empty() || todo.command == TodoCommand::UpdateRef)
            .unwrap_or(todos.len()),
    };
    let end = todos[start..]
        .iter()
        .position(|todo| !matches!(todo.command, TodoCommand::UpdateRef | TodoCommand::Comment))
        .map_or(todos.len(), |skip| start + skip);
    // The branches pointing at the commit they go above stay with that commit, but for those of
    // `refs_after`, which point at the last of them instead.
    let (later, earlier): (Vec<Todo>, Vec<Todo>) = todos.drain(start..end).partition(|todo| {
        todo.command == TodoCommand::UpdateRef && refs_after.contains(&todo.text)
    });
    todos.splice(start..start, earlier.into_iter().chain(moved).chain(later));
    Ok(())
}

fn change_todos(todos: &mut [Todo], changes: &[TodoChange]) -> Result<()> {
    for change in changes {
        let todo = todos
            .iter_mut()
            .find(|todo| same_commit(&todo.commit, &change.hash))
            .with_context(|| format!("{} isn't in the rebase's todos", change.hash))?;
        // git rewords a merge as `merge -c`, and refuses `reword`.
        if todo.command == TodoCommand::Merge && change.command == TodoCommand::Reword {
            "-c".clone_into(&mut todo.flag);
            continue;
        }
        todo.command = change.command;
        todo.flag.clone_from(&change.flag);
    }
    Ok(())
}

/// The todos with each of `targets` moved past the next one the commits panel shows, which are
/// those of commits, update-refs and execs, later in the list if `later`.
fn move_todos(mut todos: Vec<Todo>, targets: &[TodoTarget], later: bool) -> Result<Vec<Todo>> {
    let is_target = |todo: &Todo, target: &TodoTarget| match target {
        TodoTarget::Commit(hash) => same_commit(&todo.commit, hash),
        TodoTarget::UpdateRef(reference) => {
            todo.command == TodoCommand::UpdateRef && &todo.text == reference
        }
    };
    let shown = |todo: &Todo| {
        !todo.commit.is_empty()
            || matches!(todo.command, TodoCommand::UpdateRef | TodoCommand::Exec)
    };
    let mut from = targets
        .iter()
        .map(|target| {
            todos
                .iter()
                .position(|todo| is_target(todo, target))
                .context("the todo to move isn't in the rebase's todos")
        })
        .collect::<Result<Vec<_>>>()?;
    // The one furthest along goes first, so that each passes a todo that isn't moving.
    from.sort_unstable();
    if later {
        from.reverse();
    }
    for from in from {
        let to = if later {
            todos[from + 1..]
                .iter()
                .position(shown)
                .map(|skip| from + 1 + skip)
        } else {
            todos[..from].iter().rposition(shown)
        }
        .context("the todo can't move any further")?;
        let moved = todos.remove(from);
        todos.insert(to, moved);
    }
    Ok(todos)
}

/// The variables that make poorgit, `editor`, git's sequence editor making `edit`.
fn sequence_editor(editor: &Path, edit: &TodoEdit) -> Result<[(String, String); 2]> {
    Ok([
        (
            "GIT_SEQUENCE_EDITOR".to_owned(),
            format!(
                "{} {EDIT_TODO_ARG}",
                quote_for_sh(&editor.to_string_lossy())
            ),
        ),
        (TODO_EDIT_VAR.to_owned(), serde_json::to_string(edit)?),
    ])
}

/// Whether a todo's commit, abbreviated or not, is `hash`, as lazygit's `equalHash`.
fn same_commit(todo_commit: &str, hash: &str) -> bool {
    let common = todo_commit.len().min(hash.len());
    common > 0 && todo_commit.get(..common) == hash.get(..common)
}

/// Whether git put the last todo done back at the top of the list to do again, as it does for
/// an exec that failed, or a pick that would overwrite an untracked file. Older gits append the
/// last todo that succeeded to the done list again as they do.
pub(crate) fn was_rescheduled(done: &[Todo], todos: &[Todo]) -> bool {
    let Some(first) = todos.first() else {
        return false;
    };
    match done {
        [.., last] if last == first => true,
        [.., third_last, second_last, last] => second_last == first && last == third_last,
        _ => false,
    }
}

pub fn parse_todos(content: &str, comment_char: char) -> Result<Vec<Todo>> {
    content
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| {
            parse_todo(line, comment_char).with_context(|| format!("can't read todo {line:?}"))
        })
        .collect()
}

fn parse_todo(line: &str, comment_char: char) -> Result<Todo> {
    let line = line.trim_start();
    let mut todo = Todo {
        command: TodoCommand::Comment,
        commit: String::new(),
        flag: String::new(),
        text: String::new(),
    };
    if let Some(comment) = line.strip_prefix(comment_char) {
        comment.clone_into(&mut todo.text);
        return Ok(todo);
    }
    let (word, mut rest) = split_word(line);
    todo.command = TodoCommand::parse(word).with_context(|| format!("unknown command {word:?}"))?;
    match todo.command {
        TodoCommand::Break | TodoCommand::NoOp => {}
        TodoCommand::Label
        | TodoCommand::Reset
        | TodoCommand::Exec
        | TodoCommand::UpdateRef
        | TodoCommand::Comment => {
            if rest.is_empty() {
                bail!("{word} needs an argument");
            }
            rest.clone_into(&mut todo.text);
        }
        // `merge [-C <commit>] <label>`: a merge made anew has no commit.
        TodoCommand::Merge => {
            if let Some(after) = take_flag(&mut todo, rest) {
                rest = take_commit(&mut todo, word, after)?;
            }
            if rest.is_empty() {
                bail!("{word} is missing its label");
            }
            rest.clone_into(&mut todo.text);
        }
        TodoCommand::Fixup => {
            if let Some(after) = take_flag(&mut todo, rest) {
                rest = after;
            }
            take_commit(&mut todo, word, rest)?.clone_into(&mut todo.text);
        }
        TodoCommand::Pick
        | TodoCommand::Revert
        | TodoCommand::Edit
        | TodoCommand::Reword
        | TodoCommand::Squash
        | TodoCommand::Drop => take_commit(&mut todo, word, rest)?.clone_into(&mut todo.text),
    }
    Ok(todo)
}

/// Reads a `-C` or `-c` at the start of `rest` into `todo`, giving what follows it.
fn take_flag<'a>(todo: &mut Todo, rest: &'a str) -> Option<&'a str> {
    let (first, after) = split_word(rest);
    (first == "-C" || first == "-c").then(|| {
        first.clone_into(&mut todo.flag);
        after
    })
}

/// Reads the commit at the start of `rest` into `todo`, giving what follows it.
fn take_commit<'a>(todo: &mut Todo, command: &str, rest: &'a str) -> Result<&'a str> {
    let (commit, after) = split_word(rest);
    if commit.is_empty() {
        bail!("{command} is missing its commit");
    }
    commit.clone_into(&mut todo.commit);
    Ok(after)
}

/// The first word of `text`, and what follows it with the spaces between taken out.
fn split_word(text: &str) -> (&str, &str) {
    let text = text.trim_start();
    match text.split_once(char::is_whitespace) {
        Some((word, rest)) => (word, rest.trim()),
        None => (text, ""),
    }
}

pub fn write_todos(todos: &[Todo], comment_char: char) -> String {
    let mut out = String::new();
    for todo in todos {
        if todo.command == TodoCommand::Comment {
            out.push(comment_char);
            out.push_str(&todo.text);
        } else {
            let words: Vec<&str> = [todo.command.name(), &todo.flag, &todo.commit, &todo.text]
                .into_iter()
                .filter(|word| !word.is_empty())
                .collect();
            out.push_str(&words.join(" "));
        }
        out.push('\n');
    }
    out
}

/// git in English, so that its conflicts are recognised, taking the messages it suggests for
/// commits rather than opening an editor.
pub(crate) fn english_without_editor() -> impl Iterator<Item = (String, String)> {
    ENGLISH
        .into_iter()
        .chain([("GIT_EDITOR", "true")])
        .map(|(name, value)| (name.to_owned(), value.to_owned()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;

    const TODOS: &str = "\
label onto

# Branch: topic
reset onto
pick 1a2b3c4 first
p 5d6e7f8 # second
fixup -C 9a8b7c6 third
exec make test
merge -C abcdef0 topic # Merge branch 'topic'
update-ref refs/heads/topic
break
update-ref refs/heads/copy
";

    fn todo(command: TodoCommand, commit: &str, flag: &str, text: &str) -> Todo {
        Todo {
            command,
            commit: commit.into(),
            flag: flag.into(),
            text: text.into(),
        }
    }

    #[test]
    fn reads_every_kind_of_todo() -> Result<()> {
        assert_eq!(
            parse_todos(TODOS, '#')?,
            [
                todo(TodoCommand::Label, "", "", "onto"),
                todo(TodoCommand::Comment, "", "", " Branch: topic"),
                todo(TodoCommand::Reset, "", "", "onto"),
                todo(TodoCommand::Pick, "1a2b3c4", "", "first"),
                todo(TodoCommand::Pick, "5d6e7f8", "", "# second"),
                todo(TodoCommand::Fixup, "9a8b7c6", "-C", "third"),
                todo(TodoCommand::Exec, "", "", "make test"),
                todo(
                    TodoCommand::Merge,
                    "abcdef0",
                    "-C",
                    "topic # Merge branch 'topic'"
                ),
                todo(TodoCommand::UpdateRef, "", "", "refs/heads/topic"),
                todo(TodoCommand::Break, "", "", ""),
                todo(TodoCommand::UpdateRef, "", "", "refs/heads/copy"),
            ]
        );
        Ok(())
    }

    #[test]
    fn writes_what_it_reads() -> Result<()> {
        let todos = parse_todos(TODOS, '#')?;
        assert_eq!(parse_todos(&write_todos(&todos, '#'), '#')?, todos);
        assert_eq!(
            write_todos(&todos[..6], '#'),
            "label onto\n# Branch: topic\nreset onto\npick 1a2b3c4 first\n\
             pick 5d6e7f8 # second\nfixup -C 9a8b7c6 third\n"
        );
        Ok(())
    }

    #[test]
    fn reads_comments_by_the_configured_character() -> Result<()> {
        assert_eq!(
            parse_todos(";a comment\npick 1a2b3c4 #1 issue\n", ';')?,
            [
                todo(TodoCommand::Comment, "", "", "a comment"),
                todo(TodoCommand::Pick, "1a2b3c4", "", "#1 issue"),
            ]
        );
        assert_eq!(comment_char_from(Some(";".into())), ';');
        assert_eq!(comment_char_from(Some("auto".into())), '#');
        assert_eq!(comment_char_from(None), '#');
        Ok(())
    }

    #[test]
    fn refuses_what_it_cant_read() {
        for line in ["frobnicate 1a2b3c4", "pick", "fixup -C", "update-ref"] {
            assert!(parse_todos(line, '#').is_err(), "{line}");
        }
    }

    #[test]
    fn changes_commands_by_abbreviated_hash_and_drops_comments_and_trailing_update_refs()
    -> Result<()> {
        let edit = TodoEdit::Change(vec![
            TodoChange::new("1a2b3c4d5e6f", TodoCommand::Edit),
            TodoChange::new("9a8b7c6", TodoCommand::Fixup),
        ]);
        let edited = edit_todos(without_copied_branch_refs(parse_todos(TODOS, '#')?), &edit)?;
        assert_eq!(
            write_todos(&edited, '#'),
            "label onto\nreset onto\nedit 1a2b3c4 first\npick 5d6e7f8 # second\n\
             fixup 9a8b7c6 third\nexec make test\nmerge -C abcdef0 topic # Merge branch 'topic'\n\
             update-ref refs/heads/topic\nbreak\n"
        );
        Ok(())
    }

    #[test]
    fn changes_the_todos_of_a_rebase_under_way_leaving_the_rest() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("git-rebase-todo");
        std::fs::write(
            &path,
            "pick 1a2b3c4 a\n# a comment\nupdate-ref refs/heads/topic\n",
        )?;
        let edit = TodoEdit::Change(vec![TodoChange::new("1a2b3c4", TodoCommand::Drop)]);
        edit_todos_at(&path, '#', |todos| edit_todos(todos, &edit))?;
        assert_eq!(
            std::fs::read_to_string(&path)?,
            "drop 1a2b3c4 a\n# a comment\nupdate-ref refs/heads/topic\n"
        );
        Ok(())
    }

    #[test]
    fn says_when_a_commit_to_change_isnt_there() -> Result<()> {
        let edit = TodoEdit::Change(vec![TodoChange::new("fffffff", TodoCommand::Drop)]);
        assert!(edit_todos(parse_todos(TODOS, '#')?, &edit).is_err());
        Ok(())
    }

    #[test]
    fn breaks_first_and_drops_a_merge() -> Result<()> {
        let todos = parse_todos("pick 1a2b3c4 a\nmerge -C abcdef0 topic\n", '#')?;
        assert_eq!(
            write_todos(
                &edit_todos(todos.clone(), &TodoEdit::Break(Vec::new()))?,
                '#'
            ),
            "break\npick 1a2b3c4 a\nmerge -C abcdef0 topic\n"
        );
        let edit = TodoEdit::Break(vec![TodoChange::new("1a2b3c4d", TodoCommand::Edit)]);
        assert_eq!(
            write_todos(&edit_todos(todos.clone(), &edit)?, '#'),
            "break\nedit 1a2b3c4 a\nmerge -C abcdef0 topic\n"
        );
        let edit = TodoEdit::DropMerge("abcdef0123".into());
        assert_eq!(
            write_todos(&edit_todos(todos, &edit)?, '#'),
            "pick 1a2b3c4 a\n"
        );
        Ok(())
    }

    const STACK: &str = "\
label onto
reset onto
pick a1 a
update-ref refs/heads/lower
pick b1 b
exec make
pick c1 c
";

    fn written(todos: &[Todo]) -> String {
        write_todos(todos, '#')
    }

    #[test]
    fn moves_a_commit_to_the_start_or_after_another_past_its_branches() -> Result<()> {
        let todos = parse_todos(STACK, '#')?;
        let moved = |hashes: &[&str], after: Option<&str>| {
            let edit = TodoEdit::MoveCommits {
                hashes: hashes.iter().map(|&hash| hash.to_owned()).collect(),
                after: after.map(str::to_owned),
                refs_after: Vec::new(),
            };
            edit_todos(todos.clone(), &edit).map(|todos| written(&todos))
        };
        assert_eq!(
            moved(&["b1"], None)?,
            "label onto\nreset onto\npick b1 b\npick a1 a\nupdate-ref refs/heads/lower\n\
             exec make\npick c1 c\n"
        );
        assert_eq!(
            moved(&["c1"], Some("a1"))?,
            "label onto\nreset onto\npick a1 a\nupdate-ref refs/heads/lower\npick c1 c\n\
             pick b1 b\nexec make\n"
        );
        assert_eq!(
            moved(&["b1", "a1"], Some("c1"))?,
            "label onto\nreset onto\nexec make\npick c1 c\npick a1 a\n\
             update-ref refs/heads/lower\npick b1 b\n",
            "with the branch between them"
        );
        assert!(
            moved(&["c1", "b1"], None).is_err(),
            "an exec between them stays"
        );
        let edit = TodoEdit::MoveCommits {
            hashes: vec!["b1".into()],
            after: Some("a1".into()),
            refs_after: vec!["refs/heads/lower".into()],
        };
        assert_eq!(
            written(&edit_todos(todos.clone(), &edit)?),
            "label onto\nreset onto\npick a1 a\npick b1 b\nupdate-ref refs/heads/lower\n\
             exec make\npick c1 c\n",
            "into the branch below, at its end"
        );
        Ok(())
    }

    #[test]
    fn moves_a_fixup_after_its_commit() -> Result<()> {
        let edit = TodoEdit::MoveFixupDown {
            original: "a1aaaa".into(),
            fixup: "c1".into(),
            change_to_fixup: true,
        };
        assert_eq!(
            written(&edit_todos(parse_todos(STACK, '#')?, &edit)?),
            "label onto\nreset onto\npick a1 a\nfixup c1 c\nupdate-ref refs/heads/lower\n\
             pick b1 b\nexec make\n"
        );
        Ok(())
    }

    #[test]
    fn moves_a_todo_past_the_next_shown_one() -> Result<()> {
        let todos = parse_todos(STACK, '#')?;
        let moved = |target: &TodoTarget, later| {
            move_todos(todos.clone(), std::slice::from_ref(target), later)
        };
        assert_eq!(
            written(&moved(&TodoTarget::Commit("a1".into()), true)?),
            "label onto\nreset onto\nupdate-ref refs/heads/lower\npick a1 a\npick b1 b\n\
             exec make\npick c1 c\n"
        );
        assert_eq!(
            written(&moved(
                &TodoTarget::UpdateRef("refs/heads/lower".into()),
                false
            )?),
            "label onto\nreset onto\nupdate-ref refs/heads/lower\npick a1 a\npick b1 b\n\
             exec make\npick c1 c\n"
        );
        assert!(moved(&TodoTarget::Commit("c1".into()), true).is_err());
        assert!(
            moved(&TodoTarget::Commit("a1".into()), false).is_err(),
            "not past a label"
        );
        Ok(())
    }

    #[test]
    fn moves_several_todos_past_the_next_shown_one() -> Result<()> {
        let todos = parse_todos(STACK, '#')?;
        let targets = [
            TodoTarget::Commit("b1".into()),
            TodoTarget::UpdateRef("refs/heads/lower".into()),
        ];
        assert_eq!(
            written(&move_todos(todos.clone(), &targets, true)?),
            "label onto\nreset onto\npick a1 a\nexec make\nupdate-ref refs/heads/lower\n\
             pick b1 b\npick c1 c\n"
        );
        assert_eq!(
            written(&move_todos(todos, &targets, false)?),
            "label onto\nreset onto\nupdate-ref refs/heads/lower\npick b1 b\npick a1 a\n\
             exec make\npick c1 c\n"
        );
        Ok(())
    }

    #[test]
    fn writes_the_todos_given() -> Result<()> {
        let edit = TodoEdit::Write("pick c1 c\n".into());
        assert_eq!(
            written(&edit_todos(parse_todos(STACK, '#')?, &edit)?),
            "pick c1 c\n"
        );
        Ok(())
    }

    #[test]
    fn tells_a_rescheduled_todo() -> Result<()> {
        let parse = |text: &str| parse_todos(text, '#');
        let exec = parse("pick a1 a\nexec make\n")?;
        assert!(was_rescheduled(&exec, &parse("exec make\npick b1 b\n")?));
        assert!(!was_rescheduled(&exec, &parse("pick b1 b\n")?));
        assert!(was_rescheduled(
            &parse("pick a1 a\nexec make\npick b1 b\nexec make\n")?,
            &parse("pick b1 b\n")?
        ));
        assert!(!was_rescheduled(
            &parse("pick a1 a\nexec make\npick b1 b\n")?,
            &parse("exec make\n")?
        ));
        Ok(())
    }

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
