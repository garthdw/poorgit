//! A cherry-pick or revert of several commits under way, whose todos git keeps in
//! `.git/sequencer`, as lazygit's `sequencer.go` reads it.

use std::path::PathBuf;

use anyhow::{Context as _, Result};

use crate::rebase::{Todo, read_todos};
use crate::{Commit, CommitStatus, GitCommand, Operation, OperationStep, Repo, TodoCommand};

/// How far git got with the todo the cherry-pick or revert under way stopped at.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TodoState {
    /// git started to apply it, and stopped for conflicts.
    Started,
    /// git stopped before it began, such as for an untracked file it would overwrite.
    NotStarted,
    /// The user committed it since.
    Committed,
}

/// The todo list as it was before `Repo::repeat_current_sequencer_todo` repeated its first todo.
#[derive(Debug)]
pub struct RepeatedTodo {
    path: PathBuf,
    before: String,
    after: String,
}

impl RepeatedTodo {
    /// Takes the copy out again, unless git has got as far as skipping it.
    pub fn undo(self) -> Result<()> {
        let current = std::fs::read_to_string(&self.path)
            .with_context(|| format!("couldn't read {}", self.path.display()))?;
        if current == self.after {
            std::fs::write(&self.path, &self.before)
                .with_context(|| format!("couldn't write {}", self.path.display()))?;
        }
        Ok(())
    }
}

impl Repo {
    /// The command of the first todo of the cherry-pick or revert of several commits under way,
    /// as lazygit's `sequencerCommand`. git keeps one going where it stopped before applying a
    /// commit, without a `CHERRY_PICK_HEAD` or `REVERT_HEAD`, as `git status` does.
    pub(crate) fn sequencer_command(&self) -> Option<TodoCommand> {
        self.sequencer_todos().first().map(|todo| todo.command)
    }

    /// The todos of the cherry-pick or revert of several commits under way; none if there is
    /// none, or they can't be read.
    fn sequencer_todos(&self) -> Vec<Todo> {
        let todos = read_todos(&self.sequencer_todo_path(), self.comment_char());
        todos.ok().flatten().unwrap_or_default()
    }

    /// The todos of the cherry-pick or revert under way that `step` goes on to.
    pub(crate) fn sequencer_todos_left(&self, step: OperationStep) -> Result<Vec<Todo>> {
        let mut todos = self.sequencer_todos();
        let is_done =
            step == OperationStep::Skip || self.sequencer_todo_state()? != TodoState::NotStarted;
        if is_done && !todos.is_empty() {
            todos.remove(0);
        }
        Ok(todos)
    }

    /// The commit that the cherry-pick or revert of several commits under way started from.
    pub(crate) fn sequencer_head(&self) -> Option<String> {
        let path = self.repo.git_dir().join("sequencer").join("head");
        Some(std::fs::read_to_string(path).ok()?.trim().to_owned())
    }

    fn sequencer_todo_path(&self) -> PathBuf {
        self.repo.git_dir().join("sequencer").join("todo")
    }

    /// As lazygit's `getCurrentSequencerTodoState`: without a `CHERRY_PICK_HEAD` or
    /// `REVERT_HEAD`, the user committed the todo if `HEAD` moved since git last tried to apply
    /// one, as git's `rollback_is_safe` tells.
    fn sequencer_todo_state(&self) -> Result<TodoState> {
        if ["CHERRY_PICK_HEAD", "REVERT_HEAD"]
            .iter()
            .any(|head| self.stopped_at(head).is_some())
        {
            return Ok(TodoState::Started);
        }
        // An unborn `HEAD`, and a missing file, are the empty string, as git takes them as the
        // null hash.
        let abort_safety =
            std::fs::read_to_string(self.repo.git_dir().join("sequencer").join("abort-safety"))
                .unwrap_or_default();
        let head = self.head_id()?.map(|id| id.to_string()).unwrap_or_default();
        Ok(if head == abort_safety.trim() {
            TodoState::NotStarted
        } else {
            TodoState::Committed
        })
    }

