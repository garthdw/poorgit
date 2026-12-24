---
title: Repositories and the shell
description: Switch to another repository without leaving poorgit.
page_type: guide
weight: 110
---

# Repositories and the shell

## Switch to a recent repository

1. Press `<ctrl+r>`, or press `1` to focus the status panel, then `<enter>`. In the commits panel, `<ctrl+r>` clears the copied commits instead.
2. Type part of a path to filter the list, which shows each repository's branch and directory. The one that you opened last comes first.
3. Press `<enter>` to open the selected repository.

poorgit lists every repository and worktree that you have opened, except the current one and any that are gone. It remembers them in [`state.yml`](../configuration.md#what-poorgit-remembers).

For the worktrees and submodules of the current repository, see [Worktrees and submodules](files.md#worktrees-and-submodules).
