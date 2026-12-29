//! What each change is called where several are listed, as `Change::action` alone doesn't tell two
//! pushes apart.

use poorgit_git::{Reset, TodoTarget, short_hash, short_ref_name, undo};

use crate::bisect::BisectOp;
use crate::branches::{BranchOp, Checkout, CheckoutOp};
use crate::commits::CommitOp;
use crate::protocol::Change;
use crate::rebase::RebaseOp;
use crate::staging::DiscardOp;
use crate::stash::StashOp;
use crate::submodules::SubmoduleOp;
use crate::sync::{RemoteOp, SyncOp, TagOp};

impl Change {
    /// What it does, by `action`, and to what, such as `Push topic`.
    pub fn name(&self) -> String {
        match self.object() {
            Some(object) => format!("{} {object}", self.action()),
            None => self.action().to_owned(),
        }
    }

    fn object(&self) -> Option<String> {
        match self {
            Self::Stage(files) => some_of(files.iter().map(|lines| lines.file.path.to_string())),
            Self::StageEntities { stagings, .. } => {
                some_of(stagings.iter().map(|staging| staging.file.path.to_string()))
            }
            Self::ToggleStaged(files) => some_of(files.iter().map(|file| file.path.to_string())),
            Self::StageAll => None,
            Self::Ignore { path, .. } => Some(path.to_string()),
            Self::Discard { op, .. } => match op {
                DiscardOp::Files { files, .. } => {
                    some_of(files.iter().map(|file| file.path.to_string()))
                }
                DiscardOp::Lines { files, .. } => {
                    some_of(files.iter().map(|lines| lines.file.path.to_string()))
                }
                DiscardOp::Submodule(name) | DiscardOp::RemoveSubmodule(name) => Some(name.clone()),
                DiscardOp::DeinitSubmodules => None,
                DiscardOp::Worktree(path) => Some(path.display().to_string()),
                DiscardOp::Checkout { path, .. } => Some(path.to_string()),
                DiscardOp::Reset(Reset::To { to, .. }) => Some(format!("to {}", revision(to))),
                DiscardOp::Reset(
                    Reset::Everything | Reset::Unstaged | Reset::Untracked | Reset::Staged,
                ) => None,
            },
            Self::Checkout(Checkout { op, .. }) => checkout_object(op),
            Self::Branch(op) => match op {
                BranchOp::Checkout(op) => checkout_object(op),
                BranchOp::Rename { from, to } => Some(format!("{from} to {to}")),
                BranchOp::SetUpstream { branch, .. } | BranchOp::UnsetUpstream(branch) => {
                    Some(format!("of {branch}"))
                }
                BranchOp::Delete(deletion) => some_of(deletion.names.iter().cloned()),
            },
            Self::AddWorktree { path, .. } => Some(path.clone()),
            Self::Rebase { op, .. } => rebase_object(op),
            Self::WriteFile { path, .. } | Self::MergeFile { path, .. } => {
                Some(format!("in {path}"))
            }
            Self::ResolveConflict { path, .. } => Some(format!("in {path}")),
            Self::Sync(op) => match op {
                SyncOp::Fetch => None,
                SyncOp::FetchRemote(remote) => Some(remote.clone()),
                SyncOp::Pull { branch, .. } | SyncOp::Push { branch, .. } => Some(branch.clone()),
                SyncOp::PushTag { tag, .. } => Some(tag.clone()),
                SyncOp::FastForward(names) => some_of(names.iter().cloned()),
                SyncOp::DeleteRemoteBranches(branches) => some_of(
                    (branches.iter()).map(|branch| format!("{}/{}", branch.remote, branch.branch)),
                ),
                SyncOp::DeleteBranches(deletion) => some_of(deletion.names.iter().cloned()),
            },
            Self::Stash { op, .. } => match op {
                StashOp::Push { message, .. } => quoted(message),
                StashOp::Rename { message, .. } => quoted(message).map(|to| format!("to {to}")),
                // The panel doesn't show the hash that says which.
                StashOp::Apply(_) | StashOp::Pop(_) | StashOp::Drop(_) => None,
            },
            Self::Bisect(op) => match op {
                BisectOp::Start { revision: to, .. }
                | BisectOp::Mark { revision: to, .. }
                | BisectOp::Skip(to) => Some(revision(to)),
                BisectOp::StartWithTerms(_) | BisectOp::Reset => None,
            },
            Self::Submodule(op) => match op {
                SubmoduleOp::Add { name, .. }
                | SubmoduleOp::Update(name)
                | SubmoduleOp::SetUrl { name, .. } => Some(name.clone()),
                SubmoduleOp::Init(name) => name.clone(),
                SubmoduleOp::UpdateAll { .. } => None,
            },
            Self::Tag(TagOp::Create { name, .. } | TagOp::Delete(name)) => Some(name.clone()),
            Self::Remote(
                RemoteOp::Add { name, .. } | RemoteOp::Edit { name, .. } | RemoteOp::Remove(name),
            ) => Some(name.clone()),
            #[cfg(any(feature = "pull-requests", feature = "reviews"))]
            Self::SetBaseRemote(_) => None,
            Self::Commit(op) => match op {
                CommitOp::Commit { summary, .. } => quoted(summary),
                CommitOp::Amend | CommitOp::InEditor { .. } | CommitOp::MergeTool => None,
            },
            Self::Undo { step, .. } => Some(match step {
                undo::Step::SoftReset(to)
                | undo::Step::HardReset(to)
                | undo::Step::ResetBack(to)
                | undo::Step::Checkout(to) => format!("to {}", revision(to)),
            }),
        }
    }
}

