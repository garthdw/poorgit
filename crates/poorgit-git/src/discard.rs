//! Discarding changes in the working tree, as lazygit's files panel does.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::{OsStr, OsString};
use std::io::Write as _;
use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result, bail};
use gix::bstr::{BStr, BString, ByteSlice as _};
use gix::index::entry::{Flags, Stage};

use crate::command::{PATHS_SIZE_LIMIT, size_in_arguments};
use crate::repo::repository_in;
use crate::{File, GitCommand, Operation, Repo};

/// The changes to discard.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Discards {
    /// Staged or not, as lazygit's `DiscardAllDirChanges`.
    All,
    /// As lazygit's `DiscardUnstagedDirChanges`.
    Unstaged,
}

/// What deleting a directory would lose for good besides what discarding shows of it. Paths are
/// in the working tree where they can be.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DiscardLoss {
    /// The history of the repository here, whether or not it is the git dir alone.
    History(String),
    /// The history of this worktree's submodules, which its own git dir has.
    Submodules(String),
    /// The uncommitted changes of the repository here.
    Changes(String),
    /// The commits checked out in this worktree, which no branch or tag leads to.
    Commits(String),
    /// Files that git ignores, and the directories of only those.
    Ignored(Vec<String>),
    /// Files that would be overwritten, with what git has no copy of.
    Overwritten(Vec<String>),
    /// The uncommitted changes to these tracked files.
    Uncommitted(Vec<String>),
    /// What is staged of these files, which are otherwise now, and stay as they are.
    Staged(Vec<String>),
    /// Untracked files.
    Untracked(Vec<String>),
    /// What is under way, which would end.
    Operation(Operation),
    /// The changes to these files that `patch` makes.
    Lines { paths: Vec<String>, patch: String },
}

/// Whether some of `losses` aren't among those `accepted`.
pub fn loses_more(losses: &[DiscardLoss], accepted: &[DiscardLoss]) -> bool {
    !losses.iter().all(|loss| loss.is_among(accepted))
}

/// What discarding changes does to each file, worked out before any is touched, so that it is
/// refused as a whole and deletes nothing that isn't in `delete`.
#[derive(Debug, Default)]
pub struct DiscardPlan {
    /// To take back to `HEAD` in the index.
    reset: Vec<BString>,
    /// To take out of the index, as `HEAD` doesn't have them. Resetting the path of a new file
    /// would reset a directory there before it too.
    unstage: Vec<BString>,
    /// In full, as `on_disk` spells them.
    delete: BTreeSet<PathBuf>,
    /// To take back to the index, once reset.
    restore: Vec<BString>,
    /// The directories discarded, as in `delete`, to delete if that leaves them empty.
    directories: Vec<PathBuf>,
    /// What `delete` would lose for good.
    losses: Vec<DiscardLoss>,
}

impl DiscardLoss {
    /// Whether `accepted` has this, as it does what was left of some files.
    pub fn is_among(&self, accepted: &[DiscardLoss]) -> bool {
        accepted.iter().any(|accepted| match (self, accepted) {
            (Self::Ignored(paths), Self::Ignored(accepted))
            | (Self::Overwritten(paths), Self::Overwritten(accepted))
            | (Self::Uncommitted(paths), Self::Uncommitted(accepted))
            | (Self::Staged(paths), Self::Staged(accepted))
            | (Self::Untracked(paths), Self::Untracked(accepted)) => {
                paths.iter().all(|path| accepted.contains(path))
            }
            _ => self == accepted,
        })
    }
}

impl DiscardPlan {
    pub fn losses(&self) -> &[DiscardLoss] {
        &self.losses
    }
}

