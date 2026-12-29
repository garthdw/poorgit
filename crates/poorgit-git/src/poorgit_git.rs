/// Paths are bytes, as git has them, so a path that isn't UTF-8 can still be staged.
pub use gix::bstr;

mod bisect;
mod branches;
mod command;
pub mod command_log;
mod commit_files;
mod commit_moves;
mod commits;
mod conflict_picker;
mod conflicts;
mod diffs;
mod discard;
mod fixup_base;
mod generated;
mod git_program;
mod history;
mod lock_errors;
mod losses;
mod merge;
mod operation;
mod patches;
mod paths;
mod rebase;
mod recent_repositories;
mod refs;
mod remotes;
mod repo;
mod reset;
mod sequencer;
mod since;
mod staging;
mod stash;
mod status;
mod submodules;
mod sync;
mod tags;
#[cfg(any(test, feature = "test-support"))]
pub mod test_support;
pub mod undo;
mod watch;
mod worktrees;

pub use bisect::{Bisect, BisectMark, BisectState, BisectTerms, FoundCommit, RepoBisect};
pub use branches::{
    Branch, ChangesInTheWay, MainComparison, RepoBranches, Upstream, UpstreamStatus, WouldLose,
    stack_branch_heads, update_ref_branches,
};
pub use command::{Commands, DiffOptions, DiffSide, GitCommand, IndexCopy, OrderFile, ToolDiff};
pub use commit_files::RepoCommitFiles;
pub use commit_moves::{Destination, MoveTo, move_commits_to_args, refs_at};
pub use commits::{AuthorChange, RepoCommits, body_with_co_author};
pub use conflict_picker::{ConflictPicker, Pick};
pub use conflicts::{
    Conflict, MARKER_SIZE, MergeStrategy, RepoConflicts, Resolution, find_conflicts,
    has_conflict_markers,
};
pub use diffs::RepoDiffs;
pub use discard::{DiscardLoss, DiscardPlan, Discards, RepoDiscard, loses_more};
pub use fixup_base::FixupBase;
pub use git_program::GitProgram;
pub use history::{
    Commit, CommitChanges, CommitStatus, LineCounts, LogFilter, LogOptions, ReflogEntry,
    RepoHistory, TodoAction, amended_versions,
};
pub use lock_errors::LockRecovery;
pub use losses::RepoLosses;
pub use merge::{FastForwardPreference, MergeVariant, RepoMerge};
pub use operation::{Operation, OperationStep, Ran, RepoOperation, Stop, stopped_for_conflicts};
pub use patches::{PatchOp, PatchStep, PatchText, RebaseStop, RepoPatches};
pub use rebase::{
    EDIT_TODO_ARG, RebaseOnto, RepoRebase, TodoChange, TodoCommand, TodoEdit, TodoTarget,
    edit_todo_file,
};
pub use recent_repositories::{RecentRepository, recent_repositories};
pub use refs::{Refs, short_ref_name};
pub use remotes::{Remote, RemoteBranch, RepoRemotes};
pub use repo::{Head, Repo, short_hash};
pub use reset::{RepoReset, Reset, ResetMode, ResetPlan};
pub use sequencer::RepeatedTodo;
pub use since::CommitSubject;
pub use staging::{IgnoreIn, ignore_refusal};
pub use stash::{RepoStash, StashKind};
pub use status::{File, RepoWorkingTree};
pub use submodules::{RepoSubmodules, Submodule};
pub use sync::{
    Credential, Diverged, FastForward, NewUpstream, Push, PushTarget, Reconcile, RemoteTip,
    RepoSync, Stopper, Unpushed,
};
pub use tags::{RepoTags, Tag};
pub use undo::RepoUndo;
pub use watch::Watch;
pub use worktrees::{RepoWorktrees, Worktree};

#[cfg(test)]
mod tests;
