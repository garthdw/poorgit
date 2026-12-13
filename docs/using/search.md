---
title: Search and filter
description: Filter a list as you type, or search the commits and the diff.
page_type: guide
weight: 90
---

# Search and filter

Press `/` in a panel, and type.

## Filter a list

Files, branches, remotes, tags, worktrees, submodules, the reflog, the stash and menus show only the rows that match as you type.

- Press `<enter>` to keep the filter and go back to the list.
- Press `<esc>` to show everything again. The selected row stays selected.
- Separate words with spaces to find rows that have all of them.

While a filter is on, an action on a folder or on all files acts only on those that you see.

## Search commits and diffs

Commits and the diff keep every row, and go to the matches instead.

- Press `<enter>`, then `n` and `N` to go to the next and previous match.
- Press `<esc>` to stop.

A search of the commits looks at their hashes, subjects and tags.

## How matching works

A capital letter makes a word match its case. Otherwise case doesn't matter.

To match letters in order instead of whole words, set `gui.filterMode` to `fuzzy`. The best match then comes first.

In the list of keys that `?` opens, type `@` and a key to find what that key does.
