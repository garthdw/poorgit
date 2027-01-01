//! The side panels: what each lists, which tab of it shows, and which has focus.

use std::collections::{BTreeMap, HashSet};

use poorgit_config::ScreenMode;
use poorgit_core::{COMMIT_LIMIT, Command, CommitsOf, GraphedCommits, Snapshot, WorkingTreeFiles};
use poorgit_filetree::{FileTree, Layout};
use poorgit_git::bstr::BString;
use poorgit_git::{
    Branch, Commit, CommitChanges, LogFilter, ReflogEntry, Remote, RemoteBranch, Submodule, Tag,
    Worktree,
};

use crate::app::View;
use crate::commit_log::{CommitLog, start_reading_rest};
use crate::commits::CommitList;
use crate::layout::Panel;
use crate::list::{List, ListState, Listed, StashEntry, rebuild_tree, rebuild_tree_in_view};
use crate::pane::PaneId;

/// What the keys are for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Focus {
    /// The one in `Panels::focused`.
    SidePanel,
    Pane(PaneId),
    CommandLog,
}

/// The files panel's tabs, as lazygit's files window has them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FilesTab {
    Files,
    Worktrees,
    Submodules,
}

/// The commits panel's tabs, as lazygit's commits window has them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CommitsTab {
    Commits,
    Reflog,
}

/// The branches panel's tabs, as lazygit's branches window has them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BranchesTab {
    Local,
    Remotes,
    Tags,
    PullRequests,
}

/// The files a commit changes, shown in place of the commits.
#[derive(Debug)]
pub struct CommitFiles {
    /// The panel it shows in, in place of the commits it was opened from.
    pub panel: Panel,
    /// Whether those were a pull request's, so that it shows only while they would.
    pub of_review: bool,
    pub hash: String,
    pub parent: Option<String>,
    /// Whether it was opened from the branch's commits, which a patch of it may be moved out
    /// of, as lazygit's `CanRebase`.
    pub can_rebase: bool,
    /// The branch that was checked out.
    pub branch: Option<String>,
    /// What it was amended to, whose files are being read.
    pub becomes: Option<String>,
    pub files: FileTree,
    /// Whether they are those between two commits compared, rather than the commit's own.
    pub compared: bool,
    /// As `CommitChanges` has them.
    pub versions: BTreeMap<BString, String>,
    pub list: ListState,
}

impl CommitFiles {
    /// What its commit is, or was last amended to.
    pub fn newest_hash(&self) -> &String {
        self.becomes.as_ref().unwrap_or(&self.hash)
    }
}

/// A remote's branches, as lazygit's remote branches view has them.
#[derive(Debug)]
pub struct RemoteBranches {
    pub remote: String,
    pub branches: Listed<RemoteBranch>,
}

impl RemoteBranches {
    pub fn of(remote: &Remote) -> Self {
        Self {
            remote: remote.name.clone(),
            branches: remote.branches.clone().into(),
        }
    }
}

/// A branch's or tag's commits, as lazygit's sub-commits view has them.
#[derive(Debug)]
pub struct BranchCommits {
    pub of: CommitsOf,
    pub commits: CommitList,
    /// Where the local commits start, below the remote ones, if they are of two branches that
    /// diverged.
    pub local_from: Option<usize>,
}

impl BranchCommits {
    /// Reads them again.
    pub fn reload(&self) -> Command {
        Command::LoadBranchCommits {
            of: self.of.clone(),
            limit: self.commits.limit,
            reload: true,
        }
    }

    /// Takes in those `read` again, at most `limit`, in a view `height` rows tall.
    pub fn reloaded(
        &mut self,
        read: GraphedCommits,
        limit: Option<usize>,
        height: usize,
        stack_branch_heads: HashSet<String>,
    ) {
        // Commits fetched come in above the local ones.
        let moved = self.local_from.is_some() && self.follow_selected(&read.commits);
        self.local_from = read.local_from;
        self.commits.set(read, limit, height);
        self.commits.stack_branch_heads = stack_branch_heads;
        if moved {
            let listed = &mut self.commits.listed;
            listed.list.scroll_as_little(listed.items.len(), height);
        }
    }

    /// Whether commits of both sides of a divergence are selected, which have no diff in common.
    pub fn selects_both_sides(&self) -> bool {
        let range = self.commits.listed.list.selected_range();
        self.local_from
            .is_some_and(|local_from| *range.start() < local_from && *range.end() >= local_from)
    }

