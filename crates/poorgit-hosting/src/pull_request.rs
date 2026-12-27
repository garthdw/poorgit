//! Pull requests and the reviews of them, whichever hosting service they are on.

use std::borrow::Borrow;
use std::collections::hash_map::Entry;
use std::collections::{BTreeMap, HashMap};
use std::marker::PhantomData;
use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result, ensure};
use regex::Regex;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use crate::{HostedRepo, OWNER_REPO_URLS, Provider};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum State {
    Open,
    /// Open, but not yet ready for review.
    Draft,
    Merged,
    Closed,
}

/// The state of a pull request's checks taken together, which are those of GitHub's
/// `StatusState`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum Checks {
    Success,
    Pending,
    Failure,
    Error,
    Expected,
}

/// A line of a file in a diff: of its new version, or for a deleted line, of its old one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiffLine {
    New(u32),
    Old(u32),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PullRequest {
    /// The branch it is from, by its name in the repository it is from.
    pub head_ref_name: String,
    /// The owner of the repository it is from: a fork's, for a pull request from one.
    pub head_owner: String,
    pub number: u64,
    pub title: String,
    pub state: State,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checks: Option<Checks>,
    pub url: String,
    /// The service it is on. A cache without it holds GitHub's, the only service whose pull
    /// requests poorgit read when it was written.
    #[serde(default = "github")]
    pub provider: Provider,
}

fn github() -> Provider {
    Provider::GitHub
}

/// An open pull request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Reviewable {
    pub repo: HostedRepo,
    /// What its hosting service knows it by.
    pub id: String,
    pub summary: PullRequest,
    /// Empty once the account is deleted.
    pub author: String,
    /// Its description, as Markdown.
    pub body: String,
    /// The branch it goes into.
    pub base_ref_name: String,
    /// The number of the open pull request whose branch that is, unless they are in a stack
    /// together.
    pub based_on: Option<u64>,
    pub stack: Option<StackEntry>,
    /// The commit of that branch which its hosting service compares it with. GitHub moves it only
    /// with a push to the pull request, so it may be behind `base_tip`.
    pub base: String,
    /// That branch's tip, which it would be merged into.
    pub base_tip: String,
    pub head: String,
    /// Whether it can't be merged as both branches changed the same lines: none while its hosting
    /// service works that out, as after a push to either.
    pub conflicts: Option<bool>,
    /// Whether its hosting service will merge it by itself once it is ready.
    pub auto_merge: bool,
    /// How many comments the user's pending review of it has.
    pub pending: usize,
    /// The commit that the user last submitted a review of.
    #[serde(default)]
    pub reviewed: Option<String>,
}

impl Reviewable {
    /// Whether its branch is in another repository than the one it goes into.
    pub fn is_from_fork(&self) -> bool {
        !(self.summary.head_owner).eq_ignore_ascii_case(&self.repo.owner)
    }
}

/// The place of a pull request in the stack that its hosting service keeps it in.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StackEntry {
    /// The stack's own number in its repository.
    pub number: u64,
    /// The branch that the stack goes into.
    pub base: String,
    /// From 1, the lowest, counting those merged already, as `size` does.
    pub position: usize,
    pub size: usize,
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
    /// What its hosting service knows it by.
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
    /// What its hosting service knows it by.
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

/// Whether the user has viewed a file of a pull request, as its hosting service remembers it.
/// Ordered by which matters most among the files of a directory.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ViewedState {
    Viewed,
    Unviewed,
    /// Viewed, but changed by commits since.
    #[serde(rename = "DISMISSED")]
    ChangedSince,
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

/// How a pull request's commits get into the branch it goes into.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum MergeMethod {
    Merge,
    Squash,
    Rebase,
    /// That of the merge queue of its branch, which merges it in turn.
    Queue,
}

/// What can be done about merging a pull request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MergeOffer {
    /// Merging it in one of these ways, the user's usual one first.
    Ways(Vec<Merge>),
    /// Having it no longer merged by itself.
    TurnOffAutoMerge(AutoMerge),
}

/// Pull requests that their hosting service will merge by itself once they are all ready.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AutoMerge {
    /// Their numbers, the lowest in their stack first.
    pub covers: Vec<u64>,
    pub is_stack: bool,
}

