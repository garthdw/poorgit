#!/bin/sh
# Makes the repository the benchmarks measure: a `git clone --local` copy of $1, a large repository
# such as zed (needed only when there is no copy yet), with changes in its working tree and local
# branches tracking the remote, in target/bench-repo. Prints its path.
set -eu

root=$(cd "$(dirname "$0")/.." && pwd)
repo=$root/target/bench-repo

if [ ! -d "$repo/.git" ]; then
    source=$(cd "${1:?give a large repository to copy, such as zed}" && pwd)
    git clone -q --local "$source" "$repo"
    cd "$repo"
    # A clone has only the source's local branches as remote-tracking ones; the source's own
    # remote-tracking branches make a repository with as many refs as a busy one has.
    git fetch -q "$source" '+refs/remotes/origin/*:refs/remotes/origin/*'
    git config user.name poorgit-bench
    git config user.email bench@example.com
    git config commit.gpgSign false
    # Local branches tracking some of the remote's, as a working repository has.
    git for-each-ref --count=20 --sort=-committerdate --format='%(refname:strip=3)' refs/remotes/origin |
        grep -v '^HEAD$' |
        while read -r branch; do
            git branch -q --track "bench/$branch" "origin/$branch" 2>/dev/null || true
        done
    # And some made from its main branch, which has moved on since.
    main=$(git symbolic-ref --short refs/remotes/origin/HEAD)
    git for-each-ref --count=20 --sort=-committerdate --format='%(refname:strip=3)' refs/remotes/origin |
        grep -v '^HEAD$' |
        while read -r branch; do
            git branch -q --no-track "bench-behind/$branch" "origin/$branch"
            git branch -q --set-upstream-to="$main" "bench-behind/$branch"
        done
    # Unstaged changes to a hundred tracked text files, one of them large, and untracked files.
    git grep -I --name-only -e '' > ../bench-text-files
    head -100 ../bench-text-files | while read -r file; do
        printf '\nchanged for the benchmarks\n' >> "$file"
    done
    largest=$(tr '\n' '\0' < ../bench-text-files | xargs -0 ls -S 2>/dev/null | head -1)
    rm ../bench-text-files
    awk 'NR % 10 == 0 { print "changed " $0; next } { print }' "$largest" > "$largest.tmp"
    mv "$largest.tmp" "$largest"
    mkdir -p bench-untracked
    for n in $(seq 1 50); do echo "$n" > "bench-untracked/$n"; done
fi
echo "$repo"
