use poorgit_core::AgentEvent;
use pretty_assertions::assert_eq;

use super::*;
use std::collections::BTreeMap;

use poorgit_agents::{Delivery, Place};
use poorgit_config::MainPanelSplitMode;
use poorgit_core::{CommitOp, CountedDiff, Event, PaneFile, RebaseOp, Snapshot};
use poorgit_diff::{ChangeLine, FileInPatch};
use poorgit_git::{DiscardLoss, LineCounts, TodoCommand};
use poorgit_term::Row;

use crate::Config;
use crate::app::tests::{
    EARLY, FILE1_DIFF, HUNK, TWO_ADDITIONS_AND_A_CHANGE, UNIT, UNVIEWED, added_prose, app_with,
    app_with_branches, app_with_commits, app_with_renderers, app_with_review_files, branch,
    commit_effect, commit_files_app, commit_popup, commits_panel, configured_app, confirm_title,
    consumers_app, consumers_popup, consumers_title, diff_app, diff_renderer, diff_request, edit,
    empty_app, empty_snapshot, entity_app, entity_app_showing, entity_rows, file, find_consumers,
    focused_on, forty_hunks, into_commit_file, key, log_render, menu_labels, mouse, pane_of,
    patch_status, pending_request, plain_rows, read, refresh, render_into, render_request,
    rendered, rendered_both_sides, renders, review_commits, row_text, rows, selected,
    selected_review_path, shown_status, side_of, snapshot, text_box, text_row, text_rows,
    type_text, wrapped_rows,
};
use crate::app::{Action, DiffAction, Message, Mouse};
use crate::popup::CommitMessage;

fn shown_text(app: &App) -> Option<String> {
    let main = app.diffs.main().shown()?;
    Some(main.diff.rows().first()?.text.clone())
}

#[test]
fn shows_a_rendering_once_it_fills_the_view() {
    let (mut app, effects) = app_with(vec![file(b" M", "a")]);
    let request = render_request(&effects);
    let page = app.page(PaneId::Main);
    rendered(&mut app, &request, 0, rows(page - 1, "a"), false);
    assert!(
        app.diffs.main().shown().is_none(),
        "too little to show without flashing"
    );
    rendered(&mut app, &request, page - 1, rows(1, "a"), false);
    assert_eq!(shown_text(&app), Some("a".into()));
    rendered(&mut app, &request, page, rows(3, "a"), true);
    assert_eq!(
        app.diffs.main().shown().map(|main| main.diff.rows().len()),
        Some(page + 3)
    );
}

#[test]
fn keeps_its_place_when_the_same_diff_renders_again() {
    let (mut app, effects) = app_with(vec![file(b" M", "a"), file(b" M", "b")]);
    let request = render_request(&effects);
    rendered(&mut app, &request, 0, rows(200, "old"), true);
    key(&mut app, "J");
    let offset = app.diffs.main().offset();
    assert!(offset > 0);
    let effects = app.update(Message::Core(Event::Refreshed(Ok(Box::new(
        empty_snapshot(vec![file(b" M", "a"), file(b" M", "b")]),
    )))));
    let again = render_request(&effects);
    app.update(Message::RenderSlow {
        pane: pane_of(&again),
        request: again.clone(),
    });
    assert_eq!(
        shown_text(&app),
        Some("old".into()),
        "no loading message for the same diff"
    );
    rendered(&mut app, &again, 0, rows(200, "new"), true);
    assert_eq!(
        (shown_text(&app), app.diffs.main().offset()),
        (Some("new".into()), offset)
    );
}

#[test]
fn says_it_is_loading_a_slow_new_diff() {
    let (mut app, effects) = app_with(vec![file(b" M", "a"), file(b" M", "b")]);
    rendered(&mut app, &render_request(&effects), 0, rows(200, "a"), true);
    key(&mut app, "J");
    let effects = key(&mut app, "j");
    let request = render_request(&effects);
    assert_eq!(
        shown_text(&app),
        Some("a".into()),
        "a stays until b is ready"
    );
    app.update(Message::RenderSlow {
        pane: pane_of(&request),
        request: request.clone(),
    });
    assert!(app.diffs.main().is_loading() && app.diffs.main().shown().is_none());
    rendered(&mut app, &request, 0, rows(200, "b"), true);
    assert!(!app.diffs.main().is_loading());
    assert_eq!(
        (shown_text(&app), app.diffs.main().offset()),
        (Some("b".into()), 0)
    );
}

/// A renderer saying in records what each row shows, below `banner` rows of its own.
fn record_rows(diff: &[(String, String)], banner: usize) -> Vec<Row> {
    let banner = (0..banner).map(|_| text_row("rendered for you", Vec::new()));
    banner
        .chain(
            diff.iter().map(|(text, payload)| {
                text_row(text, osc1717e::parse(payload).into_iter().collect())
            }),
        )
        .collect()
}

fn speaking_renderers() -> App {
    app_with_renderers(
        vec![
            diff_renderer("plain", DiffRendererKind::StdinFilter, "cat"),
            diff_renderer("banner", DiffRendererKind::StdinFilter, "cat"),
        ],
        "",
        &[true, true],
    )
}

#[test]
fn keeps_the_line_on_its_screen_row_when_switching_renderers() {
    let mut app = speaking_renderers();
    let diff = forty_hunks(&[]);
    let shown = pending_request(&app);
    rendered(&mut app, &shown, 0, plain_rows(&diff, 0), true);
    app.diffs.main_mut().set_offset(100);
    let middle = 100 + app.page(PaneId::Main) / 2;
    let line = row_text(&app, middle);

    let banner = render_request(&key(&mut app, "|"));
    rendered(&mut app, &banner, 0, plain_rows(&diff, 3), true);
    // The banner pushed the whole diff three rows down, and the view came along.
    assert_eq!(app.diffs.main().offset(), 103);
    assert_eq!(row_text(&app, middle + 3), line);

    let plain = render_request(&key(&mut app, "|"));
    rendered(&mut app, &plain, 0, plain_rows(&diff, 0), true);
    assert_eq!(app.diffs.main().offset(), 100);
}

#[test]
fn keeps_the_offset_when_the_rendering_cant_be_read() {
    let mut app = speaking_renderers();
    let diff = forty_hunks(&[]);
    let shown = pending_request(&app);
    rendered(&mut app, &shown, 0, plain_rows(&diff, 0), true);
    app.diffs.main_mut().set_offset(100);
    let mangled: Vec<(String, String)> = diff
        .iter()
        .map(|(text, record)| (format!("| {text}"), record.clone()))
        .collect();
    let opaque = render_request(&key(&mut app, "|"));
    rendered(&mut app, &opaque, 0, plain_rows(&mangled, 0), true);
    // Nothing in it can be matched with what was on screen, but the offset is still nearer
    // than the top.
    assert_eq!(app.diffs.main().offset(), 100);
}

#[test]
fn stays_on_the_line_when_rows_above_it_go() {
    let (mut app, effects) = app_with(vec![file(b" M", "file1")]);
    let diff = forty_hunks(&[]);
    rendered(
        &mut app,
        &render_request(&effects),
        0,
        plain_rows(&diff, 0),
        true,
    );
    app.diffs.main_mut().set_offset(100);
    let middle = 100 + app.page(PaneId::Main) / 2;
    let line = row_text(&app, middle);
    // The first hunk was staged elsewhere.
    let again = refresh(&mut app);
    rendered(&mut app, &again, 0, plain_rows(&forty_hunks(&[0]), 0), true);
    assert_eq!(app.diffs.main().offset(), 91);
    assert_eq!(row_text(&app, middle - 9), line);
}

#[test]
fn lands_on_the_nearest_line_left_when_its_own_goes() {
    let (mut app, effects) = app_with(vec![file(b" M", "file1")]);
    let diff = forty_hunks(&[]);
    rendered(
        &mut app,
        &render_request(&effects),
        0,
        plain_rows(&diff, 0),
        true,
    );
    // The middle row is hunk 10's deletion, on rows 94 to 102.
    let offset = 98 - app.page(PaneId::Main) / 2;
    app.diffs.main_mut().set_offset(offset);
    assert_eq!(row_text(&app, 98).as_deref(), Some("-line105"));
    let again = refresh(&mut app);
    rendered(
        &mut app,
        &again,
        0,
        plain_rows(&forty_hunks(&[10]), 0),
        true,
    );
    // Hunk 11's header, 5 rows below, is as near as hunk 9's last row, 5 above, and below
    // wins the tie. It moved up to where hunk 10 began, and is kept on its screen row.
    assert_eq!(app.diffs.main().offset(), offset - 9);
    assert_eq!(row_text(&app, 94).as_deref(), Some("@@ -112,7 +112,7 @@"));
}

/// Switches from a renderer stating its rows to one putting `banner` rows above them, at
/// offset 100, giving the re-render's request, the rows it was asked for, and its rows.
fn switch_to_banner(banner: usize) -> (App, DiffRequest, usize, Vec<Row>) {
    let mut app = speaking_renderers();
    let diff = forty_hunks(&[]);
    let shown = pending_request(&app);
    rendered(&mut app, &shown, 0, record_rows(&diff, 0), true);
    app.diffs.main_mut().set_offset(100);
    let effects = key(&mut app, "|");
    let Some(Effect::Render {
        request,
        rows_wanted,
        ..
    }) = effects
        .iter()
        .find(|effect| matches!(effect, Effect::Render { .. }))
    else {
        panic!("expected a render, got {effects:?}");
    };
    let (request, rows_wanted) = (request.clone(), *rows_wanted);
    assert_eq!(rows_wanted, 100 + 2 * app.page(PaneId::Main));
    (app, request, rows_wanted, record_rows(&diff, banner))
}

#[test]
fn reads_on_until_the_line_arrives() {
    let page = speaking_renderers().page(PaneId::Main);
    // The line in the middle of the view is pushed past the rows asked for.
    let (mut app, banner, wanted, rows) = switch_to_banner(2 * page);
    assert_eq!(
        read(&mut app, &banner, &rows, 0, wanted),
        [Effect::ReadRender {
            pane: PaneId::Main,
            rows: 2 * wanted
        }]
    );
    assert_eq!(
        app.diffs.main().offset(),
        100,
        "still showing the previous rendering"
    );
    assert!(app.diffs.main().pending_request().is_some());
    assert_eq!(read(&mut app, &banner, &rows, wanted, 2 * wanted), []);
    assert!(
        app.diffs.main().pending_request().is_none(),
        "shown before the render is done"
    );
    assert_eq!(app.diffs.main().offset(), 100 + 2 * page);
}

#[test]
fn reads_on_until_a_screenful_below_the_line_arrives() {
    let page = speaking_renderers().page(PaneId::Main);
    let (mut app, banner, wanted, rows) = switch_to_banner(page);
    let line = 100 + page / 2 + page;
    assert!(line < wanted && wanted < line + page);
    assert_eq!(
        read(&mut app, &banner, &rows, 0, wanted),
        [Effect::ReadRender {
            pane: PaneId::Main,
            rows: line + page
        }]
    );
    assert!(app.diffs.main().pending_request().is_some());
    let effects = read(&mut app, &banner, &rows, wanted, line + page);
    assert!(
        app.diffs.main().pending_request().is_none(),
        "shown before the render is done"
    );
    assert_eq!(app.diffs.main().offset(), 100 + page);
    // And reads on ahead of the view, as scrolling there would.
    assert_eq!(
        effects,
        [Effect::ReadRender {
            pane: PaneId::Main,
            rows: 100 + 4 * page
        }]
    );
}

#[test]
fn shows_the_staged_side_below_the_unstaged_one() {
    let (app, effects) = app_with(vec![file(b"MM", "a")]);
    assert_eq!(
        side_of(&render_into(&effects, PaneId::Main)),
        DiffSide::Unstaged
    );
    assert_eq!(
        side_of(&render_into(&effects, PaneId::Secondary)),
        DiffSide::Staged
    );
    let (Some(main), Some(secondary)) = (
        app.pane_area(PaneId::Main),
        app.pane_area(PaneId::Secondary),
    ) else {
        panic!("both panes are shown");
    };
    assert_eq!(main.bottom(), secondary.y);
    assert_eq!(secondary.bottom(), app.areas().main.bottom());
}

#[test]
fn shows_a_staged_only_file_in_the_staged_pane_alone() {
    let (app, effects) = app_with(vec![file(b"M ", "a")]);
    assert_eq!(renders(&effects), [diff_request("a", DiffSide::Staged)]);
    render_into(&effects, PaneId::Secondary);
    assert_eq!(app.pane_area(PaneId::Main), None);
    assert_eq!(app.pane_area(PaneId::Secondary), Some(app.areas().main));
}

#[test]
fn scrolls_the_staged_pane_shown_alone_from_the_files() {
    let (mut app, effects) = app_with(vec![file(b"M ", "a")]);
    let staged = render_into(&effects, PaneId::Secondary);
    rendered(&mut app, &staged, 0, rows(200, "staged"), true);
    key(&mut app, "<pgdown>");
    assert_eq!(
        (
            app.diffs.main().offset(),
            app.pane(PaneId::Secondary).offset()
        ),
        (0, 2)
    );
}

#[test]
fn fits_the_staged_pane_to_its_content() {
    let (mut app, effects) = app_with(vec![file(b"MM", "a")]);
    let section = app.areas().main;
    let half = section.height / 2;
    let staged = render_into(&effects, PaneId::Secondary);
    let height = |app: &App| app.pane_area(PaneId::Secondary).map(|area| area.height);
    assert_eq!(height(&app), Some(half), "nothing shown yet");
    rendered(&mut app, &staged, 0, rows(3, "staged"), false);
    assert_eq!(height(&app), Some(half), "more may come");
    rendered(&mut app, &staged, 3, Vec::new(), true);
    assert_eq!(height(&app), Some(5), "3 rows and the frame");
    let again = render_into(
        &snapshot(&mut app, vec![file(b"MM", "a")]),
        PaneId::Secondary,
    );
    assert_eq!(height(&app), Some(5), "kept while it renders again");
    rendered(&mut app, &again, 0, rows(200, "staged"), true);
    assert_eq!(height(&app), Some(half), "too much to fit in half");
}

/// The heights of the unstaged and staged panes.
fn pane_heights(app: &App) -> (Option<u16>, Option<u16>) {
    let height = |pane| app.pane_area(pane).map(|area| area.height);
    (height(PaneId::Main), height(PaneId::Secondary))
}

#[test]
fn grows_the_focused_one_of_two_stacked_panes() {
    let mut app = rendered_both_sides(Config::default(), 200);
    assert_eq!(app.areas().main.height, 29);
    assert_eq!(
        pane_heights(&app),
        (Some(15), Some(14)),
        "halves while neither has focus"
    );
    key(&mut app, "0");
    assert_eq!(pane_heights(&app), (Some(19), Some(10)));
    key(&mut app, "<tab>");
    assert_eq!(pane_heights(&app), (Some(10), Some(19)));
    key(&mut app, "<esc>");
    assert_eq!(pane_heights(&app), (Some(15), Some(14)));
}

#[test]
fn fits_the_staged_pane_to_its_share_of_the_height() {
    // 13 rows framed: less than its half of 14, but more than its third of 10.
    let mut app = rendered_both_sides(Config::default(), 11);
    assert_eq!(pane_heights(&app).1, Some(13));
    key(&mut app, "0");
    assert_eq!(pane_heights(&app).1, Some(10), "too much for its third");
    key(&mut app, "<tab>");
    assert_eq!(pane_heights(&app).1, Some(13), "focused, and still fitted");
}

#[test]
fn keeps_halves_when_focus_doesnt_expand_a_pane() {
    let mut config = Config::default();
    config.gui.expand_focused_main_pane = false;
    let mut app = rendered_both_sides(config, 200);
    key(&mut app, "0");
    assert_eq!(pane_heights(&app), (Some(15), Some(14)));
}

#[test]
fn keeps_halves_side_by_side() {
    let mut config = Config::default();
    config.gui.main_panel_split_mode = MainPanelSplitMode::Horizontal;
    let mut app = rendered_both_sides(config, 200);
    let before = (
        app.pane_area(PaneId::Main),
        app.pane_area(PaneId::Secondary),
    );
    key(&mut app, "0");
    assert_eq!(
        (
            app.pane_area(PaneId::Main),
            app.pane_area(PaneId::Secondary)
        ),
        before
    );
}

#[test]
fn reads_further_into_a_pane_that_grows_with_focus() {
    let mut app = configured_app(Config::default());
    let effects = snapshot(&mut app, vec![file(b"MM", "a")]);
    let staged = render_into(&effects, PaneId::Secondary);
    key(&mut app, "0");
    let third = app.page(PaneId::Secondary);
    rendered(&mut app, &staged, 0, rows(2 * third + 1, "staged"), false);
    let effects = key(&mut app, "<tab>");
    let page = app.page(PaneId::Secondary);
    assert!(page > third);
    assert!(
        effects.contains(&Effect::ReadRender {
            pane: PaneId::Secondary,
            rows: 3 * page
        }),
        "got {effects:?}"
    );
}

#[test]
fn cycles_the_screen_mode() {
    let mut app = empty_app();
    assert_eq!(app.panels.screen_mode(), ScreenMode::Normal);
    key(&mut app, "+");
    assert_eq!(app.panels.screen_mode(), ScreenMode::Half);
    key(&mut app, "+");
    assert_eq!(app.panels.screen_mode(), ScreenMode::Full);
    key(&mut app, "+");
    assert_eq!(app.panels.screen_mode(), ScreenMode::Normal);
    key(&mut app, "_");
    assert_eq!(app.panels.screen_mode(), ScreenMode::Full);
}

#[test]
fn tab_switches_between_the_shown_panes() {
    let (mut app, _) = app_with(vec![file(b"MM", "a")]);
    key(&mut app, "0");
    assert_eq!(app.focused_pane(), Some(PaneId::Main));
    key(&mut app, "<tab>");
    assert_eq!(app.focused_pane(), Some(PaneId::Secondary));
    assert_eq!(
        app.panels.focused(),
        Panel::Files,
        "not the next side panel"
    );
    key(&mut app, "<tab>");
    assert_eq!(app.focused_pane(), Some(PaneId::Main));
    key(&mut app, "<esc>");
    assert!(!app.main_focused());

    let (mut app, _) = app_with(vec![file(b"M ", "a")]);
    key(&mut app, "0");
    assert_eq!(app.focused_pane(), Some(PaneId::Secondary), "the one shown");
    key(&mut app, "<tab>");
    assert_eq!(
        app.focused_pane(),
        Some(PaneId::Secondary),
        "no other to go to"
    );
}

