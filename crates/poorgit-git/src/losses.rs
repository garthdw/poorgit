//! What git commands would lose for good, to ask before running them.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use anyhow::{Context as _, Result, bail};
use gix::bstr::{BStr, BString, ByteSlice as _};
use gix::index::entry::Mode;

use crate::conflicts::is_binary;
use crate::discard::loss;
use crate::paths::{exists, in_worktree, is_directory, is_within, nul_separated};
use crate::{DiscardLoss, Repo, TodoCommand, TodoEdit};

/// What has a git command that prints a diff list the files it deletes or replaces, for
/// `RepoLosses::deleted`.
pub(crate) const DELETED: [&str; 4] = ["--raw", "-z", "--no-renames", "--diff-filter=DT"];

/// Lists the ignored files at the paths that follow.
const LIST_IGNORED: [&str; 6] = [
    "ls-files",
    "-z",
    "--others",
    "--ignored",
    "--exclude-standard",
    "--",
];

/// Has diffs of a file add up, whichever `diff.algorithm` is set.
const MYERS: &str = "--diff-algorithm=myers";

/// What git is to write in the working tree.
pub(crate) struct Written {
    path: BString,
    is_submodule: bool,
    /// Whether the file at `path` is stashed first.
    is_stashed: bool,
}

/// The files that `diff`, which git printed given `DELETED`, says are deleted or replaced.
fn written(diff: &[u8]) -> Vec<Written> {
    let mut fields = nul_separated(diff);
    let mut written = Vec::new();
    while let (Some(entry), Some(path)) = (fields.next(), fields.next()) {
        written.push(Written {
            path: path.into(),
            is_submodule: entry.starts_with(b":160000"),
            is_stashed: false,
        });
    }
    written
}

/// What operations would lose for good.
#[derive(Clone, Copy)]
pub struct RepoLosses<'repo> {
    repo: &'repo Repo,
}

impl Repo {
    /// What operations would lose for good.
    pub fn losses(&self) -> RepoLosses<'_> {
        RepoLosses { repo: self }
    }
}

