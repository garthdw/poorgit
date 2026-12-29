---
title: Merge conflicts
description: How conflicts are found, resolved, staged and continued from.
page_type: concept
weight: 90
---

# Merge conflicts

When git stops a rebase, merge, cherry-pick or revert for conflicts, poorgit resolves them as lazygit does.

## The merge conflicts view

A file both sides changed or added (`UU`, `AA`) shows its conflicts in the main pane in place of a diff: the file as git wrote it, with the markers in red. Enter (or `0`) focuses it. Up and down select a hunk of the conflict (the current side, the base in the diff3 style, the incoming side), left and right go between conflicts, space keeps the selected hunk, `b` keeps both sides, `z` undoes a pick, `H` and `L` scroll sideways, `e` opens the editor at the conflict, and `o` the file in its default program. Resolving the last conflict goes back to the files.

The view is not drawn through a diff renderer: it is the file itself. Conflicts are found by their markers (`poorgit_git::find_conflicts`), as long as the file's `conflict-marker-size` attribute says, or git's 7. The status reads the attribute with gix for each conflicted file, as lazygit asks `git check-attr` for them all at once, and the size goes with the file to the view and to staging resolved files.

`M` resolves a whole file with `git merge-file --ours`, `--theirs` or `--union` from its three stages, read from the index and given to git as files, so that a git older than 2.43, which has no `--object-id`, can too; a file both sides added has an empty base. Or it runs `git mergetool` in the terminal. A file that `working-tree-encoding` has in UTF-16 can only be resolved that way or in an editor, as the view reads UTF-8.

A file that a side deleted or moved has no markers. As in lazygit, `space` or enter on it offers to keep or delete it, and so does `M`, as there is nothing to merge. Keeping it never stages its deletion: one gone from the working tree is restored. Deleting it leaves alone a directory or link that has taken its place.

Nor does git put markers in a file both sides changed but that it doesn't merge as text: a binary file, a link, one only whose mode differs, or one whose `merge` attribute says so. It leaves the current side there, which lazygit takes for resolved and stages, losing the incoming one. In poorgit it stays a conflict (`File::conflict_marker_size` is 0) until `space`, enter or `M` on it uses the current or incoming side, keeps the file as it is, or deletes it. Once a file has no markers, what git wrote to it (`AUTO_MERGE`) tells whether a custom merge driver had left any. A git older than 2.34 doesn't record that, so there such a file isn't staged until one of these is chosen.

Of a submodule's conflict, the menu stages the commit checked out in it, or removes the submodule where a side deleted it.

`ConflictPicker`, in `poorgit-core`, holds the file's conflicts, the hunk selected and what each pick replaced, for any frontend. `MergeView` adds where the TUI has scrolled to.

## Only the conflicted files

When a refresh first finds files with conflicts, the files panel shows only those, saying "(only conflicting)" on its top border, as lazygit's `DisplayConflicted` filter does. The desktop app's sidebar does the same, with a line above the files, and turns off Stage All, which would also stage the files left out and those still in conflict. A file whose conflicts are resolved stays shown, so that its diff can be checked while the others are worked on, and the filter goes once no file has conflicts. The file tree does this in `FileTree::refresh`, which leaves another `StatusFilter` that is set as it is. It keeps every file (`FileTree::files`); the filter only leaves some out of its rows.

## After resolving

With `git.autoStageResolvedConflicts` (the default), each refresh stages the conflicted files that no longer have markers, however they were resolved. Once the conflicts of an operation that stopped at poorgit's hand are all resolved, the session says so with `Event::ConflictsResolved`, and the TUI offers to continue it, as lazygit does. The desktop app [can't yet](desktop-app.md#what-it-cant-do-yet). Once that is confirmed, it asks git which files in the index have unstaged changes (`RepoWorkingTree::unstaged_files`), and offers to stage them first. Unlike lazygit, the question lists them, as they may have been changed before the operation began. Only the files it found then are staged; untracked files, submodules and files with conflicts again never are. Also unlike lazygit, that includes changes to a file the operation added, which a rebase won't continue over. These questions carry where the operation had stopped (`RepoOperation::stop`), so they close once a refresh finds it over, stopped elsewhere or with conflicts again. The session refuses the answer if that has happened since the refresh. `m` continues, aborts or skips by hand (see [rebase.md](rebase.md)).

A merge that conflicts as a rebase makes it again is aborted alone, as in lazygit, from the conflicts menu or `m`. That leaves the rebase stopped, to continue or abort. Continuing goes on without the merge, so the commits it merged are gone from the rebased branch; unlike lazygit, poorgit says so and asks first, both when it offers to continue and from `m` (`RepoRebase::aborted_merge`).

Aborting a merge, cherry-pick, revert or `git am` first discards, once confirmed, the unstaged changes of files that have staged ones too, as lazygit's `pathsToDiscardBeforeAbort`: git starts none of these over changes, so those were made since it stopped, and its abort, which keeps unstaged changes, fails over ones on top of staged changes it has to reset. A rebase's abort discards every change itself. Where a directory has taken the place of such a file, the abort is refused rather than deleting it.

Continuing, skipping and aborting overwrite ignored files too, so each asks about them first, as merges do (`RepoOperation::losses`). An abort writes the files that the side it goes back to has, and a rebase or sequence that goes on writes those of the commits it has left. A rebase's skip and abort are hard resets, so they also ask about edits to `assume-unchanged` files, which git doesn't show.
