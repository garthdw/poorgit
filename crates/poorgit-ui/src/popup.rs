//! What is shown over everything else, taking the keys until it closes.

use std::path::PathBuf;

use ratatui::layout::Rect;
use ratatui::style::Stylize;
use ratatui::text::Line;
use unicode_width::UnicodeWidthStr;

use crate::keybindings::{Key, KeyOption, Keybinding, Keybindings};
use poorgit_agents::{Agent, Comment as AgentComment};
use poorgit_config::Log;
use poorgit_git::bstr::BString;
use poorgit_git::{
    Credential, DiscardLoss, IgnoreIn, LogFilter, MergeStrategy, NewUpstream, Operation,
    OperationStep, RecentRepository, Reset, Resolution, StashKind, Stop, body_with_co_author,
};

use poorgit_core::choices::WorktreeBranch;
use poorgit_core::pull_requests::PullRequestInto;
use poorgit_core::{
    BranchDeletion, Checkout, CommitsOf, DiffSelection, DiscardOp, LeftWorktrees, RebaseOp,
    StashOp, TextToCopy, merging,
};
use poorgit_filetree::StatusFilter;
use poorgit_hosting::pull_request::{
    Comment, Merge, MergeMessage, Place, ReviewChange, ReviewRequest, Reviewable, Stack, StackLink,
    StackMember, Thread, Verdict,
};

use crate::app::{Action, Comparison, PatchToggle};
use crate::consumers::{self, ConsumersPopup};
use crate::layout;
use crate::list::{List, Listed};
use crate::pane;
use crate::task::{Commit, Leaving, MessageFor, PatchAction, Task, rebase_verb};
use crate::text::{shorten, wrap};
use crate::text_input::{Recalled, TextInput};
use crate::widgets::popup_list::PopupList;
use poorgit_git::undo;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Popup {
    /// The consumers of an entity.
    Consumers(ConsumersPopup),
    /// A question to answer before going on.
    Confirm {
        title: String,
        prompt: String,
        /// The first row shown, of a question too long for the popup.
        offset: usize,
        then: Confirmed,
    },
    /// An error, such as what a failing hook printed, to read and close.
    Alert {
        title: String,
        message: String,
        /// The first line shown, of a message too long for the popup.
        offset: usize,
    },
    CommitMessage(CommitMessage),
    TextBox(TextBox),
    /// Comments on a pull request, to read.
    Threads(ThreadReader),
    /// A line of text to type, such as a branch's name.
    Prompt {
        title: String,
        input: TextInput,
        /// Which earlier answer to the same prompt is in the input.
        recalled: Recalled,
        then: Prompted,
    },
    /// What git, or ssh under it, asks for as it fetches, pulls or pushes.
    Credential {
        credential: Credential,
        input: TextInput,
    },
    Menu(Menu),
}

/// Threads to read, one at a time.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThreadReader {
    /// The one they are on.
    pub pull_request: Reviewable,
    pub threads: Vec<Thread>,
    /// The index of the one shown.
    pub shown: usize,
    /// The first row shown, of a thread too long for the popup.
    pub offset: usize,
    /// Where the diff was, to go back to once they are read.
    pub before: pane::Place,
}

impl ThreadReader {
    /// The one shown.
    pub fn thread(&self) -> Option<&Thread> {
        self.threads.get(self.shown)
    }
}

/// Several lines of text to type, such as a comment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TextBox {
    /// Names what the text is for.
    pub title: String,
    pub input: TextInput,
    pub then: Written,
    /// Why what was typed couldn't be sent, if it has been tried.
    pub failed: Option<String>,
    /// Whether it can go to a coding agent instead of where `then` sends it.
    pub offers_agent: bool,
    /// The comment for an agent made of it, once there is one to choose an agent for.
    pub for_agent: Option<String>,
}

/// What sending the text of a `TextBox` does with it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Written {
    /// Offers to give it, as a comment on these lines, to a coding agent.
    AgentComment(DiffSelection),
    /// Adds it as a comment to the pending review.
    ReviewComment {
        pull_request: Reviewable,
        place: Place,
        /// The lines selected, for an agent.
        on: DiffSelection,
    },
    /// Adds it to the pending review as a reply to the thread shown.
    Reply(ThreadReader),
    /// Submits the pending review with it as the summary.
    Review {
        pull_request: Reviewable,
        verdict: Verdict,
    },
    /// Merges it by `merge`, whose message it replaces: the first line is the headline of the
    /// commit, and the rest its body.
    Merge {
        pull_request: Reviewable,
        merge: Merge,
    },
}

impl Written {
    pub fn is_for_agent(&self) -> bool {
        matches!(self, Written::AgentComment(_))
    }

