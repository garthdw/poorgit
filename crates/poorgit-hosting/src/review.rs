//! Reviewing a repository's open pull requests on GitHub. Comments are collected in a pending
//! review, which only its author sees until it is submitted.

use anyhow::{Context as _, Result, bail, ensure};
use serde::Deserialize;

use crate::HostedRepo;
use crate::github::{self, DiffLine, Gh, Login, NODE_FIELDS, PullRequest};

/// An open pull request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reviewable {
    pub repo: HostedRepo,
    /// GitHub's node ID.
    pub id: String,
    pub pull_request: PullRequest,
    /// Empty once the account is deleted.
    pub author: String,
    /// Its description, as Markdown.
    pub body: String,
    /// The tip of the branch it goes into.
    pub base: String,
    pub head: String,
    /// How many comments the user's pending review of it has.
    pub pending: usize,
}

/// Where in a pull request's diff a comment goes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Place {
    pub path: String,
    /// The first and last line it is on, or none for the file.
    pub lines: Option<(DiffLine, DiffLine)>,
}

/// The comments on a pull request.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Threads {
    /// The commit whose lines they are on.
    pub head: String,
    pub threads: Vec<Thread>,
    /// The oldest first.
    pub remarks: Vec<Remark>,
}

/// A comment on a pull request as a whole, or a review of it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Remark {
    /// Empty once the account is deleted.
    pub author: String,
    /// When it was written, in seconds since the Unix epoch.
    pub created: i64,
    /// Markdown.
    pub body: String,
    pub kind: RemarkKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum RemarkKind {
    #[serde(skip)]
    Comment,
    Commented,
    Approved,
    ChangesRequested,
    Dismissed,
}

/// A comment and the replies to it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Thread {
    /// GitHub's node ID.
    pub id: String,
    pub place: Place,
    /// Whether commits since changed its lines, so that `place` is where they were.
    pub is_outdated: bool,
    /// The hunk it was written on, down to its last line; empty for one on a file.
    pub code: String,
    pub is_resolved: bool,
    /// The oldest first.
    pub comments: Vec<Comment>,
}

