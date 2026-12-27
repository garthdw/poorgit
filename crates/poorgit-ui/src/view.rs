use std::ops::Range;
use std::rc::Rc;

use crate::keybindings::{KeyOption, Keybinding};
use crate::theme::{self, Theme};
use libghostty_vt::style::{Style as CellStyle, StyleColor, Underline};
use poorgit_config::SelectionBlend;
use poorgit_core::{Review, wording};
use poorgit_filetree::{FileTree, StatusFilter};
use poorgit_git::{Credential, Head, RecentRepository, short_hash};
use poorgit_hosting::pull_request::{RemarkKind, Reviewable, Thread, ThreadState};
use poorgit_renderer::Consumer;
use ratatui::Frame;
use ratatui::buffer::Cell;
use ratatui::layout::{Constraint, Layout, Margin, Position, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Borders, Clear, Paragraph};
use unicode_width::UnicodeWidthStr;

use crate::app::{
    App, BranchesTab, CommitRow, CommitsTab, FilesTab, Mode, View, first_row_shown, options_titles,
};
use crate::branches;
use crate::command_log::Entry;
use crate::consumers::{self, ConsumersPopup, Item};
use crate::layout::{
    GUTTER_WIDTH, Panel, clear_of, inner, popup_of_rows, popup_text_area, popup_text_width,
    popup_width,
};
use crate::list::{List, ListState};
use crate::markdown::{self, Look, TextRow};
use crate::merge_conflicts::MergeView;
use crate::pane::PaneId;
use crate::pictures::Fit;
use crate::popup::{
    Chosen, CommitMessage, Menu, MenuRow, Popup, TextBox, ThreadReader, Written, menu_list,
};
use crate::reviews::{self, Mark, Tab};
use crate::search::{SearchPrompt, Searched};
use crate::status;
use crate::text::{expand_tabs, scrolled, shorten, time_ago, wrap};
use crate::text_input::TextInput;
use crate::widgets::frame::{
    PopupFrame, draw_scrollbar, draw_subtitle, draw_title, highlight_matches, highlight_row,
    panel_block,
};
use crate::widgets::message_box::MessageBox;
use crate::widgets::panel_list::{PanelList, Selection};
use crate::widgets::popup_list::draw_list;
use crate::widgets::scrolling_text::ScrollingText;
use crate::widgets::text_field::{draw_prompt, draw_text_input, draw_wrapped_input};

mod panels;

use panels::panel_lines;

pub fn draw(frame: &mut Frame, app: &App) {
    let areas = app.areas();
    // A screen mode leaves the panels it hides no room, where a footer or scrollbar drawn a
    // cell in from the edge would land on the border of the one beside it.
    for panel in Panel::ALL
        .into_iter()
        .filter(|&panel| !areas.panel(panel).is_empty())
    {
        draw_panel(frame, app, panel, areas.panel(panel));
    }
    for pane in PaneId::ALL {
        if let Some(area) = app.pane_area(pane) {
            draw_pane(frame, app, pane, area);
            draw_title(frame, area, pane_title(app, pane), pane_border(app, pane));
            if app.shown_merge().is_none() && app.review_page().is_none() {
                draw_subtitle(
                    frame,
                    area,
                    diff_subtitle(app, pane),
                    pane_border(app, pane),
                );
            }
            draw_pane_scrollbar(frame, app, pane, area);
        }
    }
    if let Some(area) = areas.extras {
        draw_command_log(frame, app, area);
    }
    draw_footer(frame, app, areas.footer);
    draw_hovered_row(frame, app);
    draw_popup(frame, app, app.body_area());
}

/// The row the pointer rests on, over what is beside its panel, if the panel is too narrow for it.
fn draw_hovered_row(frame: &mut Frame, app: &App) {
    let Some((panel, row)) = app.hovered.filter(|_| app.popups.shown().is_none()) else {
        return;
    };
    let area = app.areas().panel(panel);
    let Some(line) = panel_lines(app, panel, area).into_iter().nth(row) else {
        return;
    };
    let shown = inner(area);
    let width = u16::try_from(line.width()).unwrap_or(u16::MAX);
    if width <= shown.width {
        return;
    }
    // A column is left empty after it, to set it off from the text it covers.
    let covered = Rect {
        y: shown.y + u16::try_from(row).unwrap_or(u16::MAX),
        width: width.saturating_add(1),
        height: 1,
        ..shown
    }
    .intersection(frame.area());
    frame.render_widget(Clear, covered);
    let style = app.theme.default_text.patch(app.theme.selected_line);
    frame.render_widget(Paragraph::new(line).style(style), covered);
}

fn draw_panel(frame: &mut Frame, app: &App, panel: Panel, area: Rect) {
    let is_focused = app.focused == panel;
    let lines = panel_lines(app, panel, area);
    let filter = (app.files.tree.status_filter()).filter(|_| app.view(panel) == View::Files);
    let list = PanelList {
        border: panel_border(app, panel),
        subtitle: filter.map(|filter| match filter {
            StatusFilter::Staged => "(only staged)",
            StatusFilter::Unstaged => "(only unstaged)",
            StatusFilter::Tracked => "(only tracked)",
            StatusFilter::Untracked => "(only untracked)",
            StatusFilter::Conflicted => "(only conflicting)",
        }),
        left: if is_focused { app.side_left } else { 0 },
        selection: app.list(panel).map(|list| {
            let len = app.list_len(panel);
            let index = if len == 0 { 0 } else { list.selected + 1 };
            let go_back = &app.config.keybinding.universal.return_;
            Selection {
                count: format!("{index} of {len}"),
                go_back: first(go_back).filter(|_| app.goes_back(panel)),
                rows: app.commit_rows(panel).map_or(len, |rows| rows.len()),
                offset: list.offset,
                selected: selected_rows(app, panel, list),
                // lazygit's `selectedLineBgColor`, or bold while the panel isn't focused.
                style: if is_focused {
                    app.theme.selected_line
                } else {
                    app.theme.inactive_selected_line
                },
            }
        }),
        matches: panel_matches(app, panel, &lines),
        lines,
    };
    list.draw(frame, &app.theme, area, |width| {
        panel_title(app, panel, width)
    });
}

/// Which rows in view of `panel` are selected, from the top of the view.
fn selected_rows(app: &App, panel: Panel, list: &ListState) -> Vec<usize> {
    if !has_rows(app, panel) {
        return Vec::new();
    }
    let selected = list.selected_range();
    match app.commit_rows(panel) {
        Some(rows) => rows[first_row_shown(&rows, list.offset)..]
            .iter()
            .enumerate()
            .filter(|(_, row)| matches!(row, CommitRow::Commit(index) if selected.contains(index)))
            .map(|(row, _)| row)
            .collect(),
        None => (selected.start().saturating_sub(list.offset)
            ..(selected.end() + 1).saturating_sub(list.offset))
            .collect(),
    }
}

/// Where each of `lines` of `panel` has what is searched for, and whether that is the current
/// match.
fn panel_matches(app: &App, panel: Panel, lines: &[Line]) -> Vec<Vec<(Range<usize>, bool)>> {
    let Some((search, cursor)) = app.search(Searched::View(app.view(panel))) else {
        return Vec::new();
    };
    let current = search.current(cursor);
    let matches = lines.iter().enumerate().map(|(y, line)| {
        let Some(row) = app.item_at(panel, y) else {
            return Vec::new();
        };
        search.marks(row, &line.to_string(), current)
    });
    matches.collect()
}

fn draw_footer(frame: &mut Frame, app: &App, area: Rect) {
    // As lazygit's information view: the mode under way, else the version.
    let information_line =
        mode_status(app).unwrap_or_else(|| Line::styled(app.version, app.theme.default_text));
    let version_width = u16::try_from(information_line.width()).unwrap_or_default();
    let [options, information] =
        Layout::horizontal([Constraint::Fill(1), Constraint::Length(version_width)])
            .spacing(1)
            .areas(area);
    let mut footer: Vec<Span> = Vec::new();
    if let Some((message, kind)) = app.statuses.shown(std::time::Instant::now()) {
        let palette = app.theme.palette;
        let (text, color) = match kind {
            status::Kind::Waiting => (format!("{message} {}", spinner()), palette.cyan),
            status::Kind::Toast => (message.into_owned(), palette.cyan),
            status::Kind::SuccessToast => (message.into_owned(), palette.green),
            status::Kind::ErrorToast => (message.into_owned(), palette.red),
        };
        footer.extend([Span::styled(text, Style::new().fg(color)), Span::raw(" ")]);
    }
    let hints_width = usize::from(options.width).saturating_sub(Line::from(footer.clone()).width());
    match &app.notice {
        Some(notice) => footer.extend([
            Span::styled(notice.as_str(), Style::new().fg(app.theme.palette.red)),
            Span::raw(" "),
        ]),
        None if app.menu_filter().is_some() => footer.extend(hints(app, hints_width)),
        None if app.prompt.is_some() => {}
        None => footer.extend(search_status(app).unwrap_or_else(|| hints(app, hints_width))),
    }
    let footer = Line::from(footer);
    if let Some(prompt) = app.prompt.as_ref().filter(|_| app.menu_filter().is_none()) {
        let width = u16::try_from(footer.width()).unwrap_or(u16::MAX);
        let [status, input] =
            Layout::horizontal([Constraint::Length(width), Constraint::Min(30)]).areas(area);
        frame.render_widget(footer, status);
        draw_search_prompt(frame, app, prompt, input);
    } else {
        frame.render_widget(footer, options);
        frame.render_widget(Paragraph::new(information_line), information);
    }
}

fn draw_popup(frame: &mut Frame, app: &App, body: Rect) {
    let Some(shown) = app.popups.shown() else {
        return;
    };
    let options = &shown.border_options(&app.config.keybinding);
    match shown {
        Popup::Consumers(popup) => draw_consumers(frame, app, options, popup, body),
        Popup::Confirm {
            title,
            prompt,
            offset,
            then,
        } => {
            MessageBox::new(title, prompt)
                .with_rows_above(then.rows_above(prompt, body))
                .draw(frame, &app.theme, options, body, *offset);
        }
        Popup::Alert {
            title,
            message,
            offset,
        } => MessageBox::new(title, message).draw(frame, &app.theme, options, body, *offset),
        Popup::CommitMessage(popup) => draw_commit_message(frame, app, options, popup, body),
        Popup::TextBox(text_box) => draw_text_box(frame, app, options, text_box, body),
        Popup::Threads(reader) => draw_threads(frame, app, options, reader, body),
        Popup::Prompt { title, input, .. } => {
            draw_prompt(frame, &app.theme, title, options, input, body);
        }
        Popup::Credential { credential, input } => {
            let title = match credential {
                Credential::Username => "Username",
                Credential::Password => "Password",
                Credential::Passphrase => "Enter passphrase for SSH key",
                Credential::Pin => "Enter PIN for SSH key",
                Credential::Token => "Enter Token for SSH key",
            };
            let masked = credential.is_secret().then(|| TextInput::masked(input));
            let input = masked.as_ref().unwrap_or(input);
            draw_prompt(frame, &app.theme, title, options, input, body);
        }
        Popup::Menu(menu) => draw_menu(frame, app, options, menu, body),
    }
}

/// How often lazygit's default `gui.spinner` turns.
pub const SPINNER_RATE: std::time::Duration = std::time::Duration::from_millis(50);

/// What is under way on an item of a list, as lazygit's `ItemOperationToString`, with a spinner.
fn operation_on(app: &App, item: &status::Item) -> Option<Span<'static>> {
    let operation = app.statuses.shown_on(item, std::time::Instant::now())?;
    let text = match operation {
        status::QUEUED => operation.to_owned(),
        operation => format!("{operation} {}", spinner()),
    };
    Some(Span::styled(text, Style::new().fg(app.theme.palette.cyan)))
}

/// A space and what is under way on `item`, if anything is.
fn operation_after(app: &App, item: &status::Item) -> Vec<Span<'static>> {
    operation_on(app, item).map_or_else(Vec::new, |operation| vec![Span::raw(" "), operation])
}

/// lazygit's default `gui.spinner` frame for now.
fn spinner() -> char {
    const FRAMES: [char; 4] = ['|', '/', '-', '\\'];
    let ticks = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |since| since.as_millis() / SPINNER_RATE.as_millis());
    FRAMES[usize::try_from(ticks % 4).unwrap_or_default()]
}

fn first(binding: &Keybinding) -> Option<String> {
    binding.first().map(ToString::to_string)
}

fn capitalised(text: &str) -> String {
    let mut characters = text.chars();
    let first = characters.next().into_iter().flat_map(char::to_uppercase);
    first.chain(characters).collect()
}

/// lazygit's options bar, naming each action's first key, cut after the last hint that fits in
/// `width`.
fn hints(app: &App, width: usize) -> Vec<Span<'static>> {
    let keys = &app.config.keybinding;
    let hints: Vec<(&str, Option<String>)> = match app.popups.shown() {
        Some(popup) => (popup.options(keys).iter())
            .map(|option| (option.does, first(&option.keys)))
            .collect(),
        None => (app.focused_hints().into_iter())
            .chain([("Keybindings", &keys.universal.option_menu)])
            .map(|(hint, binding)| (hint, first(binding)))
            .collect(),
    };
    let style = app.theme.options_text;
    let hints: Vec<Span> = mode_hints(app)
        .into_iter()
        .chain(hints.into_iter().map(|(action, key)| (action, key, style)))
        .filter_map(|(action, key, style)| {
            let hint = format!("{}: {}", capitalised(action), key?);
            Some(Span::styled(hint, style))
        })
        .collect();
    fit_hints(hints, style, width)
}

/// The keys for what is under way, coloured to stand out, as lazygit's mode-specific keybindings.
/// They do nothing in a popup, so unlike lazygit's they don't show over one.
fn mode_hints(app: &App) -> Vec<(&'static str, Option<String>, Style)> {
    if app.popups.shown().is_some() {
        return Vec::new();
    }
    let keys = &app.config.keybinding;
    let palette = app.theme.palette;
    let in_commits =
        !app.main_focused && !app.command_log.focused && app.view(app.focused) == View::Commits;
    let pastes = in_commits && !app.copied.shown().is_empty();
    [
        app.patch.is_some().then_some((
            "View custom patch options",
            &keys.universal.create_patch_options_menu,
            palette.yellow,
        )),
        app.operation.map(|operation| {
            let (_, view) = options_titles(operation);
            (
                view,
                &keys.universal.create_rebase_options_menu,
                palette.yellow,
            )
        }),
        (in_commits && app.bisect.is_some()).then_some((
            "View bisect options",
            &keys.commits.view_bisect_options,
            palette.green,
        )),
        pastes.then_some((
            "Paste (cherry-pick)",
            &keys.commits.paste_commits,
            palette.cyan,
        )),
    ]
    .into_iter()
    .flatten()
    .map(|(hint, binding, color)| (hint, first(binding), Style::new().fg(color)))
    .collect()
}

/// The hints that fit in `width`, as lazygit's `formatBindingInfos` joins them, ending in `| …`
/// where some are left out. Unlike lazygit's, it leaves room for that ellipsis, which would
/// otherwise run past the edge itself.
fn fit_hints(hints: Vec<Span<'static>>, style: Style, width: usize) -> Vec<Span<'static>> {
    const SEPARATOR: &str = " | ";
    const MORE: &str = " | …";
    let count = hints.len();
    let mut used = 0;
    let mut fitted = Vec::new();
    for (index, hint) in hints.into_iter().enumerate() {
        let more = Span::styled(MORE, style);
        let reserve = if index + 1 < count { more.width() } else { 0 };
        if index > 0 {
            if used + SEPARATOR.len() + hint.width() + reserve > width {
                fitted.push(more);
                break;
            }
            fitted.push(Span::styled(SEPARATOR, style));
            used += SEPARATOR.len();
        }
        used += hint.width();
        fitted.push(hint);
    }
    fitted
}

fn panel_border(app: &App, panel: Panel) -> Style {
    if app.focused == panel && !app.main_focused {
        focused_border(app, Searched::View(app.view(panel)))
    } else {
        app.theme.inactive_border
    }
}

/// The border of what has focus, as lazygit's while it is `searched` or not.
fn focused_border(app: &App, searched: Searched) -> Style {
    if app.filter(searched).is_some() || app.search(searched).is_some() {
        app.theme.searching_border
    } else {
        app.theme.active_border
    }
}

/// lazygit's status of the filter or search of what has focus, with the keys it takes.
fn search_status(app: &App) -> Option<Vec<Span<'static>>> {
    let searched = app.searched()?;
    let keys = &app.config.keybinding.universal;
    let (status, hints) = if let Some(filter) = app.filter(searched) {
        (
            format!("Filter: matches for '{}' ", filter.text),
            vec![(&keys.return_, "Exit filter mode")],
        )
    } else {
        let (search, cursor) = app.search(searched)?;
        let exit = (&keys.return_, "Exit search mode");
        match search.len() {
            0 => (
                format!("Search: No matches for '{}' ", search.text),
                vec![exit],
            ),
            count => (
                format!(
                    "Search: matches for '{}' ({} of {count}) ",
                    search.text,
                    search.current(cursor) + 1
                ),
                vec![
                    (&keys.next_match, "Next match"),
                    (&keys.prev_match, "Previous match"),
                    exit,
                ],
            ),
        }
    };
    let hints: Vec<String> = hints
        .into_iter()
        .filter_map(|(binding, hint)| Some(format!("{}: {hint}", first(binding)?)))
        .collect();
    Some(vec![
        Span::styled(status, Style::new().fg(app.theme.palette.cyan)),
        Span::styled(hints.join(", "), app.theme.options_text),
    ])
}

fn draw_search_prompt(frame: &mut Frame, app: &App, prompt: &SearchPrompt, area: Rect) {
    let prefix = if prompt.searched.is_filtered() {
        "Filter: "
    } else {
        "Search: "
    };
    let [label, input] =
        Layout::horizontal([Constraint::Length(8), Constraint::Fill(1)]).areas(area);
    let cyan = Style::new().fg(app.theme.palette.cyan);
    frame.render_widget(Line::styled(prefix, cyan), label);
    draw_text_input(frame, &app.theme, &prompt.input, input, true);
}

/// As `highlight_row`, keeping some of the background the renderer gave the text in `text`, so
/// that its colours still say what changed.
fn highlight_diff_row(
    frame: &mut Frame,
    area: Rect,
    text: Rect,
    row: usize,
    style: Style,
    blend: SelectionBlend,
) {
    let (Some(line), Some(selection)) = (area.rows().nth(row), style.bg) else {
        highlight_row(frame, area, row, style);
        return;
    };
    let buffer = frame.buffer_mut();
    let text_line = line.intersection(text);
    buffer.set_style(
        Rect {
            width: text_line.x - line.x,
            ..line
        },
        style,
    );
    if text_line.is_empty() {
        return;
    }
    let start = buffer.index_of(text_line.x, text_line.y);
    let Some(cells) = buffer
        .content
        .get_mut(start..start + usize::from(text_line.width))
    else {
        return;
    };
    select_text_cells(cells, style, selection, blend);
}

/// How many blank cells at each end of a selected diff row take the selection's colour alone.
const SOLID_EDGE: usize = 2;

/// Selects a diff row's cells: they keep `blend` of the renderer's background, except up to
/// `SOLID_EDGE` blanks at each end, which take the selection's alone, as lazygit's do, so that
/// the row's ends show plainly that it is selected. Only a few, so that rows indented
/// differently still line up.
fn select_text_cells(cells: &mut [Cell], style: Style, selection: Color, blend: SelectionBlend) {
    let blank = |cell: &Cell| cell.symbol().trim().is_empty();
    let start = cells
        .iter()
        .position(|cell| !blank(cell))
        .unwrap_or(cells.len())
        .min(SOLID_EDGE);
    let end = cells
        .iter()
        .rposition(|cell| !blank(cell))
        .map_or(0, |last| last + 1)
        .max(cells.len().saturating_sub(SOLID_EDGE));
    for (index, cell) in cells.iter_mut().enumerate() {
        let background = if (start..end).contains(&index) {
            theme::selected_background(cell.bg, selection, blend)
        } else {
            selection
        };
        cell.set_style(style.bg(background));
    }
}

/// The scrollbar of a diff pane, or of the merge view in it.
fn draw_pane_scrollbar(frame: &mut Frame, app: &App, id: PaneId, area: Rect) {
    let border = pane_border(app, id);
    if let Some(merge) = app.shown_merge().filter(|_| id == PaneId::Main) {
        draw_scrollbar(
            frame,
            area,
            merge.picker.lines().len(),
            merge.offset,
            border,
        );
        return;
    }
    if app.review_page().is_some() {
        let rows = review_page_rows(app).len();
        draw_scrollbar(frame, area, rows, app.reviews.offset, border);
        return;
    }
    let pane = app.pane(id);
    let rows = pane.shown.as_ref().map_or(0, |shown| shown.height());
    // The thumb is at the end once the last row is in view, though a diff scrolls on until that
    // row is at the top, which lazygit's thumb allows for.
    draw_scrollbar(frame, area, rows, pane.offset, border);
}

