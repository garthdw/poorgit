//! The mouse: clicking, dragging and the wheel.

use poorgit_diff::selection;
use ratatui::layout::Position;
use unicode_width::UnicodeWidthStr;

use super::committing::CommitDrag;
use super::{App, CommitRow, Effect, Mouse, RESET, first_row_shown};
use crate::autoscroll::Autoscroll;
use crate::layout::{self, Panel};
use crate::pane::PaneId;
use crate::scrolling::Scroll;
use crate::{diffstat, view};

/// What the pointer is dragging, from when its button is pressed until it is let go.
#[derive(Debug)]
pub(super) enum Drag {
    /// The selected commits, to move them where they are dropped.
    Commits(CommitDrag),
    Pane(PaneDrag),
}

/// A range being selected by dragging in a diff pane, from the row clicked.
#[derive(Debug)]
pub(super) struct PaneDrag {
    pane: PaneId,
    from: usize,
    autoscroll: Autoscroll,
}

impl App {
    /// As lazygit: a click focuses what is under the pointer and selects the row it is on, and
    /// the wheel scrolls the pane under the pointer, leaving the selection where it is.
    pub(super) fn mouse(&mut self, kind: Mouse, position: Position) -> Vec<Effect> {
        if self.popups.prompt().is_some() {
            return vec![];
        }
        if kind == Mouse::Click {
            self.awaited_match = None;
        }
        // A drag follows the pointer wherever it goes.
        match (&self.drag, kind) {
            (Some(Drag::Commits(_)), Mouse::Drag) => return self.drag_commits(position),
            (Some(Drag::Commits(_)), Mouse::Release) => return self.drop_commits(),
            (Some(Drag::Pane(_)), Mouse::Drag) => return self.drag_to(position),
            (Some(Drag::Pane(_)), Mouse::Release) => {
                self.drag = None;
                return vec![];
            }
            _ => {}
        }
        if kind == Mouse::Click
            && let Some(link) = view::link_at(self, position)
        {
            return vec![Effect::OpenLink(link)];
        }
        // What is behind a popup only scrolls.
        if self.popups.shown().is_some() && kind == Mouse::Click {
            return vec![];
        }
        let areas = self.areas();
        // As lazygit's `handleInfoClick`: the mode's reset ends the footer.
        let reset_width = u16::try_from(RESET.len()).unwrap_or(u16::MAX);
        if kind == Mouse::Click
            && self.mode().is_some()
            && areas.footer.contains(position)
            && position.x >= areas.footer.right().saturating_sub(reset_width)
        {
            return self.reset_mode();
        }
        let scroll = self.config.gui.scroll_height;
        if let Some(pane) = PaneId::ALL.into_iter().find(|&pane| {
            self.pane_area(pane)
                .is_some_and(|area| area.contains(position))
        }) {
            return match kind {
                Mouse::Click if self.review_page().is_some() && self.main_focused() => vec![],
                Mouse::Click if self.review_page().is_some() => self.focus_pane(pane),
                Mouse::Click => match self.link_at(pane, position).map(str::to_owned) {
                    Some(link) => self.open_link(pane, &link),
                    None => self.click_pane(pane, position),
                },
                Mouse::Drag | Mouse::Release => vec![],
                Mouse::ScrollUp => self.scroll(pane, Scroll::Up(scroll)),
                Mouse::ScrollDown => self.scroll(pane, Scroll::Down(scroll)),
            };
        }
        let Some(panel) = Panel::ALL
            .into_iter()
            .find(|&panel| areas.panel(panel).contains(position))
        else {
            return vec![];
        };
        match kind {
            Mouse::Click => {
                let inner = layout::inner(areas.panel(panel));
                let row = inner
                    .contains(position)
                    .then(|| self.item_at(panel, usize::from(position.y - inner.y)))
                    .flatten();
                if let Some(row) = row.filter(|_| panel == Panel::Commits)
                    && self.start_commit_drag(row)
                {
                    return vec![];
                }
                // As lazygit, a click selects one row, ending a range.
                self.focus_side_panel_at(panel, |list, len, height| {
                    if let Some(row) = row {
                        list.select_only(row, len, height);
                    }
                })
            }
            Mouse::ScrollUp | Mouse::ScrollDown => {
                let rows = isize::try_from(scroll).unwrap_or(isize::MAX);
                let rows = if kind == Mouse::ScrollUp { -rows } else { rows };
                let (len, height) = (self.list_len(panel), self.panel_height(panel));
                if let Some(list) = self.list_mut(panel) {
                    list.scroll(rows, len, height);
                }
                vec![]
            }
            Mouse::Drag | Mouse::Release => vec![],
        }
    }

