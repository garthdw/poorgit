#!/bin/sh
# Starts a git TUI in repository $2 in a detached tmux session and waits until its screen shows
# $3, then stops it: what scripts/bench.sh times with hyperfine, for poorgit and lazygit alike.
# Usage: first-frame.sh <command> <repository> <text on screen>
set -eu

session=first-frame-$$
tmux new-session -d -s "$session" -x 160 -y 45 -c "$2" "$1"
until tmux capture-pane -p -t "$session" 2>/dev/null | grep -qF "$3"; do
    if ! tmux has-session -t "$session" 2>/dev/null; then
        echo "$1 exited before showing $3" >&2
        exit 1
    fi
    sleep 0.005
done
tmux kill-session -t "$session"
