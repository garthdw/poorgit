//! Working out the rebase that does what the user chose: where it starts, and what it does with
//! its todos.

use anyhow::{Context as _, Result, bail};
use poorgit_config as config;
use poorgit_git::{
    Branch, Commit, CommitStatus, Head, MoveTo, RebaseStop, Refs, Repo, TodoChange, TodoCommand,
    TodoEdit, Worktree, move_commits_to_args, update_ref_branches,
};

use crate::COMMIT_LIMIT;
use crate::rebase::{CommitPlacement, FixupsOf, PatchDirection, PatchOp};
use crate::rules::is_off_branch;

/// The commits of `HEAD`, newest first as frontends list them, read as far as a plan needs them.
pub(crate) struct Commits<'repo> {
    repo: &'repo Repo,
    git: &'repo config::Git,
    /// Read once, as are the next two, so that all of a plan is on the same ones.
    refs: Option<Refs>,
    branches: Option<Vec<Branch>>,
    worktrees: Option<Vec<Worktree>>,
    read: Vec<Commit>,
    /// How many were asked for, of which fewer are read only if there are no more.
    limit: usize,
}

/// Where a new `fixup!` or `amend!` commit goes, as the fork of lazygit's
/// `moveFixupCommitToOwnerStackedBranch` has it: to the end of the stacked branch whose commit
/// it fixes, after its `head`, by a rebase onto `base`.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct IntoBranch {
    pub(crate) base: Option<String>,
    pub(crate) head: String,
}

/// What `slot` has, which `read` gives the first time.
fn read_once<T>(slot: &mut Option<T>, read: impl FnOnce() -> Result<T>) -> Result<&T> {
    match slot {
        Some(value) => Ok(value),
        None => Ok(slot.insert(read()?)),
    }
}

impl<'repo> Commits<'repo> {
    pub(crate) fn new(repo: &'repo Repo, git: &'repo config::Git) -> Self {
        Self {
            repo,
            git,
            refs: None,
            branches: None,
            worktrees: None,
            read: Vec::new(),
            limit: 0,
        }
    }

    /// Reads more commits, and says whether there were any.
    fn read_more(&mut self) -> Result<bool> {
        let before = self.read.len();
        if before < self.limit {
            return Ok(false);
        }
        self.limit = (self.limit * 4).max(COMMIT_LIMIT);
        let refs = read_once(&mut self.refs, || self.repo.refs())?;
        self.read = self
            .repo
            .history()
            .commits(refs, self.limit, &self.git.main_branches)?;
        Ok(self.read.len() > before)
    }

    /// The place of the first commit that `is_wanted`.
    fn find(&mut self, is_wanted: impl Fn(&Commit) -> bool) -> Result<Option<usize>> {
        let mut seen = 0;
        loop {
            if let Some(found) = self.read[seen..].iter().position(&is_wanted) {
                return Ok(Some(seen + found));
            }
            seen = self.read.len();
            if !self.read_more()? {
                return Ok(None);
            }
        }
    }

    fn position(&mut self, hash: &str) -> Result<usize> {
        self.find(|commit| commit.hash == hash)?
            .context("That commit isn't among the checked-out ones any more")
    }

    /// The places of `hashes`' first and last commits.
    fn range(&mut self, hashes: &[String]) -> Result<(usize, usize)> {
        let mut places = Vec::with_capacity(hashes.len());
        for hash in hashes {
            places.push(self.position(hash)?);
        }
        let first = places.iter().min().copied();
        let last = places.iter().max().copied();
        first.zip(last).context("No commits were chosen")
    }

    /// The commit a rebase of those above `index` is onto, or `None` for one from the root.
    fn base(&mut self, index: usize) -> Result<Option<String>> {
        while self.read.len() <= index {
            if !self.read_more()? {
                let last = self.read.last();
                if last.is_some_and(|last| !last.parents.is_empty()) {
                    bail!(
                        "The commits below aren't in this shallow clone, so they can't be rebased on"
                    );
                }
                return Ok(None);
            }
        }
        Ok(Some(self.read[index].hash.clone()))
    }