impl RepoLosses<'_> {
    /// What a rebase onto `base`, or from the root, that takes the files at `paths` back to what
    /// they were before commit `hash`, would lose for good.
    pub fn taking_back(
        &self,
        hash: &str,
        base: Option<&str>,
        paths: &[BString],
    ) -> Result<Vec<DiscardLoss>> {
        let mut written = self.deleted_since(base)?;
        if let Some(parent) = self.repo.first_parent(hash)? {
            let chosen: BTreeSet<&BString> = paths.iter().collect();
            let taken_back = self.deleted_between(&parent, hash)?.into_iter();
            written.extend(taken_back.filter(|written| chosen.contains(&written.path)));
        }
        self.stashing(written)
    }

    /// What a rebase of the commits above `base`, or of all of them, with its todos changed by
    /// `edit`, would lose for good.
    pub fn rebasing(
        &self,
        base: Option<&str>,
        edit: Option<&TodoEdit>,
    ) -> Result<Vec<DiscardLoss>> {
        let dropped: BTreeSet<&str> = match edit {
            Some(TodoEdit::Change(changes)) => changes
                .iter()
                .filter(|change| change.command == TodoCommand::Drop)
                .map(|change| change.hash.as_str())
                .collect(),
            _ => BTreeSet::new(),
        };
        let mut written = Vec::new();
        for deleted in self.deleted_since(base)? {
            if dropped.is_empty() || !self.is_only_in(&dropped, base, deleted.path.as_bstr())? {
                written.push(deleted);
            }
        }
        self.stashing(written)
    }

    /// What amending a commit with what is staged, by a rebase onto `base` or from the root, would
    /// lose for good.
    pub fn amending(&self, base: Option<&str>) -> Result<Vec<DiscardLoss>> {
        let mut written = self.deleted_since(base)?;
        let staged = [&["diff", "--cached"], &DELETED[..], &["HEAD", "--"]].concat();
        written.extend(self.deleted(&staged)?);
        self.writing(written)
    }

    /// What a rebase that stashes changes around it, and writes `written`, would lose for good.
    pub(crate) fn stashing(&self, written: Vec<Written>) -> Result<Vec<DiscardLoss>> {
        let mut losses = self.writing(written)?;
        losses.extend(self.staged()?);
        // git does a hard reset once it has stashed changes.
        if self.repo.working_tree().has_changes_to_tracked_files()? {
            losses.extend(loss(
                DiscardLoss::Overwritten,
                self.repo.reset().hidden_edits()?,
            ));
        }
        Ok(losses)
    }

    /// What checking out commit `to` in place of `HEAD` would lose for good of the ignored files in
    /// its way. git refuses to lose other untracked ones.
    pub fn checking_out(&self, to: &str) -> Result<Vec<DiscardLoss>> {
        // What an unborn branch has in the way is left to git's error.
        if !self.repo.has_commits()? {
            return Ok(Vec::new());
        }
        let written = self.deleted_between(to, "HEAD")?;
        self.ignored(&self.in_the_way(&written)?)
    }

    /// What taking the index and working tree back to commit `to`, as `git reset --merge` does, would
    /// lose for good of the ignored files in the way.
    pub(crate) fn restoring(&self, to: &str) -> Result<Vec<DiscardLoss>> {
        let staged = [&["diff", "--cached"], &DELETED[..], &[to, "--"]].concat();
        self.ignored(&self.in_the_way(&self.deleted(&staged)?)?)
    }

    /// What applying `changes`, each from one commit to another, to `HEAD` would lose for good of
    /// the ignored files in the way. A conflict over a file that `HEAD` deleted writes it too.
    pub(crate) fn applying(
        &self,
        changes: impl IntoIterator<Item = (String, String)>,
    ) -> Result<Vec<DiscardLoss>> {
        self.applying_to(changes, Vec::new())
    }

    /// As `losses_applying`, with what else is `written`.
    pub(crate) fn applying_to(
        &self,
        changes: impl IntoIterator<Item = (String, String)>,
        mut written: Vec<Written>,
    ) -> Result<Vec<DiscardLoss>> {
        for (from, to) in changes {
            // Backwards, for what `to` has where there is a submodule.
            let diff = ["diff-tree", "-r", "--diff-filter=M"];
            written.extend(self.deleted(&[&diff[..], &DELETED[..], &[&to, &from, "--"]].concat())?);
        }
        self.ignored(&self.in_the_way(&written)?)
    }

    /// What replaying commits on `HEAD`, or where `reverse`, reverting them, would lose for good, as
    /// `losses_applying`. A merge's changes are those from its first parent.
    pub(crate) fn replaying(&self, hashes: &[String], reverse: bool) -> Result<Vec<DiscardLoss>> {
        if hashes.is_empty() {
            return Ok(Vec::new());
        }
        let log = ["-c", "log.showRoot=true", "log", "--format=", "--stdin"];
        let each = ["--no-walk", "--no-show-signature", "-m", "--first-parent"];
        // Backwards, for what a commit has where there is a submodule.
        let backwards: &[&str] = if reverse { &[] } else { &["-R"] };
        let log = [&log[..], &each, &["--diff-filter=M"], &DELETED, backwards].concat();
        let written = written(&self.repo.reading(&log).stdout_given(&hashes.join("\n"))?);
        self.ignored(&self.in_the_way(&written)?)
    }

    /// The staged changes that git would lose by stashing the changes itself, as `--autostash` has
    /// it, since it puts back only the files on disk: those that the file on disk is without.
    pub fn staged(&self) -> Result<Vec<DiscardLoss>> {
        if !self.repo.has_commits()? {
            return Ok(Vec::new());
        }
        let staged = ["diff", "--cached", "--name-status", "-z", "--no-renames"];
        let diff = self
            .repo
            .reading([&staged[..], &["HEAD", "--"]].concat())
            .stdout()?;
        let mut fields = nul_separated(&diff);
        let mut staged = BTreeSet::new();
        while let (Some(status), Some(path)) = (fields.next(), fields.next()) {
            // git puts a new file that was deleted since back as it was staged.
            if status != b"A" || exists(&self.repo.full_path(path.as_bstr())?) {
                staged.insert(path.as_bstr());
            }
        }
        let paths: Vec<&BStr> = staged.iter().copied().collect();
        // Those staged to be deleted but kept on disk, which git refuses to stash if not ignored.
        let ignored = self
            .repo
            .git_on_paths(self.repo.reading(LIST_IGNORED), &paths)?;
        let mut lost: BTreeSet<String> = nul_separated(&ignored)
            .filter(|path| staged.contains(path.as_bstr()))
            .map(|path| path.to_str_lossy().into_owned())
            .collect();
        lost.extend(self.only_staged([&["--cached", "HEAD"], &[], &["HEAD"]], &paths)?);
        Ok(Vec::from_iter(loss(DiscardLoss::Staged, lost)))
    }

    /// The files with changes that only the index of stash entry `stash` has.
    pub(crate) fn only_staged_in(&self, stash: &str) -> Result<Vec<String>> {
        let [head, index] = ["^1", "^2"].map(|parent| format!("{stash}{parent}"));
        let staged = ["diff", "--name-only", "-z", "--no-renames", &head, &index];
        let staged = self
            .repo
            .reading([&staged[..], &["--"]].concat())
            .stdout()?;
        let paths: Vec<&BStr> = nul_separated(&staged).map(BStr::new).collect();
        self.only_staged(
            [&[&head, &index], &[&index, stash], &[&head, stash]],
            &paths,
        )
    }

    /// What has a merge stash no changes itself, as `merge.autoStash` may have it do, where that
    /// would lose staged ones: git refuses if it can't go on over them.
    pub(crate) fn without_losing_staged(&self) -> Result<Option<&'static str>> {
        let loses = !self.staged()?.is_empty();
        Ok(loses.then_some("--no-autostash"))
    }

    /// The files that the commits above `base`, or all of them, deleted or replaced, which a
    /// rebase of them writes again.
    pub(crate) fn deleted_since(&self, base: Option<&str>) -> Result<Vec<Written>> {
        let log = ["log", "--format=", "--no-show-signature", "-m"];
        let mut log = [&log[..], &DELETED[..], &["HEAD"]].concat();
        if let Some(base) = base {
            log.extend(["--not", base]);
        }
        log.push("--");
        self.deleted(&log)
    }

    /// The files of commit `from` that `to` doesn't have, or has something else in place of.
    pub(crate) fn deleted_between(&self, from: &str, to: &str) -> Result<Vec<Written>> {
        self.deleted(&[&["diff-tree", "-r"], &DELETED[..], &[from, to, "--"]].concat())
    }

    /// The files that `diff`, a git command given `DELETED`, says are deleted or replaced, for git
    /// to write again.
    pub(crate) fn deleted(&self, diff: &[&str]) -> Result<Vec<Written>> {
        Ok(written(&self.repo.reading(diff).stdout()?))
    }

    /// The files and directories git would overwrite or delete to write `written`.
    pub(crate) fn in_the_way(&self, written: &[Written]) -> Result<Vec<BString>> {
        let mut in_the_way = BTreeSet::new();
        for Written {
            path,
            is_submodule,
            is_stashed,
        } in written
        {
            let full = self.repo.full_path(path.as_bstr())?;
            let place = self.repo.file_above(&full).unwrap_or(&full);
            let is_kept = if is_directory(place) {
                // git leaves the directory of a submodule alone.
                *is_submodule
            } else {
                *is_stashed && place == full
            };
            if exists(place) && !is_kept {
                in_the_way.extend(in_worktree(place, &self.repo.workdir).map(BStr::to_owned));
            }
        }
        Ok(in_the_way.into_iter().collect())
    }

    /// Whether there is a file at `path`, which of the commits above `base`, or of all of them, only
    /// `commits` ever had.
    fn is_only_in(
        &self,
        commits: &BTreeSet<&str>,
        base: Option<&str>,
        path: &BStr,
    ) -> Result<bool> {
        if !exists(&self.repo.full_path(path)?) {
            return Ok(false);
        }
        let log = ["log", "--format=%H", "--no-show-signature"];
        let mut log = [&log[..], &["--full-history", "HEAD"]].concat();
        if let Some(base) = base {
            let in_base = match gix::ObjectId::from_hex(base.as_bytes()) {
                Ok(id) => self
                    .repo
                    .gix
                    .find_commit(id)?
                    .tree()?
                    .lookup_entry_by_path(gix::path::from_bstr(path)?)?
                    .is_some(),
                Err(_) => !self
                    .repo
                    .git_on_paths(self.repo.reading(["ls-tree", base, "--"]), &[path])?
                    .is_empty(),
            };
            if in_base {
                return Ok(false);
            }
            log.extend(["--not", base]);
        }
        log.push("--");
        let changed = self.repo.git_on_paths(self.repo.reading(&log), &[path])?;
        Ok(changed
            .to_str()?
            .lines()
            .all(|commit| commits.contains(commit)))
    }

    /// All non-tree entries at or under `path` in commit `hash`, as `(path, is_submodule)`.
    pub(crate) fn tree_entries_at(&self, hash: &str, path: &BStr) -> Result<Vec<(BString, bool)>> {
        fn collect(
            tree: gix::Tree<'_>,
            prefix: &BStr,
            out: &mut Vec<(BString, bool)>,
        ) -> Result<()> {
            for entry in tree.iter() {
                let entry = entry?;
                let mut full = prefix.to_owned();
                if !full.is_empty() {
                    full.push(b'/');
                }
                full.extend_from_slice(entry.filename());
                if entry.mode().is_tree() {
                    collect(entry.object()?.into_tree(), full.as_bstr(), out)?;
                } else {
                    out.push((full, entry.mode().is_commit()));
                }
            }
            Ok(())
        }

        let id = gix::ObjectId::from_hex(hash.as_bytes())?;
        let tree = self.repo.gix.find_commit(id)?.tree()?;
        let mut out = Vec::new();
        if path == b".".as_bstr() {
            collect(tree, b"".as_bstr(), &mut out)?;
            return Ok(out);
        }
        let Some(entry) = tree.lookup_entry_by_path(gix::path::from_bstr(path)?)? else {
            return Ok(Vec::new());
        };
        if entry.mode().is_tree() {
            collect(entry.object()?.into_tree(), path, &mut out)?;
        } else {
            out.push((path.to_owned(), entry.mode().is_commit()));
        }
        Ok(out)
    }

    /// What a rebase that writes `written` would lose for good, whatever is staged: git overwrites
    /// an ignored file with one that a commit it goes through deleted, and `--autostash` what has
    /// taken the place of a directory, or a directory that of a file. Fails for an untracked file
    /// that isn't ignored, which git refuses to overwrite only while no `.gitignore` it goes
    /// through ignores it.
    fn writing(&self, mut written: Vec<Written>) -> Result<Vec<DiscardLoss>> {
        let uncommitted = [&["diff"], &DELETED[..], &["HEAD", "--"]].concat();
        let uncommitted = self.deleted(&uncommitted)?.into_iter();
        written.extend(uncommitted.map(|written| Written {
            is_stashed: true,
            ..written
        }));
        let in_the_way = self.in_the_way(&written)?;
        let refused = ["ls-files", "-z", "--others", "--exclude-standard", "--"];
        if let Some(path) = nul_separated(
            &self
                .repo
                .git_on_paths(self.repo.reading(refused), &in_the_way)?,
        )
        .next()
        {
            bail!(
                "{} is untracked, and the rebase would overwrite it. You need to move, commit or \
                 delete it first.",
                path.as_bstr()
            );
        }
        self.ignored(&in_the_way)
    }

    /// What would be lost for good of the ignored files, and submodules, at `in_the_way`.
    fn ignored(&self, in_the_way: &[BString]) -> Result<Vec<DiscardLoss>> {
        let lost = self
            .repo
            .git_on_paths(self.repo.reading(LIST_IGNORED), in_the_way)?;
        let lost: BTreeSet<&[u8]> = nul_separated(&lost).collect();
        let mut lost_paths = lost
            .iter()
            .map(|path| {
                Ok(self
                    .repo
                    .workdir
                    .join(gix::path::from_bstr(path.as_bstr())?))
            })
            .collect::<Result<BTreeSet<PathBuf>>>()?;
        // git deletes a submodule, or files in it, along with what isn't committed there.
        let index = self.repo.gix.index_or_empty()?;
        for entry in index.entries() {
            let submodule = entry.path(&index);
            if entry.mode == Mode::COMMIT
                && in_the_way.iter().any(|place| {
                    is_within(place.as_bstr(), submodule) || is_within(submodule, place.as_bstr())
                })
            {
                lost_paths.insert(self.repo.full_path(submodule)?);
            }
        }
        let mut losses = self.repo.discard().losses(&lost_paths)?;
        // Those that end so are repositories.
        let files = lost.iter().filter(|path| !path.ends_with(b"/"));
        let files = files.map(|path| path.to_str_lossy());
        losses.extend(loss(DiscardLoss::Ignored, files));
        Ok(losses)
    }

    /// Those of the files at `paths` that have staged changes which those since undo, given what
    /// has `git diff` show what is staged, what was changed since, and both.
    fn only_staged(
        &self,
        [staged, unstaged, both]: [&[&str]; 3],
        paths: &[&BStr],
    ) -> Result<Vec<String>> {
        let unstaged = self.change_sizes(unstaged, paths)?;
        let paths: Vec<&BString> = unstaged.keys().collect();
        let staged = self.change_sizes(staged, &paths)?;
        let both = self.change_sizes(both, &paths)?;
        let mut only_staged = Vec::new();
        for path in paths {
            let size = |changes: &BTreeMap<BString, Option<u64>>| {
                changes.get(path).copied().unwrap_or(Some(0))
            };
            // Together, two changes are smaller than apart where one undoes some of the other.
            let is_undone = match (size(&staged), size(&unstaged), size(&both)) {
                (Some(staged), Some(unstaged), Some(both)) => staged + unstaged != both,
                _ => true,
            };
            if is_undone {
                only_staged.push(path.to_string());
            }
        }
        Ok(only_staged)
    }

    /// How many lines, and modes, `git diff` with `from_to` finds changed in each of the files at
    /// `paths` that changed, or `None` for a binary file.
    fn change_sizes(
        &self,
        from_to: &[&str],
        paths: &[impl AsRef<BStr>],
    ) -> Result<BTreeMap<BString, Option<u64>>> {
        let diff = ["diff", "--raw", "--no-abbrev", "--numstat", "-z"];
        let options = ["--no-renames", "--ignore-submodules=dirty", MYERS];
        let diff = self.repo.git_on_paths(
            self.repo
                .reading([&diff[..], &options, from_to, &["--"]].concat()),
            paths,
        )?;
        let mut sizes = BTreeMap::new();
        let mut blobs = BTreeMap::new();
        let mut fields = nul_separated(&diff);
        while let Some(field) = fields.next() {
            let (path, size) = if let Some(entry) = field.strip_prefix(b":") {
                let path = fields.next();
                let entry: Vec<&[u8]> = entry.split_str(" ").collect();
                let [from_mode, to_mode, from, to, _] = entry[..] else {
                    bail!("couldn't read what git diff printed");
                };
                blobs.insert(path, [from, to]);
                // A file that isn't there counts as an ordinary one.
                let [from_mode, to_mode] = [from_mode, to_mode].map(|mode| match mode {
                    b"000000" => b"100644",
                    mode => mode,
                });
                (path, Some(u64::from(from_mode != to_mode)))
            } else {
                let mut field = field.splitn_str(3, "\t");
                let mut lines = || field.next()?.to_str().ok()?.parse::<u64>().ok();
                let mut lines = lines().zip(lines()).map(|(added, deleted)| added + deleted);
                let path = field.next();
                // `--numstat` takes a file for binary where its attributes say so, despite `--text`.
                if lines.is_none()
                    && let Some((path, blobs)) = path.zip(blobs.get(&path))
                    && self.are_text(path.as_bstr(), blobs)?
                {
                    lines = Some(self.lines_changed(from_to, path.as_bstr())?);
                }
                (path, lines)
            };
            let path = path.context("couldn't read what git diff printed")?;
            let so_far = sizes.entry(path.into()).or_insert(Some(0));
            *so_far = so_far.zip(size).map(|(so_far, size)| so_far + size);
        }
        Ok(sizes)
    }

    /// How many lines `git diff` with `from_to` finds changed in the file at `path`, as text.
    fn lines_changed(&self, from_to: &[&str], path: &BStr) -> Result<u64> {
        let diff = ["diff", "--text", "--unified=0", "--no-color", MYERS];
        let options = ["--no-ext-diff", "--no-textconv", "--no-renames"];
        let diff = [&diff[..], &options, from_to, &["--"]].concat();
        let changed = self
            .repo
            .git_on_paths(self.repo.reading(&diff), &[path])?
            .lines()
            .skip_while(|line| !line.starts_with(b"@@"))
            .filter(|line| line.starts_with(b"+") || line.starts_with(b"-"))
            .count();
        Ok(changed.try_into()?)
    }

    /// Whether `blobs` of the file at `path`, the one on disk having no hash, are text by what git
    /// goes by where no attributes say.
    fn are_text(&self, path: &BStr, blobs: &[&[u8]]) -> Result<bool> {
        for hash in blobs {
            let hash = gix::ObjectId::from_hex(hash)?;
            let full = self.repo.full_path(path)?;
            let content = if !hash.is_null() {
                self.repo.gix.find_object(hash)?.detach().data
            } else if full.is_file() {
                std::fs::read(full)?
            } else {
                continue;
            };
            if is_binary(&content) {
                return Ok(false);
            }
        }
        Ok(true)
    }
}