/// A way to merge a pull request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Merge {
    pub method: MergeMethod,
    /// The branch that all it merges go into, which may have changed since the pull request was
    /// listed.
    pub base: String,
    /// The pull request that `base` was the branch of, if it is merged already and the branch is as
    /// it was then, so that what goes into it now gets no further by itself.
    pub base_merged: Option<MergedBase>,
    /// That of the commit it makes: none for a rebase, whose commits keep theirs, for a queue,
    /// which writes its own, or where others merge with it, each by a commit of its own.
    pub message: Option<MergeMessage>,
    pub stack: Option<Stack>,
    /// Whether it waits for the checks and reviews that the branch requires, rather than being
    /// done at once.
    pub when_ready: bool,
}

impl Merge {
    /// Whether the pull request is merged once this is done, not some time later.
    pub fn is_immediate(&self) -> bool {
        !self.when_ready && self.method != MergeMethod::Queue
    }

    /// The numbers of `pull_request` and those that merge with it, the lowest in its stack first.
    pub fn numbers(&self, pull_request: &Reviewable) -> Vec<u64> {
        let below = self.stack.iter().flat_map(|stack| &stack.below);
        below
            .map(|it| it.number)
            .chain([pull_request.summary.number])
            .collect()
    }
}

/// A merged pull request whose branch another still goes into.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MergedBase {
    pub number: u64,
    /// The branch that it was merged into.
    pub into: String,
}

/// Pull requests that each go into the branch of the one below, as their hosting service keeps
/// them together. One merges with all of those below it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stack {
    /// The open ones below a pull request, the lowest first.
    pub below: Vec<StackMember>,
    /// The open ones above it, the lowest first, which stay open once it merges.
    pub above: Vec<StackMember>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StackMember {
    pub number: u64,
    pub title: String,
}

/// A pull request, and what it builds on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BuildsOn {
    /// It as it is now.
    pub pull_request: Reviewable,
    /// The open ones whose branch it goes into. Several can be of one branch, into different ones.
    pub open: Vec<Reviewable>,
    /// The merged one whose branch it goes into, if the branch is as it was then.
    pub merged: Option<MergedBase>,
}

/// Pull requests to keep in a stack from now on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StackLink {
    /// The top of the stack to add them to, or none to make one of them.
    pub on: Option<StackTop>,
    /// The branch that the stack goes into.
    pub base: String,
    /// The lowest first, each going into the branch of the one before.
    pub pull_requests: Vec<StackMember>,
}

impl StackLink {
    /// The numbers of those that it puts in the stack, the lowest first.
    pub fn numbers(&self) -> Vec<u64> {
        self.pull_requests.iter().map(|it| it.number).collect()
    }
}

/// The highest pull request of a stack.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StackTop {
    /// The stack's own number in its repository.
    pub stack: u64,
    pub pull_request: u64,
    pub position: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MergeMessage {
    pub headline: String,
    /// Perhaps empty.
    pub body: String,
}

/// A change to a pull request: to the user's pending review of it, which is started if there is
/// none, merging it now or later, or what it goes into or with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReviewRequest {
    pub pull_request: Reviewable,
    pub change: ReviewChange,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReviewChange {
    Comment {
        place: Place,
        body: String,
    },
    Reply {
        /// The ID of the thread it is to.
        thread: String,
        body: String,
    },
    Submit {
        verdict: Verdict,
        /// Perhaps empty.
        summary: String,
    },
    Merge(Merge),
    TurnOffAutoMerge(AutoMerge),
    /// Having it go into this branch instead.
    ChangeBase(String),
    /// Putting it in a stack with others.
    LinkStack(StackLink),
}

/// A local branch's upstream, as its config names it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Tracking<'a> {
    pub branch: &'a str,
    /// A remote's name, or a URL, as `gh pr checkout` gives a fork's branch.
    pub remote: &'a str,
    /// The upstream's name on that remote.
    pub remote_branch: &'a str,
}

