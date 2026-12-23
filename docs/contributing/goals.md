---
title: Goals
description: What poorgit is for, where it is going, and what it leaves out on purpose.
page_type: concept
weight: 5
---

# Goals

poorgit is a git client for reviewing and staging changes by what they mean. A diff renderer that uses [osc1717e](https://github.com/garthdw/osc1717e) says what each row stands for, so you can act on a line, a statement or a whole function.

It has one shared core, with UI layers on top. The terminal app is the first of them, and native apps for [macOS](https://github.com/garthdw/poorgit/milestone/2) and [Windows](https://github.com/garthdw/poorgit/milestone/3) are the goal.

## Principles

- **One core, thin UIs.** What isn't about drawing or input belongs in the shared crates, once. Each UI uses the controls and habits of its platform.
- **Any renderer, in a real terminal.** poorgit runs the diff renderer that you choose in [a virtual terminal](architecture.md#diffs-in-a-virtual-terminal), so its output looks as its author meant. It then stages from what the renderer drew. poorgit doesn't have a semantic diff of its own.
- **Ask before losing work.** poorgit asks before it destroys something that git has no copy of, even where git or lazygit doesn't.
- **Git stays in charge.** Changes go through the `git` command, so hooks, signing, credentials and rebases work as they do in a shell.
- **Stay fast in large repositories.** The [benchmarks](performance.md) have budgets.

## Where it is going

Each milestone says what finishes it, and has an issue with its decisions and order:

| Goal | Milestone | Decisions |
| --- | --- | --- |
| Every UI takes its git rules, rebase planning, file trees, diff selection and review state from the shared crates. | [One core for the TUI and the desktop app](https://github.com/garthdw/poorgit/milestone/1) | [#155](https://github.com/garthdw/poorgit/issues/155) |
| A native macOS app installs with Homebrew, and covers everyday work without the terminal, from reviewing to pushing. | [Native macOS app](https://github.com/garthdw/poorgit/milestone/2) | [#86](https://github.com/garthdw/poorgit/issues/86) |
| poorgit runs natively on Windows. The milestone brings the core and the terminal app there, which a native UI then builds on. | [Windows](https://github.com/garthdw/poorgit/milestone/3) | [#182](https://github.com/garthdw/poorgit/issues/182) |

Supporting a system doesn't slow down or simplify what the others do: `poorgit-platform` does each thing in that system's own best way.

Pull requests and reviews work with GitHub. Other services can follow through the same `Forge` trait, with GitLab first ([#46](https://github.com/garthdw/poorgit/issues/46)).

## How it relates to lazygit

poorgit began as a partial port of [lazygit](https://github.com/jesseduffield/lazygit), and keeps most of its panels, keys, menus and setting names. It has since grown its own core, desktop app, pull request reviews and queue of changes.

lazygit is the starting point for a feature that it has, not a specification. poorgit differs where lazygit's behaviour would lose work, or where another behaviour suits poorgit better. [Coming from lazygit](../coming-from-lazygit.md) lists what a user notices, and the [notes on each area](internals/_index.md) say why.

## What it leaves out

- **All of lazygit's features.** [The issues](https://github.com/garthdw/poorgit/issues) list the planned ones.
- **git-flow.**
- **A general plugin system.** poorgit has a few fixed places to extend it: diff renderers, forges and the commands that take a comment for an agent.
