use std::collections::HashSet;
use std::fmt;

use anyhow::{Context as _, Result, anyhow, bail};
use gix::bstr::{BStr, ByteSlice};

use crate::command::{check_output, display_args, failure_output, with_temporary_index};
use crate::paths::nul_separated;
use crate::{DiscardLoss, Head, Repo, Reset, ResetMode, discard};

/// Which changes a stash takes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StashKind {
    /// Those to tracked files.
    Tracked,
    /// Those to tracked files, leaving the staged ones in place too.
    KeepIndex,
    /// Every one, untracked files included.
    IncludeUntracked,
    /// Every one, untracked files included, leaving the index and working tree as they are.
    Snapshot,
    /// The staged ones.
    Staged,
    /// Those to tracked files that aren't staged.
    Unstaged,
}

/// Stashing changes and applying them again.
#[derive(Clone, Copy)]
pub struct RepoStash<'repo> {
    repo: &'repo Repo,
}

impl Repo {
    /// The stash.
    pub fn stash(&self) -> RepoStash<'_> {
        RepoStash { repo: self }
    }
}

impl RepoStash<'_> {
    /// Runs `change` with the changes to tracked files stashed as `message`, if there are any,
    /// and applies them again after, even if it fails.
    pub fn with_auto_stash<E: fmt::Display + From<anyhow::Error>>(
        &self,
        message: &str,
        change: impl FnOnce() -> Result<(), E>,
    ) -> Result<(), E> {
        if !self.repo.working_tree().has_changes_to_tracked_files()? {
            return change();
        }
        self.push_tracked(message)?;
        let changed = change();
        let Err(kept) = self.unstash(message) else {
            return changed;
        };
        match changed {
            Ok(()) => Err(kept.into()),
            Err(error) => Err(anyhow!("{error:#}\n\n{kept}").into()),
        }
    }

    /// Pops the newest stash entry, `message`, with what was staged staged again if it still
    /// applies.
    pub fn unstash(&self, message: &str) -> Result<()> {
        self.pop_with_index().map_err(|error| {
            anyhow!("Your changes are still in the stash, as \"{message}\": {error:#}")
        })
    }

    fn pop_with_index(&self) -> Result<()> {
        let popped = self.run_apply(&["pop", "--index", "--quiet"], 0);
        // git changes nothing where what was staged doesn't apply.
        if popped.is_err() && !self.repo.working_tree().has_changes_to_tracked_files()? {
            if self.repo.losses().only_staged_in("stash@{0}")?.is_empty() {
                return self.pop(0);
            }
            self.apply(0)?;
            bail!("The files are as they were, but what was staged couldn't be staged again");
        }
        popped
    }

    /// Stashes the changes to tracked files as `message`, failing where that would lose anything.
    pub fn push_tracked(&self, message: &str) -> Result<()> {
        // git does a hard reset once it has stashed them.
        self.repo.reset().check_overwrites_nothing("HEAD")?;
        if self
            .repo
            .reset()
            .operation_ended_by(ResetMode::Hard)
            .is_some()
        {
            bail!(
                "stashing your changes would end what is under way. You need to finish or abort \
                 it first."
            );
        }
        self.push(StashKind::Tracked, message)
    }

    /// What stashing the changes `kind` takes would lose for good: git does a hard reset once it has
    /// stashed them.
    pub fn push_losses(&self, kind: StashKind) -> Result<Vec<DiscardLoss>> {
        match kind {
            StashKind::Snapshot | StashKind::Unstaged => return Ok(Vec::new()),
            StashKind::Staged => {
                return Ok(Vec::from_iter(
                    self.repo.reset().operation_ended_by(ResetMode::Mixed),
                ));
            }
            StashKind::Tracked | StashKind::KeepIndex | StashKind::IncludeUntracked => {}
        }
        let takes_untracked = kind == StashKind::IncludeUntracked;
        let resets = takes_untracked || self.repo.working_tree().has_changes_to_tracked_files()?;
        if !resets {
            return Ok(Vec::new());
        }
        let mut overwritten = self.repo.reset().overwritten("HEAD")?;
        if takes_untracked {
            let untracked = ["ls-files", "-z", "--others", "--exclude-standard", "--"];
            let untracked = self
                .repo
                .git_on_paths(self.repo.reading(untracked), &overwritten)?;
            let stashed: HashSet<&[u8]> = nul_separated(&untracked).collect();
            overwritten.retain(|path| !stashed.contains(path.as_slice()));
        }
        let mut losses = Vec::from_iter(self.repo.reset().operation_ended_by(ResetMode::Hard));
        losses.extend(discard::loss(DiscardLoss::Overwritten, &overwritten));
        Ok(losses)
    }

    /// Stashes the changes `kind` takes, with `message` if there is one.
    pub fn push(&self, kind: StashKind, message: &str) -> Result<()> {
        let mut args = vec!["stash", "push"];
        args.extend(match kind {
            StashKind::Tracked => None,
            StashKind::KeepIndex => Some("--keep-index"),
            StashKind::IncludeUntracked => Some("--include-untracked"),
            StashKind::Snapshot => return self.push_snapshot(message),
            StashKind::Staged => return self.push_staged(message),
            StashKind::Unstaged => return self.push_unstaged(message),
        });
        if !message.trim().is_empty() {
            args.extend(["-m", message]);
        }
        self.repo.run_git(&args)
    }

    /// Stores a stash entry as `git stash push --include-untracked` would make it. `git stash
    /// create` leaves the files alone, but can't take untracked ones, so they are added to what
    /// it makes.
    fn push_snapshot(&self, message: &str) -> Result<()> {
        let untracked = self
            .repo
            .reading(["ls-files", "-z", "--others", "--exclude-standard"])
            .stdout()?;
        // Those that end so are repositories, which git doesn't stash either.
        let untracked: Vec<&BStr> = nul_separated(&untracked)
            .filter(|path| !path.ends_with(b"/"))
            .map(BStr::new)
            .collect();
        let tracked = self.repo.writing(["stash", "create"]).line()?;
        let (tree, index) = if tracked.is_empty() {
            if untracked.is_empty() {
                bail!("There are no changes to stash");
            }
            ("HEAD^{tree}".to_owned(), "HEAD^{tree}".to_owned())
        } else {
            (
                format!("{tracked}^{{tree}}"),
                format!("{tracked}^2^{{tree}}"),
            )
        };
        let untracked_tree = if untracked.is_empty() {
            None
        } else {
            let tree = with_temporary_index(|env| {
                self.repo.git_on_paths(
                    self.repo.writing(["add", "--sparse", "--"]).with_env(env),
                    &untracked,
                )?;
                self.repo.writing(["write-tree"]).with_env(env).stdout()
            })?;
            Some(tree.to_str_lossy().trim().to_owned())
        };
        self.store("HEAD", &tree, &index, untracked_tree.as_deref(), message)
    }

    /// Stashes the staged changes, as `git stash push --staged` does, but leaving no entry where
    /// they can't be told from the unstaged ones.
    fn push_staged(&self, message: &str) -> Result<()> {
        let plan = self.repo.reset().plan(&Reset::Staged)?;
        let index = self.repo.writing(["write-tree"]).line()?;
        self.store("HEAD", &index, &index, None, message)?;
        let Err(error) = self.repo.reset().carry_out(&plan) else {
            return Ok(());
        };
        // The index still has them all.
        self.drop(0)?;
        Err(error)
    }

    /// Stashes the unstaged changes to tracked files. Unlike lazygit, which commits the staged ones
    /// meanwhile, it moves no branch and runs no hooks: the entry's base is a commit of the index.
    fn push_unstaged(&self, message: &str) -> Result<()> {
        let plan = self.repo.reset().plan(&Reset::Unstaged)?;
        if plan.losses().is_empty() {
            bail!("There are no unstaged changes to stash");
        }
        let changes = self.repo.writing(["stash", "create"]).line()?;
        let index = self.repo.writing(["write-tree"]).line()?;
        let base = self.commit_tree(&index, &["HEAD"], "staged changes")?;
        let tree = format!("{changes}^{{tree}}");
        self.store(&base, &tree, &index, None, message)?;
        // Some of the files may be restored by then, so the entry stays.
        self.repo
            .reset()
            .carry_out(&plan)
            .context("The changes are in the stash, but couldn't be taken out of the files")
    }

    /// Stores a stash entry of the changes from commit `base` to `tree`, laid out and named as
    /// git's own are, with the trees of the index and of any untracked files.
    fn store(
        &self,
        base: &str,
        tree: &str,
        index: &str,
        untracked: Option<&str>,
        message: &str,
    ) -> Result<()> {
        let branch = match self.repo.head()? {
            Head::Branch(name) => name,
            Head::Detached(_) => "(no branch)".into(),
        };
        let at = self
            .repo
            .reading(["log", "-1", "--no-show-signature", "--format=%h %s"])
            .line()?;
        let at = format!("{branch}: {at}");
        let message = match message.trim() {
            "" => format!("WIP on {at}"),
            message => format!("On {branch}: {message}"),
        };
        let index = self.commit_tree(index, &[base], &format!("index on {at}"))?;
        let untracked = untracked
            .map(|tree| self.commit_tree(tree, &[], &format!("untracked files on {at}")))
            .transpose()?;
        let mut parents = vec![base, &index];
        parents.extend(untracked.as_deref());
        let stash = self.commit_tree(tree, &parents, &message)?;
        self.repo
            .run_git(&["stash", "store", "-m", &message, &stash])
    }

    /// Makes a commit that nothing leads to yet.
    fn commit_tree(&self, tree: &str, parents: &[&str], message: &str) -> Result<String> {
        let parents = parents.iter().flat_map(|parent| ["-p", *parent]);
        let args = ["commit-tree", tree, "-m", message].into_iter();
        self.repo
            .writing(args.chain(parents).collect::<Vec<_>>())
            .line()
    }

    /// The index of the stash entry of commit `hash`, which changes as others come and go.
    pub fn index_of(&self, hash: &str) -> Result<usize> {
        self.repo
            .history()
            .reflog("refs/stash")?
            .iter()
            .position(|entry| entry.hash == hash)
            .context("That stash entry is no longer there")
    }

    /// Applies stash entry `index`, keeping it.
    pub fn apply(&self, index: usize) -> Result<()> {
        self.run_apply(&["apply", "--quiet"], index)
    }

    /// Applies stash entry `index` and drops it.
    pub fn pop(&self, index: usize) -> Result<()> {
        self.run_apply(&["pop", "--quiet"], index)
    }

    pub fn drop(&self, index: usize) -> Result<()> {
        self.repo.run_git(&["stash", "drop", &stash_ref(index)])
    }

    /// Gives stash entry `index` a new message, as lazygit does: dropped, then stored again with
    /// it, which makes it the newest.
    pub fn rename(&self, index: usize, message: &str) -> Result<()> {
        let hash = self.repo.reading(["rev-parse", &stash_ref(index)]).line()?;
        self.drop(index)?;
        let mut args = vec!["stash", "store"];
        let message = message.trim();
        if !message.is_empty() {
            args.extend(["-m", message]);
        }
        args.push(&hash);
        self.repo.run_git(&args)
    }

    fn run_apply(&self, subcommand: &[&str], index: usize) -> Result<()> {
        let stash = stash_ref(index);
        let args = [&["stash"], subcommand, &[stash.as_str()]].concat();
        let output = self.repo.writing(&args).output()?;
        if output.status.success() {
            return Ok(());
        }
        // `--quiet` drops git's `CONFLICT` lines along with its trailing `git status`.
        if output.status.code() == Some(1) {
            let conflicted = self.conflicted_paths()?;
            if !conflicted.is_empty() {
                let mut lines: Vec<String> = conflicted
                    .into_iter()
                    .map(|path| format!("CONFLICT: {path}"))
                    .collect();
                let said = failure_output(&output);
                if !said.is_empty() {
                    lines.push(said.to_str_lossy().into_owned());
                }
                bail!("git {} failed: {}", display_args(&args), lines.join("\n"));
            }
        }
        check_output(&args, output)?;
        Ok(())
    }

    fn conflicted_paths(&self) -> Result<Vec<String>> {
        let index = self.repo.gix.open_index()?;
        let mut paths: Vec<String> = index
            .entries()
            .iter()
            .filter(|entry| entry.stage() != gix::index::entry::Stage::Unconflicted)
            .map(|entry| entry.path(&index).to_str_lossy().into_owned())
            .collect();
        paths.dedup();
        Ok(paths)
    }

    /// What applying stash entry `index` would lose for good, as `RepoMerge::losses`. git refuses to
    /// put back untracked files over others.
    pub fn losses(&self, index: usize) -> Result<Vec<DiscardLoss>> {
        let entry = stash_ref(index);
        self.repo.losses().applying([(format!("{entry}^1"), entry)])
    }
}

pub(crate) fn stash_ref(index: usize) -> String {
    format!("refs/stash@{{{index}}}")
}
