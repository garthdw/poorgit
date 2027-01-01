use poorgit_core::{AfterSquashMerge, AmendContent};
use pretty_assertions::assert_eq;

use super::*;
use poorgit_core::{BranchOp, CheckoutOp, DiscardOp, Event, MergePlan, Snapshot, SyncOp};
use poorgit_diff::CustomPatch;
use poorgit_git::{
    Branch, CommitStatus, DiffSide, Discards, FastForwardPreference, Head, MergeVariant, MoveTo,
    Operation, Remote, Reset, TodoTarget, UpstreamStatus,
};

use crate::Config;
use crate::app::tests::{
    above, answer, app_with, app_with_branches, app_with_commits, app_with_reflog_and_tags,
    app_with_worktrees, below, branch, branch_not_found, changes, commit_effect,
    commit_file_render, commit_files_app, commit_popup, commit_render, commits_panel,
    configured_app, confirm_title, conflicts, diff_app, diff_request, discard, edit, empty_app,
    empty_snapshot, file, files_read, git_commit, key, key_with_heads, labels_shown, menu_labels,
    merge_planned, merging_app, message_read, mouse, patched_app, queue_changed, rebase_effect,
    rebasing, rebasing_app, refresh_commits, refresh_during, rendered, renders, rows, screen,
    shown_status, stopped_at, type_text, without_heads,
};
use crate::app::{AMENDING, Message, Mouse};
use crate::keybindings::Key;
use crate::pane::PaneId;
use crate::panels::FilesTab;
use crate::status::Item;
use crate::task::{Going, OpenOn, Opening};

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

fn typed_message(app: &App) -> Option<(String, String)> {
    commit_popup(app).map(CommitMessage::message)
}

#[test]
fn goes_back_to_the_commit_message_from_its_menu() {
    let (mut app, _) = app_with(vec![file(b"M ", "a")]);
    key(&mut app, "c");
    type_text(&mut app, "Fix it");
    key(&mut app, "<ctrl+o>");
    assert_eq!(
        labels_shown(&app),
        [
            "Open in editor",
            "Add co-author",
            "Copy commit message to clipboard",
            "Paste commit message from clipboard",
            "Clear commit message",
        ]
    );
    key(&mut app, "<esc>");
    let typed = |description: &str| Some(("Fix it".to_owned(), description.to_owned()));
    assert_eq!(typed_message(&app), typed(""));

    key(&mut app, "<ctrl+o>");
    key(&mut app, "c");
    key(&mut app, "<esc>");
    assert_eq!(typed_message(&app), typed(""));

    for author in ["Ada <ada@example.com>", "Bo <bo@example.com>"] {
        key(&mut app, "<ctrl+o>");
        key(&mut app, "c");
        type_text(&mut app, author);
        key(&mut app, "<enter>");
    }
    let authors = "Co-authored-by: Ada <ada@example.com>\nCo-authored-by: Bo <bo@example.com>";
    assert_eq!(typed_message(&app), typed(authors));

    key(&mut app, "<ctrl+o>");
    assert_eq!(
        key(&mut app, "C"),
        [Effect::Copy {
            text: format!("Fix it\n\n{authors}"),
            what: "Commit message".into(),
        }]
    );
    key(&mut app, "<ctrl+o>");
    key(&mut app, "d");
    assert_eq!(typed_message(&app), Some(Default::default()));
}

#[test]
fn asks_before_pasting_over_a_commit_message() {
    let (mut app, _) = app_with(vec![file(b"M ", "a")]);
    key(&mut app, "c");
    let paste = |app: &mut App, text: &str| {
        key(app, "<ctrl+o>");
        assert_eq!(key(app, "V"), [Effect::ReadClipboard]);
        app.update(Message::ClipboardRead(Ok(text.into())));
    };
    paste(&mut app, "\n");
    assert_eq!(typed_message(&app), Some(Default::default()));
    paste(&mut app, "One\n\nWhy\n");
    let one = Some(("One".to_owned(), "Why".to_owned()));
    assert_eq!(typed_message(&app), one);

    paste(&mut app, "Two");
    assert_eq!(confirm_title(&app), Some(PASTE_MESSAGE));
    key(&mut app, "<esc>");
    assert_eq!(typed_message(&app), one);
    paste(&mut app, "Two");
    key(&mut app, "<enter>");
    assert_eq!(typed_message(&app), Some(("Two".into(), String::new())));

    key(&mut app, "<esc>");
    app.update(Message::ClipboardRead(Ok("late".into())));
    assert_eq!(app.popups.shown(), None);
}

