//! Why something can't be done to a commit or a branch, for a frontend to leave it out or to say.
//!
//! These only look at what a `Snapshot` has, so that they can be asked for every frame drawn.

use std::ops::RangeInclusive;

use poorgit_git::{
    Branch, Commit, CommitStatus, Operation, TodoChange, TodoCommand, TodoTarget, UpstreamStatus,
};

use crate::commit_moves::Destination;
use crate::rebase::RebaseOp;

const ALREADY_REBASING: &str = "Can't perform this action during a rebase";
const CANNOT_REBASE_NOW: &str = "Cannot rebase while rebasing or merging";
const MUST_SELECT_TODOS: &str =
    "When rebasing, this action only works on a selection of TODO commits.";
const NOT_A_BRANCH: &str = "Selected item is not a branch";
pub const NO_BRANCH_CHECKED_OUT: &str = "No branch is checked out";
pub(crate) const NO_COMMITS_YET: &str = "The checked-out branch has no commits yet";
/// Why changes can't be taken out of a commit that isn't one of `HEAD`'s.
const NOT_LOCAL: &str = "Changes can only be discarded from local commits";
const CANNOT_MOVE_FURTHER: &str = "Cannot move any further";

/// Why another branch's commit can't be changed, which only the whole graph lists.
const NOT_CHECKED_OUT: &str = "This commit isn't on the checked-out branch";

/// The commits of `HEAD` that a panel lists, and what is under way. Those acted on are by their
/// places in the list.
#[derive(Debug, Clone, Copy)]
pub struct CommitRules<'snapshot> {
    commits: &'snapshot [Commit],
    /// All of them, as a `Snapshot` has them, where a filter leaves only some listed.
    all: &'snapshot [Commit],
    operation: Option<Operation>,
}

impl<'snapshot> CommitRules<'snapshot> {
    pub fn new(commits: &'snapshot [Commit], operation: Option<Operation>) -> Self {
        Self {
            commits,
            all: commits,
            operation,
        }
    }

    /// Those of a list that a filter leaves only some of `all` in.
    pub fn filtered_from(self, all: &'snapshot [Commit]) -> Self {
        Self { all, ..self }
    }

