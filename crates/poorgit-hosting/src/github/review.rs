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
    StackEntry, StackLink, StackMember, State, Thread, Threads, Verdict, ViewedState,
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

    /// What `pull_request` builds on now, however long ago that was updated.
    pub(super) fn builds_on(&self, pull_request: &Reviewable) -> Result<BuildsOn> {
        #[derive(Deserialize)]
        struct Data {
            node: Asked,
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
        let repo = &pull_request.repo;
        let Data { node: asked } = self.graphql_of_stacks(
            &repo.web_domain,
            STACK_FIELDS,
            |stack_fields| {
                let fields = node_fields(stack_fields);
                format!(
                    "query($id: ID!) {{
  node(id: $id) {{ ... on PullRequest {{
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
            &[("id", &pull_request.id)],
        )?;
        let pull_request = asked.node.into_reviewable(repo);
        let number = pull_request.summary.number;
        match pull_request.summary.state {
            State::Open | State::Draft => {}
            State::Merged => bail!("#{number} is already merged"),
            State::Closed => bail!("#{number} is closed"),
        }
        let default_branch = asked.repository.default_branch_ref.map(|it| it.name);
        // One that brings the default branch into a release isn't what the others wait for.
        let base =
            (asked.base).filter(|_| Some(&pull_request.base_ref_name) != default_branch.as_ref());
        let (open, merged) = base.map_or_else(Default::default, |base| {
            let open = (base.open.nodes.into_iter())
                .map(|node| node.into_reviewable(repo))
                .filter(|it| !it.is_from_fork())
                .collect();
            (open, base.branch.merged())
        });
        Ok(BuildsOn {
            pull_request,
            open,
            merged,
        })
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
    viewerCanDisableStackAutoMerge: viewerCanDisableAutoMerge(includeStack: true)",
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
        if let Some(request) = &node.stack_auto_merge_request {
            ensure!(
                node.viewer_can_disable_stack_auto_merge == Some(true),
                cant_turn_off(number)
            );
            let stack = self.stack(pull_request)?;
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
        let (base, stack, blocked) = match self.stack(pull_request)? {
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

    /// The stack that `pull_request` is in, if it is in one.
    fn stack(&self, pull_request: &Reviewable) -> Result<Option<GitHubStack>> {
        #[derive(Deserialize)]
        struct Data {
            node: Node,
        }
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Node {
            stack: Option<Entries>,
            stack_entry: Option<Position>,
        }
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Entries {
            base_ref_name: String,
            entries: Nodes<Entry>,
        }
        let found = self.graphql(
            &pull_request.repo.web_domain,
            "query($id: ID!) {
  node(id: $id) { ... on PullRequest {
    stackEntry { position }
    stack { baseRefName entries(first: 100) { nodes {
      position pullRequest { number title state isDraft mergeStateStatus baseRefName }
    } } }
  } }
}",
            &[("id", &pull_request.id)],
        );
        let Data { node } = match found {
            Err(error) if has_no_stacks(&error) => return Ok(None),
            found => found?,
        };
        let (Some(stack), Some(own)) = (node.stack, node.stack_entry) else {
            return Ok(None);
        };
        let mut entries = stack.entries.nodes;
        entries.retain(|it| it.pull_request.state != "MERGED");
        entries.sort_by_key(|it| it.position);
        Ok(Some(GitHubStack {
            base: stack.base_ref_name,
            position: own.position,
            entries,
        }))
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
mod tests {
    use std::path::Path;

    use pretty_assertions::assert_eq;

    use super::*;
    use crate::Provider;
    use crate::github::fake_gh;
    use crate::pull_request::{Checks, PullRequest, StackTop, ThreadState};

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
   "body": "Adds it.", "baseRefName": "main", "baseRefOid": "base", "headRefOid": "head",
   "baseRef": {"target": {"oid": "tip"}},
   "author": {"login": "contributor"}, "mergeable": "CONFLICTING",
   "autoMergeRequest": null, "stackAutoMergeRequest": {"pullRequest": {"number": 3}},
   "reviews": {"nodes": [{"comments": {"totalCount": 3}}]},
   "viewerLatestReview": {"state": "COMMENTED", "commit": {"oid": "older"}}},
  {"id": "PR_1", "number": 1, "title": "Draft", "headRefName": "draft",
   "state": "OPEN", "isDraft": true, "url": "https://github.com/me/repo/pull/1",
   "headRef": null, "headRepositoryOwner": null,
   "body": "", "baseRefName": "feature", "baseRefOid": "base", "headRefOid": "other", "author": null,
   "baseRef": null,
   "mergeable": "UNKNOWN", "autoMergeRequest": null, "reviews": {"nodes": []},
   "viewerLatestReview": {"state": "PENDING", "commit": {"oid": "other"}}}
]}}}}
JSON"#,
        )?;
        let repo = HostedRepo::of_remote("git@github.com:me/repo.git", &BTreeMap::new())?;
        let add_feature = Reviewable {
            repo: repo.clone(),
            id: "PR_2".into(),
            summary: PullRequest {
                head_ref_name: "feature".into(),
                head_owner: "contributor".into(),
                number: 2,
                title: "Add feature".into(),
                state: State::Open,
                checks: Some(Checks::Success),
                url: "https://github.com/me/repo/pull/2".into(),
                provider: Provider::GitHub,
            },
            author: "contributor".into(),
            body: "Adds it.".into(),
            base_ref_name: "main".into(),
            based_on: None,
            stack: None,
            base: "base".into(),
            base_tip: "tip".into(),
            head: "head".into(),
            conflicts: Some(true),
            auto_merge: true,
            pending: 3,
            reviewed: Some("older".into()),
        };
        let draft = Reviewable {
            id: "PR_1".into(),
            summary: PullRequest {
                head_ref_name: "draft".into(),
                head_owner: String::new(),
                number: 1,
                title: "Draft".into(),
                state: State::Draft,
                checks: None,
                url: "https://github.com/me/repo/pull/1".into(),
                provider: Provider::GitHub,
            },
            author: String::new(),
            body: String::new(),
            base_ref_name: "feature".into(),
            based_on: None,
            stack: None,
            base_tip: "base".into(),
            head: "other".into(),
            conflicts: None,
            auto_merge: false,
            pending: 0,
            reviewed: None,
            ..add_feature.clone()
        };
        assert_eq!(gh.reviewable(&repo)?, [add_feature, draft]);
        Ok(())
    }

    #[test]
    fn finds_which_pull_request_each_is_based_on() -> Result<()> {
        let node = |number: u64, owner: &str, head: &str, base: &str, stack: &str| {
            format!(
                r#"{{"id": "PR", "number": {number}, "title": "", "headRefName": "{head}",
                    "state": "OPEN", "isDraft": false, "url": "", "headRef": null,
                    "headRepositoryOwner": {{"login": "{owner}"}}, "body": "",
                    "baseRefName": "{base}", "baseRefOid": "", "headRefOid": "", "author": null,
                    "mergeable": "MERGEABLE", "autoMergeRequest": null, {stack}
                    "reviews": {{"nodes": []}}}}"#
            )
        };
        let stacked = |position: usize| {
            format!(
                r#""stack": {{"number": 9, "baseRefName": "top", "size": 2}},
                    "stackEntry": {{"position": {position}}},"#
            )
        };
        let nodes = [
            node(7, "me", "second", "first", &stacked(2)),
            node(6, "me", "first", "top", &stacked(1)),
            node(5, "me", "main", "release", ""),
            node(4, "me", "top", "bottom", ""),
            node(3, "fork", "bottom", "main", ""),
            node(2, "me", "bottom", "main", ""),
            node(1, "me", "other", "merged", ""),
        ];
        let dir = tempfile::tempdir()?;
        let gh = fake_gh(
            dir.path(),
            &format!(
                r#"cat <<'JSON'
{{"data": {{"repository": {{
  "defaultBranchRef": {{"name": "main"}}, "pullRequests": {{"nodes": [{}]}}
}}}}}}
JSON"#,
                nodes.join(",")
            ),
        )?;
        let repo = HostedRepo::of_remote("git@github.com:Me/repo.git", &BTreeMap::new())?;
        let found = gh.reviewable(&repo)?;
        let based: Vec<_> = found
            .iter()
            .filter_map(|it| Some((it.summary.number, it.based_on?)))
            .collect();
        assert_eq!(based, [(6, 4), (4, 2)], "but not #7, in a stack with #6");
        let entry = |position| StackEntry {
            number: 9,
            base: "top".into(),
            position,
            size: 2,
        };
        let stacks: Vec<_> = found.into_iter().filter_map(|it| it.stack).collect();
        assert_eq!(stacks, [entry(2), entry(1)]);
        Ok(())
    }

    #[test]
    fn finds_what_a_pull_request_builds_on_now() -> Result<()> {
        let node = |number: u64, state: &str, owner: &str, base: &str| {
            serde_json::json!({
                "id": "PR", "number": number, "title": "", "headRefName": "head", "state": state,
                "isDraft": false, "url": "", "headRef": null,
                "headRepositoryOwner": {"login": owner}, "body": "", "baseRefName": base,
                "baseRefOid": "", "baseRef": null, "headRefOid": "", "author": null,
                "mergeable": "UNKNOWN", "autoMergeRequest": null, "reviews": {"nodes": []},
            })
        };
        let builds_on = |state: &str, base: &str, merged_head: &str| {
            let dir = tempfile::tempdir()?;
            let mut asked = node(2, state, "me", base);
            asked["repository"] = serde_json::json!({"defaultBranchRef": {"name": "main"}});
            asked["base"] = serde_json::json!({
                "target": {"oid": "tip"},
                "associatedPullRequests": {"nodes": [
                    {"number": 7, "baseRefName": "main", "headRefOid": merged_head}
                ]},
                "open": {"nodes": [node(1, "OPEN", "me", "main"), node(3, "OPEN", "fork", "main")]},
            });
            let answer = serde_json::json!({"data": {"node": asked}});
            let gh = fake_gh(dir.path(), &format!("cat <<'JSON'\n{answer}\nJSON"))?;
            let found = gh.builds_on(&reviewed()?)?;
            let open: Vec<_> = found.open.iter().map(|it| it.summary.number).collect();
            let merged = found.merged.map(|it| it.number);
            anyhow::Ok((found.pull_request.base_ref_name, open, merged))
        };
        assert_eq!(
            builds_on("OPEN", "topic", "tip")?,
            ("topic".into(), vec![1], Some(7)),
            "but not one from a fork"
        );
        assert_eq!(
            builds_on("OPEN", "topic", "older")?,
            ("topic".into(), vec![1], None),
            "as its branch went on"
        );
        assert_eq!(
            builds_on("OPEN", "main", "tip")?,
            ("main".into(), vec![], None)
        );
        let merged = builds_on("MERGED", "topic", "tip").map_err(|error| error.to_string());
        assert_eq!(merged, Err("#2 is already merged".into()));
        Ok(())
    }

    fn reviewed() -> Result<Reviewable> {
        Ok(Reviewable {
            repo: HostedRepo::of_remote("git@github.com:me/repo.git", &BTreeMap::new())?,
            id: "PR_2".into(),
            summary: PullRequest {
                head_ref_name: "feature".into(),
                head_owner: "contributor".into(),
                number: 2,
                title: "Add feature".into(),
                state: State::Open,
                checks: None,
                url: "https://github.com/me/repo/pull/2".into(),
                provider: Provider::GitHub,
            },
            author: "contributor".into(),
            body: String::new(),
            base_ref_name: "main".into(),
            based_on: None,
            stack: None,
            base: "base".into(),
            base_tip: "tip".into(),
            head: "head".into(),
            conflicts: Some(false),
            auto_merge: false,
            pending: 0,
            reviewed: None,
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

    /// What `merges` answers for pull request 2 with `fields`, where they differ from those of one
    /// that can be merged now.
    fn merges(fields: &[(&str, serde_json::Value)]) -> Result<MergeOffer, String> {
        let mut node = mergeable();
        for (field, value) in fields {
            node[field] = value.clone();
        }
        let answer = serde_json::json!({"data": {"node": node}});
        let offer = || {
            let dir = tempfile::tempdir()?;
            fake_gh(dir.path(), &format!("cat <<'JSON'\n{answer}\nJSON"))?.merges(&reviewed()?)
        };
        offer().map_err(|error| error.to_string())
    }

    fn mergeable() -> serde_json::Value {
        serde_json::json!({
            "state": "OPEN", "isDraft": false, "baseRefName": "main", "headRefOid": "head",
            "mergeStateStatus": "CLEAN",
            "isMergeQueueEnabled": false, "isInMergeQueue": false,
            "autoMergeRequest": null, "stackAutoMergeRequest": null,
            "viewerCanEnableAutoMerge": true, "viewerCanEnableStackAutoMerge": false,
            "viewerCanDisableAutoMerge": true, "viewerCanDisableStackAutoMerge": false,
            "mergeHeadline": "Merge pull request #2 from contributor/feature",
            "mergeBody": "Add feature",
            "squashHeadline": "Add feature (#2)", "squashBody": "",
            "repository": {"mergeCommitAllowed": true, "squashMergeAllowed": false,
                "rebaseMergeAllowed": true, "viewerDefaultMergeMethod": "REBASE",
                "autoMergeAllowed": true}
        })
    }

    fn ways(when_ready: bool) -> MergeOffer {
        MergeOffer::Ways(vec![
            Merge {
                method: MergeMethod::Rebase,
                base: "main".into(),
                base_merged: None,
                message: None,
                stack: None,
                when_ready,
            },
            Merge {
                method: MergeMethod::Merge,
                base: "main".into(),
                base_merged: None,
                message: Some(MergeMessage {
                    headline: "Merge pull request #2 from contributor/feature".into(),
                    body: "Add feature".into(),
                }),
                stack: None,
                when_ready,
            },
        ])
    }

    #[test]
    fn offers_the_ways_to_merge_that_the_repository_allows() {
        assert_eq!(
            merges(&[("mergeStateStatus", "UNSTABLE".into())]),
            Ok(ways(false))
        );
        for (field, value, refused) in [
            ("state", "MERGED", "#2 is already merged"),
            (
                "headRefOid",
                "newer",
                "#2 has new commits. Refresh to see them",
            ),
            ("mergeStateStatus", "DIRTY", "#2 has conflicts with main"),
            (
                "mergeStateStatus",
                "BEHIND",
                "#2 has to be brought up to date with main first",
            ),
        ] {
            assert_eq!(merges(&[(field, value.into())]), Err(refused.into()));
        }
    }

    #[test]
    fn merges_into_the_branch_that_a_pull_request_goes_into_by_now() {
        let moved = ("baseRefName", "trunk".into());
        let offer = merges(std::slice::from_ref(&moved));
        assert!(
            matches!(
                &offer,
                Ok(MergeOffer::Ways(ways)) if ways.iter().all(|merge| merge.base == "trunk")
            ),
            "{offer:?}"
        );
        assert_eq!(
            merges(&[moved, ("mergeStateStatus", "DIRTY".into())]),
            Err("#2 has conflicts with trunk".into())
        );
    }

    #[test]
    fn says_where_the_branch_merged_into_is_that_of_a_merged_pull_request() {
        let on = |tip: &str, default_branch: &str| {
            let mut repository = mergeable()["repository"].clone();
            repository["defaultBranchRef"] = serde_json::json!({"name": default_branch});
            let branch = serde_json::json!({
                "target": {"oid": tip},
                "associatedPullRequests": {"nodes": [
                    {"number": 1, "baseRefName": "trunk", "headRefOid": "merged"}
                ]},
            });
            [
                ("baseRefName", "one".into()),
                ("baseRef", branch),
                ("repository", repository),
            ]
        };
        let merged = MergedBase {
            number: 1,
            into: "trunk".into(),
        };
        for (fields, expected, why) in [
            (
                on("merged", "main"),
                Some(merged),
                "it was kept as it was merged",
            ),
            (on("newer", "main"), None, "it has commits to merge again"),
            (on("merged", "one"), None, "it is the default branch"),
        ] {
            let offer = merges(&fields);
            assert!(
                matches!(
                    &offer,
                    Ok(MergeOffer::Ways(ways))
                        if ways.iter().all(|merge| merge.base_merged == expected)
                ),
                "{why}: {offer:?}"
            );
        }
    }

    #[test]
    fn offers_to_merge_a_blocked_pull_request_once_it_is_ready() {
        let blocked = ("mergeStateStatus", "BLOCKED".into());
        assert_eq!(merges(std::slice::from_ref(&blocked)), Ok(ways(true)));

        let mut repository = mergeable()["repository"].clone();
        repository["autoMergeAllowed"] = false.into();
        for (field, value, why) in [
            (
                "repository",
                repository,
                "Its repository doesn't allow auto-merge",
            ),
            (
                "viewerCanEnableAutoMerge",
                false.into(),
                "It doesn't let you turn on auto-merge",
            ),
        ] {
            assert_eq!(
                merges(&[blocked.clone(), (field, value)]),
                Err(format!(
                    "GitHub blocks merging #2 until it has the checks and reviews that main \
                     requires. {why}"
                ))
            );
        }
    }

    #[test]
    fn leaves_the_way_to_merge_to_a_merge_queue() {
        let queue = ("isMergeQueueEnabled", true.into());
        // A queue takes one that isn't ready whatever the repository says of auto-merge.
        let mut repository = mergeable()["repository"].clone();
        repository["autoMergeAllowed"] = false.into();
        for (status, when_ready) in [("CLEAN", false), ("BLOCKED", true)] {
            assert_eq!(
                merges(&[
                    queue.clone(),
                    ("mergeStateStatus", status.into()),
                    ("repository", repository.clone()),
                ]),
                Ok(MergeOffer::Ways(vec![Merge {
                    method: MergeMethod::Queue,
                    base: "main".into(),
                    base_merged: None,
                    message: None,
                    stack: None,
                    when_ready,
                }]))
            );
        }
        assert_eq!(
            merges(&[queue, ("isInMergeQueue", true.into())]),
            Err("#2 is already in the merge queue of main".into())
        );
    }

    #[test]
    fn offers_to_turn_off_auto_merge() {
        let request = serde_json::json!({"pullRequest": {"number": 2}});
        let on = ("autoMergeRequest", request);
        assert_eq!(
            merges(&[on.clone(), ("headRefOid", "newer".into())]),
            Ok(MergeOffer::TurnOffAutoMerge(AutoMerge {
                covers: vec![2],
                is_stack: false,
            }))
        );
        assert_eq!(
            merges(&[on, ("viewerCanDisableAutoMerge", false.into())]),
            Err("GitHub merges #2 once it is ready, and doesn't let you turn that off".into())
        );
    }

    #[test]
    fn merges_only_the_commit_that_was_seen() -> Result<()> {
        let message = MergeMessage {
            headline: "Merge it".into(),
            body: "Why".into(),
        };
        let stack = || Some(whole_stack());
        for (method, message, stack, when_ready, expected) in [
            (
                MergeMethod::Squash,
                Some(message.clone()),
                None,
                false,
                "mergePullRequest(input: { pullRequestId: $id, expectedHeadOid: $head, \
                 mergeMethod: SQUASH, commitHeadline: $headline, commitBody: $body }) id=PR_2 -f \
                 head=head -f headline=Merge it -f body=Why",
            ),
            (
                MergeMethod::Rebase,
                None,
                None,
                false,
                "mergePullRequest(input: { pullRequestId: $id, expectedHeadOid: $head, \
                 mergeMethod: REBASE }) id=PR_2 -f head=head",
            ),
            (
                MergeMethod::Squash,
                Some(message),
                None,
                true,
                "enablePullRequestAutoMerge(input: { pullRequestId: $id, expectedHeadOid: $head, \
                 mergeMethod: SQUASH, commitHeadline: $headline, commitBody: $body }) id=PR_2 -f \
                 head=head -f headline=Merge it -f body=Why",
            ),
            (
                MergeMethod::Merge,
                None,
                stack(),
                true,
                "enablePullRequestAutoMerge(input: { pullRequestId: $id, expectedHeadOid: $head, \
                 mergeMethod: MERGE, includeStack: true }) id=PR_2 -f head=head",
            ),
            (
                MergeMethod::Queue,
                None,
                None,
                true,
                "enablePullRequestAutoMerge(input: { pullRequestId: $id, expectedHeadOid: $head \
                 }) id=PR_2 -f head=head",
            ),
            (
                MergeMethod::Queue,
                None,
                None,
                false,
                "enqueuePullRequest(input: { pullRequestId: $id, expectedHeadOid: $head }) \
                 id=PR_2 -f head=head",
            ),
        ] {
            let merge = Merge {
                method,
                base: "main".into(),
                base_merged: None,
                message,
                stack,
                when_ready,
            };
            assert_eq!(changed(ReviewChange::Merge(merge))?, [expected]);
        }
        Ok(())
    }

    /// What `change` to pull request 2 has GitHub change.
    fn changed(change: ReviewChange) -> Result<Vec<String>> {
        let dir = tempfile::tempdir()?;
        let gh = reviewing_gh(dir.path(), "head", PENDING, THREAD, 1)?;
        gh.review(&ReviewRequest {
            pull_request: reviewed()?,
            change,
        })?;
        changes(dir.path())
    }

    #[test]
    fn turns_off_the_auto_merge_of_all_that_it_covers() -> Result<()> {
        for (is_stack, include_stack) in [(false, ""), (true, ", includeStack: true")] {
            let auto_merge = AutoMerge {
                covers: vec![2],
                is_stack,
            };
            assert_eq!(
                changed(ReviewChange::TurnOffAutoMerge(auto_merge))?,
                [format!(
                    "disablePullRequestAutoMerge(input: {{pullRequestId: $id{include_stack}}}) \
                     id=PR_2"
                )]
            );
        }
        Ok(())
    }

    #[test]
    fn changes_the_branch_that_a_pull_request_goes_into() -> Result<()> {
        assert_eq!(
            changed(ReviewChange::ChangeBase("main".into()))?,
            [
                "updatePullRequest(input: {pullRequestId: $id, baseRefName: $base}) id=PR_2 \
                 -f base=main"
            ]
        );
        Ok(())
    }

    #[test]
    fn links_pull_requests_into_a_stack() -> Result<()> {
        let link = |on: Option<StackTop>, answer: &str| -> Result<String> {
            let dir = tempfile::tempdir()?;
            let asked = dir.path().join("asked");
            let gh = fake_gh(
                dir.path(),
                &format!("echo \"$*\" > '{}'\n{answer}", asked.display()),
            )?;
            let member = |number| StackMember {
                number,
                title: String::new(),
            };
            gh.review(&ReviewRequest {
                pull_request: reviewed()?,
                change: ReviewChange::LinkStack(StackLink {
                    on,
                    base: "main".into(),
                    pull_requests: vec![member(1), member(2)],
                }),
            })?;
            Ok(std::fs::read_to_string(asked)?.trim().to_owned())
        };
        let top = || {
            Some(StackTop {
                stack: 9,
                pull_request: 8,
                position: 3,
            })
        };
        let fields =
            "--hostname github.com --method POST -F pull_requests[]=1 -F pull_requests[]=2";
        assert_eq!(
            link(None, "echo '{}'")?,
            format!("api repos/me/repo/stacks {fields}")
        );
        assert_eq!(
            link(top(), "echo '{}'")?,
            format!("api repos/me/repo/stacks/9/add {fields}")
        );
        let refused = |on, answer: &str| {
            let answer = format!("echo 'gh: {answer}' >&2; exit 1");
            link(on, &answer).map_err(|error| error.to_string())
        };
        assert_eq!(
            refused(None, "Not Found (HTTP 404)"),
            Err("me/repo has no stacks, or you can't write to it".into())
        );
        assert_eq!(
            refused(top(), "Not Found (HTTP 404)"),
            Err(
                "GitHub can't find the stack of #8. Refresh to see whether it is still there"
                    .into()
            )
        );
        assert_eq!(
            refused(None, "Pull requests must form a stack (HTTP 422)"),
            Err("gh: Pull requests must form a stack (HTTP 422)".into())
        );
        Ok(())
    }

    #[test]
    fn merges_one_that_became_ready_while_it_was_asked_about() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let asked = dir.path().join("asked");
        let gh = fake_gh(
            dir.path(),
            &format!(
                r#"case "$*" in
  *enablePullRequestAutoMerge*)
    echo 'gh: Pull request Pull request is in clean status' >&2; exit 1 ;;
  *mergePullRequest*) echo "$*" > '{}'; echo '{{"data": {{}}}}' ;;
esac"#,
                asked.display()
            ),
        )?;
        gh.review(&ReviewRequest {
            pull_request: reviewed()?,
            change: ReviewChange::Merge(Merge {
                method: MergeMethod::Rebase,
                base: "main".into(),
                base_merged: None,
                message: None,
                stack: None,
                when_ready: true,
            }),
        })?;
        assert!(asked.exists());
        Ok(())
    }

    #[test]
    fn asks_an_older_server_nothing_of_stacks() -> Result<()> {
        for error in [
            "Field 'autoMergeRequest' doesn't accept argument 'includeStack'",
            "Field 'stack' doesn't exist on type 'PullRequest'",
        ] {
            let dir = tempfile::tempdir()?;
            let script = r#"case "$*" in
  *includeStack*|*stackEntry*) echo "gh: ERROR" >&2; exit 1 ;;
  *) echo '{"data": {"repository": {"defaultBranchRef": null, "pullRequests": {"nodes": []}}}}' ;;
esac"#;
            let gh = fake_gh(dir.path(), &script.replace("ERROR", error))?;
            assert_eq!(gh.reviewable(&reviewed()?.repo)?, [], "{error}");
        }
        Ok(())
    }

    /// A `gh` for pull request 2, open in a stack on 1 and 3, whose merge has the `answers`, one
    /// after another.
    /// `node` is what GitHub says of 2 itself.
    fn stacked_gh(
        dir: &Path,
        node: &serde_json::Value,
        below: &str,
        answers: &[&str],
    ) -> Result<Gh> {
        for (index, answer) in answers.iter().enumerate() {
            std::fs::write(dir.join(format!("answer{index}")), answer)?;
        }
        let script = r#"cd 'DIR'
case "$*" in
  *merge-async*)
    echo "$*" >> asked
    cat "answer$(($(wc -l < asked) - 1))" ;;
  *stackEntry*) echo '{"data": {"node": {"stackEntry": {"position": 3},
    "stack": {"baseRefName": "main", "entries": {"nodes": [
      {"position": 1, "pullRequest": {"number": 9, "title": "", "state": "MERGED", "isDraft": false,
        "mergeStateStatus": "UNKNOWN", "baseRefName": "main"}},
      {"position": 2, "pullRequest": BELOW},
      {"position": 3, "pullRequest": {"number": 2, "title": "Two", "state": "OPEN", "isDraft": false,
        "mergeStateStatus": "CLEAN", "baseRefName": "one"}},
      {"position": 4, "pullRequest": {"number": 8, "title": "Eight", "state": "OPEN", "isDraft": true,
        "mergeStateStatus": "DIRTY", "baseRefName": "feature"}}
    ]}}}}}' ;;
  *) echo '{"data": {"node": NODE}}' ;;