#[test]
fn goes_on_with_a_typed_message_in_the_editor() {
    let (mut app, _) = app_with(vec![file(b"M ", "a")]);
    key(&mut app, "w");
    type_text(&mut app, ": fix it");
    key(&mut app, "<ctrl+o>");
    let op = CommitOp::InEditor {
        message: Some("WIP: fix it".into()),
        skip_hooks: true,
    };
    assert_eq!(
        key(&mut app, "e"),
        [Effect::Core(Command::Change(Change::Commit(op.clone())))]
    );
    app.update(Message::Core(Event::Committed {
        op,
        result: Err("no message".into()),
    }));
    key(&mut app, "<esc>");
    key(&mut app, "c");
    let kept = ("WIP: fix it".into(), String::new());
    assert_eq!(typed_message(&app), Some(kept));
}

#[test]
fn rewords_in_the_editor_from_a_typed_message() {
    let mut app = commits_panel(2);
    key(&mut app, "r");
    message_read(&mut app, "c0", "Old\n\nbody\n");
    key(&mut app, "<ctrl+o>");
    let op = RebaseOp::RewordInEditor {
        hash: "c0".into(),
        message: Some("Old\n\nbody".into()),
    };
    assert_eq!(key(&mut app, "e"), rebase_effect(op.clone()));
    app.update(Message::Core(Event::Rebased {
        op,
        result: Err(RebaseFailure::Failed("no message".into())),
    }));
    key(&mut app, "<esc>");
    assert_eq!(typed_message(&app), Some(("Old".into(), "body".into())));

    key(&mut app, "<esc>");
    key(&mut app, "T");
    key(&mut app, "<ctrl+o>");
    key(&mut app, "e");
    assert_eq!(
        app.notice.as_deref(),
        Some("This command doesn't support switching to the editor")
    );
    assert!(commit_popup(&app).is_some(), "the tag's");
}

#[test]
fn selects_the_commit_that_the_changes_belong_to() {
    let found = |has_additions, is_staged, hash: &str| {
        Message::Core(Event::FixupBaseFound(Ok(FixupBase {
            hash: hash.into(),
            is_staged,
            has_additions,
        })))
    };
    let stages =
        |effects: &[Effect]| effects.contains(&Effect::Core(Command::Change(Change::StageAll)));
    let mut app = commits_panel(3);
    key(&mut app, "]");
    key(&mut app, "2");
    assert_eq!(
        key(&mut app, "<ctrl+f>"),
        [Effect::Core(Command::FindFixupBase)]
    );
    let effects = app.update(found(false, true, "c1"));
    assert!(!stages(&effects));
    assert_eq!(app.focused_view(), View::Commits);
    assert_eq!(app.panels.commits().listed.list.selected, 1);

    key(&mut app, "2");
    app.update(found(true, false, "c2"));
    assert_eq!(confirm_title(&app), Some(FIND_FIXUP_BASE));
    assert_eq!(app.panels.focused(), Panel::Files);
    app.popups.read_all();
    assert!(stages(&key(&mut app, "<enter>")));
    assert_eq!(app.panels.focused(), Panel::Commits);
    assert_eq!(app.panels.commits().listed.list.selected, 2);

    app.update(found(false, false, "older"));
    assert!(matches!(
        app.popups.shown(),
        Some(Popup::Alert { message, .. }) if message == NOT_LISTED
    ));
}

#[test]
fn opens_a_commit_in_the_browser() {
    let mut app = commits_panel(2);
    assert_eq!(key(&mut app, "o"), []);
    assert_eq!(
        app.notice.as_deref(),
        Some("A remote named 'origin' does not exist")
    );
    app.panels.remotes_mut().items = vec![Remote {
        name: "origin".into(),
        url: "git@github.com:me/repo.git".into(),
        branches: Vec::new(),
    }];
    assert_eq!(
        key(&mut app, "o"),
        [Effect::OpenLink(
            "https://github.com/me/repo/commit/c0".into()
        )]
    );
}

