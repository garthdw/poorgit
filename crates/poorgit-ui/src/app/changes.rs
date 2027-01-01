//! Sending changes, and showing those that run or wait.

use poorgit_core::{
    BranchDeletion, BranchOp, Cancelled, Change, Checkout, CheckoutOp, Command, CommitOp,
    DiscardOp, PatchOp, RebaseOp, SentChange, StashOp, SubmoduleOp, SyncOp, TagOp, Unfinished,
    wording,
};
use poorgit_git::TodoCommand;

use super::popups::leaving_prompt;
use super::{
    ADDING_SUBMODULE, AMENDING, APPLYING_STASH, App, BRANCH_GONE, CHECKING_OUT, CHERRY_PICKING,
    COMMIT_CHANGED, COMMITTING, CREATING_FIXUP_COMMIT, DELETING, DROPPING, Effect, FAST_FORWARDING,
    FETCHING, FIXING_UP, INITIALISING_SUBMODULES, MERGING, MOVING, MOVING_COMMITS, POPPING_STASH,
    PULLING, PUSHING, REBASING, REDOING, RESETTING, REVERTING, REWORDING, SQUASHING, STASHING,
    UNDOING, UPDATING_SUBMODULES, UPDATING_URL, View,
};
use crate::layout::{self, Panel};
use crate::popup::{Chosen, CommitMessage, Confirmed, MenuItem, Popup, Purpose};
use crate::status::Item;
use crate::task::Task;

/// A fetch, pull or push under way or queued.
#[derive(Debug)]
pub(super) struct Syncing {
    op: SyncOp,
    /// Whether another change was sent since, so that it could do more if it were sent again.
    changed_since: bool,
}

const QUEUE_MENU: &str = "Cancel a change";

impl App {
    /// Lets go of what waits for changes that will not be made, and says which they were.
    pub(super) fn cancelled(&mut self, cancelled: &Cancelled) {
        for change in &cancelled.changes {
            self.stop_status(change_status(change));
            match change {
                Change::Stage(_)
                | Change::StageEntities { .. }
                | Change::ToggleStaged(_)
                | Change::MergeFile { .. }
                | Change::ResolveConflict { .. }
                | Change::Discard { .. } => self.diffs.stop_carrying_on(),
                Change::StageAll => self.commit_once_staged = None,
                Change::Sync(op) => self.forget_sync(op),
                Change::Branch(_)
                | Change::Checkout(_)
                | Change::Rebase { .. }
                | Change::Stash { .. }
                | Change::Bisect(_)
                | Change::Submodule(_)
                | Change::Tag(_)
                | Change::Commit(_)
                | Change::Undo { .. }
                | Change::AddWorktree { .. }
                | Change::WriteFile { .. }
                | Change::Ignore { .. }
                | Change::Remote(_)
                | Change::SetBaseRemote(_) => {}
            }
        }
        if let Some(message) = cancelled.message() {
            self.open(Popup::Alert {
                title: "Cancelled".into(),
                message,
                offset: 0,
            });
        }
    }

    /// Sends `change`, showing its status until `stop_status` is called with it.
    pub(super) fn send_change(&mut self, change: Change) -> Vec<Effect> {
        if let Some((status, items)) = change_status(&change) {
            self.start_on(status, items);
        }
        vec![Effect::Core(Command::Change(change))]
    }

    pub(super) fn stop_status(&mut self, status: Option<(&str, Vec<Item>)>) {
        if let Some((status, items)) = status {
            self.statuses.stop_on(status, &items);
        }
    }

    pub(super) fn forget_sync(&mut self, op: &SyncOp) {
        if let Some(index) = self.syncing.iter().position(|syncing| syncing.op == *op) {
            self.syncing.remove(index);
        }
    }