#[test]
fn enter_focuses_a_files_diff() {
    let (mut app, _) = app_with(vec![file(b" M", "a")]);
    key(&mut app, "<enter>");
    assert_eq!(app.focused_pane(), Some(PaneId::Main));

    let (mut app, _) = app_with(vec![file(b"M ", "a")]);
    key(&mut app, "<enter>");
    assert_eq!(app.focused_pane(), Some(PaneId::Secondary), "the one shown");
}

#[test]
fn focus_follows_into_the_pane_left_with_changes() {
    let (mut app, _) = app_with(vec![file(b"MM", "a")]);
    key(&mut app, "0");
    key(&mut app, "<tab>");
    // The staged changes were committed elsewhere.
    snapshot(&mut app, vec![file(b" M", "a")]);
    assert_eq!(app.focused_pane(), Some(PaneId::Main));
    assert_eq!(app.pane_area(PaneId::Secondary), None);
}

#[test]
fn focus_leaves_an_always_split_pane_left_empty() {
    let mut config = Config::default();
    config.gui.split_diff = SplitDiff::Always;
    let mut app = configured_app(config);
    snapshot(&mut app, vec![file(b"MM", "a")]);
    key(&mut app, "0");
    key(&mut app, "<tab>");
    snapshot(&mut app, vec![file(b" M", "a")]);
    assert!(app.pane_area(PaneId::Secondary).is_some(), "still shown");
    assert_eq!(app.focused_pane(), Some(PaneId::Main));
}

#[test]
fn keeps_an_emptied_pane_empty() {
    let (mut app, effects) = app_with(vec![file(b"MM", "a"), file(b" M", "b")]);
    let staged = render_into(&effects, PaneId::Secondary);
    key(&mut app, "j");
    assert_eq!(
        app.selected_node().map(|node| node.path().to_string()),
        Some("a".into())
    );
    let effects = key(&mut app, "j");
    assert!(
        effects.contains(&Effect::StopRender(PaneId::Secondary)),
        "{effects:?}"
    );
    // The render of a's staged changes was on its way.
    rendered(&mut app, &staged, 0, rows(3, "staged"), true);
    assert!(app.pane(PaneId::Secondary).shown().is_none());
    assert_eq!(app.pane_area(PaneId::Secondary), None);
}

#[test]
fn scrolls_and_focuses_the_pane_under_the_pointer() {
    let (mut app, effects) = app_with(vec![file(b"MM", "a")]);
    let staged = render_into(&effects, PaneId::Secondary);
    rendered(&mut app, &staged, 0, rows(200, "staged"), true);
    let Some(area) = app.pane_area(PaneId::Secondary) else {
        panic!("the staged pane is shown");
    };
    let (column, row) = (area.x + 2, area.y + 2);
    mouse(&mut app, Mouse::ScrollDown, column, row);
    assert_eq!(
        (
            app.diffs.main().offset(),
            app.pane(PaneId::Secondary).offset()
        ),
        (0, 2)
    );
    mouse(&mut app, Mouse::Click, column, row);
    assert_eq!(app.focused_pane(), Some(PaneId::Secondary));
}

const USER_HUNK: selection::Mode = selection::Mode::Hunk {
    user_enabled: true,
    blocks: Blocks::Hunks,
};

const LINE: selection::Mode = selection::Mode::Line;

#[test]
fn selects_the_first_hunk_on_focusing_and_moves_by_hunk() {
    let mut app = diff_app(|_| {});
    key(&mut app, "0");
    // Hunk 0's deletion and addition, below the header and its context.
    assert_eq!(selected(&app, PaneId::Main), Some((8..10, HUNK)));
    key(&mut app, "j");
    assert_eq!(selected(&app, PaneId::Main), Some((17..19, HUNK)));
    key(&mut app, "<right>");
    assert_eq!(selected(&app, PaneId::Main), Some((26..28, HUNK)));
    key(&mut app, "h");
    key(&mut app, "k");
    assert_eq!(selected(&app, PaneId::Main), Some((8..10, HUNK)));
    key(&mut app, "<esc>");
    assert!(
        !app.main_focused(),
        "hunk mode by default takes no escape of its own"
    );
}

#[test]
fn selects_a_change_on_screen_without_scrolling() {
    let mut app = diff_app(|config| config.gui.use_hunk_mode_in_diff_view = false);
    app.diffs.main_mut().set_offset(100);
    key(&mut app, "0");
    // Hunk 11 starts on row 103; its deletion is the first change on screen.
    assert_eq!(selected(&app, PaneId::Main), Some((107..108, LINE)));
    assert_eq!(app.diffs.main().offset(), 100);
    key(&mut app, "j");
    assert_eq!(selected(&app, PaneId::Main), Some((108..109, LINE)));
    key(&mut app, "<");
    assert_eq!(
        (selected(&app, PaneId::Main), app.diffs.main().offset()),
        (Some((0..1, LINE)), 0)
    );
}

#[test]
fn scrolls_the_focused_diff_sideways_until_it_is_left() {
    let mut app = diff_app(|config| config.gui.wrap_lines_in_diff_view = false);
    app.diffs
        .main_mut()
        .shown_mut()
        .expect("a diff")
        .diff
        .rows_mut()[0] = Row::from("+".repeat(300).as_str());
    key(&mut app, "L");
    assert_eq!(app.diffs.main().left(), 0, "from a side panel");
    key(&mut app, "0");
    let third = usize::from(app.diff_area(PaneId::Main).expect("a diff").width) / 3;
    let scrolled = |app: &mut App, expected: usize| {
        key(app, "L");
        key(app, "L");
        assert_eq!(app.diffs.main().left(), expected);
    };
    scrolled(&mut app, 2 * third);
    key(&mut app, "j");
    key(&mut app, "H");
    assert_eq!(
        app.diffs.main().left(),
        third,
        "moving the selection keeps it"
    );
    key(&mut app, "H");
    key(&mut app, "H");
    assert_eq!(app.diffs.main().left(), 0);
    scrolled(&mut app, 2 * third);
    key(&mut app, "<esc>");
    assert_eq!(app.diffs.main().left(), 0);
}

#[test]
fn keeps_a_diff_scrolled_sideways_where_it_is_rendered_again() {
    let config = |config: &mut Config| config.gui.wrap_lines_in_diff_view = false;
    let long = "+".to_owned() + &"long ".repeat(60);
    for (text, left) in [(long.as_str(), 50), ("+short", 0)] {
        let mut app = diff_app(config);
        key(&mut app, "0");
        app.diffs.main_mut().set_left(50);
        let effects = key(&mut app, "}");
        rendered(
            &mut app,
            &render_into(&effects, PaneId::Main),
            0,
            text_rows(text),
            true,
        );
        assert_eq!(app.diffs.main().left(), left);
    }
}

#[test]
fn scrolls_sideways_no_further_than_a_diffs_widest_row() {
    let mut app = diff_app(|config| config.gui.wrap_lines_in_diff_view = false);
    key(&mut app, "0");
    let request = app
        .diffs
        .main()
        .shown()
        .expect("a diff")
        .diff
        .request
        .clone();
    let wider = usize::from(request.columns) + 10;
    rendered(&mut app, &request, 0, text_rows(&"+".repeat(wider)), true);
    key(&mut app, "L");
    key(&mut app, "L");
    assert_eq!(app.diffs.main().left(), 10);
}

#[test]
fn does_not_scroll_a_wrapped_diff_sideways() {
    let mut app = diff_app(|_| {});
    key(&mut app, "0");
    key(&mut app, "L");
    assert_eq!(app.diffs.main().left(), 0);
}

#[test]
fn opens_a_link_scrolled_sideways() {
    let mut app = diff_app(|config| config.gui.wrap_lines_in_diff_view = false);
    key(&mut app, "0");
    app.diffs.main_mut().set_left(10);
    let shown = app.diffs.main_mut().shown_mut().expect("a diff");
    shown.diff.rows_mut()[0] = Row::from("0123456789 a link");
    shown.diff.rows_mut()[0].link(13..17, "https://example.com");
    let main = layout::inner(app.areas().main);
    let open = [Effect::OpenLink("https://example.com".into())];
    for (column, links) in [(2, false), (3, true), (6, true), (7, false)] {
        let effects = mouse(&mut app, Mouse::Click, main.x + column, main.y);
        assert_eq!(effects == open, links, "column {column}");
    }
}

#[test]
fn toggles_hunk_mode_and_escapes_it_first() {
    let mut app = diff_app(|config| config.gui.use_hunk_mode_in_diff_view = false);
    key(&mut app, "0");
    key(&mut app, "a");
    assert_eq!(selected(&app, PaneId::Main), Some((8..10, USER_HUNK)));
    assert_eq!(app.escape_hint(), Some("Select line-by-line"));
    key(&mut app, "<esc>");
    assert_eq!(selected(&app, PaneId::Main), Some((8..9, LINE)));
    assert!(app.main_focused());
    assert_eq!(app.escape_hint(), Some("Exit back to side panel"));
    key(&mut app, "<esc>");
    assert!(!app.main_focused());
}

#[test]
fn selects_ranges() {
    let mut app = diff_app(|config| config.gui.use_hunk_mode_in_diff_view = false);
    key(&mut app, "0");
    key(&mut app, "v");
    key(&mut app, "j");
    key(&mut app, "j");
    assert_eq!(
        selected(&app, PaneId::Main),
        Some((
            8..11,
            selection::Mode::Range {
                sticky: true,
                blocks: None,
            }
        ))
    );
    assert_eq!(app.escape_hint(), Some("Dismiss range select"));
    key(&mut app, "v");
    assert_eq!(selected(&app, PaneId::Main), Some((10..11, LINE)));
    key(&mut app, "<shift+up>");
    assert_eq!(
        selected(&app, PaneId::Main),
        Some((
            9..11,
            selection::Mode::Range {
                sticky: false,
                blocks: None,
            }
        ))
    );
    key(&mut app, "k");
    assert_eq!(
        selected(&app, PaneId::Main),
        Some((8..9, LINE)),
        "a move ends it"
    );
    key(&mut app, "<shift+down>");
    key(&mut app, "<esc>");
    assert_eq!(selected(&app, PaneId::Main), Some((9..10, LINE)));
    assert!(app.main_focused(), "escape ends the range first");
}

#[test]
fn selects_a_line_of_a_file_that_is_one_hunk() {
    let (mut app, effects) = app_with(vec![file(b"A ", "new")]);
    let request = render_into(&effects, PaneId::Secondary);
    let diff = [
        "diff --git a/new b/new",
        "new file mode 100644",
        "--- /dev/null",
        "+++ b/new",
        "@@ -0,0 +1,3 @@",
        "+one",
        "+two",
        "+three",
    ];
    let rows: Vec<Row> = diff.iter().map(|text| text_row(text, Vec::new())).collect();
    rendered(&mut app, &request, 0, rows, true);
    key(&mut app, "0");
    assert_eq!(app.focused_pane(), Some(PaneId::Secondary));
    assert_eq!(selected(&app, PaneId::Secondary), Some((5..6, LINE)));
    key(&mut app, "a");
    assert_eq!(selected(&app, PaneId::Secondary), Some((5..8, USER_HUNK)));
}

#[test]
fn selects_nothing_in_a_diff_without_changes() {
    let (mut app, effects) = app_with(vec![file(b"R ", "new")]);
    let request = render_into(&effects, PaneId::Secondary);
    let diff = [
        "diff --git a/old b/new",
        "similarity index 100%",
        "rename from old",
        "rename to new",
    ];
    let rows: Vec<Row> = diff.iter().map(|text| text_row(text, Vec::new())).collect();
    rendered(&mut app, &request, 0, rows, true);
    key(&mut app, "0");
    assert_eq!(selected(&app, PaneId::Secondary), None);
}

#[test]
fn scrolls_a_diff_with_nothing_to_select() {
    let rows = |count: usize| -> Vec<Row> {
        let texts = (0..count).map(|row| format!("row {row}"));
        texts.map(|text| text_row(&text, Vec::new())).collect()
    };
    let mut app = focused_on(rows(100), false);
    let page = app.page(PaneId::Main);
    let offset_after = |app: &mut App, name: &str| {
        key(app, name);
        app.diffs.main().offset()
    };
    assert_eq!(offset_after(&mut app, "."), page - 1);
    assert_eq!(offset_after(&mut app, ","), 0);
    key(&mut app, ">");
    let request = app
        .diffs
        .main()
        .shown()
        .expect("a diff")
        .diff
        .request
        .clone();
    rendered(&mut app, &request, 100, rows(200), true);
    assert_eq!(app.diffs.main().offset(), 300 - page);
    assert_eq!(offset_after(&mut app, "<"), 0);
    assert_eq!(offset_after(&mut app, ">"), 300 - page);
    assert_eq!(offset_after(&mut app, "."), 300 - page, "no further");

    let mut app = focused_on(rows(5), true);
    assert_eq!(offset_after(&mut app, "."), 0, "it all fits");
}

#[test]
fn goes_to_the_end_of_a_diff_rendered_again_as_it_was_read() {
    let mut app = focused_on(wrapped_rows(&added_prose(100, 0), 40), false);
    key(&mut app, ">");
    let effects = key(&mut app, "}");
    let effects = app.update(Message::Rendered {
        pane: PaneId::Main,
        request: render_into(&effects, PaneId::Main),
        update: Ok(Update {
            from: 0,
            rows: wrapped_rows(&added_prose(100, 0), 40),
            images: Vec::new(),
            done: false,
        }),
    });
    assert!(
        effects.contains(&Effect::ReadRender {
            pane: PaneId::Main,
            rows: usize::MAX
        }),
        "{effects:?}"
    );
}

#[test]
fn scrolling_gives_up_going_to_the_end_of_a_diff_still_read() {
    let rows = |count: usize| -> Vec<Row> { (0..count).map(|_| Row::from("row")).collect() };
    for scroll in ["k", "K", "wheel"] {
        let mut app = focused_on(rows(100), false);
        key(&mut app, ">");
        if scroll == "wheel" {
            let main = app.areas().main;
            mouse(&mut app, Mouse::ScrollUp, main.x + 1, main.y + 1);
        } else {
            key(&mut app, scroll);
        }
        let offset = app.diffs.main().offset();
        let request = app
            .diffs
            .main()
            .shown()
            .expect("a diff")
            .diff
            .request
            .clone();
        rendered(&mut app, &request, 100, rows(200), true);
        assert_eq!(app.diffs.main().offset(), offset, "{scroll}");
    }
}

#[test]
fn carries_hunk_mode_the_user_chose_into_the_other_pane() {
    let mut config = Config::default();
    config.gui.use_hunk_mode_in_diff_view = false;
    let mut app = configured_app(config);
    let effects = snapshot(&mut app, vec![file(b"MM", "file1")]);
    let diff = plain_rows(&forty_hunks(&[]), 0);
    for pane in PaneId::ALL {
        rendered(
            &mut app,
            &render_into(&effects, pane),
            0,
            diff.clone(),
            true,
        );
    }
    key(&mut app, "0");
    key(&mut app, "<tab>");
    assert_eq!(
        selected(&app, PaneId::Secondary).map(|(_, mode)| mode),
        Some(LINE)
    );
    key(&mut app, "a");
    key(&mut app, "<tab>");
    assert_eq!(
        selected(&app, PaneId::Main).map(|(_, mode)| mode),
        Some(USER_HUNK)
    );
}

#[test]
fn clicks_and_drags_select() {
    let mut app = diff_app(|_| {});
    let Some(area) = app.pane_area(PaneId::Main) else {
        panic!("the main pane is shown");
    };
    let inner = layout::inner(area);
    let at = |row: u16| (inner.x + 1, inner.y + row);
    let (column, row) = at(18);
    mouse(&mut app, Mouse::Click, column, row);
    assert!(app.main_focused());
    assert_eq!(
        selected(&app, PaneId::Main),
        Some((17..19, HUNK)),
        "its hunk"
    );
    mouse(&mut app, Mouse::Click, column, row);
    assert_eq!(
        selected(&app, PaneId::Main),
        Some((18..19, LINE)),
        "within it, the row"
    );
    let (column, row) = at(21);
    mouse(&mut app, Mouse::Drag, column, row);
    assert_eq!(
        selected(&app, PaneId::Main),
        Some((
            18..22,
            selection::Mode::Range {
                sticky: false,
                blocks: None,
            }
        ))
    );
}

#[test]
fn scrolls_while_dragging_a_range_past_a_panes_edge() {
    let mut app = diff_app(|_| {});
    let Some(area) = app.pane_area(PaneId::Main) else {
        panic!("the main pane is shown");
    };
    let inner = layout::inner(area);
    let page = app.page(PaneId::Main);
    mouse(&mut app, Mouse::Click, inner.x + 1, inner.y + 6);
    let effects = mouse(&mut app, Mouse::Drag, inner.x + 1, inner.bottom());
    let Some(&Effect::Autoscroll(tick)) = effects.first() else {
        panic!("expected scrolling to be scheduled, got {effects:?}");
    };
    assert_eq!(
        selected(&app, PaneId::Main).map(|(rows, _)| rows),
        Some(6..page),
        "to the last row in view"
    );
    let next = app.update(Message::Autoscroll(tick.generation));
    assert_eq!(app.diffs.main().offset(), 1);
    assert_eq!(
        selected(&app, PaneId::Main).map(|(rows, _)| rows),
        Some(6..page + 1),
        "anchored where the drag started"
    );
    let Some(&Effect::Autoscroll(next)) = next.first() else {
        panic!("expected it to carry on, got {next:?}");
    };
    mouse(&mut app, Mouse::Release, inner.x + 1, inner.bottom());
    assert_eq!(app.update(Message::Autoscroll(next.generation)), []);
    assert_eq!(app.diffs.main().offset(), 1, "released, it stops");
}

