mod bisecting;
mod branching;
mod changes;
mod committing;
mod comparing;
mod copying;
mod files;
mod filtering;
mod keys;
mod mouse;
mod panes;
mod patching;
mod popups;
mod reviewing;
mod searching;
mod submodules;

use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;

use poorgit_agents::Comment as AgentComment;
use poorgit_config::{Background, FileTreeSortOrder, ScreenMode};
use poorgit_core::pull_requests::PullRequests;
use poorgit_core::{
    AgentEvent, Capabilities, Change, CheckoutOp, Command, CommitLayout, CommitsOf, CountedLines,
    DiffRange, Event, OfDiff, ReviewCommand, ReviewEvent, Snapshot, Source, SubmoduleOp, SyncOp,
    Unfinished, WorkingTreeFiles,
};
use poorgit_diff::{CustomPatch, ToggledFile};
use poorgit_filetree::{FileTree, Layout, Node, Options, SortOrder};
use poorgit_git::bstr::BString;
use poorgit_git::command_log::Logged;
use poorgit_git::{
    Bisect, Branch, Commit as GitCommit, Head, LineCounts, Operation, RecentRepository,
    ReflogEntry, Remote, RemoteBranch, StashKind, Stop, Submodule, Tag, Worktree,
};
use poorgit_graph::Symbols;
use poorgit_hosting::forge::Forges;
use poorgit_hosting::pull_request::ReviewRequest;
use poorgit_renderer::Update;
use poorgit_term::Image;
use ratatui::layout::{Position, Rect};

pub use comparing::Comparison;
pub use filtering::Filtering;

use crate::autoscroll::Tick;
use crate::branches::BranchColors;
use crate::command_log::CommandLog;
use crate::commits::CommitList;
use crate::icons::Icons;
use crate::keybindings::Key;
use crate::layout::{self, Fitted, Panel, SidePanels};
use crate::list::{List, ListState, Listed, StashEntry, rebuild_tree};
use crate::markdown::Look;
use crate::merge_conflicts::Conflicts;
use crate::pane::{DiffPane, PaneId};
use crate::pictures::{Fit, Fitting, Pictures};
use crate::popup::{Popup, Prompted, TextBox};
use crate::popups::Popups;
use crate::reviews::{self, Reviews};
use crate::scrolling::Scroll;
use crate::search::{Match, SearchPrompt, Searched};
use crate::status::{self, Statuses};
use crate::task::{Commit, EndIn, Leaving, MessageFor, OpenOn, Opening};
use crate::theme::Theme;
use crate::{Config, view};
use changes::{Syncing, tag_status, undo_status};
use mouse::Drag;
use panes::{AllBranchesLog, CarryOn, RendererChoice, Sides};
use patching::FilesFor;

pub use poorgit_core::DiffRequest;

/// What the keys are for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Focus {
    /// The one in `App::focused`.
    SidePanel,
    Pane(PaneId),
    CommandLog,
}

/// What a side panel shows: one of its tabs, or a subview opened from one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum View {
    Status,
    Files,
    Worktrees,
    Submodules,
    LocalBranches,
    Remotes,
    /// The open remote's branches.
    RemoteBranches,
    Tags,
    /// The open pull requests, to review.
    PullRequests,
    /// The files of the pull request opened from those.
    ReviewFiles,
    /// The commits of a branch or tag, opened from the branches panel.
    BranchCommits,
    Commits,
    /// The commits of the pull request whose files are open, in place of the branch's.
    ReviewCommits,
    /// The files of the commit opened from the commits.
    CommitFiles,
    Reflog,
    Stash,
}

impl View {
    /// Whether the tab keys switch tabs in it: a commit's or pull request's files show in place of
    /// the tabs, and the stash has none.
    fn switches_tabs(self) -> bool {
        !matches!(
            self,
            View::Status | View::CommitFiles | View::ReviewFiles | View::Stash
        )
    }

    /// Whether it is opened from another view, in its place.
    fn is_subview(self) -> bool {
        matches!(
            self,
            View::RemoteBranches
                | View::BranchCommits
                | View::CommitFiles
                | View::ReviewFiles
                | View::ReviewCommits
        )
    }

    fn is_of_reviews(self) -> bool {
        matches!(self, View::PullRequests | View::ReviewFiles)
    }

    fn selects_ranges(self) -> bool {
        matches!(
            self,
            View::Files
                | View::LocalBranches
                | View::RemoteBranches
                | View::Commits
                | View::BranchCommits
                | View::CommitFiles
                | View::ReviewFiles
                | View::ReviewCommits
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    Quit,
    QuitInStartingDirectory,
    CompareOptions,
    /// Lists only the commits of a path or an author.
    FilterLogOptions,
    /// Offers the repositories opened before, to switch to one.
    RecentRepositories,
    ShellCommand,
    EditConfig,
    /// Opens the diff shown in the tool that git's config names.
    OpenDiffTool,
    ShowAllBranchesLog {
        backward: bool,
    },
    Suspend,
    PrevItem,
    NextItem,
    PrevBlock,
    NextBlock,
    JumpToBlock(Panel),
    TogglePanel,
    Stage,
    /// Stages or unstages the selected files and directories.
    ToggleStaged,
    ToggleStagedAll,
    StageEntity,
    StageChangeUnit,
    /// Discards the selected lines, or unstages them in the staged pane.
    DiscardLines,
    ShowConsumers,
    ReadComments,
    /// Opens the selected pull request's files, to review their diffs.
    Review,
    ToggleViewed,
    ToggleFileViewed,
    NextUnviewed,
    /// Chooses which changes of the pull request to show, such as those since a commit.
    ChangesSince,
    /// Goes from the comment selected in the comments tab to its lines in the diff.
    GoToComment,
    Comment,
    DeleteComment,
    SubmitReview,
    MergePullRequest,
    /// Puts the selected pull request in a stack with those that it builds on.
    StackPullRequest,
    /// Offers the remotes whose repositories pull requests can go into.
    SelectBaseRepository,
    Select(Move),
    ScrollUpMain,
    ScrollDownMain,
    ScrollLeft,
    ScrollRight,
    ToggleDirectory,
    CollapseAll,
    ExpandAll,
    ToggleTreeView,
    Refresh,
    FocusMainView,
    Return,
    CycleDiffRenderers,
    CycleDiffRenderersReverse,
    /// Adds `by` lines of context to the diff, or takes them away if negative.
    ChangeContext(i32),
    ChangeRenameThreshold(i32),
    ToggleWhitespace,
    ToggleGenerated,
    NextScreenMode,
    PrevScreenMode,
    CommitChanges,
    CommitWithoutHooks,
    AmendLastCommit,
    CommitInEditor,
    FindFixupBase,
    OpenCommitFiles,
    /// Goes back from the files of a commit or a pull request.
    CloseFiles,
    CheckoutBranch,
    CheckoutByName,
    CheckoutPrevious,
    ForceCheckout,
    /// Offers to check out the selected commit, or a branch at it.
    CheckoutCommit,
    MoveCommitsToNewBranch,
    FastForward,
    RebaseOntoBranch,
    MergeIntoCurrentBranch,
    DiscardChanges,
    /// lazygit's reset menu of the files panel.
    ResetOptions,
    ResetToUpstream,
    ResetToSelected,
    AmendAttribute,
    CopyCommits,
    PasteCommits,
    ResetCopiedCommits,
    RevertCommits,
    NewBranch,
    RenameBranch,
    DeleteBranch,
    NextTab,
    PrevTab,
    OpenRemote,
    CloseRemote,
    OpenBranchCommits,
    CloseBranchCommits,
    UpstreamOptions,
    SetAsUpstream,
    CreatePullRequest,
    PullRequestOptions,
    CopyPullRequestUrl,
    /// Copies the name, path or hash of what is selected.
    CopySelected,
    CopyCommitMenu,
    CopyFileMenu,
    CopyDiffLines,
    OpenPullRequest,
    OpenPullRequestAtLine,
    OpenCommitInBrowser,
    /// How the commits are listed.
    LogOptions,
    BisectOptions,
    Fetch,
    Pull,
    Push,
    Stash(StashKind),
    StashOptions,
    IgnoreOptions,
    StatusFilterOptions,
    StashApply,
    StashPop,
    StashDrop,
    StashRename,
    TagCommit,
    NewTag,
    DeleteTag,
    PushTag,
    NewRemote,
    EditRemote,
    RemoveRemote,
    FetchRemote,
    DeleteRemoteBranches,
    Undo,
    Redo,
    SwitchWorktree,
    NewWorktree,
    RemoveWorktree,
    EnterSubmodule,
    NewSubmodule,
    UpdateSubmodule,
    InitSubmodule,
    EditSubmoduleUrl,
    RemoveSubmodule,
    BulkSubmoduleOptions,
    SquashDown,
    Fixup,
    EditCommit,
    DropCommit,
    PickCommit,
    RebaseOptions,
    /// lazygit's extras menu, of the command log.
    CommandLogMenu,
    /// The changes that are running and queued, to cancel one.
    QueueMenu,
    /// A move through the focused command log.
    LeaveCommandLog,
    Reword,
    RewordInEditor,
    SetFixupMessage,
    CreateFixupCommit,
    SquashAbove,
    MoveCommitDown,
    MoveCommitUp,
    AmendTo,
    QuickStartRebase,
    MarkRebaseBase,
    MergeOptions,
    CheckoutCommitFile,
    DiscardCommitFiles,
    EditFiles,
    OpenFile,
    /// Opens the diff's selected line in the editor.
    EditLine,
    TogglePatchFile,
    TogglePatchAll,
    PatchOptions,
    /// Opens the prompt that filters or searches what has focus.
    StartSearch,
    Merge(MergeKey),
    /// lazygit's keybindings menu, of the keys that work where focus is.
    KeybindingsMenu,
}

/// What a key does in the merge conflicts view.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MergeKey {
    PickHunk,
    PickBoth,
    PrevHunk,
    NextHunk,
    PrevConflict,
    NextConflict,
    Undo,
    Edit,
    OpenFile,
    Options,
}

impl Action {
    /// Whether the options bar leaves its key out while the focused panel has nothing selected.
    fn needs_selection(&self) -> bool {
        !matches!(
            self,
            Action::CommitChanges
                | Action::CommitWithoutHooks
                | Action::AmendLastCommit
                | Action::CommitInEditor
                | Action::FindFixupBase
                | Action::LogOptions
                | Action::Stash(_)
                | Action::StashOptions
                | Action::StatusFilterOptions
                | Action::ResetOptions
                | Action::NewWorktree
                | Action::NewSubmodule
                | Action::NewRemote
                | Action::SelectBaseRepository
                | Action::NewTag
                | Action::CloseRemote
                | Action::CloseBranchCommits
                | Action::CloseFiles
        )
    }

    /// Whether the keybindings menu lists it under navigation, as lazygit's list controller
    /// tags the moves through a list.
    fn navigates(self) -> bool {
        matches!(
            self,
            Action::PrevItem
                | Action::NextItem
                | Action::ScrollLeft
                | Action::ScrollRight
                | Action::Select(
                    Move::PrevPage
                        | Move::NextPage
                        | Move::Top
                        | Move::Bottom
                        | Move::ToggleRange
                        | Move::ExtendUp
                        | Move::ExtendDown
                )
        )
    }

    /// How it scrolls a view `page` rows tall that has nothing to select, if it moves.
    fn scroll(self, page: usize) -> Option<Scroll> {
        Some(match self {
            Action::PrevItem => Scroll::Up(1),
            Action::NextItem => Scroll::Down(1),
            Action::Select(Move::PrevPage) => Scroll::Up(page),
            Action::Select(Move::NextPage) => Scroll::Down(page),
            Action::Select(Move::Top) => Scroll::Up(usize::MAX),
            Action::Select(Move::Bottom) => Scroll::Down(usize::MAX),
            _ => return None,
        })
    }