    /// The commit that `HEAD` is at: the first of its own that isn't a todo.
    pub fn head(&self) -> Option<&'snapshot Commit> {
        (self.all.iter()).find(|commit| !commit.is_todo() && !commit.off_head)
    }

    fn is_head(&self, commit: &Commit) -> bool {
        !commit.is_todo() && self.head().is_some_and(|head| head.hash == commit.hash)
    }

    /// Whether the checked-out branch has commits of its own, for a rebase to start from the first.
    fn has_own_commits(&self) -> bool {
        let mut own = self.all.iter().filter(|commit| !commit.off_head);
        own.position(is_off_branch).is_some_and(|index| index > 0)
    }

    fn selected(&self, range: &RangeInclusive<usize>) -> &'snapshot [Commit] {
        self.commits.get(range.clone()).unwrap_or_default()
    }

    /// Why the commits at `range` can't be changed, if any is another branch's.
    fn not_checked_out(&self, range: &RangeInclusive<usize>) -> Option<&'static str> {
        let mut selected = self.selected(range).iter();
        (selected.any(|commit| commit.off_head)).then_some(NOT_CHECKED_OUT)
    }

    /// Why no rebase can start.
    pub fn rebase(&self) -> Option<&'static str> {
        self.operation.map(|_| ALREADY_REBASING)
    }

    /// Why no rebase can start from the first of the checked-out branch's own commits.
    pub fn rebase_branch(&self) -> Option<&'static str> {
        self.needs_own_commits(
            "Cannot start interactive rebase: the HEAD commit is a merge commit or is present on \
             the main branch, so there is no appropriate base commit to start the rebase from.",
        )
    }

    /// Why the `fixup!` commits of the checked-out branch can't be melded into theirs.
    pub fn squash_branch(&self) -> Option<&'static str> {
        self.needs_own_commits(
            "Cannot squash commits in current branch: the HEAD commit is a merge commit or is \
             present on the main branch.",
        )
    }

    /// Why no rebase can start from the checked-out branch's own commits, `without` any.
    fn needs_own_commits(&self, without: &'static str) -> Option<&'static str> {
        self.rebase()
            .or_else(|| (!self.has_own_commits()).then_some(without))
    }

    /// Why the last change can't be undone, or with `redo`, the last undone be done again.
    pub fn undo(&self, redo: bool) -> Option<&'static str> {
        self.operation.map(|_| match redo {
            true => "Can't redo while rebasing",
            false => "Can't undo while rebasing",
        })
    }

    /// Whether any of the commits at `range` is a todo without a commit, such as an update-ref.
    fn has_no_commit(&self, range: &RangeInclusive<usize>) -> bool {
        let mut selected = self.selected(range).iter();
        selected.any(|commit| commit.hash.is_empty())
    }

    /// Why the commits at `range` can't be copied to cherry-pick.
    pub fn copy(&self, range: &RangeInclusive<usize>) -> Option<&'static str> {
        self.has_no_commit(range)
            .then_some("Cannot cherry-pick this kind of todo item")
    }

    /// Why the commits at `range` can't be reverted.
    pub fn revert(&self, range: &RangeInclusive<usize>) -> Option<&'static str> {
        self.has_no_commit(range)
            .then_some("Can't revert an update-ref or exec todo")
    }

    /// Why the branch can't be reset to the commit at `index`.
    pub fn reset_to(&self, index: usize) -> Option<&'static str> {
        (self.commits.get(index))
            .is_none_or(|commit| commit.hash.is_empty())
            .then_some("Cannot reset to this kind of todo item")
    }

    /// Why the commit at `index` can't be checked out, or a branch made of it.
    pub fn check_out(&self, index: usize) -> Option<&'static str> {
        self.has_no_commit(&(index..=index))
            .then_some("This kind of todo item has no commit to check out")
    }

    /// Why the commit at `index` can't be the base that a rebase onto a branch leaves behind.
    pub fn mark_base(&self, index: usize) -> Option<&'static str> {
        (self.commits.get(index)?.is_todo())
            .then_some("Cannot rebase from a todo: select a commit below them")
            .or_else(|| self.not_checked_out(&(index..=index)))
    }

    /// Why the message that the todo at `index` leaves can't be chosen, which only a fixup's can.
    pub fn set_fixup_message(&self, index: usize) -> Option<&'static str> {
        let commit = self.commits.get(index)?;
        if self.operation.is_none() {
            return Some("This action only works during an interactive rebase");
        }
        let action = commit.action.as_ref();
        action
            .is_none_or(|todo| todo.command != TodoCommand::Fixup)
            .then_some("This action only works on fixup commits")
    }

    /// Why the commits at `range` can't be given `command`, as lazygit's `midRebaseCommandEnabled`,
    /// `canSquashOrFixup` and `canDropCommits`.
    pub fn edit(
        &self,
        range: &RangeInclusive<usize>,
        command: TodoCommand,
    ) -> Option<&'static str> {
        let commits = self.selected(range);
        if let Some(refused) = self.not_checked_out(range) {
            return Some(refused);
        }
        if self.operation.is_some() {
            return self.todos().or_else(|| {
                commits
                    .iter()
                    .filter(|commit| command != TodoCommand::Drop || !commit.is_update_ref())
                    .find_map(|commit| self.todo(commit, false))
            });
        }
        let has_merge = commits.iter().any(Commit::is_merge);
        match command {
            TodoCommand::Squash | TodoCommand::Fixup if range.end() + 1 >= self.commits.len() => {
                Some("There's no commit below to squash into")
            }
            TodoCommand::Squash | TodoCommand::Fixup if has_merge => {
                Some("Cannot squash or fixup a merge commit")
            }
            TodoCommand::Drop if commits.len() > 1 && has_merge => {
                Some("Dropping a merge commit requires a single selected item")
            }
            _ => None,
        }
    }

    /// What gives the commits at `range` their `command` and `flag`, or why nothing can: a rebase,
    /// or while one is under way, a change to their todos.
    pub fn edit_op(
        &self,
        range: &RangeInclusive<usize>,
        command: TodoCommand,
        flag: &str,
    ) -> Result<RebaseOp, &'static str> {
        if let Some(refused) = self.edit(range, command) {
            return Err(refused);
        }
        let commits = self.selected(range);
        if self.operation.is_none() {
            return Ok(RebaseOp::Edit {
                hashes: hashes(commits),
                command,
                flag: flag.to_owned(),
            });
        }
        // As lazygit, update-refs are dropped through git, which then forgets the branches.
        let (update_refs, todos): (Vec<&Commit>, Vec<&Commit>) = commits
            .iter()
            .partition(|commit| command == TodoCommand::Drop && commit.is_update_ref());
        let changes = todos
            .iter()
            .filter(|commit| !commit.is_merge())
            .map(|commit| TodoChange {
                hash: commit.hash.clone(),
                command,
                flag: flag.to_owned(),
            })
            .collect();
        Ok(if update_refs.is_empty() {
            RebaseOp::ChangeTodos(changes)
        } else {
            RebaseOp::DeleteUpdateRefs {
                references: update_refs
                    .iter()
                    .map(|commit| commit.subject.clone())
                    .collect(),
                changes,
            }
        })
    }

    /// Why the todos can't be changed at all, as lazygit's `todosNotEditableReason`: git can't
    /// change a cherry-pick's, revert's or `git am`'s.
    fn todos(&self) -> Option<&'static str> {
        match self.operation? {
            Operation::CherryPick | Operation::Revert => {
                Some("This action is not allowed while cherry-picking or reverting")
            }
            Operation::ApplyPatches => Some("This action is not allowed while applying patches"),
            Operation::Rebase | Operation::Merge | Operation::SquashMerge => None,
        }
    }

    /// Why `commit`'s todo can't be changed, or with `moving`, moved, mid-rebase, as lazygit's
    /// `midRebaseCommandEnabled` and `midRebaseMoveCommandEnabled`.
    fn todo(&self, commit: &Commit, moving: bool) -> Option<&'static str> {
        self.todos().or(match &commit.action {
            Some(_) if commit.status == CommitStatus::Conflicted => Some(MUST_SELECT_TODOS),
            Some(todo)
                if todo.command.is_changeable()
                    || (moving && todo.command == TodoCommand::UpdateRef) =>
            {
                None
            }
            Some(_) => Some("Changing this kind of rebase todo entry is not allowed"),
            None => Some(MUST_SELECT_TODOS),
        })
    }

    /// Why the commits at `range`, or mid-rebase their todos, can't be moved anywhere.
    pub fn move_commits(&self, range: &RangeInclusive<usize>) -> Option<&'static str> {
        let commits = self.selected(range);
        self.not_checked_out(range).or_else(|| {
            if self.operation.is_some() {
                commits.iter().find_map(|commit| self.todo(commit, true))
            } else {
                (commits.iter().any(Commit::is_merge)).then_some("Cannot move a merge commit")
            }
        })
    }

    /// Why the commits at `range` can't be moved past the one below them, if `down`, or above.
    pub fn move_past(&self, range: &RangeInclusive<usize>, down: bool) -> Option<&'static str> {
        let neighbour = if down {
            Some(range.end() + 1)
        } else {
            range.start().checked_sub(1)
        };
        let Some(next) = neighbour.and_then(|neighbour| self.commits.get(neighbour)) else {
            return Some(CANNOT_MOVE_FURTHER);
        };
        self.move_commits(range).or_else(|| {
            if next.off_head {
                return Some(
                    "Cannot move past another branch's commit: hide the whole graph first",
                );
            }
            (self.operation.is_some() && !is_movable_todo(next)).then_some(CANNOT_MOVE_FURTHER)
        })
    }

    /// What moves the commits at `range` to `destination`, among the branches of the `stack`, as
    /// lazygit's `MoveCommitsTo`, or why nothing can: a rebase, or while one is under way, a move
    /// of their todos.
    pub fn move_op(
        &self,
        range: &RangeInclusive<usize>,
        destination: Destination,
        stack: &[Vec<String>],
    ) -> Result<RebaseOp, &'static str> {
        if let Some(refused) = self.move_commits(range) {
            return Err(refused);
        }
        let commits = self.selected(range);
        let by = destination.offset(*range.start(), *range.end());
        if self.operation.is_some() {
            let targets = commits.iter().map(|commit| {
                if commit.is_update_ref() {
                    TodoTarget::UpdateRef(commit.subject.clone())
                } else {
                    TodoTarget::Commit(commit.hash.clone())
                }
            });
            return Ok(RebaseOp::MoveTodos {
                targets: targets.collect(),
                by,
            });
        }
        Ok(RebaseOp::Move {
            hashes: hashes(commits),
            to: (destination.named(self.commits, stack)).ok_or(CANNOT_MOVE_FURTHER)?,
            down: destination.index > *range.end(),
            by,
        })
    }

    /// Why the commit at `index` can't be reworded.
    pub fn reword(&self, index: usize) -> Option<&'static str> {
        if self.commits.get(index)?.is_todo() {
            return Some(
                "Rewording commits while interactively rebasing is not currently supported",
            );
        }
        self.amend(index)
    }

    /// Why what is staged can't be amended into the commit at `index`.
    pub fn amend(&self, index: usize) -> Option<&'static str> {
        let commit = self.commits.get(index)?;
        self.not_checked_out(&(index..=index))
            .or_else(|| self.rebase().filter(|_| !self.is_head(commit)))
    }

    /// Why the author of the commits at `range` can't be changed.
    pub fn amend_attribute(&self, range: &RangeInclusive<usize>) -> Option<&'static str> {
        let commits = self.selected(range);
        if let [commit] = commits
            && self.is_head(commit)
        {
            return None;
        }
        (self.not_checked_out(range))
            .or_else(|| self.rebase())
            .or_else(|| {
                (commits.iter().any(Commit::is_merge))
                    .then_some("Cannot amend the attributes of a merge commit")
            })
    }

    /// The list that has all the commits of `hashes`, and their places in it: of them all, unless
    /// one is too old to be among those read.
    fn places<const N: usize>(
        &self,
        hashes: [&str; N],
    ) -> Option<(&'snapshot [Commit], [usize; N])> {
        [self.all, self.commits].into_iter().find_map(|list| {
            let mut places = [0; N];
            for (place, hash) in places.iter_mut().zip(hashes) {
                *place = (list.iter()).position(|it| it.hash == hash && !it.off_head)?;
            }
            Some((list, places))
        })
    }

    /// Why changes can't be taken out of commit `hash`, to discard them or, as a custom patch, to
    /// put them elsewhere. `can_rebase` is as `CustomPatch` has it.
    pub fn take_from(&self, hash: &str, can_rebase: bool) -> Option<&'static str> {
        if !can_rebase || self.places([hash]).is_none() {
            return Some(NOT_LOCAL);
        }
        self.operation.map(|_| {
            "You cannot build a patch or run patch commands while in a merging or rebasing state"
        })
    }

    /// Why a custom patch of commit `hash` can't go into a new commit before it.
    pub fn split_patch_before(&self, hash: &str) -> Option<&'static str> {
        let (list, [place]) = self.places([hash])?;
        (list.get(place)?.is_merge()).then_some("Not supported for a patch from a merge commit")
    }

    /// Why a custom patch of commit `from` can't be moved into commit `to`.
    pub fn move_patch(&self, from: &str, to: &str) -> Option<&'static str> {
        let (list, [from, to]) = self.places([from, to])?;
        (to > from && list.get(to)?.is_merge()).then_some("Cannot move a patch to a merge commit")
    }
}