#[test]
fn goes_to_the_bottom_once_the_rest_is_read() {
    let (mut app, effects) = app_with(vec![file(b" M", "file1")]);
    let request = render_into(&effects, PaneId::Main);
    let rows = plain_rows(&forty_hunks(&[]), 0);
    rendered(&mut app, &request, 0, rows[..100].to_vec(), false);
    // Focusing renders it again, as the renderer may change.
    let request = render_into(&key(&mut app, "0"), PaneId::Main);
    rendered(&mut app, &request, 0, rows[..100].to_vec(), false);
    let effects = key(&mut app, ">");
    assert!(effects.contains(&Effect::ReadRender {
        pane: PaneId::Main,
        rows: usize::MAX
    }));
    rendered(&mut app, &request, 100, rows[100..].to_vec(), true);
    let last = rows.len() - 1;
    assert_eq!(selected(&app, PaneId::Main), Some((last..last + 1, LINE)));
    assert!(
        app.diffs.main().offset() + app.page(PaneId::Main) > last,
        "in view"
    );
}

/// The main pane focused on `diff` when only its first 100 rows are read.
fn focused_when_partly_read(diff: &[Row]) -> (App, DiffRequest, Vec<Effect>) {
    let (mut app, effects) = app_with(vec![file(b" M", "file1")]);
    let request = render_into(&effects, PaneId::Main);
    rendered(&mut app, &request, 0, diff[..100].to_vec(), false);
    let request = render_into(&key(&mut app, "0"), PaneId::Main);
    let effects = app.update(Message::Rendered {
        pane: PaneId::Main,
        request: request.clone(),
        update: Ok(Update {
            from: 0,
            rows: diff[..100].to_vec(),
            images: Vec::new(),
            done: false,
        }),
    });
    (app, request, effects)
}

/// A diff of `file1` under the hunk header `hunk`, adding 300 lines, with `after` below them.
fn long_hunk(hunk: &str, after: &str) -> Vec<Row> {
    let mut diff = String::from("diff --git a/file1 b/file1\n--- a/file1\n+++ b/file1\n");
    diff.push_str(hunk);
    diff.push_str(&"+line\n".repeat(300));
    diff.push_str(after);
    text_rows(&diff)
}

#[test]
fn selects_the_rest_of_a_hunk_once_it_is_read() {
    let diff = long_hunk("@@ -1 +1,301 @@\n", " after\n");
    let (mut app, request, effects) = focused_when_partly_read(&diff);
    assert_eq!(selected(&app, PaneId::Main), Some((4..100, HUNK)));
    assert!(
        effects.contains(&Effect::ReadRender {
            pane: PaneId::Main,
            rows: 200
        }),
        "reads on to its end: {effects:?}"
    );
    key(&mut app, "<space>");
    assert_eq!(
        app.notice.take().as_deref(),
        Some("The selected lines are still being read"),
        "rather than staging a part"
    );
    rendered(&mut app, &request, 100, diff[100..200].to_vec(), false);
    assert_eq!(selected(&app, PaneId::Main), Some((4..200, HUNK)));
    rendered(&mut app, &request, 200, diff[200..].to_vec(), true);
    assert_eq!(selected(&app, PaneId::Main), Some((4..304, HUNK)));
    assert!(!key(&mut app, "<space>").is_empty());
    assert_eq!(app.notice, None);
}

#[test]
fn selects_a_line_once_a_long_hunk_is_the_whole_file() {
    let diff = long_hunk("@@ -0,0 +1,300 @@\n", "");
    let (mut app, request, _) = focused_when_partly_read(&diff);
    rendered(&mut app, &request, 100, diff[100..].to_vec(), true);
    assert_eq!(selected(&app, PaneId::Main), Some((4..5, LINE)));
}

#[test]
fn reads_through_a_hunk_taller_than_the_pane_before_leaving_it() {
    let (mut app, effects) = app_with(vec![file(b" M", "file1")]);
    let mut diff = String::from("diff --git a/file1 b/file1\n--- a/file1\n+++ b/file1\n");
    for start in [1, 102, 203] {
        diff.push_str(&format!("@@ -{start} +{start},101 @@\n"));
        diff.push_str(&"+line\n".repeat(100));
        diff.push_str(" after\n");
    }
    let diff = text_rows(&diff);
    let request = render_into(&effects, PaneId::Main);
    rendered(&mut app, &request, 0, diff.clone(), true);
    let request = render_into(&key(&mut app, "0"), PaneId::Main);
    rendered(&mut app, &request, 0, diff, true);
    let page = app.page(PaneId::Main);
    let (first, second) = (4..104, 106..206);
    assert_eq!(selected(&app, PaneId::Main), Some((first.clone(), HUNK)));

    let mut presses = 0;
    while app.diffs.main().offset() + page < first.end {
        let before = app.diffs.main().offset();
        key(&mut app, "j");
        assert_eq!(selected(&app, PaneId::Main), Some((first.clone(), HUNK)));
        assert!((before + 1..=before + page / 2).contains(&app.diffs.main().offset()));
        presses += 1;
    }
    assert!(presses > 1);
    assert_eq!(
        app.diffs.main().offset() + page,
        first.end,
        "no further than its end"
    );
    key(&mut app, "j");
    assert_eq!(selected(&app, PaneId::Main), Some((second.clone(), HUNK)));
    assert_eq!(app.diffs.main().offset(), second.start, "from its start");

    key(&mut app, "k");
    assert_eq!(selected(&app, PaneId::Main), Some((first.clone(), HUNK)));
    assert_eq!(app.diffs.main().offset() + page, first.end, "from its end");
    for _ in 0..presses {
        key(&mut app, "k");
    }
    assert_eq!(app.diffs.main().offset(), first.start);

    key(&mut app, "l");
    assert_eq!(
        selected(&app, PaneId::Main),
        Some((second, HUNK)),
        "going by hunk leaves it at once"
    );
    app.diffs.main_mut().set_offset(0);
    key(&mut app, "j");
    assert_eq!(
        selected(&app, PaneId::Main),
        Some((208..308, HUNK)),
        "with nothing of it in view, there is nothing to read on from"
    );
}

#[test]
fn stays_at_the_end_of_a_tall_hunk_with_none_after_it() {
    let (mut app, effects) = app_with(vec![file(b" M", "file1")]);
    let mut diff = String::from("diff --git a/file1 b/file1\n--- a/file1\n+++ b/file1\n");
    diff.push_str("@@ -1 +1,101 @@\n");
    diff.push_str(&"+line\n".repeat(100));
    diff.push_str(" after\n");
    let diff = text_rows(&diff);
    let request = render_into(&effects, PaneId::Main);
    rendered(&mut app, &request, 0, diff.clone(), true);
    let request = render_into(&key(&mut app, "0"), PaneId::Main);
    rendered(&mut app, &request, 0, diff, true);
    let page = app.page(PaneId::Main);
    let hunk = 4..104;

    app.diffs.main_mut().set_offset(hunk.end - page);
    key(&mut app, "j");
    assert_eq!(app.diffs.main().offset(), hunk.end - page, "at its end");
    app.diffs.main_mut().set_offset(hunk.end - 1);
    key(&mut app, "j");
    assert_eq!(
        app.diffs.main().offset(),
        hunk.end - 1,
        "scrolled past its end"
    );
    app.diffs.main_mut().set_offset(0);
    key(&mut app, "k");
    assert_eq!(
        app.diffs.main().offset(),
        0,
        "with the header above it in view"
    );
    app.diffs.main_mut().set_offset(hunk.end);
    key(&mut app, "j");
    assert_eq!(
        app.diffs.main().offset(),
        hunk.start,
        "back to it from out of view"
    );
    assert_eq!(selected(&app, PaneId::Main), Some((hunk, HUNK)));
}

/// `speaking_renderers` showing `forty_hunks` with the main pane focused.
fn focused_renderers(configure: impl FnOnce(&mut App)) -> App {
    let mut app = speaking_renderers();
    configure(&mut app);
    let diff = forty_hunks(&[]);
    let shown = pending_request(&app);
    rendered(&mut app, &shown, 0, plain_rows(&diff, 0), true);
    let again = render_into(&key(&mut app, "0"), PaneId::Main);
    rendered(&mut app, &again, 0, plain_rows(&diff, 0), true);
    app
}

/// Switches to the renderer putting 3 rows above the diff.
fn show_banner(app: &mut App) {
    let banner = render_into(&key(app, "|"), PaneId::Main);
    rendered(app, &banner, 0, plain_rows(&forty_hunks(&[]), 3), true);
}

#[test]
fn keeps_the_selection_on_its_lines_when_switching_renderers() {
    let mut app = focused_renderers(|_| {});
    for _ in 0..3 {
        key(&mut app, "l");
    }
    assert_eq!(selected(&app, PaneId::Main), Some((35..37, HUNK)));
    let offset = app.diffs.main().offset();
    show_banner(&mut app);
    assert_eq!(selected(&app, PaneId::Main), Some((38..40, HUNK)));
    assert_eq!(app.diffs.main().offset(), offset + 3);
}

#[test]
fn keeps_the_selection_on_a_span_s_line_when_switching_renderers() {
    let id = "file1::fn::f";
    let header = format!("1;s;;{id};file1");
    let unit = format!("1;s;1;{id};file1");
    let spans = || {
        rows_with_records(&[
            ("FILE file1", &["1;f;;;file1"]),
            ("ENTITY f", &[&header, "1;e;3-3;3-3;file1"]),
            ("  fn f() {", &[&header, "1;c;2;2;file1"]),
            ("~ THREE", &[&unit, "1;e;3-3;3-3;file1"]),
            ("  }", &[&header, "1;c;4;4;file1"]),
        ])
    };
    let lines = || {
        rows_with_records(&[
            ("FILE file1", &["1;f;;;file1"]),
            (" fn f() {", &["1;c;2;2;file1"]),
            ("-three", &["1;d;3;3;file1"]),
            ("+THREE", &["1;a;3;;file1"]),
            (" }", &["1;c;4;4;file1"]),
        ])
    };
    let mut app = speaking_renderers();
    let shown = pending_request(&app);
    rendered(&mut app, &shown, 0, spans(), true);
    let again = render_into(&key(&mut app, "0"), PaneId::Main);
    rendered(&mut app, &again, 0, spans(), true);
    app.diffs
        .main_mut()
        .start_selection(Some(Selection::line(3)));
    let cursor = |app: &App| {
        app.diffs
            .main()
            .selection()
            .map(|selection| selection.cursor)
    };

    let other = render_into(&key(&mut app, "|"), PaneId::Main);
    rendered(&mut app, &other, 0, lines(), true);
    assert_eq!(cursor(&app), Some(3), "on the line the span stands for");

    let back = render_into(&key(&mut app, "|"), PaneId::Main);
    rendered(&mut app, &back, 0, spans(), true);
    assert_eq!(cursor(&app), Some(3), "on the unit rather than the header");
}

#[test]
fn keeps_a_selection_off_screen_on_its_line_without_following_it() {
    let mut app = focused_renderers(|_| {});
    key(&mut app, "a");
    assert_eq!(selected(&app, PaneId::Main), Some((8..9, LINE)));
    app.diffs.main_mut().set_offset(100);
    show_banner(&mut app);
    assert_eq!(
        app.diffs.main().offset(),
        103,
        "the middle row kept its place"
    );
    assert_eq!(selected(&app, PaneId::Main), Some((11..12, LINE)));
}

#[test]
fn keeps_the_view_by_the_end_of_a_range_on_screen() {
    let mut app = focused_renderers(|_| {});
    key(&mut app, "a");
    key(&mut app, "v");
    for _ in 0..12 {
        key(&mut app, "l");
    }
    let sticky = selection::Mode::Range {
        sticky: true,
        blocks: None,
    };
    assert_eq!(selected(&app, PaneId::Main), Some((8..117, sticky)));
    // The cursor, at the range's lower end, is off screen and its upper end on it.
    app.diffs.main_mut().set_offset(0);
    show_banner(&mut app);
    assert_eq!(app.diffs.main().offset(), 3, "by the upper end");
    assert_eq!(selected(&app, PaneId::Main), Some((11..120, sticky)));
}

#[test]
fn a_range_whose_far_end_goes_becomes_a_line() {
    let (mut app, effects) = app_with(vec![file(b" M", "file1")]);
    let request = render_into(&effects, PaneId::Main);
    rendered(
        &mut app,
        &request,
        0,
        plain_rows(&forty_hunks(&[]), 0),
        true,
    );
    let request = render_into(&key(&mut app, "0"), PaneId::Main);
    rendered(
        &mut app,
        &request,
        0,
        plain_rows(&forty_hunks(&[]), 0),
        true,
    );
    key(&mut app, "a");
    key(&mut app, "v");
    key(&mut app, "l");
    key(&mut app, "j");
    assert_eq!(
        selected(&app, PaneId::Main),
        Some((
            8..19,
            selection::Mode::Range {
                sticky: true,
                blocks: None,
            }
        ))
    );
    // Hunk 0, where the range began, was staged elsewhere.
    let again = refresh(&mut app);
    rendered(&mut app, &again, 0, plain_rows(&forty_hunks(&[0]), 0), true);
    assert_eq!(selected(&app, PaneId::Main), Some((9..10, LINE)));
}

#[test]
fn keeps_the_staged_panes_selection_too() {
    let (mut app, effects) = app_with(vec![file(b"MM", "file1")]);
    for pane in PaneId::ALL {
        let diff = plain_rows(&forty_hunks(&[]), 0);
        rendered(&mut app, &render_into(&effects, pane), 0, diff, true);
    }
    let effects = key(&mut app, "0");
    for pane in PaneId::ALL {
        let diff = plain_rows(&forty_hunks(&[]), 0);
        rendered(&mut app, &render_into(&effects, pane), 0, diff, true);
    }
    key(&mut app, "<tab>");
    key(&mut app, "j");
    assert_eq!(selected(&app, PaneId::Secondary), Some((17..19, HUNK)));
    let effects = snapshot(&mut app, vec![file(b"MM", "file1")]);
    let staged = render_into(&effects, PaneId::Secondary);
    rendered(
        &mut app,
        &staged,
        0,
        plain_rows(&forty_hunks(&[0]), 0),
        true,
    );
    assert_eq!(selected(&app, PaneId::Secondary), Some((8..10, HUNK)));
}

/// Staging the change the focused pane has selected, then showing the diffs it leaves.
fn stage_and_render(app: &mut App, files: Vec<File>, diffs: &[(PaneId, &str)]) -> Vec<Effect> {
    let effects = key(app, "<space>");
    assert_eq!(app.update(Message::Core(Event::Staged(Ok(Vec::new())))), []);
    let renders = snapshot(app, files);
    for (pane, diff) in diffs {
        rendered(app, &render_into(&renders, *pane), 0, text_rows(diff), true);
    }
    effects
}

const TWO_FILES: &str = "\
diff --git a/file1 b/file1
--- a/file1
+++ b/file1
@@ -1,10 +1,10 @@
 one
 two
-three
+THREE
 four
 five
 six
 seven
 eight
-nine
+NINE
 ten
diff --git a/file2 b/file2
--- a/file2
+++ b/file2
@@ -1,3 +1,3 @@
 one
 two
-three
+THREE
";

#[test]
fn a_wrapped_line_is_selected_and_staged_as_one() {
    let mut app = focused_on(wrapped_rows(&added_prose(3, 10), 20), true);
    let inner = layout::inner(app.pane_area(PaneId::Main).expect("the main pane"));
    assert_eq!(selected(&app, PaneId::Main), Some((5..6, LINE)), "+000");
    // The file's header is on two rows, and each added line on three.
    mouse(&mut app, Mouse::Click, inner.x + 1, inner.y + 10);
    assert_eq!(selected(&app, PaneId::Main), Some((6..7, LINE)), "+001");
    mouse(&mut app, Mouse::Drag, inner.x + 1, inner.y + 13);
    assert_eq!(
        selected(&app, PaneId::Main).map(|(rows, _)| rows),
        Some(6..8),
        "to +002"
    );
    mouse(&mut app, Mouse::Click, inner.x + 1, inner.y + 9);
    key(&mut app, "j");
    assert_eq!(selected(&app, PaneId::Main), Some((7..8, LINE)), "+002");
    let effects = key(&mut app, "<space>");
    let [Effect::Core(Command::Change(Change::Stage(files)))] = &effects[..] else {
        panic!("expected to stage, got {effects:?}");
    };
    assert_eq!(
        files[0].lines,
        [ChangeLine {
            line: 4,
            deleted: false
        }]
    );
}

#[test]
fn pages_by_the_rows_wrapped_lines_take() {
    let mut app = focused_on(wrapped_rows(&added_prose(60, 10), 20), true);
    let page = app.page(PaneId::Main);
    key(&mut app, ".");
    let down = 5 + page / 3;
    assert_eq!(
        selected(&app, PaneId::Main).map(|(rows, _)| rows),
        Some(down..down + 1)
    );
    assert_eq!(
        app.diffs.main().offset() + page,
        6 + 3 * (down + 1 - 5),
        "all three rows of it at the bottom"
    );
    key(&mut app, ",");
    assert_eq!(selected(&app, PaneId::Main), Some((5..6, LINE)));
    key(&mut app, ">");
    assert_eq!(app.diffs.main().offset(), 6 + 3 * 60 - page);
    let main = app.areas().main;
    mouse(&mut app, Mouse::ScrollUp, main.x + 2, main.y + 2);
    assert_eq!(
        app.diffs.main().offset(),
        6 + 3 * 60 - page - 2,
        "into a line"
    );
}

#[test]
fn steps_with_lines_beyond_the_selection_in_view() {
    let offsets = |app: &mut App, label: &str, count: usize| -> Vec<usize> {
        (0..count)
            .map(|_| {
                key(app, label);
                app.diffs.main().offset()
            })
            .collect()
    };
    let mut app = focused_on(wrapped_rows(&added_prose(60, 0), 40), true);
    let page = app.page(PaneId::Main);
    for _ in 0..page - 8 {
        key(&mut app, "j");
    }
    assert_eq!(
        app.diffs.main().selection().map(|at| at.cursor),
        Some(page - 3)
    );
    assert_eq!(app.diffs.main().offset(), 0);
    assert_eq!(offsets(&mut app, "j", 2), [1, 2]);
    assert_eq!(offsets(&mut app, "<s-down>", 2), [3, 4]);
    let bottom = 65 - page;
    assert_eq!(*offsets(&mut app, "j", 60).last().expect("steps"), bottom);
    let up = offsets(&mut app, "k", page - 1);
    assert_eq!(up[page - 4..], [bottom, bottom - 1, bottom - 2]);

    app.config.gui.scroll_off_behavior = poorgit_config::ScrollOffBehavior::Jump;
    key(&mut app, "<");
    assert_eq!(app.diffs.main().offset(), 0);
    let down = offsets(&mut app, "j", page);
    assert_eq!(down[page - 2..], [0, page - page / 2]);

    let mut app = focused_on(wrapped_rows(&added_prose(page, 0), 40), true);
    app.config.gui.scroll_off_behavior = poorgit_config::ScrollOffBehavior::Jump;
    let down = offsets(&mut app, "j", page);
    assert_eq!(down.last(), Some(&5), "as far as the diff's end");
}

