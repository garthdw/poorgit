//! Reviewing over the bridge: the diff shown and what its rows stand for, the pull request it is
//! of, and the coding agents to give comments to.

use std::borrow::Cow;
use std::ops::Range;

use poorgit_agents::{Agent, Agents, Via};
use poorgit_core::reviews::Loaded;
use poorgit_core::{AgentCommand, Changes, Command, Review, ShownDiff};
use poorgit_diff::{FileLines, Kind};
use poorgit_git::File;
use poorgit_hosting::pull_request::{
    Checks, Item, Rail, RemarkKind, State, ThreadState, Threads, code_of, items, place_in_list,
    place_name,
};

use crate::ChangesOf;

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
            let mut last = last as usize;
            // A hunk's header is no line of the file, so its first line says which hunk it is.
            if let Some([line, ..]) = shown.lines().get(last).map(Vec::as_slice)
                && matches!(line.kind, Kind::HunkHeader { .. })
            {
                last += 1;
            }
            let rows = first as usize..=last;
            (FileLines::of(shown.lines_of(rows)), text)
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
mod tests {
    use poorgit_core::{ReviewCommand, ReviewEvent};
    use std::collections::{BTreeMap, BTreeSet};
    use std::sync::{Arc, Mutex};

    use poorgit_core::{DiffRequest, DiffSelection, DiffSettings, Event, FetchedCommits, Source};
    use poorgit_git::DiffSide;
    use poorgit_git::bstr::BString;
    use poorgit_hosting::forge::{Fetched, Forges};
    use poorgit_hosting::pull_request::{
        self, AutoMerge, Comment, Merge, MergeMessage, MergeMethod, MergeOffer, MergedBase, Place,
        PullRequest, ReviewChange, ReviewRequest, Reviewable, Stack, StackLink, StackMember,
        StackTop, Thread, ViewedState,
    };
    use poorgit_hosting::{HostedRepo, Provider};
    use poorgit_renderer::Update;

    use super::*;
    use crate::{
        Answer, BridgeEvent, BridgeState, FailureOf, OpenChanges, Question, answer_event, lock,
    };
    use poorgit_core::{BranchComparison, CountedDiff};
    use poorgit_git::{CommitChanges, CommitSubject, LineCounts, MainComparison};

    const DIFF: [&str; 9] = [
        "diff --git a/a.rs b/a.rs",
        "index 1..2 100644",
        "--- a/a.rs",
        "+++ b/a.rs",
        "@@ -1,3 +1,3 @@",
        " one",
        "-two",
        "+2",
        " three",
    ];

    fn file(path: &str) -> File {
        File {
            path: path.into(),
            previous_path: None,
            short_status: *b" M",
            conflict_marker_size: poorgit_git::MARKER_SIZE,
            is_generated: false,
        }
    }

    fn rendering(source: Source, range_name: Option<&str>) -> Rendering {
        let request = DiffRequest {
            path: BString::default(),
            paths: Arc::from([]),
            source,
            renderer: None,
            columns: 80,
            rows: 40,
            settings: DiffSettings::default(),
            in_order: false,
            generated: poorgit_core::GeneratedFiles::Show,
        };
        let mut diff = ShownDiff::new(request, range_name.map(str::to_owned));
        // As a renderer gives them, a part at a time.
        let (first, rest) = DIFF.split_at(6);
        for (from, rows) in [(0, first), (6, rest)] {
            diff.update(&Update {
                from,
                rows: rows.iter().map(|&row| row.into()).collect(),
                images: Vec::new(),
                done: from > 0,
            });
        }
        Rendering {
            id: 1,
            of: None,
            diff,
        }
    }

    fn review_rendering() -> Rendering {
        let source = Source::CommitRange {
            first: "base".into(),
            parent: Some("start".into()),
            last: "head".into(),
        };
        rendering(source, Some("pull request #7 (topic)"))
    }

