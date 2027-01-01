//! Fetching, pulling, pushing, and managing remotes and tags.

use std::sync::Mutex;

use anyhow::Result;
use poorgit_config as config;
use poorgit_git::{
    GitCommand, Head, NewUpstream, PullError, PushTarget, Reconcile, RemoteTip, Repo, Stopper,
};

use crate::branches::{BranchDeletion, BranchFailure, check_deletion, delete_branches};
use crate::rebase::signs_in_terminal;
use crate::{error_text, lock};

/// A change to the remotes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RemoteOp {
    Add {
        name: String,
        url: String,
    },
    /// Renames remote `name` to `new_name` if they differ, and points it at `url`.
    Edit {
        name: String,
        new_name: String,
        url: String,
    },
    Remove(String),
}

/// A change to the tags.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TagOp {
    /// Tags `at`, or `HEAD`, annotated if there is a message.
    Create {
        name: String,
        at: Option<String>,
        message: String,
    },
    Delete(String),
}

/// Why fetching, pulling or pushing failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SyncFailure {
    Failed(String),
    /// The user stopped it.
    Stopped,
    /// Deleting the local branches would lose what wasn't accepted.
    Deleting(BranchFailure),
    /// A push would replace this.
    Rejected(RemoteTip),
    /// A pull has to be told how to bring the branch and its upstream together.
    Diverged,
}

impl From<anyhow::Error> for SyncFailure {
    fn from(error: anyhow::Error) -> Self {
        Self::Failed(error_text(error))
    }
}

impl From<PullError> for SyncFailure {
    fn from(error: PullError) -> Self {
        match error {
            PullError::Diverged => Self::Diverged,
            PullError::Other(error) => error.into(),
        }
    }
}

/// Fetching, pulling or pushing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SyncOp {
    Fetch,
    /// Pulls into `branch`, the checked-out one, first making `upstream` its upstream if given.
    Pull {
        branch: String,
        upstream: Option<NewUpstream>,
        /// As git's config says if not given.
        reconcile: Option<Reconcile>,
    },
    Push {
        branch: String,
        /// What to replace, if it is forced.
        lease: Option<RemoteTip>,
        target: PushTarget,
    },
    PushTag {
        remote: String,
        tag: String,
    },
    FetchRemote(String),
    DeleteRemoteBranches(Vec<NewUpstream>),
    /// Deletes local branches with their remote ones.
    DeleteBranches(BranchDeletion),
    /// Brings local branches to their upstreams, fetching those first.
    FastForward(Vec<String>),
}

impl SyncOp {
    /// Whether git runs a `pre-push` hook for this operation.
    pub fn runs_pre_push_hook(&self) -> bool {
        matches!(
            self,
            Self::Push { .. }
                | Self::PushTag { .. }
                | Self::DeleteRemoteBranches(_)
                | Self::DeleteBranches(_)
        )
    }

    /// Whether it can be stopped halfway. The others could leave a merge half done, or only some
    /// of the branches changed.
    pub fn can_be_stopped(&self) -> bool {
        matches!(
            self,
            Self::Fetch | Self::FetchRemote(_) | Self::Push { .. } | Self::PushTag { .. }
        )
    }
}

