//! Commits and the refs that point at them, read with gix, as lazygit's commit loader has them.

use std::collections::hash_map::Entry;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::PoisonError;

use anyhow::{Context as _, Result, ensure};
use gix::ObjectId;
use gix::bstr::{BStr, BString, ByteSlice};

use crate::paths::{is_within, nul_separated};
use crate::{File, Head, RemoteTip, Repo, TodoCommand, Worktree};

/// A commit of the commits panel, as lazygit's `models.Commit` has it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Commit {
    pub hash: String,
    pub parents: Vec<String>,
    pub author_name: String,
    pub author_email: String,
    /// Seconds since the epoch.
    pub timestamp: i64,
    pub subject: String,
    /// The tags pointing at it, by short name.
    pub tags: Vec<String>,
    pub status: CommitStatus,
    /// What a todo of the rebase under way does with it.
    pub action: Option<TodoAction>,
    /// Whether it isn't one of `HEAD`'s, but listed with them as the whole graph is.
    pub off_head: bool,
    /// The paths of its changes to the file that the log is filtered by, where that had another
    /// name.
    pub renamed_paths: Vec<BString>,
}

/// Which commits to list, and in what order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct LogOptions<'a> {
    /// The flag of `git log` for the order, or none for the newest first by the time they were
    /// committed, which is the only one that doesn't take reading the whole history.
    pub order: Option<&'a str>,
    /// Whether to list the commits of every ref rather than those of `HEAD`.
    pub whole_graph: bool,
    pub filter: Option<&'a LogFilter>,
    /// The local branch, or hash of the commit, whose log to list in place of `HEAD`'s.
    pub from: Option<&'a str>,
}

/// Which commits a log leaves out.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LogFilter {
    /// Those that don't change the file or directory at this path, relative to the worktree. A
    /// file is followed to the names it had before.
    Path(BString),
    /// Those whose author, as `Name <email>`, doesn't contain this, in any case.
    Author(String),
}

/// What a commit object holds of a `Commit`. The rest depends on the refs.
#[derive(Clone)]
struct CommitContent {
    parents: Vec<String>,
    author_name: String,
    author_email: String,
    timestamp: i64,
    subject: String,
}

impl CommitContent {
    fn decode(commit: &gix::Commit<'_>) -> Result<Self> {
        let author = commit.author()?;
        Ok(Self {
            parents: commit.parent_ids().map(|id| id.to_string()).collect(),
            author_name: author.name.to_str_lossy().into_owned(),
            author_email: author.email.to_str_lossy().into_owned(),
            timestamp: author.time()?.seconds,
            subject: commit.message()?.summary().to_str_lossy().into_owned(),
        })
    }
}

/// The commits decoded so far, since decoding is most of what reading a long history takes.
#[derive(Default)]
pub(crate) struct DecodedCommits {
    contents: HashMap<ObjectId, CommitContent>,
    /// The objects that `git replace` had others stand in for: all that can change what an id
    /// gives.
    replacements: Vec<(ObjectId, ObjectId)>,
}

/// A commit to list, with its `renamed_paths`.
type Listing = (ObjectId, Vec<BString>);

/// Where a commit stands against the upstream and the main branches, or in the rebase,
/// cherry-pick or revert under way.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CommitStatus {
    /// Not on the checked-out branch's upstream.
    Unpushed,
    /// On the upstream, or the branch has none, but not on a main branch.
    Pushed,
    /// On a main branch.
    Merged,
    /// A todo of the rebase under way, still to be done.
    Rebasing,
    /// A todo of the cherry-pick or revert under way, still to be done.
    CherryPickingOrReverting,
    /// The commit what is under way stopped at, failing to apply it.
    Conflicted,
}

/// A rebase todo's command, and its `-C` or `-c` if it has one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TodoAction {
    pub command: TodoCommand,
    pub flag: String,
}

impl Commit {
    /// Whether it is a todo of the rebase under way rather than a commit made.
    pub fn is_todo(&self) -> bool {
        self.action.is_some()
    }

    /// Whether it is a todo that moves a branch rather than one for a commit.
    pub fn is_update_ref(&self) -> bool {
        self.action
            .as_ref()
            .is_some_and(|todo| todo.command == TodoCommand::UpdateRef)
    }

    pub fn is_merge(&self) -> bool {
        self.parents.len() > 1
    }
}

/// A local branch of the branches panel, as lazygit's `models.Branch` has it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Branch {
    /// Its short name, or for a detached `HEAD`, how lazygit names that.
    pub name: String,
    pub hash: String,
    /// Whether it is checked out.
    pub head: bool,
    /// Whether this stands for a detached `HEAD` rather than a branch.
    pub detached: bool,
    /// When its tip was committed, in seconds since the epoch.
    pub timestamp: i64,
    pub upstream: Option<Upstream>,
}

impl Branch {
    /// What git finds its newest commit by, unless it has no commits yet.
    pub fn revision(&self) -> Option<String> {
        match self {
            Self { hash, .. } if hash.is_empty() => None,
            Self { detached: true, .. } => Some(self.hash.clone()),
            _ => Some(format!("refs/heads/{}", self.name)),
        }
    }

    /// Whether it is a ref, rather than a detached `HEAD` or a branch without commits yet.
    pub fn is_real(&self) -> bool {
        !self.detached && !self.hash.is_empty()
    }

    /// The worktree that has it checked out, unless that is the one poorgit has open, as
    /// lazygit's `CheckedOutByOtherWorktree`.
    pub fn other_worktree<'a>(&self, worktrees: &'a [Worktree]) -> Option<&'a Worktree> {
        worktrees
            .iter()
            .filter(|worktree| worktree.branch.as_ref() == Some(&self.name))
            // `git worktree add --force` can check a branch out in several; here comes first.
            .min_by_key(|worktree| !worktree.current)
            .filter(|worktree| !worktree.current)
    }
}

/// The branch a local branch tracks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Upstream {
    /// Its full name, such as `refs/remotes/origin/main`, or on its remote if it isn't stored here.
    pub reference: String,
    /// The remote it is on, as the branch's config names it: a remote, a URL, or `.` for another
    /// local branch.
    pub remote: String,
    /// Its name on that remote, such as `main`.
    pub branch: String,
    pub status: UpstreamStatus,
    /// The commit that a push has to be forced over if the branch is behind, on the upstream or
    /// wherever else the branch is pushed, if it is stored here.
    pub push_replaces: Option<RemoteTip>,
}

impl Upstream {
    /// Whether it is another local branch, rather than a remote's.
    pub fn is_local(&self) -> bool {
        self.remote == "."
    }

    /// Whether its commits are there to compare with, reset to or rebase onto.
    pub fn is_stored(&self) -> bool {
        matches!(self.status, UpstreamStatus::Tracking { .. })
    }

    /// Its short name, such as `origin/main`.
    pub fn name(&self) -> &str {
        short_ref_name(&self.reference)
    }
}

