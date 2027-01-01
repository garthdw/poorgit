use std::ops::Range;
use std::rc::Rc;

use crate::keybindings::{KeyOption, Keybinding};
use crate::theme::{self, Theme};
use poorgit_config::SelectionBlend;
use poorgit_core::{Review, wording};
use poorgit_filetree::{FileTree, StatusFilter};
use poorgit_git::{Credential, Head, RecentRepository, short_hash};
use poorgit_hosting::pull_request::{RemarkKind, Reviewable, Thread, ThreadState};
use poorgit_renderer::Consumer;
use poorgit_term::{Color as CellColor, Style as CellStyle, Underline};
use ratatui::Frame;
use ratatui::buffer::Cell;
use ratatui::layout::{Constraint, Layout, Margin, Position, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Borders, Clear, Paragraph};
use unicode_width::UnicodeWidthStr;

use crate::app::{App, CommitRow, Mode, View, first_row_shown, options_titles};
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
use crate::panels::{BranchesTab, CommitsTab, FilesTab, Focus};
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
    let Some((panel, row)) = app
        .panels
        .hovered()
        .filter(|_| app.popups.shown().is_none())
    else {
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
    let is_focused = app.panels.focused() == panel;
    let lines = panel_lines(app, panel, area);
    let filter =
        (app.panels.files().tree.status_filter()).filter(|_| app.view(panel) == View::Files);
    let list = PanelList {
        border: panel_border(app, panel),
        subtitle: filter.map(|filter| match filter {
            StatusFilter::Staged => "(only staged)",
            StatusFilter::Unstaged => "(only unstaged)",
            StatusFilter::Tracked => "(only tracked)",
            StatusFilter::Untracked => "(only untracked)",
            StatusFilter::Conflicted => "(only conflicting)",
        }),
        left: if is_focused {
            app.panels.side_left()
        } else {
            0
        },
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
        None if app.popups.menu_filter().is_some() => footer.extend(hints(app, hints_width)),
        None if app.popups.prompt().is_some() => {}
        None => footer.extend(search_status(app).unwrap_or_else(|| hints(app, hints_width))),
    }
    let footer = Line::from(footer);
    if let Some(prompt) = app
        .popups
        .prompt()
        .filter(|_| app.popups.menu_filter().is_none())
    {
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
    let in_commits = app.panels.focus() == Focus::SidePanel && app.focused_view() == View::Commits;
    let pastes = in_commits && !app.copied.shown().is_empty();
    [
        app.patch.is_some().then_some((
            "View custom patch options",
            &keys.universal.create_patch_options_menu,
            palette.yellow,
        )),
        app.operation().map(|operation| {
            let (_, view) = options_titles(operation);
            (
                view,
                &keys.universal.create_rebase_options_menu,
                palette.yellow,
            )
        }),
        (in_commits && app.repository.bisect().is_some()).then_some((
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
    if app.panels.focused() == panel && !app.main_focused() {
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
            merge.picker().lines().len(),
            merge.offset(),
            border,
        );
        return;
    }
    if app.review_page().is_some() {
        let rows = review_page_rows(app).len();
        draw_scrollbar(frame, area, rows, app.reviews.offset(), border);
        return;
    }
    let pane = app.pane(id);
    let rows = pane.shown().map_or(0, |shown| shown.height());
    // The thumb is at the end once the last row is in view, though a diff scrolls on until that
    // row is at the top, which lazygit's thumb allows for.
    draw_scrollbar(frame, area, rows, pane.offset(), border);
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
    app.diffs.line_counts(pane).map_or_else(Vec::new, |counts| {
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
    let untabbed = match (app.view(panel), app.panels.branch_commits()) {
        (View::CommitFiles, _) => {
            let by = by_dependency(app.panels.commit_files().map(|shown| &shown.files));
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
                format!("Files{}", by_dependency(Some(&app.panels.files().tree))),
                app.panels.files_tab() == FilesTab::Files,
            ),
            (
                "Worktrees".into(),
                app.panels.files_tab() == FilesTab::Worktrees,
            ),
            (
                "Submodules".into(),
                app.panels.files_tab() == FilesTab::Submodules,
            ),
        ],
        (None, Panel::Branches) => {
            let mut tabs = vec![
                (
                    "Local branches".into(),
                    app.panels.branches_tab() == BranchesTab::Local,
                ),
                (
                    app.panels.remote_branches().map_or_else(
                        || "Remotes".into(),
                        |open| format!("Remote branches ({})", open.remote),
                    ),
                    app.panels.branches_tab() == BranchesTab::Remotes,
                ),
                (
                    "Tags".into(),
                    app.panels.branches_tab() == BranchesTab::Tags,
                ),
            ];
            if app.capabilities.reviews {
                tabs.push((
                    "Pull requests".into(),
                    app.panels.branches_tab() == BranchesTab::PullRequests,
                ));
            }
            tabs
        }
        (None, Panel::Commits) => vec![
            (
                match app.view(Panel::Branches) {
                    View::ReviewFiles => format!(
                        "Commits (#{}{})",
                        review_number(app),
                        app.reviews.since_label()
                    ),
                    _ => "Commits".into(),
                },
                app.panels.commits_tab() == CommitsTab::Commits,
            ),
            (
                "Reflog".into(),
                app.panels.commits_tab() == CommitsTab::Reflog,
            ),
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

/// The number of the pull request selected to review.
fn review_number(app: &App) -> u64 {
    (app.reviews.list().selected()).map_or(0, |review| review.summary.number)
}

/// The number of the pull request whose files are open, and how many of them the user has viewed.
fn review_files_title(app: &App) -> String {
    let number = review_number(app);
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
        (Mode::Filtering, _) => (app.filter_status()?, Style::new().fg(palette.red)),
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
    if app.focused_pane() == Some(id) {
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
        if app.review_page() == Some(Tab::Comments) && app.main_focused() {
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
    let lines: Vec<Line> = match pane.shown() {
        Some(_) => (0..height)
            .map_while(|screen_row| pane.line_at(screen_row, height))
            .map(|(row, line)| diff_line(row, line, pane.left(), width))
            .collect(),
        None if pane.is_loading() => vec![Line::styled("loading...", app.theme.default_text)],
        None => Vec::new(),
    };
    frame.render_widget(block, area);
    if let Some(text) = app.diff_area(id) {
        frame.render_widget(Paragraph::new(lines), text);
    }
    if let Some(marks) = marks {
        let marks: Vec<Line> = (0..height)
            .map_while(|screen_row| pane.row_at(screen_row, height))
            .map(|row| {
                // A pinned heading is above the rows that have marks.
                let mark = row.checked_sub(visible.start);
                mark.and_then(|row| marks.get(row)).cloned()
            })
            .map(Option::unwrap_or_default)
            .collect();
        let gutter = Rect {
            width: GUTTER_WIDTH,
            ..inner(area)
        };
        frame.render_widget(Paragraph::new(marks), gutter.intersection(inner(area)));
    }
    let blend = pane
        .shown()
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
            let (Some(index), Some((row, line))) =
                (pane.row_at(y, height), pane.line_at(y, height))
            else {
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
            highlight_matches(frame, app.theme.palette, area, pane.left(), text, marks);
        }
    }
}

/// lazygit's command log: its header in cyan, the tip in green after a yellow `Random tip:`,
/// each command indented, as lazygit's `LogCommand` writes them, and what one printed after a
/// magenta `Git output:`, as lazygit's `getCmdWriter` does, from the row scrolled to.
fn draw_command_log(frame: &mut Frame, app: &App, area: Rect) {
    let border = if app.panels.focus() == Focus::CommandLog {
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
        .picker()
        .lines()
        .into_iter()
        .enumerate()
        .skip(merge.offset())
        .take(usize::from(inner.height))
        .map(|(index, line)| {
            let style = if merge
                .picker()
                .conflicts()
                .iter()
                .any(|conflict| conflict.is_marker(index))
            {
                markers
            } else {
                app.theme.default_text
            };
            let line = Line::styled(expand_tabs(line, app.config.gui.tab_width), style);
            scrolled(&line, merge.left(), inner.width.into())
        })
        .collect();
    frame.render_widget(Paragraph::new(lines).block(block), area);
    let Some(selected) = merge
        .picker()
        .selected_lines()
        .filter(|_| app.main_focused())
    else {
        return;
    };
    for row in selected {
        if let Some(row) = row.checked_sub(merge.offset()) {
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
    if let Some(prompt) = app.popups.menu_filter() {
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
    match (app.review_page(), app.reviews.list().selected()) {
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
    ScrollingText::new(text, review_page_rows(app), app.reviews.offset())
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
        pane.selection()
            .filter(|_| app.focused_pane() == Some(id) && app.review_page().is_none()),
        pane.shown(),
    ) else {
        return Vec::new();
    };
    let in_view = |row: usize| row.saturating_sub(pane.offset()).min(height);
    let pinned = pane.pinned_heading(height);
    shown
        .selected_runs(selection)
        .into_iter()
        .map(|run| {
            let selected = shown.screen_rows(run.clone());
            let (start, end) = (in_view(selected.start), in_view(selected.end));
            // The view's first row is the heading's, rather than that of the row under it.
            match pinned {
                Some(heading) if run.contains(&heading) => start..end.max(1),
                Some(_) => start.max(1)..end,
                None => start..end,
            }
        })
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

fn cell_color(color: CellColor) -> Color {
    match color {
        CellColor::Default => Color::Reset,
        CellColor::Palette(index) => Color::Indexed(index),
        CellColor::Rgb { r, g, b } => Color::Rgb(r, g, b),
    }
}

#[cfg(test)]
mod tests;
