---
title: The core
description: Sessions, the commands and events between them and a frontend, and what still runs in the TUI.
page_type: concept
weight: 5
---

# The core

`poorgit-core` is what any frontend of poorgit needs, with no UI in it: the TUI uses it now, and a Swift app or Claude could use it later. It never depends on ratatui or crossterm. [#52](https://github.com/garthdw/poorgit/issues/52) tracks moving the rest of the domain into it.

## Sessions

A `Session` is one repository open in a frontend. `Session::open` takes the repository, its `Settings` (the `git` and `refresher` sections of `config.yml`, the enabled `Forges` and the pull request cache), the process's `FetchTimes` and a callback for its events. The frontend sends it a `Command`, and the session answers through the callback with an `Event`, from whichever thread did the work:

| Command | Event |
| --- | --- |
| `Refresh` | `Refreshed`, with the `Snapshot` read, or why it couldn't be read |
| `LoadAllCommits` | `Refreshed`; every refresh after it reads every commit, rather than the first `COMMIT_LIMIT` |
| `Stage`, `StageEntities` | `Staged`, with the warnings an `entityPatchCommand` gave, or why it failed |
| `ToggleStaged` | `Started`, saying whether it stages or unstages, then `Staged` |
| `StageAll` | `StagedAll` |
| `Discard` | `Discarded`, after `Started` if it went ahead |
| `Branch` | `BranchDone`; a checkout this way goes ahead only if it loses nothing |
| `Checkout` | `BranchDone`, stashing around the checkout if the user chose to |
| `AddWorktree` | `WorktreeAdded` |
| `LoadBranchCommits` | `BranchCommitsLoaded`, giving back `reload`, which says whether the frontend is refreshing what it shows |
| `FindBaseBranch` | `BaseBranchFound`, with the main branch's full ref name |
| `Rebase` | `Rebased`, after `Started` if it went ahead, or with what it would lose or the conflicts it stopped for |
| `CheckMarkedBase` | `MarkedBaseChecked`, saying whether the marked commit is still in `HEAD` |
| `PlanMerge`, `PlanRebase` | `MergePlanned` and `RebasePlanned`, with the fast-forward preference or base branch |
| `FindUnstaged` | `UnstagedFound`, with the unstaged files to stage before continuing |
| `LoadConflicts`, `WriteFile` | `ConflictsLoaded` and `FileWritten`, reading and writing conflicted files in the working tree |
| `MergeFile`, `ResolveConflict` | `ConflictResolved`, resolving a conflicted file as a whole |
| `Sync` | `Synced`, with `CredentialRequested` when git asks for credentials and `HookStarted` / `HookFinished` around a `pre-push` hook |
| `AnswerCredential` | Delivers the answer to the latest `CredentialRequested` |
| `Stash` | `StashDone`, after `Started` if it went ahead, or with what applying or popping would lose |
| `Tag` | `TagDone` |
| `Remote` | `RemoteDone` |
| `LoadCachedPullRequests` | `PullRequestsCached`, reading pull requests cached by an earlier run |
| `FetchPullRequests` | `PullRequestsFetched`, fetching the branches' pull requests from their forge and caching them |
| `LoadReviews` | `ReviewsLoaded`, listing the open pull requests to review |
| `FetchReviewCommits` | `ReviewCommitsFetched`, fetching a pull request's commits and finding their merge base, with `CredentialRequested` if needed |
| `LoadReviewThreads` | `ReviewThreadsLoaded`, reading the threads and remarks on a pull request |
| `DeleteComment` | `CommentDeleted`, deleting a pending review comment one at a time |
| `Review` | `Reviewed`, sending a comment, reply or review one at a time |
| `SetGithubBaseRemote` | `GithubBaseRemoteSet`, setting the remote pull requests go into |

A callback, rather than a channel, lets each frontend choose where events go. The TUI's sends them to its run loop as messages, tagged with the repository open, so that those of a repository switched away from are dropped. Tests send them to a channel.

The frontend keeps the `Snapshot` it is given: the TUI moves its lists into its panels.

`Started` carries the action as lazygit's command log words it, such as `Apply patch`, for the TUI to show in its command log above the git commands that follow.

## Losses to accept

`Command::Discard` carries a `DiscardOp` and the `DiscardLoss`es already `accepted`. When the op would lose more than that, the session does nothing and answers `Discarded` with what it would lose. The frontend asks the user, then sends the same op again with those losses accepted. The session keeps no state between the two, so a frontend that drops the question loses nothing. Discarding lines asks first whenever `ask` says so, and refuses to go ahead if the lines are no longer those that were accepted.

A checkout, a branch deletion, a rebase or a stash works the same way. `BranchDone` fails with `BranchFailure::Losing` or `ChangesInTheWay`, `Rebased` with `RebaseFailure::WouldLose`, and `StashDone` answers with what applying or popping would lose; the frontend sends the `Checkout`, `BranchDeletion`, `Rebase` or `Stash` again with what the user accepted.

Staging and discarding live in `poorgit_core::staging`, branch changes in `poorgit_core::branches`, rebasing, merging and custom patches in `poorgit_core::rebase`, syncing, remotes and tags in `poorgit_core::sync`, stashing in `poorgit_core::stash`, pull requests in `poorgit_core::pull_requests`, and reviews in `poorgit_core::reviews`. A frontend can also call them directly with a `Repo`. The TUI does that to copy a custom patch to the clipboard.

## Timers

A session works on the tokio runtime it was opened on, as its settings say:

- With `git.autoRefresh`, it refreshes every `refresher.refreshInterval` seconds.
- With `git.autoFetch`, it fetches every `refresher.fetchInterval` seconds, without asking for credentials, as lazygit's background fetch does. It then says `Fetched`, and refreshes. The TUI fetches pull requests again on `Fetched`, as after a fetch asked for.

The first fetch is at once, unless `FetchTimes` says that the working tree was fetched within the interval, in which case it comes an interval after that fetch. The TUI shares one `FetchTimes` between the sessions it opens, so that going into a submodule and back doesn't fetch the repository again. The fetch runs on a thread of its own, which quitting doesn't wait for.

Dropping a session stops its timers. Opening another repository drops the old session and opens a new one.

## What the TUI still does

Every effect other than refreshing, staging, discarding, changing branches, adding worktrees, reading a branch's commits, rebasing, merging, patches, conflict resolution, syncing, stashing, tags, remotes, pull requests and reviews still runs in `poorgit-ui`'s run loop, against `Session::repo`. Rewording `HEAD` and creating a tag in the terminal when git signs them still run in the event loop until terminal handover moves into the session. Moving the rest into commands is the next steps of #52.

The TUI keeps what a command is on the way to: `App` holds the commit to start once `StageAll` is answered, and the review boxes in flight until `Reviewed` answers.
