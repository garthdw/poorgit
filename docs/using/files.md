---
title: Files
description: Stage, edit, stash and discard the changes in your working tree.
page_type: guide
weight: 10
---

# Files

Press `2` to focus the files panel. Select a folder to act on everything in it, or press `v` and move to select a range.

## Stage files

- Press `<space>` to stage the selection. Press it again to unstage.
- Press `a` to stage or unstage every file that the panel shows.

To stage part of a file, focus its [diff](diff.md).

## Edit and open files

- Press `e` to open the selected files in your editor.
- Press `o` to open a file or folder in its default program.

poorgit uses git's `core.editor`, then `$GIT_EDITOR`, `$VISUAL` and `$EDITOR`. To choose another, set [`os.editPreset`](../configuration.md#editor-and-programs).

## Stash changes

Press `s` to stash the changes to tracked files. Press `S` for more choices:

| Choice | Stashes | Leaves in place |
|--------|---------|-----------------|
| `a`: all changes | Changes to tracked files | Untracked files |
| `i`: all, and keep the index | Changes to tracked files | Staged changes, and untracked files |
| `U`: all, with untracked files | Every change | Ignored files |
| `p`: a snapshot | Every change | Everything |

Press `5` to focus the stash. Press `<space>` to apply an entry, `g` to pop it and `d` to drop it.

## Discard changes

Press `d` on a file, folder or range:

- `x` discards all of its changes, and deletes a new file.
- `u` discards the unstaged changes, and keeps the staged ones.

If that would lose something you didn't select, such as an ignored file in a new folder, poorgit lists it and asks. To discard everything at once, see [Undo and reset](undo-and-reset.md#reset-the-working-tree).

## Change the list

- Press `` ` `` to switch between a tree and a flat list.
- Press `-` to collapse every folder, and `=` to expand them.
- Press `/` to [filter by path](search.md).

## Worktrees and submodules

Press `]` in the files panel to reach its other tabs. In Worktrees, press `<space>` to switch to one, `n` to add one and `d` to remove one. In Submodules, press `<enter>` to open one, and `<esc>` to come back.
