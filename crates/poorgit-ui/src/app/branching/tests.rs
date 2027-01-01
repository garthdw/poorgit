use poorgit_core::{AfterSquashMerge, UndoDirection};
use pretty_assertions::assert_eq;

use super::*;
use std::path::PathBuf;

use poorgit_core::{
    Cancelled, CommitOp, DiffRequest, DiscardOp, Event, RebaseFailure, RemoteOp, Snapshot, TagOp,
};
use poorgit_git::{
    Commit as GitCommit, CommitStatus, Credential, DiscardLoss, FastForwardPreference,
    MergeVariant, Operation, ReflogEntry, UpstreamStatus, undo,
};

use crate::app::tests::{
    alert_message, app_loading_reviews, app_on_branch, app_over_a_pull_requests_diff, app_with,
    app_with_branches, app_with_local_branches, app_with_pull_requests, app_with_reflog_and_tags,
    branch, changes, commit_render, commits_panel, confirm_title, conflicts, deleting, discard,
    empty_snapshot, fetch_review_commits, fetched_pull_request, file, files_read, git_commit,
    hosted_remotes, key, labels_shown, load_reviews, log_render, menu_labels, menu_title,
    merge_planned, mouse, pending_request, pick_upstream_option, pull_requests_found, push_effect,
    queue_changed, queued, rebase_effect, rebase_planned, rebasing, render_into, render_request,
    rendered, review_commits_fetched, review_source, reviewable, shown_status, text_rows,
    topic_on_fork, tracking, tracking_on, type_text,
};
use crate::app::{Message, Mouse};
use crate::panels::{BranchesTab, CommitsTab};
use crate::status::Item;

