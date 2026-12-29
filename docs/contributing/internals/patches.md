---
title: Custom patches
description: How a patch is held, and the steps that move it.
page_type: concept
weight: 50
---

# Custom patches

As lazygit's patch building: some of a commit's changes, taken out of it, moved into another commit or a new one, or applied to the working tree.

## Building one

In a commit's files (enter on a commit, a branch's commit, a reflog entry or a stash entry, whose files are those it changes from its first parent, leaving out a stash's untracked files as lazygit does), space puts the selected file, or a directory's files, or a range of them (`v`, or shift and an arrow), in the patch whole, or takes them out once all are in; `a` does so for every file. Enter goes into a file's diff, where space puts the selected lines in, or takes them out if the first of them is in, as staging does, and moves on to the next change; a commit's whole diff (`0` from the commits panel), or a reflog or stash entry's, takes lines the same way. The files show `●` (all in) or `◐` (some), and the diff a `✓` beside each row with a line in the patch, laid out a little narrower to make room.

A patch is of one commit: toggling another commit's changes asks to discard it first.

`poorgit_diff::CustomPatch` holds it as, per file, every change line but those toggled out, or only those toggled in, so that a whole file needs no reading of its diff. Each file's part is built from its diff in the commit by the same builder that stages lines ([architecture.md](../architecture.md)), reversed for `git apply --reverse`. A file the commit renamed is diffed along with its previous path, which `RepoDiffs::plain_of_commit` looks up in the commit once for the whole patch, so that its lines are numbered as in the rename the commit's diffs show, wherever they were taken from.

## Using it

`ctrl+p` opens lazygit's patch options: reset it, apply it (or in reverse) to the index and working tree, staging the files it touches first if they have changes, and, outside a rebase, for a patch built in the commits panel (as lazygit's `CanRebase`), remove it from its commit, move it into the index, into a new commit after or before its own, or into the commit selected in the commits panel; and copy it to the clipboard (`os.copyToClipboardCmd`, [Configuration](../../configuration.md)) as it would apply.

`d` in the focused diff of a commit, or of one of its files, takes the selected lines out of the commit, as the fork's `CommitDiffActions.DiscardSelection`: they make a patch of their own, which is removed from the commit as the menu does it. That resets the custom patch, as any rewrite of a commit by a patch does, so the question says so. It is refused where the menu wouldn't offer it: in a stash or reflog entry, another branch's commit, a range of commits, or while something is under way.

A move that would lose [staged changes](rebase.md#staged-changes) asks first. Each is a plan of `poorgit_git::PatchStep`s, as lazygit's `PatchCommands` take them: a rebase stopping at the commit, applying the patch in reverse, amending, continuing, then applying the diff from `HEAD` to the commit as it was. Moving it into an earlier commit makes the rebase pick a copy of its commit whose parent has the patch in it already, so git doesn't have to recognise it.

Moving it into the index stashes the changes to tracked files first, if there are any as it starts, and pops that entry by its commit, wherever it is in the stash by then: more may be stashed while conflicts are resolved. lazygit pops the newest.

If a step stops for conflicts, `RepoPatches::run_steps` leaves the steps still to take, which the session keeps, and continuing (`m`, or once the conflicts are resolved) takes them in place of `git rebase --continue`, as lazygit's `onSuccessfulContinue`. So does skipping the commit the rebase stopped at, unlike in lazygit; it is refused where the patch itself conflicts, which it would lose, and at the commit the patch is being moved into. Once the conflicts of that commit are resolved, git would go on past it, or drop it if nothing is left of it, so poorgit commits it itself. Commits a move to a newer one leaves empty are kept, as for a move to an older one, since that one may be among them. The steps belong to the rebase: they are forgotten once it ends or is aborted, but not as another operation conflicts or is aborted in it, such as a merge it is making again, unlike lazygit, as without them the patch would be lost once the rebase continues. A step that fails aborts the rebase the plan started; once continued, it is left to be taken again instead, such as where the conflicts weren't resolved yet.