#[test]
fn changes_how_commits_are_listed() {
    let mut app = commits_panel(2);
    // The items have no keys of their own.
    let pick = |app: &mut App, keys: &[&str]| {
        key(app, "<ctrl+l>");
        for label in keys {
            key(app, label);
        }
        key(app, "<enter>")
    };
    let log = Log {
        order: LogOrder::DateOrder,
        ..Log::default()
    };
    assert_eq!(
        pick(&mut app, &["j", "j", "<enter>", "j"]),
        [Effect::Core(Command::SetLog(log))]
    );
    pick(&mut app, &["j", "j"]);
    assert_eq!(
        labels_shown(&app),
        [
            "( ) topological (topo-order)",
            "(•) date-order",
            "( ) author-date-order",
            "( ) default",
        ]
    );
    key(&mut app, "<esc>");

    assert!(app.commit_line_options().shows_graph);
    assert_eq!(
        pick(&mut app, &["j", "<enter>", "j", "j"]),
        [],
        "only drawn differently"
    );
    assert!(!app.commit_line_options().shows_graph);
    app.panels.set_screen_mode(ScreenMode::Half);
    assert!(app.commit_line_options().shows_graph);

    app.panels.commits_mut().limit = Some(300);
    let log = Log {
        show_whole_graph: true,
        show_graph: ShowGraph::WhenMaximised,
        ..log
    };
    assert_eq!(
        pick(&mut app, &[]),
        [
            Effect::Core(Command::SetLog(log)),
            Effect::Core(Command::LoadAllCommits)
        ]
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

#[test]
fn answers_the_question_that_a_popup_asks() {
    let mut app = app_with_branches();
    assert_eq!(app.update(branch_not_found()), [Effect::GiveTimeToRead(1)]);
    app.update(Message::PopupRead(1));
    assert_eq!(key(&mut app, "x"), [], "still asked");
    let base = app.panels.branches().selected().and_then(Branch::revision);
    let create = Change::Branch(BranchOp::Checkout(CheckoutOp::Create {
        name: "new".into(),
        base,
    }));
    assert_eq!(key(&mut app, "<enter>"), [answer(Some(create))]);
    assert_eq!(key(&mut app, "<esc>"), [], "answered once");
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
    assert!(app.main_focused());
    assert_eq!(
        key(&mut app, "C"),
        [Effect::Core(Command::Change(Change::Commit(
            CommitOp::InEditor {
                message: None,
                skip_hooks: false,
            }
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
        commits: app.panels.commits().listed.items.clone().into(),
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
    assert!(app.main_focused());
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
        app.panels.commits().listed.list.selected
    };
    let height = app.panel_height(Panel::Commits);
    assert_eq!(selected(&mut app, "."), height - 1);
    assert_eq!(selected(&mut app, ","), 0);
    assert_eq!(selected(&mut app, "<end>"), 99);
    assert_eq!(selected(&mut app, "<home>"), 0);
    key(&mut app, "v");
    key(&mut app, ">");
    assert_eq!(app.panels.commits().listed.list.selected_range(), 0..=99);
    key(&mut app, "<");
    assert_eq!(app.panels.commits().listed.list.selected_range(), 0..=0);
}

#[test]
fn reads_every_commit_from_the_bottom_of_those_read() {
    let mut app = app_with_commits(300, Some(300));
    key(&mut app, "4");
    assert!(key(&mut app, ">").contains(&Effect::Core(Command::LoadAllCommits)));
    assert_eq!(app.panels.commits().listed.list.selected, 299);
}

#[test]
fn stops_at_the_end_of_the_branch_before_the_bottom() {
    let mut app = app_with_commits(5, None);
    for commit in &mut app.panels.commits_mut().listed.items[3..] {
        commit.status = CommitStatus::Merged;
    }
    key(&mut app, "4");
    key(&mut app, ">");
    assert_eq!(app.panels.commits().listed.list.selected, 2);
    key(&mut app, ">");
    assert_eq!(app.panels.commits().listed.list.selected, 4);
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
    assert_eq!(app.panels.commits().listed.list.selected, 250);
    let stale: Vec<GitCommit> = (0..300)
        .map(|index| git_commit(&format!("s{index}"), &[]))
        .collect();
    app.update(Message::Core(Event::Refreshed(Ok(Box::new(Snapshot {
        commits: stale.into(),
        ..empty_snapshot(vec![])
    })))));
    assert_eq!(
        app.panels
            .commits()
            .listed
            .items
            .first()
            .map(|commit| commit.hash.as_str()),
        Some("c0"),
        "a limited refresh started before asking for all is ignored"
    );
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
            hash: "c1".into(),
            since: None,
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
    assert!(app.panels.commit_files().is_none());
    assert_eq!(app.panel_title(Panel::Commits), "Commits");
    assert_eq!(
        commit_file_render(&effects),
        Some((String::new(), Source::Commit("c1".into()))),
        "back to the commit's patch"
    );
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
    app.stop_in(Operation::Rebase);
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
        app.panels
            .files_mut()
            .tree
            .set_files(vec![file(status, "file")]);
        key(&mut app, "<c-p>");
        key(&mut app, "i");
        let title = asks.then_some("Must stash");
        assert_eq!(confirm_title(&app), title, "{status:?}");
    }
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
        stop: Some(stopped_at(Operation::Rebase)),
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
fn escape_resets_what_is_under_way_one_at_a_time() {
    let mut app = patched_app();
    key(&mut app, "B");
    key(&mut app, "C");
    app.stop_in(Operation::Rebase);
    for (hint, mode) in [
        ("Reset custom patch", Mode::Patch),
        ("Cancel marked base commit", Mode::MarkedBase),
        ("Reset copied commits", Mode::Copied),
    ] {
        assert_eq!((app.escape_hint(), app.mode()), (Some(hint), Some(mode)));
        key(&mut app, "<esc>");
    }
    assert_eq!(app.patch, None);
    assert_eq!(app.mode(), Some(Mode::Stopped(Operation::Rebase)));
}

#[test]
fn escape_leaves_a_range_before_it_resets_a_patch() {
    let mut app = patched_app();
    key(&mut app, "v");
    key(&mut app, "<esc>");
    assert!(app.patch.is_some());
    key(&mut app, "<esc>");
    assert_eq!(app.patch, None);
}

#[test]
fn escape_asks_before_it_aborts() {
    let mut app = commits_panel(3);
    app.panels.files_mut().tree.set_files(Vec::new());
    app.stop_in(Operation::CherryPick);
    assert_eq!(app.escape_hint(), Some("Abort the cherry-pick"));
    assert_eq!(key(&mut app, "<esc>"), []);
    assert!(matches!(
        app.popups.shown(),
        Some(Popup::Confirm { title, prompt, .. })
            if title == "Abort the cherry-pick"
                && prompt == "Are you sure you want to abort the cherry-pick?"
    ));
    assert_eq!(key(&mut app, "<esc>"), []);
    assert_eq!(app.popups.shown(), None);
    key(&mut app, "<esc>");
    assert_eq!(
        key(&mut app, "<enter>"),
        rebase_effect(RebaseOp::Step(Operation::CherryPick, OperationStep::Abort))
    );
}

#[test]
fn escape_asks_once_about_an_abort_that_discards_changes() {
    let mut app = commits_panel(3);
    app.stop_in(Operation::Merge);
    let both = file(b"MM", "both");
    app.panels.files_mut().tree.set_files(vec![both.clone()]);
    key(&mut app, "<esc>");
    assert!(matches!(
        app.popups.shown(),
        Some(Popup::Confirm { prompt, .. }) if prompt.ends_with("- both")
    ));
    assert_eq!(
        key(&mut app, "<enter>"),
        rebase_effect(RebaseOp::DiscardAndAbort {
            operation: Operation::Merge,
            files: vec![both],
        })
    );
}

#[test]
fn offers_no_abort_of_a_rebase_that_still_runs() {
    let mut app = commits_panel(3);
    app.stop_in(Operation::Rebase);
    let rebase = || Change::Rebase {
        op: RebaseOp::EditBranch,
        accepted: Vec::new(),
        head: None,
    };
    for (running, waiting) in [(vec![rebase()], vec![]), (vec![], vec![rebase()])] {
        app.update(queue_changed(running, waiting));
        assert_eq!((app.mode(), app.escape_hint()), (None, None));
    }
    app.update(queue_changed(vec![Change::StageAll], vec![]));
    assert_eq!(app.mode(), Some(Mode::Stopped(Operation::Rebase)));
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
            after: AfterSquashMerge::Commit,
        })
    );
}

#[test]
fn switches_to_and_removes_worktrees_but_not_the_main_or_current_one() {
    let mut app = app_with_worktrees();
    assert_eq!(app.panels.files_tab(), FilesTab::Worktrees);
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
        result: Ok(()),
    }));
    assert_eq!(app.operation_on(&linked), None);
}