impl Thread {
    pub fn state(&self) -> ThreadState {
        if self.comments.iter().any(|comment| comment.is_pending) {
            ThreadState::Pending
        } else if self.is_resolved {
            ThreadState::Resolved
        } else {
            ThreadState::Open
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Comment {
    /// GitHub's node ID.
    pub id: String,
    /// Empty once the account is deleted.
    pub author: String,
    /// When it was written, in seconds since the Unix epoch.
    pub created: i64,
    /// Markdown.
    pub body: String,
    /// Whether it is in the user's pending review.
    pub is_pending: bool,
}

/// Ordered by which matters most where several are on a line.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum ThreadState {
    Resolved,
    Open,
    /// With a comment in the user's pending review.
    Pending,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    Comment,
    Approve,
    RequestChanges,
}

#[derive(Deserialize)]
struct Found {
    repository: Repository,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Repository {
    pull_requests: Nodes<Node>,
}

#[derive(Deserialize)]
struct Nodes<T> {
    nodes: Vec<T>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Node {
    #[serde(flatten)]
    pull_request: github::Node,
    id: String,
    body: String,
    base_ref_oid: String,
    head_ref_oid: String,
    author: Option<Login>,
    reviews: Nodes<PendingReview>,
}

#[derive(Deserialize)]
struct PendingReview {
    comments: Count,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Count {
    total_count: usize,
}

#[derive(Deserialize)]
struct Id {
    id: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ThreadNode {
    id: String,
    path: String,
    /// None where later commits changed the lines.
    line: Option<u32>,
    start_line: Option<u32>,
    original_line: Option<u32>,
    original_start_line: Option<u32>,
    diff_side: Side,
    /// None for a thread on one line.
    start_diff_side: Option<Side>,
    subject_type: Subject,
    is_resolved: bool,
    first: Nodes<Hunk>,
    comments: Nodes<CommentNode>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Hunk {
    diff_hunk: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RemarkNode {
    author: Option<Login>,
    created_at: jiff::Timestamp,
    body: String,
    /// A review's.
    state: Option<RemarkKind>,
}

impl From<RemarkNode> for Remark {
    fn from(node: RemarkNode) -> Self {
        Self {
            author: login(node.author),
            created: node.created_at.as_second(),
            body: node.body,
            kind: node.state.unwrap_or(RemarkKind::Comment),
        }
    }
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
enum Side {
    Left,
    Right,
}

impl Side {
    fn line(self, line: u32) -> DiffLine {
        match self {
            Side::Left => DiffLine::Old(line),
            Side::Right => DiffLine::New(line),
        }
    }
}

#[derive(PartialEq, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
enum Subject {
    Line,
    File,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CommentNode {
    id: String,
    author: Option<Login>,
    created_at: jiff::Timestamp,
    body: String,
    state: CommentState,
}

impl From<CommentNode> for Comment {
    fn from(node: CommentNode) -> Self {
        Self {
            id: node.id,
            author: login(node.author),
            created: node.created_at.as_second(),
            body: node.body,
            is_pending: node.state == CommentState::Pending,
        }
    }
}

/// The name of an account, or nothing once it is deleted.
fn login(account: Option<Login>) -> String {
    account.map_or_else(String::new, |account| account.login)
}

#[derive(PartialEq, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
enum CommentState {
    Pending,
    Submitted,
}

impl From<ThreadNode> for Thread {
    fn from(node: ThreadNode) -> Self {
        let is_outdated = node.subject_type == Subject::Line && node.line.is_none();
        let (first, last) = if is_outdated {
            (node.original_start_line, node.original_line)
        } else {
            (node.start_line, node.line)
        };
        let lines = last.map(|last| {
            let last = node.diff_side.line(last);
            let first = first
                .zip(node.start_diff_side)
                .map_or(last, |(line, side)| side.line(line));
            (first, last)
        });
        let hunk = node.first.nodes.into_iter().next();
        Self {
            id: node.id,
            place: Place {
                path: node.path,
                lines: lines.filter(|_| node.subject_type == Subject::Line),
            },
            is_outdated,
            code: hunk.map_or_else(String::new, |hunk| hunk.diff_hunk),
            is_resolved: node.is_resolved,
            comments: node.comments.nodes.into_iter().map(Into::into).collect(),
        }
    }
}

impl Gh {
    /// The open pull requests into `repo`, the last updated first, as many as 50.
    pub fn reviewable(&self, repo: &HostedRepo) -> Result<Vec<Reviewable>> {
        let found: Found = self.graphql(
            &repo.web_domain,
            &format!(
                "query($owner: String!, $repo: String!) {{
  repository(owner: $owner, name: $repo) {{
    pullRequests(first: 50, states: OPEN, orderBy: {{field: UPDATED_AT, direction: DESC}}) {{
      nodes {{
        {NODE_FIELDS} id body baseRefOid headRefOid author {{ login }}
        reviews(first: 1, states: PENDING) {{ nodes {{ comments {{ totalCount }} }} }}
      }}
    }}
  }}
}}"
            ),
            &[("owner", &repo.owner), ("repo", &repo.name)],
        )?;
        let nodes = found.repository.pull_requests.nodes.into_iter();
        Ok(nodes
            .map(|node| Reviewable {
                repo: repo.clone(),
                id: node.id,
                pull_request: node.pull_request.into(),
                author: login(node.author),
                body: node.body,
                base: node.base_ref_oid,
                head: node.head_ref_oid,
                pending: node
                    .reviews
                    .nodes
                    .first()
                    .map_or(0, |review| review.comments.total_count),
            })
            .collect())
    }

    /// The newest 100 threads of `pull_request`, each with its first 100 comments, and its newest
    /// 100 comments and reviews.
    pub fn threads(&self, pull_request: &Reviewable) -> Result<Threads> {
        #[derive(Deserialize)]
        struct Data {
            node: Node,
        }
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Node {
            head_ref_oid: String,
            review_threads: Nodes<ThreadNode>,
            comments: Nodes<RemarkNode>,
            reviews: Nodes<RemarkNode>,
        }
        let Data { node } = self.graphql(
            &pull_request.repo.web_domain,
            "query($id: ID!) {
  node(id: $id) { ... on PullRequest {
    headRefOid
    reviewThreads(last: 100) { nodes {
      id path line startLine originalLine originalStartLine diffSide startDiffSide
      subjectType isResolved first: comments(first: 1) { nodes { diffHunk } }
      comments(first: 100) { nodes { id author { login } createdAt body state } }
    } }
    comments(last: 100) { nodes { author { login } createdAt body } }
    reviews(last: 100, states: [COMMENTED, APPROVED, CHANGES_REQUESTED, DISMISSED]) {
      nodes { author { login } createdAt: submittedAt body state }
    }
  } }
}",
            &[("id", &pull_request.id)],
        )?;
        let remarks = node.comments.nodes.into_iter().chain(node.reviews.nodes);
        let mut remarks: Vec<Remark> = remarks
            .map(Into::into)
            // Each review of comments alone, replies included, has an empty one.
            .filter(|it: &Remark| it.kind != RemarkKind::Commented || !it.body.is_empty())
            .collect();
        remarks.sort_by_key(|remark| remark.created);
        let threads = node.review_threads.nodes.into_iter();
        Ok(Threads {
            head: node.head_ref_oid,
            threads: threads.map(Into::into).collect(),
            remarks,
        })
    }

    /// Deletes comment `id` of the user's pending review, which GitHub deletes with its last one.
    pub fn delete_pending_comment(&self, repo: &HostedRepo, id: &str) -> Result<()> {
        #[derive(Deserialize)]
        struct Data {
            node: Option<Node>,
        }
        #[derive(Deserialize)]
        struct Node {
            state: CommentState,
        }
        let data: Data = self.graphql(
            &repo.web_domain,
            "query($id: ID!) { node(id: $id) { ... on PullRequestReviewComment { state } } }",
            &[("id", id)],
        )?;
        let comment = data.node.context("The comment is already gone")?;
        // It may have been submitted elsewhere since, so that others have seen it.
        ensure!(
            comment.state == CommentState::Pending,
            "The comment has been submitted, so it is no longer pending"
        );
        self.graphql::<serde_json::Value>(
            &repo.web_domain,
            "mutation($id: ID!) {
  deletePullRequestReviewComment(input: {id: $id}) { clientMutationId }
}",
            &[("id", id)],
        )?;
        Ok(())
    }

    /// Adds a comment at `place` to the user's pending review of `pull_request`.
    pub fn comment(&self, pull_request: &Reviewable, place: &Place, body: &str) -> Result<()> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Data {
            add_pull_request_review_thread: Added,
        }
        #[derive(Deserialize)]
        struct Added {
            thread: Option<Id>,
        }
        let at = match place.lines {
            None => "subjectType: FILE".to_owned(),
            Some((first, last)) => {
                let (line, side) = line_and_side(last);
                let start = if first == last {
                    String::new()
                } else {
                    let (line, side) = line_and_side(first);
                    format!(", startLine: {line}, startSide: {side}")
                };
                format!("line: {line}, side: {side}{start}")
            }
        };
        let mutation = format!(
            "mutation($review: ID!, $path: String!, $body: String!) {{
  addPullRequestReviewThread(input: {{
    pullRequestReviewId: $review, path: $path, body: $body, {at}
  }}) {{ thread {{ id }} }}
}}"
        );
        self.in_pending_review(pull_request, |review| {
            let data: Data = self.graphql(
                &pull_request.repo.web_domain,
                &mutation,
                &[("review", review), ("path", &place.path), ("body", body)],
            )?;
            // GitHub reports no error for lines it doesn't show, only that it made no thread.
            ensure!(
                data.add_pull_request_review_thread.thread.is_some(),
                "GitHub only takes comments on changed lines and the 3 lines around them"
            );
            Ok(())
        })
    }

    /// Adds a reply to thread `id` to the user's pending review of `pull_request`.
    pub fn reply(&self, pull_request: &Reviewable, id: &str, body: &str) -> Result<()> {
        self.in_pending_review(pull_request, |review| {
            self.graphql::<serde_json::Value>(
                &pull_request.repo.web_domain,
                "mutation($review: ID!, $thread: ID!, $body: String!) {
  addPullRequestReviewThreadReply(input: {
    pullRequestReviewId: $review, pullRequestReviewThreadId: $thread, body: $body
  }) { clientMutationId }
}",
                &[("review", review), ("thread", id), ("body", body)],
            )?;
            Ok(())
        })
    }

    /// Submits the user's pending review of `pull_request` with `verdict` and, unless it is
    /// empty, `summary`.
    pub fn submit_review(
        &self,
        pull_request: &Reviewable,
        verdict: Verdict,
        summary: &str,
    ) -> Result<()> {
        let event = match verdict {
            Verdict::Comment => "COMMENT",
            Verdict::Approve => "APPROVE",
            Verdict::RequestChanges => "REQUEST_CHANGES",
        };
        // An empty one would replace a summary begun on GitHub.
        let (declaration, body) = match summary {
            "" => ("", ""),
            _ => (", $body: String!", ", body: $body"),
        };
        let mutation = format!(
            "mutation($review: ID!{declaration}) {{
  submitPullRequestReview(input: {{pullRequestReviewId: $review, event: {event}{body}}}) {{
    clientMutationId
  }}
}}"
        );
        self.in_pending_review(pull_request, |review| {
            let mut variables = vec![("review", review)];
            variables.extend((!summary.is_empty()).then_some(("body", summary)));
            self.graphql::<serde_json::Value>(
                &pull_request.repo.web_domain,
                &mutation,
                &variables,
            )?;
            Ok(())
        })
    }

