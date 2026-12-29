//! The order in which changes to a repository start, which may run at once, which are cancelled when
//! one fails or is cancelled, and how all wait while one asks the user something.

use std::collections::{BTreeSet, VecDeque};
use std::sync::Arc;

use poorgit_git::{Reset, Stopper, undo};

use crate::branches::{BranchOp, Checkout, CheckoutOp};
use crate::commits::CommitOp;
use crate::protocol::{Cancelled, Change};
use crate::rebase::RebaseOp;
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
            | Change::Ignore { .. }
            | Change::Checkout(_)
            | Change::WriteFile { .. }
            | Change::MergeFile { .. }
            | Change::ResolveConflict { .. }
            | Change::Stash { .. }
            | Change::Bisect(_)
            | Change::Commit(_) => Self::Local,
            Change::Branch(op) => match op {
                BranchOp::Checkout(
                    CheckoutOp::Checkout(_)
                    | CheckoutOp::ForceCheckout(_)
                    | CheckoutOp::CheckoutPrevious,
                ) => Self::Local,
                // These write to git's config, as a push that sets an upstream does, or delete
                // refs.
                BranchOp::Checkout(CheckoutOp::CheckoutRemote(_) | CheckoutOp::Create { .. })
                | BranchOp::Rename { .. }
                | BranchOp::SetUpstream { .. }
                | BranchOp::UnsetUpstream(_)
                | BranchOp::Delete(_) => Self::Alone,
            },
            Change::Discard { op, .. } => match op {
                DiscardOp::Files { .. }
                | DiscardOp::Lines { .. }
                | DiscardOp::Submodule(_)
                | DiscardOp::Checkout { .. }
                | DiscardOp::Reset(
                    Reset::Everything | Reset::Unstaged | Reset::Untracked | Reset::Staged,
                ) => Self::Local,
                DiscardOp::Worktree(_)
                | DiscardOp::RemoveSubmodule(_)
                | DiscardOp::DeinitSubmodules
                | DiscardOp::Reset(Reset::To { .. }) => Self::Alone,
            },
            Change::AddWorktree { .. }
            | Change::Rebase { .. }
            | Change::Tag(_)
            | Change::Submodule(_)
            | Change::Remote(_)
            | Change::Undo { .. } => Self::Alone,
            #[cfg(any(feature = "pull-requests", feature = "reviews"))]
            Change::SetBaseRemote(_) => Self::Alone,
        }
    }

    fn may_join(self, running: &[Self]) -> bool {
        running.is_empty() || (self == Self::Local && running == [Self::Remote])
    }
}

/// Local branches, by their short names.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Branches {
    Only(BTreeSet<String>),
    /// Which ones can't be told, so it could be any.
    Any,
}

impl Default for Branches {
    fn default() -> Self {
        Self::Only(BTreeSet::new())
    }
}

impl Branches {
    pub(crate) fn only<'name>(names: impl IntoIterator<Item = &'name String>) -> Self {
        Self::Only(names.into_iter().cloned().collect())
    }

    fn overlap(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Only(these), Self::Only(those)) => !these.is_disjoint(those),
            (Self::Any, Self::Any) => true,
            (Self::Any, Self::Only(names)) | (Self::Only(names), Self::Any) => !names.is_empty(),
        }
    }

    fn add(&mut self, other: Self) {
        match (&mut *self, other) {
            (Self::Only(these), Self::Only(those)) => these.extend(those),
            _ => *self = Self::Any,
        }
    }

    fn after_checkout(op: &CheckoutOp) -> Self {
        match op {
            CheckoutOp::Checkout(name)
            | CheckoutOp::ForceCheckout(name)
            | CheckoutOp::Create { name, .. } => Self::only([name]),
            CheckoutOp::CheckoutRemote(name) => Self::only([&tracking_branch(name)]),
            CheckoutOp::CheckoutPrevious => Self::Any,
        }
    }

    /// What is checked out once `change` is made with these checked out.
    fn after(self, change: &Change) -> Self {
        match change {
            Change::Checkout(Checkout { op, .. }) => Self::after_checkout(op),
            Change::Branch(op) => match op {
                BranchOp::Checkout(op) => Self::after_checkout(op),
                BranchOp::Rename { from, to } if self == Self::only([from]) => Self::only([to]),
                BranchOp::Rename { .. }
                | BranchOp::SetUpstream { .. }
                | BranchOp::UnsetUpstream(_)
                | BranchOp::Delete(_) => self,
            },
            Change::Undo {
                step: undo::Step::Checkout(to),
                ..
            } => Self::only([to]),
            Change::Bisect(_) => Self::Any,
            Change::Rebase {
                op: RebaseOp::MoveCommits { name, .. },
                ..
            } => Self::only([name]),
            _ => self,
        }
    }
}

