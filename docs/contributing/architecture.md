---
title: Architecture
description: The shared core, the UI layers on top of it, and the crates that make them up.
page_type: concept
weight: 10
---

# Architecture

poorgit is a shared core with UI layers on top. The core, in Rust, does everything to a repository and knows nothing of any UI. A UI opens a repository through a [session](internals/core.md) of `poorgit-core`, sends it commands, and draws what its events bring.

| UI | Built with | State |
| --- | --- | --- |
| Terminal app (TUI) | ratatui | Released for macOS and Linux |
| macOS app | SwiftUI, through `poorgit-ffi` | [In development](https://github.com/garthdw/poorgit/milestone/2), and run from a checkout |
| VS Code extension | TypeScript, through `poorgit-json` | A [prototype](internals/json-cli.md) for pull requests, run from a checkout |
| Windows app | Not decided | A [goal](goals.md#where-it-is-going), after the [core and the TUI run on Windows](https://github.com/garthdw/poorgit/milestone/3) |

So before you add something to a UI, ask whether another UI would need it too. If it would, it belongs in the core or in a crate below it.

```mermaid
flowchart TD
  cli[poorgit] --> ui["poorgit-ui (ratatui)"]
  app["apps/mac (SwiftUI)"] --> ffi["poorgit-ffi (UniFFI)"]
  extension["extensions/vscode (TypeScript)"] --> json["poorgit-json (JSON-RPC)"]
  ui --> core[poorgit-core]
  json --> bridge[poorgit-bridge]
  ffi --> bridge
  bridge --> core
  core --> git[poorgit-git]
  core --> renderer[poorgit-renderer]
  core --> hosting[poorgit-hosting]
  core --> agents[poorgit-agents]
  renderer --> term[poorgit-term]
```

The diagram leaves out the smaller crates. Each layer uses the tool that fits it:

| Layer | Tool | Why |
| --- | --- | --- |
| Git reads | gix, or the git CLI where gix can't, such as for reftable | [Fast](performance.md#gix-rather-than-git2), without a process for each read |
| Git writes | The git CLI | Hooks, signing, credentials and rebase behave as in git |
| Diffs | Any renderer, in a [virtual terminal](#diffs-in-a-virtual-terminal) | A renderer works as it does in a shell, and every UI gets the same rows |
| TUI | ratatui and crossterm | |
| Desktop app | SwiftUI, over UniFFI bindings | Native controls, on the same core |

## Crates

What a user runs is in `apps/`: the terminal app's binary, `apps/poorgit`, the macOS app, `apps/mac`, and `apps/poorgit-json`, which serves `poorgit-bridge` as JSON ([notes](internals/json-cli.md)). What plugs into another program goes in `extensions/`, such as `extensions/vscode`.

Everything poorgit does lives in library crates under `crates/`, each owning one area, so that an area can be tested without a terminal and without the layers above it. Add a crate with the first code that needs it, not ahead of it.

| Crate | Owns |
| --- | --- |
| `poorgit` | The binary: argument parsing and wiring the crates together. It is also [git's sequence editor](internals/rebase.md#poorgit-as-the-sequence-editor) in a rebase. No logic. |
| `poorgit-ui` | The ratatui app: state, `update(Message) -> Vec<Effect>`, the view, and the tokio/crossterm run loop. |
| `poorgit-bridge` | What a frontend that isn't written in Rust needs over the core: its own commands and events, as plain types, and the state that turns the core's events into rows to draw. It knows neither UniFFI nor JSON ([notes](internals/desktop-app.md#the-bridge)). |
| `poorgit-ffi` | The bindings of `poorgit-bridge` for the desktop app: its types restated for UniFFI. It also builds the desktop app's sequence editor ([notes](internals/desktop-app.md)). |
| `poorgit-core` | What every frontend needs, with no UI: a session per open repository, which reads its state, refreshes and fetches it on timers, makes changes to it in the order they are sent, renders diffs, and reads and writes pull requests and reviews ([notes](internals/core.md)). |
| `poorgit-git` | Repository access: gix reads, git CLI writes. A `Repo` has a handle for each domain, such as `repo.stash()`, with what can be done there. |
| `poorgit-diff` | What a row of a diff stands for (from records, or by parsing a unified diff), selecting its lines, hunks, change units and entities, and building the patches that stage them. |
| `poorgit-renderer` | Running diff renderers in a pty, the protocol probe, and `entityStageCommand`/`entityPatchCommand`/`consumersCommand`/`fileOrderCommand` ([notes](internals/diff-renderers.md)). |
| `poorgit-term` | The diff pane's terminal: feeds renderer output to libghostty-vt and yields the rows it printed, as text in runs of one style, OSC 8 link and OSC 1717 record, with the images it sent. |
| `poorgit-filetree` | The tree or list of changed files, by path or in an order given: building, sorting and compressing it, its collapsed directories, and showing only conflicted files. Shared by the working tree's files and a commit's. |
| `poorgit-graph` | The commit graph beside each commit, and the colour of each author's lines in it. Pure, generic over the style it draws in. |
| `poorgit-search` | Matching text as filters and searches do ([notes](internals/search.md)). Pure. |
| `poorgit-hosting` | A repository's hosting service and its pages, found from a remote's URL, and the forges whose pull requests and reviews are read, GitHub behind a feature ([notes](internals/pull-requests.md)). |
| `poorgit-agents` | Finding the coding agents running on this machine, and giving them a comment on a diff ([notes](internals/agents.md)). |
| `poorgit-claude` | Sending messages to running Claude Code sessions ([notes](internals/claude-sessions.md)). |
| `poorgit-config` | `config.yml` and `state.yml`, as data, with no UI types. A frontend reads the `keybinding` section into its own type; `poorgit-ui` has the default keys, turns the theme's settings into styles and asks the terminal for its background. |
| `poorgit-platform` | What differs between systems: the shell and quoting for it, ptys, sockets, finding git, openers and the clipboard, file identity and permissions, and poorgit's directories. A difference goes here rather than behind a check in the crate that meets it. |
| `poorgit-git-hooks` | No code: its build script turns on the hooks in `.githooks` ([checks before a push](testing.md#checks-before-a-push)). |

Library crates name their root after the crate (`[lib] path = "src/poorgit_term.rs"`).

### Dependencies between crates

- The frontends are at the top: only `poorgit` depends on `poorgit-ui`, and only the Swift package uses `poorgit-ffi`. `poorgit-bridge` is below the frontends that aren't written in Rust, and never depends on UniFFI. `poorgit-json` only translates its commands and events.
- `poorgit-core` never depends on ratatui or crossterm. `apps/poorgit/tests/dependencies.rs` fails if any crate but `poorgit` and `poorgit-ui` is built from either.
- Only `poorgit-term` depends on libghostty-vt, only `poorgit-git` on gix, and only `poorgit-term`, `poorgit-diff`, `poorgit-renderer` and `poorgit-ui` on osc1717e, tests included. The same file checks it. A crate above takes the types of the one that owns the library, such as `poorgit_term::Style`.
- `poorgit-core` depends on `poorgit-hosting` and `poorgit-agents` only with the [features](internals/core.md#capabilities-and-optional-features) that need them.
- Frontends (`poorgit-ui`, `poorgit-ffi`, `poorgit-json`) and `poorgit-bridge` keep explicit dependencies on leaf crates rather than importing them through `poorgit-core` re-exports.
- Leaf crates stay ignorant of `Session`, `Command`, and `Event`.
- `poorgit-platform` depends on no other poorgit crate, so that any of them can use it.
- Start other programs with `poorgit_platform::command`, or `pty::command` for a pty, never `Command::new`. They leave out `GIT_DIR` and the other variables of a repository that git started poorgit for, such as from an alias or a hook.

## The terminal app

The app is a pure `update(Message) -> Vec<Effect>` over its state, tested without a terminal. The run loop carries out the effects and feeds their results back as messages. `Effect::Core` passes a command to the session, whose events come back as messages too.

```mermaid
flowchart LR
  input[Keys, mouse, focus] -- Message --> update["App::update"]
  update --> state[State] --> view[View]
  update -- Effect --> runner[Run loop]
  runner -- Message --> update
  runner -- Command --> session[poorgit-core session]
  session -- Event --> runner
  runner -- opens --> programs[Editor, links, clipboard]
  session -- reads and changes --> repo[poorgit-git]
  session -- starts --> renderer[Diff renderer in a pty]
  renderer -- rows with records --> session
```

All work on the repository goes through the session. The run loop does only what needs the terminal or the desktop, as [what the TUI still does](internals/core.md#what-the-tui-still-does) lists.

Quitting waits for work on tokio's blocking threads, so that a commit or push isn't cut off halfway. What may be slow and only fetches something to show, such as a query to GitHub, runs through `spawn_detached` instead, and stops when poorgit quits. The session's background fetch runs on a thread of its own for the same reason.

## The desktop app

`apps/mac` is a SwiftUI app for macOS. It draws rows that `poorgit-bridge` has made ready, and keeps no git rules of its own. [The desktop app](internals/desktop-app.md) says what crosses the bridge and what the app can't do yet.

## Diffs in a virtual terminal

A diff renderer is a program written for a terminal, so poorgit gives it one, rather than picking colours out of its output. Its output goes through these layers, the same for every UI:

```mermaid
flowchart LR
  program[git and the renderer] -- pty --> run[poorgit-renderer]
  run -- bytes --> vt["libghostty-vt, in poorgit-term"]
  vt -- "rows: text, styles, links, records" --> diff[poorgit-diff]
  vt -- rows --> ui[TUI or desktop app]
  diff -- lines, hunks, entities --> patch[Patch to stage]
```

1. `poorgit-renderer` runs git and the renderer in a pty as wide as the pane, so the renderer colours and lays out its output as in a shell.
2. `poorgit-term` feeds the bytes to `DiffTerminal`, a terminal without a screen. libghostty-vt, the terminal emulator of [Ghostty](https://ghostty.org), carries out the cursor movement, colours, erasing and OSC 8 links.
3. `DiffTerminal` reads the grid back as rows that any UI can draw. It keeps every row until it is read, and joins the lines that the terminal had to wrap.
4. An OSC 1717 record is tied to the cell that the cursor is on as it arrives. That is how poorgit knows what a row stands for, however the renderer drew it.

The virtual terminal is what lets a renderer that knows nothing of poorgit work without an adapter. A new UI takes the rows and doesn't have to parse escape sequences.

### Protocol

Renderers say what each row of their output shows with [OSC 1717](https://github.com/stefanhaller/diff-line-metadata-spec), by Stefan Haller. [osc1717e](https://github.com/garthdw/osc1717e/blob/main/docs/extensions.md) extends it with the entities that semdiff states. `poorgit-term` keeps the records with the rows that libghostty-vt prints, and `poorgit-diff` turns them into patches.
