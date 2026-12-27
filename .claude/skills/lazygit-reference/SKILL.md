---
name: lazygit-reference
description: Find how lazygit (the original, or the fork at github.com/garthdw/lazygit) does something before porting it to poorgit - git invocations, panel behaviour, keybindings, OSC 1717 handling, diff renderers, interactive rebase. Use when starting a feature, matching lazygit's behaviour, or writing tests from lazygit's integration tests.
---

# Looking up lazygit's behaviour

Read the fork, [garthdw/lazygit](https://github.com/garthdw/lazygit), for diffs and staging, and the original, [jesseduffield/lazygit](https://github.com/jesseduffield/lazygit), for everything else: it has features and fixes that the fork doesn't. `$LAZYGIT` names a checkout of the fork, with the original as `upstream`; if it isn't set, ask for it (`docs/contributing/porting.md` says how to make one). It is a read-only reference: never edit, commit or check out another branch there from a poorgit session. Fetching is fine.

1. Find the area in the table in `docs/contributing/porting.md`.
2. For the original, run `git -C "$LAZYGIT" fetch upstream`, then read it without checking it out:
   - `git -C "$LAZYGIT" grep -n 'func .*ShowOrigin' upstream/master -- pkg` for text
   - `git -C "$LAZYGIT" show upstream/master:<path>` for a file
   - `git -C "$LAZYGIT" log --no-merges main..upstream/master -- <path>` for what the fork doesn't have
3. For the fork, search the Go tree, leaving out `vendor/`:
   - `rg -n 'func .*Stage' "$LAZYGIT/pkg" --glob '!vendor'` for text
   - `sem find NAME --context --budget 2000` (run in the lazygit tree) for a function with its callers and callees
4. Find the integration test that pins the behaviour down, in `pkg/integration/tests`: `git grep -l` for the original, `rg -l` for the fork. Each test's `SetupRepo`, `Run` keypresses and `Expect` lines are a specification; port its scenario into the poorgit crate's tests.
5. For anything the fork adds over upstream (spans, entity staging, consumers, `focusedDiffRenderer`), read the commit too: `git -C "$LAZYGIT" log --no-merges upstream/master..main -- <path>`. Its message gives the why.

Port the behaviour and the reason for it, not the Go structure: lazygit's controllers, contexts and gocui views have no counterpart here (see `docs/contributing/architecture.md`). Where lazygit shells out to read state, poorgit reads with gix; where it writes, poorgit uses the git CLI the same way.

The files in the checkout are of whichever branch it is on: check with `git -C "$LAZYGIT" log -1 --format='%h %cr %D'`.
