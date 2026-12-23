---
title: The command log
description: See the git commands that poorgit runs to make each change.
page_type: guide
weight: 100
---

# The command log

The log under the diff shows every git command that changes something, under the name of the action that ran it. It also shows what git prints when you commit, fetch, pull or push.

poorgit leaves out commands that only read, and the fetches that it makes in the background.

## Changes that wait

poorgit makes changes in the order that you ask for them. You can stage, commit and check out branches while a push or fetch runs, but other changes wait for it. The bottom line then names the next one, such as `Queued: Create lightweight tag v1`.

If a change stops to ask you something, such as whether to stash your changes for a checkout, the waiting changes stay queued until you answer. poorgit then makes the change as you chose, before the others. If you close the question instead, poorgit treats the change as failed.

If a change fails, poorgit cancels the waiting changes that use the same branch or the working tree, and lists them. For example, if a commit fails, poorgit doesn't push its branch, but still pushes another one. poorgit keeps your commit message, so press `c` to try again.

Some changes depend on the commits that you saw when you asked for them: undo, reset, rebase, merge, cherry-pick, revert, and edits to a commit such as a reword. If the branch has moved by the time their turn comes, such as after a queued commit, poorgit doesn't make them. It tells you, so that you can look at the commits and try again.

Press `&` for a list of the running and queued changes. To cancel a change, choose it and press `<enter>`. poorgit also cancels the queued changes that depend on it, as it does when a change fails, and lists them.

Of the changes that are already running, you can stop only a fetch or a push. poorgit finishes any other, such as a commit or a pull, as stopping it could leave it half done. If you stop a push after the commits reach the remote, they stay there.

If you quit while changes wait, or switch to another worktree or submodule, poorgit lists them and asks first. If you go on, poorgit drops them, but finishes the change that is running.

## Show, hide and scroll it

Press `@` for a menu that hides the log, shows it, or focuses it. A focused log is taller, and scrolls with the keys of a list. Press `<esc>` to leave it.

poorgit remembers whether you hid the log. A hidden log still appears while a `pre-commit` or `pre-push` hook runs, so that you can see what it waits for.

To change the log's height, or turn off the tips, see [Configuration](../configuration.md#panels-and-layout).
