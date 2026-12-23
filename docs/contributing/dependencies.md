---
title: Dependencies
description: What each dependency is for, and what was considered instead.
page_type: reference
weight: 60
---

# Dependencies

A dependency is added with `cargo add` at its latest version with the first code that uses it, to the workspace's `[workspace.dependencies]` and then by `.workspace = true` in the crate. This lists what each is for; versions live in `Cargo.toml` only.

| Need | Crate | Crate it lands in | Why / notes |
| --- | --- | --- | --- |
| TUI | `ratatui`, `crossterm` (`event-stream`) | `poorgit-ui` | As in brew-changes-rs |
| Async | `tokio`, `futures` | `poorgit-ui`, `poorgit-renderer`, `poorgit-git` | Run loop, processes, streaming renderer output |
| Diff pane terminal | `libghostty-vt` (git dependency on [Uzaaft/libghostty-rs](https://github.com/Uzaaft/libghostty-rs)) | `poorgit-term` | As in [benches](https://github.com/garthdw/benches). `effect::OnUnknownSequence` with `Terminal::set_unknown_max_bytes` hands over the OSC 1717 sequences libghostty doesn't know, synchronously during `vt_write`, so they can be tied to the cursor's cell. Cells hold OSC 8 links. `Terminal::grid_ref` reads the grid a cell at a time, as rows are read once they are in the scrollback too, which `render::RowIterator`/`CellIterator` don't reach. The `vendored` feature builds libghostty with Zig from a release tarball it downloads into `target/`, so CI needs Zig. `scripts/libghostty.sh` builds that release once for every checkout, linked through a Cargo `links` override for `ghostty-vt` that skips `libghostty-vt-sys`'s build script. Ghostty's build asks git for its version, and `.cargo/config.toml` sets `GIT_CEILING_DIRECTORIES` so that git doesn't find poorgit's repository and reject a poorgit tag on `HEAD` as Ghostty's. `debug = false` for `libghostty-vt-sys` in the `dev` and `release` profiles keeps development and profiling builds from building it in Zig's slow Debug mode. |
| Renderer records | `osc1717e` (git dependency on [garthdw/osc1717e](https://github.com/garthdw/osc1717e), by tag) | `poorgit-term`, `poorgit-diff`, `poorgit-renderer`, `poorgit-ui` | Reads the records of [OSC 1717](https://github.com/stefanhaller/diff-line-metadata-spec) and defines the [osc1717e extensions](https://github.com/garthdw/osc1717e/blob/main/docs/extensions.md) to it. Its own repository so that semdiff, which writes them, shares the definition. A change to an extension is made and tagged there, then taken up here. |
| PTY | `portable-pty`, `libc` | `poorgit-platform` | Renderers check for a terminal before colouring. A stopped render hangs up git's whole process group with `libc::killpg`, since portable-pty signals git alone and a pager git started would keep the pty open. |
| Git reads | `gix` | `poorgit-git` | Status, diff, log, refs, worktrees. gix opens a reftable repo but can't read its refs (`HEAD` included), so reads there go through the git CLI, as lazygit's do; a test fails once gix learns reftable. |
| Git writes | the `git` CLI via `tokio::process` | `poorgit-git` | Commit, `apply --cached`, rebase, stash, push and fetch, so that hooks, signing, credential helpers and the sequence editor behave as in git. |
| Config | `serde`, `serde-saphyr` (YAML), `serde_ignored`, `schemars` | `poorgit-config` | `config.yml` with lazygit's key names. `serde-saphyr` runs with `strict_booleans`, since lazygit reads YAML 1.2, and `serde_ignored` lists the keys poorgit doesn't know so they warn rather than fail. `schemars` writes the published JSON schema from the same types. |
| Templates | `minijinja`, `shlex` | `poorgit-renderer` | Renderer and patch commands; values are shell-quoted |
| Theme | `terminal-colorsaurus` | `poorgit-ui` | Picks the dark or light [cyberdream](https://github.com/scottmckendry/cyberdream.nvim) palette and fills `colorScheme` |
| Width | `unicode-width` | `poorgit-ui` | |
| Errors | `anyhow` | all | |
| JSON | `serde_json` | `poorgit-renderer`, `poorgit-hosting` | `consumersCommand` and `fileOrderCommand` output; GitHub's pull requests and their cache |
| SHA-256 | `sha2` | `poorgit-hosting` | GitHub names a file of a pull request's diff by the SHA-256 of its path, in the URL of one of its lines |
| GitHub | none: the `gh` CLI, as `gh api graphql` | `poorgit-hosting` | gh holds the logins, Enterprise hosts and proxies, so no HTTP or TLS crate is needed. Without gh, or logged out, there are no pull requests. |
| Directories | `dirs` | `poorgit-platform`, `poorgit-claude` | The config, state and cache directories, and the home directory that Claude Code's sessions are under |
| Patterns | `regex` | `poorgit-diff` | Hunk headers and the line a submodule's section of a diff opens with, as lazygit matches them |
| Emoji | `emojis` | `poorgit-ui` | `git.parseEmoji`'s shortcodes, GitHub's, in place of the 4,790 of lazygit's kyokomi/emoji |
| Text width | `unicode-width` | `poorgit-ui` | The column each character of a conflicted file ends at, so its tabs go to the stops `gui.tabWidth` sets, as gocui lays them out; ratatui depends on it already |
| Temporary files | `tempfile` | `poorgit-ui` | What an editor or opener run in the background prints, kept off the screen |
| Tests | `pretty_assertions`, `insta`, `tempfile` | dev | Golden renderer output and screens; scratch repos. End-to-end tests drive the binary in tmux, as in brew-changes-rs. |

## Considered

- **git2 (libgit2):** fuller write APIs than gix, but a C dependency, [slower at reading](performance.md#gix-rather-than-git2) and with no reftable support in a release. poorgit writes through the CLI anyway. libgit2 2.0 reads reftable, so look again once it is released.
- **grit (`grit-lib`):** pure Rust, and reads reftable, but slower than gix, its hunks differed from git's in 49 of 23,000 files, and its API changes often, with a breaking 0.6 on the way.
- **vt100:** `Callbacks::unhandled_osc` would also capture OSC 1717, but it keeps no OSC 8 links in its cells. It is the fallback if libghostty-vt doesn't work out.
- **alacritty_terminal:** drops OSC sequences it doesn't handle.
- **ansi-to-tui:** colours only; no cursor movement, links or OSC.

## Profiling

`cargo build --profile profiling`, then `samply record target/profiling/poorgit`. [performance.md](performance.md) covers the benchmarks.
