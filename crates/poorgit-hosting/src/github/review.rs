//! Reviewing a repository's open pull requests on GitHub. Comments are collected in a pending
//! review, which only its author sees until it is submitted.

use std::collections::{BTreeMap, HashMap};
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result, anyhow, bail, ensure};
use serde::Deserialize;
use serde::de::DeserializeOwned;

use crate::HostedRepo;
use crate::github::{self, Gh, Login, NODE_FIELDS};
use crate::pull_request::{
    AutoMerge, BuildsOn, Comment, DiffLine, Merge, MergeMessage, MergeMethod, MergeOffer,
    MergedBase, Place, Remark, RemarkKind, ReviewChange, ReviewRequest, Reviewable, Stack,
    StackEntry, StackLink, StackMember, Thread, Threads, Verdict, ViewedState,
};

/// How many files to mark in one request, for it to be done well within `Gh::timeout`.
const MARKED_AT_ONCE: usize = 20;
/// GitHub says that a stack may take a few minutes.
const TIME_TO_MERGE: Duration = Duration::from_mins(5);
/// The fields of a `Node` that only a GitHub with stacks has.
const STACK_FIELDS: &str = "stackAutoMergeRequest: autoMergeRequest(includeStack: true) {
          pullRequest { number }
        }
        stack { number baseRefName size } stackEntry { position }";
/// The fields of a `BaseRef`.
const BASE_REF_FIELDS: &str = "target { oid }
      associatedPullRequests(
        first: 1, states: MERGED, orderBy: {field: CREATED_AT, direction: DESC}
      ) { nodes { number baseRefName headRefOid } }";

/// The fields of a `Node`.
fn node_fields(stack_fields: &str) -> String {
    format!(
        "{NODE_FIELDS} id body baseRefName baseRefOid headRefOid mergeable
        baseRef {{ target {{ oid }} }}
        autoMergeRequest {{ pullRequest {{ number }} }} {stack_fields}
        author {{ login }}
        reviews(first: 1, states: PENDING) {{ nodes {{ comments {{ totalCount }} }} }}
        viewerLatestReview {{ state commit {{ oid }} }}"
    )
}