    fn review() -> Review {
        let pull_request = Reviewable {
            repo: HostedRepo {
                provider: Provider::GitHub,
                web_domain: "github.com".into(),
                owner: "me".into(),
                name: "repo".into(),
                url: "https://github.com/me/repo".into(),
            },
            id: "PR".into(),
            summary: PullRequest {
                head_ref_name: "topic".into(),
                head_owner: "me".into(),
                number: 7,
                title: "Topic".into(),
                state: State::Open,
                checks: None,
                url: String::new(),
                provider: Provider::GitHub,
            },
            author: "me".into(),
            body: String::new(),
            base_ref_name: "main".into(),
            based_on: None,
            stack: None,
            base: "base".into(),
            base_tip: "tip".into(),
            conflicts: Some(false),
            auto_merge: false,
            head: "head".into(),
            pending: 0,
            reviewed: None,
        };
        let mut review = Review::new(pull_request, "origin".into());
        let thread = |id: &str, line, is_outdated| Thread {
            id: id.into(),
            place: Place {
                path: "a.rs".into(),
                lines: Some((line, line)),
            },
            is_outdated,
            code: String::new(),
            is_resolved: false,
            comments: vec![Comment {
                id: String::new(),
                author: "you".into(),
                created: 0,
                body: "Why?\nReally".into(),
                is_pending: false,
            }],
        };
        review.threads = Some(Threads {
            head: "head".into(),
            threads: vec![
                thread("deleted", pull_request::DiffLine::Old(2), false),
                thread("added", pull_request::DiffLine::New(2), false),
                thread("outdated", pull_request::DiffLine::New(3), true),
            ],
            remarks: Vec::new(),
        });
        review
    }

    #[test]
    fn says_what_each_row_shows() {
        let rendering = review_rendering();
        let shown = |row| {
            let place = rendering.place_at(row)?;
            Some((place.kind, place.old_line, place.new_line))
        };
        assert_eq!(shown(0), Some((RowKind::FileHeader, None, None)));
        assert_eq!(shown(4), Some((RowKind::HunkHeader, None, Some(1))));
        assert_eq!(shown(5), Some((RowKind::Context, None, Some(1))));
        assert_eq!(shown(6), Some((RowKind::Deleted, Some(2), None)));
        assert_eq!(shown(7), Some((RowKind::Added, None, Some(2))));
        assert_eq!(shown(9), None);
    }

    #[test]
    fn writes_to_an_agent_what_the_comment_is_on() -> Result<(), String> {
        let review = review();
        let files = [file("a.rs")];
        let write = |target, rendering: &Rendering, review: Option<&Review>| match write_comment(
            target,
            "Fix".into(),
            &rendering.diff,
            review,
            &files,
        )? {
            Command::Agent(AgentCommand::WriteComment { on, text }) => Ok((on, text)),
            _ => Err("not a comment".to_owned()),
        };
        let rows = CommentTarget::Rows { first: 7, last: 7 };
        let unstaged = rendering(Source::Side(DiffSide::Unstaged), None);
        let (on, _) = write(rows.clone(), &unstaged, None)?;
        let DiffSelection::Changes(files) = on else {
            return Err("not on the working tree's changes".into());
        };
        assert_eq!(files[0].0.side, DiffSide::Unstaged);
        assert_eq!(files[0].1.describe(), "line 2");

        let hunk = CommentTarget::Rows { first: 4, last: 4 };
        let DiffSelection::Changes(files) = write(hunk, &unstaged, None)?.0 else {
            return Err("not on the working tree's changes".into());
        };
        assert_eq!(files[0].1.describe(), "line 1", "the hunk's first");

        let (on, _) = write(rows, &review_rendering(), Some(&review))?;
        assert!(matches!(
            on,
            DiffSelection::Range { base, last, .. } if base.as_deref() == Some("start") && last == "head"
        ));

        let thread = CommentTarget::Thread {
            id: "outdated".into(),
        };
        let (on, text) = write(thread, &review_rendering(), Some(&review))?;
        assert_eq!(
            text,
            "Fix\n\nThe review comment is on a.rs R3:\n\nyou wrote:\n> Why?\n> Really"
        );
        let DiffSelection::Range { files, .. } = on else {
            return Err("not on the pull request".into());
        };
        assert_eq!(files[0].describe(), "", "its lines have changed since");
        Ok(())
    }

    fn pull_request() -> ChangesOf {
        ChangesOf::PullRequest { id: "PR".into() }
    }

    fn branch() -> ChangesOf {
        ChangesOf::Branch {
            name: "topic".into(),
        }
    }

    fn commit(hash: &str) -> ChangesOf {
        ChangesOf::Commit { hash: hash.into() }
    }

    fn reviewing() -> OpenChanges {
        OpenChanges {
            review: Some(review()),
            ..OpenChanges::default()
        }
    }

    fn state_reviewing() -> Mutex<BridgeState> {
        let mut state = BridgeState::new(Forges::none(), true);
        state.open.insert(pull_request(), reviewing());
        Mutex::new(state)
    }