/// lazygit's `GenerateGithubPullRequestMap`: the pull request of each local branch whose upstream
/// is the head of one, by the upstream's name and the owner of its remote's repository, which is
/// a fork's for a pull request from one. The newest of several wins, as they come newest first.
pub fn by_branch<'a>(
    pull_requests: &[PullRequest],
    tracking: impl IntoIterator<Item = Tracking<'a>>,
    remotes: &[(&str, &str)],
) -> Result<HashMap<String, PullRequest>> {
    let mut by_head = HashMap::new();
    for pull_request in pull_requests {
        let key = (
            pull_request.head_owner.to_lowercase(),
            pull_request.head_ref_name.as_str(),
        );
        by_head.entry(key).or_insert(pull_request);
    }
    let mut by_branch = HashMap::new();
    // Reading an owner compiles regexes, and most branches share a remote.
    let mut owners: HashMap<&str, Option<String>> = HashMap::new();
    for tracking in tracking {
        let url = remotes
            .iter()
            .find(|(name, _)| *name == tracking.remote)
            .map_or(tracking.remote, |(_, url)| url);
        let owner = match owners.entry(url) {
            Entry::Occupied(owner) => owner.into_mut(),
            Entry::Vacant(unread) => unread.insert(owner_of_url(url)?),
        };
        let Some(owner) = owner else {
            continue;
        };
        if let Some(pull_request) = by_head.get(&(owner.to_lowercase(), tracking.remote_branch)) {
            by_branch.insert(tracking.branch.to_owned(), (*pull_request).clone());
        }
    }
    Ok(by_branch)
}

/// The owner of the repository at `url`, as lazygit's `GetRepoInfoFromURL` reads it.
fn owner_of_url(url: &str) -> Result<Option<String>> {
    for pattern in OWNER_REPO_URLS {
        if let Some(captures) = Regex::new(pattern)?.captures(url) {
            return Ok(captures
                .name("owner")
                .map(|owner| owner.as_str().to_owned()));
        }
    }
    Ok(None)
}

/// The pull requests last fetched for each repository, by its path, so that they show at
/// startup before a fetch is back.
#[derive(Debug, Clone)]
pub struct Cache<T> {
    path: PathBuf,
    of: PhantomData<fn() -> T>,
}

impl<T: Serialize + DeserializeOwned> Cache<T> {
    /// The file `name` in poorgit's directory of the platform's cache directory.
    pub fn named(name: &str) -> Option<Self> {
        Some(Self::at(poorgit_platform::cache_dir()?.join(name)))
    }

    pub fn at(path: PathBuf) -> Self {
        Self {
            path,
            of: PhantomData,
        }
    }

    /// What was saved last for the repository at `repo`, if anything.
    pub fn load(&self, repo: &Path) -> Result<Option<T>> {
        Ok(self.read()?.remove(&repo_key(repo)))
    }

    pub fn save(&self, repo: &Path, value: T) -> Result<()> {
        // What can't be read is replaced, as it would never be read otherwise.
        let mut by_repo = self.read().unwrap_or_default();
        // Otherwise those of every repository ever opened stay.
        by_repo.retain(|repo, _| Path::new(repo).exists());
        by_repo.insert(repo_key(repo), value);
        let mut json = serde_json::to_string_pretty(&by_repo)?;
        json.push('\n');
        match poorgit_platform::replace_file(&self.path, &json) {
            // As lazygit, which users with a read-only cache asked to fail quietly.
            Err(error) if error.kind() == std::io::ErrorKind::PermissionDenied => Ok(()),
            written => written.with_context(|| format!("writing {}", self.path.display())),
        }
    }

    fn read(&self) -> Result<BTreeMap<String, T>> {
        match std::fs::read(&self.path) {
            Ok(json) if json.is_empty() => Ok(BTreeMap::new()),
            Ok(json) => serde_json::from_slice(&json)
                .with_context(|| format!("reading {}", self.path.display())),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(BTreeMap::new()),
            Err(error) => Err(error).with_context(|| format!("reading {}", self.path.display())),
        }
    }
}

fn repo_key(repo: &Path) -> String {
    repo.to_string_lossy().into_owned()
}

/// `pull_requests` with each stack together, from the lowest up, where the first of it was, and
/// those based on another's branch after it.
pub fn in_stacks(mut pull_requests: Vec<Reviewable>) -> Vec<Reviewable> {
    let mut order = Vec::new();
    for pull_request in &pull_requests {
        let own = stack_of(&pull_requests, pull_request);
        let lowest = below(&pull_requests, &own).pop().unwrap_or(own);
        let mut next = vec![lowest];
        while let Some(stack) = next.pop() {
            let numbers = stack.iter().map(|it| it.summary.number);
            if numbers.clone().any(|number| order.contains(&number)) {
                continue;
            }
            order.extend(numbers.clone());
            // Those on the highest come first, right under it.
            for number in numbers {
                let based = pull_requests.iter().rev();
                let based = based.filter(|it| it.based_on == Some(number));
                next.extend(based.map(|it| stack_of(&pull_requests, it)));
            }
        }
    }
    pull_requests.sort_by_key(|it| order.iter().position(|number| *number == it.summary.number));
    pull_requests
}