fn hashes(commits: &[Commit]) -> Vec<String> {
    commits.iter().map(|commit| commit.hash.clone()).collect()
}

/// Whether other todos can be moved past this one.
pub fn is_movable_todo(commit: &Commit) -> bool {
    commit.is_todo() && commit.status != CommitStatus::Conflicted
}

/// Whether `commit` isn't the checked-out branch's own: it is a merge, or on a main branch.
pub(crate) fn is_off_branch(commit: &Commit) -> bool {
    commit.is_merge() || commit.status == CommitStatus::Merged
}

/// Why `branch` can't be renamed, deleted, reset to or given an upstream: it isn't a ref.
pub fn branch_refusal(branch: &Branch) -> Option<&'static str> {
    (!branch.is_real()).then_some(NOT_A_BRANCH)
}

/// Why the checked-out branch can't be rebased onto `branch`, with `operation` under way.
pub fn rebase_onto_refusal(
    operation: Option<Operation>,
    branch: Option<&Branch>,
) -> Option<&'static str> {
    if operation.is_some() {
        return Some(CANNOT_REBASE_NOW);
    }
    (branch?.revision().is_none()).then_some(NOT_A_BRANCH)
}

/// Why `branch` can't be merged into the checked-out one.
pub fn merge_refusal(branch: &Branch) -> Option<&'static str> {
    branch
        .head
        .then_some("You cannot merge a branch into itself")
}

