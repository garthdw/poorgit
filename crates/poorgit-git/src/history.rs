//! Commits and the refs that point at them, read with gix, as lazygit's commit loader has them.

use std::collections::hash_map::Entry;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::PoisonError;

use anyhow::{Context as _, Result, ensure};
use gix::ObjectId;
use gix::bstr::{BStr, BString, ByteSlice};

use crate::paths::{is_within, nul_separated};
use crate::refs::RefMap;
use crate::short_hash;
use crate::{File, Head, Refs, Repo, TodoCommand};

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

/// The commits, what each changes, and the reflog.
#[derive(Clone, Copy)]
pub struct RepoHistory<'repo> {
    pub(crate) repo: &'repo Repo,
}

impl Repo {
    /// The commits and the reflog.
    pub fn history(&self) -> RepoHistory<'_> {
        RepoHistory { repo: self }
    }
}

impl RepoHistory<'_> {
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
        let upstream = self.repo.branches().head_upstream(&refs.head, &refs.map);
        let head = refs.map.get(b"HEAD".as_bstr()).copied();
        if options.whole_graph {
            return self.whole_graph(&refs.map, head, upstream, options, limit, main_branches);
        }
        let (tip, upstream) = match options.from {
            None => (head, upstream),
            Some(from) => (
                Some(refs.branch_or_commit(from)?),
                self.repo
                    .branches()
                    .head_upstream(&Head::Branch(from.to_owned()), &refs.map),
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
    pub fn commits_of(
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
            .repo
            .branches()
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

    /// The commits from `merge_base` to `head`, the newest first, without those that merges
    /// brought in, for a pull request's. They all count as pushed, or merged where a main branch
    /// has them.
    pub fn commits_since(
        &self,
        refs: &Refs,
        merge_base: &str,
        head: &str,
        main_branches: &[String],
    ) -> Result<Vec<Commit>> {
        let revisions = vec!["--first-parent".to_owned(), format!("{merge_base}..{head}")];
        let listed = self.list(revisions, LogOptions::default(), usize::MAX)?;
        let head = ObjectId::from_hex(head.as_bytes())?;
        let mains = self.main_branch_tips(&refs.map, main_branches);
        let statuses = Statuses {
            unmerged: (!mains.is_empty())
                .then(|| self.reachable([head], &mains))
                .transpose()?,
            unpushed: HashSet::new(),
            off_head: HashSet::new(),
        };
        self.read_commits(&refs.map, listed, &statuses)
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
            (None, None) => (self.repo.gix.rev_walk([head]))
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
        let log = self
            .repo
            .git_on_paths(self.repo.reading(&options), &[path])?;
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
        self.repo
            .reading([args.as_slice(), &["--".to_owned()]].concat())
            .stdout()?
            .lines()
            .map(|hash| Ok(ObjectId::from_hex(hash)?))
            .collect()
    }

    fn main_branch_tips(&self, refs: &RefMap, main_branches: &[String]) -> Vec<ObjectId> {
        self.repo
            .branches()
            .main_refs(refs, main_branches)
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
        let mut decoded =
            (self.repo.decoded_commits.lock()).unwrap_or_else(PoisonError::into_inner);
        let replacements: Vec<_> = self.repo.gix.objects.store_ref().replacements().collect();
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
                    entry.insert(CommitContent::decode(&self.repo.gix.find_commit(id)?)?)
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

    /// The files commit `hash` changes from its first parent, or from nothing for a root
    /// commit, as `git diff --name-status --find-renames` lists them: each with its status
    /// first in `short_status`, sorted by path.
    pub fn files(&self, hash: &str, rename_threshold: u32) -> Result<CommitChanges> {
        let commit = self.repo.find_commit(hash)?;
        let parent = commit.parent_ids().next().map(|id| id.detach());
        self.changes(parent, &commit, rename_threshold)
    }

    /// The files changed from commit `base`, or from nothing, to commit `hash`, as `files`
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
        self.changes(base, &self.repo.find_commit(hash)?, rename_threshold)
    }

    /// The files changed from commit `base`, or from nothing, to `commit`, as `files`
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
            Some(base) => self.repo.gix.find_commit(base)?.tree()?,
            None => self.repo.gix.empty_tree(),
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
            .repo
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

    /// How many lines commit `hash` changes in each file `files` lists, by path, or `None`
    /// for a binary file.
    pub fn line_counts(
        &self,
        hash: &str,
        rename_threshold: u32,
    ) -> Result<BTreeMap<BString, Option<LineCounts>>> {
        self.count_lines(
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
        self.count_lines(&args, paths, rename_threshold)
    }

    /// How many lines `git diff-tree` with `options` and revisions changes in each file, by path,
    /// or `None` for a binary file.
    fn count_lines(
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
            self.repo.reading(&args).stdout()?
        } else {
            self.repo.git_on_paths(self.repo.reading(&args), paths)?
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

    pub(crate) fn commit_time(&self, id: ObjectId) -> Result<i64> {
        Ok(self.repo.gix.find_commit(id)?.time()?.seconds)
    }

    /// The entries of `reference`'s reflog, newest first, or none if it has none. gix can't
    /// read a reftable's reflogs, so there git lists them.
    pub fn reflog(&self, reference: &str) -> Result<Vec<ReflogEntry>> {
        if self.repo.uses_reftable() {
            return self.cli_reflog(reference);
        }
        let Some(found) = self.repo.gix.try_find_reference(reference)? else {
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
            .repo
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
    pub(crate) fn reachable(
        &self,
        tips: impl IntoIterator<Item = ObjectId>,
        hidden: &[ObjectId],
    ) -> Result<HashSet<ObjectId>> {
        self.repo
            .gix
            .rev_walk(tips)
            .with_hidden(hidden.iter().copied())
            .all()?
            .map(|info| Ok(info?.id))
            .collect()
    }

    /// The first paragraph of commit `hash`'s message, on one line.
    pub fn subject(&self, hash: &str) -> Result<String> {
        let commit = self.repo.find_commit(hash)?;
        Ok(commit.message()?.summary().to_str_lossy().into_owned())
    }

    /// The author of commit `hash`, as `Name <email>`.
    pub fn author(&self, hash: &str) -> Result<String> {
        let commit = self.repo.find_commit(hash)?;
        let author = commit.author()?;
        Ok(format!("{} <{}>", author.name, author.email))
    }

    /// Commit `hash`'s whole message, with its line breaks as `\n`.
    pub fn message(&self, hash: &str) -> Result<String> {
        Ok(self
            .repo
            .find_commit(hash)?
            .message_raw()?
            .to_str_lossy()
            .trim()
            .replace("\r\n", "\n"))
    }

    /// Whether `HEAD` has `revision` among its ancestors, or `None` if there is no such revision.
    pub fn is_in_head(&self, revision: &str) -> Result<Option<bool>> {
        if self.repo.uses_reftable() {
            return self.cli_is_in_head(revision);
        }
        let commit = format!("{revision}^{{commit}}");
        let (Ok(commit), Some(head)) = (
            self.repo.gix.rev_parse_single(commit.as_str()),
            self.repo.head_id()?,
        ) else {
            return Ok(None);
        };
        Ok(Some(self.repo.gix.is_ancestor(commit, head)?))
    }

    fn cli_is_in_head(&self, revision: &str) -> Result<Option<bool>> {
        let output = self
            .repo
            .reading(["merge-base", "--is-ancestor", revision, "HEAD"])
            .output()?;
        Ok(match output.status.code() {
            Some(0) => Some(true),
            Some(1) => Some(false),
            _ => None,
        })
    }

    pub(crate) fn first_parent(&self, hash: &str) -> Result<Option<String>> {
        let parent = self.repo.find_commit(hash)?.parent_ids().next();
        Ok(parent.map(|parent| parent.to_string()))
    }

    /// The file at `path` as commit `hash` has it.
    pub fn content_at(&self, hash: &str, path: &BStr) -> Result<Vec<u8>> {
        let entry = (self.repo.find_commit(hash)?.tree()?).lookup_entry(path.split_str("/"))?;
        let entry = entry.with_context(|| format!("{path} isn't in {}", short_hash(hash)))?;
        Ok(entry.object()?.detach().data)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::open_repo;
    use pretty_assertions::assert_eq;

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
                .history()
                .commits_of(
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
                .history()
                .commits_of(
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
            let commits = repo.history().commits(&repo.refs()?, 300, &[])?;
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
        let mut before = repo.history().commits(&repo.refs()?, 300, &mains)?;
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
            let commits = repo.history().commits(&repo.refs()?, 300, &mains)?;
            let fresh = open_repo(path)?;
            assert_eq!(
                commits,
                fresh.history().commits(&fresh.refs()?, 300, &mains)?,
                "{args:?}"
            );
            // `base` alone is neither the upstream nor a main branch.
            assert_eq!(commits == before, args == ["branch", "base", "HEAD~2"]);
            before = commits;
        }
        Ok(())
    }
}
