---
title: Agents
description: How poorgit-agents finds running coding agents, and why each gets a comment the way it does.
page_type: concept
weight: 145
---

# Agents

`poorgit-agents` finds the coding agents on the machine, and gives one a comment on a diff. `docs/using/agents.md` describes what the user sees.

## Giving a comment

- **Claude Code** always gets a message in [its inbox](claude-sessions.md), even when its terminal could be pasted into. A paste followed by enter submits whatever the user has half typed, and answers any question that Claude has open. A message waits for both.
- **opencode** takes a prompt through its API.
- **The user's own commands**, from the `agents` setting, run in the user's shell with the comment on stdin. `poorgit-core` adds them to those that `poorgit-agents` finds.
- **Other agents** are pasted to in their tmux pane, and poorgit never presses enter: they don't say whether they have a question open.

A comment is on changes in the working tree, on one commit or, in the desktop app, on a range of commits, such as a branch or a pull request (`DiffSelection`). The TUI refuses a range, and comments on a pull request in its review. For a range the message names both ends, as the agent may not have the branch checked out. The desktop app can also give an agent a review comment, which is quoted under its author's name, apart from what the user wrote.

`Comment::message` drops control characters, because an escape sequence in a diff could end a bracketed paste and type the rest.

Antigravity also has an API, `agy agentapi send-message`. It needs an address and a token that Antigravity gives only to the programs it starts, so poorgit can't use it.

## Finding agents

Each kind is looked for at the same time, with a limit of 5 seconds. A program that isn't installed, or whose server isn't running, is no problem. Any other failure is shown to the user, because the list would otherwise be short for no reason.

- `opencode service status` runs before any call to `opencode api`, which would start the server.
- A pane that runs opencode is left out when a session in the same folder is listed.
- `Place::of` compares an agent's folder with the repository's worktrees. The innermost counts, because a worktree can be inside another.
- `poorgit_agents::Agents` groups them for both apps: in the repository, nearby and elsewhere. `Agents::likeliest` is the one to offer first, and is never one outside the repository.