/// The local branch that checking out `remote_branch`, such as `origin/main`, makes.
fn tracking_branch(remote_branch: &str) -> String {
    let name = remote_branch.split_once('/').map(|(_, name)| name);
    name.unwrap_or(remote_branch).to_owned()
}

/// What a change that fails may leave other than those after it expect.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
struct Touched {
    /// The working tree, the index, the stash or what is checked out.
    working_tree: bool,
    branches: Branches,
}

impl Touched {
    fn by_checkout(op: &CheckoutOp) -> Self {
        let branches = match op {
            CheckoutOp::Checkout(_)
            | CheckoutOp::ForceCheckout(_)
            | CheckoutOp::CheckoutPrevious => Branches::default(),
            CheckoutOp::CheckoutRemote(name) => Branches::only([&tracking_branch(name)]),
            CheckoutOp::Create { name, .. } => Branches::only([name]),
        };
        Self {
            working_tree: true,
            branches,
        }
    }

    /// What `change` touches, made with `checked_out` checked out.
    fn by(change: &Change, checked_out: &Branches) -> Self {
        let working_tree = || Self {
            working_tree: true,
            branches: Branches::default(),
        };
        let checked_out_branch = || Self {
            working_tree: true,
            branches: checked_out.clone(),
        };
        let branches = |branches| Self {
            working_tree: false,
            branches,
        };
        match change {
            Change::Stage(_)
            | Change::StageEntities { .. }
            | Change::ToggleStaged(_)
            | Change::StageAll
            | Change::Ignore { .. }
            | Change::WriteFile { .. }
            | Change::MergeFile { .. }
            | Change::ResolveConflict { .. }
            | Change::Bisect(_)
            | Change::Submodule(_)
            // Even one that only drops an entry: applying it may be what failed.
            | Change::Stash { .. } => working_tree(),
            Change::Checkout(Checkout { op, .. }) => Self::by_checkout(op),
            Change::Branch(op) => match op {
                BranchOp::Checkout(op) => Self::by_checkout(op),
                BranchOp::Rename { from, to } => branches(Branches::only([from, to])),
                BranchOp::SetUpstream { branch, .. } | BranchOp::UnsetUpstream(branch) => {
                    branches(Branches::only([branch]))
                }
                BranchOp::Delete(deletion) => branches(Branches::only(&deletion.names)),
            },
            Change::AddWorktree { branch, .. } => branches(Branches::only(branch)),
            Change::Rebase { op, .. } => {
                let mut touched = checked_out_branch();
                if let RebaseOp::MoveCommits { name, .. } = op {
                    touched.branches.add(Branches::only([name]));
                }
                touched
            }
            Change::Sync(op) => match op {
                SyncOp::Pull { branch, .. } => Self {
                    working_tree: true,
                    branches: Branches::only([branch]),
                },
                SyncOp::Push { branch, .. } => branches(Branches::only([branch])),
                SyncOp::DeleteBranches(deletion) => branches(Branches::only(&deletion.names)),
                SyncOp::FastForward(names) => branches(Branches::only(names)),
                SyncOp::Fetch
                | SyncOp::FetchRemote(_)
                | SyncOp::PushTag { .. }
                | SyncOp::DeleteRemoteBranches(_) => Self::default(),
            },
            Change::Commit(op) => match op {
                CommitOp::Commit { .. } | CommitOp::Amend | CommitOp::InEditor { .. } => {
                    checked_out_branch()
                }
                CommitOp::MergeTool => working_tree(),
            },
            Change::Discard { op, .. } => match op {
                DiscardOp::Files { .. }
                | DiscardOp::Lines { .. }
                | DiscardOp::Submodule(_)
                | DiscardOp::RemoveSubmodule(_)
                | DiscardOp::DeinitSubmodules
                | DiscardOp::Checkout { .. }
                | DiscardOp::Reset(
                    Reset::Everything | Reset::Unstaged | Reset::Untracked | Reset::Staged,
                ) => working_tree(),
                DiscardOp::Reset(Reset::To { .. }) => checked_out_branch(),
                // Another's working tree.
                DiscardOp::Worktree(_) => Self::default(),
            },
            Change::Undo { step, .. } => match step {
                undo::Step::SoftReset(_)
                | undo::Step::HardReset(_)
                | undo::Step::ResetBack(_) => checked_out_branch(),
                undo::Step::Checkout(_) => working_tree(),
            },
            Change::Tag(_) | Change::Remote(_) => Self::default(),
            #[cfg(any(feature = "pull-requests", feature = "reviews"))]
            Change::SetBaseRemote(_) => Self::default(),
        }
    }

