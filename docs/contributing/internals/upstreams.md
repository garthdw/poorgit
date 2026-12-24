---
title: Upstreams
description: Pushing to upstreams that aren't stored locally, and showing divergence.
page_type: concept
weight: 100
---

# Upstreams

A local branch shows where it stands against its upstream, as lazygit has it, with `?` while the upstream isn't stored locally: its remote is a URL, as `gh pr checkout` leaves it.

While it is pushed, pulled or fast-forwarded, the branch shows that in cyan with a spinner in place of where it stands, as lazygit's `BranchStatus`: `Pushing`, `Pulling` or `Fast-forwarding`. While that waits for [the changes before it](core.md#changes), it shows `Queued` with no spinner, once it has waited 300 ms. Unlike lazygit, another can be started meanwhile. As lazygit's `WithInlineStatus`, this happens only if the first of the branches it changes is in sight in the local branches tab as it starts; otherwise the status shows in the footer for as long as it runs.

A remote being fetched shows `Fetching` after its branch count in the same way, as lazygit's `getRemoteDisplayStrings`, if it is in sight in the remotes tab, and a tag being pushed or deleted shows `Pushing` or `Deleting` before its message, as lazygit's `getTagDisplayStrings`, if it is in sight in the tags tab.

## Pushing

In the local branches tab, `P` pushes the selected branch, and `p` pulls it, unlike lazygit, where both act on the checked-out branch everywhere (`App::synced_branches`). With a range selected, `P` sends a push for each of its branches, which the [queue](core.md#changes) makes one after the other, so that each has its own lease, its own questions and its own failure. Those with nothing to ask are sent at once, and the popups of the others, which name their branch, open one by one. Closing one leaves only its branch out. git merges or rebases only into the checked-out branch, so pulling another one [fast-forwards](branches.md#fast-forwarding) it. A range that has the checked-out branch pulls that one and fast-forwards the others, or does nothing if one of them can't be fast-forwarded. `git push` alone pushes the checked-out branch, so poorgit names any other branch's remote and destination as `git push` would work them out if it were checked out: its upstream where it is fetched from the remote it is pushed to, and otherwise a branch of the same name. As `git push` does, it refuses an upstream of another name unless `push.default` is `upstream` (`Repo::refused_upstream`): a branch made from `origin/main` tracks it, and would otherwise be pushed to `main`. As the push names its branch, a question about forcing it still counts once another branch is checked out, and is dropped only if the branch is gone.

An upstream that isn't stored here is pushed to by its remote and full name, as `git push` refuses where the names differ; with `push.default=current`, or where the branch is pushed to another remote than it is pulled from, git decides. One that isn't a branch, such as `refs/pull/1/head`, takes no pushes, so poorgit asks for another.

Where the branch is behind its upstream, poorgit asks before it pushes, and forces the push only over the commit it had stored when it asked (`Upstream::push_replaces`). A plain `--force-with-lease`, as lazygit uses, takes whatever was fetched last, so a fetch in the background while the question is open would let the push replace commits nobody has seen. That commit is the one where the branch is pushed, which may not be its upstream, such as with `branch.<name>.pushRemote`. If none is stored there, the push isn't forced. If the remote has moved on by the time of the push, it is rejected, and poorgit asks again about what is there now.

Whether an upstream that isn't stored, or one just entered, has moved on is known only once it rejects a push. poorgit then asks, as lazygit does, before forcing it. Where lazygit uses plain `--force`, since a lease on a branch that isn't stored is always stale, poorgit finds the commit there with `git ls-remote` and leases that (`Repo::push`), so what is pushed there meanwhile isn't lost.

## Upstream options

`u` on a local branch opens lazygit's `viewUpstreamOptions`: see how it diverged from its upstream or its base branch (`Repo::base_branch`, [rebase.md](rebase.md)), unset its upstream (also one that is gone), set it, or reset or rebase onto it. As in lazygit, it is the checked-out branch that is reset or rebased, onto the selected one's upstream; unlike there, each item names the branch it changes. The last two open the menus of [resets](reset.md) and [rebases](rebase.md).

`u` on a remote branch makes it the checked-out branch's upstream, once confirmed.

git is given upstreams by their full names, so that no tag is taken for one.

## What a pull overwrites

`git pull` overwrites ignored files in its way, as [merges](merges.md) do. What it writes is known only once it has fetched, so poorgit runs the fetch by itself (`Repo::fetch_to_pull_command`), finds what merging or rebasing onto `FETCH_HEAD` would lose (`Repo::pull_losses`), asks if there is anything, and then runs `git pull`. That contacts the remote a second time. Credentials typed for the fetch are given to the pull too, except a one-time token.

Commits pushed between the two aren't looked at.

## Pulling a diverged branch

With neither `pull.rebase` nor `pull.ff` set, git refuses to pull a branch that has diverged from its upstream. lazygit shows git's error. poorgit tells it by the error's text (`Diverged`), as git has no exit code for it, and offers to pull again with `--no-rebase` or `--rebase`. It asks each time rather than writing to git's config.

## Divergence

How two branches diverged shows in place of the branches, as another branch's commits do (`View::BranchCommits`, [merges.md](merges.md#copying-and-pasting-commits)), with the same keys: first the commits only the other branch has (`↓`), then those only the selected one has (`↑`), under headings that stay where a side has none. Unlike lazygit, each side has its own limit, so that one with many commits doesn't hide the other's. A refresh keeps the same commits selected, as those fetched come in above the local ones.

A range that spans both sides shows only the selected commit's diff, since the sides have none in common.
