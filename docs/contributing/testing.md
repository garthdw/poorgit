---
title: Testing
description: Where each kind of test goes, and how to try a change in a real terminal.
page_type: guide
weight: 40
---

# Testing

Run everything with `cargo test`. The tests make their own repositories in temporary folders, and need only git.

## Checks before a push

CI doesn't run on macOS, because GitHub rarely has a Mac free. A pre-push hook runs the checks on your machine instead, and stops the push if one fails:

| Check | Runs | When a push changes |
|-------|------|---------------------|
| `just check` | Formatting, Clippy, also for Windows, and the Rust tests | Anything but the docs and `apps/mac` |
| `just check mac`, on a Mac | The desktop app's build and the tests of its bindings | Anything but the docs and the TUI's crates |

The hook leaves out `just check vscode`, as VS Code's window takes the focus. CI's `vscode` job runs it on a virtual display.

The first `cargo build`, `cargo test` or `cargo clippy` in a clone turns the hook on, by setting `core.hooksPath`. It leaves a `core.hooksPath` of your own alone. To turn the hook off, set `core.hooksPath` to another folder. To skip it once, run `git push --no-verify`.

The hook doesn't repeat a check that already passed on the same files, so run the two commands before you commit and the push is immediate. A plain `cargo test` doesn't count, because only the two commands record what passed.

`scripts/changed` lists the paths that each check skips. CI's jobs use the same lists. Its `swift-bindings` job builds and tests the bindings on Linux, but not the app, because Linux has no SwiftUI.

## Check the Windows build

