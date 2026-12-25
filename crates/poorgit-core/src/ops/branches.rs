//! Checking out, creating, renaming and deleting branches, adding worktrees, and reading a
//! branch's commits.

use std::collections::BTreeMap;
use std::fmt;
use std::path::PathBuf;

use poorgit_config as config;
use poorgit_git::bstr::BString;
use poorgit_git::{
    ChangesInTheWay, CommitChanges, DiscardLoss, LineCounts, LogFilter, MainComparison,
    NewUpstream, Repo, WouldLose, loses_more, short_ref_name,
};

use crate::{GraphedCommits, error_text, log_options, wording};

/// A change to the branches.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BranchOp {
    Checkout(String),
    /// Checks out a local branch, discarding every change to tracked files.
    ForceCheckout(String),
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

/// A branch operation that checks out a branch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CheckoutOp {
    Checkout(String),
    /// Checks out a local branch, discarding every change to tracked files.
    ForceCheckout(String),
    /// Checks out what was checked out before.
    CheckoutPrevious,
    /// Checks out a remote-tracking branch, such as `origin/main`, as a new local branch
    /// tracking it.
    CheckoutRemote(String),
    Create {
        name: String,
        base: Option<String>,
    },
}

impl CheckoutOp {
    pub fn as_branch_op(&self) -> BranchOp {
        match self {
            Self::Checkout(name) => BranchOp::Checkout(name.clone()),
            Self::ForceCheckout(name) => BranchOp::ForceCheckout(name.clone()),
            Self::CheckoutPrevious => BranchOp::CheckoutPrevious,
            Self::CheckoutRemote(name) => BranchOp::CheckoutRemote(name.clone()),
            Self::Create { name, base } => BranchOp::Create {
                name: name.clone(),
                base: base.clone(),
            },
        }
    }
}

impl From<CheckoutOp> for BranchOp {
    fn from(op: CheckoutOp) -> Self {
        match op {
            CheckoutOp::Checkout(name) => Self::Checkout(name),
            CheckoutOp::ForceCheckout(name) => Self::ForceCheckout(name),
            CheckoutOp::CheckoutPrevious => Self::CheckoutPrevious,
            CheckoutOp::CheckoutRemote(name) => Self::CheckoutRemote(name),
            CheckoutOp::Create { name, base } => Self::Create { name, base },
        }
    }
}

impl TryFrom<BranchOp> for CheckoutOp {
    type Error = BranchOp;

    fn try_from(op: BranchOp) -> Result<Self, Self::Error> {
        match op {
            BranchOp::Checkout(name) => Ok(Self::Checkout(name)),
            BranchOp::ForceCheckout(name) => Ok(Self::ForceCheckout(name)),
            BranchOp::CheckoutPrevious => Ok(Self::CheckoutPrevious),
            BranchOp::CheckoutRemote(name) => Ok(Self::CheckoutRemote(name)),
            BranchOp::Create { name, base } => Ok(Self::Create { name, base }),
            other => Err(other),
        }
    }
}

/// A checkout as the questions about it were answered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Checkout {
    pub op: CheckoutOp,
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

impl BranchFailure {
    /// Whether the user can say to go ahead some other way.
    pub(crate) fn is_question(&self) -> bool {
        !matches!(self, Self::Failed(_))
    }
}

impl fmt::Display for BranchFailure {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotFound => formatter.write_str("The branch no longer exists."),
            Self::ChangesInTheWay { .. } => {
                formatter.write_str("It would overwrite uncommitted changes. Commit them first.")
            }
            Self::NotMerged => formatter.write_str("The branch has commits that aren't merged."),
            Self::Losing(losses) => {
                let losses = wording::list_losses(losses);
                write!(
                    formatter,
                    "It would discard the following for good.\n\n{losses}"
                )
            }
            Self::Failed(error) => formatter.write_str(error),
        }
    }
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
    op: &CheckoutOp,
    stashes: bool,
    accepted: Vec<DiscardLoss>,
) -> Result<(), BranchFailure> {
    let target = match op {
        CheckoutOp::Checkout(name)
        | CheckoutOp::ForceCheckout(name)
        | CheckoutOp::CheckoutRemote(name)
        | CheckoutOp::Create { name, .. } => name,
        CheckoutOp::CheckoutPrevious => "the previous branch",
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
        | BranchOp::ForceCheckout(_)
        | BranchOp::CheckoutPrevious
        | BranchOp::CheckoutRemote(_)
        | BranchOp::Create { .. } => {
            if let Ok(op) = CheckoutOp::try_from(op.clone()) {
                checkout(repo, &op, &[]).map_err(|error| branch_failure(error, Vec::new()))
            } else {
                unreachable!("matched only checkout variants")
            }
        }
        BranchOp::Rename { from, to } => Ok(repo.rename_branch(from, to)?),
        BranchOp::SetUpstream { branch, upstream } => {
            Ok(repo.set_upstream(Some(branch), upstream)?)
        }
        BranchOp::UnsetUpstream(branch) => Ok(repo.unset_upstream(branch)?),
        BranchOp::Delete(deletion) => delete_branches(repo, deletion),
    }
}

