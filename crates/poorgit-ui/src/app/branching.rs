//! Branches, remotes and tags, syncing them, and the pull requests of branches.

use std::collections::HashSet;

use poorgit_core::choices::{self, DeletionChoices, LocalDeletion, MergeKind, PushChoice};
use poorgit_core::pull_requests::{self, PullRequestDiff, PullRequestInto};
use poorgit_core::{
    BranchDeletion, BranchFailure, BranchOp, COMMIT_LIMIT, Change, Checkout, CheckoutOp, Command,
    CommitsOf, GraphedCommits, LeftWorktrees, MergePlan, RebaseOp, RemoteOp, Source, SyncFailure,
    SyncOp, rules,
};
use poorgit_git::bstr::BString;
use poorgit_git::{
    Branch, Head, NewUpstream, PushTarget, RebaseOnto, Reconcile, Remote, RemoteTip, Reset,
    ResetMode, Worktree, short_hash, short_ref_name,
};
use poorgit_hosting::forge::HostedRemote;
use poorgit_hosting::pull_request::PullRequest;

use super::changes::{branch_status, sync_status};
use super::committing::commit_range;
use super::files::reset_item;
use super::keys::ViewKey;
use super::{
    Action, App, BRANCH_GONE, BranchCommits, BranchesTab, CommitAction, CopyAction, DiffAction,
    Effect, NO_BASE_BRANCH, Navigation, RemoteBranches, View,
};
use crate::branches::{self, BranchLook};
use crate::commits::CommitList;
use crate::layout::{self, Panel};
use crate::list::ListState;
use crate::pane::PaneId;
use crate::popup::{Chosen, CommitMessage, Confirmed, Popup, Prompted, Purpose};
use crate::status;
use crate::task::{Going, Leaving, OpenOn, Opening, Task};

const MOVE_COMMITS: &str = "Move commits to new branch";

/// How many headings a branch's commits have: if two branches `diverged`, one above the remote
/// commits and one above the local ones.
fn divergence_headings(diverged: bool) -> usize {
    if diverged { 2 } else { 0 }
}

/// What a key does with a pull request, other than reviewing it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PullRequestAction {
    Merge,
    /// Puts the selected pull request in a stack with those that it builds on.
    Stack,
    /// Offers the remotes whose repositories pull requests can go into.
    SelectBaseRepository,
    Create,
    CreateOptions,
    CopyUrl,
    Open,
    OpenAtLine,
}

impl PullRequestAction {
    pub(super) fn description(self) -> &'static str {
        match self {
            PullRequestAction::Merge => "Merge pull request",
            PullRequestAction::Stack => "Stack pull request",
            PullRequestAction::SelectBaseRepository => "Select base repository",
            PullRequestAction::Create => "Create pull request",
            PullRequestAction::CreateOptions => "View create pull request options",
            PullRequestAction::CopyUrl => "Copy pull request URL",
            PullRequestAction::Open => "Open pull request in browser",
            PullRequestAction::OpenAtLine => "Open pull request at selected line",
        }
    }
}

/// What a key does with branches.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BranchAction {
    Checkout,
    CheckoutByName,
    CheckoutPrevious,
    ForceCheckout,
    MoveCommitsToNew,
    FastForward,
    RebaseOnto,
    MergeIntoCurrent,
    ResetToSelected,
    New,
    Rename,
    Delete,
    OpenCommits,
    UpstreamOptions,
    SetAsUpstream,
}

impl BranchAction {
    pub(super) fn description(self) -> &'static str {
        match self {
            BranchAction::Checkout => "Checkout",
            BranchAction::CheckoutByName => "Checkout by name",
            BranchAction::CheckoutPrevious => "Checkout previous branch",
            BranchAction::ForceCheckout => "Force checkout",
            BranchAction::MoveCommitsToNew => "Move commits to new branch",
            BranchAction::FastForward => "Fast-forward",
            BranchAction::RebaseOnto => "Rebase branch",
            BranchAction::MergeIntoCurrent => "Merge",
            BranchAction::ResetToSelected => "Reset",
            BranchAction::New => "New branch",
            BranchAction::Rename => "Rename branch",
            BranchAction::Delete => "Delete",
            BranchAction::OpenCommits => "View commits",
            BranchAction::UpstreamOptions => "View upstream options",
            BranchAction::SetAsUpstream => "Set as upstream",
        }
    }
}

/// What a key does with remotes and their branches.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RemoteAction {
    Open,
    Fetch,
    Pull,
    Push,
    New,
    Edit,
    Remove,
    FetchSelected,
    DeleteBranches,
}

impl RemoteAction {
    pub(super) fn description(self) -> &'static str {
        match self {
            RemoteAction::DeleteBranches => "Delete",
            RemoteAction::Open => "View branches",
            RemoteAction::Fetch | RemoteAction::FetchSelected => "Fetch",
            RemoteAction::Pull => "Pull",
            RemoteAction::Push => "Push",
            RemoteAction::New => "New remote",
            RemoteAction::Edit => "Edit",
            RemoteAction::Remove => "Remove remote",
        }
    }
}

/// What a key does with tags.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TagAction {
    TagCommit,
    New,
    Delete,
    Push,
}

impl TagAction {
    pub(super) fn description(self) -> &'static str {
        match self {
            TagAction::Delete => "Delete",
            TagAction::TagCommit => "Tag commit",
            TagAction::New => "New tag",
            TagAction::Push => "Push tag",
        }
    }
}

impl App {
    pub(super) fn act_on_pull_request(&mut self, action: PullRequestAction) -> Vec<Effect> {
        match action {
            PullRequestAction::Merge => return self.load_merges(),
            PullRequestAction::Stack => return self.load_stack_link(),
            PullRequestAction::SelectBaseRepository => return self.find_base_remotes(),
            PullRequestAction::Create => return self.create_pull_request_of_selected(),
            PullRequestAction::CreateOptions => self.open_pull_request_menu(),
            PullRequestAction::Open => return self.open_pull_request(),
            PullRequestAction::OpenAtLine => return self.open_pull_request_at_line(),
            PullRequestAction::CopyUrl => return self.copy_pull_request_url(),
        }
        vec![]
    }

    pub(super) fn act_on_branch(&mut self, action: BranchAction) -> Vec<Effect> {
        match action {
            BranchAction::Checkout => return self.checkout_selected(),
            BranchAction::CheckoutByName => {
                self.ask("Branch name:", "", Prompted::CheckoutByName);
            }
            BranchAction::CheckoutPrevious => return self.checkout(CheckoutOp::CheckoutPrevious),
            BranchAction::ForceCheckout => return self.force_checkout_selected(),
            BranchAction::MoveCommitsToNew => return self.move_commits_to_new_branch(),
            BranchAction::New => self.ask_for_new_branch(),
            BranchAction::Rename => self.ask_to_rename_branch(),
            BranchAction::Delete => self.offer_branch_deletion(),
            BranchAction::OpenCommits => return self.open_branch_commits(),
            BranchAction::FastForward => return self.fast_forward_selected(),
            BranchAction::RebaseOnto => return self.plan_rebase_onto_selected(),
            BranchAction::MergeIntoCurrent => return self.merge_into_current_branch(),
            BranchAction::UpstreamOptions => return self.plan_upstream_options(),
            BranchAction::SetAsUpstream => self.confirm_setting_upstream(),
            BranchAction::ResetToSelected => self.reset_to_selected(),
        }
        vec![]
    }

    pub(super) fn act_on_remote(&mut self, action: RemoteAction) -> Vec<Effect> {
        match action {
            RemoteAction::New => {
                self.ask("New remote name:", "", Prompted::NewRemoteName);
            }
            RemoteAction::Edit => self.ask_to_edit_remote(),
            RemoteAction::Remove => self.confirm_removing_remote(),
            RemoteAction::FetchSelected => {
                if let Some(remote) = self.panels.remotes.selected() {
                    return self.sync(SyncOp::FetchRemote(remote.name.clone()));
                }
            }
            RemoteAction::DeleteBranches => self.delete_selected_remote_branches(),
            RemoteAction::Open => {
                if let Some(remote) = self.panels.remotes.selected() {
                    self.panels.remote_branches = Some(RemoteBranches::of(remote));
                    return self.show_selected_diff();
                }
            }
            RemoteAction::Fetch => return self.sync(SyncOp::Fetch),
            RemoteAction::Pull => return self.pull(),
            RemoteAction::Push => return self.push(),
        }
        vec![]
    }

