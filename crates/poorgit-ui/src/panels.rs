//! The side panels: what each lists, which tab of it shows, and which has focus.

use poorgit_config::ScreenMode;
use poorgit_core::{CommitsOf, WorkingTreeFiles};
use poorgit_git::{Branch, ReflogEntry, Remote, Submodule, Tag, Worktree};

use crate::app::{
    BranchCommits, BranchesTab, CommitFiles, CommitsTab, FilesTab, Filtering, Focus, RemoteBranches,
};
use crate::commits::CommitList;
use crate::layout::Panel;
use crate::list::{ListState, Listed, StashEntry};

pub struct Panels {
    pub files: WorkingTreeFiles,
    pub files_list: ListState,
    pub files_tab: FilesTab,
    pub worktrees: Listed<Worktree>,
    pub submodules: Listed<Submodule>,
    pub branches: Listed<Branch>,
    pub branches_tab: BranchesTab,
    pub remotes: Listed<Remote>,
    /// The branches of a remote the remotes tab shows in place of the remotes.
    pub remote_branches: Option<RemoteBranches>,
    /// The commits of a branch or tag the branches panel shows in place of the branches.
    pub branch_commits: Option<BranchCommits>,
    /// Those asked for last to show there. Others asked for before can take longer to read.
    pub branch_commits_wanted: Option<CommitsOf>,
    pub tags: Listed<Tag>,
    pub commits: CommitList,
    /// What the commits are filtered by, if anything.
    pub filtering: Option<Filtering>,
    pub commits_tab: CommitsTab,
    pub reflog: Listed<ReflogEntry>,
    /// The selected commit's files, while the commits panel shows them.
    pub commit_files: Option<CommitFiles>,
    pub stash: Listed<StashEntry>,
    /// The side panel last focused, which the main pane shows what is selected in.
    pub focused: Panel,
    /// What the keys are for.
    pub focus: Focus,
    /// How much of the screen the focused side panel or diff takes.
    pub screen_mode: ScreenMode,
    /// How many columns the focused side panel's list is scrolled sideways.
    pub side_left: usize,
    /// The side panel and the row of its view that the pointer rests on.
    pub hovered: Option<(Panel, usize)>,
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
            commits: CommitList::default(),
            filtering: None,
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
}
