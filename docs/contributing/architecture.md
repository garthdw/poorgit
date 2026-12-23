---
title: Architecture
description: The crates, the layers that replace lazygit's, and how the app runs.
page_type: concept
weight: 10
---

# Architecture

poorgit is a terminal UI for git that follows [lazygit](https://github.com/jesseduffield/lazygit), and the [garthdw fork](https://github.com/garthdw/lazygit) in particular, in what it does. It is not a line-by-line port: each layer uses the Rust tool that fits it.

| Layer | lazygit | poorgit |
| --- | --- | --- |
| UI | its own fork of gocui | ratatui + crossterm |
| Diff pane | gocui's escape parser | libghostty-vt, with OSC 1717 records captured per cell |
| Git reads | the git CLI | gix, falling back to the CLI where gix can't (for example, reftable) |
| Git writes | the git CLI | the git CLI, so hooks, signing, credentials and rebase behave as in git |
| Templates | Go templates | minijinja |

## Crates

The binary is a thin `poorgit` crate. Everything it does lives in library crates under `crates/`, each owning one area, so that an area can be tested without a terminal and without the layers above it. Add a crate with the first code that needs it, not ahead of it.

| Crate | Owns |
| --- | --- |
| `poorgit` | Argument parsing and wiring the crates together. No logic. |
| `poorgit-term` | The diff pane's terminal: feeds renderer output to libghostty-vt and yields the rows it printed, as text in runs of one style, OSC 8 link and OSC 1717 record, with the images it sent. |
| `poorgit-config` | `config.yml` and `state.yml`, as data, with no UI types. A frontend reads the `keybinding` section into its own type; `poorgit-ui` has lazygit's keys, turns the theme's settings into cyberdream's styles and asks the terminal for its background. |
| `poorgit-git` | Repository access: gix reads, git CLI writes. |
| `poorgit-platform` | What differs between systems: the shell and quoting for it, ptys, finding git, openers and the clipboard, file identity and permissions, and poorgit's directories. A difference goes here rather than behind a check in the crate that meets it. |
| `poorgit-git-hooks` | No code: its build script turns on the hooks in `.githooks` ([checks before a push](testing.md#checks-before-a-push)). |
| `poorgit-filetree` | The tree or list of changed files, by path or in an order given: building, sorting and compressing it, its collapsed directories, and showing only conflicted files. Shared by the files panel and a commit's files. |
| `poorgit-core` | What every frontend needs, with no UI: a session per open repository, which reads its state, refreshes and fetches it on timers, stages and discards changes, changes branches, runs rebases, merges and patches, syncs, stashes, manages tags and remotes, and reads and writes pull requests and reviews ([notes](internals/core.md)). |
| `poorgit-ui` | The ratatui app: state, `update(Message) -> Vec<Effect>`, the view, and the tokio/crossterm run loop. |
| `poorgit-renderer` | Running diff renderers in a pty, the protocol probe, and `entityStageCommand`/`entityPatchCommand`/`consumersCommand`/`fileOrderCommand` ([notes](internals/diff-renderers.md)). |
| `poorgit-diff` | What a row of a diff stands for (from records, or by parsing a unified diff), selecting its lines, hunks, change units and entities, and building the patches that stage them. |
| `poorgit-search` | Matching text as filters and searches do ([notes](internals/search.md)). Pure. |
| `poorgit-graph` | The commit graph beside each commit, as lazygit draws it. Pure, generic over the style it draws in. |
| `poorgit-hosting` | A repository's hosting service and its pages, found from a remote's URL, and the forges whose pull requests and reviews are read, GitHub behind a feature ([notes](internals/pull-requests.md)). |
| `poorgit-claude` | Sending messages to running Claude Code sessions ([notes](internals/claude-sessions.md)). |
| `poorgit-agents` | Finding the coding agents running on this machine, and giving them a comment on a diff ([notes](internals/agents.md)). |

Dependencies point one way: `poorgit` → `poorgit-ui` → everything else. `poorgit-core` depends on `poorgit-git`, `poorgit-config`, `poorgit-diff`, `poorgit-filetree`, `poorgit-graph`, `poorgit-hosting`, `poorgit-renderer` and `poorgit-term`, and never on ratatui or crossterm, so that another frontend can use it. `crates/poorgit/tests/dependencies.rs` fails if any crate but `poorgit` and `poorgit-ui` is built from either. `poorgit-filetree` depends on `poorgit-git` and `poorgit-search`, and nothing depends on `poorgit-ui`. `poorgit-platform` depends on no other poorgit crate, so that any of them can use it.

Library crates name their root after the crate (`[lib] path = "src/poorgit_term.rs"`).

## UI

As in [brew-changes-rs](https://github.com/garthdw/brew-changes-rs), the app is a pure `update(Message) -> Vec<Effect>` over its state, tested without a terminal. The run loop executes effects on tokio and feeds their results back as messages. `Effect::Core` passes a command to the repository's [session](internals/core.md), whose events come back as messages too.

Quitting waits for effects on tokio's blocking threads, so that a commit or push isn't cut off halfway. An effect that may be slow and only fetches something to show, such as a query to GitHub, runs through `spawn_detached` instead, and stops when poorgit quits. The session's background fetch runs on a thread of its own for the same reason.

```mermaid
flowchart LR
  input[Keys, mouse, focus] -- Message --> update["App::update"]
  update -- Effect --> runner[Run loop]
  runner -- reads and changes --> repo[poorgit-git]
  runner -- Command --> session[poorgit-core session]
  session -- Event --> runner
  session -- refreshes, fetches, stages, discards, branches, rebases, merges, syncs, stashes, tags, remotes, PRs, reviews --> repo
  runner -- starts --> renderer[Diff renderer in a pty]
  renderer -- rows with records --> runner
  repo -- results --> runner
  runner -- Message --> update
  update --> state[State] --> view[View]
```

## Protocol

Renderers say what each row of their output shows with [OSC 1717](https://github.com/stefanhaller/diff-line-metadata-spec), by Stefan Haller. [osc1717e](https://github.com/garthdw/osc1717e/blob/main/docs/extensions.md) extends it with the entities that semdiff states. `poorgit-term` keeps the records with the rows that libghostty-vt prints, and `poorgit-diff` turns them into patches.