fn move_commits(hashes: &[&str], to: MoveTo, down: bool, by: isize) -> RebaseOp {
    RebaseOp::Move {
        hashes: hashes.iter().map(|&hash| hash.into()).collect(),
        to,
        down,
        by,
    }
}

fn todo_change(hash: &str, command: TodoCommand, flag: &str) -> TodoChange {
    TodoChange {
        hash: hash.into(),
        command,
        flag: flag.into(),
    }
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
    app.panels.commits_mut().listed.items[0]
        .parents
        .push("other".into());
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
    app.stop_in(Operation::CherryPick);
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
    app.panels.branches_mut().items = vec![Branch {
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
    app.stop_in(Operation::Rebase);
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
    app.stop_in(Operation::Merge);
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
    assert_eq!(app.panels.focused(), Panel::Files);
    assert_eq!(app.popups.shown(), None);

    app.update(Message::Core(Event::Rebased {
        op: RebaseOp::ChangeTodos(Vec::new()),
        result: Err(RebaseFailure::Failed("fatal: no".into())),
    }));
    assert!(
        matches!(app.popups.shown(), Some(Popup::Alert { message, .. }) if message == "fatal: no")
    );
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
    let go_on = rebase_effect(RebaseOp::StageAndContinue {
        stop: stopped_at(Operation::Rebase),
        stage: Vec::new(),
    });
    let mut app = commits_panel(3);
    app.update(Message::Core(Event::Rebased {
        op: RebaseOp::Step(Operation::Rebase, OperationStep::Continue),
        result: conflicts(Operation::Merge),
    }));
    refresh_during(&mut app, vec![file(b"UU", "a")], Some(Operation::Merge));
    key(&mut app, "a");
    app.update(Message::Core(Event::Refreshed(Ok(Box::new(Snapshot {
        stop: Some(stopped_at(Operation::Rebase)),
        aborted_merge: Some("Merge branch 'topic'".into()),
        ..empty_snapshot(Vec::new())
    })))));
    app.update(Message::Core(Event::ConflictsResolved(stopped_at(
        Operation::Rebase,
    ))));
    assert!(warns(&app));
    key(&mut app, "<esc>");
    key(&mut app, "m");
    assert_eq!(key(&mut app, "c"), []);
    assert!(warns(&app), "later, from the options menu");
    assert_eq!(key(&mut app, "<enter>"), go_on);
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
        let checked_out = app.repository.head().cloned();
        app.repository.set_head(Some(Head::Branch("other".into())));
        app.popups.read_all();
        key(&mut app, "<esc>");
        is_back(&app, "another checkout");
        app.repository.set_head(checked_out);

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
        app.panels.commits_mut().listed.items.drain(..2);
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
        let mut newer = app.panels.commits().listed.items[0].clone();
        newer.hash = "newer".into();
        app.panels.commits_mut().listed.items.insert(0, newer);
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
    let reword = reword_in_editor("c1");
    for (label, op) in [("A", amend), ("R", reword)] {
        let mut app = commits_panel(3);
        key(&mut app, "j");
        key(&mut app, label);
        let mut newer = app.panels.commits().listed.items[0].clone();
        newer.hash = "newer".into();
        app.panels.commits_mut().listed.items.insert(0, newer);
        assert_eq!(key(&mut app, "<enter>"), rebase_effect(op));
    }
}

fn reword_in_editor(hash: &str) -> RebaseOp {
    RebaseOp::RewordInEditor {
        hash: hash.into(),
        message: None,
    }
}

#[test]
fn rewords_in_the_editor_once_confirmed() {
    let mut app = commits_panel(3);
    key(&mut app, "R");
    assert_eq!(confirm_title(&app), Some("Reword in editor"));
    assert_eq!(
        key(&mut app, "<enter>"),
        rebase_effect(reword_in_editor("c0"))
    );
    key(&mut app, "j");
    key(&mut app, "R");
    assert_eq!(
        key(&mut app, "<enter>"),
        rebase_effect(reword_in_editor("c1"))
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
        app.panels.commits().listed.list.selected,
        2,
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
    app.panels.commits_mut().listed.items[0]
        .parents
        .push("other".into());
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
    assert_eq!(app.panels.commits().listed.list.selected, 0);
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
    assert_eq!(app.panels.commits().listed.list.selected, 2);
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
    assert_eq!(app.panels.commits().listed.list.selected_range(), 0..=1);
    key(&mut app, "<esc>");
    assert_eq!(
        app.panels.commits().listed.list.selected_range(),
        1..=1,
        "escape ends it"
    );
    key(&mut app, "<s-down>");
    key(&mut app, "<s-down>");
    assert_eq!(app.panels.commits().listed.list.selected_range(), 1..=3);
    key(&mut app, "k");
    assert_eq!(
        app.panels.commits().listed.list.selected_range(),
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
            app.panels.commits().listed.list.selected,
            app.panels.commits().listed.list.range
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
    app.panels.commits_mut().listed.items[2]
        .parents
        .push("other".into());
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
    app.repository.set_updates_refs(true);
    app.panels.branches_mut().items.push(Branch {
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
        app.panels.commits().listed.list.selects_several(),
        "pressing keeps it"
    );
    on_commit_row(&mut app, Mouse::Release, 0);
    assert_eq!(app.panels.commits().listed.list.selected_range(), 0..=0);
    on_commit_row(&mut app, Mouse::Click, 2);
    assert_eq!(
        app.commit_rows(Panel::Commits),
        None,
        "elsewhere, a click as ever"
    );
    assert_eq!(app.panels.commits().listed.list.selected, 2);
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
    assert_eq!(app.panels.commits().listed.list.selected, 0);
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
    assert_eq!(app.panels.commits().listed.list.offset, 1);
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
    app.repository.set_updates_refs(false);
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
        app.panels.commits().listed.list.selected_range(),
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
    assert_eq!(app.panels.commits().listed.list.selected_range(), 0..=1);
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
        app.panels.commits().listed.list.selected_range(),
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
            content: AmendContent::MessageOnly,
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
    app.panels.commits_mut().listed.items[2].status = CommitStatus::Merged;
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
    if let Some(todo) = &mut app.panels.commits_mut().listed.items[1].action {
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
    app.panels.commits_mut().listed.items[2].status = CommitStatus::Merged;
    assert_eq!(key(&mut app, "i"), rebase_effect(RebaseOp::EditBranch));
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
        stop: stopped_at(Operation::Merge),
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
    app.update(Message::Core(Event::ConflictsResolved(stopped_at(
        Operation::Rebase,
    ))));
    assert!(matches!(
        app.popups.shown(),
        Some(Popup::Confirm { prompt, .. })
            if prompt == "All merge conflicts resolved. Continue the rebase?"
    ));
    assert_eq!(
        key(&mut app, "<enter>"),
        [Effect::Core(Command::FindUnstaged(stopped_at(
            Operation::Rebase
        )))]
    );
    let found = |files: &[&str]| {
        Message::Core(Event::UnstagedFound {
            stop: stopped_at(Operation::Rebase),
            result: Ok(files.iter().map(|&file| file.into()).collect()),
        })
    };
    assert_eq!(
        app.update(found(&[])),
        rebase_effect(RebaseOp::StageAndContinue {
            stop: stopped_at(Operation::Rebase),
            stage: Vec::new(),
        })
    );
    app.update(found(&["a"]));
    assert_eq!(
        key(&mut app, "<enter>"),
        rebase_effect(RebaseOp::StageAndContinue {
            stop: stopped_at(Operation::Rebase),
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
            app.update(Message::Core(Event::ConflictsResolved(stopped_at(
                Operation::Merge,
            ))));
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
fn stops_offering_to_continue_a_rebase_continued_to_another_stop() {
    let mut app = merging_app();
    refresh_during(&mut app, vec![file(b"M ", "a")], Some(Operation::Rebase));
    app.update(Message::Core(Event::ConflictsResolved(stopped_at(
        Operation::Rebase,
    ))));
    assert_eq!(confirm_title(&app), Some("Continue"));
    app.update(Message::Core(Event::Refreshed(Ok(Box::new(Snapshot {
        stop: Some(Stop {
            at: "edit".into(),
            ..stopped_at(Operation::Rebase)
        }),
        ..empty_snapshot(vec![file(b" M", "a")])
    })))));
    assert_eq!(app.popups.shown(), None);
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
        app.repository.set_aborted_merge("Merge branch 'topic'");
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

#[test]
fn shows_the_files_of_a_commit_as_it_is_once_rewritten() {
    let mut app = commit_files_app();
    let amended = [("c1", "new1")];
    let effects = refresh_commits(&mut app, &["new0", "moved", "new1", "c2"], &amended);
    let reload = Effect::Core(Command::LoadCommitFiles {
        id: 2,
        hash: "new1".into(),
        since: None,
    });
    assert!(effects.contains(&reload), "{effects:?}");
    let files = || Ok(changes("c2", vec![file(b"M ", "file2")]));
    files_read(&mut app, "new1", files());
    let shown = |app: &App| {
        app.panels
            .commit_files()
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