#[test]
fn checks_out_the_selected_branch_but_not_the_checked_out_one() {
    let mut app = app_with_branches();
    assert_eq!(key(&mut app, "<space>"), []);
    key(&mut app, "j");
    assert_eq!(
        key(&mut app, "<space>"),
        [Effect::Core(Command::Change(Change::Branch(
            BranchOp::Checkout(CheckoutOp::Checkout("feature".into()))
        )))]
    );
    let effects = app.update(Message::Core(Event::BranchDone {
        op: BranchOp::Checkout(CheckoutOp::Checkout("feature".into())),
        result: Ok(()),
    }));
    assert_eq!(effects, []);
    assert_eq!(
        app.panels.branches().list.selected,
        0,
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
            BranchOp::Checkout(CheckoutOp::Create {
                name: "my-topic".into(),
                base: Some("refs/heads/feature".into())
            })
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

#[test]
fn checks_out_a_commit_or_a_branch_at_it_or_branches_off_it() {
    let mut app = commits_panel(3);
    let at = |name: &str, hash: &str, head| Branch {
        hash: hash.into(),
        ..branch(name, head)
    };
    app.panels.branches_mut().items = vec![
        at("main", "c1", true),
        at("topic", "c1", false),
        at("other", "c2", false),
    ];
    let checks_out = |effects: Vec<Effect>, name: &str| {
        let checkout = Change::Branch(BranchOp::Checkout(CheckoutOp::Checkout(name.into())));
        assert_eq!(
            effects.last(),
            Some(&Effect::Core(Command::Change(checkout)))
        );
    };
    key(&mut app, "<space>");
    assert_eq!(
        labels_shown(&app),
        ["Checkout commit c0 as detached head", "Checkout branch"]
    );
    checks_out(key(&mut app, "d"), "c0");
    assert_eq!(app.panels.focused(), Panel::Branches);

    key(&mut app, "4");
    key(&mut app, "j");
    key(&mut app, "<space>");
    assert_eq!(
        menu_labels(&app),
        [
            (Some('d'), "Checkout commit c1 as detached head".into()),
            (Some('1'), "Checkout branch 'topic'".into()),
        ]
    );
    checks_out(key(&mut app, "1"), "topic");

    key(&mut app, "4");
    key(&mut app, "n");
    assert!(matches!(
        app.popups.shown(),
        Some(Popup::Prompt { title, .. })
            if title == "New branch name (branch is off of 'c1 subject c1')"
    ));
    type_text(&mut app, "new");
    let created = BranchOp::Checkout(CheckoutOp::Create {
        name: "new".into(),
        base: Some("c1".into()),
    });
    assert_eq!(
        key(&mut app, "<enter>").last(),
        Some(&Effect::Core(Command::Change(Change::Branch(created))))
    );
    assert_eq!(app.panels.focused(), Panel::Branches, "where it will be");
}

#[test]
fn forces_a_checkout_and_asks_only_about_what_it_loses() {
    let mut app = app_with_branches();
    key(&mut app, "j");
    let force = CheckoutOp::ForceCheckout("feature".into());
    assert_eq!(
        key(&mut app, "F").last(),
        Some(&Effect::Core(Command::Change(Change::Branch(
            BranchOp::Checkout(force.clone())
        ))))
    );
    let losses = vec![DiscardLoss::Uncommitted(vec!["file1".into()])];
    app.update(Message::Core(Event::BranchDone {
        op: BranchOp::Checkout(force.clone()),
        result: Err(BranchFailure::Losing(losses.clone())),
    }));
    assert_eq!(confirm_title(&app), Some("Force checkout branch"));
    assert_eq!(
        key(&mut app, "<enter>").last(),
        Some(&Effect::Core(Command::Change(Change::Checkout(Checkout {
            op: force,
            stashes: false,
            accepted: losses,
        }))))
    );
}

#[test]
fn moves_unpushed_commits_to_a_new_branch() {
    let ahead = |name| {
        tracking_on(
            name,
            true,
            "origin",
            UpstreamStatus::Tracking {
                ahead: 1,
                behind: 0,
            },
        )
    };
    let app_on = |name: &'static str| {
        let mut app = app_with_local_branches(vec![ahead(name)]);
        app.repository.set_head(Some(Head::Branch(name.into())));
        app
    };
    let moved = |app: &mut App, base: Option<&str>| {
        type_text(app, "new one");
        let op = RebaseOp::MoveCommits {
            name: "new-one".into(),
            base: base.map(str::to_owned),
        };
        assert_eq!(key(app, "<enter>"), [rebasing(op)]);
    };

    let mut app = app_on("main");
    assert_eq!(key(&mut app, "N"), []);
    assert_eq!(confirm_title(&app), Some(MOVE_COMMITS));
    key(&mut app, "<enter>");
    moved(&mut app, None);

    for (item, base) in [("b", Some("refs/remotes/origin/main")), ("s", None)] {
        let mut app = app_on("topic");
        assert_eq!(
            key(&mut app, "N"),
            [Effect::Core(Command::PlanMoveCommits("topic".into()))]
        );
        app.update(Message::Core(Event::MoveCommitsPlanned {
            branch: "topic".into(),
            base_branch: Ok(Some("refs/remotes/origin/main".into())),
        }));
        assert_eq!(
            labels_shown(&app),
            [
                "New branch from base branch (origin/main)",
                "New branch stacked on current branch (topic)"
            ]
        );
        key(&mut app, item);
        moved(&mut app, base);
    }

    let mut app = app_with_branches();
    assert_eq!(key(&mut app, "N"), []);
    assert!(
        app.notice
            .is_some_and(|notice| notice.contains("no upstream"))
    );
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
    app.panels.worktrees_mut().items = vec![linked("a"), linked("b")];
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
    app.panels.worktrees_mut().items = vec![Worktree {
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
        app.panels.branches().list.selected_range(),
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
    assert_eq!(app.panels.branches_tab(), BranchesTab::Remotes);
    let effects = key(&mut app, "<enter>");
    assert_eq!(
        log_render(&effects).as_deref(),
        Some("refs/remotes/origin/topic")
    );
    assert_eq!(
        key(&mut app, "<space>").last(),
        Some(&Effect::Core(Command::Change(Change::Branch(
            BranchOp::Checkout(CheckoutOp::CheckoutRemote("origin/topic".into()))
        ))))
    );
    assert!(
        app.panels.remote_branches().is_none(),
        "as lazygit leaves them"
    );
    app.update(Message::Core(Event::BranchDone {
        op: BranchOp::Checkout(CheckoutOp::CheckoutRemote("origin/topic".into())),
        result: Ok(()),
    }));
    assert_eq!(app.panels.branches_tab(), BranchesTab::Local);
    assert!(app.panels.remote_branches().is_none());
    key(&mut app, "]");
    key(&mut app, "<enter>");
    key(&mut app, "<esc>");
    assert!(
        app.panels.remote_branches().is_none(),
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
            BranchOp::Checkout(CheckoutOp::Checkout(name.into())),
        )))]
    };
    assert_eq!(by_name(&mut app, "feature"), checkout("feature"));
    assert_eq!(
        by_name(&mut app, "origin/topic"),
        [Effect::Core(Command::Change(Change::Branch(
            BranchOp::Checkout(CheckoutOp::CheckoutRemote("origin/topic".into()))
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
        op: BranchOp::Checkout(CheckoutOp::Checkout("fix/typo".into())),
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
            BranchOp::Checkout(CheckoutOp::Create {
                name: "fix/typo".into(),
                base: Some("refs/heads/main".into())
            })
        )))],
        "off the selected branch"
    );

    assert_eq!(
        key(&mut app, "-"),
        [Effect::Core(Command::Change(Change::Branch(
            BranchOp::Checkout(CheckoutOp::CheckoutPrevious)
        )))]
    );
}

