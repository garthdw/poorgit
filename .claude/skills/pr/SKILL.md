---
name: pr
description: Open, update or stack pull requests in poorgit. Covers what the description says, screenshots from before and after for a visible change, checking a stacked base still exists, and updating pushed branches without rewriting them. Use before any `gh pr create`, and when adding commits to an open PR.
---

# Pull requests

## Before opening it

1. Run the checks in `AGENTS.md`, and `scripts/docs` if the docs changed. `git push` runs any that haven't passed on the same files, so give it a long timeout.
2. Read `git diff <base>...HEAD`. Look for a doc page that is now wrong, and names or code from a private project.
3. For a change to what poorgit draws, use the `verify-tui` skill, take the before/after screenshots, and inspect each PNG before calling `gh pr create` (see **Screenshots** below). Do not skip them or defer them to **Checks**.

## Description

Follow `.github/pull_request_template.md`. `gh pr create --body-file` skips the template, so write its sections yourself:

- **What changes, and why**, in a sentence or two, then bullets. Say what the user sees, not which functions changed. Where poorgit differs from lazygit on purpose, say how and why.
- `Closes #N` or `Part of #N`, and `Stacked on #M`, where they apply.
- **Checks:** what you ran and what you tried live. Always say what you couldn't check, such as a renderer that isn't installed or a platform you don't have (not required screenshots for a visible change).
- **Screenshots**, for a visible change. Attach them with `--attach` on `gh pr create` (or `gh pr edit` right after) before ending your turn. Leave the section out otherwise.

For a change made for speed, give the numbers before and after, and the repository they come from.

## Screenshots

A change to what poorgit draws needs a picture from before and one from after: the same repository, terminal size and keys, so that only the change differs. Add one for each state that matters, such as focused and unfocused, or each renderer affected. Text in the description doesn't replace them.

1. Take "before" from a build of the base, in a worktree in the scratchpad: `git worktree add <scratchpad>/base <base>`, then `cargo build` there. If you are only starting the change, take it first instead.
2. Start poorgit as `verify-tui` says, on a made-up repository. The picture shows paths, names and commits, so never use a real checkout.
3. Save the screen as a PNG, which needs `rsvg-convert` (`brew install librsvg`):

   ```sh
   tmux capture-pane -p -e -t poorgit-verify > after.txt
   python3 -I scripts/ansi2svg.py after.txt after.svg
   rsvg-convert -z 1.5 after.svg -o after.png
   ```

4. Look at each PNG before you attach it.
5. Reference them in the body file as `![what it shows](./after.png)`, and pass each to `gh pr create` or `gh pr edit` with `--attach ./after.png`. gh uploads them and rewrites the references.

Keep them in the scratchpad, not the repository. `docs/media` is the exception: if the change alters what those show, run `scripts/screenshots` and commit the result.

## Stacked PRs

- Before `gh pr create`, run `git fetch --prune` and `git ls-remote --exit-code --heads origin <base>`. If the base is gone it was merged, so target `main`.
- To fix a lower PR, commit on its branch, then merge it into each branch above, in order. Never force push.
- When a lower PR is merged, GitHub rebases the ones above onto `main`. Fetch before you commit on one, and move commits you haven't pushed onto the new tip with `git rebase --onto origin/<branch> <last pushed commit>`.

## Adding commits

Check `gh pr view N --json state` first: pushing to a merged PR's branch makes commits that no PR will merge. If it has merged, branch from `origin/main` and open a new one.