    #[test]
    fn lists_a_pull_requests_files_once_its_commits_are_fetched() -> Result<(), String> {
        let state = state_reviewing();
        let commits = review().commits;
        let fetched = Event::Review(ReviewEvent::ReviewCommitsFetched {
            commits: commits.clone(),
            fetched: Ok(FetchedCommits {
                merge_base: "start".into(),
                history: Vec::new(),
            }),
        });
        assert!(matches!(
            &answer_event(fetched, &state).commands[..],
            [
                Command::Review(ReviewCommand::LoadReviewFiles { .. }),
                Command::OrderFiles { from: Some(from), to }
            ] if from == "start" && to == "head"
        ));
        let ordered = Event::FilesOrdered {
            from: Some("start".into()),
            to: "head".into(),
            paths: Ok(vec!["b.rs".into(), "a.rs".into()]),
        };
        assert!(
            answer_event(ordered, &state).events.is_empty(),
            "none are listed yet"
        );
        let loaded = Event::Review(ReviewEvent::ReviewFilesLoaded {
            range: (Some("start".into()), commits.head.clone()),
            files: Ok(vec![file("a.rs"), file("b.rs")]),
        });
        let [BridgeEvent::CommitFilesLoaded { files }] = &answer_event(loaded, &state).events[..]
        else {
            return Err("no files".into());
        };
        let names: Vec<_> = files.rows.iter().map(|row| row.name.as_str()).collect();
        assert_eq!(names, ["b.rs", "a.rs"]);
        assert!(files.is_ordered);
        Ok(())
    }

    #[test]
    fn lists_a_commits_files_by_path_until_their_order_comes() -> Result<(), String> {
        let state = Mutex::new(BridgeState::new(Forges::none(), true));
        select(&state, commit("b"));
        let loaded = Event::CommitFilesLoaded {
            id: 0,
            hash: "b".into(),
            result: Ok(CommitChanges {
                parent: None,
                files: vec![file("a.rs"), file("b.rs")],
                versions: BTreeMap::new(),
            }),
        };
        let listed = |answer: &Answer| match &answer.events[..] {
            [BridgeEvent::CommitFilesLoaded { files }] => {
                let names = files.rows.iter().map(|row| row.name.clone());
                Ok((names.collect::<Vec<_>>(), files.is_ordered))
            }
            _ => Err("no files".to_owned()),
        };
        let answer = answer_event(loaded, &state);
        assert_eq!(
            listed(&answer)?,
            (vec!["a.rs".into(), "b.rs".into()], false)
        );
        assert!(matches!(
            &answer.commands[..],
            [Command::OrderFiles { from: None, to }] if to == "b"
        ));

        let ordered = |to: &str| Event::FilesOrdered {
            from: None,
            to: to.into(),
            paths: Ok(vec!["b.rs".into(), "a.rs".into()]),
        };
        assert!(answer_event(ordered("another"), &state).events.is_empty());
        let answer = answer_event(ordered("b"), &state);
        assert_eq!(listed(&answer)?, (vec!["b.rs".into(), "a.rs".into()], true));
        Ok(())
    }

    fn select(state: &Mutex<BridgeState>, of: ChangesOf) {
        lock(state).open.entry(of).or_default();
    }

    #[test]
    fn diffs_a_branch_or_pull_request_as_a_range() {
        let state = state_reviewing();
        let source = |of| lock(&state).source(&of, "head".into(), Some("start".into()));
        let range = |first: &str| Source::CommitRange {
            first: first.into(),
            parent: Some("start".into()),
            last: "head".into(),
        };
        assert!(source(branch()).is_err(), "not open yet");
        select(&state, branch());
        select(&state, commit("head"));
        assert_eq!(source(pull_request()), Ok(range("base")));
        assert_eq!(source(branch()), Ok(range("start")));
        assert_eq!(
            source(commit("head")),
            Ok(Source::CommitFile {
                hash: "head".into(),
                parent: Some("start".into()),
            })
        );
    }

    fn compared(files: Vec<File>) -> Event {
        Event::BranchCompared {
            branch: "topic".into(),
            result: Ok(Some(BranchComparison {
                comparison: MainComparison {
                    main: "refs/heads/main".into(),
                    merge_base: "start".into(),
                    tip: "head".into(),
                    ahead: 1,
                    behind: 0,
                },
                changes: CommitChanges {
                    parent: Some("start".into()),
                    files,
                    versions: BTreeMap::new(),
                },
                line_counts: BTreeMap::new(),
            })),
        }
    }

    fn fetched() -> Event {
        Event::Review(ReviewEvent::ReviewCommitsFetched {
            commits: review().commits,
            fetched: Ok(FetchedCommits {
                merge_base: "start".into(),
                history: Vec::new(),
            }),
        })
    }