/// lazygit's `[key]─` before a title, naming the key that focuses it.
fn jump_label(app: &App, binding: Option<&Keybinding>) -> Option<Span<'static>> {
    binding
        .filter(|_| app.config.gui.show_panel_jumps)
        .and_then(first)
        .map(|key| Span::raw(format!("[{key}]─")))
}

/// The pane's title, after `[0]` on the pane `universal.focusMainView` focuses.
fn pane_title(app: &App, pane: PaneId) -> Line<'static> {
    let label = jump_label(app, Some(&app.config.keybinding.universal.focus_main_view))
        .filter(|_| app.main_view_pane() == pane);
    let tabs = app.review_tab().map(|shown| {
        let comments = app.reviews.items().map_or(0, |items| items.len());
        let tabs = Tab::ALL.map(|tab| {
            let title = match tab {
                Tab::Comments if comments > 0 => format!("{} ({comments})", tab.title()),
                _ => tab.title().to_owned(),
            };
            (title, tab == shown)
        });
        let mut tabs = tab_spans(app, tabs.into());
        tabs.push(Span::raw(" · "));
        tabs
    });
    let title = [Span::raw(app.pane_title(pane))];
    Line::from_iter(
        (label.into_iter())
            .chain(tabs.into_iter().flatten())
            .chain(title),
    )
}

/// How many lines the diff in `pane` adds and deletes, once they are counted.
fn line_count_spans(app: &App, pane: PaneId) -> Vec<Span<'static>> {
    let palette = app.theme.palette;
    app.shown_line_counts(pane).map_or_else(Vec::new, |counts| {
        vec![
            Span::styled(format!("+{}", counts.added), palette.green),
            Span::raw(" "),
            Span::styled(format!("-{}", counts.deleted), palette.red),
        ]
    })
}

/// How many lines the diff in `pane` adds and deletes, and, as the fork's
/// `IgnoringWhitespaceSubTitle`, whether it ignores whitespace.
fn diff_subtitle(app: &App, pane: PaneId) -> Line<'static> {
    let mut spans = line_count_spans(app, pane);
    if app.config.git.ignore_whitespace_in_diff_view {
        if !spans.is_empty() {
            spans.push(Span::raw(" "));
        }
        spans.push(Span::raw("(ignoring whitespace)"));
    }
    spans.into()
}

/// The titles of `tabs`, the shown one highlighted as lazygit's window title has it.
fn tab_spans(app: &App, tabs: Vec<(String, bool)>) -> Vec<Span<'static>> {
    let mut spans = Vec::new();
    for (index, (title, shown)) in tabs.into_iter().enumerate() {
        if index > 0 {
            spans.push(Span::raw(" - "));
        }
        spans.push(if shown {
            Span::styled(
                title,
                Style::new()
                    .fg(app.theme.palette.green)
                    .add_modifier(Modifier::BOLD),
            )
        } else {
            Span::raw(title)
        });
    }
    spans
}

/// The `spans` of tabs, scrolled if need be for `room` columns to have the one at `shown` in view:
/// its end, or its start if there isn't room for all of it.
fn scrolled_to_tab(spans: Vec<Span<'static>>, shown: usize, room: usize) -> Vec<Span<'static>> {
    let start: usize = spans[..shown].iter().map(Span::width).sum();
    let end = start + spans[shown].width();
    if end <= room || start == 0 {
        return spans;
    }
    let room = room.saturating_sub(1);
    let left = end.saturating_sub(room).min(start);
    let scrolled = scrolled(&Line::from(spans), left, room).spans;
    std::iter::once(Span::raw("…")).chain(scrolled).collect()
}

/// The panel's jump label and title, or its tabs, with the one shown in view in `width` columns.
fn panel_title(app: &App, panel: Panel, width: usize) -> Line<'static> {
    let number = jump_label(
        app,
        app.config
            .keybinding
            .universal
            .jump_to_block
            .get(panel.index()),
    );
    let untabbed = match (app.view(panel), &app.branch_commits) {
        (View::CommitFiles, _) => {
            let by = by_dependency(app.commit_files.as_ref().map(|shown| &shown.files));
            Some(format!("{}{by}", app.panel_title(panel)))
        }
        (View::ReviewFiles, _) => Some(review_files_title(app)),
        (View::BranchCommits, Some(branch_commits)) => {
            Some(format!("Commits ({})", branch_commits.of.title()))
        }
        _ => None,
    };
    let tabs: Vec<(String, bool)> = match (untabbed, panel) {
        (Some(title), _) => vec![(title, false)],
        (None, Panel::Files) => vec![
            (
                format!("Files{}", by_dependency(Some(&app.files.tree))),
                app.files_tab == FilesTab::Files,
            ),
            ("Worktrees".into(), app.files_tab == FilesTab::Worktrees),
            ("Submodules".into(), app.files_tab == FilesTab::Submodules),
        ],
        (None, Panel::Branches) => {
            let mut tabs = vec![
                (
                    "Local branches".into(),
                    app.branches_tab == BranchesTab::Local,
                ),
                (
                    app.remote_branches.as_ref().map_or_else(
                        || "Remotes".into(),
                        |open| format!("Remote branches ({})", open.remote),
                    ),
                    app.branches_tab == BranchesTab::Remotes,
                ),
                ("Tags".into(), app.branches_tab == BranchesTab::Tags),
            ];
            if app.capabilities.reviews {
                tabs.push((
                    "Pull requests".into(),
                    app.branches_tab == BranchesTab::PullRequests,
                ));
            }
            tabs
        }
        (None, Panel::Commits) => vec![
            ("Commits".into(), app.commits_tab == CommitsTab::Commits),
            ("Reflog".into(), app.commits_tab == CommitsTab::Reflog),
        ],
        (None, _) => vec![(app.panel_title(panel).to_owned(), false)],
    };
    let shown = tabs.iter().position(|(_, shown)| *shown);
    let mut spans = tab_spans(app, tabs);
    if let Some(shown) = shown {
        let room = width.saturating_sub(number.as_ref().map_or(0, Span::width));
        // The spans between the tabs are separators.
        spans = scrolled_to_tab(spans, 2 * shown, room);
    }
    Line::from_iter(number.into_iter().chain(spans))
}

/// The number of the pull request whose files are open, and how many of them the user has viewed.
fn review_files_title(app: &App) -> String {
    let number = app
        .reviews
        .list
        .selected()
        .map_or(0, |review| review.summary.number);
    let files = app.reviews.files();
    let since = app.reviews.since_label();
    // Those that say more leave out "Files of", for the count to fit.
    let title = match by_dependency(files.map(|files| &files.tree)) {
        _ if !since.is_empty() => format!("#{number}{since}"),
        "" => format!("Files of #{number}"),
        by => format!("#{number}{by}"),
    };
    let viewed = (files.zip(app.reviews.review()))
        .and_then(|(files, review)| review.viewed_count(files.tree.files()));
    match viewed {
        Some((viewed, files)) => format!("{title} · {viewed} of {files} viewed"),
        None => title,
    }
}

/// What the title of the files in `tree` says of their order, if it isn't that of their paths.
fn by_dependency(tree: Option<&FileTree>) -> &'static str {
    match tree {
        Some(tree) if tree.is_ordered() => " by dependency",
        _ => "",
    }
}

fn has_rows(app: &App, panel: Panel) -> bool {
    match app.view(panel) {
        View::Files => app.selected_node().is_some(),
        _ => app.list_len(panel) > 0,
    }
}

/// lazygit's status of the mode under way, with its reset.
fn mode_status(app: &App) -> Option<Line<'static>> {
    let palette = app.theme.palette;
    let cyan = Style::new().fg(palette.cyan);
    let yellow = Style::new().fg(palette.yellow);
    let (status, style) = match (app.mode()?, app.copied.shown().len()) {
        (Mode::Comparing, _) => (
            app.comparison.as_ref()?.status(),
            Style::new().fg(palette.magenta),
        ),
        (Mode::Filtering, _) => (
            app.filtering.as_ref()?.status(),
            Style::new().fg(palette.red),
        ),
        (Mode::Patch, _) => ("Building patch".to_owned(), yellow.bold()),
        (Mode::MarkedBase, _) => ("Marked a base commit for rebase".to_owned(), cyan),
        (Mode::Copied, 1) => ("1 commit copied".to_owned(), cyan),
        (Mode::Copied, copied) => (format!("{copied} commits copied"), cyan),
        (Mode::Stopped(operation), _) => (wording::operation_status(operation).to_owned(), yellow),
        (Mode::Bisecting, _) => ("Bisecting".to_owned(), Style::new().fg(palette.green)),
    };
    Some(Line::from(vec![
        Span::styled(format!("{status} "), style),
        Span::styled(crate::app::RESET, style.add_modifier(Modifier::UNDERLINED)),
    ]))
}

fn pane_border(app: &App, id: PaneId) -> Style {
    if app.main_focused && app.focused_pane == id {
        focused_border(app, Searched::Pane(id))
    } else {
        app.theme.inactive_border
    }
}

fn draw_pane(frame: &mut Frame, app: &App, id: PaneId, area: Rect) {
    let block = Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(pane_border(app, id));
    let height = usize::from(inner(area).height);
    if let Some(merge) = app.shown_merge().filter(|_| id == PaneId::Main) {
        draw_merge(frame, app, merge, block, area);
        return;
    }
    if app.review_page().is_some() {
        let text = review_page_text(app, area);
        frame.render_widget(block, area);
        let offset = text.offset;
        text.draw(frame);
        if app.review_page() == Some(Tab::Comments) && app.main_focused {
            let selected = review_item_rows(app, app.reviews.item_index());
            for row in selected.start.max(offset)..selected.end.min(offset + height) {
                highlight_row(frame, inner(area), row - offset, app.theme.selected_line);
            }
        }
        return;
    }
    let pane = app.pane(id);
    let visible = pane.visible_rows(height);
    // As the fork's inclusion gutter: a mark beside each row with lines in the patch.
    let in_patch = Line::styled("✓", Style::new().fg(app.theme.palette.green));
    let marks = app.patch_marks(id, visible.clone()).map(|marks| {
        let mark = |marked| {
            if marked {
                in_patch.clone()
            } else {
                Line::default()
            }
        };
        marks.into_iter().map(mark).collect::<Vec<_>>()
    });
    let thread_marks = || {
        let marks = app.thread_marks(id, visible.clone())?;
        Some(
            marks
                .into_iter()
                .map(|mark| thread_mark(app, mark))
                .collect(),
        )
    };
    let marks = marks.or_else(thread_marks);
    let width = app.diff_area(id).map_or(0, |area| area.width.into());
    let lines: Vec<Line> = match &pane.shown {
        Some(_) => (0..height)
            .map_while(|screen_row| pane.line_at(screen_row))
            .map(|(row, line)| diff_line(row, line, pane.left, width))
            .collect(),
        None if pane.loading => vec![Line::styled("loading...", app.theme.default_text)],
        None => Vec::new(),
    };
    frame.render_widget(block, area);
    if let Some(text) = app.diff_area(id) {
        frame.render_widget(Paragraph::new(lines), text);
    }
    if let Some(marks) = marks {
        let marks: Vec<Line> = (0..height)
            .map_while(|screen_row| marks.get(pane.row_at(screen_row)? - visible.start))
            .cloned()
            .collect();
        let gutter = Rect {
            width: GUTTER_WIDTH,
            ..inner(area)
        };
        frame.render_widget(Paragraph::new(marks), gutter.intersection(inner(area)));
    }
    let blend = pane
        .shown
        .as_ref()
        .and_then(|shown| shown.diff.request.renderer)
        .and_then(|renderer| app.config.git.diff_renderers.get(renderer))
        .map(|renderer| renderer.selected_line_bg_blend)
        .unwrap_or_default();
    let text = app.diff_area(id).unwrap_or(inner(area));
    for row in selected_in_view(app, id, height).into_iter().flatten() {
        highlight_diff_row(
            frame,
            inner(area),
            text,
            row,
            app.theme.selected_diff_line,
            blend,
        );
    }
    if let Some((search, cursor)) = app.search(Searched::Pane(id))
        && let Some(area) = app.diff_area(id)
    {
        let current = search.current(cursor);
        // A row may go on for many lines, so it is searched once.
        let mut searched = None;
        for (y, area) in area.rows().enumerate() {
            let (Some(index), Some((row, line))) = (pane.row_at(y), pane.line_at(y)) else {
                break;
            };
            let (_, marks) = match searched.take_if(|(searched, _)| *searched == index) {
                Some(marks) => searched.insert(marks),
                None => searched.insert((index, search.marks(index, &row.text, current))),
            };
            let shown = row.lines.get(line).cloned().unwrap_or(0..row.text.len());
            let text = row.text.get(shown.clone()).unwrap_or_default();
            let first = marks.partition_point(|(found, _)| found.end <= shown.start);
            let marks = marks
                .iter()
                .skip(first)
                .take_while(|(found, _)| found.start < shown.end)
                .map(|(found, is_current)| {
                    let found = found.start.max(shown.start) - shown.start
                        ..found.end.min(shown.end) - shown.start;
                    (found, *is_current)
                });
            let margin = u16::try_from(row.margin_columns(line)).unwrap_or(u16::MAX);
            let area = Rect {
                x: area.x.saturating_add(margin),
                width: area.width.saturating_sub(margin),
                ..area
            };
            highlight_matches(frame, app.theme.palette, area, pane.left, text, marks);
        }
    }
}

/// lazygit's command log: its header in cyan, the tip in green after a yellow `Random tip:`,
/// each command indented, as lazygit's `LogCommand` writes them, and what one printed after a
/// magenta `Git output:`, as lazygit's `getCmdWriter` does, from the row scrolled to.
fn draw_command_log(frame: &mut Frame, app: &App, area: Rect) {
    let border = if app.command_log.focused {
        app.theme.active_border
    } else {
        app.theme.inactive_border
    };
    let palette = app.theme.palette;
    let lines: Vec<Line> =
        app.command_log
            .entries
            .iter()
            .flat_map(|entry| match entry {
                Entry::Header(text) => vec![
                    Line::styled(text.clone(), Style::new().fg(palette.cyan)),
                    Line::raw(""),
                ],
                Entry::Tip(text) => {
                    let mut lines = text.lines();
                    let first = Line::from(vec![
                        Span::styled("Random tip", Style::new().fg(palette.yellow)),
                        Span::raw(": "),
                        Span::styled(
                            lines.next().unwrap_or_default().to_owned(),
                            Style::new().fg(palette.green),
                        ),
                    ]);
                    std::iter::once(first)
                        .chain(lines.map(|line| {
                            Line::styled(line.to_owned(), Style::new().fg(palette.green))
                        }))
                        .collect()
                }
                Entry::Action(text) => {
                    vec![Line::styled(text.clone(), Style::new().fg(palette.yellow))]
                }
                Entry::Command(text) => text
                    .lines()
                    .map(|line| Line::styled(format!("  {line}"), app.theme.default_text))
                    .collect(),
                Entry::Output(output) => [
                    Line::raw(""),
                    Line::styled("Git output:", Style::new().fg(palette.magenta)),
                ]
                .into_iter()
                .chain(
                    Entry::output_lines(output)
                        .into_iter()
                        .map(|line| Line::styled(line.to_owned(), app.theme.default_text)),
                )
                .collect(),
            })
            .collect();
    let offset = app.command_log.offset(usize::from(inner(area).height));
    let block = panel_block(border, area.height);
    let shown: Vec<Line> = lines.into_iter().skip(offset).collect();
    frame.render_widget(Paragraph::new(shown).block(block), area);
    draw_title(frame, area, Line::raw("Command log"), border);
}

/// A conflicted file, as lazygit's merge conflicts view shows it: its markers in red, and with
/// focus, the hunk selected to pick highlighted.
fn draw_merge(frame: &mut Frame, app: &App, merge: &MergeView, block: Block, area: Rect) {
    let inner = inner(area);
    let markers = Style::new().fg(app.theme.palette.red);
    let lines: Vec<Line> = merge
        .picker
        .lines()
        .into_iter()
        .enumerate()
        .skip(merge.offset)
        .take(usize::from(inner.height))
        .map(|(index, line)| {
            let style = if merge
                .picker
                .conflicts()
                .iter()
                .any(|conflict| conflict.is_marker(index))
            {
                markers
            } else {
                app.theme.default_text
            };
            let line = Line::styled(expand_tabs(line, app.config.gui.tab_width), style);
            scrolled(&line, merge.left, inner.width.into())
        })
        .collect();
    frame.render_widget(Paragraph::new(lines).block(block), area);
    let Some(selected) = merge.picker.selected_lines().filter(|_| app.main_focused) else {
        return;
    };
    for row in selected {
        if let Some(row) = row.checked_sub(merge.offset) {
            highlight_row(frame, inner, row, app.theme.selected_line);
        }
    }
}

/// The gutter's mark for a thread: a dot on the row it ends on, a bar on the others.
fn thread_mark(app: &App, mark: Option<Mark>) -> Line<'static> {
    let Some(Mark { is_end, state }) = mark else {
        return Line::default();
    };
    Line::styled(if is_end { "●" } else { "│" }, thread_style(app, state))
}

fn thread_style(app: &App, state: ThreadState) -> Style {
    match state {
        ThreadState::Pending => Style::new().fg(app.theme.palette.yellow),
        ThreadState::Open => Style::new().fg(app.theme.palette.blue),
        ThreadState::Resolved => app.theme.inactive_border,
    }
}

/// The consumers popup, centred over everything but the options bar: what is said about the
/// report, the consumers in columns of kind, name and place, and the selected one's detail.
fn draw_consumers(
    frame: &mut Frame,
    app: &App,
    options: &[KeyOption],
    popup: &ConsumersPopup,
    area: Rect,
) {
    let items = popup.items();
    let width = |text: &str| Line::raw(text).width();
    let column = |pick: fn(&Consumer) -> &str| {
        items
            .iter()
            .filter_map(|item| match item {
                Item::Consumer(consumer) => Some(width(pick(consumer))),
                _ => None,
            })
            .max()
            .unwrap_or(0)
    };
    let (kinds, names) = (column(|c| &c.kind), column(|c| &c.name));
    let pad =
        |text: &str, to: usize| format!("{text}{}", " ".repeat(to.saturating_sub(width(text))));
    let item_lines: Vec<Line> = items
        .iter()
        .map(|item| match item {
            Item::Consumer(consumer) => Line::raw(format!(
                "{} {} {}",
                pad(&consumer.kind, kinds),
                pad(&consumer.name, names),
                consumer.location()
            )),
            Item::Section(title) => Line::styled(title.clone(), Modifier::BOLD),
            Item::NoneFound => Line::raw("No consumers found"),
            // In the last column, so that it doesn't widen the ones the consumers are aligned in.
            Item::Depth { now, next } => Line::raw(format!(
                "{} {} Depth ≤ {}, change to ≤ {}",
                pad("", kinds),
                pad("", names),
                consumers::depth_label(*now),
                consumers::depth_label(*next)
            )),
        })
        .collect();
    let prompt: Vec<Line> = popup.prompt().into_iter().map(Line::raw).collect();
    let detail: Vec<Line> = match items.get(popup.selected) {
        Some(Item::Consumer(consumer)) if !consumer.detail.is_empty() => consumer
            .detail
            .lines()
            .map(|line| Line::styled(line.to_owned(), app.theme.options_text))
            .collect(),
        _ => Vec::new(),
    };
    let mut lines = prompt;
    if !lines.is_empty() {
        lines.push(Line::raw(""));
    }
    lines.extend(item_lines);
    if !detail.is_empty() {
        lines.push(Line::raw(""));
        lines.extend(detail);
    }

    let title = popup.title();
    let content_width = lines
        .iter()
        .map(Line::width)
        .chain([width(&title)])
        .max()
        .unwrap_or(0);
    let content_width = u16::try_from(content_width)
        .unwrap_or(u16::MAX)
        .min(area.width.saturating_sub(4));
    let height = u16::try_from(lines.len())
        .unwrap_or(u16::MAX)
        .saturating_add(2)
        .min(area.height);
    let popup_area = area.centered(
        Constraint::Length(content_width.saturating_add(4)),
        Constraint::Length(height),
    );
    PopupFrame::new(title, options, app.theme.active_border).draw(frame, popup_area);
    let selected = popup.prompt_rows() + popup.selected;
    let border = app.theme.active_border;
    draw_list(frame, &app.theme, popup_area, lines, selected, border);
}

/// The name of a recent repository, and what it has checked out.
fn recent_repository_texts(repository: &RecentRepository) -> [String; 2] {
    let name = repository.path.file_name().unwrap_or_default();
    let head = match &repository.head {
        Some(Head::Branch(branch)) => branch.clone(),
        Some(Head::Detached(hash)) => format!("HEAD detached at {hash}"),
        None => "Branch unknown".to_owned(),
    };
    // As lazygit, so that a long one leaves room for what follows.
    const MAX_WIDTH: usize = 30;
    [name.to_string_lossy().into_owned(), head].map(|text| shorten(&text, MAX_WIDTH))
}