#[derive(Deserialize)]
struct Found {
    repository: Repository,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Repository {
    /// None in an empty repository.
    default_branch_ref: Option<Branch>,
    pull_requests: Nodes<Node>,
}

#[derive(Deserialize)]
struct Branch {
    name: String,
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
    base_ref_name: String,
    base_ref_oid: String,
    /// None once the branch is deleted.
    base_ref: Option<Ref>,
    head_ref_oid: String,
    mergeable: MergeableState,
    auto_merge_request: Option<AutoMergeRequest>,
    stack_auto_merge_request: Option<AutoMergeRequest>,
    stack: Option<ListedStack>,
    stack_entry: Option<Position>,
    author: Option<Login>,
    reviews: Nodes<PendingReview>,
    viewer_latest_review: Option<LatestReview>,
}

impl Node {
    /// It as a pull request into `repo`, but for the one it is based on.
    fn into_reviewable(self, repo: &HostedRepo) -> Reviewable {
        Reviewable {
            repo: repo.clone(),
            id: self.id,
            summary: self.pull_request.into(),
            author: login(self.author),
            body: self.body,
            base_ref_name: self.base_ref_name,
            based_on: None,
            stack: self
                .stack
                .zip(self.stack_entry)
                .map(|(stack, own)| StackEntry {
                    number: stack.number,
                    base: stack.base_ref_name,
                    position: own.position,
                    size: stack.size,
                }),
            base_tip: self
                .base_ref
                .map_or_else(|| self.base_ref_oid.clone(), |base| base.target.oid),
            base: self.base_ref_oid,
            head: self.head_ref_oid,
            conflicts: match self.mergeable {
                MergeableState::Conflicting => Some(true),
                MergeableState::Mergeable => Some(false),
                MergeableState::Unknown => None,
            },
            auto_merge: self.auto_merge_request.is_some()
                || self.stack_auto_merge_request.is_some(),
            pending: self
                .reviews
                .nodes
                .first()
                .map_or(0, |review| review.comments.total_count),
            reviewed: (self.viewer_latest_review)
                .filter(|review| review.state != "PENDING")
                .and_then(|review| Some(review.commit?.oid)),
        }
    }
}

/// The branch that a pull request goes into, and the pull request merged from it last.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct BaseRef {
    target: Target,
    associated_pull_requests: Nodes<MergedFrom>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct MergedFrom {
    number: u64,
    base_ref_name: String,
    head_ref_oid: String,
}

impl BaseRef {
    /// The merged pull request that it was the branch of, if it is as it was then.
    fn merged(self) -> Option<MergedBase> {
        let merged = self.associated_pull_requests.nodes.into_iter().next()?;
        (merged.head_ref_oid == self.target.oid).then_some(MergedBase {
            number: merged.number,
            into: merged.base_ref_name,
        })
    }
}

#[derive(Deserialize)]
struct Ref {
    target: Target,
}

#[derive(Deserialize)]
struct Target {
    oid: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ListedStack {
    number: u64,
    base_ref_name: String,
    size: usize,
}

#[derive(Deserialize)]
struct Position {
    position: usize,
}

#[derive(Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
enum MergeableState {
    Conflicting,
    Mergeable,
    Unknown,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct AutoMergeRequest {
    /// The one it was turned on for: in a stack, those below are covered too.
    pull_request: Numbered,
}

#[derive(Deserialize)]
struct Numbered {
    number: u64,
}

#[derive(Deserialize)]
struct LatestReview {
    state: String,
    /// None once GitHub has lost it, as after a force push.
    commit: Option<Target>,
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

/// The stack that a pull request is in, at `position`.
struct GitHubStack {
    base: String,
    position: usize,
    /// Those not merged yet, the lowest first.
    entries: Vec<Entry>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Entries {
    base_ref_name: String,
    entries: Nodes<Entry>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Entry {
    position: usize,
    pull_request: Stacked,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Stacked {
    number: u64,
    title: String,
    state: String,
    is_draft: bool,
    merge_state_status: String,
    base_ref_name: String,
}

impl Stacked {
    /// Why GitHub blocks merging it for now, if it does. Fails if waiting won't change that it
    /// can't be merged.
    fn blocked(&self) -> Result<Option<String>> {
        ensure!(self.state != "CLOSED", "#{} is closed", self.number);
        blocked(
            self.number,
            &self.base_ref_name,
            self.is_draft,
            &self.merge_state_status,
        )
    }
}

impl GitHubStack {
    fn new(stack: Entries, own: Position) -> Self {
        let mut entries = stack.entries.nodes;
        entries.retain(|it| it.pull_request.state != "MERGED");
        entries.sort_by_key(|it| it.position);
        Self {
            base: stack.base_ref_name,
            position: own.position,
            entries,
        }
    }

    /// Those that merge with `pull_request`, whose stack this is, and why GitHub blocks one of
    /// them for now, if it does. Fails if any can't be merged, with the reason beside each.
    fn merging_with(&self, pull_request: &Reviewable) -> Result<(Stack, Option<String>)> {
        let number = pull_request.summary.number;
        let mut below = Vec::new();
        let mut above = Vec::new();
        let mut first_blocked = None;
        let mut refused = false;
        let mut order = String::new();
        for Entry {
            position,
            pull_request: it,
        } in &self.entries
        {
            let member = StackMember {
                number: it.number,
                title: it.title.clone(),
            };
            if *position > self.position {
                above.extend((it.state == "OPEN").then_some(member));
                continue;
            }
            order.push_str(&format!(
                "\n{}. #{} {}",
                below.len() + 1,
                it.number,
                it.title
            ));
            if *position == self.position {
                continue;
            }
            match it.blocked() {
                Ok(blocked) => first_blocked = first_blocked.or(blocked),
                Err(error) => {
                    refused = true;
                    order.push_str(&format!("\n   {error}"));
                }
            }
            below.push(member);
        }
        ensure!(
            !refused,
            "#{number} merges with those under it in its stack, which can't all be merged:\n{order}"
        );
        let stack = Stack { below, above };
        let blocked = first_blocked
            .map(|why| format!("#{number} merges with those under it in its stack, and {why}"));
        Ok((stack, blocked))
    }

    /// The numbers of those from the lowest up to pull request `number`.
    fn up_to(&self, number: u64) -> Vec<u64> {
        let mut numbers: Vec<_> = self
            .entries
            .iter()
            .map(|it| it.pull_request.number)
            .collect();
        if let Some(index) = numbers.iter().position(|it| *it == number) {
            numbers.truncate(index + 1);
        }
        numbers
    }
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
    pub(super) fn reviewable(&self, repo: &HostedRepo) -> Result<Vec<Reviewable>> {
        let found: Found = self.graphql_of_stacks(
            &repo.web_domain,
            STACK_FIELDS,
            |stack_fields| {
                let fields = node_fields(stack_fields);
                format!(
                    "query($owner: String!, $repo: String!) {{
  repository(owner: $owner, name: $repo) {{
    defaultBranchRef {{ name }}
    pullRequests(first: 50, states: OPEN, orderBy: {{field: UPDATED_AT, direction: DESC}}) {{
      nodes {{
        {fields}
      }}
    }}
  }}
}}"
                )
            },
            &[("owner", &repo.owner), ("repo", &repo.name)],
        )?;
        let default_branch = found.repository.default_branch_ref.map(|it| it.name);
        let nodes = found.repository.pull_requests.nodes.into_iter();
        let mut pull_requests: Vec<_> = nodes.map(|node| node.into_reviewable(repo)).collect();
        let branches: HashMap<_, _> = pull_requests
            .iter()
            .filter(|it| !it.is_from_fork())
            .map(|it| &it.summary)
            // One that brings the default branch into a release isn't what the others wait for.
            .filter(|it| Some(&it.head_ref_name) != default_branch.as_ref())
            .map(|it| (it.head_ref_name.clone(), it.number))
            .collect();
        for pull_request in &mut pull_requests {
            let base = &pull_request.base_ref_name;
            // Only the lowest open one of a stack goes into the branch that the stack does.
            if (pull_request.stack.as_ref()).is_none_or(|stack| stack.base == *base) {
                pull_request.based_on = branches.get(base).copied();
            }
        }
        Ok(pull_requests)
    }

    /// What each of the pull requests `ids` builds on now, however long ago that was updated.
    pub(super) fn builds_on(&self, repo: &HostedRepo, ids: &[String]) -> Result<Vec<BuildsOn>> {
        #[derive(Deserialize)]
        struct Data {
            nodes: Vec<Asked>,
        }
        #[derive(Deserialize)]
        struct Asked {
            #[serde(flatten)]
            node: Node,
            base: Option<Base>,
            repository: Defaults,
        }
        #[derive(Deserialize)]
        struct Base {
            #[serde(flatten)]
            branch: BaseRef,
            open: Nodes<Node>,
        }
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Defaults {
            default_branch_ref: Option<Branch>,
        }
        let variables: Vec<_> = ids.iter().map(|id| ("ids[]", id.as_str())).collect();
        let Data { nodes } = self.graphql_of_stacks(
            &repo.web_domain,
            STACK_FIELDS,
            |stack_fields| {
                let fields = node_fields(stack_fields);
                format!(
                    "query($ids: [ID!]!) {{
  nodes(ids: $ids) {{ ... on PullRequest {{
    {fields}
    repository {{ defaultBranchRef {{ name }} }}
    base: baseRef {{
      {BASE_REF_FIELDS}
      open: associatedPullRequests(first: 10, states: OPEN) {{ nodes {{ {fields} }} }}
    }}
  }} }}
}}"
                )
            },
            &variables,
        )?;
        let builds_on = nodes.into_iter().map(|asked| {
            let pull_request = asked.node.into_reviewable(repo);
            let default_branch = asked.repository.default_branch_ref.map(|it| it.name);
            // One that brings the default branch into a release isn't what the others wait for.
            let base = (asked.base)
                .filter(|_| Some(&pull_request.base_ref_name) != default_branch.as_ref());
            let (open, merged) = base.map_or_else(Default::default, |base| {
                let open = (base.open.nodes.into_iter())
                    .map(|node| node.into_reviewable(repo))
                    .filter(|it| !it.is_from_fork())
                    .collect();
                (open, base.branch.merged())
            });
            BuildsOn {
                pull_request,
                open,
                merged,
            }
        });
        Ok(builds_on.collect())
    }

