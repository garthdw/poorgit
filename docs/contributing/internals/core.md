---
title: The core
description: Sessions, the commands and events between them and a frontend, and what still runs in the TUI.
page_type: concept
weight: 5
---

# The core

`poorgit-core` is what any frontend of poorgit needs, with no UI in it: the TUI uses it now, and a Swift app or Claude could use it later. It never depends on ratatui or crossterm. [#52](https://github.com/garthdw/poorgit/issues/52) tracks moving the rest of the domain into it.

## Sessions

A `Session` is one repository open in a frontend. `Session::open` takes the repository, its `Settings` (the `git` and `refresher` sections of `config.yml`), the process's `FetchTimes` and a callback for its events. The frontend sends it a `Command`, and the session answers through the callback with an `Event`, from whichever thread did the work:

| Command | Event |
| --- | --- |
| `Refresh` | `Refreshed`, with the `Snapshot` read, or why it couldn't be read |
| `LoadAllCommits` | `Refreshed`; every refresh after it reads every commit, rather than the first `COMMIT_LIMIT` |

A callback, rather than a channel, lets each frontend choose where events go. The TUI's sends them to its run loop as messages, tagged with the repository open, so that those of a repository switched away from are dropped. Tests send them to a channel.

The frontend keeps the `Snapshot` it is given: the TUI moves its lists into its panels.

## Timers

A session works on the tokio runtime it was opened on, as its settings say:

- With `git.autoRefresh`, it refreshes every `refresher.refreshInterval` seconds.
- With `git.autoFetch`, it fetches every `refresher.fetchInterval` seconds, without asking for credentials, as lazygit's background fetch does. It then says `Fetched`, and refreshes. The TUI fetches pull requests again on `Fetched`, as after a fetch asked for.

The first fetch is at once, unless `FetchTimes` says that the working tree was fetched within the interval, in which case it comes an interval after that fetch. The TUI shares one `FetchTimes` between the sessions it opens, so that going into a submodule and back doesn't fetch the repository again. The fetch runs on a thread of its own, which quitting doesn't wait for.

Dropping a session stops its timers. Opening another repository drops the old session and opens a new one.

## What the TUI still does

Every effect other than a refresh still runs in `poorgit-ui`'s run loop, against `Session::repo`. Moving those into commands is the next steps of #52.