    /// lazygit's description of the binding, which the keybindings menu lists it as; `None`
    /// where lazygit gives none, which leaves it out.
    fn description(self) -> Option<&'static str> {
        Some(match self {
            Action::PrevItem
            | Action::NextItem
            | Action::PrevBlock
            | Action::NextBlock
            | Action::JumpToBlock(_)
            | Action::Select(Move::Match(_)) => return None,
            Action::CommitChanges => "Commit",
            Action::CommitWithoutHooks => "Commit changes without pre-commit hook",
            Action::AmendLastCommit => "Amend last commit",
            Action::CommitInEditor => "Commit changes using git editor",
            Action::FindFixupBase => FIND_FIXUP_BASE,
            Action::Quit => "Quit",
            Action::QuitInStartingDirectory => "Quit without changing directory",
            Action::CompareOptions => "View diffing options",
            Action::FilterLogOptions => "View filter options",
            Action::RecentRepositories => "Switch to a recent repo",
            Action::ShellCommand => "Execute shell command",
            Action::EditConfig => "Edit config file",
            Action::OpenDiffTool => "Open external diff tool (git difftool)",
            Action::ShowAllBranchesLog { backward: false } => "Show/cycle all branch logs",
            Action::ShowAllBranchesLog { backward: true } => "Show/cycle all branch logs (reverse)",
            Action::Suspend => "Suspend the application",
            Action::TogglePanel => "Switch diff pane",
            Action::Stage | Action::ToggleStaged => "Stage",
            Action::ToggleStagedAll => "Stage all",
            Action::StageEntity => "Stage entity",
            Action::StageChangeUnit => "Stage change unit",
            Action::ShowConsumers => "Show consumers",
            Action::ReadComments => "Read comments",
            Action::Review => "Review",
            Action::ToggleViewed => "Toggle viewed",
            Action::ToggleFileViewed => "Toggle file viewed",
            Action::NextUnviewed => "Go to next unviewed file",
            Action::ChangesSince => "Show changes since",
            Action::GoToComment => "Go to the comment's lines",
            Action::Comment => "Comment",
            Action::DeleteComment => "Delete pending comment",
            Action::SubmitReview => "Submit review",
            Action::MergePullRequest => "Merge pull request",
            Action::StackPullRequest => "Stack pull request",
            Action::SelectBaseRepository => "Select base repository",
            Action::Select(Move::PrevHunk) => "Go to previous hunk",
            Action::Select(Move::NextHunk) => "Go to next hunk",
            Action::Select(Move::PrevFile) => "Go to previous file",
            Action::Select(Move::NextFile) => "Go to next file",
            Action::Select(Move::ToggleHunk) => "Toggle hunk selection",
            Action::Select(Move::ToggleRange) => "Toggle range select",
            Action::Select(Move::ExtendUp) => "Range select up",
            Action::Select(Move::ExtendDown) => "Range select down",
            Action::Select(Move::PrevPage) => "Previous page",
            Action::Select(Move::NextPage) => "Next page",
            Action::Select(Move::Top) => "Scroll to top",
            Action::Select(Move::Bottom) => "Scroll to bottom",
            Action::ScrollUpMain => "Scroll up main window",
            Action::ScrollDownMain => "Scroll down main window",
            Action::ScrollLeft => "Scroll left",
            Action::ScrollRight => "Scroll right",
            Action::ToggleDirectory => "Toggle directory",
            Action::CollapseAll => "Collapse all files",
            Action::ExpandAll => "Expand all files",
            Action::ToggleTreeView => "Switch between file tree and flat list",
            Action::Refresh => "Refresh",
            Action::FocusMainView => "Focus main view",
            Action::Return
            | Action::LeaveCommandLog
            | Action::CloseRemote
            | Action::CloseBranchCommits
            | Action::CloseFiles => "Cancel",
            Action::CycleDiffRenderers => "Cycle diff renderers",
            Action::CycleDiffRenderersReverse => "Cycle diff renderers (reverse)",
            Action::ChangeContext(by) if by > 0 => "Increase diff context size",
            Action::ChangeContext(_) => "Decrease diff context size",
            Action::ChangeRenameThreshold(by) if by > 0 => "Increase rename similarity threshold",
            Action::ChangeRenameThreshold(_) => "Decrease rename similarity threshold",
            Action::ToggleWhitespace => "Toggle whitespace",
            Action::ToggleGenerated => "Show or hide generated files",
            Action::NextScreenMode => "Next screen mode (normal/half/fullscreen)",
            Action::PrevScreenMode => "Prev screen mode",
            Action::OpenCommitFiles => "View files",
            Action::CheckoutBranch | Action::CheckoutCommit | Action::CheckoutCommitFile => {
                "Checkout"
            }
            Action::CheckoutByName => "Checkout by name",
            Action::CheckoutPrevious => "Checkout previous branch",
            Action::ForceCheckout => "Force checkout",
            Action::MoveCommitsToNewBranch => "Move commits to new branch",
            Action::FastForward => "Fast-forward",
            Action::RebaseOntoBranch => "Rebase branch",
            Action::MergeIntoCurrentBranch => "Merge",
            Action::DiscardChanges | Action::DiscardCommitFiles | Action::DiscardLines => "Discard",
            Action::ResetOptions | Action::ResetToSelected => "Reset",
            Action::ResetToUpstream => "View upstream reset options",
            Action::AmendAttribute => "Amend commit attribute",
            Action::CopyCommits => "Copy (cherry-pick)",
            Action::PasteCommits => "Paste (cherry-pick)",
            Action::ResetCopiedCommits => "Reset copied (cherry-picked) commits selection",
            Action::RevertCommits => "Revert",
            Action::NewBranch => "New branch",
            Action::RenameBranch => "Rename branch",
            Action::DeleteBranch | Action::DeleteTag | Action::DeleteRemoteBranches => "Delete",
            Action::NextTab => "Next tab",
            Action::PrevTab => "Previous tab",
            Action::OpenRemote => "View branches",
            Action::OpenBranchCommits => "View commits",
            Action::UpstreamOptions => "View upstream options",
            Action::SetAsUpstream => "Set as upstream",
            Action::CreatePullRequest => "Create pull request",
            Action::PullRequestOptions => "View create pull request options",
            Action::CopyPullRequestUrl => "Copy pull request URL",
            Action::CopySelected => "Copy name, path or hash to clipboard",
            Action::CopyCommitMenu => "Copy commit attribute to clipboard",
            Action::CopyFileMenu => "Copy to clipboard",
            Action::CopyDiffLines => "Copy selected diff lines to clipboard",
            Action::OpenPullRequest => "Open pull request in browser",
            Action::OpenPullRequestAtLine => "Open pull request at selected line",
            Action::OpenCommitInBrowser => "Open commit in browser",
            Action::LogOptions => "View log options",
            Action::BisectOptions => "View bisect options",
            Action::Fetch | Action::FetchRemote => "Fetch",
            Action::Pull => "Pull",
            Action::Push => "Push",
            Action::Stash(_) => "Stash",
            Action::StashOptions => "View stash options",
            Action::IgnoreOptions => "Ignore or exclude file",
            Action::StatusFilterOptions => "Filter files by status",
            Action::StashApply => "Apply",
            Action::StashPop => "Pop",
            Action::StashDrop | Action::DropCommit => "Drop",
            Action::StashRename => "Rename stash",
            Action::TagCommit => "Tag commit",
            Action::NewTag => "New tag",
            Action::PushTag => "Push tag",
            Action::NewRemote => "New remote",
            Action::EditRemote | Action::EditFiles => "Edit",
            Action::RemoveRemote => "Remove remote",
            Action::Undo | Action::Merge(MergeKey::Undo) => "Undo",
            Action::Redo => "Redo",
            Action::SwitchWorktree => "Switch",
            Action::NewWorktree => "New worktree",
            Action::RemoveWorktree => "Remove",
            Action::EnterSubmodule => "Enter",
            Action::NewSubmodule => "New submodule",
            Action::UpdateSubmodule => "Update",
            Action::InitSubmodule => "Initialise",
            Action::EditSubmoduleUrl => "Update submodule URL",
            Action::RemoveSubmodule => "Remove",
            Action::BulkSubmoduleOptions => "View bulk submodule options",
            Action::SquashDown => "Squash",
            Action::Fixup => "Fixup",
            Action::EditCommit => "Edit (start interactive rebase)",
            Action::PickCommit => "Pick",
            Action::RebaseOptions => "View merge/rebase options",
            Action::CommandLogMenu => "View command log options",
            Action::QueueMenu => "Cancel a running or queued change",
            Action::Reword => "Reword",
            Action::RewordInEditor => "Reword with editor",
            Action::SetFixupMessage => "Set fixup message",
            Action::CreateFixupCommit => "Create fixup commit",
            Action::SquashAbove => "Apply fixup commits",
            Action::MoveCommitDown => "Move commit down one",
            Action::MoveCommitUp => "Move commit up one",
            Action::AmendTo => "Amend",
            Action::QuickStartRebase => "Start interactive rebase",
            Action::MarkRebaseBase => "Mark as base commit for rebase",
            Action::MergeOptions | Action::Merge(MergeKey::Options) => {
                "View merge conflict options"
            }
            Action::OpenFile | Action::Merge(MergeKey::OpenFile) => "Open file",
            Action::EditLine | Action::Merge(MergeKey::Edit) => "Edit file",
            Action::TogglePatchFile => "Toggle file included in patch",
            Action::TogglePatchAll => "Toggle all files",
            Action::PatchOptions => "View custom patch options",
            Action::StartSearch => "Search the current view by text",
            Action::Merge(MergeKey::PickHunk) => "Pick hunk",
            Action::Merge(MergeKey::PickBoth) => "Pick both hunks",
            Action::Merge(MergeKey::PrevHunk) => "Previous hunk",
            Action::Merge(MergeKey::NextHunk) => "Next hunk",
            Action::Merge(MergeKey::PrevConflict) => "Previous conflict",
            Action::Merge(MergeKey::NextConflict) => "Next conflict",
            Action::KeybindingsMenu => "Open keybindings menu",
        })
    }
}

/// A move of the selection in the focused diff pane.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Move {
    PrevHunk,
    NextHunk,
    PrevFile,
    NextFile,
    ToggleHunk,
    ToggleRange,
    ExtendUp,
    ExtendDown,
    PrevPage,
    NextPage,
    Top,
    Bottom,
    Match(Match),
}

/// What the mouse did, at a position on screen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mouse {
    Click,
    /// Moving with the button held down since a click.
    Drag,
    /// Letting go of the button.
    Release,
    ScrollUp,
    ScrollDown,
}

#[derive(Debug)]
pub enum Message {
    /// What the repository's session says.
    Core(Event),
    Key(Key),
    /// A key sent again while it is held.
    KeyRepeat(Key),
    Mouse {
        kind: Mouse,
        column: u16,
        row: u16,
    },
    Resize {
        width: u16,
        height: u16,
    },
    /// Time to look at the repository again: the terminal regained focus.
    Refresh,
    /// More of a rendering, or why it failed.
    Rendered {
        pane: PaneId,
        request: DiffRequest,
        update: Result<Update, String>,
    },
    /// A render has been running long enough to say it is loading.
    RenderSlow {
        pane: PaneId,
        request: DiffRequest,
    },
    /// What draws an image in its cells, or why it can't be drawn.
    PictureFitted {
        fit: Fit,
        image: Result<Image, String>,
    },
    /// The order of the files of the diff in this pane, which went ahead without it, is known.
    OrderReady(PaneId),
    Notice(String),
    /// The repositories opened before, but for this one, the latest first.
    RecentRepositoriesFound(Result<Vec<RecentRepository>, String>),
    /// The command of an editor that needs the terminal.
    EditorFound(String),
    /// The popup of this number has been shown long enough to read.
    PopupRead(u64),
    /// The hosting service has had a moment to work out what the list of pull requests lacks.
    RecheckReviews,
    /// `what`, such as `Patch`, is copied to the clipboard, or why not.
    Copied {
        what: Cow<'static, str>,
        result: Result<(), String>,
    },
    ClipboardRead(Result<String, String>),
    /// A toast has been shown long enough.
    StatusExpired(u64),
    /// Time for an autoscroll's tick of `generation`, if it is still the current one.
    Autoscroll(u64),
    /// Text the terminal pasted.
    Paste(String),
}

/// Why a selected block can't be acted on: only a part of it would be.
const STILL_READING: &str = "The selected lines are still being read";

/// The waiting statuses, as lazygit words them.
const CHECKING_OUT: &str = "Checking out";

const COMMITTING: &str = "Committing";

const APPLYING_FILTER: &str = "Applying filter";

const AMENDING: &str = "Amending";

const FINDING_CONSUMERS: &str = "Finding consumers";

