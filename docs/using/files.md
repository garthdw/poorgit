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

## Copy a path or diff

Press `<ctrl+o>` to copy the path of the selected file or folder to the clipboard. Press `y` to copy its name, full path or diff, or the diff of all files. In the files of a commit or pull request, you can also copy the file as the commit has it.

## Stash changes

Press `s` to stash the changes to tracked files. Press `S` for more choices:

| Choice | Stashes | Leaves in place |
|--------|---------|-----------------|
| `a`: all changes | Changes to tracked files | Untracked files |
| `i`: all, and keep the index | Changes to tracked files | Staged changes, and untracked files |
| `U`: all, with untracked files | Every change | Ignored files |
| `s`: staged changes | Staged changes | Unstaged changes, and untracked files |
| `u`: unstaged changes | Unstaged changes to tracked files | Staged changes, and untracked files |
| `p`: a snapshot | Every change | Everything |

Press `5` to focus the stash. Press `<space>` to apply an entry, `g` to pop it and `d` to drop it.

## Ignore files

Press `i` on a file or folder to have git ignore it. Press `i` again to add it to `.gitignore`, which you commit, or `e` to add it to `.git/info/exclude`, which only this repository on your computer uses. If git tracks the file, poorgit asks first, then stops tracking it. The file stays on disk.

## Discard changes

Press `d` on a file, folder or range:

- `x` discards all of its changes, and deletes a new file.
- `u` discards the unstaged changes, and keeps the staged ones.

If that would lose something you didn't select, such as an ignored file in a new folder, poorgit lists it and asks. To discard everything at once, see [Undo and reset](undo-and-reset.md#reset-the-working-tree).

## Change the list

- Press `` ` `` to switch between a tree, a flat list and, with [semdiff](../semdiff.md) and its `fileOrderCommand`, dependency order: the code that the other changes use first, and tests last. Files move in this list as you edit, but the selected file stays selected. New files that git doesn't track yet are at the end.
- Press `-` to collapse every folder, and `=` to expand them.
- Press `/` to [filter by path](search.md).
- Press `<ctrl+b>` to show only the files that are staged, unstaged, tracked or untracked. Press `r` in the menu to show all of them again.

## Worktrees and submodules

Press `]` in the files panel to reach its other tabs. In Worktrees, press `<space>` to switch to one, `n` to add one and `d` to remove one. In Submodules, press `<enter>` to open one, and `<esc>` to come back.

### Change submodules

In the Submodules tab:

- Press `n` to add a submodule. poorgit asks for its URL, name and path, then clones and stages it.
- Press `u` to check out the commit that your repository has for the submodule. This clones the submodule first if you don't have it yet.
- Press `e` to change its URL. Stage `.gitmodules` afterwards.
- Press `d` to remove it. This deletes its history too, so poorgit asks first. git refuses while `.gitmodules` has unstaged changes.
- Press `b` for a menu that acts on every submodule: initialise, update, or empty their folders. poorgit asks before it empties a folder with uncommitted changes.

If you only want git to know where a submodule comes from, without cloning it, press `i`.
