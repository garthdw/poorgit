//! Running a git command again where another git process held a lock it needed, as lazygit's
//! `gitCmdObjRunner.retryOnLockError` and `lock_error_recovery.go` do.

use std::path::PathBuf;
use std::time::Duration;

use anyhow::Result;

use crate::GitCommand;
use crate::rebase::{read_todos, was_rescheduled};

/// How many times a command that fails for a lock runs, waiting twice as long before each
/// retry: a bit over a second in all, which outlasts the moment another git process, such as a
/// refresh's status, holds `index.lock`.
const ATTEMPTS: u32 = 7;
const FIRST_WAIT: Duration = if cfg!(test) {
    Duration::from_millis(2)
} else {
    Duration::from_millis(20)
};

/// What to run once a lock stops a command, as lazygit's `RecoverFromLockErrorWith` sets it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum LockRecovery {
    /// The command again.
    #[default]
    Retry,
    /// For a command that starts or continues the rebase in `git_dir`, as lazygit's
    /// `resumeRebaseAfterLockError`: again if the rebase hasn't moved, `git rebase --continue` if
    /// git rescheduled the todo that failed, as it normally does, else nothing, as continuing
    /// could lose a pick git applied but didn't commit.
    ResumeRebase {
        git_dir: PathBuf,
        comment_char: char,
    },
    /// For a cherry-pick or revert of several commits, as lazygit's
    /// `abortSequenceAfterLockError`: git doesn't reschedule the commit that failed, and
    /// continuing would skip it, so the operation it started is aborted, and it runs again.
    AbortSequence { git_dir: PathBuf },
    /// For a command that continues or skips a step of a cherry-pick, revert or `git am`, as
    /// lazygit's `retryContinueOrSkipAfterLockError`: again only while `progress`, where git
    /// records how far it has got, is as it was, as git doesn't reschedule the next step.
    RetryUntilProgress { progress: PathBuf },
}

/// Whether git failed, as `output` says, for a lock another git process held, as lazygit's
/// `isRetryableError`: `index.lock`, wherever its git dir is, or a ref.
pub(crate) fn is_lock_error(output: &str) -> bool {
    output.contains("index.lock") || output.contains("cannot lock ref")
}

/// Runs `attempt` with `first`, and with the command its recovery gives each time it fails for
/// a lock, as what `failure` finds git said in the result tells, waiting longer each time, giving
/// its last result.
pub(crate) fn retrying<T>(
    first: &GitCommand,
    mut attempt: impl FnMut(&GitCommand) -> Result<T>,
    failure: impl Fn(&Result<T>) -> Option<String>,
) -> Result<T> {
    let mut command = first.clone();
    let mut before = progress(&command.on_lock_error);
    let mut wait = FIRST_WAIT;
    let mut result = attempt(&command);
    let mut attempts = 1;
    loop {
        if !failure(&result).is_some_and(|said| is_lock_error(&said)) {
            return result;
        }
        // Even after the last attempt, for a recovery that cleans up after it.
        let Some(next) = recover(&command, &before).filter(|_| attempts < ATTEMPTS) else {
            return result;
        };
        std::thread::sleep(wait);
        wait *= 2;
        if next != command {
            before = progress(&next.on_lock_error);
        }
        command = next;
        result = attempt(&command);
        attempts += 1;
    }
}

/// What `recovery` compares to tell whether a command got anywhere before a lock stopped it.
fn progress(recovery: &LockRecovery) -> String {
    match recovery {
        LockRecovery::Retry | LockRecovery::AbortSequence { .. } => String::new(),
        LockRecovery::ResumeRebase { git_dir, .. } => rebase_state(git_dir),
        LockRecovery::RetryUntilProgress { progress } => {
            std::fs::read_to_string(progress).unwrap_or_default()
        }
    }
}