impl Repo {
    /// How to discard the changes of `files`, and the directories among `directories` that leaves
    /// empty. Fails where that can't be done without deleting anything else.
    pub fn plan_discard(
        &self,
        discards: Discards,
        files: &[File],
        directories: &[BString],
    ) -> Result<DiscardPlan> {
        self.check_accents(files)?;
        let mut plan = DiscardPlan::default();
        for directory in directories {
            plan.directories.push(self.full_path(directory.as_bstr())?);
        }
        let vacated = match discards {
            Discards::All => self.plan_all(files, &mut plan)?,
            Discards::Unstaged => {
                self.plan_unstaged(files, &mut plan)?;
                Vec::new()
            }
        };

        // The list of files may be out of date, with a link where there was a directory.
        plan.delete
            .retain(|path| exists(path) && self.file_above(path).is_none());
        let index = self.repo.index_or_empty()?;
        plan.losses = self.losses(&plan.delete)?;
        let is_unstaged = |path: &BString| plan.reset.contains(path) || plan.unstage.contains(path);
        for path in &plan.reset {
            if let Some(unstaged) = self.unstaged_with(path.as_bstr(), is_unstaged)? {
                bail!("discarding {path} would unstage {unstaged} too");
            }
        }
        let in_head = self.modes_in_head(&plan.reset)?;
        let deleted = |path: &Path| plan.delete.contains(path);
        for path in &plan.restore {
            let is_repository = if plan.reset.contains(path) {
                in_head.get(path).map(|mode| mode == "160000")
            } else {
                index
                    .entry_by_path(path.as_bstr())
                    .map(|entry| entry.mode == gix::index::entry::Mode::COMMIT)
            };
            let Some(is_repository) = is_repository else {
                bail!("there is no {path} to go back to");
            };
            let full = self.full_path(path.as_bstr())?;
            if let Some(in_the_way) = self.occupant(&full, &deleted)?
                && in_the_way != full
                // git leaves a repository's directory alone.
                && !(is_repository && in_the_way.starts_with(&full))
            {
                bail!(
                    "restoring {path} would delete {}, which has taken its place",
                    in_the_way.display()
                );
            }
        }
        for path in vacated {
            let full = self.full_path(path.as_bstr())?;
            if in_head.contains_key(&path) && self.occupant(&full, &deleted)?.is_none() {
                plan.restore.push(path);
            }
        }
        let skipped = self.skip_worktree(&plan.restore)?;
        let index = self.repo.index_or_empty()?;
        for path in &plan.restore {
            let assumed_unchanged = index
                .entry_by_path_and_stage(path.as_bstr(), Stage::Unconflicted)
                .is_some_and(|entry| entry.flags.contains(Flags::ASSUME_VALID));
            if (assumed_unchanged || skipped.contains(path))
                && exists(&self.full_path(path.as_bstr())?)
            {
                bail!(
                    "{path} is assume-unchanged or skip-worktree, or would be once reset, so \
                     restoring it could lose edits that git doesn't show"
                );
            }
        }
        plan.restore.retain(|path| !skipped.contains(path));
        Ok(plan)
    }

    /// Those of `paths` that are skip-worktree once reset: git keeps that of a path in the index,
    /// and gives it to any other outside the sparse checkout.
    fn skip_worktree(&self, paths: &[BString]) -> Result<BTreeSet<BString>> {
        let index = self.repo.index_or_empty()?;
        let mut skipped = BTreeSet::new();
        let mut absent = Vec::new();
        for path in paths {
            match index.entry_by_path_and_stage(path.as_bstr(), Stage::Unconflicted) {
                Some(entry) if entry.flags.contains(Flags::SKIP_WORKTREE) => {
                    skipped.insert(path.clone());
                }
                Some(_) => {}
                None => absent.push(path.to_str()?),
            }
        }
        let is_sparse = self.repo.config_snapshot().boolean("core.sparseCheckout") == Some(true);
        if is_sparse && !absent.is_empty() {
            let check = ["sparse-checkout", "check-rules", "-z"];
            let included = self.reading(check).stdout_given(&absent.join("\0"))?;
            let included: Vec<&[u8]> = nul_separated(&included).collect();
            absent.retain(|path| !included.contains(&path.as_bytes()));
            skipped.extend(absent.into_iter().map(BString::from));
        }
        Ok(skipped)
    }