    /// Does `act` in the user's pending review of `pull_request`, of which GitHub allows one,
    /// starting it if there is none. One started for an `act` that GitHub refuses is deleted.
    /// Fails if the pull request isn't at the commit whose diff the user sees.
    fn in_pending_review(
        &self,
        pull_request: &Reviewable,
        act: impl FnOnce(&str) -> Result<()>,
    ) -> Result<()> {
        #[derive(Deserialize)]
        struct Data {
            node: Node,
        }
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Node {
            head_ref_oid: String,
            reviews: Nodes<Id>,
        }
        let host = &pull_request.repo.web_domain;
        let Data { node } = self.graphql(
            host,
            "query($id: ID!) {
  node(id: $id) { ... on PullRequest {
    headRefOid
    reviews(first: 1, states: PENDING) { nodes { id } }
  } }
}",
            &[("id", &pull_request.id)],
        )?;
        if node.head_ref_oid != pull_request.head {
            bail!(
                "#{} has new commits. Refresh to see them",
                pull_request.pull_request.number
            );
        }
        if let Some(Id { id }) = node.reviews.nodes.first() {
            return act(id);
        }
        let started = self.start_review(pull_request)?;
        act(&started).map_err(|refused| match self.delete_empty_review(host, &started) {
            Ok(()) => refused,
            Err(error) => refused.context(format!("an empty review was left behind: {error:#}")),
        })
    }

    fn start_review(&self, pull_request: &Reviewable) -> Result<String> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Data {
            add_pull_request_review: Added,
        }
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Added {
            pull_request_review: Id,
        }
        let data: Data = self.graphql(
            &pull_request.repo.web_domain,
            "mutation($id: ID!, $head: GitObjectID!) {
  addPullRequestReview(input: {pullRequestId: $id, commitOID: $head}) {
    pullRequestReview { id }
  }
}",
            &[("id", &pull_request.id), ("head", &pull_request.head)],
        )?;
        Ok(data.add_pull_request_review.pull_request_review.id)
    }

    /// Deletes pending review `id` unless something was added to it, as a request that timed out
    /// here may have done.
    fn delete_empty_review(&self, host: &str, id: &str) -> Result<()> {
        #[derive(Deserialize)]
        struct Data {
            node: Option<Node>,
        }
        #[derive(Deserialize)]
        struct Node {
            state: String,
            body: String,
            comments: Count,
        }
        let data: Data = self.graphql(
            host,
            "query($id: ID!) {
  node(id: $id) { ... on PullRequestReview { state body comments { totalCount } } }
}",
            &[("id", id)],
        )?;
        let is_empty = data.node.is_some_and(|review| {
            review.state == "PENDING" && review.body.is_empty() && review.comments.total_count == 0
        });
        if is_empty {
            self.graphql::<serde_json::Value>(
                host,
                "mutation($id: ID!) {
  deletePullRequestReview(input: {pullRequestReviewId: $id}) { clientMutationId }
}",
                &[("id", id)],
            )?;
        }
        Ok(())
    }
}