fn checkout_object(op: &CheckoutOp) -> Option<String> {
    match op {
        CheckoutOp::Checkout(name) | CheckoutOp::ForceCheckout(name) => Some(revision(name)),
        CheckoutOp::CheckoutPrevious => None,
        CheckoutOp::CheckoutRemote(name) | CheckoutOp::Create { name, .. } => Some(name.clone()),
    }
}

fn rebase_object(op: &RebaseOp) -> Option<String> {
    match op {
        RebaseOp::Onto(rebase) => Some(format!("onto {}", revision(&rebase.branch))),
        RebaseOp::ChangeTodos(changes) | RebaseOp::DeleteUpdateRefs { changes, .. } => {
            some_of(changes.iter().map(|change| revision(&change.hash)))
        }
        RebaseOp::MoveTodos { targets, .. } => some_of(targets.iter().map(|target| match target {
            TodoTarget::Commit(name) | TodoTarget::UpdateRef(name) => revision(name),
        })),
        RebaseOp::MoveCommits { name, .. } => Some(name.clone()),
        RebaseOp::Merge { branch, .. } | RebaseOp::SquashMerge { branch, .. } => {
            Some(revision(branch))
        }
        RebaseOp::Edit { hashes, .. }
        | RebaseOp::Move { hashes, .. }
        | RebaseOp::CherryPick(hashes)
        | RebaseOp::Revert(hashes)
        | RebaseOp::AmendAttribute { hashes, .. } => {
            some_of(hashes.iter().map(|hash| revision(hash)))
        }
        RebaseOp::Reword { hash, .. }
        | RebaseOp::RewordInEditor { hash, .. }
        | RebaseOp::AmendTo(hash) => Some(revision(hash)),
        RebaseOp::DiscardFromCommit { hash, .. } => Some(format!("from {}", revision(hash))),
        RebaseOp::CreateFixup(hash) | RebaseOp::CreateAmend { hash, .. } => {
            Some(format!("for {}", revision(hash)))
        }
        RebaseOp::EditBranch
        | RebaseOp::Step(..)
        | RebaseOp::DiscardAndAbort { .. }
        | RebaseOp::Autosquash(_)
        | RebaseOp::StageAndContinue { .. }
        | RebaseOp::Patch { .. }
        | RebaseOp::Resume { .. } => None,
    }
}

/// The name of a ref, or a whole commit hash in short.
fn revision(name: &str) -> String {
    let is_hash = matches!(name.len(), 40 | 64) && name.bytes().all(|b| b.is_ascii_hexdigit());
    if is_hash {
        short_hash(name)
    } else {
        short_ref_name(name)
    }
    .to_owned()
}

/// As many of `items` as fit on a line with others, and how many more there are.
fn some_of(items: impl Iterator<Item = String>) -> Option<String> {
    const MOST: usize = 3;
    let mut items: Vec<_> = items.collect();
    // Several entities can be of one file.
    items.dedup();
    let more = items.len().saturating_sub(MOST);
    items.truncate(MOST);
    let named = items.join(", ");
    match more {
        0 => (!named.is_empty()).then_some(named),
        more => Some(format!("{named} and {more} more")),
    }
}

/// The first line of a `message`, cut short to fit on a line with others.
fn quoted(message: &str) -> Option<String> {
    const LONGEST: usize = 40;
    let line = message.lines().next()?;
    let mut short: String = line.chars().take(LONGEST).collect();
    if short.len() < line.len() {
        short.truncate(short.trim_end().len());
        short.push('…');
    }
    Some(format!("\"{short}\""))
}

#[cfg(test)]
mod tests {
    use poorgit_git::{PushTarget, TodoCommand};
    use pretty_assertions::assert_eq;

    use super::*;

    #[test]
    fn names_what_a_change_is_to() {
        let hash = "0123456789abcdef0123456789abcdef01234567".to_owned();
        let commit = |summary: &str| {
            Change::Commit(CommitOp::Commit {
                summary: summary.into(),
                description: String::new(),
                skip_hooks: false,
            })
        };
        let rebase = |op| Change::Rebase {
            op,
            accepted: Vec::new(),
            head: None,
        };
        let names = |names: &[&str]| names.iter().map(|name| (*name).to_owned()).collect();
        for (change, name) in [
            (
                Change::Sync(SyncOp::Push {
                    branch: "topic".into(),
                    lease: None,
                    target: PushTarget::Upstream,
                }),
                "Push topic",
            ),
            (Change::Sync(SyncOp::Fetch), "Fetch"),
            (
                Change::Sync(SyncOp::FastForward(names(&["a", "b", "c", "d", "e"]))),
                "Fast forward branch a, b, c and 2 more",
            ),
            (
                Change::Branch(BranchOp::Checkout(CheckoutOp::Checkout(
                    "refs/tags/v1".into(),
                ))),
                "Checkout branch v1",
            ),
            (
                Change::Branch(BranchOp::Checkout(CheckoutOp::Checkout(hash.clone()))),
                "Checkout branch 01234567",
            ),
            (commit("Fix it"), "Commit \"Fix it\""),
            (
                commit("Tell the user which of the changes wait, and for what"),
                "Commit \"Tell the user which of the changes wait,…\"",
            ),
            (Change::Commit(CommitOp::Amend), "Amend commit"),
            (
                rebase(RebaseOp::Edit {
                    hashes: vec![hash.clone()],
                    command: TodoCommand::Drop,
                    flag: String::new(),
                }),
                "Drop commit 01234567",
            ),
            (
                Change::Undo {
                    step: undo::Step::SoftReset(hash),
                    direction: crate::UndoDirection::Undo,
                    head: None,
                },
                "Undo to 01234567",
            ),
            (
                Change::Tag(TagOp::Delete("v1".into())),
                "Delete local tag v1",
            ),
        ] {
            assert_eq!(change.name(), name);
        }
    }
}