const SENDING_COMMENT: &str = "Sending comment";

const FINDING_AGENTS: &str = "Finding agents";

const NO_ENTITY: &str = "The diff renderer doesn't say which entity the selected rows belong to";

const FETCHING: &str = "Fetching";

const LOADING_REVIEWS: &str = "Loading pull requests";
const SAVING_VIEWED: &str = "Saving viewed files";

const LOADING_MERGES: &str = "Checking whether it can be merged";
const FINDING_BASE_REMOTES: &str = "Checking the remotes";
const LOADING_STACK_LINK: &str = "Checking what it builds on";

const SENDING: &str = "Updating the pull request";

const PULLING: &str = "Pulling";

const PUSHING: &str = "Pushing";

const FAST_FORWARDING: &str = "Fast-forwarding";

const DELETING: &str = "Deleting";

const MERGING: &str = "Merging";

const CHERRY_PICKING: &str = "Cherry-picking";

const MOVING_COMMITS: &str = "Moving commits to new branch";

/// What resets the mode under way, at the end of the footer.
pub const RESET: &str = "(Reset)";

const REVERTING: &str = "Reverting";

const RESETTING: &str = "Resetting";

const STASHING: &str = "Stashing";

const ADDING_SUBMODULE: &str = "Adding submodule";
const INITIALISING_SUBMODULES: &str = "Initialising submodules";
const UPDATING_SUBMODULES: &str = "Updating submodules";
const UPDATING_URL: &str = "Updating URL";
const APPLYING_STASH: &str = "Applying stash";

const POPPING_STASH: &str = "Popping stash";

const UNDOING: &str = "Undoing";

const REDOING: &str = "Redoing";

const REBASING: &str = "Rebasing";

const BRANCH_GONE: &str = "The branch is gone";

const COMMIT_CHANGED: &str = "The commit has changed since";

const RESETS_PATCH: &str = "\n\nNote: This will reset the active custom patch!";

const CONFLICTS: &str = "Conflicts!";

const FIND_FIXUP_BASE: &str = "Find base commit for fixup";

const NO_BASE_BRANCH: &str = "Couldn't determine base branch";

const REWORDING: &str = "Rewording";

const MOVING: &str = "Moving";

const CREATING_FIXUP_COMMIT: &str = "Creating fixup commit";

const SQUASHING: &str = "Squashing";

const FIXING_UP: &str = "Fixing up";

const DROPPING: &str = "Dropping";

/// lazygit's `loadAllCommitsMargin`: selecting a commit this near the last of those read
/// reads the rest.
const LOAD_ALL_COMMITS_MARGIN: usize = 100;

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

/// A change to the custom patch: files of `commit` to put in whole, or take out if all of them
/// are in, or lines of them to put in, or take out if the first of them is in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PatchToggle {
    pub source: PatchSource,
    pub files: Vec<ToggledFile>,
}

/// The commit a custom patch is built from, and whether the patch can be moved out of it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PatchSource {
    pub commit: String,
    pub can_rebase: bool,
}

/// lazygit's title of `operation`'s options menu, and the options bar's name for the key that opens
/// it.
pub fn options_titles(operation: Operation) -> (&'static str, &'static str) {
    match operation {
        Operation::Rebase => ("Rebase options", "View rebase options"),
        Operation::Merge | Operation::SquashMerge => ("Merge options", "View merge options"),
        Operation::CherryPick => ("Cherry-pick options", "View cherry-pick options"),
        Operation::Revert => ("Revert options", "View revert options"),
        Operation::ApplyPatches => ("Applying patches", "View 'am' options"),
    }
}

/// What aborting `operation` is called.
pub(crate) fn abort_title(operation: Operation) -> &'static str {
    match operation {
        Operation::Rebase => "Abort the rebase",
        Operation::Merge | Operation::SquashMerge => "Abort the merge",
        Operation::CherryPick => "Abort the cherry-pick",
        Operation::Revert => "Abort the revert",
        Operation::ApplyPatches => "Abort applying patches",
    }
}

const NO_COMMENTS: &str = "There are no comments to read";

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

/// What takes the terminal over from poorgit for a while.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TerminalUser {
    /// The editor that runs with this command.
    Editor(String),
    /// This command, typed into the shell prompt.
    Shell(String),
    /// git's difftool, with this diff.
    DiffTool {
        source: Source,
        paths: Arc<[BString]>,
        is_of_one_file: bool,
    },
    /// The shell that poorgit was started from, until it continues poorgit.
    StartingShell,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Effect {
    /// Asks the repository's session.
    Core(Command),
    OpenRepo {
        opening: Opening,
        /// Whether to drop the changes waiting in this one, once the other has opened.
        drop_waiting: bool,
    },
    /// Answered by `Message::RecentRepositoriesFound`.
    FindRecentRepositories,
    /// Takes toast `id` away after a while.
    ExpireStatus {
        id: u64,
        after: std::time::Duration,
    },
    /// Sends `Message::Autoscroll` once the tick is due.
    Autoscroll(Tick),
    /// Starts rendering into `pane`, stopping any render into it before.
    Render {
        pane: PaneId,
        request: DiffRequest,
        rows_wanted: usize,
    },
    /// Reads the render running into `pane` until it has this many rows.
    ReadRender {
        pane: PaneId,
        rows: usize,
    },
    StopRender(PaneId),
    /// Opens files of the repository in the editor, at a line if given.
    Edit {
        paths: Vec<String>,
        line: Option<u32>,
        diff: Option<OfDiff>,
    },
    /// Opens `config.yml` in the editor.
    EditConfig,
    /// Gives the terminal to it.
    GiveTerminal(TerminalUser),
    /// Opens a file or directory of the repository in its default program.
    OpenFile {
        path: String,
        diff: Option<OfDiff>,
    },
    /// Fits an image to the cells it is drawn in, answered by `Message::PictureFitted`.
    FitPicture(Fitting),
    /// Opens a link with the platform's opener.
    OpenLink(String),
    /// Copies `text`, which is `what`, such as `Pull request URL`, to the clipboard.
    Copy {
        text: String,
        what: Cow<'static, str>,
    },
    /// Reads the text on the clipboard, answered by `Message::ClipboardRead`.
    ReadClipboard,
    /// Copies where `path` of the repository is in `worktree`, or in the one open.
    CopyFullPath {
        path: String,
        worktree: Option<PathBuf>,
    },
    /// Saves whether the command log is `hidden` in `state.yml`, for the next run to start so.
    RememberCommandLog {
        hidden: bool,
    },
    /// Sends `PopupRead` in a moment.
    GiveTimeToRead(u64),
    /// Sends `RecheckReviews` in a few seconds.
    WaitForService,
}

impl Effect {
    /// Whether it is answered by a message that opens a popup, so that one is expected.
    fn answers_with_popup(&self) -> bool {
        matches!(
            self,
            Self::FindRecentRepositories
                | Self::Core(
                    Command::Change(Change::Sync(_))
                        | Command::AnswerCredential(_)
                        | Command::PlanMerge(_)
                        | Command::PlanRebase { .. }
                        | Command::PlanMoveCommits(_)
                        | Command::FindBaseBranch(_)
                        | Command::Change(Change::StageAll)
                        | Command::FindConsumers(_)
                        | Command::Review(
                            ReviewCommand::LoadMerges(_)
                                | ReviewCommand::LoadStackLink { .. }
                                | ReviewCommand::FindBaseRemotes,
                        )
                        | Command::LoadCommitMessage { .. }
                )
        )
    }
}

/// What the core was asked for, by the id its answer comes back with, and what to do with that.
#[derive(Debug)]
struct Asked<T> {
    last_id: u32,
    waiting: HashMap<u32, T>,
}

impl<T> Default for Asked<T> {
    fn default() -> Self {
        Self {
            last_id: 0,
            waiting: HashMap::new(),
        }
    }
}

impl<T> Asked<T> {
    /// The id to ask with.
    fn ask(&mut self, then: T) -> u32 {
        self.last_id = self.last_id.wrapping_add(1);
        self.waiting.insert(self.last_id, then);
        self.last_id
    }

    fn answered(&mut self, id: u32) -> Option<T> {
        self.waiting.remove(&id)
    }
}

pub struct App {
    /// poorgit's own, shown in the footer.
    pub version: &'static str,
    pub config: Config,
    pub theme: Theme,
    /// `gui.theme.branchColorPatterns`, compiled.
    pub branch_colors: BranchColors,
    /// The commits between which the changes to generated files are shown too.
    generated_shown: Option<DiffRange>,
    /// The hosting services whose pull requests and reviews are read.
    pub forges: Forges,
    pub capabilities: Capabilities,
    pub pictures: Pictures,
    pub repo_name: String,
    pub head: Option<Head>,
    pub files: WorkingTreeFiles,
    pub files_list: ListState,
    pub commits: CommitList,
    /// The selected commit's files, while the commits panel shows them.
    pub commit_files: Option<CommitFiles>,
    pub commit_layout: CommitLayout,
    pub branches: Listed<Branch>,
    pub branches_tab: BranchesTab,
    pub remotes: Listed<Remote>,
    /// The branches of a remote the remotes tab shows in place of the remotes.
    pub remote_branches: Option<RemoteBranches>,
    /// The commits of a branch or tag the branches panel shows in place of the branches.
    pub branch_commits: Option<BranchCommits>,
    /// Those asked for last to show there. Others asked for before can take longer to read.
    branch_commits_wanted: Option<CommitsOf>,
    pushes_to_current: bool,
    updates_refs: bool,
    /// Whether a popup opened by `open` since the last message.
    popup_arrived: bool,
    /// Whether the last key pressed started what answers with a popup, which is then expected.
    asked_for_popup: bool,
    /// Whether the key being held marks files as viewed, or as not, once it has marked any.
    held_mark: Option<bool>,
    pub copied: Copied,
    pub pull_requests: PullRequests,
    /// The commit that the next rebase onto a branch leaves behind, with those below it.
    pub marked_base: Option<String>,
    asked_messages: Asked<MessageFor>,
    asked_files: Asked<FilesFor>,
    pub command_log: CommandLog,
    /// What the pointer is dragging.
    drag: Option<Drag>,
    pub stash: Listed<StashEntry>,
    pub commits_tab: CommitsTab,
    pub reflog: Listed<ReflogEntry>,
    pub tags: Listed<Tag>,
    pub reviews: Reviews,
    /// What was typed in a box closed without sending it, to go on with. A comment to an agent is
    /// kept until one has it, or it is copied.
    unsent: Option<TextBox>,
    /// The comment that agents are being looked for to send to.
    unaddressed: Option<AgentComment>,
    /// The boxes of reviews being sent, to open again with the error if sending fails.
    sending_reviews: Vec<(ReviewRequest, TextBox)>,
    /// Where the rebase, merge or the like under way has stopped.
    stop: Option<Stop>,
    pub rebased_branch: Option<String>,
    pub bisect: Option<Bisect>,
    /// The commit of the bisect that was last selected for the user to look at.
    bisect_looked_at: Option<String>,
    /// The subject of a merge aborted in the rebase under way, which goes on without it.
    aborted_merge: Option<String>,
    pub conflicts: Conflicts,
    /// The custom patch being built.
    pub patch: Option<CustomPatch>,
    /// What the selected commit, branch or tag is compared with, if anything.
    pub comparison: Option<Comparison>,
    /// The comparison to start once the commit it is with is known.
    asked_comparison: Option<Comparison>,
    /// What the commits are filtered by, if anything.
    pub filtering: Option<Filtering>,
    pub files_tab: FilesTab,
    pub worktrees: Listed<Worktree>,
    pub submodules: Listed<Submodule>,
    /// The repositories a submodule was entered from, to return to, the nearest last.
    pub parent_repos: Vec<PathBuf>,
    /// The fetches, pulls and pushes under way or queued, oldest first.
    syncing: Vec<Syncing>,
    /// The side panel last focused, which the main pane shows what is selected in.
    pub focused: Panel,
    /// What the keys are for.
    pub focus: Focus,
    /// How much of the screen the focused side panel or diff takes.
    pub screen_mode: ScreenMode,
    /// The main window's width when the diff was last asked for.
    diff_width: u16,
    carry_on: Option<CarryOn>,
    renderer: RendererChoice,
    pub background: Background,
    pub graph_symbols: Symbols,
    /// The selected node's unstaged changes.
    pub main: DiffPane,
    /// Its staged changes.
    pub secondary: DiffPane,
    line_counts: CountedLines,
    /// How many columns the focused side panel's list is scrolled sideways.
    pub side_left: usize,
    /// The side panel and the row of its view that the pointer rests on.
    pub hovered: Option<(Panel, usize)>,
    all_branches_log: AllBranchesLog,
    /// Which sides of the selected node have changes.
    sides: Sides,
    /// An error, shown in place of the key hints until the next key press.
    pub notice: Option<String>,
    /// What is under way, and toasts, before the key hints.
    pub statuses: Statuses,
    /// The changes sent that aren't done.
    unfinished: Unfinished,
    pub popups: Popups,
    /// The prompt for what to filter or search for, which takes the keys before `popup`, whose
    /// menu it may filter.
    pub prompt: Option<SearchPrompt>,
    /// The match to go to once all the commits `View` lists are read, unless the user goes on to
    /// something else.
    awaited_match: Option<(View, Match)>,
    /// What each was filtered or searched for before, the latest last.
    search_history: HashMap<Searched, Vec<String>>,
    /// The commands run from the shell prompt, the latest first.
    pub shell_commands: Vec<String>,
    /// The commit to start once everything has been staged for it.
    commit_once_staged: Option<Commit>,
    /// What worked out the menu in use.
    planned: Option<Effect>,
    /// The summary and description of a commit message popup closed without committing, to
    /// open with next time.
    preserved_message: (String, String),
    pub quit: Option<EndIn>,
    pub width: u16,
    pub height: u16,
}

