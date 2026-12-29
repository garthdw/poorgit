//! What is done, however a key, a menu or a confirmation came to ask for it.

use std::path::PathBuf;

use poorgit_core::{BisectOp, BranchOp, CheckoutOp, PatchOp, RebaseOp, SubmoduleOp, SyncOp};
use poorgit_git::{OperationStep, TodoCommand};

/// What is done the same whether a menu item or a confirmation leads to it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Task {
    /// Commits, once there is something staged to commit.
    Commit(Commit),
    /// Starts a rebase, or takes a step of what is under way.
    Rebase(RebaseOp),
    /// Changes the branches.
    Branch(BranchOp),
    /// Fetches, pulls or pushes.
    Sync(SyncOp),
    Bisect(BisectOp),
    Submodule(SubmoduleOp),
}

impl Task {
    /// What it does, in a word or few.
    pub fn verb(&self) -> &'static str {
        match self {
            Self::Commit(Commit::Amend | Commit::AmendTo(_)) => "amend",
            Self::Commit(_) => "commit",
            Self::Rebase(op) => rebase_verb(op),
            Self::Branch(op) => match op {
                BranchOp::Checkout(op) => match op {
                    CheckoutOp::Checkout(_)
                    | CheckoutOp::CheckoutPrevious
                    | CheckoutOp::CheckoutRemote(_) => "checkout",
                    CheckoutOp::ForceCheckout(_) => "force checkout",
                    CheckoutOp::Create { .. } => "create",
                },
                BranchOp::Rename { .. } => "rename",
                BranchOp::SetUpstream { .. } => "set upstream",
                BranchOp::UnsetUpstream(_) => "unset upstream",
                BranchOp::Delete(_) => "delete",
            },
            Self::Sync(op) => match op {
                SyncOp::Fetch | SyncOp::FetchRemote(_) => "fetch",
                SyncOp::Pull { .. } => "pull",
                SyncOp::Push { lease: Some(_), .. } => "force push",
                SyncOp::Push { .. } | SyncOp::PushTag { .. } => "push",
                SyncOp::DeleteRemoteBranches(_) | SyncOp::DeleteBranches(_) => "delete",
                SyncOp::FastForward(_) => "fast-forward",
            },
            Self::Submodule(op) => match op {
                SubmoduleOp::Add { .. } => "add",
                SubmoduleOp::Init(_) => "initialise",
                SubmoduleOp::Update(_)
                | SubmoduleOp::UpdateAll { .. }
                | SubmoduleOp::SetUrl { .. } => "update",
            },
            Self::Bisect(op) => match op {
                BisectOp::Start { .. } | BisectOp::StartWithTerms(_) => "start",
                BisectOp::Mark { .. } => "mark",
                BisectOp::Skip(_) => "skip",
                BisectOp::Reset => "reset",
            },
        }
    }
}

/// What `op` does, in a word or few.
pub fn rebase_verb(op: &RebaseOp) -> &'static str {
    let edits = |command| match command {
        TodoCommand::Drop => "drop",
        TodoCommand::Squash => "squash",
        TodoCommand::Fixup => "fixup",
        TodoCommand::Edit => "edit",
        TodoCommand::Reword => "reword",
        _ => "rebase",
    };
    match op {
        RebaseOp::Edit { command, .. } => edits(*command),
        RebaseOp::ChangeTodos(changes) => {
            (changes.first()).map_or("rebase", |change| edits(change.command))
        }
        RebaseOp::EditBranch | RebaseOp::Onto(_) => "rebase",
        RebaseOp::Move { .. } | RebaseOp::MoveTodos { .. } | RebaseOp::MoveCommits { .. } => "move",
        RebaseOp::DiscardFromCommit { .. }
        | RebaseOp::Patch {
            op: PatchOp::Remove,
            ..
        } => "discard",
        RebaseOp::Step(_, OperationStep::Skip) => "skip",
        RebaseOp::Step(_, OperationStep::Abort) | RebaseOp::DiscardAndAbort { .. } => "abort",
        RebaseOp::Step(_, OperationStep::Continue)
        | RebaseOp::StageAndContinue { .. }
        | RebaseOp::Patch { .. }
        | RebaseOp::Resume { .. } => "continue",
        RebaseOp::Merge { .. } => "merge",
        RebaseOp::SquashMerge { .. } => "squash merge",
        RebaseOp::CherryPick(_) => "cherry-pick",
        RebaseOp::Revert(_) => "revert",
        RebaseOp::AmendAttribute { .. } | RebaseOp::AmendTo(_) => "amend",
        RebaseOp::Reword { .. } | RebaseOp::RewordInEditor { .. } => "reword",
        RebaseOp::Autosquash(_) => "squash",
        RebaseOp::DeleteUpdateRefs { .. } => "drop",
        RebaseOp::CreateFixup(_) | RebaseOp::CreateAmend { .. } => "commit",
    }
}

/// What the patch options menu does with the custom patch, as lazygit's.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PatchAction {
    Reset,
    /// Applies it to the index and working tree, reversed if `reverse`.
    Apply {
        reverse: bool,
    },
    /// Takes it out of its commit.
    Remove,
    /// Takes it out of its commit into the index.
    IntoIndex,
    /// Takes it out of its commit into a new one after it, or `before` it.
    NewCommit {
        before: bool,
    },
    /// Moves it into the commit of this hash.
    MoveTo(String),
    /// Copies it to the clipboard.
    Copy,
}

/// A way of committing the staged changes. Commits of the commits panel are by hash, as a refresh
/// can move them while a popup asks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Commit {
    /// With a message typed into the commit message popup, skipping the hooks whatever the
    /// summary says if `skip_hooks`.
    Message { skip_hooks: bool },
    /// Into the last commit, keeping its message.
    Amend,
    /// With a message written in git's editor.
    InEditor,
    /// Into the commit of this hash, as lazygit's amend-to.
    AmendTo(String),
    /// As a `fixup!` of the commit of this hash.
    Fixup(String),
    /// As an `amend!` of the commit of this hash, with a new message for it.
    AmendOf(String),
}

/// What a commit's message is opened for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MessageFor {
    Reword,
    /// An `amend!` commit, taking the index's changes along if `with_changes`.
    Amend {
        with_changes: bool,
    },
}

/// What to leave the repository for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Leaving {
    Quit(EndIn),
    Open(Opening),
}

/// The directory for the shell that poorgit was started from to go to once it quits, if it asked
/// to be told with `POORGIT_NEW_DIR_FILE`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EndIn {
    OpenRepository,
    /// Where the shell is already.
    StartingDirectory,
}

/// A repository to open in place of this one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Opening {
    pub path: PathBuf,
    pub going: Going,
    pub open_on: Option<OpenOn>,
}

/// Which way a repository opened in place of another is from it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Going {
    /// Into its submodule, keeping it to return to.
    Into,
    /// Back to the one it was entered from.
    Back,
    /// To another worktree.
    Across,
    /// To a repository that has nothing to do with it, from which none is returned to.
    Elsewhere,
}

/// The tab a repository switched to opens on, as lazygit's switch names the context to focus;
/// without one, it opens as at startup.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OpenOn {
    Worktrees,
    LocalBranches,
}
