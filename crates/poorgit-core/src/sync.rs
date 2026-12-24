//! Fetching, pulling, pushing, and managing remotes and tags.

use std::sync::Mutex;

use anyhow::Result;
use poorgit_config as config;
use poorgit_git::{
    Credential, DiscardLoss, Diverged, GitCommand, Head, NewUpstream, PushTarget, Reconcile,
    RemoteTip, Repo, Stopper, loses_more,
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
    /// A pull would lose these, and hasn't gone past fetching.
    WouldLose(Vec<DiscardLoss>),
    /// A push would replace this.
    Rejected(RemoteTip),
    /// A pull has to be told how to bring the branch and its upstream together.
    Diverged,
}

impl From<anyhow::Error> for SyncFailure {
    fn from(error: anyhow::Error) -> Self {
        if error.is::<Diverged>() {
            Self::Diverged
        } else {
            Self::Failed(error_text(error))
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
        /// What it may lose.
        accepted: Vec<DiscardLoss>,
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
    mut ask: impl FnMut(Credential) -> Option<String>,
) -> Result<(), SyncFailure> {
    // The repository is held only to make the command: a question for credentials can take as
    // long as the user does to answer, and refreshes would wait on it.
    let command = {
        let locked = lock(repo);
        match op {
            SyncOp::Fetch => locked.fetch_command(fetch_all),
            SyncOp::Pull {
                branch,
                upstream,
                reconcile,
                accepted,
            } => {
                if locked.head()? != Head::Branch(branch.clone()) {
                    return Err(SyncFailure::Failed(format!(
                        "Cannot pull '{branch}', as it is no longer checked out"
                    )));
                }
                let upstream = match upstream {
                    Some(upstream) if locked.has_commits()? => {
                        locked.set_upstream(None, upstream)?;
                        None
                    }
                    // git gives no upstream to a branch without commits but by pulling.
                    upstream => upstream.as_ref(),
                };
                let fetch = locked.fetch_to_pull_command(upstream);
                let pull = locked.pull_command(upstream, *reconcile);
                drop(locked);
                let mut given = Vec::new();
                fetch.run_stoppable(stopper, |credential| {
                    let answer = ask(credential)?;
                    given.retain(|(of, _)| *of != credential);
                    given.push((credential, answer.clone()));
                    Some(answer)
                })?;
                let losses = lock(repo).pull_losses(branch, *reconcile)?;
                if loses_more(&losses, accepted) {
                    return Err(SyncFailure::WouldLose(losses));
                }
                // The pull connects again, and is given the same answers, but for a token, which
                // may work only once.
                let printed = pull.run_stoppable(stopper, |credential| {
                    let known = (given.iter())
                        .position(|(of, _)| *of == credential && credential != Credential::Token);
                    match known {
                        Some(known) => Some(given.swap_remove(known).1),
                        None => ask(credential),
                    }
                });
                return Ok(lock(repo).pulled(printed)?);
            }
            SyncOp::Push {
                branch,
                lease,
                target,
            } => {
                let push = locked.push(branch, lease.as_ref(), target)?;
                drop(locked);
                return match push.run(stopper, ask)? {
                    Some(tip) => Err(SyncFailure::Rejected(tip)),
                    None => Ok(()),
                };
            }
            SyncOp::PushTag { remote, tag } => locked.push_tag_command(remote, tag),
            SyncOp::FetchRemote(remote) => locked.fetch_remote_command(remote),
            SyncOp::DeleteRemoteBranches(branches) => {
                let deletes = locked.delete_remote_branches_commands(branches);
                drop(locked);
                for delete in deletes {
                    delete.run_with_credentials(&mut ask)?;
                }
                return Ok(());
            }
            SyncOp::DeleteBranches(deletion) => {
                check_deletion(&locked, deletion).map_err(SyncFailure::Deleting)?;
                let deletes = locked.delete_remote_branches_commands(&deletion.upstreams);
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
    command.run_stoppable(stopper, ask)?;
    Ok(())
}

/// Fetches the upstreams of `branches` and brings them there, holding the repository only
/// while not fetching, as `sync` does.
fn fast_forward(
    repo: &Mutex<Repo>,
    branches: &[String],
    mut ask: impl FnMut(Credential) -> Option<String>,
) -> Result<(), SyncFailure> {
    let (plans, fetches) = {
        let repo = lock(repo);
        let plans = branches
            .iter()
            .map(|branch| repo.plan_fast_forward(branch))
            .collect::<Result<Vec<_>>>()?;
        let fetches = repo.fetch_upstreams_commands(&plans);
        (plans, fetches)
    };
    for fetch in fetches {
        fetch.run_with_credentials(&mut ask)?;
    }
    Ok(lock(repo).fast_forward(&plans)?)
}

/// Applies `op` to `repo`'s remotes.
pub fn change_remote(repo: &Repo, op: &RemoteOp) -> Result<()> {
    match op {
        RemoteOp::Add { name, url } => repo.add_remote(name, url),
        RemoteOp::Edit {
            name,
            new_name,
            url,
        } => repo.edit_remote(name, new_name, url),
        RemoteOp::Remove(name) => repo.remove_remote(name),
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
            let command = repo.create_tag_command(name, at.as_deref(), message);
            let in_terminal = !message.trim().is_empty()
                && signs_in_terminal(git, || repo.signs_tags()).map_err(error_text)?;
            if in_terminal {
                run_in_terminal(command)
            } else {
                command.run().map_err(error_text)
            }
        }
        TagOp::Delete(name) => repo.delete_tag(name).map_err(error_text),
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use poorgit_git::test_support::{git, repo_with_commits};
    use pretty_assertions::assert_eq;

    use super::*;
    use crate::branches::LeftWorktrees;

    #[test]
    fn signs_only_tags_with_a_message_in_the_terminal() -> Result<()> {
        let dir = repo_with_commits(1)?;
        let repo = Repo::open(dir.path())?;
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
                repo.delete_tag("v1.0")?;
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
    fn asks_before_a_pull_overwrites_an_ignored_file() -> Result<()> {
        // Whether the branch has commits of its own, and what is pulled into it.
        for (diverged, reconcile) in [
            (false, None),
            (true, Some(Reconcile::Merge)),
            (true, Some(Reconcile::Rebase)),
        ] {
            let remote = repo_with_commits(1)?;
            let dir = tempfile::tempdir()?;
            let path = dir.path();
            git(
                path,
                &["clone", "-q", &remote.path().to_string_lossy(), "."],
            )?;
            std::fs::write(remote.path().join("conf"), "theirs\n")?;
            git(remote.path(), &["add", "conf"])?;
            git(remote.path(), &["commit", "-q", "-m", "conf"])?;
            if diverged {
                git(path, &["commit", "-q", "--allow-empty", "-m", "mine"])?;
            }
            std::fs::write(path.join(".git/info/exclude"), "conf\n")?;
            std::fs::write(path.join("conf"), "mine\n")?;
            let repo = Mutex::new(Repo::open(path)?);
            let pull = |reconcile, accepted: &[DiscardLoss]| {
                let op = SyncOp::Pull {
                    branch: "main".into(),
                    upstream: None,
                    reconcile,
                    accepted: accepted.to_vec(),
                };
                sync(&repo, &op, false, &Stopper::default(), |_| None)
            };
            let losses = vec![DiscardLoss::Ignored(vec!["conf".into()])];
            if diverged {
                assert_eq!(pull(None, &[]), Err(SyncFailure::Diverged));
            }
            assert_eq!(
                pull(reconcile, &[]),
                Err(SyncFailure::WouldLose(losses.clone()))
            );
            assert_eq!(std::fs::read_to_string(path.join("conf"))?, "mine\n");
            assert_eq!(pull(reconcile, &losses), Ok(()), "{reconcile:?}");
            assert_eq!(std::fs::read_to_string(path.join("conf"))?, "theirs\n");
        }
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
        let repo = Mutex::new(Repo::open(path)?);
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
