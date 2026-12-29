//! Stashing changes and applying, popping, dropping or renaming stash entries.

use poorgit_git::{DiscardLoss, Repo, StashKind, loses_more};

use crate::staging::LossFailure;

/// A change to the stash, its entries by the hash of their commits.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StashOp {
    /// Stashes the changes `kind` takes.
    Push {
        kind: StashKind,
        message: String,
    },
    Apply(String),
    Pop(String),
    Drop(String),
    Rename {
        hash: String,
        message: String,
    },
}

impl StashOp {
    /// The action `self` is for, as lazygit's command log words it.
    pub fn action(&self) -> &'static str {
        match self {
            Self::Push { kind, .. } => stash_label(*kind),
            Self::Apply(_) => "Apply stash",
            Self::Pop(_) => "Pop stash",
            Self::Drop(_) => "Drop stash",
            Self::Rename { .. } => "Rename stash",
        }
    }
}

/// What the stash options menu and the command log call stashing the changes `kind` takes.
pub fn stash_label(kind: StashKind) -> &'static str {
    match kind {
        StashKind::Tracked => "Stash all changes",
        StashKind::KeepIndex => "Stash all changes and keep index",
        StashKind::IncludeUntracked => "Stash all changes including untracked files",
        StashKind::Snapshot => "Stash a snapshot of all changes, leaving them in place",
        StashKind::Staged => "Stash staged changes",
        StashKind::Unstaged => "Stash unstaged changes",
    }
}

/// Does `op`, unless it would lose more than is `accepted`, without running `started`.
pub fn change_stash(
    repo: &Repo,
    op: &StashOp,
    accepted: &[DiscardLoss],
    started: impl FnOnce(),
) -> Result<(), LossFailure> {
    let losses = match op {
        StashOp::Push { kind, .. } => repo.stash().push_losses(*kind)?,
        StashOp::Apply(hash) | StashOp::Pop(hash) => {
            repo.stash().losses(repo.stash().index_of(hash)?)?
        }
        StashOp::Drop(_) | StashOp::Rename { .. } => Vec::new(),
    };
    if loses_more(&losses, accepted) {
        return Err(LossFailure::Losing(losses));
    }
    started();
    match op {
        StashOp::Push { kind, message } => repo.stash().push(*kind, message),
        StashOp::Apply(hash) => repo.stash().apply(repo.stash().index_of(hash)?),
        StashOp::Pop(hash) => repo.stash().pop(repo.stash().index_of(hash)?),
        StashOp::Drop(hash) => repo.stash().drop(repo.stash().index_of(hash)?),
        StashOp::Rename { hash, message } => {
            repo.stash().rename(repo.stash().index_of(hash)?, message)
        }
    }?;
    Ok(())
}