    /// The todos of the cherry-pick or revert under way, the last first as the commits panel
    /// lists them, as lazygit's `getHydratedSequencerCommits`: the one it stopped at, the first,
    /// conflicted if git started it, and left out if the user committed it since. One of a single
    /// commit has no todos, and its `CHERRY_PICK_HEAD` or `REVERT_HEAD` is the one it stopped at.
    pub fn sequencer_commits(&self) -> Result<Vec<Commit>> {
        let mut todos: Vec<(Todo, CommitStatus)> = self
            .sequencer_todos()
            .into_iter()
            .filter(|todo| !todo.commit.is_empty())
            .map(|todo| (todo, CommitStatus::CherryPickingOrReverting))
            .collect();
        if todos.is_empty() {
            todos.extend(self.single_sequencer_commit());
        } else {
            match self.sequencer_todo_state()? {
                TodoState::Started => todos[0].1 = CommitStatus::Conflicted,
                TodoState::NotStarted => {}
                TodoState::Committed => {
                    todos.remove(0);
                }
            }
        }
        let mut commits = Vec::new();
        for (todo, status) in todos.iter().rev() {
            commits.extend(self.todo_commit(todo, *status)?);
        }
        Ok(commits)
    }

    /// The commit a cherry-pick or revert of one commit stopped at, as lazygit's
    /// `getConflictedSequencerCommit`.
    fn single_sequencer_commit(&self) -> Option<(Todo, CommitStatus)> {
        let (commit, command) = [
            ("CHERRY_PICK_HEAD", TodoCommand::Pick),
            ("REVERT_HEAD", TodoCommand::Revert),
        ]
        .into_iter()
        .find_map(|(head, command)| Some((self.stopped_at(head)?, command)))?;
        let todo = Todo {
            command,
            commit,
            flag: String::new(),
            text: String::new(),
        };
        Some((todo, CommitStatus::Conflicted))
    }

    /// What commits the pick the rebase under way stopped before committing, as lazygit's
    /// `commitPickThatRebaseStoppedAt`: `git cherry-pick --continue`, with the pick's author and
    /// message, as the rebase would have, before `git rebase --continue`, which won't.
    pub fn commit_pick_rebase_stopped_at_command(&self) -> Option<GitCommand> {
        self.rebase_stopped_before_committing_pick()
            .then(|| self.operation_command(Operation::CherryPick, OperationStep::Continue))
    }

