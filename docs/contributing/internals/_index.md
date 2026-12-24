---
title: Internals
description: Notes on how each area works, why, and where it differs from lazygit.
page_type: overview
weight: 100
---

# Internals

These notes are for people who change poorgit. They record why each area works as it does, the cases that are easy to get wrong, and where poorgit differs from lazygit. The pages under [Using poorgit](../../using/_index.md) are the place to learn what poorgit does.

- [The core](core.md): sessions, their commands and events, and their timers.
- [The desktop app](desktop-app.md): the macOS app, and its bridge to the core.
- [The JSON CLI and the VS Code extension](json-cli.md): the core for frontends that aren't written in Rust.
- [Diff renderers](diff-renderers.md): probing renderers, wrapping their rows, and staging entities.
- [The files panel](files.md): staging, stashing and discarding.
- [Interactive rebase](rebase.md): poorgit as git's sequence editor.
- [A commit's files](commit-files.md): checking them out and discarding them.
- [Custom patches](patches.md): how a patch is held and moved.
- [Resetting and undoing](reset.md): what a reset would lose, and reading the reflog.
- [Branches](branches.md): checking out, deleting and fast-forwarding.
- [Merges, cherry-picks and reverts](merges.md): starting them, and telling them apart.
- [Merge conflicts](conflicts.md): finding, resolving and continuing.
- [Upstreams](upstreams.md): pushing and divergence.
- [Pull requests](pull-requests.md): fetching them, and the URLs of hosting services.
- [Filtering and searching](search.md): lists, commits and diffs.
- [Layout](layout.md): how the windows share the screen, and the screen modes.
- [Command log](command-log.md): what it records.
- [Popups](popups.md): those that open on their own.
- [Agents](agents.md): finding coding agents, and giving them comments.
- [Claude Code sessions](claude-sessions.md): sending them messages.

When you change an area, update its notes in the same change. Give a new area a page of its own.