/// The name of a branch or tag without the `refs/heads/`, `refs/remotes/` or `refs/tags/` of its
/// full one.
pub fn short_ref_name(reference: &str) -> &str {
    ["refs/heads/", "refs/remotes/", "refs/tags/"]
        .iter()
        .find_map(|prefix| reference.strip_prefix(prefix))
        .unwrap_or(reference)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UpstreamStatus {
    /// It no longer exists.
    Gone,
    /// Its remote's branches aren't stored here, as those of one given by its URL aren't.
    NotStored,
    /// The commits each has that the other hasn't.
    Tracking { ahead: usize, behind: usize },
}

/// The branches of the stack below `current` that point at each of `commits`, which a rebase
/// with `rebase.updateRefs` moves, as lazygit's `updateRefBranches`: not `current` itself nor a
/// main branch, nor one at the first commit, whose update-ref poorgit's sequence editor takes
/// out, nor one checked out in another worktree, which git leaves be. A commit merged into a
/// main branch, its remote one or the local one, has none.
pub fn update_ref_branches(
    commits: &[Commit],
    branches: &[Branch],
    current: Option<&str>,
    main_branches: &[String],
    worktrees: &[Worktree],
) -> Vec<Vec<String>> {
    let Some(first) = commits.iter().find(|commit| !commit.off_head) else {
        return Vec::new();
    };
    let mut by_hash: HashMap<&str, Vec<String>> = HashMap::new();
    for branch in branches {
        if is_stack_branch(branch, current, main_branches)
            && branch.hash != first.hash
            && branch.other_worktree(worktrees).is_none()
        {
            by_hash
                .entry(&branch.hash)
                .or_default()
                .push(branch.name.clone());
        }
    }
    let merged_locally = merged_into_local_main_branch(commits, branches, main_branches);
    commits
        .iter()
        .map(|commit| {
            if commit.off_head
                || commit.status == CommitStatus::Merged
                || merged_locally.contains(commit.hash.as_str())
            {
                return Vec::new();
            }
            by_hash
                .get(commit.hash.as_str())
                .cloned()
                .unwrap_or_default()
        })
        .collect()
}

/// The hashes of `commits` whose line marks them as the head of a branch of the stack below
/// `current`, as lazygit's `branchHeadsToVisualize`: not a merged commit, nor without
/// `updates_refs` the first, which the checked-out branch is at too, nor with `updates_refs` a
/// todo, whose update-ref shows the branch instead.
pub fn stack_branch_heads(
    commits: &[Commit],
    branches: &[Branch],
    current: Option<&str>,
    main_branches: &[String],
    updates_refs: bool,
) -> HashSet<String> {
    let mut own = commits.iter().filter(|commit| !commit.off_head);
    let first = own.next().map(|commit| commit.hash.as_str());
    let heads: HashSet<&str> = branches
        .iter()
        .filter(|branch| {
            is_stack_branch(branch, current, main_branches)
                && (updates_refs || Some(branch.hash.as_str()) != first)
        })
        .map(|branch| branch.hash.as_str())
        .collect();
    let merged_locally = merged_into_local_main_branch(commits, branches, main_branches);
    commits
        .iter()
        .filter(|commit| {
            heads.contains(commit.hash.as_str())
                && !commit.off_head
                && commit.status != CommitStatus::Merged
                && !merged_locally.contains(commit.hash.as_str())
                && !(commit.is_todo() && updates_refs)
        })
        .map(|commit| commit.hash.clone())
        .collect()
}

/// Whether `branch` can be one of the stack below `current`, as lazygit's `IsStackBranch`: the
/// branch checked out and the main branches add nothing to a stack of local branches.
fn is_stack_branch(branch: &Branch, current: Option<&str>, main_branches: &[String]) -> bool {
    branch.is_real()
        && current != Some(branch.name.as_str())
        && !main_branches.contains(&branch.name)
}

/// Those of `commits` a local main branch has that their status doesn't call merged, which goes
/// by a main branch's remote one: merged locally but not pushed, as lazygit's
/// `CommitsMergedIntoLocalMainBranch` finds them among the commits loaded.
fn merged_into_local_main_branch<'a>(
    commits: &'a [Commit],
    branches: &[Branch],
    main_branches: &[String],
) -> HashSet<&'a str> {
    let unmerged: HashMap<&str, &Commit> = commits
        .iter()
        .filter(|commit| !commit.is_todo() && commit.status != CommitStatus::Merged)
        .map(|commit| (commit.hash.as_str(), commit))
        .collect();
    let mut merged = HashSet::new();
    // The parents of a merged commit are merged too, so the walk stops at one.
    let mut pending: Vec<&str> = branches
        .iter()
        .filter(|branch| main_branches.contains(&branch.name))
        .map(|branch| branch.hash.as_str())
        .collect();
    while let Some(hash) = pending.pop() {
        let Some(commit) = unmerged.get(hash) else {
            continue;
        };
        if merged.insert(commit.hash.as_str()) {
            pending.extend(commit.parents.iter().map(String::as_str));
        }
    }
    merged
}

/// A remote, with the branches fetched from it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Remote {
    pub name: String,
    /// Where it is fetched from.
    pub url: String,
    pub branches: Vec<RemoteBranch>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteBranch {
    /// Its name on the remote, such as `main`.
    pub name: String,
    pub hash: String,
    pub timestamp: i64,
}

/// A tag, as lazygit's tags panel lists it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Tag {
    pub name: String,
    /// The commit it tags.
    pub hash: String,
    /// The first line of an annotated tag's message, or of a lightweight tag's commit's, as
    /// `git tag -n` shows it.
    pub message: String,
}

/// The files a commit changes, and the commit they are changed from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommitChanges {
    /// The first parent, or `None` for a root commit.
    pub parent: Option<String>,
    pub files: Vec<crate::File>,
    /// What each file was and is, by path, so that it is the same only for the same change.
    pub versions: BTreeMap<BString, String>,
}

/// How many lines a change to a file adds and deletes, as `git diff --numstat` counts them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LineCounts {
    pub added: u64,
    pub deleted: u64,
}

/// How a branch has moved on from the main branch it came from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MainComparison {
    /// The main branch's full ref name.
    pub main: String,
    /// The newest commit the branch shares with the main branch.
    pub merge_base: String,
    /// The branch's commit.
    pub tip: String,
    /// How many commits the branch has that the main branch hasn't.
    pub ahead: usize,
    /// How many commits the main branch has that the branch hasn't.
    pub behind: usize,
}

/// An entry of a ref's reflog, as `git log -g` lists it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReflogEntry {
    /// What the ref was set to.
    pub hash: String,
    /// When, in seconds since the epoch.
    pub timestamp: i64,
    /// Why, such as `checkout: moving from main to topic`, or a stash's `On main: message`.
    pub message: String,
    /// The commit that `git commit --amend` replaced with this one, if that is why, unless the
    /// repository keeps its refs in a reftable.
    pub amends: Option<String>,
}

/// Commit `hash` with all that it was amended to or from, by what `reflog` records of it.
pub fn amended_versions<'a>(reflog: &'a [ReflogEntry], hash: &'a str) -> Vec<&'a str> {
    let amended: Vec<[&str; 2]> = reflog
        .iter()
        .filter_map(|entry| Some([entry.amends.as_deref()?, entry.hash.as_str()]))
        .collect();
    let mut versions = vec![hash];
    let mut next = 0;
    while let Some(&version) = versions.get(next) {
        for pair in amended.iter().filter(|pair| pair.contains(&version)) {
            for other in pair {
                if !versions.contains(other) {
                    versions.push(other);
                }
            }
        }
        next += 1;
    }
    versions
}

/// Every ref, `HEAD` among them, with the commit it points at, and what `HEAD` is: read once
/// for a refresh, whose reads of commits, branches and remotes all look refs up.
pub struct Refs {
    map: RefMap,
    head: Head,
}

impl Refs {
    pub fn head(&self) -> &Head {
        &self.head
    }

    /// Fails unless there is a `reference`, a full name.
    pub fn ensure_has(&self, reference: &str) -> Result<()> {
        ensure!(
            self.map.contains_key(reference.as_bytes().as_bstr()),
            "there is no {reference}"
        );
        Ok(())
    }

    /// The commit that `reference`, a full name, points at.
    pub(crate) fn commit(&self, reference: &str) -> Option<ObjectId> {
        self.map.get(reference.as_bytes().as_bstr()).copied()
    }

    /// The tip of local branch `name`, or the commit whose hash that is.
    pub(crate) fn branch_or_commit(&self, name: &str) -> Result<ObjectId> {
        match self.commit(&format!("refs/heads/{name}")) {
            Some(tip) => Ok(tip),
            None => Ok(ObjectId::from_hex(name.as_bytes())?),
        }
    }

    /// The refs whose full names start with `prefix`, by the rest of it.
    pub(crate) fn under(&self, prefix: &str) -> impl Iterator<Item = (&[u8], ObjectId)> {
        self.map.iter().filter_map(move |(name, &commit)| {
            Some((name.strip_prefix(prefix.as_bytes())?, commit))
        })
    }

    /// The short names of the local branches.
    pub(crate) fn local_branches(&self) -> impl Iterator<Item = &str> {
        self.map
            .keys()
            .filter_map(|name| name.strip_prefix(b"refs/heads/")?.to_str().ok())
    }

    /// The full name of the checked-out branch, if it has no commits yet.
    fn unborn_branch(&self) -> Option<BString> {
        match &self.head {
            Head::Branch(name) if !self.map.contains_key(b"HEAD".as_bstr()) => {
                Some(format!("refs/heads/{name}").into())
            }
            _ => None,
        }
    }
}

pub(crate) type RefMap = HashMap<BString, ObjectId>;

/// The commits that stand somewhere, of those listed.
struct Statuses {
    /// Those not on a main branch, if there is one.
    unmerged: Option<HashSet<ObjectId>>,
    unpushed: HashSet<ObjectId>,
    off_head: HashSet<ObjectId>,
}

impl Statuses {
    fn of(&self, id: &ObjectId) -> CommitStatus {
        match &self.unmerged {
            Some(unmerged) if !unmerged.contains(id) => CommitStatus::Merged,
            _ if self.unpushed.contains(id) => CommitStatus::Unpushed,
            _ => CommitStatus::Pushed,
        }
    }
}

impl Repo {
    /// Up to `limit` commits of `HEAD`, newest first as `git log` lists them, each with its
    /// status against the checked-out branch's upstream and the first of `main_branches` that
    /// exists, as lazygit's `GetCommits`.
    pub fn commits(
        &self,
        refs: &Refs,
        limit: usize,
        main_branches: &[String],
    ) -> Result<Vec<Commit>> {
        self.log(refs, LogOptions::default(), limit, main_branches)
    }

