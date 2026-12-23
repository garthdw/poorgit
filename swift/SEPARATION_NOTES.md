# Separation Notes: Swift Frontend Prototype

Observations from building `crates/poorgit-ffi` + `swift/` on top of `poorgit-core`.
Each entry records where a non-Rust frontend had to reach outside `poorgit-core`
or translate internal types.

## What worked cleanly

- **Single `Session` entry point**: `Session::open(repo, settings, fetched, on_event)`
  already owns background refresh/fetch timers and workflow state without any
  `ratatui` or `crossterm` dependency.
- **Feature-gated first slice**: `poorgit-core` compiles with
  `default-features = false`, skipping `pull-requests`, `reviews`, `agents`,
  and `consumers` for a much smaller initial FFI surface.
- **`Command::Render` + `Event::Rendered`**: Streaming diff renders work
  identically over a foreign callback interface; Swift only paints rows.

## Separation gaps discovered

### 1. Direct crate dependencies outside `poorgit-core`

`poorgit-ffi` currently had to depend on 6 sibling crates directly alongside
`poorgit-core`:

| Crate | Why `poorgit-ffi` needed it | Candidate core change |
| --- | --- | --- |
| `poorgit-filetree` | `Event::Refreshed` returns raw `Snapshot.files`, not a projected tree. `poorgit-ffi` keeps `FileTree` in `BridgeState`. | Move `FileTree` projection/state into `Session` (or an optional core view layer) if frontends shouldn't rebuild it. |
| `poorgit-git` | `Session::open` takes `Repo`; `Command::ToggleStaged` takes `Vec<File>`; `Snapshot` exposes `Head`, `Branch`, `Commit`, `UpstreamStatus`, `Operation`, `BString`. | Expose `Session::open_path(&Path)`, path-based `ToggleStaged(Vec<BString>)`. |
| `poorgit-term` | `Event::Rendered` yields `poorgit_term::Row` (`libghostty-vt` terminal rows). | Already decoupled from `ratatui`, though tightly coupled to terminal cells/styles. |
| `libghostty-vt` | `poorgit_term::Row` exposes `libghostty_vt::style::{Style, Color, Underline}` directly instead of re-exporting a frontend-neutral style type. | Re-export or wrap `Style` in `poorgit-term` so frontends don't depend on `libghostty-vt` directly. |
| `poorgit-renderer` | `Event::Rendered` yields `poorgit_renderer::Update`. | Re-export `Update` from `poorgit-core` (or wrap it). |
| `poorgit-config` | `Settings` (with a `Default`) holds `config::Git`, `config::Refresher`, `config::Features` and `config::Background`, so turning the optional features off means naming `config::Features`. | Re-export the config types from `poorgit-core`, or a loader helper. |

### 2. Async runtime ownership (resolved)

`Session::open` stores `Handle::current()`, so `Session::send` works from any
thread, Swift's main thread included. Only `Session::open` needs a runtime
entered, since it spawns the refresh and fetch timers; `CoreSession` owns a
`tokio::runtime::Runtime` and enters it there.

### 3. `Snapshot` ownership and local UI-state mutations

In this prototype, `poorgit-ffi` holds `BridgeState { snapshot, tree,
commit_files }`: the working tree's files and the latest loaded commit's files,
each with its own `FileTree`. Toggling tree view or collapsing a directory
doesn't touch git, so it re-projects just that tree immediately and pushes
`FilesChanged` or `CommitFilesLoaded` to Swift.

This raises an architectural question for `poorgit-core`:

- Keep `Snapshot` as raw data from `Session` (current design), and let a shared
  projection layer (or each frontend) own `FileTree`?
- Or move `FileTree` + snapshot caching into `Session` so every frontend gets
  identical sorting, compression, and collapse semantics?

### 4. Error types & `BString`

- `Event` variants return `String` for most errors, `BranchFailure` for branches,
  `RebaseFailure` for rebases, etc., with no shared `Display`/UniFFI error mapping.
- File paths use `bstr::BString` throughout, and cross as bytes (Swift `Data`)
  through one `custom_type`, with a `display_path` on rows for the text shown.
  A non-UTF-8 path from history survives the round trip, and Swift compares
  paths byte for byte rather than by canonical equivalence, as it does a
  `String`, so an NFC and an NFD spelling of one name stay apart (#86).

### 5. `libghostty-vt` in a native macOS app

Rendering `poorgit_term::Row` runs reuses the exact OSC 1717 + syntax highlighting
pipeline as the TUI, which works great for a monospace diff view, **but** pulls
Zig/`libghostty-vt` into the macOS native library build. Worth comparing against
a structured `poorgit-diff` hunk/line payload for a native SwiftUI diff view.

### 6. Commands and events across the bridge

`CoreSession` takes one `send(FfiCommand)` and answers through one
`SessionListener::on_event(FfiEvent)`, mirroring the core's `Command` and
`Event` (#94). The core's own enums can't cross as they are: UniFFI has no
`Result` inside an enum, no `usize`, `Arc<[T]>`, `[u8; N]` or `&'static str`,
and `Snapshot` and `Update` are shaped for the TUI.

- Types whose fields UniFFI already carries cross with `#[uniffi::remote]`
  (`CommitOp`, `BranchOp`, `BranchFailure`, `DiscardLoss`, `Operation`,
  `PipeKind` and what they hold).
- The commit graph crosses as each row's pipes, re-exported from
  `poorgit-graph` through `poorgit-core`, rather than `Graph::render`'s
  box-drawing text, so Swift draws its lanes with curves and colours.
  The restatement is checked against the real type when it compiles.
- `convert_event` names every `Event` variant, so a new one doesn't compile
  until the bridge decides on it, except those of the core's optional features:
  Cargo turns those on for the whole workspace, so they share a wildcard arm.
- `ToggleStaged`, `DiffFile`, `DiffCommitFile` and the tree toggles still read
  the bridge's `BridgeState`, until the core keeps file trees (#93).

### 7. Reviewing diffs

A row crosses with both its terminal styling and an `FfiRowPlace`, the file, kind
and lines it shows. So one view draws a renderer's output as it is, and git's own
diff natively, and takes comments on either. This answers the question in section
5: neither payload alone is enough.

Review state started in the bridge and moved to `poorgit-core` as `Review` and
`ShownDiff`, since the TUI holds the same in `poorgit-ui/src/reviews.rs`. What is
still written twice, or would be next:

| What | Now in | Could go to |
| --- | --- | --- |
| Review state: threads, viewed marks, stale heads | `poorgit-ui` `reviews.rs`, and `Review` | The TUI adopts `Review` |
| Which agent is offered first, and grouping agents | `poorgit-ui`, Swift | `poorgit_core::agents` |
| Selecting lines, hunks and entities | `poorgit-ui` `selection.rs` | `poorgit-diff` |
| File tree settings, and the paths a node diffs | `poorgit-ui`, the bridge | `poorgit-filetree`, or the session (#93) |
| Planning commits and rebases | `poorgit-ui` `app.rs` | `poorgit_core::rebase` |
| Wording of losses and failures | `poorgit-ui` | `poorgit-core` |

`ShownDiff::update` works out every row's lines again for each update, which
grows with the square of a diff's length.