    /// Whether git has the accents of the names it finds on disk composed.
    pub(crate) fn composes_accents(&self) -> bool {
        let config = self.repo.config_snapshot();
        poorgit_platform::git::CAN_COMPOSE_ACCENTS
            && config.boolean("core.precomposeUnicode") == Some(true)
    }

    /// The names by which git lists tracked files as untracked too: it composes the accents of the
    /// names it finds on disk, but not of those in the index.
    pub(crate) fn recomposed_names(&self) -> Result<BTreeSet<BString>> {
        let mut names = BTreeSet::new();
        if !self.composes_accents() {
            return Ok(names);
        }
        let index = self.repo.index_or_empty()?;
        for entry in index.entries() {
            let path = entry.path(&index);
            if path.is_ascii() {
                continue;
            }
            let name = composed(path);
            if name != path
                && self.is_checked_out(path, entry)?
                && self.full_path(name.as_bstr())? == self.full_path(path)?
            {
                names.insert(name);
            }
        }
        Ok(names)
    }

    /// Whether a file, or for a submodule a directory, is at the `path` of `entry`.
    fn is_checked_out(&self, path: &BStr, entry: &gix::index::Entry) -> Result<bool> {
        let full = self.full_path(path)?;
        let is_repository = entry.mode == gix::index::entry::Mode::COMMIT;
        Ok(exists(&full) && is_directory(&full) == is_repository)
    }

    /// Fails if the file system takes one of `files` for a tracked one whose name has its accents
    /// encoded otherwise, as macOS does.
    fn check_accents(&self, files: &[File]) -> Result<()> {
        let mut chosen = BTreeMap::new();
        for path in files
            .iter()
            .flat_map(File::paths)
            .filter(|path| !path.is_ascii())
        {
            chosen.insert(composed(path), path);
        }
        if chosen.is_empty() {
            return Ok(());
        }
        let index = self.repo.index_or_empty()?;
        for entry in index.entries() {
            let tracked = entry.path(&index);
            if tracked.is_ascii() {
                continue;
            }
            let ends = tracked.find_iter(b"/").chain([tracked.len()]);
            for above in ends.filter_map(|end| tracked.get(..end)) {
                let above = above.as_bstr();
                let Some(path) = chosen.get(&composed(above)).filter(|path| **path != above) else {
                    continue;
                };
                if self.is_checked_out(tracked, entry)?
                    && self.full_path(above)? == self.full_path(path)?
                {
                    bail!("{path} has a tracked file, with its accents encoded differently");
                }
            }
        }
        Ok(())
    }

    /// Plans taking the paths of `files` back to what `HEAD` has there, or nothing, giving those
    /// to restore only where nothing else is there now.
    fn plan_all(&self, files: &[File], plan: &mut DiscardPlan) -> Result<Vec<BString>> {
        let mut vacated = Vec::new();
        let may_be_new = |file: &File| {
            file.has_merge_conflicts() || matches!(&file.short_status, b" A" | [b'A' | b'R', _])
        };
        let in_question: Vec<&BStr> = files
            .iter()
            .filter(|file| may_be_new(file))
            .map(|file| file.path.as_bstr())
            .collect();
        // Which side of a conflict has a file doesn't tell whether `HEAD` does, where what
        // conflicted was already staged.
        let in_head = self.modes_in_head(&in_question)?;
        for file in files {
            let path = &file.path;
            let status = &file.short_status;
            let is_new = may_be_new(file) && !in_head.contains_key(path);
            if is_new {
                plan.unstage.push(path.clone());
            } else if !matches!(status, b"??" | [b' ', b'M' | b'T' | b'D']) {
                plan.reset.push(path.clone());
            }
            if let Some(previous) = &file.previous_path {
                plan.reset.push(previous.clone());
                vacated.push(previous.clone());
            }
            let full = self.full_path(path.as_bstr())?;
            match status {
                b"D " => vacated.push(path.clone()),
                // What is at the path of a file deleted since it was staged isn't it.
                [b'A' | b'R', b'D'] if is_new => {}
                _ if is_new && file.has_merge_conflicts() && is_directory(&full) => {}
                _ if is_new || file.is_untracked() => {
                    plan.delete.insert(full);
                }
                _ => plan.restore.push(path.clone()),
            }
        }
        Ok(vacated)
    }