    /// Moves the selection to where `commits`, about to be listed, have the selected ones, if that
    /// is elsewhere.
    fn follow_selected(&mut self, commits: &[Commit]) -> bool {
        let Listed { items, list, .. } = &mut self.commits.listed;
        let follow = |index: &mut usize| {
            if let Some(selected) = items.get(*index)
                && let Some(moved) = commits.iter().position(|it| it.hash == selected.hash)
            {
                *index = moved;
            }
        };
        let before = list.selected;
        follow(&mut list.selected);
        if let Some(range) = &mut list.range {
            follow(&mut range.index);
        }
        list.selected != before
    }
}

pub struct Panels {
    files: WorkingTreeFiles,
    files_list: ListState,
    files_tab: FilesTab,
    worktrees: Listed<Worktree>,
    submodules: Listed<Submodule>,
    branches: Listed<Branch>,
    branches_tab: BranchesTab,
    remotes: Listed<Remote>,
    remote_branches: Option<RemoteBranches>,
    branch_commits: Option<BranchCommits>,
    /// The commits last asked for to show there. Others asked for before can take longer to read.
    branch_commits_wanted: Option<CommitsOf>,
    tags: Listed<Tag>,
    log: CommitLog,
    commits_tab: CommitsTab,
    reflog: Listed<ReflogEntry>,
    commit_files: Option<CommitFiles>,
    stash: Listed<StashEntry>,
    focused: Panel,
    focus: Focus,
    screen_mode: ScreenMode,
    side_left: usize,
    hovered: Option<(Panel, usize)>,
}

impl Panels {
    pub fn new(files: WorkingTreeFiles, screen_mode: ScreenMode) -> Self {
        Self {
            files,
            files_list: ListState::default(),
            files_tab: FilesTab::Files,
            worktrees: Listed::default(),
            submodules: Listed::default(),
            branches: Listed::default(),
            branches_tab: BranchesTab::Local,
            remotes: Listed::default(),
            remote_branches: None,
            branch_commits: None,
            branch_commits_wanted: None,
            tags: Listed::default(),
            log: CommitLog::default(),
            commits_tab: CommitsTab::Commits,
            reflog: Listed::default(),
            commit_files: None,
            stash: Listed::default(),
            focused: Panel::Files,
            focus: Focus::SidePanel,
            screen_mode,
            side_left: 0,
            hovered: None,
        }
    }

    pub fn files_tab(&self) -> FilesTab {
        self.files_tab
    }

    pub fn branches_tab(&self) -> BranchesTab {
        self.branches_tab
    }

    pub fn commits_tab(&self) -> CommitsTab {
        self.commits_tab
    }

    /// The side panel last focused, which the main pane shows what is selected in.
    pub fn focused(&self) -> Panel {
        self.focused
    }

    /// What the keys are for.
    pub fn focus(&self) -> Focus {
        self.focus
    }

    /// How much of the screen the focused side panel or diff takes.
    pub fn screen_mode(&self) -> ScreenMode {
        self.screen_mode
    }

    /// How many columns the focused side panel's list is scrolled sideways.
    pub fn side_left(&self) -> usize {
        self.side_left
    }

    /// The side panel and the row of its view that the pointer rests on.
    pub fn hovered(&self) -> Option<(Panel, usize)> {
        self.hovered
    }

    /// The branches of a remote the remotes tab shows in place of the remotes.
    pub fn remote_branches(&self) -> Option<&RemoteBranches> {
        self.remote_branches.as_ref()
    }

    /// The commits of a branch or tag the branches panel shows in place of the branches.
    pub fn branch_commits(&self) -> Option<&BranchCommits> {
        self.branch_commits.as_ref()
    }

    /// The files of a commit that a panel shows in place of what they were opened from.
    pub fn commit_files(&self) -> Option<&CommitFiles> {
        self.commit_files.as_ref()
    }

    pub fn files(&self) -> &WorkingTreeFiles {
        &self.files
    }

    pub fn files_list(&self) -> &ListState {
        &self.files_list
    }

    pub fn worktrees(&self) -> &Listed<Worktree> {
        &self.worktrees
    }

    pub fn submodules(&self) -> &Listed<Submodule> {
        &self.submodules
    }

