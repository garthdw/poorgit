use std::collections::HashSet;
use std::io::{Read as _, Seek as _, SeekFrom, Write as _};
use std::path::PathBuf;

use anyhow::{Context as _, Result, bail};
use gix::bstr::{BStr, BString, ByteSlice};
use gix::index::entry::Mode;

use crate::paths::{exists, is_directory, nul_separated};
use crate::{File, RepoWorkingTree};

/// Where to say that git is to ignore a file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IgnoreIn {
    /// The `.gitignore` at the root, which is committed.
    Gitignore,
    /// The repository's own `info/exclude`.
    Exclude,
}

/// Why git can't be told to ignore the file or directory at `path`.
pub fn ignore_refusal(path: &BStr) -> Option<&'static str> {
    match path.as_bytes() {
        b"." => Some("Cannot ignore the whole repository"),
        b".gitignore" => Some("Cannot ignore .gitignore"),
        _ => None,
    }
}

impl RepoWorkingTree<'_> {
    /// Has git ignore the file or directory at `path`, which `untrack` first takes out of the index.
    pub fn ignore(&self, path: &BStr, untrack: bool, ignore_in: IgnoreIn) -> Result<()> {
        let list = match ignore_in {
            IgnoreIn::Gitignore => self.repo.workdir.join(".gitignore"),
            IgnoreIn::Exclude => self.repo.gix.common_dir().join("info/exclude"),
        };
        let pattern = ignore_pattern(path)?;
        if untrack {
            // Refused where the index has a version of a file that is nowhere else.
            let rm = ["rm", "-r", "--quiet", "--cached", "--ignore-unmatch", "--"];
            self.repo.git_on_paths(self.repo.writing(rm), &[path])?;
        }
        append_line(&list, &pattern).with_context(|| format!("couldn't write {}", list.display()))
    }

    /// The changes there are now to the files `shown`, which other processes may have changed
    /// since they were listed.
    pub fn changes_to(&self, shown: &[File], rename_threshold: u32) -> Result<Vec<File>> {
        let paths: HashSet<&BStr> = shown.iter().map(path).collect();
        let previous: HashSet<&BStr> = shown
            .iter()
            .filter_map(|file| Some(file.previous_path.as_ref()?.as_bstr()))
            .collect();
        // What is at the path of a file staged as deleted wasn't shown, unless it has an entry too.
        let on_disk: HashSet<&BStr> = shown
            .iter()
            .filter(|file| file.short_status[0] != b'D')
            .map(path)
            .collect();
        let mut files = self.status(rename_threshold)?;
        files.retain(|file| {
            let path = path(file);
            if file.is_untracked() {
                on_disk.contains(path)
            } else {
                // Unstaging a rename leaves its previous path deleted.
                paths.contains(path) || &file.short_status == b" D" && previous.contains(path)
            }
        });
        Ok(files)
    }

    /// Fails if a conflict in `files` is still to be resolved.
    pub(crate) fn check_resolved(&self, files: &[File]) -> Result<()> {
        for file in files.iter().filter(|file| file.has_merge_conflicts()) {
            let path = path(file);
            let is_resolved = file.has_inline_merge_conflicts()
                && (self.repo.conflicts().has_markers(file)? == Some(false)
                    || self.repo.file_at(path)?.is_none());
            if !is_resolved {
                bail!("Can't stage or unstage '{path}' until its merge conflicts are resolved");
            }
        }
        Ok(())
    }

    /// Whether the index has a commit of another repository at `path`.
    pub fn is_submodule(&self, path: &BStr) -> Result<bool> {
        let index = self.repo.gix.index_or_empty()?;
        let entry = index.entry_by_path(path);
        Ok(entry.is_some_and(|entry| entry.mode == Mode::COMMIT))
    }

    /// Those of `files` with something to stage, which is none of them where they are to be
    /// unstaged. Fails where they can be neither staged nor unstaged.
    pub fn stageable(&self, files: &[File]) -> Result<Vec<File>> {
        self.check_resolved(files)?;
        let mut submodules = Vec::new();
        let mut nested = None;
        let mut stageable = Vec::new();
        for file in files {
            let path = path(file);
            let full = self.repo.workdir.join(gix::path::from_bstr(path)?);
            if !file.has_unstaged_changes() {
                continue;
            } else if file.is_untracked() && is_directory(&full) && exists(&full.join(".git")) {
                nested = Some(path);
            } else if self.is_submodule(path)? {
                submodules.push(path);
            } else {
                stageable.push(file.clone());
            }
        }
        // Of a submodule, only the commit it has checked out can be staged.
        let args = [
            "diff",
            "--name-only",
            "-z",
            "--ignore-submodules=dirty",
            "--",
        ];
        let new_commits = self
            .repo
            .git_on_paths(self.repo.reading(args), &submodules)?;
        let new_commits: Vec<&BStr> = nul_separated(&new_commits).map(BStr::new).collect();
        stageable.extend(
            files
                .iter()
                .filter(|file| new_commits.contains(&path(file)))
                .cloned(),
        );
        if stageable.is_empty() && !files.iter().any(File::has_staged_changes) {
            if let Some(path) = nested {
                bail!("Can't stage '{path}' because it is a git repository of its own");
            }
            if !submodules.is_empty() {
                bail!(
                    "Nothing to stage: only a new commit of a submodule can be staged, not the \
                     uncommitted changes inside it. Commit those first."
                );
            }
        }
        Ok(stageable)
    }

    /// Stages `files`, each by its own path: a directory's would take in files made since they
    /// were listed.
    pub fn stage_files(&self, files: &[File]) -> Result<()> {
        let (untracked, changed): (Vec<&File>, Vec<&File>) =
            files.iter().partition(|file| file.is_untracked());
        let changed: Vec<&BStr> = changed.into_iter().map(path).collect();
        self.stage_indexed(&changed)?;
        let mut new = Vec::new();
        for path in untracked.into_iter().map(path) {
            // git adds none of them if one is gone.
            if self.repo.file_at(path)?.is_some() {
                new.push(path);
            }
        }
        self.repo
            .git_on_paths(self.repo.writing(["add", "--"]), &new)?;
        Ok(())
    }

    pub fn unstage_files(&self, files: &[File]) -> Result<()> {
        self.unstage(&files.iter().flat_map(File::paths).collect::<Vec<_>>())
    }

    /// Stages every change, untracked files included, unless there are conflicts to resolve.
    pub fn stage_all(&self) -> Result<()> {
        self.check_resolved(&self.status(50)?)?;
        let mut args = vec!["add".to_owned(), "-A".to_owned()];
        let recomposed = self.repo.recomposed_names()?;
        if !recomposed.is_empty() {
            args.extend(["--".to_owned(), ".".to_owned()]);
            for name in recomposed {
                args.push(format!(":(exclude,literal){}", name.to_str()?));
            }
        }
        self.repo.run_git(&args)
    }

    /// The files of the index whose changes in the working tree aren't staged, leaving out those
    /// with conflicts and submodules.
    pub fn unstaged_files(&self) -> Result<Vec<BString>> {
        let changed = self
            .repo
            .reading([
                "diff",
                "--name-only",
                "-z",
                "--no-renames",
                "--ignore-submodules",
                // Lists a file with conflicts once, as unmerged, for the filter to leave out.
                "-0",
                "--diff-filter=u",
            ])
            .stdout()?;
        Ok(nul_separated(&changed).map(BString::from).collect())
    }

    /// Stages those of `paths` that are still among the `unstaged_files`.
    pub fn stage_unstaged(&self, paths: &[BString]) -> Result<()> {
        let mut unstaged = self.unstaged_files()?;
        unstaged.retain(|path| paths.contains(path));
        self.stage_indexed(&unstaged)
    }

    /// Applies `patch` to the index, or with `reverse` takes it out of the index.
    pub fn apply_to_index(&self, patch: &str, reverse: bool) -> Result<()> {
        let mut args = vec!["apply", "--cached"];
        if reverse {
            args.push("--reverse");
        }
        args.push("-");
        self.repo.writing(&args).stdout_given(patch)?;
        Ok(())
    }

    pub fn stage_file(&self, path: &BStr) -> Result<()> {
        if self
            .repo
            .gix
            .index_or_empty()?
            .entry_by_path(path)
            .is_some()
        {
            return self.stage_indexed(&[path]);
        }
        self.repo
            .git_on_paths(self.repo.writing(["add", "--"]), &[path])?;
        Ok(())
    }

    /// Stages the changes of the index's files at `paths`.
    fn stage_indexed(&self, paths: &[impl AsRef<BStr>]) -> Result<()> {
        let (mut gone, mut others) = (Vec::new(), Vec::new());
        for path in paths.iter().map(AsRef::as_ref) {
            let full = self.repo.workdir.join(gix::path::from_bstr(path)?);
            if self.repo.file_above(&full).is_some() {
                gone.push(path);
            } else {
                others.push(path);
            }
        }
        // `git add` refuses a path under a link, which can have taken its directory's place.
        self.remove_from_index(&gone)?;
        // `--update` keeps git from adding what is in a directory that took a file's place.
        self.repo
            .git_on_paths(self.repo.writing(["add", "--update", "--"]), &others)?;
        Ok(())
    }

    /// Takes `paths` in the index, a renamed file's both paths, back to what `HEAD` has there. One
    /// that it doesn't have, as none are before the first commit, is untracked again.
    pub fn unstage(&self, paths: &[impl AsRef<BStr>]) -> Result<()> {
        let in_head = self.repo.modes_in_head(paths)?;
        let (committed, new): (Vec<&BStr>, Vec<&BStr>) = paths
            .iter()
            .map(AsRef::as_ref)
            .partition(|path| in_head.contains_key(*path));
        let unstaged: HashSet<&BStr> = paths.iter().map(AsRef::as_ref).collect();
        for path in &committed {
            if let Some(other) = self
                .repo
                .discard()
                .unstaged_with(path, |path| unstaged.contains(path.as_bstr()))?
            {
                bail!("Unstaging '{path}' would unstage '{other}' too");
            }
        }
        self.remove_from_index(&new)?;
        self.repo
            .git_on_paths(self.repo.writing(["reset", "--"]), &committed)?;
        Ok(())
    }

    /// Takes the files at `paths` out of the index, leaving any in a directory that `HEAD` has at
    /// one of them, which `git reset` would put back. Unlike `git rm`, this works outside a sparse
    /// checkout, and while `.gitmodules` has changes.
    pub(crate) fn remove_from_index(&self, paths: &[impl AsRef<BStr>]) -> Result<()> {
        self.repo.git_on_paths(
            self.repo.writing(["update-index", "--force-remove", "--"]),
            paths,
        )?;
        Ok(())
    }
}