esac"#;
        let script = script
            .replace("DIR", &dir.display().to_string())
            .replace("BELOW", below)
            .replace("NODE", &node.to_string());
        fake_gh(dir, &script)
    }

    /// What `merges` answers for pull request 2, in a stack on 1, which is `below`.
    fn stacked_merges(node: &serde_json::Value, below: &str) -> Result<MergeOffer, String> {
        let offer = || {
            let dir = tempfile::tempdir()?;
            stacked_gh(dir.path(), node, below, &[])?.merges(&reviewed()?)
        };
        offer().map_err(|error| error.to_string())
    }

    /// That of pull request 1, with 2 on it.
    fn below(state: &str, is_draft: bool, status: &str) -> String {
        format!(
            r#"{{"number": 1, "title": "One", "state": "{state}", "isDraft": {is_draft},
                "mergeStateStatus": "{status}", "baseRefName": "main"}}"#
        )
    }

    /// The stack of pull request 2, with 1 below it.
    fn whole_stack() -> Stack {
        let member = |number, title: &str| StackMember {
            number,
            title: title.into(),
        };
        Stack {
            below: vec![member(1, "One")],
            above: vec![member(8, "Eight")],
        }
    }

    fn only_merge_commits() -> serde_json::Value {
        let mut node = mergeable();
        node["repository"]["rebaseMergeAllowed"] = false.into();
        node
    }

    #[test]
    fn says_what_merges_with_a_pull_request_in_a_stack() {
        let node = only_merge_commits();
        assert_eq!(
            stacked_merges(&node, &below("OPEN", false, "CLEAN")),
            Ok(MergeOffer::Ways(vec![Merge {
                method: MergeMethod::Merge,
                base: "main".into(),
                base_merged: None,
                message: None,
                stack: Some(whole_stack()),
                when_ready: false,
            }]))
        );
        let alone = stacked_merges(&node, &below("MERGED", false, "UNKNOWN"));
        assert!(
            matches!(
                &alone,
                Ok(MergeOffer::Ways(ways)) if matches!(
                    &ways[..],
                    [Merge { message: Some(_), stack: Some(stack), .. }] if stack.below.is_empty()
                )
            ),
            "{alone:?}"
        );
        assert_eq!(
            stacked_merges(&node, &below("OPEN", true, "CLEAN")),
            Err(
                "#2 merges with those under it in its stack, which can't all be merged:\n\
                 \n1. #1 One\
                 \n   #1 is a draft\
                 \n2. #2 Two"
                    .into()
            )
        );
    }

    #[test]
    fn offers_to_merge_a_stack_once_all_of_it_is_ready() {
        let blocked = below("OPEN", false, "BLOCKED");
        let mut node = only_merge_commits();
        node["viewerCanEnableAutoMerge"] = false.into();
        node["viewerCanEnableStackAutoMerge"] = true.into();
        assert_eq!(
            stacked_merges(&node, &blocked),
            Ok(MergeOffer::Ways(vec![Merge {
                method: MergeMethod::Merge,
                base: "main".into(),
                base_merged: None,
                message: None,
                stack: Some(whole_stack()),
                when_ready: true,
            }]))
        );
        // As an older server answers, which can't say.
        node["viewerCanEnableStackAutoMerge"] = serde_json::Value::Null;
        assert_eq!(
            stacked_merges(&node, &blocked),
            Err(
                "#2 merges with those under it in its stack, and GitHub blocks merging #1 until \
                 it has the checks and reviews that main requires. It doesn't let you turn on \
                 auto-merge"
                    .into()
            )
        );
    }

    #[test]
    fn names_all_that_the_auto_merge_of_a_stack_covers() {
        let mut node = only_merge_commits();
        node["viewerCanDisableAutoMerge"] = false.into();
        node["viewerCanDisableStackAutoMerge"] = true.into();
        // It is held by the pull request on 2.
        node["stackAutoMergeRequest"] = serde_json::json!({"pullRequest": {"number": 8}});
        assert_eq!(
            stacked_merges(&node, &below("OPEN", false, "BLOCKED")),
            Ok(MergeOffer::TurnOffAutoMerge(AutoMerge {
                covers: vec![1, 2, 8],
                is_stack: true,
            }))
        );
    }

    #[test]
    fn merges_where_github_has_no_stacks() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let gh = fake_gh(
            dir.path(),
            r#"echo "gh: Field 'stack' doesn't exist on type 'PullRequest'" >&2; exit 1"#,
        )?;
        assert!(gh.stack(&reviewed()?)?.is_none());
        Ok(())
    }

    #[test]
    fn waits_for_github_to_merge_a_stack() -> Result<()> {
        const PENDING: &str =
            r#"{"status": "pending", "details": {"message": "Pending", "uuid": "u1"}}"#;
        let merge = |answers: &[&str]| -> Result<(Result<(), String>, String)> {
            let dir = tempfile::tempdir()?;
            let gh = stacked_gh(dir.path(), &mergeable(), "null", answers)?;
            let result = gh.review(&ReviewRequest {
                pull_request: reviewed()?,
                change: ReviewChange::Merge(Merge {
                    method: MergeMethod::Squash,
                    base: "main".into(),
                    base_merged: None,
                    message: Some(MergeMessage {
                        headline: "Merge it".into(),
                        body: "Why".into(),
                    }),
                    stack: Some(Stack {
                        below: vec![],
                        above: vec![],
                    }),
                    when_ready: false,
                }),
            });
            let asked = std::fs::read_to_string(dir.path().join("asked"))?;
            Ok((result.map_err(|error| error.to_string()), asked))
        };
        let merged = r#"{"status": "merged", "details": {"message": "Merged", "sha": "new"}}"#;
        let (result, asked) = merge(&[PENDING, merged])?;
        assert_eq!(result, Ok(()));
        assert_eq!(
            asked.lines().collect::<Vec<_>>(),
            [
                "api repos/me/repo/pulls/2/merge-async --hostname github.com --method PUT \
                 -f sha=head -f merge_method=squash -f merge_action=direct_merge \
                 -f commit_title=Merge it -f commit_message=Why",
                "api repos/me/repo/pulls/2/merge-async/u1 --hostname github.com",
            ]
        );
        let failed = r#"{"status": "failed", "details": {"message": "The stack isn't linear"}}"#;
        assert_eq!(merge(&[failed])?.0, Err("The stack isn't linear".into()));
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
    fn reads_which_files_are_viewed_from_every_page() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let gh = fake_gh(
            dir.path(),
            r#"case "$*" in
  *after=next*) echo '{"data": {"node": {"files": {
    "nodes": [{"path": "c", "viewerViewedState": "UNVIEWED"}],
    "pageInfo": {"hasNextPage": false, "endCursor": "last"}}}}}' ;;
  *) echo '{"data": {"node": {"files": {
    "nodes": [{"path": "a", "viewerViewedState": "VIEWED"},
              {"path": "b", "viewerViewedState": "DISMISSED"}],
    "pageInfo": {"hasNextPage": true, "endCursor": "next"}}}}}' ;;
