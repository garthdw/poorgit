//! Reviewing over the bridge: the diff shown and what its rows stand for, the pull request it is
//! of, and the coding agents to give comments to.

use std::borrow::Cow;
use std::ops::Range;

use poorgit_agents::{Agent, Agents, Via};
use poorgit_core::reviews::Loaded;
use poorgit_core::{AgentCommand, Changes, Command, Review, ShownDiff};
use poorgit_diff::Kind;
use poorgit_git::File;
use poorgit_hosting::pull_request::{
    Checks, Item, Rail, RemarkKind, State, ThreadState, Threads, code_of, items, place_in_list,
    place_name,
};

use crate::{ChangesOf, HeadedRows};

#[derive(Debug, Clone)]
pub struct PullRequestRow {
    pub id: String,
    pub number: u64,
    pub title: String,
    /// Empty once the account is deleted.
    pub author: String,
    /// Markdown.
    pub body: String,
    pub head_branch: String,
    pub base_branch: String,
    /// The commit its branch is at.
    pub head: String,
    pub url: String,
    pub is_draft: bool,
    pub checks: Option<Checks>,
    /// Whether it can't be merged as both branches changed the same lines, as far as is known.
    pub has_conflicts: bool,
    /// Whether its hosting service will merge it by itself once it is ready.
    pub auto_merge: bool,
    /// The number of the open pull request whose branch it goes into, unless they are in a stack
    /// together.
    pub based_on: Option<u64>,
    pub stack: Option<StackPlace>,
    pub place: ListPlace,
    /// How many comments the user's pending review of it has.
    pub pending: u32,
}

/// The place of a pull request in a stack.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StackPlace {
    /// The branch that the stack goes into.
    pub base: String,
    /// From 1, the lowest.
    pub position: u32,
    pub size: u32,
}

/// How a pull request is drawn in the list, next to those it goes with, which it is given in order
/// with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListPlace {
    /// How many columns are empty before it.
    pub indent: u32,
    /// Whether it is under the one whose branch it goes into, without being in a stack with it.
    pub is_based: bool,
    /// The number of that one, where others of its stack are between them.
    pub on: Option<u64>,
    /// The part of the line that joins its stack, or `None` where no other of that is listed.
    pub rail: Option<Rail>,
}

#[derive(Debug, Clone)]
pub struct ReviewThread {
    pub id: String,
    pub path: String,
    /// Where it is, as GitHub names lines, such as `src/a.rs R9-R10`.
    pub place: String,
    pub state: ThreadState,
    /// Whether commits since changed its lines, so that it is on none of the diff's rows.
    pub is_outdated: bool,
    /// The last lines of the diff it was written on.
    pub code: Vec<String>,
    /// The oldest first.
    pub comments: Vec<ReviewComment>,
}

#[derive(Debug, Clone)]
pub struct ReviewComment {
    pub id: String,
    /// Empty once the account is deleted.
    pub author: String,
    /// In seconds since the Unix epoch.
    pub created: i64,
    /// Markdown.
    pub body: String,
    pub is_pending: bool,
}

/// A comment on a pull request as a whole, or a review of it.
#[derive(Debug, Clone)]
pub struct ReviewRemark {
    pub author: String,
    pub created: i64,
    pub body: String,
    pub kind: RemarkKind,
}

/// The rows of the diff shown, from the first to the last, that a thread is on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThreadRows {
    pub thread: String,
    pub first_row: u32,
    pub last_row: u32,
}