    #[test]
    fn lists_a_branchs_files_after_a_pull_request_of_it_that_had_none_yet() -> Result<(), String> {
        let state = state_reviewing();
        answer_event(fetched(), &state);
        select(&state, branch());
        let answer = answer_event(compared(vec![file("a.rs")]), &state);
        let [
            BridgeEvent::BranchCompared {
                comparison: Some(comparison),
                ..
            },
        ] = &answer.events[..]
        else {
            return Err("not compared".into());
        };
        assert_eq!(comparison.files.file_count, 1);
        Ok(())
    }

    fn files_listed(files: Result<Vec<File>, String>) -> Event {
        Event::Review(ReviewEvent::ReviewFilesLoaded {
            range: (Some("start".into()), "head".into()),
            files,
        })
    }

    #[test]
    fn counts_a_pull_requests_lines_only_once_asked_to() -> Result<(), String> {
        let state = state_reviewing();
        answer_event(fetched(), &state);
        answer_event(files_listed(Ok(vec![file("a.rs")])), &state);
        let one_line = LineCounts {
            added: 1,
            deleted: 0,
        };
        let diff = CountedDiff {
            range: (Some("start".into()), "head".into()),
            ignore_whitespace: false,
            rename_threshold: 50,
            hides_generated: false,
        };
        let counted = || Event::LinesCounted {
            diff: diff.clone(),
            result: Ok(BTreeMap::from([("a.rs".into(), Some(one_line))])),
        };
        let counts = |answer: &Answer| match &answer.events[..] {
            [BridgeEvent::CommitFilesLoaded { files }] => Ok(files.rows[0].line_counts),
            _ => Err("no files".to_owned()),
        };
        assert!(answer_event(counted(), &state).events.is_empty());

        let ask = || lock(&state).count_pull_request(&pull_request(), diff.clone());
        assert!(matches!(ask().commands[..], [Command::CountLines(_)]));
        assert_eq!(counts(&answer_event(counted(), &state))?, Some(one_line));
        let again = ask();
        assert!(again.commands.is_empty(), "they are known");
        assert_eq!(counts(&again)?, Some(one_line));
        Ok(())
    }

    #[test]
    fn shows_only_the_changes_since_a_commit() -> Result<(), String> {
        let state = state_reviewing();
        let commit = |hash: &str| CommitSubject {
            hash: hash.into(),
            subject: format!("Commit {hash}"),
        };
        let history = Event::Review(ReviewEvent::ReviewCommitsFetched {
            commits: review().commits,
            fetched: Ok(FetchedCommits {
                merge_base: "start".into(),
                history: vec![commit("head"), commit("seen")],
            }),
        });
        let ready = |answer: &Answer| match answer.events.last() {
            Some(BridgeEvent::PullRequestReady {
                start,
                since,
                choices,
                ..
            }) => Ok((start.clone(), since.clone(), choices.clone())),
            _ => Err(format!("not ready: {:?}", answer.events)),
        };
        let choices = vec![
            ChangesChoice {
                kind: ChangesKind::All,
                since: None,
            },
            ChangesChoice {
                kind: ChangesKind::LastCommits {
                    count: 1,
                    subject: "Commit head".into(),
                },
                since: Some("seen".into()),
            },
        ];
        let all = ("start".to_owned(), None, choices.clone());
        assert_eq!(ready(&answer_event(history, &state))?, all);

        let show = |since: Option<&str>| {
            lock(&state).show_changes_since("PR".into(), since.map(str::to_owned))
        };
        let asked = show(Some("seen"))?;
        assert!(asked.events.is_empty());
        assert!(matches!(
            asked.commands[..],
            [Command::Review(ReviewCommand::FindReviewStart { .. })]
        ));
        let found = |start: Result<&str, &str>| {
            Event::Review(ReviewEvent::ReviewStartFound {
                id: "PR".into(),
                commits: review().commits,
                since: "seen".into(),
                start: start.map(str::to_owned).map_err(str::to_owned),
            })
        };
        let answer = answer_event(found(Ok("moved")), &state);
        assert_eq!(
            ready(&answer)?,
            ("moved".into(), Some("seen".into()), choices)
        );
        assert!(matches!(
            &answer.commands[..],
            [Command::Review(ReviewCommand::LoadReviewFiles { range }), ..]
                if range.0.as_deref() == Some("moved")
        ));
        assert_eq!(ready(&show(None)?)?, all);

        show(Some("seen"))?;
        let answer = answer_event(found(Err("offline")), &state);
        assert!(matches!(
            &answer.events[0],
            BridgeEvent::Failed { of: Some(FailureOf::Viewing), message } if message == "offline"
        ));
        assert_eq!(ready(&answer)?, all, "it falls back to all of them");
        Ok(())
    }