/// The branch checked out, if one is.
pub fn checked_out(branches: &[Branch]) -> Option<&Branch> {
    branches
        .iter()
        .find(|branch| branch.head && !branch.detached)
}

/// Why the branch checked out, if one is, can't be given an upstream.
pub fn set_upstream_refusal(checked_out: Option<&Branch>) -> Option<&'static str> {
    match checked_out {
        None => Some(NO_BRANCH_CHECKED_OUT),
        Some(branch) => (!branch.is_real()).then_some(NO_COMMITS_YET),
    }
}

/// Why the branch checked out, if one is, can't be reset to its upstream.
pub fn reset_to_upstream_refusal(checked_out: Option<&Branch>) -> Option<&'static str> {
    let upstream = checked_out.and_then(|branch| branch.upstream.as_ref());
    upstream
        .is_none_or(|upstream| !upstream.is_stored())
        .then_some("The checked-out branch has no upstream (or the upstream is not stored locally)")
}

/// Why the commits that the branch checked out, if one is, has yet to push can't be moved to a new
/// branch, as lazygit's `CanMoveCommitsToNewBranch`.
pub fn move_commits_refusal(checked_out: Option<&Branch>) -> Option<&'static str> {
    let Some(branch) = checked_out else {
        return Some("Cannot move commits from a detached head");
    };
    match branch.upstream.as_ref().map(|upstream| upstream.status) {
        Some(UpstreamStatus::Tracking { behind: 1.., .. }) => {
            Some("Cannot move commits from a branch that is behind its upstream branch")
        }
        Some(UpstreamStatus::Tracking { ahead: 0, .. }) => {
            Some("There are no unpushed commits to move to a new branch")
        }
        Some(UpstreamStatus::Tracking { .. }) => None,
        None | Some(UpstreamStatus::Gone | UpstreamStatus::NotStored) => {
            Some("Cannot move commits from a branch that has no upstream branch")
        }
    }
}

