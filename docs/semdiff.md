---
title: Stage functions with semdiff
description: Set up semdiff as the diff view, then stage functions and statements, and see who uses them.
page_type: guide
weight: 30
---

# Stage functions with semdiff

[semdiff](https://github.com/garthdw/semdiff) shows which functions, classes and keys changed. With it as the diff view, you can stage a whole function, or one statement in it, with one key.

![The diff of a shopping cart, with one function selected and its name in the title](media/entity.png)

## Set it up

1. Install semdiff:

   ```sh
   brew install garthdw/tap/semdiff
   ```

2. Add it to poorgit's [configuration file](configuration.md#where-the-file-is):

   ```yaml
   git:
     diffRenderers:
       - name: semdiff
         colorArg: never
         command: semdiff --pager --color=always --theme={{ colorScheme }} --width={{ width }}
         entityStageCommand: semdiff stage --entity {{ entity }} {% if units %}--unit {{ units }}{% endif %} {% if staged %}--staged --reverse{% endif %} -- {{ path }} {{ oldPath }}
         consumersCommand: semdiff impact --entity {{ entity }} --depth {{ depth }} --json
         fileOrderCommand: semdiff --order=dependency --json {{ from }}{% if to %}..{{ to }}{% endif %}
   ```

   `semdiff stage` needs semdiff 0.3.0 or later. With an older semdiff, use `entityPatchCommand` in its place, and `semdiff patch` in place of `semdiff stage`. `--order` needs a semdiff later than 0.3.0. Leave `fileOrderCommand` out with an older one.

3. Start poorgit, and select a changed file. Each changed function has a heading of its own, which stays at the top of the diff while you scroll through the function. Click it there to go back to the start of the function.

If you see git's plain diff instead, run `semdiff --version` in the same shell to check that poorgit can find it.

## Stage part of a change

Press `0` to focus the diff. poorgit selects the first *change unit*: the smallest piece that semdiff can stage, such as a statement. An *entity* is the function, class or key that holds it.

| Key | What it does |
|-----|--------------|
| `<up>`, `<down>` | Select the previous or next change unit. |
| `a` | Switch between selecting lines, change units and entities. |
| `<space>` | Stage the selection. |
| `s` | Stage the whole entity, whatever you selected in it. |
| `u` | Stage the change unit. |
| `d` | Discard the selected lines. In the staged pane, unstage the selection. |
| `<shift+down>` | Extend the selection. |
| `<tab>` | Go to the staged pane, where the same keys unstage. |

semdiff may warn that a unit depends on another one that you haven't staged. The warning appears in the bar at the bottom.

## Compare images

Select a changed image to see its old and new version side by side. Ghostty and kitty show the real image, and other terminals show [an approximation in coloured blocks](diff-renderers.md#images).

## See who uses a function

Press `i` in the diff to list the functions and tests that use the selected entity.

![The consumers of a function, nearest first](media/consumers.png)

- Press `<enter>` to open one in your editor.
- Press `d` to look further: direct users, then their users, then all of them.
- Press `<esc>` to close the list.

## Find out more

- [Diff renderers](diff-renderers.md) describes each setting, and how to use semdiff beside other renderers.
- [semdiff's docs](https://github.com/garthdw/semdiff#documentation) explain its output and its own settings.
