---
title: Diff renderers
description: Probing renderers, wrapping their rows, and staging entities from them.
page_type: concept
weight: 10
---

# Diff renderers

[Diff renderers](../../diff-renderers.md) is the reference for their settings and commands. The model is the lazygit fork's (`docs-master/Custom_DiffRenderers.md` there), and so are the config keys.

## Lines wider than the pane

A line the renderer leaves wider than the pane wraps where lazygit would wrap it: at the last space that fits, or after the last hyphen, or else at the edge. It stays one row to everything that selects, stages or reads the diff, so staging or clicking on any part of it acts on the whole line; only scrolling and drawing count the lines it takes on screen. A renderer that lays its own lines out to the view's width, such as difftastic or delta side by side, leaves nothing to wrap.

With `gui.wrapLinesInDiffView` off, such a line runs past the edge instead, and `H` and `L` scroll the focused diff sideways by a third of its width, until focus leaves it, its content changes or another file is jumped to. A branch's log wraps either way, and a file with merge conflicts never does, as in lazygit.

## The panes' heights

Stacked, the focused pane weighs `gui.expandedMainPaneWeight` against the other's 1 under `gui.expandFocusedMainPane`, which the fork lacks. The staged pane fits its rendering, frame included, where that is less than its share, as the fork's `fittedSecondaryPaneHeight`. Until the rendering is done its height isn't known, and the pane takes its share, since a pane reads the working tree's diff only a little past what it shows.

A pane that grows, as the staged pane's fit or the focus changes, reads on to its new height. A render asks for the section's rows rather than the pane's, so a change of height doesn't render it again.

## Pinned headings

While the view's first row is inside an entity whose heading has scrolled off, that heading, the row with the entity's `b` record, is drawn over it (`DiffPane::pinned_heading`). A row that names no entity, such as semdiff's `⋯ 3 unchanged lines`, counts as inside if the rows that do on both sides of it name the same one, so the heading doesn't come and go.

- The heading covers the row instead of pushing the diff down, so scrolling by a row always moves the diff by one.
- What brings a row to the top of the view, such as a step, a page or a search, scrolls one row less where a heading would cover it (`Rendering::offset_at_top`).
- A click on the pinned heading goes to it, and dragging over it selects no further than the rows in view.
- A pane of fewer than `PINNED_FROM` rows pins nothing, to leave room for the diff.

The desktop app lays the heading over the diff in the same way (`PinnedHeading`), from the headed rows that the bridge sends with each update. Git's own diff has no entities, and keeps the name of the file at the top there.

## Reading ahead

A render stops once it has the rows asked for, and `DiffPane::read_more` asks for more as the view nears the last of them. The scrollbar goes by the rows read, so its thumb would shrink with each batch. A diff is therefore read on in the background, twice as far each time, up to `READ_AHEAD` rows. Past that it is read as the view nears the end, as a generated file can take hundreds of megabytes.