    /// Takes in which changes run or wait, to show it on what they are about.
    pub(super) fn queue_changed(&mut self, unfinished: Unfinished) {
        self.unfinished = unfinished;
        let waiting = &self.unfinished.waiting;
        self.statuses
            .queue(waiting.iter().map(|sent| sent.change.name()).collect());
        self.popups.update_leaving(leaving_prompt(waiting));
        let height = layout::popup_rows(self.body_area());
        self.popups.update_menu(QUEUE_MENU, height, |shown| {
            queue_items(&self.unfinished, shown)
        });
        for sent in waiting {
            if let Some((status, items)) = change_status(&sent.change) {
                self.statuses.mark_queued_on(status, &items);
            }
        }
    }

    /// Offers to cancel each change that runs or waits.
    pub(super) fn open_queue_menu(&mut self) -> Vec<Effect> {
        let items = queue_items(&self.unfinished, Vec::new());
        if items.is_empty() {
            return self.refuse("Nothing is running or queued");
        }
        self.open_items_menu(QUEUE_MENU, items);
        vec![]
    }

    pub(super) fn cancel_change(&mut self, id: u64, name: &str) -> Vec<Effect> {
        let Unfinished { running, waiting } = &self.unfinished;
        let is_it = |sent: &&SentChange| sent.id == id;
        match running.iter().find(is_it) {
            Some(sent) if !sent.change.can_be_stopped() => self.refuse(format!(
                "'{name}' is already running, and stopping it could leave it half done"
            )),
            None if !waiting.iter().any(|sent| sent.id == id) => {
                self.refuse(format!("'{name}' has already finished"))
            }
            _ => vec![Effect::Core(Command::Cancel(id))],
        }
    }

    /// Why `popup` isn't worth opening any more.
    pub(super) fn too_late_for(&self, popup: &Popup) -> Option<&'static str> {
        let exists = |name: &String| {
            self.panels
                .branches()
                .items
                .iter()
                .any(|branch| branch.name == *name)
        };
        match popup {
            Popup::Confirm {
                then: Confirmed::DeleteBranches(deletion),
                ..
            } => (!deletion.names.iter().all(exists)).then_some(BRANCH_GONE),
            Popup::Confirm {
                then:
                    Confirmed::Do(Task::Sync(SyncOp::Push {
                        branch,
                        lease: Some(_),
                        ..
                    })),
                ..
            } => (!exists(branch)).then_some(BRANCH_GONE),
            Popup::CommitMessage(
                popup @ CommitMessage {
                    purpose: Purpose::Reword { hash } | Purpose::AmendCommit { hash, .. },
                    ..
                },
            ) => (!self.is_known_commit(hash) && popup.message() == popup.initial)
                .then_some(COMMIT_CHANGED),
            _ => None,
        }
    }

    /// Sends `op`, unless it was the last change sent and isn't done, as if a key was pressed
    /// twice.
    pub(super) fn sync(&mut self, op: SyncOp) -> Vec<Effect> {
        if (self.syncing.iter()).any(|syncing| syncing.op == op && !syncing.changed_since) {
            return self.refuse("That is already under way or queued");
        }
        // Only a fetch or a push leaves the others with nothing more to do.
        if !op.can_be_stopped() {
            self.changed_since_syncs();
        }
        self.syncing.push(Syncing {
            op: op.clone(),
            changed_since: false,
        });
        self.send_change(Change::Sync(op))
    }

    pub(super) fn changed_since_syncs(&mut self) {
        for syncing in &mut self.syncing {
            syncing.changed_since = true;
        }
    }

    /// Shows `status` on `items` while it is under way, as lazygit's `WithInlineStatus`: if the
    /// first is in sight as it starts, else in the footer.
    pub(super) fn start_on(&mut self, status: &str, items: Vec<Item>) {
        let height = self.panel_height(Panel::Branches);
        let in_sight = items.first().is_some_and(|item| match item {
            Item::Branch(name) => {
                self.view(Panel::Branches) == View::LocalBranches
                    && self
                        .panels
                        .branches()
                        .visible(height)
                        .any(|branch| &branch.name == name)
            }
            Item::Remote(name) => {
                self.view(Panel::Branches) == View::Remotes
                    && self
                        .panels
                        .remotes()
                        .visible(height)
                        .any(|remote| &remote.name == name)
            }
            Item::RemoteBranch(_) => {
                self.view(Panel::Branches) == View::RemoteBranches
                    && self.panels.remote_branches().is_some_and(|open| {
                        open.branches
                            .visible(height)
                            .any(|branch| Item::remote_branch(&open.remote, &branch.name) == *item)
                    })
            }
            Item::Tag(name) => {
                self.view(Panel::Branches) == View::Tags
                    && self
                        .panels
                        .tags()
                        .visible(height)
                        .any(|tag| &tag.name == name)
            }
            Item::Worktree(path) => {
                self.view(Panel::Files) == View::Worktrees
                    && self
                        .panels
                        .worktrees()
                        .visible(self.panel_height(Panel::Files))
                        .any(|worktree| &worktree.path == path)
            }
        });
        self.statuses.start_on(status, items, in_sight);
    }
}

