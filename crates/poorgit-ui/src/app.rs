use std::cmp::Reverse;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::ops::{Range, RangeInclusive};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;

use poorgit_agents::{Agent, Comment as AgentComment, Delivery, Via};
use poorgit_config::{
    Background, DiffRenderer, DiffRendererKind, FileTreeSortOrder, FilterMode, ScreenMode,
    SplitDiff,
};
use poorgit_core::amended::{self, MarkedBase};
use poorgit_core::choices::{
    self, DeletionChoices, DiscardChoices, LocalDeletion, MergeKind, Nested, PushChoice,
    UnmarkedConflict, WorktreeBranch,
};
use poorgit_core::pull_requests::{self, PullRequestDiff, PullRequestInto, PullRequests};
use poorgit_core::{
    Agents, BranchDeletion, BranchFailure, BranchOp, COMMIT_LIMIT, Cancelled, Capabilities, Change,
    Checkout, Command, CommitLayout, CommitOp, CommitRules, CommitsOf, ConflictPicker,
    CountedLines, Destination, DiffRange, DiscardOp, EntityStaging, Event, FileVersion, FixupsOf,
    GraphedCommits, LeftWorktrees, MergePlan, OfDiff, PatchOp, Pick, RebaseFailure, RebaseOp,
    RemoteOp, Review, SelectedLines, SentChange, Snapshot, Source, StashOp, SyncFailure, SyncOp,
    TagOp, Unfinished, WantedOrder, refs_at, rules, stash_label, wording,
};
use poorgit_diff::selection::{self, Blocks, Row as SelectRow, Selection};
use poorgit_diff::{CustomPatch, FileLines, ToggledFile};
use poorgit_filetree::{FileTree, Layout, Node, Options, SortOrder};
use poorgit_git::bstr::BString;
use poorgit_git::command_log::Logged;
use poorgit_git::{
    AuthorChange, Branch, Commit as GitCommit, CommitChanges, CommitStatus, DiffSide, DiscardLoss,
    File, Head, LineCounts, MergeStrategy, NewUpstream, Operation, OperationStep, PushTarget,
    RebaseOnto, Reconcile, ReflogEntry, Remote, RemoteBranch, RemoteTip, Reset, ResetMode,
    Resolution, StashKind, Submodule, Tag, TodoChange, TodoCommand, Worktree, short_hash,
    short_ref_name, undo,
};
use poorgit_hosting::forge::{Fetched, Forges, HostedRemote};
use poorgit_hosting::pull_request::{
    AutoMerge, Checks, Comment, Merge, MergeMessage, MergeMethod, MergeOffer, MergedBase,
    PullRequest, ReviewChange, ReviewRequest, Reviewable, Thread, Verdict,
};
use poorgit_renderer::Update;
use poorgit_search::Filter;
use poorgit_term::Image;
use ratatui::layout::{Direction, Position, Rect};
use unicode_width::UnicodeWidthStr;

use crate::autoscroll::{Autoscroll, Tick};
use crate::branches::{self, BranchColors, BranchLook};
use crate::command_log::CommandLog;
use crate::commits::{self, CommitList};
use crate::consumers::{self, ConsumersPopup, ConsumersRequest};
use crate::icons::Icons;
use crate::keybindings::{Key, KeyCode, Keybinding};
use crate::layout::{self, Panel, Size};
use crate::list::{
    FilterOn, List, ListState, Listed, StashEntry, rebuild_tree, rebuild_tree_in_view,
};
use crate::markdown::Look;
use crate::merge_conflicts::MergeView;
use crate::pane::{DiffPane, PaneId, Rendering};
use crate::pictures::{Fit, Fitting, Pictures};
use crate::popup::{
    Chosen, CommitMessage, Confirmed, Menu, MenuItem, Popup, Prompted, Purpose, TextBox,
    ThreadReader, Written,
};
use crate::popups::{Popups, Waiting};
use crate::reviews::{self, Reviews};
use crate::scrolling::{self, Scroll};
use crate::search::{Answer, Match, Search, SearchPrompt, Searched};
use crate::status::{self, Item, Statuses};
use crate::task::{Commit, Leaving, MessageFor, PatchAction, Task};
use crate::text::shorten;
use crate::text_input::TextInput;
use crate::theme::Theme;
use crate::widgets::message_box::MessageBox;
use crate::widgets::{Outcome, text_field};
use crate::{Config, diffstat, view};

pub use poorgit_core::{CommentOn, DiffRequest};

/// A key a view takes: its binding, the action it takes, and the options bar's name for it if
/// the bar names it.
type ViewKey<'a> = (&'a Keybinding, Action, Option<&'static str>);

/// Keys with the action each takes, in the order they are looked up.
type Bindings<'a> = Vec<(&'a Keybinding, Action)>;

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
    /// The files of the commit opened from the commits.
    CommitFiles,
    Reflog,
    Stash,
}

impl View {
    /// Whether the tab keys switch tabs in it: a commit's or pull request's files show in place of
    /// the tabs, and the stash has none.
    fn switches_tabs(self) -> bool {
        !matches!(self, View::CommitFiles | View::ReviewFiles | View::Stash)
    }