esac"#,
        )?;
        assert_eq!(
            gh.viewed_files(&reviewed()?)?,
            BTreeMap::from([
                ("a".to_owned(), ViewedState::Viewed),
                ("b".to_owned(), ViewedState::ChangedSince),
                ("c".to_owned(), ViewedState::Unviewed),
            ])
        );
        Ok(())
    }

    #[test]
    fn marks_files_as_viewed_a_batch_at_a_time() -> Result<()> {
        let files: Vec<_> = (0..=MARKED_AT_ONCE)
            .map(|file| format!("{file}.rs"))
            .collect();
        for (viewed, mark) in [(true, "markFileAsViewed"), (false, "unmarkFileAsViewed")] {
            let dir = tempfile::tempdir()?;
            let gh = reviewing_gh(dir.path(), "head", "", THREAD, 0)?;
            gh.mark_viewed(&reviewed()?, &files, viewed)?;
            let sent = changes(dir.path())?;
            assert_eq!(sent.len(), 2, "{sent:?}");
            assert!(sent[0].contains(" -f path1=0.rs -f path2=1.rs"), "{sent:?}");
            assert_eq!(
                sent[1],
                format!(
                    "path1: {mark}(input: {{pullRequestId: $id, path: $path1}}) id=PR_2 -f \
                     path1=20.rs"
                )
            );
        }
        Ok(())
    }

    #[test]
    fn refuses_to_mark_files_of_a_commit_that_is_no_longer_the_head() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let gh = reviewing_gh(dir.path(), "newer", "", THREAD, 0)?;
        let refused = gh.mark_viewed(&reviewed()?, &["a.rs".into()], true);
        assert_eq!(
            refused.map_err(|error| error.to_string()),
            Err("#2 has new commits. Refresh to see them".into())
        );
        assert_eq!(changes(dir.path())?, [""; 0]);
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
            let result = gh.delete_pending_comment(&reviewed()?, "comment");
            assert_eq!(
                result.map_err(|error| error.to_string()).err().as_deref(),
                refused
            );
            assert_eq!(deleted.exists(), refused.is_none());
        }
        Ok(())
    }
}
