use std::collections::{HashMap, HashSet};

use anyhow::{Context as _, Result};
use gix::ObjectId;
use gix::bstr::{BString, ByteSlice};

use crate::command::ENGLISH;
use crate::refs::RefMap;
use crate::{
    Commit, CommitStatus, DiscardLoss, Head, Refs, RemoteTip, Repo, Reset, ResetMode, Worktree,
    loses_more, short_ref_name, undo,
};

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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UpstreamStatus {
    /// It no longer exists.
    Gone,
    /// Its remote's branches aren't stored here, as those of one given by its URL aren't.
    NotStored,
    /// The commits each has that the other hasn't.
    Tracking { ahead: usize, behind: usize },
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

/// The local branches, what they track, and changing them.
#[derive(Clone, Copy)]
pub struct RepoBranches<'repo> {
    repo: &'repo Repo,
}

impl Repo {
    /// The local branches.
    pub fn branches(&self) -> RepoBranches<'_> {
        RepoBranches { repo: self }
    }
}

impl RepoBranches<'_> {
    /// Checks out `to` with `reflog_action` naming why in the reflog, stashing the changes to
    /// tracked files around it.
    pub(crate) fn checkout_for(&self, to: &str, reflog_action: &str) -> Result<()> {
        self.repo
            .stash()
            .with_auto_stash(&undo::stash_message(to), || {
                self.repo
                    .writing(["checkout", "--no-overwrite-ignore", to, "--"])
                    .with_env(&[("GIT_REFLOG_ACTION", reflog_action)])
                    .stdout()?;
                Ok(())
            })
    }

    /// Checks out local branch `name`, or what else it names, unless that would lose more than is
    /// `accepted`, as the others here that check something out.
    pub fn checkout(&self, name: &str, accepted: &[DiscardLoss]) -> Result<(), CheckoutError> {
        let branch = format!("refs/heads/{name}");
        let to = if self.repo.resolves(&branch) {
            &branch
        } else {
            name
        };
        self.run_checkout(&[name, "--"], to, accepted)
    }

    /// Runs `git checkout` of `to`, with `args`, in English, to tell why it failed. The
    /// line lazygit's `IsSwitchBranchUncommittedChangesError` looks for is advice, which
    /// `advice.commitBeforeMerge` turns off.
    pub(crate) fn run_checkout(
        &self,
        args: &[&str],
        to: &str,
        accepted: &[DiscardLoss],
    ) -> Result<(), CheckoutError> {
        let overwrites =
            !accepted.is_empty() && !loses_more(&self.repo.losses().checking_out(to)?, accepted);
        let ignored = if overwrites {
            "--overwrite-ignore"
        } else {
            "--no-overwrite-ignore"
        };
        let args = [&["checkout", ignored], args].concat();
        let Err(error) = self.repo.writing(&args).with_env(&ENGLISH).stdout() else {
            return Ok(());
        };
        let said = format!("{error:#}");
        // git says everything that is in the way at once.
        if !overwrites
            && [
                "untracked working tree files would be overwritten by checkout",
                "would lose untracked files in them",
            ]
            .iter()
            .any(|reason| said.contains(reason))
        {
            let losses = self.repo.losses().checking_out(to)?;
            if !losses.is_empty() {
                return Err(CheckoutError::WouldLose(losses));
            }
        }
        if said
            .contains("Your local changes to the following files would be overwritten by checkout")
        {
            return Err(CheckoutError::ChangesInTheWay(said));
        }
        Err(error.into())
    }

    /// Checks out what was checked out before, as lazygit's `CheckoutPreviousRef`: by its name
    /// if it was a local branch, so that `HEAD` is on it, else detached at it, as `-` does.
    pub fn checkout_previous(&self, accepted: &[DiscardLoss]) -> Result<(), CheckoutError> {
        let previous = self
            .repo
            .reading(["rev-parse", "--symbolic-full-name", "@{-1}"])
            .stdout();
        match previous
            .as_deref()
            .map(|name| name.trim().strip_prefix(b"refs/heads/"))
        {
            Ok(Some(branch)) => self.checkout(&branch.to_str_lossy(), accepted),
            _ => self.run_checkout(&["-", "--"], "@{-1}", accepted),
        }
    }

    /// Checks out remote-tracking branch `remote_branch`, such as `origin/main`, as a new local
    /// branch that tracks it.
    pub fn checkout_remote(
        &self,
        remote_branch: &str,
        accepted: &[DiscardLoss],
    ) -> Result<(), CheckoutError> {
        let reference = format!("refs/remotes/{remote_branch}");
        self.run_checkout(&["--track", &reference, "--"], &reference, accepted)
    }

    /// Creates branch `name` at `base`, or at `HEAD`, and checks it out, as lazygit's
    /// `NewBranch`.
    pub fn create(
        &self,
        name: &str,
        base: Option<&str>,
        accepted: &[DiscardLoss],
    ) -> Result<(), CheckoutError> {
        match base {
            Some(base) => self.run_checkout(&["-b", name, base, "--"], base, accepted),
            // Writes no files, which git looks for what is in the way of where told not to
            // overwrite any.
            None => Ok(self.repo.run_git(&["checkout", "-b", name, "--"])?),
        }
    }

    /// Checks out local branch `name`, discarding every change to tracked files and what else is in
    /// its way, unless that is more than is `accepted`, as lazygit's force checkout.
    pub fn force_checkout(
        &self,
        name: &str,
        accepted: &[DiscardLoss],
    ) -> Result<(), CheckoutError> {
        let plan = self.repo.reset().plan(&Reset::To {
            to: format!("refs/heads/{name}"),
            mode: ResetMode::Hard,
            head: None,
        })?;
        if loses_more(plan.losses(), accepted) {
            return Err(CheckoutError::WouldLose(plan.losses().to_vec()));
        }
        Ok(self
            .repo
            .run_git(&["checkout", "--force", "--no-recurse-submodules", name, "--"])?)
    }

    pub fn rename(&self, from: &str, to: &str) -> Result<()> {
        self.repo.run_git(&["branch", "--move", from, to])
    }

    /// Deletes the local branches `names`, merged or not.
    pub fn delete(&self, names: &[String]) -> Result<()> {
        let mut args = vec!["branch", "-D"];
        args.extend(names.iter().map(String::as_str));
        self.repo.run_git(&args)
    }

    /// The local branches, the checked-out one first and the rest newest first, as lazygit's
    /// `git.localBranchSortOrder: date` lists them. A detached `HEAD` comes first in place of a
    /// branch.
    pub fn list(&self, refs: &Refs) -> Result<Vec<Branch>> {
        let head = &refs.head;
        let unborn = refs.unborn_branch();
        let refs = &refs.map;
        let commit_graph = self.repo.gix.commit_graph_if_enabled()?;
        // Without a commit-graph, counting in a graph of commits walks to the first one, which
        // takes far longer than the walks for branches close to their upstreams.
        let mut graph = commit_graph
            .as_ref()
            .map(|commit_graph| {
                self.repo
                    .gix
                    .revision_graph_with_commit_graph(Some(commit_graph))
            })
            .transpose()?;
        let mut ahead_and_behind = |tip: ObjectId, upstream: ObjectId| -> Result<_> {
            let Some(graph) = &mut graph else {
                return Ok((
                    self.repo.history().reachable([tip], &[upstream])?.len(),
                    self.repo.history().reachable([upstream], &[tip])?.len(),
                ));
            };
            let counts = self.repo.gix.ahead_behind_counts_with_graph(
                tip,
                upstream,
                graph,
                gix::revision::plumbing::ahead_behind_counts::Options {
                    require_exact: true,
                },
            )?;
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
                            None => (0, self.repo.history().reachable([tracked], &[])?.len()),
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
                            self.repo.sync().stored_push_tip(&short, refs)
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
                timestamp: id.map_or(Ok(0), |id| self.repo.history().commit_time(id))?,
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
                    timestamp: self.repo.history().commit_time(id)?,
                    upstream: None,
                },
            );
        }
        Ok(branches)
    }

    /// Whether every commit of local branch `name` is on `HEAD` or on its upstream, as
    /// `git branch -d` requires before deleting it.
    pub fn is_merged(&self, name: &str) -> Result<bool> {
        let refs = self.repo.refs()?.map;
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
        Ok(self.repo.history().reachable([tip], &targets)?.is_empty())
    }

    /// Whether `HEAD` can fast-forward to `branch`, a local or remote branch by short name, being
    /// its ancestor.
    pub fn can_fast_forward_to(&self, branch: &str) -> Result<bool> {
        let (_, tip) = self.find(branch)?;
        match self.repo.head_id()? {
            Some(head) => Ok(self.repo.history().reachable([head], &[tip])?.is_empty()),
            None => Ok(true),
        }
    }

    /// The full name and the tip of `branch`, a local or remote branch by short name.
    pub(crate) fn find(&self, branch: &str) -> Result<(String, ObjectId)> {
        let refs = self.repo.refs()?.map;
        ["refs/heads/", "refs/remotes/"]
            .iter()
            .map(|prefix| format!("{prefix}{branch}"))
            .find_map(|name| {
                let tip = *refs.get(name.as_bytes().as_bstr())?;
                Some((name, tip))
            })
            .with_context(|| format!("there is no branch {branch}"))
    }

    /// The full name of the main branch that `branch`, a full ref name or `HEAD`, came from, as
    /// lazygit's `GetBaseBranch`: the first of `main_branches` that has the newest commit it shares
    /// with any of them. A main branch that tracks no other has none but the others.
    pub fn base_of(&self, branch: &str, main_branches: &[String]) -> Result<Option<String>> {
        let refs = self.repo.refs()?;
        let Some(tip) = refs.map.get(branch.as_bytes().as_bstr()) else {
            return Ok(None);
        };
        let itself = match &refs.head {
            Head::Branch(checked_out) if branch == "HEAD" => format!("refs/heads/{checked_out}"),
            _ => branch.to_owned(),
        };
        let mut mains = self.main_refs(&refs.map, main_branches);
        mains.retain(|(reference, _)| *reference != itself);
        if mains.is_empty() {
            return Ok(None);
        }
        let tips: Vec<ObjectId> = mains.iter().map(|(_, tip)| *tip).collect();
        let Some(shared) = self
            .repo
            .gix
            .merge_bases_many(*tip, &tips)?
            .first()
            .map(|id| id.detach())
        else {
            return Ok(None);
        };
        for (reference, tip) in mains {
            if self.repo.gix.is_ancestor(shared, tip)? {
                return Ok(Some(reference.to_string()));
            }
        }
        Ok(None)
    }

    /// The ref that each of `main_branches` is, and its commit, as lazygit's
    /// `determineMainBranches` finds it: its upstream, else `origin`'s branch of that name, else
    /// the local branch.
    pub(crate) fn main_refs(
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

    /// How `branch`, a full ref name, has moved on from the main branch it came from, as
    /// `base_of` finds it, or `None` without one.
    pub fn compare_with_main(
        &self,
        branch: &str,
        main_branches: &[String],
    ) -> Result<Option<MainComparison>> {
        let Some(main) = self.base_of(branch, main_branches)? else {
            return Ok(None);
        };
        let refs = self.repo.refs()?;
        let tip_of = |reference: &str| refs.map.get(reference.as_bytes().as_bstr()).copied();
        let (Some(tip), Some(main_tip)) = (tip_of(branch), tip_of(&main)) else {
            return Ok(None);
        };
        let Some(merge_base) = self.repo.gix.merge_base(tip, main_tip)? else {
            return Ok(None);
        };
        Ok(Some(MainComparison {
            ahead: self.repo.history().reachable([tip], &[main_tip])?.len(),
            behind: self.repo.history().reachable([main_tip], &[tip])?.len(),
            main,
            merge_base: merge_base.to_string(),
            tip: tip.to_string(),
        }))
    }

    pub(crate) fn head_upstream(&self, head: &Head, refs: &RefMap) -> Option<ObjectId> {
        let Head::Branch(branch) = head else {
            return None;
        };
        let upstream = self.upstream(format!("refs/heads/{branch}").as_bytes().as_bstr())?;
        refs.get(&upstream).copied()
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
            self.repo.gix.branch_remote_ref_name(name, direction)
        } else {
            self.repo
                .gix
                .branch_remote_tracking_ref_name(name, direction)
        }?
        .ok()?;
        Some(upstream.as_bstr().to_owned())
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
        let remote = self
            .repo
            .gix
            .branch_remote_name(name.shorten(), direction)?;
        let merge = self
            .repo
            .gix
            .branch_remote_ref_name(name, direction)?
            .ok()?;
        Some((remote.as_bstr().to_string(), merge.as_bstr().to_string()))
    }

    /// Whether local branch `name` tracks another, as it does by the remote `.`.
    fn tracks_local_branch(&self, name: &str) -> bool {
        self.repo
            .gix
            .branch_remote_name(name, gix::remote::Direction::Fetch)
            .is_some_and(|remote| remote.as_bstr() == ".")
    }
}

/// Why a checkout failed.
#[derive(Debug, thiserror::Error)]
pub enum CheckoutError {
    /// It would overwrite changes to tracked files, as git said, which stashing them around it
    /// carries across.
    #[error("{0}")]
    ChangesInTheWay(String),
    /// It would lose these, which weren't accepted.
    #[error("this would lose {0:?}")]
    WouldLose(Vec<DiscardLoss>),
    #[error(transparent)]
    Other(#[from] anyhow::Error),
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{LogOptions, TodoAction, TodoCommand};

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
                repo.branches().list(&refs)?,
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
                repo.history().commits_of(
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
