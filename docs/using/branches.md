---
title: Branches
description: Check out, push, pull, rebase, merge and delete branches.
page_type: guide
weight: 40
---

# Branches

Press `3` to focus the branches panel. Its tabs hold local branches, remotes, tags and the open [pull requests](pull-requests.md#review-a-pull-request).

## Check out a branch

- Press `<space>` to check out the selected branch.
- Press `c` to type the name of a branch, tag or commit.
- Press `-` to go back to the previous one.
- Press `n` to create a branch from the selected one.
- Press `F` to check it out and discard your changes to tracked files. poorgit lists what you would lose and asks first.

Press `<ctrl+o>` to copy the name of the selected branch or tag to the clipboard.

If your changes are in the way, poorgit offers to stash them, check out and put them back. If an ignored file is in the way of one that the branch has, poorgit names it and asks before git overwrites it. If another worktree has the branch checked out, poorgit offers to switch to that worktree.

To check out a remote's branch, go to the Remotes tab, press `<enter>` on the remote, and press `<space>` on the branch.

To check out a commit, or a branch at it, press `<space>` in the commits panel. Press `n` there to create a branch from the selected commit.

## Move commits to a new branch

If you committed to the wrong branch, press `N` in the branches or commits panel to move the commits that you haven't pushed to a new branch. Choose whether the new branch starts from the base branch, the closest of `git.mainBranches`, or stays on top of the current one. The old branch goes back to its upstream, so it needs one.

## Push and pull

Press `P` to push the current branch, and `p` to pull it. In the branches panel, they act on the selected branch instead; pulling one that isn't checked out fast-forwards it. Beside each branch, arrows count the commits to push (`↑`) and to pull (`↓`).

To push several branches, select a range of them with `v` and press `P`. poorgit pushes each on its own, one after the other. If some need an answer first, such as whether to force the push, it asks about each in turn and pushes the others meanwhile. Press `<esc>` to leave one out. `p` on a range pulls the current branch, and fast-forwards the others.

You don't have to wait for one push, pull or fetch before you start the next. They run one after the other, and a branch shows `Queued` until its turn comes.

- If the remote has commits that you don't, poorgit asks before it forces the push.
- If a branch tracks one of another name, such as a `topic` made from `origin/main`, poorgit doesn't push it there, as git doesn't. Unset its upstream to push it to a branch of its own, or set `push.default` to `upstream` in git's config to allow it.
- If you and the remote both have new commits, poorgit asks whether to merge or rebase when you pull. To stop it asking, set `pull.rebase` in git's config: `false` to merge, `true` to rebase.
- Press `f` to fast-forward the selected branches without checking them out.
- Press `f` in the files panel to fetch. poorgit also fetches every minute.

## Choose the upstream

Press `u` on a local branch to set or unset its upstream, to see how the two differ, or to reset or rebase onto it.

## Rebase onto a branch

Press `r` on a branch to rebase the current branch onto it. The menu offers:

- A simple rebase.
- An interactive one, which stops first so that you can [change the commits](commits.md#rebase-step-by-step).
- A rebase onto the base branch, the closest of `git.mainBranches`.

To rebase only the newest commits, first press `B` on the newest commit to leave behind.

## Merge a branch

Press `M` on a branch to merge it into the current branch. The menu offers a fast-forward, a merge commit, and a squash merge that commits or that leaves the changes for you to commit.

## Delete branches

Press `d` and choose to delete the local branch, the remote one or both. Select a range to delete several. poorgit asks first if a branch has commits that aren't in `HEAD` or its upstream.

## See a branch's commits

Press `<enter>` on a branch or tag to list its commits, and `<esc>` to go back.

## See the log of all branches

Press `1` to focus the status panel, then `a`. The log stays in the main pane until you focus another panel.

To show the output of git commands of your own instead, set [`git.allBranchesLogCmds`](../configuration.md#commits-and-branches). With several commands, `a` goes to the next and `A` to the previous one:

```yaml
git:
  allBranchesLogCmds:
    - git log --graph --all --color=always --oneline --decorate
    - git log --all --color=always --since=1.week --stat
```

To see it whenever the status panel has focus, set [`gui.statusPanelView`](../configuration.md#panels-and-layout) to `allBranchesLog`.
