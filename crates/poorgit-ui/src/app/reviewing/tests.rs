use poorgit_core::{AgentEvent, ReviewEvent};
use pretty_assertions::assert_eq;

use super::*;
use poorgit_config::Background;
use poorgit_core::{DiffRequest, Event, Snapshot, Source};
use poorgit_git::bstr::BString;
use poorgit_git::{Operation, ReflogEntry};
use poorgit_hosting::pull_request::{
    MergeMessage, MergeOffer, MergedBase, Remark, RemarkKind, Stack, StackEntry, StackMember,
    StackTop, ThreadState, Threads, ViewedState,
};

use crate::Config;
use crate::app::tests::{
    UNVIEWED, alert_message, app_loading_reviews, app_reviewing, app_with, app_with_commits,
    app_with_pull_requests, app_with_review_files, changes, comment, confirm_title, empty_snapshot,
    fetch_review_commits, file, files_read, forty_hunks, from_start, git_commit, hint_names,
    hosted_remotes, key, key_repeat, listed_paths, load_reviews, marks, menu_labels, menu_title,
    order_files, pending_request, plain_rows, render_into, rendered, review_commits,
    review_commits_fetched, review_diff, review_files_loaded, review_source, reviewable,
    reviews_loaded, selected, selected_review_path, sent, shown_status, text_box, text_rows,
    type_text, viewed_loaded,
};
use crate::app::{Action, DiffAction, FileAction, Message, PullRequestAction, ReviewAction};
use crate::layout;
use crate::panels::Focus;
use crate::search::Searched;

#[test]
fn says_why_a_pull_requests_commits_cannot_be_fetched_and_tries_again_once_asked_to() {
    let mut app = app_loading_reviews();
    load_reviews(&mut app, &[7, 6]);
    assert_eq!(review_commits_fetched(&mut app, 7, Err("no network")), []);
    assert_eq!(app.notice.as_deref(), Some("no network"));
    assert!(!app.diffs.main().is_loading() && app.diffs.main().shown().is_none());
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
            Effect::Core(Command::Review(ReviewCommand::LoadReviews))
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
            [Effect::Core(Command::Review(ReviewCommand::LoadReviews)), Effect::Core(Command::Review(ReviewCommand::FetchReviewCommits { commits, .. }))]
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
        let selected = app.reviews.list().selected();
        selected.map(|it| it.summary.number)
    };
    assert_eq!(selected(&app), Some(6));
    app.update(Message::Core(Event::Review(ReviewEvent::ReviewsLoaded(
        Err("no network".into()),
    ))));
    assert_eq!(app.notice.as_deref(), Some("no network"));
    assert_eq!(selected(&app), Some(6), "the last ones loaded stay");
}

#[test]
fn shows_the_pull_requests_cached_while_they_are_loaded() {
    let mut app = app_loading_reviews();
    let cached = reviews::Loaded {
        remote: "upstream".into(),
        pull_requests: vec![reviewable(&app, 7), reviewable(&app, 6)],
    };
    let effects = app.update(Message::Core(Event::Review(ReviewEvent::ReviewsCached(
        cached,
    ))));
    assert_eq!(
        effects,
        [
            fetch_review_commits(7),
            Effect::Core(Command::Review(ReviewCommand::LoadReviewThreads(Box::new(
                reviewable(&app, 7)
            ))))
        ]
    );
    assert!(!app.reviews.awaits_list());
    assert!(
        app.reviews.list().items.len() == 2 && !app.reviews.start_listing(false),
        "still loading"
    );
    key(&mut app, "j");
    load_reviews(&mut app, &[8, 7, 6]);
    let selected = app.reviews.list().selected().map(|it| it.summary.number);
    assert_eq!(selected, Some(6), "what is selected stays so");
}