    /// Moves the pointer to `position`, and says whether it is on another row than before.
    pub fn hover(&mut self, position: Position) -> bool {
        let areas = self.areas();
        let hovered = Panel::ALL.into_iter().find_map(|panel| {
            let inner = layout::inner(areas.panel(panel));
            inner
                .contains(position)
                .then(|| (panel, usize::from(position.y - inner.y)))
        });
        let moved = hovered != self.hovered;
        self.hovered = hovered;
        moved
    }

    /// Which item of `panel`'s list is shown `row` rows down.
    pub fn item_at(&self, panel: Panel, row: usize) -> Option<usize> {
        let offset = self.list(panel)?.offset;
        match self.commit_rows(panel) {
            None => Some(offset + row).filter(|&item| item < self.list_len(panel)),
            Some(rows) => match rows.get(first_row_shown(&rows, offset) + row)? {
                CommitRow::Commit(index) => Some(*index),
                _ => None,
            },
        }
    }

    /// Focuses `pane` with the row clicked selected, or the hunk it is in.
    fn click_pane(&mut self, pane: PaneId, position: Position) -> Vec<Effect> {
        let was_focused = self.focused_pane() == Some(pane);
        let effects = if was_focused {
            vec![]
        } else {
            self.focus_pane(pane)
        };
        self.drag = None;
        let Some(row) = self.row_under(pane, position) else {
            return effects;
        };
        let page = self.page(pane);
        let rows = self.pane(pane).select_rows();
        let hunks = self.hunk_mode(pane, &rows);
        let shown = self.pane_mut(pane);
        if shown.selection.is_some() {
            let prior = shown.selection.filter(|_| was_focused);
            shown.selection = Some(selection::click(prior, &rows, row, hunks));
            self.drag = Some(Drag::Pane(PaneDrag {
                pane,
                from: row,
                autoscroll: Autoscroll::default(),
            }));
        }
        let shown = self.pane_mut(pane);
        if shown.pinned_heading(page) == Some(row) {
            shown.scroll_to(row);
        }
        effects
    }

    /// Selects from the row clicked to the one under the pointer, or the nearest in view, and
    /// scrolls on once it is held at the pane's edge, as the fork's `onDragInFocusedView`.
    fn drag_to(&mut self, position: Position) -> Vec<Effect> {
        let Some(Drag::Pane(mut drag)) = self.drag.take() else {
            return vec![];
        };
        let Some(inner) = self.pane_area(drag.pane).map(layout::inner) else {
            return vec![];
        };
        let pointer = isize::from(i16::try_from(position.y).unwrap_or(i16::MAX))
            - isize::from(i16::try_from(inner.y).unwrap_or(i16::MAX));
        self.select_dragged(&drag, pointer);
        let tick = drag
            .autoscroll
            .update(pointer, usize::from(inner.height), |_| true);
        self.drag = Some(Drag::Pane(drag));
        tick.map(Effect::Autoscroll).into_iter().collect()
    }

    /// Selects from where `drag` started to the row `pointer` rows below its pane's top, kept to
    /// the rows in view, as the pointer can be well past them.
    fn select_dragged(&mut self, drag: &PaneDrag, pointer: isize) {
        let page = self.page(drag.pane);
        let shown = self.pane_mut(drag.pane);
        let in_view = pointer.clamp(0, isize::try_from(page).unwrap_or(isize::MAX) - 1);
        let visible = shown.visible_rows(page);
        let row = shown
            .row_at(in_view.unsigned_abs(), page)
            .map(|row| row.max(visible.start))
            .or(visible.last());
        if let Some(row) = row.filter(|_| shown.selection.is_some()) {
            shown.selection = Some(selection::drag(drag.from, row));
        }
    }