fn deletion_items(deletion: &BranchDeletion) -> Vec<Item> {
    deletion.names.iter().cloned().map(Item::Branch).collect()
}

/// The status that `change` shows until it is made, and the items it is about.
fn change_status(change: &Change) -> Option<(&'static str, Vec<Item>)> {
    match change {
        Change::Branch(op) => branch_status(op),
        Change::Checkout(Checkout { op, .. }) => Some(checkout_status(op)),
        Change::Discard { op, .. } => discard_status(op),
        Change::Sync(op) => Some(sync_status(op)),
        Change::Tag(op) => tag_status(op),
        Change::Submodule(op) => Some(submodule_status(op)),
        Change::Rebase { op, .. } => rebase_status(op).map(in_footer),
        Change::Commit(op) => commit_status(op).map(in_footer),
        Change::Stash { op, .. } => Some(in_footer(stash_status(op))),
        Change::Undo { direction, .. } => Some(in_footer(undo_status(direction.is_redo()))),
        Change::Stage(_)
        | Change::StageEntities { .. }
        | Change::ToggleStaged(_)
        | Change::StageAll
        | Change::Ignore { .. }
        | Change::AddWorktree { .. }
        | Change::WriteFile { .. }
        | Change::MergeFile { .. }
        | Change::ResolveConflict { .. }
        | Change::Remote(_)
        | Change::Bisect(_)
        | Change::SetBaseRemote(_) => None,
    }
}

/// `status`, about no item that could show it.
pub(super) fn in_footer(status: &'static str) -> (&'static str, Vec<Item>) {
    (status, Vec::new())
}

pub(super) fn branch_status(op: &BranchOp) -> Option<(&'static str, Vec<Item>)> {
    match op {
        BranchOp::Checkout(op) => Some(checkout_status(op)),
        BranchOp::Delete(deletion) => Some((DELETING, deletion_items(deletion))),
        BranchOp::Rename { .. } | BranchOp::SetUpstream { .. } | BranchOp::UnsetUpstream(_) => None,
    }
}

fn checkout_status(op: &CheckoutOp) -> (&'static str, Vec<Item>) {
    match op {
        CheckoutOp::Checkout(name) | CheckoutOp::ForceCheckout(name) => {
            (CHECKING_OUT, vec![Item::Branch(name.clone())])
        }
        CheckoutOp::CheckoutPrevious
        | CheckoutOp::CheckoutRemote(_)
        | CheckoutOp::Create { .. } => in_footer(CHECKING_OUT),
    }
}

pub(super) fn discard_status(op: &DiscardOp) -> Option<(&'static str, Vec<Item>)> {
    match op {
        DiscardOp::Reset(_) => Some(in_footer(RESETTING)),
        DiscardOp::Worktree(path) => Some((DELETING, vec![Item::Worktree(path.clone())])),
        DiscardOp::RemoveSubmodule(_) => Some(in_footer(DELETING)),
        _ => None,
    }
}

pub(super) fn submodule_status(op: &SubmoduleOp) -> (&'static str, Vec<Item>) {
    in_footer(match op {
        SubmoduleOp::Add { .. } => ADDING_SUBMODULE,
        SubmoduleOp::Init(_) => INITIALISING_SUBMODULES,
        SubmoduleOp::Update(_) | SubmoduleOp::UpdateAll { .. } => UPDATING_SUBMODULES,
        SubmoduleOp::SetUrl { .. } => UPDATING_URL,
    })
}