#[test]
fn finds_the_files_that_conflict_once_the_commits_are_fetched() {
    let mut app = app_loading_reviews();
    let conflicting = |app: &App, number| Reviewable {
        conflicts: Some(true),
        ..reviewable(app, number)
    };
    let listed = vec![conflicting(&app, 7), conflicting(&app, 6)];
    reviews_loaded(&mut app, listed);
    let tips = |number| reviews::Commits {
        base: "tip".into(),
        ..review_commits(number)
    };
    let load = |number| {
        Effect::Core(Command::Review(ReviewCommand::LoadReviewConflicts(tips(
            number,
        ))))
    };
    let effects = review_commits_fetched(&mut app, 7, Ok("start"));
    assert!(effects.contains(&load(7)), "{effects:?}");

    let fetch = Effect::Core(Command::Review(ReviewCommand::FetchReviewCommits {
        commits: review_commits(6),
        base_tip: Some("tip".into()),
    }));
    let effects = key(&mut app, "j");
    assert!(!effects.contains(&fetch), "one at a time: {effects:?}");
    let effects = app.update(Message::Core(Event::Review(
        ReviewEvent::ReviewConflictsLoaded {
            tips: tips(7),
            files: Err("offline".into()),
        },
    )));
    assert_eq!(effects, [fetch]);
    assert_eq!(app.notice.as_deref(), Some("offline"));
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
        assert!(matches!(
            &effects[..],
            [Effect::Core(Command::Review(ReviewCommand::LoadReviews))]
        ));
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
fn lists_new_pull_requests_after_a_background_fetch() {
    let mut app = app_reviewing(&[7, 6]);
    key(&mut app, "j");
    let effects = app.update(Message::Core(Event::FetchedInBackground));
    assert!(matches!(
        &effects[..],
        [Effect::Core(Command::Review(ReviewCommand::LoadReviews))]
    ));
    assert_eq!(shown_status(&app), None, "nobody asked for it");
    load_reviews(&mut app, &[8, 7, 6]);
    let selected = app.reviews.list().selected();
    assert_eq!(selected.map(|it| it.summary.number), Some(6));
    assert_eq!(app.reviews.list().items.len(), 3);
}

#[test]
fn lists_new_pull_requests_on_going_back_to_the_list() {
    let reload = Effect::Core(Command::Review(ReviewCommand::LoadReviews));
    for panel in ["3", "4"] {
        let mut app = app_with_review_files(&[]);
        key(&mut app, panel);
        let effects = key(&mut app, "<esc>");
        assert_eq!(app.view(Panel::Branches), View::PullRequests);
        assert!(effects.contains(&reload), "{effects:?}");
        assert_eq!(shown_status(&app), None, "nobody asked for it");

        key(&mut app, "3");
        key(&mut app, "<enter>");
        let effects = key(&mut app, "<esc>");
        assert!(!effects.contains(&reload), "it is still being loaded");
        load_reviews(&mut app, &[8, 7, 6]);
        let selected = app.reviews.list().selected();
        assert_eq!(selected.map(|it| it.summary.number), Some(7));
    }
}

#[test]
fn leaves_a_pull_request_being_read_alone_unless_asked_to_load() {
    let fetched = || Message::Core(Event::FetchedInBackground);
    let reload = Effect::Core(Command::Review(ReviewCommand::LoadReviews));
    let numbers = |app: &App| -> Vec<u64> {
        let listed = app.reviews.list().items.iter();
        listed.map(|it| it.summary.number).collect()
    };
    let mut app = app_with_review_files(&[]);
    key(&mut app, "<esc>");
    key(&mut app, "<enter>");
    load_reviews(&mut app, &[8, 6]);
    assert_eq!(app.view(Panel::Branches), View::ReviewFiles);
    assert_eq!((app.notice.as_deref(), numbers(&app)), (None, vec![7, 6]));
    let effects = key(&mut app, "<esc>");
    assert!(effects.contains(&reload), "again, as the last was dropped");
    load_reviews(&mut app, &[8, 6]);
    assert_eq!(numbers(&app), [8, 6]);

    let mut app = app_reviewing(&[7, 6]);
    app.update(fetched());
    app.panels.set_focus(Focus::Pane(PaneId::Main));
    load_reviews(&mut app, &[8, 6]);
    assert_eq!(numbers(&app), [7, 6], "its diff is being read");

    let mut app = app_with_review_files(&[]);
    key(&mut app, "<esc>");
    key(&mut app, "<enter>");
    key(&mut app, "R");
    let effects = load_reviews(&mut app, &[8, 6]);
    assert!(effects.contains(&reload), "as asked for meanwhile");
    load_reviews(&mut app, &[8, 6]);
    assert_eq!(app.view(Panel::Branches), View::PullRequests);
    assert_eq!(numbers(&app), [8, 6]);
}

#[test]
fn leaves_the_pull_requests_alone_after_a_background_fetch_unless_their_list_is_in_use() {
    let fetched = || Message::Core(Event::FetchedInBackground);
    let mut app = app_with_pull_requests();
    assert_eq!(app.update(fetched()), [], "another tab is shown");

    let mut app = app_reviewing(&[7]);
    app.panels.set_focus(Focus::Pane(PaneId::Main));
    assert_eq!(app.update(fetched()), [], "its diff is being read");

    let mut app = app_reviewing(&[7]);
    key(&mut app, "<enter>");
    assert_eq!(app.view(Panel::Branches), View::ReviewFiles);
    assert_eq!(app.update(fetched()), [], "its files are open");
}

#[test]
fn asks_for_the_base_remote_only_once_whatever_is_fetched_in_the_background() {
    let mut app = app_loading_reviews();
    let remotes = hosted_remotes(&app);
    app.update(Message::Core(Event::Review(ReviewEvent::ReviewsLoaded(
        Ok(Fetched::AskBase(remotes)),
    ))));
    key(&mut app, "<esc>");
    assert_eq!(app.update(Message::Core(Event::FetchedInBackground)), []);

    key(&mut app, "R");
    app.update(Message::Core(Event::Review(ReviewEvent::ReviewsLoaded(
        Err("offline".into()),
    ))));
    let effects = app.update(Message::Core(Event::FetchedInBackground));
    assert_eq!(effects.len(), 1, "it may work now");
}

#[test]
fn asks_which_remote_to_list_the_pull_requests_of() {
    let mut app = app_loading_reviews();
    app.update(Message::Core(Event::Review(ReviewEvent::ReviewsLoaded(
        Ok(Fetched::NoRemotes),
    ))));
    assert_eq!(
        app.notice.as_deref(),
        Some("No remote is on GitHub with gh logged in to its host")
    );
    assert_eq!(
        key(&mut app, "R").pop(),
        Some(Effect::Core(Command::Review(ReviewCommand::LoadReviews)))
    );
    app.update(Message::Core(Event::Review(ReviewEvent::ReviewsLoaded(
        Ok(Fetched::AskBase(hosted_remotes(&app))),
    ))));
    assert!(matches!(
        app.popups.shown(),
        Some(Popup::Menu(menu)) if menu.title == "Select base repository for pull requests"
    ));
    key(&mut app, "<enter>");
    assert!(matches!(
        &app.update(Message::Core(Event::BaseRemoteSet(Ok(()))))[..],
        [Effect::Core(Command::Review(ReviewCommand::LoadReviews))]
    ));
}

#[test]
fn changes_which_remote_pull_requests_go_into() {
    let mut app = app_reviewing(&[7]);
    let find = [Effect::Core(Command::Review(
        ReviewCommand::FindBaseRemotes,
    ))];
    assert_eq!(key(&mut app, "b"), find);
    assert_eq!(shown_status(&app).as_deref(), Some("Checking the remotes"));
    let found = Ok(hosted_remotes(&app));
    let effects = app.update(Message::Core(Event::Review(ReviewEvent::BaseRemotesFound(
        found,
    ))));
    assert_eq!(effects, [], "the menu takes keys at once");
    assert_eq!(shown_status(&app), None);
    assert_eq!(
        menu_labels(&app),
        [
            (None, "origin  fork/repo".into()),
            (None, "upstream  parent/repo".into()),
        ]
    );
    assert_eq!(
        key(&mut app, "<enter>"),
        [Effect::Core(Command::Change(
            poorgit_core::Change::SetBaseRemote("origin".into())
        ))]
    );
    reviews_loaded(&mut app, vec![]);
    assert_eq!(hint_names(&app), ["Base repository"]);
    key(&mut app, "b");
    app.update(Message::Core(Event::Review(ReviewEvent::BaseRemotesFound(
        Err("no remotes".into()),
    ))));
    assert_eq!(app.popups.shown(), None);
    assert_eq!(app.notice.as_deref(), Some("no remotes"));
}

#[test]
fn opens_the_selected_pull_request_to_review_or_in_the_browser() {
    let mut app = app_reviewing(&[7, 6]);
    assert_eq!(
        hint_names(&app),
        [
            "Review",
            "Submit review",
            "Merge",
            "Open in browser",
            "Changes since",
            "Base repository"
        ]
    );
    assert_eq!(app.pane_title(PaneId::Main), "#7 · PR 7");
    assert_eq!(
        key(&mut app, "G"),
        [Effect::OpenLink(
            "https://github.com/parent/repo/pull/7".into()
        )]
    );
    review_diff(&mut app);
    assert!(app.main_focused());
    // Its commits aren't the checked-out branch's, to discard lines of or open at a line.
    let actions: Vec<_> = app
        .bindings()
        .0
        .into_iter()
        .map(|(_, action)| action)
        .collect();
    assert!(!actions.contains(&Action::Diff(DiffAction::DiscardLines)));
    assert!(!actions.contains(&Action::PullRequest(PullRequestAction::OpenAtLine)));
}

fn marked_viewed(app: &mut App, result: Result<(), String>) -> Vec<Effect> {
    app.update(Message::Core(Event::Review(ReviewEvent::MarkedViewed {
        id: "PR_7".into(),
        marks: 1,
        result,
    })))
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
            "Changes since",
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
    assert!(app.main_focused());
    assert!(
        app.bindings()
            .0
            .iter()
            .any(|(_, it)| *it == Action::Review(ReviewAction::Comment)),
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
    assert_eq!(
        app.statuses.shown(std::time::Instant::now()),
        Some((SAVING_VIEWED.into(), status::Kind::Waiting))
    );
    assert_eq!(marked_viewed(&mut app, Ok(())), []);
    assert_eq!(app.statuses.shown(std::time::Instant::now()), None);

    key(&mut app, "k");
    assert_eq!(
        key(&mut app, "<space>"),
        [marks(&["src/a.rs"], false)(&app)]
    );
    assert_eq!(selected_review_path(&app), "src/a.rs");
    assert_eq!(viewed_count(&app), Some((1, 4)));
    let refused = "#7 has new commits. Refresh to see them";
    let load = Effect::Core(Command::Review(ReviewCommand::LoadViewedFiles(Box::new(
        reviewable(&app, 7),
    ))));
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
    let load = Effect::Core(Command::Review(ReviewCommand::LoadViewedFiles(Box::new(
        reviewable(&app, 7),
    ))));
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
    let hint = poorgit_core::GeneratedFiles::Hide {
        hint: "press <ctrl+g> to show them".to_owned(),
    };
    assert_eq!(pending_request(&app).generated, hint);
    key(&mut app, "<ctrl+g>");
    assert_eq!(
        pending_request(&app).generated,
        poorgit_core::GeneratedFiles::Show
    );
    key(&mut app, "j");
    assert_eq!(
        pending_request(&app).generated,
        poorgit_core::GeneratedFiles::Show,
        "its next file"
    );
    key(&mut app, "<ctrl+g>");
    assert_eq!(pending_request(&app).generated, hint);
}

#[test]
fn hides_no_generated_files_of_the_working_tree() {
    let (mut app, _) = app_with(vec![file(b" M", "Cargo.lock")]);
    key(&mut app, "j");
    assert_eq!(
        pending_request(&app).generated,
        poorgit_core::GeneratedFiles::Show
    );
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
    assert!(app.main_focused());
    assert!(app.diffs.main().selection().is_some());

    key(&mut app, "<space>");
    review_diff_rendered(&mut app, &["test.rs"]);
    key(&mut app, "<space>");
    assert_eq!(viewed_count(&app), Some((4, 4)));
    assert_eq!(selected_review_path(&app), "test.rs");
    assert_all_viewed(&app);

    assert_eq!(key(&mut app, "<space>"), [marks(&["test.rs"], false)(&app)]);
    assert_eq!(viewed_count(&app), Some((3, 4)));
    assert_eq!(selected_review_path(&app), "test.rs");
    assert!(app.main_focused());
}

#[test]
fn only_marks_or_only_takes_marks_off_while_the_key_is_held() {
    let mut app = app_with_review_files(&UNVIEWED);
    key(&mut app, "<space>");
    for _ in 0..4 {
        key_repeat(&mut app, "<space>");
    }
    assert_eq!(viewed_count(&app), Some((4, 4)));
    assert_all_viewed(&app);

    let last = marks(&["test.rs"], false)(&app);
    assert_eq!(key(&mut app, "<space>"), [last], "pressed again");
    assert_eq!(key_repeat(&mut app, "<space>"), []);
    assert_eq!(viewed_count(&app), Some((3, 4)));

    key(&mut app, "<space>");
    assert_eq!(viewed_count(&app), Some((4, 4)));
}

#[test]
fn keeps_the_mark_on_the_last_file_read_while_the_key_is_held() {
    let mut app = app_with_review_files(&[("src/a.rs", ViewedState::Unviewed)]);
    review_diff_rendered(&mut app, &["src/a.rs"]);
    key(&mut app, "<enter>");
    key(&mut app, "<space>");
    assert_eq!(viewed_count(&app), Some((1, 1)));
    assert_eq!(key_repeat(&mut app, "<space>"), []);
    assert_eq!(viewed_count(&app), Some((1, 1)));

    key(&mut app, "<space>");
    assert_eq!(viewed_count(&app), Some((0, 1)));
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
        effects.iter().any(|effect| {
            matches!(
                effect,
                Effect::Core(Command::Review(ReviewCommand::LoadViewedFiles(_)))
            )
        })
    };
    assert!(!loads(&app.update(Message::Core(Event::Review(
        ReviewEvent::CommentDeleted {
            id: String::new(),
            result: Ok(())
        }
    )))));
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
    let effects = app.update(Message::Core(Event::Review(
        ReviewEvent::ReviewCommitsFetched {
            commits: commits.clone(),
            fetched: from_start(Vec::new()),
        },
    )));
    assert!(effects.contains(&Effect::Core(Command::Review(
        ReviewCommand::LoadReviewFiles {
            range: (Some("start".into()), commits.head.clone()),
        }
    ))));
    app.update(Message::Core(Event::Review(
        ReviewEvent::ReviewFilesLoaded {
            range: (Some("start".into()), commits.head.clone()),
            files: Ok(vec![file(b"A ", "new.rs"), file(b"M ", "src/a.rs")]),
        },
    )));
    assert_eq!(selected_review_path(&app), "src/a.rs", "stays selected");
}

fn start_found(app: &mut App, since: &str, start: Result<&str, &str>) -> Vec<Effect> {
    app.update(Message::Core(Event::Review(
        ReviewEvent::ReviewStartFound {
            id: "PR_7".into(),
            commits: review_commits(7),
            since: since.into(),
            start: start.map(Into::into).map_err(Into::into),
        },
    )))
}

/// The files of pull request 7, with the menu of which changes to show open.
fn app_offering_changes() -> App {
    let mut app = app_with_review_files(&UNVIEWED);
    key(&mut app, "W");
    app
}

#[test]
fn offers_which_changes_of_a_pull_request_to_show() {
    let mut app = app_offering_changes();
    let labels = [
        (Some('a'), "All changes"),
        (Some('1'), "Last commit: Commit head7"),
        (Some('2'), "Last 2 commits, from: Commit second"),
    ];
    assert_eq!(
        menu_labels(&app),
        labels.map(|(key, label)| (key, label.to_owned()))
    );
    key(&mut app, "<esc>");

    let mut reviewed = reviewable(&app, 7);
    reviewed.reviewed = Some("0123456789".into());
    reviews_loaded(&mut app, vec![reviewed]);
    key(&mut app, "W");
    assert_eq!(
        menu_labels(&app).get(1),
        Some(&(Some('r'), "Since your last review, of 01234567".to_owned()))
    );
}

#[test]
fn shows_only_the_changes_since_a_commit() {
    let mut app = app_offering_changes();
    let effects = key(&mut app, "1");
    let find = Command::Review(ReviewCommand::FindReviewStart {
        id: "PR_7".into(),
        commits: review_commits(7),
        merge_base: "start".into(),
        since: "second".into(),
    });
    assert!(effects.contains(&Effect::Core(find)), "{effects:?}");

    let effects = start_found(&mut app, "second", Ok("seen"));
    let list = Command::Review(ReviewCommand::LoadReviewFiles {
        range: (Some("seen".into()), "head7".into()),
    });
    assert!(effects.contains(&Effect::Core(list)), "{effects:?}");
    let source = Source::CommitRange {
        first: "base".into(),
        parent: Some("seen".into()),
        last: "head7".into(),
    };
    assert_eq!(pending_request(&app).source, source);
    assert_eq!(key(&mut app, "<space>"), [], "its files aren't listed yet");

    app.update(Message::Core(Event::Review(
        ReviewEvent::ReviewFilesLoaded {
            range: (Some("seen".into()), "head7".into()),
            files: Ok(vec![file(b"M ", "src/b.rs")]),
        },
    )));
    assert_eq!(viewed_count(&app), Some((0, 1)));
    assert!(
        app.pane_title(PaneId::Main)
            .starts_with("#7 since second · ")
    );
    key(&mut app, "u");
    assert_eq!(selected_review_path(&app), "src/b.rs");
    assert!(key(&mut app, "<space>").contains(&marks(&["src/b.rs"], true)(&app)));

    key(&mut app, "W");
    key(&mut app, "a");
    assert_eq!(pending_request(&app).source, review_source(7));
}

#[test]
fn goes_to_no_other_lines_for_a_comment_on_deleted_ones() {
    use poorgit_hosting::pull_request::DiffLine::Old;
    let mut app = app_offering_changes();
    key(&mut app, "1");
    start_found(&mut app, "second", Ok("seen"));
    review_diff_rendered(&mut app, &["file1"]);
    let mut deleted = thread(1, ThreadState::Open, "deleted");
    deleted.place.lines = Some((Old(1), Old(1)));
    let added = thread(1, ThreadState::Open, "added");
    threads_loaded(&mut app, 7, "head7", vec![deleted, added]);
    key(&mut app, "<esc>");
    key(&mut app, "0");
    key(&mut app, "[");
    assert_eq!(app.review_tab(), Some(reviews::Tab::Comments));
    assert_eq!(key(&mut app, "<enter>"), []);
    assert_eq!(
        app.notice.take().as_deref(),
        Some("Show all changes to see comments on deleted lines")
    );
    assert_eq!(app.review_tab(), Some(reviews::Tab::Comments));
    key(&mut app, "j");
    key(&mut app, "<enter>");
    assert_eq!(app.review_tab(), Some(reviews::Tab::Diff));
}

#[test]
fn shows_all_changes_if_those_since_cant_be_found() {
    let mut app = app_offering_changes();
    key(&mut app, "1");
    start_found(&mut app, "second", Err("offline"));
    assert!(matches!(app.popups.shown(), Some(Popup::Alert { .. })));
    assert!(app.pane_title(PaneId::Main).starts_with("#7 · "));
}

#[test]
fn says_when_nothing_changed_since() {
    let mut app = app_offering_changes();
    key(&mut app, "1");
    start_found(&mut app, "second", Ok("seen"));
    app.update(Message::Core(Event::Review(
        ReviewEvent::ReviewFilesLoaded {
            range: (Some("seen".into()), "head7".into()),
            files: Ok(Vec::new()),
        },
    )));
    assert_eq!(
        shown_status(&app).as_deref(),
        Some("No changes since second")
    );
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
    assert!(!app.diffs.main().shown().unwrap().diff.request.in_order);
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
    assert_eq!(app.diffs.main().offset(), 0, "still at the top");
    app.diffs.main_mut().set_offset(5);
    assert_eq!(ready(&mut app), [], "it is being read");
    app.diffs.main_mut().set_offset(0);

    review_diff(&mut app);
    let request = pending_request(&app);
    assert!(request.in_order, "by the focused renderer too");
    show(&mut app, &request);
    let initial = app.diffs.main().selection();
    assert!(initial.is_some());
    assert_eq!(render_into(&ready(&mut app), PaneId::Main), request);
    show(&mut app, &request);
    assert_eq!(
        app.diffs.main().selection(),
        initial,
        "selects its first change"
    );
    app.diffs.main_mut().set_offset(0);
    key(&mut app, "j");
    app.diffs.main_mut().set_offset(0);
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

    let next = |app: &App| app.describe(Action::File(FileAction::ToggleTreeView));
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
fn offers_no_dependency_order_without_a_renderer_for_it() {
    let mut app = app_with_review_files(&UNVIEWED);
    key(&mut app, "`");
    assert_eq!(
        app.describe(Action::File(FileAction::ToggleTreeView)),
        Some("Show file tree")
    );
    let (mut app, _) = app_with(vec![file(b" M", "a")]);
    key(&mut app, "`");
    assert_eq!(
        app.describe(Action::File(FileAction::ToggleTreeView)),
        Some("Show file tree")
    );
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
    app.update(Message::Core(Event::Review(ReviewEvent::Reviewed {
        request,
        result: Ok(()),
    })));
    assert_eq!(app.view(Panel::Branches), View::PullRequests);
    load_reviews(&mut app, &[6]);
    assert_eq!(app.notice, None);
    assert_eq!(shown_status(&app).as_deref(), Some("Merged #7 into main"));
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
    assert_eq!(
        shown_status(&app).as_deref(),
        Some("Updating the pull request")
    );
    app.update(Message::Core(Event::Review(ReviewEvent::Reviewed {
        request,
        result: Err("no network".into()),
    })));
    assert_eq!(text_box(&app).failed.as_deref(), Some("no network"));
    assert_eq!(text_box(&app).input, written);

    let request = sent(&mut app);
    let effects = app.update(Message::Core(Event::Review(ReviewEvent::Reviewed {
        request,
        result: Ok(()),
    })));
    assert!(matches!(
        effects[0],
        Effect::Core(Command::Review(ReviewCommand::LoadReviews))
    ));
    assert_eq!(
        shown_status(&app).as_deref(),
        Some("Added to your pending review of #7")
    );
    key(&mut app, "t");
    assert_eq!(text_box(&app).input.text(), "");
}

/// What the key that gives the box to an agent asks to be written: what of, the lines of each
/// file, and the text.
fn given(app: &mut App) -> (String, Vec<String>, String) {
    match &key(app, "<ctrl+t>")[..] {
        [
            Effect::Core(Command::Agent(AgentCommand::WriteComment {
                on:
                    DiffSelection::Range {
                        name: Some(name),
                        base,
                        last,
                        files,
                    },
                text,
            })),
        ] => {
            assert_eq!(
                (base.as_deref(), last.as_str()),
                (Some("start"), "head7"),
                "the commits of the diff shown"
            );
            let files = files
                .iter()
                .map(|file| format!("{} {}", file.path, file.describe()))
                .collect();
            (name.clone(), files, text.clone())
        }
        effects => panic!("{effects:?}"),
    }
}

fn agent_has(app: &mut App, text: &str) {
    app.update(Message::Core(Event::Agent(AgentEvent::CommentSent {
        comment: poorgit_agents::Comment {
            text: text.into(),
            workdir: "/repo".into(),
            of: "pull request #7".into(),
            files: Vec::new(),
        },
        to: "agent".into(),
        result: Ok(poorgit_agents::Delivery::Sent),
    })));
}

#[test]
fn gives_a_comment_on_a_pull_request_to_an_agent() {
    let mut app = app_reviewing(&[7]);
    review_diff(&mut app);
    let (line, row) = first_added(&app);
    app.diffs
        .main_mut()
        .start_selection(Some(Selection::line(row)));
    key(&mut app, "t");
    assert_eq!(key(&mut app, "<ctrl+t>"), []);
    assert_eq!(app.notice.as_deref(), Some("A comment needs some text"));
    type_text(&mut app, "Why?");
    let (name, files, text) = given(&mut app);
    assert!(name.starts_with("pull request #7 ("), "{name}");
    assert_eq!(files, [format!("file1 line {line}")]);
    assert_eq!(text, "Why?");
    assert_eq!(app.popups.shown(), None);

    app.update(Message::Core(Event::Agent(AgentEvent::CommentWritten(
        Err("changed since".into()),
    ))));
    assert_eq!(text_box(&app).failed.as_deref(), Some("changed since"));
    given(&mut app);
    key(&mut app, "t");
    assert_eq!(text_box(&app).input.text(), "Why?", "kept without an agent");
    given(&mut app);
    agent_has(&mut app, "Why?");
    key(&mut app, "t");
    assert_eq!(text_box(&app).input.text(), "");
}

#[test]
fn gives_a_thread_to_an_agent_with_or_without_a_reply() {
    let mut app = app_reviewing(&[7]);
    review_diff(&mut app);
    let (line, _) = first_added(&app);
    let threads = vec![thread(line, ThreadState::Open, "Rename it")];
    threads_loaded(&mut app, 7, "head7", threads);
    let before = selected(&app, PaneId::Main);
    key(&mut app, "<enter>");
    key(&mut app, "t");
    let (_, files, text) = given(&mut app);
    assert_eq!(files, [format!("file1 line {line}")]);
    assert!(text.starts_with("Address this review comment."), "{text}");
    assert!(text.ends_with("somebody wrote:\n> Rename it"), "{text}");
    assert_eq!(app.popups.shown(), None);
    assert_eq!(selected(&app, PaneId::Main), before);

    // From the comments tab, over the diff that it hides.
    key(&mut app, "]");
    assert_eq!(app.review_tab(), Some(reviews::Tab::Comments));
    key(&mut app, "t");
    type_text(&mut app, "To what?");
    let (_, files, text) = given(&mut app);
    assert_eq!(files, [format!("file1 line {line}")]);
    assert!(text.starts_with("To what?\n\n"), "{text}");
    agent_has(&mut app, &text);
    key(&mut app, "t");
    assert_eq!(text_box(&app).input.text(), "", "not once an agent has it");
}

#[test]
fn offers_an_agent_only_a_comment_and_only_with_agents_on() {
    let offers = |app: &App| {
        let options = (app.popups.shown()).map(|popup| popup.options(&app.config.keybinding));
        let mut options = options.into_iter().flatten();
        options.any(|option| option.does == "send to agent")
    };
    let mut app = app_reviewing(&[7]);
    review_diff(&mut app);
    key(&mut app, "t");
    assert!(offers(&app));
    key(&mut app, "<esc>");
    key(&mut app, "S");
    key(&mut app, "c");
    assert!(!offers(&app), "a review's summary");
    assert_eq!(key(&mut app, "<ctrl+t>"), []);
    key(&mut app, "<esc>");

    app.capabilities.agents = false;
    key(&mut app, "t");
    type_text(&mut app, "Why?");
    assert!(!offers(&app));
    assert_eq!(key(&mut app, "<ctrl+t>"), []);
    assert_eq!(text_box(&app).input.text(), "Why?");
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

fn threads_loaded(app: &mut App, number: u64, head: &str, threads: Vec<Thread>) -> Vec<Effect> {
    app.update(Message::Core(Event::Review(
        ReviewEvent::ReviewThreadsLoaded {
            id: format!("PR_{number}"),
            threads: Ok(Threads {
                head: head.into(),
                threads,
                remarks: Vec::new(),
            }),
        },
    )))
}

/// The rows of the main pane with a mark, and the marks.
fn marked_rows(app: &App) -> Vec<(usize, ThreadState)> {
    let rows = app
        .diffs
        .main()
        .shown()
        .map_or(0, |shown| shown.diff.rows().len());
    let marks = app.thread_marks(PaneId::Main, 0..rows);
    let marks = marks.expect("a gutter").into_iter().enumerate();
    marks
        .filter_map(|(row, mark)| Some((row, mark?.state)))
        .collect()
}

/// The new line of the first row of the main pane that adds one, and the row.
fn first_added(app: &App) -> (u32, usize) {
    let shown = app.diffs.main().shown().expect("a diff");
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
    assert_eq!((app.review_tab(), app.main_focused()), (Some(Diff), true));
    assert!(app.diffs.main().selection().is_some());
    key(&mut app, "<esc>");
    assert_eq!((app.review_tab(), app.main_focused()), (Some(Diff), false));
    key(&mut app, "j");
    assert_eq!(app.review_tab(), Some(Description));

    key(&mut app, "0");
    assert_eq!(
        (app.review_tab(), app.main_focused()),
        (Some(Description), true)
    );
    key(&mut app, "t");
    key(&mut app, "v");
    assert_eq!(
        (app.popups.shown(), app.diffs.main().selection()),
        (None, None)
    );
    key(&mut app, "]");
    assert_eq!(app.review_tab(), Some(Diff));
    key(&mut app, "[");
    assert_eq!(app.review_tab(), Some(Description));
    key(&mut app, "<esc>");
    assert!(!app.main_focused());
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
    app.update(Message::Core(Event::Review(
        ReviewEvent::ReviewThreadsLoaded {
            id: "PR_7".into(),
            threads: Ok(threads),
        },
    )));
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
    assert_eq!((app.review_tab(), app.main_focused()), (Some(Diff), true));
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
    assert_eq!(app.reviews.offset(), app.config.gui.scroll_height);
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
        assert_eq!(app.reviews.offset(), offset, "{label}");
    }
}

#[test]
fn marks_the_comments_on_the_commit_shown() {
    use ThreadState::{Open, Pending, Resolved};
    let mut app = app_reviewing(&[7, 6]);
    let request = &app.diffs.main().shown().expect("a diff").diff.request;
    assert_eq!(
        request.columns + layout::GUTTER_WIDTH,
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
    let load = Effect::Core(Command::Review(ReviewCommand::LoadReviewThreads(Box::new(
        reviewable(&app, 7),
    ))));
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
    assert!(app.main_focused());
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
    app.update(Message::Core(Event::Review(ReviewEvent::Reviewed {
        request,
        result: Ok(()),
    })));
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
        app.diffs
            .main_mut()
            .start_selection(Some(Selection::line(selected)));
        key(&mut app, "<enter>");
        assert_eq!(reading(&app), first, "row {selected}");
        key(&mut app, "<esc>");
    }
    app.diffs
        .main_mut()
        .start_selection(Some(Selection::line(row)));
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
    app.diffs.main_mut().swap();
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
        Effect::Core(Command::Review(ReviewCommand::DeleteComment {
            pull_request: Box::new(reviewable(app, 7)),
            id: format!("id of {body}"),
        }))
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
    app.update(Message::Core(Event::Review(ReviewEvent::CommentDeleted {
        id: String::new(),
        result: Ok(()),
    })));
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
        app.update(Message::Core(Event::Review(ReviewEvent::Reviewed {
            request,
            result: Ok(()),
        })));
        assert_eq!(shown_status(&app).as_deref(), Some(toast));
        load_reviews(&mut app, &[7]);
    }
}

fn merges_loaded(app: &mut App, merges: Result<Vec<Merge>, String>) {
    merge_offered(app, merges.map(MergeOffer::Ways));
}

fn merge_offered(app: &mut App, merges: Result<MergeOffer, String>) {
    app.update(Message::Core(Event::Review(ReviewEvent::MergesLoaded {
        pull_request: Box::new(reviewable(app, 7)),
        merges,
    })));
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
fn merges_a_pull_request_with_the_message_suggested() {
    let mut app = app_reviewing(&[7]);
    merges_loaded(&mut app, Ok(vec![merge_commit()]));
    let change = confirm_merge(
        &mut app,
        "Merge #7 into main",
        "Merge pull request #7 from fork/topic\n\nPR 7",
    );
    assert_eq!(change, ReviewChange::Merge(merge_commit()));
    assert_eq!(shown_status(&app).as_deref(), Some("Merged #7 into main"));
}

#[test]
fn edits_only_a_message_that_a_merge_has() {
    let mut app = app_reviewing(&[7]);
    let merge = Merge {
        method: MergeMethod::Rebase,
        message: None,
        ..merge_commit()
    };
    merges_loaded(&mut app, Ok(vec![merge]));
    assert_eq!(key(&mut app, "e"), []);
    assert!(matches!(app.popups.shown(), Some(Popup::Confirm { .. })));
}

#[test]
fn merges_a_pull_request_with_the_message_as_it_was_edited() {
    let mut app = app_reviewing(&[7]);
    let load = Effect::Core(Command::Review(ReviewCommand::LoadMerges(Box::new(
        reviewable(&app, 7),
    ))));
    assert_eq!(key(&mut app, "m"), [load]);
    merges_loaded(&mut app, Ok(vec![merge_commit()]));
    assert_eq!(key(&mut app, "e"), []);
    assert!(text_box(&app).title.starts_with("Merge #7 into main"));
    assert_eq!(
        text_box(&app).input.text(),
        "Merge pull request #7 from fork/topic\n\nPR 7"
    );
    type_text(&mut app, "!");
    key(&mut app, "<esc>");
    assert!(
        matches!(
            app.popups.shown(),
            Some(Popup::Confirm { title, prompt, .. }) if title.starts_with("Merge #7 into main")
                && prompt == "Merge pull request #7 from fork/topic\n\nPR 7"
        ),
        "{:?}",
        app.popups.shown()
    );
    key(&mut app, "e");
    let request = sent(&mut app);
    let edited = Merge {
        message: merge_commit().message.map(|message| MergeMessage {
            body: "PR 7!".into(),
            ..message
        }),
        ..merge_commit()
    };
    assert_eq!(request.change, ReviewChange::Merge(edited));

    app.update(Message::Core(Event::Review(ReviewEvent::Reviewed {
        request: request.clone(),
        result: Err("GitHub is down".into()),
    })));
    assert_eq!(text_box(&app).failed.as_deref(), Some("GitHub is down"));
    let request = sent(&mut app);
    let effects = app.update(Message::Core(Event::Review(ReviewEvent::Reviewed {
        request,
        result: Ok(()),
    })));
    assert_eq!(shown_status(&app).as_deref(), Some("Merged #7 into main"));
    assert!(
        effects.iter().any(|effect| matches!(
            effect,
            Effect::Core(Command::Review(ReviewCommand::LoadReviews))
        )),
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
        let effects = app.update(Message::Core(Event::Review(ReviewEvent::MergesLoaded {
            pull_request: Box::new(reviewable(&app, 7)),
            merges: Ok(MergeOffer::Ways(vec![merge])),
        })));
        assert_eq!(
            (effects.iter()).any(|it| matches!(
                it,
                Effect::Core(Command::Review(ReviewCommand::LoadReviews))
            )),
            is_listed_again,
            "{effects:?}"
        );
        let title = confirm_title(&app).unwrap_or_default();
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
            app.update(Message::Core(Event::Review(ReviewEvent::Reviewed {
                request: Box::new(ReviewRequest {
                    pull_request: merged.clone(),
                    change: ReviewChange::Merge(merge_commit()),
                }),
                result: Ok(()),
            })));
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
    let [Effect::Core(Command::Review(ReviewCommand::Submit(request)))] = &key(app, "<enter>")[..]
    else {
        panic!("nothing was sent");
    };
    app.update(Message::Core(Event::Review(ReviewEvent::Reviewed {
        request: request.clone(),
        result: Ok(()),
    })));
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
    let change = confirm_merge(
        &mut app,
        "Merge #7 into main when ready",
        "Merge pull request #7 from fork/topic\n\nPR 7",
    );
    assert_eq!(change, ReviewChange::Merge(merge));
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
    let title = confirm_title(&app).unwrap_or_default();
    assert!(title.starts_with("Merge #7 into fix"), "{title}");
    key(&mut app, "<esc>");

    merges_loaded(&mut app, Ok(vec![merge]));
    load_reviews(&mut app, &[7]);
    let [Effect::Core(Command::Review(ReviewCommand::Submit(request)))] = &key(&mut app, "b")[..]
    else {
        panic!("nothing was sent");
    };
    assert_eq!(request.change, ReviewChange::ChangeBase("main".into()));
    let effects = app.update(Message::Core(Event::Review(ReviewEvent::Reviewed {
        request: request.clone(),
        result: Ok(()),
    })));
    assert_eq!(shown_status(&app).as_deref(), Some("#7 goes into main now"));
    assert!(
        (effects.iter()).any(|it| matches!(
            it,
            Effect::Core(Command::Review(ReviewCommand::LoadReviews))
        )),
        "{effects:?}"
    );
}

#[test]
fn says_whose_branch_a_pull_request_merges_into() {
    let mut app = app_reviewing(&[5, 7]);
    app.reviews.list_mut().items[0].based_on = Some(4);
    app.reviews.list_mut().items[0].base_ref_name = "trunk".into();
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
            "#7 will no longer be merged once it is ready.",
            "Turned off auto-merge of #7",
        ),
        (
            vec![6, 7, 8],
            "Turn off auto-merge of #6, #7 and #8",
            "#6, #7 and #8 will no longer be merged once they are all ready.",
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
    let [Effect::Core(Command::Review(ReviewCommand::Submit(request)))] =
        &key(&mut app, "<enter>")[..]
    else {
        panic!("nothing was sent");
    };
    assert_eq!(request.change, ReviewChange::Merge(merge));
    app.update(Message::Core(Event::Review(ReviewEvent::Reviewed {
        request: request.clone(),
        result: Ok(()),
    })));
    assert_eq!(
        shown_status(&app).as_deref(),
        Some("Merged #5, #6 and #7 into trunk")
    );
}

#[test]
fn stacks_a_pull_request_as_its_hosting_service_has_it_now() {
    let mut app = app_reviewing(&[5, 6, 7]);
    app.reviews.list_mut().items[0].based_on = Some(6);
    let member = |number| StackMember {
        number,
        title: String::new(),
    };
    let loaded = |app: &mut App, link| {
        let load = Command::Review(ReviewCommand::LoadStackLink {
            pull_request: Box::new(app.reviews.list().items[0].clone()),
            likely_below: vec![reviewable(app, 6).id],
        });
        assert_eq!(key(app, "s"), [Effect::Core(load)]);
        app.update(Message::Core(Event::Review(ReviewEvent::StackLinkLoaded {
            pull_request: Box::new(reviewable(app, 5)),
            link,
        })));
    };
    loaded(&mut app, Err("#5 is in a stack already".into()));
    assert_eq!(alert_message(&app), Some("#5 is in a stack already"));
    key(&mut app, "<esc>");

    let prompt = "Merging one will also merge those that it builds on.";
    let link = StackLink {
        on: None,
        base: "release".into(),
        pull_requests: [3, 4, 5].map(member).to_vec(),
    };
    loaded(&mut app, Ok(link.clone()));
    let change = confirm_merge(&mut app, "Stack 3 pull requests into release", prompt);
    assert_eq!(change, ReviewChange::LinkStack(link));
    assert_eq!(shown_status(&app).as_deref(), Some("Stacked #3, #4 and #5"));

    let link = StackLink {
        on: Some(StackTop {
            stack: 1,
            pull_request: 4,
            position: 2,
        }),
        base: "trunk".into(),
        pull_requests: vec![member(5)],
    };
    loaded(&mut app, Ok(link));
    confirm_merge(&mut app, "Add #5 to the stack of #4 into trunk", prompt);
    assert_eq!(
        shown_status(&app).as_deref(),
        Some("Added #5 to the stack of #4")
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
    let [Effect::Core(Command::Review(ReviewCommand::Submit(request)))] =
        &key(&mut app, "<enter>")[..]
    else {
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
    app.stop_in(Operation::Rebase);
    key(&mut app, "m");
    assert_eq!(menu_title(&app), Some("Rebase options"));
}

#[test]
fn filters_the_pull_requests_by_title_author_and_number() {
    let mut app = app_reviewing(&[17, 26, 5]);
    app.reviews.list_mut().items[2].author = "somebody".into();
    for (filter, shown) in [("PR 2", vec![26]), ("somebody", vec![5]), ("17", vec![17])] {
        app.set_filter(Searched::View(View::PullRequests), filter, true);
        let numbers: Vec<_> = app
            .reviews
            .list()
            .shown_from(0)
            .map(|it| it.summary.number)
            .collect();
        assert_eq!(numbers, shown);
    }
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

fn commits_listed(app: &App) -> Vec<&str> {
    let listed = app.commits_in(app.view(Panel::Commits));
    listed.map_or_else(Vec::new, |commits| {
        let commits = commits.listed.items.iter();
        commits.map(|commit| commit.hash.as_str()).collect()
    })
}

#[test]
fn lists_a_pull_requests_commits_in_place_of_the_branchs_while_it_is_open() {
    let mut app = app_reviewing(&[7, 6]);
    app.panels.commits_mut().listed = vec![git_commit("own", &[])].into();
    assert_eq!(commits_listed(&app), ["own"], "it is only selected");
    key(&mut app, "<enter>");
    assert_eq!(app.view(Panel::Commits), View::ReviewCommits);
    assert_eq!(commits_listed(&app), ["head7", "second", "first"]);
    key(&mut app, "<esc>");
    assert_eq!(commits_listed(&app), ["own"]);
}

#[test]
fn shows_the_commits_of_a_pull_request_and_their_files() {
    let mut app = app_with_review_files(&UNVIEWED);
    app.panels.commits_mut().listed = vec![git_commit("own", &[])].into();
    key(&mut app, "4");
    assert_eq!(pending_request(&app).source, Source::Commit("head7".into()));
    key(&mut app, "j");
    assert_eq!(
        pending_request(&app).source,
        Source::Commit("second".into())
    );
    key(&mut app, "<enter>");
    files_read(
        &mut app,
        "second",
        Ok(changes("first", vec![file(b"M ", "file1")])),
    );
    assert_eq!(app.view(Panel::Commits), View::CommitFiles);
    assert!(app.panels.commit_files().is_some_and(|it| !it.can_rebase));

    key(&mut app, "3");
    key(&mut app, "<esc>");
    assert_eq!(
        app.view(Panel::Commits),
        View::Commits,
        "the files of its commit close with it"
    );
}

#[test]
fn escape_in_a_pull_requests_commits_goes_back_to_the_branchs() {
    let mut app = app_with_review_files(&UNVIEWED);
    app.panels.commits_mut().listed = vec![git_commit("own", &[])].into();
    key(&mut app, "4");
    key(&mut app, "<esc>");
    assert_eq!(app.panels.focused(), Panel::Commits);
    assert_eq!(app.view(Panel::Commits), View::Commits);
    assert_eq!(app.view(Panel::Branches), View::PullRequests);
    assert_eq!(pending_request(&app).source, Source::Commit("own".into()));
}

#[test]
fn does_not_rewrite_the_commits_of_a_pull_request() {
    let mut app = app_with_review_files(&UNVIEWED);
    app.panels.commits_mut().listed =
        vec![git_commit("own", &["below"]), git_commit("below", &[])].into();
    key(&mut app, "4");
    for binding in ["s", "f", "r", "d", "e", "A", "<ctrl+j>"] {
        assert_eq!(key(&mut app, binding), [], "{binding}");
        assert!(app.popups.shown().is_none(), "{binding}");
    }
}

#[test]
fn keeps_the_commit_selected_when_a_pull_request_has_new_ones() {
    let mut app = app_with_review_files(&UNVIEWED);
    key(&mut app, "4");
    key(&mut app, "j");
    let mut newer = reviewable(&app, 7);
    newer.head = "newer".into();
    let commits = reviews::Commits {
        head: "newer".into(),
        ..review_commits(7)
    };
    let effects = reviews_loaded(&mut app, vec![newer]);
    assert!(
        effects.contains(&Effect::Core(Command::Review(
            ReviewCommand::FetchReviewCommits {
                commits: commits.clone(),
                base_tip: None,
            }
        ))),
        "{effects:?}"
    );
    assert_eq!(commits_listed(&app), ["head7", "second", "first"]);
    let history = ["newer", "head7", "second", "first"].map(|hash| git_commit(hash, &[]));
    app.update(Message::Core(Event::Review(
        ReviewEvent::ReviewCommitsFetched {
            commits,
            fetched: from_start(history.to_vec()),
        },
    )));
    assert_eq!(commits_listed(&app), ["newer", "head7", "second", "first"]);
    assert_eq!(app.selected_hash(View::ReviewCommits), Some("second"));
}

#[test]
fn shows_the_branchs_commits_once_the_pull_request_is_no_longer_open() {
    let mut app = app_with_review_files(&UNVIEWED);
    app.panels.commits_mut().listed = vec![git_commit("own", &[])].into();
    key(&mut app, "4");
    let other = reviewable(&app, 6);
    reviews_loaded(&mut app, vec![other]);
    assert_eq!(app.view(Panel::Commits), View::Commits);
    assert_eq!(pending_request(&app).source, Source::Commit("own".into()));
}

#[test]
fn lists_only_the_commits_after_the_one_whose_changes_since_are_shown() {
    let mut app = app_offering_changes();
    key(&mut app, "2");
    assert_eq!(commits_listed(&app), ["head7", "second"]);
    start_found(&mut app, "first", Err("needs git 2.40"));
    assert_eq!(
        commits_listed(&app),
        ["head7", "second", "first"],
        "all changes show again"
    );
    key(&mut app, "<esc>");
    key(&mut app, "W");
    key(&mut app, "1");
    assert_eq!(commits_listed(&app), ["head7"]);
    key(&mut app, "W");
    key(&mut app, "a");
    assert_eq!(commits_listed(&app), ["head7", "second", "first"]);
}

#[test]
fn lists_every_commit_since_a_review_of_one_that_was_replaced() {
    let mut app = app_with_review_files(&UNVIEWED);
    let mut reviewed = reviewable(&app, 7);
    reviewed.reviewed = Some("replaced".into());
    reviews_loaded(&mut app, vec![reviewed]);
    key(&mut app, "W");
    key(&mut app, "r");
    assert_eq!(commits_listed(&app), ["head7", "second", "first"]);
}