    pub fn branches(&self) -> &Listed<Branch> {
        &self.branches
    }

    pub fn remotes(&self) -> &Listed<Remote> {
        &self.remotes
    }

    pub fn tags(&self) -> &Listed<Tag> {
        &self.tags
    }

    pub fn reflog(&self) -> &Listed<ReflogEntry> {
        &self.reflog
    }

    pub fn stash(&self) -> &Listed<StashEntry> {
        &self.stash
    }

    pub fn log(&self) -> &CommitLog {
        &self.log
    }

    /// The rules of which commits are listed are the log's own.
    pub fn log_mut(&mut self) -> &mut CommitLog {
        &mut self.log
    }

    /// The commits that the commits panel lists of the branch.
    pub fn commits(&self) -> &CommitList {
        self.log.listed()
    }

    /// The list that `view` shows, unless it shows a tree or one of the reviews' lists.
    pub fn listed(&self, view: View) -> Option<&dyn List> {
        Some(match view {
            View::Worktrees => &self.worktrees,
            View::Submodules => &self.submodules,
            View::LocalBranches => &self.branches,
            View::Remotes => &self.remotes,
            View::RemoteBranches => &self.remote_branches.as_ref()?.branches,
            View::BranchCommits => &self.branch_commits.as_ref()?.commits.listed,
            View::Tags => &self.tags,
            View::Commits => &self.log.listed().listed,
            View::Reflog => &self.reflog,
            View::Stash => &self.stash,
            View::Status
            | View::Files
            | View::CommitFiles
            | View::ReviewFiles
            | View::PullRequests
            | View::ReviewCommits => return None,
        })
    }

    /// As `listed`, to select, filter or search in.
    pub fn listed_mut(&mut self, view: View) -> Option<&mut dyn List> {
        Some(match view {
            View::Worktrees => &mut self.worktrees,
            View::Submodules => &mut self.submodules,
            View::LocalBranches => &mut self.branches,
            View::Remotes => &mut self.remotes,
            View::RemoteBranches => &mut self.remote_branches.as_mut()?.branches,
            View::BranchCommits => &mut self.branch_commits.as_mut()?.commits.listed,
            View::Tags => &mut self.tags,
            View::Commits => self.log.listed_mut(),
            View::Reflog => &mut self.reflog,
            View::Stash => &mut self.stash,
            View::Status
            | View::Files
            | View::CommitFiles
            | View::ReviewFiles
            | View::PullRequests
            | View::ReviewCommits => return None,
        })
    }

    /// The tree of files `view` shows, and its selection, unless it is a pull request's.
    pub fn tree(&self, view: View) -> Option<(&FileTree, &ListState)> {
        match view {
            View::Files => Some((&self.files.tree, &self.files_list)),
            View::CommitFiles => self
                .commit_files
                .as_ref()
                .map(|commit_files| (&commit_files.files, &commit_files.list)),
            _ => None,
        }
    }

    pub fn tree_mut(&mut self, view: View) -> Option<(&mut FileTree, &mut ListState)> {
        match view {
            View::Files => Some((&mut self.files.tree, &mut self.files_list)),
            View::CommitFiles => self
                .commit_files
                .as_mut()
                .map(|commit_files| (&mut commit_files.files, &mut commit_files.list)),
            _ => None,
        }
    }

    /// Whether the log may have changed since the last refresh, going by what `snapshot` lists.
    pub fn log_may_have_changed(&self, snapshot: &Snapshot) -> bool {
        !(self.log.all().listed.items).starts_with(&snapshot.commits.commits)
            || self.branches.items != snapshot.branches
            || self.remotes.items != snapshot.remotes
            || self.tags.items != snapshot.tags
    }

