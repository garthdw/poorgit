set positional-arguments

# List the recipes
default:
    @just --list --unsorted

# Run what CI runs on the code, build the desktop app and test its bindings with `mac`, or test the extension in VS Code with `vscode`
check app="":
    scripts/check {{ if app == "" { "rust" } else if app == "mac" { "swift" } else if app == "vscode" { "vscode" } else { error("no app called " + app) } }}

# Format the code
fmt:
    cargo fmt

# Run the tests, such as `just test -p poorgit-git`
test *args:
    cargo test "$@"

# Build poorgit, or the desktop app and its bindings with `just build mac`
build *args:
    #!/usr/bin/env bash
    set -euo pipefail
    if [ "${1:-}" = mac ]; then
        apps/mac/build.sh
    else
        cargo build "$@"
    fi

# Run poorgit, the desktop app with `mac` first, or VS Code with the extension with `vscode`, such as `just run mac <repository>`
run *args:
    #!/usr/bin/env bash
    set -euo pipefail
    if [ "${1:-}" = mac ]; then
        shift
        apps/mac/build.sh
        swift run --package-path apps/mac PoorgitApp "$@"
    elif [ "${1:-}" = vscode ]; then
        shift
        extensions/vscode/build.sh
        code --new-window --extensionDevelopmentPath="$PWD/extensions/vscode" "${1:-$PWD}"
    else
        cargo run --bin poorgit -- "$@"
    fi

# Lint the docs, check their links and build the site
docs:
    scripts/docs

# Preview the docs at http://localhost:1313/poorgit/
docs-serve:
    scripts/docs serve

# Write the default keys to docs/keybindings.md
docs-keybindings:
    UPDATE_DOCS=1 cargo test -p poorgit-ui documents_the_default_keybindings

# Write config.yml's schema, which the docs site publishes, from the config types
docs-schema:
    UPDATE_DOCS=1 cargo test -p poorgit-ui documents_the_config_schema

# Write the VS Code extension's types from the messages of poorgit-json
protocol-types:
    UPDATE_DOCS=1 cargo test -p poorgit-json writes_the_types_for_typescript

# Redraw the screenshots in docs/media
docs-images:
    scripts/screenshots

# Record the diff renderers' output again, after upgrading one
renderer-fixtures:
    scripts/capture-renderer-fixtures.sh

# Update the settings and file icons taken from the lazygit checkout at $LAZYGIT
lazygit-sync:
    scripts/lazygit-settings.sh
    scripts/lazygit-icons.sh
    just docs-schema

# Run the benchmarks against their budgets; needs $LAZYGIT, and a large repository the first time
bench *args:
    scripts/bench.sh "$@"

# Build a release with symbols and record it with samply, such as `just profile target/bench-repo`
profile *args:
    cargo build --profile profiling
    samply record target/profiling/poorgit "$@"

# Install poorgit from this checkout
install:
    cargo install --path apps/poorgit --locked
