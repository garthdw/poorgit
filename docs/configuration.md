---
title: Configuration
description: Where poorgit's configuration file is, and every setting with its default.
page_type: reference
weight: 60
---

# Configuration

## Where the file is

poorgit reads `config.yml` from the first of these folders that applies:

1. The folder given by `--use-config-dir <folder>`, or `-ucd` for short.
2. `$XDG_CONFIG_HOME/poorgit/`, if you set that variable.
3. `~/Library/Application Support/poorgit/` on macOS, or `~/.config/poorgit/` on Linux.

To open the file from poorgit, press `<alt+shift+c>`, or press `1` to focus the status panel, then `e`. poorgit reads it when it starts, so restart poorgit once you have saved it.

Without a file, every setting has its default. This one shows icons, uses delta and fetches every five minutes:

```yaml
# yaml-language-server: $schema=https://docs.dewet.dev/poorgit/schema/config.json
gui:
  nerdFontsVersion: "3"
git:
  diffRenderers:
    - command: delta --{{ colorScheme }} --paging=never
refresher:
  fetchInterval: 300
```

If poorgit doesn't know a setting, such as a misspelled one, it gives its name and line in a notice when it starts. [Coming from lazygit](coming-from-lazygit.md#settings) says which settings carry over from a lazygit configuration.