#[test]
fn steps_blocks_with_scroll_off() {
    let unit_rows = |count: usize| -> Vec<Row> {
        let mut rows = Vec::new();
        for unit in 1..=count {
            let line = u32::try_from(unit * 2).expect("line fits u32");
            let records = [
                format!("1;s;{unit};file1::fn::f;file1"),
                format!("1;a;{line};;file1"),
            ]
            .into_iter()
            .filter_map(|payload| osc1717e::parse(&payload))
            .collect();
            rows.push(text_row(&format!("u{unit}"), records));
            rows.push(text_row(
                "context",
                osc1717e::parse(&format!("1;c;{};{};file1", line + 1, line + 1))
                    .into_iter()
                    .collect(),
            ));
        }
        rows
    };

    let mut app = focused_on(unit_rows(30), true);
    let page = app.page(PaneId::Main);
    app.config.gui.scroll_off_margin = 3;
    // Step down until the selected unit is within 3 rows of the bottom.
    while app
        .diffs
        .main()
        .selection()
        .expect("a selection")
        .rows()
        .end
        + 3
        <= page
    {
        key(&mut app, "j");
    }
    assert!(
        app.diffs.main().offset() > 0,
        "stepping down in unit mode scrolls early to keep scrollOffMargin below"
    );
    let selected = app.diffs.main().selection().expect("a selection").rows();
    assert_eq!(
        app.diffs.main().offset() + page - selected.end,
        3,
        "leaves scrollOffMargin rows below the selected unit"
    );

    // PrevHunk / NextHunk (`<left>` / `<right>`) honour scrollOffMargin too.
    let before_offset = app.diffs.main().offset();
    key(&mut app, "<right>");
    assert!(app.diffs.main().offset() > before_offset);
    assert_eq!(
        app.diffs.main().offset() + page
            - app
                .diffs
                .main()
                .selection()
                .expect("a selection")
                .rows()
                .end,
        3
    );

    // Step further down so there is room above to test upward scrollOffMargin.
    for _ in 0..5 {
        key(&mut app, "j");
    }
    while app
        .diffs
        .main()
        .selection()
        .expect("a selection")
        .rows()
        .start
        > app.diffs.main().offset() + 3
    {
        key(&mut app, "k");
    }
    key(&mut app, "k");
    assert_eq!(
        app.diffs
            .main()
            .selection()
            .expect("a selection")
            .rows()
            .start
            - app.diffs.main().offset(),
        3,
        "leaves scrollOffMargin rows above the selected unit"
    );
    let before_offset = app.diffs.main().offset();
    key(&mut app, "<left>");
    assert!(app.diffs.main().offset() < before_offset);
    assert_eq!(
        app.diffs
            .main()
            .selection()
            .expect("a selection")
            .rows()
            .start
            - app.diffs.main().offset(),
        3
    );

    // Extending by block (`<s-up>`) keeps scrollOffMargin above the moving end.
    let before_offset = app.diffs.main().offset();
    key(&mut app, "<s-up>");
    assert!(app.diffs.main().offset() < before_offset);
    assert_eq!(
        app.diffs
            .main()
            .selection()
            .expect("a selection")
            .rows()
            .start
            - app.diffs.main().offset(),
        3
    );
}

#[test]
fn keeps_the_moving_end_of_a_range_on_screen() {
    for (start, extend) in [("v", ["j", "k"]), ("", ["<s-down>", "<s-up>"])] {
        let mut app = focused_on(wrapped_rows(&added_prose(60, 10), 20), true);
        if !start.is_empty() {
            key(&mut app, start);
        }
        let page = app.page(PaneId::Main);
        for down in [true, false] {
            for _ in 0..40 {
                key(&mut app, extend[usize::from(!down)]);
                let cursor = app.diffs.main().selection().expect("a selection").cursor;
                let row = app
                    .diffs
                    .main()
                    .shown()
                    .expect("a rendering")
                    .screen_rows(cursor..cursor + 1);
                let offset = app.diffs.main().offset();
                assert!(
                    offset <= row.start && row.end <= offset + page,
                    "{row:?} from {offset}"
                );
            }
        }
    }
}

#[test]
fn pages_through_lines_taller_than_the_pane() {
    let lines = [10, 10, 10, 1000, 10, 10, 10, 1000, 10, 10];
    let diff: String = lines
        .map(|words| format!("+{}\n", "word ".repeat(words)))
        .concat();
    let text = added_prose(0, 0).replace("+1,1 ", "+1,11 ") + &diff;
    let mut app = focused_on(wrapped_rows(&text, 20), true);
    let page = app.page(PaneId::Main);
    let height = app.diffs.main().shown().map_or(0, |shown| shown.height());
    let mut seen = Vec::new();
    for (page_key, down) in [(".", true), (",", false)] {
        seen.clear();
        for _ in 0..height {
            let before = app.diffs.main().offset();
            key(&mut app, page_key);
            let (from, to) = if down {
                (before, app.diffs.main().offset())
            } else {
                (app.diffs.main().offset(), before)
            };
            assert!(to >= from && to - from <= page, "{page_key} {from} {to}");
            seen.push(to - from);
        }
        assert!(
            seen.iter().filter(|&&paged| paged > 0).count() < 2 * height / page + 10,
            "by pages rather than rows"
        );
        let end = if down { height - page } else { 4 };
        assert!(
            app.diffs.main().offset().abs_diff(end) <= 4,
            "{page_key} to {} of {height}: {seen:?}",
            app.diffs.main().offset()
        );
    }
}

#[test]
fn reads_on_by_the_rows_wrapped_lines_take() {
    let (mut app, effects) = app_with(vec![file(b" M", "file1")]);
    let request = render_into(&effects, PaneId::Main);
    let rows = wrapped_rows(&added_prose(60, 10), 20);
    let page = app.page(PaneId::Main);
    let filling = |pages: usize| 5 + (pages * page - 6).div_ceil(3);
    let mut read = |from: usize, to: usize| {
        app.update(Message::Rendered {
            pane: PaneId::Main,
            request: request.clone(),
            update: Ok(Update {
                from,
                rows: rows[from..to].to_vec(),
                images: Vec::new(),
                done: false,
            }),
        })
    };
    assert_eq!(
        read(0, filling(1)),
        [Effect::ReadRender {
            pane: PaneId::Main,
            rows: 3 * page
        }],
        "shown once it fills the view"
    );
    assert_eq!(read(filling(1), filling(2)), []);
}

#[test]
fn keeps_a_wrapped_line_on_its_screen_row_at_another_width() {
    let diff = added_prose(60, 10);
    let mut app = focused_on(wrapped_rows(&diff, 20), true);
    for _ in 0..20 {
        key(&mut app, "j");
    }
    let top = |app: &App| {
        let shown = app.diffs.main().shown().expect("a rendering");
        shown.top(25) - app.diffs.main().offset()
    };
    let on_screen = top(&app);
    let effects = app.update(Message::Resize {
        width: 150,
        height: 40,
    });
    let request = render_into(&effects, PaneId::Main);
    rendered(&mut app, &request, 0, wrapped_rows(&diff, 30), true);
    assert_eq!(selected(&app, PaneId::Main), Some((25..26, LINE)));
    assert_eq!(top(&app), on_screen);
}

#[test]
fn paging_through_a_tall_line_gives_up_on_the_next_hunk() {
    let rows = wrapped_rows(&added_prose(1, 1000), 20);
    let mut app = focused_on(rows.clone(), false);
    let request = app
        .diffs
        .main()
        .shown()
        .expect("a rendering")
        .diff
        .request
        .clone();
    let tall = selected(&app, PaneId::Main);
    assert_eq!(tall, Some((5..6, LINE)));
    key(&mut app, "l");
    key(&mut app, ".");
    let offset = app.diffs.main().offset();
    let more = [rows, text_rows(FILE1_DIFF)].concat();
    rendered(&mut app, &request, 0, more, true);
    assert_eq!(
        (selected(&app, PaneId::Main), app.diffs.main().offset()),
        (tall, offset)
    );
}

#[test]
fn keeps_the_top_row_of_a_log_at_another_width() {
    let mut app = app_with_branches();
    let request = pending_request(&app);
    assert!(matches!(request.source, Source::Log { .. }));
    let log: String = (0..200)
        .map(|line| format!("{line:03}{}\n", " word".repeat(12)))
        .collect();
    rendered(&mut app, &request, 0, wrapped_rows(&log, 80), true);
    app.diffs.main_mut().set_offset(100);
    let mut top = |width, columns| {
        let effects = app.update(Message::Resize { width, height: 40 });
        let request = render_into(&effects, PaneId::Main);
        let rows = wrapped_rows(&log, columns);
        // As much of it as is asked for, until it is shown.
        let mut read = 0;
        while app.diffs.main().pending_request().is_some() {
            assert!(read < rows.len(), "never shown");
            let to = (read + 20).min(rows.len());
            rendered(
                &mut app,
                &request,
                read,
                rows[read..to].to_vec(),
                to == rows.len(),
            );
            read = to;
        }
        (
            app.diffs.main().offset(),
            app.diffs.main().row_at(0, app.page(PaneId::Main)),
        )
    };
    assert_eq!(top(100, 20), (400, Some(100)), "on four rows each");
    assert_eq!(top(120, 80), (100, Some(100)));
}

#[test]
fn fills_the_pane_below_a_line_partly_scrolled_off() {
    let diff = added_prose(200, 12).replace("+030", &format!("+030{}", " word".repeat(90)));
    let mut app = focused_on(wrapped_rows(&diff, 80), true);
    app.diffs.main_mut().start_selection(Some(Selection {
        cursor: 35,
        anchor: 35,
        mode: selection::Mode::Line,
    }));
    app.diffs.main_mut().set_offset(35 + 5);
    let request = refresh(&mut app);
    for (from, row) in wrapped_rows(&diff, 40).into_iter().enumerate() {
        rendered(&mut app, &request, from, vec![row], false);
        if app.diffs.main().pending_request().is_none() {
            break;
        }
    }
    let shown = app.diffs.main().shown().expect("a rendering");
    assert_eq!(app.diffs.main().offset(), shown.top(35) + 5);
    let page = app.page(PaneId::Main);
    assert!(
        shown.height() >= app.diffs.main().offset() + page,
        "{}",
        shown.height()
    );
}

#[test]
fn stays_within_a_line_taller_than_the_pane() {
    let (mut app, effects) = app_with(vec![file(b" M", "file1")]);
    let diff = added_prose(1, 1000);
    let request = render_into(&effects, PaneId::Main);
    rendered(&mut app, &request, 0, wrapped_rows(&diff, 20), true);
    app.diffs.main_mut().set_offset(100);
    let again = refresh(&mut app);
    rendered(&mut app, &again, 0, wrapped_rows(&diff, 20), true);
    assert_eq!(app.diffs.main().offset(), 100);
    let wider = refresh(&mut app);
    rendered(&mut app, &wider, 0, wrapped_rows(&diff, 80), true);
    let last = app.diffs.main().shown().map(|shown| shown.height() - 1);
    assert_eq!(Some(app.diffs.main().offset()), last, "as far as it goes");
}

#[test]
fn goes_from_hunk_to_hunk_and_file_to_file() {
    let mut app = focused_on(text_rows(TWO_FILES), true);
    assert_eq!(selected(&app, PaneId::Main), Some((6..7, LINE)), "-three");
    key(&mut app, "l");
    assert_eq!(selected(&app, PaneId::Main), Some((13..14, LINE)), "-nine");
    key(&mut app, "h");
    assert_eq!(selected(&app, PaneId::Main), Some((6..7, LINE)));
    key(&mut app, "n");
    assert_eq!(
        selected(&app, PaneId::Main),
        Some((16..17, LINE)),
        "file2's header"
    );
    key(&mut app, "n");
    assert_eq!(
        selected(&app, PaneId::Main),
        Some((16..17, LINE)),
        "no file after it"
    );
    key(&mut app, "N");
    assert_eq!(
        selected(&app, PaneId::Main),
        Some((0..1, LINE)),
        "file1's header"
    );
    key(&mut app, "l");
    key(&mut app, "<shift+down>");
    assert_eq!(
        selected(&app, PaneId::Main).map(|(rows, _)| rows),
        Some(6..8)
    );
    key(&mut app, "l");
    assert_eq!(
        selected(&app, PaneId::Main),
        Some((13..14, LINE)),
        "a range grown with shift goes"
    );
    key(&mut app, "v");
    key(&mut app, "h");
    assert_eq!(
        selected(&app, PaneId::Main).map(|(rows, _)| rows),
        Some(6..14),
        "a sticky one stretches"
    );
}

#[test]
fn reads_the_rest_of_a_diff_for_the_next_file() {
    let mut diff = forty_hunks(&[]);
    diff.extend(
        [
            "diff --git a/file2 b/file2",
            "--- a/file2",
            "+++ b/file2",
            "@@ -1,3 +1,3 @@",
            " one",
            "-two",
            "+TWO",
            " three",
        ]
        .map(|text| (text.to_owned(), String::new())),
    );
    let rows = plain_rows(&diff, 0);
    let file2 = rows.len() - 8;
    let mut app = focused_on(rows[..100].to_vec(), false);
    let request = app
        .diffs
        .main()
        .shown()
        .map(|shown| shown.diff.request.clone());
    let Some(request) = request else {
        panic!("the main pane shows the diff");
    };
    let first_change = selected(&app, PaneId::Main);
    let effects = key(&mut app, "n");
    assert!(
        effects.contains(&Effect::ReadRender {
            pane: PaneId::Main,
            rows: usize::MAX
        }),
        "{effects:?}"
    );
    assert_eq!(selected(&app, PaneId::Main), first_change);
    rendered(&mut app, &request, 0, rows, true);
    assert_eq!(
        selected(&app, PaneId::Main),
        Some((file2..file2 + 1, LINE)),
        "once it is read"
    );
    let page = app.page(PaneId::Main);
    assert!((app.diffs.main().offset()..app.diffs.main().offset() + page).contains(&file2));
}

#[test]
fn brings_a_file_gone_to_the_top_unless_it_is_in_view() {
    let mut diff = forty_hunks(&[]);
    for name in ["file2", "file3"] {
        diff.extend(
            [
                format!("diff --git a/{name} b/{name}"),
                format!("--- a/{name}"),
                format!("+++ b/{name}"),
                "@@ -1,3 +1,3 @@".into(),
                " one".into(),
                "-two".into(),
                "+TWO".into(),
                " three".into(),
            ]
            .map(|text| (text, String::new())),
        );
    }
    let rows = plain_rows(&diff, 0);
    let (file2, file3) = (rows.len() - 16, rows.len() - 8);
    let mut app = focused_on(rows, true);
    let page = app.page(PaneId::Main);
    key(&mut app, "n");
    assert_eq!(
        (app.diffs.main().offset(), selected(&app, PaneId::Main)),
        (file2.min(diff.len() - page), Some((file2..file2 + 1, LINE))),
        "at the top, as far as the diff goes"
    );
    let offset = app.diffs.main().offset();
    key(&mut app, "n");
    assert_eq!(
        (app.diffs.main().offset(), selected(&app, PaneId::Main)),
        (offset, Some((file3..file3 + 1, LINE))),
        "in view already, the view stays"
    );
    key(&mut app, "N");
    key(&mut app, "N");
    assert_eq!(
        (app.diffs.main().offset(), selected(&app, PaneId::Main)),
        (0, Some((0..1, LINE)))
    );
}

#[test]
fn stages_the_selected_line_and_carries_on_at_the_next_change() {
    let mut config = Config::default();
    config.gui.use_hunk_mode_in_diff_view = false;
    let mut app = configured_app(config);
    let effects = snapshot(&mut app, vec![file(b" M", "file1")]);
    let diff = text_rows(TWO_ADDITIONS_AND_A_CHANGE);
    let request = render_into(&effects, PaneId::Main);
    rendered(&mut app, &request, 0, diff.clone(), true);
    let request = render_into(&key(&mut app, "0"), PaneId::Main);
    rendered(&mut app, &request, 0, diff, true);
    assert_eq!(selected(&app, PaneId::Main), Some((6..7, LINE)), "+ADD1");
    let left = "\
diff --git a/file1 b/file1
index 3333333..2222222 100644
--- a/file1
+++ b/file1
@@ -1,5 +1,6 @@
 one
 ADD1
+ADD2
 two
 three
 four
@@ -8,4 +9,4 @@
 seven
 eight
-nine
+NINE
 ten
";
    let effects = stage_and_render(
        &mut app,
        vec![file(b"MM", "file1")],
        &[(PaneId::Main, left), (PaneId::Secondary, "")],
    );
    assert_eq!(
        effects,
        [Effect::Core(Command::Change(Change::Stage(vec![
            SelectedLines {
                file: PaneFile {
                    path: "file1".into(),
                    previous_path: None,
                    side: DiffSide::Unstaged,
                },
                lines: vec![ChangeLine {
                    line: 2,
                    deleted: false
                }],
            }
        ])))]
    );
    assert_eq!(selected(&app, PaneId::Main), Some((7..8, LINE)), "+ADD2");
}

#[test]
fn follows_the_staged_lines_into_the_staged_pane_when_nothing_else_is_left() {
    let (mut app, effects) = app_with(vec![file(b" M", "file1")]);
    let diff = "\
diff --git a/file1 b/file1
--- a/file1
+++ b/file1
@@ -1,2 +1,2 @@
 one
-two
+TWO
";
    rendered(
        &mut app,
        &render_into(&effects, PaneId::Main),
        0,
        text_rows(diff),
        true,
    );
    let request = render_into(&key(&mut app, "0"), PaneId::Main);
    rendered(&mut app, &request, 0, text_rows(diff), true);
    assert_eq!(selected(&app, PaneId::Main), Some((5..7, HUNK)));
    stage_and_render(
        &mut app,
        vec![file(b"M ", "file1")],
        &[(PaneId::Secondary, diff)],
    );
    assert_eq!(app.pane_area(PaneId::Main), None);
    assert_eq!(app.focused_pane(), Some(PaneId::Secondary));
    assert_eq!(selected(&app, PaneId::Secondary), Some((5..7, HUNK)));
}

