---
title: The core
description: Sessions, the commands and events between them and a frontend, and what still runs in the TUI.
page_type: concept
weight: 5
---

# The core

`poorgit-core` is what any frontend of poorgit needs, with no UI in it: the TUI uses it, and so does the desktop app, through `poorgit-ffi`. It never depends on ratatui or crossterm, which a test checks. [#155](https://github.com/garthdw/poorgit/issues/155) tracks moving into it what the TUI and the desktop app still each decide for themselves.

## Module layout

`crates/poorgit-core/src/` keeps `poorgit_core.rs`, `session.rs`, `protocol.rs`, and `settings.rs` at the top level and nests the rest using the repository's `foo.rs` + `foo/*.rs` convention (no `mod.rs`):

- `session/`: `queue.rs`, `workflow.rs`, `background_fetch.rs`, `viewed_marks.rs`, and `tests.rs` + `tests/*.rs` split by area.
- `protocol/`: `change_names.rs`.
- `ops/`: `staging.rs`, `branches.rs`, `commits.rs`, `sync.rs`, `stash.rs`, `bisect.rs`, `submodules.rs`, `rebase.rs`, `rebase_plan.rs`, `copying.rs`.
- `diffs/`: `render.rs`, `shown_diff.rs`, `diff_selection.rs`, `files.rs`, `files_to_open.rs`.
- `integrations/`: `pull_requests.rs`, `reviews.rs`, `review.rs`, `agents.rs`.
- `frontend/`: `rules.rs`, `choices.rs`, `wording.rs`, `amended.rs`.

Pure domain logic with no `Session`/`Command`/`Event` dependency lives in the leaf crates instead (`poorgit-git`, `poorgit-hosting`, `poorgit-agents`, `poorgit-renderer`, `poorgit-filetree`, `poorgit-graph`), and frontends import those crates directly rather than through `poorgit-core` re-exports.

Each name that `poorgit-core` exports has one path. The modules of `frontend/`, `pull_requests`, `reviews` and `merging` are public, as their functions read by the module's name, such as `choices::push`, and the types those take stay with them. Everything else is exported at the root.

## Sessions

A `Session` is one repository open in a frontend. `Session::open` takes the repository, its `Settings` (the `git`, `refresher`, `features` and `agents` sections of `config.yml`, the enabled `Forges`, the pull request cache, render defaults and the program git runs as its [sequence editor](rebase.md#poorgit-as-the-sequence-editor)), the process's `FetchTimes` and a callback for its events. `load_config` reads `config.yml`, `GitProgram::configured` finds the git that its `git.path` names, for `Repo::open` to run, and `Settings::from_config` takes from it what a session works by, for each frontend to add its own to. The frontend sends the session a `Command`, and the session answers through the callback with an `Event`, from whichever thread did the work:

| Command | Event |
| --- | --- |
| `Refresh` | `Refreshed`, with the `Snapshot` read, or why it couldn't be read; a refresh asked for while another waits to start joins it |
| `RefreshAll` | As `Refresh`, and fetches the branches' pull requests again and has [every uncommitted diff render again](diff-renderers.md#refreshes) |
| `LoadAllCommits` | `Refreshed`; every refresh after it reads every commit, rather than the first `COMMIT_LIMIT` |
| `Change` | The event for [what it changes](#changes) |
| `LoadBranchCommits` | `BranchCommitsLoaded`, giving back `reload`, which says whether the frontend is refreshing what it shows |
| `FindBaseBranch` | `BaseBranchFound`, with the main branch's full ref name |
| `CompareBranch` | `BranchCompared`, with how a local branch compares with the main branch `FindBaseBranch` finds for it: the merge base, the commits ahead and behind, and the files and line counts it changes since, as `git diff main...branch` shows them. `None` without a main branch. The desktop app shows it for a selected branch; the terminal app shows a branch's log instead and never asks |
| `CheckMarkedBase` | `MarkedBaseChecked`, saying whether the marked commit is still in `HEAD` |
| `PlanMerge`, `PlanRebase`, `PlanMoveCommits` | `MergePlanned`, `RebasePlanned` and `MoveCommitsPlanned`, with the fast-forward preference or base branch |
| `FindUnstaged` | `UnstagedFound`, with the unstaged files to stage before continuing |
| `LoadConflicts` | `ConflictsLoaded`, reading a conflicted file in the working tree |
| `AnswerCredential` | Delivers the answer to the latest `CredentialRequested` |
| `LoadReviews` | `ReviewsLoaded`, listing the open pull requests to review, of the remotes the repository has then |
| `FetchReviewCommits` | `ReviewCommitsFetched`, fetching a pull request's commits, finding their merge base and listing them, with `CredentialRequested` if needed |
| `LoadReviewThreads` | `ReviewThreadsLoaded`, reading the threads and remarks on a pull request |
| `DeleteComment` | `CommentDeleted`, deleting a pending review comment one at a time |
| `LoadMerges` | `MergesLoaded`, reading the ways to merge a pull request now or once it is ready, its auto-merge to turn off, or why it can't be merged |
| `FindBaseRemotes` | `BaseRemotesFound`, with the remotes that pull requests can go into, on forges that the user is signed in to, or why there are none |
| `LoadStackLink` | `StackLinkLoaded`, reading how to put a pull request in a stack with those that it builds on, or why it can't be in one |
| `Review` | `Reviewed`, sending a comment, reply, review or merge, or turning off auto-merge, one at a time |
| `LoadImage` | `ImageLoaded`, loading an image in the text of a pull request |
| `LoadVideo` | `VideoLoaded`, saving a video in the text of a pull request to a file that lasts as long as the session |
| `LoadReviewFiles` | `ReviewFilesLoaded`, listing the files that a pull request changes from its merge base, or from what `FindReviewStart` found |
| `FindReviewStart` | `ReviewStartFound`, finding [the commit that the diff of a pull request starts from](pull-requests.md#changes-since) to show only the changes since an earlier head, with `CredentialRequested` if needed |
| `OrderFiles` | `FilesOrdered`, with the order to read the files that change between two commits in, from the first renderer with a `fileOrderCommand` |
| `OrderUncommittedFiles` | `UncommittedFilesOrdered`, as `OrderFiles` for the changes since `HEAD`. Only the desktop app asks for it |
| `LoadViewedFiles` | `ViewedFilesLoaded`, reading which files of a pull request the user has viewed |
| `MarkViewed` | `MarkedViewed`, marking files as viewed or not. [Several are sent together](pull-requests.md#a-pull-requests-files), and one event answers them all |
| `SetLog` | `Refreshed`; every refresh and `LoadBranchCommits` after it lists commits in this order, and a refresh those of the whole graph if asked to |
| `SetDiffSettings` | Updates the diff context size for the patches built after it, and how alike files have to be for a rename, refreshing if that changes. Patches keep whitespace, as lazygit's do, or their context wouldn't match the file. A render takes its settings from its `DiffRequest` |
| `TerminalFinished` | Delivers the outcome of the latest `TerminalRequested` |
| `LoadCommitMessage`, `LoadCommitFiles` | `CommitMessageLoaded` and `CommitFilesLoaded`, reading a commit's message or changed files. The answer has the request's `id`, as requests run at the same time and one commit can be asked about for different reasons. The terminal app keeps the reason by that id; the desktop app goes by the hash |
| `LoadCommitLineCounts` | `CommitLineCountsLoaded`, counting the lines a commit adds and deletes in each file, against its first parent as `LoadCommitFiles` lists them. It is a command of its own so the file list doesn't wait for a diff of every file, and the terminal app, which shows no counts, never asks for it |
| `ReadText` | `TextRead`, reading a `TextToCopy` for the clipboard, such as a custom patch or a commit's diff |
| `FindFixupBase` | `FixupBaseFound`, with [the commit that the uncommitted changes belong to](rebase.md#finding-the-commit-to-fix-up) |
| `Render`, `ReadRender`, `StopRender` | `Rendered` updates for a render slot, and `RenderNotice` if a configured renderer falls back to git's diff. `OrderReady` follows a render that went ahead without [the order of its files](commit-files.md#the-diff-of-every-file) |
| `ProbeRenderer` | `RendererProbed`, checking whether a diff renderer speaks OSC 1717 |
| `FindConsumers` | `ConsumersFound`, listing what depends on an entity via `consumersCommand` |
| `WriteComment`, `FindAgents`, `SendComment` | `CommentWritten`, `AgentsFound` and `CommentSent`, building and sending diff comments to coding agents. The frontend keeps the comment while it asks who to send it to |

A callback, rather than a channel, lets each frontend choose where events go. The TUI's sends them to its run loop as messages, tagged with the repository open, so that those of a repository switched away from are dropped. Tests send them to a channel.

The frontend keeps the `Snapshot` it is given: the TUI moves its lists into its panels.

`Started` says that a change is being made, by `Change::action`, which words it as lazygit's command log does, such as `Apply patch`. The TUI shows it in its command log above the git commands that follow, and the desktop app in its status until the change's own event. Reading a text to copy sends it too.

## Changes

Whatever changes the repository is a `Change`, sent as `Command::Change`. No other command changes its branches, index or files, except that a refresh stages resolved conflicts under `git.autoStageResolvedConflicts`. `Shared::change` makes a change and gives the event that answers it.

Changes start in the order they are sent, each once the event of the one before is out (`session/queue.rs`). Only one kind runs beside another: a change to the working tree, the index, the stash or what is checked out may start while a fetch, a push or a deletion on a remote is running, as a push can take minutes in its `pre-push` hook. Nothing overtakes a change that waits, or a commit could end up in a push queued before it. `Lane::of` says which kind each change is.

A change that fails cancels those waiting that depend on it: any that share the working tree or a branch with it, or with one already cancelled. So a commit that fails cancels the push of its branch, but not the push of another, and a checkout that fails cancels the commit meant for the other branch. `Touched::by` says what each change touches. A branch that only `rebase.updateRefs` would move isn't counted. What is checked out is read as each change starts, and followed through the checkouts that wait. After `CheckoutPrevious` it could be any branch, so what may share one is cancelled.

A change that stops to ask the user something, such as a rejected push, holds every change that waits. `Asked` then wraps its event with the number of the question, for `Command::Answer` to give. An answer with a change makes that change first, before those held. One with `None` declines, which cancels as a failure does. The held changes wait until then, so a frontend must answer every `Asked`. The TUI keeps the number with the popup that asks (`Popups`), and `App::answer_questions` declines if it closes without sending a change, however it closed. The bridge of the desktop app, which can't ask yet, always declines. With nothing waiting there is nothing to hold, so the event comes on its own, and the frontend sends any answer as a new change. Quitting drops the changes held.

`Cancelled` follows the event of the change that failed, or the `Answer` that declined it, and lists the changes, which get no events of their own, so a frontend must let go of whatever it holds for them. The TUI shows an alert once what the failure opened is closed. What a frontend sends after it learns of a failure isn't cancelled by it.

`Cancel` takes a change out of the queue by its `SentChange::id`, with those that depend on it, as if it had failed. `Cancelled` then has `reason: CancelReason::ByUser`, and lists the change itself first. A `Fetch`, `FetchRemote`, `Push` or `PushTag` that is already running is stopped instead (`SyncOp::can_be_stopped`), by hanging up its process group, hooks included, through the `Stopper` that its `Running` holds. Its own `Synced` then says `SyncFailure::Stopped`, or that it succeeded if it was done first. `Cancel` does nothing to any other that runs, which could be left half done, or to one that is done.

`QueueChanged` lists the changes that run and those that can't start yet, whenever either list changes. `Change::name` tells them apart, saying what each is to. A change counts as waiting only until the one before it is made, though it starts once that one's event is out. So a change sent in answer to an event isn't listed as waiting. The TUI's footer shows the first and how many follow, such as `Queued: Push topic and 2 more`, once they have waited 300 ms. By then, a branch, tag, remote or worktree whose changes all wait shows `Queued` in place of what is under way on it (`Statuses::shown_on`). The TUI refuses only a sync that is the same as one still pending, with nothing but fetches and pushes sent since, as a key pressed twice would send (`Syncing::changed_since`). Its queue menu (`&`) lists both, and sends `Cancel`. While it is open, changes that finish stay in it, marked as such, and new ones go at the end, so that no other change moves to where the user is about to press enter (`queue_items`). The desktop app doesn't show the queue yet.

A pull names the branch it is for, and is refused if another is checked out by the time it runs. A `Rebase`, an `Undo` and a `Reset::To` carry the commit `HEAD` was at when they were chosen (`head`), and fail without changing anything if it has moved by the time they run (`Repo::check_head_is_still`). A `Rebase` that acts on what is under way, such as continuing it, isn't checked, nor is a custom patch applied to the working tree (`RebaseOp::plans_on_head`). The TUI takes `head` for an undo or a reset when it asks about it, and for a rebase when it sends it: a rebase names its commits, so it still changes the one asked about if others came above it meanwhile. The background fetch isn't queued, and runs beside any change but a `Sync`, which stops it as it starts ([Timers](#timers)). Closing a session waits for every change already sent, unless `DropWaiting` drops those that haven't started. They get no events, so it is only for a frontend about to close the session. The TUI asks first (`App::leave`) when it quits or opens another repository or worktree while changes wait, and sends it if the user goes on. When quitting, the TUI calls `Session::finish` after leaving the alternate screen to hurry viewed file marks, show a plain `finishing ...` line on stderr for any running changes or viewed marks still settling, and clear it once done.

Every change starts with `Started`. `ToggleStaged`, `Discard`, `Rebase` and `Stash` send it only once they go ahead, as they may not. A checkout, a branch deletion or a sync sends it at once, even if it then stops to ask.

| Change | Event |
| --- | --- |
| `Stage`, `StageEntities` | `Staged`, with the warnings an `entityStageCommand` or `entityPatchCommand` gave, or why it failed |
| `ToggleStaged` | `Started`, saying whether it stages or unstages, then `Staged` |
| `StageAll` | `StagedAll` |
| `Ignore` | `FileWritten`, for `.gitignore` or `info/exclude` |
| `Discard` | `Discarded`, after `Started` if it went ahead |
| `Branch` | `BranchDone`; a checkout this way goes ahead only if it loses nothing |
| `Checkout` | `BranchDone`, holding a `CheckoutOp` and stashing around the checkout if the user chose to |
| `AddWorktree` | `WorktreeAdded` |
| `Bisect` | `Bisected`, with [the bisect](#bisecting) under way after it, if any |
| `Rebase` | `Rebased`, after `Started` if it went ahead, or with what it would lose or the conflicts it stopped for; continuing or skipping a rebase that a custom patch's move stopped takes the steps it has left (see [Workflows](#workflows)) |
| `WriteFile` | `FileWritten`, writing a conflicted file in the working tree |
| `MergeFile`, `ResolveConflict` | `ConflictResolved`, resolving a conflicted file as a whole |
| `Sync` | `Synced`, with `CredentialRequested` when git asks for credentials and `HookStarted` / `HookFinished` around a `pre-push` hook |
| `Stash` | `StashDone`, after `Started` if it went ahead, or with what applying or popping would lose |
| `Tag` | `TagDone`, asking for the terminal with `TerminalRequested` to sign a tag |
| `Submodule` | `SubmoduleDone` |
| `Remote` | `RemoteDone` |
| `SetBaseRemote` | `BaseRemoteSet`, setting the remote pull requests go into |
| `Commit` | `Committed`, asking for the terminal with `TerminalRequested` when needed and reporting `pre-commit` hooks with `HookStarted` / `HookFinished` |
| `Undo` | `Undone`, taking an undo or redo step |

## Losses to accept

`Change::Discard` carries a `DiscardOp` and the `DiscardLoss`es already `accepted`. When the op would lose more than that, the session does nothing and answers `Discarded` with `Err(LossFailure::Losing(...))`. The frontend asks the user, then sends the same op again with those losses accepted. The session keeps nothing of the op between the two. A frontend can drop the question, unless changes wait behind it: then it is an `Asked`, which [has to be answered](#changes). Discarding lines asks first whenever `ask` says so, and refuses to go ahead if the lines are no longer those that were accepted.

A checkout, a branch deletion, a rebase or a stash works the same way. `BranchDone` fails with `BranchFailure::Losing` or `ChangesInTheWay`, `Rebased` with `RebaseFailure::WouldLose`, and `StashDone` with `Err(LossFailure::Losing(...))`; the frontend sends the `Checkout`, `BranchDeletion`, `Rebase` or `Stash` again with what the user accepted.

Staging and discarding live in `ops/staging.rs`, branch changes in `ops/branches.rs`, rebasing, merging and custom patches in `ops/rebase.rs`, syncing, remotes and tags in `ops/sync.rs`, stashing in `ops/stash.rs`, pull requests in `integrations/pull_requests.rs`, and reviews in `integrations/reviews.rs`.

## Reviewing a diff

Two types hold what a frontend needs to comment on a diff, so that it only draws rows and passes on which are selected. Both the desktop app and the TUI use them.

- `ShownDiff` is a rendering as far as it has been read, with the diff lines that each row shows. `update` gives the first row that changed, which can be before the update's own: whether a blank row at the end is a line of the file shows only once more is read. `selection` gives selected lines a form that they can be found by in the diff as git prints it (`DiffSelection`), and `comment_on` does so for a comment to an agent.
- `Review` is an open pull request: the merge base its diff starts at, until its commits change, its files' viewed states, its threads and the rows they are on. It makes the commands for comments, replies, viewed marks and the review itself, and refuses those that [the head has moved on from](pull-requests.md#a-pull-requests-files).

## Selecting changes

`poorgit_diff::selection` works out what a selection covers and how it moves, for any frontend:

- `Row::of_rendering` says what each row of a rendering stands for. The functions that move, extend or toggle a `Selection` take those rows and give the new one.
- `Selection::lines` gives the diff lines selected. `SelectedLines::of` and `EntityStaging::of` turn them into what `Change::Stage`, `Change::StageEntities` and `DiscardOp::Lines` take.
- After staging, the selected lines are gone from the diff. `change_ordinal` gives their place among the changes beforehand, and `at_change` selects the change that has taken it, once `is_change_read` says that enough of the new diff is read.
- While a diff is still being read, `Selection::may_go_on` says whether the rest of a selected block may be missing. Don't act on the selection until it isn't.

Each frontend scrolls to the selection itself. [Resolving conflicts](conflicts.md#the-merge-conflicts-view) has a shared `ConflictPicker` in the same way.

## Opening a file of a diff

A diff can be of a commit, or of a branch that another worktree has checked out, so its files and lines may not be where it says. `OfDiff` says which `FileVersion` the diff leads to and in which worktree. `paths_to_open` gives the files that are there, in full, and `edit_command` the command that opens them in the user's editor, at the line that a line of the diff has moved to since. The frontend runs it, giving the editor the terminal first if `suspend` says that it needs one.

## Trees of files

Each frontend keeps the trees of files that it shows and gives them what the events bring, rather than have the session send rows. The TUI changes a tree on a key press, such as when it filters as the user types, and the next key acts on the rows that leaves. What a tree does is written once:

- `FileTree`, in `poorgit-filetree`, builds the rows, keeps what is collapsed, and shows [only the conflicted files](conflicts.md#only-the-conflicted-files).
- `CommitLayout` is how the files of commits, branches and pull requests are laid out, with [the orders](commit-files.md#dependency-order) that renderers gave. The working tree's files have a layout of their own.
- `WorkingTreeFiles` is the working tree's `FileTree` with its order.

## Refreshing

After any command that may have changed the repository, the session sends its event and then refreshes, so a frontend doesn't have to ask. A failure counts too, because it may have done part of its work. A discard, stash or rebase that is held back to ask about what it would lose changed nothing, so no refresh follows it. `Event::changed_repository` decides this in one place.

Each refresh walks the history again, and works out each commit's status and tags and the graph from the refs as they are then. Only commits not read before are decoded: `Repo` keeps the contents of the others by id (`DecodedCommits`), which only `git replace` can change.

## Workflows

Some operations go on over several commands and refreshes. The session sees them through itself, in its `Workflow`, so that every frontend behaves alike:

- When a rebase, merge or the like that the frontend asked for stops for conflicts, the refresh that finds them all resolved is followed by `ConflictsResolved`, with where it stopped, for the frontend to offer to continue it. It is forgotten once a refresh finds another operation, or the same one stopped elsewhere. A squash merge left uncommitted isn't offered, as the user asked for its changes alone. Conflicts the user ran into outside poorgit are left for them to continue.
- When a custom patch's move stops, the session keeps the steps it has left. A `Rebase` that continues or skips the rebase then takes them in place of `git rebase --continue`, and fails where skipping would lose the patch. They are forgotten once a refresh finds nothing under way.
- The steps that moving a custom patch has left are kept with the rebase they are for (`Stop::rebase`), and forgotten once a refresh finds it over or another under way. If they were still to put stashed changes back, `LeftStashed` follows, naming the stash entry.
- When a discard leaves a squash merge with no changes, the refresh after it aborts the merge, sending `Started` and `Rebased` as if the frontend had asked.

The `Rebased` that answers a frontend's command names the op it sent, even where the session ran another in its place.

## Timers

A session works on the tokio runtime it was opened on, as its settings say:

- With `git.autoRefresh`, it refreshes when [something changes](#watching), and every `refresher.refreshInterval` seconds.
- With `git.autoFetch`, it fetches every `refresher.fetchInterval` seconds, without asking for credentials, as lazygit's background fetch does. It then brings the branches of `git.autoForwardBranches` to their upstreams (`RepoSync::forward_behind`), refreshes, and, if the fetch succeeded, sends `FetchedInBackground` and fetches the branches' pull requests again, as after a fetch asked for. If a branch can't be brought there, only the command log says so.

The first fetch is at once, unless `FetchTimes` says that the working tree was fetched within the interval, in which case it comes an interval after that fetch. The TUI shares one `FetchTimes` between the sessions it opens, so that going into a submodule and back doesn't fetch the repository again. The fetch runs on a thread of its own, which quitting doesn't wait for.

A `Sync` stops a fetch that is under way (`Stopper`), so that it doesn't wait for the network or fail on a ref that the fetch has locked. It then waits up to a second for git to let go of its locks. A fetch that was stopped says nothing, as the `Sync` refreshes, and the next comes at the usual time. An interval that comes while the last fetch is still under way is passed over.

Dropping a session stops its timers and renders, even one waiting to read more rows. Opening another repository drops the old session and opens a new one. The TUI gives it the git config as the app has it then, including diff options changed since startup.

## Watching

`Repo::watch` has gix watch the git dir and the files of the working tree that aren't ignored. `Watch::changed` returns once something has changed, and the session then refreshes as at any other time.

- **What it reads:** everything, not only what changed. gix can also keep a status up to date from what it watches, but it hears of a change a few milliseconds late. A refresh right after a command would then miss what the command did.
- **Locks:** the change may be one of many by a git command still under way, which would fail if it found the index locked. A refresh for it (`Locks::Avoided`) therefore neither stages resolved conflicts nor saves the index with what it learned of the files. The next refresh at the interval does both.
- **Pace:** a program that keeps writing files is heard of twice a second at most.
- **What it misses:** changes inside submodules, and what a filesystem doesn't report, such as some network ones. The interval is for those.
- **Failures:** the command log has the first. gix keeps trying.

The watch starts after the first refresh, so as not to slow it, and has one more follow for what changed in between. poorgit's own commands are heard of too, for one more refresh after theirs.

Nothing that a refresh leads to, such as drawing the diff again, may change what is watched: each refresh would bring on another. A diff with untracked files copies the index, which macOS reports as a change to it, so `Watch` ignores one that leaves the index's time and size as they were.

## What can't be done

`rules` says why something can't be done to a commit or a branch, such as squashing a merge, moving a custom patch into one or fast-forwarding a branch with no upstream. A frontend asks to leave the action out, or to say why. The functions only look at what a `Snapshot` has, so they can be asked for every frame. `CommitRules` also gives the `RebaseOp` that edits or moves the commits selected (`edit_op`, `move_op`), which is a change to their todos while a rebase is under way. What depends on a frontend's own selection, focus or open tab stays with it (`App::refusal` in the TUI).

## Pull requests of the branches

After a refresh, the session finds the branches' pull requests and tells the frontend of them with `PullRequestsFound` whenever they have changed: first those an earlier run cached, then those it fetches. `pull_requests::Follower` coordinates the cache, tracker and fetch loop, and `pull_requests::Tracker` says [when it fetches](pull-requests.md#githubs-pull-requests). `BaseRemoteNeeded` asks, once a session, which remote they go into, and `SetBaseRemote`, the answer, has them fetched again. A frontend that doesn't show them turns the `pull_requests` feature off, for nothing to be fetched.

## Choices

`choices` gives the ways to do something that has several: pushing, deleting branches, discarding files, merging, resolving a conflict without markers. Each comes as the change that does it, or as why it can't be chosen, with the likeliest first where the order matters. The frontend words them, gives them keys and asks. The choices only look at what a `Snapshot` has, so one made from an old snapshot can still fail when the change is made.

## Wording

`wording` has the sentences that both apps show: what would be lost for good, and what is under way. The user is asked to accept a loss, so no app may say less of one than another. Titles, buttons and prompts that name keys stay with each frontend.

A failure that a frontend can act on is an enum, such as `BranchFailure`, whose `Display` is what to say where it doesn't. One that can only be shown is a `String`.

## Commits that are amended

`amended` says what a commit has become, from git's reflog of `HEAD`, for a frontend that goes on showing one after a refresh: the version of it that is now in the branch, where the marked base of a rebase has gone, and whether a custom patch is still of the same changes. [Commit files](commit-files.md) has when the TUI follows one.

## Capabilities and optional features

Four optional subsystems are gated by both a Cargo feature on `poorgit-core` (`pull-requests`, `reviews`, `agents` and `consumers`, all on by default) and a runtime switch in `config.yml`'s `features` section. `Session::capabilities()` reports which are active, also turning `pull_requests` and `reviews` off when no forge is registered. The `reviews` Cargo feature turns on `pull-requests` too. Commands sent to a disabled subsystem answer with an error event rather than running, but for `FindAgents`, which finds none.

## Comparing two commits

A frontend compares two commits by their hashes, as a `Source::CommitRange` with one as its `parent`, so that a comparison has generated files, line counts and the rest as other ranges do. `Command::FindCommit` finds the hash of a name. The TUI asks for it again after each refresh, as a branch may have moved (`app/comparing.rs`). `Command::LoadCommitFiles` lists the files between the two when it has a `since`.

## Bisecting

`RepoBisect::current` works out what a bisect knows from git's files and `refs/bisect/`: its `BisectState`, and a `BisectMark` for each commit it hasn't ruled out. Whether the commit is found comes from `git rev-list <bad> --not <good>...`: it is once each of those is marked. A frontend offers what the state allows, and sends a `Change::Bisect`, which `Bisected` answers with the state after it.

git detaches `HEAD` at the commit to test, so its log would lack the newer half of the commits bisected. `Snapshot::commits` then comes from what was checked out before, or from the bad commit if that doesn't have it (`Bisect::log_from`), with those that aren't `HEAD`'s `off_head`, so that no rule takes them for ones to rebase. A refresh reads past `COMMIT_LIMIT` to the commit to look at.

## Filtering the log

`Command::LoadFilteredCommits` reads what a `LogFilter` leaves of the log, on a repository of its own, as following a file through a long history can take seconds. A `Snapshot` always has all the commits, because `HEAD`, undo and the rules of what can be rebased depend on them. The TUI keeps those aside while it lists the filtered ones, and reads the filtered ones again after a refresh that found other commits, refs or bisect, one read at a time (`CommitLog`). `CommitRules::filtered_from` tells the rules about both lists.

By path, `git log --follow` lists the commits. A commit that changed the file under another name has it in `renamed_paths`, for its diff to show.

## Recent repositories

`AppState` in `poorgit-config` keeps the working trees opened, under lazygit's `recentrepos`. `recent_repositories` reads what each has checked out, several at once, and leaves out the open one and those that are gone. A frontend records a repository with `AppState::repository_opened` when it opens one.

## What the TUI still does

All repository operations now run through `Session`. `poorgit-ui`'s run loop only handles OS and terminal work: giving the terminal to git (`TerminalRequested`), an editor, a shell command or the starting shell (`TerminalUser`), opening files and links, copying text to the clipboard, persisting `state.yml` and replacing the `Session` when switching repositories.

`App` asks the session through `Effect::Core(Command)`, and its events come back as `Message::Core(Event)`. The run loop turns only a few into messages of its own: a render's slot into its pane, a loaded commit's message or files into what they were read for, and a built patch into a copy to the clipboard.

`App` keeps only the TUI's state: what it shows of the latest `Snapshot`, selections, popups and modes such as the marked base and copied commits. What an operation under way has left to do is the session's.

`src/app.rs` has that state, and `update`, which passes each message and action on. What each does is in `src/app/`, a file for each area with its keys, such as `branching.rs` and `reviewing.rs`: an area has an enum of its actions, such as `BranchAction`, beside the function that carries them out. State that only changes by rules of its own is in a struct with private fields, whose methods say what the rest has to do: `Panels` for the side panels and the focus, with the commits listed while filtering in its `CommitLog`, `Diffs` for the panes, `Repository` for what a refresh says of the repository, `Reviews` and `Drafts`, and `Popups`. `App` reads from several of them, but each changes only itself. Its tests are in the same file, or in [one beside it](../testing.md#choose-a-test), such as `branching/tests.rs`.
