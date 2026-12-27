---
title: Comments to agents
description: Send a comment on part of a diff to a coding agent that is already running.
page_type: guide
weight: 25
---

# Comments to agents

When you see something odd in a diff, you can tell the coding agent that wrote it without leaving poorgit.

## Send a comment

1. Press `0` to focus the diff, and select the lines. [The diff](diff.md#stage-lines-and-hunks) says how.
2. Press `t`, and type the comment. `<enter>` starts a new line.
3. Press `<cmd+enter>` or `<ctrl+s>`.
4. Pick an agent.

The agent gets your comment, the files and line numbers, and the selected part of the diff. You can comment on changes in your working tree, and on the diff of a commit. In the diff of a pull request, `t` writes a comment for your review, which you can [send to an agent](pull-requests.md#send-a-comment-to-an-agent) instead.

poorgit keeps what you typed until an agent has it. If you close the box or the menu, press `t` to carry on.

## Which agents the menu lists

The menu groups agents by the folder that they work in. It starts with those in the repository, the current worktree's before its other worktrees'. Agents that may have nothing to do with the repository come after "Copy to clipboard", so `<enter>` doesn't pick one by accident. Press `o` to list those in other folders.

| Agent | Found | What poorgit does |
|-------|-------|-------------------|
| Claude Code | Anywhere on your machine. | Sends the comment as a message from poorgit. Claude reads it once it finishes its turn, or once you answer its question. |
| opencode | In the current repository, while its server runs. | Sends the comment as a prompt. |
| `agy`, `codex`, `gemini`, `cursor-agent`, `amp`, `aider`, `copilot` | In a tmux pane. | Pastes the comment. Press `<enter>` there to send it. |

Claude Code doesn't document how its sessions take messages, so an update to it can stop this from working. poorgit then says why, and offers the comment again.

## Add an agent

To list something else, add a command to `agents`. It runs in your shell, and reads the comment from its standard input:

```yaml
agents:
  - name: Review notes
    command: cat >> ~/review-notes.md
```

The menu shows it with the agents in the current worktree.