    /// Plans discarding the unstaged changes of `files`.
    fn plan_unstaged(&self, files: &[File], plan: &mut DiscardPlan) -> Result<()> {
        for file in files {
            let path = &file.path;
            if file.has_merge_conflicts() {
                bail!("{path} has merge conflicts, so there is no staged version to go back to");
            }
            match &file.short_status {
                b"??" => {
                    plan.delete.insert(self.full_path(path.as_bstr())?);
                }
                // Only intended to be added, none of it is staged.
                [_, b'A'] => {
                    plan.unstage.push(path.clone());
                    plan.delete.insert(self.full_path(path.as_bstr())?);
                }
                [_, b' '] => {}
                _ => plan.restore.push(path.clone()),
            }
        }
        Ok(())
    }

    /// Discards what `plan` says.
    pub fn carry_out(&self, plan: &DiscardPlan) -> Result<()> {
        // Before what `reset` puts back, which may be a directory in place of one of them.
        self.remove_from_index(&plan.unstage)?;
        self.git_on_paths(self.writing(["reset", "--"]), &plan.reset)?;
        for path in &plan.delete {
            let removed = if is_directory(path) {
                std::fs::remove_dir_all(path)
            } else {
                std::fs::remove_file(path)
            };
            removed.with_context(|| format!("couldn't delete {}", path.display()))?;
        }
        for directory in &plan.directories {
            for path in &plan.delete {
                remove_empty_parents(path, directory)?;
            }
        }
        self.git_on_paths(self.writing(["checkout", "--"]), &plan.restore)?;
        Ok(())
    }

    /// Takes the changes that `patch` makes out of the working tree, all of them or, where a file
    /// no longer has them, none. `new` are files it takes out whole, of which the index has only
    /// that they are to be added.
    pub fn discard_patch(&self, patch: &str, new: &[BString]) -> Result<()> {
        // Whatever git's config says, what is put back is what there was.
        let args = [
            "apply",
            "--reverse",
            "--whitespace=nowarn",
            "--no-ignore-whitespace",
            "-",
        ];
        self.writing(args).stdout_given(patch)?;
        self.remove_from_index(new)
    }

    /// What deleting `paths` would lose for good.
    pub(crate) fn losses(&self, paths: &BTreeSet<PathBuf>) -> Result<Vec<DiscardLoss>> {
        let git_dirs: BTreeSet<&Path> = paths
            .iter()
            .flat_map(|path| self.parents(path))
            .filter(|parent| is_git_dir(parent))
            .collect();
        let mut losses = git_dirs
            .into_iter()
            .map(|git_dir| DiscardLoss::History(self.shown_path(git_dir)))
            .collect();
        for path in paths.iter().filter(|path| is_directory(path)) {
            let holds_files = left_at(path, &|_| false)?.is_some();
            if holds_files && !exists(&path.join(".git")) && !is_git_dir(path) {
                self.find_ignored(path, &mut losses)?;
            }
            self.find_losses(path, &mut losses)?;
        }
        Ok(losses)
    }

    /// Adds to `losses` what git ignores in `directory`, untracked and listed as a whole.
    fn find_ignored(&self, directory: &Path, losses: &mut Vec<DiscardLoss>) -> Result<()> {
        let path = self.shown_path(directory);
        if self
            .configured_untracked_files()
            .is_none_or(|files| files == "all")
        {
            bail!("{path} has become a directory, whose files aren't listed yet");
        }
        let args = [
            &CHANGES.map(OsStr::new)[..],
            &["--ignored".as_ref(), "--".as_ref(), directory.as_os_str()],
        ]
        .concat();
        let status = self
            .reading(&args)
            .with_env(&[("GIT_LITERAL_PATHSPECS", "1")])
            .stdout()?;
        losses.extend(ignored(&status));
        Ok(())
    }

