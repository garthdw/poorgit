//! Commits, amends, rewords in an editor and `git mergetool`.

use anyhow::Result;
use poorgit_config as config;
use poorgit_git::{GitCommand, Repo, TodoChange, TodoCommand, TodoEdit};

use crate::rebase::{sequence_editor, signs_in_terminal};

/// A commit, amend, reword in an editor or merge tool invocation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CommitOp {
    /// Commits the index with `summary` and `description`.
    Commit {
        summary: String,
        description: String,
        skip_hooks: bool,
    },
    /// Adds the index to `HEAD`.
    Amend,
    /// Commits the index with a message written in git's editor.
    InEditor,
    /// Rewords `HEAD` in git's editor.
    RewordHeadInEditor,
    /// Rewords commit `hash` in git's editor, in a rebase onto `base` or from the root.
    RewordInEditor { base: Option<String>, hash: String },
    /// Runs `git mergetool` in the terminal.
    MergeTool,
}

impl CommitOp {
    /// Whether running `self` in the background invokes `pre-commit` hooks.
    pub fn runs_pre_commit_hook(&self) -> bool {
        !matches!(
            self,
            Self::Commit {
                skip_hooks: true,
                ..
            }
        )
    }
}

/// The git command `op` runs, and whether it needs the terminal: for git's editor, or as
/// lazygit has it, for a passphrase when git signs the commit, unless `git.overrideGpg`.
pub fn commit_command(repo: &Repo, git: &config::Git, op: &CommitOp) -> Result<(GitCommand, bool)> {
    let signs = || signs_in_terminal(git, || repo.signs_commits());
    Ok(match op {
        CommitOp::Commit {
            summary,
            description,
            skip_hooks,
        } => (
            repo.commit_command(summary, description, *skip_hooks),
            signs()?,
        ),
        CommitOp::Amend => (repo.amend_command(), signs()?),
        CommitOp::InEditor => (repo.commit_in_editor_command(), true),
        CommitOp::RewordHeadInEditor => (repo.reword_head_in_editor_command(), true),
        CommitOp::RewordInEditor { base, hash } => {
            let reword = TodoEdit::Change(vec![TodoChange::new(hash.clone(), TodoCommand::Reword)]);
            (
                repo.rebase_in_editor_command(&sequence_editor()?, base.as_deref(), &reword)?,
                true,
            )
        }
        CommitOp::MergeTool => (repo.mergetool_command(), true),
    })
}

#[cfg(test)]
mod tests {
    use anyhow::Result;
    use poorgit_git::test_support::git;

    use super::*;

    #[test]
    fn says_which_commits_need_the_terminal_to_sign() -> Result<()> {
        let dir = tempfile::tempdir()?;
        git(dir.path(), &["init", "-q", "-b", "main"])?;
        std::fs::write(dir.path().join("file1"), "one\n")?;
        git(dir.path(), &["add", "file1"])?;
        git(dir.path(), &["commit", "-q", "-m", "one"])?;
        let repo = Repo::open(dir.path())?;
        let git_config = config::Git::default();

        git(dir.path(), &["config", "commit.gpgSign", "false"])?;
        assert!(!commit_command(&repo, &git_config, &CommitOp::Amend)?.1);

        git(dir.path(), &["config", "commit.gpgSign", "true"])?;
        assert!(commit_command(&repo, &git_config, &CommitOp::Amend)?.1);
        Ok(())
    }
}