    pub(super) fn act_on_tag(&mut self, action: TagAction) -> Vec<Effect> {
        match action {
            TagAction::TagCommit => {
                if let Some(commit) = self.panels.commits.listed.selected() {
                    self.open_tag_popup(Some(commit.hash.clone()));
                }
            }
            TagAction::New => self.open_tag_popup(None),
            TagAction::Delete => self.confirm_deleting_tag(),
            TagAction::Push => self.ask_where_to_push_tag(),
        }
        vec![]
    }

    pub(super) fn synced(&mut self, op: SyncOp, result: Result<(), SyncFailure>) -> Vec<Effect> {
        self.stop_status(Some(sync_status(&op)));
        self.forget_sync(&op);
        self.popups
            .close_if(|popup| matches!(popup, Popup::Credential { .. }));
        match (result, op) {
            (Ok(()), SyncOp::DeleteBranches(_)) => self.panels.branches.list.collapse_to_top(),
            (Ok(()), _) => {}
            (Err(SyncFailure::Deleting(failure)), SyncOp::DeleteBranches(deletion)) => {
                self.deletion_failed(failure, deletion);
            }
            (Err(SyncFailure::Rejected(tip)), SyncOp::Push { branch, target, .. }) => {
                let replaced = format!(
                    "'{branch}' has diverged from '{}' of {}, which may have commits that \
                     aren't here.",
                    short_ref_name(&tip.of.branch),
                    tip.of.remote
                );
                self.open(Self::force_push_popup(&replaced, branch, tip, target));
            }
            (Err(SyncFailure::Diverged), SyncOp::Pull { branch, .. }) => {
                self.offer_to_reconcile(&branch);
            }
            (
                Err(SyncFailure::Rejected(_) | SyncFailure::Deleting(_) | SyncFailure::Diverged),
                _,
            ) => {}
            (Err(SyncFailure::Failed(error)), _) => self.alert(error),
            (Err(SyncFailure::Stopped), op) => {
                let toast = format!("Stopped: {}", Change::Sync(op).name());
                return vec![self.toast(toast, status::Kind::Toast)];
            }
        }
        vec![]
    }

    pub(super) fn branch_commits_loaded(
        &mut self,
        of: CommitsOf,
        limit: Option<usize>,
        reload: bool,
        result: Result<GraphedCommits, String>,
    ) -> Vec<Effect> {
        if !reload {
            if (self.panels.branch_commits_wanted.as_ref()).is_some_and(|wanted| *wanted != of) {
                return vec![];
            }
            if of.filter.as_ref() != self.log_filter() {
                return vec![self.open_commits(of)];
            }
        }
        let height = self.branch_commits_height(of.diverged_from.is_some());
        let stack_branch_heads = match &result {
            Ok(read) if of.diverged_from.is_none() => {
                self.stack_branch_heads_in(&read.commits, Some(of.name()))
            }
            _ => HashSet::new(),
        };
        let shown = self
            .panels
            .branch_commits
            .as_mut()
            .filter(|shown| shown.of == of);
        match (result, shown) {
            // Closed, or another opened, while a refresh read them.
            (_, None) if reload => {}
            (Ok(_), Some(shown)) if reload && shown.commits.has_more_than(limit) => {}
            (Ok(read), Some(shown)) if reload => {
                // Commits fetched come in above the local ones.
                let moved = shown.local_from.is_some() && shown.follow_selected(&read.commits);
                shown.local_from = read.local_from;
                shown.commits.set(read, limit, height);
                shown.commits.stack_branch_heads = stack_branch_heads;
                if moved {
                    let listed = &mut shown.commits.listed;
                    listed.list.scroll_as_little(listed.items.len(), height);
                }
            }
            (Ok(read), _) => {
                let local_from = read.local_from;
                let mut commits = CommitList {
                    stack_branch_heads,
                    ..CommitList::default()
                };
                commits.set(read, limit, height);
                self.panels.branch_commits = Some(BranchCommits {
                    of,
                    commits,
                    local_from,
                });
            }
            // The branch is gone, deleted say.
            (Err(error), _) if reload => {
                self.panels.branch_commits = None;
                self.notice = Some(error);
            }
            (Err(error), _) => {
                self.alert(error);
                return vec![];
            }
        }
        let mut effects = self.show_selected_diff();
        effects.extend(self.go_to_awaited_match(View::BranchCommits));
        effects
    }

    pub(super) fn branch_done(
        &mut self,
        op: BranchOp,
        result: Result<(), BranchFailure>,
    ) -> Vec<Effect> {
        self.stop_status(branch_status(&op));
        match (result, op) {
            (Ok(()), BranchOp::Checkout(_)) => {
                // The branch checked out comes first.
                self.panels.branches_tab = BranchesTab::Local;
                self.panels.remote_branches = None;
                self.panels.branches.list = ListState::default();
            }
            (Ok(()), BranchOp::Delete(_)) => self.panels.branches.list.collapse_to_top(),
            (Ok(()), _) => {}
            (Err(failure), BranchOp::Delete(deletion)) => {
                self.deletion_failed(failure, deletion);
            }
            // As lazygit's `checkoutByName`, the branch can be made off the selected one.
            (Err(BranchFailure::NotFound), BranchOp::Checkout(CheckoutOp::Checkout(name))) => {
                let base = self.panels.branches.selected().and_then(Branch::revision);
                self.open(Popup::confirm(
                    "Branch not found",
                    format!("Branch not found. Create a new branch named {name}?"),
                    Confirmed::Do(Task::Branch(BranchOp::Checkout(CheckoutOp::Create {
                        name,
                        base,
                    }))),
                ));
            }
            (Err(BranchFailure::Losing(accepted)), BranchOp::Checkout(op)) => {
                self.confirm_losing(Confirmed::Checkout(Checkout {
                    op,
                    stashes: false,
                    accepted,
                }));
            }
            (Err(BranchFailure::ChangesInTheWay { accepted }), BranchOp::Checkout(op)) => {
                self.open(Popup::confirm(
                    "Autostash?",
                    "You must stash and pop your changes to bring them across. \
                     Do this automatically?",
                    Confirmed::Checkout(Checkout {
                        op,
                        stashes: true,
                        accepted,
                    }),
                ));
            }
            (
                Err(
                    BranchFailure::NotFound
                    | BranchFailure::NotMerged
                    | BranchFailure::Losing(_)
                    | BranchFailure::ChangesInTheWay { .. },
                ),
                _,
            ) => {}
            (Err(BranchFailure::Failed(error)), _) => {
                self.alert(error);
            }
        }
        vec![]
    }

    pub(super) fn checkout_selected(&mut self) -> Vec<Effect> {
        let op = match self.view(Panel::Branches) {
            View::Tags => self
                .selected_ref()
                .map(|(reference, _)| CheckoutOp::Checkout(reference)),
            View::RemoteBranches => self
                .selected_as_upstream()
                .map(|branch| choices::checkout_remote(&self.panels.branches.items, branch)),
            _ => {
                let Some(branch) = self
                    .panels
                    .branches
                    .selected()
                    .filter(|branch| !branch.head)
                else {
                    return vec![];
                };
                // git refuses to check out a branch another worktree has checked out.
                if let Some(worktree) = branch.other_worktree(&self.panels.worktrees.items) {
                    let path = worktree.path.clone();
                    if self.config.gui.skip_switch_worktree_on_checkout_warning {
                        return self.leave(Leaving::Open(Opening {
                            path,
                            going: Going::Across,
                            open_on: Some(OpenOn::LocalBranches),
                        }));
                    }
                    self.confirm(
                        "Switch to worktree",
                        format!(
                            "This branch is checked out by worktree {}. Do you want to \
                             switch to that worktree?",
                            worktree.name
                        ),
                        Confirmed::SwitchWorktree(path),
                    );
                    return vec![];
                }
                Some(CheckoutOp::Checkout(branch.name.clone()))
            }
        };
        if let Some(op) = op {
            return self.checkout(op);
        }
        vec![]
    }

    pub(super) fn copy_pull_request_url(&mut self) -> Vec<Effect> {
        let Some(branch) = self.panels.branches.selected() else {
            return vec![];
        };
        let url = match self.repository.pull_requests().of(&branch.name) {
            Some(pull_request) => Ok(pull_request.url.clone()),
            None => self.pull_request_url(&branch.name, &PullRequestInto::DefaultBranch),
        };
        match url {
            Ok(text) => vec![Effect::Copy {
                text,
                what: "Pull request URL".into(),
            }],
            Err(error) => {
                self.alert(error);
                vec![]
            }
        }
    }