    /// As `commits`, but those that `options` say. The commits of the whole graph that aren't
    /// `HEAD`'s count as pushed, or merged where a main branch has them. Those of another branch
    /// stand against its upstream.
    pub fn log(
        &self,
        refs: &Refs,
        options: LogOptions,
        limit: usize,
        main_branches: &[String],
    ) -> Result<Vec<Commit>> {
        let upstream = self.head_branch_upstream(&refs.head, &refs.map);
        let head = refs.map.get(b"HEAD".as_bstr()).copied();
        if options.whole_graph {
            return self.whole_graph(&refs.map, head, upstream, options, limit, main_branches);
        }
        let (tip, upstream) = match options.from {
            None => (head, upstream),
            Some(from) => (
                Some(refs.branch_or_commit(from)?),
                self.head_branch_upstream(&Head::Branch(from.to_owned()), &refs.map),
            ),
        };
        let Some(tip) = tip else {
            return Ok(Vec::new());
        };
        let mut commits = self.commits_from(
            &refs.map,
            tip,
            None,
            upstream,
            options,
            limit,
            main_branches,
        )?;
        if options.from.is_some() {
            let off_head = self.reachable([tip], head.as_slice())?;
            let off_head: HashSet<String> = off_head.iter().map(ToString::to_string).collect();
            for commit in &mut commits {
                commit.off_head = off_head.contains(&commit.hash);
            }
        }
        Ok(commits)
    }

    /// How many commits of `from`, as `LogOptions::from` has it, come before `commit` in its log,
    /// at most.
    pub fn commits_above(&self, refs: &Refs, from: &str, commit: &str) -> Result<usize> {
        let commit = ObjectId::from_hex(commit.as_bytes())?;
        let above = self.reachable([refs.branch_or_commit(from)?], &[commit])?;
        Ok(above.len())
    }

    /// The commits of `reference`, a full ref name such as `refs/heads/topic`, that aren't of
    /// `hidden`, another, as `commits` has `HEAD`'s, for lazygit's sub-commits view: against a local
    /// branch's upstream, and a remote branch or tag counting them all pushed, as it has none.
    /// The whole graph that `options` may ask for doesn't apply to it.
    pub fn ref_commits(
        &self,
        refs: &Refs,
        reference: &str,
        hidden: Option<&str>,
        options: LogOptions,
        limit: usize,
        main_branches: &[String],
    ) -> Result<Vec<Commit>> {
        let Some(&tip) = refs.map.get(reference.as_bytes().as_bstr()) else {
            ensure!(
                refs.unborn_branch().is_some_and(|name| name == reference),
                "there is no {reference}"
            );
            return Ok(Vec::new());
        };
        let upstream = self
            .upstream(reference.as_bytes().as_bstr())
            .and_then(|upstream| refs.map.get(&upstream).copied());
        let hidden = hidden
            .map(|hidden| {
                let tip = refs.map.get(hidden.as_bytes().as_bstr());
                tip.with_context(|| format!("there is no {hidden}"))
            })
            .transpose()?;
        self.commits_from(
            &refs.map,
            tip,
            hidden,
            upstream,
            options,
            limit,
            main_branches,
        )
    }

    /// The commits from `head` that aren't of `hidden`, as `options` has them, at most `limit`,
    /// each with its status against `upstream`, the upstream of the branch they are of, if it has one, and
    /// `main_branches`.
    #[expect(clippy::too_many_arguments)]
    fn commits_from(
        &self,
        refs: &RefMap,
        head: ObjectId,
        hidden: Option<&ObjectId>,
        upstream: Option<ObjectId>,
        options: LogOptions,
        limit: usize,
        main_branches: &[String],
    ) -> Result<Vec<Commit>> {
        let mains = self.main_branch_tips(refs, main_branches);
        let unmerged = (!mains.is_empty())
            .then(|| self.reachable([head], &mains))
            .transpose()?;
        let listed = match (options.order, options.filter) {
            (None, None) => (self.gix.rev_walk([head]))
                .with_hidden(hidden.copied())
                .sorting(gix::revision::walk::Sorting::ByCommitTime(
                    gix::traverse::commit::simple::CommitTimeOrder::NewestFirst,
                ))
                .all()?
                .take(limit)
                .map(|info| Ok((info?.id, Vec::new())))
                .collect::<Result<_>>()?,
            _ => {
                let mut revisions = vec![head.to_string()];
                revisions.extend(hidden.map(|hidden| format!("^{hidden}")));
                self.list(revisions, options, limit)?
            }
        };
        let statuses = Statuses {
            unmerged,
            unpushed: self.unpushed_to(head, upstream, mains)?,
            off_head: HashSet::new(),
        };
        self.read_commits(refs, listed, &statuses)
    }

    /// The commits of every ref and of `head`, at most `limit`, as `git log --all` lists them. By
    /// date where `options` don't say, as `HEAD` has to come before the rest of its commits.
    fn whole_graph(
        &self,
        refs: &RefMap,
        head: Option<ObjectId>,
        upstream: Option<ObjectId>,
        options: LogOptions,
        limit: usize,
        main_branches: &[String],
    ) -> Result<Vec<Commit>> {
        let mains = self.main_branch_tips(refs, main_branches);
        let options = LogOptions {
            order: options.order.or(Some("--date-order")),
            ..options
        };
        let listed = self.list(vec!["--all".to_owned()], options, limit)?;
        // Walking what `tips` have takes less than walking what every ref has and they don't.
        let not_of = |tips: &[ObjectId]| -> Result<HashSet<ObjectId>> {
            let theirs = self.reachable(tips.iter().copied(), &[])?;
            let ids = listed.iter().map(|(id, _)| *id);
            Ok(ids.filter(|id| !theirs.contains(id)).collect())
        };
        let statuses = Statuses {
            unmerged: (!mains.is_empty()).then(|| not_of(&mains)).transpose()?,
            off_head: not_of(head.as_slice())?,
            unpushed: match head {
                Some(head) => self.unpushed_to(head, upstream, mains)?,
                None => HashSet::new(),
            },
        };
        self.read_commits(refs, listed, &statuses)
    }

    /// The first `limit` commits of `revisions` that `options` ask for.
    fn list(
        &self,
        revisions: Vec<String>,
        options: LogOptions,
        limit: usize,
    ) -> Result<Vec<Listing>> {
        let mut args: Vec<String> = options.order.map(str::to_owned).into_iter().collect();
        match options.filter {
            Some(LogFilter::Path(path)) => {
                args.extend(revisions);
                return self.follow(&args, path, limit);
            }
            Some(LogFilter::Author(author)) => args.extend([
                "--fixed-strings".to_owned(),
                "--regexp-ignore-case".to_owned(),
                format!("--author={author}"),
            ]),
            None => {}
        }
        args.extend(revisions);
        let listed = self.rev_list(&args, limit)?;
        Ok(listed.into_iter().map(|id| (id, Vec::new())).collect())
    }

    /// The first `limit` commits that `git log` lists for `args` that change `path`, also under
    /// the names it had before.
    fn follow(&self, args: &[String], path: &BString, limit: usize) -> Result<Vec<Listing>> {
        let limit = (limit != usize::MAX).then(|| format!("--max-count={limit}"));
        let options = [
            "log",
            "--follow",
            "--name-status",
            "-z",
            "--format=%H",
            "--no-show-signature",
        ];
        let options: Vec<&str> = (options.into_iter())
            .chain(limit.as_deref())
            .chain(args.iter().map(String::as_str))
            .chain(["--"])
            .collect();
        let log = self.git_on_paths(self.reading(&options), &[path])?;
        let mut listed: Vec<Listing> = Vec::new();
        let mut fields = nul_separated(&log);
        while let Some(field) = fields.next() {
            // A newline comes between a commit and its first status.
            let field = field.trim_start();
            if let Ok(id) = ObjectId::from_hex(field) {
                listed.push((id, Vec::new()));
                continue;
            }
            let (_, paths) = (listed.last_mut()).context("couldn't read what git log printed")?;
            let is_rename_or_copy = matches!(field.first(), Some(b'R' | b'C'));
            let count = if is_rename_or_copy { 2 } else { 1 };
            paths.extend(fields.by_ref().take(count).map(BString::from));
        }
        let path = path.strip_suffix(b"/").unwrap_or(path).as_bstr();
        for (_, paths) in &mut listed {
            if (paths.iter()).all(|changed| is_within(changed.as_bstr(), path)) {
                paths.clear();
            }
        }
        Ok(listed)
    }

