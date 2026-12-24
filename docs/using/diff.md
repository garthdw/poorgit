---
title: The diff
description: Stage and discard lines and hunks from the diff, and change how it looks.
page_type: guide
weight: 20
---

# The diff

The diff of the selected file shows its unstaged and staged changes in a pane each.

## Stage lines and hunks

1. Press `0` to focus the diff.
2. Select what to stage:
   - Press `<up>` and `<down>` to move, or `<left>` and `<right>` to go from hunk to hunk. In a hunk taller than the pane, `<up>` and `<down>` scroll to its end before they go on to the next.
   - Press `a` to switch between selecting hunks and lines.
   - Press `v`, or `<shift+down>`, to select a range.
3. Press `<space>` to stage it.

Press `<tab>` to go to the staged pane, where `<space>` unstages. You can commit with `c` without leaving the diff.

When the panes are one above the other, the one with focus is twice as tall as the other by default. The staged pane is never taller than its changes need. To keep the panes the same height, turn off [`gui.expandFocusedMainPane`](../configuration.md#panels-and-layout).

## Discard lines and hunks

Press `d` to discard what you selected from the file on disk. Git has no copy of it, so poorgit asks first. To stop it asking, set [`gui.skipDiscardChangeWarning`](../configuration.md#questions-to-skip).

Discarding every line of a new file deletes it, and discarding every line of a deleted one restores it. In the staged pane, `d` unstages, as `<space>` does.

In the diff of one of your branch's commits, `d` takes the selected lines out of the commit. This rewrites the commit and those after it. If a later commit changes the same lines, [resolve the conflicts](conflicts.md) and continue.

## Copy lines

Press `<ctrl+o>` to copy the selected lines to the clipboard, as they are in the file and not as the renderer draws them. If you selected both added and deleted lines, each keeps its `+` or `-`. If the selection has a header in it, or lines of several hunks or files, poorgit copies a patch that `git apply` can read.

## Stage by function

With semdiff, you can also [stage functions and statements](../semdiff.md).

To tell a coding agent about the selected lines, press `t`. See [Comments to agents](agents.md).

## Move between files

Select a folder to see the diff of everything in it. Press `n` and `N` in the diff to go to the next and previous file.

## Open the line in your editor

Press `e` to open the file at the selected line. In the diff of an old commit, poorgit finds where the line is now.

## Open the diff in another tool

Press `<ctrl+t>` in a side panel to open the diff that it shows with [`git difftool`](https://git-scm.com/docs/git-difftool), which starts the tool that `diff.tool` names in git's config. For example, to use VS Code:

```sh
git config --global diff.tool vscode
git config --global difftool.vscode.cmd 'code --wait --diff "$LOCAL" "$REMOTE"'
```

A file opens on its own. A folder or commit opens as two folders to compare, which not every tool can. For a file with staged and unstaged changes, you get the unstaged ones. For a branch or tag, you get the differences between it and your files.

## Compare two commits

You can compare any two commits, branches, tags, stash entries or reflog entries:

1. Select one of them, then press `W` and choose **Diff**. For a branch, the menu offers its upstream too. To compare with something that isn't in a list, such as `HEAD~3`, choose **Enter ref to diff**.
2. Select the other in any panel. The diff shows what changes from the first to the second, and the bottom line names the first.
3. To see the files between two commits, press `<enter>` on the second commit.
4. To compare the other way round, press `W` and choose **Reverse diff direction**. To stop, press `<esc>`.

If you compare with a branch, the diff follows the branch when it moves.

You can't build a custom patch or discard changes from a comparison. The files panel goes on showing your uncommitted changes.

## Change how it looks

| Key | Effect |
|-----|--------|
| `\|` | Use the next [diff renderer](../diff-renderers.md). |
| `{`, `}` | Show less or more context. |
| `<ctrl+w>` | Ignore whitespace, or stop ignoring it. Staging or discarding lines still keeps the whitespace around them. |
| `H`, `L` | Scroll sideways, when `gui.wrapLinesInDiffView` is off. |

If the renderer can't tell poorgit what its rows stand for, poorgit shows git's own diff while the pane has focus. To pick another renderer for that, set `git.focusedDiffRenderer`.