fn line_and_side(line: DiffLine) -> (u32, &'static str) {
    match line {
        DiffLine::New(line) => (line, "RIGHT"),
        DiffLine::Old(line) => (line, "LEFT"),
    }
}

#[cfg(all(test, unix))]
mod tests {
    use std::collections::BTreeMap;
    use std::path::Path;

    use pretty_assertions::assert_eq;

    use super::*;
    use crate::github::{Checks, State, fake_gh};

    #[test]
    fn lists_the_open_pull_requests() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let gh = fake_gh(
            dir.path(),
            r#"cat <<'JSON'
{"data": {"repository": {"pullRequests": {"nodes": [
  {"id": "PR_2", "number": 2, "title": "Add feature", "headRefName": "feature",
   "state": "OPEN", "isDraft": false, "url": "https://github.com/me/repo/pull/2",
   "headRef": {"target": {"statusCheckRollup": {"state": "SUCCESS"}}},
   "headRepositoryOwner": {"login": "contributor"},
   "body": "Adds it.", "baseRefOid": "base", "headRefOid": "head",
   "author": {"login": "contributor"},
   "reviews": {"nodes": [{"comments": {"totalCount": 3}}]}},
  {"id": "PR_1", "number": 1, "title": "Draft", "headRefName": "draft",
   "state": "OPEN", "isDraft": true, "url": "https://github.com/me/repo/pull/1",
   "headRef": null, "headRepositoryOwner": null,
   "body": "", "baseRefOid": "base", "headRefOid": "other", "author": null,
   "reviews": {"nodes": []}}
]}}}}
JSON"#,
        )?;
        let repo = HostedRepo::of_remote("git@github.com:me/repo.git", &BTreeMap::new())?;
        let add_feature = Reviewable {
            repo: repo.clone(),
            id: "PR_2".into(),
            pull_request: PullRequest {
                head_ref_name: "feature".into(),
                head_owner: "contributor".into(),
                number: 2,
                title: "Add feature".into(),
                state: State::Open,
                checks: Some(Checks::Success),
                url: "https://github.com/me/repo/pull/2".into(),
            },
            author: "contributor".into(),
            body: "Adds it.".into(),
            base: "base".into(),
            head: "head".into(),
            pending: 3,
        };
        let draft = Reviewable {
            id: "PR_1".into(),
            pull_request: PullRequest {
                head_ref_name: "draft".into(),
                head_owner: String::new(),
                number: 1,
                title: "Draft".into(),
                state: State::Draft,
                checks: None,
                url: "https://github.com/me/repo/pull/1".into(),
            },
            author: String::new(),
            body: String::new(),
            head: "other".into(),
            pending: 0,
            ..add_feature.clone()
        };
        assert_eq!(gh.reviewable(&repo)?, [add_feature, draft]);
        Ok(())
    }

    fn reviewed() -> Result<Reviewable> {
        Ok(Reviewable {
            repo: HostedRepo::of_remote("git@github.com:me/repo.git", &BTreeMap::new())?,
            id: "PR_2".into(),
            pull_request: PullRequest {
                head_ref_name: "feature".into(),
                head_owner: "contributor".into(),
                number: 2,
                title: "Add feature".into(),
                state: State::Open,
                checks: None,
                url: "https://github.com/me/repo/pull/2".into(),
            },
            author: "contributor".into(),
            body: String::new(),
            base: "base".into(),
            head: "head".into(),
            pending: 0,
        })
    }

    /// A `gh` that logs its requests, for a pull request at commit `head` with `reviews` pending.
    /// It answers a comment with `thread`, after which a review has `comments` of them.
    fn reviewing_gh(
        dir: &Path,
        head: &str,
        reviews: &str,
        thread: &str,
        comments: usize,
    ) -> Result<Gh> {
        let script = r#"echo "$*" | tr '\n' ' ' | tr -s ' ' >> 'LOG'
echo >> 'LOG'
case "$*" in
  *addPullRequestReviewThread*) echo '{"data": {"addPullRequestReviewThread": {"thread": THREAD}}}' ;;
  *addPullRequestReview*) echo '{"data": {"addPullRequestReview": {"pullRequestReview": {"id": "new"}}}}' ;;
  *'on PullRequestReview '*)
    echo '{"data": {"node": {"state": "PENDING", "body": "", "comments": {"totalCount": COMMENTS}}}}' ;;
  *'on PullRequest '*)
    echo '{"data": {"node": {"headRefOid": "HEAD", "reviews": {"nodes": [REVIEWS]}}}}' ;;
  *) echo '{"data": {}}' ;;