impl App {
    /// The app for another repository, with what lasts as long as poorgit runs.
    pub fn switched_to(self, repo_name: String) -> Self {
        Self {
            version: self.version,
            graph_symbols: self.graph_symbols,
            commit_layout: self.commit_layout,
            command_log: self.command_log.in_another_repository(),
            shell_commands: self.shell_commands,
            ..Self::new(repo_name, self.config, self.background)
        }
    }

    pub fn new(repo_name: String, config: Config, background: Background) -> Self {
        let files = WorkingTreeFiles::new(tree_options(&config));
        let forges = Forges::default();
        let capabilities = Capabilities::resolve(config.features, !forges.is_empty());
        Self {
            version: "",
            graph_symbols: Symbols::default(),
            command_log: CommandLog::new(&config),
            theme: Theme::new(&config.gui.theme, background),
            branch_colors: BranchColors::new(&config.gui.theme.branch_color_patterns),
            generated_shown: None,
            forges,
            capabilities,
            pictures: Pictures::default(),
            screen_mode: config.gui.screen_mode,
            diff_width: 0,
            config,
            repo_name,
            head: None,
            files,
            files_list: ListState::default(),
            commits: CommitList::default(),
            commit_files: None,
            commit_layout: CommitLayout::default(),
            all_branches_log: AllBranchesLog::default(),
            branches: Listed::default(),
            branches_tab: BranchesTab::Local,
            remotes: Listed::default(),
            remote_branches: None,
            branch_commits: None,
            branch_commits_wanted: None,
            pushes_to_current: false,
            updates_refs: false,
            popup_arrived: false,
            asked_for_popup: false,
            held_mark: None,
            copied: Copied::default(),
            pull_requests: PullRequests::default(),
            marked_base: None,
            asked_messages: Asked::default(),
            asked_files: Asked::default(),
            drag: None,
            stash: Listed::default(),
            commits_tab: CommitsTab::Commits,
            reflog: Listed::default(),
            tags: Listed::default(),
            reviews: Reviews::default(),
            unsent: None,
            unaddressed: None,
            sending_reviews: Vec::new(),
            stop: None,
            rebased_branch: None,
            bisect: None,
            bisect_looked_at: None,
            aborted_merge: None,
            conflicts: Conflicts::None,
            patch: None,
            comparison: None,
            asked_comparison: None,
            filtering: None,
            files_tab: FilesTab::Files,
            worktrees: Listed::default(),
            submodules: Listed::default(),
            parent_repos: Vec::new(),
            syncing: Vec::new(),
            focused: Panel::Files,
            focus: Focus::SidePanel,
            carry_on: None,
            renderer: RendererChoice::default(),
            background,
            main: DiffPane::new(PaneId::Main),
            secondary: DiffPane::new(PaneId::Secondary),
            line_counts: CountedLines::default(),
            side_left: 0,
            hovered: None,
            sides: Sides::default(),
            notice: None,
            statuses: Statuses::default(),
            unfinished: Unfinished::default(),
            popups: Popups::default(),
            prompt: None,
            awaited_match: None,
            search_history: HashMap::new(),
            shell_commands: Vec::new(),
            commit_once_staged: None,
            planned: None,
            preserved_message: (String::new(), String::new()),
            quit: None,
            width: 0,
            height: 0,
        }
    }

    /// Focuses `tab`, in a repository just opened.
    pub fn open_on(&mut self, tab: OpenOn) {
        self.focused = match tab {
            OpenOn::Worktrees => {
                self.files_tab = FilesTab::Worktrees;
                Panel::Files
            }
            OpenOn::LocalBranches => {
                self.branches_tab = BranchesTab::Local;
                Panel::Branches
            }
        };
    }

    /// What to do as the app starts: read the repository, and probe the renderers.
    pub fn start(&self) -> Vec<Effect> {
        let mut effects = vec![Effect::Core(Command::Refresh)];
        effects.extend(
            (0..self.config.git.diff_renderers.len())
                .map(|value| Effect::Core(Command::ProbeRenderer(value))),
        );
        effects
    }

    /// Handles `message`, giving the effects to run, each labelled in the command log with the
    /// action it is for, as lazygit's `LogAction` labels the commands that follow.
    pub fn update(&mut self, message: Message) -> Vec<Effect> {
        let focused_pane = self.focused_pane();
        let side_view = (self.focused, self.view(self.focused));
        let panel_heights = self.panel_heights();
        let typed = matches!(
            message,
            Message::Key(_) | Message::KeyRepeat(_) | Message::Mouse { .. }
        );
        if matches!(
            message,
            Message::Key(_)
                | Message::KeyRepeat(_)
                | Message::Mouse {
                    kind: Mouse::Click | Mouse::Drag,
                    ..
                }
        ) {
            self.hovered = None;
        }
        if typed && !matches!(message, Message::KeyRepeat(_)) {
            self.held_mark = None;
        }
        let answering = self.popups.question().filter(|_| typed);
        let mut effects = self.handle(message);
        self.keep_selections_in_view(panel_heights);
        if typed {
            self.asked_for_popup = effects.iter().any(Effect::answers_with_popup);
        }
        // A menu that closes on its own takes the prompt filtering it along.
        self.prompt.take_if(|prompt| {
            prompt.searched == Searched::Menu
                && !matches!(self.popups.shown(), Some(Popup::Menu(_)))
        });
        let unexpected = std::mem::take(&mut self.popup_arrived) && !typed && !self.is_expected();
        let free = self.popups.shown().is_none();
        effects.extend(self.open_waiting());
        if effects.iter().any(|effect| {
            matches!(effect, Effect::Core(Command::Change(change))
                if !matches!(change, Change::Sync(_)))
        }) {
            self.changed_since_syncs();
        }
        self.answer_questions(&mut effects, answering);
        if unexpected || (free && self.popups.shown().is_some()) {
            effects.push(Effect::GiveTimeToRead(self.popups.give_time_to_read()));
        }
        if self.popups.shown().is_none() {
            self.popups.read_all();
            self.planned = None;
        }
        // Out of the normal screen mode, the windows move as focus does, and a diff is laid out
        // to its pane's width: one on screen renders again once that has changed.
        let shown = PaneId::ALL
            .into_iter()
            .any(|pane| self.pane_area(pane).is_some());
        if shown && self.areas().main.width != self.diff_width {
            effects.extend(self.show_selected_diff());
        }
        // As lazygit, a view left for another goes back to the start of its lines.
        if self.focused_pane() != focused_pane {
            self.main.left = 0;
            self.secondary.left = 0;
            if let Some(merge) = self.conflicts.shown_mut() {
                merge.left = 0;
            }
            // Stacked, the focused pane is the taller one.
            effects.extend(self.read_to_pane_heights());
        }
        if (self.focused, self.view(self.focused)) != side_view {
            self.side_left = 0;
        }
        // As lazygit, a diff's search ends once it loses focus.
        for id in PaneId::ALL {
            if self.focused_pane() != Some(id) {
                self.pane_mut(id).search = None;
            }
        }
        if self.pictures.cell.is_some() {
            effects.extend(self.load_pictures());
        }
        effects
    }

    /// Keeps the selection of each panel whose height was another of `heights` in view, unless
    /// the wheel had taken it away.
    fn keep_selections_in_view(&mut self, heights: [usize; 5]) {
        let changed = (Panel::ALL.into_iter().zip(heights)).zip(self.panel_heights());
        for ((panel, before), height) in changed {
            if height == before || height == 0 {
                continue;
            }
            let len = self.list_len(panel);
            if let Some(list) = self.list_mut(panel) {
                let shown = list.offset..list.offset + before;
                if before == 0 || shown.contains(&list.selected) {
                    list.scroll_as_little(len, height);
                } else {
                    list.clamp(len, height);
                }
            }
        }
    }