/// The coding agents found, by how likely they are to know about the repository's changes.
#[derive(Debug, Clone)]
pub struct AgentRows {
    /// Those in the repository's worktrees.
    pub in_repository: Vec<AgentRow>,
    pub nearby: Vec<AgentRow>,
    pub elsewhere: Vec<AgentRow>,
    /// The id of the one to offer first, if any can be assumed.
    pub likeliest: Option<String>,
    /// Why some may be missing.
    pub problems: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct AgentRow {
    /// What to send to it by, the same each time agents are looked for.
    pub id: String,
    pub name: String,
    /// The name of the folder it works in, unless that is the worktree open.
    pub folder: Option<String>,
    /// What it is doing, if it says, such as `busy`.
    pub status: Option<String>,
    /// Whether a comment is only typed in its prompt, for the user to send.
    pub is_pasted_to: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RowKind {
    FileHeader,
    HunkHeader,
    Context,
    Added,
    Deleted,
    /// Stands for several changed lines.
    Span,
    NoNewline,
}

/// What a row of a diff shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RowPlace {
    pub path: String,
    pub kind: RowKind,
    /// A deleted line's number in the old file.
    pub old_line: Option<u32>,
    pub new_line: Option<u32>,
}

/// What a comment for an agent is on.
#[derive(Debug, Clone)]
pub enum CommentTarget {
    /// The rows of the diff shown, from the first to the last.
    Rows { first: u32, last: u32 },
    /// A thread of the pull request open, whose comments go before the user's own words.
    Thread { id: String },
}

/// A diff asked for, as far as it has been read.
pub(crate) struct Rendering {
    /// The frontend's name for the request, which each update has.
    pub id: u32,
    /// Whose changes it is of, unless they are uncommitted.
    pub of: Option<ChangesOf>,
    pub diff: ShownDiff,
}

impl Rendering {
    pub fn headed_rows(&self) -> Vec<HeadedRows> {
        let records = self.diff.rows().iter().map(|row| row.records.as_slice());
        poorgit_diff::headed_rows(records)
            .into_iter()
            .map(|headed| HeadedRows {
                heading: headed.heading as u32,
                first_row: headed.rows.start as u32,
                last_row: headed.rows.end as u32 - 1,
            })
            .collect()
    }