/// The widths of the first two columns of a menu of recent repositories, whatever it is filtered
/// by, so that they stay put.
fn recent_repository_columns(menu: &Menu) -> [usize; 2] {
    let mut widths = [0; 2];
    for item in &menu.items.items {
        if let Chosen::OpenRepository(repository) = &item.then {
            for (width, text) in widths.iter_mut().zip(recent_repository_texts(repository)) {
                *width = text.width().max(*width);
            }
        }
    }
    widths
}

/// The name of a recent repository, what it has checked out, and the directory it is in.
fn recent_repository(
    app: &App,
    repository: &RecentRepository,
    widths: [usize; 2],
) -> [Span<'static>; 3] {
    let [name, head] = recent_repository_texts(repository);
    let padded = |text: String, width: usize| {
        let padding = " ".repeat(width.saturating_sub(text.width()) + 1);
        text + &padding
    };
    let directory = repository.path.parent().unwrap_or(&repository.path);
    let palette = &app.theme.palette;
    [
        Span::raw(padded(name, widths[0])),
        Span::styled(padded(head, widths[1]), Style::new().fg(palette.cyan)),
        Span::styled(
            poorgit_platform::with_tilde(directory),
            Style::new().fg(palette.magenta),
        ),
    ]
}

/// lazygit's menu: each item's key, if it has one, in cyan before its label, and the selected
/// one highlighted.
fn draw_menu(frame: &mut Frame, app: &App, options: &[KeyOption], menu: &Menu, area: Rect) {
    let key_width = menu
        .items
        .items
        .iter()
        .filter_map(|item| Some(Span::raw(item.keys.first()?.to_string()).width()))
        .max();
    let key_column = key_width.map_or(0, |width| width + 1);
    let recent_columns = recent_repository_columns(menu);
    let rows = menu.rows(area);
    let selected_row = menu_list(&rows)
        .row(menu.items.list.selected)
        .unwrap_or_default();
    let lines: Vec<Line> = rows
        .iter()
        .map(|row| {
            let line = match row {
                MenuRow::Heading(heading) => Line::from(vec![
                    Span::raw(" ".repeat(key_column)),
                    Span::styled(
                        format!("─── {heading}"),
                        Style::new()
                            .fg(app.theme.palette.green)
                            .add_modifier(Modifier::BOLD),
                    ),
                ]),
                MenuRow::Above(line) => return line.clone(),
                MenuRow::Blank => Line::default(),
                MenuRow::Item(item) => {
                    let mut spans = Vec::new();
                    if let Some(width) = key_width {
                        let key = item
                            .keys
                            .first()
                            .map(ToString::to_string)
                            .unwrap_or_default();
                        spans.push(Span::styled(
                            format!("{key:>width$} "),
                            Style::new().fg(app.theme.palette.cyan),
                        ));
                    }
                    match &item.then {
                        // As lazygit's disabled items.
                        Chosen::Refused(_) => spans.push(Span::styled(
                            item.label.clone(),
                            Style::new().add_modifier(Modifier::CROSSED_OUT),
                        )),
                        Chosen::OpenRepository(repository) => {
                            spans.extend(recent_repository(app, repository, recent_columns));
                        }
                        _ => spans.push(Span::raw(item.label.clone())),
                    }
                    Line::from(spans)
                }
            };
            scrolled(&line, menu.left, popup_text_width(area))
        })
        .collect();
    // As lazygit, a filtered menu stays as tall as it was, and the fork keeps the row its
    // filter is typed into from the start, so that the menu doesn't move once it shows.
    let filter_rows = menu.filter_rows();
    let above = rows.iter().filter(|row| matches!(row, MenuRow::Above(_)));
    let all_rows = above.count() + menu.unfiltered_rows();
    let [popup, filter_row] =
        Layout::vertical([Constraint::Fill(1), Constraint::Length(filter_rows)])
            .areas(popup_of_rows(area, all_rows + usize::from(filter_rows)));
    let border = focused_border(app, Searched::Menu);
    let len = menu.items.len();
    let selected = match len {
        0 => 0,
        _ => menu.items.list.selected + 1,
    };
    PopupFrame::new(menu.title.clone(), options, border)
        .with_place(Some(format!("{selected} of {len}")))
        .draw(frame, popup);
    draw_list(frame, &app.theme, popup, lines, selected_row, border);
    if let Some(prompt) = app.menu_filter() {
        let by_key = key_width.is_some();
        draw_menu_filter(frame, app, prompt, by_key, popup, filter_row, border);
    }
}

/// The fork's filter row, hanging off the bottom of the menu and sharing its border.
fn draw_menu_filter(
    frame: &mut Frame,
    app: &App,
    prompt: &SearchPrompt,
    by_key: bool,
    menu: Rect,
    area: Rect,
    border: Style,
) {
    let block = Block::new()
        .borders(Borders::LEFT | Borders::RIGHT | Borders::BOTTOM)
        .border_type(BorderType::Rounded)
        .border_style(border);
    frame.render_widget(Clear, area);
    let row = block.inner(area).inner(Margin::new(1, 0));
    frame.render_widget(block, area);
    let buffer = frame.buffer_mut();
    let bottom = menu.bottom().saturating_sub(1);
    for (x, junction) in [(menu.left(), "├"), (menu.right().saturating_sub(1), "┤")] {
        if let Some(cell) = buffer.cell_mut((x, bottom)) {
            cell.set_symbol(junction);
        }
    }
    // As the fork's `menuFilterPrompt`: the most it can say while leaving room to type.
    const ROOM_TO_TYPE: usize = 4;
    let label = ["Filter ('@' for keybindings): ", "Filter: "]
        .into_iter()
        .skip(usize::from(!by_key))
        .find(|label| label.width() + ROOM_TO_TYPE <= usize::from(row.width))
        .unwrap_or_default();
    let label_width = u16::try_from(label.width()).unwrap_or(u16::MAX);
    let [label_area, input] =
        Layout::horizontal([Constraint::Length(label_width), Constraint::Fill(1)]).areas(row);
    let cyan = Style::new().fg(app.theme.palette.cyan);
    frame.render_widget(Line::styled(label, cyan), label_area);
    draw_text_input(frame, &app.theme, &prompt.input, input, true);
}

/// lazygit's commit message panel: the summary, with its length and whether the hooks are
/// skipped on its border, and the description below it.
fn draw_commit_message(
    frame: &mut Frame,
    app: &App,
    options: &[KeyOption],
    popup: &CommitMessage,
    area: Rect,
) {
    const SUMMARY_HEIGHT: u16 = 3;
    const DESCRIPTION_ROWS: usize = 8;
    let [summary, description] =
        Layout::vertical([Constraint::Length(SUMMARY_HEIGHT), Constraint::Fill(1)]).areas(
            popup_of_rows(area, usize::from(SUMMARY_HEIGHT) + DESCRIPTION_ROWS),
        );
    let mut subtitle = Vec::new();
    if popup.skips_hooks(&app.config.git.skip_hook_prefix) {
        subtitle.push("(hooks disabled)".to_owned());
    }
    if app.config.gui.commit_length.show {
        subtitle.push(format!(" {} ", popup.summary.text().chars().count()));
    }
    let (summary_title, description_title) = popup.titles();
    for (input, area, title, subtitle, focused) in [
        (
            &popup.summary,
            summary,
            summary_title,
            subtitle.join("─"),
            !popup.in_description,
        ),
        (
            &popup.description,
            description,
            description_title,
            String::new(),
            popup.in_description,
        ),
    ] {
        let (border, options) = if focused {
            (app.theme.active_border, options)
        } else {
            (app.theme.inactive_border, &[][..])
        };
        PopupFrame::new(title, options, border).draw(frame, area);
        draw_subtitle(frame, area, subtitle, border);
        draw_text_input(frame, &app.theme, input, inner(area), focused);
    }
}

/// Who wrote something on GitHub.
fn author_span(author: &str, theme: &Theme) -> Span<'static> {
    let author = match author {
        // As GitHub names a deleted account.
        "" => "ghost",
        author => author,
    };
    Span::styled(
        author.to_owned(),
        Style::new().fg(theme.palette.blue).bold(),
    )
}

fn review_page_width(app: &App) -> usize {
    app.pane_area(PaneId::Main)
        .map_or(0, |area| popup_text_area(area).width.into())
}

/// The rows of the tab of the selected pull request that is shown in place of its diff.
pub fn review_page_rows(app: &App) -> Vec<TextRow> {
    let width = review_page_width(app);
    match (app.review_page(), app.reviews.list.selected()) {
        (Some(Tab::Description), Some(selected)) => description_rows(app, selected, width),
        (Some(Tab::Comments), Some(_)) => match app.reviews.items() {
            None => {
                let text = app.reviews.items_error().unwrap_or("loading...");
                wrap(text, width)
                    .into_iter()
                    .map(|row| Line::styled(row, app.theme.default_text).into())
                    .collect()
            }
            Some(items) if items.is_empty() => {
                vec![Line::styled("No comments", app.theme.inactive_border).into()]
            }
            Some(items) => {
                let rule = Line::styled("─".repeat(width), app.theme.inactive_border);
                let rule = TextRow::from(rule);
                let items = items.into_iter().map(|item| item_rows(app, item, width));
                items
                    .enumerate()
                    .flat_map(|(index, rows)| {
                        let rule = (index > 0).then(|| rule.clone());
                        rule.into_iter().chain(rows)
                    })
                    .collect()
            }
        },
        _ => Vec::new(),
    }
}

/// Where the images are that what is on screen of a pull request's description or comments has the
/// descriptions of, whether in view or not, and those shown in view.
pub fn pictures_shown(app: &App) -> (Vec<Rc<str>>, Vec<Rc<Fit>>) {
    let page = app
        .pane_area(PaneId::Main)
        .map(|area| review_page_text(app, area));
    let popup = match app.popups.shown() {
        Some(Popup::Threads(reader)) => threads_text(app, reader),
        Some(Popup::TextBox(text_box)) => {
            let (replied_to, _) = text_box_layout(app, text_box, app.body_area());
            replied_to.map(|(thread, popup)| thread_text(app, thread, usize::MAX, popup))
        }
        _ => None,
    };
    let (mut described, mut shown) = (Vec::new(), Vec::new());
    for text in page.into_iter().chain(popup) {
        let in_view = text.offset..text.offset + usize::from(text.area.height);
        for (index, row) in text.rows.into_iter().enumerate() {
            described.extend(row.images);
            shown.extend(row.picture.filter(|_| in_view.contains(&index)));
        }
    }
    // Each row of an image has it.
    shown.dedup();
    (described, shown)
}

/// Where the link leads that is at `position` in what is on screen of a pull request's
/// description or comments, if there is one.
pub fn link_at(app: &App, position: Position) -> Option<String> {
    let text = match app.popups.shown() {
        Some(Popup::Threads(reader)) => threads_text(app, reader)?,
        Some(_) => return None,
        None => review_page_text(app, app.pane_area(PaneId::Main)?),
    };
    if !text.area.contains(position) {
        return None;
    }
    let row = text.offset + usize::from(position.y - text.area.y);
    let column = position.x - text.area.x;
    text.rows
        .get(row)?
        .link_at(column.into())
        .map(str::to_owned)
}

/// The tab shown in place of a pull request's diff, in the pane at `area`.
fn review_page_text(app: &App, area: Rect) -> ScrollingText {
    let text = popup_text_area(area);
    ScrollingText::new(text, review_page_rows(app), app.reviews.offset)
}

/// Which rows of the comments tab its item `index` takes.
pub fn review_item_rows(app: &App, index: usize) -> Range<usize> {
    let width = review_page_width(app);
    let items = app.reviews.items().unwrap_or_default();
    let mut heights = items
        .into_iter()
        .map(|item| item_rows(app, item, width).len());
    // A rule stands between each two.
    let start = heights.by_ref().take(index).map(|height| height + 1).sum();
    start..start + heights.next().unwrap_or_default()
}

/// A remark under who made it, or a thread under its place and the code it is on.
fn item_rows(app: &App, item: reviews::Item, width: usize) -> Vec<TextRow> {
    let look = app.look();
    let theme = look.theme;
    let grey = theme.inactive_border;
    let thread = match item {
        reviews::Item::Thread(thread) => thread,
        reviews::Item::Remark(remark) => {
            let (did, color) = match remark.kind {
                RemarkKind::Comment => ("commented", None),
                RemarkKind::Commented => ("reviewed", None),
                RemarkKind::Approved => ("approved", Some(theme.palette.green)),
                RemarkKind::ChangesRequested => ("requested changes", Some(theme.palette.red)),
                RemarkKind::Dismissed => ("reviewed, since dismissed", None),
            };
            let heading = Line::from(vec![
                author_span(&remark.author, theme),
                Span::raw(" "),
                Span::styled(did, color.map_or(grey, |color| Style::new().fg(color))),
                Span::styled(format!(" {} ago", time_ago(remark.created)), grey),
            ]);
            let body = markdown::rows(&remark.body, width, look);
            return std::iter::once(heading.into()).chain(body).collect();
        }
    };
    let mut heading = vec![
        Span::styled("● ", thread_style(app, thread.state())),
        Span::styled(
            reviews::place_name(&thread.place),
            theme.default_text.bold(),
        ),
    ];
    for (holds, label) in [
        (thread.is_resolved, " · resolved"),
        (thread.is_outdated, " · lines changed since"),
    ] {
        heading.extend(holds.then(|| Span::styled(label, grey)));
    }
    let code = reviews::code_of(thread).into_iter().map(|line| {
        let style = match line.chars().next() {
            Some('+') => Style::new().fg(theme.palette.green),
            Some('-') => Style::new().fg(theme.palette.red),
            _ => grey,
        };
        Line::from(vec![
            Span::styled("│ ", grey),
            Span::styled(expand_tabs(line, look.tab_width), style),
        ])
    });
    std::iter::once(Line::from(heading))
        .chain(code)
        .map(TextRow::from)
        .chain(thread_rows(thread, width, look))
        .collect()
}

/// What `selected` is about: its title, who it is by and from which branch, and its description.
fn description_rows(app: &App, selected: &Reviewable, width: usize) -> Vec<TextRow> {
    let pull_request = &selected.summary;
    let title = markdown::title_rows(&pull_request.title, width, &app.theme);
    let based_on = selected.based_on.map(|number| format!(" (#{number})"));
    let stack = selected.stack.as_ref().map(|stack| {
        let text = app.theme.default_text;
        [
            Span::styled(format!("{} of {}", stack.position, stack.size), text.bold()),
            Span::styled(" in a stack into ", text),
            Span::styled(stack.base.as_str(), text.bold()),
        ]
    });
    let mut by = vec![author_span(&selected.author, &app.theme)];
    let counts = line_count_spans(app, PaneId::Main);
    if !counts.is_empty() {
        by.push(Span::styled(" · ", app.theme.inactive_border));
        by.extend(counts);
    }
    by.push(Span::styled(
        format!(
            " · {} → {}{}",
            pull_request.head_ref_name,
            selected.base_ref_name,
            based_on.unwrap_or_default(),
        ),
        app.theme.inactive_border,
    ));
    let palette = &app.theme.palette;
    let checks = pull_request.checks.map(|checks| {
        let (icon, words, color) = branches::checks_presentation(checks, palette);
        (format!("{icon} {words}"), color)
    });
    let conflicts = (selected.conflicts == Some(true)).then(|| (conflicts_label(app), palette.red));
    let auto_merge = (selected.auto_merge).then(|| ("Auto-merge".into(), palette.magenta));
    let mut status = Vec::new();
    for (label, color) in [checks, conflicts, auto_merge].into_iter().flatten() {
        if !status.is_empty() {
            status.push(Span::styled(" · ", app.theme.inactive_border));
        }
        status.push(Span::styled(label, Style::new().fg(color)));
    }
    let status = (!status.is_empty()).then(|| markdown::span_rows(&status, width));
    let mut body = markdown::rows(&selected.body, width, app.look());
    if body.is_empty() {
        body.push(Line::styled("No description", app.theme.inactive_border).into());
    }
    let history = (app.reviews.review()).map_or(&[][..], Review::history);
    if !history.is_empty() {
        let heading = format!("Commits ({})", history.len());
        body.extend([
            TextRow::default(),
            Line::styled(heading, app.theme.default_text.bold()).into(),
        ]);
        body.extend(history.iter().flat_map(|commit| {
            let spans = [
                Span::styled(short_hash(&commit.hash), Style::new().fg(palette.yellow)),
                Span::styled(format!(" {}", commit.subject), app.theme.default_text),
            ];
            markdown::span_rows(&spans, width)
        }));
    }
    title
        .into_iter()
        .chain(markdown::span_rows(&by, width))
        .chain(
            stack
                .into_iter()
                .flat_map(|stack| markdown::span_rows(&stack, width)),
        )
        .chain(status.into_iter().flatten())
        .chain([TextRow::default()])
        .chain(body)
        .collect()
}

/// Says that the selected pull request conflicts, and in which files once they are found.
fn conflicts_label(app: &App) -> String {
    const NAMED: usize = 3;
    let files = app.reviews.review().and_then(Review::conflicting_files);
    let Some(files) = files.filter(|files| !files.is_empty()) else {
        return "Conflicts".into();
    };
    let named: Vec<_> = files.iter().take(NAMED).map(ToString::to_string).collect();
    let more = match files.len() - named.len() {
        0 => String::new(),
        more => format!(" and {more} more"),
    };
    format!("Conflicts in {}{more}", named.join(", "))
}

/// The rows a thread is read in, at most `width` columns wide: each comment under who wrote it.
fn thread_rows(thread: &Thread, width: usize, look: Look) -> Vec<TextRow> {
    let theme = look.theme;
    let mut rows = Vec::new();
    for comment in &thread.comments {
        if !rows.is_empty() {
            rows.push(TextRow::default());
        }
        let mut heading = vec![
            author_span(&comment.author, theme),
            Span::styled(
                format!(" {} ago", time_ago(comment.created)),
                theme.inactive_border,
            ),
        ];
        if comment.is_pending {
            heading.push(Span::styled(
                " pending",
                Style::new().fg(theme.palette.yellow),
            ));
        }
        rows.push(Line::from(heading).into());
        rows.extend(markdown::rows(&comment.body, width, look));
    }
    rows
}

/// Where the popup to read `thread` in is drawn over `area`, and its rows.
fn thread_layout(area: Rect, thread: &Thread, look: Look) -> (Rect, Vec<TextRow>) {
    let rows = thread_rows(thread, popup_text_width(area), look);
    (popup_of_rows(area, rows.len()), rows)
}

/// How many rows of `thread` the popup over `area` shows at once, and how many it has.
pub fn thread_page_and_rows(area: Rect, thread: &Thread, look: Look) -> (usize, usize) {
    let (popup, rows) = thread_layout(area, thread, look);
    let page = popup.height.saturating_sub(2).max(1).into();
    (page, rows.len())
}

/// The runs of rows that the selection of `id` takes of its view `height` rows tall, from the
/// view's top. Only the pane with focus shows its selection, as in lazygit.
fn selected_in_view(app: &App, id: PaneId, height: usize) -> Vec<Range<usize>> {
    let pane = app.pane(id);
    let (Some(selection), Some(shown)) = (
        pane.selection
            .filter(|_| app.main_focused && app.focused_pane == id && app.review_page().is_none()),
        &pane.shown,
    ) else {
        return Vec::new();
    };
    let in_view = |row: usize| row.saturating_sub(pane.offset).min(height);
    shown
        .selected_runs(selection)
        .into_iter()
        .map(|run| shown.screen_rows(run))
        .map(|selected| in_view(selected.start)..in_view(selected.end))
        .filter(|run| !run.is_empty())
        .collect()
}

/// The rows of the screen that the selected lines of the main pane take, if any are in view.
fn selected_on_screen(app: &App) -> Option<Range<u16>> {
    let pane = inner(app.pane_area(PaneId::Main)?);
    let runs = selected_in_view(app, PaneId::Main, pane.height.into());
    let on_screen = |row: usize| Some(pane.y + u16::try_from(row).ok()?);
    Some(on_screen(runs.first()?.start)?..on_screen(runs.last()?.end)?)
}

/// `popup` moved off the selected lines, where `area` has room.
fn off_selection(app: &App, popup: Rect, area: Rect) -> Rect {
    selected_on_screen(app).map_or(popup, |rows| clear_of(popup, &rows, area))
}

/// The border of the popup `thread` is read in: for a resolved one, in the colour of its mark.
fn thread_border(app: &App, thread: &Thread) -> Style {
    if thread.is_resolved {
        app.theme.inactive_border
    } else {
        app.theme.active_border
    }
}

