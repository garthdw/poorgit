---
title: A commit's files
description: Checking out, discarding and editing the files of a commit.
page_type: concept
weight: 40
---

# A commit's files

Enter on a commit, a branch's commit, a reflog entry or a stash entry shows the files it changes from its first parent, as lazygit's commit files panel. `v`, or shift and an arrow, selects a range of them, as in the files panel. A commit that is amended while its files are shown, as poorgit also does to reword it, discard from it or take a patch out of it, has them read again. Which commit it became is what git's reflog of `HEAD` records of the amending (`amended_versions`), on the branch it was opened from; a repository with a reftable doesn't give it. A commit that was only rebased onto others isn't followed, as nothing there says which it became: its files stay as they were, and discarding from it is refused. Its custom patch is kept if it is still of the same changes; otherwise it is reset, with a notice.

Space and `a` build a custom patch from them ([patches.md](patches.md)).

## Dependency order

The files of a commit or a pull request have a third layout, `Layout::Ordered`, with a renderer that has a `fileOrderCommand`: a flat list in the order it gives. It is a list, as a tree can't show that order: files that belong apart can share a directory. `App::commit_layout` holds the layout last chosen, for the next commit or pull request.

`OrderFiles` asks for the order only once it is to be shown, as it can take far longer than listing the files. Until `FilesOrdered` answers, the files are in path order and the title doesn't say "by dependency". `FileOrders`, in the core, keeps each order by the hashes it is between, which fix it. The selected path stays selected, but a selection still on the first row stays there, so that reading starts from the first file. If the command fails, its error shows and the files stay in path order.

The desktop app also has this layout for uncommitted changes. No hashes fix their order, so it isn't in `FileOrders`: the bridge asks for it on every refresh, and once more if a refresh comes while it waits. The TUI leaves it out, as rows would move while files are edited.

## Checking out

`c` (`commitFiles.checkoutCommitFile`) has the selected file be as it is in the commit, in the index too, or every file the commit has in the selected directory, whether or not it changes them, as `git checkout <commit> -- <path>`. As in lazygit it is refused where there are changes to them. `Repo::checkout_losses` also finds what git would overwrite without a word, which lazygit doesn't: untracked and ignored files, and changes to files that are assume-unchanged or skip-worktree. Those are asked about first, as discarding asks ([files.md](files.md)). Where a directory has taken the place of a file, or a file that of a directory, it is refused unless git has a copy of all it would delete. A submodule's commit is checked out in the index alone.

## Discarding

`d` takes the changes to the selected files out of the commit, by a rebase that stops at it, has those files be as in its first parent, amends it and continues, as lazygit's `DiscardOldFileChanges`. It is for the current branch's commits, outside a merge or rebase, and stops for conflicts as any rebase does. The custom patch is reset, unless nothing was discarded.

`Repo::discard_steps` are steps as a custom patch's ([patches.md](patches.md)), so one that fails aborts the rebase, where lazygit leaves it stopped. The files go back in a temporary index first, which fails rather than discard others too, such as a file added where a directory was. Uncommitted changes are stashed by the rebase, as in any; but git overwrites an ignored file, such as `.env`, with one that a commit the rebase goes through deleted, and a directory of ignored files, nested repositories or a submodule with uncommitted changes likewise. `--autostash` deletes what has taken the place of a tracked directory, or a directory that of a tracked file, and forgets what is staged of a file that has changed on disk since. `Repo::rebase_losses` finds all these, and they are asked about first; lazygit loses them. An untracked file in the way that isn't ignored is refused, as git would unless an older `.gitignore` has it ignored.

## Editing and opening

`e` opens the selected files in the editor (`os.edit`, [Configuration](../../configuration.md)), leaving out directories, and files that aren't in the working tree. Those of a branch that another worktree has checked out open from there, unless its directory is missing, as lazygit's `otherWorktreeOfDiff`. `o` opens the selected file or directory in its default program (`os.open`) from the same place.