    fn overlaps(&self, other: &Self) -> bool {
        self.working_tree && other.working_tree || self.branches.overlap(&other.branches)
    }

    fn add(&mut self, other: Self) {
        self.working_tree |= other.working_tree;
        self.branches.add(other.branches);
    }
}

/// A change that was sent, numbered to tell it from others just like it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SentChange {
    pub id: u64,
    /// Behind an `Arc`, as one can hold all that is typed into a file.
    pub change: Arc<Change>,
}

/// The changes sent that aren't done.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Unfinished {
    pub running: Vec<SentChange>,
    /// Those that can't start yet, in the order they will.
    pub waiting: Vec<SentChange>,
}

impl SentChange {
    fn lane(&self) -> Lane {
        Lane::of(&self.change)
    }
}

/// A change that `Queue::start` gave.
#[derive(Debug, Clone)]
pub(crate) struct Running {
    pub(crate) sent: SentChange,
    pub(crate) stopper: Arc<Stopper>,
    touched: Touched,
    /// What was checked out as it started.
    checked_out: Branches,
    /// Whether it is made, and its answer is being told.
    made: bool,
}

/// Changes that start in the order they were pushed, once those running allow it.
#[derive(Debug, Default)]
pub(crate) struct Queue {
    waiting: VecDeque<SentChange>,
    running: Vec<Running>,
    /// How many were sent, to number the next.
    sent: u64,
    /// What is to be checked out once those running are done.
    checked_out: Branches,
    /// Changes that stopped to ask the user something. None starts until each is answered.
    asking: Vec<Running>,
}

impl Queue {
    pub(crate) fn push(&mut self, change: Change) {
        let sent = self.number(change);
        self.waiting.push_back(sent);
    }

    fn number(&mut self, change: Change) -> SentChange {
        self.sent += 1;
        SentChange {
            id: self.sent,
            change: Arc::new(change),
        }
    }

    /// Takes the first change waiting, if it may start now, for its caller to make and then
    /// `finish`. None goes ahead of it: a commit that overtook a queued push would be pushed with
    /// it. `checked_out` reads what is checked out.
    pub(crate) fn start(&mut self, checked_out: impl FnOnce() -> Branches) -> Option<Running> {
        if !self.may_start(
            self.waiting.front()?,
            self.running.iter().map(|it| &it.sent),
        ) {
            return None;
        }
        let sent = self.waiting.pop_front()?;
        let checked_out = checked_out();
        let touched = Touched::by(&sent.change, &checked_out);
        self.checked_out = checked_out.clone().after(&sent.change);
        let running = Running {
            sent,
            stopper: Arc::default(),
            touched,
            checked_out,
            made: false,
        };
        self.running.push(running.clone());
        Some(running)
    }

    /// Takes out the changes waiting that share the working tree or a branch with `failed`, or
    /// with one taken out before them: a push is to go with its commit, even if it was the stage
    /// before both that failed.
    pub(crate) fn cancel_after(&mut self, failed: &Running) -> Option<Cancelled> {
        let changes = self.take_out(None, failed.touched.clone());
        // One beside a remote's may have checked out another branch since it started.
        if failed.sent.lane() != Lane::Remote {
            self.checked_out.clone_from(&failed.checked_out);
        }
        (!changes.is_empty()).then(|| Cancelled {
            after: failed.sent.change.name(),
            reason: crate::CancelReason::AfterFailure,
            changes,
        })
    }

    /// Takes out the change numbered `id`, if it waits, then those waiting that `cancel_after`
    /// would had it failed. One that is running is stopped instead, if it can be, and its own event
    /// says so.
    pub(crate) fn cancel(&mut self, id: u64) -> Option<Cancelled> {
        let running = self.running.iter().find(|running| running.sent.id == id);
        if let Some(Running { sent, stopper, .. }) = running
            && sent.change.can_be_stopped()
        {
            stopper.stop();
        }
        let changes = self.take_out(Some(id), Touched::default());
        Some(Cancelled {
            after: changes.first()?.name(),
            reason: crate::CancelReason::ByUser,
            changes,
        })
    }