    /// Offers the ways to pull that git has no default for. The upstream is set by now.
    fn offer_to_reconcile(&mut self, name: &str) {
        let pull = |reconcile| {
            Chosen::Do(Task::Sync(SyncOp::Pull {
                branch: name.to_owned(),
                upstream: None,
                reconcile: Some(reconcile),
            }))
        };
        self.open_menu(
            format!("'{name}' and its upstream have diverged"),
            [
                (
                    format!("Merge the upstream into '{name}'"),
                    Some('m'),
                    pull(Reconcile::Merge),
                ),
                (
                    format!("Rebase '{name}' onto the upstream"),
                    Some('r'),
                    pull(Reconcile::Rebase),
                ),
            ],
        );
    }

    pub(super) fn invalid_upstream(&mut self) -> Vec<Effect> {
        self.notice =
            Some("Invalid upstream. Must be in the format '<remote> <branchname>'".into());
        vec![]
    }

    /// lazygit's `promptForBaseGithubRepo`: asks which of `remotes` pull requests go into.
    pub(super) fn ask_for_base_remote(&mut self, remotes: Vec<HostedRemote>) {
        let items = remotes.into_iter().map(|remote| {
            let repo = format!("{}/{}", remote.repo.owner, remote.repo.name);
            (
                format!("{}  {repo}", remote.name),
                None,
                Chosen::SetBaseRemote(remote.name),
            )
        });
        self.open_menu("Select base repository for pull requests", items);
    }

    /// The pull request `G` opens: the one selected, or the selected branch's in the branches
    /// panel, else the checked-out branch's.
    pub(super) fn pull_request_to_open(&self) -> Option<&PullRequest> {
        let branch = match self.view(self.panels.focused) {
            View::PullRequests | View::ReviewFiles | View::ReviewCommits => {
                return Some(&self.reviews.list.selected()?.summary);
            }
            View::LocalBranches => self.panels.branches.selected(),
            _ => self.checked_out_branch(),
        }?;
        self.repository.pull_requests().of(&branch.name)
    }

    /// Whether the main pane, focused, shows the diff of commits, which a pull request may show.
    pub(super) fn shows_commit_diff(&self) -> bool {
        self.current_pane() == PaneId::Main
            && !self.is_reviewing()
            && (self.diffs.main().shown())
                .is_some_and(|shown| shown.diff.request.source.is_of_commits())
    }

