//! Reviewing a repository's open pull requests on GitHub. Comments are collected in a pending
//! review, which only its author sees until it is submitted.

use anyhow::{Result, bail, ensure};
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
        {NODE_FIELDS} id baseRefOid headRefOid author {{ login }}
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
                author: node.author.map_or_else(String::new, |author| author.login),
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
   "baseRefOid": "base", "headRefOid": "head", "author": {"login": "contributor"},
   "reviews": {"nodes": [{"comments": {"totalCount": 3}}]}},
  {"id": "PR_1", "number": 1, "title": "Draft", "headRefName": "draft",
   "state": "OPEN", "isDraft": true, "url": "https://github.com/me/repo/pull/1",
   "headRef": null, "headRepositoryOwner": null,
   "baseRefOid": "base", "headRefOid": "other", "author": null,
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
}
