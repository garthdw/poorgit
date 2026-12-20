set positional-arguments

# List the recipes
default:
    @just --list --unsorted

# Run what CI runs on the code
check:
    cargo fmt --check
    cargo clippy --all-targets -- -D warnings
    cargo test --no-fail-fast

# Format the code
fmt:
    cargo fmt

# Run the tests, such as `just test -p poorgit-git`
test *args:
    cargo test "$@"

# Run poorgit, such as `just run <repository>`
run *args:
    cargo run -- "$@"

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
    cargo install --path crates/poorgit --locked

# Build poorgit-ffi, generate Swift bindings, and build the SwiftUI app
swift:
    swift/build.sh

# Build and run the SwiftUI app, such as `just swift-run <repository>`
swift-run *args:
    swift/build.sh
    swift run --package-path swift \
        -Xlinker -L{{justfile_directory()}}/target/debug \
        -Xlinker -rpath -Xlinker {{justfile_directory()}}/target/debug \
        PoorgitApp "$@"
