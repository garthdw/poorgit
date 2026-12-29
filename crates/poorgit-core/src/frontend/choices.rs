//! The ways to do something to the repository, each with why it can't be chosen if it can't, for a
//! frontend to word and offer.
//!
//! Like `rules`, these only look at what a `Snapshot` has.

use std::collections::HashSet;
use std::path::Path;

use poorgit_diff::CustomPatch;
use poorgit_git::bstr::BString;
use poorgit_git::{
    Branch, Discards, FastForwardPreference, File, MergeVariant, NewUpstream, Operation,
    PushTarget, Remote, RemoteTip, Resolution, StashKind, Submodule, UpstreamStatus, Worktree,
};

use crate::rules::{NO_COMMITS_YET, checked_out};
use crate::{
    AfterSquashMerge, BranchDeletion, Change, CheckoutOp, DiscardOp, LeftWorktrees, MergePlan,
    RebaseOp,
};

/// How a branch is pushed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PushChoice {
    Push(PushTarget),
    /// Over this commit, which its upstream has and it doesn't, once the user agrees.
    Force(RemoteTip),
    /// To an upstream that the user has to name.
    AskForUpstream,
}

/// How to push `branch`, where `pushes_to_current` says whether `push.default` is `current`.
pub fn push(branch: &Branch, pushes_to_current: bool) -> PushChoice {
    // `git push` would push to a local upstream, or refuse to, and a pull request's ref takes none.
    let upstream = branch.upstream.as_ref().filter(|upstream| {
        !upstream.is_local()
            && (upstream.status != UpstreamStatus::NotStored
                || upstream.reference.starts_with("refs/heads/"))
    });
    match upstream {
        Some(upstream) => match &upstream.push_replaces {
            Some(replaced) => PushChoice::Force(replaced.clone()),
            None => PushChoice::Push(PushTarget::Upstream),
        },
        // With a local upstream, git would push to this repository and make the branch its own
        // upstream.
        None if pushes_to_current && branch.upstream.is_none() => {
            PushChoice::Push(PushTarget::Current)
        }
        None => PushChoice::AskForUpstream,
    }
}

/// Checks out `branch` of a remote as lazygit's `CheckoutRemoteBranch`: as the one of `branches`
/// of its name if there is one, which git would refuse to make again, else as a new one tracking
/// it.
pub fn checkout_remote(branches: &[Branch], branch: NewUpstream) -> CheckoutOp {
    if branches.iter().any(|local| local.name == branch.branch) {
        CheckoutOp::Checkout(branch.branch)
    } else {
        CheckoutOp::CheckoutRemote(branch.name())
    }
}

/// Whether branches can be deleted here, on their remotes, or both.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeletionChoices {
    pub local: Result<(), &'static str>,
    /// The branches to delete from remotes.
    pub remote: Result<Vec<NewUpstream>, &'static str>,
    /// Those to delete from remotes along with the local ones.
    pub both: Result<Vec<NewUpstream>, &'static str>,
}

/// Which of `branches` and their remote branches can be deleted.
pub fn deletions(branches: &[&Branch]) -> DeletionChoices {
    let local = if branches.iter().any(|branch| branch.head) {
        Err("You cannot delete the checked out branch!")
    } else {
        Ok(())
    };
    let upstreams: Option<Vec<NewUpstream>> = branches
        .iter()
        .map(|branch| remote_upstream(branch))
        .collect();
    let remote = upstreams.ok_or(if branches.len() > 1 {
        "Some of the selected branches have no upstream (or the upstream is not stored locally)"
    } else {
        "The selected branch has no upstream (or the upstream is not stored locally)"
    });
    DeletionChoices {
        local,
        both: local.and_then(|()| remote.clone()),
        remote,
    }
}

/// Where `branch`'s upstream is on a remote, unless it is gone or is another local branch,
/// which a push of `--delete` to `.` would delete.
fn remote_upstream(branch: &Branch) -> Option<NewUpstream> {
    let upstream = branch.upstream.as_ref()?;
    (!upstream.is_local() && upstream.status != UpstreamStatus::Gone).then(|| NewUpstream {
        remote: upstream.remote.clone(),
        branch: upstream.branch.clone(),
    })
}

/// How local branches are deleted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LocalDeletion<'snapshot> {
    Free(BranchDeletion),
    /// Other worktrees have some of them checked out, which have to be left first.
    CheckedOut {
        /// Those branches, each with the worktree that has it.
        by: Vec<(&'snapshot str, &'snapshot Worktree)>,
        remove: BranchDeletion,
        detach: Result<BranchDeletion, String>,
    },
}