    /// GitHub's node ID of the thread it replies to, if it does.
    pub fn thread(&self) -> Option<&str> {
        match self {
            Written::Reply(reader) => Some(&reader.thread()?.id),
            Written::AgentComment(_)
            | Written::ReviewComment { .. }
            | Written::Review { .. }
            | Written::Merge { .. } => None,
        }
    }

    /// What it does, in a word or few.
    fn verb(&self) -> &'static str {
        match self {
            Written::AgentComment(_) => "choose agent",
            Written::ReviewComment { .. } => "add comment",
            Written::Reply(_) => "add reply",
            Written::Review { .. } => "submit review",
            Written::Merge { merge, .. } if merge.when_ready => "merge when ready",
            Written::Merge { .. } => "merge",
        }
    }

    /// Why it needs some text, if it does.
    pub fn refuses_empty(&self) -> Option<&'static str> {
        match self {
            Written::AgentComment(_) | Written::ReviewComment { .. } | Written::Reply(_) => {
                Some("A comment needs some text")
            }
            Written::Review {
                verdict: Verdict::RequestChanges,
                ..
            } => Some("Say which changes you request"),
            Written::Review { .. } => None,
            Written::Merge { .. } => Some("The commit needs a message"),
        }
    }
}

/// lazygit's menu: choices to pick from, each perhaps with a key that picks it at once.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Menu {
    pub title: String,
    pub items: Listed<MenuItem>,
    /// How many columns the items are scrolled sideways.
    pub left: usize,
    /// Whether a printable key filters the items, as lazygit's `FilterAsYouType`, rather than
    /// picking the item it is the key of; and a filter starting with `@` looks through their
    /// keys, as the fork's keybindings menu.
    pub filters_as_typed: bool,
}

impl Menu {
    pub fn new(title: impl Into<String>, items: Vec<MenuItem>) -> Self {
        Self {
            title: title.into(),
            items: items.into(),
            left: 0,
            filters_as_typed: false,
        }
    }

    /// The pull request that it offers ways to merge, and one of them, if it does.
    pub fn merge(&self) -> Option<(&Reviewable, &Merge)> {
        match &self.items.items.first()?.then {
            Chosen::MergePullRequest(pull_request, merge) => Some((pull_request, merge)),
            _ => None,
        }
    }

    /// The rows it keeps below it for a filter, if it filters as it is typed.
    pub fn filter_rows(&self) -> u16 {
        if self.filters_as_typed { 2 } else { 0 }
    }

    /// Its rows over `area`: for ways to merge, which pull requests they merge come first.
    pub fn rows(&self, area: Rect) -> Vec<MenuRow<'_>> {
        // As lazygit, a fuzzy filter's best matches come first, which would jumble the sections.
        let headed = !self.items.filter().is_some_and(|filter| filter.fuzzy);
        let order = self.merge().map(|(pull_request, merge)| {
            let room = layout::popup_rows(area).saturating_sub(self.unfiltered_rows());
            merge_order(pull_request, merge, layout::popup_text_width(area), room)
        });
        let order = order.into_iter().flatten().map(MenuRow::Above);
        order
            .chain(sectioned(self.items.shown_from(0), headed))
            .collect()
    }

    /// How many rows its items take when none is filtered out.
    pub fn unfiltered_rows(&self) -> usize {
        sectioned(self.items.items.iter(), true).len()
    }
}

/// A row of a menu.
pub enum MenuRow<'a> {
    /// Says something about the whole menu.
    Above(Line<'static>),
    Heading(&'static str),
    /// Between one section and the next.
    Blank,
    Item(&'a MenuItem),
}

/// Of a menu's `rows`, its items can be selected.
pub fn menu_list(rows: &[MenuRow]) -> PopupList {
    PopupList::new(rows.iter().map(|row| matches!(row, MenuRow::Item(_))))
}

/// The rows for `items`, each section `headed` where it starts, as lazygit's.
fn sectioned<'a>(items: impl Iterator<Item = &'a MenuItem>, headed: bool) -> Vec<MenuRow<'a>> {
    let mut rows = Vec::new();
    let mut section = None;
    for item in items {
        if headed && item.section.is_some() && item.section != section {
            if section.is_some() {
                rows.push(MenuRow::Blank);
            }
            rows.extend(item.section.map(MenuRow::Heading));
            section = item.section;
        }
        rows.push(MenuRow::Item(item));
    }
    rows
}