/// Where the popup is that `thread` is read in.
fn threads_popup(app: &App, thread: &Thread, area: Rect) -> Rect {
    let (popup, _) = thread_layout(area, thread, app.look());
    off_selection(app, popup, area)
}

/// The rows of `thread` in `popup`, from row `offset` or as near as fills it.
fn thread_text(app: &App, thread: &Thread, offset: usize, popup: Rect) -> ScrollingText {
    let area = popup_text_area(popup);
    ScrollingText::new(
        area,
        thread_rows(thread, area.width.into(), app.look()),
        offset,
    )
}

/// What is in view of the thread that `reader` shows.
fn threads_text(app: &App, reader: &ThreadReader) -> Option<ScrollingText> {
    let thread = reader.thread()?;
    let popup = threads_popup(app, thread, app.body_area());
    Some(thread_text(app, thread, reader.offset, popup))
}

/// The thread being read, and which of how many it is where there are more.
fn draw_threads(
    frame: &mut Frame,
    app: &App,
    options: &[KeyOption],
    reader: &ThreadReader,
    area: Rect,
) {
    let Some(thread) = reader.thread() else {
        return;
    };
    let popup = threads_popup(app, thread, area);
    let place = (reader.threads.len() > 1)
        .then(|| format!("{} of {}", reader.shown + 1, reader.threads.len()));
    draw_thread(frame, app, thread, reader.offset, options, place, popup);
}

/// `thread` in `popup`, under where it is, from row `offset` or as near as fills the popup, over
/// its options and its place among others.
fn draw_thread(
    frame: &mut Frame,
    app: &App,
    thread: &Thread,
    offset: usize,
    options: &[KeyOption],
    place: Option<String>,
    popup: Rect,
) {
    let mut title = reviews::place_name(&thread.place);
    if thread.is_resolved {
        title.push_str(" · resolved");
    }
    let border = thread_border(app, thread);
    let text = thread_text(app, thread, offset, popup);
    PopupFrame::new(title, options, border)
        .with_place(place)
        .draw(frame, popup);
    draw_scrollbar(frame, popup, text.rows.len(), text.offset, border);
    text.draw(frame);
}

/// Where `text_box` goes in `area`, with the thread it replies to above it, if there is one and
/// room for it.
fn text_box_layout<'a>(
    app: &App,
    text_box: &'a TextBox,
    area: Rect,
) -> (Option<(&'a Thread, Rect)>, Rect) {
    let height = 12.min(area.height);
    let replied_to = match &text_box.then {
        Written::Reply(reader) => reader.thread(),
        Written::AgentComment(_)
        | Written::ReviewComment { .. }
        | Written::Review { .. }
        | Written::Merge { .. } => None,
    };
    let replied_to = replied_to
        .map(|thread| {
            let (popup, _) = thread_layout(area, thread, app.look());
            (thread, popup.height.min(area.height - height))
        })
        // Its border and a row of it.
        .filter(|&(_, height)| height > 2);
    let above = replied_to.map_or(0, |(_, height)| height);
    let both = area.centered(
        Constraint::Length(popup_width(area)),
        Constraint::Length(above + height),
    );
    let [above, popup] = Layout::vertical([Constraint::Length(above), Constraint::Length(height)])
        .areas(off_selection(app, both, area));
    (replied_to.map(|(thread, _)| (thread, above)), popup)
}

/// A box of text to type, wrapped, over why it couldn't be sent if it was tried. A reply is under
/// the thread it is to.
fn draw_text_box(
    frame: &mut Frame,
    app: &App,
    options: &[KeyOption],
    text_box: &TextBox,
    area: Rect,
) {
    let (replied_to, popup) = text_box_layout(app, text_box, area);
    if let Some((thread, above)) = replied_to {
        // Its end, as the latest comment is most likely the one being answered.
        draw_thread(frame, app, thread, usize::MAX, &[], None, above);
    }
    PopupFrame::new(text_box.title.clone(), options, app.theme.active_border).draw(frame, popup);
    let inside = inner(popup);
    let failed = text_box.failed.as_deref().unwrap_or_default();
    let failed = wrap(failed, inside.width.into());
    let [typing, below] = Layout::vertical([
        Constraint::Min(1),
        Constraint::Length(u16::try_from(failed.len()).unwrap_or(u16::MAX)),
    ])
    .areas(inside);
    let red = Style::new().fg(app.theme.palette.red);
    let failed: Vec<Line> = failed.into_iter().map(Line::raw).collect();
    frame.render_widget(Paragraph::new(failed).style(red), below);

    draw_wrapped_input(frame, &app.theme, &text_box.input, typing);
}

/// One of the lines a renderer's row is shown on, from column `left` of it, in a pane `width`
/// wide.
fn diff_line(row: &poorgit_term::Row, line: usize, left: usize, width: usize) -> Line<'static> {
    let text = row
        .line(line)
        .map(|(text, format)| Span::styled(text, cell_style(format.style)))
        .collect();
    let mut shown = scrolled(&text, left, width);
    if let Some(style) = row.rest(line) {
        let rest = " ".repeat(width.saturating_sub(shown.width()));
        shown.push_span(Span::styled(rest, cell_style(style)));
    }
    shown
}

fn cell_style(style: CellStyle) -> Style {
    let mut result = Style::new()
        .fg(cell_color(style.fg_color))
        .bg(cell_color(style.bg_color));
    let modifiers = [
        (style.bold, Modifier::BOLD),
        (style.italic, Modifier::ITALIC),
        (style.faint, Modifier::DIM),
        (style.blink, Modifier::SLOW_BLINK),
        (style.inverse, Modifier::REVERSED),
        (style.invisible, Modifier::HIDDEN),
        (style.strikethrough, Modifier::CROSSED_OUT),
        (style.underline != Underline::None, Modifier::UNDERLINED),
    ];
    for (on, modifier) in modifiers {
        if on {
            result = result.add_modifier(modifier);
        }
    }
    result
}

fn cell_color(color: StyleColor) -> Color {
    match color {
        StyleColor::None => Color::Reset,
        StyleColor::Palette(index) => Color::Indexed(index.0),
        StyleColor::Rgb(rgb) => Color::Rgb(rgb.r, rgb.g, rgb.b),
    }
}

#[cfg(test)]
mod tests {
    use super::panels::{branch_lines, commit_lines, file_lines, stash_lines, worktree_lines};
    use super::*;
    use crate::app::tests::{empty_app, empty_snapshot, file, from_start, screen};
    use crate::app::{CommitFiles, Effect, Message, Mouse, RemoteBranches};
    use crate::keybindings::Key;
    use crate::list::{RangeStart, StashEntry};
    use crate::popup::{Confirmed, MenuItem, Purpose, merge_order};
    use crate::reviews::Loaded;
    use poorgit_config::ScreenMode;
    use poorgit_core::CommitsOf;
    use poorgit_core::{Command, CountedDiff, Event, GraphedCommits, Snapshot};
    use poorgit_core::{ReviewCommand, ReviewEvent};
    use poorgit_git::command_log::Logged;
    use poorgit_git::{CommitSubject, File, Head, LineCounts};
    use poorgit_hosting::pull_request::{
        Checks, Comment, Merge, MergeMessage, MergeMethod, MergeOffer, Place, PullRequest, Remark,
        ReviewChange, ReviewRequest, Stack, StackEntry, StackMember, State, Threads, Verdict,
        ViewedState,
    };
    use poorgit_renderer::Update;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use ratatui::layout::Position;

    #[test]
    fn highlights_the_whole_selected_row() -> Result<(), Box<dyn std::error::Error>> {
        let app = app_with_file(*b" M", 120, 40);
        let mut terminal = Terminal::new(TestBackend::new(120, 40))?;
        terminal.draw(|frame| draw(frame, &app))?;
        let row = inner(app.areas().panel(Panel::Files));
        let last_cell = &terminal.backend().buffer()[(row.right() - 1, row.y)];
        assert_eq!(Some(last_cell.bg), app.theme.selected_line.bg);
        Ok(())
    }

    #[test]
    fn says_the_files_shown_are_only_the_conflicted_ones() -> Result<(), Box<dyn std::error::Error>>
    {
        // Wide enough for the title to end before it, as gocui draws it over a longer one.
        let app = app_with_file(*b"UU", 160, 40);
        let area = app.areas().panel(Panel::Files);
        let rows = screen(&app);
        let top: String = rows[usize::from(area.y)]
            .chars()
            .skip(usize::from(area.x))
            .take(usize::from(area.width))
            .collect();
        assert!(top.ends_with("(only conflicting)─────╮"), "{top}");
        Ok(())
    }

    #[test]
    fn highlights_each_row_of_a_range() -> Result<(), Box<dyn std::error::Error>> {
        let (mut app, _) = app_with_files(3, *b" M", 120, 40);
        app.files_list.range = Some(RangeStart {
            index: 1,
            sticky: true,
        });
        let mut terminal = Terminal::new(TestBackend::new(120, 40))?;
        terminal.draw(|frame| draw(frame, &app))?;
        let rows = inner(app.areas().panel(Panel::Files));
        let background = |row| terminal.backend().buffer()[(rows.x, rows.y + row)].bg;
        let selected = app.theme.selected_line.bg;
        assert_eq!(Some(background(0)), selected);
        assert_eq!(Some(background(1)), selected);
        assert_ne!(Some(background(2)), selected);
        Ok(())
    }

    #[test]
    fn draws_the_selection_in_the_focused_pane_alone() -> Result<(), Box<dyn std::error::Error>> {
        let mut app = empty_app();
        app.theme.selected_diff_line = Style::new().bg(Color::Blue);
        let effects = app.update(Message::Core(Event::Refreshed(Ok(Box::new(
            empty_snapshot(vec![File {
                path: "a".into(),
                previous_path: None,
                short_status: *b"MM",
                conflict_marker_size: poorgit_git::MARKER_SIZE,
                is_generated: false,
                stamp: None,
            }]),
        )))));
        let diff = [
            "diff --git a/a b/a",
            "--- a/a",
            "+++ b/a",
            "@@ -1 +1 @@",
            "-one",
            "+two",
        ];
        for effect in effects {
            if let Effect::Render { pane, request, .. } = effect {
                let rows = diff.into_iter().map(poorgit_term::Row::from);
                app.update(Message::Rendered {
                    pane,
                    request,
                    update: Ok(Update {
                        from: 0,
                        rows: rows.collect(),
                        images: Vec::new(),
                        done: true,
                    }),
                });
            }
        }
        app.update(Message::Key(Key::parse("0").ok_or("a key")?));
        let mut terminal = Terminal::new(TestBackend::new(120, 40))?;
        terminal.draw(|frame| draw(frame, &app))?;
        let background = |pane, row| -> Result<_, Box<dyn std::error::Error>> {
            let inner = inner(app.pane_area(pane).ok_or("a pane")?);
            Ok(terminal.backend().buffer()[(inner.right() - 1, inner.y + row)].bg)
        };
        let selected = app.theme.selected_diff_line.bg;
        assert_eq!(Some(background(PaneId::Main, 4)?), selected, "the hunk");
        assert_eq!(Some(background(PaneId::Main, 5)?), selected);
        assert_ne!(Some(background(PaneId::Main, 3)?), selected);
        assert_ne!(
            Some(background(PaneId::Secondary, 4)?),
            selected,
            "not focused"
        );
        Ok(())
    }

    #[test]
    fn draws_the_commit_message_with_its_length_and_hooks() -> Result<(), Box<dyn std::error::Error>>
    {
        let mut app = empty_app();
        app.update(Message::Core(Event::Refreshed(Ok(Box::new(
            empty_snapshot(vec![File {
                path: "a".into(),
                previous_path: None,
                short_status: *b"M ",
                conflict_marker_size: poorgit_git::MARKER_SIZE,
                is_generated: false,
                stamp: None,
            }]),
        )))));
        app.update(Message::Key(Key::parse("w").ok_or("a key")?));
        app.update(Message::Key(Key::parse("!").ok_or("a key")?));
        let mut terminal = Terminal::new(TestBackend::new(120, 40))?;
        terminal.draw(|frame| draw(frame, &app))?;
        let buffer = terminal.backend().buffer();
        let rows: Vec<String> = (0..40)
            .map(|y| (0..120).map(|x| buffer[(x, y)].symbol()).collect())
            .collect();
        let summary = rows
            .iter()
            .position(|row| row.contains("Commit summary"))
            .ok_or(format!("no summary in\n{}", rows.join("\n")))?;
        assert!(
            rows[summary].contains("(hooks disabled)─ 4 ─────╮"),
            "{}",
            rows[summary]
        );
        assert!(rows[summary + 1].contains("WIP!"));
        assert!(rows[summary + 3].contains("Commit description"));
        let bottom = &rows[summary + 2];
        assert!(bottom.contains("─<enter> commit─╯"), "{bottom}");
        terminal.backend_mut().assert_cursor_position((
            u16::try_from(
                rows[summary + 1]
                    .chars()
                    .position(|c| c == 'W')
                    .ok_or("WIP")?,
            )? + 4,
            u16::try_from(summary + 1)?,
        ));
        Ok(())
    }

    #[test]
    fn draws_a_status_before_the_hints_and_errors_in_red() -> Result<(), Box<dyn std::error::Error>>
    {
        let mut app = empty_app();
        app.statuses.start("Pushing");
        let mut terminal = Terminal::new(TestBackend::new(120, 40))?;
        terminal.draw(|frame| draw(frame, &app))?;
        let footer = app.areas().footer;
        let buffer = terminal.backend().buffer();
        let text: String = (0..120).map(|x| buffer[(x, footer.y)].symbol()).collect();
        assert!(text.starts_with("Pushing "), "{text}");
        assert!(text[9..].starts_with(" Commit: c"), "{text}");
        assert_eq!(buffer[(0, footer.y)].fg, app.theme.palette.cyan);
        app.notice = Some("Something failed".into());
        terminal.draw(|frame| draw(frame, &app))?;
        let buffer = terminal.backend().buffer();
        assert_eq!(buffer[(10, footer.y)].symbol(), "S");
        assert_eq!(buffer[(10, footer.y)].fg, app.theme.palette.red);
        Ok(())
    }

    #[test]
    fn says_in_the_footer_what_escape_resets() {
        let mut app = app_with_file(*b" M", 200, 40);
        let shown = |app: &App| mode_status(app).map(|line| line.to_string());
        assert_eq!(shown(&app), None);
        app.operation = Some(poorgit_git::Operation::Rebase);
        assert_eq!(shown(&app).as_deref(), Some("Rebasing (Reset)"));
        app.patch = Some(poorgit_diff::CustomPatch::new("a".into(), true));
        assert_eq!(shown(&app).as_deref(), Some("Building patch (Reset)"));
    }

    #[test]
    fn names_the_keys_for_what_is_under_way_first() -> Result<(), Box<dyn std::error::Error>> {
        let mut app = app_with_file(*b" M", 200, 40);
        let palette = app.theme.palette;
        app.commits.listed.items = history(&[("a", &[])]).commits;
        app.operation = Some(poorgit_git::Operation::CherryPick);
        app.patch = Some(poorgit_diff::CustomPatch::new("a".into(), true));
        let patch = ("View custom patch options: <ctrl+p>", palette.yellow);
        let cherry_pick = ("View cherry-pick options: m", palette.yellow);
        let paste = ("Paste (cherry-pick): V", palette.cyan);
        let cases = [
            ("4", vec![patch, cherry_pick], "nothing is copied"),
            ("C", vec![patch, cherry_pick, paste], "in the commits"),
            ("0", vec![patch, cherry_pick], "pastes in the commits alone"),
        ];
        for (key, expected, why) in cases {
            app.update(Message::Key(Key::parse(key).ok_or("a key")?));
            let hints = hints(&app, 200);
            let shown: Vec<_> = hints
                .iter()
                .filter(|hint| hint.style != app.theme.options_text)
                .filter_map(|hint| Some((hint.content.as_ref(), hint.style.fg?)))
                .collect();
            assert_eq!(shown, expected, "{why}");
            assert_eq!(hints[0].content, patch.0);
        }
        Ok(())
    }

    #[test]
    fn scrolls_the_focused_list_sideways() -> Result<(), Box<dyn std::error::Error>> {
        let mut app = app_with_file(*b" M", 120, 40);
        let files = inner(app.areas().panel(Panel::Files));
        let mut press = |key: &str| -> Result<String, Box<dyn std::error::Error>> {
            app.update(Message::Key(Key::parse(key).ok_or("a key")?));
            let row: String = screen(&app)[usize::from(files.y)]
                .chars()
                .skip(files.x.into())
                .take(files.width.into())
                .collect();
            Ok(row.trim_end().to_owned())
        };
        let start = press("H")?;
        assert_ne!(start, "");
        assert_eq!(press("L")?, "", "scrolled past it");
        assert_eq!(press("0")?, "", "with the diff focused");
        press("2")?;
        assert_eq!(press("H")?, start);
        press("L")?;
        assert_eq!(press("3")?, start, "another list focused");
        Ok(())
    }

    const VERSION: &str = "dev-1a2b3c4";

    fn footer_text(width: u16, keys: &[&str]) -> Result<String, Box<dyn std::error::Error>> {
        let mut app = app_with_file(*b" M", width, 40);
        app.version = VERSION;
        for key in keys {
            app.update(Message::Key(Key::parse(key).ok_or("a key")?));
        }
        let mut terminal = Terminal::new(TestBackend::new(width, 40))?;
        terminal.draw(|frame| draw(frame, &app))?;
        let footer = app.areas().footer;
        let buffer = terminal.backend().buffer();
        Ok((0..width).map(|x| buffer[(x, footer.y)].symbol()).collect())
    }

    fn reviewable() -> Result<Reviewable, Box<dyn std::error::Error>> {
        let remote = "git@github.com:me/repo.git";
        Ok(Reviewable {
            repo: poorgit_hosting::HostedRepo::of_remote(remote, &Default::default())?,
            id: "PR_7".into(),
            summary: PullRequest {
                head_ref_name: "topic".into(),
                head_owner: "me".into(),
                number: 7,
                title: "Add feature".into(),
                state: State::Open,
                checks: Some(Checks::Success),
                url: "https://github.com/me/repo/pull/7".into(),
                provider: poorgit_hosting::Provider::GitHub,
            },
            author: "contributor".into(),
            body: "Adds <!-- a hint -->it.".into(),
            base_ref_name: "main".into(),
            based_on: None,
            stack: None,
            base: "base".into(),
            base_tip: "tip".into(),
            head: "head".into(),
            conflicts: Some(false),
            auto_merge: false,
            pending: 2,
            reviewed: None,
        })
    }

    fn app_reviewing() -> Result<App, Box<dyn std::error::Error>> {
        let mut app = app_with_file(*b" M", 120, 40);
        app.focused = Panel::Branches;
        app.branches_tab = BranchesTab::PullRequests;
        app.reviews.loaded(
            Some(Loaded {
                remote: "origin".into(),
                pull_requests: vec![reviewable()?],
            }),
            10,
        );
        Ok(app)
    }

    #[test]
    fn lists_the_open_pull_requests_once_they_are_loaded() -> Result<(), Box<dyn std::error::Error>>
    {
        let mut app = app_with_file(*b" M", 120, 40);
        app.branches_tab = BranchesTab::PullRequests;
        app.reviews.start_loading();
        let panel = |app: &App| -> Result<String, Box<dyn std::error::Error>> {
            let area = inner(app.areas().panel(Panel::Branches));
            let row = screen(app).swap_remove(area.y.into());
            let text: String = row
                .chars()
                .skip(area.x.into())
                .take(area.width.into())
                .collect();
            Ok(text.trim_end().to_owned())
        };
        assert_eq!(panel(&app)?, "loading...");
        let pull_request = reviewable()?;
        app.reviews.loaded(
            Some(Loaded {
                remote: "origin".into(),
                pull_requests: vec![pull_request],
            }),
            5,
        );
        assert_eq!(panel(&app)?, "✓ #7 Add feature contributor 2 pending");
        app.reviews.list.items[0].conflicts = Some(true);
        assert_eq!(panel(&app)?, "✓ #7 conflicts Add feature contributor");
        app.reviews.list.items[0].conflicts = Some(false);
        app.reviews.list.items[0].auto_merge = true;
        assert!(panel(&app)?.starts_with("✓ #7 auto-merge Add feature"));
        Ok(())
    }