/// Checks out as `op` says, unless that would lose more than is `accepted`.
fn checkout(repo: &Repo, op: &CheckoutOp, accepted: &[DiscardLoss]) -> anyhow::Result<()> {
    match op {
        CheckoutOp::Checkout(name) => repo.checkout(name, accepted),
        CheckoutOp::ForceCheckout(name) => repo.force_checkout(name, accepted),
        CheckoutOp::CheckoutPrevious => repo.checkout_previous(accepted),
        CheckoutOp::CheckoutRemote(name) => repo.checkout_remote_branch(name, accepted),
        CheckoutOp::Create { name, base } => repo.create_branch(name, base.as_deref(), accepted),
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

/// Which commits of a branch or tag a frontend shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommitsOf {
    /// The full ref name of the branch or tag they are of, such as `refs/heads/topic`.
    pub reference: String,
    /// The branch to show only what is on one of the two, by its full ref name.
    pub diverged_from: Option<String>,
    pub filter: Option<LogFilter>,
}

impl CommitsOf {
    pub fn new(reference: impl Into<String>) -> Self {
        Self {
            reference: reference.into(),
            diverged_from: None,
            filter: None,
        }
    }

    pub fn name(&self) -> &str {
        short_ref_name(&self.reference)
    }

    pub fn title(&self) -> String {
        match &self.diverged_from {
            None => self.name().to_owned(),
            Some(other) => format!("{} <-> {}", self.name(), short_ref_name(other)),
        }
    }
}

/// How a branch has moved on from the main branch it came from, and what it changes since they
/// split, as `git diff main...branch` shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BranchComparison {
    pub comparison: MainComparison,
    /// The files changed from the merge base to the branch, `parent` being the merge base.
    pub changes: CommitChanges,
    /// How many lines each of `changes`' files changes, by path, `None` for a binary one.
    pub line_counts: BTreeMap<BString, Option<LineCounts>>,
}

/// How local branch `branch` compares with the main branch it came from, or `None` without one.
pub fn compare(
    repo: &Repo,
    git: &config::Git,
    branch: &str,
) -> anyhow::Result<Option<BranchComparison>> {
    let reference = format!("refs/heads/{branch}");
    let Some(comparison) = repo.compare_with_main(&reference, &git.main_branches)? else {
        return Ok(None);
    };
    let threshold = git.rename_similarity_threshold;
    let (base, tip) = (&comparison.merge_base, &comparison.tip);
    Ok(Some(BranchComparison {
        changes: repo.changes_between(Some(base), tip, threshold)?,
        line_counts: repo.line_counts_between(base, tip, &[], threshold, false)?,
        comparison,
    }))
}

/// The commits `of` a branch or tag, the first `limit` of them unless it is `None`.
pub fn read_commits(
    repo: &Repo,
    git: &config::Git,
    of: &CommitsOf,
    limit: Option<usize>,
) -> anyhow::Result<GraphedCommits> {
    let refs = repo.refs()?;
    let read = |reference, hidden| {
        let limit = limit.unwrap_or(usize::MAX);
        let options = log_options(git, of.filter.as_ref(), None);
        let commits =
            repo.ref_commits(&refs, reference, hidden, options, limit, &git.main_branches)?;
        anyhow::Ok(match of.filter {
            Some(_) => GraphedCommits::without_graph(commits),
            None => commits.into(),
        })
    };
    Ok(match &of.diverged_from {
        None => read(&of.reference, None)?,
        // Read apart, for neither side to crowd out the other.
        Some(other) => GraphedCommits::diverged(
            read(other, Some(&of.reference))?,
            read(&of.reference, Some(other))?,
        ),
    })
}