/// How to delete `branches`, and `upstreams` from their remotes. Unlike in lazygit, branches
/// checked out in other worktrees can be deleted several at a time.
pub fn local_deletion<'snapshot>(
    branches: &[&'snapshot Branch],
    upstreams: Vec<NewUpstream>,
    worktrees: &'snapshot [Worktree],
) -> LocalDeletion<'snapshot> {
    let by: Vec<(&str, &Worktree)> = branches
        .iter()
        .filter_map(|branch| Some((branch.name.as_str(), branch.other_worktree(worktrees)?)))
        .collect();
    let deletion = BranchDeletion {
        names: branches.iter().map(|branch| branch.name.clone()).collect(),
        force: false,
        worktrees: LeftWorktrees::None,
        upstreams,
    };
    if by.is_empty() {
        return LocalDeletion::Free(deletion);
    }
    let leaving = |worktrees| BranchDeletion {
        worktrees,
        ..deletion.clone()
    };
    let paths = || {
        by.iter()
            .map(|(_, worktree)| worktree.path.clone())
            .collect()
    };
    // Detaching would move the detached `HEAD` that belongs to the rebase or bisect.
    let busy = by
        .iter()
        .find(|(_, worktree)| worktree.rebasing_or_bisecting);
    let detach = match busy {
        Some((branch, worktree)) => Err(format!(
            "Cannot detach worktree {} while '{branch}' is being rebased or bisected there",
            worktree.name
        )),
        None => Ok(leaving(LeftWorktrees::Detach(paths()))),
    };
    let remove = leaving(LeftWorktrees::Remove {
        paths: paths(),
        accepted: Vec::new(),
    });
    LocalDeletion::CheckedOut { by, remove, detach }
}

/// What there is to discard of some files.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DiscardChoices<'snapshot> {
    /// The uncommitted changes of the submodule at `path`.
    Submodule { path: String, reset: DiscardOp },
    /// All of a linked worktree.
    Worktree(&'snapshot Worktree, DiscardOp),
    Files {
        all: DiscardOp,
        unstaged: Result<DiscardOp, &'static str>,
    },
}

/// How to resolve a conflict in a file that git has put no markers in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnmarkedConflict {
    /// The likelier first.
    pub resolutions: &'static [Resolution],
    pub is_submodule: bool,
    /// Whether both sides have the file, for a merge tool to merge, rather than one having deleted
    /// or moved it.
    pub both_have_it: bool,
}

/// The submodules and worktrees of a `Snapshot`, for those in the open worktree, which are among
/// its files with changes, to be told from the rest.
#[derive(Debug, Clone, Copy)]
pub struct Nested<'snapshot> {
    pub submodules: &'snapshot [Submodule],
    pub worktrees: &'snapshot [Worktree],
}