esac"#;
        let script = script
            .replace("LOG", &dir.join("log").display().to_string())
            .replace("THREAD", thread)
            .replace("COMMENTS", &comments.to_string())
            .replace("HEAD", head)
            .replace("REVIEWS", reviews);
        fake_gh(dir, &script)
    }

    /// What `reviewing_gh` was asked to change, each by its input and variables.
    fn changes(dir: &Path) -> Result<Vec<String>> {
        let log = std::fs::read_to_string(dir.join("log"))?;
        Ok(log
            .lines()
            .filter_map(|request| {
                let (_, change) = request.split_once("mutation(")?;
                let (_, change) = change.split_once(") { ")?;
                let (change, variables) = change.split_once("})")?;
                let variables = variables.split_once(" -f ")?.1.trim();
                Some(format!("{change}}}) {variables}"))
            })
            .collect())
    }

    const PENDING: &str = r#"{"id": "pending"}"#;
    const THREAD: &str = r#"{"id": "thread"}"#;

    fn place(lines: Option<(DiffLine, DiffLine)>) -> Place {
        Place {
            path: "a.rs".into(),
            lines,
        }
    }

    #[test]
    fn comments_in_the_pending_review() -> Result<()> {
        use DiffLine::{New, Old};
        for (lines, at) in [
            (None, "subjectType: FILE"),
            (Some((New(9), New(9))), "line: 9, side: RIGHT"),
            (
                Some((Old(8), New(9))),
                "line: 9, side: RIGHT, startLine: 8, startSide: LEFT",
            ),
        ] {
            let dir = tempfile::tempdir()?;
            let gh = reviewing_gh(dir.path(), "head", PENDING, THREAD, 1)?;
            gh.comment(&reviewed()?, &place(lines), "Why?")?;
            assert_eq!(
                changes(dir.path())?,
                [format!(
                    "addPullRequestReviewThread(input: {{ pullRequestReviewId: $review, path: \
                     $path, body: $body, {at} }}) review=pending -f path=a.rs -f body=Why?"
                )]
            );
        }
        Ok(())
    }

    #[test]
    fn starts_a_review_to_comment_in_and_deletes_it_if_the_comment_is_refused() -> Result<()> {
        let start = "addPullRequestReview(input: {pullRequestId: $id, commitOID: $head}) id=PR_2 \
                     -f head=head";
        let comment = "addPullRequestReviewThread(input: { pullRequestReviewId: $review, path: \
                       $path, body: $body, subjectType: FILE }) review=new -f path=a.rs -f \
                       body=Why?";
        let delete = "deletePullRequestReview(input: {pullRequestReviewId: $id}) id=new";
        for (thread, comments, expected) in [
            (THREAD, 1, &[start, comment][..]),
            ("null", 0, &[start, comment, delete]),
            ("null", 1, &[start, comment]),
        ] {
            let dir = tempfile::tempdir()?;
            let gh = reviewing_gh(dir.path(), "head", "", thread, comments)?;
            let result = gh.comment(&reviewed()?, &place(None), "Why?");
            assert_eq!(
                result.map_err(|error| error.to_string()).err().as_deref(),
                (thread == "null").then_some(
                    "GitHub only takes comments on changed lines and the 3 lines around them"
                )
            );
            assert_eq!(changes(dir.path())?, expected, "{thread} {comments}");
        }
        Ok(())
    }

    #[test]
    fn replies_in_the_pending_review() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let gh = reviewing_gh(dir.path(), "head", PENDING, THREAD, 1)?;
        gh.reply(&reviewed()?, "T1", "Because")?;
        assert_eq!(
            changes(dir.path())?,
            [
                "addPullRequestReviewThreadReply(input: { pullRequestReviewId: $review, \
                 pullRequestReviewThreadId: $thread, body: $body }) review=pending -f thread=T1 \
                 -f body=Because"
            ]
        );
        Ok(())
    }

    #[test]
    fn refuses_to_review_a_commit_that_is_no_longer_the_head() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let gh = reviewing_gh(dir.path(), "newer", PENDING, THREAD, 1)?;
        let refused = gh.comment(&reviewed()?, &place(None), "Why?");
        assert_eq!(
            refused.map_err(|error| error.to_string()),
            Err("#2 has new commits. Refresh to see them".into())
        );
        assert_eq!(changes(dir.path())?, [""; 0]);
        Ok(())
    }

    #[test]
    fn submits_the_pending_review_or_one_without_comments() -> Result<()> {
        for (reviews, verdict, summary, expected) in [
            (
                PENDING,
                Verdict::Comment,
                "",
                &[
                    "submitPullRequestReview(input: {pullRequestReviewId: $review, event: COMMENT}) \
                   review=pending",
                ][..],
            ),
            (
                "",
                Verdict::RequestChanges,
                "Not yet",
                &[
                    "addPullRequestReview(input: {pullRequestId: $id, commitOID: $head}) id=PR_2 \
                     -f head=head",
                    "submitPullRequestReview(input: {pullRequestReviewId: $review, event: \
                     REQUEST_CHANGES, body: $body}) review=new -f body=Not yet",
                ],
            ),
        ] {
            let dir = tempfile::tempdir()?;
            let gh = reviewing_gh(dir.path(), "head", reviews, THREAD, 0)?;
            gh.submit_review(&reviewed()?, verdict, summary)?;
            assert_eq!(changes(dir.path())?, expected);
        }
        Ok(())
    }

    #[test]
    fn reads_the_comments() -> Result<()> {
        use DiffLine::{New, Old};
        let dir = tempfile::tempdir()?;
        let gh = fake_gh(
            dir.path(),
            r#"cat <<'JSON'
{"data": {"node": {"headRefOid": "head", "reviewThreads": {"nodes": [
  {"id": "T1", "path": "a", "line": 9, "startLine": 9, "diffSide": "RIGHT", "startDiffSide": null,
   "subjectType": "LINE", "isResolved": false,
   "originalLine": 7, "originalStartLine": null, "first": {"nodes": [{"diffHunk": "@@ T1"}]},
   "comments": {"nodes": [
     {"id": "1", "author": {"login": "me"}, "createdAt": "1970-01-01T00:01:00Z",
      "body": "one line", "state": "PENDING"}]}},
  {"id": "T2", "path": "a", "line": 9, "startLine": 8, "diffSide": "RIGHT", "startDiffSide": "LEFT",
   "subjectType": "LINE", "isResolved": false,
   "originalLine": 7, "originalStartLine": 6, "first": {"nodes": [{"diffHunk": "@@ T2"}]},
   "comments": {"nodes": [
     {"id": "2", "author": {"login": "me"}, "createdAt": "1970-01-01T00:02:00Z",
      "body": "range", "state": "SUBMITTED"},
     {"id": "5", "author": null, "createdAt": "1970-01-01T00:05:00Z",
      "body": "reply", "state": "SUBMITTED"}]}},
  {"id": "T3", "path": "a", "line": null, "startLine": null, "diffSide": "RIGHT", "startDiffSide": null,
   "subjectType": "LINE", "isResolved": false,
   "originalLine": 7, "originalStartLine": null, "first": {"nodes": [{"diffHunk": "@@ T3"}]},
   "comments": {"nodes": [
     {"id": "3", "author": {"login": "me"}, "createdAt": "1970-01-01T00:03:00Z",
      "body": "outdated", "state": "SUBMITTED"}]}},
  {"id": "T4", "path": "b", "line": null, "startLine": null, "diffSide": "RIGHT", "startDiffSide": null,
   "subjectType": "FILE", "isResolved": true,
   "originalLine": 7, "originalStartLine": null, "first": {"nodes": [{"diffHunk": "@@ T4"}]},
   "comments": {"nodes": [
     {"id": "4", "author": {"login": "me"}, "createdAt": "1970-01-01T00:04:00Z",
      "body": "file", "state": "SUBMITTED"}]}}
]},
"comments": {"nodes": [
  {"author": {"login": "me"}, "createdAt": "1970-01-01T00:02:00Z", "body": "talk"}]},
"reviews": {"nodes": [
  {"author": null, "createdAt": "1970-01-01T00:01:00Z", "body": "", "state": "APPROVED"},
  {"author": {"login": "me"}, "createdAt": "1970-01-01T00:03:00Z", "body": "", "state": "COMMENTED"}]}
}}}
JSON"#,
        )?;
        let threads = gh.threads(&reviewed()?)?;
        assert_eq!(threads.head, "head");
        let comment = |id: &str, author: &str, created, body: &str, is_pending| Comment {
            id: id.into(),
            author: author.into(),
            created,
            body: body.into(),
            is_pending,
        };
        let thread = |id: &str, path: &str, lines, is_resolved, comments| Thread {
            is_outdated: id == "T3",
            code: format!("@@ {id}"),
            id: id.into(),
            place: Place {
                path: path.into(),
                lines,
            },
            is_resolved,
            comments,
        };
        assert_eq!(
            threads.threads,
            [
                thread(
                    "T1",
                    "a",
                    Some((New(9), New(9))),
                    false,
                    vec![comment("1", "me", 60, "one line", true)]
                ),
                thread(
                    "T2",
                    "a",
                    Some((Old(8), New(9))),
                    false,
                    vec![
                        comment("2", "me", 120, "range", false),
                        comment("5", "", 300, "reply", false)
                    ]
                ),
                thread(
                    "T3",
                    "a",
                    Some((New(7), New(7))),
                    false,
                    vec![comment("3", "me", 180, "outdated", false)]
                ),
                thread(
                    "T4",
                    "b",
                    None,
                    true,
                    vec![comment("4", "me", 240, "file", false)]
                ),
            ]
        );
        let states: Vec<_> = threads.threads.iter().map(Thread::state).collect();
        assert_eq!(
            states,
            [
                ThreadState::Pending,
                ThreadState::Open,
                ThreadState::Open,
                ThreadState::Resolved
            ]
        );
        let remark = |author: &str, created, body: &str, kind| Remark {
            author: author.into(),
            created,
            body: body.into(),
            kind,
        };
        assert_eq!(
            threads.remarks,
            [
                remark("", 60, "", RemarkKind::Approved),
                remark("me", 120, "talk", RemarkKind::Comment),
            ]
        );
        Ok(())
    }

    #[test]
    fn deletes_a_comment_only_while_it_is_pending() -> Result<()> {
        let repo = reviewed()?.repo;
        for (node, refused) in [
            (r#"{"state": "PENDING"}"#, None),
            (
                r#"{"state": "SUBMITTED"}"#,
                Some("The comment has been submitted, so it is no longer pending"),
            ),
            ("null", Some("The comment is already gone")),
        ] {
            let dir = tempfile::tempdir()?;
            let deleted = dir.path().join("deleted");
            let script = r#"case "$*" in
  *deletePullRequestReviewComment*id=comment*) touch 'DELETED'; echo '{"data": {}}' ;;
  *) echo '{"data": {"node": NODE}}' ;;
esac"#;
            let script = script
                .replace("DELETED", &deleted.display().to_string())
                .replace("NODE", node);
            let gh = fake_gh(dir.path(), &script)?;
            let result = gh.delete_pending_comment(&repo, "comment");
            assert_eq!(
                result.map_err(|error| error.to_string()).err().as_deref(),
                refused
            );
            assert_eq!(deleted.exists(), refused.is_none());
        }
        Ok(())
    }
}