    /// Where a rebase stops at commit `hash`, as lazygit's
    /// `BeginInteractiveRebaseForCommit`: a merge, which can't be given `edit`, by stopping first
    /// thing at it.
    pub(crate) fn stop_at(&mut self, hash: &str) -> Result<RebaseStop> {
        let index = self.position(hash)?;
        let base = self.base(index + 1)?;
        let commit = &self.read[index];
        Ok(if commit.is_merge() {
            RebaseStop {
                base: Some(commit.hash.clone()),
                edit: TodoEdit::Break(Vec::new()),
            }
        } else {
            RebaseStop {
                base,
                edit: stopping_at([&commit.hash]),
            }
        })
    }

    /// Whether commit `hash` is `HEAD`, which can be amended without a rebase.
    pub(crate) fn is_head(&self, hash: &str) -> Result<bool> {
        Ok(self.repo.head_hash()? == hash)
    }

    /// Where a rebase stops at commit `hash`, unless it is `HEAD`, which needs none.
    pub(crate) fn stop_below_head(&mut self, hash: &str) -> Result<Option<RebaseStop>> {
        (!self.is_head(hash)?)
            .then(|| self.stop_at(hash))
            .transpose()
    }

    /// The commit a rebase that changes commit `hash` is onto.
    pub(crate) fn base_of(&mut self, hash: &str) -> Result<Option<String>> {
        let index = self.position(hash)?;
        self.base(index + 1)
    }

    /// Where a rebase stops at each of `hashes`, oldest first, unless that is `HEAD` alone.
    pub(crate) fn stop_at_each(&mut self, hashes: &[String]) -> Result<Option<RebaseStop>> {
        if let [hash] = hashes
            && self.is_head(hash)?
        {
            return Ok(None);
        }
        let (_, last) = self.range(hashes)?;
        Ok(Some(RebaseStop {
            base: self.base(last + 1)?,
            edit: stopping_at(hashes),
        }))
    }

    /// The rebase that gives `hashes`, newest first, their `command` and `flag`.
    pub(crate) fn edit(
        &mut self,
        hashes: &[String],
        command: TodoCommand,
        flag: &str,
    ) -> Result<RebaseStop> {
        let (first, last) = self.range(hashes)?;
        let melds = matches!(command, TodoCommand::Squash | TodoCommand::Fixup);
        // A squash melds into the commit below, which has to be rebased too.
        let base = self.base(last + 1 + usize::from(melds))?;
        let commits = &self.read[first..=last];
        // A merge can't be given a command: it is left out.
        let changes = commits
            .iter()
            .filter(|commit| !commit.is_merge() && hashes.contains(&commit.hash))
            .map(|commit| TodoChange {
                hash: commit.hash.clone(),
                command,
                flag: flag.to_owned(),
            })
            .collect();
        Ok(match (command, commits) {
            (TodoCommand::Drop, [merge]) if merge.is_merge() => RebaseStop {
                base,
                edit: TodoEdit::DropMerge(merge.hash.clone()),
            },
            // Nor can it be given `edit`: the rebase stops at it from the start instead.
            (TodoCommand::Edit, [.., merge]) if merge.is_merge() => RebaseStop {
                base: Some(merge.hash.clone()),
                edit: TodoEdit::Break(changes),
            },
            _ => RebaseStop {
                base,
                edit: TodoEdit::Change(changes),
            },
        })
    }

    /// The first commit that isn't the checked-out branch's own: a merge, or one on a main branch.
    fn first_off_branch(&mut self) -> Result<Option<usize>> {
        self.find(is_off_branch)
    }

    /// The rebase of the checked-out branch's own commits that stops before the first.
    pub(crate) fn edit_branch(&mut self) -> Result<RebaseStop> {
        match self.first_off_branch()? {
            Some(index) if index > 0 => Ok(RebaseStop {
                base: Some(self.read[index].hash.clone()),
                edit: TodoEdit::Break(Vec::new()),
            }),
            _ => bail!("The checked-out branch has no commits of its own to rebase"),
        }
    }

    /// The commit a rebase that melds the fixups `of` into theirs is onto.
    pub(crate) fn fixups_base(&mut self, of: &FixupsOf) -> Result<Option<String>> {
        let lowest = match of {
            FixupsOf::Above(hash) => self.position(hash)?,
            FixupsOf::Branch => self
                .first_off_branch()?
                .and_then(|index| index.checked_sub(1))
                .context("The checked-out branch has no commits of its own to squash")?,
        };
        Ok(self.read[lowest].parents.first().cloned())
    }