#[test]
fn checks_out_the_local_branch_of_a_remote_branchs_name() {
    let mut app = app_with_branches();
    if let Some(origin) = app.panels.remotes_mut().items.first_mut() {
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
            BranchOp::Checkout(CheckoutOp::Checkout("feature".into()))
        )))),
        "git would refuse to make another branch of that name"
    );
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
    app.panels.remotes_mut().items[0].url = "git@example.com:fork/repo.git".into();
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
    app.panels.remotes_mut().items.truncate(1);
    key(&mut app, "O");
    key(&mut app, "j");
    key(&mut app, "<enter>");
    assert!(
        matches!(app.popups.shown(), Some(Popup::Menu(menu)) if menu.title == "main → origin/")
    );
    app.popups.close();
    app.panels.branches_mut().items[0].upstream = None;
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
    app.panels.branches_mut().items[0].head = false;
    app.panels.branches_mut().items[1].head = true;
    assert_eq!(
        key(&mut app, "G"),
        [Effect::OpenLink(
            "https://github.com/parent/repo/pull/7".into()
        )]
    );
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
    app.panels.commits_mut().listed.items[0].status = CommitStatus::Unpushed;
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
            what: "Pull request URL".into(),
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
            what: "Pull request URL".into(),
        }]
    );
    let effects = app.update(Message::Copied {
        what: "Pull request URL".into(),
        result: Ok(()),
    });
    assert_eq!(
        shown_status(&app).as_deref(),
        Some("Pull request URL copied to clipboard")
    );
    assert!(matches!(effects[..], [Effect::ExpireStatus { .. }]));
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
        ["Error fetching pull requests: API rate limit exceeded"]
    );
    assert!(
        app.repository.pull_requests().of("feature").is_some(),
        "the last found"
    );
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
        [Effect::Core(Command::Change(Change::SetBaseRemote(
            "upstream".into()
        )))]
    );
    assert_eq!(
        app.update(Message::Core(Event::BaseRemoteSet(Ok(())))),
        [],
        "the session refreshes by itself"
    );
}

#[test]
fn diffs_the_selected_pull_request_once_its_commits_are_fetched() {
    let mut app = app_loading_reviews();
    assert_eq!(shown_status(&app).as_deref(), Some("Loading pull requests"));
    assert!(app.reviews.awaits_list());
    assert_eq!(
        load_reviews(&mut app, &[7, 6, 5]),
        [
            fetch_review_commits(7),
            Effect::Core(Command::Review(
                poorgit_core::ReviewCommand::LoadReviewThreads(Box::new(reviewable(&app, 7)),)
            ))
        ]
    );
    assert_eq!(shown_status(&app), None);
    assert!(!app.reviews.awaits_list());
    assert!(app.diffs.main().is_loading());
    let effects = review_commits_fetched(&mut app, 7, Ok("start"));
    assert_eq!(render_into(&effects, PaneId::Main).source, review_source(7));

    // Only the commits of the one stopped at are fetched, once those under way are.
    assert_eq!(key(&mut app, "j").last(), Some(&fetch_review_commits(6)));
    assert!(app.diffs.main().is_loading());
    assert_eq!(key(&mut app, "j"), []);
    assert_eq!(
        review_commits_fetched(&mut app, 6, Ok("start")),
        [fetch_review_commits(5)]
    );
    let effects = key(&mut app, "k");
    assert_eq!(
        render_into(&effects, PaneId::Main).source,
        review_source(6),
        "fetched already"
    );
}

