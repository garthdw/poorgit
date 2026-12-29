---
title: The files panel
description: Staging, stashing and discarding, and what is checked before a file is deleted.
page_type: concept
weight: 20
---

# The files panel

`v`, or shift and an arrow, selects a range of files and directories, as in the commits panel. Only staging, discarding and editing act on several; enter, opening and the merge conflict options, which lazygit offers for several files too, refuse a range. A refresh, or collapsing or expanding directories, ends a range that would then select other files, so that nothing is done to one that wasn't chosen.

## A directory's diff

The unstaged diff of a directory shows its untracked files as new files, where lazygit's `git diff -- <directory>` leaves them out. git has no diff of both, so `Commands::unstaged_diff_command` copies the index, adds the untracked files to the copy with `--intent-to-add`, and diffs against the copy through `GIT_INDEX_FILE`. The repository's own index isn't touched. The copy goes once the render stops, as the core keeps it beside the render (`render::Running`). A file's diff needs no copy, nor does a directory without untracked files.

## Staging

`space` stages the selected files and directories, or unstages them once they have nothing left to stage, and `a` does so for every file shown, as lazygit's. It works for what the diff can't stage: untracked files in a directory, and binary, empty and mode-only changes. Conflicts that aren't resolved are refused. Repositories inside this one are left out, and of a submodule, only a new commit can be staged.

Unlike lazygit:

- Only the files shown are staged or unstaged, not ones made since, nor those the panel leaves out while it shows only the conflicted files.
- A repository inside this one doesn't stop the other files from being staged.
- Unstaging a rename unstages both its paths.
- Unstaging a deleted file is refused where that would unstage files in a directory that took its place, unless they are unstaged too, as the index can't hold both.
- Unstaging everything keeps a merge under way, which a plain `git reset` ends.
- A conflict over a deleted or moved file is never staged along with others, which would resolve it unasked.

The panel's list may be out of date, so the status of the files shown is read again first (`RepoWorkingTree::changes_to`), and decides which it is (`RepoWorkingTree::stageable`). Each file is given to git by its own path, as a directory's would take in files made since. Git takes many paths slowly: adding 1,000 files takes 0.3 seconds, and 20,000 take 7. `git update-index` is faster, but on a file system that ignores case it would add a directory renamed in case alone as another.

## Filtering by status

`FileTree::set_status_filter` shows only the staged, unstaged, tracked, untracked or conflicted files, as lazygit's display filters. [Conflicts](conflicts.md#only-the-conflicted-files) set the last themselves, unless another is set. A file that is staged but not committed yet counts as tracked, as in lazygit. Where `status.showUntrackedFiles` is `no`, the untracked filter shows nothing, while lazygit's lists them for it.

## Ignoring files

`RepoWorkingTree::ignore` adds a file or directory to the root `.gitignore`, or to `info/exclude`, as lazygit's `i`. Unlike lazygit:

- The pattern is anchored to the root, and what git takes for a wildcard in it is escaped, so that it ignores nothing else.
- A tracked file is taken out of the index first, with `git rm --cached`. That is refused where the staged version is neither what is on disk nor in `HEAD`, as it would be lost.

## Editing and opening

`e` opens the selected files in the editor (`os.edit`, [Configuration](../../configuration.md)), leaving out directories. As in lazygit, a deleted file opens too, for the editor to make anew; a commit's files ([commit-files.md](commit-files.md)) open only if they exist.

`o` (`universal.openFile`) opens the selected file or directory in its default program (`os.open`), in a commit's files and the merge conflicts view too. A range is refused, as lazygit's.

In a focused diff, the working tree's or a commit's, `e` opens the selected row's file at its line (`os.editAtLine`), or at no line from its header. The line is followed to where it is now, as for an edit link ([diff-renderers.md](diff-renderers.md#links)).

## Stashing

`s` stashes the changes to tracked files, asking for a message, and `S` opens lazygit's stash options menu:

- Stash all changes (`a`), as `s` does. Untracked files stay.
- Stash all changes and keep index (`i`): the staged changes are stashed, but stay in place too. Unstaged ones are only in the stash, and untracked files aren't stashed.
- Stash all changes including untracked files (`U`). Ignored files and repositories inside this one stay.
- Stash a snapshot of all changes, leaving them in place (`p`), which lazygit doesn't have: the same entry as `U` makes, but the index and working tree aren't touched. Git has no command for it, so `RepoStash::push` adds the untracked files to what `git stash create` makes. As the changes are still there, popping it is for once they are discarded.
- Stash staged changes (`s`) and stash unstaged changes (`u`). Untracked files stay. The staged ones are refused, leaving nothing in the stash, where they can't be told from the unstaged ones in a file. A staged deletion of a file still on disk, as ignoring a tracked file leaves it, is stashed too, and the file stays. git and lazygit fail over it, and leave an entry behind. lazygit commits the staged changes while it stashes the unstaged ones, which moves the branch and runs hooks. `RepoStash::push_unstaged` makes that commit with `git commit-tree` instead, as the entry's base, so nothing else sees it.

