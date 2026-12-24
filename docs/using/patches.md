---
title: Custom patches
description: Take part of a commit and move it to another commit, to your working tree or to the clipboard.
page_type: guide
weight: 70
---

# Custom patches

A custom patch is a part of one commit that you pick. Use one to split a commit, or to move a change that ended up in the wrong one.

## Build a patch

1. Press `<enter>` on a commit to list its files.
2. Press `<space>` on a file to add it, or `a` to add them all.
3. To add only some lines, press `<enter>` on the file, select the lines and press `<space>`.

`●` marks a file that is wholly in the patch, and `◐` one that is partly in it. A `✓` marks each line.

## Use the patch

Press `<ctrl+p>` and choose what to do with it:

- Apply it to your working tree, or apply its reverse.
- Remove it from its commit.
- Move it out of its commit into the index.
- Move it into a new commit, after or before its own.
- Move it into the commit selected in the commits panel.
- Copy it to the clipboard.
- Reset it, to start again. In a side panel with nothing else to close, `<esc>` does this too, without asking.

If moving the patch causes conflicts, [resolve them](conflicts.md) and continue. poorgit then finishes the move.

## Split a commit

1. Build a patch of the changes that belong in a commit of their own.
2. Press `<ctrl+p>`, and move it into a new commit after the original one.
3. Reword the new commit with `r`.