    /// Scrolls the dragged pane a row for its autoscroll tick `generation`, extending the range
    /// to the row the pointer is then over, as the fork's `handleDragAutoscroll`. Down, it waits
    /// on the rendering for rows not yet read rather than stopping at them.
    pub(super) fn autoscroll_pane(&mut self, generation: u64) -> Vec<Effect> {
        let Some(Drag::Pane(mut drag)) = self.drag.take() else {
            return vec![];
        };
        let mut effects = Vec::new();
        if let Some(direction) = drag.autoscroll.direction(generation) {
            let before = self.pane(drag.pane).offset;
            effects = self.scroll(
                drag.pane,
                if direction < 0 {
                    Scroll::Up(1)
                } else {
                    Scroll::Down(1)
                },
            );
            let reading = self
                .pane(drag.pane)
                .shown
                .as_ref()
                .is_some_and(|shown| !shown.done);
            if self.pane(drag.pane).offset == before && !(direction > 0 && reading) {
                drag.autoscroll.cancel();
            } else {
                self.select_dragged(&drag, drag.autoscroll.pointer());
                effects.push(Effect::Autoscroll(drag.autoscroll.next()));
            }
        }
        self.drag = Some(Drag::Pane(drag));
        effects
    }

    /// The row of `pane`'s rendering at `position`.
    fn row_under(&self, pane: PaneId, position: Position) -> Option<usize> {
        let inner = layout::inner(self.pane_area(pane)?);
        if !inner.contains(position) {
            return None;
        }
        self.pane(pane)
            .row_at(usize::from(position.y - inner.y), self.page(pane))
    }

    /// The OSC 8 link of `pane`'s text at `position`, if any.
    fn link_at(&self, pane: PaneId, position: Position) -> Option<&str> {
        let area = self
            .diff_area(pane)
            .filter(|area| area.contains(position))?;
        let (row, line) =
            (self.pane(pane)).line_at((position.y - area.y).into(), self.page(pane))?;
        let mut columns = self.pane(pane).left + usize::from(position.x - area.x);
        let (_, format) = row.line(line).find(|(text, _)| {
            let width = text.width();
            let found = columns < width;
            columns = columns.saturating_sub(width);
            found
        })?;
        format.link.as_deref()
    }

    /// As lazygit: an edit link opens its file in the editor, at its line if it has one, and
    /// any other link opens in the browser.
    fn open_link(&mut self, pane: PaneId, link: &str) -> Vec<Effect> {
        if let Some(entry) = diffstat::SCHEMES
            .iter()
            .find_map(|scheme| link.strip_prefix(scheme))
        {
            return self.jump_to_file(pane, entry);
        }
        let Some(target) = ["lazygit-edit://", "poorgit-edit://"]
            .iter()
            .find_map(|scheme| link.strip_prefix(scheme))
        else {
            if crate::markdown::is_web_url(link) {
                return vec![Effect::OpenLink(link.to_owned())];
            }
            return self.refuse(format!("Refusing to open non-web link: {link}"));
        };
        // A path, then an optional `:line`, as lazygit's `^lazygit-edit://(.+?)(?::(\d*))?$`.
        let (path, line) = match target.rsplit_once(':') {
            Some((path, line)) if line.bytes().all(|byte| byte.is_ascii_digit()) => (path, line),
            _ => (target, ""),
        };
        if path.is_empty() {
            return self.refuse(format!("Invalid lazygit-edit URL format: {link}"));
        }
        self.edit_file_of_diff(pane, path, line.parse().ok())
    }
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;
    use poorgit_core::{DiffRequest, Event, FileVersion, OfDiff};
    use poorgit_git::File;

    use crate::app::Message;
    use crate::app::tests::{
        EARLY, app_with, commit_files_app, consumers_app, consumers_title, empty_snapshot, file,
        files_row, find_consumers, key, mouse, pending_request, render_request, rendered, row_text,
        rows, shown_status, text_rows, wrapped_rows,
    };
    use crate::consumers::ConsumersRequest;