impl<'snapshot> Nested<'snapshot> {
    /// `path`, in full, as git has it in the open worktree, if it is in there.
    fn in_open_worktree<'a>(&self, path: &'a Path) -> Option<&'a [u8]> {
        let open = self.worktrees.iter().find(|worktree| worktree.current)?;
        let path = path.strip_prefix(&open.path).ok()?;
        Some(path.as_os_str().as_encoded_bytes())
    }

    fn is_at(&self, file: &File, path: &Path) -> bool {
        self.in_open_worktree(path) == Some(file.path.as_slice())
    }

    pub fn is_submodule(&self, file: &File) -> bool {
        self.submodules
            .iter()
            .any(|submodule| self.is_at(file, &submodule.path))
    }

    fn worktree_at(&self, file: &File) -> Option<&'snapshot Worktree> {
        self.worktrees
            .iter()
            .find(|worktree| self.is_at(file, &worktree.path))
    }

    /// Why `files` can't be discarded together. It can be asked for every frame drawn, however
    /// many files there are.
    pub fn discard_refusal(&self, files: &[&File]) -> Option<&'static str> {
        let first = files.first()?;
        if files.iter().all(|file| file.path == first.path) {
            return None;
        }
        let submodules = self.submodules.iter().map(|submodule| &submodule.path);
        let worktrees = self.worktrees.iter().map(|worktree| &worktree.path);
        let submodules: HashSet<&[u8]> = submodules
            .filter_map(|path| self.in_open_worktree(path))
            .collect();
        let worktrees: HashSet<&[u8]> = worktrees
            .filter_map(|path| self.in_open_worktree(path))
            .collect();
        let any_at = |paths: &HashSet<&[u8]>| {
            files
                .iter()
                .any(|file| paths.contains(file.path.as_slice()))
        };
        if any_at(&submodules) {
            Some("Multiselection not supported for submodules")
        } else if any_at(&worktrees) {
            Some("Multiselection not supported for worktrees")
        } else {
            None
        }
    }

    /// What there is to discard of `files`, and of the `directories` they were chosen by.
    pub fn discards(
        &self,
        files: Vec<File>,
        directories: Vec<BString>,
    ) -> DiscardChoices<'snapshot> {
        if let Some(submodule) = files.iter().find(|file| self.is_submodule(file)) {
            let path = submodule.path.to_string();
            let reset = DiscardOp::Submodule(path.clone());
            return DiscardChoices::Submodule { path, reset };
        }
        if let Some(worktree) = files.iter().find_map(|file| self.worktree_at(file)) {
            let remove = DiscardOp::Worktree(worktree.path.clone());
            return DiscardChoices::Worktree(worktree, remove);
        }
        let refused = if files.iter().any(File::has_merge_conflicts) {
            Some("Files with merge conflicts have no staged version to go back to.")
        } else if files.iter().any(File::has_staged_changes)
            && files.iter().any(File::has_unstaged_changes)
        {
            None
        } else {
            Some("The selected items don't have both staged and unstaged changes.")
        };
        let discard = |discards| DiscardOp::Files {
            discards,
            files: files.clone(),
            directories: directories.clone(),
        };
        DiscardChoices::Files {
            all: discard(Discards::All),
            unstaged: refused.map_or_else(|| Ok(discard(Discards::Unstaged)), Err),
        }
    }

    /// How to resolve `file`, if it has a conflict without markers.
    pub fn unmarked_conflict(&self, file: &File) -> Option<UnmarkedConflict> {
        use Resolution::{Delete, Keep, Ours, Theirs};

        if !file.has_merge_conflicts() || file.has_inline_merge_conflicts() {
            return None;
        }
        let is_submodule = self.is_submodule(file);
        let both_have_it = matches!(&file.short_status, b"UU" | b"AA");
        let resolutions: &[Resolution] = match &file.short_status {
            _ if both_have_it && is_submodule => &[Keep],
            _ if both_have_it => &[Ours, Theirs, Keep, Delete],
            b"DD" => &[Delete],
            b"DU" | b"UD" => &[Delete, Keep],
            _ => &[Keep, Delete],
        };
        Some(UnmarkedConflict {
            resolutions,
            is_submodule,
            both_have_it,
        })
    }

    /// Those of `files` whose unstaged changes have to go before git can abort `operation`, as
    /// lazygit's `pathsToDiscardBeforeAbort`. git starts no merge, cherry-pick, revert or `git am`
    /// over staged changes, nor over unstaged ones in a file it changes, so unstaged changes on
    /// top of staged ones were made since it stopped; its abort keeps unstaged changes, but fails
    /// where they are on top of staged ones it has to reset. A rebase's abort discards them all.
    pub fn files_to_discard_before_abort(&self, operation: Operation, files: &[File]) -> Vec<File> {
        if operation == Operation::Rebase {
            return Vec::new();
        }
        files
            .iter()
            .filter(|file| {
                file.has_staged_changes()
                    && file.has_unstaged_changes()
                    && !file.has_merge_conflicts()
                    && !self.is_submodule(file)
            })
            .cloned()
            .collect()
    }

    /// Whether stashing what `kind` takes of the changes to `files` would stash anything, as
    /// lazygit's `IsWorkingTreeDirtyExceptSubmodules`.
    pub fn has_changes_to_stash(&self, kind: StashKind, files: &[File]) -> bool {
        files
            .iter()
            .filter(|file| !self.is_submodule(file))
            .any(|file| match kind {
                StashKind::Tracked | StashKind::KeepIndex => !file.is_untracked(),
                StashKind::IncludeUntracked | StashKind::Snapshot => true,
                StashKind::Staged => file.has_staged_changes(),
                StashKind::Unstaged => !file.is_untracked() && file.has_unstaged_changes(),
            })
    }
}