Clippy checks that poorgit compiles for Windows, from any system. It doesn't cover the tests, many of which need Unix. CI's `windows` job also builds poorgit with MSVC on Windows, and starts it with `--version`. To build `poorgit.exe` without Windows, install [`cargo-zigbuild`](https://github.com/rust-cross/cargo-zigbuild), whose zig is the linker:

```sh
cargo zigbuild --bin poorgit --target x86_64-pc-windows-gnu
```

## Choose a test

| To test | Write |
|---------|-------|
| What a key does | A unit test in `poorgit-ui`. `update` takes a message and returns effects, so it needs no terminal. |
| What a panel draws | A unit test in `poorgit-ui`'s `view/tests.rs`, which draws into a buffer. |
| What a git command does | A test in `poorgit-git`, on a scratch repository. |
| What a command or change does in any UI | A test in `poorgit-core`, which sends it to a session and reads the events. Prefer this to a test of the same rule in a UI. |
| The command line's flags | A test in `apps/poorgit/tests/cli.rs`. |
| A rebase | A test in `apps/poorgit/tests/rebase.rs`, as git runs the built binary as its editor. |
| A call from Swift into the core | A test in `apps/mac/Tests/PoorgitBindingsTests`, for what crosses the bridge. Test the bridge's logic in `poorgit-bridge`. |
| How the extension uses VS Code | A test in `extensions/vscode/src/test`. |
| A renderer's real output | A recorded fixture in `crates/poorgit-term/tests/fixtures`, with a snapshot. |

Unit tests go at the end of the file they test. Once they pass about 1,000 lines, move them to a file of their own, such as `app/panes/tests.rs` for `app/panes.rs`, and leave `#[cfg(test)] mod tests;` in their place.

For a bug, write the failing test first. For a lazygit feature, port the scenario of its [integration test](porting.md#where-to-look).

Run git in a test with `poorgit_git::test_support::git` or `git_command`, which ignore your git config. A `Repo` or a session runs git itself, so a test of one calls `test_support::isolate` first. Otherwise your settings, such as `tag.gpgsign`, change what git does, and the test passes only on machines without them.

Write a script that a test runs as a program, such as a hook or a stand-in for `gh`, with `poorgit_git::test_support::write_executable`. Writing it with `std::fs::write` lets another test's process inherit the open file, so that Linux sometimes refuses to run the script with "Text file busy". A script run as `sh <script>` is only read, so `std::fs::write` is fine there.

### Keep the tests fast

Most of what the tests take is starting git, about 10,000 times for `poorgit-git` alone. macOS starts only so many programs a second, however many threads ask, so running more tests at once doesn't help. Start fewer programs:

- Put cases that leave each other alone in one repository, a directory each, as `repo_with_each` in `discard.rs` does. Discard or stage them one at a time, so that a failure names its case.
- Where each case needs a repository of its own, and together they take longer than the other tests, run them with `test_support::check_each`.
- Don't pass git long lists of paths more often than the test needs. On macOS, a program takes about a millisecond longer to start for each KB of its arguments.

## Record renderers again

After you upgrade semdiff, delta or difftastic:

1. Run `scripts/capture-renderer-fixtures.sh`, with all three on your `PATH`.
2. Run `cargo test -p poorgit-term`.
3. Review the changes with `cargo insta review`.

## Try a change in a terminal

Tests don't show how a screen looks, so also run a change to what poorgit draws:

1. Make a scratch repository with some changes. Don't use one that you care about.
2. Start poorgit in it, with a configuration folder of its own:

   ```sh
   cargo build
   tmux new -s try -c <repository> "$PWD/target/debug/poorgit" --use-config-dir <folder>
   ```

3. Check the change with git's own diff and with each renderer that it affects, with the diff focused and not.

## Try the desktop app

`swift test --package-path apps/mac` runs the desktop app's unit tests, once `apps/mac/build.sh` has built the bridge. They need no window.

A test of the desktop app must never take the focus from whoever is using the computer. Start the app only with `apps/mac/test-in-background.swift`, which gives the command that drives it the app's process ID in `POORGIT_PID`:

```sh
apps/mac/build.sh
apps/mac/test-in-background.swift <repository> <command>
```

The app opens behind the other windows. If it comes to the front, takes the keyboard or opens a menu, it quits at once and the script exits with 3. So press its controls through the Accessibility API, not with the mouse, and don't open its menus: give it a `config.yml` whose first renderer is the one to test, through `XDG_CONFIG_HOME`.

## Test the VS Code extension

`just check vscode` builds `poorgit-json` and the extension, and runs the tests in `extensions/vscode/src/test`. It needs pnpm and Node 24.5 or later. The first run downloads the oldest VS Code that the extension supports, by `engines` in its `package.json`, to `extensions/vscode/.vscode-test`. Each run has a new profile, a made-up repository and a stand-in for `gh`, which `fixture.ts` makes.

The tests run in the extension's own process, so they can run commands and read the editors. They can't press keys, or see the list, menus, dialogs and messages. Try a change to those by hand, with `just run vscode <repository>`.

## Take a screenshot

A pull request that changes what poorgit draws needs a screenshot from before and one from after. Use the same made-up repository and terminal size for both. With poorgit running as in the previous section, run this from another terminal:

```sh
tmux capture-pane -p -e -t try > after.txt
python3 -I scripts/ansi2svg.py after.txt after.svg
rsvg-convert -z 1.5 after.svg -o after.png    # brew install librsvg
```

## Update what is written from the code

A test fails when [Keybindings](../keybindings.md) doesn't match the default keys. Write the page again with:

```sh
UPDATE_DOCS=1 cargo test -p poorgit-ui documents_the_default_keybindings
```

Another fails when `docs-site/static/schema/config.json`, the schema that the docs site publishes for `config.yml`, doesn't match the config types. The schema comes from those types, their doc comments and `crates/poorgit-config/src/lazygit_settings.txt`, so write it again after changing a setting or running `scripts/lazygit-settings.sh`:

```sh
UPDATE_DOCS=1 cargo test -p poorgit-ui documents_the_config_schema
```

A third fails when `extensions/vscode/src/protocol.ts`, the VS Code extension's types, doesn't match the messages of `poorgit-json`. After changing those, write it again, and `just check vscode` shows what no longer fits them:

```sh
UPDATE_DOCS=1 cargo test -p poorgit-json writes_the_types_for_typescript
```
