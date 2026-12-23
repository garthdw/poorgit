---
title: Filtering and searching
description: How lists are filtered, and commits and diffs searched.
page_type: concept
weight: 120
---

# Filtering and searching

As in lazygit, `/` (`universal.startSearch`) filters the focused list, or searches it or the focused diff, with a prompt on the bottom line:

| What has focus | `/` |
| --- | --- |
| files, a commit's or pull request's files | filters by path |
| worktrees | filters by name and branch |
| submodules, local branches, remotes, a remote's branches | filters by name |
| tags, the stash | filters by name and message, and by message |
| reflog | filters by short hash and message |
| pull requests | filters by title, author and number |
| a menu | filters by label, or in the keybindings menu by key after `@` |
| commits, a branch's commits | searches the hash, subject and tags |
| a diff, with focus | searches its lines, as drawn |

The status panel, the merge conflicts view, the command log and a pull request's tabs other than its diff have neither. `poorgit-search` does the matching:

- A filter's words must all be in an item, or with `gui.filterMode: fuzzy`, its letters in their order, the best match first (a port of the `sahilm/fuzzy` that lazygit uses). A search is for its whole text.
- Case matters for a word, or a search's text, only if it has a capital.

A list filters as the text is typed. `<up>` and `<down>` go through what that list was filtered or searched for before. Enter goes back to the list, and escape there or in the prompt shows everything again, with the same item selected. Escape ends a range first, and leaves a subview only after its filter.

A search goes to the first match from the selection on, then `n` and `N` (`nextMatch`, `prevMatch`) to the next and previous, whatever else they are bound to, until escape ends it. All the commits, or the rest of the diff, are read once the prompt opens. Where the match may be among commits still being read, it is gone to once they are, unless a key or click comes first. A list keeps its filter or search as it is left and refreshed; a diff's search ends as it loses focus.

## Acting on a filtered list

`Listed` and `FileTree` hold the filter, and have all the items in `items` and `files()`. The selection and everything else by row is among the rows shown, so an item acted on is found with `Listed::selected` or `selected_index`, never with `items` and the selected row. Commits are never filtered, so there a row is an index.

What is done to a directory, or to all files, is done to those shown, and its diff is limited to them (`FileTree::diff_paths`). Checking out a directory of a commit's files is refused while they are filtered, as git would check out those hidden too.

## Where it differs from lazygit

- A commit counts as one match, however often it has the text.
- A search of commits that aren't all read goes on to a match among the rest.
- A diff's prompt opens at once, and going to a match waits for the rest of the diff, where lazygit reads it first.
- A match that wraps onto another line is found.
- The searched view's border is in cyberdream's colour (`gui.theme.searchingActiveBorderColor`), and the footer keeps the mode and what is under way beside the status.
