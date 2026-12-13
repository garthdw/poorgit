#!/usr/bin/env bash
# Captures real diff renderer output for poorgit-term's golden tests. Rerun after upgrading a
# renderer, then review the snapshot changes with `cargo insta review`.
set -euo pipefail

fixtures="$(cd "$(dirname "$0")/.." && pwd)/crates/poorgit-term/tests/fixtures"
width=100
repo="$(cd "$(mktemp -d)" && pwd -P)"
trap 'rm -rf "$repo"' EXIT

cd "$repo"
git init -q
git config user.name fixture
git config user.email fixture@example.com
printf 'fn price(x: u32) -> u32 {\n    x * 2\n}\n\nfn tax(x: u32) -> u32 {\n    x / 10\n}\n' >lib.rs
seq 1 20 >"old name.txt"
git add .
git commit -qm init

printf 'fn price(x: u32) -> u32 {\n    x * 3 + 1\n}\n\nfn tax(x: u32) -> u32 {\n    x / 5\n}\n\nfn total(x: u32) -> u32 {\n    price(x) + tax(x)\n}\n' >lib.rs
git mv "old name.txt" "new name.txt"
seq 1 20 | sed 's/^10$/ten/' >"new name.txt"
git add -A

export OSC1717=V1
git diff --cached --color=never |
  semdiff --pager --color=always --width=$width >"$fixtures/semdiff.ansi"
git diff --cached --color=always |
  delta --dark --paging=never --side-by-side --width=$width >"$fixtures/delta-side-by-side.ansi"
git diff --cached --color=always |
  delta --dark --paging=never --line-numbers --hyperlinks \
    --hyperlinks-file-link-format='lazygit-edit://{path}:{line}' --width=$width \
    >"$fixtures/delta-hyperlinks.ansi"
git -c diff.external="difft --color=always --display=side-by-side --width=$width" \
  diff --cached --ext-diff >"$fixtures/difftastic.ansi"

# Lines wider than the pane, which each renderer leaves to it or lays out itself.
git commit -qm next
sed -i '' 's/price(x) + tax(x)/price(x).checked_add(tax(x)).expect("the price of everything in the basket, with its tax and its delivery") \/ 2/' lib.rs
git diff --color=always >"$fixtures/git-long-lines.ansi"
git diff --color=never |
  semdiff --pager --color=always --width=$width >"$fixtures/semdiff-long-lines.ansi"
git diff --color=always |
  delta --dark --paging=never --line-numbers --width=$width >"$fixtures/delta-long-lines.ansi"
git diff --color=always |
  delta --dark --paging=never --side-by-side --width=$width \
    >"$fixtures/delta-side-by-side-long-lines.ansi"
git -c diff.external="difft --color=always --display=side-by-side --width=$width" \
  diff --ext-diff >"$fixtures/difftastic-long-lines.ansi"

{
  semdiff --version
  delta --version
  difft --version | head -1
} >"$fixtures/versions.txt"

# Links name files by their absolute path; keep fixtures the same on every capture.
for fixture in "$fixtures"/*.ansi; do
  sed -i '' "s#$repo#/repo#g" "$fixture"
done
