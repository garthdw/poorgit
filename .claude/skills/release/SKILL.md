---
name: release
description: Cut a new poorgit release via gh release create, with notes drafted from the commits since the last tag. Use when the user asks to release, cut a release, ship a new version, or publish a new tag.
---

# Releasing poorgit

Publishing a GitHub Release triggers everything else: `.github/workflows/release.yml` fires on
`release: published`, builds the macOS and Linux musl binaries in parallel, and runs GoReleaser
from `.goreleaser.yaml`, which attaches them to the release and commits the regenerated
`Formula/poorgit.rb` to `garthdw/homebrew-tap`. `gh release create <tag>` creates the tag
itself, so don't `git tag` or `git push` a tag first.

## Before the first release

Check these and stop if any is missing; the user sets them up, not you:

- The repository is public (`gh repo view --json visibility`). Homebrew downloads release
  assets anonymously, so the tap's formula can't install from a private repository's releases.
- A `release` environment exists with the user as a required reviewer
  (`gh api 'repos/{owner}/{repo}/environments'`); it gates the tap token.
- The `release` environment has a `HOMEBREW_TAP_GITHUB_TOKEN` secret that can push to
  `garthdw/homebrew-tap` (`gh secret list --env release`).

## Steps

1. **Confirm the working tree is clean, on `main`, and pushed** (`git status -sb`), then run the
   checks:
   ```sh
   cargo fmt --check && cargo clippy --all-targets -- -D warnings && cargo test
   ```

2. **Find the last release tag and the commits since it:**
   ```sh
   git tag --sort=-v:refname | head -1
   git log <last-tag>..HEAD --oneline
   ```
   Versions are plain `vX.Y.Z`. Bump the patch for a normal release; ask before bumping minor or
   major. The workflow sets the version `poorgit --version` prints from the tag, so `Cargo.toml`
   needn't change.

   With no tag yet, this is the first release: ask for the starting version (`v0.1.0` matches
   `Cargo.toml`), and write notes summarising what poorgit does rather than a changelog. Update
   the README's Status section first if it no longer holds.

3. **Draft release notes from the commits and their diffs**, not just their subjects. Read them
   (`git show <sha>`) and group what a user would notice under `### Added` and `### Fixed`,
   skipping internal refactors unless they're the whole release.

4. **Create the release** at `HEAD`, after showing the user the notes and getting a go-ahead: it
   publishes binaries and updates the shared tap.
   ```sh
   gh release create vX.Y.Z --title "vX.Y.Z" --notes "$(cat <<'EOF'
   ### Added
   - ...
   EOF
   )" --target "$(git rev-parse HEAD)"
   ```

5. **Check the workflow started:**
   ```sh
   gh run list --workflow=release.yml --limit 1 --json databaseId,status,url
   ```
   `waiting` means the `release` environment is holding the GoReleaser job for approval; give the
   user the run's URL so they can approve it.

## Notes

- GoReleaser generates `Formula/poorgit.rb` in the tap; never hand-edit it.
- Fix notes with `gh release edit vX.Y.Z --notes '...'`; editing doesn't retrigger the workflow.
