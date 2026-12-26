---
title: Commits
description: Make commits, then reword, squash, reorder and rebase them.
page_type: guide
weight: 30
---

# Commits

## Make a commit

Press `c` in the files panel or the diff, type a summary, and press `<enter>`. Press `<tab>` in the popup to write a description.

- Press `C` to write the message in your editor.
- Press `w` to skip the `pre-commit` hook.
- Press `A` to amend the last commit with the staged changes.

A message that you cancel comes back the next time you press `c`.

Press `<ctrl+o>` in the popup for a menu that adds a co-author, clears the message, copies it or pastes one, or goes on with it in your editor.

## Change older commits

Press `4` to focus the commits panel, and select a commit. Press `v` and move to select several.

| Key | What it does |
|-----|--------------|
| `r`, `R` | Reword the commit, here or in your editor. |
| `s` | Squash it into the commit below, and keep both messages. |
| `f` | Squash it into the commit below, and choose which of the two messages to keep. |
| `d` | Drop it. |
| `A` | Amend it with the staged changes. |
| `a` | Change its author, or add a co-author. |
| `<ctrl+j>`, `<ctrl+k>` | Move it down or up. You can also drag it with the mouse. |
| `t` | Make a commit that reverts it. |

Each one is a git rebase, with your uncommitted changes stashed around it. If the rebase would lose a change, such as a staged one that you since changed on disk, poorgit asks first.

If git signs your commits, poorgit refuses those that stop the rebase to commit, such as rewording an older commit, because gpg couldn't ask for a passphrase. If yours doesn't need to ask, set `git.overrideGpg`.

## Use fixup commits

1. Stage the fix, and press `<ctrl+f>` in the files panel or the diff to select the commit it belongs to. poorgit finds the commit that last changed the same lines. If you staged nothing, it goes by all your changes, and stages them.
2. Press `F` to make a fixup commit for it.
3. When you are ready, press `S`. Press `b` to squash every fixup in the branch into its commit, or `a` for only those above the selected commit.

## Rebase step by step

1. Select a commit and press `e` to stop the rebase there, or press `i` to start one of the whole branch.
2. Mark the commits above with `s`, `f`, `d`, `e` or `p` (pick), and move them.
3. Press `m` and choose to continue, skip or abort. In a side panel with nothing else to close, `<esc>` also offers to abort.

To rebase onto another branch, see [Branches](branches.md#rebase-onto-a-branch).

## Copy a commit's details

Press `<ctrl+o>` to copy the hash of the selected commit to the clipboard, cut to 12 characters. To copy more or fewer, set [`git.truncateCopiedCommitHashesTo`](../configuration.md). Press `y` to copy the whole hash, or its message, web page, diff, author or tags.

Press `o` to open the commit's page on GitHub, or wherever `origin` is hosted.

## Change which commits are listed

Press `<ctrl+l>` in the commits panel to list the commits of every branch, change their order, or hide the graph. This lasts until you quit. To keep it, set [`git.log`](../configuration.md#commits-and-branches).

## List only the commits of a file or an author

Press `<ctrl+s>` to filter the log:

- In the files panel or in the files of a commit, choose **Filter by** and the path of the selected file or folder.
- In the commits panel, choose **Filter by** and the author of the selected commit.
- To type a path or part of an author's name or email address, choose **Enter path to filter by** or **Enter author to filter by**. Write the path relative to the top of the repository.

The filter follows a file to the names it had before it was renamed, and the diffs show only that file. It also applies to the commits of a branch that you open. The bottom line shows what you filter by.

To list all the commits again, press `<esc>`. The selected commit stays selected.

You can still drop, reword or copy the commits listed. To squash, fix up or move one, which depends on the commits next to it, poorgit asks you to stop filtering first.

## Find the commit that broke something

`git bisect` finds the commit that brought a bug by having you test a few of those in between.

1. Select a commit that has the bug, press `b`, and choose **Mark as bad**.
2. Select an older commit that doesn't have it, press `b`, and choose **Mark as good**. git checks out a commit halfway between the two, and poorgit selects it.
3. Test it, press `b`, and mark it as good or bad. If you can't tell, such as when it doesn't build, choose **Skip**.
4. Repeat until poorgit shows the commit that brought the bug, and offers to reset. That ends the bisect and checks out what you had before.

You can also press `b` on a branch, a tag, a commit of a branch or an entry of the reflog to mark the first two.

While you bisect, the commits panel marks each commit that you told git about, and the one to test as `current`. A `?` marks those that could still be the one. The others are ruled out.

To look for something other than a bug, such as when a test became slow, start with **Choose bisect terms** and name the two kinds of commit yourself.

If git can't check out the next commit because of your changes, commit or stash them. Then press `b` and choose **Check out current commit**.

To stop early, press `<esc>` in the commits panel, or choose **Reset bisect**.

## Check out a commit

Press `<space>` on a commit to check it out, or a branch that points at it. Press `n` to create a branch from it.

To move the commits that you haven't pushed to a new branch, press `N`. See [Branches](branches.md#move-commits-to-a-new-branch).

## Copy commits to another branch

1. Select the commits, and press `C`.
2. Check out the other branch.
3. Press `V` in the commits panel to cherry-pick them.

Press `<ctrl+r>` to forget the copied commits.

## Look inside a commit

Press `<enter>` on a commit to list its files. There you can:

- Press `c` to check out a file as it was in the commit.
- Press `d` to take its changes out of the commit.
- Press `<space>` to add it to a [custom patch](patches.md).
- Press `` ` `` to switch between a tree, a flat list and, with [semdiff](../semdiff.md) and its `fileOrderCommand`, dependency order: the code that the other changes use first, and tests last.

Press `T` to tag a commit.

### Generated files

The list marks generated files, such as lockfiles, with `generated`. poorgit leaves their changes out of the diff, and names them above it with how many lines changed. Press `<ctrl+g>` to show the changes, and again to hide them. They stay shown until you do so for another commit or pull request.

This applies to the files of a commit, a range of commits and a [pull request](pull-requests.md#go-through-its-files). The diff of a single commit in the commits panel, and your uncommitted changes, show everything.

A file is generated if it has the `linguist-generated` attribute, which GitHub reads too, or is a well-known lockfile, such as `Cargo.lock`, `package-lock.json` or `go.sum`. Set the attribute in `.gitattributes`:

```text
api/generated/** linguist-generated
Cargo.lock linguist-generated=false
```

poorgit reads the attributes from the commit you look at, so a pull request can mark its own files as generated.

## Work with stacked branches

With git's `rebase.updateRefs` on, a rebase also moves the branches in the middle of your stack. A cyan `*` marks the newest commit of each one. When you move a commit past a mark, it joins the branch on the other side.