/// Those of `pull_requests` in the stack of `pull_request`, from the lowest up: it alone if it is
/// in none.
fn stack_of<'a>(
    pull_requests: &'a [Reviewable],
    pull_request: &'a Reviewable,
) -> Vec<&'a Reviewable> {
    let Some(own) = &pull_request.stack else {
        return vec![pull_request];
    };
    let entries = pull_requests.iter().filter_map(|it| {
        let entry = it.stack.as_ref()?;
        (entry.number == own.number).then_some((entry.position, it))
    });
    let mut entries: Vec<_> = entries.collect();
    entries.sort_by_key(|(position, _)| *position);
    entries.into_iter().map(|(_, it)| it).collect()
}

/// The stacks of `pull_requests`, each perhaps of one, that `stack` is based on, down to the
/// lowest.
fn below<'a>(
    pull_requests: &'a [Reviewable],
    stack: &[&'a Reviewable],
) -> Vec<Vec<&'a Reviewable>> {
    let mut seen = stack.to_vec();
    let mut below = Vec::new();
    let mut lowest = stack.first().copied();
    while let Some(number) = lowest.and_then(|it| it.based_on)
        && let Some(on) = pull_requests.iter().find(|it| it.summary.number == number)
        // Two may each go into the other's branch.
        && !seen.contains(&on)
    {
        let stack = stack_of(pull_requests, on);
        seen.extend(&stack);
        lowest = stack.first().copied();
        below.push(stack);
    }
    below
}

/// How a pull request is drawn in the list, next to those it goes with.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ListPlace {
    /// How many columns are empty before it.
    pub indent: usize,
    /// Whether it is under the one whose branch it goes into, without being in a stack with it.
    pub is_based: bool,
    /// The number of that one, where others of its stack are between them.
    pub on: Option<u64>,
    /// None where no other of its stack is listed.
    pub rail: Option<Rail>,
}

/// The part of the line that joins a stack, whose lowest is listed first.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Rail {
    Lowest,
    Middle,
    Highest,
}

/// The place of `pull_request` in the list of `pull_requests`, which `in_stacks` put in order.
pub fn place_in_list(pull_requests: &[Reviewable], pull_request: &Reviewable) -> ListPlace {
    let stack = stack_of(pull_requests, pull_request);
    let below = below(pull_requests, &stack);
    let is_at = |end: Option<&&Reviewable>| end.is_some_and(|it| *it == pull_request);
    let is_lowest = is_at(stack.first());
    let is_based = is_lowest && !below.is_empty();
    // The mark of each that is based on another, and the rail of each stack.
    let columns: usize = below.iter().map(|it| 1 + usize::from(it.len() > 1)).sum();
    let highest_below = below.first().and_then(|it| it.last());
    ListPlace {
        indent: columns - usize::from(is_based),
        is_based,
        on: pull_request.based_on.filter(|number| {
            is_based && highest_below.is_some_and(|it| it.summary.number != *number)
        }),
        rail: (stack.len() > 1).then(|| match () {
            () if is_lowest => Rail::Lowest,
            () if is_at(stack.last()) => Rail::Highest,
            () => Rail::Middle,
        }),
    }
}

/// The one of `listed` that `pull_request` is based on.
fn listed_below<'a>(listed: &'a [Reviewable], pull_request: &Reviewable) -> Option<&'a Reviewable> {
    let on = pull_request.based_on?;
    listed.iter().find(|it| it.summary.number == on)
}

/// Whether `pull_request` looks from `listed` as if it can be put in a stack. Its hosting service
/// may know better by now, or of others that aren't listed.
pub fn can_stack(listed: &[Reviewable], pull_request: &Reviewable) -> bool {
    stack_link(pull_request, |it| Ok(listed_below(listed, it))).is_ok()
}

