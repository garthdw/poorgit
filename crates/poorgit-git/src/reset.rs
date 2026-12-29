//! Resetting the checked-out branch, and discarding changes to the whole working tree, as
//! lazygit's reset menus do.

use std::collections::BTreeSet;
use std::io::{Seek as _, SeekFrom, Write as _};
use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result, bail};
use gix::bstr::{BStr, BString, ByteSlice as _};
use gix::index::entry::{Flags, Mode};

use crate::command::with_temporary_index;
use crate::discard::{is_git_dir, loss};
use crate::losses::DELETED;
use crate::paths::{exists, is_directory, nul_separated};
use crate::status::parse_porcelain;
use crate::{DiscardLoss, DiscardPlan, Discards, File, Operation, Repo};

/// What a reset moves besides `HEAD`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResetMode {
    Soft,
    /// The index.
    Mixed,
    /// The index and the working tree.
    Hard,
}

/// What lazygit's reset menus do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Reset {
    /// Moves `HEAD` to `to`, if it is still at the commit `head`, if any.
    To {
        to: String,
        mode: ResetMode,
        head: Option<String>,
    },
    /// Discards every change, stashing those in submodules, as lazygit's `ResetAndClean`.
    Everything,
    /// Discards the unstaged changes to tracked files.
    Unstaged,
    /// Deletes the untracked files, leaving the ignored ones.
    Untracked,
    /// Discards the staged changes, leaving the unstaged ones.
    Staged,
}

/// What a reset does, worked out before it changes anything.
#[derive(Debug)]
pub struct ResetPlan {
    reset: Reset,
    discards: DiscardPlan,
    /// Those with changes.
    submodules: Vec<BString>,
    losses: Vec<DiscardLoss>,
}

impl ResetPlan {
    pub fn losses(&self) -> &[DiscardLoss] {
        &self.losses
    }
}

/// Resetting `HEAD`, the index and the working tree.
#[derive(Clone, Copy)]
pub struct RepoReset<'repo> {
    repo: &'repo Repo,
}

impl Repo {
    /// Resetting `HEAD`, the index and the working tree.
    pub fn reset(&self) -> RepoReset<'_> {
        RepoReset { repo: self }
    }
}

