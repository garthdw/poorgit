//! Branches, remotes and tags, syncing them, and the pull requests of branches.

use std::collections::HashSet;

use poorgit_core::choices::{self, DeletionChoices, LocalDeletion, MergeKind, PushChoice};
use poorgit_core::pull_requests::{self, PullRequestDiff, PullRequestInto};
use poorgit_core::{
    BranchDeletion, BranchFailure, BranchOp, COMMIT_LIMIT, Change, Checkout, Command, CommitsOf,
    GraphedCommits, LeftWorktrees, MergePlan, RebaseOp, RemoteOp, Source, SyncFailure, SyncOp,
    rules,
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
    Action, App, BRANCH_GONE, BranchCommits, BranchesTab, DIVERGENCE_HEADINGS, Effect,
    NO_BASE_BRANCH, View,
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

impl App {
    pub(super) fn synced(&mut self, op: SyncOp, result: Result<(), SyncFailure>) -> Vec<Effect> {
        self.stop_status(Some(sync_status(&op)));
        self.forget_sync(&op);
        self.popups
            .close_if(|popup| matches!(popup, Popup::Credential { .. }));
        match (result, op) {
            (Ok(()), SyncOp::DeleteBranches(_)) => self.branches.list.collapse_to_top(),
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
            if (self.branch_commits_wanted.as_ref()).is_some_and(|wanted| *wanted != of) {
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
        let shown = self.branch_commits.as_mut().filter(|shown| shown.of == of);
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
                self.branch_commits = Some(BranchCommits {
                    of,
                    commits,
                    local_from,
                });
            }
            // The branch is gone, deleted say.
            (Err(error), _) if reload => {
                self.branch_commits = None;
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
            (
                Ok(()),
                BranchOp::Checkout(_)
                | BranchOp::ForceCheckout(_)
                | BranchOp::CheckoutPrevious
                | BranchOp::CheckoutRemote(_)
                | BranchOp::Create { .. },
            ) => {
                // The branch checked out comes first.
                self.branches_tab = BranchesTab::Local;
                self.remote_branches = None;
                self.branches.list = ListState::default();
            }
            (Ok(()), BranchOp::Delete(_)) => self.branches.list.collapse_to_top(),
            (Ok(()), _) => {}
            (Err(failure), BranchOp::Delete(deletion)) => {
                self.deletion_failed(failure, deletion);
            }
            // As lazygit's `checkoutByName`, the branch can be made off the selected one.
            (Err(BranchFailure::NotFound), BranchOp::Checkout(name)) => {
                let base = self.branches.selected().and_then(Branch::revision);
                self.open(Popup::confirm(
                    "Branch not found",
                    format!("Branch not found. Create a new branch named {name}?"),
                    Confirmed::Do(Task::Branch(BranchOp::Create { name, base })),
                ));
            }
            (Err(BranchFailure::Losing(accepted)), op) => {
                if let Ok(op) = poorgit_core::CheckoutOp::try_from(op) {
                    self.confirm_losing(Confirmed::Checkout(Checkout {
                        op,
                        stashes: false,
                        accepted,
                    }));
                }
            }
            (Err(BranchFailure::ChangesInTheWay { accepted }), op) => {
                if let Ok(op) = poorgit_core::CheckoutOp::try_from(op) {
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
            }
            (Err(BranchFailure::NotFound | BranchFailure::NotMerged), _) => {}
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
                .map(|(reference, _)| BranchOp::Checkout(reference)),
            View::RemoteBranches => self
                .selected_as_upstream()
                .map(|branch| choices::checkout_remote(&self.branches.items, branch)),
            _ => {
                let Some(branch) = self.branches.selected().filter(|branch| !branch.head) else {
                    return vec![];
                };
                // git refuses to check out a branch another worktree has checked out.
                if let Some(worktree) = branch.other_worktree(&self.worktrees.items) {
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
                Some(BranchOp::Checkout(branch.name.clone()))
            }
        };
        if let Some(op) = op {
            return self.checkout(op);
        }
        vec![]
    }

    pub(super) fn copy_pull_request_url(&mut self) -> Vec<Effect> {
        let Some(branch) = self.branches.selected() else {
            return vec![];
        };
        let url = match self.pull_requests.of(&branch.name) {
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

    /// Offers the remotes on an enabled forge for pull requests to go into.
    pub(super) fn select_base_repository(&mut self) {
        let remotes = self.hosted_remotes();
        if remotes.is_empty() {
            self.notice = Some(self.forges.no_remotes());
        } else {
            self.ask_for_base_remote(remotes);
        }
    }

    pub(super) fn hosted_remotes(&self) -> Vec<HostedRemote> {
        let remotes = self.remotes.items.iter();
        let remotes = remotes.map(|remote| (remote.name.as_str(), remote.url.as_str()));
        self.forges.remotes(remotes, &self.config.services)
    }

    /// The pull request `G` opens: the one selected, or the selected branch's in the branches
    /// panel, else the checked-out branch's.
    pub(super) fn pull_request_to_open(&self) -> Option<&PullRequest> {
        let branch = match self.view(self.focused) {
            View::PullRequests | View::ReviewFiles => {
                return Some(&self.reviews.list.selected()?.summary);
            }
            View::LocalBranches => self.branches.selected(),
            _ => self.checked_out_branch(),
        }?;
        self.pull_requests.of(&branch.name)
    }

    /// Whether the main pane, focused, shows the diff of commits, which a pull request may show.
    pub(super) fn shows_commit_diff(&self) -> bool {
        self.focused_pane == PaneId::Main
            && !self.is_reviewing()
            && (self.main.shown.as_ref())
                .is_some_and(|shown| shown.diff.request.source.is_of_commits())
    }

    /// The diff of commits of a local branch the main pane shows, as its pull request would show
    /// it, from the panel beneath: lazygit's `PullRequestDiffContext`. That is the commits panel
    /// of the checked-out branch, a local branch's commits, or the files of a commit of either.
    pub(super) fn pull_request_diff(&self) -> Option<PullRequestDiff<'_>> {
        let of_branch = match (self.view(self.focused), &self.commit_files) {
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
            if self.filtering.is_some() {
                return None;
            }
            let branch_commits = self.branch_commits.as_ref()?;
            let ranged = commit_range(&branch_commits.commits.listed).is_some()
                && !branch_commits.selects_both_sides();
            let listed = branch_commits.of.reference.strip_prefix("refs/heads/")?;
            (&branch_commits.commits.listed, ranged, listed)
        } else {
            let listed = self.checked_out_branch()?.name.as_str();
            (
                &self.commits.listed,
                commit_range(&self.commits.listed).is_some(),
                listed,
            )
        };
        let range = if ranged {
            commits.list.selected_range()
        } else {
            commits.list.selected..=commits.list.selected
        };
        if self.filtering.is_none() {
            return self
                .pull_requests
                .diff(&commits.items, range, listed, &self.branches.items);
        }
        let all = &self.all_commits().listed.items;
        let place = |index: usize| {
            let hash = &commits.items.get(index)?.hash;
            all.iter().position(|commit| commit.hash == *hash)
        };
        let range = place(*range.start())?..=place(*range.end())?;
        (self.pull_requests).diff(all, range, listed, &self.branches.items)
    }

    /// The page of the pull request that shows the main pane's diff, at its selected line.
    fn pull_request_line_url(&self) -> Option<String> {
        let diff = self.pull_request_diff()?;
        let pull_request = self.pull_requests.of(diff.branch)?;
        let main = &self.main;
        let lines = main.shown.as_ref()?.diff_lines();
        let line = lines.get(main.selection?.cursor)?.first()?;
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
            &self.branches.items,
            &self.remotes.items,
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
        let Some(selected) = self.branches.selected().map(|branch| branch.name.clone()) else {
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
        let checked_out = self.branches.items.iter().find(|branch| branch.head);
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
        if let Err(error) = pull_requests::upstream_of(&self.branches.items, &from) {
            self.alert(error);
            return vec![];
        }
        if let [only] = &self.remotes.items[..] {
            let remote = only.name.clone();
            return self.pick_pull_request_branch(from, &remote);
        }
        let items: Vec<_> = self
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
        let upstream = pull_requests::upstream_of(&self.branches.items, &from).map(str::to_owned);
        let found = self.remotes.items.iter().find(|r| r.name == remote);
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
        rules::checked_out(&self.branches.items)
    }

    /// The branches that pushing and pulling act on: those selected in the local branches, unlike
    /// lazygit, which acts on the checked-out one everywhere. Fails with why there are none.
    fn synced_branches(&self) -> Result<Vec<Branch>, &'static str> {
        let selected = if self.view(self.focused) == View::LocalBranches {
            self.branches.selected_items()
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
        self.remotes.items.iter().find(|remote| remote.name == name)
    }

    /// Asks for an upstream for `then`, offering `branch` of the remote lazygit suggests.
    pub(super) fn ask_for_upstream(&mut self, branch: &str, then: Prompted) {
        self.popups
            .show(self.upstream_prompt("Enter upstream", branch, then));
    }

    fn upstream_prompt(&self, title: &str, branch: &str, then: Prompted) -> Popup {
        let suggested = format!(
            "{} {branch}",
            choices::suggested_remote(&self.remotes.items)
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
        match choices::push(branch, self.pushes_to_current) {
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
        match &self.head {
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
        match self.view(self.focused) {
            View::LocalBranches => self
                .branches
                .selected()
                .filter(|branch| !branch.detached)
                .map(|branch| (format!("refs/heads/{}", branch.name), branch.name.clone())),
            View::RemoteBranches => self
                .selected_remote_branch()
                .map(|branch| (format!("refs/remotes/{branch}"), branch)),
            View::Tags => self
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
        self.branch_commits_wanted = Some(of.clone());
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
        let branch = match self.view(self.focused) {
            View::RemoteBranches => self.selected_remote_branch(),
            _ => self.branches.selected().map(|branch| branch.name.clone()),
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
        let mut branches = self.branches.items.iter();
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
                match rules::rebase_onto_refusal(self.operation, None) {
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
            self.files.tree.files(),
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
        let branches = self.branches.selected_items();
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
        let branches = self.branches.selected_items();
        let deletion = choices::local_deletion(&branches, upstreams, &self.worktrees.items);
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
    pub(super) fn checkout(&mut self, op: BranchOp) -> Vec<Effect> {
        self.show_local_branches_and_send(Change::Branch(op))
    }

    /// Sends `checkout`, a change that checks out, once the local branches are focused for its
    /// status to show there, as lazygit's `CheckoutRef`.
    pub(super) fn show_local_branches_and_send(&mut self, checkout: Change) -> Vec<Effect> {
        self.branches_tab = BranchesTab::Local;
        self.remote_branches = None;
        self.branch_commits = None;
        if self.commit_files_in(Panel::Branches) {
            self.commit_files = None;
        }
        let mut effects = self.focus_side_panel(Panel::Branches);
        // Focusing renders only a changed selection, not what the tab shows in place of another.
        effects.extend(self.show_selected_diff());
        effects.extend(self.send_change(checkout));
        effects
    }

    fn selected_as_upstream(&self) -> Option<NewUpstream> {
        let open = self.remote_branches.as_ref()?;
        Some(NewUpstream {
            remote: open.remote.clone(),
            branch: open.branches.selected()?.name.clone(),
        })
    }

    /// How many of a branch's commits the branches panel has room for, whatever it shows now, beside
    /// the headings if they `diverged`.
    pub(super) fn branch_commits_height(&self, diverged: bool) -> usize {
        let rows = usize::from(layout::inner(self.areas().panel(Panel::Branches)).height);
        rows.saturating_sub(if diverged { DIVERGENCE_HEADINGS } else { 0 })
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
        let rendered = self.main.latest_request();
        if self.view(self.focused) == View::LocalBranches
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
            View::LocalBranches => self.branches.selected().and_then(|branch| {
                let header = self
                    .pull_requests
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
        let from = match self.view(self.focused) {
            View::LocalBranches => {
                (self.branches.selected()).map(|branch| (branch.name.clone(), branch.revision()))
            }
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
        if let Some(branch) = self.branches.selected() {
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
        let Some((hash, _)) = self.selected_commit_name(self.view(self.focused)) else {
            return;
        };
        let checkout = |name: &str| Chosen::Do(Task::Branch(BranchOp::Checkout(name.to_owned())));
        let mut items = vec![(
            format!("Checkout commit {} as detached head", short_hash(hash)),
            Some('d'),
            checkout(hash),
        )];
        let branches = (self.branches.items.iter())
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
        let branch = self.branches.selected().filter(|branch| branch.is_real());
        branch
            .map(|branch| BranchOp::ForceCheckout(branch.name.clone()))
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
        if let Some(remote) = self.remotes.selected() {
            let name = remote.name.clone();
            self.ask(
                format!("Enter updated remote name for {name}:"),
                name.clone(),
                Prompted::EditRemoteName { name },
            );
        }
    }

    pub(super) fn confirm_removing_remote(&mut self) {
        if let Some(remote) = self.remotes.selected() {
            self.confirm(
                "Remove remote",
                "Are you sure you want to remove remote?",
                Confirmed::RemoveRemote(remote.name.clone()),
            );
        }
    }

    pub(super) fn delete_selected_remote_branches(&mut self) {
        if let Some(open) = &self.remote_branches {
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
        if let Some(tag) = self.tags.selected() {
            self.confirm(
                format!("Delete tag '{}'?", tag.name),
                "Are you sure you want to delete the local tag?",
                Confirmed::DeleteTag(tag.name.clone()),
            );
        }
    }

    pub(super) fn ask_where_to_push_tag(&mut self) {
        if let Some(tag) = self.tags.selected() {
            self.ask(
                format!("Remote to push tag '{}' to:", tag.name),
                choices::suggested_remote(&self.remotes.items).to_owned(),
                Prompted::PushTag {
                    tag: tag.name.clone(),
                },
            );
        }
    }

    pub(super) fn fast_forward_selected(&mut self) -> Vec<Effect> {
        let branches: Vec<_> = (self.branches.selected_items().into_iter())
            .cloned()
            .collect();
        if branches.is_empty() {
            return vec![];
        }
        self.fast_forward(&branches).unwrap_or_default()
    }

    pub(super) fn plan_rebase_onto_selected(&mut self) -> Vec<Effect> {
        let detached = || {
            let branch = self.branches.selected()?;
            (branch.detached && self.view(self.focused) == View::LocalBranches)
                .then(|| ("HEAD".to_owned(), branch.name.clone()))
        };
        self.selected_ref()
            .or_else(detached)
            .map(|(branch, name)| Effect::Core(Command::PlanRebase { branch, name }))
            .into_iter()
            .collect()
    }

    pub(super) fn plan_upstream_options(&mut self) -> Vec<Effect> {
        let branch = self.branches.selected();
        branch
            .map(|branch| Effect::Core(Command::FindBaseBranch(branch.name.clone())))
            .into_iter()
            .collect()
    }

    pub(super) fn create_pull_request_of_selected(&mut self) -> Vec<Effect> {
        let Some(branch) = self.branches.selected() else {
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
        let commit = self.selected_hash(self.view(self.focused));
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
            (&universal.select, Action::CheckoutBranch, Some("Checkout")),
            (&universal.new, Action::NewBranch, Some("New branch")),
            (
                &keys.branches.move_commits_to_new_branch,
                Action::MoveCommitsToNewBranch,
                None,
            ),
            (&universal.remove, Action::DeleteBranch, Some("Delete")),
            (
                &keys.branches.checkout_branch_by_name,
                Action::CheckoutByName,
                None,
            ),
            (
                &keys.branches.checkout_previous_branch,
                Action::CheckoutPrevious,
                None,
            ),
            (
                &keys.branches.force_checkout_branch,
                Action::ForceCheckout,
                None,
            ),
            (&keys.branches.rename_branch, Action::RenameBranch, None),
            (&keys.branches.fast_forward, Action::FastForward, None),
            (
                &keys.branches.rebase_branch,
                Action::RebaseOntoBranch,
                Some("Rebase"),
            ),
            (
                &keys.branches.merge_into_current_branch,
                Action::MergeIntoCurrentBranch,
                Some("Merge"),
            ),
            (
                &keys.commits.view_reset_options,
                Action::ResetToSelected,
                Some("Reset"),
            ),
            (
                &keys.branches.set_upstream,
                Action::UpstreamOptions,
                Some("Upstream"),
            ),
            (
                &keys.branches.create_pull_request,
                Action::CreatePullRequest,
                None,
            ),
            (
                &keys.branches.view_pull_request_options,
                Action::PullRequestOptions,
                None,
            ),
            (
                &keys.branches.copy_pull_request_url,
                Action::CopyPullRequestUrl,
                None,
            ),
            (&universal.copy_to_clipboard, Action::CopySelected, None),
            (&universal.open_diff_tool, Action::OpenDiffTool, None),
            (
                &keys.branches.open_pull_request_in_browser,
                Action::OpenPullRequest,
                None,
            ),
            (&universal.go_into, Action::OpenBranchCommits, None),
            (
                &keys.commits.view_bisect_options,
                Action::BisectOptions,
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
                Action::OpenRemote,
                Some("View branches"),
            ),
            (&universal.new, Action::NewRemote, Some("New remote")),
            (&universal.remove, Action::RemoveRemote, Some("Remove")),
            (&universal.edit, Action::EditRemote, Some("Edit")),
            (
                &keys.branches.fetch_remote,
                Action::FetchRemote,
                Some("Fetch"),
            ),
        ]
    }

    pub(super) fn remote_branches_keys(&self) -> Vec<ViewKey<'_>> {
        let keys = &self.config.keybinding;
        let universal = &keys.universal;
        vec![
            (&universal.select, Action::CheckoutBranch, Some("Checkout")),
            (
                &keys.branches.rebase_branch,
                Action::RebaseOntoBranch,
                Some("Rebase"),
            ),
            (
                &keys.branches.merge_into_current_branch,
                Action::MergeIntoCurrentBranch,
                Some("Merge"),
            ),
            (
                &keys.commits.view_reset_options,
                Action::ResetToSelected,
                None,
            ),
            (
                &universal.remove,
                Action::DeleteRemoteBranches,
                Some("Delete"),
            ),
            (
                &keys.branches.set_upstream,
                Action::SetAsUpstream,
                Some("Set as upstream"),
            ),
            (&universal.return_, Action::CloseRemote, None),
            (&universal.go_into, Action::OpenBranchCommits, None),
            (&universal.copy_to_clipboard, Action::CopySelected, None),
            (&universal.open_diff_tool, Action::OpenDiffTool, None),
            (
                &keys.commits.view_bisect_options,
                Action::BisectOptions,
                None,
            ),
        ]
    }

    pub(super) fn branch_commits_keys(&self) -> Vec<ViewKey<'_>> {
        let keys = &self.config.keybinding;
        let universal = &keys.universal;
        vec![
            (&universal.go_into, Action::OpenCommitFiles, None),
            (
                &keys.commits.checkout_commit,
                Action::CheckoutCommit,
                Some("Checkout"),
            ),
            (&universal.new, Action::NewBranch, None),
            (
                &keys.commits.view_reset_options,
                Action::ResetToSelected,
                Some("Reset"),
            ),
            (
                &keys.commits.cherry_pick_copy,
                Action::CopyCommits,
                Some("Copy (cherry-pick)"),
            ),
            (
                &keys.commits.reset_cherry_pick,
                Action::ResetCopiedCommits,
                None,
            ),
            (&universal.copy_to_clipboard, Action::CopySelected, None),
            (&universal.open_diff_tool, Action::OpenDiffTool, None),
            (
                &keys.commits.copy_commit_attribute_to_clipboard,
                Action::CopyCommitMenu,
                None,
            ),
            (
                &keys.commits.open_in_browser,
                Action::OpenCommitInBrowser,
                None,
            ),
            (&universal.return_, Action::CloseBranchCommits, None),
            (
                &keys.commits.view_bisect_options,
                Action::BisectOptions,
                None,
            ),
        ]
    }

    pub(super) fn tags_keys(&self) -> Vec<ViewKey<'_>> {
        let keys = &self.config.keybinding;
        let universal = &keys.universal;
        vec![
            (&universal.select, Action::CheckoutBranch, Some("Checkout")),
            (&universal.new, Action::NewTag, Some("New tag")),
            (&universal.remove, Action::DeleteTag, Some("Delete")),
            (&keys.branches.push_tag, Action::PushTag, Some("Push tag")),
            (
                &keys.commits.view_reset_options,
                Action::ResetToSelected,
                Some("Reset"),
            ),
            (&universal.go_into, Action::OpenBranchCommits, None),
            (&universal.copy_to_clipboard, Action::CopySelected, None),
            (&universal.open_diff_tool, Action::OpenDiffTool, None),
            (
                &keys.commits.view_bisect_options,
                Action::BisectOptions,
                None,
            ),
        ]
    }
}

pub(super) fn new_branch_prompt(from: &str) -> String {
    format!("New branch name (branch is off of '{from}')")
}

#[cfg(test)]
mod tests {
    use poorgit_core::{AfterSquashMerge, UndoDirection};
    use pretty_assertions::assert_eq;

    use super::*;
    use std::path::PathBuf;

    use poorgit_core::{
        Cancelled, CommitOp, DiffRequest, DiscardOp, Event, RebaseFailure, RemoteOp, Snapshot,
        TagOp,
    };
    use poorgit_git::{
        Commit as GitCommit, CommitStatus, Credential, DiscardLoss, FastForwardPreference,
        MergeVariant, Operation, ReflogEntry, UpstreamStatus, undo,
    };

    use crate::app::tests::{
        alert_message, app_loading_reviews, app_on_branch, app_over_a_pull_requests_diff, app_with,
        app_with_branches, app_with_local_branches, app_with_pull_requests,
        app_with_reflog_and_tags, branch, changes, commit_render, commits_panel, confirm_title,
        conflicts, deleting, discard, empty_snapshot, fetch_review_commits, fetched_pull_request,
        file, files_read, git_commit, key, labels_shown, load_reviews, log_render, menu_labels,
        menu_title, merge_planned, mouse, pending_request, pick_upstream_option,
        pull_requests_found, push_effect, queue_changed, queued, rebase_effect, rebase_planned,
        rebasing, render_into, render_request, rendered, review_commits_fetched, review_source,
        reviewable, shown_status, text_rows, topic_on_fork, tracking, tracking_on, type_text,
    };
    use crate::app::{CommitsTab, Message, Mouse};
    use crate::status::Item;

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

    #[test]
    fn checks_out_a_commit_or_a_branch_at_it_or_branches_off_it() {
        let mut app = commits_panel(3);
        let at = |name: &str, hash: &str, head| Branch {
            hash: hash.into(),
            ..branch(name, head)
        };
        app.branches.items = vec![
            at("main", "c1", true),
            at("topic", "c1", false),
            at("other", "c2", false),
        ];
        let checks_out = |effects: Vec<Effect>, name: &str| {
            let checkout = Change::Branch(BranchOp::Checkout(name.into()));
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
        assert_eq!(app.focused, Panel::Branches);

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
        let created = BranchOp::Create {
            name: "new".into(),
            base: Some("c1".into()),
        };
        assert_eq!(
            key(&mut app, "<enter>").last(),
            Some(&Effect::Core(Command::Change(Change::Branch(created))))
        );
        assert_eq!(app.focused, Panel::Branches, "where it will be");
    }

    #[test]
    fn forces_a_checkout_and_asks_only_about_what_it_loses() {
        let mut app = app_with_branches();
        key(&mut app, "j");
        let force = BranchOp::ForceCheckout("feature".into());
        assert_eq!(
            key(&mut app, "F").last(),
            Some(&Effect::Core(Command::Change(Change::Branch(
                force.clone()
            ))))
        );
        let losses = vec![DiscardLoss::Uncommitted(vec!["file1".into()])];
        app.update(Message::Core(Event::BranchDone {
            op: force.clone(),
            result: Err(BranchFailure::Losing(losses.clone())),
        }));
        assert_eq!(confirm_title(&app), Some("Force checkout branch"));
        assert_eq!(
            key(&mut app, "<enter>").last(),
            Some(&Effect::Core(Command::Change(Change::Checkout(Checkout {
                op: poorgit_core::CheckoutOp::try_from(force).expect("checkout"),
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
            app.head = Some(Head::Branch(name.into()));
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
                    Some(
                        "The selected branch has no upstream (or the upstream is not stored locally)"
                    )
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
            Some(
                "Cannot detach worktree linked while 'feature' is being rebased or bisected there"
            )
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
        let remotes = app.hosted_remotes();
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
        assert!(app.main.loading);
        let effects = review_commits_fetched(&mut app, 7, Ok("start"));
        assert_eq!(render_into(&effects, PaneId::Main).source, review_source(7));

        // Only the commits of the one stopped at are fetched, once those under way are.
        assert_eq!(key(&mut app, "j").last(), Some(&fetch_review_commits(6)));
        assert!(app.main.loading);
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
    fn refuses_to_squash_merge_over_staged_changes() {
        let mut app = app_with_branches();
        app.files.tree.set_files(vec![file(b"M ", "a")]);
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
            app.branch_commits
                .as_ref()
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
        let effects = key(&mut app, "d");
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
                op: poorgit_core::CheckoutOp::try_from(checkout.clone()).expect("checkout"),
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
                                  Do this automatically?"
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
        app.operation = Some(Operation::Rebase);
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
}