/// A file of 40 lines `line01` to `line40` with `changed` ones capitalised, as git diffs it
/// with `context` lines of context around each change.
fn changed_lines(context: usize, changed: &[usize]) -> String {
    let mut diff = String::from("diff --git a/file1 b/file1\n--- a/file1\n+++ b/file1\n");
    for &line in changed {
        let first = line.saturating_sub(context).max(1);
        let last = (line + context).min(40);
        let count = last - first + 1;
        diff.push_str(&format!("@@ -{first},{count} +{first},{count} @@\n"));
        for at in first..=last {
            if at == line {
                diff.push_str(&format!("-line{at:02}\n+LINE{at:02}\n"));
            } else {
                diff.push_str(&format!(" line{at:02}\n"));
            }
        }
    }
    diff
}

/// `file1`'s diff with every tenth of its lines from the fifth capitalised, and `inserted`
/// lines more after its first.
fn diff_with_lines_above(inserted: usize) -> Vec<Row> {
    let mut diff = String::from("diff --git a/file1 b/file1\n--- a/file1\n+++ b/file1\n");
    if inserted > 0 {
        diff.push_str(&format!("@@ -1,1 +1,{} @@\n line001\n", 1 + inserted));
        for at in 0..inserted {
            diff.push_str(&format!("+inserted{at}\n"));
        }
    }
    for changed in (15..400).step_by(10) {
        let first = changed - 3;
        diff.push_str(&format!("@@ -{first},7 +{},7 @@\n", first + inserted));
        for at in first..changed + 4 {
            if at == changed {
                diff.push_str(&format!("-line{at:03}\n+LINE{at:03}\n"));
            } else {
                diff.push_str(&format!(" line{at:03}\n"));
            }
        }
    }
    text_rows(&diff)
}

/// The diff of a new `file1` of 200 lines, with `inserted` lines more after its first.
fn new_file_with_lines_above(inserted: usize) -> Vec<Row> {
    let mut diff = format!(
        "diff --git a/file1 b/file1\n--- /dev/null\n+++ b/file1\n@@ -0,0 +1,{} @@\n+line001\n",
        200 + inserted
    );
    for at in 0..inserted {
        diff.push_str(&format!("+inserted{at}\n"));
    }
    for at in 2..=200 {
        diff.push_str(&format!("+line{at:03}\n"));
    }
    text_rows(&diff)
}

fn top_row(app: &App) -> Option<String> {
    row_text(app, app.diffs.main().offset())
}

#[test]
fn keeps_scrolling_done_while_a_refresh_renders() {
    let (mut app, effects) = app_with(vec![file(b" M", "file1")]);
    rendered(
        &mut app,
        &render_request(&effects),
        0,
        diff_with_lines_above(0),
        true,
    );
    app.diffs.main_mut().set_offset(100);
    let again = refresh(&mut app);
    key(&mut app, "J");
    let scrolled = top_row(&app);
    rendered(&mut app, &again, 0, diff_with_lines_above(0), true);
    assert_eq!(top_row(&app), scrolled);
}

#[test]
fn stays_on_the_line_when_lines_are_inserted_above_it() {
    for diff in [diff_with_lines_above, new_file_with_lines_above] {
        let (mut app, effects) = app_with(vec![file(b" M", "file1")]);
        rendered(&mut app, &render_request(&effects), 0, diff(0), true);
        app.diffs.main_mut().set_offset(100);
        let top = top_row(&app);
        let again = refresh(&mut app);
        rendered(&mut app, &again, 0, diff(7), true);
        assert_eq!(top_row(&app), top);
    }
}

#[test]
fn shows_what_is_added_at_the_top_to_whoever_is_there() {
    let (mut app, effects) = app_with(vec![file(b" M", "file1")]);
    let request = render_request(&effects);
    rendered(&mut app, &request, 0, diff_with_lines_above(0), true);
    let again = refresh(&mut app);
    rendered(&mut app, &again, 0, diff_with_lines_above(7), true);
    assert_eq!(app.diffs.main().offset(), 0);
}

#[test]
fn shows_a_long_diff_before_all_is_read_when_the_line_looked_at_goes() {
    let (mut app, effects) = app_with(vec![file(b" M", "file1")]);
    let request = render_request(&effects);
    let mut rows = new_file_with_lines_above(0);
    rendered(&mut app, &request, 0, rows.clone(), true);
    app.diffs.main_mut().set_offset(50);
    let page = app.page(PaneId::Main);
    rows[50 + page / 2] = text_row("+edited", Vec::new());
    let again = refresh(&mut app);
    read(&mut app, &again, &rows, 0, 50 + 2 * page);
    assert!(app.diffs.main().pending_request().is_none());
    assert_eq!(app.diffs.main().offset(), 50);
}

#[test]
fn keeps_a_range_whose_end_is_not_read_yet() {
    let rows = new_file_with_lines_above(0);
    let mut app = focused_on(rows.clone(), true);
    let selection = Selection {
        cursor: 10,
        anchor: 150,
        mode: selection::Mode::Range {
            sticky: true,
            blocks: None,
        },
    };
    app.diffs.main_mut().start_selection(Some(selection));
    app.diffs.main_mut().set_offset(5);
    let again = refresh(&mut app);
    let wanted = 5 + 2 * app.page(PaneId::Main);
    assert!(wanted < 150);
    read(&mut app, &again, &rows, 0, wanted);
    rendered(&mut app, &again, wanted, rows[wanted..].to_vec(), true);
    assert_eq!(app.diffs.main().selection(), Some(selection));
}

#[test]
fn carries_on_after_staging_only_in_a_render_started_since() {
    let changes = [5, 15, 25, 35];
    let before = text_rows(&changed_lines(3, &changes));
    let mut app = focused_on(before.clone(), true);
    let outdated = render_into(
        &snapshot(&mut app, vec![file(b"MM", "file1")]),
        PaneId::Main,
    );
    key(&mut app, "<space>");
    app.update(Message::Core(Event::Staged(Ok(Vec::new()))));
    snapshot(&mut app, vec![file(b"MM", "file1")]);
    rendered(&mut app, &outdated, 0, before, true);
    assert!(app.diffs.is_carrying_on(), "what was staged still shows");
    let again = pending_request(&app);
    let after = text_rows(&changed_lines(3, &changes[1..]));
    rendered(&mut app, &again, 0, after, true);
    assert!(!app.diffs.is_carrying_on());
    let cursor = app
        .diffs
        .main()
        .selection()
        .map(|selection| selection.cursor);
    assert_eq!(
        cursor.and_then(|row| row_text(&app, row)).as_deref(),
        Some("-line15")
    );
}

#[test]
fn scrolls_past_what_is_read_while_a_refresh_renders() {
    let (mut app, effects) = app_with(vec![file(b" M", "file1")]);
    let rows = diff_with_lines_above(0);
    let page = app.page(PaneId::Main);
    read(&mut app, &render_request(&effects), &rows, 0, 2 * page);
    let again = refresh(&mut app);
    let mut effects = Vec::new();
    for _ in 0..page {
        effects.extend(key(&mut app, "J"));
    }
    let scrolled = app.diffs.main().offset();
    effects.extend(read(&mut app, &again, &rows, 0, 2 * page));
    assert_eq!(app.diffs.main().offset(), scrolled);
    assert!(
        effects
            .iter()
            .any(|effect| matches!(effect, Effect::ReadRender { rows, .. } if *rows > 2 * page)),
        "{effects:?}"
    );
}

#[test]
fn renders_again_for_a_refresh_that_comes_while_it_renders() {
    let (mut app, effects) = app_with(vec![file(b" M", "file1")]);
    rendered(
        &mut app,
        &render_request(&effects),
        0,
        diff_with_lines_above(0),
        true,
    );
    let again = refresh(&mut app);
    let effects = app.update(Message::Core(Event::Refreshed(Ok(Box::new(
        empty_snapshot(vec![file(b" M", "file1")]),
    )))));
    assert!(renders(&effects).is_empty(), "one at a time");
    let effects = app.update(Message::Rendered {
        pane: PaneId::Main,
        request: again,
        update: Ok(Update {
            from: 0,
            rows: diff_with_lines_above(0),
            images: Vec::new(),
            done: true,
        }),
    });
    assert_eq!(renders(&effects).len(), 1);
}

fn stamped(status: &[u8; 2], stamp: u64) -> File {
    File {
        stamp: Some(stamp),
        ..file(status, "file1")
    }
}

#[test]
fn renders_again_only_for_a_refresh_that_finds_the_files_changed() {
    let (mut app, effects) = app_with(vec![stamped(b" M", 1)]);
    let page = app.page(PaneId::Main);
    let rows = diff_with_lines_above(0);
    read(&mut app, &render_request(&effects), &rows, 0, 2 * page);
    assert_eq!(renders(&snapshot(&mut app, vec![stamped(b" M", 1)])), []);
    assert!(
        key(&mut app, "J")
            .iter()
            .any(|effect| matches!(effect, Effect::ReadRender { .. })),
        "it is still read"
    );
    let effects = snapshot(&mut app, vec![stamped(b" M", 2)]);
    assert_eq!(renders(&effects).len(), 1);
}

/// How many rows the render that `effects` start is to read.
fn rows_wanted(effects: &[Effect]) -> usize {
    let wanted = effects.iter().find_map(|effect| match effect {
        Effect::Render { rows_wanted, .. } => Some(*rows_wanted),
        _ => None,
    });
    wanted.expect("a render")
}

#[test]
fn reads_uncommitted_changes_ahead_unless_each_refresh_renders_them() {
    for (stamp, reads_ahead) in [(Some(1), true), (None, false)] {
        let changed = File {
            stamp,
            ..file(b" M", "file1")
        };
        let (mut app, effects) = app_with(vec![changed]);
        let request = render_request(&effects);
        let height = 2 * app.page(PaneId::Main);
        let effects = read(&mut app, &request, &rows(height, "a"), 0, height);
        let asked = matches!(effects[..], [Effect::ReadRender { rows, .. }] if rows > height);
        assert_eq!(asked, reads_ahead, "{effects:?}");
    }
}

#[test]
fn reads_a_changed_diff_as_far_as_it_was_read_up_to_a_limit() {
    let (mut app, mut effects) = app_with(vec![stamped(b" M", 1)]);
    for (stamp, height, wanted) in [(2, 5_000, 5_000), (3, 50_000, 10_000)] {
        let request = render_request(&effects);
        read(&mut app, &request, &rows(height, "a"), 0, height);
        effects = snapshot(&mut app, vec![stamped(b" M", stamp)]);
        assert_eq!(rows_wanted(&effects), wanted);
    }
    let request = render_request(&effects);
    read(&mut app, &request, &rows(9_999, "a"), 0, 9_999);
    assert_eq!(
        app.diffs.main().pending_request(),
        Some(&request),
        "not shown yet"
    );
}

#[test]
fn shows_what_a_change_adds_at_the_top_to_whoever_is_there() {
    let (mut app, effects) = app_with(vec![stamped(b" M", 1)]);
    let request = render_request(&effects);
    rendered(&mut app, &request, 0, diff_with_lines_above(0), true);
    let again = render_request(&snapshot(&mut app, vec![stamped(b" M", 2)]));
    rendered(&mut app, &again, 0, diff_with_lines_above(7), true);
    assert_eq!(app.diffs.main().offset(), 0);
}

#[test]
fn renders_what_changes_while_it_renders_once_more() {
    let (mut app, effects) = app_with(vec![stamped(b" M", 1)]);
    let first = render_request(&effects);
    for stamp in [1, 2, 3] {
        let effects = snapshot(&mut app, vec![stamped(b" M", stamp)]);
        assert_eq!(renders(&effects), [], "one at a time");
    }
    rendered(&mut app, &first, 0, diff_with_lines_above(0), true);
    let second = pending_request(&app);
    assert_ne!(second.version, first.version);
    rendered(&mut app, &second, 0, diff_with_lines_above(1), true);
    assert_eq!(app.diffs.main().pending_request(), None);
    assert_eq!(renders(&snapshot(&mut app, vec![stamped(b" M", 3)])), []);
}

#[test]
fn renders_a_diff_again_whose_render_was_stopped_before_its_end() {
    let files = || {
        ["a", "b"].map(|path| File {
            stamp: Some(1),
            ..file(b" M", path)
        })
    };
    for (done, renders_again) in [(false, 1), (true, 0)] {
        let (mut app, effects) = app_with(files().to_vec());
        let count = 2 * app.page(PaneId::Main);
        rendered(
            &mut app,
            &render_request(&effects),
            0,
            rows(count, "a"),
            done,
        );
        assert_eq!(renders(&key(&mut app, "j")).len(), 1);
        assert_eq!(renders(&key(&mut app, "k")).len(), renders_again, "{done}");
    }
}

#[test]
fn carries_on_after_staging_that_changed_nothing() {
    let changes = [5, 15];
    let (mut app, effects) = app_with(vec![stamped(b" M", 1)]);
    let rows = text_rows(&changed_lines(3, &changes));
    rendered(&mut app, &render_request(&effects), 0, rows, true);
    key(&mut app, "<enter>");
    key(&mut app, "<space>");
    assert!(app.diffs.is_carrying_on());
    app.update(Message::Core(Event::Staged(Ok(Vec::new()))));
    snapshot(&mut app, vec![stamped(b" M", 1)]);
    assert!(
        !app.diffs.is_carrying_on(),
        "or nothing more could be staged"
    );
}

#[test]
fn keeps_the_selected_line_where_it_is_as_the_context_changes() {
    let changes = [5, 15, 25, 35];
    let mut app = focused_on(text_rows(&changed_lines(3, &changes)), true);
    for _ in 0..3 {
        key(&mut app, "l");
    }
    let line35 = |context| {
        changed_lines(context, &changes)
            .lines()
            .position(|line| line == "-line35")
            .unwrap_or_default()
    };
    assert_eq!(
        selected(&app, PaneId::Main),
        Some((line35(3)..line35(3) + 1, LINE))
    );
    let row_on_screen = line35(3) - app.diffs.main().offset();
    for (keys, context) in [(&["}"][..], 4), (&["{", "{"][..], 2)] {
        let mut effects = Vec::new();
        for label in keys {
            effects = key(&mut app, label);
        }
        assert_eq!(
            shown_status(&app),
            Some(format!("Changed diff context size to {context}"))
        );
        assert!(
            effects.contains(&Effect::Core(Command::SetDiffSettings(DiffSettings {
                context: u32::try_from(context).unwrap_or(u32::MAX),
                ..DiffSettings::default()
            }))),
            "{effects:?}"
        );
        let request = render_into(&effects, PaneId::Main);
        assert_eq!(
            request.settings.context,
            u32::try_from(context).unwrap_or(u32::MAX)
        );
        rendered(
            &mut app,
            &request,
            0,
            text_rows(&changed_lines(context, &changes)),
            true,
        );
        let line = line35(context);
        assert_eq!(
            selected(&app, PaneId::Main),
            Some((line..line + 1, LINE)),
            "-line35 at {context}"
        );
        assert_eq!(
            app.diffs.main().offset(),
            line.saturating_sub(row_on_screen),
            "on the same row, as far as the top allows"
        );
    }
}

#[test]
fn shows_what_the_panel_that_takes_focus_has_selected() {
    let mut app = commits_panel(3);
    app.panels.branches_mut().items = vec![branch("main", true)];
    let log = render_into(&key(&mut app, "3"), PaneId::Main).source;
    assert!(matches!(log, Source::Log { .. }), "{log:?}");
    let commit = render_into(&key(&mut app, "4"), PaneId::Main).source;
    assert_eq!(commit, Source::Commit("c0".into()));
    key(&mut app, "2");
    assert_eq!(key(&mut app, "1"), [], "both show the files' changes");
}

#[test]
fn goes_through_the_logs_of_all_branches_until_another_panel_has_focus() {
    let mut app = commits_panel(3);
    let shown = |effects: &[Effect]| match render_into(effects, PaneId::Main).source {
        Source::AllBranchesLog(command) => command,
        source => panic!("{source:?}"),
    };
    app.config.git.all_branches_log_cmds = ["git one", "", "git two", "git one"]
        .map(String::from)
        .to_vec();
    key(&mut app, "1");
    assert!(app.diffs_files());
    for (pressed, command, title) in [
        ("a", "git one", "Log 1 of 2"),
        ("a", "git two", "Log 2 of 2"),
        ("a", "git one", "Log 1 of 2"),
        ("A", "git two", "Log 2 of 2"),
    ] {
        let effects = key(&mut app, pressed);
        assert_eq!(shown(&effects).as_deref(), Some(command));
        assert_eq!(app.pane_title(PaneId::Main), title);
    }
    app.show_selected_diff();
    let refreshed = pending_request(&app).source;
    assert_eq!(refreshed, Source::AllBranchesLog(Some("git two".into())));

    let effects = key(&mut app, "4");
    assert_eq!(
        render_into(&effects, PaneId::Main).source,
        Source::Commit("c0".into())
    );
    key(&mut app, "1");
    assert!(app.diffs_files(), "as before it was asked for");
    assert_eq!(
        shown(&key(&mut app, "a")).as_deref(),
        Some("git two"),
        "the last shown"
    );
}

#[test]
fn shows_its_own_log_of_all_branches_without_commands_for_one() {
    let mut app = commits_panel(3);
    key(&mut app, "1");
    let source = render_into(&key(&mut app, "a"), PaneId::Main).source;
    assert_eq!(source, Source::AllBranchesLog(None));
    assert_eq!(app.pane_title(PaneId::Main), "Log");
    assert_eq!(key(&mut app, "a"), [], "there is no other to show");
}

#[test]
fn shows_the_log_of_all_branches_in_place_of_changes() {
    let (mut app, _) = app_with(vec![file(b" M", "a")]);
    app.config.gui.status_panel_view = StatusPanelView::AllBranchesLog;
    let effects = key(&mut app, "1");
    let source = render_into(&effects, PaneId::Main).source;
    assert!(matches!(source, Source::AllBranchesLog(_)), "{source:?}");
    assert_eq!(app.pane_title(PaneId::Main), "Log");
    let effects = key(&mut app, "2");
    let source = render_into(&effects, PaneId::Main).source;
    assert_eq!(source, Source::Side(DiffSide::Unstaged));
}