/// The paths of those of `files` to stage before `patch` can be applied to the index.
pub fn files_to_stage_for(patch: &CustomPatch, files: &[File]) -> Vec<String> {
    let unstaged = files.iter().filter(|file| file.has_unstaged_changes());
    unstaged
        .map(|file| file.path.to_string())
        .filter(|path| patch.files().any(|patched| patched == path))
        .collect()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MergeKind {
    FastForward,
    /// With a merge commit.
    Commit,
    /// The branch's changes as one, left staged.
    SquashUncommitted,
    /// The branch's changes as one commit.
    Squash,
}

/// The ways to merge `branch` into `current`, the one git would take first, as lazygit's merge
/// menu has them. `message` is the `git.merging.squashMergeMessage`.
pub fn merges(
    plan: MergePlan,
    branch: &str,
    current: &str,
    files: &[File],
    message: &str,
) -> [(MergeKind, Result<RebaseOp, String>); 4] {
    let MergePlan {
        can_fast_forward,
        preference,
    } = plan;
    let fast_forwards = match preference {
        FastForwardPreference::FastForward => true,
        FastForwardPreference::NonFastForward => false,
        FastForwardPreference::Either => can_fast_forward,
    };
    let kinds = if fast_forwards {
        [
            (MergeKind::FastForward, MergeVariant::Regular),
            (MergeKind::Commit, MergeVariant::NonFastForward),
        ]
    } else {
        [
            (MergeKind::Commit, MergeVariant::Regular),
            (MergeKind::FastForward, MergeVariant::FastForward),
        ]
    };
    let [first, second] = kinds.map(|(kind, variant)| {
        let merge = if kind == MergeKind::FastForward && !can_fast_forward {
            Err(format!("Cannot fast-forward '{current}' to '{branch}'"))
        } else {
            Ok(RebaseOp::Merge {
                branch: branch.to_owned(),
                variant,
            })
        };
        (kind, merge)
    });
    // git won't merge over staged changes, but a squash merge it can fast-forward would add the
    // branch's changes to them, and they couldn't be told apart.
    let staged = files.iter().any(File::has_staged_changes);
    let squash = |after| {
        if staged {
            return Err("Cannot squash merge while there are staged changes".into());
        }
        Ok(RebaseOp::SquashMerge {
            branch: branch.to_owned(),
            message: message
                .replace("{{selectedRef}}", branch)
                .replace("{{currentBranch}}", current),
            after,
        })
    };
    [
        first,
        second,
        (
            MergeKind::SquashUncommitted,
            squash(AfterSquashMerge::LeaveUncommitted),
        ),
        (MergeKind::Squash, squash(AfterSquashMerge::Commit)),
    ]
}

/// A branch's name of what was `typed` for one, as lazygit's `SanitizedBranchName`.
pub fn branch_name(typed: &str) -> String {
    typed.trim().replace(' ', "-")
}

/// The remote to suggest for an upstream: `origin`, or the first there is.
pub fn suggested_remote(remotes: &[Remote]) -> &str {
    remotes
        .iter()
        .find(|remote| remote.name == "origin")
        .or_else(|| remotes.first())
        .map_or("origin", |remote| &remote.name)
}

/// The last part of `url`, less its extension, as a clone of it would be named.
pub fn clone_name(url: &str) -> &str {
    let name = url.trim_end_matches('/').rsplit(['/', ':']).next();
    let name = name.unwrap_or_default();
    name.strip_suffix(".git").unwrap_or(name)
}

/// The upstream `typed` as `<remote> <branch>`, as lazygit's `ParseUpstream` reads it.
pub fn typed_upstream(typed: &str) -> Option<NewUpstream> {
    match typed.split_whitespace().collect::<Vec<_>>()[..] {
        [remote, branch] => Some(NewUpstream {
            remote: remote.to_owned(),
            branch: branch.to_owned(),
        }),
        _ => None,
    }
}

/// What a new worktree checks out.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WorktreeBranch {
    Local(String),
    /// A new branch that tracks `upstream`, such as `origin/topic`.
    Tracking {
        branch: String,
        upstream: String,
    },
    /// A new branch at `base`.
    New {
        branch: String,
        base: String,
    },
}

impl WorktreeBranch {
    /// The one that a user means by the name `typed`: a local branch, else one of a remote, else a
    /// new one at the checked-out commit. Fails with why there can't be one.
    pub fn typed(
        typed: &str,
        branches: &[Branch],
        remotes: &[Remote],
    ) -> Result<Self, &'static str> {
        let typed = typed.trim();
        if (branches.iter()).any(|branch| branch.is_real() && branch.name == typed) {
            return Ok(Self::Local(typed.to_owned()));
        }
        let of_remote = remotes.iter().find_map(|remote| {
            let name = typed.strip_prefix(&remote.name)?.strip_prefix('/')?;
            (remote.branches.iter()).find(|branch| branch.name == name)
        });
        if let Some(branch) = of_remote {
            return Ok(Self::Tracking {
                branch: branch.name.clone(),
                upstream: typed.to_owned(),
            });
        }
        let base = match checked_out(branches) {
            Some(branch) => branch.revision().ok_or(NO_COMMITS_YET)?,
            None => "HEAD".to_owned(),
        };
        Ok(Self::New {
            branch: branch_name(typed),
            base,
        })
    }

    /// The branch it is checked out on.
    pub fn name(&self) -> &str {
        match self {
            Self::Local(branch) | Self::Tracking { branch, .. } | Self::New { branch, .. } => {
                branch
            }
        }
    }

    /// Where to suggest checking it out: beside the open one of `worktrees`, as lazygit suggests
    /// first.
    pub fn suggested_path(&self, worktrees: &[Worktree]) -> String {
        let open = worktrees.iter().find(|worktree| worktree.current);
        open.and_then(|worktree| worktree.path.parent())
            .map_or_else(
                || self.name().to_owned(),
                |parent| parent.join(self.name()).display().to_string(),
            )
    }

    /// Adds a worktree of it at `path`.
    pub fn add_at(self, path: String) -> Change {
        let (base, branch) = match self {
            Self::Local(branch) => (branch, None),
            Self::Tracking { branch, upstream } => {
                (format!("refs/remotes/{upstream}"), Some(branch))
            }
            Self::New { branch, base } => (base, Some(branch)),
        };
        Change::AddWorktree { path, base, branch }
    }
}

