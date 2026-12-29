---
title: Merges, cherry-picks and reverts
description: Starting them, and telling which one is under way.
page_type: concept
weight: 80
---

# Merges, cherry-picks and reverts

poorgit starts these as lazygit does; continuing, skipping, aborting and resolving them is [conflicts.md](conflicts.md)'s. Each runs through `run_to_conflicts`, so one that stops for conflicts opens the conflicts menu, and they all run in English with `GIT_EDITOR=true`, keeping the messages git suggests.

Merges, cherry-picks and reverts overwrite ignored files in their way without a word, and unlike a checkout, git can't be told not to: `git merge --no-overwrite-ignore` counts only for a fast-forward. So poorgit first finds the files that the changes applied write, and asks about the ignored ones among them (`RepoMerge::losses`, `cherry_pick_losses`, `revert_losses`). For a merge those are the changes since the merge base, so a file that only the checked-out branch stopped tracking isn't asked about. A file that git would put elsewhere, as its directory was renamed, is found by merging the two without a working tree (`RepoMerge::written_elsewhere`), which needs git 2.38; cherry-picks and reverts don't foresee it.

## Merging

`M` on a local or remote branch asks the repository whether the checked-out branch can fast-forward to it, and which kind of merge is preferred (`git.merging.args`, then git's `merge.ff`), before opening lazygit's merge menu:

- A regular merge that fast-forwards where it can, first when that is preferred or possible; one with a merge commit, first otherwise. A fast-forward that can't be done is refused, naming both branches.
- A squash merge, left uncommitted or committed with `git.merging.squashMergeMessage`. Both are refused while there are staged changes: git would add the branch's to them where it can fast-forward, and they couldn't be told apart.

A squash merge under way is told by `SQUASH_MSG`, as lazygit tells it (`Operation::SquashMerge`), except where git wrote it for a squash that conflicts in a rebase, which lazygit takes for a squash merge too. git's `merge --continue` and `--abort` need the `MERGE_HEAD` it doesn't write, so it is continued by committing and aborted with `git reset --merge`. One left uncommitted isn't continued once its conflicts are resolved, since its changes alone were asked for.

## Copying and pasting commits

Enter on a local or remote branch or a tag shows its commits in place of the branches, as lazygit's sub-commits view (`View::BranchCommits`), the heads of the branches below it in a stack marked as in the commits panel, with their diff, or a range's, beside them; escape goes back. `C` in the commits, a branch's commits or the reflog copies the selected commits, or uncopies them where all are copied already, from one list at a time, since their order matters. Their hashes show in lazygit's cherry-pick colours, and the count, with its reset (`<ctrl+r>`, or escape once there is no range or subview to leave), where lazygit's information view shows modes. `V` cherry-picks them onto the checked-out branch, oldest first, with `--allow-empty --keep-redundant-commits`, and `-m1` if one is a merge. Once they land they are no longer marked, but can be pasted again; a copy after that starts afresh.

## Reverting

`t` reverts the selected commits, newest first, a merge against its first parent.

Pasting and reverting stash a dirty working tree first and pop it once done, as lazygit's do, but staging again what was staged. The core looks for changes as it starts (`stashed_around`), not going by the last refresh as lazygit does: where git finds nothing to stash, popping would take an older entry. Where it no longer applies, the changes come back unstaged, and the stash is kept only if it has staged changes that the files don't, which an alert says. Where they stop for conflicts, the stash is left for the user.

## A cherry-pick or revert under way

The commits panel lists the todos of a cherry-pick or revert of several commits above the rest, the last first, as lazygit's `getHydratedSequencerCommits` (`RepoOperation::sequencer_commits`): the one git stopped at is marked as the conflict if git started applying it, and left out once the user has committed it. A cherry-pick or revert of one commit has no todos, and its `CHERRY_PICK_HEAD` or `REVERT_HEAD` is the commit it stopped at.

## A cherry-pick or revert stopped before a commit

git stops a cherry-pick or revert of several commits before applying one that would overwrite an untracked file, say, writing no `CHERRY_PICK_HEAD` or `REVERT_HEAD`; only its todos are left in `.git/sequencer`. As `git status` does, poorgit takes the first of them to say what is under way (`RepoOperation::current`). `--continue` would then skip the commit git never applied, taking it for one the user committed, so before continuing, poorgit puts a copy of its todo in front for git to skip instead, as the fork of lazygit's `repeatCurrentSequencerTodo`, and takes it out again if git doesn't get that far. git tells the two apart by whether `HEAD` moved since it last tried a commit (`.git/sequencer/abort-safety`), and so does poorgit.
