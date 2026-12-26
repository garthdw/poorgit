---
title: Make a release
description: Publish a new version with prebuilt binaries and an updated Homebrew formula.
page_type: guide
weight: 70
---

# Make a release

Publishing a GitHub release starts the `release` workflow. It builds the binaries, attaches them to the release, and updates the formula in `garthdw/homebrew-tap`. It also starts the `docs` workflow, which publishes the docs site from the release's tag.

A release holds only the terminal app, for macOS and Linux. The desktop app [isn't packaged yet](https://github.com/garthdw/poorgit/issues/161).

## Prerequisites

- The repository is public, because Homebrew downloads the binaries without logging in.
- The `release` environment has the secret `HOMEBREW_TAP_GITHUB_TOKEN`, a token that can write to the tap.

## Publish a version

1. Check that `main` passes its checks.
2. Create a GitHub release with the tag `v<version>`. The workflow takes the version from the tag, so `Cargo.toml` doesn't need to change. Any other build calls itself `dev` and the short hash of the commit it is from, such as `dev-1a2b3c4`.
3. Approve the workflow's `release` environment when it asks.
4. When the workflow finishes, run `brew install garthdw/tap/poorgit` and `poorgit --version`.

## If the macOS build can't link

The macOS binary is built on Linux, without Apple's SDK. The linker finds the frameworks that poorgit uses in `.github/macos-frameworks`, which lists their symbols. If a dependency needs another one, the build fails with `undefined symbol` or `unable to find system framework`. Add the symbol to its framework's `.tbd` file, or add a file for the framework.

A build on a Mac doesn't show this, as it uses the SDK that is installed. A pull request that changes the dependencies, the Rust version or the workflow builds the release binaries too, without publishing them.

## Try the packaging first

`goreleaser release --snapshot --clean` builds the archives and the formula into `dist/`, and publishes nothing. It needs two things that the workflow makes:

- The binaries, in `prebuilt/poorgit-<target>/`.
- The licences of what they include: `cargo about generate --locked --fail about.hbs -o THIRD-PARTY-LICENSES`.

`cargo about` fails if a dependency has a licence that `about.toml` doesn't list. Check that the licence allows the use before you add it.