    /// Adds to `losses` what deleting `directory` would lose of the repositories in it. They are
    /// looked for rather than taken from the status, which leaves out the ignored ones, and those
    /// in an untracked directory it gives as one.
    pub(crate) fn find_losses(
        &self,
        directory: &Path,
        losses: &mut Vec<DiscardLoss>,
    ) -> Result<()> {
        let git_dir = directory.join(".git");
        if is_directory(&git_dir) || is_git_dir(directory) {
            losses.push(DiscardLoss::History(self.shown_path(directory)));
            return Ok(());
        }
        if exists(&git_dir) {
            self.find_worktree_losses(directory, losses)?;
        }
        for entry in std::fs::read_dir(directory)? {
            let entry = entry?;
            if entry.file_type()?.is_dir() {
                self.find_losses(&entry.path(), losses)?;
            }
        }
        Ok(())
    }

    /// Adds to `losses` what deleting `worktree`, whose git dir is elsewhere, would lose of it.
    pub(crate) fn find_worktree_losses(
        &self,
        worktree: &Path,
        losses: &mut Vec<DiscardLoss>,
    ) -> Result<()> {
        let path = self.shown_path(worktree);
        let [git_dir, common_dir] =
            repository_in(&self.git, worktree).with_context(|| format!("couldn't check {path}"))?;
        if git_dir != common_dir {
            self.find_prunable_losses(&git_dir, &path, losses)?;
        }
        let changes = self
            .git
            .reading_repository(worktree, CHANGES.map(OsStr::new))
            .stdout()
            .with_context(|| format!("couldn't check {path}"))?;
        if !changes.is_empty() {
            losses.push(DiscardLoss::Changes(path));
        }
        Ok(())
    }

    /// Adds to `losses` what is lost with `git_dir`, which git prunes once the linked worktree at
    /// `path` is gone.
    fn find_prunable_losses(
        &self,
        git_dir: &Path,
        path: &str,
        losses: &mut Vec<DiscardLoss>,
    ) -> Result<()> {
        if exists(&git_dir.join("modules")) {
            losses.push(DiscardLoss::Submodules(path.into()));
        }
        let args = [
            &["--git-dir".as_ref(), git_dir.as_os_str()],
            &COMMITS_ON_NO_BRANCH.map(OsStr::new)[..],
        ]
        .concat();
        if !self.reading(&args).stdout()?.is_empty() {
            losses.push(DiscardLoss::Commits(path.into()));
        }
        Ok(())
    }

    /// What removing the linked worktree at `path` would lose for good, its directory being there
    /// or not.
    pub fn worktree_losses(&self, path: &Path) -> Result<Vec<DiscardLoss>> {
        let mut losses = Vec::new();
        if exists(path) {
            self.find_losses(path, &mut losses)?;
            return Ok(losses);
        }
        for worktree in self.repo.worktrees()? {
            if worktree.base()? == path {
                self.find_prunable_losses(worktree.git_dir(), &self.shown_path(path), &mut losses)?;
            }
        }
        Ok(losses)
    }

    /// `path` as it is in the working tree, if it is there.
    pub(crate) fn shown_path(&self, path: &Path) -> String {
        let path = path.strip_prefix(&self.workdir).unwrap_or(path);
        path.display().to_string()
    }

    /// What would be in the way of a file at `full` once what is `deleted` is gone, which may be a
    /// file in place of a directory above it.
    pub(crate) fn occupant(
        &self,
        full: &Path,
        deleted: &impl Fn(&Path) -> bool,
    ) -> Result<Option<PathBuf>> {
        if full.ancestors().any(deleted) {
            return Ok(None);
        }
        match self.file_above(full) {
            Some(file) => Ok(Some(file.to_owned())),
            None => left_at(full, deleted),
        }
    }