    fn handle(&mut self, message: Message) -> Vec<Effect> {
        match message {
            Message::Core(Event::Asked { question, event }) => {
                self.popups.ask(question);
                return self.handle(Message::Core(*event));
            }
            Message::Key(key) | Message::KeyRepeat(key) => return self.key(&key),
            Message::Resize { width, height } => {
                self.width = width;
                self.height = height;
                return self.show_selected_diff();
            }
            Message::Refresh => return vec![Effect::Core(Command::Refresh)],
            Message::Core(Event::ConflictsResolved(stop)) => self.offer_to_continue(stop),
            Message::Core(Event::LeftStashed(message)) => self.alert(format!(
                "Moving the patch didn't finish, so your uncommitted changes weren't put back. They \
                 are in the stash, as '{message}'."
            )),
            Message::Mouse { kind, column, row } => {
                self.notice = None;
                return self.mouse(kind, Position::new(column, row));
            }
            Message::Core(Event::Refreshed(Ok(snapshot))) => return self.refreshed(*snapshot),
            Message::Core(Event::Refreshed(Err(error))) => {
                self.notice = Some(error);
                self.carry_on = None;
            }
            Message::Core(Event::Staged(result)) => return self.staged(result),
            Message::Core(Event::ConflictResolved(result)) => {
                return self.staged(result.map(|()| Vec::new()));
            }
            Message::Core(Event::FileWritten(result)) => {
                if let Err(error) = result {
                    self.notice = Some(error);
                }
            }
            Message::Rendered {
                pane,
                request,
                update,
            } => return self.rendered(pane, &request, update),
            Message::RenderSlow { pane, request } => self.pane_mut(pane).render_slow(&request),
            Message::OrderReady(pane) => {
                let page = self.page(pane);
                let initial = self.initial_selection(pane);
                return self.pane_mut(pane).order_ready(initial, page);
            }
            Message::Core(Event::RendererProbed { renderer, speaks }) => {
                return self.renderer_probed(renderer, speaks);
            }
            Message::Core(Event::ConsumersFound { request, report }) => {
                self.consumers_found(request, report)
            }
            Message::Core(Event::Agent(AgentEvent::CommentWritten(Ok(comment)))) => {
                return vec![self.find_agents(comment)];
            }
            Message::Core(Event::Agent(AgentEvent::CommentWritten(Err(error)))) => {
                self.comment_not_written(error)
            }
            Message::Core(Event::Agent(AgentEvent::AgentsFound(found))) => self.agents_found(found),
            Message::Core(Event::Agent(AgentEvent::CommentSent {
                comment,
                to,
                result,
            })) => return self.comment_sent(comment, &to, result),
            Message::Notice(notice) => self.notice = Some(notice),
            Message::RecentRepositoriesFound(Ok(found)) => {
                self.open_recent_repositories_menu(found);
            }
            Message::RecentRepositoriesFound(Err(error)) => self.notice = Some(error),
            Message::EditorFound(command) => return vec![Effect::GiveTerminal(TerminalUser::Editor(command))],
            Message::Core(Event::CommandLogged(logged)) => self.command_log.log(logged),
            Message::Core(Event::HookStarted) => self.command_log.hook_started(),
            Message::Core(Event::HookFinished { failed }) => {
                let is_focused = self.focus == Focus::CommandLog;
                self.command_log.hook_finished(failed, is_focused);
            }
            Message::RecheckReviews => return self.recheck_reviews(),
            Message::Core(Event::FetchedInBackground) => return self.recheck_reviews_listed(),
            Message::PopupRead(popup) => self.popups.read(popup),
            Message::Core(Event::Started(action)) => self.command_log.action(action),
            Message::Core(Event::QueueChanged(unfinished)) => self.queue_changed(unfinished),
            Message::Core(Event::Cancelled(cancelled)) => self.cancelled(&cancelled),
            Message::Core(Event::PullRequestsFound(Ok(pull_requests))) => {
                self.pull_requests = pull_requests;
                return self.show_pull_request_header();
            }
            Message::Core(Event::PullRequestsFound(Err(error))) => {
                self.command_log.log(Logged::Command(format!(
                    "Error fetching pull requests: {error}"
                )));
            }
            Message::Core(Event::BaseRemoteNeeded(remotes)) => {
                self.ask_for_base_remote(remotes);
            }
            Message::Core(Event::Review(ReviewEvent::BaseRemotesFound(found))) => {
                self.base_remotes_found(found);
            }
            Message::Core(Event::Review(ReviewEvent::ReviewsCached(cached))) => {
                return self.reviews_cached(cached);
            }
            Message::Core(Event::Review(ReviewEvent::ReviewsLoaded(result))) => {
                return self.reviews_loaded(result);
            }
            Message::Core(Event::Review(ReviewEvent::ReviewThreadsLoaded { id, threads })) => {
                return self.review_threads_loaded(&id, threads);
            }
            Message::Core(Event::Review(ReviewEvent::CommentDeleted { result, .. })) => {
                return self.comment_deleted(result);
            }
            Message::Core(Event::Review(ReviewEvent::Reviewed { request, result })) => {
                return self.reviewed(&request, result);
            }
            Message::Core(Event::Review(ReviewEvent::ReviewCommitsFetched {
                commits,
                fetched,
            })) => {
                return self.review_commits_fetched(&commits, &fetched);
            }
            Message::Core(Event::Review(ReviewEvent::ReviewConflictsLoaded { tips, files })) => {
                return self.review_conflicts_loaded(&tips, files);
            }
            Message::Core(Event::Review(ReviewEvent::MergesLoaded {
                pull_request,
                merges,
            })) => return self.merges_loaded(*pull_request, merges),
            Message::Core(Event::Review(ReviewEvent::StackLinkLoaded { pull_request, link })) => {
                self.stack_link_loaded(*pull_request, link);
            }
            Message::Core(Event::Review(ReviewEvent::ReviewFilesLoaded { range, files })) => {
                return self.review_files_loaded(range, files);
            }
            Message::Core(Event::Review(ReviewEvent::ReviewStartFound {
                id,
                commits,
                since,
                start,
            })) => return self.review_start_found(&id, &commits, &since, start),
            Message::Core(Event::FilesOrdered { from, to, paths }) => {
                return self.files_ordered((from, to), paths);
            }
            Message::Core(Event::Review(ReviewEvent::ViewedFilesLoaded { id, viewed })) => {
                return self.viewed_files_loaded(&id, viewed);
            }
            Message::Core(Event::Review(ReviewEvent::ImageLoaded { url, image })) => {
                self.pictures.loaded(url, image)
            }
            Message::PictureFitted { fit, image } => self.pictures.fitted(fit, image),
            Message::Core(Event::Review(ReviewEvent::MarkedViewed { id, marks, result })) => {
                return self.marked_viewed(&id, marks, result);
            }
            Message::Core(Event::BaseRemoteSet(result)) => {
                if let Err(error) = result {
                    self.alert(error);
                }
                return self.reload_reviews_shown();
            }
            Message::Copied { what, result } => match result {
                Ok(()) => {
                    let toast = format!("{what} copied to clipboard");
                    return vec![self.toast(toast, status::Kind::Toast)];
                }
                Err(error) => self.notice = Some(error),
            },
            Message::ClipboardRead(result) => self.clipboard_read(result),
            Message::StatusExpired(id) => self.statuses.expire(id),
            Message::Autoscroll(generation) => {
                return match self.drag {
                    Some(Drag::Commits(_)) => self.autoscroll_drag(generation),
                    Some(Drag::Pane(_)) => self.autoscroll_pane(generation),
                    None => vec![],
                };
            }
            Message::Paste(_) if !self.popups.is_read() => {}
            Message::Paste(text) => return self.paste(&text),
            Message::Core(Event::StagedAll(result)) => return self.staged_all(result),
            Message::Core(Event::UnstagedFound { stop, .. })
                if self.stop.as_ref() != Some(&stop) || self.has_conflicts() => {}
            Message::Core(Event::UnstagedFound { stop, result }) => {
                return self.unstaged_found(stop, result);
            }
            Message::Core(Event::CredentialRequested(credential)) => {
                return self.credential_requested(credential);
            }
            Message::Core(Event::Synced { op, result }) => return self.synced(op, result),
            Message::Core(Event::SubmoduleDone { op, result }) => {
                self.submodule_changed(op, result);
            }
            Message::Core(Event::RemoteDone { op, result }) => return self.remote_done(op, result),
            Message::Core(Event::WorktreeAdded { path, result }) => {
                return self.worktree_added(path, result);
            }
            Message::Core(Event::Undone { direction, result }) => {
                self.statuses.stop(undo_status(direction.is_redo()));
                if let Err(error) = result {
                    self.alert(error);
                }
            }
            Message::Core(Event::Discarded { op, result }) => return self.discarded(op, result),
            Message::Core(Event::TagDone { op, result }) => {
                self.stop_status(tag_status(&op));
                if let Err(error) = result {
                    self.alert(error);
                }
            }
            Message::Core(Event::FilteredCommitsLoaded {
                filter,
                limit,
                result,
            }) => return self.filtered_commits_loaded(&filter, limit, result),
            Message::Core(Event::BranchCommitsLoaded {
                of,
                limit,
                reload,
                result,
            }) => return self.branch_commits_loaded(of, limit, reload, result),
            Message::Core(Event::MergePlanned { branch, .. })
                if !self.may_open_planned(Effect::Core(Command::PlanMerge(branch.clone()))) => {}
            Message::Core(Event::RebasePlanned { branch, name, .. })
                if !self.may_open_planned(Effect::Core(Command::PlanRebase {
                    branch: branch.clone(),
                    name: name.clone(),
                })) => {}
            Message::Core(Event::BaseBranchFound { branch, .. })
                if !self
                    .may_open_planned(Effect::Core(Command::FindBaseBranch(branch.clone()))) => {}
            Message::Core(Event::MoveCommitsPlanned { branch, .. })
                if !self
                    .may_open_planned(Effect::Core(Command::PlanMoveCommits(branch.clone()))) => {}
            Message::Core(Event::MoveCommitsPlanned {
                branch,
                base_branch,
            }) => match base_branch {
                Ok(base_branch) => self.open_move_commits_menu(&branch, base_branch),
                Err(error) => self.alert(error),
            },
            Message::Core(Event::MergePlanned { branch, plan }) => match plan {
                Ok(plan) => self.open_merge_menu(&branch, plan),
                Err(error) => self.alert(error),
            },
            Message::Core(Event::RebasePlanned {
                branch,
                name,
                base_branch,
            }) => match base_branch {
                Ok(base_branch) => self.open_rebase_menu(&branch, &name, base_branch),
                Err(error) => self.alert(error),
            },
            Message::Core(Event::BaseBranchFound { branch, result }) => match result {
                Ok(base_branch) => self.open_upstream_options(&branch, base_branch),
                Err(error) => self.alert(error),
            },
            Message::Core(Event::StashDone { op, result }) => return self.stash_done(op, result),
            Message::Core(Event::BranchDone { op, result }) => return self.branch_done(op, result),
            Message::Core(Event::CommitFilesLoaded { id, hash, result }) => {
                return self.commit_files_loaded(id, hash, result);
            }
            Message::Core(Event::CommitNamed { name, result }) => {
                return self.commit_named(&name, result);
            }
            Message::Core(Event::LinesCounted { diff, result }) => match result {
                Ok(counts) => self.line_counts.counted(&diff, counts),
                Err(error) => self.notice = Some(error),
            },
            Message::Core(Event::Bisected { op, result }) => return self.bisected(&op, result),
            Message::Core(Event::Rebased { op, result }) => return self.rebased(op, result),
            Message::Core(Event::MarkedBaseChecked { hash, in_branch }) => match in_branch {
                Ok(true) => {}
                Ok(false) => {
                    self.marked_base.take_if(|marked| *marked == hash);
                }
                Err(error) => self.notice = Some(error),
            },
            Message::Core(Event::ConflictsLoaded { path, result }) => {
                return self.conflicts_loaded(path, result);
            }
            Message::Core(Event::CommitMessageLoaded { id, hash, result }) => {
                self.commit_message_loaded(id, hash, result);
            }
            // The event loop answers these itself, as messages of its own.
            Message::Core(
                Event::TerminalRequested(_)
                | Event::TextRead { .. }
                | Event::Rendered { .. }
                | Event::RenderNotice(_)
                | Event::OrderReady { .. },
            ) => {}
            Message::Core(Event::UncommittedFilesOrdered(paths)) => {
                return self.uncommitted_files_ordered(paths);
            }
            // It shows a branch's log rather than its changes, and its commit files no line counts,
            // so it never asks for either.
            Message::Core(Event::CommitLineCountsLoaded { .. } | Event::BranchCompared { .. }) => {}
            Message::Core(Event::FixupBaseFound(found)) => return self.fixup_base_found(found),
            Message::Core(Event::Committed { op, result }) => self.committed(&op, result),
        }
        vec![]
    }

    fn key(&mut self, key: &Key) -> Vec<Effect> {
        self.notice = None;
        self.awaited_match = None;
        if self.prompt.is_some() {
            return self.prompt_key(key);
        }
        if self.popups.shown().is_some() {
            return self.popup_key(key);
        }
        // As the fork's `handleCommitDragCancel`: nothing happens on release then.
        if matches!(self.drag, Some(Drag::Commits(_)))
            && self.config.keybinding.universal.return_.contains(key)
        {
            self.drag = None;
            return vec![];
        }
        if let Some(effects) = self.search_key(key) {
            return effects;
        }
        if let Some(action) = self.action(key) {
            return self.act(action);
        }
        vec![]
    }

