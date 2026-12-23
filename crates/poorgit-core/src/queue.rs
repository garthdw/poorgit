//! The order in which changes to a repository start, and which may run at once.

use std::collections::VecDeque;

use poorgit_git::Reset;

use crate::branches::BranchOp;
use crate::commits::CommitOp;
use crate::session::Change;
use crate::staging::DiscardOp;
use crate::sync::SyncOp;

/// What a change may run beside.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Lane {
    /// Talks to a remote, and changes neither the working tree nor a local branch.
    Remote,
    /// Changes only the working tree, the index, the stash, or what is checked out. It may start
    /// while a `Remote` one runs, as a push can take minutes in its hook.
    Local,
    /// Runs alone.
    Alone,
}

impl Lane {
    pub(crate) fn of(change: &Change) -> Self {
        match change {
            Change::Sync(op) => match op {
                SyncOp::Fetch
                | SyncOp::FetchRemote(_)
                | SyncOp::Push { .. }
                | SyncOp::PushTag { .. }
                | SyncOp::DeleteRemoteBranches(_) => Self::Remote,
                SyncOp::Pull { .. } | SyncOp::DeleteBranches(_) | SyncOp::FastForward(_) => {
                    Self::Alone
                }
            },
            Change::Stage(_)
            | Change::StageEntities { .. }
            | Change::ToggleStaged(_)
            | Change::StageAll
            | Change::Checkout(_)
            | Change::WriteFile { .. }
            | Change::MergeFile { .. }
            | Change::ResolveConflict { .. }
            | Change::Stash { .. } => Self::Local,
            Change::Branch(op) => match op {
                BranchOp::Checkout(_) | BranchOp::CheckoutPrevious => Self::Local,
                // These write to git's config, as a push that sets an upstream does, or delete
                // refs.
                BranchOp::CheckoutRemote(_)
                | BranchOp::Create { .. }
                | BranchOp::Rename { .. }
                | BranchOp::SetUpstream { .. }
                | BranchOp::UnsetUpstream(_)
                | BranchOp::Delete(_) => Self::Alone,
            },
            Change::Commit(op) => match op {
                CommitOp::Commit { .. }
                | CommitOp::Amend
                | CommitOp::InEditor
                | CommitOp::RewordHeadInEditor
                | CommitOp::MergeTool => Self::Local,
                CommitOp::RewordInEditor { .. } => Self::Alone,
            },
            Change::Discard { op, .. } => match op {
                DiscardOp::Files { .. }
                | DiscardOp::Lines { .. }
                | DiscardOp::Submodule(_)
                | DiscardOp::Checkout { .. }
                | DiscardOp::Reset(
                    Reset::Everything | Reset::Unstaged | Reset::Untracked | Reset::Staged,
                ) => Self::Local,
                DiscardOp::Worktree(_) | DiscardOp::Reset(Reset::To { .. }) => Self::Alone,
            },
            Change::AddWorktree { .. }
            | Change::Rebase { .. }
            | Change::Tag(_)
            | Change::Remote(_)
            | Change::Undo { .. } => Self::Alone,
            #[cfg(any(feature = "pull-requests", feature = "reviews"))]
            Change::SetGithubBaseRemote(_) => Self::Alone,
        }
    }
}

/// Changes that start in the order they were pushed, once those running allow it.
#[derive(Debug, Default)]
pub(crate) struct Queue {
    waiting: VecDeque<(Lane, Change)>,
    running: Vec<Lane>,
}

impl Queue {
    pub(crate) fn push(&mut self, change: Change) {
        self.waiting.push_back((Lane::of(&change), change));
    }

    /// Takes the first change waiting, if it may start now, for its caller to make and then
    /// `finish`. None goes ahead of it: a commit that overtook a queued push would be pushed with
    /// it.
    pub(crate) fn start(&mut self) -> Option<(Lane, Change)> {
        let &(lane, _) = self.waiting.front()?;
        if !self.may_start(lane) {
            return None;
        }
        self.running.push(lane);
        self.waiting.pop_front()
    }

    /// The changes that can't start yet, in the order they will, by `Change::action`.
    pub(crate) fn waiting(&self) -> Vec<&'static str> {
        let starting = self
            .waiting
            .front()
            .is_some_and(|&(lane, _)| self.may_start(lane));
        self.waiting
            .iter()
            .skip(usize::from(starting))
            .map(|(_, change)| change.action())
            .collect()
    }

    fn may_start(&self, lane: Lane) -> bool {
        self.running.is_empty() || (lane == Lane::Local && self.running == [Lane::Remote])
    }

    /// Forgets the change running in `lane`: no two of the same lane run at once.
    pub(crate) fn finish(&mut self, lane: Lane) {
        self.running.retain(|running| *running != lane);
    }
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    fn queue(lanes: &[Lane]) -> Queue {
        let mut queue = Queue::default();
        for lane in lanes {
            queue.push(match lane {
                Lane::Remote => Change::Sync(SyncOp::Fetch),
                Lane::Local => Change::StageAll,
                Lane::Alone => Change::Sync(SyncOp::FastForward(Vec::new())),
            });
        }
        queue
    }

    /// The lanes of the changes that start one after the other without any finishing.
    fn started(queue: &mut Queue) -> Vec<Lane> {
        std::iter::from_fn(|| queue.start().map(|(lane, _)| lane)).collect()
    }

    #[test]
    fn starts_only_local_changes_beside_one_with_a_remote() {
        use Lane::{Alone, Local, Remote};
        for (lanes, at_once) in [
            ([Remote, Local], 2),
            ([Remote, Remote], 1),
            ([Remote, Alone], 1),
            ([Local, Remote], 1),
            ([Local, Local], 1),
            ([Local, Alone], 1),
            ([Alone, Local], 1),
            ([Alone, Remote], 1),
            ([Alone, Alone], 1),
        ] {
            assert_eq!(started(&mut queue(&lanes)).len(), at_once, "{lanes:?}");
        }
    }

    #[test]
    fn starts_nothing_ahead_of_what_waits() {
        use Lane::{Local, Remote};
        let mut queue = queue(&[Remote, Remote, Local, Local]);
        assert_eq!(started(&mut queue), [Remote]);
        queue.finish(Remote);
        assert_eq!(started(&mut queue), [Remote, Local], "one local at a time");
        queue.finish(Local);
        assert_eq!(started(&mut queue), [Local]);
    }

    #[test]
    fn names_what_cannot_start_yet() {
        use Lane::{Alone, Local, Remote};
        let mut queue = queue(&[Remote, Local, Alone]);
        assert_eq!(queue.waiting(), ["Stage all files", "Fast forward branch"]);
        queue.start();
        assert_eq!(queue.waiting(), ["Fast forward branch"]);
        queue.start();
        queue.finish(Remote);
        assert_eq!(queue.waiting(), ["Fast forward branch"]);
        queue.finish(Local);
        assert!(queue.waiting().is_empty());
    }
}