/// Runs `op`, asking `ask` for whatever credentials git asks for. `stopper` stops one that
/// `can_be_stopped`.
pub fn sync(
    repo: &Mutex<Repo>,
    op: &SyncOp,
    fetch_all: bool,
    stopper: &Stopper,
    mut ask: impl FnMut(poorgit_git::Credential) -> Option<String>,
) -> Result<(), SyncFailure> {
    // The repository is held only to make the command: a question for credentials can take as
    // long as the user does to answer, and refreshes would wait on it.
    let command = {
        let locked = lock(repo);
        match op {
            SyncOp::Fetch => locked.sync().fetch_command(fetch_all),
            SyncOp::Pull {
                branch,
                upstream,
                reconcile,
            } => {
                if locked.head()? != Head::Branch(branch.clone()) {
                    return Err(SyncFailure::Failed(format!(
                        "Cannot pull '{branch}', as it is no longer checked out"
                    )));
                }
                match upstream {
                    Some(upstream) if locked.has_commits()? => {
                        locked.sync().set_upstream(None, upstream)?;
                        locked.sync().pull_command(None, *reconcile)
                    }
                    // git gives no upstream to a branch without commits but by pulling.
                    upstream => locked.sync().pull_command(upstream.as_ref(), *reconcile),
                }
            }
            SyncOp::Push {
                branch,
                lease,
                target,
            } => {
                let push = locked.sync().push(branch, lease.as_ref(), target)?;
                drop(locked);
                return match push.run(stopper, ask)? {
                    Some(tip) => Err(SyncFailure::Rejected(tip)),
                    None => Ok(()),
                };
            }
            SyncOp::PushTag { remote, tag } => locked.tags().push_command(remote, tag),
            SyncOp::FetchRemote(remote) => locked.remotes().fetch_command(remote),
            SyncOp::DeleteRemoteBranches(branches) => {
                let deletes = locked.remotes().delete_branches_commands(branches);
                drop(locked);
                for delete in deletes {
                    delete.run_with_credentials(&mut ask)?;
                }
                return Ok(());
            }
            SyncOp::DeleteBranches(deletion) => {
                check_deletion(&locked, deletion).map_err(SyncFailure::Deleting)?;
                let deletes = locked
                    .remotes()
                    .delete_branches_commands(&deletion.upstreams);
                drop(locked);
                for delete in deletes {
                    delete.run_with_credentials(&mut ask)?;
                }
                // Checked already, and with their upstreams gone, git can no longer tell that
                // they were merged into them.
                let checked = BranchDeletion {
                    force: true,
                    ..deletion.clone()
                };
                return delete_branches(&lock(repo), &checked).map_err(SyncFailure::Deleting);
            }
            SyncOp::FastForward(branches) => {
                drop(locked);
                return fast_forward(repo, branches, ask);
            }
        }
    };
    let printed = command.run_stoppable(stopper, ask);
    if let SyncOp::Pull { .. } = op {
        return Ok(lock(repo).sync().pulled(printed)?);
    }
    printed?;
    Ok(())
}

/// Fetches the upstreams of `branches` and brings them there, holding the repository only
/// while not fetching, as `sync` does.
fn fast_forward(
    repo: &Mutex<Repo>,
    branches: &[String],
    mut ask: impl FnMut(poorgit_git::Credential) -> Option<String>,
) -> Result<(), SyncFailure> {
    let (plans, fetches) = {
        let repo = lock(repo);
        let plans = branches
            .iter()
            .map(|branch| repo.sync().plan_fast_forward(branch))
            .collect::<Result<Vec<_>>>()?;
        let fetches = repo.sync().fetch_upstreams_commands(&plans);
        (plans, fetches)
    };
    for fetch in fetches {
        fetch.run_with_credentials(&mut ask)?;
    }
    Ok(lock(repo).sync().fast_forward(&plans)?)
}

/// Applies `op` to `repo`'s remotes.
pub fn change_remote(repo: &Repo, op: &RemoteOp) -> Result<()> {
    match op {
        RemoteOp::Add { name, url } => repo.remotes().add(name, url),
        RemoteOp::Edit {
            name,
            new_name,
            url,
        } => repo.remotes().edit(name, new_name, url),
        RemoteOp::Remove(name) => repo.remotes().remove(name),
    }
}