#[test]
fn opens_the_diff_shown_in_the_diff_tool() {
    let opened = |app: &mut App| match &key(app, "<c-t>")[..] {
        [
            Effect::GiveTerminal(TerminalUser::DiffTool {
                source,
                paths,
                is_of_one_file,
            }),
        ] => (source.clone(), paths.to_vec(), *is_of_one_file),
        effects => panic!("{effects:?}"),
    };
    let (mut app, _) = app_with(vec![file(b"MM", "dir/both"), file(b"M ", "dir/staged")]);
    let staged = Source::Side(DiffSide::Staged);
    let unstaged = Source::Side(DiffSide::Unstaged);
    assert_eq!(
        opened(&mut app),
        (unstaged.clone(), vec!["dir".into()], false)
    );
    key(&mut app, "j");
    assert_eq!(opened(&mut app), (unstaged, vec!["dir/both".into()], true));
    key(&mut app, "j");
    assert_eq!(opened(&mut app), (staged, vec!["dir/staged".into()], true));

    let mut app = app_with_commits(3, Some(300));
    key(&mut app, "4");
    let commit = Source::Commit("c0".into());
    assert_eq!(opened(&mut app), (commit, vec![], false));

    let (mut app, _) = app_with(vec![]);
    assert_eq!(key(&mut app, "<c-t>"), []);
    assert!(app.notice.is_some());
}

#[test]
fn changes_how_alike_files_are_for_a_rename() {
    let mut app = focused_on(text_rows(&changed_lines(3, &[5])), true);
    let effects = key(&mut app, ")");
    assert_eq!(
        shown_status(&app).as_deref(),
        Some("Changed rename similarity threshold to 55%")
    );
    let settings = DiffSettings {
        rename_threshold: 55,
        ..DiffSettings::default()
    };
    assert!(effects.contains(&Effect::Core(Command::SetDiffSettings(settings))));
    assert_eq!(render_into(&effects, PaneId::Main).settings, settings);
    for (pressed, limit) in [(")", 100), ("(", 5)] {
        for _ in 0..30 {
            key(&mut app, pressed);
        }
        assert_eq!(app.config.git.rename_similarity_threshold, limit);
    }
}

#[test]
fn ignores_whitespace_and_shows_it_again() {
    let mut app = focused_on(text_rows(&changed_lines(3, &[5])), true);
    let effects = key(&mut app, "<c-w>");
    assert!(app.config.git.ignore_whitespace_in_diff_view);
    let settings = DiffSettings {
        ignore_whitespace: true,
        ..DiffSettings::default()
    };
    assert!(effects.contains(&Effect::Core(Command::SetDiffSettings(settings))));
    assert_eq!(render_into(&effects, PaneId::Main).settings, settings);
    key(&mut app, "<c-w>");
    assert!(!app.config.git.ignore_whitespace_in_diff_view);
}

#[test]
fn stages_nothing_without_context() {
    let mut app = diff_app(|config| config.git.diff_context_size = 0);
    let request = render_into(&key(&mut app, "0"), PaneId::Main);
    rendered(
        &mut app,
        &request,
        0,
        plain_rows(&forty_hunks(&[]), 0),
        true,
    );
    assert_eq!(key(&mut app, "<space>"), []);
    assert_eq!(
        app.notice.as_deref(),
        Some(
            "Staging or unstaging changes is not possible with a diff context size of 0. \
             Increase the context using '}'."
        )
    );
}

/// The popup's title and prompt, once the lines `effects` discard are found.
fn asked_to_discard(app: &mut App, effects: &[Effect]) -> (String, String) {
    let [Effect::Core(Command::Change(Change::Discard { op, accepted }))] = effects else {
        panic!("{effects:?}");
    };
    assert_eq!(accepted, &[]);
    app.update(Message::Core(Event::Discarded {
        op: op.clone(),
        result: Err(poorgit_core::LossFailure::Losing(vec![
            DiscardLoss::Lines {
                paths: vec!["file1".into()],
                patch: "the patch".into(),
            },
        ])),
    }));
    match app.popups.shown() {
        Some(Popup::Confirm { title, prompt, .. }) => (title.clone(), prompt.clone()),
        popup => panic!("{popup:?}"),
    }
}

#[test]
fn asks_then_discards_the_selected_line_and_carries_on_at_the_next_change() {
    let mut app = focused_on(text_rows(TWO_ADDITIONS_AND_A_CHANGE), true);
    let effects = key(&mut app, "d");
    assert!(
        matches!(
            &effects[..],
            [Effect::Core(Command::Change(Change::Discard { op: DiscardOp::Lines { files, ask: true }, .. }))]
                if files[0].lines == [ChangeLine { line: 2, deleted: false }]
                    && files[0].file.side == DiffSide::Unstaged
        ),
        "{effects:?}"
    );
    let (title, prompt) = asked_to_discard(&mut app, &effects);
    assert_eq!(title, "Discard lines");
    assert_eq!(
        prompt,
        "This discards the following for good. Are you sure?\n\n\
         - the selected lines of: file1"
    );
    assert_eq!(key(&mut app, "<esc>"), []);
    assert!(
        !app.diffs.is_carrying_on(),
        "what is selected can still be staged"
    );

    let effects = key(&mut app, "d");
    asked_to_discard(&mut app, &effects);
    let effects = key(&mut app, "<enter>");
    let [Effect::Core(Command::Change(Change::Discard { op, accepted }))] = &effects[..] else {
        panic!("{effects:?}");
    };
    assert_eq!(accepted.len(), 1);
    assert_eq!(key(&mut app, "d"), [], "the diff on screen is out of date");
    let discarded = Message::Core(Event::Discarded {
        op: op.clone(),
        result: Ok(()),
    });
    assert_eq!(app.update(discarded), []);
    let renders = snapshot(&mut app, vec![file(b" M", "file1")]);
    let left = TWO_ADDITIONS_AND_A_CHANGE
        .replace("+ADD1\n", "")
        .replace("+1,6", "+1,5")
        .replace("+9,4", "+8,4");
    let request = render_into(&renders, PaneId::Main);
    rendered(&mut app, &request, 0, text_rows(&left), true);
    assert_eq!(selected(&app, PaneId::Main), Some((6..7, LINE)), "+ADD2");
}

#[test]
fn discards_lines_without_asking_if_configured() {
    let mut app = focused_on(text_rows(TWO_ADDITIONS_AND_A_CHANGE), true);
    app.config.gui.skip_discard_change_warning = true;
    let effects = key(&mut app, "d");
    let [
        Effect::Core(Command::Change(Change::Discard {
            op: op @ DiscardOp::Lines { ask: false, .. },
            ..
        })),
    ] = &effects[..]
    else {
        panic!("{effects:?}");
    };
    app.update(Message::Core(Event::Discarded {
        op: op.clone(),
        result: Err(poorgit_core::LossFailure::Failed("it failed".into())),
    }));
    assert!(matches!(app.popups.shown(), Some(Popup::Alert { .. })));
    key(&mut app, "<esc>");
    assert!(matches!(
        key(&mut app, "<space>")[..],
        [Effect::Core(Command::Change(Change::Stage(_)))]
    ));
}

#[test]
fn stages_again_after_discarding_the_last_change() {
    let mut app = focused_on(text_rows(TWO_ADDITIONS_AND_A_CHANGE), true);
    app.config.gui.skip_discard_change_warning = true;
    let effects = key(&mut app, "d");
    let [Effect::Core(Command::Change(Change::Discard { op, .. }))] = &effects[..] else {
        panic!("{effects:?}");
    };
    app.update(Message::Core(Event::Discarded {
        op: op.clone(),
        result: Ok(()),
    }));
    snapshot(&mut app, Vec::new());
    let renders = snapshot(&mut app, vec![file(b" M", "file1")]);
    let diff = || text_rows(TWO_ADDITIONS_AND_A_CHANGE);
    rendered(
        &mut app,
        &render_into(&renders, PaneId::Main),
        0,
        diff(),
        true,
    );
    if !app.main_focused() {
        let effects = key(&mut app, "0");
        rendered(
            &mut app,
            &render_into(&effects, PaneId::Main),
            0,
            diff(),
            true,
        );
    }
    assert!(matches!(
        key(&mut app, "<space>")[..],
        [Effect::Core(Command::Change(Change::Stage(_)))]
    ));
}

#[test]
fn unstages_with_discards_key_in_the_staged_pane() {
    let (mut app, effects) = app_with(vec![file(b"M ", "file1")]);
    let diff = || text_rows(TWO_ADDITIONS_AND_A_CHANGE);
    rendered(
        &mut app,
        &render_into(&effects, PaneId::Secondary),
        0,
        diff(),
        true,
    );
    let effects = key(&mut app, "0");
    rendered(
        &mut app,
        &render_into(&effects, PaneId::Secondary),
        0,
        diff(),
        true,
    );
    assert_eq!(
        app.describe(Action::Diff(DiffAction::DiscardLines)),
        Some("Unstage")
    );
    let effects = key(&mut app, "d");
    assert!(
        matches!(&effects[..], [Effect::Core(Command::Change(Change::Stage(files)))] if files[0].file.side == DiffSide::Staged),
        "{effects:?}"
    );
}

#[test]
fn discards_no_lines_without_context() {
    let mut app = focused_on(text_rows(TWO_ADDITIONS_AND_A_CHANGE), true);
    app.config.git.diff_context_size = 0;
    assert_eq!(key(&mut app, "d"), []);
    assert!(
        app.notice
            .as_deref()
            .is_some_and(|notice| notice.starts_with("Discarding changes is not possible"))
    );
}

#[test]
fn stages_again_only_once_the_last_has_landed() {
    let mut app = diff_app(|_| {});
    let request = render_into(&key(&mut app, "0"), PaneId::Main);
    rendered(
        &mut app,
        &request,
        0,
        plain_rows(&forty_hunks(&[]), 0),
        true,
    );
    assert!(matches!(
        key(&mut app, "<space>")[..],
        [Effect::Core(Command::Change(Change::Stage(_)))]
    ));
    assert_eq!(
        key(&mut app, "<space>"),
        [],
        "the diff on screen is out of date"
    );
    app.update(Message::Core(Event::Staged(Err("it failed".into()))));
    assert_eq!(app.notice.as_deref(), Some("it failed"));
    assert!(matches!(
        key(&mut app, "<space>")[..],
        [Effect::Core(Command::Change(Change::Stage(_)))]
    ));
}

#[test]
fn reads_more_as_it_scrolls() {
    let (mut app, effects) = app_with(vec![file(b" M", "a")]);
    let request = render_request(&effects);
    let page = app.page(PaneId::Main);
    rendered(&mut app, &request, 0, rows(2 * page, "a"), false);
    let mut asked = Vec::new();
    for _ in 0..page {
        asked.extend(key(&mut app, "J"));
    }
    assert!(
        asked
            .iter()
            .any(|effect| matches!(effect, Effect::ReadRender { rows, .. } if *rows > 2 * page)),
        "{asked:?}"
    );
}

#[test]
fn reads_all_of_a_reviewed_files_diff_without_scrolling() {
    let mut app = app_with_review_files(&UNVIEWED);
    let request = app.diffs.main().latest_request().expect("a diff").clone();
    let mut height = 2 * app.page(PaneId::Main);
    let read = |app: &mut App, from, count| {
        app.update(Message::Rendered {
            pane: PaneId::Main,
            request: request.clone(),
            update: Ok(Update {
                from,
                rows: rows(count, "a"),
                images: Vec::new(),
                done: false,
            }),
        })
    };
    let mut effects = read(&mut app, 0, height);
    for _ in 0..3 {
        let [Effect::ReadRender { rows, .. }] = effects[..] else {
            panic!("{effects:?}");
        };
        assert!(rows > height);
        assert_eq!(
            read(&mut app, height, 1),
            [],
            "it asks again once it has them"
        );
        effects = read(&mut app, height + 1, rows - height - 1);
        height = rows;
    }
}

#[test]
fn counts_the_lines_of_a_reviewed_file() {
    let mut app = app_with_review_files(&UNVIEWED);
    let request = app.diffs.main().latest_request().expect("a diff").clone();
    let counted_diff = |request: &DiffRequest| CountedDiff {
        range: ("start".to_owned().into(), review_commits(7).head),
        ignore_whitespace: request.settings.ignore_whitespace,
        rename_threshold: request.settings.rename_threshold,
        hides_generated: request.generated.is_hidden(),
    };
    let diff = counted_diff(&request);
    assert_eq!(app.diffs.line_counts(PaneId::Main), None);
    let lines = |added, deleted| Some(LineCounts { added, deleted });
    let counted = |diff: &CountedDiff, added| {
        Message::Core(Event::LinesCounted {
            diff: diff.clone(),
            result: Ok(BTreeMap::from([
                ("src/a.rs".into(), lines(added, 1)),
                ("src/b.rs".into(), lines(10, 20)),
            ])),
        })
    };
    app.update(counted(&diff, 3));
    assert_eq!(app.diffs.line_counts(PaneId::Main), lines(3, 1));
    let effects = key(&mut app, "j");
    assert_eq!(selected_review_path(&app), "src/b.rs");
    assert_eq!(app.diffs.line_counts(PaneId::Main), lines(10, 20));
    let counts = |effects: &[Effect]| {
        (effects.iter()).any(|effect| matches!(effect, Effect::Core(Command::CountLines(_))))
    };
    assert!(!counts(&effects), "they are counted once for every file");

    assert!(counts(&key(&mut app, "<ctrl+w>")));
    app.update(counted(&diff, 3));
    assert_eq!(
        app.diffs.line_counts(PaneId::Main),
        None,
        "those with whitespace are out of date"
    );
    assert!(counts(&key(&mut app, "<ctrl+g>")), "with generated files");
}

#[test]
fn collapses_the_selected_directory() {
    let (mut app, _) = app_with(vec![file(b" M", "dir/a"), file(b" M", "b")]);
    key(&mut app, "j");
    key(&mut app, "j");
    assert_eq!(
        app.selected_node().map(|node| node.path().to_string()),
        Some("dir".into())
    );
    assert_eq!(app.panels.files().tree.rows().len(), 4);
    key(&mut app, "<enter>");
    assert_eq!(app.panels.files().tree.rows().len(), 3);
}

/// The renderer the effects render with: `Some(index)`, or `None` for git's own diff.
fn rendered_with(effects: &[Effect]) -> Option<usize> {
    render_request(effects).renderer
}

#[test]
fn has_nothing_to_cycle_to_with_one_renderer() {
    let mut app = app_with_renderers(
        vec![diff_renderer("", DiffRendererKind::StdinFilter, "cat")],
        "",
        &[false],
    );
    assert_eq!(renders(&key(&mut app, "|")), []);
    assert_eq!(
        shown_status(&app).as_deref(),
        Some("No other diff renderers configured")
    );
}

fn opaque_then_conforming_then_git() -> Vec<DiffRenderer> {
    vec![
        diff_renderer("opaque", DiffRendererKind::ExtDiff, "seq 40"),
        diff_renderer("conforming", DiffRendererKind::StdinFilter, "cat"),
        diff_renderer("git", DiffRendererKind::RawGit, ""),
    ]
}

#[test]
fn cycles_on_from_the_focused_renderer_and_keeps_the_one_cycled_to() {
    let mut app = app_with_renderers(
        opaque_then_conforming_then_git(),
        "conforming",
        &[false, true, false],
    );
    assert_eq!(
        app.diffs
            .main()
            .pending_request()
            .map(|request| request.renderer),
        Some(Some(0))
    );
    assert_eq!(
        rendered_with(&key(&mut app, "0")),
        Some(1),
        "the focused renderer"
    );
    assert!(app.main_focused());
    assert_eq!(rendered_with(&key(&mut app, "|")), Some(2));
    assert_eq!(
        shown_status(&app).as_deref(),
        Some("Diff renderer: git (3 of 3)")
    );
    assert_eq!(
        rendered_with(&key(&mut app, "|")),
        None,
        "opaque can't be acted on, so git's own diff stands in"
    );
    assert_eq!(
        shown_status(&app).as_deref(),
        Some("Diff renderer: opaque (1 of 3)")
    );
    assert_eq!(rendered_with(&key(&mut app, "\\")), Some(2));
    key(&mut app, "<esc>");
    assert_eq!(
        app.diffs
            .main()
            .pending_request()
            .map(|request| request.renderer),
        Some(Some(2)),
        "git was chosen while focused, so it stays"
    );
    assert!(!app.main_focused());
}

#[test]
fn goes_back_to_the_browsing_renderer_when_leaving_the_main_pane() {
    let mut app = app_with_renderers(
        opaque_then_conforming_then_git(),
        "conforming",
        &[false, true, false],
    );
    key(&mut app, "0");
    assert_eq!(rendered_with(&key(&mut app, "<esc>")), Some(0));
}

#[test]
fn falls_back_to_gits_diff_when_the_focused_renderer_is_unsupported() {
    let mut app = app_with_renderers(
        vec![
            diff_renderer("opaque", DiffRendererKind::ExtDiff, "seq 40"),
            diff_renderer("numbered", DiffRendererKind::StdinFilter, "cat -n"),
        ],
        "numbered",
        &[false, false],
    );
    assert_eq!(rendered_with(&key(&mut app, "0")), None);
}

#[test]
fn falls_back_to_gits_diff_when_the_focused_renderer_is_unknown() {
    let mut app = app_with_renderers(
        vec![diff_renderer("opaque", DiffRendererKind::ExtDiff, "seq 40")],
        "nope",
        &[false],
    );
    assert_eq!(rendered_with(&key(&mut app, "0")), None);
}

#[test]
fn keeps_a_renderer_that_speaks_osc_1717_when_focused() {
    let mut app = app_with_renderers(opaque_then_conforming_then_git(), "", &[false, true, false]);
    key(&mut app, "|");
    assert_eq!(
        key(&mut app, "0"),
        [],
        "conforming can be acted on as it is"
    );
}

#[test]
fn quits() {
    use crate::task::EndIn;

    for (pressed, end_in) in [
        ("q", EndIn::OpenRepository),
        ("Q", EndIn::StartingDirectory),
    ] {
        let (mut app, _) = app_with(vec![]);
        key(&mut app, pressed);
        assert_eq!(app.quit, Some(end_in));
    }
}

