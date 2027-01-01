use pretty_assertions::assert_eq;

use super::*;
use poorgit_config::Background;
use poorgit_core::{CommitsOf, DiffRequest, Event, RebaseOp, Source};
use poorgit_git::{DiffSide, Discards, Head, Operation, OperationStep, StashKind};

use crate::Config;
use crate::app::tests::{
    CONFLICTED, FILE1_DIFF, NEWEST_STASH, OLDER_STASH, app_on_branch, app_with, app_with_branches,
    app_with_reflog_and_tags, app_with_stash, app_with_worktrees, changes, commit_files_app,
    commits_panel, confirm_title, diff_request, discard, empty_app, empty_snapshot, file,
    files_read, files_row, git_commit, into_commit_file, key, key_at_once, labels_shown,
    listed_paths, menu_labels, merging_app, mouse, order_files, rebase_effect, refresh_during,
    render_request, rendered, renders, rows, shown_status, stash_effect, tracking, type_text,
};
use crate::app::{Message, Mouse};
use crate::panels::Focus;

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

#[test]
fn orders_the_files_again_on_every_refresh_and_keeps_the_selected_path() {
    let changed = || ["a", "b", "c"].map(|path| file(b" M", path)).to_vec();
    let asks = Effect::Core(Command::OrderUncommittedFiles);
    let ordered = |app: &mut App, paths: Result<[&str; 3], &str>| {
        app.update(Message::Core(Event::UncommittedFilesOrdered(
            paths
                .map(|paths| paths.map(String::from).to_vec())
                .map_err(str::to_owned),
        )))
    };
    let by_path = ["a", "b", "c"].map(String::from).to_vec();
    let (mut app, effects) = app_with(changed());
    order_files(&mut app);
    assert!(!effects.contains(&asks), "it opens as a tree");

    assert!(!key(&mut app, "`").contains(&asks), "a flat list");
    assert!(key(&mut app, "`").contains(&asks));
    assert_eq!(listed_paths(&app), (by_path.clone(), 0));
    assert_eq!(ordered(&mut app, Ok(["c", "b", "a"])), []);
    let by_order = ["c", "b", "a"].map(String::from).to_vec();
    assert_eq!(listed_paths(&app), (by_order.clone(), 2), "stays on a");

    assert!(refresh_during(&mut app, changed(), None).contains(&asks));
    assert!(!refresh_during(&mut app, changed(), None).contains(&asks));
    assert_eq!(ordered(&mut app, Err("no order")), [asks], "outdated");
    assert_eq!(app.notice.take().as_deref(), Some("no order"));
    assert_eq!(listed_paths(&app), (by_order, 2), "as it last was");
    ordered(&mut app, Ok(["b", "a", "c"]));
    let by_order = ["b", "a", "c"].map(String::from).to_vec();
    assert_eq!(listed_paths(&app), (by_order, 1));

    key(&mut app, "`");
    assert_eq!(app.panels.files().tree.layout(), Layout::Tree);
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
    assert_eq!(app.panels.files_list().selected, 2);
}

#[test]
fn drops_a_rendering_for_a_file_no_longer_selected() {
    let (mut app, effects) = app_with(vec![file(b" M", "a"), file(b" M", "b")]);
    let stale = render_request(&effects);
    key(&mut app, "j");
    rendered(&mut app, &stale, 0, rows(5, "a"), true);
    assert!(app.diffs.main().shown().is_none());
    assert!(
        app.diffs.main().pending_request().is_some(),
        "b's rendering is still awaited"
    );
}

#[test]
fn moves_between_panels() {
    let (mut app, _) = app_with(vec![]);
    key(&mut app, "l");
    assert_eq!(app.panels.focused(), Panel::Branches);
    key(&mut app, "5");
    key(&mut app, "l");
    assert_eq!(app.panels.focused(), Panel::Status, "wraps around");
    key(&mut app, "h");
    assert_eq!(app.panels.focused(), Panel::Stash);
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
        result: Ok(()),
    }));
    assert_eq!(
        app.panels.stash().list.selected,
        0,
        "the renamed entry is newest"
    );
}

