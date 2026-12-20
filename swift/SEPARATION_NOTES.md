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
| `poorgit-config` | `Session::open` takes `config::Git`, `config::Refresher`, `config::Features`, `config::Background`. | Provide a `Settings` builder or loader helper in `poorgit-core`. |

### 2. Async runtime ownership

`Session::open` and `Session::send` both assume an active Tokio runtime on the
calling thread (`Session::send` calls `tokio::task::spawn_blocking` directly
instead of storing `Handle::current()`). Sending `FfiCommand::Refresh` from
Swift's main thread panicked across FFI until every `session.send` call entered
the owned `tokio::runtime::Runtime`.

**Core fix candidate:** Store `tokio::runtime::Handle::current()` on `Session`
at `Session::open` so `Session::send` can be called safely from any thread.

### 3. `Snapshot` ownership and local UI-state mutations

In this prototype, `poorgit-ffi` holds `BridgeState { snapshot, tree }`. Toggling
tree view or collapsing a directory doesn't touch git, so it re-projects the
cached `Snapshot` immediately and pushes a new `FfiSnapshot` to Swift.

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
  (`CommitOp`, `BranchOp`, `BranchFailure`, `DiscardLoss` and what they hold).
  The restatement is checked against the real type when it compiles.
- `convert_event` names every `Event` variant, so a new one doesn't compile
  until the bridge decides on it, except those of the core's optional features:
  Cargo turns those on for the whole workspace, so they share a wildcard arm.
- `ToggleStaged`, `DiffFile`, `DiffCommitFile` and the tree toggles still read
  the bridge's `BridgeState`, until the core keeps file trees (#93).

### 7. `--no-default-features` warnings in `poorgit-core`

Compiling `poorgit-core` with `default-features = false` succeeds, but warns
about an unused `capabilities` binding and unreachable refusal handler in
`crates/poorgit-core/src/session.rs:1091-1156` when all optional feature flags
are off.