/// Why `branch` can't be brought to its upstream, as its upstream status says.
pub fn fast_forward_refusal(branch: &Branch) -> Option<&'static str> {
    let Some(upstream) = &branch.upstream else {
        return Some("Cannot fast-forward a branch with no upstream");
    };
    match upstream.status {
        _ if upstream.is_local() => Some("Cannot fast-forward a branch tracking a local branch"),
        UpstreamStatus::Gone | UpstreamStatus::NotStored => {
            Some("Cannot fast-forward a branch whose remote is not registered locally")
        }
        // One that has diverged may yet be reset to its upstream.
        UpstreamStatus::Tracking { ahead, behind: 0 } if ahead > 0 => {
            Some("Cannot fast-forward a branch with commits to push")
        }
        UpstreamStatus::Tracking { .. } => None,
    }
}

#[cfg(test)]
mod tests {
    use poorgit_git::test_support::{blank_branch, blank_commit as commit};
    use poorgit_git::{TodoAction, Upstream};
    use pretty_assertions::assert_eq;

    use super::*;
    use crate::commit_moves::MoveTo;

    fn todo(hash: &str, command: TodoCommand) -> Commit {
        Commit {
            status: CommitStatus::Rebasing,
            action: Some(TodoAction {
                command,
                flag: String::new(),
            }),
            ..commit(hash, &[])
        }
    }

    #[test]
    fn sets_the_upstream_of_a_checked_out_branch_with_commits() {
        let main = Branch {
            head: true,
            ..blank_branch("main", "a")
        };
        let detached = Branch {
            detached: true,
            ..main.clone()
        };
        let unborn = Branch {
            hash: String::new(),
            ..main.clone()
        };
        let refusal = |branch: &Branch| {
            let branches = [blank_branch("topic", "b"), branch.clone()];
            set_upstream_refusal(checked_out(&branches))
        };
        assert_eq!(refusal(&main), None);
        assert_eq!(refusal(&detached), Some(NO_BRANCH_CHECKED_OUT));
        assert_eq!(refusal(&unborn), Some(NO_COMMITS_YET));
    }

