use pretty_assertions::assert_eq;

use super::*;

use std::ops::Range;

use poorgit_agents::Place;
use poorgit_config::{EnlargedSideViewLocation, MainPanelSplitMode};
use poorgit_core::{CountedDiff, MoveTo, PaneFile};
use poorgit_diff::{ChangeLine, FileInPatch};
use poorgit_git::{
    Credential, Discards, FastForwardPreference, MergeVariant, TodoTarget, UpstreamStatus,
};
use poorgit_hosting::pull_request::{
    Remark, RemarkKind, Stack, StackEntry, StackMember, ThreadState, Threads, ViewedState,
};
use poorgit_renderer::Consumers;
use poorgit_term::Row;

use crate::consumers::ConsumersRequest;

pub fn file(status: &[u8; 2], path: &str) -> File {
    File {
        path: path.into(),
        previous_path: None,
        short_status: *status,
        conflict_marker_size: poorgit_git::MARKER_SIZE,
        is_generated: false,
    }
}

/// A refresh of a repository on `main`, which has nothing but `files` to show.
pub fn empty_snapshot(files: Vec<File>) -> Snapshot {
    Snapshot {
        head: Head::Branch("main".into()),
        files,
        pushes_to_current: false,
        updates_refs: false,
        stash: Vec::new(),
        reflog: Vec::new(),
        tags: Vec::new(),
        operation: None,
        rebased_branch: None,
        aborted_merge: None,
        worktrees: Vec::new(),
        submodules: Vec::new(),
        commits: GraphedCommits::default(),
        commit_limit: Some(300),
        branches: Vec::new(),
        remotes: Vec::new(),
    }
}

/// An app on a screen of 120 by 40, yet to read its repository.
pub fn empty_app() -> App {
    configured_app(Config::default())
}

pub fn configured_app(config: Config) -> App {
    let mut app = App::new("repo".into(), config, Background::Dark);
    app.update(Message::Resize {
        width: 120,
        height: 40,
    });
    app
}

fn app_with(files: Vec<File>) -> (App, Vec<Effect>) {
    let mut app = empty_app();
    let effects = app.update(Message::Core(Event::Refreshed(Ok(Box::new(
        empty_snapshot(files),
    )))));
    (app, effects)
}

/// Presses a key, once what opened unexpectedly has been shown long enough to read.
fn key(app: &mut App, label: &str) -> Vec<Effect> {
    without_heads(key_with_heads(app, label))
}

/// As `key`, keeping the `HEAD` that changes were planned on.
fn key_with_heads(app: &mut App, label: &str) -> Vec<Effect> {
    app.popups.read_all();
    key_at_once(app, label)
}

/// `effects` without the `HEAD` they were planned on, which few tests are about.
fn without_heads(mut effects: Vec<Effect>) -> Vec<Effect> {
    for effect in &mut effects {
        if let Effect::Core(Command::Change(
            Change::Rebase { head, .. }
            | Change::Undo { head, .. }
            | Change::Discard {
                op: DiscardOp::Reset(Reset::To { head, .. }),
                ..
            },
        )) = effect
        {
            *head = None;
        }
    }
    effects
}

fn key_at_once(app: &mut App, label: &str) -> Vec<Effect> {
    let key = Key::parse(label).unwrap_or_else(|| panic!("{label} isn't a key"));
    app.update(Message::Key(key))
}

/// The path and side of each render the effects start.
fn renders(effects: &[Effect]) -> Vec<(String, DiffSide)> {
    effects
        .iter()
        .filter_map(|effect| match effect {
            Effect::Render { request, .. } => Some((request.path.to_string(), side_of(request))),
            _ => None,
        })
        .collect()
}

fn side_of(request: &DiffRequest) -> DiffSide {
    match request.source {
        Source::Side(side) => side,
        Source::Commit(_)
        | Source::CommitFile { .. }
        | Source::CommitRange { .. }
        | Source::Log { .. }
        | Source::Stash(_) => {
            panic!("only the working tree's diff has sides")
        }
    }
}

fn diff_request(path: &str, side: DiffSide) -> (String, DiffSide) {
    (path.into(), side)
}

/// The request of the render the effects start.
fn render_request(effects: &[Effect]) -> DiffRequest {
    let renders: Vec<&DiffRequest> = effects
        .iter()
        .filter_map(|effect| match effect {
            Effect::Render { request, .. } => Some(request),
            _ => None,
        })
        .collect();
    match renders[..] {
        [request] => request.clone(),
        _ => panic!("expected a render, got {effects:?}"),
    }
}

impl App {
    /// The status shown on `item`.
    pub(super) fn operation_on(&self, item: &Item) -> Option<&str> {
        self.statuses.shown_on(item, std::time::Instant::now())
    }

    pub(super) fn branch_operation(&self, name: &str) -> Option<&str> {
        self.operation_on(&Item::Branch(name.to_owned()))
    }

    /// The status shown on the branch called `name` once what waits has waited for long.
    pub(super) fn branch_operation_later(&self, name: &str) -> Option<&str> {
        let later = std::time::Instant::now() + std::time::Duration::from_secs(1);
        let branch = Item::Branch(name.to_owned());
        self.statuses.shown_on(&branch, later)
    }
}

/// The status shown before the key hints.
fn shown_status(app: &App) -> Option<String> {
    let shown = app.statuses.shown(std::time::Instant::now());
    shown.map(|(message, _)| message.into_owned())
}

fn rows(count: usize, text: &str) -> Vec<Row> {
    vec![text_row(text, Vec::new()); count]
}

fn pane_of(request: &DiffRequest) -> PaneId {
    match request.source {
        Source::Side(DiffSide::Staged) => PaneId::Secondary,
        _ => PaneId::Main,
    }
}

fn rendered(app: &mut App, request: &DiffRequest, from: usize, rows: Vec<Row>, done: bool) {
    app.update(Message::Rendered {
        pane: pane_of(request),
        request: request.clone(),
        update: Ok(Update {
            from,
            rows,
            images: Vec::new(),
            done,
        }),
    });
}

fn shown_text(app: &App) -> Option<String> {
    let main = app.main.shown.as_ref()?;
    Some(main.diff.rows().first()?.text.clone())
}

#[test]
fn asks_for_the_first_files_diff_after_a_refresh() {
    let (_, effects) = app_with(vec![file(b" M", "a")]);
    assert_eq!(renders(&effects), [diff_request("a", DiffSide::Unstaged)]);
}

#[test]
fn diffs_staged_untracked_and_directory_changes() {
    let (mut app, _) = app_with(vec![file(b"M ", "dir/staged"), file(b"??", "untracked")]);
    assert_eq!(
        app.selected_node().map(|node| node.path().to_string()),
        Some(".".into())
    );
    assert_eq!(
        renders(&key(&mut app, "j")),
        [diff_request("dir", DiffSide::Staged)]
    );
    assert_eq!(
        renders(&key(&mut app, "j")),
        [diff_request("dir/staged", DiffSide::Staged)]
    );
    assert_eq!(
        renders(&key(&mut app, "j")),
        [diff_request("untracked", DiffSide::Untracked)]
    );
    assert_eq!(key(&mut app, "j"), [], "the last row stays selected");
}

#[test]
fn keeps_the_selected_path_when_switching_to_a_flat_list() {
    let (mut app, _) = app_with(vec![file(b"??", "a"), file(b" M", "dir/b")]);
    key(&mut app, "j");
    key(&mut app, "j");
    key(&mut app, "j");
    assert_eq!(
        app.selected_node().map(|node| node.path().to_string()),
        Some("dir/b".into())
    );
    key(&mut app, "`");
    assert_eq!(
        app.selected_node().map(|node| node.path().to_string()),
        Some("dir/b".into())
    );
}

fn mouse(app: &mut App, kind: Mouse, column: u16, row: u16) -> Vec<Effect> {
    app.update(Message::Mouse { kind, column, row })
}

/// The screen position of the files panel's `index`th visible row.
fn files_row(app: &App, index: u16) -> (u16, u16) {
    let inner = layout::inner(app.areas().panel(Panel::Files));
    (inner.x + 1, inner.y + index)
}

#[test]
fn selects_the_file_row_clicked() {
    let (mut app, _) = app_with(vec![file(b" M", "a"), file(b" M", "b")]);
    let (column, row) = files_row(&app, 2);
    assert_eq!(
        renders(&mouse(&mut app, Mouse::Click, column, row)),
        [diff_request("b", DiffSide::Unstaged)]
    );
    let (column, row) = files_row(&app, 7);
    assert_eq!(
        mouse(&mut app, Mouse::Click, column, row),
        [],
        "below the last row"
    );
    assert_eq!(app.files_list.selected, 2);
}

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
    assert!(app.main_focused);
    let (column, row) = files_row(&app, 0);
    mouse(&mut app, Mouse::Click, column, row);
    assert!(!app.main_focused);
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
            !app.main_focused,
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
fn drops_a_rendering_for_a_file_no_longer_selected() {
    let (mut app, effects) = app_with(vec![file(b" M", "a"), file(b" M", "b")]);
    let stale = render_request(&effects);
    key(&mut app, "j");
    rendered(&mut app, &stale, 0, rows(5, "a"), true);
    assert!(app.main.shown.is_none());
    assert!(
        app.main.pending_request().is_some(),
        "b's rendering is still awaited"
    );
}

#[test]
fn shows_a_rendering_once_it_fills_the_view() {
    let (mut app, effects) = app_with(vec![file(b" M", "a")]);
    let request = render_request(&effects);
    let page = app.page(PaneId::Main);
    rendered(&mut app, &request, 0, rows(page - 1, "a"), false);
    assert!(
        app.main.shown.is_none(),
        "too little to show without flashing"
    );
    rendered(&mut app, &request, page - 1, rows(1, "a"), false);
    assert_eq!(shown_text(&app), Some("a".into()));
    rendered(&mut app, &request, page, rows(3, "a"), true);
    assert_eq!(
        app.main.shown.as_ref().map(|main| main.diff.rows().len()),
        Some(page + 3)
    );
}

#[test]
fn keeps_its_place_when_the_same_diff_renders_again() {
    let (mut app, effects) = app_with(vec![file(b" M", "a"), file(b" M", "b")]);
    let request = render_request(&effects);
    rendered(&mut app, &request, 0, rows(200, "old"), true);
    key(&mut app, "J");
    let offset = app.main.offset;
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
        (shown_text(&app), app.main.offset),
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
    assert!(app.main.loading && app.main.shown.is_none());
    rendered(&mut app, &request, 0, rows(200, "b"), true);
    assert!(!app.main.loading);
    assert_eq!((shown_text(&app), app.main.offset), (Some("b".into()), 0));
}

/// `git diff` of a 400-line `file1` with every tenth line from the 5th uppercased: a header of
/// 4 rows, then 40 hunks of 9 rows, the 5th and 6th of each its deletion and addition. Each
/// row comes with the OSC 1717 record a renderer would give it. `staged` hunks are left out.
fn forty_hunks(staged: &[usize]) -> Vec<(String, String)> {
    let mut rows = vec![
        ("diff --git a/file1 b/file1".into(), "1;f;;;file1".into()),
        ("index 1111111..2222222 100644".into(), "1;f;;;file1".into()),
        ("--- a/file1".into(), "1;f;;;file1".into()),
        ("+++ b/file1".into(), "1;f;;;file1".into()),
    ];
    for hunk in (0..40).filter(|hunk| !staged.contains(hunk)) {
        let changed = 10 * hunk + 5;
        let first = changed - 3;
        rows.push((
            format!("@@ -{first},7 +{first},7 @@"),
            format!("1;h;{first};;file1"),
        ));
        for line in first..changed {
            rows.push((format!(" line{line:03}"), format!("1;c;{line};;file1")));
        }
        rows.push((
            format!("-line{changed:03}"),
            format!("1;d;{changed};{changed};file1"),
        ));
        rows.push((
            format!("+LINE{changed:03}"),
            format!("1;a;{changed};;file1"),
        ));
        for line in changed + 1..=changed + 3 {
            rows.push((format!(" line{line:03}"), format!("1;c;{line};;file1")));
        }
    }
    rows
}

fn text_row(text: &str, records: Vec<osc1717e::Record>) -> Row {
    let mut row = Row::from(text);
    row.records = records;
    row
}

/// Git's own diff, or a renderer passing it through, below `banner` rows of its own.
fn plain_rows(diff: &[(String, String)], banner: usize) -> Vec<Row> {
    let banner = (0..banner).map(|_| text_row("rendered for you", Vec::new()));
    banner
        .chain(diff.iter().map(|(text, _)| text_row(text, Vec::new())))
        .collect()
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

fn row_text(app: &App, row: usize) -> Option<String> {
    let main = app.main.shown.as_ref()?;
    Some(main.diff.rows().get(row)?.text.clone())
}

fn refresh(app: &mut App) -> DiffRequest {
    render_request(&app.update(Message::Core(Event::Refreshed(Ok(Box::new(
        empty_snapshot(vec![file(b" M", "file1")]),
    ))))))
}

fn pending_request(app: &App) -> DiffRequest {
    app.main
        .pending_request()
        .expect("a render under way")
        .clone()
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
    app.main.offset = 100;
    let middle = 100 + app.page(PaneId::Main) / 2;
    let line = row_text(&app, middle);

    let banner = render_request(&key(&mut app, "|"));
    rendered(&mut app, &banner, 0, plain_rows(&diff, 3), true);
    // The banner pushed the whole diff three rows down, and the view came along.
    assert_eq!(app.main.offset, 103);
    assert_eq!(row_text(&app, middle + 3), line);

    let plain = render_request(&key(&mut app, "|"));
    rendered(&mut app, &plain, 0, plain_rows(&diff, 0), true);
    assert_eq!(app.main.offset, 100);
}

#[test]
fn keeps_the_offset_when_the_rendering_cant_be_read() {
    let mut app = speaking_renderers();
    let diff = forty_hunks(&[]);
    let shown = pending_request(&app);
    rendered(&mut app, &shown, 0, plain_rows(&diff, 0), true);
    app.main.offset = 100;
    let mangled: Vec<(String, String)> = diff
        .iter()
        .map(|(text, record)| (format!("| {text}"), record.clone()))
        .collect();
    let opaque = render_request(&key(&mut app, "|"));
    rendered(&mut app, &opaque, 0, plain_rows(&mangled, 0), true);
    // Nothing in it can be matched with what was on screen, but the offset is still nearer
    // than the top.
    assert_eq!(app.main.offset, 100);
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
    app.main.offset = 100;
    let middle = 100 + app.page(PaneId::Main) / 2;
    let line = row_text(&app, middle);
    // The first hunk was staged elsewhere.
    let again = refresh(&mut app);
    rendered(&mut app, &again, 0, plain_rows(&forty_hunks(&[0]), 0), true);
    assert_eq!(app.main.offset, 91);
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
    app.main.offset = offset;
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
    assert_eq!(app.main.offset, offset - 9);
    assert_eq!(row_text(&app, 94).as_deref(), Some("@@ -112,7 +112,7 @@"));
}

/// Switches from a renderer stating its rows to one putting `banner` rows above them, at
/// offset 100, giving the re-render's request, the rows it was asked for, and its rows.
fn switch_to_banner(banner: usize) -> (App, DiffRequest, usize, Vec<Row>) {
    let mut app = speaking_renderers();
    let diff = forty_hunks(&[]);
    let shown = pending_request(&app);
    rendered(&mut app, &shown, 0, record_rows(&diff, 0), true);
    app.main.offset = 100;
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

fn read(app: &mut App, request: &DiffRequest, rows: &[Row], from: usize, to: usize) -> Vec<Effect> {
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
    assert_eq!(app.main.offset, 100, "still showing the previous rendering");
    assert!(app.main.pending_request().is_some());
    assert_eq!(read(&mut app, &banner, &rows, wanted, 2 * wanted), []);
    assert!(
        app.main.pending_request().is_none(),
        "shown before the render is done"
    );
    assert_eq!(app.main.offset, 100 + 2 * page);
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
    assert!(app.main.pending_request().is_some());
    let effects = read(&mut app, &banner, &rows, wanted, line + page);
    assert!(
        app.main.pending_request().is_none(),
        "shown before the render is done"
    );
    assert_eq!(app.main.offset, 100 + page);
    // And reads on ahead of the view, as scrolling there would.
    assert_eq!(
        effects,
        [Effect::ReadRender {
            pane: PaneId::Main,
            rows: 100 + 4 * page
        }]
    );
}

/// The request of the render the effects start into `pane`.
fn render_into(effects: &[Effect], pane: PaneId) -> DiffRequest {
    effects
        .iter()
        .find_map(|effect| match effect {
            Effect::Render {
                pane: into,
                request,
                ..
            } if *into == pane => Some(request.clone()),
            _ => None,
        })
        .unwrap_or_else(|| panic!("expected a render into {pane:?}, got {effects:?}"))
}

fn snapshot(app: &mut App, files: Vec<File>) -> Vec<Effect> {
    app.update(Message::Core(Event::Refreshed(Ok(Box::new(
        empty_snapshot(files),
    )))))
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
    assert_eq!((app.main.offset, app.secondary.offset), (0, 2));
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

/// A file with both sides, each rendered `rows` long, in `config`'s app.
fn rendered_both_sides(config: Config, rows_each: usize) -> App {
    let mut app = configured_app(config);
    let effects = snapshot(&mut app, vec![file(b"MM", "a")]);
    for pane in PaneId::ALL {
        rendered(
            &mut app,
            &render_into(&effects, pane),
            0,
            rows(rows_each, "row"),
            true,
        );
    }
    app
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
    assert_eq!(app.screen_mode, ScreenMode::Normal);
    key(&mut app, "+");
    assert_eq!(app.screen_mode, ScreenMode::Half);
    key(&mut app, "+");
    assert_eq!(app.screen_mode, ScreenMode::Full);
    key(&mut app, "+");
    assert_eq!(app.screen_mode, ScreenMode::Normal);
    key(&mut app, "_");
    assert_eq!(app.screen_mode, ScreenMode::Full);
}

#[test]
fn starts_in_the_configured_screen_mode() {
    let mut config = Config::default();
    config.gui.screen_mode = ScreenMode::Full;
    assert_eq!(configured_app(config).screen_mode, ScreenMode::Full);
}

/// The width and height of each side panel, and of the main window.
fn sizes(app: &App) -> ([(u16, u16); 5], (u16, u16)) {
    let areas = app.areas();
    let size = |area: Rect| (area.width, area.height);
    (
        Panel::ALL.map(|panel| size(areas.panel(panel))),
        size(areas.main),
    )
}

#[test]
fn enlarges_the_focused_side_panel() {
    let mut app = empty_app();
    assert_eq!(app.focused, Panel::Files);
    let hidden = (60, 0);
    key(&mut app, "+");
    let (panels, main) = sizes(&app);
    assert_eq!(panels, [hidden, (60, 39), hidden, hidden, hidden]);
    assert_eq!(main.0, 60, "half the width");
    key(&mut app, "+");
    let (panels, main) = sizes(&app);
    assert_eq!(panels[Panel::Files.index()], (120, 39));
    assert_eq!(main.0, 0, "the whole screen");
    key(&mut app, "+");
    let (panels, main) = sizes(&app);
    assert_eq!(panels[Panel::Files.index()].0, 40, "back to normal");
    assert_eq!(main.0, 80);
}

#[test]
fn puts_the_enlarged_side_panel_on_top_when_asked_to() {
    let mut config = Config::default();
    config.gui.enlarged_side_view_location = EnlargedSideViewLocation::Top;
    let mut app = configured_app(config);
    key(&mut app, "+");
    let areas = app.areas();
    assert_eq!(areas.panel(Panel::Files), Rect::new(0, 0, 120, 13));
    assert_eq!((areas.main.y, areas.main.width), (13, 120));
}

#[test]
fn enlarges_the_focused_diff() {
    let mut app = rendered_both_sides(Config::default(), 200);
    key(&mut app, "0");
    key(&mut app, "+");
    let (panels, main) = sizes(&app);
    assert!(panels.iter().all(|&(width, _)| width == 0), "{panels:?}");
    assert_eq!(main.0, 120);
    assert!(
        app.pane_area(PaneId::Main).is_some() && app.pane_area(PaneId::Secondary).is_some(),
        "both panes in half"
    );
    key(&mut app, "+");
    let section = Some(app.areas().main);
    assert_eq!(
        (
            app.pane_area(PaneId::Main),
            app.pane_area(PaneId::Secondary)
        ),
        (section, None),
        "the focused pane alone in full"
    );
    key(&mut app, "<tab>");
    assert_eq!(
        (
            app.pane_area(PaneId::Main),
            app.pane_area(PaneId::Secondary)
        ),
        (None, section)
    );
}

#[test]
fn keeps_the_focused_command_log_in_view() {
    let mut config = Config::default();
    config.gui.screen_mode = ScreenMode::Full;
    let mut app = configured_app(config);
    app.command_log.focused = true;
    let extras = app.areas().extras.map(|area| area.width);
    assert_eq!(extras, Some(120), "the main window, with the log in it");
}

#[test]
fn renders_the_diff_again_as_focus_moves_the_windows() {
    let mut config = Config::default();
    config.gui.screen_mode = ScreenMode::Half;
    let mut app = configured_app(config);
    snapshot(&mut app, vec![file(b" M", "a")]);
    key(&mut app, "@");
    let effects = key(&mut app, "f");
    assert!(app.command_log.focused);
    assert_eq!(renders(&effects), [], "the log hides the diff");
    let effects = key(&mut app, "<esc>");
    assert_eq!(renders(&effects), [], "back to the width it was");

    key(&mut app, "0");
    key(&mut app, "@");
    key(&mut app, "f");
    let effects = key(&mut app, "<esc>");
    let width = app
        .pane_area(PaneId::Main)
        .map(|area| layout::inner(area).width);
    assert_eq!(width, Some(58), "beside the files again");
    assert_eq!(Some(render_into(&effects, PaneId::Main).columns), width);
}

#[test]
fn renders_the_diff_again_at_its_new_width() {
    let (mut app, _) = app_with(vec![file(b"MM", "a")]);
    let effects = key(&mut app, "+");
    let width = app
        .pane_area(PaneId::Main)
        .map(|area| layout::inner(area).width);
    assert_eq!(Some(render_into(&effects, PaneId::Main).columns), width);
}

#[test]
fn splits_a_diff_with_one_side_when_asked_to() {
    let mut config = Config::default();
    config.gui.split_diff = SplitDiff::Always;
    let mut app = configured_app(config);
    let effects = snapshot(&mut app, vec![file(b" M", "a")]);
    let staged = render_into(&effects, PaneId::Secondary);
    rendered(&mut app, &staged, 0, Vec::new(), true);
    assert_eq!(
        app.pane_area(PaneId::Secondary).map(|area| area.height),
        Some(3),
        "an empty side fits a row and the frame"
    );
}

#[test]
fn tab_switches_between_the_shown_panes() {
    let (mut app, _) = app_with(vec![file(b"MM", "a")]);
    key(&mut app, "0");
    assert_eq!((app.main_focused, app.focused_pane), (true, PaneId::Main));
    key(&mut app, "<tab>");
    assert_eq!(app.focused_pane, PaneId::Secondary);
    assert_eq!(app.focused, Panel::Files, "not the next side panel");
    key(&mut app, "<tab>");
    assert_eq!(app.focused_pane, PaneId::Main);
    key(&mut app, "<esc>");
    assert!(!app.main_focused);

    let (mut app, _) = app_with(vec![file(b"M ", "a")]);
    key(&mut app, "0");
    assert_eq!(app.focused_pane, PaneId::Secondary, "the one shown");
    key(&mut app, "<tab>");
    assert_eq!(app.focused_pane, PaneId::Secondary, "no other to go to");
}

#[test]
fn enter_focuses_a_files_diff() {
    let (mut app, _) = app_with(vec![file(b" M", "a")]);
    key(&mut app, "<enter>");
    assert_eq!((app.main_focused, app.focused_pane), (true, PaneId::Main));

    let (mut app, _) = app_with(vec![file(b"M ", "a")]);
    key(&mut app, "<enter>");
    assert_eq!(
        (app.main_focused, app.focused_pane),
        (true, PaneId::Secondary),
        "the one shown"
    );
}

#[test]
fn focus_follows_into_the_pane_left_with_changes() {
    let (mut app, _) = app_with(vec![file(b"MM", "a")]);
    key(&mut app, "0");
    key(&mut app, "<tab>");
    // The staged changes were committed elsewhere.
    snapshot(&mut app, vec![file(b" M", "a")]);
    assert_eq!(app.focused_pane, PaneId::Main);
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
    assert_eq!(app.focused_pane, PaneId::Main);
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
    assert!(app.secondary.shown.is_none());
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
    assert_eq!((app.main.offset, app.secondary.offset), (0, 2));
    mouse(&mut app, Mouse::Click, column, row);
    assert_eq!(
        (app.main_focused, app.focused_pane),
        (true, PaneId::Secondary)
    );
}

/// An app showing git's diff of `forty_hunks` for a modified file, with `configure`'s config.
fn diff_app(configure: impl FnOnce(&mut Config)) -> App {
    let mut config = Config::default();
    configure(&mut config);
    let mut app = configured_app(config);
    let effects = snapshot(&mut app, vec![file(b" M", "file1")]);
    let request = render_into(&effects, PaneId::Main);
    rendered(
        &mut app,
        &request,
        0,
        plain_rows(&forty_hunks(&[]), 0),
        true,
    );
    app
}

fn selected(app: &App, pane: PaneId) -> Option<(Range<usize>, selection::Mode)> {
    let selection = app.pane(pane).selection?;
    Some((selection.rows(), selection.mode))
}

const HUNK: selection::Mode = selection::Mode::Hunk {
    user_enabled: false,
    blocks: Blocks::Hunks,
};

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
        !app.main_focused,
        "hunk mode by default takes no escape of its own"
    );
}

#[test]
fn selects_a_change_on_screen_without_scrolling() {
    let mut app = diff_app(|config| config.gui.use_hunk_mode_in_diff_view = false);
    app.main.offset = 100;
    key(&mut app, "0");
    // Hunk 11 starts on row 103; its deletion is the first change on screen.
    assert_eq!(selected(&app, PaneId::Main), Some((107..108, LINE)));
    assert_eq!(app.main.offset, 100);
    key(&mut app, "j");
    assert_eq!(selected(&app, PaneId::Main), Some((108..109, LINE)));
    key(&mut app, "<");
    assert_eq!(
        (selected(&app, PaneId::Main), app.main.offset),
        (Some((0..1, LINE)), 0)
    );
}

#[test]
fn scrolls_the_focused_diff_sideways_until_it_is_left() {
    let mut app = diff_app(|config| config.gui.wrap_lines_in_diff_view = false);
    app.main.shown.as_mut().expect("a diff").diff.rows_mut()[0] =
        Row::from("+".repeat(300).as_str());
    key(&mut app, "L");
    assert_eq!(app.main.left, 0, "from a side panel");
    key(&mut app, "0");
    let third = usize::from(app.diff_area(PaneId::Main).expect("a diff").width) / 3;
    let scrolled = |app: &mut App, expected: usize| {
        key(app, "L");
        key(app, "L");
        assert_eq!(app.main.left, expected);
    };
    scrolled(&mut app, 2 * third);
    key(&mut app, "j");
    key(&mut app, "H");
    assert_eq!(app.main.left, third, "moving the selection keeps it");
    key(&mut app, "H");
    key(&mut app, "H");
    assert_eq!(app.main.left, 0);
    scrolled(&mut app, 2 * third);
    key(&mut app, "<esc>");
    assert_eq!(app.main.left, 0);
}

#[test]
fn keeps_a_diff_scrolled_sideways_where_it_is_rendered_again() {
    let config = |config: &mut Config| config.gui.wrap_lines_in_diff_view = false;
    let long = "+".to_owned() + &"long ".repeat(60);
    for (text, left) in [(long.as_str(), 50), ("+short", 0)] {
        let mut app = diff_app(config);
        key(&mut app, "0");
        app.main.left = 50;
        let effects = key(&mut app, "}");
        rendered(
            &mut app,
            &render_into(&effects, PaneId::Main),
            0,
            text_rows(text),
            true,
        );
        assert_eq!(app.main.left, left);
    }
}

#[test]
fn scrolls_sideways_no_further_than_a_diffs_widest_row() {
    let mut app = diff_app(|config| config.gui.wrap_lines_in_diff_view = false);
    key(&mut app, "0");
    let request = app
        .main
        .shown
        .as_ref()
        .expect("a diff")
        .diff
        .request
        .clone();
    let wider = usize::from(request.columns) + 10;
    rendered(&mut app, &request, 0, text_rows(&"+".repeat(wider)), true);
    key(&mut app, "L");
    key(&mut app, "L");
    assert_eq!(app.main.left, 10);
}

#[test]
fn does_not_scroll_a_wrapped_diff_sideways() {
    let mut app = diff_app(|_| {});
    key(&mut app, "0");
    key(&mut app, "L");
    assert_eq!(app.main.left, 0);
}

#[test]
fn opens_a_link_scrolled_sideways() {
    let mut app = diff_app(|config| config.gui.wrap_lines_in_diff_view = false);
    key(&mut app, "0");
    app.main.left = 10;
    let shown = app.main.shown.as_mut().expect("a diff");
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
    assert!(app.main_focused);
    assert_eq!(app.escape_hint(), Some("Exit back to side panel"));
    key(&mut app, "<esc>");
    assert!(!app.main_focused);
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
    assert!(app.main_focused, "escape ends the range first");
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
    assert_eq!(app.focused_pane, PaneId::Secondary);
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
        app.main.offset
    };
    assert_eq!(offset_after(&mut app, "."), page - 1);
    assert_eq!(offset_after(&mut app, ","), 0);
    key(&mut app, ">");
    let request = app
        .main
        .shown
        .as_ref()
        .expect("a diff")
        .diff
        .request
        .clone();
    rendered(&mut app, &request, 100, rows(200), true);
    assert_eq!(app.main.offset, 300 - page);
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
        let offset = app.main.offset;
        let request = app
            .main
            .shown
            .as_ref()
            .expect("a diff")
            .diff
            .request
            .clone();
        rendered(&mut app, &request, 100, rows(200), true);
        assert_eq!(app.main.offset, offset, "{scroll}");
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
    assert!(app.main_focused);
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
    assert_eq!(app.main.offset, 1);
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
    assert_eq!(app.main.offset, 1, "released, it stops");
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
    assert!(app.main.offset + app.page(PaneId::Main) > last, "in view");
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
    while app.main.offset + page < first.end {
        let before = app.main.offset;
        key(&mut app, "j");
        assert_eq!(selected(&app, PaneId::Main), Some((first.clone(), HUNK)));
        assert!((before + 1..=before + page / 2).contains(&app.main.offset));
        presses += 1;
    }
    assert!(presses > 1);
    assert_eq!(app.main.offset + page, first.end, "no further than its end");
    key(&mut app, "j");
    assert_eq!(selected(&app, PaneId::Main), Some((second.clone(), HUNK)));
    assert_eq!(app.main.offset, second.start, "from its start");

    key(&mut app, "k");
    assert_eq!(selected(&app, PaneId::Main), Some((first.clone(), HUNK)));
    assert_eq!(app.main.offset + page, first.end, "from its end");
    for _ in 0..presses {
        key(&mut app, "k");
    }
    assert_eq!(app.main.offset, first.start);

    key(&mut app, "l");
    assert_eq!(
        selected(&app, PaneId::Main),
        Some((second, HUNK)),
        "going by hunk leaves it at once"
    );
    app.main.offset = 0;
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

    app.main.offset = hunk.end - page;
    key(&mut app, "j");
    assert_eq!(app.main.offset, hunk.end - page, "at its end");
    app.main.offset = hunk.end - 1;
    key(&mut app, "j");
    assert_eq!(app.main.offset, hunk.end - 1, "scrolled past its end");
    app.main.offset = 0;
    key(&mut app, "k");
    assert_eq!(app.main.offset, 0, "with the header above it in view");
    app.main.offset = hunk.end;
    key(&mut app, "j");
    assert_eq!(app.main.offset, hunk.start, "back to it from out of view");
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
    let offset = app.main.offset;
    show_banner(&mut app);
    assert_eq!(selected(&app, PaneId::Main), Some((38..40, HUNK)));
    assert_eq!(app.main.offset, offset + 3);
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
    app.main.selection = Some(Selection::line(3));
    let cursor = |app: &App| app.main.selection.map(|selection| selection.cursor);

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
    app.main.offset = 100;
    show_banner(&mut app);
    assert_eq!(app.main.offset, 103, "the middle row kept its place");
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
    app.main.offset = 0;
    show_banner(&mut app);
    assert_eq!(app.main.offset, 3, "by the upper end");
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

fn text_rows(text: &str) -> Vec<Row> {
    text.lines()
        .map(|line| text_row(line, Vec::new()))
        .collect()
}

const TWO_ADDITIONS_AND_A_CHANGE: &str = "\
diff --git a/file1 b/file1
index 1111111..2222222 100644
--- a/file1
+++ b/file1
@@ -1,4 +1,6 @@
 one
+ADD1
+ADD2
 two
 three
 four
@@ -7,4 +9,4 @@
 seven
 eight
-nine
+NINE
 ten
";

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

/// The main pane focused on `rows` of a diff in line mode, its first change selected.
fn focused_on(rows: Vec<Row>, complete: bool) -> App {
    let mut config = Config::default();
    config.gui.use_hunk_mode_in_diff_view = false;
    let mut app = configured_app(config);
    let effects = snapshot(&mut app, vec![file(b" M", "file1")]);
    rendered(
        &mut app,
        &render_into(&effects, PaneId::Main),
        0,
        rows.clone(),
        complete,
    );
    // Focusing renders it again where the renderer may change.
    let effects = key(&mut app, "0");
    if let Some(request) = effects.iter().find_map(|effect| match effect {
        Effect::Render { request, .. } => Some(request.clone()),
        _ => None,
    }) {
        rendered(&mut app, &request, 0, rows, complete);
    }
    app
}

/// `text` as a terminal `columns` wide lays it out.
fn wrapped_rows(text: &str, columns: u16) -> Vec<Row> {
    let mut terminal =
        poorgit_term::DiffTerminal::new(columns, 4, true).expect("a terminal for the rows");
    terminal.write(text.as_bytes()).expect("written");
    terminal.read(true).expect("the rows").1
}

/// A diff of `lines` added lines, each of `words` four-letter words and its number.
fn added_prose(lines: usize, words: usize) -> String {
    let mut diff = format!(
        "diff --git a/file1 b/file1\n--- a/file1\n+++ b/file1\n@@ -1 +1,{} @@\n one\n",
        lines + 1
    );
    for line in 0..lines {
        diff.push_str(&format!("+{line:03}{}\n", " word".repeat(words)));
    }
    diff
}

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
        app.main.offset + page,
        6 + 3 * (down + 1 - 5),
        "all three rows of it at the bottom"
    );
    key(&mut app, ",");
    assert_eq!(selected(&app, PaneId::Main), Some((5..6, LINE)));
    key(&mut app, ">");
    assert_eq!(app.main.offset, 6 + 3 * 60 - page);
    let main = app.areas().main;
    mouse(&mut app, Mouse::ScrollUp, main.x + 2, main.y + 2);
    assert_eq!(app.main.offset, 6 + 3 * 60 - page - 2, "into a line");
}

#[test]
fn steps_with_lines_beyond_the_selection_in_view() {
    let offsets = |app: &mut App, label: &str, count: usize| -> Vec<usize> {
        (0..count)
            .map(|_| {
                key(app, label);
                app.main.offset
            })
            .collect()
    };
    let mut app = focused_on(wrapped_rows(&added_prose(60, 0), 40), true);
    let page = app.page(PaneId::Main);
    for _ in 0..page - 8 {
        key(&mut app, "j");
    }
    assert_eq!(app.main.selection.map(|at| at.cursor), Some(page - 3));
    assert_eq!(app.main.offset, 0);
    assert_eq!(offsets(&mut app, "j", 2), [1, 2]);
    assert_eq!(offsets(&mut app, "<s-down>", 2), [3, 4]);
    let bottom = 65 - page;
    assert_eq!(*offsets(&mut app, "j", 60).last().expect("steps"), bottom);
    let up = offsets(&mut app, "k", page - 1);
    assert_eq!(up[page - 4..], [bottom, bottom - 1, bottom - 2]);

    app.config.gui.scroll_off_behavior = poorgit_config::ScrollOffBehavior::Jump;
    key(&mut app, "<");
    assert_eq!(app.main.offset, 0);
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
    while app.main.selection.expect("a selection").rows().end + 3 <= page {
        key(&mut app, "j");
    }
    assert!(
        app.main.offset > 0,
        "stepping down in unit mode scrolls early to keep scrollOffMargin below"
    );
    let selected = app.main.selection.expect("a selection").rows();
    assert_eq!(
        app.main.offset + page - selected.end,
        3,
        "leaves scrollOffMargin rows below the selected unit"
    );

    // PrevHunk / NextHunk (`<left>` / `<right>`) honour scrollOffMargin too.
    let before_offset = app.main.offset;
    key(&mut app, "<right>");
    assert!(app.main.offset > before_offset);
    assert_eq!(
        app.main.offset + page - app.main.selection.expect("a selection").rows().end,
        3
    );

    // Step further down so there is room above to test upward scrollOffMargin.
    for _ in 0..5 {
        key(&mut app, "j");
    }
    while app.main.selection.expect("a selection").rows().start > app.main.offset + 3 {
        key(&mut app, "k");
    }
    key(&mut app, "k");
    assert_eq!(
        app.main.selection.expect("a selection").rows().start - app.main.offset,
        3,
        "leaves scrollOffMargin rows above the selected unit"
    );
    let before_offset = app.main.offset;
    key(&mut app, "<left>");
    assert!(app.main.offset < before_offset);
    assert_eq!(
        app.main.selection.expect("a selection").rows().start - app.main.offset,
        3
    );

    // Extending by block (`<s-up>`) keeps scrollOffMargin above the moving end.
    let before_offset = app.main.offset;
    key(&mut app, "<s-up>");
    assert!(app.main.offset < before_offset);
    assert_eq!(
        app.main.selection.expect("a selection").rows().start - app.main.offset,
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
                let cursor = app.main.selection.expect("a selection").cursor;
                let row = app
                    .main
                    .shown
                    .as_ref()
                    .expect("a rendering")
                    .screen_rows(cursor..cursor + 1);
                let offset = app.main.offset;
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
    let height = app.main.shown.as_ref().map_or(0, |shown| shown.height());
    let mut seen = Vec::new();
    for (page_key, down) in [(".", true), (",", false)] {
        seen.clear();
        for _ in 0..height {
            let before = app.main.offset;
            key(&mut app, page_key);
            let (from, to) = if down {
                (before, app.main.offset)
            } else {
                (app.main.offset, before)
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
            app.main.offset.abs_diff(end) <= 4,
            "{page_key} to {} of {height}: {seen:?}",
            app.main.offset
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
        let shown = app.main.shown.as_ref().expect("a rendering");
        shown.top(25) - app.main.offset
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
        .main
        .shown
        .as_ref()
        .expect("a rendering")
        .diff
        .request
        .clone();
    let tall = selected(&app, PaneId::Main);
    assert_eq!(tall, Some((5..6, LINE)));
    key(&mut app, "l");
    key(&mut app, ".");
    let offset = app.main.offset;
    let more = [rows, text_rows(FILE1_DIFF)].concat();
    rendered(&mut app, &request, 0, more, true);
    assert_eq!(
        (selected(&app, PaneId::Main), app.main.offset),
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
    app.main.offset = 100;
    let mut top = |width, columns| {
        let effects = app.update(Message::Resize { width, height: 40 });
        let request = render_into(&effects, PaneId::Main);
        let rows = wrapped_rows(&log, columns);
        // As much of it as is asked for, until it is shown.
        let mut read = 0;
        while app.main.pending_request().is_some() {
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
        (app.main.offset, app.main.row_at(0))
    };
    assert_eq!(top(100, 20), (400, Some(100)), "on four rows each");
    assert_eq!(top(120, 80), (100, Some(100)));
}

#[test]
fn fills_the_pane_below_a_line_partly_scrolled_off() {
    let diff = added_prose(200, 12).replace("+030", &format!("+030{}", " word".repeat(90)));
    let mut app = focused_on(wrapped_rows(&diff, 80), true);
    app.main.selection = Some(Selection {
        cursor: 35,
        anchor: 35,
        mode: selection::Mode::Line,
    });
    app.main.offset = 35 + 5;
    let request = refresh(&mut app);
    for (from, row) in wrapped_rows(&diff, 40).into_iter().enumerate() {
        rendered(&mut app, &request, from, vec![row], false);
        if app.main.pending_request().is_none() {
            break;
        }
    }
    let shown = app.main.shown.as_ref().expect("a rendering");
    assert_eq!(app.main.offset, shown.top(35) + 5);
    let page = app.page(PaneId::Main);
    assert!(
        shown.height() >= app.main.offset + page,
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
    app.main.offset = 100;
    let again = refresh(&mut app);
    rendered(&mut app, &again, 0, wrapped_rows(&diff, 20), true);
    assert_eq!(app.main.offset, 100);
    let wider = refresh(&mut app);
    rendered(&mut app, &wider, 0, wrapped_rows(&diff, 80), true);
    let last = app.main.shown.as_ref().map(|shown| shown.height() - 1);
    assert_eq!(Some(app.main.offset), last, "as far as it goes");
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
        .main
        .shown
        .as_ref()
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
    assert!((app.main.offset..app.main.offset + page).contains(&file2));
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
        (app.main.offset, selected(&app, PaneId::Main)),
        (file2.min(diff.len() - page), Some((file2..file2 + 1, LINE))),
        "at the top, as far as the diff goes"
    );
    let offset = app.main.offset;
    key(&mut app, "n");
    assert_eq!(
        (app.main.offset, selected(&app, PaneId::Main)),
        (offset, Some((file3..file3 + 1, LINE))),
        "in view already, the view stays"
    );
    key(&mut app, "N");
    key(&mut app, "N");
    assert_eq!(
        (app.main.offset, selected(&app, PaneId::Main)),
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
    assert_eq!(app.focused_pane, PaneId::Secondary);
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
    let row_on_screen = line35(3) - app.main.offset;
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
            effects.contains(&Effect::Core(Command::SetDiffOptions {
                context: u32::try_from(context).unwrap_or(u32::MAX),
                ignore_whitespace: false,
            })),
            "{effects:?}"
        );
        let request = render_into(&effects, PaneId::Main);
        assert_eq!(request.context, u32::try_from(context).unwrap_or(u32::MAX));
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
            app.main.offset,
            line.saturating_sub(row_on_screen),
            "on the same row, as far as the top allows"
        );
    }
}

#[test]
fn ignores_whitespace_and_shows_it_again() {
    let mut app = focused_on(text_rows(&changed_lines(3, &[5])), true);
    let effects = key(&mut app, "<c-w>");
    assert!(app.config.git.ignore_whitespace_in_diff_view);
    assert!(effects.contains(&Effect::Core(Command::SetDiffOptions {
        context: 3,
        ignore_whitespace: true,
    })));
    assert!(render_into(&effects, PaneId::Main).ignore_whitespace);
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
        result: Ok(vec![DiscardLoss::Lines {
            paths: vec!["file1".into()],
            patch: "the patch".into(),
        }]),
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
        app.carry_on.is_none(),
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
        result: Ok(Vec::new()),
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
        result: Err("it failed".into()),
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
        result: Ok(Vec::new()),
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
    if !app.main_focused {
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
    assert_eq!(app.describe(Action::DiscardLines), Some("Unstage"));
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
    let request = app.main.latest_request().expect("a diff").clone();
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
    let request = app.main.latest_request().expect("a diff").clone();
    let counted_diff = |request: &DiffRequest| CountedDiff {
        range: ("start".to_owned().into(), review_commits(7).head),
        ignore_whitespace: request.ignore_whitespace,
        hides_generated: request.hides_generated.is_some(),
    };
    let diff = counted_diff(&request);
    assert_eq!(app.shown_line_counts(PaneId::Main), None);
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
    assert_eq!(app.shown_line_counts(PaneId::Main), lines(3, 1));
    let effects = key(&mut app, "j");
    assert_eq!(selected_review_path(&app), "src/b.rs");
    assert_eq!(app.shown_line_counts(PaneId::Main), lines(10, 20));
    let counts = |effects: &[Effect]| {
        (effects.iter()).any(|effect| matches!(effect, Effect::Core(Command::CountLines(_))))
    };
    assert!(!counts(&effects), "they are counted once for every file");

    assert!(counts(&key(&mut app, "<ctrl+w>")));
    app.update(counted(&diff, 3));
    assert_eq!(
        app.shown_line_counts(PaneId::Main),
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
    assert_eq!(app.files.rows().len(), 4);
    key(&mut app, "<enter>");
    assert_eq!(app.files.rows().len(), 3);
}

#[test]
fn moves_between_panels() {
    let (mut app, _) = app_with(vec![]);
    key(&mut app, "l");
    assert_eq!(app.focused, Panel::Branches);
    key(&mut app, "5");
    key(&mut app, "l");
    assert_eq!(app.focused, Panel::Status, "wraps around");
    key(&mut app, "h");
    assert_eq!(app.focused, Panel::Stash);
}

#[test]
fn follows_configured_keys() {
    let mut config = Config::default();
    config.keybinding.universal.next_item = Keybinding(Key::parse("n").into_iter().collect());
    let mut app = configured_app(config);
    app.update(Message::Core(Event::Refreshed(Ok(Box::new(
        empty_snapshot(vec![file(b" M", "a"), file(b" M", "b")]),
    )))));
    assert_eq!(key(&mut app, "j"), [], "j is no longer bound");
    assert_eq!(
        renders(&key(&mut app, "n")),
        [diff_request("a", DiffSide::Unstaged)]
    );
}

#[test]
fn keeps_file_keys_to_the_files_panel() {
    let (mut app, _) = app_with(vec![file(b" M", "dir/a")]);
    key(&mut app, "3");
    key(&mut app, "`");
    assert!(
        app.files.layout() == Layout::Tree,
        "` only toggles the tree in the files panel"
    );
}

fn diff_renderer(name: &str, kind: DiffRendererKind, command: &str) -> DiffRenderer {
    DiffRenderer {
        name: name.into(),
        kind,
        command: command.into(),
        ..DiffRenderer::default()
    }
}

/// An app whose renderers' probes have answered `speaks`, with a modified file selected.
fn app_with_renderers(renderers: Vec<DiffRenderer>, focused: &str, speaks: &[bool]) -> App {
    let mut config = Config::default();
    config.git.diff_renderers = renderers;
    config.git.focused_diff_renderer = focused.into();
    let mut app = configured_app(config);
    for (renderer, &speaks) in speaks.iter().enumerate() {
        app.update(Message::Core(Event::RendererProbed { renderer, speaks }));
    }
    app.update(Message::Core(Event::Refreshed(Ok(Box::new(
        empty_snapshot(vec![file(b" M", "file1")]),
    )))));
    app
}

/// The renderer the effects render with: `Some(index)`, or `None` for git's own diff.
fn rendered_with(effects: &[Effect]) -> Option<usize> {
    render_request(effects).renderer
}

#[test]
fn cycles_forwards_and_backwards_through_the_renderers() {
    let mut app = app_with_renderers(
        vec![
            diff_renderer("custom name", DiffRendererKind::StdinFilter, "cat"),
            diff_renderer("", DiffRendererKind::StdinFilter, "cat -n"),
            DiffRenderer {
                kind: DiffRendererKind::RawGit,
                args: vec!["--color-words".into()],
                ..DiffRenderer::default()
            },
            diff_renderer("", DiffRendererKind::RawGit, ""),
        ],
        "",
        &[],
    );
    let mut notices = Vec::new();
    for label in ["|", "|", "|", "|", "\\", "\\"] {
        key(&mut app, label);
        notices.extend(shown_status(&app));
    }
    assert_eq!(
        notices,
        [
            "Diff renderer: cat (2 of 4)",
            "Diff renderer: --color-words (3 of 4)",
            "Diff renderer: (default) (4 of 4)",
            "Diff renderer: custom name (1 of 4)",
            "Diff renderer: (default) (4 of 4)",
            "Diff renderer: --color-words (3 of 4)",
        ]
    );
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
        app.main.pending_request().map(|request| request.renderer),
        Some(Some(0))
    );
    assert_eq!(
        rendered_with(&key(&mut app, "0")),
        Some(1),
        "the focused renderer"
    );
    assert!(app.main_focused);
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
        app.main.pending_request().map(|request| request.renderer),
        Some(Some(2)),
        "git was chosen while focused, so it stays"
    );
    assert!(!app.main_focused);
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
    let (mut app, _) = app_with(vec![]);
    key(&mut app, "q");
    assert!(app.quit);
}

/// The fork's renderer for selecting units and entities: file1's `early` entity, whose
/// unit 1 is a deletion and an addition and whose unit 2 is a `~` row alone, and its `late`
/// entity, of one unit. Its id has a `;` in it, percent-encoded. `breadcrumbs` adds the `b`
/// records naming them, the first by a name holding the id's separator.
fn entity_rows(breadcrumbs: bool) -> Vec<Row> {
    let early = "file1::fn::early%3B1";
    let late = "file1::fn::late";
    let header = |id: &str, name: &str| {
        let mut payloads = vec![format!("1;s;;{id};file1")];
        if breadcrumbs {
            payloads.push(format!("1;b;{id};{name};file1"));
        }
        payloads
    };
    let early_header = header(early, "fmt::Display for Cart %E2%80%BA early");
    let late_header = header(late, "late");
    let in_unit =
        |id: &str, unit: u32, line: &str| vec![format!("1;s;{unit};{id};file1"), line.to_owned()];
    let rows: [(&str, Vec<String>); 8] = [
        ("FILE file1", vec!["1;f;;;file1".to_owned()]),
        (
            "ENTITY early",
            [early_header, vec!["1;e;3-4;3-4;file1".to_owned()]].concat(),
        ),
        ("-three", in_unit(early, 1, "1;d;3;3;file1")),
        ("+THREE", in_unit(early, 1, "1;a;3;;file1")),
        ("~ FOUR", in_unit(early, 2, "1;e;4-4;4-4;file1")),
        (
            "ENTITY late",
            [late_header, vec!["1;e;9-9;9-9;file1".to_owned()]].concat(),
        ),
        ("-nine", in_unit(late, 1, "1;d;9;9;file1")),
        ("+NINE", in_unit(late, 1, "1;a;9;;file1")),
    ];
    rows.into_iter()
        .map(|(text, payloads)| {
            let records = payloads
                .iter()
                .filter_map(|payload| osc1717e::parse(payload))
                .collect();
            text_row(text, records)
        })
        .collect()
}

/// An app showing `entity_rows` in the panes of `files`'s first, drawn by a renderer with an
/// `entityPatchCommand`, with `configure`'s config.
fn entity_app(files: Vec<File>, breadcrumbs: bool, configure: impl FnOnce(&mut Config)) -> App {
    entity_app_showing(files, entity_rows(breadcrumbs), configure)
}

fn entity_app_showing(
    files: Vec<File>,
    rows: Vec<Row>,
    configure: impl FnOnce(&mut Config),
) -> App {
    let mut config = Config::default();
    config.git.diff_renderers = vec![DiffRenderer {
        command: "semdiff".into(),
        entity_patch_command: "patch {{ entity }}".into(),
        ..DiffRenderer::default()
    }];
    configure(&mut config);
    let mut app = configured_app(config);
    app.update(Message::Core(Event::RendererProbed {
        renderer: 0,
        speaks: true,
    }));
    let effects = snapshot(&mut app, files);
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
    app
}

const UNIT: selection::Mode = selection::Mode::Hunk {
    user_enabled: false,
    blocks: Blocks::Hunks,
};

const ENTITY: selection::Mode = selection::Mode::Hunk {
    user_enabled: true,
    blocks: Blocks::Entities,
};

#[test]
fn steps_by_change_unit_whatever_hunk_mode_is_configured() {
    for configured in [true, false] {
        let mut app = entity_app(vec![file(b" M", "file1")], false, |config| {
            config.gui.use_hunk_mode_in_diff_view = configured;
        });
        key(&mut app, "0");
        assert_eq!(selected(&app, PaneId::Main), Some((2..4, UNIT)));
        key(&mut app, "j");
        assert_eq!(
            selected(&app, PaneId::Main),
            Some((4..5, UNIT)),
            "a `~` row alone"
        );
        key(&mut app, "j");
        assert_eq!(selected(&app, PaneId::Main), Some((6..8, UNIT)));
        key(&mut app, "k");
        key(&mut app, "k");
        assert_eq!(selected(&app, PaneId::Main), Some((2..4, UNIT)));
    }
}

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
    assert!(!app.main_focused);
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
    assert_eq!(app.focused_pane, PaneId::Secondary);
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

const EARLY: &str = "file1::fn::early;1";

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
    assert_eq!(app.pane(PaneId::Main).selection.map(|s| s.cursor), Some(6));
    assert_eq!(
        key(&mut app, "s"),
        stages(vec![file1_entity(DiffSide::Unstaged, LATE, &[])])
    );
    app.carry_on = None;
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
    app.carry_on = None;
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

/// The fork's stand-in reports: at depth 1 an incomplete one with a possible caller, at
/// depth 2 a complete one, and for all depths one found by name.
fn type_text(app: &mut App, text: &str) {
    for character in text.chars() {
        app.update(Message::Key(Key::new(KeyCode::Char(character))));
    }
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
        Effect::Core(Command::WriteComment {
            on: CommentOn::Changes(files),
            text,
        }),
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
        app.update(Message::Core(Event::CommentWritten(Ok(comment.clone())))),
        [Effect::Core(Command::FindAgents)]
    );
    let agent = Agent {
        name: "fix the bug".into(),
        cwd: "/repo/src".into(),
        place: Place::Worktree,
        status: Some("busy".into()),
        via: Via::ClaudeInbox(7),
    };
    app.update(Message::Core(Event::AgentsFound(Agents {
        in_repository: vec![agent.clone()],
        ..Agents::default()
    })));
    let send = key(&mut app, "<enter>");
    assert_eq!(
        send,
        [Effect::Core(Command::SendComment {
            agent,
            comment: comment.clone()
        })]
    );
    let failed = app.update(Message::Core(Event::CommentSent {
        comment: comment.clone(),
        to: "fix the bug".into(),
        result: Err("gone".into()),
    }));
    assert!(
        failed.contains(&Effect::Core(Command::FindAgents)),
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
    app.update(Message::Core(Event::AgentsFound(found.clone())));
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
    app.update(Message::Core(Event::AgentsFound(found)));
    assert_eq!(key(&mut app, "o"), []);
    assert_eq!(menu_labels(&app), [(None, "other in other".into())]);
    assert_eq!(
        key(&mut app, "<enter>"),
        [Effect::Core(Command::SendComment {
            agent: other,
            comment: comment_why()
        })]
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
    app.update(Message::Core(Event::CommentWritten(Err(
        "changed since".into()
    ))));
    assert_eq!(text_box(&app).failed.as_deref(), Some("changed since"));
    assert_eq!(typed(&app), "why?", "kept when it can't be written");
    key(&mut app, "<esc>");
    key(&mut app, "<right>");
    key(&mut app, "t");
    assert_eq!(typed(&app), "why?", "kept for other lines");
    key(&mut app, "<ctrl+s>");
    app.update(Message::Core(Event::CommentSent {
        comment: comment_why(),
        to: "other".into(),
        result: Ok(Delivery::Sent),
    }));
    key(&mut app, "t");
    assert_eq!(typed(&app), "", "not once it is sent");
}

fn commit_popup(app: &App) -> Option<&CommitMessage> {
    match app.popups.shown() {
        Some(Popup::CommitMessage(popup)) => Some(popup),
        _ => None,
    }
}

fn commit_effect(summary: &str, description: &str, skip_hooks: bool) -> Effect {
    Effect::Core(Command::Change(Change::Commit(CommitOp::Commit {
        summary: summary.into(),
        description: description.into(),
        skip_hooks,
    })))
}

#[test]
fn commits_the_staged_files_with_the_message_typed() {
    let (mut app, _) = app_with(vec![file(b"A ", "myfile"), file(b"??", "other")]);
    assert_eq!(key(&mut app, "c"), []);
    type_text(&mut app, "my commit message q");
    assert!(!app.quit, "q is typed, not quitting");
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
fn commits_a_description_typed_after_toggling_focus() {
    let (mut app, _) = app_with(vec![file(b"M ", "a")]);
    key(&mut app, "c");
    type_text(&mut app, "summary");
    key(&mut app, "<tab>");
    type_text(&mut app, "line one");
    key(&mut app, "<enter>");
    type_text(&mut app, "line two");
    assert_eq!(
        key(&mut app, "<c-s>"),
        [commit_effect("summary", "line one\nline two", false)]
    );
}

#[test]
fn needs_a_summary_to_commit() {
    let (mut app, _) = app_with(vec![file(b"M ", "a")]);
    key(&mut app, "c");
    type_text(&mut app, "  ");
    assert_eq!(key(&mut app, "<enter>"), []);
    assert_eq!(
        app.notice.as_deref(),
        Some("You cannot commit without a commit message")
    );
    assert!(commit_popup(&app).is_some());
}

#[test]
fn skips_hooks_when_asked_to_or_by_the_summarys_prefix() {
    let (mut app, _) = app_with(vec![file(b"M ", "a")]);
    key(&mut app, "w");
    assert_eq!(
        commit_popup(&app).map(|popup| popup.summary.text()),
        Some("WIP"),
        "starts with git.skipHookPrefix"
    );
    type_text(&mut app, " try");
    assert_eq!(
        key(&mut app, "<enter>"),
        [commit_effect("WIP try", "", true)]
    );
    app.update(Message::Core(Event::Committed {
        op: CommitOp::Commit {
            summary: String::new(),
            description: String::new(),
            skip_hooks: false,
        },
        result: Ok(()),
    }));
    key(&mut app, "c");
    type_text(&mut app, "WIP again");
    assert_eq!(
        key(&mut app, "<enter>"),
        [commit_effect("WIP again", "", true)]
    );
}

#[test]
fn preserves_a_message_closed_without_committing() {
    let (mut app, _) = app_with(vec![file(b"M ", "a")]);
    key(&mut app, "c");
    type_text(&mut app, "kept");
    key(&mut app, "<esc>");
    assert_eq!(app.popups.shown(), None);
    key(&mut app, "w");
    assert_eq!(
        commit_popup(&app).map(|popup| popup.summary.text()),
        Some("kept"),
        "the preserved message rather than the prefix"
    );
    key(&mut app, "<enter>");
    app.update(Message::Core(Event::Committed {
        op: CommitOp::Commit {
            summary: String::new(),
            description: String::new(),
            skip_hooks: false,
        },
        result: Err("hook failed".into()),
    }));
    assert_eq!(
        app.popups.shown(),
        Some(&Popup::Alert {
            title: "Error".into(),
            message: "hook failed".into(),
            offset: 0
        })
    );
    key(&mut app, "<esc>");
    key(&mut app, "c");
    assert_eq!(
        commit_popup(&app).map(|popup| popup.summary.text()),
        Some("kept"),
        "a failed commit's message stays"
    );
}

#[test]
fn pastes_a_message_into_the_summary_and_description() {
    let (mut app, _) = app_with(vec![file(b"M ", "a")]);
    key(&mut app, "c");
    app.update(Message::Paste("subject\n\nbody".into()));
    assert_eq!(
        commit_popup(&app).map(CommitMessage::message),
        Some(("subject".into(), "body".into()))
    );
}

#[test]
fn offers_to_stage_everything_when_nothing_is_staged() {
    let (mut app, _) = app_with(vec![file(b" M", "a")]);
    key(&mut app, "c");
    assert!(matches!(app.popups.shown(), Some(Popup::Confirm { .. })));
    assert_eq!(
        key(&mut app, "<enter>"),
        [Effect::Core(Command::Change(Change::StageAll))]
    );
    assert_eq!(app.update(Message::Core(Event::StagedAll(Ok(())))), []);
    assert!(commit_popup(&app).is_some());
    assert_eq!(
        app.update(Message::Core(Event::StagedAll(Ok(())))),
        [],
        "asked for twice, the commit is started once"
    );

    let (mut app, _) = app_with(vec![file(b" M", "a")]);
    key(&mut app, "c");
    key(&mut app, "<esc>");
    assert_eq!(app.popups.shown(), None, "cancelled");

    let mut app = diff_app(|config| config.gui.skip_no_staged_files_warning = true);
    app.update(Message::Core(Event::Refreshed(Ok(Box::new(
        empty_snapshot(vec![file(b" M", "a")]),
    )))));
    app.update(Message::Key(
        Key::parse("<esc>").unwrap_or_else(|| panic!()),
    ));
    assert_eq!(
        key(&mut app, "C"),
        [Effect::Core(Command::Change(Change::StageAll))],
        "without asking"
    );
    assert_eq!(app.commit_once_staged, Some(Commit::InEditor));
}

fn asked(event: Event) -> Message {
    Message::Core(Event::Asked {
        question: 7,
        event: Box::new(event),
    })
}

fn answer(change: Option<Change>) -> Effect {
    Effect::Core(Command::Answer {
        question: 7,
        change,
    })
}

fn branch_not_found() -> Message {
    asked(Event::BranchDone {
        op: BranchOp::Checkout("new".into()),
        result: Err(BranchFailure::NotFound),
    })
}

#[test]
fn answers_the_question_that_a_popup_asks() {
    let mut app = app_with_branches();
    assert_eq!(app.update(branch_not_found()), [Effect::GiveTimeToRead(1)]);
    app.update(Message::PopupRead(1));
    assert_eq!(key(&mut app, "x"), [], "still asked");
    let base = app.branches.selected().and_then(Branch::revision);
    let create = Change::Branch(BranchOp::Create {
        name: "new".into(),
        base,
    });
    assert_eq!(key(&mut app, "<enter>"), [answer(Some(create))]);
    assert_eq!(key(&mut app, "<esc>"), [], "answered once");
}

#[test]
fn declines_a_question_whose_popup_closes_without_an_answer() {
    let mut app = app_with_branches();
    app.update(branch_not_found());
    app.update(Message::PopupRead(1));
    assert_eq!(key(&mut app, "<esc>"), [answer(None)]);

    let diverged = asked(Event::Synced {
        op: SyncOp::Pull {
            branch: "main".into(),
            upstream: None,
            reconcile: None,
        },
        result: Err(SyncFailure::Diverged),
    });
    app.update(diverged);
    app.update(Message::PopupRead(2));
    assert_eq!(
        key(&mut app, "j"),
        [],
        "a menu still asks with another item"
    );
    assert_eq!(key(&mut app, "<esc>"), [answer(None)]);
}

#[test]
fn goes_on_asking_a_question_as_its_popup_changes() {
    let mut app = app_with_branches();
    app.update(branch_not_found());
    let Some(Popup::Confirm { prompt, .. }) = app.popups.shown_mut() else {
        panic!("{:?}", app.popups.shown());
    };
    prompt.push_str(" Its remote has changed.");
    assert_eq!(app.update(Message::PopupRead(1)), [], "still asked");
    assert_eq!(key(&mut app, "<esc>"), [answer(None)]);
}

#[test]
fn asks_a_question_with_a_popup_shown_at_once() {
    let mut app = app_with_branches();
    app.popups.ask(7);
    app.confirm("Undo", "Undo?", Confirmed::CheckoutCommit("hash".into()));
    assert_eq!(app.update(Message::PopupRead(1)), [], "still asked");
    assert!(matches!(
        &key(&mut app, "<enter>")[..],
        [Effect::Core(Command::Answer {
            question: 7,
            change: Some(Change::Branch(_))
        })]
    ));
}

#[test]
fn declines_a_question_given_up_on_as_another_popup_is_confirmed() {
    let mut app = app_with_branches();
    app.confirm("Undo", "Undo?", Confirmed::CheckoutCommit("hash".into()));
    app.update(asked(Event::StashDone {
        op: StashOp::Apply("hash".into()),
        result: Ok(vec![DiscardLoss::Ignored(vec!["ignored".into()])]),
    }));
    app.head = Some(Head::Branch("other".into()));
    assert_eq!(
        key(&mut app, "<enter>"),
        [
            Effect::Core(Command::Change(Change::Branch(BranchOp::Checkout(
                "hash".into()
            )))),
            answer(None),
        ]
    );
}

#[test]
fn asks_a_question_once_the_popup_in_use_is_closed() {
    let mut app = app_with_branches();
    app.alert("something else".into());
    let losing = Event::StashDone {
        op: StashOp::Apply("hash".into()),
        result: Ok(vec![DiscardLoss::Ignored(vec!["ignored".into()])]),
    };
    assert_eq!(app.update(asked(losing)), [Effect::GiveTimeToRead(1)]);
    app.update(Message::PopupRead(1));
    assert_eq!(key(&mut app, "<esc>"), [Effect::GiveTimeToRead(2)]);
    app.update(Message::PopupRead(2));
    assert!(matches!(
        &key(&mut app, "<enter>")[..],
        [Effect::Core(Command::Answer {
            question: 7,
            change: Some(Change::Stash { .. })
        })]
    ));
}

#[test]
fn declines_a_question_that_it_does_not_ask() {
    let mut app = app_with_branches();
    let gone = asked(Event::Synced {
        op: SyncOp::Push {
            branch: "gone".into(),
            lease: None,
            target: PushTarget::New(NewUpstream {
                remote: "origin".into(),
                branch: "gone".into(),
            }),
        },
        result: Err(SyncFailure::Diverged),
    });
    assert_eq!(app.update(gone), [answer(None)]);
}

#[test]
fn lets_go_of_what_is_cancelled_and_says_so_after_why() {
    let mut app = app_with_branches();
    app.statuses.start(COMMITTING);
    app.sync(SyncOp::Fetch);
    app.start_on(DELETING, vec![Item::Tag("v1".into())]);
    app.alert("the checkout failed".into());
    app.update(Message::Core(Event::Cancelled(Cancelled {
        after: "Checkout branch topic".into(),
        by_user: false,
        changes: vec![
            Change::Commit(CommitOp::Commit {
                summary: "one".into(),
                description: String::new(),
                skip_hooks: false,
            }),
            Change::Sync(SyncOp::Fetch),
            Change::Tag(TagOp::Delete("v1".into())),
        ],
    })));
    assert!(!app.statuses.waiting());
    assert_eq!(alert_message(&app), Some("the checkout failed"));
    key(&mut app, "<esc>");
    assert_eq!(
        alert_message(&app),
        Some(
            "'Checkout branch topic' didn't succeed. What was queued after it and depends on it \
             was cancelled:\n\n- Commit \"one\"\n- Fetch\n- Delete local tag v1"
        )
    );
    assert_eq!(app.sync(SyncOp::Fetch).len(), 1, "another may start");
}

#[test]
fn says_there_is_nothing_to_commit() {
    let (mut app, _) = app_with(vec![]);
    assert_eq!(key(&mut app, "c"), []);
    assert_eq!(app.notice.as_deref(), Some("No files staged"));
}

#[test]
fn asks_before_amending() {
    let (mut app, _) = app_with(vec![file(b"M ", "a")]);
    assert_eq!(key(&mut app, "A"), []);
    assert!(matches!(
        app.popups.shown(),
        Some(Popup::Confirm { title, .. }) if title == "Amend last commit"
    ));
    assert_eq!(
        key(&mut app, "<enter>"),
        [Effect::Core(Command::Change(Change::Commit(
            CommitOp::Amend
        )))]
    );

    let mut config = Config::default();
    config.gui.skip_amend_warning = true;
    let mut app = configured_app(config);
    app.update(Message::Core(Event::Refreshed(Ok(Box::new(
        empty_snapshot(vec![file(b"M ", "a")]),
    )))));
    assert_eq!(
        key(&mut app, "A"),
        [Effect::Core(Command::Change(Change::Commit(
            CommitOp::Amend
        )))]
    );
}

#[test]
fn a_commit_finishing_leaves_an_amend_under_way() {
    let (mut app, _) = app_with(vec![file(b"M ", "a")]);
    key(&mut app, "A");
    assert_eq!(
        key(&mut app, "<enter>"),
        [Effect::Core(Command::Change(Change::Commit(
            CommitOp::Amend
        )))]
    );
    key(&mut app, "c");
    type_text(&mut app, "fix");
    assert_eq!(key(&mut app, "<enter>"), [commit_effect("fix", "", false)]);
    app.update(Message::Core(Event::Committed {
        op: CommitOp::Commit {
            summary: String::new(),
            description: String::new(),
            skip_hooks: false,
        },
        result: Ok(()),
    }));
    assert_eq!(shown_status(&app).as_deref(), Some(AMENDING));
}

#[test]
fn commits_from_the_diff_too() {
    let (mut app, _) = app_with(vec![file(b"M ", "a")]);
    key(&mut app, "0");
    assert!(app.main_focused);
    assert_eq!(
        key(&mut app, "C"),
        [Effect::Core(Command::Change(Change::Commit(
            CommitOp::InEditor
        )))]
    );
}

#[test]
fn scrolls_a_long_error_to_its_end_and_no_further() {
    let (mut app, _) = app_with(vec![file(b"M ", "a")]);
    let message: Vec<String> = (0..100).map(|line| format!("line {line}")).collect();
    app.update(Message::Core(Event::Committed {
        op: CommitOp::Commit {
            summary: String::new(),
            description: String::new(),
            skip_hooks: false,
        },
        result: Err(message.join("\n")),
    }));
    for _ in 0..200 {
        key(&mut app, "j");
    }
    let limit = message.len() - layout::popup_rows(app.body_area());
    assert!(limit > 0);
    assert!(matches!(app.popups.shown(), Some(Popup::Alert { offset, .. }) if *offset == limit));

    // A taller popup reaches the end sooner.
    let (width, height) = (app.width, app.height + 10);
    app.update(Message::Resize { width, height });
    key(&mut app, "k");
    let above = limit - 10 - 1;
    assert!(matches!(app.popups.shown(), Some(Popup::Alert { offset, .. }) if *offset == above));
}

fn git_commit(hash: &str, parents: &[&str]) -> GitCommit {
    GitCommit {
        hash: hash.into(),
        parents: parents.iter().map(|&parent| parent.to_owned()).collect(),
        author_name: "Author Name".into(),
        author_email: "author@example.com".into(),
        timestamp: 0,
        subject: format!("subject {hash}"),
        tags: Vec::new(),
        status: poorgit_git::CommitStatus::Pushed,
        action: None,
    }
}

fn app_with_commits(count: usize, commit_limit: Option<usize>) -> App {
    let commits: Vec<GitCommit> = (0..count)
        .map(|index| git_commit(&format!("c{index}"), &[&format!("c{}", index + 1)]))
        .collect();
    let mut app = empty_app();
    app.update(Message::Core(Event::Refreshed(Ok(Box::new(Snapshot {
        commits: commits.into(),
        commit_limit,
        ..empty_snapshot(vec![file(b"MM", "a")])
    })))));
    app
}

fn commit_render(effects: &[Effect]) -> Option<String> {
    effects.iter().find_map(|effect| match effect {
        Effect::Render {
            pane: PaneId::Main,
            request:
                DiffRequest {
                    source: Source::Commit(hash),
                    ..
                },
            ..
        } => Some(hash.clone()),
        _ => None,
    })
}

#[test]
fn shows_a_range_of_commits_as_one_diff() {
    let mut app = commits_panel(4);
    key(&mut app, "j");
    key(&mut app, "v");
    let range = |effects: &[Effect]| {
        effects.iter().find_map(|effect| match effect {
            Effect::Render {
                pane: PaneId::Main,
                request: DiffRequest { source, .. },
                ..
            } => Some(source.clone()),
            _ => None,
        })
    };
    assert_eq!(
        range(&key(&mut app, "j")),
        Some(Source::CommitRange {
            first: "c2".into(),
            parent: Some("c3".into()),
            last: "c1".into(),
        })
    );
    assert_eq!(
        range(&key(&mut app, "<s-up>")),
        Some(Source::Commit("c1".into())),
        "a range of one is one commit"
    );
    key(&mut app, "<s-up>");
    assert_eq!(
        commit_render(&key(&mut app, "<esc>")).as_deref(),
        Some("c0"),
        "one commit once the range ends"
    );
}

#[test]
fn shows_the_selected_commits_patch_alone() {
    let mut app = app_with_commits(3, Some(300));
    let effects = key(&mut app, "4");
    assert_eq!(commit_render(&effects).as_deref(), Some("c0"));
    assert!(
        effects.contains(&Effect::StopRender(PaneId::Secondary)),
        "the staged side goes"
    );
    assert!(!app.shows(PaneId::Secondary));
    assert_eq!(app.pane_title(PaneId::Main), "Patch");
    assert_eq!(commit_render(&key(&mut app, "j")).as_deref(), Some("c1"));
    assert_eq!(
        renders(&key(&mut app, "1")),
        [
            diff_request("a", DiffSide::Unstaged),
            diff_request("a", DiffSide::Staged)
        ],
        "the status panel shows the files again"
    );
}

#[test]
fn leaves_a_commits_patch_shown_through_a_refresh() {
    let mut app = app_with_commits(3, Some(300));
    let effects = key(&mut app, "4");
    let request = effects
        .iter()
        .find_map(|effect| match effect {
            Effect::Render { request, .. } => Some(request.clone()),
            _ => None,
        })
        .expect("the commit's patch renders");
    rendered(&mut app, &request, 0, rows(3, "patch"), true);
    let effects = app.update(Message::Core(Event::Refreshed(Ok(Box::new(Snapshot {
        commits: app.commits.listed.items.clone().into(),
        ..empty_snapshot(vec![file(b"MM", "a")])
    })))));
    assert_eq!(
        commit_render(&effects),
        None,
        "a commit's patch can't change"
    );
}

#[test]
fn goes_back_to_the_files_diff_from_the_commits_panel() {
    let mut app = app_with_commits(3, Some(300));
    key(&mut app, "4");
    let effects = key(&mut app, "2");
    assert_eq!(
        renders(&effects),
        [
            diff_request("a", DiffSide::Unstaged),
            diff_request("a", DiffSide::Staged)
        ]
    );
}

#[test]
fn neither_stages_nor_commits_from_a_commits_patch() {
    let mut app = app_with_commits(3, Some(300));
    key(&mut app, "4");
    key(&mut app, "0");
    assert!(app.main_focused);
    assert_eq!(key(&mut app, "<space>"), []);
    assert_eq!(key(&mut app, "c"), []);
    assert_eq!(app.popups.shown(), None);
}

#[test]
fn pages_and_jumps_through_side_panels() {
    let mut app = app_with_commits(100, None);
    key(&mut app, "4");
    let selected = |app: &mut App, label: &str| {
        key(app, label);
        app.commits.listed.list.selected
    };
    let height = app.panel_height(Panel::Commits);
    assert_eq!(selected(&mut app, "."), height - 1);
    assert_eq!(selected(&mut app, ","), 0);
    assert_eq!(selected(&mut app, "<end>"), 99);
    assert_eq!(selected(&mut app, "<home>"), 0);
    key(&mut app, "v");
    key(&mut app, ">");
    assert_eq!(app.commits.listed.list.selected_range(), 0..=99);
    key(&mut app, "<");
    assert_eq!(app.commits.listed.list.selected_range(), 0..=0);
}

#[test]
fn reads_every_commit_from_the_bottom_of_those_read() {
    let mut app = app_with_commits(300, Some(300));
    key(&mut app, "4");
    assert!(key(&mut app, ">").contains(&Effect::Core(Command::LoadAllCommits)));
    assert_eq!(app.commits.listed.list.selected, 299);
}

#[test]
fn stops_at_the_end_of_the_branch_before_the_bottom() {
    let mut app = app_with_commits(5, None);
    for commit in &mut app.commits.listed.items[3..] {
        commit.status = CommitStatus::Merged;
    }
    key(&mut app, "4");
    key(&mut app, ">");
    assert_eq!(app.commits.listed.list.selected, 2);
    key(&mut app, ">");
    assert_eq!(app.commits.listed.list.selected, 4);
}

#[test]
fn reads_every_commit_once_the_selection_nears_the_last_read() {
    let mut app = app_with_commits(300, Some(300));
    key(&mut app, "4");
    let mut loads = 0;
    for _ in 0..250 {
        loads += key(&mut app, "j")
            .iter()
            .filter(|effect| **effect == Effect::Core(Command::LoadAllCommits))
            .count();
    }
    assert_eq!(loads, 1);
    assert_eq!(app.commits.listed.list.selected, 250);
    let stale: Vec<GitCommit> = (0..300)
        .map(|index| git_commit(&format!("s{index}"), &[]))
        .collect();
    app.update(Message::Core(Event::Refreshed(Ok(Box::new(Snapshot {
        commits: stale.into(),
        ..empty_snapshot(vec![])
    })))));
    assert_eq!(
        app.commits
            .listed
            .items
            .first()
            .map(|commit| commit.hash.as_str()),
        Some("c0"),
        "a limited refresh started before asking for all is ignored"
    );
}

fn commit_file_render(effects: &[Effect]) -> Option<(String, Source)> {
    effects.iter().find_map(|effect| match effect {
        Effect::Render {
            pane: PaneId::Main,
            request,
            ..
        } => Some((request.path.to_string(), request.source.clone())),
        _ => None,
    })
}

#[test]
fn opens_a_commits_files_and_diffs_the_one_selected() {
    let mut app = app_with_commits(3, Some(300));
    key(&mut app, "4");
    key(&mut app, "j");
    assert_eq!(
        key(&mut app, "<enter>"),
        [Effect::Core(Command::LoadCommitFiles {
            id: 1,
            hash: "c1".into()
        })]
    );
    let effects = files_read(
        &mut app,
        "c1",
        Ok(changes(
            "c2",
            vec![file(b"M ", "dir/changed"), file(b"A ", "added")],
        )),
    );
    assert_eq!(app.panel_title(Panel::Commits), "Commit files");
    let in_c1 = Source::CommitFile {
        hash: "c1".into(),
        parent: Some("c2".into()),
    };
    assert_eq!(
        commit_file_render(&effects),
        Some((".".into(), in_c1.clone())),
        "the root first"
    );
    assert_eq!(
        commit_file_render(&key(&mut app, "j")),
        Some(("added".into(), in_c1.clone()))
    );
    assert_eq!(
        commit_file_render(&key(&mut app, "j")),
        Some(("dir".into(), in_c1))
    );
    key(&mut app, "<enter>");
    assert_eq!(
        app.list_len(Panel::Commits),
        3,
        "enter collapses a directory rather than opening anything"
    );
    let effects = key(&mut app, "<esc>");
    assert!(app.commit_files.is_none());
    assert_eq!(app.panel_title(Panel::Commits), "Commits");
    assert_eq!(
        commit_file_render(&effects),
        Some((String::new(), Source::Commit("c1".into()))),
        "back to the commit's patch"
    );
}

#[test]
fn drops_the_files_of_a_commit_no_longer_selected() {
    let mut app = app_with_commits(3, Some(300));
    key(&mut app, "4");
    key(&mut app, "<enter>");
    key(&mut app, "j");
    files_read(&mut app, "c0", Ok(changes("c1", vec![file(b"M ", "a")])));
    assert!(app.commit_files.is_none());
}

/// Answers the last request for a commit's files, those of `hash`.
fn files_read(app: &mut App, hash: &str, result: Result<CommitChanges, String>) -> Vec<Effect> {
    app.update(Message::Core(Event::CommitFilesLoaded {
        id: app.asked_files.last_id,
        hash: hash.into(),
        result,
    }))
}

/// The files of a commit with first parent `parent`.
fn changes(parent: &str, files: Vec<File>) -> CommitChanges {
    CommitChanges {
        parent: Some(parent.into()),
        versions: files
            .iter()
            .map(|file| (file.path.clone(), "as it was".into()))
            .collect(),
        files,
    }
}

#[test]
fn jumps_to_the_file_a_diffstat_entry_names() {
    let mut app = app_with_commits(1, Some(300));
    let effects = key(&mut app, "4");
    let Some(Effect::Render { request, .. }) = effects.iter().find(|effect| {
        matches!(
            effect,
            Effect::Render {
                pane: PaneId::Main,
                ..
            }
        )
    }) else {
        panic!("no render in {effects:?}");
    };
    let request = request.clone();
    let mut lines = vec![
        "commit c0",
        "",
        "    subject",
        "---",
        " a.rs | 1 +",
        " b.rs | 1 +",
        " 2 files changed, 2 insertions(+)",
        "",
        "diff --git a/a.rs b/a.rs",
        "--- a/a.rs",
        "+++ b/a.rs",
        "@@ -1 +1,2 @@",
        " x",
        "+y",
    ];
    lines.extend(std::iter::repeat_n(" x", 60));
    let b_starts = lines.len();
    lines.extend([
        "diff --git a/b.rs b/b.rs",
        "--- a/b.rs",
        "+++ b/b.rs",
        "@@ -1 +1,2 @@",
        " x",
        "+y",
    ]);
    let page = app.page(PaneId::Main);
    rendered(
        &mut app,
        &request,
        0,
        text_rows(&lines[..page * 2].join("\n")),
        false,
    );
    let main = layout::inner(app.areas().main);
    let click = mouse(&mut app, Mouse::Click, main.x + 2, main.y + 5);
    assert_eq!(
        click,
        [Effect::ReadRender {
            pane: PaneId::Main,
            rows: usize::MAX
        }]
    );
    assert_eq!(app.main.offset, 0, "not yet read to b.rs");
    rendered(
        &mut app,
        &request,
        page * 2,
        text_rows(&lines[page * 2..].join("\n")),
        true,
    );
    assert_eq!(app.main.offset, b_starts);
}

fn branch(name: &str, head: bool) -> Branch {
    Branch {
        name: name.into(),
        hash: format!("{name}-hash"),
        head,
        detached: false,
        timestamp: 0,
        upstream: None,
    }
}

fn app_with_branches() -> App {
    app_with_local_branches(vec![branch("main", true), branch("feature", false)])
}

fn app_with_local_branches(branches: Vec<Branch>) -> App {
    let mut app = empty_app();
    app.update(Message::Core(Event::Refreshed(Ok(Box::new(Snapshot {
        branches,
        remotes: vec![Remote {
            name: "origin".into(),
            url: String::new(),
            branches: vec![poorgit_git::RemoteBranch {
                name: "topic".into(),
                hash: "topic-hash".into(),
                timestamp: 0,
            }],
        }],
        ..empty_snapshot(vec![])
    })))));
    key(&mut app, "3");
    app
}

fn log_render(effects: &[Effect]) -> Option<String> {
    effects.iter().find_map(|effect| match effect {
        Effect::Render {
            pane: PaneId::Main,
            request:
                DiffRequest {
                    source: Source::Log { branch, .. },
                    renderer: None,
                    ..
                },
            ..
        } => Some(branch.clone()),
        _ => None,
    })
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
fn checks_out_the_selected_branch_but_not_the_checked_out_one() {
    let mut app = app_with_branches();
    assert_eq!(key(&mut app, "<space>"), []);
    key(&mut app, "j");
    assert_eq!(
        key(&mut app, "<space>"),
        [Effect::Core(Command::Change(Change::Branch(
            BranchOp::Checkout("feature".into())
        )))]
    );
    let effects = app.update(Message::Core(Event::BranchDone {
        op: BranchOp::Checkout("feature".into()),
        result: Ok(()),
    }));
    assert_eq!(effects, []);
    assert_eq!(
        app.branches.list.selected, 0,
        "the branch checked out comes first"
    );
}

#[test]
fn creates_a_branch_off_the_selected_one_and_renames_one() {
    let mut app = app_with_branches();
    key(&mut app, "j");
    key(&mut app, "n");
    assert!(matches!(
        app.popups.shown(),
        Some(Popup::Prompt { title, .. })
            if title == "New branch name (branch is off of 'feature')"
    ));
    type_text(&mut app, "my topic");
    assert_eq!(
        key(&mut app, "<enter>"),
        [Effect::Core(Command::Change(Change::Branch(
            BranchOp::Create {
                name: "my-topic".into(),
                base: Some("refs/heads/feature".into())
            }
        )))]
    );
    key(&mut app, "R");
    type_text(&mut app, "s");
    assert_eq!(
        key(&mut app, "<enter>"),
        [Effect::Core(Command::Change(Change::Branch(
            BranchOp::Rename {
                from: "feature".into(),
                to: "features".into()
            }
        )))]
    );
}

fn deleting(names: &[&str], force: bool, worktrees: LeftWorktrees) -> BranchOp {
    BranchOp::Delete(BranchDeletion {
        names: names.iter().map(ToString::to_string).collect(),
        force,
        worktrees,
        upstreams: Vec::new(),
    })
}

fn tracking_on(name: &str, head: bool, remote: &str, status: UpstreamStatus) -> Branch {
    Branch {
        upstream: Some(poorgit_git::Upstream {
            reference: format!("refs/remotes/{remote}/{name}-there"),
            remote: remote.into(),
            branch: format!("{name}-there"),
            status,
            push_replaces: None,
        }),
        ..branch(name, head)
    }
}

#[test]
fn deletes_a_branch_locally_remotely_or_both() {
    let stored = UpstreamStatus::Tracking {
        ahead: 0,
        behind: 0,
    };
    let mut app = app_with_local_branches(vec![
        tracking_on("main", true, "origin", stored),
        tracking_on("feature", false, "fork", stored),
        branch("local", false),
        tracking_on("gone", false, "origin", UpstreamStatus::Gone),
        tracking_on("stacked", false, ".", stored),
    ]);
    key(&mut app, "d");
    assert_eq!(menu_title(&app), Some("Delete branch 'main'?"));
    assert_eq!(
        menu_labels(&app),
        [
            (Some('c'), "Delete local branch".into()),
            (Some('r'), "Delete remote branch".into()),
            (Some('b'), "Delete local and remote branch".into()),
        ]
    );
    for item in ["c", "b"] {
        key(&mut app, "d");
        assert_eq!(key(&mut app, item), []);
        assert_eq!(
            app.notice.as_deref(),
            Some("You cannot delete the checked out branch!")
        );
    }
    key(&mut app, "d");
    key(&mut app, "r");
    assert!(matches!(
        app.popups.shown(),
        Some(Popup::Confirm { title, prompt, .. }) if title == "Delete branch 'main-there'?"
            && prompt == "Are you sure you want to delete the remote branch 'main-there' \
                from 'origin'?"
    ));
    key(&mut app, "<esc>");

    key(&mut app, "j");
    let feature = || {
        vec![NewUpstream {
            remote: "fork".into(),
            branch: "feature-there".into(),
        }]
    };
    key(&mut app, "d");
    key(&mut app, "r");
    assert_eq!(
        key(&mut app, "<enter>"),
        [Effect::Core(Command::Change(Change::Sync(
            SyncOp::DeleteRemoteBranches(feature())
        )))]
    );
    app.update(Message::Core(Event::Synced {
        op: SyncOp::DeleteRemoteBranches(feature()),
        result: Ok(()),
    }));
    key(&mut app, "d");
    key(&mut app, "b");
    assert!(matches!(
        app.popups.shown(),
        Some(Popup::Confirm { title, prompt, .. }) if title == "Delete local and remote branch"
            && prompt == "Are you sure you want to delete both 'feature' from your machine, \
                and 'feature-there' from 'fork'?"
    ));
    let both = |force| {
        SyncOp::DeleteBranches(BranchDeletion {
            names: vec!["feature".into()],
            force,
            worktrees: LeftWorktrees::None,
            upstreams: feature(),
        })
    };
    assert_eq!(
        key(&mut app, "<enter>"),
        [Effect::Core(Command::Change(Change::Sync(both(false))))]
    );
    app.update(Message::Core(Event::Synced {
        op: both(false),
        result: Err(SyncFailure::Deleting(BranchFailure::NotMerged)),
    }));
    assert_eq!(
        confirm_title(&app),
        Some("Force delete branch"),
        "asked before the remote branch is deleted"
    );
    assert_eq!(
        key(&mut app, "<enter>"),
        [Effect::Core(Command::Change(Change::Sync(both(true))))]
    );

    for _ in ["local", "gone", "stacked"] {
        key(&mut app, "<esc>");
        key(&mut app, "j");
        for item in ["r", "b"] {
            key(&mut app, "d");
            assert_eq!(key(&mut app, item), []);
            assert_eq!(
                app.notice.as_deref(),
                Some("The selected branch has no upstream (or the upstream is not stored locally)")
            );
        }
    }
    key(&mut app, "<shift+up>");
    key(&mut app, "d");
    assert_eq!(menu_title(&app), Some("Delete selected branches?"));
    assert_eq!(
        menu_labels(&app),
        [
            (Some('c'), "Delete local branches".into()),
            (Some('r'), "Delete remote branches".into()),
            (Some('b'), "Delete local and remote branches".into()),
        ]
    );
    key(&mut app, "r");
    assert_eq!(
        app.notice.as_deref(),
        Some(
            "Some of the selected branches have no upstream (or the upstream is not stored locally)"
        )
    );
}

#[test]
fn deletes_both_branches_of_one_checked_out_in_another_worktree() {
    let mut app = app_with_local_branches(vec![
        branch("main", true),
        tracking_on(
            "feature",
            false,
            "origin",
            UpstreamStatus::Tracking {
                ahead: 0,
                behind: 0,
            },
        ),
    ]);
    app.worktrees.items = vec![Worktree {
        name: "linked".into(),
        path: "/code/linked".into(),
        branch: Some("feature".into()),
        rebasing_or_bisecting: false,
        head: String::new(),
        main: false,
        current: false,
        missing: false,
    }];
    key(&mut app, "j");
    key(&mut app, "d");
    key(&mut app, "b");
    assert_eq!(
        menu_labels(&app),
        [
            (
                Some('r'),
                "Remove worktree and delete local and remote branch".into()
            ),
            (
                Some('d'),
                "Detach worktree and delete local and remote branch".into()
            ),
        ]
    );
    assert_eq!(
        key(&mut app, "d"),
        [Effect::Core(Command::Change(Change::Sync(
            SyncOp::DeleteBranches(BranchDeletion {
                names: vec!["feature".into()],
                force: false,
                worktrees: LeftWorktrees::Detach(vec!["/code/linked".into()]),
                upstreams: vec![NewUpstream {
                    remote: "origin".into(),
                    branch: "feature-there".into(),
                }],
            })
        )))]
    );
}

#[test]
fn deletes_branches_checked_out_in_other_worktrees() {
    let mut app = app_with_local_branches(
        ["main", "a", "b", "c"]
            .map(|name| branch(name, name == "main"))
            .into(),
    );
    let linked = |branch: &str| Worktree {
        name: format!("wt-{branch}"),
        path: format!("/code/wt-{branch}").into(),
        branch: Some(branch.into()),
        rebasing_or_bisecting: false,
        head: String::new(),
        main: false,
        current: false,
        missing: false,
    };
    app.worktrees.items = vec![linked("a"), linked("b")];
    let paths = |names: &[&str]| -> Vec<PathBuf> {
        names
            .iter()
            .map(|name| format!("/code/wt-{name}").into())
            .collect()
    };

    key(&mut app, "j");
    key(&mut app, "d");
    key(&mut app, "c");
    assert_eq!(
        menu_title(&app),
        Some("Branch a is checked out by worktree wt-a")
    );
    assert_eq!(
        menu_labels(&app),
        [
            (Some('r'), "Remove worktree and delete branch".into()),
            (Some('d'), "Detach worktree and delete branch".into()),
        ]
    );
    assert_eq!(
        key(&mut app, "d"),
        [Effect::Core(Command::Change(Change::Branch(deleting(
            &["a"],
            false,
            LeftWorktrees::Detach(paths(&["a"]))
        ))))]
    );

    key(&mut app, "<shift+down>");
    key(&mut app, "<shift+down>");
    key(&mut app, "d");
    key(&mut app, "c");
    assert_eq!(
        menu_title(&app),
        Some("Branches a, b are checked out by worktrees wt-a, wt-b"),
        "several at once, unlike lazygit"
    );
    let remove = |force, accepted| {
        deleting(
            &["a", "b", "c"],
            force,
            LeftWorktrees::Remove {
                paths: paths(&["a", "b"]),
                accepted,
            },
        )
    };
    assert_eq!(
        key(&mut app, "r"),
        [Effect::Core(Command::Change(Change::Branch(remove(
            false,
            Vec::new()
        ))))]
    );
    app.update(Message::Core(Event::BranchDone {
        op: remove(false, Vec::new()),
        result: Err(BranchFailure::NotMerged),
    }));
    assert_eq!(
        key(&mut app, "<enter>"),
        [Effect::Core(Command::Change(Change::Branch(remove(
            true,
            Vec::new()
        ))))],
        "forcing it keeps the worktrees to remove"
    );
    let changes = vec![DiscardLoss::Changes("/code/wt-b".into())];
    app.update(Message::Core(Event::BranchDone {
        op: remove(true, Vec::new()),
        result: Err(BranchFailure::Losing(changes.clone())),
    }));
    assert!(matches!(
        app.popups.shown(),
        Some(Popup::Confirm { prompt, .. }) if prompt.contains("'/code/wt-b': uncommitted changes")
    ));
    assert_eq!(
        key(&mut app, "<enter>"),
        [Effect::Core(Command::Change(Change::Branch(remove(
            true, changes
        ))))]
    );
}

#[test]
fn offers_to_switch_to_the_worktree_that_has_a_branch_checked_out() {
    let mut app = app_with_branches();
    app.worktrees.items = vec![Worktree {
        name: "linked".into(),
        path: "/code/linked".into(),
        branch: Some("feature".into()),
        rebasing_or_bisecting: false,
        head: String::new(),
        main: false,
        current: false,
        missing: false,
    }];
    key(&mut app, "j");
    assert_eq!(key(&mut app, "<space>"), []);
    assert!(matches!(
        app.popups.shown(),
        Some(Popup::Confirm { title, prompt, .. }) if title == "Switch to worktree"
            && prompt == "This branch is checked out by worktree linked. Do you want to \
                switch to that worktree?"
    ));
    let switch = [Effect::OpenRepo {
        opening: Opening {
            path: "/code/linked".into(),
            going: Going::Across,
            open_on: Some(OpenOn::LocalBranches),
        },
        drop_waiting: false,
    }];
    assert_eq!(key(&mut app, "<enter>"), switch);

    app.config.gui.skip_switch_worktree_on_checkout_warning = true;
    assert_eq!(key(&mut app, "<space>"), switch, "without asking");
}

#[test]
fn detaches_no_worktree_with_a_rebase_or_bisect_under_way() {
    let mut app = app_with_branches();
    app.worktrees.items = vec![Worktree {
        name: "linked".into(),
        path: "/code/linked".into(),
        branch: Some("feature".into()),
        rebasing_or_bisecting: true,
        head: String::new(),
        main: false,
        current: false,
        missing: false,
    }];
    key(&mut app, "j");
    key(&mut app, "d");
    key(&mut app, "c");
    assert_eq!(key(&mut app, "d"), []);
    assert_eq!(
        app.notice.as_deref(),
        Some("Cannot detach worktree linked while 'feature' is being rebased or bisected there")
    );
    key(&mut app, "d");
    key(&mut app, "c");
    assert_eq!(
        key(&mut app, "r"),
        [Effect::Core(Command::Change(Change::Branch(deleting(
            &["feature"],
            false,
            LeftWorktrees::Remove {
                paths: vec!["/code/linked".into()],
                accepted: Vec::new(),
            }
        ))))],
        "removing it is still offered"
    );
}

#[test]
fn deletes_a_range_of_branches() {
    let mut app = app_with_local_branches(
        ["main", "a", "b", "c"]
            .map(|name| branch(name, name == "main"))
            .into(),
    );
    key(&mut app, "<shift+down>");
    key(&mut app, "d");
    assert_eq!(key(&mut app, "c"), []);
    assert_eq!(
        app.notice.as_deref(),
        Some("You cannot delete the checked out branch!"),
        "not even among others"
    );
    key(&mut app, "j");
    key(&mut app, "<shift+up>");
    key(&mut app, "R");
    assert_eq!(
        app.notice.as_deref(),
        Some("Action does not support range selection, please select a single item")
    );
    key(&mut app, "d");
    let delete = |force| deleting(&["a", "b"], force, LeftWorktrees::None);
    assert_eq!(
        key(&mut app, "c"),
        [Effect::Core(Command::Change(Change::Branch(delete(false))))]
    );
    app.update(Message::Core(Event::BranchDone {
        op: delete(false),
        result: Err(BranchFailure::NotMerged),
    }));
    assert!(matches!(
        app.popups.shown(),
        Some(Popup::Confirm { prompt, .. }) if prompt == "Some of the selected branches are \
            not fully merged. Are you sure you want to delete them?"
    ));
    assert_eq!(
        key(&mut app, "<enter>"),
        [Effect::Core(Command::Change(Change::Branch(delete(true))))]
    );
    app.update(Message::Core(Event::BranchDone {
        op: delete(true),
        result: Ok(()),
    }));
    assert_eq!(
        app.branches.list.selected_range(),
        1..=1,
        "on what came after"
    );
}

#[test]
fn deletes_a_branch_forcing_it_only_once_confirmed() {
    let mut app = app_with_branches();
    key(&mut app, "j");
    key(&mut app, "d");
    let delete = |force| deleting(&["feature"], force, LeftWorktrees::None);
    assert_eq!(
        key(&mut app, "c"),
        [Effect::Core(Command::Change(Change::Branch(delete(false))))]
    );
    app.update(Message::Core(Event::BranchDone {
        op: delete(false),
        result: Err(BranchFailure::NotMerged),
    }));
    assert!(matches!(
        app.popups.shown(),
        Some(Popup::Confirm { title, .. }) if title == "Force delete branch"
    ));
    assert_eq!(
        key(&mut app, "<enter>"),
        [Effect::Core(Command::Change(Change::Branch(delete(true))))]
    );
}

#[test]
fn checks_out_a_remote_branch_from_the_remotes_tab() {
    let mut app = app_with_branches();
    assert_eq!(log_render(&key(&mut app, "]")), None, "a remote has no log");
    assert_eq!(app.branches_tab, BranchesTab::Remotes);
    let effects = key(&mut app, "<enter>");
    assert_eq!(
        log_render(&effects).as_deref(),
        Some("refs/remotes/origin/topic")
    );
    assert_eq!(
        key(&mut app, "<space>").last(),
        Some(&Effect::Core(Command::Change(Change::Branch(
            BranchOp::CheckoutRemote("origin/topic".into())
        ))))
    );
    assert!(app.remote_branches.is_none(), "as lazygit leaves them");
    app.update(Message::Core(Event::BranchDone {
        op: BranchOp::CheckoutRemote("origin/topic".into()),
        result: Ok(()),
    }));
    assert_eq!(app.branches_tab, BranchesTab::Local);
    assert!(app.remote_branches.is_none());
    key(&mut app, "]");
    key(&mut app, "<enter>");
    key(&mut app, "<esc>");
    assert!(
        app.remote_branches.is_none(),
        "escape goes back to the remotes"
    );
}

#[test]
fn checks_out_a_branch_by_name_or_the_previous_one() {
    let mut app = app_with_branches();
    let by_name = |app: &mut App, name: &str| {
        key(app, "c");
        assert!(matches!(
            app.popups.shown(),
            Some(Popup::Prompt { title, .. }) if title == "Branch name:"
        ));
        type_text(app, name);
        key(app, "<enter>")
    };
    let checkout = |name: &str| {
        [Effect::Core(Command::Change(Change::Branch(
            BranchOp::Checkout(name.into()),
        )))]
    };
    assert_eq!(by_name(&mut app, "feature"), checkout("feature"));
    assert_eq!(
        by_name(&mut app, "origin/topic"),
        [Effect::Core(Command::Change(Change::Branch(
            BranchOp::CheckoutRemote("origin/topic".into())
        )))]
    );
    assert_eq!(
        by_name(&mut app, "origin/feature"),
        checkout("feature"),
        "the local branch of its name"
    );
    assert_eq!(
        by_name(&mut app, "fix/typo"),
        checkout("fix/typo"),
        "not a remote's"
    );

    app.update(Message::Core(Event::BranchDone {
        op: BranchOp::Checkout("fix/typo".into()),
        result: Err(BranchFailure::NotFound),
    }));
    assert!(matches!(
        app.popups.shown(),
        Some(Popup::Confirm { title, prompt, .. }) if title == "Branch not found"
            && prompt == "Branch not found. Create a new branch named fix/typo?"
    ));
    assert_eq!(
        key(&mut app, "<enter>"),
        [Effect::Core(Command::Change(Change::Branch(
            BranchOp::Create {
                name: "fix/typo".into(),
                base: Some("refs/heads/main".into())
            }
        )))],
        "off the selected branch"
    );

    assert_eq!(
        key(&mut app, "-"),
        [Effect::Core(Command::Change(Change::Branch(
            BranchOp::CheckoutPrevious
        )))]
    );
}

#[test]
fn checks_out_the_local_branch_of_a_remote_branchs_name() {
    let mut app = app_with_branches();
    if let Some(origin) = app.remotes.items.first_mut() {
        origin.branches.insert(
            0,
            poorgit_git::RemoteBranch {
                name: "feature".into(),
                hash: "feature-hash".into(),
                timestamp: 0,
            },
        );
    }
    key(&mut app, "]");
    key(&mut app, "<enter>");
    assert_eq!(
        key(&mut app, "<space>").last(),
        Some(&Effect::Core(Command::Change(Change::Branch(
            BranchOp::Checkout("feature".into())
        )))),
        "git would refuse to make another branch of that name"
    );
}

fn app_on_branch(upstream: Option<poorgit_git::Upstream>, pushes_to_current: bool) -> App {
    let mut app = empty_app();
    app.update(Message::Core(Event::Refreshed(Ok(Box::new(Snapshot {
        head: Head::Branch("topic".into()),
        branches: vec![Branch {
            upstream,
            ..branch("topic", true)
        }],
        remotes: vec![Remote {
            name: "fork".into(),
            url: String::new(),
            branches: vec![],
        }],
        pushes_to_current,
        ..empty_snapshot(vec![file(b" M", "a")])
    })))));
    app
}

fn tracking(ahead: usize, behind: usize) -> Option<poorgit_git::Upstream> {
    Some(poorgit_git::Upstream {
        reference: "refs/remotes/fork/topic".into(),
        remote: "fork".into(),
        branch: "topic".into(),
        status: UpstreamStatus::Tracking { ahead, behind },
        push_replaces: (behind > 0).then(|| topic_on_fork("shown")),
    })
}

fn topic_on_fork(hash: &str) -> RemoteTip {
    RemoteTip {
        of: NewUpstream {
            remote: "fork".into(),
            branch: "refs/heads/topic".into(),
        },
        hash: hash.into(),
    }
}

fn tracking_local() -> Option<poorgit_git::Upstream> {
    Some(poorgit_git::Upstream {
        reference: "refs/heads/main".into(),
        remote: ".".into(),
        branch: "main".into(),
        status: UpstreamStatus::Tracking {
            ahead: 0,
            behind: 1,
        },
        push_replaces: None,
    })
}

fn push_effect(lease: Option<RemoteTip>, target: PushTarget) -> Vec<Effect> {
    vec![Effect::Core(Command::Change(Change::Sync(SyncOp::Push {
        branch: "topic".into(),
        lease,
        target,
    })))]
}

#[test]
fn fast_forwards_the_selected_branch() {
    for upstream in [tracking(0, 2), tracking(2, 2), tracking(0, 0)] {
        let mut app = app_on_branch(upstream, false);
        key(&mut app, "3");
        assert_eq!(
            key(&mut app, "f"),
            [Effect::Core(Command::Change(Change::Sync(
                SyncOp::FastForward(vec!["topic".into()])
            )))]
        );
        assert_eq!(app.branch_operation("topic"), Some("Fast-forwarding"));
        assert_eq!(app.popups.shown(), None);
    }
}

#[test]
fn fast_forwards_a_range_of_branches_only_if_each_can_be() {
    let with_upstream = |name: &str, upstream| Branch {
        upstream,
        ..branch(name, false)
    };
    let mut app = app_with_local_branches(vec![
        branch("main", true),
        with_upstream("a", tracking(0, 1)),
        with_upstream("b", tracking(0, 2)),
        with_upstream("c", tracking(1, 0)),
    ]);
    key(&mut app, "j");
    key(&mut app, "<shift+down>");
    assert_eq!(
        key(&mut app, "f"),
        [Effect::Core(Command::Change(Change::Sync(
            SyncOp::FastForward(vec!["a".into(), "b".into()])
        )))]
    );
    key(&mut app, "<shift+down>");
    assert_eq!(key(&mut app, "f"), []);
    assert!(matches!(
        app.popups.shown(),
        Some(Popup::Alert { message, .. })
            if message == "Cannot fast-forward a branch with commits to push"
    ));
}

#[test]
fn pulls_a_range_of_branches_wherever_its_cursor_is() {
    let with_upstream = |name: &str, head, upstream| Branch {
        upstream,
        ..branch(name, head)
    };
    let sync = |op| Effect::Core(Command::Change(Change::Sync(op)));
    let pull = SyncOp::Pull {
        branch: "main".into(),
        upstream: None,
        reconcile: None,
    };
    let range = |ahead_of_b, up: bool| {
        let mut app = app_with_local_branches(vec![
            with_upstream("main", true, tracking(1, 1)),
            with_upstream("a", false, tracking(0, 1)),
            with_upstream("b", false, tracking(ahead_of_b, 0)),
        ]);
        if up {
            key(&mut app, "j");
            key(&mut app, "j");
        }
        for _ in 0..2 {
            key(&mut app, if up { "<shift+up>" } else { "<shift+down>" });
        }
        app
    };
    for up in [false, true] {
        assert_eq!(
            key(&mut range(0, up), "p"),
            [
                sync(SyncOp::FastForward(vec!["a".into(), "b".into()])),
                sync(pull.clone()),
            ],
        );
        let mut app = range(1, up);
        assert_eq!(key(&mut app, "p"), [], "none is pulled if one can't be");
        assert!(matches!(app.popups.shown(), Some(Popup::Alert { .. })));
    }
}

/// Branches `main`, checked out, and `feature`, which track `origin`'s `main` and `topic`,
/// with `origin` the fork `https://github.com/fork/repo` and `upstream` its parent.
fn app_with_pull_requests() -> App {
    let tracking = |branch: &str| {
        Some(poorgit_git::Upstream {
            reference: format!("refs/remotes/origin/{branch}"),
            remote: "origin".into(),
            branch: branch.into(),
            status: UpstreamStatus::Tracking {
                ahead: 0,
                behind: 0,
            },
            push_replaces: None,
        })
    };
    let mut app = app_with_branches();
    app.branches.items[0].upstream = tracking("main");
    app.branches.items[1].upstream = tracking("topic");
    let remote = |name: &str, url: &str, branches: &[&str]| Remote {
        name: name.into(),
        url: url.into(),
        branches: branches
            .iter()
            .map(|&branch| poorgit_git::RemoteBranch {
                name: branch.into(),
                hash: format!("{branch}-hash"),
                timestamp: 0,
            })
            .collect(),
    };
    app.remotes.items = vec![
        remote("origin", "git@github.com:fork/repo.git", &["main", "topic"]),
        remote(
            "upstream",
            "https://github.com/parent/repo",
            &["dev", "main"],
        ),
    ];
    app
}

fn alert_message(app: &App) -> Option<&str> {
    match app.popups.shown() {
        Some(Popup::Alert { message, .. }) => Some(message),
        _ => None,
    }
}

#[test]
fn opens_the_page_that_creates_a_branchs_pull_request() {
    let mut app = app_with_pull_requests();
    key(&mut app, "j");
    assert_eq!(
        key(&mut app, "o"),
        [Effect::OpenLink(
            "https://github.com/fork/repo/compare/topic?expand=1".into()
        )]
    );
}

/// lazygit's `branch/open_pull_request_no_upstream`.
#[test]
fn refuses_a_pull_request_from_a_branch_with_no_upstream() {
    let mut app = app_with_branches();
    assert_eq!(key(&mut app, "o"), []);
    assert_eq!(
        alert_message(&app),
        Some("Cannot open a pull request for a branch with no upstream")
    );
}

#[test]
fn says_when_origin_is_on_no_hosting_service_it_knows() {
    let mut app = app_with_pull_requests();
    app.remotes.items[0].url = "git@example.com:fork/repo.git".into();
    assert_eq!(key(&mut app, "o"), []);
    assert_eq!(alert_message(&app), Some("Unsupported git service"));
    app.popups.close();
    app.config
        .services
        .insert("example.com".into(), "gitea:git.example.com".into());
    assert_eq!(
        key(&mut app, "o"),
        [Effect::OpenLink(
            "https://git.example.com/fork/repo/compare/main".into()
        )]
    );
}

/// lazygit's `branch/open_pull_request_select_remote_and_target_branch`.
#[test]
fn offers_the_pull_requests_of_the_selected_and_checked_out_branches() {
    let mut app = app_with_pull_requests();
    key(&mut app, "j");
    assert_eq!(key(&mut app, "O"), []);
    assert_eq!(
        menu_labels(&app),
        [
            (None, "main → feature".into()),
            (None, "main → Default branch".into()),
            (None, "main → Select branch".into()),
            (None, "feature → Default branch".into()),
            (None, "feature → Select branch".into()),
        ]
    );
    assert_eq!(
        key(&mut app, "<enter>"),
        [Effect::OpenLink(
            "https://github.com/fork/repo/compare/topic...main?expand=1".into()
        )]
    );
    key(&mut app, "O");
    for _ in 0..4 {
        key(&mut app, "j");
    }
    assert_eq!(key(&mut app, "<enter>"), []);
    assert!(
        matches!(app.popups.shown(), Some(Popup::Menu(menu)) if menu.title == "Select target remote")
    );
    assert_eq!(
        menu_labels(&app),
        [(None, "origin".into()), (None, "upstream".into())]
    );
    key(&mut app, "j");
    assert_eq!(key(&mut app, "<enter>"), []);
    assert!(
        matches!(app.popups.shown(), Some(Popup::Menu(menu)) if menu.title == "topic → upstream/")
    );
    assert_eq!(
        menu_labels(&app),
        [(None, "dev".into()), (None, "main".into())]
    );
    // As lazygit, the page is `origin`'s, whichever remote the branch was picked from.
    assert_eq!(
        key(&mut app, "<enter>"),
        [Effect::OpenLink(
            "https://github.com/fork/repo/compare/dev...topic?expand=1".into()
        )]
    );
}

#[test]
fn picks_the_target_branch_of_the_only_remote_at_once() {
    let mut app = app_with_pull_requests();
    app.remotes.items.truncate(1);
    key(&mut app, "O");
    key(&mut app, "j");
    key(&mut app, "<enter>");
    assert!(
        matches!(app.popups.shown(), Some(Popup::Menu(menu)) if menu.title == "main → origin/")
    );
    app.popups.close();
    app.branches.items[0].upstream = None;
    key(&mut app, "O");
    key(&mut app, "j");
    key(&mut app, "<enter>");
    assert_eq!(
        alert_message(&app),
        Some("Cannot open a pull request for a branch with no upstream")
    );
}

#[test]
fn refuses_pull_requests_for_a_range_of_branches() {
    let mut app = app_with_pull_requests();
    key(&mut app, "<shift+down>");
    for pull_request_key in ["o", "O", "<c-y>"] {
        app.notice = None;
        assert_eq!(key(&mut app, pull_request_key), [], "{pull_request_key}");
        assert_eq!(
            app.notice.as_deref(),
            Some("Action does not support range selection, please select a single item"),
            "{pull_request_key}"
        );
        assert_eq!(app.popups.shown(), None, "{pull_request_key}");
    }
}

/// `app_with_pull_requests`, with pull request 7 fetched for `feature`.
fn app_with_a_pull_request() -> App {
    let mut app = app_with_pull_requests();
    let found = [("feature", fetched_pull_request("topic", "fork", 7))];
    pull_requests_found(&mut app, found);
    app
}

#[test]
fn opens_a_branchs_pull_request() {
    let mut app = app_with_a_pull_request();
    assert_eq!(key(&mut app, "G"), []);
    assert_eq!(
        app.notice.as_deref(),
        Some("No pull request found for this branch")
    );
    key(&mut app, "j");
    assert_eq!(
        key(&mut app, "G"),
        [Effect::OpenLink(
            "https://github.com/parent/repo/pull/7".into()
        )]
    );
    key(&mut app, "<shift+up>");
    app.notice = None;
    assert_eq!(key(&mut app, "G"), []);
    assert_eq!(
        app.notice.as_deref(),
        Some("Action does not support range selection, please select a single item")
    );
}

#[test]
fn opens_the_checked_out_branchs_pull_request_from_the_commits() {
    let mut app = app_with_a_pull_request();
    key(&mut app, "4");
    assert_eq!(key(&mut app, "G"), []);
    assert_eq!(
        app.notice.as_deref(),
        Some("No pull request found for this branch")
    );
    app.branches.items[0].head = false;
    app.branches.items[1].head = true;
    assert_eq!(
        key(&mut app, "G"),
        [Effect::OpenLink(
            "https://github.com/parent/repo/pull/7".into()
        )]
    );
}

/// The commits panel of `commits_panel(3)` on branch `topic`, whose pull request 7 is cached,
/// focused on the diff of `c0`, the branch's head, at its deleted line.
fn app_over_a_pull_requests_diff() -> App {
    let mut app = commits_panel(3);
    app.config.gui.use_hunk_mode_in_diff_view = false;
    app.branches.items = vec![Branch {
        name: "topic".into(),
        hash: "c0".into(),
        head: true,
        detached: false,
        timestamp: 0,
        upstream: Some(poorgit_git::Upstream {
            reference: "refs/remotes/origin/topic".into(),
            remote: "origin".into(),
            branch: "topic".into(),
            status: UpstreamStatus::Tracking {
                ahead: 0,
                behind: 0,
            },
            push_replaces: None,
        }),
    }];
    app.remotes.items = vec![Remote {
        name: "origin".into(),
        url: "git@github.com:fork/repo.git".into(),
        branches: Vec::new(),
    }];
    let found = [("topic", fetched_pull_request("topic", "fork", 7))];
    pull_requests_found(&mut app, found);
    let request = pending_request(&app);
    let diff =
        "diff --git a/file1 b/file1\n--- a/file1\n+++ b/file1\n@@ -1,2 +1,2 @@\n one\n-two\n+TWO";
    rendered(&mut app, &request, 0, text_rows(diff), true);
    key(&mut app, "0");
    app
}

/// The fork's `main_view/open_pull_request_only_over_a_commits_diff`.
#[test]
fn opens_a_pull_requests_diff_at_the_selected_line() {
    let mut app = app_over_a_pull_requests_diff();
    let file1 = "c147efcfc2d7ea666a9e4f5187b115c90903f0fc896a56df9a6ef5d8f3fc9f31";
    assert_eq!(
        key(&mut app, "G"),
        [Effect::OpenLink(format!(
            "https://github.com/parent/repo/pull/7/changes/c0#diff-{file1}L2"
        ))]
    );
    key(&mut app, "j");
    assert_eq!(
        key(&mut app, "G"),
        [Effect::OpenLink(format!(
            "https://github.com/parent/repo/pull/7/changes/c0#diff-{file1}R2"
        ))]
    );

    let mut app = app_over_a_pull_requests_diff();
    app.commits.listed.items[0].status = CommitStatus::Unpushed;
    assert_eq!(key(&mut app, "G"), []);
    assert_eq!(
        app.notice.as_deref(),
        Some("This commit is not part of the pull request")
    );

    // The working tree's diff is no commit's, so no pull request shows it.
    let (mut app, effects) = app_with(vec![file(b" M", "a")]);
    let request = render_request(&effects);
    rendered(
        &mut app,
        &request,
        0,
        text_rows("diff --git a/a b/a\n@@ -1 +1 @@\n-x\n+y"),
        true,
    );
    key(&mut app, "0");
    assert_eq!(key(&mut app, "G"), []);
    assert_eq!(app.notice, None);
}

#[test]
fn copies_a_branchs_pull_request_url_once_it_has_one() {
    let mut app = app_with_a_pull_request();
    key(&mut app, "j");
    assert_eq!(
        key(&mut app, "<c-y>"),
        [Effect::Copy {
            text: "https://github.com/parent/repo/pull/7".into(),
            what: "Pull request URL",
        }]
    );
}

#[test]
fn copies_the_url_of_the_page_that_creates_a_pull_request() {
    let mut app = app_with_pull_requests();
    assert_eq!(
        key(&mut app, "<c-y>"),
        [Effect::Copy {
            text: "https://github.com/fork/repo/compare/main?expand=1".into(),
            what: "Pull request URL",
        }]
    );
    let effects = app.update(Message::Copied {
        what: "Pull request URL",
        result: Ok(()),
    });
    assert_eq!(
        shown_status(&app).as_deref(),
        Some("Pull request URL copied to clipboard")
    );
    assert!(matches!(effects[..], [Effect::ExpireStatus { .. }]));
}

/// The branches' pull requests are `found`.
fn pull_requests_found<const COUNT: usize>(
    app: &mut App,
    found: [(&str, PullRequest); COUNT],
) -> Vec<Effect> {
    let found = found.map(|(branch, pull_request)| (branch.to_owned(), pull_request));
    app.update(Message::Core(Event::PullRequestsFound(Ok(found
        .into_iter()
        .collect()))))
}

fn fetched_pull_request(head: &str, owner: &str, number: u64) -> PullRequest {
    PullRequest {
        head_ref_name: head.into(),
        head_owner: owner.into(),
        number,
        title: format!("PR {number}"),
        state: poorgit_hosting::pull_request::State::Open,
        checks: None,
        url: format!("https://github.com/parent/repo/pull/{number}"),
        provider: poorgit_hosting::Provider::GitHub,
    }
}

fn logged_commands(app: &App) -> Vec<&str> {
    app.command_log
        .entries
        .iter()
        .filter_map(|entry| match entry {
            crate::command_log::Entry::Command(command) => Some(command.as_str()),
            _ => None,
        })
        .collect()
}

#[test]
fn fetches_pull_requests_again_on_a_refresh_asked_for() {
    let mut app = app_with_pull_requests();
    // In the branches panel, `R` renames.
    key(&mut app, "2");
    assert_eq!(key(&mut app, "R"), [Effect::Core(Command::RefreshAll)]);
}

#[test]
fn logs_a_failed_fetch_of_pull_requests() {
    let mut app = app_with_a_pull_request();
    app.update(Message::Core(Event::PullRequestsFound(Err(
        "API rate limit exceeded".into(),
    ))));
    assert_eq!(app.popups.shown(), None);
    assert_eq!(app.notice, None);
    assert_eq!(
        logged_commands(&app),
        ["Error fetching pull requests from GitHub: API rate limit exceeded"]
    );
    assert!(app.pull_requests.of("feature").is_some(), "the last found");
}

#[test]
fn heads_a_branchs_log_with_its_pull_request_unless_a_main_branchs_is_done_with() {
    let mut app = app_with_pull_requests();
    let header = |effects: Vec<Effect>| {
        effects.into_iter().find_map(|effect| match effect {
            Effect::Render {
                pane: PaneId::Main,
                request:
                    DiffRequest {
                        source: Source::Log { header, .. },
                        ..
                    },
                ..
            } => Some(header),
            _ => None,
        })
    };
    key(&mut app, "3");
    assert_eq!(header(key(&mut app, "j")), Some(None));
    let open = fetched_pull_request("topic", "fork", 7);
    let merged = PullRequest {
        state: poorgit_hosting::pull_request::State::Merged,
        ..fetched_pull_request("main", "fork", 6)
    };
    let found = [("feature", open.clone()), ("main", merged)];
    let expected = branches::pull_request_header(&open, &app.forges, &app.theme.palette, None);
    assert_eq!(
        header(pull_requests_found(&mut app, found.clone())),
        Some(Some(expected))
    );
    let request = pending_request(&app);
    rendered(&mut app, &request, 0, Vec::new(), true);
    assert_eq!(
        header(pull_requests_found(&mut app, found)),
        None,
        "the same header isn't rendered again"
    );
    assert_eq!(header(key(&mut app, "k")), Some(None));
}

#[test]
fn asks_which_remote_pull_requests_go_into() {
    let mut app = app_with_pull_requests();
    let remotes = hosted_remotes(&app);
    app.update(Message::Core(Event::BaseRemoteNeeded(remotes)));
    assert!(matches!(
        app.popups.shown(),
        Some(Popup::Menu(menu)) if menu.title == "Select base repository for pull requests"
    ));
    assert_eq!(
        menu_labels(&app),
        [
            (None, "origin  fork/repo".into()),
            (None, "upstream  parent/repo".into()),
        ]
    );
    key(&mut app, "j");
    assert_eq!(
        key(&mut app, "<enter>"),
        [Effect::Core(Command::Change(Change::SetGithubBaseRemote(
            "upstream".into()
        )))]
    );
    assert_eq!(
        app.update(Message::Core(Event::GithubBaseRemoteSet(Ok(())))),
        [],
        "the session refreshes by itself"
    );
}

fn hosted_remotes(app: &App) -> Vec<HostedRemote> {
    let remotes = app.remotes.items.iter();
    let remotes = remotes.map(|remote| (remote.name.as_str(), remote.url.as_str()));
    app.forges.remotes(remotes, &app.config.services)
}

/// Open pull request `number`, between commits `base` and `head` followed by its number.
fn reviewable(app: &App, number: u64) -> Reviewable {
    let remotes = [("upstream", app.remotes.items[1].url.as_str())];
    Reviewable {
        repo: app.forges.remotes(remotes, &app.config.services)[0]
            .repo
            .clone(),
        id: format!("PR_{number}"),
        summary: fetched_pull_request("topic", "fork", number),
        author: "contributor".into(),
        body: String::new(),
        base_ref_name: "main".into(),
        based_on: None,
        stack: None,
        base: "base".into(),
        head: format!("head{number}"),
        conflicts: Some(false),
        auto_merge: false,
        pending: 0,
    }
}

fn load_reviews(app: &mut App, numbers: &[u64]) -> Vec<Effect> {
    let pull_requests = numbers.iter().map(|&it| reviewable(app, it)).collect();
    reviews_loaded(app, pull_requests)
}

fn reviews_loaded(app: &mut App, pull_requests: Vec<Reviewable>) -> Vec<Effect> {
    app.update(Message::Core(Event::ReviewsLoaded(Ok(Fetched::Found(
        reviews::Loaded {
            remote: "upstream".into(),
            pull_requests,
        },
    )))))
}

fn review_commits(number: u64) -> reviews::Commits {
    reviews::Commits {
        remote: "upstream".into(),
        base: "base".into(),
        head: format!("head{number}"),
    }
}

fn review_commits_fetched(
    app: &mut App,
    number: u64,
    merge_base: Result<&str, &str>,
) -> Vec<Effect> {
    app.update(Message::Core(Event::ReviewCommitsFetched {
        commits: review_commits(number),
        merge_base: merge_base.map(Into::into).map_err(Into::into),
    }))
}

fn review_source(number: u64) -> Source {
    Source::CommitRange {
        first: "base".into(),
        parent: Some("start".into()),
        last: format!("head{number}"),
    }
}

/// The pull requests tab, loading, over the remotes of `app_with_pull_requests`.
fn app_loading_reviews() -> App {
    let mut app = app_with_pull_requests();
    let effects = key(&mut app, "[");
    assert_eq!(app.view(Panel::Branches), View::PullRequests);
    assert_eq!(effects.last(), Some(&Effect::Core(Command::LoadReviews)));
    app
}

/// The pull requests tab, showing the diff of the first of `numbers`.
fn app_reviewing(numbers: &[u64]) -> App {
    let mut app = app_loading_reviews();
    load_reviews(&mut app, numbers);
    review_commits_fetched(&mut app, numbers[0], Ok("start"));
    let request = pending_request(&app);
    assert_eq!(request.source, review_source(numbers[0]));
    rendered(
        &mut app,
        &request,
        0,
        plain_rows(&forty_hunks(&[]), 0),
        true,
    );
    app
}

#[test]
fn diffs_the_selected_pull_request_once_its_commits_are_fetched() {
    let mut app = app_loading_reviews();
    assert_eq!(shown_status(&app).as_deref(), Some("Loading pull requests"));
    assert!(app.reviews.awaits_list());
    assert_eq!(
        load_reviews(&mut app, &[7, 6, 5]),
        [
            Effect::Core(Command::FetchReviewCommits(review_commits(7))),
            Effect::Core(Command::LoadReviewThreads(Box::new(reviewable(&app, 7))))
        ]
    );
    assert_eq!(shown_status(&app), None);
    assert!(!app.reviews.awaits_list());
    assert!(app.main.loading);
    let effects = review_commits_fetched(&mut app, 7, Ok("start"));
    assert_eq!(render_into(&effects, PaneId::Main).source, review_source(7));

    // Only the commits of the one stopped at are fetched, once those under way are.
    assert_eq!(
        key(&mut app, "j").last(),
        Some(&Effect::Core(Command::FetchReviewCommits(review_commits(
            6
        ))))
    );
    assert!(app.main.loading);
    assert_eq!(key(&mut app, "j"), []);
    assert_eq!(
        review_commits_fetched(&mut app, 6, Ok("start")),
        [Effect::Core(Command::FetchReviewCommits(review_commits(5)))]
    );
    let effects = key(&mut app, "k");
    assert_eq!(
        render_into(&effects, PaneId::Main).source,
        review_source(6),
        "fetched already"
    );
}

#[test]
fn says_why_a_pull_requests_commits_cannot_be_fetched_and_tries_again_once_asked_to() {
    let mut app = app_loading_reviews();
    load_reviews(&mut app, &[7, 6]);
    assert_eq!(review_commits_fetched(&mut app, 7, Err("no network")), []);
    assert_eq!(app.notice.as_deref(), Some("no network"));
    assert!(!app.main.loading && app.main.shown.is_none());
    key(&mut app, "j");
    review_commits_fetched(&mut app, 6, Ok("start"));
    assert_eq!(app.notice, None);
    key(&mut app, "k");
    assert_eq!(app.notice.as_deref(), Some("no network"));

    let effects = key(&mut app, "R");
    assert!(matches!(
        &effects[..],
        [
            Effect::Core(Command::RefreshAll),
            Effect::Core(Command::LoadReviews)
        ]
    ));
    assert_eq!(
        key(&mut app, "R"),
        [Effect::Core(Command::RefreshAll)],
        "they are being loaded already"
    );
    assert!(
        matches!(
            &load_reviews(&mut app, &[7, 6])[..],
            [Effect::Core(Command::LoadReviews), Effect::Core(Command::FetchReviewCommits(commits))]
                if *commits == review_commits(7)
        ),
        "they are loaded again, for the second time asked"
    );
}

#[test]
fn keeps_the_selected_pull_request_as_the_list_is_loaded_again() {
    let mut app = app_reviewing(&[7, 6, 5]);
    key(&mut app, "j");
    load_reviews(&mut app, &[8, 5, 6, 7]);
    let selected = |app: &App| {
        let selected = app.reviews.list.selected();
        selected.map(|it| it.summary.number)
    };
    assert_eq!(selected(&app), Some(6));
    app.update(Message::Core(Event::ReviewsLoaded(
        Err("no network".into()),
    )));
    assert_eq!(app.notice.as_deref(), Some("no network"));
    assert_eq!(selected(&app), Some(6), "the last ones loaded stay");
}

#[test]
fn asks_a_few_times_whether_pull_requests_conflict_while_that_is_unknown() {
    let mut app = app_reviewing(&[7]);
    let unknown = Reviewable {
        conflicts: None,
        ..reviewable(&app, 7)
    };
    key(&mut app, "R");
    for _ in 0..3 {
        let effects = reviews_loaded(&mut app, vec![unknown.clone()]);
        assert!(effects.contains(&Effect::WaitForService), "{effects:?}");
        let effects = app.update(Message::RecheckReviews);
        assert!(matches!(&effects[..], [Effect::Core(Command::LoadReviews)]));
        assert_eq!(shown_status(&app), None, "nobody asked for it");
        assert_eq!(app.update(Message::RecheckReviews), [], "it is loading");
    }
    let effects = reviews_loaded(&mut app, vec![unknown.clone()]);
    assert!(!effects.contains(&Effect::WaitForService));

    key(&mut app, "R");
    let effects = reviews_loaded(&mut app, vec![unknown]);
    assert!(effects.contains(&Effect::WaitForService));
    app.update(Message::RecheckReviews);
    let effects = load_reviews(&mut app, &[7]);
    assert!(!effects.contains(&Effect::WaitForService), "it is known");
}

#[test]
fn asks_which_remote_to_list_the_pull_requests_of() {
    let mut app = app_loading_reviews();
    app.update(Message::Core(Event::ReviewsLoaded(Ok(Fetched::NoRemotes))));
    assert_eq!(
        app.notice.as_deref(),
        Some("No remote is on GitHub with gh logged in to its host")
    );
    assert_eq!(
        key(&mut app, "R").pop(),
        Some(Effect::Core(Command::LoadReviews))
    );
    app.update(Message::Core(Event::ReviewsLoaded(Ok(Fetched::AskBase(
        hosted_remotes(&app),
    )))));
    assert!(matches!(
        app.popups.shown(),
        Some(Popup::Menu(menu)) if menu.title == "Select base repository for pull requests"
    ));
    key(&mut app, "<enter>");
    assert!(matches!(
        &app.update(Message::Core(Event::GithubBaseRemoteSet(Ok(()))))[..],
        [Effect::Core(Command::LoadReviews)]
    ));
}

#[test]
fn opens_the_selected_pull_request_to_review_or_in_the_browser() {
    let mut app = app_reviewing(&[7, 6]);
    assert_eq!(
        hint_names(&app),
        ["Review", "Submit review", "Merge", "Open in browser"]
    );
    assert_eq!(app.pane_title(PaneId::Main), "#7 · PR 7");
    assert_eq!(
        key(&mut app, "G"),
        [Effect::OpenLink(
            "https://github.com/parent/repo/pull/7".into()
        )]
    );
    review_diff(&mut app);
    assert!(app.main_focused);
    // Its commits aren't the checked-out branch's, to discard lines of or open at a line.
    let actions: Vec<_> = app
        .bindings()
        .0
        .into_iter()
        .map(|(_, action)| action)
        .collect();
    assert!(!actions.contains(&Action::DiscardLines));
    assert!(!actions.contains(&Action::OpenPullRequestAtLine));
}

/// Focuses the diff of the pull request selected in the list.
fn review_diff(app: &mut App) {
    key(app, "0");
    key(app, "]");
    assert_eq!(app.review_tab(), Some(reviews::Tab::Diff));
}

/// The files of pull request 7, of which `viewed` are the states, with `src/a.rs` selected.
fn app_with_review_files(viewed: &[(&str, ViewedState)]) -> App {
    let mut app = app_reviewing(&[7, 6]);
    assert_eq!(
        key(&mut app, "<enter>"),
        [
            Effect::Core(Command::LoadReviewFiles {
                commits: review_commits(7),
                merge_base: "start".into()
            }),
            Effect::Core(Command::LoadViewedFiles(Box::new(reviewable(&app, 7)))),
        ],
        "the whole diff goes on showing"
    );
    assert_eq!(app.view(Panel::Branches), View::ReviewFiles);
    review_files_loaded(&mut app, 7);
    viewed_loaded(&mut app, viewed);
    for _ in 0..3 {
        key(&mut app, "j");
    }
    assert_eq!(selected_review_path(&app), "src/a.rs");
    app
}

fn review_files_loaded(app: &mut App, number: u64) -> Vec<Effect> {
    let files = ["README.md", "src/a.rs", "src/b.rs", "test.rs"];
    app.update(Message::Core(Event::ReviewFilesLoaded {
        commits: review_commits(number),
        files: Ok(files.map(|path| file(b"M ", path)).to_vec()),
    }))
}

fn viewed_loaded(app: &mut App, viewed: &[(&str, ViewedState)]) -> Vec<Effect> {
    let viewed = viewed.iter().map(|(path, state)| ((*path).into(), *state));
    app.update(Message::Core(Event::ViewedFilesLoaded {
        id: "PR_7".into(),
        viewed: Ok(viewed.collect()),
    }))
}

fn marked_viewed(app: &mut App, result: Result<(), String>) -> Vec<Effect> {
    app.update(Message::Core(Event::MarkedViewed {
        id: "PR_7".into(),
        result,
    }))
}

fn selected_review_path(app: &App) -> String {
    app.focused_node()
        .map(|node| node.path().to_string())
        .unwrap_or_default()
}

fn assert_all_viewed(app: &App) {
    assert_eq!(
        app.statuses.shown(std::time::Instant::now()),
        Some((
            "You have viewed every file".into(),
            status::Kind::SuccessToast
        ))
    );
    assert_eq!(app.notice, None);
}

fn viewed_count(app: &App) -> Option<(usize, usize)> {
    let files = app.reviews.files()?.tree.files();
    app.reviews.review()?.viewed_count(files)
}

fn marks(paths: &[&str], viewed: bool) -> impl Fn(&App) -> Effect {
    let paths: Vec<_> = paths.iter().map(ToString::to_string).collect();
    move |app| {
        Effect::Core(Command::MarkViewed {
            pull_request: Box::new(reviewable(app, 7)),
            paths: paths.clone(),
            viewed,
        })
    }
}

const UNVIEWED: [(&str, ViewedState); 4] = [
    ("README.md", ViewedState::Viewed),
    ("src/a.rs", ViewedState::Unviewed),
    ("src/b.rs", ViewedState::ChangedSince),
    ("test.rs", ViewedState::Unviewed),
];

#[test]
fn opens_a_pull_requests_files_and_shows_the_diff_of_each() {
    let mut app = app_with_review_files(&UNVIEWED);
    let request = pending_request(&app);
    assert_eq!(request.source, review_source(7));
    assert_eq!(request.paths[..], [BString::from("src/a.rs")]);
    key(&mut app, "k");
    assert_eq!(pending_request(&app).paths[..], [BString::from("src")]);
    assert_eq!(
        hint_names(&app),
        [
            "Toggle viewed",
            "Next unviewed",
            "Show flat list",
            "Submit review",
            "Merge",
            "Open in browser",
            "Exit subview"
        ]
    );
    key(&mut app, "`");
    assert!(hint_names(&app).contains(&"Show file tree"));
    key(&mut app, "`");
    key(&mut app, "j");
    rendered(
        &mut app,
        &request,
        0,
        plain_rows(&forty_hunks(&[]), 0),
        true,
    );
    key(&mut app, "<enter>");
    assert!(app.main_focused);
    assert!(
        app.bindings()
            .0
            .iter()
            .any(|(_, it)| *it == Action::Comment),
        "its diff takes comments"
    );
    key(&mut app, "<esc>");
    key(&mut app, "<esc>");
    assert_eq!(app.view(Panel::Branches), View::PullRequests);
}

#[test]
fn marks_files_as_viewed_and_takes_it_back_if_that_fails() {
    let mut app = app_with_review_files(&UNVIEWED);
    assert_eq!(viewed_count(&app), Some((1, 4)));
    let sent = key(&mut app, "<space>");
    assert!(sent.contains(&marks(&["src/a.rs"], true)(&app)), "{sent:?}");
    assert_eq!(viewed_count(&app), Some((2, 4)), "at once");
    assert_eq!(marked_viewed(&mut app, Ok(())), []);

    key(&mut app, "k");
    assert_eq!(
        key(&mut app, "<space>"),
        [marks(&["src/a.rs"], false)(&app)]
    );
    assert_eq!(selected_review_path(&app), "src/a.rs");
    assert_eq!(viewed_count(&app), Some((1, 4)));
    let refused = "#7 has new commits. Refresh to see them";
    let load = Effect::Core(Command::LoadViewedFiles(Box::new(reviewable(&app, 7))));
    assert!(marked_viewed(&mut app, Err(refused.into())).contains(&load));
    assert!(app.popups.shown().is_some());
    viewed_loaded(&mut app, &UNVIEWED);
    assert_eq!(viewed_count(&app), Some((1, 4)));
}

#[test]
fn goes_to_the_next_file_to_view_once_the_selected_ones_are_marked() {
    let mut app = app_with_review_files(&UNVIEWED);
    key(&mut app, "<space>");
    assert_eq!(selected_review_path(&app), "src/b.rs");
    assert_eq!(pending_request(&app).paths[..], [BString::from("src/b.rs")]);

    let mut app = app_with_review_files(&UNVIEWED);
    key(&mut app, "k");
    let sent = key(&mut app, "<space>");
    let marked = marks(&["src/a.rs", "src/b.rs"], true)(&app);
    assert!(sent.contains(&marked), "{sent:?}");
    assert_eq!(selected_review_path(&app), "test.rs", "past the directory");

    key(&mut app, "<space>");
    assert_eq!(selected_review_path(&app), "test.rs");
    assert_all_viewed(&app);

    let mut app = app_with_review_files(&UNVIEWED);
    key(&mut app, "j");
    key(&mut app, "v");
    key(&mut app, "k");
    let sent = key(&mut app, "<space>");
    assert!(sent.contains(&marked), "{sent:?}");
    assert_eq!(selected_review_path(&app), "test.rs", "past the range");
    assert_eq!(app.reviews.files().and_then(|it| it.list.range), None);
}

#[test]
fn marks_the_files_of_a_directory_that_are_yet_to_be_viewed() {
    let mut app = app_with_review_files(&[
        ("README.md", ViewedState::Unviewed),
        ("src/a.rs", ViewedState::Viewed),
        ("src/b.rs", ViewedState::ChangedSince),
    ]);
    key(&mut app, "k");
    let sent = key(&mut app, "<space>");
    assert!(sent.contains(&marks(&["src/b.rs"], true)(&app)), "{sent:?}");
    assert_eq!(selected_review_path(&app), "README.md", "round again");
    key(&mut app, "j");
    assert_eq!(selected_review_path(&app), "src");
    assert_eq!(
        key(&mut app, "<space>"),
        [marks(&["src/a.rs", "src/b.rs"], false)(&app)]
    );
    key(&mut app, ">");
    assert_eq!(key(&mut app, "<space>"), []);
    assert_eq!(
        app.notice.as_deref(),
        Some("The pull request doesn't list this file, so it can't be marked")
    );
}

#[test]
fn keeps_a_mark_made_while_the_viewed_files_are_loading() {
    let mut app = app_with_review_files(&UNVIEWED);
    let load = Effect::Core(Command::LoadViewedFiles(Box::new(reviewable(&app, 7))));
    assert!(key(&mut app, "R").contains(&load));
    key(&mut app, "<space>");
    assert_eq!(viewed_loaded(&mut app, &UNVIEWED), [], "from before it");
    assert_eq!(viewed_count(&app), Some((2, 4)));
    assert_eq!(marked_viewed(&mut app, Ok(())), [load]);
}

#[test]
fn goes_to_the_next_file_to_view() {
    let mut app = app_with_review_files(&UNVIEWED);
    for expected in ["src/b.rs", "test.rs", "src/a.rs"] {
        key(&mut app, "u");
        assert_eq!(selected_review_path(&app), expected);
    }
    key(&mut app, "<");
    key(&mut app, "-");
    key(&mut app, "u");
    assert_eq!(
        selected_review_path(&app),
        "src/a.rs",
        "in a collapsed directory"
    );
    key(&mut app, "<");
    key(&mut app, "<space>");
    assert_eq!(viewed_count(&app), Some((4, 4)));
    key(&mut app, "u");
    assert_all_viewed(&app);
}

/// Renders the diff asked for, of a line changed in each of `paths`.
fn review_diff_rendered(app: &mut App, paths: &[&str]) {
    let request = pending_request(app);
    let diff: String = paths
        .iter()
        .map(|path| {
            format!(
                "diff --git a/{path} b/{path}\n--- a/{path}\n+++ b/{path}\n@@ -1 +1 @@\n-a\n+b\n"
            )
        })
        .collect();
    rendered(app, &request, 0, text_rows(&diff), true);
}

#[test]
fn shows_the_generated_files_of_one_review_at_a_time() {
    let mut app = app_with_review_files(&UNVIEWED);
    let hint = Some("press <ctrl+g> to show them".to_owned());
    assert_eq!(pending_request(&app).hides_generated, hint);
    key(&mut app, "<ctrl+g>");
    assert_eq!(pending_request(&app).hides_generated, None);
    key(&mut app, "j");
    assert_eq!(pending_request(&app).hides_generated, None, "its next file");
    key(&mut app, "<ctrl+g>");
    assert_eq!(pending_request(&app).hides_generated, hint);
}

#[test]
fn hides_no_generated_files_of_the_working_tree() {
    let (mut app, _) = app_with(vec![file(b" M", "Cargo.lock")]);
    key(&mut app, "j");
    assert_eq!(pending_request(&app).hides_generated, None);
    let effects = key(&mut app, "<ctrl+g>");
    assert!(
        !effects
            .iter()
            .any(|effect| matches!(effect, Effect::Render { .. })),
        "{effects:?}"
    );
}

#[test]
fn marks_the_file_read_as_viewed_and_opens_the_next() {
    let mut app = app_with_review_files(&UNVIEWED);
    review_diff_rendered(&mut app, &["src/a.rs"]);
    key(&mut app, "<enter>");
    let sent = key(&mut app, "<space>");
    assert!(sent.contains(&marks(&["src/a.rs"], true)(&app)), "{sent:?}");
    assert_eq!(selected_review_path(&app), "src/b.rs");
    assert_eq!(pending_request(&app).paths[..], [BString::from("src/b.rs")]);
    assert_eq!(viewed_count(&app), Some((2, 4)));

    assert_eq!(key(&mut app, "<space>"), []);
    assert_eq!(
        viewed_count(&app),
        Some((2, 4)),
        "the next isn't marked before it shows, nor the mark taken off"
    );
    assert_eq!(selected_review_path(&app), "src/b.rs");
    review_diff_rendered(&mut app, &["src/b.rs"]);
    assert!(app.main_focused);
    assert!(app.main.selection.is_some());

    key(&mut app, "<space>");
    review_diff_rendered(&mut app, &["test.rs"]);
    key(&mut app, "<space>");
    assert_eq!(viewed_count(&app), Some((4, 4)));
    assert_eq!(selected_review_path(&app), "test.rs");
    assert_all_viewed(&app);

    assert_eq!(key(&mut app, "<space>"), [marks(&["test.rs"], false)(&app)]);
    assert_eq!(viewed_count(&app), Some((3, 4)));
    assert_eq!(selected_review_path(&app), "test.rs");
    assert!(app.main_focused);
}

#[test]
fn marks_only_the_file_the_selection_is_in_of_a_directorys_diff() {
    let mut app = app_with_review_files(&UNVIEWED);
    key(&mut app, "k");
    review_diff_rendered(&mut app, &["src/a.rs", "src/b.rs"]);
    key(&mut app, "0");
    key(&mut app, "n");
    let sent = key(&mut app, "<space>");
    assert!(sent.contains(&marks(&["src/b.rs"], true)(&app)), "{sent:?}");
    assert_eq!(selected_review_path(&app), "test.rs");
}

#[test]
fn loads_which_files_are_viewed_only_when_that_can_have_changed() {
    let mut app = app_with_review_files(&UNVIEWED);
    let loads = |effects: &[Effect]| {
        effects
            .iter()
            .any(|effect| matches!(effect, Effect::Core(Command::LoadViewedFiles(_))))
    };
    assert!(!loads(
        &app.update(Message::Core(Event::CommentDeleted(Ok(()))))
    ));
    assert!(loads(&key(&mut app, "R")));
    viewed_loaded(&mut app, &UNVIEWED);

    let mut newer = reviewable(&app, 7);
    newer.head = "newer".into();
    assert!(
        loads(&reviews_loaded(&mut app, vec![newer])),
        "new commits take marks off the files they change"
    );
}

#[test]
fn lists_the_files_again_once_the_pull_request_has_new_commits() {
    let mut app = app_with_review_files(&UNVIEWED);
    let mut newer = reviewable(&app, 7);
    newer.head = "newer".into();
    reviews_loaded(&mut app, vec![newer.clone()]);
    assert_eq!(key(&mut app, "<space>"), []);
    assert_eq!(
        app.notice.as_deref(),
        Some("The pull request's latest files are still being loaded"),
        "a mark would be of what the user hasn't seen"
    );
    let commits = reviews::Commits {
        head: "newer".into(),
        ..review_commits(7)
    };
    let effects = app.update(Message::Core(Event::ReviewCommitsFetched {
        commits: commits.clone(),
        merge_base: Ok("start".into()),
    }));
    assert!(effects.contains(&Effect::Core(Command::LoadReviewFiles {
        commits: commits.clone(),
        merge_base: "start".into()
    })));
    app.update(Message::Core(Event::ReviewFilesLoaded {
        commits,
        files: Ok(vec![file(b"A ", "new.rs"), file(b"M ", "src/a.rs")]),
    }));
    assert_eq!(selected_review_path(&app), "src/a.rs", "stays selected");
}

/// Has a renderer that orders files.
fn order_files(app: &mut App) {
    app.config.git.diff_renderers = vec![DiffRenderer {
        file_order_command: "order".into(),
        ..diff_renderer("", DiffRendererKind::StdinFilter, "cat")
    }];
}

fn asks_for_order(from: Option<&str>, to: &str) -> Effect {
    Effect::Core(Command::OrderFiles {
        from: from.map(str::to_owned),
        to: to.to_owned(),
    })
}

fn files_ordered(app: &mut App, from: &str, to: &str, paths: Result<&[&str], &str>) {
    app.update(Message::Core(Event::FilesOrdered {
        from: Some(from.to_owned()),
        to: to.to_owned(),
        paths: paths
            .map(|paths| paths.iter().map(|path| (*path).to_owned()).collect())
            .map_err(str::to_owned),
    }));
}

/// The files of the focused panel in the order of their rows, and which is selected.
fn listed_paths(app: &App) -> (Vec<String>, usize) {
    let (tree, list) = app.tree(app.view(app.focused)).unwrap();
    let files = tree.root().files().map(|file| file.path.to_string());
    (files.collect(), list.selected)
}

#[test]
fn lists_a_pull_requests_files_in_the_order_a_renderer_gives() {
    let mut app = app_reviewing(&[7, 6]);
    order_files(&mut app);
    let head = review_commits(7).head;
    let asks = asks_for_order(Some("start"), &head);
    assert!(key(&mut app, "<enter>").contains(&asks));
    assert!(
        !review_files_loaded(&mut app, 7).contains(&asks),
        "only once"
    );
    viewed_loaded(&mut app, &UNVIEWED);
    let by_path = ["README.md", "src/a.rs", "src/b.rs", "test.rs"].map(String::from);
    assert_eq!(listed_paths(&app), (by_path.to_vec(), 0));

    files_ordered(&mut app, "start", &head, Err("no order"));
    assert_eq!(app.notice.take().as_deref(), Some("no order"));
    assert_eq!(listed_paths(&app), (by_path.to_vec(), 0));
    let order = ["src/b.rs", "test.rs", "src/a.rs", "README.md"];
    files_ordered(&mut app, "start", "another", Ok(&order));
    assert_eq!(listed_paths(&app), (by_path.to_vec(), 0), "of others");
    files_ordered(&mut app, "start", &head, Ok(&order));
    let in_order = order.map(String::from).to_vec();
    assert_eq!(listed_paths(&app), (in_order.clone(), 0), "still the first");
    key(&mut app, "u");
    assert_eq!(selected_review_path(&app), "test.rs");

    key(&mut app, "<esc>");
    assert!(!key(&mut app, "<enter>").contains(&asks), "it is known");
    assert_eq!(listed_paths(&app).0, in_order);
}

#[test]
fn shows_a_pull_requests_whole_diff_in_order_unless_it_is_being_read() {
    let mut app = app_reviewing(&[7, 6]);
    assert!(!app.main.shown.as_ref().unwrap().diff.request.in_order);
    order_files(&mut app);
    key(&mut app, "j");
    let request = render_into(&key(&mut app, "k"), PaneId::Main);
    assert_eq!(
        (&request.source, request.in_order),
        (&review_source(7), true)
    );
    let show = |app: &mut App, request: &DiffRequest| {
        let rows = plain_rows(&forty_hunks(&[]), 0);
        rendered(app, request, 0, rows, true);
    };
    show(&mut app, &request);

    let ready = |app: &mut App| app.update(Message::OrderReady(PaneId::Main));
    assert_eq!(render_into(&ready(&mut app), PaneId::Main), request);
    show(&mut app, &request);
    assert_eq!(app.main.offset, 0, "still at the top");
    app.main.offset = 5;
    assert_eq!(ready(&mut app), [], "it is being read");
    app.main.offset = 0;

    review_diff(&mut app);
    let request = pending_request(&app);
    assert!(request.in_order, "by the focused renderer too");
    show(&mut app, &request);
    let initial = app.main.selection;
    assert!(initial.is_some());
    assert_eq!(render_into(&ready(&mut app), PaneId::Main), request);
    show(&mut app, &request);
    assert_eq!(app.main.selection, initial, "selects its first change");
    app.main.offset = 0;
    key(&mut app, "j");
    app.main.offset = 0;
    assert_eq!(ready(&mut app), [], "another line is selected");
    key(&mut app, "<esc>");

    key(&mut app, "<enter>");
    review_files_loaded(&mut app, 7);
    key(&mut app, "`");
    let by_path = render_into(&key(&mut app, "<esc>"), PaneId::Main);
    assert!(!by_path.in_order, "the list is a tree");
}

#[test]
fn orders_a_commits_files_and_keeps_the_layout_chosen() {
    let mut app = app_with_commits(3, Some(300));
    order_files(&mut app);
    key(&mut app, "4");
    let open = |app: &mut App, hash: &str, parent: &str| {
        key(app, "<enter>");
        files_read(
            app,
            hash,
            Ok(changes(
                parent,
                vec![file(b"M ", "app/a"), file(b"M ", "lib/b")],
            )),
        )
    };
    assert!(open(&mut app, "c0", "c1").contains(&asks_for_order(Some("c1"), "c0")));
    key(&mut app, "j");
    files_ordered(&mut app, "c1", "c0", Ok(&["lib/b", "app/a"]));
    let by_order = ["lib/b", "app/a"].map(String::from).to_vec();
    assert_eq!(listed_paths(&app), (by_order.clone(), 0), "stays on lib/b");

    let next = |app: &App| app.describe(Action::ToggleTreeView);
    assert_eq!(next(&app), Some("Show file tree"));
    key(&mut app, "`");
    assert_eq!(next(&app), Some("Show flat list"));
    key(&mut app, "`");
    assert_eq!(next(&app), Some("Show dependency order"));
    let by_path = ["app/a", "lib/b"].map(String::from).to_vec();
    assert_eq!(listed_paths(&app).0, by_path);

    key(&mut app, "<esc>");
    key(&mut app, "j");
    let asks = asks_for_order(Some("c2"), "c1");
    assert!(
        !open(&mut app, "c1", "c2").contains(&asks),
        "laid out as the last was"
    );
    assert_eq!(listed_paths(&app).0, by_path);
    assert!(key(&mut app, "`").contains(&asks), "once it is wanted");
    key(&mut app, "<esc>");
    key(&mut app, "k");
    open(&mut app, "c0", "c1");
    assert_eq!(listed_paths(&app).0, by_order, "known from before");
}

#[test]
fn offers_no_dependency_order_without_a_renderer_for_it_or_for_the_working_tree() {
    let mut app = app_with_review_files(&UNVIEWED);
    key(&mut app, "`");
    assert_eq!(app.describe(Action::ToggleTreeView), Some("Show file tree"));
    let (mut app, _) = app_with(vec![file(b" M", "a")]);
    order_files(&mut app);
    key(&mut app, "`");
    assert_eq!(app.describe(Action::ToggleTreeView), Some("Show file tree"));
}

#[test]
fn closes_the_files_of_a_pull_request_that_is_no_longer_open() {
    let mut app = app_with_review_files(&UNVIEWED);
    load_reviews(&mut app, &[6]);
    assert_eq!(app.view(Panel::Branches), View::PullRequests);
    assert!(app.notice.is_some());
}

#[test]
fn says_a_pull_request_was_merged_from_its_files_and_not_that_it_is_gone() {
    let mut app = app_with_review_files(&UNVIEWED);
    let request = Box::new(ReviewRequest {
        pull_request: reviewable(&app, 7),
        change: ReviewChange::Merge(merge_commit()),
    });
    app.update(Message::Core(Event::Reviewed {
        request,
        result: Ok(()),
    }));
    assert_eq!(app.view(Panel::Branches), View::PullRequests);
    load_reviews(&mut app, &[6]);
    assert_eq!(app.notice, None);
    assert_eq!(shown_status(&app).as_deref(), Some("Merged #7 into main"));
}

fn text_box(app: &App) -> &TextBox {
    match app.popups.shown() {
        Some(Popup::TextBox(text_box)) => text_box,
        popup => panic!("{popup:?}"),
    }
}

/// What the key that sends the box sends.
fn sent(app: &mut App) -> Box<ReviewRequest> {
    match &key(app, "<ctrl+s>")[..] {
        [Effect::Core(Command::Review(request))] => request.clone(),
        effects => panic!("{effects:?}"),
    }
}

#[test]
fn comments_on_the_selected_lines_and_keeps_the_text_until_it_is_sent() {
    let mut app = app_reviewing(&[7]);
    review_diff(&mut app);
    assert_eq!(key(&mut app, "t"), []);
    let title = text_box(&app).title.clone();
    assert!(title.starts_with("Comment on #7 · "), "{title}");
    assert_eq!(key(&mut app, "<ctrl+s>"), []);
    assert_eq!(app.notice.as_deref(), Some("A comment needs some text"));

    type_text(&mut app, "Why");
    key(&mut app, "<enter>");
    app.update(Message::Paste("not?\nReally".into()));
    key(&mut app, "<esc>");
    assert_eq!(app.popups.shown(), None);
    key(&mut app, "t");
    assert_eq!(text_box(&app).input.text(), "Why\nnot?\nReally");

    let written = text_box(&app).input.clone();
    let request = sent(&mut app);
    assert_eq!(app.popups.shown(), None);
    assert_eq!(shown_status(&app).as_deref(), Some("Sending to GitHub"));
    app.update(Message::Core(Event::Reviewed {
        request,
        result: Err("no network".into()),
    }));
    assert_eq!(text_box(&app).failed.as_deref(), Some("no network"));
    assert_eq!(text_box(&app).input, written);

    let request = sent(&mut app);
    let effects = app.update(Message::Core(Event::Reviewed {
        request,
        result: Ok(()),
    }));
    assert!(matches!(effects[0], Effect::Core(Command::LoadReviews)));
    assert_eq!(
        shown_status(&app).as_deref(),
        Some("Added to your pending review of #7")
    );
    key(&mut app, "t");
    assert_eq!(text_box(&app).input.text(), "");
}

fn thread(line: u32, state: ThreadState, body: &str) -> Thread {
    use poorgit_hosting::pull_request::DiffLine::New;
    Thread {
        id: format!("thread of {body}"),
        place: poorgit_hosting::pull_request::Place {
            path: "file1".into(),
            lines: Some((New(line), New(line))),
        },
        is_outdated: false,
        code: String::new(),
        is_resolved: state == ThreadState::Resolved,
        comments: vec![comment(body, state == ThreadState::Pending)],
    }
}

fn comment(body: &str, is_pending: bool) -> Comment {
    Comment {
        id: format!("id of {body}"),
        author: "somebody".into(),
        created: 0,
        body: body.into(),
        is_pending,
    }
}

fn threads_loaded(app: &mut App, number: u64, head: &str, threads: Vec<Thread>) -> Vec<Effect> {
    app.update(Message::Core(Event::ReviewThreadsLoaded {
        id: format!("PR_{number}"),
        threads: Ok(Threads {
            head: head.into(),
            threads,
            remarks: Vec::new(),
        }),
    }))
}

/// The rows of the main pane with a mark, and the marks.
fn marked_rows(app: &App) -> Vec<(usize, ThreadState)> {
    let rows = app
        .main
        .shown
        .as_ref()
        .map_or(0, |shown| shown.diff.rows().len());
    let marks = app.thread_marks(PaneId::Main, 0..rows);
    let marks = marks.expect("a gutter").into_iter().enumerate();
    marks
        .filter_map(|(row, mark)| Some((row, mark?.state)))
        .collect()
}

/// The new line of the first row of the main pane that adds one, and the row.
fn first_added(app: &App) -> (u32, usize) {
    let shown = app.main.shown.as_ref().expect("a diff");
    let lines = shown.diff_lines();
    let mut added = lines.iter().enumerate().filter_map(|(row, lines)| {
        lines.iter().find_map(|line| match line.kind {
            poorgit_diff::Kind::Added { new_line } => Some((new_line, row)),
            _ => None,
        })
    });
    added.next().expect("an added line")
}

#[test]
fn switches_between_the_tabs_of_a_pull_request() {
    use reviews::Tab::{Description, Diff};
    let mut app = app_reviewing(&[7, 6]);
    assert_eq!(app.review_tab(), Some(Description));
    // Moving in the list goes back to the description.
    review_diff(&mut app);
    assert_eq!((app.review_tab(), app.main_focused), (Some(Diff), true));
    assert!(app.main.selection.is_some());
    key(&mut app, "<esc>");
    assert_eq!((app.review_tab(), app.main_focused), (Some(Diff), false));
    key(&mut app, "j");
    assert_eq!(app.review_tab(), Some(Description));

    key(&mut app, "0");
    assert_eq!(
        (app.review_tab(), app.main_focused),
        (Some(Description), true)
    );
    key(&mut app, "t");
    key(&mut app, "v");
    assert_eq!((app.popups.shown(), app.main.selection), (None, None));
    key(&mut app, "]");
    assert_eq!(app.review_tab(), Some(Diff));
    key(&mut app, "[");
    assert_eq!(app.review_tab(), Some(Description));
    key(&mut app, "<esc>");
    assert!(!app.main_focused);
    key(&mut app, "[");
    assert_eq!(app.review_tab(), None, "the side panel's tabs");
}

#[test]
fn goes_from_the_comments_tab_to_their_lines() {
    use reviews::Tab::{Comments, Diff};
    let mut app = app_reviewing(&[7]);
    let (line, row) = first_added(&app);
    let mut outdated = thread(line + 1, ThreadState::Open, "outdated");
    outdated.is_outdated = true;
    let threads = Threads {
        head: "head7".into(),
        threads: vec![
            outdated,
            thread(line + 1000, ThreadState::Open, "unseen"),
            thread(line, ThreadState::Pending, "pending"),
        ],
        remarks: vec![Remark {
            author: "somebody".into(),
            created: 0,
            body: "talk".into(),
            kind: RemarkKind::Comment,
        }],
    };
    app.update(Message::Core(Event::ReviewThreadsLoaded {
        id: "PR_7".into(),
        threads: Ok(threads),
    }));
    assert_eq!(marked_rows(&app), [(row, ThreadState::Pending)]);
    key(&mut app, "0");
    key(&mut app, "[");
    assert_eq!(app.review_tab(), Some(Comments));
    let refused = |app: &mut App, label: &str| {
        assert_eq!(key(app, label), []);
        app.notice.take().unwrap_or_default()
    };
    assert_eq!(
        refused(&mut app, "<enter>"),
        "This is not on a line of the diff"
    );
    assert_eq!(
        refused(&mut app, "t"),
        "Only comments on the diff can be replied to here"
    );

    key(&mut app, "j");
    key(&mut app, "t");
    assert_eq!(text_box(&app).title, format!("Reply on #7 · file1 R{line}"));
    key(&mut app, "<esc>");
    assert_eq!(app.popups.shown(), None, "the comment is still on the tab");
    key(&mut app, "d");
    assert!(matches!(
        app.popups.shown(),
        Some(Popup::Confirm { prompt, .. }) if prompt == "pending"
    ));
    key(&mut app, "<esc>");

    key(&mut app, "j");
    assert_eq!(
        refused(&mut app, "<enter>"),
        "Its lines have changed since, so the diff no longer has them"
    );
    key(&mut app, ">");
    assert_eq!(
        refused(&mut app, "<enter>"),
        "The diff doesn't show the comment's lines"
    );
    assert_eq!(app.review_tab(), Some(Comments));
    key(&mut app, "<");
    key(&mut app, "j");
    key(&mut app, "<enter>");
    assert_eq!((app.review_tab(), app.main_focused), (Some(Diff), true));
    assert_eq!(
        selected(&app, PaneId::Main),
        Some((row..row + 1, selection::Mode::Line))
    );
}

#[test]
fn scrolls_a_long_description() {
    let mut app = app_loading_reviews();
    let mut long = reviewable(&app, 7);
    long.body = (1..=200).map(|row| format!("row {row}\n")).collect();
    reviews_loaded(&mut app, vec![long]);
    // The title, who it is by and a blank row come first.
    let last = 203 - app.page(PaneId::Main);
    key(&mut app, "J");
    assert_eq!(app.reviews.offset, app.config.gui.scroll_height);
    key(&mut app, "0");
    for (label, offset) in [
        (">", last),
        ("j", last),
        ("k", last - 1),
        ("<", 0),
        ("j", 1),
        (".", 1 + app.page(PaneId::Main)),
        (",", 1),
    ] {
        key(&mut app, label);
        assert_eq!(app.reviews.offset, offset, "{label}");
    }
}

#[test]
fn marks_the_comments_on_the_commit_shown() {
    use ThreadState::{Open, Pending, Resolved};
    let mut app = app_reviewing(&[7, 6]);
    let request = &app.main.shown.as_ref().expect("a diff").diff.request;
    assert_eq!(
        request.columns + view::GUTTER_WIDTH,
        layout::inner(app.areas().main).width
    );
    assert_eq!(marked_rows(&app), []);
    let (line, row) = first_added(&app);
    let threads = |states: &[ThreadState]| -> Vec<Thread> {
        let states = states.iter();
        states.map(|&state| thread(line, state, "Why?")).collect()
    };
    threads_loaded(&mut app, 7, "head7", threads(&[Resolved, Pending, Open]));
    assert_eq!(marked_rows(&app), [(row, Pending)]);

    // They stay until they are loaded again, unless they are then on another commit.
    let effects = key(&mut app, "R");
    let load = Effect::Core(Command::LoadReviewThreads(Box::new(reviewable(&app, 7))));
    assert_eq!(effects.last(), Some(&load));
    assert_eq!(marked_rows(&app), [(row, Pending)]);
    threads_loaded(&mut app, 7, "newer", threads(&[Open]));
    assert_eq!(marked_rows(&app), []);

    // One asked for before the last time everything was is out of date.
    assert_eq!(key(&mut app, "R").last(), Some(&load));
    assert_eq!(key(&mut app, "R"), [Effect::Core(Command::RefreshAll)]);
    assert_eq!(
        threads_loaded(&mut app, 7, "head7", threads(&[Open])),
        [load]
    );
    assert_eq!(threads_loaded(&mut app, 7, "head7", Vec::new()), []);
}

#[test]
fn reads_the_threads_of_the_diff() {
    let mut app = app_reviewing(&[7]);
    review_diff(&mut app);
    key(&mut app, "<enter>");
    assert_eq!(app.notice.as_deref(), Some("There are no comments to read"));

    let (line, _) = first_added(&app);
    let long = (1..=200)
        .map(|row| format!("row {row}\n"))
        .collect::<String>();
    let threads = vec![
        thread(line, ThreadState::Open, &long),
        thread(line + 1000, ThreadState::Open, "elsewhere"),
        thread(line, ThreadState::Resolved, "short"),
    ];
    threads_loaded(&mut app, 7, "head7", threads);
    key(&mut app, "<enter>");
    let reading = |app: &App| match app.popups.shown() {
        Some(Popup::Threads(reader)) => {
            let shown = &reader.threads[reader.shown].comments[0].body;
            (reader.threads.len(), shown.clone(), reader.offset)
        }
        popup => panic!("{popup:?}"),
    };
    assert_eq!(reading(&app), (2, long.clone(), 0));
    key(&mut app, "j");
    key(&mut app, "j");
    key(&mut app, "k");
    assert_eq!(reading(&app).2, 1);
    key(&mut app, ".");
    let page = reading(&app).2 - 1;
    assert!(page > 1, "{page}");
    key(&mut app, ">");
    // The rows are who wrote it, then what they wrote.
    assert_eq!(reading(&app).2, 201 - page);
    key(&mut app, "j");
    assert_eq!(reading(&app).2, 201 - page);
    // A taller popup reaches the end sooner.
    let (width, height) = (app.width, app.height + 10);
    app.update(Message::Resize { width, height });
    key(&mut app, "k");
    assert_eq!(reading(&app).2, 201 - page - 10 - 1);
    key(&mut app, "l");
    assert_eq!(reading(&app), (2, "short".into(), 0));
    key(&mut app, "l");
    key(&mut app, "j");
    assert_eq!(reading(&app), (2, "short".into(), 0));
    key(&mut app, "h");
    assert_eq!(reading(&app), (2, long, 0));
    key(&mut app, "<esc>");
    assert_eq!(app.popups.shown(), None);
    assert!(app.main_focused);
}

#[test]
fn replies_to_the_thread_shown() {
    let mut app = app_reviewing(&[7]);
    review_diff(&mut app);
    let (line, _) = first_added(&app);
    let threads = ["one", "two"].map(|body| thread(line, ThreadState::Open, body));
    threads_loaded(&mut app, 7, "head7", threads.to_vec());
    let before = selected(&app, PaneId::Main);
    key(&mut app, "<enter>");
    key(&mut app, "l");
    let reading = app.popups.shown().cloned();
    key(&mut app, "t");
    assert_eq!(text_box(&app).title, format!("Reply on #7 · file1 R{line}"));
    type_text(&mut app, "Because");
    key(&mut app, "<esc>");
    assert_eq!(app.popups.shown(), reading.as_ref());

    // The other thread is on the same line.
    key(&mut app, "h");
    key(&mut app, "t");
    assert_eq!(text_box(&app).input.text(), "");
    key(&mut app, "<esc>");
    key(&mut app, "l");
    key(&mut app, "t");
    assert_eq!(text_box(&app).input.text(), "Because");
    assert_ne!(selected(&app, PaneId::Main), before);
    let request = sent(&mut app);
    assert_eq!(selected(&app, PaneId::Main), before);
    assert!(matches!(
        &request.change,
        ReviewChange::Reply { thread, .. } if thread == "thread of two"
    ));
    app.update(Message::Core(Event::Reviewed {
        request,
        result: Ok(()),
    }));
    assert_eq!(
        shown_status(&app).as_deref(),
        Some("Added to your pending review of #7")
    );
}

#[test]
fn reads_first_the_thread_marked_at_the_selection_then_the_others_in_order() {
    use poorgit_hosting::pull_request::DiffLine::New;
    let mut app = app_reviewing(&[7]);
    review_diff(&mut app);
    let (line, row) = first_added(&app);
    // Around the added line are unchanged ones, which are in no hunk.
    let mut across = thread(line, ThreadState::Open, "across");
    across.place.lines = Some((New(line - 1), New(line + 1)));
    let threads = vec![
        across,
        thread(line + 1, ThreadState::Resolved, "below"),
        thread(line, ThreadState::Resolved, "resolved"),
        thread(line, ThreadState::Open, "open"),
    ];
    threads_loaded(&mut app, 7, "head7", threads);
    let reading = |app: &App| match app.popups.shown() {
        Some(Popup::Threads(reader)) => reader.threads[reader.shown].comments[0].body.clone(),
        popup => panic!("{popup:?}"),
    };
    for (selected, first) in [
        (row - 3, "open"),
        (row - 2, "across"),
        (row - 1, "across"),
        (row, "open"),
        (row + 1, "across"),
        (row + 2, "below"),
    ] {
        app.main.selection = Some(Selection::line(selected));
        key(&mut app, "<enter>");
        assert_eq!(reading(&app), first, "row {selected}");
        key(&mut app, "<esc>");
    }
    app.main.selection = Some(Selection::line(row));
    key(&mut app, "<enter>");
    let mut read = vec![reading(&app)];
    for _ in 0..3 {
        key(&mut app, "l");
        read.push(reading(&app));
    }
    assert_eq!(read, ["open", "resolved", "across", "below"]);
}

#[test]
fn selects_the_lines_of_the_thread_shown() {
    use poorgit_hosting::pull_request::DiffLine::New;
    let mut app = app_reviewing(&[7]);
    review_diff(&mut app);
    let (line, row) = first_added(&app);
    let mut range = thread(line, ThreadState::Open, "range");
    range.place.lines = Some((New(line - 1), New(line)));
    let threads = vec![thread(line, ThreadState::Open, "one"), range];
    threads_loaded(&mut app, 7, "head7", threads);
    let first_marked = marked_rows(&app)[0].0;
    assert!(first_marked < row);

    let before = selected(&app, PaneId::Main);
    let line_selected = Some((row..row + 1, selection::Mode::Line));
    assert_ne!(before, line_selected);
    key(&mut app, "<enter>");
    assert_eq!(selected(&app, PaneId::Main), line_selected);
    let rows = |app: &App| selected(app, PaneId::Main).map(|(rows, _)| rows);
    key(&mut app, "l");
    assert_eq!(rows(&app), Some(first_marked..row + 1));
    key(&mut app, "h");
    assert_eq!(selected(&app, PaneId::Main), line_selected);
    key(&mut app, "<esc>");
    assert_eq!(selected(&app, PaneId::Main), before);

    // Its rows may be others in a rendering drawn while the popup was open.
    key(&mut app, "<enter>");
    app.main.swaps += 1;
    key(&mut app, "<esc>");
    assert_eq!(selected(&app, PaneId::Main), line_selected);
}

#[test]
fn deletes_a_pending_comment_under_the_selection() {
    let mut app = app_reviewing(&[7]);
    review_diff(&mut app);
    assert_eq!(key(&mut app, "d"), []);
    let none = Some("There is no pending comment here");
    assert_eq!(app.notice.as_deref(), none);
    let (line, _) = first_added(&app);
    let pending = |body| thread(line, ThreadState::Pending, body);
    let submitted = thread(line, ThreadState::Open, "submitted");
    threads_loaded(&mut app, 7, "head7", vec![submitted.clone()]);
    key(&mut app, "d");
    assert_eq!(app.notice.as_deref(), none);

    let delete = |app: &App, body: &str| {
        Effect::Core(Command::DeleteComment {
            pull_request: Box::new(reviewable(app, 7)),
            id: format!("id of {body}"),
        })
    };
    key(&mut app, "R");
    threads_loaded(&mut app, 7, "head7", vec![submitted, pending("one")]);
    key(&mut app, "d");
    assert!(matches!(
        app.popups.shown(),
        Some(Popup::Confirm { prompt, .. }) if prompt == "one"
    ));
    let expected = delete(&app, "one");
    assert_eq!(key(&mut app, "<enter>"), [expected]);
    assert_eq!(shown_status(&app).as_deref(), Some("Deleting"));
    app.update(Message::Core(Event::CommentDeleted(Ok(()))));
    let mut replied = thread(line, ThreadState::Open, "submitted");
    replied.comments.push(comment("two\nlines", true));
    threads_loaded(&mut app, 7, "head7", vec![pending("one"), replied]);
    key(&mut app, "d");
    assert_eq!(
        menu_labels(&app),
        [
            (None, format!("file1 R{line}  one")),
            (None, format!("file1 R{line}  two"))
        ]
    );
    key(&mut app, "j");
    key(&mut app, "<enter>");
    let expected = delete(&app, "two\nlines");
    assert_eq!(key(&mut app, "<enter>"), [expected]);
}

#[test]
fn submits_a_review_with_a_summary() {
    let mut app = app_reviewing(&[7]);
    for (chosen, text, verdict, toast) in [
        ("c", "", Verdict::Comment, "Reviewed #7"),
        ("a", "Nice", Verdict::Approve, "Approved #7"),
        (
            "r",
            "Not yet",
            Verdict::RequestChanges,
            "Requested changes to #7",
        ),
    ] {
        key(&mut app, "S");
        assert!(matches!(
            app.popups.shown(),
            Some(Popup::Menu(menu)) if menu.title == "Submit review of #7 (0 pending)"
        ));
        key(&mut app, chosen);
        if verdict == Verdict::RequestChanges {
            assert_eq!(key(&mut app, "<ctrl+s>"), []);
            assert_eq!(app.notice.as_deref(), Some("Say which changes you request"));
        }
        type_text(&mut app, text);
        assert_eq!(text_box(&app).input.text(), text);
        let request = sent(&mut app);
        let summary = text.to_owned();
        assert_eq!(request.change, ReviewChange::Submit { verdict, summary });
        app.update(Message::Core(Event::Reviewed {
            request,
            result: Ok(()),
        }));
        assert_eq!(shown_status(&app).as_deref(), Some(toast));
        load_reviews(&mut app, &[7]);
    }
}

fn merges_loaded(app: &mut App, merges: Result<Vec<Merge>, String>) {
    merge_offered(app, merges.map(MergeOffer::Ways));
}

fn merge_offered(app: &mut App, merges: Result<MergeOffer, String>) {
    app.update(Message::Core(Event::MergesLoaded {
        pull_request: Box::new(reviewable(app, 7)),
        merges,
    }));
}

/// A stack into trunk, with `below` merging and #8 staying open.
fn stack_on(below: &[u64]) -> Stack {
    let member = |number| StackMember {
        number,
        title: format!("PR {number}"),
    };
    Stack {
        below: below.iter().copied().map(member).collect(),
        above: vec![member(8)],
    }
}

fn merge_commit() -> Merge {
    Merge {
        method: MergeMethod::Merge,
        base: "main".into(),
        base_merged: None,
        message: Some(MergeMessage {
            headline: "Merge pull request #7 from fork/topic".into(),
            body: "PR 7".into(),
        }),
        stack: None,
        when_ready: false,
    }
}

#[test]
fn merges_a_pull_request_with_the_message_as_it_was_edited() {
    let mut app = app_reviewing(&[7]);
    let load = Effect::Core(Command::LoadMerges(Box::new(reviewable(&app, 7))));
    assert_eq!(key(&mut app, "m"), [load]);
    merges_loaded(&mut app, Ok(vec![merge_commit()]));
    assert!(text_box(&app).title.starts_with("Merge #7 into main"));
    assert_eq!(
        text_box(&app).input.text(),
        "Merge pull request #7 from fork/topic\n\nPR 7"
    );
    type_text(&mut app, "!");
    let request = sent(&mut app);
    let edited = Merge {
        message: merge_commit().message.map(|message| MergeMessage {
            body: "PR 7!".into(),
            ..message
        }),
        ..merge_commit()
    };
    assert_eq!(request.change, ReviewChange::Merge(edited));

    app.update(Message::Core(Event::Reviewed {
        request: request.clone(),
        result: Err("GitHub is down".into()),
    }));
    assert_eq!(text_box(&app).failed.as_deref(), Some("GitHub is down"));
    let request = sent(&mut app);
    let effects = app.update(Message::Core(Event::Reviewed {
        request,
        result: Ok(()),
    }));
    assert_eq!(shown_status(&app).as_deref(), Some("Merged #7 into main"));
    assert!(
        effects
            .iter()
            .any(|effect| matches!(effect, Effect::Core(Command::LoadReviews))),
        "for it to leave the list"
    );
}

#[test]
fn lists_pull_requests_again_where_one_goes_into_another_branch_by_now() {
    for (base, is_listed_again) in [("main", false), ("trunk", true)] {
        let mut app = app_reviewing(&[7]);
        let merge = Merge {
            base: base.into(),
            ..merge_commit()
        };
        let effects = app.update(Message::Core(Event::MergesLoaded {
            pull_request: Box::new(reviewable(&app, 7)),
            merges: Ok(MergeOffer::Ways(vec![merge])),
        }));
        assert_eq!(
            (effects.iter()).any(|it| matches!(it, Effect::Core(Command::LoadReviews))),
            is_listed_again,
            "{effects:?}"
        );
        let title = &text_box(&app).title;
        assert!(
            title.starts_with(&format!("Merge #7 into {base}")),
            "{title}"
        );
    }
}

#[test]
fn waits_for_those_on_a_merged_pull_request_to_go_into_another_branch() {
    let entry = |position| StackEntry {
        number: 1,
        base: "main".into(),
        position,
        size: 3,
    };
    // Those on #7, then whether it is waited for that they go into another branch.
    for (based_on, stack, waits) in [
        (Some(7), None, true),
        (None, Some(entry(2)), true),
        (None, Some(entry(3)), false),
        (Some(5), None, false),
    ] {
        let mut app = app_reviewing(&[7]);
        let merged = Reviewable {
            stack: Some(entry(1)),
            ..reviewable(&app, 7)
        };
        let above = Reviewable {
            base_ref_name: "topic".into(),
            based_on,
            stack,
            ..reviewable(&app, 6)
        };
        reviews_loaded(&mut app, vec![merged.clone(), above.clone()]);
        let merge = |app: &mut App| {
            app.update(Message::Core(Event::Reviewed {
                request: Box::new(ReviewRequest {
                    pull_request: merged.clone(),
                    change: ReviewChange::Merge(merge_commit()),
                }),
                result: Ok(()),
            }));
        };
        let is_waiting = |effects: Vec<Effect>| effects.contains(&Effect::WaitForService);

        merge(&mut app);
        for _ in 0..3 {
            let effects = reviews_loaded(&mut app, vec![above.clone()]);
            assert_eq!(is_waiting(effects), waits, "{above:?}");
            app.update(Message::RecheckReviews);
        }
        let effects = reviews_loaded(&mut app, vec![above.clone()]);
        assert!(!is_waiting(effects), "its branch may be kept");
        key(&mut app, "R");
        let effects = reviews_loaded(&mut app, vec![above.clone()]);
        assert!(!is_waiting(effects), "it was given up on");

        reviews_loaded(&mut app, vec![merged.clone(), above.clone()]);
        merge(&mut app);
        let effects = reviews_loaded(
            &mut app,
            vec![Reviewable {
                base_ref_name: "main".into(),
                based_on: None,
                ..above
            }],
        );
        assert!(!is_waiting(effects), "it goes into main by now");
    }
}

/// Confirms the popup, whose title and prompt are those given, and has it done.
fn confirm_merge(app: &mut App, title: &str, prompt: &str) -> ReviewChange {
    let Some(Popup::Confirm {
        title: shown,
        prompt: asked,
        ..
    }) = app.popups.shown()
    else {
        panic!("{:?}", app.popups.shown());
    };
    assert!(shown.starts_with(title), "{shown}");
    assert_eq!(asked, prompt);
    let [Effect::Core(Command::Review(request))] = &key(app, "<enter>")[..] else {
        panic!("nothing was sent");
    };
    app.update(Message::Core(Event::Reviewed {
        request: request.clone(),
        result: Ok(()),
    }));
    request.change.clone()
}

#[test]
fn keeps_the_files_open_of_a_pull_request_that_merges_when_it_is_ready() {
    let mut app = app_with_review_files(&UNVIEWED);
    let merge = Merge {
        when_ready: true,
        ..merge_commit()
    };
    merges_loaded(&mut app, Ok(vec![merge.clone()]));
    assert!(
        text_box(&app)
            .title
            .starts_with("Merge #7 into main when ready"),
        "{}",
        text_box(&app).title
    );
    let request = sent(&mut app);
    assert_eq!(request.change, ReviewChange::Merge(merge));
    app.update(Message::Core(Event::Reviewed {
        request,
        result: Ok(()),
    }));
    assert_eq!(app.view(Panel::Branches), View::ReviewFiles);
    assert_eq!(
        shown_status(&app).as_deref(),
        Some("#7 will merge into main when ready")
    );
}

#[test]
fn says_what_a_merge_waits_for() {
    let stack = Some(stack_on(&[5, 6]));
    for (method, stack, when_ready, title, prompt, toast) in [
        (
            MergeMethod::Rebase,
            None,
            true,
            "Rebase #7 onto main when ready",
            "Its commits will be added to main as they are, without a merge commit. This waits \
             until it has the checks and reviews that main requires.",
            "#7 will merge into main when ready",
        ),
        (
            MergeMethod::Squash,
            stack.clone(),
            true,
            "Squash 3 pull requests into trunk when ready",
            "Each merges by a commit of its own. This waits until they all have the checks and \
             reviews that trunk requires.",
            "#5, #6 and #7 will merge into trunk when ready",
        ),
        (
            MergeMethod::Queue,
            None,
            false,
            "Add #7 to the merge queue of main",
            "Its way of merging and commit messages are up to the queue.",
            "Added #7 to the merge queue of main",
        ),
        (
            MergeMethod::Queue,
            stack,
            true,
            "Add 3 pull requests to the merge queue of trunk when ready",
            "Their way of merging and commit messages are up to the queue. This waits until \
             they all have the checks and reviews that trunk requires.",
            "#5, #6 and #7 will join the merge queue of trunk when ready",
        ),
    ] {
        let mut app = app_reviewing(&[7]);
        let merge = Merge {
            method,
            base: if stack.is_some() { "trunk" } else { "main" }.into(),
            base_merged: None,
            message: None,
            stack,
            when_ready,
        };
        merges_loaded(&mut app, Ok(vec![merge.clone()]));
        let change = confirm_merge(&mut app, title, prompt);
        assert_eq!(change, ReviewChange::Merge(merge));
        assert_eq!(shown_status(&app).as_deref(), Some(toast));
    }
}

/// #5, merged into main.
fn merged_base() -> MergedBase {
    MergedBase {
        number: 5,
        into: "main".into(),
    }
}

#[test]
fn offers_another_branch_to_a_pull_request_on_a_merged_one() {
    let mut app = app_reviewing(&[7]);
    let merge = Merge {
        base: "fix".into(),
        base_merged: Some(merged_base()),
        ..merge_commit()
    };
    let labels = |app: &App| match app.popups.shown() {
        Some(Popup::Menu(menu)) => {
            let items = menu.items.items.iter();
            items.map(|item| item.label.clone()).collect::<Vec<_>>()
        }
        popup => panic!("{popup:?}"),
    };
    merges_loaded(&mut app, Ok(vec![merge.clone()]));
    assert_eq!(
        labels(&app),
        ["Change its base to main", "Create a merge commit"]
    );
    key(&mut app, "m");
    assert!(text_box(&app).title.starts_with("Merge #7 into fix"));
    key(&mut app, "<esc>");

    merges_loaded(&mut app, Ok(vec![merge]));
    load_reviews(&mut app, &[7]);
    let [Effect::Core(Command::Review(request))] = &key(&mut app, "b")[..] else {
        panic!("nothing was sent");
    };
    assert_eq!(request.change, ReviewChange::ChangeBase("main".into()));
    let effects = app.update(Message::Core(Event::Reviewed {
        request: request.clone(),
        result: Ok(()),
    }));
    assert_eq!(shown_status(&app).as_deref(), Some("#7 goes into main now"));
    assert!(
        (effects.iter()).any(|it| matches!(it, Effect::Core(Command::LoadReviews))),
        "{effects:?}"
    );
}

#[test]
fn says_whose_branch_a_pull_request_merges_into() {
    let mut app = app_reviewing(&[5, 7]);
    app.reviews.list.items[0].based_on = Some(4);
    app.reviews.list.items[0].base_ref_name = "trunk".into();
    let based = Reviewable {
        base_ref_name: "fix".into(),
        based_on: Some(5),
        ..reviewable(&app, 7)
    };
    let waiting = Merge {
        base: "fix".into(),
        when_ready: true,
        ..merge_commit()
    };
    let stacked = Merge {
        base: "trunk".into(),
        message: None,
        stack: Some(stack_on(&[5])),
        ..merge_commit()
    };
    for (pull_request, merge, expected) in [
        (based.clone(), merge_commit(), "Merge #7 into main"),
        (
            based.clone(),
            Merge {
                base: "fix".into(),
                base_merged: Some(merged_base()),
                ..merge_commit()
            },
            "Merge #7 into fix (the branch of #5, already merged)",
        ),
        (
            based,
            waiting,
            "Merge #7 into fix (the branch of #5) when ready",
        ),
        (
            reviewable(&app, 7),
            stacked,
            "Merge 2 pull requests into trunk (the branch of #4)",
        ),
    ] {
        app.offer_merges(&pull_request, vec![merge.clone(), merge.clone()]);
        assert_eq!(menu_title(&app), Some(expected));
        app.popups.close();
        app.offer_merges(&pull_request, vec![merge]);
        let title = match app.popups.shown() {
            Some(Popup::TextBox(text_box)) => &text_box.title,
            Some(Popup::Confirm { title, .. }) => title,
            Some(Popup::Menu(menu)) => &menu.title,
            popup => panic!("{popup:?}"),
        };
        assert!(title.starts_with(expected), "{title}");
        app.popups.close();
    }
}

#[test]
fn turns_off_auto_merge() {
    for (covers, title, prompt, toast) in [
        (
            vec![7],
            "Turn off auto-merge of #7",
            "GitHub will no longer merge #7 once it is ready.",
            "Turned off auto-merge of #7",
        ),
        (
            vec![6, 7, 8],
            "Turn off auto-merge of #6, #7 and #8",
            "GitHub will no longer merge #6, #7 and #8 once they are all ready.",
            "Turned off auto-merge of #6, #7 and #8",
        ),
    ] {
        let mut app = app_reviewing(&[7]);
        let auto_merge = AutoMerge {
            is_stack: covers.len() > 1,
            covers,
        };
        let offer = MergeOffer::TurnOffAutoMerge(auto_merge.clone());
        merge_offered(&mut app, Ok(offer));
        let change = confirm_merge(&mut app, title, prompt);
        assert_eq!(change, ReviewChange::TurnOffAutoMerge(auto_merge));
        assert_eq!(shown_status(&app).as_deref(), Some(toast));
    }
}

#[test]
fn says_which_pull_requests_merge_with_one_in_a_stack() {
    let mut app = app_reviewing(&[7]);
    let merge = Merge {
        base: "trunk".into(),
        message: None,
        stack: Some(stack_on(&[5, 6])),
        ..merge_commit()
    };
    key(&mut app, "m");
    merges_loaded(&mut app, Ok(vec![merge.clone()]));
    let Some(Popup::Confirm { title, prompt, .. }) = app.popups.shown() else {
        panic!("{:?}", app.popups.shown());
    };
    assert!(
        title.starts_with("Merge 3 pull requests into trunk"),
        "{title}"
    );
    assert_eq!(prompt, "Each merges by a commit of its own.");
    let [Effect::Core(Command::Review(request))] = &key(&mut app, "<enter>")[..] else {
        panic!("nothing was sent");
    };
    assert_eq!(request.change, ReviewChange::Merge(merge));
    app.update(Message::Core(Event::Reviewed {
        request: request.clone(),
        result: Ok(()),
    }));
    assert_eq!(
        shown_status(&app).as_deref(),
        Some("Merged #5, #6 and #7 into trunk")
    );
}

#[test]
fn asks_how_to_merge_where_there_are_several_ways() {
    let mut app = app_reviewing(&[7]);
    let rebase = Merge {
        method: MergeMethod::Rebase,
        base: "main".into(),
        base_merged: None,
        message: None,
        stack: None,
        when_ready: false,
    };
    key(&mut app, "m");
    merges_loaded(&mut app, Ok(vec![merge_commit(), rebase.clone()]));
    assert_eq!(menu_title(&app), Some("Merge #7 into main"));
    key(&mut app, "r");
    assert!(matches!(app.popups.shown(), Some(Popup::Confirm { .. })));
    let [Effect::Core(Command::Review(request))] = &key(&mut app, "<enter>")[..] else {
        panic!("nothing was sent");
    };
    assert_eq!(request.change, ReviewChange::Merge(rebase));
}

#[test]
fn says_why_a_pull_request_cant_be_merged() {
    let mut app = app_reviewing(&[7]);
    key(&mut app, "m");
    merges_loaded(&mut app, Err("#7 has conflicts with main".into()));
    assert!(matches!(
        app.popups.shown(),
        Some(Popup::Alert { message, .. }) if message == "#7 has conflicts with main"
    ));
}

#[test]
fn leaves_the_merge_key_to_a_rebase_under_way() {
    let mut app = app_reviewing(&[7]);
    app.operation = Some(Operation::Rebase);
    key(&mut app, "m");
    assert_eq!(menu_title(&app), Some("Rebase options"));
}

#[test]
fn filters_the_pull_requests_by_title_author_and_number() {
    let mut app = app_reviewing(&[17, 26, 5]);
    app.reviews.list.items[2].author = "somebody".into();
    for (filter, shown) in [("PR 2", vec![26]), ("somebody", vec![5]), ("17", vec![17])] {
        app.set_filter(Searched::View(View::PullRequests), filter, true);
        let numbers: Vec<_> = app
            .reviews
            .list
            .shown_from(0)
            .map(|it| it.summary.number)
            .collect();
        assert_eq!(numbers, shown);
    }
}

fn merge_planned(app: &mut App, can_fast_forward: bool, preference: FastForwardPreference) {
    app.update(Message::Core(Event::MergePlanned {
        branch: "feature".into(),
        plan: Ok(MergePlan {
            can_fast_forward,
            preference,
        }),
    }));
}

#[test]
fn says_where_changes_are_that_git_could_not_put_back() {
    let refresh = |app: &mut App, stashed: &[&str], status| {
        let stash = stashed.iter().map(|hash| ReflogEntry {
            hash: (*hash).into(),
            timestamp: 0,
            message: "autostash".into(),
            amends: None,
        });
        app.update(Message::Core(Event::Refreshed(Ok(Box::new(Snapshot {
            stash: stash.collect(),
            ..empty_snapshot(vec![file(status, "a")])
        })))));
    };
    let alert = |app: &mut App| match app.popups.close() {
        Some(Popup::Alert { message, .. }) => Some(message),
        _ => None,
    };
    let mut app = App::new("repo".into(), Config::default(), Background::Dark);
    refresh(&mut app, &["old"], b" M");
    assert_eq!(alert(&mut app), None, "there at the start");
    refresh(&mut app, &["new", "old"], b"UU");
    assert!(alert(&mut app).is_some_and(|message| message.contains("conflict")));
    refresh(&mut app, &["old"], b" M");
    assert_eq!(alert(&mut app), None, "the newest dropped");
    refresh(&mut app, &["newer", "old"], b" M");
    assert!(alert(&mut app).is_some_and(|message| !message.contains("conflict")));
    app.alert("in use".into());
    refresh(&mut app, &["newest", "newer", "old"], b"UU");
    assert_eq!(alert(&mut app).as_deref(), Some("in use"));
    app.update(Message::PopupRead(0));
    assert!(alert(&mut app).is_some_and(|message| message.contains("conflict")));
}

#[test]
fn keeps_what_is_typed_when_something_else_wants_to_open() {
    let mut app = app_with_branches();
    key(&mut app, "n");
    type_text(&mut app, "topic");
    let opened = app.popups.shown().cloned();
    let credential = Credential::Password;
    app.update(Message::Core(Event::BranchDone {
        op: deleting(&["feature"], false, LeftWorktrees::None),
        result: Err(BranchFailure::NotMerged),
    }));
    app.update(Message::Core(Event::Rebased {
        op: RebaseOp::Step(Operation::Merge, OperationStep::Continue),
        result: conflicts(Operation::Merge),
    }));
    app.asked_messages.ask(MessageFor::Reword);
    message_read(&mut app, "gone", "message");
    app.update(Message::Core(Event::CredentialRequested(credential)));
    assert_eq!(app.popups.shown(), opened.as_ref());

    key(&mut app, "<esc>");
    assert!(matches!(app.popups.shown(), Some(Popup::Credential { .. })));
    key(&mut app, "<esc>");
    assert_eq!(confirm_title(&app), Some("Force delete branch"));
    key(&mut app, "<esc>");
    assert!(matches!(app.popups.shown(), Some(Popup::Menu(menu)) if menu.title == CONFLICTS));
    key(&mut app, "<esc>");
    assert_eq!(app.popups.shown(), None);
    assert_eq!(app.notice.as_deref(), Some("The commit has changed since"));
}

#[test]
fn offers_nothing_for_conflicts_resolved_while_it_waited() {
    let mut app = merging_app();
    refresh_during(&mut app, vec![file(b"UU", "a")], Some(Operation::Merge));
    key(&mut app, "c");
    app.update(Message::Core(Event::Rebased {
        op: RebaseOp::Step(Operation::Merge, OperationStep::Continue),
        result: conflicts(Operation::Merge),
    }));
    refresh_during(&mut app, vec![file(b"M ", "a")], Some(Operation::Merge));
    app.update(Message::Core(Event::ConflictsResolved(Operation::Merge)));
    key(&mut app, "<esc>");
    assert_eq!(confirm_title(&app), Some("Continue"));
    key(&mut app, "<esc>");
    assert_eq!(app.popups.shown(), None);
}

#[test]
fn stays_in_the_repository_while_something_is_typed() {
    let added = || {
        Message::Core(Event::WorktreeAdded {
            path: "/wt".into(),
            result: Ok(()),
        })
    };
    let mut app = app_with_branches();
    assert!(matches!(app.update(added())[..], [Effect::OpenRepo { .. }]));
    key(&mut app, "n");
    let effects = app.update(added());
    assert!(
        matches!(effects[..], [Effect::ExpireStatus { .. }]),
        "{effects:?}"
    );
}

#[test]
fn takes_no_key_meant_for_what_was_there_before_a_popup_opened() {
    let mut app = app_with_branches();
    app.update(Message::Core(Event::TagDone {
        op: TagOp::Delete("v1".into()),
        result: Err("failed".into()),
    }));
    let alert = app.popups.shown().cloned();
    assert!(matches!(alert, Some(Popup::Alert { .. })));
    for label in ["<esc>", "<enter>"] {
        key_at_once(&mut app, label);
        assert_eq!(app.popups.shown(), alert.as_ref());
    }
    app.update(Message::PopupRead(1));
    key_at_once(&mut app, "<esc>");
    assert_eq!(app.popups.shown(), None);

    key_at_once(&mut app, "n");
    app.update(Message::Core(Event::TagDone {
        op: TagOp::Delete("v1".into()),
        result: Err("failed".into()),
    }));
    for opened in [false, true] {
        assert_eq!(app.popups.shown() == alert.as_ref(), opened);
        key_at_once(&mut app, "<esc>");
    }
    assert_eq!(app.popups.shown(), alert.as_ref());
}

#[test]
fn takes_keys_at_once_where_the_last_one_asked_for_the_popup() {
    let mut app = app_with_branches();
    key_at_once(&mut app, "r");
    assert_eq!(
        rebase_planned(&mut app, "refs/heads/feature", "feature", None),
        []
    );
    key_at_once(&mut app, "<esc>");
    assert_eq!(app.popups.shown(), None);

    key_at_once(&mut app, "r");
    key_at_once(&mut app, "j");
    assert_eq!(
        rebase_planned(&mut app, "refs/heads/feature", "feature", None),
        [Effect::GiveTimeToRead(1)]
    );
    key_at_once(&mut app, "<esc>");
    assert!(app.popups.shown().is_some());
}

#[test]
fn says_what_failed_once_what_was_opened_since_is_closed() {
    let mut app = app_with_branches();
    key(&mut app, "n");
    type_text(&mut app, "topic");
    let opened = app.popups.shown().cloned();
    for error in ["first", "second"] {
        app.update(Message::Core(Event::TagDone {
            op: TagOp::Delete("v1".into()),
            result: Err(error.into()),
        }));
    }
    assert_eq!(app.popups.shown(), opened.as_ref());
    for error in ["first", "second"] {
        key(&mut app, "<esc>");
        assert!(
            matches!(app.popups.shown(), Some(Popup::Alert { message, .. }) if message == error)
        );
    }
    key(&mut app, "<esc>");
    assert_eq!(app.popups.shown(), None);
}

#[test]
fn copies_commits_and_pastes_them_oldest_first() {
    let mut app = commits_panel(4);
    assert_eq!(key(&mut app, "V"), []);
    assert_eq!(app.notice.as_deref(), Some("No copied commits"));
    key(&mut app, "C");
    key(&mut app, "j");
    key(&mut app, "j");
    key(&mut app, "C");
    assert_eq!(app.copied.shown(), ["c0", "c2"]);
    key(&mut app, "v");
    key(&mut app, "k");
    key(&mut app, "C");
    assert_eq!(
        app.copied.shown(),
        ["c0", "c1", "c2"],
        "a range not all copied is copied"
    );
    key(&mut app, "C");
    assert_eq!(app.copied.shown(), ["c0"], "and uncopied once it is");
    key(&mut app, "<esc>");
    key(&mut app, "C");
    key(&mut app, "V");
    assert_eq!(confirm_title(&app), Some("Cherry-pick"));
    let paste = RebaseOp::CherryPick(vec!["c1".into(), "c0".into()]);
    assert_eq!(key(&mut app, "<enter>"), rebase_effect(paste.clone()));
    assert_eq!(shown_status(&app).as_deref(), Some("Cherry-picking"));
    app.update(Message::Core(Event::Rebased {
        op: paste.clone(),
        result: Ok(()),
    }));
    assert_eq!(
        app.copied.shown(),
        [] as [String; 0],
        "pasted, no longer marked"
    );
    key(&mut app, "V");
    assert_eq!(
        key(&mut app, "<enter>"),
        rebase_effect(paste.clone()),
        "but pasted again"
    );
    key(&mut app, "C");
    assert_eq!(
        app.copied.shown(),
        ["c1"],
        "a copy after a paste starts afresh"
    );
    app.update(Message::Core(Event::Rebased {
        op: paste,
        result: Err(RebaseFailure::NotPutBack("in the stash".into())),
    }));
    assert_eq!(app.copied.shown(), [] as [String; 0], "pasted all the same");
    assert!(
        matches!(app.popups.shown(), Some(Popup::Alert { message, .. }) if message == "in the stash")
    );
    key(&mut app, "<esc>");
    key(&mut app, "<c-r>");
    assert_eq!(app.copied, Copied::default());
}

#[test]
fn amends_an_attribute_of_head_or_of_a_range() {
    let mut app = commits_panel(4);
    key(&mut app, "a");
    assert_eq!(
        menu_labels(&app),
        [
            (Some('a'), "Reset author".into()),
            (Some('A'), "Set author".into()),
            (Some('c'), "Add co-author".into()),
        ]
    );
    assert_eq!(
        key(&mut app, "a"),
        rebase_effect(RebaseOp::AmendAttribute {
            hashes: vec!["c0".into()],
            attribute: AuthorChange::Reset,
        })
    );
    key(&mut app, "j");
    key(&mut app, "v");
    key(&mut app, "j");
    key(&mut app, "a");
    key(&mut app, "c");
    assert!(matches!(
        app.popups.shown(),
        Some(Popup::Prompt { title, .. }) if title == "Add co-author (must look like 'Name <Email>')"
    ));
    type_text(&mut app, "Co <co@example.com>");
    assert_eq!(
        key(&mut app, "<enter>"),
        rebase_effect(RebaseOp::AmendAttribute {
            hashes: vec!["c2".into(), "c1".into()],
            attribute: AuthorChange::AddCoAuthor("Co <co@example.com>".into()),
        }),
        "oldest first"
    );
    assert_eq!(shown_status(&app).as_deref(), Some("Amending"));
    app.operation = Some(Operation::Rebase);
    assert_eq!(key(&mut app, "a"), []);
    assert_eq!(
        app.notice.as_deref(),
        Some("Can't perform this action during a rebase")
    );
}

#[test]
fn asks_to_move_a_patch_into_the_index_only_over_what_git_stashes() {
    for (status, asks) in [(b"??", false), (b" M", true), (b"A ", true)] {
        let mut app = patched_app();
        app.files.set_files(vec![file(status, "file")]);
        key(&mut app, "<c-p>");
        key(&mut app, "i");
        let title = asks.then_some("Must stash");
        assert_eq!(confirm_title(&app), title, "{status:?}");
    }
}

#[test]
fn reverts_the_selected_commits_once_confirmed() {
    let mut app = commits_panel(3);
    key(&mut app, "t");
    assert_eq!(confirm_title(&app), Some("Revert commit"));
    let prompt = |app: &App| match app.popups.shown() {
        Some(Popup::Confirm { prompt, .. }) => prompt.clone(),
        _ => String::new(),
    };
    assert_eq!(prompt(&app), "Are you sure you want to revert c0?");
    key(&mut app, "<esc>");
    key(&mut app, "v");
    key(&mut app, "j");
    key(&mut app, "t");
    assert_eq!(
        prompt(&app),
        "Are you sure you want to revert the selected commits?"
    );
    assert_eq!(
        key(&mut app, "<enter>"),
        rebase_effect(RebaseOp::Revert(vec!["c0".into(), "c1".into()]))
    );
    assert_eq!(shown_status(&app).as_deref(), Some("Reverting"));
}

#[test]
fn refuses_to_revert_a_todo_that_isnt_a_commit() {
    let mut app = rebasing_app();
    assert_eq!(key(&mut app, "t"), []);
    assert_eq!(app.popups.shown(), None);
    assert_eq!(
        app.notice.as_deref(),
        Some("Can't revert an update-ref or exec todo")
    );
}

#[test]
fn resets_the_copied_commits_by_a_click_on_reset() {
    let mut app = commits_panel(2);
    key(&mut app, "C");
    let footer = app.areas().footer;
    let click = |app: &mut App, column| {
        app.update(Message::Mouse {
            kind: Mouse::Click,
            column,
            row: footer.y,
        })
    };
    click(&mut app, footer.right() - 8);
    assert_eq!(app.copied.shown(), ["c0"], "left of (Reset)");
    click(&mut app, footer.right() - 1);
    assert_eq!(app.copied, Copied::default());
}

#[test]
fn escape_resets_the_mode_under_way_once_nothing_is_left_to_leave() {
    let mut app = commits_panel(3);
    key(&mut app, "C");
    key(&mut app, "v");
    key(&mut app, "<esc>");
    assert_eq!(app.copied.shown(), ["c0"], "the range goes first");
    assert_eq!(app.escape_hint(), Some("Reset copied commits"));
    key(&mut app, "<esc>");
    assert_eq!(app.copied, Copied::default());
    assert_eq!(app.escape_hint(), None);
}

#[test]
fn keeps_the_marked_base_to_the_branch() {
    let mut app = commits_panel(3);
    key(&mut app, "j");
    key(&mut app, "B");
    let check = |hash: &str| Effect::Core(Command::CheckMarkedBase(hash.into()));
    let effects = refresh_commits(&mut app, &["c0", "new1", "c2"], &[("c1", "new1")]);
    assert_eq!(app.marked_base.as_deref(), Some("new1"), "amended");
    assert!(!effects.contains(&check("new1")));

    let effects = refresh_commits(&mut app, &["c0"], &[]);
    assert!(effects.contains(&check("new1")), "it may not be loaded");
    assert_eq!(app.marked_base.as_deref(), Some("new1"));
    let checked = |hash: &str, in_branch| {
        Message::Core(Event::MarkedBaseChecked {
            hash: hash.into(),
            in_branch: Ok(in_branch),
        })
    };
    app.update(checked("new1", true));
    app.update(checked("marked before", false));
    assert_eq!(app.marked_base.as_deref(), Some("new1"));
    app.update(checked("new1", false));
    assert_eq!(app.marked_base, None);

    app.marked_base = Some("c1".into());
    let effects = app.update(Message::Core(Event::Refreshed(Ok(Box::new(Snapshot {
        operation: Some(Operation::Rebase),
        ..empty_snapshot(Vec::new())
    })))));
    assert!(!effects.contains(&check("c1")), "aborting gives it back");
}

#[test]
fn marks_the_base_commit_of_the_next_rebase_until_reset() {
    let mut app = commits_panel(3);
    key(&mut app, "j");
    key(&mut app, "B");
    assert_eq!(app.marked_base.as_deref(), Some("c1"));
    key(&mut app, "j");
    key(&mut app, "B");
    assert_eq!(app.marked_base.as_deref(), Some("c2"), "one at a time");
    key(&mut app, "B");
    assert_eq!(app.marked_base, None, "marked again");
    key(&mut app, "C");
    key(&mut app, "B");
    assert_eq!(app.escape_hint(), Some("Cancel marked base commit"));
    key(&mut app, "<esc>");
    assert_eq!(app.marked_base, None);
    assert_eq!(app.mode(), Some(Mode::Copied), "the other mode stays");
}

#[test]
fn marks_no_todo_as_the_base_of_a_rebase() {
    let mut app = rebasing_app();
    key(&mut app, "j");
    key(&mut app, "B");
    assert_eq!(app.marked_base, None);
    assert_eq!(
        app.notice.as_deref(),
        Some("Cannot rebase from a todo: select a commit below them")
    );
}

#[test]
fn plans_a_menu_again_once_what_was_opened_since_is_closed() {
    let plan = MergePlan {
        can_fast_forward: true,
        preference: FastForwardPreference::Either,
    };
    let merge = || {
        Message::Core(Event::MergePlanned {
            branch: "feature".into(),
            plan: Ok(plan),
        })
    };
    let rebase = || {
        Message::Core(Event::RebasePlanned {
            branch: "refs/heads/feature".into(),
            name: "feature".into(),
            base_branch: Ok(None),
        })
    };
    let upstream = || {
        Message::Core(Event::BaseBranchFound {
            branch: "feature".into(),
            result: Ok(None),
        })
    };
    let planned: [(&dyn Fn() -> Message, Effect); 3] = [
        (&merge, Effect::Core(Command::PlanMerge("feature".into()))),
        (
            &rebase,
            Effect::Core(Command::PlanRebase {
                branch: "refs/heads/feature".into(),
                name: "feature".into(),
            }),
        ),
        (
            &upstream,
            Effect::Core(Command::FindBaseBranch("feature".into())),
        ),
    ];
    for (message, plan) in planned {
        let mut app = app_with_branches();
        key(&mut app, "n");
        let opened = app.popups.shown().cloned();
        assert!(opened.is_some());
        app.update(message());
        assert_eq!(app.popups.shown(), opened.as_ref());
        assert_eq!(key(&mut app, "<esc>"), [plan]);
        app.update(message());
        assert!(matches!(app.popups.shown(), Some(Popup::Menu(_))));
        app.update(message());
        assert_eq!(key(&mut app, "<esc>"), [], "asked for twice");
    }
}

fn rebase_planned(
    app: &mut App,
    branch: &str,
    name: &str,
    base_branch: Option<&str>,
) -> Vec<Effect> {
    app.update(Message::Core(Event::RebasePlanned {
        branch: branch.into(),
        name: name.into(),
        base_branch: Ok(base_branch.map(str::to_owned)),
    }))
}

fn rebase_onto(branch: &str, marked_base: Option<&str>, interactive: bool) -> RebaseOp {
    RebaseOp::Onto(RebaseOnto {
        branch: branch.into(),
        marked_base: marked_base.map(str::to_owned),
        interactive,
    })
}

fn menu_title(app: &App) -> Option<&str> {
    match app.popups.shown() {
        Some(Popup::Menu(menu)) => Some(&menu.title),
        _ => None,
    }
}

/// Opens `feature`'s upstream options and picks `item`.
fn pick_upstream_option(app: &mut App, item: &str) -> Vec<Effect> {
    app.update(Message::Core(Event::BaseBranchFound {
        branch: "feature".into(),
        result: Ok(Some("refs/remotes/origin/main".into())),
    }));
    key(app, item)
}

#[test]
fn offers_upstream_options_for_the_selected_branch() {
    let mut app = app_with_branches();
    app.branches.items[1].upstream = tracking(1, 0);
    key(&mut app, "j");
    assert_eq!(
        key(&mut app, "u"),
        [Effect::Core(Command::FindBaseBranch("feature".into()))]
    );
    let diverged_from = |from: &str| {
        Effect::Core(Command::LoadBranchCommits {
            of: CommitsOf {
                reference: "refs/heads/feature".into(),
                diverged_from: Some(from.into()),
            },
            limit: Some(300),
            reload: false,
        })
    };
    for (item, effect) in [
        ("<enter>", diverged_from("refs/remotes/fork/topic")),
        ("b", diverged_from("refs/remotes/origin/main")),
        (
            "u",
            Effect::Core(Command::Change(Change::Branch(BranchOp::UnsetUpstream(
                "feature".into(),
            )))),
        ),
        (
            "r",
            Effect::Core(Command::PlanRebase {
                branch: "refs/remotes/fork/topic".into(),
                name: "fork/topic".into(),
            }),
        ),
    ] {
        assert_eq!(pick_upstream_option(&mut app, item), [effect], "{item}");
        assert_eq!(app.popups.shown(), None);
    }
    assert_eq!(pick_upstream_option(&mut app, "g"), []);
    assert_eq!(menu_title(&app), Some("Reset 'main' to fork/topic"));
    key(&mut app, "<esc>");
    assert_eq!(pick_upstream_option(&mut app, "s"), []);
    assert_eq!(
        key(&mut app, "<enter>"),
        [Effect::Core(Command::Change(Change::Branch(
            BranchOp::SetUpstream {
                branch: "feature".into(),
                upstream: NewUpstream {
                    remote: "origin".into(),
                    branch: "feature".into(),
                },
            }
        )))]
    );
}

#[test]
fn refuses_upstream_options_that_need_an_upstream() {
    let gone = tracking(0, 0).map(|upstream| poorgit_git::Upstream {
        status: UpstreamStatus::Gone,
        ..upstream
    });
    for (upstream, unsets) in [(None, false), (gone, true)] {
        let mut app = app_with_branches();
        app.branches.items[1].upstream = upstream;
        for item in ["<enter>", "g", "r"] {
            assert_eq!(pick_upstream_option(&mut app, item), []);
            assert_eq!(
                app.notice.take().as_deref(),
                Some(
                    "The selected branch has no upstream (or the upstream is not stored \
                     locally)"
                ),
                "{item}"
            );
        }
        assert_eq!(!pick_upstream_option(&mut app, "u").is_empty(), unsets);
        app.branches.items[1].upstream = tracking(0, 0);
        app.operation = Some(Operation::Merge);
        assert_eq!(pick_upstream_option(&mut app, "r"), []);
        assert_eq!(
            app.notice.as_deref(),
            Some("Cannot rebase while rebasing or merging")
        );

        app.branches.items.truncate(1);
        pick_upstream_option(&mut app, "<f1>");
        assert_eq!(app.popups.shown(), None, "the branch is gone");
    }
}

#[test]
fn makes_a_remote_branch_the_upstream_once_confirmed() {
    let mut app = app_with_branches();
    key(&mut app, "]");
    key(&mut app, "<enter>");
    assert_eq!(key(&mut app, "u"), []);
    assert!(matches!(
        app.popups.shown(),
        Some(Popup::Confirm { prompt, .. }) if prompt == "Are you sure you want to set the \
            upstream branch of 'main' to 'origin/topic'?"
    ));
    assert_eq!(
        key(&mut app, "<enter>"),
        [Effect::Core(Command::Change(Change::Branch(
            BranchOp::SetUpstream {
                branch: "main".into(),
                upstream: NewUpstream {
                    remote: "origin".into(),
                    branch: "topic".into(),
                },
            }
        )))]
    );
    app.branches.items[0].head = false;
    assert_eq!(key(&mut app, "u"), []);
    assert_eq!(app.popups.shown(), None);
    assert_eq!(app.notice.as_deref(), Some(NO_BRANCH_CHECKED_OUT));
}

#[test]
fn offers_to_rebase_onto_a_branch_or_the_base_branch() {
    let mut app = app_with_branches();
    key(&mut app, "j");
    assert_eq!(
        key(&mut app, "r"),
        [Effect::Core(Command::PlanRebase {
            branch: "refs/heads/feature".into(),
            name: "feature".into()
        })]
    );
    let base = "refs/remotes/origin/main";
    for (picked, op) in [
        ("s", rebase_onto("refs/heads/feature", None, false)),
        ("i", rebase_onto("refs/heads/feature", None, true)),
        ("b", rebase_onto(base, None, false)),
    ] {
        rebase_planned(&mut app, "refs/heads/feature", "feature", Some(base));
        assert_eq!(menu_title(&app), Some("Rebase 'main'"));
        assert_eq!(
            menu_labels(&app),
            [
                (Some('s'), "Simple rebase onto 'feature'".into()),
                (Some('i'), "Interactive rebase onto 'feature'".into()),
                (Some('b'), "Rebase onto base branch (origin/main)".into()),
            ]
        );
        assert_eq!(key(&mut app, picked), rebase_effect(op));
    }
    assert_eq!(shown_status(&app).as_deref(), Some("Rebasing"));
}

#[test]
fn rebases_onto_a_remote_branch() {
    let mut app = app_with_branches();
    key(&mut app, "]");
    key(&mut app, "<enter>");
    assert_eq!(
        key(&mut app, "r"),
        [Effect::Core(Command::PlanRebase {
            branch: "refs/remotes/origin/topic".into(),
            name: "origin/topic".into()
        })]
    );
}

#[test]
fn rebases_no_branch_onto_itself_but_onto_its_base_branch() {
    let mut app = app_with_branches();
    assert_eq!(key(&mut app, "r").len(), 1);
    for picked in ["s", "i", "b"] {
        rebase_planned(&mut app, "refs/heads/main", "main", None);
        assert_eq!(key(&mut app, picked), [], "{picked}");
    }
    assert_eq!(
        app.notice.as_deref(),
        Some("Couldn't determine base branch")
    );
    rebase_planned(&mut app, "refs/heads/main", "main", Some("refs/heads/dev"));
    assert_eq!(
        key(&mut app, "b"),
        rebase_effect(rebase_onto("refs/heads/dev", None, false))
    );
}

#[test]
fn rebases_a_detached_head_onto_its_base_branch() {
    let mut app = app_with_branches();
    app.head = Some(Head::Detached("abc".into()));
    app.branches.items[0].detached = true;
    assert_eq!(
        key(&mut app, "r"),
        [Effect::Core(Command::PlanRebase {
            branch: "HEAD".into(),
            name: "main".into()
        })]
    );
    rebase_planned(&mut app, "HEAD", "main", Some("refs/heads/dev"));
    assert_eq!(menu_title(&app), Some("Rebase 'HEAD'"));
    assert_eq!(key(&mut app, "s"), []);
    assert_eq!(
        app.notice.as_deref(),
        Some("You cannot rebase a branch onto itself")
    );
}

#[test]
fn refuses_to_rebase_onto_a_branch_while_rebasing_or_merging() {
    let mut app = app_with_branches();
    let hinted = |app: &App| {
        app.focused_hints()
            .iter()
            .any(|(hint, _)| *hint == "Rebase")
    };
    assert!(hinted(&app));
    app.operation = Some(Operation::Merge);
    assert_eq!(key(&mut app, "r"), []);
    assert_eq!(
        app.notice.as_deref(),
        Some("Cannot rebase while rebasing or merging")
    );
    assert!(!hinted(&app));
}

#[test]
fn rebases_from_the_marked_base_which_is_then_unmarked() {
    let conflicts = || RebaseFailure::Conflicts {
        operation: Some(Operation::Rebase),
        left: Vec::new(),
    };
    for (result, marked) in [
        (Ok(()), None),
        (Err(conflicts()), None),
        (Err(RebaseFailure::Failed("no".into())), Some("c1")),
    ] {
        let mut app = app_with_branches();
        app.marked_base = Some("c1".into());
        rebase_planned(&mut app, "refs/heads/feature", "feature", None);
        assert_eq!(menu_title(&app), Some("Rebase 'main' from marked base"));
        let op = rebase_onto("refs/heads/feature", Some("c1"), false);
        assert_eq!(key(&mut app, "s"), rebase_effect(op.clone()));
        app.update(Message::Core(Event::Rebased { op, result }));
        assert_eq!(app.marked_base.as_deref(), marked);
    }
}

#[test]
fn shows_the_todos_of_an_interactive_rebase_onto_a_branch() {
    let mut app = app_with_branches();
    app.commits_tab = CommitsTab::Reflog;
    app.update(Message::Core(Event::Rebased {
        op: rebase_onto("refs/heads/feature", None, true),
        result: Ok(()),
    }));
    assert_eq!(app.focused, Panel::Commits);
    assert_eq!(app.view(Panel::Commits), View::Commits);
}

#[test]
fn asks_before_a_rebase_onto_a_branch_or_a_merge_loses_anything() {
    let mut app = app_with_branches();
    let accepted = vec![DiscardLoss::Ignored(vec![".env".into()])];
    let merge = RebaseOp::Merge {
        branch: "feature".into(),
        variant: MergeVariant::Regular,
    };
    for (read, op, title, loses) in [
        (
            1,
            rebase_onto("refs/heads/feature", None, false),
            "Rebase branch",
            "Rebasing discards the following for good.",
        ),
        (2, merge, "Merge", "This discards the following for good."),
    ] {
        app.update(Message::Core(Event::Rebased {
            op: op.clone(),
            result: Err(RebaseFailure::WouldLose(accepted.clone())),
        }));
        assert_eq!(confirm_title(&app), Some(title));
        assert!(
            matches!(app.popups.shown(), Some(Popup::Confirm { prompt, .. }) if prompt.starts_with(loses))
        );
        app.update(Message::PopupRead(read));
        let accepted = accepted.clone();
        assert_eq!(
            key(&mut app, "<enter>"),
            [Effect::Core(Command::Change(Change::Rebase {
                op,
                accepted,
                head: None,
            }))]
        );
    }
}

#[test]
fn copies_from_one_list_at_a_time() {
    let mut app = commits_panel(2);
    key(&mut app, "C");
    app.reflog.items = vec![ReflogEntry {
        hash: "r0".into(),
        timestamp: 0,
        message: String::new(),
        amends: None,
    }];
    key(&mut app, "]");
    key(&mut app, "C");
    assert_eq!(app.copied.shown(), ["r0"]);
}

#[test]
fn merges_a_branch_into_the_checked_out_one_as_lazygit() {
    let mut app = app_with_branches();
    assert_eq!(key(&mut app, "M"), []);
    assert_eq!(
        app.notice.as_deref(),
        Some("You cannot merge a branch into itself")
    );
    key(&mut app, "j");
    assert_eq!(
        key(&mut app, "M"),
        [Effect::Core(Command::PlanMerge("feature".into()))]
    );
    merge_planned(&mut app, true, FastForwardPreference::Either);
    assert_eq!(
        menu_labels(&app),
        [
            (Some('m'), "Regular merge (fast-forward)".into()),
            (Some('n'), "Regular merge (with merge commit)".into()),
            (Some('s'), "Squash merge and leave uncommitted".into()),
            (Some('S'), "Squash merge and commit".into()),
        ]
    );
    assert_eq!(
        key(&mut app, "n"),
        rebase_effect(RebaseOp::Merge {
            branch: "feature".into(),
            variant: MergeVariant::NonFastForward,
        })
    );
    assert_eq!(shown_status(&app).as_deref(), Some("Merging"));

    merge_planned(&mut app, false, FastForwardPreference::Either);
    assert_eq!(
        menu_labels(&app)[..2],
        [
            (Some('m'), "Regular merge (with merge commit)".into()),
            (Some('f'), "Regular merge (fast-forward)".into()),
        ]
    );
    assert_eq!(key(&mut app, "f"), []);
    assert_eq!(
        app.notice.as_deref(),
        Some("Cannot fast-forward 'main' to 'feature'")
    );

    merge_planned(&mut app, true, FastForwardPreference::NonFastForward);
    assert_eq!(
        menu_labels(&app)[0],
        (Some('m'), "Regular merge (with merge commit)".into()),
        "as merge.ff or git.merging.args prefer"
    );
    assert_eq!(
        key(&mut app, "S"),
        rebase_effect(RebaseOp::SquashMerge {
            branch: "feature".into(),
            message: "Squash merge feature into main".into(),
            commit: true,
        })
    );
}

#[test]
fn refuses_to_squash_merge_over_staged_changes() {
    let mut app = app_with_branches();
    app.files.set_files(vec![file(b"M ", "a")]);
    key(&mut app, "j");
    merge_planned(&mut app, true, FastForwardPreference::Either);
    assert_eq!(key(&mut app, "s"), []);
    assert_eq!(
        app.notice.as_deref(),
        Some("Cannot squash merge while there are staged changes")
    );
}

#[test]
fn offers_to_abort_a_squash_merge_that_stopped_for_conflicts() {
    let mut app = app_with_branches();
    for commit in [false, true] {
        app.update(Message::Core(Event::Rebased {
            op: RebaseOp::SquashMerge {
                branch: "feature".into(),
                message: String::new(),
                commit,
            },
            result: conflicts(Operation::SquashMerge),
        }));
        assert_eq!(menu_labels(&app)[1], (Some('a'), "Abort the merge".into()));
    }
}

#[test]
fn shows_a_branchs_commits_in_place_of_the_branches() {
    let mut app = app_with_branches();
    key(&mut app, "j");
    assert_eq!(
        key(&mut app, "<enter>"),
        [Effect::Core(Command::LoadBranchCommits {
            of: CommitsOf::new("refs/heads/feature"),
            limit: Some(300),
            reload: false,
        })]
    );
    let effects = app.update(Message::Core(Event::BranchCommitsLoaded {
        of: CommitsOf::new("refs/heads/feature"),
        limit: Some(300),
        reload: false,
        result: Ok(vec![
            git_commit("f1", &["f0"]),
            git_commit("f0", &["base"]),
            git_commit("base", &[]),
        ]
        .into()),
    }));
    assert_eq!(app.view(Panel::Branches), View::BranchCommits);
    assert_eq!(commit_render(&effects).as_deref(), Some("f1"));
    key(&mut app, "v");
    key(&mut app, "j");
    key(&mut app, "C");
    assert_eq!(app.copied.shown(), ["f1", "f0"]);
    key(&mut app, "<esc>");
    assert_eq!(
        app.view(Panel::Branches),
        View::BranchCommits,
        "escape ends the range first"
    );
    assert_eq!(
        app.branch_commits
            .as_ref()
            .map(|commits| commits.commits.listed.list.range),
        Some(None)
    );
    assert_eq!(
        key(&mut app, "<enter>"),
        [Effect::Core(Command::LoadCommitFiles {
            id: 1,
            hash: "f0".into()
        })]
    );
    files_read(
        &mut app,
        "f0",
        Ok(changes("f1", vec![file(b"A ", "added")])),
    );
    assert_eq!(app.view(Panel::Branches), View::CommitFiles);
    assert_eq!(app.view(Panel::Commits), View::Commits, "the commits stay");
    assert_eq!(app.pane_title(PaneId::Main), "Patch");
    key(&mut app, "<esc>");
    assert_eq!(app.view(Panel::Branches), View::BranchCommits);
    key(&mut app, "<esc>");
    assert_eq!(app.view(Panel::Branches), View::LocalBranches);
    key(&mut app, "]");
    key(&mut app, "<enter>");
    key(&mut app, "<enter>");
    assert_eq!(app.view(Panel::Branches), View::RemoteBranches);
    assert_eq!(
        key(&mut app, "<enter>"),
        [Effect::Core(Command::LoadBranchCommits {
            of: CommitsOf::new("refs/remotes/origin/topic"),
            limit: Some(300),
            reload: false,
        })]
    );
}

#[test]
fn selects_among_the_commits_of_a_divergence() {
    let mut app = app_with_branches();
    let load = |app: &mut App, reload, remote: &[&str], local: &[&str]| {
        let commits = |hashes: &[&str]| -> Vec<GitCommit> {
            let commits = hashes.iter().map(|hash| git_commit(hash, &["base"]));
            commits.collect()
        };
        app.update(Message::Core(Event::BranchCommitsLoaded {
            of: CommitsOf {
                reference: "refs/heads/feature".into(),
                diverged_from: Some("refs/remotes/origin/feature".into()),
            },
            limit: Some(300),
            reload,
            result: Ok(GraphedCommits::diverged(commits(remote), commits(local))),
        }))
    };
    let selected = |app: &App| {
        let commits = &app.branch_commits.as_ref()?.commits.listed;
        commits.selected().map(|commit| commit.hash.clone())
    };
    load(&mut app, false, &["r1", "r0"], &["l1", "l0"]);
    let top = layout::inner(app.areas().panel(Panel::Branches));
    for (row, expected) in [(1, "r1"), (5, "l0"), (3, "l0"), (4, "l1"), (6, "l1")] {
        mouse(&mut app, Mouse::Click, top.x, top.y + row);
        assert_eq!(selected(&app).as_deref(), Some(expected), "row {row}");
    }

    key(&mut app, "<up>");
    key(&mut app, "v");
    assert_eq!(
        commit_render(&key(&mut app, "<down>")).as_deref(),
        Some("l1"),
        "the sides have no diff in common"
    );
    load(&mut app, true, &["r2", "r1", "r0"], &["l2", "l1", "l0"]);
    assert_eq!(
        app.branch_commits
            .as_ref()
            .map(|shown| shown.commits.listed.list.selected_range()),
        Some(2..=4),
        "commits fetched leave the same ones selected"
    );
    key(&mut app, "<esc>");
    key(&mut app, "<home>");
    for expected in ["r0", "l0"] {
        key(&mut app, "<end>");
        assert_eq!(selected(&app).as_deref(), Some(expected));
    }

    let long: Vec<String> = (0..50).map(|index| format!("r{index}")).collect();
    let long: Vec<&str> = long.iter().map(String::as_str).collect();
    let offset = |app: &App| {
        let shown = app.branch_commits.as_ref();
        shown.map(|shown| {
            (
                shown.commits.listed.list.selected,
                shown.commits.listed.list.offset,
            )
        })
    };
    load(&mut app, false, &long[40..], &["l0"]);
    key(&mut app, "<end>");
    key(&mut app, "<end>");
    let height = app.panel_height(Panel::Branches);
    load(&mut app, true, &long, &["l0"]);
    assert_eq!(
        offset(&app),
        Some((50, 51 - height)),
        "what is selected stays in view"
    );
    key(&mut app, "<enter>");
    files_read(
        &mut app,
        "l0",
        Ok(changes("base", vec![file(b"A ", "added")])),
    );
    assert_eq!(app.view(Panel::Branches), View::CommitFiles);
    load(&mut app, true, &long, &["l0"]);
    assert_eq!(offset(&app), Some((50, 51 - height)), "below its files");
    key(&mut app, "<esc>");

    load(&mut app, true, &[], &[]);
    assert_eq!(selected(&app), None);
    mouse(&mut app, Mouse::Click, top.x, top.y + 1);
    assert_eq!(selected(&app), None);
}

#[test]
fn reads_all_of_a_branchs_commits_once_the_selection_nears_the_last_read() {
    let mut app = app_with_branches();
    let of = CommitsOf::new("refs/heads/feature");
    let load = |app: &mut App, count: usize, limit, reload| {
        let commits = (0..count).map(|index| git_commit(&format!("c{index}"), &[]));
        app.update(Message::Core(Event::BranchCommitsLoaded {
            of: of.clone(),
            limit,
            reload,
            result: Ok(commits.collect::<Vec<_>>().into()),
        }));
        app.list_len(Panel::Branches)
    };
    let all = Effect::Core(Command::LoadBranchCommits {
        of: of.clone(),
        limit: None,
        reload: true,
    });
    load(&mut app, 299, Some(300), false);
    assert!(!key(&mut app, ">").contains(&all), "there are no more");

    load(&mut app, 300, Some(300), false);
    assert!(!key(&mut app, "j").contains(&all));
    assert!(key(&mut app, ">").contains(&all));
    assert_eq!(load(&mut app, 400, None, true), 400);
    assert_eq!(load(&mut app, 300, Some(300), true), 400, "read before");
    let effects = app.update(Message::Core(Event::Refreshed(Ok(Box::new(
        empty_snapshot(Vec::new()),
    )))));
    assert!(effects.contains(&all), "a refresh reads them all too");

    load(&mut app, 300, Some(300), false);
    assert_eq!(key(&mut app, "/"), [all], "to search");
    type_text(&mut app, "c350");
    key(&mut app, "<enter>");
    load(&mut app, 300, Some(300), true);
    load(&mut app, 400, None, true);
    let shown = app.branch_commits.as_ref();
    assert_eq!(
        shown.map(|shown| shown.commits.listed.list.selected),
        Some(350)
    );
}

#[test]
fn reads_a_branchs_commits_again_on_a_refresh() {
    let mut app = app_with_branches();
    let loaded = |app: &mut App, reload, result| {
        app.update(Message::Core(Event::BranchCommitsLoaded {
            of: CommitsOf::new("refs/heads/feature"),
            limit: Some(300),
            reload,
            result,
        }))
    };
    let commits = |hashes: &[&str]| -> GraphedCommits {
        let commits: Vec<GitCommit> = hashes.iter().map(|hash| git_commit(hash, &[])).collect();
        commits.into()
    };
    loaded(&mut app, false, Ok(commits(&["f1", "f0"])));
    key(&mut app, "j");
    let effects = app.update(Message::Core(Event::Refreshed(Ok(Box::new(
        empty_snapshot(Vec::new()),
    )))));
    assert!(effects.contains(&Effect::Core(Command::LoadBranchCommits {
        of: CommitsOf::new("refs/heads/feature"),
        limit: Some(300),
        reload: true,
    })));
    loaded(&mut app, true, Ok(commits(&["f2", "f1", "f0"])));
    let shown = app.branch_commits.as_ref().map(|shown| {
        (
            shown.commits.listed.items.len(),
            shown.commits.listed.list.selected,
        )
    });
    assert_eq!(shown, Some((3, 1)), "the selection stays");
    key(&mut app, "<esc>");
    loaded(&mut app, true, Ok(commits(&["f2"])));
    assert!(
        app.branch_commits.is_none(),
        "closed meanwhile, it stays closed"
    );
    loaded(&mut app, false, Ok(commits(&["f1"])));
    loaded(&mut app, true, Err("there is no refs/heads/feature".into()));
    assert!(app.branch_commits.is_none(), "deleted, it closes");
    assert_eq!(
        app.notice.as_deref(),
        Some("there is no refs/heads/feature")
    );
}

#[test]
fn refuses_to_fast_forward_what_lazygit_does() {
    let gone = Some(poorgit_git::Upstream {
        reference: "refs/remotes/fork/topic".into(),
        remote: "fork".into(),
        branch: "topic".into(),
        status: UpstreamStatus::Gone,
        push_replaces: None,
    });
    for (upstream, message) in [
        (None, "Cannot fast-forward a branch with no upstream"),
        (
            gone,
            "Cannot fast-forward a branch whose remote is not registered locally",
        ),
        (
            tracking(1, 0),
            "Cannot fast-forward a branch with commits to push",
        ),
        (
            tracking_local(),
            "Cannot fast-forward a branch tracking a local branch",
        ),
    ] {
        let mut app = app_on_branch(upstream, false);
        key(&mut app, "3");
        assert_eq!(key(&mut app, "f"), [], "{message}");
        assert!(
            matches!(app.popups.shown(), Some(Popup::Alert { title, message: said, .. })
                if title == "Error" && said == message),
            "{:?}",
            app.popups.shown()
        );
    }
}

#[test]
fn pulls_from_and_pushes_to_an_upstream_that_isnt_stored_here() {
    let mut upstream = poorgit_git::Upstream {
        reference: "refs/heads/theirs".into(),
        remote: "https://example.com/fork".into(),
        branch: "theirs".into(),
        status: UpstreamStatus::NotStored,
        push_replaces: None,
    };
    let mut app = app_on_branch(Some(upstream.clone()), false);
    let pull = SyncOp::Pull {
        branch: "topic".into(),
        upstream: None,
        reconcile: None,
    };
    assert_eq!(
        key(&mut app, "p"),
        [Effect::Core(Command::Change(Change::Sync(pull)))]
    );
    let mut app = app_on_branch(Some(upstream.clone()), false);
    assert_eq!(key(&mut app, "P"), push_effect(None, PushTarget::Upstream));
    // As `gh pr checkout` leaves one that the author alone can push to.
    upstream.reference = "refs/pull/1/head".into();
    let mut app = app_on_branch(Some(upstream), false);
    assert_eq!(key(&mut app, "P"), []);
    assert!(matches!(
        app.popups.shown(),
        Some(Popup::Prompt { input, .. }) if input.text() == "fork topic"
    ));
}

#[test]
fn pushes_to_the_upstream_and_not_twice() {
    let mut app = app_on_branch(tracking(1, 0), false);
    assert_eq!(key(&mut app, "P"), push_effect(None, PushTarget::Upstream));
    assert_eq!(app.branch_operation("topic"), Some("Pushing"));
    assert_eq!(shown_status(&app), None, "shown on the branch instead");
    assert_eq!(key(&mut app, "P"), [], "nothing has changed since");
    app.update(queued(vec![Change::StageAll]));
    assert_eq!(app.branch_operation("topic"), Some("Pushing"));
    let push = SyncOp::Push {
        branch: "topic".into(),
        lease: None,
        target: PushTarget::Upstream,
    };
    assert_eq!(
        app.update(Message::Core(Event::Synced {
            op: push,
            result: Ok(())
        })),
        []
    );
    assert_eq!(app.branch_operation("topic"), None);
    assert_eq!(
        key(&mut app, "p"),
        [Effect::Core(Command::Change(Change::Sync(SyncOp::Pull {
            branch: "topic".into(),
            upstream: None,
            reconcile: None
        })))]
    );
    assert_eq!(app.branch_operation("topic"), Some("Pulling"));
}

/// That these changes wait, and none runs.
fn queued(waiting: Vec<Change>) -> Message {
    queue_changed(Vec::new(), waiting)
}

/// That these changes run and wait, numbered from 1.
fn queue_changed(running: Vec<Change>, waiting: Vec<Change>) -> Message {
    let running_count = running.len();
    let mut sent = (1..)
        .zip(running.into_iter().chain(waiting))
        .map(|(id, change)| {
            let change = change.into();
            SentChange { id, change }
        });
    Message::Core(Event::QueueChanged(Unfinished {
        running: sent.by_ref().take(running_count).collect(),
        waiting: sent.collect(),
    }))
}

#[test]
fn cancels_a_change_from_the_queue_menu() {
    let fetch = || Change::Sync(SyncOp::Fetch);
    let commit = || Change::Commit(CommitOp::Amend);
    let mut app = app_with_branches();
    assert_eq!(key(&mut app, "&"), []);
    assert_eq!(app.notice.as_deref(), Some("Nothing is running or queued"));
    assert_eq!(app.popups.shown(), None);

    app.update(queue_changed(
        vec![fetch(), commit()],
        vec![Change::StageAll],
    ));
    for (item, effects, notice) in [
        (0, vec![Effect::Core(Command::Cancel(1))], None),
        (
            1,
            vec![],
            Some("'Amend commit' is already running, and stopping it could leave it half done"),
        ),
        (2, vec![Effect::Core(Command::Cancel(3))], None),
    ] {
        key(&mut app, "&");
        assert_eq!(
            labels_shown(&app),
            [
                "Fetch (running)",
                "Amend commit (running)",
                "Stage all files (queued)"
            ]
        );
        for _ in 0..item {
            key(&mut app, "j");
        }
        assert_eq!(key(&mut app, "<enter>"), effects, "{item}");
        assert_eq!(app.notice.as_deref(), notice);
        assert_eq!(app.popups.shown(), None);
    }
}

#[test]
fn keeps_the_queue_menu_in_place_as_changes_finish() {
    let mut app = app_with_branches();
    app.update(queue_changed(
        vec![Change::StageAll],
        vec![Change::Sync(SyncOp::Fetch)],
    ));
    key(&mut app, "&");
    app.update(Message::Core(Event::QueueChanged(Unfinished {
        running: vec![SentChange {
            id: 2,
            change: Change::Sync(SyncOp::Fetch).into(),
        }],
        waiting: vec![SentChange {
            id: 3,
            change: Change::Commit(CommitOp::Amend).into(),
        }],
    })));
    assert_eq!(
        labels_shown(&app),
        [
            "Stage all files (finished)",
            "Fetch (running)",
            "Amend commit (queued)"
        ]
    );
    assert_eq!(key(&mut app, "<enter>"), []);
    assert_eq!(
        app.notice.as_deref(),
        Some("'Stage all files' has already finished")
    );
}

#[test]
fn says_only_what_else_was_cancelled_with_a_change() {
    let fetch = || Change::Sync(SyncOp::Fetch);
    let mut app = app_with_branches();
    app.sync(SyncOp::Fetch);
    let cancelled = |changes| {
        Message::Core(Event::Cancelled(Cancelled {
            after: "Fetch".into(),
            by_user: true,
            changes,
        }))
    };
    app.update(cancelled(vec![fetch()]));
    assert_eq!(app.popups.shown(), None);
    assert_eq!(app.sync(SyncOp::Fetch).len(), 1, "it is no longer queued");
    app.update(cancelled(vec![fetch(), Change::StageAll]));
    assert_eq!(
        alert_message(&app),
        Some(
            "'Fetch' was cancelled. What was queued after it and depends on it was \
             cancelled too:\n\n- Stage all files"
        )
    );
}

#[test]
fn says_that_a_sync_was_stopped_without_an_alert() {
    let mut app = app_with_branches();
    app.sync(SyncOp::Fetch);
    app.update(Message::Core(Event::Synced {
        op: SyncOp::Fetch,
        result: Err(SyncFailure::Stopped),
    }));
    assert_eq!(app.popups.shown(), None);
    assert_eq!(shown_status(&app).as_deref(), Some("Stopped: Fetch"));
}

#[test]
fn pushes_each_selected_branch_and_asks_about_each_in_turn() {
    let stored = |ahead, behind| UpstreamStatus::Tracking { ahead, behind };
    let diverged = |name: &str| {
        let mut branch = tracking_on(name, false, "origin", stored(1, 1));
        if let Some(upstream) = &mut branch.upstream {
            upstream.push_replaces = Some(topic_on_fork(name));
        }
        branch
    };
    let push = |name: &str, lease, target| {
        Effect::Core(Command::Change(Change::Sync(SyncOp::Push {
            branch: name.into(),
            lease,
            target,
        })))
    };
    let mut app = app_with_local_branches(vec![
        tracking_on("main", true, "origin", stored(1, 0)),
        diverged("old"),
        diverged("older"),
        branch("new", false),
        tracking_on("topic", false, "origin", stored(1, 0)),
    ]);
    for _ in 0..4 {
        key(&mut app, "<shift+down>");
    }
    let plain = |name| push(name, None, PushTarget::Upstream);
    assert_eq!(key(&mut app, "P"), [plain("main"), plain("topic")]);

    let asked = |app: &App| match app.popups.shown() {
        Some(Popup::Confirm { prompt, .. }) => prompt.clone(),
        Some(Popup::Prompt { title, input, .. }) => format!("{title}: {}", input.text()),
        popup => format!("{popup:?}"),
    };
    assert!(
        asked(&app).starts_with("'old' has diverged"),
        "{}",
        asked(&app)
    );
    key(&mut app, "<esc>");
    assert!(
        asked(&app).starts_with("'older' has diverged"),
        "{}",
        asked(&app)
    );
    assert_eq!(
        key_at_once(&mut app, "<enter>"),
        [],
        "it can't have been read yet"
    );
    let forced = push("older", Some(topic_on_fork("older")), PushTarget::Upstream);
    let effects = key(&mut app, "<enter>");
    assert!(effects.contains(&forced), "{effects:?}");
    assert_eq!(
        asked(&app),
        "Enter upstream of 'new' as '<remote> <branchname>': origin new"
    );
    let upstream = NewUpstream {
        remote: "origin".into(),
        branch: "new".into(),
    };
    assert_eq!(
        key(&mut app, "<enter>"),
        [push("new", None, PushTarget::New(upstream))]
    );
    assert_eq!(app.popups.shown(), None);
}

#[test]
fn queues_syncs_behind_one_another() {
    let push = |name: &str| SyncOp::Push {
        branch: name.into(),
        lease: None,
        target: PushTarget::Upstream,
    };
    let mut app = app_with_local_branches(vec![branch("main", true), branch("topic", false)]);
    app.focus_side_panel(Panel::Branches);
    for name in ["main", "topic"] {
        assert_eq!(app.sync(push(name)).len(), 1);
    }
    for name in ["main", "topic"] {
        assert_eq!(app.sync(push(name)), [], "a key pressed twice");
    }
    app.changed_since_syncs();
    assert_eq!(app.sync(push("topic")).len(), 1, "it may have more to push");

    let waiting = vec![Change::Sync(push("topic")), Change::Sync(push("topic"))];
    app.update(queued(waiting));
    assert_eq!(app.branch_operation_later("main"), Some("Pushing"));
    assert_eq!(app.branch_operation_later("topic"), Some("Queued"));

    app.update(queued(vec![Change::Sync(push("topic"))]));
    app.update(Message::Core(Event::Synced {
        op: push("main"),
        result: Ok(()),
    }));
    assert_eq!(app.branch_operation_later("main"), None);
    assert_eq!(app.branch_operation_later("topic"), Some("Pushing"));

    app.update(Message::Core(Event::Cancelled(Cancelled {
        after: "Push main".into(),
        by_user: false,
        changes: vec![Change::Sync(push("topic")), Change::Sync(push("topic"))],
    })));
    assert_eq!(app.branch_operation_later("topic"), None);
}

#[test]
fn shows_the_pushes_of_a_branch_in_one_place_whichever_ends_first() {
    let push = |lease, target| SyncOp::Push {
        branch: "main".into(),
        lease,
        target,
    };
    let to = |remote: &str| {
        let (remote, branch) = (remote.into(), "main".into());
        push(None, PushTarget::New(NewUpstream { remote, branch }))
    };
    let app_pushing_twice = || {
        let mut app = app_with_local_branches(vec![branch("main", true)]);
        key(&mut app, "3");
        app.sync(to("origin"));
        key(&mut app, "]");
        assert_eq!(app.view(Panel::Branches), View::Remotes);
        app.sync(to("fork"));
        app
    };

    let mut app = app_pushing_twice();
    app.update(Message::Core(Event::Cancelled(Cancelled {
        after: "Push main".into(),
        by_user: true,
        changes: vec![Change::Sync(to("fork"))],
    })));
    assert_eq!(app.branch_operation("main"), Some("Pushing"));
    assert_eq!(shown_status(&app), None);

    let mut app = app_pushing_twice();
    key(&mut app, "[");
    app.update(Message::Core(Event::Synced {
        op: to("origin"),
        result: Ok(()),
    }));
    app.sync(push(Some(topic_on_fork("main")), PushTarget::Upstream));
    app.update(queued(vec![Change::Sync(to("fork"))]));
    assert_eq!(
        app.branch_operation_later("main"),
        Some("Pushing"),
        "an answer goes ahead of what waits"
    );
}

#[test]
fn shows_that_deletions_and_checkouts_wait() {
    let mut app = app_with_branches();
    app.focus_side_panel(Panel::Branches);
    let deletion = BranchDeletion {
        names: vec!["feature".into()],
        force: false,
        worktrees: LeftWorktrees::default(),
        upstreams: Vec::new(),
    };
    app.delete(deletion.clone());
    for (waiting, expected) in [
        (vec![Change::Branch(BranchOp::Delete(deletion))], "Queued"),
        (vec![], "Deleting"),
    ] {
        app.update(queued(waiting));
        assert_eq!(app.branch_operation_later("feature"), Some(expected));
    }
}

#[test]
fn offers_to_merge_or_rebase_a_pull_that_must_be_told() {
    let pull = |reconcile| SyncOp::Pull {
        branch: "topic".into(),
        upstream: None,
        reconcile,
    };
    for (chosen, reconcile) in [("m", Reconcile::Merge), ("r", Reconcile::Rebase)] {
        let mut app = app_on_branch(tracking(1, 1), false);
        assert_eq!(
            key(&mut app, "p"),
            [Effect::Core(Command::Change(Change::Sync(pull(None))))]
        );
        app.update(Message::Core(Event::Synced {
            op: pull(None),
            result: Err(SyncFailure::Diverged),
        }));
        assert_eq!(app.branch_operation("topic"), None);
        assert!(matches!(
            app.popups.shown(),
            Some(Popup::Menu(menu)) if menu.title == "'topic' and its upstream have diverged"
        ));
        assert_eq!(
            key(&mut app, chosen),
            [Effect::Core(Command::Change(Change::Sync(pull(Some(
                reconcile
            )))))]
        );
        assert_eq!(app.popups.shown(), None);
    }
}

#[test]
fn focuses_the_local_branches_to_check_out() {
    let mut app = app_with_reflog_and_tags();
    key(&mut app, "3");
    key(&mut app, "[");
    key(&mut app, "[");
    assert_eq!(app.view(Panel::Branches), View::Tags);
    let effects = key(&mut app, "<space>");
    assert_eq!(app.focused, Panel::Branches);
    assert_eq!(app.view(Panel::Branches), View::LocalBranches);
    assert_eq!(log_render(&effects).as_deref(), Some("refs/heads/main"));
    assert_eq!(
        effects.last(),
        Some(&Effect::Core(Command::Change(Change::Branch(
            BranchOp::Checkout("refs/tags/v1".into())
        ))))
    );

    key(&mut app, "4");
    key(&mut app, "]");
    assert_eq!(app.view(Panel::Commits), View::Reflog);
    key(&mut app, "<space>");
    let effects = key(&mut app, "<enter>");
    assert_eq!(app.focused, Panel::Branches);
    assert_eq!(
        effects.last(),
        Some(&Effect::Core(Command::Change(Change::Branch(
            BranchOp::Checkout("r0".into())
        ))))
    );
    let renders = effects
        .iter()
        .filter(|effect| matches!(effect, Effect::Render { .. }))
        .count();
    assert_eq!(renders, 1, "{effects:?}");
}

#[test]
fn asks_about_what_is_in_the_way_of_a_checkout() {
    let accepted = vec![DiscardLoss::Ignored(vec!["local.conf".into()])];
    let mut app = app_with_local_branches(vec![branch("main", true), branch("topic", false)]);
    key(&mut app, "3");
    key(&mut app, "j");
    let checkout = BranchOp::Checkout("topic".into());
    key(&mut app, "<space>");
    app.update(Message::Core(Event::BranchDone {
        op: checkout.clone(),
        result: Err(BranchFailure::Losing(accepted.clone())),
    }));
    assert_eq!(app.branch_operation("topic"), None);
    assert!(matches!(
        app.popups.shown(),
        Some(Popup::Confirm { title, prompt, .. })
            if title == "Checkout branch" && prompt.ends_with("- ignored: local.conf")
    ));
    let answered = |stashes| {
        Effect::Core(Command::Change(Change::Checkout(Checkout {
            op: checkout.clone(),
            stashes,
            accepted: accepted.clone(),
        })))
    };
    assert_eq!(key(&mut app, "<enter>").last(), Some(&answered(false)));
    app.update(Message::Core(Event::BranchDone {
        op: checkout.clone(),
        result: Err(BranchFailure::ChangesInTheWay {
            accepted: accepted.clone(),
        }),
    }));
    assert_eq!(app.branch_operation("topic"), None);
    assert!(matches!(
        app.popups.shown(),
        Some(Popup::Confirm { title, prompt, .. })
            if title == "Autostash?"
                && prompt == "You must stash and pop your changes to bring them across. \
                              Do this automatically? (enter/esc)"
    ));
    assert_eq!(key(&mut app, "<enter>").last(), Some(&answered(true)));
    assert_eq!(app.branch_operation("topic"), Some("Checking out"));
    app.update(Message::Core(Event::BranchDone {
        op: checkout,
        result: Ok(()),
    }));
    assert_eq!(app.branch_operation("topic"), None);
}

#[test]
fn shows_a_checkout_on_the_local_branch_it_checks_out() {
    let mut app = app_with_local_branches(vec![branch("main", true), branch("topic", false)]);
    key(&mut app, "3");
    key(&mut app, "j");
    key(&mut app, "<space>");
    assert_eq!(app.branch_operation("topic"), Some("Checking out"));
    assert_eq!(shown_status(&app), None);
    app.update(Message::Core(Event::BranchDone {
        op: BranchOp::Checkout("topic".into()),
        result: Ok(()),
    }));
    assert_eq!(app.branch_operation("topic"), None);
    key(&mut app, "-");
    assert_eq!(
        shown_status(&app).as_deref(),
        Some("Checking out"),
        "in the footer, as no branch is named"
    );
}

#[test]
fn keeps_showing_a_checkout_that_waits_as_a_branch_is_created() {
    let mut app = app_with_local_branches(vec![branch("main", true), branch("topic", false)]);
    key(&mut app, "3");
    let create = BranchOp::Create {
        name: "new".into(),
        base: None,
    };
    app.confirmed(Confirmed::Do(Task::Branch(create.clone())));
    key(&mut app, "j");
    key(&mut app, "<space>");
    app.update(Message::Core(Event::BranchDone {
        op: create,
        result: Ok(()),
    }));
    assert_eq!(app.branch_operation("topic"), Some("Checking out"));
    assert_eq!(shown_status(&app), None);
}

#[test]
fn keeps_showing_a_branch_deletion_as_a_comment_is_deleted() {
    let mut app = app_with_local_branches(vec![branch("main", true), branch("topic", false)]);
    key(&mut app, "3");
    app.start_on(DELETING, vec![Item::Branch("topic".into())]);
    app.statuses.start(DELETING);
    app.update(Message::Core(Event::CommentDeleted(Ok(()))));
    assert_eq!(app.branch_operation("topic"), Some("Deleting"));
    assert_ne!(shown_status(&app).as_deref(), Some("Deleting"));
}

#[test]
fn shows_a_deletion_on_the_branches_it_deletes() {
    let topic = Branch {
        upstream: tracking(0, 0),
        ..branch("topic", false)
    };
    let mut app = app_with_local_branches(vec![branch("main", true), topic]);
    key(&mut app, "3");
    key(&mut app, "j");
    key(&mut app, "d");
    let local = deleting(&["topic"], false, LeftWorktrees::None);
    assert_eq!(
        key(&mut app, "c"),
        [Effect::Core(Command::Change(Change::Branch(local.clone())))]
    );
    assert_eq!(app.branch_operation("topic"), Some("Deleting"));
    assert_eq!(shown_status(&app), None, "shown on the branch instead");
    app.update(Message::Core(Event::BranchDone {
        op: local,
        result: Err(BranchFailure::NotMerged),
    }));
    assert_eq!(app.branch_operation("topic"), None);
    app.popups.close();

    key(&mut app, "d");
    key(&mut app, "b");
    let both = SyncOp::DeleteBranches(BranchDeletion {
        names: vec!["topic".into()],
        force: false,
        worktrees: LeftWorktrees::None,
        upstreams: vec![NewUpstream {
            remote: "fork".into(),
            branch: "topic".into(),
        }],
    });
    assert_eq!(
        key(&mut app, "<enter>"),
        [Effect::Core(Command::Change(Change::Sync(both.clone())))]
    );
    assert_eq!(app.branch_operation("topic"), Some("Deleting"));
    app.update(Message::Core(Event::Synced {
        op: both,
        result: Ok(()),
    }));
    assert_eq!(app.branch_operation("topic"), None);
}

#[test]
fn queues_a_checkout_while_pulling_the_checked_out_branch() {
    let mut app = app_with_local_branches(vec![
        Branch {
            upstream: tracking(0, 1),
            ..branch("main", true)
        },
        branch("topic", false),
    ]);
    key(&mut app, "3");
    key(&mut app, "p");
    assert_eq!(app.branch_operation("main"), Some("Pulling"));
    key(&mut app, "j");
    assert!(matches!(
        key(&mut app, "<space>")[..],
        [Effect::Core(Command::Change(Change::Branch(
            BranchOp::Checkout(_)
        )))]
    ));
    assert_eq!(app.branch_operation("main"), Some("Pulling"));
    assert_eq!(app.branch_operation("topic"), Some("Checking out"));
}

#[test]
fn shows_a_sync_in_the_footer_while_its_branch_is_out_of_sight() {
    let mut app = app_on_branch(tracking(1, 0), false);
    key(&mut app, "3");
    key(&mut app, "]");
    assert_eq!(app.view(Panel::Branches), View::Remotes);
    key(&mut app, "2");
    assert_eq!(key(&mut app, "P"), push_effect(None, PushTarget::Upstream));
    assert_eq!(shown_status(&app).as_deref(), Some("Pushing"));
    key(&mut app, "3");
    key(&mut app, "[");
    assert_eq!(
        shown_status(&app).as_deref(),
        Some("Pushing"),
        "as lazygit, which picks where to show it as it starts"
    );
    app.update(Message::Core(Event::Synced {
        op: SyncOp::Push {
            branch: "topic".into(),
            lease: None,
            target: PushTarget::Upstream,
        },
        result: Ok(()),
    }));
    assert_eq!(shown_status(&app), None);
}

#[test]
fn pushes_and_pulls_the_selected_branch_in_the_branches_panel() {
    let with_upstream = |name: &str, head, upstream| Branch {
        upstream,
        ..branch(name, head)
    };
    let mut app = app_with_local_branches(vec![
        with_upstream("main", true, tracking(0, 0)),
        with_upstream("feature", false, tracking(0, 0)),
    ]);
    let synced = |app: &mut App| {
        app.update(Message::Core(Event::Synced {
            op: SyncOp::Fetch,
            result: Ok(()),
        }));
    };
    key(&mut app, "j");
    assert_eq!(
        key(&mut app, "P"),
        [Effect::Core(Command::Change(Change::Sync(SyncOp::Push {
            branch: "feature".into(),
            lease: None,
            target: PushTarget::Upstream,
        })))]
    );
    assert_eq!(app.branch_operation("feature"), Some("Pushing"));
    synced(&mut app);
    assert_eq!(
        key(&mut app, "p"),
        [Effect::Core(Command::Change(Change::Sync(
            SyncOp::FastForward(vec!["feature".into()])
        )))],
        "git can only fast-forward a branch that isn't checked out"
    );
    synced(&mut app);
    key(&mut app, "k");
    let pull = SyncOp::Pull {
        branch: "main".into(),
        upstream: None,
        reconcile: None,
    };
    assert_eq!(
        key(&mut app, "p"),
        [Effect::Core(Command::Change(Change::Sync(pull)))]
    );
    synced(&mut app);
    key(&mut app, "j");
    key(&mut app, "2");
    assert_eq!(
        key(&mut app, "P"),
        [Effect::Core(Command::Change(Change::Sync(SyncOp::Push {
            branch: "main".into(),
            lease: None,
            target: PushTarget::Upstream,
        })))],
        "the checked-out branch outside the branches panel"
    );
}

#[test]
fn asks_before_force_pushing_over_a_moved_upstream() {
    let mut app = app_on_branch(tracking(1, 2), false);
    assert_eq!(key(&mut app, "P"), []);
    assert!(
        matches!(app.popups.shown(), Some(Popup::Confirm { title, .. }) if title == "Force push")
    );
    // A fetch in the background finds more before the answer.
    let mut fetched = tracking(1, 3);
    if let Some(upstream) = &mut fetched {
        upstream.push_replaces = Some(topic_on_fork("fetched since"));
    }
    let topic = Branch {
        upstream: fetched,
        ..branch("topic", true)
    };
    app.update(Message::Core(Event::Refreshed(Ok(Box::new(Snapshot {
        branches: vec![topic],
        ..empty_snapshot(vec![file(b" M", "a")])
    })))));
    assert_eq!(
        key(&mut app, "<enter>"),
        push_effect(Some(topic_on_fork("shown")), PushTarget::Upstream)
    );
}

#[test]
fn asks_before_force_pushing_over_what_rejected_a_push() {
    let mut app = app_on_branch(None, false);
    let target = PushTarget::New(NewUpstream {
        remote: "fork".into(),
        branch: "theirs".into(),
    });
    let tip = RemoteTip {
        of: NewUpstream {
            remote: "fork".into(),
            branch: "refs/heads/theirs".into(),
        },
        hash: "abc".into(),
    };
    let rejected = || {
        Message::Core(Event::Synced {
            op: SyncOp::Push {
                branch: "topic".into(),
                lease: None,
                target: target.clone(),
            },
            result: Err(SyncFailure::Rejected(tip.clone())),
        })
    };
    app.update(rejected());
    assert!(matches!(
        app.popups.shown(),
        Some(Popup::Confirm { prompt, .. })
            if prompt.starts_with("'topic' has diverged from 'theirs' of fork,")
    ));
    assert_eq!(
        key(&mut app, "<enter>"),
        push_effect(Some(tip.clone()), target.clone())
    );

    app.update(Message::Core(Event::Synced {
        op: SyncOp::Fetch,
        result: Ok(()),
    }));
    app.branches.items[0].head = false;
    app.update(rejected());
    assert!(
        matches!(app.popups.shown(), Some(Popup::Confirm { .. })),
        "pushed by name, whichever branch is checked out"
    );

    app.popups.close();
    app.update(Message::Core(Event::Synced {
        op: SyncOp::Fetch,
        result: Ok(()),
    }));
    app.branches.items.clear();
    app.update(rejected());
    assert_eq!(app.popups.shown(), None, "the branch is gone by now");
    assert!(app.notice.is_some());
}

#[test]
fn asks_where_to_push_a_branch_tracking_a_local_one() {
    for pushes_to_current in [false, true] {
        let mut app = app_on_branch(tracking_local(), pushes_to_current);
        assert_eq!(key(&mut app, "P"), []);
        assert!(matches!(
            app.popups.shown(),
            Some(Popup::Prompt { input, .. }) if input.text() == "fork topic"
        ));
    }
}

#[test]
fn asks_for_an_upstream_to_push_or_pull_a_branch_without_one() {
    let mut app = app_on_branch(None, false);
    key(&mut app, "P");
    assert!(matches!(
        app.popups.shown(),
        Some(Popup::Prompt { input, .. }) if input.text() == "fork topic"
    ));
    assert_eq!(
        key(&mut app, "<enter>"),
        push_effect(
            None,
            PushTarget::New(NewUpstream {
                remote: "fork".into(),
                branch: "topic".into()
            })
        )
    );
    app.update(Message::Core(Event::Synced {
        op: SyncOp::Fetch,
        result: Ok(()),
    }));
    key(&mut app, "p");
    key(&mut app, "<space>");
    assert_eq!(key(&mut app, "<enter>").len(), 1, "a space after it");
    app.update(Message::Core(Event::Synced {
        op: SyncOp::Fetch,
        result: Ok(()),
    }));
    key(&mut app, "p");
    for _ in 0.."topic".len() + 1 {
        key(&mut app, "<backspace>");
    }
    assert_eq!(key(&mut app, "<enter>"), []);
    assert_eq!(
        app.notice.as_deref(),
        Some("Invalid upstream. Must be in the format '<remote> <branchname>'")
    );
    let mut app = app_on_branch(None, true);
    assert_eq!(
        key(&mut app, "P"),
        push_effect(None, PushTarget::Current),
        "push.default: current needs no upstream"
    );
}

#[test]
fn asks_for_credentials_masking_secrets_and_shows_failures() {
    let mut app = app_on_branch(tracking(0, 0), false);
    assert_eq!(
        key(&mut app, "f"),
        [Effect::Core(Command::Change(Change::Sync(SyncOp::Fetch)))]
    );
    app.update(Message::Core(Event::CredentialRequested(
        Credential::Password,
    )));
    type_text(&mut app, "q secret");
    assert!(!app.quit);
    assert_eq!(
        key(&mut app, "<enter>"),
        [Effect::Core(Command::AnswerCredential("q secret".into()))]
    );
    app.update(Message::Core(Event::CredentialRequested(
        Credential::Password,
    )));
    app.popups.read_all();
    app.update(Message::Paste("pasted\n".into()));
    assert_eq!(
        key(&mut app, "<enter>"),
        [Effect::Core(Command::AnswerCredential("pasted".into()))]
    );
    app.update(Message::Core(Event::CredentialRequested(
        Credential::Username,
    )));
    assert_eq!(
        key(&mut app, "<esc>"),
        [Effect::Core(Command::AnswerCredential(String::new()))],
        "closing answers with nothing"
    );
    app.update(Message::Core(Event::Synced {
        op: SyncOp::Fetch,
        result: Err(SyncFailure::Failed("Authentication failed".into())),
    }));
    assert!(matches!(
        app.popups.shown(),
        Some(Popup::Alert { message, .. }) if message == "Authentication failed"
    ));
}

#[test]
fn shows_what_is_under_way_until_it_finishes_and_toasts_for_a_while() {
    let (mut app, _) = app_with(vec![file(b"M ", "a")]);
    key(&mut app, "c");
    type_text(&mut app, "message");
    key(&mut app, "<enter>");
    assert_eq!(shown_status(&app).as_deref(), Some("Committing"));
    assert_eq!(app.notice, None, "the red notice is for errors");
    app.update(Message::Core(Event::Committed {
        op: CommitOp::Commit {
            summary: String::new(),
            description: String::new(),
            skip_hooks: false,
        },
        result: Ok(()),
    }));
    assert_eq!(shown_status(&app), None);
    let effects = key(&mut app, "|");
    let [Effect::ExpireStatus { id, .. }] = effects[..] else {
        panic!("expected the toast to expire, got {effects:?}");
    };
    assert_eq!(
        shown_status(&app).as_deref(),
        Some("No other diff renderers configured")
    );
    app.update(Message::StatusExpired(id));
    assert_eq!(shown_status(&app), None);
}

const NEWEST_STASH: &str = "On main: newest-hash";

const OLDER_STASH: &str = "On main: older-hash";

fn app_with_stash() -> App {
    let mut app = empty_app();
    let entry = |message: &str| ReflogEntry {
        hash: format!("{message}-hash"),
        timestamp: 0,
        message: message.into(),
        amends: None,
    };
    app.update(Message::Core(Event::Refreshed(Ok(Box::new(Snapshot {
        branches: vec![],
        remotes: vec![],
        stash: vec![entry("On main: newest"), entry("On main: older")],
        ..empty_snapshot(vec![file(b" M", "a")])
    })))));
    app
}

fn stash_effect(op: StashOp) -> Effect {
    Effect::Core(Command::Change(Change::Stash {
        op,
        accepted: Vec::new(),
    }))
}

#[test]
fn asks_before_a_stash_entry_overwrites_ignored_files() {
    let mut app = app_with_stash();
    key(&mut app, "5");
    key(&mut app, "g");
    key(&mut app, "<enter>");
    let op = StashOp::Pop(NEWEST_STASH.into());
    let accepted = vec![DiscardLoss::Ignored(vec![".env".into()])];
    app.update(Message::Core(Event::StashDone {
        op: op.clone(),
        result: Ok(accepted.clone()),
    }));
    assert_eq!(app.focused, Panel::Stash, "nothing is popped yet");
    assert_eq!(confirm_title(&app), Some("Pop stash"));
    assert_eq!(
        key(&mut app, "<enter>"),
        [Effect::Core(Command::Change(Change::Stash {
            op,
            accepted
        }))]
    );
}

#[test]
fn shows_and_applies_pops_drops_and_renames_stash_entries() {
    let mut app = app_with_stash();
    let effects = key(&mut app, "5");
    assert!(
        effects.iter().any(|effect| matches!(
            effect,
            Effect::Render {
                pane: PaneId::Main,
                request: DiffRequest {
                    source: Source::Stash(0),
                    ..
                },
                ..
            }
        )),
        "{effects:?}"
    );
    key(&mut app, "j");
    for (label, op) in [
        ("<space>", StashOp::Apply(OLDER_STASH.into())),
        ("g", StashOp::Pop(OLDER_STASH.into())),
        ("d", StashOp::Drop(OLDER_STASH.into())),
    ] {
        assert_eq!(key(&mut app, label), [], "{label} asks first");
        assert_eq!(key(&mut app, "<enter>"), [stash_effect(op)], "{label}");
    }
    key(&mut app, "r");
    assert!(matches!(
        app.popups.shown(),
        Some(Popup::Prompt { title, input, .. })
            if title == "Rename stash: refs/stash@{1}" && input.text() == "On main: older"
    ));
    key(&mut app, "<c-u>");
    type_text(&mut app, "kept");
    assert_eq!(
        key(&mut app, "<enter>"),
        [stash_effect(StashOp::Rename {
            hash: OLDER_STASH.into(),
            message: "kept".into()
        })]
    );
    app.update(Message::Core(Event::StashDone {
        op: StashOp::Rename {
            hash: OLDER_STASH.into(),
            message: "kept".into(),
        },
        result: Ok(Vec::new()),
    }));
    assert_eq!(app.stash.list.selected, 0, "the renamed entry is newest");
}

#[test]
fn goes_to_the_files_once_a_stash_entry_is_applied() {
    let mut app = app_with_stash();
    key(&mut app, "5");
    let effects = app.update(Message::Core(Event::StashDone {
        op: StashOp::Pop(NEWEST_STASH.into()),
        result: Ok(Vec::new()),
    }));
    assert_eq!(app.focused, Panel::Files);
    assert!(!effects.is_empty(), "the files' diff is shown");
}

#[test]
fn stashes_every_change_with_a_message() {
    let mut app = app_with_stash();
    key(&mut app, "s");
    type_text(&mut app, "wip");
    assert_eq!(
        key(&mut app, "<enter>"),
        [stash_effect(StashOp::Push {
            kind: StashKind::Tracked,
            message: "wip".into()
        })]
    );
    assert_eq!(shown_status(&app).as_deref(), Some("Stashing"));
    let (mut clean, _) = app_with(vec![]);
    assert_eq!(key(&mut clean, "s"), []);
    assert_eq!(clean.notice.as_deref(), Some("You have no files to stash"));
}

#[test]
fn stashes_the_kind_of_changes_picked_from_the_stash_options() {
    for (picked, kind) in [
        ("a", StashKind::Tracked),
        ("i", StashKind::KeepIndex),
        ("U", StashKind::IncludeUntracked),
        ("p", StashKind::Snapshot),
    ] {
        let mut app = app_with_stash();
        key(&mut app, "S");
        key(&mut app, picked);
        type_text(&mut app, "wip");
        assert_eq!(
            key(&mut app, "<enter>"),
            [stash_effect(StashOp::Push {
                kind,
                message: "wip".into()
            })]
        );
    }
}

#[test]
fn refuses_to_stash_only_untracked_files_without_including_them() {
    let (mut app, _) = app_with(vec![file(b"??", "new")]);
    key(&mut app, "s");
    assert_eq!(app.notice.as_deref(), Some("You have no files to stash"));
    assert_eq!(app.popups.shown(), None);
    key(&mut app, "S");
    key(&mut app, "U");
    assert!(matches!(
        app.popups.shown(),
        Some(Popup::Prompt {
            then: Prompted::Stash(StashKind::IncludeUntracked),
            ..
        })
    ));
}

fn app_with_reflog_and_tags() -> App {
    let mut app = empty_app();
    app.update(Message::Core(Event::Refreshed(Ok(Box::new(Snapshot {
        commits: vec![git_commit("c0", &["c1"]), git_commit("c1", &[])].into(),
        branches: vec![branch("main", true)],
        remotes: vec![Remote {
            name: "origin".into(),
            url: String::new(),
            branches: vec![],
        }],
        stash: vec![],
        reflog: vec![
            ReflogEntry {
                hash: "r0".into(),
                timestamp: 0,
                message: "commit: c0".into(),
                amends: None,
            },
            ReflogEntry {
                hash: "r1".into(),
                timestamp: 0,
                message: "checkout: moving from topic to main".into(),
                amends: None,
            },
        ],
        tags: vec![Tag {
            name: "v1".into(),
            hash: "c1".into(),
            message: "first release".into(),
        }],
        ..empty_snapshot(vec![])
    })))));
    app
}

#[test]
fn switches_tabs_with_a_focused_panels_jump_key_once_set() {
    let mut config = Config::default();
    config.gui.switch_tabs_with_panel_jump_keys = true;
    let mut app = App::new("repo".into(), config, Background::Dark);
    app.update(Message::Core(Event::Refreshed(Ok(Box::new(
        empty_snapshot(Vec::new()),
    )))));
    assert_eq!(app.focused, Panel::Files);
    key(&mut app, "]");
    assert_eq!(app.view(Panel::Files), View::Worktrees);
    key(&mut app, "3");
    assert_eq!(app.view(Panel::Branches), View::LocalBranches);
    key(&mut app, "3");
    assert_eq!(app.view(Panel::Branches), View::Remotes);
    key(&mut app, "3");
    assert_eq!(app.view(Panel::Branches), View::Tags);
    key(&mut app, "3");
    assert_eq!(app.view(Panel::Branches), View::PullRequests);
    key(&mut app, "3");
    assert_eq!(app.view(Panel::Branches), View::LocalBranches);
    key(&mut app, "2");
    assert_eq!(
        (app.focused, app.view(Panel::Files)),
        (Panel::Files, View::Worktrees),
        "jumping from another panel keeps its tab"
    );
    app.main_focused = true;
    key(&mut app, "2");
    assert_eq!(
        (app.main_focused, app.view(Panel::Files)),
        (false, View::Worktrees),
        "from the main view, it goes back to the panel"
    );
    key(&mut app, "5");
    key(&mut app, "5");
    assert_eq!(app.view(Panel::Stash), View::Stash, "which has no tabs");
}

#[test]
fn hides_and_focuses_the_command_log_from_its_menu() {
    let (mut app, _) = app_with(Vec::new());
    app.update(Message::Resize {
        width: 120,
        height: 40,
    });
    key(&mut app, "@");
    assert_eq!(
        menu_labels(&app),
        [
            (Some('t'), "Toggle show/hide command log".into()),
            (Some('f'), "Focus command log".into()),
        ]
    );
    assert_eq!(
        key(&mut app, "t"),
        [Effect::RememberCommandLog { hidden: true }]
    );
    assert_eq!(app.areas().extras, None, "hidden");
    key(&mut app, "@");
    assert_eq!(
        key(&mut app, "f"),
        [],
        "as lazygit, which remembers only the toggle"
    );
    assert!(app.command_log.focused);
    assert_eq!(
        app.areas().extras.map(|extras| extras.height),
        Some(app.areas().extras.map_or(0, |extras| extras.bottom()) - app.areas().main.y),
        "shown again, taking the room of the diff panes"
    );
    for index in 0..40 {
        app.update(Message::CommandLogged(Logged::Command(format!(
            "git commit -m {index}"
        ))));
    }
    let height = usize::from(app.command_log_height());
    let last = app.command_log.offset(height);
    key(&mut app, "k");
    assert_eq!(
        app.command_log.offset(height),
        last - 1,
        "scrolled up a row"
    );
    key(&mut app, "<esc>");
    assert!(!app.command_log.focused);
    assert_eq!(
        app.command_log
            .offset(usize::from(app.command_log_height())),
        app.command_log.rows() - usize::from(app.command_log_height()),
        "left, it follows the last row again"
    );
}

#[test]
fn labels_the_commands_of_each_action_in_the_command_log() {
    let last_action = |app: &App| {
        app.command_log
            .entries
            .iter()
            .rev()
            .find_map(|entry| match entry {
                crate::command_log::Entry::Action(action) => Some(action.clone()),
                _ => None,
            })
    };
    let (mut app, _) = app_with(vec![file(b"M ", "a")]);
    key(&mut app, "A");
    key(&mut app, "<enter>");
    assert_eq!(last_action(&app), None, "it may wait before it starts");
    app.update(Message::Core(Event::Started("Amend commit")));
    assert_eq!(last_action(&app).as_deref(), Some("Amend commit"));
}

#[test]
fn keeps_jump_keys_to_jumping_by_default() {
    let (mut app, _) = app_with(Vec::new());
    key(&mut app, "3");
    key(&mut app, "3");
    assert_eq!(app.view(Panel::Branches), View::LocalBranches);
}

#[test]
fn keeps_a_hidden_tabs_selection_within_what_a_refresh_left() {
    let tags = |count: usize| Snapshot {
        tags: (0..count)
            .map(|index| Tag {
                name: format!("v{index}"),
                hash: "c1".into(),
                message: String::new(),
            })
            .collect(),
        ..empty_snapshot(Vec::new())
    };
    let (mut app, _) = app_with(Vec::new());
    app.update(Message::Core(Event::Refreshed(Ok(Box::new(tags(3))))));
    key(&mut app, "3");
    key(&mut app, "[");
    key(&mut app, "<down>");
    key(&mut app, "<down>");
    key(&mut app, "]");
    app.update(Message::Core(Event::Refreshed(Ok(Box::new(tags(1))))));
    key(&mut app, "[");
    assert_eq!(app.list(Panel::Branches).map(|list| list.selected), Some(0));
}

#[test]
fn keeps_the_remotes_selection_within_what_a_refresh_left() {
    let remotes = |names: &[&str]| Snapshot {
        remotes: names
            .iter()
            .map(|name| Remote {
                name: (*name).into(),
                url: String::new(),
                branches: Vec::new(),
            })
            .collect(),
        ..empty_snapshot(Vec::new())
    };
    let (mut app, _) = app_with(Vec::new());
    app.update(Message::Core(Event::Refreshed(Ok(Box::new(remotes(&[
        "origin", "fork",
    ]))))));
    key(&mut app, "3");
    key(&mut app, "]");
    key(&mut app, "<down>");
    key(&mut app, "<enter>");
    app.update(Message::Core(Event::Refreshed(Ok(Box::new(remotes(&[
        "fork",
    ]))))));
    key(&mut app, "<esc>");
    assert_eq!(app.list(Panel::Branches).map(|list| list.selected), Some(0));
}

#[test]
fn shows_and_checks_out_the_reflog() {
    let mut app = app_with_reflog_and_tags();
    key(&mut app, "4");
    assert_eq!(app.panel_title(Panel::Commits), "Commits");
    assert_eq!(commit_render(&key(&mut app, "]")).as_deref(), Some("r0"));
    assert_eq!(app.commits_tab, CommitsTab::Reflog);
    assert_eq!(commit_render(&key(&mut app, "j")).as_deref(), Some("r1"));
    assert_eq!(key(&mut app, "<space>"), [], "asks first");
    assert_eq!(
        key(&mut app, "<enter>").last(),
        Some(&Effect::Core(Command::Change(Change::Branch(
            BranchOp::Checkout("r1".into())
        ))))
    );
    key(&mut app, "4");
    assert_eq!(commit_render(&key(&mut app, "[")).as_deref(), Some("c0"));
}

#[test]
fn creates_tags_of_head_or_a_commit_annotated_with_a_message() {
    let mut app = app_with_reflog_and_tags();
    key(&mut app, "4");
    key(&mut app, "j");
    key(&mut app, "T");
    assert!(matches!(
        app.popups.shown(),
        Some(Popup::CommitMessage(popup)) if popup.titles() == ("Tag name", "Tag description")
    ));
    type_text(&mut app, "v2");
    key(&mut app, "<tab>");
    type_text(&mut app, "notes");
    assert_eq!(
        key(&mut app, "<c-s>"),
        [Effect::Core(Command::Change(Change::Tag(TagOp::Create {
            name: "v2".into(),
            at: Some("c1".into()),
            message: "notes".into()
        })))]
    );
    key(&mut app, "3");
    key(&mut app, "]");
    key(&mut app, "]");
    assert_eq!(app.branches_tab, BranchesTab::Tags);
    key(&mut app, "n");
    type_text(&mut app, "light");
    assert_eq!(
        key(&mut app, "<enter>"),
        [Effect::Core(Command::Change(Change::Tag(TagOp::Create {
            name: "light".into(),
            at: None,
            message: String::new()
        })))]
    );
    assert_eq!(
        app.preserved_message,
        (String::new(), String::new()),
        "not a commit's"
    );
}

#[test]
fn checks_out_deletes_and_pushes_a_tag() {
    let mut app = app_with_reflog_and_tags();
    key(&mut app, "3");
    key(&mut app, "[");
    let effects = key(&mut app, "[");
    assert_eq!(app.branches_tab, BranchesTab::Tags);
    assert_eq!(log_render(&effects).as_deref(), Some("refs/tags/v1"));
    assert_eq!(
        key(&mut app, "<space>").last(),
        Some(&Effect::Core(Command::Change(Change::Branch(
            BranchOp::Checkout("refs/tags/v1".into())
        ))))
    );
    key(&mut app, "[");
    key(&mut app, "[");
    assert_eq!(
        app.view(Panel::Branches),
        View::Tags,
        "back from the local branches"
    );
    key(&mut app, "d");
    assert_eq!(
        key(&mut app, "<enter>"),
        [Effect::Core(Command::Change(Change::Tag(TagOp::Delete(
            "v1".into()
        ))))]
    );
    let v1 = Item::Tag("v1".into());
    assert_eq!(app.operation_on(&v1), Some("Deleting"));
    app.update(Message::Core(Event::TagDone {
        op: TagOp::Delete("v1".into()),
        result: Err("failed".into()),
    }));
    assert_eq!(app.operation_on(&v1), None);
    app.popups.close();
    key(&mut app, "P");
    assert!(matches!(
        app.popups.shown(),
        Some(Popup::Prompt { input, .. }) if input.text() == "origin"
    ));
    assert_eq!(
        key(&mut app, "<enter>"),
        [Effect::Core(Command::Change(Change::Sync(
            SyncOp::PushTag {
                remote: "origin".into(),
                tag: "v1".into()
            }
        )))]
    );
    assert_eq!(app.operation_on(&v1), Some("Pushing"));
}

#[test]
fn adds_edits_removes_and_fetches_remotes() {
    let mut app = app_with_reflog_and_tags();
    key(&mut app, "3");
    key(&mut app, "]");
    assert_eq!(app.branches_tab, BranchesTab::Remotes);
    key(&mut app, "n");
    type_text(&mut app, "fork");
    key(&mut app, "<enter>");
    type_text(&mut app, "git@example.com:me/repo");
    let add = RemoteOp::Add {
        name: "fork".into(),
        url: "git@example.com:me/repo".into(),
    };
    assert_eq!(
        key(&mut app, "<enter>"),
        [Effect::Core(Command::Change(Change::Remote(add.clone())))]
    );
    let effects = app.update(Message::Core(Event::RemoteDone {
        op: add,
        result: Ok(()),
    }));
    assert_eq!(
        effects,
        [Effect::Core(Command::Change(Change::Sync(
            SyncOp::FetchRemote("fork".into())
        ))),],
        "fetched as it is added"
    );
    app.update(Message::Core(Event::Synced {
        op: SyncOp::FetchRemote("fork".into()),
        result: Ok(()),
    }));
    key(&mut app, "e");
    type_text(&mut app, "-main");
    key(&mut app, "<enter>");
    assert!(matches!(
        app.popups.shown(),
        Some(Popup::Prompt { title, .. }) if title == "Enter updated remote url for origin:"
    ));
    type_text(&mut app, "/elsewhere");
    assert_eq!(
        key(&mut app, "<enter>"),
        [Effect::Core(Command::Change(Change::Remote(
            RemoteOp::Edit {
                name: "origin".into(),
                new_name: "origin-main".into(),
                url: "/elsewhere".into()
            }
        )))]
    );
    key(&mut app, "d");
    assert_eq!(
        key(&mut app, "<enter>"),
        [Effect::Core(Command::Change(Change::Remote(
            RemoteOp::Remove("origin".into())
        )))]
    );
    assert_eq!(
        key(&mut app, "f"),
        [Effect::Core(Command::Change(Change::Sync(
            SyncOp::FetchRemote("origin".into())
        )))]
    );
    let origin = Item::Remote("origin".into());
    assert_eq!(app.operation_on(&origin), Some("Fetching"));
    assert_eq!(shown_status(&app), None, "shown on the remote instead");
    app.update(Message::Core(Event::Synced {
        op: SyncOp::FetchRemote("origin".into()),
        result: Ok(()),
    }));
    assert_eq!(app.operation_on(&origin), None);
}

#[test]
fn deletes_a_remote_branch_from_its_remote() {
    let mut app = app_with_branches();
    key(&mut app, "]");
    key(&mut app, "<enter>");
    key(&mut app, "d");
    assert!(matches!(
        app.popups.shown(),
        Some(Popup::Confirm { title, prompt, .. })
            if title == "Delete branch 'topic'?"
                && prompt
                    == "Are you sure you want to delete the remote branch 'topic' from \
                        'origin'?"
    ));
    let topic = vec![NewUpstream {
        remote: "origin".into(),
        branch: "topic".into(),
    }];
    assert_eq!(
        key(&mut app, "<enter>"),
        [Effect::Core(Command::Change(Change::Sync(
            SyncOp::DeleteRemoteBranches(topic.clone())
        )))]
    );
    let item = Item::RemoteBranch("origin/topic".into());
    assert_eq!(app.operation_on(&item), Some("Deleting"));
    assert_eq!(shown_status(&app), None, "shown on the branch instead");
    app.update(Message::Core(Event::Synced {
        op: SyncOp::DeleteRemoteBranches(topic),
        result: Ok(()),
    }));
    assert_eq!(app.operation_on(&item), None);
}

#[test]
fn keeps_a_deletion_shown_until_it_ends_though_a_later_one_ends_first() {
    let mut app = app_with_branches();
    key(&mut app, "]");
    key(&mut app, "<enter>");
    key(&mut app, "d");
    key(&mut app, "<enter>");
    let topic = Item::RemoteBranch("origin/topic".into());
    assert_eq!(app.operation_on(&topic), Some("Deleting"));
    key(&mut app, "<esc>");
    key(&mut app, "[");
    assert_eq!(app.view(Panel::Branches), View::LocalBranches);
    key(&mut app, "j");
    key(&mut app, "d");
    let feature = deleting(&["feature"], false, LeftWorktrees::None);
    assert_eq!(
        key(&mut app, "c"),
        [Effect::Core(Command::Change(Change::Branch(
            feature.clone()
        )))]
    );
    app.update(Message::Core(Event::BranchDone {
        op: feature,
        result: Ok(()),
    }));
    assert_eq!(app.branch_operation("feature"), None);
    assert_eq!(
        app.operation_on(&topic),
        Some("Deleting"),
        "still under way"
    );
}

#[test]
fn deletes_the_selected_remote_branches_at_once() {
    let mut app = app_with_branches();
    app.remote_branches = app.remotes.items.first().map(|remote| {
        let mut remote = remote.clone();
        remote.branches.push(poorgit_git::RemoteBranch {
            name: "other".into(),
            hash: "other-hash".into(),
            timestamp: 0,
        });
        RemoteBranches::of(&remote)
    });
    key(&mut app, "]");
    key(&mut app, "v");
    key(&mut app, "j");
    key(&mut app, "d");
    assert_eq!(confirm_title(&app), Some("Delete selected branches?"));
    assert_eq!(
        key(&mut app, "<enter>"),
        [Effect::Core(Command::Change(Change::Sync(
            SyncOp::DeleteRemoteBranches(
                ["topic", "other"]
                    .map(|branch| NewUpstream {
                        remote: "origin".into(),
                        branch: branch.into()
                    })
                    .into()
            )
        )))]
    );
}

#[test]
fn undoes_and_redoes_through_the_reflog_and_not_mid_rebase() {
    let mut app = app_with_reflog_and_tags();
    assert_eq!(key(&mut app, "Z"), [], "nothing undone to redo");
    assert_eq!(app.popups.shown(), None);
    key(&mut app, "z");
    assert!(matches!(
        app.popups.shown(),
        Some(Popup::Confirm { title, prompt, .. })
            if title == "Undo" && prompt == "Are you sure you want to soft reset to 'r1'?"
    ));
    let step = undo::Step::SoftReset("r1".into());
    assert_eq!(
        key(&mut app, "<enter>"),
        [Effect::Core(Command::Change(Change::Undo {
            step,
            redo: false,
            head: None,
        }))]
    );
    assert_eq!(shown_status(&app).as_deref(), Some("Undoing"));
    app.update(Message::Core(Event::Undone {
        redo: false,
        result: Ok(()),
    }));
    assert_eq!(shown_status(&app), None);
    app.operation = Some(Operation::Rebase);
    assert_eq!(key(&mut app, "z"), []);
    assert_eq!(app.notice.as_deref(), Some("Can't undo while rebasing"));
}

fn app_with_worktrees() -> App {
    let mut app = empty_app();
    let worktree = |name: &str, main: bool, current: bool| Worktree {
        name: name.into(),
        path: PathBuf::from("/code").join(name),
        branch: Some(name.into()),
        rebasing_or_bisecting: false,
        head: "abc1234".into(),
        main,
        current,
        missing: false,
    };
    app.update(Message::Core(Event::Refreshed(Ok(Box::new(Snapshot {
        head: Head::Branch("repo".into()),
        branches: vec![branch("repo", true), branch("existing", false)],
        remotes: vec![],
        stash: vec![],
        reflog: vec![],
        tags: vec![],
        worktrees: vec![
            worktree("repo", true, true),
            worktree("linked", false, false),
        ],
        submodules: vec![Submodule {
            name: "lib".into(),
            path: "/code/repo/lib".into(),
        }],
        ..empty_snapshot(vec![])
    })))));
    key(&mut app, "2");
    key(&mut app, "]");
    app
}

#[test]
fn switches_to_and_removes_worktrees_but_not_the_main_or_current_one() {
    let mut app = app_with_worktrees();
    assert_eq!(app.files_tab, FilesTab::Worktrees);
    assert_eq!(key(&mut app, "<space>"), []);
    assert_eq!(
        app.notice.as_deref(),
        Some("You are already in the selected worktree")
    );
    assert_eq!(key(&mut app, "d"), []);
    assert_eq!(
        app.notice.as_deref(),
        Some("You cannot remove the main worktree!")
    );
    key(&mut app, "j");
    assert_eq!(
        key(&mut app, "<enter>"),
        [Effect::OpenRepo {
            opening: Opening {
                path: "/code/linked".into(),
                going: Going::Across,
                open_on: Some(OpenOn::Worktrees)
            },
            drop_waiting: false,
        }]
    );
    let remove = DiscardOp::Worktree("/code/linked".into());
    assert_eq!(key(&mut app, "d"), [discard(remove.clone())]);
    let linked = Item::Worktree("/code/linked".into());
    assert_eq!(app.operation_on(&linked), Some("Deleting"));
    assert_eq!(shown_status(&app), None, "shown on the worktree instead");
    app.update(Message::Core(Event::Discarded {
        op: remove,
        result: Ok(Vec::new()),
    }));
    assert_eq!(app.operation_on(&linked), None);
}

#[test]
fn makes_no_worktree_from_a_branch_without_commits() {
    let mut app = app_with_worktrees();
    app.branches.items[0].hash.clear();
    for name in ["repo", "new"] {
        key(&mut app, "n");
        type_text(&mut app, name);
        assert_eq!(key(&mut app, "<enter>"), []);
        assert_eq!(app.popups.shown(), None);
        assert_eq!(
            app.notice.take().as_deref(),
            Some("The checked-out branch has no commits yet"),
            "{name}"
        );
    }
}

#[test]
fn makes_a_worktree_for_an_existing_or_a_new_branch_and_switches_to_it() {
    let mut app = app_with_worktrees();
    key(&mut app, "n");
    type_text(&mut app, "existing");
    key(&mut app, "<enter>");
    assert!(matches!(
        app.popups.shown(),
        Some(Popup::Prompt { title, input, .. })
            if title == "Worktree for branch 'existing':" && input.text() == "/code/existing"
    ));
    assert_eq!(
        key(&mut app, "<enter>"),
        [Effect::Core(Command::Change(Change::AddWorktree {
            path: "/code/existing".into(),
            base: "existing".into(),
            branch: None,
        }))]
    );
    assert_eq!(
        app.update(Message::Core(Event::WorktreeAdded {
            path: "/code/existing".into(),
            result: Ok(())
        })),
        [Effect::OpenRepo {
            opening: Opening {
                path: "/code/existing".into(),
                going: Going::Across,
                open_on: Some(OpenOn::Worktrees)
            },
            drop_waiting: false,
        }]
    );
    key(&mut app, "n");
    type_text(&mut app, "new idea");
    key(&mut app, "<enter>");
    assert!(matches!(
        app.popups.shown(),
        Some(Popup::Prompt { title, .. }) if title == "New branch 'new-idea' from 'repo':"
    ));
    assert_eq!(
        key(&mut app, "<enter>"),
        [Effect::Core(Command::Change(Change::AddWorktree {
            path: "/code/new-idea".into(),
            base: "refs/heads/repo".into(),
            branch: Some("new-idea".into())
        }))]
    );
}

#[test]
fn makes_a_worktree_for_a_remote_branch() {
    let mut app = app_with_worktrees();
    app.remotes.items = app_with_branches().remotes.items;
    key(&mut app, "n");
    type_text(&mut app, "origin/topic");
    key(&mut app, "<enter>");
    assert_eq!(
        key(&mut app, "<enter>"),
        [Effect::Core(Command::Change(Change::AddWorktree {
            path: "/code/topic".into(),
            base: "refs/remotes/origin/topic".into(),
            branch: Some("topic".into()),
        }))]
    );
}

#[test]
fn opens_on_the_tab_a_switch_names() {
    let mut app = App::new("repo".into(), Config::default(), Background::Dark);
    app.branches_tab = BranchesTab::Tags;
    app.open_on(OpenOn::Worktrees);
    assert_eq!(app.focused, Panel::Files);
    assert_eq!(app.view(Panel::Files), View::Worktrees);
    app.open_on(OpenOn::LocalBranches);
    assert_eq!(app.focused, Panel::Branches);
    assert_eq!(app.view(Panel::Branches), View::LocalBranches);
}

#[test]
fn enters_a_submodule_and_escapes_back_to_its_parent() {
    let mut app = app_with_worktrees();
    key(&mut app, "]");
    assert_eq!(app.files_tab, FilesTab::Submodules);
    assert_eq!(
        key(&mut app, "<enter>"),
        [Effect::OpenRepo {
            opening: Opening {
                path: "/code/repo/lib".into(),
                going: Going::Into,
                open_on: None
            },
            drop_waiting: false,
        }]
    );
    let mut inside = App::new("lib".into(), Config::default(), Background::Dark);
    inside.parent_repos = vec!["/code/repo".into()];
    assert_eq!(
        key(&mut inside, "<esc>"),
        [Effect::OpenRepo {
            opening: Opening {
                path: "/code/repo".into(),
                going: Going::Back,
                open_on: None
            },
            drop_waiting: false,
        }]
    );
    assert_eq!(key(&mut app, "<esc>"), [], "nowhere to go back to");
}

#[test]
fn keeps_the_command_log_in_another_repository() {
    let mut app = app_with_worktrees();
    app.command_log.action("Commit");
    app.command_log.set_shown(false);
    app.command_log.hook_started();
    let entries = app.command_log.entries.clone();

    let mut app = app.switched_to("lib".into());
    assert_eq!(app.command_log.entries, entries);
    assert!(
        !app.command_log.shown(),
        "the end of a hook in the other repository isn't heard of"
    );
    app.command_log.hook_started();
    app.command_log.hook_finished(false);
    assert!(!app.command_log.shown());

    app.command_log.set_shown(true);
    app.command_log.focused = true;
    let app = app.switched_to("repo".into());
    assert!(app.command_log.shown());
    assert!(!app.command_log.focused);
}

#[test]
fn asks_before_leaving_changes_that_wait() {
    let prompt = |app: &App| match app.popups.shown() {
        Some(Popup::Confirm { prompt, .. }) => Some(prompt.clone()),
        _ => None,
    };
    let queue = |app: &mut App, waiting| {
        app.update(queued(waiting));
    };
    let mut app = app_with_worktrees();
    app.parent_repos = vec!["/code/parent".into()];
    queue(&mut app, vec![Change::StageAll]);

    assert_eq!(key(&mut app, "q"), []);
    assert!(!app.quit);
    assert!(prompt(&app).is_some_and(|prompt| prompt.ends_with("\n\n- Stage all files")));
    queue(&mut app, vec![]);
    assert!(prompt(&app).is_some_and(|prompt| prompt.starts_with("Nothing is queued")));
    queue(&mut app, vec![Change::StageAll]);
    key(&mut app, "<esc>");
    assert_eq!(app.popups.shown(), None);
    assert!(!app.quit);

    assert_eq!(key(&mut app, "<esc>"), []);
    assert_eq!(confirm_title(&app), Some("Leave repository"));
    key(&mut app, "<esc>");
    assert_eq!(key(&mut app, "<esc>"), [], "still has where to go back to");
    assert_eq!(
        key(&mut app, "<enter>"),
        [Effect::OpenRepo {
            opening: Opening {
                path: "/code/parent".into(),
                going: Going::Back,
                open_on: None,
            },
            drop_waiting: true,
        }]
    );

    key(&mut app, "q");
    assert_eq!(
        key(&mut app, "<enter>"),
        [Effect::Core(Command::DropWaiting)]
    );
    assert!(app.quit);
}

#[test]
fn selects_the_commit_clicked() {
    let mut app = app_with_commits(5, Some(300));
    let inner = layout::inner(app.areas().panel(Panel::Commits));
    let effects = mouse(&mut app, Mouse::Click, inner.x + 1, inner.y + 2);
    assert_eq!(app.focused, Panel::Commits);
    assert_eq!(app.commits.listed.list.selected, 2);
    assert_eq!(
        commit_render(&effects).as_deref(),
        Some("c2"),
        "c0 isn't rendered on the way"
    );
    assert_eq!(effects.len(), 2, "{effects:?}");
}

fn consumers_report(depth: u32) -> Consumers {
    let json = match depth {
        1 => {
            r#"{"schemaVersion": 1, "entity": {"name": "early", "breadcrumb": ["file1", "Outer", "early"]},
             "basis": "graph", "depth": 1, "complete": false,
             "incompleteReasons": [{"code": "value_refs", "detail": "1 name used as a value"}],
             "dependents": [{"name": "onAdd", "breadcrumb": ["src/checkout.ts", "onAdd"], "file": "src/checkout.ts", "line": 48, "depth": 1}],
             "tests": [{"name": "adds", "breadcrumb": ["src/cart.spec.ts", "cart", "adds"], "file": "src/cart.spec.ts", "line": 14}],
             "possibleCallers": [{"name": "register", "file": "src/events.ts", "line": 30, "sites": [{"kind": "value_ref", "line": 33}]}],
             "futureField": true}"#
        }
        2 => {
            r#"{"schemaVersion": 1, "entity": {"name": "early", "breadcrumb": ["file1", "Outer", "early"]},
             "basis": "graph", "depth": 2, "complete": true, "incompleteReasons": [],
             "dependents": [
              {"name": "render", "breadcrumb": ["src/checkout.ts", "render"], "file": "src/checkout.ts", "line": 12, "depth": 2},
              {"name": "onAdd", "breadcrumb": ["src/checkout.ts", "onAdd"], "file": "src/checkout.ts", "line": 48, "depth": 1}],
             "tests": [], "possibleCallers": []}"#
        }
        _ => {
            r#"{"schemaVersion": 1, "entity": {"name": "early", "breadcrumb": ["file1", "Outer", "early"]},
             "basis": "textual", "depth": 0, "complete": false,
             "incompleteReasons": [{"code": "textual", "detail": "matched by name"}],
             "dependents": [{"name": "legacy", "breadcrumb": ["src/old.ts", "legacy"], "file": "src/old.ts", "line": 7, "depth": 1}],
             "tests": [], "possibleCallers": []}"#
        }
    };
    serde_json::from_str(json).unwrap_or_else(|error| panic!("{error}"))
}

fn consumers_app(command: &str) -> App {
    let command = command.to_owned();
    entity_app(vec![file(b" M", "file1")], false, |config| {
        config.git.diff_renderers[0].consumers_command = command;
        config.gui.use_hunk_mode_in_diff_view = false;
    })
}

/// Answers the `FindConsumers` among `effects` with the stand-in's report.
fn find_consumers(app: &mut App, effects: &[Effect]) -> ConsumersRequest {
    let [Effect::Core(Command::FindConsumers(request))] = effects else {
        panic!("expected the consumers asked for, got {effects:?}");
    };
    app.update(Message::Core(Event::ConsumersFound {
        request: request.clone(),
        report: Ok(consumers_report(request.depth)),
    }));
    request.clone()
}

fn consumers_popup(app: &App) -> Option<&ConsumersPopup> {
    match app.popups.shown() {
        Some(Popup::Consumers(popup)) => Some(popup),
        _ => None,
    }
}

fn consumers_title(app: &App) -> Option<String> {
    Some(consumers_popup(app)?.title())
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
    assert!(app.main_focused);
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
fn pages_through_a_menu_without_passing_over_rows() {
    let mut app = commits_panel(3);
    app.update(Message::Resize {
        width: 120,
        height: 16,
    });
    key(&mut app, "?");
    let selected = |app: &App| match app.popups.shown() {
        Some(Popup::Menu(menu)) => (menu.items.list.selected, menu.items.len()),
        _ => panic!("expected a menu"),
    };
    let shown = |app: &App| -> Vec<String> {
        let popup = layout::popup_text_area(layout::popup_of_rows(app.body_area(), 0));
        let (row, len) = selected(app);
        let footer = format!("{} of {len}", row + 1);
        screen(app)
            .iter()
            .map(|row| {
                let columns = row.chars().skip(popup.x.into());
                columns.take(popup.width.into()).collect::<String>()
            })
            .skip_while(|row| !row.contains("Keybindings"))
            .skip(1)
            .take_while(|row| !row.contains(&footer))
            .collect()
    };
    let mut pages = 0;
    loop {
        let before = selected(&app);
        let last = shown(&app).pop().unwrap_or_default();
        key(&mut app, ".");
        if selected(&app) == before {
            break;
        }
        pages += 1;
        assert!(shown(&app).contains(&last), "{last:?} is still shown");
    }
    assert!(pages > 1);
}

#[test]
fn pages_to_the_top_of_consumers_whose_prompt_has_scrolled_away() {
    let mut app = consumers_app("consumers");
    key(&mut app, "0");
    let effects = key(&mut app, "i");
    find_consumers(&mut app, &effects);
    let Some(Popup::Consumers(popup)) = app.popups.shown_mut() else {
        panic!("expected the consumers popup");
    };
    let dependents = [r#"{"name": "legacy"}"#; 8].join(",");
    popup.report = serde_json::from_str(&format!(
        r#"{{"entity": {{"name": "early"}}, "basis": "textual", "complete": false,
            "incompleteReasons": [{{"detail": "matched by name"}}],
            "dependents": [{dependents}]}}"#
    ))
    .unwrap_or_else(|error| panic!("{error}"));
    app.update(Message::Resize {
        width: 80,
        height: 8,
    });
    key(&mut app, ">");
    key(&mut app, ",");
    assert_eq!(consumers_popup(&app).map(|popup| popup.selected), Some(4));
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
    assert!(app.main_focused, "escape closes the popup alone");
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
    assert!(app.main_focused);
}

fn rebasing(op: RebaseOp) -> Effect {
    Effect::Core(Command::Change(Change::Rebase {
        op,
        accepted: Vec::new(),
        head: None,
    }))
}

fn edit(hashes: &[&str], command: TodoCommand, flag: &str) -> Effect {
    rebasing(RebaseOp::Edit {
        hashes: hashes.iter().map(|&hash| hash.into()).collect(),
        command,
        flag: flag.into(),
    })
}

fn move_commits(hashes: &[&str], to: MoveTo, down: bool, by: isize) -> RebaseOp {
    RebaseOp::Move {
        hashes: hashes.iter().map(|&hash| hash.into()).collect(),
        to,
        down,
        by,
    }
}

fn below(hash: &str) -> MoveTo {
    MoveTo::Below(hash.into())
}

fn above(hash: &str, branches: &[&str]) -> MoveTo {
    MoveTo::Above {
        commit: hash.into(),
        branches: branches.iter().map(|&branch| branch.into()).collect(),
    }
}

fn todo_change(hash: &str, command: TodoCommand, flag: &str) -> TodoChange {
    TodoChange {
        hash: hash.into(),
        command,
        flag: flag.into(),
    }
}

/// Commits `c0` (the newest) to the root `c{count - 1}`, with the commits panel focused.
fn commits_panel(count: usize) -> App {
    let mut app = app_with_commits(count, None);
    if let Some(root) = app.commits.listed.items.last_mut() {
        root.parents.clear();
    }
    key(&mut app, "4");
    app
}

fn confirm_title(app: &App) -> Option<&str> {
    match app.popups.shown() {
        Some(Popup::Confirm { title, .. }) => Some(title),
        _ => None,
    }
}

fn labels_shown(app: &App) -> Vec<String> {
    let labels = menu_labels(app).into_iter();
    labels.map(|(_, label)| label).collect()
}

fn menu_labels(app: &App) -> Vec<(Option<char>, String)> {
    match app.popups.shown() {
        Some(Popup::Menu(menu)) => menu
            .items
            .items
            .iter()
            .map(|item| {
                let char = item.keys.first().and_then(|key| match key.code {
                    KeyCode::Char(char) => Some(char),
                    _ => None,
                });
                (char, item.label.clone())
            })
            .collect(),
        _ => Vec::new(),
    }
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
fn squashes_the_second_last_commit_from_the_root_and_not_the_last() {
    let mut app = commits_panel(2);
    key(&mut app, "s");
    assert_eq!(
        key(&mut app, "<enter>"),
        [edit(&["c0"], TodoCommand::Squash, "")]
    );
    key(&mut app, "j");
    assert_eq!(key(&mut app, "s"), []);
    assert_eq!(
        app.notice.as_deref(),
        Some("There's no commit below to squash into")
    );
    assert_eq!(app.popups.shown(), None);
}

#[test]
fn fixes_up_keeping_either_message() {
    let mut app = commits_panel(3);
    key(&mut app, "f");
    assert_eq!(
        menu_labels(&app),
        [
            (Some('f'), "Fixup".into()),
            (Some('c'), "Fixup and use this commit's message".into())
        ]
    );
    assert_eq!(
        key(&mut app, "c"),
        [edit(&["c0"], TodoCommand::Fixup, "-C")]
    );
    assert_eq!(shown_status(&app).as_deref(), Some("Fixing up"));
    key(&mut app, "f");
    key(&mut app, "<down>");
    key(&mut app, "<up>");
    assert_eq!(
        key(&mut app, "<enter>"),
        [edit(&["c0"], TodoCommand::Fixup, "")],
        "the first item, by enter"
    );
}

#[test]
fn drops_a_commit_or_a_merge_with_what_it_merged() {
    let mut app = commits_panel(3);
    key(&mut app, "d");
    assert_eq!(confirm_title(&app), Some("Drop commit"));
    assert_eq!(
        key(&mut app, "<enter>"),
        [edit(&["c0"], TodoCommand::Drop, "")]
    );
    assert_eq!(shown_status(&app).as_deref(), Some("Dropping"));

    let mut app = commits_panel(3);
    app.commits.listed.items[0].parents.push("other".into());
    key(&mut app, "d");
    assert!(
        matches!(app.popups.shown(), Some(Popup::Confirm { prompt, .. }) if prompt.contains("merge commit"))
    );
    assert_eq!(
        key(&mut app, "<enter>"),
        [edit(&["c0"], TodoCommand::Drop, "")]
    );
}

#[test]
fn edits_a_commit_at_once() {
    let mut app = commits_panel(3);
    key(&mut app, "j");
    assert_eq!(key(&mut app, "e"), [edit(&["c1"], TodoCommand::Edit, "")]);
    assert_eq!(shown_status(&app).as_deref(), Some("Rebasing"));
}

/// A rebase stopped at `c2`, above `c3`, with `c0` and `c1` to pick and the update-ref of a
/// branch.
fn rebasing_app() -> App {
    let mut app = commits_panel(4);
    let todo = |command| {
        Some(poorgit_git::TodoAction {
            command,
            flag: String::new(),
        })
    };
    for commit in &mut app.commits.listed.items[..2] {
        commit.status = CommitStatus::Rebasing;
        commit.action = todo(TodoCommand::Pick);
    }
    app.commits.listed.items.insert(
        0,
        GitCommit {
            hash: String::new(),
            subject: "refs/heads/topic".into(),
            action: todo(TodoCommand::UpdateRef),
            ..git_commit("", &[])
        },
    );
    app.operation = Some(Operation::Rebase);
    app
}

#[test]
fn changes_the_todos_of_a_rebase_under_way() {
    let mut app = rebasing_app();
    key(&mut app, "j");
    assert_eq!(
        key(&mut app, "d"),
        [rebasing(RebaseOp::ChangeTodos(vec![todo_change(
            "c0",
            TodoCommand::Drop,
            ""
        )]))]
    );
    assert_eq!(app.popups.shown(), None, "without asking");
    for (label, command) in [
        ("s", TodoCommand::Squash),
        ("f", TodoCommand::Fixup),
        ("e", TodoCommand::Edit),
        ("p", TodoCommand::Pick),
    ] {
        assert_eq!(
            key(&mut app, label),
            [rebasing(RebaseOp::ChangeTodos(vec![todo_change(
                "c0", command, ""
            )]))],
            "{label}"
        );
    }
}

#[test]
fn changes_only_the_todos_it_may() {
    let mut app = rebasing_app();
    assert_eq!(key(&mut app, "s"), []);
    assert_eq!(
        app.notice.as_deref(),
        Some("Changing this kind of rebase todo entry is not allowed")
    );
    for _ in 0..3 {
        key(&mut app, "j");
    }
    assert_eq!(key(&mut app, "s"), []);
    assert_eq!(
        app.notice.as_deref(),
        Some("When rebasing, this action only works on a selection of TODO commits.")
    );
    app.operation = Some(Operation::CherryPick);
    key(&mut app, "k");
    assert_eq!(key(&mut app, "d"), []);
    assert_eq!(
        app.notice.as_deref(),
        Some("This action is not allowed while cherry-picking or reverting")
    );
}

#[test]
fn pulls_rather_than_picking_when_not_rebasing() {
    let mut app = commits_panel(3);
    app.branches.items = vec![Branch {
        upstream: Some(poorgit_git::Upstream {
            reference: "refs/remotes/origin/main".into(),
            remote: "origin".into(),
            branch: "main".into(),
            status: UpstreamStatus::Tracking {
                ahead: 0,
                behind: 0,
            },
            push_replaces: None,
        }),
        ..branch("main", true)
    }];
    assert_eq!(
        key(&mut app, "p"),
        [Effect::Core(Command::Change(Change::Sync(SyncOp::Pull {
            branch: "main".into(),
            upstream: None,
            reconcile: None
        })))]
    );
}

#[test]
fn continues_aborts_or_skips_what_is_under_way() {
    let mut app = commits_panel(3);
    assert_eq!(key(&mut app, "m"), []);
    assert_eq!(
        app.notice.as_deref(),
        Some("You are currently neither rebasing nor merging")
    );
    app.operation = Some(Operation::Rebase);
    key(&mut app, "m");
    assert!(
        matches!(app.popups.shown(), Some(Popup::Menu(menu)) if menu.title == "Rebase options")
    );
    assert_eq!(
        menu_labels(&app),
        [
            (Some('c'), "continue".into()),
            (Some('a'), "abort".into()),
            (Some('s'), "skip".into())
        ]
    );
    assert_eq!(
        key(&mut app, "c"),
        [rebasing(RebaseOp::Step(
            Operation::Rebase,
            OperationStep::Continue
        ))]
    );
    assert_eq!(shown_status(&app).as_deref(), Some("Rebasing"));
    app.operation = Some(Operation::Merge);
    key(&mut app, "m");
    assert_eq!(
        menu_labels(&app),
        [(Some('c'), "continue".into()), (Some('a'), "abort".into())],
        "a merge has nothing to skip"
    );
    key(&mut app, "<esc>");
    assert_eq!(app.popups.shown(), None);
}

#[test]
fn offers_to_view_or_abort_conflicts_a_rebase_stopped_for() {
    let mut app = commits_panel(3);
    let op = RebaseOp::Step(Operation::CherryPick, OperationStep::Continue);
    let effects = app.update(Message::Core(Event::Rebased {
        op,
        result: conflicts(Operation::CherryPick),
    }));
    assert_eq!(effects, [Effect::GiveTimeToRead(1)]);
    assert_eq!(
        menu_labels(&app),
        [
            (None, "View conflicts".into()),
            (Some('a'), "Abort the cherry-pick".into())
        ]
    );
    key(&mut app, "<enter>");
    assert_eq!(app.focused, Panel::Files);
    assert_eq!(app.popups.shown(), None);

    app.update(Message::Core(Event::Rebased {
        op: RebaseOp::ChangeTodos(Vec::new()),
        result: Err(RebaseFailure::Failed("fatal: no".into())),
    }));
    assert!(
        matches!(app.popups.shown(), Some(Popup::Alert { message, .. }) if message == "fatal: no")
    );
}

fn conflicts(operation: Operation) -> Result<(), RebaseFailure> {
    Err(RebaseFailure::Conflicts {
        operation: Some(operation),
        left: Vec::new(),
    })
}

#[test]
fn offers_to_abort_only_a_merge_that_conflicts_in_a_rebase() {
    let mut app = commits_panel(3);
    app.update(Message::Core(Event::Rebased {
        op: RebaseOp::Step(Operation::Rebase, OperationStep::Continue),
        result: conflicts(Operation::Merge),
    }));
    refresh_during(&mut app, vec![file(b"UU", "a")], Some(Operation::Merge));
    assert_eq!(menu_labels(&app)[1], (Some('a'), "Abort the merge".into()));
    assert_eq!(
        key(&mut app, "a"),
        rebase_effect(RebaseOp::Step(Operation::Merge, OperationStep::Abort))
    );
}

#[test]
fn warns_that_the_rebase_goes_on_without_a_merge_aborted_in_it() {
    let warning = "The merge \"Merge branch 'topic'\" was aborted. Continuing the rebase \
                   leaves it out, along with the commits it merged. Continue anyway?";
    let warns = |app: &App| matches!(app.popups.shown(), Some(Popup::Confirm { prompt, .. }) if prompt == warning);
    let go_on = rebase_effect(RebaseOp::Step(Operation::Rebase, OperationStep::Continue));
    let mut app = commits_panel(3);
    app.update(Message::Core(Event::Rebased {
        op: RebaseOp::Step(Operation::Rebase, OperationStep::Continue),
        result: conflicts(Operation::Merge),
    }));
    refresh_during(&mut app, vec![file(b"UU", "a")], Some(Operation::Merge));
    key(&mut app, "a");
    app.update(Message::Core(Event::Refreshed(Ok(Box::new(Snapshot {
        operation: Some(Operation::Rebase),
        aborted_merge: Some("Merge branch 'topic'".into()),
        ..empty_snapshot(Vec::new())
    })))));
    app.update(Message::Core(Event::ConflictsResolved(Operation::Rebase)));
    assert!(warns(&app));
    key(&mut app, "<esc>");
    key(&mut app, "m");
    assert_eq!(key(&mut app, "c"), []);
    assert!(warns(&app), "later, from the options menu");
    assert_eq!(key(&mut app, "<enter>"), go_on);
}

fn rebase_effect(op: RebaseOp) -> Vec<Effect> {
    vec![rebasing(op)]
}

/// Answers the last request for a commit's message, that of `hash`.
fn message_read(app: &mut App, hash: &str, message: &str) {
    app.update(Message::Core(Event::CommitMessageLoaded {
        id: app.asked_messages.last_id,
        hash: hash.into(),
        result: Ok(message.into()),
    }));
}

#[test]
fn opens_the_popup_each_message_was_asked_for_whichever_is_read_first() {
    let mut app = commits_panel(3);
    let reword = key(&mut app, "r");
    key(&mut app, "F");
    let amend = key(&mut app, "r");
    let mut read = |effects: &[Effect]| {
        let [Effect::Core(Command::LoadCommitMessage { id, hash })] = effects else {
            panic!("expected a message to be read: {effects:?}");
        };
        app.update(Message::Core(Event::CommitMessageLoaded {
            id: *id,
            hash: hash.clone(),
            result: Ok("subject".into()),
        }));
        let (title, _) = commit_popup(&app).map(CommitMessage::titles)?;
        key(&mut app, "<esc>");
        Some(title)
    };
    assert_eq!(read(&amend), Some("Create \"amend!\" commit"));
    assert_eq!(read(&reword), Some("Reword commit"));
    assert_eq!(read(&reword), None, "answered already");
}

#[test]
fn rewords_a_commit_in_the_popup() {
    let mut app = commits_panel(3);
    key(&mut app, "j");
    assert_eq!(
        key(&mut app, "r"),
        [Effect::Core(Command::LoadCommitMessage {
            id: 1,
            hash: "c1".into()
        })]
    );
    message_read(&mut app, "c1", "subject\n\nbody\nmore");
    let Some(popup) = commit_popup(&app) else {
        panic!("expected the message to edit");
    };
    assert_eq!(popup.message(), ("subject".into(), "body\nmore".into()));
    assert_eq!(popup.titles(), ("Reword commit", "Commit description"));
    type_text(&mut app, " reworded");
    assert_eq!(
        key(&mut app, "<enter>"),
        rebase_effect(RebaseOp::Reword {
            hash: "c1".into(),
            summary: "subject reworded".into(),
            description: "body\nmore".into(),
        })
    );
    assert_eq!(shown_status(&app).as_deref(), Some("Rewording"));
    app.asked_messages.ask(MessageFor::Reword);
    message_read(&mut app, "c0", "head");
    assert_eq!(
        key(&mut app, "<enter>"),
        rebase_effect(RebaseOp::Reword {
            hash: "c0".into(),
            summary: "head".into(),
            description: String::new(),
        })
    );
}

#[test]
fn keeps_a_message_typed_for_what_is_not_done() {
    let purposes = [
        Purpose::Reword { hash: "c0".into() },
        Purpose::Reword { hash: "c1".into() },
        Purpose::AmendCommit {
            hash: "c1".into(),
            with_changes: true,
        },
        Purpose::PatchCommit { before: false },
        Purpose::PatchCommit { before: true },
    ];
    for purpose in purposes {
        let mut app = commits_panel(4);
        app.patch = Some(CustomPatch::new("c1".into(), true));
        app.open(Popup::CommitMessage(CommitMessage::new(
            "typed",
            "for it",
            purpose.clone(),
        )));
        let submit = |app: &mut App| {
            let Some(Effect::Core(Command::Change(Change::Rebase { op, .. }))) =
                key(app, "<enter>").pop()
            else {
                panic!("{purpose:?}: {:?}", app.notice);
            };
            assert_eq!(app.popups.shown(), None);
            op
        };
        let is_back = |app: &App, after: &str| {
            let popup = commit_popup(app);
            let kept = popup.map(|popup| (&popup.purpose, popup.message()));
            let typed = ("typed".to_owned(), "for it".to_owned());
            assert_eq!(kept, Some((&purpose, typed)), "after {after}");
        };
        let asked = |app: &mut App, op| {
            let lost = vec![DiscardLoss::Staged(vec!["file1".into()])];
            let result = Err(RebaseFailure::WouldLose(lost));
            app.update(Message::Core(Event::Rebased { op, result }));
        };

        let op = submit(&mut app);
        asked(&mut app, op);
        app.popups.read_all();
        key(&mut app, "<esc>");
        is_back(&app, "answering no");

        let op = submit(&mut app);
        app.alert("in use".into());
        asked(&mut app, op);
        let checked_out = app.head.replace(Head::Branch("other".into()));
        app.popups.read_all();
        key(&mut app, "<esc>");
        is_back(&app, "another checkout");
        app.head = checked_out;

        let op = submit(&mut app);
        app.update(Message::Core(Event::Rebased {
            op,
            result: Err(RebaseFailure::Failed("refused".into())),
        }));
        app.popups.read_all();
        key(&mut app, "<esc>");
        is_back(&app, "a failure");

        let op = submit(&mut app);
        asked(&mut app, op);
        app.popups.read_all();
        app.commits.listed.items.drain(..2);
        let effects = key_with_heads(&mut app, "<enter>");
        let [Effect::Core(Command::Change(Change::Rebase { op, head, .. }))] = &effects[..] else {
            panic!("{purpose:?}: {effects:?}");
        };
        assert_eq!(head.as_deref(), Some("c0"), "what it was asked about on");
        app.update(Message::Core(Event::Rebased {
            op: op.clone(),
            result: Err(RebaseFailure::Failed("`HEAD` has moved".into())),
        }));
        app.popups.read_all();
        key(&mut app, "<esc>");
        is_back(&app, "answering yes once `HEAD` has moved");
    }
}

#[test]
fn plans_on_the_head_that_shows() {
    let head_of = |effects: &[Effect]| match effects {
        [
            Effect::Core(Command::Change(
                Change::Rebase { head, .. }
                | Change::Undo { head, .. }
                | Change::Discard {
                    op: DiscardOp::Reset(Reset::To { head, .. }),
                    ..
                },
            )),
        ] => head.clone(),
        effects => panic!("{effects:?}"),
    };
    let come_above = |app: &mut App| {
        let mut newer = app.commits.listed.items[0].clone();
        newer.hash = "newer".into();
        app.commits.listed.items.insert(0, newer);
    };
    for (keys, asked_on) in [
        // A rebase changes the commit asked about, whatever has come above it since.
        (["d", "<enter>"], "newer"),
        // These would lose what has.
        (["g", "h"], "c0"),
        (["z", "<enter>"], "c0"),
    ] {
        let mut app = app_with_reflog_and_tags();
        key(&mut app, "4");
        assert_eq!(key(&mut app, keys[0]), [], "{keys:?} asks first");
        come_above(&mut app);
        let effects = key_with_heads(&mut app, keys[1]);
        assert_eq!(head_of(&effects).as_deref(), Some(asked_on), "{keys:?}");
    }
}

#[test]
fn changes_the_commit_asked_about_once_others_come_above_it() {
    let amend = RebaseOp::AmendTo("c1".into());
    let reword = RebaseOp::RewordInEditor("c1".into());
    for (label, op) in [("A", amend), ("R", reword)] {
        let mut app = commits_panel(3);
        key(&mut app, "j");
        key(&mut app, label);
        let mut newer = app.commits.listed.items[0].clone();
        newer.hash = "newer".into();
        app.commits.listed.items.insert(0, newer);
        assert_eq!(key(&mut app, "<enter>"), rebase_effect(op));
    }
}

#[test]
fn rewords_in_the_editor_once_confirmed() {
    let mut app = commits_panel(3);
    key(&mut app, "R");
    assert_eq!(confirm_title(&app), Some("Reword in editor"));
    assert_eq!(
        key(&mut app, "<enter>"),
        rebase_effect(RebaseOp::RewordInEditor("c0".into()))
    );
    key(&mut app, "j");
    key(&mut app, "R");
    assert_eq!(
        key(&mut app, "<enter>"),
        rebase_effect(RebaseOp::RewordInEditor("c1".into()))
    );
}

#[test]
fn rewords_only_head_while_rebasing() {
    let mut app = rebasing_app();
    key(&mut app, "j");
    assert_eq!(key(&mut app, "r"), []);
    assert_eq!(
        app.notice.as_deref(),
        Some("Rewording commits while interactively rebasing is not currently supported")
    );
    key(&mut app, "j");
    key(&mut app, "j");
    assert!(matches!(
        &key(&mut app, "r")[..],
        [Effect::Core(Command::LoadCommitMessage { .. })]
    ));
    key(&mut app, "j");
    assert_eq!(key(&mut app, "r"), []);
    assert_eq!(
        app.notice.as_deref(),
        Some("Can't perform this action during a rebase")
    );
}

#[test]
fn moves_a_commit_down_and_up_by_rebasing() {
    let mut app = commits_panel(4);
    key(&mut app, "j");
    let down = move_commits(&["c1"], below("c2"), true, 1);
    assert_eq!(key(&mut app, "<c-j>"), rebase_effect(down.clone()));
    assert_eq!(shown_status(&app).as_deref(), Some("Moving"));
    app.update(Message::Core(Event::Rebased {
        op: down,
        result: Ok(()),
    }));
    assert_eq!(
        app.commits.listed.list.selected, 2,
        "the selection follows the commit"
    );
    assert_eq!(
        key(&mut app, "<c-k>"),
        rebase_effect(move_commits(&["c2"], below("c0"), false, -1))
    );
    key(&mut app, "k");
    key(&mut app, "k");
    assert_eq!(key(&mut app, "<c-k>"), []);
    assert_eq!(app.notice.as_deref(), Some("Cannot move any further"));
    app.commits.listed.items[0].parents.push("other".into());
    assert_eq!(key(&mut app, "<c-j>"), []);
    assert_eq!(app.notice.as_deref(), Some("Cannot move a merge commit"));
}

#[test]
fn moves_a_todo_among_the_others_while_rebasing() {
    let mut app = rebasing_app();
    assert_eq!(
        key(&mut app, "<c-j>"),
        rebase_effect(RebaseOp::MoveTodos {
            targets: vec![TodoTarget::UpdateRef("refs/heads/topic".into())],
            by: 1
        })
    );
    key(&mut app, "j");
    assert_eq!(
        key(&mut app, "<c-k>"),
        rebase_effect(RebaseOp::MoveTodos {
            targets: vec![TodoTarget::Commit("c0".into())],
            by: -1
        })
    );
    app.update(Message::Core(Event::Rebased {
        op: RebaseOp::MoveTodos {
            targets: vec![TodoTarget::Commit("c0".into())],
            by: -1,
        },
        result: Ok(()),
    }));
    assert_eq!(app.commits.listed.list.selected, 0);
    key(&mut app, "j");
    key(&mut app, "j");
    assert_eq!(key(&mut app, "<c-j>"), [], "not past the commit stopped at");
    assert_eq!(app.notice.as_deref(), Some("Cannot move any further"));
}

#[test]
fn follows_a_moved_commit_with_another_tab_shown() {
    let mut app = commits_panel(4);
    key(&mut app, "j");
    key(&mut app, "]");
    app.update(Message::Core(Event::Rebased {
        op: move_commits(&["c1"], below("c2"), true, 1),
        result: Ok(()),
    }));
    assert_eq!(app.view(Panel::Commits), View::Reflog);
    assert_eq!(app.commits.listed.list.selected, 2);
}

#[test]
fn drops_an_update_ref_through_git_once_confirmed() {
    let mut app = rebasing_app();
    key(&mut app, "d");
    assert_eq!(confirm_title(&app), Some("Drop commit"));
    assert_eq!(
        key(&mut app, "<enter>"),
        rebase_effect(RebaseOp::DeleteUpdateRefs {
            references: vec!["refs/heads/topic".into()],
            changes: Vec::new(),
        })
    );
}

#[test]
fn selects_a_range_of_commits_as_lazygit() {
    let mut app = commits_panel(5);
    key(&mut app, "v");
    key(&mut app, "j");
    assert_eq!(app.commits.listed.list.selected_range(), 0..=1);
    key(&mut app, "<esc>");
    assert_eq!(
        app.commits.listed.list.selected_range(),
        1..=1,
        "escape ends it"
    );
    key(&mut app, "<s-down>");
    key(&mut app, "<s-down>");
    assert_eq!(app.commits.listed.list.selected_range(), 1..=3);
    key(&mut app, "k");
    assert_eq!(
        app.commits.listed.list.selected_range(),
        2..=2,
        "moving without shift ends it"
    );
    key(&mut app, "<s-up>");
    assert_eq!(key(&mut app, "r"), []);
    assert_eq!(
        app.notice.as_deref(),
        Some("Action does not support range selection, please select a single item")
    );
}

#[test]
fn acts_on_a_range_of_commits_by_rebasing() {
    let mut app = commits_panel(5);
    key(&mut app, "v");
    key(&mut app, "j");
    key(&mut app, "s");
    assert_eq!(
        key(&mut app, "<enter>"),
        [edit(&["c0", "c1"], TodoCommand::Squash, "")]
    );
    app.update(Message::Core(Event::Rebased {
        op: RebaseOp::Edit {
            hashes: vec!["c0".into(), "c1".into()],
            command: TodoCommand::Squash,
            flag: String::new(),
        },
        result: Ok(()),
    }));
    assert_eq!(
        (
            app.commits.listed.list.selected,
            app.commits.listed.list.range
        ),
        (0, None),
        "the commit left in the first one's place is selected"
    );

    key(&mut app, "j");
    key(&mut app, "<s-down>");
    key(&mut app, "d");
    assert_eq!(
        key(&mut app, "<enter>"),
        [edit(&["c1", "c2"], TodoCommand::Drop, "")]
    );
    assert_eq!(
        key(&mut app, "e"),
        [edit(&["c1", "c2"], TodoCommand::Edit, "")]
    );
    key(&mut app, "<s-down>");
    key(&mut app, "<s-down>");
    assert_eq!(key(&mut app, "s"), []);
    assert_eq!(
        app.notice.as_deref(),
        Some("There's no commit below to squash into")
    );
}

#[test]
fn acts_on_a_range_ending_at_a_merge_as_lazygit() {
    let mut app = commits_panel(5);
    app.commits.listed.items[2].parents.push("other".into());
    key(&mut app, "v");
    key(&mut app, "j");
    key(&mut app, "j");
    assert_eq!(
        key(&mut app, "e"),
        [edit(&["c0", "c1", "c2"], TodoCommand::Edit, "")]
    );
    assert_eq!(key(&mut app, "d"), []);
    assert_eq!(
        app.notice.as_deref(),
        Some("Dropping a merge commit requires a single selected item")
    );
    assert_eq!(key(&mut app, "f"), []);
    assert_eq!(
        app.notice.as_deref(),
        Some("Cannot squash or fixup a merge commit")
    );
    assert_eq!(key(&mut app, "<c-j>"), []);
    assert_eq!(app.notice.as_deref(), Some("Cannot move a merge commit"));
}

/// Commits `c0` to `c4` on `main`, with `rebase.updateRefs` set and branch `lower` at `c2`.
fn stacked_commits_panel() -> App {
    let mut app = commits_panel(5);
    app.updates_refs = true;
    app.branches.items.push(Branch {
        hash: "c2".into(),
        ..branch("lower", false)
    });
    app
}

/// Does `kind` with the pointer on the commits panel's `row`th visible row.
fn on_commit_row(app: &mut App, kind: Mouse, row: u16) -> Vec<Effect> {
    let inner = layout::inner(app.areas().panel(Panel::Commits));
    without_heads(mouse(app, kind, inner.x + 1, inner.y + row))
}

#[test]
fn drags_a_commit_into_a_stacked_branch() {
    let mut app = stacked_commits_panel();
    assert_eq!(
        on_commit_row(&mut app, Mouse::Click, 0),
        [],
        "the selection"
    );
    assert_eq!(
        app.commit_rows(Panel::Commits),
        Some(commit_rows(0..5)),
        "none yet"
    );
    on_commit_row(&mut app, Mouse::Drag, 1);
    let lower = CommitRow::Branch { index: 2, row: 0 };
    assert_eq!(
        app.commit_rows(Panel::Commits),
        Some(vec![
            CommitRow::Commit(0),
            CommitRow::Commit(1),
            CommitRow::Drop(2),
            lower,
            CommitRow::Commit(2),
            CommitRow::Commit(3),
            CommitRow::Commit(4),
        ]),
        "below c1, above lower's branch, which shows to drop either side of"
    );
    on_commit_row(&mut app, Mouse::Drag, 3);
    assert_eq!(
        app.commit_rows(Panel::Commits)
            .map(|rows| rows[2..4].to_vec()),
        Some(vec![lower, CommitRow::Drop(2)]),
        "below lower's name, into it"
    );
    assert_eq!(
        on_commit_row(&mut app, Mouse::Release, 2),
        [rebasing(move_commits(
            &["c0"],
            above("c2", &["lower"]),
            true,
            1
        ))]
    );
    assert_eq!(app.commit_rows(Panel::Commits), None);
}

fn commit_rows(indices: std::ops::Range<usize>) -> Vec<CommitRow> {
    indices.map(CommitRow::Commit).collect()
}

#[test]
fn selects_the_commit_pressed_when_the_selection_is_released_unmoved() {
    let mut app = commits_panel(4);
    key(&mut app, "<shift+down>");
    assert_eq!(on_commit_row(&mut app, Mouse::Click, 0), []);
    assert!(
        app.commits.listed.list.selects_several(),
        "pressing keeps it"
    );
    on_commit_row(&mut app, Mouse::Release, 0);
    assert_eq!(app.commits.listed.list.selected_range(), 0..=0);
    on_commit_row(&mut app, Mouse::Click, 2);
    assert_eq!(
        app.commit_rows(Panel::Commits),
        None,
        "elsewhere, a click as ever"
    );
    assert_eq!(app.commits.listed.list.selected, 2);
    assert_eq!(on_commit_row(&mut app, Mouse::Release, 2), []);
}

#[test]
fn drags_todos_only_among_the_todos() {
    let mut app = rebasing_app();
    key(&mut app, "j");
    on_commit_row(&mut app, Mouse::Click, 1);
    on_commit_row(&mut app, Mouse::Drag, 0);
    assert_eq!(
        on_commit_row(&mut app, Mouse::Release, 0),
        rebase_effect(RebaseOp::MoveTodos {
            targets: vec![TodoTarget::Commit("c0".into())],
            by: -1,
        })
    );
    on_commit_row(&mut app, Mouse::Click, 1);
    on_commit_row(&mut app, Mouse::Drag, 4);
    assert_eq!(
        app.commit_rows(Panel::Commits).map(|rows| rows[3]),
        Some(CommitRow::Drop(3)),
        "no further than the last todo"
    );
    assert_eq!(
        on_commit_row(&mut app, Mouse::Release, 4),
        rebase_effect(RebaseOp::MoveTodos {
            targets: vec![TodoTarget::Commit("c0".into())],
            by: 1,
        })
    );
}

#[test]
fn cancels_a_drag_with_escape() {
    let mut app = stacked_commits_panel();
    on_commit_row(&mut app, Mouse::Click, 0);
    on_commit_row(&mut app, Mouse::Drag, 4);
    assert_eq!(key(&mut app, "<esc>"), []);
    assert_eq!(app.commit_rows(Panel::Commits), None);
    assert_eq!(on_commit_row(&mut app, Mouse::Release, 4), []);
    assert_eq!(app.commits.listed.list.selected, 0);
}

#[test]
fn scrolls_while_dragging_past_the_panels_edge() {
    let mut app = commits_panel(60);
    let height = u16::try_from(app.panel_height(Panel::Commits)).unwrap_or(u16::MAX);
    on_commit_row(&mut app, Mouse::Click, 0);
    let effects = on_commit_row(&mut app, Mouse::Drag, height);
    let Some(&Effect::Autoscroll(tick)) = effects.first() else {
        panic!("expected scrolling to be scheduled, got {effects:?}");
    };
    assert_eq!(tick.after, std::time::Duration::from_millis(300));
    let next = app.update(Message::Autoscroll(tick.generation));
    assert_eq!(app.commits.listed.list.offset, 1);
    assert!(
        matches!(next[..], [Effect::Autoscroll(next)] if next.after < tick.after),
        "{next:?}"
    );
    on_commit_row(&mut app, Mouse::Drag, 3);
    assert_eq!(
        app.update(Message::Autoscroll(tick.generation)),
        [],
        "back inside, it stops"
    );
}

#[test]
fn moves_a_commit_into_and_out_of_a_stacked_branch() {
    let mut app = stacked_commits_panel();
    key(&mut app, "j");
    assert_eq!(
        key(&mut app, "<c-j>"),
        [rebasing(move_commits(
            &["c1"],
            above("c2", &["lower"]),
            true,
            0
        ))],
        "to the end of lower first, staying where it is"
    );
    key(&mut app, "j");
    assert_eq!(
        key(&mut app, "<c-k>"),
        [rebasing(move_commits(&["c2"], below("c1"), false, 0))],
        "out of lower, staying where it is"
    );
    app.updates_refs = false;
    assert_eq!(
        key(&mut app, "<c-k>"),
        [rebasing(move_commits(&["c2"], below("c0"), false, -1))],
        "past the commit above, without rebase.updateRefs"
    );
}

#[test]
fn moves_a_range_of_commits_by_rebasing() {
    let mut app = commits_panel(5);
    key(&mut app, "j");
    key(&mut app, "v");
    key(&mut app, "j");
    let down = move_commits(&["c1", "c2"], below("c3"), true, 1);
    assert_eq!(key(&mut app, "<c-j>"), rebase_effect(down.clone()));
    app.update(Message::Core(Event::Rebased {
        op: down,
        result: Ok(()),
    }));
    assert_eq!(
        app.commits.listed.list.selected_range(),
        2..=3,
        "the range follows the commits"
    );
    assert_eq!(
        key(&mut app, "<c-j>"),
        [rebasing(move_commits(&["c2", "c3"], below("c4"), true, 1))],
        "below the root"
    );
    key(&mut app, "<s-down>");
    assert_eq!(key(&mut app, "<c-j>"), []);
    assert_eq!(app.notice.as_deref(), Some("Cannot move any further"));
    key(&mut app, "<s-up>");
    assert_eq!(
        key(&mut app, "<c-k>"),
        [rebasing(move_commits(
            &["c2", "c3"],
            below("c0"),
            false,
            -1
        ))]
    );
}

#[test]
fn acts_on_a_range_of_todos_while_rebasing() {
    let mut app = rebasing_app();
    key(&mut app, "j");
    key(&mut app, "v");
    key(&mut app, "j");
    assert_eq!(
        key(&mut app, "d"),
        rebase_effect(RebaseOp::ChangeTodos(vec![
            todo_change("c0", TodoCommand::Drop, ""),
            todo_change("c1", TodoCommand::Drop, ""),
        ]))
    );
    let up = RebaseOp::MoveTodos {
        targets: vec![
            TodoTarget::Commit("c0".into()),
            TodoTarget::Commit("c1".into()),
        ],
        by: -1,
    };
    assert_eq!(key(&mut app, "<c-k>"), rebase_effect(up.clone()));
    app.update(Message::Core(Event::Rebased {
        op: up,
        result: Ok(()),
    }));
    assert_eq!(app.commits.listed.list.selected_range(), 0..=1);
    key(&mut app, "<esc>");
    key(&mut app, "j");
    key(&mut app, "<s-down>");
    assert_eq!(key(&mut app, "s"), [], "c1 and c2, which isn't a todo");
    assert_eq!(
        app.notice.as_deref(),
        Some("When rebasing, this action only works on a selection of TODO commits.")
    );
}

#[test]
fn drops_update_refs_among_a_range_of_todos_through_git() {
    let mut app = rebasing_app();
    key(&mut app, "v");
    key(&mut app, "j");
    assert_eq!(key(&mut app, "d"), []);
    assert_eq!(confirm_title(&app), Some("Drop commit"));
    let drop = RebaseOp::DeleteUpdateRefs {
        references: vec!["refs/heads/topic".into()],
        changes: vec![todo_change("c0", TodoCommand::Drop, "")],
    };
    assert_eq!(key(&mut app, "<enter>"), rebase_effect(drop.clone()));
    app.update(Message::Core(Event::Rebased {
        op: drop,
        result: Ok(()),
    }));
    assert_eq!(
        app.commits.listed.list.selected_range(),
        0..=0,
        "the range is short of the update-ref"
    );
}

#[test]
fn amends_the_staged_changes_into_a_commit() {
    let mut app = commits_panel(3);
    key(&mut app, "j");
    key(&mut app, "A");
    assert_eq!(confirm_title(&app), Some("Amend commit"));
    assert_eq!(
        key(&mut app, "<enter>"),
        rebase_effect(RebaseOp::AmendTo("c1".into()))
    );
    assert_eq!(shown_status(&app).as_deref(), Some("Amending"));
    key(&mut app, "k");
    key(&mut app, "A");
    assert_eq!(
        key(&mut app, "<enter>"),
        rebase_effect(RebaseOp::AmendTo("c0".into())),
        "head, which the core amends in place"
    );
}

#[test]
fn creates_fixup_and_amend_commits() {
    let mut app = commits_panel(3);
    key(&mut app, "j");
    key(&mut app, "F");
    assert_eq!(
        menu_labels(&app),
        [
            (Some('f'), "fixup! commit".into()),
            (Some('a'), "amend! commit with changes".into()),
            (
                Some('r'),
                "amend! commit without changes (pure reword)".into()
            )
        ]
    );
    assert_eq!(
        key(&mut app, "f"),
        rebase_effect(RebaseOp::CreateFixup("c1".into()))
    );
    assert_eq!(shown_status(&app).as_deref(), Some("Creating fixup commit"));
    key(&mut app, "F");
    assert_eq!(
        key(&mut app, "r"),
        [Effect::Core(Command::LoadCommitMessage {
            id: 1,
            hash: "c1".into()
        })]
    );
    message_read(&mut app, "c1", "old subject");
    assert_eq!(
        commit_popup(&app).map(CommitMessage::titles),
        Some(("Create \"amend!\" commit", "Commit description"))
    );
    type_text(&mut app, "!");
    assert_eq!(
        key(&mut app, "<enter>"),
        rebase_effect(RebaseOp::CreateAmend {
            hash: "c1".into(),
            summary: "old subject!".into(),
            description: String::new(),
            with_changes: false,
        })
    );
}

#[test]
fn applies_fixup_commits_above_the_selection_or_in_the_branch() {
    let mut app = commits_panel(4);
    key(&mut app, "j");
    key(&mut app, "S");
    assert_eq!(
        key(&mut app, "a"),
        rebase_effect(RebaseOp::Autosquash(FixupsOf::Above("c1".into())))
    );
    key(&mut app, "S");
    assert_eq!(key(&mut app, "b"), []);
    assert!(
        app.notice
            .as_deref()
            .is_some_and(|notice| notice.starts_with("Cannot squash commits in current branch"))
    );
    app.commits.listed.items[2].status = CommitStatus::Merged;
    key(&mut app, "S");
    assert_eq!(
        key(&mut app, "b"),
        rebase_effect(RebaseOp::Autosquash(FixupsOf::Branch))
    );
}

#[test]
fn sets_whose_message_a_fixup_todo_keeps() {
    let mut app = commits_panel(3);
    assert_eq!(key(&mut app, "c"), []);
    assert_eq!(
        app.notice.as_deref(),
        Some("This action only works during an interactive rebase")
    );
    let mut app = rebasing_app();
    key(&mut app, "j");
    assert_eq!(key(&mut app, "c"), []);
    assert_eq!(
        app.notice.as_deref(),
        Some("This action only works on fixup commits")
    );
    if let Some(todo) = &mut app.commits.listed.items[1].action {
        todo.command = TodoCommand::Fixup;
    }
    key(&mut app, "c");
    assert_eq!(
        key(&mut app, "c"),
        rebase_effect(RebaseOp::ChangeTodos(vec![todo_change(
            "c0",
            TodoCommand::Fixup,
            "-C"
        )]))
    );
}

#[test]
fn starts_a_rebase_from_the_branchs_first_commit() {
    let mut app = commits_panel(4);
    assert_eq!(key(&mut app, "i"), []);
    assert!(
        app.notice
            .as_deref()
            .is_some_and(|notice| notice.ends_with("by selecting the commit and pressing `e`."))
    );
    app.commits.listed.items[2].status = CommitStatus::Merged;
    assert_eq!(key(&mut app, "i"), rebase_effect(RebaseOp::EditBranch));
}

const CONFLICTED: &str = "a\n<<<<<<< HEAD\nours\n=======\ntheirs\n>>>>>>> topic\nb\n";

/// A refresh finding `files`, while `operation` is under way.
fn refresh_during(app: &mut App, files: Vec<File>, operation: Option<Operation>) -> Vec<Effect> {
    app.update(Message::Core(Event::Refreshed(Ok(Box::new(Snapshot {
        operation,
        ..empty_snapshot(files)
    })))))
}

/// The files panel on `a`, conflicted, its conflicts read; `b`, changed, is left out while
/// there are conflicts.
fn merging_app() -> App {
    let (mut app, effects) = app_with(vec![file(b"UU", "a"), file(b"M ", "b")]);
    assert!(effects.contains(&Effect::Core(Command::LoadConflicts("a".into()))));
    assert!(renders(&effects).is_empty(), "no diff of a conflicted file");
    app.update(Message::Core(Event::ConflictsLoaded {
        path: "a".into(),
        result: Ok(CONFLICTED.into()),
    }));
    app
}

fn discard(op: DiscardOp) -> Effect {
    Effect::Core(Command::Change(Change::Discard {
        op,
        accepted: Vec::new(),
    }))
}

#[test]
fn discards_the_selected_files_changes_as_lazygit() {
    let (mut app, _) = app_with(vec![file(b"MM", "a"), file(b"M ", "dir/b")]);
    // The root, then a.
    key(&mut app, "j");
    key(&mut app, "d");
    assert_eq!(
        menu_labels(&app),
        [
            (Some('x'), "Discard all changes".into()),
            (Some('u'), "Discard unstaged changes".into()),
        ]
    );
    assert_eq!(
        key(&mut app, "x"),
        [discard(DiscardOp::Files {
            discards: Discards::All,
            files: vec![file(b"MM", "a")],
            directories: Vec::new(),
        })]
    );
    key(&mut app, "j");
    key(&mut app, "d");
    assert_eq!(key(&mut app, "u"), []);
    assert_eq!(
        app.notice.as_deref(),
        Some("The selected items don't have both staged and unstaged changes.")
    );
    key(&mut app, "<esc>");
    assert_eq!(key(&mut app, "x"), [], "the menu closed, x is no discard");
    key(&mut app, "d");
    assert_eq!(
        key(&mut app, "x"),
        [discard(DiscardOp::Files {
            discards: Discards::All,
            files: vec![file(b"M ", "dir/b")],
            directories: vec!["dir".into()],
        })]
    );
}

/// The files panel of a repository with a submodule at `lib` and a linked worktree at `tree`.
fn app_with_repositories(files: Vec<File>) -> App {
    let mut app = app_with_worktrees();
    key(&mut app, "[");
    let mut worktrees = app.worktrees.items.clone();
    worktrees[1].path = "/code/repo/tree".into();
    let snapshot = Snapshot {
        worktrees,
        submodules: app.submodules.items.clone(),
        ..empty_snapshot(files)
    };
    app.update(Message::Core(Event::Refreshed(Ok(Box::new(snapshot)))));
    app
}

#[test]
fn discards_a_submodule_or_worktree_on_its_own() {
    for (path, menu_key, op) in [
        ("lib", "<enter>", DiscardOp::Submodule("lib".into())),
        ("tree", "w", DiscardOp::Worktree("/code/repo/tree".into())),
    ] {
        let mut app = app_with_repositories(vec![file(b"??", path)]);
        key(&mut app, "d");
        assert_eq!(key(&mut app, menu_key), [discard(op)]);
    }
    for (path, refused) in [
        ("lib", "Multiselection not supported for submodules"),
        ("tree", "Multiselection not supported for worktrees"),
    ] {
        let mut app = app_with_repositories(vec![file(b"D ", path), file(b"??", path)]);
        key(&mut app, "d");
        assert!(app.popups.shown().is_some(), "one, with two changes");
        let mut app = app_with_repositories(vec![file(b" M", "a"), file(b" M", path)]);
        assert_eq!(key(&mut app, "d"), []);
        assert_eq!(app.notice.as_deref(), Some(refused));
        assert_eq!(app.popups.shown(), None);
    }
}

#[test]
fn stages_the_selected_files_and_directories_or_all() {
    let files = || {
        vec![
            file(b" M", "a"),
            file(b"??", "dir/new"),
            file(b"UU", "dir/x"),
            file(b"M ", "z"),
        ]
    };
    let toggle = |files: &[File]| {
        [Effect::Core(Command::Change(Change::ToggleStaged(
            files.to_vec(),
        )))]
    };
    let (mut app, _) = app_with(files());
    // The conflict shows alone until it's resolved.
    assert_eq!(key(&mut app, "a"), toggle(&files()[2..3]));
    app.files.show_only(None);
    key(&mut app, "<");
    assert_eq!(key(&mut app, "a"), toggle(&files()));
    assert_eq!(key(&mut app, "<space>"), toggle(&files()));
    key(&mut app, "j");
    assert_eq!(key(&mut app, "<space>"), toggle(&files()[..1]));
    key(&mut app, "v");
    key(&mut app, "j");
    key(&mut app, "j");
    assert_eq!(key(&mut app, "<space>"), toggle(&files()[..3]));

    let (mut app, _) = app_with(Vec::new());
    assert_eq!(key(&mut app, "a"), []);
    assert_eq!(key(&mut app, "<space>"), []);
}

#[test]
fn resolves_a_conflict_without_markers_from_the_menu() {
    let binary = File {
        conflict_marker_size: 0,
        ..file(b"UU", "a")
    };
    for open in ["<space>", "<enter>", "M"] {
        let (mut app, effects) = app_with(vec![binary.clone()]);
        assert_eq!(
            renders(&effects).len(),
            1,
            "its diff, as there are no markers"
        );
        assert_eq!(key(&mut app, open), []);
        assert_eq!(
            menu_labels(&app),
            [
                (Some('c'), "Use current changes".into()),
                (Some('i'), "Use incoming changes".into()),
                (Some('k'), "Keep file as it is".into()),
                (Some('d'), "Delete file".into()),
                (Some('m'), "Open external merge tool".into()),
            ]
        );
        assert_eq!(
            key(&mut app, "i"),
            [Effect::Core(Command::Change(Change::ResolveConflict {
                path: "a".into(),
                resolution: Resolution::Theirs
            }))]
        );
    }
}

#[test]
fn resolves_a_submodules_conflict_as_the_commit_checked_out() {
    let conflict = File {
        conflict_marker_size: 0,
        ..file(b"UU", "lib")
    };
    let (mut app, _) = app_with(vec![conflict]);
    let with_submodule = app_with_worktrees();
    app.worktrees.items = with_submodule.worktrees.items;
    app.submodules.items = with_submodule.submodules.items;
    assert_eq!(key(&mut app, "<space>"), []);
    assert_eq!(
        menu_labels(&app),
        [
            (Some('k'), "Use the commit checked out".into()),
            (Some('m'), "Open external merge tool".into()),
        ]
    );
    assert_eq!(
        key(&mut app, "k"),
        [Effect::Core(Command::Change(Change::ResolveConflict {
            path: "lib".into(),
            resolution: Resolution::Keep
        }))]
    );
}

#[test]
fn keeps_or_deletes_a_file_one_side_deleted() {
    let keep = (Some('k'), "Keep file".to_owned());
    let delete = (Some('d'), "Delete file".to_owned());
    for (status, labels) in [
        (b"UD", vec![delete.clone(), keep.clone()]),
        (b"AU", vec![keep, delete.clone()]),
        (b"DD", vec![delete]),
    ] {
        for open in ["<space>", "<enter>", "M"] {
            let (mut app, _) = app_with(vec![file(status, "a")]);
            assert_eq!(key(&mut app, open), []);
            assert_eq!(menu_labels(&app), labels);
            assert_eq!(
                key(&mut app, "d"),
                [Effect::Core(Command::Change(Change::ResolveConflict {
                    path: "a".into(),
                    resolution: Resolution::Delete
                }))]
            );
        }
    }
}

#[test]
fn discards_no_unstaged_changes_of_a_conflict() {
    for status in [b"AA", b"AU", b"DD", b"DU"] {
        let (mut app, _) = app_with(vec![file(b"MM", "a"), file(status, "conflict")]);
        // All of them, rather than the conflict alone.
        app.files.show_only(None);
        app.files_list.selected = 0;
        key(&mut app, "d");
        assert_eq!(key(&mut app, "u"), []);
        assert_eq!(
            app.notice.as_deref(),
            Some("Files with merge conflicts have no staged version to go back to.")
        );
    }
}

#[test]
fn shows_the_new_file_where_one_is_staged_as_deleted() {
    let (mut app, _) = app_with(vec![file(b"D ", "x"), file(b"??", "x")]);
    let effects = key(&mut app, "j");
    let sides: Vec<&Source> = effects
        .iter()
        .filter_map(|effect| match effect {
            Effect::Render { request, .. } => Some(&request.source),
            _ => None,
        })
        .collect();
    assert_eq!(
        sides,
        [
            &Source::Side(DiffSide::Untracked),
            &Source::Side(DiffSide::Staged)
        ]
    );
}

#[test]
fn asks_before_discarding_what_would_be_lost_for_good() {
    let (mut app, _) = app_with(vec![file(b"??", "nested")]);
    key(&mut app, "d");
    let effects = key(&mut app, "x");
    let [Effect::Core(Command::Change(Change::Discard { op, accepted }))] = &effects[..] else {
        panic!("{effects:?}");
    };
    assert_eq!(accepted, &[]);
    let losses = vec![
        DiscardLoss::History("nested".into()),
        DiscardLoss::Changes("in/tree".into()),
        DiscardLoss::Commits("in/tree".into()),
        DiscardLoss::Submodules("in/tree".into()),
        DiscardLoss::Ignored((0..12).map(|index| format!("in/tree/{index}")).collect()),
    ];
    let would_lose = || {
        Message::Core(Event::Discarded {
            op: op.clone(),
            result: Ok(losses.clone()),
        })
    };
    assert_eq!(app.update(would_lose()), [Effect::GiveTimeToRead(1)]);
    let Some(Popup::Confirm { title, prompt, .. }) = app.popups.shown() else {
        panic!("{:?}", app.popups.shown());
    };
    assert_eq!(title, "Discard changes");
    assert_eq!(
        prompt,
        "Discarding this also discards the following. Are you sure?\n\n\
         - 'nested': the repository with all of its history\n\
         - 'in/tree': uncommitted changes\n\
         - 'in/tree': commits that are on no branch\n\
         - 'in/tree': the history of its submodules\n\
         - ignored: in/tree/0, in/tree/1, in/tree/2, in/tree/3, in/tree/4, in/tree/5, \
         in/tree/6, in/tree/7, in/tree/8, in/tree/9, and 2 more"
    );
    assert_eq!(key(&mut app, "<esc>"), []);
    assert_eq!(app.popups.shown(), None);

    app.update(would_lose());
    app.update(Message::PopupRead(1));
    assert_eq!(key_at_once(&mut app, "<enter>"), [], "meant for the panel");
    assert!(app.popups.shown().is_some());
    app.update(Message::PopupRead(2));
    assert_eq!(
        key(&mut app, "<enter>"),
        [Effect::Core(Command::Change(Change::Discard {
            op: op.clone(),
            accepted: losses.clone(),
        }))]
    );
    assert!(
        !app.command_log
            .entries
            .iter()
            .any(|entry| matches!(entry, crate::command_log::Entry::Action(_))),
        "only once it starts discarding"
    );
}

fn reset_to(to: &str, mode: ResetMode) -> Effect {
    let to = to.to_owned();
    discard(DiscardOp::Reset(Reset::To {
        to,
        mode,
        head: None,
    }))
}

#[test]
fn offers_to_reset_to_the_selected_commit_branch_or_tag() {
    let mut branches = app_with_branches();
    key(&mut branches, "j");
    let mut remote_branches = app_with_branches();
    key(&mut remote_branches, "]");
    key(&mut remote_branches, "<enter>");
    let mut tags = app_with_reflog_and_tags();
    key(&mut tags, "3");
    key(&mut tags, "[");
    key(&mut tags, "[");
    let mut reflog = app_with_reflog_and_tags();
    key(&mut reflog, "4");
    key(&mut reflog, "]");
    let mut commits = commits_panel(3);
    key(&mut commits, "j");
    for (mut app, title, to) in [
        (branches, "Reset 'main' to feature", "refs/heads/feature"),
        (
            remote_branches,
            "Reset 'main' to origin/topic",
            "refs/remotes/origin/topic",
        ),
        (tags, "Reset 'main' to v1", "refs/tags/v1"),
        (reflog, "Reset 'main' to r0", "r0"),
        (commits, "Reset 'main' to c1", "c1"),
        (
            app_on_branch(tracking(0, 1), false),
            "Reset 'topic' to fork/topic",
            "refs/remotes/fork/topic",
        ),
    ] {
        assert_eq!(key(&mut app, "g"), []);
        let Some(Popup::Menu(menu)) = app.popups.shown() else {
            panic!("no menu for {to}");
        };
        assert_eq!(menu.title, title);
        assert_eq!(
            menu_labels(&app),
            [
                (Some('m'), "Mixed reset".into()),
                (Some('s'), "Soft reset".into()),
                (Some('h'), "Hard reset".into()),
            ]
        );
        assert_eq!(key(&mut app, "h"), [reset_to(to, ResetMode::Hard)]);
        assert_eq!(shown_status(&app).as_deref(), Some("Resetting"));
    }
}

#[test]
fn resets_to_no_upstream_that_isnt_there() {
    let gone = poorgit_git::Upstream {
        reference: "refs/remotes/fork/topic".into(),
        remote: "fork".into(),
        branch: "topic".into(),
        status: UpstreamStatus::Gone,
        push_replaces: None,
    };
    for upstream in [None, Some(gone)] {
        let mut app = app_on_branch(upstream, false);
        assert_eq!(key(&mut app, "g"), []);
        assert_eq!(app.popups.shown(), None);
        assert!(app.notice.is_some_and(|notice| notice.contains("upstream")));
    }
}

#[test]
fn selects_the_commit_reset_to_once_reset() {
    let mut app = commits_panel(3);
    key(&mut app, "j");
    key(&mut app, "g");
    let [Effect::Core(Command::Change(Change::Discard { op, .. }))] = &key(&mut app, "m")[..]
    else {
        panic!("no reset");
    };
    app.update(Message::Core(Event::Discarded {
        op: op.clone(),
        result: Ok(Vec::new()),
    }));
    assert_eq!(app.commits.listed.list.selected, 0);
    assert_eq!(shown_status(&app), None);
}

#[test]
fn asks_before_discarding_changes_to_the_whole_working_tree() {
    let (mut app, _) = app_with(vec![file(b" M", "file")]);
    key(&mut app, "D");
    assert_eq!(
        menu_labels(&app),
        [
            (Some('x'), "Nuke working tree".into()),
            (Some('u'), "Discard unstaged changes".into()),
            (Some('c'), "Discard untracked files".into()),
            (Some('S'), "Discard staged changes".into()),
            (Some('s'), "Soft reset".into()),
            (Some('m'), "Mixed reset".into()),
            (Some('h'), "Hard reset".into()),
        ]
    );
    let op = DiscardOp::Reset(Reset::Everything);
    assert_eq!(key(&mut app, "x"), [discard(op.clone())]);
    app.update(Message::Core(Event::Discarded {
        op,
        result: Ok(vec![
            DiscardLoss::Operation(Operation::Merge),
            DiscardLoss::Uncommitted(vec!["file".into()]),
            DiscardLoss::Untracked(vec!["new".into(), "other".into()]),
        ]),
    }));
    let Some(Popup::Confirm { title, prompt, .. }) = app.popups.shown() else {
        panic!("no question");
    };
    assert_eq!(title, "Nuke working tree");
    assert_eq!(
        prompt,
        "This discards the following for good. Are you sure?\n\n\
         - the merge, which ends\n\
         - uncommitted changes: file\n\
         - untracked: new, other"
    );
}

#[test]
fn asks_what_discarding_loses_once_what_was_opened_since_is_closed() {
    let (mut app, _) = app_with(vec![file(b"??", "nested"), file(b"M ", "staged")]);
    key(&mut app, "j");
    key(&mut app, "d");
    let effects = key(&mut app, "x");
    let [Effect::Core(Command::Change(Change::Discard { op, .. }))] = &effects[..] else {
        panic!("{effects:?}");
    };
    key(&mut app, "c");
    let popup = app.popups.shown().cloned();
    assert!(matches!(popup, Some(Popup::CommitMessage(_))), "{popup:?}");
    let would_lose = |app: &mut App| {
        let result = Ok(vec![DiscardLoss::History("nested".into())]);
        app.update(Message::Core(Event::Discarded {
            op: op.clone(),
            result,
        }))
    };
    assert_eq!(would_lose(&mut app), []);
    assert_eq!(app.popups.shown(), popup.as_ref());
    assert_eq!(key(&mut app, "<esc>"), [Effect::GiveTimeToRead(1)]);
    assert_eq!(confirm_title(&app), Some("Discard changes"));

    would_lose(&mut app);
    app.popups.show(popup.expect("the commit message popup"));
    would_lose(&mut app);
    app.head = Some(Head::Branch("other".into()));
    assert_eq!(key(&mut app, "<esc>"), []);
    assert_eq!(
        app.popups.shown(),
        None,
        "what it was about is no longer there"
    );
    assert!(app.notice.is_some());
}

#[test]
fn refreshes_the_files_behind_another_tab() {
    let (mut app, _) = app_with(vec![file(b" M", "a")]);
    key(&mut app, "]");
    app.update(Message::Core(Event::Refreshed(Ok(Box::new(
        empty_snapshot(vec![file(b"??", "b")]),
    )))));
    key(&mut app, "[");
    assert_eq!(
        app.selected_node().map(|node| node.path().to_string()),
        Some("b".into())
    );
}

fn selected_paths(app: &App) -> Vec<String> {
    let rows = app.files.rows();
    rows[app.files_list.selected_range()]
        .iter()
        .map(|row| row.node.path().to_string())
        .collect()
}

#[test]
fn discards_a_range_of_files_each_once() {
    let files = || {
        vec![
            file(b"M ", "dir/a"),
            file(b"??", "dir/sub/b"),
            file(b"UU", "other/c"),
            file(b" M", "other/d"),
            file(b"??", "z"),
        ]
    };
    let (mut app, _) = app_with(files());
    // The conflict shows alone until it's resolved.
    app.files.show_only(None);
    key(&mut app, "j");
    key(&mut app, "v");
    for _ in 0..5 {
        key(&mut app, "j");
    }
    assert_eq!(
        selected_paths(&app),
        ["dir", "dir/a", "dir/sub", "dir/sub/b", "other", "other/c"]
    );
    key(&mut app, "d");
    let op = DiscardOp::Files {
        discards: Discards::All,
        files: files()[..4].to_vec(),
        directories: vec!["dir".into(), "other".into()],
    };
    assert_eq!(key(&mut app, "x"), [discard(op.clone())]);

    let would_lose = Ok(vec![DiscardLoss::Changes("dir/sub/b".into())]);
    app.update(Message::Core(Event::Discarded {
        op: op.clone(),
        result: would_lose,
    }));
    key(&mut app, "<esc>");
    assert!(app.files_list.selects_several(), "answering no keeps it");
    let discarded = |op: &DiscardOp| {
        Message::Core(Event::Discarded {
            op: op.clone(),
            result: Ok(Vec::new()),
        })
    };
    app.update(discarded(&DiscardOp::Worktree("/code/linked".into())));
    key(&mut app, "j");
    key(&mut app, "j");
    app.update(discarded(&op));
    assert!(app.files_list.selects_several(), "another range");
    key(&mut app, "k");
    app.update(discarded(&op));
    assert_eq!(selected_paths(&app), ["dir"]);
}

#[test]
fn keeps_a_range_of_files_only_while_it_selects_the_same_ones() {
    let files =
        |names: &[&str]| -> Vec<File> { names.iter().map(|name| file(b" M", name)).collect() };
    let range = |app: &mut App| {
        let names = ["b", "d", "f"];
        app.update(Message::Core(Event::Refreshed(Ok(Box::new(
            empty_snapshot(files(&names)),
        )))));
        app.files_list = ListState::default();
        key(app, "j");
        key(app, "<s-down>");
        assert_eq!(selected_paths(app), ["b", "d"]);
    };
    let (mut app, _) = app_with(Vec::new());
    for (after, selected) in [
        (&["a", "b", "d", "f"][..], &["b", "d"][..]),
        (&["b", "c", "d", "f"], &["d"]),
        (&["d", "f"], &["d"]),
        (&["b", "f"], &["f"]),
    ] {
        range(&mut app);
        app.update(Message::Core(Event::Refreshed(Ok(Box::new(
            empty_snapshot(files(after)),
        )))));
        assert_eq!(selected_paths(&app), selected, "{after:?}");
    }
    range(&mut app);
    key(&mut app, "-");
    assert!(!app.files_list.selects_several(), "collapsed");
}

#[test]
fn refuses_a_range_of_files_for_what_acts_on_one() {
    let (mut app, _) = app_with(vec![file(b" M", "a"), file(b" M", "b")]);
    key(&mut app, "j");
    key(&mut app, "<s-down>");
    for one in ["<enter>", "M"] {
        assert_eq!(key(&mut app, one), []);
        assert_eq!(
            app.notice.as_deref(),
            Some("Action does not support range selection, please select a single item"),
            "{one}"
        );
    }
    key(&mut app, "<esc>");
    assert_eq!(selected_paths(&app), ["b"]);
}

#[test]
fn shows_only_the_conflicted_files_while_there_are_some() {
    let mut app = App::new("repo".into(), Config::default(), Background::Dark);
    let shown = |app: &App| -> Vec<String> {
        app.files
            .rows()
            .iter()
            .map(|row| row.node.path().to_string())
            .collect()
    };
    refresh_during(&mut app, vec![file(b"M ", "b")], None);
    assert_eq!(shown(&app), ["b"]);
    refresh_during(
        &mut app,
        vec![file(b"UU", "a"), file(b"M ", "b")],
        Some(Operation::Merge),
    );
    assert_eq!(shown(&app), ["a"]);
    refresh_during(
        &mut app,
        vec![file(b"M ", "a"), file(b"M ", "b"), file(b"AA", "c")],
        Some(Operation::Merge),
    );
    assert_eq!(shown(&app), [".", "a", "c"], "a, resolved, stays to check");
    refresh_during(
        &mut app,
        vec![file(b"M ", "a"), file(b"M ", "b"), file(b"M ", "c")],
        Some(Operation::Merge),
    );
    assert_eq!(shown(&app), [".", "a", "b", "c"]);
}

#[test]
fn finds_conflicts_by_the_files_marker_size() {
    let (mut app, _) = app_with(vec![File {
        conflict_marker_size: 10,
        ..file(b"UU", "a")
    }]);
    key(&mut app, "j");
    app.update(Message::Core(Event::ConflictsLoaded {
        path: "a".into(),
        result: Ok("<<<<<<<<<< HEAD\nours\n==========\ntheirs\n>>>>>>>>>> topic\n".into()),
    }));
    assert!((app.merge.as_ref()).is_some_and(|merge| merge.picker.has_conflicts()));
    app.update(Message::Core(Event::ConflictsLoaded {
        path: "a".into(),
        result: Ok(CONFLICTED.into()),
    }));
    assert_eq!(
        app.merge, None,
        "7-character markers aren't this file's, and it shows as resolved"
    );
    assert_eq!(app.unmarked.as_deref(), Some("a"));
}

#[test]
fn shows_a_conflicted_files_conflicts_and_resolves_them_a_hunk_at_a_time() {
    let mut app = merging_app();
    assert_eq!(app.pane_title(PaneId::Main), "Merge conflicts");
    assert!(!app.shows(PaneId::Secondary));
    key(&mut app, "<enter>");
    assert!(app.main_focused, "enter goes into the conflicts");
    key(&mut app, "<down>");
    let pick = app.merge.as_ref().map(|merge| merge.picker.pick());
    assert_eq!(pick, Some(Pick::Bottom));
    let effects = key(&mut app, "<space>");
    assert_eq!(
        effects[0],
        Effect::Core(Command::Change(Change::WriteFile {
            path: "a".into(),
            content: "a\ntheirs\nb\n".into()
        }))
    );
    assert!(
        !app.main_focused,
        "the last conflict resolved goes back to the files"
    );
}

#[test]
fn scrolls_conflicts_sideways_until_they_are_left() {
    let mut app = merging_app();
    let left = |app: &App| app.merge.as_ref().map(|merge| merge.left);
    key(&mut app, "0");
    key(&mut app, "L");
    assert!(left(&app) > Some(0));
    key(&mut app, "<down>");
    assert!(left(&app) > Some(0), "selecting a hunk keeps it");
    key(&mut app, "<esc>");
    assert_eq!(left(&app), Some(0));
}

#[test]
fn picks_both_hunks_and_undoes_a_pick() {
    let mut app = merging_app();
    key(&mut app, "0");
    let effects = key(&mut app, "b");
    assert_eq!(
        effects.first(),
        Some(&Effect::Core(Command::Change(Change::WriteFile {
            path: "a".into(),
            content: "a\nours\ntheirs\nb\n".into()
        })))
    );
    key(&mut app, "0");
    assert_eq!(
        key(&mut app, "z"),
        [Effect::Core(Command::Change(Change::WriteFile {
            path: "a".into(),
            content: CONFLICTED.into()
        }))]
    );
    assert_eq!(
        key(&mut app, "e"),
        [Effect::Edit {
            paths: vec!["a".into()],
            line: Some(2),
            diff: None,
        }]
    );
}

#[test]
fn resolves_the_conflicts_shown_while_the_status_panel_is_focused() {
    let mut app = merging_app();
    key(&mut app, "]");
    key(&mut app, "1");
    assert!(app.shown_merge().is_some());
    key(&mut app, "0");
    let effects = key(&mut app, "b");
    assert_eq!(
        effects.first(),
        Some(&Effect::Core(Command::Change(Change::WriteFile {
            path: "a".into(),
            content: "a\nours\ntheirs\nb\n".into()
        })))
    );
}

#[test]
fn shows_the_diff_of_a_conflicted_file_without_markers() {
    let (mut app, _) = app_with(vec![file(b"UU", "a"), file(b"M ", "b")]);
    key(&mut app, "j");
    let effects = app.update(Message::Core(Event::ConflictsLoaded {
        path: "a".into(),
        result: Ok("resolved\n".into()),
    }));
    assert_eq!(renders(&effects), [diff_request("a", DiffSide::Unstaged)]);
    assert_eq!(app.merge, None);
}

#[test]
fn resolves_a_whole_file_from_the_menu() {
    let mut app = merging_app();
    key(&mut app, "M");
    assert_eq!(
        menu_labels(&app),
        [
            (Some('c'), "Use current changes".into()),
            (Some('i'), "Use incoming changes".into()),
            (Some('b'), "Use both".into()),
            (Some('m'), "Open external merge tool".into())
        ]
    );
    assert_eq!(
        key(&mut app, "i"),
        [Effect::Core(Command::Change(Change::MergeFile {
            path: "a".into(),
            strategy: MergeStrategy::Theirs
        }))]
    );
    // `a` resolved stays shown while `c` has conflicts.
    refresh_during(
        &mut app,
        vec![file(b"M ", "a"), file(b"UU", "c")],
        Some(Operation::Merge),
    );
    assert_eq!(
        app.selected_node()
            .map(|node| node.path().to_string())
            .as_deref(),
        Some("a")
    );
    assert_eq!(key(&mut app, "M"), []);
    assert_eq!(
        app.notice.as_deref(),
        Some("The selected file has no merge conflicts")
    );
}

#[test]
fn discards_what_git_wont_abort_over_once_confirmed() {
    let mut app = App::new("repo".into(), Config::default(), Background::Dark);
    let files = || vec![file(b"UU", "a"), file(b"MM", "b"), file(b"M ", "c")];
    refresh_during(&mut app, files(), Some(Operation::Merge));
    key(&mut app, "m");
    assert_eq!(key(&mut app, "a"), []);
    assert_eq!(confirm_title(&app), Some("Abort the merge"));
    assert!(matches!(
        app.popups.shown(),
        Some(Popup::Confirm { prompt, .. }) if prompt.ends_with("Are you sure?\n\n- b")
    ));
    assert_eq!(
        key(&mut app, "<enter>"),
        rebase_effect(RebaseOp::DiscardAndAbort {
            operation: Operation::Merge,
            files: vec![file(b"MM", "b")],
        })
    );
    refresh_during(&mut app, files(), Some(Operation::Rebase));
    key(&mut app, "m");
    assert_eq!(
        key(&mut app, "a"),
        rebase_effect(RebaseOp::Step(Operation::Rebase, OperationStep::Abort)),
        "a rebase's abort discards them itself"
    );
}

/// The rows of the screen.
fn screen(app: &App) -> Vec<String> {
    let backend = ratatui::backend::TestBackend::new(app.width, app.height);
    let mut terminal = ratatui::Terminal::new(backend).unwrap_or_else(|error| panic!("{error}"));
    terminal
        .draw(|frame| view::draw(frame, app))
        .unwrap_or_else(|error| panic!("{error}"));
    let buffer = terminal.backend().buffer();
    buffer
        .content
        .chunks(app.width.into())
        .map(|row| row.iter().map(ratatui::buffer::Cell::symbol).collect())
        .collect()
}

#[test]
fn scrolls_through_every_file_an_abort_discards() {
    let mut app = empty_app();
    let files: Vec<File> = (0..60)
        .map(|index| file(b"MM", &format!("file-{index:02}")))
        .collect();
    refresh_during(&mut app, files, Some(Operation::Merge));
    key(&mut app, "m");
    key(&mut app, "a");
    let lists = |app: &App, name: &str| {
        let item = format!("- {name}");
        screen(app).iter().any(|row| row.contains(&item))
    };
    assert!(lists(&app, "file-00"));
    assert!(!lists(&app, "file-59"));
    assert!(
        screen(&app).iter().any(|row| row.contains('▐')),
        "shows that there is more"
    );
    key(&mut app, ">");
    assert!(lists(&app, "file-59"));
    for up in ["k", ",", "<"] {
        key(&mut app, up);
    }
    assert!(lists(&app, "file-00"));
    assert_eq!(confirm_title(&app), Some("Abort the merge"));
    assert_ne!(key(&mut app, "<enter>"), []);
}

/// The files at `paths` found to have unstaged changes on the way to continuing a merge.
fn unstaged_found(paths: &[&str]) -> Message {
    Message::Core(Event::UnstagedFound {
        operation: Operation::Merge,
        result: Ok(paths.iter().map(|&path| path.into()).collect()),
    })
}

#[test]
fn names_the_files_to_stage_before_continuing() {
    let mut app = merging_app();
    refresh_during(&mut app, vec![file(b"MM", "a")], Some(Operation::Merge));
    app.update(unstaged_found(&["a", "b"]));
    assert!(matches!(
        app.popups.shown(),
        Some(Popup::Confirm { prompt, .. }) if prompt.ends_with("continue?\n\n- a\n- b")
    ));
}

#[test]
fn asks_to_stage_once_what_was_opened_while_finding_the_files_is_closed() {
    let mut app = merging_app();
    refresh_during(&mut app, vec![file(b"MM", "a")], Some(Operation::Merge));
    key(&mut app, "c");
    type_text(&mut app, "fix");
    assert_eq!(app.update(unstaged_found(&["a"])), []);
    assert_eq!(
        commit_popup(&app).map(|popup| popup.summary.text()),
        Some("fix")
    );
    key(&mut app, "<esc>");
    assert_eq!(confirm_title(&app), Some("Continue"));
}

#[test]
fn continues_nothing_that_has_moved_on_while_finding_the_files_to_stage() {
    for (files, operation) in [
        (vec![file(b"UU", "a")], Some(Operation::Merge)),
        (vec![file(b"MM", "a")], Some(Operation::Rebase)),
        (vec![], None),
    ] {
        for unstaged in [&[][..], &["a"]] {
            let mut app = merging_app();
            refresh_during(&mut app, files.clone(), operation);
            assert_eq!(app.update(unstaged_found(unstaged)), []);
            assert_eq!(app.popups.shown(), None, "{files:?} {operation:?}");
        }
    }
}

#[test]
fn offers_to_continue_once_the_conflicts_it_stopped_for_are_resolved() {
    let mut app = merging_app();
    refresh_during(&mut app, vec![file(b"M ", "a")], Some(Operation::Rebase));
    app.update(Message::Core(Event::ConflictsResolved(Operation::Rebase)));
    assert!(matches!(
        app.popups.shown(),
        Some(Popup::Confirm { prompt, .. })
            if prompt == "All merge conflicts resolved. Continue the rebase?"
    ));
    assert_eq!(
        key(&mut app, "<enter>"),
        [Effect::Core(Command::FindUnstaged(Operation::Rebase))]
    );
    let found = |files: &[&str]| {
        Message::Core(Event::UnstagedFound {
            operation: Operation::Rebase,
            result: Ok(files.iter().map(|&file| file.into()).collect()),
        })
    };
    assert_eq!(
        app.update(found(&[])),
        rebase_effect(RebaseOp::Step(Operation::Rebase, OperationStep::Continue))
    );
    app.update(found(&["a"]));
    assert_eq!(
        key(&mut app, "<enter>"),
        rebase_effect(RebaseOp::StageAndContinue {
            operation: Operation::Rebase,
            stage: vec!["a".into()],
        })
    );
}

#[test]
fn stops_offering_to_continue_what_has_moved_on() {
    let merge = Some(Operation::Merge);
    for (files, operation, offers) in [
        (vec![file(b"MM", "a")], merge, true),
        (vec![file(b"UU", "a")], merge, false),
        (vec![file(b"MM", "a")], Some(Operation::Rebase), false),
        (vec![], None, false),
    ] {
        for modified in [false, true] {
            let mut app = merging_app();
            refresh_during(&mut app, vec![file(b"M ", "a")], merge);
            app.update(Message::Core(Event::ConflictsResolved(Operation::Merge)));
            if modified {
                key(&mut app, "<enter>");
                app.update(unstaged_found(&["a"]));
            }
            assert_eq!(confirm_title(&app), Some("Continue"));
            refresh_during(&mut app, files.clone(), operation);
            assert_eq!(
                app.popups.shown().is_some(),
                offers,
                "{files:?} {operation:?}"
            );
        }
    }
}

#[test]
fn stops_warning_of_an_aborted_merge_once_its_rebase_has_moved_on() {
    let rebase = Some(Operation::Rebase);
    for (before, after, operation, warns) in [
        (b"M ", b"M ", rebase, true),
        (b"UU", b"UU", rebase, true),
        (b"M ", b"UU", rebase, false),
        (b"M ", b"M ", None, false),
    ] {
        let mut app = merging_app();
        refresh_during(&mut app, vec![file(before, "a")], rebase);
        app.aborted_merge = Some("Merge branch 'topic'".into());
        key(&mut app, "m");
        key(&mut app, "c");
        assert_eq!(confirm_title(&app), Some("Continue"));
        refresh_during(&mut app, vec![file(after, "a")], operation);
        assert_eq!(
            app.popups.shown().is_some(),
            warns,
            "{after:?} {operation:?}"
        );
    }
}

const FILE1_DIFF: &str = "\
diff --git a/file1 b/file1
index 1111111..2222222 100644
--- a/file1
+++ b/file1
@@ -1,3 +1,3 @@
 one
-two
+TWO
 three
";

/// The commits panel showing the files of `c1`, `file1` and `file2`, the first selected.
fn commit_files_app() -> App {
    let mut app = commits_panel(3);
    key(&mut app, "j");
    key(&mut app, "<enter>");
    files_read(
        &mut app,
        "c1",
        Ok(changes(
            "c2",
            vec![file(b"M ", "file1"), file(b"M ", "file2")],
        )),
    );
    key(&mut app, "j");
    app
}

fn patch_status(app: &App, path: &str) -> FileInPatch {
    app.patch
        .as_ref()
        .map_or(FileInPatch::None, |patch| patch.file_status(path))
}

/// Refreshes `app` to find `commits`, the last the root, the first of each of `amended` having
/// been amended to the second.
fn refresh_commits(app: &mut App, commits: &[&str], amended: &[(&str, &str)]) -> Vec<Effect> {
    let commits: Vec<GitCommit> = commits.iter().map(|hash| git_commit(hash, &[])).collect();
    let entry = |(from, to): &(&str, &str)| ReflogEntry {
        hash: (*to).into(),
        timestamp: 0,
        message: "commit (amend): subject".into(),
        amends: Some((*from).into()),
    };
    app.update(Message::Core(Event::Refreshed(Ok(Box::new(Snapshot {
        commits: commits.into(),
        commit_limit: None,
        reflog: amended.iter().map(entry).collect(),
        ..empty_snapshot(Vec::new())
    })))))
}

#[test]
fn shows_the_files_of_a_commit_as_it_is_once_rewritten() {
    let mut app = commit_files_app();
    let amended = [("c1", "new1")];
    let effects = refresh_commits(&mut app, &["new0", "moved", "new1", "c2"], &amended);
    let reload = Effect::Core(Command::LoadCommitFiles {
        id: 2,
        hash: "new1".into(),
    });
    assert!(effects.contains(&reload), "{effects:?}");
    let files = || Ok(changes("c2", vec![file(b"M ", "file2")]));
    files_read(&mut app, "new1", files());
    let shown = |app: &App| {
        app.commit_files
            .as_ref()
            .map(|shown| (shown.hash.clone(), shown.files.files().len()))
    };
    assert_eq!(shown(&app), Some(("new1".into(), 1)));
    assert_eq!(app.list(Panel::Commits).map(|list| list.selected), Some(0));

    refresh_commits(&mut app, &["unrelated"], &amended);
    assert_eq!(shown(&app), Some(("new1".into(), 1)), "dropped");
    refresh_commits(&mut app, &["newer1"], &[("new1", "newer1")]);
    key(&mut app, "<esc>");
    files_read(&mut app, "newer1", files());
    assert_eq!(shown(&app), None, "closed meanwhile");
}

#[test]
fn takes_no_other_commit_for_the_one_whose_files_are_shown() {
    let refused = |app: &mut App, effects: &[Effect]| {
        let loads =
            |effect: &Effect| matches!(effect, Effect::Core(Command::LoadCommitFiles { .. }));
        assert!(!effects.iter().any(loads), "{effects:?}");
        assert_eq!(key(app, "d"), []);
        assert_eq!(app.popups.shown(), None);
    };
    let mut app = commit_files_app();
    let alike = GitCommit {
        hash: "other".into(),
        ..git_commit("c1", &[])
    };
    let effects = app.update(Message::Core(Event::Refreshed(Ok(Box::new(Snapshot {
        commits: vec![alike].into(),
        commit_limit: None,
        ..empty_snapshot(Vec::new())
    })))));
    refused(&mut app, &effects);

    let mut app = commit_files_app();
    if let Some(shown) = &mut app.commit_files {
        shown.branch = Some("another".into());
    }
    let effects = refresh_commits(&mut app, &["new1"], &[("c1", "new1")]);
    refused(&mut app, &effects);

    let mut app = commit_files_app();
    let both = [("c1", "new1"), ("c1", "newer1")];
    let effects = refresh_commits(&mut app, &["new1", "newer1"], &both);
    refused(&mut app, &effects);
}

#[test]
fn follows_a_commit_rewritten_again_before_its_files_are_read() {
    let mut app = commit_files_app();
    let amended = [("new1", "newer1"), ("c1", "new1")];
    let become_ = |app: &mut App, hash: &str| refresh_commits(app, &[hash], &amended);
    let reloads = |id, hash: &str| {
        let hash = hash.into();
        Effect::Core(Command::LoadCommitFiles { id, hash })
    };
    assert!(become_(&mut app, "new1").contains(&reloads(2, "new1")));
    assert!(become_(&mut app, "newer1").contains(&reloads(3, "newer1")));
    let mut read = |id, hash: &str, result| {
        let hash = hash.into();
        app.update(Message::Core(Event::CommitFilesLoaded { id, hash, result }));
        app.commit_files.as_ref().map(|shown| shown.hash.clone())
    };
    let files = || Ok(changes("c2", vec![file(b"M ", "file1")]));
    assert_eq!(read(2, "new1", files()), Some("c1".into()), "out of date");
    assert_eq!(read(3, "newer1", Err("failed".into())), Some("c1".into()));
    assert!(become_(&mut app, "newer1").contains(&reloads(4, "newer1")));
    files_read(&mut app, "newer1", files());
    assert!(
        become_(&mut app, "c1").contains(&reloads(5, "c1")),
        "undone"
    );
}

#[test]
fn keeps_the_patch_of_a_rewritten_commit_only_if_it_still_is_of_its_changes() {
    for (version, commit) in [("as it was", Some("new1")), ("changed", None)] {
        let mut app = commit_files_app();
        key(&mut app, "<space>");
        refresh_commits(&mut app, &["new1"], &[("c1", "new1")]);
        let mut rewritten = changes("c2", vec![file(b"M ", "file1")]);
        rewritten.versions.insert("file1".into(), version.into());
        files_read(&mut app, "new1", Ok(rewritten));
        let patch = app.patch.as_ref().map(|patch| patch.commit.as_str());
        assert_eq!(patch, commit, "{version}");
        assert_eq!(app.notice.is_some(), commit.is_none());
    }
}

#[test]
fn puts_a_commits_files_in_the_patch_and_takes_them_out() {
    let mut app = commit_files_app();
    key(&mut app, "<space>");
    assert_eq!(patch_status(&app, "file1"), FileInPatch::Whole);
    assert_eq!(
        app.patch.as_ref().map(|patch| patch.commit.as_str()),
        Some("c1")
    );
    key(&mut app, "a");
    assert_eq!(
        patch_status(&app, "file2"),
        FileInPatch::Whole,
        "all of them"
    );
    key(&mut app, "a");
    assert_eq!(app.patch, None, "and out again once all are in");
}

#[test]
fn puts_a_range_of_a_commits_files_in_the_patch() {
    let mut app = commit_files_app();
    key(&mut app, "v");
    key(&mut app, "j");
    key(&mut app, "<space>");
    assert_eq!(patch_status(&app, "file1"), FileInPatch::Whole);
    assert_eq!(patch_status(&app, "file2"), FileInPatch::Whole);
    key(&mut app, "<esc>");
    assert_eq!(
        app.view(Panel::Commits),
        View::CommitFiles,
        "ends the range"
    );
    key(&mut app, "<esc>");
    assert_eq!(app.view(Panel::Commits), View::Commits);
}

#[test]
fn checks_a_file_out_of_its_commit_asking_before_it_overwrites_others() {
    let mut app = commit_files_app();
    let op = |path: &str| DiscardOp::Checkout {
        hash: "c1".into(),
        path: path.into(),
    };
    assert_eq!(key(&mut app, "c"), [discard(op("file1"))]);
    let losses = vec![DiscardLoss::Overwritten(vec!["file1".into()])];
    let effects = app.update(Message::Core(Event::Discarded {
        op: op("file1"),
        result: Ok(losses.clone()),
    }));
    let Some(Popup::Confirm { title, prompt, .. }) = app.popups.shown() else {
        panic!("{:?}", app.popups.shown());
    };
    assert_eq!(title, "Checkout file");
    assert_eq!(
        prompt,
        "Checking this out also discards the following. Are you sure?\n\n\
         - overwritten, with no copy in git: file1"
    );
    assert_eq!(effects, [Effect::GiveTimeToRead(1)]);
    app.update(Message::PopupRead(1));
    assert_eq!(
        key(&mut app, "<enter>"),
        [Effect::Core(Command::Change(Change::Discard {
            op: op("file1"),
            accepted: losses,
        }))]
    );
    key(&mut app, "v");
    key(&mut app, "k");
    assert_eq!(key(&mut app, "c"), [], "one at a time");
    key(&mut app, "<esc>");
    assert_eq!(key(&mut app, "c"), [discard(op("."))], "all of the commit");
}

fn discard_from_c1(paths: &[&str]) -> RebaseOp {
    RebaseOp::DiscardFromCommit {
        hash: "c1".into(),
        paths: paths.iter().map(|&path| path.into()).collect(),
    }
}

#[test]
fn discards_a_commits_changes_to_the_selected_files() {
    let mut app = commit_files_app();
    key(&mut app, "<space>");
    key(&mut app, "d");
    let Some(Popup::Confirm { title, prompt, .. }) = app.popups.shown() else {
        panic!("{:?}", app.popups.shown());
    };
    assert_eq!(title, "Discard file changes");
    assert!(prompt.ends_with("\n\nNote: This will reset the active custom patch!"));
    let op = discard_from_c1(&["file1"]);
    assert_eq!(key(&mut app, "<enter>"), rebase_effect(op.clone()));
    app.update(Message::Core(Event::Rebased {
        op: op.clone(),
        result: Err(RebaseFailure::Failed("no".into())),
    }));
    assert!(app.patch.is_some(), "nothing was discarded");
    key(&mut app, "<esc>");
    app.update(Message::Core(Event::Rebased { op, result: Ok(()) }));
    assert_eq!(app.patch, None);

    key(&mut app, "k");
    key(&mut app, "v");
    key(&mut app, "j");
    key(&mut app, "d");
    assert!(
        matches!(app.popups.shown(), Some(Popup::Confirm { prompt, .. }) if !prompt.contains("Note"))
    );
    assert_eq!(
        key(&mut app, "<enter>"),
        rebase_effect(discard_from_c1(&["file1", "file2"])),
        "the directory's, each once"
    );
}

#[test]
fn discards_both_paths_of_a_renamed_file() {
    let mut app = commits_panel(3);
    key(&mut app, "j");
    key(&mut app, "<enter>");
    let renamed = File {
        previous_path: Some("from".into()),
        ..file(b"R ", "to")
    };
    files_read(&mut app, "c1", Ok(changes("c2", vec![renamed])));
    key(&mut app, "d");
    assert_eq!(
        key(&mut app, "<enter>"),
        rebase_effect(discard_from_c1(&["to", "from"]))
    );
}

#[test]
fn asks_before_discarding_from_a_commit_loses_ignored_files() {
    let mut app = commit_files_app();
    key(&mut app, "d");
    key(&mut app, "<enter>");
    let losses = vec![DiscardLoss::Ignored(vec![".env".into()])];
    let effects = app.update(Message::Core(Event::Rebased {
        op: discard_from_c1(&["file1"]),
        result: Err(RebaseFailure::WouldLose(losses.clone())),
    }));
    assert_eq!(effects, [Effect::GiveTimeToRead(1)]);
    assert!(
        matches!(app.popups.shown(), Some(Popup::Confirm { prompt, .. }) if prompt.ends_with("- ignored: .env"))
    );
    assert_eq!(key_at_once(&mut app, "<enter>"), [], "not read yet");
    app.update(Message::PopupRead(1));
    assert_eq!(
        key(&mut app, "<enter>"),
        [Effect::Core(Command::Change(Change::Rebase {
            op: discard_from_c1(&["file1"]),
            accepted: losses.clone(),
            head: None,
        }))]
    );
    app.update(Message::Core(Event::Rebased {
        op: discard_from_c1(&["file1"]),
        result: Err(RebaseFailure::WouldLose(losses)),
    }));
    app.update(Message::PopupRead(2));
    app.commits.listed.items.remove(0);
    assert!(
        matches!(
            &key_with_heads(&mut app, "<enter>")[..],
            [Effect::Core(Command::Change(Change::Rebase { head: Some(head), .. }))]
                if head == "c0"
        ),
        "refused by the session, as the branch has moved since"
    );
}

#[test]
fn discards_only_from_the_branchs_commits() {
    let refused = |app: &mut App| {
        assert_eq!(key(app, "d"), []);
        assert_eq!(app.popups.shown(), None);
        assert!(!hint_names(app).contains(&"Discard"));
        app.notice.clone().unwrap_or_default()
    };
    let mut app = commit_files_app();
    app.operation = Some(Operation::Merge);
    assert!(refused(&mut app).contains("merging or rebasing state"));
    let local = "Changes can only be discarded from local commits";
    let mut app = commit_files_app();
    app.commits.listed.items.remove(1);
    assert_eq!(refused(&mut app), local, "no longer on the branch");
    let mut app = app_with_stash();
    key(&mut app, "5");
    key(&mut app, "<enter>");
    files_read(
        &mut app,
        "On main: newest-hash",
        Ok(changes("c0", vec![file(b"M ", "file1")])),
    );
    assert_eq!(refused(&mut app), local);
}

#[test]
fn edits_a_commits_files() {
    let mut app = commit_files_app();
    let edit = |paths: &[&str]| {
        [Effect::Edit {
            paths: paths.iter().map(ToString::to_string).collect(),
            line: None,
            diff: Some(OfDiff {
                worktree: None,
                version: FileVersion::Commit("c1".into()),
            }),
        }]
    };
    assert_eq!(key(&mut app, "e"), edit(&["file1"]));
    key(&mut app, "k");
    assert_eq!(key(&mut app, "e"), []);
    assert_eq!(
        app.notice.as_deref(),
        Some("Cannot edit directories: you can only edit individual files")
    );
    key(&mut app, "v");
    key(&mut app, "j");
    key(&mut app, "j");
    assert_eq!(
        key(&mut app, "e"),
        edit(&["file1", "file2"]),
        "leaving out the directory selected with them"
    );
}

#[test]
fn edits_files_in_the_files_panel() {
    let (mut app, _) = app_with(vec![
        file(b" M", "dir/a"),
        file(b" D", "dir/gone"),
        file(b"??", "z"),
    ]);
    let edit = |paths: &[&str]| {
        [Effect::Edit {
            paths: paths.iter().map(ToString::to_string).collect(),
            line: None,
            diff: None,
        }]
    };
    key(&mut app, "<");
    assert!(!hint_names(&app).contains(&"Edit"), "a directory");
    assert_eq!(key(&mut app, "e"), []);
    assert_eq!(
        app.notice.take().as_deref(),
        Some("Cannot edit directories: you can only edit individual files")
    );
    key(&mut app, "j");
    key(&mut app, "j");
    assert_eq!(
        hint_names(&app),
        ["Stage", "Commit", "Edit", "Stash", "Discard", "Reset"],
        "in lazygit's order"
    );
    assert_eq!(key(&mut app, "e"), edit(&["dir/a"]));
    key(&mut app, "v");
    key(&mut app, ">");
    assert_eq!(key(&mut app, "e"), edit(&["dir/a", "dir/gone", "z"]));
}

#[test]
fn opens_a_file_or_directory() {
    let open = |path: &str, diff| {
        [Effect::OpenFile {
            path: path.into(),
            diff,
        }]
    };
    let (mut app, _) = app_with(vec![file(b" M", "dir/a"), file(b"??", "z")]);
    key(&mut app, "<");
    assert_eq!(key(&mut app, "o"), open(".", None), "the repository");
    key(&mut app, "j");
    assert_eq!(key(&mut app, "o"), open("dir", None));
    key(&mut app, "j");
    assert_eq!(key(&mut app, "o"), open("dir/a", None));
    key(&mut app, "v");
    key(&mut app, "j");
    assert_eq!(key(&mut app, "o"), []);
    assert!(
        app.notice
            .as_deref()
            .is_some_and(|notice| notice.contains("range selection"))
    );

    let mut app = commit_files_app();
    let diff = OfDiff {
        worktree: None,
        version: FileVersion::Commit("c1".into()),
    };
    assert_eq!(key(&mut app, "o"), open("file1", Some(diff)));

    assert_eq!(key(&mut empty_app(), "o"), []);

    let mut app = merging_app();
    key(&mut app, "0");
    assert_eq!(key(&mut app, "o"), open("a", None));
}

#[test]
fn edits_files_where_their_branch_is_checked_out() {
    let mut app = app_with_branches();
    app.worktrees.items = vec![Worktree {
        name: "linked".into(),
        path: "/code/linked".into(),
        branch: Some("feature".into()),
        rebasing_or_bisecting: false,
        head: String::new(),
        main: false,
        current: false,
        missing: false,
    }];
    key(&mut app, "j");
    key(&mut app, "<enter>");
    app.update(Message::Core(Event::BranchCommitsLoaded {
        of: CommitsOf::new("refs/heads/feature"),
        limit: Some(300),
        reload: false,
        result: Ok(vec![git_commit("f1", &[])].into()),
    }));
    key(&mut app, "<enter>");
    files_read(&mut app, "f1", Ok(changes("f0", vec![file(b"M ", "a")])));
    assert_eq!(
        key(&mut app, "e"),
        [Effect::Edit {
            paths: vec!["a".into()],
            line: None,
            diff: Some(OfDiff {
                worktree: Some("/code/linked".into()),
                version: FileVersion::Commit("f1".into()),
            }),
        }]
    );
    app.worktrees.items[0].missing = true;
    assert_eq!(
        key(&mut app, "e"),
        [Effect::Edit {
            paths: vec!["a".into()],
            line: None,
            diff: Some(OfDiff {
                worktree: None,
                version: FileVersion::Commit("f1".into()),
            }),
        }]
    );
}

#[test]
fn edits_the_selected_line_of_a_diff() {
    let mut app = commit_files_app();
    into_commit_file(&mut app, FILE1_DIFF);
    let edit = |line| {
        [Effect::Edit {
            paths: vec!["file1".into()],
            line,
            diff: Some(OfDiff {
                worktree: None,
                version: FileVersion::Commit("c1".into()),
            }),
        }]
    };
    key(&mut app, "a");
    key(&mut app, ">");
    assert_eq!(key(&mut app, "e"), edit(Some(3)), "three");
    key(&mut app, "<");
    assert_eq!(key(&mut app, "e"), edit(None), "the file's header");
    app.main.selection = None;
    assert_eq!(key(&mut app, "e"), []);
}

/// Goes into the selected commit file's diff, rendered as `diff`, and gives its request.
fn into_commit_file(app: &mut App, diff: &str) -> DiffRequest {
    let effects = key(app, "<enter>");
    assert!(app.main_focused, "enter goes into the file's diff");
    let request = app
        .main
        .shown
        .as_ref()
        .map(|shown| shown.diff.request.clone())
        .or_else(|| {
            effects.iter().find_map(|effect| match effect {
                Effect::Render { request, .. } => Some(request.clone()),
                _ => None,
            })
        })
        .unwrap_or_else(|| pending_request(app));
    rendered(app, &request, 0, text_rows(diff), true);
    app.establish_selection(PaneId::Main);
    request
}

#[test]
fn toggles_the_selected_lines_of_a_commits_file_and_marks_them() {
    let mut app = commit_files_app();
    let request = into_commit_file(&mut app, FILE1_DIFF);
    let effects = key(&mut app, "<space>");
    assert_eq!(patch_status(&app, "file1"), FileInPatch::Part);
    let narrower = render_into(&effects, PaneId::Main);
    assert_eq!(
        narrower.columns + view::GUTTER_WIDTH,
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

#[test]
fn opens_a_link_beside_the_patchs_marks() {
    let mut app = commit_files_app();
    into_commit_file(&mut app, FILE1_DIFF);
    let effects = key(&mut app, "<space>");
    let request = render_into(&effects, PaneId::Main);
    let mut linked = text_rows(FILE1_DIFF);
    linked[0].link(0..4, "https://example.com");
    rendered(&mut app, &request, 0, linked, true);
    app.main.offset = 0;
    let main = layout::inner(app.areas().main);
    let open = [Effect::OpenLink("https://example.com".into())];
    for (column, links) in [(1, false), (2, true), (5, true), (6, false)] {
        let effects = mouse(&mut app, Mouse::Click, main.x + column, main.y);
        assert_eq!(effects == open, links, "column {column}");
    }
}

#[test]
fn marks_each_row_of_a_wrapped_line_in_the_patch() -> Result<(), Box<dyn std::error::Error>> {
    let mut app = commit_files_app();
    let diff = added_prose(2, 10);
    into_commit_file(&mut app, &diff);
    // Out of hunk mode, to take only +000.
    key(&mut app, "a");
    let effects = key(&mut app, "<space>");
    let request = render_into(&effects, PaneId::Main);
    rendered(&mut app, &request, 0, wrapped_rows(&diff, 20), true);
    let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(120, 40))?;
    terminal.draw(|frame| view::draw(frame, &app))?;
    let main = layout::inner(app.pane_area(PaneId::Main).ok_or("the main pane")?);
    let buffer = terminal.backend().buffer();
    let marked: Vec<u16> = (0..main.height)
        .filter(|y| buffer[(main.x, main.y + y)].symbol() == "✓")
        .collect();
    assert_eq!(
        marked,
        [3, 4, 5],
        "+000, above +001 on the row it was selected on"
    );
    Ok(())
}

#[test]
fn carries_on_at_the_next_change_once_lines_are_toggled() {
    let mut app = commit_files_app();
    into_commit_file(&mut app, TWO_ADDITIONS_AND_A_CHANGE);
    assert_eq!(selected(&app, PaneId::Main), Some((6..8, HUNK)));
    let effects = key(&mut app, "<space>");
    let narrower = render_into(&effects, PaneId::Main);
    rendered(
        &mut app,
        &narrower,
        0,
        text_rows(TWO_ADDITIONS_AND_A_CHANGE),
        true,
    );
    assert_eq!(
        selected(&app, PaneId::Main),
        Some((14..16, HUNK)),
        "-nine and +NINE"
    );
    key(&mut app, "<space>");
    assert_eq!(
        app.patch_marks(PaneId::Main, 6..16),
        Some(vec![
            true, true, false, false, false, false, false, false, true, true
        ])
    );
    assert_eq!(
        selected(&app, PaneId::Main),
        Some((14..16, HUNK)),
        "the last change stays selected"
    );
}

/// The patch options lazygit offers for a patch it can't move out of its commit.
fn patch_options_without_moves() -> Vec<(Option<char>, String)> {
    vec![
        (Some('c'), "Reset patch".into()),
        (Some('a'), "Apply patch".into()),
        (Some('r'), "Apply patch in reverse".into()),
        (Some('y'), "Copy patch to clipboard".into()),
    ]
}

#[test]
fn builds_a_patch_of_a_reflog_commits_files_which_it_does_not_move() {
    let mut app = app_with_reflog_and_tags();
    // Of the branch too, which lazygit doesn't move a patch out of from the reflog either.
    app.reflog.items[1].hash = "c1".into();
    key(&mut app, "4");
    key(&mut app, "]");
    key(&mut app, "j");
    assert_eq!(
        key(&mut app, "<enter>"),
        [Effect::Core(Command::LoadCommitFiles {
            id: 1,
            hash: "c1".into()
        })]
    );
    files_read(
        &mut app,
        "c1",
        Ok(CommitChanges {
            parent: None,
            ..changes("", vec![file(b"A ", "file1")])
        }),
    );
    assert_eq!(app.view(Panel::Commits), View::CommitFiles);
    key(&mut app, "j");
    key(&mut app, "<space>");
    assert_eq!(patch_status(&app, "file1"), FileInPatch::Whole);
    key(&mut app, "<c-p>");
    assert_eq!(menu_labels(&app), patch_options_without_moves());
    key(&mut app, "<esc>");
    key(&mut app, "<esc>");
    assert_eq!(app.view(Panel::Commits), View::Reflog);
}

#[test]
fn builds_a_patch_of_a_stash_entry_from_its_files_or_its_diff() {
    let mut app = app_with_stash();
    key(&mut app, "5");
    let stash = "On main: newest-hash".to_owned();
    assert_eq!(
        key(&mut app, "<enter>"),
        [Effect::Core(Command::LoadCommitFiles {
            id: 1,
            hash: stash.clone()
        })]
    );
    let effects = files_read(
        &mut app,
        &stash,
        Ok(changes("c0", vec![file(b"M ", "file1")])),
    );
    assert_eq!(app.view(Panel::Stash), View::CommitFiles);
    assert_eq!(
        commit_file_render(&effects),
        Some((
            "file1".into(),
            Source::CommitFile {
                hash: stash.clone(),
                parent: Some("c0".into())
            }
        ))
    );
    key(&mut app, "<space>");
    assert_eq!(
        app.patch.as_ref().map(|patch| patch.commit.as_str()),
        Some(stash.as_str())
    );
    key(&mut app, "<c-p>");
    assert_eq!(menu_labels(&app), patch_options_without_moves());
    key(&mut app, "<esc>");
    key(&mut app, "c");
    let effects = key(&mut app, "<esc>");
    assert_eq!(app.view(Panel::Stash), View::Stash);
    let request = render_into(&effects, PaneId::Main);
    assert_eq!(request.source, Source::Stash(0));
    assert_eq!(
        request.columns + view::GUTTER_WIDTH,
        layout::inner(app.areas().main).width,
        "the diff makes room for the patch's marks"
    );
    rendered(&mut app, &request, 0, text_rows(FILE1_DIFF), true);
    let request = render_into(&key(&mut app, "0"), PaneId::Main);
    rendered(&mut app, &request, 0, text_rows(FILE1_DIFF), true);
    key(&mut app, "<space>");
    assert_eq!(
        app.patch.as_ref().map(|patch| patch.commit.as_str()),
        Some(stash.as_str()),
        "lines of the entry's diff"
    );
    assert_eq!(patch_status(&app, "file1"), FileInPatch::Part);
}

fn hint_names(app: &App) -> Vec<&str> {
    app.focused_hints().iter().map(|(hint, _)| *hint).collect()
}

#[test]
fn names_the_keys_of_a_focused_diff() {
    let mut app = merging_app();
    key(&mut app, "0");
    assert_eq!(
        hint_names(&app),
        [
            "Pick hunk",
            "Pick both hunks",
            "Previous hunk",
            "Next hunk",
            "Previous conflict",
            "Next conflict",
            "Undo",
            "Edit file",
            "View merge conflict options"
        ]
    );

    let mut app = app_reviewing(&[7]);
    review_diff(&mut app);
    assert_eq!(
        hint_names(&app),
        [
            "Comment",
            "Select line-by-line",
            "Submit review",
            "Exit back to side panel"
        ]
    );
}

#[test]
fn names_the_key_that_merges_a_pull_request_only_while_it_does() {
    let mut app = app_reviewing(&[7]);
    key(&mut app, "0");
    assert_eq!(app.review_page(), Some(reviews::Tab::Description));
    let at_rest = [
        "Next tab",
        "Submit review",
        "Merge",
        "Open in browser",
        "Exit back to side panel",
    ];
    assert_eq!(hint_names(&app), at_rest);
    app.operation = Some(Operation::Rebase);
    assert!(!hint_names(&app).contains(&"Merge"));
}

#[test]
fn names_the_keys_of_a_commits_files_while_it_has_any() {
    let mut app = commit_files_app();
    assert_eq!(
        hint_names(&app),
        [
            "Checkout",
            "Discard",
            "Edit",
            "Toggle file included in patch",
            "Exit subview"
        ]
    );
    key(&mut app, "k");
    assert_eq!(
        hint_names(&app),
        [
            "Checkout",
            "Discard",
            "Toggle file included in patch",
            "Exit subview"
        ],
        "a directory can't be edited"
    );
    key(&mut app, "<esc>");
    key(&mut app, "<enter>");
    files_read(&mut app, "c1", Ok(changes("c2", Vec::new())));
    assert_eq!(hint_names(&app), ["Exit subview"]);
    assert_eq!(key(&mut app, "e"), []);
    assert_eq!(app.notice, None, "there is no directory to refuse to edit");
}

#[test]
fn names_only_the_keys_that_need_no_selection_in_empty_panels() {
    let mut app = empty_app();
    for (panel, tabs) in [
        (
            "2",
            vec![
                (View::Files, vec!["Commit", "Stash", "Reset"]),
                (View::Worktrees, vec!["New worktree"]),
                (View::Submodules, vec![]),
            ],
        ),
        (
            "3",
            vec![
                (View::LocalBranches, vec![]),
                (View::Remotes, vec!["New remote"]),
                (View::Tags, vec!["New tag"]),
                (View::PullRequests, vec![]),
            ],
        ),
        ("4", vec![(View::Commits, vec![]), (View::Reflog, vec![])]),
        ("5", vec![(View::Stash, vec![])]),
    ] {
        key(&mut app, panel);
        for (view, hints) in tabs {
            assert_eq!(app.view(app.focused), view);
            assert_eq!(hint_names(&app), hints, "{view:?}");
            key(&mut app, "]");
        }
    }
}

#[test]
fn names_only_the_way_out_of_a_remote_without_branches() {
    let mut app = empty_app();
    key(&mut app, "3");
    key(&mut app, "]");
    app.remotes.items.push(Remote {
        name: "origin".into(),
        url: String::new(),
        branches: Vec::new(),
    });
    key(&mut app, "<enter>");
    assert_eq!(app.view(app.focused), View::RemoteBranches);
    assert_eq!(hint_names(&app), ["Exit subview"]);
}

#[test]
fn leaves_out_the_keys_refused_for_the_selected_commits() {
    let mut app = commits_panel(3);
    key(&mut app, "j");
    key(&mut app, "v");
    key(&mut app, "k");
    assert_eq!(
        hint_names(&app),
        [
            "Squash",
            "Fixup",
            "Drop",
            "Edit",
            "Copy (cherry-pick)",
            "Dismiss range select"
        ],
        "one commit at a time is reworded or amended"
    );
    key(&mut app, "v");
    key(&mut app, ">");
    assert_eq!(
        hint_names(&app),
        [
            "Reword",
            "Drop",
            "Edit",
            "Amend",
            "Reset",
            "Copy (cherry-pick)"
        ],
        "nothing is below the oldest commit to squash it into"
    );
}

#[test]
fn leaves_out_the_keys_refused_mid_rebase() {
    let mut app = rebasing_app();
    assert_eq!(hint_names(&app), ["Drop"], "of an update-ref");
    assert_eq!(key(&mut app, "C"), []);
    assert_eq!(
        app.notice.as_deref(),
        Some("Cannot cherry-pick this kind of todo item")
    );
    key(&mut app, "j");
    assert_eq!(
        hint_names(&app),
        [
            "Squash",
            "Fixup",
            "Drop",
            "Edit",
            "Reset",
            "Copy (cherry-pick)"
        ],
        "of a pick"
    );
    key(&mut app, "j");
    key(&mut app, "j");
    assert_eq!(
        hint_names(&app),
        ["Reword", "Amend", "Reset", "Copy (cherry-pick)"],
        "of the head commit"
    );
    key(&mut app, "j");
    assert_eq!(
        hint_names(&app),
        ["Reset", "Copy (cherry-pick)"],
        "below it"
    );
}

#[test]
fn leaves_out_the_keys_refused_for_the_selected_branch() {
    let mut app = app_with_branches();
    assert_eq!(
        hint_names(&app),
        [
            "Checkout",
            "New branch",
            "Delete",
            "Rebase",
            "Reset",
            "Upstream"
        ]
    );
    key(&mut app, "j");
    assert_eq!(
        hint_names(&app),
        [
            "Checkout",
            "New branch",
            "Delete",
            "Rebase",
            "Merge",
            "Reset",
            "Upstream"
        ]
    );
    let detached = Branch {
        detached: true,
        ..branch("detached", false)
    };
    let unborn = Branch {
        hash: String::new(),
        ..branch("unborn", false)
    };
    for item in [detached, unborn] {
        let name = item.name.clone();
        let mut hints = vec!["Checkout", "New branch", "Merge"];
        if item.detached {
            hints.insert(2, "Rebase");
        }
        app.branches.items[1] = item;
        assert_eq!(hint_names(&app), hints);
        for label in ["d", "R", "f", "g"] {
            assert_eq!(key(&mut app, label), []);
            assert_eq!(
                app.notice.take().as_deref(),
                Some("Selected item is not a branch"),
                "{label} on {name}"
            );
        }
    }
}

#[test]
fn expects_no_commits_of_an_unborn_branch() {
    let mut app = app_with_branches();
    app.branches.items[0].hash.clear();
    key(&mut app, "j");
    assert_eq!(log_render(&key(&mut app, "k")), None);
    for upstream in [None, tracking(0, 3)] {
        app.branches.items[0].upstream = upstream;
        assert_eq!(key(&mut app, "P"), []);
        assert_eq!(app.popups.shown(), None);
        assert_eq!(
            app.notice.take().as_deref(),
            Some("There is nothing to push yet")
        );
    }
    key(&mut app, "n");
    type_text(&mut app, "next");
    assert_eq!(
        key(&mut app, "<enter>"),
        [Effect::Core(Command::Change(Change::Branch(
            BranchOp::Create {
                name: "next".into(),
                base: None,
            }
        )))]
    );
}

#[test]
fn names_the_copy_key_wherever_commits_are_listed() {
    let mut app = commits_panel(3);
    assert_eq!(
        hint_names(&app),
        [
            "Squash",
            "Fixup",
            "Reword",
            "Drop",
            "Edit",
            "Amend",
            "Reset",
            "Copy (cherry-pick)"
        ]
    );
    app.reflog.items = vec![ReflogEntry {
        hash: "r0".into(),
        timestamp: 0,
        message: String::new(),
        amends: None,
    }];
    key(&mut app, "]");
    assert_eq!(
        hint_names(&app),
        ["Checkout", "Reset", "Copy (cherry-pick)"]
    );
    app.branch_commits = Some(BranchCommits {
        local_from: None,
        of: CommitsOf::new("refs/heads/topic"),
        commits: CommitList {
            listed: vec![git_commit("c0", &[])].into(),
            ..CommitList::default()
        },
    });
    key(&mut app, "3");
    assert_eq!(
        hint_names(&app),
        ["Reset", "Copy (cherry-pick)", "Exit subview"]
    );
}

#[test]
fn names_the_way_out_of_a_remotes_branches_last() {
    let mut app = app_with_branches();
    key(&mut app, "]");
    key(&mut app, "<enter>");
    assert_eq!(
        hint_names(&app),
        [
            "Checkout",
            "Rebase",
            "Merge",
            "Delete",
            "Set as upstream",
            "Exit subview"
        ]
    );
}

#[test]
fn discards_another_commits_patch_once_confirmed() {
    let mut app = commit_files_app();
    app.patch = Some(CustomPatch::new("c0".into(), true));
    key(&mut app, "<space>");
    assert_eq!(confirm_title(&app), Some("Discard patch"));
    key(&mut app, "<enter>");
    assert_eq!(patch_status(&app, "file1"), FileInPatch::Whole);
    assert_eq!(
        app.patch.as_ref().map(|patch| patch.commit.as_str()),
        Some("c1")
    );
}

/// `app` with the diff of the commit or file selected focused, its first hunk selected.
fn commit_diff_focused(mut app: App) -> App {
    let request = pending_request(&app);
    rendered(&mut app, &request, 0, text_rows(FILE1_DIFF), true);
    let effects = key(&mut app, "0");
    if effects
        .iter()
        .any(|effect| matches!(effect, Effect::Render { .. }))
    {
        let request = render_into(&effects, PaneId::Main);
        rendered(&mut app, &request, 0, text_rows(FILE1_DIFF), true);
    }
    app
}

#[test]
fn discards_the_selected_lines_from_a_commit_once_confirmed() {
    let commit = || {
        let mut app = commits_panel(3);
        key(&mut app, "j");
        app
    };
    for app in [commit(), commit_files_app()] {
        let mut app = commit_diff_focused(app);
        assert_eq!(
            app.describe(Action::DiscardLines),
            Some("Remove lines from commit")
        );
        app.patch = Some(CustomPatch::new("c0".into(), true));
        assert_eq!(key(&mut app, "d"), []);
        let Some(Popup::Confirm { title, prompt, .. }) = app.popups.shown() else {
            panic!("{:?}", app.popups.shown());
        };
        assert_eq!(title, "Discard lines from commit");
        assert_eq!(
            prompt,
            "Are you sure you want to discard the selected lines from this commit?\n\n\
             Note: This will reset the active custom patch!"
        );
        let mut lines = CustomPatch::new("c1".into(), true);
        let line = |deleted| ChangeLine { line: 2, deleted };
        lines.set_lines("file1", &[line(true), line(false)], true);
        let op = RebaseOp::Patch {
            patch: lines,
            op: PatchOp::Remove,
        };
        assert_eq!(key(&mut app, "<enter>"), [rebasing(op.clone())]);
        app.update(Message::Core(Event::Rebased { op, result: Ok(()) }));
        assert_eq!(app.patch, None);
        assert!(app.carry_on.is_some(), "at the change in their place");
        key(&mut app, "<esc>");
        assert!(app.carry_on.is_none(), "nothing is to be staged there");
    }
}

#[test]
fn discards_no_lines_from_what_isnt_a_commit_to_rewrite() {
    let refused = |app: &mut App| {
        assert_eq!(key(app, "d"), []);
        assert_eq!(app.popups.shown(), None);
        app.notice.clone().unwrap_or_default()
    };
    let mut stash = app_with_stash();
    key(&mut stash, "5");
    let mut stash = commit_diff_focused(stash);
    let only_local = "Changes can only be discarded from local commits";
    assert_eq!(refused(&mut stash), only_local);

    let mut rebasing = commit_diff_focused(commits_panel(3));
    rebasing.operation = Some(Operation::Rebase);
    assert!(refused(&mut rebasing).starts_with("You cannot build a patch"));

    let mut range = commits_panel(3);
    key(&mut range, "v");
    key(&mut range, "j");
    let mut range = commit_diff_focused(range);
    assert_eq!(
        refused(&mut range),
        "Changes cannot be discarded from a multiselection of commits"
    );

    let mut without_context = commit_diff_focused(commits_panel(3));
    without_context.config.git.diff_context_size = 0;
    assert!(
        refused(&mut without_context).starts_with("Removing lines from a commit is not possible")
    );
}

/// The commits panel with `c1`'s `file1` in the patch.
fn patched_app() -> App {
    let mut app = commits_panel(4);
    let mut patch = CustomPatch::new("c1".into(), true);
    patch.set_file("file1", true);
    app.patch = Some(patch);
    app
}

fn patch_effect(app: &App, op: PatchOp) -> Vec<Effect> {
    vec![rebasing(RebaseOp::Patch {
        patch: app
            .patch
            .clone()
            .unwrap_or_else(|| CustomPatch::new(String::new(), true)),
        op,
    })]
}

#[test]
fn offers_what_to_do_with_the_patch() {
    let mut app = commits_panel(3);
    assert_eq!(key(&mut app, "<c-p>"), []);
    assert!(
        app.notice
            .as_deref()
            .is_some_and(|notice| notice.starts_with("No patch"))
    );
    let mut app = patched_app();
    key(&mut app, "<c-p>");
    assert_eq!(
        menu_labels(&app),
        [
            (Some('c'), "Reset patch".into()),
            (Some('m'), "Move patch to selected commit (c0)".into()),
            (Some('a'), "Apply patch".into()),
            (Some('r'), "Apply patch in reverse".into()),
            (Some('d'), "Remove patch from original commit (c1)".into()),
            (Some('i'), "Move patch out into index".into()),
            (
                Some('n'),
                "Move patch into new commit after the original commit".into()
            ),
            (
                Some('N'),
                "Move patch into new commit before the original commit".into()
            ),
            (Some('y'), "Copy patch to clipboard".into()),
        ]
    );
    let patch = app.patch.clone().expect("c1's file1 is in it");
    assert_eq!(
        key(&mut app, "y"),
        [Effect::Core(Command::BuildPatch(patch))]
    );
    let effects = app.update(Message::Copied {
        what: "Patch",
        result: Ok(()),
    });
    assert_eq!(
        shown_status(&app).as_deref(),
        Some("Patch copied to clipboard")
    );
    assert!(matches!(effects[..], [Effect::ExpireStatus { .. }]));
    key(&mut app, "<c-p>");
    key(&mut app, "c");
    assert_eq!(app.patch, None);
}

#[test]
fn removes_the_patch_from_its_commit_and_moves_it_to_another() {
    let mut app = patched_app();
    key(&mut app, "<c-p>");
    let expected = patch_effect(&app, PatchOp::Remove);
    assert_eq!(key(&mut app, "d"), expected);
    assert_eq!(shown_status(&app).as_deref(), Some("Rebasing"));

    key(&mut app, "<c-p>");
    let expected = patch_effect(&app, PatchOp::MoveTo("c0".into()));
    assert_eq!(key(&mut app, "m"), expected);

    key(&mut app, "j");
    key(&mut app, "j");
    key(&mut app, "<c-p>");
    let expected = patch_effect(&app, PatchOp::MoveTo("c2".into()));
    assert_eq!(key(&mut app, "m"), expected);
}

#[test]
fn moves_the_patch_into_the_index_stashing_changes_first() {
    let mut app = patched_app();
    key(&mut app, "<c-p>");
    key(&mut app, "i");
    assert_eq!(confirm_title(&app), Some("Must stash"));
    let expected = patch_effect(&app, PatchOp::IntoIndex);
    assert_eq!(key(&mut app, "<enter>"), expected);
}

#[test]
fn moves_the_patch_into_a_new_commit_after_or_before_its_own() {
    let mut app = patched_app();
    key(&mut app, "<c-p>");
    key(&mut app, "n");
    assert_eq!(
        commit_popup(&app).map(CommitMessage::titles),
        Some(("Commit summary", "Commit description"))
    );
    type_text(&mut app, "split");
    let expected = patch_effect(
        &app,
        PatchOp::NewCommit {
            before: false,
            summary: "split".into(),
            description: String::new(),
        },
    );
    assert_eq!(key(&mut app, "<enter>"), expected);
    key(&mut app, "<c-p>");
    key(&mut app, "N");
    type_text(&mut app, "first");
    let expected = patch_effect(
        &app,
        PatchOp::NewCommit {
            before: true,
            summary: "first".into(),
            description: String::new(),
        },
    );
    assert_eq!(key(&mut app, "<enter>"), expected);
}

#[test]
fn applies_the_patch_staging_the_files_it_touches_first() {
    let mut app = patched_app();
    app.update(Message::Core(Event::Refreshed(Ok(Box::new(Snapshot {
        commits: app.commits.listed.items.clone().into(),
        ..empty_snapshot(vec![file(b" M", "file1")])
    })))));
    key(&mut app, "<c-p>");
    key(&mut app, "r");
    assert_eq!(confirm_title(&app), Some("Must stage files"));
    let expected = patch_effect(
        &app,
        PatchOp::Apply {
            reverse: true,
            stage: vec!["file1".into()],
        },
    );
    assert_eq!(key(&mut app, "<enter>"), expected);
    assert!(app.patch.is_some(), "an applied patch is kept");
}

#[test]
fn is_done_with_a_moved_patch_that_stopped_for_conflicts() {
    let mut app = patched_app();
    let op = RebaseOp::Patch {
        patch: CustomPatch::new("c1".into(), true),
        op: PatchOp::Remove,
    };
    app.update(Message::Core(Event::Rebased {
        op,
        result: Err(RebaseFailure::Conflicts {
            operation: Some(Operation::Rebase),
            left: Vec::new(),
        }),
    }));
    assert_eq!(app.patch, None);
}

/// Filters or searches what has focus for `text`.
fn search_for(app: &mut App, text: &str) -> Vec<Effect> {
    let mut effects = key(app, "/");
    type_text(app, text);
    effects.extend(key(app, "<enter>"));
    effects
}

fn file_rows(app: &App) -> Vec<String> {
    let tree = app.tree(app.view(app.focused)).map(|(tree, _)| tree.rows());
    tree.into_iter()
        .flatten()
        .map(|row| row.node.path().to_string())
        .collect()
}

/// lazygit's `FilterFiles`, `FilterFilesStageAll` and `FilterFilesStageDirectory`.
#[test]
fn acts_only_on_the_files_a_filter_shows() {
    let files = [
        file(b" M", "dir/apple"),
        file(b" M", "dir/banana"),
        file(b" M", "dir/pineapple"),
        file(b" M", "orange"),
    ];
    let (mut app, _) = app_with(files.to_vec());
    key(&mut app, ">");
    key(&mut app, "/");
    assert_eq!(app.files_list.selected, 0);
    type_text(&mut app, "apple");
    assert_eq!(
        file_rows(&app),
        ["dir", "dir/apple", "dir/pineapple"],
        "as it is typed"
    );
    key(&mut app, "<enter>");
    let shown = Effect::Core(Command::Change(Change::ToggleStaged(vec![
        files[0].clone(),
        files[2].clone(),
    ])));
    assert_eq!(key(&mut app, "a"), [shown]);
    let shown = Effect::Core(Command::Change(Change::ToggleStaged(vec![
        files[0].clone(),
        files[2].clone(),
    ])));
    assert_eq!(key(&mut app, "<space>"), [shown], "in the directory");
    key(&mut app, "d");
    let effects = key(&mut app, "x");
    assert!(
        matches!(
            &effects[..],
            [Effect::Core(Command::Change(Change::Discard { op: DiscardOp::Files { files: discarded, .. }, .. }))]
                if *discarded == [files[0].clone(), files[2].clone()]
        ),
        "{effects:?}"
    );

    let (column, row) = files_row(&app, 2);
    let effects = mouse(&mut app, Mouse::Click, column, row);
    assert_eq!(
        renders(&effects),
        [diff_request("dir/pineapple", DiffSide::Unstaged)]
    );
    key(&mut app, "<esc>");
    assert_eq!(file_rows(&app).len(), 6, "all of them, and the root");
    assert_eq!(
        app.selected_node().map(|node| node.path().to_string()),
        Some("dir/pineapple".into()),
        "still selected"
    );
}

/// lazygit's `ClearFilter` expands to the selected path.
#[test]
fn keeps_the_file_selected_that_a_filter_showed_in_a_collapsed_directory() {
    let files = ["a/b/x", "a/c", "z"].map(|path| file(b" M", path)).to_vec();
    let (mut app, _) = app_with(files.clone());
    let mut commit = app_with_commits(3, None);
    key(&mut commit, "4");
    key(&mut commit, "<enter>");
    files_read(&mut commit, "c0", Ok(changes("c1", files)));
    for app in [&mut app, &mut commit] {
        let selected = |app: &App| {
            let (tree, list) = app.tree(app.view(app.focused))?;
            let rows = tree.rows();
            Some(rows.get(list.selected)?.node.path().to_string())
        };
        key(app, "j");
        assert_eq!(selected(app).as_deref(), Some("a"));
        key(app, "<enter>");
        search_for(app, "x");
        key(app, ">");
        assert_eq!(selected(app).as_deref(), Some("a/b/x"));
        key(app, "<esc>");
        assert_eq!(selected(app).as_deref(), Some("a/b/x"));
    }
}

#[test]
fn limits_a_directorys_diff_to_the_files_a_filter_shows() {
    let (mut app, _) = app_with(vec![
        file(b" M", "dir/apple"),
        file(b" M", "dir/banana"),
        file(b" M", "dir/pineapple"),
    ]);
    key(&mut app, "/");
    let mut paths = Arc::default();
    for letter in "apple".chars() {
        for effect in key(&mut app, &letter.to_string()) {
            if let Effect::Render { request, .. } = effect {
                paths = request.paths;
            }
        }
    }
    assert_eq!(*paths, ["dir/apple", "dir/pineapple"]);
}

/// Whatever is selected is found by its place among the items shown, not among them all.
#[test]
fn acts_on_the_item_selected_in_a_filtered_list() {
    let mut app = app_with_stash();
    key(&mut app, "5");
    search_for(&mut app, "older");
    assert_eq!(key(&mut app, "d"), []);
    assert_eq!(
        key(&mut app, "<enter>"),
        [stash_effect(StashOp::Drop(OLDER_STASH.into()))],
        "its index in the stash"
    );
    assert!(
        app.pane(PaneId::Main)
            .pending_request()
            .is_some_and(|request| { request.source == Source::Stash(1) })
    );

    let mut app = app_with_reflog_and_tags();
    key(&mut app, "4");
    key(&mut app, "]");
    search_for(&mut app, "topic");
    key(&mut app, "C");
    assert_eq!(app.copied.hashes, ["r1"]);

    let mut app = app_with_branches();
    search_for(&mut app, "FEATURE");
    assert_eq!(
        app.list_len(Panel::Branches),
        0,
        "capitals match only capitals"
    );
    assert_eq!(key(&mut app, "<space>"), []);
    search_for(&mut app, "feature");
    let effects = key(&mut app, "<space>");
    assert!(
        effects.contains(&Effect::Core(Command::Change(Change::Branch(
            BranchOp::Checkout("feature".into())
        )))),
        "{effects:?}"
    );
}

/// lazygit's `FilterUpdatesWhenModelChanges` and `FilterPreservesSelectionOnModelChange`.
#[test]
fn filters_what_a_refresh_finds() {
    let mut app = app_with_branches();
    let names = |app: &App| -> Vec<String> {
        let shown = app.branches.shown_from(0);
        shown.map(|branch| branch.name.clone()).collect()
    };
    let refresh = |app: &mut App, branches: &[&str]| {
        app.update(Message::Core(Event::Refreshed(Ok(Box::new(Snapshot {
            branches: branches.iter().map(|name| branch(name, false)).collect(),
            ..empty_snapshot(Vec::new())
        })))));
    };
    refresh(&mut app, &["main", "to-a", "to-b"]);
    search_for(&mut app, "to-");
    key(&mut app, "j");
    refresh(&mut app, &["main", "to-a", "to-b", "other", "to-c"]);
    assert_eq!(names(&app), ["to-a", "to-b", "to-c"]);
    let selected = |app: &App| app.branches.selected().map(|branch| branch.name.clone());
    assert_eq!(selected(&app), Some("to-b".into()));
    refresh(&mut app, &["main", "to-a"]);
    assert_eq!(selected(&app), Some("to-a".into()));
    refresh(&mut app, &["main"]);
    assert_eq!(selected(&app), None);
    key(&mut app, "<esc>");
    assert_eq!(names(&app), ["main"]);
}

/// lazygit's `NestedFilter` and `FilterRemoteBranches`.
#[test]
fn keeps_a_lists_filter_under_a_subview() {
    let mut app = app_with_branches();
    key(&mut app, "]");
    search_for(&mut app, "orig");
    key(&mut app, "<enter>");
    assert_eq!(app.view(Panel::Branches), View::RemoteBranches);
    search_for(&mut app, "nothing");
    assert_eq!(app.list_len(Panel::Branches), 0);
    key(&mut app, "<esc>");
    assert_eq!(
        app.list_len(Panel::Branches),
        1,
        "escape ends the filter first"
    );
    key(&mut app, "<esc>");
    assert_eq!(app.view(Panel::Branches), View::Remotes);
    assert!(app.filter(Searched::View(View::Remotes)).is_some());
    key(&mut app, "2");
    key(&mut app, "3");
    assert!(app.filter(Searched::View(View::Remotes)).is_some());
    key(&mut app, "<esc>");
    assert!(app.filter(Searched::View(View::Remotes)).is_none());
}

/// lazygit's `FilterCommitFiles` and `FilterCommitFilesToggleDirectory`.
#[test]
fn acts_only_on_the_files_of_a_commit_a_filter_shows() {
    let mut app = commits_panel(3);
    key(&mut app, "<enter>");
    files_read(
        &mut app,
        "c0",
        Ok(changes(
            "c1",
            ["dir/apple", "dir/banana", "orange"]
                .map(|path| file(b"M ", path))
                .to_vec(),
        )),
    );
    search_for(&mut app, "apple");
    assert_eq!(file_rows(&app), ["dir", "dir/apple"]);
    assert_eq!(key(&mut app, "c"), []);
    assert_eq!(
        app.notice.as_deref(),
        Some("A directory can't be checked out while its files are filtered")
    );
    for toggle in ["<space>", "a"] {
        key(&mut app, toggle);
        assert_eq!(patch_status(&app, "dir/apple"), FileInPatch::Whole);
        assert_eq!(patch_status(&app, "dir/banana"), FileInPatch::None);
        key(&mut app, toggle);
        assert!(app.patch.is_none());
    }
    key(&mut app, "<esc>");
    assert!(app.commit_files.is_some(), "only the filter ends");
    assert_eq!(file_rows(&app).len(), 5);
}

/// lazygit's `FilterSearchHistory`.
#[test]
fn goes_through_what_was_searched_for_before() {
    let mut app = app_with_branches();
    search_for(&mut app, "main");
    search_for(&mut app, "feature");
    key(&mut app, "/");
    let text = |app: &App| {
        let prompt = app.prompt.as_ref();
        prompt.map_or(String::new(), |prompt| prompt.input.text().to_owned())
    };
    for (label, expected) in [
        ("<up>", "feature"),
        ("<up>", "main"),
        ("<up>", "main"),
        ("<down>", "feature"),
        ("<down>", ""),
        ("<down>", ""),
        ("<up>", "feature"),
    ] {
        key(&mut app, label);
        assert_eq!(text(&app), expected, "{label}");
    }
    assert_eq!(app.list_len(Panel::Branches), 1, "filtered by it");
    key(&mut app, "<esc>");
    assert_eq!(app.list_len(Panel::Branches), 2);
    key(&mut app, "2");
    key(&mut app, "/");
    key(&mut app, "<up>");
    assert_eq!(text(&app), "", "each list has its own");
}

/// lazygit's `PasteIntoSearchPrompt`.
#[test]
fn pastes_into_the_search_prompt() {
    let mut app = app_with_branches();
    key(&mut app, "/");
    app.update(Message::Paste("\nfeat\nure\n".into()));
    assert_eq!(app.list_len(Panel::Branches), 1, "filtered by both words");
    let pasted = app.prompt.as_ref().map(|prompt| prompt.input.text());
    assert_eq!(pasted, Some("feat ure"));
}

#[test]
fn has_popups_wait_for_the_search_prompt() {
    let mut app = app_with_branches();
    key(&mut app, "/");
    app.alert("late".into());
    app.update(Message::Refresh);
    assert!(app.popups.shown().is_none());
    type_text(&mut app, "q");
    key(&mut app, "<esc>");
    assert!(matches!(app.popups.shown(), Some(Popup::Alert { .. })));
    assert!(!app.quit);
}

#[test]
fn searches_commits() {
    let mut app = app_with_commits(400, None);
    key(&mut app, "4");
    key(&mut app, "j");
    search_for(&mut app, "c1");
    let selected = |app: &App| app.commits.listed.list.selected;
    assert_eq!(selected(&app), 1, "the first from the selected one on");
    assert_eq!(app.list_len(Panel::Commits), 400, "all still listed");
    let shown = key(&mut app, "n");
    assert_eq!(commit_render(&shown), Some("c10".into()));
    key(&mut app, "N");
    key(&mut app, "N");
    assert_eq!(selected(&app), 199, "round to the last");
    key(&mut app, "<esc>");
    assert!(app.search(Searched::View(View::Commits)).is_none());
    assert_eq!(selected(&app), 199);

    key(&mut app, "v");
    key(&mut app, "j");
    search_for(&mut app, "SUBJECT");
    assert_eq!(selected(&app), 200, "nothing has it in capitals");
    search_for(&mut app, "subject c5");
    assert_eq!(app.commits.listed.list.selected_range(), 5..=5);
}

#[test]
fn goes_to_a_match_among_the_commits_read_since() {
    let load = |app: &mut App| {
        let commits = (0..6000).map(|index| git_commit(&format!("c{index}"), &[]));
        let mut snapshot = empty_snapshot(Vec::new());
        snapshot.commits = commits.collect::<Vec<_>>().into();
        snapshot.commit_limit = None;
        app.update(Message::Core(Event::Refreshed(Ok(Box::new(snapshot)))))
    };
    let started = |text: &str| {
        let mut app = app_with_commits(300, Some(300));
        key(&mut app, "4");
        app.commits.listed.list.selected = 150;
        let effects = search_for(&mut app, text);
        assert_eq!(
            effects.first(),
            Some(&Effect::Core(Command::LoadAllCommits))
        );
        app
    };
    let mut app = started("c10");
    assert_eq!(
        app.commits.listed.list.selected, 150,
        "it may not be the next"
    );
    load(&mut app);
    assert_eq!(app.commits.listed.list.selected, 1000);
    load(&mut app);
    assert_eq!(app.commits.listed.list.selected, 1000, "only once");

    let mut app = started("c5000");
    load(&mut app);
    assert_eq!(app.commits.listed.list.selected, 5000);
    assert_eq!(pending_request(&app).source, Source::Commit("c5000".into()));

    let app = started("c200");
    assert_eq!(app.commits.listed.list.selected, 200, "found already");

    for (done, selected) in [("j", 151), ("<esc>", 150), ("v", 150), ("d", 150)] {
        let mut app = started("c5000");
        key(&mut app, done);
        load(&mut app);
        assert_eq!(app.commits.listed.list.selected, selected, "after {done}");
    }
}

#[test]
fn draws_a_match_far_off_screen() {
    let mut app = diff_app(|config| config.gui.wrap_lines_in_diff_view = false);
    let request = refresh(&mut app);
    let line = format!("needle{}", " needle".repeat(30_000));
    rendered(&mut app, &request, 0, text_rows(&line), true);
    key(&mut app, "0");
    search_for(&mut app, "needle");
    let mut terminal =
        ratatui::Terminal::new(ratatui::backend::TestBackend::new(120, 40)).expect("a terminal");

    terminal
        .draw(|frame| view::draw(frame, &app))
        .expect("drawn");
}

/// lazygit's `SearchALongDiff` and `RerenderTheSearchedMainView`.
#[test]
fn searches_the_whole_of_a_focused_diff() {
    let (mut app, effects) = app_with(vec![file(b" M", "file1")]);
    let request = render_request(&effects);
    let diff: Vec<Row> = (0..300)
        .map(|row| text_row(&format!("line {row}"), Vec::new()))
        .collect();
    key(&mut app, "0");
    rendered(&mut app, &request, 0, diff[..100].to_vec(), false);
    assert_eq!(
        search_for(&mut app, "line 25"),
        [app.main.read_all(), app.main.read_all()]
    );
    rendered(&mut app, &request, 100, diff[100..].to_vec(), true);
    let current = |app: &App| {
        let (search, cursor) = app.search(Searched::Pane(PaneId::Main))?;
        Some((search.place(search.current(cursor))?.0, search.len()))
    };
    assert_eq!(current(&app), Some((25, 11)));
    assert!(app.main.visible_rows(app.page(PaneId::Main)).contains(&25));
    key(&mut app, "n");
    assert_eq!(current(&app), Some((250, 11)));
    assert!(app.main.visible_rows(app.page(PaneId::Main)).contains(&250));

    let offset = app.main.offset;
    let request = refresh(&mut app);
    rendered(&mut app, &request, 0, diff[..260].to_vec(), true);
    assert_eq!(current(&app).map(|(_, count)| count), Some(11));
    assert_eq!(app.main.offset, offset, "searched where it is");

    key(&mut app, "<esc>");
    assert!(app.main_focused, "the search ends first");
    assert_eq!(current(&app), None);

    search_for(&mut app, "line");
    key(&mut app, "<esc>");
    search_for(&mut app, "line");
    assert!(current(&app).is_some());
    app.main.clear();
    assert_eq!(current(&app), None, "nothing is shown to match");
    key(&mut app, "1");
    assert!(app.main.search.is_none(), "it ends with the focus");
}

#[test]
fn shows_the_line_of_a_match_in_a_row_taller_than_the_pane() {
    let text = format!("{}needle{}", "word ".repeat(900), " word".repeat(900));
    let mut app = focused_on(wrapped_rows(&text, 20), true);
    search_for(&mut app, "needle");
    let page = app.page(PaneId::Main);
    let shown = (0..page).filter_map(|y| {
        let (row, line) = app.main.line_at(y)?;
        row.text.get(row.lines.get(line)?.clone())
    });
    assert!(shown.collect::<String>().contains("needle"));
}

#[test]
fn goes_to_a_match_once_a_diff_being_loaded_arrives() {
    for slow in [true, false] {
        let (mut app, effects) = app_with(vec![file(b" M", "a"), file(b" M", "b")]);
        let request = render_request(&effects);
        rendered(&mut app, &request, 0, text_rows("one\ntwo\nneedle"), true);
        let request = render_request(&key(&mut app, ">"));
        if slow {
            app.update(Message::RenderSlow {
                pane: PaneId::Main,
                request: request.clone(),
            });
        }
        key(&mut app, "0");
        search_for(&mut app, "needle");
        let rows: Vec<Row> = (0..200)
            .map(|row| text_row(if row == 150 { "needle" } else { "line" }, Vec::new()))
            .collect();
        rendered(&mut app, &request, 0, rows[..100].to_vec(), false);
        rendered(&mut app, &request, 100, rows[100..].to_vec(), true);
        let visible = app.main.visible_rows(app.page(PaneId::Main));
        assert!(visible.contains(&150), "{visible:?}");
    }
}

#[test]
fn scrolls_sideways_to_a_match() {
    let mut app = diff_app(|config| config.gui.wrap_lines_in_diff_view = false);
    let request = refresh(&mut app);
    let long = format!("{}needle{}", " ".repeat(200), " ".repeat(200));
    rendered(
        &mut app,
        &request,
        0,
        text_rows(&format!("{long}\nneedle")),
        true,
    );
    key(&mut app, "0");
    let columns = app
        .diff_area(PaneId::Main)
        .map_or(0, |area| usize::from(area.width));
    search_for(&mut app, "needle");
    assert_eq!(app.main.left, 200 - columns / 3);
    key(&mut app, "n");
    assert_eq!(app.main.left, 0);
}

/// lazygit's `FilterMenu` and `FilterMenuCancelFilterWithEscape`.
#[test]
fn filters_a_menu() {
    let mut app = commits_panel(3);
    key(&mut app, "g");
    search_for(&mut app, "hard");
    let menu = |app: &App| match app.popups.shown() {
        Some(Popup::Menu(menu)) => menu
            .items
            .shown_from(0)
            .map(|item| item.label.clone())
            .collect(),
        _ => Vec::new(),
    };
    assert_eq!(menu(&app), ["Hard reset"]);
    key(&mut app, "<esc>");
    assert_eq!(menu(&app).len(), 3);
    search_for(&mut app, "hard");
    let effects = key(&mut app, "<enter>");
    assert!(
        matches!(
            &effects[..],
            [Effect::Core(Command::Change(Change::Discard {
                op: DiscardOp::Reset(Reset::To {
                    mode: ResetMode::Hard,
                    ..
                }),
                ..
            }))]
        ),
        "{effects:?}"
    );
    assert!(app.popups.shown().is_none());
}

#[test]
fn searches_neither_the_status_nor_the_command_log() {
    let (mut app, _) = app_with(vec![file(b" M", "a")]);
    key(&mut app, "1");
    key(&mut app, "/");
    assert!(app.prompt.is_none());
}

/// The section, key and label of each item the keybindings menu shows.
fn keybindings(app: &App) -> Vec<(&'static str, String, String)> {
    let Some(Popup::Menu(menu)) = app.popups.shown() else {
        return Vec::new();
    };
    assert_eq!(menu.title, "Keybindings");
    menu.items
        .shown_from(0)
        .map(|item| {
            let key = item
                .keys
                .first()
                .map(ToString::to_string)
                .unwrap_or_default();
            (item.section.unwrap_or_default(), key, item.label.clone())
        })
        .collect()
}

/// lazygit's `OptionsMenuAction`.
#[test]
fn lists_the_keys_that_work_where_focus_is() {
    let (mut app, _) = app_with(vec![file(b" M", "a")]);
    assert_eq!(key(&mut app, "?"), []);
    let items = keybindings(&app);
    for item in [
        ("Local", "<space>", "Stage"),
        ("Local", "a", "Stage all"),
        ("Local", "c", "Commit"),
        ("Global", "q", "Quit"),
        ("Global", "?", "Open keybindings menu"),
        ("Navigation", ".", "Next page"),
    ] {
        let (section, key, label) = item;
        assert!(
            items.contains(&(section, key.into(), label.into())),
            "{item:?} in {items:?}"
        );
    }
    let mut sections: Vec<_> = items.iter().map(|(section, ..)| *section).collect();
    sections.dedup();
    assert_eq!(sections, ["Local", "Global", "Navigation"]);
    let labels: Vec<_> = items.iter().map(|(_, _, label)| label).collect();
    assert!(!labels.iter().any(|label| label.is_empty()), "{labels:?}");
}

/// A table of `bindings` for `docs/keybindings.md`, each description once.
fn keybindings_table(heading: &str, bindings: Vec<(&Keybinding, Action)>) -> String {
    let mut described = HashSet::new();
    let rows: String = bindings
        .into_iter()
        .filter_map(|(binding, action)| {
            let label = action.description()?;
            let keys: Vec<_> = binding
                .0
                .iter()
                .map(|key| match key.to_string().as_str() {
                    "`" => "`` ` ``".to_owned(),
                    key => format!("`{}`", key.replace('|', "\\|")),
                })
                .collect();
            (!keys.is_empty() && described.insert(label))
                .then(|| format!("| {} | {label} |\n", keys.join(", ")))
        })
        .collect();
    format!("## {heading}\n\n| Key | Action |\n|-----|--------|\n{rows}")
}

/// Run with `UPDATE_DOCS=1` to write the tables after changing a key or its description.
#[test]
fn documents_the_default_keybindings() -> Result<(), Box<dyn std::error::Error>> {
    const START: &str = "<!-- Generated by `documents_the_default_keybindings`. -->\n";
    let (mut app, _) = app_with(vec![file(b" M", "a")]);
    let mut tables = vec![keybindings_table("Everywhere", app.bindings().1)];
    for (heading, view) in [
        ("Files", View::Files),
        ("Worktrees", View::Worktrees),
        ("Submodules", View::Submodules),
        ("Local branches", View::LocalBranches),
        ("Remotes", View::Remotes),
        ("Branches of a remote", View::RemoteBranches),
        ("Tags", View::Tags),
        ("Pull requests", View::PullRequests),
        ("Files of a pull request", View::ReviewFiles),
        ("Commits", View::Commits),
        ("Commits of a branch or tag", View::BranchCommits),
        ("Files of a commit", View::CommitFiles),
        ("Reflog", View::Reflog),
        ("Stash", View::Stash),
    ] {
        let keys = app.view_keys(view).into_iter();
        let bindings = keys.map(|(binding, action, _)| (binding, action)).collect();
        tables.push(keybindings_table(heading, bindings));
    }
    app.main_focused = true;
    let mut commits = app_over_a_pull_requests_diff();
    commits.main_focused = true;
    let mut reviewing = app_reviewing(&[7]);
    reviewing.reviews.tab = reviews::Tab::Diff;
    reviewing.main_focused = true;
    let mut reviewing_files = app_with_review_files(&UNVIEWED);
    reviewing_files.main_focused = true;
    let diff = [&app, &commits, &reviewing, &reviewing_files]
        .into_iter()
        .flat_map(|app| app.bindings().0);
    tables.push(keybindings_table("Diff", diff.collect()));
    reviewing.reviews.tab = reviews::Tab::Comments;
    let comments = reviewing.bindings().0;
    tables.push(keybindings_table("Comments of a pull request", comments));
    let mut merging = merging_app();
    merging.main_focused = true;
    let conflicts = merging.bindings().0.into_iter();
    tables.push(keybindings_table(
        "Merge conflicts",
        conflicts
            .filter(|(_, action)| matches!(action, Action::Merge(_)))
            .collect(),
    ));
    let generated = tables.join("\n");

    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../../docs/keybindings.md");
    let page = std::fs::read_to_string(path)?;
    let (written, documented) = page.split_once(START).ok_or("no generated part")?;
    if std::env::var_os("UPDATE_DOCS").is_some() {
        std::fs::write(path, format!("{written}{START}\n{generated}"))?;
    } else {
        assert_eq!(documented.trim_start(), generated, "run with UPDATE_DOCS=1");
    }
    Ok(())
}

#[test]
fn strikes_out_the_keybindings_that_would_be_refused() {
    let (mut app, _) = app_with(vec![file(b" M", "a")]);
    key(&mut app, "?");
    let Some(Popup::Menu(menu)) = app.popups.shown() else {
        panic!("no menu");
    };
    let then = |label: &str| {
        menu.items
            .items
            .iter()
            .find(|item| item.label == label)
            .map(|item| item.then.clone())
    };
    assert_eq!(
        then("Stage all"),
        Some(Chosen::Act(Action::ToggleStagedAll))
    );
    assert!(
        matches!(
            then("View upstream reset options"),
            Some(Chosen::Refused(_))
        ),
        "no upstream to reset to"
    );
}

/// The fork's keybindings menu, which filters as it is typed rather than taking its items'
/// keys.
#[test]
fn filters_the_keybindings_as_they_are_typed() {
    let (mut app, _) = app_with(vec![file(b" M", "a")]);
    key(&mut app, "?");
    for label in ["s", "t", "a", "g", "e", "<space>", "a", "l", "l"] {
        assert_eq!(key(&mut app, label), [], "{label} only filters");
    }
    let labels: Vec<_> = keybindings(&app)
        .into_iter()
        .map(|(_, _, label)| label)
        .collect();
    assert_eq!(labels, ["Stage all"]);
    let effects = key(&mut app, "<enter>");
    assert!(
        matches!(
            &effects[..],
            [Effect::Core(Command::Change(Change::ToggleStaged(_)))]
        ),
        "{effects:?}"
    );
    assert!(app.popups.shown().is_none() && app.prompt.is_none());
}

/// The fork's `PasteIntoKeybindingsMenu`.
#[test]
fn filters_the_keybindings_by_what_is_pasted_without_running_one() {
    let (mut app, _) = app_with(vec![file(b" M", "a")]);
    key(&mut app, "?");
    assert_eq!(app.update(Message::Paste("stage all\n".into())), []);
    let labels: Vec<_> = keybindings(&app)
        .into_iter()
        .map(|(_, _, label)| label)
        .collect();
    assert_eq!(labels, ["Stage all"]);
}

/// The fork's `@` in the keybindings menu's filter, which looks through every key of each
/// binding, not only the one shown.
#[test]
fn filters_the_keybindings_by_key_after_an_at_sign() {
    let (mut app, _) = app_with(vec![file(b" M", "a")]);
    key(&mut app, "?");
    app.update(Message::Paste("@<ctrl+c>".into()));
    assert_eq!(keybindings(&app), [("Global", "q".into(), "Quit".into())]);
}

/// As the fork's `KeybindOnEdit`: until the filtering starts, the menu's printable keys
/// still move through it.
#[test]
fn moves_through_the_keybindings_with_letters_until_filtering() {
    let (mut app, _) = app_with(vec![file(b" M", "a")]);
    key(&mut app, "?");
    key(&mut app, "j");
    let selected = |app: &App| match app.popups.shown() {
        Some(Popup::Menu(menu)) => Some(menu.items.list.selected),
        _ => None,
    };
    assert_eq!(selected(&app), Some(1));
    assert!(app.prompt.is_none());
    key(&mut app, "s");
    key(&mut app, "j");
    assert_eq!(
        app.prompt.as_ref().map(|prompt| prompt.input.text()),
        Some("sj")
    );
}

#[test]
fn moves_through_the_filtered_keybindings_and_escapes_the_filter_first() {
    let (mut app, _) = app_with(vec![file(b" M", "a")]);
    key(&mut app, "?");
    key(&mut app, "s");
    assert!(keybindings(&app).len() > 1);
    key(&mut app, "<down>");
    let selected = |app: &App| match app.popups.shown() {
        Some(Popup::Menu(menu)) => Some(menu.items.list.selected),
        _ => None,
    };
    assert_eq!(selected(&app), Some(1));
    assert_eq!(
        app.prompt.as_ref().map(|prompt| prompt.input.text()),
        Some("s")
    );
    key(&mut app, "<esc>");
    assert!(app.prompt.is_none());
    let Some(Popup::Menu(menu)) = app.popups.shown() else {
        panic!("the menu stays open");
    };
    assert!(menu.items.filter().is_none());
    key(&mut app, "<esc>");
    assert!(app.popups.shown().is_none());
}

#[test]
fn hides_and_refuses_subsystems_disabled_in_features() {
    let mut config = Config::default();
    config.features.pull_requests = false;
    config.features.reviews = false;
    config.features.agents = false;
    config.features.consumers = false;
    let mut app = App::new("repo".into(), config, Background::Dark);
    assert_eq!(app.capabilities, Capabilities::default());

    assert_eq!(app.start(), [Effect::Core(Command::Refresh)]);

    app.focused = Panel::Branches;
    for expected in [BranchesTab::Remotes, BranchesTab::Tags, BranchesTab::Local] {
        key(&mut app, "]");
        assert_eq!(app.branches_tab, expected);
    }

    app.focused = Panel::Files;
    app.main_focused = true;
    key(&mut app, "t");
    assert_eq!(app.notice.as_deref(), Some("Agents are disabled"));
    key(&mut app, "i");
    assert_eq!(app.notice.as_deref(), Some("Consumers are disabled"));
}