/// The pull requests that `merge` merges with `pull_request`, in the order they do, then those of
/// its stack that stay open and an empty row, at most `width` columns wide and `room` rows high.
/// Empty for one that isn't in a stack with others.
pub fn merge_order(
    pull_request: &Reviewable,
    merge: &Merge,
    width: usize,
    room: usize,
) -> Vec<Line<'static>> {
    let Some(Stack { below, above, .. }) = &merge.stack else {
        return Vec::new();
    };
    let mut merging = Vec::new();
    if !below.is_empty() {
        let own = &pull_request.summary;
        let mut members = below.clone();
        members.push(StackMember {
            number: own.number,
            title: own.title.clone(),
        });
        merging = numbered(1, &members, width);
    }
    let mut staying: Vec<Line> = above
        .iter()
        .enumerate()
        .map(|(index, it)| {
            let label = if index == 0 { "Stays open: " } else { "" };
            let row = format!("{label:12}#{} {}", it.number, it.title);
            Line::raw(shorten(&row, width))
        })
        .collect();
    // An empty row follows each of the two.
    let gaps = |merging: &[Line], staying: &[Line]| {
        usize::from(!merging.is_empty()) + usize::from(!staying.is_empty())
    };
    let room = room.saturating_sub(gaps(&merging, &staying));
    // Which ones merge matters more, but one row can say that others stay open.
    if staying.len() > room.saturating_sub(merging.len()).max(1) {
        staying = vec![format!("Stay open: {} pull requests", staying.len()).into()];
    }
    shorten_rows(&mut merging, room.saturating_sub(staying.len()));
    [merging, staying]
        .into_iter()
        .filter(|rows| !rows.is_empty())
        .flat_map(|rows| rows.into_iter().chain([Line::default()]))
        .collect()
}

/// The pull requests that `link` puts in a stack, by their places there, and an empty row, at most
/// `width` columns wide and `room` rows high.
fn stacking_order(link: &StackLink, width: usize, room: usize) -> Vec<Line<'static>> {
    let first = link.on.as_ref().map_or(0, |top| top.position) + 1;
    let mut rows = numbered(first, &link.pull_requests, width);
    shorten_rows(&mut rows, room.saturating_sub(1));
    rows.push(Line::default());
    rows
}

/// A row for each pull request, by its number and title, counting from `first`, at most `width`
/// columns wide. The last is the selected one.
fn numbered(first: usize, pull_requests: &[StackMember], width: usize) -> Vec<Line<'static>> {
    const SELECTED: &str = "  ← selected";
    let last = first + pull_requests.len().saturating_sub(1);
    let number_width = last.to_string().len();
    let rows = (first..).zip(pull_requests).map(|(place, it)| {
        let row = format!("{place:>number_width$}. #{} {}", it.number, it.title);
        if place == last {
            let row = shorten(&row, width.saturating_sub(SELECTED.width()));
            Line::from(vec![row.bold(), SELECTED.into()])
        } else {
            Line::raw(shorten(&row, width))
        }
    });
    rows.collect()
}

