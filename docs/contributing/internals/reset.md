---
title: Resetting and undoing
description: What a reset would lose, and how undo reads the reflog.
page_type: concept
weight: 60
---

# Resetting and undoing

`g` on a commit, branch, remote branch, tag or reflog entry offers a mixed, soft or hard reset to it, as lazygit's `CreateGitResetMenu`, and in the files panel, to the upstream of the checked-out branch. The menu says which branch it moves. Branches and tags are given to git by their full names, so that one isn't taken for the other.

`D` in the files panel opens lazygit's reset menu, for the whole working tree:

- Nuke working tree (`x`): a hard reset to `HEAD`, and untracked files are deleted. Uncommitted changes in submodules are stashed there, and the commits `HEAD` has for them checked out.
- Discard unstaged changes (`u`), to tracked files.
- Discard untracked files (`c`).
- Discard staged changes (`S`), leaving the unstaged ones. Where they are too close together in a file to tell apart, nothing is discarded.
- Soft, mixed and hard resets (`s`, `m`, `h`) to `HEAD`.

Commits that a reset drops from the branch stay in the reflog, and `z` brings them back, so they aren't asked about.

## What would be lost for good

`Repo::plan_reset` reads the repository again, as the panel's list may be out of date, and lists what a reset would lose (`DiscardLoss`), which is asked about before it changes anything, as for [discarding](files.md#what-would-be-lost-for-good):

- uncommitted changes, and untracked files. A mixed reset loses only those of a file that is staged and no longer on disk.
- untracked and ignored files that are in the way of files of the commit reset to, unless they are the same, and changes to assume-unchanged files. `git reset --hard` overwrites them, and lazygit doesn't ask.
- a merge, squash merge, cherry-pick or revert under way, which a reset ends. A rebase goes on from where it is reset to.

A reset never deletes a repository inside this one, a submodule or a linked worktree, as `git reset --hard` does where one is in the way of a file: that is refused. Ignored files stay unless they are in the way.

Unlike lazygit, discarding unstaged, untracked or staged changes asks first too, `submodule.recurse` is ignored, as it would lose the changes in submodules, and `u` leaves a file that is only intended to be added, which `git checkout` empties.

## Undoing

Undo is refused while a rebase, merge or the like is under way. Undoing a checkout checks out what was checked out before, stashing changes around it if git needs that. Undoing a commit is a soft reset, as in lazygit. Undoing a merge, cherry-pick, revert, pull or rebase is a hard reset to before it, with the changes to tracked files stashed around it. A `git pull --rebase` is one rebase, however it ended. Other branches that a rebase moved, as `rebase.updateRefs` has it, stay where they are.

The reflog doesn't record the mode of a reset, so `Step::ResetBack` tells it from the files that differ between the two commits, to undo a reset or to redo one or a commit:

- Where none of them is as the reset would have put it, and some still are as before it, the reset left them alone. Only `HEAD` and the index move, and later changes stay as they are.
- Where they are all as in one commit or the other, nothing can be lost, and it is a hard reset.
- Otherwise some have changed since, and it is refused, as those changes could conflict. `g` in the reflog resets there in the mode chosen.

lazygit's soft reset leaves the commits a hard reset dropped undone by staged changes.

A hard reset is refused where it, or stashing the changes first, would overwrite a file that git has no copy of. Changes that can't be put back after stay in the stash, and the error says so. What was staged is staged again, unless it no longer applies.
