//! The ways to do something to the repository, each with why it can't be chosen if it can't, for a
//! frontend to word and offer.
//!
//! Like `rules`, these only look at what a `Snapshot` has.

use poorgit_git::{Branch, NewUpstream, PushTarget, RemoteTip, UpstreamStatus, Worktree};

use crate::{BranchDeletion, BranchOp, LeftWorktrees};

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
pub fn checkout_remote(branches: &[Branch], branch: NewUpstream) -> BranchOp {
    if branches.iter().any(|local| local.name == branch.branch) {
        BranchOp::Checkout(branch.branch)
    } else {
        BranchOp::CheckoutRemote(branch.name())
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

#[cfg(test)]
mod tests {
    use poorgit_git::Upstream;
    use pretty_assertions::assert_eq;

    use super::*;

    fn branch(name: &str) -> Branch {
        Branch {
            name: name.into(),
            hash: "a".into(),
            head: false,
            detached: false,
            timestamp: 0,
            upstream: None,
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

    #[test]
    fn leaves_the_worktrees_that_have_deleted_branches() {
        let worktree = |name: &str, rebasing_or_bisecting| Worktree {
            name: name.into(),
            path: format!("/{name}").into(),
            branch: Some(name.into()),
            rebasing_or_bisecting,
            head: String::new(),
            main: false,
            current: false,
            missing: false,
        };
        let worktrees = [worktree("idle", false), worktree("busy", true)];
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
    fn checks_out_the_local_branch_of_a_remote_one() {
        let branches = [branch("topic")];
        let checkout = |name| checkout_remote(&branches, on_origin(name));
        assert_eq!(checkout("topic"), BranchOp::Checkout("topic".into()));
        assert_eq!(
            checkout("other"),
            BranchOp::CheckoutRemote("origin/other".into())
        );
    }
}
