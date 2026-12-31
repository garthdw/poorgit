---
title: Getting started
description: Open a repository, stage some changes, commit them and push.
page_type: guide
weight: 20
---

# Getting started

This guide takes you through one commit. It assumes that you know git and have [installed poorgit](installation.md).

## Open a repository

Run `poorgit` in a repository with some changes, or pass it a path:

```sh
poorgit ~/src/my-project
```

The panels on the left show the status, files, branches, commits and stash. The pane on the right shows the diff, or the log, of what you select.

![The panels on the left, and the diff of the selected file on the right](media/main.png)

## Move around

- Press `1` to `5` to focus a panel, or `h` and `l` to go to the one beside it.
- Press `j` and `k`, or the arrow keys, to select a row.
- Press `[` and `]` to change a panel's tab, such as from commits to the reflog.
- Press `<enter>` to open what you selected, and `<esc>` to go back.
- Press `?` to list the keys that work where you are.
- Press `+` to give what has focus more of the screen, and again for all of it. A third `+`, or `_`, goes back.

When you open something in a panel, such as the files of a commit or pull request, the other panels shrink to fit their rows. An empty one shrinks to its title, until you focus it.

The mouse works too: click a row to select it, and scroll a panel to move through it.

## Make a commit

1. Press `2` to focus the files panel, and select a changed file.
2. Press `<space>` to stage the file. Press `a` to stage every file.
3. To stage only part of a file, press `0` to focus its diff. Select a hunk, then press `<space>`. Press `<esc>` to go back.
4. Press `c`, type a message, and press `<enter>`.

The commit appears at the top of the commits panel. If it isn't what you meant, press `z` to undo it. Your changes stay.

## Push it

Press `P` to push. If the branch has no upstream, poorgit asks for one. Press `p` to pull.

## What to read next

- [Set up semdiff](semdiff.md) to stage by function instead of by line.
- [Commits](using/commits.md) covers rewording, squashing and reordering commits.
- [Configuration](configuration.md) lists the settings.
