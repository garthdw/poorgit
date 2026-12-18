---
name: bump-deps
description: Upgrade poorgit's Rust toolchain, crates, libghostty-vt and its Zig, osc1717e, GitHub Actions and the docs site's tools, report what changed upstream, verify, and open a PR. Use for /bump-deps or any request to bump, upgrade or update dependencies or the toolchain in this repo.
---

# Bump dependencies

Run these phases in order, and keep the user posted after each one.

Dependabot opens weekly grouped PRs for crates, Actions and the toolchain (`.github/dependabot.yml`). A full bump supersedes them: list the open ones first (`gh pr list --author app/dependabot`), and close any still open once the bump merges.

## 1. Start

- Require a clean tree. `git fetch origin`, then branch from `origin/HEAD` as `deps/YYYY-MM-DD`.
- Record the current versions: `rust-toolchain.toml`, `[workspace.dependencies]`, the pins below, and the docs site's tools.
- Run `scripts/bench.sh` now, so the bump can be compared against the same machine and repository.

## 2. Bump

Each bullet is its own logical change; phase 5 gives the commit order.

- **Toolchain.** Set `rust-toolchain.toml`'s `channel` to the latest stable release (`rustup check` shows it). Fix new clippy lints in their own commit.
- **Crates.** Raise each version in `[workspace.dependencies]` to its latest release (`cargo info <crate>` shows it), then `cargo update`. Read a new release's dependencies (`cargo info <crate>@<version>`) when versions must move together, and check `cargo tree -d -e normal` for new duplicates.
- **libghostty-vt.** A git dependency on `Uzaaft/libghostty-rs`, pinned by `rev`. Find the latest with `git ls-remote https://github.com/Uzaaft/libghostty-rs refs/heads/master`. Its `vendored` build downloads Ghostty at the `GHOSTTY_COMMIT` in `crates/libghostty-vt-sys/build.rs` and builds it with Zig: if `minimum_zig_version` in Ghostty's `build.zig.zon` at the new commit changed, update `version:` under `mlugg/setup-zig` in `ci.yml` and `release.yml`, and "Zig 0.17" in `CONTRIBUTING.md` and `docs/installation.md`. benches pins the same crate; its `libghostty-vt` skill describes the API, and its `bump-deps` skill how to read the upstream changes.
- **osc1717e.** A git dependency on `garthdw/osc1717e`, by tag (`git ls-remote --tags https://github.com/garthdw/osc1717e`). semdiff writes the records poorgit reads, so take the tag semdiff uses, and move both together.
- **GitHub Actions.** Update every `uses:` in `.github/` to its latest release, pinned by full commit SHA with a `# vX.Y.Z` comment (`gh api repos/OWNER/REPO/releases/latest`, then `gh api repos/OWNER/REPO/commits/TAG --jq .sha`).
- **Docs site.**
  - Hugo (`HUGO_VERSION` in `.github/workflows/docs.yml`), with its SHA-256 from the release's checksums file.
  - The Hextra module: `hugo mod get -u github.com/imfing/hextra` in `docs-site/`.
  - Mermaid, in two places that must agree on the major version. `scripts/docs` checks diagrams with `@mermaid-js/mermaid-cli@X`: take its latest (`npm view @mermaid-js/mermaid-cli version`) and read which Mermaid it bundles (`npm view @mermaid-js/mermaid-cli@X dependencies.mermaid`). Set `base` under `[params.mermaid]` in `docs-site/hugo.toml` to the newest release of that major (`npm view 'mermaid@^MAJOR' version`), not Mermaid's latest.
  - Leave the `go` line in `docs-site/go.mod` at Hextra's own minimum: Hugo only uses Go to fetch the module.

Fix what breaks, following the changelogs. If a dependency's role changes, update its row in `docs/contributing/dependencies.md`; versions live only in `Cargo.toml`.

## 3. Report

For each dependency that moved a minor version or more, and the pins above, read its changelog or diff its source between the two versions, then report:

1. **Breaking for us:** changed or removed APIs poorgit uses, with the call sites (`rg`, `sem find`).
2. **Behaviour changes** that can change what poorgit shows or does while still compiling: above all in `ratatui`, `crossterm`, `gix` and libghostty-vt.
3. **New capabilities** poorgit could use: name the API, where it would go, and roughly how big the change is.

Ask with the question tool which new capabilities to take on. Implement them after the bump is committed, as their own commits or issues.

## 4. Verify

- `cargo fmt --check && cargo clippy --all-targets -- -D warnings && cargo test`, and `scripts/docs` if the docs site's tools moved.
- `cargo insta review` for snapshots that changed; explain each one from the report.
- `scripts/bench.sh`, compared with phase 1's run.
- Run poorgit as the `verify-tui` skill says, through staging, the diff pane and a renderer. Say what couldn't be checked.

## 5. Commit and open a PR

In order, each commit focused on one change, with the old and new versions in its body:

1. Toolchain and crates, with the fixes they need.
2. libghostty-vt, with Zig.
3. osc1717e.
4. GitHub Actions.
5. The docs site's tools.

Open the PR through the `pr` skill, listing the version changes (old → new) and anything that changed in behaviour, output or numbers. Then ask whether any capability from phase 3 should become an issue.