pub(super) fn tag_status(op: &TagOp) -> Option<(&'static str, Vec<Item>)> {
    match op {
        TagOp::Create { .. } => None,
        TagOp::Delete(name) => Some((DELETING, vec![Item::Tag(name.clone())])),
    }
}

pub(super) fn stash_status(op: &StashOp) -> &'static str {
    match op {
        StashOp::Apply(_) => APPLYING_STASH,
        StashOp::Pop(_) => POPPING_STASH,
        // lazygit has no status for these; the stashing one fits as well as any.
        StashOp::Push { .. } | StashOp::Drop(_) | StashOp::Rename { .. } => STASHING,
    }
}

pub(super) fn undo_status(redo: bool) -> &'static str {
    if redo { REDOING } else { UNDOING }
}

/// The waiting status a commit or amend run by `effect` shows until its `Committed`.
pub(super) fn commit_status(op: &CommitOp) -> Option<&'static str> {
    match op {
        CommitOp::Commit { .. } => Some(COMMITTING),
        CommitOp::Amend => Some(AMENDING),
        _ => None,
    }
}

/// The queue menu's items: those already `shown`, so that none moves from under the key about to
/// pick it, then the changes sent since.
fn queue_items(unfinished: &Unfinished, shown: Vec<MenuItem>) -> Vec<MenuItem> {
    let Unfinished { running, waiting } = unfinished;
    let mut changes: Vec<_> = (shown.into_iter())
        .filter_map(|item| match item.then {
            Chosen::CancelChange { id, name } => Some((id, name)),
            _ => None,
        })
        .collect();
    for sent in running.iter().chain(waiting) {
        if !changes.iter().any(|(id, _)| *id == sent.id) {
            changes.push((sent.id, sent.change.name()));
        }
    }
    let among = |changes: &[SentChange], id| changes.iter().any(|sent| sent.id == id);
    (changes.into_iter())
        .map(|(id, name)| {
            let state = if among(running, id) {
                "running"
            } else if among(waiting, id) {
                "queued"
            } else {
                "finished"
            };
            MenuItem {
                label: format!("{name} ({state})"),
                keys: Vec::new(),
                then: Chosen::CancelChange { id, name },
                section: None,
            }
        })
        .collect()
}

/// The waiting status a rebase shows, as lazygit's: what it does to the commit acted on, or
/// for a step of what is under way, what that is. A change of todos is too quick for one.
pub(super) fn rebase_status(op: &RebaseOp) -> Option<&'static str> {
    Some(match op {
        RebaseOp::Edit { command, .. } => match command {
            TodoCommand::Squash => SQUASHING,
            TodoCommand::Fixup => FIXING_UP,
            TodoCommand::Drop => DROPPING,
            _ => REBASING,
        },
        RebaseOp::Move { .. } => MOVING,
        RebaseOp::EditBranch | RebaseOp::Onto(_) => REBASING,
        RebaseOp::Reword { .. } => REWORDING,
        RebaseOp::Merge { .. } | RebaseOp::SquashMerge { .. } => MERGING,
        RebaseOp::CherryPick(_) => CHERRY_PICKING,
        RebaseOp::MoveCommits { .. } => MOVING_COMMITS,
        RebaseOp::Revert(_) => REVERTING,
        RebaseOp::AmendTo(_) | RebaseOp::AmendAttribute { .. } => AMENDING,
        RebaseOp::DiscardFromCommit { .. } => REBASING,
        RebaseOp::Autosquash(_) => SQUASHING,
        RebaseOp::CreateFixup(_) | RebaseOp::CreateAmend { .. } => CREATING_FIXUP_COMMIT,
        RebaseOp::RewordInEditor { .. }
        | RebaseOp::ChangeTodos(_)
        | RebaseOp::MoveTodos { .. }
        | RebaseOp::DeleteUpdateRefs { .. } => return None,
        RebaseOp::StageAndContinue { stop, .. } => wording::operation_status(stop.operation),
        RebaseOp::Step(operation, _) | RebaseOp::DiscardAndAbort { operation, .. } => {
            wording::operation_status(*operation)
        }
        RebaseOp::Patch {
            op: PatchOp::Apply { .. },
            ..
        } => return None,
        RebaseOp::Patch { .. } | RebaseOp::Resume { .. } => REBASING,
    })
}