    /// The commits that `git rev-list` lists for `args`, the first `limit` of them.
    pub(crate) fn rev_list(&self, args: &[String], limit: usize) -> Result<Vec<ObjectId>> {
        let limit = (limit != usize::MAX).then(|| format!("--max-count={limit}"));
        let command = ["rev-list".to_owned()].into_iter().chain(limit);
        let args: Vec<String> = command.chain(args.iter().cloned()).collect();
        self.reading([args.as_slice(), &["--".to_owned()]].concat())
            .stdout()?
            .lines()
            .map(|hash| Ok(ObjectId::from_hex(hash)?))
            .collect()
    }

    fn main_branch_tips(&self, refs: &RefMap, main_branches: &[String]) -> Vec<ObjectId> {
        self.main_branch_refs(refs, main_branches)
            .into_iter()
            .map(|(_, tip)| tip)
            .collect()
    }

    /// The commits from `head` that neither `upstream` nor `mains` have. Without an upstream,
    /// `git rev-list branch@{u}` fails, and lazygit counts every commit as pushed.
    fn unpushed_to(
        &self,
        head: ObjectId,
        upstream: Option<ObjectId>,
        mains: Vec<ObjectId>,
    ) -> Result<HashSet<ObjectId>> {
        let Some(upstream) = upstream else {
            return Ok(HashSet::new());
        };
        let hidden: Vec<ObjectId> = std::iter::once(upstream).chain(mains).collect();
        self.reachable([head], &hidden)
    }

    fn read_commits(
        &self,
        refs: &RefMap,
        listed: Vec<Listing>,
        statuses: &Statuses,
    ) -> Result<Vec<Commit>> {
        let mut tags: HashMap<ObjectId, Vec<String>> = HashMap::new();
        for (name, id) in refs {
            if let Some(tag) = name.strip_prefix(b"refs/tags/") {
                tags.entry(*id)
                    .or_default()
                    .push(tag.to_str_lossy().into_owned());
            }
        }
        for names in tags.values_mut() {
            names.sort();
        }
        let mut decoded = (self.decoded_commits.lock()).unwrap_or_else(PoisonError::into_inner);
        let replacements: Vec<_> = self.gix.objects.store_ref().replacements().collect();
        if decoded.replacements != replacements {
            *decoded = DecodedCommits {
                contents: HashMap::new(),
                replacements,
            };
        }
        let mut commits = Vec::with_capacity(listed.len());
        for (id, renamed_paths) in listed {
            let content = match decoded.contents.entry(id) {
                Entry::Occupied(entry) => entry.into_mut(),
                Entry::Vacant(entry) => {
                    entry.insert(CommitContent::decode(&self.gix.find_commit(id)?)?)
                }
            };
            let CommitContent {
                parents,
                author_name,
                author_email,
                timestamp,
                subject,
            } = content.clone();
            commits.push(Commit {
                hash: id.to_string(),
                parents,
                author_name,
                author_email,
                timestamp,
                subject,
                tags: tags.get(&id).cloned().unwrap_or_default(),
                status: statuses.of(&id),
                action: None,
                off_head: statuses.off_head.contains(&id),
                renamed_paths,
            });
        }
        Ok(commits)
    }