fn rebase_onto(branch: &str, marked_base: Option<&str>, interactive: bool) -> RebaseOp {
    RebaseOp::Onto(RebaseOnto {
        branch: branch.into(),
        marked_base: marked_base.map(str::to_owned),
        interactive,
    })
}

#[test]
fn refuses_upstream_options_that_need_an_upstream() {
    let gone = tracking(0, 0).map(|upstream| poorgit_git::Upstream {
        status: UpstreamStatus::Gone,
        ..upstream
    });
    for (upstream, unsets) in [(None, false), (gone, true)] {
        let mut app = app_with_branches();
        app.panels.branches_mut().items[1].upstream = upstream;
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
        app.panels.branches_mut().items[1].upstream = tracking(0, 0);
        app.stop_in(Operation::Merge);
        assert_eq!(pick_upstream_option(&mut app, "r"), []);
        assert_eq!(
            app.notice.as_deref(),
            Some("Cannot rebase while rebasing or merging")
        );

        app.panels.branches_mut().items.truncate(1);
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
    app.panels.branches_mut().items[0].head = false;
    assert_eq!(key(&mut app, "u"), []);
    assert_eq!(app.popups.shown(), None);
    assert_eq!(app.notice.as_deref(), Some(rules::NO_BRANCH_CHECKED_OUT));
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
    app.repository.set_head(Some(Head::Detached("abc".into())));
    app.panels.branches_mut().items[0].detached = true;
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
    app.stop_in(Operation::Merge);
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
    app.panels.set_commits_tab(CommitsTab::Reflog);
    app.update(Message::Core(Event::Rebased {
        op: rebase_onto("refs/heads/feature", None, true),
        result: Ok(()),
    }));
    assert_eq!(app.panels.focused(), Panel::Commits);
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
    app.panels.reflog_mut().items = vec![ReflogEntry {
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
fn refuses_to_squash_merge_over_staged_changes() {
    let mut app = app_with_branches();
    app.panels
        .files_mut()
        .tree
        .set_files(vec![file(b"M ", "a")]);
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
    for after in [AfterSquashMerge::LeaveUncommitted, AfterSquashMerge::Commit] {
        app.update(Message::Core(Event::Rebased {
            op: RebaseOp::SquashMerge {
                branch: "feature".into(),
                message: String::new(),
                after,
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
        app.panels
            .branch_commits()
            .map(|commits| commits.commits.listed.list.range),
        Some(None)
    );
    assert_eq!(
        key(&mut app, "<enter>"),
        [Effect::Core(Command::LoadCommitFiles {
            id: 1,
            hash: "f0".into(),
            since: None,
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
                filter: None,
            },
            limit: Some(300),
            reload,
            result: Ok(GraphedCommits::diverged(
                commits(remote).into(),
                commits(local).into(),
            )),
        }))
    };
    let selected = |app: &App| {
        let commits = &app.panels.branch_commits()?.commits.listed;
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
        app.panels
            .branch_commits()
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
        let shown = app.panels.branch_commits();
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
    let shown = app.panels.branch_commits();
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
    let shown = app.panels.branch_commits().map(|shown| {
        (
            shown.commits.listed.items.len(),
            shown.commits.listed.list.selected,
        )
    });
    assert_eq!(shown, Some((3, 1)), "the selection stays");
    key(&mut app, "<esc>");
    loaded(&mut app, true, Ok(commits(&["f2"])));
    assert!(
        app.panels.branch_commits().is_none(),
        "closed meanwhile, it stays closed"
    );
    loaded(&mut app, false, Ok(commits(&["f1"])));
    loaded(&mut app, true, Err("there is no refs/heads/feature".into()));
    assert!(app.panels.branch_commits().is_none(), "deleted, it closes");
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
        reason: poorgit_core::CancelReason::AfterFailure,
        changes: vec![Change::Sync(push("topic")), Change::Sync(push("topic"))],
    })));
    assert_eq!(app.branch_operation_later("topic"), None);
}

#[test]
fn focuses_the_local_branches_to_check_out() {
    let mut app = app_with_reflog_and_tags();
    key(&mut app, "3");
    key(&mut app, "[");
    key(&mut app, "[");
    assert_eq!(app.view(Panel::Branches), View::Tags);
    let effects = key(&mut app, "<space>");
    assert_eq!(app.panels.focused(), Panel::Branches);
    assert_eq!(app.view(Panel::Branches), View::LocalBranches);
    assert_eq!(log_render(&effects).as_deref(), Some("refs/heads/main"));
    assert_eq!(
        effects.last(),
        Some(&Effect::Core(Command::Change(Change::Branch(
            BranchOp::Checkout(CheckoutOp::Checkout("refs/tags/v1".into()))
        ))))
    );

    key(&mut app, "4");
    key(&mut app, "]");
    assert_eq!(app.view(Panel::Commits), View::Reflog);
    key(&mut app, "<space>");
    let effects = key(&mut app, "d");
    assert_eq!(app.panels.focused(), Panel::Branches);
    assert_eq!(
        effects.last(),
        Some(&Effect::Core(Command::Change(Change::Branch(
            BranchOp::Checkout(CheckoutOp::Checkout("r0".into()))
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
    let checkout = CheckoutOp::Checkout("topic".into());
    key(&mut app, "<space>");
    app.update(Message::Core(Event::BranchDone {
        op: BranchOp::Checkout(checkout.clone()),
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
        op: BranchOp::Checkout(checkout.clone()),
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
                              Do this automatically?"
    ));
    assert_eq!(key(&mut app, "<enter>").last(), Some(&answered(true)));
    assert_eq!(app.branch_operation("topic"), Some("Checking out"));
    app.update(Message::Core(Event::BranchDone {
        op: BranchOp::Checkout(checkout),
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
        op: BranchOp::Checkout(CheckoutOp::Checkout("topic".into())),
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
    app.panels.branches_mut().items[0].head = false;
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
    app.panels.branches_mut().items.clear();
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
    assert_eq!(app.quit, None);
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
fn shows_and_checks_out_the_reflog() {
    let mut app = app_with_reflog_and_tags();
    key(&mut app, "4");
    assert_eq!(app.panel_title(Panel::Commits), "Commits");
    assert_eq!(commit_render(&key(&mut app, "]")).as_deref(), Some("r0"));
    assert_eq!(app.panels.commits_tab(), CommitsTab::Reflog);
    assert_eq!(commit_render(&key(&mut app, "j")).as_deref(), Some("r1"));
    assert_eq!(key(&mut app, "<space>"), [], "asks first");
    assert_eq!(
        key(&mut app, "<enter>").last(),
        Some(&Effect::Core(Command::Change(Change::Branch(
            BranchOp::Checkout(CheckoutOp::Checkout("r1".into()))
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
    assert_eq!(app.panels.branches_tab(), BranchesTab::Tags);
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
    assert_eq!(app.popups.kept_message(), None, "not a commit's");
}

#[test]
fn checks_out_deletes_and_pushes_a_tag() {
    let mut app = app_with_reflog_and_tags();
    key(&mut app, "3");
    key(&mut app, "[");
    let effects = key(&mut app, "[");
    assert_eq!(app.panels.branches_tab(), BranchesTab::Tags);
    assert_eq!(log_render(&effects).as_deref(), Some("refs/tags/v1"));
    assert_eq!(
        key(&mut app, "<space>").last(),
        Some(&Effect::Core(Command::Change(Change::Branch(
            BranchOp::Checkout(CheckoutOp::Checkout("refs/tags/v1".into()))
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
    assert_eq!(app.panels.branches_tab(), BranchesTab::Remotes);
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
            direction: UndoDirection::Undo,
            head: None,
        }))]
    );
    assert_eq!(shown_status(&app).as_deref(), Some("Undoing"));
    app.update(Message::Core(Event::Undone {
        direction: UndoDirection::Undo,
        result: Ok(()),
    }));
    assert_eq!(shown_status(&app), None);
    app.stop_in(Operation::Rebase);
    assert_eq!(key(&mut app, "z"), []);
    assert_eq!(app.notice.as_deref(), Some("Can't undo while rebasing"));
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
        result: Ok(()),
    }));
    assert_eq!(app.panels.commits().listed.list.selected, 0);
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
        result: Err(poorgit_core::LossFailure::Losing(vec![
            DiscardLoss::Operation(Operation::Merge),
            DiscardLoss::Uncommitted(vec!["file".into()]),
            DiscardLoss::Untracked(vec!["new".into(), "other".into()]),
        ])),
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