    fn listed(conflicts: Option<bool>, head: &str) -> Event {
        let pull_request = Reviewable {
            conflicts,
            head: head.into(),
            ..review().pull_request
        };
        Event::Review(ReviewEvent::ReviewsLoaded(Ok(Fetched::Found(Loaded {
            remote: "origin".into(),
            pull_requests: vec![pull_request],
        }))))
    }

    #[test]
    fn finds_the_files_that_conflict_while_some_do() -> Result<(), String> {
        let state = state_reviewing();
        answer_event(listed(Some(true), "head"), &state);
        let answer = answer_event(fetched(), &state);
        let Some(Command::Review(ReviewCommand::LoadReviewConflicts(tips))) =
            answer.commands.last()
        else {
            return Err(format!("not asked for: {:?}", answer.commands));
        };
        assert_eq!(tips.base, "tip");
        let found = |files| {
            Event::Review(ReviewEvent::ReviewConflictsLoaded {
                tips: tips.clone(),
                files,
            })
        };
        let conflicting = |answer: &Answer| match &answer.events[..] {
            [.., BridgeEvent::CommitFilesLoaded { files }] => Ok(files.conflicting_paths.clone()),
            events => Err(format!("no files: {events:?}")),
        };
        let answer = answer_event(files_listed(Ok(vec![file("a.rs"), file("b.rs")])), &state);
        assert!(conflicting(&answer)?.is_empty());
        let answer = answer_event(found(Ok(BTreeSet::from(["a.rs".into()]))), &state);
        assert_eq!(conflicting(&answer)?, ["a.rs"]);

        let again = answer_event(listed(Some(true), "head"), &state);
        assert!(again.commands.is_empty(), "they are known");
        assert_eq!(again.events.len(), 1, "only the list");
        let answer = answer_event(listed(Some(false), "head"), &state);
        assert!(conflicting(&answer)?.is_empty(), "they are resolved");
        let failed = answer_event(found(Err("offline".into())), &state);
        assert!(matches!(
            &failed.events[0],
            BridgeEvent::Failed { of: None, message } if message == "offline"
        ));
        Ok(())
    }

    #[test]
    fn loads_an_open_pull_request_again_once_its_commits_change() {
        let state = state_reviewing();
        assert!(
            answer_event(listed(Some(false), "head"), &state)
                .commands
                .is_empty()
        );
        let answer = answer_event(listed(Some(false), "newer"), &state);
        assert!(matches!(
            &answer.commands[..],
            [
                Command::Review(ReviewCommand::FetchReviewCommits { commits, base_tip: None }),
                Command::Review(ReviewCommand::LoadReviewThreads(pull_request)),
                Command::Review(ReviewCommand::LoadViewedFiles(_)),
            ] if commits.head == "newer" && pull_request.head == "newer"
        ));
    }

    #[test]
    fn asks_a_few_times_which_pull_requests_conflict_while_that_is_unknown() {
        let state = state_reviewing();
        let rechecks = |conflicts| answer_event(listed(conflicts, "head"), &state).rechecks;
        lock(&state).rechecks.renew();
        assert_eq!([None; 4].map(rechecks), [true, true, true, false]);
        lock(&state).rechecks.renew();
        assert_eq!([None, Some(false)].map(rechecks), [true, false]);
    }

    #[test]
    fn offers_to_stack_a_pull_request_and_makes_only_what_it_offered() -> Result<(), String> {
        let state = Mutex::new(BridgeState::new(Forges::none(), true));
        let pull_request = review().pull_request;
        let member = |number| StackMember {
            number,
            title: format!("Part {number}"),
        };
        let link = StackLink {
            on: Some(StackTop {
                stack: 1,
                pull_request: 5,
                position: 2,
            }),
            base: "main".into(),
            pull_requests: vec![member(6), member(7)],
        };
        let loaded = |link| {
            Event::Review(ReviewEvent::StackLinkLoaded {
                pull_request: Box::new(pull_request.clone()),
                link,
            })
        };
        let offered = answer_event(loaded(Ok(link.clone())), &state).events;
        let [BridgeEvent::ChangesOffered { id: 0, offers, .. }] = &offered[..] else {
            return Err(format!("not offered: {offered:?}"));
        };
        assert_eq!(
            offers[0].question,
            Some(Question {
                title: "Add 2 pull requests to the stack of #5 into main".into(),
                detail: "3. #6 Part 6\n4. #7 Part 7  ← selected\n\n\
                         Merging one will also merge those that it builds on."
                    .into(),
                verb: "stack".into(),
                message: None,
            })
        );
        assert!(lock(&state).make_change(0, 1, None).is_err());
        assert!(lock(&state).make_change(1, 0, None).is_err());
        let Command::Review(ReviewCommand::Submit(request)) =
            lock(&state).make_change(0, 0, None)?
        else {
            return Err("not sent".into());
        };
        assert_eq!(request.change, ReviewChange::LinkStack(link));

        let answer = answer_event(
            Event::Review(ReviewEvent::Reviewed {
                request,
                result: Ok(()),
            }),
            &state,
        );
        assert!(matches!(
            &answer.events[..],
            [BridgeEvent::ReviewChanged { done: Some(done), failure: None }]
                if done == "Added #6 and #7 to the stack of #5"
        ));
        assert!(
            matches!(
                answer.commands[..],
                [Command::Review(ReviewCommand::LoadReviews)]
            ),
            "it isn't open, so only the list may have changed"
        );
        let refused = answer_event(loaded(Err("It is alone".into())), &state).events;
        assert!(matches!(
            &refused[..],
            [BridgeEvent::Failed { of: Some(FailureOf::Offering { pull_request }), message }]
                if pull_request == "PR" && message == "It is alone"
        ));
        Ok(())
    }