    /// The file in place of a directory above `full`, so that it isn't in the working tree. A
    /// link to a directory is one: what is there belongs elsewhere.
    pub(crate) fn file_above<'a>(&self, full: &'a Path) -> Option<&'a Path> {
        self.parents(full)
            .filter(|parent| exists(parent) && !is_directory(parent))
            .last()
    }

    /// The directories of the working tree that `full` is in, the innermost first, less the
    /// working tree itself.
    pub(crate) fn parents<'a>(&self, full: &'a Path) -> impl Iterator<Item = &'a Path> {
        full.ancestors()
            .skip(1)
            .take_while(|parent| *parent != self.workdir)
    }

    /// The full path of the file or link at `path`, unless it is gone, perhaps with something else
    /// in its place or in that of a directory above it.
    pub(crate) fn file_at(&self, path: &BStr) -> Result<Option<PathBuf>> {
        let full = self.workdir.join(gix::path::from_bstr(path)?);
        let is_there = exists(&full) && !is_directory(&full) && self.file_above(&full).is_none();
        Ok(is_there.then_some(full))
    }

    /// Whether `file_at` finds a file of that very name, rather than one that the file system takes
    /// for the same, such as `A` for `a`.
    pub(crate) fn is_file_named(&self, path: &BStr) -> Result<bool> {
        let Some(file) = self.file_at(path)? else {
            return Ok(false);
        };
        let named = self
            .on_disk(&self.workdir)
            .join(gix::path::from_bstr(path)?);
        Ok(self.on_disk(&file) == named)
    }

    /// What taking `path` back to `HEAD` would take out of the index besides what is `unstaged`: a
    /// directory can't have the name of a file there.
    pub(crate) fn unstaged_with(
        &self,
        path: &BStr,
        unstaged: impl Fn(&BString) -> bool,
    ) -> Result<Option<BString>> {
        let index = self.repo.index_or_empty()?;
        let inside = [path.as_bytes(), b"/"].concat();
        let inside = index.prefixed_entries(inside.as_bstr()).unwrap_or_default();
        let above = path
            .find_iter(b"/")
            .filter_map(|end| index.entry_by_path(path.get(..end)?.as_bstr()));
        Ok(inside
            .iter()
            .chain(above)
            .map(|entry| entry.path(&index).to_owned())
            .find(|path| !unstaged(path)))
    }

    pub(crate) fn full_path(&self, path: &BStr) -> Result<PathBuf> {
        Ok(self.on_disk(&self.workdir.join(gix::path::from_bstr(path)?)))
    }

    /// `path` as it is spelled on disk, so that paths to the same file are the same: a file system
    /// may ignore case, or how a letter's accents are encoded.
    fn on_disk(&self, path: &Path) -> PathBuf {
        if let Some(file) = self.file_above(path)
            && let Ok(rest) = path.strip_prefix(file)
        {
            return self.on_disk(file).join(rest);
        }
        // Making a link canonical would follow it.
        if !path.is_symlink()
            && let Ok(path) = path.canonicalize()
        {
            return path;
        }
        let (Some(parent), Some(name)) = (path.parent(), path.file_name()) else {
            return path.to_owned();
        };
        let parent = self.on_disk(parent);
        poorgit_platform::spelled_on_disk(&parent, name).unwrap_or_else(|| parent.join(name))
    }

    /// Stashes the uncommitted changes in submodule `path`, untracked ones too, and checks out
    /// the commit the repository has for it, as lazygit's `ResetSubmodule`, taking out of the
    /// index a change of the commit staged for it. A new submodule only has the staged one.
    pub fn reset_submodule(&self, path: &BStr) -> Result<()> {
        let submodule = self.full_path(path)?;
        // One not checked out has no changes to keep, and git there would stash this repository's.
        let git_dir = submodule.join(".git");
        if exists(&git_dir) && self.file_above(&git_dir).is_none() {
            self.git
                .writing(&submodule, ["stash", "--include-untracked"])
                .run()?;
        }
        if !self.modes_in_head(&[path])?.is_empty() {
            self.git_on_paths(self.writing(["reset", "--"]), &[path])?;
        }
        self.git_on_paths(
            self.writing(["submodule", "update", "--init", "--force", "--"]),
            &[path],
        )?;
        Ok(())
    }

    /// The mode of each of `paths` that `HEAD` has, directories aside.
    pub(crate) fn modes_in_head(
        &self,
        paths: &[impl AsRef<BStr>],
    ) -> Result<BTreeMap<BString, BString>> {
        if paths.is_empty() {
            return Ok(BTreeMap::new());
        }
        let Some(head_id) = self.head_id()? else {
            return Ok(BTreeMap::new());
        };
        let tree = self.repo.find_commit(head_id)?.tree()?;
        let mut modes = BTreeMap::new();
        for path in paths {
            let path = path.as_ref();
            if let Some(entry) = tree.lookup_entry_by_path(gix::path::from_bstr(path)?)?
                && !entry.mode().is_tree()
            {
                let mode = format!("{:06o}", entry.mode().value());
                modes.insert(path.to_owned(), mode.into());
            }
        }
        Ok(modes)
    }

    /// What `command`, whose last argument is `--`, prints for `paths`, unless there are none. The
    /// paths are taken literally: as a pattern, `[id].ts` would be `i.ts` too. Those that don't fit
    /// in the arguments of one command are given in a file, or for a command that takes none and
    /// does the same for each path, to several.
    pub(crate) fn git_on_paths(
        &self,
        command: GitCommand,
        paths: &[impl AsRef<BStr>],
    ) -> Result<Vec<u8>> {
        if paths.is_empty() {
            return Ok(Vec::new());
        }
        let paths = paths
            .iter()
            .map(|path| gix::path::from_bstr(path.as_ref()))
            .collect::<Result<Vec<_>, _>>()?;
        let command = command.with_env(&[("GIT_LITERAL_PATHSPECS", "1")]);
        let args = &command.args;
        let as_spelled = as_spelled(args, &paths, self.composes_accents());
        let mut batches = vec![Vec::new()];
        let mut size = 0;
        for path in &paths {
            let path = path.as_os_str();
            let length = size_in_arguments(path);
            if size + length > PATHS_SIZE_LIMIT {
                batches.push(Vec::new());
                size = 0;
            }
            size += length;
            batches.last_mut().context("no batch")?.push(path);
        }
        let takes_file = ["add", "checkout", "reset", "rm"].map(OsStr::new);
        if batches.len() > 1
            && args
                .first()
                .is_some_and(|name| takes_file.contains(&&**name))
        {
            let mut file = tempfile::NamedTempFile::new().context("couldn't make a file")?;
            for path in &paths {
                file.write_all(path.as_os_str().as_encoded_bytes())?;
                file.write_all(b"\0")?;
            }
            file.flush()?;
            let from_file = format!("--pathspec-from-file={}", file.path().display());
            let args = args
                .iter()
                .map(OsString::as_os_str)
                .filter(|arg| *arg != "--");
            let from_file = [&*from_file, "--pathspec-file-nul"].map(OsStr::new);
            return command.with_args(args.chain(from_file)).stdout();
        }
        let mut output = Vec::new();
        for batch in batches {
            let options = as_spelled.iter().map(OsStr::new);
            let options = options.chain(args.iter().map(OsString::as_os_str));
            output.extend(command.with_args(options.chain(batch)).stdout()?);
        }
        Ok(output)
    }
}