    /// The commit whose whole hash is `hash`.
    pub(crate) fn find_commit(&self, hash: &str) -> Result<gix::Commit<'_>> {
        Ok(self.gix.find_commit(ObjectId::from_hex(hash.as_bytes())?)?)
    }

    /// The files commit `hash` changes from its first parent, or from nothing for a root
    /// commit, as `git diff --name-status --find-renames` lists them: each with its status
    /// first in `short_status`, sorted by path.
    pub fn commit_files(&self, hash: &str, rename_threshold: u32) -> Result<CommitChanges> {
        let commit = self.find_commit(hash)?;
        let parent = commit.parent_ids().next().map(|id| id.detach());
        self.changes(parent, &commit, rename_threshold)
    }

    /// The files changed from commit `base`, or from nothing, to commit `hash`, as `commit_files`
    /// lists them.
    pub fn changes_between(
        &self,
        base: Option<&str>,
        hash: &str,
        rename_threshold: u32,
    ) -> Result<CommitChanges> {
        let base = base
            .map(|base| ObjectId::from_hex(base.as_bytes()))
            .transpose()?;
        self.changes(base, &self.find_commit(hash)?, rename_threshold)
    }

    /// The files changed from commit `base`, or from nothing, to `commit`, as `commit_files`
    /// lists them.
    fn changes(
        &self,
        base: Option<ObjectId>,
        commit: &gix::Commit<'_>,
        rename_threshold: u32,
    ) -> Result<CommitChanges> {
        use gix::object::tree::EntryKind;
        use gix::object::tree::diff::ChangeDetached;
        let old_tree = match base {
            Some(base) => self.gix.find_commit(base)?.tree()?,
            None => self.gix.empty_tree(),
        };
        let mut options = gix::diff::Options::default();
        options
            .track_path()
            .track_rewrites(Some(gix::diff::Rewrites {
                percentage: Some(rename_threshold as f32 / 100.0),
                ..gix::diff::Rewrites::default()
            }));
        // git reports a change of the executable bit as a modification, not a type change.
        let kind = |mode: gix::object::tree::EntryMode| match mode.kind() {
            EntryKind::BlobExecutable => EntryKind::Blob,
            kind => kind,
        };
        let mut files = Vec::new();
        let mut versions = BTreeMap::new();
        for change in self
            .gix
            .diff_tree_to_tree(&old_tree, &commit.tree()?, options)?
        {
            let version = match &change {
                ChangeDetached::Addition { id, entry_mode, .. } => format!("{entry_mode:?} {id}"),
                ChangeDetached::Deletion { id, entry_mode, .. } => format!("-{entry_mode:?} {id}"),
                ChangeDetached::Modification {
                    previous_entry_mode: from_mode,
                    previous_id: from,
                    entry_mode,
                    id,
                    ..
                } => format!("{from_mode:?} {from} {entry_mode:?} {id}"),
                ChangeDetached::Rewrite {
                    source_location,
                    source_entry_mode: from_mode,
                    source_id: from,
                    entry_mode,
                    id,
                    ..
                } => format!("{from_mode:?} {from} {entry_mode:?} {id} {source_location}"),
            };
            let (path, previous_path, status) = match change {
                ChangeDetached::Addition {
                    location,
                    entry_mode,
                    ..
                } if !entry_mode.is_tree() => (location, None, b'A'),
                ChangeDetached::Deletion {
                    location,
                    entry_mode,
                    ..
                } if !entry_mode.is_tree() => (location, None, b'D'),
                ChangeDetached::Modification {
                    location,
                    previous_entry_mode,
                    entry_mode,
                    ..
                } if !entry_mode.is_tree() => {
                    let status = if kind(previous_entry_mode) == kind(entry_mode) {
                        b'M'
                    } else {
                        b'T'
                    };
                    (location, None, status)
                }
                ChangeDetached::Rewrite {
                    source_location,
                    location,
                    copy,
                    entry_mode,
                    ..
                } if !entry_mode.is_tree() => (
                    location,
                    Some(source_location),
                    if copy { b'C' } else { b'R' },
                ),
                _ => continue,
            };
            versions.insert(path.clone(), version);
            files.push(File {
                previous_path,
                ..File::new(path, [status, b' '])
            });
        }
        files.sort_by(|a, b| a.path.cmp(&b.path));
        Ok(CommitChanges {
            parent: base.map(|id| id.to_string()),
            files,
            versions,
        })
    }

    /// How many lines commit `hash` changes in each file `commit_files` lists, by path, or `None`
    /// for a binary file.
    pub fn commit_line_counts(
        &self,
        hash: &str,
        rename_threshold: u32,
    ) -> Result<BTreeMap<BString, Option<LineCounts>>> {
        self.line_counts(
            &["--root", "--diff-merges=first-parent", hash],
            &[],
            rename_threshold,
        )
    }

    /// How many lines change from commit `base` to commit `hash` in each file `changes_between`
    /// lists, or in those at `paths` if there are any, by path, or `None` for a binary file.
    pub fn line_counts_between(
        &self,
        base: &str,
        hash: &str,
        paths: &[&BStr],
        rename_threshold: u32,
        ignore_whitespace: bool,
    ) -> Result<BTreeMap<BString, Option<LineCounts>>> {
        let mut args = vec![base, hash];
        if ignore_whitespace {
            args.insert(0, "--ignore-all-space");
        }
        self.line_counts(&args, paths, rename_threshold)
    }

    /// How many lines `git diff-tree` with `options` and revisions changes in each file, by path,
    /// or `None` for a binary file.
    fn line_counts(
        &self,
        options: &[&str],
        paths: &[&BStr],
        rename_threshold: u32,
    ) -> Result<BTreeMap<BString, Option<LineCounts>>> {
        let renames = format!("--find-renames={rename_threshold}%");
        let mut args = vec![
            "diff-tree",
            "-r",
            "--no-commit-id",
            "--numstat",
            "-z",
            &renames,
        ];
        args.extend_from_slice(options);
        args.push("--");
        let diff = if paths.is_empty() {
            self.reading(&args).stdout()?
        } else {
            self.git_on_paths(self.reading(&args), paths)?
        };
        let mut counts = BTreeMap::new();
        let mut fields = nul_separated(&diff);
        while let Some(field) = fields.next() {
            let mut columns = field.splitn_str(3, "\t");
            let mut count = || columns.next()?.to_str().ok()?.parse::<u64>().ok();
            let lines = count()
                .zip(count())
                .map(|(added, deleted)| LineCounts { added, deleted });
            // A rename leaves the path empty and gives the old one, then the new, as fields
            // of their own.
            let path = match columns.next().filter(|path| !path.is_empty()) {
                Some(path) => path,
                None => fields
                    .nth(1)
                    .context("couldn't read what git diff-tree printed")?,
            };
            counts.insert(path.into(), lines);
        }
        Ok(counts)
    }

    /// The local branches, the checked-out one first and the rest newest first, as lazygit's
    /// `git.localBranchSortOrder: date` lists them. A detached `HEAD` comes first in place of a
    /// branch.
    pub fn branches(&self, refs: &Refs) -> Result<Vec<Branch>> {
        let head = &refs.head;
        let unborn = refs.unborn_branch();
        let refs = &refs.map;
        let commit_graph = self.gix.commit_graph_if_enabled()?;
        // Without a commit-graph, counting in a graph of commits walks to the first one, which
        // takes far longer than the walks for branches close to their upstreams.
        let mut graph = commit_graph
            .as_ref()
            .map(|commit_graph| {
                self.gix
                    .revision_graph_with_commit_graph(Some(commit_graph))
            })
            .transpose()?;
        let mut ahead_and_behind = |tip: ObjectId, upstream: ObjectId| -> Result<_> {
            let Some(graph) = &mut graph else {
                return Ok((
                    self.reachable([tip], &[upstream])?.len(),
                    self.reachable([upstream], &[tip])?.len(),
                ));
            };
            let counts = self
                .gix
                .ahead_behind_counts_with_graph(tip, upstream, graph)?;
            Ok((counts.ahead, counts.behind))
        };
        let mut branches = Vec::new();
        let tips = refs.iter().map(|(name, &id)| (name, Some(id)));
        for (name, id) in tips.chain(unborn.iter().map(|name| (name, None))) {
            let Some(short) = name.strip_prefix(b"refs/heads/") else {
                continue;
            };
            let short = short.to_str_lossy().into_owned();
            let tracked = self
                .upstream(name.as_bstr())
                .zip(self.tracked(name.as_bstr()));
            let upstream = tracked.map(|(upstream, (remote, merge))| -> Result<_> {
                let status = match refs.get(&upstream) {
                    None => UpstreamStatus::Gone,
                    Some(&tracked) => {
                        let (ahead, behind) = match id {
                            Some(id) => ahead_and_behind(id, tracked)?,
                            None => (0, self.reachable([tracked], &[])?.len()),
                        };
                        UpstreamStatus::Tracking { ahead, behind }
                    }
                };
                Ok(Upstream {
                    reference: upstream.to_string(),
                    remote,
                    branch: short_ref_name(&merge).to_owned(),
                    push_replaces: match status {
                        UpstreamStatus::Tracking { behind, .. } if behind > 0 => {
                            self.stored_push_tip(&short, refs)
                        }
                        _ => None,
                    },
                    status,
                })
            });
            branches.push(Branch {
                head: matches!(head, Head::Branch(branch) if *branch == short),
                name: short,
                hash: id.map_or_else(String::new, |id| id.to_string()),
                detached: false,
                timestamp: id.map_or(Ok(0), |id| self.commit_time(id))?,
                upstream: upstream
                    .transpose()?
                    .or_else(|| self.unstored_upstream(name.as_bstr())),
            });
        }
        branches.sort_by(|a, b| {
            b.head
                .cmp(&a.head)
                .then(b.timestamp.cmp(&a.timestamp))
                .then_with(|| a.name.cmp(&b.name))
        });
        if let (Head::Detached(short), Some(&id)) = (head, refs.get(b"HEAD".as_bstr())) {
            branches.insert(
                0,
                Branch {
                    name: format!("(HEAD detached at {short})"),
                    hash: id.to_string(),
                    head: true,
                    detached: true,
                    timestamp: self.commit_time(id)?,
                    upstream: None,
                },
            );
        }
        Ok(branches)
    }

    /// The configured remotes' names and URLs.
    pub fn remote_urls(&self) -> Vec<(String, String)> {
        let url = |name: &gix::bstr::BStr| {
            let remote = self.gix.find_remote(name).ok()?;
            let url = remote.url(gix::remote::Direction::Fetch)?;
            Some(url.to_bstring().to_str_lossy().into_owned())
        };
        (self.gix.remote_names().iter())
            .map(|name| {
                let url = url(name.as_bstr()).unwrap_or_default();
                (name.to_str_lossy().into_owned(), url)
            })
            .collect()
    }

    /// The configured remotes by name, each with its remote-tracking branches newest first.
    pub fn remotes(&self, refs: &Refs) -> Result<Vec<Remote>> {
        let refs = &refs.map;
        let mut remotes: Vec<Remote> = (self.remote_urls().into_iter())
            .map(|(name, url)| Remote {
                name,
                url,
                branches: Vec::new(),
            })
            .collect();
        for (name, &id) in refs {
            let Some(rest) = name.strip_prefix(b"refs/remotes/") else {
                continue;
            };
            let rest = rest.to_str_lossy();
            let Some(remote) = remotes
                .iter_mut()
                .find(|remote| rest.starts_with(&format!("{}/", remote.name)))
            else {
                continue;
            };
            let branch = &rest[remote.name.len() + 1..];
            // `origin/HEAD` names the remote's default branch, which is listed already.
            if branch == "HEAD" {
                continue;
            }
            remote.branches.push(RemoteBranch {
                name: branch.to_owned(),
                hash: id.to_string(),
                timestamp: self.commit_time(id)?,
            });
        }
        for remote in &mut remotes {
            remote.branches.sort_by(|a, b| {
                b.timestamp
                    .cmp(&a.timestamp)
                    .then_with(|| a.name.cmp(&b.name))
            });
        }
        remotes.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(remotes)
    }

    /// Whether every commit of local branch `name` is on `HEAD` or on its upstream, as
    /// `git branch -d` requires before deleting it.
    pub fn is_merged(&self, name: &str) -> Result<bool> {
        let refs = self.refs()?.map;
        let full = BString::from(format!("refs/heads/{name}"));
        let tip = *refs
            .get(&full)
            .with_context(|| format!("there is no branch {name}"))?;
        let targets: Vec<ObjectId> = [refs.get(b"HEAD".as_bstr()).copied()]
            .into_iter()
            .chain([self
                .upstream(full.as_bstr())
                // `git push --set-upstream` can make a branch track itself.
                .filter(|upstream| *upstream != full)
                .and_then(|up| refs.get(&up).copied())])
            .flatten()
            .collect();
        Ok(self.reachable([tip], &targets)?.is_empty())
    }

    /// Whether `HEAD` can fast-forward to `branch`, a local or remote branch by short name, being
    /// its ancestor.
    pub fn can_fast_forward_to(&self, branch: &str) -> Result<bool> {
        let (_, tip) = self.find_branch(branch)?;
        match self.head_id()? {
            Some(head) => Ok(self.reachable([head], &[tip])?.is_empty()),
            None => Ok(true),
        }
    }

    /// The full name and the tip of `branch`, a local or remote branch by short name.
    pub(crate) fn find_branch(&self, branch: &str) -> Result<(String, ObjectId)> {
        let refs = self.refs()?.map;
        ["refs/heads/", "refs/remotes/"]
            .iter()
            .map(|prefix| format!("{prefix}{branch}"))
            .find_map(|name| {
                let tip = *refs.get(name.as_bytes().as_bstr())?;
                Some((name, tip))
            })
            .with_context(|| format!("there is no branch {branch}"))
    }

    fn commit_time(&self, id: ObjectId) -> Result<i64> {
        Ok(self.gix.find_commit(id)?.time()?.seconds)
    }

    /// The tags, newest first, as `git tag --sort=-creatordate` lists them: by when an
    /// annotated tag was made, or a lightweight tag's commit was. gix can't read reftable refs,
    /// so there git lists them.
    pub fn tags(&self) -> Result<Vec<Tag>> {
        if self.uses_reftable() {
            return self.cli_tags();
        }
        let mut tags = Vec::new();
        for reference in self.gix.references()?.tags()? {
            let reference = reference.map_err(|error| anyhow::anyhow!("{error}"))?;
            let name = reference.name().shorten().to_str_lossy().into_owned();
            let Some(id) = reference.target().try_id().map(ToOwned::to_owned) else {
                continue;
            };
            // Peeled by hand: gix's peeling makes a lightweight tag, which isn't a tag object,
            // an error, and that error reloads the object store's indices to name the commit.
            let mut object = self.gix.find_object(id)?;
            let mut annotation = None;
            while object.kind == gix::object::Kind::Tag {
                let tag = object.into_tag();
                let decoded = tag.decode()?;
                if annotation.is_none() {
                    let created = match decoded.tagger()? {
                        Some(tagger) => tagger.time()?.seconds,
                        None => 0,
                    };
                    annotation = Some((first_line(decoded.message), created));
                }
                let target = decoded.target();
                object = self.gix.find_object(target)?;
            }
            if object.kind != gix::object::Kind::Commit {
                continue;
            }
            let commit = object.into_commit();
            // A lightweight tag's message and date are its commit's.
            let (message, created) = match annotation {
                Some(annotation) => annotation,
                None => (first_line(commit.message_raw()?), commit.time()?.seconds),
            };
            tags.push((
                created,
                Tag {
                    name,
                    hash: commit.id.to_string(),
                    message,
                },
            ));
        }
        tags.sort_by(|(a_created, a), (b_created, b)| {
            b_created.cmp(a_created).then_with(|| a.name.cmp(&b.name))
        });
        Ok(tags.into_iter().map(|(_, tag)| tag).collect())
    }

    fn cli_tags(&self) -> Result<Vec<Tag>> {
        let output = self.reading([
            "for-each-ref",
            "--sort=-creatordate",
            "--format=%(refname:strip=2)%01%(objectname)%01%(*objectname)%01%(contents:subject)",
            "refs/tags",
        ]).stdout()?;
        let mut tags = Vec::new();
        for line in output.lines() {
            let mut fields = line.splitn(4, |&byte| byte == 1);
            let (Some(name), Some(id), Some(peeled), Some(subject)) =
                (fields.next(), fields.next(), fields.next(), fields.next())
            else {
                anyhow::bail!("unexpected git for-each-ref line {:?}", line.as_bstr());
            };
            let hash = if peeled.is_empty() { id } else { peeled };
            let message = if peeled.is_empty() {
                // A lightweight tag's subject is its commit's.
                let commit = self.gix.find_commit(ObjectId::from_hex(hash)?)?;
                first_line(commit.message_raw()?)
            } else {
                subject.to_str_lossy().into_owned()
            };
            tags.push(Tag {
                name: name.to_str_lossy().into_owned(),
                hash: hash.to_str_lossy().into_owned(),
                message,
            });
        }
        Ok(tags)
    }

    /// The entries of `reference`'s reflog, newest first, or none if it has none. gix can't
    /// read a reftable's reflogs, so there git lists them.
    pub fn reflog(&self, reference: &str) -> Result<Vec<ReflogEntry>> {
        if self.uses_reftable() {
            return self.cli_reflog(reference);
        }
        let Some(found) = self.gix.try_find_reference(reference)? else {
            return Ok(Vec::new());
        };
        let mut platform = found.log_iter();
        let Some(lines) = platform.rev()? else {
            return Ok(Vec::new());
        };
        lines
            .map(|line| {
                let line = line?;
                let is_amend = line.message.starts_with(b"commit (amend)");
                Ok(ReflogEntry {
                    hash: line.new_oid.to_string(),
                    timestamp: line.signature.time.seconds,
                    message: line.message.to_str_lossy().into_owned(),
                    amends: is_amend.then(|| line.previous_oid.to_string()),
                })
            })
            .collect()
    }

    fn cli_reflog(&self, reference: &str) -> Result<Vec<ReflogEntry>> {
        let output = self
            .reading([
                "log",
                "-g",
                "-z",
                "--format=%H%x01%ct%x01%gs",
                reference,
                "--",
            ])
            .output()?;
        // `git log -g` fails for a ref that has no reflog.
        if !output.status.success() {
            return Ok(Vec::new());
        }
        nul_separated(&output.stdout)
            .map(|entry| {
                let mut fields = entry.splitn(3, |&byte| byte == 1);
                let (Some(hash), Some(time), Some(message)) =
                    (fields.next(), fields.next(), fields.next())
                else {
                    anyhow::bail!("unexpected reflog entry {:?}", entry.as_bstr());
                };
                Ok(ReflogEntry {
                    hash: hash.to_str_lossy().into_owned(),
                    timestamp: time.to_str_lossy().parse()?,
                    message: message.to_str_lossy().into_owned(),
                    amends: None,
                })
            })
            .collect()
    }

    /// The commits `git rev-list tips... ^hidden...` lists.
    fn reachable(
        &self,
        tips: impl IntoIterator<Item = ObjectId>,
        hidden: &[ObjectId],
    ) -> Result<HashSet<ObjectId>> {
        self.gix
            .rev_walk(tips)
            .with_hidden(hidden.iter().copied())
            .all()?
            .map(|info| Ok(info?.id))
            .collect()
    }

    /// The ref that each of `main_branches` is, and its commit, as lazygit's
    /// `determineMainBranches` finds it: its upstream, else `origin`'s branch of that name, else
    /// the local branch.
    fn main_branch_refs(
        &self,
        refs: &RefMap,
        main_branches: &[String],
    ) -> Vec<(BString, ObjectId)> {
        main_branches
            .iter()
            .filter_map(|name| {
                let local = BString::from(format!("refs/heads/{name}"));
                let of_origin = BString::from(format!("refs/remotes/origin/{name}"));
                [self.upstream(local.as_bstr()), Some(of_origin), Some(local)]
                    .into_iter()
                    .flatten()
                    .find_map(|reference| {
                        let tip = *refs.get(&reference)?;
                        Some((reference, tip))
                    })
            })
            .collect()
    }

    /// The full name of the main branch that `branch`, a full ref name or `HEAD`, came from, as
    /// lazygit's `GetBaseBranch`: the first of `main_branches` that has the newest commit it shares
    /// with any of them. A main branch that tracks no other has none but the others.
    pub fn base_branch(&self, branch: &str, main_branches: &[String]) -> Result<Option<String>> {
        let refs = self.refs()?;
        let Some(tip) = refs.map.get(branch.as_bytes().as_bstr()) else {
            return Ok(None);
        };
        let itself = match &refs.head {
            Head::Branch(checked_out) if branch == "HEAD" => format!("refs/heads/{checked_out}"),
            _ => branch.to_owned(),
        };
        let mut mains = self.main_branch_refs(&refs.map, main_branches);
        mains.retain(|(reference, _)| *reference != itself);
        if mains.is_empty() {
            return Ok(None);
        }
        let tips: Vec<ObjectId> = mains.iter().map(|(_, tip)| *tip).collect();
        let Some(shared) = self
            .gix
            .merge_bases_many(*tip, &tips)?
            .first()
            .map(|id| id.detach())
        else {
            return Ok(None);
        };
        for (reference, tip) in mains {
            if self.gix.is_ancestor(shared, tip)? {
                return Ok(Some(reference.to_string()));
            }
        }
        Ok(None)
    }

    /// How `branch`, a full ref name, has moved on from the main branch it came from, as
    /// `base_branch` finds it, or `None` without one.
    pub fn compare_with_main(
        &self,
        branch: &str,
        main_branches: &[String],
    ) -> Result<Option<MainComparison>> {
        let Some(main) = self.base_branch(branch, main_branches)? else {
            return Ok(None);
        };
        let refs = self.refs()?;
        let tip_of = |reference: &str| refs.map.get(reference.as_bytes().as_bstr()).copied();
        let (Some(tip), Some(main_tip)) = (tip_of(branch), tip_of(&main)) else {
            return Ok(None);
        };
        let Some(merge_base) = self.gix.merge_base(tip, main_tip)? else {
            return Ok(None);
        };
        Ok(Some(MainComparison {
            ahead: self.reachable([tip], &[main_tip])?.len(),
            behind: self.reachable([main_tip], &[tip])?.len(),
            main,
            merge_base: merge_base.to_string(),
            tip: tip.to_string(),
        }))
    }

    fn head_branch_upstream(&self, head: &Head, refs: &RefMap) -> Option<ObjectId> {
        let Head::Branch(branch) = head else {
            return None;
        };
        let upstream = self.upstream(format!("refs/heads/{branch}").as_bytes().as_bstr())?;
        refs.get(&upstream).copied()
    }

    /// The upstream that the config gives `branch`, a full ref name, on a remote whose branches
    /// aren't stored here.
    pub(crate) fn unstored_upstream(&self, branch: &gix::bstr::BStr) -> Option<Upstream> {
        let (remote, reference) = self.tracked(branch)?;
        Some(Upstream {
            branch: short_ref_name(&reference).to_owned(),
            reference,
            remote,
            status: UpstreamStatus::NotStored,
            push_replaces: None,
        })
    }

    /// The remote that `branch`, a full ref name, tracks, and the full name of the branch there,
    /// as its config gives them.
    pub(crate) fn tracked(&self, branch: &gix::bstr::BStr) -> Option<(String, String)> {
        let name: &gix::refs::FullNameRef = branch.try_into().ok()?;
        let direction = gix::remote::Direction::Fetch;
        let remote = self.gix.branch_remote_name(name.shorten(), direction)?;
        let merge = self.gix.branch_remote_ref_name(name, direction)?.ok()?;
        Some((remote.as_bstr().to_string(), merge.as_bstr().to_string()))
    }

    /// Whether local branch `name` tracks another, as it does by the remote `.`.
    fn tracks_local_branch(&self, name: &str) -> bool {
        self.gix
            .branch_remote_name(name, gix::remote::Direction::Fetch)
            .is_some_and(|remote| remote.as_bstr() == ".")
    }

    /// The ref of the upstream of `branch`, a full ref name, as its config says: the
    /// remote-tracking one it is fetched into, or another local branch. Only local branches have
    /// one.
    pub(crate) fn upstream(&self, branch: &gix::bstr::BStr) -> Option<BString> {
        let name: &gix::refs::FullNameRef = branch.try_into().ok()?;
        let short = branch.strip_prefix(b"refs/heads/")?;
        let direction = gix::remote::Direction::Fetch;
        // gix maps an upstream by its remote's fetch refspecs, and `.` has none.
        let upstream = if self.tracks_local_branch(&short.to_str_lossy()) {
            self.gix.branch_remote_ref_name(name, direction)
        } else {
            self.gix.branch_remote_tracking_ref_name(name, direction)
        }?
        .ok()?;
        Some(upstream.as_bstr().to_owned())
    }

    /// Every ref, `HEAD` among them, peeled to the commit it points at. gix can't read
    /// reftable refs, so there git lists them.
    pub fn refs(&self) -> Result<Refs> {
        if self.uses_reftable() {
            return self.cli_refs();
        }
        let mut refs = RefMap::new();
        if let Some(head) = self.head_id()? {
            refs.insert("HEAD".into(), head);
        }
        for reference in self.gix.references()?.all()? {
            let mut reference = reference.map_err(|error| anyhow::anyhow!("{error}"))?;
            let name = reference.name().as_bstr().to_owned();
            // Most refs point at a commit, whose kind its header says without decompressing
            // it, as peeling would.
            if let Some(id) = reference.target().try_id().map(ToOwned::to_owned)
                && self.gix.find_header(id)?.kind() == gix::object::Kind::Commit
            {
                refs.insert(name, id);
                continue;
            }
            // A tag of something other than a commit, such as a tree, isn't of the history.
            if let Ok(commit) = reference.peel_to_commit() {
                refs.insert(name, commit.id);
            }
        }
        Ok(Refs {
            map: refs,
            head: self.head()?,
        })
    }

    fn cli_refs(&self) -> Result<Refs> {
        let output = self
            .reading([
                "for-each-ref",
                "--format=%(objectname) %(*objectname) %(objecttype) %(*objecttype) %(refname)",
            ])
            .stdout()?;
        let mut refs = RefMap::new();
        for line in output.lines() {
            let mut fields = line.splitn(5, |&byte| byte == b' ');
            let (Some(id), Some(peeled), Some(kind), Some(peeled_kind), Some(name)) = (
                fields.next(),
                fields.next(),
                fields.next(),
                fields.next(),
                fields.next(),
            ) else {
                anyhow::bail!("unexpected git for-each-ref line {:?}", line.as_bstr());
            };
            let id = match (kind, peeled_kind) {
                (b"commit", _) => id,
                (b"tag", b"commit") => peeled,
                _ => continue,
            };
            refs.insert(name.into(), ObjectId::from_hex(id)?);
        }
        if let Some(head) = self.head_id()? {
            refs.insert("HEAD".into(), head);
        }
        Ok(Refs {
            map: refs,
            head: self.head()?,
        })
    }

    /// The commit `HEAD` is at, in full.
    pub fn head_hash(&self) -> Result<String> {
        let id = self.head_id()?.context("there are no commits yet")?;
        Ok(id.to_string())
    }

    /// Fails if `HEAD` has moved from the commit `head`, if any, that something was planned on.
    pub fn check_head_is_still(&self, head: Option<&str>) -> Result<()> {
        if head.is_some() {
            let now = self.head_id()?.map(|id| id.to_string());
            ensure!(
                now.as_deref() == head,
                "HEAD has moved since you chose this, so nothing was done. Look at the commits \
                 again before you retry."
            );
        }
        Ok(())
    }

    /// The first paragraph of commit `hash`'s message, on one line.
    pub fn commit_subject(&self, hash: &str) -> Result<String> {
        let commit = self.find_commit(hash)?;
        Ok(commit.message()?.summary().to_str_lossy().into_owned())
    }

    /// The author of commit `hash`, as `Name <email>`.
    pub fn commit_author(&self, hash: &str) -> Result<String> {
        let commit = self.find_commit(hash)?;
        let author = commit.author()?;
        Ok(format!("{} <{}>", author.name, author.email))
    }

    /// Commit `hash`'s whole message, with its line breaks as `\n`.
    pub fn commit_message(&self, hash: &str) -> Result<String> {
        Ok(self
            .find_commit(hash)?
            .message_raw()?
            .to_str_lossy()
            .trim()
            .replace("\r\n", "\n"))
    }

    /// Whether `HEAD` has `revision` among its ancestors, or `None` if there is no such revision.
    pub fn is_in_head(&self, revision: &str) -> Result<Option<bool>> {
        if self.uses_reftable() {
            return self.cli_is_in_head(revision);
        }
        let commit = format!("{revision}^{{commit}}");
        let (Ok(commit), Some(head)) =
            (self.gix.rev_parse_single(commit.as_str()), self.head_id()?)
        else {
            return Ok(None);
        };
        Ok(Some(self.gix.is_ancestor(commit, head)?))
    }

    fn cli_is_in_head(&self, revision: &str) -> Result<Option<bool>> {
        let output = self
            .reading(["merge-base", "--is-ancestor", revision, "HEAD"])
            .output()?;
        Ok(match output.status.code() {
            Some(0) => Some(true),
            Some(1) => Some(false),
            _ => None,
        })
    }

    pub(crate) fn first_parent(&self, hash: &str) -> Result<Option<String>> {
        let parent = self.find_commit(hash)?.parent_ids().next();
        Ok(parent.map(|parent| parent.to_string()))
    }

    /// The tree with no files, which a root commit's changes are from.
    pub fn empty_tree(&self) -> String {
        self.gix.object_hash().empty_tree().to_string()
    }

    /// The commit checked out, or the empty tree if there are no commits yet.
    pub fn head_or_empty_tree(&self) -> Result<String> {
        let head = self.head_id()?;
        Ok(head.map_or_else(|| self.empty_tree(), |id| id.to_string()))
    }
}