    fn merge(method: MergeMethod) -> Merge {
        Merge {
            method,
            base: "main".into(),
            base_merged: None,
            message: None,
            stack: None,
            when_ready: false,
        }
    }

    fn merges_loaded(merges: Result<MergeOffer, String>) -> Event {
        Event::Review(ReviewEvent::MergesLoaded {
            pull_request: Box::new(review().pull_request),
            merges,
        })
    }

    #[test]
    fn offers_the_ways_to_merge_with_the_message_to_edit() -> Result<(), String> {
        let state = state_reviewing();
        answer_event(listed(Some(false), "head"), &state);
        let into_merged = |method| Merge {
            base_merged: Some(MergedBase {
                number: 6,
                into: "release".into(),
            }),
            ..merge(method)
        };
        let ways = vec![
            Merge {
                message: Some(MergeMessage {
                    headline: "Topic (#7)".into(),
                    body: "- one\n- two".into(),
                }),
                ..into_merged(MergeMethod::Squash)
            },
            into_merged(MergeMethod::Rebase),
        ];
        let answer = answer_event(merges_loaded(Ok(MergeOffer::Ways(ways))), &state);
        let [BridgeEvent::ChangesOffered { title, offers, .. }] = &answer.events[..] else {
            return Err(format!("not offered: {:?}", answer.events));
        };
        assert_eq!(
            title,
            "Merge #7 into main (the branch of #6, already merged)"
        );
        let labels: Vec<_> = offers.iter().map(|offer| offer.label.as_str()).collect();
        assert_eq!(
            labels,
            [
                "Change its base to release",
                "Squash and merge",
                "Rebase and merge"
            ]
        );
        assert_eq!(offers[0].question, None);
        let squash = offers[1].question.as_ref().ok_or("nothing to ask")?;
        assert_eq!(
            squash.message.as_deref(),
            Some("Topic (#7)\n\n- one\n- two")
        );
        assert_eq!(squash.detail, "", "the message says enough");
        let make = |index, message: Option<&str>| {
            let change = lock(&state).make_change(0, index, message.map(str::to_owned))?;
            match change {
                Command::Review(ReviewCommand::Submit(request)) => Ok(request.change),
                _ => Err("not sent".to_owned()),
            }
        };
        assert_eq!(make(0, None)?, ReviewChange::ChangeBase("release".into()));
        assert_eq!(
            make(1, Some(" \n")).err().as_deref(),
            Some("The commit needs a message")
        );
        let ReviewChange::Merge(merge) = make(1, Some("Mine\n\nWhy\n"))? else {
            return Err("not merged".into());
        };
        assert_eq!(
            merge.message,
            Some(MergeMessage {
                headline: "Mine".into(),
                body: "Why".into(),
            })
        );
        Ok(())
    }

    #[test]
    fn says_what_merges_with_a_pull_request_and_what_stays_open() -> Result<(), String> {
        let state = state_reviewing();
        let member = |number| StackMember {
            number,
            title: format!("Part {number}"),
        };
        let stacked = Merge {
            stack: Some(Stack {
                below: vec![member(5), member(6)],
                above: vec![member(8)],
            }),
            when_ready: true,
            ..merge(MergeMethod::Squash)
        };
        let question = |merges| match &answer_event(merges_loaded(Ok(merges)), &state).events[..] {
            [BridgeEvent::ChangesOffered { offers, .. }] => {
                offers[0].question.clone().ok_or("nothing to ask")
            }
            _ => Err("not offered"),
        };
        let asked = question(MergeOffer::Ways(vec![stacked]))?;
        assert_eq!(asked.title, "Squash 3 pull requests into main when ready");
        assert_eq!(
            asked.detail,
            "1. #5 Part 5\n2. #6 Part 6\n3. #7 Topic  ← selected\n\n\
             Stays open: #8 Part 8\n\n\
             Each merges by a commit of its own. This waits until they all have the checks and \
             reviews that main requires."
        );
        let asked = question(MergeOffer::TurnOffAutoMerge(AutoMerge {
            covers: vec![6, 7],
            is_stack: true,
        }))?;
        assert_eq!(asked.title, "Turn off auto-merge of #6 and #7");
        Ok(())
    }

