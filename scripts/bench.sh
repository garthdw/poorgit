#!/bin/sh
# Runs the benchmarks on the bench repository (scripts/bench-repo.sh, made from $1), times startup
# against the lazygit built in the checkout at $LAZYGIT with hyperfine, and checks each against its
# budget in scripts/bench-budgets.txt. Exits non-zero when one is over.
set -eu

lazygit="${LAZYGIT:?set it to a checkout of github.com/garthdw/lazygit}/lazygit"

root=$(cd "$(dirname "$0")/.." && pwd)
cd "$root"
repo=$(scripts/bench-repo.sh "$@")
export POORGIT_BENCH_REPO="$repo"

cargo bench -q -p poorgit-git --bench refresh
cargo bench -q -p poorgit-renderer --bench render
cargo bench -q -p poorgit-graph --bench graph
cargo bench -q -p poorgit-ui --bench stage

# Startup: until the files panel shows the first changed directory, with no config for either.
cargo build -q --release
config=$(mktemp -d)
hyperfine -N --warmup 2 --runs 20 --export-json target/first-frame.json \
    -n poorgit "scripts/first-frame.sh '$root/target/release/poorgit -ucd $config/poorgit' $repo gpui-bench" \
    -n lazygit "scripts/first-frame.sh '$lazygit -ucd $config/lazygit' $repo gpui-bench"

over=0
while read -r name budget; do
    case $name in '' | '#'*) continue ;; esac
    if [ "$name" = startup/first_frame ]; then
        mean=$(jq '.results[] | select(.name == "poorgit") | .summary.time_wall_clock.mean * 1000' target/first-frame.json)
    else
        mean=$(jq '.mean.point_estimate / 1000000' "target/criterion/$name/new/estimates.json")
    fi
    case $mean in
        '' | null | *[!0-9.e+-]*)
            echo "$name: no result to check against its budget" >&2
            over=1
            continue
            ;;
    esac
    if awk "BEGIN { exit !($mean > $budget) }"; then
        printf '%-22s %9.3f ms  over its budget of %s ms\n' "$name" "$mean" "$budget"
        over=1
    else
        printf '%-22s %9.3f ms  (budget %s ms)\n' "$name" "$mean" "$budget"
    fi
done < scripts/bench-budgets.txt
exit $over