/// The ids of those that `pull_request` looks from `listed` as if it would be put in a stack with,
/// the highest first.
pub fn likely_below(listed: &[Reviewable], pull_request: &Reviewable) -> Vec<String> {
    std::iter::successors(listed_below(listed, pull_request), |it| {
        listed_below(listed, it)
    })
    .take_while(|it| it.stack.is_none())
    // Two that go into each other's branches would go on forever.
    .take(listed.len())
    .map(|it| it.id.clone())
    .collect()
}

/// How to put `pull_request` in a stack with those that it builds on, down to the lowest, or to the
/// stack that they build on. `below` gives the open one that another builds on. Fails with why its
/// hosting service wouldn't.
pub fn stack_link<T: Borrow<Reviewable>>(
    pull_request: T,
    mut below: impl FnMut(&Reviewable) -> Result<Option<T>>,
) -> Result<StackLink> {
    let number = pull_request.borrow().summary.number;
    ensure!(
        pull_request.borrow().stack.is_none(),
        "#{number} is in a stack already"
    );
    let mut lowest = pull_request;
    let mut above: Vec<T> = Vec::new();
    let mut top = None;
    while let Some(found) = below(lowest.borrow())? {
        let on = found.borrow().summary.number;
        if let Some(entry) = &found.borrow().stack {
            ensure!(
                entry.position == entry.size,
                "#{} builds on #{on}, and only the highest of a stack can be built on",
                lowest.borrow().summary.number
            );
            top = Some((on, entry.clone()));
            break;
        }
        above.push(std::mem::replace(&mut lowest, found));
        ensure!(
            above.iter().all(|it| it.borrow().summary.number != on),
            "#{on} builds on itself"
        );
    }
    ensure!(
        !above.is_empty() || top.is_some(),
        "#{number} doesn't build on another open pull request. Select the highest one to stack"
    );
    let linked = || (above.iter().chain([&lowest])).map(Borrow::borrow);
    for it in linked() {
        let number = it.summary.number;
        ensure!(
            !it.is_from_fork(),
            "#{number} is from a fork, which can't be in a stack"
        );
        ensure!(
            !it.auto_merge,
            "#{number} is set to merge when it is ready. Turn that off to stack it"
        );
    }
    Ok(StackLink {
        base: (top.as_ref())
            .map_or(&lowest.borrow().base_ref_name, |(_, entry)| &entry.base)
            .clone(),
        on: top.map(|(pull_request, entry)| StackTop {
            stack: entry.number,
            pull_request,
            position: entry.position,
        }),
        pull_requests: (linked().rev())
            .map(|it| StackMember {
                number: it.summary.number,
                title: it.summary.title.clone(),
            })
            .collect(),
    })
}

/// What a pull request's comments list holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Item<'a> {
    Remark(&'a Remark),
    Thread(&'a Thread),
}

/// The remarks on the pull request, then the threads by where they are in it.
pub fn items(threads: &Threads) -> Vec<Item<'_>> {
    let mut by_place: Vec<_> = threads.threads.iter().collect();
    by_place.sort_by_key(|thread| {
        let line = thread.place.lines.map(|(_, last)| match last {
            DiffLine::New(line) | DiffLine::Old(line) => line,
        });
        (&thread.place.path, line)
    });
    let remarks = threads.remarks.iter().map(Item::Remark);
    remarks
        .chain(by_place.into_iter().map(Item::Thread))
        .collect()
}

/// The lines of the diff to show `thread` under: those it is on, with some before where they are
/// few, and the last where they are many. GitHub gives them down to the last it is on.
pub fn code_of(thread: &Thread) -> Vec<&str> {
    let on = match thread.place.lines {
        Some((DiffLine::New(first), DiffLine::New(last)))
        | Some((DiffLine::Old(first), DiffLine::Old(last))) => last.saturating_sub(first) + 1,
        _ => 1,
    };
    let shown = usize::try_from(on).unwrap_or(usize::MAX).clamp(4, 12);
    let lines: Vec<_> = thread
        .code
        .lines()
        .filter(|line| !line.starts_with("@@"))
        .collect();
    lines[lines.len().saturating_sub(shown)..].to_vec()
}

/// `place` as GitHub names lines, such as `src/a.rs R9-R10`.
pub fn place_name(place: &Place) -> String {
    let name = |line| match line {
        DiffLine::New(line) => format!("R{line}"),
        DiffLine::Old(line) => format!("L{line}"),
    };
    let path = &place.path;
    match place.lines {
        None => path.clone(),
        Some((first, last)) if first == last => format!("{path} {}", name(first)),
        Some((first, last)) => format!("{path} {}-{}", name(first), name(last)),
    }
}

