---
title: Merge conflicts
description: Resolve the conflicts of a merge, rebase, cherry-pick or revert, then continue or abort it.
page_type: guide
weight: 60
---

# Merge conflicts

When git stops for conflicts, the files panel shows only the files that have them.

## Resolve a file

1. Select the file, and press `<enter>` to focus its conflicts.
2. Press `<up>` and `<down>` to select a side, and `<left>` and `<right>` to go between conflicts.
3. Press `<space>` to keep the selected side, or `b` to keep both. Press `z` to take it back.

Press `e` to resolve the conflict in your editor instead.

To resolve a whole file at once, press `M` in the files panel. You can use one side, use both, or open git's merge tool.

Some conflicts have no sides to pick from, such as a deleted file or an image. Press `<space>` on the file to choose what to keep.

## Continue

Once you resolve the last conflict, poorgit stages the files and offers to continue. To decide yourself, press `m` and choose to continue, skip or abort. In a side panel with nothing else to close, `<esc>` also offers to abort.

Aborting puts the branch back where it was. You lose changes that you made since git stopped, and poorgit asks about those first.

If you don't want poorgit to stage the files that you resolve, turn off `git.autoStageResolvedConflicts`.