    #[test]
    fn knows_the_branch_behind_a_filtered_list() {
        let all = [
            commit("head", &["merge"]),
            commit("merge", &["old", "other"]),
            commit("old", &["older"]),
        ];
        let listed = [all[1].clone(), all[2].clone(), commit("older", &[])];
        let rules = CommitRules::new(&listed, None).filtered_from(&all);
        assert_eq!(rules.head().map(|head| head.hash.as_str()), Some("head"));
        assert!(rules.amend_attribute(&(0..=0)).is_some(), "not HEAD");
        assert_eq!(rules.rebase_branch(), None);
        assert_eq!(rules.take_from("head", true), None, "hidden");
        assert_eq!(rules.take_from("older", true), None, "not read yet");
        assert!(rules.move_patch("head", "merge").is_some());
        assert_eq!(rules.move_patch("old", "merge"), None);
    }

    #[test]
    fn says_which_commits_cant_be_rebased() {
        let commits = [
            commit("top", &["merge"]),
            commit("merge", &["root", "other"]),
            commit("root", &[]),
        ];
        let rules = CommitRules::new(&commits, None);
        let squash = |range| rules.edit(&range, TodoCommand::Squash);
        assert_eq!(squash(0..=0), None);
        assert_eq!(squash(0..=1), Some("Cannot squash or fixup a merge commit"));
        let below_root = Some("There's no commit below to squash into");
        assert_eq!(squash(2..=2), below_root);
        let drop = |range| rules.edit(&range, TodoCommand::Drop);
        assert_eq!(drop(1..=1), None, "a merge alone");
        assert!(drop(0..=1).is_some());

        assert_eq!(rules.move_past(&(0..=0), true), None);
        assert_eq!(rules.move_past(&(0..=0), false), Some(CANNOT_MOVE_FURTHER));
        assert_eq!(rules.move_past(&(2..=2), true), Some(CANNOT_MOVE_FURTHER));
        assert!(rules.move_commits(&(0..=1)).is_some(), "with a merge");
        assert!(rules.amend_attribute(&(0..=1)).is_some());
        assert_eq!(rules.amend_attribute(&(0..=0)), None);
        assert_eq!(rules.take_from("root", true), None);
        assert_eq!(rules.take_from("root", false), Some(NOT_LOCAL));
        assert_eq!(rules.take_from("gone", true), Some(NOT_LOCAL));
        assert!(rules.split_patch_before("merge").is_some());
        assert_eq!(rules.split_patch_before("top"), None);
        assert!(rules.move_patch("top", "merge").is_some());
        assert_eq!(rules.move_patch("root", "merge"), None, "up into a merge");
        assert_eq!(rules.move_patch("top", "root"), None);
        assert_eq!(rules.rebase_branch(), None);
        assert_eq!(rules.squash_branch(), None);
        let from_merge = CommitRules::new(&commits[1..], None);
        assert!(from_merge.rebase_branch().is_some());
        assert!(from_merge.squash_branch().is_some());
    }

    #[test]
    fn changes_no_commit_of_another_branch_in_the_whole_graph() {
        let other = Commit {
            off_head: true,
            ..commit("other", &["base"])
        };
        let commits = [
            other.clone(),
            commit("head", &["own"]),
            commit("own", &["base"]),
            other,
            Commit {
                status: CommitStatus::Merged,
                ..commit("base", &[])
            },
        ];
        let rules = CommitRules::new(&commits, None);
        assert_eq!(rules.head().map(|head| head.hash.as_str()), Some("head"));
        assert_eq!(rules.rebase_branch(), None);
        let refused = Some(NOT_CHECKED_OUT);
        assert_eq!(rules.edit(&(0..=1), TodoCommand::Drop), refused);
        assert_eq!(rules.edit(&(1..=2), TodoCommand::Drop), None);
        assert_eq!(rules.move_commits(&(3..=3)), refused);
        assert!(rules.move_past(&(2..=2), true).is_some());
        assert_eq!(rules.move_past(&(2..=2), false), None);
        assert_eq!(rules.reword(0), refused);
        assert_eq!(rules.amend(0), refused);
        assert_eq!(rules.amend_attribute(&(0..=0)), refused);
        assert_eq!(rules.mark_base(0), refused);
        assert_eq!(rules.take_from("other", true), Some(NOT_LOCAL));
        // These take a commit from anywhere.
        assert_eq!(rules.copy(&(0..=0)), None);
        assert_eq!(rules.revert(&(0..=0)), None);
        assert_eq!(rules.reset_to(0), None);
    }

