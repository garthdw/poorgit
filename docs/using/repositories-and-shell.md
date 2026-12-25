---
title: Repositories and the shell
description: Switch to another repository, run a shell command, or go back to your shell for a while.
page_type: guide
weight: 110
---

# Repositories and the shell

## Switch to a recent repository

1. Press `<ctrl+r>`, or press `1` to focus the status panel, then `<enter>`. In the commits panel, `<ctrl+r>` clears the copied commits instead.
2. Type part of a path to filter the list, which shows each repository's branch and directory. The one that you opened last comes first.
3. Press `<enter>` to open the selected repository.

poorgit lists every repository and worktree that you have opened, except the current one and any that are gone. It remembers them in [`state.yml`](../configuration.md#what-poorgit-remembers).

For the worktrees and submodules of the current repository, see [Worktrees and submodules](files.md#worktrees-and-submodules).

## Run a shell command

1. Press `:` and type a command. Press `<up>` and `<down>` to go through the commands that you ran before.
2. Press `<enter>`. The command takes over the terminal and runs in the root of the repository, in the shell that `$SHELL` names.
3. When it has finished, press `<enter>` to return to poorgit, which reads the repository again. To return without waiting, set [`promptToReturnFromSubprocess`](../configuration.md#questions-to-skip) to `false`.

poorgit doesn't remember a command that starts with a space.

To use your aliases and functions, put them in a file of their own and name it in [`os.shellFunctionsFile`](../configuration.md#editor-and-programs).

## End in the repository that you opened

A program can't change the directory of the shell that started it. If you switch to another repository or worktree and want your shell to be there when you quit, start poorgit from a function that asks where it ended up.

For fish, save this as `~/.config/fish/functions/pg.fish`:

```fish
function pg
    set -l file (mktemp)
    POORGIT_NEW_DIR_FILE=$file poorgit $argv
    test -s $file; and cd (cat $file)
    rm -f $file
end
```

For bash or zsh, add this to `~/.bashrc` or `~/.zshrc`:

```sh
pg() {
    local file="$(mktemp)"
    POORGIT_NEW_DIR_FILE="$file" poorgit "$@"
    if [ -s "$file" ]; then cd "$(cat "$file")"; fi
    rm -f "$file"
}
```

Start poorgit with `pg`. Press `q` to quit and go to the root of the repository that is open, or `Q` to quit and stay where you were.

## Suspend poorgit

Press `<ctrl+z>` to go back to the shell that you started poorgit from. Type `fg` there to return to poorgit.
