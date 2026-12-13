---
name: lazygit-reference
description: Find how lazygit (the fork at github.com/garthdw/lazygit) does something before porting it to poorgit - git invocations, panel behaviour, keybindings, OSC 1717 handling, diff renderers, interactive rebase. Use when starting a feature, matching lazygit's behaviour, or writing tests from lazygit's integration tests.
---

# Looking up lazygit's behaviour

The reference is [garthdw/lazygit](https://github.com/garthdw/lazygit), a fork of [jesseduffield/lazygit](https://github.com/jesseduffield/lazygit). `$LAZYGIT` names a checkout of it, with the original as `upstream`; if it isn't set, ask for it (`docs/contributing/porting.md` says how to make one). It is a read-only reference: never edit or commit there from a poorgit session.

1. Find the area in the table in `docs/contributing/porting.md`.
2. Search the Go tree, leaving out `vendor/`:
   - `rg -n 'func .*Stage' "$LAZYGIT/pkg" --glob '!vendor'` for text
   - `sem find NAME --context --budget 2000` (run in the lazygit tree) for a function with its callers and callees
3. Find the integration test that pins the behaviour down: `rg -l '<feature words>' "$LAZYGIT/pkg/integration/tests"`. Each test's `SetupRepo`, `Run` keypresses and `Expect` lines are a specification; port its scenario into the poorgit crate's tests.
4. For anything the fork adds over upstream (spans, entity staging, consumers, `focusedDiffRenderer`), read the commit too: `git -C "$LAZYGIT" log --no-merges upstream/master..main -- <path>`. Its message gives the why.

Port the behaviour and the reason for it, not the Go structure: lazygit's controllers, contexts and gocui views have no counterpart here (see `docs/contributing/architecture.md`). Where lazygit shells out to read state, poorgit reads with gix; where it writes, poorgit uses the git CLI the same way.

Check the fork is current before relying on it: `git -C "$LAZYGIT" log -1 --format='%h %cr'`.