    #[test]
    fn says_which_todos_have_no_commit_to_act_on() {
        let commits = [
            todo("", TodoCommand::UpdateRef),
            todo("fixup", TodoCommand::Fixup),
            commit("top", &["root"]),
        ];
        let rules = CommitRules::new(&commits, Some(Operation::Rebase));
        assert!(rules.copy(&(0..=1)).is_some());
        assert_eq!(rules.copy(&(1..=2)), None);
        assert!(rules.revert(&(0..=0)).is_some());
        assert_eq!(rules.revert(&(2..=2)), None);
        assert!(rules.reset_to(0).is_some());
        assert_eq!(rules.reset_to(1), None);
        assert!(rules.check_out(0).is_some());
        assert_eq!(rules.check_out(1), None);
        assert!(rules.mark_base(1).is_some());
        assert_eq!(rules.mark_base(2), None);
        assert_eq!(rules.set_fixup_message(1), None);
        assert!(rules.set_fixup_message(2).is_some());
        assert_eq!(rules.undo(false), Some("Can't undo while rebasing"));

        let at_rest = CommitRules {
            operation: None,
            ..rules
        };
        assert!(at_rest.set_fixup_message(1).is_some());
        assert_eq!(at_rest.undo(true), None);
    }

    #[test]
    fn says_what_cant_be_done_while_rebasing() {
        let commits = [
            todo("branch", TodoCommand::UpdateRef),
            todo("pick", TodoCommand::Pick),
            Commit {
                status: CommitStatus::Conflicted,
                ..todo("stopped", TodoCommand::Pick)
            },
            commit("head", &["below"]),
            commit("below", &[]),
        ];
        let during = |operation| CommitRules::new(&commits, Some(operation));
        let rules = during(Operation::Rebase);
        let drop = |range| rules.edit(&range, TodoCommand::Drop);
        assert_eq!(drop(0..=1), None);
        assert!(rules.edit(&(0..=0), TodoCommand::Edit).is_some());
        assert_eq!(drop(2..=2), Some(MUST_SELECT_TODOS), "stopped at");
        assert_eq!(drop(3..=3), Some(MUST_SELECT_TODOS), "made already");
        let reverting = during(Operation::Revert).edit(&(1..=1), TodoCommand::Drop);
        assert!(reverting.is_some_and(|refused| refused.contains("reverting")));

        assert_eq!(rules.move_past(&(0..=0), true), None);
        assert_eq!(rules.move_past(&(1..=1), true), Some(CANNOT_MOVE_FURTHER));

        // Only `HEAD` can be changed in place.
        assert_eq!(rules.head().map(|head| head.hash.as_str()), Some("head"));
        assert_eq!(rules.reword(3), None);
        assert_eq!(rules.reword(4), Some(ALREADY_REBASING));
        assert!(rules.reword(1).is_some());
        assert_eq!(rules.amend(4), Some(ALREADY_REBASING));
        assert_eq!(rules.amend_attribute(&(3..=3)), None);
        assert_eq!(rules.amend_attribute(&(3..=4)), Some(ALREADY_REBASING));
        assert!(rules.take_from("head", true).is_some());
    }