    /// Takes out the change waiting that `id` numbers, if any, and those that share the working
    /// tree or a branch with `touched` or with one taken out before them.
    fn take_out(&mut self, id: Option<u64>, mut touched: Touched) -> Vec<Change> {
        let mut checked_out = self.checked_out.clone();
        let mut taken_out = Vec::new();
        for sent in std::mem::take(&mut self.waiting) {
            let touches = Touched::by(&sent.change, &checked_out);
            checked_out = checked_out.after(&sent.change);
            if id == Some(sent.id) || touches.overlaps(&touched) {
                touched.add(touches);
                taken_out.push(Arc::unwrap_or_clone(sent.change));
            } else {
                self.waiting.push_back(sent);
            }
        }
        taken_out
    }

    /// The changes that aren't made yet, one about to start being as good as running.
    pub(crate) fn unfinished(&self) -> Unfinished {
        let mut running: Vec<_> = (self.running.iter())
            .filter(|running| !running.made)
            .map(|running| running.sent.clone())
            .collect();
        let mut waiting: Vec<_> = self.waiting.iter().cloned().collect();
        if (waiting.first()).is_some_and(|first| self.may_start(first, &running)) {
            running.push(waiting.remove(0));
        }
        Unfinished { running, waiting }
    }

    fn may_start<'sent>(
        &self,
        sent: &SentChange,
        running: impl IntoIterator<Item = &'sent SentChange>,
    ) -> bool {
        let running: Vec<_> = running.into_iter().map(SentChange::lane).collect();
        self.asking.is_empty() && sent.lane().may_join(&running)
    }

    /// Has nothing count as waiting for `running`, which is made. What a frontend sends as soon as
    /// it has the answer would otherwise show as queued, until `finish` lets it start.
    pub(crate) fn made(&mut self, made: &Running) {
        for running in &mut self.running {
            running.made |= running.sent.id == made.sent.id;
        }
    }

    /// Holds the changes waiting until the user answers what `running` stopped to ask, giving the
    /// question's number, which is the change's own, or `None` with nothing to hold.
    pub(crate) fn hold(&mut self, running: &Running) -> Option<u64> {
        if self.waiting.is_empty() {
            return None;
        }
        self.asking.push(running.clone());
        Some(running.sent.id)
    }

    /// Has `change` start first, as the answer to `question`.
    pub(crate) fn answer(&mut self, question: u64, change: Change) {
        self.asking.retain(|asking| asking.sent.id != question);
        let sent = self.number(change);
        self.waiting.push_front(sent);
    }

    /// Forgets the changes that haven't started.
    pub(crate) fn drop_waiting(&mut self) {
        self.waiting.clear();
        self.asking.clear();
    }

    /// Lets those waiting go on without the change that asked `question`, but for those that
    /// depend on it, which it takes out.
    pub(crate) fn decline(&mut self, question: u64) -> Option<Cancelled> {
        let index = (self.asking.iter()).position(|asking| asking.sent.id == question)?;
        let asking = self.asking.remove(index);
        self.cancel_after(&asking)
    }

    pub(crate) fn finish(&mut self, done: &Running) {
        self.running
            .retain(|running| running.sent.id != done.sent.id);
    }
}

#[cfg(test)]
mod tests {
    use poorgit_git::{NewUpstream, PushTarget};
    use pretty_assertions::assert_eq;

    use super::*;
    use crate::stash::StashOp;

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

    /// Starts the next change with `main` checked out.
    fn start(queue: &mut Queue) -> Option<Running> {
        queue.start(|| Branches::only([&"main".to_owned()]))
    }

    /// Starts the next change, and gives it.
    fn next(queue: &mut Queue) -> Option<Change> {
        start(queue).map(|running| Change::clone(&running.sent.change))
    }