    #[test]
    fn waits_for_what_went_into_a_merged_branch_to_go_into_another() {
        let state = state_reviewing();
        let above = |base: &str| {
            let mut pull_request = review().pull_request;
            pull_request.id = "above".into();
            pull_request.summary.number = 8;
            pull_request.base_ref_name = base.into();
            pull_request.based_on = (base == "topic").then_some(7);
            pull_request
        };
        let rechecks = |pull_requests| {
            let loaded = Loaded {
                remote: "origin".into(),
                pull_requests,
            };
            let event = ReviewEvent::ReviewsLoaded(Ok(Fetched::Found(loaded)));
            answer_event(Event::Review(event), &state).rechecks
        };
        rechecks(vec![review().pull_request, above("topic")]);
        let merged = ReviewEvent::Reviewed {
            request: Box::new(ReviewRequest {
                pull_request: review().pull_request,
                change: ReviewChange::Merge(merge(MergeMethod::Merge)),
            }),
            result: Ok(()),
        };
        answer_event(Event::Review(merged), &state);
        assert!(rechecks(vec![above("topic")]));
        assert!(!rechecks(vec![above("main")]));
    }

    #[test]
    fn gives_the_next_file_to_view_until_all_are() -> Result<(), String> {
        let state = state_reviewing();
        answer_event(fetched(), &state);
        answer_event(files_listed(Ok(vec![file("a.rs"), file("b.rs")])), &state);
        let mark =
            |path: &str, goes_on| lock(&state).mark_viewed("PR".into(), path.into(), true, goes_on);
        let next = |event: Option<&BridgeEvent>| match event {
            Some(BridgeEvent::NextToView { path, .. }) => Ok(path.clone()),
            _ => Err("no next file".to_owned()),
        };
        let still_loading = "Which files you have viewed is still being loaded";
        assert_eq!(mark("a.rs", true).err().as_deref(), Some(still_loading));
        let find = |after: Option<&str>| {
            lock(&state).next_to_view("PR".into(), after.map(|path| path.into()))
        };
        assert_eq!(find(None).err().as_deref(), Some(still_loading));

        let unviewed = |path: &str| (path.to_owned(), ViewedState::Unviewed);
        let loaded = ReviewEvent::ViewedFilesLoaded {
            id: "PR".into(),
            viewed: Ok(BTreeMap::from([unviewed("a.rs"), unviewed("b.rs")])),
        };
        answer_event(Event::Review(loaded), &state);
        assert_eq!(next(Some(&find(None)?))?, Some("a.rs".into()));
        assert_eq!(next(Some(&find(Some("a.rs"))?))?, Some("b.rs".into()));
        assert_eq!(next(Some(&find(Some("b.rs"))?))?, Some("a.rs".into()));

        let marked = mark("b.rs", true)?;
        assert_eq!(next(marked.events.last())?, Some("a.rs".into()));
        assert!(matches!(
            marked.commands[..],
            [Command::Review(ReviewCommand::MarkViewed { .. })]
        ));
        let marked = mark("a.rs", false)?;
        assert!(next(marked.events.last()).is_err(), "it wasn't asked for");
        assert_eq!(next(Some(&find(Some("a.rs"))?))?, None);
        Ok(())
    }

    #[test]
    fn says_which_changes_could_not_be_loaded() {
        let state = state_reviewing();
        select(&state, branch());
        let failed = |event| match answer_event(event, &state).events.pop() {
            Some(BridgeEvent::Failed { of, .. }) => of,
            _ => None,
        };
        let of = |of| Some(FailureOf::Changes { of });
        let fetched_none = Event::Review(ReviewEvent::ReviewCommitsFetched {
            commits: review().commits,
            fetched: Err("offline".into()),
        });
        assert_eq!(failed(fetched_none), of(pull_request()));
        answer_event(fetched(), &state);
        assert_eq!(
            failed(files_listed(Err("no such commit".into()))),
            of(pull_request())
        );
        let threads = Event::Review(ReviewEvent::ReviewThreadsLoaded {
            id: "PR".into(),
            threads: Err("offline".into()),
        });
        assert_eq!(failed(threads), of(pull_request()));
        let compared = Event::BranchCompared {
            branch: "topic".into(),
            result: Err("no such branch".into()),
        };
        assert_eq!(failed(compared), of(branch()));
    }