    /// lazygit's `ShouldHandleMouseEvent`.
    #[test]
    fn ignores_clicks_behind_a_popup() {
        let (mut app, _) = app_with(vec![file(b" M", "a"), file(b" M", "b")]);
        let selected = app.files_list.selected;
        app.alert("error".into());
        let (column, row) = files_row(&app, 2);
        assert_eq!(mouse(&mut app, Mouse::Click, column, row), []);
        assert_eq!(app.files_list.selected, selected);
    }

    #[test]
    fn focuses_the_panel_or_main_pane_clicked() {
        let (mut app, _) = app_with(vec![file(b" M", "a")]);
        let commits = app.areas().panel(Panel::Commits);
        mouse(&mut app, Mouse::Click, commits.x + 2, commits.y + 1);
        assert_eq!(app.focused, Panel::Commits);
        let main = app.areas().main;
        mouse(&mut app, Mouse::Click, main.x + 2, main.y + 2);
        assert!(app.main_focused());
        let (column, row) = files_row(&app, 0);
        mouse(&mut app, Mouse::Click, column, row);
        assert!(!app.main_focused());
        assert_eq!(app.focused, Panel::Files);
    }

    /// A rendering whose second row has a cell linking to `link`, five cells in.
    fn rendered_with_link(app: &mut App, request: &DiffRequest, link: &str) {
        let mut linked = text_rows("\nxxxxxxxxxx");
        linked[1].link(5..6, link);
        rendered(app, request, 0, linked, true);
    }

    /// Clicks the cell `rendered_with_link` linked.
    fn click_link(app: &mut App) -> Vec<Effect> {
        let main = layout::inner(app.areas().main);
        mouse(app, Mouse::Click, main.x + 5, main.y + 1)
    }

    #[test]
    fn opens_the_editor_at_an_edit_links_line() {
        for (link, path, line) in [
            ("lazygit-edit://src/a.rs:12", "src/a.rs", Some(12)),
            ("poorgit-edit://b.txt", "b.txt", None),
            ("lazygit-edit:///abs/c.txt:", "/abs/c.txt", None),
        ] {
            let (mut app, effects) = app_with(vec![file(b" M", "a")]);
            rendered_with_link(&mut app, &render_request(&effects), link);
            assert_eq!(
                click_link(&mut app),
                [Effect::Edit {
                    paths: vec![path.into()],
                    line,
                    diff: Some(OfDiff {
                        worktree: None,
                        version: FileVersion::WorkingTree,
                    }),
                }],
                "{link}"
            );
            assert!(
                !app.main_focused(),
                "a link opens without focusing the main pane"
            );
        }
    }

    #[test]
    fn opens_a_commits_edit_link_at_the_commits_line() {
        let mut app = commit_files_app();
        let request = pending_request(&app);
        rendered_with_link(&mut app, &request, "lazygit-edit://file1:2");
        assert_eq!(
            click_link(&mut app),
            [Effect::Edit {
                paths: vec!["file1".into()],
                line: Some(2),
                diff: Some(OfDiff {
                    worktree: None,
                    version: FileVersion::Commit("c1".into()),
                }),
            }]
        );
    }

    #[test]
    fn opens_other_links_with_the_link_opener() {
        let (mut app, effects) = app_with(vec![file(b" M", "a")]);
        rendered_with_link(&mut app, &render_request(&effects), "https://example.com");
        assert_eq!(
            click_link(&mut app),
            [Effect::OpenLink("https://example.com".into())]
        );
    }

    #[test]
    fn refuses_non_web_links_from_a_diff() {
        for link in [
            "file:///etc/passwd",
            "javascript:alert(1)",
            "x-apple-systempreferences:com.apple.preference.security",
            "-flag",
            "https://example.com\nhttps://evil.com",
        ] {
            let (mut app, effects) = app_with(vec![file(b" M", "a")]);
            rendered_with_link(&mut app, &render_request(&effects), link);
            assert_eq!(click_link(&mut app), [], "{link}");
            assert!(app.notice.is_some(), "{link}");
        }
    }