    fn refreshed(&mut self, snapshot: Snapshot) -> Vec<Effect> {
        self.conflicts_refreshed(&snapshot);
        self.say_what_stayed_stashed(&snapshot);
        self.head = Some(snapshot.head);
        let [files_height, branches_height, commits_height, stash_height] =
            [Panel::Files, Panel::Branches, Panel::Commits, Panel::Stash]
                .map(|panel| self.panel_height(panel));
        let log_may_have_changed = !(self.all_commits().listed.items)
            .starts_with(&snapshot.commits.commits)
            || self.branches.items != snapshot.branches
            || self.remotes.items != snapshot.remotes
            || self.tags.items != snapshot.tags
            || self.bisect != snapshot.bisect;
        let commits = self.all_commits_mut();
        if !commits.has_more_than(snapshot.commit_limit) {
            commits.set(snapshot.commits, snapshot.commit_limit, commits_height);
        }
        self.branches.set(snapshot.branches, branches_height);
        self.remotes.set(snapshot.remotes, branches_height);
        self.pushes_to_current = snapshot.pushes_to_current;
        self.updates_refs = snapshot.updates_refs;
        self.stop = snapshot.stop;
        self.rebased_branch = snapshot.rebased_branch;
        self.aborted_merge = snapshot.aborted_merge;
        let stash = snapshot.stash.into_iter().map(StashEntry).collect();
        self.stash.set(stash, stash_height);
        self.reflog.set(snapshot.reflog, commits_height);
        self.tags.set(snapshot.tags, branches_height);
        self.worktrees.set(snapshot.worktrees, files_height);
        self.submodules.set(snapshot.submodules, files_height);
        let commits = &self.all_commits().listed.items;
        self.all_commits_mut().stack_branch_heads =
            self.stack_branch_heads_in(commits, self.current_branch());
        if let Some(open) = &mut self.remote_branches {
            let mut remotes = self.remotes.items.iter();
            match remotes.find(|remote| remote.name == open.remote) {
                Some(remote) => open.branches.set(remote.branches.clone(), branches_height),
                None => self.remote_branches = None,
            }
        }
        // A refresh leaves the view where it is, even when the wheel has taken it away
        // from the selection.
        let ordering = rebuild_tree(&mut self.files, &mut self.files_list, |files| {
            files.refresh(snapshot.files)
        });
        self.bisect_refreshed(snapshot.bisect);
        self.main.refreshed();
        self.secondary.refreshed();
        let mut effects = self.show_selected_diff();
        // This refresh shows what staging did: the renders it starts are the ones the
        // selection carries on in.
        let swaps = [&self.main, &self.secondary].map(DiffPane::swaps_before_latest);
        if let Some(carry_on) = &mut self.carry_on {
            carry_on.swaps.get_or_insert(swaps);
        }
        // A diff that staging left as it was isn't rendered again.
        effects.extend(self.carry_on_after_staging(self.current_pane()));
        effects.extend(ordering.map(Effect::Core));
        let height = self.panel_height(Panel::Files);
        self.files_list.clamp(self.files.tree.row_count(), height);
        let compared = self.comparison.as_ref().filter(|it| it.can_move());
        effects.extend(compared.map(Comparison::find_commit));
        effects.extend(self.follow_amended_commit());
        effects.extend(self.follow_marked_base());
        if self.filtering.is_none() {
            effects.extend(self.go_to_awaited_match(View::Commits));
        }
        if self.must_read_commits_again(log_may_have_changed) {
            effects.extend(self.refresh_filtered());
            // As lazygit refreshes its sub-commits.
            effects.extend(self.branch_commits.as_ref().map(BranchCommits::reload));
        }
        effects
    }