/// Leaves at most `room` of `rows`, though always the last: the first of them, and how many are
/// left out before that one.
fn shorten_rows(rows: &mut Vec<Line>, room: usize) {
    if rows.len() <= room.max(1) {
        return;
    }
    let Some(last) = rows.pop() else { return };
    // One row is for the last, and one for the count.
    let kept = room.saturating_sub(2);
    let left_out = rows.len() - kept;
    rows.truncate(kept);
    if room > 1 {
        rows.push(format!("… {left_out} more").into());
    }
    rows.push(last);
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MenuItem {
    pub label: String,
    /// The keys that pick it, as lazygit's `Keys`: the first is shown.
    pub keys: Vec<Key>,
    pub then: Chosen,
    /// The heading of the items this one is among.
    pub section: Option<&'static str>,
}

/// A menu item's `label` marked as one of several to choose from, as lazygit's radio buttons.
pub fn radio_label(label: &str, is_chosen: bool) -> String {
    format!("{} {label}", if is_chosen { "(•)" } else { "( )" })
}

/// What picking a menu item goes on to do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Chosen {
    /// Does what a key would where focus is.
    Act(Action),
    Do(Task),
    /// Discards changes in the working tree.
    Discard(DiscardOp),
    /// Has git ignore the file or directory at `path`, asking first if it is tracked.
    Ignore {
        path: BString,
        ignore_in: IgnoreIn,
    },
    /// Shows only the files in the working tree with this status, or all of them.
    FilterFiles(Option<StatusFilter>),
    /// Opens the message of commit `hash` for `then`.
    EditMessage {
        hash: String,
        then: MessageFor,
    },
    /// Says why it can't be done.
    Refused(String),
    /// Switches to it.
    OpenRepository(RecentRepository),
    /// Compares what is selected with this from now on, or no longer compares it.
    CompareWith(Option<Comparison>),
    /// Lists only the commits that this leaves, or all of them again.
    FilterLog(Option<LogFilter>),
    /// Asks before ending the bisect.
    ResetBisect,
    /// Cancels the change with this `SentChange::id`, called `name`.
    CancelChange {
        id: u64,
        name: String,
    },
    /// Asks for text, titled `title`, for `then`.
    Prompt {
        title: String,
        then: Prompted,
    },
    /// Resolves the conflicted file at the path as a whole.
    MergeFile(String, MergeStrategy),
    /// Resolves the conflict in the file at the path, which has no markers.
    ResolveConflict {
        path: BString,
        resolution: Resolution,
    },
    /// Gives the comment to the agent.
    SendComment {
        agent: Agent,
        comment: AgentComment,
    },
    /// Copies the comment to the clipboard.
    CopyComment(AgentComment),
    /// Copies `text`, which is `what`, such as `Commit URL`.
    Copy {
        text: String,
        what: &'static str,
    },
    /// Copies where the file or directory at this path is in full.
    CopyFullPath(String),
    /// Does this with the message in the commit message popup.
    Message(MessageAction),
    /// Lists the commits so.
    SetLog(Log),
    /// Offers when to draw the graph of the commits.
    GraphOptions,
    /// Offers the orders of the commits.
    LogOrderOptions,
    /// Copies a text that has to be read first.
    ReadToCopy(TextToCopy),
    /// Offers the agents that work outside the repository.
    AgentsElsewhere {
        agents: Vec<Agent>,
        comment: AgentComment,
    },
    /// Runs `git mergetool` in the terminal.
    MergeTool,
    /// Lists commits in place of the branches.
    ViewCommits(CommitsOf),
    /// Deletes the selected local branches, after these remote branches.
    DeleteBranches(Vec<NewUpstream>),
    /// Asks before deleting these remote branches.
    DeleteRemoteBranches(Vec<NewUpstream>),
    /// Asks for the upstream to give a local branch.
    SetUpstream(String),
    /// Opens the page that creates local branch `from`'s pull request into `into`.
    CreatePullRequest {
        from: String,
        into: PullRequestInto,
    },
    /// Offers the remotes, then their branches, for local branch `from`'s pull request to go
    /// into.
    PickPullRequestRemote {
        from: String,
    },
    /// Offers the branches of `remote` for local branch `from`'s pull request to go into.
    PickPullRequestBranch {
        from: String,
        remote: String,
    },
    /// Makes this remote's repository the one pull requests go into.
    SetGithubBaseRemote(String),
    /// Asks whether to delete this comment of the pending review of `pull_request`.
    DeleteComment {
        pull_request: Reviewable,
        comment: Comment,
    },
    /// Asks for the summary to submit the pending review with.
    SubmitReview(Reviewable, Verdict),
    MergePullRequest(Reviewable, Merge),
    /// Has the pull request go into this branch.
    ChangeBase(Reviewable, String),
    /// Shows the changes of pull request `id` since a commit, or all of them.
    ShowChanges {
        id: String,
        since: Option<String>,
    },
    /// Offers to reset the checked-out branch to `reference`, shown as `name`.
    ResetTo {
        name: String,
        reference: String,
    },
    /// Offers to rebase the checked-out branch onto `reference`, shown as `name`.
    RebaseOnto {
        name: String,
        reference: String,
    },
    /// Does this with the custom patch.
    Patch(PatchAction),
    /// Continues, skips or aborts what is under way.
    Step(Operation, OperationStep),
    /// Shows the files, with their conflicts.
    ViewConflicts,
    /// Shows or hides the command log.
    ToggleCommandLog,
    FocusCommandLog,
}

/// What the menu of the commit message popup does with its message.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MessageAction {
    /// Goes on writing it in git's editor.
    OpenInEditor,
    /// Asks for a co-author to add to it.
    AddCoAuthor,
    Copy,
    /// Replaces it with the text on the clipboard.
    Paste,
    Clear,
}