    /// The branches of the stack below the checked-out one at each commit read, which a rebase
    /// moves: none unless `rebase.updateRefs` is set.
    fn stack(&mut self) -> Result<Vec<Vec<String>>> {
        if !self.repo.rebase().updates_refs() {
            return Ok(Vec::new());
        }
        let refs = read_once(&mut self.refs, || self.repo.refs())?;
        let current = match refs.head() {
            Head::Branch(name) => Some(name.as_str()),
            _ => None,
        };
        Ok(update_ref_branches(
            &self.read,
            read_once(&mut self.branches, || self.repo.branches().list(refs))?,
            current,
            &self.git.main_branches,
            read_once(&mut self.worktrees, || self.repo.worktrees().list())?,
        ))
    }

    /// The rebase that moves the commits of `hashes`, newest first, `to` somewhere else, as
    /// lazygit's `MoveCommitsTo`.
    pub(crate) fn move_to(&mut self, hashes: &[String], to: &MoveTo) -> Result<RebaseStop> {
        let (start, end) = self.range(hashes)?;
        let (index, branches) = match to {
            MoveTo::Below(hash) => (self.position(hash)? + 1, Vec::new()),
            MoveTo::Above { commit, branches } => (self.position(commit)?, branches.clone()),
        };
        let (index, branches_above) =
            move_commits_to_args(&self.stack()?, start, end, index, branches);
        // The commit they go above is rebased too only if some of its branches move to them.
        let base_index = (index + usize::from(!branches_above.is_empty())).max(end + 1);
        let base = self.base(base_index)?;
        Ok(RebaseStop {
            base,
            edit: TodoEdit::MoveCommits {
                hashes: hashes.to_vec(),
                after: self
                    .read
                    .get(index)
                    .filter(|_| base_index != index)
                    .map(|commit| commit.hash.clone()),
                refs_after: branches_above
                    .iter()
                    .map(|branch| format!("refs/heads/{branch}"))
                    .collect(),
            },
        })
    }

    /// Where a new fixup of commit `hash` goes, as the fork of lazygit's
    /// `moveFixupCommitToOwnerStackedBranch`: after the head of the nearest branch at or above
    /// it, unless no branch is there, `rebase.updateRefs` is unset, which would leave the stack
    /// behind, something is under way, or the commit is merged already.
    pub(crate) fn fixup_into_branch(&mut self, hash: &str) -> Result<Option<IntoBranch>> {
        if self.repo.operation().current().is_some() {
            return Ok(None);
        }
        let index = self.position(hash)?;
        if !self.repo.rebase().updates_refs() || self.read[index].status == CommitStatus::Merged {
            return Ok(None);
        }
        let refs = read_once(&mut self.refs, || self.repo.refs())?;
        let branches = read_once(&mut self.branches, || self.repo.branches().list(refs))?;
        // The checked-out branch's head, at the top, is where the fixup is made.
        let Some(at) = (1..=index)
            .rev()
            .find(|&at| (branches.iter()).any(|branch| branch.hash == self.read[at].hash))
        else {
            return Ok(None);
        };
        Ok(Some(IntoBranch {
            base: self.base(at + 1)?,
            head: self.read[at].hash.clone(),
        }))
    }

    /// `op` on the patch of commit `hash`, with where its rebase stops.
    pub(crate) fn patch(&mut self, op: &PatchOp, hash: &str) -> Result<poorgit_git::PatchOp> {
        use poorgit_git::PatchOp as Planned;
        Ok(match op {
            PatchOp::Apply { direction, stage } => Planned::Apply {
                reverse: *direction == PatchDirection::Reverse,
                stage: stage.clone(),
            },
            PatchOp::Remove => Planned::Remove(self.stop_at(hash)?),
            PatchOp::IntoIndex => Planned::IntoIndex(self.stop_at(hash)?),
            PatchOp::NewCommit {
                placement: CommitPlacement::After,
                summary,
                description,
            } => Planned::NewCommit {
                stop: self.stop_at(hash)?,
                summary: summary.clone(),
                description: description.clone(),
            },
            PatchOp::NewCommit {
                placement: CommitPlacement::Before,
                summary,
                description,
            } => {
                let parent =
                    (self.base_of(hash)?).context("There is no commit before the first")?;
                Planned::NewCommitBefore {
                    stop: self.stop_at(&parent)?,
                    summary: summary.clone(),
                    description: description.clone(),
                }
            }
            PatchOp::MoveTo(target) => {
                if self.position(target)? > self.position(hash)? {
                    Planned::MoveDown(self.stop_at(target)?)
                } else {
                    Planned::MoveUp {
                        stop: RebaseStop {
                            base: self.base_of(hash)?,
                            edit: stopping_at([hash, target]),
                        },
                        target: target.clone(),
                    }
                }
            }
        })
    }
}