The first line, a comment, gives editors that use the YAML language server [poorgit's schema](https://docs.dewet.dev/poorgit/schema/config.json). With it, they complete settings, describe them and mark misspelled ones as errors. They give a warning for lazygit's other settings, which poorgit skips.

## Panels and layout

| Setting | Default | Description |
|---------|---------|-------------|
| `gui.sidePanelWidth` | `0.3333` | Share of the screen's width that the side panels take. |
| `gui.expandFocusedSidePanel` | `false` | Makes the focused side panel taller than the others. |
| `gui.expandedSidePanelWeight` | `2` | How many times taller, when there is room for them all. |
| `gui.mainPanelSplitMode` | `flexible` | How the unstaged and staged panes share the space: `horizontal` is side by side, and `vertical` is one above the other. `flexible` puts them side by side in a terminal that has 200 columns or more, or 30 rows or fewer. |
| `gui.expandFocusedMainPane` | `true` | Makes the focused diff pane taller than the other, when they are one above the other. |
| `gui.expandedMainPaneWeight` | `2` | How many times taller. |
| `gui.splitDiff` | `auto` | `always` shows both panes even when one has no changes. |
| `gui.screenMode` | `normal` | The [screen mode](getting-started.md#move-around) to start in: `normal`, `half` or `full`. `--screen-mode`, or `-sm`, overrides it. |
| `gui.enlargedSideViewLocation` | `left` | Where the half screen mode puts the focused side panel. `top` puts it above the diff, a third of the height. |
| `gui.showPanelJumps` | `true` | Shows each panel's number in its title. |
| `gui.switchTabsWithPanelJumpKeys` | `false` | Makes a panel's number go to its next tab when the panel has focus. |
| `gui.statusPanelView` | `dashboard` | What the main pane shows while the status panel has focus: `dashboard` for the selected changes, or `allBranchesLog`. |
| `gui.showCommandLog` | `true` | Shows the [command log](using/command-log.md). |
| `gui.commandLogSize` | `8` | Height of the log in rows. A terminal with fewer than 40 rows gives it one. |
| `gui.showRandomTip` | `true` | Starts the log with a tip. |
| `gui.filterMode` | `substring` | How [filters](using/search.md) match. `fuzzy` matches letters in order. |

## Files

| Setting | Default | Description |
|---------|---------|-------------|
| `gui.showFileTree` | `true` | Shows files as a tree instead of a flat list. |
| `gui.showRootItemInFileTree` | `true` | Gives the tree a row for the whole repository. |
| `gui.fileTreeSortOrder` | `mixed` | `filesFirst` and `foldersFirst` sort the two apart. |
| `gui.fileTreeSortCaseSensitive` | `true` | Sorts capitals before small letters. |

## Scrolling and the mouse

| Setting | Default | Description |
|---------|---------|-------------|
| `gui.mouseEvents` | `true` | Makes clicks and the wheel work in poorgit, and shows a row too wide for its side panel in full under the pointer. Turn it off to select text with the terminal. |
| `gui.scrollHeight` | `2` | Lines that the main pane scrolls at a time. |
| `gui.scrollOffMargin` | `2` | Rows to keep in view beyond the selection. |
| `gui.scrollOffBehavior` | `margin` | `jump` scrolls by half a screen once the selection leaves the view. |

## The diff

| Setting | Default | Description |
|---------|---------|-------------|
| `git.diffRenderers` | none | The programs that draw the diff. See [Diff renderers](diff-renderers.md). |
| `git.focusedDiffRenderer` | none | The renderer to use in a focused diff when the current one can't stage. |
| `git.diffContextSize` | `3` | Unchanged lines around each change. `{` and `}` change it. |
| `git.ignoreWhitespaceInDiffView` | `false` | Ignores whitespace. `<ctrl+w>` changes it. |
| `git.renameSimilarityThreshold` | `50` | How alike two files must be, in percent, to count as a rename. `)` and `(` change it. |
| `gui.useHunkModeInDiffView` | `true` | Selects hunks instead of lines when you focus a diff. |
| `gui.wrapLinesInDiffView` | `true` | Wraps long lines. Without it, `H` and `L` scroll sideways. |
| `gui.tabWidth` | `4` | Columns between tab stops, unless the renderer expands tabs itself. |

## Commits and branches

| Setting | Default | Description |
|---------|---------|-------------|
| `git.mainBranches` | `[master, main]` | Branches whose commits count as merged, and that you rebase onto. |
| `git.allBranchesLogCmds` | none | The git commands that show the [log of all branches](using/branches.md#see-the-log-of-all-branches), in place of the one poorgit draws. Each starts with `git`, and runs without a shell. |
| `git.skipHookPrefix` | `WIP` | A commit whose summary starts with this skips its hooks. |
| `git.truncateCopiedCommitHashesTo` | `12` | How many characters of a commit's hash `<ctrl+o>` copies. `0` copies all of it. |
| `git.overrideGpg` | `false` | Runs signed commits without the terminal. Set it if your signing never asks for a passphrase. |
| `git.log.order` | `default` | The order of commits: `default` for the newest first, `topo-order`, `date-order` or `author-date-order`. All but `default` read the whole history, which is slow in a large repository. |
| `git.log.showWholeGraph` | `false` | Lists the commits of every branch, not only the one you are on. |
| `git.log.showGraph` | `always` | When to draw the graph beside the commits: `always`, `never`, or `when-maximised` for the half and full screen modes. |
| `gui.commitGraphStyle` | `auto` | What the graph is drawn with: `classic` for box drawing characters, or `detailed` for symbols that show where each line goes where lines meet. `auto` is `detailed` in Ghostty, kitty 0.36.2 or later, Rex and any terminal that says it can draw them, such as Benches. It is `classic` in other terminals and inside tmux. `detailed` needs a terminal or font with the characters U+F5D0 to U+F60D. The desktop app always uses `classic`. |
| `git.parseEmoji` | `false` | Shows codes such as `:rocket:` in commit subjects as emoji. |
| `git.merging.args` | empty | More arguments for `git merge`, such as `--no-ff`. |
| `git.merging.squashMergeMessage` | `Squash merge {{selectedRef}} into {{currentBranch}}` | The message of a squash merge that commits. |
| `git.autoStageResolvedConflicts` | `true` | Stages files once you resolve their conflicts. |
| `gui.commitHashLength` | `8` | Characters of each hash to show. `0` shows `*` instead. |
| `gui.commitLength.show` | `true` | Shows the length of the summary as you type it. |

## Refreshing and fetching

| Setting | Default | Description |
|---------|---------|-------------|
| `git.autoRefresh` | `true` | Reads the repository again when something outside poorgit changes it, and at an interval. |
| `refresher.refreshInterval` | `10` | That interval, in seconds. |
| `git.autoFetch` | `true` | Fetches when a repository opens, then at an interval, and lists the open pull requests again if they are shown. Stops when you start a fetch, pull or push of your own. |
| `refresher.fetchInterval` | `60` | That interval, in seconds. `0` turns these fetches off. |
| `git.fetchAll` | `true` | Fetches every remote instead of the default one. |
| `git.autoForwardBranches` | `onlyMainBranches` | After a fetch, brings branches that are only behind to their upstreams: `onlyMainBranches` for those of `git.mainBranches`, `allBranches` or `none`. Skips the branch you are on, and one with changes in another worktree. |

## Questions to skip

| Setting | Default | Description |
|---------|---------|-------------|
| `gui.skipNoStagedFilesWarning` | `false` | Commits everything, without asking, when you have staged nothing. |
| `gui.skipAmendWarning` | `false` | Amends without asking. |
| `gui.skipDiscardChangeWarning` | `false` | Discards lines of the diff without asking. |
| `gui.skipStashWarning` | `false` | Applies a stash entry without asking. |
| `gui.skipRewordInEditorWarning` | `false` | Rewords in the editor without asking. |
| `gui.skipSwitchWorktreeOnCheckoutWarning` | `false` | Switches worktree without asking when another one has the branch. |
| `gui.switchToFilesAfterStashApply` | `true` | Focuses the files panel after you apply a stash entry. |
| `promptToReturnFromSubprocess` | `true` | Waits for `<enter>` after a command that used the terminal. |

## Editor and programs

| Setting | Default | Description |
|---------|---------|-------------|
| `git.path` | the one on your `PATH` | The git to run: its full path, or its name on your `PATH`. |
| `os.editPreset` | from git and the environment | The editor to use: `vim`, `nvim`, `nvim-remote`, `lvim`, `vi`, `emacs`, `nano`, `micro`, `kakoune`, `helix`, `vscode`, `sublime`, `bbedit`, `xcode`, `zed` or `acme`. |
| `os.edit` | the preset's | Command that opens files, with `{{filename}}` for their names. |
| `os.editAtLine` | the preset's | Command that opens a file at a line, with `{{filename}}` and `{{line}}`. |
| `os.editInTerminal` | the preset's | Whether the editor needs the terminal. |
| `os.open` | `open` or `xdg-open` | Command that opens a file in its default program, with `{{filename}}`. |
| `os.openLink` | `open` or `xdg-open` | Command that opens a web page, with `{{link}}`. |
| `os.copyToClipboardCmd` | the system's | Command that copies `{{text}}`. The default is `pbcopy` on macOS, and the first of `wl-copy`, `xclip`, `xsel` and `termux-clipboard-set` elsewhere. |
| `os.readFromClipboardCmd` | the system's | Command that prints the text on the clipboard, to paste a commit message. The default goes with the tool that copies, such as `pbpaste` on macOS. |
| `os.shellFunctionsFile` | none | File with aliases and functions for the [shell prompt](using/repositories-and-shell.md#run-a-shell-command). |
| `agents` | none | Commands to offer a comment on a diff to. See [Comments to agents](using/agents.md#add-an-agent). |
| `services` | none | Hosting services on other domains. See [Pull requests](using/pull-requests.md#create-a-pull-request). |

## Optional features

Turn optional subsystems off at runtime under `features`:

| Setting | Default | Description |
|---------|---------|-------------|
| `features.pullRequests` | `true` | Pull request badges and fetching for branches. |
| `features.reviews` | `true` | The Pull requests tab for reviewing open pull requests, threads and comments. |
| `features.agents` | `true` | Writing comments on a diff and sending them to coding agents. |
| `features.consumers` | `true` | Finding what depends on an entity through a renderer's `consumersCommand`. |

On macOS, when the git on your `PATH` is Apple's `/usr/bin/git`, poorgit runs Homebrew's instead if you have it. Apple's is a wrapper that looks for the real git each time, so without Homebrew's, poorgit finds the real one once and runs that.

Without `os.editPreset`, poorgit looks at git's `core.editor`, then `$GIT_EDITOR`, `$VISUAL` and `$EDITOR`, and falls back to vim.

## Icons and colours

| Setting | Default | Description |
|---------|---------|-------------|
| `gui.nerdFontsVersion` | none | Shows icons from a [Nerd Font](https://www.nerdfonts.com): `"3"`, or `"2"` for an old one. lazygit's older `gui.showIcons` means `"2"`. |
| `gui.showFileIcons` | `true` | Shows an icon for each file, when icons are on. |
| `gui.theme.activeBorderColor` | cyberdream's | Border of the focused panel. |
| `gui.theme.inactiveBorderColor` | cyberdream's | Border of the others. |
| `gui.theme.searchingActiveBorderColor` | cyberdream's | Border of the focused panel during a search. |
| `gui.theme.optionsTextColor` | cyberdream's | The keys in the bottom bar. |
| `gui.theme.selectedLineBgColor` | cyberdream's | Background of the selected row. |
| `gui.theme.inactiveViewSelectedLineBgColor` | cyberdream's | The same, in a panel without focus. |
| `gui.theme.selectedDiffLineBgColor` | `selectedLineBgColor` | Background of a diff's selected rows. It mixes with the renderer's colours: see [The selection](diff-renderers.md#the-selection). |
| `gui.theme.cherryPickedCommitFgColor` | `blue` | Text of copied commits. |
| `gui.theme.cherryPickedCommitBgColor` | `cyan` | Background of copied commits. |
| `gui.theme.unstagedChangesColor` | cyberdream's | Names of files with unstaged changes. |
| `gui.theme.defaultFgColor` | cyberdream's | Other text. |
| `gui.theme.branchColorPatterns` | none | Colours for branches, by a regular expression on their names. The first match counts. |

The defaults are the [cyberdream](https://github.com/scottmckendry/cyberdream.nvim) theme, dark or light to match your terminal's background.

A colour is a list of a colour and any attributes. Write the colour as `#rrggbb`, `default`, or one of the eight terminal colours. The attributes are `bold`, `dim`, `reverse`, `underline` and `strikethrough`.

```yaml
gui:
  theme:
    activeBorderColor: ["#5ea1ff", bold]
    branchColorPatterns:
      "^fix/": "#ff6e5e"
      "^feature/": "#bd5eff"
```

## Keybindings

Set a key under `keybinding`, in the section of the panel that it belongs to. Give one key, a list of keys, or `<disabled>`:

```yaml
keybinding:
  universal:
    quit: [q, <ctrl+q>]
  commits:
    squashDown: <disabled>
```

Write a special key in angle brackets, such as `<enter>`, `<f5>`, `<ctrl+s>` or `<shift+up>`. [Keybindings](keybindings.md) lists the defaults.

| Section | Names |
|---------|-------|
| `universal` | `quit`, `quitWithoutChangingDirectory`, `prevItem`, `nextItem`, `prevBlock`, `nextBlock`, `jumpToBlock`, `goInto`, `focusMainView`, `togglePanel`, `select`, `toggleRangeSelect`, `rangeSelectUp`, `rangeSelectDown`, `prevPage`, `nextPage`, `gotoTop`, `gotoBottom`, `return`, `confirm`, `confirmInEditor`, `cycleDiffRenderers`, `cycleDiffRenderersReverse`, `increaseContextInDiffView`, `decreaseContextInDiffView`, `increaseRenameSimilarityThreshold`, `decreaseRenameSimilarityThreshold`, `toggleWhitespaceInDiffView`, `toggleGeneratedInDiffView`, `nextScreenMode`, `prevScreenMode`, `scrollUpMain`, `scrollDownMain`, `scrollLeft`, `scrollRight`, `refresh`, `openRecentRepos`, `executeShellCommand`, `editConfig`, `openDiffTool`, `suspendApp`, `new`, `edit`, `openFile`, `remove`, `undo`, `redo`, `nextTab`, `prevTab`, `push`, `pull`, `createRebaseOptionsMenu`, `createPatchOptionsMenu`, `diffingMenu`, `filteringMenu`, `extrasMenu`, `queueMenu`, `startSearch`, `nextMatch`, `prevMatch` |
| `status` | `recentRepos`, `allBranchesLogGraph`, `allBranchesLogGraphReverse` |
| `files` | `toggleTreeView`, `collapseAll`, `expandAll`, `commitChanges`, `commitChangesWithoutHook`, `amendLastCommit`, `commitChangesWithEditor`, `fetch`, `stashAllChanges`, `viewStashOptions`, `viewResetOptions`, `openMergeOptions`, `toggleStagedAll`, `confirmDiscard` |
| `branches` | `checkoutBranchByName`, `checkoutPreviousBranch`, `renameBranch`, `pushTag`, `fetchRemote`, `fastForward`, `rebaseBranch`, `mergeIntoCurrentBranch`, `setUpstream`, `createPullRequest`, `viewPullRequestOptions`, `copyPullRequestURL`, `openPullRequestInBrowser`, `submitReview`, `mergePullRequest`, `stackPullRequest`, `nextUnviewedFile`, `showChangesSince` |
| `submodules` | `init`, `update`, `bulkMenu` |
| `commits` | `tagCommit`, `squashDown`, `markCommitAsFixup`, `pickCommit`, `renameCommit`, `renameCommitWithEditor`, `setFixupMessage`, `createFixupCommit`, `squashAboveCommits`, `moveDownCommit`, `moveUpCommit`, `amendToCommit`, `startInteractiveRebase`, `markCommitAsBaseForRebase`, `cherryPickCopy`, `pasteCommits`, `resetCherryPick`, `revertCommit`, `viewResetOptions`, `resetCommitAuthor`, `openPullRequestInBrowser`, `viewBisectOptions` |
| `amendAttribute` | `resetAuthor`, `setAuthor`, `addCoAuthor` |
| `commitFiles` | `checkoutCommitFile` |
| `stash` | `popStash`, `renameStash` |
| `main` | `prevHunk`, `nextHunk`, `prevFile`, `nextFile`, `toggleSelectHunk`, `stageEntity`, `stageChangeUnit`, `showConsumers`, `comment`, `sendToAgent`, `pickBothHunks` |

## What poorgit remembers

poorgit keeps `state.yml` in `$XDG_STATE_HOME/poorgit/`, if you set that variable. Otherwise it is in `~/Library/Application Support/poorgit/` on macOS, or `~/.local/state/poorgit/` on Linux. With `--use-config-dir`, it sits beside `config.yml`. The file records:

- whether you hid the command log
- the repositories that you opened
- the last 1,000 commands that you ran from the [shell prompt](using/repositories-and-shell.md#run-a-shell-command)
