//! What is done, however a key, a menu or a confirmation came to ask for it.

use poorgit_core::{BranchOp, RebaseOp, SyncOp};

use crate::app::Opening;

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
    Quit,
    Open(Opening),
}
