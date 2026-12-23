---
title: Installation
description: Install poorgit with Homebrew, a prebuilt binary or Cargo.
page_type: guide
weight: 10
---

# Installation

poorgit runs on macOS and Linux. It is one binary, and it runs your own `git`, so you need git on your `PATH`.

## Install with Homebrew

```sh
brew install garthdw/tap/poorgit
```

This installs a prebuilt binary on Apple silicon and on Linux, for x86-64 and ARM.

## Install a prebuilt binary

1. Download the archive for your system from the [latest release](https://github.com/garthdw/poorgit/releases/latest).
2. Unpack it, and move `poorgit` to a folder on your `PATH`.

On macOS, a binary that you download with a browser is in quarantine, and macOS refuses to open it. Remove the mark with `xattr -d com.apple.quarantine poorgit`.

## Install with Cargo

Building from source needs a recent stable Rust toolchain and [Zig](https://ziglang.org) 0.17 on your `PATH`. Zig builds the terminal that the diff runs in.

```sh
cargo install --git https://github.com/garthdw/poorgit --locked poorgit
```

Cargo also builds for systems without a prebuilt binary, such as Intel Macs.

## Optional programs

| Program | What it adds |
|---------|--------------|
| [semdiff](https://github.com/garthdw/semdiff) | A diff by function, and [staging by function and statement](semdiff.md). |
| [delta](https://github.com/dandavison/delta), [difftastic](https://github.com/Wilfred/difftastic) | Other [diff renderers](diff-renderers.md). |
| [GitHub CLI](https://cli.github.com) | Your branches' [pull requests](using/pull-requests.md). Log in with `gh auth login`. |
| A [Nerd Font](https://www.nerdfonts.com) | Icons, once you set `gui.nerdFontsVersion`. |

## Check the installation

Run `poorgit --version`, which prints `poorgit dev-` and a commit's hash if you built it with Cargo. Then run `poorgit` in a git repository, and press `q` to quit.