    /// The answer to the query that `query` makes with `stack_fields`, which ask about stacks, or
    /// without them on an older GitHub Enterprise Server, which has none.
    fn graphql_of_stacks<T: DeserializeOwned>(
        &self,
        host: &str,
        stack_fields: &str,
        query: impl Fn(&str) -> String,
        variables: &[(&str, &str)],
    ) -> Result<T> {
        match self.graphql(host, &query(stack_fields), variables) {
            Err(error) if has_no_stacks(&error) => self.graphql(host, &query(""), variables),
            answer => answer,
        }
    }

    /// The newest 100 threads of `pull_request`, each with its first 100 comments, and its newest
    /// 100 comments and reviews.
    pub(super) fn threads(&self, pull_request: &Reviewable) -> Result<Threads> {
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

    /// Deletes comment `id` of the user's pending review of `pull_request`, which GitHub deletes
    /// with its last one.
    pub(super) fn delete_pending_comment(&self, pull_request: &Reviewable, id: &str) -> Result<()> {
        #[derive(Deserialize)]
        struct Data {
            node: Option<Node>,
        }
        #[derive(Deserialize)]
        struct Node {
            state: CommentState,
        }
        let host = &pull_request.repo.web_domain;
        let data: Data = self.graphql(
            host,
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
            host,
            "mutation($id: ID!) {
  deletePullRequestReviewComment(input: {id: $id}) { clientMutationId }
}",
            &[("id", id)],
        )?;
        Ok(())
    }