    /// Readies the cherry-pick or revert of several commits under way for `--continue`, as
    /// lazygit's `repeatCurrentSequencerTodo`: git takes a todo it stopped before starting for
    /// one the user committed, and would skip it, so a copy goes in front for git to skip
    /// instead. Gives what to undo if git doesn't get that far.
    pub fn repeat_current_sequencer_todo(&self) -> Result<Option<RepeatedTodo>> {
        let path = self.sequencer_todo_path();
        let Ok(before) = std::fs::read_to_string(&path) else {
            return Ok(None);
        };
        if self.sequencer_todo_state()? != TodoState::NotStarted {
            return Ok(None);
        }
        let comment_char = self.comment_char();
        let Some(current) = before.lines().find(|line| {
            let line = line.trim();
            !line.is_empty() && !line.starts_with(comment_char)
        }) else {
            return Ok(None);
        };
        let after = format!("{current}\n{before}");
        std::fs::write(&path, &after)
            .with_context(|| format!("couldn't write {}", path.display()))?;
        Ok(Some(RepeatedTodo {
            path,
            before,
            after,
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{ISOLATED, git, git_command, open_repo};
    use crate::{Operation, OperationStep};
    use pretty_assertions::assert_eq;

    /// A repository on `main` stopped cherry-picking `topic`'s two commits, `one` and `two`,
    /// before applying `two`, which adds a file that is untracked on `main`.
    fn stopped_before_the_second() -> Result<(tempfile::TempDir, Repo)> {
        let dir = tempfile::tempdir()?;
        let path = dir.path();
        git(path, &["init", "-q", "-b", "main"])?;
        git(path, &["commit", "-q", "--allow-empty", "-m", "base"])?;
        git(path, &["checkout", "-q", "-b", "topic"])?;
        for name in ["one", "two"] {
            std::fs::write(path.join(name), format!("{name}\n"))?;
            git(path, &["add", name])?;
            git(path, &["commit", "-q", "-m", name])?;
        }
        git(path, &["checkout", "-q", "main"])?;
        std::fs::write(path.join("two"), "untracked\n")?;
        let output = git_command(path)
            .args(["cherry-pick", "main..topic"])
            .output()?;
        assert!(!output.status.success(), "git stops before two");
        assert!(!path.join(".git/CHERRY_PICK_HEAD").exists());
        let repo = open_repo(path)?;
        Ok((dir, repo))
    }

    /// What the commits panel shows of the cherry-pick or revert under way.
    fn listed(repo: &Repo) -> Result<Vec<(String, CommitStatus)>> {
        Ok(repo
            .sequencer_commits()?
            .into_iter()
            .map(|commit| (commit.subject, commit.status))
            .collect())
    }

    /// A repository on `main` cherry-picking `topic`'s `one`, `two` and `three`, or `two` alone
    /// if `only_one`, stopped for `two`'s conflicts in `file`.
    fn stopped_for_conflicts(only_one: bool) -> Result<(tempfile::TempDir, Repo)> {
        let dir = tempfile::tempdir()?;
        let path = dir.path();
        git(path, &["init", "-q", "-b", "main"])?;
        std::fs::write(path.join("file"), "base\n")?;
        git(path, &["add", "file"])?;
        git(path, &["commit", "-q", "-m", "base"])?;
        git(path, &["checkout", "-q", "-b", "topic"])?;
        for name in ["one", "two", "three"] {
            let changed = if name == "two" { "file" } else { name };
            std::fs::write(path.join(changed), format!("{name}\n"))?;
            git(path, &["add", changed])?;
            git(path, &["commit", "-q", "-m", name])?;
        }
        git(path, &["checkout", "-q", "main"])?;
        std::fs::write(path.join("file"), "main\n")?;
        git(path, &["commit", "-q", "-am", "main"])?;
        let picked = if only_one { "topic~1" } else { "main..topic" };
        git_command(path).args(["cherry-pick", picked]).output()?;
        let repo = open_repo(path)?;
        Ok((dir, repo))
    }

    #[test]
    fn lists_the_todos_last_first_and_the_one_it_stopped_for_conflicted() -> Result<()> {
        let (dir, repo) = stopped_for_conflicts(false)?;
        assert_eq!(
            listed(&repo)?,
            [
                ("three".into(), CommitStatus::CherryPickingOrReverting),
                ("two".into(), CommitStatus::Conflicted),
            ]
        );
        // Resolved and committed by hand, it is no longer to do.
        std::fs::write(dir.path().join("file"), "resolved\n")?;
        git(dir.path(), &["commit", "-q", "-am", "two, resolved"])?;
        assert_eq!(
            listed(&repo)?,
            [("three".into(), CommitStatus::CherryPickingOrReverting)]
        );
        Ok(())
    }

    #[test]
    fn lists_a_todo_it_stopped_before_as_to_do() -> Result<()> {
        let (_dir, repo) = stopped_before_the_second()?;
        assert_eq!(
            listed(&repo)?,
            [("two".into(), CommitStatus::CherryPickingOrReverting)]
        );
        Ok(())
    }

    #[test]
    fn lists_the_one_commit_a_cherry_pick_stopped_at() -> Result<()> {
        let (_dir, repo) = stopped_for_conflicts(true)?;
        assert_eq!(listed(&repo)?, [("two".into(), CommitStatus::Conflicted)]);
        Ok(())
    }

    #[test]
    fn finds_what_stopped_for_conflicts_in_a_reftable_repository() -> Result<()> {
        for (command, operation) in [
            ("cherry-pick", Operation::CherryPick),
            ("revert", Operation::Revert),
        ] {
            let dir = tempfile::tempdir()?;
            let path = dir.path();
            git(path, &["init", "-q", "--ref-format=reftable"])?;
            for content in ["one", "two", "three"] {
                std::fs::write(path.join("file"), content)?;
                git(path, &["add", "file"])?;
                git(path, &["commit", "-q", "-m", content])?;
            }
            git_command(path).args([command, "HEAD~1"]).output()?;
            let repo = open_repo(path)?;
            assert_eq!(repo.operation(), Some(operation));
            assert_eq!(listed(&repo)?, [("two".into(), CommitStatus::Conflicted)]);
        }
        Ok(())
    }

    /// A repository rebasing `topic`'s commit `x` onto `base`, stopped as a lock error leaves
    /// it: `x`'s changes staged and its pick done, with no `stopped-sha` or `message`, and the
    /// `CHERRY_PICK_HEAD` the commit would have removed.
    fn rebase_stopped_before_committing() -> Result<(tempfile::TempDir, Repo)> {
        let dir = tempfile::tempdir()?;
        let path = dir.path();
        git(path, &["init", "-q", "-b", "main"])?;
        git(path, &["commit", "-q", "--allow-empty", "-m", "base"])?;
        git(path, &["checkout", "-q", "-b", "topic"])?;
        std::fs::write(path.join("x"), "x\n")?;
        git(path, &["add", "x"])?;
        git(path, &["commit", "-q", "-m", "x"])?;
        let x = git(path, &["rev-parse", "HEAD"])?.trim().to_owned();
        let editor = format!("sh -c 'printf \"break\\npick {x}\\n\" > \"$1\"' -");
        git_command(path)
            .args(["rebase", "-i", "main"])
            .env("GIT_SEQUENCE_EDITOR", editor)
            .output()?;
        git(path, &["cherry-pick", "-n", &x])?;
        let rebase = path.join(".git/rebase-merge");
        std::fs::write(rebase.join("git-rebase-todo"), "")?;
        let done = std::fs::read_to_string(rebase.join("done"))?;
        std::fs::write(rebase.join("done"), format!("{done}pick {x} x\n"))?;
        std::fs::write(path.join(".git/CHERRY_PICK_HEAD"), format!("{x}\n"))?;
        let repo = open_repo(path)?;
        Ok((dir, repo))
    }

    #[test]
    fn tells_a_rebase_stopped_before_committing_a_pick_from_a_cherry_pick() -> Result<()> {
        let (_dir, repo) = rebase_stopped_before_committing()?;
        assert_eq!(repo.operation(), Some(Operation::Rebase));
        assert!(repo.rebase_stopped_before_committing_pick());
        Ok(())
    }

    #[test]
    fn commits_the_pick_a_rebase_stopped_before_then_continues() -> Result<()> {
        let (dir, repo) = rebase_stopped_before_committing()?;
        let isolated = |mut command: GitCommand| {
            command
                .env
                .extend(ISOLATED.map(|(name, value)| (name.to_owned(), value.to_owned())));
            command.run()
        };
        let continue_rebase = || repo.operation_command(Operation::Rebase, OperationStep::Continue);
        assert!(
            isolated(continue_rebase()).is_err(),
            "git rebase --continue won't commit it"
        );
        isolated(
            repo.commit_pick_rebase_stopped_at_command()
                .context("a pick to commit")?,
        )?;
        isolated(continue_rebase())?;
        assert_eq!(git(dir.path(), &["log", "--format=%s"])?, "x\nbase\n");
        assert_eq!(repo.operation(), None);
        Ok(())
    }

    #[test]
    fn tells_a_cherry_pick_stopped_before_a_commit_is_under_way() -> Result<()> {
        let (_dir, repo) = stopped_before_the_second()?;
        assert_eq!(repo.operation(), Some(Operation::CherryPick));
        Ok(())
    }

    #[test]
    fn continues_with_the_commit_it_stopped_before() -> Result<()> {
        let (dir, repo) = stopped_before_the_second()?;
        std::fs::remove_file(dir.path().join("two"))?;
        let repeated = repo.repeat_current_sequencer_todo()?;
        assert!(repeated.is_some());
        let mut command = repo.operation_command(Operation::CherryPick, OperationStep::Continue);
        command
            .env
            .extend(ISOLATED.map(|(name, value)| (name.to_owned(), value.to_owned())));
        command.run()?;
        assert_eq!(
            git(dir.path(), &["log", "--format=%s"])?,
            "two\none\nbase\n",
            "two, not skipped"
        );
        assert_eq!(repo.operation(), None);
        Ok(())
    }

    #[test]
    fn takes_the_copy_out_where_git_refuses_to_continue() -> Result<()> {
        let (dir, repo) = stopped_before_the_second()?;
        let todo = dir.path().join(".git/sequencer/todo");
        let before = std::fs::read_to_string(&todo)?;
        let repeated = repo
            .repeat_current_sequencer_todo()?
            .context("a todo to repeat")?;
        assert_ne!(std::fs::read_to_string(&todo)?, before);
        repeated.undo()?;
        assert_eq!(std::fs::read_to_string(&todo)?, before);
        Ok(())
    }
}