/// What confirming a `Popup::Prompt` does with the text typed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Prompted {
    /// Compares what is selected with the commit it names.
    CompareWith,
    /// Lists only the commits that change the file or directory there.
    FilterByPath,
    /// Lists only the commits of that author.
    FilterByAuthor,
    /// Makes it what a bisect calls the commits without the change, and asks for the other term.
    OldBisectTerm,
    /// Starts a bisect that calls the commits with the change this, and those without it `old`.
    NewBisectTerm { old: String },
    /// Runs it in the shell.
    ShellCommand,
    /// Creates a branch of that name at `base`, or at `HEAD`.
    NewBranch { base: Option<String> },
    /// Moves the commits not yet pushed to a new branch of that name, off `base` or where they are.
    MoveCommits { base: Option<String> },
    /// Checks out the branch, remote branch, tag or commit of that name.
    CheckoutByName,
    /// Renames branch `from` to it.
    RenameBranch { from: String },
    /// Pushes the checked-out branch `branch` to it, as `<remote> <branch>`.
    PushUpstream { branch: String },
    /// Makes it the checked-out branch's upstream, as `<remote> <branch>`, then pulls.
    PullUpstream { branch: String },
    /// Makes it `branch`'s upstream, as `<remote> <branch>`.
    SetUpstream { branch: String },
    /// Stashes the changes the kind takes with it as the message.
    Stash(StashKind),
    /// Gives the stash entry of commit `hash` it as its message.
    RenameStash { hash: String },
    /// Pushes `tag` to the remote it names.
    PushTag { tag: String },
    /// Clones a new submodule from it, whose name is asked for next.
    NewSubmoduleUrl,
    /// Names the new submodule, whose path is asked for next.
    NewSubmoduleName { url: String },
    /// Adds the new submodule there.
    NewSubmodulePath { url: String, name: String },
    /// Has submodule `name` cloned from it.
    SubmoduleUrl { name: String },
    /// Names a new remote, whose URL is asked for next.
    NewRemoteName,
    /// Adds remote `name` at it.
    NewRemoteUrl { name: String },
    /// Renames remote `name` to it, then asks for its URL.
    EditRemoteName { name: String },
    /// Points remote `name`, to be called `new_name`, at it.
    EditRemoteUrl { name: String, new_name: String },
    /// Names the branch a new worktree checks out: an existing one, a remote one to track,
    /// or a new one made from the branch checked out.
    NewWorktreeBranch,
    /// Adds a worktree at it, checking this out.
    NewWorktreePath(WorktreeBranch),
    /// Makes it, `Name <email>`, the author of the commits of `hashes`, oldest first, or a
    /// co-author if `co_author`.
    Author {
        co_author: bool,
        hashes: Vec<String>,
    },
    /// Adds it, `Name <email>`, as a co-author to the message in the commit message popup.
    CoAuthor,
}

impl Prompted {
    /// What it does, in a word or few.
    fn verb(&self) -> &'static str {
        match self {
            Self::CompareWith => "compare",
            Self::FilterByPath | Self::FilterByAuthor => "filter",
            Self::NewBisectTerm { .. } => "start",
            Self::ShellCommand => "run",
            Self::NewBranch { .. } | Self::NewWorktreePath(_) => "create",
            Self::MoveCommits { .. } => "move",
            Self::CheckoutByName => "checkout",
            Self::RenameBranch { .. } | Self::RenameStash { .. } => "rename",
            Self::PushUpstream { .. } | Self::PushTag { .. } => "push",
            Self::PullUpstream { .. } => "pull",
            Self::SetUpstream { .. } => "set upstream",
            Self::Stash(_) => "stash",
            Self::SubmoduleUrl { .. } | Self::EditRemoteUrl { .. } => "update",
            Self::NewSubmodulePath { .. }
            | Self::NewRemoteUrl { .. }
            | Self::CoAuthor
            | Self::Author {
                co_author: true, ..
            } => "add",
            Self::Author { .. } => "set author",
            // Another question follows.
            Self::OldBisectTerm
            | Self::NewSubmoduleUrl
            | Self::NewSubmoduleName { .. }
            | Self::NewRemoteName
            | Self::EditRemoteName { .. }
            | Self::NewWorktreeBranch => "continue",
        }
    }
}

impl Popup {
    /// What its keys do, the main one first.
    pub fn options(&self, keys: &Keybindings) -> Vec<KeyOption> {
        let universal = &keys.universal;
        let option = |does, keys: &Keybinding| KeyOption {
            does,
            keys: keys.clone(),
        };
        let confirm = |does| option(does, &universal.confirm);
        let close = option("close", &universal.return_);
        match self {
            Self::Consumers(_) => vec![
                confirm("open"),
                KeyOption {
                    does: "change depth",
                    keys: Keybinding(vec![consumers::DEPTH_KEY]),
                },
                close,
            ],
            Self::Confirm { then, .. } => {
                let edit =
                    (then.merge_with_message()).map(|_| option("edit message", &universal.edit));
                [confirm(then.verb())]
                    .into_iter()
                    .chain(edit)
                    .chain([option("cancel", &universal.return_)])
                    .collect()
            }
            Self::Alert { .. } => vec![close],
            Self::CommitMessage(message) => {
                let confirm = if message.in_description {
                    &universal.confirm_in_editor
                } else {
                    &universal.confirm
                };
                vec![
                    option(message.purpose.verb(), confirm),
                    option("toggle focus", &universal.toggle_panel),
                    option("open menu", &keys.commit_message.commit_menu),
                    close,
                ]
            }
            Self::TextBox(text_box) => {
                let to_agent = (text_box.offers_agent)
                    .then(|| option("send to agent", &keys.main.send_to_agent));
                [option(text_box.then.verb(), &universal.confirm_in_editor)]
                    .into_iter()
                    .chain(to_agent)
                    .chain([close])
                    .collect()
            }
            Self::Threads(reader) => {
                let next = (reader.threads.len() > 1)
                    .then(|| option("next comment", &universal.next_block));
                [option("reply", &keys.main.comment)]
                    .into_iter()
                    .chain(next)
                    .chain([close])
                    .collect()
            }
            Self::Prompt { then, .. } => vec![confirm(then.verb()), close],
            Self::Credential { .. } => vec![confirm("continue"), close],
            Self::Menu(_) => vec![confirm("execute"), close],
        }
    }