    #[test]
    fn shows_a_commits_line_counts_only_with_its_own_files() -> Result<(), String> {
        let state = Mutex::new(BridgeState::new(Forges::none(), false));
        select(&state, commit("head"));
        let counts = BTreeMap::from([(
            "a.rs".into(),
            Some(LineCounts {
                added: 1,
                deleted: 0,
            }),
        )]);
        answer_event(
            Event::CommitLineCountsLoaded {
                hash: "head".into(),
                result: Ok(counts),
            },
            &state,
        );
        let has_counts = |event| match &answer_event(event, &state).events[..] {
            [BridgeEvent::CommitFilesLoaded { files }] => {
                Ok(files.rows.iter().any(|row| row.line_counts.is_some()))
            }
            _ => Err("no files".to_owned()),
        };
        assert!(has_counts(Event::CommitFilesLoaded {
            id: 0,
            hash: "head".into(),
            result: Ok(CommitChanges {
                parent: Some("start".into()),
                files: vec![file("a.rs")],
                versions: BTreeMap::new(),
            }),
        })?);

        lock(&state).open.insert(pull_request(), reviewing());
        answer_event(fetched(), &state);
        assert!(!has_counts(Event::Review(
            ReviewEvent::ReviewFilesLoaded {
                range: (Some("start".into()), "head".into()),
                files: Ok(vec![file("a.rs")]),
            }
        ))?);
        Ok(())
    }

    #[test]
    fn loads_the_threads_again_when_a_comment_couldnt_be_deleted() {
        let state = state_reviewing();
        answer_event(crate::tests::refreshed("main", Vec::new()), &state);
        let answer = answer_event(
            Event::Review(ReviewEvent::CommentDeleted {
                id: "PR".into(),
                result: Err("it is gone".into()),
            }),
            &state,
        );
        assert!(matches!(
            answer.commands[..],
            [
                Command::Review(ReviewCommand::LoadReviewThreads(_)),
                Command::Review(ReviewCommand::LoadReviews)
            ]
        ));
    }

    #[test]
    fn drops_what_is_left_of_an_earlier_render_of_the_same_diff() {
        let state = state_reviewing();
        let shown = review_rendering();
        let request = shown.diff.request.clone();
        let rendering = Rendering {
            id: 2,
            of: Some(pull_request()),
            diff: ShownDiff::new(request.clone(), None),
        };
        lock(&state).diffs.insert(0, rendering);
        let rendered = |id| Event::Rendered {
            slot: 0,
            id,
            request: request.clone(),
            update: Ok(Update {
                from: 0,
                rows: vec!["row".into()],
                images: Vec::new(),
                done: true,
            }),
        };
        assert!(answer_event(rendered(1), &state).events.is_empty());
        assert!(matches!(
            &answer_event(rendered(2), &state).events[..],
            [BridgeEvent::Rendered { update }] if update.id == 2 && update.rows.len() == 1
        ));
    }

    #[test]
    fn keeps_several_pull_requests_and_diffs_apart() -> Result<(), String> {
        let state = state_reviewing();
        let another = ChangesOf::PullRequest {
            id: "another".into(),
        };
        let mut other = review();
        other.pull_request.id = "another".into();
        other.pull_request.head = "elsewhere".into();
        other.commits.head = "elsewhere".into();
        let other = OpenChanges {
            review: Some(other),
            ..OpenChanges::default()
        };
        lock(&state).open.insert(another.clone(), other);

        let answer = answer_event(fetched(), &state);
        assert!(matches!(
            &answer.events[..],
            [BridgeEvent::PullRequestReady { id, .. }] if id == "PR"
        ));
        for (slot, of) in [(0, pull_request()), (1, another), (2, pull_request())] {
            let rendering = Rendering {
                id: slot + 10,
                of: Some(of),
                ..review_rendering()
            };
            lock(&state).diffs.insert(slot, rendering);
        }
        let threads = review().threads.ok_or("no threads")?;
        let loaded = Event::Review(ReviewEvent::ReviewThreadsLoaded {
            id: "PR".into(),
            threads: Ok(threads),
        });
        let [BridgeEvent::ThreadsLoaded { rows, .. }] = &answer_event(loaded, &state).events[..]
        else {
            return Err("no threads".into());
        };
        let diffs: Vec<_> = rows.iter().map(|rows| rows.diff).collect();
        assert_eq!(diffs, [10, 12]);
        assert!(rows.iter().all(|rows| rows.rows.len() == 2));
        Ok(())
    }
}