    pub fn place_at(&self, row: usize) -> Option<RowPlace> {
        let lines = self.diff.lines().get(row)?;
        let first = lines.first()?;
        let numbers = lines.iter().map(|line| match &line.kind {
            Kind::FileHeader | Kind::NoNewline => (None, None),
            Kind::HunkHeader { new_line } | Kind::Added { new_line } => (None, Some(*new_line)),
            Kind::Context { new_line } => (None, *new_line),
            Kind::Deleted { old_line, .. } => (Some(*old_line), None),
            Kind::Span {
                new_lines,
                old_lines,
            } => (
                old_lines.as_ref().map(|lines| *lines.start()),
                new_lines.as_ref().map(|lines| *lines.start()),
            ),
        });
        let (old_line, new_line) = numbers.fold((None, None), |(old, new), (other, another)| {
            (old.or(other), new.or(another))
        });
        Some(RowPlace {
            path: first.path.clone(),
            kind: match first.kind {
                Kind::FileHeader => RowKind::FileHeader,
                Kind::HunkHeader { .. } => RowKind::HunkHeader,
                Kind::Context { .. } => RowKind::Context,
                Kind::Added { .. } => RowKind::Added,
                Kind::Deleted { .. } => RowKind::Deleted,
                Kind::Span { .. } => RowKind::Span,
                Kind::NoNewline => RowKind::NoNewline,
            },
            old_line,
            new_line,
        })
    }
}

pub(crate) fn project_thread_rows(rows: Vec<(&str, Range<usize>)>) -> Vec<ThreadRows> {
    rows.into_iter()
        .map(|(thread, rows)| ThreadRows {
            thread: thread.to_owned(),
            first_row: rows.start as u32,
            last_row: rows.end as u32 - 1,
        })
        .collect()
}

/// The command that writes a comment for an agent on `target`, with the lines it is on.
pub(crate) fn write_comment(
    target: CommentTarget,
    text: String,
    shown: &ShownDiff,
    review: Option<&Review>,
    files: &[File],
) -> Result<Command, String> {
    let (lines, text) = match target {
        CommentTarget::Rows { first, last } => {
            (shown.comment_lines(first as usize, last as usize), text)
        }
        CommentTarget::Thread { id } => {
            let review = review.ok_or("The pull request isn't open")?;
            review.thread_for_agent(&id, shown, &text)?
        }
    };
    let on = shown.comment_on(lines, files)?;
    Ok(Command::Agent(AgentCommand::WriteComment { on, text }))
}

pub(crate) fn project_pull_requests(loaded: &Loaded) -> Vec<PullRequestRow> {
    let pull_requests = loaded.pull_requests.iter();
    pull_requests
        .map(|it| PullRequestRow {
            id: it.id.clone(),
            number: it.summary.number,
            title: it.summary.title.clone(),
            author: it.author.clone(),
            body: it.body.clone(),
            head_branch: it.summary.head_ref_name.clone(),
            base_branch: it.base_ref_name.clone(),
            head: it.head.clone(),
            url: it.summary.url.clone(),
            is_draft: it.summary.state == State::Draft,
            checks: it.summary.checks,
            has_conflicts: it.conflicts == Some(true),
            auto_merge: it.auto_merge,
            based_on: it.based_on,
            stack: it.stack.as_ref().map(|stack| StackPlace {
                base: stack.base.clone(),
                position: stack.position as u32,
                size: stack.size as u32,
            }),
            place: {
                let place = place_in_list(&loaded.pull_requests, it);
                ListPlace {
                    indent: place.indent as u32,
                    is_based: place.is_based,
                    on: place.on,
                    rail: place.rail,
                }
            },
            pending: it.pending as u32,
        })
        .collect()
}

pub(crate) fn project_threads(threads: &Threads) -> (Vec<ReviewThread>, Vec<ReviewRemark>) {
    let mut projected = Vec::new();
    let mut remarks = Vec::new();
    for item in items(threads) {
        match item {
            Item::Remark(remark) => remarks.push(ReviewRemark {
                author: remark.author.clone(),
                created: remark.created,
                body: remark.body.clone(),
                kind: remark.kind,
            }),
            Item::Thread(thread) => projected.push(ReviewThread {
                id: thread.id.clone(),
                path: thread.place.path.clone(),
                place: place_name(&thread.place),
                state: thread.state(),
                is_outdated: thread.is_outdated,
                code: code_of(thread).into_iter().map(str::to_owned).collect(),
                comments: thread
                    .comments
                    .iter()
                    .map(|comment| ReviewComment {
                        id: comment.id.clone(),
                        author: comment.author.clone(),
                        created: comment.created,
                        body: comment.body.clone(),
                        is_pending: comment.is_pending,
                    })
                    .collect(),
            }),
        }
    }
    (projected, remarks)
}

pub(crate) fn agent_id(agent: &Agent) -> String {
    match &agent.via {
        Via::ClaudeInbox(process) => format!("claude {process}"),
        Via::Tmux { pane } => format!("tmux {pane}"),
        Via::OpenCode { session } => format!("opencode {session}"),
        Via::Command(command) => format!("command {command}"),
    }
}

pub(crate) fn project_agents(found: &Agents) -> AgentRows {
    let project = |agents: &[Agent]| agents.iter().map(project_agent).collect();
    AgentRows {
        in_repository: project(&found.in_repository),
        nearby: project(&found.nearby),
        elsewhere: project(&found.elsewhere),
        likeliest: found.likeliest().map(agent_id),
        problems: found.problems.clone(),
    }
}

fn project_agent(agent: &Agent) -> AgentRow {
    AgentRow {
        id: agent_id(agent),
        name: agent.name.clone(),
        folder: agent.folder().map(Cow::into_owned),
        status: agent.status.clone(),
        is_pasted_to: matches!(agent.via, Via::Tmux { .. }),
    }
}

/// Some of a pull request's changes, which the user can choose to show.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChangesChoice {
    pub kind: ChangesKind,
    /// What to give `BridgeCommand::ShowChangesSince` for them.
    pub since: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChangesKind {
    All,
    /// Those since the user's last review.
    SinceReview,
    /// Those of the last `count` commits, from the one with `subject` on.
    LastCommits {
        count: u32,
        subject: String,
    },
}

pub(crate) fn project_changes(review: &Review) -> Vec<ChangesChoice> {
    let choices = review.changes_to_show().into_iter();
    choices
        .map(|changes| ChangesChoice {
            since: changes.since(),
            kind: match changes {
                Changes::All => ChangesKind::All,
                Changes::SinceReview(_) => ChangesKind::SinceReview,
                Changes::LastCommits { count, first, .. } => ChangesKind::LastCommits {
                    count,
                    subject: first.subject.clone(),
                },
            },
        })
        .collect()
}

#[cfg(test)]
mod tests;
