//! The repository's worktrees and submodules, as lazygit's panels for them list them.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result, bail};
use gix::bstr::ByteSlice;

use crate::rebase::rebased_branch_in;
use crate::{DiscardLoss, Head, Repo};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Worktree {
    /// Its directory's name, after those of as many parents as tell it from the others'.
    pub name: String,
    pub path: PathBuf,
    /// The branch checked out in it, if any, or that a rebase or bisect under way there left
    /// it on, as lazygit's `WorktreeLoader` lists it.
    pub branch: Option<String>,
    /// Whether `branch` is being rebased or bisected there rather than checked out.
    pub rebasing_or_bisecting: bool,
    /// The commit its `HEAD` is at, abbreviated, for a detached one; empty otherwise.
    pub head: String,
    /// Whether it is the repository's main worktree, rather than a linked one.
    pub main: bool,
    /// Whether it is the one poorgit has open.
    pub current: bool,
    /// Whether its directory isn't there, as lazygit's `IsPathMissing`.
    pub missing: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Submodule {
    pub name: String,
    /// Where it is checked out, in the working tree.
    pub path: PathBuf,
}

impl Repo {
    /// The main worktree, then the linked ones.
    pub fn worktrees(&self) -> Result<Vec<Worktree>> {
        let main = self.repo.main_repo()?;
        let mut repos = vec![(main.workdir().map(PathBuf::from), main, true)];
        for proxy in self.repo.worktrees()? {
            let path = proxy.base()?;
            let repo = proxy.into_repo_with_possibly_inaccessible_worktree()?;
            repos.push((Some(path), repo, false));
        }
        let repos: Vec<(PathBuf, gix::Repository, bool)> = repos
            .into_iter()
            .filter_map(|(path, repo, main)| {
                let path = path?;
                Some((path.canonicalize().unwrap_or(path), repo, main))
            })
            .collect();
        let paths: Vec<PathBuf> = repos.iter().map(|(path, ..)| path.clone()).collect();
        repos
            .into_iter()
            .map(|(path, repo, main)| {
                let (checked_out, head) = match self.worktree_head(&repo)? {
                    Head::Branch(branch) => (Some(branch), String::new()),
                    Head::Detached(id) => (None, id),
                };
                // A rebase or bisect detaches HEAD, and names the branch it left in the git dir.
                let busy = checked_out
                    .is_none()
                    .then(|| busy_branch(repo.git_dir()))
                    .flatten();
                Ok(Worktree {
                    current: path == self.workdir,
                    missing: !path.exists(),
                    name: unique_name(&path, &paths),
                    path,
                    rebasing_or_bisecting: busy.is_some(),
                    branch: checked_out.or(busy),
                    head,
                    main,
                })
            })
            .collect()
    }

    /// The submodules `.gitmodules` names, by where they are in the working tree.
    pub fn submodules(&self) -> Result<Vec<Submodule>> {
        // With the file in neither the working tree nor the index, gix looks for it in `HEAD`,
        // which it can't read from a reftable.
        if self.uses_reftable()
            && self.repo.open_modules_file()?.is_none()
            && self
                .repo
                .index_or_empty()?
                .entry_by_path(b".gitmodules".as_bstr())
                .is_none()
        {
            return Ok(Vec::new());
        }
        let Some(submodules) = self.repo.submodules()? else {
            return Ok(Vec::new());
        };
        submodules
            .map(|submodule| {
                let path = submodule.path()?;
                Ok(Submodule {
                    name: submodule.name().to_str_lossy().into_owned(),
                    path: self.workdir.join(
                        gix::path::from_bstr(path.as_bstr())
                            .context("a submodule's path isn't a path here")?,
                    ),
                })
            })
            .collect()
    }

    /// Adds a worktree at `path` checking out `base`, or a new branch `branch` made from it,
    /// as lazygit's `WorktreeCommands.New`.
    pub fn add_worktree(&self, path: &str, base: &str, branch: Option<&str>) -> Result<()> {
        let mut args = vec!["worktree", "add"];
        if let Some(branch) = branch {
            args.extend(["-b", branch]);
        }
        args.extend([path, base]);
        self.git_stdout(&args)?;
        Ok(())
    }

    /// Detaches the worktree at `path` at the commit it has checked out, keeping its changes, as
    /// lazygit's `WorktreeCommands.Detach`.
    pub fn detach_worktree(&self, path: &Path) -> Result<()> {
        let args = ["-C", "checkout", "--detach"].map(OsStr::new);
        self.git_stdout(&[args[0], path.as_os_str(), args[1], args[2]])?;
        Ok(())
    }

    /// Removes the linked worktree at `path`, losing no more than is `accepted`.
    pub fn remove_worktree(&self, path: &Path, accepted: &[DiscardLoss]) -> Result<()> {
        // git doesn't refuse over ignored files, or commits no branch has.
        self.check_losses(path, accepted)?;
        let remove = ["worktree", "remove"].map(OsStr::new);
        if self
            .git_stdout(&[&remove[..], &[path.as_os_str()]].concat())
            .is_err()
        {
            // It does over changes, accepted or not, and over a submodule however clean it is.
            self.check_losses(path, accepted)?;
            let force = ["--force".as_ref(), path.as_os_str()];
            self.git_stdout(&[&remove[..], &force].concat())?;
        }
        Ok(())
    }

    /// Fails if removing the linked worktree at `path` would lose more than is `accepted`.
    fn check_losses(&self, path: &Path, accepted: &[DiscardLoss]) -> Result<()> {
        let losses = self.worktree_losses(path)?;
        if !losses.iter().all(|loss| loss.is_among(accepted)) {
            bail!("{} has changed since it was checked", path.display());
        }
        Ok(())
    }
}

/// The shortest end of `path` that none of the other `paths` has, as lazygit's
/// `getUniqueNamesFromPaths` names worktrees.
fn unique_name(path: &Path, paths: &[PathBuf]) -> String {
    path.ancestors()
        .skip(1)
        .filter_map(|parent| path.strip_prefix(parent).ok())
        .find(|name| {
            paths
                .iter()
                .all(|other| other == path || !other.ends_with(name))
        })
        .unwrap_or(path)
        .display()
        .to_string()
}

/// The branch a rebase or bisect under way in the worktree of `git_dir` left, as lazygit's
/// `rebasedBranch` and `bisectedBranch` read it.
fn busy_branch(git_dir: &Path) -> Option<String> {
    rebased_branch_in(git_dir).or_else(|| {
        let start = std::fs::read_to_string(git_dir.join("BISECT_START")).ok()?;
        Some(start.trim().to_owned())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_paths_by_as_many_directories_as_tell_them_apart() {
        for (paths, expected) in [
            (&["/my/path/one"][..], &["one"][..]),
            (
                &["/a/b/c/d", "/a/b/c/e", "/a/b/f/d", "/a/e/c/d"],
                &["b/c/d", "e", "f/d", "e/c/d"],
            ),
            (&["/a/b/c", "/a/b/c", "/a/d/c"], &["b/c", "b/c", "d/c"]),
            (&["/c", "/a/c"], &["/c", "a/c"]),
        ] {
            let paths: Vec<PathBuf> = paths.iter().map(PathBuf::from).collect();
            let names: Vec<String> = paths.iter().map(|path| unique_name(path, &paths)).collect();
            assert_eq!(names, expected);
        }
    }
}
