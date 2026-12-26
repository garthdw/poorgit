#!/usr/bin/env bash
# Builds the extension, and the `poorgit-json` that it runs.
set -euo pipefail
cd "$(dirname "$0")"

cargo build -p poorgit-json
pnpm install --frozen-lockfile
pnpm build