    #[test]
    fn counts_the_lines_of_a_pull_request_in_its_description()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut app = app_reviewing()?;
        let commits = reviews::Commits {
            remote: "origin".into(),
            base: "base".into(),
            head: "head".into(),
        };
        app.update(Message::Core(Event::Review(
            ReviewEvent::ReviewCommitsFetched {
                commits,
                fetched: from_start(Vec::new()),
            },
        )));
        app.update(Message::Core(Event::LinesCounted {
            diff: CountedDiff {
                range: (Some("start".into()), "head".into()),
                ignore_whitespace: false,
                rename_threshold: 50,
                hides_generated: true,
            },
            result: Ok([("a", 1, 2), ("b", 10, 20)]
                .map(|(path, added, deleted)| (path.into(), Some(LineCounts { added, deleted })))
                .into()),
        }));
        assert_eq!(app.review_page(), Some(Tab::Description));
        let rows = screen(&app);
        assert!(!rows[0].contains("+11 -22"), "{}", rows[0]);
        assert!(
            rows[2].contains("contributor · +11 -22 · topic → main"),
            "{}",
            rows[2]
        );
        Ok(())
    }

    fn conflicting_tips() -> reviews::Commits {
        reviews::Commits {
            remote: "origin".into(),
            base: "tip".into(),
            head: "head".into(),
        }
    }

    #[test]
    fn marks_the_files_of_a_pull_request_that_conflict() -> Result<(), Box<dyn std::error::Error>> {
        let mut app = app_reviewing()?;
        app.reviews.loaded(
            Some(Loaded {
                remote: "origin".into(),
                pull_requests: vec![Reviewable {
                    conflicts: Some(true),
                    ..reviewable()?
                }],
            }),
            5,
        );
        let commits = reviews::Commits {
            base: "base".into(),
            ..conflicting_tips()
        };
        app.reviews.fetched(&commits, &from_start(Vec::new()));
        app.update(Message::Key(Key::parse("<enter>").ok_or("a key")?));
        app.update(Message::Core(Event::Review(
            ReviewEvent::ReviewFilesLoaded {
                range: (Some("start".into()), commits.head.clone()),
                files: Ok(["a/one", "b/two"].map(|path| file(b"M ", path)).to_vec()),
            },
        )));
        app.update(Message::Core(Event::Review(
            ReviewEvent::ReviewConflictsLoaded {
                tips: conflicting_tips(),
                files: Ok(["b/two".into()].into()),
            },
        )));
        let marked = |app: &App| -> Vec<String> {
            let width = app.areas().panel(Panel::Branches).width;
            let rows = screen(app).into_iter();
            rows.map(|row| row.chars().take(width.into()).collect::<String>())
                .filter(|row| row.contains(" conflicts"))
                .map(|row| row.trim_matches(['│', '▐', ' ']).to_owned())
                .collect()
        };
        assert_eq!(marked(&app), ["M two conflicts"], "not its open directory");
        for name in ["j", "j", "j", "<enter>"] {
            app.update(Message::Key(Key::parse(name).ok_or("a key")?));
        }
        assert_eq!(
            marked(&app),
            ["▶ b conflicts"],
            "which stands for it closed"
        );
        Ok(())
    }

    #[test]
    fn marks_the_files_of_a_pull_request_that_are_viewed() -> Result<(), Box<dyn std::error::Error>>
    {
        let mut app = app_reviewing()?;
        let commits = reviews::Commits {
            remote: "origin".into(),
            base: "base".into(),
            head: "head".into(),
        };
        app.reviews.fetched(&commits, &from_start(Vec::new()));
        app.update(Message::Key(Key::parse("<enter>").ok_or("a key")?));
        let panel = |app: &App| -> Result<Vec<String>, Box<dyn std::error::Error>> {
            let area = app.areas().panel(Panel::Branches);
            let rows = screen(app);
            Ok(rows[area.y.into()..]
                .iter()
                .take(7)
                .map(|row| row.chars().take(area.width.into()).collect::<String>())
                .map(|row| row.trim_matches(['│', '▐', '─', '╮', ' ']).to_owned())
                .collect())
        };
        assert_eq!(panel(&app)?[..2], ["╭─[3]─Files of #7", "loading..."]);
        app.update(Message::Core(Event::Review(
            ReviewEvent::ReviewFilesLoaded {
                range: (Some("start".into()), commits.head.clone()),
                files: Ok(["a/one", "b/two", "b/viewed"]
                    .map(|path| File {
                        is_generated: path == "b/two",
                        ..file(b"M ", path)
                    })
                    .to_vec()),
            },
        )));
        app.update(Message::Core(Event::Review(
            ReviewEvent::ViewedFilesLoaded {
                id: "PR_7".into(),
                viewed: Ok([
                    ("a/one", ViewedState::Viewed),
                    ("b/two", ViewedState::ChangedSince),
                    ("b/viewed", ViewedState::Viewed),
                ]
                .map(|(path, state)| (path.to_owned(), state))
                .into()),
            },
        )));
        assert_eq!(
            panel(&app)?,
            [
                "╭─[3]─Files of #7 · 2 of 3 viewed",
                "● ▼ /",
                "✓   ▼ a",
                "✓     M one",
                "●   ▼ b",
                "●     M two generated",
                "✓     M viewed",
            ]
        );
        Ok(())
    }

    #[test]
    fn shows_a_row_too_wide_for_its_panel_in_full_under_the_pointer()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut app = app_reviewing()?;
        let (mut long, short) = (reviewable()?, reviewable()?);
        long.summary.number = 8;
        long.summary.title = "Name a build that isn't a release by its commit".into();
        app.reviews.loaded(
            Some(Loaded {
                remote: "origin".into(),
                pull_requests: vec![long, short],
            }),
            10,
        );
        let full = "#8 Name a build that isn't a release by its commit contributor 2 pending ";
        let panel = inner(app.areas().panel(Panel::Branches));
        let shows_it = |app: &App| -> Result<bool, Box<dyn std::error::Error>> {
            Ok(screen(app)[usize::from(panel.y)].contains(full))
        };
        assert!(!shows_it(&app)?);
        assert!(app.hover(Position::new(panel.x + 3, panel.y)));
        assert!(shows_it(&app)?);
        assert!(!app.hover(Position::new(panel.x + 4, panel.y)));
        app.update(Message::Key(Key::parse("j").ok_or("a key")?));
        assert!(!shows_it(&app)?);

        let before = screen(&app);
        assert!(app.hover(Position::new(panel.x, panel.y + 1)));
        assert_eq!(screen(&app), before, "it fits its panel");
        assert!(app.hover(Position::new(panel.right() + 5, panel.y)));
        assert_eq!(app.hovered, None);
        Ok(())
    }

    #[test]
    fn joins_the_pull_requests_of_a_stack() -> Result<(), Box<dyn std::error::Error>> {
        let mut app = app_reviewing()?;
        let mut pull_requests = vec![reviewable()?; 4];
        for (position, (number, pull_request)) in (1..).zip((6..).zip(&mut pull_requests)) {
            pull_request.summary.number = number;
            pull_request.stack = (number < 9).then(|| StackEntry {
                number: 1,
                base: "main".into(),
                position,
                size: 3,
            });
        }
        pull_requests[3].based_on = Some(6);
        app.reviews.loaded(
            Some(Loaded {
                remote: "origin".into(),
                pull_requests,
            }),
            10,
        );
        let panel = inner(app.areas().panel(Panel::Branches));
        let starts = |app: &App| -> Result<Vec<String>, Box<dyn std::error::Error>> {
            Ok(screen(app)[usize::from(panel.y)..][..4]
                .iter()
                .map(|row| row.chars().skip(panel.x.into()).take(12).collect())
                .collect())
        };
        assert_eq!(
            starts(&app)?,
            [
                "┌✓ #6 Add fe",
                "│✓ #7 Add fe",
                "└✓ #8 Add fe",
                " ↳✓ #9 on #6"
            ]
        );
        for key in ["/", "A", "d", "d", "<enter>"] {
            app.update(Message::Key(Key::parse(key).ok_or("a key")?));
        }
        assert_eq!(
            starts(&app)?,
            [
                "✓ #6 Add fea",
                "✓ #7 Add fea",
                "✓ #8 Add fea",
                "✓ #9 Add fea"
            ],
            "those that they go with may be hidden"
        );
        Ok(())
    }

    /// A squash of #7 with those `below` it in its stack, under those `above`.
    fn stack_merge(below: std::ops::Range<u64>, above: std::ops::Range<u64>) -> Merge {
        let member = |number| StackMember {
            number,
            title: format!("Title {number}"),
        };
        Merge {
            method: MergeMethod::Squash,
            base: "main".into(),
            base_merged: None,
            message: None,
            stack: Some(Stack {
                below: below.map(member).collect(),
                above: above.map(member).collect(),
            }),
            when_ready: false,
        }
    }

    #[test]
    fn lists_what_merges_in_order() -> Result<(), Box<dyn std::error::Error>> {
        let order =
            |merge: &Merge, width, room| -> Result<Vec<String>, Box<dyn std::error::Error>> {
                let rows = merge_order(&reviewable()?, merge, width, room);
                Ok(rows.iter().map(ToString::to_string).collect())
            };
        let whole = [
            "1. #5 Title 5",
            "2. #6 Title 6",
            "3. #7 Add feature  ← selected",
            "",
            "Stays open: #8 Title 8",
            "            #9 Title 9",
            "",
        ];
        let merge = stack_merge(5..7, 8..10);
        assert_eq!(order(&merge, 40, 7)?, whole);
        assert_eq!(
            order(&merge, 40, 6)?,
            [&whole[..4], &["Stay open: 2 pull requests", ""]].concat()
        );
        assert_eq!(
            order(&merge, 26, 7)?[2],
            "3. #7 Add fea…  ← selected",
            "the mark stays"
        );
        assert_eq!(
            order(&stack_merge(0..0, 8..9), 40, 9)?,
            ["Stays open: #8 Title 8", ""],
            "the title names one that merges alone"
        );
        assert_eq!(
            order(&stack_merge(10..20, 0..0), 40, 5)?,
            [
                " 1. #10 Title 10",
                " 2. #11 Title 11",
                "… 8 more",
                "11. #7 Add feature  ← selected",
                ""
            ]
        );
        let rows = merge_order(&reviewable()?, &merge, 40, 7);
        let bold = rows.iter().flat_map(|row| &row.spans);
        let bold = bold.filter(|span| span.style.add_modifier.contains(Modifier::BOLD));
        assert_eq!(
            bold.map(|span| &span.content).collect::<Vec<_>>(),
            ["3. #7 Add feature"]
        );
        let alone = Merge {
            stack: None,
            ..merge
        };
        assert!(order(&alone, 40, 9)?.is_empty());
        Ok(())
    }

    #[test]
    fn shows_the_stack_that_merges_over_the_ways_to() -> Result<(), Box<dyn std::error::Error>> {
        for height in [30, 14] {
            for ways in [1, 3] {
                let mut app = app_reviewing()?;
                app.update(Message::Resize { width: 120, height });
                let merges = vec![stack_merge(10..30, 40..50); ways];
                app.update(Message::Core(Event::Review(ReviewEvent::MergesLoaded {
                    pull_request: Box::new(reviewable()?),
                    merges: Ok(MergeOffer::Ways(merges)),
                })));
                let rows = screen(&app).join("\n");
                let last = match ways {
                    1 => "Each merges by a commit of its own.",
                    _ => "1 of 3",
                };
                for expected in [
                    "Add feature  ← selected",
                    "Stay open: 10 pull requests",
                    last,
                ] {
                    assert!(rows.contains(expected), "no {expected} in\n{rows}");
                }
                assert_eq!(rows.contains("Squash and merge"), ways > 1, "{rows}");
            }
        }
        Ok(())
    }

    #[test]
    fn says_what_a_pull_request_goes_into() -> Result<(), Box<dyn std::error::Error>> {
        let entry = |base: &str, position| StackEntry {
            number: 1,
            base: base.into(),
            position,
            size: 3,
        };
        for (base, based_on, stack, expected) in [
            ("main", None, None, ["topic → main", "✓ Passing"]),
            ("fix", Some(5), None, ["topic → fix (#5)", "✓ Passing"]),
            (
                "parser",
                None,
                Some(entry("main", 2)),
                ["topic → parser", "2 of 3 in a stack into main"],
            ),
            (
                "fix",
                Some(5),
                Some(entry("fix", 1)),
                ["topic → fix (#5)", "1 of 3 in a stack into fix"],
            ),
        ] {
            let app = app_reviewing()?;
            let selected = Reviewable {
                base_ref_name: base.into(),
                based_on,
                stack,
                ..reviewable()?
            };
            let shown = |width| -> Vec<String> {
                let rows = description_rows(&app, &selected, width);
                rows.iter().map(|row| row.line.to_string()).collect()
            };
            let rows = shown(100);
            assert!(
                rows.windows(2)
                    .any(|rows| rows[0].ends_with(expected[0]) && rows[1] == expected[1]),
                "no {expected:?} in {rows:?}"
            );
            let narrow = shown(16);
            assert!(
                narrow.iter().all(|row| row.width() <= 16),
                "too wide: {narrow:?}"
            );
            assert!(narrow.join(" ").contains(expected[1]), "{narrow:?}");
        }
        Ok(())
    }

    #[test]
    fn describes_whether_a_pull_request_conflicts_and_merges_by_itself()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut app = app_reviewing()?;
        app.reviews.list.items[0].conflicts = Some(true);
        app.reviews.list.items[0].auto_merge = true;
        let shown = screen(&app);
        assert!(
            shown
                .iter()
                .any(|row| row.contains(" ✓ Passing · Conflicts · Auto-merge")),
            "{shown:#?}"
        );
        let mut conflicting = |files: &[&str]| {
            app.reviews.loaded(
                Some(Loaded {
                    remote: "origin".into(),
                    pull_requests: app.reviews.list.items.clone(),
                }),
                5,
            );
            let files = files.iter().map(|&file| file.into()).collect();
            app.reviews
                .conflicts_loaded(&conflicting_tips(), Some(files));
            screen(&app)
        };
        let shown = conflicting(&["a", "b"]);
        let expected = " ✓ Passing · Conflicts in a, b · Auto-merge";
        assert!(shown.iter().any(|row| row.contains(expected)), "{shown:#?}");
        let shown = conflicting(&["a", "b", "c", "d", "e"]);
        let expected = "Conflicts in a, b, c and 2 more";
        assert!(shown.iter().any(|row| row.contains(expected)), "{shown:#?}");
        Ok(())
    }

    #[test]
    fn lists_the_commits_of_a_pull_request_under_its_description()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut app = app_reviewing()?;
        let commits = app.reviews.review().ok_or("no review")?.commits.clone();
        let commit = |hash: &str, subject: &str| CommitSubject {
            hash: hash.into(),
            subject: subject.into(),
        };
        let history = vec![
            commit("0123456789", "Fix it"),
            commit("abcdef0123", "Add it"),
        ];
        app.reviews.fetched(&commits, &from_start(history));
        let rows = description_rows(&app, &reviewable()?, 80);
        let rows: Vec<_> = rows.iter().map(|row| row.line.to_string()).collect();
        assert!(
            rows.ends_with(
                &["", "Commits (2)", "01234567 Fix it", "abcdef01 Add it"].map(Into::into)
            ),
            "{rows:?}"
        );
        Ok(())
    }

    #[test]
    fn describes_the_pull_request_selected() -> Result<(), Box<dyn std::error::Error>> {
        let app = app_reviewing()?;
        let shown = screen(&app);
        let main = app.areas().main;
        let rows: Vec<_> = shown
            .iter()
            .take(6)
            .map(|row| row.chars().skip(main.x.into()).collect::<String>())
            .map(|row| row.trim_matches(['│', ' ']).to_owned())
            .collect();
        assert!(
            rows[0].starts_with("╭─[0]─Description - Diff - Comments · #7 · Add feature─"),
            "{rows:?}"
        );
        assert_eq!(
            rows[1..6],
            [
                "Add feature",
                "contributor · topic → main",
                "✓ Passing",
                "",
                "Adds it."
            ]
        );
        Ok(())
    }

    #[test]
    fn loads_and_draws_the_images_of_a_description() -> Result<(), Box<dyn std::error::Error>> {
        let url = "https://a.dev/cat";
        let mut app = app_reviewing()?;
        let mut pull_request = reviewable()?;
        pull_request.body = format!("A cat:\n\n![A cat]({url})");
        app.reviews.loaded(
            Some(Loaded {
                remote: "origin".into(),
                pull_requests: vec![pull_request.clone()],
            }),
            10,
        );
        let pictures = |effects: Vec<Effect>| -> Vec<Effect> {
            let of_pictures = |effect: &Effect| {
                matches!(
                    effect,
                    Effect::FitPicture(_)
                        | Effect::Core(Command::Review(ReviewCommand::LoadImage { .. }))
                )
            };
            effects.into_iter().filter(of_pictures).collect()
        };
        // Any message, as the terminal's not drawing images is what matters.
        let nothing = || Message::PopupRead(0);
        assert_eq!(pictures(app.update(nothing())), []);
        app.pictures.cell = Some((10, 20));
        assert_eq!(
            pictures(app.update(nothing())),
            [Effect::Core(Command::Review(ReviewCommand::LoadImage {
                repo: pull_request.repo.clone(),
                url: url.into(),
            }))]
        );
        assert_eq!(pictures(app.update(nothing())), []);
        assert!(screen(&app)[7].contains("[image: A cat]"));

        let effects = app.update(Message::Core(Event::Review(ReviewEvent::ImageLoaded {
            url: url.into(),
            image: Ok(crate::pictures::tests::png(100, 40)?),
        })));
        let [Effect::FitPicture(fitting)] = &pictures(effects)[..] else {
            panic!("expected the image to be fitted");
        };
        assert!(app.shown_images().is_empty());
        let image = fitting.run()?;
        app.update(Message::PictureFitted {
            fit: fitting.fit.clone(),
            image: Ok(image.clone()),
        });
        assert_eq!(app.shown_images(), [&image]);
        let mut terminal = Terminal::new(TestBackend::new(120, 40))?;
        terminal.draw(|frame| draw(frame, &app))?;
        let cells = terminal.backend().buffer().content.iter();
        let color = Color::from_u32(image.id);
        assert_eq!(cells.filter(|cell| cell.fg == color).count(), 20);

        app.reviews.show_tab(Tab::Comments);
        assert!(app.shown_images().is_empty());
        Ok(())
    }

    #[test]
    fn opens_the_links_of_a_description_and_a_thread() -> Result<(), Box<dyn std::error::Error>> {
        let mut app = app_reviewing()?;
        let mut pull_request = reviewable()?;
        pull_request.body = "See [the docs](https://a.dev)".into();
        let thread = Thread {
            id: String::new(),
            place: Place {
                path: "a.rs".into(),
                lines: None,
            },
            is_outdated: false,
            code: String::new(),
            is_resolved: false,
            comments: vec![Comment {
                id: String::new(),
                author: "somebody".into(),
                created: 0,
                body: "Read [this](https://b.dev)".into(),
                is_pending: false,
            }],
        };
        let click =
            |app: &mut App, text: &str| -> Result<Vec<Effect>, Box<dyn std::error::Error>> {
                let rows = screen(app);
                let found = rows.iter().enumerate().find_map(|(row, shown)| {
                    let before = shown.split_once(text)?.0;
                    Some((before.chars().count(), row))
                });
                let (column, row) = found.ok_or("not on screen")?;
                Ok(app.update(Message::Mouse {
                    kind: Mouse::Click,
                    column: u16::try_from(column)?,
                    row: u16::try_from(row)?,
                }))
            };
        app.reviews.loaded(
            Some(Loaded {
                remote: "origin".into(),
                pull_requests: vec![pull_request.clone()],
            }),
            10,
        );
        assert_eq!(
            click(&mut app, "the docs")?,
            [Effect::OpenLink("https://a.dev".into())]
        );
        app.popups.show(Popup::Threads(ThreadReader {
            pull_request,
            threads: vec![thread],
            shown: 0,
            offset: 0,
            before: app.pane(PaneId::Main).place(),
        }));
        assert_eq!(
            click(&mut app, "this")?,
            [Effect::OpenLink("https://b.dev".into())]
        );
        assert_eq!(click(&mut app, "Read")?, []);
        Ok(())
    }

    #[test]
    fn lists_the_comments_of_a_pull_request() -> Result<(), Box<dyn std::error::Error>> {
        let mut app = app_reviewing()?;
        app.reviews.show_tab(Tab::Comments);
        let rows = |app: &App| -> Vec<String> {
            let rows = review_page_rows(app);
            rows.iter().map(|row| row.line.to_string()).collect()
        };
        assert_eq!(rows(&app), ["loading..."]);
        let offline = || Err("gh gave no answer".to_owned());
        app.reviews.threads_loaded("PR_7", offline());
        assert_eq!(rows(&app), ["gh gave no answer"]);
        app.reviews.threads_loaded("PR_7", Ok(Threads::default()));
        assert_eq!(rows(&app), ["No comments"]);
        app.reviews.threads_loaded("PR_7", offline());
        assert_eq!(rows(&app), ["No comments"]);

        let thread = Thread {
            id: String::new(),
            place: Place {
                path: "a.rs".into(),
                lines: None,
            },
            is_outdated: true,
            code: "@@ -1 +1 @@\n-old\n+new".into(),
            is_resolved: true,
            comments: vec![Comment {
                id: String::new(),
                author: "somebody".into(),
                created: 0,
                body: "Why?".into(),
                is_pending: false,
            }],
        };
        let remark = Remark {
            author: "reviewer".into(),
            created: 0,
            body: String::new(),
            kind: RemarkKind::Approved,
        };
        let threads = Threads {
            head: "another".into(),
            threads: vec![thread],
            remarks: vec![remark],
        };
        app.reviews.threads_loaded("PR_7", Ok(threads));
        let age = time_ago(0);
        let shown = rows(&app);
        assert!(shown[1].starts_with("───"), "{shown:?}");
        assert_eq!(shown[0], format!("reviewer approved {age} ago"));
        assert_eq!(
            shown[2..],
            [
                "● a.rs · resolved · lines changed since".to_owned(),
                "│ -old".into(),
                "│ +new".into(),
                format!("somebody {age} ago"),
                "Why?".into(),
            ]
        );
        assert_eq!(
            (review_item_rows(&app, 0), review_item_rows(&app, 1)),
            (0..1, 2..7)
        );
        assert!(screen(&app)[0].contains("Diff - Comments (2) · #7"));
        Ok(())
    }

    #[test]
    fn shows_a_thread_with_who_wrote_each_comment() -> Result<(), Box<dyn std::error::Error>> {
        let comment = |author: &str, body: &str, is_pending| Comment {
            id: String::new(),
            author: author.into(),
            created: 0,
            body: body.into(),
            is_pending,
        };
        let thread = Thread {
            id: String::new(),
            place: Place {
                path: "a.rs".into(),
                lines: None,
            },
            is_outdated: false,
            code: String::new(),
            is_resolved: true,
            comments: vec![
                comment("somebody", "Why?\r\n\r\n\tcode\r\n", false),
                comment("", "Because", true),
            ],
        };
        let mut app = app_with_file(*b" M", 120, 40);
        app.popups.show(Popup::Threads(ThreadReader {
            pull_request: reviewable()?,
            threads: vec![thread.clone(), thread],
            shown: 1,
            offset: 0,
            before: app.main.place(),
        }));
        let shown: Vec<_> = screen(&app)
            .iter()
            .skip_while(|row| !row.contains("a.rs · resolved"))
            .take(9)
            .map(|row| row.chars().skip(20).take(80).collect::<String>())
            .map(|row| row.trim_matches(['│', ' ']).to_owned())
            .collect();
        let age = time_ago(0);
        assert!(shown[0].starts_with("╭─a.rs · resolved─"), "{shown:?}");
        assert_eq!(
            shown[1..8],
            [
                format!("somebody {age} ago"),
                "Why?".into(),
                String::new(),
                "code".into(),
                String::new(),
                format!("ghost {age} ago pending"),
                "Because".into(),
            ]
        );
        assert!(shown[8].ends_with("─t reply─2 of 2─╯"), "{shown:?}");

        let Some(Popup::Threads(reader)) = app.popups.close() else {
            panic!("closed");
        };
        app.popups.show(Popup::TextBox(TextBox {
            title: "Reply".into(),
            input: TextInput::new("Since", true),
            then: Written::Reply(reader),
            failed: None,
            offers_agent: true,
            for_agent: None,
        }));
        for (height, above) in [(40, 9), (18, 5), (14, 0)] {
            app.update(Message::Resize { width: 120, height });
            let shown = screen(&app);
            let row = |text| shown.iter().position(|row| row.contains(text));
            let reply = row("╭─Reply─").ok_or("no box")?;
            let thread = row("╭─a.rs · resolved─");
            assert_eq!(thread.map_or(0, |thread| reply - thread), above);
            assert!(shown[reply + 1].contains("│Since"), "{shown:?}");
            // The latest comment shows, whatever of the thread is cut.
            assert!(
                above == 0 || shown[reply - 2].contains("│ Because"),
                "{shown:?}"
            );
        }
        Ok(())
    }

    #[test]
    fn borders_a_resolved_thread_in_the_colour_of_its_mark()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut app = app_with_file(*b" M", 120, 40);
        for (is_resolved, border) in [
            (false, app.theme.active_border),
            (true, app.theme.inactive_border),
        ] {
            let thread = Thread {
                id: String::new(),
                place: Place {
                    path: "a.rs".into(),
                    lines: None,
                },
                is_outdated: false,
                code: String::new(),
                is_resolved,
                comments: Vec::new(),
            };
            app.popups.show(Popup::Threads(ThreadReader {
                pull_request: reviewable()?,
                threads: vec![thread],
                shown: 0,
                offset: 0,
                before: app.main.place(),
            }));
            let mut terminal = Terminal::new(TestBackend::new(120, 40))?;
            terminal.draw(|frame| draw(frame, &app))?;
            let corner = popup_of_rows(app.body_area(), 0).as_position();
            let corner = &terminal.backend().buffer()[corner];
            assert_eq!((corner.symbol(), Some(corner.fg)), ("╭", border.fg));
        }
        Ok(())
    }

    fn app_with_file(short_status: [u8; 2], width: u16, height: u16) -> App {
        app_with_files(1, short_status, width, height).0
    }

    /// An app showing `count` files, and what it asked for on the way.
    fn app_with_files(
        count: usize,
        short_status: [u8; 2],
        width: u16,
        height: u16,
    ) -> (App, Vec<Effect>) {
        app_with_config(crate::Config::default(), count, short_status, width, height)
    }

    fn app_with_config(
        config: crate::Config,
        count: usize,
        short_status: [u8; 2],
        width: u16,
        height: u16,
    ) -> (App, Vec<Effect>) {
        let mut app = App::new("repo".into(), config, poorgit_config::Background::Dark);
        app.update(Message::Resize { width, height });
        let effects = app.update(Message::Core(Event::Refreshed(Ok(Box::new(
            empty_snapshot(
                (0..count)
                    .map(|index| File {
                        path: format!("f{index:02}").into(),
                        previous_path: None,
                        short_status,
                        conflict_marker_size: poorgit_git::MARKER_SIZE,
                        is_generated: false,
                        stamp: None,
                    })
                    .collect(),
            ),
        )))));
        (app, effects)
    }

    /// The column of `area`'s right border, top to bottom inside its corners.
    fn right_border(rows: &[String], area: Rect) -> String {
        (area.y + 1..area.bottom() - 1)
            .filter_map(|y| {
                rows[usize::from(y)]
                    .chars()
                    .nth(usize::from(area.right() - 1))
            })
            .collect()
    }

    fn bottom_border(rows: &[String], area: Rect) -> String {
        rows[usize::from(area.bottom() - 1)]
            .chars()
            .skip(usize::from(area.x))
            .take(usize::from(area.width))
            .collect()
    }

    #[test]
    fn says_how_to_go_back_from_what_was_opened_in_a_panel()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut app = app_reviewing()?;
        let border = |app: &App| bottom_border(&screen(app), app.areas().panel(Panel::Branches));
        let press = |app: &mut App, keys: &[&str]| -> Result<(), &'static str> {
            for key in keys {
                app.update(Message::Key(Key::parse(key).ok_or("a key")?));
            }
            Ok(())
        };
        const HINT: &str = "Go back: <esc>";
        assert!(!border(&app).contains(HINT), "a list of its own");
        press(&mut app, &["<enter>"])?;
        let shown = border(&app);
        assert!(shown.starts_with("╰─Go back: <esc>──"), "{shown}");
        assert!(shown.ends_with("─0 of 0─╯"), "{shown}");

        press(&mut app, &["2"])?;
        assert!(!border(&app).contains(HINT), "without focus");
        press(&mut app, &["3", "/", "a", "<enter>"])?;
        assert!(!border(&app).contains(HINT), "it ends the filter");
        press(&mut app, &["<esc>"])?;
        assert!(border(&app).contains(HINT));

        app.update(Message::Resize {
            width: 60,
            height: 40,
        });
        assert!(!border(&app).contains(HINT), "no room beside the count");
        Ok(())
    }

    #[test]
    fn counts_a_lists_rows_on_its_bottom_border() -> Result<(), Box<dyn std::error::Error>> {
        let app = app_with_file(*b" M", 120, 40);
        let rows = screen(&app);
        let files = bottom_border(&rows, app.areas().panel(Panel::Files));
        assert!(files.ends_with("─1 of 1─╯"), "{files}");
        let stash = bottom_border(&rows, app.areas().panel(Panel::Stash));
        assert!(stash.ends_with("─0 of 0─╯"), "{stash}");
        let status = bottom_border(&rows, app.areas().panel(Panel::Status));
        assert!(!status.contains(" of "), "{status}");
        Ok(())
    }

    #[test]
    fn draws_nothing_of_the_windows_a_screen_mode_hides() -> Result<(), Box<dyn std::error::Error>>
    {
        let mut app = app_with_file(*b"MM", 120, 40);
        for mode in [ScreenMode::Half, ScreenMode::Full] {
            app.screen_mode = mode;
            let rows = screen(&app);
            let files = app.areas().panel(Panel::Files);
            let border = bottom_border(&rows, files);
            assert!(border.ends_with("─1 of 1─╯"), "{mode:?}: {border}");
            let right_edge: String = rows
                .iter()
                .skip(usize::from(files.y + 1))
                .take(usize::from(files.height.saturating_sub(2)))
                .filter_map(|row| {
                    row.chars()
                        .nth(usize::from(files.right().saturating_sub(1)))
                })
                .collect();
            assert!(
                right_edge.chars().all(|edge| edge == '│'),
                "{mode:?}: {right_edge}"
            );
        }
        Ok(())
    }

    #[test]
    fn lines_up_the_recent_repositories_and_filters_them_by_path() {
        let mut app = app_with_file(*b" M", 100, 30);
        let recent = |path: &str, head| RecentRepository {
            path: path.into(),
            head,
        };
        app.update(Message::RecentRepositoriesFound(Ok(vec![
            recent("/code/repo", Some(Head::Branch("main".into()))),
            recent(
                "/code/forks/a-longer-name",
                Some(Head::Detached("abc1234".into())),
            ),
            recent("/work/repo", None),
        ])));
        let listed = |app: &App| -> Vec<String> {
            screen(app)
                .iter()
                .filter(|row| row.contains(" /code") || row.contains(" /work"))
                .map(|row| {
                    let row = row.split('│').find(|cell| cell.contains(" /"));
                    row.unwrap_or_default().trim().to_owned()
                })
                .collect()
        };
        assert_eq!(
            listed(&app),
            [
                "repo          main                     /code",
                "a-longer-name HEAD detached at abc1234 /code/forks",
                "repo          Branch unknown           /work",
            ]
        );
        app.popups.read_all();
        app.update(Message::Paste("work/repo".into()));
        assert_eq!(
            listed(&app),
            ["repo          Branch unknown           /work"]
        );
        assert!(screen(&app).iter().any(|row| row.contains("Filter: work")));
    }

    #[test]
    fn strikes_through_a_refused_menu_item() -> Result<(), Box<dyn std::error::Error>> {
        let mut app = app_with_file(*b" M", 80, 20);
        let item = |label: &str, then| MenuItem {
            label: label.into(),
            keys: Vec::new(),
            then,
            section: None,
        };
        app.popups.show(Popup::Menu(Menu {
            title: "Pick one".into(),
            items: vec![
                item("allowed", Chosen::MergeTool),
                item("refused", Chosen::Refused("why".into())),
            ]
            .into(),
            left: 0,
            filters_as_typed: false,
        }));
        let mut terminal = Terminal::new(TestBackend::new(80, 20))?;
        terminal.draw(|frame| draw(frame, &app))?;
        let buffer = terminal.backend().buffer();
        let modifier_of = |label: &str| -> Result<Modifier, String> {
            let (x, y) = (0..20)
                .find_map(|y| {
                    let row: String = (0..80).map(|x| buffer[(x, y)].symbol()).collect();
                    let x = row.find(label)?;
                    Some((u16::try_from(row[..x].chars().count()).ok()?, y))
                })
                .ok_or(format!("no {label}"))?;
            Ok(buffer[(x, y)].modifier)
        };
        assert!(!modifier_of("allowed")?.contains(Modifier::CROSSED_OUT));
        assert!(modifier_of("refused")?.contains(Modifier::CROSSED_OUT));
        Ok(())
    }

    /// As lazygit's keybindings menu: keys right-aligned before their labels, and a heading
    /// over each section.
    #[test]
    fn heads_the_keybindings_sections_and_aligns_their_keys()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut app = app_with_file(*b" M", 100, 60);
        app.update(Message::Key(Key::parse("?").ok_or("a key")?));
        let rows = screen(&app);
        let column = |text: &str| -> Result<usize, String> {
            rows.iter()
                .find_map(|row| Some(row[..row.find(text)?].chars().count()))
                .ok_or(format!("no {text}"))
        };
        assert_eq!(column("─── Local")?, column("Stage all")?);
        assert_eq!(column("─── Global")?, column("Stage all")?);
        assert_eq!(column("q Quit")? + 2, column("Stage all")?);
        assert_eq!(column("<space> Stage")? + 8, column("Stage all")?);
        Ok(())
    }

    /// The fork's filter row, under the menu rather than in the options bar, which goes on
    /// naming the menu's keys.
    #[test]
    fn types_the_keybindings_filter_under_the_menu() -> Result<(), Box<dyn std::error::Error>> {
        let mut app = app_with_file(*b" M", 100, 60);
        for label in ["?", "q", "u", "i"] {
            app.update(Message::Key(Key::parse(label).ok_or("a key")?));
        }
        let rows = screen(&app);
        let menu_bottom = rows
            .iter()
            .position(|row| row.contains("─1 of 2─┤"))
            .ok_or("the menu's bottom border, joined to the filter row's")?;
        assert!(
            rows[..menu_bottom].iter().any(|row| row.contains("q Quit")),
            "{rows:#?}"
        );
        assert!(
            rows[menu_bottom + 1].contains("│ Filter ('@' for keybindings): qui"),
            "{rows:#?}"
        );
        assert!(rows[menu_bottom + 2].contains('╰'), "{rows:#?}");
        let footer = rows.last().ok_or("a footer")?;
        assert!(
            footer.starts_with("Execute: <enter> | Close: <esc>"),
            "{footer}"
        );
        Ok(())
    }

    #[test]
    fn counts_and_scrolls_a_long_menu() -> Result<(), Box<dyn std::error::Error>> {
        let mut app = app_with_file(*b" M", 80, 20);
        app.popups.show(Popup::Menu(Menu {
            title: "Pick one".into(),
            items: (0..30)
                .map(|index| MenuItem {
                    label: format!("item {index}"),
                    keys: Vec::new(),
                    then: Chosen::MergeTool,
                    section: None,
                })
                .collect::<Vec<_>>()
                .into(),
            left: 0,
            filters_as_typed: false,
        }));
        let rows = screen(&app);
        let top = rows
            .iter()
            .position(|row| row.contains("Pick one"))
            .ok_or("no menu")?;
        let x = rows[top].chars().position(|c| c == '╭').ok_or("a corner")?;
        let width = rows[top]
            .chars()
            .skip(x)
            .position(|c| c == '╮')
            .ok_or("a corner")?
            + 1;
        let bottom = rows
            .iter()
            .enumerate()
            .skip(top)
            .find(|(_, row)| row.chars().nth(x) == Some('╰'))
            .map(|(y, _)| y)
            .ok_or("no bottom corner")?;
        let menu = Rect::new(
            u16::try_from(x)?,
            u16::try_from(top)?,
            u16::try_from(width)?,
            u16::try_from(bottom - top + 1)?,
        );
        let title: String = rows[top].chars().skip(x).take(width).collect();
        assert!(title.starts_with("╭─Pick one──"), "{title}");
        let footer = bottom_border(&rows, menu);
        assert!(footer.ends_with("──1 of 30─╯"), "{footer}");
        let border = right_border(&rows, menu);
        assert!(border.starts_with('▐'), "{border}");
        assert!(border.ends_with('│'), "{border}");
        Ok(())
    }

    #[test]
    fn draws_a_scrollbar_on_a_list_that_overflows() -> Result<(), Box<dyn std::error::Error>> {
        let (app, _) = app_with_files(40, *b" M", 120, 40);
        let rows = screen(&app);
        let files = app.areas().panel(Panel::Files);
        let border = right_border(&rows, files);
        assert!(border.starts_with('▐'), "{border}");
        assert!(border.ends_with('│'), "{border}");
        let branches = right_border(&rows, app.areas().panel(Panel::Branches));
        assert!(!branches.contains('▐'), "{branches}");
        Ok(())
    }

    /// The unstaged and staged panes' areas, with `mode`, for a file changed on both sides.
    fn panes(
        mode: poorgit_config::MainPanelSplitMode,
        width: u16,
        height: u16,
    ) -> Result<(App, Rect, Rect), Box<dyn std::error::Error>> {
        let (mut app, _) = app_with_files(1, *b"MM", width, height);
        app.config.gui.main_panel_split_mode = mode;
        app.update(Message::Resize { width, height });
        let main = app.pane_area(PaneId::Main).ok_or("the unstaged pane")?;
        let secondary = app.pane_area(PaneId::Secondary).ok_or("the staged pane")?;
        Ok((app, main, secondary))
    }

    #[test]
    fn puts_the_panes_side_by_side_where_lazygits_flexible_split_does()
    -> Result<(), Box<dyn std::error::Error>> {
        use poorgit_config::MainPanelSplitMode::Flexible;
        // The side panels give way, to a sixth of the width and the first of the rest.
        for (width, height, side) in [(120, 30, 20), (200, 50, 34)] {
            let (app, main, secondary) = panes(Flexible, width, height)?;
            assert_eq!(main.y, secondary.y, "{width}x{height}");
            assert_eq!(main.right(), secondary.x, "{width}x{height}");
            assert!(
                main.width.abs_diff(secondary.width) <= 1,
                "{width}x{height}"
            );
            let files = app.areas().panel(Panel::Files).width;
            assert_eq!(files, side, "{width}x{height}");
        }
        let (app, main, secondary) = panes(Flexible, 199, 31)?;
        assert_eq!(main.x, secondary.x);
        assert!(main.y < secondary.y);
        assert_eq!(app.areas().panel(Panel::Files).width, 67);
        Ok(())
    }

    #[test]
    fn lays_out_windows_as_the_fork_does() -> Result<(), Box<dyn std::error::Error>> {
        // Measured from the fork, a column or row off what rounding gives.
        let app = app_with_file(*b" M", 120, 35);
        let heights = Panel::ALL.map(|panel| app.areas().panel(panel).height);
        assert_eq!(heights, [3, 10, 9, 9, 3]);
        let app = app_with_file(*b" M", 160, 45);
        assert_eq!(app.areas().panel(Panel::Files).width, 54);
        let (app, _) = app_with_files(1, *b"MM", 80, 24);
        assert_eq!(app.areas().panel(Panel::Files).width, 14);
        Ok(())
    }

    #[test]
    fn expands_the_focused_side_panel_once_set() -> Result<(), Box<dyn std::error::Error>> {
        // Measured from lazygit 0.66.3 at 120 by 35.
        let mut app = app_with_file(*b" M", 120, 35);
        app.config.gui.expand_focused_side_panel = true;
        let heights = |app: &App| Panel::ALL.map(|panel| app.areas().panel(panel).height);
        assert_eq!(heights(&app), [3, 14, 7, 7, 3]);
        app.focused = Panel::Stash;
        assert_eq!(heights(&app), [3, 7, 6, 6, 12]);
        app.focused = Panel::Status;
        assert_eq!(
            heights(&app),
            [3, 10, 9, 9, 3],
            "the status panel never grows"
        );
        app.focused = Panel::Files;
        app.config.gui.expanded_side_panel_weight = 3;
        assert_eq!(heights(&app), [3, 16, 6, 6, 3]);
        Ok(())
    }

    #[test]
    fn splits_the_panes_as_main_panel_split_mode_says() -> Result<(), Box<dyn std::error::Error>> {
        use poorgit_config::MainPanelSplitMode::{Horizontal, Vertical};
        let (_, main, secondary) = panes(Horizontal, 120, 40)?;
        assert_eq!(main.y, secondary.y);
        let (_, main, secondary) = panes(Vertical, 220, 55)?;
        assert_eq!(main.x, secondary.x);
        Ok(())
    }

    #[test]
    fn keeps_one_pane_and_the_side_panels_as_they_are() -> Result<(), Box<dyn std::error::Error>> {
        let (app, _) = app_with_files(1, *b" M", 120, 30);
        assert_eq!(app.pane_area(PaneId::Secondary), None);
        assert_eq!(app.areas().panel(Panel::Files).width, 40);
        Ok(())
    }

    #[test]
    fn renders_each_side_at_its_panes_width() -> Result<(), Box<dyn std::error::Error>> {
        let (app, effects) = app_with_files(1, *b"MM", 120, 30);
        let mut rendered = 0;
        for effect in effects {
            if let Effect::Render { pane, request, .. } = effect {
                let area = app.pane_area(pane).ok_or("a pane")?;
                assert_eq!(request.columns, inner(area).width, "{pane:?}");
                rendered += 1;
            }
        }
        assert_eq!(rendered, 2);
        Ok(())
    }

    #[test]
    fn draws_a_wrapped_line_selected_on_each_of_its_rows() -> Result<(), Box<dyn std::error::Error>>
    {
        let (mut app, effects) = app_with_files(1, *b" M", 120, 40);
        let mut terminal = poorgit_term::DiffTerminal::new(12, 4, true)?;
        terminal.write(
            b"diff --git a/a b/a\n--- a/a\n+++ b/a\n@@ -1 +1,2 @@\n one\n\
              +a \x1b[32mgreen line wrapped\x1b[m twice\n",
        )?;
        let (_, rows) = terminal.read(true)?;
        let show = |app: &mut App, effects: Vec<Effect>| {
            for effect in effects {
                if let Effect::Render { pane, request, .. } = effect {
                    app.update(Message::Rendered {
                        pane,
                        request,
                        update: Ok(Update {
                            from: 0,
                            rows: rows.clone(),
                            images: Vec::new(),
                            done: true,
                        }),
                    });
                }
            }
        };
        show(&mut app, effects);
        let effects = app.update(Message::Key(Key::parse("0").ok_or("a key")?));
        show(&mut app, effects);
        let mut terminal = Terminal::new(TestBackend::new(120, 40))?;
        terminal.draw(|frame| draw(frame, &app))?;
        let buffer = terminal.backend().buffer();
        let main = inner(app.pane_area(PaneId::Main).ok_or("the main pane")?);
        let drawn: Vec<(String, bool)> = (main.y..main.bottom())
            .map(|y| {
                let text: String = (main.x..main.right())
                    .map(|x| buffer[(x, y)].symbol())
                    .collect();
                let last = &buffer[(main.right() - 1, y)];
                let selected = Some(last.bg) == app.theme.selected_line.bg;
                (text.trim_end().to_owned(), selected)
            })
            .filter(|(text, _)| !text.is_empty())
            .collect();
        let lines: Vec<(&str, bool)> = drawn
            .iter()
            .map(|(text, selected)| (text.as_str(), *selected))
            .collect();
        assert_eq!(
            lines[lines.len() - 4..],
            [
                (" one", false),
                ("+a green", true),
                ("line wrapped", true),
                ("twice", true),
            ]
        );
        let wrapped = main.y + u16::try_from(lines.len() - 2)?;
        assert_eq!(
            buffer[(main.x, wrapped)].fg,
            Color::Indexed(2),
            "in its colour"
        );
        Ok(())
    }

    #[test]
    fn blends_the_selection_into_a_renderers_background() -> Result<(), Box<dyn std::error::Error>>
    {
        let mut terminal = poorgit_term::DiffTerminal::new(40, 4, true)?;
        terminal.write(
            b"diff --git a/a b/a\n--- a/a\n+++ b/a\n@@ -1 +1 @@\n-old\n\
              +\x1b[48;2;0;40;0mnew line\x1b[K\x1b[m\n",
        )?;
        let (_, rows) = terminal.read(true)?;
        let keeping = poorgit_config::DiffRenderer {
            kind: poorgit_config::DiffRendererKind::RawGit,
            selected_line_bg_blend: 0.try_into()?,
            ..Default::default()
        };
        for (renderers, changed) in [
            (Vec::new(), Color::Rgb(30, 52, 36)),
            (vec![keeping], Color::Rgb(0, 40, 0)),
        ] {
            let mut config = crate::Config::default();
            config.git.diff_renderers = renderers;
            let (mut app, effects) = app_with_config(config, 1, *b" M", 120, 40);
            let show = |app: &mut App, effects: Vec<Effect>| {
                for effect in effects {
                    if let Effect::Render { pane, request, .. } = effect {
                        app.update(Message::Rendered {
                            pane,
                            request,
                            update: Ok(Update {
                                from: 0,
                                rows: rows.clone(),
                                images: Vec::new(),
                                done: true,
                            }),
                        });
                    }
                }
            };
            show(&mut app, effects);
            let effects = app.update(Message::Key(Key::parse("0").ok_or("a key")?));
            show(&mut app, effects);
            let mut terminal = Terminal::new(TestBackend::new(120, 40))?;
            terminal.draw(|frame| draw(frame, &app))?;
            let buffer = terminal.backend().buffer();
            let main = inner(app.pane_area(PaneId::Main).ok_or("the main pane")?);
            let row = (main.y..main.bottom())
                .find(|&y| {
                    let text: String = (main.x..main.right())
                        .map(|x| buffer[(x, y)].symbol())
                        .collect();
                    text.contains("+new line")
                })
                .ok_or("the added line")?;
            let plus = (main.x..main.right())
                .find(|&x| buffer[(x, row)].symbol() == "+")
                .ok_or("the plus")?;
            let selected = app.theme.selected_diff_line.bg;
            assert_eq!(Some(buffer[(plus, row)].bg), selected, "{changed:?}");
            assert_eq!(buffer[(plus + 1, row)].bg, changed);
            assert_eq!(
                buffer[(plus + 4, row)].bg,
                changed,
                "a space within the text"
            );
            assert_eq!(
                Some(buffer[(main.right() - 1, row)].bg),
                selected,
                "the blanks the renderer filled after the text"
            );
        }
        Ok(())
    }

    #[test]
    fn selects_the_blanks_at_a_rows_edges_solidly() -> Result<(), String> {
        let green = Color::Rgb(0, 40, 0);
        let selection = Color::Rgb(60, 64, 72);
        let selected = |text: &str| -> Result<Vec<Color>, String> {
            let mut cells: Vec<Cell> = text
                .chars()
                .map(|symbol| {
                    let mut cell = Cell::default();
                    cell.set_symbol(&symbol.to_string()).set_bg(green);
                    cell
                })
                .collect();
            select_text_cells(
                &mut cells,
                Style::new().bg(selection),
                selection,
                SelectionBlend::try_from(0)?,
            );
            Ok(cells.iter().map(|cell| cell.bg).collect())
        };
        let [s, g] = [selection, green];
        assert_eq!(
            selected("   a b   ")?,
            [s, s, g, g, g, g, g, s, s],
            "indented and padded further than the edges"
        );
        assert_eq!(selected("ab    ")?, [g, g, g, g, s, s], "text at an edge");
        Ok(())
    }

    #[test]
    fn draws_a_diff_line_scrolled_sideways() -> Result<(), Box<dyn std::error::Error>> {
        let mut terminal = poorgit_term::DiffTerminal::new(6, 4, false)?;
        terminal.write("\x1b[41mab漢cd\x1b[42m漢e\x1b[43m\x1b[K\n".as_bytes())?;
        let (_, rows) = terminal.read(true)?;
        let shown = |left| -> Vec<(String, Option<Color>)> {
            diff_line(&rows[0], 0, left, 6)
                .iter()
                .map(|span| (span.content.to_string(), span.style.bg))
                .collect()
        };
        let [red, green, yellow] = [1, 2, 3].map(|color| Some(Color::Indexed(color)));
        let expected = [
            (0, vec![("ab漢cd", red), ("", yellow)]),
            (1, vec![("b漢cd", red), (" ", green), ("", yellow)]),
            (3, vec![(" cd", red), ("漢e", green), ("", yellow)]),
            (7, vec![(" e", green), ("    ", yellow)]),
            (20, vec![("      ", yellow)]),
        ];
        for (left, spans) in expected {
            let spans: Vec<_> = spans
                .into_iter()
                .map(|(text, color)| (text.to_owned(), color))
                .collect();
            assert_eq!(shown(left), spans, "scrolled {left}");
        }
        Ok(())
    }

    #[test]
    fn draws_a_scrollbar_on_a_diff_past_its_pane() -> Result<(), Box<dyn std::error::Error>> {
        let (mut app, effects) = app_with_files(1, *b" M", 120, 40);
        for effect in effects {
            if let Effect::Render { pane, request, .. } = effect {
                let rows = (0..100).map(|line| format!("+line {line}").as_str().into());
                app.update(Message::Rendered {
                    pane,
                    request,
                    update: Ok(Update {
                        from: 0,
                        rows: rows.collect(),
                        images: Vec::new(),
                        done: true,
                    }),
                });
            }
        }
        let rows = screen(&app);
        let main = app.pane_area(PaneId::Main).ok_or("the main pane")?;
        let border = right_border(&rows, main);
        assert!(border.starts_with('▐'), "{border}");
        assert!(border.ends_with('│'), "{border}");

        let page = usize::from(inner(main).height);
        app.main.offset = 100 - page - 1;
        let border = right_border(&screen(&app), main);
        assert!(border.ends_with('│'), "a row is left: {border}");
        for offset in [100 - page, 99] {
            app.main.offset = offset;
            let border = right_border(&screen(&app), main);
            assert!(border.ends_with('▐'), "the last row is in view: {border}");
        }
        Ok(())
    }

    #[test]
    fn titles_panels_after_a_line_with_their_jump_key() -> Result<(), Box<dyn std::error::Error>> {
        let app = app_with_file(*b" M", 120, 40);
        let rows = screen(&app);
        assert!(rows[0].starts_with("╭─[1]─Status──"), "{}", rows[0]);
        let files = app.areas().panel(Panel::Files);
        assert!(
            rows[usize::from(files.y)].starts_with("╭─[2]─Files - Worktrees - Submodules──"),
            "{}",
            rows[usize::from(files.y)]
        );
        let main = app.pane_area(PaneId::Main).ok_or("the main pane")?;
        let main_title: String = rows[usize::from(main.y)]
            .chars()
            .skip(usize::from(main.x))
            .collect();
        assert!(
            main_title.starts_with("╭─[0]─Unstaged changes──"),
            "{main_title}"
        );
        Ok(())
    }

    #[test]
    fn lays_a_conflicted_files_tabs_out_every_tab_width_columns()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut app = app_with_file(*b"UU", 120, 40);
        app.config.gui.tab_width = 2;
        app.merge = Some(MergeView::new(poorgit_git::ConflictPicker::new(
            "file".into(),
            "<<<<<<< HEAD\n\tours\n=======\na\ttheirs\n>>>>>>> b\n".into(),
            poorgit_git::MARKER_SIZE,
        )));
        let main = inner(app.pane_area(PaneId::Main).ok_or("the main pane")?);
        for (left, ours, theirs) in [(0, "  ours", "a theirs"), (3, "urs", "heirs")] {
            if let Some(merge) = &mut app.merge {
                merge.left = left;
            }
            let rows = screen(&app);
            let content = |row: u16| -> String {
                rows[usize::from(main.y + row)]
                    .chars()
                    .skip(usize::from(main.x))
                    .take(10)
                    .collect()
            };
            assert_eq!(content(1).trim_end(), ours);
            assert_eq!(content(3).trim_end(), theirs);
        }
        Ok(())
    }

    #[test]
    fn shows_nerd_font_icons_once_a_version_is_set() {
        let (mut app, _) = app_with_files(1, *b" M", 120, 40);
        app.update(Message::Core(Event::Refreshed(Ok(Box::new(Snapshot {
            remotes: vec![poorgit_git::Remote {
                name: "origin".into(),
                url: "git@github.com:a/b.git".into(),
                branches: vec![poorgit_git::RemoteBranch {
                    name: "main".into(),
                    hash: "c0".into(),
                    timestamp: 0,
                }],
            }],
            stash: vec![poorgit_git::ReflogEntry {
                hash: "s0".into(),
                timestamp: 0,
                message: "On main: wip".into(),
                amends: None,
            }],
            tags: vec![poorgit_git::Tag {
                name: "v1".into(),
                hash: "c0".into(),
                message: "first".into(),
            }],
            worktrees: vec![poorgit_git::Worktree {
                name: "repo".into(),
                path: "/repo".into(),
                branch: Some("main".into()),
                rebasing_or_bisecting: false,
                head: "c0".into(),
                main: true,
                current: true,
                missing: false,
            }],
            ..empty_snapshot(vec![File {
                path: "src/main.rs".into(),
                previous_path: None,
                short_status: *b" M",
                conflict_marker_size: poorgit_git::MARKER_SIZE,
                is_generated: false,
                stamp: None,
            }])
        })))));
        let text = |lines: Vec<Line<'static>>| -> Vec<String> {
            lines.iter().map(ToString::to_string).collect()
        };
        let panels = |app: &App| {
            [
                text(file_lines(app, 5)),
                text(stash_lines(app, 5)),
                text(worktree_lines(app, 5)),
            ]
            .concat()
        };
        let before = panels(&app);
        app.config.gui.nerd_fonts_version = Some(poorgit_config::NerdFontsVersion::V3);
        let with_icons: Vec<String> = [
            ("▼ ", "\u{f07b} "),
            ("  M ", "\u{e68b} "),
            (" ", "\u{f01c} "),
            ("  * ", "\u{f0339} "),
        ]
        .iter()
        .zip(&before)
        .map(|((prefix, icon), line)| {
            let at = line.find(prefix).map_or(0, |at| at + prefix.len());
            format!("{}{icon}{}", &line[..at], &line[at..])
        })
        .collect();
        assert_eq!(panels(&app), with_icons, "before the names");
        app.branches_tab = BranchesTab::Tags;
        assert_eq!(text(branch_lines(&app, 5)), ["\u{f02b} v1 first"]);
        app.branches_tab = BranchesTab::Remotes;
        assert_eq!(text(branch_lines(&app, 5)), ["\u{e709} origin 1 branches"]);
        app.remote_branches = app.remotes.selected().map(RemoteBranches::of);
        assert!(
            text(branch_lines(&app, 5))[0].ends_with(" \u{f062c} main"),
            "{:?}",
            text(branch_lines(&app, 5))
        );
        app.config.gui.show_file_icons = false;
        assert_eq!(text(file_lines(&app, 5)), before[..2]);
    }

    fn history(commits: &[(&str, &[&str])]) -> GraphedCommits {
        let commits: Vec<_> = commits
            .iter()
            .map(|&(hash, parents)| poorgit_git::Commit {
                hash: hash.into(),
                parents: parents.iter().map(|&parent| parent.into()).collect(),
                author_name: String::new(),
                author_email: String::new(),
                timestamp: 0,
                subject: String::new(),
                tags: Vec::new(),
                status: poorgit_git::CommitStatus::Pushed,
                action: None,
                off_head: false,
                renamed_paths: Vec::new(),
            })
            .collect();
        commits.into()
    }

    const MERGE: &[(&str, &[&str])] =
        &[("m", &["a", "b"]), ("b", &["r"]), ("a", &["r"]), ("r", &[])];

    #[test]
    fn draws_the_graph_of_the_commits_last_read() {
        let (mut app, _) = app_with_files(0, *b" M", 120, 40);
        let refresh = |app: &mut App, commits, commit_limit| {
            app.update(Message::Core(Event::Refreshed(Ok(Box::new(Snapshot {
                commits,
                commit_limit,
                ..empty_snapshot(Vec::new())
            })))));
        };
        let drawn = |app: &mut App, offset| -> Vec<String> {
            app.commits.listed.list.offset = offset;
            commit_lines(app, Panel::Commits, 3)
                .iter()
                .map(|line| line.to_string().trim_end().to_owned())
                .collect()
        };
        refresh(&mut app, history(MERGE), Some(300));
        assert_eq!(drawn(&mut app, 1), ["b │ ○", "a ○ │", "r ○─╯"]);

        let new_commit = [&[("n", &["m"] as &[&str])], MERGE].concat();
        refresh(&mut app, history(&new_commit), Some(300));
        assert_eq!(
            drawn(&mut app, 1),
            ["m ◎─╮", "b │ ○", "a ○ │"],
            "a new commit"
        );

        let mut rebasing = history(MERGE).commits;
        rebasing.insert(
            0,
            poorgit_git::Commit {
                action: Some(poorgit_git::TodoAction {
                    command: poorgit_git::TodoCommand::Pick,
                    flag: String::new(),
                }),
                ..rebasing[0].clone()
            },
        );
        refresh(&mut app, rebasing.into(), Some(300));
        assert_eq!(
            drawn(&mut app, 0),
            ["m pick", "m      ◎─╮", "b      │ ○"],
            "a todo above"
        );

        let older = [MERGE, &[("z", &[] as &[&str])]].concat();
        refresh(&mut app, history(&older), None);
        assert_eq!(drawn(&mut app, 2), ["a ○ │", "r ○─╯", "z ○"], "all of them");

        refresh(&mut app, history(&[("x", &["y"]), ("y", &[])]), Some(300));
        assert_eq!(
            drawn(&mut app, 2),
            ["a ○ │", "r ○─╯", "z ○"],
            "a limited refresh landing late is ignored, with its graph"
        );
    }

    #[test]
    fn draws_the_graph_of_a_branchs_commits_read_again() -> Result<(), Box<dyn std::error::Error>> {
        let (mut app, _) = app_with_files(0, *b" M", 120, 40);
        let rows = |app: &App| -> Result<Vec<String>, Box<dyn std::error::Error>> {
            let area = inner(app.areas().panel(Panel::Branches));
            Ok(screen(app)[usize::from(area.y)..][..4]
                .iter()
                .map(|row| {
                    row.chars()
                        .skip(usize::from(area.x))
                        .take(7)
                        .collect::<String>()
                        .trim_end()
                        .to_owned()
                })
                .collect())
        };
        let load = |app: &mut App, reload, commits| {
            app.update(Message::Core(Event::BranchCommitsLoaded {
                limit: None,
                of: CommitsOf::new("refs/heads/topic"),
                reload,
                result: Ok(commits),
            }));
        };
        load(&mut app, false, history(&MERGE[1..]));
        assert_eq!(rows(&app)?[..3], ["b ○", "a │ ○", "r ○─╯"]);
        load(&mut app, true, history(MERGE));
        assert_eq!(rows(&app)?, ["m ◎─╮", "b │ ○", "a ○ │", "r ○─╯"]);
        Ok(())
    }

    #[test]
    fn draws_the_sides_of_a_divergence_under_headings() -> Result<(), Box<dyn std::error::Error>> {
        let (mut app, _) = app_with_files(0, *b" M", 120, 40);
        let rows =
            |app: &mut App, remote, local| -> Result<Vec<String>, Box<dyn std::error::Error>> {
                app.update(Message::Core(Event::BranchCommitsLoaded {
                    limit: None,
                    of: CommitsOf {
                        reference: "refs/heads/topic".into(),
                        diverged_from: Some("refs/remotes/origin/topic".into()),
                        filter: None,
                    },
                    reload: false,
                    result: Ok(GraphedCommits::diverged(history(remote), history(local))),
                }));
                let area = app.areas().panel(Panel::Branches);
                Ok(screen(app)[usize::from(area.y)..][..6]
                    .iter()
                    .map(|row| {
                        let row: String = row.chars().take(usize::from(area.width)).collect();
                        row.trim_matches(['│', ' ', '─', '╭', '╮']).to_owned()
                    })
                    .collect())
            };
        assert_eq!(
            rows(&mut app, &[("b", &["a"]), ("a", &["r"])], &[("l", &["r"])])?[..6],
            [
                "[3]─Commits (topic <-> origin/topic)",
                "Remote",
                "↓ b ○",
                "↓ a ○",
                "Local",
                "↑ l ○",
            ]
        );
        assert_eq!(
            rows(&mut app, &[], &[("l", &["r"])])?[1..4],
            ["Remote", "Local", "↑ l ○"]
        );
        Ok(())
    }

    #[test]
    fn marks_the_branches_of_the_stack_in_a_branchs_commits()
    -> Result<(), Box<dyn std::error::Error>> {
        let (mut app, _) = app_with_files(0, *b" M", 120, 40);
        app.branches.items = [("topic", "c"), ("below", "b")]
            .map(|(name, hash)| poorgit_git::Branch {
                name: name.into(),
                hash: hash.into(),
                head: false,
                detached: false,
                timestamp: 0,
                upstream: None,
            })
            .into();
        app.update(Message::Core(Event::BranchCommitsLoaded {
            limit: None,
            of: CommitsOf::new("refs/heads/topic"),
            reload: false,
            result: Ok(history(&[("c", &["b"]), ("b", &["a"]), ("a", &[])])),
        }));
        let area = inner(app.areas().panel(Panel::Branches));
        let rows: Vec<String> = screen(&app)[usize::from(area.y)..][..3]
            .iter()
            .map(|row| row.chars().skip(usize::from(area.x)).take(5).collect())
            .collect();
        assert_eq!(rows, ["c ○  ", "b ○ *", "a ○  "]);
        Ok(())
    }

    #[test]
    fn draws_the_stacks_branches_and_where_dragged_commits_go() {
        let commit = |index: usize| poorgit_git::Commit {
            hash: format!("c{index}"),
            parents: vec![format!("c{}", index + 1)],
            author_name: "Author Name".into(),
            author_email: String::new(),
            timestamp: 0,
            subject: format!("subject {index}"),
            tags: Vec::new(),
            status: poorgit_git::CommitStatus::Pushed,
            action: None,
            off_head: false,
            renamed_paths: Vec::new(),
        };
        let branch = |name: &str, hash: &str, head: bool| poorgit_git::Branch {
            name: name.into(),
            hash: hash.into(),
            head,
            detached: false,
            timestamp: 0,
            upstream: None,
        };
        let (mut app, _) = app_with_files(0, *b" M", 120, 40);
        app.update(Message::Core(Event::Refreshed(Ok(Box::new(Snapshot {
            head: Head::Branch("topic".into()),
            commits: (0..4).map(commit).collect::<Vec<_>>().into(),
            branches: vec![branch("topic", "c0", true), branch("lower", "c2", false)],
            updates_refs: true,
            ..empty_snapshot(Vec::new())
        })))));
        app.update(Message::Key(Key::parse("4").expect("a key")));
        let inner = inner(app.areas().panel(Panel::Commits));
        for (kind, row) in [(Mouse::Click, 0), (Mouse::Drag, 2)] {
            app.update(Message::Mouse {
                kind,
                column: inner.x + 1,
                row: inner.y + row,
            });
        }
        let text: Vec<String> = commit_lines(&app, Panel::Commits, 10)
            .iter()
            .map(ToString::to_string)
            .collect();
        assert_eq!(
            text,
            [
                "c0 AN ○ subject 0",
                "c1 AN ○ subject 1",
                "──────── lower",
                "      ━━━━━━ drop here ━━━━━━",
                "c2 AN ○ * subject 2",
                "c3 AN ○ subject 3",
            ]
        );
    }

    #[test]
    fn says_when_the_diff_ignores_whitespace() -> Result<(), Box<dyn std::error::Error>> {
        let mut app = app_with_file(*b" M", 120, 40);
        let main = app.pane_area(PaneId::Main).ok_or("the main pane")?;
        let title_row = |app: &App| -> Result<String, Box<dyn std::error::Error>> {
            Ok(screen(app)[usize::from(main.y)]
                .chars()
                .skip(usize::from(main.x))
                .collect())
        };
        assert!(!title_row(&app)?.contains("(ignoring whitespace)"));
        app.config.git.ignore_whitespace_in_diff_view = true;
        let title = title_row(&app)?;
        assert!(title.ends_with("(ignoring whitespace)─────╮"), "{title}");
        Ok(())
    }

    #[test]
    fn titles_popups_after_a_line_as_gocui_does() -> Result<(), Box<dyn std::error::Error>> {
        let mut app = app_with_file(*b" M", 120, 40);
        let top_row = |app: &App, title: &str| -> Result<String, Box<dyn std::error::Error>> {
            let rows = screen(app);
            let row = rows
                .into_iter()
                .find(|row| row.contains(title))
                .ok_or_else(|| format!("no {title}"))?;
            let start = row.rfind('╭').ok_or("a corner")?;
            Ok(row[start..]
                .chars()
                .take_while(|&c| c != '╮')
                .chain(['╮'])
                .collect())
        };
        app.popups.show(Popup::Alert {
            title: "Error".into(),
            message: "it broke".into(),
            offset: 0,
        });
        assert!(top_row(&app, "Error")?.starts_with("╭─Error──"));
        app.popups.show(Popup::Credential {
            credential: Credential::Username,
            input: crate::text_input::TextInput::new("", false),
        });
        assert!(top_row(&app, "Username")?.starts_with("╭─Username──"));
        app.popups.show(Popup::CommitMessage(CommitMessage::new(
            "fix",
            "",
            Purpose::Commit { skip_hooks: false },
        )));
        let summary = top_row(&app, "Commit summary")?;
        assert!(summary.starts_with("╭─Commit summary──"), "{summary}");
        assert!(
            summary.ends_with("─ 3 ─────╮"),
            "the length, as gocui's subtitle: {summary}"
        );
        let description = top_row(&app, "Commit description")?;
        assert!(
            description.starts_with("╭─Commit description──"),
            "{description}"
        );
        Ok(())
    }

    #[test]
    fn names_the_keys_that_answer_a_confirmation_on_its_border()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut app = app_with_file(*b" M", 120, 40);
        let bottom_row = |app: &App| -> Result<String, Box<dyn std::error::Error>> {
            let rows = screen(app);
            let text = rows.iter().position(|row| row.contains("Are you sure?"));
            Ok(rows[text.ok_or("no question")? + 1].clone())
        };
        app.popups.show(Popup::Confirm {
            title: "Amend".into(),
            prompt: "Are you sure?".into(),
            offset: 0,
            then: Confirmed::DeleteTag("v1".into()),
        });
        let bottom = bottom_row(&app)?;
        assert!(
            bottom.contains("─<esc> cancel─<enter> delete─╯"),
            "{bottom}"
        );
        app.config.keybinding.universal.confirm = Keybinding(vec![Key::parse("y").ok_or("a key")?]);
        let bottom = bottom_row(&app)?;
        assert!(bottom.contains("─<esc> cancel─y delete─"), "{bottom}");
        Ok(())
    }

    #[test]
    fn names_the_key_that_edits_the_message_of_a_merge() -> Result<(), Box<dyn std::error::Error>> {
        let mut app = app_with_file(*b" M", 120, 40);
        let message = MergeMessage {
            headline: "Add parser (#7)".into(),
            body: "It parses".into(),
        };
        for (message, options) in [
            (Some(message), "─<esc> cancel─e edit message─<enter> merge─"),
            (None, "─<esc> cancel─<enter> merge─"),
        ] {
            let request = ReviewRequest {
                pull_request: reviewable()?,
                change: ReviewChange::Merge(Merge {
                    method: MergeMethod::Squash,
                    base: "main".into(),
                    base_merged: None,
                    message,
                    stack: None,
                    when_ready: false,
                }),
            };
            app.popups.show(Popup::confirm(
                "Title",
                "Prompt",
                Confirmed::SendReview(Box::new(request)),
            ));
            let shown = screen(&app);
            assert!(shown.iter().any(|row| row.contains(options)), "{shown:?}");
        }
        Ok(())
    }

    #[test]
    fn names_what_sending_a_text_box_does_on_its_border() -> Result<(), Box<dyn std::error::Error>>
    {
        let mut app = app_with_file(*b" M", 120, 40);
        let merge = |when_ready| -> Result<Written, Box<dyn std::error::Error>> {
            Ok(Written::Merge {
                pull_request: reviewable()?,
                merge: Merge {
                    method: MergeMethod::Squash,
                    base: "main".into(),
                    base_merged: None,
                    message: None,
                    stack: None,
                    when_ready,
                },
            })
        };
        let review = Written::Review {
            pull_request: reviewable()?,
            verdict: Verdict::Approve,
        };
        for (then, does) in [
            (merge(false)?, "merge"),
            (merge(true)?, "merge when ready"),
            (review, "submit review"),
        ] {
            app.popups.show(Popup::TextBox(TextBox {
                title: "Title".into(),
                input: TextInput::new("", true),
                then,
                failed: None,
                offers_agent: false,
                for_agent: None,
            }));
            let shown = screen(&app);
            let hint = format!("<ctrl+s> {does}─");
            assert!(shown.iter().any(|row| row.contains(&hint)), "{shown:?}");
        }
        Ok(())
    }

    #[test]
    fn names_what_a_message_is_for_in_the_options_bar() {
        let mut app = app_with_file(*b" M", 120, 40);
        for (purpose, does) in [
            (Purpose::Commit { skip_hooks: false }, "Commit"),
            (Purpose::Tag { at: None }, "Create tag"),
            (Purpose::Reword { hash: "c0".into() }, "Reword"),
        ] {
            app.popups
                .show(Popup::CommitMessage(CommitMessage::new("", "", purpose)));
            let shown = screen(&app);
            let hint = format!("{does}: <enter> | Toggle focus: <tab> | Open menu: <ctrl+o> | ");
            let footer = shown.last().map(String::as_str).unwrap_or_default();
            assert!(footer.starts_with(&hint), "{footer}");
            let on_border = |app: &App, key: &str| {
                let hint = format!("──{key} {}─╯", does.to_lowercase());
                screen(app).iter().any(|row| row.contains(&hint))
            };
            assert!(on_border(&app, "<enter>"), "{shown:?}");
            app.update(Message::Key(Key::parse("<tab>").expect("a key")));
            let in_description = app.config.keybinding.universal.confirm_in_editor.all();
            assert!(on_border(&app, &in_description), "the other field's key");
            assert!(!on_border(&app, "<enter>"), "only on the focused field");
        }
    }

    #[test]
    fn shows_the_command_log_under_the_diff_panes() -> Result<(), Box<dyn std::error::Error>> {
        let mut app = app_with_file(*b" M", 120, 40);
        app.update(Message::CommandLogged(Logged::Command(
            "git commit -m fix".into(),
        )));
        app.update(Message::CommandLogged(Logged::Output(
            "lint: 1/2\rlint: 2/2\n".into(),
        )));
        let extras = app.areas().extras.ok_or("the command log")?;
        assert_eq!(extras.height, 10, "gui.commandLogSize and its border");
        assert_eq!(extras.bottom(), app.areas().footer.y, "at the bottom");
        assert_eq!(app.areas().main.bottom(), extras.y, "under the diff panes");
        let rows = screen(&app);
        let row = |y: u16| -> String {
            rows[usize::from(y)]
                .chars()
                .skip(usize::from(extras.x))
                .collect()
        };
        assert!(
            row(extras.y).starts_with("╭─Command log──"),
            "{}",
            row(extras.y)
        );
        assert!(
            row(extras.y + 1).starts_with("│You can hide/focus this panel by pressing '@'"),
            "{}",
            row(extras.y + 1)
        );
        assert!(
            row(extras.y + 3).starts_with("│  git commit -m fix"),
            "{}",
            row(extras.y + 3)
        );
        assert!(row(extras.y + 4).starts_with("│ "), "{}", row(extras.y + 4));
        assert!(
            row(extras.y + 5).starts_with("│Git output:"),
            "{}",
            row(extras.y + 5)
        );
        assert!(
            row(extras.y + 6).starts_with("│lint: 2/2 "),
            "as last written: {}",
            row(extras.y + 6)
        );
        Ok(())
    }

    #[test]
    fn titles_a_reflog_entrys_files_as_commit_files() -> Result<(), Box<dyn std::error::Error>> {
        let mut app = app_with_file(*b" M", 120, 40);
        app.commits_tab = CommitsTab::Reflog;
        app.commit_files = Some(CommitFiles {
            panel: Panel::Commits,
            hash: "r0".into(),
            parent: None,
            can_rebase: false,
            compared: false,
            branch: None,
            becomes: None,
            files: poorgit_filetree::FileTree::new(Default::default()),
            versions: Default::default(),
            list: ListState::default(),
        });
        let rows = screen(&app);
        let commits = usize::from(app.areas().panel(Panel::Commits).y);
        assert!(
            rows[commits].starts_with("╭─[4]─Commit files──"),
            "{}",
            rows[commits]
        );
        let files = &mut app.commit_files.as_mut().ok_or("no files")?.files;
        files.set_layout(poorgit_filetree::Layout::Ordered);
        files.set_order(vec!["a".into()]);
        let rows = screen(&app);
        assert!(
            rows[commits].starts_with("╭─[4]─Commit files by dependency──"),
            "{}",
            rows[commits]
        );
        Ok(())
    }

    #[test]
    fn titles_the_files_tab_by_their_order() {
        let mut app = app_with_file(*b" M", 120, 40);
        app.files.lay_out(poorgit_filetree::Layout::Ordered);
        let title = |app: &App| screen(app)[usize::from(app.areas().panel(Panel::Files).y)].clone();
        assert!(title(&app).starts_with("╭─[2]─Files - "), "{}", title(&app));
        app.files.tree.set_order(vec!["a".into()]);
        assert!(
            title(&app).starts_with("╭─[2]─Files by dependency"),
            "{}",
            title(&app)
        );
    }

    #[test]
    fn leaves_out_the_jump_keys_without_show_panel_jumps() -> Result<(), Box<dyn std::error::Error>>
    {
        let mut app = app_with_file(*b" M", 120, 40);
        app.config.gui.show_panel_jumps = false;
        let rows = screen(&app);
        assert!(rows[0].starts_with("╭─Status──"), "{}", rows[0]);
        assert!(rows[0].contains("╭─Unstaged changes──"), "{}", rows[0]);
        Ok(())
    }

    #[test]
    fn numbers_the_staged_pane_when_it_is_the_only_one() -> Result<(), Box<dyn std::error::Error>> {
        let app = app_with_file(*b"M ", 120, 40);
        let rows = screen(&app);
        let pane = app
            .pane_area(PaneId::Secondary)
            .filter(|_| !app.shows(PaneId::Main))
            .ok_or("the staged pane alone")?;
        let title: String = rows[usize::from(pane.y)]
            .chars()
            .skip(usize::from(pane.x))
            .collect();
        assert!(title.starts_with("╭─[0]─Staged changes──"), "{title}");
        Ok(())
    }

    #[test]
    fn cuts_a_long_title_short_of_the_corner() -> Result<(), Box<dyn std::error::Error>> {
        let app = app_with_file(*b" M", 60, 20);
        let rows = screen(&app);
        let files = app.areas().panel(Panel::Files);
        let title: String = rows[usize::from(files.y)]
            .chars()
            .skip(usize::from(files.x))
            .take(usize::from(files.width))
            .collect();
        assert!(title.starts_with("╭─[2]─Files - "), "{title}");
        assert!(title.ends_with("─╮"), "{title}");
        assert!(!title.ends_with("──╮"), "cut, not ended early: {title}");
        Ok(())
    }

    #[test]
    fn scrolls_a_panels_tabs_to_the_one_shown() -> Result<(), Box<dyn std::error::Error>> {
        use BranchesTab::{Local, PullRequests, Tags};
        for (height, tab, expected) in [
            (40, Local, "╭─[3]─Local branches - Remotes - Tags ─╮"),
            (40, Tags, "╭─[3]─Local branches - Remotes - Tags ─╮"),
            (40, PullRequests, "╭─[3]─… Remotes - Tags - Pull requests─╮"),
            // So low, the panel is a line, whose end the count takes.
            (20, Local, "╶─[3]─Local branches - Remotes -0 of 0─╴"),
            (20, Tags, "╶─[3]─…ranches - Remotes - Tags─0 of 0─╴"),
        ] {
            let mut app = app_with_file(*b" M", 120, height);
            app.branches_tab = tab;
            let area = app.areas().panel(Panel::Branches);
            let row = &screen(&app)[usize::from(area.y)];
            let title: String = row.chars().take(area.width.into()).collect();
            assert_eq!(title, expected);
        }
        Ok(())
    }

    #[test]
    fn keeps_the_start_of_a_tab_too_wide_for_its_panel() {
        let spans = ["One", " - ", "Remote branches (origin)", " - ", "Three"];
        let scrolled = scrolled_to_tab(spans.map(Span::raw).into(), 2, 10);
        assert_eq!(Line::from(scrolled).to_string(), "…Remote br");
    }

    #[test]
    fn shows_the_focused_panels_hints_first() -> Result<(), Box<dyn std::error::Error>> {
        let text = footer_text(200, &["3", "]"])?;
        assert!(
            text.starts_with("New remote: n | Keybindings: ? "),
            "{text}"
        );
        assert!(!text.contains("Commit: c"), "{text}");
        Ok(())
    }

    #[test]
    fn shows_the_search_prompt_after_what_is_under_way() -> Result<(), Box<dyn std::error::Error>> {
        assert!(footer_text(60, &["/", "f"])?.starts_with("Filter: f "));
        let text = footer_text(60, &["/", "f", "<enter>"])?;
        assert!(
            text.starts_with("Filter: matches for 'f' <esc>: Exit filter mode "),
            "{text}"
        );

        let mut app = app_with_file(*b" M", 60, 40);
        app.statuses.start("Pulling");
        app.update(Message::Key(Key::parse("/").ok_or("a key")?));
        let text = screen(&app).join("\n");
        let footer = text.lines().last().unwrap_or_default();
        assert!(
            footer.starts_with("Pulling ") && footer.contains(" Filter: "),
            "{footer}"
        );
        Ok(())
    }

    #[test]
    fn names_the_stash_keys_while_there_are_entries() -> Result<(), Box<dyn std::error::Error>> {
        let mut app = app_with_file(*b" M", 200, 40);
        app.update(Message::Key(Key::parse("5").ok_or("a key")?));
        let footer = |app: &App| -> Result<String, Box<dyn std::error::Error>> {
            Ok(screen(app).pop().ok_or("a footer")?)
        };
        let text = footer(&app)?;
        assert!(text.starts_with("Keybindings: ? "), "{text}");

        app.stash.items.push(StashEntry(poorgit_git::ReflogEntry {
            hash: "hash".into(),
            timestamp: 0,
            message: "On main: entry".into(),
            amends: None,
        }));
        let text = footer(&app)?;
        assert!(
            text.starts_with("Apply: <space> | Pop: g | Drop: d | Keybindings: ? "),
            "{text}"
        );

        let keys = &mut app.config.keybinding;
        keys.stash.pop_stash = Keybinding(Key::parse("P").into_iter().collect());
        keys.universal.remove = Keybinding(Vec::new());
        let text = footer(&app)?;
        assert!(
            text.starts_with("Apply: <space> | Pop: P | Keybindings: ? "),
            "{text}"
        );
        Ok(())
    }

    #[test]
    fn cuts_the_hints_after_the_last_that_fits_and_shows_the_version()
    -> Result<(), Box<dyn std::error::Error>> {
        let width = 57 + u16::try_from(VERSION.len())?;
        let text = footer_text(width, &[])?;
        assert!(
            text.starts_with("Stage: <space> | Commit: c | Edit: e | Stash: s | … "),
            "{text}"
        );
        assert!(text.ends_with(&format!(" {VERSION}")), "{text}");
        Ok(())
    }

    #[test]
    fn draws_a_one_row_panel_as_a_line_with_its_title_and_count()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut app = App::new(
            "repo".into(),
            crate::Config::default(),
            poorgit_config::Background::Dark,
        );
        app.update(Message::Resize {
            width: 60,
            height: 20,
        });
        let mut terminal = Terminal::new(TestBackend::new(60, 20))?;
        terminal.draw(|frame| draw(frame, &app))?;
        let area = app.areas().panel(Panel::Branches);
        assert_eq!(area.height, 1);
        let buffer = terminal.backend().buffer();
        let row: String = (area.x..area.right())
            .map(|x| buffer[(x, area.y)].symbol())
            .collect();
        assert!(row.starts_with("╶─[3]─Local"), "{row}");
        assert!(
            row.ends_with(" 0 of 0─╴"),
            "the count, over the title: {row}"
        );
        Ok(())
    }

    #[test]
    fn draws_the_consumers_in_columns() -> Result<(), Box<dyn std::error::Error>> {
        let mut app = empty_app();
        let report = serde_json::from_str(
            r#"{"entity": {"name": "early", "breadcrumb": ["file1", "Outer", "early"]},
                "complete": false, "incompleteReasons": [{"detail": "1 name used as a value"}],
                "dependents": [{"name": "onAdd", "file": "src/checkout.ts", "line": 48, "depth": 1}],
                "tests": [{"name": "adds", "breadcrumb": ["src/cart.spec.ts", "cart", "adds"],
                           "file": "src/cart.spec.ts", "line": 14}],
                "possibleCallers": [{"name": "register", "file": "src/events.ts", "line": 30,
                                     "sites": [{"kind": "value_ref", "line": 33}]}]}"#,
        )?;
        app.update(Message::Core(Event::ConsumersFound {
            request: crate::consumers::ConsumersRequest {
                renderer: 0,
                entity: "e".into(),
                path: "file1".into(),
                depth: 1,
            },
            report: Ok(report),
        }));
        let rows = screen(&app);
        let row = |text: &str| -> Result<&String, String> {
            rows.iter()
                .find(|row| row.contains(text))
                .ok_or(format!("no row with {text} in\n{}", rows.join("\n")))
        };
        assert!(row("Consumers of Outer › early depth ≤ 1")?.contains('╭'));
        let column = |row: &str, text: &str| row.find(text).map(|byte| row[..byte].chars().count());
        let on_add = row("onAdd")?;
        let adds = row("cart › adds")?;
        assert_eq!(
            column(on_add, "src/checkout.ts:48"),
            column(adds, "src/cart.spec.ts:14"),
            "places line up"
        );
        assert!(on_add.contains("d1 "));
        row("INCOMPLETE · 1 possible callers (1 name used as a value)")?;
        row("value_ref at line 33").expect_err("only the selected consumer's detail");
        row("Depth ≤ 1, change to ≤ 2")?;
        assert!(row("Open: <enter> | Change depth: d | Close: <esc>").is_ok());
        Ok(())
    }
}
