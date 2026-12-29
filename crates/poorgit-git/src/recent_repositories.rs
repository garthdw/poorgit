use std::path::{Path, PathBuf};
use std::thread;

use crate::{GitProgram, Head, Repo};

/// A repository opened before, to offer again.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecentRepository {
    pub path: PathBuf,
    /// What it has checked out, unless that can't be read.
    pub head: Option<Head>,
}

/// Those of the repositories at `paths` that are still there, in the same order, but for the one
/// at `open`.
pub fn recent_repositories(
    paths: &[PathBuf],
    open: &Path,
    git: &GitProgram,
) -> Vec<RecentRepository> {
    let paths: Vec<&PathBuf> = paths
        .iter()
        .filter(|path| *path != open && path.join(".git").exists())
        .collect();
    let at_once = thread::available_parallelism().map_or(1, usize::from);
    let read = |paths: &[&PathBuf]| -> Vec<RecentRepository> {
        paths
            .iter()
            .map(|&path| RecentRepository {
                path: path.clone(),
                head: Repo::open(path, git).and_then(|repo| repo.head()).ok(),
            })
            .collect()
    };
    thread::scope(|scope| {
        let readers: Vec<_> = paths
            .chunks(paths.len().div_ceil(at_once).max(1))
            .map(|paths| scope.spawn(move || read(paths)))
            .collect();
        readers
            .into_iter()
            .flat_map(|reader| {
                reader
                    .join()
                    .unwrap_or_else(|panic| std::panic::resume_unwind(panic))
            })
            .collect()
    })
}

#[cfg(test)]
mod tests {
    use crate::test_support::{git, repo_with};
    use anyhow::Result;
    use pretty_assertions::assert_eq;

    use super::*;

    #[test]
    fn lists_the_others_still_there_with_what_they_have_checked_out() -> Result<()> {
        let (_open_dir, open) = repo_with("one\n", "one")?;
        let (_detached_dir, detached) = repo_with("one\n", "one")?;
        git(detached.workdir(), &["checkout", "--detach"])?;
        let (branch_dir, branch) = repo_with("one\n", "one")?;
        git(branch.workdir(), &["checkout", "-b", "topic/nested"])?;
        let moved = branch_dir.path().join("moved");
        let paths =
            [branch.workdir(), open.workdir(), &moved, detached.workdir()].map(Path::to_path_buf);

        let found = recent_repositories(&paths, open.workdir(), open.git());

        assert_eq!(
            found,
            [
                RecentRepository {
                    path: branch.workdir().into(),
                    head: Some(Head::Branch("topic/nested".into())),
                },
                RecentRepository {
                    path: detached.workdir().into(),
                    head: Some(detached.head()?),
                },
            ]
        );
        Ok(())
    }
}
