//! Checking files out of a commit, and discarding its changes to them, as lazygit's commit files
//! panel does.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result, bail};
use gix::bstr::{BStr, BString, ByteSlice as _};
use gix::index::entry::{Flags, Mode, Stage};

use crate::conflicts::is_binary;
use crate::discard::{composed, exists, is_directory, loss, nul_separated};
use crate::{DiscardLoss, File, PatchStep, RebaseStop, Repo, TodoCommand, TodoEdit};

/// What has a git command that prints a diff list the files it deletes or replaces, for
/// `Repo::deleted`.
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

impl Repo {
    /// What checking out the file or directory `path` of commit `hash` would lose for good. Fails
    /// where there are changes to it, as lazygit does, or where it would delete what isn't at the
    /// path of one of its files.
    pub fn checkout_losses(
        &self,
        hash: &str,
        path: &BStr,
        rename_threshold: u32,
    ) -> Result<Vec<DiscardLoss>> {
        let index = self.repo.index_or_empty()?;
        let ignores_case = self.repo.config_snapshot().boolean("core.ignoreCase") == Some(true);
        let composes_accents = self.composes_accents();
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
            .map(|file| self.full_path(file.path.as_bstr()))
            .collect::<Result<BTreeSet<PathBuf>>>()?;
        // git doesn't look for changes to a file that is assume-unchanged or skip-worktree.
        let in_git = |full: &Path| {
            !changed.contains(full)
                && in_worktree(full, &self.workdir)
                    .and_then(tracked)
                    .is_some_and(|entry| {
                        entry.mode != Mode::COMMIT
                            && !entry
                                .flags
                                .intersects(Flags::ASSUME_VALID | Flags::SKIP_WORKTREE)
                    })
        };

        let entries = self.tree_entries_at(hash, path)?;
        if entries.is_empty() {
            let short = crate::short_hash(hash);
            bail!("{path} isn't in {short}, so there is nothing to check out");
        }
        let mut overwritten = Vec::new();
        for (path, is_submodule) in entries {
            let path = path.as_bstr();
            let full = self.full_path(path)?;
            // git leaves the directory of a submodule alone.
            if is_submodule && is_directory(&full) {
                continue;
            }
            match self.occupant(&full, &in_git)? {
                None => {}
                Some(in_the_way) if in_the_way == full => {
                    overwritten.push(self.shown_path(&full));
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
    pub fn checkout_files(&self, hash: &str, path: &BStr) -> Result<()> {
        // `submodule.recurse` would have it lose the changes in submodules.
        let checkout = ["checkout", "--no-recurse-submodules", hash, "--"];
        self.git_on_paths(self.writing(&checkout), &[path])?;
        Ok(())
    }
}

impl Repo {
    /// The steps that take the changes to the files at `paths` out of commit `hash`, stopped at by
    /// `stop`, as lazygit's `DiscardOldFileChanges`.
    pub fn discard_steps(hash: &str, stop: &RebaseStop, paths: &[BString]) -> Vec<PatchStep> {
        vec![
            PatchStep::Rebase {
                stop: stop.clone(),
                keep_emptied: false,
            },
            PatchStep::TakeBack {
                hash: hash.to_owned(),
                paths: paths.to_vec(),
            },
            PatchStep::AmendHead,
            PatchStep::Continue,
        ]
    }

    /// What a rebase onto `base`, or from the root, that takes the files at `paths` back to what
    /// they were before commit `hash`, would lose for good.
    pub fn rebase_losses(
        &self,
        hash: &str,
        base: Option<&str>,
        paths: &[BString],
    ) -> Result<Vec<DiscardLoss>> {
        let mut written = self.deleted_since(base)?;
        if let Some(parent) = self.first_parent(hash)? {
            let chosen: BTreeSet<&BString> = paths.iter().collect();
            let taken_back = self.deleted_between(&parent, hash)?.into_iter();
            written.extend(taken_back.filter(|written| chosen.contains(&written.path)));
        }
        self.losses_stashing(written)
    }

    /// What a rebase of the commits above `base`, or of all of them, with its todos changed by
    /// `edit`, would lose for good.
    pub fn replay_losses(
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
        self.losses_stashing(written)
    }

    /// Whether there is a file at `path`, which of the commits above `base`, or of all of them, only
    /// `commits` ever had.
    fn is_only_in(
        &self,
        commits: &BTreeSet<&str>,
        base: Option<&str>,
        path: &BStr,
    ) -> Result<bool> {
        if !exists(&self.full_path(path)?) {
            return Ok(false);
        }
        let log = ["log", "--format=%H", "--no-show-signature"];
        let mut log = [&log[..], &["--full-history", "HEAD"]].concat();
        if let Some(base) = base {
            let in_base = match gix::ObjectId::from_hex(base.as_bytes()) {
                Ok(id) => self
                    .repo
                    .find_commit(id)?
                    .tree()?
                    .lookup_entry_by_path(gix::path::from_bstr(path)?)?
                    .is_some(),
                Err(_) => !self
                    .git_on_paths(self.reading(&["ls-tree", base, "--"]), &[path])?
                    .is_empty(),
            };
            if in_base {
                return Ok(false);
            }
            log.extend(["--not", base]);
        }
        log.push("--");
        let changed = self.git_on_paths(self.reading(&log), &[path])?;
        Ok(changed
            .to_str()?
            .lines()
            .all(|commit| commits.contains(commit)))
    }

    /// All non-tree entries at or under `path` in commit `hash`, as `(path, is_submodule)`.
    fn tree_entries_at(&self, hash: &str, path: &BStr) -> Result<Vec<(BString, bool)>> {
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
        let tree = self.repo.find_commit(id)?.tree()?;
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

    /// What amending a commit with what is staged, by a rebase onto `base` or from the root, would
    /// lose for good.
    pub fn amending_losses(&self, base: Option<&str>) -> Result<Vec<DiscardLoss>> {
        let mut written = self.deleted_since(base)?;
        let staged = [&["diff", "--cached"], &DELETED[..], &["HEAD", "--"]].concat();
        written.extend(self.deleted(&staged)?);
        self.losses_writing(written)
    }

    /// What a rebase that stashes changes around it, and writes `written`, would lose for good.
    pub(crate) fn losses_stashing(&self, written: Vec<Written>) -> Result<Vec<DiscardLoss>> {
        let mut losses = self.losses_writing(written)?;
        losses.extend(self.staged_losses()?);
        // git does a hard reset once it has stashed changes.
        if self.has_changes_to_tracked_files()? {
            losses.extend(loss(DiscardLoss::Overwritten, self.hidden_edits()?));
        }
        Ok(losses)
    }

    /// What a rebase that writes `written` would lose for good, whatever is staged: git overwrites
    /// an ignored file with one that a commit it goes through deleted, and `--autostash` what has
    /// taken the place of a directory, or a directory that of a file. Fails for an untracked file
    /// that isn't ignored, which git refuses to overwrite only while no `.gitignore` it goes
    /// through ignores it.
    fn losses_writing(&self, mut written: Vec<Written>) -> Result<Vec<DiscardLoss>> {
        let uncommitted = [&["diff"], &DELETED[..], &["HEAD", "--"]].concat();
        let uncommitted = self.deleted(&uncommitted)?.into_iter();
        written.extend(uncommitted.map(|written| Written {
            is_stashed: true,
            ..written
        }));
        let in_the_way = self.in_the_way(&written)?;
        let refused = ["ls-files", "-z", "--others", "--exclude-standard", "--"];
        if let Some(path) =
            nul_separated(&self.git_on_paths(self.reading(&refused), &in_the_way)?).next()
        {
            bail!(
                "{} is untracked, and the rebase would overwrite it. You need to move, commit or \
                 delete it first.",
                path.as_bstr()
            );
        }
        self.ignored_losses(&in_the_way)
    }

    /// What checking out commit `to` in place of `HEAD` would lose for good of the ignored files in
    /// its way. git refuses to lose other untracked ones.
    pub fn losses_checking_out(&self, to: &str) -> Result<Vec<DiscardLoss>> {
        // What an unborn branch has in the way is left to git's error.
        if !self.has_commits()? {
            return Ok(Vec::new());
        }
        let written = self.deleted_between(to, "HEAD")?;
        self.ignored_losses(&self.in_the_way(&written)?)
    }

    /// What taking the index and working tree back to commit `to`, as `git reset --merge` does, would
    /// lose for good of the ignored files in the way.
    pub(crate) fn losses_restoring(&self, to: &str) -> Result<Vec<DiscardLoss>> {
        let staged = [&["diff", "--cached"], &DELETED[..], &[to, "--"]].concat();
        self.ignored_losses(&self.in_the_way(&self.deleted(&staged)?)?)
    }

    /// What applying `changes`, each from one commit to another, to `HEAD` would lose for good of
    /// the ignored files in the way. A conflict over a file that `HEAD` deleted writes it too.
    pub(crate) fn losses_applying(
        &self,
        changes: impl IntoIterator<Item = (String, String)>,
    ) -> Result<Vec<DiscardLoss>> {
        self.losses_applying_to(changes, Vec::new())
    }

    /// As `losses_applying`, with what else is `written`.
    pub(crate) fn losses_applying_to(
        &self,
        changes: impl IntoIterator<Item = (String, String)>,
        mut written: Vec<Written>,
    ) -> Result<Vec<DiscardLoss>> {
        for (from, to) in changes {
            // Backwards, for what `to` has where there is a submodule.
            let diff = ["diff-tree", "-r", "--diff-filter=M"];
            written.extend(self.deleted(&[&diff[..], &DELETED[..], &[&to, &from, "--"]].concat())?);
        }
        self.ignored_losses(&self.in_the_way(&written)?)
    }

    /// What replaying commits on `HEAD`, or where `reverse`, reverting them, would lose for good, as
    /// `losses_applying`. A merge's changes are those from its first parent.
    pub(crate) fn losses_replaying(
        &self,
        hashes: &[String],
        reverse: bool,
    ) -> Result<Vec<DiscardLoss>> {
        if hashes.is_empty() {
            return Ok(Vec::new());
        }
        let log = ["-c", "log.showRoot=true", "log", "--format=", "--stdin"];
        let each = ["--no-walk", "--no-show-signature", "-m", "--first-parent"];
        // Backwards, for what a commit has where there is a submodule.
        let backwards: &[&str] = if reverse { &[] } else { &["-R"] };
        let log = [&log[..], &each, &["--diff-filter=M"], &DELETED, backwards].concat();
        let written = written(&self.reading(&log).stdout_given(&hashes.join("\n"))?);
        self.ignored_losses(&self.in_the_way(&written)?)
    }

    /// What would be lost for good of the ignored files, and submodules, at `in_the_way`.
    fn ignored_losses(&self, in_the_way: &[BString]) -> Result<Vec<DiscardLoss>> {
        let lost = self.git_on_paths(self.reading(&LIST_IGNORED), in_the_way)?;
        let lost: BTreeSet<&[u8]> = nul_separated(&lost).collect();
        let mut lost_paths = lost
            .iter()
            .map(|path| Ok(self.workdir.join(gix::path::from_bstr(path.as_bstr())?)))
            .collect::<Result<BTreeSet<PathBuf>>>()?;
        // git deletes a submodule, or files in it, along with what isn't committed there.
        let index = self.repo.index_or_empty()?;
        for entry in index.entries() {
            let submodule = entry.path(&index);
            if entry.mode == Mode::COMMIT
                && in_the_way.iter().any(|place| {
                    is_within(place.as_bstr(), submodule) || is_within(submodule, place.as_bstr())
                })
            {
                lost_paths.insert(self.full_path(submodule)?);
            }
        }
        let mut losses = self.losses(&lost_paths)?;
        // Those that end so are repositories.
        let files = lost.iter().filter(|path| !path.ends_with(b"/"));
        let files = files.map(|path| path.to_str_lossy());
        losses.extend(loss(DiscardLoss::Ignored, files));
        Ok(losses)
    }

    /// The staged changes that git would lose by stashing the changes itself, as `--autostash` has
    /// it, since it puts back only the files on disk: those that the file on disk is without.
    pub fn staged_losses(&self) -> Result<Vec<DiscardLoss>> {
        if !self.has_commits()? {
            return Ok(Vec::new());
        }
        let staged = ["diff", "--cached", "--name-status", "-z", "--no-renames"];
        let diff = self
            .reading(&[&staged[..], &["HEAD", "--"]].concat())
            .stdout()?;
        let mut fields = nul_separated(&diff);
        let mut staged = BTreeSet::new();
        while let (Some(status), Some(path)) = (fields.next(), fields.next()) {
            // git puts a new file that was deleted since back as it was staged.
            if status != b"A" || exists(&self.full_path(path.as_bstr())?) {
                staged.insert(path.as_bstr());
            }
        }
        let paths: Vec<&BStr> = staged.iter().copied().collect();
        // Those staged to be deleted but kept on disk, which git refuses to stash if not ignored.
        let ignored = self.git_on_paths(self.reading(&LIST_IGNORED), &paths)?;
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
        let staged = self.reading(&[&staged[..], &["--"]].concat()).stdout()?;
        let paths: Vec<&BStr> = nul_separated(&staged).map(BStr::new).collect();
        self.only_staged(
            [&[&head, &index], &[&index, stash], &[&head, stash]],
            &paths,
        )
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

    /// What has a merge stash no changes itself, as `merge.autoStash` may have it do, where that
    /// would lose staged ones: git refuses if it can't go on over them.
    pub(crate) fn without_losing_staged(&self) -> Result<Option<&'static str>> {
        let loses = !self.staged_losses()?.is_empty();
        Ok(loses.then_some("--no-autostash"))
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
        let diff = self.git_on_paths(
            self.reading(&[&diff[..], &options, from_to, &["--"]].concat()),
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
            .git_on_paths(self.reading(&diff), &[path])?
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
            let full = self.full_path(path)?;
            let content = if !hash.is_null() {
                self.repo.find_object(hash)?.detach().data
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
        Ok(written(&self.reading(diff).stdout()?))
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
            let full = self.full_path(path.as_bstr())?;
            let place = self.file_above(&full).unwrap_or(&full);
            let is_kept = if is_directory(place) {
                // git leaves the directory of a submodule alone.
                *is_submodule
            } else {
                *is_stashed && place == full
            };
            if exists(place) && !is_kept {
                in_the_way.extend(in_worktree(place, &self.workdir).map(BStr::to_owned));
            }
        }
        Ok(in_the_way.into_iter().collect())
    }

    pub(crate) fn first_parent(&self, hash: &str) -> Result<Option<String>> {
        let parent = self.find_commit(hash)?.parent_ids().next();
        Ok(parent.map(|parent| parent.to_string()))
    }

    /// Has the index and working tree, which have no changes, have the files at `paths` as the
    /// first parent of `HEAD`, which commit `hash` is or was rebased as. Fails if that would change
    /// others, or overwrite an untracked file.
    pub(crate) fn take_back(&self, hash: &str, paths: &[BString]) -> Result<()> {
        let head = self.head_hash()?;
        if head != hash && !self.rebase_reached(hash) {
            bail!("the rebase isn't at {}", crate::short_hash(hash));
        }
        let parent = self.first_parent(&head)?;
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
        let tree = self.changed_tree("HEAD", &update, &entries)?;

        let diff = [
            "diff-tree",
            "-r",
            "-z",
            "--name-only",
            "--no-renames",
            "HEAD",
            &tree,
        ];
        let changed = self.reading(&diff).stdout()?;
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
        self.run_git(&read_tree)
    }
}

/// `full` as git has it, if it is in `workdir`.
fn in_worktree<'a>(full: &'a Path, workdir: &Path) -> Option<&'a BStr> {
    let path = full.strip_prefix(workdir).ok()?;
    Some(path.as_os_str().as_encoded_bytes().as_bstr())
}

/// Whether `path` is `directory`, `.` being all of them, or in it.
pub(crate) fn is_within(path: &BStr, directory: &BStr) -> bool {
    directory == "."
        || path
            .strip_prefix(directory.as_bytes())
            .is_some_and(|rest| rest.is_empty() || rest.starts_with(b"/"))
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
                .checkout_losses(&self.old, path.into(), 50)
                .map_err(|error| format!("{error:#}"))
        }

        fn check_out(&self, path: &str) -> Result<()> {
            assert_eq!(self.losses(path), Ok(Vec::new()), "{path}");
            self.repo.checkout_files(&self.old, path.into())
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
            let commit = changed.repo.commit_files(&changed.repo.head_hash()?, 50)?;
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
        let losses = |path: &str| changed.repo.checkout_losses(&hash, path.into(), 50);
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
        let losses = changed.repo.checkout_losses(&with_old, "lib".into(), 50)?;
        assert_eq!(losses, []);
        changed.repo.checkout_files(&with_old, "lib".into())?;
        assert_eq!(changed.read("lib/i")?, "changed");
        assert_eq!(changed.git(&["status", "--porcelain"])?, "MM lib\n");
        Ok(())
    }
}
