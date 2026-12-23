---
title: Diff renderers
description: How to configure the program that draws the diff, and what poorgit passes to it.
page_type: reference
weight: 80
---

# Diff renderers

A diff renderer draws the diff in place of git. List yours under `git.diffRenderers`. poorgit starts with the first, and `|` goes to the next.

```yaml
git:
  diffRenderers:
    - name: semdiff
      colorArg: never
      command: semdiff --pager --color=always --theme={{ colorScheme }} --width={{ width }}
      entityStageCommand: >-
        semdiff stage --entity {{ entity }}
        {% if units %}--unit {{ units }}{% endif %}
        {% if staged %}--staged --reverse{% endif %}
        -- {{ path }} {{ oldPath }}
      consumersCommand: semdiff impact --entity {{ entity }} --depth {{ depth }} --json
      fileOrderCommand: semdiff --order=dependency --json {{ from }}{% if to %}..{{ to }}{% endif %}
    - type: extDiff
      command: difft --color=always --background={{ colorScheme }} --context={{ diffContext }}
    - command: delta --{{ colorScheme }} --paging=never
  focusedDiffRenderer: delta
```

## Settings of a renderer

| Setting | Default | Description |
|---------|---------|-------------|
| `type` | `stdinFilter` | How poorgit runs it. See the next table. |
| `name` | first word of the command | What poorgit calls it. |
| `command` | none | The command, as a [template](#template-values). |
| `colorArg` | `always` | For `stdinFilter`, git's `--color` argument. Use `never` for a renderer that git's colours confuse. |
| `args` | none | For `rawGit`, more arguments for `git diff`. |
| `entityStageCommand` | none | Stages an [entity](#entity-staging). |
| `entityPatchCommand` | none | Prints the patch that stages an entity, for a renderer without `entityStageCommand`. |
| `consumersCommand` | none | Lists what uses an entity. See [Consumers](#consumers). |
| `fileOrderCommand` | none | Orders the files of a commit, a pull request or, in the desktop app, your uncommitted changes. See [File order](#file-order). |
| `selectedLineBgBlend` | `50` | How far, in percent, a background the renderer sets moves towards the selection's colour on a selected row. See [The selection](#the-selection). |

| Type | What the command does |
|------|-----------------------|
| `stdinFilter` | Reads git's diff on standard input, as a pager does. delta works this way. |
| `extDiff` | Compares the files itself, as git's `diff.external`. difftastic works this way. Without a command, poorgit uses the one set in git. |
| `rawGit` | Nothing: git draws its own diff, with `args` such as `--color-words`. |

## Template values

Commands are [minijinja](https://docs.rs/minijinja) templates, and run in your shell. poorgit quotes the values.

| Value | Meaning |
|-------|---------|
| `width` | Width of the pane. |
| `colorScheme` | `dark` or `light`, to match the terminal's background. |
| `columnWidth` | Width of one side of a side-by-side layout. For `stdinFilter` only. |
| `diffContext` | Lines of context, which `{` and `}` change. For `extDiff` only. |

The renderer runs in a pseudo-terminal with `TERM=dumb`, `COLUMNS` set to the pane's width and `OSC1717=V1`.

## The selection

On a selected row, up to two blank cells at each end, and the cells the renderer left without a background, take the selection's colour. That is `gui.theme.selectedDiffLineBgColor`, or `gui.theme.selectedLineBgColor` when it isn't set. Where the renderer set a background elsewhere, `selectedLineBgBlend` mixes the two: at `50` the colour moves halfway towards the selection's, and at `0` it stays the renderer's.

A renderer that colours whole lines, such as delta, shows the selection mostly at the ends of a line at `0`, so it reads better with some mix. One that colours only the changed words can keep its colours:

```yaml
git:
  diffRenderers:
    - command: semdiff --pager --color=always --no-emphasis --syntax=all
      selectedLineBgBlend: 0
```

True colours and the 256-colour palette mix. The terminal's sixteen colours depend on its theme, so the selection covers them, whatever the setting.

## Images

In Ghostty and kitty, poorgit sets `SEMDIFF_GRAPHICS=kitty`, so that semdiff shows the real images. In other terminals, and inside tmux, Zellij or screen, semdiff draws them with coloured blocks. To always get blocks, add `--images blocks` to semdiff's command.

Another renderer can show images with the [kitty graphics protocol](https://sw.kovidgoyal.net/kitty/graphics-protocol/). poorgit passes on an image sent with `a=T`, `U=1`, `q=2` and an `i` of its own, and drops every other graphics command. Unicode placeholders in the output show the image.

## Staging from a renderer

To stage from a renderer's output, poorgit has to know what each row shows. A renderer says so with [OSC 1717](https://github.com/stefanhaller/diff-line-metadata-spec), in records that terminals ignore.

| Renderer says | You can stage |
|---------------|---------------|
| Nothing | Nothing. poorgit shows another diff while the pane has focus. |
| Which line each row shows | Lines and hunks. |
| Which entity each row belongs to, with [osc1717e](https://github.com/garthdw/osc1717e) | Change units and entities too. |

poorgit asks each renderer once, by running it on empty input. If it says nothing, a focused diff uses `git.focusedDiffRenderer`, or git's own diff.

## Entity staging

`entityStageCommand` stages an entity, or unstages it, in the index itself. A renderer without one can have an `entityPatchCommand` instead, which prints a patch that `git apply --cached` can apply. Both get these values:

| Value | Meaning |
|-------|---------|
| `entity` | The entity's id, from the records. |
| `units` | Numbers of the change units, separated by spaces. Empty for the whole entity. |
| `path` | The file, relative to the repository. |
| `oldPath` | Its path before a rename, when you unstage a staged rename. |
| `staged`, `reverse` | `true` when you unstage. A patch must then be the reverse one. |

- The command runs in the root of the repository.
- If it fails, poorgit shows what it printed to standard error.
- If it succeeds, poorgit shows the lines of standard error that start with `warning: `.

## Consumers

`consumersCommand` lists what depends on an entity. It gets `entity`, `path` and `depth`: `1` for direct users, `2` for their users as well, and `0` for all.

It prints JSON with `schemaVersion: 1`. [semdiff's JSON output](https://github.com/garthdw/semdiff/blob/main/docs/json.md) shows the format.

## File order

`fileOrderCommand` gives the order to read the files of a commit or a [pull request](using/pull-requests.md#go-through-its-files) in. It gets `from` and `to`, the hashes of the commits that the diff is between. For a commit without a parent, `from` is git's empty tree. It runs only once you list the files in its order, or select a pull request while that is the view you chose last.

The desktop app can list uncommitted changes in its order too. `from` is then the commit checked out, and there is no `to`, so leave out what depends on it with `{% if to %}`. As the order changes while you edit, the command runs again on every refresh. Files that it leaves out are last: semdiff leaves out untracked files.

It prints JSON with the files in order, by their new path: `{"files": [{"path": "src/lib.rs"}]}`. poorgit ignores anything else in it. It uses the command of the first renderer that has one, whichever renderer draws the diff. If the command fails, poorgit shows the first line of standard error, and the files stay in path order.

The diff of a whole pull request is in this order too, as is every diff of all files in the desktop app. poorgit waits up to 0.3 seconds for the command, then shows the diff in path order. Once the command finishes, poorgit draws the diff again in the new order, unless you have scrolled or moved the selection.

## Links

A renderer can make any text a link, with OSC 8. Click one to open it:

| Link | Opens |
|------|-------|
| `poorgit-edit://path:line` | The file in your editor, at the line. |
| `poorgit-diff-file://path` | The file's diff, in the diff of a commit. |
| Any other | The address in your browser. |

The same links with `lazygit-` in place of `poorgit-` work too. For delta, pass `--hyperlinks --hyperlinks-file-link-format='poorgit-edit://{path}:{line}'`.
