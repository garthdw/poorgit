//! Checking files out of a commit, and discarding its changes to them, as lazygit's commit files
//! panel does.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result, bail};
use gix::bstr::{BStr, BString, ByteSlice as _};
use gix::index::entry::{Flags, Mode, Stage};

use crate::discard::loss;
use crate::paths::{composed, in_worktree, is_directory, is_within, nul_separated};
use crate::{DiscardLoss, File, Repo};

/// Putting the files of a commit in the working tree.
#[derive(Clone, Copy)]
pub struct RepoCommitFiles<'repo> {
    repo: &'repo Repo,
}

impl Repo {
    /// The files of commits, to check out.
    pub fn commit_files(&self) -> RepoCommitFiles<'_> {
        RepoCommitFiles { repo: self }
    }
}

impl RepoCommitFiles<'_> {
    /// What checking out the file or directory `path` of commit `hash` would lose for good. Fails
    /// where there are changes to it, as lazygit does, or where it would delete what isn't at the
    /// path of one of its files.
    pub fn checkout_losses(
        &self,
        hash: &str,
        path: &BStr,
        rename_threshold: u32,
    ) -> Result<Vec<DiscardLoss>> {
        let index = self.repo.gix.index_or_empty()?;
        let ignores_case = self.repo.gix.config_snapshot().boolean("core.ignoreCase") == Some(true);
        let composes_accents = self.repo.composes_accents();
        let entries = index.prepare_icase_backing(gix::index::accelerate::Mode::Lazy);
        // git finds a file whose name is spelled otherwise on disk.
        let tracked = |path: &BStr| {
            let path = if composes_accents {
                composed(path)
            } else {
                path.to_owned()
            };
            index
                .entry_by_path_icase(path.as_bstr(), ignores_case, &entries)
                .filter(|entry| entry.stage() == Stage::Unconflicted)
        };
        let changed: Vec<File> = self
            .repo
            .working_tree()
            .status(rename_threshold)?
            .into_iter()
            .filter(|file| !file.is_untracked())
            .filter(|file| {
                tracked(file.path.as_bstr()).is_none_or(|entry| entry.mode != Mode::COMMIT)
            })
            .collect();
        if changed
            .iter()
            .flat_map(File::paths)
            .any(|changed| is_within(changed, path))
        {
            bail!(
                "You have local modifications for the file(s) you are trying to check out. You \
                 need to stash or discard these first."
            );
        }
        let changed = changed
            .iter()
            .map(|file| self.repo.full_path(file.path.as_bstr()))
            .collect::<Result<BTreeSet<PathBuf>>>()?;
        // git doesn't look for changes to a file that is assume-unchanged or skip-worktree.
        let in_git = |full: &Path| {
            !changed.contains(full)
                && in_worktree(full, &self.repo.workdir)
                    .and_then(tracked)
                    .is_some_and(|entry| {
                        entry.mode != Mode::COMMIT
                            && !entry
                                .flags
                                .intersects(Flags::ASSUME_VALID | Flags::SKIP_WORKTREE)
                    })
        };

        let entries = self.repo.losses().tree_entries_at(hash, path)?;
        if entries.is_empty() {
            let short = crate::short_hash(hash);
            bail!("{path} isn't in {short}, so there is nothing to check out");
        }
        let mut overwritten = Vec::new();
        for (path, is_submodule) in entries {
            let path = path.as_bstr();
            let full = self.repo.full_path(path)?;
            // git leaves the directory of a submodule alone.
            if is_submodule && is_directory(&full) {
                continue;
            }
            match self.repo.occupant(&full, &in_git)? {
                None => {}
                Some(in_the_way) if in_the_way == full => {
                    overwritten.push(self.repo.shown_path(&full));
                }
                Some(in_the_way) => bail!(
                    "checking out {path} would delete {}, which has taken its place",
                    in_the_way.display()
                ),
            }
        }
        Ok(Vec::from_iter(loss(DiscardLoss::Overwritten, overwritten)))
    }

    /// Has the file or directory `path` be as it is in commit `hash`, in the index too. Other
    /// files of the directory stay.
    pub fn checkout(&self, hash: &str, path: &BStr) -> Result<()> {
        // `submodule.recurse` would have it lose the changes in submodules.
        let checkout = ["checkout", "--no-recurse-submodules", hash, "--"];
        self.repo
            .git_on_paths(self.repo.writing(checkout), &[path])?;
        Ok(())
    }

    /// Has the index and working tree, which have no changes, have the files at `paths` as the
    /// first parent of `HEAD`, which commit `hash` is or was rebased as. Fails if that would change
    /// others, or overwrite an untracked file.
    pub(crate) fn take_back(&self, hash: &str, paths: &[BString]) -> Result<()> {
        let head = self.repo.head_hash()?;
        if head != hash && !self.repo.rebase().reached(hash) {
            bail!("the rebase isn't at {}", crate::short_hash(hash));
        }
        let parent = self.repo.history().first_parent(&head)?;
        let mut entries = String::new();
        for path in paths {
            let path = path
                .to_str()
                .context("can't discard a path that isn't UTF-8")?;
            entries.push_str(&format!("0 {}\t{path}\0", "0".repeat(head.len())));
        }
        if let Some(parent) = &parent {
            let tree = self
                .repo
                .gix
                .find_commit(gix::ObjectId::from_hex(parent.as_bytes())?)?
                .tree()?;
            for path in paths {
                let path = path
                    .to_str()
                    .context("can't discard a path that isn't UTF-8")?;
                if let Some(entry) = tree.lookup_entry_by_path(path)?
                    && !entry.mode().is_tree()
                {
                    let mode = entry.mode();
                    let kind = if mode.is_commit() { "commit" } else { "blob" };
                    entries.push_str(&format!(
                        "{:06o} {kind} {}\t{path}\0",
                        mode.value(),
                        entry.id()
                    ));
                }
            }
        }
        let update = ["update-index", "-z", "--index-info"];
        let tree = self
            .repo
            .patches()
            .changed_tree("HEAD", &update, &entries)?;

        let diff = [
            "diff-tree",
            "-r",
            "-z",
            "--name-only",
            "--no-renames",
            "HEAD",
            &tree,
        ];
        let changed = self.repo.reading(diff).stdout()?;
        let chosen: BTreeSet<&[u8]> = paths.iter().map(|path| path.as_bytes()).collect();
        if let Some(other) = nul_separated(&changed).find(|path| !chosen.contains(path)) {
            bail!("that would also discard the changes to {}", other.as_bstr());
        }
        let read_tree = [
            "read-tree",
            "-m",
            "-u",
            "--no-recurse-submodules",
            "HEAD",
            &tree,
        ];
        self.repo.run_git(&read_tree)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{git, open_repo};
    use pretty_assertions::assert_eq;

    /// A repository whose first commit has `dir/a`, `dir/b`, `[id]` and `gone` saying `old`, and
    /// whose second has them say `new`, but for `gone`, deleted.
    struct Changed {
        dir: tempfile::TempDir,
        repo: Repo,
        old: String,
    }

    impl Changed {
        fn new() -> Result<Self> {
            let dir = tempfile::tempdir()?;
            let path = dir.path();
            git(path, &["init", "-q", "-b", "main"])?;
            std::fs::create_dir(path.join("dir"))?;
            for content in ["old", "new"] {
                for name in ["dir/a", "dir/b", "[id]", "i", "gone"] {
                    std::fs::write(path.join(name), content)?;
                }
                if content == "new" {
                    std::fs::remove_file(path.join("gone"))?;
                }
                git(path, &["add", "."])?;
                git(path, &["commit", "-q", "-m", content])?;
            }
            let old = git(path, &["rev-parse", "HEAD~1"])?.trim().to_owned();
            let repo = open_repo(path)?;
            Ok(Self { dir, repo, old })
        }

        fn write(&self, name: &str, content: &str) -> Result<()> {
            Ok(std::fs::write(self.dir.path().join(name), content)?)
        }

        fn read(&self, name: &str) -> Result<String> {
            Ok(std::fs::read_to_string(self.dir.path().join(name))?)
        }

        fn git(&self, args: &[&str]) -> Result<String> {
            git(self.dir.path(), args)
        }

        fn losses(&self, path: &str) -> Result<Vec<DiscardLoss>, String> {
            self.repo
                .commit_files()
                .checkout_losses(&self.old, path.into(), 50)
                .map_err(|error| format!("{error:#}"))
        }

        fn check_out(&self, path: &str) -> Result<()> {
            assert_eq!(self.losses(path), Ok(Vec::new()), "{path}");
            self.repo.commit_files().checkout(&self.old, path.into())
        }

        fn refuses(&self, path: &str, why: &str) {
            let losses = self.losses(path);
            assert!(
                losses.as_ref().is_err_and(|error| error.contains(why)),
                "{path}: {losses:?}"
            );
        }
    }

    fn overwritten(paths: &[&str]) -> Result<Vec<DiscardLoss>, String> {
        let paths = paths.iter().map(ToString::to_string).collect();
        Ok(vec![DiscardLoss::Overwritten(paths)])
    }

    #[test]
    fn tells_whether_a_rewritten_commit_has_the_same_changes() -> Result<()> {
        let changed = Changed::new()?;
        let versions = || -> Result<_> {
            let commit = changed
                .repo
                .history()
                .files(&changed.repo.head_hash()?, 50)?;
            Ok(commit.versions)
        };
        let before = versions()?;
        changed.git(&["commit", "-q", "--amend", "-m", "reworded"])?;
        assert_eq!(versions()?, before);
        changed.write("i", "newer")?;
        changed.git(&["commit", "-qa", "--amend", "-m", "amended"])?;
        let after = versions()?;
        let path = |name: &str| BString::from(name);
        assert_ne!(after.get(&path("i")), before.get(&path("i")));
        assert_eq!(after.get(&path("dir/a")), before.get(&path("dir/a")));
        Ok(())
    }

    #[test]
    fn checks_out_files_and_directories_of_a_commit() -> Result<()> {
        let changed = Changed::new()?;
        changed.check_out("[id]")?;
        assert_eq!(changed.read("[id]")?, "old");
        assert_eq!(changed.read("i")?, "new", "a path is no pattern");
        changed.write("dir/untracked", "kept")?;
        changed.check_out("dir")?;
        assert_eq!(changed.read("dir/b")?, "old");
        assert_eq!(changed.read("dir/untracked")?, "kept");
        changed.git(&["reset", "-q", "--hard"])?;
        changed.check_out(".")?;
        assert_eq!(
            changed.git(&["status", "--porcelain"])?,
            "M  [id]\nM  dir/a\nM  dir/b\nA  gone\nM  i\n?? dir/untracked\n"
        );
        Ok(())
    }

    #[test]
    fn checks_out_nothing_over_changes() -> Result<()> {
        let changed = Changed::new()?;
        changed.write("dir/a", "changed")?;
        changed.refuses("dir", "local modifications");
        changed.refuses(".", "local modifications");
        changed.check_out("dir/b")?;
        changed.refuses("dir/b", "local modifications");
        changed.write("gone", "staged anew")?;
        changed.git(&["add", "gone"])?;
        changed.refuses("gone", "local modifications");
        changed.refuses("di", "isn't in");
        Ok(())
    }

    #[test]
    fn asks_before_overwriting_what_git_has_no_copy_of() -> Result<()> {
        let changed = Changed::new()?;
        changed.write("gone", "untracked")?;
        assert_eq!(changed.losses("gone"), overwritten(&["gone"]));
        changed.write(".git/info/exclude", "gone")?;
        assert_eq!(changed.losses("."), overwritten(&["gone"]), "ignored");
        std::fs::remove_file(changed.dir.path().join("gone"))?;
        std::os::unix::fs::symlink("nowhere", changed.dir.path().join("gone"))?;
        assert_eq!(changed.losses("gone"), overwritten(&["gone"]), "a link");
        for flag in ["--assume-unchanged", "--skip-worktree"] {
            let changed = Changed::new()?;
            changed.git(&["update-index", flag, "dir/a"])?;
            changed.write("dir/a", "hidden")?;
            assert_eq!(changed.losses("dir"), overwritten(&["dir/a"]), "{flag}");
        }
        Ok(())
    }

    #[test]
    fn finds_a_file_however_its_name_is_spelled() -> Result<()> {
        if !poorgit_platform::git::CAN_COMPOSE_ACCENTS {
            return Ok(());
        }
        let changed = Changed::new()?;
        changed.git(&["config", "core.precomposeUnicode", "true"])?;
        changed.git(&["config", "core.ignoreCase", "true"])?;
        changed.write("cafe\u{301}", "clean")?;
        changed.git(&["add", "."])?;
        changed.git(&["commit", "-q", "-m", "accent"])?;
        std::fs::rename(changed.dir.path().join("i"), changed.dir.path().join("I"))?;
        let hash = changed.repo.head_hash()?;
        let losses = |path: &str| {
            changed
                .repo
                .commit_files()
                .checkout_losses(&hash, path.into(), 50)
        };
        assert_eq!(losses("caf\u{e9}")?, []);
        assert_eq!(losses("i")?, []);
        changed.git(&["update-index", "--assume-unchanged", "i"])?;
        assert_eq!(
            losses("i").map_err(|error| error.to_string()),
            overwritten(&["I"])
        );
        Ok(())
    }

    #[test]
    fn checks_out_nothing_a_rename_is_of() -> Result<()> {
        let changed = Changed::new()?;
        changed.git(&["mv", "dir/a", "renamed"])?;
        changed.refuses("dir/a", "local modifications");
        changed.refuses("dir", "local modifications");
        changed.check_out("dir/b")
    }

    #[test]
    fn deletes_nothing_in_place_of_a_file() -> Result<()> {
        let changed = Changed::new()?;
        let path = |name: &str| changed.dir.path().join(name);
        std::fs::create_dir(path("gone"))?;
        changed.write("gone/inside", "untracked")?;
        changed.refuses("gone", "would delete");
        changed.git(&["add", "."])?;
        changed.refuses("gone", "local modifications");
        changed.git(&["commit", "-q", "-m", "directory"])?;
        changed.write("gone/ignored", "untracked")?;
        changed.refuses("gone", "would delete");
        std::fs::remove_file(path("gone/ignored"))?;
        changed.check_out("gone")?;
        assert_eq!(changed.read("gone")?, "old", "a directory git has all of");

        changed.git(&["rm", "-qrf", "dir", "gone"])?;
        changed.git(&["commit", "-q", "-m", "no directory"])?;
        changed.write("dir", "a file")?;
        changed.refuses("dir/a", "would delete");
        changed.git(&["add", "dir"])?;
        changed.git(&["commit", "-q", "-m", "a file"])?;
        changed.write("dir", "changed")?;
        changed.refuses("dir/a", "would delete");
        std::fs::remove_file(path("dir"))?;
        std::os::unix::fs::symlink(std::env::temp_dir(), path("dir"))?;
        changed.refuses("dir/a", "would delete");
        Ok(())
    }

    #[test]
    fn checks_out_a_submodules_commit_leaving_its_changes() -> Result<()> {
        let changed = Changed::new()?;
        let library = Changed::new()?;
        let source = library.dir.path().display().to_string();
        changed.git(&["submodule", "--quiet", "add", &source, "lib"])?;
        changed.git(&["commit", "-q", "-m", "submodule"])?;
        let with_old = changed.repo.head_hash()?;
        git(
            &changed.dir.path().join("lib"),
            &["checkout", "-q", "HEAD~1"],
        )?;
        changed.git(&["commit", "-q", "-am", "older submodule"])?;
        changed.git(&["config", "submodule.recurse", "true"])?;
        changed.write("lib/i", "changed")?;
        let losses = changed
            .repo
            .commit_files()
            .checkout_losses(&with_old, "lib".into(), 50)?;
        assert_eq!(losses, []);
        changed
            .repo
            .commit_files()
            .checkout(&with_old, "lib".into())?;
        assert_eq!(changed.read("lib/i")?, "changed");
        assert_eq!(changed.git(&["status", "--porcelain"])?, "MM lib\n");
        Ok(())
    }
}
