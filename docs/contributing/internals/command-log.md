---
title: Command log
description: What the command log records, and when it shows itself.
page_type: concept
weight: 130
---

# Command log

lazygit's command log, in its extras window under the diff panes: what poorgit runs, for the user to see what it did.

## What it shows

It starts with lazygit's header, how to hide or focus it, then a random tip (`gui.showRandomTip`), picked from those of lazygit's tips about what poorgit does too, worded as lazygit words them. After that comes each git command poorgit runs that changes something, indented, as lazygit's `LogCommand` writes them.

Reads aren't logged, as lazygit runs its reads `DontLog`: a refresh would bury the rest under them. Whoever makes a command says which it is, with `GitProgram::reading` or `GitProgram::writing`. A command that changes only an index of its own, such as to find what a merge would lose, counts as reading. Every git command poorgit runs is a `GitCommand`, which logs it as it starts, whether it runs with or without a terminal or pty, or in the terminal for a commit's editor or passphrase. The background fetch isn't logged (`GitCommand::logged`), as lazygit's `FetchBackgroundCmdObj` isn't. A repository's `GitProgram` says where they go (`CommandLog`). A session has its own tell the frontend of them with `CommandLogged`, so two sessions in one process keep separate logs. The TUI keeps one log until it quits, whichever repository ran the commands. Opening another repository or worktree keeps the log as it is, shown or hidden (`App::switched_to`).

What a fetch, pull or push prints goes under its command as it prints it, after a magenta `Git output:`, as lazygit's `getCmdWriter` streams it; so does a commit's, as lazygit's `StreamOutput` has it (`GitCommand::streams_output`). It is logged a line at a time, so that an answer to a question for credentials is masked whole, and each line shows as last overwritten after a carriage return, as git's progress lines are.

Above the commands of each action goes its label in yellow, worded as lazygit's `Actions` word it, such as `Commit` or `Move commit down`, as lazygit's `LogAction` writes it. The core gives the label with `Started` as it starts each change, just before the commands that make it, so a change that waits in [the queue](core.md#changes) is labelled only once its turn comes. What a fetch or push prints can still end up under the label of a commit or checkout made while it runs. Staging lines of a diff is lazygit's `Apply patch`, and a step of what is under way its `Merge/Rebase: continue`.

## The window

`gui.showCommandLog` shows it, `gui.commandLogSize` rows tall, or one row in a terminal under 40 rows, as lazygit's `getExtrasWindowSize`. The extras menu (`@`) toggles it and focuses it. Focused, it takes the room of the diff panes; the list keys scroll it, and escape gives the focus back. It follows its last row until scrolled up, and again once scrolled back down or left, as lazygit's `Autoscroll`.

As lazygit, the toggle is remembered as `hidecommandlog` in `state.yml` ([config](../../configuration.md#what-poorgit-remembers)), and the log starts hidden while that is set, whatever `gui.showCommandLog` says. Focusing it from the menu shows it without changing what is remembered, as in lazygit.

Unlike lazygit, a hidden log shows while a commit runs a `pre-commit` hook or a push runs a `pre-push` hook, and hides again once it has finished, unless toggled or focused meanwhile, or the commit or push failed, where what the hook printed may say why: a hook can take a while, and otherwise nothing but the waiting status says what it is waiting on. `Repo::has_hook` asks `git hook list`, which knows the hooks directory, `core.hooksPath` and hooks set in the config. A commit that needs the terminal, to sign it, shows its hooks there already.
