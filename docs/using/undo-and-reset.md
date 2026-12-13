---
title: Undo and reset
description: Undo what you did to a branch, and reset a branch or the working tree.
page_type: guide
weight: 80
---

# Undo and reset

## Undo

Press `z` to undo the last commit, merge, rebase, pull, reset or checkout. Press `Z` to redo it.

- Undoing a commit keeps its changes staged.
- Undoing anything else puts the branch back, and keeps your uncommitted changes.

Undo reads git's reflog, so it also covers commands that you ran outside poorgit. It doesn't bring back uncommitted changes that you discarded.

During a rebase, undo is off. If undoing could overwrite changes that you made since, poorgit refuses. Use the reflog instead.

## Go back further

1. Press `4`, then `]`, to show the reflog.
2. Select where to go back to, and press `g`.

## Reset a branch

Press `g` on a commit, branch, tag or reflog entry, and choose how to reset to it:

| Mode | Your branch | Staged changes | Files |
|------|-------------|----------------|-------|
| Soft | Moves | Stay | Stay |
| Mixed | Moves | Stay, unstaged | Stay |
| Hard | Moves | Disappear | Go back to the commit |

A hard reset can lose changes that git has no copy of. poorgit lists them and asks first. Press `z` to bring back commits that a reset dropped.

## Reset the working tree

Press `D` in the files panel:

- `x` discards everything, and deletes untracked files.
- `u` discards unstaged changes.
- `c` deletes untracked files.
- `S` discards staged changes.

None of them touches ignored files.