    fn waiting(queue: &Queue) -> Vec<&'static str> {
        (queue.unfinished().waiting.iter())
            .map(|sent| sent.change.action())
            .collect()
    }

    /// The lanes of the changes that start one after the other without any finishing.
    fn started(queue: &mut Queue) -> Vec<Lane> {
        std::iter::from_fn(|| start(queue).map(|running| running.sent.lane())).collect()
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
        let first = start(&mut queue).expect("nothing runs");
        assert_eq!(started(&mut queue), []);
        queue.finish(&first);
        start(&mut queue).expect("nothing runs");
        let local = start(&mut queue).expect("only a remote one runs");
        assert_eq!(started(&mut queue), [], "one local at a time");
        queue.finish(&local);
        assert_eq!(started(&mut queue), [Local]);
    }

    #[test]
    fn names_what_cannot_start_yet() {
        use Lane::{Alone, Local, Remote};
        let mut queue = queue(&[Remote, Local, Alone]);
        assert_eq!(waiting(&queue), ["Stage all files", "Fast forward branch"]);
        let remote = start(&mut queue).expect("nothing runs");
        assert_eq!(waiting(&queue), ["Fast forward branch"]);
        let local = start(&mut queue).expect("only a remote one runs");
        queue.finish(&remote);
        assert_eq!(waiting(&queue), ["Fast forward branch"]);
        queue.finish(&local);
        assert!(waiting(&queue).is_empty());
    }

    #[test]
    fn starts_nothing_until_an_answer_is_told_though_nothing_waits_for_it() {
        use Lane::{Alone, Local};
        let mut queue = queue(&[Alone, Local]);
        let running = start(&mut queue).expect("nothing runs");
        assert_eq!(waiting(&queue), ["Stage all files"]);
        queue.made(&running);
        assert!(waiting(&queue).is_empty());
        assert!(start(&mut queue).is_none());
        queue.finish(&running);
        assert_eq!(started(&mut queue), [Local]);
    }

    fn push(branch: &str) -> Change {
        Change::Sync(SyncOp::Push {
            branch: branch.into(),
            lease: None,
            target: PushTarget::New(NewUpstream {
                remote: "origin".into(),
                branch: branch.into(),
            }),
        })
    }

    fn checkout(branch: &str) -> Change {
        Change::Branch(BranchOp::Checkout(CheckoutOp::Checkout(branch.into())))
    }

    fn rename(from: &str, to: &str) -> Change {
        Change::Branch(BranchOp::Rename {
            from: from.into(),
            to: to.into(),
        })
    }

    fn fast_forward(branch: &str) -> Change {
        Change::Sync(SyncOp::FastForward(vec![branch.into()]))
    }

    fn changes(cancelled: Option<Cancelled>) -> Vec<Change> {
        cancelled.map_or_else(Vec::new, |cancelled| cancelled.changes)
    }

    /// Which of `waiting` are cancelled as `failed`, made on `main`, fails, by index.
    fn cancelled(failed: Change, waiting: &[Change]) -> Vec<usize> {
        let mut queue = Queue::default();
        queue.push(failed);
        for change in waiting {
            queue.push(change.clone());
        }
        let running = start(&mut queue).expect("nothing runs");
        let cancelled = changes(queue.cancel_after(&running));
        let kept: Vec<_> = queue.waiting.iter().map(|sent| &*sent.change).collect();
        let (gone, left): (Vec<_>, Vec<_>) =
            (waiting.iter().enumerate()).partition(|(_, change)| cancelled.contains(change));
        assert!(left.into_iter().map(|(_, change)| change).eq(kept));
        gone.into_iter().map(|(index, _)| index).collect()
    }

    #[test]
    fn cancels_what_shares_the_working_tree_or_a_branch_with_a_failure() {
        let commit = || Change::Commit(CommitOp::Amend);
        let fetch = || Change::Sync(SyncOp::Fetch);
        for (case, failed, waiting, expected) in [
            (
                "a commit's own push",
                commit(),
                vec![push("main"), push("other"), fetch()],
                vec![0],
            ),
            (
                "a push's own branch",
                push("other"),
                vec![push("main"), push("other"), Change::StageAll],
                vec![1],
            ),
            (
                "what follows one cancelled",
                Change::StageAll,
                vec![commit(), push("other"), push("main")],
                vec![0, 2],
            ),
            (
                "the push of the branch that was to be checked out",
                checkout("other"),
                vec![commit(), push("main"), push("other")],
                vec![0, 2],
            ),
            (
                "not a commit on a branch checked out since",
                push("main"),
                vec![checkout("other"), commit(), push("other")],
                vec![],
            ),
            (
                "a commit on a branch renamed since",
                push("new"),
                vec![rename("main", "new"), commit()],
                vec![0, 1],
            ),
            (
                "a commit on what may be any branch",
                push("other"),
                vec![
                    Change::Branch(BranchOp::Checkout(CheckoutOp::CheckoutPrevious)),
                    commit(),
                ],
                vec![1],
            ),
            (
                "dropping a stash that failed to apply",
                stash(StashOp::Apply),
                vec![stash(StashOp::Drop), fast_forward("other")],
                vec![0],
            ),
            (
                "nothing after a fetch",
                fetch(),
                vec![Change::StageAll, commit(), push("main")],
                vec![],
            ),
        ] {
            assert_eq!(cancelled(failed, &waiting), expected, "{case}");
        }
    }

    #[test]
    fn cancels_one_chosen_with_what_depends_on_it() {
        let mut queue = Queue::default();
        let sent = [
            Change::Sync(SyncOp::Fetch),
            push("main"),
            checkout("other"),
            Change::Commit(CommitOp::Amend),
            push("other"),
            push("main"),
        ];
        for change in sent.clone() {
            queue.push(change);
        }
        let fetching = start(&mut queue).expect("nothing runs");
        let id = |queue: &Queue, index: usize| queue.waiting[index].id;
        let checkout = id(&queue, 1);
        assert_eq!(
            queue.cancel(checkout),
            Some(Cancelled {
                after: "Checkout branch other".into(),
                reason: crate::CancelReason::ByUser,
                changes: sent[2..5].to_vec(),
            })
        );
        assert_eq!(queue.cancel(checkout), None, "no longer there");
        assert_eq!(waiting(&queue), ["Push", "Push"]);
        let last = id(&queue, 1);
        assert_eq!(changes(queue.cancel(last)), sent[5..]);
        assert_eq!(waiting(&queue), ["Push"]);

        assert!(!fetching.stopper.is_stopped());
        assert_eq!(queue.cancel(fetching.sent.id), None);
        assert!(fetching.stopper.is_stopped());
    }

    #[test]
    fn stops_no_commit_that_runs() {
        let mut queue = Queue::default();
        queue.push(Change::Commit(CommitOp::Amend));
        let committing = start(&mut queue).expect("nothing runs");
        assert_eq!(queue.cancel(committing.sent.id), None);
        assert!(!committing.stopper.is_stopped());
    }

    fn stash(op: fn(String) -> StashOp) -> Change {
        Change::Stash {
            op: op("hash".into()),
            accepted: Vec::new(),
        }
    }

    /// A queue where checking out `other` asks something, with a commit and pushes waiting.
    fn asking() -> (Queue, u64) {
        let mut queue = Queue::default();
        queue.push(checkout("other"));
        queue.push(Change::Commit(CommitOp::Amend));
        queue.push(push("main"));
        queue.push(push("other"));
        let running = start(&mut queue).expect("nothing runs");
        let question = queue.hold(&running).expect("some wait");
        queue.finish(&running);
        assert!(start(&mut queue).is_none(), "held");
        assert_eq!(waiting(&queue), ["Amend commit", "Push", "Push"]);
        (queue, question)
    }

    #[test]
    fn starts_an_answer_before_what_waited_for_it() {
        let (mut queue, question) = asking();
        queue.answer(question, checkout("other"));
        assert_eq!(next(&mut queue), Some(checkout("other")));
        assert_eq!(waiting(&queue), ["Amend commit", "Push", "Push"]);
    }

    #[test]
    fn goes_on_without_what_depends_on_a_question_declined() {
        let (mut queue, question) = asking();
        assert_eq!(
            queue.decline(question),
            Some(Cancelled {
                after: "Checkout branch other".into(),
                reason: crate::CancelReason::AfterFailure,
                changes: vec![Change::Commit(CommitOp::Amend), push("other")],
            })
        );
        assert_eq!(queue.decline(question), None, "it is no longer asked");
        assert_eq!(next(&mut queue), Some(push("main")));
    }

    #[test]
    fn holds_nothing_with_nothing_waiting() {
        let mut queue = queue(&[Lane::Local]);
        let running = start(&mut queue).expect("nothing runs");
        assert_eq!(queue.hold(&running), None);
    }

    #[test]
    fn knows_what_is_checked_out_after_a_checkout_that_fails() {
        let mut queue = Queue::default();
        queue.push(push("main"));
        queue.push(checkout("other"));
        let pushing = start(&mut queue).expect("nothing runs");
        let checking_out = start(&mut queue).expect("only a remote one runs");
        assert_eq!(queue.cancel_after(&checking_out), None);
        queue.finish(&checking_out);
        queue.push(fast_forward("other"));
        queue.push(Change::Commit(CommitOp::Amend));
        assert_eq!(
            changes(queue.cancel_after(&pushing)),
            [Change::Commit(CommitOp::Amend)]
        );
    }
}