pub(super) fn sync_status(op: &SyncOp) -> (&'static str, Vec<Item>) {
    match op {
        SyncOp::Fetch => in_footer(FETCHING),
        SyncOp::FetchRemote(remote) => (FETCHING, vec![Item::Remote(remote.clone())]),
        SyncOp::Pull { branch, .. } => (PULLING, vec![Item::Branch(branch.clone())]),
        SyncOp::Push { branch, .. } => (PUSHING, vec![Item::Branch(branch.clone())]),
        SyncOp::PushTag { tag, .. } => (PUSHING, vec![Item::Tag(tag.clone())]),
        SyncOp::FastForward(names) => (
            FAST_FORWARDING,
            names.iter().cloned().map(Item::Branch).collect(),
        ),
        SyncOp::DeleteBranches(deletion) => (DELETING, deletion_items(deletion)),
        SyncOp::DeleteRemoteBranches(branches) => (
            DELETING,
            (branches.iter())
                .map(|branch| Item::remote_branch(&branch.remote, &branch.branch))
                .collect(),
        ),
    }
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;
    use poorgit_core::{BranchFailure, Event, LeftWorktrees, SyncFailure};
    use poorgit_git::{Branch, DiscardLoss, NewUpstream, PushTarget, Reconcile, UpstreamStatus};

    use crate::app::Message;
    use crate::app::tests::{
        NEWEST_STASH, alert_message, app_on_branch, app_with, app_with_branches,
        app_with_local_branches, app_with_stash, branch, confirm_title, deleting, key, key_at_once,
        labels_shown, push_effect, queue_changed, queued, shown_status, topic_on_fork, tracking,
        tracking_on,
    };
    use crate::panels::RemoteBranches;

    #[test]
    fn says_there_is_nothing_to_commit() {
        let (mut app, _) = app_with(vec![]);
        assert_eq!(key(&mut app, "c"), []);
        assert_eq!(app.notice.as_deref(), Some("No files staged"));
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
                reason: poorgit_core::CancelReason::ByUser,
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
        assert_eq!(
            asked(&app),
            "'old' has diverged from the remote branch. Force push?"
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
            reason: poorgit_core::CancelReason::ByUser,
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
    fn keeps_showing_a_checkout_that_waits_as_a_branch_is_created() {
        let mut app = app_with_local_branches(vec![branch("main", true), branch("topic", false)]);
        key(&mut app, "3");
        let create = BranchOp::Checkout(CheckoutOp::Create {
            name: "new".into(),
            base: None,
        });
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
        app.update(Message::Core(Event::Review(
            poorgit_core::ReviewEvent::CommentDeleted {
                id: String::new(),
                result: Ok(()),
            },
        )));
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
    fn asks_before_a_stash_entry_overwrites_ignored_files() {
        let mut app = app_with_stash();
        key(&mut app, "5");
        key(&mut app, "g");
        key(&mut app, "<enter>");
        let op = StashOp::Pop(NEWEST_STASH.into());
        let accepted = vec![DiscardLoss::Ignored(vec![".env".into()])];
        app.update(Message::Core(Event::StashDone {
            op: op.clone(),
            result: Err(poorgit_core::LossFailure::Losing(accepted.clone())),
        }));
        assert_eq!(app.panels.focused(), Panel::Stash, "nothing is popped yet");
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
    fn deletes_the_selected_remote_branches_at_once() {
        let mut app = app_with_branches();
        app.panels
            .set_remote_branches(app.panels.remotes().items.first().map(|remote| {
                let mut remote = remote.clone();
                remote.branches.push(poorgit_git::RemoteBranch {
                    name: "other".into(),
                    hash: "other-hash".into(),
                    timestamp: 0,
                });
                RemoteBranches::of(&remote)
            }));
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
}