/// What has changed in a repository.
const CHANGES: [&str; 6] = [
    "status",
    "--porcelain",
    "-z",
    "--no-renames",
    "--untracked-files=normal",
    "--ignore-submodules=none",
];

/// How `CHANGES` with `--ignored` starts an ignored path.
const IGNORED: &[u8] = b"!! ";

/// A commit of `HEAD` that nothing else has, if there is one, whether or not `HEAD` has any.
const COMMITS_ON_NO_BRANCH: [&str; 9] = [
    "rev-list",
    "--max-count=1",
    "--single-worktree",
    "--exclude=refs/*",
    "--all",
    "--not",
    "--branches",
    "--tags",
    "--remotes",
];

/// What `status` ignores.
fn ignored(status: &[u8]) -> Option<DiscardLoss> {
    let paths = nul_separated(status)
        .filter_map(|entry| entry.strip_prefix(IGNORED))
        .map(|path| path.to_str_lossy());
    loss(DiscardLoss::Ignored, paths)
}

/// The `kind` of loss that losing `paths` is, if there are any.
pub(crate) fn loss(
    kind: fn(Vec<String>) -> DiscardLoss,
    paths: impl IntoIterator<Item: ToString>,
) -> Option<DiscardLoss> {
    let paths: Vec<String> = paths.into_iter().map(|path| path.to_string()).collect();
    (!paths.is_empty()).then(|| kind(paths))
}