#[test]
fn goes_to_the_files_once_a_stash_entry_is_applied() {
    let mut app = app_with_stash();
    key(&mut app, "5");
    let effects = app.update(Message::Core(Event::StashDone {
        op: StashOp::Pop(NEWEST_STASH.into()),
        result: Ok(()),
    }));
    assert_eq!(app.panels.focused(), Panel::Files);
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
        ("s", StashKind::Staged),
        ("u", StashKind::Unstaged),
        ("p", StashKind::Snapshot),
    ] {
        let (mut app, _) = app_with(vec![file(b"MM", "a")]);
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
fn has_git_ignore_a_file_asking_first_if_it_is_tracked() {
    let ignore = |path: &str, untrack, ignore_in| {
        Effect::Core(Command::Change(Change::Ignore {
            path: path.into(),
            untrack,
            ignore_in,
        }))
    };
    let files = vec![
        file(b"??", "new"),
        file(b" M", "old"),
        file(b" M", "src/old"),
        file(b"??", "src/zzz"),
    ];
    let (mut app, _) = app_with(files);
    app.panels
        .files_mut()
        .tree
        .set_status_filter(Some(StatusFilter::Untracked));
    let rows = |app: &App| -> Vec<String> {
        let rows = app.panels.files().tree.rows();
        (rows.iter().map(|row| row.node.path().to_string())).collect()
    };
    assert_eq!(rows(&app), [".", "new", "src", "src/zzz"]);
    assert_eq!(key(&mut app, "i"), []);
    assert_eq!(
        app.notice.as_deref(),
        Some("Cannot ignore the whole repository")
    );

    app.panels.files_list_mut().selected = 2;
    key(&mut app, "i");
    assert_eq!(key(&mut app, "e"), []);
    assert_eq!(confirm_title(&app), Some("Exclude tracked file"));
    assert_eq!(
        key(&mut app, "<enter>"),
        [ignore("src", true, IgnoreIn::Exclude)],
        "for the tracked file hidden in it"
    );

    app.panels.files_list_mut().selected = 1;
    key(&mut app, "i");
    assert_eq!(
        key(&mut app, "i"),
        [ignore("new", false, IgnoreIn::Gitignore)]
    );
}

#[test]
fn filters_the_files_by_status() {
    let (mut app, _) = app_with(vec![file(b"M ", "a"), file(b" M", "b"), file(b"??", "c")]);
    let shown = |app: &App| -> Vec<String> {
        let files = app.panels.files().tree.root().files();
        files.map(|file| file.path.to_string()).collect()
    };
    for (picked, files) in [
        ("s", vec!["a"]),
        ("u", vec!["b", "c"]),
        ("t", vec!["a", "b"]),
        ("T", vec!["c"]),
        ("r", vec!["a", "b", "c"]),
    ] {
        key(&mut app, "<ctrl+b>");
        key(&mut app, picked);
        assert_eq!(shown(&app), files, "{picked}");
    }
    key(&mut app, "<ctrl+b>");
    assert_eq!(
        labels_shown(&app),
        [
            "( ) Show only staged files",
            "( ) Show only unstaged files",
            "( ) Show only tracked files",
            "( ) Show only untracked files",
            "(•) No filter",
        ]
    );
}

#[test]
fn refuses_to_stash_only_untracked_files_without_including_them() {
    let (mut app, _) = app_with(vec![file(b"??", "new")]);
    key(&mut app, "s");
    assert_eq!(app.notice.as_deref(), Some("You have no files to stash"));
    assert_eq!(app.popups.shown(), None);
    key(&mut app, "S");
    key(&mut app, "s");
    assert_eq!(
        app.notice.as_deref(),
        Some("You have no tracked/staged files to stash")
    );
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

#[test]
fn switches_tabs_with_a_focused_panels_jump_key_once_set() {
    let mut config = Config::default();
    config.gui.switch_tabs_with_panel_jump_keys = true;
    let mut app = App::new("repo".into(), config, Background::Dark);
    app.update(Message::Core(Event::Refreshed(Ok(Box::new(
        empty_snapshot(Vec::new()),
    )))));
    assert_eq!(app.panels.focused(), Panel::Files);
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
        (app.panels.focused(), app.view(Panel::Files)),
        (Panel::Files, View::Worktrees),
        "jumping from another panel keeps its tab"
    );
    app.panels.set_focus(Focus::Pane(PaneId::Main));
    key(&mut app, "2");
    assert_eq!(
        (app.main_focused(), app.view(Panel::Files)),
        (false, View::Worktrees),
        "from the main view, it goes back to the panel"
    );
    key(&mut app, "5");
    key(&mut app, "5");
    assert_eq!(app.view(Panel::Stash), View::Stash, "which has no tabs");
}

/// The files panel of a repository with a submodule at `lib` and a linked worktree at `tree`.
fn app_with_repositories(files: Vec<File>) -> App {
    let mut app = app_with_worktrees();
    key(&mut app, "[");
    let mut worktrees = app.panels.worktrees().items.clone();
    worktrees[1].path = "/code/repo/tree".into();
    let snapshot = Snapshot {
        worktrees,
        submodules: app.panels.submodules().items.clone(),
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
    app.panels.files_mut().tree.set_status_filter(None);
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
    app.panels.worktrees_mut().items = with_submodule.panels.worktrees().items.clone();
    app.panels.submodules_mut().items = with_submodule.panels.submodules().items.clone();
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
        app.panels.files_mut().tree.set_status_filter(None);
        app.panels.files_list_mut().selected = 0;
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
            result: Err(LossFailure::Losing(losses.clone())),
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
        let result = Err(LossFailure::Losing(vec![DiscardLoss::History(
            "nested".into(),
        )]));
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
    app.repository.set_head(Some(Head::Branch("other".into())));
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
    let rows = app.panels.files().tree.rows();
    rows[app.panels.files_list().selected_range()]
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
    app.panels.files_mut().tree.set_status_filter(None);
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

    let would_lose = Err(LossFailure::Losing(vec![DiscardLoss::Changes(
        "dir/sub/b".into(),
    )]));
    app.update(Message::Core(Event::Discarded {
        op: op.clone(),
        result: would_lose,
    }));
    key(&mut app, "<esc>");
    assert!(
        app.panels.files_list().selects_several(),
        "answering no keeps it"
    );
    let discarded = |op: &DiscardOp| {
        Message::Core(Event::Discarded {
            op: op.clone(),
            result: Ok(()),
        })
    };
    app.update(discarded(&DiscardOp::Worktree("/code/linked".into())));
    key(&mut app, "j");
    key(&mut app, "j");
    app.update(discarded(&op));
    assert!(app.panels.files_list().selects_several(), "another range");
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
        *app.panels.files_list_mut() = ListState::default();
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
    assert!(!app.panels.files_list().selects_several(), "collapsed");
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
        app.panels
            .files()
            .tree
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
    assert!((app.diffs.merge()).is_some_and(|merge| merge.picker().has_conflicts()));
    app.update(Message::Core(Event::ConflictsLoaded {
        path: "a".into(),
        result: Ok(CONFLICTED.into()),
    }));
    assert!(
        app.diffs.is_unmarked("a"),
        "7-character markers aren't this file's, and it shows as resolved"
    );
}

#[test]
fn shows_a_conflicted_files_conflicts_and_resolves_them_a_hunk_at_a_time() {
    let mut app = merging_app();
    assert_eq!(app.pane_title(PaneId::Main), "Merge conflicts");
    assert!(!app.shows(PaneId::Secondary));
    key(&mut app, "<enter>");
    assert!(app.main_focused(), "enter goes into the conflicts");
    key(&mut app, "<down>");
    let pick = app.diffs.merge().map(|merge| merge.picker().pick());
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
        !app.main_focused(),
        "the last conflict resolved goes back to the files"
    );
}

#[test]
fn scrolls_conflicts_sideways_until_they_are_left() {
    let mut app = merging_app();
    let left = |app: &App| app.diffs.merge().map(|merge| merge.left());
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
    assert_eq!(app.diffs.merge(), None);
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
    app.panels.worktrees_mut().items = vec![Worktree {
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
    app.panels.worktrees_mut().items[0].missing = true;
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
    app.diffs.main_mut().start_selection(None);
    assert_eq!(key(&mut app, "e"), []);
}
