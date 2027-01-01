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

The files of a commit or a pull request have a third layout, `Layout::Ordered`, with a renderer that has a `fileOrderCommand`: a flat list in the order it gives. It is a list, as a tree can't show that order: files that belong apart can share a directory. `CommitLayout`, in the core, holds the layout last chosen, for the next commit or pull request. Until one is chosen, it is `Layout::Ordered` if a renderer gives an order.

`OrderFiles` asks for the order only once it is to be shown, as it can take far longer than listing the files. Until `FilesOrdered` answers, the files are in path order and the title doesn't say "by dependency". `CommitLayout` keeps each order by the hashes it is between, which fix it. The selected path stays selected, but a selection still on the first row stays there, so that reading starts from the first file. If the command fails, its error shows and the files stay in path order.

Uncommitted changes have this layout too, but only once it is chosen, as their rows move while files are edited. No hashes fix their order, so `WorkingTreeFiles` in the core has it asked for on every refresh, and once more if a refresh comes while it waits. It reports the same failure only once, rather than on every refresh. In the TUI the selected path stays selected even on the first row, unlike in a commit: the order may come just before a key that stages or discards what is selected.

### The diff of every file

A `DiffRequest` that is `in_order` has its files in that order too, which git's `-O` gives it. `OrderFile` escapes the paths, as each line of git's order file is a pattern. The desktop app asks for it whenever it lists the files by dependency, and the TUI for the whole diff of a pull request. The TUI's commits panel doesn't: moving through commits would run the command for each. Its ordered list has no row for every file, so no whole diff is ever beside it.

The diff and the list ask for the order at the same time, and the session runs the command once for both (`Diffs::order_between`). `Diffs::start_in_order` waits for it for `ORDER_WAIT`, which is long enough for semdiff to order most changes. After that the diff goes ahead by path, as the command has no time limit, and `OrderReady` tells the frontend once the order is known. The frontend renders the same request again only if the diff is still at its top with nothing selected, as anything else would move what is being read. The TUI's diff pane selects its first change as it takes focus, which doesn't count.

Uncommitted changes don't wait: they are in the order that `OrderUncommittedFiles` found last, and the desktop app draws them again when a new one changes its list.

## Generated files

`RepoHistory::mark_generated` says which files are generated, by the `linguist-generated` attribute, or by name for lockfiles without it. It reads the attributes from an index made of the commit's tree, as a pull request's commit is seldom checked out. On a repository of 6,000 files that takes 6 ms, however many of them changed.

A `DiffRequest` between commits with `hides_generated` leaves those files out. The session finds them (`Diffs::hidden_in`), gives git the paths of the others, and writes a notice of those left out above the diff, as it does a log's header. The text of `hides_generated` ends the notice's first line, as only the frontend knows its keys. The files of the last range are kept, so moving through them reads them once.

- **A commit in the commits panel** (`Source::Commit`) isn't covered, as moving through commits would look for the files of each.
- **The desktop app** has a Show Generated checkbox above the diff, which goes back to off for the next commit, branch or pull request (`PoorgitModel.showsGenerated`). Going to a comment on a generated file turns it on, as the diff has no row for it otherwise.
- **`<ctrl+g>`** in the TUI keeps the range whose generated files are shown (`Diffs::generated_shown` in `poorgit-ui`), so another starts with them left out.

## Checking out

`c` (`commitFiles.checkoutCommitFile`) has the selected file be as it is in the commit, in the index too, or every file the commit has in the selected directory, whether or not it changes them, as `git checkout <commit> -- <path>`. As in lazygit it is refused where there are changes to them. `RepoCommitFiles::checkout_losses` also finds what git would overwrite without a word, which lazygit doesn't: untracked and ignored files, and changes to files that are assume-unchanged or skip-worktree. Those are asked about first, as discarding asks ([files.md](files.md)). Where a directory has taken the place of a file, or a file that of a directory, it is refused unless git has a copy of all it would delete. A submodule's commit is checked out in the index alone.

## Discarding

`d` takes the changes to the selected files out of the commit, by a rebase that stops at it, has those files be as in its first parent, amends it and continues, as lazygit's `DiscardOldFileChanges`. It is for the current branch's commits, outside a merge or rebase, and stops for conflicts as any rebase does. The custom patch is reset, unless nothing was discarded.

`PatchStep::discarding_files` are steps as a custom patch's ([patches.md](patches.md)), so one that fails aborts the rebase, where lazygit leaves it stopped. The files go back in a temporary index first, which fails rather than discard others too, such as a file added where a directory was. Uncommitted changes are stashed by the rebase, as in any; but git overwrites an ignored file, such as `.env`, with one that a commit the rebase goes through deleted, and a directory of ignored files, nested repositories or a submodule with uncommitted changes likewise. `--autostash` deletes what has taken the place of a tracked directory, or a directory that of a tracked file, and forgets what is staged of a file that has changed on disk since. `RepoLosses::taking_back` finds all these, and they are asked about first; lazygit loses them. An untracked file in the way that isn't ignored is refused, as git would unless an older `.gitignore` has it ignored.

## Editing and opening

`e` opens the selected files in the editor (`os.edit`, [Configuration](../../configuration.md)), leaving out directories, and files that aren't in the working tree. Those of a branch that another worktree has checked out open from there, unless its directory is missing, as lazygit's `otherWorktreeOfDiff`. `o` opens the selected file or directory in its default program (`os.open`) from the same place.