    /// Lists what a refresh read, in views of the `heights` of `Panel::ALL`, and gives the command
    /// that asks for the order of the files, if they are laid out by it.
    pub fn refreshed(&mut self, snapshot: Snapshot, heights: [usize; 5]) -> Option<Command> {
        let [
            _,
            files_height,
            branches_height,
            commits_height,
            stash_height,
        ] = heights;
        self.log
            .refreshed(snapshot.commits, snapshot.commit_limit, commits_height);
        self.branches.set(snapshot.branches, branches_height);
        self.remotes.set(snapshot.remotes, branches_height);
        let stash = snapshot.stash.into_iter().map(StashEntry).collect();
        self.stash.set(stash, stash_height);
        self.reflog.set(snapshot.reflog, commits_height);
        self.tags.set(snapshot.tags, branches_height);
        self.worktrees.set(snapshot.worktrees, files_height);
        self.submodules.set(snapshot.submodules, files_height);
        if let Some(open) = &mut self.remote_branches {
            let mut remotes = self.remotes.items.iter();
            match remotes.find(|remote| remote.name == open.remote) {
                Some(remote) => open.branches.set(remote.branches.clone(), branches_height),
                None => self.remote_branches = None,
            }
        }
        // A refresh leaves the view where it is, even when the wheel has taken it away
        // from the selection.
        rebuild_tree(&mut self.files, &mut self.files_list, |files| {
            files.refresh(snapshot.files)
        })
    }

    /// Keeps the files in a view `height` rows tall within their list.
    pub fn clamp_files(&mut self, height: usize) {
        self.files_list.clamp(self.files.tree.row_count(), height);
    }

    /// Lays the files out as `layout`, and gives the command that asks for their order.
    pub fn lay_out_files(&mut self, layout: Layout, height: usize) -> Option<Command> {
        rebuild_tree_in_view(&mut self.files, &mut self.files_list, height, |files| {
            files.lay_out(layout)
        })
    }

    /// Puts the files in the order of `paths`. Unlike a commit's files, the selected path stays
    /// selected even on the first row: the order may come while the user is about to stage it.
    pub fn files_ordered(
        &mut self,
        paths: Result<Vec<String>, String>,
        height: usize,
    ) -> (Result<(), String>, Option<Command>) {
        let (changed, again) = rebuild_tree(&mut self.files, &mut self.files_list, |files| {
            files.ordered(paths)
        });
        let ordered = changed.map(|changed| {
            if changed {
                let rows = self.files.tree.row_count();
                self.files_list.scroll_to_selection(rows, height);
            }
        });
        (ordered, again)
    }

    /// Selects the first of the files selected, as they are gone.
    pub fn collapse_files(&mut self) {
        self.files_list.collapse_to_top();
    }

    /// Selects the first of the branches selected, as they are gone.
    pub fn collapse_branches(&mut self) {
        self.branches.list.collapse_to_top();
    }

    /// Selects the first branch, which is the one checked out.
    pub fn select_first_branch(&mut self) {
        self.branches.list = ListState::default();
    }

    /// Selects the newest commit and the newest entry of the reflog, as `HEAD` has moved.
    pub fn select_newest_commits(&mut self) {
        self.log.listed_mut().list = ListState::default();
        self.reflog.list = ListState::default();
    }

    pub fn select_newest_stash(&mut self) {
        self.stash.list = ListState::default();
    }

    /// Selects the first of the commits selected, as they are gone.
    pub fn collapse_commits(&mut self) {
        self.log.listed_mut().list.collapse_to_top();
    }

    /// Selects only the commit at `index`, in a view `height` rows tall.
    pub fn select_commit(&mut self, index: usize, height: usize) {
        let Listed { items, list, .. } = self.log.listed_mut();
        list.select_only(index, items.len(), height);
    }

    /// Has the selection follow the commits selected, which moved `by` places.
    pub fn shift_commits(&mut self, by: isize, height: usize) {
        let Listed { items, list, .. } = self.log.listed_mut();
        list.shift(by, items.len(), height);
    }

    /// Takes `rows` out of the range selected, as those are gone.
    pub fn shrink_commit_range(&mut self, rows: usize) {
        self.log.listed_mut().list.shrink_range(rows);
    }

    /// Scrolls the commits by `rows`, and says whether there was anywhere to go.
    pub fn scroll_commits(&mut self, rows: isize, height: usize) -> bool {
        let Listed { items, list, .. } = self.log.listed_mut();
        let before = list.offset;
        list.scroll(rows, items.len(), height);
        list.offset != before
    }

    /// Opens the branches of the remote selected, and says whether one is.
    pub fn open_remote(&mut self) -> bool {
        let Some(remote) = self.remotes.selected() else {
            return false;
        };
        self.remote_branches = Some(RemoteBranches::of(remote));
        true
    }

    pub fn close_remote(&mut self) {
        self.remote_branches = None;
    }