    pub fn look(&self) -> Look<'_> {
        Look {
            theme: &self.theme,
            tab_width: self.config.gui.tab_width,
            pictures: &self.pictures,
            picture_rows: self.picture_rows(),
        }
    }

    /// As many as the main pane shows, so that an image can be seen whole.
    fn picture_rows(&self) -> usize {
        layout::inner(self.areas().main).height.into()
    }

    /// The images of the diffs and text on screen.
    pub fn shown_images(&self) -> Vec<&Image> {
        let (_, in_view) = view::pictures_shown(self);
        PaneId::ALL
            .into_iter()
            .filter_map(|pane| self.pane(pane).shown.as_ref())
            .flat_map(|shown| &shown.images)
            .chain(in_view.iter().filter_map(|fit| self.pictures.image(fit)))
            .collect()
    }

    /// Loads the images in the text on screen, and fits those in view.
    fn load_pictures(&mut self) -> Vec<Effect> {
        let Some(repo) = self.reviews.list.selected().map(|it| it.repo.clone()) else {
            return vec![];
        };
        let (described, in_view) = view::pictures_shown(self);
        let in_view: Vec<_> = in_view.into_iter().map(Rc::unwrap_or_clone).collect();
        let fitting = self.pictures.start_fitting(&in_view);
        let loading = self.pictures.start_loading(described);
        let load = |url| {
            Effect::Core(Command::Review(ReviewCommand::LoadImage {
                repo: repo.clone(),
                url,
            }))
        };
        let fit = fitting.into_iter().map(Effect::FitPicture);
        loading.into_iter().map(load).chain(fit).collect()
    }

    fn act(&mut self, action: Action) -> Vec<Effect> {
        if self.needs_every_commit(action) {
            return vec![];
        }
        if let Some(refused) = self.refusal(action) {
            return self.refuse(refused);
        }
        let resolves = matches!(
            action,
            Action::ToggleStaged | Action::ToggleDirectory | Action::MergeOptions
        );
        if resolves && self.open_unmarked_menu() {
            return vec![];
        }
        if self.focus == Focus::CommandLog {
            let height = usize::from(self.command_log_height());
            if let Some(scroll) = action.scroll(height) {
                self.command_log.scroll(scroll, height);
                return vec![];
            }
        }
        match action {
            Action::Quit => return self.leave(Leaving::Quit(EndIn::OpenRepository)),
            Action::QuitInStartingDirectory => {
                return self.leave(Leaving::Quit(EndIn::StartingDirectory));
            }
            Action::CompareOptions => self.open_compare_menu(),
            Action::FilterLogOptions => self.open_filter_menu(),
            Action::RecentRepositories => return vec![Effect::FindRecentRepositories],
            Action::ShellCommand => self.ask("Shell command:", "", Prompted::ShellCommand),
            Action::EditConfig => {
                self.notice =
                    Some("What you change in config.yml applies once you restart poorgit".into());
                return vec![Effect::EditConfig];
            }
            Action::OpenDiffTool => return self.open_diff_tool(),
            Action::ShowAllBranchesLog { backward } => return self.show_all_branches_log(backward),
            Action::Suspend => {
                return vec![Effect::GiveTerminal(TerminalUser::StartingShell)];
            }
            Action::PrevItem | Action::NextItem | Action::Select(Move::Top | Move::Bottom)
                if self.main_focused() && self.review_page() == Some(reviews::Tab::Comments) =>
            {
                self.step_through_review(action)
            }
            Action::PrevItem | Action::NextItem | Action::Select(_)
                if self.main_focused() && self.review_page().is_some() =>
            {
                return self.scroll_review_page(action);
            }
            Action::PrevItem | Action::NextItem if self.main_focused() => {
                return self.step_in_pane(action == Action::NextItem);
            }
            Action::Select(to) if !self.main_focused() => return self.select_in_panel(to),
            Action::Select(to) => return self.select_in_pane(to),
            Action::Stage => return self.stage(),
            Action::ToggleStaged => return self.toggle_staged(&self.selected_nodes()),
            Action::ToggleStagedAll => return self.toggle_staged(&[self.files.tree.root()]),
            Action::StageEntity => return self.stage_by_entity(false),
            Action::StageChangeUnit => return self.stage_by_entity(true),
            Action::DiscardLines => return self.discard_lines(),
            Action::ShowConsumers => return self.show_consumers(),
            Action::ReadComments => return self.read_threads(),
            Action::Comment => return self.comment(),
            Action::GoToComment => return self.go_to_selected_item(),
            Action::DeleteComment => self.delete_selected_comment(),
            Action::SubmitReview => self.open_submit_review_menu(),
            Action::MergePullRequest => return self.load_merges(),
            Action::StackPullRequest => return self.load_stack_link(),
            Action::SelectBaseRepository => return self.find_base_remotes(),
            Action::PrevItem | Action::NextItem => {
                return self.step_in_panel(action == Action::NextItem);
            }
            Action::PrevBlock | Action::NextBlock => {
                let forward = action == Action::NextBlock;
                return self.focus_side_panel(cycle(&Panel::ALL, self.focused, forward));
            }
            // As lazygit, only from the panel itself: from the main view, it goes back to it.
            Action::JumpToBlock(panel)
                if panel == self.focused
                    && !self.main_focused()
                    && self.config.gui.switch_tabs_with_panel_jump_keys
                    && self.view(panel).switches_tabs() =>
            {
                return self.act(Action::NextTab);
            }
            Action::JumpToBlock(panel) => return self.focus_side_panel(panel),
            Action::FocusMainView => return self.focus_pane(self.main_view_pane()),
            Action::Review => return self.open_review_files(),
            Action::ToggleViewed => return self.toggle_viewed(),
            Action::ToggleFileViewed => return self.toggle_file_viewed(),
            Action::NextUnviewed => return self.select_next_unviewed(),
            Action::ChangesSince => return self.offer_changes_since(),
            Action::TogglePanel => self.switch_pane(),
            // As lazygit, escape ends a range before it leaves.
            Action::Return | Action::CloseBranchCommits | Action::CloseFiles
                if !self.main_focused()
                    && self
                        .list(self.focused)
                        .is_some_and(|list| list.range.is_some()) =>
            {
                if let Some(list) = self.list_mut(self.focused) {
                    list.range = None;
                }
                return self.show_selected_diff();
            }
            // Then a filter.
            Action::Return
            | Action::CloseBranchCommits
            | Action::CloseFiles
            | Action::CloseRemote
                if let Some(searched) = self.searched()
                    && self.filter(searched).is_some() =>
            {
                return self.set_filter(searched, "", false);
            }
            Action::StartSearch => return self.start_search(),
            Action::Merge(key) => return self.merge_act(key),
            Action::KeybindingsMenu => self.open_keybindings_menu(),
            Action::Return if !self.main_focused() && self.mode().is_some() => {
                return self.reset_mode();
            }
            Action::Return if !self.main_focused() => return self.return_to_parent(),
            Action::Return if self.review_page().is_some() => return self.leave_main(),
            Action::Return => return self.leave_selection(),
            Action::CycleDiffRenderers => return self.cycle_renderers(1),
            Action::ChangeContext(by) => return self.change_context(by),
            Action::ChangeRenameThreshold(by) => return self.change_rename_threshold(by),
            Action::ToggleWhitespace => return self.toggle_whitespace(),
            Action::ToggleGenerated => return self.toggle_generated(),
            Action::NextScreenMode | Action::PrevScreenMode => {
                return self.change_screen_mode(action == Action::NextScreenMode);
            }
            Action::CycleDiffRenderersReverse => {
                let renderers = self.config.git.diff_renderers.len();
                return self.cycle_renderers(renderers.saturating_sub(1));
            }
            Action::ScrollUpMain | Action::ScrollDownMain => {
                return self.scroll_main(action == Action::ScrollDownMain);
            }
            Action::ScrollLeft => self.scroll_sideways(usize::saturating_sub),
            Action::ScrollRight => self.scroll_sideways(usize::saturating_add),
            // As lazygit, a conflicted file opens its merge conflicts view, another its diff to
            // stage its lines, and a commit's file its diff to build a patch from. A pull
            // request's opens its diff to comment on.
            Action::ToggleDirectory if self.shown_merge().is_some() => {
                return self.focus_pane(PaneId::Main);
            }
            Action::ToggleDirectory if self.focused_node().is_some_and(Node::is_file) => {
                return self.focus_pane(self.main_view_pane());
            }
            Action::TogglePatchFile | Action::TogglePatchAll => {
                return self.toggle_patch_files(action == Action::TogglePatchAll);
            }
            Action::CheckoutCommitFile => return self.checkout_commit_file(),
            Action::DiscardCommitFiles => self.confirm_discarding_commit_files(),
            Action::EditFiles => return self.edit_files(),
            Action::OpenFile => return self.open_file(),
            Action::EditLine => return self.edit_line(),
            Action::PatchOptions => return self.open_patch_options(),
            Action::ToggleDirectory => self.toggle_directory(),
            Action::CollapseAll => return self.change_tree(FileTree::collapse_all),
            Action::ExpandAll => return self.change_tree(FileTree::expand_all),
            Action::ToggleTreeView => return self.change_layout(),
            Action::Refresh => return self.refresh_asked_for(),
            Action::CommitChanges => return self.commit(Commit::Message { skip_hooks: false }),
            Action::CommitWithoutHooks => return self.commit(Commit::Message { skip_hooks: true }),
            Action::CommitInEditor => return self.commit(Commit::InEditor),
            Action::FindFixupBase => return vec![Effect::Core(Command::FindFixupBase)],
            Action::AmendLastCommit => return self.amend_last_commit(),
            Action::OpenCommitFiles => return self.open_commit_files(),
            Action::CloseFiles => return self.close_files(),
            Action::CheckoutBranch => return self.checkout_selected(),
            Action::CheckoutByName => {
                self.ask("Branch name:", "", Prompted::CheckoutByName);
            }
            Action::CheckoutPrevious => return self.checkout(CheckoutOp::CheckoutPrevious),
            Action::ForceCheckout => return self.force_checkout_selected(),
            Action::CheckoutCommit => self.offer_commit_checkout(),
            Action::MoveCommitsToNewBranch => return self.move_commits_to_new_branch(),
            Action::NewBranch => self.ask_for_new_branch(),
            Action::RenameBranch => self.ask_to_rename_branch(),
            Action::DeleteBranch => self.offer_branch_deletion(),
            Action::NextTab | Action::PrevTab => return self.switch_tab(action == Action::NextTab),
            Action::SwitchWorktree => return self.switch_worktree(),
            Action::NewWorktree => {
                self.ask("New worktree for branch", "", Prompted::NewWorktreeBranch);
            }
            Action::RemoveWorktree => return self.remove_worktree(),
            Action::EnterSubmodule => return self.enter_submodule(),
            Action::NewSubmodule => self.ask("New submodule URL:", "", Prompted::NewSubmoduleUrl),
            Action::UpdateSubmodule => return self.change_submodule(SubmoduleOp::Update),
            Action::InitSubmodule => {
                return self.change_submodule(|name| SubmoduleOp::Init(Some(name)));
            }
            Action::EditSubmoduleUrl => self.edit_submodule_url(),
            Action::RemoveSubmodule => return self.remove_submodule(),
            Action::BulkSubmoduleOptions => self.open_bulk_submodule_menu(),
            Action::TagCommit => {
                if let Some(commit) = self.commits.listed.selected() {
                    self.open_tag_popup(Some(commit.hash.clone()));
                }
            }
            Action::NewTag => self.open_tag_popup(None),
            Action::SquashDown
            | Action::Fixup
            | Action::EditCommit
            | Action::DropCommit
            | Action::PickCommit => return self.rebase_commit(action),
            Action::Reword | Action::RewordInEditor => {
                return self.reword(action == Action::RewordInEditor);
            }
            Action::MoveCommitDown | Action::MoveCommitUp => {
                return self.move_commit(action == Action::MoveCommitDown);
            }
            Action::SetFixupMessage => return self.set_fixup_message(),
            Action::CreateFixupCommit => self.open_fixup_menu(),
            Action::SquashAbove => return self.squash_above(),
            Action::MergeOptions => {
                if let Some(file) = self.selected_conflict() {
                    self.open_merge_options(file.path.to_string());
                }
            }
            Action::AmendTo => return self.amend_to(),
            Action::QuickStartRebase => return self.quick_start_rebase(),
            Action::QueueMenu => return self.open_queue_menu(),
            Action::CommandLogMenu => self.open_command_log_menu(),
            Action::LeaveCommandLog => self.leave_command_log(),
            Action::RebaseOptions => return self.open_rebase_options(),
            Action::Undo | Action::Redo => return self.confirm_undo(action == Action::Redo),
            Action::NewRemote => {
                self.ask("New remote name:", "", Prompted::NewRemoteName);
            }
            Action::EditRemote => self.ask_to_edit_remote(),
            Action::RemoveRemote => self.confirm_removing_remote(),
            Action::FetchRemote => {
                if let Some(remote) = self.remotes.selected() {
                    return self.sync(SyncOp::FetchRemote(remote.name.clone()));
                }
            }
            Action::DeleteRemoteBranches => self.delete_selected_remote_branches(),
            Action::DeleteTag => self.confirm_deleting_tag(),
            Action::PushTag => self.ask_where_to_push_tag(),
            Action::OpenRemote => {
                if let Some(remote) = self.remotes.selected() {
                    self.remote_branches = Some(RemoteBranches::of(remote));
                    return self.show_selected_diff();
                }
            }
            Action::CloseRemote => {
                self.remote_branches = None;
                return self.show_selected_diff();
            }
            Action::OpenBranchCommits => return self.open_branch_commits(),
            Action::CloseBranchCommits => {
                self.branch_commits = None;
                return self.show_selected_diff();
            }
            Action::Stash(kind)
                if !self
                    .nested()
                    .has_changes_to_stash(kind, self.files.tree.files()) =>
            {
                return self.refuse(match kind {
                    StashKind::Staged => "You have no tracked/staged files to stash",
                    _ => "You have no files to stash",
                });
            }
            Action::Stash(kind) => {
                self.ask("Stash changes", "", Prompted::Stash(kind));
            }
            Action::StashOptions => self.open_stash_options(),
            Action::IgnoreOptions => self.open_ignore_options(),
            Action::StatusFilterOptions => self.open_status_filter_options(),
            Action::StashApply | Action::StashPop | Action::StashDrop | Action::StashRename => {
                return self.act_on_stash(action);
            }
            Action::Fetch => return self.sync(SyncOp::Fetch),
            Action::FastForward => return self.fast_forward_selected(),
            Action::RebaseOntoBranch => return self.plan_rebase_onto_selected(),
            Action::MergeIntoCurrentBranch => return self.merge_into_current_branch(),
            Action::UpstreamOptions => return self.plan_upstream_options(),
            Action::CreatePullRequest => return self.create_pull_request_of_selected(),
            Action::PullRequestOptions => self.open_pull_request_menu(),
            Action::OpenPullRequest => return self.open_pull_request(),
            Action::OpenPullRequestAtLine => return self.open_pull_request_at_line(),
            Action::CopyPullRequestUrl => return self.copy_pull_request_url(),
            Action::CopySelected => return self.copy_selected(),
            Action::CopyCommitMenu => self.open_copy_commit_menu(),
            Action::OpenCommitInBrowser => return self.open_commit_in_browser(),
            Action::LogOptions => self.open_log_menu(),
            Action::BisectOptions => return self.open_bisect_menu(),
            Action::CopyFileMenu => self.open_copy_file_menu(),
            Action::CopyDiffLines => return self.copy_diff_lines(),
            Action::SetAsUpstream => self.confirm_setting_upstream(),
            Action::DiscardChanges => self.discard_changes(),
            Action::ResetOptions => self.open_reset_options(),
            Action::ResetToUpstream => self.reset_to_upstream(),
            Action::ResetToSelected => self.reset_to_selected(),
            Action::AmendAttribute => return self.amend_attribute(),
            Action::MarkRebaseBase => self.mark_rebase_base(),
            Action::CopyCommits => self.copy_commits(),
            Action::PasteCommits => self.paste_commits(),
            Action::ResetCopiedCommits => self.copied = Copied::default(),
            Action::RevertCommits => return self.revert_commits(),
            Action::Pull => return self.pull(),
            Action::Push => return self.push(),
        }
        vec![]
    }

    fn switch_tab(&mut self, forward: bool) -> Vec<Effect> {
        if self.main_focused() {
            let tab = cycle(&reviews::Tab::ALL, self.reviews.tab, forward);
            self.reviews.show_tab(tab);
            return vec![];
        }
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
                if self.capabilities.reviews {
                    tabs.push(BranchesTab::PullRequests);
                }
                self.branches_tab = cycle(&tabs, self.branches_tab, forward);
            }
            _ => return vec![],
        }
        let mut effects = self.show_selected_diff();
        if self.is_reviewing() {
            self.reviews.want_viewed();
            effects.extend(self.load_reviews());
        }
        effects
    }

    /// Reads everything again, what is on GitHub included.
    fn refresh_asked_for(&mut self) -> Vec<Effect> {
        self.filter_again_after_refresh();
        let mut effects = vec![Effect::Core(Command::RefreshAll)];
        effects.extend(self.reload_reviews_shown());
        effects
    }

    /// Says why the action can't be done.
    fn refuse(&mut self, why: impl Into<String>) -> Vec<Effect> {
        self.notice = Some(why.into());
        vec![]
    }

    /// Scrolls the focused view a third of its width sideways, moving its first column with
    /// `scroll`, unless it wraps its lines.
    fn scroll_sideways(&mut self, scroll: impl FnOnce(usize, usize) -> usize) {
        if self.focus == Focus::CommandLog {
            return;
        }
        if !self.main_focused() {
            if self.list(self.focused).is_some() {
                let panel = layout::inner(self.areas().panel(self.focused));
                self.side_left = scroll(self.side_left, usize::from(panel.width) / 3);
            }
            return;
        }
        // It wraps.
        if self.review_page().is_some() {
            return;
        }
        let id = self.current_pane();
        let columns = self
            .diff_area(id)
            .map_or(0, |area| usize::from(area.width) / 3);
        let diffs_files = self.diffs_files();
        if let Some(merge) = self.conflicts.shown_mut().filter(|_| diffs_files) {
            merge.left = scroll(merge.left, columns);
            return;
        }
        let wrap_diffs = self.config.gui.wrap_lines_in_diff_view;
        let pane = self.pane_mut(id);
        if pane
            .shown
            .as_ref()
            .is_some_and(|shown| !shown.diff.request.wraps(wrap_diffs))
        {
            pane.left = scroll(pane.left, columns);
            pane.clamp_left();
        }
    }

    fn focus_side_panel(&mut self, panel: Panel) -> Vec<Effect> {
        self.focus_side_panel_at(panel, |_, _, _| {})
    }

    /// Focuses `panel`, changing the selection of its list, given its length and height, and
    /// shows what it has selected where that differs from what is shown.
    fn focus_side_panel_at(
        &mut self,
        panel: Panel,
        change: impl FnOnce(&mut ListState, usize, usize),
    ) -> Vec<Effect> {
        let (left, diffed_files) = (self.view(self.focused), self.diffs_files());
        let left_main = self.release_main();
        self.leave_command_log();
        self.focused = panel;
        if panel != Panel::Status {
            self.all_branches_log.leave();
        }
        let (len, height) = (self.list_len(panel), self.panel_height(panel));
        let selected = self.list_mut(panel).is_some_and(|list| {
            let before = list.selected_range();
            change(list, len, height);
            list.selected_range() != before
        });
        // The panels that show the files' changes show the same ones.
        let shows_another = left != self.view(panel) && !(diffed_files && self.diffs_files());
        let mut effects = if left_main || selected || shows_another {
            self.show_selected_diff()
        } else {
            vec![]
        };
        if let Some(selected) = self.list(panel).map(|list| list.selected) {
            effects.extend(self.load_all_commits(self.view(panel), selected));
        }
        effects
    }

    /// The diff pane with focus, if one has it.
    pub fn focused_pane(&self) -> Option<PaneId> {
        match self.focus {
            Focus::Pane(pane) => Some(pane),
            Focus::SidePanel | Focus::CommandLog => None,
        }
    }

    pub fn main_focused(&self) -> bool {
        self.focused_pane().is_some()
    }

    /// The rebase, merge or the like under way.
    pub fn operation(&self) -> Option<Operation> {
        self.stop.as_ref().map(|stop| stop.operation)
    }

    /// What `panel` shows.
    pub fn view(&self, panel: Panel) -> View {
        match panel {
            Panel::Status => View::Status,
            Panel::Files => match self.files_tab {
                FilesTab::Files => View::Files,
                FilesTab::Worktrees => View::Worktrees,
                FilesTab::Submodules => View::Submodules,
            },
            Panel::Branches if self.commit_files_in(Panel::Branches) => View::CommitFiles,
            Panel::Branches if self.branch_commits.is_some() => View::BranchCommits,
            Panel::Branches => match (self.branches_tab, &self.remote_branches) {
                (BranchesTab::Local, _) => View::LocalBranches,
                (BranchesTab::Remotes, None) => View::Remotes,
                (BranchesTab::Remotes, Some(_)) => View::RemoteBranches,
                (BranchesTab::Tags, _) => View::Tags,
                (BranchesTab::PullRequests, _) if self.reviews.files().is_some() => {
                    View::ReviewFiles
                }
                (BranchesTab::PullRequests, _) => View::PullRequests,
            },
            Panel::Commits => match self.commits_tab {
                _ if self.commit_files_in(Panel::Commits) => View::CommitFiles,
                CommitsTab::Commits if self.lists_review_commits() => View::ReviewCommits,
                CommitsTab::Commits => View::Commits,
                CommitsTab::Reflog => View::Reflog,
            },
            Panel::Stash if self.commit_files_in(Panel::Stash) => View::CommitFiles,
            Panel::Stash => View::Stash,
        }
    }

    /// `panel`'s title: the commits panel shows a commit's files in place of the commits.
    pub fn panel_title(&self, panel: Panel) -> &'static str {
        match self.view(panel) {
            View::CommitFiles => "Commit files",
            _ => panel.title(),
        }
    }

    /// The list `view` shows, unless it shows a tree.
    fn listed(&self, view: View) -> Option<&dyn List> {
        Some(match view {
            View::Status | View::Files | View::CommitFiles | View::ReviewFiles => return None,
            View::Worktrees => &self.worktrees,
            View::Submodules => &self.submodules,
            View::LocalBranches => &self.branches,
            View::Remotes => &self.remotes,
            View::RemoteBranches => &self.remote_branches.as_ref()?.branches,
            View::BranchCommits => &self.branch_commits.as_ref()?.commits.listed,
            View::Tags => &self.tags,
            View::PullRequests => &self.reviews.list,
            View::Commits => &self.commits.listed,
            View::ReviewCommits => &self.reviews.files()?.commits.listed,
            View::Reflog => &self.reflog,
            View::Stash => &self.stash,
        })
    }

    fn listed_mut(&mut self, view: View) -> Option<&mut dyn List> {
        Some(match view {
            View::Status | View::Files | View::CommitFiles | View::ReviewFiles => return None,
            View::Worktrees => &mut self.worktrees,
            View::Submodules => &mut self.submodules,
            View::LocalBranches => &mut self.branches,
            View::Remotes => &mut self.remotes,
            View::RemoteBranches => &mut self.remote_branches.as_mut()?.branches,
            View::BranchCommits => &mut self.branch_commits.as_mut()?.commits.listed,
            View::Tags => &mut self.tags,
            View::PullRequests => &mut self.reviews.list,
            View::Commits => &mut self.commits.listed,
            View::ReviewCommits => &mut self.reviews.files_mut()?.commits.listed,
            View::Reflog => &mut self.reflog,
            View::Stash => &mut self.stash,
        })
    }

    /// The selection of `panel`'s list, if it has one.
    pub fn list(&self, panel: Panel) -> Option<&ListState> {
        let view = self.view(panel);
        match self.tree(view) {
            Some((_, list)) => Some(list),
            None => self.listed(view).map(List::state),
        }
    }

    /// How many rows `panel`'s list has.
    pub fn list_len(&self, panel: Panel) -> usize {
        let view = self.view(panel);
        match self.tree(view) {
            Some((tree, _)) => tree.row_count(),
            None => self.listed(view).map_or(0, List::len),
        }
    }

    /// The row that going to the bottom of the focused panel's list selects: in commits, the
    /// end of the section the selection is in.
    fn bottom_row(&self) -> usize {
        let view = self.view(self.focused);
        match self.commits_in(view) {
            Some(commits) => commits.section_end(self.local_from(view)),
            None => self.list_len(self.focused).saturating_sub(1),
        }
    }

    /// Keeps `panel`'s selection and view within its list.
    fn clamp_list(&mut self, panel: Panel) {
        let (len, height) = (self.list_len(panel), self.panel_height(panel));
        if let Some(list) = self.list_mut(panel) {
            list.clamp_selection(len);
            list.clamp(len, height);
        }
    }

    fn list_mut(&mut self, panel: Panel) -> Option<&mut ListState> {
        match self.view(panel) {
            view @ (View::Files | View::CommitFiles | View::ReviewFiles) => {
                self.tree_mut(view).map(|(_, list)| list)
            }
            view => self.listed_mut(view).map(List::state_mut),
        }
    }

    /// Shows a toast, and the effect that takes it away again.
    fn toast(&mut self, message: String, kind: status::Kind) -> Effect {
        let (id, after) = self.statuses.toast(message, kind);
        Effect::ExpireStatus { id, after }
    }

    /// How many rows of its list `panel` shows.
    fn panel_height(&self, panel: Panel) -> usize {
        self.panel_height_in(&self.areas(), panel)
    }

    fn panel_heights(&self) -> [usize; 5] {
        let areas = self.areas();
        Panel::ALL.map(|panel| self.panel_height_in(&areas, panel))
    }

    fn panel_height_in(&self, areas: &layout::Areas, panel: Panel) -> usize {
        let rows = usize::from(layout::inner(areas.panel(panel)).height);
        rows.saturating_sub(self.headings_in(self.view(panel)))
    }

    /// The Nerd Font icons to show, as `gui.nerdFontsVersion` has it.
    pub fn icons(&self) -> Option<Icons> {
        self.config.gui.nerd_fonts().map(Icons)
    }

    /// The icons for files, unless `gui.showFileIcons` turns them off.
    pub fn file_icons(&self) -> Option<Icons> {
        self.icons().filter(|_| self.config.gui.show_file_icons)
    }

    /// How many lines the diff in `pane` adds and deletes, once they are counted.
    pub fn shown_line_counts(&self, pane: PaneId) -> Option<LineCounts> {
        self.line_counts.of(self.pane(pane).latest_request()?)
    }

    /// With focus in a diff pane that is left with nothing to act on, moves it to the one pane
    /// that has something, if there is one.
    fn follow_focus_into_a_workable_pane(&mut self) {
        let workable: Vec<PaneId> = PaneId::ALL
            .into_iter()
            .filter(|&pane| self.workable(pane))
            .collect();
        if let [pane] = workable[..]
            && self.main_focused()
        {
            self.focus = Focus::Pane(pane);
        }
    }

    /// The screen above the options bar, which popups are centred over.
    pub fn body_area(&self) -> Rect {
        Rect::new(0, 0, self.width, self.areas().footer.y)
    }

    pub fn areas(&self) -> layout::Areas {
        layout::areas(
            Rect::new(0, 0, self.width, self.height),
            &self.side_panels(),
            self.focus != Focus::SidePanel,
            self.screen_mode,
            &self.config.gui,
            self.side_by_side(),
            self.command_log.window_height(
                self.height,
                self.config.gui.command_log_size,
                self.focus == Focus::CommandLog,
            ),
        )
    }

    /// The side panels, each limited to its rows while one shows what was opened in it, such as a
    /// pull request's files, which has a better use for the room.
    fn side_panels(&self) -> SidePanels {
        let opened = Panel::ALL.map(|panel| self.view(panel).is_subview());
        SidePanels {
            focused: self.focused,
            fitted: opened.contains(&true).then(|| Fitted {
                opened,
                needed: Panel::ALL.map(|panel| self.needed_height(panel)),
            }),
        }
    }

    /// The height that shows all of `panel`'s list, or only its title if it is empty.
    fn needed_height(&self, panel: Panel) -> Option<u16> {
        self.list(panel)?;
        let view = self.view(panel);
        let rows = match self.list_len(panel) {
            // An empty subview may still be loading.
            0 if view.is_subview() || panel == self.focused => return None,
            0 => return Some(1),
            len if view == View::Commits => len + self.rows_to_drag_among(),
            len => len + self.headings_in(view),
        };
        Some(u16::try_from(rows + 2).unwrap_or(u16::MAX))
    }

    /// The rows the command log shows.
    fn command_log_height(&self) -> u16 {
        self.areas()
            .extras
            .map_or(0, |extras| layout::inner(extras).height)
    }

    /// Gives up the command log's focus, following its last row again, as lazygit's
    /// `CommandLogController` does once it loses focus.
    fn leave_command_log(&mut self) {
        if self.focus == Focus::CommandLog {
            self.focus = Focus::SidePanel;
            self.command_log.follow();
        }
    }

    /// Adds one of lazygit's tips to the command log, picked by `seed`, if
    /// `gui.showRandomTip` is set.
    pub fn add_random_tip(&mut self, seed: u64) {
        if self.config.gui.show_random_tip {
            self.command_log.add_tip(&self.config, seed);
        }
    }

    /// Whether the staged and unstaged panes both show, side by side.
    fn side_by_side(&self) -> bool {
        self.shows(PaneId::Main)
            && self.shows(PaneId::Secondary)
            && layout::puts_panes_side_by_side(
                self.config.gui.main_panel_split_mode,
                self.width,
                self.height,
            )
    }

    fn select_in_panel(&mut self, to: Move) -> Vec<Effect> {
        let bottom = self.bottom_row();
        let scroll_off = self.config.gui.scroll_off();
        self.focus_side_panel_at(self.focused, |list, len, height| match to {
            Move::ToggleRange => list.toggle_range(),
            Move::ExtendUp => list.extend(false, len, height, scroll_off),
            Move::ExtendDown => list.extend(true, len, height, scroll_off),
            Move::PrevPage => list.page(false, len, height),
            Move::NextPage => list.page(true, len, height),
            Move::Top => list.select(0, len, height),
            Move::Bottom => list.select(bottom, len, height),
            _ => {}
        })
    }

    fn step_in_panel(&mut self, down: bool) -> Vec<Effect> {
        let scroll_off = self.config.gui.scroll_off();
        self.focus_side_panel_at(self.focused, |list, len, height| {
            list.step(down, len, height, scroll_off);
        })
    }

    fn change_screen_mode(&mut self, forward: bool) -> Vec<Effect> {
        self.screen_mode = if forward {
            self.screen_mode.next()
        } else {
            self.screen_mode.previous()
        };
        self.show_selected_diff()
    }
}