/// The command to run after a lock stopped `command`, which recorded `before`, or none.
fn recover(command: &GitCommand, before: &str) -> Option<GitCommand> {
    match &command.on_lock_error {
        LockRecovery::Retry => Some(command.clone()),
        LockRecovery::ResumeRebase {
            git_dir,
            comment_char,
        } => {
            if rebase_state(git_dir) == before {
                return Some(command.clone());
            }
            was_last_todo_rescheduled(git_dir, *comment_char)
                .then(|| command.with_args(["rebase", "--continue"]))
        }
        LockRecovery::AbortSequence { git_dir } => {
            // git won't start a cherry-pick or revert of several commits while one is under
            // way, so one there now is this command's.
            if git_dir.join("sequencer").is_dir() {
                let operation = command.args.first()?.to_str()?.to_owned();
                let abort = GitCommand {
                    on_lock_error: LockRecovery::Retry,
                    ..command.with_args([operation.as_str(), "--abort"])
                };
                abort.run().ok()?;
            }
            Some(command.clone())
        }
        LockRecovery::RetryUntilProgress { progress } => {
            (std::fs::read_to_string(progress).unwrap_or_default() == before)
                .then(|| command.clone())
        }
    }
}

/// How far the rebase under way in `git_dir` has got, as lazygit's `rebaseState`: the files
/// git records it in, or nothing with no rebase.
fn rebase_state(git_dir: &std::path::Path) -> String {
    let mut state = String::new();
    for dir in ["rebase-merge", "rebase-apply"] {
        if git_dir.join(dir).is_dir() {
            state.push_str(dir);
            state.push('\n');
        }
    }
    for file in [
        "rebase-merge/done",
        "rebase-merge/git-rebase-todo",
        "rebase-apply/next",
    ] {
        if let Ok(content) = std::fs::read_to_string(git_dir.join(file)) {
            state.push_str(file);
            state.push('\n');
            state.push_str(&content);
        }
    }
    state
}