fn stopping_at<Hash: Into<String>>(hashes: impl IntoIterator<Item = Hash>) -> TodoEdit {
    TodoEdit::Change(
        hashes
            .into_iter()
            .map(|hash| TodoChange::new(hash, TodoCommand::Edit))
            .collect(),
    )
}

#[cfg(test)]
mod tests {
    use poorgit_git::test_support::{git, open_repo, repo_with_commits};
    use pretty_assertions::assert_eq;

    use super::*;

    /// A repository whose `topic` is a stack on `main`.
    struct Stack {
        dir: tempfile::TempDir,
        repo: Repo,
        git: config::Git,
    }

    impl Stack {
        /// Commits `c3` to `c0` on `topic`, with `lower` at `c2`.
        fn new(updates_refs: bool) -> Result<Self> {
            let dir = tempfile::tempdir()?;
            let path = dir.path();
            git(path, &["init", "-q", "-b", "main"])?;
            git(
                path,
                &["config", "rebase.updateRefs", &updates_refs.to_string()],
            )?;
            git(path, &["commit", "-q", "--allow-empty", "-m", "base"])?;
            git(path, &["switch", "-q", "-c", "topic"])?;
            for subject in ["c3", "c2", "c1", "c0"] {
                git(path, &["commit", "-q", "--allow-empty", "-m", subject])?;
            }
            git(path, &["branch", "lower", "HEAD~2"])?;
            let repo = open_repo(path)?;
            Ok(Self {
                dir,
                repo,
                git: config::Git::default(),
            })
        }

        fn commits(&self) -> Commits<'_> {
            Commits::new(&self.repo, &self.git)
        }

        fn hash(&self, revision: &str) -> Result<String> {
            let hash = git(self.dir.path(), &["rev-parse", revision])?;
            Ok(hash.trim().to_owned())
        }