fn path(file: &File) -> &BStr {
    file.path.as_bstr()
}

/// The line of a `.gitignore` that matches `path` alone.
fn ignore_pattern(path: &BStr) -> Result<Vec<u8>> {
    if let Some(refused) = ignore_refusal(path) {
        bail!(refused);
    }
    if path.contains(&b'\n') || path.ends_with(b"\r") {
        bail!("A .gitignore can't have a name with a line break, such as {path:?}");
    }
    let trailing_spaces = path.len() - path.trim_end_with(|character| character == ' ').len();
    let mut pattern = vec![b'/'];
    for (index, &byte) in path.iter().enumerate() {
        let is_trailing_space = index >= path.len() - trailing_spaces;
        if matches!(byte, b'\\' | b'*' | b'?' | b'[') || is_trailing_space {
            pattern.push(b'\\');
        }
        pattern.push(byte);
    }
    Ok(pattern)
}

/// Adds `line` to the end of the file at `path`, made if it isn't there.
fn append_line(path: &PathBuf, line: &[u8]) -> Result<()> {
    if let Some(directory) = path.parent() {
        std::fs::create_dir_all(directory)?;
    }
    let mut file = std::fs::OpenOptions::new()
        .read(true)
        .append(true)
        .create(true)
        .open(path)?;
    let mut last = *b"\n";
    if file.metadata()?.len() > 0 {
        file.seek(SeekFrom::End(-1))?;
        file.read_exact(&mut last)?;
    }
    let before: &[u8] = if last == *b"\n" { b"" } else { b"\n" };
    file.write_all(&[before, line, b"\n"].concat())?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Repo;
    use crate::paths::is_within;
    use crate::test_support::{check_each, git, open_repo, seed_repo};
    use pretty_assertions::assert_eq;
    use std::path::Path;

    const SETUP: &str = "git init -q -b main; mkdir dir; for f in x dir/y moved; do echo $f > $f; done; \
                         git add .; git commit -qm one";

    /// Runs `script` in the directory at `path`.
    fn sh(path: &Path, script: &str) -> Result<String> {
        let output = std::process::Command::new("sh")
            .args(["-ec", script])
            .current_dir(path)
            .envs(crate::test_support::ISOLATED)
            .output()?;
        anyhow::ensure!(output.status.success(), "{script} failed");
        Ok(String::from_utf8(output.stdout)?)
    }

    /// A repository with `x`, `dir/y` and `moved` committed, after `script`.
    fn repo_after(script: &str) -> Result<(tempfile::TempDir, Repo)> {
        let dir = seed_repo("staging:setup", |path| {
            sh(path, SETUP)?;
            Ok(())
        })?;
        sh(dir.path(), script)?;
        let repo = open_repo(dir.path())?;
        Ok((dir, repo))
    }

    fn status(repo: &Repo) -> Result<String> {
        git(
            repo.workdir(),
            &["status", "--short", "--untracked-files=all"],
        )
    }

    #[test]
    fn ignores_only_the_file_or_directory_at_a_path() -> Result<()> {
        for (path, others) in [
            ("new", &["dir/new"][..]),
            ("new dir", &["dir/new dir/a"]),
            ("*.[ab]?", &["x.ab"]),
            (r"back\slash", &["backslash"]),
            ("#hash", &[]),
            ("!not", &[]),
            ("spaces  ", &["spaces"]),
            ("é", &["e"]),
        ] {
            for ignore_in in [IgnoreIn::Gitignore, IgnoreIn::Exclude] {
                let (dir, repo) =
                    repo_after("printf old > .gitignore; git add .; git commit -qm 2")?;
                let write = |path: &str| -> Result<()> {
                    let full = dir.path().join(path);
                    std::fs::create_dir_all(full.parent().unwrap_or(dir.path()))?;
                    Ok(std::fs::write(full, "")?)
                };
                if path == "new dir" {
                    write("new dir/a")?;
                } else {
                    write(path)?;
                }
                for other in others {
                    write(other)?;
                }
                repo.working_tree().ignore(path.into(), false, ignore_in)?;
                let untracked = git(dir.path(), &["ls-files", "-z", "-o", "--exclude-standard"])?;
                let untracked: Vec<&str> = untracked.split_terminator('\0').collect();
                assert_eq!(untracked, others, "{path:?} {ignore_in:?}");
                let changed = git(dir.path(), &["diff", "--name-only"])?;
                let is_shared = ignore_in == IgnoreIn::Gitignore;
                assert_eq!(changed, if is_shared { ".gitignore\n" } else { "" });
                if is_shared {
                    let list = std::fs::read_to_string(dir.path().join(".gitignore"))?;
                    assert!(list.starts_with("old\n/"), "{list:?}");
                }
            }
        }
        Ok(())
    }

    #[test]
    fn takes_a_tracked_file_it_ignores_out_of_the_index() -> Result<()> {
        for (script, path, left) in [
            ("echo 2 > x", "x", "D  x\n?? .gitignore\n"),
            ("echo 2 > x; git add x", "x", "D  x\n?? .gitignore\n"),
            ("echo > n; git add n", "n", "?? .gitignore\n"),
            ("echo 2 > dir/y", "dir", "D  dir/y\n?? .gitignore\n"),
            ("echo > n", "n", "?? .gitignore\n"),
        ] {
            let (dir, repo) = repo_after(script)?;
            repo.working_tree()
                .ignore(path.into(), true, IgnoreIn::Gitignore)?;
            assert_eq!(status(&repo)?, left, "{script}");
            assert!(dir.path().join(path).exists(), "{script}");
        }
        Ok(())
    }

    #[test]
    fn refuses_to_ignore_what_it_cannot_without_changing_anything() -> Result<()> {
        for path in ["x", ".", ".gitignore", "line\nbreak"] {
            let (dir, repo) = repo_after("echo staged > x; git add x; echo changed > x")?;
            let before = status(&repo)?;
            assert!(
                repo.working_tree()
                    .ignore(path.into(), true, IgnoreIn::Gitignore)
                    .is_err(),
                "{path:?}"
            );
            assert_eq!(status(&repo)?, before, "{path:?}");
            assert!(!dir.path().join(".gitignore").exists(), "{path:?}");
        }
        Ok(())
    }

    /// The changed files at `paths` or in them, as the files panel lists them.
    fn listed(repo: &Repo, paths: &[&str]) -> Result<Vec<File>> {
        let mut files = repo.working_tree().status(50)?;
        files.retain(|file| {
            paths
                .iter()
                .any(|path| is_within(file.path.as_bstr(), (*path).into()))
        });
        Ok(files)
    }

    /// Stages or unstages the files `shown`, as the files panel does.
    fn toggle_shown(repo: &Repo, shown: &[File]) -> Result<bool> {
        let files = repo.working_tree().changes_to(shown, 50)?;
        let stageable = repo.working_tree().stageable(&files)?;
        if stageable.is_empty() {
            repo.working_tree().unstage_files(&files)?;
        } else {
            repo.working_tree().stage_files(&stageable)?;
        }
        Ok(!stageable.is_empty())
    }

    fn toggle(repo: &Repo, paths: &[&str]) -> Result<bool> {
        toggle_shown(repo, &listed(repo, paths)?)
    }

    #[test]
    fn stages_and_unstages_what_a_diff_cant_stage() -> Result<()> {
        let script = "printf 'a\\0b' > binary; : > 'empty *'; chmod +x x; mkdir -p dir/sub; \
                      echo 1 > dir/sub/new; rm dir/y; echo 1 > ':(top)'";
        let (_dir, repo) = repo_after(script)?;
        let before = status(&repo)?;
        assert!(toggle(&repo, &["."])?);
        assert_eq!(
            status(&repo)?,
            "A  :(top)\nA  binary\nA  dir/sub/new\nD  dir/y\nA  \"empty *\"\nM  x\n"
        );
        assert!(!toggle(&repo, &["."])?);
        assert_eq!(status(&repo)?, before);
        Ok(())
    }

    #[test]
    fn stages_before_unstaging_a_directory() -> Result<()> {
        let (_dir, repo) = repo_after("echo 2 > dir/y; git add .; echo 1 > dir/new; echo 2 > x")?;
        assert!(toggle(&repo, &["dir"])?);
        assert_eq!(status(&repo)?, "A  dir/new\nM  dir/y\n M x\n");
        assert!(!toggle(&repo, &["dir"])?);
        assert_eq!(status(&repo)?, " M dir/y\n M x\n?? dir/new\n");
        Ok(())
    }

    /// `x` beside a file committed with the accent of its `é` as a character of its own, both
    /// changed.
    const DECOMPOSED: &str = "\
        N=$(printf 'e\\314\\201'); raw() { git -c core.precomposeunicode=false \"$@\"; }; \
        git config core.precomposeunicode true; echo 1 > $N; raw add .; git commit -qm n; \
        echo 2 > $N; echo 2 > x";

    #[test]
    fn stages_and_unstages_a_name_with_decomposed_accents() -> Result<()> {
        if !poorgit_platform::git::CAN_COMPOSE_ACCENTS {
            return Ok(());
        }
        let (dir, repo) = repo_after(DECOMPOSED)?;
        let statuses = || -> Result<Vec<(String, [u8; 2])>> {
            let files = repo.working_tree().status(50)?.into_iter();
            Ok(files
                .map(|file| (file.path.to_string(), file.short_status))
                .collect())
        };
        let changed = |status: &[u8; 2]| [("e\u{301}".to_owned(), *status), ("x".into(), *b" M")];
        assert_eq!(statuses()?, changed(b" M"));
        let shown = listed(&repo, &["e\u{301}"])?;
        assert!(toggle_shown(&repo, &shown)?);
        assert_eq!(statuses()?, changed(b"M "));
        assert!(!toggle_shown(&repo, &shown)?);
        assert_eq!(statuses()?, changed(b" M"));

        std::fs::write(dir.path().join("new"), "1\n")?;
        repo.working_tree().stage_all()?;
        let index = git(dir.path(), &["ls-files", "-z"])?;
        let index: Vec<&str> = index.split_terminator('\0').collect();
        assert_eq!(index, ["dir/y", "e\u{301}", "moved", "new", "x"]);
        assert!(
            !repo
                .working_tree()
                .status(50)?
                .iter()
                .any(File::has_unstaged_changes)
        );
        Ok(())
    }

    #[test]
    fn stages_beside_deletions_already_staged() -> Result<()> {
        let script = "git rm -q moved; mkdir moved; echo 1 > moved/new; echo 2 > x";
        let (_dir, repo) = repo_after(script)?;
        let mut shown = repo.working_tree().status(50)?;
        shown.retain(|file| !file.is_untracked());
        assert!(toggle_shown(&repo, &shown)?);
        assert_eq!(status(&repo)?, "D  moved\nM  x\n?? moved/new\n");
        Ok(())
    }

    #[test]
    fn stages_only_the_files_shown() -> Result<()> {
        let script = "echo 1 > new; echo 1 > dir/new; git rm -q moved";
        let (dir, repo) = repo_after(script)?;
        let shown = repo.working_tree().status(50)?;
        sh(
            dir.path(),
            "echo 1 > .env; echo 1 > dir/.env; echo 2 > moved",
        )?;
        assert!(toggle_shown(&repo, &shown)?);
        assert_eq!(
            status(&repo)?,
            "A  dir/new\nD  moved\nA  new\n?? .env\n?? dir/.env\n?? moved\n"
        );
        Ok(())
    }

    #[test]
    fn stages_no_file_that_has_come_to_conflict() -> Result<()> {
        let script = "git checkout -qb topic; echo theirs > x; git commit -qam topic; \
                      git checkout -q main; echo ours > x; git commit -qam ours; echo 2 > x";
        let (dir, repo) = repo_after(script)?;
        let shown = repo.working_tree().status(50)?;
        sh(dir.path(), "git checkout -q x; git merge -q topic || true")?;
        assert!(toggle_shown(&repo, &shown).is_err());
        assert_eq!(status(&repo)?, "UU x\n");
        Ok(())
    }

    #[test]
    fn stages_what_is_left_of_the_files_shown() -> Result<()> {
        let (dir, repo) = repo_after("echo 1 > temporary; echo 1 > new")?;
        let shown = repo.working_tree().status(50)?;
        sh(dir.path(), "rm temporary")?;
        assert!(toggle_shown(&repo, &shown)?);
        assert_eq!(status(&repo)?, "A  new\n");
        Ok(())
    }

    #[test]
    fn unstages_again_before_the_files_are_listed_again() -> Result<()> {
        let (_dir, repo) = repo_after("echo 1 > new; rm dir/y; echo 2 > x; mv moved other")?;
        let (shown, before) = (repo.working_tree().status(50)?, status(&repo)?);
        assert!(toggle_shown(&repo, &shown)?);
        assert!(!toggle_shown(&repo, &shown)?);
        assert_eq!(status(&repo)?, before);

        let (_dir, repo) = repo_after("git mv moved other")?;
        let shown = repo.working_tree().status(50)?;
        assert!(!toggle_shown(&repo, &shown)?);
        assert!(toggle_shown(&repo, &shown)?);
        assert_eq!(status(&repo)?, "R  moved -> other\n");
        Ok(())
    }

    #[test]
    fn stages_a_deleted_directory() -> Result<()> {
        for script in [
            "rm -r dir",
            "rm -r dir; echo 1 > dir",
            "rm -r dir; mkdir other; echo 1 > other/y; ln -s other dir",
        ] {
            let (_dir, repo) = repo_after(script)?;
            assert!(toggle(&repo, &["dir/y"])?);
            assert!(status(&repo)?.starts_with("D  dir/y\n"), "{script}");
        }
        Ok(())
    }

    #[test]
    fn stages_changes_in_an_ignored_directory() -> Result<()> {
        let (_dir, repo) = repo_after("echo dir > .git/info/exclude; echo 2 > dir/y")?;
        assert!(toggle(&repo, &["dir"])?);
        assert_eq!(status(&repo)?, "M  dir/y\n");
        Ok(())
    }

    #[test]
    fn stages_no_untracked_files_that_arent_listed() -> Result<()> {
        let script = "git config status.showUntrackedFiles no; echo 2 > dir/y; echo 1 > dir/new";
        let (_dir, repo) = repo_after(script)?;
        assert!(toggle(&repo, &["."])?);
        assert_eq!(status(&repo)?, "M  dir/y\n?? dir/new\n");
        Ok(())
    }

    #[test]
    fn unstages_both_paths_of_a_rename() -> Result<()> {
        let (_dir, repo) = repo_after("git mv moved dir/moved; echo 2 > x; git add .")?;
        assert_eq!(status(&repo)?, "R  moved -> dir/moved\nM  x\n");
        assert!(!toggle(&repo, &["dir"])?);
        assert_eq!(status(&repo)?, " D moved\nM  x\n?? dir/moved\n");
        Ok(())
    }

    #[test]
    fn unstages_nothing_else_with_a_file_whose_place_is_taken() -> Result<()> {
        for (script, path, other) in [
            (
                "rm moved; mkdir moved; echo 1 > moved/new",
                "moved",
                "moved/new",
            ),
            ("rm -r dir; echo 1 > dir", "dir/y", "dir"),
        ] {
            let (dir, repo) = repo_after(&format!("{script}; git add ."))?;
            sh(dir.path(), &format!("echo 2 > {other}"))?;
            let before = status(&repo)?;
            let mut shown = repo.working_tree().status(50)?;
            shown.retain(|file| file.path == path);
            let error = toggle_shown(&repo, &shown)
                .err()
                .map(|error| error.to_string());
            assert_eq!(
                error,
                Some(format!("Unstaging '{path}' would unstage '{other}' too"))
            );
            assert_eq!(status(&repo)?, before);

            repo.working_tree()
                .unstage_files(&repo.working_tree().status(50)?)?;
            assert!(status(&repo)?.contains(&format!("?? {other}")));
        }
        Ok(())
    }

    #[test]
    fn stages_both_paths_of_an_unstaged_rename() -> Result<()> {
        for format in ["files", "reftable"] {
            let script = format!(
                "rm -r .git; git init -q --ref-format={format}; git add .; git commit -qm one; \
                 mv moved other; git add -N other"
            );
            let (_dir, repo) = repo_after(&script)?;
            assert!(toggle(&repo, &["."])?);
            assert_eq!(status(&repo)?, "R  moved -> other\n", "{format}");
        }
        Ok(())
    }

    /// Ways for something else to come to be where `dir/y` was, and whether it has taken its place.
    const PLACES: [(&str, bool); 4] = [
        (
            "rm -r dir; mkdir other; echo 1 > other/y; ln -s other dir",
            true,
        ),
        ("rm dir/y; mkdir dir/y; echo 1 > dir/y/new", true),
        ("rm -r dir; echo 1 > dir", true),
        ("echo dir > .git/info/exclude", false),
    ];

    /// What is on disk, and in the index, but for `dir/y` itself.
    fn surroundings(repo: &Repo) -> Result<String> {
        fn collect_worktree(
            root: &Path,
            dir: &Path,
            out: &mut Vec<(String, Vec<u8>)>,
        ) -> Result<()> {
            for entry in std::fs::read_dir(dir)? {
                let entry = entry?;
                let path = entry.path();
                let rel = path
                    .strip_prefix(root)?
                    .to_string_lossy()
                    .replace('\\', "/");
                if rel == ".git" {
                    continue;
                }
                let file_type = entry.file_type()?;
                if file_type.is_dir() {
                    collect_worktree(root, &path, out)?;
                } else if rel == "dir/y" {
                    continue;
                } else if file_type.is_symlink() {
                    let target = std::fs::read_link(&path)?;
                    out.push((
                        format!("link:{rel}"),
                        target
                            .as_os_str()
                            .to_string_lossy()
                            .into_owned()
                            .into_bytes(),
                    ));
                } else {
                    out.push((format!("file:{rel}"), std::fs::read(&path)?));
                }
            }
            Ok(())
        }

        let mut files = Vec::new();
        collect_worktree(repo.workdir(), repo.workdir(), &mut files)?;
        files.sort();
        let mut out = String::new();
        for (label, bytes) in files {
            out.push_str(&format!("{label}:{bytes:?}\n"));
        }
        let index = repo.gix.open_index()?;
        let mut entries: Vec<String> = index
            .entries()
            .iter()
            .filter_map(|entry| {
                let path = entry.path(&index);
                if path == b"dir/y".as_bstr() {
                    return None;
                }
                Some(format!(
                    "idx:{:?}:{}:{}:{}",
                    entry.mode,
                    entry.stage_raw(),
                    entry.id,
                    path
                ))
            })
            .collect();
        entries.sort();
        for line in entries {
            out.push_str(&line);
            out.push('\n');
        }
        Ok(out)
    }

    #[test]
    fn stages_and_unstages_only_the_file_itself() -> Result<()> {
        for (place, is_taken) in PLACES {
            let (_dir, repo) = repo_after(&format!("echo 2 > dir/y; {place}"))?;
            let (before, shown) = (surroundings(&repo)?, listed(&repo, &["dir/y"])?);
            let shown: Vec<File> = shown
                .into_iter()
                .filter(|file| file.path == "dir/y")
                .collect();
            repo.working_tree().stage_files(&shown)?;
            assert_eq!(surroundings(&repo)?, before, "{place}");
            let index = repo.gix.open_index()?;
            let is_staged = index
                .entries()
                .iter()
                .any(|entry| entry.path(&index) == b"dir/y".as_bstr());
            assert_eq!(!is_staged, is_taken, "{place}");
            repo.working_tree().unstage_files(&shown)?;
            assert_eq!(surroundings(&repo)?, before, "{place}");
            let index = repo.gix.open_index()?;
            let head_tree = repo.gix.head_commit()?.tree()?;
            let head_entry = head_tree.lookup_entry_by_path("dir/y")?;
            let index_entry = index.entry_by_path(b"dir/y".as_bstr());
            let matches_head = match (head_entry, index_entry) {
                (Some(head), Some(idx)) => head.oid() == idx.id && idx.stage_raw() == 0,
                (None, None) => true,
                _ => false,
            };
            assert!(matches_head, "{place}");
        }
        Ok(())
    }

    #[test]
    fn resolves_only_the_file_itself() -> Result<()> {
        use crate::Resolution::{Delete, Keep, Ours, Theirs};

        let conflict = |theirs: &str| {
            format!(
                "git checkout -qb topic; {theirs}; git commit -qam topic; git checkout -q main; \
                 printf 'ours\\0' > dir/y; git commit -qam ours; git merge -q topic || true"
            )
        };
        let cases = ["git rm -q dir/y", "printf 'theirs\\0' > dir/y"]
            .into_iter()
            .flat_map(|theirs| PLACES.iter().map(move |place| (theirs, place)));
        check_each(cases, |(theirs, (place, is_taken))| {
            let key = format!("staging:conflict:{theirs}:{place}");
            for resolution in [Delete, Keep, Ours, Theirs] {
                if resolution == Theirs && theirs.starts_with("git rm") {
                    continue;
                }
                let name = format!("{theirs}; {place}; {resolution:?}");
                let dir = seed_repo(&key, |path| {
                    sh(path, SETUP)?;
                    sh(path, &format!("{}; {place}", conflict(theirs)))?;
                    Ok(())
                })?;
                let repo = open_repo(dir.path())?;
                let before = surroundings(&repo)?;
                let resolved = repo.conflicts().resolve_whole("dir/y".into(), resolution);
                let resolves = resolution == Delete || !is_taken;
                assert_eq!(resolved.is_ok(), resolves, "{name}: {resolved:?}");
                assert_eq!(surroundings(&repo)?, before, "{name}");
                let index = repo.gix.open_index()?;
                let has_unmerged = index.entries().iter().any(|entry| {
                    entry.path(&index) == b"dir/y".as_bstr() && entry.stage_raw() != 0
                });
                assert_eq!(!has_unmerged, resolves, "{name}");
            }
            Ok(())
        })
    }

    #[test]
    fn resolves_a_submodule_as_the_commit_checked_out() -> Result<()> {
        let commit = "git -C lib commit -q --allow-empty -m";
        let script = format!(
            "git init -q lib; {commit} 1; git add lib; git commit -qm lib; git checkout -qb topic; \
             {commit} theirs; git commit -qam topic; git checkout -q main; \
             git -C lib checkout -q HEAD~; {commit} ours; git commit -qam ours; \
             git merge -q topic || true; {commit} both"
        );
        for resolution in [crate::Resolution::Keep, crate::Resolution::Delete] {
            let dir = seed_repo("staging:submodule_conflict", |path| {
                sh(path, SETUP)?;
                sh(path, &script)?;
                Ok(())
            })?;
            let repo = open_repo(dir.path())?;
            assert!(status(&repo)?.contains("UU lib"));
            assert!(toggle(&repo, &["lib"]).is_err());
            repo.conflicts().resolve_whole("lib".into(), resolution)?;
            let checked_out = git(&dir.path().join("lib"), &["rev-parse", "HEAD"])?;
            let staged = git(repo.workdir(), &["ls-files", "-s", "lib"])?;
            if resolution == crate::Resolution::Keep {
                assert_eq!(staged, format!("160000 {} 0\tlib\n", checked_out.trim()));
            } else {
                assert_eq!(staged, "");
            }
        }
        Ok(())
    }

    #[test]
    fn stages_before_the_first_commit() -> Result<()> {
        let (_dir, repo) = repo_after("rm -r .git; git init -q")?;
        assert!(toggle(&repo, &["."])?);
        assert!(!toggle(&repo, &["."])?);
        assert_eq!(status(&repo)?, "?? dir/y\n?? moved\n?? x\n");
        Ok(())
    }

    #[test]
    fn keeps_a_merge_under_way_when_unstaging_everything() -> Result<()> {
        let script = "git checkout -qb topic; echo 1 > new; git add .; git commit -qm topic; \
                      git checkout -q main; git merge -q --no-ff --no-commit topic";
        let (dir, repo) = repo_after(script)?;
        assert!(!toggle(&repo, &["."])?);
        assert_eq!(status(&repo)?, "?? new\n");
        assert!(dir.path().join(".git/MERGE_HEAD").exists());
        Ok(())
    }

    #[test]
    fn stages_only_new_commits_of_a_submodule() -> Result<()> {
        let commit = "git -C lib commit -q --allow-empty -m";
        let script = format!(
            "git init -q lib; {commit} 1; git add lib; git commit -qm lib; echo 1 > lib/new"
        );
        let (dir, repo) = repo_after(&script)?;
        let error = toggle(&repo, &["."]).err().map(|error| error.to_string());
        assert!(error.is_some_and(|error| error.starts_with("Nothing to stage")));

        sh(dir.path(), "echo 2 > x")?;
        assert!(toggle(&repo, &["."])?);
        assert!(
            !toggle(&repo, &["."])?,
            "rather than staging the rest of lib"
        );
        assert_eq!(status(&repo)?, " ? lib\n M x\n");

        sh(dir.path(), &format!("{commit} 2; git checkout -q x"))?;
        assert!(toggle(&repo, &["lib"])?);
        assert!(!toggle(&repo, &["lib"])?);
        Ok(())
    }

    #[test]
    fn leaves_out_nested_repositories() -> Result<()> {
        for nested in [
            "git init -q dir/nested; echo 1 > dir/nested/a",
            "git worktree add -q dir/nested",
        ] {
            let (_dir, repo) = repo_after(&format!("{nested}; echo 2 > x"))?;
            assert!(toggle(&repo, &["."])?);
            assert_eq!(status(&repo)?, "M  x\n?? dir/nested/\n");
            assert!(!toggle(&repo, &["."])?);
            assert_eq!(status(&repo)?, " M x\n?? dir/nested/\n");
            let error = toggle(&repo, &["dir"]).err().map(|error| error.to_string());
            assert_eq!(
                error.as_deref(),
                Some("Can't stage 'dir/nested' because it is a git repository of its own")
            );
        }
        Ok(())
    }

    #[test]
    fn stages_everything_only_once_conflicts_are_resolved() -> Result<()> {
        let script = "git checkout -qb topic; echo theirs > x; git commit -qam topic; \
                      git checkout -q main; echo ours > x; git commit -qam ours; \
                      git merge -q topic || true";
        let (dir, repo) = repo_after(script)?;
        assert!(repo.working_tree().stage_all().is_err());
        assert_eq!(status(&repo)?, "UU x\n");
        std::fs::write(dir.path().join("x"), "both\n")?;
        repo.working_tree().stage_all()?;
        assert_eq!(status(&repo)?, "M  x\n");
        Ok(())
    }

    #[test]
    fn stages_a_conflict_only_once_it_is_resolved() -> Result<()> {
        let script = "git checkout -qb topic; echo theirs > x; git rm -q moved; git commit -qam topic; \
                      git checkout -q main; echo ours > x; echo ours > moved; git commit -qam ours; \
                      git merge -q topic || true";
        let (dir, repo) = repo_after(script)?;
        let refused = |path: &str| -> Result<()> {
            let error = toggle(&repo, &[path]).err().map(|error| error.to_string());
            assert_eq!(
                error,
                Some(format!(
                    "Can't stage or unstage '{path}' until its merge conflicts are resolved"
                ))
            );
            Ok(())
        };
        refused("x")?;
        refused("moved")?;
        std::fs::write(dir.path().join("x"), "both\n")?;
        assert!(toggle(&repo, &["x"])?);
        assert_eq!(status(&repo)?, "UD moved\nM  x\n");
        Ok(())
    }
}