#[cfg(test)]
mod tests {
    use poorgit_git::test_support::blank_branch;
    use poorgit_git::{RemoteBranch, Upstream};
    use pretty_assertions::assert_eq;

    use super::*;

    fn branch(name: &str) -> Branch {
        blank_branch(name, "a")
    }

    #[test]
    fn names_a_submodule_as_its_clone_would_be() {
        for (url, name) in [
            ("https://example.com/me/lib.git", "lib"),
            ("git@example.com:lib.git", "lib"),
            ("../lib.js/", "lib.js"),
            ("", ""),
        ] {
            assert_eq!(clone_name(url), name);
        }
    }

    fn tracking(name: &str, remote: &str, status: UpstreamStatus) -> Branch {
        Branch {
            upstream: Some(Upstream {
                reference: format!("refs/remotes/{remote}/{name}"),
                remote: remote.into(),
                branch: name.into(),
                status,
                push_replaces: None,
            }),
            ..branch(name)
        }
    }

    fn on_origin(name: &str) -> NewUpstream {
        NewUpstream {
            remote: "origin".into(),
            branch: name.into(),
        }
    }

    const LEVEL: UpstreamStatus = UpstreamStatus::Tracking {
        ahead: 0,
        behind: 0,
    };

    #[test]
    fn pushes_to_the_upstream_there_is() {
        let topic = tracking("topic", "origin", LEVEL);
        let to_upstream = PushChoice::Push(PushTarget::Upstream);
        assert_eq!(push(&topic, false), to_upstream);
        assert_eq!(push(&topic, true), to_upstream);

        let replaced = RemoteTip {
            of: on_origin("refs/heads/topic"),
            hash: "b".into(),
        };
        let mut diverged = topic;
        if let Some(upstream) = &mut diverged.upstream {
            upstream.push_replaces = Some(replaced.clone());
        }
        assert_eq!(push(&diverged, false), PushChoice::Force(replaced));

        let new = branch("new");
        assert_eq!(push(&new, false), PushChoice::AskForUpstream);
        assert_eq!(push(&new, true), PushChoice::Push(PushTarget::Current));
        let local = tracking("local", ".", LEVEL);
        assert_eq!(push(&local, true), PushChoice::AskForUpstream);

        let mut by_url = tracking("topic", "https://host/repo", UpstreamStatus::NotStored);
        assert_eq!(push(&by_url, true), PushChoice::AskForUpstream);
        if let Some(upstream) = &mut by_url.upstream {
            upstream.reference = "refs/heads/topic".into();
        }
        assert_eq!(push(&by_url, false), to_upstream);
    }

    #[test]
    fn deletes_what_isnt_checked_out_and_has_a_remote_branch() {
        let topic = tracking("topic", "origin", LEVEL);
        let choices = deletions(&[&topic]);
        assert_eq!(choices.local, Ok(()));
        assert_eq!(choices.remote, Ok(vec![on_origin("topic")]));
        assert_eq!(choices.both, choices.remote);

        let head = Branch {
            head: true,
            ..topic.clone()
        };
        let choices = deletions(&[&head]);
        assert!(choices.local.is_err());
        assert!(choices.remote.is_ok());
        assert_eq!(choices.both, choices.local.map(|()| Vec::new()));

        for without in [
            branch("new"),
            tracking("local", ".", LEVEL),
            tracking("gone", "origin", UpstreamStatus::Gone),
        ] {
            let choices = deletions(&[&topic, &without]);
            assert_eq!(choices.local, Ok(()));
            assert!(choices.remote.is_err(), "{without:?}");
            assert_eq!(choices.both, choices.remote);
        }
    }

