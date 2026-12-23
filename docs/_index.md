---
title: poorgit
description: A terminal UI for git, after lazygit, in which you can stage a function or a single statement from a semantic diff.
page_type: overview
weight: 0
---

# poorgit

poorgit is a terminal UI for git, in which you can review and stage changes by what they mean. It began as a poor man's Rust implementation of [lazygit](https://github.com/jesseduffield/lazygit), written to support [semdiff](https://github.com/garthdw/semdiff) and [osc1717e](https://github.com/garthdw/osc1717e).

![poorgit with a semantic diff of a shopping cart beside its files, branches and commits](media/main.png)

A diff renderer such as semdiff, delta or difftastic draws the diff. A renderer that uses osc1717e also tells poorgit what each row stands for, so you can stage a line, a change or a whole function from its output.

If you don't need that, use lazygit. It does more, and many more people use it.

## Getting started

1. [Install poorgit](installation.md).
2. Follow [Getting started](getting-started.md) to make a first commit.
3. [Set up semdiff](semdiff.md) to stage functions and statements.

If you know lazygit, read [Coming from lazygit](coming-from-lazygit.md) instead of the second step.

## Using poorgit

- [Files](using/files.md): stage, edit, stash and discard changes.
- [The diff](using/diff.md): stage lines and hunks, and change how the diff looks.
- [Commits](using/commits.md): commit, reword, squash, reorder and rebase.
- [Branches](using/branches.md): check out, push, pull, merge and delete.
- [Pull requests](using/pull-requests.md): see and open them from a branch, and review the open ones.
- [Merge conflicts](using/conflicts.md): resolve them, then continue.
- [Custom patches](using/patches.md): move part of a commit somewhere else.
- [Undo and reset](using/undo-and-reset.md): take back what you did.
- [Search and filter](using/search.md): find a file, branch or commit.
- [The command log](using/command-log.md): see the git commands that poorgit runs.

## Reference

- [Diff renderers](diff-renderers.md): the settings of a renderer, and what poorgit passes to it.
- [Configuration](configuration.md): every setting.
- [Keybindings](keybindings.md): every default key.

## Working on poorgit

[Contributing](contributing/_index.md) covers how poorgit works inside and how to change it.
