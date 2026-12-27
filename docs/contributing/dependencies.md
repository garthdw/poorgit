---
title: Dependencies
description: What each dependency is for, and what was considered instead.
page_type: reference
weight: 60
---

# Dependencies

A dependency is added with `cargo add` at its latest version with the first code that uses it, to the workspace's `[workspace.dependencies]` and then by `.workspace = true` in the crate. This lists what each is for; versions live in `Cargo.toml` only.

## Git and services

| Need | Crate | Used in | Notes |
| --- | --- | --- | --- |
| Git reads | `gix` (git dependency on [GitoxideLabs/gitoxide](https://github.com/GitoxideLabs/gitoxide), by commit) | `poorgit-git` | Status, diff, log, refs, worktrees, and watching for changes. gix opens a reftable repository but can't read its refs (`HEAD` included), so reads there go through the git CLI; a test fails once gix learns reftable. Pinned by commit for what it has yet to release. |
| Git writes | none: the `git` CLI | `poorgit-git` | Commit, `apply --cached`, rebase, stash, push and fetch, so that hooks, signing, credential helpers and the sequence editor behave as in git. |
| GitHub | none: the `gh` CLI, as `gh api` | `poorgit-hosting` | gh holds the logins, Enterprise hosts and proxies, so no HTTP or TLS crate is needed. Without gh, or logged out, there are no pull requests. |
| Times | `jiff` | `poorgit-hosting` | When a comment on a pull request was made. |
| Hashes | `sha2` | `poorgit-hosting`, `poorgit-claude` | GitHub names a file of a pull request's diff by the SHA-256 of its path, and Claude Code a session's key by that of its socket's path. |
| Message IDs | `uuid` | `poorgit-claude` | |

## Diffs

| Need | Crate | Used in | Notes |
| --- | --- | --- | --- |
| [Virtual terminal](architecture.md#diffs-in-a-virtual-terminal) | `libghostty-vt` | `poorgit-term`; its style types in `poorgit-ui`, `poorgit-bridge` and `poorgit-json` | Runs a renderer's output as a terminal would, and gives back its rows. More [below](#the-virtual-terminal). |
| Renderer records | `osc1717e` (git dependency on [garthdw/osc1717e](https://github.com/garthdw/osc1717e), by tag) | `poorgit-term`, `poorgit-diff`, `poorgit-renderer`, `poorgit-ui` | Reads the records of [OSC 1717](https://github.com/stefanhaller/diff-line-metadata-spec) and defines the [osc1717e extensions](https://github.com/garthdw/osc1717e/blob/main/docs/extensions.md) to it. Its own repository so that semdiff, which writes them, shares the definition. A change to an extension is made and tagged there, then taken up here. |
| PTY | `portable-pty`, `libc` | `poorgit-platform` | Renderers check for a terminal before colouring. A stopped render hangs up git's whole process group with `libc::killpg`, since portable-pty signals git alone and a pager git started would keep the pty open. On Windows it kills git alone. |
| File identity | `same-file` | `poorgit-platform`, on Windows | Compares file IDs, to find how a name is spelled on disk. The standard library has them only on Unix. |
| Templates | `minijinja` | `poorgit-renderer` | Renderer and patch commands. `poorgit_platform::shell` quotes the values. |

## Frontends

| Need | Crate | Used in | Notes |
| --- | --- | --- | --- |
| TUI | `ratatui`, `crossterm` (`event-stream`) | `poorgit-ui` | Nothing below `poorgit-ui` may depend on either. |
| Swift bindings | `uniffi` | `poorgit-ffi` | Generates the desktop app's bindings from the Rust types. |
| Theme | `terminal-colorsaurus` | `poorgit-ui` | Picks the dark or light [cyberdream](https://github.com/scottmckendry/cyberdream.nvim) palette and fills `colorScheme`. |
| Author colours | `md-5`, `hsluv` | `poorgit-ui` | A colour from the hash of the author's name, as lazygit picks it. |
| Text width | `unicode-width` | `poorgit-ui` | The columns that text takes, such as for the tab stops of a conflicted file; ratatui depends on it already. |
| Markdown | `pulldown-cmark` | `poorgit-ui` | The text of pull requests and comments. |
| Images | `image`, `base64` | `poorgit-ui` | Fits a pull request's images to their cells and sends them to the terminal. |
| Emoji | `emojis` | `poorgit-ui` | `git.parseEmoji`'s shortcodes, GitHub's. |

## Shared

| Need | Crate | Used in | Notes |
| --- | --- | --- | --- |
| Async | `tokio` | `poorgit-core` and the frontends | The session's timers and its work on blocking threads. The TUI's run loop also uses `futures` to read terminal events. |
| Config | `serde`, `serde-saphyr` (YAML), `serde_ignored`, `schemars` | `poorgit-config` | `config.yml` with lazygit's key names. `serde-saphyr` runs with `strict_booleans`, since lazygit reads YAML 1.2, and `serde_ignored` lists the keys poorgit doesn't know so they warn rather than fail. `schemars` writes the published JSON schema from the same types. |
| JSON | `serde_json` | Most crates | What renderers, gh and agents print, and the change that poorgit passes to itself as git's sequence editor. |
| Directories | `dirs` | `poorgit-platform`, `poorgit-claude` | The config, state and cache directories, and the home directory that Claude Code's sessions are under. |
| Patterns | `regex` | Several crates | Mostly what git prints, such as hunk headers and reflog messages. |
| Temporary files | `tempfile` | Several crates | Such as a copy of the index, or what an editor run in the background prints, kept off the screen. |
| Errors | `anyhow` | Most crates | |

## Tests and benchmarks

`pretty_assertions` shows the difference between two values, `insta` holds snapshots of real renderers' output, `tempfile` makes the scratch repositories, and `criterion` runs the [benchmarks](performance.md).

## The virtual terminal

`libghostty-vt` is a git dependency on the `ghostty-main` branch of [garthdw/libghostty-rs](https://github.com/garthdw/libghostty-rs/tree/ghostty-main), pinned by commit. The branch is [Uzaaft/libghostty-rs](https://github.com/Uzaaft/libghostty-rs) with a newer Ghostty, for fixes that no libghostty-vt release has yet.

- **Records:** `effect::OnUnknownSequence` with `Terminal::set_unknown_max_bytes` hands over the OSC 1717 sequences that libghostty doesn't know. It does so synchronously during `vt_write`, so they can be tied to the cursor's cell.
- **Reading rows:** `Terminal::grid_ref` reads the grid a cell at a time, OSC 8 links included. Rows are read once they are in the scrollback too, which `render::RowIterator` and `CellIterator` don't reach.
- **Building:** the `vendored` feature builds libghostty with Zig from the source of a Ghostty commit, which it downloads into `target/`, so CI needs Zig. `scripts/libghostty.sh` builds that commit once for every checkout, linked through a Cargo `links` override for `ghostty-vt` that skips `libghostty-vt-sys`'s build script. `scripts/check` has an override of its own for the Clippy run for Windows, which links nothing and so needs no library.
- **Git tags:** Ghostty's build asks git for its version. `.cargo/config.toml` sets `GIT_CEILING_DIRECTORIES` so that git doesn't find poorgit's repository and reject a poorgit tag on `HEAD` as Ghostty's.
- **Speed:** `debug = false` for `libghostty-vt-sys` in the `dev` and `release` profiles keeps development and profiling builds from building it in Zig's slow Debug mode.

## Considered

- **git2 (libgit2):** fuller write APIs than gix, but a C dependency, [slower at reading](performance.md#gix-rather-than-git2) and with no reftable support in a release. poorgit writes through the CLI anyway. libgit2 2.0 reads reftable, so look again once it is released.
- **grit (`grit-lib`):** pure Rust, and reads reftable, but slower than gix, its hunks differed from git's in 49 of 23,000 files, and its API changes often, with a breaking 0.6 on the way.
- **vt100:** `Callbacks::unhandled_osc` would also capture OSC 1717, but it keeps no OSC 8 links in its cells. It is the fallback if libghostty-vt doesn't work out.
- **alacritty_terminal:** drops OSC sequences it doesn't handle.
- **ansi-to-tui:** colours only; no cursor movement, links or OSC.