/// Applies `op` to `repo`'s tags, through `run_in_terminal` where git asks for a passphrase to
/// sign one. It signs only those with a message.
pub fn change_tag(
    repo: &Repo,
    git: &config::Git,
    op: &TagOp,
    run_in_terminal: impl FnOnce(GitCommand) -> Result<(), String>,
) -> Result<(), String> {
    match op {
        TagOp::Create { name, at, message } => {
            let command = repo.tags().create_command(name, at.as_deref(), message);
            let in_terminal = !message.trim().is_empty()
                && signs_in_terminal(git, || repo.signs_tags()).map_err(error_text)?;
            if in_terminal {
                run_in_terminal(command)
            } else {
                command.run().map_err(error_text)
            }
        }
        TagOp::Delete(name) => repo.tags().delete(name).map_err(error_text),
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use poorgit_git::test_support::{git, open_repo, repo_with_commits};
    use pretty_assertions::assert_eq;

    use super::*;
    use crate::branches::LeftWorktrees;

    #[test]
    fn signs_only_tags_with_a_message_in_the_terminal() -> Result<()> {
        poorgit_git::test_support::isolate();
        let dir = repo_with_commits(1)?;
        let repo = open_repo(dir.path())?;
        let created_in_terminal = |git: &config::Git, message: &str| {
            let op = TagOp::Create {
                name: "v1.0".into(),
                at: None,
                message: message.into(),
            };
            let asked = Cell::new(false);
            let changed = change_tag(&repo, git, &op, |_| {
                asked.set(true);
                Ok(())
            });
            changed.map_err(anyhow::Error::msg)?;
            if !asked.get() {
                repo.tags().delete("v1.0")?;
            }
            anyhow::Ok(asked.get())
        };
        let git_config = config::Git::default();

        git(dir.path(), &["config", "tag.gpgSign", "true"])?;
        assert!(created_in_terminal(&git_config, "Release")?);
        assert!(!created_in_terminal(&git_config, " ")?);

        git(dir.path(), &["config", "tag.gpgSign", "false"])?;
        assert!(!created_in_terminal(&git_config, "Release")?);
        Ok(())
    }

    #[test]
    fn deletes_no_remote_branch_while_its_local_one_would_lose_commits() -> Result<()> {
        let upstream = tempfile::tempdir()?;
        git(upstream.path(), &["init", "-q", "--bare", "-b", "main"])?;
        let dir = tempfile::tempdir()?;
        let path = dir.path();
        git(path, &["init", "-q", "-b", "main"])?;
        std::fs::write(path.join("file1"), "one\n")?;
        git(path, &["add", "file1"])?;
        git(path, &["commit", "-q", "-m", "initial"])?;
        let url = upstream.path().to_string_lossy();
        git(path, &["remote", "add", "origin", &url])?;
        git(path, &["push", "-q", "-u", "origin", "main"])?;
        git(path, &["switch", "-q", "-c", "feature"])?;
        git(path, &["commit", "-q", "--allow-empty", "-m", "pushed"])?;
        git(path, &["push", "-q", "-u", "origin", "feature"])?;
        git(path, &["commit", "-q", "--allow-empty", "-m", "not pushed"])?;
        git(path, &["switch", "-q", "main"])?;
        let repo = Mutex::new(open_repo(path)?);
        let deletion = |force| {
            SyncOp::DeleteBranches(BranchDeletion {
                names: vec!["feature".into()],
                force,
                worktrees: LeftWorktrees::None,
                upstreams: vec![NewUpstream {
                    remote: "origin".into(),
                    branch: "feature".into(),
                }],
            })
        };
        let remote_branches = || git(upstream.path(), &["branch", "--format=%(refname:short)"]);

        assert_eq!(
            sync(&repo, &deletion(false), false, &Stopper::default(), |_| {
                None
            }),
            Err(SyncFailure::Deleting(BranchFailure::NotMerged))
        );
        assert_eq!(remote_branches()?, "feature\nmain\n");
        assert_eq!(
            sync(&repo, &deletion(true), false, &Stopper::default(), |_| None),
            Ok(())
        );
        assert_eq!(remote_branches()?, "main\n");
        assert_eq!(git(path, &["branch", "--list", "feature"])?, "");
        Ok(())
    }
}