fn first_line(message: &gix::bstr::BStr) -> String {
    message
        .lines()
        .next()
        .unwrap_or_default()
        .to_str_lossy()
        .trim()
        .to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::open_repo;
    use pretty_assertions::assert_eq;

    fn commit(hash: &str, parent: &str, status: CommitStatus) -> Commit {
        Commit {
            hash: hash.into(),
            parents: vec![parent.into()],
            author_name: String::new(),
            author_email: String::new(),
            timestamp: 0,
            subject: String::new(),
            tags: Vec::new(),
            status,
            action: None,
            off_head: false,
            renamed_paths: Vec::new(),
        }
    }

    fn branch(name: &str, hash: &str) -> Branch {
        Branch {
            name: name.into(),
            hash: hash.into(),
            head: false,
            detached: false,
            timestamp: 0,
            upstream: None,
        }
    }

    fn worktree(branch: &str, current: bool) -> Worktree {
        Worktree {
            name: String::new(),
            path: std::path::PathBuf::new(),
            branch: Some(branch.into()),
            rebasing_or_bisecting: false,
            head: String::new(),
            main: current,
            current,
            missing: false,
        }
    }

    #[test]
    fn reads_another_branchs_commits() -> Result<()> {
        use crate::test_support::{git, open_repo};
        let dir = tempfile::tempdir()?;
        let path = dir.path();
        git(path, &["init", "-q", "-b", "main"])?;
        git(path, &["commit", "-q", "--allow-empty", "-m", "base"])?;
        git(path, &["checkout", "-q", "-b", "topic"])?;
        git(path, &["commit", "-q", "--allow-empty", "-m", "one"])?;
        git(path, &["commit", "-q", "--allow-empty", "-m", "two"])?;
        git(path, &["checkout", "-q", "main"])?;
        git(path, &["tag", "v1", "topic~1"])?;
        // The tag has no upstream, unlike the branch of its name.
        git(path, &["branch", "-q", "--track", "v1", "main"])?;
        let repo = open_repo(path)?;
        let refs = repo.refs()?;
        let subjects = |reference: &str| -> Result<Vec<String>> {
            Ok(repo
                .ref_commits(
                    &refs,
                    reference,
                    None,
                    LogOptions::default(),
                    300,
                    &["main".to_owned()],
                )?
                .into_iter()
                .map(|commit| format!("{} {:?}", commit.subject, commit.status))
                .collect())
        };
        assert_eq!(
            subjects("refs/heads/topic")?,
            ["two Pushed", "one Pushed", "base Merged"]
        );
        assert_eq!(subjects("refs/tags/v1")?, ["one Pushed", "base Merged"]);
        assert!(subjects("refs/heads/gone").is_err());

        let unmerged = |reference, hidden| -> Result<Vec<String>> {
            Ok(repo
                .ref_commits(
                    &refs,
                    reference,
                    Some(hidden),
                    LogOptions::default(),
                    300,
                    &[],
                )?
                .into_iter()
                .map(|commit| commit.subject)
                .collect())
        };
        assert_eq!(unmerged("refs/heads/topic", "refs/tags/v1")?, ["two"]);
        assert!(unmerged("refs/tags/v1", "refs/heads/topic")?.is_empty());
        assert!(unmerged("refs/heads/topic", "refs/heads/gone").is_err());
        Ok(())
    }

    #[test]
    fn decodes_a_commit_once_however_often_the_repository_is_reopened() -> Result<()> {
        let dir = crate::test_support::repo_with_commits(2)?;
        let mut repo = open_repo(dir.path())?;
        let subjects = |repo: &Repo| -> Result<Vec<String>> {
            let commits = repo.commits(&repo.refs()?, 300, &[])?;
            Ok(commits.into_iter().map(|commit| commit.subject).collect())
        };
        assert_eq!(subjects(&repo)?, ["2", "1"]);
        let mut decoded = (repo.decoded_commits.lock()).unwrap_or_else(PoisonError::into_inner);
        for content in decoded.contents.values_mut() {
            content.subject.push_str(" kept");
        }
        drop(decoded);
        crate::test_support::git(dir.path(), &["commit", "-q", "--allow-empty", "-m", "3"])?;
        repo.reopen()?;
        assert_eq!(subjects(&repo)?, ["3", "2 kept", "1 kept"]);
        Ok(())
    }

    #[test]
    fn lists_commits_decoded_before_as_a_repository_just_opened_does() -> Result<()> {
        let dir = crate::test_support::repo_with_commits(4)?;
        let path = dir.path();
        let mut repo = open_repo(path)?;
        let mains = ["trunk".to_owned()];
        let mut before = repo.commits(&repo.refs()?, 300, &mains)?;
        for args in [
            &["tag", "v1", "HEAD~1"][..],
            &["branch", "trunk", "HEAD~3"],
            &["branch", "base", "HEAD~2"],
            &["branch", "-q", "--set-upstream-to=base"],
            &["commit", "-q", "--allow-empty", "-m", "new"],
            &["commit", "-q", "--allow-empty", "--amend", "-m", "amended"],
            &["replace", "HEAD~1", "HEAD~2"],
            &["replace", "-d", "HEAD~1"],
            &["reset", "-q", "--hard", "HEAD~2"],
        ] {
            crate::test_support::git(path, args)?;
            repo.reopen()?;
            let commits = repo.commits(&repo.refs()?, 300, &mains)?;
            let fresh = open_repo(path)?;
            assert_eq!(
                commits,
                fresh.commits(&fresh.refs()?, 300, &mains)?,
                "{args:?}"
            );
            // `base` alone is neither the upstream nor a main branch.
            assert_eq!(commits == before, args == ["branch", "base", "HEAD~2"]);
            before = commits;
        }
        Ok(())
    }

    #[test]
    fn lists_the_branch_checked_out_before_its_first_commit() -> Result<()> {
        use crate::test_support::{git, open_repo};
        for init_args in [&[][..], &["--ref-format=reftable"]] {
            let dir = tempfile::tempdir()?;
            let path = dir.path();
            git(path, &[&["init", "-q", "-b", "main"], init_args].concat())?;
            git(path, &["remote", "add", "origin", "/nowhere"])?;
            git(path, &["config", "branch.main.remote", "origin"])?;
            git(path, &["config", "branch.main.merge", "refs/heads/main"])?;
            let repo = open_repo(path)?;
            let refs = repo.refs()?;
            assert_eq!(
                repo.branches(&refs)?,
                [Branch {
                    name: "main".into(),
                    hash: String::new(),
                    head: true,
                    detached: false,
                    timestamp: 0,
                    upstream: Some(Upstream {
                        reference: "refs/remotes/origin/main".into(),
                        remote: "origin".into(),
                        branch: "main".into(),
                        status: UpstreamStatus::Gone,
                        push_replaces: None,
                    }),
                }],
                "{init_args:?}"
            );
            assert_eq!(
                repo.ref_commits(
                    &refs,
                    "refs/heads/main",
                    None,
                    LogOptions::default(),
                    300,
                    &[]
                )?,
                []
            );
        }
        Ok(())
    }

    #[test]
    fn takes_no_branch_with_commits_for_an_unborn_one() {
        // `git checkout MAIN` finds the loose ref `main` where file names ignore case.
        let id = ObjectId::null(gix::hash::Kind::Sha1);
        let refs = Refs {
            map: [("HEAD".into(), id), ("refs/heads/main".into(), id)].into(),
            head: Head::Branch("MAIN".into()),
        };
        assert_eq!(refs.unborn_branch(), None);
    }

    #[test]
    fn finds_the_branches_of_the_stack_a_rebase_moves() {
        let commits = [
            commit("e", "d", CommitStatus::Unpushed),
            commit("d", "c", CommitStatus::Unpushed),
            commit("c", "b", CommitStatus::Unpushed),
            commit("b", "a", CommitStatus::Unpushed),
            commit("a", "", CommitStatus::Merged),
        ];
        let branches = [
            branch("current", "e"),
            branch("copy-of-current", "e"),
            branch("stacked-1", "c"),
            branch("stacked-2", "c"),
            branch("in-other-worktree", "d"),
            branch("merged-into-local-master", "b"),
            branch("master", "b"),
            branch("merged", "a"),
        ];
        let worktrees = [
            worktree("current", true),
            worktree("in-other-worktree", false),
        ];
        let main_branches = ["master".to_owned()];
        assert_eq!(
            update_ref_branches(
                &commits,
                &branches,
                Some("current"),
                &main_branches,
                &worktrees
            ),
            [
                vec![],
                vec![],
                vec!["stacked-1".to_owned(), "stacked-2".to_owned()],
                vec![],
                vec![],
            ]
        );
        assert_eq!(
            update_ref_branches(&[], &branches, Some("current"), &main_branches, &worktrees),
            Vec::<Vec<String>>::new()
        );
    }

    #[test]
    fn finds_the_other_worktree_a_branch_is_checked_out_in() {
        let other = |worktrees: &[Worktree]| {
            branch("topic", "a")
                .other_worktree(worktrees)
                .map(|worktree| worktree.current)
        };
        assert_eq!(other(&[worktree("main", true)]), None);
        assert_eq!(
            other(&[worktree("main", true), worktree("topic", false)]),
            Some(false)
        );
        assert_eq!(
            other(&[worktree("topic", false), worktree("topic", true)]),
            None,
            "checked out here too"
        );
    }

    #[test]
    fn marks_the_heads_of_the_stacks_branches() {
        let mut commits = vec![
            commit("d", "c", CommitStatus::Unpushed),
            commit("c", "b", CommitStatus::Unpushed),
            commit("b", "a", CommitStatus::Unpushed),
            commit("a", "", CommitStatus::Merged),
        ];
        let branches = [
            branch("current", "d"),
            branch("copy-of-current", "d"),
            branch("stacked", "c"),
            branch("merged-into-local-master", "b"),
            branch("master", "b"),
            branch("merged", "a"),
        ];
        let main_branches = ["master".to_owned()];
        let heads = |commits: &[Commit], updates_refs| {
            let mut heads: Vec<String> = stack_branch_heads(
                commits,
                &branches,
                Some("current"),
                &main_branches,
                updates_refs,
            )
            .into_iter()
            .collect();
            heads.sort();
            heads
        };
        assert_eq!(heads(&commits, false), ["c"]);
        assert_eq!(
            heads(&commits, true),
            ["c", "d"],
            "a copy at the head is moved too"
        );
        commits[1].action = Some(TodoAction {
            command: TodoCommand::Pick,
            flag: String::new(),
        });
        assert_eq!(
            heads(&commits, true),
            ["d"],
            "a todo's update-ref shows the branch"
        );
    }
}