    /// Reads the first commits `of` a branch or tag that the filter of the log leaves, in place of
    /// any asked for before.
    pub fn read_branch_commits(&mut self, of: CommitsOf) -> Command {
        let of = CommitsOf {
            filter: self.log.filter().cloned(),
            ..of
        };
        self.branch_commits_wanted = Some(of.clone());
        Command::LoadBranchCommits {
            of,
            limit: Some(COMMIT_LIMIT),
            reload: false,
        }
    }

    /// Whether the commits `of` a branch or tag are still those to show.
    pub fn awaits_branch_commits(&self, of: &CommitsOf) -> bool {
        (self.branch_commits_wanted.as_ref()).is_none_or(|wanted| wanted == of)
    }

    /// Shows the commits of a branch or tag.
    pub fn show_branch_commits(&mut self, shown: BranchCommits) {
        self.branch_commits = Some(shown);
    }

    /// Takes in the commits shown of a branch or tag as they were `read` again, at most `limit`,
    /// in a view `height` rows tall.
    pub fn branch_commits_reloaded(
        &mut self,
        read: GraphedCommits,
        limit: Option<usize>,
        height: usize,
        stack_branch_heads: HashSet<String>,
    ) {
        let shown = self.branch_commits.as_mut();
        if let Some(shown) = shown.filter(|it| !it.commits.has_more_than(limit)) {
            shown.reloaded(read, limit, height, stack_branch_heads);
        }
    }

    pub fn close_branch_commits(&mut self) {
        self.branch_commits = None;
    }

    /// Reads the commits shown of a branch again, as the filter of the log has them.
    fn filter_branch_commits(&mut self) -> Option<Command> {
        let shown = self.branch_commits.as_mut()?;
        shown.of.filter = self.log.filter().cloned();
        Some(shown.reload())
    }

    /// Reads the rest of the commits that `view` lists, if there may be more, once `row` is near
    /// the last one read.
    pub fn read_rest(&mut self, view: View, row: usize) -> Option<Command> {
        match view {
            View::Commits => self.log.read_rest(row),
            View::BranchCommits => {
                let shown = self.branch_commits.as_mut()?;
                start_reading_rest(&mut shown.commits, row)?;
                Some(shown.reload())
            }
            _ => None,
        }
    }

    /// Lists only the commits that `filter` leaves from now on, in more of the screen.
    pub fn start_filtering(&mut self, filter: LogFilter) -> Vec<Command> {
        if self.screen_mode == ScreenMode::Normal {
            self.screen_mode = ScreenMode::Half;
        }
        let mut reads = vec![self.log.start_filtering(filter)];
        reads.extend(self.filter_branch_commits());
        reads
    }

    /// Lists every commit again, in the screen that `start_filtering` took from, and gives the one
    /// that was selected, for `select_again` once the height of the view is known, and what
    /// to read again.
    pub fn stop_filtering(&mut self) -> (Option<Commit>, Option<Command>) {
        if self.screen_mode == ScreenMode::Half {
            self.screen_mode = ScreenMode::Normal;
        }
        let selected = self.log.stop_filtering();
        (selected, self.filter_branch_commits())
    }

    pub fn show_commit_files(&mut self, files: CommitFiles) {
        self.commit_files = Some(files);
    }

    /// Takes note of what the commit whose files are shown was amended to.
    pub fn commit_files_become(&mut self, hash: Option<String>) {
        if let Some(shown) = &mut self.commit_files {
            shown.becomes = hash;
        }
    }

    /// Shows the `changes` of commit `hash`, which the one whose files are shown has become.
    pub fn commit_files_reloaded(&mut self, hash: String, changes: CommitChanges) {
        if let Some(shown) = &mut self.commit_files {
            shown.hash = hash;
            shown.parent = changes.parent;
            shown.versions = changes.versions;
            rebuild_tree(&mut shown.files, &mut shown.list, |tree| {
                tree.set_files(changes.files);
            });
        }
    }

    pub fn close_commit_files(&mut self) {
        self.commit_files = None;
    }

    pub fn show_files_tab(&mut self, tab: FilesTab) {
        self.files_tab = tab;
    }

    /// Shows the local branches, rather than another tab or a remote's branches.
    pub fn show_local_branches(&mut self) {
        self.branches_tab = BranchesTab::Local;
        self.remote_branches = None;
    }