/// lazygit's `githubCommitRange`: the commits as a pull request's `/changes/` page names
/// them, one by its hash, several as the commit they start after, then the newest. Where they
/// start where the pull request does, that is `BASE`, as naming the commit it was opened
/// against by its hash gets a page that can't find them.
pub fn commit_range(newest: &str, base: Option<&str>, is_single: bool) -> String {
    if is_single {
        newest.to_owned()
    } else {
        format!("{}..{newest}", base.unwrap_or("BASE"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;

    fn pull_request(head: &str, owner: &str, number: u64) -> PullRequest {
        PullRequest {
            head_ref_name: head.into(),
            head_owner: owner.into(),
            number,
            title: format!("PR {number}"),
            state: State::Open,
            checks: None,
            url: format!("https://github.com/jesseduffield/lazygit/pull/{number}"),
            provider: Provider::GitHub,
        }
    }

    /// lazygit's `TestGenerateGithubPullRequestMap`.
    #[test]
    fn matches_pull_requests_to_branches_by_upstream_and_owner() -> Result<()> {
        let remotes = [
            ("origin", "git@github.com:jesseduffield/lazygit.git"),
            ("contributor", "git@github.com:contributor/lazygit.git"),
        ];
        let tracking = |branch, remote, remote_branch| Tracking {
            branch,
            remote,
            remote_branch,
        };
        let pull_requests = [
            pull_request("feature-branch", "jesseduffield", 42),
            pull_request("fix-bug", "Contributor", 99),
            pull_request("other", "someone-else", 7),
            pull_request("my-branch", "contributor", 55),
            pull_request("renamed", "jesseduffield", 61),
            pull_request("renamed", "jesseduffield", 60),
        ];
        let by_branch = by_branch(
            &pull_requests,
            [
                tracking("feature-branch", "origin", "feature-branch"),
                tracking("fix-bug", "contributor", "fix-bug"),
                tracking("other", "origin", "other"),
                tracking(
                    "my-branch",
                    "https://github.com/contributor/lazygit.git",
                    "my-branch",
                ),
                tracking("local-name", "origin", "renamed"),
            ],
            &remotes,
        )?;
        let mut numbers: Vec<_> = by_branch
            .iter()
            .map(|(branch, pull_request)| (branch.as_str(), pull_request.number))
            .collect();
        numbers.sort();
        assert_eq!(
            numbers,
            [
                ("feature-branch", 42),
                ("fix-bug", 99),
                ("local-name", 61),
                ("my-branch", 55),
            ]
        );
        Ok(())
    }

    #[test]
    fn caches_each_repositorys_pull_requests() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let cache = Cache::at(dir.path().join("poorgit").join("github_pull_requests.json"));
        let (one, two) = (dir.path().join("one"), dir.path().join("two"));
        let (one, two) = (one.as_path(), two.as_path());
        std::fs::create_dir(one)?;
        std::fs::create_dir(two)?;
        assert_eq!(cache.load(one)?, None);
        cache.save(one, vec![pull_request("a", "me", 1)])?;
        cache.save(two, vec![pull_request("b", "me", 2)])?;
        assert_eq!(cache.load(one)?, Some(vec![pull_request("a", "me", 1)]));
        assert_eq!(cache.load(two)?, Some(vec![pull_request("b", "me", 2)]));
        std::fs::write(&cache.path, "{")?;
        assert!(cache.load(one).is_err());
        cache.save(one, Vec::new())?;
        assert_eq!(cache.load(one)?, Some(Vec::new()));
        Ok(())
    }

    #[test]
    fn reads_a_cached_pull_request_without_its_service_as_githubs() -> Result<()> {
        let cached: PullRequest = serde_json::from_str(
            r#"{"headRefName": "a", "headOwner": "me", "number": 1, "title": "PR 1",
                "state": "OPEN", "url": "https://github.com/jesseduffield/lazygit/pull/1"}"#,
        )?;
        assert_eq!(cached, pull_request("a", "me", 1));
        Ok(())
    }

    #[test]
    fn forgets_the_pull_requests_of_repositories_that_are_gone() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let cache = Cache::at(dir.path().join("github_pull_requests.json"));
        let (kept, gone) = (dir.path().join("kept"), dir.path().join("gone"));
        std::fs::create_dir(&kept)?;
        std::fs::create_dir(&gone)?;
        cache.save(&gone, vec![pull_request("a", "me", 1)])?;
        std::fs::remove_dir(&gone)?;
        cache.save(&kept, vec![pull_request("b", "me", 2)])?;
        assert_eq!(
            cache.read()?.into_keys().collect::<Vec<_>>(),
            [repo_key(&kept)]
        );
        Ok(())
    }

    /// The number of a pull request, the one it is based on, and the number of its stack and its
    /// position there.
    type Given = (u64, Option<u64>, Option<(u64, usize)>);

    fn listed(pull_requests: &[Given]) -> Result<Vec<Reviewable>> {
        let remote = "git@github.com:me/repo.git";
        let repo = HostedRepo::of_remote(remote, &BTreeMap::new())?;
        let pull_request = |&(number, based_on, stack): &Given| Reviewable {
            repo: repo.clone(),
            id: String::new(),
            summary: PullRequest {
                head_ref_name: String::new(),
                head_owner: "me".into(),
                number,
                title: String::new(),
                state: State::Open,
                checks: None,
                url: String::new(),
                provider: Provider::GitHub,
            },
            author: String::new(),
            body: String::new(),
            base_ref_name: "main".into(),
            based_on,
            stack: stack.map(|(number, position)| StackEntry {
                number,
                base: String::new(),
                position,
                size: 4,
            }),
            base: String::new(),
            base_tip: String::new(),
            head: String::new(),
            conflicts: None,
            auto_merge: false,
            pending: 0,
            reviewed: None,
        };
        Ok(in_stacks(pull_requests.iter().map(pull_request).collect()))
    }

    /// The list of `pull_requests`, each as its marks and its number.
    fn rows(pull_requests: &[Given]) -> Result<Vec<String>> {
        let listed = listed(pull_requests)?;
        let row = |it| {
            let place = place_in_list(&listed, it);
            let rail = place.rail.map_or("", |rail| match rail {
                Rail::Lowest => "┌",
                Rail::Middle => "│",
                Rail::Highest => "└",
            });
            format!(
                "{}{}{rail}{}{}",
                " ".repeat(place.indent),
                if place.is_based { "↳" } else { "" },
                it.summary.number,
                place.on.map_or(String::new(), |on| format!(" on {on}")),
            )
        };
        Ok(listed.iter().map(row).collect())
    }

    #[test]
    fn lists_one_under_the_one_it_is_based_on() -> Result<()> {
        assert_eq!(
            rows(&[
                (9, None, None),
                (3, Some(2), None),
                (8, None, None),
                (1, None, None),
                (4, Some(1), None),
                (2, Some(1), None),
            ])?,
            ["9", "1", "↳4", "↳2", " ↳3", "8"],
            "where the one updated last was"
        );
        assert_eq!(
            rows(&[(1, Some(2), None), (2, Some(1), None), (3, None, None)])?.len(),
            3,
            "each once, even of two on each other"
        );
        Ok(())
    }

    #[test]
    fn joins_a_stack_from_the_lowest_up() -> Result<()> {
        assert_eq!(
            rows(&[
                (10, Some(7), None),
                (15, Some(9), None),
                (9, None, Some((1, 3))),
                (14, None, Some((2, 2))),
                (7, None, Some((1, 1))),
                (12, Some(11), None),
                (8, None, Some((1, 2))),
                (11, None, None),
                (13, Some(12), Some((2, 1))),
            ])?,
            [
                "┌7",
                "│8",
                "└9",
                " ↳15",
                " ↳10 on 7",
                "11",
                "↳12",
                " ↳┌13",
                "  └14"
            ]
        );
        assert_eq!(
            rows(&[(9, None, Some((1, 4))), (7, None, Some((1, 2)))])?,
            ["┌7", "└9"],
            "without those that aren't listed"
        );
        assert_eq!(
            rows(&[(5, Some(9), None), (9, None, Some((1, 4)))])?,
            ["9", "↳5"],
            "without a rail for one alone"
        );
        Ok(())
    }

    #[test]
    fn guesses_which_pull_requests_are_below_from_the_list() -> Result<()> {
        let mut pull_requests = listed(&[
            (1, None, None),
            (2, Some(1), None),
            (3, Some(2), None),
            (5, None, Some((9, 4))),
            (6, Some(5), None),
            (7, Some(6), None),
            (8, Some(4), None),
            (10, Some(11), None),
            (11, Some(10), None),
        ])?;
        for it in &mut pull_requests {
            it.id = format!("PR_{}", it.summary.number);
        }
        let below = |number| {
            let selected = pull_requests.iter().find(|it| it.summary.number == number);
            selected.map(|it| likely_below(&pull_requests, it))
        };
        let ids = |ids: &[&str]| Some(ids.iter().map(|id| (*id).to_owned()).collect());
        assert_eq!(below(3), ids(&["PR_2", "PR_1"]));
        assert_eq!(below(7), ids(&["PR_6"]), "without the stack they go on");
        assert_eq!(below(8), ids(&[]), "as #4 isn't listed");
        assert_eq!(below(10).map(|it| it.len()), Some(pull_requests.len()));
        Ok(())
    }

    #[test]
    fn links_a_pull_request_with_those_that_it_builds_on() -> Result<()> {
        let mut pull_requests = listed(&[
            (1, None, None),
            (2, Some(1), None),
            (3, Some(2), None),
            (4, None, Some((9, 3))),
            (5, None, Some((9, 4))),
            (6, Some(5), None),
            (7, Some(6), None),
            (8, Some(4), None),
            (10, Some(11), None),
            (11, Some(10), None),
        ])?;
        let link = |pull_requests: &[Reviewable], number| {
            let selected = pull_requests.iter().find(|it| it.summary.number == number);
            let selected = selected.ok_or("not listed")?;
            let below = |it: &Reviewable| Ok(listed_below(pull_requests, it));
            let link = stack_link(selected, below).map_err(|error| error.to_string());
            assert_eq!(can_stack(pull_requests, selected), link.is_ok());
            link.map(|link| {
                let on = link.on.as_ref().map(|top| (top.stack, top.pull_request));
                (link.numbers(), on)
            })
        };
        assert_eq!(link(&pull_requests, 3), Ok((vec![1, 2, 3], None)));
        assert_eq!(
            link(&pull_requests, 2),
            Ok((vec![1, 2], None)),
            "without those on it"
        );
        assert_eq!(link(&pull_requests, 7), Ok((vec![6, 7], Some((9, 5)))));
        for (number, why) in [
            (
                1,
                "#1 doesn't build on another open pull request. Select the highest one to stack",
            ),
            (5, "#5 is in a stack already"),
            (
                8,
                "#8 builds on #4, and only the highest of a stack can be built on",
            ),
            (10, "#10 builds on itself"),
        ] {
            assert_eq!(link(&pull_requests, number), Err(why.into()));
        }

        for it in &mut pull_requests {
            it.auto_merge = matches!(it.summary.number, 1 | 5);
        }
        assert_eq!(
            link(&pull_requests, 3),
            Err("#1 is set to merge when it is ready. Turn that off to stack it".into())
        );
        assert!(
            link(&pull_requests, 6).is_ok(),
            "#5 is in the stack already"
        );
        for it in &mut pull_requests {
            it.summary.head_owner = if it.summary.number == 6 { "fork" } else { "ME" }.into();
        }
        assert_eq!(
            link(&pull_requests, 6),
            Err("#6 is from a fork, which can't be in a stack".into())
        );
        Ok(())
    }

    #[test]
    fn shows_a_thread_under_the_last_lines_of_its_hunk() {
        use DiffLine::{New, Old};
        let hunk: String = (1..=20).map(|line| format!("\n+{line}")).collect();
        let first = |lines| {
            let thread = Thread {
                id: String::new(),
                place: Place {
                    path: "a".into(),
                    lines,
                },
                is_outdated: false,
                code: format!("@@ -0,0 +1,20 @@{hunk}"),
                is_resolved: false,
                comments: Vec::new(),
            };
            code_of(&thread).first().map(ToString::to_string)
        };
        assert_eq!(first(Some((New(20), New(20)))).as_deref(), Some("+17"));
        assert_eq!(first(Some((New(13), New(20)))).as_deref(), Some("+13"));
        assert_eq!(first(Some((New(1), New(20)))).as_deref(), Some("+9"));
        assert_eq!(first(Some((Old(1), New(20)))).as_deref(), Some("+17"));
    }
}
