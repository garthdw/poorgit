---
title: The desktop app
description: How the SwiftUI app reaches the core through poorgit-ffi and poorgit-bridge, and what it can't do yet.
page_type: concept
weight: 7
---

# The desktop app

The macOS app in `apps/mac` is a SwiftUI frontend of [the core](core.md). `poorgit-bridge` is between them, and `poorgit-ffi` is its bindings, which [UniFFI](https://mozilla.github.io/uniffi-rs/) generates. The app isn't released: `just run mac <repository>` builds and runs it. [#86](https://github.com/garthdw/poorgit/issues/86) tracks its decisions and what is left.

## The parts

| Part | Holds |
| --- | --- |
| `crates/poorgit-bridge` | `Bridge`, which opens a repository and takes each `BridgeCommand`. It answers through a callback with a `BridgeEvent`. |
| `crates/poorgit-ffi` | `CoreSession`, `FfiCommand`, `FfiEvent` and the rest of the bridge's types under the names that Swift has for them. |
| `apps/mac/Sources/PoorgitBindings`, `apps/mac/Sources/PoorgitFFI` | The generated bindings, which aren't checked in. `apps/mac/build.sh` writes them. |
| `apps/mac/Sources/PoorgitApp` | The views, and `PoorgitModel`, the state of one repository. Opening another makes a new model. |

[Testing](../testing.md#try-the-desktop-app) covers its tests, and how to drive the app without taking the focus.

## The bridge

The bridge owns the tokio runtime that the session runs on. `BridgeState` keeps what the core leaves to a frontend: the latest `Snapshot`, the trees of files, and the reviews and diffs open. It gives the app rows that are ready to draw, so that Swift decides nothing about git.

- **Types.** `poorgit-ffi` restates each type that crosses for UniFFI, one of the bridge's own, such as `BridgeCommand`, or of the core's, such as `BranchOp`. UniFFI takes the real type apart with the restatement, so one that drifts from it doesn't compile. What a type is for is documented where it is defined.
- **Paths.** Git's paths cross as bytes, with a `String` beside them to show. A commit can hold a path that isn't UTF-8. Swift also compares strings by canonical equivalence, so it would take two paths that git keeps apart for one.
- **Refreshes.** Most refreshes find nothing new. `RefreshedUnchanged` then stands in for a whole snapshot. `DiffOutdated` follows for each diff of uncommitted changes [whose files may have changed](diff-renderers.md#refreshes), and the app draws only those again.
- **Changes.** A frontend can have the changes of several commits, branches and pull requests open, as an editor does in its tabs. Each stays until `CloseChanges`, and an answer for one that is closed is dropped. `Failed` says which of them couldn't be loaded, or which diff. The app has one open at a time.
- **Diffs.** Each is in a slot, in place of the one that was there before. The app shows one at a time, so it uses one slot. Each also has an ID, which its updates carry, so that the app can drop what is left of an earlier one.
- **Place.** When the files of a diff change, the row in the middle of the view, or the nearest one left, stays where it is on screen. The app gives `nearest_kept_row` the rows from before and after, as only it knows which it has shown, and scrolls to the one it answers with. At the top, the view stays there. A refresh doesn't start over a diff being drawn; the app draws it again once that shows. [The TUI](diff-renderers.md#keeping-the-place) does the same.
- **Rows.** A row has the styles that the renderer gave it, and its place: the file, the kind of row and its lines. So the app draws a renderer's output as it is and styles git's own diff itself, and takes comments on either.

## What it can't do yet

- **Ask about the queue.** It declines every [question that holds the queue](core.md#changes), and doesn't show what waits.
- **Use a terminal.** A command that needs one fails, and a request for credentials gets an empty answer. Git signs commits only if gpg doesn't have to ask for a passphrase.
- **Rebase.** The core can, with the app's [sequence editor](rebase.md#poorgit-as-the-sequence-editor), but the bridge has no commands for it.
- **Stage lines, discard, resolve conflicts, push or pull.** The core does all of these, but the bridge has no commands for them.

The bridge also turns off two of the core's [optional features](core.md#capabilities-and-optional-features): pull requests on branches, and consumers. Reviews and agents follow `config.yml`.