    pub fn show_commits_tab(&mut self) {
        self.commits_tab = CommitsTab::Commits;
    }

    /// Shows the next tab of the focused panel, or the previous, and says whether it has any.
    pub fn cycle_tab(&mut self, forward: bool, has_reviews: bool) -> bool {
        match self.focused {
            Panel::Files => {
                let tabs = [FilesTab::Files, FilesTab::Worktrees, FilesTab::Submodules];
                self.files_tab = cycle(&tabs, self.files_tab, forward);
            }
            Panel::Commits => {
                let tabs = [CommitsTab::Commits, CommitsTab::Reflog];
                self.commits_tab = cycle(&tabs, self.commits_tab, forward);
            }
            Panel::Branches => {
                let mut tabs = vec![BranchesTab::Local, BranchesTab::Remotes, BranchesTab::Tags];
                if has_reviews {
                    tabs.push(BranchesTab::PullRequests);
                }
                self.branches_tab = cycle(&tabs, self.branches_tab, forward);
            }
            Panel::Status | Panel::Stash => return false,
        }
        true
    }

    /// Has `panel` be the side panel that is focused once the focus is in one.
    pub fn focus_panel(&mut self, panel: Panel) {
        self.focused = panel;
    }

    pub fn set_focus(&mut self, focus: Focus) {
        self.focus = focus;
    }

    pub fn change_screen_mode(&mut self, forward: bool) {
        self.screen_mode = if forward {
            self.screen_mode.next()
        } else {
            self.screen_mode.previous()
        };
    }

    /// Scrolls the focused list sideways to what `scroll` makes of the columns scrolled by.
    pub fn scroll_sideways(&mut self, scroll: impl FnOnce(usize) -> usize) {
        self.side_left = scroll(self.side_left);
    }

    pub fn scroll_to_start_of_lines(&mut self) {
        self.side_left = 0;
    }

    /// Takes note of the row that the pointer rests on, and says whether it is another.
    pub fn hover(&mut self, row: Option<(Panel, usize)>) -> bool {
        std::mem::replace(&mut self.hovered, row) != row
    }
}

/// The tab after `current` in `tabs`, or the one before it unless `forward`, wrapping around.
pub fn cycle<T: Copy + PartialEq>(tabs: &[T], current: T, forward: bool) -> T {
    let index = tabs
        .iter()
        .position(|&tab| tab == current)
        .unwrap_or_default();
    let step = if forward { 1 } else { tabs.len() - 1 };
    tabs[(index + step) % tabs.len()]
}

/// Lets tests list what a refresh would.
#[cfg(test)]
impl Panels {
    pub fn files_mut(&mut self) -> &mut WorkingTreeFiles {
        &mut self.files
    }

    pub fn files_list_mut(&mut self) -> &mut ListState {
        &mut self.files_list
    }

    pub fn worktrees_mut(&mut self) -> &mut Listed<Worktree> {
        &mut self.worktrees
    }

    pub fn submodules_mut(&mut self) -> &mut Listed<Submodule> {
        &mut self.submodules
    }

    pub fn branches_mut(&mut self) -> &mut Listed<Branch> {
        &mut self.branches
    }

    pub fn remotes_mut(&mut self) -> &mut Listed<Remote> {
        &mut self.remotes
    }

    pub fn reflog_mut(&mut self) -> &mut Listed<ReflogEntry> {
        &mut self.reflog
    }

    pub fn stash_mut(&mut self) -> &mut Listed<StashEntry> {
        &mut self.stash
    }

    pub fn commits_mut(&mut self) -> &mut CommitList {
        self.log.commits_mut()
    }

    pub fn set_branches_tab(&mut self, branches_tab: BranchesTab) {
        self.branches_tab = branches_tab;
    }

    pub fn set_commits_tab(&mut self, commits_tab: CommitsTab) {
        self.commits_tab = commits_tab;
    }

    pub fn set_screen_mode(&mut self, screen_mode: ScreenMode) {
        self.screen_mode = screen_mode;
    }

    pub fn commit_files_mut(&mut self) -> Option<&mut CommitFiles> {
        self.commit_files.as_mut()
    }

    pub fn set_remote_branches(&mut self, shown: Option<RemoteBranches>) {
        self.remote_branches = shown;
    }
}