    fn worktree(name: &str, path: &str) -> Worktree {
        Worktree {
            name: name.into(),
            path: path.into(),
            branch: Some(name.into()),
            rebasing_or_bisecting: false,
            head: String::new(),
            main: false,
            current: false,
            missing: false,
        }
    }

    fn file(status: &[u8; 2], path: &str) -> File {
        File {
            path: path.into(),
            previous_path: None,
            short_status: *status,
            conflict_marker_size: poorgit_git::MARKER_SIZE,
            is_generated: false,
            stamp: None,
        }
    }

    #[test]
    fn discards_a_submodule_or_worktree_by_itself() {
        let nested = Nested {
            submodules: &[Submodule {
                name: "module".into(),
                path: "/open/module".into(),
                url: String::new(),
                checked_out: true,
            }],
            worktrees: &[
                Worktree {
                    current: true,
                    ..worktree("open", "/open")
                },
                worktree("linked", "/open/linked"),
                worktree("elsewhere", "/elsewhere"),
            ],
        };
        let (module, linked) = (file(b" M", "module"), file(b"??", "linked"));
        let plain = file(b" M", "plain");
        assert_eq!(nested.discard_refusal(&[]), None);
        assert_eq!(nested.discard_refusal(&[&module]), None);
        assert_eq!(nested.discard_refusal(&[&plain, &plain]), None);
        assert_eq!(nested.discard_refusal(&[&plain, &file(b" M", "b")]), None);
        for alone in [&module, &linked] {
            assert!(nested.discard_refusal(&[&plain, alone]).is_some());
        }
        assert_eq!(
            nested.discards(vec![module], Vec::new()),
            DiscardChoices::Submodule {
                path: "module".into(),
                reset: DiscardOp::Submodule("module".into()),
            }
        );
        assert_eq!(
            nested.discards(vec![linked], Vec::new()),
            DiscardChoices::Worktree(
                &nested.worktrees[1],
                DiscardOp::Worktree("/open/linked".into())
            )
        );
    }