    /// Whether it is opened from another view, in its place.
    fn is_subview(self) -> bool {
        matches!(
            self,
            View::RemoteBranches | View::BranchCommits | View::CommitFiles | View::ReviewFiles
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
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    Quit,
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
    /// Goes from the comment selected in the comments tab to its lines in the diff.
    GoToComment,
    Comment,
    DeleteComment,
    SubmitReview,
    MergePullRequest,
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
    ToggleWhitespace,
    ToggleGenerated,
    NextScreenMode,
    PrevScreenMode,
    CommitChanges,
    CommitWithoutHooks,
    AmendLastCommit,
    CommitInEditor,
    OpenCommitFiles,
    /// Goes back from the files of a commit or a pull request.
    CloseFiles,
    CheckoutBranch,
    CheckoutByName,
    CheckoutPrevious,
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
    OpenPullRequest,
    OpenPullRequestAtLine,
    Fetch,
    Pull,
    Push,
    Stash(StashKind),
    StashOptions,
    StashApply,
    StashPop,
    StashDrop,
    StashRename,
    CheckoutReflogCommit,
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
    ScrollCommandLog(LogMove),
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
                | Action::Stash(_)
                | Action::StashOptions
                | Action::ResetOptions
                | Action::NewWorktree
                | Action::NewRemote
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
                | Action::ScrollCommandLog(_)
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

    /// lazygit's description of the binding, which the keybindings menu lists it as; `None`
    /// where lazygit gives none, which leaves it out.
    fn description(self) -> Option<&'static str> {
        Some(match self {
            Action::PrevItem
            | Action::NextItem
            | Action::PrevBlock
            | Action::NextBlock
            | Action::JumpToBlock(_)
            | Action::Select(Move::Match(_))
            | Action::ScrollCommandLog(LogMove::Up | LogMove::Down) => return None,
            Action::CommitChanges => "Commit",
            Action::CommitWithoutHooks => "Commit changes without pre-commit hook",
            Action::AmendLastCommit => "Amend last commit",
            Action::CommitInEditor => "Commit changes using git editor",
            Action::Quit => "Quit",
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
            Action::GoToComment => "Go to the comment's lines",
            Action::Comment => "Comment",
            Action::DeleteComment => "Delete pending comment",
            Action::SubmitReview => "Submit review",
            Action::MergePullRequest => "Merge pull request",
            Action::Select(Move::PrevHunk) => "Go to previous hunk",
            Action::Select(Move::NextHunk) => "Go to next hunk",
            Action::Select(Move::PrevFile) => "Go to previous file",
            Action::Select(Move::NextFile) => "Go to next file",
            Action::Select(Move::ToggleHunk) => "Toggle hunk selection",
            Action::Select(Move::ToggleRange) => "Toggle range select",
            Action::Select(Move::ExtendUp) => "Range select up",
            Action::Select(Move::ExtendDown) => "Range select down",
            Action::Select(Move::PrevPage) | Action::ScrollCommandLog(LogMove::PageUp) => {
                "Previous page"
            }
            Action::Select(Move::NextPage) | Action::ScrollCommandLog(LogMove::PageDown) => {
                "Next page"
            }
            Action::Select(Move::Top) | Action::ScrollCommandLog(LogMove::Top) => "Scroll to top",
            Action::Select(Move::Bottom) | Action::ScrollCommandLog(LogMove::Bottom) => {
                "Scroll to bottom"
            }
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
            Action::ToggleWhitespace => "Toggle whitespace",
            Action::ToggleGenerated => "Show or hide generated files",
            Action::NextScreenMode => "Next screen mode (normal/half/fullscreen)",
            Action::PrevScreenMode => "Prev screen mode",
            Action::OpenCommitFiles => "View files",
            Action::CheckoutBranch | Action::CheckoutReflogCommit | Action::CheckoutCommitFile => {
                "Checkout"
            }
            Action::CheckoutByName => "Checkout by name",
            Action::CheckoutPrevious => "Checkout previous branch",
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
            Action::OpenPullRequest => "Open pull request in browser",
            Action::OpenPullRequestAtLine => "Open pull request at selected line",
            Action::Fetch | Action::FetchRemote => "Fetch",
            Action::Pull => "Pull",
            Action::Push => "Push",
            Action::Stash(_) => "Stash",
            Action::StashOptions => "View stash options",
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

/// A move through the focused command log.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LogMove {
    Up,
    Down,
    PageUp,
    PageDown,
    Top,
    Bottom,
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
    /// The command of an editor that needs the terminal.
    EditorFound(String),
    /// A git command that changed something, or what it printed, for the command log.
    CommandLogged(Logged),
    /// The popup of this number has been shown long enough to read.
    PopupRead(u64),
    /// The hosting service has had a moment to work out what the list of pull requests lacks.
    RecheckReviews,
    /// `what`, such as `Patch`, is copied to the clipboard, or why not.
    Copied {
        what: &'static str,
        result: Result<(), String>,
    },
    /// A toast has been shown long enough.
    StatusExpired(u64),
    /// Time for an autoscroll's tick of `generation`, if it is still the current one.
    Autoscroll(u64),
    /// Text the terminal pasted.
    Paste(String),
}

/// Staging of entities to start, and the row it goes from, whose place among the changes the
/// selection carries on from.
struct EntityStage {
    effect: Effect,
    from: usize,
}

/// Where the selection carries on once what it covered has been staged: at the change in its
/// place, as the diff renders again.
#[derive(Debug)]
struct CarryOn {
    ordinal: usize,
    mode: selection::Mode,
    /// Each pane's swaps once the refresh after staging has asked for its re-render; `None`
    /// until then.
    swaps: Option<[u64; 2]>,
}

/// Why a selected block can't be acted on: only a part of it would be.
const STILL_READING: &str = "The selected lines are still being read";

/// The waiting statuses, as lazygit words them.
const CHECKING_OUT: &str = "Checking out";

const COMMITTING: &str = "Committing";

const AMENDING: &str = "Amending";

const FINDING_CONSUMERS: &str = "Finding consumers";

const SENDING_COMMENT: &str = "Sending comment";

const FINDING_AGENTS: &str = "Finding agents";

const NO_ENTITY: &str = "The diff renderer doesn't say which entity the selected rows belong to";

const FETCHING: &str = "Fetching";

const LOADING_REVIEWS: &str = "Loading pull requests";

const LOADING_MERGES: &str = "Checking whether it can be merged";

const SENDING: &str = "Sending to GitHub";

const PULLING: &str = "Pulling";

const PUSHING: &str = "Pushing";

const FAST_FORWARDING: &str = "Fast-forwarding";

const DELETING: &str = "Deleting";

const MERGING: &str = "Merging";

const CHERRY_PICKING: &str = "Cherry-picking";

/// What resets the mode under way, at the end of the footer.
pub const RESET: &str = "(Reset)";

const REVERTING: &str = "Reverting";

const RESETTING: &str = "Resetting";

const STASHING: &str = "Stashing";

const APPLYING_STASH: &str = "Applying stash";

const POPPING_STASH: &str = "Popping stash";

const UNDOING: &str = "Undoing";

const REDOING: &str = "Redoing";

const REBASING: &str = "Rebasing";

const BRANCH_GONE: &str = "The branch is gone";

const COMMIT_CHANGED: &str = "The commit has changed since";

const RESETS_PATCH: &str = "\n\nNote: This will reset the active custom patch!";

const CONFLICTS: &str = "Conflicts!";

const NO_BASE_BRANCH: &str = "Couldn't determine base branch";

const NO_BRANCH_CHECKED_OUT: &str = "No branch is checked out";

const REWORDING: &str = "Rewording";

const MOVING: &str = "Moving";

const CREATING_FIXUP_COMMIT: &str = "Creating fixup commit";

const SQUASHING: &str = "Squashing";

const FIXING_UP: &str = "Fixing up";

const DROPPING: &str = "Dropping";

/// lazygit's `loadAllCommitsMargin`: selecting a commit this near the last of those read
/// reads the rest.
const LOAD_ALL_COMMITS_MARGIN: usize = 100;

/// The tab a repository switched to opens on, as lazygit's switch names the context to focus;
/// without one, it opens as at startup.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OpenOn {
    Worktrees,
    LocalBranches,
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

fn deletion_items(deletion: &BranchDeletion) -> Vec<Item> {
    deletion.names.iter().cloned().map(Item::Branch).collect()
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

/// Why a branch's pull request can't be acted on, as lazygit's `NoPullRequestForBranch`.
const NO_COMMENTS: &str = "There are no comments to read";

const NO_PULL_REQUEST: &str = "No pull request found for this branch";

/// Asks whether to continue a rebase that goes on without `merge`, aborted in it.
fn without_merge_prompt(merge: &str) -> String {
    format!(
        "The merge \"{merge}\" was aborted. Continuing the rebase leaves it out, along with the \
         commits it merged. Continue anyway?"
    )
}

/// The files a commit changes, shown in place of the commits.
#[derive(Debug)]
pub struct CommitFiles {
    /// The panel it shows in, in place of the commits it was opened from.
    pub panel: Panel,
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
    /// As `CommitChanges` has them.
    pub versions: BTreeMap<BString, String>,
    pub list: ListState,
}

/// A repository to open in place of this one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Opening {
    pub path: PathBuf,
    pub going: Going,
    pub open_on: Option<OpenOn>,
}

/// Which way a repository opened in place of another is from it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Going {
    /// Into its submodule, keeping it to return to.
    Into,
    /// Back to the one it was entered from.
    Back,
    /// To another worktree.
    Across,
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
    /// Gives the terminal to the editor that runs with this command.
    RunEditor(String),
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
        what: &'static str,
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
            Self::Core(
                Command::Change(Change::Sync(_))
                    | Command::AnswerCredential(_)
                    | Command::PlanMerge(_)
                    | Command::PlanRebase { .. }
                    | Command::FindBaseBranch(_)
                    | Command::Change(Change::StageAll)
                    | Command::FindConsumers(_)
                    | Command::LoadMerges(_)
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

/// What to do with the files of a commit once they are read.
#[derive(Debug)]
enum FilesFor {
    /// Show them in this panel.
    Open(Panel),
    /// Show them in place of those of the commit that has become this one.
    Reload,
}

/// A fetch, pull or push under way or queued.
#[derive(Debug)]
struct Syncing {
    op: SyncOp,
    /// Whether another change was sent since, so that it could do more if it were sent again.
    changed_since: bool,
}

/// Which sides of a diff have changes.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct Sides {
    unstaged: bool,
    staged: bool,
}

pub struct App {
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
    pub files: FileTree,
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
    pushes_to_current: bool,
    updates_refs: bool,
    /// Whether a popup opened by `open` since the last message.
    popup_arrived: bool,
    /// Whether the last key pressed started what answers with a popup, which is then expected.
    asked_for_popup: bool,
    pub copied: Copied,
    pub pull_requests: PullRequests,
    /// The commit that the next rebase onto a branch leaves behind, with those below it.
    pub marked_base: Option<String>,
    asked_messages: Asked<MessageFor>,
    asked_files: Asked<FilesFor>,
    pub command_log: CommandLog,
    /// The selected commits being dragged, to move them where they are dropped.
    commit_drag: Option<CommitDrag>,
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
    /// The rebase, merge or the like under way.
    pub operation: Option<Operation>,
    pub rebased_branch: Option<String>,
    /// The subject of a merge aborted in the rebase under way, which goes on without it.
    aborted_merge: Option<String>,
    /// The conflicts of the selected file, which the main pane shows in place of its diff.
    pub merge: Option<MergeView>,
    /// A file git calls conflicted that has no markers left, whose diff is shown instead.
    unmarked: Option<String>,
    /// The custom patch being built.
    pub patch: Option<CustomPatch>,
    pub files_tab: FilesTab,
    pub worktrees: Listed<Worktree>,
    pub submodules: Listed<Submodule>,
    /// The repositories a submodule was entered from, to return to, the nearest last.
    pub parent_repos: Vec<PathBuf>,
    /// The fetches, pulls and pushes under way or queued, oldest first.
    syncing: Vec<Syncing>,
    pub focused: Panel,
    /// A diff pane has focus, over the side panel in `focused`.
    pub main_focused: bool,
    /// The diff pane with focus while `main_focused`.
    pub focused_pane: PaneId,
    /// How much of the screen the focused side panel or diff takes.
    pub screen_mode: ScreenMode,
    /// The main window's width when the diff was last asked for.
    diff_width: u16,
    /// A range being selected by dragging in a diff pane.
    pane_drag: Option<PaneDrag>,
    carry_on: Option<CarryOn>,
    /// The renderer in `git.diffRenderers` that `|` has picked.
    renderer: usize,
    /// The renderer to go back to when the main pane loses focus, after taking focus switched
    /// to `git.focusedDiffRenderer`; `None` once the user cycles.
    browsing_renderer: Option<usize>,
    /// What each renderer's probe found.
    speaks_osc1717: HashMap<usize, bool>,
    pub background: Background,
    /// The selected node's unstaged changes.
    pub main: DiffPane,
    /// Its staged changes.
    pub secondary: DiffPane,
    line_counts: CountedLines,
    /// How many columns the focused side panel's list is scrolled sideways.
    pub side_left: usize,
    /// The side panel and the row of its view that the pointer rests on.
    pub hovered: Option<(Panel, usize)>,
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
    /// The commit to start once everything has been staged for it.
    commit_once_staged: Option<Commit>,
    /// What worked out the menu in use.
    planned: Option<Effect>,
    /// The summary and description of a commit message popup closed without committing, to
    /// open with next time.
    preserved_message: (String, String),
    pub quit: bool,
    pub width: u16,
    pub height: u16,
}

impl App {
    /// The app for another repository, with what lasts as long as poorgit runs.
    pub fn switched_to(self, repo_name: String) -> Self {
        Self {
            commit_layout: self.commit_layout,
            command_log: self.command_log.in_another_repository(),
            ..Self::new(repo_name, self.config, self.background)
        }
    }

    pub fn new(repo_name: String, config: Config, background: Background) -> Self {
        let files = FileTree::new(tree_options(&config));
        let forges = Forges::default();
        let capabilities = Capabilities::resolve(config.features, !forges.is_empty());
        Self {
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
            branches: Listed::default(),
            branches_tab: BranchesTab::Local,
            remotes: Listed::default(),
            remote_branches: None,
            branch_commits: None,
            pushes_to_current: false,
            updates_refs: false,
            popup_arrived: false,
            asked_for_popup: false,
            copied: Copied::default(),
            pull_requests: PullRequests::default(),
            marked_base: None,
            asked_messages: Asked::default(),
            asked_files: Asked::default(),
            commit_drag: None,
            stash: Listed::default(),
            commits_tab: CommitsTab::Commits,
            reflog: Listed::default(),
            tags: Listed::default(),
            reviews: Reviews::default(),
            unsent: None,
            unaddressed: None,
            sending_reviews: Vec::new(),
            operation: None,
            rebased_branch: None,
            aborted_merge: None,
            merge: None,
            unmarked: None,
            patch: None,
            files_tab: FilesTab::Files,
            worktrees: Listed::default(),
            submodules: Listed::default(),
            parent_repos: Vec::new(),
            syncing: Vec::new(),
            focused: Panel::Files,
            main_focused: false,
            focused_pane: PaneId::Main,
            pane_drag: None,
            carry_on: None,
            renderer: 0,
            browsing_renderer: None,
            speaks_osc1717: HashMap::new(),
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
            commit_once_staged: None,
            planned: None,
            preserved_message: (String::new(), String::new()),
            quit: false,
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
        let focused_pane = self.main_focused.then_some(self.focused_pane);
        let side_view = (self.focused, self.view(self.focused));
        let typed = matches!(message, Message::Key(_) | Message::Mouse { .. });
        if matches!(
            message,
            Message::Key(_)
                | Message::Mouse {
                    kind: Mouse::Click | Mouse::Drag,
                    ..
                }
        ) {
            self.hovered = None;
        }
        let answering = self.popups.question().filter(|_| typed);
        let mut effects = self.handle(message);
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
        if self.main_focused.then_some(self.focused_pane) != focused_pane {
            self.main.left = 0;
            self.secondary.left = 0;
            if let Some(merge) = &mut self.merge {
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
            if !self.main_focused || self.focused_pane != id {
                self.pane_mut(id).search = None;
            }
        }
        if self.pictures.cell.is_some() {
            effects.extend(self.load_pictures());
        }
        effects
    }

    /// Keeps the files' selection in view, and renders the diff again to its pane's new size,
    /// once the windows have moved.
    fn relaid_out(&mut self) -> Vec<Effect> {
        let rows = self.files.rows().len();
        let height = self.panel_height(Panel::Files);
        self.files_list.scroll_as_little(rows, height);
        self.show_selected_diff()
    }

    /// Answers the questions whose popups have closed: the one that was being `answered` with the
    /// change among `effects`, if there is one, and any other by doing without. Each must be, as the
    /// changes waiting are held until then.
    fn answer_questions(&mut self, effects: &mut Vec<Effect>, answered: Option<u64>) {
        for question in self.popups.take_closed() {
            let position = effects.iter().position(|effect| {
                answered == Some(question) && matches!(effect, Effect::Core(Command::Change(_)))
            });
            let index = position.unwrap_or(effects.len());
            let change = match position.map(|index| effects.remove(index)) {
                Some(Effect::Core(Command::Change(change))) => Some(change),
                _ => None,
            };
            effects.insert(index, Effect::Core(Command::Answer { question, change }));
        }
    }

    fn handle(&mut self, message: Message) -> Vec<Effect> {
        match message {
            Message::Core(Event::Asked { question, event }) => {
                self.popups.ask(question);
                return self.handle(Message::Core(*event));
            }
            Message::Key(key) => return self.key(&key),
            Message::Resize { width, height } => {
                self.width = width;
                self.height = height;
                return self.relaid_out();
            }
            Message::Refresh => return vec![Effect::Core(Command::Refresh)],
            Message::Core(Event::ConflictsResolved(operation)) => {
                self.offer_to_continue(operation);
            }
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
                self.speaks_osc1717.insert(renderer, speaks);
                if self.main_focused {
                    self.switch_to_focused_renderer();
                    return self.show_selected_diff();
                }
            }
            Message::Core(Event::ConsumersFound { request, report }) => {
                self.statuses.stop(FINDING_CONSUMERS);
                match report {
                    Ok(report) => {
                        // Found further from the ones shown.
                        if matches!(self.popups.shown(), Some(Popup::Consumers(_))) {
                            self.popups.close();
                        }
                        self.open(Popup::Consumers(ConsumersPopup::new(request, report)));
                    }
                    Err(error) => self.notice = Some(error),
                }
            }
            Message::Core(Event::CommentWritten(Ok(comment))) => {
                return vec![self.find_agents(comment)];
            }
            Message::Core(Event::CommentWritten(Err(error))) => {
                match self.unsent.take_if(|unsent| unsent.then.is_for_agent()) {
                    Some(text_box) => self.open(Popup::TextBox(TextBox {
                        failed: Some(error),
                        ..text_box
                    })),
                    None => self.alert(error),
                }
            }
            Message::Core(Event::AgentsFound(found)) => {
                self.statuses.stop(FINDING_AGENTS);
                let problems = found.problems.join("; ");
                if let Some(comment) = self.unaddressed.take() {
                    self.open_agents_menu(comment, found);
                }
                if !problems.is_empty() {
                    self.notice = Some(problems);
                }
            }
            Message::Core(Event::CommentSent {
                comment,
                to,
                result,
            }) => {
                self.statuses.stop(SENDING_COMMENT);
                if result.is_ok() {
                    self.forget_draft(&comment);
                }
                let toast = match result {
                    Ok(Delivery::Sent) => format!("Comment sent to {to}"),
                    Ok(Delivery::Pasted) => {
                        format!("Comment pasted into {to}: press enter there to send it")
                    }
                    Err(error) => {
                        self.alert(error);
                        // Offered again once the error is read, rather than losing the comment.
                        return vec![self.find_agents(comment)];
                    }
                };
                return vec![self.toast(toast, status::Kind::Toast)];
            }
            Message::Notice(notice) => self.notice = Some(notice),
            Message::EditorFound(command) => return vec![Effect::RunEditor(command)],
            Message::CommandLogged(logged) => self.command_log.log(logged),
            Message::Core(Event::HookStarted) => self.command_log.hook_started(),
            Message::Core(Event::HookFinished { failed }) => self.command_log.hook_finished(failed),
            Message::RecheckReviews => return self.recheck_reviews(),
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
                    "Error fetching pull requests from GitHub: {error}"
                )));
            }
            Message::Core(Event::BaseRemoteNeeded(remotes)) => {
                self.ask_for_github_base_remote(remotes);
            }
            Message::Core(Event::ReviewsLoaded(result)) => return self.reviews_loaded(result),
            Message::Core(Event::ReviewThreadsLoaded { id, threads }) => {
                if let Err(error) = &threads {
                    self.notice = Some(error.clone());
                }
                self.reviews.threads_loaded(&id, threads);
                if self.is_reviewing() {
                    return self.load_review_threads();
                }
            }
            Message::Core(Event::CommentDeleted(result)) => {
                self.statuses.stop(DELETING);
                if let Err(error) = result {
                    self.alert(error);
                }
                // It may be gone already, or submitted.
                return self.load_reviews();
            }
            Message::Core(Event::Reviewed { request, result }) => {
                return self.reviewed(&request, result);
            }
            Message::Core(Event::ReviewCommitsFetched {
                commits,
                merge_base,
            }) => {
                self.reviews.fetched(commits, merge_base);
                if self.is_reviewing() {
                    return self.show_selected_diff();
                }
            }
            Message::Core(Event::MergesLoaded {
                pull_request,
                merges,
            }) => {
                self.statuses.stop(LOADING_MERGES);
                match merges {
                    Ok(MergeOffer::Ways(merges)) => {
                        let has_moved = merges.first().is_some_and(|merge| {
                            self.lowest_merged(&pull_request, merge)
                                .is_some_and(|lowest| lowest.base_ref_name != merge.base)
                        });
                        self.offer_merges(&pull_request, merges);
                        if has_moved {
                            return self.recheck_reviews();
                        }
                    }
                    Ok(MergeOffer::TurnOffAutoMerge(auto_merge)) => {
                        self.ask_to_turn_off_auto_merge(*pull_request, auto_merge);
                    }
                    Err(error) => self.alert(error),
                }
            }
            Message::Core(Event::ReviewFilesLoaded { commits, files }) => {
                return self.review_files_loaded(commits, files);
            }
            Message::Core(Event::FilesOrdered { from, to, paths }) => {
                return self.files_ordered((from, to), paths);
            }
            Message::Core(Event::ViewedFilesLoaded { id, viewed }) => {
                if let Err(error) = &viewed {
                    self.notice = Some(error.clone());
                }
                let review = self.reviews.review_mut(&id);
                let load = review.and_then(|review| review.viewed_loaded(viewed.ok()));
                let mut effects: Vec<_> = load.into_iter().map(Effect::Core).collect();
                effects.extend(self.load_review_files());
                return effects;
            }
            Message::Core(Event::ImageLoaded { url, image }) => self.pictures.loaded(url, image),
            Message::PictureFitted { fit, image } => self.pictures.fitted(fit, image),
            Message::Core(Event::MarkedViewed { id, result }) => {
                let review = self.reviews.review_mut(&id);
                let load = review.and_then(|review| review.marked(result.is_ok()));
                if let Err(error) = result {
                    self.alert(error);
                }
                return load.into_iter().map(Effect::Core).collect();
            }
            Message::Core(Event::GithubBaseRemoteSet(result)) => {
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
            Message::StatusExpired(id) => self.statuses.expire(id),
            Message::Autoscroll(generation) => {
                return if self.commit_drag.is_some() {
                    self.autoscroll_drag(generation)
                } else {
                    self.autoscroll_pane(generation)
                };
            }
            Message::Paste(_) if !self.popups.is_read() => {}
            Message::Paste(text) => return self.paste(&text),
            Message::Core(Event::StagedAll(result)) => {
                return match result {
                    Ok(()) => match self.commit_once_staged.take() {
                        Some(then) => self.start_commit(then),
                        // Asked for twice, and the first has started the commit.
                        None => vec![],
                    },
                    Err(error) => {
                        self.notice = Some(error);
                        vec![]
                    }
                };
            }
            Message::Core(Event::UnstagedFound { operation, .. })
                if self.operation != Some(operation) || self.has_conflicts() => {}
            Message::Core(Event::UnstagedFound { operation, result }) => match result {
                Ok(stage) if stage.is_empty() => {
                    return self.continue_operation(operation, stage);
                }
                Ok(stage) => {
                    let paths: Vec<String> = stage.iter().map(|path| format!("- {path}")).collect();
                    self.open(Popup::Confirm {
                        title: "Continue".into(),
                        prompt: format!(
                            "These files have unstaged changes. Stage them and continue?\n\n{}",
                            wording::first_of(&paths, "\n")
                        ),
                        offset: 0,
                        then: Confirmed::StageAndContinue { operation, stage },
                    });
                }
                Err(error) => self.notice = Some(error),
            },
            Message::Core(Event::CredentialRequested(credential)) => {
                let popup = Popup::Credential {
                    credential,
                    input: TextInput::new("", false),
                };
                if !self.in_use() {
                    self.open(popup);
                } else {
                    // Before anything else, as git waits for the answer.
                    self.popups.wait_first(popup);
                    let toast = "git needs credentials, asked for once this is closed".into();
                    return vec![self.toast(toast, status::Kind::Toast)];
                }
            }
            Message::Core(Event::Synced { op, result }) => return self.synced(op, result),
            Message::Core(Event::RemoteDone { op, result }) => match (result, op) {
                (Err(error), _) => self.alert(error),
                // As lazygit, a remote added is fetched at once.
                (Ok(()), RemoteOp::Add { name, .. }) => {
                    return self.sync(SyncOp::FetchRemote(name));
                }
                (Ok(()), _) => {}
            },
            Message::Core(Event::WorktreeAdded { path, result }) => {
                return match result {
                    // Switching would close the popup in use.
                    Ok(()) if self.in_use() => {
                        let toast = format!("Added worktree {path}");
                        vec![self.toast(toast, status::Kind::Toast)]
                    }
                    // As lazygit, a new worktree is switched to.
                    Ok(()) => self.leave(Leaving::Open(Opening {
                        path: path.into(),
                        going: Going::Across,
                        open_on: Some(OpenOn::Worktrees),
                    })),
                    Err(error) => {
                        self.alert(error);
                        vec![]
                    }
                };
            }
            Message::Core(Event::Undone { redo, result }) => {
                self.statuses.stop(undo_status(redo));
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
            Message::Core(Event::LinesCounted { diff, result }) => match result {
                Ok(counts) => self.line_counts.counted(&diff, counts),
                Err(error) => self.notice = Some(error),
            },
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
                | Event::PatchBuilt(_)
                | Event::Rendered { .. }
                | Event::RenderNotice(_)
                | Event::OrderReady { .. },
            ) => {}
            // It shows a branch's log rather than its changes, its commit files no line counts and
            // uncommitted changes by path, so it never asks for any of them.
            Message::Core(
                Event::CommitLineCountsLoaded { .. }
                | Event::BranchCompared { .. }
                | Event::UncommittedFilesOrdered(_),
            ) => {}
            Message::Core(Event::Committed { op, result }) => {
                self.stop_status(commit_status(&op).map(in_footer));
                match result {
                    Ok(()) => self.preserved_message = (String::new(), String::new()),
                    Err(error) => {
                        self.alert(error);
                    }
                }
            }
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
        if self.commit_drag.is_some() && self.config.keybinding.universal.return_.contains(key) {
            self.commit_drag = None;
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
        // This refresh shows what staging did: the renders it starts are the ones the
        // selection carries on in.
        let swaps = [self.main.swaps, self.secondary.swaps];
        if let Some(carry_on) = &mut self.carry_on {
            carry_on.swaps.get_or_insert(swaps);
        }
        let [files_height, branches_height, commits_height, stash_height] =
            [Panel::Files, Panel::Branches, Panel::Commits, Panel::Stash]
                .map(|panel| self.panel_height(panel));
        if !self.commits.has_more_than(snapshot.commit_limit) {
            self.commits
                .set(snapshot.commits, snapshot.commit_limit, commits_height);
        }
        self.branches.set(snapshot.branches, branches_height);
        self.remotes.set(snapshot.remotes, branches_height);
        self.pushes_to_current = snapshot.pushes_to_current;
        self.updates_refs = snapshot.updates_refs;
        let stash = snapshot.stash.into_iter().map(StashEntry).collect();
        self.stash.set(stash, stash_height);
        self.reflog.set(snapshot.reflog, commits_height);
        self.tags.set(snapshot.tags, branches_height);
        self.operation = snapshot.operation;
        self.rebased_branch = snapshot.rebased_branch;
        self.aborted_merge = snapshot.aborted_merge;
        self.worktrees.set(snapshot.worktrees, files_height);
        self.submodules.set(snapshot.submodules, files_height);
        self.commits.stack_branch_heads =
            self.stack_branch_heads_in(&self.commits.listed.items, self.current_branch());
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
            files.refresh(snapshot.files);
        });
        let mut effects = self.show_selected_diff();
        let height = self.panel_height(Panel::Files);
        self.files_list.clamp(self.files.rows().len(), height);
        effects.extend(self.follow_amended_commit());
        effects.extend(self.follow_marked_base());
        effects.extend(self.go_to_awaited_match(View::Commits));
        // As lazygit refreshes its sub-commits.
        effects.extend(self.branch_commits.as_ref().map(BranchCommits::reload));
        effects
    }

    fn paste(&mut self, text: &str) -> Vec<Effect> {
        let line = text.trim_matches(['\r', '\n']);
        let line = line.replace("\r\n", " ").replace(['\r', '\n', '\t'], " ");
        let mut effects = Vec::new();
        if matches!(self.popups.shown(), Some(Popup::Menu(menu)) if menu.filters_as_typed)
            && self.prompt.is_none()
        {
            effects = self.start_search();
        }
        if let Some(prompt) = &mut self.prompt {
            prompt.input.insert(&line);
            effects.extend(self.filter_as_typed());
            return effects;
        }
        match self.popups.shown_mut() {
            Some(Popup::CommitMessage(popup)) => popup.paste(text),
            Some(Popup::TextBox(text_box)) => text_box.input.insert(text),
            Some(Popup::Prompt { input, .. } | Popup::Credential { input, .. }) => {
                input.insert(&line);
            }
            _ => {}
        }
        vec![]
    }

    fn staged(&mut self, result: Result<Vec<String>, String>) -> Vec<Effect> {
        match result {
            Ok(warnings) if !warnings.is_empty() => {
                return vec![self.toast(warnings.join("; "), status::Kind::Toast)];
            }
            Ok(_) => {}
            Err(error) => {
                self.notice = Some(error);
                self.carry_on = None;
            }
        }
        vec![]
    }

    /// Lets go of what waits for changes that will not be made, and says which they were.
    fn cancelled(&mut self, cancelled: &Cancelled) {
        for change in &cancelled.changes {
            self.stop_status(change_status(change));
            match change {
                Change::Stage(_)
                | Change::StageEntities { .. }
                | Change::ToggleStaged(_)
                | Change::MergeFile { .. }
                | Change::ResolveConflict { .. }
                | Change::Discard { .. } => self.carry_on = None,
                Change::StageAll => self.commit_once_staged = None,
                Change::Sync(op) => self.forget_sync(op),
                Change::Branch(_)
                | Change::Checkout(_)
                | Change::Rebase { .. }
                | Change::Stash { .. }
                | Change::Tag(_)
                | Change::Commit(_)
                | Change::Undo { .. }
                | Change::AddWorktree { .. }
                | Change::WriteFile { .. }
                | Change::Remote(_)
                | Change::SetGithubBaseRemote(_) => {}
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
    fn send_change(&mut self, change: Change) -> Vec<Effect> {
        if let Some((status, items)) = change_status(&change) {
            self.start_on(status, items);
        }
        vec![Effect::Core(Command::Change(change))]
    }

    fn stop_status(&mut self, status: Option<(&str, Vec<Item>)>) {
        if let Some((status, items)) = status {
            self.statuses.stop_on(status, &items);
        }
    }

    fn forget_sync(&mut self, op: &SyncOp) {
        if let Some(index) = self.syncing.iter().position(|syncing| syncing.op == *op) {
            self.syncing.remove(index);
        }
    }

    /// Takes in which changes run or wait, to show it on what they are about.
    fn queue_changed(&mut self, unfinished: Unfinished) {
        self.unfinished = unfinished;
        let waiting = &self.unfinished.waiting;
        self.statuses
            .queue(waiting.iter().map(|sent| sent.change.name()).collect());
        if let Some(Popup::Confirm {
            prompt,
            then: Confirmed::Leave(_),
            ..
        }) = self.popups.shown_mut()
        {
            *prompt = leaving_prompt(waiting);
        }
        let height = layout::popup_rows(self.body_area());
        if let Some(Popup::Menu(menu)) = self.popups.shown_mut()
            && menu.title == QUEUE_MENU
        {
            let shown = std::mem::take(&mut menu.items.items);
            menu.items.set(queue_items(&self.unfinished, shown), height);
        }
        for sent in waiting {
            if let Some((status, items)) = change_status(&sent.change) {
                self.statuses.mark_queued_on(status, &items);
            }
        }
    }

    /// Leaves the repository, asking first if that would drop changes that wait.
    fn leave(&mut self, leaving: Leaving) -> Vec<Effect> {
        let waiting = &self.unfinished.waiting;
        if !waiting.is_empty() {
            let title = match leaving {
                Leaving::Quit => "Quit",
                Leaving::Open(_) => "Leave repository",
            };
            self.open(Popup::Confirm {
                title: title.into(),
                prompt: leaving_prompt(waiting),
                offset: 0,
                then: Confirmed::Leave(leaving),
            });
            return vec![];
        }
        match leaving {
            Leaving::Quit => {
                self.quit = true;
                vec![]
            }
            Leaving::Open(opening) => vec![Effect::OpenRepo {
                opening,
                drop_waiting: false,
            }],
        }
    }

    /// Offers to cancel each change that runs or waits.
    fn open_queue_menu(&mut self) -> Vec<Effect> {
        let items = queue_items(&self.unfinished, Vec::new());
        if items.is_empty() {
            return self.refuse("Nothing is running or queued");
        }
        self.open_items_menu(QUEUE_MENU, items);
        vec![]
    }

    fn cancel_change(&mut self, id: u64, name: &str) -> Vec<Effect> {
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

    fn synced(&mut self, op: SyncOp, result: Result<(), SyncFailure>) -> Vec<Effect> {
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
                self.open(self.force_push_popup(&replaced, branch, tip, target));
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

    fn discarded(
        &mut self,
        op: DiscardOp,
        result: Result<Vec<DiscardLoss>, String>,
    ) -> Vec<Effect> {
        self.stop_status(discard_status(&op));
        match result {
            Ok(losses) if losses.is_empty() => {
                if let DiscardOp::Files { files, .. } = &op {
                    let nodes = self.selected_nodes();
                    let selected = nodes.iter().flat_map(|node| node.files());
                    if selected
                        .map(|file| &file.path)
                        .eq(files.iter().map(|file| &file.path))
                    {
                        self.files_list.collapse_to_top();
                    }
                }
                // As lazygit's `ResetToRef`.
                if let DiscardOp::Reset(Reset::To { to, .. }) = &op
                    && to != "HEAD"
                {
                    self.commits.listed.list = ListState::default();
                    self.reflog.list = ListState::default();
                }
            }
            Ok(losses) => {
                self.confirm_losing(Confirmed::Discard {
                    op,
                    accepted: losses,
                });
                return vec![];
            }
            Err(error) => {
                self.carry_on = None;
                self.alert(error);
            }
        }
        vec![]
    }

    fn branch_commits_loaded(
        &mut self,
        of: CommitsOf,
        limit: Option<usize>,
        reload: bool,
        result: Result<GraphedCommits, String>,
    ) -> Vec<Effect> {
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

    fn stash_done(&mut self, op: StashOp, result: Result<Vec<DiscardLoss>, String>) -> Vec<Effect> {
        self.statuses.stop(stash_status(&op));
        match result {
            Ok(accepted) if !accepted.is_empty() => {
                self.confirm_losing(Confirmed::Stash { op, accepted });
                return vec![];
            }
            Ok(_) => match op {
                StashOp::Apply(_) | StashOp::Pop(_)
                    if self.config.gui.switch_to_files_after_stash_apply =>
                {
                    return self.focus_side_panel(Panel::Files);
                }
                // The entry renamed is stored again as the newest.
                StashOp::Rename { .. } => self.stash.list = ListState::default(),
                _ => {}
            },
            Err(error) => {
                self.alert(error);
            }
        }
        vec![]
    }

    fn branch_done(&mut self, op: BranchOp, result: Result<(), BranchFailure>) -> Vec<Effect> {
        self.stop_status(branch_status(&op));
        match (result, op) {
            (
                Ok(()),
                BranchOp::Checkout(_)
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
                self.open(Popup::Confirm {
                    title: "Branch not found".into(),
                    prompt: format!("Branch not found. Create a new branch named {name}?"),
                    offset: 0,
                    then: Confirmed::Do(Task::Branch(BranchOp::Create { name, base })),
                });
            }
            (Err(BranchFailure::Losing(accepted)), op) => {
                self.confirm_losing(Confirmed::Checkout(Checkout {
                    op,
                    stashes: false,
                    accepted,
                }));
            }
            (Err(BranchFailure::ChangesInTheWay { accepted }), op) => {
                self.open(Popup::Confirm {
                    title: "Autostash?".into(),
                    prompt: "You must stash and pop your changes to bring them across. \
                             Do this automatically? (enter/esc)"
                        .into(),
                    offset: 0,
                    then: Confirmed::Checkout(Checkout {
                        op,
                        stashes: true,
                        accepted,
                    }),
                });
            }
            (Err(BranchFailure::NotFound | BranchFailure::NotMerged), _) => {}
            (Err(BranchFailure::Failed(error)), _) => {
                self.alert(error);
            }
        }
        vec![]
    }

    fn load_message(&mut self, hash: String, then: MessageFor) -> Effect {
        let id = self.asked_messages.ask(then);
        Effect::Core(Command::LoadCommitMessage { id, hash })
    }

    /// Opens the popup that message `id`, commit `hash`'s, was asked for.
    fn commit_message_loaded(&mut self, id: u32, hash: String, result: Result<String, String>) {
        let Some(then) = self.asked_messages.answered(id) else {
            return;
        };
        match result {
            Ok(message) => {
                let (summary, description) = message
                    .split_once('\n')
                    .map_or((message.as_str(), ""), |(summary, rest)| {
                        (summary, rest.trim_start_matches('\n'))
                    });
                let purpose = match then {
                    MessageFor::Reword => Purpose::Reword { hash },
                    MessageFor::Amend { with_changes } => {
                        Purpose::AmendCommit { hash, with_changes }
                    }
                };
                self.open(Popup::CommitMessage(CommitMessage::new(
                    summary,
                    description,
                    purpose,
                )));
            }
            Err(error) => self.notice = Some(error),
        }
    }

    fn load_files(&mut self, hash: String, then: FilesFor) -> Effect {
        let id = self.asked_files.ask(then);
        Effect::Core(Command::LoadCommitFiles { id, hash })
    }

    fn commit_files_loaded(
        &mut self,
        id: u32,
        hash: String,
        result: Result<CommitChanges, String>,
    ) -> Vec<Effect> {
        let panel = match self.asked_files.answered(id) {
            Some(FilesFor::Open(panel)) => panel,
            Some(FilesFor::Reload) => return self.commit_files_reloaded(hash, result),
            None => return vec![],
        };
        let view = self.view(panel);
        if self.selected_hash(view) != Some(&hash) {
            return vec![];
        }
        match result {
            Ok(CommitChanges {
                parent,
                files,
                versions,
            }) => {
                let mut tree = FileTree::new(self.commit_tree_options());
                tree.set_files(files);
                self.commit_files = Some(CommitFiles {
                    panel,
                    parent,
                    hash,
                    can_rebase: view == View::Commits,
                    branch: self.branch_worked_on().map(str::to_owned),
                    becomes: None,
                    files: tree,
                    versions,
                    list: ListState::default(),
                });
                return self.show_in_order(View::CommitFiles);
            }
            Err(error) => self.notice = Some(error),
        }
        vec![]
    }

    fn rebased(&mut self, op: RebaseOp, result: Result<(), RebaseFailure>) -> Vec<Effect> {
        self.stop_status(rebase_status(&op).map(in_footer));
        if let Err(RebaseFailure::WouldLose(accepted)) = result {
            self.confirm_losing(Confirmed::LosingRebase {
                op,
                accepted,
                head: self.head_commit(),
            });
            return vec![];
        }
        let result = match result {
            Err(RebaseFailure::NotPutBack(said)) => {
                self.alert(said);
                Ok(())
            }
            result => result,
        };
        // As lazygit, a patch moved is done with, though its move stopped for conflicts.
        let resets_patch = match &op {
            RebaseOp::Patch { op, .. } => !matches!(op, PatchOp::Apply { .. }),
            RebaseOp::DiscardFromCommit { .. } => true,
            _ => false,
        };
        if resets_patch && matches!(result, Ok(()) | Err(RebaseFailure::Conflicts { .. })) {
            self.patch = None;
        }
        // As lazygit's `selectRebaseResultCommit`: the first selected commit is gone,
        // and the one left in its place is selected.
        if let RebaseOp::Edit {
            command: TodoCommand::Drop | TodoCommand::Squash | TodoCommand::Fixup,
            ..
        } = &op
        {
            self.commits.listed.list.collapse_to_top();
        }
        if let RebaseOp::Onto(_) = &op
            && matches!(result, Ok(()) | Err(RebaseFailure::Conflicts { .. }))
        {
            self.marked_base = None;
        }
        let (len, height) = (
            self.commits.listed.items.len(),
            self.panel_height(Panel::Commits),
        );
        match result {
            Ok(()) => {
                // Its todos are there to be changed.
                if let RebaseOp::Onto(rebase) = &op
                    && rebase.interactive
                {
                    self.commits_tab = CommitsTab::Commits;
                    if self.commit_files_in(Panel::Commits) {
                        self.commit_files = None;
                    }
                    return self.focus_side_panel(Panel::Commits);
                }
                if let RebaseOp::Move { by, .. } | RebaseOp::MoveTodos { by, .. } = op {
                    self.commits.listed.list.shift(by, len, height);
                }
                if let RebaseOp::DeleteUpdateRefs { references, .. } = &op {
                    self.commits.listed.list.shrink_range(references.len());
                }
                // The lines taken out of the commit are gone from its diff.
                if self.main_focused
                    && matches!(
                        &op,
                        RebaseOp::Patch {
                            op: PatchOp::Remove,
                            ..
                        }
                    )
                {
                    self.carry_on_from(None);
                }
                // As lazygit, pasted commits are no longer marked once the paste lands;
                // one that stopped for conflicts leaves them, to paste again if aborted.
                if matches!(op, RebaseOp::CherryPick(_)) {
                    self.copied.pasted = true;
                }
                // As lazygit's `CheckMergeOrRebaseAndSelectHeadCommit`.
                if matches!(op, RebaseOp::Merge { .. } | RebaseOp::SquashMerge { .. }) {
                    self.commits.listed.list.range = None;
                    self.commits.listed.list.select(0, len, height);
                }
            }
            Err(RebaseFailure::Conflicts { operation, .. }) => {
                let abort = operation.map(|operation| {
                    (
                        format!("Abort {}", wording::operation_name(operation)),
                        Some('a'),
                        Chosen::Step(operation, OperationStep::Abort),
                    )
                });
                let view = ("View conflicts".to_owned(), None, Chosen::ViewConflicts);
                // The one for an earlier stop is out of date.
                self.popups.close_if(is_conflicts_menu);
                self.open_menu(CONFLICTS, std::iter::once(view).chain(abort));
            }
            Err(RebaseFailure::StepFailed { error, .. }) => {
                self.alert(error);
                self.reopen_message(op);
            }
            // Seen to above.
            Err(RebaseFailure::WouldLose(_) | RebaseFailure::NotPutBack(_)) => {}
            Err(RebaseFailure::Failed(error)) => {
                self.alert(error);
                self.reopen_message(op);
            }
        }
        vec![]
    }

    fn rendered(
        &mut self,
        pane: PaneId,
        request: &DiffRequest,
        update: Result<Update, String>,
    ) -> Vec<Effect> {
        let update = match update {
            Ok(update) => update,
            Err(error) => {
                self.notice = Some(error);
                self.pane_mut(pane).render_failed(request);
                return vec![];
            }
        };
        let page = self.page(pane);
        let mut effects = self.pane_mut(pane).rendered(request, update, page);
        if self
            .pane(pane)
            .shown
            .as_ref()
            .is_some_and(|shown| shown.done)
        {
            effects.extend(self.finish_jump(pane));
        }
        effects.extend(self.carry_on_after_staging(pane));
        if self.main_focused
            && self.focused_pane == pane
            && self.carry_on.is_none()
            && let Some(done) = self.pane(pane).shown.as_ref().map(|shown| shown.done)
        {
            let once_read = self.pane_mut(pane).once_read.take();
            if self.pane(pane).selection.is_none() {
                self.establish_selection(pane);
            }
            effects.extend(self.go_to_thread());
            match once_read {
                Some(to) if done => effects.extend(self.select_in_pane(to)),
                Some(_) => {
                    self.pane_mut(pane).once_read = once_read;
                    // A refresh's render replaces the one asked to read this far.
                    effects.push(self.pane_mut(pane).read_all());
                }
                None => {}
            }
        }
        // The staged pane fits its content, so either pane may have grown.
        effects.extend(self.read_to_pane_heights());
        effects
    }

    /// Reads further into each pane's rendering, for a pane that has grown.
    fn read_to_pane_heights(&mut self) -> Vec<Effect> {
        PaneId::ALL
            .into_iter()
            .flat_map(|pane| {
                let page = self.page(pane);
                self.pane_mut(pane).read_more(page)
            })
            .collect()
    }

    pub fn pane(&self, pane: PaneId) -> &DiffPane {
        match pane {
            PaneId::Main => &self.main,
            PaneId::Secondary => &self.secondary,
        }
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
            Effect::Core(Command::LoadImage {
                repo: repo.clone(),
                url,
            })
        };
        let fit = fitting.into_iter().map(Effect::FitPicture);
        loading.into_iter().map(load).chain(fit).collect()
    }

    fn pane_mut(&mut self, pane: PaneId) -> &mut DiffPane {
        match pane {
            PaneId::Main => &mut self.main,
            PaneId::Secondary => &mut self.secondary,
        }
    }

    /// The pane `universal.focusMainView` focuses: the main one, or the staged one while it is
    /// the only one shown.
    pub fn main_view_pane(&self) -> PaneId {
        if self.shows(PaneId::Main) {
            PaneId::Main
        } else {
            PaneId::Secondary
        }
    }

    /// Whether the selected node's diff shows `pane`: a side with changes, or with
    /// `gui.splitDiff: always` both, and the unstaged side when neither has any.
    pub fn shows(&self, pane: PaneId) -> bool {
        if !self.diffs_files() {
            return pane == PaneId::Main;
        }
        let always = self.config.gui.split_diff == SplitDiff::Always;
        let staged = self.sides.staged || always;
        match pane {
            PaneId::Main => self.sides.unstaged || always || !staged,
            PaneId::Secondary => staged,
        }
    }

    /// Whether `pane` is shown with changes to act on.
    fn workable(&self, pane: PaneId) -> bool {
        self.shows(pane)
            && match pane {
                PaneId::Main => self.sides.unstaged,
                PaneId::Secondary => self.sides.staged,
            }
    }

    /// Where `pane` is drawn, if it is shown. A pane shown alone takes the whole main window, as
    /// the focused one does in the full screen mode. Two side by side share it, the staged one on
    /// the right. Stacked, the staged one is below, the focused one taller by
    /// `gui.expandedMainPaneWeight` under `gui.expandFocusedMainPane`, and the staged one fitted
    /// to its content where that takes less than its share, so a few staged lines leave the rest
    /// to the unstaged ones. The full screen mode leaves a focused side panel the screen, and the
    /// panes none.
    pub fn pane_area(&self, pane: PaneId) -> Option<Rect> {
        let section = self.areas().main;
        if !self.shows(pane) || section.is_empty() {
            return None;
        }
        let other = pane.other();
        if !self.shows(other) {
            return Some(section);
        }
        if self.screen_mode == ScreenMode::Full && self.main_focused {
            return (pane == self.focused_pane).then_some(section);
        }
        let [main, secondary] = if self.side_by_side() {
            layout::split(section, Direction::Horizontal, [Size::Weight(1); 2])
        } else {
            let gui = &self.config.gui;
            let weights = PaneId::ALL.map(|pane| {
                if gui.expand_focused_main_pane && self.main_focused && self.focused_pane == pane {
                    gui.expanded_main_pane_weight.max(1)
                } else {
                    1
                }
            });
            // Until a rendering is shown, or while it has rows left to read, how tall it is
            // isn't known, and the pane takes its share.
            let fitted = self
                .secondary
                .shown
                .as_ref()
                .filter(|shown| shown.done)
                .and_then(|shown| u16::try_from(shown.height().max(1) + 2).ok());
            layout::stacked_panes(section, weights, fitted)
        };
        Some(match pane {
            PaneId::Main => main,
            PaneId::Secondary => secondary,
        })
    }

    /// `pane`'s title, naming in the focused pane the entity of the selected unit or entity, where
    /// the renderer names it. A selected line names none: stepping line by line crosses rows of
    /// no entity, and the title would flicker.
    pub fn pane_title(&self, pane: PaneId) -> String {
        if self.is_reviewing() {
            return match self.reviews.list.selected() {
                Some(Reviewable {
                    summary: pull_request,
                    ..
                }) => {
                    let showing = self
                        .selected_breadcrumb(pane)
                        .filter(|_| self.review_page().is_none())
                        .unwrap_or_else(|| pull_request.title.clone());
                    format!("#{} · {showing}", pull_request.number)
                }
                None => "Pull request".to_owned(),
            };
        }
        if let Some(Source::CommitRange { first, last, .. }) = self
            .pane(pane)
            .shown
            .as_ref()
            .map(|shown| &shown.diff.request.source)
            .filter(|_| !self.diffs_files())
        {
            return format!(
                "Patch · Showing diff for range {}-{}",
                short_hash(first),
                short_hash(last)
            );
        }
        let title = match pane {
            _ if self.focused == Panel::Branches
                && !matches!(
                    self.view(Panel::Branches),
                    View::BranchCommits | View::CommitFiles
                ) =>
            {
                "Log"
            }
            _ if !self.diffs_files() => "Patch",
            _ if self.selected_node().is_none() => "Diff",
            _ if self.shown_merge().is_some() => "Merge conflicts",
            PaneId::Main => "Unstaged changes",
            PaneId::Secondary => "Staged changes",
        };
        match self.selected_breadcrumb(pane) {
            Some(breadcrumb) => format!("{title} · {breadcrumb}"),
            None => title.to_owned(),
        }
    }

    /// The name of the entity of the unit or entity selected in `pane`, if it has focus.
    fn selected_breadcrumb(&self, pane: PaneId) -> Option<String> {
        let shown = self.pane(pane);
        let selection = shown.selection.filter(|selection| {
            self.main_focused && self.focused_pane == pane && selection.selects_blocks()
        })?;
        let rows = shown.shown.as_ref()?.diff.rows();
        let records: Vec<_> = rows.iter().map(|row| &row.records).collect();
        poorgit_diff::entity_breadcrumb_at(&records, selection.cursor).map(str::to_owned)
    }

    /// The select toggle's hint in the options bar while a diff pane has a selection: what it
    /// does, or where the renderer states entities, which of its three ways the selection is
    /// made.
    pub fn select_mode_hint(&self) -> Option<&'static str> {
        let pane = self.pane(self.focused_pane);
        let mode = pane.selection.filter(|_| self.main_focused)?.mode;
        Some(match mode {
            _ if !selection::has_entities(&pane.select_rows()) => match mode {
                selection::Mode::Hunk { .. } => "Select line-by-line",
                _ => "Select hunks",
            },
            selection::Mode::Hunk {
                blocks: selection::Blocks::Entities,
                ..
            } => "Selecting entities",
            selection::Mode::Hunk { .. } => "Selecting change units",
            _ => "Selecting lines",
        })
    }

    /// How many rows `pane` shows at once.
    fn page(&self, pane: PaneId) -> usize {
        self.pane_area(pane)
            .map_or(1, |area| usize::from(layout::inner(area).height).max(1))
    }

    /// What `key` does, as lazygit looks it up: the focused panel's keys before the universal ones.
    fn action(&self, key: &Key) -> Option<Action> {
        let (focused, universal) = self.bindings();
        focused
            .into_iter()
            .chain(universal)
            .find(|(binding, _)| binding.contains(key))
            .map(|(_, action)| action)
    }

    /// Whether what has focus is over a pull request to review.
    pub fn is_reviewing(&self) -> bool {
        self.view(self.focused).is_of_reviews()
    }

    /// The tab of the pull request selected to review that the main pane shows, if it is over one.
    pub fn review_tab(&self) -> Option<reviews::Tab> {
        (self.view(self.focused) == View::PullRequests && self.reviews.list.selected().is_some())
            .then_some(self.reviews.tab)
    }

    /// The tab shown in place of a diff, if one is.
    pub fn review_page(&self) -> Option<reviews::Tab> {
        self.review_tab().filter(|&tab| tab != reviews::Tab::Diff)
    }

    /// The keys of what has focus, and the universal keys, with what each does.
    fn bindings(&self) -> (Bindings<'_>, Bindings<'_>) {
        let focused = (self.focused_keys().into_iter())
            .map(|(binding, action, _)| (binding, action))
            .collect();
        let universal = &self.config.keybinding.universal;
        let universal = [
            (&universal.quit, Action::Quit),
            (&universal.prev_item, Action::PrevItem),
            (&universal.next_item, Action::NextItem),
            (&universal.prev_page, Action::Select(Move::PrevPage)),
            (&universal.next_page, Action::Select(Move::NextPage)),
            (&universal.goto_top, Action::Select(Move::Top)),
            (&universal.goto_bottom, Action::Select(Move::Bottom)),
            (&universal.prev_block, Action::PrevBlock),
            (&universal.next_block, Action::NextBlock),
            (&universal.scroll_up_main, Action::ScrollUpMain),
            (&universal.scroll_down_main, Action::ScrollDownMain),
            (&universal.scroll_left, Action::ScrollLeft),
            (&universal.scroll_right, Action::ScrollRight),
            (&universal.refresh, Action::Refresh),
            (&universal.undo, Action::Undo),
            (&universal.redo, Action::Redo),
            (&universal.push, Action::Push),
            (&universal.pull, Action::Pull),
            (&universal.focus_main_view, Action::FocusMainView),
            (&universal.create_rebase_options_menu, Action::RebaseOptions),
            (&universal.extras_menu, Action::CommandLogMenu),
            (&universal.queue_menu, Action::QueueMenu),
            (&universal.start_search, Action::StartSearch),
            (&universal.create_patch_options_menu, Action::PatchOptions),
            (&universal.return_, Action::Return),
            (&universal.option_menu, Action::KeybindingsMenu),
            (&universal.cycle_diff_renderers, Action::CycleDiffRenderers),
            (
                &universal.cycle_diff_renderers_reverse,
                Action::CycleDiffRenderersReverse,
            ),
            (
                &universal.increase_context_in_diff_view,
                Action::ChangeContext(1),
            ),
            (
                &universal.decrease_context_in_diff_view,
                Action::ChangeContext(-1),
            ),
            (
                &universal.toggle_whitespace_in_diff_view,
                Action::ToggleWhitespace,
            ),
            (
                &universal.toggle_generated_in_diff_view,
                Action::ToggleGenerated,
            ),
            (&universal.next_screen_mode, Action::NextScreenMode),
            (&universal.prev_screen_mode, Action::PrevScreenMode),
        ];
        let jumps = universal_jumps(&self.config.keybinding.universal.jump_to_block);
        (focused, universal.into_iter().chain(jumps).collect())
    }

    /// The keys what has focus takes, those the options bar names first, in the order it names
    /// them.
    fn focused_keys(&self) -> Vec<ViewKey<'_>> {
        let mut focused = if self.command_log.focused {
            self.command_log_keys()
        } else if !self.main_focused {
            self.view_keys(self.view(self.focused))
        } else if let Some(tab) = self.review_page() {
            self.review_page_keys(tab)
        } else if self.shown_merge().is_some() {
            let beneath = self.pane_keys().into_iter();
            (self.merge_keys().into_iter())
                .chain(beneath.map(|(binding, action, _)| (binding, action, None)))
                .collect()
        } else {
            self.pane_keys()
        };
        focused.retain(|(_, action, _)| self.offers(*action));
        focused
    }

    fn command_log_keys(&self) -> Vec<ViewKey<'_>> {
        let universal = &self.config.keybinding.universal;
        [
            (&universal.prev_item, LogMove::Up),
            (&universal.next_item, LogMove::Down),
            (&universal.prev_page, LogMove::PageUp),
            (&universal.next_page, LogMove::PageDown),
            (&universal.goto_top, LogMove::Top),
            (&universal.goto_bottom, LogMove::Bottom),
        ]
        .map(|(binding, to)| (binding, Action::ScrollCommandLog(to), None))
        .into_iter()
        .chain([(&universal.return_, Action::LeaveCommandLog, None)])
        .collect()
    }

    fn merge_keys(&self) -> [ViewKey<'_>; 10] {
        let keys = &self.config.keybinding;
        let universal = &keys.universal;
        [
            (&universal.select, MergeKey::PickHunk, Some("Pick hunk")),
            (
                &keys.main.pick_both_hunks,
                MergeKey::PickBoth,
                Some("Pick both hunks"),
            ),
            (
                &universal.prev_item,
                MergeKey::PrevHunk,
                Some("Previous hunk"),
            ),
            (&universal.next_item, MergeKey::NextHunk, Some("Next hunk")),
            (
                &keys.main.prev_hunk,
                MergeKey::PrevConflict,
                Some("Previous conflict"),
            ),
            (
                &keys.main.next_hunk,
                MergeKey::NextConflict,
                Some("Next conflict"),
            ),
            (&universal.undo, MergeKey::Undo, Some("Undo")),
            (&universal.edit, MergeKey::Edit, Some("Edit file")),
            (&universal.open_file, MergeKey::OpenFile, None),
            (
                &keys.files.open_merge_options,
                MergeKey::Options,
                Some("View merge conflict options"),
            ),
        ]
        .map(|(binding, key, hint)| (binding, Action::Merge(key), hint))
    }

    /// The keys of `tab`, shown in place of a pull request's diff.
    fn review_page_keys(&self, tab: reviews::Tab) -> Vec<ViewKey<'_>> {
        let keys = &self.config.keybinding;
        let universal = &keys.universal;
        let of_comments = [
            (&keys.main.comment, Action::Comment, Some("Reply")),
            (&universal.go_into, Action::GoToComment, Some("Go to lines")),
            (
                &universal.remove,
                Action::DeleteComment,
                Some("Delete comment"),
            ),
        ];
        of_comments
            .into_iter()
            .filter(|_| tab == reviews::Tab::Comments)
            .chain([
                (&universal.next_tab, Action::NextTab, Some("Next tab")),
                (&universal.prev_tab, Action::PrevTab, None),
                (
                    &keys.branches.submit_review,
                    Action::SubmitReview,
                    Some("Submit review"),
                ),
                (
                    &keys.branches.merge_pull_request,
                    Action::MergePullRequest,
                    Some("Merge"),
                ),
                (
                    &keys.branches.open_pull_request_in_browser,
                    Action::OpenPullRequest,
                    Some("Open in browser"),
                ),
            ])
            .collect()
    }

    /// The keys of a focused diff pane.
    fn pane_keys(&self) -> Vec<ViewKey<'_>> {
        let keys = &self.config.keybinding;
        let universal = &keys.universal;
        let pane = self.pane(self.focused_pane);
        let selects = pane.selection.is_some();
        let of_files = self.diffs_files();
        let of_patch = self.patch_source(PaneId::Main).is_some();
        let of_commits = self.shows_commit_diff();
        let has_entities = selection::has_entities(&pane.select_rows());
        let has_consumers = has_entities
            && (pane.shown.as_ref())
                .and_then(|shown| shown.diff.request.renderer)
                .and_then(|renderer| self.config.git.diff_renderers.get(renderer))
                .is_some_and(|renderer| !renderer.consumers_command.trim().is_empty());
        let named = |action, is_named: bool| is_named.then(|| self.describe(action)).flatten();

        let mut pane_keys = vec![(
            &universal.toggle_panel,
            Action::TogglePanel,
            (self.shows(PaneId::Secondary)).then_some("Switch diff pane"),
        )];
        if self.is_reviewing() {
            pane_keys.push((
                &universal.go_into,
                Action::ReadComments,
                selects.then_some("Read comments"),
            ));
            if self.view(self.focused) == View::ReviewFiles {
                pane_keys.push((
                    &universal.select,
                    Action::ToggleFileViewed,
                    Some("Toggle viewed"),
                ));
            }
            pane_keys.extend([
                (
                    &keys.main.comment,
                    Action::Comment,
                    selects.then_some("Comment"),
                ),
                (
                    &universal.remove,
                    Action::DeleteComment,
                    selects.then_some("Delete comment"),
                ),
            ]);
        }
        pane_keys.push((
            &keys.main.toggle_select_hunk,
            Action::Select(Move::ToggleHunk),
            self.select_mode_hint(),
        ));
        if self.is_reviewing() {
            pane_keys.extend([
                (
                    &keys.branches.submit_review,
                    Action::SubmitReview,
                    selects.then_some("Submit review"),
                ),
                (
                    &keys.branches.merge_pull_request,
                    Action::MergePullRequest,
                    None,
                ),
            ]);
        }
        if self.view(self.focused) != View::ReviewFiles {
            pane_keys.push((
                &universal.select,
                Action::Stage,
                named(Action::Stage, of_files || of_patch),
            ));
        }
        if of_files || of_patch || of_commits {
            // In the staged pane it does what staging's key does.
            let discards = self.focused_pane == PaneId::Main;
            pane_keys.push((
                &universal.remove,
                Action::DiscardLines,
                named(Action::DiscardLines, discards),
            ));
        }
        pane_keys.extend([
            (
                &keys.main.stage_entity,
                Action::StageEntity,
                named(Action::StageEntity, of_files && has_entities),
            ),
            (
                &keys.main.stage_change_unit,
                Action::StageChangeUnit,
                named(Action::StageChangeUnit, of_files && has_entities),
            ),
            (
                &keys.main.show_consumers,
                Action::ShowConsumers,
                has_consumers.then_some("Show consumers"),
            ),
        ]);
        if !self.is_reviewing() {
            pane_keys.push((
                &keys.main.comment,
                Action::Comment,
                Some("Comment to agent"),
            ));
        }
        pane_keys.push((&universal.edit, Action::EditLine, None));
        pane_keys.extend(
            [
                (&keys.main.prev_hunk, Move::PrevHunk),
                (&keys.main.next_hunk, Move::NextHunk),
                (&keys.main.prev_file, Move::PrevFile),
                (&keys.main.next_file, Move::NextFile),
                (&universal.toggle_range_select, Move::ToggleRange),
                (&universal.range_select_up, Move::ExtendUp),
                (&universal.range_select_down, Move::ExtendDown),
            ]
            .map(|(binding, to)| (binding, Action::Select(to), None)),
        );
        if of_files {
            // As in lazygit, the files' diff commits as the files panel does.
            let commit_keys = self.commit_keys();
            pane_keys.extend(commit_keys.map(|(binding, action, _)| (binding, action, None)));
        }
        if self.review_tab().is_some() {
            pane_keys.extend([
                (&universal.next_tab, Action::NextTab, None),
                (&universal.prev_tab, Action::PrevTab, None),
            ]);
        }
        if of_commits {
            pane_keys.push((
                &keys.commits.open_pull_request_in_browser,
                Action::OpenPullRequestAtLine,
                None,
            ));
        }
        pane_keys
    }

    /// Whether the key of `action` is for it: with a rebase or merge under way, the one that merges
    /// a pull request is for the options of that.
    fn offers(&self, action: Action) -> bool {
        action != Action::MergePullRequest || self.operation.is_none()
    }

    /// What the keybindings menu calls `action` where focus is now.
    pub fn describe(&self, action: Action) -> Option<&'static str> {
        let staged = self.focused_pane == PaneId::Secondary;
        match action {
            Action::Return
            | Action::CloseRemote
            | Action::CloseBranchCommits
            | Action::CloseFiles => self.escape_hint().or(action.description()),
            Action::Stage if self.patch_source(PaneId::Main).is_some() => {
                Some("Toggle lines in patch")
            }
            Action::Stage | Action::DiscardLines if staged => Some("Unstage"),
            Action::DiscardLines if !self.diffs_files() => Some("Remove lines from commit"),
            Action::StageEntity if staged => Some("Unstage entity"),
            Action::StageChangeUnit if staged => Some("Unstage change unit"),
            Action::ToggleTreeView => match self.next_layout() {
                Some(Layout::Tree) => Some("Show file tree"),
                Some(Layout::Flat) => Some("Show flat list"),
                Some(Layout::Ordered) => Some("Show dependency order"),
                None => action.description(),
            },
            Action::StartSearch if self.searched().is_some_and(Searched::is_filtered) => {
                Some("Filter the current view by text")
            }
            _ => action.description(),
        }
    }

    /// lazygit's keybindings menu: the keys of what has focus, the universal ones, and the
    /// moves among them, each section without repeats; picking one does what it does.
    fn open_keybindings_menu(&mut self) {
        let (focused, universal) = self.bindings();
        let (focused_moves, local): (Vec<_>, Vec<_>) = focused
            .into_iter()
            .partition(|(_, action)| action.navigates());
        let (universal_moves, global): (Vec<_>, Vec<_>) = universal
            .into_iter()
            .partition(|(_, action)| action.navigates());
        let navigation = focused_moves.into_iter().chain(universal_moves).collect();
        let mut items = Vec::new();
        for (section, bindings) in [
            ("Local", local),
            ("Global", global),
            ("Navigation", navigation),
        ] {
            let mut described = HashSet::new();
            for (binding, action) in bindings {
                let Some(label) = self.describe(action) else {
                    continue;
                };
                if !described.insert(label) {
                    continue;
                }
                let then = match self.refusal(action) {
                    Some(why) => Chosen::Refused(why.into()),
                    None => Chosen::Act(action),
                };
                items.push(MenuItem {
                    label: label.into(),
                    keys: binding.0.clone(),
                    then,
                    section: Some(section),
                });
            }
        }
        self.open(Popup::Menu(Menu {
            title: "Keybindings".into(),
            items: items.into(),
            left: 0,
            filters_as_typed: true,
        }));
    }

    /// The options bar's names for the keys of what has focus, with their bindings, left out where
    /// they wouldn't do anything, as lazygit leaves out disabled ones.
    pub fn focused_hints(&self) -> Vec<(&'static str, &Keybinding)> {
        if self.command_log.focused {
            return Vec::new();
        }
        let selects_nothing = !self.main_focused && self.list_len(self.focused) == 0;
        let names_escape = !self.main_focused || self.shown_merge().is_none();
        self.focused_keys()
            .into_iter()
            .filter_map(|(binding, action, hint)| Some((hint?, binding, action)))
            .filter(|(_, _, action)| !(selects_nothing && action.needs_selection()))
            .filter(|(_, _, action)| self.refusal(*action).is_none())
            .map(|(hint, binding, _)| (hint, binding))
            .chain(
                self.escape_hint()
                    .filter(|_| names_escape)
                    .map(|hint| (hint, &self.config.keybinding.universal.return_)),
            )
            .collect()
    }

    /// What escape does in the focused side panel or diff pane, as lazygit's `EscapeDescription`.
    pub fn escape_hint(&self) -> Option<&'static str> {
        const DISMISS_RANGE: &str = "Dismiss range select";
        if self.main_focused {
            let selection = self.pane(self.focused_pane).selection;
            let selection = selection.filter(|_| self.review_page().is_none());
            return Some(match selection.map(|selection| selection.mode) {
                Some(selection::Mode::Range { .. }) => DISMISS_RANGE,
                Some(selection::Mode::Hunk {
                    user_enabled: true, ..
                }) => "Select line-by-line",
                _ => "Exit back to side panel",
            });
        }
        if self
            .list(self.focused)
            .is_some_and(|list| list.range.is_some())
        {
            return Some(DISMISS_RANGE);
        }
        match self.view(self.focused) {
            view if view.is_subview() => Some("Exit subview"),
            _ => match self.mode() {
                Some(Mode::MarkedBase) => Some("Cancel marked base commit"),
                Some(Mode::Copied) => Some("Reset copied commits"),
                None => (!self.parent_repos.is_empty()).then_some("Back to parent repo"),
            },
        }
    }

    /// Whether escape goes back from what `panel` shows to what that was opened from.
    pub fn goes_back(&self, panel: Panel) -> bool {
        let view = self.view(panel);
        let searched = Searched::View(view);
        view.is_subview()
            && self.focused == panel
            && !self.main_focused
            && !self.command_log.focused
            && self.list(panel).is_none_or(|list| list.range.is_none())
            && self.filter(searched).is_none()
            && self.search(searched).is_none()
    }

    /// The keys committing the staged changes take, the first named in the options bar.
    fn commit_keys(&self) -> [ViewKey<'_>; 4] {
        let keys = &self.config.keybinding.files;
        [
            (&keys.commit_changes, Action::CommitChanges, Some("Commit")),
            (
                &keys.commit_changes_without_hook,
                Action::CommitWithoutHooks,
                None,
            ),
            (&keys.amend_last_commit, Action::AmendLastCommit, None),
            (
                &keys.commit_changes_with_editor,
                Action::CommitInEditor,
                None,
            ),
        ]
    }