    /// Which files of `pull_request` the user has viewed, by path.
    pub(super) fn viewed_files(
        &self,
        pull_request: &Reviewable,
    ) -> Result<BTreeMap<String, ViewedState>> {
        #[derive(Deserialize)]
        struct Data {
            node: Node,
        }
        #[derive(Deserialize)]
        struct Node {
            files: Files,
        }
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Files {
            nodes: Vec<File>,
            page_info: PageInfo,
        }
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct File {
            path: String,
            viewer_viewed_state: ViewedState,
        }
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct PageInfo {
            has_next_page: bool,
            end_cursor: Option<String>,
        }
        let mut viewed = BTreeMap::new();
        let mut after: Option<String> = None;
        loop {
            let mut variables = vec![("id", pull_request.id.as_str())];
            variables.extend(after.as_deref().map(|after| ("after", after)));
            let Data { node } = self.graphql(
                &pull_request.repo.web_domain,
                "query($id: ID!, $after: String) {
  node(id: $id) { ... on PullRequest {
    files(first: 100, after: $after) {
      nodes { path viewerViewedState }
      pageInfo { hasNextPage endCursor }
    }
  } }
}",
                &variables,
            )?;
            let files = node.files;
            viewed.extend(
                files
                    .nodes
                    .into_iter()
                    .map(|file| (file.path, file.viewer_viewed_state)),
            );
            after = files.page_info.end_cursor;
            if !files.page_info.has_next_page || after.is_none() {
                return Ok(viewed);
            }
        }
    }

    /// Marks the files of `pull_request` at `paths` as viewed, or as not `viewed`. Fails if the
    /// pull request isn't at the commit whose diff the user sees, as GitHub would mark the files
    /// of the newer one, and so hide the changes that the user has yet to see.
    pub(super) fn mark_viewed(
        &self,
        pull_request: &Reviewable,
        paths: &[String],
        viewed: bool,
    ) -> Result<()> {
        #[derive(Deserialize)]
        struct Data {
            node: Node,
        }
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Node {
            head_ref_oid: String,
        }
        let host = &pull_request.repo.web_domain;
        let Data { node } = self.graphql(
            host,
            "query($id: ID!) { node(id: $id) { ... on PullRequest { headRefOid } } }",
            &[("id", &pull_request.id)],
        )?;
        ensure_head(pull_request, &node.head_ref_oid)?;
        let mark = if viewed {
            "markFileAsViewed"
        } else {
            "unmarkFileAsViewed"
        };
        for paths in paths.chunks(MARKED_AT_ONCE) {
            let names: Vec<_> = (1..=paths.len())
                .map(|file| format!("path{file}"))
                .collect();
            let declarations: String = names
                .iter()
                .map(|name| format!(", ${name}: String!"))
                .collect();
            let marks: String = names
                .iter()
                .map(|name| {
                    format!(
                        "  {name}: {mark}(input: {{pullRequestId: $id, path: ${name}}}) \
                         {{ clientMutationId }}\n"
                    )
                })
                .collect();
            let mut variables = vec![("id", pull_request.id.as_str())];
            let paths = paths.iter().map(String::as_str);
            variables.extend(names.iter().map(String::as_str).zip(paths));
            self.graphql::<serde_json::Value>(
                host,
                &format!("mutation($id: ID!{declarations}) {{\n{marks}}}"),
                &variables,
            )?;
        }
        Ok(())
    }

