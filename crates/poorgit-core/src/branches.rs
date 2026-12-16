//! Checking out, creating, renaming and deleting branches, and adding worktrees.

use std::path::PathBuf;

use poorgit_git::{ChangesInTheWay, DiscardLoss, NewUpstream, Repo, WouldLose, loses_more};

use crate::error_text;

/// A change to the branches.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BranchOp {
    Checkout(String),
    /// Checks out what was checked out before.
    CheckoutPrevious,
    /// Checks out a remote-tracking branch, such as `origin/main`, as a new local branch
    /// tracking it.
    CheckoutRemote(String),
    Create {
        name: String,
        base: Option<String>,
    },
    Rename {
        from: String,
        to: String,
    },
    SetUpstream {
        branch: String,
        upstream: NewUpstream,
    },
    UnsetUpstream(String),
    Delete(BranchDeletion),
}

/// Deleting local branches, as lazygit's `BranchesHelper` does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BranchDeletion {
    pub names: Vec<String>,
    /// Whether to delete them though some have commits no other branch has.
    pub force: bool,
    /// What becomes of the other worktrees that have them checked out, before they go.
    pub worktrees: LeftWorktrees,
    /// Their remote branches, deleted once they are checked and before they go, so that they
    /// are kept if that fails.
    pub upstreams: Vec<NewUpstream>,
}

/// The other worktrees that have branches checked out, and what to do to them so that the
/// branches can be deleted.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum LeftWorktrees {
    #[default]
    None,
    /// Detaches them at the commit they are on.
    Detach(Vec<PathBuf>),
    /// Removes them, losing no more than is `accepted`.
    Remove {
        paths: Vec<PathBuf>,
        accepted: Vec<DiscardLoss>,
    },
}

/// A checkout as the questions about it were answered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Checkout {
    pub op: BranchOp,
    /// Whether the changes to tracked files are stashed around it, as lazygit's `CheckoutRef` once
    /// asked.
    pub stashes: bool,
    /// What it may lose.
    pub accepted: Vec<DiscardLoss>,
}

/// Why a change to the branches didn't happen.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BranchFailure {
    /// The branch to check out doesn't exist.
    NotFound,
    /// Checking out, with no more lost than was `accepted`, would overwrite changes to tracked
    /// files.
    ChangesInTheWay {
        accepted: Vec<DiscardLoss>,
    },
    /// The branch to delete has commits that would be lost.
    NotMerged,
    /// Removing the worktrees, or checking out, would lose these, which weren't accepted.
    Losing(Vec<DiscardLoss>),
    Failed(String),
}

impl From<anyhow::Error> for BranchFailure {
    fn from(error: anyhow::Error) -> Self {
        Self::Failed(error_text(error))
    }
}

/// Checks out as `op` says, stashing the changes to tracked files around it if it `stashes`,
/// unless that would lose more than is `accepted`.
pub fn check_out(
    repo: &Repo,
    op: &BranchOp,
    stashes: bool,
    accepted: Vec<DiscardLoss>,
) -> Result<(), BranchFailure> {
    let target = match op {
        BranchOp::Checkout(name)
        | BranchOp::CheckoutRemote(name)
        | BranchOp::Create { name, .. } => name,
        _ => "the previous branch",
    };
    let result = if stashes {
        // lazygit's `AutoStashForCheckout`.
        let message = format!("Auto-stashing changes for checking out {target}");
        repo.with_auto_stash(&message, || checkout(repo, op, &accepted))
    } else {
        checkout(repo, op, &accepted)
    };
    result.map_err(|error| branch_failure(error, accepted))
}

/// Changes the branches as `op` says, checking out with nothing to lose.
pub fn change_branches(repo: &Repo, op: &BranchOp) -> Result<(), BranchFailure> {
    match op {
        BranchOp::Checkout(name) if !repo.resolves(name) => Err(BranchFailure::NotFound),
        BranchOp::Checkout(_)
        | BranchOp::CheckoutPrevious
        | BranchOp::CheckoutRemote(_)
        | BranchOp::Create { .. } => {
            checkout(repo, op, &[]).map_err(|error| branch_failure(error, Vec::new()))
        }
        BranchOp::Rename { from, to } => Ok(repo.rename_branch(from, to)?),
        BranchOp::SetUpstream { branch, upstream } => {
            Ok(repo.set_upstream(Some(branch), upstream)?)
        }
        BranchOp::UnsetUpstream(branch) => Ok(repo.unset_upstream(branch)?),
        BranchOp::Delete(deletion) => delete_branches(repo, deletion),
    }
}

/// Checks out as `op` says, if it is a checkout, unless that would lose more than is `accepted`.
fn checkout(repo: &Repo, op: &BranchOp, accepted: &[DiscardLoss]) -> anyhow::Result<()> {
    match op {
        BranchOp::Checkout(name) => repo.checkout(name, accepted),
        BranchOp::CheckoutPrevious => repo.checkout_previous(accepted),
        BranchOp::CheckoutRemote(name) => repo.checkout_remote_branch(name, accepted),
        BranchOp::Create { name, base } => repo.create_branch(name, base.as_deref(), accepted),
        _ => anyhow::bail!("{op:?} isn't a checkout"),
    }
}

/// Why a checkout that could lose what is `accepted` failed, telling what is in its way apart.
fn branch_failure(error: anyhow::Error, accepted: Vec<DiscardLoss>) -> BranchFailure {
    if error.is::<ChangesInTheWay>() {
        return BranchFailure::ChangesInTheWay { accepted };
    }
    match error.downcast() {
        Ok(WouldLose(losses)) => BranchFailure::Losing(losses),
        Err(error) => error.into(),
    }
}

/// Deletes branches, once `check_deletion` finds nothing to ask about.
pub fn delete_branches(repo: &Repo, deletion: &BranchDeletion) -> Result<(), BranchFailure> {
    let losses = check_deletion(repo, deletion)?;
    match &deletion.worktrees {
        LeftWorktrees::None => {}
        LeftWorktrees::Detach(paths) => {
            for path in paths {
                repo.detach_worktree(path)?;
            }
        }
        LeftWorktrees::Remove { paths, .. } => {
            for path in paths {
                repo.remove_worktree(path, &losses)?;
            }
        }
    }
    Ok(repo.delete_branches(&deletion.names)?)
}

/// What removing the worktrees the branches are checked out in would lose, unless deleting them
/// would lose commits, or that loses more than was accepted: lazygit asks first about each.
pub fn check_deletion(
    repo: &Repo,
    deletion: &BranchDeletion,
) -> Result<Vec<DiscardLoss>, BranchFailure> {
    if !deletion.force {
        for name in &deletion.names {
            if !repo.is_merged(name)? {
                return Err(BranchFailure::NotMerged);
            }
        }
    }
    let LeftWorktrees::Remove { paths, accepted } = &deletion.worktrees else {
        return Ok(Vec::new());
    };
    let mut losses = Vec::new();
    for path in paths {
        losses.extend(repo.worktree_losses(path)?);
    }
    if loses_more(&losses, accepted) {
        return Err(BranchFailure::Losing(losses));
    }
    Ok(losses)
}