    /// The keys `view` takes while its panel has focus, those the options bar names first, in
    /// the order it names them.
    fn view_keys(&self, view: View) -> Vec<ViewKey<'_>> {
        let keys = &self.config.keybinding;
        let universal = &keys.universal;
        let mut view_keys = match view {
            View::Status => return Vec::new(),
            View::Files => {
                let mut view_keys = vec![
                    (&universal.select, Action::ToggleStaged, Some("Stage")),
                    (&keys.files.toggle_staged_all, Action::ToggleStagedAll, None),
                ];
                view_keys.extend(self.commit_keys());
                view_keys.extend([
                    (&universal.edit, Action::EditFiles, Some("Edit")),
                    (
                        &keys.files.stash_all_changes,
                        Action::Stash(StashKind::Tracked),
                        Some("Stash"),
                    ),
                    (&keys.files.view_stash_options, Action::StashOptions, None),
                    (&universal.remove, Action::DiscardChanges, Some("Discard")),
                    (
                        &keys.commits.view_reset_options,
                        Action::ResetToUpstream,
                        None,
                    ),
                    (
                        &keys.files.view_reset_options,
                        Action::ResetOptions,
                        Some("Reset"),
                    ),
                    (
                        &keys.files.open_merge_options,
                        Action::MergeOptions,
                        Some("View merge conflict options"),
                    ),
                    (&universal.open_file, Action::OpenFile, None),
                    (&keys.files.toggle_tree_view, Action::ToggleTreeView, None),
                    (&keys.files.collapse_all, Action::CollapseAll, None),
                    (&keys.files.expand_all, Action::ExpandAll, None),
                    (&universal.go_into, Action::ToggleDirectory, None),
                    (&keys.files.fetch, Action::Fetch, None),
                ]);
                view_keys
            }
            View::Worktrees => vec![
                (&universal.new, Action::NewWorktree, Some("New worktree")),
                (&universal.select, Action::SwitchWorktree, Some("Switch")),
                (&universal.remove, Action::RemoveWorktree, Some("Remove")),
                (&universal.go_into, Action::SwitchWorktree, None),
            ],
            View::Submodules => vec![(&universal.go_into, Action::EnterSubmodule, Some("Enter"))],
            View::LocalBranches => vec![
                (&universal.select, Action::CheckoutBranch, Some("Checkout")),
                (&universal.new, Action::NewBranch, Some("New branch")),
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
                (
                    &keys.branches.open_pull_request_in_browser,
                    Action::OpenPullRequest,
                    None,
                ),
                (&universal.go_into, Action::OpenBranchCommits, None),
            ],
            View::Remotes => vec![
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
            ],
            View::RemoteBranches => vec![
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
            ],
            View::BranchCommits => vec![
                (&universal.go_into, Action::OpenCommitFiles, None),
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
                (&universal.return_, Action::CloseBranchCommits, None),
            ],
            View::Tags => vec![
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
            ],
            View::PullRequests => vec![
                (&universal.go_into, Action::Review, Some("Review")),
                (
                    &keys.branches.submit_review,
                    Action::SubmitReview,
                    Some("Submit review"),
                ),
                (
                    &keys.branches.merge_pull_request,
                    Action::MergePullRequest,
                    Some("Merge"),
                ),
                (
                    &keys.branches.open_pull_request_in_browser,
                    Action::OpenPullRequest,
                    Some("Open in browser"),
                ),
            ],
            View::ReviewFiles => vec![
                (
                    &universal.select,
                    Action::ToggleViewed,
                    Some("Toggle viewed"),
                ),
                (
                    &keys.branches.next_unviewed_file,
                    Action::NextUnviewed,
                    Some("Next unviewed"),
                ),
                (
                    &keys.files.toggle_tree_view,
                    Action::ToggleTreeView,
                    self.describe(Action::ToggleTreeView),
                ),
                (
                    &keys.branches.submit_review,
                    Action::SubmitReview,
                    Some("Submit review"),
                ),
                (
                    &keys.branches.merge_pull_request,
                    Action::MergePullRequest,
                    Some("Merge"),
                ),
                (
                    &keys.branches.open_pull_request_in_browser,
                    Action::OpenPullRequest,
                    Some("Open in browser"),
                ),
                (&universal.return_, Action::CloseFiles, None),
                (&keys.files.collapse_all, Action::CollapseAll, None),
                (&keys.files.expand_all, Action::ExpandAll, None),
                (&universal.go_into, Action::ToggleDirectory, None),
            ],
            View::Commits => {
                let mut view_keys = vec![
                    (
                        &keys.commits.squash_down,
                        Action::SquashDown,
                        Some("Squash"),
                    ),
                    (
                        &keys.commits.mark_commit_as_fixup,
                        Action::Fixup,
                        Some("Fixup"),
                    ),
                    (&keys.commits.rename_commit, Action::Reword, Some("Reword")),
                    (&universal.remove, Action::DropCommit, Some("Drop")),
                    (&universal.edit, Action::EditCommit, Some("Edit")),
                    (
                        &keys.commits.amend_to_commit,
                        Action::AmendTo,
                        Some("Amend"),
                    ),
                    (&universal.go_into, Action::OpenCommitFiles, None),
                    (&keys.commits.tag_commit, Action::TagCommit, None),
                    (
                        &keys.commits.open_pull_request_in_browser,
                        Action::OpenPullRequest,
                        None,
                    ),
                    (
                        &keys.commits.rename_commit_with_editor,
                        Action::RewordInEditor,
                        None,
                    ),
                    (
                        &keys.commits.set_fixup_message,
                        Action::SetFixupMessage,
                        None,
                    ),
                    (
                        &keys.commits.create_fixup_commit,
                        Action::CreateFixupCommit,
                        None,
                    ),
                    (
                        &keys.commits.squash_above_commits,
                        Action::SquashAbove,
                        None,
                    ),
                    (&keys.commits.move_down_commit, Action::MoveCommitDown, None),
                    (&keys.commits.move_up_commit, Action::MoveCommitUp, None),
                    (
                        &keys.commits.start_interactive_rebase,
                        Action::QuickStartRebase,
                        None,
                    ),
                    (
                        &keys.commits.mark_commit_as_base_for_rebase,
                        Action::MarkRebaseBase,
                        None,
                    ),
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
                    (&keys.commits.paste_commits, Action::PasteCommits, None),
                    (&keys.commits.revert_commit, Action::RevertCommits, None),
                    (
                        &keys.commits.reset_commit_author,
                        Action::AmendAttribute,
                        None,
                    ),
                    (
                        &keys.commits.reset_cherry_pick,
                        Action::ResetCopiedCommits,
                        None,
                    ),
                ];
                // As lazygit, the key picks a todo while rebasing, and pulls otherwise.
                if self.operation.is_some() {
                    view_keys.push((&keys.commits.pick_commit, Action::PickCommit, None));
                }
                view_keys
            }
            View::CommitFiles => vec![
                (
                    &keys.commit_files.checkout_commit_file,
                    Action::CheckoutCommitFile,
                    Some("Checkout"),
                ),
                (
                    &universal.remove,
                    Action::DiscardCommitFiles,
                    Some("Discard"),
                ),
                (&universal.edit, Action::EditFiles, Some("Edit")),
                (
                    &universal.select,
                    Action::TogglePatchFile,
                    Some("Toggle file included in patch"),
                ),
                (
                    &keys.files.toggle_tree_view,
                    Action::ToggleTreeView,
                    (self.config.git.file_orderer())
                        .and_then(|_| self.describe(Action::ToggleTreeView)),
                ),
                (&universal.open_file, Action::OpenFile, None),
                (&universal.return_, Action::CloseFiles, None),
                (&keys.files.collapse_all, Action::CollapseAll, None),
                (&keys.files.expand_all, Action::ExpandAll, None),
                (&universal.go_into, Action::ToggleDirectory, None),
                (&keys.files.toggle_staged_all, Action::TogglePatchAll, None),
            ],
            View::Reflog => vec![
                (
                    &universal.select,
                    Action::CheckoutReflogCommit,
                    Some("Checkout"),
                ),
                (&universal.go_into, Action::OpenCommitFiles, None),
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
            ],
            View::Stash => vec![
                (&universal.select, Action::StashApply, Some("Apply")),
                (&keys.stash.pop_stash, Action::StashPop, Some("Pop")),
                (&universal.remove, Action::StashDrop, Some("Drop")),
                (&keys.stash.rename_stash, Action::StashRename, None),
                (&universal.go_into, Action::OpenCommitFiles, None),
            ],
        };
        if view.selects_ranges() {
            view_keys.extend([
                (
                    &universal.toggle_range_select,
                    Action::Select(Move::ToggleRange),
                    None,
                ),
                (
                    &universal.range_select_up,
                    Action::Select(Move::ExtendUp),
                    None,
                ),
                (
                    &universal.range_select_down,
                    Action::Select(Move::ExtendDown),
                    None,
                ),
            ]);
        }
        if view.switches_tabs() {
            view_keys.extend([
                (&universal.next_tab, Action::NextTab, None),
                (&universal.prev_tab, Action::PrevTab, None),
            ]);
        }
        view_keys
    }

    /// Why `action` can't be done to what is selected, which leaves its key out of the options
    /// bar.
    pub fn refusal(&self, action: Action) -> Option<&'static str> {
        let acts_on_one = matches!(
            action,
            Action::Reword
                | Action::RewordInEditor
                | Action::AmendTo
                | Action::OpenCommitFiles
                | Action::CheckoutCommitFile
                | Action::OpenFile
                | Action::TagCommit
                | Action::SetFixupMessage
                | Action::CreateFixupCommit
                | Action::ToggleDirectory
                | Action::MergeOptions
                | Action::ResetToSelected
                | Action::MarkRebaseBase
                | Action::UpstreamOptions
                | Action::SetAsUpstream
                | Action::CheckoutBranch
                | Action::NewBranch
                | Action::RenameBranch
                | Action::RebaseOntoBranch
                | Action::MergeIntoCurrentBranch
                | Action::OpenBranchCommits
                | Action::CreatePullRequest
                | Action::PullRequestOptions
                | Action::CopyPullRequestUrl
        ) || action == Action::OpenPullRequest
            && matches!(
                self.view(self.focused),
                View::LocalBranches | View::PullRequests
            );
        if acts_on_one
            && !self.main_focused
            && self
                .list(self.focused)
                .is_some_and(ListState::selects_several)
        {
            return Some("Action does not support range selection, please select a single item");
        }
        // It would overwrite the files hidden too.
        if action == Action::CheckoutCommitFile
            && self.selected_commit_file().is_none()
            && self
                .tree(View::CommitFiles)
                .is_some_and(|(tree, _)| tree.hides_files())
        {
            return Some("A directory can't be checked out while its files are filtered");
        }
        match action {
            Action::SquashDown
            | Action::Fixup
            | Action::EditCommit
            | Action::DropCommit
            | Action::PickCommit => (self.commit_rules()).edit(
                &self.commits.listed.list.selected_range(),
                rebase_command(action),
            ),
            Action::Reword | Action::RewordInEditor => self
                .commit_rules()
                .reword(self.commits.listed.list.selected),
            Action::AmendTo => self.commit_rules().amend(self.commits.listed.list.selected),
            Action::CopyCommits if self.view(self.focused) == View::Commits => {
                (self.commit_rules()).copy(&self.commits.listed.list.selected_range())
            }
            Action::MarkRebaseBase => {
                (self.commit_rules()).mark_base(self.commits.listed.list.selected)
            }
            Action::ResetToSelected if self.view(self.focused) == View::Commits => {
                (self.commit_rules()).reset_to(self.commits.listed.list.selected)
            }
            Action::ResetToUpstream => rules::reset_to_upstream_refusal(self.checked_out_branch()),
            Action::DeleteBranch | Action::FastForward
                if self.view(self.focused) == View::LocalBranches =>
            {
                (self.branches.selected_items().into_iter()).find_map(rules::branch_refusal)
            }
            Action::ResetToSelected | Action::RenameBranch | Action::UpstreamOptions
                if self.view(self.focused) == View::LocalBranches =>
            {
                rules::branch_refusal(self.branches.selected()?)
            }
            Action::SetAsUpstream => match self.checked_out_branch() {
                None => Some(NO_BRANCH_CHECKED_OUT),
                Some(branch) => (!branch.is_real()).then_some(rules::NO_COMMITS_YET),
            },
            Action::DiscardChanges => {
                let nodes = self.selected_nodes();
                let files: Vec<&File> = nodes.iter().flat_map(|node| node.files()).collect();
                self.nested().discard_refusal(&files)
            }
            Action::DiscardCommitFiles => {
                let commit_files = self.commit_files.as_ref()?;
                (self.commit_rules()).take_from(&commit_files.hash, commit_files.can_rebase)
            }
            Action::DiscardLines if !self.diffs_files() => match self.patch_source(PaneId::Main) {
                Some(source) => (self.commit_rules()).take_from(&source.commit, source.can_rebase),
                None => Some("Changes cannot be discarded from a multiselection of commits"),
            },
            Action::EditFiles if self.list_len(self.focused) > 0 => self
                .selected_files()
                .is_empty()
                .then_some("Cannot edit directories: you can only edit individual files"),
            Action::MergeOptions => self
                .selected_conflict()
                .is_none()
                .then_some("The selected file has no merge conflicts"),
            Action::RebaseOntoBranch => {
                let is_local = self.view(self.focused) == View::LocalBranches;
                let branch = self.branches.selected().filter(|_| is_local);
                rules::rebase_onto_refusal(self.operation, branch)
            }
            Action::ReadComments => self
                .threads_under_review()
                .iter()
                .all(|thread| thread.is_outdated)
                .then_some(NO_COMMENTS),
            Action::GoToComment | Action::Comment
                if self.review_page() == Some(reviews::Tab::Comments) =>
            {
                match self.reviews.selected_item() {
                    None => Some(NO_COMMENTS),
                    Some(reviews::Item::Remark(_)) if action == Action::Comment => {
                        Some("Only comments on the diff can be replied to here")
                    }
                    Some(reviews::Item::Remark(_)) => Some("This is not on a line of the diff"),
                    Some(reviews::Item::Thread(thread)) => (action == Action::GoToComment
                        && thread.is_outdated)
                        .then_some("Its lines have changed since, so the diff no longer has them"),
                }
            }
            Action::DeleteComment => self
                .selected_pending_comments()
                .is_empty()
                .then_some("There is no pending comment here"),
            Action::OpenPullRequest => self
                .pull_request_to_open()
                .is_none()
                .then_some(NO_PULL_REQUEST),
            Action::OpenPullRequestAtLine => {
                let Some(diff) = self.pull_request_diff() else {
                    return Some(NO_PULL_REQUEST);
                };
                if diff.spans_branches {
                    Some("These commits are not all in the same pull request")
                } else if self.pull_requests.of(diff.branch).is_none() {
                    Some(NO_PULL_REQUEST)
                } else if diff
                    .commits
                    .iter()
                    .all(|commit| commit.status == CommitStatus::Pushed)
                {
                    None
                } else if let [_] = diff.commits {
                    Some("This commit is not part of the pull request")
                } else {
                    Some("Not all of these commits are part of the pull request")
                }
            }
            Action::MergeIntoCurrentBranch if self.view(self.focused) != View::RemoteBranches => {
                rules::merge_refusal(self.branches.selected()?)
            }
            _ => None,
        }
    }

    fn act(&mut self, action: Action) -> Vec<Effect> {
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
        match action {
            Action::Quit => return self.leave(Leaving::Quit),
            Action::PrevItem | Action::NextItem | Action::Select(Move::Top | Move::Bottom)
                if self.main_focused && self.review_page() == Some(reviews::Tab::Comments) =>
            {
                let selected = self.reviews.item_index();
                self.select_review_item(match action {
                    Action::PrevItem => selected.saturating_sub(1),
                    Action::NextItem => selected + 1,
                    Action::Select(Move::Top) => 0,
                    _ => usize::MAX,
                });
            }
            Action::PrevItem | Action::NextItem | Action::Select(_)
                if self.main_focused && self.review_page().is_some() =>
            {
                let page = self.page(PaneId::Main);
                let scroll = match action {
                    Action::PrevItem => Scroll::Up(1),
                    Action::NextItem => Scroll::Down(1),
                    Action::Select(Move::PrevPage) => Scroll::Up(page),
                    Action::Select(Move::NextPage) => Scroll::Down(page),
                    Action::Select(Move::Top) => Scroll::Up(usize::MAX),
                    Action::Select(Move::Bottom) => Scroll::Down(usize::MAX),
                    _ => return vec![],
                };
                return self.scroll(PaneId::Main, scroll);
            }
            // Until a diff pane has a line to select, its items are its lines.
            // A diff with nothing to select is scrolled instead.
            Action::PrevItem | Action::NextItem if self.main_focused => {
                let down = action == Action::NextItem;
                return match self.pane(self.focused_pane).selection {
                    Some(_) => self.step_through_diff(down),
                    None if down => self.scroll(self.focused_pane, Scroll::Down(1)),
                    None => self.scroll(self.focused_pane, Scroll::Up(1)),
                };
            }
            Action::Select(to) if !self.main_focused => {
                let bottom = self.bottom_row();
                let scroll_off = self.config.gui.scroll_off();
                return self.focus_side_panel_at(self.focused, |list, len, height| match to {
                    Move::ToggleRange => list.toggle_range(),
                    Move::ExtendUp => list.extend(false, len, height, scroll_off),
                    Move::ExtendDown => list.extend(true, len, height, scroll_off),
                    Move::PrevPage => list.page(false, len, height),
                    Move::NextPage => list.page(true, len, height),
                    Move::Top => list.select(0, len, height),
                    Move::Bottom => list.select(bottom, len, height),
                    _ => {}
                });
            }
            Action::Select(to) => return self.select_in_pane(to),
            Action::Stage => return self.stage(),
            Action::ToggleStaged => return self.toggle_staged(&self.selected_nodes()),
            Action::ToggleStagedAll => return self.toggle_staged(&[self.files.root()]),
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
            Action::PrevItem | Action::NextItem => {
                let scroll_off = self.config.gui.scroll_off();
                return self.focus_side_panel_at(self.focused, |list, len, height| {
                    list.step(action == Action::NextItem, len, height, scroll_off);
                });
            }
            Action::PrevBlock | Action::NextBlock => {
                let forward = action == Action::NextBlock;
                return self.focus_side_panel(cycle(&Panel::ALL, self.focused, forward));
            }
            // As lazygit, only from the panel itself: from the main view, it goes back to it.
            Action::JumpToBlock(panel)
                if panel == self.focused
                    && !self.main_focused
                    && self.config.gui.switch_tabs_with_panel_jump_keys
                    && self.view(panel).switches_tabs() =>
            {
                return self.act(Action::NextTab);
            }
            Action::JumpToBlock(panel) => return self.focus_side_panel(panel),
            Action::FocusMainView => return self.focus_pane(self.main_view_pane()),
            Action::Review => {
                self.reviews.open_files(self.commit_tree_options());
                return self.show_in_order(View::ReviewFiles);
            }
            Action::ToggleViewed => return self.toggle_viewed(),
            Action::ToggleFileViewed => return self.toggle_file_viewed(),
            Action::NextUnviewed => return self.select_next_unviewed(),
            Action::TogglePanel => self.switch_pane(),
            // As lazygit, escape ends a range before it leaves.
            Action::Return | Action::CloseBranchCommits | Action::CloseFiles
                if !self.main_focused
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
            Action::Return if !self.main_focused && self.mode().is_some() => self.reset_mode(),
            // As lazygit, escape in a submodule goes back to the repository it was entered from.
            Action::Return if !self.main_focused => {
                if let Some(parent) = self.parent_repos.last() {
                    return self.leave(Leaving::Open(Opening {
                        path: parent.clone(),
                        going: Going::Back,
                        open_on: None,
                    }));
                }
            }
            Action::Return if self.review_page().is_some() => return self.leave_main(),
            Action::Return => {
                let pane = self.pane_mut(self.focused_pane);
                match pane.selection.and_then(selection::escape) {
                    Some(selection) => pane.selection = Some(selection),
                    None => return self.leave_main(),
                }
            }
            Action::CycleDiffRenderers => return self.cycle_renderers(1),
            // As the fork's `ContextLinesController` and `ToggleWhitespaceAction`: the diffs
            // render again, keeping their places.
            Action::ChangeContext(by) => {
                let git = &mut self.config.git;
                git.diff_context_size = git.diff_context_size.saturating_add_signed(by);
                let toast = format!("Changed diff context size to {}", git.diff_context_size);
                let mut effects = vec![self.toast(toast, status::Kind::Toast), self.diff_options()];
                effects.extend(self.show_selected_diff());
                return effects;
            }
            Action::ToggleWhitespace => {
                let git = &mut self.config.git;
                git.ignore_whitespace_in_diff_view = !git.ignore_whitespace_in_diff_view;
                let mut effects = vec![self.diff_options()];
                effects.extend(self.show_selected_diff());
                return effects;
            }
            Action::ToggleGenerated => return self.toggle_generated(),
            Action::NextScreenMode | Action::PrevScreenMode => {
                self.screen_mode = if action == Action::NextScreenMode {
                    self.screen_mode.next()
                } else {
                    self.screen_mode.previous()
                };
                return self.relaid_out();
            }
            Action::CycleDiffRenderersReverse => {
                let renderers = self.config.git.diff_renderers.len();
                return self.cycle_renderers(renderers.saturating_sub(1));
            }
            Action::ScrollUpMain | Action::ScrollDownMain => {
                let rows = self.config.gui.scroll_height;
                let scroll = if action == Action::ScrollDownMain {
                    Scroll::Down(rows)
                } else {
                    Scroll::Up(rows)
                };
                return self.scroll(self.scrolled_pane(), scroll);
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
            Action::CheckoutCommitFile => {
                if let Some(commit_files) = &self.commit_files
                    && let Some(row) = commit_files.files.rows().get(commit_files.list.selected)
                {
                    return self.send_change(Change::Discard {
                        op: DiscardOp::Checkout {
                            hash: commit_files.hash.clone(),
                            path: row.node.path().to_owned(),
                        },
                        accepted: Vec::new(),
                    });
                }
            }
            Action::DiscardCommitFiles => self.confirm_discarding_commit_files(),
            Action::EditFiles if self.list_len(self.focused) > 0 => {
                let paths = self
                    .selected_files()
                    .into_iter()
                    .map(|file| file.path.to_string())
                    .collect();
                return vec![Effect::Edit {
                    paths,
                    line: None,
                    diff: self.diff_of_files(),
                }];
            }
            Action::EditFiles => {}
            Action::OpenFile => {
                if let Some(node) = self.focused_node() {
                    return vec![Effect::OpenFile {
                        path: node.path().to_string(),
                        diff: self.diff_of_files(),
                    }];
                }
            }
            Action::EditLine => return self.edit_line(),
            Action::PatchOptions => return self.open_patch_options(),
            Action::ToggleDirectory => {
                let height = self.panel_height(self.focused);
                if let Some((tree, list)) = self.tree_mut(self.view(self.focused)) {
                    tree.toggle_collapsed(list.selected);
                    list.scroll_to_selection(tree.rows().len(), height);
                }
            }
            Action::CollapseAll => return self.change_tree(FileTree::collapse_all),
            Action::ExpandAll => return self.change_tree(FileTree::expand_all),
            Action::ToggleTreeView => return self.change_layout(),
            Action::Refresh => return self.refresh_asked_for(),
            Action::CommitChanges => return self.commit(Commit::Message { skip_hooks: false }),
            Action::CommitWithoutHooks => return self.commit(Commit::Message { skip_hooks: true }),
            Action::CommitInEditor => return self.commit(Commit::InEditor),
            Action::AmendLastCommit if self.config.gui.skip_amend_warning => {
                return self.commit(Commit::Amend);
            }
            Action::AmendLastCommit => {
                self.confirm(
                    "Amend last commit",
                    "Are you sure you want to amend last commit? Afterwards, you can \
                     change the commit message from the commits panel.",
                    Confirmed::Do(Task::Commit(Commit::Amend)),
                );
            }
            Action::OpenCommitFiles => {
                let panel = self.focused;
                if let Some(hash) = self.selected_hash(self.view(panel)) {
                    let hash = hash.to_owned();
                    return vec![self.load_files(hash, FilesFor::Open(panel))];
                }
            }
            Action::CloseFiles => {
                if self.view(self.focused) == View::ReviewFiles {
                    self.reviews.close_files();
                } else {
                    self.commit_files = None;
                }
                return self.show_selected_diff();
            }
            Action::CheckoutBranch => return self.checkout_selected(),
            Action::CheckoutByName => {
                self.ask("Branch name:", "", Prompted::CheckoutByName);
            }
            Action::CheckoutPrevious => return self.checkout(BranchOp::CheckoutPrevious),
            Action::NewBranch => {
                if let Some(branch) = self.branches.selected() {
                    self.ask(
                        format!("New branch name (branch is off of '{}')", branch.name),
                        "",
                        Prompted::NewBranch {
                            base: branch.revision(),
                        },
                    );
                }
            }
            Action::RenameBranch => {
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
            Action::DeleteBranch => self.offer_branch_deletion(),
            Action::NextTab | Action::PrevTab => return self.switch_tab(action == Action::NextTab),
            Action::SwitchWorktree => match self.worktrees.selected() {
                Some(worktree) if worktree.current => {
                    return self.refuse("You are already in the selected worktree");
                }
                Some(worktree) => {
                    return self.leave(Leaving::Open(Opening {
                        path: worktree.path.clone(),
                        going: Going::Across,
                        open_on: Some(OpenOn::Worktrees),
                    }));
                }
                None => {}
            },
            Action::NewWorktree => {
                self.ask("New worktree for branch", "", Prompted::NewWorktreeBranch);
            }
            Action::RemoveWorktree => match self.worktrees.selected() {
                Some(worktree) if worktree.main => {
                    return self.refuse("You cannot remove the main worktree!");
                }
                Some(worktree) if worktree.current => {
                    return self.refuse("You cannot remove the current worktree!");
                }
                Some(worktree) => {
                    let path = worktree.path.clone();
                    return self.discard(DiscardOp::Worktree(path), Vec::new());
                }
                None => {}
            },
            Action::EnterSubmodule => {
                if let Some(submodule) = self.submodules.selected() {
                    return self.leave(Leaving::Open(Opening {
                        path: submodule.path.clone(),
                        going: Going::Into,
                        open_on: None,
                    }));
                }
            }
            Action::CheckoutReflogCommit => {
                if let Some(entry) = self.reflog.selected() {
                    self.confirm(
                        "Checkout commit",
                        "Are you sure you want to checkout this commit?",
                        Confirmed::CheckoutCommit(entry.hash.clone()),
                    );
                }
            }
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
            Action::AmendTo => {
                let Some(commit) = self.selected_commit() else {
                    return vec![];
                };
                let amend = Commit::AmendTo(commit.hash.clone());
                if self.config.gui.skip_amend_warning {
                    return self.commit(amend);
                }
                self.confirm(
                    "Amend commit",
                    "Are you sure you want to amend this commit with your staged files?",
                    Confirmed::Do(Task::Commit(amend)),
                );
            }
            Action::QuickStartRebase => return self.quick_start_rebase(),
            Action::QueueMenu => return self.open_queue_menu(),
            Action::CommandLogMenu => {
                self.open_menu(
                    "Command log",
                    vec![
                        (
                            "Toggle show/hide command log".to_owned(),
                            Some('t'),
                            Chosen::ToggleCommandLog,
                        ),
                        (
                            "Focus command log".to_owned(),
                            Some('f'),
                            Chosen::FocusCommandLog,
                        ),
                    ],
                );
            }
            Action::ScrollCommandLog(to) => {
                let height = usize::from(self.command_log_height());
                let scroll = match to {
                    LogMove::Up => Scroll::Up(1),
                    LogMove::Down => Scroll::Down(1),
                    LogMove::PageUp => Scroll::Up(height),
                    LogMove::PageDown => Scroll::Down(height),
                    LogMove::Top => Scroll::Up(usize::MAX),
                    LogMove::Bottom => Scroll::Down(usize::MAX),
                };
                self.command_log.scroll(scroll, height);
            }
            Action::LeaveCommandLog => self.leave_command_log(),
            Action::RebaseOptions => match self.operation {
                None => {
                    return self.refuse("You are currently neither rebasing nor merging");
                }
                Some(operation) => {
                    let steps = [
                        ("continue", 'c', OperationStep::Continue),
                        ("abort", 'a', OperationStep::Abort),
                        ("skip", 's', OperationStep::Skip),
                    ];
                    let items = steps
                        .into_iter()
                        .filter(|&(_, _, step)| step != OperationStep::Skip || operation.can_skip())
                        .map(|(label, key, step)| {
                            (label, Some(key), Chosen::Step(operation, step))
                        });
                    let (title, _) = options_titles(operation);
                    self.open_menu(title, items);
                }
            },
            Action::Undo | Action::Redo => return self.confirm_undo(action == Action::Redo),
            Action::NewRemote => {
                self.ask("New remote name:", "", Prompted::NewRemoteName);
            }
            Action::EditRemote => {
                if let Some(remote) = self.remotes.selected() {
                    let name = remote.name.clone();
                    self.ask(
                        format!("Enter updated remote name for {name}:"),
                        name.clone(),
                        Prompted::EditRemoteName { name },
                    );
                }
            }
            Action::RemoveRemote => {
                if let Some(remote) = self.remotes.selected() {
                    self.confirm(
                        "Remove remote",
                        "Are you sure you want to remove remote?",
                        Confirmed::RemoveRemote(remote.name.clone()),
                    );
                }
            }
            Action::FetchRemote => {
                if let Some(remote) = self.remotes.selected() {
                    return self.sync(SyncOp::FetchRemote(remote.name.clone()));
                }
            }
            Action::DeleteRemoteBranches => {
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
            Action::DeleteTag => {
                if let Some(tag) = self.tags.selected() {
                    self.confirm(
                        format!("Delete tag '{}'?", tag.name),
                        "Are you sure you want to delete the local tag?",
                        Confirmed::DeleteTag(tag.name.clone()),
                    );
                }
            }
            Action::PushTag => {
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
                if !self.nested().has_changes_to_stash(kind, self.files.files()) =>
            {
                return self.refuse("You have no files to stash");
            }
            Action::Stash(kind) => {
                self.ask("Stash changes", "", Prompted::Stash(kind));
            }
            Action::StashOptions => {
                let items = [
                    ('a', StashKind::Tracked),
                    ('i', StashKind::KeepIndex),
                    ('U', StashKind::IncludeUntracked),
                    ('p', StashKind::Snapshot),
                ];
                self.open_menu(
                    "Stash options",
                    items.map(|(key, kind)| {
                        let then = Chosen::Act(Action::Stash(kind));
                        (stash_label(kind), Some(key), then)
                    }),
                );
            }
            Action::StashApply | Action::StashPop | Action::StashDrop | Action::StashRename => {
                return self.act_on_stash(action);
            }
            Action::Fetch => return self.sync(SyncOp::Fetch),
            Action::FastForward => {
                let branches: Vec<_> = (self.branches.selected_items().into_iter())
                    .cloned()
                    .collect();
                if !branches.is_empty() {
                    return self.fast_forward(&branches).unwrap_or_default();
                }
            }
            Action::RebaseOntoBranch => {
                let detached = || {
                    let branch = self.branches.selected()?;
                    (branch.detached && self.view(self.focused) == View::LocalBranches)
                        .then(|| ("HEAD".to_owned(), branch.name.clone()))
                };
                return self
                    .selected_ref()
                    .or_else(detached)
                    .map(|(branch, name)| Effect::Core(Command::PlanRebase { branch, name }))
                    .into_iter()
                    .collect();
            }
            Action::MergeIntoCurrentBranch => return self.merge_into_current_branch(),
            Action::UpstreamOptions => {
                let branch = self.branches.selected();
                return branch
                    .map(|branch| Effect::Core(Command::FindBaseBranch(branch.name.clone())))
                    .into_iter()
                    .collect();
            }
            Action::CreatePullRequest => {
                if let Some(branch) = self.branches.selected() {
                    let from = branch.name.clone();
                    return self.create_pull_request(&from, &PullRequestInto::DefaultBranch);
                }
            }
            Action::PullRequestOptions => self.open_pull_request_menu(),
            Action::OpenPullRequest => {
                return self
                    .pull_request_to_open()
                    .map(|pull_request| Effect::OpenLink(pull_request.url.clone()))
                    .into_iter()
                    .collect();
            }
            Action::OpenPullRequestAtLine => {
                return self
                    .pull_request_line_url()
                    .map(Effect::OpenLink)
                    .into_iter()
                    .collect();
            }
            Action::CopyPullRequestUrl => return self.copy_pull_request_url(),
            Action::SetAsUpstream => {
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
            Action::DiscardChanges => self.discard_changes(),
            Action::ResetOptions => self.open_reset_options(),
            Action::ResetToUpstream => {
                if let Some(branch) = self.checked_out_branch()
                    && let Some(upstream) = &branch.upstream
                {
                    let upstream = upstream.clone();
                    self.open_reset_menu(upstream.name(), &upstream.reference);
                }
            }
            Action::ResetToSelected => {
                let commit = self.selected_hash(self.view(self.focused));
                let commit = commit.map(|hash| (hash.to_owned(), short_hash(hash).to_owned()));
                if let Some((reference, name)) = commit.or_else(|| self.selected_ref()) {
                    self.open_reset_menu(&name, &reference);
                }
            }
            Action::AmendAttribute => return self.amend_attribute(),
            // As lazygit, marking it again unmarks it.
            Action::MarkRebaseBase => {
                let selected = self.selected_commit().map(|commit| commit.hash.clone());
                self.marked_base = selected.filter(|hash| self.marked_base.as_ref() != Some(hash));
            }
            Action::CopyCommits => self.copy_commits(),
            Action::PasteCommits => self.paste_commits(),
            Action::ResetCopiedCommits => self.copied = Copied::default(),
            Action::RevertCommits => self.revert_commits(),
            Action::Pull => return self.pull(),
            Action::Push => return self.push(),
        }
        vec![]
    }

    fn switch_pane(&mut self) {
        let other = self.focused_pane.other();
        if self.shows(other) {
            let user_blocks = match self.pane(self.focused_pane).selection {
                Some(Selection {
                    mode:
                        selection::Mode::Hunk {
                            user_enabled: true,
                            blocks,
                        },
                    ..
                }) => Some(blocks),
                _ => None,
            };
            self.focused_pane = other;
            self.establish_selection(other);
            let pane = self.pane_mut(other);
            if let (Some(blocks), Some(selection)) = (user_blocks, pane.selection) {
                pane.selection = Some(selection::carry_hunk_mode(
                    selection,
                    &pane.select_rows(),
                    blocks,
                ));
            }
        }
    }

    fn toggle_patch_files(&mut self, all: bool) -> Vec<Effect> {
        let Some(commit_files) = &self.commit_files else {
            return vec![];
        };
        let mut files = Vec::new();
        if all {
            files.extend(commit_files.files.root().files());
        } else {
            let nodes = self.selected_commit_nodes();
            files.extend(nodes.into_iter().flat_map(Node::files));
        }
        let toggle = PatchToggle {
            source: PatchSource {
                commit: commit_files.hash.clone(),
                can_rebase: commit_files.can_rebase,
            },
            files: files
                .into_iter()
                .map(|file| ToggledFile {
                    path: file.path.to_string(),
                    lines: None,
                })
                .collect(),
        };
        self.toggle_patch(toggle)
    }

    fn checkout_selected(&mut self) -> Vec<Effect> {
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

    fn switch_tab(&mut self, forward: bool) -> Vec<Effect> {
        if self.main_focused {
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
        let mut effects = vec![Effect::Core(Command::RefreshAll)];
        effects.extend(self.reload_reviews_shown());
        effects
    }

    fn reload_reviews_shown(&mut self) -> Vec<Effect> {
        if !self.view(Panel::Branches).is_of_reviews() {
            return vec![];
        }
        self.reviews.want_viewed();
        self.load_reviews()
    }

    /// Loads the open pull requests again, and the comments on the selected one, and what its files
    /// lack, if they are open.
    fn load_reviews(&mut self) -> Vec<Effect> {
        if !self.capabilities.reviews {
            return vec![];
        }
        self.pictures.retry();
        let mut effects = Vec::new();
        if self.reviews.start_loading() {
            self.statuses.start(LOADING_REVIEWS);
            effects.push(Effect::Core(Command::LoadReviews));
        }
        effects.extend(self.load_review_threads());
        effects.extend(self.load_review_files());
        effects
    }

    /// Loads the open pull requests again without saying so, as the user didn't ask for it.
    fn recheck_reviews(&mut self) -> Vec<Effect> {
        if self.reviews.start_listing() {
            vec![Effect::Core(Command::LoadReviews)]
        } else {
            vec![]
        }
    }

    /// Loads what the open files of a pull request lack: the files, or which are viewed.
    fn load_review_files(&mut self) -> Vec<Effect> {
        let files = self.reviews.list_files();
        let viewed = self.reviews.load_viewed();
        files.into_iter().chain(viewed).map(Effect::Core).collect()
    }

    fn review_files_loaded(
        &mut self,
        commits: reviews::Commits,
        files: Result<Vec<File>, String>,
    ) -> Vec<Effect> {
        if let Err(error) = &files {
            self.notice = Some(error.clone());
        }
        self.reviews.files_listed(commits, files.ok());
        self.clamp_list(Panel::Branches);
        if self.is_reviewing() {
            self.show_in_order(View::ReviewFiles)
        } else {
            vec![]
        }
    }

    /// Marks the selected files of the pull request as viewed, and shows the next one to view, or
    /// marks them as not. That shows at once, and is taken back if it can't be sent.
    fn toggle_viewed(&mut self) -> Vec<Effect> {
        let Some((files, review)) = self.reviews.files_in_review() else {
            return vec![];
        };
        let nodes = files.tree.nodes(files.list.selected_range());
        let selected: Vec<_> = nodes.into_iter().flat_map(Node::files).collect();
        let (mark, is_viewed) = match review.toggle_viewed(selected) {
            Ok(marked) => marked,
            Err(refused) => return self.refuse(refused),
        };
        let mut effects = vec![Effect::Core(mark)];
        if is_viewed {
            effects.extend(self.select_next_unviewed());
        }
        effects
    }

    /// Does as `toggle_viewed`, for the file of the diff that the selection is in.
    fn toggle_file_viewed(&mut self) -> Vec<Effect> {
        let height = self.panel_height(self.focused);
        let Some(shown) = &self.main.shown else {
            return vec![];
        };
        // Until the next file's diff shows, pressing the key again would take the mark off the
        // file just viewed.
        if (self.main.pending_request()).is_some_and(|next| !next.same_content(&shown.diff.request))
        {
            return vec![];
        }
        let path = self
            .main
            .selection
            .and_then(|selection| {
                let lines = shown.diff_lines();
                let (path, _) = poorgit_diff::line_to_edit(&lines, selection.cursor)?;
                Some(path.to_owned())
            })
            .unwrap_or_else(|| shown.diff.request.path.to_string());
        let Some((files, review)) = self.reviews.files_in_review() else {
            return vec![];
        };
        let read = files.tree.files().iter().filter(|file| file.path == path);
        let (mark, is_viewed) = match review.toggle_viewed(read.collect()) {
            Ok(marked) => marked,
            Err(refused) => return self.refuse(refused),
        };
        let next = is_viewed.then(|| files.select_unviewed_after(review, &path, height));
        let mut effects = vec![Effect::Core(mark)];
        if let Some(next) = next {
            effects.extend(self.show_unviewed(next));
        }
        effects
    }

    /// Shows the diff of the file to view next, or says that there is none.
    fn show_unviewed(&mut self, next: Result<(), &'static str>) -> Vec<Effect> {
        match next {
            Ok(()) => self.show_selected_diff(),
            Err(none) => vec![self.toast(none.to_owned(), status::Kind::SuccessToast)],
        }
    }

    fn select_next_unviewed(&mut self) -> Vec<Effect> {
        let height = self.panel_height(self.focused);
        let Some((files, review)) = self.reviews.files_in_review() else {
            return vec![];
        };
        let next = files.select_next_unviewed(review, height);
        self.show_unviewed(next)
    }

    fn load_review_threads(&mut self) -> Vec<Effect> {
        let load = self.reviews.load_threads();
        load.into_iter().map(Effect::Core).collect()
    }

    fn reviews_loaded(&mut self, result: Result<Fetched<reviews::Loaded>, String>) -> Vec<Effect> {
        self.statuses.stop(LOADING_REVIEWS);
        let loaded = match result {
            Ok(Fetched::Found(loaded)) => Some(loaded),
            Ok(Fetched::NoRemotes) => {
                self.notice = Some(self.forges.no_remotes());
                None
            }
            Ok(Fetched::AskBase(remotes)) => {
                self.ask_for_github_base_remote(remotes);
                None
            }
            Err(error) => {
                self.notice = Some(error);
                None
            }
        };
        let height = self.panel_height(Panel::Branches);
        let mut effects = Vec::new();
        if self.reviews.loaded(loaded, height) {
            effects.extend(self.load_reviews());
        } else if self.reviews.wait_for_service() {
            effects.push(Effect::WaitForService);
        }
        if self.reviews.close_files_of_others() {
            self.notice = Some("The pull request is no longer among the open ones".into());
        }
        if self.is_reviewing() {
            effects.extend(self.show_selected_diff());
        }
        effects
    }

    /// Asks for a comment on what is selected: for the review of the pull request shown, as a
    /// reply if it is one of its comments, or else for a coding agent.
    fn comment(&mut self) -> Vec<Effect> {
        if self.review_page().is_some() {
            self.reply_to_selected_item();
            vec![]
        } else if self.is_reviewing() {
            self.comment_in_review()
        } else {
            self.comment_to_agent()
        }
    }

    /// Asks for a comment on the selected lines, change unit or entity of the pull request's diff.
    fn comment_in_review(&mut self) -> Vec<Effect> {
        let (Some(selection), Some(shown)) = (self.main.selection, &self.main.shown) else {
            return vec![];
        };
        let Some(review) = self.under_review(&shown.diff.request.source) else {
            return vec![];
        };
        if self.main.selects_unread() {
            return self.refuse(STILL_READING);
        }
        let selected: Vec<_> = shown.selected_lines(selection).collect();
        let place = match reviews::place_of(&selected, selection.selects_blocks()) {
            Ok(place) => place,
            Err(refused) => return self.refuse(refused),
        };
        let pull_request = &review.pull_request;
        let number = pull_request.summary.number;
        let name = [
            self.selected_breadcrumb(PaneId::Main),
            Some(reviews::place_name(&place)),
        ];
        let name: Vec<_> = name.into_iter().flatten().collect();
        self.write(
            format!("Comment on #{number} · {}", name.join(" · ")),
            Written::ReviewComment {
                pull_request: pull_request.clone(),
                place,
            },
        );
        vec![]
    }

    /// Opens a box to type text in, with what was typed in it before if it was closed without
    /// sending it. A comment to an agent goes on wherever it is on now, as the agent's changes
    /// since can have moved its lines.
    fn write(&mut self, title: String, then: Written) {
        let text_box = self.text_box(title, "", then);
        self.popups.show(text_box);
    }

    /// The box that `write` opens, which otherwise starts with `suggested` in it.
    fn text_box(&mut self, title: String, suggested: &str, then: Written) -> Popup {
        let unsent = self.unsent.take_if(|unsent| {
            // Several threads may be on the same lines.
            (unsent.title == title && unsent.then.thread() == then.thread())
                || (unsent.then.is_for_agent() && then.is_for_agent())
        });
        Popup::TextBox(TextBox {
            title,
            input: unsent.map_or_else(|| TextInput::new(suggested, true), |unsent| unsent.input),
            then,
            failed: None,
        })
    }

    /// The review of the pull request whose diff `source` is, if it is the one selected to review.
    /// New commits leave the last diff shown until theirs is drawn.
    fn under_review(&self, source: &Source) -> Option<&Review> {
        let review = self.reviews.review()?;
        (self.is_reviewing() && review.is_diff(source)).then_some(review)
    }

    /// The mark of the comments on each of `rows` of `pane`'s rendering, or `None` unless it is
    /// the diff of a pull request.
    pub fn thread_marks(
        &self,
        pane: PaneId,
        rows: std::ops::Range<usize>,
    ) -> Option<Vec<Option<reviews::Mark>>> {
        let shown = self.pane(pane).shown.as_ref()?;
        let threads = self
            .under_review(&shown.diff.request.source)?
            .threads_at_head();
        let lines = shown.diff_lines();
        let mark = |lines: &Vec<_>| {
            let marks = threads.iter();
            marks
                .filter_map(|thread| reviews::Mark::of(thread, lines))
                .max()
        };
        Some(rows.map(|row| lines.get(row).and_then(mark)).collect())
    }

    /// The threads on the pull request whose diff the main pane shows, if it shows one.
    fn threads_under_review(&self) -> &[Thread] {
        let shown = self.main.shown.as_ref();
        shown
            .and_then(|shown| self.under_review(&shown.diff.request.source))
            .map_or(&[], Review::threads_at_head)
    }

    /// The threads on the selected rows of the pull request's diff, or the one selected in the
    /// comments tab.
    fn selected_threads(&self) -> Vec<&Thread> {
        if self.review_page() == Some(reviews::Tab::Comments) {
            return self.selected_item_thread().into_iter().collect();
        }
        let (Some(selection), Some(shown)) = (self.main.selection, &self.main.shown) else {
            return Vec::new();
        };
        let lines = shown.diff_lines();
        let runs = shown.selected_runs(selection);
        self.threads_under_review()
            .iter()
            .filter(|thread| {
                runs.iter().any(|run| {
                    let selected = lines.get(run.clone()).unwrap_or_default();
                    reviews::rows_of(thread, selected).is_some()
                })
            })
            .collect()
    }

    /// Reads the threads of the pull request's diff, from the top down, starting with the one that
    /// the gutter marks at the selection, or else with the next below it.
    fn read_threads(&mut self) -> Vec<Effect> {
        let Some(pull_request) = self.reviews.list.selected().cloned() else {
            return vec![];
        };
        let (Some(selection), Some(shown)) = (self.main.selection, &self.main.shown) else {
            return vec![];
        };
        let lines = shown.diff_lines();
        let mut threads: Vec<_> = self
            .threads_under_review()
            .iter()
            .filter_map(|thread| Some((reviews::rows_of(thread, &lines)?, thread.clone())))
            .collect();
        let Some(last) = threads.len().checked_sub(1) else {
            return self.refuse(NO_COMMENTS);
        };
        threads.sort_by_key(|(rows, thread)| (rows.end, Reverse(thread.state())));
        let selected = selection.rows();
        let find = |is_it: &dyn Fn(&Range<usize>) -> bool| {
            threads.iter().position(|(rows, _)| is_it(rows))
        };
        let shown = find(&|rows| selected.contains(&(rows.end - 1)))
            .or_else(|| find(&|rows| rows.start < selected.end && selected.start < rows.end))
            .or_else(|| find(&|rows| selected.end <= rows.start))
            .unwrap_or(last);
        let threads: Vec<_> = threads.into_iter().map(|(_, thread)| thread).collect();
        let first = threads[shown].clone();
        self.open(Popup::Threads(ThreadReader {
            pull_request,
            threads,
            shown,
            offset: 0,
            before: self.main.place(),
        }));
        self.select_thread(&first)
    }

    /// Selects item `index` of the comments tab, or the last, and brings it into view.
    fn select_review_item(&mut self, index: usize) {
        self.reviews.select_item(index);
        let rows = view::review_item_rows(self, self.reviews.item_index());
        let page = self.page(PaneId::Main);
        self.reviews.offset = scrolling::scroll_into_view(self.reviews.offset, page, rows);
    }

    /// The thread selected in the comments tab.
    fn selected_item_thread(&self) -> Option<&Thread> {
        match self.reviews.selected_item()? {
            reviews::Item::Thread(thread) => Some(thread),
            reviews::Item::Remark(_) => None,
        }
    }

    fn reply_to_selected_item(&mut self) {
        if let Some(pull_request) = self.reviews.list.selected().cloned()
            && let Some(thread) = self.selected_item_thread().cloned()
        {
            self.reply(ThreadReader {
                pull_request,
                threads: vec![thread],
                shown: 0,
                offset: 0,
                before: self.main.place(),
            });
        }
    }

    /// Asks for a reply to the thread that `reader` shows.
    fn reply(&mut self, reader: ThreadReader) {
        if let Some(thread) = reader.thread() {
            let title = format!(
                "Reply on #{} · {}",
                reader.pull_request.summary.number,
                reviews::place_name(&thread.place)
            );
            self.write(title, Written::Reply(reader));
        }
    }

    fn go_to_selected_item(&mut self) -> Vec<Effect> {
        let Some(thread) = self.selected_item_thread().cloned() else {
            return vec![];
        };
        self.reviews.going_to = Some(thread);
        self.go_to_thread()
    }

    /// Goes to the lines of the thread being gone to, reading more of the diff until it has them.
    fn go_to_thread(&mut self) -> Vec<Effect> {
        let Some(thread) = self.reviews.going_to.take() else {
            return vec![];
        };
        // Until its commits are fetched, the pane shows nothing or the diff of another.
        let shown = self.main.shown.as_ref();
        let shown = shown.filter(|shown| self.under_review(&shown.diff.request.source).is_some());
        let Some(shown) = shown else {
            self.reviews.going_to = Some(thread);
            return vec![];
        };
        if reviews::rows_of(&thread, &shown.diff_lines()).is_some() {
            self.reviews.show_tab(reviews::Tab::Diff);
            return self.select_thread(&thread);
        }
        if shown.done {
            return self.refuse("The diff doesn't show the comment's lines");
        }
        self.reviews.going_to = Some(thread);
        vec![self.main.read_all()]
    }

    /// Selects the rows of the pull request's diff that `thread` is on.
    fn select_thread(&mut self, thread: &Thread) -> Vec<Effect> {
        let shown = self.main.shown.as_ref();
        let Some(rows) = shown.and_then(|shown| reviews::rows_of(thread, &shown.diff_lines()))
        else {
            return vec![];
        };
        self.move_selection(|_, _| {
            if rows.len() == 1 {
                Selection::line(rows.start)
            } else {
                selection::drag(rows.start, rows.end - 1)
            }
        })
    }

    /// The comments of the pending review on the selected rows, each with its thread.
    fn selected_pending_comments(&self) -> Vec<(&Thread, &Comment)> {
        let threads = self.selected_threads().into_iter();
        threads
            .flat_map(|thread| thread.comments.iter().map(move |comment| (thread, comment)))
            .filter(|(_, comment)| comment.is_pending)
            .collect()
    }

    fn delete_selected_comment(&mut self) {
        let Some(pull_request) = self.reviews.list.selected().cloned() else {
            return;
        };
        let comments = self.selected_pending_comments();
        if let [(_, comment)] = comments[..] {
            let comment = comment.clone();
            return self.confirm_deleting_comment(pull_request, comment);
        }
        let items = comments.into_iter().map(|(thread, comment)| {
            let place = reviews::place_name(&thread.place);
            let text = comment.body.lines().next().unwrap_or_default();
            let label = format!("{place}  {text}");
            let then = Chosen::DeleteComment {
                pull_request: pull_request.clone(),
                comment: comment.clone(),
            };
            (label, None, then)
        });
        let items: Vec<_> = items.collect();
        self.open_menu("Delete which pending comment?", items);
    }

    fn confirm_deleting_comment(&mut self, pull_request: Reviewable, comment: Comment) {
        self.confirm(
            "Delete pending comment?",
            comment.body,
            Confirmed::DeleteComment {
                pull_request: Box::new(pull_request),
                id: comment.id,
            },
        );
    }

    fn open_submit_review_menu(&mut self) {
        let Some(selected) = self.reviews.list.selected().cloned() else {
            return;
        };
        let title = format!(
            "Submit review of #{} ({} pending)",
            selected.summary.number, selected.pending
        );
        let items = [
            ("Comment", 'c', Verdict::Comment),
            ("Approve", 'a', Verdict::Approve),
            ("Request changes", 'r', Verdict::RequestChanges),
        ];
        self.open_menu(
            title,
            items.map(|(label, key, verdict)| {
                let then = Chosen::SubmitReview(selected.clone(), verdict);
                (label, Some(key), then)
            }),
        );
    }

    fn load_merges(&mut self) -> Vec<Effect> {
        let Some(selected) = self.reviews.list.selected().cloned() else {
            return vec![];
        };
        self.statuses.start(LOADING_MERGES);
        vec![Effect::Core(Command::LoadMerges(Box::new(selected)))]
    }

    /// Asks which of `merges` to merge `pull_request` by, if there are several, or whether to have
    /// it go into another branch first, if it goes into that of a merged one.
    fn offer_merges(&mut self, pull_request: &Reviewable, merges: Vec<Merge>) {
        let base_merged = merges.first().and_then(|merge| merge.base_merged.clone());
        if let [merge] = &merges[..]
            && base_merged.is_none()
        {
            return self.ask_to_merge(pull_request.clone(), merge.clone());
        }
        let title = merges.first().map(|merge| {
            let merged = merged(pull_request, merge);
            let when = when_ready(merge);
            format!(
                "Merge {merged} into {}{when}",
                self.merged_into(pull_request, merge)
            )
        });
        let change_base = base_merged.map(|MergedBase { into, .. }| {
            let label = format!("Change its base to {into}");
            let then = Chosen::ChangeBase(pull_request.clone(), into);
            (label, Some('b'), then)
        });
        let ways = merges.into_iter().map(|merge| {
            let (label, key) = match merge.method {
                MergeMethod::Queue => ("Add to the merge queue", 'q'),
                MergeMethod::Merge => ("Create a merge commit", 'm'),
                MergeMethod::Squash => ("Squash and merge", 's'),
                MergeMethod::Rebase => ("Rebase and merge", 'r'),
            };
            let then = Chosen::MergePullRequest(pull_request.clone(), merge);
            (label.to_owned(), Some(key), then)
        });
        let items: Vec<_> = change_base.into_iter().chain(ways).collect();
        self.open_menu(title.unwrap_or_default(), items);
    }

    /// The branch that `merge` brings `pull_request` into, and whose it is if it is that of
    /// another one, open or merged.
    fn merged_into(&self, pull_request: &Reviewable, merge: &Merge) -> String {
        let base = &merge.base;
        if let Some(MergedBase { number, .. }) = &merge.base_merged {
            return format!("{base} (the branch of #{number}, already merged)");
        }
        let based_on = self
            .lowest_merged(pull_request, merge)
            .filter(|lowest| lowest.base_ref_name == *base)
            .and_then(|lowest| lowest.based_on);
        match based_on {
            Some(number) => format!("{base} (the branch of #{number})"),
            None => base.clone(),
        }
    }

    /// The first that `merge` merges with `pull_request`, as it was listed, if it is listed.
    fn lowest_merged<'a>(
        &'a self,
        pull_request: &'a Reviewable,
        merge: &Merge,
    ) -> Option<&'a Reviewable> {
        let lowest = merge.numbers(pull_request).first().copied();
        std::iter::once(pull_request)
            .chain(&self.reviews.list.items)
            .find(|it| Some(it.summary.number) == lowest)
    }

    /// Asks for the message of the commit that `merge` makes, or for a yes if it makes none.
    fn ask_to_merge(&mut self, pull_request: Reviewable, merge: Merge) {
        let merged = merged(&pull_request, &merge);
        let base = self.merged_into(&pull_request, &merge);
        let what = match merge.method {
            MergeMethod::Merge => format!("Merge {merged} into {base}"),
            MergeMethod::Squash => format!("Squash {merged} into {base}"),
            MergeMethod::Rebase => format!("Rebase {merged} onto {base}"),
            MergeMethod::Queue => format!("Add {merged} to the merge queue of {base}"),
        };
        // Those that `base` requires have passed, unless it merges only once they have.
        let checks = (pull_request.summary.checks)
            .filter(|checks| *checks != Checks::Success)
            .map(|checks| branches::checks_presentation(checks, &self.theme.palette))
            .map(|(icon, words, _)| format!(" · {icon} {words}"))
            .unwrap_or_default();
        let title = format!("{what}{}{checks}", when_ready(&merge));
        let popup = match &merge.message {
            Some(message) => {
                let suggested = format!("{}\n\n{}", message.headline, message.body);
                let then = Written::Merge {
                    pull_request,
                    merge,
                };
                self.text_box(title, suggested.trim_end(), then)
            }
            None => Popup::Confirm {
                title,
                prompt: merge_prompt(&pull_request, &merge),
                offset: 0,
                then: Confirmed::SendReview(Box::new(ReviewRequest {
                    pull_request,
                    change: ReviewChange::Merge(merge),
                })),
            },
        };
        self.open(popup);
    }

    fn ask_to_turn_off_auto_merge(&mut self, pull_request: Reviewable, auto_merge: AutoMerge) {
        let numbers = listed(&auto_merge.covers);
        let prompt = match &auto_merge.covers[..] {
            [_] => format!("GitHub will no longer merge {numbers} once it is ready."),
            _ => format!("GitHub will no longer merge {numbers} once they are all ready."),
        };
        self.confirm(
            format!("Turn off auto-merge of {numbers}"),
            prompt,
            Confirmed::SendReview(Box::new(ReviewRequest {
                pull_request,
                change: ReviewChange::TurnOffAutoMerge(auto_merge),
            })),
        );
    }

    fn reviewed(&mut self, request: &ReviewRequest, result: Result<(), String>) -> Vec<Effect> {
        self.statuses.stop(SENDING);
        let written = self
            .sending_reviews
            .iter()
            .position(|(sent, _)| sent == request)
            .map(|index| self.sending_reviews.remove(index).1);
        if let Err(error) = result {
            if let Some(written) = written {
                self.open(Popup::TextBox(TextBox {
                    failed: Some(error),
                    ..written
                }));
            } else {
                self.alert(error);
            }
            return vec![];
        }
        let number = request.pull_request.summary.number;
        let toast = match &request.change {
            ReviewChange::Comment { .. } | ReviewChange::Reply { .. } => {
                format!("Added to your pending review of #{number}")
            }
            ReviewChange::Submit { verdict, .. } => match verdict {
                Verdict::Comment => format!("Reviewed #{number}"),
                Verdict::Approve => format!("Approved #{number}"),
                Verdict::RequestChanges => format!("Requested changes to #{number}"),
            },
            ReviewChange::Merge(merge) => {
                let numbers = listed(&merge.numbers(&request.pull_request));
                let base = &merge.base;
                match (merge.method, merge.when_ready) {
                    (MergeMethod::Queue, true) => {
                        format!("{numbers} will join the merge queue of {base} when ready")
                    }
                    (MergeMethod::Queue, false) => {
                        format!("Added {numbers} to the merge queue of {base}")
                    }
                    (_, true) => format!("{numbers} will merge into {base} when ready"),
                    (_, false) => format!("Merged {numbers} into {base}"),
                }
            }
            ReviewChange::TurnOffAutoMerge(auto_merge) => {
                format!("Turned off auto-merge of {}", listed(&auto_merge.covers))
            }
            ReviewChange::ChangeBase(base) => format!("#{number} goes into {base} now"),
        };
        let mut effects = Vec::new();
        if let ReviewChange::Merge(merge) = &request.change
            && merge.is_immediate()
        {
            let pull_request = &request.pull_request;
            let merged = merge.numbers(pull_request);
            self.reviews.await_retargeting(pull_request, &merged);
            // Before the list loads without it, which would close them as if someone else merged
            // it.
            if self.reviews.close_files_of(&pull_request.id) {
                effects.extend(self.show_selected_diff());
            }
        }
        // The newest status shows, so the toast comes after the one for loading.
        effects.extend(self.load_reviews());
        effects.push(self.toast(toast, status::Kind::Toast));
        effects
    }

    fn open_fixup_menu(&mut self) {
        if let Some(commit) = self.selected_commit() {
            let hash = commit.hash.clone();
            self.open_menu(
                "Create fixup commit",
                vec![
                    (
                        "fixup! commit",
                        Some('f'),
                        Chosen::Do(Task::Commit(Commit::Fixup(hash.clone()))),
                    ),
                    (
                        "amend! commit with changes",
                        Some('a'),
                        Chosen::Do(Task::Commit(Commit::AmendOf(hash.clone()))),
                    ),
                    (
                        "amend! commit without changes (pure reword)",
                        Some('r'),
                        Chosen::EditMessage {
                            hash,
                            then: MessageFor::Amend {
                                with_changes: false,
                            },
                        },
                    ),
                ],
            );
        }
    }

    fn quick_start_rebase(&mut self) -> Vec<Effect> {
        if let Some(refused) = self.commit_rules().rebase() {
            return self.refuse(refused);
        }
        let Some(refused) = self.commit_rules().rebase_branch() else {
            return self.start_rebase(RebaseOp::EditBranch);
        };
        let edit = &self.config.keybinding.universal.edit;
        let edit_key = edit.first().map(ToString::to_string).unwrap_or_default();
        self.refuse(format!(
            "{refused} You can start an interactive rebase from a specific commit by selecting \
             the commit and pressing `{edit_key}`."
        ))
    }

    fn confirm_undo(&mut self, redo: bool) -> Vec<Effect> {
        if let Some(refused) = self.commit_rules().undo(redo) {
            return self.refuse(refused);
        }
        let planned = if redo {
            undo::redo(&self.reflog.items)
        } else {
            undo::undo(&self.reflog.items)
        };
        if let Some(step) = planned {
            let prompt = match &step {
                undo::Step::SoftReset(to) => {
                    format!(
                        "Are you sure you want to soft reset to '{}'?",
                        short_hash(to)
                    )
                }
                undo::Step::HardReset(to) => format!(
                    "Are you sure you want to hard reset to '{}'? An auto-stash will be \
                     performed if necessary.",
                    short_hash(to)
                ),
                undo::Step::ResetBack(to) => format!(
                    "Are you sure you want to reset to '{}'? Uncommitted changes are kept.",
                    short_hash(to)
                ),
                undo::Step::Checkout(to) => format!(
                    "Are you sure you want to checkout '{to}'? An auto-stash will be \
                     performed if necessary."
                ),
            };
            self.confirm(
                if redo { "Redo" } else { "Undo" },
                prompt,
                Confirmed::Undo {
                    step,
                    redo,
                    head: self.head_commit(),
                },
            );
        }
        vec![]
    }

    fn act_on_stash(&mut self, action: Action) -> Vec<Effect> {
        let (Some(index), Some(StashEntry(entry))) =
            (self.stash.selected_index(), self.stash.selected())
        else {
            return vec![];
        };
        let hash = entry.hash.clone();
        let (title, prompt, op) = match action {
            Action::StashApply if self.config.gui.skip_stash_warning => {
                return self.change_stash(StashOp::Apply(hash));
            }
            Action::StashApply => (
                "Stash apply",
                "Are you sure you want to apply this stash entry?",
                StashOp::Apply(hash),
            ),
            Action::StashPop => (
                "Stash pop",
                "Are you sure you want to pop this stash entry?",
                StashOp::Pop(hash),
            ),
            Action::StashDrop => (
                "Stash drop",
                "Are you sure you want to drop the selected stash entry(ies)?",
                StashOp::Drop(hash),
            ),
            _ => {
                self.ask(
                    format!("Rename stash: refs/stash@{{{index}}}"),
                    entry.message.clone(),
                    Prompted::RenameStash { hash },
                );
                return vec![];
            }
        };
        self.confirm(
            title,
            prompt,
            Confirmed::Stash {
                op,
                accepted: Vec::new(),
            },
        );
        vec![]
    }

    fn copy_pull_request_url(&mut self) -> Vec<Effect> {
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
                what: "Pull request URL",
            }],
            Err(error) => {
                self.alert(error);
                vec![]
            }
        }
    }

    /// Acts on the text typed into a prompt.
    fn prompted(&mut self, text: &str, then: Prompted) -> Vec<Effect> {
        match then {
            Prompted::NewBranch { base } => self.send_change(Change::Branch(BranchOp::Create {
                name: choices::branch_name(text),
                base,
            })),
            Prompted::CheckoutByName => {
                let name = text.trim();
                let op = match name.split_once('/') {
                    Some((remote, branch)) if self.remote(remote).is_some() => {
                        let branch = NewUpstream {
                            remote: remote.into(),
                            branch: branch.into(),
                        };
                        choices::checkout_remote(&self.branches.items, branch)
                    }
                    _ => BranchOp::Checkout(name.into()),
                };
                self.checkout(op)
            }
            Prompted::Author { co_author, hashes } => {
                let author = text.trim().to_owned();
                let attribute = if co_author {
                    AuthorChange::AddCoAuthor(author)
                } else {
                    AuthorChange::Set(author)
                };
                self.start_rebase(RebaseOp::AmendAttribute { hashes, attribute })
            }
            Prompted::RenameBranch { from } => self.send_change(Change::Branch(BranchOp::Rename {
                from,
                to: choices::branch_name(text),
            })),
            Prompted::PushUpstream { branch } => match choices::typed_upstream(text) {
                Some(upstream) => self.sync(SyncOp::Push {
                    branch,
                    lease: None,
                    target: PushTarget::New(upstream),
                }),
                None => self.invalid_upstream(),
            },
            Prompted::SetUpstream { branch } => match choices::typed_upstream(text) {
                Some(upstream) => {
                    self.send_change(Change::Branch(BranchOp::SetUpstream { branch, upstream }))
                }
                None => self.invalid_upstream(),
            },
            Prompted::PushTag { tag } => match text.trim() {
                "" => vec![],
                remote => self.sync(SyncOp::PushTag {
                    remote: remote.to_owned(),
                    tag,
                }),
            },
            Prompted::NewWorktreeBranch => {
                let branches = &self.branches.items;
                let branch = match WorktreeBranch::typed(text, branches, &self.remotes.items) {
                    Ok(branch) => branch,
                    Err(refused) => return self.refuse(refused),
                };
                let title = match &branch {
                    WorktreeBranch::Local(branch) => format!("Worktree for branch '{branch}':"),
                    WorktreeBranch::Tracking { branch, upstream } => {
                        format!("New branch '{branch}' tracking '{upstream}':")
                    }
                    WorktreeBranch::New { branch, base } => {
                        format!("New branch '{branch}' from '{}':", short_ref_name(base))
                    }
                };
                let path = branch.suggested_path(&self.worktrees.items);
                self.ask(title, path, Prompted::NewWorktreePath(branch));
                vec![]
            }
            Prompted::NewWorktreePath(branch) => {
                self.send_change(branch.add_at(text.trim().to_owned()))
            }
            Prompted::Stash(kind) => self.change_stash(StashOp::Push {
                kind,
                message: text.to_owned(),
            }),
            Prompted::NewRemoteName => {
                self.ask(
                    "New remote url:",
                    "",
                    Prompted::NewRemoteUrl {
                        name: text.trim().to_owned(),
                    },
                );
                vec![]
            }
            Prompted::NewRemoteUrl { name } => self.send_change(Change::Remote(RemoteOp::Add {
                name,
                url: text.trim().to_owned(),
            })),
            Prompted::EditRemoteName { name } => {
                let url = self
                    .remote(&name)
                    .map(|remote| remote.url.clone())
                    .unwrap_or_default();
                self.ask(
                    format!("Enter updated remote url for {name}:"),
                    url,
                    Prompted::EditRemoteUrl {
                        name,
                        new_name: text.trim().to_owned(),
                    },
                );
                vec![]
            }
            Prompted::EditRemoteUrl { name, new_name } => {
                self.send_change(Change::Remote(RemoteOp::Edit {
                    name,
                    new_name,
                    url: text.trim().to_owned(),
                }))
            }
            Prompted::RenameStash { hash } => self.change_stash(StashOp::Rename {
                hash,
                message: text.to_owned(),
            }),
            Prompted::PullUpstream { branch } => match choices::typed_upstream(text) {
                Some(upstream) => self.sync(SyncOp::Pull {
                    branch,
                    upstream: Some(upstream),
                    reconcile: None,
                }),
                None => self.invalid_upstream(),
            },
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

    fn invalid_upstream(&mut self) -> Vec<Effect> {
        self.notice =
            Some("Invalid upstream. Must be in the format '<remote> <branchname>'".into());
        vec![]
    }

    /// lazygit's `promptForBaseGithubRepo`: asks which of `remotes` pull requests go into.
    fn ask_for_github_base_remote(&mut self, remotes: Vec<HostedRemote>) {
        let items = remotes.into_iter().map(|remote| {
            let repo = format!("{}/{}", remote.repo.owner, remote.repo.name);
            (
                format!("{}  {repo}", remote.name),
                None,
                Chosen::SetGithubBaseRemote(remote.name),
            )
        });
        self.open_menu("Select base repository for pull requests", items);
    }

    /// The pull request `G` opens: the one selected, or the selected branch's in the branches
    /// panel, else the checked-out branch's.
    fn pull_request_to_open(&self) -> Option<&PullRequest> {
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
    fn shows_commit_diff(&self) -> bool {
        self.focused_pane == PaneId::Main
            && !self.is_reviewing()
            && (self.main.shown.as_ref())
                .is_some_and(|shown| shown.diff.request.source.is_of_commits())
    }

    /// The diff of commits of a local branch the main pane shows, as its pull request would show
    /// it, from the panel beneath: lazygit's `PullRequestDiffContext`. That is the commits panel
    /// of the checked-out branch, a local branch's commits, or the files of a commit of either.
    fn pull_request_diff(&self) -> Option<PullRequestDiff<'_>> {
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
        self.pull_requests
            .diff(&commits.items, range, listed, &self.branches.items)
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

    fn create_pull_request(&mut self, from: &str, into: &PullRequestInto) -> Vec<Effect> {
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
    fn open_pull_request_menu(&mut self) {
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
    fn pick_pull_request_remote(&mut self, from: String) -> Vec<Effect> {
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
    fn pick_pull_request_branch(&mut self, from: String, remote: &str) -> Vec<Effect> {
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

    fn checked_out_branch(&self) -> Option<&Branch> {
        self.branches
            .items
            .iter()
            .find(|branch| branch.head && !branch.detached)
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
                NO_BRANCH_CHECKED_OUT
            });
        }
        Ok(selected.into_iter().cloned().collect())
    }

    fn remote(&self, name: &str) -> Option<&Remote> {
        self.remotes.items.iter().find(|remote| remote.name == name)
    }

    /// Asks for an upstream for `then`, offering `branch` of the remote lazygit suggests.
    fn ask_for_upstream(&mut self, branch: &str, then: Prompted) {
        self.popups
            .show(self.upstream_prompt("Enter upstream", branch, then));
    }

    fn upstream_prompt(&self, title: &str, branch: &str, then: Prompted) -> Popup {
        let suggested = format!(
            "{} {branch}",
            choices::suggested_remote(&self.remotes.items)
        );
        Popup::Prompt {
            title: format!("{title} as '<remote> <branchname>'"),
            input: TextInput::new(&suggested, false),
            then,
        }
    }

    /// Pushes the branches selected in the local branches, or else the checked-out one, each on
    /// its own, so that one that asks something or fails doesn't keep the others from their push.
    fn push(&mut self) -> Vec<Effect> {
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
    fn pull(&mut self) -> Vec<Effect> {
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
                self.open(self.force_push_popup(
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
        &self,
        diverged: &str,
        branch: String,
        replaced: RemoteTip,
        target: PushTarget,
    ) -> Popup {
        let keys = &self.config.keybinding.universal;
        let key = |binding: &Keybinding| binding.first().map(ToString::to_string);
        Popup::Confirm {
            title: "Force push".into(),
            prompt: format!(
                "{diverged} Press {} to cancel, or {} to force push.",
                key(&keys.return_).unwrap_or_default(),
                key(&keys.confirm).unwrap_or_default()
            ),
            offset: 0,
            then: Confirmed::Do(Task::Sync(SyncOp::Push {
                branch,
                lease: Some(replaced),
                target,
            })),
        }
    }

    /// Acts on the selected commits as lazygit's commits panel does: while rebasing, by giving
    /// their todos the action's command, and otherwise by starting an interactive rebase that
    /// does.
    fn rebase_commit(&mut self, action: Action) -> Vec<Effect> {
        let range = self.commits.listed.list.selected_range();
        let command = rebase_command(action);
        let edit = |flag: &str| self.commit_rules().edit_op(&range, command, flag);
        let op = match edit("") {
            Ok(op) => op,
            Err(refused) => return self.refuse(refused),
        };
        let commits = self
            .commits
            .listed
            .items
            .get(range.clone())
            .unwrap_or_default();
        let (title, prompt) = match (&op, command, commits) {
            (_, _, []) => return vec![],
            (RebaseOp::DeleteUpdateRefs { .. }, ..) => (
                "Drop commit",
                "Are you sure you want to delete the selected update-ref todo(s)? This \
                 is irreversible except by aborting the rebase.",
            ),
            (RebaseOp::ChangeTodos(_), ..) => return self.start_rebase(op),
            (_, TodoCommand::Squash, _) => (
                "Squash",
                "Are you sure you want to squash the selected commit(s) into the commit below?",
            ),
            (_, TodoCommand::Fixup, _) => {
                let with_message = match edit("-C") {
                    Ok(op) => Chosen::Do(Task::Rebase(op)),
                    Err(refused) => Chosen::Refused(refused.into()),
                };
                self.open_menu(
                    "Fixup",
                    vec![
                        ("Fixup", Some('f'), Chosen::Do(Task::Rebase(op))),
                        (
                            "Fixup and use this commit's message",
                            Some('c'),
                            with_message,
                        ),
                    ],
                );
                return vec![];
            }
            (_, TodoCommand::Drop, [merge]) if merge.is_merge() => (
                "Drop commit",
                "Are you sure you want to drop the selected merge commit? Note that it will also \
                 drop all the commits that were merged in by it.",
            ),
            (_, TodoCommand::Drop, _) => (
                "Drop commit",
                "Are you sure you want to drop the selected commit(s)?",
            ),
            _ => return self.start_rebase(op),
        };
        self.confirm(title, prompt, Confirmed::Do(Task::Rebase(op)));
        vec![]
    }

    /// Asks for a yes before `then`, in place of any popup open.
    fn confirm(&mut self, title: impl Into<String>, prompt: impl Into<String>, then: Confirmed) {
        self.popups.show(Popup::Confirm {
            title: title.into(),
            prompt: prompt.into(),
            offset: 0,
            then,
        });
    }

    /// Asks for a line of text, starting as `initial`, in place of any popup open.
    fn ask(&mut self, title: impl Into<String>, initial: impl Into<String>, then: Prompted) {
        self.popups.show(Popup::Prompt {
            title: title.into(),
            input: TextInput::new(&initial.into(), false),
            then,
        });
    }

    /// Opens `popup`, once the one in use, if any, is closed.
    fn open(&mut self, popup: Popup) {
        if self.in_use() {
            self.popups.wait(Waiting::Popup(Box::new(popup)));
        } else {
            let question = self.popups.take_unasked();
            self.show(popup, question);
            self.popup_arrived = self.popups.shown().is_some();
        }
    }

    /// Whether a popup or the search prompt is open, which others wait for.
    fn in_use(&self) -> bool {
        self.popups.shown().is_some() || self.prompt.is_some()
    }

    /// Shows `popup` to ask `question`, unless it is too late for it.
    fn show(&mut self, popup: Popup, question: Option<u64>) {
        match self.too_late_for(&popup) {
            Some(why) => self.notice = Some(why.into()),
            None => self.popups.show_asking(popup, question),
        }
    }

    /// Whether the menu that `plan` worked out can open now. Otherwise it is worked out again once
    /// the popup in use is closed, if that isn't the same menu.
    fn may_open_planned(&mut self, plan: Effect) -> bool {
        if !self.in_use() {
            self.planned = Some(plan);
            return true;
        }
        if self.planned.as_ref() != Some(&plan) {
            self.popups.wait(Waiting::Plan(Box::new(plan)));
        }
        false
    }

    /// Opens what waits for the popup in use to close, the first first.
    fn open_waiting(&mut self) -> Vec<Effect> {
        let mut effects = Vec::new();
        while !self.in_use()
            && let Some((waiting, question)) = self.popups.next_waiting()
        {
            match waiting {
                Waiting::Popup(popup) => self.show(*popup, question),
                Waiting::Losing { popup, head } if head == self.head => {
                    self.popups.show_asking(*popup, question);
                }
                Waiting::Losing { popup, .. } => {
                    self.notice = Some(
                        "Nothing was discarded, as something else has been checked out since"
                            .into(),
                    );
                    if let Popup::Confirm {
                        then: Confirmed::LosingRebase { op, .. },
                        ..
                    } = *popup
                    {
                        self.reopen_message(op);
                    }
                }
                Waiting::Plan(effect) => effects.push(*effect),
            }
        }
        effects
    }

    /// Why `popup` isn't worth opening any more.
    fn too_late_for(&self, popup: &Popup) -> Option<&'static str> {
        let exists = |name: &String| {
            self.branches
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
            ) => (self.position_of(hash).is_none() && popup.message() == popup.initial)
                .then_some(COMMIT_CHANGED),
            _ => None,
        }
    }

    /// Brings back the message typed for `op`, if any, which wasn't done.
    fn reopen_message(&mut self, op: RebaseOp) {
        let (purpose, summary, description) = match op {
            RebaseOp::Reword {
                hash,
                summary,
                description,
            } => (Purpose::Reword { hash }, summary, description),
            RebaseOp::CreateAmend {
                hash,
                summary,
                description,
                with_changes,
            } => {
                let purpose = Purpose::AmendCommit { hash, with_changes };
                (purpose, summary, description)
            }
            RebaseOp::Patch {
                op:
                    PatchOp::NewCommit {
                        before,
                        summary,
                        description,
                    },
                ..
            } => (Purpose::PatchCommit { before }, summary, description),
            _ => return,
        };
        self.open(Popup::CommitMessage(CommitMessage {
            initial: Default::default(),
            ..CommitMessage::new(&summary, &description, purpose)
        }));
    }

    /// Whether the popup that just opened answers the last key pressed.
    fn is_expected(&self) -> bool {
        self.asked_for_popup
            && matches!(
                self.popups.shown(),
                Some(
                    Popup::Menu(_)
                        | Popup::CommitMessage(_)
                        | Popup::TextBox(_)
                        | Popup::Threads(_)
                        | Popup::Consumers(_)
                        | Popup::Credential { .. }
                )
            )
    }

    /// Says what went wrong.
    fn alert(&mut self, message: String) {
        self.open(Popup::Alert {
            title: "Error".into(),
            message,
            offset: 0,
        });
    }

    /// Says why the action can't be done.
    fn refuse(&mut self, why: impl Into<String>) -> Vec<Effect> {
        self.notice = Some(why.into());
        vec![]
    }

    fn open_menu(
        &mut self,
        title: impl Into<String>,
        items: impl IntoIterator<Item = (impl Into<String>, Option<char>, Chosen)>,
    ) {
        let items = items.into_iter().map(|(label, key, then)| MenuItem {
            label: label.into(),
            keys: key
                .map(|char| Key::new(KeyCode::Char(char)))
                .into_iter()
                .collect(),
            then,
            section: None,
        });
        self.open_items_menu(title, items.collect());
    }

    fn open_items_menu(&mut self, title: impl Into<String>, items: Vec<MenuItem>) {
        self.open(Popup::Menu(Menu {
            title: title.into(),
            items: items.into(),
            left: 0,
            filters_as_typed: false,
        }));
    }

    /// The merge conflicts view, while the main pane shows it in place of the files' diff.
    pub fn shown_merge(&self) -> Option<&MergeView> {
        self.merge.as_ref().filter(|_| self.diffs_files())
    }

    /// Shows the conflicts read from `path`, if it is still selected, or its diff once it has
    /// none left.
    fn conflicts_loaded(&mut self, path: String, result: Result<String, String>) -> Vec<Effect> {
        let marker_size = self
            .selected_node()
            .and_then(|node| node.file.as_ref())
            .filter(|file| file.path == path.as_bytes() && file.has_inline_merge_conflicts())
            .map(|file| file.conflict_marker_size);
        let (content, marker_size) = match (result, marker_size) {
            (Ok(content), Some(marker_size)) if self.diffs_files() => (content, marker_size),
            (Ok(_), _) => return vec![],
            (Err(error), _) => return self.refuse(&error),
        };
        match &mut self.merge {
            Some(merge) if merge.picker.path == path => merge.picker.reload(content),
            _ => {
                let picker = ConflictPicker::new(path.clone(), content, marker_size);
                self.merge = Some(MergeView::new(picker));
            }
        }
        if (self.merge.as_ref()).is_some_and(|merge| merge.picker.has_conflicts()) {
            self.unmarked = None;
            let page = self.page(PaneId::Main);
            if let Some(merge) = &mut self.merge {
                merge.scroll_to_selection(page);
            }
            return vec![];
        }
        self.merge = None;
        self.unmarked = Some(path);
        self.show_selected_diff()
    }

    /// Does `key` in the merge conflicts view, as lazygit's merge conflicts panel does.
    fn merge_act(&mut self, key: MergeKey) -> Vec<Effect> {
        let page = self.page(PaneId::Main);
        let diffs_files = self.diffs_files();
        let Some(merge) = self.merge.as_mut().filter(|_| diffs_files) else {
            return vec![];
        };
        let path = merge.picker.path.clone();
        let written = match key {
            MergeKey::PickHunk => merge.picker.resolve(merge.picker.pick()),
            MergeKey::PickBoth => merge.picker.resolve(Pick::Both),
            MergeKey::Undo => merge.picker.undo(),
            MergeKey::PrevHunk | MergeKey::NextHunk => {
                merge.picker.step_hunk(key == MergeKey::NextHunk);
                merge.scroll_to_selection(page);
                return vec![];
            }
            MergeKey::PrevConflict | MergeKey::NextConflict => {
                merge.picker.step_conflict(key == MergeKey::NextConflict);
                merge.scroll_to_selection(page);
                return vec![];
            }
            MergeKey::Edit => {
                let line = Some(merge.picker.selected_line());
                return vec![Effect::Edit {
                    paths: vec![path],
                    line,
                    diff: None,
                }];
            }
            MergeKey::OpenFile => return vec![Effect::OpenFile { path, diff: None }],
            MergeKey::Options => {
                self.open_merge_options(path);
                return vec![];
            }
        };
        let Some(content) = written else {
            return vec![];
        };
        merge.scroll_to_selection(page);
        let resolved = !merge.picker.has_conflicts();
        let mut effects = self.send_change(Change::WriteFile { path, content });
        // As lazygit, the last conflict resolved goes back to the files.
        if resolved {
            effects.extend(self.leave_main());
        }
        effects
    }

    /// lazygit's merge conflict menu: resolving the file at `path` as a whole.
    fn open_merge_options(&mut self, path: String) {
        let merge = |strategy| Chosen::MergeFile(path.clone(), strategy);
        self.open_menu(
            "Resolve merge conflicts",
            vec![
                ("Use current changes", Some('c'), merge(MergeStrategy::Ours)),
                (
                    "Use incoming changes",
                    Some('i'),
                    merge(MergeStrategy::Theirs),
                ),
                ("Use both", Some('b'), merge(MergeStrategy::Union)),
                ("Open external merge tool", Some('m'), Chosen::MergeTool),
            ],
        );
    }

    /// The menu for the selected file, if its conflict has no markers to resolve: the sides to
    /// choose from, or if one deleted or moved it, lazygit's keeping or deleting it, the likelier
    /// first.
    fn open_unmarked_menu(&mut self) -> bool {
        let selects_one = self.view(self.focused) == View::Files
            && !self.main_focused
            && !self.files_list.selects_several();
        let Some(file) = self.selected_conflict().filter(|_| selects_one) else {
            return false;
        };
        let Some(conflict) = self.nested().unmarked_conflict(file) else {
            return false;
        };
        let UnmarkedConflict {
            resolutions,
            is_submodule,
            both_have_it,
        } = conflict;
        let resolve = |&resolution: &Resolution| {
            let (label, key) = match resolution {
                Resolution::Ours => ("Use current changes", 'c'),
                Resolution::Theirs => ("Use incoming changes", 'i'),
                Resolution::Keep if is_submodule => ("Use the commit checked out", 'k'),
                Resolution::Keep if both_have_it => ("Keep file as it is", 'k'),
                Resolution::Keep => ("Keep file", 'k'),
                Resolution::Delete if is_submodule => ("Remove submodule", 'd'),
                Resolution::Delete => ("Delete file", 'd'),
            };
            let path = file.path.clone();
            (
                label,
                Some(key),
                Chosen::ResolveConflict { path, resolution },
            )
        };
        let merge_tool = ("Open external merge tool", Some('m'), Chosen::MergeTool);
        let items: Vec<_> = resolutions
            .iter()
            .map(resolve)
            .chain(both_have_it.then_some(merge_tool))
            .collect();
        let title = if both_have_it {
            "Resolve merge conflicts"
        } else {
            "Merge conflicts"
        };
        self.open_menu(title, items);
        true
    }

    /// Tells the user where their uncommitted changes are if git, having stashed them around a
    /// rebase or the like, stashed them for good as they conflicted. It doesn't fail over that.
    fn say_what_stayed_stashed(&mut self, snapshot: &Snapshot) {
        let Some(newest) = snapshot.stash.first() else {
            return;
        };
        let is_known = |StashEntry(known): &StashEntry| known.hash == newest.hash;
        // Only a later refresh can tell whether it is new.
        if self.head.is_none()
            || newest.message != "autostash"
            || self.stash.items.iter().any(is_known)
        {
            return;
        }
        let message = if snapshot.files.iter().any(File::has_merge_conflicts) {
            "Your uncommitted changes conflicted when git put them back. They are also in the \
             stash, as 'autostash'."
        } else {
            "Git couldn't put your uncommitted changes back. They are in the stash, as 'autostash'."
        };
        self.alert(message.into());
    }

    /// Takes in what a refresh says of the conflicts: an offer to continue is withdrawn once
    /// the operation has moved on or has conflicts again.
    fn conflicts_refreshed(&mut self, snapshot: &Snapshot) {
        self.unmarked = None;
        let had_conflicts = self.has_conflicts();
        let conflicted = snapshot.files.iter().any(File::has_merge_conflicts);
        let conflicts_again = conflicted && !had_conflicts;
        self.popups.close_if(|popup| match popup {
            Popup::Confirm {
                then:
                    Confirmed::ContinueAfterConflicts(operation)
                    | Confirmed::StageAndContinue { operation, .. },
                ..
            } => conflicts_again || snapshot.operation != Some(*operation),
            _ => false,
        });
        if had_conflicts && !conflicted {
            self.popups.forget_waiting(is_conflicts_menu);
        }
    }

    /// Whether the last refresh found conflicted files.
    fn has_conflicts(&self) -> bool {
        self.files.files().iter().any(File::has_merge_conflicts)
    }

    /// Offers to continue `operation`, whose conflicts are all resolved.
    fn offer_to_continue(&mut self, operation: Operation) {
        self.open(Popup::Confirm {
            title: "Continue".into(),
            prompt: self.aborted_merge.as_deref().map_or_else(
                || {
                    format!(
                        "All merge conflicts resolved. Continue {}?",
                        wording::operation_name(operation)
                    )
                },
                without_merge_prompt,
            ),
            offset: 0,
            then: Confirmed::ContinueAfterConflicts(operation),
        });
    }

    /// Marks what the marked base was amended to, or finds whether it is still in the branch where
    /// it isn't among the commits, which may not all be loaded.
    fn follow_marked_base(&mut self) -> Option<Effect> {
        let marked = self.marked_base.as_ref()?;
        match amended::marked_base(
            &self.commits.listed.items,
            &self.reflog.items,
            self.operation,
            marked,
        ) {
            MarkedBase::Stays => None,
            MarkedBase::Became(hash) => {
                self.marked_base = Some(hash);
                None
            }
            MarkedBase::NotListed => Some(Effect::Core(Command::CheckMarkedBase(marked.clone()))),
        }
    }

    /// Reads the files of what the commit whose files are shown was amended to, if it is no longer
    /// among the commits, or of what it was before, if that was undone. It is followed only on the
    /// same branch, as discarding changes the one shown.
    fn follow_amended_commit(&mut self) -> Option<Effect> {
        let shown = self.commit_files.as_ref()?;
        let branch = self.branch_worked_on();
        let is_followed = shown.can_rebase && branch.is_some() && branch == shown.branch.as_deref();
        let becomes =
            amended::version_among(&self.commits.listed.items, &self.reflog.items, &shown.hash)
                .filter(|hash| is_followed && *hash != shown.hash);
        let shown = self.commit_files.as_mut()?;
        shown.becomes.clone_from(&becomes);
        Some(self.load_files(becomes?, FilesFor::Reload))
    }

    /// Shows the files of commit `hash`, which the one whose files are shown has become, unless
    /// they were closed or it was rewritten again meanwhile. A patch of it is kept only if it is
    /// still of the same changes.
    fn commit_files_reloaded(
        &mut self,
        hash: String,
        result: Result<CommitChanges, String>,
    ) -> Vec<Effect> {
        let Some(shown) = self
            .commit_files
            .as_mut()
            .filter(|shown| shown.becomes.as_ref() == Some(&hash))
        else {
            return vec![];
        };
        let CommitChanges {
            parent,
            files,
            versions,
        } = match result {
            Ok(changes) => changes,
            Err(error) => {
                self.notice = Some(error);
                return vec![];
            }
        };
        if let Some(patch) = self
            .patch
            .as_mut()
            .filter(|patch| patch.commit == shown.hash)
        {
            if amended::patch_holds(patch, &shown.versions, &versions) {
                patch.commit.clone_from(&hash);
            } else {
                self.patch = None;
                self.notice = Some(
                    "The custom patch was reset, as its commit no longer has the same changes"
                        .into(),
                );
            }
        }
        let panel = shown.panel;
        shown.hash = hash;
        shown.parent = parent;
        shown.versions = versions;
        rebuild_tree(&mut shown.files, &mut shown.list, |tree| {
            tree.set_files(files);
        });
        self.clamp_list(panel);
        self.show_in_order(View::CommitFiles)
    }

    /// The place among the commits of commit `hash`.
    fn position_of(&self, hash: &str) -> Option<usize> {
        self.commits
            .listed
            .items
            .iter()
            .position(|commit| commit.hash == hash)
    }

    /// The selected file of the commit's files the commits panel shows.
    fn selected_commit_file(&self) -> Option<&File> {
        let commit_files = self
            .commit_files
            .as_ref()
            .filter(|_| self.view(self.focused) == View::CommitFiles)?;
        commit_files
            .files
            .rows()
            .get(commit_files.list.selected)?
            .node
            .file
            .as_ref()
    }

    /// The nodes of the commit's files selected, less those inside a directory also selected.
    fn selected_commit_nodes(&self) -> Vec<&Node> {
        self.commit_files.as_ref().map_or_else(Vec::new, |shown| {
            shown.files.nodes(shown.list.selected_range())
        })
    }

    /// Asks before taking the changes to the selected files out of the commit, as lazygit does.
    fn confirm_discarding_commit_files(&mut self) {
        let Some(hash) = self.commit_files.as_ref().map(|shown| shown.hash.clone()) else {
            return;
        };
        // For a rename, the file goes back to its previous path.
        let paths: Vec<BString> = self
            .selected_commit_nodes()
            .into_iter()
            .flat_map(Node::files)
            .flat_map(File::paths)
            .map(ToOwned::to_owned)
            .collect();
        if paths.is_empty() {
            return;
        }
        let mut prompt = "Are you sure you want to discard changes to the selected file(s) from \
                          this commit?\n\nThis action will start a rebase, reverting these file \
                          changes. Be aware that if subsequent commits depend on these changes, \
                          you may need to resolve conflicts."
            .to_owned();
        if self.patch.is_some() {
            prompt.push_str(RESETS_PATCH);
        }
        self.confirm(
            "Discard file changes",
            prompt,
            Confirmed::DiscardFromCommit { hash, paths },
        );
    }

    /// Asks before taking the lines the main pane has selected out of the commit at `source`, as
    /// the fork's `CommitDiffActions.DiscardSelection`.
    fn confirm_discarding_commit_lines(&mut self, source: PatchSource) {
        let pane = self.pane(PaneId::Main);
        let (Some(selection), Some(shown)) = (pane.selection, &pane.shown) else {
            return;
        };
        if pane.selects_unread() {
            self.notice = Some(STILL_READING.into());
            return;
        }
        let mut patch = CustomPatch::new(source.commit, source.can_rebase);
        for file in FileLines::of_changes(shown.selected_lines(selection)) {
            patch.set_lines(&file.path, &file.changes, true);
        }
        if patch.is_empty() {
            return;
        }
        let mut prompt =
            "Are you sure you want to discard the selected lines from this commit?".to_owned();
        if self.patch.is_some() {
            prompt.push_str(RESETS_PATCH);
        }
        self.confirm(
            "Discard lines from commit",
            prompt,
            Confirmed::DiscardLinesFromCommit(patch),
        );
    }

    /// Those of the focused panel's selected rows that are files.
    fn selected_files(&self) -> Vec<&File> {
        let Some((tree, list)) = self.tree(self.view(self.focused)) else {
            return Vec::new();
        };
        let selected = list.selected_range();
        tree.rows()
            .into_iter()
            .take(selected.end() + 1)
            .skip(*selected.start())
            .filter_map(|row| row.node.file.as_ref())
            .collect()
    }

    /// The diff the focused panel's files are of, unless they are the working tree's own.
    fn diff_of_files(&self) -> Option<OfDiff> {
        let commit_files = self
            .commit_files
            .as_ref()
            .filter(|_| self.view(self.focused) == View::CommitFiles)?;
        Some(self.of_diff(FileVersion::Commit(commit_files.hash.clone())))
    }

    fn of_diff(&self, version: FileVersion) -> OfDiff {
        OfDiff {
            worktree: self
                .other_worktree_of_diff()
                .map(|worktree| worktree.path.clone()),
            version,
        }
    }

    /// The other worktree that has the branch whose commit is shown checked out, and so the files
    /// as the branch has them, as lazygit's `otherWorktreeOfDiff`.
    fn other_worktree_of_diff(&self) -> Option<&Worktree> {
        let branch_commits = self
            .branch_commits
            .as_ref()
            .filter(|_| self.focused == Panel::Branches)?;
        self.branches
            .items
            .iter()
            .find(|branch| branch_commits.of.reference == format!("refs/heads/{}", branch.name))?
            .other_worktree(&self.worktrees.items)
            .filter(|worktree| !worktree.missing)
    }

    /// The commit whose diff `pane` shows, which a custom patch can be built from: a commit, a
    /// reflog or stash entry, or one of their files.
    pub fn patch_source(&self, pane: PaneId) -> Option<PatchSource> {
        let view = self.view(self.focused);
        let can_rebase = match view {
            View::Commits => true,
            View::CommitFiles => self
                .commit_files
                .as_ref()
                .is_some_and(|commit_files| commit_files.can_rebase),
            View::BranchCommits | View::Reflog | View::Stash => false,
            _ => return None,
        };
        if pane != PaneId::Main {
            return None;
        }
        let commit = self.patch_commit(&self.pane(pane).shown.as_ref()?.diff.request.source)?;
        Some(PatchSource {
            commit: commit.to_owned(),
            can_rebase,
        })
    }

    /// The commit that a custom patch can be built from in a diff of `source`.
    fn patch_commit<'a>(&'a self, source: &'a Source) -> Option<&'a str> {
        match source {
            Source::Commit(hash) | Source::CommitFile { hash, .. } => Some(hash),
            Source::Stash(index) => Some(&self.stash.items.get(*index)?.0.hash),
            _ => None,
        }
    }

    /// The custom patch, if a diff of `source` has a gutter for the marks of its lines.
    fn marked_patch(&self, source: &Source) -> Option<&CustomPatch> {
        self.patch
            .as_ref()
            .filter(|patch| self.patch_commit(source) == Some(&patch.commit))
    }

    /// The width of the gutter beside a diff of `source`, none if nothing marks its lines.
    fn gutter_width(&self, source: &Source) -> u16 {
        if self.marked_patch(source).is_some() || self.under_review(source).is_some() {
            view::GUTTER_WIDTH
        } else {
            0
        }
    }

    /// Where `pane`'s diff is drawn, beside the gutter if it has one.
    pub fn diff_area(&self, pane: PaneId) -> Option<Rect> {
        let mut area = layout::inner(self.pane_area(pane)?);
        if let Some(shown) = &self.pane(pane).shown {
            let gutter = self
                .gutter_width(&shown.diff.request.source)
                .min(area.width);
            area.x += gutter;
            area.width -= gutter;
        }
        Some(area)
    }

    /// Whether each of `rows` of `pane`'s rendering shows a change line in the custom patch, or
    /// `None` when the pane has no gutter for it.
    pub fn patch_marks(&self, pane: PaneId, rows: std::ops::Range<usize>) -> Option<Vec<bool>> {
        let shown = self.pane(pane).shown.as_ref()?;
        let patch = self.marked_patch(&shown.diff.request.source)?;
        let lines = shown.diff_lines();
        Some(
            rows.map(|row| {
                lines.get(row).is_some_and(|lines| {
                    lines.iter().any(|line| {
                        line.change_lines()
                            .into_iter()
                            .any(|change| patch.includes(&line.path, change))
                    })
                })
            })
            .collect(),
        )
    }

    /// Toggles the selected lines of the commit's diff in the main pane in the custom patch.
    fn toggle_patch_lines(&mut self, source: PatchSource) -> Vec<Effect> {
        if self.config.git.diff_context_size == 0 {
            return self.refuse_without_context("Creating custom patches");
        }
        let pane = self.pane(PaneId::Main);
        let (Some(selection), Some(shown)) = (pane.selection, &pane.shown) else {
            return vec![];
        };
        if pane.selects_unread() {
            return self.refuse(STILL_READING);
        }
        let files: Vec<ToggledFile> = FileLines::of_changes(shown.selected_lines(selection))
            .into_iter()
            .map(|file| ToggledFile {
                path: file.path,
                lines: Some(file.changes),
            })
            .collect();
        if files.is_empty() {
            return vec![];
        }
        self.toggle_patch(PatchToggle { source, files })
    }

    /// Makes `toggle` to the custom patch, as lazygit's patch building does: in, unless what
    /// it toggles is all in already, then out. A patch of another commit is discarded first,
    /// once confirmed.
    fn toggle_patch(&mut self, toggle: PatchToggle) -> Vec<Effect> {
        if self
            .patch
            .as_ref()
            .is_some_and(|patch| patch.commit != toggle.source.commit)
        {
            self.confirm(
                "Discard patch",
                "You can only build a patch from one commit/stash-entry at a time. \
                 Discard current patch?",
                Confirmed::DiscardPatch(toggle),
            );
            return vec![];
        }
        let patch = self.patch.get_or_insert_with(|| {
            CustomPatch::new(toggle.source.commit.clone(), toggle.source.can_rebase)
        });
        patch.toggle(&toggle.files);
        if patch.is_empty() {
            self.patch = None;
        }
        let mut effects = Vec::new();
        // As lazygit's, the selection moves on past the lines toggled, which are still there.
        if toggle.files.iter().any(|file| file.lines.is_some())
            && let Some(selection) = self.main.selection
        {
            let mode = selection.carried_mode();
            let rows = self.main.select_rows();
            let ordinal = selection::change_ordinal(&rows, selection.rows().end, mode);
            effects = self.select_change(PaneId::Main, &rows, ordinal, mode);
        }
        // The diff makes room for the patch's marks as it starts, and gives it back as it ends.
        effects.extend(self.show_selected_diff());
        effects
    }

    /// lazygit's patch options menu.
    fn open_patch_options(&mut self) -> Vec<Effect> {
        let Some(patch) = &self.patch else {
            return self.refuse(
                "No patch created yet. To start building a patch, use 'space' on a commit file \
                 or enter to add specific lines",
            );
        };
        let short = short_hash(&patch.commit);
        let remove = format!("Remove patch from original commit ({short})");
        let mut items: Vec<(String, Option<char>, Chosen)> = vec![
            (
                "Reset patch".into(),
                Some('c'),
                Chosen::Patch(PatchAction::Reset),
            ),
            (
                "Apply patch".into(),
                Some('a'),
                Chosen::Patch(PatchAction::Apply { reverse: false }),
            ),
            (
                "Apply patch in reverse".into(),
                Some('r'),
                Chosen::Patch(PatchAction::Apply { reverse: true }),
            ),
        ];
        let refused = (self.commit_rules()).take_from(&patch.commit, patch.can_rebase);
        if refused.is_none() {
            items.extend([
                (remove, Some('d'), Chosen::Patch(PatchAction::Remove)),
                (
                    "Move patch out into index".into(),
                    Some('i'),
                    Chosen::Patch(PatchAction::IntoIndex),
                ),
                (
                    "Move patch into new commit after the original commit".into(),
                    Some('n'),
                    Chosen::Patch(PatchAction::NewCommit { before: false }),
                ),
                (
                    "Move patch into new commit before the original commit".into(),
                    Some('N'),
                    Chosen::Patch(PatchAction::NewCommit { before: true }),
                ),
            ]);
            if self.view(self.focused) == View::Commits
                && let Some(commit) = self.commits.listed.selected()
                && commit.hash != patch.commit
            {
                let short = short_hash(&commit.hash);
                items.insert(
                    1,
                    (
                        format!("Move patch to selected commit ({short})"),
                        Some('m'),
                        Chosen::Patch(PatchAction::MoveTo(commit.hash.clone())),
                    ),
                );
            }
        }
        items.push((
            "Copy patch to clipboard".into(),
            Some('y'),
            Chosen::Patch(PatchAction::Copy),
        ));
        self.open_menu("Patch options", items);
        vec![]
    }

    /// Does `action` with the custom patch, first asking to stage or stash what it would
    /// otherwise clash with unless `confirmed`.
    fn patch_action(&mut self, action: PatchAction, confirmed: bool) -> Vec<Effect> {
        let Some(patch) = &self.patch else {
            return vec![];
        };
        let op = match action {
            PatchAction::Reset => {
                self.patch = None;
                return self.show_selected_diff();
            }
            PatchAction::Copy => {
                return vec![Effect::Core(Command::BuildPatch(patch.clone()))];
            }
            PatchAction::Apply { reverse } => {
                let stage = choices::files_to_stage_for(patch, self.files.files());
                if !stage.is_empty() && !confirmed {
                    self.confirm(
                        "Must stage files",
                        "Applying a patch to the index requires staging the unstaged \
                         files that are affected by the patch. Note that you might get \
                         conflicts when applying the patch. Continue?",
                        Confirmed::Patch(action),
                    );
                    return vec![];
                }
                PatchOp::Apply { reverse, stage }
            }
            PatchAction::NewCommit { before } => {
                if before
                    && let Some(refused) = self.commit_rules().split_patch_before(&patch.commit)
                {
                    return self.refuse(refused);
                }
                self.popups.show(Popup::CommitMessage(CommitMessage::new(
                    "",
                    "",
                    Purpose::PatchCommit { before },
                )));
                return vec![];
            }
            PatchAction::Remove => PatchOp::Remove,
            PatchAction::MoveTo(hash) => {
                if let Some(refused) = self.commit_rules().move_patch(&patch.commit, &hash) {
                    return self.refuse(refused);
                }
                PatchOp::MoveTo(hash)
            }
            PatchAction::IntoIndex => {
                let has_changes = self
                    .nested()
                    .has_changes_to_stash(StashKind::Tracked, self.files.files());
                if has_changes && !confirmed {
                    self.confirm(
                        "Must stash",
                        "Pulling a patch out into the index requires stashing and unstashing \
                         your changes. If something goes wrong, you'll be able to access your \
                         files from the stash. Continue?",
                        Confirmed::Patch(action),
                    );
                    return vec![];
                }
                PatchOp::IntoIndex
            }
        };
        self.start_rebase(RebaseOp::Patch {
            patch: patch.clone(),
            op,
        })
    }

    /// Continues `operation`, staging `stage` first.
    fn continue_operation(&mut self, operation: Operation, stage: Vec<BString>) -> Vec<Effect> {
        if stage.is_empty() {
            self.start_rebase(RebaseOp::Step(operation, OperationStep::Continue))
        } else {
            self.start_rebase(RebaseOp::StageAndContinue { operation, stage })
        }
    }

    /// lazygit's reword: the selected commit's message to edit in the commit message popup, or
    /// in git's editor.
    fn reword(&mut self, in_editor: bool) -> Vec<Effect> {
        let Some(commit) = self
            .commits
            .listed
            .items
            .get(self.commits.listed.list.selected)
        else {
            return vec![];
        };
        let hash = commit.hash.clone();
        if !in_editor {
            return vec![self.load_message(hash, MessageFor::Reword)];
        }
        if self.config.gui.skip_reword_in_editor_warning {
            return self.start_rebase(RebaseOp::RewordInEditor(hash));
        }
        self.confirm(
            "Reword in editor",
            "Are you sure you want to reword this commit in your editor?",
            Confirmed::Do(Task::Rebase(RebaseOp::RewordInEditor(hash))),
        );
        vec![]
    }

    /// Moves the selected commits past the one below or above them, as lazygit's `moveDown` and
    /// `moveUp` do: mid-rebase by moving their todos, otherwise by rebasing.
    fn move_commit(&mut self, down: bool) -> Vec<Effect> {
        let range = self.commits.listed.list.selected_range();
        if let Some(refused) = self.commit_rules().move_past(&range, down) {
            return self.refuse(refused);
        }
        let stack = self.update_ref_branches();
        let Some(destination) = Destination::next(&stack, *range.start(), *range.end(), down)
        else {
            return vec![];
        };
        self.move_commits_to(&range, destination, &stack)
    }

    /// Moves the commits at `range` to `destination`, among the branches of the `stack`.
    fn move_commits_to(
        &mut self,
        range: &RangeInclusive<usize>,
        destination: Destination,
        stack: &[Vec<String>],
    ) -> Vec<Effect> {
        match self.commit_rules().move_op(range, destination, stack) {
            Ok(op) => self.start_rebase(op),
            Err(refused) => self.refuse(refused),
        }
    }

    /// The branch that is checked out, or being rebased.
    fn branch_worked_on(&self) -> Option<&str> {
        self.current_branch().or(self.rebased_branch.as_deref())
    }

    fn current_branch(&self) -> Option<&str> {
        match &self.head {
            Some(Head::Branch(name)) => Some(name),
            _ => None,
        }
    }

    /// The branches of the stack below the checked-out one at each commit, which a rebase moves:
    /// none unless `rebase.updateRefs` is set, nor while something is under way.
    pub fn update_ref_branches(&self) -> Vec<Vec<String>> {
        if !self.updates_refs || self.operation.is_some() {
            return Vec::new();
        }
        poorgit_git::update_ref_branches(
            &self.commits.listed.items,
            &self.branches.items,
            self.current_branch(),
            &self.config.git.main_branches,
            &self.worktrees.items,
        )
    }

    /// lazygit's set-fixup-message menu, for a fixup todo of the rebase under way.
    fn set_fixup_message(&mut self) -> Vec<Effect> {
        let selected = self.commits.listed.list.selected;
        if let Some(refused) = self.commit_rules().set_fixup_message(selected) {
            return self.refuse(refused);
        }
        let Some(commit) = self.commits.listed.selected() else {
            return vec![];
        };
        let fixup = |flag: &str| {
            Chosen::Do(Task::Rebase(RebaseOp::ChangeTodos(vec![TodoChange {
                hash: commit.hash.clone(),
                command: TodoCommand::Fixup,
                flag: flag.to_owned(),
            }])))
        };
        let items = vec![
            (
                "Fixup and discard this commit's message",
                Some('f'),
                fixup(""),
            ),
            (
                "Fixup and use this commit's message",
                Some('c'),
                fixup("-C"),
            ),
        ];
        self.open_menu("Set fixup message", items);
        vec![]
    }

    /// lazygit's apply-fixup-commits menu: melding the `fixup!` commits of the current branch,
    /// or above the selected commit, into theirs.
    fn squash_above(&mut self) -> Vec<Effect> {
        if let Some(refused) = self.commit_rules().rebase() {
            return self.refuse(refused);
        }
        let Some(selected) = self.selected_commit() else {
            return vec![];
        };
        let above_selected = Chosen::Do(Task::Rebase(RebaseOp::Autosquash(FixupsOf::Above(
            selected.hash.clone(),
        ))));
        let in_branch = match self.commit_rules().squash_branch() {
            Some(refused) => Chosen::Refused(refused.into()),
            None => Chosen::Do(Task::Rebase(RebaseOp::Autosquash(FixupsOf::Branch))),
        };
        self.open_menu(
            "Apply fixup commits",
            vec![
                ("In current branch", Some('b'), in_branch),
                ("Above the selected commit", Some('a'), above_selected),
            ],
        );
        vec![]
    }

    fn commit_rules(&self) -> CommitRules<'_> {
        CommitRules {
            commits: &self.commits.listed.items,
            operation: self.operation,
        }
    }

    fn head_commit(&self) -> Option<String> {
        self.commit_rules().head().map(|commit| commit.hash.clone())
    }

    fn start_rebase(&mut self, op: RebaseOp) -> Vec<Effect> {
        self.start_losing_rebase(op, Vec::new(), self.head_commit())
    }

    /// Starts `op`, planned on the commit `head`, which asks first if it would lose more than is
    /// `accepted`.
    fn start_losing_rebase(
        &mut self,
        op: RebaseOp,
        accepted: Vec<DiscardLoss>,
        head: Option<String>,
    ) -> Vec<Effect> {
        self.send_change(Change::Rebase { op, accepted, head })
    }

    /// lazygit's tag prompt: the commit message panel naming a tag of `at`, or of `HEAD`.
    fn open_tag_popup(&mut self, at: Option<String>) {
        self.popups.show(Popup::CommitMessage(CommitMessage::new(
            "",
            "",
            Purpose::Tag { at },
        )));
    }

    fn change_stash(&mut self, op: StashOp) -> Vec<Effect> {
        self.change_stash_losing(op, Vec::new())
    }

    /// Does `op`, which asks first if it would lose more than is `accepted`.
    fn change_stash_losing(&mut self, op: StashOp, accepted: Vec<DiscardLoss>) -> Vec<Effect> {
        self.send_change(Change::Stash { op, accepted })
    }

    /// The mode under way, or the one to reset first, as lazygit's `GetActiveMode`.
    pub fn mode(&self) -> Option<Mode> {
        if self.marked_base.is_some() {
            Some(Mode::MarkedBase)
        } else {
            (!self.copied.shown().is_empty()).then_some(Mode::Copied)
        }
    }

    fn reset_mode(&mut self) {
        match self.mode() {
            Some(Mode::MarkedBase) => self.marked_base = None,
            Some(Mode::Copied) => self.copied = Copied::default(),
            None => {}
        }
    }

    /// lazygit's `CopyRange`: copies the selected commits, or uncopies them if all are copied,
    /// starting afresh when copying from another list, or once the last copied were pasted.
    fn copy_commits(&mut self) {
        let from = self.view(self.focused);
        fn commits(listed: &Listed<GitCommit>) -> (Vec<&String>, Vec<&String>) {
            let hashes: Vec<&String> = listed.items.iter().map(|commit| &commit.hash).collect();
            let selected = hashes.get(listed.list.selected_range());
            (hashes.clone(), selected.unwrap_or_default().to_vec())
        }
        let (hashes, selected) = match (from, &self.branch_commits) {
            (View::Reflog, _) => (
                self.reflog.items.iter().map(|entry| &entry.hash).collect(),
                self.reflog
                    .selected()
                    .map(|entry| &entry.hash)
                    .into_iter()
                    .collect(),
            ),
            (View::BranchCommits, Some(branch_commits)) => commits(&branch_commits.commits.listed),
            _ => commits(&self.commits.listed),
        };
        if self.copied.from != Some(from) || self.copied.pasted {
            self.copied = Copied {
                from: Some(from),
                ..Copied::default()
            };
        }
        let mut copied: HashSet<&String> = self.copied.hashes.iter().collect();
        if selected.iter().all(|hash| copied.contains(hash)) {
            for hash in &selected {
                copied.remove(hash);
            }
        } else {
            copied.extend(selected);
        }
        // In the list's order, newest first, as they are picked in reverse.
        let mut in_order = Vec::new();
        for hash in hashes {
            if copied.remove(hash) {
                in_order.push(hash.clone());
            }
        }
        self.copied.hashes = in_order;
    }

    /// lazygit's paste: cherry-picks the copied commits onto the checked-out branch, once
    /// confirmed, stashing the changes in the working tree around it.
    fn paste_commits(&mut self) {
        if self.copied.hashes.is_empty() {
            self.notice = Some("No copied commits".into());
            return;
        }
        self.confirm(
            "Cherry-pick",
            format!(
                "Are you sure you want to cherry-pick the {} copied commit(s) onto this branch?",
                self.copied.hashes.len()
            ),
            Confirmed::Do(Task::Rebase(RebaseOp::CherryPick(
                self.copied.hashes.iter().rev().cloned().collect(),
            ))),
        );
    }

    /// lazygit's revert of the selected commits, once confirmed, stashing the changes in the
    /// working tree around it.
    fn revert_commits(&mut self) {
        let range = self.commits.listed.list.selected_range();
        if let Some(refused) = self.commit_rules().revert(&range) {
            self.notice = Some(refused.into());
            return;
        }
        let Some(commits) = self.commits.listed.items.get(range) else {
            return;
        };
        let prompt = match commits {
            [commit] => format!(
                "Are you sure you want to revert {}?",
                short_hash(&commit.hash)
            ),
            _ => "Are you sure you want to revert the selected commits?".to_owned(),
        };
        let hashes = commits.iter().map(|commit| commit.hash.clone()).collect();
        self.confirm(
            "Revert commit",
            prompt,
            Confirmed::Do(Task::Rebase(RebaseOp::Revert(hashes))),
        );
    }

    /// lazygit's `viewCommits`: loads the selected branch's or tag's commits, to show in place of
    /// the branches.
    fn open_branch_commits(&mut self) -> Vec<Effect> {
        self.selected_ref()
            .map(|(reference, _)| open_commits(CommitsOf::new(reference)))
            .into_iter()
            .collect()
    }

    /// The full name of the branch or tag selected, which no other ref can be taken for, and its
    /// short one.
    fn selected_ref(&self) -> Option<(String, String)> {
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

    /// lazygit's discard menu for the selected files and directories: every change, or only the
    /// unstaged ones where there are staged ones too, or for a submodule, its uncommitted ones, or
    /// for a worktree, all of it.
    fn discard_changes(&mut self) {
        let nodes = self.selected_nodes();
        let files: Vec<File> = nodes
            .iter()
            .flat_map(|node| node.files())
            .cloned()
            .collect();
        let directories: Vec<BString> = nodes
            .iter()
            .filter(|node| !node.is_file())
            .map(|node| node.path().to_owned())
            .collect();
        let (all, unstaged) = match self.nested().discards(files, directories) {
            DiscardChoices::Submodule { path, reset } => {
                let label = "Stash uncommitted submodule changes and update";
                self.open_menu(path, [(label, None, Chosen::Discard(reset))]);
                return;
            }
            DiscardChoices::Worktree(worktree, remove) => {
                self.open_menu(
                    format!("Remove worktree '{}'?", worktree.name),
                    [("Remove worktree", Some('w'), Chosen::Discard(remove))],
                );
                return;
            }
            DiscardChoices::Files { all, unstaged } => (all, unstaged),
        };
        let unstaged = unstaged.map_or_else(|why| Chosen::Refused(why.into()), Chosen::Discard);
        let confirm = menu_key(&self.config.keybinding.files.confirm_discard);
        self.open_menu(
            "Discard changes",
            [
                ("Discard all changes", confirm, Chosen::Discard(all)),
                ("Discard unstaged changes", Some('u'), unstaged),
            ],
        );
    }

    /// lazygit's `createResetMenu`.
    fn open_reset_options(&mut self) {
        let to_head = |mode| Reset::To {
            to: "HEAD".into(),
            mode,
            head: self.head_commit(),
        };
        let everything = if self.submodules.items.is_empty() {
            "Nuke working tree"
        } else {
            "Nuke working tree (and reset submodules)"
        };
        let items = [
            (everything, 'x', Reset::Everything),
            ("Discard unstaged changes", 'u', Reset::Unstaged),
            ("Discard untracked files", 'c', Reset::Untracked),
            ("Discard staged changes", 'S', Reset::Staged),
            ("Soft reset", 's', to_head(ResetMode::Soft)),
            ("Mixed reset", 'm', to_head(ResetMode::Mixed)),
            ("Hard reset", 'h', to_head(ResetMode::Hard)),
        ];
        self.open_menu("Reset", items.map(reset_item));
    }

    /// lazygit's `CreateGitResetMenu`, for resets to `reference`, shown as `name`.
    fn open_reset_menu(&mut self, name: &str, reference: &str) {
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

    /// Starts `op`, which asks first if it would lose more than is `accepted`.
    fn discard(&mut self, op: DiscardOp, accepted: Vec<DiscardLoss>) -> Vec<Effect> {
        if let DiscardOp::Lines { ask, .. } = &op
            && (!ask || !accepted.is_empty())
        {
            self.carry_on_from(None);
        }
        self.send_change(Change::Discard { op, accepted })
    }

    /// Asks before `then` loses what it does.
    fn confirm_losing(&mut self, then: Confirmed) {
        let popup = losing_popup(then);
        if self.in_use() {
            let head = self.head.clone();
            let popup = Box::new(popup);
            self.popups.wait(Waiting::Losing { popup, head });
        } else {
            self.open(popup);
        }
    }

    fn nested(&self) -> Nested<'_> {
        Nested {
            submodules: &self.submodules.items,
            worktrees: &self.worktrees.items,
        }
    }

    /// lazygit's amend attribute menu for the selected commits: resetting or setting their
    /// author, or adding a co-author, `HEAD` alone by amending it, the rest by a rebase that stops
    /// at each in turn, as its `GenericAmend`.
    fn amend_attribute(&mut self) -> Vec<Effect> {
        let range = self.commits.listed.list.selected_range();
        if let Some(refused) = self.commit_rules().amend_attribute(&range) {
            return self.refuse(refused);
        }
        let Some(commits) = self.commits.listed.items.get(range) else {
            return vec![];
        };
        let oldest_first = commits.iter().rev();
        let hashes: Vec<String> = oldest_first.map(|commit| commit.hash.clone()).collect();
        let keys = &self.config.keybinding.amend_attribute;
        let prompt = |co_author: bool| Chosen::Prompt {
            title: if co_author {
                "Add co-author (must look like 'Name <Email>')"
            } else {
                "Set author (must look like 'Name <Email>')"
            }
            .into(),
            then: Prompted::Author {
                co_author,
                hashes: hashes.clone(),
            },
        };
        let items = [
            (
                "Reset author",
                menu_key(&keys.reset_author),
                Chosen::Do(Task::Rebase(RebaseOp::AmendAttribute {
                    hashes: hashes.clone(),
                    attribute: AuthorChange::Reset,
                })),
            ),
            ("Set author", menu_key(&keys.set_author), prompt(false)),
            ("Add co-author", menu_key(&keys.add_co_author), prompt(true)),
        ];
        self.open_menu("Amend commit attribute", items);
        vec![]
    }

    /// The selected file, if it has merge conflicts.
    fn selected_conflict(&self) -> Option<&File> {
        self.selected_node()?
            .file
            .as_ref()
            .filter(|file| file.has_merge_conflicts())
    }

    /// lazygit's merge of the selected branch into the checked-out one, once the repository says
    /// how it would go.
    fn merge_into_current_branch(&mut self) -> Vec<Effect> {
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
    fn open_rebase_menu(&mut self, branch: &str, name: &str, base_branch: Option<String>) {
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
    fn open_upstream_options(&mut self, name: &str, base_branch: Option<String>) {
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
    fn open_merge_menu(&mut self, branch: &str, plan: MergePlan) {
        let merges = choices::merges(
            plan,
            branch,
            self.branch_worked_on().unwrap_or("HEAD"),
            self.files.files(),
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
    fn delete(&mut self, deletion: BranchDeletion) -> Vec<Effect> {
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
                self.open(Popup::Confirm {
                    title: "Force delete branch".into(),
                    prompt,
                    offset: 0,
                    then: Confirmed::DeleteBranches(BranchDeletion {
                        force: true,
                        ..deletion
                    }),
                });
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
    fn offer_branch_deletion(&mut self) {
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
    fn delete_branches(&mut self, upstreams: Vec<NewUpstream>) -> Vec<Effect> {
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
    fn confirm_remote_deletion(&mut self, branches: Vec<NewUpstream>) {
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
    fn fast_forward(&mut self, branches: &[Branch]) -> Option<Vec<Effect>> {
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

    /// Sends `op`, unless it was the last change sent and isn't done, as if a key was pressed
    /// twice.
    fn sync(&mut self, op: SyncOp) -> Vec<Effect> {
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

    fn changed_since_syncs(&mut self) {
        for syncing in &mut self.syncing {
            syncing.changed_since = true;
        }
    }

    /// Shows `status` on `items` while it is under way, as lazygit's `WithInlineStatus`: if the
    /// first is in sight as it starts, else in the footer.
    fn start_on(&mut self, status: &str, items: Vec<Item>) {
        let height = self.panel_height(Panel::Branches);
        let in_sight = items.first().is_some_and(|item| match item {
            Item::Branch(name) => {
                self.view(Panel::Branches) == View::LocalBranches
                    && self
                        .branches
                        .visible(height)
                        .any(|branch| &branch.name == name)
            }
            Item::Remote(name) => {
                self.view(Panel::Branches) == View::Remotes
                    && self
                        .remotes
                        .visible(height)
                        .any(|remote| &remote.name == name)
            }
            Item::RemoteBranch(_) => {
                self.view(Panel::Branches) == View::RemoteBranches
                    && self.remote_branches.as_ref().is_some_and(|open| {
                        open.branches
                            .visible(height)
                            .any(|branch| Item::remote_branch(&open.remote, &branch.name) == *item)
                    })
            }
            Item::Tag(name) => {
                self.view(Panel::Branches) == View::Tags
                    && self.tags.visible(height).any(|tag| &tag.name == name)
            }
            Item::Worktree(path) => {
                self.view(Panel::Files) == View::Worktrees
                    && self
                        .worktrees
                        .visible(self.panel_height(Panel::Files))
                        .any(|worktree| &worktree.path == path)
            }
        });
        self.statuses.start_on(status, items, in_sight);
    }

    fn stage_all_then(&mut self, commit: Commit) -> Vec<Effect> {
        self.commit_once_staged = Some(commit);
        self.send_change(Change::StageAll)
    }

    /// Commits as `commit` says, as lazygit's `WithEnsureCommittableFiles` does: with nothing
    /// staged, it stages everything first, asking unless `gui.skipNoStagedFilesWarning`.
    fn commit(&mut self, commit: Commit) -> Vec<Effect> {
        let files = self.files.files();
        if files.is_empty() {
            return self.refuse("No files staged");
        }
        if files.iter().any(File::has_staged_changes) {
            return self.start_commit(commit);
        }
        if self.config.gui.skip_no_staged_files_warning {
            return self.stage_all_then(commit);
        }
        self.confirm(
            "No files staged",
            "You have not staged any files. Commit all files?",
            Confirmed::StageAllThen(commit),
        );
        vec![]
    }

    /// Commits the staged changes as `commit` says.
    fn start_commit(&mut self, commit: Commit) -> Vec<Effect> {
        match commit {
            Commit::Message { skip_hooks } => {
                let (summary, description) = match &self.preserved_message {
                    (summary, description) if !summary.is_empty() || !description.is_empty() => {
                        (summary.clone(), description.clone())
                    }
                    _ if skip_hooks => (self.config.git.skip_hook_prefix.clone(), String::new()),
                    _ => (String::new(), String::new()),
                };
                self.open(Popup::CommitMessage(CommitMessage::new(
                    &summary,
                    &description,
                    Purpose::Commit { skip_hooks },
                )));
                vec![]
            }
            Commit::Amend => self.send_change(Change::Commit(CommitOp::Amend)),
            Commit::InEditor => {
                // What is written in the editor can't be told apart from what was preserved.
                self.preserved_message = (String::new(), String::new());
                self.send_change(Change::Commit(CommitOp::InEditor))
            }
            Commit::AmendTo(hash) => self.start_rebase(RebaseOp::AmendTo(hash)),
            Commit::Fixup(hash) => self.start_rebase(RebaseOp::CreateFixup(hash)),
            Commit::AmendOf(hash) => {
                vec![self.load_message(hash, MessageFor::Amend { with_changes: true })]
            }
        }
    }

    /// Focuses `pane` and starts its selection, switching the renderer to
    /// `git.focusedDiffRenderer` as the diff panes take focus.
    fn focus_pane(&mut self, pane: PaneId) -> Vec<Effect> {
        self.leave_command_log();
        self.focused_pane = pane;
        let effects = if self.main_focused {
            vec![]
        } else {
            self.main_focused = true;
            self.switch_to_focused_renderer();
            self.show_selected_diff()
        };
        self.establish_selection(pane);
        effects
    }

    /// Whether a selection in `pane` starts as a hunk.
    fn hunk_mode(&self, pane: PaneId, rows: &[SelectRow]) -> bool {
        let complete = self
            .pane(pane)
            .shown
            .as_ref()
            .is_some_and(|shown| shown.done);
        selection::hunk_mode_applies(rows, self.config.gui.use_hunk_mode_in_diff_view, complete)
    }

    /// Starts the selection of `pane` on what it shows, as it takes focus.
    fn establish_selection(&mut self, pane: PaneId) {
        let selection = self.initial_selection(pane);
        let pane = self.pane_mut(pane);
        pane.once_read = None;
        pane.selection = selection;
    }

    fn initial_selection(&self, pane: PaneId) -> Option<Selection> {
        let rows = self.pane(pane).select_rows();
        let hunks = self.hunk_mode(pane, &rows);
        let visible = self.pane(pane).visible_rows(self.page(pane));
        selection::establish(&rows, visible, hunks)
    }

    /// Changes the focused pane's selection, if it has one, and brings it into view.
    fn move_selection(
        &mut self,
        change: impl FnOnce(Selection, &[SelectRow]) -> Selection,
    ) -> Vec<Effect> {
        self.change_selection(change, DiffPane::select)
    }

    /// Changes the focused pane's selection, if it has one, by a step, and scrolls with it.
    fn step_selection(
        &mut self,
        change: impl FnOnce(Selection, &[SelectRow]) -> Selection,
    ) -> Vec<Effect> {
        let scroll_off = self.config.gui.scroll_off();
        self.change_selection(change, |pane, selection, page| {
            pane.step(selection, page, scroll_off)
        })
    }

    /// Steps to the next line or block of the focused pane, or the one before, once the rest of a
    /// block too tall for the pane has been scrolled through.
    fn step_through_diff(&mut self, down: bool) -> Vec<Effect> {
        let id = self.focused_pane;
        let page = self.page(id);
        let pane = self.pane_mut(id);
        if pane.read_through_block(page, down) {
            pane.once_read = None;
            return pane.read_more(page);
        }
        let before = pane.selection;
        let by = if down { 1 } else { -1 };
        let effects = self.step_selection(|selection, rows| selection::step(selection, rows, by));
        let pane = self.pane_mut(id);
        if !down && pane.selection != before {
            pane.show_end_of_tall_block(page);
        }
        effects
    }

    /// Has the focused pane `select` its selection as `change` leaves it, if it has one.
    fn change_selection(
        &mut self,
        change: impl FnOnce(Selection, &[SelectRow]) -> Selection,
        select: impl FnOnce(&mut DiffPane, Selection, usize) -> Vec<Effect>,
    ) -> Vec<Effect> {
        let id = self.focused_pane;
        let page = self.page(id);
        let pane = self.pane_mut(id);
        let Some(selection) = pane.selection else {
            return vec![];
        };
        let selection = change(selection, &pane.select_rows());
        pane.once_read = None;
        select(pane, selection, page)
    }

    /// Stages the files of `nodes`, or unstages them if there is nothing left to stage.
    fn toggle_staged(&self, nodes: &[&Node]) -> Vec<Effect> {
        let files: Vec<File> = nodes
            .iter()
            .flat_map(|node| node.files())
            .cloned()
            .collect();
        if files.is_empty() {
            return vec![];
        }
        vec![Effect::Core(Command::Change(Change::ToggleStaged(files)))]
    }

    /// Stages what the focused pane has selected, or unstages it in the staged pane. Whole units
    /// or entities go through the renderer's `entityStageCommand` or `entityPatchCommand` where it
    /// has one, since the renderer knows where one ends better than the lines of a diff can say.
    fn stage(&mut self) -> Vec<Effect> {
        if let Some(source) = self.patch_source(PaneId::Main) {
            return self.toggle_patch_lines(source);
        }
        // The last one is still to land; acting before it has would act on the diff as it was.
        if self.carry_on.is_some() || !self.diffs_files() {
            return vec![];
        }
        let selection = self.pane(self.focused_pane).selection;
        if let Some(blocks) = selection
            .filter(Selection::selects_blocks)
            .map(|selection| selection.blocks())
            && let Ok(stage) = self.entity_stage(blocks == Blocks::Hunks)
        {
            return self.start_staging_entities(stage);
        }
        // A patch is placed by its context lines; without them git can't apply it.
        if self.config.git.diff_context_size == 0 {
            return self.refuse_without_context("Staging or unstaging changes");
        }
        match self.selected_lines() {
            Ok(files) if files.is_empty() => vec![],
            Ok(files) => {
                self.carry_on_from(None);
                self.send_change(Change::Stage(files))
            }
            Err(error) => {
                self.notice = Some(error);
                vec![]
            }
        }
    }

    /// Discards the lines the focused pane has selected, from the working tree or the commit whose
    /// diff it is, or in the staged pane unstages what it has, which loses nothing.
    fn discard_lines(&mut self) -> Vec<Effect> {
        if self.focused_pane == PaneId::Secondary {
            return self.stage();
        }
        if let Some(source) = self.patch_source(PaneId::Main) {
            if self.config.git.diff_context_size == 0 {
                return self.refuse_without_context("Removing lines from a commit");
            }
            self.confirm_discarding_commit_lines(source);
            return vec![];
        }
        if self.carry_on.is_some() {
            return vec![];
        }
        if self.config.git.diff_context_size == 0 {
            return self.refuse_without_context("Discarding changes");
        }
        match self.selected_lines() {
            Ok(files) if files.is_empty() => vec![],
            Ok(files) => {
                let ask = !self.config.gui.skip_discard_change_warning;
                self.discard(DiscardOp::Lines { files, ask }, Vec::new())
            }
            Err(error) => self.refuse(error),
        }
    }

    /// `stageEntity` and `stageChangeUnit`: stages the entities, or the change units, of the
    /// selected rows, or unstages them in the staged pane.
    fn stage_by_entity(&mut self, by_unit: bool) -> Vec<Effect> {
        if self.carry_on.is_some() || !self.diffs_files() {
            return vec![];
        }
        match self.entity_stage(by_unit) {
            Ok(stage) => self.start_staging_entities(stage),
            Err(error) => {
                self.notice = Some(error);
                vec![]
            }
        }
    }

    /// `showConsumers`: asks the renderer that drew the focused pane what depends on the entity
    /// of the selected row.
    fn show_consumers(&mut self) -> Vec<Effect> {
        if !self.capabilities.consumers {
            return self.refuse("Consumers are disabled");
        }
        match self.consumers_request() {
            Ok(request) => {
                self.statuses.start(FINDING_CONSUMERS);
                vec![Effect::Core(Command::FindConsumers(request))]
            }
            Err(error) => self.refuse(error),
        }
    }

    /// Asks for a comment on the selected lines of the focused pane.
    fn comment_to_agent(&mut self) -> Vec<Effect> {
        if !self.capabilities.agents {
            return self.refuse("Agents are disabled");
        }
        match self.comment_on() {
            Ok(on) => {
                let files = match &on {
                    CommentOn::Changes(files) => files.iter().map(|(_, lines)| lines).collect(),
                    CommentOn::Commit { files, .. } | CommentOn::Range { files, .. } => {
                        files.iter().collect::<Vec<_>>()
                    }
                };
                let title = match files.as_slice() {
                    [file] => format!("Comment on {} {}", file.path, file.describe()),
                    files => format!("Comment on {} files", files.len()),
                };
                self.write(title.trim_end().to_owned(), Written::AgentComment(on));
                vec![]
            }
            Err(error) => self.refuse(error),
        }
    }

    fn comment_on(&self) -> Result<CommentOn, String> {
        let pane = self.pane(self.focused_pane);
        let (Some(selection), Some(shown)) = (pane.selection, &pane.shown) else {
            return Err("There are no lines of a file to comment on".into());
        };
        let files = FileLines::of(shown.selected_lines(selection));
        match self.patch_commit(&shown.diff.request.source) {
            Some(hash) if !files.is_empty() => Ok(CommentOn::Commit {
                hash: hash.to_owned(),
                files,
            }),
            _ => shown.diff.comment_on(files, self.files.files()),
        }
    }

    /// Forgets the draft if it is `comment`, and not one typed since.
    fn forget_draft(&mut self, comment: &AgentComment) {
        self.unsent.take_if(|unsent| {
            unsent.then.is_for_agent() && unsent.input.text().trim() == comment.text
        });
    }

    fn find_agents(&mut self, comment: AgentComment) -> Effect {
        self.statuses.start(FINDING_AGENTS);
        self.unaddressed = Some(comment);
        Effect::Core(Command::FindAgents)
    }

    /// Offers the `agents`, with none selected that may have nothing to do with the repository:
    /// those come after copying the comment.
    fn open_agents_menu(&mut self, comment: AgentComment, found: Agents) {
        let item = |agent, section| agent_item(agent, section, comment.clone());
        let mut items: Vec<MenuItem> = (found.in_repository.into_iter())
            .map(|agent| item(agent, "In this repository"))
            .collect();
        items.push(MenuItem {
            label: "Copy to clipboard".into(),
            keys: vec![Key::new(KeyCode::Char('y'))],
            section: Some("No agent"),
            then: Chosen::CopyComment(comment.clone()),
        });
        items.extend((found.nearby.into_iter()).map(|agent| item(agent, "Nearby")));
        if !found.elsewhere.is_empty() {
            items.push(MenuItem {
                label: format!("Agents in other folders ({})…", found.elsewhere.len()),
                keys: vec![Key::new(KeyCode::Char('o'))],
                section: Some(ELSEWHERE),
                then: Chosen::AgentsElsewhere {
                    agents: found.elsewhere,
                    comment,
                },
            });
        }
        self.open_items_menu("Send comment to", items);
    }

    /// The renderer that drew the focused pane, if `can` says it can act.
    fn acting_renderer(&self, can: impl Fn(&DiffRenderer) -> bool) -> Option<usize> {
        let shown = self.pane(self.focused_pane).shown.as_ref()?;
        let index = shown.diff.request.renderer?;
        let renderer = self.config.git.diff_renderers.get(index)?;
        can(renderer).then_some(index)
    }

    fn consumers_request(&self) -> Result<ConsumersRequest, &'static str> {
        let pane = self.pane(self.focused_pane);
        let renderer = self
            .acting_renderer(|renderer| !renderer.consumers_command.trim().is_empty())
            .ok_or("The diff renderer has no consumersCommand")?;
        let (Some(selection), Some(shown)) = (pane.selection, &pane.shown) else {
            return Err(NO_ENTITY);
        };
        let lines = shown.diff_lines();
        let (line, entity) = lines
            .get(selection.cursor)
            .into_iter()
            .flatten()
            .find_map(|line| Some((line, line.entity.as_ref()?)))
            .ok_or(NO_ENTITY)?;
        Ok(ConsumersRequest {
            renderer,
            entity: entity.id.clone(),
            path: line.path.clone(),
            depth: 1,
        })
    }

    fn popup_key(&mut self, key: &Key) -> Vec<Effect> {
        if !self.popups.is_read() {
            return vec![];
        }
        if matches!(self.popups.shown(), Some(Popup::Menu(menu)) if menu.filters_as_typed)
            && key.types_text()
            && !self.drives_filtered_menu(key)
        {
            let mut effects = self.start_search();
            effects.extend(self.prompt_key(key));
            return effects;
        }
        let body = self.body_area();
        let keys = &self.config.keybinding.universal;
        match self.popups.shown_mut() {
            Some(Popup::Consumers(_)) => self.consumers_key(key),
            Some(Popup::Confirm {
                title,
                prompt,
                offset,
                then,
            }) => {
                let text = view::confirmation_text(prompt, then, body);
                let outcome = MessageBox::new(title, &text).key(keys, key, body, offset);
                let then = then.clone();
                match outcome {
                    Outcome::Confirmed => {
                        self.popups.close();
                        self.confirmed(then)
                    }
                    Outcome::Closed => {
                        self.popups.close();
                        if let Confirmed::LosingRebase { op, .. } = then {
                            self.reopen_message(op);
                        }
                        vec![]
                    }
                    Outcome::Stays => vec![],
                }
            }
            Some(Popup::Alert {
                title,
                message,
                offset,
            }) => {
                match MessageBox::new(title, message).key(keys, key, body, offset) {
                    Outcome::Confirmed | Outcome::Closed => {
                        self.popups.close();
                    }
                    Outcome::Stays => {}
                }
                vec![]
            }
            Some(Popup::CommitMessage(_)) => self.commit_message_key(key),
            Some(Popup::TextBox(_)) => self.text_box_key(key),
            Some(Popup::Threads(_)) => self.threads_key(key),
            Some(Popup::Menu(_)) => self.menu_key(key),
            Some(Popup::Credential { input, .. }) => {
                // As lazygit, closing the popup answers with nothing rather than stopping git.
                let answer = match text_field::key(input, key, &keys.confirm, &keys.return_) {
                    Outcome::Confirmed => input.text().to_owned(),
                    Outcome::Closed => String::new(),
                    Outcome::Stays => return vec![],
                };
                self.popups.close();
                vec![Effect::Core(Command::AnswerCredential(answer))]
            }
            Some(Popup::Prompt { input, then, .. }) => {
                match text_field::key(input, key, &keys.confirm, &keys.return_) {
                    Outcome::Confirmed => {
                        let (text, then) = (input.text().to_owned(), then.clone());
                        self.popups.close();
                        self.prompted(&text, then)
                    }
                    Outcome::Closed => {
                        self.popups.close();
                        vec![]
                    }
                    Outcome::Stays => vec![],
                }
            }
            None => vec![],
        }
    }

    /// Does what was asked about, now that the answer is yes.
    fn confirmed(&mut self, then: Confirmed) -> Vec<Effect> {
        match then {
            Confirmed::Do(task) => self.carry_out(task),
            Confirmed::StageAllThen(commit) => self.stage_all_then(commit),
            Confirmed::DeleteBranches(deletion) => self.delete(deletion),
            Confirmed::CheckoutCommit(hash) => self.checkout(BranchOp::Checkout(hash)),
            Confirmed::Checkout(checkout) => {
                self.show_local_branches_and_send(Change::Checkout(checkout))
            }
            Confirmed::DeleteComment { pull_request, id } => {
                self.statuses.start(DELETING);
                vec![Effect::Core(Command::DeleteComment { pull_request, id })]
            }
            Confirmed::SendReview(request) => self.send_review(*request),
            Confirmed::DeleteTag(name) => self.send_change(Change::Tag(TagOp::Delete(name))),
            Confirmed::Undo { step, redo, head } => {
                self.send_change(Change::Undo { step, redo, head })
            }
            Confirmed::RemoveRemote(name) => {
                self.send_change(Change::Remote(RemoteOp::Remove(name)))
            }
            Confirmed::Leave(Leaving::Quit) => {
                self.quit = true;
                vec![Effect::Core(Command::DropWaiting)]
            }
            Confirmed::Leave(Leaving::Open(opening)) => vec![Effect::OpenRepo {
                opening,
                drop_waiting: true,
            }],
            Confirmed::SwitchWorktree(path) => self.leave(Leaving::Open(Opening {
                path,
                going: Going::Across,
                open_on: Some(OpenOn::LocalBranches),
            })),
            Confirmed::Stash { op, accepted } => self.change_stash_losing(op, accepted),
            Confirmed::ContinueAfterConflicts(operation) => {
                vec![Effect::Core(Command::FindUnstaged(operation))]
            }
            Confirmed::StageAndContinue { operation, stage } => {
                self.continue_operation(operation, stage)
            }
            Confirmed::Discard { op, accepted } => self.discard(op, accepted),
            Confirmed::DiscardFromCommit { hash, paths } => {
                self.start_rebase(RebaseOp::DiscardFromCommit { hash, paths })
            }
            Confirmed::DiscardLinesFromCommit(patch) => self.start_rebase(RebaseOp::Patch {
                patch,
                op: PatchOp::Remove,
            }),
            Confirmed::LosingRebase { op, accepted, head } => {
                self.start_losing_rebase(op, accepted, head)
            }
            Confirmed::DiscardPatch(toggle) => {
                self.patch = None;
                self.toggle_patch(toggle)
            }
            Confirmed::Patch(action) => self.patch_action(action, true),
        }
    }

    fn carry_out(&mut self, task: Task) -> Vec<Effect> {
        match task {
            Task::Commit(commit) => self.commit(commit),
            Task::Rebase(op) => self.start_rebase(op),
            Task::Branch(BranchOp::Delete(deletion)) => self.delete(deletion),
            Task::Branch(op) => self.send_change(Change::Branch(op)),
            Task::Sync(op) => self.sync(op),
        }
    }

    /// Does what the menu item picked does.
    fn chosen(&mut self, chosen: Chosen) -> Vec<Effect> {
        match chosen {
            Chosen::Act(action) => self.act(action),
            Chosen::Do(task) => self.carry_out(task),
            Chosen::EditMessage { hash, then } => vec![self.load_message(hash, then)],
            Chosen::Refused(why) => self.refuse(why),
            Chosen::CancelChange { id, name } => self.cancel_change(id, &name),
            Chosen::MergeFile(path, strategy) => {
                let mut effects = self.leave_main();
                effects.extend(self.send_change(Change::MergeFile { path, strategy }));
                effects
            }
            Chosen::ResolveConflict { path, resolution } => {
                self.send_change(Change::ResolveConflict { path, resolution })
            }
            Chosen::SendComment { agent, comment } => {
                self.statuses.start(SENDING_COMMENT);
                vec![Effect::Core(Command::SendComment { agent, comment })]
            }
            Chosen::CopyComment(comment) => {
                self.forget_draft(&comment);
                vec![Effect::Copy {
                    text: comment.message(),
                    what: "Comment",
                }]
            }
            Chosen::AgentsElsewhere { agents, comment } => {
                let items = agents
                    .into_iter()
                    .map(|agent| agent_item(agent, ELSEWHERE, comment.clone()))
                    .collect();
                self.open_items_menu("Send comment to", items);
                vec![]
            }
            Chosen::MergeTool => self.send_change(Change::Commit(CommitOp::MergeTool)),
            Chosen::ViewCommits(of) => vec![open_commits(of)],
            Chosen::DeleteBranches(upstreams) => self.delete_branches(upstreams),
            Chosen::DeleteRemoteBranches(branches) => {
                self.confirm_remote_deletion(branches);
                vec![]
            }
            Chosen::SetUpstream(branch) => {
                self.ask_for_upstream(&branch.clone(), Prompted::SetUpstream { branch });
                vec![]
            }
            Chosen::CreatePullRequest { from, into } => self.create_pull_request(&from, &into),
            Chosen::SetGithubBaseRemote(remote) => {
                self.send_change(Change::SetGithubBaseRemote(remote))
            }
            Chosen::DeleteComment {
                pull_request,
                comment,
            } => {
                self.confirm_deleting_comment(pull_request, comment);
                vec![]
            }
            Chosen::SubmitReview(pull_request, verdict) => {
                let number = pull_request.summary.number;
                let title = match verdict {
                    Verdict::Comment => format!("Review #{number} with a summary (optional)"),
                    Verdict::Approve => format!("Approve #{number} with a summary (optional)"),
                    Verdict::RequestChanges => format!("Request changes to #{number}"),
                };
                self.write(
                    title,
                    Written::Review {
                        pull_request,
                        verdict,
                    },
                );
                vec![]
            }
            Chosen::MergePullRequest(pull_request, merge) => {
                self.ask_to_merge(pull_request, merge);
                vec![]
            }
            Chosen::ChangeBase(pull_request, base) => self.send_review(ReviewRequest {
                pull_request,
                change: ReviewChange::ChangeBase(base),
            }),
            Chosen::PickPullRequestRemote { from } => self.pick_pull_request_remote(from),
            Chosen::PickPullRequestBranch { from, remote } => {
                self.pick_pull_request_branch(from, &remote)
            }
            Chosen::ResetTo { name, reference } => {
                self.open_reset_menu(&name, &reference);
                vec![]
            }
            Chosen::RebaseOnto { name, reference } => vec![Effect::Core(Command::PlanRebase {
                branch: reference,
                name,
            })],
            Chosen::Discard(op) => self.discard(op, Vec::new()),
            Chosen::Prompt { title, then } => {
                self.ask(title, "", then);
                vec![]
            }
            Chosen::Step(operation, OperationStep::Continue) => {
                let Some(merge) = &self.aborted_merge else {
                    return self.continue_operation(operation, Vec::new());
                };
                self.confirm(
                    "Continue",
                    without_merge_prompt(merge),
                    Confirmed::StageAndContinue {
                        operation,
                        stage: Vec::new(),
                    },
                );
                vec![]
            }
            Chosen::Step(operation, OperationStep::Abort) => {
                let files = self
                    .nested()
                    .files_to_discard_before_abort(operation, self.files.files());
                if files.is_empty() {
                    return self.start_rebase(RebaseOp::Step(operation, OperationStep::Abort));
                }
                let name = wording::operation_name(operation);
                let paths: Vec<String> = files.iter().map(|file| file.path.to_string()).collect();
                self.confirm(
                    format!("Abort {name}"),
                    format!(
                        "Aborting {name} also discards the unstaged changes of these files. Are \
                         you sure?\n\n- {}",
                        paths.join("\n- ")
                    ),
                    Confirmed::Do(Task::Rebase(RebaseOp::DiscardAndAbort { operation, files })),
                );
                vec![]
            }
            Chosen::Step(operation, step) => self.start_rebase(RebaseOp::Step(operation, step)),
            Chosen::Patch(action) => self.patch_action(action, false),
            // As lazygit's extras menu, whose toggle also leaves the log it hides.
            Chosen::ToggleCommandLog => {
                let shown = !self.command_log.shown();
                self.command_log.set_shown(shown);
                if !shown {
                    self.leave_command_log();
                }
                vec![Effect::RememberCommandLog { hidden: !shown }]
            }
            Chosen::FocusCommandLog => {
                self.command_log.set_shown(true);
                self.command_log.focused = true;
                if self.release_main() {
                    self.show_selected_diff()
                } else {
                    vec![]
                }
            }
            Chosen::ViewConflicts => {
                self.files_tab = FilesTab::Files;
                self.focus_side_panel(Panel::Files)
            }
        }
    }

    /// A key while a menu is open: picking an item, moving through them, or closing it.
    fn menu_key(&mut self, key: &Key) -> Vec<Effect> {
        let body = self.body_area();
        let keys = &self.config.keybinding.universal;
        let Some(Popup::Menu(menu)) = self.popups.shown_mut() else {
            return vec![];
        };
        let by_key = menu
            .items
            .items
            .iter()
            .filter(|_| !menu.filters_as_typed)
            .find(|item| item.keys.contains(key));
        let page = layout::popup_rows(body).saturating_sub(menu.filter_rows().into());
        let list = view::menu_list(&view::menu_rows(menu, body));
        let selected = list
            .row(menu.items.list.selected)
            .and_then(|row| list.index(list.key(keys, key, row, page)?));
        let chosen = if let Some(item) = by_key {
            Some(item.then.clone())
        } else if keys.confirm.contains(key) {
            menu.items.selected().map(|item| item.then.clone())
        } else {
            if let Some(selected) = selected {
                menu.items.list.selected = selected;
            } else if keys.scroll_left.contains(key) {
                menu.left = menu.left.saturating_sub(layout::popup_text_width(body) / 3);
            } else if keys.scroll_right.contains(key) {
                menu.left += layout::popup_text_width(body) / 3;
            } else if keys.start_search.contains(key) {
                return self.start_search();
            } else if keys.return_.contains(key) {
                if menu.items.filter().is_some() {
                    menu.items.set_filter(None);
                } else {
                    self.popups.close();
                }
            }
            None
        };
        match chosen {
            Some(chosen) => {
                self.popups.close();
                self.chosen(chosen)
            }
            None => vec![],
        }
    }

    /// The prompt of the filter row under the open menu, if it filters as it is typed and the
    /// filtering has started.
    pub fn menu_filter(&self) -> Option<&SearchPrompt> {
        self.prompt.as_ref().filter(
            |_| matches!(self.popups.shown(), Some(Popup::Menu(menu)) if menu.filters_as_typed),
        )
    }

    /// Whether `key` moves through or picks from a menu that filters as it is typed, rather than
    /// being typed into its filter. As in the fork, the menu's own keys drive it until the
    /// filtering starts, and then only those that type nothing.
    fn drives_filtered_menu(&self, key: &Key) -> bool {
        let keys = &self.config.keybinding.universal;
        matches!(self.popups.shown(), Some(Popup::Menu(menu)) if menu.filters_as_typed)
            && (self.prompt.is_none() || !key.types_text())
            && [
                &keys.confirm,
                &keys.prev_item,
                &keys.next_item,
                &keys.prev_page,
                &keys.next_page,
                &keys.goto_top,
                &keys.goto_bottom,
                &keys.scroll_left,
                &keys.scroll_right,
            ]
            .iter()
            .any(|binding| binding.contains(key))
    }

    /// A key while comments are read: scrolling, showing the next thread, replying to the one
    /// shown, or closing them.
    fn threads_key(&mut self, key: &Key) -> Vec<Effect> {
        let body = self.body_area();
        let keys = &self.config.keybinding.universal;
        let picture_rows = self.picture_rows();
        let Some(Popup::Threads(reader)) = self.popups.shown_mut() else {
            return vec![];
        };
        let Some(thread) = reader.thread() else {
            return vec![];
        };
        if self.config.keybinding.main.comment.contains(key) {
            let reader = reader.clone();
            self.reply(reader);
            return vec![];
        }
        let look = Look {
            theme: &self.theme,
            tab_width: self.config.gui.tab_width,
            pictures: &self.pictures,
            picture_rows,
        };
        let (page, rows) = view::thread_page_and_rows(body, thread, look);
        let Some(scroll) = Scroll::by_key(keys, key, page) else {
            let last = reader.threads.len() - 1;
            let shown = if keys.prev_block.contains(key) {
                reader.shown.saturating_sub(1)
            } else if keys.next_block.contains(key) {
                (reader.shown + 1).min(last)
            } else {
                if keys.return_.contains(key) || keys.confirm.contains(key) {
                    self.main.go_back(reader.before);
                    self.popups.close();
                }
                return vec![];
            };
            if shown == reader.shown {
                return vec![];
            }
            reader.shown = shown;
            reader.offset = 0;
            let thread = reader.threads[shown].clone();
            return self.select_thread(&thread);
        };
        reader.offset = scroll.apply(reader.offset, page, rows);
        vec![]
    }

    /// A key while a box to type text in is open: typing, sending it, or closing it with the text
    /// kept for next time. A reply then goes back to the comments it is to.
    fn text_box_key(&mut self, key: &Key) -> Vec<Effect> {
        let keys = &self.config.keybinding.universal;
        let Some(Popup::TextBox(text_box)) = self.popups.shown_mut() else {
            return vec![];
        };
        let sends = match text_field::key(
            &mut text_box.input,
            key,
            &keys.confirm_in_editor,
            &keys.return_,
        ) {
            Outcome::Confirmed => true,
            Outcome::Closed => false,
            Outcome::Stays => return vec![],
        };
        let Some(Popup::TextBox(text_box)) = self.popups.close() else {
            return vec![];
        };
        let is_empty = text_box.input.text().trim().is_empty();
        if !sends {
            if let Written::Reply(reader) = &text_box.then
                && self.review_page().is_none()
            {
                self.popups.show(Popup::Threads(reader.clone()));
            }
            if !is_empty {
                self.unsent = Some(text_box);
            }
            return vec![];
        }
        if let Some(refused) = text_box.then.refuses_empty().filter(|_| is_empty) {
            self.popups.show(Popup::TextBox(text_box));
            return self.refuse(refused);
        }
        let text = text_box.input.text().trim().to_owned();
        let (pull_request, change) = match &text_box.then {
            Written::AgentComment(on) => {
                let on = on.clone();
                self.unsent = Some(text_box);
                return vec![Effect::Core(Command::WriteComment { on, text })];
            }
            Written::ReviewComment {
                pull_request,
                place,
            } => {
                let place = place.clone();
                (pull_request, ReviewChange::Comment { place, body: text })
            }
            Written::Reply(reader) => {
                let Some(thread) = reader.thread() else {
                    return self.refuse("There is no comment to reply to");
                };
                self.main.go_back(reader.before);
                let thread = thread.id.clone();
                (
                    &reader.pull_request,
                    ReviewChange::Reply { thread, body: text },
                )
            }
            Written::Review {
                pull_request,
                verdict,
            } => (
                pull_request,
                ReviewChange::Submit {
                    verdict: *verdict,
                    summary: text,
                },
            ),
            Written::Merge {
                pull_request,
                merge,
            } => {
                let (headline, body) = text.split_once('\n').unwrap_or((&text, ""));
                let message = MergeMessage {
                    headline: headline.trim_end().to_owned(),
                    body: body.trim_start_matches('\n').to_owned(),
                };
                let merge = Merge {
                    message: Some(message),
                    ..merge.clone()
                };
                (pull_request, ReviewChange::Merge(merge))
            }
        };
        let request = ReviewRequest {
            pull_request: pull_request.clone(),
            change,
        };
        self.sending_reviews.push((request.clone(), text_box));
        self.send_review(request)
    }

    fn send_review(&mut self, request: ReviewRequest) -> Vec<Effect> {
        self.statuses.start(SENDING);
        vec![Effect::Core(Command::Review(Box::new(request)))]
    }

    /// A key while the commit message popup is open: typing, switching between the summary
    /// and the description, committing, or closing it with the message kept for next time.
    fn commit_message_key(&mut self, key: &Key) -> Vec<Effect> {
        let Some(Popup::CommitMessage(popup)) = self.popups.shown_mut() else {
            return vec![];
        };
        let keys = &self.config.keybinding.universal;
        let confirm = keys.confirm_in_editor.contains(key)
            || (!popup.in_description && keys.confirm.contains(key));
        if keys.return_.contains(key) {
            let is_commit = matches!(popup.purpose, Purpose::Commit { .. });
            if is_commit && popup.message() != popup.initial {
                self.preserved_message = popup.message();
            }
            self.popups.close();
        } else if keys.toggle_panel.contains(key) {
            popup.in_description = !popup.in_description;
        } else if let (true, Purpose::Tag { at }) = (confirm, &popup.purpose) {
            let (name, message) = popup.message();
            if name.trim().is_empty() {
                return self.refuse("A tag needs a name");
            }
            let op = TagOp::Create {
                name: name.trim().to_owned(),
                at: at.clone(),
                message,
            };
            self.popups.close();
            return self.send_change(Change::Tag(op));
        } else if confirm {
            if popup.summary.text().trim().is_empty() {
                return self.refuse("You cannot commit without a commit message");
            }
            let skip_hooks = popup.skips_hooks(&self.config.git.skip_hook_prefix);
            let (summary, description) = popup.message();
            let op = match popup.purpose.clone() {
                Purpose::Reword { hash } => RebaseOp::Reword {
                    hash,
                    summary,
                    description,
                },
                Purpose::AmendCommit { hash, with_changes } => RebaseOp::CreateAmend {
                    hash,
                    summary,
                    description,
                    with_changes,
                },
                Purpose::PatchCommit { before } => {
                    let Some(patch) = self.patch.clone() else {
                        return self.refuse("There is no patch any more");
                    };
                    RebaseOp::Patch {
                        patch,
                        op: PatchOp::NewCommit {
                            before,
                            summary,
                            description,
                        },
                    }
                }
                Purpose::Commit { .. } | Purpose::Tag { .. } => {
                    self.popups.close();
                    // Kept until the commit succeeds, so that a failing hook doesn't lose it.
                    self.preserved_message = (summary.clone(), description.clone());
                    return self.send_change(Change::Commit(CommitOp::Commit {
                        summary,
                        description,
                        skip_hooks,
                    }));
                }
            };
            self.popups.close();
            return self.start_rebase(op);
        } else {
            popup.focused_mut().key(key);
        }
        vec![]
    }

    /// A key while the consumers popup is open: moving, opening a consumer in the editor,
    /// changing the depth, or closing it.
    fn consumers_key(&mut self, key: &Key) -> Vec<Effect> {
        let height = layout::popup_rows(self.body_area());
        let Some(Popup::Consumers(popup)) = self.popups.shown_mut() else {
            return vec![];
        };
        let keys = &self.config.keybinding.universal;
        let prompt = popup.prompt_rows();
        let selected = popup.list().key(keys, key, prompt + popup.selected, height);
        let outcome = if let Some(row) = selected {
            popup.selected = row - prompt;
            consumers::Outcome::Stay
        } else if keys.confirm.contains(key) {
            popup.confirm()
        } else if Key::parse("d").as_ref() == Some(key) {
            consumers::Outcome::Find(popup.request.deeper())
        } else if keys.return_.contains(key) || keys.quit.contains(key) {
            consumers::Outcome::Close
        } else {
            consumers::Outcome::Stay
        };
        match outcome {
            consumers::Outcome::Stay => vec![],
            consumers::Outcome::Close => {
                self.popups.close();
                vec![]
            }
            consumers::Outcome::Edit { path, line } => {
                self.popups.close();
                vec![Effect::Edit {
                    paths: vec![path],
                    line: Some(line),
                    // A report may name a file deleted since.
                    diff: Some(OfDiff {
                        worktree: None,
                        version: FileVersion::WorkingTree,
                    }),
                }]
            }
            consumers::Outcome::Find(request) => {
                self.statuses.start(FINDING_CONSUMERS);
                vec![Effect::Core(Command::FindConsumers(request))]
            }
        }
    }

    /// The change lines the focused pane has selected, by file.
    fn selected_lines(&self) -> Result<Vec<SelectedLines>, String> {
        let id = self.focused_pane;
        let pane = self.pane(id);
        let (Some(selection), Some(shown), Some(node)) =
            (pane.selection, &pane.shown, self.selected_node())
        else {
            return Ok(Vec::new());
        };
        if pane.selects_unread() {
            return Err(STILL_READING.into());
        }
        SelectedLines::of(shown.selected_lines(selection), node.files(), id.side())
    }

    /// The entities, or `by_unit` the change units, of the focused pane's selected rows, as the
    /// renderer that drew them says, with that renderer's command to stage them.
    fn entity_stage(&self, by_unit: bool) -> Result<EntityStage, String> {
        let id = self.focused_pane;
        let pane = self.pane(id);
        let renderer = self
            .acting_renderer(DiffRenderer::stages_entities)
            .ok_or("The diff renderer has no entityStageCommand or entityPatchCommand")?;
        let (Some(selection), Some(shown), Some(node)) =
            (pane.selection, &pane.shown, self.selected_node())
        else {
            return Err(NO_ENTITY.into());
        };
        let selected = shown.selected_lines(selection);
        let stagings = EntityStaging::of(selected, by_unit, node.files(), id.side())?;
        if stagings.is_empty() {
            return Err(NO_ENTITY.into());
        }
        Ok(EntityStage {
            effect: Effect::Core(Command::Change(Change::StageEntities {
                renderer,
                stagings,
            })),
            // The rows of the unit or entity above the selection go with it.
            from: selection::entity_target_start(
                &shown.select_rows(),
                selection.rows().start,
                by_unit,
            ),
        })
    }

    fn start_staging_entities(&mut self, stage: EntityStage) -> Vec<Effect> {
        self.carry_on_from(Some(stage.from));
        vec![stage.effect]
    }

    /// Remembers the place among the changes of the row `from`, or else of the first one
    /// selected, for the selection to carry on there once the changes selected are gone.
    fn carry_on_from(&mut self, from: Option<usize>) {
        let pane = self.pane(self.focused_pane);
        self.carry_on = pane.selection.map(|selection| {
            let mode = selection.carried_mode();
            let from = from.unwrap_or(selection.rows().start);
            CarryOn {
                ordinal: selection::change_ordinal(&pane.select_rows(), from, mode),
                mode,
                swaps: None,
            }
        });
    }

    /// Once `pane` shows the diff as staging left it, and has focus, puts the selection on the
    /// change that took the place of the one staged.
    fn carry_on_after_staging(&mut self, pane: PaneId) -> Vec<Effect> {
        let Some(CarryOn {
            ordinal,
            mode,
            swaps: Some(swaps),
        }) = self.carry_on
        else {
            return vec![];
        };
        let index = match pane {
            PaneId::Main => 0,
            PaneId::Secondary => 1,
        };
        let page = self.page(pane);
        let focused = self.main_focused && self.focused_pane == pane;
        let current = self.pane(pane);
        let Some(rendering) = current
            .shown
            .as_ref()
            .filter(|_| focused && current.swaps > swaps[index])
        else {
            return vec![];
        };
        let rows = current.select_rows();
        if !selection::is_change_read(&rows, ordinal, mode, rendering.done) {
            let rows = 2 * rendering.height().max(page);
            return vec![Effect::ReadRender { pane, rows }];
        }
        self.carry_on = None;
        self.select_change(pane, &rows, ordinal, mode)
    }

    /// Selects the change of `pane` with `ordinal` among `rows`, its selectable rows, or the
    /// last, and brings it into view.
    fn select_change(
        &mut self,
        pane: PaneId,
        rows: &[selection::Row],
        ordinal: usize,
        mode: selection::Mode,
    ) -> Vec<Effect> {
        let page = self.page(pane);
        let shown = self.pane_mut(pane);
        match selection::at_change(rows, ordinal, mode) {
            Some(selection) => shown.select(selection, page),
            None => {
                shown.selection = None;
                shown.read_more(page)
            }
        }
    }

    /// What `/` filters or searches.
    pub fn searched(&self) -> Option<Searched> {
        match self.popups.shown() {
            Some(Popup::Menu(_)) => return Some(Searched::Menu),
            Some(_) => return None,
            None => {}
        }
        if self.command_log.focused {
            return None;
        }
        if self.main_focused {
            return (self.shown_merge().is_none() && self.review_page().is_none())
                .then_some(Searched::Pane(self.focused_pane));
        }
        let view = self.view(self.focused);
        (view != View::Status).then_some(Searched::View(view))
    }

    /// What the list `searched` is filtered by.
    pub fn filter(&self, searched: Searched) -> Option<&Filter> {
        match (searched, self.popups.shown()) {
            (Searched::View(view), _) => match self.tree(view) {
                Some((tree, _)) => tree.filter(),
                None => self.listed(view)?.filter(),
            },
            (Searched::Menu, Some(Popup::Menu(menu))) => menu.items.filter(),
            _ => None,
        }
    }

    /// What `searched` is searched for, and the row of its selection.
    pub fn search(&self, searched: Searched) -> Option<(&Search, Option<usize>)> {
        match searched {
            Searched::View(view) => {
                let listed = self.listed(view)?;
                Some((listed.search()?, Some(listed.state().selected)))
            }
            Searched::Pane(id) => {
                let pane = self.pane(id);
                let cursor = pane.selection.map(|selection| selection.cursor);
                Some((pane.search.as_ref()?, cursor))
            }
            Searched::Menu => None,
        }
    }

    /// Opens the prompt, as lazygit starting a filter afresh, and reading all there is to search.
    fn start_search(&mut self) -> Vec<Effect> {
        let Some(searched) = self.searched() else {
            return vec![];
        };
        // With the mouse ignored, they wouldn't see the button let go.
        self.commit_drag = None;
        self.pane_drag = None;
        self.prompt = Some(SearchPrompt::new(searched));
        match searched {
            Searched::View(view) if !searched.is_filtered() => {
                let len = self.list_len(self.focused);
                self.load_all_commits(view, len).into_iter().collect()
            }
            Searched::Pane(id) => match &self.pane(id).shown {
                Some(shown) if !shown.done => vec![self.pane_mut(id).read_all()],
                _ => vec![],
            },
            _ => self.filter_as_typed(),
        }
    }

    fn prompt_key(&mut self, key: &Key) -> Vec<Effect> {
        if self.drives_filtered_menu(key) {
            return self.menu_key(key);
        }
        let Some(prompt) = &mut self.prompt else {
            return vec![];
        };
        let searched = prompt.searched;
        let history = self.search_history.entry(searched).or_default();
        let before = prompt.input.text().to_owned();
        let answer = prompt.key(key, &self.config.keybinding.universal, history);
        let text = prompt.input.text().to_owned();
        match answer {
            Answer::Typed if text == before => vec![],
            Answer::Typed => self.filter_as_typed(),
            Answer::Confirm if !text.is_empty() => {
                history.push(text.clone());
                self.prompt = None;
                if searched.is_filtered() {
                    vec![]
                } else {
                    self.set_search(searched, Some(&text));
                    self.go_to_match(searched, Match::Nearest)
                }
            }
            Answer::Confirm | Answer::Cancel => {
                self.prompt = None;
                if searched.is_filtered() {
                    self.set_filter(searched, "", false)
                } else {
                    self.set_search(searched, None);
                    vec![]
                }
            }
        }
    }

    /// Filters the list by what is in the prompt, from its first match.
    fn filter_as_typed(&mut self) -> Vec<Effect> {
        let Some(prompt) = self.prompt.as_ref().filter(|it| it.searched.is_filtered()) else {
            return vec![];
        };
        let (searched, text) = (prompt.searched, prompt.input.text().to_owned());
        self.set_filter(searched, &text, true)
    }

    /// Shows only what matches `text` in the list `searched`, or everything if it is empty,
    /// selecting the first row, or keeping the selected item selected.
    fn set_filter(&mut self, searched: Searched, text: &str, first: bool) -> Vec<Effect> {
        let filter = (!text.is_empty()).then(|| Filter {
            text: text.to_owned(),
            fuzzy: self.config.gui.filter_mode == FilterMode::Fuzzy,
        });
        let view = match (searched, self.popups.shown_mut()) {
            (Searched::View(view), _) => view,
            (Searched::Menu, Some(Popup::Menu(menu))) => {
                // As the fork's keybindings menu, `@` filters by the items' keys.
                let by_keys =
                    filter
                        .as_ref()
                        .filter(|_| menu.filters_as_typed)
                        .and_then(|filter| {
                            Some(Filter {
                                text: filter.text.strip_prefix('@')?.to_owned(),
                                fuzzy: filter.fuzzy,
                            })
                        });
                match by_keys {
                    Some(by_keys) => menu.items.set_filter_on(Some(by_keys), FilterOn::Keys),
                    None => menu.items.set_filter(filter),
                }
                if first {
                    menu.items.list = ListState::default();
                }
                return vec![];
            }
            _ => return vec![],
        };
        if let Some((tree, list)) = self.tree_mut(view) {
            if first {
                tree.set_filter(filter);
            } else {
                rebuild_tree(tree, list, |tree| tree.set_filter(filter));
            }
        } else if let Some(listed) = self.listed_mut(view) {
            listed.set_filter(filter);
        }
        if let Some(panel) = Panel::ALL
            .into_iter()
            .find(|&panel| self.view(panel) == view)
        {
            let (len, height) = (self.list_len(panel), self.panel_height(panel));
            if let Some(list) = self.list_mut(panel) {
                if first {
                    *list = ListState::default();
                }
                list.scroll_to_selection(len, height);
            }
        }
        self.show_selected_diff()
    }

    /// Searches `searched` for `text`, or ends its search.
    fn set_search(&mut self, searched: Searched, text: Option<&str>) {
        match searched {
            Searched::View(view) => {
                if let Some(listed) = self.listed_mut(view) {
                    listed.set_search(text);
                }
            }
            Searched::Pane(id) => self.pane_mut(id).set_search(text),
            Searched::Menu => {}
        }
    }

    /// A key that a search takes before what it is otherwise bound to, as gocui's
    /// `execKeybindings`.
    fn search_key(&mut self, key: &Key) -> Option<Vec<Effect>> {
        let searched = self.searched()?;
        self.search(searched)?;
        let keys = &self.config.keybinding.universal;
        if keys.next_match.contains(key) {
            Some(self.go_to_match(searched, Match::Next))
        } else if keys.prev_match.contains(key) {
            Some(self.go_to_match(searched, Match::Previous))
        } else if keys.return_.contains(key) {
            self.set_search(searched, None);
            Some(vec![])
        } else {
            None
        }
    }

    fn go_to_match(&mut self, searched: Searched, to: Match) -> Vec<Effect> {
        // Focus may have moved on its own while the prompt was open.
        if self.searched() != Some(searched) {
            return vec![];
        }
        match searched {
            Searched::View(view) => {
                let Some(listed) = self.listed_mut(view) else {
                    return vec![];
                };
                let Some(row) = listed.go_to_match(to) else {
                    if listed.is_reading() {
                        self.awaited_match = Some((view, to));
                    }
                    return vec![];
                };
                self.focus_side_panel_at(self.focused, |list, len, height| {
                    list.range = None;
                    list.select(row, len, height);
                })
            }
            Searched::Pane(_) => self.select_in_pane(Move::Match(to)),
            Searched::Menu => vec![],
        }
    }

    /// Goes to the match that was looked for in `view` before all of its commits were read.
    fn go_to_awaited_match(&mut self, view: View) -> Vec<Effect> {
        match self.awaited_match.take_if(|(awaited, _)| *awaited == view) {
            // What is open may be about the selected commit.
            Some((_, to)) if !self.in_use() => self.go_to_match(Searched::View(view), to),
            _ => vec![],
        }
    }

    /// Goes to a match in the focused pane, once its diff is read to the end.
    fn go_to_match_in_pane(&mut self, to: Match) -> Vec<Effect> {
        let id = self.focused_pane;
        let page = self.page(id);
        let wrap_diffs = self.config.gui.wrap_lines_in_diff_view;
        let columns = self.diff_area(id).map(|area| usize::from(area.width));
        let pane = self.pane_mut(id);
        if !pane.is_read() {
            pane.once_read = Some(Move::Match(to));
            return vec![pane.read_all()];
        }
        let wraps = (pane.shown.as_ref()).is_some_and(|shown| shown.diff.request.wraps(wrap_diffs));
        pane.once_read = None;
        pane.go_to_match(to, page, columns.filter(|_| !wraps))
    }

    fn select_in_pane(&mut self, to: Move) -> Vec<Effect> {
        if let Move::Match(to) = to {
            return self.go_to_match_in_pane(to);
        }
        let before = self.pane(self.focused_pane).selection;
        let mut effects = match to {
            _ if before.is_none() => self.scroll_unselectable(to),
            Move::PrevPage => self.page_selection(false),
            Move::NextPage => self.page_selection(true),
            Move::PrevFile => self.go_to_file(false),
            Move::NextFile => self.go_to_file(true),
            Move::ExtendUp | Move::ExtendDown => {
                let by = if to == Move::ExtendDown { 1 } else { -1 };
                self.step_selection(|selection, rows| selection::extend(selection, rows, by))
            }
            Move::PrevHunk | Move::NextHunk => {
                let forward = to == Move::NextHunk;
                self.step_selection(|selection, rows| {
                    selection::next_hunk(selection, rows, forward)
                })
            }
            _ => self.move_selection(|selection, rows| match to {
                Move::ToggleHunk => selection::toggle_hunk(selection, rows),
                Move::ToggleRange => selection::toggle_range(selection),
                Move::Top => selection::jump(selection, rows, false),
                Move::Bottom => selection::jump(selection, rows, true),
                _ => selection,
            }),
        };
        let pane = self.pane_mut(self.focused_pane);
        let reading = pane.shown.as_ref().is_some_and(|shown| !shown.done);
        // As the fork's `navigate`: going down to what isn't found yet reads the rest of the
        // diff and looks again, rather than concluding there is none.
        let waits = match to {
            Move::Bottom => true,
            Move::NextHunk | Move::NextFile => before.is_some() && pane.selection == before,
            _ => false,
        };
        if waits && reading {
            pane.once_read = Some(to);
            effects.push(pane.read_all());
        }
        effects
    }

    /// Moves the view over the focused pane's diff, which has nothing to select, as `to` would
    /// move the selection.
    fn scroll_unselectable(&mut self, to: Move) -> Vec<Effect> {
        let page = self.page(self.focused_pane);
        let pane = self.pane_mut(self.focused_pane);
        pane.once_read = None;
        let height = pane.shown.as_ref().map_or(0, Rendering::height);
        let last = height.saturating_sub(page);
        match to {
            Move::PrevPage => pane.scroll_up((page - 1).max(1)),
            Move::NextPage if pane.offset < last => {
                pane.offset = (pane.offset + (page - 1).max(1)).min(last);
                return pane.read_more(page);
            }
            Move::Top => pane.offset = 0,
            Move::Bottom => pane.offset = last,
            _ => {}
        }
        vec![]
    }

    /// Moves the selection by a page, through a line taller than the pane before going on from it.
    fn page_selection(&mut self, down: bool) -> Vec<Effect> {
        let page = self.page(self.focused_pane);
        let pane = self.pane_mut(self.focused_pane);
        let Some(before) = pane.selection else {
            return vec![];
        };
        let offset = pane.offset;
        if let Some(paged) = pane.offset_paged(offset, page, down) {
            pane.offset = paged;
            pane.once_read = None;
            return pane.read_more(page);
        }
        let by = pane.rows_paged(before.cursor, page, down);
        let effects = self.move_selection(|selection, rows| selection::page(selection, rows, by));
        // Up to a tall line, its end comes first.
        let pane = self.pane_mut(self.focused_pane);
        if !down && let Some(paged) = pane.offset_paged(offset, page, down) {
            pane.offset = paged;
        }
        effects
    }

    /// Selects the start of the file after or before the selected one, as the fork's `nextFile`
    /// and `prevFile`, bringing the file to the top unless it is in view already.
    fn go_to_file(&mut self, forward: bool) -> Vec<Effect> {
        let page = self.page(self.focused_pane);
        let pane = self.pane_mut(self.focused_pane);
        let Some(selection) = pane.selection else {
            return vec![];
        };
        let rows = pane.select_rows();
        let Some(start) = selection::file_start(&rows, selection.cursor, forward) else {
            return vec![];
        };
        if let Some(shown) = &pane.shown {
            let top = shown.top(start);
            if !(pane.offset..pane.offset + page).contains(&top) {
                pane.offset = top.min(shown.height().saturating_sub(page));
            }
        }
        pane.left = 0;
        let selection = selection::at_file(selection, &rows, start);
        pane.once_read = None;
        // In hunk mode the file's first change may be further down than the page.
        pane.select(selection, page)
    }

    /// The pane the scroll keys scroll: the focused one, or the upper one shown from a side panel.
    fn scrolled_pane(&self) -> PaneId {
        if self.main_focused {
            self.focused_pane
        } else {
            self.main_view_pane()
        }
    }

    fn scroll(&mut self, pane: PaneId, scroll: Scroll) -> Vec<Effect> {
        let page = self.page(pane);
        if self.review_page().is_some() {
            let rows = view::review_page_rows(self).len();
            self.reviews.offset = scroll.apply(self.reviews.offset, page, rows);
            return vec![];
        }
        if pane == PaneId::Main
            && self.diffs_files()
            && let Some(merge) = &mut self.merge
        {
            let rows = merge.picker.lines().len();
            merge.offset = scroll.apply(merge.offset, page, rows);
            return vec![];
        }
        let pane = self.pane_mut(pane);
        pane.once_read = None;
        match scroll {
            Scroll::Up(rows) => {
                pane.scroll_up(rows);
                vec![]
            }
            Scroll::Down(rows) => pane.scroll_down(rows, page),
        }
    }

    /// Scrolls the focused view a third of its width sideways, moving its first column with
    /// `scroll`, unless it wraps its lines.
    fn scroll_sideways(&mut self, scroll: impl FnOnce(usize, usize) -> usize) {
        if self.command_log.focused {
            return;
        }
        if !self.main_focused {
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
        let id = self.focused_pane;
        let columns = self
            .diff_area(id)
            .map_or(0, |area| usize::from(area.width) / 3);
        let diffs_files = self.diffs_files();
        if let Some(merge) = self.merge.as_mut().filter(|_| diffs_files) {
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
        let diffed_files = self.diffs_files();
        let left_main = self.release_main();
        self.leave_command_log();
        self.focused = panel;
        let (len, height) = (self.list_len(panel), self.panel_height(panel));
        let selected = self.list_mut(panel).is_some_and(|list| {
            let before = list.selected_range();
            change(list, len, height);
            list.selected_range() != before
        });
        let mut effects = if left_main || selected || diffed_files != self.diffs_files() {
            self.show_selected_diff()
        } else {
            vec![]
        };
        if let Some(selected) = self.list(panel).map(|list| list.selected) {
            effects.extend(self.load_all_commits(self.view(panel), selected));
        }
        effects
    }

    /// Reads the rest of the commits that `view` lists, if there may be more, once `row` is near
    /// the last one read, as lazygit does.
    fn load_all_commits(&mut self, view: View, row: usize) -> Option<Effect> {
        let commits = match view {
            View::Commits => &mut self.commits,
            View::BranchCommits => &mut self.branch_commits.as_mut()?.commits,
            _ => return None,
        };
        let len = commits.listed.len();
        let near_end = |limit: &mut usize| len >= *limit && row + LOAD_ALL_COMMITS_MARGIN > *limit;
        commits.limit.take_if(near_end)?;
        commits.listed.start_reading();
        match view {
            View::Commits => Some(Effect::Core(Command::LoadAllCommits)),
            _ => self.branch_commits.as_ref().map(BranchCommits::reload),
        }
    }

    /// Gives the focus back to the side panel, and the renderer back to the one being browsed
    /// with if focusing the main pane switched it.
    fn leave_main(&mut self) -> Vec<Effect> {
        if self.release_main() {
            self.show_selected_diff()
        } else {
            vec![]
        }
    }

    /// Takes the focus from the main pane, returning whether it had it.
    fn release_main(&mut self) -> bool {
        if !self.main_focused {
            return false;
        }
        self.main_focused = false;
        self.reviews.going_to = None;
        // The diff of a commit as it was isn't rendered again, so it wouldn't be taken up.
        if !self.diffs_files() {
            self.carry_on = None;
        }
        if let Some(browsing) = self.browsing_renderer.take() {
            self.renderer = browsing;
        }
        true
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
                CommitsTab::Commits => View::Commits,
                CommitsTab::Reflog => View::Reflog,
            },
            Panel::Stash if self.commit_files_in(Panel::Stash) => View::CommitFiles,
            Panel::Stash => View::Stash,
        }
    }

    /// Whether `panel` shows a commit's files, opened from its commits.
    pub fn commit_files_in(&self, panel: Panel) -> bool {
        self.commit_files
            .as_ref()
            .is_some_and(|commit_files| commit_files.panel == panel)
    }

    /// `panel`'s title: the commits panel shows a commit's files in place of the commits.
    pub fn panel_title(&self, panel: Panel) -> &'static str {
        match self.view(panel) {
            View::CommitFiles => "Commit files",
            _ => panel.title(),
        }
    }

    /// Whether the main pane shows the files panel's selected changes, rather than what the
    /// commits panel has selected.
    pub fn diffs_files(&self) -> bool {
        matches!(self.view(self.focused), View::Status | View::Files)
    }

    /// The selected branch of the remote the remotes tab shows, such as `origin/main`.
    fn selected_remote_branch(&self) -> Option<String> {
        self.selected_as_upstream().map(|branch| branch.name())
    }

    /// Checks out as `op` says.
    fn checkout(&mut self, op: BranchOp) -> Vec<Effect> {
        self.show_local_branches_and_send(Change::Branch(op))
    }

    /// Sends `checkout`, a change that checks out, once the local branches are focused for its
    /// status to show there, as lazygit's `CheckoutRef`.
    fn show_local_branches_and_send(&mut self, checkout: Change) -> Vec<Effect> {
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
            Some((tree, _)) => tree.rows().len(),
            None => self.listed(view).map_or(0, List::len),
        }
    }

    /// The row that going to the bottom of the focused panel's list selects: in commits, the
    /// end of the section the selection is in.
    fn bottom_row(&self) -> usize {
        match (self.view(self.focused), &self.branch_commits) {
            (View::Commits, _) => self.commits.section_end(None),
            (View::BranchCommits, Some(branch_commits)) => branch_commits
                .commits
                .section_end(branch_commits.local_from),
            _ => self.list_len(self.focused).saturating_sub(1),
        }
    }

    /// Those of `commits` that are the head of a branch of the stack below `branch`.
    fn stack_branch_heads_in(
        &self,
        commits: &[GitCommit],
        branch: Option<&str>,
    ) -> HashSet<String> {
        poorgit_git::stack_branch_heads(
            commits,
            &self.branches.items,
            branch,
            &self.config.git.main_branches,
            self.updates_refs,
        )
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

    /// As the main pane takes focus with a renderer that can't be acted on, switches to
    /// `git.focusedDiffRenderer` if that one can.
    fn switch_to_focused_renderer(&mut self) {
        if self.browsing_renderer.is_some() || self.can_be_acted_on(self.renderer) {
            return;
        }
        let focused_name = &self.config.git.focused_diff_renderer;
        let focused = self.config.git.diff_renderers.iter().position(|renderer| {
            !focused_name.is_empty() && renderer.display_name() == focused_name
        });
        if let Some(focused) = focused.filter(|&focused| self.speaks(focused)) {
            self.browsing_renderer = Some(self.renderer);
            self.renderer = focused;
        }
    }

    fn cycle_renderers(&mut self, step: usize) -> Vec<Effect> {
        let renderers = &self.config.git.diff_renderers;
        if renderers.len() <= 1 {
            let toast = "No other diff renderers configured".into();
            return vec![self.toast(toast, status::Kind::ErrorToast)];
        }
        self.renderer = (self.renderer + step) % renderers.len();
        self.browsing_renderer = None;
        let name = renderers
            .get(self.renderer)
            .map_or("(default)", |renderer| match renderer.display_name() {
                "" if renderer.kind == DiffRendererKind::ExtDiff => "(external diff)",
                "" => "(default)",
                name => name,
            });
        let toast = format!(
            "Diff renderer: {name} ({} of {})",
            self.renderer + 1,
            renderers.len()
        );
        let mut effects = vec![self.toast(toast, status::Kind::Toast)];
        effects.extend(self.show_selected_diff());
        effects
    }

    fn speaks(&self, renderer: usize) -> bool {
        self.speaks_osc1717.get(&renderer) == Some(&true)
    }

    /// Whether the rows the renderer draws can be traced back to the diff: git's own diff
    /// describes itself, and anything else has to say so in OSC 1717 records.
    fn can_be_acted_on(&self, renderer: usize) -> bool {
        match self.config.git.diff_renderers.get(renderer) {
            None => true,
            Some(DiffRenderer {
                kind: DiffRendererKind::RawGit,
                args,
                ..
            }) if args.is_empty() => true,
            Some(_) => self.speaks(renderer),
        }
    }

    /// The renderer to draw with: the picked one, or git's own diff while the main pane has
    /// focus and the picked one can't be acted on.
    fn rendering_renderer(&self) -> Option<usize> {
        if self.config.git.diff_renderers.is_empty()
            || (self.main_focused && !self.can_be_acted_on(self.renderer))
        {
            None
        } else {
            Some(self.renderer)
        }
    }

    /// As lazygit: a click focuses what is under the pointer and selects the row it is on, and
    /// the wheel scrolls the pane under the pointer, leaving the selection where it is.
    fn mouse(&mut self, kind: Mouse, position: Position) -> Vec<Effect> {
        if self.prompt.is_some() {
            return vec![];
        }
        if kind == Mouse::Click {
            self.awaited_match = None;
        }
        // A drag follows the pointer wherever it goes.
        if self.commit_drag.is_some() {
            match kind {
                Mouse::Drag => return self.drag_commits(position),
                Mouse::Release => return self.drop_commits(),
                _ => {}
            }
        }
        if self.pane_drag.is_some() {
            match kind {
                Mouse::Drag => return self.drag_to(position),
                Mouse::Release => {
                    self.pane_drag = None;
                    return vec![];
                }
                _ => {}
            }
        }
        if kind == Mouse::Click
            && let Some(link) = view::link_at(self, position)
        {
            return vec![Effect::OpenLink(link)];
        }
        // What is behind a popup only scrolls.
        if self.popups.shown().is_some() && kind == Mouse::Click {
            return vec![];
        }
        let areas = self.areas();
        // As lazygit's `handleInfoClick`: the mode's reset ends the footer.
        let reset_width = u16::try_from(RESET.len()).unwrap_or(u16::MAX);
        if kind == Mouse::Click
            && self.mode().is_some()
            && areas.footer.contains(position)
            && position.x >= areas.footer.right().saturating_sub(reset_width)
        {
            self.reset_mode();
            return vec![];
        }
        let scroll = self.config.gui.scroll_height;
        if let Some(pane) = PaneId::ALL.into_iter().find(|&pane| {
            self.pane_area(pane)
                .is_some_and(|area| area.contains(position))
        }) {
            return match kind {
                Mouse::Click if self.review_page().is_some() && self.main_focused => vec![],
                Mouse::Click if self.review_page().is_some() => self.focus_pane(pane),
                Mouse::Click => match self.link_at(pane, position).map(str::to_owned) {
                    Some(link) => self.open_link(pane, &link),
                    None => self.click_pane(pane, position),
                },
                Mouse::Drag | Mouse::Release => vec![],
                Mouse::ScrollUp => self.scroll(pane, Scroll::Up(scroll)),
                Mouse::ScrollDown => self.scroll(pane, Scroll::Down(scroll)),
            };
        }
        let Some(panel) = Panel::ALL
            .into_iter()
            .find(|&panel| areas.panel(panel).contains(position))
        else {
            return vec![];
        };
        match kind {
            Mouse::Click => {
                let inner = layout::inner(areas.panel(panel));
                let row = inner
                    .contains(position)
                    .then(|| self.item_at(panel, usize::from(position.y - inner.y)))
                    .flatten();
                if let Some(row) = row.filter(|_| panel == Panel::Commits)
                    && self.start_commit_drag(row)
                {
                    return vec![];
                }
                // As lazygit, a click selects one row, ending a range.
                self.focus_side_panel_at(panel, |list, len, height| {
                    if let Some(row) = row {
                        list.range = None;
                        list.select(row, len, height);
                    }
                })
            }
            Mouse::ScrollUp | Mouse::ScrollDown => {
                let rows = isize::try_from(scroll).unwrap_or(isize::MAX);
                let rows = if kind == Mouse::ScrollUp { -rows } else { rows };
                let (len, height) = (self.list_len(panel), self.panel_height(panel));
                if let Some(list) = self.list_mut(panel) {
                    list.scroll(rows, len, height);
                }
                vec![]
            }
            Mouse::Drag | Mouse::Release => vec![],
        }
    }

    /// Moves the pointer to `position`, and says whether it is on another row than before.
    pub fn hover(&mut self, position: Position) -> bool {
        let areas = self.areas();
        let hovered = Panel::ALL.into_iter().find_map(|panel| {
            let inner = layout::inner(areas.panel(panel));
            inner
                .contains(position)
                .then(|| (panel, usize::from(position.y - inner.y)))
        });
        let moved = hovered != self.hovered;
        self.hovered = hovered;
        moved
    }

    /// Which item of `panel`'s list is shown `row` rows down.
    pub fn item_at(&self, panel: Panel, row: usize) -> Option<usize> {
        let offset = self.list(panel)?.offset;
        match self.commit_rows(panel) {
            None => Some(offset + row).filter(|&item| item < self.list_len(panel)),
            Some(rows) => match rows.get(first_row_shown(&rows, offset) + row)? {
                CommitRow::Commit(index) => Some(*index),
                _ => None,
            },
        }
    }

    /// Starts dragging the selected commits from the pressed `row`, as the fork's
    /// `handleCommitDragPress`: only on the selection of the focused commits, and only of commits
    /// that can move, so that any other press is a click.
    fn start_commit_drag(&mut self, row: usize) -> bool {
        let range = self.commits.listed.list.selected_range();
        let (start, end) = (*range.start(), *range.end());
        let Some(commits) = self.commits.listed.items.get(range.clone()) else {
            return false;
        };
        let movable = if self.operation.is_some() {
            self.commit_rules().move_commits(&range).is_none()
        } else {
            commits.iter().all(|commit| !commit.hash.is_empty())
        };
        if self.focused != Panel::Commits
            || self.main_focused
            || self.view(Panel::Commits) != View::Commits
            || !range.contains(&row)
            || !movable
        {
            return false;
        }
        let (min, max) = self.drag_bounds(start, end);
        self.commit_drag = Some(CommitDrag {
            pressed: row,
            start,
            end,
            dragged: commits.iter().map(DraggedCommit::of).collect(),
            min,
            max,
            destination: None,
            moved: false,
            left_pressed_row: false,
            autoscroll: Autoscroll::default(),
        });
        true
    }

    /// The highest and lowest places the commits from `start` to `end` can be dropped: anywhere,
    /// or mid-rebase among the todos around them, as the fork's `commitDragInsertionBounds`.
    fn drag_bounds(&self, start: usize, end: usize) -> (Destination, Destination) {
        let items = &self.commits.listed.items;
        let at = |index| Destination {
            index,
            refs_above: 0,
        };
        if self.operation.is_none() {
            return (at(0), at(items.len()));
        }
        let movable = |index: &usize| rules::is_movable_todo(&items[*index]);
        let min = (0..start).rev().take_while(movable).last().unwrap_or(start);
        let max = (end + 1..items.len())
            .take_while(movable)
            .last()
            .map_or(end + 1, |last| last + 1);
        (at(min), at(max))
    }

    /// The rows of the commits `panel` lists while there are others among them, which there are
    /// while commits are dragged, and in a divergence.
    pub fn commit_rows(&self, panel: Panel) -> Option<Vec<CommitRow>> {
        match self.view(panel) {
            View::Commits => self
                .commit_drag
                .as_ref()
                .map(|drag| self.rows_while_dragging(drag)),
            View::BranchCommits => {
                let branch_commits = self.branch_commits.as_ref()?;
                let local_from = branch_commits.local_from?;
                let mut rows: Vec<CommitRow> = (0..branch_commits.commits.listed.items.len())
                    .map(CommitRow::Commit)
                    .collect();
                let headings = [(local_from, "Local"), (0, "Remote")];
                for (index, name) in headings {
                    rows.insert(index, CommitRow::Heading { index, name });
                }
                Some(rows)
            }
            _ => None,
        }
    }

    /// The commits, and once the pointer has left the row pressed, a row above each commit for
    /// each of the stack's branches at it, to drop between, with the row the commits would be
    /// dropped at, as the fork's `updateRefRows` and `addCommitDropIndicator`.
    fn rows_while_dragging(&self, drag: &CommitDrag) -> Vec<CommitRow> {
        let stack = if drag.left_pressed_row {
            self.update_ref_branches()
        } else {
            Vec::new()
        };
        let len = self.commits.listed.items.len();
        let mut rows = Vec::new();
        for index in 0..=len {
            let branches = refs_at(&stack, index).len();
            for row in 0..=branches {
                if drag.destination
                    == Some(Destination {
                        index,
                        refs_above: row,
                    })
                {
                    rows.push(CommitRow::Drop(index));
                }
                if row < branches {
                    rows.push(CommitRow::Branch { index, row });
                }
            }
            if index < len {
                rows.push(CommitRow::Commit(index));
            }
        }
        rows
    }

    /// Where the commits of `drag` go if dropped with the pointer `pointer` rows below the
    /// commits panel's top, as the fork's `commitDragDestination`: above the row pointed at if
    /// it is above them, below it if below, `None` where they would stay where they are.
    fn drag_destination(&self, drag: &CommitDrag, pointer: isize) -> Option<Destination> {
        let stack = self.update_ref_branches();
        let rows = self.rows_while_dragging(drag);
        let first = first_row_shown(&rows, self.commits.listed.list.offset);
        let row = usize::try_from(isize::try_from(first).unwrap_or(isize::MAX) + pointer).ok();
        // A drop row counts as the row below it.
        let pointed = row.map(|row| {
            rows.get(row..)
                .unwrap_or_default()
                .iter()
                .find_map(|row| match *row {
                    CommitRow::Commit(index) => Some((index, None)),
                    CommitRow::Branch { index, row } => Some((index, Some(row))),
                    CommitRow::Drop(_) | CommitRow::Heading { .. } => None,
                })
        });
        let destination = match pointed {
            None => drag.min,
            Some(None) => drag.max,
            Some(Some((index, branch)))
                if index < drag.start || (index == drag.start && branch.is_some()) =>
            {
                match branch {
                    Some(row) => Destination {
                        index,
                        refs_above: row,
                    },
                    None => Destination::below_refs(&stack, index),
                }
            }
            Some(Some((index, branch))) if index > drag.end => match branch {
                Some(row) => Destination {
                    index,
                    refs_above: row + 1,
                },
                None => Destination {
                    index: index + 1,
                    refs_above: 0,
                },
            },
            Some(Some(_)) => return None,
        };
        let destination = if destination.is_above(drag.min) {
            drag.min
        } else if drag.max.is_above(destination) {
            drag.max
        } else {
            destination
        };
        (!destination.leaves_in_place(&stack, drag.start, drag.end)).then_some(destination)
    }

    /// Follows the pointer with the dragged commits, as the fork's `handleCommitDrag`, scrolling
    /// once it is held at the panel's edge.
    fn drag_commits(&mut self, position: Position) -> Vec<Effect> {
        let Some(mut drag) = self.commit_drag.take() else {
            return vec![];
        };
        let inner = layout::inner(self.areas().panel(Panel::Commits));
        let pointer = isize::from(i16::try_from(position.y).unwrap_or(i16::MAX))
            - isize::from(i16::try_from(inner.y).unwrap_or(i16::MAX));
        let pressed = isize::try_from(drag.pressed).unwrap_or(isize::MAX)
            - isize::try_from(self.commits.listed.list.offset).unwrap_or(0);
        drag.moved = true;
        drag.left_pressed_row |= pointer != pressed;
        drag.destination = self.drag_destination(&drag, pointer);
        let edges = (drag.min, drag.max, drag.destination);
        let tick = drag
            .autoscroll
            .update(pointer, usize::from(inner.height), |direction| {
                can_scroll_drag(edges, direction)
            });
        self.commit_drag = Some(drag);
        tick.map(Effect::Autoscroll).into_iter().collect()
    }

    /// Scrolls the commits panel a row for the drag's autoscroll tick `generation`, as the fork's
    /// `handleCommitDragAutoscroll`, until there is nowhere further to drop them that way.
    fn autoscroll_drag(&mut self, generation: u64) -> Vec<Effect> {
        let Some(mut drag) = self.commit_drag.take() else {
            return vec![];
        };
        let mut effects = Vec::new();
        if let Some(direction) = drag.autoscroll.direction(generation) {
            let (len, height) = (
                self.commits.listed.items.len(),
                self.panel_height(Panel::Commits),
            );
            let before = self.commits.listed.list.offset;
            if drag.can_scroll(direction) {
                self.commits.listed.list.scroll(direction, len, height);
            }
            if self.commits.listed.list.offset == before {
                drag.autoscroll.cancel();
            } else {
                drag.destination = self.drag_destination(&drag, drag.autoscroll.pointer());
                if drag.can_scroll(direction) {
                    effects.push(Effect::Autoscroll(drag.autoscroll.next()));
                } else {
                    drag.autoscroll.cancel();
                }
            }
        }
        self.commit_drag = Some(drag);
        effects
    }

    /// Moves the dragged commits where they are dropped, as the fork's
    /// `handleCommitDragRelease`, finding them again in case a refresh moved them; released
    /// without moving, the commit pressed is selected, as a click would.
    fn drop_commits(&mut self) -> Vec<Effect> {
        let Some(drag) = self.commit_drag.take() else {
            return vec![];
        };
        let (len, height) = (
            self.commits.listed.items.len(),
            self.panel_height(Panel::Commits),
        );
        if !drag.moved {
            self.commits.listed.list.range = None;
            self.commits.listed.list.select(drag.pressed, len, height);
            return self.show_selected_diff();
        }
        let Some(destination) = drag.destination else {
            return vec![];
        };
        // Where they are found only once, together, as they were dragged; else nothing is guessed.
        let mut found = (0..len).filter(|&start| {
            self.commits
                .listed
                .items
                .get(start..start + drag.dragged.len())
                .is_some_and(|commits| {
                    commits
                        .iter()
                        .zip(&drag.dragged)
                        .all(|(commit, dragged)| DraggedCommit::of(commit) == *dragged)
                })
        });
        let (Some(start), None) = (found.next(), found.next()) else {
            return vec![];
        };
        let end = start + drag.dragged.len() - 1;
        let moved = isize::try_from(start).unwrap_or(isize::MAX)
            - isize::try_from(drag.start).unwrap_or(isize::MAX);
        if moved != 0 {
            self.commits.listed.list.shift(moved, len, height);
        }
        let destination = Destination {
            index: destination.index.saturating_add_signed(moved),
            ..destination
        };
        let stack = self.update_ref_branches();
        self.move_commits_to(&(start..=end), destination, &stack)
    }

    /// Focuses `pane` with the row clicked selected, or the hunk it is in.
    fn click_pane(&mut self, pane: PaneId, position: Position) -> Vec<Effect> {
        let was_focused = self.main_focused && self.focused_pane == pane;
        let effects = if was_focused {
            vec![]
        } else {
            self.focus_pane(pane)
        };
        self.pane_drag = None;
        let Some(row) = self.row_under(pane, position) else {
            return effects;
        };
        let rows = self.pane(pane).select_rows();
        let hunks = self.hunk_mode(pane, &rows);
        let shown = self.pane_mut(pane);
        if shown.selection.is_some() {
            let prior = shown.selection.filter(|_| was_focused);
            shown.selection = Some(selection::click(prior, &rows, row, hunks));
            self.pane_drag = Some(PaneDrag {
                pane,
                from: row,
                autoscroll: Autoscroll::default(),
            });
        }
        effects
    }

    /// Selects from the row clicked to the one under the pointer, or the nearest in view, and
    /// scrolls on once it is held at the pane's edge, as the fork's `onDragInFocusedView`.
    fn drag_to(&mut self, position: Position) -> Vec<Effect> {
        let Some(mut drag) = self.pane_drag.take() else {
            return vec![];
        };
        let Some(inner) = self.pane_area(drag.pane).map(layout::inner) else {
            return vec![];
        };
        let pointer = isize::from(i16::try_from(position.y).unwrap_or(i16::MAX))
            - isize::from(i16::try_from(inner.y).unwrap_or(i16::MAX));
        self.select_dragged(&drag, pointer);
        let tick = drag
            .autoscroll
            .update(pointer, usize::from(inner.height), |_| true);
        self.pane_drag = Some(drag);
        tick.map(Effect::Autoscroll).into_iter().collect()
    }

    /// Selects from where `drag` started to the row `pointer` rows below its pane's top, kept to
    /// the rows in view, as the pointer can be well past them.
    fn select_dragged(&mut self, drag: &PaneDrag, pointer: isize) {
        let page = self.page(drag.pane);
        let shown = self.pane_mut(drag.pane);
        let in_view = pointer.clamp(0, isize::try_from(page).unwrap_or(isize::MAX) - 1);
        let row = shown
            .row_at(in_view.unsigned_abs())
            .or_else(|| shown.visible_rows(page).last());
        if let Some(row) = row.filter(|_| shown.selection.is_some()) {
            shown.selection = Some(selection::drag(drag.from, row));
        }
    }

    /// Scrolls the dragged pane a row for its autoscroll tick `generation`, extending the range
    /// to the row the pointer is then over, as the fork's `handleDragAutoscroll`. Down, it waits
    /// on the rendering for rows not yet read rather than stopping at them.
    fn autoscroll_pane(&mut self, generation: u64) -> Vec<Effect> {
        let Some(mut drag) = self.pane_drag.take() else {
            return vec![];
        };
        let mut effects = Vec::new();
        if let Some(direction) = drag.autoscroll.direction(generation) {
            let before = self.pane(drag.pane).offset;
            effects = self.scroll(
                drag.pane,
                if direction < 0 {
                    Scroll::Up(1)
                } else {
                    Scroll::Down(1)
                },
            );
            let reading = self
                .pane(drag.pane)
                .shown
                .as_ref()
                .is_some_and(|shown| !shown.done);
            if self.pane(drag.pane).offset == before && !(direction > 0 && reading) {
                drag.autoscroll.cancel();
            } else {
                self.select_dragged(&drag, drag.autoscroll.pointer());
                effects.push(Effect::Autoscroll(drag.autoscroll.next()));
            }
        }
        self.pane_drag = Some(drag);
        effects
    }

    /// The row of `pane`'s rendering at `position`.
    fn row_under(&self, pane: PaneId, position: Position) -> Option<usize> {
        let inner = layout::inner(self.pane_area(pane)?);
        if !inner.contains(position) {
            return None;
        }
        self.pane(pane).row_at(usize::from(position.y - inner.y))
    }

    /// The OSC 8 link of `pane`'s text at `position`, if any.
    fn link_at(&self, pane: PaneId, position: Position) -> Option<&str> {
        let area = self
            .diff_area(pane)
            .filter(|area| area.contains(position))?;
        let (row, line) = self.pane(pane).line_at((position.y - area.y).into())?;
        let mut columns = self.pane(pane).left + usize::from(position.x - area.x);
        let (_, format) = row.line(line).find(|(text, _)| {
            let width = text.width();
            let found = columns < width;
            columns = columns.saturating_sub(width);
            found
        })?;
        format.link.as_deref()
    }

    /// As lazygit: an edit link opens its file in the editor, at its line if it has one, and
    /// any other link opens in the browser.
    fn open_link(&mut self, pane: PaneId, link: &str) -> Vec<Effect> {
        if let Some(entry) = diffstat::SCHEMES
            .iter()
            .find_map(|scheme| link.strip_prefix(scheme))
        {
            return self.jump_to_file(pane, entry);
        }
        let Some(target) = ["lazygit-edit://", "poorgit-edit://"]
            .iter()
            .find_map(|scheme| link.strip_prefix(scheme))
        else {
            return vec![Effect::OpenLink(link.to_owned())];
        };
        // A path, then an optional `:line`, as lazygit's `^lazygit-edit://(.+?)(?::(\d*))?$`.
        let (path, line) = match target.rsplit_once(':') {
            Some((path, line)) if line.bytes().all(|byte| byte.is_ascii_digit()) => (path, line),
            _ => (target, ""),
        };
        if path.is_empty() {
            return self.refuse(format!("Invalid lazygit-edit URL format: {link}"));
        }
        self.edit_file_of_diff(pane, path, line.parse().ok())
    }

    /// Scrolls `pane` to the diff of the file a diffstat entry names, once the rendering is
    /// read to its end: the diffstat is on screen only at the top of the diff, so the file is
    /// nearly always further down than has been read.
    fn jump_to_file(&mut self, pane: PaneId, entry: &str) -> Vec<Effect> {
        let shown = self.pane_mut(pane);
        shown.jump_to = Some(entry.to_owned());
        if shown.shown.as_ref().is_some_and(|shown| shown.done) {
            return self.finish_jump(pane);
        }
        vec![self.pane_mut(pane).read_all()]
    }

    /// Opens the file of the selected row of the focused pane in the editor, at its line.
    fn edit_line(&self) -> Vec<Effect> {
        let pane = self.pane(self.focused_pane);
        let (Some(selection), Some(shown)) = (pane.selection, &pane.shown) else {
            return vec![];
        };
        match poorgit_diff::line_to_edit(&shown.diff_lines(), selection.cursor) {
            Some((path, line)) => self.edit_file_of_diff(self.focused_pane, path, line),
            None => vec![],
        }
    }

    /// Opens the file at `path` of `pane`'s diff in the editor, at a line of the diff if given.
    fn edit_file_of_diff(&self, pane: PaneId, path: &str, line: Option<u32>) -> Vec<Effect> {
        let Some(shown) = &self.pane(pane).shown else {
            return vec![];
        };
        let version = match &shown.diff.request.source {
            Source::Side(DiffSide::Staged) => FileVersion::Index,
            Source::CommitRange { last, .. } => FileVersion::Commit(last.clone()),
            source => self
                .patch_commit(source)
                .map_or(FileVersion::WorkingTree, |hash| {
                    FileVersion::Commit(hash.to_owned())
                }),
        };
        vec![Effect::Edit {
            paths: vec![path.to_owned()],
            line,
            diff: Some(self.of_diff(version)),
        }]
    }

    fn finish_jump(&mut self, pane: PaneId) -> Vec<Effect> {
        let Some(entry) = self.pane_mut(pane).jump_to.take() else {
            return vec![];
        };
        let Some(shown) = &self.pane(pane).shown else {
            return vec![];
        };
        let lines = shown.diff_lines();
        let mut seen = HashSet::new();
        let (paths, rows): (Vec<&str>, Vec<usize>) = lines
            .iter()
            .enumerate()
            .flat_map(|(row, lines)| lines.iter().map(move |line| (line.path.as_str(), row)))
            .filter(|(path, _)| seen.insert(*path))
            .unzip();
        match diffstat::file_named(&entry, &paths).and_then(|index| rows.get(index)) {
            Some(&row) => {
                self.pane_mut(pane).scroll_to(row);
                vec![]
            }
            None => {
                let toast = format!("This diff has no file named '{entry}'");
                vec![self.toast(toast, status::Kind::ErrorToast)]
            }
        }
    }

    /// Shows a toast, and the effect that takes it away again.
    fn toast(&mut self, message: String, kind: status::Kind) -> Effect {
        let (id, after) = self.statuses.toast(message, kind);
        Effect::ExpireStatus { id, after }
    }

    fn commit_tree_options(&self) -> Options {
        let can_order = self.config.git.file_orderer().is_some();
        self.commit_layout
            .options(tree_options(&self.config), can_order)
    }

    /// What `ToggleTreeView` lays the focused panel's files out as.
    fn next_layout(&self) -> Option<Layout> {
        let view = self.view(self.focused);
        let (tree, _) = self.tree(view)?;
        let can_order = view != View::Files && self.config.git.file_orderer().is_some();
        Some(match tree.layout() {
            Layout::Flat if can_order => Layout::Ordered,
            layout => layout.toggled(),
        })
    }

    fn change_layout(&mut self) -> Vec<Effect> {
        let Some(layout) = self.next_layout() else {
            return vec![];
        };
        let view = self.view(self.focused);
        let effects = self.change_tree(|tree| tree.set_layout(layout));
        if view == View::Files {
            return effects;
        }
        self.commit_layout.choose(layout);
        let ordering = self.show_in_order(view);
        effects.into_iter().chain(ordering).collect()
    }

    /// The commits that the files `view` shows change between.
    fn range_of(&self, view: View) -> Option<DiffRange> {
        match view {
            View::CommitFiles => {
                let shown = self.commit_files.as_ref()?;
                Some((shown.parent.clone(), shown.hash.clone()))
            }
            View::ReviewFiles => self.reviews.review()?.source()?.range(),
            _ => None,
        }
    }

    /// Shows the diff of what is selected in `view`, with its files in the renderer's order if they
    /// are laid out by it, which is asked for if it isn't known yet.
    fn show_in_order(&mut self, view: View) -> Vec<Effect> {
        let range = self
            .range_of(view)
            .filter(|_| self.config.git.file_orderer().is_some());
        let layout = self.tree(view).map(|(tree, _)| tree.layout());
        let wanted = range
            .zip(layout)
            .and_then(|(range, layout)| self.commit_layout.want_order(layout, &range));
        let mut ordering = None;
        match wanted {
            Some(WantedOrder::Known(paths)) => self.put_in_order(view, paths),
            Some(WantedOrder::Ask(command)) => ordering = Some(Effect::Core(*command)),
            None => {}
        }
        let shown = self.show_selected_diff();
        shown.into_iter().chain(ordering).collect()
    }

    /// Keeps the selected path selected, or the first row until the user has moved from it.
    fn put_in_order(&mut self, view: View, paths: Vec<BString>) {
        let panel = match &self.commit_files {
            Some(commit_files) if view == View::CommitFiles => commit_files.panel,
            _ => Panel::Branches,
        };
        let height = self.panel_height(panel);
        let is_reading = self.main_focused;
        let Some((tree, list)) = self.tree_mut(view) else {
            return;
        };
        let is_untouched = !is_reading && list.selected == 0 && list.range.is_none();
        rebuild_tree_in_view(tree, list, height, |tree| {
            tree.set_order(paths);
        });
        if is_untouched {
            list.selected = 0;
            list.scroll_to_selection(tree.rows().len(), height);
        }
    }

    fn files_ordered(
        &mut self,
        range: DiffRange,
        paths: Result<Vec<String>, String>,
    ) -> Vec<Effect> {
        let paths = match self.commit_layout.ordered(range.clone(), paths) {
            Ok(paths) => paths,
            Err(error) => {
                self.notice = Some(error);
                return vec![];
            }
        };
        for view in [View::CommitFiles, View::ReviewFiles] {
            if self.range_of(view).as_ref() == Some(&range) {
                self.put_in_order(view, paths.clone());
            }
        }
        if self.range_of(self.view(self.focused)).is_some() {
            self.show_selected_diff()
        } else {
            vec![]
        }
    }

    /// Changes the focused panel's tree with `change`, keeping the selected path where it is still
    /// shown, and in view.
    fn change_tree(&mut self, change: impl FnOnce(&mut FileTree)) -> Vec<Effect> {
        let height = self.panel_height(self.focused);
        let Some((tree, list)) = self.tree_mut(self.view(self.focused)) else {
            return vec![];
        };
        rebuild_tree_in_view(tree, list, height, change);
        self.show_selected_diff()
    }

    /// The tree of files `view` shows, and its selection.
    fn tree(&self, view: View) -> Option<(&FileTree, &ListState)> {
        match view {
            View::Files => Some((&self.files, &self.files_list)),
            View::CommitFiles => self
                .commit_files
                .as_ref()
                .map(|commit_files| (&commit_files.files, &commit_files.list)),
            View::ReviewFiles => self.reviews.files().map(|files| (&files.tree, &files.list)),
            _ => None,
        }
    }

    fn tree_mut(&mut self, view: View) -> Option<(&mut FileTree, &mut ListState)> {
        match view {
            View::Files => Some((&mut self.files, &mut self.files_list)),
            View::CommitFiles => self
                .commit_files
                .as_mut()
                .map(|commit_files| (&mut commit_files.files, &mut commit_files.list)),
            View::ReviewFiles => self
                .reviews
                .files_mut()
                .map(|files| (&mut files.tree, &mut files.list)),
            _ => None,
        }
    }

    /// The file or directory selected in the focused panel, if it shows a tree of files.
    fn focused_node(&self) -> Option<&Node> {
        let (tree, list) = self.tree(self.view(self.focused))?;
        Some(tree.rows().get(list.selected)?.node)
    }

    pub fn selected_node(&self) -> Option<&Node> {
        self.files
            .rows()
            .get(self.files_list.selected)
            .map(|row| row.node)
    }

    /// The selected files and directories, less those inside a directory also selected.
    fn selected_nodes(&self) -> Vec<&Node> {
        self.files.nodes(self.files_list.selected_range())
    }

    /// How many rows of its list `panel` shows.
    fn panel_height(&self, panel: Panel) -> usize {
        match (self.view(panel), &self.branch_commits) {
            (View::BranchCommits, Some(branch_commits)) => {
                self.branch_commits_height(branch_commits.local_from.is_some())
            }
            _ => usize::from(layout::inner(self.areas().panel(panel)).height),
        }
    }

    /// How many of a branch's commits the branches panel has room for, whatever it shows now, beside
    /// the headings if they `diverged`.
    fn branch_commits_height(&self, diverged: bool) -> usize {
        let rows = usize::from(layout::inner(self.areas().panel(Panel::Branches)).height);
        rows.saturating_sub(if diverged { DIVERGENCE_HEADINGS } else { 0 })
    }

    /// Renders the selected node's unstaged changes in the main pane and its staged ones in the
    /// secondary pane, those that are shown and aren't being rendered already.
    fn show_selected_diff(&mut self) -> Vec<Effect> {
        self.diff_width = self.areas().main.width;
        match self.view(self.focused) {
            View::Commits | View::CommitFiles | View::Reflog | View::BranchCommits => {
                return self.show_selected_commit();
            }
            View::LocalBranches | View::Remotes | View::RemoteBranches | View::Tags => {
                return self.show_selected_branch();
            }
            View::PullRequests | View::ReviewFiles => return self.show_selected_review(),
            View::Stash => {
                let renderer = self.rendering_renderer();
                let shown = self
                    .stash
                    .selected_index()
                    .map(|index| (BString::default(), Vec::new(), Source::Stash(index)));
                return self.show_in_main(shown, renderer);
            }
            // A worktree or submodule has no diff to show.
            View::Worktrees | View::Submodules => return self.show_in_main(None, None),
            View::Status | View::Files => {}
        }
        let renderer = self.rendering_renderer();
        // As lazygit, a file git wrote conflict markers into shows them to resolve.
        let conflicted = self
            .selected_node()
            .and_then(|node| node.file.as_ref())
            .filter(|file| file.has_inline_merge_conflicts())
            .map(|file| file.path.to_string())
            .filter(|path| self.unmarked.as_ref() != Some(path));
        if let Some(path) = conflicted {
            if self
                .merge
                .as_ref()
                .is_none_or(|merge| merge.picker.path != path)
            {
                self.merge = None;
            }
            self.sides = Sides {
                unstaged: true,
                staged: false,
            };
            let mut effects = self.main.clear();
            effects.extend(self.secondary.clear());
            effects.push(Effect::Core(Command::LoadConflicts(path)));
            return effects;
        }
        self.merge = None;
        let Some(node) = self.selected_node() else {
            self.sides = Sides::default();
            let mut effects = self.main.clear();
            effects.extend(self.secondary.clear());
            return effects;
        };
        let path = node.path().to_owned();
        let paths: Arc<[BString]> = self.files.diff_paths(node).into();
        let unstaged = node.unstaged_side();
        let sides = Sides {
            unstaged: node.files().any(File::has_unstaged_changes),
            staged: node.files().any(File::has_staged_changes),
        };
        self.sides = sides;
        // Set once the sides are known, which decide whether the panes are side by side.
        let section = layout::inner(self.areas().main);
        let request = |side, pane| DiffRequest {
            path: path.clone(),
            paths: paths.clone(),
            source: Source::Side(side),
            renderer,
            columns: self
                .pane_area(pane)
                .map_or(section.width, |area| layout::inner(area).width)
                .max(1),
            // The whole window's height rather than the pane's, which changes as the staged pane
            // fits its content, and would render again each time.
            rows: section.height.max(1),
            context: self.config.git.diff_context_size,
            ignore_whitespace: self.config.git.ignore_whitespace_in_diff_view,
            in_order: false,
            hides_generated: None,
        };
        let requests = [
            request(unstaged, PaneId::Main),
            request(DiffSide::Staged, PaneId::Secondary),
        ];
        self.follow_focus_into_a_workable_pane();
        let mut effects = Vec::new();
        for (pane, request) in PaneId::ALL.into_iter().zip(requests) {
            let page = self.page(pane);
            effects.extend(if self.shows(pane) {
                self.pane_mut(pane).render(request, page)
            } else {
                self.pane_mut(pane).clear()
            });
        }
        effects
    }

    /// Renders the selected commit's stat and patch in the main pane, or the diff of the
    /// selected one of its files.
    fn show_selected_commit(&mut self) -> Vec<Effect> {
        let renderer = self.rendering_renderer();
        let shown = match (self.view(self.focused), &self.commit_files) {
            (View::Reflog, _) => self.reflog.selected().map(|entry| {
                let source = Source::Commit(entry.hash.clone());
                (BString::default(), Vec::new(), source)
            }),
            (View::CommitFiles, Some(commit_files)) => commit_files
                .files
                .rows()
                .get(commit_files.list.selected)
                .map(|row| {
                    (
                        row.node.path().to_owned(),
                        commit_files.files.diff_paths(row.node),
                        Source::CommitFile {
                            hash: commit_files.hash.clone(),
                            parent: commit_files.parent.clone(),
                        },
                    )
                }),
            (View::BranchCommits, _) => self.branch_commits.as_ref().and_then(|branch_commits| {
                commit_range(&branch_commits.commits.listed)
                    .filter(|_| !branch_commits.selects_both_sides())
                    .or_else(|| {
                        let commit = branch_commits.commits.listed.selected()?;
                        Some(Source::Commit(commit.hash.clone()))
                    })
                    .map(|source| (BString::default(), Vec::new(), source))
            }),
            _ => self
                .selected_commit_range()
                .or_else(|| {
                    self.selected_commit()
                        .map(|commit| Source::Commit(commit.hash.clone()))
                })
                .map(|source| (BString::default(), Vec::new(), source)),
        };
        self.show_in_main(shown, renderer)
    }

    /// Shows the changes to generated files in the diff between commits that the main pane has, or
    /// leaves them out again.
    fn toggle_generated(&mut self) -> Vec<Effect> {
        let Some(range) = (self.main.latest_request()).and_then(|request| request.source.range())
        else {
            return self.refuse(
                "Generated files are only left out of the diffs of pull requests, ranges of \
                 commits and the files of a commit",
            );
        };
        self.generated_shown =
            Some(range).filter(|range| self.generated_shown.as_ref() != Some(range));
        self.show_selected_diff()
    }

    fn selected_commit_range(&self) -> Option<Source> {
        commit_range(&self.commits.listed)
    }

    /// The Nerd Font icons to show, as `gui.nerdFontsVersion` has it.
    pub fn icons(&self) -> Option<Icons> {
        self.config.gui.nerd_fonts().map(Icons)
    }

    pub fn branch_look(&self) -> BranchLook<'_> {
        BranchLook {
            theme: &self.theme,
            colors: &self.branch_colors,
            icons: self.icons(),
        }
    }

    /// The icons for files, unless `gui.showFileIcons` turns them off.
    pub fn file_icons(&self) -> Option<Icons> {
        self.icons().filter(|_| self.config.gui.show_file_icons)
    }

    /// How the commits panel draws its lines.
    pub fn commit_line_options(&self) -> commits::LineOptions<'_> {
        commits::LineOptions {
            copied: self.copied.shown(),
            marked_base: self
                .marked_base
                .as_ref()
                .and_then(|hash| self.position_of(hash)),
            local_from: None,
            theme: &self.theme,
            background: self.background,
            parse_emoji: self.config.git.parse_emoji,
            hash_length: self.config.gui.commit_hash_length,
            icons: self.icons(),
        }
    }

    /// The command that gives the session the diff's context and whitespace settings, for the
    /// patches it builds.
    fn diff_options(&self) -> Effect {
        Effect::Core(Command::SetDiffOptions {
            context: self.config.git.diff_context_size,
            ignore_whitespace: self.config.git.ignore_whitespace_in_diff_view,
        })
    }

    /// Refuses `what` with no context to place a patch by, naming the key that adds context.
    fn refuse_without_context(&mut self, what: &str) -> Vec<Effect> {
        let increase = self
            .config
            .keybinding
            .universal
            .increase_context_in_diff_view
            .first()
            .map_or_else(String::new, ToString::to_string);
        self.refuse(format!(
            "{what} is not possible with a diff context size of 0. Increase the context using \
             '{increase}'."
        ))
    }

    /// The selected commit, unless it is an update-ref or exec todo, which has none.
    fn selected_commit(&self) -> Option<&GitCommit> {
        self.commits
            .listed
            .selected()
            .filter(|commit| !commit.hash.is_empty())
    }

    /// The hash of the commit, reflog entry or stash entry `view` has selected, whose files it
    /// can open.
    fn selected_hash(&self, view: View) -> Option<&str> {
        let hash = match view {
            View::Commits => &self.selected_commit()?.hash,
            View::BranchCommits => {
                &self
                    .branch_commits
                    .as_ref()?
                    .commits
                    .listed
                    .selected()?
                    .hash
            }
            View::Reflog => &self.reflog.selected()?.hash,
            View::Stash => &self.stash.selected()?.0.hash,
            _ => return None,
        };
        Some(hash)
    }

    /// Renders the selected local branch's log again if it is shown under another header than
    /// its pull request's now.
    fn show_pull_request_header(&mut self) -> Vec<Effect> {
        let log = self.selected_branch_log();
        let rendered = self.main.latest_request();
        if self.view(self.focused) == View::LocalBranches
            && rendered.map(|request| &request.source) != log.as_ref()
        {
            self.show_selected_branch()
        } else {
            Vec::new()
        }
    }

    /// Renders the selected branch's log in the main pane, or a remote branch's.
    fn show_selected_branch(&mut self) -> Vec<Effect> {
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

    /// Renders the selected pull request's diff in the main pane, as GitHub shows it, once its
    /// commits are here: of the selected one of its files, if they are open.
    fn show_selected_review(&mut self) -> Vec<Effect> {
        self.reviews.update_tab();
        let renderer = self.rendering_renderer();
        let range = self.reviews.review().and_then(Review::source);
        // The root item stands for the whole diff, which opens with its stat.
        let limit = self
            .reviews
            .files()
            .zip(self.focused_node())
            .filter(|(files, node)| node.path() != "." || files.tree.hides_files())
            .map(|(files, node)| (node.path().to_owned(), files.tree.diff_paths(node)));
        let (path, paths) = limit.unwrap_or_default();
        let shown = range.map(|range| (path, paths, range));
        let mut effects = self.show_in_main(shown, renderer);
        if let Some(review) = self.reviews.review() {
            if let Some(error) = review.merge_base_error() {
                self.notice = Some(error.to_owned());
            }
            self.main.loading |= review.wants_commits();
        }
        effects.extend(
            self.reviews
                .start_fetching()
                .map(|value| Effect::Core(Command::FetchReviewCommits(value))),
        );
        effects.extend(self.load_review_threads());
        effects.extend(self.load_review_files());
        effects
    }

    fn how_to_show_generated(&self) -> String {
        let key = &self
            .config
            .keybinding
            .universal
            .toggle_generated_in_diff_view;
        match key.first() {
            Some(key) => format!("press {key} to show them"),
            None => "set a key for toggleGeneratedInDiffView to show them".to_owned(),
        }
    }

    /// Renders `shown`, the path selected, the paths to limit the diff to, and what it is shown
    /// from, in the main pane alone, or nothing.
    fn show_in_main(
        &mut self,
        shown: Option<(BString, Vec<BString>, Source)>,
        renderer: Option<usize>,
    ) -> Vec<Effect> {
        let section = layout::inner(self.areas().main);
        self.sides = Sides {
            unstaged: true,
            staged: false,
        };
        let mut effects = self.secondary.clear();
        let Some((path, paths, source)) = shown else {
            effects.extend(self.main.clear());
            return effects;
        };
        let gutter = self.gutter_width(&source);
        let hides_generated = (source.range())
            .filter(|range| self.generated_shown.as_ref() != Some(range))
            .map(|_| self.how_to_show_generated());
        // Not a commit's in its panel, where moving through them would ask for the order of each.
        let is_whole_review = paths.is_empty()
            && matches!(
                self.view(self.focused),
                View::PullRequests | View::ReviewFiles
            );
        let request = DiffRequest {
            path,
            paths: paths.into(),
            source,
            renderer,
            columns: section.width.saturating_sub(gutter).max(1),
            rows: section.height.max(1),
            context: self.config.git.diff_context_size,
            ignore_whitespace: self.config.git.ignore_whitespace_in_diff_view,
            in_order: is_whole_review && self.commit_tree_options().layout == Layout::Ordered,
            hides_generated,
        };
        effects.extend(self.line_counts.want(&request).map(Effect::Core));
        let page = self.page(PaneId::Main);
        effects.extend(self.main.render(request, page));
        effects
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
            && self.main_focused
        {
            self.focused_pane = pane;
        }
    }

    /// The screen above the options bar, which popups are centred over.
    pub fn body_area(&self) -> Rect {
        Rect::new(0, 0, self.width, self.areas().footer.y)
    }

    pub fn areas(&self) -> layout::Areas {
        layout::areas(
            Rect::new(0, 0, self.width, self.height),
            self.focused,
            self.main_focused || self.command_log.focused,
            self.screen_mode,
            &self.config.gui,
            self.side_by_side(),
            self.command_log
                .window_height(self.height, self.config.gui.command_log_size),
        )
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
        if self.command_log.focused {
            self.command_log.focused = false;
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
}

/// The status that `change` shows until it is made, and the items it is about.
fn change_status(change: &Change) -> Option<(&'static str, Vec<Item>)> {
    match change {
        Change::Branch(op) | Change::Checkout(Checkout { op, .. }) => branch_status(op),
        Change::Discard { op, .. } => discard_status(op),
        Change::Sync(op) => Some(sync_status(op)),
        Change::Tag(op) => tag_status(op),
        Change::Rebase { op, .. } => rebase_status(op).map(in_footer),
        Change::Commit(op) => commit_status(op).map(in_footer),
        Change::Stash { op, .. } => Some(in_footer(stash_status(op))),
        Change::Undo { redo, .. } => Some(in_footer(undo_status(*redo))),
        Change::Stage(_)
        | Change::StageEntities { .. }
        | Change::ToggleStaged(_)
        | Change::StageAll
        | Change::AddWorktree { .. }
        | Change::WriteFile { .. }
        | Change::MergeFile { .. }
        | Change::ResolveConflict { .. }
        | Change::Remote(_)
        | Change::SetGithubBaseRemote(_) => None,
    }
}

/// `status`, about no item that could show it.
fn in_footer(status: &'static str) -> (&'static str, Vec<Item>) {
    (status, Vec::new())
}

fn branch_status(op: &BranchOp) -> Option<(&'static str, Vec<Item>)> {
    match op {
        BranchOp::Checkout(name) => Some((CHECKING_OUT, vec![Item::Branch(name.clone())])),
        BranchOp::CheckoutPrevious | BranchOp::CheckoutRemote(_) | BranchOp::Create { .. } => {
            Some(in_footer(CHECKING_OUT))
        }
        BranchOp::Delete(deletion) => Some((DELETING, deletion_items(deletion))),
        BranchOp::Rename { .. } | BranchOp::SetUpstream { .. } | BranchOp::UnsetUpstream(_) => None,
    }
}

fn discard_status(op: &DiscardOp) -> Option<(&'static str, Vec<Item>)> {
    match op {
        DiscardOp::Reset(_) => Some(in_footer(RESETTING)),
        DiscardOp::Worktree(path) => Some((DELETING, vec![Item::Worktree(path.clone())])),
        _ => None,
    }
}

fn tag_status(op: &TagOp) -> Option<(&'static str, Vec<Item>)> {
    match op {
        TagOp::Create { .. } => None,
        TagOp::Delete(name) => Some((DELETING, vec![Item::Tag(name.clone())])),
    }
}

fn stash_status(op: &StashOp) -> &'static str {
    match op {
        StashOp::Apply(_) => APPLYING_STASH,
        StashOp::Pop(_) => POPPING_STASH,
        // lazygit has no status for these; the stashing one fits as well as any.
        StashOp::Push { .. } | StashOp::Drop(_) | StashOp::Rename { .. } => STASHING,
    }
}

fn undo_status(redo: bool) -> &'static str {
    if redo { REDOING } else { UNDOING }
}

/// The waiting status a commit or amend run by `effect` shows until its `Committed`.
fn commit_status(op: &CommitOp) -> Option<&'static str> {
    match op {
        CommitOp::Commit { .. } => Some(COMMITTING),
        CommitOp::Amend => Some(AMENDING),
        _ => None,
    }
}

/// What stays on until it is reset, which the footer shows, as lazygit's modes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// A commit is marked as the base of the next rebase.
    MarkedBase,
    /// Commits are copied.
    Copied,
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

/// The range of `commits` selected, as lazygit's `GetSelectedRefRangeForDiffFiles`: none for
/// one commit, nor where either end is a todo.
fn commit_range(commits: &Listed<GitCommit>) -> Option<Source> {
    if !commits.list.selects_several() {
        return None;
    }
    let range = commits.list.selected_range();
    let last = commits.items.get(*range.start())?;
    let first = commits.items.get(*range.end())?;
    if first.is_todo() || last.is_todo() {
        return None;
    }
    Some(Source::CommitRange {
        first: first.hash.clone(),
        parent: first.parents.first().cloned(),
        last: last.hash.clone(),
    })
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

/// Shows the first commits `of` a branch or tag.
fn open_commits(of: CommitsOf) -> Effect {
    Effect::Core(Command::LoadBranchCommits {
        of,
        limit: Some(COMMIT_LIMIT),
        reload: false,
    })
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

/// The headings above the remote and the local commits of two branches that diverged.
const DIVERGENCE_HEADINGS: usize = 2;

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

/// Pull requests by their numbers, such as `#1, #2 and #3`.
fn listed(numbers: &[u64]) -> String {
    let numbers: Vec<_> = numbers.iter().map(|number| format!("#{number}")).collect();
    match &numbers[..] {
        [others @ .., last] if !others.is_empty() => format!("{} and {last}", others.join(", ")),
        _ => numbers.concat(),
    }
}

/// What to add to a title for a `merge` that waits.
fn when_ready(merge: &Merge) -> &'static str {
    if merge.when_ready { " when ready" } else { "" }
}

/// What a title calls the pull requests that `merge` merges: one by its number, more by how many.
fn merged(pull_request: &Reviewable, merge: &Merge) -> String {
    match &merge.numbers(pull_request)[..] {
        [number] => format!("#{number}"),
        numbers => format!("{} pull requests", numbers.len()),
    }
}

/// What `merge` does to `pull_request` where there is no message to write.
fn merge_prompt(pull_request: &Reviewable, merge: &Merge) -> String {
    let base = &merge.base;
    let is_alone = merge.numbers(pull_request).len() == 1;
    let its = if is_alone { "Its" } else { "Their" };
    let mut prompt = match merge.method {
        MergeMethod::Queue => {
            format!("{its} way of merging and commit messages are up to the queue.")
        }
        MergeMethod::Merge | MergeMethod::Squash if !is_alone => {
            "Each merges by a commit of its own.".to_owned()
        }
        MergeMethod::Merge | MergeMethod::Squash | MergeMethod::Rebase => {
            format!("{its} commits will be added to {base} as they are, without a merge commit.")
        }
    };
    if merge.when_ready {
        let it_has = if is_alone { "it has" } else { "they all have" };
        prompt.push_str(&format!(
            " This waits until {it_has} the checks and reviews that {base} requires."
        ));
    }
    prompt
}

/// The command `action` gives a commit's todo.
fn rebase_command(action: Action) -> TodoCommand {
    match action {
        Action::SquashDown => TodoCommand::Squash,
        Action::Fixup => TodoCommand::Fixup,
        Action::EditCommit => TodoCommand::Edit,
        Action::DropCommit => TodoCommand::Drop,
        _ => TodoCommand::Pick,
    }
}

fn reset_item((label, key, reset): (&str, char, Reset)) -> (&str, Option<char>, Chosen) {
    (label, Some(key), Chosen::Discard(DiscardOp::Reset(reset)))
}

/// The menu key `binding` gives, the first of its keys if that is a character.
fn menu_key(binding: &Keybinding) -> Option<char> {
    binding.first().and_then(|key| match key.code {
        KeyCode::Char(char) if !key.ctrl && !key.alt && !key.meta => Some(char),
        _ => None,
    })
}

fn is_conflicts_menu(popup: &Popup) -> bool {
    matches!(popup, Popup::Menu(menu) if menu.title == CONFLICTS)
}

/// Asks before `then` loses what it does, as lazygit's `confirmDiscardingNestedRepositories`.
fn losing_popup(then: Confirmed) -> Popup {
    let (title, loses) = match &then {
        Confirmed::Discard {
            op: DiscardOp::Checkout { .. },
            ..
        } => (
            "Checkout file",
            "Checking this out also discards the following.",
        ),
        Confirmed::Discard {
            op: DiscardOp::Lines { .. },
            ..
        } => ("Discard lines", "This discards the following for good."),
        Confirmed::Discard {
            op: op @ DiscardOp::Reset(_),
            ..
        } => (op.action(), "This discards the following for good."),
        Confirmed::LosingRebase {
            op:
                op @ (RebaseOp::Merge { .. }
                | RebaseOp::SquashMerge { .. }
                | RebaseOp::CherryPick(_)
                | RebaseOp::Revert(_)),
            ..
        } => (op.action(), "This discards the following for good."),
        Confirmed::LosingRebase { op, .. } if !matches!(op, RebaseOp::DiscardFromCommit { .. }) => {
            (op.action(), "Rebasing discards the following for good.")
        }
        Confirmed::Stash { op, .. } => (op.action(), "This discards the following for good."),
        Confirmed::Checkout(_) => (
            "Checkout branch",
            "Checking this out discards the following for good.",
        ),
        Confirmed::DeleteBranches(_) => (
            "Remove worktree",
            "Removing the worktrees discards the following for good.",
        ),
        _ => (
            "Discard changes",
            "Discarding this also discards the following.",
        ),
    };
    let lost = wording::list_losses(then.losses());
    Popup::Confirm {
        title: title.into(),
        prompt: format!("{loses} Are you sure?\n\n{lost}"),
        offset: 0,
        then,
    }
}

const QUEUE_MENU: &str = "Cancel a change";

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

/// Asks whether to leave while the changes of `waiting` are queued.
fn leaving_prompt(waiting: &[SentChange]) -> String {
    if waiting.is_empty() {
        return "Nothing is queued any more. Do you still want to leave?".into();
    }
    let waiting: Vec<_> = (waiting.iter())
        .map(|sent| format!("- {}", sent.change.name()))
        .collect();
    format!(
        "These changes are queued, and won't be made if you leave now. What is already running \
         will finish. Are you sure?\n\n{}",
        wording::first_of(&waiting, "\n")
    )
}

/// A range being selected by dragging in a diff pane, from the row clicked.
#[derive(Debug)]
struct PaneDrag {
    pane: PaneId,
    from: usize,
    autoscroll: Autoscroll,
}

/// A drag of the selected commits, as the lazygit fork's `commitDragState`.
#[derive(Debug)]
struct CommitDrag {
    /// The commit pressed, which a release without moving selects, as a click would.
    pressed: usize,
    /// The selection's first and last commit at the press.
    start: usize,
    end: usize,
    dragged: Vec<DraggedCommit>,
    /// The highest and lowest places they can go.
    min: Destination,
    max: Destination,
    /// Where they go if dropped now, or `None` where they would stay put.
    destination: Option<Destination>,
    /// Whether the pointer moved since the press, which tells a drag from a click.
    moved: bool,
    /// Whether the pointer left the row pressed: only then do the stack's branches show, or a
    /// click that moved a little could make rows appear and offer somewhere to drop.
    left_pressed_row: bool,
    autoscroll: Autoscroll,
}

impl CommitDrag {
    fn can_scroll(&self, direction: isize) -> bool {
        can_scroll_drag((self.min, self.max, self.destination), direction)
    }
}

/// Whether scrolling `direction`, up if negative, could find somewhere further to drop dragged
/// commits, as far as `min` and `max` and they are at `destination`.
fn can_scroll_drag(
    (min, max, destination): (Destination, Destination, Option<Destination>),
    direction: isize,
) -> bool {
    let edge = if direction < 0 { min } else { max };
    destination != Some(edge)
}

/// What tells a dragged commit apart, to find it again once a refresh has moved it.
#[derive(Debug, PartialEq, Eq)]
struct DraggedCommit {
    hash: String,
    subject: String,
    action: Option<poorgit_git::TodoAction>,
}

impl DraggedCommit {
    fn of(commit: &GitCommit) -> Self {
        Self {
            hash: commit.hash.clone(),
            subject: commit.subject.clone(),
            action: commit.action.clone(),
        }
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

/// The waiting status a rebase shows, as lazygit's: what it does to the commit acted on, or
/// for a step of what is under way, what that is. A change of todos is too quick for one.
fn rebase_status(op: &RebaseOp) -> Option<&'static str> {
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
        RebaseOp::Revert(_) => REVERTING,
        RebaseOp::AmendTo(_) | RebaseOp::AmendAttribute { .. } => AMENDING,
        RebaseOp::DiscardFromCommit { .. } => REBASING,
        RebaseOp::Autosquash(_) => SQUASHING,
        RebaseOp::CreateFixup(_) | RebaseOp::CreateAmend { .. } => CREATING_FIXUP_COMMIT,
        RebaseOp::RewordInEditor(_)
        | RebaseOp::ChangeTodos(_)
        | RebaseOp::MoveTodos { .. }
        | RebaseOp::DeleteUpdateRefs { .. } => return None,
        RebaseOp::Step(operation, _)
        | RebaseOp::StageAndContinue { operation, .. }
        | RebaseOp::DiscardAndAbort { operation, .. } => wording::operation_status(*operation),
        RebaseOp::Patch {
            op: PatchOp::Apply { .. },
            ..
        } => return None,
        RebaseOp::Patch { .. } | RebaseOp::Resume { .. } => REBASING,
    })
}

fn sync_status(op: &SyncOp) -> (&'static str, Vec<Item>) {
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

/// `jumpToBlock`'s keys, in the side panels' order.
fn universal_jumps(keys: &[Keybinding]) -> impl Iterator<Item = (&Keybinding, Action)> {
    keys.iter()
        .zip(Panel::ALL)
        .map(|(binding, panel)| (binding, Action::JumpToBlock(panel)))
}

/// The menu section of agents that may have nothing to do with the repository.
const ELSEWHERE: &str = "Elsewhere";

/// Offers to give `agent` the comment.
fn agent_item(agent: Agent, section: &'static str, comment: AgentComment) -> MenuItem {
    const NAME_WIDTH: usize = 40;
    let mut label = shorten(&agent.name, NAME_WIDTH);
    if let Some(folder) = agent.folder() {
        label.push_str(&format!(" in {folder}"));
    }
    let pasted = matches!(agent.via, Via::Tmux { .. }).then_some("pasted, you press enter");
    let notes: Vec<&str> = agent.status.as_deref().into_iter().chain(pasted).collect();
    if !notes.is_empty() {
        label.push_str(&format!(" ({})", notes.join(", ")));
    }
    MenuItem {
        label,
        keys: Vec::new(),
        section: Some(section),
        then: Chosen::SendComment { agent, comment },
    }
}

#[cfg(test)]
pub mod tests;
