#!/usr/bin/env bash
# Builds poorgit-ffi, its Swift bindings and the Swift package. `apps/mac/build.sh test` runs the
# package's tests too.
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
SWIFT_DIR="$ROOT/apps/mac"
TARGET_DIR="$ROOT/target/debug"
FFI_OUT="$SWIFT_DIR/Sources/PoorgitFFI"
SWIFT_GEN="$SWIFT_DIR/Sources/PoorgitBindings"

case "$(uname)" in
    Darwin) LIB_PATH="$TARGET_DIR/libpoorgit_ffi.dylib" ;;
    *) LIB_PATH="$TARGET_DIR/libpoorgit_ffi.so" ;;
esac

echo "==> Building poorgit-ffi"
cargo build --manifest-path "$ROOT/Cargo.toml" -p poorgit-ffi --features bindgen

echo "==> Generating Swift bindings with uniffi-bindgen"
mkdir -p "$FFI_OUT" "$SWIFT_GEN"
"$TARGET_DIR/uniffi-bindgen" generate \
    --library "$LIB_PATH" \
    --language swift \
    --out-dir "$SWIFT_GEN"

mv -f "$SWIFT_GEN/poorgit_ffiFFI.h" "$FFI_OUT/poorgit_ffiFFI.h"
if [ -f "$SWIFT_GEN/poorgit_ffiFFI.modulemap" ]; then
    mv -f "$SWIFT_GEN/poorgit_ffiFFI.modulemap" "$FFI_OUT/module.modulemap"
fi

echo "==> Building Swift package"
swift "${1:-build}" --package-path "$SWIFT_DIR"

# Beside the app's executable, where it looks for it, as it will be in the bundle.
ln -sf "$TARGET_DIR/poorgit-sequence-editor" "$SWIFT_DIR/.build/debug/"