        fn c(&self, index: usize) -> Result<String> {
            self.hash(&format!("topic~{index}"))
        }
    }

    fn changes(command: TodoCommand, hashes: &[String]) -> TodoEdit {
        let change = |hash: &String| TodoChange::new(hash.clone(), command);
        TodoEdit::Change(hashes.iter().map(change).collect())
    }

    #[test]
    fn edits_commits_from_the_one_below_them() -> Result<()> {
        let stack = Stack::new(false)?;
        let range = [stack.c(1)?, stack.c(2)?];
        let edit = |command, base| -> Result<()> {
            let planned = stack.commits().edit(&range, command, "")?;
            let edit = changes(command, &range);
            assert_eq!(planned, RebaseStop { base, edit }, "{command:?}");
            Ok(())
        };
        edit(TodoCommand::Drop, Some(stack.c(3)?))?;
        edit(TodoCommand::Edit, Some(stack.c(3)?))?;
        // The commit they meld into is rebased too.
        edit(TodoCommand::Squash, Some(stack.hash("main")?))?;
        edit(TodoCommand::Fixup, Some(stack.hash("main")?))?;

        let root = [stack.hash("main")?];
        let planned = stack.commits().edit(&root, TodoCommand::Edit, "")?;
        assert_eq!(planned.base, None);
        Ok(())
    }

    #[test]
    fn stops_at_a_merge_first_thing_as_it_cant_be_given_a_command() -> Result<()> {
        let stack = Stack::new(false)?;
        let path = stack.dir.path();
        git(path, &["switch", "-q", "-c", "side", "topic~1"])?;
        git(path, &["commit", "-q", "--allow-empty", "-m", "side"])?;
        git(path, &["switch", "-q", "topic"])?;
        git(path, &["merge", "-q", "--no-ff", "-m", "merge", "side"])?;
        git(path, &["commit", "-q", "--allow-empty", "-m", "top"])?;
        let (top, merge) = (stack.hash("topic")?, stack.hash("topic~1")?);
        let at_merge = |changed: &[String]| RebaseStop {
            base: Some(merge.clone()),
            edit: TodoEdit::Break(
                changed
                    .iter()
                    .map(|hash| TodoChange::new(hash, TodoCommand::Edit))
                    .collect(),
            ),
        };
        let mut commits = stack.commits();
        assert_eq!(commits.stop_at(&merge)?, at_merge(&[]));
        assert_eq!(
            commits.edit(std::slice::from_ref(&merge), TodoCommand::Edit, "")?,
            at_merge(&[])
        );
        assert_eq!(
            commits.edit(&[top.clone(), merge.clone()], TodoCommand::Edit, "")?,
            at_merge(std::slice::from_ref(&top))
        );
        let dropped = commits.edit(std::slice::from_ref(&merge), TodoCommand::Drop, "")?;
        assert_eq!(dropped.edit, TodoEdit::DropMerge(merge.clone()));
        // The merge is the first commit that isn't the branch's own.
        assert_eq!(commits.edit_branch()?, at_merge(&[]));
        assert_eq!(commits.fixups_base(&FixupsOf::Branch)?, Some(merge));
        Ok(())
    }

    #[test]
    fn rebases_the_branchs_own_commits() -> Result<()> {
        let stack = Stack::new(false)?;
        let main = stack.hash("main")?;
        let mut commits = stack.commits();
        assert_eq!(
            commits.edit_branch()?,
            RebaseStop {
                base: Some(main.clone()),
                edit: TodoEdit::Break(Vec::new()),
            }
        );
        assert_eq!(commits.fixups_base(&FixupsOf::Branch)?, Some(main.clone()));
        let above = |hash| FixupsOf::Above(hash);
        assert_eq!(commits.fixups_base(&above(stack.c(1)?))?, Some(stack.c(2)?));
        assert_eq!(commits.fixups_base(&above(main))?, None, "from the root");

        git(stack.dir.path(), &["switch", "-q", "main"])?;
        let mut commits = stack.commits();
        assert!(commits.edit_branch().is_err());
        assert!(commits.fixups_base(&FixupsOf::Branch).is_err());
        Ok(())
    }

    #[test]
    fn changes_head_without_a_rebase() -> Result<()> {
        let stack = Stack::new(false)?;
        let mut commits = stack.commits();
        assert_eq!(commits.stop_below_head(&stack.c(0)?)?, None);
        assert_eq!(commits.stop_at_each(&[stack.c(0)?])?, None);
        let oldest_first = [stack.c(1)?, stack.c(0)?];
        assert_eq!(
            commits.stop_at_each(&oldest_first)?,
            Some(RebaseStop {
                base: Some(stack.c(2)?),
                edit: changes(TodoCommand::Edit, &oldest_first),
            })
        );
        Ok(())
    }

    #[test]
    fn moves_commits_among_the_branches_of_a_stack() -> Result<()> {
        let stack = Stack::new(true)?;
        let above = |commit, branches: &[&str]| MoveTo::Above {
            commit,
            branches: branches.iter().map(|&branch| branch.into()).collect(),
        };
        let c = |index| stack.c(index);
        for (moved, to, base, after, refs_after) in [
            // Down past a commit no branch is at, which `lower` follows by itself.
            (
                vec![c(2)?],
                MoveTo::Below(c(3)?),
                stack.hash("main")?,
                None,
                vec![],
            ),
            // Into the end of `lower`, which is then at them.
            (
                vec![c(1)?],
                above(c(2)?, &["lower"]),
                c(3)?,
                Some(c(2)?),
                vec!["lower"],
            ),
            // Just below `lower`'s head: it goes above what they went below.
            (
                vec![c(0)?, c(1)?],
                MoveTo::Below(c(2)?),
                c(3)?,
                None,
                vec![],
            ),
            // Out of `lower`, which is then at the commit below.
            (vec![c(2)?], MoveTo::Below(c(1)?), c(3)?, None, vec![]),
            (vec![c(2)?], above(c(0)?, &[]), c(3)?, Some(c(0)?), vec![]),
        ] {
            let planned = stack.commits().move_to(&moved, &to)?;
            assert_eq!(planned.base, Some(base), "{to:?}");
            assert_eq!(
                planned.edit,
                TodoEdit::MoveCommits {
                    hashes: moved,
                    after,
                    refs_after: refs_after
                        .iter()
                        .map(|name| format!("refs/heads/{name}"))
                        .collect(),
                },
                "{to:?}"
            );
        }
        Ok(())
    }

    #[test]
    fn puts_a_fixup_at_the_end_of_the_branch_of_its_commit() -> Result<()> {
        let stack = Stack::new(true)?;
        let into_lower = Some(IntoBranch {
            base: Some(stack.c(3)?),
            head: stack.c(2)?,
        });
        let mut commits = stack.commits();
        assert_eq!(commits.fixup_into_branch(&stack.c(2)?)?, into_lower);
        assert_eq!(commits.fixup_into_branch(&stack.c(3)?)?, into_lower);
        let on_top = commits.fixup_into_branch(&stack.c(1)?)?;
        assert_eq!(on_top, None, "of the checked-out branch");
        let merged = commits.fixup_into_branch(&stack.hash("main")?)?;
        assert_eq!(merged, None, "merged already");

        let without_update_refs = Stack::new(false)?;
        let c3 = without_update_refs.c(3)?;
        let behind = without_update_refs.commits().fixup_into_branch(&c3)?;
        assert_eq!(behind, None, "which would leave the stack behind");
        Ok(())
    }

    #[test]
    fn stops_where_a_patch_goes() -> Result<()> {
        use poorgit_git::PatchOp as Planned;
        let stack = Stack::new(false)?;
        let own = stack.c(1)?;
        let stop = |base: usize, hashes: &[usize]| -> Result<RebaseStop> {
            let hashes: Result<Vec<String>> = hashes.iter().map(|&at| stack.c(at)).collect();
            Ok(RebaseStop {
                base: Some(stack.c(base)?),
                edit: changes(TodoCommand::Edit, &hashes?),
            })
        };
        let new_commit = |before| PatchOp::NewCommit {
            placement: if before {
                CommitPlacement::Before
            } else {
                CommitPlacement::After
            },
            summary: "new".into(),
            description: String::new(),
        };
        let (summary, description) = ("new".to_owned(), String::new());
        for (op, planned) in [
            (PatchOp::Remove, Planned::Remove(stop(2, &[1])?)),
            (PatchOp::IntoIndex, Planned::IntoIndex(stop(2, &[1])?)),
            (
                PatchOp::MoveTo(stack.c(0)?),
                Planned::MoveUp {
                    stop: stop(2, &[1, 0])?,
                    target: stack.c(0)?,
                },
            ),
            (
                PatchOp::MoveTo(stack.c(2)?),
                Planned::MoveDown(stop(3, &[2])?),
            ),
            (
                new_commit(false),
                Planned::NewCommit {
                    stop: stop(2, &[1])?,
                    summary: summary.clone(),
                    description: description.clone(),
                },
            ),
            (
                new_commit(true),
                Planned::NewCommitBefore {
                    stop: stop(3, &[2])?,
                    summary,
                    description,
                },
            ),
        ] {
            assert_eq!(stack.commits().patch(&op, &own)?, planned, "{op:?}");
        }
        let root = stack.hash("main")?;
        assert!(stack.commits().patch(&new_commit(true), &root).is_err());
        Ok(())
    }

    #[test]
    fn plans_on_commits_further_down_than_a_frontend_loads() -> Result<()> {
        let dir = repo_with_commits(COMMIT_LIMIT + 1)?;
        let repo = open_repo(dir.path())?;
        let git_config = config::Git::default();
        let below = |commits: usize| git(dir.path(), &["rev-parse", &format!("HEAD~{commits}")]);
        let (last_loaded, root) = (below(COMMIT_LIMIT - 1)?, below(COMMIT_LIMIT)?);
        let mut commits = Commits::new(&repo, &git_config);
        assert_eq!(
            commits.stop_at(last_loaded.trim())?.base.as_deref(),
            Some(root.trim())
        );
        assert_eq!(commits.stop_at(root.trim())?.base, None);
        assert!(commits.stop_at("gone").is_err());
        Ok(())
    }
}