    #[test]
    fn opens_a_link_on_a_wrapped_lines_next_row() {
        let (mut app, effects) = app_with(vec![file(b" M", "a")]);
        let mut linked = wrapped_rows(
            "+one two \x1b]8;;https://example.com\x1b\\three\x1b]8;;\x1b\\ four\n",
            10,
        );
        linked.extend(rows(2, "a"));
        rendered(&mut app, &render_request(&effects), 0, linked, true);
        let main = layout::inner(app.areas().main);
        assert_eq!(
            mouse(&mut app, Mouse::Click, main.x + 4, main.y + 1),
            [Effect::OpenLink("https://example.com".into())]
        );
    }

    #[test]
    fn says_when_an_edit_link_is_malformed() {
        let (mut app, effects) = app_with(vec![file(b" M", "a")]);
        rendered_with_link(&mut app, &render_request(&effects), "lazygit-edit://");
        assert_eq!(click_link(&mut app), []);
        assert_eq!(
            app.notice.as_deref(),
            Some("Invalid lazygit-edit URL format: lazygit-edit://")
        );
    }

    #[test]
    fn scrolls_the_pane_under_the_wheel() {
        let files: Vec<File> = (0..100)
            .map(|index| file(b" M", &format!("f{index:03}")))
            .collect();
        let (mut app, effects) = app_with(files.clone());
        rendered(&mut app, &render_request(&effects), 0, rows(200, "a"), true);
        let main = app.areas().main;
        mouse(&mut app, Mouse::ScrollDown, main.x + 2, main.y + 2);
        assert_eq!(app.main.offset, 2);
        mouse(&mut app, Mouse::ScrollUp, main.x + 2, main.y + 2);
        assert_eq!(app.main.offset, 0);
        let (column, row) = files_row(&app, 0);
        for _ in 0..10 {
            mouse(&mut app, Mouse::ScrollDown, column, row);
        }
        assert_eq!(
            (app.files_list.offset, app.files_list.selected),
            (20, 0),
            "the selection stays put"
        );
        app.update(Message::Core(Event::Refreshed(Ok(Box::new(
            empty_snapshot(files),
        )))));
        assert_eq!(
            app.files_list.offset, 20,
            "a refresh leaves the view where the wheel put it"
        );
    }

    #[test]
    fn keeps_the_selected_path_across_refreshes() {
        let (mut app, _) = app_with(vec![file(b" M", "b"), file(b" M", "c")]);
        key(&mut app, "j");
        key(&mut app, "j");
        app.update(Message::Core(Event::Refreshed(Ok(Box::new(
            empty_snapshot(vec![file(b" M", "a"), file(b" M", "b"), file(b" M", "c")]),
        )))));
        assert_eq!(
            app.selected_node().map(|node| node.path().to_string()),
            Some("c".into())
        );
    }

    #[test]
    fn shows_the_consumers_of_the_selected_rows_entity_and_opens_one() {
        let mut app = consumers_app("consumers {{ entity }} {{ depth }}");
        key(&mut app, "0");
        key(&mut app, "a");
        key(&mut app, "a");
        key(&mut app, "j");
        assert_eq!(row_text(&app, 2).as_deref(), Some("-three"));
        let effects = key(&mut app, "i");
        assert_eq!(shown_status(&app).as_deref(), Some("Finding consumers"));
        let request = find_consumers(&mut app, &effects);
        assert_eq!(
            request,
            ConsumersRequest {
                renderer: 0,
                entity: EARLY.into(),
                path: "file1".into(),
                depth: 1,
            }
        );
        assert_eq!(
            consumers_title(&app).as_deref(),
            Some("Consumers of Outer › early depth ≤ 1")
        );
        assert_eq!(shown_status(&app), None, "found");
        key(&mut app, "j");
        key(&mut app, "j");
        assert_eq!(
            key(&mut app, "<enter>"),
            [Effect::Edit {
                paths: vec!["src/events.ts".into()],
                line: Some(33),
                diff: Some(OfDiff {
                    worktree: None,
                    version: FileVersion::WorkingTree,
                }),
            }],
            "the possible caller at its one site, past the INCOMPLETE heading"
        );
        assert_eq!(app.popups.shown(), None);
        assert!(app.main_focused());
    }
}
