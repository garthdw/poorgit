---
title: Interactive rebase
description: poorgit as git's sequence editor, and actions that take several steps.
page_type: concept
weight: 30
---

# Interactive rebase

poorgit rebases as lazygit does: it runs `git rebase --interactive` with itself as git's sequence editor, and changes the todo list git hands it before git goes through it. Everything else, such as conflicts, hooks and `rebase.updateRefs`, is git's own.

## poorgit as the sequence editor

Each frontend says in `Settings::sequence_editor` which program git runs:

- The TUI gives its own executable, whose `main.rs` checks for `--edit-rebase-todo` before anything else.
- The desktop app gives `poorgit-sequence-editor`, a small binary built with `poorgit-ffi`, as its own executable would open another window. `apps/mac/build.sh` links it beside the app's.

Either hands the todo file to `poorgit_git::edit_todo_file` and does nothing else in this mode. `Repo::rebase_command` sets:

- `GIT_SEQUENCE_EDITOR` to `'<sequence editor>' --edit-rebase-todo`. git appends the todo file's path.
- `POORGIT_TODO_EDIT` to the change to make, a `TodoEdit` as JSON (lazygit's `LAZYGIT_DAEMON_INSTRUCTION`): such as commands to give commits, a `break` before the first todo, or a merge to drop.
- `GIT_EDITOR=true`, so that a squash or fixup keeps the message git suggests rather than opening an editor; lazygit runs itself as an editor that exits at once for the same reason.
- `LANG=C` and friends, so that conflicts are recognised in what git prints (`stopped_for_conflicts`).

The rebase starts with `--autostash --keep-empty --no-autosquash --rebase-merges`, as lazygit's `PrepareInteractiveRebaseCommand`. Before changing anything, the editor takes out comments and the update-refs at the end of the list, which belong to no stack and would move a branch the rebase was not of.

While a rebase is stopped, its todos are changed in `rebase-merge/git-rebase-todo` directly (`Repo::change_rebase_todos`), as lazygit's `EditRebaseTodo`.

## What the user chose, and its plan

A `RebaseOp` says what the user chose, by the hashes of commits: drop these, move those below that one, reword this. The session works out the rebase as it makes it (`rebase_plan.rs` in `poorgit-core`): the commit it is onto, what its todos become, or that `HEAD` alone can be amended without one. A frontend doesn't plan, so it needn't have loaded the commit below the last it lists. `Commits` reads as many as the plan needs, in the order they are listed.

Where commits can be dropped is asked at each move of the pointer, so that is worked out from what the frontend lists instead (`Destination` in `commit_moves.rs`), and sent by the names of what is there (`MoveTo`).

## Staged changes

`--autostash` puts back only the files on disk. Staged changes come back unstaged, and those that the file on disk is without, such as a line staged and then changed again, would be lost. lazygit loses them; poorgit asks before any rebase that would (`Repo::staged_losses`), whether it is to reword, move, squash, fix up, drop or edit commits, or to move a custom patch. A file staged in part isn't asked about, as all of it is on disk. Neither is what starts no rebase, such as rewording `HEAD` or changing the todos of one under way, nor amending staged changes into a commit, which commits them first.

git also starts every such rebase by checking its base out, which overwrites an ignored file, such as `.env`, that a commit above the base stopped tracking. That is asked about too, as for [discarding from a commit](commit-files.md#discarding), unless the rebase drops every commit that ever had the file. Amending staged changes into an older commit asks about those it deletes from the index but keeps on disk.

What a rebase would lose is checked in one place, `Runner::plan` in `poorgit-core`'s `rebase.rs`, before anything is changed, and accepted through `Change::Rebase`. The same plan then runs, so it is what was accepted. Nothing is done once confirmed if `HEAD` has moved since. A message typed for what isn't done, whether refused, declined or failed, comes back in its popup (`App::reopen_message`).

git's `merge.autoStash` and `rebase.autoStash` have merges, pulls and fast-forwards lose staged changes likewise. Where they would, poorgit runs merges and fast-forwards with `--no-autostash`: git then goes on without touching the changes, or refuses. A pull can be given more to stash while it fetches or asks for credentials, so that is seen to once it ends (`Repo::pulled`): what git stashed is kept in the stash if some of it was only staged, and an alert says so.

## Onto another branch

`r` on a local or remote branch offers lazygit's `RebaseOntoRef`, for the checked-out branch or a detached `HEAD`: a simple rebase onto it, an interactive one, which stops before the first todo and shows the todos in the commits panel, and a rebase onto the base branch. That is the first of `git.mainBranches` that has the newest commit the branch shares with any of them (`Repo::base_branch`).

`B` on a commit marks it as the base: the next of these rebases leaves it behind with those below it, as `git rebase --onto`. The footer says so until it is reset, by `B` again, escape or a click, or the commit is no longer in the branch. A mark follows its commit to what it is amended to. A conflict, too, unmarks it.

It is a rebase as the others, so merges are rebased as merges, `rebase.updateRefs` moves the branches below in the stack, and changes are stashed around it by git. Changes that conflict with the rebased branch get conflict markers, or are left out, and git keeps them in the stash, as `autostash`, without failing: a refresh that finds a new such entry says so (`App::say_what_stayed_stashed`), whichever rebase or pull it came from.

`Repo::rebase_onto_losses` looks at the repository again first. Unlike lazygit:

- what the rebase would lose for good is asked about, as for [discarding from a commit](commit-files.md#discarding): ignored files in the way of files it writes, and staged changes that are no longer in the file on disk.
- it is refused while something is under way, as `--autostash` has git rebase over a merge, squash merge or cherry-pick, and forget it.
- it is refused where the marked commit isn't in the branch, or is its newest, which would leave none of the branch's commits.

## Actions of several steps

Some actions take more than one git command, as lazygit's do:

- Rewording a commit other than `HEAD` starts a rebase that stops at it (`edit`), amends its message with `git commit --amend --only`, and continues (`Repo::reword_commit`). A merge, which git won't `edit`, it stops at by a `break` first thing in a rebase onto it.
- Amending or rewording a commit chosen in the commits panel is one `RebaseOp` whether or not it is `HEAD`, which the core looks at as it makes the change. So one chosen for `HEAD` fails if `HEAD` has moved, rather than changing the new one. Like every rebase it runs alone, so it waits for a push, unlike amending the last commit from the files panel (`CommitOp::Amend`).
- Amending staged changes into an older commit makes a `fixup!` commit, then starts a rebase whose todo moves it after its commit as a `fixup` (`Repo::amend_into_commit`).
- Rewording in the editor asks about what the rebase would lose, then runs it in the terminal with git's editor left open, rather than `GIT_EDITOR=true`. A merge is given `merge -c`, as git refuses to `reword` it; lazygit doesn't, and leaves the rebase stopped over it.
- Deleting an update-ref mid-rebase goes through `git rebase --edit-todo` (`TodoEdit::Write`), so that git forgets the branch it was to move.
- A new `fixup!` or `amend!` commit of a commit in a stacked branch is made on top, then moved to the end of that branch (`TodoEdit::MoveFixupDown`), so that it stays in the branch it fixes, as the fork of lazygit's `moveFixupCommitToOwnerStackedBranch`. This needs `rebase.updateRefs`, without which the move would leave the branch behind.
- Amending an attribute of commits (`a`: reset the author, set it, or add a `Co-authored-by:` trailer) amends `HEAD` alone directly, and otherwise starts a rebase that stops at each selected commit, amends it and continues, as lazygit's `GenericAmend`. Like rewording an older commit, it is refused where git signs commits and `git.overrideGpg` is off.
- Rewording an older commit in the editor marks its todo `reword`, and the whole rebase runs in the terminal. From a message typed in the popup, which such a todo can't start with, the rebase stops at the commit instead, and only the amend runs in the terminal. The rebase continues even if the editor gave no message.
- Applying fixup commits is `git rebase --autosquash` with `GIT_SEQUENCE_EDITOR=true`, taking the order git lines up.

Where git signs commits (`commit.gpgSign`) and `git.overrideGpg` is off, the actions that stop a rebase to commit and then continue it, such as rewording an older commit, moving a custom patch and discarding a commit's changes, are refused before they start, as lazygit refuses them (`DisabledForGPG`): they run without the terminal, so gpg couldn't ask for a passphrase, and the rebase would stop partway. Other rebases are left to git, as in lazygit.

## Finding the commit to fix up

`Repo::fixup_base` finds the commit that the uncommitted changes belong to, as lazygit's `HandleFindBaseCommitForFixupPress`: the one that `git blame` says last changed the lines they take out. It looks at the staged changes, or at every change to a tracked file where none is staged. Changes that only add lines are looked at only if there are no others, and go by the newer of the commits of the lines around them.

Commits on a main branch don't count. If several others are left, the error lists them, without the `fixup!` commits of the oldest. lazygit looks for the commits among those its panel has read, so it may say that one isn't in view; poorgit reads the branch's commits itself, though the TUI too can only select one its panel has read.

## Locks held by other git processes

A git command that fails because another git process holds `index.lock` or a ref's lock runs up to 7 times in all, waiting 20 ms before the first retry and twice as long before each one after, as lazygit's command runner does (`GitCommand::run`, and every git `Repo` runs itself). Those that can be stopped, such as a fetch or push (`GitCommand::run_stoppable`), don't. Running a command that does several steps again could go wrong where the lock stopped it partway through, so it says what to run instead (`LockRecovery`), as lazygit's `RecoverFromLockErrorWith`:

- Starting or continuing a rebase runs again if the rebase hasn't moved, continues it if git rescheduled the todo that failed, as it normally does, and else stops, leaving the rebase to the user, as continuing could lose a pick git applied but didn't commit.
- A cherry-pick or revert of several commits is aborted, as git doesn't reschedule the commit that failed and continuing would skip it, and runs again.
- Continuing or skipping a step of a cherry-pick, revert or `git am` runs again only while the file git records its progress in is unchanged.

A rebase a lock stopped after it applied a pick, before it committed it, leaves `CHERRY_PICK_HEAD` naming the last pick done, without `stopped-sha`: that is the rebase's, not a cherry-pick, and continuing commits the pick with `git cherry-pick --continue` first, which `git rebase --continue` won't (`Repo::commit_pick_rebase_stopped_at_command`).

## The commits panel

During a rebase, `Repo::rebasing_commits` reads the todos, the last first, and the commit git stopped at for conflicts below them (lazygit's `getConflictedCommitImpl`), and the refresh puts them above the commits. Todos get no graph. `Repo::operation` tells a rebase from a merge, cherry-pick, revert or `git am` by the files git leaves in the git dir; when two are under way, the one to finish first wins.

With the whole graph shown, as `git log --all`, the panel has other branches' commits too, marked `Commit::off_head`. `CommitRules` lets them be copied, reverted and reset to, but refuses to change them or to move a commit past one. lazygit doesn't tell them apart, and takes the first commit listed for `HEAD`.

As in lazygit, `v` or shift and an arrow selects a range of commits, which drop, squash, fixup, edit, pick and moving up or down act on at once, as one rebase or one change of the todos. The actions that need a single commit, such as reword, refuse a range. While a range is selected, the main pane shows one diff across it, from the parent of its first commit, unless either end is a todo.

With `rebase.updateRefs` set, moving commits keeps to the stack of branches below the checked-out one, as the fork of lazygit does (`MoveCommitsTo`). Moving down onto a commit that a branch of the stack points at first takes the commits to the end of that branch, which moves to them; moving up from a branch's head first takes them out of it. `update_ref_branches` says which branches those are, as lazygit's `updateRefBranches`: not the checked-out branch, a main branch, one checked out in another worktree, nor one at the newest commit or a commit merged into a main branch. `TodoEdit::MoveCommits` names the branches to point at the moved commits (`refs_after`); the update-refs between the moved commits move with them. The commits panel marks the head of each branch of the stack with a cyan `*`, or a branch icon with icons on (`stack_branch_heads`, lazygit's `branchHeadsToVisualize`), so that the boundaries these moves cross can be seen.

Dragging the selected commits with the mouse moves them, as the lazygit fork's `handleCommitDragPress`, `handleCommitDrag` and `handleCommitDragRelease`. A press on the focused panel's selection, of commits that can move, starts a drag; any other press is a click. Once the pointer leaves the row pressed, a row for each branch of the stack shows above its commit (`CommitRow::Branch`), to drop either side of, and a cyan row marks where the commits would go (`CommitRow::Drop`): above the row pointed at when it is above them, below it when below, nowhere when they would stay put. Mid-rebase they go only among the todos around them. Releasing moves them with `move_commits_to`, or mid-rebase by moving their todos that many places, after finding them again by hash, subject and todo in case a refresh moved them; released without moving, the commit pressed is selected, as a click would. Escape cancels the drag. Held at the panel's edge, the pointer scrolls it (`autoscroll`, the fork's `DragAutoscroller`): after 300 ms, then a row every 250, 100 or 50 ms the nearer the edge, until there is nowhere further to drop them that way.

## Testing

Rebases need the poorgit binary as their editor, so they are tested in `apps/poorgit/tests/rebase.rs`, where Cargo gives the built binary's path. The todo list's parsing and editing are unit-tested in `poorgit-git`.
