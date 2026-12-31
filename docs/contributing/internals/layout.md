---
title: Layout
description: How the windows share the screen, the modes that escape resets, and the screen modes.
page_type: concept
weight: 125
---

# Layout

`layout::areas` is lazygit's `GetWindowDimensions`: the side panels and the main window share the width by weight, and `layout::split` hands out a weight's remainder a cell at a time as boxlayout does, so the sizes match lazygit's to the cell. `App::pane_area` lays the diff panes out inside the main window; [Diff renderers](diff-renderers.md#the-panes-heights) has how they share it.

### Fitted panels

While a side panel shows a view opened from another (`View::is_subview`), such as a pull request's or commit's files, no side panel is taller than its rows need, and an empty one takes only its title's row, as on a short screen. lazygit keeps their heights. `App::needed_height` has what each needs, and `layout::fit` shares what one leaves among the rest. If none needs it, the view that was opened takes it.

Two empty panels keep their share: the focused one, so that focus opens it, and a subview, since it may still be loading. One with rows is fitted even with focus. The focused one gets the rows it needs before the others share the rest, of which each keeps five if it needs as many. So moving focus moves the panels only if they need more rows than there are. A stash with none of its entries open has three rows without focus, as in lazygit, so that a long one leaves room for what was opened. The commits panel also keeps room for the rows that dragging a commit adds, since its rows would otherwise move under the pointer.

So a refresh, or opening a view, can change the panels' heights, as focus and a resize do. After any of these, `App::keep_selections_in_view` scrolls each panel whose height changed to its selection, unless the wheel had taken the selection out of view.

## Modes

With nothing of its own to close, such as a range, filter or subview, escape in a side panel resets what is under way (`App::mode`), as lazygit's `ModeHelper`: the custom patch, then the marked base, then the copied commits, then the operation git stopped partway through, which it asks to abort. The footer names the first of these in place of the version, with a `(Reset)` to click.

An operation counts only while no `Change::Rebase` runs or waits. A refresh can find the rebase that poorgit runs to reword a commit, for example, and aborting it isn't up to the user. lazygit hides it likewise (`HideWorkingTreeState`), but blocks the keys too.

## Screen modes

`+` and `_` cycle the normal, half and full screen modes, as lazygit's `ScreenModeActions`. The mode starts as `gui.screenMode`, or `--screen-mode` over it, and lives in the `App`, not the config, so a mode left behind isn't saved.

- With a side panel focused, the half mode gives it half the width, as lazygit's `getMidSectionWeights`, or under `gui.enlargedSideViewLocation: top` a third of the height above the main window, as its portrait mode. The full mode gives it the screen. Either way the other side panels take no room, as its `fullHeightBox`.
- With a diff pane or the command log focused, both modes leave the side panels no room. lazygit counts its extras window as a side window here, which the full mode hides while it has focus; poorgit counts the log with the main window it sits in.
- With a diff pane focused, the full mode shows it alone, as the fork's `mainSectionChildren`, so `pane_area` gives the other none while `App::shows` still holds for it: it keeps its rendering, and `<tab>` shows it again without rendering it.
- A side panel or main window left no room is an empty `Rect`. `view::draw` skips empty panels, and `pane_area` and `Areas::extras` give none for an empty main window, since a list's footer or a scrollbar is drawn a cell in from the edge and would land on the border of the window beside it. An empty `Rect` takes no clicks.

A mode change moves the windows as a resize does. The diff renders again at its pane's new width, which a renderer that lays its output out to the width, or git's diffstat, needs, as the fork's `stat_follows_a_screen_mode_change` test pins down. Out of the normal mode, focus moving between a side panel and the main window moves the windows too, wherever the focus comes from. `App::update` renders the diff again once the main window's width differs from `diff_width`, its width when the diff was last asked for, while a pane is on screen. The command log, focused, takes the panes' room, so moving in and out of it renders nothing unless the width the panes come back to has changed. A render asked for twice at the same size, as a resize's is, starts once.

With `git.log.showGraph: when-maximised`, the half and full modes draw the graph of the commits. lazygit also widens the commits and branches lists in them, with author and date columns. poorgit doesn't yet.