/// What stays on until it is reset, which the footer shows, as lazygit's modes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// What is selected is compared with a commit.
    Comparing,
    /// A custom patch is being built.
    Patch,
    /// Only the commits of a path or an author are listed.
    Filtering,
    /// A commit is marked as the base of the next rebase.
    MarkedBase,
    /// Commits are copied.
    Copied,
    /// git stopped partway through it.
    Stopped(Operation),
    /// Git looks for the commit that brought a change.
    Bisecting,
}

/// The commits copied to paste onto the checked-out branch, as lazygit's cherry-picking mode.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Copied {
    /// Newest first, as the list they were copied from has them.
    pub hashes: Vec<String>,
    /// Commits are copied from one list at a time, as their order matters.
    from: Option<View>,
    /// They were pasted, which hides them, but leaves them to paste again.
    pasted: bool,
}

impl Copied {
    /// The copied commits to mark, until they are pasted.
    pub fn shown(&self) -> &[String] {
        if self.pasted { &[] } else { &self.hashes }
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
    fn reload(&self) -> Effect {
        Effect::Core(Command::LoadBranchCommits {
            of: self.of.clone(),
            limit: self.commits.limit,
            reload: true,
        })
    }

    /// Whether commits of both sides of a divergence are selected, which have no diff in common.
    fn selects_both_sides(&self) -> bool {
        let range = self.commits.listed.list.selected_range();
        self.local_from
            .is_some_and(|local_from| *range.start() < local_from && *range.end() >= local_from)
    }

    /// Moves the selection to where `commits`, about to be listed, have the selected ones, if that
    /// is elsewhere.
    fn follow_selected(&mut self, commits: &[GitCommit]) -> bool {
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

/// A row of a list of commits that has others among them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CommitRow {
    Commit(usize),
    /// The `row`th of the stack's branches at the commit at `index`.
    Branch {
        index: usize,
        row: usize,
    },
    /// Where the commits go if dropped: above the commit at the index.
    Drop(usize),
    /// Above the commits of one side of a divergence, the first of which is at `index`.
    Heading {
        index: usize,
        name: &'static str,
    },
}

impl CommitRow {
    fn index(self) -> usize {
        match self {
            CommitRow::Commit(index)
            | CommitRow::Branch { index, .. }
            | CommitRow::Drop(index)
            | CommitRow::Heading { index, .. } => index,
        }
    }
}

/// The first of `rows` shown with their list scrolled to the commit at `offset`.
pub fn first_row_shown(rows: &[CommitRow], offset: usize) -> usize {
    rows.iter()
        .position(|row| row.index() >= offset)
        .unwrap_or(rows.len())
}

/// How the files panel lays out its tree.
fn tree_options(config: &Config) -> Options {
    let gui = &config.gui;
    Options {
        layout: if gui.show_file_tree {
            Layout::Tree
        } else {
            Layout::Flat
        },
        show_root_item: gui.show_root_item_in_file_tree,
        sort_order: match gui.file_tree_sort_order {
            FileTreeSortOrder::Mixed => SortOrder::Mixed,
            FileTreeSortOrder::FilesFirst => SortOrder::FilesFirst,
            FileTreeSortOrder::FoldersFirst => SortOrder::FoldersFirst,
        },
        sort_case_sensitive: gui.file_tree_sort_case_sensitive,
        ..Options::default()
    }
}

/// The tab after `current` in `tabs`, or the one before it unless `forward`, wrapping around.
fn cycle<T: Copy + PartialEq>(tabs: &[T], current: T, forward: bool) -> T {
    let index = tabs
        .iter()
        .position(|&tab| tab == current)
        .unwrap_or_default();
    let step = if forward { 1 } else { tabs.len() - 1 };
    tabs[(index + step) % tabs.len()]
}

#[cfg(test)]
pub mod tests;