    /// Those of its `options` to show on its border: the main one, and how to refuse a question.
    /// A menu has none, as its items show their own keys.
    pub fn border_options(&self, keys: &Keybindings) -> Vec<KeyOption> {
        let mut options = self.options(keys);
        match self {
            Self::Confirm { .. } => {}
            Self::Menu(_) => options.clear(),
            _ => options.truncate(1),
        }
        options
    }

    /// A question whose yes goes on to `then`.
    pub fn confirm(title: impl Into<String>, prompt: impl Into<String>, then: Confirmed) -> Self {
        Self::Confirm {
            title: title.into(),
            prompt: prompt.into(),
            offset: 0,
            then,
        }
    }

    /// Asks for a line of text for `then`, starting as `initial`.
    pub fn prompt(title: impl Into<String>, initial: &str, then: Prompted) -> Self {
        Self::Prompt {
            title: title.into(),
            input: TextInput::new(initial, false),
            recalled: Recalled::default(),
            then,
        }
    }
}

/// What confirming a `Popup::Confirm` goes on to do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Confirmed {
    Do(Task),
    SendReview(Box<ReviewRequest>),
    /// Stages everything, then commits.
    StageAllThen(Commit),
    /// Lists every commit again, not only those that the filter leaves.
    StopFiltering,
    DeleteBranches(BranchDeletion),
    /// Changes the stash, losing what is `accepted`.
    Stash {
        op: StashOp,
        accepted: Vec<DiscardLoss>,
    },
    Checkout(Checkout),
    /// Asks for the name of a new branch for the commits of this one that aren't pushed.
    NameBranchToMoveTo(String),
    DeleteTag(String),
    /// Deletes comment `id` of the pending review of `pull_request`.
    DeleteComment {
        pull_request: Box<Reviewable>,
        id: String,
    },
    RemoveRemote(String),
    /// Leaves the repository, dropping the changes that wait.
    Leave(Leaving),
    /// Opens the worktree at the path.
    SwitchWorktree(PathBuf),
    /// Undoes, or redoes, as `step` says, if `HEAD` is still at commit `head`.
    Undo {
        step: undo::Step,
        redo: bool,
        head: Option<String>,
    },
    /// Continues what is under way, its conflicts resolved, if it is still at this stop.
    ContinueAfterConflicts(Stop),
    /// Stages the files at `stage`, then continues what is under way.
    StageAndContinue {
        stop: Stop,
        stage: Vec<BString>,
    },
    /// Discards changes in the working tree, losing what is `accepted`.
    Discard {
        op: DiscardOp,
        accepted: Vec<DiscardLoss>,
    },
    /// Does `op`, losing what is `accepted`, if `HEAD` is still at commit `head`.
    LosingRebase {
        op: RebaseOp,
        accepted: Vec<DiscardLoss>,
        head: Option<String>,
    },
    /// Replaces the message in the commit message popup with this one.
    ReplaceMessage(String),
    /// Selects commit `hash`, which the uncommitted changes belong to, once they are staged if
    /// `stage_all`.
    SelectFixupBase {
        hash: String,
        stage_all: bool,
    },
    /// Has git ignore the file or directory at `path` instead of tracking it.
    IgnoreTracked {
        path: BString,
        ignore_in: IgnoreIn,
    },
    /// Discards the custom patch of another commit, to toggle this in a new one.
    DiscardPatch(PatchToggle),
    /// Does this with the custom patch, once the files it touches are staged, or the changes
    /// stashed.
    Patch(PatchAction),
}