    /// Makes the change that `request` asks for.
    pub(super) fn review(&self, request: &ReviewRequest) -> Result<()> {
        let pull_request = &request.pull_request;
        match &request.change {
            ReviewChange::Comment { place, body } => self.comment(pull_request, place, body),
            ReviewChange::Reply { thread, body } => self.reply(pull_request, thread, body),
            ReviewChange::Submit { verdict, summary } => {
                self.submit_review(pull_request, *verdict, summary)
            }
            ReviewChange::Merge(merge) => self.merge(pull_request, merge),
            ReviewChange::TurnOffAutoMerge(auto_merge) => {
                self.turn_off_auto_merge(pull_request, auto_merge)
            }
            ReviewChange::ChangeBase(base) => self.change_base(pull_request, base),
            ReviewChange::LinkStack(link) => self.link_stack(&pull_request.repo, link),
        }
    }

    /// The ways its repository allows to merge `pull_request`, or turning off its auto-merge.
    /// Fails if it can't be merged. GitHub lets administrators merge a blocked one through its
    /// API, so it wouldn't refuse them that.
    pub(super) fn merges(&self, pull_request: &Reviewable) -> Result<MergeOffer> {
        #[derive(Deserialize)]
        struct Data {
            node: Node,
        }
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Node {
            state: String,
            is_draft: bool,
            base_ref_name: String,
            base_ref: Option<BaseRef>,
            head_ref_oid: String,
            merge_state_status: String,
            is_merge_queue_enabled: bool,
            is_in_merge_queue: bool,
            auto_merge_request: Option<AutoMergeRequest>,
            stack_auto_merge_request: Option<AutoMergeRequest>,
            viewer_can_enable_auto_merge: bool,
            viewer_can_enable_stack_auto_merge: Option<bool>,
            viewer_can_disable_auto_merge: bool,
            viewer_can_disable_stack_auto_merge: Option<bool>,
            stack: Option<Entries>,
            stack_entry: Option<Position>,
            merge_headline: String,
            merge_body: String,
            squash_headline: String,
            squash_body: String,
            repository: Allowed,
        }
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Allowed {
            default_branch_ref: Option<Branch>,
            merge_commit_allowed: bool,
            squash_merge_allowed: bool,
            rebase_merge_allowed: bool,
            viewer_default_merge_method: MergeMethod,
            auto_merge_allowed: bool,
        }
        let Data { node } = self.graphql_of_stacks(
            &pull_request.repo.web_domain,
            "stackAutoMergeRequest: autoMergeRequest(includeStack: true) { pullRequest { number } }
    viewerCanEnableStackAutoMerge: viewerCanEnableAutoMerge(includeStack: true)
    viewerCanDisableStackAutoMerge: viewerCanDisableAutoMerge(includeStack: true)
    stackEntry { position }
    stack { baseRefName entries(first: 100) { nodes {
      position pullRequest { number title state isDraft mergeStateStatus baseRefName }
    } } }",
            |stack_fields| {
                format!(
                    "query($id: ID!) {{
  node(id: $id) {{ ... on PullRequest {{
    state isDraft baseRefName headRefOid mergeStateStatus isMergeQueueEnabled isInMergeQueue
    baseRef {{
      {BASE_REF_FIELDS}
    }}
    autoMergeRequest {{ pullRequest {{ number }} }}
    viewerCanEnableAutoMerge viewerCanDisableAutoMerge
    {stack_fields}
    mergeHeadline: viewerMergeHeadlineText(mergeType: MERGE)
    mergeBody: viewerMergeBodyText(mergeType: MERGE)
    squashHeadline: viewerMergeHeadlineText(mergeType: SQUASH)
    squashBody: viewerMergeBodyText(mergeType: SQUASH)
    repository {{
      defaultBranchRef {{ name }}
      mergeCommitAllowed squashMergeAllowed rebaseMergeAllowed viewerDefaultMergeMethod
      autoMergeAllowed
    }}
  }} }}
}}"
                )
            },
            &[("id", &pull_request.id)],
        )?;
        let number = pull_request.summary.number;
        ensure!(node.state != "MERGED", "#{number} is already merged");
        ensure!(node.state != "CLOSED", "#{number} is closed");
        let stack =
            (node.stack.zip(node.stack_entry)).map(|(stack, own)| GitHubStack::new(stack, own));
        if let Some(request) = &node.stack_auto_merge_request {
            ensure!(
                node.viewer_can_disable_stack_auto_merge == Some(true),
                cant_turn_off(number)
            );
            let covers = stack.map_or_else(
                || vec![number],
                |stack| stack.up_to(request.pull_request.number),
            );
            return Ok(MergeOffer::TurnOffAutoMerge(AutoMerge {
                covers,
                is_stack: true,
            }));
        }
        if node.auto_merge_request.is_some() {
            ensure!(node.viewer_can_disable_auto_merge, cant_turn_off(number));
            return Ok(MergeOffer::TurnOffAutoMerge(AutoMerge {
                covers: vec![number],
                is_stack: false,
            }));
        }
        ensure_head(pull_request, &node.head_ref_oid)?;
        let blocked = blocked(
            number,
            &node.base_ref_name,
            node.is_draft,
            &node.merge_state_status,
        )?;
        let (base, stack, blocked) = match stack {
            None => (node.base_ref_name, None, blocked),
            Some(whole) => {
                let (stack, blocked_below) = whole.merging_with(pull_request)?;
                (whole.base, Some(stack), blocked.or(blocked_below))
            }
        };
        let allowed = node.repository;
        let default_branch = allowed.default_branch_ref.map(|it| it.name);
        // One that brought the default branch into a release leaves it in use, and a stack goes
        // into the branch under it, not into that of the one it was on.
        let base_merged = node
            .base_ref
            .filter(|_| stack.is_none() && Some(&base) != default_branch.as_ref())
            .and_then(BaseRef::merged);
        let has_queue = node.is_merge_queue_enabled;
        ensure!(
            !node.is_in_merge_queue,
            "#{number} is already in the merge queue of {base}"
        );
        if let Some(blocked) = &blocked {
            // A merge queue takes it regardless.
            ensure!(
                allowed.auto_merge_allowed || has_queue,
                "{blocked}. Its repository doesn't allow auto-merge"
            );
            let can_enable = match &stack {
                None => node.viewer_can_enable_auto_merge,
                Some(_) => node.viewer_can_enable_stack_auto_merge == Some(true),
            };
            ensure!(
                can_enable,
                "{blocked}. It doesn't let you turn on auto-merge"
            );
        }
        let is_alone = stack.as_ref().is_none_or(|stack| stack.below.is_empty());
        let message = |headline, body| is_alone.then_some(MergeMessage { headline, body });
        let mut merges: Vec<_> = [
            (has_queue, MergeMethod::Queue, None),
            (
                !has_queue && allowed.merge_commit_allowed,
                MergeMethod::Merge,
                message(node.merge_headline, node.merge_body),
            ),
            (
                !has_queue && allowed.squash_merge_allowed,
                MergeMethod::Squash,
                message(node.squash_headline, node.squash_body),
            ),
            (
                !has_queue && allowed.rebase_merge_allowed,
                MergeMethod::Rebase,
                None,
            ),
        ]
        .into_iter()
        .filter(|(is_allowed, ..)| *is_allowed)
        .map(|(_, method, message)| Merge {
            method,
            base: base.clone(),
            base_merged: base_merged.clone(),
            message,
            stack: stack.clone(),
            when_ready: blocked.is_some(),
        })
        .collect();
        merges.sort_by_key(|merge| merge.method != allowed.viewer_default_merge_method);
        Ok(MergeOffer::Ways(merges))
    }

