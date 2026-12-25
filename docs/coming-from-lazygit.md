---
title: Coming from lazygit
description: What carries over from lazygit, what poorgit does differently, and what it doesn't have.
page_type: concept
weight: 40
---

# Coming from lazygit

poorgit follows lazygit, and in particular a [fork of it](https://github.com/garthdw/lazygit) that can stage from any diff renderer. The panels, keys, menus and settings are lazygit's. This page covers the exceptions.

poorgit is a separate project. Report its bugs to [poorgit](https://github.com/garthdw/poorgit/issues), not to lazygit.

## What carries over

- **Keys.** The defaults are the same, and `?` lists them.
- **Settings.** poorgit reads its own `config.yml`, with lazygit's names and defaults, so you can copy sections from your lazygit file. [Settings](#settings) has the exceptions.
- **Your shell function.** One that goes to the repository that you end in works with [`POORGIT_NEW_DIR_FILE`](using/repositories-and-shell.md#end-in-the-repository-that-you-opened) in place of `LAZYGIT_NEW_DIR_FILE`.
- **Links.** Renderers set up to print `lazygit-edit://` links work as they are.

## Settings

To start from your lazygit configuration, copy it to the [folder poorgit reads](configuration.md#where-the-file-is). Then rewrite the templates in `git.diffRenderers`. lazygit uses Go templates, and poorgit uses [minijinja](https://docs.rs/minijinja): `{{.width}}` becomes `{{ width }}`.

poorgit skips lazygit's settings for features that it doesn't have, without a notice. With [poorgit's schema](configuration.md#where-the-file-is), your editor gives a warning for them. These settings are poorgit's own, and lazygit doesn't have them:

| Setting | What it does |
|---------|--------------|
| [`git.path`](configuration.md#editor-and-programs) | The git to run. |
| [`gui.expandFocusedMainPane`, `gui.expandedMainPaneWeight`](configuration.md#panels-and-layout) | Make the focused one of the stacked diff panes taller. |
| [`gui.theme.selectedDiffLineBgColor`](configuration.md#icons-and-colours) | Select a diff's rows in a colour of their own. |
| [`agents`](using/agents.md#add-an-agent) | Commands to offer a comment on a diff to. |
| [`keybinding.universal.queueMenu`](using/command-log.md#changes-that-wait) | The key that lists what is running and queued, to cancel a change. |
| [`selectedLineBgBlend`](diff-renderers.md#the-selection), in a diff renderer | How a selected row's colour mixes with the renderer's. |

## What is missing

poorgit doesn't have these features of lazygit:

| Area | Missing |
|------|---------|
| Screen modes | The extra columns that commits and branches show in the half and full screen modes |
| Everywhere | Custom commands, git-flow, translations, Windows |

[The issues](https://github.com/garthdw/poorgit/issues) track the planned ones.

## What poorgit asks first

poorgit often asks before it loses something that git has no copy of. lazygit, or git itself, loses these without a word:

- An ignored file, such as `.env`, in the way of a file that a checkout, merge, rebase, cherry-pick, revert, reset or stash entry writes. Continuing, skipping or aborting one of these asks too. poorgit doesn't ask when you pull or bisect.
- An edit to a file marked `assume-unchanged`, when you stash changes, or skip a step of a rebase or abort it.
- A staged change that is no longer in the file on disk, when a rebase stashes your changes.
- A merge, cherry-pick or revert under way, which stashing your changes ends.
- Commits on no branch, or ignored files, in a worktree or nested repository that you remove.

It also asks before the items of the reset menu that discard unstaged, staged or untracked changes.

## Other differences

- **Comparing refs.** While you compare with a ref, the files panel shows your changes as usual, so that you can stage them. lazygit compares your files with the ref there.
- **Bisecting.** If git can't check out the next commit to test because of your changes, the menu offers to check it out, where lazygit has you mark a commit that you aren't on. Terms that git refuses leave no bisect behind. The commits show no marks in the log of another branch, as in lazygit.
- **Filtering the log.** The filter leaves the reflog and the stash as they are, and typing a path or an author doesn't suggest any. An author is text to find in any case, not a pattern, so that `name[bot]` works. While you filter, you can still rebase, merge, paste and create fixup commits, as those don't depend on the commits listed. There is no `--filter` flag.
- **Earlier shell commands.** In the `:` prompt, `<up>` and `<down>` go through them, as in a shell. lazygit lists those that match what you type.
- **Git.** On macOS, poorgit prefers Homebrew's git to Apple's. The [`git.path`](configuration.md#editor-and-programs) setting chooses another.
- **Staging.** One nested repository doesn't stop you staging the other files. Unstaging a rename unstages both of its paths.
- **A directory's diff.** It shows the untracked files in the directory as new files, beside the changes to tracked ones. lazygit leaves them out.
- **Stashing.** `S` can also stash a snapshot of your changes and leave them in place.
- **Conflicts.** A binary file or link in conflict stays in conflict until you choose a side. lazygit stages your side.
- **Refreshing.** What other programs change shows at once, where lazygit waits for the next refresh at the interval. [`git.autoRefresh`](configuration.md#refreshing-and-fetching) turns off both.
- **The order of commits.** `git.log.order` is `default`, the newest first, where lazygit has `topo-order`, which reads the whole history at each refresh.
- **A commit message in the editor.** If you close the editor without a message, poorgit keeps what you typed in the popup. A commit you were rewording keeps its own message, where lazygit leaves the rebase stopped at it.
- **Generated files.** The diffs of pull requests, ranges of commits and a commit's files leave out the changes to [generated files](using/commits.md#generated-files) until you press `<ctrl+g>`. lazygit shows them.
- **Diverged pulls.** When git's config doesn't say how to pull a diverged branch, poorgit offers to merge or rebase. lazygit shows git's error.
- **Pushing and pulling.** In the branches panel, `P` and `p` act on the selected branch rather than the checked-out one. With a range selected, they act on each branch in it. Pulling a branch that isn't checked out fast-forwards it, as `f` does. You can start more while one runs, and they wait their turn. A checkout waits for a pull too, where lazygit refuses it.
- **Forced pushes.** poorgit replaces only the commit that was there when it asked you. If someone pushes meanwhile, it asks again, even if a background fetch has already brought in their commits.
- **Force checkout.** `F` lists what it would discard and asks, or goes ahead if that is nothing. lazygit always asks, without saying what.
- **Copying lines of a diff.** Lines of one hunk are copied as they are in the file. If the selection has a header in it, or lines of several hunks or files, poorgit copies a patch that `git apply` can read.
- **Deleting branches.** A range with branches checked out in other worktrees gets one menu for all of them.
- **Pull requests.** A tab of the branches panel lists the repository's open pull requests, which you can [review](using/pull-requests.md#review-a-pull-request).
- **Submodules.** Before you remove a submodule, poorgit lists what you would lose, such as uncommitted changes. If you have unstaged changes to `.gitmodules`, it removes nothing. It also asks before you deinitialise submodules that have uncommitted changes. `<enter>` doesn't open a submodule that isn't checked out.
- **Undo.** Undoing a hard reset doesn't leave the commits it dropped behind as staged changes.
- **Searching.** A search of the commits goes on past those already read, and finds a match that wraps onto another line.
- **Command log.** A hidden log shows itself while a `pre-commit` or `pre-push` hook runs.

The notes for contributors go into [each area in detail](contributing/internals/_index.md).