impl RepoReset<'_> {
    /// How to do `reset`. It never deletes a repository in this one, nor a linked worktree.
    pub fn plan(&self, reset: &Reset) -> Result<ResetPlan> {
        let status = self.repo.reading(STATUS).stdout()?;
        let index = self.repo.gix.index_or_empty()?;
        let (submodules, files): (Vec<File>, Vec<File>) =
            parse_porcelain(&status)?.into_iter().partition(|file| {
                index
                    .entry_by_path(file.path.as_bstr())
                    .is_some_and(|entry| entry.mode == Mode::COMMIT)
            });
        let (untracked, tracked): (Vec<File>, Vec<File>) =
            files.into_iter().partition(File::is_untracked);

        let mut discards = DiscardPlan::default();
        let mut losses = Vec::new();
        match reset {
            Reset::To { to, mode, head } => {
                self.repo.check_head_is_still(head.as_deref())?;
                losses.extend(self.operation_ended_by(*mode));
                match mode {
                    ResetMode::Soft => {}
                    ResetMode::Mixed => {
                        let mut only_staged = tracked;
                        only_staged.retain(|file| {
                            matches!(&file.short_status, [b'A' | b'M' | b'T', b'D'])
                        });
                        losses.extend(loss(DiscardLoss::Uncommitted, paths(&only_staged)));
                    }
                    ResetMode::Hard => {
                        let overwritten = self.overwritten(to)?;
                        losses.extend(loss(DiscardLoss::Uncommitted, paths(&tracked)));
                        losses.extend(loss(DiscardLoss::Overwritten, &overwritten));
                    }
                }
            }
            Reset::Everything => {
                let untracked = self.without_repositories(untracked)?;
                let mut in_the_way = self.overwritten("HEAD")?;
                in_the_way.retain(|path| !untracked.iter().any(|file| file.path == *path));
                discards = self.plan_deletion(&untracked)?;
                losses.extend(self.operation_ended_by(ResetMode::Hard));
                losses.extend(loss(DiscardLoss::Uncommitted, paths(&tracked)));
                losses.extend(loss(DiscardLoss::Overwritten, &in_the_way));
                losses.extend(loss(DiscardLoss::Untracked, paths(&untracked)));
            }
            Reset::Unstaged => {
                let mut unstaged = tracked;
                // All there is of a file that is only intended to be added is unstaged.
                unstaged.retain(|file| file.has_unstaged_changes() && file.short_status != *b" A");
                discards = self
                    .repo
                    .discard()
                    .plan(Discards::Unstaged, &unstaged, &[])?;
                losses.extend(loss(DiscardLoss::Uncommitted, paths(&unstaged)));
            }
            Reset::Untracked => {
                let untracked = self.without_repositories(untracked)?;
                discards = self.plan_deletion(&untracked)?;
                losses.extend(loss(DiscardLoss::Untracked, paths(&untracked)));
            }
            Reset::Staged => {
                if !self.repo.has_commits()? {
                    bail!("There is no commit to take the staged files back to");
                }
                if let Some(file) = tracked.iter().find(|file| file.has_merge_conflicts()) {
                    bail!(
                        "{} has merge conflicts, which need resolving first",
                        file.path
                    );
                }
                let mut staged = tracked;
                staged.retain(File::has_staged_changes);
                if staged.is_empty() {
                    bail!("There are no staged changes");
                }
                losses.extend(self.operation_ended_by(ResetMode::Mixed));
                losses.extend(loss(DiscardLoss::Uncommitted, paths(&staged)));
            }
        }
        losses.extend_from_slice(discards.losses());
        Ok(ResetPlan {
            reset: reset.clone(),
            discards,
            submodules: submodules.into_iter().map(|file| file.path).collect(),
            losses,
        })
    }

    /// Does what `plan` says.
    pub fn carry_out(&self, plan: &ResetPlan) -> Result<()> {
        // Before a reset, which can put a file where an untracked one was.
        self.repo.discard().carry_out(&plan.discards)?;
        match &plan.reset {
            Reset::To { to, mode, .. } => self.run(to, *mode, None),
            Reset::Everything => {
                self.run("HEAD", ResetMode::Hard, None)?;
                for path in self.repo.modes_in_head(&plan.submodules)?.keys() {
                    self.repo.submodules().reset(path.as_bstr())?;
                }
                Ok(())
            }
            Reset::Unstaged | Reset::Untracked => Ok(()),
            Reset::Staged => self.discard_staged(),
        }
    }

    /// What is under way that a reset ends, as git has it do for all but a rebase, which goes on
    /// from where it is reset to. git refuses a soft reset in a merge.
    pub(crate) fn operation_ended_by(&self, mode: ResetMode) -> Option<DiscardLoss> {
        let operation = self.repo.operation().current()?;
        let goes_on = matches!(operation, Operation::Rebase | Operation::ApplyPatches)
            || (operation, mode) == (Operation::Merge, ResetMode::Soft);
        (!goes_on).then_some(DiscardLoss::Operation(operation))
    }

    /// `untracked` without repositories, linked worktrees and the files of git dirs.
    fn without_repositories(&self, untracked: Vec<File>) -> Result<Vec<File>> {
        let mut files = Vec::new();
        for file in untracked {
            let full = self.repo.full_path(file.path.as_bstr())?;
            if self.repository_at(&full)?.is_none() {
                files.push(file);
            }
        }
        Ok(files)
    }

    /// Plans deleting `untracked`, and the directories that leaves empty.
    fn plan_deletion(&self, untracked: &[File]) -> Result<DiscardPlan> {
        self.repo
            .discard()
            .plan(Discards::Unstaged, untracked, &[".".into()])
    }

    /// As `git stash --staged` does, but keeping no stash entry. git changes no file unless the
    /// staged changes can be told from the unstaged ones in all of them.
    fn discard_staged(&self) -> Result<()> {
        const STAGED: [&str; 7] = [
            "diff-index",
            "--cached",
            "--no-ext-diff",
            "--no-renames",
            "--ignore-submodules",
            "--ita-invisible-in-index",
            "HEAD",
        ];
        const PATCH: [&str; 2] = ["--patch", "--binary"];
        let mut patch = tempfile::NamedTempFile::new().context("couldn't make a file")?;
        let patch_path = patch.path().display().to_string();
        let output = format!("--output={patch_path}");
        self.repo
            .reading([&STAGED[..], &PATCH, &["--diff-filter=d", &output, "--"]].concat())
            .stdout()?;
        let deleted = ["--name-only", "-z", "--diff-filter=D", "--"];
        let deleted = self
            .repo
            .reading([&STAGED[..], &deleted].concat())
            .stdout()?;
        // git refuses to put back a file that is still there, as `git rm --cached` leaves it. Its
        // deletion is only staged, so there is nothing to put back.
        let mut gone = Vec::new();
        for path in nul_separated(&deleted).map(BStr::new) {
            if !self.repo.is_file_named(path)? {
                gone.push(path);
            }
        }
        let gone = self.repo.git_on_paths(
            self.repo.reading([&STAGED[..], &PATCH, &["--"]].concat()),
            &gone,
        )?;
        patch.as_file_mut().seek(SeekFrom::End(0))?;
        patch.write_all(&gone)?;
        patch.flush()?;
        // git takes an empty patch for an error.
        if patch.as_file().metadata()?.len() > 0 {
            self.repo.run_git(&[
                "apply",
                "--reverse",
                "--whitespace=nowarn",
                "--no-ignore-whitespace",
                &patch_path,
            ])?;
        }
        self.run("HEAD", ResetMode::Mixed, None)
    }

    /// Moves `HEAD` to `to`, with `reflog_action`, if any, naming why in the reflog.
    pub(crate) fn run(&self, to: &str, mode: ResetMode, reflog_action: Option<&str>) -> Result<()> {
        let mode = match mode {
            ResetMode::Soft => "--soft",
            ResetMode::Mixed => "--mixed",
            ResetMode::Hard => "--hard",
        };
        // `submodule.recurse` would have it lose the changes in submodules.
        let reset = ["reset", "--no-recurse-submodules", mode, to, "--"];
        let action = reflog_action.map(|action| ("GIT_REFLOG_ACTION", action));
        self.repo
            .writing(reset)
            .with_env(action.as_slice())
            .stdout()?;
        Ok(())
    }

    /// The files a hard reset to `to` would overwrite that git has no copy of, besides the changes
    /// that it shows. Fails where the reset would delete a repository, or write in one, which git
    /// does without asking.
    pub(crate) fn overwritten(&self, to: &str) -> Result<Vec<BString>> {
        if to == "HEAD" && !self.repo.has_commits()? {
            return Ok(Vec::new());
        }
        let written = self
            .repo
            .losses()
            .deleted(&[&["diff"], &DELETED[..], &[to, "--"]].concat())?;
        let places = self.repo.losses().in_the_way(&written)?;
        for place in &places {
            if let Some(repository) = self.repository_at(&self.repo.full_path(place.as_bstr())?)? {
                bail!(
                    "a hard reset would overwrite the repository at {}. You need to move or \
                     delete it first.",
                    self.repo.shown_path(&repository)
                );
            }
        }
        let untracked = self.repo.git_on_paths(
            self.repo.reading(["ls-files", "-z", "--others", "--"]),
            &places,
        )?;
        let untracked: Vec<BString> = nul_separated(&untracked).map(BString::from).collect();
        let mut overwritten = self.changed_from(to, &untracked)?;
        overwritten.extend(self.hidden_edits()?);
        Ok(overwritten.into_iter().collect())
    }

    /// The assume-unchanged files that are edited, which git overwrites without showing it.
    pub(crate) fn hidden_edits(&self) -> Result<BTreeSet<BString>> {
        let index = self.repo.gix.index_or_empty()?;
        let mut hidden = Vec::new();
        for entry in index.entries() {
            let path = entry.path(&index);
            if entry.flags.contains(Flags::ASSUME_VALID) && self.repo.file_at(path)?.is_some() {
                hidden.push(path.to_owned());
            }
        }
        self.changed_from("HEAD", &hidden)
    }

    /// What a hard reset to `to` would lose for good besides the changes that git shows, as
    /// `overwritten`.
    pub(crate) fn hard_losses(&self, to: &str) -> Result<Vec<DiscardLoss>> {
        let overwritten = self.overwritten(to)?;
        Ok(Vec::from_iter(loss(DiscardLoss::Overwritten, &overwritten)))
    }

    /// Fails where a hard reset to `to` would lose what stashing the changes doesn't save.
    pub(crate) fn check_overwrites_nothing(&self, to: &str) -> Result<()> {
        if let Some(path) = self.overwritten(to)?.first() {
            bail!(
                "a hard reset would overwrite {path}, which git has no copy of. You need to move, \
                 commit or delete it first."
            );
        }
        Ok(())
    }

    /// Those of `paths` that aren't in the working tree as in `commit`, whatever the index says.
    pub(crate) fn changed_from(
        &self,
        commit: &str,
        paths: &[BString],
    ) -> Result<BTreeSet<BString>> {
        if paths.is_empty() {
            return Ok(BTreeSet::new());
        }

        let diff = [
            "-c",
            // Or files with only another time than in the index are listed.
            "diff.autoRefreshIndex=true",
            "diff",
            "-z",
            "--name-only",
            "--no-renames",
            "--no-ext-diff",
            "--ignore-submodules",
            "--",
        ];
        let (committed, differing) = with_temporary_index(|env| {
            self.repo
                .reading(["read-tree", commit])
                .with_env(env)
                .stdout()?;
            Ok((
                self.repo.git_on_paths(
                    self.repo.reading(["ls-files", "-z", "--"]).with_env(env),
                    paths,
                )?,
                self.repo
                    .git_on_paths(self.repo.reading(diff).with_env(env), paths)?,
            ))
        })?;
        let committed: BTreeSet<&[u8]> = nul_separated(&committed).collect();
        let differing: BTreeSet<&[u8]> = nul_separated(&differing).collect();
        let index = self.repo.gix.index_or_empty()?;
        let mut changed = BTreeSet::new();
        for path in paths {
            let is_there = self.repo.file_at(path.as_bstr())?.is_some();
            let left_out = !is_there
                && index
                    .entry_by_path(path.as_bstr())
                    .is_some_and(|entry| entry.flags.contains(Flags::SKIP_WORKTREE));
            let differs = if committed.contains(path.as_slice()) {
                differing.contains(path.as_slice())
            } else {
                is_there
            };
            if differs && !left_out {
                changed.insert(path.clone());
            }
        }
        Ok(changed)
    }

    /// The repository that `path` is in, or the first that is in it, other than this one.
    fn repository_at(&self, path: &Path) -> Result<Option<PathBuf>> {
        match self.repo.parents(path).find(|parent| is_repository(parent)) {
            Some(above) => Ok(Some(above.to_owned())),
            None => repository_within(path),
        }
    }
}