/// Whether `path` is a git dir itself, such as a bare repository.
pub(crate) fn is_git_dir(path: &Path) -> bool {
    path.join("HEAD").is_file() && path.join("objects").is_dir() && path.join("refs").is_dir()
}

/// The first thing found at `path` that isn't `deleted`, or an empty directory.
fn left_at(path: &Path, deleted: &impl Fn(&Path) -> bool) -> Result<Option<PathBuf>> {
    if deleted(path) || !exists(path) {
        return Ok(None);
    }
    if !is_directory(path) {
        return Ok(Some(path.to_owned()));
    }
    for entry in std::fs::read_dir(path)? {
        if let Some(left) = left_at(&entry?.path(), deleted)? {
            return Ok(Some(left));
        }
    }
    Ok(None)
}

/// `path` with its accents composed.
pub(crate) fn composed(path: &BStr) -> BString {
    gix::utils::str::precompose_bstr(path.into()).into_owned()
}

/// What has git, run with `args`, look for `paths` as they are spelled where it `composes` the
/// accents of its arguments, or it wouldn't find a file committed with decomposed ones. Untracked
/// files are left to it, as it lists them by their composed names.
pub(crate) fn as_spelled(
    args: &[impl AsRef<OsStr>],
    paths: &[impl AsRef<Path>],
    composes: bool,
) -> &'static [&'static str] {
    let is_decomposed = |path: &Path| {
        let path = path.as_os_str().as_encoded_bytes().as_bstr();
        !path.is_ascii() && composed(path) != path
    };
    if composes
        && !args.iter().any(|arg| arg.as_ref() == "--others")
        && paths.iter().any(|path| is_decomposed(path.as_ref()))
    {
        &["-c", "core.precomposeUnicode=false"]
    } else {
        &[]
    }
}

pub(crate) fn nul_separated(output: &[u8]) -> impl Iterator<Item = &[u8]> {
    output
        .split(|byte| *byte == 0)
        .filter(|entry| !entry.is_empty())
}

/// Whether there is anything at `path`, be it a link to nothing.
pub(crate) fn exists(path: &Path) -> bool {
    path.symlink_metadata().is_ok()
}

/// Whether `path` is a directory itself, rather than a link to one.
pub(crate) fn is_directory(path: &Path) -> bool {
    path.symlink_metadata().is_ok_and(|found| found.is_dir())
}

/// Deletes the directories above `path` that are empty, up to and including `within`.
fn remove_empty_parents(path: &Path, within: &Path) -> Result<()> {
    let mut dir: Option<PathBuf> = path.parent().map(Path::to_path_buf);
    while let Some(current) = dir {
        if !current.starts_with(within) || !current.is_dir() {
            break;
        }
        if std::fs::read_dir(&current)?.next().is_some() {
            break;
        }
        std::fs::remove_dir(&current)
            .with_context(|| format!("couldn't delete {}", current.display()))?;
        dir = current.parent().map(Path::to_path_buf);
    }
    Ok(())
}

#[cfg(test)]
mod tests;
