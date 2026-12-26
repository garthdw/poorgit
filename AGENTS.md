# Rust coding guidelines

- Prioritize code correctness and clarity. Speed and efficiency are secondary priorities unless otherwise specified.
- Do not write organizational or comments that summarize the code. Comments should only be written in order to explain "why" the code is written in some way in the case there is a reason that is tricky / non-obvious.
- Prefer implementing functionality in existing files unless it is a new logical component. Avoid creating many small files.
- Avoid using functions that panic like `unwrap()`, instead use mechanisms like `?` to propagate errors.
- Be careful with operations like indexing which may panic if the indexes are out of bounds.
- Never silently discard errors with `let _ =` on fallible operations. Always handle errors appropriately:
  - Propagate errors with `?` when the calling function should handle them
  - Use `.log_err()` or similar when you need to ignore errors but want visibility
  - Use explicit error handling with `match` or `if let Err(...)` when you need custom logic
  - Example: avoid `let _ = client.request(...).await?;` - use `client.request(...).await?;` instead
- When implementing async operations that may fail, ensure errors propagate to the UI layer so users get meaningful feedback.
- Never create files with `mod.rs` paths - prefer `src/some_module.rs` instead of `src/some_module/mod.rs`.
- When creating new crates, prefer specifying the library root path in `Cargo.toml` using `[lib] path = "...rs"` instead of the default `lib.rs`, to maintain consistent and descriptive naming (e.g., `main.rs`).
- Avoid creative additions unless explicitly requested
- Use full words for variable names (no abbreviations like "q" for "queue")
- Use variable shadowing to scope clones in async contexts for clarity, minimizing the lifetime of borrowed references.
  Example:
  ```rust
  executor.spawn({
      let task_ran = task_ran.clone();
      async move {
          *task_ran.borrow_mut() = true;
      }
  });
  ```

# Project workflow

- Decisions and follow-ups are recorded on GitHub issues, not in agent memory. Before starting work on an issue, read its comments: decisions recorded there are settled.
- How-tos and conventions belong in this file, `docs/` or a skill, never only in an agent's memory.
- Never rewrite pushed history: no force push, no amending a pushed commit. Restack by merging the base in.
- Every issue gets one type label (`feature`, `bug`, `perf`, `chore`, `docs`, `exploration`, `tracker`); `needs-decision` and `parked` mark status.
- An issue also gets a label for each area it changes: `core` (the shared crates), `tui` (the terminal app) and `mac` (the native macOS app, its bindings in `poorgit-ffi` included). One that changes none, such as CI, gets none.
- An issue that only affects one operating system also gets `os:macos`, `os:linux` or `os:windows`. The desktop app's issues don't need `os:macos`, as `mac` implies it.
- A milestone is a deliverable: something that ships, with a description that says when it's done. It closes when it ships, and its "decisions and order" tracker issue drives it (the `milestone` skill). Ongoing concerns, such as performance, are labels, not milestones.
- How-tos live as skills in `.claude/skills`: `pr`, `milestone`, `bump-deps`, `release`, `verify-tui`, `lazygit-reference`. Read the one that fits before starting.
- Update the docs in the same change: the page a user reads (`docs/`), and the area's notes (`docs/contributing/internals/`). `docs/contributing/writing-docs.md` has the rules, and `scripts/docs` checks them.

# Project

poorgit is a git client built as a shared Rust core (`poorgit-core`) with UI layers on top: a ratatui TUI, a native macOS app and, as a goal, a native Windows app (`docs/contributing/goals.md`). See `docs/contributing/architecture.md` for the crates. It began as a partial port of a [lazygit fork](https://github.com/garthdw/lazygit), which `$LAZYGIT` names a checkout of; `docs/contributing/porting.md` says when to follow it and how to find its behaviour.

- What another UI would need too goes in the core or a crate below it, not in a UI.
- What a user runs lives in `apps/`, the libraries it is built from in `crates/`, and what plugs into another program, such as VS Code, in `extensions/`.
- Work goes in the library crate that owns the area (`docs/contributing/architecture.md#crates`), never in the `poorgit` binary crate, which only wires them together. Create a new crate for an area that has none, rather than growing an unrelated one.
- Add dependencies with `cargo add` at their latest version, to `[workspace.dependencies]`, used from crates with `.workspace = true`.

## Commands

```sh
just check                                          # fmt, clippy and tests; the pre-push hook skips what this has passed
just check mac                                      # build the SwiftUI app and test its bindings, after changing what poorgit-ffi uses
just check vscode                                   # test the extension in a VS Code of its own; takes the user's focus
just protocol-types                                 # rewrite the extension's types after changing poorgit-json's messages
scripts/capture-renderer-fixtures.sh                # recapture renderer output after upgrading one, then `cargo insta review`
scripts/lazygit-settings.sh                         # relist lazygit's settings after updating the fork
scripts/lazygit-icons.sh                            # regenerate lazygit's file icons after updating the fork
apps/mac/build.sh                                   # build the desktop app
swift test --package-path apps/mac                  # the desktop app's unit tests, after building it
apps/mac/test-in-background.swift <repository> <command>  # the only way to start it for a test: never take the user's focus
just run vscode <repository>                        # build poorgit-json and the extension, and open VS Code with it; takes the user's focus
scripts/docs                                        # lint the docs, check their links and build the site
scripts/bench.sh                                    # benchmarks on a large repository, against their budgets
cargo build --profile profiling                     # release with symbols
samply record target/profiling/poorgit ...         # profile; opens the Firefox Profiler
```

Collect a profile with samply before guessing at a hot spot. Measure in a `git clone --local` copy, not a real checkout.