/// Whether git put the todo it ran last back in the todos of the rebase under way in
/// `git_dir`, as lazygit's `wasLastRebaseTodoRescheduled`.
fn was_last_todo_rescheduled(git_dir: &std::path::Path, comment_char: char) -> bool {
    let read = |file: &str| read_todos(&git_dir.join("rebase-merge").join(file), comment_char);
    match (read("done"), read("git-rebase-todo")) {
        (Ok(Some(done)), Ok(Some(todos))) => was_rescheduled(&done, &todos),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Repo;
    use crate::test_support::{ISOLATED, git, git_program, open_repo};
    use anyhow::bail;
    use pretty_assertions::assert_eq;

    fn repo() -> Result<(tempfile::TempDir, Repo)> {
        let dir = tempfile::tempdir()?;
        git(dir.path(), &["init", "-q", "-b", "main"])?;
        git(dir.path(), &["commit", "-q", "--allow-empty", "-m", "base"])?;
        let repo = open_repo(dir.path())?;
        Ok((dir, repo))
    }

    /// Takes `index.lock` in `dir` until `held` has passed, as another git process would.
    fn hold_the_index(
        dir: &std::path::Path,
        held: Duration,
    ) -> Result<std::thread::JoinHandle<std::io::Result<()>>> {
        let lock = dir.join(".git/index.lock");
        std::fs::write(&lock, "")?;
        Ok(std::thread::spawn(move || {
            std::thread::sleep(held);
            std::fs::remove_file(lock)
        }))
    }

    fn released(holding: std::thread::JoinHandle<std::io::Result<()>>) -> Result<()> {
        holding
            .join()
            .map_err(|_| anyhow::anyhow!("the lock's holder panicked"))??;
        Ok(())
    }

    #[test]
    fn runs_a_command_again_once_the_lock_is_released() -> Result<()> {
        let (dir, repo) = repo()?;
        std::fs::write(dir.path().join("file"), "file\n")?;
        let holding = hold_the_index(dir.path(), Duration::from_millis(20))?;
        repo.working_tree().stage_file(b"file".into())?;
        released(holding)?;
        let mut commit = repo.commits().create_command("file", "", false);
        commit
            .env
            .extend(ISOLATED.map(|(name, value)| (name.to_owned(), value.to_owned())));
        let holding = hold_the_index(dir.path(), Duration::from_millis(20))?;
        commit.run()?;
        released(holding)?;
        assert_eq!(git(dir.path(), &["log", "--format=%s", "-1"])?, "file\n");
        Ok(())
    }

    #[test]
    fn gives_up_on_other_errors_and_after_its_attempts() -> Result<()> {
        let (_dir, repo) = repo()?;
        let command = repo.commits().create_command("x", "", false);
        let said = |result: &Result<()>| result.as_ref().err().map(ToString::to_string);
        let mut attempts = 0;
        let result: Result<()> = retrying(
            &command,
            |_| {
                attempts += 1;
                bail!("fatal: something else")
            },
            said,
        );
        assert!(result.is_err());
        assert_eq!(attempts, 1);
        let mut attempts = 0;
        let result: Result<()> = retrying(
            &command,
            |_| {
                attempts += 1;
                bail!("fatal: Unable to create '.git/index.lock': File exists.")
            },
            said,
        );
        assert!(result.is_err());
        assert_eq!(attempts, ATTEMPTS);
        Ok(())
    }

    #[test]
    fn resumes_a_rebase_only_where_git_rescheduled_the_todo() -> Result<()> {
        let (dir, _repo) = repo()?;
        let git_dir = dir.path().join(".git");
        let rebase = git_dir.join("rebase-merge");
        std::fs::create_dir(&rebase)?;
        std::fs::write(rebase.join("done"), "pick 1111111 a\n")?;
        std::fs::write(rebase.join("git-rebase-todo"), "pick 2222222 b\n")?;
        let command = GitCommand {
            on_lock_error: LockRecovery::ResumeRebase {
                git_dir: git_dir.clone(),
                comment_char: '#',
            },
            ..git_program().writing(dir.path(), ["rebase", "--interactive", "main"])
        };
        let before = progress(&command.on_lock_error);
        assert_eq!(
            recover(&command, &before),
            Some(command.clone()),
            "the rebase hasn't moved"
        );
        std::fs::write(rebase.join("done"), "pick 1111111 a\npick 2222222 b\n")?;
        std::fs::write(rebase.join("git-rebase-todo"), "pick 2222222 b\n")?;
        assert_eq!(
            recover(&command, &before).map(|next| next.args),
            Some(vec!["rebase".into(), "--continue".into()]),
            "git rescheduled b"
        );
        std::fs::write(rebase.join("git-rebase-todo"), "")?;
        assert_eq!(
            recover(&command, &before),
            None,
            "b may be applied, not committed"
        );
        Ok(())
    }

    #[test]
    fn aborts_a_cherry_pick_of_several_commits_it_started_before_running_it_again() -> Result<()> {
        let (dir, _repo) = repo()?;
        let path = dir.path();
        git(path, &["checkout", "-q", "-b", "topic"])?;
        for name in ["one", "two"] {
            std::fs::write(path.join(name), format!("{name}\n"))?;
            git(path, &["add", name])?;
            git(path, &["commit", "-q", "-m", name])?;
        }
        let picked: Vec<String> = git(path, &["rev-list", "--reverse", "main..topic"])?
            .lines()
            .map(str::to_owned)
            .collect();
        git(path, &["checkout", "-q", "main"])?;
        std::fs::write(path.join("two"), "untracked\n")?;
        let repo = open_repo(path)?;
        let mut command = repo.merge().cherry_pick_command(&picked)?;
        command
            .env
            .extend(ISOLATED.map(|(name, value)| (name.to_owned(), value.to_owned())));
        assert!(
            command.run().is_err(),
            "stopped before two, with one picked"
        );
        assert!(path.join(".git/sequencer").is_dir());
        assert_eq!(recover(&command, ""), Some(command.clone()));
        assert!(!path.join(".git/sequencer").exists(), "aborted");
        assert_eq!(git(path, &["log", "--format=%s"])?, "base\n");
        Ok(())
    }

    #[test]
    fn retries_a_step_only_until_git_records_progress() -> Result<()> {
        let (dir, _repo) = repo()?;
        let progress_file = dir.path().join(".git/next");
        std::fs::write(&progress_file, "1")?;
        let command = GitCommand {
            on_lock_error: LockRecovery::RetryUntilProgress {
                progress: progress_file.clone(),
            },
            ..git_program().writing(dir.path(), ["am", "--continue"])
        };
        let before = progress(&command.on_lock_error);
        assert_eq!(recover(&command, &before), Some(command.clone()));
        std::fs::write(&progress_file, "2")?;
        assert_eq!(recover(&command, &before), None);
        Ok(())
    }
}