/// Every file that has changed, whatever the settings.
const STATUS: [&str; 6] = [
    "status",
    "--porcelain",
    "-z",
    "--no-renames",
    "--untracked-files=all",
    "--ignore-submodules=none",
];

fn paths(files: &[File]) -> impl Iterator<Item = &BString> {
    files.iter().map(|file| &file.path)
}

/// Whether `directory` has a repository checked out in it, or is a git dir.
fn is_repository(directory: &Path) -> bool {
    exists(&directory.join(".git")) || is_git_dir(directory)
}

/// The first repository found at `path` or in it.
fn repository_within(path: &Path) -> Result<Option<PathBuf>> {
    if !is_directory(path) {
        return Ok(None);
    }
    if is_repository(path) {
        return Ok(Some(path.to_owned()));
    }
    for entry in std::fs::read_dir(path)? {
        if let Some(repository) = repository_within(&entry?.path())? {
            return Ok(Some(repository));
        }
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{ISOLATED, git, isolate, open_repo};
    use pretty_assertions::assert_eq;

    /// A repository with `file` and `dir/file` in its first commit, tagged `old`, neither in its
    /// second, and `kept` in both, changed by `script`, a shell script.
    fn repo_after(script: &str) -> Result<(tempfile::TempDir, Repo)> {
        isolate();
        let dir = tempfile::tempdir()?;
        let path = dir.path();
        git(path, &["init", "-q", "-b", "main"])?;
        std::fs::create_dir(path.join("dir"))?;
        for name in ["file", "dir/file", "kept"] {
            std::fs::write(path.join(name), "old\n")?;
        }
        git(path, &["add", "."])?;
        git(path, &["commit", "-q", "-m", "old"])?;
        git(path, &["tag", "old"])?;
        git(path, &["rm", "-q", "file", "dir/file"])?;
        git(path, &["commit", "-q", "-m", "new"])?;
        let output = std::process::Command::new("sh")
            .args(["-ec", script])
            .current_dir(path)
            .envs(ISOLATED)
            .output()?;
        assert!(output.status.success(), "{script}: {output:?}");
        let repo = open_repo(path)?;
        Ok((dir, repo))
    }

    /// A `repo_after` with a change of every kind, and repositories in it.
    fn changed() -> Result<(tempfile::TempDir, Repo)> {
        repo_after(
            "seq 9 > both; seq 9 > staged; git add .; git commit -qm files
            (echo staged; seq 2 9) > both; echo staged > staged; echo staged > added; git add .
            (echo staged; seq 2 8; echo unstaged) > both; echo unstaged > kept
            mkdir new; echo > new/file; echo > intended; git add --intent-to-add intended
            echo ignored > .git/info/exclude; echo > new/ignored
            git init -q nested; git worktree add -q tree; git init -q --bare bare",
        )
    }

    /// What `reset` would lose, and the status once it is done.
    fn outcome(repo: &Repo, reset: &Reset) -> Result<(Vec<DiscardLoss>, Vec<String>)> {
        let plan = repo.reset().plan(reset)?;
        repo.reset().carry_out(&plan)?;
        let status = repo.reading(["status", "--porcelain"]).stdout()?;
        let status = status.lines().map(|line| line.to_str_lossy().into_owned());
        Ok((plan.losses, status.collect()))
    }

    fn names(names: &[&str]) -> Vec<String> {
        names.iter().map(|name| (*name).to_owned()).collect()
    }

    #[test]
    fn discards_changes_to_the_whole_working_tree() -> Result<()> {
        use DiscardLoss::{Uncommitted, Untracked};
        let all = ["added", "both", "intended", "kept", "staged"];
        let repositories = ["?? bare/", "?? nested/", "?? tree/"];
        let untouched = |changes: &[&str]| names(&[changes, &repositories].concat());
        let cases = [
            (
                Reset::Everything,
                vec![Uncommitted(names(&all)), Untracked(names(&["new/file"]))],
                untouched(&[]),
            ),
            (
                Reset::Unstaged,
                vec![Uncommitted(names(&["both", "kept"]))],
                names(&[
                    "A  added",
                    "M  both",
                    " A intended",
                    "M  staged",
                    "?? bare/",
                    "?? nested/",
                    "?? new/",
                    "?? tree/",
                ]),
            ),
            (
                Reset::Untracked,
                vec![Untracked(names(&["new/file"]))],
                untouched(&["A  added", "MM both", " A intended", " M kept", "M  staged"]),
            ),
            (
                Reset::Staged,
                vec![Uncommitted(names(&["added", "both", "staged"]))],
                names(&[
                    " M both",
                    " M kept",
                    "?? bare/",
                    "?? intended",
                    "?? nested/",
                    "?? new/",
                    "?? tree/",
                ]),
            ),
        ];
        for (reset, losses, left) in cases {
            let (dir, repo) = changed()?;
            assert_eq!(outcome(&repo, &reset)?, (losses, left), "{reset:?}");
            assert!(dir.path().join("new/ignored").exists());
            assert!(dir.path().join("bare/HEAD").exists());
        }
        Ok(())
    }

    #[test]
    fn nuking_puts_back_files_no_longer_tracked() -> Result<()> {
        let (dir, repo) = repo_after("git rm -q --cached kept; echo mine > kept")?;
        let (losses, left) = outcome(&repo, &Reset::Everything)?;
        assert_eq!(
            losses,
            [
                DiscardLoss::Uncommitted(names(&["kept"])),
                DiscardLoss::Untracked(names(&["kept"]))
            ]
        );
        assert_eq!(left, Vec::<String>::new());
        assert_eq!(std::fs::read_to_string(dir.path().join("kept"))?, "old\n");
        Ok(())
    }

    #[test]
    fn discards_no_unstaged_changes_with_conflicts() -> Result<()> {
        let script = "git checkout -qb other; echo other > both; echo other > kept
            git add .; git commit -qm other; git checkout -q main; echo main > both
            git add .; git commit -qm main; git merge other || true; echo changed > kept";
        let (_dir, repo) = repo_after(script)?;
        assert!(repo.reset().plan(&Reset::Unstaged).is_err());
        Ok(())
    }

    #[test]
    fn discards_no_staged_changes_mixed_with_unstaged_ones() -> Result<()> {
        let script = "echo staged > kept; echo staged > added; git add .; echo unstaged > kept";
        let (dir, repo) = repo_after(script)?;
        assert!(outcome(&repo, &Reset::Staged).is_err());
        let left = repo.reading(["status", "--porcelain"]).stdout()?;
        assert_eq!(left.as_bstr(), "A  added\nMM kept\n");
        assert!(dir.path().join("added").exists());
        Ok(())
    }

    #[test]
    fn discards_staged_deletions_of_files_still_on_disk() -> Result<()> {
        let script = "git rm -q --cached kept; echo mine > kept; echo new > added; git add added";
        let (dir, repo) = repo_after(script)?;
        assert_eq!(outcome(&repo, &Reset::Staged)?.1, names(&[" M kept"]));
        assert_eq!(std::fs::read_to_string(dir.path().join("kept"))?, "mine\n");
        Ok(())
    }

    #[test]
    fn resets_head_and_what_the_mode_says() -> Result<()> {
        let script = "echo mine > file; echo changed > kept";
        let overwritten = DiscardLoss::Overwritten(names(&["file"]));
        let changed = DiscardLoss::Uncommitted(names(&["kept"]));
        for (mode, losses, left) in [
            (
                ResetMode::Soft,
                vec![],
                names(&["D  dir/file", "D  file", " M kept", "?? file"]),
            ),
            (
                ResetMode::Mixed,
                vec![],
                names(&[" D dir/file", " M file", " M kept"]),
            ),
            (ResetMode::Hard, vec![changed, overwritten], vec![]),
        ] {
            let (_dir, repo) = repo_after(script)?;
            let to = "refs/tags/old".to_owned();
            let outcome = outcome(
                &repo,
                &Reset::To {
                    to,
                    mode,
                    head: None,
                },
            )?;
            assert_eq!(outcome, (losses, left), "{mode:?}");
            assert_eq!(
                repo.head_hash()?,
                git(&repo.workdir, &["rev-parse", "old"])?.trim()
            );
        }
        Ok(())
    }

    #[test]
    fn says_when_a_mixed_reset_loses_the_only_copy_of_a_file() -> Result<()> {
        let script = "echo > added; echo > gone; git add .; rm gone; echo changed > added";
        let (_dir, repo) = repo_after(script)?;
        let to = "HEAD".to_owned();
        let mode = ResetMode::Mixed;
        assert_eq!(
            outcome(
                &repo,
                &Reset::To {
                    to,
                    mode,
                    head: None
                }
            )?,
            (
                vec![DiscardLoss::Uncommitted(names(&["gone"]))],
                names(&["?? added"])
            )
        );
        Ok(())
    }

    #[test]
    fn says_what_a_reset_ends() -> Result<()> {
        let conflict = "git checkout -q -b other old; echo other > file; git commit -qam other
            git checkout -q main; echo main > file; git add .; git commit -qm main;";
        let under_way = [
            ("merge", Some(Operation::Merge)),
            ("merge --squash", Some(Operation::SquashMerge)),
            ("cherry-pick", Some(Operation::CherryPick)),
            ("revert", Some(Operation::Revert)),
            ("rebase", None),
        ];
        for (command, ended) in under_way {
            let (_dir, repo) = repo_after(&format!("{conflict} git {command} other || true"))?;
            let to = "HEAD".to_owned();
            let mode = ResetMode::Mixed;
            let before = repo.operation().current();
            let (losses, _) = outcome(
                &repo,
                &Reset::To {
                    to,
                    mode,
                    head: None,
                },
            )?;
            let expected: Vec<DiscardLoss> =
                ended.map(DiscardLoss::Operation).into_iter().collect();
            assert_eq!(losses, expected, "{command}");
            assert_eq!(
                repo.operation().current(),
                before.filter(|_| ended.is_none()),
                "{command}"
            );
        }
        Ok(())
    }

    #[test]
    fn resets_before_the_first_commit() -> Result<()> {
        let dir = tempfile::tempdir()?;
        git(dir.path(), &["init", "-q"])?;
        std::fs::write(dir.path().join("new"), "new")?;
        git(dir.path(), &["add", "."])?;
        let repo = open_repo(dir.path())?;
        let to = |mode| Reset::To {
            to: "HEAD".into(),
            mode,
            head: None,
        };
        assert_eq!(outcome(&repo, &to(ResetMode::Mixed))?.1, ["?? new"]);
        git(dir.path(), &["add", "."])?;
        assert!(outcome(&repo, &Reset::Staged).is_err());
        assert_eq!(
            outcome(&repo, &to(ResetMode::Hard))?,
            (vec![DiscardLoss::Uncommitted(names(&["new"]))], vec![])
        );
        Ok(())
    }

    #[test]
    fn stashes_changes_in_submodules() -> Result<()> {
        let (library, _) = repo_after("")?;
        let (dir, repo) = repo_after(&format!(
            "git -c protocol.file.allow=always submodule --quiet add {} lib
            git commit -qm lib; echo changed > lib/kept
            git -C lib config user.name a; git -C lib config user.email a@example.com",
            library.path().display()
        ))?;
        let hard = Reset::To {
            to: "HEAD".into(),
            mode: ResetMode::Hard,
            head: None,
        };
        git(dir.path(), &["config", "submodule.recurse", "true"])?;
        assert_eq!(outcome(&repo, &hard)?, (vec![], names(&[" M lib"])));
        assert_eq!(outcome(&repo, &Reset::Everything)?, (vec![], vec![]));
        let stash = git(&dir.path().join("lib"), &["stash", "list"])?;
        assert_eq!(stash.lines().count(), 1);
        Ok(())
    }

    #[test]
    fn finds_what_a_hard_reset_overwrites() -> Result<()> {
        let cases: [(&str, &[&str]); 10] = [
            ("echo mine > other", &[]),
            ("echo mine > file", &["file"]),
            ("echo old > file", &[]),
            ("echo file > .git/info/exclude; echo mine > file", &["file"]),
            ("mkdir file; echo mine > file/new", &["file/new"]),
            ("mkdir file", &[]),
            ("ln -s elsewhere dir", &["dir"]),
            ("rm kept; mkdir kept; echo mine > kept/new", &["kept/new"]),
            (
                "git update-index --assume-unchanged kept; echo mine > kept",
                &["kept"],
            ),
            (
                "ln -s kept link; git add .; git commit -qm link
                git update-index --assume-unchanged link",
                &[],
            ),
        ];
        for (script, expected) in cases {
            let (_dir, repo) = repo_after(script)?;
            assert_eq!(repo.reset().overwritten("old")?, expected, "{script}");
        }
        Ok(())
    }

    #[test]
    fn overwrites_no_repository() -> Result<()> {
        for script in [
            "git init -q file",
            "mkdir file; git init -q --bare file/bare",
            "git worktree add -q file",
            "git init -q dir; echo mine > dir/file",
            "rm kept; git init -q kept",
            "git -c protocol.file.allow=always submodule --quiet add ./ file",
        ] {
            let (_dir, repo) = repo_after(script)?;
            assert!(repo.reset().overwritten("old").is_err(), "{script}");
        }
        Ok(())
    }
}