Applying or popping an entry first asks about the ignored files that it would overwrite, as [merges](merges.md) do (`RepoStash::losses`): the files the entry changed. git itself refuses to put its untracked files over others.

Stashing ends in a hard reset, so it first asks about what that loses and the entry doesn't keep (`RepoStash::push_losses`): a merge, cherry-pick or revert under way, which git ends without a word, edits to `assume-unchanged` files, and what has taken the place of a tracked file, such as an ignored directory. A snapshot resets nothing, nor does stashing the unstaged changes, and stashing the staged ones only resets the index.

Unlike lazygit's, `s` is refused where only untracked files have changed, which git would stash nothing of.

## Discarding changes

`d` on files and directories opens lazygit's discard menu:

- Discard all changes (`files.confirmDiscard`, `x`): a file goes back to `HEAD`, out of the index too; a new one is deleted; a rename goes back both ways; a file both sides added keeps the current side, and one deleted on the current side and changed on the other is deleted, as lazygit's `DiscardAllDirChanges`. Directories a discarded directory is left with empty go too.
- Discard unstaged changes (`u`), offered where the selection has staged changes and unstaged ones, and no conflicts: a file goes back to the index, and an untracked one is deleted.

`Repo::plan_discard` works out what happens to each file before `carry_out` touches any, so that a discard is refused as a whole, and what it deletes never depends on what its earlier steps left on disk. Restoring a file never deletes what has taken its place, such as a directory of the same name, unless that is discarded too; git would. Nor does it overwrite a skip-worktree or assume-unchanged file, whose edits git hides: that is refused. Only the index entry of a skip-worktree file that isn't on disk is reset.

On macOS, `core.precomposeUnicode` has git compose the accents of the names it finds on disk and is given as arguments, but not of those in the index. So it lists a file committed with decomposed accents as untracked too, and doesn't find it by its name. `RepoWorkingTree::status` leaves out the untracked one, `stage_all` excludes it, and commands on such paths run with the setting off (`as_spelled`). A directory listed as untracked that has such files in it isn't discarded, as that would delete them.

A submodule offers to stash its uncommitted changes, untracked ones too, and check out the commit the repository has for it, as lazygit's `ResetSubmodule`. A linked worktree offers to remove it, as `d` in the Worktrees tab does. With other files selected, either is refused.

A squash merge whose changes are all discarded would be kept under way by its `SQUASH_MSG`, giving the next commit its message, so the session aborts it on the refresh after discarding everything, as lazygit's `AbortSquashMergeIfNoChangesAreLeft`.

### Lines of a diff

`d` in a focused diff of the working tree discards the selected lines, as the fork's `WorkingTreeDiffActions.DiscardSelection`: a patch of them, built as for staging, is applied to the working tree in reverse. In the staged pane it does what `space` does. It goes by lines under every renderer, as `entityStageCommand` and `entityPatchCommand` only work on the index.

Where every line of a file is selected, git's own diff is reversed instead, which deletes a new file and restores a deleted one with its mode. lazygit leaves a new file empty. Restoring only some lines of a deleted executable loses its mode, as in lazygit.

The patch is found before asking (`DiscardLoss::Lines`) and again once confirmed. With `gui.skipDiscardChangeWarning` it is discarded without asking. If it is different by then, nothing is discarded: the lines are known by their numbers, which other changes may have taken. One patch holds every file's lines, so if a file has changed, none is touched. A submodule's are refused, as git would try to delete its directory.

### What would be lost for good

Nothing is deleted unless it was selected, or listed in a question answered yes. So the plan has what deleting directories would lose besides the changes shown (`DiscardLoss`), and discarding asks before it loses any, as lazygit's `confirmDiscardingNestedRepositories`, and removing a worktree does likewise:

- a repository's history, where its git dir would be deleted too, be it bare or kept beside its working tree.
- the uncommitted changes of a repository whose git dir is elsewhere.
- what git prunes once a linked worktree is gone: the commits it has checked out that are on no branch or tag, and its submodules' history. lazygit doesn't ask about these.
- ignored files, such as `.env`, in such a repository, or in an untracked directory listed as a whole, as `status.showUntrackedFiles=normal` has them. lazygit doesn't ask about these.

A removed submodule keeps its git dir in the repository's, so its history isn't lost. Where the check fails, nothing is discarded. Confirming accepts only what was listed: anything more to lose by then is asked about again. The question waits for a popup opened while it was checking ([popups.md](popups.md)).
