#!/bin/sh
# Builds the Ghostty commit that the pinned libghostty-rs builds, once, into a folder every
# checkout and worktree can link, and prints the Cargo config that links it. Put that in
# ~/.cargo/config.toml: Cargo then skips libghostty-vt-sys's build script, which would otherwise
# build Ghostty with Zig in each target folder. Run it again after a bump that moves to another
# Ghostty commit, and replace the config: nothing checks that the library matches the bindings.
set -eu

root=$(cd "$(dirname "$0")/.." && pwd)
build_rs=$(cargo metadata --format-version 1 --manifest-path "$root/Cargo.toml" |
    jq -r '.packages[] | select(.name == "libghostty-vt-sys") | .manifest_path' |
    sed 's/Cargo.toml$/build.rs/')
constant() {
    sed -n "s/.*$1: &str = \"\\(.*\\)\";/\\1/p" "$build_rs" | head -1
}
version=$(constant GHOSTTY_VERSION)
commit=$(constant GHOSTTY_COMMIT)
sha256=$(constant GHOSTTY_TARBALL_SHA256)
# The checksum sits on the line after its name.
[ -n "$sha256" ] || sha256=$(sed -n '/GHOSTTY_TARBALL_SHA256: &str =/{n;s/.*"\(.*\)";/\1/p;}' "$build_rs")
prefix=${XDG_CACHE_HOME:-$HOME/.cache}/libghostty-vt/$version-$(printf %.8s "$commit")

if [ ! -f "$prefix/lib/libghostty-vt.a" ]; then
    work=$(mktemp -d)
    trap 'rm -rf "$work"' EXIT
    curl -fsSL -o "$work/source.tar.gz" \
        "https://github.com/ghostty-org/ghostty/archive/$commit.tar.gz"
    echo "$sha256  $work/source.tar.gz" | shasum -a 256 -c - >&2
    tar -xzf "$work/source.tar.gz" -C "$work"
    # As libghostty-vt-sys's vendored build does, so that a release built with it runs on any CPU
    # of its architecture. Git mustn't take poorgit's tags for Ghostty's.
    (cd "$work/ghostty-$commit" && GIT_CEILING_DIRECTORIES="$work" zig build \
        -Demit-lib-vt=true -Doptimize=ReleaseFast -Dcpu=baseline -Demit-xcframework=false \
        -Dapp-runtime=none --prefix "$prefix" >&2)
fi

# macOS's linker prefers a .dylib beside the archive, even for a static library, and the binary
# then can't find it at run time. Link a folder that holds only the archive.
mkdir -p "$prefix/static"
ln -sf ../lib/libghostty-vt.a "$prefix/static/libghostty-vt.a"

target=$(rustc -vV | sed -n 's/^host: //p')
cat <<TOML
# libghostty-vt $version from Ghostty $commit, built by poorgit's scripts/libghostty.sh.
[target.$target.ghostty-vt]
rustc-link-search = ["native=$prefix/static"]
rustc-link-lib = ["static=ghostty-vt"]
TOML
