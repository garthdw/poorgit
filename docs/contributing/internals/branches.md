---
title: Branches
description: Checking out, deleting and fast-forwarding branches, also where other worktrees have them checked out.
page_type: concept
weight: 70
---

# Branches

`v`, or shift and an arrow, selects a range of local branches, or of a remote's branches, as in lazygit. Deleting (`d`), fast-forwarding (`f`), [pushing](upstreams.md#pushing) (`P`) and pulling (`p`) act on all of them; the other branch actions refuse a range.

## A branch's log

The log of the selected branch is git's `--pretty=medium`, with the graph of the commits panel beside it. lazygit v0.69.0 draws that graph too, but with the panel's columns, which leave out the messages. git prints no graph: it lists each commit's parents with it (`--parents`), and `LogGraph` in `poorgit-renderer` takes them out as it reads, and draws the lines from them. It holds a commit back until its `Author:` line, whose colour the commit's lines take. A line that wraps carries the graph on beside its later rows, as the row's `Margin` in `poorgit-term`, and its text lines up with where it started. It is still one row, so copying and searching take it as a whole. A graph that takes more than half of the pane is left out there.

The [log of all branches](../../using/branches.md#see-the-log-of-all-branches) looks the same, unless `git.allBranchesLogCmds` has commands for it. Then it shows whatever they print, git's graph included.

`Symbols` in `poorgit-graph` is what the graphs of commits and logs are drawn with, as `gui.commitGraphStyle` has it. For `auto`, `terminal.rs` in `poorgit-ui` asks the terminal before the UI starts to read keys: first for its name and version, then with the [Glyph Protocol](https://github.com/raphamorim/rio/blob/main/specs/glyph-protocol.md) whether it can draw the symbols. The names it knows are of terminals that draw them but have versions that can't say so. tmux answers with its own name, so it gets box drawing characters: the terminal outside it can be another each time it is attached.

## Checking out

Every checkout, from whichever panel, first focuses the local branches tab, closing a remote's branches, a branch's commits or a commit's files there, as lazygit's `CheckoutRef` does. A checkout of a local branch then shows `Checking out` on it, as a push does ([upstreams](upstreams.md)); any other shows it in the footer.

Where git refuses a checkout as it would overwrite changes to tracked files, poorgit asks to stash them, check out and pop them, as lazygit's `CheckoutRef` does, stashing them as `Auto-stashing changes for checking out <name>`. It stashes as undo does (`RepoStash::with_auto_stash`): only if nothing untracked would be lost, popping with `--index`, and saying where the changes are if they don't apply. lazygit recognises the refusal by git's English message, so checkouts run git in English.

git overwrites ignored files in the way of a checkout without a word. poorgit gives it `--no-overwrite-ignore`, so that it refuses and nothing is lost between looking and checking out. Only then does it find which files those are (`RepoLosses::checking_out`), to ask, and the answer checks out again with `--overwrite-ignore` if no more would be lost by now. git says everything that is in the way at once, so ignored files are asked about first, then changes to tracked files. Creating a branch from another does the same. Undoing a checkout doesn't ask, but fails with git's error.

Unlike lazygit, whose `notPulling` refuses it, space can check out another local branch while the checked-out one is pulled or fast-forwarded. The checkout [waits](core.md#changes) for the pull.

git refuses to check out a branch another worktree has checked out, so space on one offers to switch to that worktree instead, as lazygit does, or switches without asking with `gui.skipSwitchWorktreeOnCheckoutWarning`.

`c` checks out a branch, tag or commit by name, as lazygit's `checkoutByName`. A name that starts with a remote's, such as `origin/main`, is that remote branch, checked out as the local branch of its name if there is one, as space on a remote branch does, or else as a new one tracking it. A name that names nothing offers to create a branch of that name off the selected one; poorgit asks git whether the name resolves, where lazygit reads git's English error. `-` checks out what was checked out before: by its name if it was a local branch, else detached, as `git checkout -`.

A force checkout discards every change to tracked files (`RepoBranches::force_checkout`). lazygit asks before each one; poorgit lists what it would lose, as other checkouts do, and goes ahead if that is nothing.

## Moving commits to a new branch

`RebaseOp::MoveCommits` moves the commits that the checked-out branch has yet to push to a new branch, as lazygit's `MoveCommitsToNewBranch`, and takes the old one back to its upstream. The new branch starts where the commits are, or off the base branch, with the commits cherry-picked onto it. The commits are found as it starts, and a merge among them becomes one commit with what it merged.

lazygit resets the old branch hard while it is still checked out, stashing changes around that. poorgit checks out the new branch first, then moves the old one, which nothing has checked out by then. So a branch that stays on its commits changes no file and stashes nothing, and a name that git refuses leaves everything as it was.

## Deleting

`d` offers lazygit's menu: delete the selected branches (`c`), their remote branches (`r`) or both (`b`). Deleting them asks only as lazygit's "Force delete branch", if any has commits that neither `HEAD` nor its upstream has (`RepoBranches::is_merged`). The checked-out branch can't be deleted, alone or in a range, though its remote branch can.

Deleting remote branches asks first, then pushes `--delete` to each remote, a command for each, asking for credentials as fetching and pushing do. It is refused unless every branch has an upstream on a remote that isn't gone. Unlike lazygit, an upstream that is another local branch doesn't count: pushing `--delete` to `.` would delete that local branch. Deleting both asks first, then checks the local branches as deleting them does, asking again before anything is deleted, then deletes the remote branches, so that the local ones are kept if that fails, and then the local ones. `d` in a remote's branches deletes the selected ones from it.

A branch checked out in another worktree can't be deleted as it is, so deleting it, or both, offers lazygit's menu instead: remove the worktree, or detach it at the commit it is on, keeping its changes, then delete the branch. Unlike lazygit, which asks to delete such branches one by one, a range with several of them gets one menu, naming each branch and its worktree, that removes or detaches them all. Removing asks first about what it would lose for good, as removing a worktree from the worktrees tab does (`RepoWorktrees::losses`). Detaching is refused where a rebase or bisect is under way in one of the worktrees, as it would move the detached `HEAD` that belongs to it, as fast-forwarding is; removing is still offered. The merge check comes before any worktree is touched.

## Fast-forwarding

`f` brings the selected branches to their upstreams, as lazygit's `FastForwardBranches`: one fetch for each remote, then each branch is checked before any moves, so that one that can't be brought there leaves the others alone too. One that fails to move, as a worktree's changes can make it, doesn't stop the rest; their errors are shown together. An ignored file in the way of a branch that is checked out makes it fail too: git refuses when told to where the branch is behind, and poorgit looks for one first where the upstream was rewritten, as `git reset --keep` overwrites it. A range in which any branch has no upstream, one not stored locally, or only commits to push is refused as a whole.

After each fetch, `RepoSync::forward_behind` does this unasked for the branches that `git.autoForwardBranches` says, as lazygit's `AutoForwardBranches`: only those with nothing of their own, and none checked out here, or in a worktree with changes.