const ENTITY: selection::Mode = selection::Mode::Hunk {
    user_enabled: true,
    blocks: Blocks::Entities,
};

#[test]
fn toggles_through_lines_units_and_entities_and_names_the_mode() {
    let mut app = entity_app(vec![file(b" M", "file1")], false, |config| {
        config.gui.use_hunk_mode_in_diff_view = false;
    });
    assert_eq!(app.select_mode_hint(), None, "until a pane is focused");
    key(&mut app, "0");
    assert_eq!(app.select_mode_hint(), Some("Selecting change units"));
    key(&mut app, "a");
    assert_eq!(selected(&app, PaneId::Main), Some((1..5, ENTITY)));
    assert_eq!(app.select_mode_hint(), Some("Selecting entities"));
    key(&mut app, "j");
    assert_eq!(selected(&app, PaneId::Main), Some((5..8, ENTITY)));
    key(&mut app, "k");
    assert_eq!(selected(&app, PaneId::Main), Some((1..5, ENTITY)));
    key(&mut app, "a");
    assert_eq!(selected(&app, PaneId::Main), Some((1..2, LINE)));
    assert_eq!(app.select_mode_hint(), Some("Selecting lines"));
    key(&mut app, "a");
    key(&mut app, "<esc>");
    assert_eq!(
        selected(&app, PaneId::Main),
        Some((2..3, LINE)),
        "escape ends the mode the user chose"
    );
}

#[test]
fn names_the_select_toggle_without_entities() {
    let mut app = diff_app(|_| {});
    key(&mut app, "0");
    assert_eq!(app.select_mode_hint(), Some("Select line-by-line"));
    key(&mut app, "a");
    assert_eq!(app.select_mode_hint(), Some("Select hunks"));
}

#[test]
fn grows_a_range_a_unit_at_a_time() {
    let mut app = entity_app(vec![file(b" M", "file1")], false, |_| {});
    key(&mut app, "0");
    key(&mut app, "<shift+down>");
    let by_unit = selection::Mode::Range {
        sticky: false,
        blocks: Some(Blocks::Hunks),
    };
    assert_eq!(selected(&app, PaneId::Main), Some((2..5, by_unit)));
    key(&mut app, "<shift+down>");
    assert_eq!(selected(&app, PaneId::Main), Some((2..8, by_unit)));
    key(&mut app, "j");
    assert_eq!(
        selected(&app, PaneId::Main),
        Some((3..4, LINE)),
        "a plain move ends it"
    );
}

#[test]
fn names_the_entity_of_the_selected_block_in_the_title() {
    let mut app = entity_app(vec![file(b" M", "file1")], true, |_| {});
    assert_eq!(app.pane_title(PaneId::Main), "Unstaged changes");
    key(&mut app, "0");
    assert_eq!(
        app.pane_title(PaneId::Main),
        "Unstaged changes · fmt::Display for Cart › early"
    );
    key(&mut app, "j");
    key(&mut app, "j");
    assert_eq!(app.pane_title(PaneId::Main), "Unstaged changes · late");
    key(&mut app, "a");
    assert_eq!(selected(&app, PaneId::Main), Some((5..8, ENTITY)));
    assert_eq!(app.pane_title(PaneId::Main), "Unstaged changes · late");
    key(&mut app, "a");
    assert_eq!(
        app.pane_title(PaneId::Main),
        "Unstaged changes",
        "a line names none"
    );
    key(&mut app, "a");
    key(&mut app, "<esc>");
    key(&mut app, "<esc>");
    assert!(!app.main_focused());
    assert_eq!(app.pane_title(PaneId::Main), "Unstaged changes");
}

#[test]
fn keeps_the_entity_mode_across_panes() {
    let mut app = entity_app(vec![file(b"MM", "file1")], false, |config| {
        config.gui.use_hunk_mode_in_diff_view = false;
    });
    key(&mut app, "0");
    key(&mut app, "a");
    key(&mut app, "<tab>");
    assert_eq!(app.focused_pane(), Some(PaneId::Secondary));
    assert_eq!(selected(&app, PaneId::Secondary), Some((1..5, ENTITY)));
    assert_eq!(app.select_mode_hint(), Some("Selecting entities"));
}

#[test]
fn carries_units_into_a_pane_without_entities() {
    let mut config = Config::default();
    config.gui.use_hunk_mode_in_diff_view = false;
    let mut app = configured_app(config);
    let effects = snapshot(&mut app, vec![file(b"MM", "file1")]);
    let main = render_into(&effects, PaneId::Main);
    rendered(&mut app, &main, 0, entity_rows(false), true);
    let secondary = render_into(&effects, PaneId::Secondary);
    rendered(
        &mut app,
        &secondary,
        0,
        plain_rows(&forty_hunks(&[]), 0),
        true,
    );
    key(&mut app, "0");
    key(&mut app, "a");
    key(&mut app, "<tab>");
    assert_eq!(selected(&app, PaneId::Secondary), Some((8..10, USER_HUNK)));
}

#[test]
fn keeps_a_unit_selected_across_a_refresh_rather_than_its_entitys_header() {
    let mut app = entity_app(vec![file(b" M", "file1")], false, |_| {});
    key(&mut app, "0");
    assert_eq!(selected(&app, PaneId::Main), Some((2..4, UNIT)));
    let request = pending_request(&app);
    rendered(&mut app, &request, 0, entity_rows(false), true);
    let request = refresh(&mut app);
    rendered(&mut app, &request, 0, entity_rows(false), true);
    assert_eq!(
        selected(&app, PaneId::Main),
        Some((2..4, UNIT)),
        "the header's span starts on +THREE's line"
    );
}

#[test]
fn keeps_a_unit_selected_across_a_refresh_when_its_entity_changes_only_it() {
    // As semdiff draws an entity with one changed line: the header's span is the unit's.
    let id = "file1::fn::f";
    let header = format!("1;s;;{id};file1");
    let unit = format!("1;s;1;{id};file1");
    let rows = || {
        rows_with_records(&[
            ("FILE file1", &["1;f;;;file1"]),
            ("ENTITY f", &[&header, "1;e;3-3;3-3;file1"]),
            ("  fn f() {", &[&header, "1;c;2;2;file1"]),
            ("~ THREE", &[&unit, "1;e;3-3;3-3;file1"]),
            ("  }", &[&header, "1;c;4;4;file1"]),
        ])
    };
    let mut app = entity_app_showing(vec![file(b" M", "file1")], rows(), |config| {
        config.gui.use_hunk_mode_in_diff_view = false;
    });
    key(&mut app, "0");
    assert_eq!(selected(&app, PaneId::Main), Some((3..4, UNIT)));
    let request = pending_request(&app);
    rendered(&mut app, &request, 0, rows(), true);
    let request = refresh(&mut app);
    rendered(&mut app, &request, 0, rows(), true);
    assert_eq!(selected(&app, PaneId::Main), Some((3..4, UNIT)));
}

/// Rows with these texts and OSC 1717 payloads.
fn rows_with_records(rows: &[(&str, &[&str])]) -> Vec<Row> {
    rows.iter()
        .map(|(text, payloads)| {
            let records = payloads
                .iter()
                .filter_map(|payload| osc1717e::parse(payload))
                .collect();
            text_row(text, records)
        })
        .collect()
}

fn file1_entity(side: DiffSide, entity: &str, units: &[u32]) -> EntityStaging {
    EntityStaging {
        file: PaneFile {
            path: "file1".into(),
            previous_path: None,
            side,
        },
        entity: entity.into(),
        units: units.to_vec(),
    }
}

fn stages(stagings: Vec<EntityStaging>) -> Vec<Effect> {
    vec![Effect::Core(Command::Change(Change::StageEntities {
        renderer: 0,
        stagings,
    }))]
}

const LATE: &str = "file1::fn::late";

#[test]
fn stages_the_selected_unit_or_entity_with_select() {
    let mut app = entity_app(vec![file(b" M", "file1")], false, |_| {});
    key(&mut app, "0");
    assert_eq!(
        key(&mut app, "<space>"),
        stages(vec![file1_entity(DiffSide::Unstaged, EARLY, &[1])])
    );
    let mut app = entity_app(vec![file(b" M", "file1")], false, |_| {});
    key(&mut app, "0");
    key(&mut app, "j");
    assert_eq!(
        key(&mut app, "<space>"),
        stages(vec![file1_entity(DiffSide::Unstaged, EARLY, &[2])]),
        "a `~` row alone"
    );
    let mut app = entity_app(vec![file(b" M", "file1")], false, |_| {});
    key(&mut app, "0");
    key(&mut app, "a");
    key(&mut app, "j");
    assert_eq!(
        key(&mut app, "<space>"),
        stages(vec![file1_entity(DiffSide::Unstaged, LATE, &[])])
    );
}

#[test]
fn stages_the_units_of_a_range() {
    let mut app = entity_app(vec![file(b" M", "file1")], false, |_| {});
    key(&mut app, "0");
    key(&mut app, "<shift+down>");
    assert_eq!(
        key(&mut app, "<space>"),
        stages(vec![file1_entity(DiffSide::Unstaged, EARLY, &[1, 2])])
    );
}

#[test]
fn stages_a_unit_whose_rows_are_apart_without_the_one_between() {
    let mut rows = entity_rows(false);
    rows.swap(3, 4);
    let mut app = entity_app_showing(vec![file(b" M", "file1")], rows, |_| {});
    key(&mut app, "0");
    assert_eq!(
        key(&mut app, "<space>"),
        stages(vec![file1_entity(DiffSide::Unstaged, EARLY, &[1])])
    );
}

#[test]
fn stages_an_entity_or_a_unit_of_the_selected_line() {
    let mut app = entity_app(vec![file(b" M", "file1")], false, |_| {});
    key(&mut app, "0");
    key(&mut app, "a");
    key(&mut app, "a");
    for _ in 0..5 {
        key(&mut app, "j");
    }
    assert_eq!(
        app.pane(PaneId::Main).selection().map(|s| s.cursor),
        Some(6)
    );
    assert_eq!(
        key(&mut app, "s"),
        stages(vec![file1_entity(DiffSide::Unstaged, LATE, &[])])
    );
    app.diffs.stop_carrying_on();
    assert_eq!(
        key(&mut app, "u"),
        stages(vec![file1_entity(DiffSide::Unstaged, LATE, &[1])])
    );
}

#[test]
fn unstages_from_the_staged_pane() {
    let mut app = entity_app(vec![file(b"MM", "file1")], false, |_| {});
    key(&mut app, "0");
    key(&mut app, "<tab>");
    assert_eq!(
        key(&mut app, "<space>"),
        stages(vec![file1_entity(DiffSide::Staged, EARLY, &[1])])
    );
    app.diffs.stop_carrying_on();
    assert_eq!(
        key(&mut app, "s"),
        stages(vec![file1_entity(DiffSide::Staged, EARLY, &[])])
    );
}

#[test]
fn stages_by_entity_with_only_an_entity_stage_command() {
    let mut app = entity_app(vec![file(b" M", "file1")], false, |config| {
        let renderer = &mut config.git.diff_renderers[0];
        renderer.entity_patch_command.clear();
        renderer.entity_stage_command = "stage {{ entity }}".into();
    });
    key(&mut app, "0");
    assert_eq!(
        key(&mut app, "s"),
        stages(vec![file1_entity(DiffSide::Unstaged, EARLY, &[])])
    );
}

#[test]
fn says_why_it_cant_stage_by_entity() {
    let mut app = entity_app(vec![file(b" M", "file1")], false, |config| {
        config.git.diff_renderers[0].entity_patch_command.clear();
    });
    key(&mut app, "0");
    assert_eq!(key(&mut app, "s"), []);
    assert_eq!(
        app.notice.as_deref(),
        Some("The diff renderer has no entityStageCommand or entityPatchCommand")
    );
    assert_eq!(key(&mut app, "u"), []);
    assert_eq!(
        app.notice.as_deref(),
        Some("The diff renderer has no entityStageCommand or entityPatchCommand")
    );
    assert!(
        matches!(
            key(&mut app, "<space>")[..],
            [Effect::Core(Command::Change(Change::Stage(_)))]
        ),
        "a unit is staged by its lines"
    );

    let mut app = entity_app(vec![file(b" M", "file1")], false, |_| {});
    key(&mut app, "0");
    key(&mut app, "a");
    key(&mut app, "a");
    assert_eq!(key(&mut app, "k"), [], "on the file's header");
    assert_eq!(key(&mut app, "s"), []);
    assert_eq!(
        app.notice.as_deref(),
        Some("The diff renderer doesn't say which entity the selected rows belong to")
    );
}

#[test]
fn shows_the_warnings_the_command_gave() {
    let mut app = entity_app(vec![file(b" M", "file1")], false, |_| {});
    let effects = app.update(Message::Core(Event::Staged(Ok(vec![
        "usesIntroduced: NINE is used by nothing staged".into(),
    ]))));
    assert!(
        matches!(effects[..], [Effect::ExpireStatus { .. }]),
        "{effects:?}"
    );
    assert_eq!(
        shown_status(&app).as_deref(),
        Some("usesIntroduced: NINE is used by nothing staged")
    );
}

#[test]
fn carries_on_at_the_next_unit_after_staging_one() {
    let early = |unit: &str, line: &str| -> [String; 2] {
        [format!("1;s;{unit};{EARLY_ENCODED};file1"), line.to_owned()]
    };
    const EARLY_ENCODED: &str = "file1::fn::early%3B1";
    let before = [
        ("FILE file1", vec!["1;f;;;file1".to_owned()]),
        ("ENTITY early", early("", "1;e;3-4;3-4;file1").to_vec()),
        ("~ THREE", early("1", "1;e;3-3;3-3;file1").to_vec()),
        ("-three", early("1", "1;d;3;3;file1").to_vec()),
        ("+THREE", early("1", "1;a;3;;file1").to_vec()),
        ("~ FOUR", early("2", "1;e;4-4;4-4;file1").to_vec()),
        (
            "ENTITY late",
            vec![format!("1;s;;{LATE};file1"), "1;e;9-9;9-9;file1".into()],
        ),
        (
            "-nine",
            vec![format!("1;s;1;{LATE};file1"), "1;d;9;9;file1".into()],
        ),
        (
            "+NINE",
            vec![format!("1;s;1;{LATE};file1"), "1;a;9;;file1".into()],
        ),
    ];
    let rows = |rows: &[(&str, Vec<String>)]| {
        let rows: Vec<(&str, Vec<&str>)> = rows
            .iter()
            .map(|(text, payloads)| (*text, payloads.iter().map(String::as_str).collect()))
            .collect();
        let rows: Vec<(&str, &[&str])> = rows
            .iter()
            .map(|(text, payloads)| (*text, &payloads[..]))
            .collect();
        rows_with_records(&rows)
    };
    let mut app = entity_app_showing(vec![file(b" M", "file1")], rows(&before), |config| {
        config.gui.use_hunk_mode_in_diff_view = false;
    });
    key(&mut app, "0");
    let request = pending_request(&app);
    rendered(&mut app, &request, 0, rows(&before), true);
    assert_eq!(selected(&app, PaneId::Main), Some((2..5, UNIT)));
    assert_eq!(
        key(&mut app, "u"),
        stages(vec![file1_entity(DiffSide::Unstaged, EARLY, &[1])])
    );
    app.update(Message::Core(Event::Staged(Ok(Vec::new()))));
    let request = refresh(&mut app);
    let after = [
        before[0].clone(),
        ("ENTITY early", early("", "1;e;4-4;4-4;file1").to_vec()),
        before[5].clone(),
        before[6].clone(),
        before[7].clone(),
        before[8].clone(),
    ];
    rendered(&mut app, &request, 0, rows(&after), true);
    assert_eq!(
        selected(&app, PaneId::Main),
        Some((2..3, UNIT)),
        "~ FOUR, the next unit"
    );
}

#[test]
fn stages_a_collapsed_entity_row_as_its_unit() {
    let rows = rows_with_records(&[
        ("a.ts · TypeScript · 1 entity", &["1;f;;;a.ts"]),
        ("", &[]),
        ("  ≈ t", &[]),
        ("", &[]),
        (
            "── a.ts › t L1–3 formatting only",
            &["1;s;1;a.ts::function::t;a.ts", "1;e;2-2;2-2;a.ts"],
        ),
    ]);
    let mut app = entity_app_showing(vec![file(b" M", "a.ts")], rows, |_| {});
    key(&mut app, "0");
    assert_eq!(selected(&app, PaneId::Main), Some((4..5, UNIT)));
    assert_eq!(
        key(&mut app, "<space>"),
        vec![Effect::Core(Command::Change(Change::StageEntities {
            renderer: 0,
            stagings: vec![EntityStaging {
                file: PaneFile {
                    path: "a.ts".into(),
                    previous_path: None,
                    side: DiffSide::Unstaged,
                },
                entity: "a.ts::function::t".into(),
                units: vec![1],
            }],
        }))]
    );
}

#[test]
fn stages_a_file_summary_of_no_entity_by_its_lines() {
    let rows = rows_with_records(&[
        ("FILE file1", &["1;f;;;file1"]),
        ("", &[]),
        (
            "SUMMARY formatting only",
            &["1;e;6-6;6-6;file1", "1;e;9-9;9-9;file1"],
        ),
    ]);
    let mut app = entity_app_showing(vec![file(b" M", "file1")], rows, |_| {});
    key(&mut app, "0");
    assert_eq!(selected(&app, PaneId::Main), Some((2..3, HUNK)));
    let effects = key(&mut app, "<space>");
    let [Effect::Core(Command::Change(Change::Stage(files)))] = &effects[..] else {
        panic!("expected its lines staged, got {effects:?}");
    };
    let change = |line, deleted| ChangeLine { line, deleted };
    assert_eq!(
        files[0].lines,
        [
            change(6, false),
            change(6, true),
            change(9, false),
            change(9, true)
        ]
    );
}

