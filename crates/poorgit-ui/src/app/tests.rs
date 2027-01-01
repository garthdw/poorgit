use std::ops::Range;
use std::path::PathBuf;

use poorgit_config::{
    Background, DiffRenderer, DiffRendererKind, EnlargedSideViewLocation, ScreenMode, SplitDiff,
};
use poorgit_core::{
    BranchDeletion, BranchFailure, BranchOp, Change, CheckoutOp, Command, CommitOp, DiffRequest,
    DiscardOp, Event, FetchedCommits, GraphedCommits, LeftWorktrees, MergePlan, RebaseFailure,
    RebaseOp, ReviewCommand, ReviewEvent, SentChange, Snapshot, Source, StashOp, SyncOp,
    Unfinished,
};
use poorgit_diff::selection::{self, Blocks};
use poorgit_diff::{CustomPatch, FileInPatch};
use poorgit_filetree::Layout;
use poorgit_git::command_log::Logged;
use poorgit_git::{
    Branch, Commit as GitCommit, CommitChanges, CommitStatus, DiffSide, FastForwardPreference,
    File, Head, MoveTo, NewUpstream, Operation, PushTarget, RecentRepository, ReflogEntry, Remote,
    RemoteTip, Reset, Stop, Submodule, Tag, TodoCommand, UpstreamStatus, Worktree,
};
use poorgit_hosting::forge::{Fetched, HostedRemote};
use poorgit_hosting::pull_request::{Comment, PullRequest, ReviewRequest, Reviewable, ViewedState};
use poorgit_renderer::{Consumers, Update};
use poorgit_term::Row;
use ratatui::layout::Rect;

use super::{App, Effect, Message, Mouse, View};
use crate::app::TerminalUser;
use crate::command_log::Entry;
use crate::consumers::{ConsumersPopup, ConsumersRequest};
use crate::keybindings::{Key, KeyCode, Keybinding};
use crate::layout::{self, Panel};
use crate::pane::PaneId;
use crate::panels::{BranchesTab, FilesTab, Focus};
use crate::popup::{CommitMessage, Popup, TextBox};
use crate::status::Item;
use crate::task::{EndIn, Going, OpenOn, Opening};
use crate::{Config, reviews, view};