    const NOTHING_NESTED: Nested<'static> = Nested {
        submodules: &[],
        worktrees: &[],
    };

    #[test]
    fn discards_only_unstaged_changes_where_there_are_staged_ones() {
        let can_keep_staged = |files: &[File]| match NOTHING_NESTED
            .discards(files.to_vec(), vec!["directory".into()])
        {
            DiscardChoices::Files { all, unstaged } => {
                let expected = |discards| DiscardOp::Files {
                    discards,
                    files: files.to_vec(),
                    directories: vec!["directory".into()],
                };
                assert_eq!(all, expected(Discards::All));
                if let Ok(unstaged) = &unstaged {
                    assert_eq!(unstaged, &expected(Discards::Unstaged));
                }
                unstaged.is_ok()
            }
            other => panic!("{other:?}"),
        };
        assert!(can_keep_staged(&[file(b"MM", "a")]));
        assert!(can_keep_staged(&[file(b"M ", "a"), file(b" M", "b")]));
        assert!(!can_keep_staged(&[file(b" M", "a")]));
        assert!(!can_keep_staged(&[file(b"M ", "a")]));
        assert!(!can_keep_staged(&[file(b"MM", "a"), file(b"UU", "b")]));
    }

    #[test]
    fn aborts_over_unstaged_changes_only_on_top_of_staged_ones() {
        let both = file(b"MM", "both");
        let files = [
            both.clone(),
            file(b"M ", "staged"),
            file(b" M", "unstaged"),
            file(b"UU", "conflicted"),
        ];
        let in_the_way =
            |operation| NOTHING_NESTED.files_to_discard_before_abort(operation, &files);
        assert_eq!(in_the_way(Operation::Merge), [both]);
        assert_eq!(in_the_way(Operation::Rebase), []);
    }

    #[test]
    fn resolves_conflicts_without_markers() {
        use Resolution::{Delete, Keep, Ours, Theirs};

        let nested = Nested {
            submodules: &[Submodule {
                name: "module".into(),
                path: "/open/module".into(),
                url: String::new(),
                checked_out: true,
            }],
            worktrees: &[Worktree {
                current: true,
                ..worktree("open", "/open")
            }],
        };
        let conflict = |status, path: &str| {
            nested.unmarked_conflict(&File {
                conflict_marker_size: 0,
                ..file(status, path)
            })
        };
        let resolutions = |status, path: &str| conflict(status, path).map(|it| it.resolutions);
        assert_eq!(
            resolutions(b"UU", "image"),
            Some(&[Ours, Theirs, Keep, Delete][..])
        );
        assert_eq!(resolutions(b"UU", "module"), Some(&[Keep][..]));
        assert_eq!(resolutions(b"DD", "a"), Some(&[Delete][..]));
        assert_eq!(resolutions(b"UD", "a"), Some(&[Delete, Keep][..]));
        assert_eq!(resolutions(b"AU", "a"), Some(&[Keep, Delete][..]));
        assert_eq!(conflict(b"UD", "a").map(|it| it.both_have_it), Some(false));
        assert_eq!(conflict(b" M", "a"), None);
        assert_eq!(nested.unmarked_conflict(&file(b"UU", "marked")), None);
    }

    #[test]
    fn merges_as_git_prefers_first() {
        use FastForwardPreference::{Either, FastForward, NonFastForward};
        use MergeKind::{Commit, FastForward as Forward};

        let regular = |can_fast_forward, preference| {
            let plan = MergePlan {
                can_fast_forward,
                preference,
            };
            let [first, second, ..] = merges(plan, "topic", "main", &[], "");
            [first, second].map(|(kind, merge)| match merge {
                Ok(RebaseOp::Merge { variant, .. }) => (kind, Some(variant)),
                Ok(other) => panic!("{other:?}"),
                Err(why) => {
                    assert_eq!(why, "Cannot fast-forward 'main' to 'topic'");
                    (kind, None)
                }
            })
        };
        let plain = Some(MergeVariant::Regular);
        let forward = Some(MergeVariant::FastForward);
        let commit = Some(MergeVariant::NonFastForward);
        for (can_fast_forward, preference, expected) in [
            (true, Either, [(Forward, plain), (Commit, commit)]),
            (true, FastForward, [(Forward, plain), (Commit, commit)]),
            (true, NonFastForward, [(Commit, plain), (Forward, forward)]),
            (false, Either, [(Commit, plain), (Forward, None)]),
            (false, FastForward, [(Forward, None), (Commit, commit)]),
            (false, NonFastForward, [(Commit, plain), (Forward, None)]),
        ] {
            assert_eq!(regular(can_fast_forward, preference), expected);
        }
    }

    #[test]
    fn squashes_only_with_nothing_staged() {
        let plan = MergePlan {
            can_fast_forward: true,
            preference: FastForwardPreference::Either,
        };
        let squashes = |files: &[File]| {
            let message = "{{selectedRef}} into {{currentBranch}}";
            let [.., uncommitted, committed] = merges(plan, "topic", "main", files, message);
            [uncommitted, committed]
        };
        let squash = |after| {
            Ok(RebaseOp::SquashMerge {
                branch: "topic".into(),
                message: "topic into main".into(),
                after,
            })
        };
        assert_eq!(
            squashes(&[file(b" M", "a")]),
            [
                (
                    MergeKind::SquashUncommitted,
                    squash(AfterSquashMerge::LeaveUncommitted)
                ),
                (MergeKind::Squash, squash(AfterSquashMerge::Commit)),
            ]
        );
        let refused = squashes(&[file(b"M ", "a")]);
        assert!(refused.iter().all(|(_, squash)| squash.is_err()));
    }

    #[test]
    fn leaves_the_worktrees_that_have_deleted_branches() {
        let worktrees = [
            worktree("idle", "/idle"),
            Worktree {
                rebasing_or_bisecting: true,
                ..worktree("busy", "/busy")
            },
        ];
        let (free, idle, busy) = (branch("free"), branch("idle"), branch("busy"));
        let deleting = |names: &[&str], worktrees| BranchDeletion {
            names: names.iter().map(|&name| name.into()).collect(),
            force: false,
            worktrees,
            upstreams: vec![on_origin("free")],
        };
        let upstreams = || vec![on_origin("free")];
        let expected = LocalDeletion::Free(deleting(&["free"], LeftWorktrees::None));
        assert_eq!(local_deletion(&[&free], upstreams(), &worktrees), expected);

        let removing = |names: &[&str], path: &str| {
            let worktrees = LeftWorktrees::Remove {
                paths: vec![path.into()],
                accepted: Vec::new(),
            };
            deleting(names, worktrees)
        };
        let names = ["free", "idle"];
        let expected = LocalDeletion::CheckedOut {
            by: vec![("idle", &worktrees[0])],
            remove: removing(&names, "/idle"),
            detach: Ok(deleting(
                &names,
                LeftWorktrees::Detach(vec!["/idle".into()]),
            )),
        };
        assert_eq!(
            local_deletion(&[&free, &idle], upstreams(), &worktrees),
            expected
        );

        let expected = LocalDeletion::CheckedOut {
            by: vec![("busy", &worktrees[1])],
            remove: removing(&["busy"], "/busy"),
            detach: Err(
                "Cannot detach worktree busy while 'busy' is being rebased or bisected there"
                    .into(),
            ),
        };
        assert_eq!(local_deletion(&[&busy], upstreams(), &worktrees), expected);
    }

    #[test]
    fn has_changes_to_stash_outside_submodules() {
        let submodules = [Submodule {
            name: "sub".into(),
            path: "/repo/sub".into(),
            url: String::new(),
            checked_out: true,
        }];
        let worktrees = [Worktree {
            current: true,
            ..worktree("main", "/repo")
        }];
        let nested = Nested {
            submodules: &submodules,
            worktrees: &worktrees,
        };
        let stashes = |kind, files: &[File]| nested.has_changes_to_stash(kind, files);
        assert!(stashes(StashKind::Tracked, &[file(b" M", "a")]));
        assert!(!stashes(StashKind::Tracked, &[file(b" M", "sub")]));
        assert!(!stashes(StashKind::Tracked, &[file(b"??", "a")]));
        assert!(stashes(StashKind::IncludeUntracked, &[file(b"??", "a")]));
        for (kind, taken, others) in [
            (StashKind::Staged, b"M ", [b" M", b"??"]),
            (StashKind::Unstaged, b" M", [b"M ", b"??"]),
        ] {
            assert!(stashes(kind, &[file(taken, "a")]), "{kind:?}");
            assert!(!stashes(kind, &[file(taken, "sub")]), "{kind:?}");
            assert!(
                !stashes(kind, &others.map(|status| file(status, "a"))),
                "{kind:?}"
            );
        }
    }

    #[test]
    fn stages_the_unstaged_files_that_a_patch_changes() {
        let mut patch = CustomPatch::new("c0".into(), true);
        for path in ["staged", "unstaged", "unchanged"] {
            patch.set_file(path, true);
        }
        let files = [
            file(b"M ", "staged"),
            file(b"MM", "unstaged"),
            file(b" M", "elsewhere"),
        ];
        assert_eq!(files_to_stage_for(&patch, &files), ["unstaged"]);
    }

    #[test]
    fn reads_what_is_typed_for_an_upstream() {
        assert_eq!(typed_upstream(" origin  topic "), Some(on_origin("topic")));
        assert_eq!(typed_upstream("origin/topic"), None);
        assert_eq!(suggested_remote(&[]), "origin");
        let remotes = ["fork", "origin"].map(|name| remote(name, &[]));
        assert_eq!(suggested_remote(&remotes), "origin");
        assert_eq!(suggested_remote(&remotes[..1]), "fork");
    }

    fn remote(name: &str, branches: &[&str]) -> Remote {
        Remote {
            name: name.into(),
            url: format!("git@github.com:me/{name}.git"),
            branches: branches
                .iter()
                .map(|&branch| RemoteBranch {
                    name: branch.into(),
                    hash: "a".into(),
                    timestamp: 0,
                })
                .collect(),
        }
    }

    #[test]
    fn finds_the_branch_a_new_worktree_is_for() {
        let branches = [
            Branch {
                head: true,
                ..branch("main")
            },
            branch("topic"),
        ];
        let remotes = [remote("origin", &["topic", "theirs"])];
        let typed = |text| WorktreeBranch::typed(text, &branches, &remotes);
        assert_eq!(typed("topic"), Ok(WorktreeBranch::Local("topic".into())));
        let tracking = WorktreeBranch::Tracking {
            branch: "theirs".into(),
            upstream: "origin/theirs".into(),
        };
        assert_eq!(typed(" origin/theirs"), Ok(tracking.clone()));
        let new = typed("my idea").unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(new.name(), "my-idea");

        let open = Worktree {
            current: true,
            ..worktree("repo", "/code/repo")
        };
        assert_eq!(tracking.suggested_path(&[open]), "/code/theirs");
        assert_eq!(tracking.suggested_path(&[]), "theirs");
        assert_eq!(
            tracking.add_at("/there".into()),
            Change::AddWorktree {
                path: "/there".into(),
                base: "refs/remotes/origin/theirs".into(),
                branch: Some("theirs".into()),
            }
        );
    }

    #[test]
    fn checks_out_the_local_branch_of_a_remote_one() {
        let branches = [branch("topic")];
        let checkout = |name| checkout_remote(&branches, on_origin(name));
        assert_eq!(checkout("topic"), CheckoutOp::Checkout("topic".into()));
        assert_eq!(
            checkout("other"),
            CheckoutOp::CheckoutRemote("origin/other".into())
        );
    }
}
