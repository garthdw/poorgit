//! Interactive rebases, as lazygit runs them: poorgit is git's sequence editor, and changes the
//! todo list git hands it as the rebase it started asks. See `docs/contributing/internals/rebase.md`.

use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result, bail};
use gix::bstr::ByteSlice as _;
use poorgit_platform::shell::quote_for_sh;
use serde::{Deserialize, Serialize};

use crate::command::ENGLISH;
use crate::history::{Commit, CommitStatus, TodoAction};
use crate::{
    DiscardLoss, GitCommand, LockRecovery, Operation, OperationStep, Ran, RebaseStop, Repo,
};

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

/// Starting rebases, and the todos of the one under way.
#[derive(Clone, Copy)]
pub struct RepoRebase<'repo> {
    repo: &'repo Repo,
}

impl Repo {
    /// Rebasing the checked-out branch.
    pub fn rebase(&self) -> RepoRebase<'_> {
        RepoRebase { repo: self }
    }
}

impl RepoRebase<'_> {
    /// `git rebase --interactive` onto `base`, or from the root, as lazygit's
    /// `PrepareInteractiveRebaseCommand`, with `editor`, poorgit's executable, as the sequence
    /// editor making `edit`.
    pub fn command(
        &self,
        editor: &Path,
        base: Option<&str>,
        edit: &TodoEdit,
    ) -> Result<GitCommand> {
        let mut command = self.repo.writing([
            "rebase",
            "--interactive",
            "--autostash",
            "--keep-empty",
            "--no-autosquash",
            "--rebase-merges",
            base.unwrap_or("--root"),
        ]);
        command.env.extend(english_without_editor());
        command.env.extend(sequence_editor(editor, edit)?);
        command.on_lock_error = self.resume();
        Ok(command)
    }

    /// The command that does `rebase`, as `rebase_command`.
    pub fn onto_command(&self, editor: &Path, rebase: &RebaseOnto) -> Result<GitCommand> {
        let edit = if rebase.interactive {
            TodoEdit::Break(Vec::new())
        } else {
            TodoEdit::Change(Vec::new())
        };
        let mut command = self.command(editor, Some(rebase.base()), &edit)?;
        // Before the base, which comes last.
        let at = command.args.len().saturating_sub(1);
        let onto = ["--onto", &rebase.branch].map(Into::into);
        command.args.splice(at..at, onto);
        Ok(command)
    }

    /// What `rebase` would lose for good. Fails where it would end what is under way, or drop the
    /// branch's commits rather than rebase them.
    pub fn onto_losses(&self, rebase: &RebaseOnto) -> Result<Vec<DiscardLoss>> {
        // `--autostash` has git rebase over a merge or the like, and forget it.
        self.repo.operation().check_nothing_under_way()?;
        if let Some(marked) = &rebase.marked_base {
            if self.repo.history().is_in_head(marked)? != Some(true) {
                bail!(
                    "{} is marked as the base commit, and isn't in the checked-out branch",
                    crate::short_hash(marked)
                );
            }
            if *marked == self.repo.head_hash()? {
                bail!("there are no commits above the marked base commit to rebase");
            }
        }
        let mut written = self.repo.losses().deleted_between(&rebase.branch, "HEAD")?;
        written.extend(self.repo.losses().deleted_since(Some(rebase.base()))?);
        self.repo.losses().stashing(written)
    }

    /// What resumes a rebase a lock stopped partway through.
    pub(crate) fn resume(&self) -> LockRecovery {
        LockRecovery::ResumeRebase {
            git_dir: self.repo.gix.git_dir().to_owned(),
            comment_char: self.comment_char(),
        }
    }

    /// `git rebase --interactive` as `rebase_command`, but with git's editor open on the
    /// messages it asks for, as rewording in the editor does.
    pub fn in_editor_command(
        &self,
        editor: &Path,
        base: Option<&str>,
        edit: &TodoEdit,
    ) -> Result<GitCommand> {
        let mut command = self.command(editor, base, edit)?;
        command.env.retain(|(name, _)| name != "GIT_EDITOR");
        Ok(command)
    }

    /// `git rebase --interactive` as `rebase_command`, keeping the commits that become empty,
    /// as one does that a patch moved below it already has.
    pub fn keeping_emptied_command(
        &self,
        editor: &Path,
        base: Option<&str>,
        edit: &TodoEdit,
    ) -> Result<GitCommand> {
        let mut command = self.command(editor, base, edit)?;
        // Before the base, which comes last.
        let at = command.args.len().saturating_sub(1);
        command.args.insert(at, "--empty=keep".into());
        Ok(command)
    }

    /// `git rebase --edit-todo`, writing `todos` in place of the stopped rebase's, for git to
    /// tidy up after, such as the update-refs it was to make.
    fn rewrite_todos_command(&self, editor: &Path, todos: &[Todo]) -> Result<GitCommand> {
        let mut command = self.repo.writing(["rebase", "--edit-todo"]);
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
        let mut todos = self.todos()?;
        for reference in references {
            let index = todos
                .iter()
                .position(|todo| todo.command == TodoCommand::UpdateRef && &todo.text == reference)
                .with_context(|| format!("{reference} isn't in the rebase's todos"))?;
            todos.remove(index);
        }
        let todos = edit_todos(todos, &TodoEdit::Change(changes.to_vec()))?;
        self.rewrite_todos_command(editor, &todos)
    }

    /// `git rebase --autosquash` onto `base`, or from the root, melding the
    /// `fixup!`, `squash!` and `amend!` commits above it into theirs, as lazygit's
    /// `SquashAllAboveFixupCommits`.
    pub fn autosquash_command(&self, base: Option<&str>) -> GitCommand {
        let mut command = self.repo.writing([
            "rebase",
            "--interactive",
            "--rebase-merges",
            "--autostash",
            "--autosquash",
            base.unwrap_or("--root"),
        ]);
        command.env.extend(english_without_editor());
        // The todos git lines up are the ones wanted.
        command
            .env
            .push(("GIT_SEQUENCE_EDITOR".to_owned(), "true".to_owned()));
        command.on_lock_error = self.resume();
        command
    }

    /// Whether a rebase moves the branches pointing at the commits it rebases, as
    /// `rebase.updateRefs` has it.
    pub fn updates_refs(&self) -> bool {
        self.repo
            .gix
            .config_snapshot()
            .boolean("rebase.updateRefs")
            .unwrap_or(false)
    }

    /// Continues the rebase under way, first committing a pick it stopped before committing,
    /// which `--continue` won't.
    pub fn go_on(&self) -> Result<Ran> {
        if self.commit_stopped_pick()? == Ran::Conflicts {
            return Ok(Ran::Conflicts);
        }
        self.repo.operation().run_to_conflicts(
            self.repo
                .operation()
                .command(Operation::Rebase, OperationStep::Continue),
        )
    }

    /// Continues the rebase under way, or skips the commit it stopped at, to where it stops to
    /// edit commit `hash`. Fails rather than go on where it won't.
    pub(crate) fn go_on_to_edit(&self, step: OperationStep, hash: &str) -> Result<Ran> {
        if step == OperationStep::Continue {
            if self.commit_stopped_pick()? == Ran::Conflicts {
                return Ok(Ran::Conflicts);
            }
            if self.reached(hash) {
                return Ok(Ran::Done);
            }
        }
        let stops =
            |todo: &Todo| todo.command == TodoCommand::Edit && same_commit(&todo.commit, hash);
        if !self.todos()?.iter().any(stops) {
            bail!("the rebase won't stop to edit {}", crate::short_hash(hash));
        }
        let ran = self
            .repo
            .operation()
            .run_to_conflicts(self.repo.operation().command(Operation::Rebase, step))?;
        if ran == Ran::Done && !self.reached(hash) {
            bail!("the rebase stopped before {}", crate::short_hash(hash));
        }
        Ok(ran)
    }

    fn commit_stopped_pick(&self) -> Result<Ran> {
        let Some(commit) = self.commit_stopped_pick_command() else {
            return Ok(Ran::Done);
        };
        let ran = self.repo.operation().run_to_conflicts(commit)?;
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
        self.edit_todos(|mut todos| {
            if was_rescheduled(&done, &todos) {
                todos.remove(0);
            }
            Ok(todos)
        })
    }

    /// Rewords the commit a rebase stops at by `stop`, as lazygit's `RewordCommit`: stopped at,
    /// it is `HEAD` to amend. `editor` is poorgit's executable.
    pub fn reword(
        &self,
        editor: &Path,
        stop: &RebaseStop,
        summary: &str,
        description: &str,
    ) -> Result<Ran> {
        let start = self.command(editor, stop.base.as_deref(), &stop.edit)?;
        let ran = self.repo.operation().run_to_conflicts(start)?;
        if ran == Ran::Conflicts {
            return Ok(ran);
        }
        self.repo
            .commits()
            .reword_head_command(summary, description)
            .run()?;
        self.repo.operation().run_to_conflicts(
            self.repo
                .operation()
                .command(Operation::Rebase, OperationStep::Continue),
        )
    }

    /// Amends commit `hash` with the index by a rebase onto `base`, or from the root, as
    /// lazygit's `AmendTo`: a fixup commit is moved down to its commit and melded in. `editor` is
    /// poorgit's executable.
    pub fn amend_into(&self, editor: &Path, base: Option<&str>, hash: &str) -> Result<Ran> {
        self.repo.commits().fixup_command(hash).run()?;
        let edit = TodoEdit::MoveFixupDown {
            original: hash.to_owned(),
            fixup: self.repo.head_hash()?,
            change_to_fixup: true,
        };
        self.repo
            .operation()
            .run_to_conflicts(self.command(editor, base, &edit)?)
    }

    /// What tells the rebase under way from others: where it started, what it is onto, and when it
    /// started, where the filesystem says, as the same rebase can be started again.
    pub(crate) fn id(&self) -> Option<String> {
        ["rebase-merge", "rebase-apply"]
            .into_iter()
            .find_map(|dir| {
                let dir = self.repo.gix.git_dir().join(dir);
                let from = std::fs::read_to_string(dir.join("orig-head")).ok()?;
                let onto = std::fs::read_to_string(dir.join("onto")).ok()?;
                let started = dir.metadata().and_then(|metadata| metadata.created()).ok();
                Some(format!("{} {} {started:?}", from.trim(), onto.trim()))
            })
    }

    /// The commit that the rebase under way started from.
    pub(crate) fn orig_head(&self) -> Option<String> {
        ["rebase-merge", "rebase-apply"]
            .into_iter()
            .find_map(|dir| {
                let path = self.repo.gix.git_dir().join(dir).join("orig-head");
                Some(std::fs::read_to_string(path).ok()?.trim().to_owned())
            })
    }

    /// Whether the rebase under way applied a pick but stopped before committing it, as
    /// lazygit's `rebaseStoppedBeforeCommittingPick`. `git rebase --continue` won't commit it,
    /// with no `message` file such as git writes where a pick conflicts. git 2.56 writes one
    /// here too, and does commit it.
    pub fn stopped_before_committing_pick(&self) -> bool {
        !self.merge_dir().join("message").exists()
            && self
                .repo
                .operation()
                .stopped_at("CHERRY_PICK_HEAD")
                .is_some_and(|head| self.repo.operation().belongs_to_rebase(&head))
    }

    /// The todos of the interactive rebase under way, the last first as the commits panel lists
    /// them, each with its commit; below them the commit the rebase stopped at for conflicts,
    /// as lazygit's `getRebasingCommits` has them.
    pub fn commits(&self) -> Result<Vec<Commit>> {
        let Some(todos) = read_todos(&self.todo_path(), self.comment_char())? else {
            return Ok(Vec::new());
        };
        let mut commits = Vec::new();
        // A merge that conflicts in a rebase is under way too, and is the todo it stopped at.
        if matches!(
            self.repo.operation().current(),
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
        if self.repo.operation().current() != Some(Operation::Rebase) {
            return Ok(None);
        }
        let Some(todos) = read_todos(&self.todo_path(), self.comment_char())? else {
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
            let mut merged = self
                .repo
                .history()
                .is_in_head(&format!("refs/rewritten/{label}"))?;
            if merged.is_none() {
                merged = self.repo.history().is_in_head(label)?;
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

    /// Changes the todos of the interactive rebase under way, as lazygit's `EditRebaseTodo`.
    pub fn change_todos(&self, changes: &[TodoChange]) -> Result<()> {
        let edit = TodoEdit::Change(changes.to_vec());
        self.edit_todos(|todos| edit_todos(todos, &edit))
    }

    /// Moves `targets` past `by` of the todos the commits panel shows, down the panel (earlier
    /// in the list) for a positive `by` and up it for a negative one, as lazygit's `MoveTodos`.
    pub fn move_todos(&self, targets: &[TodoTarget], by: isize) -> Result<()> {
        self.edit_todos(|mut todos| {
            for _ in 0..by.unsigned_abs() {
                todos = move_todos(todos, targets, by < 0)?;
            }
            Ok(todos)
        })
    }

    /// Makes the stopped rebase's todo of commit `hash` act on `replacement` instead, as
    /// lazygit's `ChangeTodoCommit`.
    pub fn replace_todo_commit(&self, hash: &str, replacement: &str) -> Result<()> {
        self.edit_todos(|mut todos| {
            let todo = todos
                .iter_mut()
                .find(|todo| same_commit(&todo.commit, hash))
                .with_context(|| format!("{hash} isn't in the rebase's todos"))?;
            replacement.clone_into(&mut todo.commit);
            Ok(todos)
        })
    }

    fn edit_todos(&self, change: impl FnOnce(Vec<Todo>) -> Result<Vec<Todo>>) -> Result<()> {
        edit_todos_at(&self.todo_path(), self.comment_char(), change)
    }

    /// Whether commit `hash` is the last the rebase under way got to, not to be done again.
    pub(crate) fn reached(&self, hash: &str) -> bool {
        let todos = read_todos(&self.todo_path(), self.comment_char());
        let (Ok(Some(done)), Ok(Some(todos))) = (self.done_todos(), todos) else {
            return false;
        };
        done.last()
            .is_some_and(|last| same_commit(&last.commit, hash))
            && !was_rescheduled(&done, &todos)
    }

    fn todos(&self) -> Result<Vec<Todo>> {
        let path = self.todo_path();
        let content = std::fs::read_to_string(&path)
            .with_context(|| format!("couldn't read {}", path.display()))?;
        parse_todos(&content, self.comment_char())
    }

    /// The todos that the rebase under way is done with, if it has got to any.
    pub(crate) fn done_todos(&self) -> Result<Option<Vec<Todo>>> {
        read_todos(&self.merge_dir().join("done"), self.comment_char())
    }

    pub(crate) fn todo_path(&self) -> PathBuf {
        self.merge_dir().join("git-rebase-todo")
    }

    /// The branch the rebase under way rebases, as lazygit's `NameOfBranchBeingRebased`:
    /// `None` for one started on a detached `HEAD`.
    pub fn branch(&self) -> Option<String> {
        rebased_branch_in(self.repo.gix.git_dir())
    }

    pub(crate) fn merge_dir(&self) -> PathBuf {
        self.repo.gix.git_dir().join("rebase-merge")
    }

    /// The commit git stopped at as it failed to apply it, as lazygit's
    /// `getConflictedCommitImpl` finds it in the todos done.
    fn conflicted_todo(&self, todos: &[Todo]) -> Result<Option<Todo>> {
        let dir = self.merge_dir();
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
                    .repo
                    .reading([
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
        self.repo.gix.find_commit(id).ok()
    }

    /// `core.commentChar`, which git starts the todo list's comments with: `#` unless set to a
    /// single other character.
    pub(crate) fn comment_char(&self) -> char {
        comment_char_from(
            self.repo
                .gix
                .config_snapshot()
                .string("core.commentChar")
                .map(|value| value.to_str_lossy().into_owned()),
        )
    }

    /// What commits the pick the rebase under way stopped before committing, as lazygit's
    /// `commitPickThatRebaseStoppedAt`: `git cherry-pick --continue`, with the pick's author and
    /// message, as the rebase would have, before `git rebase --continue`, which won't.
    pub fn commit_stopped_pick_command(&self) -> Option<GitCommand> {
        self.stopped_before_committing_pick().then(|| {
            self.repo
                .operation()
                .command(Operation::CherryPick, OperationStep::Continue)
        })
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
}