#[test]
fn sends_a_comment_on_the_selected_lines_to_an_agent() {
    let mut app = diff_app(|_| {});
    key(&mut app, "0");
    assert_eq!(key(&mut app, "t"), []);
    key(&mut app, "<ctrl+s>");
    assert_eq!(app.notice.as_deref(), Some("A comment needs some text"));
    type_text(&mut app, "why?");
    key(&mut app, "<enter>");
    type_text(&mut app, "really?");
    let effects = key(&mut app, "<ctrl+s>");
    let [
        Effect::Core(Command::Agent(AgentCommand::WriteComment {
            on: DiffSelection::Changes(files),
            text,
        })),
    ] = effects.as_slice()
    else {
        panic!("{effects:?}");
    };
    assert_eq!(text, "why?\nreally?");
    let [(file, lines)] = files.as_slice() else {
        panic!("{files:?}");
    };
    assert_eq!((file.side, lines.changes.len()), (DiffSide::Unstaged, 2));

    let comment = AgentComment {
        text: "why?".into(),
        workdir: "/repo".into(),
        of: "unstaged changes".into(),
        files: Vec::new(),
    };
    assert_eq!(
        app.update(Message::Core(Event::Agent(AgentEvent::CommentWritten(Ok(
            comment.clone()
        ))))),
        [Effect::Core(Command::Agent(AgentCommand::FindAgents))]
    );
    let agent = Agent {
        name: "fix the bug".into(),
        cwd: "/repo/src".into(),
        place: Place::Worktree,
        status: Some("busy".into()),
        via: Via::ClaudeInbox(7),
    };
    app.update(Message::Core(Event::Agent(AgentEvent::AgentsFound(
        Agents {
            in_repository: vec![agent.clone()],
            ..Agents::default()
        },
    ))));
    let send = key(&mut app, "<enter>");
    assert_eq!(
        send,
        [Effect::Core(Command::Agent(AgentCommand::SendComment {
            agent,
            comment: comment.clone()
        }))]
    );
    let failed = app.update(Message::Core(Event::Agent(AgentEvent::CommentSent {
        comment: comment.clone(),
        to: "fix the bug".into(),
        result: Err("gone".into()),
    })));
    assert!(
        failed.contains(&Effect::Core(Command::Agent(AgentCommand::FindAgents))),
        "offered again, not lost"
    );
    assert!(matches!(app.popups.shown(), Some(Popup::Alert { message, .. }) if message == "gone"));
}

fn agent_at(place: Place, name: &str, folder: &str, via: Via) -> Agent {
    Agent {
        name: name.into(),
        cwd: folder.into(),
        place,
        status: None,
        via,
    }
}

fn comment_why() -> AgentComment {
    AgentComment {
        text: "why?".into(),
        workdir: "/repo".into(),
        of: "unstaged changes".into(),
        files: Vec::new(),
    }
}

#[test]
fn selects_no_agent_that_is_outside_the_repository() {
    let mut app = diff_app(|_| {});
    let other = agent_at(Place::Elsewhere, "other", "/other", Via::ClaudeInbox(8));
    let beside = agent_at(Place::Nearby, "beside", "/own/beside", Via::ClaudeInbox(7));
    let found = Agents {
        nearby: vec![beside],
        elsewhere: vec![other.clone()],
        problems: vec!["Couldn't look in tmux".into()],
        ..Agents::default()
    };
    app.find_agents(comment_why());
    app.update(Message::Core(Event::Agent(AgentEvent::AgentsFound(
        found.clone(),
    ))));
    assert_eq!(
        menu_labels(&app),
        [
            (Some('y'), "Copy to clipboard".into()),
            (None, "beside in beside".into()),
            (Some('o'), "Agents in other folders (1)…".into()),
        ]
    );
    assert_eq!(app.notice.as_deref(), Some("Couldn't look in tmux"));
    assert!(matches!(
        key(&mut app, "<enter>")[..],
        [Effect::Copy { .. }]
    ));

    app.find_agents(comment_why());
    app.update(Message::Core(Event::Agent(AgentEvent::AgentsFound(found))));
    assert_eq!(key(&mut app, "o"), []);
    assert_eq!(menu_labels(&app), [(None, "other in other".into())]);
    assert_eq!(
        key(&mut app, "<enter>"),
        [Effect::Core(Command::Agent(AgentCommand::SendComment {
            agent: other,
            comment: comment_why()
        }))]
    );
}

#[test]
fn says_what_an_agent_is_doing_and_what_is_left_to_the_user() {
    let label = |agent| agent_item(agent, ELSEWHERE, comment_why()).label;
    let pasted = Via::Tmux { pane: "%1".into() };
    assert_eq!(
        label(agent_at(Place::Worktree, "agy", "/repo", pasted)),
        "agy (pasted, you press enter)"
    );
    let mut busy = agent_at(
        Place::OtherWorktree,
        &"long ".repeat(20),
        "/repo.fix",
        Via::ClaudeInbox(7),
    );
    busy.status = Some("busy".into());
    assert_eq!(
        label(busy),
        "long long long long long long long long… in repo.fix (busy)"
    );
}

#[test]
fn keeps_a_comment_until_an_agent_has_it() {
    let mut app = diff_app(|_| {});
    let typed = |app: &App| text_box(app).input.text().to_owned();
    key(&mut app, "0");
    key(&mut app, "t");
    type_text(&mut app, "why?");
    key(&mut app, "<esc>");
    key(&mut app, "t");
    assert_eq!(typed(&app), "why?", "kept when the box is closed");
    key(&mut app, "<ctrl+s>");
    app.update(Message::Core(Event::Agent(AgentEvent::CommentWritten(
        Err("changed since".into()),
    ))));
    assert_eq!(text_box(&app).failed.as_deref(), Some("changed since"));
    assert_eq!(typed(&app), "why?", "kept when it can't be written");
    key(&mut app, "<esc>");
    key(&mut app, "<right>");
    key(&mut app, "t");
    assert_eq!(typed(&app), "why?", "kept for other lines");
    key(&mut app, "<ctrl+s>");
    app.update(Message::Core(Event::Agent(AgentEvent::CommentSent {
        comment: comment_why(),
        to: "other".into(),
        result: Ok(Delivery::Sent),
    })));
    key(&mut app, "t");
    assert_eq!(typed(&app), "", "not once it is sent");
}

#[test]
fn commits_the_staged_files_with_the_message_typed() {
    let (mut app, _) = app_with(vec![file(b"A ", "myfile"), file(b"??", "other")]);
    assert_eq!(key(&mut app, "c"), []);
    type_text(&mut app, "my commit message q");
    assert_eq!(app.quit, None, "q is typed, not quitting");
    assert_eq!(
        key(&mut app, "<enter>"),
        [commit_effect("my commit message q", "", false)]
    );
    assert_eq!(app.popups.shown(), None);
    assert_eq!(
        app.update(Message::Core(Event::Committed {
            op: CommitOp::Commit {
                summary: String::new(),
                description: String::new(),
                skip_hooks: false,
            },
            result: Ok(()),
        })),
        []
    );
    key(&mut app, "c");
    assert_eq!(
        commit_popup(&app).map(CommitMessage::message),
        Some((String::new(), String::new())),
        "a commit that succeeded leaves nothing to preserve"
    );
}

#[test]
fn shows_the_selected_branchs_log() {
    let mut app = empty_app();
    app.update(Message::Core(Event::Refreshed(Ok(Box::new(Snapshot {
        branches: vec![branch("main", true), branch("feature", false)],
        remotes: vec![],
        ..empty_snapshot(vec![])
    })))));
    assert_eq!(
        log_render(&key(&mut app, "3")).as_deref(),
        Some("refs/heads/main")
    );
    assert_eq!(app.pane_title(PaneId::Main), "Log");
    assert_eq!(
        log_render(&key(&mut app, "j")).as_deref(),
        Some("refs/heads/feature")
    );
}

#[test]
fn pages_and_jumps_through_menus() {
    let mut app = commits_panel(3);
    key(&mut app, "@");
    let selected = |app: &App| match app.popups.shown() {
        Some(Popup::Menu(menu)) => Some(menu.items.list.selected),
        _ => None,
    };
    for (down, up) in [(".", ","), (">", "<"), ("<end>", "<home>")] {
        key(&mut app, down);
        assert_eq!(selected(&app), Some(1), "{down}");
        key(&mut app, up);
        assert_eq!(selected(&app), Some(0), "{up}");
    }
    key(&mut app, ">");
    app.update(Message::Resize {
        width: 80,
        height: 3,
    });
    key(&mut app, ",");
    assert_eq!(selected(&app), Some(0), "up, with no room for the items");

    let mut app = consumers_app("consumers");
    key(&mut app, "0");
    let effects = key(&mut app, "i");
    find_consumers(&mut app, &effects);
    let last = consumers_popup(&app).map(|popup| popup.items().len() - 1);
    key(&mut app, ">");
    assert_eq!(consumers_popup(&app).map(|popup| popup.selected), last);
    key(&mut app, ",");
    assert_eq!(consumers_popup(&app).map(|popup| popup.selected), Some(0));
}

#[test]
fn cycles_the_consumers_depth() {
    let mut app = consumers_app("consumers");
    key(&mut app, "0");
    let effects = key(&mut app, "i");
    find_consumers(&mut app, &effects);
    let mut depths = Vec::new();
    for _ in 0..3 {
        let effects = key(&mut app, "d");
        assert!(
            app.popups.shown().is_some(),
            "open until the next report comes"
        );
        depths.push(find_consumers(&mut app, &effects).depth);
        depths.push(consumers_popup(&app).map_or(9, |popup| popup.request.depth));
    }
    assert_eq!(depths, [2, 2, 0, 0, 1, 1]);
    assert_eq!(
        consumers_title(&app).as_deref(),
        Some("Consumers of Outer › early depth ≤ 1")
    );
    key(&mut app, "<esc>");
    assert_eq!(app.popups.shown(), None);
    assert!(app.main_focused(), "escape closes the popup alone");
}

#[test]
fn says_why_there_are_no_consumers_to_show() {
    let mut app = consumers_app("");
    key(&mut app, "0");
    assert_eq!(key(&mut app, "i"), []);
    assert_eq!(
        app.notice.as_deref(),
        Some("The diff renderer has no consumersCommand")
    );

    let mut app = consumers_app("consumers");
    key(&mut app, "0");
    let effects = key(&mut app, "i");
    let [Effect::Core(Command::FindConsumers(request))] = &effects[..] else {
        panic!("expected the consumers asked for, got {effects:?}");
    };
    app.update(Message::Core(Event::ConsumersFound {
        request: request.clone(),
        report: Err("The consumersCommand failed: no report for depth 7".into()),
    }));
    assert_eq!(
        app.notice.as_deref(),
        Some("The consumersCommand failed: no report for depth 7")
    );
    assert_eq!(app.popups.shown(), None);
    assert!(app.main_focused());
}

#[test]
fn squashes_into_the_commit_below_once_confirmed() {
    let mut app = commits_panel(3);
    assert_eq!(key(&mut app, "s"), []);
    assert_eq!(confirm_title(&app), Some("Squash"));
    assert_eq!(
        key(&mut app, "<enter>"),
        [edit(&["c0"], TodoCommand::Squash, "")]
    );
    assert_eq!(shown_status(&app).as_deref(), Some("Squashing"));
    let op = RebaseOp::Edit {
        hashes: vec!["c0".into()],
        command: TodoCommand::Squash,
        flag: String::new(),
    };
    let effects = app.update(Message::Core(Event::Rebased { op, result: Ok(()) }));
    assert_eq!(effects, []);
    assert_eq!(shown_status(&app), None);
}

#[test]
fn toggles_the_selected_lines_of_a_commits_file_and_marks_them() {
    let mut app = commit_files_app();
    let request = into_commit_file(&mut app, FILE1_DIFF);
    let effects = key(&mut app, "<space>");
    assert_eq!(patch_status(&app, "file1"), FileInPatch::Part);
    let narrower = render_into(&effects, PaneId::Main);
    assert_eq!(
        narrower.columns + layout::GUTTER_WIDTH,
        request.columns,
        "the diff makes room for the marks"
    );
    rendered(&mut app, &narrower, 0, text_rows(FILE1_DIFF), true);
    let marks = app.patch_marks(PaneId::Main, 0..9);
    assert_eq!(
        marks,
        Some(vec![
            false, false, false, false, false, false, true, true, false
        ]),
        "the hunk selected, -two and +TWO"
    );
}

/// Two entities of `length` rows below their headings, a file header above them and a blank row
/// between them. Every tenth row of an entity stands for lines left out, and names no entity.
fn long_entities(length: usize) -> Vec<Row> {
    let mut rows = vec![text_row("FILE", Vec::new())];
    for (name, first_line) in [("early", 1), ("late", 1001)] {
        let entity = format!("1;s;;file1::{name};file1");
        let heading = format!("1;b;file1::{name};{name};file1");
        rows.extend(rows_with_records(&[(
            &format!("HEADING {name}"),
            &[&entity, &heading],
        )]));
        for row in 0..length {
            let line = format!("1;a;{};;file1", first_line + row);
            let payloads = [entity.as_str(), line.as_str()];
            let payloads = if row % 10 == 0 {
                &[][..]
            } else {
                &payloads[..]
            };
            rows.extend(rows_with_records(&[(&format!("{name} {row}"), payloads)]));
        }
        rows.push(text_row("", Vec::new()));
    }
    rows
}

/// What the main pane shows on each of its rows.
fn on_screen(app: &App) -> Vec<String> {
    let page = app.page(PaneId::Main);
    (0..page)
        .map_while(|row| app.diffs.main().line_at(row, page))
        .map(|(row, _)| row.text.clone())
        .collect()
}

#[test]
fn keeps_the_heading_of_the_entity_at_the_top_in_view() {
    let mut app = focused_on(long_entities(60), true);
    // The file's header, `early`'s heading at 1 and rows from 2, a blank at 62, `late`'s heading.
    let scenarios = [
        ("at the top", 0, "FILE", "HEADING early"),
        ("the heading itself", 1, "HEADING early", "early 0"),
        ("over a row naming no entity", 2, "HEADING early", "early 1"),
        ("over the entity's rows", 30, "HEADING early", "early 29"),
        ("over its last row", 61, "HEADING early", ""),
        ("between entities", 62, "", "HEADING late"),
        ("the next heading", 63, "HEADING late", "late 0"),
        ("over the next one's rows", 70, "HEADING late", "late 7"),
    ];
    for (name, offset, first, second) in scenarios {
        app.diffs.main_mut().set_offset(offset);
        assert_eq!(on_screen(&app)[..2], [first, second], "{name}");
    }
    app.update(Message::Resize {
        width: 100,
        height: 5,
    });
    app.diffs.main_mut().set_offset(30);
    assert!(app.page(PaneId::Main) < 4);
    assert_eq!(on_screen(&app)[0], "early 28", "too few rows to spare one");
}

#[test]
fn keeps_the_selected_line_clear_of_a_pinned_heading() {
    let mut app = focused_on(long_entities(60), true);
    app.config.gui.scroll_off_margin = 0;
    let selected_text = |app: &App| {
        let cursor = app
            .diffs
            .main()
            .selection()
            .map(|selection| selection.cursor);
        cursor.and_then(|row| row_text(app, row)).expect("a line")
    };
    for (step, steps) in [("j", 125), ("k", 125), (".", 20), (",", 20)] {
        for _ in 0..steps {
            key(&mut app, step);
            let text = selected_text(&app);
            assert!(on_screen(&app).contains(&text), "{step} to {text}");
        }
    }
}

#[test]
fn pages_past_no_row_under_a_pinned_heading() {
    let rows = long_entities(60);
    let mut app = focused_on(rows.clone(), true);
    let all: HashSet<String> = rows.into_iter().map(|row| row.text).collect();
    for page_key in [".", ","] {
        let mut seen: HashSet<String> = on_screen(&app).into_iter().collect();
        for _ in 0..20 {
            key(&mut app, page_key);
            seen.extend(on_screen(&app));
        }
        let missed: Vec<_> = all.difference(&seen).collect();
        assert!(missed.is_empty(), "{page_key} missed {missed:?}");
    }
}

#[test]
fn goes_to_a_pinned_heading_that_is_clicked() {
    let mut app = focused_on(long_entities(60), true);
    app.diffs.main_mut().set_offset(30);
    let area = layout::inner(app.pane_area(PaneId::Main).expect("the main pane"));
    mouse(&mut app, Mouse::Click, area.x, area.y);
    assert_eq!(app.diffs.main().offset(), 1);
    assert_eq!(selected(&app, PaneId::Main), Some((1..2, LINE)));
    assert_eq!(on_screen(&app)[0], "HEADING early");
}

#[test]
fn drags_to_the_rows_in_view_rather_than_to_a_pinned_heading() {
    let mut app = focused_on(long_entities(60), true);
    app.diffs.main_mut().set_offset(30);
    let area = layout::inner(app.pane_area(PaneId::Main).expect("the main pane"));
    mouse(&mut app, Mouse::Click, area.x, area.y + 3);
    mouse(&mut app, Mouse::Drag, area.x, area.y);
    let (rows, _) = selected(&app, PaneId::Main).expect("a range");
    assert_eq!(rows, 31..34);
}

#[test]
fn reads_all_of_a_unit_taller_than_the_room_below_its_pinned_heading() {
    let page = focused_on(long_entities(60), true).page(PaneId::Main);
    for length in [page - 1, page, page + 1, 2 * page] {
        let header = "1;s;;file1::f;file1";
        let mut rows = rows_with_records(&[
            ("HEADING f", &[header, "1;b;file1::f;f;file1"]),
            ("  context", &[header, "1;c;1;1;file1"]),
        ]);
        for (unit, first_line, length) in [(1, 2, 1), (2, 1002, length), (3, 2002, length)] {
            for row in 0..length {
                let line = format!("1;a;{};;file1", first_line + row);
                let unit = format!("1;s;{unit};file1::f;file1");
                rows.extend(rows_with_records(&[(
                    &format!("+{}", first_line + row),
                    &[&unit, &line],
                )]));
            }
        }
        let all: HashSet<String> = rows.iter().map(|row| row.text.clone()).collect();
        let mut app = entity_app_showing(vec![file(b" M", "file1")], rows, |_| {});
        key(&mut app, "0");
        for step in ["j", "k"] {
            let mut seen: HashSet<String> = on_screen(&app).into_iter().collect();
            for _ in 0..12 {
                key(&mut app, step);
                seen.extend(on_screen(&app));
            }
            let mut missed: Vec<_> = all.difference(&seen).collect();
            missed.retain(|text| text.starts_with('+'));
            assert!(
                missed.is_empty(),
                "{step} by units of {length} missed {missed:?}"
            );
        }
    }
}