    /// Merges `pull_request` and those below it in its stack, or adds them to a merge queue, which
    /// GitHub does in the background, and waits until it has.
    fn merge_stack(&self, pull_request: &Reviewable, merge: &Merge) -> Result<()> {
        const PAUSE: Duration = if cfg!(test) {
            Duration::from_millis(1)
        } else {
            Duration::from_secs(1)
        };
        #[derive(Deserialize)]
        struct Merging {
            status: Status,
            details: Details,
        }
        #[derive(Deserialize)]
        #[serde(rename_all = "snake_case")]
        enum Status {
            Pending,
            Merged,
            Enqueued,
            Failed,
        }
        #[derive(Deserialize)]
        struct Details {
            message: String,
            uuid: Option<String>,
        }
        let HostedRepo { owner, name, .. } = &pull_request.repo;
        let host = &pull_request.repo.web_domain;
        let number = pull_request.summary.number;
        let path = format!("repos/{owner}/{name}/pulls/{number}/merge-async");
        let mut fields = vec![format!("sha={}", pull_request.head)];
        match method_name(merge.method) {
            None => fields.push("merge_action=merge_queue".to_owned()),
            Some(method) => fields.extend([
                format!("merge_method={method}"),
                "merge_action=direct_merge".to_owned(),
            ]),
        }
        if let Some(MergeMessage { headline, body }) = &merge.message {
            fields.push(format!("commit_title={headline}"));
            fields.push(format!("commit_message={body}"));
        }
        let mut arguments = vec!["--method", "PUT"];
        arguments.extend(fields.iter().flat_map(|field| ["-f", field]));
        let mut merging: Merging = self.rest(host, &path, &arguments)?;
        let deadline = Instant::now() + TIME_TO_MERGE;
        loop {
            match (merging.status, merging.details.uuid) {
                (Status::Merged | Status::Enqueued, _) => return Ok(()),
                (Status::Pending, Some(uuid)) if Instant::now() < deadline => {
                    std::thread::sleep(PAUSE);
                    merging = self.rest(host, &format!("{path}/{uuid}"), &[])?;
                }
                (Status::Pending, _) => {
                    bail!("GitHub is still merging #{number}. Refresh later to see whether it has")
                }
                (Status::Failed, _) => bail!(merging.details.message),
            }
        }
    }