    #[test]
    fn gives_the_op_for_whether_a_rebase_is_under_way() {
        let place = |index| Destination {
            index,
            refs_above: 0,
        };
        let commits = [commit("top", &["below"]), commit("below", &[])];
        let rules = CommitRules::new(&commits, None);
        assert_eq!(
            rules.edit_op(&(0..=0), TodoCommand::Fixup, "-C"),
            Ok(RebaseOp::Edit {
                hashes: vec!["top".into()],
                command: TodoCommand::Fixup,
                flag: "-C".into(),
            })
        );
        assert!(rules.edit_op(&(1..=1), TodoCommand::Fixup, "").is_err());
        assert_eq!(
            rules.move_op(&(0..=0), place(2), &[]),
            Ok(RebaseOp::Move {
                hashes: vec!["top".into()],
                to: MoveTo::Below("below".into()),
                down: true,
                by: 1,
            })
        );

        let todos = [
            Commit {
                subject: "refs/heads/lower".into(),
                ..todo("", TodoCommand::UpdateRef)
            },
            todo("pick", TodoCommand::Pick),
            todo("other", TodoCommand::Pick),
            commit("made", &[]),
        ];
        let rules = CommitRules::new(&todos, Some(Operation::Rebase));
        let dropped = vec![TodoChange::new("pick", TodoCommand::Drop)];
        assert_eq!(
            rules.edit_op(&(1..=1), TodoCommand::Drop, ""),
            Ok(RebaseOp::ChangeTodos(dropped.clone()))
        );
        assert_eq!(
            rules.edit_op(&(0..=1), TodoCommand::Drop, ""),
            Ok(RebaseOp::DeleteUpdateRefs {
                references: vec!["refs/heads/lower".into()],
                changes: dropped,
            })
        );
        assert_eq!(
            rules.move_op(&(0..=1), place(3), &[]),
            Ok(RebaseOp::MoveTodos {
                targets: vec![
                    TodoTarget::UpdateRef("refs/heads/lower".into()),
                    TodoTarget::Commit("pick".into()),
                ],
                by: 1,
            })
        );
        assert!(rules.move_op(&(3..=3), place(0), &[]).is_err());
    }

    #[test]
    fn says_what_cant_be_done_to_a_branch() {
        let branch = |hash: &str, status: Option<UpstreamStatus>| Branch {
            name: "topic".into(),
            hash: hash.into(),
            head: false,
            detached: false,
            timestamp: 0,
            upstream: status.map(|status| Upstream {
                reference: "refs/remotes/origin/topic".into(),
                remote: "origin".into(),
                branch: "topic".into(),
                status,
                push_replaces: None,
            }),
        };
        let unborn = branch("", None);
        assert_eq!(branch_refusal(&unborn), Some(NOT_A_BRANCH));
        assert_eq!(rebase_onto_refusal(None, Some(&unborn)), Some(NOT_A_BRANCH));
        let topic = branch("a", None);
        assert_eq!(branch_refusal(&topic), None);
        assert_eq!(rebase_onto_refusal(None, Some(&topic)), None);
        assert!(rebase_onto_refusal(Some(Operation::Merge), Some(&topic)).is_some());
        assert_eq!(merge_refusal(&topic), None);
        assert!(
            merge_refusal(&Branch {
                head: true,
                ..topic
            })
            .is_some()
        );

        for (status, can_fast_forward, can_reset, can_move) in [
            (None, false, false, false),
            (Some(UpstreamStatus::Gone), false, false, false),
            (Some(UpstreamStatus::NotStored), false, false, false),
            (
                Some(UpstreamStatus::Tracking {
                    ahead: 0,
                    behind: 1,
                }),
                true,
                true,
                false,
            ),
            (
                Some(UpstreamStatus::Tracking {
                    ahead: 1,
                    behind: 0,
                }),
                false,
                true,
                true,
            ),
            (
                Some(UpstreamStatus::Tracking {
                    ahead: 1,
                    behind: 1,
                }),
                true,
                true,
                false,
            ),
        ] {
            let branch = branch("a", status);
            let refused = fast_forward_refusal(&branch);
            assert_eq!(refused.is_none(), can_fast_forward, "{branch:?}");
            let refused = reset_to_upstream_refusal(Some(&branch));
            assert_eq!(refused.is_none(), can_reset, "{branch:?}");
            let refused = move_commits_refusal(Some(&branch));
            assert_eq!(refused.is_none(), can_move, "{branch:?}");
        }
        assert!(move_commits_refusal(None).is_some());
        assert!(reset_to_upstream_refusal(None).is_some());
    }
}