pub fn file(status: &[u8; 2], path: &str) -> File {
    File {
        path: path.into(),
        previous_path: None,
        short_status: *status,
        conflict_marker_size: poorgit_git::MARKER_SIZE,
        is_generated: false,
        stamp: None,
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
        stop: None,
        rebased_branch: None,
        aborted_merge: None,
        bisect: None,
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

pub(super) fn app_with(files: Vec<File>) -> (App, Vec<Effect>) {
    let mut app = empty_app();
    let effects = app.update(Message::Core(Event::Refreshed(Ok(Box::new(
        empty_snapshot(files),
    )))));
    (app, effects)
}

/// Presses a key, once what opened unexpectedly has been shown long enough to read.
pub(super) fn key(app: &mut App, label: &str) -> Vec<Effect> {
    without_heads(key_with_heads(app, label))
}

/// As `key`, keeping the `HEAD` that changes were planned on.
pub(super) fn key_with_heads(app: &mut App, label: &str) -> Vec<Effect> {
    app.popups.read_all();
    key_at_once(app, label)
}

/// `effects` without the `HEAD` they were planned on, which few tests are about.
pub(super) fn without_heads(mut effects: Vec<Effect>) -> Vec<Effect> {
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

pub(super) fn key_at_once(app: &mut App, label: &str) -> Vec<Effect> {
    let key = Key::parse(label).unwrap_or_else(|| panic!("{label} isn't a key"));
    app.update(Message::Key(key))
}

/// Sends a key again as a terminal does while it is held.
pub(super) fn key_repeat(app: &mut App, label: &str) -> Vec<Effect> {
    let key = Key::parse(label).unwrap_or_else(|| panic!("{label} isn't a key"));
    app.update(Message::KeyRepeat(key))
}

/// The path and side of each render the effects start.
pub(super) fn renders(effects: &[Effect]) -> Vec<(String, DiffSide)> {
    effects
        .iter()
        .filter_map(|effect| match effect {
            Effect::Render { request, .. } => Some((request.path.to_string(), side_of(request))),
            _ => None,
        })
        .collect()
}

pub(super) fn side_of(request: &DiffRequest) -> DiffSide {
    match request.source {
        Source::Side(side) => side,
        Source::Commit(_)
        | Source::CommitFile { .. }
        | Source::CommitRange { .. }
        | Source::Log { .. }
        | Source::AllBranchesLog(_)
        | Source::Stash(_) => {
            panic!("only the working tree's diff has sides")
        }
    }
}

pub(super) fn diff_request(path: &str, side: DiffSide) -> (String, DiffSide) {
    (path.into(), side)
}

/// The request of the render the effects start.
pub(super) fn render_request(effects: &[Effect]) -> DiffRequest {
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
    /// Has `operation` under way.
    pub(crate) fn stop_in(&mut self, operation: Operation) {
        self.repository.set_stop(Some(Stop {
            operation,
            rebase: None,
            at: String::new(),
        }));
    }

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
pub(super) fn shown_status(app: &App) -> Option<String> {
    let shown = app.statuses.shown(std::time::Instant::now());
    shown.map(|(message, _)| message.into_owned())
}

pub(super) fn rows(count: usize, text: &str) -> Vec<Row> {
    vec![text_row(text, Vec::new()); count]
}

pub(super) fn pane_of(request: &DiffRequest) -> PaneId {
    match request.source {
        Source::Side(DiffSide::Staged) => PaneId::Secondary,
        _ => PaneId::Main,
    }
}

pub(super) fn rendered(
    app: &mut App,
    request: &DiffRequest,
    from: usize,
    rows: Vec<Row>,
    done: bool,
) {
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

#[test]
fn asks_for_the_first_files_diff_after_a_refresh() {
    let (_, effects) = app_with(vec![file(b" M", "a")]);
    assert_eq!(renders(&effects), [diff_request("a", DiffSide::Unstaged)]);
}

pub(super) fn mouse(app: &mut App, kind: Mouse, column: u16, row: u16) -> Vec<Effect> {
    app.update(Message::Mouse { kind, column, row })
}

/// The screen position of the files panel's `index`th visible row.
pub(super) fn files_row(app: &App, index: u16) -> (u16, u16) {
    let inner = layout::inner(app.areas().panel(Panel::Files));
    (inner.x + 1, inner.y + index)
}

/// `git diff` of a 400-line `file1` with every tenth line from the 5th uppercased: a header of
/// 4 rows, then 40 hunks of 9 rows, the 5th and 6th of each its deletion and addition. Each
/// row comes with the OSC 1717 record a renderer would give it. `staged` hunks are left out.
pub(super) fn forty_hunks(staged: &[usize]) -> Vec<(String, String)> {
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

pub(super) fn text_row(text: &str, records: Vec<osc1717e::Record>) -> Row {
    let mut row = Row::from(text);
    row.records = records;
    row
}

/// Git's own diff, or a renderer passing it through, below `banner` rows of its own.
pub(super) fn plain_rows(diff: &[(String, String)], banner: usize) -> Vec<Row> {
    let banner = (0..banner).map(|_| text_row("rendered for you", Vec::new()));
    banner
        .chain(diff.iter().map(|(text, _)| text_row(text, Vec::new())))
        .collect()
}

pub(super) fn row_text(app: &App, row: usize) -> Option<String> {
    let main = app.diffs.main().shown()?;
    Some(main.diff.rows().get(row)?.text.clone())
}

pub(super) fn refresh(app: &mut App) -> DiffRequest {
    render_request(&app.update(Message::Core(Event::Refreshed(Ok(Box::new(
        empty_snapshot(vec![file(b" M", "file1")]),
    ))))))
}

pub(super) fn pending_request(app: &App) -> DiffRequest {
    app.diffs
        .main()
        .pending_request()
        .expect("a render under way")
        .clone()
}

pub(super) fn read(
    app: &mut App,
    request: &DiffRequest,
    rows: &[Row],
    from: usize,
    to: usize,
) -> Vec<Effect> {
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

/// The request of the render the effects start into `pane`.
pub(super) fn render_into(effects: &[Effect], pane: PaneId) -> DiffRequest {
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

pub(super) fn snapshot(app: &mut App, files: Vec<File>) -> Vec<Effect> {
    app.update(Message::Core(Event::Refreshed(Ok(Box::new(
        empty_snapshot(files),
    )))))
}

/// A file with both sides, each rendered `rows` long, in `config`'s app.
pub(super) fn rendered_both_sides(config: Config, rows_each: usize) -> App {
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
fn starts_in_the_configured_screen_mode() {
    let mut config = Config::default();
    config.gui.screen_mode = ScreenMode::Full;
    assert_eq!(
        configured_app(config).panels.screen_mode(),
        ScreenMode::Full
    );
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
    assert_eq!(app.panels.focused(), Panel::Files);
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
    app.panels.set_focus(Focus::CommandLog);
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
    assert_eq!(app.panels.focus(), Focus::CommandLog);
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

/// An app showing git's diff of `forty_hunks` for a modified file, with `configure`'s config.
pub(super) fn diff_app(configure: impl FnOnce(&mut Config)) -> App {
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

pub(super) fn selected(app: &App, pane: PaneId) -> Option<(Range<usize>, selection::Mode)> {
    let selection = app.pane(pane).selection()?;
    Some((selection.rows(), selection.mode))
}

pub(super) const HUNK: selection::Mode = selection::Mode::Hunk {
    user_enabled: false,
    blocks: Blocks::Hunks,
};

pub(super) fn text_rows(text: &str) -> Vec<Row> {
    text.lines()
        .map(|line| text_row(line, Vec::new()))
        .collect()
}

pub(super) const TWO_ADDITIONS_AND_A_CHANGE: &str = "\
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

/// The main pane focused on `rows` of a diff in line mode, its first change selected.
pub(super) fn focused_on(rows: Vec<Row>, complete: bool) -> App {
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
pub(super) fn wrapped_rows(text: &str, columns: u16) -> Vec<Row> {
    let mut terminal =
        poorgit_term::DiffTerminal::new(columns, 4, true).expect("a terminal for the rows");
    terminal.write(text.as_bytes()).expect("written");
    terminal.read(true).expect("the rows").1
}

/// A diff of `lines` added lines, each of `words` four-letter words and its number.
pub(super) fn added_prose(lines: usize, words: usize) -> String {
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
        app.panels.files().tree.layout() == Layout::Tree,
        "` only toggles the tree in the files panel"
    );
}

pub(super) fn diff_renderer(name: &str, kind: DiffRendererKind, command: &str) -> DiffRenderer {
    DiffRenderer {
        name: name.into(),
        kind,
        command: command.into(),
        ..DiffRenderer::default()
    }
}

/// Has a renderer that orders files.
pub(super) fn order_files(app: &mut App) {
    app.config.git.diff_renderers = vec![DiffRenderer {
        file_order_command: "order".into(),
        ..diff_renderer("", DiffRendererKind::StdinFilter, "cat")
    }];
}

/// The files of the focused panel in the order of their rows, and which is selected.
pub(super) fn listed_paths(app: &App) -> (Vec<String>, usize) {
    let (tree, list) = app.tree(app.focused_view()).unwrap();
    let files = tree.root().files().map(|file| file.path.to_string());
    (files.collect(), list.selected)
}

/// An app whose renderers' probes have answered `speaks`, with a modified file selected.
pub(super) fn app_with_renderers(
    renderers: Vec<DiffRenderer>,
    focused: &str,
    speaks: &[bool],
) -> App {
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

/// The fork's renderer for selecting units and entities: file1's `early` entity, whose
/// unit 1 is a deletion and an addition and whose unit 2 is a `~` row alone, and its `late`
/// entity, of one unit. Its id has a `;` in it, percent-encoded. `breadcrumbs` adds the `b`
/// records naming them, the first by a name holding the id's separator.
pub(super) fn entity_rows(breadcrumbs: bool) -> Vec<Row> {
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
pub(super) fn entity_app(
    files: Vec<File>,
    breadcrumbs: bool,
    configure: impl FnOnce(&mut Config),
) -> App {
    entity_app_showing(files, entity_rows(breadcrumbs), configure)
}

pub(super) fn entity_app_showing(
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

pub(super) const UNIT: selection::Mode = selection::Mode::Hunk {
    user_enabled: false,
    blocks: Blocks::Hunks,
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

pub(super) const EARLY: &str = "file1::fn::early;1";

/// The fork's stand-in reports: at depth 1 an incomplete one with a possible caller, at
/// depth 2 a complete one, and for all depths one found by name.
pub(super) fn type_text(app: &mut App, text: &str) {
    for character in text.chars() {
        app.update(Message::Key(Key::new(KeyCode::Char(character))));
    }
}

pub(super) fn commit_popup(app: &App) -> Option<&CommitMessage> {
    match app.popups.shown() {
        Some(Popup::CommitMessage(popup)) => Some(popup),
        _ => None,
    }
}

pub(super) fn commit_effect(summary: &str, description: &str, skip_hooks: bool) -> Effect {
    Effect::Core(Command::Change(Change::Commit(CommitOp::Commit {
        summary: summary.into(),
        description: description.into(),
        skip_hooks,
    })))
}

pub(super) fn asked(event: Event) -> Message {
    Message::Core(Event::Asked {
        question: 7,
        event: Box::new(event),
    })
}

pub(super) fn answer(change: Option<Change>) -> Effect {
    Effect::Core(Command::Answer {
        question: 7,
        change,
    })
}

pub(super) fn branch_not_found() -> Message {
    asked(Event::BranchDone {
        op: BranchOp::Checkout(CheckoutOp::Checkout("new".into())),
        result: Err(BranchFailure::NotFound),
    })
}

pub(super) fn git_commit(hash: &str, parents: &[&str]) -> GitCommit {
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
        off_head: false,
        renamed_paths: Vec::new(),
    }
}

pub(super) fn app_with_commits(count: usize, commit_limit: Option<usize>) -> App {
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

pub(super) fn commit_render(effects: &[Effect]) -> Option<String> {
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

pub(super) fn commit_file_render(effects: &[Effect]) -> Option<(String, Source)> {
    effects.iter().find_map(|effect| match effect {
        Effect::Render {
            pane: PaneId::Main,
            request,
            ..
        } => Some((request.path.to_string(), request.source.clone())),
        _ => None,
    })
}

/// Answers the last request for a commit's files, those of `hash`.
pub(super) fn files_read(
    app: &mut App,
    hash: &str,
    result: Result<CommitChanges, String>,
) -> Vec<Effect> {
    app.update(Message::Core(Event::CommitFilesLoaded {
        id: app.asked_files.last_id,
        hash: hash.into(),
        result,
    }))
}

/// The files of a commit with first parent `parent`.
pub(super) fn changes(parent: &str, files: Vec<File>) -> CommitChanges {
    CommitChanges {
        parent: Some(parent.into()),
        versions: files
            .iter()
            .map(|file| (file.path.clone(), "as it was".into()))
            .collect(),
        files,
    }
}

pub(super) fn branch(name: &str, head: bool) -> Branch {
    Branch {
        name: name.into(),
        hash: format!("{name}-hash"),
        head,
        detached: false,
        timestamp: 0,
        upstream: None,
    }
}

pub(super) fn app_with_branches() -> App {
    app_with_local_branches(vec![branch("main", true), branch("feature", false)])
}

pub(super) fn app_with_local_branches(branches: Vec<Branch>) -> App {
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

pub(super) fn log_render(effects: &[Effect]) -> Option<String> {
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

pub(super) fn deleting(names: &[&str], force: bool, worktrees: LeftWorktrees) -> BranchOp {
    BranchOp::Delete(BranchDeletion {
        names: names.iter().map(ToString::to_string).collect(),
        force,
        worktrees,
        upstreams: Vec::new(),
    })
}

pub(super) fn tracking_on(name: &str, head: bool, remote: &str, status: UpstreamStatus) -> Branch {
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

pub(super) fn app_on_branch(
    upstream: Option<poorgit_git::Upstream>,
    pushes_to_current: bool,
) -> App {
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

pub(super) fn tracking(ahead: usize, behind: usize) -> Option<poorgit_git::Upstream> {
    Some(poorgit_git::Upstream {
        reference: "refs/remotes/fork/topic".into(),
        remote: "fork".into(),
        branch: "topic".into(),
        status: UpstreamStatus::Tracking { ahead, behind },
        push_replaces: (behind > 0).then(|| topic_on_fork("shown")),
    })
}

pub(super) fn topic_on_fork(hash: &str) -> RemoteTip {
    RemoteTip {
        of: NewUpstream {
            remote: "fork".into(),
            branch: "refs/heads/topic".into(),
        },
        hash: hash.into(),
    }
}

pub(super) fn push_effect(lease: Option<RemoteTip>, target: PushTarget) -> Vec<Effect> {
    vec![Effect::Core(Command::Change(Change::Sync(SyncOp::Push {
        branch: "topic".into(),
        lease,
        target,
    })))]
}

/// Branches `main`, checked out, and `feature`, which track `origin`'s `main` and `topic`,
/// with `origin` the fork `https://github.com/fork/repo` and `upstream` its parent.
pub(super) fn app_with_pull_requests() -> App {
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
    app.panels.branches_mut().items[0].upstream = tracking("main");
    app.panels.branches_mut().items[1].upstream = tracking("topic");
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
    app.panels.remotes_mut().items = vec![
        remote("origin", "git@github.com:fork/repo.git", &["main", "topic"]),
        remote(
            "upstream",
            "https://github.com/parent/repo",
            &["dev", "main"],
        ),
    ];
    app
}

pub(super) fn alert_message(app: &App) -> Option<&str> {
    match app.popups.shown() {
        Some(Popup::Alert { message, .. }) => Some(message),
        _ => None,
    }
}

/// The commits panel of `commits_panel(3)` on branch `topic`, whose pull request 7 is cached,
/// focused on the diff of `c0`, the branch's head, at its deleted line.
pub(super) fn app_over_a_pull_requests_diff() -> App {
    let mut app = commits_panel(3);
    app.config.gui.use_hunk_mode_in_diff_view = false;
    app.panels.branches_mut().items = vec![Branch {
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
    app.panels.remotes_mut().items = vec![Remote {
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

/// The branches' pull requests are `found`.
pub(super) fn pull_requests_found<const COUNT: usize>(
    app: &mut App,
    found: [(&str, PullRequest); COUNT],
) -> Vec<Effect> {
    let found = found.map(|(branch, pull_request)| (branch.to_owned(), pull_request));
    app.update(Message::Core(Event::PullRequestsFound(Ok(found
        .into_iter()
        .collect()))))
}

pub(super) fn fetched_pull_request(head: &str, owner: &str, number: u64) -> PullRequest {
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

pub(super) fn hosted_remotes(app: &App) -> Vec<HostedRemote> {
    let remotes = app.panels.remotes().items.iter();
    let remotes = remotes.map(|remote| (remote.name.as_str(), remote.url.as_str()));
    app.forges.remotes(remotes, &app.config.services)
}

/// Open pull request `number`, between commits `base` and `head` followed by its number.
pub(super) fn reviewable(app: &App, number: u64) -> Reviewable {
    let remotes = [("upstream", app.panels.remotes().items[1].url.as_str())];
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
        base_tip: "tip".into(),
        head: format!("head{number}"),
        conflicts: Some(false),
        auto_merge: false,
        pending: 0,
        reviewed: None,
    }
}

pub(super) fn load_reviews(app: &mut App, numbers: &[u64]) -> Vec<Effect> {
    let pull_requests = numbers.iter().map(|&it| reviewable(app, it)).collect();
    reviews_loaded(app, pull_requests)
}

pub(super) fn reviews_loaded(app: &mut App, pull_requests: Vec<Reviewable>) -> Vec<Effect> {
    app.update(Message::Core(Event::Review(ReviewEvent::ReviewsLoaded(
        Ok(Fetched::Found(reviews::Loaded {
            remote: "upstream".into(),
            pull_requests,
        })),
    ))))
}

pub(super) fn review_commits(number: u64) -> reviews::Commits {
    reviews::Commits {
        remote: "upstream".into(),
        base: "base".into(),
        head: format!("head{number}"),
    }
}

pub(super) fn fetch_review_commits(number: u64) -> Effect {
    Effect::Core(Command::Review(ReviewCommand::FetchReviewCommits {
        commits: review_commits(number),
        base_tip: None,
    }))
}

/// Commits of a pull request whose diff starts at the commit `start`.
pub(crate) fn from_start(history: Vec<GitCommit>) -> Result<FetchedCommits, String> {
    Ok(FetchedCommits {
        merge_base: "start".into(),
        history,
    })
}

pub(super) fn review_commits_fetched(
    app: &mut App,
    number: u64,
    merge_base: Result<&str, &str>,
) -> Vec<Effect> {
    app.update(Message::Core(Event::Review(
        ReviewEvent::ReviewCommitsFetched {
            commits: review_commits(number),
            fetched: (merge_base.map_err(Into::into)).map(|merge_base| FetchedCommits {
                merge_base: merge_base.into(),
                history: [format!("head{number}"), "second".into(), "first".into()]
                    .map(|hash| GitCommit {
                        subject: format!("Commit {hash}"),
                        ..git_commit(&hash, &[])
                    })
                    .to_vec(),
            }),
        },
    )))
}

pub(super) fn review_source(number: u64) -> Source {
    Source::CommitRange {
        first: "base".into(),
        parent: Some("start".into()),
        last: format!("head{number}"),
    }
}

/// The pull requests tab, loading, over the remotes of `app_with_pull_requests`.
pub(super) fn app_loading_reviews() -> App {
    let mut app = app_with_pull_requests();
    let effects = key(&mut app, "[");
    assert_eq!(app.view(Panel::Branches), View::PullRequests);
    assert_eq!(
        effects.last(),
        Some(&Effect::Core(Command::Review(ReviewCommand::LoadReviews)))
    );
    app
}

/// The pull requests tab, showing the diff of the first of `numbers`.
pub(super) fn app_reviewing(numbers: &[u64]) -> App {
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

/// Focuses the diff of the pull request selected in the list.
pub(super) fn review_diff(app: &mut App) {
    key(app, "0");
    key(app, "]");
    assert_eq!(app.review_tab(), Some(reviews::Tab::Diff));
}

/// The files of pull request 7, of which `viewed` are the states, with `src/a.rs` selected.
pub(super) fn app_with_review_files(viewed: &[(&str, ViewedState)]) -> App {
    let mut app = app_reviewing(&[7, 6]);
    assert_eq!(
        key(&mut app, "<enter>"),
        [
            Effect::Core(Command::Review(ReviewCommand::LoadReviewFiles {
                range: (Some("start".into()), "head7".into()),
            })),
            Effect::Core(Command::Review(ReviewCommand::LoadViewedFiles(Box::new(
                reviewable(&app, 7),
            )))),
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

pub(super) fn review_files_loaded(app: &mut App, number: u64) -> Vec<Effect> {
    let files = ["README.md", "src/a.rs", "src/b.rs", "test.rs"];
    app.update(Message::Core(Event::Review(
        ReviewEvent::ReviewFilesLoaded {
            range: (Some("start".into()), format!("head{number}")),
            files: Ok(files.map(|path| file(b"M ", path)).to_vec()),
        },
    )))
}

pub(super) fn viewed_loaded(app: &mut App, viewed: &[(&str, ViewedState)]) -> Vec<Effect> {
    let viewed = viewed.iter().map(|(path, state)| ((*path).into(), *state));
    app.update(Message::Core(Event::Review(
        ReviewEvent::ViewedFilesLoaded {
            id: "PR_7".into(),
            viewed: Ok(viewed.collect()),
        },
    )))
}

pub(super) fn selected_review_path(app: &App) -> String {
    app.focused_node()
        .map(|node| node.path().to_string())
        .unwrap_or_default()
}

pub(super) fn marks(paths: &[&str], viewed: bool) -> impl Fn(&App) -> Effect {
    let paths: Vec<_> = paths.iter().map(ToString::to_string).collect();
    move |app| {
        Effect::Core(Command::Review(ReviewCommand::MarkViewed {
            pull_request: Box::new(reviewable(app, 7)),
            paths: paths.clone(),
            viewed,
        }))
    }
}

pub(super) const UNVIEWED: [(&str, ViewedState); 4] = [
    ("README.md", ViewedState::Viewed),
    ("src/a.rs", ViewedState::Unviewed),
    ("src/b.rs", ViewedState::ChangedSince),
    ("test.rs", ViewedState::Unviewed),
];

pub(super) fn text_box(app: &App) -> &TextBox {
    match app.popups.shown() {
        Some(Popup::TextBox(text_box)) => text_box,
        popup => panic!("{popup:?}"),
    }
}

/// What the key that sends the box sends.
pub(super) fn sent(app: &mut App) -> Box<ReviewRequest> {
    match &key(app, "<ctrl+s>")[..] {
        [Effect::Core(Command::Review(ReviewCommand::Submit(request)))] => request.clone(),
        effects => panic!("{effects:?}"),
    }
}

pub(super) fn comment(body: &str, is_pending: bool) -> Comment {
    Comment {
        id: format!("id of {body}"),
        author: "somebody".into(),
        created: 0,
        body: body.into(),
        is_pending,
    }
}

pub(super) fn merge_planned(
    app: &mut App,
    can_fast_forward: bool,
    preference: FastForwardPreference,
) {
    app.update(Message::Core(Event::MergePlanned {
        branch: "feature".into(),
        plan: Ok(MergePlan {
            can_fast_forward,
            preference,
        }),
    }));
}

pub(super) fn rebase_planned(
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

pub(super) fn menu_title(app: &App) -> Option<&str> {
    match app.popups.shown() {
        Some(Popup::Menu(menu)) => Some(&menu.title),
        _ => None,
    }
}

/// Opens `feature`'s upstream options and picks `item`.
pub(super) fn pick_upstream_option(app: &mut App, item: &str) -> Vec<Effect> {
    app.update(Message::Core(Event::BaseBranchFound {
        branch: "feature".into(),
        result: Ok(Some("refs/remotes/origin/main".into())),
    }));
    key(app, item)
}

/// That these changes wait, and none runs.
pub(super) fn queued(waiting: Vec<Change>) -> Message {
    queue_changed(Vec::new(), waiting)
}

/// That these changes run and wait, numbered from 1.
pub(super) fn queue_changed(running: Vec<Change>, waiting: Vec<Change>) -> Message {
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

pub(super) const NEWEST_STASH: &str = "On main: newest-hash";

pub(super) const OLDER_STASH: &str = "On main: older-hash";

pub(super) fn app_with_stash() -> App {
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

pub(super) fn stash_effect(op: StashOp) -> Effect {
    Effect::Core(Command::Change(Change::Stash {
        op,
        accepted: Vec::new(),
    }))
}

pub(super) fn app_with_reflog_and_tags() -> App {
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
    assert_eq!(app.panels.focus(), Focus::CommandLog);
    assert_eq!(
        app.areas().extras.map(|extras| extras.height),
        Some(app.areas().extras.map_or(0, |extras| extras.bottom()) - app.areas().main.y),
        "shown again, taking the room of the diff panes"
    );
    for index in 0..40 {
        app.update(Message::Core(Event::CommandLogged(Logged::Command(
            format!("git commit -m {index}"),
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
    key(&mut app, "<");
    assert_eq!(app.command_log.offset(height), 0, "scrolled to the top");
    key(&mut app, "<esc>");
    assert_eq!(app.panels.focus(), Focus::SidePanel);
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

pub(super) fn app_with_worktrees() -> App {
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
            url: "https://example.com/lib.git".into(),
            checked_out: true,
        }],
        ..empty_snapshot(vec![])
    })))));
    key(&mut app, "2");
    key(&mut app, "]");
    app
}

#[test]
fn makes_no_worktree_from_a_branch_without_commits() {
    let mut app = app_with_worktrees();
    app.panels.branches_mut().items[0].hash.clear();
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
    app.panels.remotes_mut().items = app_with_branches().panels.remotes().items.clone();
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
    app.panels.set_branches_tab(BranchesTab::Tags);
    app.open_on(OpenOn::Worktrees);
    assert_eq!(app.panels.focused(), Panel::Files);
    assert_eq!(app.view(Panel::Files), View::Worktrees);
    app.open_on(OpenOn::LocalBranches);
    assert_eq!(app.panels.focused(), Panel::Branches);
    assert_eq!(app.view(Panel::Branches), View::LocalBranches);
}

#[test]
fn enters_a_submodule_and_escapes_back_to_its_parent() {
    let mut app = app_with_worktrees();
    key(&mut app, "]");
    assert_eq!(app.panels.files_tab(), FilesTab::Submodules);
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
fn reads_the_files_shown_of_a_commit_again_once_renames_are_told_otherwise() {
    let mut app = commit_files_app();
    let effects = key(&mut app, "(");
    let load = effects.iter().find_map(|effect| match effect {
        Effect::Core(Command::LoadCommitFiles { hash, since, .. }) => Some((hash.clone(), since)),
        _ => None,
    });
    assert_eq!(load, Some(("c1".to_owned(), &None)));
    let renamed = Ok(changes(
        "c2",
        vec![file(b"D ", "old"), file(b"A ", "renamed")],
    ));
    files_read(&mut app, "c1", renamed);
    let shown = app
        .panels
        .commit_files()
        .map(|shown| shown.files.root().files().count());
    assert_eq!(shown, Some(2));

    app.patch = Some(CustomPatch::new("c1".into(), true));
    assert_eq!(key(&mut app, "("), []);
    assert!(app.notice.is_some());
    assert_eq!(app.config.git.rename_similarity_threshold, 45);
}

#[test]
fn edits_the_config_from_anywhere() {
    let mut app = app_with_worktrees();
    assert_eq!(key(&mut app, "<alt+shift+c>"), [Effect::EditConfig]);
    assert!(app.notice.is_some_and(|notice| notice.contains("restart")));
    app.notice = None;
    key(&mut app, "1");
    assert_eq!(key(&mut app, "e"), [Effect::EditConfig]);
}

#[test]
fn switches_to_a_recent_repository_with_nothing_to_go_back_to() {
    let mut app = app_with_worktrees();
    app.parent_repos = vec!["/code/parent".into()];
    assert_eq!(key(&mut app, "<c-r>"), [Effect::FindRecentRepositories]);
    key(&mut app, "1");
    assert_eq!(key(&mut app, "<enter>"), [Effect::FindRecentRepositories]);

    assert_eq!(app.update(Message::RecentRepositoriesFound(Ok(vec![]))), []);
    assert_eq!(app.popups.shown(), None);
    assert!(app.notice.is_some());

    key(&mut app, "<enter>");
    app.update(Message::RecentRepositoriesFound(Ok(vec![
        RecentRepository {
            path: "/code/other".into(),
            head: None,
        },
    ])));
    assert_eq!(
        key_at_once(&mut app, "<enter>"),
        [Effect::OpenRepo {
            opening: Opening {
                path: "/code/other".into(),
                going: Going::Elsewhere,
                open_on: None
            },
            drop_waiting: false,
        }]
    );
}

#[test]
fn runs_a_shell_command_and_recalls_the_ones_before() {
    let mut app = app_with_worktrees();
    let run = |app: &mut App, command: &str| {
        assert_eq!(key(app, ":"), []);
        app.update(Message::Paste(command.into()));
        key(app, "<enter>")
    };
    let ran = |command: &str| [Effect::GiveTerminal(TerminalUser::Shell(command.into()))];
    assert_eq!(run(&mut app, "make"), ran("make"));
    assert_eq!(run(&mut app, "jk test"), ran("jk test"));
    assert_eq!(run(&mut app, " "), [], "nothing to run");
    assert!(
        app.command_log
            .entries
            .ends_with(&[Entry::Command("jk test".into())])
    );

    let mut app = app.switched_to("other".into());
    key(&mut app, ":");
    let recalled = ["<up>", "<up>", "<up>", "<down>", "<down>"].map(|label| {
        key(&mut app, label);
        match app.popups.shown() {
            Some(Popup::Prompt { input, .. }) => input.text().to_owned(),
            _ => String::new(),
        }
    });
    assert_eq!(recalled, ["jk test", "make", "make", "jk test", ""]);
    key(&mut app, "<up>");
    key(&mut app, "<up>");
    key(&mut app, "k");
    assert_eq!(key(&mut app, "<enter>"), ran("makek"));
}

#[test]
fn keeps_the_version_in_another_repository() {
    let mut app = app_with_worktrees();
    app.version = "dev-1a2b3c4";
    assert_eq!(app.switched_to("lib".into()).version, "dev-1a2b3c4");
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
    app.command_log.hook_finished(false, false);
    assert!(!app.command_log.shown());

    app.command_log.set_shown(true);
    app.panels.set_focus(Focus::CommandLog);
    let app = app.switched_to("repo".into());
    assert!(app.command_log.shown());
    assert_eq!(app.panels.focus(), Focus::SidePanel);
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
    assert_eq!(app.quit, None);
    assert!(prompt(&app).is_some_and(|prompt| prompt.ends_with("\n\n- Stage all files")));
    queue(&mut app, vec![]);
    assert!(prompt(&app).is_some_and(|prompt| prompt.starts_with("Nothing is queued")));
    queue(&mut app, vec![Change::StageAll]);
    key(&mut app, "<esc>");
    assert_eq!(app.popups.shown(), None);
    assert_eq!(app.quit, None);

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

    key(&mut app, "Q");
    assert_eq!(
        key(&mut app, "<enter>"),
        [Effect::Core(Command::DropWaiting)]
    );
    assert_eq!(app.quit, Some(EndIn::StartingDirectory));
}

#[test]
fn selects_the_commit_clicked() {
    let mut app = app_with_commits(5, Some(300));
    let inner = layout::inner(app.areas().panel(Panel::Commits));
    let effects = mouse(&mut app, Mouse::Click, inner.x + 1, inner.y + 2);
    assert_eq!(app.panels.focused(), Panel::Commits);
    assert_eq!(app.panels.commits().listed.list.selected, 2);
    assert_eq!(
        commit_render(&effects).as_deref(),
        Some("c2"),
        "c0 isn't rendered on the way"
    );
    assert_eq!(effects.len(), 2, "{effects:?}");
}

pub(super) fn consumers_report(depth: u32) -> Consumers {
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

pub(super) fn consumers_app(command: &str) -> App {
    let command = command.to_owned();
    entity_app(vec![file(b" M", "file1")], false, |config| {
        config.git.diff_renderers[0].consumers_command = command;
        config.gui.use_hunk_mode_in_diff_view = false;
    })
}

/// Answers the `FindConsumers` among `effects` with the stand-in's report.
pub(super) fn find_consumers(app: &mut App, effects: &[Effect]) -> ConsumersRequest {
    let [Effect::Core(Command::FindConsumers(request))] = effects else {
        panic!("expected the consumers asked for, got {effects:?}");
    };
    app.update(Message::Core(Event::ConsumersFound {
        request: request.clone(),
        report: Ok(consumers_report(request.depth)),
    }));
    request.clone()
}

pub(super) fn consumers_popup(app: &App) -> Option<&ConsumersPopup> {
    match app.popups.shown() {
        Some(Popup::Consumers(popup)) => Some(popup),
        _ => None,
    }
}

pub(super) fn consumers_title(app: &App) -> Option<String> {
    Some(consumers_popup(app)?.title())
}

pub(super) fn rebasing(op: RebaseOp) -> Effect {
    Effect::Core(Command::Change(Change::Rebase {
        op,
        accepted: Vec::new(),
        head: None,
    }))
}

pub(super) fn edit(hashes: &[&str], command: TodoCommand, flag: &str) -> Effect {
    rebasing(RebaseOp::Edit {
        hashes: hashes.iter().map(|&hash| hash.into()).collect(),
        command,
        flag: flag.into(),
    })
}

pub(super) fn below(hash: &str) -> MoveTo {
    MoveTo::Below(hash.into())
}

pub(super) fn above(hash: &str, branches: &[&str]) -> MoveTo {
    MoveTo::Above {
        commit: hash.into(),
        branches: branches.iter().map(|&branch| branch.into()).collect(),
    }
}

/// Commits `c0` (the newest) to the root `c{count - 1}`, with the commits panel focused.
pub(super) fn commits_panel(count: usize) -> App {
    let mut app = app_with_commits(count, None);
    if let Some(root) = app.panels.commits_mut().listed.items.last_mut() {
        root.parents.clear();
    }
    key(&mut app, "4");
    app
}

/// The hash of the commit selected in the commits panel.
pub(super) fn selected_commit(app: &App) -> Option<&str> {
    app.panels
        .commits()
        .listed
        .selected()
        .map(|it| it.hash.as_str())
}

pub(super) fn confirm_title(app: &App) -> Option<&str> {
    match app.popups.shown() {
        Some(Popup::Confirm { title, .. }) => Some(title),
        _ => None,
    }
}

pub(super) fn labels_shown(app: &App) -> Vec<String> {
    let labels = menu_labels(app).into_iter();
    labels.map(|(_, label)| label).collect()
}

pub(super) fn menu_labels(app: &App) -> Vec<(Option<char>, String)> {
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

/// A rebase stopped at `c2`, above `c3`, with `c0` and `c1` to pick and the update-ref of a
/// branch.
pub(super) fn rebasing_app() -> App {
    let mut app = commits_panel(4);
    let todo = |command| {
        Some(poorgit_git::TodoAction {
            command,
            flag: String::new(),
        })
    };
    for commit in &mut app.panels.commits_mut().listed.items[..2] {
        commit.status = CommitStatus::Rebasing;
        commit.action = todo(TodoCommand::Pick);
    }
    app.panels.commits_mut().listed.items.insert(
        0,
        GitCommit {
            hash: String::new(),
            subject: "refs/heads/topic".into(),
            action: todo(TodoCommand::UpdateRef),
            ..git_commit("", &[])
        },
    );
    app.stop_in(Operation::Rebase);
    app
}

pub(super) fn conflicts(operation: Operation) -> Result<(), RebaseFailure> {
    Err(RebaseFailure::Conflicts {
        operation: Some(operation),
        left: Vec::new(),
    })
}

pub(super) fn rebase_effect(op: RebaseOp) -> Vec<Effect> {
    vec![rebasing(op)]
}

/// Answers the last request for a commit's message, that of `hash`.
pub(super) fn message_read(app: &mut App, hash: &str, message: &str) {
    app.update(Message::Core(Event::CommitMessageLoaded {
        id: app.asked_messages.last_id,
        hash: hash.into(),
        result: Ok(message.into()),
    }));
}

pub(super) const CONFLICTED: &str = "a\n<<<<<<< HEAD\nours\n=======\ntheirs\n>>>>>>> topic\nb\n";

/// The one place where `operation` stops, as `refresh_during` has it.
pub(super) fn stopped_at(operation: Operation) -> Stop {
    Stop {
        operation,
        rebase: None,
        at: String::new(),
    }
}

/// A refresh finding `files`, while `operation` is under way.
pub(super) fn refresh_during(
    app: &mut App,
    files: Vec<File>,
    operation: Option<Operation>,
) -> Vec<Effect> {
    app.update(Message::Core(Event::Refreshed(Ok(Box::new(Snapshot {
        stop: operation.map(stopped_at),
        ..empty_snapshot(files)
    })))))
}

/// The files panel on `a`, conflicted, its conflicts read; `b`, changed, is left out while
/// there are conflicts.
pub(super) fn merging_app() -> App {
    let (mut app, effects) = app_with(vec![file(b"UU", "a"), file(b"M ", "b")]);
    assert!(effects.contains(&Effect::Core(Command::LoadConflicts("a".into()))));
    assert!(renders(&effects).is_empty(), "no diff of a conflicted file");
    app.update(Message::Core(Event::ConflictsLoaded {
        path: "a".into(),
        result: Ok(CONFLICTED.into()),
    }));
    app
}

pub(super) fn discard(op: DiscardOp) -> Effect {
    Effect::Core(Command::Change(Change::Discard {
        op,
        accepted: Vec::new(),
    }))
}

/// The rows of the screen.
pub fn screen(app: &App) -> Vec<String> {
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

pub(super) const FILE1_DIFF: &str = "\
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
pub(super) fn commit_files_app() -> App {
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

pub(super) fn patch_status(app: &App, path: &str) -> FileInPatch {
    app.patch
        .as_ref()
        .map_or(FileInPatch::None, |patch| patch.file_status(path))
}

/// Refreshes `app` to find `commits`, the last the root, the first of each of `amended` having
/// been amended to the second.
pub(super) fn refresh_commits(
    app: &mut App,
    commits: &[&str],
    amended: &[(&str, &str)],
) -> Vec<Effect> {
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

/// Goes into the selected commit file's diff, rendered as `diff`, and gives its request.
pub(super) fn into_commit_file(app: &mut App, diff: &str) -> DiffRequest {
    let effects = key(app, "<enter>");
    assert!(app.main_focused(), "enter goes into the file's diff");
    let request = app
        .diffs
        .main()
        .shown()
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

pub(super) fn hint_names(app: &App) -> Vec<&str> {
    app.focused_hints().iter().map(|(hint, _)| *hint).collect()
}

/// The commits panel with `c1`'s `file1` in the patch.
pub(super) fn patched_app() -> App {
    let mut app = commits_panel(4);
    let mut patch = CustomPatch::new("c1".into(), true);
    patch.set_file("file1", true);
    app.patch = Some(patch);
    app
}

pub(super) fn file_rows(app: &App) -> Vec<String> {
    let tree = app.tree(app.focused_view()).map(|(tree, _)| tree.rows());
    tree.into_iter()
        .flatten()
        .map(|row| row.node.path().to_string())
        .collect()
}

/// The section, key and label of each item the keybindings menu shows.
pub(super) fn keybindings(app: &App) -> Vec<(&'static str, String, String)> {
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

#[test]
fn keeps_each_panels_selection_in_view_as_the_screen_shrinks() {
    let mut app = commits_panel(40);
    for _ in 0..8 {
        key(&mut app, "j");
    }
    key(&mut app, "2");
    app.update(Message::Resize {
        width: 120,
        height: 30,
    });
    assert!(shows_selection(&app, Panel::Commits));
}

fn shows_selection(app: &App, panel: Panel) -> bool {
    app.list(panel).is_some_and(|list| {
        (list.offset..list.offset + app.panel_height(panel)).contains(&list.selected)
    })
}

fn side_heights(app: &App) -> [u16; 5] {
    app.areas().side.map(|area| area.height)
}

#[test]
fn collapses_empty_panels_while_a_panel_shows_what_was_opened_in_it() {
    let mut app = app_reviewing(&[7]);
    let before = side_heights(&app);
    assert_eq!(before, [3, 11, 11, 11, 3], "a list of its own");

    key(&mut app, "<enter>");
    assert_eq!(app.view(Panel::Commits), View::ReviewCommits);
    assert_eq!(side_heights(&app), [3, 1, 29, 5, 1]);

    key(&mut app, "2");
    assert_eq!(
        side_heights(&app),
        [3, 15, 15, 5, 1],
        "the focused one opens"
    );
    key(&mut app, "5");
    assert_eq!(side_heights(&app), [3, 1, 15, 5, 15]);

    key(&mut app, "3");
    key(&mut app, "<esc>");
    assert_eq!(side_heights(&app), before);
}

#[test]
fn keeps_panels_with_something_to_show_open_beside_what_was_opened() {
    let mut app = app_with_review_files(&[]);
    snapshot(&mut app, vec![file(b" M", "a")]);
    let [_, files, _, _, stash] = side_heights(&app);
    assert_eq!((files, stash), (3, 1));
}

#[test]
fn fits_panels_to_their_rows_while_a_panel_shows_what_was_opened_in_it() {
    let mut app = commits_panel(40);
    app.panels.branches_mut().items = vec![branch("main", true), branch("lower", false)];
    assert_eq!(side_heights(&app), [3, 11, 11, 11, 3]);
    key(&mut app, "<enter>");
    let files = (0..40).map(|index| file(b"M ", &format!("f{index:02}")));
    files_read(&mut app, "c0", Ok(changes("c1", files.collect())));
    let fitted = side_heights(&app);
    assert_eq!(fitted, [3, 3, 4, 28, 1]);
    for panel in ["2", "3", "1"] {
        key(&mut app, panel);
        assert_eq!(side_heights(&app), fitted, "focus moves nothing");
    }
}

#[test]
fn gives_the_focused_panel_the_rows_it_needs_first() {
    let mut app = commits_panel(40);
    open_remote(&mut app);
    key(&mut app, "3");
    assert_eq!(side_heights(&app), [3, 3, 27, 5, 1]);
    key(&mut app, "4");
    assert_eq!(side_heights(&app), [3, 3, 5, 27, 1]);
    key(&mut app, "2");
    assert_eq!(side_heights(&app), [3, 3, 16, 16, 1], "it needs no more");
    app.panels.commits_mut().listed.items.truncate(5);
    key(&mut app, "4");
    assert_eq!(side_heights(&app), [3, 3, 24, 8, 1], "with room to drag");
}

#[test]
fn gives_what_was_opened_the_room_that_nothing_needs() {
    let app = commit_files_app();
    let [_, _, branches, commits, _] = side_heights(&app);
    assert_eq!((branches, commits), (1, 31));
}

#[test]
fn collapses_empty_panels_of_a_short_screen_further() {
    let mut app = app_with_review_files(&[]);
    app.update(Message::Resize {
        width: 120,
        height: 25,
    });
    assert_eq!(side_heights(&app), [3, 1, 16, 3, 1]);
}

#[test]
fn keeps_the_selection_in_view_as_an_empty_panel_opens() {
    let mut app = app_reviewing(&[7]);
    key(&mut app, "<enter>");
    let files = (0..40).map(|index| file(b"M ", &format!("f{index:02}")));
    app.update(Message::Core(Event::Review(
        ReviewEvent::ReviewFilesLoaded {
            range: (Some("start".into()), "head7".into()),
            files: Ok(files.collect()),
        },
    )));
    for _ in 0..12 {
        key(&mut app, "j");
    }
    key(&mut app, "4");
    let in_view = |app: &App| shows_selection(app, Panel::Branches);
    let changed: Vec<File> = (0..40)
        .map(|index| file(b" M", &format!("c{index:02}")))
        .collect();
    assert!(in_view(&app));
    snapshot(&mut app, changed.clone());
    assert_eq!(side_heights(&app), [3, 15, 15, 5, 1]);
    assert!(in_view(&app));

    snapshot(&mut app, vec![]);
    let inner = layout::inner(app.areas().panel(Panel::Branches));
    for _ in 0..10 {
        mouse(&mut app, Mouse::ScrollDown, inner.x, inner.y);
    }
    assert!(!in_view(&app));
    snapshot(&mut app, changed);
    assert!(!in_view(&app), "the wheel took it out of view");
}

#[test]
fn shows_a_stash_entrys_files_as_focus_leaves_them() {
    let mut app = commits_panel(40);
    app.panels.stash_mut().items = app_with_stash().panels.stash().items.clone();
    key(&mut app, "5");
    key(&mut app, "<enter>");
    let files = (0..40).map(|index| file(b"M ", &format!("f{index:02}")));
    files_read(&mut app, NEWEST_STASH, Ok(changes("c0", files.collect())));
    assert_eq!(app.view(Panel::Stash), View::CommitFiles);
    assert_eq!(side_heights(&app), [3, 3, 1, 5, 27]);
    key(&mut app, "2");
    assert_eq!(side_heights(&app), [3, 3, 1, 16, 16]);
    open_remote(&mut app);
    assert_eq!(side_heights(&app), [3, 3, 11, 11, 11]);
}

/// Shows 40 branches of a remote in the branches panel.
fn open_remote(app: &mut App) {
    app.panels.set_branches_tab(BranchesTab::Remotes);
    app.panels
        .set_remote_branches(Some(crate::panels::RemoteBranches {
            remote: "origin".into(),
            branches: (0..40)
                .map(|index| poorgit_git::RemoteBranch {
                    name: format!("b{index}"),
                    hash: "c0".into(),
                    timestamp: 0,
                })
                .collect::<Vec<_>>()
                .into(),
        }));
    assert_eq!(app.view(Panel::Branches), View::RemoteBranches);
}

#[test]
fn has_room_for_where_dragged_commits_go() {
    let mut app = commits_panel(5);
    app.repository.set_updates_refs(true);
    app.panels.branches_mut().items.push(Branch {
        hash: "c2".into(),
        ..branch("lower", false)
    });
    open_remote(&mut app);
    let before = side_heights(&app);
    let inner = layout::inner(app.areas().panel(Panel::Commits));
    mouse(&mut app, Mouse::Click, inner.x, inner.y);
    mouse(&mut app, Mouse::Drag, inner.x, inner.bottom() - 1);
    let rows = app.commit_rows(Panel::Commits).map_or(0, |rows| rows.len());
    assert_eq!(rows, 7, "a branch, and where they go");
    assert!(rows <= app.panel_height(Panel::Commits));
    assert_eq!(
        side_heights(&app),
        before,
        "nothing moves under the pointer"
    );
}