impl Confirmed {
    /// The rows shown before `prompt`, over `body`: which pull requests it merges or stacks, if it
    /// does.
    pub fn rows_above(&self, prompt: &str, body: Rect) -> Vec<Line<'static>> {
        let Confirmed::SendReview(request) = self else {
            return Vec::new();
        };
        let width = layout::popup_text_width(body);
        let room = layout::popup_rows(body).saturating_sub(wrap(prompt, width).len());
        match &request.change {
            ReviewChange::Merge(merge) => merge_order(&request.pull_request, merge, width, room),
            ReviewChange::LinkStack(link) => stacking_order(link, width, room),
            _ => Vec::new(),
        }
    }

    /// The pull request that it merges, how, and the message of the commit that makes, which can
    /// be edited first. `None` if it merges none, or without a message.
    pub fn merge_with_message(&self) -> Option<(&Reviewable, &Merge, &MergeMessage)> {
        let Self::SendReview(request) = self else {
            return None;
        };
        let ReviewChange::Merge(merge) = &request.change else {
            return None;
        };
        Some((&request.pull_request, merge, merge.message.as_ref()?))
    }

    /// What it does, in a word or few.
    fn verb(&self) -> &'static str {
        match self {
            Self::Do(task) => task.verb(),
            Self::SendReview(request) => merging::verb(&request.change),
            Self::StageAllThen(_) => "commit all",
            Self::StopFiltering => "stop filtering",
            Self::DeleteBranches(BranchDeletion { force: true, .. }) => "force delete",
            Self::DeleteBranches(_) | Self::DeleteTag(_) | Self::DeleteComment { .. } => "delete",
            Self::Stash { op, .. } => match op {
                StashOp::Push { .. } => "stash",
                StashOp::Apply(_) => "apply",
                StashOp::Pop(_) => "pop",
                StashOp::Drop(_) => "drop",
                StashOp::Rename { .. } => "rename",
            },
            Self::Checkout(Checkout { stashes: true, .. }) => "stash and checkout",
            Self::Checkout(_) => "checkout",
            Self::NameBranchToMoveTo(_) => "continue",
            Self::RemoveRemote(_) => "remove",
            Self::Leave(Leaving::Quit(_)) => "quit",
            Self::Leave(Leaving::Open(_)) => "leave",
            Self::SwitchWorktree(_) => "switch",
            Self::Undo { redo: false, .. } => "undo",
            Self::Undo { redo: true, .. } => "redo",
            Self::StageAndContinue { stage, .. } if !stage.is_empty() => "stage and continue",
            Self::ContinueAfterConflicts(_) | Self::StageAndContinue { .. } | Self::Patch(_) => {
                "continue"
            }
            Self::Discard { op, .. } => match op {
                DiscardOp::Worktree(_) | DiscardOp::RemoveSubmodule(_) => "remove",
                DiscardOp::DeinitSubmodules => "deinitialise",
                DiscardOp::Checkout { .. } => "checkout",
                DiscardOp::Reset(Reset::To { .. }) => "reset",
                DiscardOp::Files { .. }
                | DiscardOp::Lines { .. }
                | DiscardOp::Submodule(_)
                | DiscardOp::Reset(_) => "discard",
            },
            Self::DiscardPatch(_) => "discard",
            Self::LosingRebase { op, .. } => rebase_verb(op),
            Self::ReplaceMessage(_) => "paste",
            Self::SelectFixupBase { .. } => "proceed",
            Self::IgnoreTracked { ignore_in, .. } => match ignore_in {
                IgnoreIn::Gitignore => "ignore",
                IgnoreIn::Exclude => "exclude",
            },
        }
    }

    /// What it loses for good, that had to be asked about.
    pub fn losses(&self) -> &[DiscardLoss] {
        match self {
            Confirmed::Discard { accepted, .. }
            | Confirmed::Stash { accepted, .. }
            | Confirmed::Checkout(Checkout { accepted, .. })
            | Confirmed::LosingRebase { accepted, .. }
            | Confirmed::DeleteBranches(BranchDeletion {
                worktrees: LeftWorktrees::Remove { accepted, .. },
                ..
            }) => accepted,
            _ => &[],
        }
    }
}

/// lazygit's commit message panel: a summary, and a description under it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommitMessage {
    pub summary: TextInput,
    pub description: TextInput,
    pub in_description: bool,
    pub purpose: Purpose,
    /// The message the popup opened with, so that closing it preserves only a changed one.
    pub initial: (String, String),
}

/// What the message is for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Purpose {
    /// A commit, which skips the hooks whatever the summary says if `skip_hooks`.
    Commit { skip_hooks: bool },
    /// A tag of `at`, or of `HEAD`: its name, and the message that makes it annotated.
    Tag { at: Option<String> },
    /// A new message for commit `hash`.
    Reword { hash: String },
    /// An `amend!` of commit `hash`.
    AmendCommit { hash: String, with_changes: bool },
    /// A commit of the custom patch, after the one it is taken out of, or `before` it.
    PatchCommit { before: bool },
}