A diff of the working tree that [changed](#refreshes) is read as far as the one it replaces before it shows, so that the thumb doesn't jump. That is up to `READ_AGAIN` rows, for an edit to a longer diff to show without a noticeable wait. The rest is then read on in the background. One that renders again on each refresh isn't read ahead, as the thumb would start over every few seconds.

## Refreshes

A refresh renders the working tree's diff again only if its files may have changed. `RepoWorkingTree::stamp_files` stamps each file with its entry in the index, the commit at `HEAD`, and when it was written, how long it is and the like, as git itself tells whether to read a file again. `FileTree::version` makes one version of the stamps of all that a diff covers, and `DiffRequest` carries it, so a request equal to the one shown needs no render. The stamps are taken before the render starts, so what changes meanwhile has another version at the next refresh.

- **What isn't noticed:** a change to what else a diff depends on, such as git's config, `.gitattributes` or the other files that a semantic renderer reads. A refresh that the user asks for (`RefreshAll`) changes every stamp, so that it renders everything again.
- **What always renders again:** a diff with a submodule, or a directory that git lists as one entry, as what is in them can change without it showing. The logs and the stash do too.

## Keeping the place

A diff that renders again keeps the line looked at on its screen row, and the selection on its lines (`restore`). That line is the end of the selection on screen, or else the middle row. If it is gone, the nearest one that isn't stands in for it. The place is taken as the new rendering replaces the old one, so scrolling meanwhile counts.

- **After a refresh**, rows are matched by their text (`Alignment`, in `poorgit-diff`), as lines added above change every number below them. Line numbers printed beside the text are left out of it. Until the whole diff is read, only a row among several unchanged ones counts, as a lone `}` may be another. A view at the very top with no selection stays there, to show what is added.
- **With another renderer, width or context**, the files are the same but the text may not be, so lines are matched by their numbers (`Place`).

A refresh that comes while a diff renders doesn't start it over, or a slow renderer would never show files that keep changing. What it renders is shown, and then what changed meanwhile is rendered (`Pending::next`).

The desktop app does the same up to as many rows (`PoorgitModel.readAheadRows` and `readAgainRows`).

A renderer's output comes a line or so at a time, and both apps go through every row read so far with each update. The render therefore gathers what it reads into an update every `UPDATE_INTERVAL`. It doesn't wait that long once it has the rows asked for or the renderer has finished, so that the first screen shows at once.

## Line counts

The `+12 -3` at the top right of a diff between commits comes from git, not from what the renderer drew, so it shows before the diff is read and is the same under every renderer. `Command::CountLines` counts every file between the two commits at once, and `DiffRequest::line_counts` adds up those the diff shows. `CountedLines` keeps the last ones for both apps, and asks for others only once the commits or what is left out change. Moving between the files of a pull request or commit therefore counts nothing again. [Generated files](commit-files.md#generated-files) that the diff leaves out aren't counted. A commit's own diff, and the working tree's, have no counts there.

## Images

A renderer sends an image with the kitty graphics protocol, and prints placeholder cells that name it by their colour and say which part of it each shows. The cells are ordinary text to poorgit, so scrolling, popups and the edge of the pane need nothing special.

- `poorgit-term` takes the graphics commands out of the output before libghostty-vt, which drops them. A diff can hold any bytes, so it keeps only an image whose data is in the command, that placeholders show and that the terminal doesn't answer.
- `poorgit-renderer` sets `SEMDIFF_GRAPHICS=kitty` going by `TERM`, since only some terminals with the protocol draw placeholders, and never inside tmux, Zellij or screen. `TERM_PROGRAM` doesn't do, as an editor's terminal inherits it.
- `poorgit-ui` sends an image before the first frame that shows its diff, and frees it after the first frame that doesn't. It sends them again after a command has had the terminal.

## The selection over a renderer's colours

A focused diff's selected rows take `gui.theme.selectedDiffLineBgColor`, poorgit's own setting that falls back to `gui.theme.selectedLineBgColor`, where the renderer left the background unset, and on up to `SOLID_EDGE` blank cells at each end, so that the ends of the row show the selection plainly, as lazygit's do. Only a few, so that rows indented differently still make an even band. Elsewhere, where the renderer set a background, such as delta's red and green, the colour moves towards the selection's by the renderer's `selectedLineBgBlend`, so that what changed still shows. lazygit has no such setting; it is poorgit's own, per renderer because one that colours whole lines, as delta does, needs the mix to show the selection across the text, while one that colours only the changed words, as semdiff with `--no-emphasis` does, can keep its colours.

Only colours whose values poorgit knows mix: true colour, and the 256-colour cube and greys. The terminal's sixteen colours are its palette's, so the selection covers them, as it covers everything in the panels.

## The probe

To stage from a rendering, poorgit must know what each row shows, so it asks each renderer whether it speaks [OSC 1717](https://github.com/stefanhaller/diff-line-metadata-spec). It runs the renderer on empty input with `OSC1717=V1` set and looks for the handshake in its output.

- A `stdinFilter` is run as a shell command.
- An `extDiff` is given git's seven positional arguments over two empty files.
- A `rawGit` is run as `git diff --no-index`, with its `args`, over two empty files. One without `args` is git's own diff, which needs no probe.

An `extDiff` without a command is assumed not to speak the protocol. Results are cached per renderer.

When the main view is focused and the renderer can't be acted on, git's own diff is shown instead, or the renderer named by `git.focusedDiffRenderer` if it speaks the protocol. Leaving the main view switches back.

## Links

A renderer can make any text a link with OSC 8. With `gui.mouseEvents` on, clicking one in the main pane opens it, as in lazygit:

- `lazygit-edit://path:line` and `poorgit-edit://path:line` open the file in the editor (`os.editAtLine`, or `os.edit` without a line), the path taken from the working tree unless it is absolute. In the diff of a commit or of what is staged, the line is followed to where it is in the working tree now, and a commit of a branch that another worktree has checked out opens there. poorgit steps aside while an editor that runs in the terminal has it.
- Anything else goes to `os.openLink`.

The `lazygit-` prefix keeps delta's `--hyperlinks-file-link-format` set up for lazygit working.

The `os` commands that open these run in the user's shell (`$SHELL`), as entity and consumers commands do, with values quoted as lazygit quotes them. A renderer's own command runs in `sh`, as git runs the programs that it is configured with. `lazygit-diff-file://path` and `poorgit-diff-file://path` links, which a commit's diffstat makes, jump to that file's diff.

## Entity staging

A renderer that sends `s` records may have an `entityStageCommand`, which stages an entity in the index itself, or an `entityPatchCommand`, which prints a patch that `git apply --cached` applies as it is. With both, poorgit runs `entityStageCommand`:

- Values are shell-quoted for you.
- Unstaging asks the command to unstage, or for the reversed patch; poorgit never passes `--reverse` to git for it.
- The command runs in the repo's root. The renderer that drew the pane is asked.
- A non-zero exit is reported with its stderr.
- On success, stderr lines starting with `warning: ` are shown in the options bar.
- A patch holding every change of the file on that side stages the whole file instead, so new, deleted and renamed files are staged as such. An `entityStageCommand` handles those itself.
- Several entities are asked for one after the other, each once the one before is staged, since the renderer numbers units from the index as it then is.

In a diff pane, `stageEntity` (`s`) stages the entities of the selected rows, and `stageChangeUnit` (`u`) their units; a row in no unit, such as an entity's header, stands for its whole entity. In the staged pane they unstage. With a unit or entity selected, `select` (space) does the same through the command, and with lines selected it stages the lines. Under a renderer without either command, `s` and `u` say so.

### Selecting units and entities

Under a renderer that sends `s` records, a hunk is a change unit:

- Focusing a diff pane selects the first unit on screen, whatever `gui.useHunkModeInDiffView` says. In a file wholly added or deleted it selects a line, as the one hunk is the whole file.
- The select toggle (`a`) steps line → change unit → entity, and the options bar names the mode. Without `s` records it switches between line and hunk, as before.
- Up and down step from unit to unit, or entity to entity, a unit that is only a span included. An entity's header is no stop of its own in unit mode while it has units below it.
- A unit's rows can lie apart, around another unit's, as when a moved statement's two ends are one unit. Selecting it highlights, stages and comments on its own rows only, and stepping goes to the unit between them before the one below. A range of units still takes every row from its first to its last.
- Stepping by hunk, unit or entity (including `<left>` / `<right>` and extending with shift) fits the selected block in view and keeps `gui.scrollOffMargin` rows beyond it where there is room, honouring `gui.scrollOffBehavior`.
- In a file shown without entities, such as a line diff, a hunk is a run of change rows, an edited line shown as one `e` row included.
- Up and down scroll half a view at a time through a block taller than the pane, and leave it once its end shows, or stay there if no block follows. Going up into one starts at its end. `<left>` and `<right>` leave it at once. A unit whose rows are apart is scrolled through only up to the next unit, as its own second part comes after that one. lazygit has none of this: its hunks jump.
- Shift grows a range by a unit or an entity at a time.
- A diff is read a part at a time, so a selected hunk, unit or entity can go on past what is read. The pane then reads on until it ends, and selects the rest. Until then, staging, discarding, adding to a custom patch and commenting are refused, as they would take only a part.
- The focused pane's title names the entity of the selected unit or entity, from `b` records, but not of a selected line.
- Switching panes keeps entity mode where the other pane's renderer states entities too.

## Consumers

`consumersCommand` lists what depends on the selected row's entity, given `entity`, `path` and `depth` (1, then 2, then 0 for all). It prints JSON with `schemaVersion: 1`; the fork's `Custom_DiffRenderers.md` describes the fields. Only the fields shown are read, so a renderer may print more.

In a diff pane, `showConsumers` (`i`) runs it for the entity of the selected row and lists the dependents, nearest first, then the tests. A report that isn't complete lists its possible callers under an `INCOMPLETE` heading, and one found by name says it is approximate. `enter` opens the selected one in the editor at its line, a possible caller with one site at that site; `d` asks again at depth 1, 2, then all; `esc` closes it. A failing command is reported with the first line of its stderr.