    /// The diff of commits of a local branch the main pane shows, as its pull request would show
    /// it, from the panel beneath: lazygit's `PullRequestDiffContext`. That is the commits panel
    /// of the checked-out branch, a local branch's commits, or the files of a commit of either.
    pub(super) fn pull_request_diff(&self) -> Option<PullRequestDiff<'_>> {
        let of_branch = match (self.view(self.panels.focused), &self.panels.commit_files) {
            (View::Commits, _) => false,
            (View::BranchCommits, _) => true,
            (View::CommitFiles, Some(files)) if files.panel == Panel::Branches => true,
            (View::CommitFiles, Some(files))
                if files.panel == Panel::Commits && files.can_rebase =>
            {
                false
            }
            _ => return None,
        };
        // The range whose diff is shown, else the commit at the cursor, as `show_selected_commit`
        // has them.
        let (commits, ranged, listed) = if of_branch {
            // Which branch of a stack a commit is on shows only among all of its commits.
            if self.panels.filtering.is_some() {
                return None;
            }
            let branch_commits = self.panels.branch_commits.as_ref()?;
            let ranged = commit_range(&branch_commits.commits.listed).is_some()
                && !branch_commits.selects_both_sides();
            let listed = branch_commits.of.reference.strip_prefix("refs/heads/")?;
            (&branch_commits.commits.listed, ranged, listed)
        } else {
            let listed = self.checked_out_branch()?.name.as_str();
            (
                &self.panels.commits.listed,
                commit_range(&self.panels.commits.listed).is_some(),
                listed,
            )
        };
        let range = if ranged {
            commits.list.selected_range()
        } else {
            commits.list.selected..=commits.list.selected
        };
        if self.panels.filtering.is_none() {
            return self.repository.pull_requests().diff(
                &commits.items,
                range,
                listed,
                &self.panels.branches.items,
            );
        }
        let all = &self.all_commits().listed.items;
        let place = |index: usize| {
            let hash = &commits.items.get(index)?.hash;
            all.iter().position(|commit| commit.hash == *hash)
        };
        let range = place(*range.start())?..=place(*range.end())?;
        (self.repository.pull_requests()).diff(all, range, listed, &self.panels.branches.items)
    }

    /// The page of the pull request that shows the main pane's diff, at its selected line.
    fn pull_request_line_url(&self) -> Option<String> {
        let diff = self.pull_request_diff()?;
        let pull_request = self.repository.pull_requests().of(diff.branch)?;
        let main = &self.diffs.main();
        let lines = main.shown()?.diff_lines();
        let line = lines.get(main.selection()?.cursor)?.first()?;
        Some(self.forges.get(pull_request.provider)?.line_url(
            pull_request,
            &diff.commit_range()?,
            &line.path,
            pull_requests::pull_request_line(&line.kind),
        ))
    }

    fn pull_request_url(&self, from: &str, into: &PullRequestInto) -> Result<String, String> {
        pull_requests::page_to_create(
            from,
            into,
            &self.panels.branches.items,
            &self.panels.remotes.items,
            &self.config.services,
        )
    }

    pub(super) fn create_pull_request(
        &mut self,
        from: &str,
        into: &PullRequestInto,
    ) -> Vec<Effect> {
        match self.pull_request_url(from, into) {
            Ok(url) => vec![Effect::OpenLink(url)],
            Err(error) => {
                self.alert(error);
                vec![]
            }
        }
    }

    /// lazygit's `createPullRequestMenu`, for the selected branch and, where it is another, the
    /// checked-out one.
    pub(super) fn open_pull_request_menu(&mut self) {
        let Some(selected) = self
            .panels
            .branches
            .selected()
            .map(|branch| branch.name.clone())
        else {
            return;
        };
        let for_branch = |from: &str| {
            [
                (
                    format!("{from} → Default branch"),
                    None,
                    Chosen::CreatePullRequest {
                        from: from.to_owned(),
                        into: PullRequestInto::DefaultBranch,
                    },
                ),
                (
                    format!("{from} → Select branch"),
                    None,
                    Chosen::PickPullRequestRemote {
                        from: from.to_owned(),
                    },
                ),
            ]
        };
        let mut items = Vec::new();
        let checked_out = self.panels.branches.items.iter().find(|branch| branch.head);
        if let Some(checked_out) = checked_out.filter(|branch| branch.name != selected) {
            items.push((
                format!("{} → {selected}", checked_out.name),
                None,
                Chosen::CreatePullRequest {
                    from: checked_out.name.clone(),
                    into: PullRequestInto::UpstreamOf(selected.clone()),
                },
            ));
            items.extend(for_branch(&checked_out.name));
        }
        items.extend(for_branch(&selected));
        self.open_menu("View create pull request options", items);
    }

    /// Offers the remotes for local branch `from`'s pull request to go into, or the branches of
    /// the only one.
    pub(super) fn pick_pull_request_remote(&mut self, from: String) -> Vec<Effect> {
        if let Err(error) = pull_requests::upstream_of(&self.panels.branches.items, &from) {
            self.alert(error);
            return vec![];
        }
        if let [only] = &self.panels.remotes.items[..] {
            let remote = only.name.clone();
            return self.pick_pull_request_branch(from, &remote);
        }
        let items: Vec<_> = self
            .panels
            .remotes
            .items
            .iter()
            .map(|remote| {
                let then = Chosen::PickPullRequestBranch {
                    from: from.clone(),
                    remote: remote.name.clone(),
                };
                (remote.name.clone(), None, then)
            })
            .collect();
        self.open_menu("Select target remote", items);
        vec![]
    }

    /// Offers the branches of `remote` for local branch `from`'s pull request to go into.
    pub(super) fn pick_pull_request_branch(&mut self, from: String, remote: &str) -> Vec<Effect> {
        let upstream =
            pull_requests::upstream_of(&self.panels.branches.items, &from).map(str::to_owned);
        let found = self.panels.remotes.items.iter().find(|r| r.name == remote);
        let (upstream, remote) = match (upstream, found) {
            (Ok(upstream), Some(found)) => (upstream, found),
            (Err(error), _) => {
                self.alert(error);
                return vec![];
            }
            (_, None) => {
                self.alert(format!("A remote named '{remote}' does not exist"));
                return vec![];
            }
        };
        let title = format!("{upstream} → {}/", remote.name);
        let items: Vec<_> = remote
            .branches
            .iter()
            .map(|branch| {
                let then = Chosen::CreatePullRequest {
                    from: from.clone(),
                    into: PullRequestInto::Branch(branch.name.clone()),
                };
                (branch.name.clone(), None, then)
            })
            .collect();
        self.open_menu(title, items);
        vec![]
    }

    pub(super) fn checked_out_branch(&self) -> Option<&Branch> {
        rules::checked_out(&self.panels.branches.items)
    }

    /// The branches that pushing and pulling act on: those selected in the local branches, unlike
    /// lazygit, which acts on the checked-out one everywhere. Fails with why there are none.
    fn synced_branches(&self) -> Result<Vec<Branch>, &'static str> {
        let selected = if self.view(self.panels.focused) == View::LocalBranches {
            self.panels.branches.selected_items()
        } else {
            self.checked_out_branch().into_iter().collect()
        };
        if selected.is_empty() || selected.iter().any(|branch| branch.detached) {
            return Err(if selected.len() > 1 {
                "Selected item is not a branch"
            } else {
                rules::NO_BRANCH_CHECKED_OUT
            });
        }
        Ok(selected.into_iter().cloned().collect())
    }

    pub(super) fn remote(&self, name: &str) -> Option<&Remote> {
        self.panels
            .remotes
            .items
            .iter()
            .find(|remote| remote.name == name)
    }

    /// Asks for an upstream for `then`, offering `branch` of the remote lazygit suggests.
    pub(super) fn ask_for_upstream(&mut self, branch: &str, then: Prompted) {
        self.popups
            .show(self.upstream_prompt("Enter upstream", branch, then));
    }

    fn upstream_prompt(&self, title: &str, branch: &str, then: Prompted) -> Popup {
        let suggested = format!(
            "{} {branch}",
            choices::suggested_remote(&self.panels.remotes.items)
        );
        let title = format!("{title} as '<remote> <branchname>'");
        Popup::prompt(title, &suggested, then)
    }

    /// Pushes the branches selected in the local branches, or else the checked-out one, each on
    /// its own, so that one that asks something or fails doesn't keep the others from their push.
    pub(super) fn push(&mut self) -> Vec<Effect> {
        let branches = match self.synced_branches() {
            Ok(branches) => branches,
            Err(refused) => return self.refuse(refused),
        };
        let several = branches.len() > 1;
        if !branches.iter().all(Branch::is_real) {
            return self.refuse("There is nothing to push yet");
        }
        (branches.iter())
            .flat_map(|branch| self.push_branch(branch, several))
            .collect()
    }

    /// Pulls the checked-out branch if it is among those `push` would push, and fast-forwards the
    /// others, as git merges or rebases only into the checked-out one.
    pub(super) fn pull(&mut self) -> Vec<Effect> {
        let branches = match self.synced_branches() {
            Ok(branches) => branches,
            Err(refused) => return self.refuse(refused),
        };
        let (checked_out, others): (Vec<_>, Vec<_>) =
            branches.into_iter().partition(|branch| branch.head);
        let mut effects = Vec::new();
        if !others.is_empty() {
            let Some(fast_forward) = self.fast_forward(&others) else {
                return effects;
            };
            effects = fast_forward;
        }
        for branch in checked_out {
            let name = branch.name;
            if branch.upstream.is_none() {
                self.ask_for_upstream(&name.clone(), Prompted::PullUpstream { branch: name });
            } else {
                effects.extend(self.sync(SyncOp::Pull {
                    branch: name,
                    upstream: None,
                    reconcile: None,
                }));
            }
        }
        effects
    }

    /// Pushes `branch` as lazygit pushes the checked-out one: asking before forcing it over an
    /// upstream that has moved on, and for an upstream if it has none and `push.default` isn't
    /// `current`. One of `several` is named as it asks, once the questions before are answered.
    fn push_branch(&mut self, branch: &Branch, several: bool) -> Vec<Effect> {
        let name = branch.name.clone();
        match choices::push(branch, self.repository.pushes_to_current()) {
            PushChoice::Force(replaced) => {
                let whose = if several {
                    format!("'{name}'")
                } else {
                    "Your branch".into()
                };
                self.open(Self::force_push_popup(
                    &format!("{whose} has diverged from the remote branch."),
                    name,
                    replaced,
                    PushTarget::Upstream,
                ));
                vec![]
            }
            PushChoice::Push(target) => self.sync(SyncOp::Push {
                branch: name,
                lease: None,
                target,
            }),
            PushChoice::AskForUpstream => {
                let title = if several {
                    format!("Enter upstream of '{name}'")
                } else {
                    "Enter upstream".into()
                };
                let then = Prompted::PushUpstream {
                    branch: name.clone(),
                };
                self.open(self.upstream_prompt(&title, &name, then));
                vec![]
            }
        }
    }

    /// Asks whether to force push `branch` over `replaced`, as it has `diverged`.
    fn force_push_popup(
        diverged: &str,
        branch: String,
        replaced: RemoteTip,
        target: PushTarget,
    ) -> Popup {
        Popup::confirm(
            "Force push",
            format!("{diverged} Force push?"),
            Confirmed::Do(Task::Sync(SyncOp::Push {
                branch,
                lease: Some(replaced),
                target,
            })),
        )
    }

    pub(super) fn current_branch(&self) -> Option<&str> {
        match self.repository.head() {
            Some(Head::Branch(name)) => Some(name),
            _ => None,
        }
    }

    /// lazygit's tag prompt: the commit message panel naming a tag of `at`, or of `HEAD`.
    pub(super) fn open_tag_popup(&mut self, at: Option<String>) {
        self.popups.show(Popup::CommitMessage(CommitMessage::new(
            "",
            "",
            Purpose::Tag { at },
        )));
    }

    /// lazygit's `viewCommits`: loads the selected branch's or tag's commits, to show in place of
    /// the branches.
    pub(super) fn open_branch_commits(&mut self) -> Vec<Effect> {
        self.selected_ref()
            .map(|(reference, _)| self.open_commits(CommitsOf::new(reference)))
            .into_iter()
            .collect()
    }

    /// The full name of the branch or tag selected, which no other ref can be taken for, and its
    /// short one.
    pub(super) fn selected_ref(&self) -> Option<(String, String)> {
        match self.view(self.panels.focused) {
            View::LocalBranches => self
                .panels
                .branches
                .selected()
                .filter(|branch| !branch.detached)
                .map(|branch| (format!("refs/heads/{}", branch.name), branch.name.clone())),
            View::RemoteBranches => self
                .selected_remote_branch()
                .map(|branch| (format!("refs/remotes/{branch}"), branch)),
            View::Tags => self
                .panels
                .tags
                .selected()
                .map(|tag| (format!("refs/tags/{}", tag.name), tag.name.clone())),
            _ => None,
        }
    }

    /// Shows the first commits `of` a branch or tag that the filter of the log leaves.
    pub(super) fn open_commits(&mut self, of: CommitsOf) -> Effect {
        let of = CommitsOf {
            filter: self.log_filter().cloned(),
            ..of
        };
        self.panels.branch_commits_wanted = Some(of.clone());
        Effect::Core(Command::LoadBranchCommits {
            of,
            limit: Some(COMMIT_LIMIT),
            reload: false,
        })
    }

    /// lazygit's `CreateGitResetMenu`, for resets to `reference`, shown as `name`.
    pub(super) fn open_reset_menu(&mut self, name: &str, reference: &str) {
        let modes = [
            ("Mixed reset", 'm', ResetMode::Mixed),
            ("Soft reset", 's', ResetMode::Soft),
            ("Hard reset", 'h', ResetMode::Hard),
        ];
        let items = modes.map(|(label, key, mode)| {
            let to = reference.to_owned();
            let head = self.head_commit();
            reset_item((label, key, Reset::To { to, mode, head }))
        });
        let current = self.current_branch().unwrap_or("HEAD");
        self.open_menu(format!("Reset '{current}' to {name}"), items);
    }

    /// lazygit's merge of the selected branch into the checked-out one, once the repository says
    /// how it would go.
    pub(super) fn merge_into_current_branch(&mut self) -> Vec<Effect> {
        let branch = match self.view(self.panels.focused) {
            View::RemoteBranches => self.selected_remote_branch(),
            _ => self
                .panels
                .branches
                .selected()
                .map(|branch| branch.name.clone()),
        };
        branch
            .map(|value| Effect::Core(Command::PlanMerge(value)))
            .into_iter()
            .collect()
    }

    /// lazygit's `RebaseOntoRef` menu, for rebases onto `branch`, shown as `name`, or onto
    /// `base_branch`.
    pub(super) fn open_rebase_menu(
        &mut self,
        branch: &str,
        name: &str,
        base_branch: Option<String>,
    ) {
        let onto = |branch: &str, interactive| {
            let rebase = RebaseOnto {
                branch: branch.to_owned(),
                marked_base: self.marked_base.clone(),
                interactive,
            };
            Chosen::Do(Task::Rebase(RebaseOp::Onto(rebase)))
        };
        let checked_out = self
            .current_branch()
            .map(|name| format!("refs/heads/{name}"));
        let is_itself = branch == checked_out.as_deref().unwrap_or("HEAD");
        let onto_selected = |interactive| {
            if is_itself {
                Chosen::Refused("You cannot rebase a branch onto itself".into())
            } else {
                onto(branch, interactive)
            }
        };
        let (base_name, onto_base) = match &base_branch {
            Some(base) => (short_ref_name(base), onto(base, false)),
            None => (NO_BASE_BRANCH, Chosen::Refused(NO_BASE_BRANCH.into())),
        };
        let items = [
            (
                format!("Simple rebase onto '{name}'"),
                Some('s'),
                onto_selected(false),
            ),
            (
                format!("Interactive rebase onto '{name}'"),
                Some('i'),
                onto_selected(true),
            ),
            (
                format!("Rebase onto base branch ({base_name})"),
                Some('b'),
                onto_base,
            ),
        ];
        let current = self.current_branch().unwrap_or("HEAD");
        let from = match self.marked_base {
            Some(_) => " from marked base",
            None => "",
        };
        self.open_menu(format!("Rebase '{current}'{from}"), items);
    }

    /// lazygit's `viewUpstreamOptions` menu, for local branch `name` and its `base_branch`. As there,
    /// it is the checked-out branch that is reset or rebased, so each item says which it changes.
    pub(super) fn open_upstream_options(&mut self, name: &str, base_branch: Option<String>) {
        let mut branches = self.panels.branches.items.iter();
        let Some(branch) = branches.find(|branch| branch.is_real() && branch.name == name) else {
            self.notice = Some(BRANCH_GONE.into());
            return;
        };
        let stored = branch.upstream.as_ref().filter(|it| it.is_stored());
        let with_upstream = |chosen: &dyn Fn(String, String) -> Chosen| match stored {
            Some(upstream) => chosen(upstream.name().to_owned(), upstream.reference.clone()),
            None => Chosen::Refused(
                "The selected branch has no upstream (or the upstream is not stored locally)"
                    .into(),
            ),
        };
        let divergence = |from| {
            Chosen::ViewCommits(CommitsOf {
                reference: format!("refs/heads/{name}"),
                diverged_from: Some(from),
                filter: None,
            })
        };
        let upstream_name = stored.map_or_else(
            || format!("upstream of '{name}'"),
            |upstream| upstream.name().to_owned(),
        );
        let base_name = base_branch
            .as_deref()
            .map_or(NO_BASE_BRANCH, short_ref_name);
        let current = self.current_branch().unwrap_or("HEAD");
        let items = [
            (
                "View divergence from upstream".to_owned(),
                None,
                with_upstream(&|_, reference| divergence(reference)),
            ),
            (
                format!("View divergence from base branch ({base_name})"),
                Some('b'),
                match &base_branch {
                    Some(base) => divergence(base.clone()),
                    None => Chosen::Refused(NO_BASE_BRANCH.into()),
                },
            ),
            (
                format!("Unset upstream of '{name}'"),
                Some('u'),
                match branch.upstream {
                    Some(_) => Chosen::Do(Task::Branch(BranchOp::UnsetUpstream(name.to_owned()))),
                    None => Chosen::Refused("The selected branch has no upstream".into()),
                },
            ),
            (
                format!("Set upstream of '{name}'"),
                Some('s'),
                Chosen::SetUpstream(name.to_owned()),
            ),
            (
                format!("Reset '{current}' onto {upstream_name}"),
                Some('g'),
                with_upstream(&|name, reference| Chosen::ResetTo { name, reference }),
            ),
            (
                format!("Rebase '{current}' onto {upstream_name}"),
                Some('r'),
                match rules::rebase_onto_refusal(self.operation(), None) {
                    Some(refused) => Chosen::Refused(refused.into()),
                    None => {
                        with_upstream(&|name, reference| Chosen::RebaseOnto { name, reference })
                    }
                },
            ),
        ];
        self.open_menu("Upstream options", items);
    }

    /// lazygit's merge menu: a regular merge as git prefers it first, the other kind second, and
    /// squash merges, each refused where it can't be done.
    pub(super) fn open_merge_menu(&mut self, branch: &str, plan: MergePlan) {
        let merges = choices::merges(
            plan,
            branch,
            self.branch_worked_on().unwrap_or("HEAD"),
            self.panels.files.tree.files(),
            &self.config.git.merging.squash_merge_message,
        );
        let items = merges
            .into_iter()
            .enumerate()
            .map(|(index, (kind, merge))| {
                let (label, key) = match kind {
                    MergeKind::FastForward => ("Regular merge (fast-forward)", 'f'),
                    MergeKind::Commit => ("Regular merge (with merge commit)", 'n'),
                    MergeKind::SquashUncommitted => ("Squash merge and leave uncommitted", 's'),
                    MergeKind::Squash => ("Squash merge and commit", 'S'),
                };
                let key = if index == 0 { 'm' } else { key };
                let chosen = merge.map_or_else(Chosen::Refused, |op| Chosen::Do(Task::Rebase(op)));
                (label, Some(key), chosen)
            });
        let items: Vec<_> = items.collect();
        self.open_menu("Merge", items);
    }

    /// Deletes branches, with their remote ones as a sync, since that can ask for credentials.
    pub(super) fn delete(&mut self, deletion: BranchDeletion) -> Vec<Effect> {
        if deletion.upstreams.is_empty() {
            self.send_change(Change::Branch(BranchOp::Delete(deletion)))
        } else {
            self.sync(SyncOp::DeleteBranches(deletion))
        }
    }

    /// Asks again about `deletion`, as lazygit asks first, if it would lose commits or more of
    /// the worktrees it removes than was accepted.
    fn deletion_failed(&mut self, failure: BranchFailure, mut deletion: BranchDeletion) {
        match failure {
            BranchFailure::NotMerged => {
                let prompt = match deletion.names.as_slice() {
                    [name] => {
                        format!("'{name}' is not fully merged. Are you sure you want to delete it?")
                    }
                    _ => "Some of the selected branches are not fully merged. Are you sure you \
                          want to delete them?"
                        .into(),
                };
                self.open(Popup::confirm(
                    "Force delete branch",
                    prompt,
                    Confirmed::DeleteBranches(BranchDeletion {
                        force: true,
                        ..deletion
                    }),
                ));
            }
            BranchFailure::Losing(losses) => {
                if let LeftWorktrees::Remove { accepted, .. } = &mut deletion.worktrees {
                    *accepted = losses;
                }
                self.confirm_losing(Confirmed::DeleteBranches(deletion));
            }
            // Only checkouts fail so.
            BranchFailure::NotFound | BranchFailure::ChangesInTheWay { .. } => {}
            BranchFailure::Failed(error) => self.alert(error),
        }
    }

    /// lazygit's `delete` menu for the selected branches: deleting them, their remote branches
    /// or both.
    pub(super) fn offer_branch_deletion(&mut self) {
        let branches = self.panels.branches.selected_items();
        let (title, several) = match branches.as_slice() {
            [] => return,
            [branch] => (format!("Delete branch '{}'?", branch.name), false),
            _ => ("Delete selected branches?".into(), true),
        };
        let DeletionChoices {
            local,
            remote,
            both,
        } = choices::deletions(&branches);
        let refused = |why: &str| Chosen::Refused(why.into());
        let local = local.map_or_else(refused, |()| Chosen::DeleteBranches(Vec::new()));
        let remote = remote.map_or_else(refused, Chosen::DeleteRemoteBranches);
        let both = both.map_or_else(refused, Chosen::DeleteBranches);
        let branches = if several { "branches" } else { "branch" };
        self.open_menu(
            title,
            [
                (format!("Delete local {branches}"), Some('c'), local),
                (format!("Delete remote {branches}"), Some('r'), remote),
                (
                    format!("Delete local and remote {branches}"),
                    Some('b'),
                    both,
                ),
            ],
        );
    }

    /// lazygit's `localDelete` of the selected branches, or with `upstreams` its
    /// `localAndRemoteDelete`, deleting those remote branches first so that the local ones are
    /// kept if that fails. Unlike there, branches checked out in other worktrees can be deleted
    /// several at a time.
    pub(super) fn delete_branches(&mut self, upstreams: Vec<NewUpstream>) -> Vec<Effect> {
        let branches = self.panels.branches.selected_items();
        let deletion = choices::local_deletion(&branches, upstreams, &self.panels.worktrees.items);
        let (by, remove, detach) = match deletion {
            LocalDeletion::Free(deletion) => {
                let prompt = match (deletion.names.as_slice(), deletion.upstreams.as_slice()) {
                    (_, []) => return self.delete(deletion),
                    ([name], [NewUpstream { remote, branch }]) => format!(
                        "Are you sure you want to delete both '{name}' from your machine, and \
                         '{branch}' from '{remote}'?"
                    ),
                    _ => "Are you sure you want to delete both the selected branches from your \
                          machine, and their remote branches from their respective remotes?"
                        .into(),
                };
                self.confirm(
                    "Delete local and remote branch",
                    prompt,
                    Confirmed::DeleteBranches(deletion),
                );
                return vec![];
            }
            LocalDeletion::CheckedOut { by, remove, detach } => (by, remove, detach),
        };
        let (checked_out, worktrees): (Vec<&str>, Vec<&Worktree>) = by.into_iter().unzip();
        let worktree_names: Vec<&str> = worktrees
            .iter()
            .map(|worktree| worktree.name.as_str())
            .collect();
        let title = match (checked_out.as_slice(), worktree_names.as_slice()) {
            ([branch], [worktree]) => {
                format!("Branch {branch} is checked out by worktree {worktree}")
            }
            _ => format!(
                "Branches {} are checked out by worktrees {}",
                checked_out.join(", "),
                worktree_names.join(", ")
            ),
        };
        let worktrees = if worktrees.len() == 1 {
            "worktree"
        } else {
            "worktrees"
        };
        let branches = if remove.names.len() == 1 {
            "branch"
        } else {
            "branches"
        };
        let branches = if remove.upstreams.is_empty() {
            branches.to_owned()
        } else {
            format!("local and remote {branches}")
        };
        let delete = |deletion| Chosen::Do(Task::Branch(BranchOp::Delete(deletion)));
        self.open_menu(
            title,
            [
                (
                    format!("Remove {worktrees} and delete {branches}"),
                    Some('r'),
                    delete(remove),
                ),
                (
                    format!("Detach {worktrees} and delete {branches}"),
                    Some('d'),
                    detach.map_or_else(Chosen::Refused, delete),
                ),
            ],
        );
        vec![]
    }

    /// Asks before deleting `branches` from their remotes, as lazygit's `ConfirmDeleteRemote`.
    pub(super) fn confirm_remote_deletion(&mut self, branches: Vec<NewUpstream>) {
        let (title, prompt) = match branches.as_slice() {
            [] => return,
            [NewUpstream { remote, branch }] => (
                format!("Delete branch '{branch}'?"),
                format!(
                    "Are you sure you want to delete the remote branch '{branch}' from \
                     '{remote}'?"
                ),
            ),
            _ => (
                "Delete selected branches?".into(),
                "Are you sure you want to delete the remote branches of the selected branches \
                 from their respective remotes?"
                    .into(),
            ),
        };
        let delete = Confirmed::Do(Task::Sync(SyncOp::DeleteRemoteBranches(branches)));
        self.confirm(title, prompt, delete);
    }

    /// lazygit's `fastForward` for `branches`, refusing all of them, with `None`, if one's
    /// upstream status says it can't be done.
    pub(super) fn fast_forward(&mut self, branches: &[Branch]) -> Option<Vec<Effect>> {
        if let Some(refused) = branches
            .iter()
            .find_map(|branch| rules::fast_forward_refusal(branch))
        {
            self.alert(refused.into());
            return None;
        }
        let names = branches.iter().map(|branch| branch.name.clone()).collect();
        Some(self.sync(SyncOp::FastForward(names)))
    }

    /// The selected branch of the remote the remotes tab shows, such as `origin/main`.
    pub(super) fn selected_remote_branch(&self) -> Option<String> {
        self.selected_as_upstream().map(|branch| branch.name())
    }

    /// Checks out as `op` says.
    pub(super) fn checkout(&mut self, op: CheckoutOp) -> Vec<Effect> {
        self.show_local_branches_and_send(Change::Branch(BranchOp::Checkout(op)))
    }

    /// Sends `checkout`, a change that checks out, once the local branches are focused for its
    /// status to show there, as lazygit's `CheckoutRef`.
    pub(super) fn show_local_branches_and_send(&mut self, checkout: Change) -> Vec<Effect> {
        self.panels.branches_tab = BranchesTab::Local;
        self.panels.remote_branches = None;
        self.panels.branch_commits = None;
        if self.commit_files_in(Panel::Branches) {
            self.panels.commit_files = None;
        }
        let mut effects = self.focus_side_panel(Panel::Branches);
        // Focusing renders only a changed selection, not what the tab shows in place of another.
        effects.extend(self.show_selected_diff());
        effects.extend(self.send_change(checkout));
        effects
    }

    fn selected_as_upstream(&self) -> Option<NewUpstream> {
        let open = self.panels.remote_branches.as_ref()?;
        Some(NewUpstream {
            remote: open.remote.clone(),
            branch: open.branches.selected()?.name.clone(),
        })
    }

    /// How many of a branch's commits the branches panel has room for, whatever it shows now, beside
    /// the headings if they `diverged`.
    fn branch_commits_height(&self, diverged: bool) -> usize {
        let rows = usize::from(layout::inner(self.areas().panel(Panel::Branches)).height);
        rows.saturating_sub(divergence_headings(diverged))
    }

    /// How many headings `view` has among its rows.
    pub(super) fn headings_in(&self, view: View) -> usize {
        divergence_headings(self.local_from(view).is_some())
    }

    pub fn branch_look(&self) -> BranchLook<'_> {
        BranchLook {
            theme: &self.theme,
            colors: &self.branch_colors,
            icons: self.icons(),
        }
    }

    /// Renders the selected local branch's log again if it is shown under another header than
    /// its pull request's now.
    pub(super) fn show_pull_request_header(&mut self) -> Vec<Effect> {
        let log = self.selected_branch_log();
        let rendered = self.diffs.main().latest_request();
        if self.view(self.panels.focused) == View::LocalBranches
            && self.compared_range().is_none()
            && rendered.map(|request| &request.source) != log.as_ref()
        {
            self.show_selected_branch()
        } else {
            Vec::new()
        }
    }

    /// Renders the selected branch's log in the main pane, or a remote branch's.
    pub(super) fn show_selected_branch(&mut self) -> Vec<Effect> {
        let shown = self
            .selected_branch_log()
            .map(|log| (BString::default(), Vec::new(), log));
        // A log is no diff for a diff renderer to draw.
        self.show_in_main(shown, None)
    }

    /// The log of the selected branch, under its pull request's header, or a remote branch's.
    fn selected_branch_log(&self) -> Option<Source> {
        match self.view(Panel::Branches) {
            View::LocalBranches => self.panels.branches.selected().and_then(|branch| {
                let header = self
                    .repository
                    .pull_requests()
                    .shown(&branch.name, &self.config.git.main_branches)
                    .map(|pull_request| {
                        branches::pull_request_header(
                            pull_request,
                            &self.forges,
                            &self.theme.palette,
                            self.icons(),
                        )
                    });
                Some(Source::Log {
                    branch: branch.revision()?,
                    header,
                })
            }),
            _ => self.selected_ref().map(|(branch, _)| Source::Log {
                branch,
                header: None,
            }),
        }
    }

    /// Asks for the name of a branch off the selected branch or commit.
    pub(super) fn ask_for_new_branch(&mut self) {
        let from = match self.view(self.panels.focused) {
            View::LocalBranches => (self.panels.branches.selected())
                .map(|branch| (branch.name.clone(), branch.revision())),
            view => (self.selected_commit_name(view)).map(|(hash, subject)| {
                let name = format!("{} {subject}", short_hash(hash));
                (name, Some(hash.to_owned()))
            }),
        };
        if let Some((name, base)) = from {
            self.ask(new_branch_prompt(&name), "", Prompted::NewBranch { base });
        }
    }

    pub(super) fn ask_to_rename_branch(&mut self) {
        if let Some(branch) = self.panels.branches.selected() {
            self.ask(
                "Enter new branch name for branch",
                branch.name.clone(),
                Prompted::RenameBranch {
                    from: branch.name.clone(),
                },
            );
        }
    }

    /// lazygit's `CreateCheckoutMenu`: the selected commit, or a branch at it.
    pub(super) fn offer_commit_checkout(&mut self) {
        let Some((hash, _)) = self.selected_commit_name(self.view(self.panels.focused)) else {
            return;
        };
        let checkout = |name: &str| {
            Chosen::Do(Task::Branch(BranchOp::Checkout(CheckoutOp::Checkout(
                name.to_owned(),
            ))))
        };
        let mut items = vec![(
            format!("Checkout commit {} as detached head", short_hash(hash)),
            Some('d'),
            checkout(hash),
        )];
        let branches = (self.panels.branches.items.iter())
            .filter(|branch| branch.is_real() && !branch.head && branch.hash == hash);
        items.extend(branches.enumerate().map(|(index, branch)| {
            let label = format!("Checkout branch '{}'", branch.name);
            let key = char::from_digit(index as u32 + 1, 10);
            (label, key, checkout(&branch.name))
        }));
        if items.len() == 1 {
            let refused = Chosen::Refused("No branches found at selected commit.".into());
            items.push(("Checkout branch".to_owned(), Some('1'), refused));
        }
        self.open_menu("Checkout branch or commit", items);
    }

    pub(super) fn force_checkout_selected(&mut self) -> Vec<Effect> {
        let branch = self
            .panels
            .branches
            .selected()
            .filter(|branch| branch.is_real());
        branch
            .map(|branch| CheckoutOp::ForceCheckout(branch.name.clone()))
            .map(|op| self.checkout(op))
            .unwrap_or_default()
    }

    /// lazygit's `MoveCommitsToNewBranch`: a main branch's commits can only stay where they are,
    /// while another's may also go off its base branch.
    pub(super) fn move_commits_to_new_branch(&mut self) -> Vec<Effect> {
        if let Some(refused) = rules::move_commits_refusal(self.checked_out_branch()) {
            return self.refuse(refused);
        }
        let Some(branch) = self.current_branch().map(str::to_owned) else {
            return vec![];
        };
        if !self.config.git.main_branches.contains(&branch) {
            return vec![Effect::Core(Command::PlanMoveCommits(branch))];
        }
        self.confirm(
            MOVE_COMMITS,
            format!(
                "This will take all unpushed commits and move them to a new branch (off of \
                 {branch}). It will then take {branch} back to its upstream branch. Do you want to \
                 continue?"
            ),
            Confirmed::NameBranchToMoveTo(branch),
        );
        vec![]
    }

    pub(super) fn open_move_commits_menu(&mut self, branch: &str, base_branch: Option<String>) {
        let name_it = |from: &str, base| Chosen::Prompt {
            title: new_branch_prompt(from),
            then: Prompted::MoveCommits { base },
        };
        let base_name = (base_branch.as_deref()).map_or(NO_BASE_BRANCH, short_ref_name);
        let items = [
            (
                format!("New branch from base branch ({base_name})"),
                Some('b'),
                match &base_branch {
                    Some(base) => name_it(base_name, Some(base.clone())),
                    None => Chosen::Refused(NO_BASE_BRANCH.into()),
                },
            ),
            (
                format!("New branch stacked on current branch ({branch})"),
                Some('s'),
                name_it(branch, None),
            ),
        ];
        self.open_menu(MOVE_COMMITS, items);
    }

    pub(super) fn ask_to_edit_remote(&mut self) {
        if let Some(remote) = self.panels.remotes.selected() {
            let name = remote.name.clone();
            self.ask(
                format!("Enter updated remote name for {name}:"),
                name.clone(),
                Prompted::EditRemoteName { name },
            );
        }
    }

    pub(super) fn confirm_removing_remote(&mut self) {
        if let Some(remote) = self.panels.remotes.selected() {
            self.confirm(
                "Remove remote",
                "Are you sure you want to remove remote?",
                Confirmed::RemoveRemote(remote.name.clone()),
            );
        }
    }

    pub(super) fn delete_selected_remote_branches(&mut self) {
        if let Some(open) = &self.panels.remote_branches {
            let branches = open
                .branches
                .selected_items()
                .iter()
                .map(|branch| NewUpstream {
                    remote: open.remote.clone(),
                    branch: branch.name.clone(),
                })
                .collect();
            self.confirm_remote_deletion(branches);
        }
    }

    pub(super) fn confirm_deleting_tag(&mut self) {
        if let Some(tag) = self.panels.tags.selected() {
            self.confirm(
                format!("Delete tag '{}'?", tag.name),
                "Are you sure you want to delete the local tag?",
                Confirmed::DeleteTag(tag.name.clone()),
            );
        }
    }

    pub(super) fn ask_where_to_push_tag(&mut self) {
        if let Some(tag) = self.panels.tags.selected() {
            self.ask(
                format!("Remote to push tag '{}' to:", tag.name),
                choices::suggested_remote(&self.panels.remotes.items).to_owned(),
                Prompted::PushTag {
                    tag: tag.name.clone(),
                },
            );
        }
    }

    pub(super) fn fast_forward_selected(&mut self) -> Vec<Effect> {
        let branches: Vec<_> = (self.panels.branches.selected_items().into_iter())
            .cloned()
            .collect();
        if branches.is_empty() {
            return vec![];
        }
        self.fast_forward(&branches).unwrap_or_default()
    }

    pub(super) fn plan_rebase_onto_selected(&mut self) -> Vec<Effect> {
        let detached = || {
            let branch = self.panels.branches.selected()?;
            (branch.detached && self.view(self.panels.focused) == View::LocalBranches)
                .then(|| ("HEAD".to_owned(), branch.name.clone()))
        };
        self.selected_ref()
            .or_else(detached)
            .map(|(branch, name)| Effect::Core(Command::PlanRebase { branch, name }))
            .into_iter()
            .collect()
    }

    pub(super) fn plan_upstream_options(&mut self) -> Vec<Effect> {
        let branch = self.panels.branches.selected();
        branch
            .map(|branch| Effect::Core(Command::FindBaseBranch(branch.name.clone())))
            .into_iter()
            .collect()
    }

    pub(super) fn create_pull_request_of_selected(&mut self) -> Vec<Effect> {
        let Some(branch) = self.panels.branches.selected() else {
            return vec![];
        };
        let from = branch.name.clone();
        self.create_pull_request(&from, &PullRequestInto::DefaultBranch)
    }

    pub(super) fn open_pull_request(&mut self) -> Vec<Effect> {
        self.pull_request_to_open()
            .map(|pull_request| Effect::OpenLink(pull_request.url.clone()))
            .into_iter()
            .collect()
    }

    pub(super) fn open_pull_request_at_line(&mut self) -> Vec<Effect> {
        self.pull_request_line_url()
            .map(Effect::OpenLink)
            .into_iter()
            .collect()
    }

    pub(super) fn confirm_setting_upstream(&mut self) {
        if let (Some(branch), Some(upstream)) =
            (self.checked_out_branch(), self.selected_as_upstream())
        {
            let branch = branch.name.clone();
            self.confirm(
                "Set upstream branch",
                format!(
                    "Are you sure you want to set the upstream branch of '{branch}' to \
                     '{}'?",
                    upstream.name()
                ),
                Confirmed::Do(Task::Branch(BranchOp::SetUpstream { branch, upstream })),
            );
        }
    }

    pub(super) fn reset_to_upstream(&mut self) {
        if let Some(branch) = self.checked_out_branch()
            && let Some(upstream) = &branch.upstream
        {
            let upstream = upstream.clone();
            self.open_reset_menu(upstream.name(), &upstream.reference);
        }
    }

    pub(super) fn reset_to_selected(&mut self) {
        let commit = self.selected_hash(self.view(self.panels.focused));
        let commit = commit.map(|hash| (hash.to_owned(), short_hash(hash).to_owned()));
        if let Some((reference, name)) = commit.or_else(|| self.selected_ref()) {
            self.open_reset_menu(&name, &reference);
        }
    }

    pub(super) fn remote_done(&mut self, op: RemoteOp, result: Result<(), String>) -> Vec<Effect> {
        match (result, op) {
            (Err(error), _) => self.alert(error),
            // As lazygit, a remote added is fetched at once.
            (Ok(()), RemoteOp::Add { name, .. }) => return self.sync(SyncOp::FetchRemote(name)),
            (Ok(()), _) => {}
        }
        vec![]
    }

    pub(super) fn local_branches_keys(&self) -> Vec<ViewKey<'_>> {
        let keys = &self.config.keybinding;
        let universal = &keys.universal;
        vec![
            (
                &universal.select,
                Action::Branch(BranchAction::Checkout),
                Some("Checkout"),
            ),
            (
                &universal.new,
                Action::Branch(BranchAction::New),
                Some("New branch"),
            ),
            (
                &keys.branches.move_commits_to_new_branch,
                Action::Branch(BranchAction::MoveCommitsToNew),
                None,
            ),
            (
                &universal.remove,
                Action::Branch(BranchAction::Delete),
                Some("Delete"),
            ),
            (
                &keys.branches.checkout_branch_by_name,
                Action::Branch(BranchAction::CheckoutByName),
                None,
            ),
            (
                &keys.branches.checkout_previous_branch,
                Action::Branch(BranchAction::CheckoutPrevious),
                None,
            ),
            (
                &keys.branches.force_checkout_branch,
                Action::Branch(BranchAction::ForceCheckout),
                None,
            ),
            (
                &keys.branches.rename_branch,
                Action::Branch(BranchAction::Rename),
                None,
            ),
            (
                &keys.branches.fast_forward,
                Action::Branch(BranchAction::FastForward),
                None,
            ),
            (
                &keys.branches.rebase_branch,
                Action::Branch(BranchAction::RebaseOnto),
                Some("Rebase"),
            ),
            (
                &keys.branches.merge_into_current_branch,
                Action::Branch(BranchAction::MergeIntoCurrent),
                Some("Merge"),
            ),
            (
                &keys.commits.view_reset_options,
                Action::Branch(BranchAction::ResetToSelected),
                Some("Reset"),
            ),
            (
                &keys.branches.set_upstream,
                Action::Branch(BranchAction::UpstreamOptions),
                Some("Upstream"),
            ),
            (
                &keys.branches.create_pull_request,
                Action::PullRequest(PullRequestAction::Create),
                None,
            ),
            (
                &keys.branches.view_pull_request_options,
                Action::PullRequest(PullRequestAction::CreateOptions),
                None,
            ),
            (
                &keys.branches.copy_pull_request_url,
                Action::PullRequest(PullRequestAction::CopyUrl),
                None,
            ),
            (
                &universal.copy_to_clipboard,
                Action::Copy(CopyAction::Selected),
                None,
            ),
            (
                &universal.open_diff_tool,
                Action::Diff(DiffAction::OpenTool),
                None,
            ),
            (
                &keys.branches.open_pull_request_in_browser,
                Action::PullRequest(PullRequestAction::Open),
                None,
            ),
            (
                &universal.go_into,
                Action::Branch(BranchAction::OpenCommits),
                None,
            ),
            (
                &keys.commits.view_bisect_options,
                Action::Commit(CommitAction::BisectOptions),
                None,
            ),
        ]
    }

    pub(super) fn remotes_keys(&self) -> Vec<ViewKey<'_>> {
        let keys = &self.config.keybinding;
        let universal = &keys.universal;
        vec![
            (
                &universal.go_into,
                Action::Remote(RemoteAction::Open),
                Some("View branches"),
            ),
            (
                &universal.new,
                Action::Remote(RemoteAction::New),
                Some("New remote"),
            ),
            (
                &universal.remove,
                Action::Remote(RemoteAction::Remove),
                Some("Remove"),
            ),
            (
                &universal.edit,
                Action::Remote(RemoteAction::Edit),
                Some("Edit"),
            ),
            (
                &keys.branches.fetch_remote,
                Action::Remote(RemoteAction::FetchSelected),
                Some("Fetch"),
            ),
        ]
    }

    pub(super) fn remote_branches_keys(&self) -> Vec<ViewKey<'_>> {
        let keys = &self.config.keybinding;
        let universal = &keys.universal;
        vec![
            (
                &universal.select,
                Action::Branch(BranchAction::Checkout),
                Some("Checkout"),
            ),
            (
                &keys.branches.rebase_branch,
                Action::Branch(BranchAction::RebaseOnto),
                Some("Rebase"),
            ),
            (
                &keys.branches.merge_into_current_branch,
                Action::Branch(BranchAction::MergeIntoCurrent),
                Some("Merge"),
            ),
            (
                &keys.commits.view_reset_options,
                Action::Branch(BranchAction::ResetToSelected),
                None,
            ),
            (
                &universal.remove,
                Action::Remote(RemoteAction::DeleteBranches),
                Some("Delete"),
            ),
            (
                &keys.branches.set_upstream,
                Action::Branch(BranchAction::SetAsUpstream),
                Some("Set as upstream"),
            ),
            (
                &universal.return_,
                Action::Navigate(Navigation::CloseRemote),
                None,
            ),
            (
                &universal.go_into,
                Action::Branch(BranchAction::OpenCommits),
                None,
            ),
            (
                &universal.copy_to_clipboard,
                Action::Copy(CopyAction::Selected),
                None,
            ),
            (
                &universal.open_diff_tool,
                Action::Diff(DiffAction::OpenTool),
                None,
            ),
            (
                &keys.commits.view_bisect_options,
                Action::Commit(CommitAction::BisectOptions),
                None,
            ),
        ]
    }

    /// The keys of commits that aren't the checked-out branch's, which `close` goes back from.
    pub(super) fn listed_commits_keys(&self, close: Action) -> Vec<ViewKey<'_>> {
        let keys = &self.config.keybinding;
        let universal = &keys.universal;
        vec![
            (
                &universal.go_into,
                Action::Commit(CommitAction::OpenFiles),
                None,
            ),
            (
                &keys.commits.checkout_commit,
                Action::Commit(CommitAction::Checkout),
                Some("Checkout"),
            ),
            (&universal.new, Action::Branch(BranchAction::New), None),
            (
                &keys.commits.view_reset_options,
                Action::Branch(BranchAction::ResetToSelected),
                Some("Reset"),
            ),
            (
                &keys.commits.cherry_pick_copy,
                Action::Commit(CommitAction::Copy),
                Some("Copy (cherry-pick)"),
            ),
            (
                &keys.commits.reset_cherry_pick,
                Action::Commit(CommitAction::ResetCopied),
                None,
            ),
            (
                &universal.copy_to_clipboard,
                Action::Copy(CopyAction::Selected),
                None,
            ),
            (
                &universal.open_diff_tool,
                Action::Diff(DiffAction::OpenTool),
                None,
            ),
            (
                &keys.commits.copy_commit_attribute_to_clipboard,
                Action::Copy(CopyAction::CommitMenu),
                None,
            ),
            (
                &keys.commits.open_in_browser,
                Action::Commit(CommitAction::OpenInBrowser),
                None,
            ),
            (&universal.return_, close, None),
            (
                &keys.commits.view_bisect_options,
                Action::Commit(CommitAction::BisectOptions),
                None,
            ),
        ]
    }

    pub(super) fn tags_keys(&self) -> Vec<ViewKey<'_>> {
        let keys = &self.config.keybinding;
        let universal = &keys.universal;
        vec![
            (
                &universal.select,
                Action::Branch(BranchAction::Checkout),
                Some("Checkout"),
            ),
            (&universal.new, Action::Tag(TagAction::New), Some("New tag")),
            (
                &universal.remove,
                Action::Tag(TagAction::Delete),
                Some("Delete"),
            ),
            (
                &keys.branches.push_tag,
                Action::Tag(TagAction::Push),
                Some("Push tag"),
            ),
            (
                &keys.commits.view_reset_options,
                Action::Branch(BranchAction::ResetToSelected),
                Some("Reset"),
            ),
            (
                &universal.go_into,
                Action::Branch(BranchAction::OpenCommits),
                None,
            ),
            (
                &universal.copy_to_clipboard,
                Action::Copy(CopyAction::Selected),
                None,
            ),
            (
                &universal.open_diff_tool,
                Action::Diff(DiffAction::OpenTool),
                None,
            ),
            (
                &keys.commits.view_bisect_options,
                Action::Commit(CommitAction::BisectOptions),
                None,
            ),
        ]
    }
}

pub(super) fn new_branch_prompt(from: &str) -> String {
    format!("New branch name (branch is off of '{from}')")
}

#[cfg(test)]
mod tests;
