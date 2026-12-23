use std::cmp::Reverse;
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;

use poorgit_agents::{Agent, Comment as AgentComment, Delivery, Place, Via};
use poorgit_config::{
    Background, DiffRenderer, DiffRendererKind, FileTreeSortOrder, FilterMode, MainPanelSplitMode,
    ScreenMode, SplitDiff,
};
use poorgit_core::pull_requests::{self, PullRequestDiff, PullRequests};
use poorgit_core::{
    AmendTarget, BranchDeletion, BranchFailure, BranchOp, COMMIT_LIMIT, Capabilities, Checkout,
    Command, CommitOp, CommitsOf, DiscardOp, EntityStaging, Event, GraphedCommits, IntoBranch,
    LeftWorktrees, MergePlan, PaneFile, RebaseFailure, RebaseOp, RemoteOp, SelectedLines, Snapshot,
    StashOp, SyncFailure, SyncOp, TagOp, stash_label,
};
pub use poorgit_core::{CommentOn, DiffRequest, Source};
use poorgit_diff::{ChangeLine, CustomPatch, FileInPatch, FileLines};
use poorgit_filetree::{FileTree, Node, Options, SortOrder};
use poorgit_git::bstr::{BStr, BString};
use poorgit_git::command_log::Logged;
use poorgit_git::{
    AuthorChange, Branch, Commit as GitCommit, CommitChanges, CommitStatus, DiffSide, DiscardLoss,
    Discards, FastForwardPreference, File, Head, Lease, MergeStrategy, MergeVariant, NewUpstream,
    Operation, OperationStep, PatchOp, PushTarget, RebaseOnto, RebaseStop, Reconcile, ReflogEntry,
    Remote, RemoteBranch, Reset, ResetMode, Resolution, StashKind, Submodule, Tag, TodoChange,
    TodoCommand, TodoEdit, TodoTarget, UpstreamStatus, Worktree, short_hash, short_ref_name,
};
use poorgit_graph::Graph;
use poorgit_hosting::forge::{Fetched, Forges, HostedRemote};
use poorgit_hosting::pull_request::{
    Comment, PullRequest, ReviewChange, ReviewRequest, Reviewable, Thread, Verdict,
};
use poorgit_renderer::Update;
use poorgit_search::Filter;
use poorgit_term::Image;
use ratatui::layout::{Direction, Position, Rect};
use unicode_width::UnicodeWidthStr;

use crate::Config;
use crate::autoscroll::{Autoscroll, Tick};
use crate::branches::{self, BranchColors, BranchLook};
use crate::command_log::{self, CommandLog};
use crate::commits;
use crate::consumers::{ConsumersPopup, ConsumersRequest, Outcome};
use crate::diffstat;
use crate::icons::Icons;
use crate::keybindings::{Key, KeyCode, Keybinding, UniversalKeys};
use crate::list::{FilterOn, List, ListState, Listed, StashEntry, rebuild_tree};
use crate::markdown::Look;
use crate::merge_conflicts::{MergeView, Pick};
use crate::pane::{DiffPane, PaneId, Rendering};
use crate::pictures::{Fit, Fitting, Pictures};
use crate::popup::{
    Chosen, Commit, CommitMessage, Confirmed, Menu, MenuItem, MessageFor, PatchAction, Popup,
    Prompted, PullRequestInto, Purpose, TextBox, ThreadReader, Written,
};
use crate::reviews::{self, Reviews};
use crate::search::{Answer, Match, Search, SearchPrompt, Searched};
use crate::selection::{self, Blocks, Row as SelectRow, Selection};
use crate::status::{self, Item, Statuses};
use crate::text_input::TextInput;
use crate::theme::Theme;
use crate::view::{self, Size};
use poorgit_git::undo;

/// The side panels, top to bottom, as `1`–`5` jump to them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Panel {
    Status,
    Files,
    Branches,
    Commits,
    Stash,
}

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

impl Panel {
    pub const ALL: [Panel; 5] = [
        Panel::Status,
        Panel::Files,
        Panel::Branches,
        Panel::Commits,
        Panel::Stash,
    ];

    pub fn title(self) -> &'static str {
        match self {
            Panel::Status => "Status",
            Panel::Files => "Files",
            Panel::Branches => "Local branches",
            Panel::Commits => "Commits",
            Panel::Stash => "Stash",
        }
    }

    pub fn index(self) -> usize {
        Panel::ALL
            .iter()
            .position(|&panel| panel == self)
            .unwrap_or_default()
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
    NextUnviewed,
    /// Goes from the comment selected in the comments tab to its lines in the diff.
    GoToComment,
    Comment,
    DeleteComment,
    SubmitReview,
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
            Action::NextUnviewed => "Go to next unviewed file",
            Action::GoToComment => "Go to the comment's lines",
            Action::Comment => "Comment",
            Action::DeleteComment => "Delete pending comment",
            Action::SubmitReview => "Submit review",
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
            Action::ToggleTreeView => "Toggle file tree view",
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

#[derive(Debug, Clone, Copy)]
enum Scroll {
    Up(usize),
    Down(usize),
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
    Notice(String),
    /// The command of an editor that needs the terminal.
    EditorFound(String),
    /// A git command that changed something, or what it printed, for the command log.
    CommandLogged(Logged),
    /// The popup of this number has been shown long enough to read.
    PopupRead(u64),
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
    /// The files commit `hash`, opened from `panel`, changes, or why they couldn't be read. If
    /// `reload`, it is what the commit whose files are shown has become.
    CommitFilesLoaded {
        panel: Panel,
        hash: String,
        reload: bool,
        result: Result<CommitChanges, String>,
    },
    /// Commit `hash`'s message, opened for `then`, or why it couldn't be read.
    CommitMessageLoaded {
        hash: String,
        then: MessageFor,
        result: Result<String, String>,
    },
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
const PATCH_COMMIT_GONE: &str = "The patch's commit isn't among the commits";
const COMMIT_GONE: &str = "That commit isn't among the commits any more";
const CONFLICTS: &str = "Conflicts!";
const ALREADY_REBASING: &str = "Can't perform this action during a rebase";
const NO_BASE_BRANCH: &str = "Couldn't determine base branch";
const NO_BRANCH_CHECKED_OUT: &str = "No branch is checked out";
const NO_COMMITS_YET: &str = "The checked-out branch has no commits yet";
const CANNOT_REBASE_NOW: &str = "Cannot rebase while rebasing or merging";
const REWORDING: &str = "Rewording";
const MOVING: &str = "Moving";
const CREATING_FIXUP_COMMIT: &str = "Creating fixup commit";
const MUST_SELECT_TODOS: &str =
    "When rebasing, this action only works on a selection of TODO commits.";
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
    pub files: Vec<PatchFile>,
}

/// The commit a custom patch is built from, and whether the patch can be moved out of it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PatchSource {
    pub commit: String,
    pub can_rebase: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PatchFile {
    pub path: String,
    /// The lines, or `None` for the whole file.
    pub lines: Option<Vec<ChangeLine>>,
}

/// What is said of an operation under way, as lazygit words it.
pub struct OperationWords {
    /// Its waiting status, such as `Rebasing`.
    pub status: &'static str,
    /// As the status panel names it, in parentheses.
    pub lowercase: &'static str,
    /// The title of its options menu.
    pub options: &'static str,
    /// The options bar's name for the key that opens the menu.
    pub view_options: &'static str,
    /// As in "Abort the rebase".
    pub name: &'static str,
}

pub fn operation_words(operation: Operation) -> OperationWords {
    let (status, lowercase, options, view_options, name) = match operation {
        Operation::Rebase => (
            "Rebasing",
            "rebasing",
            "Rebase options",
            "View rebase options",
            "the rebase",
        ),
        Operation::Merge | Operation::SquashMerge => (
            "Merging",
            "merging",
            "Merge options",
            "View merge options",
            "the merge",
        ),
        Operation::CherryPick => (
            "Cherry-picking",
            "cherry-picking",
            "Cherry-pick options",
            "View cherry-pick options",
            "the cherry-pick",
        ),
        Operation::Revert => (
            "Reverting",
            "reverting",
            "Revert options",
            "View revert options",
            "the revert",
        ),
        Operation::ApplyPatches => (
            "Applying patches",
            "applying patches",
            "Applying patches",
            "View 'am' options",
            "applying patches",
        ),
    };
    OperationWords {
        status,
        lowercase,
        options,
        view_options,
        name,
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

/// The diff that files to open are of, which the working tree may not have.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OfDiff {
    /// The other worktree to open them from, if not this one.
    pub worktree: Option<PathBuf>,
    pub version: Version,
}

/// The version of a file a diff leads to, whose lines it numbers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Version {
    WorkingTree,
    Index,
    Commit(String),
}

#[derive(Debug, PartialEq, Eq)]
pub enum Effect {
    /// Asks the repository's session.
    Core(Command),
    /// Opens the repository at `path` in place of this one, which, entering a submodule, is
    /// kept to return to.
    OpenRepo {
        path: PathBuf,
        return_here: bool,
        open_on: Option<OpenOn>,
    },
    /// Takes toast `id` away after a while.
    ExpireStatus {
        id: u64,
        after: std::time::Duration,
    },
    /// Sends `Message::Autoscroll` once the tick is due.
    Autoscroll(Tick),
    /// Reads the files commit `hash`, opened from `panel`, changes, or if `reload`, what the commit
    /// whose files are shown has become.
    LoadCommitFiles {
        panel: Panel,
        hash: String,
        reload: bool,
    },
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
    /// Reads commit `hash`'s message for `then`.
    LoadCommitMessage {
        hash: String,
        then: MessageFor,
    },
    /// Sends `PopupRead` in a moment.
    GiveTimeToRead(u64),
}

impl Effect {
    /// Whether it is answered by a message that opens a popup, so that one is expected.
    fn answers_with_popup(&self) -> bool {
        matches!(
            self,
            Self::Core(
                Command::Sync(_)
                    | Command::AnswerCredential(_)
                    | Command::PlanMerge(_)
                    | Command::PlanRebase { .. }
                    | Command::FindBaseBranch(_)
                    | Command::StageAll
                    | Command::FindConsumers(_)
            ) | Self::LoadCommitMessage { .. }
        )
    }
}

/// What opens once the popup in use is closed.
#[derive(Debug, PartialEq, Eq)]
enum Waiting {
    Popup(Box<Popup>),
    /// Asks before `then` loses what it does, if `head` is still what is checked out.
    Losing {
        then: Confirmed,
        head: Option<Head>,
    },
    /// Works a menu out again, as what it offers may have changed while it waited.
    Plan(Effect),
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
    /// The hosting services whose pull requests and reviews are read.
    pub forges: Forges,
    pub capabilities: Capabilities,
    pub pictures: Pictures,
    pub repo_name: String,
    pub head: Option<Head>,
    pub files: FileTree,
    pub files_list: ListState,
    pub commits: Listed<GitCommit>,
    pub commit_graph: Graph,
    /// The selected commit's files, while the commits panel shows them.
    pub commit_files: Option<CommitFiles>,
    pub branches: Listed<Branch>,
    pub branches_tab: BranchesTab,
    pub remotes: Listed<Remote>,
    /// The branches of a remote the remotes tab shows in place of the remotes.
    pub remote_branches: Option<RemoteBranches>,
    /// The commits of a branch or tag the branches panel shows in place of the branches.
    pub branch_commits: Option<BranchCommits>,
    pushes_to_current: bool,
    updates_refs: bool,
    /// How many popups have opened unexpectedly, as a key meant for what was there before isn't an
    /// answer to one.
    popups_opened: u64,
    /// The last of them to have been shown long enough to read.
    popup_read: u64,
    /// Whether a popup opened by `open` since the last message.
    popup_arrived: bool,
    /// Whether the last key pressed started what answers with a popup, which is then expected.
    asked_for_popup: bool,
    pub copied: Copied,
    pub pull_requests: PullRequests,
    /// The commit that the next rebase onto a branch leaves behind, with those below it.
    pub marked_base: Option<String>,
    pub command_log: CommandLog,
    /// The selected commits being dragged, to move them where they are dropped.
    commit_drag: Option<CommitDrag>,
    /// The commits whose line marks them as the head of a branch of the stack.
    pub stack_branch_heads: HashSet<String>,
    pub stash: Listed<StashEntry>,
    pub commits_tab: CommitsTab,
    pub reflog: Listed<ReflogEntry>,
    pub tags: Listed<Tag>,
    pub reviews: Reviews,
    /// What was typed in a box closed without sending it, to go on with. A comment to an agent is
    /// kept until one has it, or it is copied.
    unsent: Option<TextBox>,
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
    /// The status of the fetch, pull or push under way.
    syncing: Option<u64>,
    /// The most commits the last refresh read, or `None` once refreshes read them all.
    commit_limit: Option<usize>,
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
    pub popup: Option<Popup>,
    /// The prompt for what to filter or search for, which takes the keys before `popup`, whose
    /// menu it may filter.
    pub prompt: Option<SearchPrompt>,
    /// The match to go to once all the commits `View` lists are read, unless the user goes on to
    /// something else.
    awaited_match: Option<(View, Match)>,
    /// What each was filtered or searched for before, the latest last.
    search_history: HashMap<Searched, Vec<String>>,
    /// What opens once the popup in use is closed.
    waiting: VecDeque<Waiting>,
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
    pub fn new(repo_name: String, config: Config, background: Background) -> Self {
        let files = FileTree::new(tree_options(&config));
        let forges = Forges::default();
        let capabilities = Capabilities::resolve(config.features, !forges.is_empty());
        Self {
            command_log: CommandLog::new(&config),
            theme: Theme::new(&config.gui.theme, background),
            branch_colors: BranchColors::new(&config.gui.theme.branch_color_patterns),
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
            commits: Listed::default(),
            commit_graph: Graph::default(),
            commit_files: None,
            branches: Listed::default(),
            branches_tab: BranchesTab::Local,
            remotes: Listed::default(),
            remote_branches: None,
            branch_commits: None,
            pushes_to_current: false,
            updates_refs: false,
            popups_opened: 0,
            popup_read: 0,
            popup_arrived: false,
            asked_for_popup: false,
            copied: Copied::default(),
            pull_requests: PullRequests::default(),
            marked_base: None,
            commit_drag: None,
            stack_branch_heads: HashSet::new(),
            stash: Listed::default(),
            commits_tab: CommitsTab::Commits,
            reflog: Listed::default(),
            tags: Listed::default(),
            reviews: Reviews::default(),
            unsent: None,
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
            syncing: None,
            commit_limit: None,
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
            side_left: 0,
            hovered: None,
            sides: Sides::default(),
            notice: None,
            statuses: Statuses::default(),
            popup: None,
            prompt: None,
            awaited_match: None,
            search_history: HashMap::new(),
            waiting: VecDeque::new(),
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
        let mut effects = Vec::new();
        if self.capabilities.pull_requests {
            effects.push(Effect::Core(Command::LoadCachedPullRequests));
        }
        effects.push(Effect::Core(Command::Refresh));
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
        let mut effects = self.handle(message);
        if typed {
            self.asked_for_popup = effects.iter().any(Effect::answers_with_popup);
        }
        // A menu that closes on its own takes the prompt filtering it along.
        self.prompt.take_if(|prompt| {
            prompt.searched == Searched::Menu && !matches!(self.popup, Some(Popup::Menu(_)))
        });
        let unexpected = std::mem::take(&mut self.popup_arrived) && !typed && !self.is_expected();
        let free = self.popup.is_none();
        effects.extend(self.open_waiting());
        if unexpected || (free && self.popup.is_some()) {
            self.popups_opened += 1;
            effects.push(Effect::GiveTimeToRead(self.popups_opened));
        }
        if self.popup.is_none() {
            self.popup_read = self.popups_opened;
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
        for effect in &effects {
            if let Effect::Core(command) = effect
                && let Some(action) = command_log::action(command)
            {
                self.command_log.action(action);
            }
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

    fn handle(&mut self, message: Message) -> Vec<Effect> {
        match message {
            Message::Key(key) => return self.key(&key),
            Message::Resize { width, height } => {
                self.width = width;
                self.height = height;
                return self.relaid_out();
            }
            Message::Refresh => return vec![Effect::Core(Command::Refresh)],
            // As lazygit's `PostFetchRefresh`.
            Message::Core(Event::Fetched) => self.pull_requests.want(),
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
                        if matches!(self.popup, Some(Popup::Consumers(_))) {
                            self.popup = None;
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
            Message::Core(Event::AgentsFound { comment, found }) => {
                self.statuses.stop(FINDING_AGENTS);
                self.open_agents_menu(comment, found.agents);
                if !found.problems.is_empty() {
                    self.notice = Some(found.problems.join("; "));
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
            Message::PopupRead(popup) => self.popup_read = self.popup_read.max(popup),
            Message::Core(Event::Started(action)) => self.command_log.action(action.into()),
            Message::Core(Event::PullRequestsCached(cached)) => {
                let matched = cached.and_then(|cached| {
                    let (branches, remotes) = (&self.branches.items, &self.remotes.items);
                    self.pull_requests.cached(cached, branches, remotes)
                });
                if let Err(error) = matched {
                    self.pull_requests_failed(&error);
                }
                return self.show_pull_request_header();
            }
            Message::Core(Event::PullRequestsFetched(Ok(fetched))) => {
                let (branches, remotes) = (&self.branches.items, &self.remotes.items);
                match self.pull_requests.fetched(fetched, branches, remotes) {
                    Ok(Some(remotes)) => self.ask_for_github_base_remote(remotes),
                    Ok(None) => {}
                    Err(error) => self.pull_requests_failed(&error),
                }
                return self.show_pull_request_header();
            }
            Message::Core(Event::PullRequestsFetched(Err(error))) => {
                self.pull_requests.failed();
                self.pull_requests_failed(&error);
            }
            Message::Core(Event::ReviewsLoaded(result)) => return self.reviews_loaded(result),
            Message::Core(Event::ReviewThreadsLoaded { id, threads }) => {
                if let Err(error) = &threads {
                    self.notice = Some(error.clone());
                }
                self.reviews.threads_loaded(id, threads);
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
            Message::Core(Event::ReviewFilesLoaded { commits, files }) => {
                return self.review_files_loaded(commits, files);
            }
            Message::Core(Event::ViewedFilesLoaded { id, viewed }) => {
                if let Err(error) = &viewed {
                    self.notice = Some(error.clone());
                }
                self.reviews.viewed_loaded(&id, viewed.ok());
                return self.load_review_files();
            }
            Message::Core(Event::ImageLoaded { url, image }) => self.pictures.loaded(url, image),
            Message::PictureFitted { fit, image } => self.pictures.fitted(fit, image),
            Message::Core(Event::MarkedViewed { id, result }) => {
                self.reviews.marked(&id, result.is_ok());
                if let Err(error) = result {
                    self.alert(error);
                }
                return self.load_review_files();
            }
            Message::Core(Event::GithubBaseRemoteSet(result)) => {
                if let Err(error) = result {
                    self.alert(error);
                }
                return self.refresh_asked_for();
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
            Message::Paste(_) if self.popup_read != self.popups_opened => {}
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
                            first_of(&paths, "\n")
                        ),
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
                    self.waiting.push_front(Waiting::Popup(Box::new(popup)));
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
                    Ok(()) => vec![Effect::OpenRepo {
                        path: path.into(),
                        return_here: false,
                        open_on: Some(OpenOn::Worktrees),
                    }],
                    Err(error) => {
                        self.alert(error);
                        vec![]
                    }
                };
            }
            Message::Core(Event::Undone { redo, result }) => {
                self.statuses.stop(if redo { REDOING } else { UNDOING });
                if let Err(error) = result {
                    self.alert(error);
                }
            }
            Message::Core(Event::Discarded { op, result }) => return self.discarded(op, result),
            Message::Core(Event::TagDone { op, result }) => {
                if let TagOp::Delete(name) = &op {
                    self.statuses.stop_on(DELETING, &[Item::Tag(name.clone())]);
                }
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
            Message::CommitFilesLoaded {
                panel,
                hash,
                reload,
                result,
            } => return self.commit_files_loaded(panel, hash, reload, result),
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
            Message::CommitMessageLoaded { hash, then, result } => match result {
                Ok(message) => {
                    let (summary, description) = message
                        .split_once('\n')
                        .map_or((message.as_str(), ""), |(summary, rest)| {
                            (summary, rest.trim_start_matches('\n'))
                        });
                    let purpose = match then {
                        MessageFor::Reword => Purpose::Reword { hash },
                        MessageFor::Amend { with_changes } => Purpose::AmendCommit {
                            hash,
                            original_subject: summary.to_owned(),
                            with_changes,
                        },
                    };
                    self.open(Popup::CommitMessage(CommitMessage::new(
                        summary,
                        description,
                        purpose,
                    )));
                }
                Err(error) => self.notice = Some(error),
            },
            // The event loop answers these itself, as messages of its own.
            Message::Core(
                Event::TerminalRequested(_)
                | Event::CommitMessageLoaded { .. }
                | Event::CommitFilesLoaded { .. }
                | Event::PatchBuilt(_)
                | Event::Rendered { .. }
                | Event::RenderNotice(_),
            ) => {}
            // It shows a branch's log rather than its changes, and its commit files no line
            // counts, so it never asks for either.
            Message::Core(Event::CommitLineCountsLoaded { .. } | Event::BranchCompared { .. }) => {}
            Message::Core(Event::Committed { op, result }) => {
                if let Some(status) = commit_status(&op) {
                    self.statuses.stop(status);
                }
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
        if self.popup.is_some() {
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
        // A refresh reading the first commits may land after the one asking for all.
        if self.commits.items.is_empty()
            || self.commit_limit.is_some()
            || snapshot.commit_limit.is_none()
        {
            self.commits.set(snapshot.commits.commits, commits_height);
            self.commit_graph = snapshot.commits.graph;
            self.commit_limit = snapshot.commit_limit;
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
        self.stack_branch_heads =
            self.stack_branch_heads_in(&self.commits.items, self.current_branch());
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
            let shown_only = conflicted_files_shown(files, &snapshot.files);
            files.set_files(snapshot.files);
            if files.shown_only() != shown_only.as_ref() {
                files.show_only(shown_only);
            }
        });
        let mut effects = self.show_selected_diff();
        let height = self.panel_height(Panel::Files);
        self.files_list.clamp(self.files.rows().len(), height);
        effects.extend(self.follow_amended_commit());
        effects.extend(self.follow_marked_base());
        effects.extend(self.go_to_awaited_match(View::Commits));
        // As lazygit refreshes its sub-commits.
        effects.extend(self.branch_commits.as_ref().map(BranchCommits::reload));
        if self.capabilities.pull_requests {
            let fetch = self.pull_requests.refreshed(
                &self.branches.items,
                &self.remotes.items,
                &self.forges,
                &self.config.services,
            );
            match fetch {
                Ok(fetch) => effects
                    .extend(fetch.map(|value| Effect::Core(Command::FetchPullRequests(value)))),
                Err(error) => self.pull_requests_failed(&error),
            }
        }
        effects
    }

    fn paste(&mut self, text: &str) -> Vec<Effect> {
        let line = text.trim_matches(['\r', '\n']);
        let line = line.replace("\r\n", " ").replace(['\r', '\n', '\t'], " ");
        let mut effects = Vec::new();
        if matches!(&self.popup, Some(Popup::Menu(menu)) if menu.filters_as_typed)
            && self.prompt.is_none()
        {
            effects = self.start_search();
        }
        if let Some(prompt) = &mut self.prompt {
            prompt.input.insert(&line);
            effects.extend(self.filter_as_typed());
            return effects;
        }
        match &mut self.popup {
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

    fn synced(&mut self, op: SyncOp, result: Result<(), SyncFailure>) -> Vec<Effect> {
        if let Some(status) = self.syncing.take() {
            self.statuses.expire(status);
        }
        // As lazygit's `PostFetchRefresh`, whatever the sync did.
        self.pull_requests.want();
        self.close_if(|popup| matches!(popup, Popup::Credential { .. }));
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
                self.open(self.force_push_popup(&replaced, branch, Lease::Tip(tip), target));
            }
            (Err(SyncFailure::Diverged), SyncOp::Pull { .. }) => self.offer_to_reconcile(),
            (
                Err(SyncFailure::Rejected(_) | SyncFailure::Deleting(_) | SyncFailure::Diverged),
                _,
            ) => {}
            (Err(SyncFailure::Failed(error)), _) => self.alert(error),
        }
        vec![]
    }

    fn discarded(
        &mut self,
        op: DiscardOp,
        result: Result<Vec<DiscardLoss>, String>,
    ) -> Vec<Effect> {
        match &op {
            DiscardOp::Reset(_) => self.statuses.stop(RESETTING),
            DiscardOp::Worktree(path) => self
                .statuses
                .stop_on(DELETING, &[Item::Worktree(path.clone())]),
            _ => {}
        }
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
                    self.commits.list = ListState::default();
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
            // Asked for before all of them were.
            (Ok(_), Some(shown)) if reload && limit.is_some() && shown.limit.is_none() => {}
            (Ok(read), Some(shown)) if reload => {
                // Commits fetched come in above the local ones.
                let moved = shown.local_from.is_some() && shown.follow_selected(&read.commits);
                shown.commits.set(read.commits, height);
                if moved {
                    let len = shown.commits.items.len();
                    shown.commits.list.scroll_as_little(len, height);
                }
                shown.graph = read.graph;
                shown.local_from = read.local_from;
                shown.stack_branch_heads = stack_branch_heads;
            }
            (Ok(read), _) => {
                let mut listed = Listed::default();
                listed.set(read.commits, height);
                self.branch_commits = Some(BranchCommits {
                    of,
                    limit,
                    commits: listed,
                    graph: read.graph,
                    local_from: read.local_from,
                    stack_branch_heads,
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
        if matches!(
            op,
            BranchOp::Checkout(_)
                | BranchOp::CheckoutPrevious
                | BranchOp::CheckoutRemote(_)
                | BranchOp::Create { .. }
        ) {
            self.statuses.stop(CHECKING_OUT);
        }
        if let BranchOp::Delete(deletion) = &op {
            self.statuses.stop_on(DELETING, &deletion_items(deletion));
        }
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
                    then: Confirmed::Branch(BranchOp::Create { name, base }),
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

    fn commit_files_loaded(
        &mut self,
        panel: Panel,
        hash: String,
        reload: bool,
        result: Result<CommitChanges, String>,
    ) -> Vec<Effect> {
        if reload {
            return self.commit_files_reloaded(hash, result);
        }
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
                let mut tree = FileTree::new(tree_options(&self.config));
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
                return self.show_selected_diff();
            }
            Err(error) => self.notice = Some(error),
        }
        vec![]
    }

    fn rebased(&mut self, op: RebaseOp, result: Result<(), RebaseFailure>) -> Vec<Effect> {
        if let Some(status) = rebase_status(&op) {
            self.statuses.stop(status);
        }
        if let Err(RebaseFailure::WouldLose(accepted)) = result {
            self.confirm_losing(Confirmed::LosingRebase {
                op,
                accepted,
                head: self.head_commit().map(str::to_owned),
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
        if let RebaseOp::Start {
            edit: TodoEdit::Change(changes),
            ..
        } = &op
            && changes.iter().any(|change| {
                matches!(
                    change.command,
                    TodoCommand::Drop | TodoCommand::Squash | TodoCommand::Fixup
                )
            })
        {
            self.commits.list.collapse_to_top();
        }
        if let RebaseOp::Onto(_) = &op
            && matches!(result, Ok(()) | Err(RebaseFailure::Conflicts { .. }))
        {
            self.marked_base = None;
        }
        let (len, height) = (self.commits.items.len(), self.panel_height(Panel::Commits));
        match result {
            Ok(()) => {
                if let RebaseOp::RewordInEditor { base, hash } = op {
                    return vec![Effect::Core(Command::Commit(CommitOp::RewordInEditor {
                        base,
                        hash,
                    }))];
                }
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
                    self.commits.list.shift(by, len, height);
                }
                if let RebaseOp::DeleteUpdateRefs { references, .. } = &op {
                    self.commits.list.shrink_range(references.len());
                }
                // The lines taken out of the commit are gone from its diff.
                if self.main_focused
                    && matches!(
                        &op,
                        RebaseOp::Patch {
                            op: PatchOp::Remove(_),
                            ..
                        }
                    )
                {
                    self.carry_on_from(None);
                }
                // As lazygit, pasted commits are no longer marked once the paste lands;
                // one that stopped for conflicts leaves them, to paste again if aborted.
                if matches!(op, RebaseOp::CherryPick { .. }) {
                    self.copied.pasted = true;
                }
                // As lazygit's `CheckMergeOrRebaseAndSelectHeadCommit`.
                if matches!(op, RebaseOp::Merge { .. } | RebaseOp::SquashMerge { .. }) {
                    self.commits.list.range = None;
                    self.commits.list.select(0, len, height);
                }
            }
            Err(RebaseFailure::Conflicts { operation, .. }) => {
                let abort = operation.map(|operation| {
                    (
                        format!("Abort {}", operation_words(operation).name),
                        Some('a'),
                        Chosen::Step(operation, OperationStep::Abort),
                    )
                });
                let view = ("View conflicts".to_owned(), None, Chosen::ViewConflicts);
                // The one for an earlier stop is out of date.
                self.close_if(is_conflicts_menu);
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
        view::inner(self.areas().main).height.into()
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
        let (direction, sizes) = if self.side_by_side() {
            (Direction::Horizontal, [Size::Weight(1); 2])
        } else {
            let gui = &self.config.gui;
            let weight = |pane: PaneId| {
                if gui.expand_focused_main_pane && self.main_focused && self.focused_pane == pane {
                    gui.expanded_main_pane_weight.max(1)
                } else {
                    1
                }
            };
            let main = Size::Weight(weight(PaneId::Main));
            let secondary = Size::Weight(weight(PaneId::Secondary));
            let [_, share] = view::split(section, Direction::Vertical, [main, secondary]);
            // Until a rendering is shown, or while it has rows left to read, how tall it is
            // isn't known, and the pane takes its share.
            let fitted = self
                .secondary
                .shown
                .as_ref()
                .filter(|shown| shown.done)
                .and_then(|shown| u16::try_from(shown.height().max(1) + 2).ok())
                .filter(|&fitted| fitted < share.height);
            (
                Direction::Vertical,
                [main, fitted.map_or(secondary, Size::Fixed)],
            )
        };
        let [main, secondary] = view::split(section, direction, sizes);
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
            .map(|shown| &shown.request.source)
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
        let rows = &shown.shown.as_ref()?.rows;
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
            .map_or(1, |area| usize::from(view::inner(area).height).max(1))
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
        let keys = &self.config.keybinding;
        let universal = &keys.universal;
        // As in lazygit, the files' diff commits as the files panel does.
        let commit_keys = self
            .commit_keys()
            .into_iter()
            .filter(|_| self.diffs_files())
            .map(|(binding, action, _)| (binding, action));
        let merge_keys = [
            (&universal.select, MergeKey::PickHunk),
            (&keys.main.pick_both_hunks, MergeKey::PickBoth),
            (&universal.prev_item, MergeKey::PrevHunk),
            (&universal.next_item, MergeKey::NextHunk),
            (&keys.main.prev_hunk, MergeKey::PrevConflict),
            (&keys.main.next_hunk, MergeKey::NextConflict),
            (&universal.undo, MergeKey::Undo),
            (&universal.edit, MergeKey::Edit),
            (&universal.open_file, MergeKey::OpenFile),
            (&keys.files.open_merge_options, MergeKey::Options),
        ]
        .into_iter()
        .filter(|_| self.shown_merge().is_some())
        .map(|(binding, key)| (binding, Action::Merge(key)));
        let review_tabs = [
            (&universal.next_tab, Action::NextTab),
            (&universal.prev_tab, Action::PrevTab),
        ];
        let focused: Bindings = if self.command_log.focused {
            [
                (&universal.prev_item, LogMove::Up),
                (&universal.next_item, LogMove::Down),
                (&universal.prev_page, LogMove::PageUp),
                (&universal.next_page, LogMove::PageDown),
                (&universal.goto_top, LogMove::Top),
                (&universal.goto_bottom, LogMove::Bottom),
            ]
            .map(|(binding, to)| (binding, Action::ScrollCommandLog(to)))
            .into_iter()
            .chain([(&universal.return_, Action::LeaveCommandLog)])
            .collect()
        } else if self.main_focused && self.review_page().is_some() {
            let comment_keys = [
                (&universal.go_into, Action::GoToComment),
                (&keys.main.comment, Action::Comment),
                (&universal.remove, Action::DeleteComment),
            ];
            comment_keys
                .into_iter()
                .filter(|_| self.reviews.tab == reviews::Tab::Comments)
                .chain(review_tabs)
                .chain([
                    (&keys.branches.submit_review, Action::SubmitReview),
                    (
                        &keys.branches.open_pull_request_in_browser,
                        Action::OpenPullRequest,
                    ),
                ])
                .collect()
        } else if self.main_focused {
            merge_keys
                .chain([
                    (&universal.toggle_panel, Action::TogglePanel),
                    (&universal.edit, Action::EditLine),
                    (&universal.select, Action::Stage),
                    (&keys.main.stage_entity, Action::StageEntity),
                    (&keys.main.stage_change_unit, Action::StageChangeUnit),
                    (&keys.main.show_consumers, Action::ShowConsumers),
                    (&keys.main.comment, Action::Comment),
                    (&keys.main.prev_hunk, Action::Select(Move::PrevHunk)),
                    (&keys.main.next_hunk, Action::Select(Move::NextHunk)),
                    (&keys.main.prev_file, Action::Select(Move::PrevFile)),
                    (&keys.main.next_file, Action::Select(Move::NextFile)),
                    (
                        &keys.main.toggle_select_hunk,
                        Action::Select(Move::ToggleHunk),
                    ),
                    (
                        &universal.toggle_range_select,
                        Action::Select(Move::ToggleRange),
                    ),
                    (&universal.range_select_up, Action::Select(Move::ExtendUp)),
                    (
                        &universal.range_select_down,
                        Action::Select(Move::ExtendDown),
                    ),
                ])
                .chain(
                    (self.diffs_files()
                        || self.shows_commit_diff()
                        || self.patch_source(PaneId::Main).is_some())
                    .then_some((&universal.remove, Action::DiscardLines)),
                )
                .chain(commit_keys)
                .chain(
                    self.is_reviewing()
                        .then_some([
                            (&universal.go_into, Action::ReadComments),
                            (&universal.remove, Action::DeleteComment),
                            (&keys.branches.submit_review, Action::SubmitReview),
                        ])
                        .into_iter()
                        .flatten()
                        .chain(self.review_tab().map(|_| review_tabs).into_iter().flatten()),
                )
                .chain(self.shows_commit_diff().then_some((
                    &keys.commits.open_pull_request_in_browser,
                    Action::OpenPullRequestAtLine,
                )))
                .collect()
        } else {
            self.view_keys(self.view(self.focused))
                .into_iter()
                .map(|(binding, action, _)| (binding, action))
                .collect()
        };
        let universal = &keys.universal;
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
            (&universal.next_screen_mode, Action::NextScreenMode),
            (&universal.prev_screen_mode, Action::PrevScreenMode),
        ];
        let jumps = universal_jumps(&keys.universal.jump_to_block);
        (focused, universal.into_iter().chain(jumps).collect())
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

    /// The options bar's names for the keys of the focused side panel, with their bindings.
    pub fn view_hints(&self) -> Vec<(&'static str, &Keybinding)> {
        if self.command_log.focused {
            return Vec::new();
        }
        let selects_nothing = self.list_len(self.focused) == 0;
        self.view_keys(self.view(self.focused))
            .into_iter()
            .filter_map(|(binding, action, hint)| Some((hint?, binding, action)))
            .filter(|(_, _, action)| !(selects_nothing && action.needs_selection()))
            .filter(|(_, _, action)| self.refusal(*action).is_none())
            .map(|(hint, binding, _)| (hint, binding))
            .chain(
                self.escape_hint()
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
            View::RemoteBranches | View::BranchCommits | View::CommitFiles | View::ReviewFiles => {
                Some("Exit subview")
            }
            _ => match self.mode() {
                Some(Mode::MarkedBase) => Some("Cancel marked base commit"),
                Some(Mode::Copied) => Some("Reset copied commits"),
                None => (!self.parent_repos.is_empty()).then_some("Back to parent repo"),
            },
        }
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
                    &keys.branches.submit_review,
                    Action::SubmitReview,
                    Some("Submit review"),
                ),
                (
                    &keys.branches.open_pull_request_in_browser,
                    Action::OpenPullRequest,
                    Some("Open in browser"),
                ),
                (&universal.return_, Action::CloseFiles, None),
                (&keys.files.toggle_tree_view, Action::ToggleTreeView, None),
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
                (&universal.open_file, Action::OpenFile, None),
                (&universal.return_, Action::CloseFiles, None),
                (&keys.files.toggle_tree_view, Action::ToggleTreeView, None),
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
        let rebasing_below_head =
            self.operation.is_some() && !self.is_head(self.commits.list.selected);
        match action {
            Action::SquashDown
            | Action::Fixup
            | Action::EditCommit
            | Action::DropCommit
            | Action::PickCommit => self.rebase_refusal(rebase_command(action)),
            Action::Reword | Action::RewordInEditor => {
                if self.commits.selected()?.is_todo() {
                    return Some(
                        "Rewording commits while interactively rebasing is not currently supported",
                    );
                }
                rebasing_below_head.then_some(ALREADY_REBASING)
            }
            Action::AmendTo => rebasing_below_head.then_some(ALREADY_REBASING),
            // As lazygit's `notPulling`, only in the local branches.
            Action::CheckoutBranch if self.view(Panel::Branches) == View::LocalBranches => {
                let head = &self.checked_out_branch()?.name;
                matches!(self.branch_operation(head), Some(PULLING | FAST_FORWARDING)).then_some(
                    "You cannot checkout another branch while pulling the current branch",
                )
            }
            Action::CopyCommits if self.view(self.focused) == View::Commits => {
                let range = self.commits.list.selected_range();
                (self.commits.items.get(range)?)
                    .iter()
                    .any(|commit| commit.hash.is_empty())
                    .then_some("Cannot cherry-pick this kind of todo item")
            }
            Action::MarkRebaseBase => (self.commits.selected()?.is_todo())
                .then_some("Cannot rebase from a todo: select a commit below them"),
            Action::ResetToSelected if self.view(self.focused) == View::Commits => self
                .selected_commit()
                .is_none()
                .then_some("Cannot reset to this kind of todo item"),
            Action::ResetToUpstream => {
                let branch = self.checked_out_branch();
                let upstream = branch.and_then(|branch| branch.upstream.as_ref());
                upstream
                    .is_none_or(|upstream| !upstream.is_stored())
                    .then_some(
                        "The checked-out branch has no upstream (or the upstream is not stored \
                         locally)",
                    )
            }
            Action::DeleteBranch | Action::FastForward
                if self.view(self.focused) == View::LocalBranches =>
            {
                let branches = self.branches.selected_items();
                (!branches.iter().all(|branch| branch.is_real()))
                    .then_some("Selected item is not a branch")
            }
            Action::ResetToSelected | Action::RenameBranch | Action::UpstreamOptions
                if self.view(self.focused) == View::LocalBranches =>
            {
                (!self.branches.selected()?.is_real()).then_some("Selected item is not a branch")
            }
            Action::SetAsUpstream => match self.checked_out_branch() {
                None => Some(NO_BRANCH_CHECKED_OUT),
                Some(branch) => (!branch.is_real()).then_some(NO_COMMITS_YET),
            },
            Action::DiscardChanges => {
                let nodes = self.selected_nodes();
                let mut files: Vec<&File> = nodes.iter().flat_map(|node| node.files()).collect();
                files.dedup_by_key(|file| &file.path);
                // Drawing asks each time, for as many files as there may be.
                let submodules = self.submodules.items.iter();
                let submodules = submodules
                    .filter_map(|submodule| self.in_open_worktree(&submodule.path))
                    .collect();
                let worktrees = self.worktrees.items.iter();
                let worktrees = worktrees
                    .filter_map(|worktree| self.in_open_worktree(&worktree.path))
                    .collect();
                let any_at = |paths: &HashSet<&[u8]>| {
                    files
                        .iter()
                        .any(|file| paths.contains(file.path.as_slice()))
                };
                if files.len() <= 1 {
                    None
                } else if any_at(&submodules) {
                    Some("Multiselection not supported for submodules")
                } else if any_at(&worktrees) {
                    Some("Multiselection not supported for worktrees")
                } else {
                    None
                }
            }
            Action::DiscardCommitFiles => {
                let commit_files = self.commit_files.as_ref()?;
                self.discard_from_commit_refusal(&commit_files.hash, commit_files.can_rebase)
            }
            Action::DiscardLines if !self.diffs_files() => match self.patch_source(PaneId::Main) {
                Some(source) => self.discard_from_commit_refusal(&source.commit, source.can_rebase),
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
            Action::RebaseOntoBranch if self.operation.is_some() => Some(CANNOT_REBASE_NOW),
            Action::RebaseOntoBranch if self.view(self.focused) == View::LocalBranches => {
                (self.branches.selected()?.revision().is_none())
                    .then_some("Selected item is not a branch")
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
                (self.branches.selected()?.head).then_some("You cannot merge a branch into itself")
            }
            _ => None,
        }
    }

    /// Why the selected commits can't be given `command`, as lazygit's `midRebaseCommandEnabled`,
    /// `canSquashOrFixup` and `canDropCommits`.
    fn rebase_refusal(&self, command: TodoCommand) -> Option<&'static str> {
        let range = self.commits.list.selected_range();
        let end = *range.end();
        let commits = self.commits.items.get(range)?;
        if self.operation.is_some() {
            return self.todos_refused().or_else(|| {
                commits
                    .iter()
                    .filter(|commit| command != TodoCommand::Drop || !commit.is_update_ref())
                    .find_map(|commit| self.todo_refused(commit, false))
            });
        }
        let has_merge = commits.iter().any(GitCommit::is_merge);
        match command {
            TodoCommand::Squash | TodoCommand::Fixup if end + 1 >= self.commits.items.len() => {
                Some("There's no commit below to squash into")
            }
            TodoCommand::Squash | TodoCommand::Fixup if has_merge => {
                Some("Cannot squash or fixup a merge commit")
            }
            TodoCommand::Drop if commits.len() > 1 && has_merge => {
                Some("Dropping a merge commit requires a single selected item")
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
            Action::Quit => self.quit = true,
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
                self.reviews.open_files(tree_options(&self.config));
                return self.show_selected_diff();
            }
            Action::ToggleViewed => return self.toggle_viewed(),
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
                if let Some(parent) = self.parent_repos.pop() {
                    return vec![Effect::OpenRepo {
                        path: parent,
                        return_here: false,
                        open_on: None,
                    }];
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
                    return vec![Effect::Core(Command::Discard {
                        op: DiscardOp::Checkout {
                            hash: commit_files.hash.clone(),
                            path: row.node.path().to_owned(),
                        },
                        accepted: Vec::new(),
                    })];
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
            Action::ToggleTreeView => return self.change_tree(FileTree::toggle_show_tree),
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
                    Confirmed::Commit(Commit::Amend),
                );
            }
            Action::OpenCommitFiles => {
                let panel = self.focused;
                if let Some(hash) = self.selected_hash(self.view(panel)) {
                    let hash = hash.to_owned();
                    return vec![Effect::LoadCommitFiles {
                        panel,
                        hash,
                        reload: false,
                    }];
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
                    return vec![Effect::OpenRepo {
                        path: worktree.path.clone(),
                        return_here: false,
                        open_on: Some(OpenOn::Worktrees),
                    }];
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
                    return vec![Effect::OpenRepo {
                        path: submodule.path.clone(),
                        return_here: true,
                        open_on: None,
                    }];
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
                if let Some(commit) = self.commits.selected() {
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
                    Confirmed::Commit(amend),
                );
            }
            Action::QuickStartRebase => return self.quick_start_rebase(),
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
                let page = isize::try_from(height).unwrap_or(isize::MAX);
                let by = match to {
                    LogMove::Up => -1,
                    LogMove::Down => 1,
                    LogMove::PageUp => -page,
                    LogMove::PageDown => page,
                    LogMove::Top => isize::MIN,
                    LogMove::Bottom => isize::MAX,
                };
                self.command_log.scroll(by, height);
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
                    self.open_menu(operation_words(operation).options, items);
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
                        self.suggested_remote().to_owned(),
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
            Action::Stash(kind) if !self.has_changes_to_stash(kind) => {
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
            Action::FastForward => return self.fast_forward(),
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
                        Confirmed::Branch(BranchOp::SetUpstream { branch, upstream }),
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
            Action::Pull => match self.synced_branch() {
                // git merges or rebases only into the checked-out branch.
                Some(branch) if !branch.head => return self.fast_forward(),
                Some(branch) if branch.upstream.is_none() => {
                    let name = branch.name.clone();
                    self.ask_for_upstream(&name, Prompted::PullUpstream);
                }
                Some(_) => {
                    return self.sync(SyncOp::Pull {
                        upstream: None,
                        reconcile: None,
                    });
                }
                None => return self.refuse(NO_BRANCH_CHECKED_OUT),
            },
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
                .map(|file| PatchFile {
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
                .map(|branch| self.checkout_remote(branch)),
            _ => {
                let Some(branch) = self.branches.selected().filter(|branch| !branch.head) else {
                    return vec![];
                };
                // git refuses to check out a branch another worktree has checked out.
                if let Some(worktree) = branch.other_worktree(&self.worktrees.items) {
                    let path = worktree.path.clone();
                    if self.config.gui.skip_switch_worktree_on_checkout_warning {
                        return vec![Effect::OpenRepo {
                            path,
                            return_here: false,
                            open_on: Some(OpenOn::LocalBranches),
                        }];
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
        self.pull_requests.want();
        let mut effects = vec![Effect::Core(Command::Refresh)];
        if self.view(Panel::Branches).is_of_reviews() {
            self.reviews.want_viewed();
            effects.extend(self.load_reviews());
        }
        effects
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
            let remotes = self.remotes.items.iter();
            effects.push(Effect::Core(Command::LoadReviews(self.forges.remotes(
                remotes.map(|remote| (remote.name.as_str(), remote.url.as_str())),
                &self.config.services,
            ))));
        }
        effects.extend(self.load_review_threads());
        effects.extend(self.load_review_files());
        effects
    }

    /// Loads what the open files of a pull request lack: the files, or which are viewed.
    fn load_review_files(&mut self) -> Vec<Effect> {
        let files = self.reviews.start_listing_files();
        let files = files.map(|(commits, merge_base)| Command::LoadReviewFiles {
            commits,
            merge_base,
        });
        let viewed = self.reviews.start_loading_viewed();
        let viewed = viewed.map(|it| Command::LoadViewedFiles(Box::new(it)));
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
            self.show_selected_diff()
        } else {
            vec![]
        }
    }

    /// Marks the selected files of the pull request as viewed, or as not. That shows at once, and
    /// is taken back if it can't be sent.
    fn toggle_viewed(&mut self) -> Vec<Effect> {
        let (Some(selected), Some(files)) = (
            self.reviews.list.selected().cloned(),
            self.reviews.files_mut(),
        ) else {
            return vec![];
        };
        match files.toggle_viewed() {
            Ok(marked) => vec![Effect::Core(Command::MarkViewed {
                pull_request: Box::new(Reviewable {
                    head: marked.head,
                    ..selected
                }),
                paths: marked.paths,
                viewed: marked.viewed,
            })],
            Err(refused) => self.refuse(refused),
        }
    }

    fn select_next_unviewed(&mut self) -> Vec<Effect> {
        let height = self.panel_height(self.focused);
        let Some(files) = self.reviews.files_mut() else {
            return vec![];
        };
        match files.select_next_unviewed(height) {
            Ok(()) => self.show_selected_diff(),
            Err(refused) => self.refuse(refused),
        }
    }

    fn load_review_threads(&mut self) -> Vec<Effect> {
        let pull_request = self.reviews.start_loading_threads().map(Box::new);
        pull_request
            .map(|value| Effect::Core(Command::LoadReviewThreads(value)))
            .into_iter()
            .collect()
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
        let Some(pull_request) = self.under_review(&shown.request.source) else {
            return vec![];
        };
        if self.main.selects_unread() {
            return self.refuse(STILL_READING);
        }
        let lines = shown.diff_lines();
        let selected: Vec<_> = shown
            .selected_rows(selection)
            .filter_map(|row| lines.get(row))
            .flatten()
            .collect();
        let place = match reviews::place_of(&selected, selection.selects_blocks()) {
            Ok(place) => place,
            Err(refused) => return self.refuse(refused),
        };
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
        let unsent = self.unsent.take_if(|unsent| {
            // Several threads may be on the same lines.
            (unsent.title == title && unsent.then.thread() == then.thread())
                || (unsent.then.is_for_agent() && then.is_for_agent())
        });
        self.popup = Some(Popup::TextBox(TextBox {
            title,
            input: unsent.map_or_else(|| TextInput::new("", true), |unsent| unsent.input),
            then,
            failed: None,
        }));
    }

    /// The pull request whose diff `source` is, if it is the one selected to review. New commits
    /// leave the last diff shown until theirs is drawn.
    fn under_review(&self, source: &Source) -> Option<&Reviewable> {
        let Source::CommitRange { last, .. } = source else {
            return None;
        };
        let selected = self.reviews.list.selected()?;
        (self.is_reviewing() && selected.head == *last).then_some(selected)
    }

    /// The mark of the comments on each of `rows` of `pane`'s rendering, or `None` unless it is
    /// the diff of a pull request.
    pub fn thread_marks(
        &self,
        pane: PaneId,
        rows: std::ops::Range<usize>,
    ) -> Option<Vec<Option<reviews::Mark>>> {
        let shown = self.pane(pane).shown.as_ref()?;
        let pull_request = self.under_review(&shown.request.source)?;
        let threads = self.reviews.threads_of(pull_request);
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
            .and_then(|shown| self.under_review(&shown.request.source))
            .map_or(&[], |pull_request| self.reviews.threads_of(pull_request))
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
        self.reviews.offset = selection::scroll_into_view(self.reviews.offset, page, rows);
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
        let shown = shown.filter(|shown| self.under_review(&shown.request.source).is_some());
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
                pull_request,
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
        };
        // The newest status shows, so the toast comes after the one for loading.
        let mut effects = self.load_reviews();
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
                        Chosen::Commit(Commit::Fixup(hash.clone())),
                    ),
                    (
                        "amend! commit with changes",
                        Some('a'),
                        Chosen::Commit(Commit::AmendOf(hash.clone())),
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
        if self.operation.is_some() {
            return self.refuse(ALREADY_REBASING);
        }
        let edit_key = self
            .config
            .keybinding
            .universal
            .edit
            .first()
            .map_or_else(String::new, ToString::to_string);
        match self.first_commit_off_branch() {
            Some(index) if index > 0 => {
                let base = Some(self.commits.items[index].hash.clone());
                self.start_rebase(RebaseOp::Start {
                    base,
                    edit: TodoEdit::Break(Vec::new()),
                })
            }
            _ => self.refuse(format!(
                "Cannot start interactive rebase: the HEAD commit is a merge commit or is \
                 present on the main branch, so there is no appropriate base commit to \
                 start the rebase from. You can start an interactive rebase from a \
                 specific commit by selecting the commit and pressing `{edit_key}`."
            )),
        }
    }

    fn confirm_undo(&mut self, redo: bool) -> Vec<Effect> {
        if self.operation.is_some() {
            let verb = if redo { "redo" } else { "undo" };
            return self.refuse(format!("Can't {verb} while rebasing"));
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
                Confirmed::Undo { step, redo },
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
        // As lazygit's `SanitizedBranchName`.
        let name = text.trim().replace(' ', "-");
        match then {
            Prompted::NewBranch { base } => vec![Effect::Core(Command::Branch(BranchOp::Create {
                name,
                base,
            }))],
            Prompted::CheckoutByName => {
                let name = text.trim();
                let op = match name.split_once('/') {
                    Some((remote, branch)) if self.remote(remote).is_some() => self
                        .checkout_remote(NewUpstream {
                            remote: remote.into(),
                            branch: branch.into(),
                        }),
                    _ => BranchOp::Checkout(name.into()),
                };
                self.checkout(op)
            }
            Prompted::Author { co_author, target } => {
                let author = text.trim().to_owned();
                let attribute = if co_author {
                    AuthorChange::AddCoAuthor(author)
                } else {
                    AuthorChange::Set(author)
                };
                self.start_rebase(RebaseOp::AmendAttribute { target, attribute })
            }
            Prompted::RenameBranch { from } => {
                vec![Effect::Core(Command::Branch(BranchOp::Rename {
                    from,
                    to: name,
                }))]
            }
            Prompted::PushUpstream { branch } => match parse_upstream(text) {
                Some(upstream) => self.sync(SyncOp::Push {
                    branch,
                    lease: None,
                    target: PushTarget::New(upstream),
                }),
                None => self.invalid_upstream(),
            },
            Prompted::SetUpstream { branch } => match parse_upstream(text) {
                Some(upstream) => vec![Effect::Core(Command::Branch(BranchOp::SetUpstream {
                    branch,
                    upstream,
                }))],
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
                let text = text.trim();
                let remote = self.remotes.items.iter().find_map(|remote| {
                    let branch = text.strip_prefix(&format!("{}/", remote.name))?;
                    remote
                        .branches
                        .iter()
                        .any(|known| known.name == branch)
                        .then(|| branch.to_owned())
                });
                let (prompt, base, branch, dir) = if self
                    .branches
                    .items
                    .iter()
                    .any(|branch| branch.is_real() && branch.name == text)
                {
                    (
                        format!("Worktree for branch '{text}':"),
                        text.to_owned(),
                        None,
                        text.to_owned(),
                    )
                } else if let Some(branch) = remote {
                    (
                        format!("New branch '{branch}' tracking '{text}':"),
                        format!("refs/remotes/{text}"),
                        Some(branch.clone()),
                        branch,
                    )
                } else {
                    let checked_out = self.checked_out_branch();
                    let Some(base) =
                        checked_out.map_or_else(|| Some("HEAD".to_owned()), Branch::revision)
                    else {
                        return self.refuse(NO_COMMITS_YET);
                    };
                    let name = text.replace(' ', "-");
                    (
                        format!("New branch '{name}' from '{}':", short_ref_name(&base)),
                        base,
                        Some(name.clone()),
                        name,
                    )
                };
                // Beside the worktree poorgit has open, as lazygit suggests it first.
                let path = self
                    .current_worktree()
                    .and_then(|worktree| worktree.path.parent())
                    .map_or_else(
                        || dir.clone(),
                        |parent| parent.join(&dir).display().to_string(),
                    );
                self.ask(prompt, &path, Prompted::NewWorktreePath { base, branch });
                vec![]
            }
            Prompted::NewWorktreePath { base, branch } => {
                vec![Effect::Core(Command::AddWorktree {
                    path: text.trim().to_owned(),
                    base,
                    branch,
                })]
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
            Prompted::NewRemoteUrl { name } => vec![Effect::Core(Command::Remote(RemoteOp::Add {
                name,
                url: text.trim().to_owned(),
            }))],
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
                vec![Effect::Core(Command::Remote(RemoteOp::Edit {
                    name,
                    new_name,
                    url: text.trim().to_owned(),
                }))]
            }
            Prompted::RenameStash { hash } => self.change_stash(StashOp::Rename {
                hash,
                message: text.to_owned(),
            }),
            Prompted::PullUpstream => match parse_upstream(text) {
                Some(upstream) => self.sync(SyncOp::Pull {
                    upstream: Some(upstream),
                    reconcile: None,
                }),
                None => self.invalid_upstream(),
            },
        }
    }

    /// Offers the ways to pull that git has no default for. The upstream is set by now.
    fn offer_to_reconcile(&mut self) {
        let Some(branch) = self.checked_out_branch() else {
            return;
        };
        let name = branch.name.clone();
        let pull = |reconcile| {
            Chosen::Sync(SyncOp::Pull {
                upstream: None,
                reconcile: Some(reconcile),
            })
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

    /// The name on its remote of local branch `branch`'s upstream, which a pull request is made
    /// from or into.
    fn remote_upstream(&self, branch: &str) -> Result<&str, String> {
        self.branches
            .items
            .iter()
            .find(|candidate| candidate.name == branch)
            .and_then(|branch| branch.upstream.as_ref())
            .filter(|upstream| !upstream.is_local())
            .map(|upstream| upstream.branch.as_str())
            .ok_or_else(|| "Cannot open a pull request for a branch with no upstream".into())
    }

    /// A failure to fetch, cache or match the pull requests, which goes to the command log as
    /// lazygit logs it, so that one in the background doesn't interrupt.
    fn pull_requests_failed(&mut self, error: &str) {
        self.command_log.log(Logged::Command(format!(
            "Error fetching pull requests from GitHub: {error}"
        )));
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
            && self.main.shown.as_ref().is_some_and(|shown| {
                matches!(
                    shown.request.source,
                    Source::Commit(_) | Source::CommitRange { .. } | Source::CommitFile { .. }
                )
            })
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
            let ranged = commit_range(&branch_commits.commits).is_some()
                && !branch_commits.selects_both_sides();
            let listed = branch_commits.of.reference.strip_prefix("refs/heads/")?;
            (&branch_commits.commits, ranged, listed)
        } else {
            let listed = self.checked_out_branch()?.name.as_str();
            (&self.commits, commit_range(&self.commits).is_some(), listed)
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

    /// lazygit's `GetPullRequestURL`: the page on `origin`'s hosting service that creates local
    /// branch `from`'s pull request into `into`.
    fn pull_request_url(&self, from: &str, into: &PullRequestInto) -> Result<String, String> {
        let from = self.remote_upstream(from)?;
        let to = match into {
            PullRequestInto::DefaultBranch => None,
            PullRequestInto::UpstreamOf(branch) => Some(self.remote_upstream(branch)?),
            PullRequestInto::Branch(branch) => Some(branch.as_str()),
        };
        let origin = self
            .remote("origin")
            .ok_or("A remote named 'origin' does not exist")?;
        let repo = poorgit_hosting::HostedRepo::of_remote(&origin.url, &self.config.services)
            .map_err(|error| format!("{error:#}"))?;
        Ok(repo.pull_request_url(from, to))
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
        if let Err(error) = self.remote_upstream(&from) {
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
        let upstream = self.remote_upstream(&from).map(str::to_owned);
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

    /// The branch that pushing and pulling act on: the selected one in the local branches,
    /// unlike lazygit, which acts on the checked-out one everywhere.
    fn synced_branch(&self) -> Option<&Branch> {
        if self.view(self.focused) == View::LocalBranches {
            self.branches.selected().filter(|branch| !branch.detached)
        } else {
            self.checked_out_branch()
        }
    }

    fn current_worktree(&self) -> Option<&Worktree> {
        self.worktrees
            .items
            .iter()
            .find(|worktree| worktree.current)
    }

    fn remote(&self, name: &str) -> Option<&Remote> {
        self.remotes.items.iter().find(|remote| remote.name == name)
    }

    /// Asks for an upstream for `then`, offering `branch` of the remote lazygit suggests.
    fn ask_for_upstream(&mut self, branch: &str, then: Prompted) {
        let suggested = format!("{} {branch}", self.suggested_remote());
        self.ask("Enter upstream as '<remote> <branchname>'", suggested, then);
    }

    /// `origin`, or the first remote there is.
    fn suggested_remote(&self) -> &str {
        self.remote("origin")
            .or_else(|| self.remotes.items.first())
            .map_or("origin", |remote| &remote.name)
    }

    /// Pushes the `synced_branch` as lazygit pushes the checked-out one: asking before forcing
    /// it over an upstream that has moved on, and for an upstream if it has none and
    /// `push.default` isn't `current`.
    fn push(&mut self) -> Vec<Effect> {
        let Some(branch) = self.synced_branch() else {
            return self.refuse(NO_BRANCH_CHECKED_OUT);
        };
        if !branch.is_real() {
            return self.refuse("There is nothing to push yet");
        }
        let name = branch.name.clone();
        // `git push` would push to a local upstream, or refuse to, and a pull request's ref takes
        // none.
        let upstream = branch.upstream.as_ref().filter(|upstream| {
            !upstream.is_local()
                && (upstream.status != UpstreamStatus::NotStored
                    || upstream.reference.starts_with("refs/heads/"))
        });
        match upstream.map(|upstream| upstream.status) {
            Some(UpstreamStatus::Tracking { behind, .. }) if behind > 0 => {
                self.popup = Some(self.force_push_popup(
                    "Your branch has diverged from the remote branch.",
                    name,
                    Lease::Fetched,
                    PushTarget::Upstream,
                ));
                vec![]
            }
            Some(_) => self.sync(SyncOp::Push {
                branch: name,
                lease: None,
                target: PushTarget::Upstream,
            }),
            // With a local upstream, git would push to this repository and make the branch its
            // own upstream.
            None if self.pushes_to_current && branch.upstream.is_none() => {
                self.sync(SyncOp::Push {
                    branch: name,
                    lease: None,
                    target: PushTarget::Current,
                })
            }
            None => {
                self.ask_for_upstream(&name.clone(), Prompted::PushUpstream { branch: name });
                vec![]
            }
        }
    }

    /// Asks whether to force push `branch`, as it has `diverged`.
    fn force_push_popup(
        &self,
        diverged: &str,
        branch: String,
        lease: Lease,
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
            then: Confirmed::Sync(SyncOp::Push {
                branch,
                lease: Some(lease),
                target,
            }),
        }
    }

    /// Acts on the selected commits as lazygit's commits panel does: while rebasing, by giving
    /// their todos the action's command, and otherwise by starting an interactive rebase that
    /// does.
    fn rebase_commit(&mut self, action: Action) -> Vec<Effect> {
        let range = self.commits.list.selected_range();
        let end = *range.end();
        let Some(commits) = self.commits.items.get(range).map(<[GitCommit]>::to_vec) else {
            return vec![];
        };
        let command = rebase_command(action);
        // A merge can't be given a command: it is left out.
        let changes_of = |commits: &[&GitCommit], command, flag: &str| -> Vec<TodoChange> {
            commits
                .iter()
                .filter(|commit| !commit.is_merge())
                .map(|commit| TodoChange {
                    hash: commit.hash.clone(),
                    command,
                    flag: flag.to_owned(),
                })
                .collect()
        };
        let all: Vec<&GitCommit> = commits.iter().collect();
        let change = |flag: &str| changes_of(&all, command, flag);
        if self.operation.is_some() {
            // As lazygit, update-refs are dropped through git, which then forgets the branches.
            let (update_refs, todos): (Vec<&GitCommit>, Vec<&GitCommit>) = commits
                .iter()
                .partition(|commit| command == TodoCommand::Drop && commit.is_update_ref());
            let changes = changes_of(&todos, command, "");
            if update_refs.is_empty() {
                return self.start_rebase(RebaseOp::ChangeTodos(changes));
            }
            self.confirm(
                "Drop commit",
                "Are you sure you want to delete the selected update-ref todo(s)? This \
                 is irreversible except by aborting the rebase.",
                Confirmed::Rebase(RebaseOp::DeleteUpdateRefs {
                    references: update_refs
                        .iter()
                        .map(|commit| commit.subject.clone())
                        .collect(),
                    changes,
                }),
            );
            return vec![];
        }
        let squashes = matches!(command, TodoCommand::Squash | TodoCommand::Fixup);
        // A squash melds into the commit below, which has to be rebased too.
        let base = match self.rebase_base(end + 1 + usize::from(squashes)) {
            Ok(base) => base,
            Err(refused) => return self.refuse(refused),
        };
        let (title, prompt, edit) = match (command, &commits[..]) {
            (TodoCommand::Squash, _) => (
                "Squash",
                "Are you sure you want to squash the selected commit(s) into the commit below?",
                TodoEdit::Change(change("")),
            ),
            (TodoCommand::Fixup, _) => {
                let fixup = |flag| RebaseOp::Start {
                    base: base.clone(),
                    edit: TodoEdit::Change(change(flag)),
                };
                self.open_menu(
                    "Fixup",
                    vec![
                        ("Fixup", Some('f'), Chosen::Rebase(fixup(""))),
                        (
                            "Fixup and use this commit's message",
                            Some('c'),
                            Chosen::Rebase(fixup("-C")),
                        ),
                    ],
                );
                return vec![];
            }
            (TodoCommand::Drop, [merge]) if merge.is_merge() => (
                "Drop commit",
                "Are you sure you want to drop the selected merge commit? Note that it will also \
                 drop all the commits that were merged in by it.",
                TodoEdit::DropMerge(merge.hash.clone()),
            ),
            (TodoCommand::Drop, _) => (
                "Drop commit",
                "Are you sure you want to drop the selected commit(s)?",
                TodoEdit::Change(change("")),
            ),
            // A merge can't be given `edit`: the rebase stops at it from the start instead.
            (_, [.., merge]) if merge.is_merge() => {
                let base = Some(merge.hash.clone());
                return self.start_rebase(RebaseOp::Start {
                    base,
                    edit: TodoEdit::Break(change("")),
                });
            }
            _ => {
                let edit = TodoEdit::Change(change(""));
                return self.start_rebase(RebaseOp::Start { base, edit });
            }
        };
        self.confirm(
            title,
            prompt,
            Confirmed::Rebase(RebaseOp::Start { base, edit }),
        );
        vec![]
    }

    /// Why the todos can't be changed at all while `self.operation` is under way, as lazygit's
    /// `todosNotEditableReason`: git can't change a cherry-pick's, revert's or `git am`'s.
    fn todos_refused(&self) -> Option<&'static str> {
        match self.operation? {
            Operation::CherryPick | Operation::Revert => {
                Some("This action is not allowed while cherry-picking or reverting")
            }
            Operation::ApplyPatches => Some("This action is not allowed while applying patches"),
            Operation::Rebase | Operation::Merge | Operation::SquashMerge => None,
        }
    }

    /// Why `commit`'s todo can't be changed, or with `moving`, moved, mid-rebase, as lazygit's
    /// `midRebaseCommandEnabled` and `midRebaseMoveCommandEnabled`.
    fn todo_refused(&self, commit: &GitCommit, moving: bool) -> Option<&'static str> {
        self.todos_refused().or(match &commit.action {
            Some(_) if commit.status == CommitStatus::Conflicted => Some(MUST_SELECT_TODOS),
            Some(todo)
                if todo.command.is_changeable()
                    || (moving && todo.command == TodoCommand::UpdateRef) =>
            {
                None
            }
            Some(_) => Some("Changing this kind of rebase todo entry is not allowed"),
            None => Some(MUST_SELECT_TODOS),
        })
    }

    /// The commit a rebase from `index` is onto, or `None` for one from the root, which is only
    /// below the last commit read if that is the first commit.
    fn rebase_base(&self, index: usize) -> Result<Option<String>, &'static str> {
        match self.commits.items.get(index) {
            Some(base) => Ok(Some(base.hash.clone())),
            None if self
                .commits
                .items
                .last()
                .is_some_and(|last| last.parents.is_empty()) =>
            {
                Ok(None)
            }
            None => Err("The commit below isn't loaded yet; scroll down to load the rest"),
        }
    }

    /// Asks for a yes before `then`, in place of any popup open.
    fn confirm(&mut self, title: impl Into<String>, prompt: impl Into<String>, then: Confirmed) {
        self.popup = Some(Popup::Confirm {
            title: title.into(),
            prompt: prompt.into(),
            then,
        });
    }

    /// Asks for a line of text, starting as `initial`, in place of any popup open.
    fn ask(&mut self, title: impl Into<String>, initial: impl Into<String>, then: Prompted) {
        self.popup = Some(Popup::Prompt {
            title: title.into(),
            input: TextInput::new(&initial.into(), false),
            then,
        });
    }

    /// Opens `popup`, once the one in use, if any, is closed.
    fn open(&mut self, popup: Popup) {
        if !self.in_use() {
            self.show(popup);
            self.popup_arrived = self.popup.is_some();
        } else if self.popup.as_ref() != Some(&popup) {
            self.wait(Waiting::Popup(Box::new(popup)));
        }
    }

    /// Whether a popup or the search prompt is open, which others wait for.
    fn in_use(&self) -> bool {
        self.popup.is_some() || self.prompt.is_some()
    }

    /// Shows `popup`, unless it is too late for it.
    fn show(&mut self, popup: Popup) {
        match self.too_late_for(&popup) {
            Some(why) => self.notice = Some(why.into()),
            None => self.popup = Some(popup),
        }
    }

    /// Opens `waiting` once the popup in use is closed, and once however often it was asked for.
    fn wait(&mut self, waiting: Waiting) {
        if !self.waiting.contains(&waiting) {
            self.waiting.push_back(waiting);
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
            self.wait(Waiting::Plan(plan));
        }
        false
    }

    /// Opens what waits for the popup in use to close, the first first.
    fn open_waiting(&mut self) -> Vec<Effect> {
        let mut effects = Vec::new();
        while !self.in_use()
            && let Some(waiting) = self.waiting.pop_front()
        {
            match waiting {
                Waiting::Popup(popup) => self.show(*popup),
                Waiting::Losing { then, head } if head == self.head => {
                    self.popup = Some(losing_popup(then));
                }
                Waiting::Losing { then, .. } => {
                    self.notice = Some(
                        "Nothing was discarded, as something else has been checked out since"
                            .into(),
                    );
                    if let Confirmed::LosingRebase { op, .. } = then {
                        self.reopen_message(op);
                    }
                }
                Waiting::Plan(effect) => effects.push(effect),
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
                    Confirmed::Sync(SyncOp::Push {
                        branch,
                        lease: Some(_),
                        ..
                    }),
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
            RebaseOp::RewordHead {
                hash,
                summary,
                description,
            }
            | RebaseOp::Reword {
                hash,
                summary,
                description,
                ..
            } => (Purpose::Reword { hash }, summary, description),
            RebaseOp::CreateAmend {
                hash,
                original_subject,
                summary,
                description,
                with_changes,
                ..
            } => {
                let purpose = Purpose::AmendCommit {
                    hash,
                    original_subject,
                    with_changes,
                };
                (purpose, summary, description)
            }
            RebaseOp::Patch { op, .. } => {
                let before = matches!(op, PatchOp::NewCommitBefore { .. });
                let (PatchOp::NewCommit {
                    summary,
                    description,
                    ..
                }
                | PatchOp::NewCommitBefore {
                    summary,
                    description,
                    ..
                }) = op
                else {
                    return;
                };
                (Purpose::PatchCommit { before }, summary, description)
            }
            _ => return,
        };
        self.open(Popup::CommitMessage(CommitMessage {
            initial: Default::default(),
            ..CommitMessage::new(&summary, &description, purpose)
        }));
    }

    /// Closes the popup in use, or any that waits for it to close, if it is `outdated`.
    fn close_if(&mut self, outdated: impl Fn(&Popup) -> bool) {
        self.popup.take_if(|popup| outdated(popup));
        self.waiting
            .retain(|waiting| !matches!(waiting, Waiting::Popup(popup) if outdated(popup)));
    }

    /// Whether the popup that just opened answers the last key pressed.
    fn is_expected(&self) -> bool {
        self.asked_for_popup
            && matches!(
                self.popup,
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
        self.open(Popup::Menu(Menu {
            title: title.into(),
            items: items
                .into_iter()
                .map(|(label, key, then)| MenuItem {
                    label: label.into(),
                    keys: key
                        .map(|char| Key::new(KeyCode::Char(char)))
                        .into_iter()
                        .collect(),
                    then,
                    section: None,
                })
                .collect::<Vec<_>>()
                .into(),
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
            Some(merge) if merge.path == path => merge.reload(content),
            _ => self.merge = Some(MergeView::new(path.clone(), content, marker_size)),
        }
        if self.merge.as_ref().is_some_and(MergeView::has_conflicts) {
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
        let path = merge.path.clone();
        let written = match key {
            MergeKey::PickHunk => merge.resolve(merge.pick()),
            MergeKey::PickBoth => merge.resolve(Pick::Both),
            MergeKey::Undo => merge.undo(),
            MergeKey::PrevHunk | MergeKey::NextHunk => {
                merge.step_hunk(key == MergeKey::NextHunk);
                merge.scroll_to_selection(page);
                return vec![];
            }
            MergeKey::PrevConflict | MergeKey::NextConflict => {
                merge.step_conflict(key == MergeKey::NextConflict);
                merge.scroll_to_selection(page);
                return vec![];
            }
            MergeKey::Edit => {
                let line = Some(merge.selected_line());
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
        let resolved = !merge.has_conflicts();
        let mut effects = vec![Effect::Core(Command::WriteFile { path, content })];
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
        let Some(file) = self
            .selected_conflict()
            .filter(|file| selects_one && !file.has_inline_merge_conflicts())
        else {
            return false;
        };
        let resolve = |resolution| Chosen::ResolveConflict {
            path: file.path.clone(),
            resolution,
        };
        let is_submodule = self.is_submodule(file);
        let both_have_it = matches!(&file.short_status, b"UU" | b"AA");
        let (keep, delete) = match (is_submodule, both_have_it) {
            (true, _) => ("Use the commit checked out", "Remove submodule"),
            (false, true) => ("Keep file as it is", "Delete file"),
            (false, false) => ("Keep file", "Delete file"),
        };
        let keep = (keep, Some('k'), resolve(Resolution::Keep));
        let delete = (delete, Some('d'), resolve(Resolution::Delete));
        let merge_tool = ("Open external merge tool", Some('m'), Chosen::MergeTool);
        let ours = ("Use current changes", Some('c'), resolve(Resolution::Ours));
        let theirs = (
            "Use incoming changes",
            Some('i'),
            resolve(Resolution::Theirs),
        );
        let items = match &file.short_status {
            b"UU" | b"AA" if is_submodule => vec![keep, merge_tool],
            b"UU" | b"AA" => vec![ours, theirs, keep, delete, merge_tool],
            b"DD" => vec![delete],
            b"DU" | b"UD" => vec![delete, keep],
            _ => vec![keep, delete],
        };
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
        self.close_if(|popup| match popup {
            Popup::Confirm {
                then:
                    Confirmed::ContinueAfterConflicts(operation)
                    | Confirmed::StageAndContinue { operation, .. },
                ..
            } => conflicts_again || snapshot.operation != Some(*operation),
            _ => false,
        });
        if had_conflicts && !conflicted {
            self.waiting.retain(
                |waiting| !matches!(waiting, Waiting::Popup(popup) if is_conflicts_menu(popup)),
            );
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
                        operation_words(operation).name
                    )
                },
                without_merge_prompt,
            ),
            then: Confirmed::ContinueAfterConflicts(operation),
        });
    }

    /// The one of `hash` and what it was amended to or from that is among the commits.
    fn amended_among_commits(&self, hash: &str) -> Option<String> {
        let versions: Vec<&str> = poorgit_git::amended_versions(&self.reflog.items, hash)
            .into_iter()
            .filter(|hash| self.position_of(hash).is_some())
            .collect();
        match versions[..] {
            [hash] => Some(hash.to_owned()),
            _ => None,
        }
    }

    /// Marks what the marked base was amended to, or finds whether it is still in the branch where
    /// it isn't among the commits, which may not all be loaded.
    fn follow_marked_base(&mut self) -> Option<Effect> {
        // Aborting a rebase brings back the commits it has rewritten.
        if self.operation.is_some() {
            return None;
        }
        let marked = self.marked_base.as_ref()?;
        if self.position_of(marked).is_some() {
            return None;
        }
        match self.amended_among_commits(marked) {
            Some(hash) => {
                self.marked_base = Some(hash);
                None
            }
            None => Some(Effect::Core(Command::CheckMarkedBase(marked.clone()))),
        }
    }

    /// Reads the files of what the commit whose files are shown was amended to, if it is no longer
    /// among the commits, or of what it was before, if that was undone. Only git's own record of it
    /// is followed, on the same branch: commits that look alike may be others, and discarding
    /// changes the one shown.
    fn follow_amended_commit(&mut self) -> Option<Effect> {
        let shown = self.commit_files.as_ref()?;
        let branch = self.branch_worked_on();
        let is_followed = shown.can_rebase && branch.is_some() && branch == shown.branch.as_deref();
        let becomes = self
            .amended_among_commits(&shown.hash)
            .filter(|hash| is_followed && *hash != shown.hash);
        let shown = self.commit_files.as_mut()?;
        shown.becomes.clone_from(&becomes);
        Some(Effect::LoadCommitFiles {
            panel: shown.panel,
            hash: becomes?,
            reload: true,
        })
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
            let is_same = |path: &str| {
                let path: &BStr = path.into();
                versions.contains_key(path) && versions.get(path) == shown.versions.get(path)
            };
            if patch.files().all(is_same) {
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
        self.show_selected_diff()
    }

    /// The place among the commits of commit `hash`.
    fn position_of(&self, hash: &str) -> Option<usize> {
        self.commits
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

    /// Why changes can't be discarded from commit `hash`, which may be rebased if `can_rebase`.
    fn discard_from_commit_refusal(&self, hash: &str, can_rebase: bool) -> Option<&'static str> {
        if !can_rebase || self.position_of(hash).is_none() {
            Some("Changes can only be discarded from local commits")
        } else {
            (self.operation.is_some()).then_some(
                "You cannot build a patch or run patch commands while in a merging or rebasing \
                 state",
            )
        }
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
        let mut lines = CustomPatch::new(source.commit, source.can_rebase);
        for (path, changes) in shown.changes_by_file(selection) {
            lines.set_lines(&path, &changes, true);
        }
        if lines.is_empty() {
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
            Confirmed::DiscardLinesFromCommit(lines),
        );
    }

    /// Takes changes out of commit `hash` by the rebase that `op` gives for where it stops.
    fn discard_from_commit(
        &mut self,
        hash: &str,
        op: impl FnOnce(RebaseStop) -> RebaseOp,
    ) -> Vec<Effect> {
        let Some(index) = self.position_of(hash) else {
            return self.refuse("The commit has changed since; nothing was discarded");
        };
        match self.rebase_stop(index) {
            Ok(stop) => self.start_rebase(op(stop)),
            Err(refused) => self.refuse(refused),
        }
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
        Some(self.of_diff(Version::Commit(commit_files.hash.clone())))
    }

    fn of_diff(&self, version: Version) -> OfDiff {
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
        let commit = self.patch_commit(&self.pane(pane).shown.as_ref()?.request.source)?;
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
        let mut area = view::inner(self.pane_area(pane)?);
        if let Some(shown) = &self.pane(pane).shown {
            let gutter = self.gutter_width(&shown.request.source).min(area.width);
            area.x += gutter;
            area.width -= gutter;
        }
        Some(area)
    }

    /// Whether each of `rows` of `pane`'s rendering shows a change line in the custom patch, or
    /// `None` when the pane has no gutter for it.
    pub fn patch_marks(&self, pane: PaneId, rows: std::ops::Range<usize>) -> Option<Vec<bool>> {
        let shown = self.pane(pane).shown.as_ref()?;
        let patch = self.marked_patch(&shown.request.source)?;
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
        let files: Vec<PatchFile> = shown
            .changes_by_file(selection)
            .into_iter()
            .map(|(path, lines)| PatchFile {
                path,
                lines: Some(lines),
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
        let is_in = |file: &PatchFile| match &file.lines {
            None => patch.file_status(&file.path) == FileInPatch::Whole,
            Some(lines) => lines
                .first()
                .is_some_and(|&line| patch.includes(&file.path, line)),
        };
        // Lines go by the first of them, as lazygit's selection does.
        let include = match toggle.files.first() {
            Some(first) if first.lines.is_some() => !is_in(first),
            _ => !toggle.files.iter().all(is_in),
        };
        for file in &toggle.files {
            match &file.lines {
                None => patch.set_file(&file.path, include),
                Some(lines) => patch.set_lines(&file.path, lines, include),
            }
        }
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
        let index = self.position_of(&patch.commit);
        if let (Some(index), None, true) = (index, self.operation, patch.can_rebase) {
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
            let selected = self.commits.list.selected;
            if self.view(self.focused) == View::Commits
                && selected != index
                && let Some(commit) = self.commits.items.get(selected)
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
        let index = self.position_of(&patch.commit);
        let merge = "Not supported for a patch from a merge commit";
        let op = match action {
            PatchAction::Reset => {
                self.patch = None;
                return self.show_selected_diff();
            }
            PatchAction::Copy => return vec![Effect::Core(Command::BuildPatch(patch.clone()))],
            PatchAction::Apply { reverse } => {
                let stage: Vec<String> = self
                    .files
                    .files()
                    .iter()
                    .filter(|file| file.has_unstaged_changes())
                    .map(|file| file.path.to_string())
                    .filter(|path| patch.files().any(|patched| patched == path))
                    .collect();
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
                if before && index.is_some_and(|index| self.commits.items[index].is_merge()) {
                    return self.refuse(merge);
                }
                self.popup = Some(Popup::CommitMessage(CommitMessage::new(
                    "",
                    "",
                    Purpose::PatchCommit { before },
                )));
                return vec![];
            }
            PatchAction::Remove | PatchAction::IntoIndex | PatchAction::MoveTo(_) => {
                let Some(index) = index else {
                    return self.refuse(PATCH_COMMIT_GONE);
                };
                let to = match &action {
                    PatchAction::MoveTo(hash) => {
                        let Some(to) = self.position_of(hash) else {
                            return self.refuse(COMMIT_GONE);
                        };
                        Some(to)
                    }
                    _ => None,
                };
                let stop = match to {
                    Some(to) if to > index => {
                        if self.commits.items.get(to).is_some_and(GitCommit::is_merge) {
                            return self.refuse("Cannot move a patch to a merge commit");
                        }
                        self.rebase_stop(to)
                    }
                    Some(to) => self.rebase_base(index + 1).map(|base| RebaseStop {
                        base,
                        edit: TodoEdit::Change(
                            [index, to]
                                .into_iter()
                                .filter_map(|at| self.commits.items.get(at))
                                .map(|commit| {
                                    TodoChange::new(commit.hash.clone(), TodoCommand::Edit)
                                })
                                .collect(),
                        ),
                    }),
                    None => self.rebase_stop(index),
                };
                let stop = match stop {
                    Ok(stop) => stop,
                    Err(refused) => return self.refuse(refused),
                };
                match action {
                    PatchAction::Remove => PatchOp::Remove(stop),
                    PatchAction::MoveTo(_) if to > Some(index) => PatchOp::MoveDown(stop),
                    PatchAction::MoveTo(target) => PatchOp::MoveUp { stop, target },
                    _ => {
                        let dirty = self.has_changes_to_stash(StashKind::Tracked);
                        if dirty && !confirmed {
                            self.confirm(
                                "Must stash",
                                "Pulling a patch out into the index requires stashing \
                                 and unstashing your changes. If something goes wrong, \
                                 you'll be able to access your files from the stash. \
                                 Continue?",
                                Confirmed::Patch(action),
                            );
                            return vec![];
                        }
                        let short = short_hash(&patch.commit);
                        PatchOp::IntoIndex {
                            stop,
                            stash: dirty.then(|| {
                                format!(
                                    "Auto-stashing changes for moving custom patch to index \
                                     from {short}"
                                )
                            }),
                        }
                    }
                }
            }
        };
        self.start_rebase(RebaseOp::Patch {
            patch: patch.clone(),
            op,
        })
    }

    /// Where a rebase stops at the commit at `index`, as lazygit's
    /// `BeginInteractiveRebaseForCommit`: a merge, which can't be given `edit`, by stopping
    /// first thing at it.
    fn rebase_stop(&self, index: usize) -> Result<RebaseStop, &'static str> {
        let commit = self
            .commits
            .items
            .get(index)
            .ok_or("The commit below isn't loaded yet; scroll down to load the rest")?;
        if commit.is_merge() {
            return Ok(RebaseStop {
                base: Some(commit.hash.clone()),
                edit: TodoEdit::Break(Vec::new()),
            });
        }
        Ok(RebaseStop {
            base: self.rebase_base(index + 1)?,
            edit: TodoEdit::Change(vec![TodoChange::new(
                commit.hash.clone(),
                TodoCommand::Edit,
            )]),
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
        let Some(commit) = self.commits.items.get(self.commits.list.selected) else {
            return vec![];
        };
        let hash = commit.hash.clone();
        if !in_editor {
            return vec![Effect::LoadCommitMessage {
                hash,
                then: MessageFor::Reword,
            }];
        }
        if self.config.gui.skip_reword_in_editor_warning {
            return self.reword_in_editor(hash);
        }
        self.confirm(
            "Reword in editor",
            "Are you sure you want to reword this commit in your editor?",
            Confirmed::RewordInEditor(hash),
        );
        vec![]
    }

    fn reword_in_editor(&mut self, hash: String) -> Vec<Effect> {
        let Some(index) = self.position_of(&hash) else {
            return self.refuse(COMMIT_GONE);
        };
        if self.is_head(index) {
            return vec![Effect::Core(Command::Commit(CommitOp::RewordHeadInEditor))];
        }
        match self.rebase_base(index + 1) {
            Ok(base) => self.start_rebase(RebaseOp::RewordInEditor { base, hash }),
            Err(refused) => self.refuse(refused),
        }
    }

    /// What gives commit `hash` the message typed for it.
    fn reword_with(
        &self,
        hash: String,
        summary: String,
        description: String,
    ) -> Result<RebaseOp, &'static str> {
        let index = self.position_of(&hash).ok_or(COMMIT_CHANGED)?;
        if self.is_head(index) {
            return Ok(RebaseOp::RewordHead {
                hash,
                summary,
                description,
            });
        }
        Ok(RebaseOp::Reword {
            stop: self.rebase_stop(index)?,
            hash,
            summary,
            description,
        })
    }

    /// What commits the custom patch with the message typed for it, after its commit or `before`
    /// it.
    fn commit_patch_with(
        &self,
        before: bool,
        summary: String,
        description: String,
    ) -> Result<RebaseOp, &'static str> {
        let patch = self.patch.clone().ok_or("There is no patch any more")?;
        let index = self.position_of(&patch.commit).ok_or(PATCH_COMMIT_GONE)?;
        let stop = self.rebase_stop(index + usize::from(before))?;
        let op = if before {
            PatchOp::NewCommitBefore {
                stop,
                summary,
                description,
            }
        } else {
            PatchOp::NewCommit {
                stop,
                summary,
                description,
            }
        };
        Ok(RebaseOp::Patch { patch, op })
    }

    /// Moves the selected commits past the one below or above them, as lazygit's `moveDown` and
    /// `moveUp` do: mid-rebase by moving their todos, otherwise by rebasing.
    fn move_commit(&mut self, down: bool) -> Vec<Effect> {
        let range = self.commits.list.selected_range();
        let (start, end) = (*range.start(), *range.end());
        let Some(commits) = self.commits.items.get(range) else {
            return vec![];
        };
        let further = "Cannot move any further";
        let neighbour = if down {
            Some(end + 1)
        } else {
            start.checked_sub(1)
        };
        let Some(next) = neighbour.and_then(|neighbour| self.commits.items.get(neighbour)) else {
            return self.refuse(further);
        };
        let by = if down { 1 } else { -1 };
        if self.operation.is_some() {
            if let Some(refused) = commits
                .iter()
                .find_map(|commit| self.todo_refused(commit, true))
            {
                return self.refuse(refused);
            }
            if !next.is_todo() || next.status == CommitStatus::Conflicted {
                return self.refuse(further);
            }
            return self.move_todos(start, end, by);
        }
        if commits.iter().any(GitCommit::is_merge) {
            return self.refuse("Cannot move a merge commit");
        }
        let stack = self.update_ref_branches();
        // Past a branch of a stack, they move into it, to its end, before passing its commits.
        let destination = if down {
            match refs_at(&stack, end + 1) {
                [] => Destination {
                    index: end + 2,
                    refs_above: 0,
                },
                _ => Destination::below_refs(&stack, end + 1),
            }
        } else {
            match refs_at(&stack, start) {
                [] => Destination::below_refs(&stack, start - 1),
                _ => Destination {
                    index: start,
                    refs_above: 0,
                },
            }
        };
        self.move_commits_to(start, end, destination, &stack)
    }

    /// Moves the todos of the rebase under way from `start` to `end` `by` places, down the panel
    /// if positive.
    fn move_todos(&mut self, start: usize, end: usize, by: isize) -> Vec<Effect> {
        let targets = self.commits.items[start..=end]
            .iter()
            .map(|commit| {
                if commit.is_update_ref() {
                    TodoTarget::UpdateRef(commit.subject.clone())
                } else {
                    TodoTarget::Commit(commit.hash.clone())
                }
            })
            .collect();
        self.start_rebase(RebaseOp::MoveTodos { targets, by })
    }

    /// Moves the commits from `start` to `end` to `destination`, among the branches of the
    /// `stack`, as lazygit's `MoveCommitsTo`.
    fn move_commits_to(
        &mut self,
        start: usize,
        end: usize,
        destination: Destination,
        stack: &[Vec<String>],
    ) -> Vec<Effect> {
        let (index, branches_above) = move_commits_to_args(stack, start, end, destination);
        // The commit they go above is rebased too only if some of its branches move to them.
        let base_index = (index + usize::from(!branches_above.is_empty())).max(end + 1);
        let after = self
            .commits
            .items
            .get(index)
            .filter(|_| base_index != index)
            .map(|commit| commit.hash.clone());
        let base = match self.rebase_base(base_index) {
            Ok(base) => base,
            Err(refused) => return self.refuse(refused),
        };
        let hashes = self.commits.items[start..=end]
            .iter()
            .map(|commit| commit.hash.clone())
            .collect();
        self.start_rebase(RebaseOp::Move {
            down: destination.index > end,
            by: destination.offset(start, end),
            base,
            edit: TodoEdit::MoveCommits {
                hashes,
                after,
                refs_after: branches_above
                    .iter()
                    .map(|branch| format!("refs/heads/{branch}"))
                    .collect(),
            },
        })
    }

    /// Where a new fixup of the commit at `index` goes, as the fork of lazygit's
    /// `moveFixupCommitToOwnerStackedBranch`: after the head of the nearest branch at or above
    /// it, unless no branch is there, `rebase.updateRefs` is unset, which would leave the stack
    /// behind, something is under way, or the commit is merged already.
    fn fixup_into_branch(&self, index: usize) -> Option<IntoBranch> {
        let commits = &self.commits.items;
        if !self.updates_refs
            || self.operation.is_some()
            || commits.get(index)?.status == CommitStatus::Merged
        {
            return None;
        }
        // The checked-out branch's head, at the top, is where the fixup is made.
        let head = (1..=index).rev().find(|&at| {
            self.branches
                .items
                .iter()
                .any(|branch| branch.hash == commits[at].hash)
        })?;
        Some(IntoBranch {
            base: self.rebase_base(head + 1).ok()?,
            head: commits[head].hash.clone(),
        })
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
            &self.commits.items,
            &self.branches.items,
            self.current_branch(),
            &self.config.git.main_branches,
            &self.worktrees.items,
        )
    }

    /// lazygit's set-fixup-message menu, for a fixup todo of the rebase under way.
    fn set_fixup_message(&mut self) -> Vec<Effect> {
        let Some(commit) = self.commits.selected() else {
            return vec![];
        };
        if self.operation.is_none() {
            return self.refuse("This action only works during an interactive rebase");
        }
        if commit
            .action
            .as_ref()
            .is_none_or(|todo| todo.command != TodoCommand::Fixup)
        {
            return self.refuse("This action only works on fixup commits");
        }
        let fixup = |flag: &str| {
            Chosen::Rebase(RebaseOp::ChangeTodos(vec![TodoChange {
                hash: commit.hash.clone(),
                command: TodoCommand::Fixup,
                flag: flag.to_owned(),
            }]))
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
        if self.operation.is_some() {
            return self.refuse(ALREADY_REBASING);
        }
        let Some(selected) = self.selected_commit() else {
            return vec![];
        };
        let above_selected = Chosen::Rebase(RebaseOp::Autosquash(
            (!selected.parents.is_empty()).then(|| selected.hash.clone()),
        ));
        let in_branch = match self.first_commit_off_branch() {
            Some(index) if index > 0 => Chosen::Rebase(RebaseOp::Autosquash(Some(
                self.commits.items[index - 1].hash.clone(),
            ))),
            _ => Chosen::Refused(
                "Cannot squash commits in current branch: the HEAD commit is a merge commit or \
                 is present on the main branch."
                    .into(),
            ),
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

    /// The commit that `HEAD` is at: the first that isn't a todo.
    fn head_commit(&self) -> Option<&str> {
        let mut commits = self.commits.items.iter();
        commits
            .find(|commit| !commit.is_todo())
            .map(|commit| commit.hash.as_str())
    }

    /// Whether the commit at `index` is `HEAD`: the first that isn't a todo.
    fn is_head(&self, index: usize) -> bool {
        self.commits
            .items
            .iter()
            .position(|commit| !commit.is_todo())
            == Some(index)
    }

    /// The first commit that isn't the current branch's own: a merge, or one on a main branch.
    fn first_commit_off_branch(&self) -> Option<usize> {
        self.commits
            .items
            .iter()
            .position(|commit| commit.is_merge() || commit.status == CommitStatus::Merged)
    }

    fn start_rebase(&mut self, op: RebaseOp) -> Vec<Effect> {
        self.start_losing_rebase(op, Vec::new())
    }

    /// Starts `op`, which asks first if it would lose more than is `accepted`.
    fn start_losing_rebase(&mut self, op: RebaseOp, accepted: Vec<DiscardLoss>) -> Vec<Effect> {
        if let Some(status) = rebase_status(&op) {
            self.statuses.start(status);
        }
        vec![Effect::Core(Command::Rebase { op, accepted })]
    }

    /// lazygit's tag prompt: the commit message panel naming a tag of `at`, or of `HEAD`.
    fn open_tag_popup(&mut self, at: Option<String>) {
        self.popup = Some(Popup::CommitMessage(CommitMessage::new(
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
        self.statuses.start(stash_status(&op));
        vec![Effect::Core(Command::Stash { op, accepted })]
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
            (View::BranchCommits, Some(branch_commits)) => commits(&branch_commits.commits),
            _ => commits(&self.commits),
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
        let dirty = self.has_changes_to_stash(StashKind::Tracked);
        self.confirm(
            "Cherry-pick",
            format!(
                "Are you sure you want to cherry-pick the {} copied commit(s) onto this branch?",
                self.copied.hashes.len()
            ),
            Confirmed::Rebase(RebaseOp::CherryPick {
                hashes: self.copied.hashes.iter().rev().cloned().collect(),
                stash: dirty.then(|| "Auto-stashing changes for cherry-picking commits".into()),
            }),
        );
    }

    /// lazygit's revert of the selected commits, once confirmed, stashing the changes in the
    /// working tree around it.
    fn revert_commits(&mut self) {
        let Some(commits) = self.commits.items.get(self.commits.list.selected_range()) else {
            return;
        };
        if commits.iter().any(|commit| commit.hash.is_empty()) {
            self.notice = Some("Can't revert an update-ref or exec todo".into());
            return;
        }
        let prompt = match commits {
            [commit] => format!(
                "Are you sure you want to revert {}?",
                short_hash(&commit.hash)
            ),
            _ => "Are you sure you want to revert the selected commits?".to_owned(),
        };
        let hashes = commits.iter().map(|commit| commit.hash.clone()).collect();
        let dirty = self.has_changes_to_stash(StashKind::Tracked);
        self.confirm(
            "Revert commit",
            prompt,
            Confirmed::Rebase(RebaseOp::Revert {
                hashes,
                stash: dirty.then(|| "Auto-stashing changes for reverting commits".into()),
            }),
        );
    }

    /// The files whose unstaged changes have to go before git can abort `operation`, as
    /// lazygit's `pathsToDiscardBeforeAbort`. git starts no merge, cherry-pick, revert or `git am`
    /// over staged changes, nor over unstaged ones in a file it changes, so unstaged changes on
    /// top of staged ones were made since it stopped; its abort keeps unstaged changes, but fails
    /// where they are on top of staged ones it has to reset. A rebase's abort discards them all.
    fn files_to_discard_before_abort(&self, operation: Operation) -> Vec<File> {
        if operation == Operation::Rebase {
            return Vec::new();
        }
        self.files
            .files()
            .iter()
            .filter(|file| {
                file.has_staged_changes()
                    && file.has_unstaged_changes()
                    && !file.has_merge_conflicts()
                    && !self.is_submodule(file)
            })
            .cloned()
            .collect()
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
        if let Some(submodule) = files.iter().find(|file| self.is_submodule(file)) {
            let submodule = submodule.path.to_string();
            let reset = Chosen::Discard(DiscardOp::Submodule(submodule.clone()));
            self.open_menu(
                submodule,
                [(
                    "Stash uncommitted submodule changes and update",
                    None,
                    reset,
                )],
            );
            return;
        }
        if let Some(worktree) = files.iter().find_map(|file| self.worktree_at(file)) {
            let remove = Chosen::Discard(DiscardOp::Worktree(worktree.path.clone()));
            self.open_menu(
                format!("Remove worktree '{}'?", worktree.name),
                [("Remove worktree", Some('w'), remove)],
            );
            return;
        }
        let directories: Vec<BString> = nodes
            .iter()
            .filter(|node| !node.is_file())
            .map(|node| node.path().to_owned())
            .collect();
        let discard = |discards| {
            Chosen::Discard(DiscardOp::Files {
                discards,
                files: files.clone(),
                directories: directories.clone(),
            })
        };
        let all = discard(Discards::All);
        let only_unstaged = if files.iter().any(File::has_merge_conflicts) {
            Chosen::Refused(
                "Files with merge conflicts have no staged version to go back to.".into(),
            )
        } else if files.iter().any(File::has_staged_changes)
            && files.iter().any(File::has_unstaged_changes)
        {
            discard(Discards::Unstaged)
        } else {
            Chosen::Refused(
                "The selected items don't have both staged and unstaged changes.".into(),
            )
        };
        let confirm = menu_key(&self.config.keybinding.files.confirm_discard);
        self.open_menu(
            "Discard changes",
            [
                ("Discard all changes", confirm, all),
                ("Discard unstaged changes", Some('u'), only_unstaged),
            ],
        );
    }

    /// lazygit's `createResetMenu`.
    fn open_reset_options(&mut self) {
        let to_head = |mode| Reset::To {
            to: "HEAD".into(),
            mode,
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
            reset_item((label, key, Reset::To { to, mode }))
        });
        let current = self.current_branch().unwrap_or("HEAD");
        self.open_menu(format!("Reset '{current}' to {name}"), items);
    }

    /// Starts `op`, which asks first if it would lose more than is `accepted`.
    fn discard(&mut self, op: DiscardOp, accepted: Vec<DiscardLoss>) -> Vec<Effect> {
        match &op {
            DiscardOp::Reset(_) => self.statuses.start(RESETTING),
            DiscardOp::Worktree(path) => {
                self.start_on(DELETING, vec![Item::Worktree(path.clone())]);
            }
            DiscardOp::Lines { ask, .. } if !ask || !accepted.is_empty() => {
                self.carry_on_from(None);
            }
            _ => {}
        }
        vec![Effect::Core(Command::Discard { op, accepted })]
    }

    /// Asks before `then` loses what it does.
    fn confirm_losing(&mut self, then: Confirmed) {
        if self.in_use() {
            let head = self.head.clone();
            self.wait(Waiting::Losing { then, head });
        } else {
            self.open(losing_popup(then));
        }
    }

    /// Whether git would stash anything, as lazygit's `IsWorkingTreeDirtyExceptSubmodules`. Popping
    /// where it didn't would apply another stash entry.
    fn has_changes_to_stash(&self, kind: StashKind) -> bool {
        let takes_untracked = matches!(kind, StashKind::IncludeUntracked | StashKind::Snapshot);
        let mut files = self.files.files().iter();
        files.any(|file| (takes_untracked || !file.is_untracked()) && !self.is_submodule(file))
    }

    fn is_submodule(&self, file: &File) -> bool {
        self.submodules
            .items
            .iter()
            .any(|submodule| self.is_at(file, &submodule.path))
    }

    fn worktree_at(&self, file: &File) -> Option<&Worktree> {
        self.worktrees
            .items
            .iter()
            .find(|worktree| self.is_at(file, &worktree.path))
    }

    /// Whether `file`, in the open worktree, is at `path`, in full.
    fn is_at(&self, file: &File, path: &Path) -> bool {
        self.in_open_worktree(path) == Some(file.path.as_slice())
    }

    /// `path`, in full, as git has it in the open worktree, if it is in there.
    fn in_open_worktree<'a>(&self, path: &'a Path) -> Option<&'a [u8]> {
        let open = self.current_worktree()?;
        let path = path.strip_prefix(&open.path).ok()?;
        Some(path.as_os_str().as_encoded_bytes())
    }

    /// lazygit's amend attribute menu for the selected commits: resetting or setting their
    /// author, or adding a co-author, `HEAD` alone by amending it, the rest by a rebase that stops
    /// at each in turn, as its `GenericAmend`.
    fn amend_attribute(&mut self) -> Vec<Effect> {
        let range = self.commits.list.selected_range();
        let (start, end) = (*range.start(), *range.end());
        let Some(commits) = self.commits.items.get(range) else {
            return vec![];
        };
        let head_alone = start == end && self.is_head(start);
        if self.operation.is_some() && !head_alone {
            return self.refuse(ALREADY_REBASING);
        }
        let target = if head_alone {
            AmendTarget::Head(commits[0].hash.clone())
        } else {
            if commits.iter().any(GitCommit::is_merge) {
                return self.refuse("Cannot amend the attributes of a merge commit");
            }
            let hashes = commits
                .iter()
                .rev()
                .map(|commit| commit.hash.clone())
                .collect();
            match self.rebase_base(end + 1) {
                Ok(base) => AmendTarget::Range { base, hashes },
                Err(refused) => return self.refuse(refused),
            }
        };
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
                target: target.clone(),
            },
        };
        let items = [
            (
                "Reset author",
                menu_key(&keys.reset_author),
                Chosen::Rebase(RebaseOp::AmendAttribute {
                    target: target.clone(),
                    attribute: AuthorChange::Reset,
                }),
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
            Chosen::Rebase(RebaseOp::Onto(rebase))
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
                    Some(_) => Chosen::Branch(BranchOp::UnsetUpstream(name.to_owned())),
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
                match self.operation {
                    Some(_) => Chosen::Refused(CANNOT_REBASE_NOW.into()),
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
        let current = self.branch_worked_on().unwrap_or("HEAD").to_owned();
        let merge = |variant| {
            Chosen::Rebase(RebaseOp::Merge {
                branch: branch.to_owned(),
                variant,
            })
        };
        let cannot_fast_forward =
            Chosen::Refused(format!("Cannot fast-forward '{current}' to '{branch}'"));
        let fast_forward = |chosen| {
            if plan.can_fast_forward {
                chosen
            } else {
                cannot_fast_forward.clone()
            }
        };
        let fast_forward_first = plan.preference != FastForwardPreference::NonFastForward
            && (plan.preference == FastForwardPreference::FastForward || plan.can_fast_forward);
        let (first, second) = if fast_forward_first {
            (
                (
                    "Regular merge (fast-forward)",
                    'm',
                    fast_forward(merge(MergeVariant::Regular)),
                ),
                (
                    "Regular merge (with merge commit)",
                    'n',
                    merge(MergeVariant::NonFastForward),
                ),
            )
        } else {
            (
                (
                    "Regular merge (with merge commit)",
                    'm',
                    merge(MergeVariant::Regular),
                ),
                (
                    "Regular merge (fast-forward)",
                    'f',
                    fast_forward(merge(MergeVariant::FastForward)),
                ),
            )
        };
        // git won't merge over staged changes, but a squash merge it can fast-forward would add
        // the branch's changes to them, and they couldn't be told apart.
        let staged = self
            .files
            .files()
            .iter()
            .any(|file| file.has_staged_changes());
        let squash = |commit| {
            if staged {
                return Chosen::Refused(
                    "Cannot squash merge while there are staged changes".into(),
                );
            }
            let message = self
                .config
                .git
                .merging
                .squash_merge_message
                .replace("{{selectedRef}}", branch)
                .replace("{{currentBranch}}", &current);
            Chosen::Rebase(RebaseOp::SquashMerge {
                branch: branch.to_owned(),
                message,
                commit,
            })
        };
        let items = vec![
            first,
            second,
            ("Squash merge and leave uncommitted", 's', squash(false)),
            ("Squash merge and commit", 'S', squash(true)),
        ];
        self.open_menu(
            "Merge",
            items
                .into_iter()
                .map(|(label, key, chosen)| (label, Some(key), chosen)),
        );
    }

    /// Deletes branches, with their remote ones as a sync, since that can ask for credentials.
    fn delete(&mut self, deletion: BranchDeletion) -> Vec<Effect> {
        if deletion.upstreams.is_empty() {
            self.start_on(DELETING, deletion_items(&deletion));
            vec![Effect::Core(Command::Branch(BranchOp::Delete(deletion)))]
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
        let checked_out = branches
            .iter()
            .any(|branch| branch.head)
            .then_some("You cannot delete the checked out branch!");
        let no_upstream = if several {
            "Some of the selected branches have no upstream (or the upstream is not stored locally)"
        } else {
            "The selected branch has no upstream (or the upstream is not stored locally)"
        };
        let upstreams: Option<Vec<NewUpstream>> = branches
            .iter()
            .map(|branch| remote_upstream(branch))
            .collect();
        let local = match checked_out {
            Some(why) => Chosen::Refused(why.into()),
            None => Chosen::DeleteBranches(Vec::new()),
        };
        let remote = match &upstreams {
            Some(upstreams) => Chosen::DeleteRemoteBranches(upstreams.clone()),
            None => Chosen::Refused(no_upstream.into()),
        };
        let both = match (checked_out, upstreams) {
            (Some(why), _) => Chosen::Refused(why.into()),
            (None, None) => Chosen::Refused(no_upstream.into()),
            (None, Some(upstreams)) => Chosen::DeleteBranches(upstreams),
        };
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
        let names: Vec<String> = branches.iter().map(|branch| branch.name.clone()).collect();
        let (checked_out, worktrees): (Vec<&str>, Vec<&Worktree>) = branches
            .iter()
            .filter_map(|branch| {
                let worktree = branch.other_worktree(&self.worktrees.items)?;
                Some((branch.name.as_str(), worktree))
            })
            .unzip();
        let deletion = |worktrees| BranchDeletion {
            names: names.clone(),
            force: false,
            worktrees,
            upstreams: upstreams.clone(),
        };
        if worktrees.is_empty() {
            let deletion = deletion(LeftWorktrees::None);
            if upstreams.is_empty() {
                return self.delete(deletion);
            }
            let prompt = match (names.as_slice(), upstreams.as_slice()) {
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
        // Detaching would move the detached `HEAD` that belongs to the rebase or bisect.
        let detach_refused = checked_out
            .iter()
            .zip(&worktrees)
            .find(|(_, worktree)| worktree.rebasing_or_bisecting)
            .map(|(branch, worktree)| {
                format!(
                    "Cannot detach worktree {} while '{branch}' is being rebased or bisected there",
                    worktree.name
                )
            });
        let paths: Vec<PathBuf> = worktrees
            .iter()
            .map(|worktree| worktree.path.clone())
            .collect();
        let worktrees = if paths.len() == 1 {
            "worktree"
        } else {
            "worktrees"
        };
        let branches = if names.len() == 1 {
            "branch"
        } else {
            "branches"
        };
        let branches = if upstreams.is_empty() {
            branches.to_owned()
        } else {
            format!("local and remote {branches}")
        };
        let remove = deletion(LeftWorktrees::Remove {
            paths: paths.clone(),
            accepted: Vec::new(),
        });
        let detach = match detach_refused {
            Some(why) => Chosen::Refused(why),
            None => Chosen::Branch(BranchOp::Delete(deletion(LeftWorktrees::Detach(paths)))),
        };
        self.open_menu(
            title,
            [
                (
                    format!("Remove {worktrees} and delete {branches}"),
                    Some('r'),
                    Chosen::Branch(BranchOp::Delete(remove)),
                ),
                (
                    format!("Detach {worktrees} and delete {branches}"),
                    Some('d'),
                    detach,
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
        let delete = Confirmed::Sync(SyncOp::DeleteRemoteBranches(branches));
        self.confirm(title, prompt, delete);
    }

    /// lazygit's `fastForward` for the selected branches, refusing all of them if one's upstream
    /// status says it can't be done.
    fn fast_forward(&mut self) -> Vec<Effect> {
        let branches = self.branches.selected_items();
        if branches.is_empty() {
            return vec![];
        }
        if let Some(refused) = branches
            .iter()
            .find_map(|branch| fast_forward_refusal(branch))
        {
            self.alert(refused.into());
            return vec![];
        }
        let names = branches.iter().map(|branch| branch.name.clone()).collect();
        self.sync(SyncOp::FastForward(names))
    }

    /// Starts `op`, unless a fetch, pull or push is under way already.
    fn sync(&mut self, op: SyncOp) -> Vec<Effect> {
        if self.syncing.is_some() {
            return self.refuse(
                "You cannot push or pull a branch while it is already being pushed or pulled",
            );
        }
        let items = match &op {
            SyncOp::Pull { .. } => self
                .checked_out_branch()
                .map(|branch| vec![Item::Branch(branch.name.clone())])
                .unwrap_or_default(),
            SyncOp::Push { branch, .. } => vec![Item::Branch(branch.clone())],
            SyncOp::FastForward(branches) => branches.iter().cloned().map(Item::Branch).collect(),
            SyncOp::FetchRemote(remote) => vec![Item::Remote(remote.clone())],
            SyncOp::PushTag { tag, .. } => vec![Item::Tag(tag.clone())],
            SyncOp::DeleteBranches(deletion) => deletion_items(deletion),
            SyncOp::DeleteRemoteBranches(branches) => branches
                .iter()
                .map(|branch| Item::remote_branch(&branch.remote, &branch.branch))
                .collect(),
            _ => Vec::new(),
        };
        self.syncing = Some(self.start_on(sync_status(&op), items));
        vec![Effect::Core(Command::Sync(op))]
    }

    /// Shows `status` on `items` while it is under way, as lazygit's `WithInlineStatus`: if the
    /// first is in sight as it starts, else in the footer. Returns its id.
    fn start_on(&mut self, status: &str, items: Vec<Item>) -> u64 {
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
        self.statuses.start_on(status, items, in_sight)
    }

    /// The status of what is under way on the local branch called `name`.
    pub fn branch_operation(&self, name: &str) -> Option<&str> {
        self.statuses.on(&Item::Branch(name.to_owned()))
    }

    fn stage_all_then(&mut self, commit: Commit) -> Vec<Effect> {
        self.commit_once_staged = Some(commit);
        vec![Effect::Core(Command::StageAll)]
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
            Commit::Amend => {
                self.statuses.start(AMENDING);
                vec![Effect::Core(Command::Commit(CommitOp::Amend))]
            }
            Commit::InEditor => {
                // What is written in the editor can't be told apart from what was preserved.
                self.preserved_message = (String::new(), String::new());
                vec![Effect::Core(Command::Commit(CommitOp::InEditor))]
            }
            Commit::AmendTo(hash) => {
                let Some(index) = self.position_of(&hash) else {
                    return self.refuse(COMMIT_GONE);
                };
                if self.is_head(index) {
                    return self.start_commit(Commit::Amend);
                }
                match self.rebase_base(index + 1) {
                    Ok(base) => self.start_rebase(RebaseOp::AmendTo { base, hash }),
                    Err(refused) => self.refuse(refused),
                }
            }
            Commit::Fixup(hash) => {
                let Some(index) = self.position_of(&hash) else {
                    return self.refuse(COMMIT_GONE);
                };
                let into_branch = self.fixup_into_branch(index);
                self.start_rebase(RebaseOp::CreateFixup { hash, into_branch })
            }
            Commit::AmendOf(hash) => vec![Effect::LoadCommitMessage {
                hash,
                then: MessageFor::Amend { with_changes: true },
            }],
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
        let page = self.page(pane);
        let rows = self.pane(pane).select_rows();
        let hunks = self.hunk_mode(pane, &rows);
        let pane = self.pane_mut(pane);
        pane.once_read = None;
        pane.selection = selection::establish(&rows, pane.visible_rows(page), hunks);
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
        vec![Effect::Core(Command::ToggleStaged(files))]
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
                vec![Effect::Core(Command::Stage(files))]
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
                    CommentOn::Commit { files, .. } => files.iter().collect::<Vec<_>>(),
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
        const NOTHING: &str = "There are no lines of a file to comment on";
        let id = self.focused_pane;
        let pane = self.pane(id);
        let (Some(selection), Some(shown)) = (pane.selection, &pane.shown) else {
            return Err(NOTHING.into());
        };
        let lines = shown.diff_lines();
        let files = FileLines::of(
            shown
                .selected_rows(selection)
                .filter_map(|row| lines.get(row))
                .flatten(),
        );
        if files.is_empty() {
            return Err(NOTHING.into());
        }
        let source = &shown.request.source;
        if let Some(hash) = self.patch_commit(source) {
            return Ok(CommentOn::Commit {
                hash: hash.to_owned(),
                files,
            });
        }
        let (Source::Side(_), Some(node)) = (source, self.selected_node()) else {
            return Err("Can't comment on the diff of several commits".into());
        };
        let files = files
            .into_iter()
            .map(|lines| Ok((pane_file(node, id, &lines.path)?, lines)))
            .collect::<Result<_, String>>()?;
        Ok(CommentOn::Changes(files))
    }

    /// Forgets the draft if it is `comment`, and not one typed since.
    fn forget_draft(&mut self, comment: &AgentComment) {
        self.unsent.take_if(|unsent| {
            unsent.then.is_for_agent() && unsent.input.text().trim() == comment.text
        });
    }

    fn find_agents(&mut self, comment: AgentComment) -> Effect {
        self.statuses.start(FINDING_AGENTS);
        let worktrees = self.worktrees.items.iter();
        Effect::Core(Command::FindAgents {
            comment,
            worktrees: worktrees.map(|worktree| worktree.path.clone()).collect(),
        })
    }

    /// Offers the `agents`, with none selected that may have nothing to do with the repository:
    /// those come after copying the comment.
    fn open_agents_menu(&mut self, comment: AgentComment, agents: Vec<Agent>) {
        let (elsewhere, agents): (Vec<_>, Vec<_>) = agents
            .into_iter()
            .partition(|agent| agent.place == Place::Elsewhere);
        let (nearby, in_repository): (Vec<_>, Vec<_>) = agents
            .into_iter()
            .partition(|agent| agent.place == Place::Nearby);
        let item = |agent| agent_item(agent, comment.clone());
        let mut items: Vec<MenuItem> = in_repository.into_iter().map(item).collect();
        items.push(MenuItem {
            label: "Copy to clipboard".into(),
            keys: vec![Key::new(KeyCode::Char('y'))],
            section: Some("No agent"),
            then: Chosen::CopyComment(comment.clone()),
        });
        items.extend(nearby.into_iter().map(item));
        if !elsewhere.is_empty() {
            items.push(MenuItem {
                label: format!("Agents in other folders ({})…", elsewhere.len()),
                keys: vec![Key::new(KeyCode::Char('o'))],
                section: Some("Elsewhere"),
                then: Chosen::AgentsElsewhere {
                    agents: elsewhere,
                    comment,
                },
            });
        }
        self.open_comment_menu(items);
    }

    fn open_comment_menu(&mut self, items: Vec<MenuItem>) {
        self.open(Popup::Menu(Menu {
            title: "Send comment to".into(),
            items: items.into(),
            left: 0,
            filters_as_typed: false,
        }));
    }

    /// The renderer that drew the focused pane, if `can` says it can act.
    fn acting_renderer(&self, can: impl Fn(&DiffRenderer) -> bool) -> Option<usize> {
        let shown = self.pane(self.focused_pane).shown.as_ref()?;
        let index = shown.request.renderer?;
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
        if self.popup_read != self.popups_opened {
            return vec![];
        }
        if matches!(&self.popup, Some(Popup::Menu(menu)) if menu.filters_as_typed)
            && key.types_text()
            && !self.drives_filtered_menu(key)
        {
            let mut effects = self.start_search();
            effects.extend(self.prompt_key(key));
            return effects;
        }
        let body = self.body_area();
        let keys = &self.config.keybinding.universal;
        match &mut self.popup {
            Some(Popup::Consumers(_)) => self.consumers_key(key),
            Some(Popup::Confirm { then, .. }) => {
                let then = then.clone();
                if keys.confirm.contains(key) {
                    self.popup = None;
                    self.confirmed(then)
                } else {
                    if keys.return_.contains(key) {
                        self.popup = None;
                        if let Confirmed::LosingRebase { op, .. } = then {
                            self.reopen_message(op);
                        }
                    }
                    vec![]
                }
            }
            Some(Popup::Alert {
                message, offset, ..
            }) => {
                let limit = view::message_scroll_limit(body, message);
                if keys.confirm.contains(key) || keys.return_.contains(key) {
                    self.popup = None;
                } else if keys.prev_item.contains(key) {
                    // It may be past the end of a popup that has grown since.
                    *offset = (*offset).min(limit).saturating_sub(1);
                } else if keys.next_item.contains(key) {
                    *offset = (*offset + 1).min(limit);
                }
                vec![]
            }
            Some(Popup::CommitMessage(_)) => self.commit_message_key(key),
            Some(Popup::TextBox(_)) => self.text_box_key(key),
            Some(Popup::Threads(_)) => self.threads_key(key),
            Some(Popup::Menu(_)) => self.menu_key(key),
            Some(Popup::Credential { input, .. }) => {
                // As lazygit, closing the popup answers with nothing rather than stopping git.
                let answer = if keys.confirm.contains(key) {
                    Some(input.text().to_owned())
                } else if keys.return_.contains(key) {
                    Some(String::new())
                } else {
                    input.key(key);
                    None
                };
                match answer {
                    Some(answer) => {
                        self.popup = None;
                        vec![Effect::Core(Command::AnswerCredential(answer))]
                    }
                    None => vec![],
                }
            }
            Some(Popup::Prompt { input, then, .. }) => {
                if keys.confirm.contains(key) {
                    let (text, then) = (input.text().to_owned(), then.clone());
                    self.popup = None;
                    return self.prompted(&text, then);
                }
                if keys.return_.contains(key) {
                    self.popup = None;
                } else {
                    input.key(key);
                }
                vec![]
            }
            None => vec![],
        }
    }

    /// Does what was asked about, now that the answer is yes.
    fn confirmed(&mut self, then: Confirmed) -> Vec<Effect> {
        match then {
            Confirmed::Commit(commit) => self.commit(commit),
            Confirmed::StageAllThen(commit) => self.stage_all_then(commit),
            Confirmed::DeleteBranches(deletion) => self.delete(deletion),
            Confirmed::CheckoutCommit(hash) => self.checkout(BranchOp::Checkout(hash)),
            Confirmed::Checkout(checkout) => {
                let mut effects = self.show_checking_out(&checkout.op);
                effects.push(Effect::Core(Command::Checkout(checkout)));
                effects
            }
            Confirmed::DeleteComment { pull_request, id } => {
                self.statuses.start(DELETING);
                vec![Effect::Core(Command::DeleteComment {
                    pull_request: Box::new(pull_request),
                    id,
                })]
            }
            Confirmed::DeleteTag(name) => {
                self.start_on(DELETING, vec![Item::Tag(name.clone())]);
                vec![Effect::Core(Command::Tag(TagOp::Delete(name)))]
            }
            Confirmed::Undo { step, redo } => {
                self.statuses.start(if redo { REDOING } else { UNDOING });
                vec![Effect::Core(Command::Undo { step, redo })]
            }
            Confirmed::RemoveRemote(name) => {
                vec![Effect::Core(Command::Remote(RemoteOp::Remove(name)))]
            }
            Confirmed::Sync(op) => self.sync(op),
            Confirmed::Branch(op) => vec![Effect::Core(Command::Branch(op))],
            Confirmed::SwitchWorktree(path) => vec![Effect::OpenRepo {
                path,
                return_here: false,
                open_on: Some(OpenOn::LocalBranches),
            }],
            Confirmed::Stash { op, accepted } => self.change_stash_losing(op, accepted),
            Confirmed::Rebase(op) => self.start_rebase(op),
            Confirmed::RewordInEditor(hash) => self.reword_in_editor(hash),
            Confirmed::ContinueAfterConflicts(operation) => {
                vec![Effect::Core(Command::FindUnstaged(operation))]
            }
            Confirmed::StageAndContinue { operation, stage } => {
                self.continue_operation(operation, stage)
            }
            Confirmed::Discard { op, accepted } => self.discard(op, accepted),
            Confirmed::DiscardFromCommit { hash, paths } => {
                self.discard_from_commit(&hash.clone(), |stop| RebaseOp::DiscardFromCommit {
                    hash,
                    stop,
                    paths,
                })
            }
            Confirmed::DiscardLinesFromCommit(lines) => {
                self.discard_from_commit(&lines.commit.clone(), |stop| RebaseOp::Patch {
                    patch: lines,
                    op: PatchOp::Remove(stop),
                })
            }
            Confirmed::LosingRebase { op, accepted, head } => {
                if self.head_commit() == head.as_deref() {
                    self.start_losing_rebase(op, accepted)
                } else {
                    self.reopen_message(op);
                    self.refuse("The commits have changed since; nothing was done")
                }
            }
            Confirmed::DiscardPatch(toggle) => {
                self.patch = None;
                self.toggle_patch(toggle)
            }
            Confirmed::Patch(action) => self.patch_action(action, true),
        }
    }

    /// Does what the menu item picked does.
    fn chosen(&mut self, chosen: Chosen) -> Vec<Effect> {
        match chosen {
            Chosen::Act(action) => self.act(action),
            Chosen::Rebase(op) => self.start_rebase(op),
            Chosen::Commit(commit) => self.commit(commit),
            Chosen::EditMessage { hash, then } => vec![Effect::LoadCommitMessage { hash, then }],
            Chosen::Refused(why) => self.refuse(why),
            Chosen::MergeFile(path, strategy) => {
                let mut effects = self.leave_main();
                effects.push(Effect::Core(Command::MergeFile { path, strategy }));
                effects
            }
            Chosen::ResolveConflict { path, resolution } => {
                vec![Effect::Core(Command::ResolveConflict { path, resolution })]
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
                    .map(|agent| agent_item(agent, comment.clone()))
                    .collect();
                self.open_comment_menu(items);
                vec![]
            }
            Chosen::MergeTool => vec![Effect::Core(Command::Commit(CommitOp::MergeTool))],
            Chosen::ViewCommits(of) => vec![open_commits(of)],
            Chosen::Branch(BranchOp::Delete(deletion)) => self.delete(deletion),
            Chosen::Branch(op) => vec![Effect::Core(Command::Branch(op))],
            Chosen::Sync(op) => self.sync(op),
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
                vec![Effect::Core(Command::SetGithubBaseRemote(remote))]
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
                let files = self.files_to_discard_before_abort(operation);
                if files.is_empty() {
                    return self.start_rebase(RebaseOp::Step(operation, OperationStep::Abort));
                }
                let name = operation_words(operation).name;
                let paths: Vec<String> = files.iter().map(|file| file.path.to_string()).collect();
                self.confirm(
                    format!("Abort {name}"),
                    format!(
                        "Aborting {name} also discards the unstaged changes of these files. Are \
                         you sure?\n\n- {}",
                        paths.join("\n- ")
                    ),
                    Confirmed::Rebase(RebaseOp::DiscardAndAbort { operation, files }),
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
        let Some(Popup::Menu(menu)) = &mut self.popup else {
            return vec![];
        };
        let by_key = menu
            .items
            .items
            .iter()
            .filter(|_| !menu.filters_as_typed)
            .find(|item| item.keys.contains(key));
        let body = Rect {
            height: body.height.saturating_sub(menu.filter_rows()),
            ..body
        };
        let (len, height) = (menu.items.len(), popup_height(body));
        let list = &mut menu.items.list;
        let chosen = if let Some(item) = by_key {
            Some(item.then.clone())
        } else if keys.confirm.contains(key) {
            menu.items.selected().map(|item| item.then.clone())
        } else {
            if keys.prev_item.contains(key) {
                list.step(false, len, height, None);
            } else if keys.next_item.contains(key) {
                list.step(true, len, height, None);
            } else if let Some(to) = jump_in_popup(keys, key, list.selected, len, height) {
                list.selected = to;
            } else if keys.scroll_left.contains(key) {
                menu.left = menu.left.saturating_sub(view::popup_text_width(body) / 3);
            } else if keys.scroll_right.contains(key) {
                menu.left += view::popup_text_width(body) / 3;
            } else if keys.start_search.contains(key) {
                return self.start_search();
            } else if keys.return_.contains(key) {
                if menu.items.filter().is_some() {
                    menu.items.set_filter(None);
                } else {
                    self.popup = None;
                }
            }
            None
        };
        match chosen {
            Some(chosen) => {
                self.popup = None;
                self.chosen(chosen)
            }
            None => vec![],
        }
    }

    /// The prompt of the filter row under the open menu, if it filters as it is typed and the
    /// filtering has started.
    pub fn menu_filter(&self) -> Option<&SearchPrompt> {
        self.prompt
            .as_ref()
            .filter(|_| matches!(&self.popup, Some(Popup::Menu(menu)) if menu.filters_as_typed))
    }

    /// Whether `key` moves through or picks from a menu that filters as it is typed, rather than
    /// being typed into its filter. As in the fork, the menu's own keys drive it until the
    /// filtering starts, and then only those that type nothing.
    fn drives_filtered_menu(&self, key: &Key) -> bool {
        let keys = &self.config.keybinding.universal;
        matches!(&self.popup, Some(Popup::Menu(menu)) if menu.filters_as_typed)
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
        let Some(Popup::Threads(reader)) = &mut self.popup else {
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
        let (page, limit) = view::thread_page_and_limit(body, thread, look);
        // It may be past the end of a popup that has grown since.
        let offset = reader.offset.min(limit);
        let scrolled = if keys.prev_item.contains(key) {
            offset.saturating_sub(1)
        } else if keys.next_item.contains(key) {
            offset + 1
        } else if keys.prev_page.contains(key) {
            offset.saturating_sub(page)
        } else if keys.next_page.contains(key) {
            offset + page
        } else if keys.goto_top.contains(key) {
            0
        } else if keys.goto_bottom.contains(key) {
            limit
        } else {
            let last = reader.threads.len() - 1;
            let shown = if keys.prev_block.contains(key) {
                reader.shown.saturating_sub(1)
            } else if keys.next_block.contains(key) {
                (reader.shown + 1).min(last)
            } else {
                if keys.return_.contains(key) || keys.confirm.contains(key) {
                    self.main.go_back(reader.before);
                    self.popup = None;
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
        reader.offset = scrolled.min(limit);
        vec![]
    }

    /// A key while a box to type text in is open: typing, sending it, or closing it with the text
    /// kept for next time. A reply then goes back to the comments it is to.
    fn text_box_key(&mut self, key: &Key) -> Vec<Effect> {
        let keys = &self.config.keybinding.universal;
        let sends = keys.confirm_in_editor.contains(key);
        if !sends && !keys.return_.contains(key) {
            if let Some(Popup::TextBox(text_box)) = &mut self.popup {
                text_box.input.key(key);
            }
            return vec![];
        }
        let Some(Popup::TextBox(text_box)) = self.popup.take() else {
            return vec![];
        };
        let is_empty = text_box.input.text().trim().is_empty();
        if !sends {
            if let Written::Reply(reader) = &text_box.then
                && self.review_page().is_none()
            {
                self.popup = Some(Popup::Threads(reader.clone()));
            }
            if !is_empty {
                self.unsent = Some(text_box);
            }
            return vec![];
        }
        if let Some(refused) = text_box.then.refuses_empty().filter(|_| is_empty) {
            self.popup = Some(Popup::TextBox(text_box));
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
        };
        let request = ReviewRequest {
            pull_request: pull_request.clone(),
            change,
        };
        self.sending_reviews.push((request.clone(), text_box));
        self.statuses.start(SENDING);
        vec![Effect::Core(Command::Review(Box::new(request)))]
    }

    /// A key while the commit message popup is open: typing, switching between the summary
    /// and the description, committing, or closing it with the message kept for next time.
    fn commit_message_key(&mut self, key: &Key) -> Vec<Effect> {
        let Some(Popup::CommitMessage(popup)) = &mut self.popup else {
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
            self.popup = None;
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
            self.popup = None;
            return vec![Effect::Core(Command::Tag(op))];
        } else if confirm {
            if popup.summary.text().trim().is_empty() {
                return self.refuse("You cannot commit without a commit message");
            }
            let skip_hooks = popup.skips_hooks(&self.config.git.skip_hook_prefix);
            let (summary, description) = popup.message();
            let op = match popup.purpose.clone() {
                Purpose::Reword { hash } => self.reword_with(hash, summary, description),
                Purpose::AmendCommit {
                    hash,
                    original_subject,
                    with_changes,
                } => {
                    let into_branch = self
                        .position_of(&hash)
                        .and_then(|index| self.fixup_into_branch(index));
                    Ok(RebaseOp::CreateAmend {
                        hash,
                        original_subject,
                        summary,
                        description,
                        with_changes,
                        into_branch,
                    })
                }
                Purpose::PatchCommit { before } => {
                    self.commit_patch_with(before, summary, description)
                }
                Purpose::Commit { .. } | Purpose::Tag { .. } => {
                    self.popup = None;
                    // Kept until the commit succeeds, so that a failing hook doesn't lose it.
                    self.preserved_message = (summary.clone(), description.clone());
                    self.statuses.start(COMMITTING);
                    return vec![Effect::Core(Command::Commit(CommitOp::Commit {
                        summary,
                        description,
                        skip_hooks,
                    }))];
                }
            };
            return match op {
                Ok(op) => {
                    self.popup = None;
                    self.start_rebase(op)
                }
                Err(refused) => self.refuse(refused),
            };
        } else {
            popup.focused_mut().key(key);
        }
        vec![]
    }

    /// A key while the consumers popup is open: moving, opening a consumer in the editor,
    /// changing the depth, or closing it.
    fn consumers_key(&mut self, key: &Key) -> Vec<Effect> {
        let height = popup_height(self.body_area());
        let Some(Popup::Consumers(popup)) = &mut self.popup else {
            return vec![];
        };
        let keys = &self.config.keybinding.universal;
        let prompt = popup.prompt_rows();
        let outcome = if keys.prev_item.contains(key) || keys.next_item.contains(key) {
            popup.step(keys.next_item.contains(key));
            Outcome::Stay
        } else if let Some(row) = jump_in_popup(
            keys,
            key,
            prompt + popup.selected,
            prompt + popup.items().len(),
            height,
        ) {
            popup.select(row.saturating_sub(prompt));
            Outcome::Stay
        } else if keys.confirm.contains(key) {
            popup.confirm()
        } else if Key::parse("d").as_ref() == Some(key) {
            Outcome::Find(popup.request.deeper())
        } else if keys.return_.contains(key) || keys.quit.contains(key) {
            Outcome::Close
        } else {
            Outcome::Stay
        };
        match outcome {
            Outcome::Stay => vec![],
            Outcome::Close => {
                self.popup = None;
                vec![]
            }
            Outcome::Edit { path, line } => {
                self.popup = None;
                vec![Effect::Edit {
                    paths: vec![path],
                    line: Some(line),
                    // A report may name a file deleted since.
                    diff: Some(OfDiff {
                        worktree: None,
                        version: Version::WorkingTree,
                    }),
                }]
            }
            Outcome::Find(request) => {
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
        shown
            .changes_by_file(selection)
            .into_iter()
            .map(|(path, lines)| {
                Ok(SelectedLines {
                    file: pane_file(node, id, &path)?,
                    lines,
                })
            })
            .collect()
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
        let lines = shown.diff_lines();
        let selected = shown
            .selected_rows(selection)
            .filter_map(|row| lines.get(row))
            .flatten();
        let targets = poorgit_diff::entity_targets(selected, by_unit);
        if targets.is_empty() {
            return Err(NO_ENTITY.into());
        }
        let stagings = targets
            .into_iter()
            .map(|target| {
                Ok(EntityStaging {
                    file: pane_file(node, id, &target.path)?,
                    entity: target.entity,
                    units: target.units,
                })
            })
            .collect::<Result<Vec<_>, String>>()?;
        Ok(EntityStage {
            effect: Effect::Core(Command::StageEntities { renderer, stagings }),
            // The rows of the unit or entity above the selection go with it.
            from: selection::entity_target_start(
                &pane.select_rows(),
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
        // Whether a row starts a unit or an entity can hang on rows further down, such as those
        // between an entity's header and its first unit, so blocks wait for the whole rendering.
        let by_block =
            matches!(mode, selection::Mode::Hunk { .. }) && selection::has_entities(&rows);
        if (by_block || selection::change_count(&rows, mode) <= ordinal) && !rendering.done {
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
        match &self.popup {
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
        match (searched, &self.popup) {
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
        let view = match (searched, &mut self.popup) {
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
        let wraps = (pane.shown.as_ref()).is_some_and(|shown| shown.request.wraps(wrap_diffs));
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
            let last = view::review_page_rows(self).len().saturating_sub(page);
            // It may be past the end of a pane that has grown since.
            let offset = self.reviews.offset.min(last);
            self.reviews.offset = match scroll {
                Scroll::Up(rows) => offset.saturating_sub(rows),
                Scroll::Down(rows) => offset.saturating_add(rows).min(last),
            };
            return vec![];
        }
        if pane == PaneId::Main
            && self.diffs_files()
            && let Some(merge) = &mut self.merge
        {
            let last = merge.lines().len().saturating_sub(page);
            merge.offset = match scroll {
                Scroll::Up(rows) => merge.offset.saturating_sub(rows),
                Scroll::Down(rows) => (merge.offset + rows).min(last),
            };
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
                let panel = view::inner(self.areas().panel(self.focused));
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
            .is_some_and(|shown| !shown.request.wraps(wrap_diffs))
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
        let len = self.listed(view)?.len();
        let limit = match view {
            View::Commits => &mut self.commit_limit,
            View::BranchCommits => &mut self.branch_commits.as_mut()?.limit,
            _ => return None,
        };
        limit.take_if(|limit| len >= *limit && row + LOAD_ALL_COMMITS_MARGIN > *limit)?;
        self.listed_mut(view)?.start_reading();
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

    /// Checks out as `op` says, showing that it is under way: on the local branch it names, if
    /// there is one, as lazygit's `CheckoutRef`, which first focuses the local branches for the
    /// status to show there.
    fn checkout(&mut self, op: BranchOp) -> Vec<Effect> {
        let mut effects = self.show_checking_out(&op);
        effects.push(Effect::Core(Command::Branch(op)));
        effects
    }

    /// Shows that checking out as `op` says is under way.
    fn show_checking_out(&mut self, op: &BranchOp) -> Vec<Effect> {
        self.branches_tab = BranchesTab::Local;
        self.remote_branches = None;
        self.branch_commits = None;
        if self.commit_files_in(Panel::Branches) {
            self.commit_files = None;
        }
        let mut effects = self.focus_side_panel(Panel::Branches);
        // Focusing renders only a changed selection, not what the tab shows in place of another.
        effects.extend(self.show_selected_diff());
        let local = match op {
            BranchOp::Checkout(name)
                if self
                    .branches
                    .items
                    .iter()
                    .any(|branch| &branch.name == name) =>
            {
                vec![Item::Branch(name.clone())]
            }
            _ => Vec::new(),
        };
        self.start_on(CHECKING_OUT, local);
        effects
    }

    /// Checks out remote branch `branch` as lazygit's `CheckoutRemoteBranch`: as the local
    /// branch of its name if there is one, which git would refuse to make again, else as a new
    /// one tracking it.
    fn checkout_remote(&self, branch: NewUpstream) -> BranchOp {
        if self
            .branches
            .items
            .iter()
            .any(|local| local.name == branch.branch)
        {
            BranchOp::Checkout(branch.branch)
        } else {
            BranchOp::CheckoutRemote(branch.name())
        }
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
            View::BranchCommits => &self.branch_commits.as_ref()?.commits,
            View::Tags => &self.tags,
            View::PullRequests => &self.reviews.list,
            View::Commits => &self.commits,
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
            View::BranchCommits => &mut self.branch_commits.as_mut()?.commits,
            View::Tags => &mut self.tags,
            View::PullRequests => &mut self.reviews.list,
            View::Commits => &mut self.commits,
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
            (View::Commits, _) => commits::section_end(
                &self.commits.items,
                self.commits.list.selected,
                &self.stack_branch_heads,
                None,
            ),
            (View::BranchCommits, Some(branch_commits)) => commits::section_end(
                &branch_commits.commits.items,
                branch_commits.commits.list.selected,
                &branch_commits.stack_branch_heads,
                branch_commits.local_from,
            ),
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
        if self.popup.is_some() && kind == Mouse::Click {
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
                let inner = view::inner(areas.panel(panel));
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
            let inner = view::inner(areas.panel(panel));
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
        let range = self.commits.list.selected_range();
        let (start, end) = (*range.start(), *range.end());
        let Some(commits) = self.commits.items.get(range.clone()) else {
            return false;
        };
        let movable = if self.operation.is_some() {
            commits
                .iter()
                .all(|commit| commit.is_todo() && self.todo_refused(commit, true).is_none())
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
        let items = &self.commits.items;
        let at = |index| Destination {
            index,
            refs_above: 0,
        };
        if self.operation.is_none() {
            return (at(0), at(items.len()));
        }
        let movable = |index: &usize| {
            items[*index].is_todo() && items[*index].status != CommitStatus::Conflicted
        };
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
                let mut rows: Vec<CommitRow> = (0..branch_commits.commits.items.len())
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
        let len = self.commits.items.len();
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
        let first = first_row_shown(&rows, self.commits.list.offset);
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
        let inner = view::inner(self.areas().panel(Panel::Commits));
        let pointer = isize::from(i16::try_from(position.y).unwrap_or(i16::MAX))
            - isize::from(i16::try_from(inner.y).unwrap_or(i16::MAX));
        let pressed = isize::try_from(drag.pressed).unwrap_or(isize::MAX)
            - isize::try_from(self.commits.list.offset).unwrap_or(0);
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
            let (len, height) = (self.commits.items.len(), self.panel_height(Panel::Commits));
            let before = self.commits.list.offset;
            if drag.can_scroll(direction) {
                self.commits.list.scroll(direction, len, height);
            }
            if self.commits.list.offset == before {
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
        let (len, height) = (self.commits.items.len(), self.panel_height(Panel::Commits));
        if !drag.moved {
            self.commits.list.range = None;
            self.commits.list.select(drag.pressed, len, height);
            return self.show_selected_diff();
        }
        let Some(destination) = drag.destination else {
            return vec![];
        };
        // Where they are found only once, together, as they were dragged; else nothing is guessed.
        let mut found = (0..len).filter(|&start| {
            self.commits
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
            self.commits.list.shift(moved, len, height);
        }
        let destination = Destination {
            index: destination.index.saturating_add_signed(moved),
            ..destination
        };
        if self.operation.is_some() {
            return self.move_todos(start, end, destination.offset(start, end));
        }
        if self.commits.items[start..=end]
            .iter()
            .any(GitCommit::is_merge)
        {
            return self.refuse("Cannot move a merge commit");
        }
        let stack = self.update_ref_branches();
        self.move_commits_to(start, end, destination, &stack)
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
        let Some(inner) = self.pane_area(drag.pane).map(view::inner) else {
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
        let inner = view::inner(self.pane_area(pane)?);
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
        let version = match &shown.request.source {
            Source::Side(DiffSide::Staged) => Version::Index,
            Source::CommitRange { last, .. } => Version::Commit(last.clone()),
            source => self
                .patch_commit(source)
                .map_or(Version::WorkingTree, |hash| {
                    Version::Commit(hash.to_owned())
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

    /// Changes the focused panel's tree with `change`, keeping the selected path where it is still
    /// shown, and in view.
    fn change_tree(&mut self, change: impl FnOnce(&mut FileTree)) -> Vec<Effect> {
        let height = self.panel_height(self.focused);
        let Some((tree, list)) = self.tree_mut(self.view(self.focused)) else {
            return vec![];
        };
        rebuild_tree(tree, list, change);
        list.scroll_to_selection(tree.rows().len(), height);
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
            _ => usize::from(view::inner(self.areas().panel(panel)).height),
        }
    }

    /// How many of a branch's commits the branches panel has room for, whatever it shows now, beside
    /// the headings if they `diverged`.
    fn branch_commits_height(&self, diverged: bool) -> usize {
        let rows = usize::from(view::inner(self.areas().panel(Panel::Branches)).height);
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
            if self.merge.as_ref().is_none_or(|merge| merge.path != path) {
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
        let unstaged = if node.is_file() && node.files().any(File::is_untracked) {
            DiffSide::Untracked
        } else {
            DiffSide::Unstaged
        };
        let sides = Sides {
            unstaged: node.files().any(File::has_unstaged_changes),
            staged: node.files().any(File::has_staged_changes),
        };
        self.sides = sides;
        // Set once the sides are known, which decide whether the panes are side by side.
        let section = view::inner(self.areas().main);
        let request = |side, pane| DiffRequest {
            path: path.clone(),
            paths: paths.clone(),
            source: Source::Side(side),
            renderer,
            columns: self
                .pane_area(pane)
                .map_or(section.width, |area| view::inner(area).width)
                .max(1),
            // The whole window's height rather than the pane's, which changes as the staged pane
            // fits its content, and would render again each time.
            rows: section.height.max(1),
            context: self.config.git.diff_context_size,
            ignore_whitespace: self.config.git.ignore_whitespace_in_diff_view,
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
                commit_range(&branch_commits.commits)
                    .filter(|_| !branch_commits.selects_both_sides())
                    .or_else(|| {
                        let commit = branch_commits.commits.selected()?;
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

    fn selected_commit_range(&self) -> Option<Source> {
        commit_range(&self.commits)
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
            .selected()
            .filter(|commit| !commit.hash.is_empty())
    }

    /// The hash of the commit, reflog entry or stash entry `view` has selected, whose files it
    /// can open.
    fn selected_hash(&self, view: View) -> Option<&str> {
        let hash = match view {
            View::Commits => &self.selected_commit()?.hash,
            View::BranchCommits => &self.branch_commits.as_ref()?.commits.selected()?.hash,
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
        let shown = self.main.shown.as_ref().map(|shown| &shown.request);
        let rendered = self.main.pending_request().or(shown);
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
        let merge_base = self.reviews.selected_merge_base().cloned();
        let range = self
            .reviews
            .list
            .selected()
            .zip(merge_base.as_ref())
            .and_then(|(selected, merge_base)| {
                Some(Source::CommitRange {
                    first: selected.base.clone(),
                    parent: Some(merge_base.as_ref().ok()?.clone()),
                    last: selected.head.clone(),
                })
            });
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
        if let Some(Err(error)) = merge_base {
            self.notice = Some(error);
        } else if merge_base.is_none() && self.reviews.list.selected().is_some() {
            self.main.loading = true;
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

    /// Renders `shown`, the path selected, the paths to limit the diff to, and what it is shown
    /// from, in the main pane alone, or nothing.
    fn show_in_main(
        &mut self,
        shown: Option<(BString, Vec<BString>, Source)>,
        renderer: Option<usize>,
    ) -> Vec<Effect> {
        let section = view::inner(self.areas().main);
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
        let request = DiffRequest {
            path,
            paths: paths.into(),
            source,
            renderer,
            columns: section.width.saturating_sub(gutter).max(1),
            rows: section.height.max(1),
            context: self.config.git.diff_context_size,
            ignore_whitespace: self.config.git.ignore_whitespace_in_diff_view,
        };
        let page = self.page(PaneId::Main);
        effects.extend(self.main.render(request, page));
        effects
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

    pub fn areas(&self) -> view::Areas {
        view::areas(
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
            .map_or(0, |extras| view::inner(extras).height)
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

    /// Whether the staged and unstaged panes both show, side by side, as lazygit's
    /// `splitMainPanelSideBySide` decides.
    fn side_by_side(&self) -> bool {
        if !(self.shows(PaneId::Main) && self.shows(PaneId::Secondary)) {
            return false;
        }
        match self.config.gui.main_panel_split_mode {
            MainPanelSplitMode::Vertical => false,
            MainPanelSplitMode::Horizontal => true,
            // Room for two 80-column panes beside 40 columns of side panels, or too short to
            // stack them.
            MainPanelSplitMode::Flexible => self.width >= 200 || self.height <= 30,
        }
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
    /// How many were read at most, until all are.
    limit: Option<usize>,
    pub commits: Listed<GitCommit>,
    pub graph: Graph,
    /// Where the local commits start, below the remote ones, if they are of two branches that
    /// diverged.
    pub local_from: Option<usize>,
    /// The commits that are the head of a branch of its stack.
    pub stack_branch_heads: HashSet<String>,
}

/// The headings above the remote and the local commits of two branches that diverged.
const DIVERGENCE_HEADINGS: usize = 2;

impl BranchCommits {
    /// Reads them again.
    fn reload(&self) -> Effect {
        Effect::Core(Command::LoadBranchCommits {
            of: self.of.clone(),
            limit: self.limit,
            reload: true,
        })
    }

    /// Whether commits of both sides of a divergence are selected, which have no diff in common.
    fn selects_both_sides(&self) -> bool {
        let range = self.commits.list.selected_range();
        self.local_from
            .is_some_and(|local_from| *range.start() < local_from && *range.end() >= local_from)
    }

    /// Moves the selection to where `commits`, about to be listed, have the selected ones, if that
    /// is elsewhere.
    fn follow_selected(&mut self, commits: &[GitCommit]) -> bool {
        let Listed { items, list, .. } = &mut self.commits;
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

/// How many rows a popup over `body` can show inside its border.
fn popup_height(body: Rect) -> usize {
    usize::from(body.height).saturating_sub(2)
}

/// The item `key` pages or jumps to in a popup's list, which scrolls only to keep the selected
/// item in view.
fn jump_in_popup(
    keys: &UniversalKeys,
    key: &Key,
    selected: usize,
    len: usize,
    height: usize,
) -> Option<usize> {
    let mut list = ListState {
        selected,
        offset: (selected + 1).saturating_sub(height.max(1)),
        range: None,
    };
    if keys.prev_page.contains(key) {
        list.page(false, len, height);
    } else if keys.next_page.contains(key) {
        list.page(true, len, height);
    } else if keys.goto_top.contains(key) {
        list.select(0, len, height);
    } else if keys.goto_bottom.contains(key) {
        list.select(len, len, height);
    } else {
        return None;
    }
    Some(list.selected)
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

/// Why `branch` can't be brought to its upstream, as its upstream status says.
fn fast_forward_refusal(branch: &Branch) -> Option<&'static str> {
    let Some(upstream) = &branch.upstream else {
        return Some("Cannot fast-forward a branch with no upstream");
    };
    match upstream.status {
        _ if upstream.is_local() => Some("Cannot fast-forward a branch tracking a local branch"),
        UpstreamStatus::Gone | UpstreamStatus::NotStored => {
            Some("Cannot fast-forward a branch whose remote is not registered locally")
        }
        // One that has diverged may yet be reset to its upstream.
        UpstreamStatus::Tracking { ahead, behind: 0 } if ahead > 0 => {
            Some("Cannot fast-forward a branch with commits to push")
        }
        UpstreamStatus::Tracking { .. } => None,
    }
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
                | RebaseOp::CherryPick { .. }
                | RebaseOp::Revert { .. }),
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
    let lost: Vec<String> = then
        .losses()
        .iter()
        .map(|loss| match loss {
            DiscardLoss::History(path) => {
                format!("- '{path}': the repository with all of its history")
            }
            DiscardLoss::Submodules(path) => {
                format!("- '{path}': the history of its submodules")
            }
            DiscardLoss::Changes(path) => format!("- '{path}': uncommitted changes"),
            DiscardLoss::Commits(path) => {
                format!("- '{path}': commits that are on no branch")
            }
            DiscardLoss::Ignored(paths) => format!("- ignored: {}", first_of(paths, ", ")),
            DiscardLoss::Uncommitted(paths) => {
                format!("- uncommitted changes: {}", first_of(paths, ", "))
            }
            DiscardLoss::Staged(paths) => {
                format!(
                    "- what is staged of files changed since: {}",
                    first_of(paths, ", ")
                )
            }
            DiscardLoss::Untracked(paths) => {
                format!("- untracked: {}", first_of(paths, ", "))
            }
            DiscardLoss::Operation(operation) => {
                format!("- {}, which ends", operation_words(*operation).name)
            }
            DiscardLoss::Lines { paths, .. } => {
                format!("- the selected lines of: {}", first_of(paths, ", "))
            }
            DiscardLoss::Overwritten(paths) => {
                format!(
                    "- overwritten, with no copy in git: {}",
                    first_of(paths, ", ")
                )
            }
        })
        .collect();
    let lost = first_of(&lost, "\n");
    Popup::Confirm {
        title: title.into(),
        prompt: format!("{loses} Are you sure?\n\n{lost}"),
        then,
    }
}

/// As many of `items` as a popup has room for, and how many more there are.
fn first_of(items: &[String], separator: &str) -> String {
    const MOST: usize = 10;
    let mut shown = items[..items.len().min(MOST)].join(separator);
    if items.len() > MOST {
        shown.push_str(&format!("{separator}and {} more", items.len() - MOST));
    }
    shown
}

/// The files the files panel shows once a refresh finds `files`, if not all of them, as lazygit's
/// `DisplayConflicted` filter: those with conflicts, from when some first appear until none are
/// left, along with those resolved since, so that their diffs can be checked meanwhile.
fn conflicted_files_shown(tree: &FileTree, files: &[File]) -> Option<HashSet<BString>> {
    let conflicted: HashSet<BString> = files
        .iter()
        .filter(|file| file.has_merge_conflicts())
        .map(|file| file.path.clone())
        .collect();
    if conflicted.is_empty() {
        return None;
    }
    match tree.shown_only() {
        Some(shown) => Some(shown.union(&conflicted).cloned().collect()),
        None if !tree.files().iter().any(File::has_merge_conflicts) => Some(conflicted),
        None => None,
    }
}

/// Where moved commits go, as lazygit's `commitsDestination`: just above the commit at `index`,
/// or below the last one for `index` past it, and below the first `refs_above` of the stack's
/// branches pointing at that commit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Destination {
    index: usize,
    refs_above: usize,
}

impl Destination {
    fn is_above(self, other: Self) -> bool {
        (self.index, self.refs_above) < (other.index, other.refs_above)
    }

    /// Whether moving the commits from `start` to `end` here leaves them, and the stack's
    /// branches around them, where they are.
    fn leaves_in_place(self, stack: &[Vec<String>], start: usize, end: usize) -> bool {
        if self.index == start {
            self.refs_above == refs_at(stack, start).len()
        } else if self.index == end + 1 {
            self.refs_above == 0
        } else {
            self.index > start && self.index <= end
        }
    }

    /// Just above the commit at `index`, below all its branches.
    fn below_refs(stack: &[Vec<String>], index: usize) -> Self {
        Self {
            index,
            refs_above: refs_at(stack, index).len(),
        }
    }

    /// How many rows the commits from `start` to `end` move to get here, negative if up.
    fn offset(self, start: usize, end: usize) -> isize {
        let signed = |index: usize| isize::try_from(index).unwrap_or(isize::MAX);
        if self.index > end {
            signed(self.index - end - 1)
        } else {
            signed(self.index) - signed(start)
        }
    }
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

/// The stack's branches pointing at the commit at `index`.
fn refs_at(stack: &[Vec<String>], index: usize) -> &[String] {
    stack.get(index).map_or(&[], Vec::as_slice)
}

/// lazygit's `moveCommitsToArgs`: the commit that the commits from `start` to `end` go above to
/// reach `destination`, and the branches pointing at it that are to point at them instead.
fn move_commits_to_args(
    stack: &[Vec<String>],
    start: usize,
    end: usize,
    destination: Destination,
) -> (usize, Vec<String>) {
    let mut branches_above = refs_at(stack, destination.index)
        .get(..destination.refs_above)
        .unwrap_or_default()
        .to_vec();
    let index = if destination.index == start {
        // Between the branches of the first moved commit, which point at the commit below them
        // once they are taken out.
        end + 1
    } else {
        if destination.index == end + 1 {
            // Once they are taken out, the first one's branches point at the commit below too,
            // above the ones it has.
            branches_above.extend_from_slice(refs_at(stack, start));
        }
        destination.index
    };
    (index, branches_above)
}

/// The waiting status a rebase shows, as lazygit's: what it does to the commit acted on, or
/// for a step of what is under way, what that is. A change of todos is too quick for one.
fn rebase_status(op: &RebaseOp) -> Option<&'static str> {
    Some(match op {
        RebaseOp::Start {
            edit: TodoEdit::Change(changes),
            ..
        } => match changes.first().map(|change| change.command) {
            Some(TodoCommand::Squash) => SQUASHING,
            Some(TodoCommand::Fixup) => FIXING_UP,
            Some(TodoCommand::Drop) => DROPPING,
            _ => REBASING,
        },
        RebaseOp::Start {
            edit: TodoEdit::DropMerge(_),
            ..
        } => DROPPING,
        RebaseOp::Move { .. } => MOVING,
        RebaseOp::Start { .. } | RebaseOp::Onto(_) => REBASING,
        RebaseOp::RewordHead { .. } | RebaseOp::Reword { .. } => REWORDING,
        RebaseOp::Merge { .. } | RebaseOp::SquashMerge { .. } => MERGING,
        RebaseOp::CherryPick { .. } => CHERRY_PICKING,
        RebaseOp::Revert { .. } => REVERTING,
        RebaseOp::AmendTo { .. } | RebaseOp::AmendAttribute { .. } => AMENDING,
        RebaseOp::DiscardFromCommit { .. } => REBASING,
        RebaseOp::Autosquash(_) => SQUASHING,
        RebaseOp::CreateFixup { .. } | RebaseOp::CreateAmend { .. } => CREATING_FIXUP_COMMIT,
        RebaseOp::RewordInEditor { .. }
        | RebaseOp::ChangeTodos(_)
        | RebaseOp::MoveTodos { .. }
        | RebaseOp::DeleteUpdateRefs { .. } => return None,
        RebaseOp::Step(operation, _)
        | RebaseOp::StageAndContinue { operation, .. }
        | RebaseOp::DiscardAndAbort { operation, .. } => operation_words(*operation).status,
        RebaseOp::Patch {
            op: PatchOp::Apply { .. },
            ..
        } => return None,
        RebaseOp::Patch { .. } | RebaseOp::Resume { .. } => REBASING,
    })
}

fn sync_status(op: &SyncOp) -> &'static str {
    match op {
        SyncOp::Fetch | SyncOp::FetchRemote(_) => FETCHING,
        SyncOp::Pull { .. } => PULLING,
        SyncOp::Push { .. } | SyncOp::PushTag { .. } => PUSHING,
        SyncOp::FastForward(_) => FAST_FORWARDING,
        SyncOp::DeleteRemoteBranches(_) | SyncOp::DeleteBranches(_) => DELETING,
    }
}

/// Where `branch`'s upstream is on a remote, unless it is gone or is another local branch,
/// which a push of `--delete` to `.` would delete.
fn remote_upstream(branch: &Branch) -> Option<NewUpstream> {
    let upstream = branch.upstream.as_ref()?;
    (!upstream.is_local() && upstream.status != UpstreamStatus::Gone).then(|| NewUpstream {
        remote: upstream.remote.clone(),
        branch: upstream.branch.clone(),
    })
}

/// An upstream typed as lazygit's `ParseUpstream` reads it: a remote and a branch.
fn parse_upstream(text: &str) -> Option<NewUpstream> {
    match text.split_whitespace().collect::<Vec<_>>()[..] {
        [remote, branch] => Some(NewUpstream {
            remote: remote.to_owned(),
            branch: branch.to_owned(),
        }),
        _ => None,
    }
}

/// How the files panel, and a commit's files, lay out their tree.
fn tree_options(config: &Config) -> Options {
    let gui = &config.gui;
    Options {
        show_tree: gui.show_file_tree,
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

/// The file at `path` in `node`, on the side of its diff that `pane` shows.
fn pane_file(node: &Node, pane: PaneId, path: &str) -> Result<PaneFile, String> {
    let mut files = node.files().filter(|file| file.path == path.as_bytes());
    // An untracked file comes after the deleted one it replaces.
    let file = match pane {
        PaneId::Secondary => files.next(),
        PaneId::Main => files.last(),
    }
    .ok_or_else(|| format!("{path} isn't a file of the files panel"))?;
    let side = match pane {
        PaneId::Secondary => DiffSide::Staged,
        PaneId::Main if file.is_untracked() => DiffSide::Untracked,
        PaneId::Main => DiffSide::Unstaged,
    };
    Ok(PaneFile {
        path: file.path.clone(),
        previous_path: file.previous_path.clone(),
        side,
    })
}

/// Offers to give `agent` the comment.
fn agent_item(agent: Agent, comment: AgentComment) -> MenuItem {
    const NAME_WIDTH: usize = 40;
    let mut label = branches::shorten(&agent.name, NAME_WIDTH);
    if agent.place != Place::Worktree {
        let folder = agent.cwd.file_name().unwrap_or(agent.cwd.as_os_str());
        label.push_str(&format!(" in {}", folder.to_string_lossy()));
    }
    let pasted = matches!(agent.via, Via::Tmux { .. }).then_some("pasted, you press enter");
    let notes: Vec<&str> = agent.status.as_deref().into_iter().chain(pasted).collect();
    if !notes.is_empty() {
        label.push_str(&format!(" ({})", notes.join(", ")));
    }
    MenuItem {
        label,
        keys: Vec::new(),
        section: Some(match agent.place {
            Place::Worktree => "In this worktree",
            Place::OtherWorktree => "In other worktrees of this repository",
            Place::Nearby => "In the parent folder",
            Place::Elsewhere => "Elsewhere",
        }),
        then: Chosen::SendComment { agent, comment },
    }
}

#[cfg(test)]
pub mod tests {
    use poorgit_agents::Found;
    use poorgit_core::pull_requests::Fetch;
    use poorgit_git::Credential;
    use poorgit_hosting::pull_request::{Threads, ViewedState};
    use poorgit_renderer::Consumers;

    use super::*;
    use crate::consumers::ConsumersRequest;
    use crate::selection::Blocks;
    use poorgit_config::EnlargedSideViewLocation;
    use poorgit_git::RemoteTip;
    use poorgit_hosting::pull_request::{Remark, RemarkKind, ThreadState};
    use poorgit_term::Row;
    use pretty_assertions::assert_eq;
    use std::ops::Range;

    pub fn file(status: &[u8; 2], path: &str) -> File {
        File {
            path: path.into(),
            previous_path: None,
            short_status: *status,
            conflict_marker_size: poorgit_git::MARKER_SIZE,
        }
    }

    /// A refresh of a repository on `main`, which has nothing but `files` to show.
    pub fn empty_snapshot(files: Vec<File>) -> Snapshot {
        Snapshot {
            head: Head::Branch("main".into()),
            files,
            pushes_to_current: false,
            updates_refs: false,
            stash: Vec::new(),
            reflog: Vec::new(),
            tags: Vec::new(),
            operation: None,
            rebased_branch: None,
            aborted_merge: None,
            worktrees: Vec::new(),
            submodules: Vec::new(),
            commits: GraphedCommits::default(),
            commit_limit: Some(300),
            branches: Vec::new(),
            remotes: Vec::new(),
        }
    }

    /// An app on a screen of 120 by 40, yet to read its repository.
    pub fn empty_app() -> App {
        configured_app(Config::default())
    }

    pub fn configured_app(config: Config) -> App {
        let mut app = App::new("repo".into(), config, Background::Dark);
        app.update(Message::Resize {
            width: 120,
            height: 40,
        });
        app
    }

    fn app_with(files: Vec<File>) -> (App, Vec<Effect>) {
        let mut app = empty_app();
        let effects = app.update(Message::Core(Event::Refreshed(Ok(Box::new(
            empty_snapshot(files),
        )))));
        (app, effects)
    }

    /// Presses a key, once what opened unexpectedly has been shown long enough to read.
    fn key(app: &mut App, label: &str) -> Vec<Effect> {
        app.popup_read = app.popups_opened;
        key_at_once(app, label)
    }

    fn key_at_once(app: &mut App, label: &str) -> Vec<Effect> {
        let key = Key::parse(label).unwrap_or_else(|| panic!("{label} isn't a key"));
        app.update(Message::Key(key))
    }

    /// The path and side of each render the effects start.
    fn renders(effects: &[Effect]) -> Vec<(String, DiffSide)> {
        effects
            .iter()
            .filter_map(|effect| match effect {
                Effect::Render { request, .. } => {
                    Some((request.path.to_string(), side_of(request)))
                }
                _ => None,
            })
            .collect()
    }

    fn side_of(request: &DiffRequest) -> DiffSide {
        match request.source {
            Source::Side(side) => side,
            Source::Commit(_)
            | Source::CommitFile { .. }
            | Source::CommitRange { .. }
            | Source::Log { .. }
            | Source::Stash(_) => {
                panic!("only the working tree's diff has sides")
            }
        }
    }

    fn diff_request(path: &str, side: DiffSide) -> (String, DiffSide) {
        (path.into(), side)
    }

    /// The request of the render the effects start.
    fn render_request(effects: &[Effect]) -> DiffRequest {
        let renders: Vec<&DiffRequest> = effects
            .iter()
            .filter_map(|effect| match effect {
                Effect::Render { request, .. } => Some(request),
                _ => None,
            })
            .collect();
        match renders[..] {
            [request] => request.clone(),
            _ => panic!("expected a render, got {effects:?}"),
        }
    }

    /// The status shown before the key hints.
    fn shown_status(app: &App) -> Option<String> {
        app.statuses.shown().map(|status| status.message.clone())
    }

    fn rows(count: usize, text: &str) -> Vec<Row> {
        vec![text_row(text, Vec::new()); count]
    }

    fn pane_of(request: &DiffRequest) -> PaneId {
        match request.source {
            Source::Side(DiffSide::Staged) => PaneId::Secondary,
            _ => PaneId::Main,
        }
    }

    fn rendered(app: &mut App, request: &DiffRequest, from: usize, rows: Vec<Row>, done: bool) {
        app.update(Message::Rendered {
            pane: pane_of(request),
            request: request.clone(),
            update: Ok(Update {
                from,
                rows,
                images: Vec::new(),
                done,
            }),
        });
    }

    fn shown_text(app: &App) -> Option<String> {
        let main = app.main.shown.as_ref()?;
        Some(main.rows.first()?.text.clone())
    }

    #[test]
    fn asks_for_the_first_files_diff_after_a_refresh() {
        let (_, effects) = app_with(vec![file(b" M", "a")]);
        assert_eq!(renders(&effects), [diff_request("a", DiffSide::Unstaged)]);
    }

    #[test]
    fn diffs_staged_untracked_and_directory_changes() {
        let (mut app, _) = app_with(vec![file(b"M ", "dir/staged"), file(b"??", "untracked")]);
        assert_eq!(
            app.selected_node().map(|node| node.path().to_string()),
            Some(".".into())
        );
        assert_eq!(
            renders(&key(&mut app, "j")),
            [diff_request("dir", DiffSide::Staged)]
        );
        assert_eq!(
            renders(&key(&mut app, "j")),
            [diff_request("dir/staged", DiffSide::Staged)]
        );
        assert_eq!(
            renders(&key(&mut app, "j")),
            [diff_request("untracked", DiffSide::Untracked)]
        );
        assert_eq!(key(&mut app, "j"), [], "the last row stays selected");
    }

    #[test]
    fn keeps_the_selected_path_when_switching_to_a_flat_list() {
        let (mut app, _) = app_with(vec![file(b"??", "a"), file(b" M", "dir/b")]);
        key(&mut app, "j");
        key(&mut app, "j");
        key(&mut app, "j");
        assert_eq!(
            app.selected_node().map(|node| node.path().to_string()),
            Some("dir/b".into())
        );
        key(&mut app, "`");
        assert_eq!(
            app.selected_node().map(|node| node.path().to_string()),
            Some("dir/b".into())
        );
    }

    fn mouse(app: &mut App, kind: Mouse, column: u16, row: u16) -> Vec<Effect> {
        app.update(Message::Mouse { kind, column, row })
    }

    /// The screen position of the files panel's `index`th visible row.
    fn files_row(app: &App, index: u16) -> (u16, u16) {
        let inner = view::inner(app.areas().panel(Panel::Files));
        (inner.x + 1, inner.y + index)
    }

    #[test]
    fn selects_the_file_row_clicked() {
        let (mut app, _) = app_with(vec![file(b" M", "a"), file(b" M", "b")]);
        let (column, row) = files_row(&app, 2);
        assert_eq!(
            renders(&mouse(&mut app, Mouse::Click, column, row)),
            [diff_request("b", DiffSide::Unstaged)]
        );
        let (column, row) = files_row(&app, 7);
        assert_eq!(
            mouse(&mut app, Mouse::Click, column, row),
            [],
            "below the last row"
        );
        assert_eq!(app.files_list.selected, 2);
    }

    /// lazygit's `ShouldHandleMouseEvent`.
    #[test]
    fn ignores_clicks_behind_a_popup() {
        let (mut app, _) = app_with(vec![file(b" M", "a"), file(b" M", "b")]);
        let selected = app.files_list.selected;
        app.alert("error".into());
        let (column, row) = files_row(&app, 2);
        assert_eq!(mouse(&mut app, Mouse::Click, column, row), []);
        assert_eq!(app.files_list.selected, selected);
    }

    #[test]
    fn focuses_the_panel_or_main_pane_clicked() {
        let (mut app, _) = app_with(vec![file(b" M", "a")]);
        let commits = app.areas().panel(Panel::Commits);
        mouse(&mut app, Mouse::Click, commits.x + 2, commits.y + 1);
        assert_eq!(app.focused, Panel::Commits);
        let main = app.areas().main;
        mouse(&mut app, Mouse::Click, main.x + 2, main.y + 2);
        assert!(app.main_focused);
        let (column, row) = files_row(&app, 0);
        mouse(&mut app, Mouse::Click, column, row);
        assert!(!app.main_focused);
        assert_eq!(app.focused, Panel::Files);
    }

    /// A rendering whose second row has a cell linking to `link`, five cells in.
    fn rendered_with_link(app: &mut App, request: &DiffRequest, link: &str) {
        let mut linked = text_rows("\nxxxxxxxxxx");
        linked[1].link(5..6, link);
        rendered(app, request, 0, linked, true);
    }

    /// Clicks the cell `rendered_with_link` linked.
    fn click_link(app: &mut App) -> Vec<Effect> {
        let main = view::inner(app.areas().main);
        mouse(app, Mouse::Click, main.x + 5, main.y + 1)
    }

    #[test]
    fn opens_the_editor_at_an_edit_links_line() {
        for (link, path, line) in [
            ("lazygit-edit://src/a.rs:12", "src/a.rs", Some(12)),
            ("poorgit-edit://b.txt", "b.txt", None),
            ("lazygit-edit:///abs/c.txt:", "/abs/c.txt", None),
        ] {
            let (mut app, effects) = app_with(vec![file(b" M", "a")]);
            rendered_with_link(&mut app, &render_request(&effects), link);
            assert_eq!(
                click_link(&mut app),
                [Effect::Edit {
                    paths: vec![path.into()],
                    line,
                    diff: Some(OfDiff {
                        worktree: None,
                        version: Version::WorkingTree,
                    }),
                }],
                "{link}"
            );
            assert!(
                !app.main_focused,
                "a link opens without focusing the main pane"
            );
        }
    }

    #[test]
    fn opens_a_commits_edit_link_at_the_commits_line() {
        let mut app = commit_files_app();
        let request = pending_request(&app);
        rendered_with_link(&mut app, &request, "lazygit-edit://file1:2");
        assert_eq!(
            click_link(&mut app),
            [Effect::Edit {
                paths: vec!["file1".into()],
                line: Some(2),
                diff: Some(OfDiff {
                    worktree: None,
                    version: Version::Commit("c1".into()),
                }),
            }]
        );
    }

    #[test]
    fn opens_other_links_with_the_link_opener() {
        let (mut app, effects) = app_with(vec![file(b" M", "a")]);
        rendered_with_link(&mut app, &render_request(&effects), "https://example.com");
        assert_eq!(
            click_link(&mut app),
            [Effect::OpenLink("https://example.com".into())]
        );
    }

    #[test]
    fn opens_a_link_on_a_wrapped_lines_next_row() {
        let (mut app, effects) = app_with(vec![file(b" M", "a")]);
        let mut linked = wrapped_rows(
            "+one two \x1b]8;;https://example.com\x1b\\three\x1b]8;;\x1b\\ four\n",
            10,
        );
        linked.extend(rows(2, "a"));
        rendered(&mut app, &render_request(&effects), 0, linked, true);
        let main = view::inner(app.areas().main);
        assert_eq!(
            mouse(&mut app, Mouse::Click, main.x + 4, main.y + 1),
            [Effect::OpenLink("https://example.com".into())]
        );
    }

    #[test]
    fn says_when_an_edit_link_is_malformed() {
        let (mut app, effects) = app_with(vec![file(b" M", "a")]);
        rendered_with_link(&mut app, &render_request(&effects), "lazygit-edit://");
        assert_eq!(click_link(&mut app), []);
        assert_eq!(
            app.notice.as_deref(),
            Some("Invalid lazygit-edit URL format: lazygit-edit://")
        );
    }

    #[test]
    fn scrolls_the_pane_under_the_wheel() {
        let files: Vec<File> = (0..100)
            .map(|index| file(b" M", &format!("f{index:03}")))
            .collect();
        let (mut app, effects) = app_with(files.clone());
        rendered(&mut app, &render_request(&effects), 0, rows(200, "a"), true);
        let main = app.areas().main;
        mouse(&mut app, Mouse::ScrollDown, main.x + 2, main.y + 2);
        assert_eq!(app.main.offset, 2);
        mouse(&mut app, Mouse::ScrollUp, main.x + 2, main.y + 2);
        assert_eq!(app.main.offset, 0);
        let (column, row) = files_row(&app, 0);
        for _ in 0..10 {
            mouse(&mut app, Mouse::ScrollDown, column, row);
        }
        assert_eq!(
            (app.files_list.offset, app.files_list.selected),
            (20, 0),
            "the selection stays put"
        );
        app.update(Message::Core(Event::Refreshed(Ok(Box::new(
            empty_snapshot(files),
        )))));
        assert_eq!(
            app.files_list.offset, 20,
            "a refresh leaves the view where the wheel put it"
        );
    }

    #[test]
    fn keeps_the_selected_path_across_refreshes() {
        let (mut app, _) = app_with(vec![file(b" M", "b"), file(b" M", "c")]);
        key(&mut app, "j");
        key(&mut app, "j");
        app.update(Message::Core(Event::Refreshed(Ok(Box::new(
            empty_snapshot(vec![file(b" M", "a"), file(b" M", "b"), file(b" M", "c")]),
        )))));
        assert_eq!(
            app.selected_node().map(|node| node.path().to_string()),
            Some("c".into())
        );
    }

    #[test]
    fn drops_a_rendering_for_a_file_no_longer_selected() {
        let (mut app, effects) = app_with(vec![file(b" M", "a"), file(b" M", "b")]);
        let stale = render_request(&effects);
        key(&mut app, "j");
        rendered(&mut app, &stale, 0, rows(5, "a"), true);
        assert!(app.main.shown.is_none());
        assert!(
            app.main.pending_request().is_some(),
            "b's rendering is still awaited"
        );
    }

    #[test]
    fn shows_a_rendering_once_it_fills_the_view() {
        let (mut app, effects) = app_with(vec![file(b" M", "a")]);
        let request = render_request(&effects);
        let page = app.page(PaneId::Main);
        rendered(&mut app, &request, 0, rows(page - 1, "a"), false);
        assert!(
            app.main.shown.is_none(),
            "too little to show without flashing"
        );
        rendered(&mut app, &request, page - 1, rows(1, "a"), false);
        assert_eq!(shown_text(&app), Some("a".into()));
        rendered(&mut app, &request, page, rows(3, "a"), true);
        assert_eq!(
            app.main.shown.as_ref().map(|main| main.rows.len()),
            Some(page + 3)
        );
    }

    #[test]
    fn keeps_its_place_when_the_same_diff_renders_again() {
        let (mut app, effects) = app_with(vec![file(b" M", "a"), file(b" M", "b")]);
        let request = render_request(&effects);
        rendered(&mut app, &request, 0, rows(200, "old"), true);
        key(&mut app, "J");
        let offset = app.main.offset;
        assert!(offset > 0);
        let effects = app.update(Message::Core(Event::Refreshed(Ok(Box::new(
            empty_snapshot(vec![file(b" M", "a"), file(b" M", "b")]),
        )))));
        let again = render_request(&effects);
        app.update(Message::RenderSlow {
            pane: pane_of(&again),
            request: again.clone(),
        });
        assert_eq!(
            shown_text(&app),
            Some("old".into()),
            "no loading message for the same diff"
        );
        rendered(&mut app, &again, 0, rows(200, "new"), true);
        assert_eq!(
            (shown_text(&app), app.main.offset),
            (Some("new".into()), offset)
        );
    }

    #[test]
    fn says_it_is_loading_a_slow_new_diff() {
        let (mut app, effects) = app_with(vec![file(b" M", "a"), file(b" M", "b")]);
        rendered(&mut app, &render_request(&effects), 0, rows(200, "a"), true);
        key(&mut app, "J");
        let effects = key(&mut app, "j");
        let request = render_request(&effects);
        assert_eq!(
            shown_text(&app),
            Some("a".into()),
            "a stays until b is ready"
        );
        app.update(Message::RenderSlow {
            pane: pane_of(&request),
            request: request.clone(),
        });
        assert!(app.main.loading && app.main.shown.is_none());
        rendered(&mut app, &request, 0, rows(200, "b"), true);
        assert!(!app.main.loading);
        assert_eq!((shown_text(&app), app.main.offset), (Some("b".into()), 0));
    }

    /// `git diff` of a 400-line `file1` with every tenth line from the 5th uppercased: a header of
    /// 4 rows, then 40 hunks of 9 rows, the 5th and 6th of each its deletion and addition. Each
    /// row comes with the OSC 1717 record a renderer would give it. `staged` hunks are left out.
    fn forty_hunks(staged: &[usize]) -> Vec<(String, String)> {
        let mut rows = vec![
            ("diff --git a/file1 b/file1".into(), "1;f;;;file1".into()),
            ("index 1111111..2222222 100644".into(), "1;f;;;file1".into()),
            ("--- a/file1".into(), "1;f;;;file1".into()),
            ("+++ b/file1".into(), "1;f;;;file1".into()),
        ];
        for hunk in (0..40).filter(|hunk| !staged.contains(hunk)) {
            let changed = 10 * hunk + 5;
            let first = changed - 3;
            rows.push((
                format!("@@ -{first},7 +{first},7 @@"),
                format!("1;h;{first};;file1"),
            ));
            for line in first..changed {
                rows.push((format!(" line{line:03}"), format!("1;c;{line};;file1")));
            }
            rows.push((
                format!("-line{changed:03}"),
                format!("1;d;{changed};{changed};file1"),
            ));
            rows.push((
                format!("+LINE{changed:03}"),
                format!("1;a;{changed};;file1"),
            ));
            for line in changed + 1..=changed + 3 {
                rows.push((format!(" line{line:03}"), format!("1;c;{line};;file1")));
            }
        }
        rows
    }

    fn text_row(text: &str, records: Vec<osc1717e::Record>) -> Row {
        let mut row = Row::from(text);
        row.records = records;
        row
    }

    /// Git's own diff, or a renderer passing it through, below `banner` rows of its own.
    fn plain_rows(diff: &[(String, String)], banner: usize) -> Vec<Row> {
        let banner = (0..banner).map(|_| text_row("rendered for you", Vec::new()));
        banner
            .chain(diff.iter().map(|(text, _)| text_row(text, Vec::new())))
            .collect()
    }

    /// A renderer saying in records what each row shows, below `banner` rows of its own.
    fn record_rows(diff: &[(String, String)], banner: usize) -> Vec<Row> {
        let banner = (0..banner).map(|_| text_row("rendered for you", Vec::new()));
        banner
            .chain(diff.iter().map(|(text, payload)| {
                text_row(text, osc1717e::parse(payload).into_iter().collect())
            }))
            .collect()
    }

    fn row_text(app: &App, row: usize) -> Option<String> {
        let main = app.main.shown.as_ref()?;
        Some(main.rows.get(row)?.text.clone())
    }

    fn refresh(app: &mut App) -> DiffRequest {
        render_request(&app.update(Message::Core(Event::Refreshed(Ok(Box::new(
            empty_snapshot(vec![file(b" M", "file1")]),
        ))))))
    }

    fn pending_request(app: &App) -> DiffRequest {
        app.main
            .pending_request()
            .expect("a render under way")
            .clone()
    }

    fn speaking_renderers() -> App {
        app_with_renderers(
            vec![
                diff_renderer("plain", DiffRendererKind::StdinFilter, "cat"),
                diff_renderer("banner", DiffRendererKind::StdinFilter, "cat"),
            ],
            "",
            &[true, true],
        )
    }

    #[test]
    fn keeps_the_line_on_its_screen_row_when_switching_renderers() {
        let mut app = speaking_renderers();
        let diff = forty_hunks(&[]);
        let shown = pending_request(&app);
        rendered(&mut app, &shown, 0, plain_rows(&diff, 0), true);
        app.main.offset = 100;
        let middle = 100 + app.page(PaneId::Main) / 2;
        let line = row_text(&app, middle);

        let banner = render_request(&key(&mut app, "|"));
        rendered(&mut app, &banner, 0, plain_rows(&diff, 3), true);
        // The banner pushed the whole diff three rows down, and the view came along.
        assert_eq!(app.main.offset, 103);
        assert_eq!(row_text(&app, middle + 3), line);

        let plain = render_request(&key(&mut app, "|"));
        rendered(&mut app, &plain, 0, plain_rows(&diff, 0), true);
        assert_eq!(app.main.offset, 100);
    }

    #[test]
    fn keeps_the_offset_when_the_rendering_cant_be_read() {
        let mut app = speaking_renderers();
        let diff = forty_hunks(&[]);
        let shown = pending_request(&app);
        rendered(&mut app, &shown, 0, plain_rows(&diff, 0), true);
        app.main.offset = 100;
        let mangled: Vec<(String, String)> = diff
            .iter()
            .map(|(text, record)| (format!("| {text}"), record.clone()))
            .collect();
        let opaque = render_request(&key(&mut app, "|"));
        rendered(&mut app, &opaque, 0, plain_rows(&mangled, 0), true);
        // Nothing in it can be matched with what was on screen, but the offset is still nearer
        // than the top.
        assert_eq!(app.main.offset, 100);
    }

    #[test]
    fn stays_on_the_line_when_rows_above_it_go() {
        let (mut app, effects) = app_with(vec![file(b" M", "file1")]);
        let diff = forty_hunks(&[]);
        rendered(
            &mut app,
            &render_request(&effects),
            0,
            plain_rows(&diff, 0),
            true,
        );
        app.main.offset = 100;
        let middle = 100 + app.page(PaneId::Main) / 2;
        let line = row_text(&app, middle);
        // The first hunk was staged elsewhere.
        let again = refresh(&mut app);
        rendered(&mut app, &again, 0, plain_rows(&forty_hunks(&[0]), 0), true);
        assert_eq!(app.main.offset, 91);
        assert_eq!(row_text(&app, middle - 9), line);
    }

    #[test]
    fn lands_on_the_nearest_line_left_when_its_own_goes() {
        let (mut app, effects) = app_with(vec![file(b" M", "file1")]);
        let diff = forty_hunks(&[]);
        rendered(
            &mut app,
            &render_request(&effects),
            0,
            plain_rows(&diff, 0),
            true,
        );
        // The middle row is hunk 10's deletion, on rows 94 to 102.
        let offset = 98 - app.page(PaneId::Main) / 2;
        app.main.offset = offset;
        assert_eq!(row_text(&app, 98).as_deref(), Some("-line105"));
        let again = refresh(&mut app);
        rendered(
            &mut app,
            &again,
            0,
            plain_rows(&forty_hunks(&[10]), 0),
            true,
        );
        // Hunk 11's header, 5 rows below, is as near as hunk 9's last row, 5 above, and below
        // wins the tie. It moved up to where hunk 10 began, and is kept on its screen row.
        assert_eq!(app.main.offset, offset - 9);
        assert_eq!(row_text(&app, 94).as_deref(), Some("@@ -112,7 +112,7 @@"));
    }

    /// Switches from a renderer stating its rows to one putting `banner` rows above them, at
    /// offset 100, giving the re-render's request, the rows it was asked for, and its rows.
    fn switch_to_banner(banner: usize) -> (App, DiffRequest, usize, Vec<Row>) {
        let mut app = speaking_renderers();
        let diff = forty_hunks(&[]);
        let shown = pending_request(&app);
        rendered(&mut app, &shown, 0, record_rows(&diff, 0), true);
        app.main.offset = 100;
        let effects = key(&mut app, "|");
        let Some(Effect::Render {
            request,
            rows_wanted,
            ..
        }) = effects
            .iter()
            .find(|effect| matches!(effect, Effect::Render { .. }))
        else {
            panic!("expected a render, got {effects:?}");
        };
        let (request, rows_wanted) = (request.clone(), *rows_wanted);
        assert_eq!(rows_wanted, 100 + 2 * app.page(PaneId::Main));
        (app, request, rows_wanted, record_rows(&diff, banner))
    }

    fn read(
        app: &mut App,
        request: &DiffRequest,
        rows: &[Row],
        from: usize,
        to: usize,
    ) -> Vec<Effect> {
        app.update(Message::Rendered {
            pane: PaneId::Main,
            request: request.clone(),
            update: Ok(Update {
                from,
                rows: rows[from..to].to_vec(),
                images: Vec::new(),
                done: false,
            }),
        })
    }

    #[test]
    fn reads_on_until_the_line_arrives() {
        let page = speaking_renderers().page(PaneId::Main);
        // The line in the middle of the view is pushed past the rows asked for.
        let (mut app, banner, wanted, rows) = switch_to_banner(2 * page);
        assert_eq!(
            read(&mut app, &banner, &rows, 0, wanted),
            [Effect::ReadRender {
                pane: PaneId::Main,
                rows: 2 * wanted
            }]
        );
        assert_eq!(app.main.offset, 100, "still showing the previous rendering");
        assert!(app.main.pending_request().is_some());
        assert_eq!(read(&mut app, &banner, &rows, wanted, 2 * wanted), []);
        assert!(
            app.main.pending_request().is_none(),
            "shown before the render is done"
        );
        assert_eq!(app.main.offset, 100 + 2 * page);
    }

    #[test]
    fn reads_on_until_a_screenful_below_the_line_arrives() {
        let page = speaking_renderers().page(PaneId::Main);
        let (mut app, banner, wanted, rows) = switch_to_banner(page);
        let line = 100 + page / 2 + page;
        assert!(line < wanted && wanted < line + page);
        assert_eq!(
            read(&mut app, &banner, &rows, 0, wanted),
            [Effect::ReadRender {
                pane: PaneId::Main,
                rows: line + page
            }]
        );
        assert!(app.main.pending_request().is_some());
        let effects = read(&mut app, &banner, &rows, wanted, line + page);
        assert!(
            app.main.pending_request().is_none(),
            "shown before the render is done"
        );
        assert_eq!(app.main.offset, 100 + page);
        // And reads on ahead of the view, as scrolling there would.
        assert_eq!(
            effects,
            [Effect::ReadRender {
                pane: PaneId::Main,
                rows: 100 + 4 * page
            }]
        );
    }

    /// The request of the render the effects start into `pane`.
    fn render_into(effects: &[Effect], pane: PaneId) -> DiffRequest {
        effects
            .iter()
            .find_map(|effect| match effect {
                Effect::Render {
                    pane: into,
                    request,
                    ..
                } if *into == pane => Some(request.clone()),
                _ => None,
            })
            .unwrap_or_else(|| panic!("expected a render into {pane:?}, got {effects:?}"))
    }

    fn snapshot(app: &mut App, files: Vec<File>) -> Vec<Effect> {
        app.update(Message::Core(Event::Refreshed(Ok(Box::new(
            empty_snapshot(files),
        )))))
    }

    #[test]
    fn shows_the_staged_side_below_the_unstaged_one() {
        let (app, effects) = app_with(vec![file(b"MM", "a")]);
        assert_eq!(
            side_of(&render_into(&effects, PaneId::Main)),
            DiffSide::Unstaged
        );
        assert_eq!(
            side_of(&render_into(&effects, PaneId::Secondary)),
            DiffSide::Staged
        );
        let (Some(main), Some(secondary)) = (
            app.pane_area(PaneId::Main),
            app.pane_area(PaneId::Secondary),
        ) else {
            panic!("both panes are shown");
        };
        assert_eq!(main.bottom(), secondary.y);
        assert_eq!(secondary.bottom(), app.areas().main.bottom());
    }

    #[test]
    fn shows_a_staged_only_file_in_the_staged_pane_alone() {
        let (app, effects) = app_with(vec![file(b"M ", "a")]);
        assert_eq!(renders(&effects), [diff_request("a", DiffSide::Staged)]);
        render_into(&effects, PaneId::Secondary);
        assert_eq!(app.pane_area(PaneId::Main), None);
        assert_eq!(app.pane_area(PaneId::Secondary), Some(app.areas().main));
    }

    #[test]
    fn scrolls_the_staged_pane_shown_alone_from_the_files() {
        let (mut app, effects) = app_with(vec![file(b"M ", "a")]);
        let staged = render_into(&effects, PaneId::Secondary);
        rendered(&mut app, &staged, 0, rows(200, "staged"), true);
        key(&mut app, "<pgdown>");
        assert_eq!((app.main.offset, app.secondary.offset), (0, 2));
    }

    #[test]
    fn fits_the_staged_pane_to_its_content() {
        let (mut app, effects) = app_with(vec![file(b"MM", "a")]);
        let section = app.areas().main;
        let half = section.height / 2;
        let staged = render_into(&effects, PaneId::Secondary);
        let height = |app: &App| app.pane_area(PaneId::Secondary).map(|area| area.height);
        assert_eq!(height(&app), Some(half), "nothing shown yet");
        rendered(&mut app, &staged, 0, rows(3, "staged"), false);
        assert_eq!(height(&app), Some(half), "more may come");
        rendered(&mut app, &staged, 3, Vec::new(), true);
        assert_eq!(height(&app), Some(5), "3 rows and the frame");
        let again = render_into(
            &snapshot(&mut app, vec![file(b"MM", "a")]),
            PaneId::Secondary,
        );
        assert_eq!(height(&app), Some(5), "kept while it renders again");
        rendered(&mut app, &again, 0, rows(200, "staged"), true);
        assert_eq!(height(&app), Some(half), "too much to fit in half");
    }

    /// The heights of the unstaged and staged panes.
    fn pane_heights(app: &App) -> (Option<u16>, Option<u16>) {
        let height = |pane| app.pane_area(pane).map(|area| area.height);
        (height(PaneId::Main), height(PaneId::Secondary))
    }

    /// A file with both sides, each rendered `rows` long, in `config`'s app.
    fn rendered_both_sides(config: Config, rows_each: usize) -> App {
        let mut app = configured_app(config);
        let effects = snapshot(&mut app, vec![file(b"MM", "a")]);
        for pane in PaneId::ALL {
            rendered(
                &mut app,
                &render_into(&effects, pane),
                0,
                rows(rows_each, "row"),
                true,
            );
        }
        app
    }

    #[test]
    fn grows_the_focused_one_of_two_stacked_panes() {
        let mut app = rendered_both_sides(Config::default(), 200);
        assert_eq!(app.areas().main.height, 29);
        assert_eq!(
            pane_heights(&app),
            (Some(15), Some(14)),
            "halves while neither has focus"
        );
        key(&mut app, "0");
        assert_eq!(pane_heights(&app), (Some(19), Some(10)));
        key(&mut app, "<tab>");
        assert_eq!(pane_heights(&app), (Some(10), Some(19)));
        key(&mut app, "<esc>");
        assert_eq!(pane_heights(&app), (Some(15), Some(14)));
    }

    #[test]
    fn fits_the_staged_pane_to_its_share_of_the_height() {
        // 13 rows framed: less than its half of 14, but more than its third of 10.
        let mut app = rendered_both_sides(Config::default(), 11);
        assert_eq!(pane_heights(&app).1, Some(13));
        key(&mut app, "0");
        assert_eq!(pane_heights(&app).1, Some(10), "too much for its third");
        key(&mut app, "<tab>");
        assert_eq!(pane_heights(&app).1, Some(13), "focused, and still fitted");
    }

    #[test]
    fn keeps_halves_when_focus_doesnt_expand_a_pane() {
        let mut config = Config::default();
        config.gui.expand_focused_main_pane = false;
        let mut app = rendered_both_sides(config, 200);
        key(&mut app, "0");
        assert_eq!(pane_heights(&app), (Some(15), Some(14)));
    }

    #[test]
    fn keeps_halves_side_by_side() {
        let mut config = Config::default();
        config.gui.main_panel_split_mode = MainPanelSplitMode::Horizontal;
        let mut app = rendered_both_sides(config, 200);
        let before = (
            app.pane_area(PaneId::Main),
            app.pane_area(PaneId::Secondary),
        );
        key(&mut app, "0");
        assert_eq!(
            (
                app.pane_area(PaneId::Main),
                app.pane_area(PaneId::Secondary)
            ),
            before
        );
    }

    #[test]
    fn reads_further_into_a_pane_that_grows_with_focus() {
        let mut app = configured_app(Config::default());
        let effects = snapshot(&mut app, vec![file(b"MM", "a")]);
        let staged = render_into(&effects, PaneId::Secondary);
        key(&mut app, "0");
        let third = app.page(PaneId::Secondary);
        rendered(&mut app, &staged, 0, rows(2 * third + 1, "staged"), false);
        let effects = key(&mut app, "<tab>");
        let page = app.page(PaneId::Secondary);
        assert!(page > third);
        assert!(
            effects.contains(&Effect::ReadRender {
                pane: PaneId::Secondary,
                rows: 3 * page
            }),
            "got {effects:?}"
        );
    }

    #[test]
    fn cycles_the_screen_mode() {
        let mut app = empty_app();
        assert_eq!(app.screen_mode, ScreenMode::Normal);
        key(&mut app, "+");
        assert_eq!(app.screen_mode, ScreenMode::Half);
        key(&mut app, "+");
        assert_eq!(app.screen_mode, ScreenMode::Full);
        key(&mut app, "+");
        assert_eq!(app.screen_mode, ScreenMode::Normal);
        key(&mut app, "_");
        assert_eq!(app.screen_mode, ScreenMode::Full);
    }

    #[test]
    fn starts_in_the_configured_screen_mode() {
        let mut config = Config::default();
        config.gui.screen_mode = ScreenMode::Full;
        assert_eq!(configured_app(config).screen_mode, ScreenMode::Full);
    }

    /// The width and height of each side panel, and of the main window.
    fn sizes(app: &App) -> ([(u16, u16); 5], (u16, u16)) {
        let areas = app.areas();
        let size = |area: Rect| (area.width, area.height);
        (
            Panel::ALL.map(|panel| size(areas.panel(panel))),
            size(areas.main),
        )
    }

    #[test]
    fn enlarges_the_focused_side_panel() {
        let mut app = empty_app();
        assert_eq!(app.focused, Panel::Files);
        let hidden = (60, 0);
        key(&mut app, "+");
        let (panels, main) = sizes(&app);
        assert_eq!(panels, [hidden, (60, 39), hidden, hidden, hidden]);
        assert_eq!(main.0, 60, "half the width");
        key(&mut app, "+");
        let (panels, main) = sizes(&app);
        assert_eq!(panels[Panel::Files.index()], (120, 39));
        assert_eq!(main.0, 0, "the whole screen");
        key(&mut app, "+");
        let (panels, main) = sizes(&app);
        assert_eq!(panels[Panel::Files.index()].0, 40, "back to normal");
        assert_eq!(main.0, 80);
    }

    #[test]
    fn puts_the_enlarged_side_panel_on_top_when_asked_to() {
        let mut config = Config::default();
        config.gui.enlarged_side_view_location = EnlargedSideViewLocation::Top;
        let mut app = configured_app(config);
        key(&mut app, "+");
        let areas = app.areas();
        assert_eq!(areas.panel(Panel::Files), Rect::new(0, 0, 120, 13));
        assert_eq!((areas.main.y, areas.main.width), (13, 120));
    }

    #[test]
    fn enlarges_the_focused_diff() {
        let mut app = rendered_both_sides(Config::default(), 200);
        key(&mut app, "0");
        key(&mut app, "+");
        let (panels, main) = sizes(&app);
        assert!(panels.iter().all(|&(width, _)| width == 0), "{panels:?}");
        assert_eq!(main.0, 120);
        assert!(
            app.pane_area(PaneId::Main).is_some() && app.pane_area(PaneId::Secondary).is_some(),
            "both panes in half"
        );
        key(&mut app, "+");
        let section = Some(app.areas().main);
        assert_eq!(
            (
                app.pane_area(PaneId::Main),
                app.pane_area(PaneId::Secondary)
            ),
            (section, None),
            "the focused pane alone in full"
        );
        key(&mut app, "<tab>");
        assert_eq!(
            (
                app.pane_area(PaneId::Main),
                app.pane_area(PaneId::Secondary)
            ),
            (None, section)
        );
    }

    #[test]
    fn keeps_the_focused_command_log_in_view() {
        let mut config = Config::default();
        config.gui.screen_mode = ScreenMode::Full;
        let mut app = configured_app(config);
        app.command_log.focused = true;
        let extras = app.areas().extras.map(|area| area.width);
        assert_eq!(extras, Some(120), "the main window, with the log in it");
    }

    #[test]
    fn renders_the_diff_again_as_focus_moves_the_windows() {
        let mut config = Config::default();
        config.gui.screen_mode = ScreenMode::Half;
        let mut app = configured_app(config);
        snapshot(&mut app, vec![file(b" M", "a")]);
        key(&mut app, "@");
        let effects = key(&mut app, "f");
        assert!(app.command_log.focused);
        assert_eq!(renders(&effects), [], "the log hides the diff");
        let effects = key(&mut app, "<esc>");
        assert_eq!(renders(&effects), [], "back to the width it was");

        key(&mut app, "0");
        key(&mut app, "@");
        key(&mut app, "f");
        let effects = key(&mut app, "<esc>");
        let width = app
            .pane_area(PaneId::Main)
            .map(|area| view::inner(area).width);
        assert_eq!(width, Some(58), "beside the files again");
        assert_eq!(Some(render_into(&effects, PaneId::Main).columns), width);
    }

    #[test]
    fn renders_the_diff_again_at_its_new_width() {
        let (mut app, _) = app_with(vec![file(b"MM", "a")]);
        let effects = key(&mut app, "+");
        let width = app
            .pane_area(PaneId::Main)
            .map(|area| view::inner(area).width);
        assert_eq!(Some(render_into(&effects, PaneId::Main).columns), width);
    }

    #[test]
    fn splits_a_diff_with_one_side_when_asked_to() {
        let mut config = Config::default();
        config.gui.split_diff = SplitDiff::Always;
        let mut app = configured_app(config);
        let effects = snapshot(&mut app, vec![file(b" M", "a")]);
        let staged = render_into(&effects, PaneId::Secondary);
        rendered(&mut app, &staged, 0, Vec::new(), true);
        assert_eq!(
            app.pane_area(PaneId::Secondary).map(|area| area.height),
            Some(3),
            "an empty side fits a row and the frame"
        );
    }

    #[test]
    fn tab_switches_between_the_shown_panes() {
        let (mut app, _) = app_with(vec![file(b"MM", "a")]);
        key(&mut app, "0");
        assert_eq!((app.main_focused, app.focused_pane), (true, PaneId::Main));
        key(&mut app, "<tab>");
        assert_eq!(app.focused_pane, PaneId::Secondary);
        assert_eq!(app.focused, Panel::Files, "not the next side panel");
        key(&mut app, "<tab>");
        assert_eq!(app.focused_pane, PaneId::Main);
        key(&mut app, "<esc>");
        assert!(!app.main_focused);

        let (mut app, _) = app_with(vec![file(b"M ", "a")]);
        key(&mut app, "0");
        assert_eq!(app.focused_pane, PaneId::Secondary, "the one shown");
        key(&mut app, "<tab>");
        assert_eq!(app.focused_pane, PaneId::Secondary, "no other to go to");
    }

    #[test]
    fn enter_focuses_a_files_diff() {
        let (mut app, _) = app_with(vec![file(b" M", "a")]);
        key(&mut app, "<enter>");
        assert_eq!((app.main_focused, app.focused_pane), (true, PaneId::Main));

        let (mut app, _) = app_with(vec![file(b"M ", "a")]);
        key(&mut app, "<enter>");
        assert_eq!(
            (app.main_focused, app.focused_pane),
            (true, PaneId::Secondary),
            "the one shown"
        );
    }

    #[test]
    fn focus_follows_into_the_pane_left_with_changes() {
        let (mut app, _) = app_with(vec![file(b"MM", "a")]);
        key(&mut app, "0");
        key(&mut app, "<tab>");
        // The staged changes were committed elsewhere.
        snapshot(&mut app, vec![file(b" M", "a")]);
        assert_eq!(app.focused_pane, PaneId::Main);
        assert_eq!(app.pane_area(PaneId::Secondary), None);
    }

    #[test]
    fn focus_leaves_an_always_split_pane_left_empty() {
        let mut config = Config::default();
        config.gui.split_diff = SplitDiff::Always;
        let mut app = configured_app(config);
        snapshot(&mut app, vec![file(b"MM", "a")]);
        key(&mut app, "0");
        key(&mut app, "<tab>");
        snapshot(&mut app, vec![file(b" M", "a")]);
        assert!(app.pane_area(PaneId::Secondary).is_some(), "still shown");
        assert_eq!(app.focused_pane, PaneId::Main);
    }

    #[test]
    fn keeps_an_emptied_pane_empty() {
        let (mut app, effects) = app_with(vec![file(b"MM", "a"), file(b" M", "b")]);
        let staged = render_into(&effects, PaneId::Secondary);
        key(&mut app, "j");
        assert_eq!(
            app.selected_node().map(|node| node.path().to_string()),
            Some("a".into())
        );
        let effects = key(&mut app, "j");
        assert!(
            effects.contains(&Effect::StopRender(PaneId::Secondary)),
            "{effects:?}"
        );
        // The render of a's staged changes was on its way.
        rendered(&mut app, &staged, 0, rows(3, "staged"), true);
        assert!(app.secondary.shown.is_none());
        assert_eq!(app.pane_area(PaneId::Secondary), None);
    }

    #[test]
    fn scrolls_and_focuses_the_pane_under_the_pointer() {
        let (mut app, effects) = app_with(vec![file(b"MM", "a")]);
        let staged = render_into(&effects, PaneId::Secondary);
        rendered(&mut app, &staged, 0, rows(200, "staged"), true);
        let Some(area) = app.pane_area(PaneId::Secondary) else {
            panic!("the staged pane is shown");
        };
        let (column, row) = (area.x + 2, area.y + 2);
        mouse(&mut app, Mouse::ScrollDown, column, row);
        assert_eq!((app.main.offset, app.secondary.offset), (0, 2));
        mouse(&mut app, Mouse::Click, column, row);
        assert_eq!(
            (app.main_focused, app.focused_pane),
            (true, PaneId::Secondary)
        );
    }

    /// An app showing git's diff of `forty_hunks` for a modified file, with `configure`'s config.
    fn diff_app(configure: impl FnOnce(&mut Config)) -> App {
        let mut config = Config::default();
        configure(&mut config);
        let mut app = configured_app(config);
        let effects = snapshot(&mut app, vec![file(b" M", "file1")]);
        let request = render_into(&effects, PaneId::Main);
        rendered(
            &mut app,
            &request,
            0,
            plain_rows(&forty_hunks(&[]), 0),
            true,
        );
        app
    }

    fn selected(app: &App, pane: PaneId) -> Option<(Range<usize>, selection::Mode)> {
        let selection = app.pane(pane).selection?;
        Some((selection.rows(), selection.mode))
    }

    const HUNK: selection::Mode = selection::Mode::Hunk {
        user_enabled: false,
        blocks: Blocks::Hunks,
    };
    const USER_HUNK: selection::Mode = selection::Mode::Hunk {
        user_enabled: true,
        blocks: Blocks::Hunks,
    };
    const LINE: selection::Mode = selection::Mode::Line;

    #[test]
    fn selects_the_first_hunk_on_focusing_and_moves_by_hunk() {
        let mut app = diff_app(|_| {});
        key(&mut app, "0");
        // Hunk 0's deletion and addition, below the header and its context.
        assert_eq!(selected(&app, PaneId::Main), Some((8..10, HUNK)));
        key(&mut app, "j");
        assert_eq!(selected(&app, PaneId::Main), Some((17..19, HUNK)));
        key(&mut app, "<right>");
        assert_eq!(selected(&app, PaneId::Main), Some((26..28, HUNK)));
        key(&mut app, "h");
        key(&mut app, "k");
        assert_eq!(selected(&app, PaneId::Main), Some((8..10, HUNK)));
        key(&mut app, "<esc>");
        assert!(
            !app.main_focused,
            "hunk mode by default takes no escape of its own"
        );
    }

    #[test]
    fn selects_a_change_on_screen_without_scrolling() {
        let mut app = diff_app(|config| config.gui.use_hunk_mode_in_diff_view = false);
        app.main.offset = 100;
        key(&mut app, "0");
        // Hunk 11 starts on row 103; its deletion is the first change on screen.
        assert_eq!(selected(&app, PaneId::Main), Some((107..108, LINE)));
        assert_eq!(app.main.offset, 100);
        key(&mut app, "j");
        assert_eq!(selected(&app, PaneId::Main), Some((108..109, LINE)));
        key(&mut app, "<");
        assert_eq!(
            (selected(&app, PaneId::Main), app.main.offset),
            (Some((0..1, LINE)), 0)
        );
    }

    #[test]
    fn scrolls_the_focused_diff_sideways_until_it_is_left() {
        let mut app = diff_app(|config| config.gui.wrap_lines_in_diff_view = false);
        app.main.shown.as_mut().expect("a diff").rows[0] = Row::from("+".repeat(300).as_str());
        key(&mut app, "L");
        assert_eq!(app.main.left, 0, "from a side panel");
        key(&mut app, "0");
        let third = usize::from(app.diff_area(PaneId::Main).expect("a diff").width) / 3;
        let scrolled = |app: &mut App, expected: usize| {
            key(app, "L");
            key(app, "L");
            assert_eq!(app.main.left, expected);
        };
        scrolled(&mut app, 2 * third);
        key(&mut app, "j");
        key(&mut app, "H");
        assert_eq!(app.main.left, third, "moving the selection keeps it");
        key(&mut app, "H");
        key(&mut app, "H");
        assert_eq!(app.main.left, 0);
        scrolled(&mut app, 2 * third);
        key(&mut app, "<esc>");
        assert_eq!(app.main.left, 0);
    }

    #[test]
    fn keeps_a_diff_scrolled_sideways_where_it_is_rendered_again() {
        let config = |config: &mut Config| config.gui.wrap_lines_in_diff_view = false;
        let long = "+".to_owned() + &"long ".repeat(60);
        for (text, left) in [(long.as_str(), 50), ("+short", 0)] {
            let mut app = diff_app(config);
            key(&mut app, "0");
            app.main.left = 50;
            let effects = key(&mut app, "}");
            rendered(
                &mut app,
                &render_into(&effects, PaneId::Main),
                0,
                text_rows(text),
                true,
            );
            assert_eq!(app.main.left, left);
        }
    }

    #[test]
    fn scrolls_sideways_no_further_than_a_diffs_widest_row() {
        let mut app = diff_app(|config| config.gui.wrap_lines_in_diff_view = false);
        key(&mut app, "0");
        let request = app.main.shown.as_ref().expect("a diff").request.clone();
        let wider = usize::from(request.columns) + 10;
        rendered(&mut app, &request, 0, text_rows(&"+".repeat(wider)), true);
        key(&mut app, "L");
        key(&mut app, "L");
        assert_eq!(app.main.left, 10);
    }

    #[test]
    fn does_not_scroll_a_wrapped_diff_sideways() {
        let mut app = diff_app(|_| {});
        key(&mut app, "0");
        key(&mut app, "L");
        assert_eq!(app.main.left, 0);
    }

    #[test]
    fn opens_a_link_scrolled_sideways() {
        let mut app = diff_app(|config| config.gui.wrap_lines_in_diff_view = false);
        key(&mut app, "0");
        app.main.left = 10;
        let shown = app.main.shown.as_mut().expect("a diff");
        shown.rows[0] = Row::from("0123456789 a link");
        shown.rows[0].link(13..17, "https://example.com");
        let main = view::inner(app.areas().main);
        let open = [Effect::OpenLink("https://example.com".into())];
        for (column, links) in [(2, false), (3, true), (6, true), (7, false)] {
            let effects = mouse(&mut app, Mouse::Click, main.x + column, main.y);
            assert_eq!(effects == open, links, "column {column}");
        }
    }

    #[test]
    fn toggles_hunk_mode_and_escapes_it_first() {
        let mut app = diff_app(|config| config.gui.use_hunk_mode_in_diff_view = false);
        key(&mut app, "0");
        key(&mut app, "a");
        assert_eq!(selected(&app, PaneId::Main), Some((8..10, USER_HUNK)));
        assert_eq!(app.escape_hint(), Some("Select line-by-line"));
        key(&mut app, "<esc>");
        assert_eq!(selected(&app, PaneId::Main), Some((8..9, LINE)));
        assert!(app.main_focused);
        assert_eq!(app.escape_hint(), Some("Exit back to side panel"));
        key(&mut app, "<esc>");
        assert!(!app.main_focused);
    }

    #[test]
    fn selects_ranges() {
        let mut app = diff_app(|config| config.gui.use_hunk_mode_in_diff_view = false);
        key(&mut app, "0");
        key(&mut app, "v");
        key(&mut app, "j");
        key(&mut app, "j");
        assert_eq!(
            selected(&app, PaneId::Main),
            Some((
                8..11,
                selection::Mode::Range {
                    sticky: true,
                    blocks: None,
                }
            ))
        );
        assert_eq!(app.escape_hint(), Some("Dismiss range select"));
        key(&mut app, "v");
        assert_eq!(selected(&app, PaneId::Main), Some((10..11, LINE)));
        key(&mut app, "<shift+up>");
        assert_eq!(
            selected(&app, PaneId::Main),
            Some((
                9..11,
                selection::Mode::Range {
                    sticky: false,
                    blocks: None,
                }
            ))
        );
        key(&mut app, "k");
        assert_eq!(
            selected(&app, PaneId::Main),
            Some((8..9, LINE)),
            "a move ends it"
        );
        key(&mut app, "<shift+down>");
        key(&mut app, "<esc>");
        assert_eq!(selected(&app, PaneId::Main), Some((9..10, LINE)));
        assert!(app.main_focused, "escape ends the range first");
    }

    #[test]
    fn selects_a_line_of_a_file_that_is_one_hunk() {
        let (mut app, effects) = app_with(vec![file(b"A ", "new")]);
        let request = render_into(&effects, PaneId::Secondary);
        let diff = [
            "diff --git a/new b/new",
            "new file mode 100644",
            "--- /dev/null",
            "+++ b/new",
            "@@ -0,0 +1,3 @@",
            "+one",
            "+two",
            "+three",
        ];
        let rows: Vec<Row> = diff.iter().map(|text| text_row(text, Vec::new())).collect();
        rendered(&mut app, &request, 0, rows, true);
        key(&mut app, "0");
        assert_eq!(app.focused_pane, PaneId::Secondary);
        assert_eq!(selected(&app, PaneId::Secondary), Some((5..6, LINE)));
        key(&mut app, "a");
        assert_eq!(selected(&app, PaneId::Secondary), Some((5..8, USER_HUNK)));
    }

    #[test]
    fn selects_nothing_in_a_diff_without_changes() {
        let (mut app, effects) = app_with(vec![file(b"R ", "new")]);
        let request = render_into(&effects, PaneId::Secondary);
        let diff = [
            "diff --git a/old b/new",
            "similarity index 100%",
            "rename from old",
            "rename to new",
        ];
        let rows: Vec<Row> = diff.iter().map(|text| text_row(text, Vec::new())).collect();
        rendered(&mut app, &request, 0, rows, true);
        key(&mut app, "0");
        assert_eq!(selected(&app, PaneId::Secondary), None);
    }

    #[test]
    fn scrolls_a_diff_with_nothing_to_select() {
        let rows = |count: usize| -> Vec<Row> {
            let texts = (0..count).map(|row| format!("row {row}"));
            texts.map(|text| text_row(&text, Vec::new())).collect()
        };
        let mut app = focused_on(rows(100), false);
        let page = app.page(PaneId::Main);
        let offset_after = |app: &mut App, name: &str| {
            key(app, name);
            app.main.offset
        };
        assert_eq!(offset_after(&mut app, "."), page - 1);
        assert_eq!(offset_after(&mut app, ","), 0);
        key(&mut app, ">");
        let request = app.main.shown.as_ref().expect("a diff").request.clone();
        rendered(&mut app, &request, 100, rows(200), true);
        assert_eq!(app.main.offset, 300 - page);
        assert_eq!(offset_after(&mut app, "<"), 0);
        assert_eq!(offset_after(&mut app, ">"), 300 - page);
        assert_eq!(offset_after(&mut app, "."), 300 - page, "no further");

        let mut app = focused_on(rows(5), true);
        assert_eq!(offset_after(&mut app, "."), 0, "it all fits");
    }

    #[test]
    fn goes_to_the_end_of_a_diff_rendered_again_as_it_was_read() {
        let mut app = focused_on(wrapped_rows(&added_prose(100, 0), 40), false);
        key(&mut app, ">");
        let effects = key(&mut app, "}");
        let effects = app.update(Message::Rendered {
            pane: PaneId::Main,
            request: render_into(&effects, PaneId::Main),
            update: Ok(Update {
                from: 0,
                rows: wrapped_rows(&added_prose(100, 0), 40),
                images: Vec::new(),
                done: false,
            }),
        });
        assert!(
            effects.contains(&Effect::ReadRender {
                pane: PaneId::Main,
                rows: usize::MAX
            }),
            "{effects:?}"
        );
    }

    #[test]
    fn scrolling_gives_up_going_to_the_end_of_a_diff_still_read() {
        let rows = |count: usize| -> Vec<Row> { (0..count).map(|_| Row::from("row")).collect() };
        for scroll in ["k", "K", "wheel"] {
            let mut app = focused_on(rows(100), false);
            key(&mut app, ">");
            if scroll == "wheel" {
                let main = app.areas().main;
                mouse(&mut app, Mouse::ScrollUp, main.x + 1, main.y + 1);
            } else {
                key(&mut app, scroll);
            }
            let offset = app.main.offset;
            let request = app.main.shown.as_ref().expect("a diff").request.clone();
            rendered(&mut app, &request, 100, rows(200), true);
            assert_eq!(app.main.offset, offset, "{scroll}");
        }
    }

    #[test]
    fn carries_hunk_mode_the_user_chose_into_the_other_pane() {
        let mut config = Config::default();
        config.gui.use_hunk_mode_in_diff_view = false;
        let mut app = configured_app(config);
        let effects = snapshot(&mut app, vec![file(b"MM", "file1")]);
        let diff = plain_rows(&forty_hunks(&[]), 0);
        for pane in PaneId::ALL {
            rendered(
                &mut app,
                &render_into(&effects, pane),
                0,
                diff.clone(),
                true,
            );
        }
        key(&mut app, "0");
        key(&mut app, "<tab>");
        assert_eq!(
            selected(&app, PaneId::Secondary).map(|(_, mode)| mode),
            Some(LINE)
        );
        key(&mut app, "a");
        key(&mut app, "<tab>");
        assert_eq!(
            selected(&app, PaneId::Main).map(|(_, mode)| mode),
            Some(USER_HUNK)
        );
    }

    #[test]
    fn clicks_and_drags_select() {
        let mut app = diff_app(|_| {});
        let Some(area) = app.pane_area(PaneId::Main) else {
            panic!("the main pane is shown");
        };
        let inner = view::inner(area);
        let at = |row: u16| (inner.x + 1, inner.y + row);
        let (column, row) = at(18);
        mouse(&mut app, Mouse::Click, column, row);
        assert!(app.main_focused);
        assert_eq!(
            selected(&app, PaneId::Main),
            Some((17..19, HUNK)),
            "its hunk"
        );
        mouse(&mut app, Mouse::Click, column, row);
        assert_eq!(
            selected(&app, PaneId::Main),
            Some((18..19, LINE)),
            "within it, the row"
        );
        let (column, row) = at(21);
        mouse(&mut app, Mouse::Drag, column, row);
        assert_eq!(
            selected(&app, PaneId::Main),
            Some((
                18..22,
                selection::Mode::Range {
                    sticky: false,
                    blocks: None,
                }
            ))
        );
    }

    #[test]
    fn scrolls_while_dragging_a_range_past_a_panes_edge() {
        let mut app = diff_app(|_| {});
        let Some(area) = app.pane_area(PaneId::Main) else {
            panic!("the main pane is shown");
        };
        let inner = view::inner(area);
        let page = app.page(PaneId::Main);
        mouse(&mut app, Mouse::Click, inner.x + 1, inner.y + 6);
        let effects = mouse(&mut app, Mouse::Drag, inner.x + 1, inner.bottom());
        let Some(&Effect::Autoscroll(tick)) = effects.first() else {
            panic!("expected scrolling to be scheduled, got {effects:?}");
        };
        assert_eq!(
            selected(&app, PaneId::Main).map(|(rows, _)| rows),
            Some(6..page),
            "to the last row in view"
        );
        let next = app.update(Message::Autoscroll(tick.generation));
        assert_eq!(app.main.offset, 1);
        assert_eq!(
            selected(&app, PaneId::Main).map(|(rows, _)| rows),
            Some(6..page + 1),
            "anchored where the drag started"
        );
        let Some(&Effect::Autoscroll(next)) = next.first() else {
            panic!("expected it to carry on, got {next:?}");
        };
        mouse(&mut app, Mouse::Release, inner.x + 1, inner.bottom());
        assert_eq!(app.update(Message::Autoscroll(next.generation)), []);
        assert_eq!(app.main.offset, 1, "released, it stops");
    }

    #[test]
    fn goes_to_the_bottom_once_the_rest_is_read() {
        let (mut app, effects) = app_with(vec![file(b" M", "file1")]);
        let request = render_into(&effects, PaneId::Main);
        let rows = plain_rows(&forty_hunks(&[]), 0);
        rendered(&mut app, &request, 0, rows[..100].to_vec(), false);
        // Focusing renders it again, as the renderer may change.
        let request = render_into(&key(&mut app, "0"), PaneId::Main);
        rendered(&mut app, &request, 0, rows[..100].to_vec(), false);
        let effects = key(&mut app, ">");
        assert!(effects.contains(&Effect::ReadRender {
            pane: PaneId::Main,
            rows: usize::MAX
        }));
        rendered(&mut app, &request, 100, rows[100..].to_vec(), true);
        let last = rows.len() - 1;
        assert_eq!(selected(&app, PaneId::Main), Some((last..last + 1, LINE)));
        assert!(app.main.offset + app.page(PaneId::Main) > last, "in view");
    }

    /// The main pane focused on `diff` when only its first 100 rows are read.
    fn focused_when_partly_read(diff: &[Row]) -> (App, DiffRequest, Vec<Effect>) {
        let (mut app, effects) = app_with(vec![file(b" M", "file1")]);
        let request = render_into(&effects, PaneId::Main);
        rendered(&mut app, &request, 0, diff[..100].to_vec(), false);
        let request = render_into(&key(&mut app, "0"), PaneId::Main);
        let effects = app.update(Message::Rendered {
            pane: PaneId::Main,
            request: request.clone(),
            update: Ok(Update {
                from: 0,
                rows: diff[..100].to_vec(),
                images: Vec::new(),
                done: false,
            }),
        });
        (app, request, effects)
    }

    /// A diff of `file1` under the hunk header `hunk`, adding 300 lines, with `after` below them.
    fn long_hunk(hunk: &str, after: &str) -> Vec<Row> {
        let mut diff = String::from("diff --git a/file1 b/file1\n--- a/file1\n+++ b/file1\n");
        diff.push_str(hunk);
        diff.push_str(&"+line\n".repeat(300));
        diff.push_str(after);
        text_rows(&diff)
    }

    #[test]
    fn selects_the_rest_of_a_hunk_once_it_is_read() {
        let diff = long_hunk("@@ -1 +1,301 @@\n", " after\n");
        let (mut app, request, effects) = focused_when_partly_read(&diff);
        assert_eq!(selected(&app, PaneId::Main), Some((4..100, HUNK)));
        assert!(
            effects.contains(&Effect::ReadRender {
                pane: PaneId::Main,
                rows: 200
            }),
            "reads on to its end: {effects:?}"
        );
        key(&mut app, "<space>");
        assert_eq!(
            app.notice.take().as_deref(),
            Some("The selected lines are still being read"),
            "rather than staging a part"
        );
        rendered(&mut app, &request, 100, diff[100..200].to_vec(), false);
        assert_eq!(selected(&app, PaneId::Main), Some((4..200, HUNK)));
        rendered(&mut app, &request, 200, diff[200..].to_vec(), true);
        assert_eq!(selected(&app, PaneId::Main), Some((4..304, HUNK)));
        assert!(!key(&mut app, "<space>").is_empty());
        assert_eq!(app.notice, None);
    }

    #[test]
    fn selects_a_line_once_a_long_hunk_is_the_whole_file() {
        let diff = long_hunk("@@ -0,0 +1,300 @@\n", "");
        let (mut app, request, _) = focused_when_partly_read(&diff);
        rendered(&mut app, &request, 100, diff[100..].to_vec(), true);
        assert_eq!(selected(&app, PaneId::Main), Some((4..5, LINE)));
    }

    #[test]
    fn reads_through_a_hunk_taller_than_the_pane_before_leaving_it() {
        let (mut app, effects) = app_with(vec![file(b" M", "file1")]);
        let mut diff = String::from("diff --git a/file1 b/file1\n--- a/file1\n+++ b/file1\n");
        for start in [1, 102, 203] {
            diff.push_str(&format!("@@ -{start} +{start},101 @@\n"));
            diff.push_str(&"+line\n".repeat(100));
            diff.push_str(" after\n");
        }
        let diff = text_rows(&diff);
        let request = render_into(&effects, PaneId::Main);
        rendered(&mut app, &request, 0, diff.clone(), true);
        let request = render_into(&key(&mut app, "0"), PaneId::Main);
        rendered(&mut app, &request, 0, diff, true);
        let page = app.page(PaneId::Main);
        let (first, second) = (4..104, 106..206);
        assert_eq!(selected(&app, PaneId::Main), Some((first.clone(), HUNK)));

        let mut presses = 0;
        while app.main.offset + page < first.end {
            let before = app.main.offset;
            key(&mut app, "j");
            assert_eq!(selected(&app, PaneId::Main), Some((first.clone(), HUNK)));
            assert!((before + 1..=before + page / 2).contains(&app.main.offset));
            presses += 1;
        }
        assert!(presses > 1);
        assert_eq!(app.main.offset + page, first.end, "no further than its end");
        key(&mut app, "j");
        assert_eq!(selected(&app, PaneId::Main), Some((second.clone(), HUNK)));
        assert_eq!(app.main.offset, second.start, "from its start");

        key(&mut app, "k");
        assert_eq!(selected(&app, PaneId::Main), Some((first.clone(), HUNK)));
        assert_eq!(app.main.offset + page, first.end, "from its end");
        for _ in 0..presses {
            key(&mut app, "k");
        }
        assert_eq!(app.main.offset, first.start);

        key(&mut app, "l");
        assert_eq!(
            selected(&app, PaneId::Main),
            Some((second, HUNK)),
            "going by hunk leaves it at once"
        );
        app.main.offset = 0;
        key(&mut app, "j");
        assert_eq!(
            selected(&app, PaneId::Main),
            Some((208..308, HUNK)),
            "with nothing of it in view, there is nothing to read on from"
        );
    }

    #[test]
    fn stays_at_the_end_of_a_tall_hunk_with_none_after_it() {
        let (mut app, effects) = app_with(vec![file(b" M", "file1")]);
        let mut diff = String::from("diff --git a/file1 b/file1\n--- a/file1\n+++ b/file1\n");
        diff.push_str("@@ -1 +1,101 @@\n");
        diff.push_str(&"+line\n".repeat(100));
        diff.push_str(" after\n");
        let diff = text_rows(&diff);
        let request = render_into(&effects, PaneId::Main);
        rendered(&mut app, &request, 0, diff.clone(), true);
        let request = render_into(&key(&mut app, "0"), PaneId::Main);
        rendered(&mut app, &request, 0, diff, true);
        let page = app.page(PaneId::Main);
        let hunk = 4..104;

        app.main.offset = hunk.end - page;
        key(&mut app, "j");
        assert_eq!(app.main.offset, hunk.end - page, "at its end");
        app.main.offset = hunk.end - 1;
        key(&mut app, "j");
        assert_eq!(app.main.offset, hunk.end - 1, "scrolled past its end");
        app.main.offset = 0;
        key(&mut app, "k");
        assert_eq!(app.main.offset, 0, "with the header above it in view");
        app.main.offset = hunk.end;
        key(&mut app, "j");
        assert_eq!(app.main.offset, hunk.start, "back to it from out of view");
        assert_eq!(selected(&app, PaneId::Main), Some((hunk, HUNK)));
    }

    /// `speaking_renderers` showing `forty_hunks` with the main pane focused.
    fn focused_renderers(configure: impl FnOnce(&mut App)) -> App {
        let mut app = speaking_renderers();
        configure(&mut app);
        let diff = forty_hunks(&[]);
        let shown = pending_request(&app);
        rendered(&mut app, &shown, 0, plain_rows(&diff, 0), true);
        let again = render_into(&key(&mut app, "0"), PaneId::Main);
        rendered(&mut app, &again, 0, plain_rows(&diff, 0), true);
        app
    }

    /// Switches to the renderer putting 3 rows above the diff.
    fn show_banner(app: &mut App) {
        let banner = render_into(&key(app, "|"), PaneId::Main);
        rendered(app, &banner, 0, plain_rows(&forty_hunks(&[]), 3), true);
    }

    #[test]
    fn keeps_the_selection_on_its_lines_when_switching_renderers() {
        let mut app = focused_renderers(|_| {});
        for _ in 0..3 {
            key(&mut app, "l");
        }
        assert_eq!(selected(&app, PaneId::Main), Some((35..37, HUNK)));
        let offset = app.main.offset;
        show_banner(&mut app);
        assert_eq!(selected(&app, PaneId::Main), Some((38..40, HUNK)));
        assert_eq!(app.main.offset, offset + 3);
    }

    #[test]
    fn keeps_the_selection_on_a_span_s_line_when_switching_renderers() {
        let id = "file1::fn::f";
        let header = format!("1;s;;{id};file1");
        let unit = format!("1;s;1;{id};file1");
        let spans = || {
            rows_with_records(&[
                ("FILE file1", &["1;f;;;file1"]),
                ("ENTITY f", &[&header, "1;e;3-3;3-3;file1"]),
                ("  fn f() {", &[&header, "1;c;2;2;file1"]),
                ("~ THREE", &[&unit, "1;e;3-3;3-3;file1"]),
                ("  }", &[&header, "1;c;4;4;file1"]),
            ])
        };
        let lines = || {
            rows_with_records(&[
                ("FILE file1", &["1;f;;;file1"]),
                (" fn f() {", &["1;c;2;2;file1"]),
                ("-three", &["1;d;3;3;file1"]),
                ("+THREE", &["1;a;3;;file1"]),
                (" }", &["1;c;4;4;file1"]),
            ])
        };
        let mut app = speaking_renderers();
        let shown = pending_request(&app);
        rendered(&mut app, &shown, 0, spans(), true);
        let again = render_into(&key(&mut app, "0"), PaneId::Main);
        rendered(&mut app, &again, 0, spans(), true);
        app.main.selection = Some(Selection::line(3));
        let cursor = |app: &App| app.main.selection.map(|selection| selection.cursor);

        let other = render_into(&key(&mut app, "|"), PaneId::Main);
        rendered(&mut app, &other, 0, lines(), true);
        assert_eq!(cursor(&app), Some(3), "on the line the span stands for");

        let back = render_into(&key(&mut app, "|"), PaneId::Main);
        rendered(&mut app, &back, 0, spans(), true);
        assert_eq!(cursor(&app), Some(3), "on the unit rather than the header");
    }

    #[test]
    fn keeps_a_selection_off_screen_on_its_line_without_following_it() {
        let mut app = focused_renderers(|_| {});
        key(&mut app, "a");
        assert_eq!(selected(&app, PaneId::Main), Some((8..9, LINE)));
        app.main.offset = 100;
        show_banner(&mut app);
        assert_eq!(app.main.offset, 103, "the middle row kept its place");
        assert_eq!(selected(&app, PaneId::Main), Some((11..12, LINE)));
    }

    #[test]
    fn keeps_the_view_by_the_end_of_a_range_on_screen() {
        let mut app = focused_renderers(|_| {});
        key(&mut app, "a");
        key(&mut app, "v");
        for _ in 0..12 {
            key(&mut app, "l");
        }
        let sticky = selection::Mode::Range {
            sticky: true,
            blocks: None,
        };
        assert_eq!(selected(&app, PaneId::Main), Some((8..117, sticky)));
        // The cursor, at the range's lower end, is off screen and its upper end on it.
        app.main.offset = 0;
        show_banner(&mut app);
        assert_eq!(app.main.offset, 3, "by the upper end");
        assert_eq!(selected(&app, PaneId::Main), Some((11..120, sticky)));
    }

    #[test]
    fn a_range_whose_far_end_goes_becomes_a_line() {
        let (mut app, effects) = app_with(vec![file(b" M", "file1")]);
        let request = render_into(&effects, PaneId::Main);
        rendered(
            &mut app,
            &request,
            0,
            plain_rows(&forty_hunks(&[]), 0),
            true,
        );
        let request = render_into(&key(&mut app, "0"), PaneId::Main);
        rendered(
            &mut app,
            &request,
            0,
            plain_rows(&forty_hunks(&[]), 0),
            true,
        );
        key(&mut app, "a");
        key(&mut app, "v");
        key(&mut app, "l");
        key(&mut app, "j");
        assert_eq!(
            selected(&app, PaneId::Main),
            Some((
                8..19,
                selection::Mode::Range {
                    sticky: true,
                    blocks: None,
                }
            ))
        );
        // Hunk 0, where the range began, was staged elsewhere.
        let again = refresh(&mut app);
        rendered(&mut app, &again, 0, plain_rows(&forty_hunks(&[0]), 0), true);
        assert_eq!(selected(&app, PaneId::Main), Some((9..10, LINE)));
    }

    #[test]
    fn keeps_the_staged_panes_selection_too() {
        let (mut app, effects) = app_with(vec![file(b"MM", "file1")]);
        for pane in PaneId::ALL {
            let diff = plain_rows(&forty_hunks(&[]), 0);
            rendered(&mut app, &render_into(&effects, pane), 0, diff, true);
        }
        let effects = key(&mut app, "0");
        for pane in PaneId::ALL {
            let diff = plain_rows(&forty_hunks(&[]), 0);
            rendered(&mut app, &render_into(&effects, pane), 0, diff, true);
        }
        key(&mut app, "<tab>");
        key(&mut app, "j");
        assert_eq!(selected(&app, PaneId::Secondary), Some((17..19, HUNK)));
        let effects = snapshot(&mut app, vec![file(b"MM", "file1")]);
        let staged = render_into(&effects, PaneId::Secondary);
        rendered(
            &mut app,
            &staged,
            0,
            plain_rows(&forty_hunks(&[0]), 0),
            true,
        );
        assert_eq!(selected(&app, PaneId::Secondary), Some((8..10, HUNK)));
    }

    fn text_rows(text: &str) -> Vec<Row> {
        text.lines()
            .map(|line| text_row(line, Vec::new()))
            .collect()
    }

    const TWO_ADDITIONS_AND_A_CHANGE: &str = "\
diff --git a/file1 b/file1
index 1111111..2222222 100644
--- a/file1
+++ b/file1
@@ -1,4 +1,6 @@
 one
+ADD1
+ADD2
 two
 three
 four
@@ -7,4 +9,4 @@
 seven
 eight
-nine
+NINE
 ten
";

    /// Staging the change the focused pane has selected, then showing the diffs it leaves.
    fn stage_and_render(app: &mut App, files: Vec<File>, diffs: &[(PaneId, &str)]) -> Vec<Effect> {
        let effects = key(app, "<space>");
        assert_eq!(app.update(Message::Core(Event::Staged(Ok(Vec::new())))), []);
        let renders = snapshot(app, files);
        for (pane, diff) in diffs {
            rendered(app, &render_into(&renders, *pane), 0, text_rows(diff), true);
        }
        effects
    }

    const TWO_FILES: &str = "\
diff --git a/file1 b/file1
--- a/file1
+++ b/file1
@@ -1,10 +1,10 @@
 one
 two
-three
+THREE
 four
 five
 six
 seven
 eight
-nine
+NINE
 ten
diff --git a/file2 b/file2
--- a/file2
+++ b/file2
@@ -1,3 +1,3 @@
 one
 two
-three
+THREE
";

    /// The main pane focused on `rows` of a diff in line mode, its first change selected.
    fn focused_on(rows: Vec<Row>, complete: bool) -> App {
        let mut config = Config::default();
        config.gui.use_hunk_mode_in_diff_view = false;
        let mut app = configured_app(config);
        let effects = snapshot(&mut app, vec![file(b" M", "file1")]);
        rendered(
            &mut app,
            &render_into(&effects, PaneId::Main),
            0,
            rows.clone(),
            complete,
        );
        // Focusing renders it again where the renderer may change.
        let effects = key(&mut app, "0");
        if let Some(request) = effects.iter().find_map(|effect| match effect {
            Effect::Render { request, .. } => Some(request.clone()),
            _ => None,
        }) {
            rendered(&mut app, &request, 0, rows, complete);
        }
        app
    }

    /// `text` as a terminal `columns` wide lays it out.
    fn wrapped_rows(text: &str, columns: u16) -> Vec<Row> {
        let mut terminal =
            poorgit_term::DiffTerminal::new(columns, 4, true).expect("a terminal for the rows");
        terminal.write(text.as_bytes()).expect("written");
        terminal.read(true).expect("the rows").1
    }

    /// A diff of `lines` added lines, each of `words` four-letter words and its number.
    fn added_prose(lines: usize, words: usize) -> String {
        let mut diff = format!(
            "diff --git a/file1 b/file1\n--- a/file1\n+++ b/file1\n@@ -1 +1,{} @@\n one\n",
            lines + 1
        );
        for line in 0..lines {
            diff.push_str(&format!("+{line:03}{}\n", " word".repeat(words)));
        }
        diff
    }

    #[test]
    fn a_wrapped_line_is_selected_and_staged_as_one() {
        let mut app = focused_on(wrapped_rows(&added_prose(3, 10), 20), true);
        let inner = view::inner(app.pane_area(PaneId::Main).expect("the main pane"));
        assert_eq!(selected(&app, PaneId::Main), Some((5..6, LINE)), "+000");
        // The file's header is on two rows, and each added line on three.
        mouse(&mut app, Mouse::Click, inner.x + 1, inner.y + 10);
        assert_eq!(selected(&app, PaneId::Main), Some((6..7, LINE)), "+001");
        mouse(&mut app, Mouse::Drag, inner.x + 1, inner.y + 13);
        assert_eq!(
            selected(&app, PaneId::Main).map(|(rows, _)| rows),
            Some(6..8),
            "to +002"
        );
        mouse(&mut app, Mouse::Click, inner.x + 1, inner.y + 9);
        key(&mut app, "j");
        assert_eq!(selected(&app, PaneId::Main), Some((7..8, LINE)), "+002");
        let effects = key(&mut app, "<space>");
        let [Effect::Core(Command::Stage(files))] = &effects[..] else {
            panic!("expected to stage, got {effects:?}");
        };
        assert_eq!(
            files[0].lines,
            [ChangeLine {
                line: 4,
                deleted: false
            }]
        );
    }

    #[test]
    fn pages_by_the_rows_wrapped_lines_take() {
        let mut app = focused_on(wrapped_rows(&added_prose(60, 10), 20), true);
        let page = app.page(PaneId::Main);
        key(&mut app, ".");
        let down = 5 + page / 3;
        assert_eq!(
            selected(&app, PaneId::Main).map(|(rows, _)| rows),
            Some(down..down + 1)
        );
        assert_eq!(
            app.main.offset + page,
            6 + 3 * (down + 1 - 5),
            "all three rows of it at the bottom"
        );
        key(&mut app, ",");
        assert_eq!(selected(&app, PaneId::Main), Some((5..6, LINE)));
        key(&mut app, ">");
        assert_eq!(app.main.offset, 6 + 3 * 60 - page);
        let main = app.areas().main;
        mouse(&mut app, Mouse::ScrollUp, main.x + 2, main.y + 2);
        assert_eq!(app.main.offset, 6 + 3 * 60 - page - 2, "into a line");
    }

    #[test]
    fn steps_with_lines_beyond_the_selection_in_view() {
        let offsets = |app: &mut App, label: &str, count: usize| -> Vec<usize> {
            (0..count)
                .map(|_| {
                    key(app, label);
                    app.main.offset
                })
                .collect()
        };
        let mut app = focused_on(wrapped_rows(&added_prose(60, 0), 40), true);
        let page = app.page(PaneId::Main);
        for _ in 0..page - 8 {
            key(&mut app, "j");
        }
        assert_eq!(app.main.selection.map(|at| at.cursor), Some(page - 3));
        assert_eq!(app.main.offset, 0);
        assert_eq!(offsets(&mut app, "j", 2), [1, 2]);
        assert_eq!(offsets(&mut app, "<s-down>", 2), [3, 4]);
        let bottom = 65 - page;
        assert_eq!(*offsets(&mut app, "j", 60).last().expect("steps"), bottom);
        let up = offsets(&mut app, "k", page - 1);
        assert_eq!(up[page - 4..], [bottom, bottom - 1, bottom - 2]);

        app.config.gui.scroll_off_behavior = poorgit_config::ScrollOffBehavior::Jump;
        key(&mut app, "<");
        assert_eq!(app.main.offset, 0);
        let down = offsets(&mut app, "j", page);
        assert_eq!(down[page - 2..], [0, page - page / 2]);

        let mut app = focused_on(wrapped_rows(&added_prose(page, 0), 40), true);
        app.config.gui.scroll_off_behavior = poorgit_config::ScrollOffBehavior::Jump;
        let down = offsets(&mut app, "j", page);
        assert_eq!(down.last(), Some(&5), "as far as the diff's end");
    }

    #[test]
    fn steps_blocks_with_scroll_off() {
        let unit_rows = |count: usize| -> Vec<Row> {
            let mut rows = Vec::new();
            for unit in 1..=count {
                let line = u32::try_from(unit * 2).expect("line fits u32");
                let records = [
                    format!("1;s;{unit};file1::fn::f;file1"),
                    format!("1;a;{line};;file1"),
                ]
                .into_iter()
                .filter_map(|payload| osc1717e::parse(&payload))
                .collect();
                rows.push(text_row(&format!("u{unit}"), records));
                rows.push(text_row(
                    "context",
                    osc1717e::parse(&format!("1;c;{};{};file1", line + 1, line + 1))
                        .into_iter()
                        .collect(),
                ));
            }
            rows
        };

        let mut app = focused_on(unit_rows(30), true);
        let page = app.page(PaneId::Main);
        app.config.gui.scroll_off_margin = 3;
        // Step down until the selected unit is within 3 rows of the bottom.
        while app.main.selection.expect("a selection").rows().end + 3 <= page {
            key(&mut app, "j");
        }
        assert!(
            app.main.offset > 0,
            "stepping down in unit mode scrolls early to keep scrollOffMargin below"
        );
        let selected = app.main.selection.expect("a selection").rows();
        assert_eq!(
            app.main.offset + page - selected.end,
            3,
            "leaves scrollOffMargin rows below the selected unit"
        );

        // PrevHunk / NextHunk (`<left>` / `<right>`) honour scrollOffMargin too.
        let before_offset = app.main.offset;
        key(&mut app, "<right>");
        assert!(app.main.offset > before_offset);
        assert_eq!(
            app.main.offset + page - app.main.selection.expect("a selection").rows().end,
            3
        );

        // Step further down so there is room above to test upward scrollOffMargin.
        for _ in 0..5 {
            key(&mut app, "j");
        }
        while app.main.selection.expect("a selection").rows().start > app.main.offset + 3 {
            key(&mut app, "k");
        }
        key(&mut app, "k");
        assert_eq!(
            app.main.selection.expect("a selection").rows().start - app.main.offset,
            3,
            "leaves scrollOffMargin rows above the selected unit"
        );
        let before_offset = app.main.offset;
        key(&mut app, "<left>");
        assert!(app.main.offset < before_offset);
        assert_eq!(
            app.main.selection.expect("a selection").rows().start - app.main.offset,
            3
        );

        // Extending by block (`<s-up>`) keeps scrollOffMargin above the moving end.
        let before_offset = app.main.offset;
        key(&mut app, "<s-up>");
        assert!(app.main.offset < before_offset);
        assert_eq!(
            app.main.selection.expect("a selection").rows().start - app.main.offset,
            3
        );
    }

    #[test]
    fn keeps_the_moving_end_of_a_range_on_screen() {
        for (start, extend) in [("v", ["j", "k"]), ("", ["<s-down>", "<s-up>"])] {
            let mut app = focused_on(wrapped_rows(&added_prose(60, 10), 20), true);
            if !start.is_empty() {
                key(&mut app, start);
            }
            let page = app.page(PaneId::Main);
            for down in [true, false] {
                for _ in 0..40 {
                    key(&mut app, extend[usize::from(!down)]);
                    let cursor = app.main.selection.expect("a selection").cursor;
                    let row = app
                        .main
                        .shown
                        .as_ref()
                        .expect("a rendering")
                        .screen_rows(cursor..cursor + 1);
                    let offset = app.main.offset;
                    assert!(
                        offset <= row.start && row.end <= offset + page,
                        "{row:?} from {offset}"
                    );
                }
            }
        }
    }

    #[test]
    fn pages_through_lines_taller_than_the_pane() {
        let lines = [10, 10, 10, 1000, 10, 10, 10, 1000, 10, 10];
        let diff: String = lines
            .map(|words| format!("+{}\n", "word ".repeat(words)))
            .concat();
        let text = added_prose(0, 0).replace("+1,1 ", "+1,11 ") + &diff;
        let mut app = focused_on(wrapped_rows(&text, 20), true);
        let page = app.page(PaneId::Main);
        let height = app.main.shown.as_ref().map_or(0, |shown| shown.height());
        let mut seen = Vec::new();
        for (page_key, down) in [(".", true), (",", false)] {
            seen.clear();
            for _ in 0..height {
                let before = app.main.offset;
                key(&mut app, page_key);
                let (from, to) = if down {
                    (before, app.main.offset)
                } else {
                    (app.main.offset, before)
                };
                assert!(to >= from && to - from <= page, "{page_key} {from} {to}");
                seen.push(to - from);
            }
            assert!(
                seen.iter().filter(|&&paged| paged > 0).count() < 2 * height / page + 10,
                "by pages rather than rows"
            );
            let end = if down { height - page } else { 4 };
            assert!(
                app.main.offset.abs_diff(end) <= 4,
                "{page_key} to {} of {height}: {seen:?}",
                app.main.offset
            );
        }
    }

    #[test]
    fn reads_on_by_the_rows_wrapped_lines_take() {
        let (mut app, effects) = app_with(vec![file(b" M", "file1")]);
        let request = render_into(&effects, PaneId::Main);
        let rows = wrapped_rows(&added_prose(60, 10), 20);
        let page = app.page(PaneId::Main);
        let filling = |pages: usize| 5 + (pages * page - 6).div_ceil(3);
        let mut read = |from: usize, to: usize| {
            app.update(Message::Rendered {
                pane: PaneId::Main,
                request: request.clone(),
                update: Ok(Update {
                    from,
                    rows: rows[from..to].to_vec(),
                    images: Vec::new(),
                    done: false,
                }),
            })
        };
        assert_eq!(
            read(0, filling(1)),
            [Effect::ReadRender {
                pane: PaneId::Main,
                rows: 3 * page
            }],
            "shown once it fills the view"
        );
        assert_eq!(read(filling(1), filling(2)), []);
    }

    #[test]
    fn keeps_a_wrapped_line_on_its_screen_row_at_another_width() {
        let diff = added_prose(60, 10);
        let mut app = focused_on(wrapped_rows(&diff, 20), true);
        for _ in 0..20 {
            key(&mut app, "j");
        }
        let top = |app: &App| {
            let shown = app.main.shown.as_ref().expect("a rendering");
            shown.top(25) - app.main.offset
        };
        let on_screen = top(&app);
        let effects = app.update(Message::Resize {
            width: 150,
            height: 40,
        });
        let request = render_into(&effects, PaneId::Main);
        rendered(&mut app, &request, 0, wrapped_rows(&diff, 30), true);
        assert_eq!(selected(&app, PaneId::Main), Some((25..26, LINE)));
        assert_eq!(top(&app), on_screen);
    }

    #[test]
    fn paging_through_a_tall_line_gives_up_on_the_next_hunk() {
        let rows = wrapped_rows(&added_prose(1, 1000), 20);
        let mut app = focused_on(rows.clone(), false);
        let request = app
            .main
            .shown
            .as_ref()
            .expect("a rendering")
            .request
            .clone();
        let tall = selected(&app, PaneId::Main);
        assert_eq!(tall, Some((5..6, LINE)));
        key(&mut app, "l");
        key(&mut app, ".");
        let offset = app.main.offset;
        let more = [rows, text_rows(FILE1_DIFF)].concat();
        rendered(&mut app, &request, 0, more, true);
        assert_eq!(
            (selected(&app, PaneId::Main), app.main.offset),
            (tall, offset)
        );
    }

    #[test]
    fn keeps_the_top_row_of_a_log_at_another_width() {
        let mut app = app_with_branches();
        let request = pending_request(&app);
        assert!(matches!(request.source, Source::Log { .. }));
        let log: String = (0..200)
            .map(|line| format!("{line:03}{}\n", " word".repeat(12)))
            .collect();
        rendered(&mut app, &request, 0, wrapped_rows(&log, 80), true);
        app.main.offset = 100;
        let mut top = |width, columns| {
            let effects = app.update(Message::Resize { width, height: 40 });
            let request = render_into(&effects, PaneId::Main);
            let rows = wrapped_rows(&log, columns);
            // As much of it as is asked for, until it is shown.
            let mut read = 0;
            while app.main.pending_request().is_some() {
                assert!(read < rows.len(), "never shown");
                let to = (read + 20).min(rows.len());
                rendered(
                    &mut app,
                    &request,
                    read,
                    rows[read..to].to_vec(),
                    to == rows.len(),
                );
                read = to;
            }
            (app.main.offset, app.main.row_at(0))
        };
        assert_eq!(top(100, 20), (400, Some(100)), "on four rows each");
        assert_eq!(top(120, 80), (100, Some(100)));
    }

    #[test]
    fn fills_the_pane_below_a_line_partly_scrolled_off() {
        let diff = added_prose(200, 12).replace("+030", &format!("+030{}", " word".repeat(90)));
        let mut app = focused_on(wrapped_rows(&diff, 80), true);
        app.main.selection = Some(Selection {
            cursor: 35,
            anchor: 35,
            mode: selection::Mode::Line,
        });
        app.main.offset = 35 + 5;
        let request = refresh(&mut app);
        for (from, row) in wrapped_rows(&diff, 40).into_iter().enumerate() {
            rendered(&mut app, &request, from, vec![row], false);
            if app.main.pending_request().is_none() {
                break;
            }
        }
        let shown = app.main.shown.as_ref().expect("a rendering");
        assert_eq!(app.main.offset, shown.top(35) + 5);
        let page = app.page(PaneId::Main);
        assert!(
            shown.height() >= app.main.offset + page,
            "{}",
            shown.height()
        );
    }

    #[test]
    fn stays_within_a_line_taller_than_the_pane() {
        let (mut app, effects) = app_with(vec![file(b" M", "file1")]);
        let diff = added_prose(1, 1000);
        let request = render_into(&effects, PaneId::Main);
        rendered(&mut app, &request, 0, wrapped_rows(&diff, 20), true);
        app.main.offset = 100;
        let again = refresh(&mut app);
        rendered(&mut app, &again, 0, wrapped_rows(&diff, 20), true);
        assert_eq!(app.main.offset, 100);
        let wider = refresh(&mut app);
        rendered(&mut app, &wider, 0, wrapped_rows(&diff, 80), true);
        let last = app.main.shown.as_ref().map(|shown| shown.height() - 1);
        assert_eq!(Some(app.main.offset), last, "as far as it goes");
    }

    #[test]
    fn goes_from_hunk_to_hunk_and_file_to_file() {
        let mut app = focused_on(text_rows(TWO_FILES), true);
        assert_eq!(selected(&app, PaneId::Main), Some((6..7, LINE)), "-three");
        key(&mut app, "l");
        assert_eq!(selected(&app, PaneId::Main), Some((13..14, LINE)), "-nine");
        key(&mut app, "h");
        assert_eq!(selected(&app, PaneId::Main), Some((6..7, LINE)));
        key(&mut app, "n");
        assert_eq!(
            selected(&app, PaneId::Main),
            Some((16..17, LINE)),
            "file2's header"
        );
        key(&mut app, "n");
        assert_eq!(
            selected(&app, PaneId::Main),
            Some((16..17, LINE)),
            "no file after it"
        );
        key(&mut app, "N");
        assert_eq!(
            selected(&app, PaneId::Main),
            Some((0..1, LINE)),
            "file1's header"
        );
        key(&mut app, "l");
        key(&mut app, "<shift+down>");
        assert_eq!(
            selected(&app, PaneId::Main).map(|(rows, _)| rows),
            Some(6..8)
        );
        key(&mut app, "l");
        assert_eq!(
            selected(&app, PaneId::Main),
            Some((13..14, LINE)),
            "a range grown with shift goes"
        );
        key(&mut app, "v");
        key(&mut app, "h");
        assert_eq!(
            selected(&app, PaneId::Main).map(|(rows, _)| rows),
            Some(6..14),
            "a sticky one stretches"
        );
    }

    #[test]
    fn reads_the_rest_of_a_diff_for_the_next_file() {
        let mut diff = forty_hunks(&[]);
        diff.extend(
            [
                "diff --git a/file2 b/file2",
                "--- a/file2",
                "+++ b/file2",
                "@@ -1,3 +1,3 @@",
                " one",
                "-two",
                "+TWO",
                " three",
            ]
            .map(|text| (text.to_owned(), String::new())),
        );
        let rows = plain_rows(&diff, 0);
        let file2 = rows.len() - 8;
        let mut app = focused_on(rows[..100].to_vec(), false);
        let request = app.main.shown.as_ref().map(|shown| shown.request.clone());
        let Some(request) = request else {
            panic!("the main pane shows the diff");
        };
        let first_change = selected(&app, PaneId::Main);
        let effects = key(&mut app, "n");
        assert!(
            effects.contains(&Effect::ReadRender {
                pane: PaneId::Main,
                rows: usize::MAX
            }),
            "{effects:?}"
        );
        assert_eq!(selected(&app, PaneId::Main), first_change);
        rendered(&mut app, &request, 0, rows, true);
        assert_eq!(
            selected(&app, PaneId::Main),
            Some((file2..file2 + 1, LINE)),
            "once it is read"
        );
        let page = app.page(PaneId::Main);
        assert!((app.main.offset..app.main.offset + page).contains(&file2));
    }

    #[test]
    fn brings_a_file_gone_to_the_top_unless_it_is_in_view() {
        let mut diff = forty_hunks(&[]);
        for name in ["file2", "file3"] {
            diff.extend(
                [
                    format!("diff --git a/{name} b/{name}"),
                    format!("--- a/{name}"),
                    format!("+++ b/{name}"),
                    "@@ -1,3 +1,3 @@".into(),
                    " one".into(),
                    "-two".into(),
                    "+TWO".into(),
                    " three".into(),
                ]
                .map(|text| (text, String::new())),
            );
        }
        let rows = plain_rows(&diff, 0);
        let (file2, file3) = (rows.len() - 16, rows.len() - 8);
        let mut app = focused_on(rows, true);
        let page = app.page(PaneId::Main);
        key(&mut app, "n");
        assert_eq!(
            (app.main.offset, selected(&app, PaneId::Main)),
            (file2.min(diff.len() - page), Some((file2..file2 + 1, LINE))),
            "at the top, as far as the diff goes"
        );
        let offset = app.main.offset;
        key(&mut app, "n");
        assert_eq!(
            (app.main.offset, selected(&app, PaneId::Main)),
            (offset, Some((file3..file3 + 1, LINE))),
            "in view already, the view stays"
        );
        key(&mut app, "N");
        key(&mut app, "N");
        assert_eq!(
            (app.main.offset, selected(&app, PaneId::Main)),
            (0, Some((0..1, LINE)))
        );
    }

    #[test]
    fn stages_the_selected_line_and_carries_on_at_the_next_change() {
        let mut config = Config::default();
        config.gui.use_hunk_mode_in_diff_view = false;
        let mut app = configured_app(config);
        let effects = snapshot(&mut app, vec![file(b" M", "file1")]);
        let diff = text_rows(TWO_ADDITIONS_AND_A_CHANGE);
        let request = render_into(&effects, PaneId::Main);
        rendered(&mut app, &request, 0, diff.clone(), true);
        let request = render_into(&key(&mut app, "0"), PaneId::Main);
        rendered(&mut app, &request, 0, diff, true);
        assert_eq!(selected(&app, PaneId::Main), Some((6..7, LINE)), "+ADD1");
        let left = "\
diff --git a/file1 b/file1
index 3333333..2222222 100644
--- a/file1
+++ b/file1
@@ -1,5 +1,6 @@
 one
 ADD1
+ADD2
 two
 three
 four
@@ -8,4 +9,4 @@
 seven
 eight
-nine
+NINE
 ten
";
        let effects = stage_and_render(
            &mut app,
            vec![file(b"MM", "file1")],
            &[(PaneId::Main, left), (PaneId::Secondary, "")],
        );
        assert_eq!(
            effects,
            [Effect::Core(Command::Stage(vec![SelectedLines {
                file: PaneFile {
                    path: "file1".into(),
                    previous_path: None,
                    side: DiffSide::Unstaged,
                },
                lines: vec![ChangeLine {
                    line: 2,
                    deleted: false
                }],
            }]))]
        );
        assert_eq!(selected(&app, PaneId::Main), Some((7..8, LINE)), "+ADD2");
    }

    #[test]
    fn follows_the_staged_lines_into_the_staged_pane_when_nothing_else_is_left() {
        let (mut app, effects) = app_with(vec![file(b" M", "file1")]);
        let diff = "\
diff --git a/file1 b/file1
--- a/file1
+++ b/file1
@@ -1,2 +1,2 @@
 one
-two
+TWO
";
        rendered(
            &mut app,
            &render_into(&effects, PaneId::Main),
            0,
            text_rows(diff),
            true,
        );
        let request = render_into(&key(&mut app, "0"), PaneId::Main);
        rendered(&mut app, &request, 0, text_rows(diff), true);
        assert_eq!(selected(&app, PaneId::Main), Some((5..7, HUNK)));
        stage_and_render(
            &mut app,
            vec![file(b"M ", "file1")],
            &[(PaneId::Secondary, diff)],
        );
        assert_eq!(app.pane_area(PaneId::Main), None);
        assert_eq!(app.focused_pane, PaneId::Secondary);
        assert_eq!(selected(&app, PaneId::Secondary), Some((5..7, HUNK)));
    }

    /// A file of 40 lines `line01` to `line40` with `changed` ones capitalised, as git diffs it
    /// with `context` lines of context around each change.
    fn changed_lines(context: usize, changed: &[usize]) -> String {
        let mut diff = String::from("diff --git a/file1 b/file1\n--- a/file1\n+++ b/file1\n");
        for &line in changed {
            let first = line.saturating_sub(context).max(1);
            let last = (line + context).min(40);
            let count = last - first + 1;
            diff.push_str(&format!("@@ -{first},{count} +{first},{count} @@\n"));
            for at in first..=last {
                if at == line {
                    diff.push_str(&format!("-line{at:02}\n+LINE{at:02}\n"));
                } else {
                    diff.push_str(&format!(" line{at:02}\n"));
                }
            }
        }
        diff
    }

    #[test]
    fn keeps_the_selected_line_where_it_is_as_the_context_changes() {
        let changes = [5, 15, 25, 35];
        let mut app = focused_on(text_rows(&changed_lines(3, &changes)), true);
        for _ in 0..3 {
            key(&mut app, "l");
        }
        let line35 = |context| {
            changed_lines(context, &changes)
                .lines()
                .position(|line| line == "-line35")
                .unwrap_or_default()
        };
        assert_eq!(
            selected(&app, PaneId::Main),
            Some((line35(3)..line35(3) + 1, LINE))
        );
        let row_on_screen = line35(3) - app.main.offset;
        for (keys, context) in [(&["}"][..], 4), (&["{", "{"][..], 2)] {
            let mut effects = Vec::new();
            for label in keys {
                effects = key(&mut app, label);
            }
            assert_eq!(
                app.statuses.shown().map(|status| status.message.clone()),
                Some(format!("Changed diff context size to {context}"))
            );
            assert!(
                effects.contains(&Effect::Core(Command::SetDiffOptions {
                    context: u32::try_from(context).unwrap_or(u32::MAX),
                    ignore_whitespace: false,
                })),
                "{effects:?}"
            );
            let request = render_into(&effects, PaneId::Main);
            assert_eq!(request.context, u32::try_from(context).unwrap_or(u32::MAX));
            rendered(
                &mut app,
                &request,
                0,
                text_rows(&changed_lines(context, &changes)),
                true,
            );
            let line = line35(context);
            assert_eq!(
                selected(&app, PaneId::Main),
                Some((line..line + 1, LINE)),
                "-line35 at {context}"
            );
            assert_eq!(
                app.main.offset,
                line.saturating_sub(row_on_screen),
                "on the same row, as far as the top allows"
            );
        }
    }

    #[test]
    fn ignores_whitespace_and_shows_it_again() {
        let mut app = focused_on(text_rows(&changed_lines(3, &[5])), true);
        let effects = key(&mut app, "<c-w>");
        assert!(app.config.git.ignore_whitespace_in_diff_view);
        assert!(effects.contains(&Effect::Core(Command::SetDiffOptions {
            context: 3,
            ignore_whitespace: true,
        })));
        assert!(render_into(&effects, PaneId::Main).ignore_whitespace);
        key(&mut app, "<c-w>");
        assert!(!app.config.git.ignore_whitespace_in_diff_view);
    }

    #[test]
    fn stages_nothing_without_context() {
        let mut app = diff_app(|config| config.git.diff_context_size = 0);
        let request = render_into(&key(&mut app, "0"), PaneId::Main);
        rendered(
            &mut app,
            &request,
            0,
            plain_rows(&forty_hunks(&[]), 0),
            true,
        );
        assert_eq!(key(&mut app, "<space>"), []);
        assert_eq!(
            app.notice.as_deref(),
            Some(
                "Staging or unstaging changes is not possible with a diff context size of 0. \
                 Increase the context using '}'."
            )
        );
    }

    /// The popup's title and prompt, once the lines `effects` discard are found.
    fn asked_to_discard(app: &mut App, effects: &[Effect]) -> (String, String) {
        let [Effect::Core(Command::Discard { op, accepted })] = effects else {
            panic!("{effects:?}");
        };
        assert_eq!(accepted, &[]);
        app.update(Message::Core(Event::Discarded {
            op: op.clone(),
            result: Ok(vec![DiscardLoss::Lines {
                paths: vec!["file1".into()],
                patch: "the patch".into(),
            }]),
        }));
        match &app.popup {
            Some(Popup::Confirm { title, prompt, .. }) => (title.clone(), prompt.clone()),
            popup => panic!("{popup:?}"),
        }
    }

    #[test]
    fn asks_then_discards_the_selected_line_and_carries_on_at_the_next_change() {
        let mut app = focused_on(text_rows(TWO_ADDITIONS_AND_A_CHANGE), true);
        let effects = key(&mut app, "d");
        assert!(
            matches!(
                &effects[..],
                [Effect::Core(Command::Discard { op: DiscardOp::Lines { files, ask: true }, .. })]
                    if files[0].lines == [ChangeLine { line: 2, deleted: false }]
                        && files[0].file.side == DiffSide::Unstaged
            ),
            "{effects:?}"
        );
        let (title, prompt) = asked_to_discard(&mut app, &effects);
        assert_eq!(title, "Discard lines");
        assert_eq!(
            prompt,
            "This discards the following for good. Are you sure?\n\n\
             - the selected lines of: file1"
        );
        assert_eq!(key(&mut app, "<esc>"), []);
        assert!(
            app.carry_on.is_none(),
            "what is selected can still be staged"
        );

        let effects = key(&mut app, "d");
        asked_to_discard(&mut app, &effects);
        let effects = key(&mut app, "<enter>");
        let [Effect::Core(Command::Discard { op, accepted })] = &effects[..] else {
            panic!("{effects:?}");
        };
        assert_eq!(accepted.len(), 1);
        assert_eq!(key(&mut app, "d"), [], "the diff on screen is out of date");
        let discarded = Message::Core(Event::Discarded {
            op: op.clone(),
            result: Ok(Vec::new()),
        });
        assert_eq!(app.update(discarded), []);
        let renders = snapshot(&mut app, vec![file(b" M", "file1")]);
        let left = TWO_ADDITIONS_AND_A_CHANGE
            .replace("+ADD1\n", "")
            .replace("+1,6", "+1,5")
            .replace("+9,4", "+8,4");
        let request = render_into(&renders, PaneId::Main);
        rendered(&mut app, &request, 0, text_rows(&left), true);
        assert_eq!(selected(&app, PaneId::Main), Some((6..7, LINE)), "+ADD2");
    }

    #[test]
    fn discards_lines_without_asking_if_configured() {
        let mut app = focused_on(text_rows(TWO_ADDITIONS_AND_A_CHANGE), true);
        app.config.gui.skip_discard_change_warning = true;
        let effects = key(&mut app, "d");
        let [
            Effect::Core(Command::Discard {
                op: op @ DiscardOp::Lines { ask: false, .. },
                ..
            }),
        ] = &effects[..]
        else {
            panic!("{effects:?}");
        };
        app.update(Message::Core(Event::Discarded {
            op: op.clone(),
            result: Err("it failed".into()),
        }));
        assert!(matches!(&app.popup, Some(Popup::Alert { .. })));
        key(&mut app, "<esc>");
        assert!(matches!(
            key(&mut app, "<space>")[..],
            [Effect::Core(Command::Stage(_))]
        ));
    }

    #[test]
    fn stages_again_after_discarding_the_last_change() {
        let mut app = focused_on(text_rows(TWO_ADDITIONS_AND_A_CHANGE), true);
        app.config.gui.skip_discard_change_warning = true;
        let effects = key(&mut app, "d");
        let [Effect::Core(Command::Discard { op, .. })] = &effects[..] else {
            panic!("{effects:?}");
        };
        app.update(Message::Core(Event::Discarded {
            op: op.clone(),
            result: Ok(Vec::new()),
        }));
        snapshot(&mut app, Vec::new());
        let renders = snapshot(&mut app, vec![file(b" M", "file1")]);
        let diff = || text_rows(TWO_ADDITIONS_AND_A_CHANGE);
        rendered(
            &mut app,
            &render_into(&renders, PaneId::Main),
            0,
            diff(),
            true,
        );
        if !app.main_focused {
            let effects = key(&mut app, "0");
            rendered(
                &mut app,
                &render_into(&effects, PaneId::Main),
                0,
                diff(),
                true,
            );
        }
        assert!(matches!(
            key(&mut app, "<space>")[..],
            [Effect::Core(Command::Stage(_))]
        ));
    }

    #[test]
    fn unstages_with_discards_key_in_the_staged_pane() {
        let (mut app, effects) = app_with(vec![file(b"M ", "file1")]);
        let diff = || text_rows(TWO_ADDITIONS_AND_A_CHANGE);
        rendered(
            &mut app,
            &render_into(&effects, PaneId::Secondary),
            0,
            diff(),
            true,
        );
        let effects = key(&mut app, "0");
        rendered(
            &mut app,
            &render_into(&effects, PaneId::Secondary),
            0,
            diff(),
            true,
        );
        assert_eq!(app.describe(Action::DiscardLines), Some("Unstage"));
        let effects = key(&mut app, "d");
        assert!(
            matches!(&effects[..], [Effect::Core(Command::Stage(files))] if files[0].file.side == DiffSide::Staged),
            "{effects:?}"
        );
    }

    #[test]
    fn discards_no_lines_without_context() {
        let mut app = focused_on(text_rows(TWO_ADDITIONS_AND_A_CHANGE), true);
        app.config.git.diff_context_size = 0;
        assert_eq!(key(&mut app, "d"), []);
        assert!(
            app.notice
                .as_deref()
                .is_some_and(|notice| notice.starts_with("Discarding changes is not possible"))
        );
    }

    #[test]
    fn stages_again_only_once_the_last_has_landed() {
        let mut app = diff_app(|_| {});
        let request = render_into(&key(&mut app, "0"), PaneId::Main);
        rendered(
            &mut app,
            &request,
            0,
            plain_rows(&forty_hunks(&[]), 0),
            true,
        );
        assert!(matches!(
            key(&mut app, "<space>")[..],
            [Effect::Core(Command::Stage(_))]
        ));
        assert_eq!(
            key(&mut app, "<space>"),
            [],
            "the diff on screen is out of date"
        );
        app.update(Message::Core(Event::Staged(Err("it failed".into()))));
        assert_eq!(app.notice.as_deref(), Some("it failed"));
        assert!(matches!(
            key(&mut app, "<space>")[..],
            [Effect::Core(Command::Stage(_))]
        ));
    }

    #[test]
    fn reads_more_as_it_scrolls() {
        let (mut app, effects) = app_with(vec![file(b" M", "a")]);
        let request = render_request(&effects);
        let page = app.page(PaneId::Main);
        rendered(&mut app, &request, 0, rows(2 * page, "a"), false);
        let mut asked = Vec::new();
        for _ in 0..page {
            asked.extend(key(&mut app, "J"));
        }
        assert!(
            asked.iter().any(
                |effect| matches!(effect, Effect::ReadRender { rows, .. } if *rows > 2 * page)
            ),
            "{asked:?}"
        );
    }

    #[test]
    fn collapses_the_selected_directory() {
        let (mut app, _) = app_with(vec![file(b" M", "dir/a"), file(b" M", "b")]);
        key(&mut app, "j");
        key(&mut app, "j");
        assert_eq!(
            app.selected_node().map(|node| node.path().to_string()),
            Some("dir".into())
        );
        assert_eq!(app.files.rows().len(), 4);
        key(&mut app, "<enter>");
        assert_eq!(app.files.rows().len(), 3);
    }

    #[test]
    fn moves_between_panels() {
        let (mut app, _) = app_with(vec![]);
        key(&mut app, "l");
        assert_eq!(app.focused, Panel::Branches);
        key(&mut app, "5");
        key(&mut app, "l");
        assert_eq!(app.focused, Panel::Status, "wraps around");
        key(&mut app, "h");
        assert_eq!(app.focused, Panel::Stash);
    }

    #[test]
    fn follows_configured_keys() {
        let mut config = Config::default();
        config.keybinding.universal.next_item = Keybinding(Key::parse("n").into_iter().collect());
        let mut app = configured_app(config);
        app.update(Message::Core(Event::Refreshed(Ok(Box::new(
            empty_snapshot(vec![file(b" M", "a"), file(b" M", "b")]),
        )))));
        assert_eq!(key(&mut app, "j"), [], "j is no longer bound");
        assert_eq!(
            renders(&key(&mut app, "n")),
            [diff_request("a", DiffSide::Unstaged)]
        );
    }

    #[test]
    fn keeps_file_keys_to_the_files_panel() {
        let (mut app, _) = app_with(vec![file(b" M", "dir/a")]);
        key(&mut app, "3");
        key(&mut app, "`");
        assert!(
            app.files.show_tree(),
            "` only toggles the tree in the files panel"
        );
    }

    fn diff_renderer(name: &str, kind: DiffRendererKind, command: &str) -> DiffRenderer {
        DiffRenderer {
            name: name.into(),
            kind,
            command: command.into(),
            ..DiffRenderer::default()
        }
    }

    /// An app whose renderers' probes have answered `speaks`, with a modified file selected.
    fn app_with_renderers(renderers: Vec<DiffRenderer>, focused: &str, speaks: &[bool]) -> App {
        let mut config = Config::default();
        config.git.diff_renderers = renderers;
        config.git.focused_diff_renderer = focused.into();
        let mut app = configured_app(config);
        for (renderer, &speaks) in speaks.iter().enumerate() {
            app.update(Message::Core(Event::RendererProbed { renderer, speaks }));
        }
        app.update(Message::Core(Event::Refreshed(Ok(Box::new(
            empty_snapshot(vec![file(b" M", "file1")]),
        )))));
        app
    }

    /// The renderer the effects render with: `Some(index)`, or `None` for git's own diff.
    fn rendered_with(effects: &[Effect]) -> Option<usize> {
        render_request(effects).renderer
    }

    #[test]
    fn cycles_forwards_and_backwards_through_the_renderers() {
        let mut app = app_with_renderers(
            vec![
                diff_renderer("custom name", DiffRendererKind::StdinFilter, "cat"),
                diff_renderer("", DiffRendererKind::StdinFilter, "cat -n"),
                DiffRenderer {
                    kind: DiffRendererKind::RawGit,
                    args: vec!["--color-words".into()],
                    ..DiffRenderer::default()
                },
                diff_renderer("", DiffRendererKind::RawGit, ""),
            ],
            "",
            &[],
        );
        let mut notices = Vec::new();
        for label in ["|", "|", "|", "|", "\\", "\\"] {
            key(&mut app, label);
            notices.extend(shown_status(&app));
        }
        assert_eq!(
            notices,
            [
                "Diff renderer: cat (2 of 4)",
                "Diff renderer: --color-words (3 of 4)",
                "Diff renderer: (default) (4 of 4)",
                "Diff renderer: custom name (1 of 4)",
                "Diff renderer: (default) (4 of 4)",
                "Diff renderer: --color-words (3 of 4)",
            ]
        );
    }

    #[test]
    fn has_nothing_to_cycle_to_with_one_renderer() {
        let mut app = app_with_renderers(
            vec![diff_renderer("", DiffRendererKind::StdinFilter, "cat")],
            "",
            &[false],
        );
        assert_eq!(renders(&key(&mut app, "|")), []);
        assert_eq!(
            shown_status(&app).as_deref(),
            Some("No other diff renderers configured")
        );
    }

    fn opaque_then_conforming_then_git() -> Vec<DiffRenderer> {
        vec![
            diff_renderer("opaque", DiffRendererKind::ExtDiff, "seq 40"),
            diff_renderer("conforming", DiffRendererKind::StdinFilter, "cat"),
            diff_renderer("git", DiffRendererKind::RawGit, ""),
        ]
    }

    #[test]
    fn cycles_on_from_the_focused_renderer_and_keeps_the_one_cycled_to() {
        let mut app = app_with_renderers(
            opaque_then_conforming_then_git(),
            "conforming",
            &[false, true, false],
        );
        assert_eq!(
            app.main.pending_request().map(|request| request.renderer),
            Some(Some(0))
        );
        assert_eq!(
            rendered_with(&key(&mut app, "0")),
            Some(1),
            "the focused renderer"
        );
        assert!(app.main_focused);
        assert_eq!(rendered_with(&key(&mut app, "|")), Some(2));
        assert_eq!(
            shown_status(&app).as_deref(),
            Some("Diff renderer: git (3 of 3)")
        );
        assert_eq!(
            rendered_with(&key(&mut app, "|")),
            None,
            "opaque can't be acted on, so git's own diff stands in"
        );
        assert_eq!(
            shown_status(&app).as_deref(),
            Some("Diff renderer: opaque (1 of 3)")
        );
        assert_eq!(rendered_with(&key(&mut app, "\\")), Some(2));
        key(&mut app, "<esc>");
        assert_eq!(
            app.main.pending_request().map(|request| request.renderer),
            Some(Some(2)),
            "git was chosen while focused, so it stays"
        );
        assert!(!app.main_focused);
    }

    #[test]
    fn goes_back_to_the_browsing_renderer_when_leaving_the_main_pane() {
        let mut app = app_with_renderers(
            opaque_then_conforming_then_git(),
            "conforming",
            &[false, true, false],
        );
        key(&mut app, "0");
        assert_eq!(rendered_with(&key(&mut app, "<esc>")), Some(0));
    }

    #[test]
    fn falls_back_to_gits_diff_when_the_focused_renderer_is_unsupported() {
        let mut app = app_with_renderers(
            vec![
                diff_renderer("opaque", DiffRendererKind::ExtDiff, "seq 40"),
                diff_renderer("numbered", DiffRendererKind::StdinFilter, "cat -n"),
            ],
            "numbered",
            &[false, false],
        );
        assert_eq!(rendered_with(&key(&mut app, "0")), None);
    }

    #[test]
    fn falls_back_to_gits_diff_when_the_focused_renderer_is_unknown() {
        let mut app = app_with_renderers(
            vec![diff_renderer("opaque", DiffRendererKind::ExtDiff, "seq 40")],
            "nope",
            &[false],
        );
        assert_eq!(rendered_with(&key(&mut app, "0")), None);
    }

    #[test]
    fn keeps_a_renderer_that_speaks_osc_1717_when_focused() {
        let mut app =
            app_with_renderers(opaque_then_conforming_then_git(), "", &[false, true, false]);
        key(&mut app, "|");
        assert_eq!(
            key(&mut app, "0"),
            [],
            "conforming can be acted on as it is"
        );
    }

    #[test]
    fn quits() {
        let (mut app, _) = app_with(vec![]);
        key(&mut app, "q");
        assert!(app.quit);
    }

    /// The fork's renderer for selecting units and entities: file1's `early` entity, whose
    /// unit 1 is a deletion and an addition and whose unit 2 is a `~` row alone, and its `late`
    /// entity, of one unit. Its id has a `;` in it, percent-encoded. `breadcrumbs` adds the `b`
    /// records naming them, the first by a name holding the id's separator.
    fn entity_rows(breadcrumbs: bool) -> Vec<Row> {
        let early = "file1::fn::early%3B1";
        let late = "file1::fn::late";
        let header = |id: &str, name: &str| {
            let mut payloads = vec![format!("1;s;;{id};file1")];
            if breadcrumbs {
                payloads.push(format!("1;b;{id};{name};file1"));
            }
            payloads
        };
        let early_header = header(early, "fmt::Display for Cart %E2%80%BA early");
        let late_header = header(late, "late");
        let in_unit = |id: &str, unit: u32, line: &str| {
            vec![format!("1;s;{unit};{id};file1"), line.to_owned()]
        };
        let rows: [(&str, Vec<String>); 8] = [
            ("FILE file1", vec!["1;f;;;file1".to_owned()]),
            (
                "ENTITY early",
                [early_header, vec!["1;e;3-4;3-4;file1".to_owned()]].concat(),
            ),
            ("-three", in_unit(early, 1, "1;d;3;3;file1")),
            ("+THREE", in_unit(early, 1, "1;a;3;;file1")),
            ("~ FOUR", in_unit(early, 2, "1;e;4-4;4-4;file1")),
            (
                "ENTITY late",
                [late_header, vec!["1;e;9-9;9-9;file1".to_owned()]].concat(),
            ),
            ("-nine", in_unit(late, 1, "1;d;9;9;file1")),
            ("+NINE", in_unit(late, 1, "1;a;9;;file1")),
        ];
        rows.into_iter()
            .map(|(text, payloads)| {
                let records = payloads
                    .iter()
                    .filter_map(|payload| osc1717e::parse(payload))
                    .collect();
                text_row(text, records)
            })
            .collect()
    }

    /// An app showing `entity_rows` in the panes of `files`'s first, drawn by a renderer with an
    /// `entityPatchCommand`, with `configure`'s config.
    fn entity_app(files: Vec<File>, breadcrumbs: bool, configure: impl FnOnce(&mut Config)) -> App {
        entity_app_showing(files, entity_rows(breadcrumbs), configure)
    }

    fn entity_app_showing(
        files: Vec<File>,
        rows: Vec<Row>,
        configure: impl FnOnce(&mut Config),
    ) -> App {
        let mut config = Config::default();
        config.git.diff_renderers = vec![DiffRenderer {
            command: "semdiff".into(),
            entity_patch_command: "patch {{ entity }}".into(),
            ..DiffRenderer::default()
        }];
        configure(&mut config);
        let mut app = configured_app(config);
        app.update(Message::Core(Event::RendererProbed {
            renderer: 0,
            speaks: true,
        }));
        let effects = snapshot(&mut app, files);
        for effect in effects {
            if let Effect::Render { pane, request, .. } = effect {
                app.update(Message::Rendered {
                    pane,
                    request,
                    update: Ok(Update {
                        from: 0,
                        rows: rows.clone(),
                        images: Vec::new(),
                        done: true,
                    }),
                });
            }
        }
        app
    }

    const UNIT: selection::Mode = selection::Mode::Hunk {
        user_enabled: false,
        blocks: Blocks::Hunks,
    };
    const ENTITY: selection::Mode = selection::Mode::Hunk {
        user_enabled: true,
        blocks: Blocks::Entities,
    };

    #[test]
    fn steps_by_change_unit_whatever_hunk_mode_is_configured() {
        for configured in [true, false] {
            let mut app = entity_app(vec![file(b" M", "file1")], false, |config| {
                config.gui.use_hunk_mode_in_diff_view = configured;
            });
            key(&mut app, "0");
            assert_eq!(selected(&app, PaneId::Main), Some((2..4, UNIT)));
            key(&mut app, "j");
            assert_eq!(
                selected(&app, PaneId::Main),
                Some((4..5, UNIT)),
                "a `~` row alone"
            );
            key(&mut app, "j");
            assert_eq!(selected(&app, PaneId::Main), Some((6..8, UNIT)));
            key(&mut app, "k");
            key(&mut app, "k");
            assert_eq!(selected(&app, PaneId::Main), Some((2..4, UNIT)));
        }
    }

    #[test]
    fn toggles_through_lines_units_and_entities_and_names_the_mode() {
        let mut app = entity_app(vec![file(b" M", "file1")], false, |config| {
            config.gui.use_hunk_mode_in_diff_view = false;
        });
        assert_eq!(app.select_mode_hint(), None, "until a pane is focused");
        key(&mut app, "0");
        assert_eq!(app.select_mode_hint(), Some("Selecting change units"));
        key(&mut app, "a");
        assert_eq!(selected(&app, PaneId::Main), Some((1..5, ENTITY)));
        assert_eq!(app.select_mode_hint(), Some("Selecting entities"));
        key(&mut app, "j");
        assert_eq!(selected(&app, PaneId::Main), Some((5..8, ENTITY)));
        key(&mut app, "k");
        assert_eq!(selected(&app, PaneId::Main), Some((1..5, ENTITY)));
        key(&mut app, "a");
        assert_eq!(selected(&app, PaneId::Main), Some((1..2, LINE)));
        assert_eq!(app.select_mode_hint(), Some("Selecting lines"));
        key(&mut app, "a");
        key(&mut app, "<esc>");
        assert_eq!(
            selected(&app, PaneId::Main),
            Some((2..3, LINE)),
            "escape ends the mode the user chose"
        );
    }

    #[test]
    fn names_the_select_toggle_without_entities() {
        let mut app = diff_app(|_| {});
        key(&mut app, "0");
        assert_eq!(app.select_mode_hint(), Some("Select line-by-line"));
        key(&mut app, "a");
        assert_eq!(app.select_mode_hint(), Some("Select hunks"));
    }

    #[test]
    fn grows_a_range_a_unit_at_a_time() {
        let mut app = entity_app(vec![file(b" M", "file1")], false, |_| {});
        key(&mut app, "0");
        key(&mut app, "<shift+down>");
        let by_unit = selection::Mode::Range {
            sticky: false,
            blocks: Some(Blocks::Hunks),
        };
        assert_eq!(selected(&app, PaneId::Main), Some((2..5, by_unit)));
        key(&mut app, "<shift+down>");
        assert_eq!(selected(&app, PaneId::Main), Some((2..8, by_unit)));
        key(&mut app, "j");
        assert_eq!(
            selected(&app, PaneId::Main),
            Some((3..4, LINE)),
            "a plain move ends it"
        );
    }

    #[test]
    fn names_the_entity_of_the_selected_block_in_the_title() {
        let mut app = entity_app(vec![file(b" M", "file1")], true, |_| {});
        assert_eq!(app.pane_title(PaneId::Main), "Unstaged changes");
        key(&mut app, "0");
        assert_eq!(
            app.pane_title(PaneId::Main),
            "Unstaged changes · fmt::Display for Cart › early"
        );
        key(&mut app, "j");
        key(&mut app, "j");
        assert_eq!(app.pane_title(PaneId::Main), "Unstaged changes · late");
        key(&mut app, "a");
        assert_eq!(selected(&app, PaneId::Main), Some((5..8, ENTITY)));
        assert_eq!(app.pane_title(PaneId::Main), "Unstaged changes · late");
        key(&mut app, "a");
        assert_eq!(
            app.pane_title(PaneId::Main),
            "Unstaged changes",
            "a line names none"
        );
        key(&mut app, "a");
        key(&mut app, "<esc>");
        key(&mut app, "<esc>");
        assert!(!app.main_focused);
        assert_eq!(app.pane_title(PaneId::Main), "Unstaged changes");
    }

    #[test]
    fn keeps_the_entity_mode_across_panes() {
        let mut app = entity_app(vec![file(b"MM", "file1")], false, |config| {
            config.gui.use_hunk_mode_in_diff_view = false;
        });
        key(&mut app, "0");
        key(&mut app, "a");
        key(&mut app, "<tab>");
        assert_eq!(app.focused_pane, PaneId::Secondary);
        assert_eq!(selected(&app, PaneId::Secondary), Some((1..5, ENTITY)));
        assert_eq!(app.select_mode_hint(), Some("Selecting entities"));
    }

    #[test]
    fn carries_units_into_a_pane_without_entities() {
        let mut config = Config::default();
        config.gui.use_hunk_mode_in_diff_view = false;
        let mut app = configured_app(config);
        let effects = snapshot(&mut app, vec![file(b"MM", "file1")]);
        let main = render_into(&effects, PaneId::Main);
        rendered(&mut app, &main, 0, entity_rows(false), true);
        let secondary = render_into(&effects, PaneId::Secondary);
        rendered(
            &mut app,
            &secondary,
            0,
            plain_rows(&forty_hunks(&[]), 0),
            true,
        );
        key(&mut app, "0");
        key(&mut app, "a");
        key(&mut app, "<tab>");
        assert_eq!(selected(&app, PaneId::Secondary), Some((8..10, USER_HUNK)));
    }

    #[test]
    fn keeps_a_unit_selected_across_a_refresh_rather_than_its_entitys_header() {
        let mut app = entity_app(vec![file(b" M", "file1")], false, |_| {});
        key(&mut app, "0");
        assert_eq!(selected(&app, PaneId::Main), Some((2..4, UNIT)));
        let request = pending_request(&app);
        rendered(&mut app, &request, 0, entity_rows(false), true);
        let request = refresh(&mut app);
        rendered(&mut app, &request, 0, entity_rows(false), true);
        assert_eq!(
            selected(&app, PaneId::Main),
            Some((2..4, UNIT)),
            "the header's span starts on +THREE's line"
        );
    }

    #[test]
    fn keeps_a_unit_selected_across_a_refresh_when_its_entity_changes_only_it() {
        // As semdiff draws an entity with one changed line: the header's span is the unit's.
        let id = "file1::fn::f";
        let header = format!("1;s;;{id};file1");
        let unit = format!("1;s;1;{id};file1");
        let rows = || {
            rows_with_records(&[
                ("FILE file1", &["1;f;;;file1"]),
                ("ENTITY f", &[&header, "1;e;3-3;3-3;file1"]),
                ("  fn f() {", &[&header, "1;c;2;2;file1"]),
                ("~ THREE", &[&unit, "1;e;3-3;3-3;file1"]),
                ("  }", &[&header, "1;c;4;4;file1"]),
            ])
        };
        let mut app = entity_app_showing(vec![file(b" M", "file1")], rows(), |config| {
            config.gui.use_hunk_mode_in_diff_view = false;
        });
        key(&mut app, "0");
        assert_eq!(selected(&app, PaneId::Main), Some((3..4, UNIT)));
        let request = pending_request(&app);
        rendered(&mut app, &request, 0, rows(), true);
        let request = refresh(&mut app);
        rendered(&mut app, &request, 0, rows(), true);
        assert_eq!(selected(&app, PaneId::Main), Some((3..4, UNIT)));
    }

    /// Rows with these texts and OSC 1717 payloads.
    fn rows_with_records(rows: &[(&str, &[&str])]) -> Vec<Row> {
        rows.iter()
            .map(|(text, payloads)| {
                let records = payloads
                    .iter()
                    .filter_map(|payload| osc1717e::parse(payload))
                    .collect();
                text_row(text, records)
            })
            .collect()
    }

    fn file1_entity(side: DiffSide, entity: &str, units: &[u32]) -> EntityStaging {
        EntityStaging {
            file: PaneFile {
                path: "file1".into(),
                previous_path: None,
                side,
            },
            entity: entity.into(),
            units: units.to_vec(),
        }
    }

    fn stages(stagings: Vec<EntityStaging>) -> Vec<Effect> {
        vec![Effect::Core(Command::StageEntities {
            renderer: 0,
            stagings,
        })]
    }

    const EARLY: &str = "file1::fn::early;1";
    const LATE: &str = "file1::fn::late";

    #[test]
    fn stages_the_selected_unit_or_entity_with_select() {
        let mut app = entity_app(vec![file(b" M", "file1")], false, |_| {});
        key(&mut app, "0");
        assert_eq!(
            key(&mut app, "<space>"),
            stages(vec![file1_entity(DiffSide::Unstaged, EARLY, &[1])])
        );
        let mut app = entity_app(vec![file(b" M", "file1")], false, |_| {});
        key(&mut app, "0");
        key(&mut app, "j");
        assert_eq!(
            key(&mut app, "<space>"),
            stages(vec![file1_entity(DiffSide::Unstaged, EARLY, &[2])]),
            "a `~` row alone"
        );
        let mut app = entity_app(vec![file(b" M", "file1")], false, |_| {});
        key(&mut app, "0");
        key(&mut app, "a");
        key(&mut app, "j");
        assert_eq!(
            key(&mut app, "<space>"),
            stages(vec![file1_entity(DiffSide::Unstaged, LATE, &[])])
        );
    }

    #[test]
    fn stages_the_units_of_a_range() {
        let mut app = entity_app(vec![file(b" M", "file1")], false, |_| {});
        key(&mut app, "0");
        key(&mut app, "<shift+down>");
        assert_eq!(
            key(&mut app, "<space>"),
            stages(vec![file1_entity(DiffSide::Unstaged, EARLY, &[1, 2])])
        );
    }

    #[test]
    fn stages_a_unit_whose_rows_are_apart_without_the_one_between() {
        let mut rows = entity_rows(false);
        rows.swap(3, 4);
        let mut app = entity_app_showing(vec![file(b" M", "file1")], rows, |_| {});
        key(&mut app, "0");
        assert_eq!(
            key(&mut app, "<space>"),
            stages(vec![file1_entity(DiffSide::Unstaged, EARLY, &[1])])
        );
    }

    #[test]
    fn stages_an_entity_or_a_unit_of_the_selected_line() {
        let mut app = entity_app(vec![file(b" M", "file1")], false, |_| {});
        key(&mut app, "0");
        key(&mut app, "a");
        key(&mut app, "a");
        for _ in 0..5 {
            key(&mut app, "j");
        }
        assert_eq!(app.pane(PaneId::Main).selection.map(|s| s.cursor), Some(6));
        assert_eq!(
            key(&mut app, "s"),
            stages(vec![file1_entity(DiffSide::Unstaged, LATE, &[])])
        );
        app.carry_on = None;
        assert_eq!(
            key(&mut app, "u"),
            stages(vec![file1_entity(DiffSide::Unstaged, LATE, &[1])])
        );
    }

    #[test]
    fn unstages_from_the_staged_pane() {
        let mut app = entity_app(vec![file(b"MM", "file1")], false, |_| {});
        key(&mut app, "0");
        key(&mut app, "<tab>");
        assert_eq!(
            key(&mut app, "<space>"),
            stages(vec![file1_entity(DiffSide::Staged, EARLY, &[1])])
        );
        app.carry_on = None;
        assert_eq!(
            key(&mut app, "s"),
            stages(vec![file1_entity(DiffSide::Staged, EARLY, &[])])
        );
    }

    #[test]
    fn stages_by_entity_with_only_an_entity_stage_command() {
        let mut app = entity_app(vec![file(b" M", "file1")], false, |config| {
            let renderer = &mut config.git.diff_renderers[0];
            renderer.entity_patch_command.clear();
            renderer.entity_stage_command = "stage {{ entity }}".into();
        });
        key(&mut app, "0");
        assert_eq!(
            key(&mut app, "s"),
            stages(vec![file1_entity(DiffSide::Unstaged, EARLY, &[])])
        );
    }

    #[test]
    fn says_why_it_cant_stage_by_entity() {
        let mut app = entity_app(vec![file(b" M", "file1")], false, |config| {
            config.git.diff_renderers[0].entity_patch_command.clear();
        });
        key(&mut app, "0");
        assert_eq!(key(&mut app, "s"), []);
        assert_eq!(
            app.notice.as_deref(),
            Some("The diff renderer has no entityStageCommand or entityPatchCommand")
        );
        assert_eq!(key(&mut app, "u"), []);
        assert_eq!(
            app.notice.as_deref(),
            Some("The diff renderer has no entityStageCommand or entityPatchCommand")
        );
        assert!(
            matches!(
                key(&mut app, "<space>")[..],
                [Effect::Core(Command::Stage(_))]
            ),
            "a unit is staged by its lines"
        );

        let mut app = entity_app(vec![file(b" M", "file1")], false, |_| {});
        key(&mut app, "0");
        key(&mut app, "a");
        key(&mut app, "a");
        assert_eq!(key(&mut app, "k"), [], "on the file's header");
        assert_eq!(key(&mut app, "s"), []);
        assert_eq!(
            app.notice.as_deref(),
            Some("The diff renderer doesn't say which entity the selected rows belong to")
        );
    }

    #[test]
    fn shows_the_warnings_the_command_gave() {
        let mut app = entity_app(vec![file(b" M", "file1")], false, |_| {});
        let effects = app.update(Message::Core(Event::Staged(Ok(vec![
            "usesIntroduced: NINE is used by nothing staged".into(),
        ]))));
        assert!(
            matches!(effects[..], [Effect::ExpireStatus { .. }]),
            "{effects:?}"
        );
        assert_eq!(
            shown_status(&app).as_deref(),
            Some("usesIntroduced: NINE is used by nothing staged")
        );
    }

    #[test]
    fn carries_on_at_the_next_unit_after_staging_one() {
        let early = |unit: &str, line: &str| -> [String; 2] {
            [format!("1;s;{unit};{EARLY_ENCODED};file1"), line.to_owned()]
        };
        const EARLY_ENCODED: &str = "file1::fn::early%3B1";
        let before = [
            ("FILE file1", vec!["1;f;;;file1".to_owned()]),
            ("ENTITY early", early("", "1;e;3-4;3-4;file1").to_vec()),
            ("~ THREE", early("1", "1;e;3-3;3-3;file1").to_vec()),
            ("-three", early("1", "1;d;3;3;file1").to_vec()),
            ("+THREE", early("1", "1;a;3;;file1").to_vec()),
            ("~ FOUR", early("2", "1;e;4-4;4-4;file1").to_vec()),
            (
                "ENTITY late",
                vec![format!("1;s;;{LATE};file1"), "1;e;9-9;9-9;file1".into()],
            ),
            (
                "-nine",
                vec![format!("1;s;1;{LATE};file1"), "1;d;9;9;file1".into()],
            ),
            (
                "+NINE",
                vec![format!("1;s;1;{LATE};file1"), "1;a;9;;file1".into()],
            ),
        ];
        let rows = |rows: &[(&str, Vec<String>)]| {
            let rows: Vec<(&str, Vec<&str>)> = rows
                .iter()
                .map(|(text, payloads)| (*text, payloads.iter().map(String::as_str).collect()))
                .collect();
            let rows: Vec<(&str, &[&str])> = rows
                .iter()
                .map(|(text, payloads)| (*text, &payloads[..]))
                .collect();
            rows_with_records(&rows)
        };
        let mut app = entity_app_showing(vec![file(b" M", "file1")], rows(&before), |config| {
            config.gui.use_hunk_mode_in_diff_view = false;
        });
        key(&mut app, "0");
        let request = pending_request(&app);
        rendered(&mut app, &request, 0, rows(&before), true);
        assert_eq!(selected(&app, PaneId::Main), Some((2..5, UNIT)));
        assert_eq!(
            key(&mut app, "u"),
            stages(vec![file1_entity(DiffSide::Unstaged, EARLY, &[1])])
        );
        app.update(Message::Core(Event::Staged(Ok(Vec::new()))));
        let request = refresh(&mut app);
        let after = [
            before[0].clone(),
            ("ENTITY early", early("", "1;e;4-4;4-4;file1").to_vec()),
            before[5].clone(),
            before[6].clone(),
            before[7].clone(),
            before[8].clone(),
        ];
        rendered(&mut app, &request, 0, rows(&after), true);
        assert_eq!(
            selected(&app, PaneId::Main),
            Some((2..3, UNIT)),
            "~ FOUR, the next unit"
        );
    }

    #[test]
    fn stages_a_collapsed_entity_row_as_its_unit() {
        let rows = rows_with_records(&[
            ("a.ts · TypeScript · 1 entity", &["1;f;;;a.ts"]),
            ("", &[]),
            ("  ≈ t", &[]),
            ("", &[]),
            (
                "── a.ts › t L1–3 formatting only",
                &["1;s;1;a.ts::function::t;a.ts", "1;e;2-2;2-2;a.ts"],
            ),
        ]);
        let mut app = entity_app_showing(vec![file(b" M", "a.ts")], rows, |_| {});
        key(&mut app, "0");
        assert_eq!(selected(&app, PaneId::Main), Some((4..5, UNIT)));
        assert_eq!(
            key(&mut app, "<space>"),
            vec![Effect::Core(Command::StageEntities {
                renderer: 0,
                stagings: vec![EntityStaging {
                    file: PaneFile {
                        path: "a.ts".into(),
                        previous_path: None,
                        side: DiffSide::Unstaged,
                    },
                    entity: "a.ts::function::t".into(),
                    units: vec![1],
                }],
            })]
        );
    }

    #[test]
    fn stages_a_file_summary_of_no_entity_by_its_lines() {
        let rows = rows_with_records(&[
            ("FILE file1", &["1;f;;;file1"]),
            ("", &[]),
            (
                "SUMMARY formatting only",
                &["1;e;6-6;6-6;file1", "1;e;9-9;9-9;file1"],
            ),
        ]);
        let mut app = entity_app_showing(vec![file(b" M", "file1")], rows, |_| {});
        key(&mut app, "0");
        assert_eq!(selected(&app, PaneId::Main), Some((2..3, HUNK)));
        let effects = key(&mut app, "<space>");
        let [Effect::Core(Command::Stage(files))] = &effects[..] else {
            panic!("expected its lines staged, got {effects:?}");
        };
        let change = |line, deleted| ChangeLine { line, deleted };
        assert_eq!(
            files[0].lines,
            [
                change(6, false),
                change(6, true),
                change(9, false),
                change(9, true)
            ]
        );
    }

    /// The fork's stand-in reports: at depth 1 an incomplete one with a possible caller, at
    /// depth 2 a complete one, and for all depths one found by name.
    fn type_text(app: &mut App, text: &str) {
        for character in text.chars() {
            app.update(Message::Key(Key::new(KeyCode::Char(character))));
        }
    }

    #[test]
    fn sends_a_comment_on_the_selected_lines_to_an_agent() {
        let mut app = diff_app(|_| {});
        key(&mut app, "0");
        assert_eq!(key(&mut app, "t"), []);
        key(&mut app, "<ctrl+s>");
        assert_eq!(app.notice.as_deref(), Some("A comment needs some text"));
        type_text(&mut app, "why?");
        key(&mut app, "<enter>");
        type_text(&mut app, "really?");
        let effects = key(&mut app, "<ctrl+s>");
        let [
            Effect::Core(Command::WriteComment {
                on: CommentOn::Changes(files),
                text,
            }),
        ] = effects.as_slice()
        else {
            panic!("{effects:?}");
        };
        assert_eq!(text, "why?\nreally?");
        let [(file, lines)] = files.as_slice() else {
            panic!("{files:?}");
        };
        assert_eq!((file.side, lines.changes.len()), (DiffSide::Unstaged, 2));

        let comment = AgentComment {
            text: "why?".into(),
            workdir: "/repo".into(),
            of: "unstaged changes".into(),
            files: Vec::new(),
        };
        assert_eq!(
            app.update(Message::Core(Event::CommentWritten(Ok(comment.clone())))),
            [Effect::Core(Command::FindAgents {
                comment: comment.clone(),
                worktrees: Vec::new()
            })]
        );
        let agent = Agent {
            name: "fix the bug".into(),
            cwd: "/repo/src".into(),
            place: Place::Worktree,
            status: Some("busy".into()),
            via: Via::ClaudeInbox(7),
        };
        app.update(Message::Core(Event::AgentsFound {
            comment: comment.clone(),
            found: Found {
                agents: vec![agent.clone()],
                problems: Vec::new(),
            },
        }));
        let send = key(&mut app, "<enter>");
        assert_eq!(
            send,
            [Effect::Core(Command::SendComment {
                agent,
                comment: comment.clone()
            })]
        );
        let failed = app.update(Message::Core(Event::CommentSent {
            comment: comment.clone(),
            to: "fix the bug".into(),
            result: Err("gone".into()),
        }));
        assert!(
            failed.contains(&Effect::Core(Command::FindAgents {
                comment,
                worktrees: Vec::new()
            })),
            "offered again, not lost"
        );
        assert!(matches!(&app.popup, Some(Popup::Alert { message, .. }) if message == "gone"));
    }

    fn agent_at(place: Place, name: &str, folder: &str, via: Via) -> Agent {
        Agent {
            name: name.into(),
            cwd: folder.into(),
            place,
            status: None,
            via,
        }
    }

    fn comment_why() -> AgentComment {
        AgentComment {
            text: "why?".into(),
            workdir: "/repo".into(),
            of: "unstaged changes".into(),
            files: Vec::new(),
        }
    }

    #[test]
    fn selects_no_agent_that_is_outside_the_repository() {
        let mut app = diff_app(|_| {});
        let other = agent_at(Place::Elsewhere, "other", "/other", Via::ClaudeInbox(8));
        let found = Found {
            agents: vec![
                agent_at(Place::Nearby, "beside", "/own/beside", Via::ClaudeInbox(7)),
                other.clone(),
            ],
            problems: vec!["Couldn't look in tmux".into()],
        };
        app.update(Message::Core(Event::AgentsFound {
            comment: comment_why(),
            found: found.clone(),
        }));
        assert_eq!(
            menu_labels(&app),
            [
                (Some('y'), "Copy to clipboard".into()),
                (None, "beside in beside".into()),
                (Some('o'), "Agents in other folders (1)…".into()),
            ]
        );
        assert_eq!(app.notice.as_deref(), Some("Couldn't look in tmux"));
        assert!(matches!(
            key(&mut app, "<enter>")[..],
            [Effect::Copy { .. }]
        ));

        app.update(Message::Core(Event::AgentsFound {
            comment: comment_why(),
            found,
        }));
        assert_eq!(key(&mut app, "o"), []);
        assert_eq!(menu_labels(&app), [(None, "other in other".into())]);
        assert_eq!(
            key(&mut app, "<enter>"),
            [Effect::Core(Command::SendComment {
                agent: other,
                comment: comment_why()
            })]
        );
    }

    #[test]
    fn says_what_an_agent_is_doing_and_what_is_left_to_the_user() {
        let label = |agent| agent_item(agent, comment_why()).label;
        let pasted = Via::Tmux { pane: "%1".into() };
        assert_eq!(
            label(agent_at(Place::Worktree, "agy", "/repo", pasted)),
            "agy (pasted, you press enter)"
        );
        let mut busy = agent_at(
            Place::OtherWorktree,
            &"long ".repeat(20),
            "/repo.fix",
            Via::ClaudeInbox(7),
        );
        busy.status = Some("busy".into());
        assert_eq!(
            label(busy),
            "long long long long long long long long… in repo.fix (busy)"
        );
    }

    #[test]
    fn keeps_a_comment_until_an_agent_has_it() {
        let mut app = diff_app(|_| {});
        let typed = |app: &App| text_box(app).input.text().to_owned();
        key(&mut app, "0");
        key(&mut app, "t");
        type_text(&mut app, "why?");
        key(&mut app, "<esc>");
        key(&mut app, "t");
        assert_eq!(typed(&app), "why?", "kept when the box is closed");
        key(&mut app, "<ctrl+s>");
        app.update(Message::Core(Event::CommentWritten(Err(
            "changed since".into()
        ))));
        assert_eq!(text_box(&app).failed.as_deref(), Some("changed since"));
        assert_eq!(typed(&app), "why?", "kept when it can't be written");
        key(&mut app, "<esc>");
        key(&mut app, "<right>");
        key(&mut app, "t");
        assert_eq!(typed(&app), "why?", "kept for other lines");
        key(&mut app, "<ctrl+s>");
        app.update(Message::Core(Event::CommentSent {
            comment: comment_why(),
            to: "other".into(),
            result: Ok(Delivery::Sent),
        }));
        key(&mut app, "t");
        assert_eq!(typed(&app), "", "not once it is sent");
    }

    fn commit_popup(app: &App) -> Option<&CommitMessage> {
        match &app.popup {
            Some(Popup::CommitMessage(popup)) => Some(popup),
            _ => None,
        }
    }

    fn commit_effect(summary: &str, description: &str, skip_hooks: bool) -> Effect {
        Effect::Core(Command::Commit(CommitOp::Commit {
            summary: summary.into(),
            description: description.into(),
            skip_hooks,
        }))
    }

    #[test]
    fn commits_the_staged_files_with_the_message_typed() {
        let (mut app, _) = app_with(vec![file(b"A ", "myfile"), file(b"??", "other")]);
        assert_eq!(key(&mut app, "c"), []);
        type_text(&mut app, "my commit message q");
        assert!(!app.quit, "q is typed, not quitting");
        assert_eq!(
            key(&mut app, "<enter>"),
            [commit_effect("my commit message q", "", false)]
        );
        assert_eq!(app.popup, None);
        assert_eq!(
            app.update(Message::Core(Event::Committed {
                op: CommitOp::Commit {
                    summary: String::new(),
                    description: String::new(),
                    skip_hooks: false,
                },
                result: Ok(()),
            })),
            []
        );
        key(&mut app, "c");
        assert_eq!(
            commit_popup(&app).map(CommitMessage::message),
            Some((String::new(), String::new())),
            "a commit that succeeded leaves nothing to preserve"
        );
    }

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

    #[test]
    fn preserves_a_message_closed_without_committing() {
        let (mut app, _) = app_with(vec![file(b"M ", "a")]);
        key(&mut app, "c");
        type_text(&mut app, "kept");
        key(&mut app, "<esc>");
        assert_eq!(app.popup, None);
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
            app.popup,
            Some(Popup::Alert {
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
        assert!(matches!(app.popup, Some(Popup::Confirm { .. })));
        assert_eq!(key(&mut app, "<enter>"), [Effect::Core(Command::StageAll)]);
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
        assert_eq!(app.popup, None, "cancelled");

        let mut app = diff_app(|config| config.gui.skip_no_staged_files_warning = true);
        app.update(Message::Core(Event::Refreshed(Ok(Box::new(
            empty_snapshot(vec![file(b" M", "a")]),
        )))));
        app.update(Message::Key(
            Key::parse("<esc>").unwrap_or_else(|| panic!()),
        ));
        assert_eq!(
            key(&mut app, "C"),
            [Effect::Core(Command::StageAll)],
            "without asking"
        );
        assert_eq!(app.commit_once_staged, Some(Commit::InEditor));
    }

    #[test]
    fn says_there_is_nothing_to_commit() {
        let (mut app, _) = app_with(vec![]);
        assert_eq!(key(&mut app, "c"), []);
        assert_eq!(app.notice.as_deref(), Some("No files staged"));
    }

    #[test]
    fn asks_before_amending() {
        let (mut app, _) = app_with(vec![file(b"M ", "a")]);
        assert_eq!(key(&mut app, "A"), []);
        assert!(matches!(
            &app.popup,
            Some(Popup::Confirm { title, .. }) if title == "Amend last commit"
        ));
        assert_eq!(
            key(&mut app, "<enter>"),
            [Effect::Core(Command::Commit(CommitOp::Amend))]
        );

        let mut config = Config::default();
        config.gui.skip_amend_warning = true;
        let mut app = configured_app(config);
        app.update(Message::Core(Event::Refreshed(Ok(Box::new(
            empty_snapshot(vec![file(b"M ", "a")]),
        )))));
        assert_eq!(
            key(&mut app, "A"),
            [Effect::Core(Command::Commit(CommitOp::Amend))]
        );
    }

    #[test]
    fn a_commit_finishing_leaves_an_amend_under_way() {
        let (mut app, _) = app_with(vec![file(b"M ", "a")]);
        key(&mut app, "A");
        assert_eq!(
            key(&mut app, "<enter>"),
            [Effect::Core(Command::Commit(CommitOp::Amend))]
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
        assert!(app.main_focused);
        assert_eq!(
            key(&mut app, "C"),
            [Effect::Core(Command::Commit(CommitOp::InEditor))]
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
        let limit = view::message_scroll_limit(app.body_area(), &message.join("\n"));
        assert!(limit > 0);
        assert!(matches!(app.popup, Some(Popup::Alert { offset, .. }) if offset == limit));

        // A taller popup reaches the end sooner.
        let (width, height) = (app.width, app.height + 10);
        app.update(Message::Resize { width, height });
        key(&mut app, "k");
        let above = limit - 10 - 1;
        assert!(matches!(app.popup, Some(Popup::Alert { offset, .. }) if offset == above));
    }

    fn git_commit(hash: &str, parents: &[&str]) -> GitCommit {
        GitCommit {
            hash: hash.into(),
            parents: parents.iter().map(|&parent| parent.to_owned()).collect(),
            author_name: "Author Name".into(),
            author_email: "author@example.com".into(),
            timestamp: 0,
            subject: format!("subject {hash}"),
            tags: Vec::new(),
            status: poorgit_git::CommitStatus::Pushed,
            action: None,
        }
    }

    fn app_with_commits(count: usize, commit_limit: Option<usize>) -> App {
        let commits: Vec<GitCommit> = (0..count)
            .map(|index| git_commit(&format!("c{index}"), &[&format!("c{}", index + 1)]))
            .collect();
        let mut app = empty_app();
        app.update(Message::Core(Event::Refreshed(Ok(Box::new(Snapshot {
            commits: commits.into(),
            commit_limit,
            ..empty_snapshot(vec![file(b"MM", "a")])
        })))));
        app
    }

    fn commit_render(effects: &[Effect]) -> Option<String> {
        effects.iter().find_map(|effect| match effect {
            Effect::Render {
                pane: PaneId::Main,
                request:
                    DiffRequest {
                        source: Source::Commit(hash),
                        ..
                    },
                ..
            } => Some(hash.clone()),
            _ => None,
        })
    }

    #[test]
    fn shows_a_range_of_commits_as_one_diff() {
        let mut app = commits_panel(4);
        key(&mut app, "j");
        key(&mut app, "v");
        let range = |effects: &[Effect]| {
            effects.iter().find_map(|effect| match effect {
                Effect::Render {
                    pane: PaneId::Main,
                    request: DiffRequest { source, .. },
                    ..
                } => Some(source.clone()),
                _ => None,
            })
        };
        assert_eq!(
            range(&key(&mut app, "j")),
            Some(Source::CommitRange {
                first: "c2".into(),
                parent: Some("c3".into()),
                last: "c1".into(),
            })
        );
        assert_eq!(
            range(&key(&mut app, "<s-up>")),
            Some(Source::Commit("c1".into())),
            "a range of one is one commit"
        );
        key(&mut app, "<s-up>");
        assert_eq!(
            commit_render(&key(&mut app, "<esc>")).as_deref(),
            Some("c0"),
            "one commit once the range ends"
        );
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
            commits: app.commits.items.clone().into(),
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
        assert!(app.main_focused);
        assert_eq!(key(&mut app, "<space>"), []);
        assert_eq!(key(&mut app, "c"), []);
        assert_eq!(app.popup, None);
    }

    #[test]
    fn pages_and_jumps_through_side_panels() {
        let mut app = app_with_commits(100, None);
        key(&mut app, "4");
        let selected = |app: &mut App, label: &str| {
            key(app, label);
            app.commits.list.selected
        };
        let height = app.panel_height(Panel::Commits);
        assert_eq!(selected(&mut app, "."), height - 1);
        assert_eq!(selected(&mut app, ","), 0);
        assert_eq!(selected(&mut app, "<end>"), 99);
        assert_eq!(selected(&mut app, "<home>"), 0);
        key(&mut app, "v");
        key(&mut app, ">");
        assert_eq!(app.commits.list.selected_range(), 0..=99);
        key(&mut app, "<");
        assert_eq!(app.commits.list.selected_range(), 0..=0);
    }

    #[test]
    fn reads_every_commit_from_the_bottom_of_those_read() {
        let mut app = app_with_commits(300, Some(300));
        key(&mut app, "4");
        assert!(key(&mut app, ">").contains(&Effect::Core(Command::LoadAllCommits)));
        assert_eq!(app.commits.list.selected, 299);
    }

    #[test]
    fn stops_at_the_end_of_the_branch_before_the_bottom() {
        let mut app = app_with_commits(5, None);
        for commit in &mut app.commits.items[3..] {
            commit.status = CommitStatus::Merged;
        }
        key(&mut app, "4");
        key(&mut app, ">");
        assert_eq!(app.commits.list.selected, 2);
        key(&mut app, ">");
        assert_eq!(app.commits.list.selected, 4);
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
        assert_eq!(app.commits.list.selected, 250);
        let stale: Vec<GitCommit> = (0..300)
            .map(|index| git_commit(&format!("s{index}"), &[]))
            .collect();
        app.update(Message::Core(Event::Refreshed(Ok(Box::new(Snapshot {
            commits: stale.into(),
            ..empty_snapshot(vec![])
        })))));
        assert_eq!(
            app.commits.items.first().map(|commit| commit.hash.as_str()),
            Some("c0"),
            "a limited refresh started before asking for all is ignored"
        );
    }

    fn commit_file_render(effects: &[Effect]) -> Option<(String, Source)> {
        effects.iter().find_map(|effect| match effect {
            Effect::Render {
                pane: PaneId::Main,
                request,
                ..
            } => Some((request.path.to_string(), request.source.clone())),
            _ => None,
        })
    }

    #[test]
    fn opens_a_commits_files_and_diffs_the_one_selected() {
        let mut app = app_with_commits(3, Some(300));
        key(&mut app, "4");
        key(&mut app, "j");
        assert_eq!(
            key(&mut app, "<enter>"),
            [Effect::LoadCommitFiles {
                panel: Panel::Commits,
                hash: "c1".into(),
                reload: false,
            }]
        );
        let effects = app.update(Message::CommitFilesLoaded {
            panel: Panel::Commits,
            hash: "c1".into(),
            reload: false,
            result: Ok(changes(
                "c2",
                vec![file(b"M ", "dir/changed"), file(b"A ", "added")],
            )),
        });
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
        assert!(app.commit_files.is_none());
        assert_eq!(app.panel_title(Panel::Commits), "Commits");
        assert_eq!(
            commit_file_render(&effects),
            Some((String::new(), Source::Commit("c1".into()))),
            "back to the commit's patch"
        );
    }

    #[test]
    fn drops_the_files_of_a_commit_no_longer_selected() {
        let mut app = app_with_commits(3, Some(300));
        key(&mut app, "4");
        key(&mut app, "<enter>");
        key(&mut app, "j");
        app.update(Message::CommitFilesLoaded {
            panel: Panel::Commits,
            hash: "c0".into(),
            reload: false,
            result: Ok(changes("c1", vec![file(b"M ", "a")])),
        });
        assert!(app.commit_files.is_none());
    }

    /// The files of a commit with first parent `parent`.
    fn changes(parent: &str, files: Vec<File>) -> CommitChanges {
        CommitChanges {
            parent: Some(parent.into()),
            versions: files
                .iter()
                .map(|file| (file.path.clone(), "as it was".into()))
                .collect(),
            files,
        }
    }

    #[test]
    fn jumps_to_the_file_a_diffstat_entry_names() {
        let mut app = app_with_commits(1, Some(300));
        let effects = key(&mut app, "4");
        let Some(Effect::Render { request, .. }) = effects.iter().find(|effect| {
            matches!(
                effect,
                Effect::Render {
                    pane: PaneId::Main,
                    ..
                }
            )
        }) else {
            panic!("no render in {effects:?}");
        };
        let request = request.clone();
        let mut lines = vec![
            "commit c0",
            "",
            "    subject",
            "---",
            " a.rs | 1 +",
            " b.rs | 1 +",
            " 2 files changed, 2 insertions(+)",
            "",
            "diff --git a/a.rs b/a.rs",
            "--- a/a.rs",
            "+++ b/a.rs",
            "@@ -1 +1,2 @@",
            " x",
            "+y",
        ];
        lines.extend(std::iter::repeat_n(" x", 60));
        let b_starts = lines.len();
        lines.extend([
            "diff --git a/b.rs b/b.rs",
            "--- a/b.rs",
            "+++ b/b.rs",
            "@@ -1 +1,2 @@",
            " x",
            "+y",
        ]);
        let page = app.page(PaneId::Main);
        rendered(
            &mut app,
            &request,
            0,
            text_rows(&lines[..page * 2].join("\n")),
            false,
        );
        let main = view::inner(app.areas().main);
        let click = mouse(&mut app, Mouse::Click, main.x + 2, main.y + 5);
        assert_eq!(
            click,
            [Effect::ReadRender {
                pane: PaneId::Main,
                rows: usize::MAX
            }]
        );
        assert_eq!(app.main.offset, 0, "not yet read to b.rs");
        rendered(
            &mut app,
            &request,
            page * 2,
            text_rows(&lines[page * 2..].join("\n")),
            true,
        );
        assert_eq!(app.main.offset, b_starts);
    }

    fn branch(name: &str, head: bool) -> Branch {
        Branch {
            name: name.into(),
            hash: format!("{name}-hash"),
            head,
            detached: false,
            timestamp: 0,
            upstream: None,
        }
    }

    fn app_with_branches() -> App {
        app_with_local_branches(vec![branch("main", true), branch("feature", false)])
    }

    fn app_with_local_branches(branches: Vec<Branch>) -> App {
        let mut app = empty_app();
        app.update(Message::Core(Event::Refreshed(Ok(Box::new(Snapshot {
            branches,
            remotes: vec![Remote {
                name: "origin".into(),
                url: String::new(),
                branches: vec![poorgit_git::RemoteBranch {
                    name: "topic".into(),
                    hash: "topic-hash".into(),
                    timestamp: 0,
                }],
            }],
            ..empty_snapshot(vec![])
        })))));
        key(&mut app, "3");
        app
    }

    fn log_render(effects: &[Effect]) -> Option<String> {
        effects.iter().find_map(|effect| match effect {
            Effect::Render {
                pane: PaneId::Main,
                request:
                    DiffRequest {
                        source: Source::Log { branch, .. },
                        renderer: None,
                        ..
                    },
                ..
            } => Some(branch.clone()),
            _ => None,
        })
    }

    #[test]
    fn shows_the_selected_branchs_log() {
        let mut app = empty_app();
        app.update(Message::Core(Event::Refreshed(Ok(Box::new(Snapshot {
            branches: vec![branch("main", true), branch("feature", false)],
            remotes: vec![],
            ..empty_snapshot(vec![])
        })))));
        assert_eq!(
            log_render(&key(&mut app, "3")).as_deref(),
            Some("refs/heads/main")
        );
        assert_eq!(app.pane_title(PaneId::Main), "Log");
        assert_eq!(
            log_render(&key(&mut app, "j")).as_deref(),
            Some("refs/heads/feature")
        );
    }

    #[test]
    fn checks_out_the_selected_branch_but_not_the_checked_out_one() {
        let mut app = app_with_branches();
        assert_eq!(key(&mut app, "<space>"), []);
        key(&mut app, "j");
        assert_eq!(
            key(&mut app, "<space>"),
            [Effect::Core(Command::Branch(BranchOp::Checkout(
                "feature".into()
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
            &app.popup,
            Some(Popup::Prompt { title, .. })
                if title == "New branch name (branch is off of 'feature')"
        ));
        type_text(&mut app, "my topic");
        assert_eq!(
            key(&mut app, "<enter>"),
            [Effect::Core(Command::Branch(BranchOp::Create {
                name: "my-topic".into(),
                base: Some("refs/heads/feature".into())
            }))]
        );
        key(&mut app, "R");
        type_text(&mut app, "s");
        assert_eq!(
            key(&mut app, "<enter>"),
            [Effect::Core(Command::Branch(BranchOp::Rename {
                from: "feature".into(),
                to: "features".into()
            }))]
        );
    }

    fn deleting(names: &[&str], force: bool, worktrees: LeftWorktrees) -> BranchOp {
        BranchOp::Delete(BranchDeletion {
            names: names.iter().map(ToString::to_string).collect(),
            force,
            worktrees,
            upstreams: Vec::new(),
        })
    }

    fn tracking_on(name: &str, head: bool, remote: &str, status: UpstreamStatus) -> Branch {
        Branch {
            upstream: Some(poorgit_git::Upstream {
                reference: format!("refs/remotes/{remote}/{name}-there"),
                remote: remote.into(),
                branch: format!("{name}-there"),
                status,
            }),
            ..branch(name, head)
        }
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
            &app.popup,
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
            [Effect::Core(Command::Sync(SyncOp::DeleteRemoteBranches(
                feature()
            )))]
        );
        app.update(Message::Core(Event::Synced {
            op: SyncOp::DeleteRemoteBranches(feature()),
            result: Ok(()),
        }));
        key(&mut app, "d");
        key(&mut app, "b");
        assert!(matches!(
            &app.popup,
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
            [Effect::Core(Command::Sync(both(false)))]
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
            [Effect::Core(Command::Sync(both(true)))]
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
            [Effect::Core(Command::Sync(SyncOp::DeleteBranches(
                BranchDeletion {
                    names: vec!["feature".into()],
                    force: false,
                    worktrees: LeftWorktrees::Detach(vec!["/code/linked".into()]),
                    upstreams: vec![NewUpstream {
                        remote: "origin".into(),
                        branch: "feature-there".into(),
                    }],
                }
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
            [Effect::Core(Command::Branch(deleting(
                &["a"],
                false,
                LeftWorktrees::Detach(paths(&["a"]))
            )))]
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
            [Effect::Core(Command::Branch(remove(false, Vec::new())))]
        );
        app.update(Message::Core(Event::BranchDone {
            op: remove(false, Vec::new()),
            result: Err(BranchFailure::NotMerged),
        }));
        assert_eq!(
            key(&mut app, "<enter>"),
            [Effect::Core(Command::Branch(remove(true, Vec::new())))],
            "forcing it keeps the worktrees to remove"
        );
        let changes = vec![DiscardLoss::Changes("/code/wt-b".into())];
        app.update(Message::Core(Event::BranchDone {
            op: remove(true, Vec::new()),
            result: Err(BranchFailure::Losing(changes.clone())),
        }));
        assert!(matches!(
            &app.popup,
            Some(Popup::Confirm { prompt, .. }) if prompt.contains("'/code/wt-b': uncommitted changes")
        ));
        assert_eq!(
            key(&mut app, "<enter>"),
            [Effect::Core(Command::Branch(remove(true, changes)))]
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
            &app.popup,
            Some(Popup::Confirm { title, prompt, .. }) if title == "Switch to worktree"
                && prompt == "This branch is checked out by worktree linked. Do you want to \
                    switch to that worktree?"
        ));
        let switch = [Effect::OpenRepo {
            path: "/code/linked".into(),
            return_here: false,
            open_on: Some(OpenOn::LocalBranches),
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
            [Effect::Core(Command::Branch(deleting(
                &["feature"],
                false,
                LeftWorktrees::Remove {
                    paths: vec!["/code/linked".into()],
                    accepted: Vec::new(),
                }
            )))],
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
            [Effect::Core(Command::Branch(delete(false)))]
        );
        app.update(Message::Core(Event::BranchDone {
            op: delete(false),
            result: Err(BranchFailure::NotMerged),
        }));
        assert!(matches!(
            &app.popup,
            Some(Popup::Confirm { prompt, .. }) if prompt == "Some of the selected branches are \
                not fully merged. Are you sure you want to delete them?"
        ));
        assert_eq!(
            key(&mut app, "<enter>"),
            [Effect::Core(Command::Branch(delete(true)))]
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
            [Effect::Core(Command::Branch(delete(false)))]
        );
        app.update(Message::Core(Event::BranchDone {
            op: delete(false),
            result: Err(BranchFailure::NotMerged),
        }));
        assert!(matches!(
            &app.popup,
            Some(Popup::Confirm { title, .. }) if title == "Force delete branch"
        ));
        assert_eq!(
            key(&mut app, "<enter>"),
            [Effect::Core(Command::Branch(delete(true)))]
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
            Some(&Effect::Core(Command::Branch(BranchOp::CheckoutRemote(
                "origin/topic".into()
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
                &app.popup,
                Some(Popup::Prompt { title, .. }) if title == "Branch name:"
            ));
            type_text(app, name);
            key(app, "<enter>")
        };
        let checkout = |name: &str| {
            [Effect::Core(Command::Branch(BranchOp::Checkout(
                name.into(),
            )))]
        };
        assert_eq!(by_name(&mut app, "feature"), checkout("feature"));
        assert_eq!(
            by_name(&mut app, "origin/topic"),
            [Effect::Core(Command::Branch(BranchOp::CheckoutRemote(
                "origin/topic".into()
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
            &app.popup,
            Some(Popup::Confirm { title, prompt, .. }) if title == "Branch not found"
                && prompt == "Branch not found. Create a new branch named fix/typo?"
        ));
        assert_eq!(
            key(&mut app, "<enter>"),
            [Effect::Core(Command::Branch(BranchOp::Create {
                name: "fix/typo".into(),
                base: Some("refs/heads/main".into())
            }))],
            "off the selected branch"
        );

        assert_eq!(
            key(&mut app, "-"),
            [Effect::Core(Command::Branch(BranchOp::CheckoutPrevious))]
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
            Some(&Effect::Core(Command::Branch(BranchOp::Checkout(
                "feature".into()
            )))),
            "git would refuse to make another branch of that name"
        );
    }

    fn app_on_branch(upstream: Option<poorgit_git::Upstream>, pushes_to_current: bool) -> App {
        let mut app = empty_app();
        app.update(Message::Core(Event::Refreshed(Ok(Box::new(Snapshot {
            head: Head::Branch("topic".into()),
            branches: vec![Branch {
                upstream,
                ..branch("topic", true)
            }],
            remotes: vec![Remote {
                name: "fork".into(),
                url: String::new(),
                branches: vec![],
            }],
            pushes_to_current,
            ..empty_snapshot(vec![file(b" M", "a")])
        })))));
        app
    }

    fn tracking(ahead: usize, behind: usize) -> Option<poorgit_git::Upstream> {
        Some(poorgit_git::Upstream {
            reference: "refs/remotes/fork/topic".into(),
            remote: "fork".into(),
            branch: "topic".into(),
            status: UpstreamStatus::Tracking { ahead, behind },
        })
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
        })
    }

    fn push_effect(lease: Option<Lease>, target: PushTarget) -> Vec<Effect> {
        vec![Effect::Core(Command::Sync(SyncOp::Push {
            branch: "topic".into(),
            lease,
            target,
        }))]
    }

    #[test]
    fn fast_forwards_the_selected_branch() {
        for upstream in [tracking(0, 2), tracking(2, 2), tracking(0, 0)] {
            let mut app = app_on_branch(upstream, false);
            key(&mut app, "3");
            assert_eq!(
                key(&mut app, "f"),
                [Effect::Core(Command::Sync(SyncOp::FastForward(vec![
                    "topic".into()
                ])))]
            );
            assert_eq!(app.branch_operation("topic"), Some("Fast-forwarding"));
            assert_eq!(app.popup, None);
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
            [Effect::Core(Command::Sync(SyncOp::FastForward(vec![
                "a".into(),
                "b".into()
            ])))]
        );
        app.syncing = None;
        key(&mut app, "<shift+down>");
        assert_eq!(key(&mut app, "f"), []);
        assert!(matches!(
            &app.popup,
            Some(Popup::Alert { message, .. })
                if message == "Cannot fast-forward a branch with commits to push"
        ));
    }

    /// Branches `main`, checked out, and `feature`, which track `origin`'s `main` and `topic`,
    /// with `origin` the fork `https://github.com/fork/repo` and `upstream` its parent.
    fn app_with_pull_requests() -> App {
        let tracking = |branch: &str| {
            Some(poorgit_git::Upstream {
                reference: format!("refs/remotes/origin/{branch}"),
                remote: "origin".into(),
                branch: branch.into(),
                status: UpstreamStatus::Tracking {
                    ahead: 0,
                    behind: 0,
                },
            })
        };
        let mut app = app_with_branches();
        app.branches.items[0].upstream = tracking("main");
        app.branches.items[1].upstream = tracking("topic");
        let remote = |name: &str, url: &str, branches: &[&str]| Remote {
            name: name.into(),
            url: url.into(),
            branches: branches
                .iter()
                .map(|&branch| poorgit_git::RemoteBranch {
                    name: branch.into(),
                    hash: format!("{branch}-hash"),
                    timestamp: 0,
                })
                .collect(),
        };
        app.remotes.items = vec![
            remote("origin", "git@github.com:fork/repo.git", &["main", "topic"]),
            remote(
                "upstream",
                "https://github.com/parent/repo",
                &["dev", "main"],
            ),
        ];
        // Forgets the fetch the branches' first refresh started.
        app.pull_requests = PullRequests::default();
        app
    }

    fn alert_message(app: &App) -> Option<&str> {
        match &app.popup {
            Some(Popup::Alert { message, .. }) => Some(message),
            _ => None,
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
        app.popup = None;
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
            matches!(&app.popup, Some(Popup::Menu(menu)) if menu.title == "Select target remote")
        );
        assert_eq!(
            menu_labels(&app),
            [(None, "origin".into()), (None, "upstream".into())]
        );
        key(&mut app, "j");
        assert_eq!(key(&mut app, "<enter>"), []);
        assert!(matches!(&app.popup, Some(Popup::Menu(menu)) if menu.title == "topic → upstream/"));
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
        assert!(matches!(&app.popup, Some(Popup::Menu(menu)) if menu.title == "main → origin/"));
        app.popup = None;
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
            assert_eq!(app.popup, None, "{pull_request_key}");
        }
    }

    /// `app_with_pull_requests`, with pull request 7 fetched for `feature`.
    fn app_with_a_pull_request() -> App {
        let mut app = app_with_pull_requests();
        refresh_pull_requests(&mut app);
        let fetched = Fetched::Found(vec![fetched_pull_request("topic", "fork", 7)]);
        app.update(Message::Core(Event::PullRequestsFetched(Ok(fetched))));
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

    /// The commits panel of `commits_panel(3)` on branch `topic`, whose pull request 7 is cached,
    /// focused on the diff of `c0`, the branch's head, at its deleted line.
    fn app_over_a_pull_requests_diff() -> App {
        let mut app = commits_panel(3);
        app.config.gui.use_hunk_mode_in_diff_view = false;
        app.branches.items = vec![Branch {
            name: "topic".into(),
            hash: "c0".into(),
            head: true,
            detached: false,
            timestamp: 0,
            upstream: Some(poorgit_git::Upstream {
                reference: "refs/remotes/origin/topic".into(),
                remote: "origin".into(),
                branch: "topic".into(),
                status: UpstreamStatus::Tracking {
                    ahead: 0,
                    behind: 0,
                },
            }),
        }];
        app.remotes.items = vec![Remote {
            name: "origin".into(),
            url: "git@github.com:fork/repo.git".into(),
            branches: Vec::new(),
        }];
        let cached = vec![fetched_pull_request("topic", "fork", 7)];
        app.update(Message::Core(Event::PullRequestsCached(Ok(cached))));
        let request = pending_request(&app);
        let diff = "diff --git a/file1 b/file1\n--- a/file1\n+++ b/file1\n@@ -1,2 +1,2 @@\n one\n-two\n+TWO";
        rendered(&mut app, &request, 0, text_rows(diff), true);
        key(&mut app, "0");
        app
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
        app.commits.items[0].status = CommitStatus::Unpushed;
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
                what: "Pull request URL",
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
                what: "Pull request URL",
            }]
        );
        let effects = app.update(Message::Copied {
            what: "Pull request URL",
            result: Ok(()),
        });
        assert_eq!(
            app.statuses.shown().map(|status| status.message.as_str()),
            Some("Pull request URL copied to clipboard")
        );
        assert!(matches!(effects[..], [Effect::ExpireStatus { .. }]));
    }

    /// Refreshes, reading the branches and remotes the app has, giving the fetch of their pull
    /// requests that follows, if any.
    fn refresh_pull_requests(app: &mut App) -> Option<Fetch> {
        let effects = app.update(Message::Core(Event::Refreshed(Ok(Box::new(Snapshot {
            branches: app.branches.items.clone(),
            remotes: app.remotes.items.clone(),
            ..empty_snapshot(vec![])
        })))));
        effects.into_iter().find_map(|effect| match effect {
            Effect::Core(Command::FetchPullRequests(fetch)) => Some(fetch),
            _ => None,
        })
    }

    fn fetched_pull_request(head: &str, owner: &str, number: u64) -> PullRequest {
        PullRequest {
            head_ref_name: head.into(),
            head_owner: owner.into(),
            number,
            title: format!("PR {number}"),
            state: poorgit_hosting::pull_request::State::Open,
            checks: None,
            url: format!("https://github.com/parent/repo/pull/{number}"),
            provider: poorgit_hosting::Provider::GitHub,
        }
    }

    fn logged_commands(app: &App) -> Vec<&str> {
        app.command_log
            .entries
            .iter()
            .filter_map(|entry| match entry {
                command_log::Entry::Command(command) => Some(command.as_str()),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn fetches_pull_requests_once_the_branches_are_read_and_again_once_their_upstreams_change() {
        let mut app = app_with_pull_requests();
        assert_eq!(
            app.start()[0],
            Effect::Core(Command::LoadCachedPullRequests)
        );
        let fetch = refresh_pull_requests(&mut app).expect("fetched at the first refresh");
        let remotes: Vec<_> = fetch.remotes.iter().map(|remote| &remote.name).collect();
        assert_eq!(remotes, ["origin", "upstream"]);
        assert_eq!(fetch.branches, ["main", "topic"]);
        // Not while one is under way, nor for what was fetched.
        assert_eq!(refresh_pull_requests(&mut app), None);
        let fetched = Fetched::Found(vec![fetched_pull_request("topic", "fork", 7)]);
        app.update(Message::Core(Event::PullRequestsFetched(Ok(fetched))));
        assert_eq!(app.pull_requests.of("feature").map(|pr| pr.number), Some(7));
        assert_eq!(app.pull_requests.of("main"), None);
        assert_eq!(refresh_pull_requests(&mut app), None);
        app.branches.items[0].upstream = None;
        let fetch = refresh_pull_requests(&mut app).expect("fetched for the new upstreams");
        assert_eq!(fetch.branches, ["topic"]);
    }

    #[test]
    fn fetches_pull_requests_again_after_any_fetch_or_a_refresh_asked_for() {
        let mut app = app_with_pull_requests();
        refresh_pull_requests(&mut app);
        app.update(Message::Core(Event::PullRequestsFetched(Ok(
            Fetched::NoRemotes,
        ))));
        // In the branches panel, `R` renames.
        key(&mut app, "2");
        assert_eq!(key(&mut app, "R"), [Effect::Core(Command::Refresh)]);
        assert!(refresh_pull_requests(&mut app).is_some());
        app.update(Message::Core(Event::PullRequestsFetched(Ok(
            Fetched::NoRemotes,
        ))));
        app.update(Message::Core(Event::Synced {
            op: SyncOp::Fetch,
            result: Ok(()),
        }));
        assert!(refresh_pull_requests(&mut app).is_some());
        app.update(Message::Core(Event::PullRequestsFetched(Ok(
            Fetched::NoRemotes,
        ))));
        app.update(Message::Core(Event::Fetched));
        assert!(
            refresh_pull_requests(&mut app).is_some(),
            "after a background fetch"
        );
    }

    #[test]
    fn logs_a_failed_fetch_and_tries_again_only_once_asked_to() {
        let mut app = app_with_pull_requests();
        refresh_pull_requests(&mut app);
        app.update(Message::Core(Event::PullRequestsFetched(Err(
            "API rate limit exceeded".into(),
        ))));
        assert_eq!(app.popup, None);
        assert_eq!(app.notice, None);
        assert_eq!(
            logged_commands(&app),
            ["Error fetching pull requests from GitHub: API rate limit exceeded"]
        );
        // Not at every timed refresh, as a network that is down would fill the log.
        assert_eq!(refresh_pull_requests(&mut app), None);
        app.update(Message::Core(Event::Synced {
            op: SyncOp::Fetch,
            result: Ok(()),
        }));
        assert!(refresh_pull_requests(&mut app).is_some());
    }

    #[test]
    fn heads_a_branchs_log_with_its_pull_request_unless_a_main_branchs_is_done_with() {
        let mut app = app_with_pull_requests();
        refresh_pull_requests(&mut app);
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
        let fetched = Fetched::Found(vec![open.clone(), merged]);
        let expected = branches::pull_request_header(&open, &app.forges, &app.theme.palette, None);
        assert_eq!(
            header(app.update(Message::Core(Event::PullRequestsFetched(Ok(
                fetched.clone()
            ))))),
            Some(Some(expected))
        );
        refresh_pull_requests(&mut app);
        let request = pending_request(&app);
        rendered(&mut app, &request, 0, Vec::new(), true);
        assert_eq!(
            header(app.update(Message::Core(Event::PullRequestsFetched(Ok(fetched))))),
            None,
            "the same header isn't rendered again"
        );
        assert_eq!(header(key(&mut app, "k")), Some(None));
    }

    #[test]
    fn asks_once_which_remote_pull_requests_go_into() {
        let mut app = app_with_pull_requests();
        let fetch = refresh_pull_requests(&mut app).expect("fetched at the first refresh");
        let ask = || {
            Message::Core(Event::PullRequestsFetched(Ok(Fetched::AskBase(
                fetch.remotes.clone(),
            ))))
        };
        app.update(ask());
        assert!(matches!(
            &app.popup,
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
            [Effect::Core(Command::SetGithubBaseRemote(
                "upstream".into()
            ))]
        );
        assert_eq!(
            app.update(Message::Core(Event::GithubBaseRemoteSet(Ok(())))),
            [Effect::Core(Command::Refresh)]
        );
        assert!(refresh_pull_requests(&mut app).is_some());
        app.update(ask());
        assert_eq!(app.popup, None);
    }

    /// Open pull request `number`, between commits `base` and `head` followed by its number.
    fn reviewable(app: &App, number: u64) -> Reviewable {
        let remotes = [("upstream", app.remotes.items[1].url.as_str())];
        Reviewable {
            repo: app.forges.remotes(remotes, &app.config.services)[0]
                .repo
                .clone(),
            id: format!("PR_{number}"),
            summary: fetched_pull_request("topic", "fork", number),
            author: "contributor".into(),
            body: String::new(),
            base: "base".into(),
            head: format!("head{number}"),
            pending: 0,
        }
    }

    fn load_reviews(app: &mut App, numbers: &[u64]) -> Vec<Effect> {
        let pull_requests = numbers.iter().map(|&it| reviewable(app, it)).collect();
        reviews_loaded(app, pull_requests)
    }

    fn reviews_loaded(app: &mut App, pull_requests: Vec<Reviewable>) -> Vec<Effect> {
        app.update(Message::Core(Event::ReviewsLoaded(Ok(Fetched::Found(
            reviews::Loaded {
                remote: "upstream".into(),
                pull_requests,
            },
        )))))
    }

    fn review_commits(number: u64) -> reviews::Commits {
        reviews::Commits {
            remote: "upstream".into(),
            base: "base".into(),
            head: format!("head{number}"),
        }
    }

    fn review_commits_fetched(
        app: &mut App,
        number: u64,
        merge_base: Result<&str, &str>,
    ) -> Vec<Effect> {
        app.update(Message::Core(Event::ReviewCommitsFetched {
            commits: review_commits(number),
            merge_base: merge_base.map(Into::into).map_err(Into::into),
        }))
    }

    fn review_source(number: u64) -> Source {
        Source::CommitRange {
            first: "base".into(),
            parent: Some("start".into()),
            last: format!("head{number}"),
        }
    }

    /// The pull requests tab, loading, over the remotes of `app_with_pull_requests`.
    fn app_loading_reviews() -> App {
        let mut app = app_with_pull_requests();
        let effects = key(&mut app, "[");
        assert_eq!(app.view(Panel::Branches), View::PullRequests);
        let Some(Effect::Core(Command::LoadReviews(remotes))) = effects.last() else {
            panic!("{effects:?}");
        };
        let remotes: Vec<_> = remotes.iter().map(|remote| &remote.name).collect();
        assert_eq!(remotes, ["origin", "upstream"]);
        app
    }

    /// The pull requests tab, showing the diff of the first of `numbers`.
    fn app_reviewing(numbers: &[u64]) -> App {
        let mut app = app_loading_reviews();
        load_reviews(&mut app, numbers);
        review_commits_fetched(&mut app, numbers[0], Ok("start"));
        let request = pending_request(&app);
        assert_eq!(request.source, review_source(numbers[0]));
        rendered(
            &mut app,
            &request,
            0,
            plain_rows(&forty_hunks(&[]), 0),
            true,
        );
        app
    }

    #[test]
    fn diffs_the_selected_pull_request_once_its_commits_are_fetched() {
        let mut app = app_loading_reviews();
        assert_eq!(shown_status(&app).as_deref(), Some("Loading pull requests"));
        assert!(app.reviews.awaits_list());
        assert_eq!(
            load_reviews(&mut app, &[7, 6, 5]),
            [
                Effect::Core(Command::FetchReviewCommits(review_commits(7))),
                Effect::Core(Command::LoadReviewThreads(Box::new(reviewable(&app, 7))))
            ]
        );
        assert_eq!(shown_status(&app), None);
        assert!(!app.reviews.awaits_list());
        assert!(app.main.loading);
        let effects = review_commits_fetched(&mut app, 7, Ok("start"));
        assert_eq!(render_into(&effects, PaneId::Main).source, review_source(7));

        // Only the commits of the one stopped at are fetched, once those under way are.
        assert_eq!(
            key(&mut app, "j").last(),
            Some(&Effect::Core(Command::FetchReviewCommits(review_commits(
                6
            ))))
        );
        assert!(app.main.loading);
        assert_eq!(key(&mut app, "j"), []);
        assert_eq!(
            review_commits_fetched(&mut app, 6, Ok("start")),
            [Effect::Core(Command::FetchReviewCommits(review_commits(5)))]
        );
        let effects = key(&mut app, "k");
        assert_eq!(
            render_into(&effects, PaneId::Main).source,
            review_source(6),
            "fetched already"
        );
    }

    #[test]
    fn says_why_a_pull_requests_commits_cannot_be_fetched_and_tries_again_once_asked_to() {
        let mut app = app_loading_reviews();
        load_reviews(&mut app, &[7, 6]);
        assert_eq!(review_commits_fetched(&mut app, 7, Err("no network")), []);
        assert_eq!(app.notice.as_deref(), Some("no network"));
        assert!(!app.main.loading && app.main.shown.is_none());
        key(&mut app, "j");
        review_commits_fetched(&mut app, 6, Ok("start"));
        assert_eq!(app.notice, None);
        key(&mut app, "k");
        assert_eq!(app.notice.as_deref(), Some("no network"));

        let effects = key(&mut app, "R");
        assert!(matches!(
            &effects[..],
            [
                Effect::Core(Command::Refresh),
                Effect::Core(Command::LoadReviews(_))
            ]
        ));
        assert_eq!(
            key(&mut app, "R"),
            [Effect::Core(Command::Refresh)],
            "they are being loaded already"
        );
        assert!(
            matches!(
                &load_reviews(&mut app, &[7, 6])[..],
                [Effect::Core(Command::LoadReviews(_)), Effect::Core(Command::FetchReviewCommits(commits))]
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
            let selected = app.reviews.list.selected();
            selected.map(|it| it.summary.number)
        };
        assert_eq!(selected(&app), Some(6));
        app.update(Message::Core(Event::ReviewsLoaded(
            Err("no network".into()),
        )));
        assert_eq!(app.notice.as_deref(), Some("no network"));
        assert_eq!(selected(&app), Some(6), "the last ones loaded stay");
    }

    #[test]
    fn asks_which_remote_to_list_the_pull_requests_of() {
        let mut app = app_loading_reviews();
        app.update(Message::Core(Event::ReviewsLoaded(Ok(Fetched::NoRemotes))));
        assert_eq!(
            app.notice.as_deref(),
            Some("No remote is on GitHub with gh logged in to its host")
        );
        let Some(Effect::Core(Command::LoadReviews(remotes))) = key(&mut app, "R").pop() else {
            panic!("not loaded again");
        };
        app.update(Message::Core(Event::ReviewsLoaded(Ok(Fetched::AskBase(
            remotes,
        )))));
        assert!(matches!(
            &app.popup,
            Some(Popup::Menu(menu)) if menu.title == "Select base repository for pull requests"
        ));
        key(&mut app, "<enter>");
        assert!(matches!(
            &app.update(Message::Core(Event::GithubBaseRemoteSet(Ok(()))))[..],
            [
                Effect::Core(Command::Refresh),
                Effect::Core(Command::LoadReviews(_))
            ]
        ));
    }

    #[test]
    fn opens_the_selected_pull_request_to_review_or_in_the_browser() {
        let mut app = app_reviewing(&[7, 6]);
        assert_eq!(
            hint_names(&app),
            ["Review", "Submit review", "Open in browser"]
        );
        assert_eq!(app.pane_title(PaneId::Main), "#7 · PR 7");
        assert_eq!(
            key(&mut app, "G"),
            [Effect::OpenLink(
                "https://github.com/parent/repo/pull/7".into()
            )]
        );
        review_diff(&mut app);
        assert!(app.main_focused);
        // Its commits aren't the checked-out branch's, to discard lines of or open at a line.
        let actions: Vec<_> = app
            .bindings()
            .0
            .into_iter()
            .map(|(_, action)| action)
            .collect();
        assert!(!actions.contains(&Action::DiscardLines));
        assert!(!actions.contains(&Action::OpenPullRequestAtLine));
    }

    /// Focuses the diff of the pull request selected in the list.
    fn review_diff(app: &mut App) {
        key(app, "0");
        key(app, "]");
        assert_eq!(app.review_tab(), Some(reviews::Tab::Diff));
    }

    /// The files of pull request 7, of which `viewed` are the states, with `src/a.rs` selected.
    fn app_with_review_files(viewed: &[(&str, ViewedState)]) -> App {
        let mut app = app_reviewing(&[7, 6]);
        assert_eq!(
            key(&mut app, "<enter>"),
            [
                Effect::Core(Command::LoadReviewFiles {
                    commits: review_commits(7),
                    merge_base: "start".into()
                }),
                Effect::Core(Command::LoadViewedFiles(Box::new(reviewable(&app, 7)))),
            ],
            "the whole diff goes on showing"
        );
        assert_eq!(app.view(Panel::Branches), View::ReviewFiles);
        review_files_loaded(&mut app, 7);
        viewed_loaded(&mut app, viewed);
        for _ in 0..3 {
            key(&mut app, "j");
        }
        assert_eq!(selected_review_path(&app), "src/a.rs");
        app
    }

    fn review_files_loaded(app: &mut App, number: u64) -> Vec<Effect> {
        let files = ["README.md", "src/a.rs", "src/b.rs", "test.rs"];
        app.update(Message::Core(Event::ReviewFilesLoaded {
            commits: review_commits(number),
            files: Ok(files.map(|path| file(b"M ", path)).to_vec()),
        }))
    }

    fn viewed_loaded(app: &mut App, viewed: &[(&str, ViewedState)]) -> Vec<Effect> {
        let viewed = viewed.iter().map(|(path, state)| ((*path).into(), *state));
        app.update(Message::Core(Event::ViewedFilesLoaded {
            id: "PR_7".into(),
            viewed: Ok(viewed.collect()),
        }))
    }

    fn marked_viewed(app: &mut App, result: Result<(), String>) -> Vec<Effect> {
        app.update(Message::Core(Event::MarkedViewed {
            id: "PR_7".into(),
            result,
        }))
    }

    fn selected_review_path(app: &App) -> String {
        app.focused_node()
            .map(|node| node.path().to_string())
            .unwrap_or_default()
    }

    fn viewed_count(app: &App) -> Option<(usize, usize)> {
        app.reviews.files()?.viewed_count()
    }

    fn marks(paths: &[&str], viewed: bool) -> impl Fn(&App) -> Effect {
        let paths: Vec<_> = paths.iter().map(ToString::to_string).collect();
        move |app| {
            Effect::Core(Command::MarkViewed {
                pull_request: Box::new(reviewable(app, 7)),
                paths: paths.clone(),
                viewed,
            })
        }
    }

    const UNVIEWED: [(&str, ViewedState); 4] = [
        ("README.md", ViewedState::Viewed),
        ("src/a.rs", ViewedState::Unviewed),
        ("src/b.rs", ViewedState::ChangedSince),
        ("test.rs", ViewedState::Unviewed),
    ];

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
                "Submit review",
                "Open in browser",
                "Exit subview"
            ]
        );
        key(&mut app, "j");
        rendered(
            &mut app,
            &request,
            0,
            plain_rows(&forty_hunks(&[]), 0),
            true,
        );
        key(&mut app, "<enter>");
        assert!(app.main_focused);
        assert!(
            app.bindings()
                .0
                .iter()
                .any(|(_, it)| *it == Action::Comment),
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
        assert_eq!(key(&mut app, "<space>"), [marks(&["src/a.rs"], true)(&app)]);
        assert_eq!(viewed_count(&app), Some((2, 4)), "at once");
        assert_eq!(marked_viewed(&mut app, Ok(())), []);

        assert_eq!(
            key(&mut app, "<space>"),
            [marks(&["src/a.rs"], false)(&app)]
        );
        assert_eq!(viewed_count(&app), Some((1, 4)));
        let refused = "#7 has new commits. Refresh to see them";
        let load = Effect::Core(Command::LoadViewedFiles(Box::new(reviewable(&app, 7))));
        assert!(marked_viewed(&mut app, Err(refused.into())).contains(&load));
        assert!(app.popup.is_some());
        viewed_loaded(&mut app, &UNVIEWED);
        assert_eq!(viewed_count(&app), Some((1, 4)));
    }

    #[test]
    fn marks_the_files_of_a_directory_that_are_yet_to_be_viewed() {
        let mut app = app_with_review_files(&[
            ("README.md", ViewedState::Unviewed),
            ("src/a.rs", ViewedState::Viewed),
            ("src/b.rs", ViewedState::ChangedSince),
        ]);
        key(&mut app, "k");
        assert_eq!(key(&mut app, "<space>"), [marks(&["src/b.rs"], true)(&app)]);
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
        let load = Effect::Core(Command::LoadViewedFiles(Box::new(reviewable(&app, 7))));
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
        assert_eq!(app.notice.as_deref(), Some("You have viewed every file"));
    }

    #[test]
    fn loads_which_files_are_viewed_only_when_that_can_have_changed() {
        let mut app = app_with_review_files(&UNVIEWED);
        let loads = |effects: &[Effect]| {
            effects
                .iter()
                .any(|effect| matches!(effect, Effect::Core(Command::LoadViewedFiles(_))))
        };
        assert!(!loads(
            &app.update(Message::Core(Event::CommentDeleted(Ok(()))))
        ));
        assert!(loads(&key(&mut app, "R")));
        viewed_loaded(&mut app, &UNVIEWED);

        let mut newer = reviewable(&app, 7);
        newer.head = "newer".into();
        reviews_loaded(&mut app, vec![newer]);
        let commits = reviews::Commits {
            head: "newer".into(),
            ..review_commits(7)
        };
        app.update(Message::Core(Event::ReviewCommitsFetched {
            commits: commits.clone(),
            merge_base: Ok("start".into()),
        }));
        assert!(loads(&app.update(Message::Core(
            Event::ReviewFilesLoaded {
                commits,
                files: Ok(vec![file(b"M ", "src/a.rs")]),
            }
        ))));
    }

    #[test]
    fn lists_the_files_again_once_the_pull_request_has_new_commits() {
        let mut app = app_with_review_files(&UNVIEWED);
        let mut newer = reviewable(&app, 7);
        newer.head = "newer".into();
        reviews_loaded(&mut app, vec![newer.clone()]);
        let marked = key(&mut app, "<space>");
        assert_eq!(
            marked,
            [marks(&["src/a.rs"], true)(&app)],
            "of the commit whose files are listed, for the forge to refuse"
        );
        let commits = reviews::Commits {
            head: "newer".into(),
            ..review_commits(7)
        };
        let effects = app.update(Message::Core(Event::ReviewCommitsFetched {
            commits: commits.clone(),
            merge_base: Ok("start".into()),
        }));
        assert!(effects.contains(&Effect::Core(Command::LoadReviewFiles {
            commits: commits.clone(),
            merge_base: "start".into()
        })));
        app.update(Message::Core(Event::ReviewFilesLoaded {
            commits,
            files: Ok(vec![file(b"A ", "new.rs"), file(b"M ", "src/a.rs")]),
        }));
        assert_eq!(selected_review_path(&app), "src/a.rs", "stays selected");
    }

    #[test]
    fn closes_the_files_of_a_pull_request_that_is_no_longer_open() {
        let mut app = app_with_review_files(&UNVIEWED);
        load_reviews(&mut app, &[6]);
        assert_eq!(app.view(Panel::Branches), View::PullRequests);
        assert!(app.notice.is_some());
    }

    fn text_box(app: &App) -> &TextBox {
        match &app.popup {
            Some(Popup::TextBox(text_box)) => text_box,
            popup => panic!("{popup:?}"),
        }
    }

    /// What the key that sends the box sends.
    fn sent(app: &mut App) -> Box<ReviewRequest> {
        match &key(app, "<ctrl+s>")[..] {
            [Effect::Core(Command::Review(request))] => request.clone(),
            effects => panic!("{effects:?}"),
        }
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
        assert_eq!(app.popup, None);
        key(&mut app, "t");
        assert_eq!(text_box(&app).input.text(), "Why\nnot?\nReally");

        let written = text_box(&app).input.clone();
        let request = sent(&mut app);
        assert_eq!(app.popup, None);
        assert_eq!(shown_status(&app).as_deref(), Some("Sending to GitHub"));
        app.update(Message::Core(Event::Reviewed {
            request,
            result: Err("no network".into()),
        }));
        assert_eq!(text_box(&app).failed.as_deref(), Some("no network"));
        assert_eq!(text_box(&app).input, written);

        let request = sent(&mut app);
        let effects = app.update(Message::Core(Event::Reviewed {
            request,
            result: Ok(()),
        }));
        assert!(matches!(effects[0], Effect::Core(Command::LoadReviews(_))));
        assert_eq!(
            shown_status(&app).as_deref(),
            Some("Added to your pending review of #7")
        );
        key(&mut app, "t");
        assert_eq!(text_box(&app).input.text(), "");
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

    fn comment(body: &str, is_pending: bool) -> Comment {
        Comment {
            id: format!("id of {body}"),
            author: "somebody".into(),
            created: 0,
            body: body.into(),
            is_pending,
        }
    }

    fn threads_loaded(app: &mut App, number: u64, head: &str, threads: Vec<Thread>) -> Vec<Effect> {
        app.update(Message::Core(Event::ReviewThreadsLoaded {
            id: format!("PR_{number}"),
            threads: Ok(Threads {
                head: head.into(),
                threads,
                remarks: Vec::new(),
            }),
        }))
    }

    /// The rows of the main pane with a mark, and the marks.
    fn marked_rows(app: &App) -> Vec<(usize, ThreadState)> {
        let rows = app.main.shown.as_ref().map_or(0, |shown| shown.rows.len());
        let marks = app.thread_marks(PaneId::Main, 0..rows);
        let marks = marks.expect("a gutter").into_iter().enumerate();
        marks
            .filter_map(|(row, mark)| Some((row, mark?.state)))
            .collect()
    }

    /// The new line of the first row of the main pane that adds one, and the row.
    fn first_added(app: &App) -> (u32, usize) {
        let shown = app.main.shown.as_ref().expect("a diff");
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
        assert_eq!((app.review_tab(), app.main_focused), (Some(Diff), true));
        assert!(app.main.selection.is_some());
        key(&mut app, "<esc>");
        assert_eq!((app.review_tab(), app.main_focused), (Some(Diff), false));
        key(&mut app, "j");
        assert_eq!(app.review_tab(), Some(Description));

        key(&mut app, "0");
        assert_eq!(
            (app.review_tab(), app.main_focused),
            (Some(Description), true)
        );
        key(&mut app, "t");
        key(&mut app, "v");
        assert_eq!((&app.popup, app.main.selection), (&None, None));
        key(&mut app, "]");
        assert_eq!(app.review_tab(), Some(Diff));
        key(&mut app, "[");
        assert_eq!(app.review_tab(), Some(Description));
        key(&mut app, "<esc>");
        assert!(!app.main_focused);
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
        app.update(Message::Core(Event::ReviewThreadsLoaded {
            id: "PR_7".into(),
            threads: Ok(threads),
        }));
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
        assert_eq!(app.popup, None, "the comment is still on the tab");
        key(&mut app, "d");
        assert!(matches!(
            &app.popup,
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
        assert_eq!((app.review_tab(), app.main_focused), (Some(Diff), true));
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
        assert_eq!(app.reviews.offset, app.config.gui.scroll_height);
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
            assert_eq!(app.reviews.offset, offset, "{label}");
        }
    }

    #[test]
    fn marks_the_comments_on_the_commit_shown() {
        use ThreadState::{Open, Pending, Resolved};
        let mut app = app_reviewing(&[7, 6]);
        let request = &app.main.shown.as_ref().expect("a diff").request;
        assert_eq!(
            request.columns + view::GUTTER_WIDTH,
            view::inner(app.areas().main).width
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
        let load = Effect::Core(Command::LoadReviewThreads(Box::new(reviewable(&app, 7))));
        assert_eq!(effects.last(), Some(&load));
        assert_eq!(marked_rows(&app), [(row, Pending)]);
        threads_loaded(&mut app, 7, "newer", threads(&[Open]));
        assert_eq!(marked_rows(&app), []);

        // One asked for before the last time everything was is out of date.
        assert_eq!(key(&mut app, "R").last(), Some(&load));
        assert_eq!(key(&mut app, "R"), [Effect::Core(Command::Refresh)]);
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
        let reading = |app: &App| match &app.popup {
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
        assert_eq!(app.popup, None);
        assert!(app.main_focused);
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
        let reading = app.popup.clone();
        key(&mut app, "t");
        assert_eq!(text_box(&app).title, format!("Reply on #7 · file1 R{line}"));
        type_text(&mut app, "Because");
        key(&mut app, "<esc>");
        assert_eq!(app.popup, reading);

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
        app.update(Message::Core(Event::Reviewed {
            request,
            result: Ok(()),
        }));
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
        let reading = |app: &App| match &app.popup {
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
            app.main.selection = Some(Selection::line(selected));
            key(&mut app, "<enter>");
            assert_eq!(reading(&app), first, "row {selected}");
            key(&mut app, "<esc>");
        }
        app.main.selection = Some(Selection::line(row));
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
        app.main.swaps += 1;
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
            Effect::Core(Command::DeleteComment {
                pull_request: Box::new(reviewable(app, 7)),
                id: format!("id of {body}"),
            })
        };
        key(&mut app, "R");
        threads_loaded(&mut app, 7, "head7", vec![submitted, pending("one")]);
        key(&mut app, "d");
        assert!(matches!(
            &app.popup,
            Some(Popup::Confirm { prompt, .. }) if prompt == "one"
        ));
        let expected = delete(&app, "one");
        assert_eq!(key(&mut app, "<enter>"), [expected]);
        assert_eq!(shown_status(&app).as_deref(), Some("Deleting"));
        app.update(Message::Core(Event::CommentDeleted(Ok(()))));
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
                &app.popup,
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
            app.update(Message::Core(Event::Reviewed {
                request,
                result: Ok(()),
            }));
            assert_eq!(shown_status(&app).as_deref(), Some(toast));
            load_reviews(&mut app, &[7]);
        }
    }

    #[test]
    fn filters_the_pull_requests_by_title_author_and_number() {
        let mut app = app_reviewing(&[17, 26, 5]);
        app.reviews.list.items[2].author = "somebody".into();
        for (filter, shown) in [("PR 2", vec![26]), ("somebody", vec![5]), ("17", vec![17])] {
            app.set_filter(Searched::View(View::PullRequests), filter, true);
            let numbers: Vec<_> = app
                .reviews
                .list
                .shown_from(0)
                .map(|it| it.summary.number)
                .collect();
            assert_eq!(numbers, shown);
        }
    }

    #[test]
    fn shows_cached_pull_requests_until_a_fetch_answers() {
        let mut app = app_with_pull_requests();
        let cached = vec![fetched_pull_request("topic", "fork", 3)];
        app.update(Message::Core(Event::PullRequestsCached(Ok(cached.clone()))));
        assert_eq!(app.pull_requests.of("feature").map(|pr| pr.number), Some(3));
        refresh_pull_requests(&mut app);
        app.update(Message::Core(Event::PullRequestsFetched(Ok(
            Fetched::NoRemotes,
        ))));
        assert_eq!(app.pull_requests.of("feature"), None);
        app.update(Message::Core(Event::PullRequestsCached(Ok(cached))));
        assert_eq!(app.pull_requests.of("feature"), None);
    }

    fn merge_planned(app: &mut App, can_fast_forward: bool, preference: FastForwardPreference) {
        app.update(Message::Core(Event::MergePlanned {
            branch: "feature".into(),
            plan: Ok(MergePlan {
                can_fast_forward,
                preference,
            }),
        }));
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
        let alert = |app: &mut App| match app.popup.take() {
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

    #[test]
    fn keeps_what_is_typed_when_something_else_wants_to_open() {
        let mut app = app_with_branches();
        key(&mut app, "n");
        type_text(&mut app, "topic");
        let opened = app.popup.clone();
        let credential = Credential::Password;
        app.update(Message::Core(Event::BranchDone {
            op: deleting(&["feature"], false, LeftWorktrees::None),
            result: Err(BranchFailure::NotMerged),
        }));
        app.update(Message::Core(Event::Rebased {
            op: RebaseOp::Step(Operation::Merge, OperationStep::Continue),
            result: conflicts(Operation::Merge),
        }));
        app.update(Message::CommitMessageLoaded {
            hash: "gone".into(),
            then: MessageFor::Reword,
            result: Ok("message".into()),
        });
        app.update(Message::Core(Event::CredentialRequested(credential)));
        assert_eq!(app.popup, opened);

        key(&mut app, "<esc>");
        assert!(matches!(app.popup, Some(Popup::Credential { .. })));
        key(&mut app, "<esc>");
        assert_eq!(confirm_title(&app), Some("Force delete branch"));
        key(&mut app, "<esc>");
        assert!(matches!(&app.popup, Some(Popup::Menu(menu)) if menu.title == CONFLICTS));
        key(&mut app, "<esc>");
        assert_eq!(app.popup, None);
        assert_eq!(app.notice.as_deref(), Some("The commit has changed since"));
    }

    #[test]
    fn offers_nothing_for_conflicts_resolved_while_it_waited() {
        let mut app = merging_app();
        refresh_during(&mut app, vec![file(b"UU", "a")], Some(Operation::Merge));
        key(&mut app, "c");
        app.update(Message::Core(Event::Rebased {
            op: RebaseOp::Step(Operation::Merge, OperationStep::Continue),
            result: conflicts(Operation::Merge),
        }));
        refresh_during(&mut app, vec![file(b"M ", "a")], Some(Operation::Merge));
        app.update(Message::Core(Event::ConflictsResolved(Operation::Merge)));
        key(&mut app, "<esc>");
        assert_eq!(confirm_title(&app), Some("Continue"));
        key(&mut app, "<esc>");
        assert_eq!(app.popup, None);
    }

    #[test]
    fn stays_in_the_repository_while_something_is_typed() {
        let added = || {
            Message::Core(Event::WorktreeAdded {
                path: "/wt".into(),
                result: Ok(()),
            })
        };
        let mut app = app_with_branches();
        assert!(matches!(app.update(added())[..], [Effect::OpenRepo { .. }]));
        key(&mut app, "n");
        let effects = app.update(added());
        assert!(
            matches!(effects[..], [Effect::ExpireStatus { .. }]),
            "{effects:?}"
        );
    }

    #[test]
    fn takes_no_key_meant_for_what_was_there_before_a_popup_opened() {
        let mut app = app_with_branches();
        app.update(Message::Core(Event::TagDone {
            op: TagOp::Delete("v1".into()),
            result: Err("failed".into()),
        }));
        let alert = app.popup.clone();
        assert!(matches!(alert, Some(Popup::Alert { .. })));
        for label in ["<esc>", "<enter>"] {
            key_at_once(&mut app, label);
            assert_eq!(app.popup, alert);
        }
        app.update(Message::PopupRead(1));
        key_at_once(&mut app, "<esc>");
        assert_eq!(app.popup, None);

        key_at_once(&mut app, "n");
        app.update(Message::Core(Event::TagDone {
            op: TagOp::Delete("v1".into()),
            result: Err("failed".into()),
        }));
        for opened in [false, true] {
            assert_eq!(app.popup == alert, opened);
            key_at_once(&mut app, "<esc>");
        }
        assert_eq!(app.popup, alert);
    }

    #[test]
    fn takes_keys_at_once_where_the_last_one_asked_for_the_popup() {
        let mut app = app_with_branches();
        key_at_once(&mut app, "r");
        assert_eq!(
            rebase_planned(&mut app, "refs/heads/feature", "feature", None),
            []
        );
        key_at_once(&mut app, "<esc>");
        assert_eq!(app.popup, None);

        key_at_once(&mut app, "r");
        key_at_once(&mut app, "j");
        assert_eq!(
            rebase_planned(&mut app, "refs/heads/feature", "feature", None),
            [Effect::GiveTimeToRead(1)]
        );
        key_at_once(&mut app, "<esc>");
        assert!(app.popup.is_some());
    }

    #[test]
    fn says_what_failed_once_what_was_opened_since_is_closed() {
        let mut app = app_with_branches();
        key(&mut app, "n");
        type_text(&mut app, "topic");
        let opened = app.popup.clone();
        for error in ["first", "second"] {
            app.update(Message::Core(Event::TagDone {
                op: TagOp::Delete("v1".into()),
                result: Err(error.into()),
            }));
        }
        assert_eq!(app.popup, opened);
        for error in ["first", "second"] {
            key(&mut app, "<esc>");
            assert!(matches!(&app.popup, Some(Popup::Alert { message, .. }) if message == error));
        }
        key(&mut app, "<esc>");
        assert_eq!(app.popup, None);
    }

    #[test]
    fn copies_commits_and_pastes_them_oldest_first() {
        let mut app = commits_panel(4);
        assert_eq!(key(&mut app, "V"), []);
        assert_eq!(app.notice.as_deref(), Some("No copied commits"));
        key(&mut app, "C");
        key(&mut app, "j");
        key(&mut app, "j");
        key(&mut app, "C");
        assert_eq!(app.copied.shown(), ["c0", "c2"]);
        key(&mut app, "v");
        key(&mut app, "k");
        key(&mut app, "C");
        assert_eq!(
            app.copied.shown(),
            ["c0", "c1", "c2"],
            "a range not all copied is copied"
        );
        key(&mut app, "C");
        assert_eq!(app.copied.shown(), ["c0"], "and uncopied once it is");
        key(&mut app, "<esc>");
        key(&mut app, "C");
        key(&mut app, "V");
        assert_eq!(confirm_title(&app), Some("Cherry-pick"));
        let paste = RebaseOp::CherryPick {
            hashes: vec!["c1".into(), "c0".into()],
            stash: Some("Auto-stashing changes for cherry-picking commits".into()),
        };
        assert_eq!(key(&mut app, "<enter>"), rebase_effect(paste.clone()));
        assert_eq!(shown_status(&app).as_deref(), Some("Cherry-picking"));
        app.update(Message::Core(Event::Rebased {
            op: paste.clone(),
            result: Ok(()),
        }));
        assert_eq!(
            app.copied.shown(),
            [] as [String; 0],
            "pasted, no longer marked"
        );
        key(&mut app, "V");
        assert_eq!(
            key(&mut app, "<enter>"),
            rebase_effect(paste.clone()),
            "but pasted again"
        );
        key(&mut app, "C");
        assert_eq!(
            app.copied.shown(),
            ["c1"],
            "a copy after a paste starts afresh"
        );
        app.update(Message::Core(Event::Rebased {
            op: paste,
            result: Err(RebaseFailure::NotPutBack("in the stash".into())),
        }));
        assert_eq!(app.copied.shown(), [] as [String; 0], "pasted all the same");
        assert!(
            matches!(&app.popup, Some(Popup::Alert { message, .. }) if message == "in the stash")
        );
        key(&mut app, "<esc>");
        key(&mut app, "<c-r>");
        assert_eq!(app.copied, Copied::default());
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
                target: AmendTarget::Head("c0".into()),
                attribute: AuthorChange::Reset,
            })
        );
        key(&mut app, "j");
        key(&mut app, "v");
        key(&mut app, "j");
        key(&mut app, "a");
        key(&mut app, "c");
        assert!(matches!(
            &app.popup,
            Some(Popup::Prompt { title, .. }) if title == "Add co-author (must look like 'Name <Email>')"
        ));
        type_text(&mut app, "Co <co@example.com>");
        assert_eq!(
            key(&mut app, "<enter>"),
            rebase_effect(RebaseOp::AmendAttribute {
                target: AmendTarget::Range {
                    base: Some("c3".into()),
                    hashes: vec!["c2".into(), "c1".into()],
                },
                attribute: AuthorChange::AddCoAuthor("Co <co@example.com>".into()),
            }),
            "oldest first"
        );
        assert_eq!(shown_status(&app).as_deref(), Some("Amending"));
        app.operation = Some(Operation::Rebase);
        assert_eq!(key(&mut app, "a"), []);
        assert_eq!(app.notice.as_deref(), Some(ALREADY_REBASING));
    }

    #[test]
    fn stashes_only_what_git_does_around_a_revert() {
        for (status, stashes) in [(b"??", false), (b" M", true), (b"A ", true)] {
            let mut app = commits_panel(3);
            app.files.set_files(vec![file(status, "file")]);
            key(&mut app, "t");
            let effects = key(&mut app, "<enter>");
            let [
                Effect::Core(Command::Rebase {
                    op: RebaseOp::Revert { stash, .. },
                    ..
                }),
            ] = &effects[..]
            else {
                panic!("no revert");
            };
            assert_eq!(stash.is_some(), stashes, "{status:?}");
        }
    }

    #[test]
    fn reverts_the_selected_commits_once_confirmed() {
        let mut app = commits_panel(3);
        key(&mut app, "t");
        assert_eq!(confirm_title(&app), Some("Revert commit"));
        let prompt = |app: &App| match &app.popup {
            Some(Popup::Confirm { prompt, .. }) => prompt.clone(),
            _ => String::new(),
        };
        assert_eq!(prompt(&app), "Are you sure you want to revert c0?");
        key(&mut app, "<esc>");
        key(&mut app, "v");
        key(&mut app, "j");
        key(&mut app, "t");
        assert_eq!(
            prompt(&app),
            "Are you sure you want to revert the selected commits?"
        );
        assert_eq!(
            key(&mut app, "<enter>"),
            rebase_effect(RebaseOp::Revert {
                hashes: vec!["c0".into(), "c1".into()],
                stash: Some("Auto-stashing changes for reverting commits".into()),
            })
        );
        assert_eq!(shown_status(&app).as_deref(), Some("Reverting"));
    }

    #[test]
    fn refuses_to_revert_a_todo_that_isnt_a_commit() {
        let mut app = rebasing_app();
        assert_eq!(key(&mut app, "t"), []);
        assert_eq!(app.popup, None);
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
            operation: Some(Operation::Rebase),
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
            let opened = app.popup.clone();
            assert!(opened.is_some());
            app.update(message());
            assert_eq!(app.popup, opened);
            assert_eq!(key(&mut app, "<esc>"), [plan]);
            app.update(message());
            assert!(matches!(app.popup, Some(Popup::Menu(_))));
            app.update(message());
            assert_eq!(key(&mut app, "<esc>"), [], "asked for twice");
        }
    }

    fn rebase_planned(
        app: &mut App,
        branch: &str,
        name: &str,
        base_branch: Option<&str>,
    ) -> Vec<Effect> {
        app.update(Message::Core(Event::RebasePlanned {
            branch: branch.into(),
            name: name.into(),
            base_branch: Ok(base_branch.map(str::to_owned)),
        }))
    }

    fn rebase_onto(branch: &str, marked_base: Option<&str>, interactive: bool) -> RebaseOp {
        RebaseOp::Onto(RebaseOnto {
            branch: branch.into(),
            marked_base: marked_base.map(str::to_owned),
            interactive,
        })
    }

    fn menu_title(app: &App) -> Option<&str> {
        match &app.popup {
            Some(Popup::Menu(menu)) => Some(&menu.title),
            _ => None,
        }
    }

    /// Opens `feature`'s upstream options and picks `item`.
    fn pick_upstream_option(app: &mut App, item: &str) -> Vec<Effect> {
        app.update(Message::Core(Event::BaseBranchFound {
            branch: "feature".into(),
            result: Ok(Some("refs/remotes/origin/main".into())),
        }));
        key(app, item)
    }

    #[test]
    fn offers_upstream_options_for_the_selected_branch() {
        let mut app = app_with_branches();
        app.branches.items[1].upstream = tracking(1, 0);
        key(&mut app, "j");
        assert_eq!(
            key(&mut app, "u"),
            [Effect::Core(Command::FindBaseBranch("feature".into()))]
        );
        let diverged_from = |from: &str| {
            Effect::Core(Command::LoadBranchCommits {
                of: CommitsOf {
                    reference: "refs/heads/feature".into(),
                    diverged_from: Some(from.into()),
                },
                limit: Some(300),
                reload: false,
            })
        };
        for (item, effect) in [
            ("<enter>", diverged_from("refs/remotes/fork/topic")),
            ("b", diverged_from("refs/remotes/origin/main")),
            (
                "u",
                Effect::Core(Command::Branch(BranchOp::UnsetUpstream("feature".into()))),
            ),
            (
                "r",
                Effect::Core(Command::PlanRebase {
                    branch: "refs/remotes/fork/topic".into(),
                    name: "fork/topic".into(),
                }),
            ),
        ] {
            assert_eq!(pick_upstream_option(&mut app, item), [effect], "{item}");
            assert_eq!(app.popup, None);
        }
        assert_eq!(pick_upstream_option(&mut app, "g"), []);
        assert_eq!(menu_title(&app), Some("Reset 'main' to fork/topic"));
        key(&mut app, "<esc>");
        assert_eq!(pick_upstream_option(&mut app, "s"), []);
        assert_eq!(
            key(&mut app, "<enter>"),
            [Effect::Core(Command::Branch(BranchOp::SetUpstream {
                branch: "feature".into(),
                upstream: NewUpstream {
                    remote: "origin".into(),
                    branch: "feature".into(),
                },
            }))]
        );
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
            assert_eq!(app.notice.as_deref(), Some(CANNOT_REBASE_NOW));

            app.branches.items.truncate(1);
            pick_upstream_option(&mut app, "<f1>");
            assert_eq!(app.popup, None, "the branch is gone");
        }
    }

    #[test]
    fn makes_a_remote_branch_the_upstream_once_confirmed() {
        let mut app = app_with_branches();
        key(&mut app, "]");
        key(&mut app, "<enter>");
        assert_eq!(key(&mut app, "u"), []);
        assert!(matches!(
            &app.popup,
            Some(Popup::Confirm { prompt, .. }) if prompt == "Are you sure you want to set the \
                upstream branch of 'main' to 'origin/topic'?"
        ));
        assert_eq!(
            key(&mut app, "<enter>"),
            [Effect::Core(Command::Branch(BranchOp::SetUpstream {
                branch: "main".into(),
                upstream: NewUpstream {
                    remote: "origin".into(),
                    branch: "topic".into(),
                },
            }))]
        );
        app.branches.items[0].head = false;
        assert_eq!(key(&mut app, "u"), []);
        assert_eq!(app.popup, None);
        assert_eq!(app.notice.as_deref(), Some(NO_BRANCH_CHECKED_OUT));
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
        let hinted = |app: &App| app.view_hints().iter().any(|(hint, _)| *hint == "Rebase");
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
                matches!(&app.popup, Some(Popup::Confirm { prompt, .. }) if prompt.starts_with(loses))
            );
            app.update(Message::PopupRead(read));
            let accepted = accepted.clone();
            assert_eq!(
                key(&mut app, "<enter>"),
                [Effect::Core(Command::Rebase { op, accepted })]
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
                commit: true,
            })
        );
    }

    #[test]
    fn refuses_to_squash_merge_over_staged_changes() {
        let mut app = app_with_branches();
        app.files.set_files(vec![file(b"M ", "a")]);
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
        for commit in [false, true] {
            app.update(Message::Core(Event::Rebased {
                op: RebaseOp::SquashMerge {
                    branch: "feature".into(),
                    message: String::new(),
                    commit,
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
                .map(|commits| commits.commits.list.range),
            Some(None)
        );
        assert_eq!(
            key(&mut app, "<enter>"),
            [Effect::LoadCommitFiles {
                panel: Panel::Branches,
                hash: "f0".into(),
                reload: false,
            }]
        );
        app.update(Message::CommitFilesLoaded {
            panel: Panel::Branches,
            hash: "f0".into(),
            reload: false,
            result: Ok(changes("f1", vec![file(b"A ", "added")])),
        });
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
                },
                limit: Some(300),
                reload,
                result: Ok(GraphedCommits::diverged(commits(remote), commits(local))),
            }))
        };
        let selected = |app: &App| {
            let commits = &app.branch_commits.as_ref()?.commits;
            commits.selected().map(|commit| commit.hash.clone())
        };
        load(&mut app, false, &["r1", "r0"], &["l1", "l0"]);
        let top = view::inner(app.areas().panel(Panel::Branches));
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
                .map(|shown| shown.commits.list.selected_range()),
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
            shown.map(|shown| (shown.commits.list.selected, shown.commits.list.offset))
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
        app.update(Message::CommitFilesLoaded {
            panel: Panel::Branches,
            hash: "l0".into(),
            reload: false,
            result: Ok(changes("base", vec![file(b"A ", "added")])),
        });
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
        assert_eq!(shown.map(|shown| shown.commits.list.selected), Some(350));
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
        let shown = app
            .branch_commits
            .as_ref()
            .map(|shown| (shown.commits.items.len(), shown.commits.list.selected));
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
                matches!(&app.popup, Some(Popup::Alert { title, message: said, .. })
                    if title == "Error" && said == message),
                "{:?}",
                app.popup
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
        };
        let mut app = app_on_branch(Some(upstream.clone()), false);
        let pull = SyncOp::Pull {
            upstream: None,
            reconcile: None,
        };
        assert_eq!(key(&mut app, "p"), [Effect::Core(Command::Sync(pull))]);
        let mut app = app_on_branch(Some(upstream.clone()), false);
        assert_eq!(key(&mut app, "P"), push_effect(None, PushTarget::Upstream));
        // As `gh pr checkout` leaves one that the author alone can push to.
        upstream.reference = "refs/pull/1/head".into();
        let mut app = app_on_branch(Some(upstream), false);
        assert_eq!(key(&mut app, "P"), []);
        assert!(matches!(
            &app.popup,
            Some(Popup::Prompt { input, .. }) if input.text() == "fork topic"
        ));
    }

    #[test]
    fn pushes_to_the_upstream_and_once_at_a_time() {
        let mut app = app_on_branch(tracking(1, 0), false);
        assert_eq!(key(&mut app, "P"), push_effect(None, PushTarget::Upstream));
        assert_eq!(app.branch_operation("topic"), Some("Pushing"));
        assert_eq!(shown_status(&app), None, "shown on the branch instead");
        assert_eq!(key(&mut app, "p"), [], "not while pushing");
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
            [Effect::Core(Command::Sync(SyncOp::Pull {
                upstream: None,
                reconcile: None
            }))]
        );
        assert_eq!(app.branch_operation("topic"), Some("Pulling"));
    }

    #[test]
    fn offers_to_merge_or_rebase_a_pull_that_must_be_told() {
        let pull = |reconcile| SyncOp::Pull {
            upstream: None,
            reconcile,
        };
        for (chosen, reconcile) in [("m", Reconcile::Merge), ("r", Reconcile::Rebase)] {
            let mut app = app_on_branch(tracking(1, 1), false);
            assert_eq!(
                key(&mut app, "p"),
                [Effect::Core(Command::Sync(pull(None)))]
            );
            app.update(Message::Core(Event::Synced {
                op: pull(None),
                result: Err(SyncFailure::Diverged),
            }));
            assert_eq!(app.branch_operation("topic"), None);
            assert!(matches!(
                &app.popup,
                Some(Popup::Menu(menu)) if menu.title == "'topic' and its upstream have diverged"
            ));
            assert_eq!(
                key(&mut app, chosen),
                [Effect::Core(Command::Sync(pull(Some(reconcile))))]
            );
            assert_eq!(app.popup, None);
        }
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
            Some(&Effect::Core(Command::Branch(BranchOp::Checkout(
                "refs/tags/v1".into()
            ))))
        );

        key(&mut app, "4");
        key(&mut app, "]");
        assert_eq!(app.view(Panel::Commits), View::Reflog);
        key(&mut app, "<space>");
        let effects = key(&mut app, "<enter>");
        assert_eq!(app.focused, Panel::Branches);
        assert_eq!(
            effects.last(),
            Some(&Effect::Core(Command::Branch(BranchOp::Checkout(
                "r0".into()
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
            &app.popup,
            Some(Popup::Confirm { title, prompt, .. })
                if title == "Checkout branch" && prompt.ends_with("- ignored: local.conf")
        ));
        let answered = |stashes| {
            Effect::Core(Command::Checkout(Checkout {
                op: checkout.clone(),
                stashes,
                accepted: accepted.clone(),
            }))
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
            &app.popup,
            Some(Popup::Confirm { title, prompt, .. })
                if title == "Autostash?"
                    && prompt == "You must stash and pop your changes to bring them across. \
                                  Do this automatically? (enter/esc)"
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
            [Effect::Core(Command::Branch(local.clone()))]
        );
        assert_eq!(app.branch_operation("topic"), Some("Deleting"));
        assert_eq!(shown_status(&app), None, "shown on the branch instead");
        app.update(Message::Core(Event::BranchDone {
            op: local,
            result: Err(BranchFailure::NotMerged),
        }));
        assert_eq!(app.branch_operation("topic"), None);
        app.popup = None;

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
            [Effect::Core(Command::Sync(both.clone()))]
        );
        assert_eq!(app.branch_operation("topic"), Some("Deleting"));
        app.update(Message::Core(Event::Synced {
            op: both,
            result: Ok(()),
        }));
        assert_eq!(app.branch_operation("topic"), None);
    }

    #[test]
    fn checks_out_no_branch_while_pulling_the_checked_out_one() {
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
        assert_eq!(key(&mut app, "<space>"), []);
        assert_eq!(
            app.notice.as_deref(),
            Some("You cannot checkout another branch while pulling the current branch")
        );
        app.update(Message::Core(Event::Synced {
            op: SyncOp::Pull {
                upstream: None,
                reconcile: None,
            },
            result: Ok(()),
        }));
        assert!(matches!(
            key(&mut app, "<space>")[..],
            [Effect::Core(Command::Branch(BranchOp::Checkout(_)))]
        ));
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
            [Effect::Core(Command::Sync(SyncOp::Push {
                branch: "feature".into(),
                lease: None,
                target: PushTarget::Upstream,
            }))]
        );
        assert_eq!(app.branch_operation("feature"), Some("Pushing"));
        synced(&mut app);
        assert_eq!(
            key(&mut app, "p"),
            [Effect::Core(Command::Sync(SyncOp::FastForward(vec![
                "feature".into()
            ])))],
            "git can only fast-forward a branch that isn't checked out"
        );
        synced(&mut app);
        key(&mut app, "k");
        let pull = SyncOp::Pull {
            upstream: None,
            reconcile: None,
        };
        assert_eq!(key(&mut app, "p"), [Effect::Core(Command::Sync(pull))]);
        synced(&mut app);
        key(&mut app, "j");
        key(&mut app, "2");
        assert_eq!(
            key(&mut app, "P"),
            [Effect::Core(Command::Sync(SyncOp::Push {
                branch: "main".into(),
                lease: None,
                target: PushTarget::Upstream,
            }))],
            "the checked-out branch outside the branches panel"
        );
    }

    #[test]
    fn asks_before_force_pushing_over_a_moved_upstream() {
        let mut app = app_on_branch(tracking(1, 2), false);
        assert_eq!(key(&mut app, "P"), []);
        assert!(matches!(&app.popup, Some(Popup::Confirm { title, .. }) if title == "Force push"));
        assert_eq!(
            key(&mut app, "<enter>"),
            push_effect(Some(Lease::Fetched), PushTarget::Upstream)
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
            &app.popup,
            Some(Popup::Confirm { prompt, .. })
                if prompt.starts_with("'topic' has diverged from 'theirs' of fork,")
        ));
        assert_eq!(
            key(&mut app, "<enter>"),
            push_effect(Some(Lease::Tip(tip.clone())), target.clone())
        );

        app.update(Message::Core(Event::Synced {
            op: SyncOp::Fetch,
            result: Ok(()),
        }));
        app.branches.items[0].head = false;
        app.update(rejected());
        assert!(
            matches!(&app.popup, Some(Popup::Confirm { .. })),
            "pushed by name, whichever branch is checked out"
        );

        app.popup = None;
        app.update(Message::Core(Event::Synced {
            op: SyncOp::Fetch,
            result: Ok(()),
        }));
        app.branches.items.clear();
        app.update(rejected());
        assert_eq!(app.popup, None, "the branch is gone by now");
        assert!(app.notice.is_some());
    }

    #[test]
    fn asks_where_to_push_a_branch_tracking_a_local_one() {
        for pushes_to_current in [false, true] {
            let mut app = app_on_branch(tracking_local(), pushes_to_current);
            assert_eq!(key(&mut app, "P"), []);
            assert!(matches!(
                &app.popup,
                Some(Popup::Prompt { input, .. }) if input.text() == "fork topic"
            ));
        }
    }

    #[test]
    fn asks_for_an_upstream_to_push_or_pull_a_branch_without_one() {
        let mut app = app_on_branch(None, false);
        key(&mut app, "P");
        assert!(matches!(
            &app.popup,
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
            [Effect::Core(Command::Sync(SyncOp::Fetch))]
        );
        app.update(Message::Core(Event::CredentialRequested(
            Credential::Password,
        )));
        type_text(&mut app, "q secret");
        assert!(!app.quit);
        assert_eq!(
            key(&mut app, "<enter>"),
            [Effect::Core(Command::AnswerCredential("q secret".into()))]
        );
        app.update(Message::Core(Event::CredentialRequested(
            Credential::Password,
        )));
        app.update(Message::PopupRead(app.popups_opened));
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
            &app.popup,
            Some(Popup::Alert { message, .. }) if message == "Authentication failed"
        ));
    }

    #[test]
    fn shows_what_is_under_way_until_it_finishes_and_toasts_for_a_while() {
        let (mut app, _) = app_with(vec![file(b"M ", "a")]);
        key(&mut app, "c");
        type_text(&mut app, "message");
        key(&mut app, "<enter>");
        assert_eq!(shown_status(&app).as_deref(), Some("Committing"));
        assert_eq!(app.notice, None, "the red notice is for errors");
        app.update(Message::Core(Event::Committed {
            op: CommitOp::Commit {
                summary: String::new(),
                description: String::new(),
                skip_hooks: false,
            },
            result: Ok(()),
        }));
        assert_eq!(shown_status(&app), None);
        let effects = key(&mut app, "|");
        let [Effect::ExpireStatus { id, .. }] = effects[..] else {
            panic!("expected the toast to expire, got {effects:?}");
        };
        assert_eq!(
            shown_status(&app).as_deref(),
            Some("No other diff renderers configured")
        );
        app.update(Message::StatusExpired(id));
        assert_eq!(shown_status(&app), None);
    }

    const NEWEST_STASH: &str = "On main: newest-hash";
    const OLDER_STASH: &str = "On main: older-hash";

    fn app_with_stash() -> App {
        let mut app = empty_app();
        let entry = |message: &str| ReflogEntry {
            hash: format!("{message}-hash"),
            timestamp: 0,
            message: message.into(),
            amends: None,
        };
        app.update(Message::Core(Event::Refreshed(Ok(Box::new(Snapshot {
            branches: vec![],
            remotes: vec![],
            stash: vec![entry("On main: newest"), entry("On main: older")],
            ..empty_snapshot(vec![file(b" M", "a")])
        })))));
        app
    }

    fn stash_effect(op: StashOp) -> Effect {
        Effect::Core(Command::Stash {
            op,
            accepted: Vec::new(),
        })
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
            result: Ok(accepted.clone()),
        }));
        assert_eq!(app.focused, Panel::Stash, "nothing is popped yet");
        assert_eq!(confirm_title(&app), Some("Pop stash"));
        assert_eq!(
            key(&mut app, "<enter>"),
            [Effect::Core(Command::Stash { op, accepted })]
        );
    }

    #[test]
    fn shows_and_applies_pops_drops_and_renames_stash_entries() {
        let mut app = app_with_stash();
        let effects = key(&mut app, "5");
        assert!(
            effects.iter().any(|effect| matches!(
                effect,
                Effect::Render {
                    pane: PaneId::Main,
                    request: DiffRequest {
                        source: Source::Stash(0),
                        ..
                    },
                    ..
                }
            )),
            "{effects:?}"
        );
        key(&mut app, "j");
        for (label, op) in [
            ("<space>", StashOp::Apply(OLDER_STASH.into())),
            ("g", StashOp::Pop(OLDER_STASH.into())),
            ("d", StashOp::Drop(OLDER_STASH.into())),
        ] {
            assert_eq!(key(&mut app, label), [], "{label} asks first");
            assert_eq!(key(&mut app, "<enter>"), [stash_effect(op)], "{label}");
        }
        key(&mut app, "r");
        assert!(matches!(
            &app.popup,
            Some(Popup::Prompt { title, input, .. })
                if title == "Rename stash: refs/stash@{1}" && input.text() == "On main: older"
        ));
        key(&mut app, "<c-u>");
        type_text(&mut app, "kept");
        assert_eq!(
            key(&mut app, "<enter>"),
            [stash_effect(StashOp::Rename {
                hash: OLDER_STASH.into(),
                message: "kept".into()
            })]
        );
        app.update(Message::Core(Event::StashDone {
            op: StashOp::Rename {
                hash: OLDER_STASH.into(),
                message: "kept".into(),
            },
            result: Ok(Vec::new()),
        }));
        assert_eq!(app.stash.list.selected, 0, "the renamed entry is newest");
    }

    #[test]
    fn goes_to_the_files_once_a_stash_entry_is_applied() {
        let mut app = app_with_stash();
        key(&mut app, "5");
        let effects = app.update(Message::Core(Event::StashDone {
            op: StashOp::Pop(NEWEST_STASH.into()),
            result: Ok(Vec::new()),
        }));
        assert_eq!(app.focused, Panel::Files);
        assert!(!effects.is_empty(), "the files' diff is shown");
    }

    #[test]
    fn stashes_every_change_with_a_message() {
        let mut app = app_with_stash();
        key(&mut app, "s");
        type_text(&mut app, "wip");
        assert_eq!(
            key(&mut app, "<enter>"),
            [stash_effect(StashOp::Push {
                kind: StashKind::Tracked,
                message: "wip".into()
            })]
        );
        assert_eq!(shown_status(&app).as_deref(), Some("Stashing"));
        let (mut clean, _) = app_with(vec![]);
        assert_eq!(key(&mut clean, "s"), []);
        assert_eq!(clean.notice.as_deref(), Some("You have no files to stash"));
    }

    #[test]
    fn stashes_the_kind_of_changes_picked_from_the_stash_options() {
        for (picked, kind) in [
            ("a", StashKind::Tracked),
            ("i", StashKind::KeepIndex),
            ("U", StashKind::IncludeUntracked),
            ("p", StashKind::Snapshot),
        ] {
            let mut app = app_with_stash();
            key(&mut app, "S");
            key(&mut app, picked);
            type_text(&mut app, "wip");
            assert_eq!(
                key(&mut app, "<enter>"),
                [stash_effect(StashOp::Push {
                    kind,
                    message: "wip".into()
                })]
            );
        }
    }

    #[test]
    fn refuses_to_stash_only_untracked_files_without_including_them() {
        let (mut app, _) = app_with(vec![file(b"??", "new")]);
        key(&mut app, "s");
        assert_eq!(app.notice.as_deref(), Some("You have no files to stash"));
        assert_eq!(app.popup, None);
        key(&mut app, "S");
        key(&mut app, "U");
        assert!(matches!(
            app.popup,
            Some(Popup::Prompt {
                then: Prompted::Stash(StashKind::IncludeUntracked),
                ..
            })
        ));
    }

    fn app_with_reflog_and_tags() -> App {
        let mut app = empty_app();
        app.update(Message::Core(Event::Refreshed(Ok(Box::new(Snapshot {
            commits: vec![git_commit("c0", &["c1"]), git_commit("c1", &[])].into(),
            branches: vec![branch("main", true)],
            remotes: vec![Remote {
                name: "origin".into(),
                url: String::new(),
                branches: vec![],
            }],
            stash: vec![],
            reflog: vec![
                ReflogEntry {
                    hash: "r0".into(),
                    timestamp: 0,
                    message: "commit: c0".into(),
                    amends: None,
                },
                ReflogEntry {
                    hash: "r1".into(),
                    timestamp: 0,
                    message: "checkout: moving from topic to main".into(),
                    amends: None,
                },
            ],
            tags: vec![Tag {
                name: "v1".into(),
                hash: "c1".into(),
                message: "first release".into(),
            }],
            ..empty_snapshot(vec![])
        })))));
        app
    }

    #[test]
    fn switches_tabs_with_a_focused_panels_jump_key_once_set() {
        let mut config = Config::default();
        config.gui.switch_tabs_with_panel_jump_keys = true;
        let mut app = App::new("repo".into(), config, Background::Dark);
        app.update(Message::Core(Event::Refreshed(Ok(Box::new(
            empty_snapshot(Vec::new()),
        )))));
        assert_eq!(app.focused, Panel::Files);
        key(&mut app, "]");
        assert_eq!(app.view(Panel::Files), View::Worktrees);
        key(&mut app, "3");
        assert_eq!(app.view(Panel::Branches), View::LocalBranches);
        key(&mut app, "3");
        assert_eq!(app.view(Panel::Branches), View::Remotes);
        key(&mut app, "3");
        assert_eq!(app.view(Panel::Branches), View::Tags);
        key(&mut app, "3");
        assert_eq!(app.view(Panel::Branches), View::PullRequests);
        key(&mut app, "3");
        assert_eq!(app.view(Panel::Branches), View::LocalBranches);
        key(&mut app, "2");
        assert_eq!(
            (app.focused, app.view(Panel::Files)),
            (Panel::Files, View::Worktrees),
            "jumping from another panel keeps its tab"
        );
        app.main_focused = true;
        key(&mut app, "2");
        assert_eq!(
            (app.main_focused, app.view(Panel::Files)),
            (false, View::Worktrees),
            "from the main view, it goes back to the panel"
        );
        key(&mut app, "5");
        key(&mut app, "5");
        assert_eq!(app.view(Panel::Stash), View::Stash, "which has no tabs");
    }

    #[test]
    fn hides_and_focuses_the_command_log_from_its_menu() {
        let (mut app, _) = app_with(Vec::new());
        app.update(Message::Resize {
            width: 120,
            height: 40,
        });
        key(&mut app, "@");
        assert_eq!(
            menu_labels(&app),
            [
                (Some('t'), "Toggle show/hide command log".into()),
                (Some('f'), "Focus command log".into()),
            ]
        );
        assert_eq!(
            key(&mut app, "t"),
            [Effect::RememberCommandLog { hidden: true }]
        );
        assert_eq!(app.areas().extras, None, "hidden");
        key(&mut app, "@");
        assert_eq!(
            key(&mut app, "f"),
            [],
            "as lazygit, which remembers only the toggle"
        );
        assert!(app.command_log.focused);
        assert_eq!(
            app.areas().extras.map(|extras| extras.height),
            Some(app.areas().extras.map_or(0, |extras| extras.bottom()) - app.areas().main.y),
            "shown again, taking the room of the diff panes"
        );
        for index in 0..40 {
            app.update(Message::CommandLogged(Logged::Command(format!(
                "git commit -m {index}"
            ))));
        }
        let height = usize::from(app.command_log_height());
        let last = app.command_log.offset(height);
        key(&mut app, "k");
        assert_eq!(
            app.command_log.offset(height),
            last - 1,
            "scrolled up a row"
        );
        key(&mut app, "<esc>");
        assert!(!app.command_log.focused);
        assert_eq!(
            app.command_log
                .offset(usize::from(app.command_log_height())),
            app.command_log.rows() - usize::from(app.command_log_height()),
            "left, it follows the last row again"
        );
    }

    #[test]
    fn labels_the_commands_of_each_action_in_the_command_log() {
        let last_action = |app: &App| {
            app.command_log
                .entries
                .iter()
                .rev()
                .find_map(|entry| match entry {
                    crate::command_log::Entry::Action(action) => Some(action.clone()),
                    _ => None,
                })
        };
        let (mut app, _) = app_with(vec![file(b"M ", "a")]);
        key(&mut app, "A");
        key(&mut app, "<enter>");
        assert_eq!(last_action(&app).as_deref(), Some("Amend commit"));
        let mut app = commits_panel(4);
        let effects = key(&mut app, "<c-j>");
        assert!(matches!(
            effects[..],
            [Effect::Core(Command::Rebase { .. })]
        ));
        assert_eq!(last_action(&app), None, "it may ask before it starts");
        app.update(Message::Core(Event::Started("Move commit down")));
        assert_eq!(last_action(&app).as_deref(), Some("Move commit down"));
    }

    #[test]
    fn keeps_jump_keys_to_jumping_by_default() {
        let (mut app, _) = app_with(Vec::new());
        key(&mut app, "3");
        key(&mut app, "3");
        assert_eq!(app.view(Panel::Branches), View::LocalBranches);
    }

    #[test]
    fn keeps_a_hidden_tabs_selection_within_what_a_refresh_left() {
        let tags = |count: usize| Snapshot {
            tags: (0..count)
                .map(|index| Tag {
                    name: format!("v{index}"),
                    hash: "c1".into(),
                    message: String::new(),
                })
                .collect(),
            ..empty_snapshot(Vec::new())
        };
        let (mut app, _) = app_with(Vec::new());
        app.update(Message::Core(Event::Refreshed(Ok(Box::new(tags(3))))));
        key(&mut app, "3");
        key(&mut app, "[");
        key(&mut app, "<down>");
        key(&mut app, "<down>");
        key(&mut app, "]");
        app.update(Message::Core(Event::Refreshed(Ok(Box::new(tags(1))))));
        key(&mut app, "[");
        assert_eq!(app.list(Panel::Branches).map(|list| list.selected), Some(0));
    }

    #[test]
    fn keeps_the_remotes_selection_within_what_a_refresh_left() {
        let remotes = |names: &[&str]| Snapshot {
            remotes: names
                .iter()
                .map(|name| Remote {
                    name: (*name).into(),
                    url: String::new(),
                    branches: Vec::new(),
                })
                .collect(),
            ..empty_snapshot(Vec::new())
        };
        let (mut app, _) = app_with(Vec::new());
        app.update(Message::Core(Event::Refreshed(Ok(Box::new(remotes(&[
            "origin", "fork",
        ]))))));
        key(&mut app, "3");
        key(&mut app, "]");
        key(&mut app, "<down>");
        key(&mut app, "<enter>");
        app.update(Message::Core(Event::Refreshed(Ok(Box::new(remotes(&[
            "fork",
        ]))))));
        key(&mut app, "<esc>");
        assert_eq!(app.list(Panel::Branches).map(|list| list.selected), Some(0));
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
            Some(&Effect::Core(Command::Branch(BranchOp::Checkout(
                "r1".into()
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
            &app.popup,
            Some(Popup::CommitMessage(popup)) if popup.titles() == ("Tag name", "Tag description")
        ));
        type_text(&mut app, "v2");
        key(&mut app, "<tab>");
        type_text(&mut app, "notes");
        assert_eq!(
            key(&mut app, "<c-s>"),
            [Effect::Core(Command::Tag(TagOp::Create {
                name: "v2".into(),
                at: Some("c1".into()),
                message: "notes".into()
            }))]
        );
        key(&mut app, "3");
        key(&mut app, "]");
        key(&mut app, "]");
        assert_eq!(app.branches_tab, BranchesTab::Tags);
        key(&mut app, "n");
        type_text(&mut app, "light");
        assert_eq!(
            key(&mut app, "<enter>"),
            [Effect::Core(Command::Tag(TagOp::Create {
                name: "light".into(),
                at: None,
                message: String::new()
            }))]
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
            Some(&Effect::Core(Command::Branch(BranchOp::Checkout(
                "refs/tags/v1".into()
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
            [Effect::Core(Command::Tag(TagOp::Delete("v1".into())))]
        );
        let v1 = Item::Tag("v1".into());
        assert_eq!(app.statuses.on(&v1), Some("Deleting"));
        app.update(Message::Core(Event::TagDone {
            op: TagOp::Delete("v1".into()),
            result: Err("failed".into()),
        }));
        assert_eq!(app.statuses.on(&v1), None);
        app.popup = None;
        key(&mut app, "P");
        assert!(matches!(
            &app.popup,
            Some(Popup::Prompt { input, .. }) if input.text() == "origin"
        ));
        assert_eq!(
            key(&mut app, "<enter>"),
            [Effect::Core(Command::Sync(SyncOp::PushTag {
                remote: "origin".into(),
                tag: "v1".into()
            }))]
        );
        assert_eq!(app.statuses.on(&v1), Some("Pushing"));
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
            [Effect::Core(Command::Remote(add.clone()))]
        );
        let effects = app.update(Message::Core(Event::RemoteDone {
            op: add,
            result: Ok(()),
        }));
        assert_eq!(
            effects,
            [Effect::Core(Command::Sync(SyncOp::FetchRemote(
                "fork".into()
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
            &app.popup,
            Some(Popup::Prompt { title, .. }) if title == "Enter updated remote url for origin:"
        ));
        type_text(&mut app, "/elsewhere");
        assert_eq!(
            key(&mut app, "<enter>"),
            [Effect::Core(Command::Remote(RemoteOp::Edit {
                name: "origin".into(),
                new_name: "origin-main".into(),
                url: "/elsewhere".into()
            }))]
        );
        key(&mut app, "d");
        assert_eq!(
            key(&mut app, "<enter>"),
            [Effect::Core(Command::Remote(RemoteOp::Remove(
                "origin".into()
            )))]
        );
        assert_eq!(
            key(&mut app, "f"),
            [Effect::Core(Command::Sync(SyncOp::FetchRemote(
                "origin".into()
            )))]
        );
        let origin = Item::Remote("origin".into());
        assert_eq!(app.statuses.on(&origin), Some("Fetching"));
        assert_eq!(shown_status(&app), None, "shown on the remote instead");
        app.update(Message::Core(Event::Synced {
            op: SyncOp::FetchRemote("origin".into()),
            result: Ok(()),
        }));
        assert_eq!(app.statuses.on(&origin), None);
    }

    #[test]
    fn deletes_a_remote_branch_from_its_remote() {
        let mut app = app_with_branches();
        key(&mut app, "]");
        key(&mut app, "<enter>");
        key(&mut app, "d");
        assert!(matches!(
            &app.popup,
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
            [Effect::Core(Command::Sync(SyncOp::DeleteRemoteBranches(
                topic.clone()
            )))]
        );
        let item = Item::RemoteBranch("origin/topic".into());
        assert_eq!(app.statuses.on(&item), Some("Deleting"));
        assert_eq!(shown_status(&app), None, "shown on the branch instead");
        app.update(Message::Core(Event::Synced {
            op: SyncOp::DeleteRemoteBranches(topic),
            result: Ok(()),
        }));
        assert_eq!(app.statuses.on(&item), None);
    }

    #[test]
    fn keeps_a_deletion_shown_until_it_ends_though_a_later_one_ends_first() {
        let mut app = app_with_branches();
        key(&mut app, "]");
        key(&mut app, "<enter>");
        key(&mut app, "d");
        key(&mut app, "<enter>");
        let topic = Item::RemoteBranch("origin/topic".into());
        assert_eq!(app.statuses.on(&topic), Some("Deleting"));
        key(&mut app, "<esc>");
        key(&mut app, "[");
        assert_eq!(app.view(Panel::Branches), View::LocalBranches);
        key(&mut app, "j");
        key(&mut app, "d");
        let feature = deleting(&["feature"], false, LeftWorktrees::None);
        assert_eq!(
            key(&mut app, "c"),
            [Effect::Core(Command::Branch(feature.clone()))]
        );
        app.update(Message::Core(Event::BranchDone {
            op: feature,
            result: Ok(()),
        }));
        assert_eq!(app.branch_operation("feature"), None);
        assert_eq!(app.statuses.on(&topic), Some("Deleting"), "still under way");
    }

    #[test]
    fn deletes_the_selected_remote_branches_at_once() {
        let mut app = app_with_branches();
        app.remote_branches = app.remotes.items.first().map(|remote| {
            let mut remote = remote.clone();
            remote.branches.push(poorgit_git::RemoteBranch {
                name: "other".into(),
                hash: "other-hash".into(),
                timestamp: 0,
            });
            RemoteBranches::of(&remote)
        });
        key(&mut app, "]");
        key(&mut app, "v");
        key(&mut app, "j");
        key(&mut app, "d");
        assert_eq!(confirm_title(&app), Some("Delete selected branches?"));
        assert_eq!(
            key(&mut app, "<enter>"),
            [Effect::Core(Command::Sync(SyncOp::DeleteRemoteBranches(
                ["topic", "other"]
                    .map(|branch| NewUpstream {
                        remote: "origin".into(),
                        branch: branch.into()
                    })
                    .into()
            )))]
        );
    }

    #[test]
    fn undoes_and_redoes_through_the_reflog_and_not_mid_rebase() {
        let mut app = app_with_reflog_and_tags();
        assert_eq!(key(&mut app, "Z"), [], "nothing undone to redo");
        assert_eq!(app.popup, None);
        key(&mut app, "z");
        assert!(matches!(
            &app.popup,
            Some(Popup::Confirm { title, prompt, .. })
                if title == "Undo" && prompt == "Are you sure you want to soft reset to 'r1'?"
        ));
        let step = undo::Step::SoftReset("r1".into());
        assert_eq!(
            key(&mut app, "<enter>"),
            [Effect::Core(Command::Undo { step, redo: false })]
        );
        assert_eq!(shown_status(&app).as_deref(), Some("Undoing"));
        app.update(Message::Core(Event::Undone {
            redo: false,
            result: Ok(()),
        }));
        assert_eq!(shown_status(&app), None);
        app.operation = Some(Operation::Rebase);
        assert_eq!(key(&mut app, "z"), []);
        assert_eq!(app.notice.as_deref(), Some("Can't undo while rebasing"));
    }

    fn app_with_worktrees() -> App {
        let mut app = empty_app();
        let worktree = |name: &str, main: bool, current: bool| Worktree {
            name: name.into(),
            path: PathBuf::from("/code").join(name),
            branch: Some(name.into()),
            rebasing_or_bisecting: false,
            head: "abc1234".into(),
            main,
            current,
            missing: false,
        };
        app.update(Message::Core(Event::Refreshed(Ok(Box::new(Snapshot {
            head: Head::Branch("repo".into()),
            branches: vec![branch("repo", true), branch("existing", false)],
            remotes: vec![],
            stash: vec![],
            reflog: vec![],
            tags: vec![],
            worktrees: vec![
                worktree("repo", true, true),
                worktree("linked", false, false),
            ],
            submodules: vec![Submodule {
                name: "lib".into(),
                path: "/code/repo/lib".into(),
            }],
            ..empty_snapshot(vec![])
        })))));
        key(&mut app, "2");
        key(&mut app, "]");
        app
    }

    #[test]
    fn switches_to_and_removes_worktrees_but_not_the_main_or_current_one() {
        let mut app = app_with_worktrees();
        assert_eq!(app.files_tab, FilesTab::Worktrees);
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
                path: "/code/linked".into(),
                return_here: false,
                open_on: Some(OpenOn::Worktrees)
            }]
        );
        let remove = DiscardOp::Worktree("/code/linked".into());
        assert_eq!(key(&mut app, "d"), [discard(remove.clone())]);
        let linked = Item::Worktree("/code/linked".into());
        assert_eq!(app.statuses.on(&linked), Some("Deleting"));
        assert_eq!(shown_status(&app), None, "shown on the worktree instead");
        app.update(Message::Core(Event::Discarded {
            op: remove,
            result: Ok(Vec::new()),
        }));
        assert_eq!(app.statuses.on(&linked), None);
    }

    #[test]
    fn makes_no_worktree_from_a_branch_without_commits() {
        let mut app = app_with_worktrees();
        app.branches.items[0].hash.clear();
        for name in ["repo", "new"] {
            key(&mut app, "n");
            type_text(&mut app, name);
            assert_eq!(key(&mut app, "<enter>"), []);
            assert_eq!(app.popup, None);
            assert_eq!(
                app.notice.take().as_deref(),
                Some("The checked-out branch has no commits yet"),
                "{name}"
            );
        }
    }

    #[test]
    fn makes_a_worktree_for_an_existing_or_a_new_branch_and_switches_to_it() {
        let mut app = app_with_worktrees();
        key(&mut app, "n");
        type_text(&mut app, "existing");
        key(&mut app, "<enter>");
        assert!(matches!(
            &app.popup,
            Some(Popup::Prompt { title, input, .. })
                if title == "Worktree for branch 'existing':" && input.text() == "/code/existing"
        ));
        assert_eq!(
            key(&mut app, "<enter>"),
            [Effect::Core(Command::AddWorktree {
                path: "/code/existing".into(),
                base: "existing".into(),
                branch: None,
            })]
        );
        assert_eq!(
            app.update(Message::Core(Event::WorktreeAdded {
                path: "/code/existing".into(),
                result: Ok(())
            })),
            [Effect::OpenRepo {
                path: "/code/existing".into(),
                return_here: false,
                open_on: Some(OpenOn::Worktrees)
            }]
        );
        key(&mut app, "n");
        type_text(&mut app, "new idea");
        key(&mut app, "<enter>");
        assert!(matches!(
            &app.popup,
            Some(Popup::Prompt { title, .. }) if title == "New branch 'new-idea' from 'repo':"
        ));
        assert_eq!(
            key(&mut app, "<enter>"),
            [Effect::Core(Command::AddWorktree {
                path: "/code/new-idea".into(),
                base: "refs/heads/repo".into(),
                branch: Some("new-idea".into())
            })]
        );
    }

    #[test]
    fn makes_a_worktree_for_a_remote_branch() {
        let mut app = app_with_worktrees();
        app.remotes.items = app_with_branches().remotes.items;
        key(&mut app, "n");
        type_text(&mut app, "origin/topic");
        key(&mut app, "<enter>");
        assert_eq!(
            key(&mut app, "<enter>"),
            [Effect::Core(Command::AddWorktree {
                path: "/code/topic".into(),
                base: "refs/remotes/origin/topic".into(),
                branch: Some("topic".into()),
            })]
        );
    }

    #[test]
    fn opens_on_the_tab_a_switch_names() {
        let mut app = App::new("repo".into(), Config::default(), Background::Dark);
        app.branches_tab = BranchesTab::Tags;
        app.open_on(OpenOn::Worktrees);
        assert_eq!(app.focused, Panel::Files);
        assert_eq!(app.view(Panel::Files), View::Worktrees);
        app.open_on(OpenOn::LocalBranches);
        assert_eq!(app.focused, Panel::Branches);
        assert_eq!(app.view(Panel::Branches), View::LocalBranches);
    }

    #[test]
    fn enters_a_submodule_and_escapes_back_to_its_parent() {
        let mut app = app_with_worktrees();
        key(&mut app, "]");
        assert_eq!(app.files_tab, FilesTab::Submodules);
        assert_eq!(
            key(&mut app, "<enter>"),
            [Effect::OpenRepo {
                path: "/code/repo/lib".into(),
                return_here: true,
                open_on: None
            }]
        );
        let mut inside = App::new("lib".into(), Config::default(), Background::Dark);
        inside.parent_repos = vec!["/code/repo".into()];
        assert_eq!(
            key(&mut inside, "<esc>"),
            [Effect::OpenRepo {
                path: "/code/repo".into(),
                return_here: false,
                open_on: None
            }]
        );
        assert_eq!(key(&mut app, "<esc>"), [], "nowhere to go back to");
    }

    #[test]
    fn selects_the_commit_clicked() {
        let mut app = app_with_commits(5, Some(300));
        let inner = view::inner(app.areas().panel(Panel::Commits));
        let effects = mouse(&mut app, Mouse::Click, inner.x + 1, inner.y + 2);
        assert_eq!(app.focused, Panel::Commits);
        assert_eq!(app.commits.list.selected, 2);
        assert_eq!(
            commit_render(&effects).as_deref(),
            Some("c2"),
            "c0 isn't rendered on the way"
        );
        assert_eq!(effects.len(), 2, "{effects:?}");
    }

    fn consumers_report(depth: u32) -> Consumers {
        let json = match depth {
            1 => {
                r#"{"schemaVersion": 1, "entity": {"name": "early", "breadcrumb": ["file1", "Outer", "early"]},
                 "basis": "graph", "depth": 1, "complete": false,
                 "incompleteReasons": [{"code": "value_refs", "detail": "1 name used as a value"}],
                 "dependents": [{"name": "onAdd", "breadcrumb": ["src/checkout.ts", "onAdd"], "file": "src/checkout.ts", "line": 48, "depth": 1}],
                 "tests": [{"name": "adds", "breadcrumb": ["src/cart.spec.ts", "cart", "adds"], "file": "src/cart.spec.ts", "line": 14}],
                 "possibleCallers": [{"name": "register", "file": "src/events.ts", "line": 30, "sites": [{"kind": "value_ref", "line": 33}]}],
                 "futureField": true}"#
            }
            2 => {
                r#"{"schemaVersion": 1, "entity": {"name": "early", "breadcrumb": ["file1", "Outer", "early"]},
                 "basis": "graph", "depth": 2, "complete": true, "incompleteReasons": [],
                 "dependents": [
                  {"name": "render", "breadcrumb": ["src/checkout.ts", "render"], "file": "src/checkout.ts", "line": 12, "depth": 2},
                  {"name": "onAdd", "breadcrumb": ["src/checkout.ts", "onAdd"], "file": "src/checkout.ts", "line": 48, "depth": 1}],
                 "tests": [], "possibleCallers": []}"#
            }
            _ => {
                r#"{"schemaVersion": 1, "entity": {"name": "early", "breadcrumb": ["file1", "Outer", "early"]},
                 "basis": "textual", "depth": 0, "complete": false,
                 "incompleteReasons": [{"code": "textual", "detail": "matched by name"}],
                 "dependents": [{"name": "legacy", "breadcrumb": ["src/old.ts", "legacy"], "file": "src/old.ts", "line": 7, "depth": 1}],
                 "tests": [], "possibleCallers": []}"#
            }
        };
        serde_json::from_str(json).unwrap_or_else(|error| panic!("{error}"))
    }

    fn consumers_app(command: &str) -> App {
        let command = command.to_owned();
        entity_app(vec![file(b" M", "file1")], false, |config| {
            config.git.diff_renderers[0].consumers_command = command;
            config.gui.use_hunk_mode_in_diff_view = false;
        })
    }

    /// Answers the `FindConsumers` among `effects` with the stand-in's report.
    fn find_consumers(app: &mut App, effects: &[Effect]) -> ConsumersRequest {
        let [Effect::Core(Command::FindConsumers(request))] = effects else {
            panic!("expected the consumers asked for, got {effects:?}");
        };
        app.update(Message::Core(Event::ConsumersFound {
            request: request.clone(),
            report: Ok(consumers_report(request.depth)),
        }));
        request.clone()
    }

    fn consumers_popup(app: &App) -> Option<&ConsumersPopup> {
        match &app.popup {
            Some(Popup::Consumers(popup)) => Some(popup),
            _ => None,
        }
    }

    fn consumers_title(app: &App) -> Option<String> {
        Some(consumers_popup(app)?.title())
    }

    #[test]
    fn shows_the_consumers_of_the_selected_rows_entity_and_opens_one() {
        let mut app = consumers_app("consumers {{ entity }} {{ depth }}");
        key(&mut app, "0");
        key(&mut app, "a");
        key(&mut app, "a");
        key(&mut app, "j");
        assert_eq!(row_text(&app, 2).as_deref(), Some("-three"));
        let effects = key(&mut app, "i");
        assert_eq!(shown_status(&app).as_deref(), Some("Finding consumers"));
        let request = find_consumers(&mut app, &effects);
        assert_eq!(
            request,
            ConsumersRequest {
                renderer: 0,
                entity: EARLY.into(),
                path: "file1".into(),
                depth: 1,
            }
        );
        assert_eq!(
            consumers_title(&app).as_deref(),
            Some("Consumers of Outer › early depth ≤ 1")
        );
        assert_eq!(shown_status(&app), None, "found");
        key(&mut app, "j");
        key(&mut app, "j");
        assert_eq!(
            key(&mut app, "<enter>"),
            [Effect::Edit {
                paths: vec!["src/events.ts".into()],
                line: Some(33),
                diff: Some(OfDiff {
                    worktree: None,
                    version: Version::WorkingTree,
                }),
            }],
            "the possible caller at its one site, past the INCOMPLETE heading"
        );
        assert_eq!(app.popup, None);
        assert!(app.main_focused);
    }

    #[test]
    fn pages_and_jumps_through_menus() {
        let mut app = commits_panel(3);
        key(&mut app, "@");
        let selected = |app: &App| match &app.popup {
            Some(Popup::Menu(menu)) => Some(menu.items.list.selected),
            _ => None,
        };
        for (down, up) in [(".", ","), (">", "<"), ("<end>", "<home>")] {
            key(&mut app, down);
            assert_eq!(selected(&app), Some(1), "{down}");
            key(&mut app, up);
            assert_eq!(selected(&app), Some(0), "{up}");
        }
        key(&mut app, ">");
        app.update(Message::Resize {
            width: 80,
            height: 3,
        });
        key(&mut app, ",");
        assert_eq!(selected(&app), Some(0), "up, with no room for the items");

        let mut app = consumers_app("consumers");
        key(&mut app, "0");
        let effects = key(&mut app, "i");
        find_consumers(&mut app, &effects);
        let last = consumers_popup(&app).map(|popup| popup.items().len() - 1);
        key(&mut app, ">");
        assert_eq!(consumers_popup(&app).map(|popup| popup.selected), last);
        key(&mut app, ",");
        assert_eq!(consumers_popup(&app).map(|popup| popup.selected), Some(0));
    }

    #[test]
    fn pages_to_the_top_of_consumers_whose_prompt_has_scrolled_away() {
        let mut app = consumers_app("consumers");
        key(&mut app, "0");
        let effects = key(&mut app, "i");
        find_consumers(&mut app, &effects);
        let Some(Popup::Consumers(popup)) = &mut app.popup else {
            panic!("expected the consumers popup");
        };
        let dependents = [r#"{"name": "legacy"}"#; 8].join(",");
        popup.report = serde_json::from_str(&format!(
            r#"{{"entity": {{"name": "early"}}, "basis": "textual", "complete": false,
                "incompleteReasons": [{{"detail": "matched by name"}}],
                "dependents": [{dependents}]}}"#
        ))
        .unwrap_or_else(|error| panic!("{error}"));
        app.update(Message::Resize {
            width: 80,
            height: 8,
        });
        key(&mut app, ">");
        key(&mut app, ",");
        assert_eq!(consumers_popup(&app).map(|popup| popup.selected), Some(4));
    }

    #[test]
    fn cycles_the_consumers_depth() {
        let mut app = consumers_app("consumers");
        key(&mut app, "0");
        let effects = key(&mut app, "i");
        find_consumers(&mut app, &effects);
        let mut depths = Vec::new();
        for _ in 0..3 {
            let effects = key(&mut app, "d");
            assert!(app.popup.is_some(), "open until the next report comes");
            depths.push(find_consumers(&mut app, &effects).depth);
            depths.push(consumers_popup(&app).map_or(9, |popup| popup.request.depth));
        }
        assert_eq!(depths, [2, 2, 0, 0, 1, 1]);
        assert_eq!(
            consumers_title(&app).as_deref(),
            Some("Consumers of Outer › early depth ≤ 1")
        );
        key(&mut app, "<esc>");
        assert_eq!(app.popup, None);
        assert!(app.main_focused, "escape closes the popup alone");
    }

    #[test]
    fn says_why_there_are_no_consumers_to_show() {
        let mut app = consumers_app("");
        key(&mut app, "0");
        assert_eq!(key(&mut app, "i"), []);
        assert_eq!(
            app.notice.as_deref(),
            Some("The diff renderer has no consumersCommand")
        );

        let mut app = consumers_app("consumers");
        key(&mut app, "0");
        let effects = key(&mut app, "i");
        let [Effect::Core(Command::FindConsumers(request))] = &effects[..] else {
            panic!("expected the consumers asked for, got {effects:?}");
        };
        app.update(Message::Core(Event::ConsumersFound {
            request: request.clone(),
            report: Err("The consumersCommand failed: no report for depth 7".into()),
        }));
        assert_eq!(
            app.notice.as_deref(),
            Some("The consumersCommand failed: no report for depth 7")
        );
        assert_eq!(app.popup, None);
        assert!(app.main_focused);
    }

    fn rebasing(op: RebaseOp) -> Effect {
        Effect::Core(Command::Rebase {
            op,
            accepted: Vec::new(),
        })
    }

    fn rebase_start(base: Option<&str>, edit: TodoEdit) -> Effect {
        rebasing(RebaseOp::Start {
            base: base.map(str::to_owned),
            edit,
        })
    }

    fn rebase_move(down: bool, by: isize, base: Option<&str>, edit: TodoEdit) -> Effect {
        rebasing(RebaseOp::Move {
            base: base.map(str::to_owned),
            edit,
            down,
            by,
        })
    }

    fn todo_change(hash: &str, command: TodoCommand, flag: &str) -> TodoChange {
        TodoChange {
            hash: hash.into(),
            command,
            flag: flag.into(),
        }
    }

    /// Commits `c0` (the newest) to the root `c{count - 1}`, with the commits panel focused.
    fn commits_panel(count: usize) -> App {
        let mut app = app_with_commits(count, None);
        if let Some(root) = app.commits.items.last_mut() {
            root.parents.clear();
        }
        key(&mut app, "4");
        app
    }

    fn confirm_title(app: &App) -> Option<&str> {
        match &app.popup {
            Some(Popup::Confirm { title, .. }) => Some(title),
            _ => None,
        }
    }

    fn menu_labels(app: &App) -> Vec<(Option<char>, String)> {
        match &app.popup {
            Some(Popup::Menu(menu)) => menu
                .items
                .items
                .iter()
                .map(|item| {
                    let char = item.keys.first().and_then(|key| match key.code {
                        KeyCode::Char(char) => Some(char),
                        _ => None,
                    });
                    (char, item.label.clone())
                })
                .collect(),
            _ => Vec::new(),
        }
    }

    #[test]
    fn squashes_into_the_commit_below_once_confirmed() {
        let mut app = commits_panel(3);
        assert_eq!(key(&mut app, "s"), []);
        assert_eq!(confirm_title(&app), Some("Squash"));
        assert_eq!(
            key(&mut app, "<enter>"),
            [rebase_start(
                Some("c2"),
                TodoEdit::Change(vec![todo_change("c0", TodoCommand::Squash, "")])
            )]
        );
        assert_eq!(shown_status(&app).as_deref(), Some("Squashing"));
        let op = RebaseOp::Start {
            base: Some("c2".into()),
            edit: TodoEdit::Change(vec![todo_change("c0", TodoCommand::Squash, "")]),
        };
        let effects = app.update(Message::Core(Event::Rebased { op, result: Ok(()) }));
        assert_eq!(effects, []);
        assert_eq!(shown_status(&app), None);
    }

    #[test]
    fn squashes_the_second_last_commit_from_the_root_and_not_the_last() {
        let mut app = commits_panel(2);
        key(&mut app, "s");
        assert_eq!(
            key(&mut app, "<enter>"),
            [rebase_start(
                None,
                TodoEdit::Change(vec![todo_change("c0", TodoCommand::Squash, "")])
            )]
        );
        key(&mut app, "j");
        assert_eq!(key(&mut app, "s"), []);
        assert_eq!(
            app.notice.as_deref(),
            Some("There's no commit below to squash into")
        );
        assert_eq!(app.popup, None);
    }

    #[test]
    fn rebases_from_the_root_only_once_it_is_read() {
        let mut app = app_with_commits(2, Some(2));
        key(&mut app, "4");
        key(&mut app, "j");
        assert_eq!(key(&mut app, "e"), []);
        assert_eq!(
            app.notice.as_deref(),
            Some("The commit below isn't loaded yet; scroll down to load the rest")
        );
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
            [rebase_start(
                Some("c2"),
                TodoEdit::Change(vec![todo_change("c0", TodoCommand::Fixup, "-C")])
            )]
        );
        assert_eq!(shown_status(&app).as_deref(), Some("Fixing up"));
        key(&mut app, "f");
        key(&mut app, "<down>");
        key(&mut app, "<up>");
        assert_eq!(
            key(&mut app, "<enter>"),
            [rebase_start(
                Some("c2"),
                TodoEdit::Change(vec![todo_change("c0", TodoCommand::Fixup, "")])
            )],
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
            [rebase_start(
                Some("c1"),
                TodoEdit::Change(vec![todo_change("c0", TodoCommand::Drop, "")])
            )]
        );
        assert_eq!(shown_status(&app).as_deref(), Some("Dropping"));

        let mut app = commits_panel(3);
        app.commits.items[0].parents.push("other".into());
        key(&mut app, "d");
        assert!(
            matches!(&app.popup, Some(Popup::Confirm { prompt, .. }) if prompt.contains("merge commit"))
        );
        assert_eq!(
            key(&mut app, "<enter>"),
            [rebase_start(Some("c1"), TodoEdit::DropMerge("c0".into()))]
        );
    }

    #[test]
    fn edits_a_commit_at_once_and_a_merge_by_stopping_at_it() {
        let mut app = commits_panel(3);
        key(&mut app, "j");
        assert_eq!(
            key(&mut app, "e"),
            [rebase_start(
                Some("c2"),
                TodoEdit::Change(vec![todo_change("c1", TodoCommand::Edit, "")])
            )]
        );
        assert_eq!(shown_status(&app).as_deref(), Some("Rebasing"));
        app.commits.items[1].parents.push("other".into());
        assert_eq!(
            key(&mut app, "e"),
            [rebase_start(Some("c1"), TodoEdit::Break(Vec::new()))]
        );
    }

    /// A rebase stopped at `c2`, above `c3`, with `c0` and `c1` to pick and the update-ref of a
    /// branch.
    fn rebasing_app() -> App {
        let mut app = commits_panel(4);
        let todo = |command| {
            Some(poorgit_git::TodoAction {
                command,
                flag: String::new(),
            })
        };
        for commit in &mut app.commits.items[..2] {
            commit.status = CommitStatus::Rebasing;
            commit.action = todo(TodoCommand::Pick);
        }
        app.commits.items.insert(
            0,
            GitCommit {
                hash: String::new(),
                subject: "refs/heads/topic".into(),
                action: todo(TodoCommand::UpdateRef),
                ..git_commit("", &[])
            },
        );
        app.operation = Some(Operation::Rebase);
        app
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
        assert_eq!(app.popup, None, "without asking");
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
        app.operation = Some(Operation::CherryPick);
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
        app.branches.items = vec![Branch {
            upstream: Some(poorgit_git::Upstream {
                reference: "refs/remotes/origin/main".into(),
                remote: "origin".into(),
                branch: "main".into(),
                status: UpstreamStatus::Tracking {
                    ahead: 0,
                    behind: 0,
                },
            }),
            ..branch("main", true)
        }];
        assert_eq!(
            key(&mut app, "p"),
            [Effect::Core(Command::Sync(SyncOp::Pull {
                upstream: None,
                reconcile: None
            }))]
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
        app.operation = Some(Operation::Rebase);
        key(&mut app, "m");
        assert!(matches!(&app.popup, Some(Popup::Menu(menu)) if menu.title == "Rebase options"));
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
        app.operation = Some(Operation::Merge);
        key(&mut app, "m");
        assert_eq!(
            menu_labels(&app),
            [(Some('c'), "continue".into()), (Some('a'), "abort".into())],
            "a merge has nothing to skip"
        );
        key(&mut app, "<esc>");
        assert_eq!(app.popup, None);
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
        assert_eq!(app.focused, Panel::Files);
        assert_eq!(app.popup, None);

        app.update(Message::Core(Event::Rebased {
            op: RebaseOp::ChangeTodos(Vec::new()),
            result: Err(RebaseFailure::Failed("fatal: no".into())),
        }));
        assert!(matches!(&app.popup, Some(Popup::Alert { message, .. }) if message == "fatal: no"));
    }

    fn conflicts(operation: Operation) -> Result<(), RebaseFailure> {
        Err(RebaseFailure::Conflicts {
            operation: Some(operation),
            left: Vec::new(),
        })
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
        let warns = |app: &App| matches!(&app.popup, Some(Popup::Confirm { prompt, .. }) if prompt == warning);
        let go_on = rebase_effect(RebaseOp::Step(Operation::Rebase, OperationStep::Continue));
        let mut app = commits_panel(3);
        app.update(Message::Core(Event::Rebased {
            op: RebaseOp::Step(Operation::Rebase, OperationStep::Continue),
            result: conflicts(Operation::Merge),
        }));
        refresh_during(&mut app, vec![file(b"UU", "a")], Some(Operation::Merge));
        key(&mut app, "a");
        app.update(Message::Core(Event::Refreshed(Ok(Box::new(Snapshot {
            operation: Some(Operation::Rebase),
            aborted_merge: Some("Merge branch 'topic'".into()),
            ..empty_snapshot(Vec::new())
        })))));
        app.update(Message::Core(Event::ConflictsResolved(Operation::Rebase)));
        assert!(warns(&app));
        key(&mut app, "<esc>");
        key(&mut app, "m");
        assert_eq!(key(&mut app, "c"), []);
        assert!(warns(&app), "later, from the options menu");
        assert_eq!(key(&mut app, "<enter>"), go_on);
    }

    fn rebase_effect(op: RebaseOp) -> Vec<Effect> {
        vec![rebasing(op)]
    }

    fn load_message(app: &mut App, hash: &str, then: MessageFor, message: &str) {
        app.update(Message::CommitMessageLoaded {
            hash: hash.into(),
            then,
            result: Ok(message.into()),
        });
    }

    #[test]
    fn rewords_head_by_amending_and_another_by_stopping_at_it() {
        let mut app = commits_panel(3);
        key(&mut app, "j");
        assert_eq!(
            key(&mut app, "r"),
            [Effect::LoadCommitMessage {
                hash: "c1".into(),
                then: MessageFor::Reword
            }]
        );
        load_message(&mut app, "c1", MessageFor::Reword, "subject\n\nbody\nmore");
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
                stop: stop_at(Some("c2"), &["c1"]),
                summary: "subject reworded".into(),
                description: "body\nmore".into(),
            })
        );
        assert_eq!(shown_status(&app).as_deref(), Some("Rewording"));
        load_message(&mut app, "c0", MessageFor::Reword, "head");
        assert_eq!(
            key(&mut app, "<enter>"),
            rebase_effect(RebaseOp::RewordHead {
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
                original_subject: "subject".into(),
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
                let Some(Effect::Core(Command::Rebase { op, .. })) = key(app, "<enter>").pop()
                else {
                    panic!("{purpose:?}: {:?}", app.notice);
                };
                assert_eq!(app.popup, None);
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
            app.update(Message::PopupRead(app.popups_opened));
            key(&mut app, "<esc>");
            is_back(&app, "answering no");

            let op = submit(&mut app);
            app.alert("in use".into());
            asked(&mut app, op);
            let checked_out = app.head.replace(Head::Branch("other".into()));
            app.update(Message::PopupRead(app.popups_opened));
            key(&mut app, "<esc>");
            is_back(&app, "another checkout");
            app.head = checked_out;

            let op = submit(&mut app);
            app.update(Message::Core(Event::Rebased {
                op,
                result: Err(RebaseFailure::Failed("refused".into())),
            }));
            app.update(Message::PopupRead(app.popups_opened));
            key(&mut app, "<esc>");
            is_back(&app, "a failure");

            let op = submit(&mut app);
            asked(&mut app, op);
            app.update(Message::PopupRead(app.popups_opened));
            app.commits.items.drain(..2);
            assert_eq!(key(&mut app, "<enter>"), []);
            is_back(&app, "answering yes once `HEAD` has moved");
            if !matches!(purpose, Purpose::AmendCommit { .. }) {
                assert_eq!(key(&mut app, "<enter>"), []);
                assert!(app.notice.is_some());
                is_back(&app, "the commit is gone");
            }
        }
    }

    #[test]
    fn rewords_a_merge_by_stopping_first_thing_at_it() {
        let mut app = commits_panel(3);
        app.commits.items[1].parents.push("other".into());
        load_message(&mut app, "c1", MessageFor::Reword, "merge");
        assert_eq!(
            key(&mut app, "<enter>"),
            rebase_effect(RebaseOp::Reword {
                hash: "c1".into(),
                stop: RebaseStop {
                    base: Some("c1".into()),
                    edit: TodoEdit::Break(Vec::new()),
                },
                summary: "merge".into(),
                description: String::new(),
            })
        );
    }

    #[test]
    fn changes_the_commit_asked_about_once_others_come_above_it() {
        let amend = RebaseOp::AmendTo {
            base: Some("c2".into()),
            hash: "c1".into(),
        };
        let reword = RebaseOp::RewordInEditor {
            base: Some("c2".into()),
            hash: "c1".into(),
        };
        for (label, op) in [("A", amend), ("R", reword)] {
            let mut app = commits_panel(3);
            key(&mut app, "j");
            key(&mut app, label);
            let mut newer = app.commits.items[0].clone();
            newer.hash = "newer".into();
            app.commits.items.insert(0, newer);
            assert_eq!(key(&mut app, "<enter>"), rebase_effect(op));
        }
    }

    #[test]
    fn rewords_in_the_editor_once_confirmed() {
        let mut app = commits_panel(3);
        key(&mut app, "R");
        assert_eq!(confirm_title(&app), Some("Reword in editor"));
        assert_eq!(
            key(&mut app, "<enter>"),
            [Effect::Core(Command::Commit(CommitOp::RewordHeadInEditor))]
        );
        key(&mut app, "j");
        key(&mut app, "R");
        let (base, hash) = (Some("c2".to_owned()), "c1".to_owned());
        let op = RebaseOp::RewordInEditor {
            base: base.clone(),
            hash: hash.clone(),
        };
        assert_eq!(key(&mut app, "<enter>"), rebase_effect(op.clone()));
        assert_eq!(
            app.update(Message::Core(Event::Rebased { op, result: Ok(()) })),
            [Effect::Core(Command::Commit(CommitOp::RewordInEditor {
                base,
                hash
            }))]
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
            [Effect::LoadCommitMessage { .. }]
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
        assert_eq!(
            key(&mut app, "<c-j>"),
            rebase_effect(RebaseOp::Move {
                down: true,
                by: 1,
                base: Some("c3".into()),
                edit: TodoEdit::MoveCommits {
                    hashes: vec!["c1".into()],
                    after: None,
                    refs_after: Vec::new(),
                },
            })
        );
        assert_eq!(shown_status(&app).as_deref(), Some("Moving"));
        app.update(Message::Core(Event::Rebased {
            op: RebaseOp::Move {
                down: true,
                by: 1,
                base: Some("c3".into()),
                edit: TodoEdit::MoveCommits {
                    hashes: vec!["c1".into()],
                    after: None,
                    refs_after: Vec::new(),
                },
            },
            result: Ok(()),
        }));
        assert_eq!(
            app.commits.list.selected, 2,
            "the selection follows the commit"
        );
        assert_eq!(
            key(&mut app, "<c-k>"),
            rebase_effect(RebaseOp::Move {
                down: false,
                by: -1,
                base: Some("c3".into()),
                edit: TodoEdit::MoveCommits {
                    hashes: vec!["c2".into()],
                    after: Some("c1".into()),
                    refs_after: Vec::new(),
                },
            })
        );
        key(&mut app, "k");
        key(&mut app, "k");
        assert_eq!(key(&mut app, "<c-k>"), []);
        assert_eq!(app.notice.as_deref(), Some("Cannot move any further"));
        app.commits.items[0].parents.push("other".into());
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
        assert_eq!(app.commits.list.selected, 0);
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
            op: RebaseOp::Move {
                base: None,
                edit: TodoEdit::Change(Vec::new()),
                down: true,
                by: 1,
            },
            result: Ok(()),
        }));
        assert_eq!(app.view(Panel::Commits), View::Reflog);
        assert_eq!(app.commits.list.selected, 2);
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
        assert_eq!(app.commits.list.selected_range(), 0..=1);
        key(&mut app, "<esc>");
        assert_eq!(app.commits.list.selected_range(), 1..=1, "escape ends it");
        key(&mut app, "<s-down>");
        key(&mut app, "<s-down>");
        assert_eq!(app.commits.list.selected_range(), 1..=3);
        key(&mut app, "k");
        assert_eq!(
            app.commits.list.selected_range(),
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
        let squash = TodoEdit::Change(vec![
            todo_change("c0", TodoCommand::Squash, ""),
            todo_change("c1", TodoCommand::Squash, ""),
        ]);
        assert_eq!(
            key(&mut app, "<enter>"),
            [rebase_start(Some("c3"), squash.clone())]
        );
        app.update(Message::Core(Event::Rebased {
            op: RebaseOp::Start {
                base: Some("c3".into()),
                edit: squash,
            },
            result: Ok(()),
        }));
        assert_eq!(
            (app.commits.list.selected, app.commits.list.range),
            (0, None),
            "the commit left in the first one's place is selected"
        );

        key(&mut app, "j");
        key(&mut app, "<s-down>");
        key(&mut app, "d");
        assert_eq!(
            key(&mut app, "<enter>"),
            [rebase_start(
                Some("c3"),
                TodoEdit::Change(vec![
                    todo_change("c1", TodoCommand::Drop, ""),
                    todo_change("c2", TodoCommand::Drop, ""),
                ])
            )]
        );
        assert_eq!(
            key(&mut app, "e"),
            [rebase_start(
                Some("c3"),
                TodoEdit::Change(vec![
                    todo_change("c1", TodoCommand::Edit, ""),
                    todo_change("c2", TodoCommand::Edit, ""),
                ])
            )]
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
        app.commits.items[2].parents.push("other".into());
        key(&mut app, "v");
        key(&mut app, "j");
        key(&mut app, "j");
        assert_eq!(
            key(&mut app, "e"),
            [rebase_start(
                Some("c2"),
                TodoEdit::Break(vec![
                    todo_change("c0", TodoCommand::Edit, ""),
                    todo_change("c1", TodoCommand::Edit, ""),
                ])
            )],
            "stopping at the merge, which can't be edited"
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

    #[test]
    fn works_out_a_moves_destination_among_a_stacks_branches() {
        // The commits at 2 and 3 move. The first is the head of `top`, the one below them of
        // `x1` and `x2`, and the one at 0 of `y`.
        let stack: Vec<Vec<String>> = [&["y"][..], &[], &["top"], &[], &["x1", "x2"], &[]]
            .iter()
            .map(|branches| branches.iter().map(|&branch| branch.to_owned()).collect())
            .collect();
        let to = |index, refs_above| Destination { index, refs_above };
        for (name, destination, offset, index, branches) in [
            ("past the commit below", to(5, 0), 1, 5, &[][..]),
            (
                "below the branches of the commit below",
                to(4, 2),
                0,
                4,
                &["x1", "x2", "top"],
            ),
            (
                "between the branches of the commit below",
                to(4, 1),
                0,
                4,
                &["x1", "top"],
            ),
            ("to the bottom", to(6, 0), 2, 6, &[]),
            (
                "above the branches of the first moved commit",
                to(2, 0),
                0,
                4,
                &[],
            ),
            (
                "below the branches of the commit above",
                to(1, 0),
                -1,
                1,
                &[],
            ),
            (
                "to the top, below the branches there",
                to(0, 1),
                -2,
                0,
                &["y"],
            ),
        ] {
            assert_eq!(destination.offset(2, 3), offset, "{name}");
            assert_eq!(
                move_commits_to_args(&stack, 2, 3, destination),
                (index, branches.iter().map(|&b| b.to_owned()).collect()),
                "{name}"
            );
        }
        assert_eq!(move_commits_to_args(&[], 2, 3, to(5, 0)), (5, Vec::new()));
    }

    /// Commits `c0` to `c4` on `main`, with `rebase.updateRefs` set and branch `lower` at `c2`.
    fn stacked_commits_panel() -> App {
        let mut app = commits_panel(5);
        app.updates_refs = true;
        app.branches.items.push(Branch {
            hash: "c2".into(),
            ..branch("lower", false)
        });
        app
    }

    /// Does `kind` with the pointer on the commits panel's `row`th visible row.
    fn on_commit_row(app: &mut App, kind: Mouse, row: u16) -> Vec<Effect> {
        let inner = view::inner(app.areas().panel(Panel::Commits));
        mouse(app, kind, inner.x + 1, inner.y + row)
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
            [rebase_move(
                true,
                1,
                Some("c3"),
                TodoEdit::MoveCommits {
                    hashes: vec!["c0".into()],
                    after: Some("c2".into()),
                    refs_after: vec!["refs/heads/lower".into()],
                }
            )]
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
        assert!(app.commits.list.selects_several(), "pressing keeps it");
        on_commit_row(&mut app, Mouse::Release, 0);
        assert_eq!(app.commits.list.selected_range(), 0..=0);
        on_commit_row(&mut app, Mouse::Click, 2);
        assert_eq!(
            app.commit_rows(Panel::Commits),
            None,
            "elsewhere, a click as ever"
        );
        assert_eq!(app.commits.list.selected, 2);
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
        assert_eq!(app.commits.list.selected, 0);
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
        assert_eq!(app.commits.list.offset, 1);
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
            [rebase_move(
                true,
                0,
                Some("c3"),
                TodoEdit::MoveCommits {
                    hashes: vec!["c1".into()],
                    after: Some("c2".into()),
                    refs_after: vec!["refs/heads/lower".into()],
                }
            )],
            "to the end of lower first, staying where it is"
        );
        key(&mut app, "j");
        assert_eq!(
            key(&mut app, "<c-k>"),
            [rebase_move(
                false,
                0,
                Some("c3"),
                TodoEdit::MoveCommits {
                    hashes: vec!["c2".into()],
                    after: None,
                    refs_after: Vec::new(),
                }
            )],
            "out of lower, staying where it is"
        );
        app.updates_refs = false;
        assert_eq!(
            key(&mut app, "<c-k>"),
            [rebase_move(
                false,
                -1,
                Some("c3"),
                TodoEdit::MoveCommits {
                    hashes: vec!["c2".into()],
                    after: Some("c1".into()),
                    refs_after: Vec::new(),
                }
            )],
            "past the commit above, without rebase.updateRefs"
        );
    }

    #[test]
    fn moves_a_range_of_commits_by_rebasing() {
        let mut app = commits_panel(5);
        key(&mut app, "j");
        key(&mut app, "v");
        key(&mut app, "j");
        let down = RebaseOp::Move {
            down: true,
            by: 1,
            base: Some("c4".into()),
            edit: TodoEdit::MoveCommits {
                hashes: vec!["c1".into(), "c2".into()],
                after: None,
                refs_after: Vec::new(),
            },
        };
        assert_eq!(key(&mut app, "<c-j>"), rebase_effect(down.clone()));
        app.update(Message::Core(Event::Rebased {
            op: down,
            result: Ok(()),
        }));
        assert_eq!(
            app.commits.list.selected_range(),
            2..=3,
            "the range follows the commits"
        );
        assert_eq!(
            key(&mut app, "<c-j>"),
            [rebase_move(
                true,
                1,
                None,
                TodoEdit::MoveCommits {
                    hashes: vec!["c2".into(), "c3".into()],
                    after: None,
                    refs_after: Vec::new(),
                }
            )],
            "below the root"
        );
        key(&mut app, "<s-down>");
        assert_eq!(key(&mut app, "<c-j>"), []);
        assert_eq!(app.notice.as_deref(), Some("Cannot move any further"));
        key(&mut app, "<s-up>");
        assert_eq!(
            key(&mut app, "<c-k>"),
            [rebase_move(
                false,
                -1,
                Some("c4"),
                TodoEdit::MoveCommits {
                    hashes: vec!["c2".into(), "c3".into()],
                    after: Some("c1".into()),
                    refs_after: Vec::new(),
                }
            )]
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
        assert_eq!(app.commits.list.selected_range(), 0..=1);
        key(&mut app, "<esc>");
        key(&mut app, "j");
        key(&mut app, "<s-down>");
        assert_eq!(key(&mut app, "s"), [], "c1 and c2, which isn't a todo");
        assert_eq!(app.notice.as_deref(), Some(MUST_SELECT_TODOS));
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
            app.commits.list.selected_range(),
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
            rebase_effect(RebaseOp::AmendTo {
                base: Some("c2".into()),
                hash: "c1".into()
            })
        );
        assert_eq!(shown_status(&app).as_deref(), Some("Amending"));
        key(&mut app, "k");
        key(&mut app, "A");
        assert_eq!(
            key(&mut app, "<enter>"),
            [Effect::Core(Command::Commit(CommitOp::Amend))],
            "head, by amending"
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
            rebase_effect(RebaseOp::CreateFixup {
                hash: "c1".into(),
                into_branch: None,
            })
        );
        assert_eq!(shown_status(&app).as_deref(), Some("Creating fixup commit"));
        key(&mut app, "F");
        assert_eq!(
            key(&mut app, "r"),
            [Effect::LoadCommitMessage {
                hash: "c1".into(),
                then: MessageFor::Amend {
                    with_changes: false
                }
            }]
        );
        load_message(
            &mut app,
            "c1",
            MessageFor::Amend {
                with_changes: false,
            },
            "old subject",
        );
        assert_eq!(
            commit_popup(&app).map(CommitMessage::titles),
            Some(("Create \"amend!\" commit", "Commit description"))
        );
        type_text(&mut app, "!");
        assert_eq!(
            key(&mut app, "<enter>"),
            rebase_effect(RebaseOp::CreateAmend {
                hash: "c1".into(),
                original_subject: "old subject".into(),
                summary: "old subject!".into(),
                description: String::new(),
                with_changes: false,
                into_branch: None,
            })
        );
    }

    #[test]
    fn moves_a_new_fixup_commit_to_the_end_of_its_stacked_branch() {
        let mut app = stacked_commits_panel();
        for _ in 0..3 {
            key(&mut app, "j");
        }
        key(&mut app, "F");
        let into_lower = Some(IntoBranch {
            base: Some("c3".into()),
            head: "c2".into(),
        });
        assert_eq!(
            key(&mut app, "f"),
            rebase_effect(RebaseOp::CreateFixup {
                hash: "c3".into(),
                into_branch: into_lower.clone(),
            }),
            "a fixup of c3 goes after lower's head c2"
        );
        key(&mut app, "F");
        key(&mut app, "r");
        load_message(
            &mut app,
            "c3",
            MessageFor::Amend {
                with_changes: false,
            },
            "old subject",
        );
        assert_eq!(
            key(&mut app, "<enter>"),
            rebase_effect(RebaseOp::CreateAmend {
                hash: "c3".into(),
                original_subject: "old subject".into(),
                summary: "old subject".into(),
                description: String::new(),
                with_changes: false,
                into_branch: into_lower,
            })
        );
        key(&mut app, "k");
        key(&mut app, "k");
        key(&mut app, "F");
        assert_eq!(
            key(&mut app, "f"),
            rebase_effect(RebaseOp::CreateFixup {
                hash: "c1".into(),
                into_branch: None,
            }),
            "c1 is on the checked-out branch, where the fixup is made"
        );
        app.commits.items[3].status = CommitStatus::Merged;
        key(&mut app, "j");
        key(&mut app, "j");
        key(&mut app, "F");
        assert_eq!(
            key(&mut app, "f"),
            rebase_effect(RebaseOp::CreateFixup {
                hash: "c3".into(),
                into_branch: None,
            }),
            "nor for a merged commit"
        );
    }

    #[test]
    fn applies_fixup_commits_above_the_selection_or_in_the_branch() {
        let mut app = commits_panel(4);
        key(&mut app, "j");
        key(&mut app, "S");
        assert_eq!(
            key(&mut app, "a"),
            rebase_effect(RebaseOp::Autosquash(Some("c1".into())))
        );
        key(&mut app, "S");
        assert_eq!(key(&mut app, "b"), []);
        assert!(
            app.notice
                .as_deref()
                .is_some_and(|notice| notice.starts_with("Cannot squash commits in current branch"))
        );
        app.commits.items[2].status = CommitStatus::Merged;
        key(&mut app, "S");
        assert_eq!(
            key(&mut app, "b"),
            rebase_effect(RebaseOp::Autosquash(Some("c1".into())))
        );
        key(&mut app, "j");
        key(&mut app, "j");
        key(&mut app, "S");
        assert_eq!(
            key(&mut app, "a"),
            rebase_effect(RebaseOp::Autosquash(None)),
            "from the root"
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
        if let Some(todo) = &mut app.commits.items[1].action {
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
        app.commits.items[2].status = CommitStatus::Merged;
        assert_eq!(
            key(&mut app, "i"),
            [rebase_start(Some("c2"), TodoEdit::Break(Vec::new()))]
        );
    }

    const CONFLICTED: &str = "a\n<<<<<<< HEAD\nours\n=======\ntheirs\n>>>>>>> topic\nb\n";

    /// A refresh finding `files`, while `operation` is under way.
    fn refresh_during(
        app: &mut App,
        files: Vec<File>,
        operation: Option<Operation>,
    ) -> Vec<Effect> {
        app.update(Message::Core(Event::Refreshed(Ok(Box::new(Snapshot {
            operation,
            ..empty_snapshot(files)
        })))))
    }

    /// The files panel on `a`, conflicted, its conflicts read; `b`, changed, is left out while
    /// there are conflicts.
    fn merging_app() -> App {
        let (mut app, effects) = app_with(vec![file(b"UU", "a"), file(b"M ", "b")]);
        assert!(effects.contains(&Effect::Core(Command::LoadConflicts("a".into()))));
        assert!(renders(&effects).is_empty(), "no diff of a conflicted file");
        app.update(Message::Core(Event::ConflictsLoaded {
            path: "a".into(),
            result: Ok(CONFLICTED.into()),
        }));
        app
    }

    fn discard(op: DiscardOp) -> Effect {
        Effect::Core(Command::Discard {
            op,
            accepted: Vec::new(),
        })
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

    /// The files panel of a repository with a submodule at `lib` and a linked worktree at `tree`.
    fn app_with_repositories(files: Vec<File>) -> App {
        let mut app = app_with_worktrees();
        key(&mut app, "[");
        let mut worktrees = app.worktrees.items.clone();
        worktrees[1].path = "/code/repo/tree".into();
        let snapshot = Snapshot {
            worktrees,
            submodules: app.submodules.items.clone(),
            ..empty_snapshot(files)
        };
        app.update(Message::Core(Event::Refreshed(Ok(Box::new(snapshot)))));
        app
    }

    #[test]
    fn discards_a_submodule_or_worktree_on_its_own() {
        for (path, menu_key, op) in [
            ("lib", "<enter>", DiscardOp::Submodule("lib".into())),
            ("tree", "w", DiscardOp::Worktree("/code/repo/tree".into())),
        ] {
            let mut app = app_with_repositories(vec![file(b"??", path)]);
            key(&mut app, "d");
            assert_eq!(key(&mut app, menu_key), [discard(op)]);
        }
        for (path, refused) in [
            ("lib", "Multiselection not supported for submodules"),
            ("tree", "Multiselection not supported for worktrees"),
        ] {
            let mut app = app_with_repositories(vec![file(b"D ", path), file(b"??", path)]);
            key(&mut app, "d");
            assert!(app.popup.is_some(), "one, with two changes");
            let mut app = app_with_repositories(vec![file(b" M", "a"), file(b" M", path)]);
            assert_eq!(key(&mut app, "d"), []);
            assert_eq!(app.notice.as_deref(), Some(refused));
            assert_eq!(app.popup, None);
        }
    }

    #[test]
    fn stages_the_selected_files_and_directories_or_all() {
        let files = || {
            vec![
                file(b" M", "a"),
                file(b"??", "dir/new"),
                file(b"UU", "dir/x"),
                file(b"M ", "z"),
            ]
        };
        let toggle = |files: &[File]| [Effect::Core(Command::ToggleStaged(files.to_vec()))];
        let (mut app, _) = app_with(files());
        // The conflict shows alone until it's resolved.
        assert_eq!(key(&mut app, "a"), toggle(&files()[2..3]));
        app.files.show_only(None);
        key(&mut app, "<");
        assert_eq!(key(&mut app, "a"), toggle(&files()));
        assert_eq!(key(&mut app, "<space>"), toggle(&files()));
        key(&mut app, "j");
        assert_eq!(key(&mut app, "<space>"), toggle(&files()[..1]));
        key(&mut app, "v");
        key(&mut app, "j");
        key(&mut app, "j");
        assert_eq!(key(&mut app, "<space>"), toggle(&files()[..3]));

        let (mut app, _) = app_with(Vec::new());
        assert_eq!(key(&mut app, "a"), []);
        assert_eq!(key(&mut app, "<space>"), []);
    }

    #[test]
    fn resolves_a_conflict_without_markers_from_the_menu() {
        let binary = File {
            conflict_marker_size: 0,
            ..file(b"UU", "a")
        };
        for open in ["<space>", "<enter>", "M"] {
            let (mut app, effects) = app_with(vec![binary.clone()]);
            assert_eq!(
                renders(&effects).len(),
                1,
                "its diff, as there are no markers"
            );
            assert_eq!(key(&mut app, open), []);
            assert_eq!(
                menu_labels(&app),
                [
                    (Some('c'), "Use current changes".into()),
                    (Some('i'), "Use incoming changes".into()),
                    (Some('k'), "Keep file as it is".into()),
                    (Some('d'), "Delete file".into()),
                    (Some('m'), "Open external merge tool".into()),
                ]
            );
            assert_eq!(
                key(&mut app, "i"),
                [Effect::Core(Command::ResolveConflict {
                    path: "a".into(),
                    resolution: Resolution::Theirs
                })]
            );
        }
    }

    #[test]
    fn resolves_a_submodules_conflict_as_the_commit_checked_out() {
        let conflict = File {
            conflict_marker_size: 0,
            ..file(b"UU", "lib")
        };
        let (mut app, _) = app_with(vec![conflict]);
        let with_submodule = app_with_worktrees();
        app.worktrees.items = with_submodule.worktrees.items;
        app.submodules.items = with_submodule.submodules.items;
        assert_eq!(key(&mut app, "<space>"), []);
        assert_eq!(
            menu_labels(&app),
            [
                (Some('k'), "Use the commit checked out".into()),
                (Some('m'), "Open external merge tool".into()),
            ]
        );
        assert_eq!(
            key(&mut app, "k"),
            [Effect::Core(Command::ResolveConflict {
                path: "lib".into(),
                resolution: Resolution::Keep
            })]
        );
    }

    #[test]
    fn keeps_or_deletes_a_file_one_side_deleted() {
        let keep = (Some('k'), "Keep file".to_owned());
        let delete = (Some('d'), "Delete file".to_owned());
        for (status, labels) in [
            (b"UD", vec![delete.clone(), keep.clone()]),
            (b"AU", vec![keep, delete.clone()]),
            (b"DD", vec![delete]),
        ] {
            for open in ["<space>", "<enter>", "M"] {
                let (mut app, _) = app_with(vec![file(status, "a")]);
                assert_eq!(key(&mut app, open), []);
                assert_eq!(menu_labels(&app), labels);
                assert_eq!(
                    key(&mut app, "d"),
                    [Effect::Core(Command::ResolveConflict {
                        path: "a".into(),
                        resolution: Resolution::Delete
                    })]
                );
            }
        }
    }

    #[test]
    fn discards_no_unstaged_changes_of_a_conflict() {
        for status in [b"AA", b"AU", b"DD", b"DU"] {
            let (mut app, _) = app_with(vec![file(b"MM", "a"), file(status, "conflict")]);
            // All of them, rather than the conflict alone.
            app.files.show_only(None);
            app.files_list.selected = 0;
            key(&mut app, "d");
            assert_eq!(key(&mut app, "u"), []);
            assert_eq!(
                app.notice.as_deref(),
                Some("Files with merge conflicts have no staged version to go back to.")
            );
        }
    }

    #[test]
    fn shows_the_new_file_where_one_is_staged_as_deleted() {
        let (mut app, _) = app_with(vec![file(b"D ", "x"), file(b"??", "x")]);
        let effects = key(&mut app, "j");
        let sides: Vec<&Source> = effects
            .iter()
            .filter_map(|effect| match effect {
                Effect::Render { request, .. } => Some(&request.source),
                _ => None,
            })
            .collect();
        assert_eq!(
            sides,
            [
                &Source::Side(DiffSide::Untracked),
                &Source::Side(DiffSide::Staged)
            ]
        );
    }

    #[test]
    fn asks_before_discarding_what_would_be_lost_for_good() {
        let (mut app, _) = app_with(vec![file(b"??", "nested")]);
        key(&mut app, "d");
        let effects = key(&mut app, "x");
        let [Effect::Core(Command::Discard { op, accepted })] = &effects[..] else {
            panic!("{effects:?}");
        };
        assert_eq!(accepted, &[]);
        let losses = vec![
            DiscardLoss::History("nested".into()),
            DiscardLoss::Changes("in/tree".into()),
            DiscardLoss::Commits("in/tree".into()),
            DiscardLoss::Submodules("in/tree".into()),
            DiscardLoss::Ignored((0..12).map(|index| format!("in/tree/{index}")).collect()),
        ];
        let would_lose = || {
            Message::Core(Event::Discarded {
                op: op.clone(),
                result: Ok(losses.clone()),
            })
        };
        assert_eq!(app.update(would_lose()), [Effect::GiveTimeToRead(1)]);
        let Some(Popup::Confirm { title, prompt, .. }) = &app.popup else {
            panic!("{:?}", app.popup);
        };
        assert_eq!(title, "Discard changes");
        assert_eq!(
            prompt,
            "Discarding this also discards the following. Are you sure?\n\n\
             - 'nested': the repository with all of its history\n\
             - 'in/tree': uncommitted changes\n\
             - 'in/tree': commits that are on no branch\n\
             - 'in/tree': the history of its submodules\n\
             - ignored: in/tree/0, in/tree/1, in/tree/2, in/tree/3, in/tree/4, in/tree/5, \
             in/tree/6, in/tree/7, in/tree/8, in/tree/9, and 2 more"
        );
        assert_eq!(key(&mut app, "<esc>"), []);
        assert_eq!(app.popup, None);

        app.update(would_lose());
        app.update(Message::PopupRead(1));
        assert_eq!(key_at_once(&mut app, "<enter>"), [], "meant for the panel");
        assert!(app.popup.is_some());
        app.update(Message::PopupRead(2));
        assert_eq!(
            key(&mut app, "<enter>"),
            [Effect::Core(Command::Discard {
                op: op.clone(),
                accepted: losses.clone(),
            })]
        );
        assert!(
            !app.command_log
                .entries
                .iter()
                .any(|entry| matches!(entry, command_log::Entry::Action(_))),
            "only once it starts discarding"
        );
    }

    fn reset_to(to: &str, mode: ResetMode) -> Effect {
        let to = to.to_owned();
        discard(DiscardOp::Reset(Reset::To { to, mode }))
    }

    #[test]
    fn offers_to_reset_to_the_selected_commit_branch_or_tag() {
        let mut branches = app_with_branches();
        key(&mut branches, "j");
        let mut remote_branches = app_with_branches();
        key(&mut remote_branches, "]");
        key(&mut remote_branches, "<enter>");
        let mut tags = app_with_reflog_and_tags();
        key(&mut tags, "3");
        key(&mut tags, "[");
        key(&mut tags, "[");
        let mut reflog = app_with_reflog_and_tags();
        key(&mut reflog, "4");
        key(&mut reflog, "]");
        let mut commits = commits_panel(3);
        key(&mut commits, "j");
        for (mut app, title, to) in [
            (branches, "Reset 'main' to feature", "refs/heads/feature"),
            (
                remote_branches,
                "Reset 'main' to origin/topic",
                "refs/remotes/origin/topic",
            ),
            (tags, "Reset 'main' to v1", "refs/tags/v1"),
            (reflog, "Reset 'main' to r0", "r0"),
            (commits, "Reset 'main' to c1", "c1"),
            (
                app_on_branch(tracking(0, 1), false),
                "Reset 'topic' to fork/topic",
                "refs/remotes/fork/topic",
            ),
        ] {
            assert_eq!(key(&mut app, "g"), []);
            let Some(Popup::Menu(menu)) = &app.popup else {
                panic!("no menu for {to}");
            };
            assert_eq!(menu.title, title);
            assert_eq!(
                menu_labels(&app),
                [
                    (Some('m'), "Mixed reset".into()),
                    (Some('s'), "Soft reset".into()),
                    (Some('h'), "Hard reset".into()),
                ]
            );
            assert_eq!(key(&mut app, "h"), [reset_to(to, ResetMode::Hard)]);
            assert_eq!(shown_status(&app).as_deref(), Some("Resetting"));
        }
    }

    #[test]
    fn resets_to_no_upstream_that_isnt_there() {
        let gone = poorgit_git::Upstream {
            reference: "refs/remotes/fork/topic".into(),
            remote: "fork".into(),
            branch: "topic".into(),
            status: UpstreamStatus::Gone,
        };
        for upstream in [None, Some(gone)] {
            let mut app = app_on_branch(upstream, false);
            assert_eq!(key(&mut app, "g"), []);
            assert_eq!(app.popup, None);
            assert!(app.notice.is_some_and(|notice| notice.contains("upstream")));
        }
    }

    #[test]
    fn selects_the_commit_reset_to_once_reset() {
        let mut app = commits_panel(3);
        key(&mut app, "j");
        key(&mut app, "g");
        let [Effect::Core(Command::Discard { op, .. })] = &key(&mut app, "m")[..] else {
            panic!("no reset");
        };
        app.update(Message::Core(Event::Discarded {
            op: op.clone(),
            result: Ok(Vec::new()),
        }));
        assert_eq!(app.commits.list.selected, 0);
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
            result: Ok(vec![
                DiscardLoss::Operation(Operation::Merge),
                DiscardLoss::Uncommitted(vec!["file".into()]),
                DiscardLoss::Untracked(vec!["new".into(), "other".into()]),
            ]),
        }));
        let Some(Popup::Confirm { title, prompt, .. }) = &app.popup else {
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

    #[test]
    fn asks_what_discarding_loses_once_what_was_opened_since_is_closed() {
        let (mut app, _) = app_with(vec![file(b"??", "nested"), file(b"M ", "staged")]);
        key(&mut app, "j");
        key(&mut app, "d");
        let effects = key(&mut app, "x");
        let [Effect::Core(Command::Discard { op, .. })] = &effects[..] else {
            panic!("{effects:?}");
        };
        key(&mut app, "c");
        let popup = app.popup.clone();
        assert!(matches!(popup, Some(Popup::CommitMessage(_))), "{popup:?}");
        let would_lose = |app: &mut App| {
            let result = Ok(vec![DiscardLoss::History("nested".into())]);
            app.update(Message::Core(Event::Discarded {
                op: op.clone(),
                result,
            }))
        };
        assert_eq!(would_lose(&mut app), []);
        assert_eq!(app.popup, popup);
        assert_eq!(key(&mut app, "<esc>"), [Effect::GiveTimeToRead(1)]);
        assert_eq!(confirm_title(&app), Some("Discard changes"));

        would_lose(&mut app);
        app.popup = popup;
        would_lose(&mut app);
        app.head = Some(Head::Branch("other".into()));
        assert_eq!(key(&mut app, "<esc>"), []);
        assert_eq!(app.popup, None, "what it was about is no longer there");
        assert!(app.notice.is_some());
    }

    #[test]
    fn refreshes_the_files_behind_another_tab() {
        let (mut app, _) = app_with(vec![file(b" M", "a")]);
        key(&mut app, "]");
        app.update(Message::Core(Event::Refreshed(Ok(Box::new(
            empty_snapshot(vec![file(b"??", "b")]),
        )))));
        key(&mut app, "[");
        assert_eq!(
            app.selected_node().map(|node| node.path().to_string()),
            Some("b".into())
        );
    }

    fn selected_paths(app: &App) -> Vec<String> {
        let rows = app.files.rows();
        rows[app.files_list.selected_range()]
            .iter()
            .map(|row| row.node.path().to_string())
            .collect()
    }

    #[test]
    fn discards_a_range_of_files_each_once() {
        let files = || {
            vec![
                file(b"M ", "dir/a"),
                file(b"??", "dir/sub/b"),
                file(b"UU", "other/c"),
                file(b" M", "other/d"),
                file(b"??", "z"),
            ]
        };
        let (mut app, _) = app_with(files());
        // The conflict shows alone until it's resolved.
        app.files.show_only(None);
        key(&mut app, "j");
        key(&mut app, "v");
        for _ in 0..5 {
            key(&mut app, "j");
        }
        assert_eq!(
            selected_paths(&app),
            ["dir", "dir/a", "dir/sub", "dir/sub/b", "other", "other/c"]
        );
        key(&mut app, "d");
        let op = DiscardOp::Files {
            discards: Discards::All,
            files: files()[..4].to_vec(),
            directories: vec!["dir".into(), "other".into()],
        };
        assert_eq!(key(&mut app, "x"), [discard(op.clone())]);

        let would_lose = Ok(vec![DiscardLoss::Changes("dir/sub/b".into())]);
        app.update(Message::Core(Event::Discarded {
            op: op.clone(),
            result: would_lose,
        }));
        key(&mut app, "<esc>");
        assert!(app.files_list.selects_several(), "answering no keeps it");
        let discarded = |op: &DiscardOp| {
            Message::Core(Event::Discarded {
                op: op.clone(),
                result: Ok(Vec::new()),
            })
        };
        app.update(discarded(&DiscardOp::Worktree("/code/linked".into())));
        key(&mut app, "j");
        key(&mut app, "j");
        app.update(discarded(&op));
        assert!(app.files_list.selects_several(), "another range");
        key(&mut app, "k");
        app.update(discarded(&op));
        assert_eq!(selected_paths(&app), ["dir"]);
    }

    #[test]
    fn keeps_a_range_of_files_only_while_it_selects_the_same_ones() {
        let files =
            |names: &[&str]| -> Vec<File> { names.iter().map(|name| file(b" M", name)).collect() };
        let range = |app: &mut App| {
            let names = ["b", "d", "f"];
            app.update(Message::Core(Event::Refreshed(Ok(Box::new(
                empty_snapshot(files(&names)),
            )))));
            app.files_list = ListState::default();
            key(app, "j");
            key(app, "<s-down>");
            assert_eq!(selected_paths(app), ["b", "d"]);
        };
        let (mut app, _) = app_with(Vec::new());
        for (after, selected) in [
            (&["a", "b", "d", "f"][..], &["b", "d"][..]),
            (&["b", "c", "d", "f"], &["d"]),
            (&["d", "f"], &["d"]),
            (&["b", "f"], &["f"]),
        ] {
            range(&mut app);
            app.update(Message::Core(Event::Refreshed(Ok(Box::new(
                empty_snapshot(files(after)),
            )))));
            assert_eq!(selected_paths(&app), selected, "{after:?}");
        }
        range(&mut app);
        key(&mut app, "-");
        assert!(!app.files_list.selects_several(), "collapsed");
    }

    #[test]
    fn refuses_a_range_of_files_for_what_acts_on_one() {
        let (mut app, _) = app_with(vec![file(b" M", "a"), file(b" M", "b")]);
        key(&mut app, "j");
        key(&mut app, "<s-down>");
        for one in ["<enter>", "M"] {
            assert_eq!(key(&mut app, one), []);
            assert_eq!(
                app.notice.as_deref(),
                Some("Action does not support range selection, please select a single item"),
                "{one}"
            );
        }
        key(&mut app, "<esc>");
        assert_eq!(selected_paths(&app), ["b"]);
    }

    #[test]
    fn shows_only_the_conflicted_files_while_there_are_some() {
        let mut app = App::new("repo".into(), Config::default(), Background::Dark);
        let shown = |app: &App| -> Vec<String> {
            app.files
                .rows()
                .iter()
                .map(|row| row.node.path().to_string())
                .collect()
        };
        refresh_during(&mut app, vec![file(b"M ", "b")], None);
        assert_eq!(shown(&app), ["b"]);
        refresh_during(
            &mut app,
            vec![file(b"UU", "a"), file(b"M ", "b")],
            Some(Operation::Merge),
        );
        assert_eq!(shown(&app), ["a"]);
        refresh_during(
            &mut app,
            vec![file(b"M ", "a"), file(b"M ", "b"), file(b"AA", "c")],
            Some(Operation::Merge),
        );
        assert_eq!(shown(&app), [".", "a", "c"], "a, resolved, stays to check");
        refresh_during(
            &mut app,
            vec![file(b"M ", "a"), file(b"M ", "b"), file(b"M ", "c")],
            Some(Operation::Merge),
        );
        assert_eq!(shown(&app), [".", "a", "b", "c"]);
    }

    #[test]
    fn finds_conflicts_by_the_files_marker_size() {
        let (mut app, _) = app_with(vec![File {
            conflict_marker_size: 10,
            ..file(b"UU", "a")
        }]);
        key(&mut app, "j");
        app.update(Message::Core(Event::ConflictsLoaded {
            path: "a".into(),
            result: Ok("<<<<<<<<<< HEAD\nours\n==========\ntheirs\n>>>>>>>>>> topic\n".into()),
        }));
        assert!(app.merge.as_ref().is_some_and(MergeView::has_conflicts));
        app.update(Message::Core(Event::ConflictsLoaded {
            path: "a".into(),
            result: Ok(CONFLICTED.into()),
        }));
        assert_eq!(
            app.merge, None,
            "7-character markers aren't this file's, and it shows as resolved"
        );
        assert_eq!(app.unmarked.as_deref(), Some("a"));
    }

    #[test]
    fn shows_a_conflicted_files_conflicts_and_resolves_them_a_hunk_at_a_time() {
        let mut app = merging_app();
        assert_eq!(app.pane_title(PaneId::Main), "Merge conflicts");
        assert!(!app.shows(PaneId::Secondary));
        key(&mut app, "<enter>");
        assert!(app.main_focused, "enter goes into the conflicts");
        key(&mut app, "<down>");
        assert_eq!(app.merge.as_ref().map(MergeView::pick), Some(Pick::Bottom));
        let effects = key(&mut app, "<space>");
        assert_eq!(
            effects[0],
            Effect::Core(Command::WriteFile {
                path: "a".into(),
                content: "a\ntheirs\nb\n".into()
            })
        );
        assert!(
            !app.main_focused,
            "the last conflict resolved goes back to the files"
        );
    }

    #[test]
    fn scrolls_conflicts_sideways_until_they_are_left() {
        let mut app = merging_app();
        let left = |app: &App| app.merge.as_ref().map(|merge| merge.left);
        key(&mut app, "0");
        key(&mut app, "L");
        assert!(left(&app) > Some(0));
        key(&mut app, "<down>");
        assert!(left(&app) > Some(0), "selecting a hunk keeps it");
        key(&mut app, "<esc>");
        assert_eq!(left(&app), Some(0));
    }

    #[test]
    fn picks_both_hunks_and_undoes_a_pick() {
        let mut app = merging_app();
        key(&mut app, "0");
        let effects = key(&mut app, "b");
        assert_eq!(
            effects.first(),
            Some(&Effect::Core(Command::WriteFile {
                path: "a".into(),
                content: "a\nours\ntheirs\nb\n".into()
            }))
        );
        key(&mut app, "0");
        assert_eq!(
            key(&mut app, "z"),
            [Effect::Core(Command::WriteFile {
                path: "a".into(),
                content: CONFLICTED.into()
            })]
        );
        assert_eq!(
            key(&mut app, "e"),
            [Effect::Edit {
                paths: vec!["a".into()],
                line: Some(2),
                diff: None,
            }]
        );
    }

    #[test]
    fn resolves_the_conflicts_shown_while_the_status_panel_is_focused() {
        let mut app = merging_app();
        key(&mut app, "]");
        key(&mut app, "1");
        assert!(app.shown_merge().is_some());
        key(&mut app, "0");
        let effects = key(&mut app, "b");
        assert_eq!(
            effects.first(),
            Some(&Effect::Core(Command::WriteFile {
                path: "a".into(),
                content: "a\nours\ntheirs\nb\n".into()
            }))
        );
    }

    #[test]
    fn shows_the_diff_of_a_conflicted_file_without_markers() {
        let (mut app, _) = app_with(vec![file(b"UU", "a"), file(b"M ", "b")]);
        key(&mut app, "j");
        let effects = app.update(Message::Core(Event::ConflictsLoaded {
            path: "a".into(),
            result: Ok("resolved\n".into()),
        }));
        assert_eq!(renders(&effects), [diff_request("a", DiffSide::Unstaged)]);
        assert_eq!(app.merge, None);
    }

    #[test]
    fn resolves_a_whole_file_from_the_menu() {
        let mut app = merging_app();
        key(&mut app, "M");
        assert_eq!(
            menu_labels(&app),
            [
                (Some('c'), "Use current changes".into()),
                (Some('i'), "Use incoming changes".into()),
                (Some('b'), "Use both".into()),
                (Some('m'), "Open external merge tool".into())
            ]
        );
        assert_eq!(
            key(&mut app, "i"),
            [Effect::Core(Command::MergeFile {
                path: "a".into(),
                strategy: MergeStrategy::Theirs
            })]
        );
        // `a` resolved stays shown while `c` has conflicts.
        refresh_during(
            &mut app,
            vec![file(b"M ", "a"), file(b"UU", "c")],
            Some(Operation::Merge),
        );
        assert_eq!(
            app.selected_node()
                .map(|node| node.path().to_string())
                .as_deref(),
            Some("a")
        );
        assert_eq!(key(&mut app, "M"), []);
        assert_eq!(
            app.notice.as_deref(),
            Some("The selected file has no merge conflicts")
        );
    }

    #[test]
    fn discards_what_git_wont_abort_over_once_confirmed() {
        let mut app = App::new("repo".into(), Config::default(), Background::Dark);
        let files = || vec![file(b"UU", "a"), file(b"MM", "b"), file(b"M ", "c")];
        refresh_during(&mut app, files(), Some(Operation::Merge));
        key(&mut app, "m");
        assert_eq!(key(&mut app, "a"), []);
        assert_eq!(confirm_title(&app), Some("Abort the merge"));
        assert!(matches!(
            &app.popup,
            Some(Popup::Confirm { prompt, .. }) if prompt.ends_with("Are you sure?\n\n- b")
        ));
        assert_eq!(
            key(&mut app, "<enter>"),
            rebase_effect(RebaseOp::DiscardAndAbort {
                operation: Operation::Merge,
                files: vec![file(b"MM", "b")],
            })
        );
        refresh_during(&mut app, files(), Some(Operation::Rebase));
        key(&mut app, "m");
        assert_eq!(
            key(&mut app, "a"),
            rebase_effect(RebaseOp::Step(Operation::Rebase, OperationStep::Abort)),
            "a rebase's abort discards them itself"
        );
    }

    /// The files at `paths` found to have unstaged changes on the way to continuing a merge.
    fn unstaged_found(paths: &[&str]) -> Message {
        Message::Core(Event::UnstagedFound {
            operation: Operation::Merge,
            result: Ok(paths.iter().map(|&path| path.into()).collect()),
        })
    }

    #[test]
    fn names_the_files_to_stage_before_continuing() {
        let mut app = merging_app();
        refresh_during(&mut app, vec![file(b"MM", "a")], Some(Operation::Merge));
        app.update(unstaged_found(&["a", "b"]));
        assert!(matches!(
            &app.popup,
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
                assert_eq!(app.popup, None, "{files:?} {operation:?}");
            }
        }
    }

    #[test]
    fn offers_to_continue_once_the_conflicts_it_stopped_for_are_resolved() {
        let mut app = merging_app();
        refresh_during(&mut app, vec![file(b"M ", "a")], Some(Operation::Rebase));
        app.update(Message::Core(Event::ConflictsResolved(Operation::Rebase)));
        assert!(matches!(
            &app.popup,
            Some(Popup::Confirm { prompt, .. })
                if prompt == "All merge conflicts resolved. Continue the rebase?"
        ));
        assert_eq!(
            key(&mut app, "<enter>"),
            [Effect::Core(Command::FindUnstaged(Operation::Rebase))]
        );
        let found = |files: &[&str]| {
            Message::Core(Event::UnstagedFound {
                operation: Operation::Rebase,
                result: Ok(files.iter().map(|&file| file.into()).collect()),
            })
        };
        assert_eq!(
            app.update(found(&[])),
            rebase_effect(RebaseOp::Step(Operation::Rebase, OperationStep::Continue))
        );
        app.update(found(&["a"]));
        assert_eq!(
            key(&mut app, "<enter>"),
            rebase_effect(RebaseOp::StageAndContinue {
                operation: Operation::Rebase,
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
                app.update(Message::Core(Event::ConflictsResolved(Operation::Merge)));
                if modified {
                    key(&mut app, "<enter>");
                    app.update(unstaged_found(&["a"]));
                }
                assert_eq!(confirm_title(&app), Some("Continue"));
                refresh_during(&mut app, files.clone(), operation);
                assert_eq!(app.popup.is_some(), offers, "{files:?} {operation:?}");
            }
        }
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
            app.aborted_merge = Some("Merge branch 'topic'".into());
            key(&mut app, "m");
            key(&mut app, "c");
            assert_eq!(confirm_title(&app), Some("Continue"));
            refresh_during(&mut app, vec![file(after, "a")], operation);
            assert_eq!(app.popup.is_some(), warns, "{after:?} {operation:?}");
        }
    }

    const FILE1_DIFF: &str = "\
diff --git a/file1 b/file1
index 1111111..2222222 100644
--- a/file1
+++ b/file1
@@ -1,3 +1,3 @@
 one
-two
+TWO
 three
";

    /// The commits panel showing the files of `c1`, `file1` and `file2`, the first selected.
    fn commit_files_app() -> App {
        let mut app = commits_panel(3);
        key(&mut app, "j");
        key(&mut app, "<enter>");
        app.update(Message::CommitFilesLoaded {
            panel: Panel::Commits,
            hash: "c1".into(),
            reload: false,
            result: Ok(changes(
                "c2",
                vec![file(b"M ", "file1"), file(b"M ", "file2")],
            )),
        });
        key(&mut app, "j");
        app
    }

    fn patch_status(app: &App, path: &str) -> FileInPatch {
        app.patch
            .as_ref()
            .map_or(FileInPatch::None, |patch| patch.file_status(path))
    }

    /// Refreshes `app` to find `commits`, the last the root, the first of each of `amended` having
    /// been amended to the second.
    fn refresh_commits(app: &mut App, commits: &[&str], amended: &[(&str, &str)]) -> Vec<Effect> {
        let commits: Vec<GitCommit> = commits.iter().map(|hash| git_commit(hash, &[])).collect();
        let entry = |(from, to): &(&str, &str)| ReflogEntry {
            hash: (*to).into(),
            timestamp: 0,
            message: "commit (amend): subject".into(),
            amends: Some((*from).into()),
        };
        app.update(Message::Core(Event::Refreshed(Ok(Box::new(Snapshot {
            commits: commits.into(),
            commit_limit: None,
            reflog: amended.iter().map(entry).collect(),
            ..empty_snapshot(Vec::new())
        })))))
    }

    #[test]
    fn shows_the_files_of_a_commit_as_it_is_once_rewritten() {
        let mut app = commit_files_app();
        let amended = [("c1", "new1")];
        let effects = refresh_commits(&mut app, &["new0", "moved", "new1", "c2"], &amended);
        let reload = Effect::LoadCommitFiles {
            panel: Panel::Commits,
            hash: "new1".into(),
            reload: true,
        };
        assert!(effects.contains(&reload), "{effects:?}");
        let loaded = || Message::CommitFilesLoaded {
            panel: Panel::Commits,
            hash: "new1".into(),
            reload: true,
            result: Ok(changes("c2", vec![file(b"M ", "file2")])),
        };
        app.update(loaded());
        let shown = |app: &App| {
            app.commit_files
                .as_ref()
                .map(|shown| (shown.hash.clone(), shown.files.files().len()))
        };
        assert_eq!(shown(&app), Some(("new1".into(), 1)));
        assert_eq!(app.list(Panel::Commits).map(|list| list.selected), Some(0));

        refresh_commits(&mut app, &["unrelated"], &amended);
        assert_eq!(shown(&app), Some(("new1".into(), 1)), "dropped");
        key(&mut app, "<esc>");
        app.update(loaded());
        assert_eq!(shown(&app), None, "closed meanwhile");
    }

    #[test]
    fn takes_no_other_commit_for_the_one_whose_files_are_shown() {
        let refused = |app: &mut App, effects: &[Effect]| {
            let loads = |effect: &Effect| matches!(effect, Effect::LoadCommitFiles { .. });
            assert!(!effects.iter().any(loads), "{effects:?}");
            assert_eq!(key(app, "d"), []);
            assert_eq!(app.popup, None);
        };
        let mut app = commit_files_app();
        let alike = GitCommit {
            hash: "other".into(),
            ..git_commit("c1", &[])
        };
        let effects = app.update(Message::Core(Event::Refreshed(Ok(Box::new(Snapshot {
            commits: vec![alike].into(),
            commit_limit: None,
            ..empty_snapshot(Vec::new())
        })))));
        refused(&mut app, &effects);

        let mut app = commit_files_app();
        if let Some(shown) = &mut app.commit_files {
            shown.branch = Some("another".into());
        }
        let effects = refresh_commits(&mut app, &["new1"], &[("c1", "new1")]);
        refused(&mut app, &effects);

        let mut app = commit_files_app();
        let both = [("c1", "new1"), ("c1", "newer1")];
        let effects = refresh_commits(&mut app, &["new1", "newer1"], &both);
        refused(&mut app, &effects);
    }

    #[test]
    fn follows_a_commit_rewritten_again_before_its_files_are_read() {
        let mut app = commit_files_app();
        let amended = [("new1", "newer1"), ("c1", "new1")];
        let become_ = |app: &mut App, hash: &str| refresh_commits(app, &[hash], &amended);
        let reloads = |hash: &str| Effect::LoadCommitFiles {
            panel: Panel::Commits,
            hash: hash.into(),
            reload: true,
        };
        assert!(become_(&mut app, "new1").contains(&reloads("new1")));
        assert!(become_(&mut app, "newer1").contains(&reloads("newer1")));
        let mut read = |hash: &str, result| {
            app.update(Message::CommitFilesLoaded {
                panel: Panel::Commits,
                hash: hash.into(),
                reload: true,
                result,
            });
            app.commit_files.as_ref().map(|shown| shown.hash.clone())
        };
        let files = || Ok(changes("c2", vec![file(b"M ", "file1")]));
        assert_eq!(read("new1", files()), Some("c1".into()), "out of date");
        assert_eq!(read("newer1", Err("failed".into())), Some("c1".into()));
        assert!(become_(&mut app, "newer1").contains(&reloads("newer1")));
        app.update(Message::CommitFilesLoaded {
            panel: Panel::Commits,
            hash: "newer1".into(),
            reload: true,
            result: files(),
        });
        assert!(become_(&mut app, "c1").contains(&reloads("c1")), "undone");
    }

    #[test]
    fn keeps_the_patch_of_a_rewritten_commit_only_if_it_still_is_of_its_changes() {
        for (version, commit) in [("as it was", Some("new1")), ("changed", None)] {
            let mut app = commit_files_app();
            key(&mut app, "<space>");
            refresh_commits(&mut app, &["new1"], &[("c1", "new1")]);
            let mut rewritten = changes("c2", vec![file(b"M ", "file1")]);
            rewritten.versions.insert("file1".into(), version.into());
            app.update(Message::CommitFilesLoaded {
                panel: Panel::Commits,
                hash: "new1".into(),
                reload: true,
                result: Ok(rewritten),
            });
            let patch = app.patch.as_ref().map(|patch| patch.commit.as_str());
            assert_eq!(patch, commit, "{version}");
            assert_eq!(app.notice.is_some(), commit.is_none());
        }
    }

    #[test]
    fn puts_a_commits_files_in_the_patch_and_takes_them_out() {
        let mut app = commit_files_app();
        key(&mut app, "<space>");
        assert_eq!(patch_status(&app, "file1"), FileInPatch::Whole);
        assert_eq!(
            app.patch.as_ref().map(|patch| patch.commit.as_str()),
            Some("c1")
        );
        key(&mut app, "a");
        assert_eq!(
            patch_status(&app, "file2"),
            FileInPatch::Whole,
            "all of them"
        );
        key(&mut app, "a");
        assert_eq!(app.patch, None, "and out again once all are in");
    }

    #[test]
    fn puts_a_range_of_a_commits_files_in_the_patch() {
        let mut app = commit_files_app();
        key(&mut app, "v");
        key(&mut app, "j");
        key(&mut app, "<space>");
        assert_eq!(patch_status(&app, "file1"), FileInPatch::Whole);
        assert_eq!(patch_status(&app, "file2"), FileInPatch::Whole);
        key(&mut app, "<esc>");
        assert_eq!(
            app.view(Panel::Commits),
            View::CommitFiles,
            "ends the range"
        );
        key(&mut app, "<esc>");
        assert_eq!(app.view(Panel::Commits), View::Commits);
    }

    #[test]
    fn checks_a_file_out_of_its_commit_asking_before_it_overwrites_others() {
        let mut app = commit_files_app();
        let op = |path: &str| DiscardOp::Checkout {
            hash: "c1".into(),
            path: path.into(),
        };
        assert_eq!(key(&mut app, "c"), [discard(op("file1"))]);
        let losses = vec![DiscardLoss::Overwritten(vec!["file1".into()])];
        let effects = app.update(Message::Core(Event::Discarded {
            op: op("file1"),
            result: Ok(losses.clone()),
        }));
        let Some(Popup::Confirm { title, prompt, .. }) = &app.popup else {
            panic!("{:?}", app.popup);
        };
        assert_eq!(title, "Checkout file");
        assert_eq!(
            prompt,
            "Checking this out also discards the following. Are you sure?\n\n\
             - overwritten, with no copy in git: file1"
        );
        assert_eq!(effects, [Effect::GiveTimeToRead(1)]);
        app.update(Message::PopupRead(1));
        assert_eq!(
            key(&mut app, "<enter>"),
            [Effect::Core(Command::Discard {
                op: op("file1"),
                accepted: losses,
            })]
        );
        key(&mut app, "v");
        key(&mut app, "k");
        assert_eq!(key(&mut app, "c"), [], "one at a time");
        key(&mut app, "<esc>");
        assert_eq!(key(&mut app, "c"), [discard(op("."))], "all of the commit");
    }

    fn discard_from_c1(paths: &[&str]) -> RebaseOp {
        RebaseOp::DiscardFromCommit {
            hash: "c1".into(),
            stop: RebaseStop {
                base: Some("c2".into()),
                edit: TodoEdit::Change(vec![todo_change("c1", TodoCommand::Edit, "")]),
            },
            paths: paths.iter().map(|&path| path.into()).collect(),
        }
    }

    #[test]
    fn discards_a_commits_changes_to_the_selected_files() {
        let mut app = commit_files_app();
        key(&mut app, "<space>");
        key(&mut app, "d");
        let Some(Popup::Confirm { title, prompt, .. }) = &app.popup else {
            panic!("{:?}", app.popup);
        };
        assert_eq!(title, "Discard file changes");
        assert!(prompt.ends_with("\n\nNote: This will reset the active custom patch!"));
        let op = discard_from_c1(&["file1"]);
        assert_eq!(key(&mut app, "<enter>"), rebase_effect(op.clone()));
        app.update(Message::Core(Event::Rebased {
            op: op.clone(),
            result: Err(RebaseFailure::Failed("no".into())),
        }));
        assert!(app.patch.is_some(), "nothing was discarded");
        key(&mut app, "<esc>");
        app.update(Message::Core(Event::Rebased { op, result: Ok(()) }));
        assert_eq!(app.patch, None);

        key(&mut app, "k");
        key(&mut app, "v");
        key(&mut app, "j");
        key(&mut app, "d");
        assert!(
            matches!(&app.popup, Some(Popup::Confirm { prompt, .. }) if !prompt.contains("Note"))
        );
        assert_eq!(
            key(&mut app, "<enter>"),
            rebase_effect(discard_from_c1(&["file1", "file2"])),
            "the directory's, each once"
        );
    }

    #[test]
    fn discards_both_paths_of_a_renamed_file() {
        let mut app = commits_panel(3);
        key(&mut app, "j");
        key(&mut app, "<enter>");
        let renamed = File {
            previous_path: Some("from".into()),
            ..file(b"R ", "to")
        };
        app.update(Message::CommitFilesLoaded {
            panel: Panel::Commits,
            hash: "c1".into(),
            reload: false,
            result: Ok(changes("c2", vec![renamed])),
        });
        key(&mut app, "d");
        assert_eq!(
            key(&mut app, "<enter>"),
            rebase_effect(discard_from_c1(&["to", "from"]))
        );
    }

    #[test]
    fn asks_before_discarding_from_a_commit_loses_ignored_files() {
        let mut app = commit_files_app();
        key(&mut app, "d");
        key(&mut app, "<enter>");
        let losses = vec![DiscardLoss::Ignored(vec![".env".into()])];
        let effects = app.update(Message::Core(Event::Rebased {
            op: discard_from_c1(&["file1"]),
            result: Err(RebaseFailure::WouldLose(losses.clone())),
        }));
        assert_eq!(effects, [Effect::GiveTimeToRead(1)]);
        assert!(
            matches!(&app.popup, Some(Popup::Confirm { prompt, .. }) if prompt.ends_with("- ignored: .env"))
        );
        assert_eq!(key_at_once(&mut app, "<enter>"), [], "not read yet");
        app.update(Message::PopupRead(1));
        assert_eq!(
            key(&mut app, "<enter>"),
            [Effect::Core(Command::Rebase {
                op: discard_from_c1(&["file1"]),
                accepted: losses.clone(),
            })]
        );
        app.update(Message::Core(Event::Rebased {
            op: discard_from_c1(&["file1"]),
            result: Err(RebaseFailure::WouldLose(losses)),
        }));
        app.update(Message::PopupRead(2));
        app.commits.items.remove(0);
        assert_eq!(key(&mut app, "<enter>"), [], "the branch has moved since");
        assert!(app.notice.is_some());
    }

    #[test]
    fn discards_only_from_the_branchs_commits() {
        let refused = |app: &mut App| {
            assert_eq!(key(app, "d"), []);
            assert_eq!(app.popup, None);
            assert!(!hint_names(app).contains(&"Discard"));
            app.notice.clone().unwrap_or_default()
        };
        let mut app = commit_files_app();
        app.operation = Some(Operation::Merge);
        assert!(refused(&mut app).contains("merging or rebasing state"));
        let local = "Changes can only be discarded from local commits";
        let mut app = commit_files_app();
        app.commits.items.remove(1);
        assert_eq!(refused(&mut app), local, "no longer on the branch");
        let mut app = app_with_stash();
        key(&mut app, "5");
        key(&mut app, "<enter>");
        app.update(Message::CommitFilesLoaded {
            panel: Panel::Stash,
            hash: "On main: newest-hash".into(),
            reload: false,
            result: Ok(changes("c0", vec![file(b"M ", "file1")])),
        });
        assert_eq!(refused(&mut app), local);
    }

    #[test]
    fn edits_a_commits_files() {
        let mut app = commit_files_app();
        let edit = |paths: &[&str]| {
            [Effect::Edit {
                paths: paths.iter().map(ToString::to_string).collect(),
                line: None,
                diff: Some(OfDiff {
                    worktree: None,
                    version: Version::Commit("c1".into()),
                }),
            }]
        };
        assert_eq!(key(&mut app, "e"), edit(&["file1"]));
        key(&mut app, "k");
        assert_eq!(key(&mut app, "e"), []);
        assert_eq!(
            app.notice.as_deref(),
            Some("Cannot edit directories: you can only edit individual files")
        );
        key(&mut app, "v");
        key(&mut app, "j");
        key(&mut app, "j");
        assert_eq!(
            key(&mut app, "e"),
            edit(&["file1", "file2"]),
            "leaving out the directory selected with them"
        );
    }

    #[test]
    fn edits_files_in_the_files_panel() {
        let (mut app, _) = app_with(vec![
            file(b" M", "dir/a"),
            file(b" D", "dir/gone"),
            file(b"??", "z"),
        ]);
        let edit = |paths: &[&str]| {
            [Effect::Edit {
                paths: paths.iter().map(ToString::to_string).collect(),
                line: None,
                diff: None,
            }]
        };
        key(&mut app, "<");
        assert!(!hint_names(&app).contains(&"Edit"), "a directory");
        assert_eq!(key(&mut app, "e"), []);
        assert_eq!(
            app.notice.take().as_deref(),
            Some("Cannot edit directories: you can only edit individual files")
        );
        key(&mut app, "j");
        key(&mut app, "j");
        assert_eq!(
            hint_names(&app),
            ["Stage", "Commit", "Edit", "Stash", "Discard", "Reset"],
            "in lazygit's order"
        );
        assert_eq!(key(&mut app, "e"), edit(&["dir/a"]));
        key(&mut app, "v");
        key(&mut app, ">");
        assert_eq!(key(&mut app, "e"), edit(&["dir/a", "dir/gone", "z"]));
    }

    #[test]
    fn opens_a_file_or_directory() {
        let open = |path: &str, diff| {
            [Effect::OpenFile {
                path: path.into(),
                diff,
            }]
        };
        let (mut app, _) = app_with(vec![file(b" M", "dir/a"), file(b"??", "z")]);
        key(&mut app, "<");
        assert_eq!(key(&mut app, "o"), open(".", None), "the repository");
        key(&mut app, "j");
        assert_eq!(key(&mut app, "o"), open("dir", None));
        key(&mut app, "j");
        assert_eq!(key(&mut app, "o"), open("dir/a", None));
        key(&mut app, "v");
        key(&mut app, "j");
        assert_eq!(key(&mut app, "o"), []);
        assert!(
            app.notice
                .as_deref()
                .is_some_and(|notice| notice.contains("range selection"))
        );

        let mut app = commit_files_app();
        let diff = OfDiff {
            worktree: None,
            version: Version::Commit("c1".into()),
        };
        assert_eq!(key(&mut app, "o"), open("file1", Some(diff)));

        assert_eq!(key(&mut empty_app(), "o"), []);

        let mut app = merging_app();
        key(&mut app, "0");
        assert_eq!(key(&mut app, "o"), open("a", None));
    }

    #[test]
    fn edits_files_where_their_branch_is_checked_out() {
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
        key(&mut app, "<enter>");
        app.update(Message::Core(Event::BranchCommitsLoaded {
            of: CommitsOf::new("refs/heads/feature"),
            limit: Some(300),
            reload: false,
            result: Ok(vec![git_commit("f1", &[])].into()),
        }));
        key(&mut app, "<enter>");
        app.update(Message::CommitFilesLoaded {
            panel: Panel::Branches,
            hash: "f1".into(),
            reload: false,
            result: Ok(changes("f0", vec![file(b"M ", "a")])),
        });
        assert_eq!(
            key(&mut app, "e"),
            [Effect::Edit {
                paths: vec!["a".into()],
                line: None,
                diff: Some(OfDiff {
                    worktree: Some("/code/linked".into()),
                    version: Version::Commit("f1".into()),
                }),
            }]
        );
        app.worktrees.items[0].missing = true;
        assert_eq!(
            key(&mut app, "e"),
            [Effect::Edit {
                paths: vec!["a".into()],
                line: None,
                diff: Some(OfDiff {
                    worktree: None,
                    version: Version::Commit("f1".into()),
                }),
            }]
        );
    }

    #[test]
    fn edits_the_selected_line_of_a_diff() {
        let mut app = commit_files_app();
        into_commit_file(&mut app, FILE1_DIFF);
        let edit = |line| {
            [Effect::Edit {
                paths: vec!["file1".into()],
                line,
                diff: Some(OfDiff {
                    worktree: None,
                    version: Version::Commit("c1".into()),
                }),
            }]
        };
        key(&mut app, "a");
        key(&mut app, ">");
        assert_eq!(key(&mut app, "e"), edit(Some(3)), "three");
        key(&mut app, "<");
        assert_eq!(key(&mut app, "e"), edit(None), "the file's header");
        app.main.selection = None;
        assert_eq!(key(&mut app, "e"), []);
    }

    /// Goes into the selected commit file's diff, rendered as `diff`, and gives its request.
    fn into_commit_file(app: &mut App, diff: &str) -> DiffRequest {
        let effects = key(app, "<enter>");
        assert!(app.main_focused, "enter goes into the file's diff");
        let request = app
            .main
            .shown
            .as_ref()
            .map(|shown| shown.request.clone())
            .or_else(|| {
                effects.iter().find_map(|effect| match effect {
                    Effect::Render { request, .. } => Some(request.clone()),
                    _ => None,
                })
            })
            .unwrap_or_else(|| pending_request(app));
        rendered(app, &request, 0, text_rows(diff), true);
        app.establish_selection(PaneId::Main);
        request
    }

    #[test]
    fn toggles_the_selected_lines_of_a_commits_file_and_marks_them() {
        let mut app = commit_files_app();
        let request = into_commit_file(&mut app, FILE1_DIFF);
        let effects = key(&mut app, "<space>");
        assert_eq!(patch_status(&app, "file1"), FileInPatch::Part);
        let narrower = render_into(&effects, PaneId::Main);
        assert_eq!(
            narrower.columns + view::GUTTER_WIDTH,
            request.columns,
            "the diff makes room for the marks"
        );
        rendered(&mut app, &narrower, 0, text_rows(FILE1_DIFF), true);
        let marks = app.patch_marks(PaneId::Main, 0..9);
        assert_eq!(
            marks,
            Some(vec![
                false, false, false, false, false, false, true, true, false
            ]),
            "the hunk selected, -two and +TWO"
        );
    }

    #[test]
    fn opens_a_link_beside_the_patchs_marks() {
        let mut app = commit_files_app();
        into_commit_file(&mut app, FILE1_DIFF);
        let effects = key(&mut app, "<space>");
        let request = render_into(&effects, PaneId::Main);
        let mut linked = text_rows(FILE1_DIFF);
        linked[0].link(0..4, "https://example.com");
        rendered(&mut app, &request, 0, linked, true);
        app.main.offset = 0;
        let main = view::inner(app.areas().main);
        let open = [Effect::OpenLink("https://example.com".into())];
        for (column, links) in [(1, false), (2, true), (5, true), (6, false)] {
            let effects = mouse(&mut app, Mouse::Click, main.x + column, main.y);
            assert_eq!(effects == open, links, "column {column}");
        }
    }

    #[test]
    fn marks_each_row_of_a_wrapped_line_in_the_patch() -> Result<(), Box<dyn std::error::Error>> {
        let mut app = commit_files_app();
        let diff = added_prose(2, 10);
        into_commit_file(&mut app, &diff);
        // Out of hunk mode, to take only +000.
        key(&mut app, "a");
        let effects = key(&mut app, "<space>");
        let request = render_into(&effects, PaneId::Main);
        rendered(&mut app, &request, 0, wrapped_rows(&diff, 20), true);
        let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(120, 40))?;
        terminal.draw(|frame| view::draw(frame, &app))?;
        let main = view::inner(app.pane_area(PaneId::Main).ok_or("the main pane")?);
        let buffer = terminal.backend().buffer();
        let marked: Vec<u16> = (0..main.height)
            .filter(|y| buffer[(main.x, main.y + y)].symbol() == "✓")
            .collect();
        assert_eq!(
            marked,
            [3, 4, 5],
            "+000, above +001 on the row it was selected on"
        );
        Ok(())
    }

    #[test]
    fn carries_on_at_the_next_change_once_lines_are_toggled() {
        let mut app = commit_files_app();
        into_commit_file(&mut app, TWO_ADDITIONS_AND_A_CHANGE);
        assert_eq!(selected(&app, PaneId::Main), Some((6..8, HUNK)));
        let effects = key(&mut app, "<space>");
        let narrower = render_into(&effects, PaneId::Main);
        rendered(
            &mut app,
            &narrower,
            0,
            text_rows(TWO_ADDITIONS_AND_A_CHANGE),
            true,
        );
        assert_eq!(
            selected(&app, PaneId::Main),
            Some((14..16, HUNK)),
            "-nine and +NINE"
        );
        key(&mut app, "<space>");
        assert_eq!(
            app.patch_marks(PaneId::Main, 6..16),
            Some(vec![
                true, true, false, false, false, false, false, false, true, true
            ])
        );
        assert_eq!(
            selected(&app, PaneId::Main),
            Some((14..16, HUNK)),
            "the last change stays selected"
        );
    }

    /// The patch options lazygit offers for a patch it can't move out of its commit.
    fn patch_options_without_moves() -> Vec<(Option<char>, String)> {
        vec![
            (Some('c'), "Reset patch".into()),
            (Some('a'), "Apply patch".into()),
            (Some('r'), "Apply patch in reverse".into()),
            (Some('y'), "Copy patch to clipboard".into()),
        ]
    }

    #[test]
    fn builds_a_patch_of_a_reflog_commits_files_which_it_does_not_move() {
        let mut app = app_with_reflog_and_tags();
        // Of the branch too, which lazygit doesn't move a patch out of from the reflog either.
        app.reflog.items[1].hash = "c1".into();
        key(&mut app, "4");
        key(&mut app, "]");
        key(&mut app, "j");
        assert_eq!(
            key(&mut app, "<enter>"),
            [Effect::LoadCommitFiles {
                panel: Panel::Commits,
                hash: "c1".into(),
                reload: false,
            }]
        );
        app.update(Message::CommitFilesLoaded {
            panel: Panel::Commits,
            hash: "c1".into(),
            reload: false,
            result: Ok(CommitChanges {
                parent: None,
                ..changes("", vec![file(b"A ", "file1")])
            }),
        });
        assert_eq!(app.view(Panel::Commits), View::CommitFiles);
        key(&mut app, "j");
        key(&mut app, "<space>");
        assert_eq!(patch_status(&app, "file1"), FileInPatch::Whole);
        key(&mut app, "<c-p>");
        assert_eq!(menu_labels(&app), patch_options_without_moves());
        key(&mut app, "<esc>");
        key(&mut app, "<esc>");
        assert_eq!(app.view(Panel::Commits), View::Reflog);
    }

    #[test]
    fn builds_a_patch_of_a_stash_entry_from_its_files_or_its_diff() {
        let mut app = app_with_stash();
        key(&mut app, "5");
        let stash = "On main: newest-hash".to_owned();
        assert_eq!(
            key(&mut app, "<enter>"),
            [Effect::LoadCommitFiles {
                panel: Panel::Stash,
                hash: stash.clone(),
                reload: false,
            }]
        );
        let effects = app.update(Message::CommitFilesLoaded {
            panel: Panel::Stash,
            hash: stash.clone(),
            reload: false,
            result: Ok(changes("c0", vec![file(b"M ", "file1")])),
        });
        assert_eq!(app.view(Panel::Stash), View::CommitFiles);
        assert_eq!(
            commit_file_render(&effects),
            Some((
                "file1".into(),
                Source::CommitFile {
                    hash: stash.clone(),
                    parent: Some("c0".into())
                }
            ))
        );
        key(&mut app, "<space>");
        assert_eq!(
            app.patch.as_ref().map(|patch| patch.commit.as_str()),
            Some(stash.as_str())
        );
        key(&mut app, "<c-p>");
        assert_eq!(menu_labels(&app), patch_options_without_moves());
        key(&mut app, "<esc>");
        key(&mut app, "c");
        let effects = key(&mut app, "<esc>");
        assert_eq!(app.view(Panel::Stash), View::Stash);
        let request = render_into(&effects, PaneId::Main);
        assert_eq!(request.source, Source::Stash(0));
        assert_eq!(
            request.columns + view::GUTTER_WIDTH,
            view::inner(app.areas().main).width,
            "the diff makes room for the patch's marks"
        );
        rendered(&mut app, &request, 0, text_rows(FILE1_DIFF), true);
        let request = render_into(&key(&mut app, "0"), PaneId::Main);
        rendered(&mut app, &request, 0, text_rows(FILE1_DIFF), true);
        key(&mut app, "<space>");
        assert_eq!(
            app.patch.as_ref().map(|patch| patch.commit.as_str()),
            Some(stash.as_str()),
            "lines of the entry's diff"
        );
        assert_eq!(patch_status(&app, "file1"), FileInPatch::Part);
    }

    fn hint_names(app: &App) -> Vec<&str> {
        app.view_hints().iter().map(|(hint, _)| *hint).collect()
    }

    #[test]
    fn names_the_keys_of_a_commits_files_while_it_has_any() {
        let mut app = commit_files_app();
        assert_eq!(
            hint_names(&app),
            [
                "Checkout",
                "Discard",
                "Edit",
                "Toggle file included in patch",
                "Exit subview"
            ]
        );
        key(&mut app, "k");
        assert_eq!(
            hint_names(&app),
            [
                "Checkout",
                "Discard",
                "Toggle file included in patch",
                "Exit subview"
            ],
            "a directory can't be edited"
        );
        key(&mut app, "<esc>");
        key(&mut app, "<enter>");
        app.update(Message::CommitFilesLoaded {
            panel: Panel::Commits,
            hash: "c1".into(),
            reload: false,
            result: Ok(changes("c2", Vec::new())),
        });
        assert_eq!(hint_names(&app), ["Exit subview"]);
        assert_eq!(key(&mut app, "e"), []);
        assert_eq!(app.notice, None, "there is no directory to refuse to edit");
    }

    #[test]
    fn names_only_the_keys_that_need_no_selection_in_empty_panels() {
        let mut app = empty_app();
        for (panel, tabs) in [
            (
                "2",
                vec![
                    (View::Files, vec!["Commit", "Stash", "Reset"]),
                    (View::Worktrees, vec!["New worktree"]),
                    (View::Submodules, vec![]),
                ],
            ),
            (
                "3",
                vec![
                    (View::LocalBranches, vec![]),
                    (View::Remotes, vec!["New remote"]),
                    (View::Tags, vec!["New tag"]),
                    (View::PullRequests, vec![]),
                ],
            ),
            ("4", vec![(View::Commits, vec![]), (View::Reflog, vec![])]),
            ("5", vec![(View::Stash, vec![])]),
        ] {
            key(&mut app, panel);
            for (view, hints) in tabs {
                assert_eq!(app.view(app.focused), view);
                assert_eq!(hint_names(&app), hints, "{view:?}");
                key(&mut app, "]");
            }
        }
    }

    #[test]
    fn names_only_the_way_out_of_a_remote_without_branches() {
        let mut app = empty_app();
        key(&mut app, "3");
        key(&mut app, "]");
        app.remotes.items.push(Remote {
            name: "origin".into(),
            url: String::new(),
            branches: Vec::new(),
        });
        key(&mut app, "<enter>");
        assert_eq!(app.view(app.focused), View::RemoteBranches);
        assert_eq!(hint_names(&app), ["Exit subview"]);
    }

    #[test]
    fn leaves_out_the_keys_refused_for_the_selected_commits() {
        let mut app = commits_panel(3);
        key(&mut app, "j");
        key(&mut app, "v");
        key(&mut app, "k");
        assert_eq!(
            hint_names(&app),
            [
                "Squash",
                "Fixup",
                "Drop",
                "Edit",
                "Copy (cherry-pick)",
                "Dismiss range select"
            ],
            "one commit at a time is reworded or amended"
        );
        key(&mut app, "v");
        key(&mut app, ">");
        assert_eq!(
            hint_names(&app),
            [
                "Reword",
                "Drop",
                "Edit",
                "Amend",
                "Reset",
                "Copy (cherry-pick)"
            ],
            "nothing is below the oldest commit to squash it into"
        );
    }

    #[test]
    fn leaves_out_the_keys_refused_mid_rebase() {
        let mut app = rebasing_app();
        assert_eq!(hint_names(&app), ["Drop"], "of an update-ref");
        assert_eq!(key(&mut app, "C"), []);
        assert_eq!(
            app.notice.as_deref(),
            Some("Cannot cherry-pick this kind of todo item")
        );
        key(&mut app, "j");
        assert_eq!(
            hint_names(&app),
            [
                "Squash",
                "Fixup",
                "Drop",
                "Edit",
                "Reset",
                "Copy (cherry-pick)"
            ],
            "of a pick"
        );
        key(&mut app, "j");
        key(&mut app, "j");
        assert_eq!(
            hint_names(&app),
            ["Reword", "Amend", "Reset", "Copy (cherry-pick)"],
            "of the head commit"
        );
        key(&mut app, "j");
        assert_eq!(
            hint_names(&app),
            ["Reset", "Copy (cherry-pick)"],
            "below it"
        );
    }

    #[test]
    fn leaves_out_the_keys_refused_for_the_selected_branch() {
        let mut app = app_with_branches();
        assert_eq!(
            hint_names(&app),
            [
                "Checkout",
                "New branch",
                "Delete",
                "Rebase",
                "Reset",
                "Upstream"
            ]
        );
        key(&mut app, "j");
        assert_eq!(
            hint_names(&app),
            [
                "Checkout",
                "New branch",
                "Delete",
                "Rebase",
                "Merge",
                "Reset",
                "Upstream"
            ]
        );
        let detached = Branch {
            detached: true,
            ..branch("detached", false)
        };
        let unborn = Branch {
            hash: String::new(),
            ..branch("unborn", false)
        };
        for item in [detached, unborn] {
            let name = item.name.clone();
            let mut hints = vec!["Checkout", "New branch", "Merge"];
            if item.detached {
                hints.insert(2, "Rebase");
            }
            app.branches.items[1] = item;
            assert_eq!(hint_names(&app), hints);
            for label in ["d", "R", "f", "g"] {
                assert_eq!(key(&mut app, label), []);
                assert_eq!(
                    app.notice.take().as_deref(),
                    Some("Selected item is not a branch"),
                    "{label} on {name}"
                );
            }
        }
    }

    #[test]
    fn expects_no_commits_of_an_unborn_branch() {
        let mut app = app_with_branches();
        app.branches.items[0].hash.clear();
        key(&mut app, "j");
        assert_eq!(log_render(&key(&mut app, "k")), None);
        for upstream in [None, tracking(0, 3)] {
            app.branches.items[0].upstream = upstream;
            assert_eq!(key(&mut app, "P"), []);
            assert_eq!(app.popup, None);
            assert_eq!(
                app.notice.take().as_deref(),
                Some("There is nothing to push yet")
            );
        }
        key(&mut app, "n");
        type_text(&mut app, "next");
        assert_eq!(
            key(&mut app, "<enter>"),
            [Effect::Core(Command::Branch(BranchOp::Create {
                name: "next".into(),
                base: None,
            }))]
        );
    }

    #[test]
    fn names_the_copy_key_wherever_commits_are_listed() {
        let mut app = commits_panel(3);
        assert_eq!(
            hint_names(&app),
            [
                "Squash",
                "Fixup",
                "Reword",
                "Drop",
                "Edit",
                "Amend",
                "Reset",
                "Copy (cherry-pick)"
            ]
        );
        app.reflog.items = vec![ReflogEntry {
            hash: "r0".into(),
            timestamp: 0,
            message: String::new(),
            amends: None,
        }];
        key(&mut app, "]");
        assert_eq!(
            hint_names(&app),
            ["Checkout", "Reset", "Copy (cherry-pick)"]
        );
        app.branch_commits = Some(BranchCommits {
            limit: None,
            local_from: None,
            of: CommitsOf::new("refs/heads/topic"),
            commits: vec![git_commit("c0", &[])].into(),
            graph: Graph::default(),
            stack_branch_heads: HashSet::new(),
        });
        key(&mut app, "3");
        assert_eq!(
            hint_names(&app),
            ["Reset", "Copy (cherry-pick)", "Exit subview"]
        );
    }

    #[test]
    fn names_the_way_out_of_a_remotes_branches_last() {
        let mut app = app_with_branches();
        key(&mut app, "]");
        key(&mut app, "<enter>");
        assert_eq!(
            hint_names(&app),
            [
                "Checkout",
                "Rebase",
                "Merge",
                "Delete",
                "Set as upstream",
                "Exit subview"
            ]
        );
    }

    #[test]
    fn discards_another_commits_patch_once_confirmed() {
        let mut app = commit_files_app();
        app.patch = Some(CustomPatch::new("c0".into(), true));
        key(&mut app, "<space>");
        assert_eq!(confirm_title(&app), Some("Discard patch"));
        key(&mut app, "<enter>");
        assert_eq!(patch_status(&app, "file1"), FileInPatch::Whole);
        assert_eq!(
            app.patch.as_ref().map(|patch| patch.commit.as_str()),
            Some("c1")
        );
    }

    /// `app` with the diff of the commit or file selected focused, its first hunk selected.
    fn commit_diff_focused(mut app: App) -> App {
        let request = pending_request(&app);
        rendered(&mut app, &request, 0, text_rows(FILE1_DIFF), true);
        let effects = key(&mut app, "0");
        if effects
            .iter()
            .any(|effect| matches!(effect, Effect::Render { .. }))
        {
            let request = render_into(&effects, PaneId::Main);
            rendered(&mut app, &request, 0, text_rows(FILE1_DIFF), true);
        }
        app
    }

    #[test]
    fn discards_the_selected_lines_from_a_commit_once_confirmed() {
        let commit = || {
            let mut app = commits_panel(3);
            key(&mut app, "j");
            app
        };
        for app in [commit(), commit_files_app()] {
            let mut app = commit_diff_focused(app);
            assert_eq!(
                app.describe(Action::DiscardLines),
                Some("Remove lines from commit")
            );
            app.patch = Some(CustomPatch::new("c0".into(), true));
            assert_eq!(key(&mut app, "d"), []);
            let Some(Popup::Confirm { title, prompt, .. }) = &app.popup else {
                panic!("{:?}", app.popup);
            };
            assert_eq!(title, "Discard lines from commit");
            assert_eq!(
                prompt,
                "Are you sure you want to discard the selected lines from this commit?\n\n\
                 Note: This will reset the active custom patch!"
            );
            let mut lines = CustomPatch::new("c1".into(), true);
            let line = |deleted| ChangeLine { line: 2, deleted };
            lines.set_lines("file1", &[line(true), line(false)], true);
            let op = RebaseOp::Patch {
                patch: lines,
                op: PatchOp::Remove(stop_at(Some("c2"), &["c1"])),
            };
            assert_eq!(key(&mut app, "<enter>"), [rebasing(op.clone())]);
            app.update(Message::Core(Event::Rebased { op, result: Ok(()) }));
            assert_eq!(app.patch, None);
            assert!(app.carry_on.is_some(), "at the change in their place");
            key(&mut app, "<esc>");
            assert!(app.carry_on.is_none(), "nothing is to be staged there");
        }
    }

    #[test]
    fn discards_no_lines_from_what_isnt_a_commit_to_rewrite() {
        let refused = |app: &mut App| {
            assert_eq!(key(app, "d"), []);
            assert_eq!(app.popup, None);
            app.notice.clone().unwrap_or_default()
        };
        let mut stash = app_with_stash();
        key(&mut stash, "5");
        let mut stash = commit_diff_focused(stash);
        let only_local = "Changes can only be discarded from local commits";
        assert_eq!(refused(&mut stash), only_local);

        let mut rebasing = commit_diff_focused(commits_panel(3));
        rebasing.operation = Some(Operation::Rebase);
        assert!(refused(&mut rebasing).starts_with("You cannot build a patch"));

        let mut range = commits_panel(3);
        key(&mut range, "v");
        key(&mut range, "j");
        let mut range = commit_diff_focused(range);
        assert_eq!(
            refused(&mut range),
            "Changes cannot be discarded from a multiselection of commits"
        );

        let mut without_context = commit_diff_focused(commits_panel(3));
        without_context.config.git.diff_context_size = 0;
        assert!(
            refused(&mut without_context)
                .starts_with("Removing lines from a commit is not possible")
        );
    }

    /// The commits panel with `c1`'s `file1` in the patch.
    fn patched_app() -> App {
        let mut app = commits_panel(4);
        let mut patch = CustomPatch::new("c1".into(), true);
        patch.set_file("file1", true);
        app.patch = Some(patch);
        app
    }

    fn patch_effect(app: &App, op: PatchOp) -> Vec<Effect> {
        vec![rebasing(RebaseOp::Patch {
            patch: app
                .patch
                .clone()
                .unwrap_or_else(|| CustomPatch::new(String::new(), true)),
            op,
        })]
    }

    fn stop_at(base: Option<&str>, hashes: &[&str]) -> RebaseStop {
        RebaseStop {
            base: base.map(str::to_owned),
            edit: TodoEdit::Change(
                hashes
                    .iter()
                    .map(|hash| todo_change(hash, TodoCommand::Edit, ""))
                    .collect(),
            ),
        }
    }

    #[test]
    fn offers_what_to_do_with_the_patch() {
        let mut app = commits_panel(3);
        assert_eq!(key(&mut app, "<c-p>"), []);
        assert!(
            app.notice
                .as_deref()
                .is_some_and(|notice| notice.starts_with("No patch"))
        );
        let mut app = patched_app();
        key(&mut app, "<c-p>");
        assert_eq!(
            menu_labels(&app),
            [
                (Some('c'), "Reset patch".into()),
                (Some('m'), "Move patch to selected commit (c0)".into()),
                (Some('a'), "Apply patch".into()),
                (Some('r'), "Apply patch in reverse".into()),
                (Some('d'), "Remove patch from original commit (c1)".into()),
                (Some('i'), "Move patch out into index".into()),
                (
                    Some('n'),
                    "Move patch into new commit after the original commit".into()
                ),
                (
                    Some('N'),
                    "Move patch into new commit before the original commit".into()
                ),
                (Some('y'), "Copy patch to clipboard".into()),
            ]
        );
        let patch = app.patch.clone().expect("c1's file1 is in it");
        assert_eq!(
            key(&mut app, "y"),
            [Effect::Core(Command::BuildPatch(patch))]
        );
        let effects = app.update(Message::Copied {
            what: "Patch",
            result: Ok(()),
        });
        assert_eq!(
            app.statuses.shown().map(|status| status.message.as_str()),
            Some("Patch copied to clipboard")
        );
        assert!(matches!(effects[..], [Effect::ExpireStatus { .. }]));
        key(&mut app, "<c-p>");
        key(&mut app, "c");
        assert_eq!(app.patch, None);
    }

    #[test]
    fn removes_the_patch_from_its_commit_and_moves_it_to_another() {
        let mut app = patched_app();
        key(&mut app, "<c-p>");
        let expected = patch_effect(&app, PatchOp::Remove(stop_at(Some("c2"), &["c1"])));
        assert_eq!(key(&mut app, "d"), expected);
        assert_eq!(shown_status(&app).as_deref(), Some("Rebasing"));

        key(&mut app, "<c-p>");
        let expected = patch_effect(
            &app,
            PatchOp::MoveUp {
                stop: stop_at(Some("c2"), &["c1", "c0"]),
                target: "c0".into(),
            },
        );
        assert_eq!(key(&mut app, "m"), expected, "up to c0, stopping at both");

        key(&mut app, "j");
        key(&mut app, "j");
        key(&mut app, "<c-p>");
        let expected = patch_effect(&app, PatchOp::MoveDown(stop_at(Some("c3"), &["c2"])));
        assert_eq!(key(&mut app, "m"), expected, "down to c2, stopping there");
    }

    #[test]
    fn moves_the_patch_into_the_index_stashing_changes_first() {
        let mut app = patched_app();
        key(&mut app, "<c-p>");
        key(&mut app, "i");
        assert_eq!(confirm_title(&app), Some("Must stash"));
        let expected = patch_effect(
            &app,
            PatchOp::IntoIndex {
                stop: stop_at(Some("c2"), &["c1"]),
                stash: Some(
                    "Auto-stashing changes for moving custom patch to index from c1".into(),
                ),
            },
        );
        assert_eq!(key(&mut app, "<enter>"), expected);
    }

    #[test]
    fn moves_the_patch_into_a_new_commit_after_or_before_its_own() {
        let mut app = patched_app();
        key(&mut app, "<c-p>");
        key(&mut app, "n");
        assert_eq!(
            commit_popup(&app).map(CommitMessage::titles),
            Some(("Commit summary", "Commit description"))
        );
        type_text(&mut app, "split");
        let expected = patch_effect(
            &app,
            PatchOp::NewCommit {
                stop: stop_at(Some("c2"), &["c1"]),
                summary: "split".into(),
                description: String::new(),
            },
        );
        assert_eq!(key(&mut app, "<enter>"), expected);
        key(&mut app, "<c-p>");
        key(&mut app, "N");
        type_text(&mut app, "first");
        let expected = patch_effect(
            &app,
            PatchOp::NewCommitBefore {
                stop: stop_at(Some("c3"), &["c2"]),
                summary: "first".into(),
                description: String::new(),
            },
        );
        assert_eq!(key(&mut app, "<enter>"), expected, "stopping at its parent");
    }

    #[test]
    fn applies_the_patch_staging_the_files_it_touches_first() {
        let mut app = patched_app();
        app.update(Message::Core(Event::Refreshed(Ok(Box::new(Snapshot {
            commits: app.commits.items.clone().into(),
            ..empty_snapshot(vec![file(b" M", "file1")])
        })))));
        key(&mut app, "<c-p>");
        key(&mut app, "r");
        assert_eq!(confirm_title(&app), Some("Must stage files"));
        let expected = patch_effect(
            &app,
            PatchOp::Apply {
                reverse: true,
                stage: vec!["file1".into()],
            },
        );
        assert_eq!(key(&mut app, "<enter>"), expected);
        assert!(app.patch.is_some(), "an applied patch is kept");
    }

    #[test]
    fn is_done_with_a_moved_patch_that_stopped_for_conflicts() {
        let mut app = patched_app();
        let op = RebaseOp::Patch {
            patch: CustomPatch::new("c1".into(), true),
            op: PatchOp::Remove(stop_at(Some("c2"), &["c1"])),
        };
        app.update(Message::Core(Event::Rebased {
            op,
            result: Err(RebaseFailure::Conflicts {
                operation: Some(Operation::Rebase),
                left: Vec::new(),
            }),
        }));
        assert_eq!(app.patch, None);
    }

    /// Filters or searches what has focus for `text`.
    fn search_for(app: &mut App, text: &str) -> Vec<Effect> {
        let mut effects = key(app, "/");
        type_text(app, text);
        effects.extend(key(app, "<enter>"));
        effects
    }

    fn file_rows(app: &App) -> Vec<String> {
        let tree = app.tree(app.view(app.focused)).map(|(tree, _)| tree.rows());
        tree.into_iter()
            .flatten()
            .map(|row| row.node.path().to_string())
            .collect()
    }

    /// lazygit's `FilterFiles`, `FilterFilesStageAll` and `FilterFilesStageDirectory`.
    #[test]
    fn acts_only_on_the_files_a_filter_shows() {
        let files = [
            file(b" M", "dir/apple"),
            file(b" M", "dir/banana"),
            file(b" M", "dir/pineapple"),
            file(b" M", "orange"),
        ];
        let (mut app, _) = app_with(files.to_vec());
        key(&mut app, ">");
        key(&mut app, "/");
        assert_eq!(app.files_list.selected, 0);
        type_text(&mut app, "apple");
        assert_eq!(
            file_rows(&app),
            ["dir", "dir/apple", "dir/pineapple"],
            "as it is typed"
        );
        key(&mut app, "<enter>");
        let shown = Effect::Core(Command::ToggleStaged(vec![
            files[0].clone(),
            files[2].clone(),
        ]));
        assert_eq!(key(&mut app, "a"), [shown]);
        let shown = Effect::Core(Command::ToggleStaged(vec![
            files[0].clone(),
            files[2].clone(),
        ]));
        assert_eq!(key(&mut app, "<space>"), [shown], "in the directory");
        key(&mut app, "d");
        let effects = key(&mut app, "x");
        assert!(
            matches!(
                &effects[..],
                [Effect::Core(Command::Discard { op: DiscardOp::Files { files: discarded, .. }, .. })]
                    if *discarded == [files[0].clone(), files[2].clone()]
            ),
            "{effects:?}"
        );

        let (column, row) = files_row(&app, 2);
        let effects = mouse(&mut app, Mouse::Click, column, row);
        assert_eq!(
            renders(&effects),
            [diff_request("dir/pineapple", DiffSide::Unstaged)]
        );
        key(&mut app, "<esc>");
        assert_eq!(file_rows(&app).len(), 6, "all of them, and the root");
        assert_eq!(
            app.selected_node().map(|node| node.path().to_string()),
            Some("dir/pineapple".into()),
            "still selected"
        );
    }

    /// lazygit's `ClearFilter` expands to the selected path.
    #[test]
    fn keeps_the_file_selected_that_a_filter_showed_in_a_collapsed_directory() {
        let files = ["a/b/x", "a/c", "z"].map(|path| file(b" M", path)).to_vec();
        let (mut app, _) = app_with(files.clone());
        let mut commit = app_with_commits(3, None);
        key(&mut commit, "4");
        commit.update(Message::CommitFilesLoaded {
            panel: Panel::Commits,
            hash: "c0".into(),
            reload: false,
            result: Ok(changes("c1", files)),
        });
        for app in [&mut app, &mut commit] {
            let selected = |app: &App| {
                let (tree, list) = app.tree(app.view(app.focused))?;
                let rows = tree.rows();
                Some(rows.get(list.selected)?.node.path().to_string())
            };
            key(app, "j");
            assert_eq!(selected(app).as_deref(), Some("a"));
            key(app, "<enter>");
            search_for(app, "x");
            key(app, ">");
            assert_eq!(selected(app).as_deref(), Some("a/b/x"));
            key(app, "<esc>");
            assert_eq!(selected(app).as_deref(), Some("a/b/x"));
        }
    }

    #[test]
    fn limits_a_directorys_diff_to_the_files_a_filter_shows() {
        let (mut app, _) = app_with(vec![
            file(b" M", "dir/apple"),
            file(b" M", "dir/banana"),
            file(b" M", "dir/pineapple"),
        ]);
        key(&mut app, "/");
        let mut paths = Arc::default();
        for letter in "apple".chars() {
            for effect in key(&mut app, &letter.to_string()) {
                if let Effect::Render { request, .. } = effect {
                    paths = request.paths;
                }
            }
        }
        assert_eq!(*paths, ["dir/apple", "dir/pineapple"]);
    }

    /// Whatever is selected is found by its place among the items shown, not among them all.
    #[test]
    fn acts_on_the_item_selected_in_a_filtered_list() {
        let mut app = app_with_stash();
        key(&mut app, "5");
        search_for(&mut app, "older");
        assert_eq!(key(&mut app, "d"), []);
        assert_eq!(
            key(&mut app, "<enter>"),
            [stash_effect(StashOp::Drop(OLDER_STASH.into()))],
            "its index in the stash"
        );
        assert!(
            app.pane(PaneId::Main)
                .pending_request()
                .is_some_and(|request| { request.source == Source::Stash(1) })
        );

        let mut app = app_with_reflog_and_tags();
        key(&mut app, "4");
        key(&mut app, "]");
        search_for(&mut app, "topic");
        key(&mut app, "C");
        assert_eq!(app.copied.hashes, ["r1"]);

        let mut app = app_with_branches();
        search_for(&mut app, "FEATURE");
        assert_eq!(
            app.list_len(Panel::Branches),
            0,
            "capitals match only capitals"
        );
        assert_eq!(key(&mut app, "<space>"), []);
        search_for(&mut app, "feature");
        let effects = key(&mut app, "<space>");
        assert!(
            effects.contains(&Effect::Core(Command::Branch(BranchOp::Checkout(
                "feature".into()
            )))),
            "{effects:?}"
        );
    }

    /// lazygit's `FilterUpdatesWhenModelChanges` and `FilterPreservesSelectionOnModelChange`.
    #[test]
    fn filters_what_a_refresh_finds() {
        let mut app = app_with_branches();
        let names = |app: &App| -> Vec<String> {
            let shown = app.branches.shown_from(0);
            shown.map(|branch| branch.name.clone()).collect()
        };
        let refresh = |app: &mut App, branches: &[&str]| {
            app.update(Message::Core(Event::Refreshed(Ok(Box::new(Snapshot {
                branches: branches.iter().map(|name| branch(name, false)).collect(),
                ..empty_snapshot(Vec::new())
            })))));
        };
        refresh(&mut app, &["main", "to-a", "to-b"]);
        search_for(&mut app, "to-");
        key(&mut app, "j");
        refresh(&mut app, &["main", "to-a", "to-b", "other", "to-c"]);
        assert_eq!(names(&app), ["to-a", "to-b", "to-c"]);
        let selected = |app: &App| app.branches.selected().map(|branch| branch.name.clone());
        assert_eq!(selected(&app), Some("to-b".into()));
        refresh(&mut app, &["main", "to-a"]);
        assert_eq!(selected(&app), Some("to-a".into()));
        refresh(&mut app, &["main"]);
        assert_eq!(selected(&app), None);
        key(&mut app, "<esc>");
        assert_eq!(names(&app), ["main"]);
    }

    /// lazygit's `NestedFilter` and `FilterRemoteBranches`.
    #[test]
    fn keeps_a_lists_filter_under_a_subview() {
        let mut app = app_with_branches();
        key(&mut app, "]");
        search_for(&mut app, "orig");
        key(&mut app, "<enter>");
        assert_eq!(app.view(Panel::Branches), View::RemoteBranches);
        search_for(&mut app, "nothing");
        assert_eq!(app.list_len(Panel::Branches), 0);
        key(&mut app, "<esc>");
        assert_eq!(
            app.list_len(Panel::Branches),
            1,
            "escape ends the filter first"
        );
        key(&mut app, "<esc>");
        assert_eq!(app.view(Panel::Branches), View::Remotes);
        assert!(app.filter(Searched::View(View::Remotes)).is_some());
        key(&mut app, "2");
        key(&mut app, "3");
        assert!(app.filter(Searched::View(View::Remotes)).is_some());
        key(&mut app, "<esc>");
        assert!(app.filter(Searched::View(View::Remotes)).is_none());
    }

    /// lazygit's `FilterCommitFiles` and `FilterCommitFilesToggleDirectory`.
    #[test]
    fn acts_only_on_the_files_of_a_commit_a_filter_shows() {
        let mut app = commits_panel(3);
        key(&mut app, "<enter>");
        app.update(Message::CommitFilesLoaded {
            panel: Panel::Commits,
            hash: "c0".into(),
            reload: false,
            result: Ok(changes(
                "c1",
                ["dir/apple", "dir/banana", "orange"]
                    .map(|path| file(b"M ", path))
                    .to_vec(),
            )),
        });
        search_for(&mut app, "apple");
        assert_eq!(file_rows(&app), ["dir", "dir/apple"]);
        assert_eq!(key(&mut app, "c"), []);
        assert_eq!(
            app.notice.as_deref(),
            Some("A directory can't be checked out while its files are filtered")
        );
        for toggle in ["<space>", "a"] {
            key(&mut app, toggle);
            assert_eq!(patch_status(&app, "dir/apple"), FileInPatch::Whole);
            assert_eq!(patch_status(&app, "dir/banana"), FileInPatch::None);
            key(&mut app, toggle);
            assert!(app.patch.is_none());
        }
        key(&mut app, "<esc>");
        assert!(app.commit_files.is_some(), "only the filter ends");
        assert_eq!(file_rows(&app).len(), 5);
    }

    /// lazygit's `FilterSearchHistory`.
    #[test]
    fn goes_through_what_was_searched_for_before() {
        let mut app = app_with_branches();
        search_for(&mut app, "main");
        search_for(&mut app, "feature");
        key(&mut app, "/");
        let text = |app: &App| {
            let prompt = app.prompt.as_ref();
            prompt.map_or(String::new(), |prompt| prompt.input.text().to_owned())
        };
        for (label, expected) in [
            ("<up>", "feature"),
            ("<up>", "main"),
            ("<up>", "main"),
            ("<down>", "feature"),
            ("<down>", ""),
            ("<down>", ""),
            ("<up>", "feature"),
        ] {
            key(&mut app, label);
            assert_eq!(text(&app), expected, "{label}");
        }
        assert_eq!(app.list_len(Panel::Branches), 1, "filtered by it");
        key(&mut app, "<esc>");
        assert_eq!(app.list_len(Panel::Branches), 2);
        key(&mut app, "2");
        key(&mut app, "/");
        key(&mut app, "<up>");
        assert_eq!(text(&app), "", "each list has its own");
    }

    /// lazygit's `PasteIntoSearchPrompt`.
    #[test]
    fn pastes_into_the_search_prompt() {
        let mut app = app_with_branches();
        key(&mut app, "/");
        app.update(Message::Paste("\nfeat\nure\n".into()));
        assert_eq!(app.list_len(Panel::Branches), 1, "filtered by both words");
        let pasted = app.prompt.as_ref().map(|prompt| prompt.input.text());
        assert_eq!(pasted, Some("feat ure"));
    }

    #[test]
    fn has_popups_wait_for_the_search_prompt() {
        let mut app = app_with_branches();
        key(&mut app, "/");
        app.alert("late".into());
        app.update(Message::Refresh);
        assert!(app.popup.is_none());
        type_text(&mut app, "q");
        key(&mut app, "<esc>");
        assert!(matches!(app.popup, Some(Popup::Alert { .. })));
        assert!(!app.quit);
    }

    #[test]
    fn searches_commits() {
        let mut app = app_with_commits(400, None);
        key(&mut app, "4");
        key(&mut app, "j");
        search_for(&mut app, "c1");
        let selected = |app: &App| app.commits.list.selected;
        assert_eq!(selected(&app), 1, "the first from the selected one on");
        assert_eq!(app.list_len(Panel::Commits), 400, "all still listed");
        let shown = key(&mut app, "n");
        assert_eq!(commit_render(&shown), Some("c10".into()));
        key(&mut app, "N");
        key(&mut app, "N");
        assert_eq!(selected(&app), 199, "round to the last");
        key(&mut app, "<esc>");
        assert!(app.search(Searched::View(View::Commits)).is_none());
        assert_eq!(selected(&app), 199);

        key(&mut app, "v");
        key(&mut app, "j");
        search_for(&mut app, "SUBJECT");
        assert_eq!(selected(&app), 200, "nothing has it in capitals");
        search_for(&mut app, "subject c5");
        assert_eq!(app.commits.list.selected_range(), 5..=5);
    }

    #[test]
    fn goes_to_a_match_among_the_commits_read_since() {
        let load = |app: &mut App| {
            let commits = (0..6000).map(|index| git_commit(&format!("c{index}"), &[]));
            let mut snapshot = empty_snapshot(Vec::new());
            snapshot.commits = commits.collect::<Vec<_>>().into();
            snapshot.commit_limit = None;
            app.update(Message::Core(Event::Refreshed(Ok(Box::new(snapshot)))))
        };
        let started = |text: &str| {
            let mut app = app_with_commits(300, Some(300));
            key(&mut app, "4");
            app.commits.list.selected = 150;
            let effects = search_for(&mut app, text);
            assert_eq!(
                effects.first(),
                Some(&Effect::Core(Command::LoadAllCommits))
            );
            app
        };
        let mut app = started("c10");
        assert_eq!(app.commits.list.selected, 150, "it may not be the next");
        load(&mut app);
        assert_eq!(app.commits.list.selected, 1000);
        load(&mut app);
        assert_eq!(app.commits.list.selected, 1000, "only once");

        let mut app = started("c5000");
        load(&mut app);
        assert_eq!(app.commits.list.selected, 5000);
        assert_eq!(pending_request(&app).source, Source::Commit("c5000".into()));

        let app = started("c200");
        assert_eq!(app.commits.list.selected, 200, "found already");

        for (done, selected) in [("j", 151), ("<esc>", 150), ("v", 150), ("d", 150)] {
            let mut app = started("c5000");
            key(&mut app, done);
            load(&mut app);
            assert_eq!(app.commits.list.selected, selected, "after {done}");
        }
    }

    #[test]
    fn draws_a_match_far_off_screen() {
        let mut app = diff_app(|config| config.gui.wrap_lines_in_diff_view = false);
        let request = refresh(&mut app);
        let line = format!("needle{}", " needle".repeat(30_000));
        rendered(&mut app, &request, 0, text_rows(&line), true);
        key(&mut app, "0");
        search_for(&mut app, "needle");
        let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(120, 40))
            .expect("a terminal");

        terminal
            .draw(|frame| view::draw(frame, &app))
            .expect("drawn");
    }

    /// lazygit's `SearchALongDiff` and `RerenderTheSearchedMainView`.
    #[test]
    fn searches_the_whole_of_a_focused_diff() {
        let (mut app, effects) = app_with(vec![file(b" M", "file1")]);
        let request = render_request(&effects);
        let diff: Vec<Row> = (0..300)
            .map(|row| text_row(&format!("line {row}"), Vec::new()))
            .collect();
        key(&mut app, "0");
        rendered(&mut app, &request, 0, diff[..100].to_vec(), false);
        assert_eq!(
            search_for(&mut app, "line 25"),
            [app.main.read_all(), app.main.read_all()]
        );
        rendered(&mut app, &request, 100, diff[100..].to_vec(), true);
        let current = |app: &App| {
            let (search, cursor) = app.search(Searched::Pane(PaneId::Main))?;
            Some((search.place(search.current(cursor))?.0, search.len()))
        };
        assert_eq!(current(&app), Some((25, 11)));
        assert!(app.main.visible_rows(app.page(PaneId::Main)).contains(&25));
        key(&mut app, "n");
        assert_eq!(current(&app), Some((250, 11)));
        assert!(app.main.visible_rows(app.page(PaneId::Main)).contains(&250));

        let offset = app.main.offset;
        let request = refresh(&mut app);
        rendered(&mut app, &request, 0, diff[..260].to_vec(), true);
        assert_eq!(current(&app).map(|(_, count)| count), Some(11));
        assert_eq!(app.main.offset, offset, "searched where it is");

        key(&mut app, "<esc>");
        assert!(app.main_focused, "the search ends first");
        assert_eq!(current(&app), None);

        search_for(&mut app, "line");
        key(&mut app, "<esc>");
        search_for(&mut app, "line");
        assert!(current(&app).is_some());
        app.main.clear();
        assert_eq!(current(&app), None, "nothing is shown to match");
        key(&mut app, "1");
        assert!(app.main.search.is_none(), "it ends with the focus");
    }

    #[test]
    fn shows_the_line_of_a_match_in_a_row_taller_than_the_pane() {
        let text = format!("{}needle{}", "word ".repeat(900), " word".repeat(900));
        let mut app = focused_on(wrapped_rows(&text, 20), true);
        search_for(&mut app, "needle");
        let page = app.page(PaneId::Main);
        let shown = (0..page).filter_map(|y| {
            let (row, line) = app.main.line_at(y)?;
            row.text.get(row.lines.get(line)?.clone())
        });
        assert!(shown.collect::<String>().contains("needle"));
    }

    #[test]
    fn goes_to_a_match_once_a_diff_being_loaded_arrives() {
        for slow in [true, false] {
            let (mut app, effects) = app_with(vec![file(b" M", "a"), file(b" M", "b")]);
            let request = render_request(&effects);
            rendered(&mut app, &request, 0, text_rows("one\ntwo\nneedle"), true);
            let request = render_request(&key(&mut app, ">"));
            if slow {
                app.update(Message::RenderSlow {
                    pane: PaneId::Main,
                    request: request.clone(),
                });
            }
            key(&mut app, "0");
            search_for(&mut app, "needle");
            let rows: Vec<Row> = (0..200)
                .map(|row| text_row(if row == 150 { "needle" } else { "line" }, Vec::new()))
                .collect();
            rendered(&mut app, &request, 0, rows[..100].to_vec(), false);
            rendered(&mut app, &request, 100, rows[100..].to_vec(), true);
            let visible = app.main.visible_rows(app.page(PaneId::Main));
            assert!(visible.contains(&150), "{visible:?}");
        }
    }

    #[test]
    fn scrolls_sideways_to_a_match() {
        let mut app = diff_app(|config| config.gui.wrap_lines_in_diff_view = false);
        let request = refresh(&mut app);
        let long = format!("{}needle{}", " ".repeat(200), " ".repeat(200));
        rendered(
            &mut app,
            &request,
            0,
            text_rows(&format!("{long}\nneedle")),
            true,
        );
        key(&mut app, "0");
        let columns = app
            .diff_area(PaneId::Main)
            .map_or(0, |area| usize::from(area.width));
        search_for(&mut app, "needle");
        assert_eq!(app.main.left, 200 - columns / 3);
        key(&mut app, "n");
        assert_eq!(app.main.left, 0);
    }

    /// lazygit's `FilterMenu` and `FilterMenuCancelFilterWithEscape`.
    #[test]
    fn filters_a_menu() {
        let mut app = commits_panel(3);
        key(&mut app, "g");
        search_for(&mut app, "hard");
        let menu = |app: &App| match &app.popup {
            Some(Popup::Menu(menu)) => menu
                .items
                .shown_from(0)
                .map(|item| item.label.clone())
                .collect(),
            _ => Vec::new(),
        };
        assert_eq!(menu(&app), ["Hard reset"]);
        key(&mut app, "<esc>");
        assert_eq!(menu(&app).len(), 3);
        search_for(&mut app, "hard");
        let effects = key(&mut app, "<enter>");
        assert!(
            matches!(
                &effects[..],
                [Effect::Core(Command::Discard {
                    op: DiscardOp::Reset(Reset::To {
                        mode: ResetMode::Hard,
                        ..
                    }),
                    ..
                })]
            ),
            "{effects:?}"
        );
        assert!(app.popup.is_none());
    }

    #[test]
    fn searches_neither_the_status_nor_the_command_log() {
        let (mut app, _) = app_with(vec![file(b" M", "a")]);
        key(&mut app, "1");
        key(&mut app, "/");
        assert!(app.prompt.is_none());
    }

    /// The section, key and label of each item the keybindings menu shows.
    fn keybindings(app: &App) -> Vec<(&'static str, String, String)> {
        let Some(Popup::Menu(menu)) = &app.popup else {
            return Vec::new();
        };
        assert_eq!(menu.title, "Keybindings");
        menu.items
            .shown_from(0)
            .map(|item| {
                let key = item
                    .keys
                    .first()
                    .map(ToString::to_string)
                    .unwrap_or_default();
                (item.section.unwrap_or_default(), key, item.label.clone())
            })
            .collect()
    }

    /// lazygit's `OptionsMenuAction`.
    #[test]
    fn lists_the_keys_that_work_where_focus_is() {
        let (mut app, _) = app_with(vec![file(b" M", "a")]);
        assert_eq!(key(&mut app, "?"), []);
        let items = keybindings(&app);
        for item in [
            ("Local", "<space>", "Stage"),
            ("Local", "a", "Stage all"),
            ("Local", "c", "Commit"),
            ("Global", "q", "Quit"),
            ("Global", "?", "Open keybindings menu"),
            ("Navigation", ".", "Next page"),
        ] {
            let (section, key, label) = item;
            assert!(
                items.contains(&(section, key.into(), label.into())),
                "{item:?} in {items:?}"
            );
        }
        let mut sections: Vec<_> = items.iter().map(|(section, ..)| *section).collect();
        sections.dedup();
        assert_eq!(sections, ["Local", "Global", "Navigation"]);
        let labels: Vec<_> = items.iter().map(|(_, _, label)| label).collect();
        assert!(!labels.iter().any(|label| label.is_empty()), "{labels:?}");
    }

    /// A table of `bindings` for `docs/keybindings.md`, each description once.
    fn keybindings_table(heading: &str, bindings: Vec<(&Keybinding, Action)>) -> String {
        let mut described = HashSet::new();
        let rows: String = bindings
            .into_iter()
            .filter_map(|(binding, action)| {
                let label = action.description()?;
                let keys: Vec<_> = binding
                    .0
                    .iter()
                    .map(|key| match key.to_string().as_str() {
                        "`" => "`` ` ``".to_owned(),
                        key => format!("`{}`", key.replace('|', "\\|")),
                    })
                    .collect();
                (!keys.is_empty() && described.insert(label))
                    .then(|| format!("| {} | {label} |\n", keys.join(", ")))
            })
            .collect();
        format!("## {heading}\n\n| Key | Action |\n|-----|--------|\n{rows}")
    }

    /// Run with `UPDATE_DOCS=1` to write the tables after changing a key or its description.
    #[test]
    fn documents_the_default_keybindings() -> Result<(), Box<dyn std::error::Error>> {
        const START: &str = "<!-- Generated by `documents_the_default_keybindings`. -->\n";
        let (mut app, _) = app_with(vec![file(b" M", "a")]);
        let mut tables = vec![keybindings_table("Everywhere", app.bindings().1)];
        for (heading, view) in [
            ("Files", View::Files),
            ("Worktrees", View::Worktrees),
            ("Submodules", View::Submodules),
            ("Local branches", View::LocalBranches),
            ("Remotes", View::Remotes),
            ("Branches of a remote", View::RemoteBranches),
            ("Tags", View::Tags),
            ("Pull requests", View::PullRequests),
            ("Files of a pull request", View::ReviewFiles),
            ("Commits", View::Commits),
            ("Commits of a branch or tag", View::BranchCommits),
            ("Files of a commit", View::CommitFiles),
            ("Reflog", View::Reflog),
            ("Stash", View::Stash),
        ] {
            let keys = app.view_keys(view).into_iter();
            let bindings = keys.map(|(binding, action, _)| (binding, action)).collect();
            tables.push(keybindings_table(heading, bindings));
        }
        app.main_focused = true;
        let mut commits = app_over_a_pull_requests_diff();
        commits.main_focused = true;
        let mut reviewing = app_reviewing(&[7]);
        reviewing.reviews.tab = reviews::Tab::Diff;
        reviewing.main_focused = true;
        let diff = [&app, &commits, &reviewing]
            .into_iter()
            .flat_map(|app| app.bindings().0);
        tables.push(keybindings_table("Diff", diff.collect()));
        reviewing.reviews.tab = reviews::Tab::Comments;
        let comments = reviewing.bindings().0;
        tables.push(keybindings_table("Comments of a pull request", comments));
        let mut merging = merging_app();
        merging.main_focused = true;
        let conflicts = merging.bindings().0.into_iter();
        tables.push(keybindings_table(
            "Merge conflicts",
            conflicts
                .filter(|(_, action)| matches!(action, Action::Merge(_)))
                .collect(),
        ));
        let generated = tables.join("\n");

        let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../../docs/keybindings.md");
        let page = std::fs::read_to_string(path)?;
        let (written, documented) = page.split_once(START).ok_or("no generated part")?;
        if std::env::var_os("UPDATE_DOCS").is_some() {
            std::fs::write(path, format!("{written}{START}\n{generated}"))?;
        } else {
            assert_eq!(documented.trim_start(), generated, "run with UPDATE_DOCS=1");
        }
        Ok(())
    }

    #[test]
    fn strikes_out_the_keybindings_that_would_be_refused() {
        let (mut app, _) = app_with(vec![file(b" M", "a")]);
        key(&mut app, "?");
        let Some(Popup::Menu(menu)) = &app.popup else {
            panic!("no menu");
        };
        let then = |label: &str| {
            menu.items
                .items
                .iter()
                .find(|item| item.label == label)
                .map(|item| item.then.clone())
        };
        assert_eq!(
            then("Stage all"),
            Some(Chosen::Act(Action::ToggleStagedAll))
        );
        assert!(
            matches!(
                then("View upstream reset options"),
                Some(Chosen::Refused(_))
            ),
            "no upstream to reset to"
        );
    }

    /// The fork's keybindings menu, which filters as it is typed rather than taking its items'
    /// keys.
    #[test]
    fn filters_the_keybindings_as_they_are_typed() {
        let (mut app, _) = app_with(vec![file(b" M", "a")]);
        key(&mut app, "?");
        for label in ["s", "t", "a", "g", "e", "<space>", "a", "l", "l"] {
            assert_eq!(key(&mut app, label), [], "{label} only filters");
        }
        let labels: Vec<_> = keybindings(&app)
            .into_iter()
            .map(|(_, _, label)| label)
            .collect();
        assert_eq!(labels, ["Stage all"]);
        let effects = key(&mut app, "<enter>");
        assert!(
            matches!(&effects[..], [Effect::Core(Command::ToggleStaged(_))]),
            "{effects:?}"
        );
        assert!(app.popup.is_none() && app.prompt.is_none());
    }

    /// The fork's `PasteIntoKeybindingsMenu`.
    #[test]
    fn filters_the_keybindings_by_what_is_pasted_without_running_one() {
        let (mut app, _) = app_with(vec![file(b" M", "a")]);
        key(&mut app, "?");
        assert_eq!(app.update(Message::Paste("stage all\n".into())), []);
        let labels: Vec<_> = keybindings(&app)
            .into_iter()
            .map(|(_, _, label)| label)
            .collect();
        assert_eq!(labels, ["Stage all"]);
    }

    /// The fork's `@` in the keybindings menu's filter, which looks through every key of each
    /// binding, not only the one shown.
    #[test]
    fn filters_the_keybindings_by_key_after_an_at_sign() {
        let (mut app, _) = app_with(vec![file(b" M", "a")]);
        key(&mut app, "?");
        app.update(Message::Paste("@<ctrl+c>".into()));
        assert_eq!(keybindings(&app), [("Global", "q".into(), "Quit".into())]);
    }

    /// As the fork's `KeybindOnEdit`: until the filtering starts, the menu's printable keys
    /// still move through it.
    #[test]
    fn moves_through_the_keybindings_with_letters_until_filtering() {
        let (mut app, _) = app_with(vec![file(b" M", "a")]);
        key(&mut app, "?");
        key(&mut app, "j");
        let selected = |app: &App| match &app.popup {
            Some(Popup::Menu(menu)) => Some(menu.items.list.selected),
            _ => None,
        };
        assert_eq!(selected(&app), Some(1));
        assert!(app.prompt.is_none());
        key(&mut app, "s");
        key(&mut app, "j");
        assert_eq!(
            app.prompt.as_ref().map(|prompt| prompt.input.text()),
            Some("sj")
        );
    }

    #[test]
    fn moves_through_the_filtered_keybindings_and_escapes_the_filter_first() {
        let (mut app, _) = app_with(vec![file(b" M", "a")]);
        key(&mut app, "?");
        key(&mut app, "s");
        assert!(keybindings(&app).len() > 1);
        key(&mut app, "<down>");
        let selected = |app: &App| match &app.popup {
            Some(Popup::Menu(menu)) => Some(menu.items.list.selected),
            _ => None,
        };
        assert_eq!(selected(&app), Some(1));
        assert_eq!(
            app.prompt.as_ref().map(|prompt| prompt.input.text()),
            Some("s")
        );
        key(&mut app, "<esc>");
        assert!(app.prompt.is_none());
        let Some(Popup::Menu(menu)) = &app.popup else {
            panic!("the menu stays open");
        };
        assert!(menu.items.filter().is_none());
        key(&mut app, "<esc>");
        assert!(app.popup.is_none());
    }

    #[test]
    fn hides_and_refuses_subsystems_disabled_in_features() {
        let mut config = Config::default();
        config.features.pull_requests = false;
        config.features.reviews = false;
        config.features.agents = false;
        config.features.consumers = false;
        let mut app = App::new("repo".into(), config, Background::Dark);
        assert_eq!(app.capabilities, Capabilities::default());

        assert_eq!(app.start(), [Effect::Core(Command::Refresh)]);

        app.focused = Panel::Branches;
        for expected in [BranchesTab::Remotes, BranchesTab::Tags, BranchesTab::Local] {
            key(&mut app, "]");
            assert_eq!(app.branches_tab, expected);
        }

        app.focused = Panel::Files;
        app.main_focused = true;
        key(&mut app, "t");
        assert_eq!(app.notice.as_deref(), Some("Agents are disabled"));
        key(&mut app, "i");
        assert_eq!(app.notice.as_deref(), Some("Consumers are disabled"));
    }
}
