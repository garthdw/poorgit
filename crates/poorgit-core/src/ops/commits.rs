//! Commits, amends and `git mergetool`.

use anyhow::Result;
use poorgit_config as config;
use poorgit_git::{GitCommand, Repo};

use crate::rebase::signs_in_terminal;

/// A commit, amend or merge tool invocation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CommitOp {
    /// Commits the index with `summary` and `description`.
    Commit {
        summary: String,
        description: String,
        skip_hooks: bool,
    },
    /// Adds the index to `HEAD`, whichever commit it is by then. `RebaseOp::AmendTo` is for one
    /// chosen among the commits.
    Amend,
    /// Commits the index with a message written in git's editor, which starts with `message` if
    /// there is one.
    InEditor {
        message: Option<String>,
        skip_hooks: bool,
    },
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
            } | Self::InEditor {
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
            repo.commits()
                .create_command(summary, description, *skip_hooks),
            signs()?,
        ),
        CommitOp::Amend => (repo.commits().amend_command(), signs()?),
        CommitOp::InEditor {
            message,
            skip_hooks,
        } => (
            repo.commits()
                .create_in_editor_command(message.as_deref(), *skip_hooks),
            true,
        ),
        CommitOp::MergeTool => (repo.conflicts().mergetool_command(), true),
    })
}

#[cfg(test)]
mod tests {
    use anyhow::Result;
    use poorgit_git::test_support::{git, open_repo};

    use super::*;

    #[test]
    fn says_which_commits_need_the_terminal_to_sign() -> Result<()> {
        let dir = tempfile::tempdir()?;
        git(dir.path(), &["init", "-q", "-b", "main"])?;
        std::fs::write(dir.path().join("file1"), "one\n")?;
        git(dir.path(), &["add", "file1"])?;
        git(dir.path(), &["commit", "-q", "-m", "one"])?;
        let repo = open_repo(dir.path())?;
        let git_config = config::Git::default();

        git(dir.path(), &["config", "commit.gpgSign", "false"])?;
        assert!(!commit_command(&repo, &git_config, &CommitOp::Amend)?.1);

        git(dir.path(), &["config", "commit.gpgSign", "true"])?;
        assert!(commit_command(&repo, &git_config, &CommitOp::Amend)?.1);
        Ok(())
    }
}
