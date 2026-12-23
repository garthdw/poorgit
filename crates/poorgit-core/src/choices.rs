//! The ways to do something to the repository, each with why it can't be chosen if it can't, for a
//! frontend to word and offer.
//!
//! Like `rules`, these only look at what a `Snapshot` has.

use poorgit_git::{Branch, NewUpstream, PushTarget, RemoteTip, UpstreamStatus};

use crate::BranchOp;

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
