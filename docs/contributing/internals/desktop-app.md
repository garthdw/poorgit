---
title: The desktop app
description: How the SwiftUI app reaches the core through poorgit-ffi, and what it can't do yet.
page_type: concept
weight: 7
---

# The desktop app

The macOS app in `swift/` is a SwiftUI frontend of [the core](core.md). `poorgit-ffi` is the bridge between them, with bindings that [UniFFI](https://mozilla.github.io/uniffi-rs/) generates. The app isn't released: `just run mac <repository>` builds and runs it. [#86](https://github.com/garthdw/poorgit/issues/86) tracks its decisions and what is left.

## The parts

| Part | Holds |
| --- | --- |
| `crates/poorgit-ffi` | `CoreSession`, which opens a repository and takes each `FfiCommand`. It answers through a `SessionListener` with an `FfiEvent`. |
| `swift/Sources/PoorgitBindings`, `swift/Sources/PoorgitFFI` | The generated bindings, which aren't checked in. `swift/build.sh` writes them. |
| `swift/Sources/PoorgitApp` | The views, and `PoorgitModel`, the state of one repository. Opening another makes a new model. |

[Testing](../testing.md#try-the-desktop-app) covers its tests, and how to drive the app without taking the focus.

## The bridge

The bridge owns the tokio runtime that the session runs on. `BridgeState` keeps what the core leaves to a frontend: the latest `Snapshot`, the trees of files, the open `Review` and the diff shown. It gives the app rows that are ready to draw, so that Swift decides nothing about git.

- **Types.** A core type that crosses as it is, such as `BranchOp`, is restated for UniFFI. UniFFI takes the real type apart with the restatement, so one that drifts from the core doesn't compile.
- **Paths.** Git's paths cross as bytes, with a `String` beside them to show. A commit can hold a path that isn't UTF-8. Swift also compares strings by canonical equivalence, so it would take two paths that git keeps apart for one.
- **Refreshes.** Most refreshes find nothing new. `RefreshedUnchanged` then stands in for a whole snapshot, and only the diff may need drawing again.
- **Diffs.** There is one at a time. Each has an ID, which its updates carry, so that the app can drop what is left of an earlier one.
- **Rows.** A row has the styles that the renderer gave it, and its place: the file, the kind of row and its lines. So the app draws a renderer's output as it is and styles git's own diff itself, and takes comments on either.

## What it can't do yet

- **Ask about the queue.** It declines every [question that holds the queue](core.md#changes), and doesn't show what waits.
- **Use a terminal.** A command that needs one fails, and a request for credentials gets an empty answer. Git signs commits only if gpg doesn't have to ask for a passphrase.
- **Rebase.** Git needs the `poorgit` binary as its [sequence editor](rebase.md#poorgit-as-the-sequence-editor) ([#142](https://github.com/garthdw/poorgit/issues/142)).
- **Stage lines, discard, resolve conflicts, push or pull.** The core does all of these, but the bridge has no commands for them.

The bridge also turns off two of the core's [optional features](core.md#capabilities-and-optional-features): pull requests on branches, and consumers. Reviews and agents follow `config.yml`.
