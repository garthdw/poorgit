# Contributing

poorgit is a shared core in Rust with UI layers on top: a terminal app, and native apps for macOS and, later, Windows. [Goals](docs/contributing/goals.md) says where it is going.

## Set up

You need:

- **Rust**, through [rustup](https://rustup.rs). `rust-toolchain.toml` pins the version, and rustup installs it on the first `cargo` command.
- **[Zig](https://ziglang.org) 0.17**, which builds the terminal that the diff runs in.
- **git**.

Some tasks need more:

- tmux, to check what poorgit draws in a real terminal.
- A Mac with macOS 14 or later and Swift 6, to build the desktop app.
- semdiff, delta and difftastic, to record their output for the tests.
- Vale, Hugo, Go and Node, to check the docs: `brew install vale hugo go node`.

Build poorgit and run it on a repository that you don't mind changing:

```sh
cargo run --bin poorgit -- <repository>
```

The first build of each checkout or worktree also builds the terminal with Zig, which takes about a minute on a recent Mac. To build it only once, run `scripts/libghostty.sh` and add the config it prints to `~/.cargo/config.toml`. Every checkout then links that build, until a dependency bump moves to another Ghostty release and you run the script again.

## Find your way

| Path | Holds |
| --- | --- |
| `apps/` | What a user runs |
| `crates/` | The Rust library crates, with one for each area |
| `extensions/` | What plugs into another program |
| `crates/poorgit-core` | The core that every UI is built on |
| `crates/poorgit-ui`, `apps/poorgit` | The terminal app, and its command line |
| `apps/mac`, `crates/poorgit-ffi`, `crates/poorgit-bridge` | The macOS app, its bindings, and the bridge from them to the core |
| `docs/` | The docs, which `docs-site/` builds into a site |
| `scripts/` | Tools for benchmarks, screenshots, recorded output and the docs |

Read [Architecture](docs/contributing/architecture.md) first. The [contributor docs](docs/contributing/_index.md) cover [testing](docs/contributing/testing.md), [porting from lazygit](docs/contributing/porting.md) and the [notes on each area](docs/contributing/internals/_index.md).

## Choose what to work on

[The milestones](https://github.com/garthdw/poorgit/milestones) hold the main work, and [the issues](https://github.com/garthdw/poorgit/issues) the rest of what is planned. poorgit doesn't aim to have all of lazygit's features. For anything that has no issue, open an issue before you write the code.

A new issue gets the `unverified` label, unless the repository's owner opened it. Once someone has reproduced the bug, or checked that poorgit lacks the feature, a maintainer removes it.

For a feature that lazygit has, [start from what lazygit does](docs/contributing/porting.md). poorgit differs where that loses work, or where another behaviour suits it better. Say why in the area's notes.

## Make a change

- **Write the test first.** For a bug, start with a test that fails. For a feature of lazygit's, its integration test is a good scenario to start from.
- **Put it in the right layer.** What every UI needs goes in `poorgit-core` or a crate below it, and only drawing and input in a UI.
- **Look at it in a terminal.** Tests don't show how a screen looks, so [run any change to what poorgit draws](docs/contributing/testing.md#try-a-change-in-a-terminal).
- **Keep examples generic.** Don't copy code or names from private projects into tests, fixtures or docs.
- **Update the docs** in the same change when it makes a page wrong or incomplete.
- **Follow the code style** in [AGENTS.md](AGENTS.md), which applies to people and coding agents alike.

## Check it

```sh
scripts/check rust      # `just check`: formatting, Clippy and the tests
scripts/check swift     # `just check mac`: the desktop app, on a Mac
scripts/docs            # `just docs`, if you changed the docs
```

`git push` runs the first two when the change needs them and they haven't passed yet, through [a hook that Cargo turns on](docs/contributing/testing.md#checks-before-a-push). With [just](https://just.systems) installed, `just` lists the other recipes.

## Send it

- Branch from `main`, with one change per pull request.
- If a refactor makes the change clearer, put it in a commit of its own first.
- Say what you checked, and what you couldn't.
- Keep the subject of a commit under 51 characters. When it needs a body, write a list of reasons, with lines under 73 characters.
- For a change to what poorgit draws, add [screenshots](docs/contributing/testing.md#take-a-screenshot) from before and after.

Contributions are licensed under the [MIT license](LICENSE).