    /// Merges `pull_request` as `merge` says, unless it isn't at the commit whose diff the user
    /// sees.
    fn merge(&self, pull_request: &Reviewable, merge: &Merge) -> Result<()> {
        let mutation = match (merge.when_ready, merge.method) {
            (true, _) => "enablePullRequestAutoMerge",
            (false, _) if merge.stack.is_some() => return self.merge_stack(pull_request, merge),
            (false, MergeMethod::Queue) => "enqueuePullRequest",
            (false, _) => "mergePullRequest",
        };
        let mut variables = vec![
            ("id", pull_request.id.as_str()),
            ("head", &pull_request.head),
        ];
        let mut declarations = String::new();
        let mut input = String::new();
        if let Some(method) = method_name(merge.method) {
            input.push_str(&format!(", mergeMethod: {}", method.to_uppercase()));
        }
        if let Some(message) = &merge.message {
            variables.extend([
                ("headline", message.headline.as_str()),
                ("body", &message.body),
            ]);
            declarations.push_str(", $headline: String!, $body: String!");
            input.push_str(", commitHeadline: $headline, commitBody: $body");
        }
        // GitHub refuses the auto-merge of one in a stack alone.
        if merge.stack.is_some() {
            input.push_str(", includeStack: true");
        }
        let result = self.graphql::<serde_json::Value>(
            &pull_request.repo.web_domain,
            &format!(
                "mutation($id: ID!, $head: GitObjectID!{declarations}) {{
  {mutation}(input: {{
    pullRequestId: $id, expectedHeadOid: $head{input}
  }}) {{ clientMutationId }}
}}"
            ),
            &variables,
        );
        match result {
            Err(error) if merge.when_ready && has_become_ready(&error) => self.merge(
                pull_request,
                &Merge {
                    when_ready: false,
                    ..merge.clone()
                },
            ),
            result => result.map(|_| ()),
        }
    }

    fn turn_off_auto_merge(&self, pull_request: &Reviewable, auto_merge: &AutoMerge) -> Result<()> {
        let include_stack = if auto_merge.is_stack {
            ", includeStack: true"
        } else {
            ""
        };
        self.graphql::<serde_json::Value>(
            &pull_request.repo.web_domain,
            &format!(
                "mutation($id: ID!) {{
  disablePullRequestAutoMerge(input: {{pullRequestId: $id{include_stack}}}) {{ clientMutationId }}
}}"
            ),
            &[("id", &pull_request.id)],
        )?;
        Ok(())
    }

    fn change_base(&self, pull_request: &Reviewable, base: &str) -> Result<()> {
        self.graphql::<serde_json::Value>(
            &pull_request.repo.web_domain,
            "mutation($id: ID!, $base: String!) {
  updatePullRequest(input: {pullRequestId: $id, baseRefName: $base}) { clientMutationId }
}",
            &[("id", &pull_request.id), ("base", base)],
        )?;
        Ok(())
    }

    fn link_stack(&self, repo: &HostedRepo, link: &StackLink) -> Result<()> {
        let HostedRepo { owner, name, .. } = repo;
        let stacks = format!("repos/{owner}/{name}/stacks");
        let (path, not_found) = match &link.on {
            Some(top) => (
                format!("{stacks}/{}/add", top.stack),
                format!(
                    "GitHub can't find the stack of #{}. Refresh to see whether it is still there",
                    top.pull_request
                ),
            ),
            None => (
                stacks,
                format!("{owner}/{name} has no stacks, or you can't write to it"),
            ),
        };
        let numbers = link.numbers().into_iter();
        let fields: Vec<_> = numbers
            .map(|number| format!("pull_requests[]={number}"))
            .collect();
        let mut arguments = vec!["--method", "POST"];
        // `-F` sends them as numbers.
        arguments.extend(fields.iter().flat_map(|field| ["-F", field]));
        self.rest::<serde_json::Value>(&repo.web_domain, &path, &arguments)
            .map_err(|error| {
                if error.to_string().contains("(HTTP 404)") {
                    anyhow!(not_found)
                } else {
                    error
                }
            })?;
        Ok(())
    }

    /// Adds a comment at `place` to the user's pending review of `pull_request`.
    fn comment(&self, pull_request: &Reviewable, place: &Place, body: &str) -> Result<()> {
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
    fn reply(&self, pull_request: &Reviewable, id: &str, body: &str) -> Result<()> {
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
    fn submit_review(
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
        ensure_head(pull_request, &node.head_ref_oid)?;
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

/// GitHub's name for `method`, which it isn't given for a merge queue.
fn method_name(method: MergeMethod) -> Option<&'static str> {
    match method {
        MergeMethod::Merge => Some("merge"),
        MergeMethod::Squash => Some("squash"),
        MergeMethod::Rebase => Some("rebase"),
        MergeMethod::Queue => None,
    }
}

/// Whether GitHub refused to turn on auto-merge with `error` as nothing is left to wait for.
fn has_become_ready(error: &anyhow::Error) -> bool {
    let error = error.to_string();
    [
        "is in clean status",
        "is in unstable status",
        "is in has_hooks status",
        // In a stack.
        "requested pull requests are already mergeable",
    ]
    .iter()
    .any(|refusal| error.contains(refusal))
}

/// Whether `error` is that of an older GitHub Enterprise Server asked about stacks.
fn has_no_stacks(error: &anyhow::Error) -> bool {
    let error = error.to_string();
    [
        "Field 'stack' doesn't exist",
        "doesn't accept argument 'includeStack'",
    ]
    .iter()
    .any(|refusal| error.contains(refusal))
}

fn cant_turn_off(number: u64) -> String {
    format!("GitHub merges #{number} once it is ready, and doesn't let you turn that off")
}

/// Why GitHub blocks merging pull request `number` for now, if it does. Fails if waiting won't
/// change that it can't be merged.
fn blocked(number: u64, base: &str, is_draft: bool, status: &str) -> Result<Option<String>> {
    ensure!(!is_draft, "#{number} is a draft");
    match status {
        "DIRTY" => bail!("#{number} has conflicts with {base}"),
        "BEHIND" => bail!("#{number} has to be brought up to date with {base} first"),
        "BLOCKED" => Ok(Some(format!(
            "GitHub blocks merging #{number} until it has the checks and reviews that {base} requires"
        ))),
        _ => Ok(None),
    }
}

/// Fails unless `head`, which `pull_request` is at now, is the commit whose diff the user sees.
fn ensure_head(pull_request: &Reviewable, head: &str) -> Result<()> {
    ensure!(
        head == pull_request.head,
        "#{} has new commits. Refresh to see them",
        pull_request.summary.number
    );
    Ok(())
}

fn line_and_side(line: DiffLine) -> (u32, &'static str) {
    match line {
        DiffLine::New(line) => (line, "RIGHT"),
        DiffLine::Old(line) => (line, "LEFT"),
    }
}

#[cfg(all(test, unix))]
mod tests;