impl Purpose {
    /// What confirming the message does, in a word or few.
    fn verb(&self) -> &'static str {
        match self {
            Purpose::Commit { .. } | Purpose::AmendCommit { .. } | Purpose::PatchCommit { .. } => {
                "commit"
            }
            Purpose::Tag { .. } => "create tag",
            Purpose::Reword { .. } => "reword",
        }
    }
}

impl CommitMessage {
    pub fn new(summary: &str, description: &str, purpose: Purpose) -> Self {
        Self {
            summary: TextInput::new(summary, false),
            description: TextInput::new(description, true),
            in_description: false,
            purpose,
            initial: (summary.to_owned(), description.to_owned()),
        }
    }

    /// The titles of the summary and the description.
    pub fn titles(&self) -> (&'static str, &'static str) {
        match self.purpose {
            Purpose::Commit { .. } => ("Commit summary", "Commit description"),
            Purpose::Tag { .. } => ("Tag name", "Tag description"),
            Purpose::Reword { .. } => ("Reword commit", "Commit description"),
            Purpose::AmendCommit { .. } => ("Create \"amend!\" commit", "Commit description"),
            Purpose::PatchCommit { .. } => ("Commit summary", "Commit description"),
        }
    }

    pub fn message(&self) -> (String, String) {
        (
            self.summary.text().to_owned(),
            self.description.text().to_owned(),
        )
    }

    /// The summary, and the description after a blank line.
    pub fn whole_message(&self) -> String {
        let message = format!("{}\n\n{}", self.summary.text(), self.description.text());
        message.trim_end().to_owned()
    }

    pub fn clear(&mut self) {
        self.summary = TextInput::new("", false);
        self.description = TextInput::new("", true);
        self.in_description = false;
    }

    pub fn add_co_author(&mut self, author: &str) {
        let description = body_with_co_author(self.description.text(), author);
        self.description = TextInput::new(&description, true);
    }

    /// Whether the commit skips the hooks: when asked to, or as lazygit does when the summary
    /// starts with `git.skipHookPrefix`.
    pub fn skips_hooks(&self, prefix: &str) -> bool {
        match self.purpose {
            Purpose::Commit { skip_hooks } => {
                skip_hooks || (!prefix.is_empty() && self.summary.text().starts_with(prefix))
            }
            Purpose::Tag { .. }
            | Purpose::Reword { .. }
            | Purpose::AmendCommit { .. }
            | Purpose::PatchCommit { .. } => false,
        }
    }

    pub fn focused_mut(&mut self) -> &mut TextInput {
        if self.in_description {
            &mut self.description
        } else {
            &mut self.summary
        }
    }

    /// Types pasted text, as lazygit does: into the summary up to its first line break, with
    /// the rest going on into the description, minus the blank line that separates a whole
    /// pasted message's summary from its body.
    pub fn paste(&mut self, text: &str) {
        // Terminals paste line breaks as carriage returns.
        let text = text
            .replace("\r\n", "\n")
            .replace('\r', "\n")
            .replace('\t', "    ");
        let rest = if self.in_description {
            text.as_str()
        } else {
            let Some((summary, rest)) = text.split_once('\n') else {
                self.summary.insert(&text);
                return;
            };
            self.summary.insert(summary);
            self.in_description = true;
            rest
        };
        let rest = if self.description.text().is_empty() {
            rest.trim_start_matches('\n')
        } else {
            rest
        };
        self.description.insert(rest);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;

    #[test]
    fn pastes_a_whole_message_into_the_summary_and_description() {
        let mut popup = CommitMessage::new("", "", Purpose::Commit { skip_hooks: false });
        popup.paste("subject\r\n\r\nbody line 1\rbody\tline 2");
        assert_eq!(
            popup.message(),
            ("subject".into(), "body line 1\nbody    line 2".into())
        );
        assert!(popup.in_description);
    }

    #[test]
    fn pastes_one_line_into_the_summary() {
        let mut popup = CommitMessage::new("fix: ", "", Purpose::Commit { skip_hooks: false });
        popup.paste("the bug");
        assert_eq!(popup.message(), ("fix: the bug".into(), String::new()));
        assert!(!popup.in_description);
    }

    #[test]
    fn skips_hooks_by_prefix_or_when_asked_to() {
        let popup = CommitMessage::new("WIP: try", "", Purpose::Commit { skip_hooks: false });
        assert!(popup.skips_hooks("WIP"));
        assert!(!popup.skips_hooks(""));
        assert!(
            !CommitMessage::new("try", "", Purpose::Commit { skip_hooks: false })
                .skips_hooks("WIP")
        );
        assert!(
            CommitMessage::new("try", "", Purpose::Commit { skip_hooks: true }).skips_hooks("WIP")
        );
    }
}
