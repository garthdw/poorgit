//! Discarding changes in the working tree, as lazygit's files panel does.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::{OsStr, OsString};
use std::io::Write as _;
use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result, bail};
use gix::bstr::{BStr, BString, ByteSlice as _};
use gix::index::entry::{Flags, Stage};

use crate::{
    File, GitCommand, Operation, PATHS_SIZE_LIMIT, Repo, repository_in, size_in_arguments,
};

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
            let included = self.reading(&check).stdout_given(&absent.join("\0"))?;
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
        self.git_on_paths(self.writing(&["reset", "--"]), &plan.reset)?;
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
        self.git_on_paths(self.writing(&["checkout", "--"]), &plan.restore)?;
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
        self.writing(&args).stdout_given(patch)?;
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
            repository_in(worktree).with_context(|| format!("couldn't check {path}"))?;
        if git_dir != common_dir {
            self.find_prunable_losses(&git_dir, &path, losses)?;
        }
        let changes = GitCommand::reading_repository(worktree, CHANGES.map(OsStr::new))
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
            GitCommand::writing(&submodule, ["stash", "--include-untracked"]).run()?;
        }
        if !self.modes_in_head(&[path])?.is_empty() {
            self.git_on_paths(self.writing(&["reset", "--"]), &[path])?;
        }
        self.git_on_paths(
            self.writing(&["submodule", "update", "--init", "--force", "--"]),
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
mod tests {
    use super::*;
    use crate::test_support::{check_each, git, more_paths_than_one_command_takes, seed_repo};
    use pretty_assertions::assert_eq;

    /// A repository with `kept`, `changed` and `staged` committed, then `changed` changed,
    /// `staged` changed and staged then changed again, `added` staged, `dir/new` untracked, and
    /// `renamed` a staged rename of `moved`.
    fn changed() -> Result<(tempfile::TempDir, Repo)> {
        let dir = tempfile::tempdir()?;
        let path = dir.path();
        git(path, &["init", "-q", "-b", "main"])?;
        for name in ["kept", "changed", "staged", "moved"] {
            std::fs::write(path.join(name), format!("{name}\n"))?;
        }
        git(path, &["add", "."])?;
        git(path, &["commit", "-q", "-m", "base"])?;
        std::fs::write(path.join("changed"), "changed again\n")?;
        std::fs::write(path.join("staged"), "staged again\n")?;
        git(path, &["add", "staged"])?;
        std::fs::write(path.join("staged"), "and again\n")?;
        std::fs::write(path.join("added"), "added\n")?;
        git(path, &["add", "added"])?;
        std::fs::create_dir(path.join("dir"))?;
        std::fs::write(path.join("dir/new"), "new\n")?;
        git(path, &["mv", "moved", "renamed"])?;
        let repo = Repo::open(path)?;
        Ok((dir, repo))
    }

    fn statuses(repo: &Repo) -> Result<Vec<String>> {
        Ok(repo
            .status(50)?
            .into_iter()
            .map(|file| format!("{} {}", file.short_status.to_str_lossy(), file.path))
            .collect())
    }

    #[test]
    fn discards_every_change() -> Result<()> {
        let (dir, repo) = changed()?;
        let files = repo.status(50)?;
        discard(&repo, Discards::All, &files, &["dir"])?;
        assert_eq!(statuses(&repo)?, Vec::<String>::new());
        assert_eq!(
            std::fs::read_to_string(dir.path().join("moved"))?,
            "moved\n"
        );
        assert!(!dir.path().join("dir").exists(), "left empty, it goes");
        Ok(())
    }

    #[test]
    fn discards_more_files_than_one_command_takes() -> Result<()> {
        let (dir, repo) = repo_after("true")?;
        let files: Vec<PathBuf> = more_paths_than_one_command_takes()
            .iter()
            .map(|file| dir.path().join(file))
            .collect();
        std::fs::create_dir_all(files[0].parent().context("no directory")?)?;
        let write = |content: &str| {
            files
                .iter()
                .try_for_each(|file| std::fs::write(file, content))
        };
        write("committed")?;
        git(dir.path(), &["add", "."])?;
        git(dir.path(), &["commit", "-q", "-m", "many"])?;
        write("staged")?;
        git(dir.path(), &["add", "."])?;
        discard(&repo, Discards::All, &repo.status(50)?, &[])?;
        assert_eq!(statuses(&repo)?, Vec::<String>::new());
        Ok(())
    }

    #[test]
    fn discards_only_unstaged_changes() -> Result<()> {
        let (dir, repo) = changed()?;
        let files = repo.status(50)?;
        discard(&repo, Discards::Unstaged, &files, &[])?;
        assert_eq!(statuses(&repo)?, ["A  added", "R  renamed", "M  staged"]);
        assert_eq!(
            std::fs::read_to_string(dir.path().join("staged"))?,
            "staged again\n"
        );
        assert!(
            dir.path().join("dir").is_dir(),
            "outside what was discarded, it stays"
        );
        Ok(())
    }

    /// A repository with `old`, `x`, `y`, `[id].ts` and `i.ts` committed, changed by `script`, a
    /// shell script.
    fn repo_after(script: &str) -> Result<(tempfile::TempDir, Repo)> {
        repo_stored_in("files", script)
    }

    fn init_base(path: &Path, ref_format: &str) -> Result<()> {
        let ref_format = format!("--ref-format={ref_format}");
        git(path, &["init", "-q", "-b", "main", &ref_format])?;
        for name in FILES {
            std::fs::write(path.join(name), format!("{name}\none\ntwo\nthree\n"))?;
        }
        git(path, &["add", "."])?;
        git(path, &["commit", "-q", "-m", "base"])?;
        Ok(())
    }

    fn run_script(path: &Path, script: &str) -> Result<()> {
        std::process::Command::new("sh")
            .args(["-c", script])
            .current_dir(path)
            .envs(crate::test_support::ISOLATED)
            .output()?;
        Ok(())
    }

    /// A `repo_after` with its refs in `ref_format`, which decides what reads its status.
    fn repo_stored_in(ref_format: &str, script: &str) -> Result<(tempfile::TempDir, Repo)> {
        let key = format!("discard:{ref_format}");
        let dir = seed_repo(&key, |path| init_base(path, ref_format))?;
        let path = dir.path();
        run_script(path, script)?;
        let repo = Repo::open(path)?;
        Ok((dir, repo))
    }

    fn discard(
        repo: &Repo,
        discards: Discards,
        files: &[File],
        directories: &[&str],
    ) -> Result<()> {
        let directories: Vec<BString> = directories.iter().map(|path| (*path).into()).collect();
        let plan = repo.plan_discard(discards, files, &directories)?;
        repo.carry_out(&plan)
    }

    /// Why discarding `files` is refused, having checked that it leaves everything as it was.
    fn refusal(repo: &Repo, discards: Discards, files: &[File]) -> Result<String> {
        let before = contents(repo)?;
        let refused = discard(repo, discards, files, &[]);
        assert_eq!(contents(repo)?, before, "{refused:?}");
        let error = refused.err().context("it was discarded")?;
        Ok(format!("{error:#}"))
    }

    /// The index, and a sum of the whole working tree.
    fn contents(repo: &Repo) -> Result<String> {
        let script = "git ls-files --stage && tar -cf - --exclude ./.git . | cksum";
        let output = std::process::Command::new("sh")
            .args(["-c", script])
            .current_dir(&repo.workdir)
            .output()?;
        Ok(String::from_utf8(crate::check_output(&[script], output)?)?)
    }

    fn files_at(repo: &Repo, paths: &[&str]) -> Result<Vec<File>> {
        let files = repo.status(50)?;
        Ok(files
            .into_iter()
            .filter(|file| paths.iter().any(|path| file.path == path.as_bytes()))
            .collect())
    }

    fn read(dir: &tempfile::TempDir, path: &str) -> Result<String> {
        Ok(std::fs::read_to_string(dir.path().join(path))?)
    }

    #[test]
    fn leaves_a_new_file_where_a_discarded_one_was() -> Result<()> {
        for (script, chosen) in [
            ("git mv old new; echo mine > old", "new"),
            ("git rm -q old; echo mine > old", "old"),
        ] {
            let (dir, repo) = repo_after(script)?;
            let files: Vec<File> = files_at(&repo, &[chosen])?
                .into_iter()
                .filter(|file| !file.is_untracked())
                .collect();
            discard(&repo, Discards::All, &files, &[])?;
            assert_eq!(read(&dir, "old")?, "mine\n");
            assert_eq!(statuses(&repo)?, [" M old"]);
        }
        Ok(())
    }

    #[test]
    fn leaves_what_replaced_a_new_file() -> Result<()> {
        for script in [
            "echo 1 > n; git add n; rm n; mkdir n; echo mine > n/mine",
            "git mv old n; rm n; mkdir n; echo mine > n/mine",
        ] {
            let (dir, repo) = repo_after(script)?;
            discard(&repo, Discards::All, &files_at(&repo, &["n"])?, &[])?;
            assert_eq!(read(&dir, "n/mine")?, "mine\n");
            assert_eq!(statuses(&repo)?, ["?? n/mine"]);
        }
        Ok(())
    }

    #[test]
    fn restores_a_file_moved_into_a_directory_of_its_name() -> Result<()> {
        let (dir, repo) = repo_after("git mv old tmp; mkdir old; git mv tmp old/x")?;
        discard(&repo, Discards::All, &repo.status(50)?, &[])?;
        assert_eq!(statuses(&repo)?, Vec::<String>::new());
        assert!(read(&dir, "old")?.starts_with("old\n"));
        Ok(())
    }

    #[test]
    fn refuses_to_restore_over_what_took_a_files_place() -> Result<()> {
        let replaced = "echo 2 >> y; git add y; echo 1 > new; ";
        for (script, chosen, kept) in [
            (
                "rm x; mkdir -p x/sub; echo mine > x/sub/mine",
                "x",
                "x/sub/mine",
            ),
            (
                "rm x; mkdir x; git init -q x; git -C x commit -q --allow-empty -m 1",
                "x",
                "x/.git/HEAD",
            ),
            (
                "mkdir d; echo 1 > d/f; git add d; git commit -qm d -- d; rm -r d; echo mine > d",
                "d/f",
                "d",
            ),
        ] {
            let (dir, repo) = repo_after(&format!("{script}; {replaced}"))?;
            let before = statuses(&repo)?;
            let mut files = files_at(&repo, &[chosen, "y", "new"])?;
            files.retain(|file| !file.is_untracked() || file.path == "new");
            assert_eq!(files.len(), 3, "{before:?}");
            for discards in [Discards::All, Discards::Unstaged] {
                refusal(&repo, discards, &files).context(script)?;
                assert_eq!(statuses(&repo)?, before, "nothing is discarded");
                assert!(dir.path().join(kept).exists());
            }
        }
        Ok(())
    }

    #[test]
    fn refuses_to_unstage_what_took_a_files_place() -> Result<()> {
        for (script, chosen) in [
            (
                "git rm -q x; mkdir x; echo 1 > x/mine; git add x; echo 2 > x/mine",
                "x",
            ),
            (
                "mkdir d; echo 1 > d/f; git add d; git commit -qm d; git rm -qr d; echo mine > d; \
                 git add d; echo 2 > d",
                "d/f",
            ),
        ] {
            let (_dir, repo) = repo_after(script)?;
            let before = statuses(&repo)?;
            let files = files_at(&repo, &[chosen])?;
            assert_eq!(files.len(), 1, "{before:?}");
            refusal(&repo, Discards::All, &files)?;
            assert_eq!(statuses(&repo)?, before);
            discard(&repo, Discards::All, &repo.status(50)?, &[])?;
            assert_eq!(statuses(&repo)?, Vec::<String>::new());
        }
        Ok(())
    }

    #[test]
    fn restores_a_file_whose_replacement_is_discarded_too() -> Result<()> {
        for script in [
            "rm x; mkdir -p x/sub; echo mine > x/sub/mine",
            "mkdir d; echo 1 > d/f; git add d; git commit -qm d; rm -r d; echo mine > d",
        ] {
            for discards in [Discards::All, Discards::Unstaged] {
                let (_dir, repo) = repo_after(script)?;
                discard(&repo, discards, &repo.status(50)?, &[])?;
                assert_eq!(statuses(&repo)?, Vec::<String>::new(), "{script}");
            }
        }
        Ok(())
    }

    #[test]
    fn discards_new_files_however_they_are_new() -> Result<()> {
        let (dir, repo) = repo_after(
            "echo 1 > gone; git add gone; rm gone; echo 1 > intended; git add -N intended; \
             mkdir -p target; echo 1 > target/kept; ln -s target link; echo 2 >> x; \
             git rm -q --cached y; git add -N y",
        )?;
        let files = files_at(&repo, &["gone", "intended", "link", "x", "y"])?;
        assert_eq!(files.len(), 5);
        discard(&repo, Discards::All, &files, &[])?;
        assert_eq!(statuses(&repo)?, ["?? target/kept"]);
        assert!(!dir.path().join("intended").exists());
        assert!(dir.path().join("y").exists(), "HEAD has it");
        Ok(())
    }

    #[test]
    fn deletes_the_directories_discarding_empties() -> Result<()> {
        let (dir, repo) = repo_after("mkdir -p a/b c; echo 1 > a/b/new; echo 1 > c/new")?;
        discard(
            &repo,
            Discards::All,
            &files_at(&repo, &["a/b/new"])?,
            &["a/b"],
        )?;
        assert!(dir.path().join("a").exists());
        discard(&repo, Discards::All, &repo.status(50)?, &["."])?;
        assert!(!dir.path().join("c").exists());
        Ok(())
    }

    #[test]
    fn discards_unstaged_changes_beside_a_staged_deletion() -> Result<()> {
        let (_dir, repo) =
            repo_after("git rm -q y; echo 2 >> x; echo 1 > new; echo 1 > add; git add -N add")?;
        discard(&repo, Discards::Unstaged, &repo.status(50)?, &[])?;
        assert_eq!(statuses(&repo)?, ["D  y"]);
        Ok(())
    }

    /// Every status git gives a file that isn't conflicted, what makes it, and what is left of it
    /// once its unstaged changes are discarded.
    const STATUSES: &[(&[&str], &str, &[&str])] = &[
        (&[" M x"], "echo 2 >> x", &[]),
        (&[" T x"], "ln -sf y x", &[]),
        (&[" D x"], "rm x", &[]),
        (&[" A n"], "echo 1 > n; git add -N n", &[]),
        (&["?? n"], "echo 1 > n", &[]),
        (&["M  x"], "echo 2 >> x; git add x", &["M  x"]),
        (&["MM x"], "echo 2 >> x; git add x; echo 3 >> x", &["M  x"]),
        (&["MT x"], "echo 2 >> x; git add x; ln -sf y x", &["M  x"]),
        (&["MD x"], "echo 2 >> x; git add x; rm x", &["M  x"]),
        (&["T  x"], "ln -sf y x; git add x", &["T  x"]),
        (&["TM x"], "ln -sf y x; git add x; ln -sf i.ts x", &["T  x"]),
        (
            &["TT x"],
            "ln -sf y x; git add x; rm x; echo 2 > x",
            &["T  x"],
        ),
        (&["TD x"], "ln -sf y x; git add x; rm x", &["T  x"]),
        (&["A  n"], "echo 1 > n; git add n", &["A  n"]),
        (&["AM n"], "echo 1 > n; git add n; echo 2 >> n", &["A  n"]),
        (&["AT n"], "echo 1 > n; git add n; ln -sf y n", &["A  n"]),
        (&["AD n"], "echo 1 > n; git add n; rm n", &["A  n"]),
        (&["D  x"], "git rm -q x", &["D  x"]),
        (
            &["D  x", "?? x"],
            "git rm -q --cached x; echo 2 >> x",
            &["D  x"],
        ),
        (&["DA x"], "git rm -q --cached x; git add -N x", &["D  x"]),
        (&["R  n"], "git mv old n", &["R  n"]),
        (&["RM n"], "git mv old n; echo 2 >> n", &["R  n"]),
        (&["RT n"], "git mv old n; ln -sf y n", &["R  n"]),
        (&["RD n"], "git mv old n; rm n", &["R  n"]),
        (&["R  n", "?? old"], "git mv old n; echo 1 > old", &["R  n"]),
        // git finds a rename between the index and the working tree in each of these.
        (&[" A n", " D old"], "mv old n; git add -N n", &[]),
        (
            &[" D old", "DA x"],
            "git rm -q x; mv old x; git add -N x",
            &["D  x"],
        ),
        (
            &["RD m", " A n"],
            "git mv old m; mv m n; git add -N n",
            &["R  m"],
        ),
    ];

    /// As `STATUSES`, but with a copy, which is an added file.
    const COPIED: &[(&[&str], &str, &[&str])] = &[(
        &["A  n", "M  x"],
        "git config status.renames copies; cp x n; echo 2 >> x; git add .",
        &["A  n", "M  x"],
    )];

    /// The files that `repo_stored_in` commits.
    const FILES: [&str; 5] = ["old", "x", "y", "[id].ts", "i.ts"];

    /// A repository with a directory for each of `scripts`, where it has run beside `FILES` and
    /// what `before` makes, both committed. For cases that leave each other alone, as making a
    /// repository for each takes longer than all else.
    fn repo_with_each(
        ref_format: &str,
        before: &str,
        scripts: &[&str],
    ) -> Result<(tempfile::TempDir, Repo)> {
        let dir = tempfile::tempdir()?;
        let path = dir.path();
        let ref_format = format!("--ref-format={ref_format}");
        git(path, &["init", "-q", "-b", "main", &ref_format])?;
        let in_each = |script: &dyn Fn(usize) -> String| -> Result<()> {
            let scripts: Vec<String> = (0..scripts.len())
                .map(|index| format!("(cd {index}; {})", script(index)))
                .collect();
            std::process::Command::new("sh")
                .args(["-c", &scripts.join("\n")])
                .current_dir(path)
                .envs(crate::test_support::ISOLATED)
                .output()?;
            Ok(())
        };
        for index in 0..scripts.len() {
            std::fs::create_dir(path.join(index.to_string()))?;
            for name in FILES {
                // Unlike those of the other directories, or git would find renames between them.
                let content = format!("{index} {name}\n").repeat(4);
                std::fs::write(path.join(format!("{index}/{name}")), content)?;
            }
        }
        in_each(&|_| before.to_owned())?;
        git(path, &["add", "."])?;
        git(path, &["commit", "-q", "-m", "base"])?;
        in_each(&|index| scripts[index].to_owned())?;
        let repo = Repo::open(path)?;
        Ok((dir, repo))
    }

    /// The `statuses` in each directory of a `repo_with_each`, without its name.
    fn statuses_in_each(repo: &Repo, directories: usize) -> Result<Vec<Vec<String>>> {
        let mut each = vec![Vec::new(); directories];
        for file in repo.status(50)? {
            let path = file.path.to_str_lossy();
            let (directory, path) = path.split_once('/').context("outside the directories")?;
            each.get_mut(directory.parse::<usize>()?)
                .context("no such directory")?
                .push(format!("{} {path}", file.short_status.to_str_lossy()));
        }
        Ok(each)
    }

    fn files_in_each(repo: &Repo, directories: usize) -> Result<Vec<Vec<File>>> {
        let files = repo.status(50)?;
        Ok((0..directories)
            .map(|directory| {
                let prefix = format!("{directory}/");
                let within = files
                    .iter()
                    .filter(|file| file.path.starts_with_str(&prefix));
                within.cloned().collect()
            })
            .collect())
    }

    fn discard_every_kind_of_change(ref_format: &str) -> Result<()> {
        for cases in [STATUSES, COPIED] {
            let scripts: Vec<&str> = cases.iter().map(|(_, script, _)| *script).collect();
            let before: Vec<&[&str]> = cases.iter().map(|(before, _, _)| *before).collect();
            let left: Vec<&[&str]> = cases.iter().map(|(_, _, left)| *left).collect();
            for (discards, left) in [
                (Discards::Unstaged, left),
                (Discards::All, vec![&[][..]; cases.len()]),
            ] {
                let (_dir, repo) = repo_with_each(ref_format, "true", &scripts)?;
                assert_eq!(statuses_in_each(&repo, cases.len())?, before);
                for (files, script) in files_in_each(&repo, cases.len())?.iter().zip(&scripts) {
                    discard(&repo, discards, files, &[]).context(script.to_string())?;
                }
                assert_eq!(statuses_in_each(&repo, cases.len())?, left, "{discards:?}");
            }
        }

        for hide in ["skip-worktree", "assume-unchanged"] {
            let hidden = format!(
                "echo 2 >> x; git add x; git update-index --{hide} x; echo 3 >> x; echo 2 >> y"
            );
            let (dir, repo) = repo_stored_in(ref_format, &hidden)?;
            let files = repo.status(50)?;
            assert_eq!(statuses(&repo)?, ["M  x", " M y"], "{hide}");
            assert!(refusal(&repo, Discards::All, &files)?.contains(hide));
            assert_eq!(statuses(&repo)?, ["M  x", " M y"], "{hide}");
            assert!(read(&dir, "x")?.ends_with("2\n3\n"), "{hide}");
        }
        Ok(())
    }

    #[test]
    fn discards_every_kind_of_change_gix_finds() -> Result<()> {
        discard_every_kind_of_change("files")
    }

    #[test]
    fn discards_every_kind_of_change_git_finds() -> Result<()> {
        discard_every_kind_of_change("reftable")
    }

    const THEIRS: &str = "\
        git checkout -qb theirs; echo a > added; git mv old renamed-a; echo q >> x; git rm -q y; \
        echo q >> i.ts; git add .; git commit -qm theirs; ";

    const COMMITTED: &str = "\
        git checkout -q main; echo m > added; git mv old renamed-b; git rm -q x; echo r >> y; \
        echo r >> i.ts; git add .; git commit -qm ours; ";

    /// The same changes as `COMMITTED`, to a `HEAD` that only has the files they delete.
    const STAGED: &str = "\
        git checkout -q main; echo r > renamed-a; git rm -q y i.ts; git add .; git commit -qm ours; \
        git rm -q renamed-a x; git checkout -q HEAD~ -- y i.ts; git mv old renamed-b; \
        echo m > added; echo r >> y; echo r >> i.ts; git add .; ";

    const STASH: &str = "git reset -q --soft HEAD~; git stash -q; ";

    fn discard_every_kind_of_conflict(ref_format: &str) -> Result<()> {
        let conflicts = [
            "AA added",
            "UU i.ts",
            "DD old",
            "UA renamed-a",
            "AU renamed-b",
            "DU x",
            "UD y",
        ];
        let scripts = [
            format!("{THEIRS}{COMMITTED}git merge theirs"),
            format!("{THEIRS}{COMMITTED}git cherry-pick -n theirs"),
            format!("{THEIRS}{STAGED}git cherry-pick -n theirs"),
            format!("{THEIRS}{STASH}{COMMITTED}git stash pop"),
            format!("{THEIRS}{STASH}{STAGED}git stash pop"),
        ];
        check_each(scripts, |script| {
            let conflict_repo = || -> Result<(tempfile::TempDir, Repo)> {
                let key = format!("discard:conflict:{ref_format}:{script}");
                let dir = seed_repo(&key, |path| {
                    init_base(path, ref_format)?;
                    run_script(path, &script)
                })?;
                let repo = Repo::open(dir.path())?;
                Ok((dir, repo))
            };
            let (_dir, repo) = conflict_repo()?;
            std::fs::write(repo.workdir.join("new"), "new\n")?;
            let mut left = statuses(&repo)?;
            assert_eq!(left, [&conflicts[..], &["?? new"]].concat(), "{script}");
            let files = repo.status(50)?;
            refusal(&repo, Discards::Unstaged, &files)?;
            for conflict in conflicts {
                let (_, path) = conflict.split_at(3);
                std::fs::write(repo.workdir.join(path), "edited\n")?;
                discard(&repo, Discards::All, &files_at(&repo, &[path])?, &[])?;
                left.retain(|status| status != conflict);
                assert_eq!(statuses(&repo)?, left, "{conflict}, {script}");
            }

            let (_dir, repo) = conflict_repo()?;
            discard(&repo, Discards::All, &repo.status(50)?, &[])?;
            assert_eq!(statuses(&repo)?, Vec::<String>::new(), "{script}");
            Ok(())
        })
    }

    #[test]
    fn discards_every_kind_of_conflict_gix_finds() -> Result<()> {
        discard_every_kind_of_conflict("files")
    }

    #[test]
    fn discards_every_kind_of_conflict_git_finds() -> Result<()> {
        discard_every_kind_of_conflict("reftable")
    }

    const DIRECTORY: &str = "mkdir d; seq 9 > d/f; git add d; git commit -qm d; ";

    /// A file committed with the accent of its `é` as a character of its own, as Linux may have
    /// it, where git on macOS gives an accented name as one.
    const DECOMPOSED: &str = "\
        N=$(printf 'e\\314\\201'); raw() { git -c core.precomposeunicode=false \"$@\"; }; \
        git config core.precomposeunicode true; seq 9 > $N; raw add .; git commit -qm n; ";

    #[test]
    fn discards_names_with_decomposed_accents() -> Result<()> {
        if !poorgit_platform::git::CAN_COMPOSE_ACCENTS {
            return Ok(());
        }
        let conflict = "git checkout -qb theirs; echo 1 >> $N; git commit -qam 1; \
                        git checkout -q main; echo 2 >> $N; git commit -qam 2; git merge theirs";
        // With what is left where only the unstaged changes are discarded, unless that is refused.
        let cases = [
            ("echo 1 >> $N", Some("")),
            ("rm $N", Some("")),
            ("echo 1 >> $N; raw add -u", Some("M  e\u{301}")),
            ("raw rm -q $N", Some("D  e\u{301}")),
            ("raw rm -q --cached $N", Some("D  e\u{301}")),
            ("raw mv $N z", Some("R  z")),
            ("raw mv x a$N; raw add .", Some("R  ae\u{301}")),
            (conflict, None),
        ];
        check_each(cases, |(changed, left)| {
            for ref_format in ["files", "reftable"] {
                let script = format!("{DECOMPOSED}{changed}; echo 2 >> y");
                let (_dir, repo) = repo_stored_in(ref_format, &script)?;
                let files = repo.status(50)?;
                if let Some(left) = left {
                    discard(&repo, Discards::Unstaged, &files, &[])?;
                    assert_eq!(statuses(&repo)?.join(""), left, "{script}");
                } else {
                    refusal(&repo, Discards::Unstaged, &files).context(script.clone())?;
                }
                discard(&repo, Discards::All, &repo.status(50)?, &[])?;
                assert_eq!(statuses(&repo)?, [""; 0], "{script}");
            }
            Ok(())
        })
    }

    #[test]
    fn deletes_no_tracked_files_for_how_their_directorys_accents_are_encoded() -> Result<()> {
        if !poorgit_platform::git::CAN_COMPOSE_ACCENTS {
            return Ok(());
        }
        let directory = "raw rm -qr $N; mkdir $N; seq 9 > $N/f; raw add .; git commit -qm d; \
                         git config status.showUntrackedFiles normal; ";
        for changed in ["true", "echo 1 >> $N/f", "git init -q $N/nested"] {
            for ref_format in ["files", "reftable"] {
                let script = format!("{DECOMPOSED}{directory}{changed}");
                let (dir, repo) = repo_stored_in(ref_format, &script)?;
                let (untracked, tracked): (Vec<File>, Vec<File>) =
                    repo.status(50)?.into_iter().partition(File::is_untracked);
                assert_eq!(untracked.len(), 1, "{script}");
                if untracked[0].path == "\u{e9}" {
                    refusal(&repo, Discards::All, &untracked).context(script.clone())?;
                } else {
                    discard(&repo, Discards::All, &untracked, &[])?;
                }
                assert!(dir.path().join("e\u{301}/f").exists(), "{script}");
                discard(&repo, Discards::All, &tracked, &[])?;
                assert!(repo.status(50)?.iter().all(File::is_untracked), "{script}");
            }
        }
        Ok(())
    }

    #[test]
    fn resets_a_submodule_whose_name_has_decomposed_accents() -> Result<()> {
        if !poorgit_platform::git::CAN_COMPOSE_ACCENTS {
            return Ok(());
        }
        let (dir, repo) = repo_after(
            "N=$(printf 'e\\314\\201'); git config core.precomposeunicode false; \
             git -c protocol.file.allow=always submodule --quiet add \"$PWD\" $N; \
             git commit -qm sub; git config core.precomposeunicode true; echo 2 >> $N/x",
        )?;
        assert_eq!(statuses(&repo)?, [" M e\u{301}"]);
        repo.reset_submodule("e\u{301}".into())?;
        assert_eq!(statuses(&repo)?, [""; 0]);
        let stash = git(&dir.path().join("e\u{301}"), &["stash", "list"])?;
        assert_eq!(stash.lines().count(), 1);
        Ok(())
    }

    #[test]
    fn discards_a_repository_in_place_of_an_accented_file() -> Result<()> {
        if !poorgit_platform::git::CAN_COMPOSE_ACCENTS {
            return Ok(());
        }
        for committed in [
            "N=$(printf '\\303\\251'); seq 9 > $N; git add .; git commit -qm n; ",
            DECOMPOSED,
        ] {
            let (dir, repo) = repo_after(&format!(
                "{committed} rm $N; git init -q $N; git -C $N commit -q --allow-empty -m 1"
            ))?;
            let mut files = repo.status(50)?;
            files.retain(File::is_untracked);
            assert_eq!(files.len(), 1);
            discard(&repo, Discards::All, &files, &[])?;
            assert!(!dir.path().join("\u{e9}").exists());
        }
        Ok(())
    }

    #[test]
    fn discards_outside_a_sparse_checkout() -> Result<()> {
        let sparse = "mkdir in out; seq 3 > in/a; seq 3 > out/b; seq 3 > out/c; git add .; \
                      git commit -qm sparse; git sparse-checkout set in; mkdir -p out; ";
        let cases = [
            ("echo 1 > out/n; git add --sparse out/n", "A  out/n"),
            (
                "echo 1 > out/n; git add --sparse out/n; rm out/n",
                "A  out/n",
            ),
            ("echo 1 > out/n", ""),
            ("git rm -q --sparse --cached out/b", "D  out/b"),
            ("echo 1 > out/c; git add --sparse out/c", "M  out/c"),
            (
                "echo 1 > out/c; git update-index --no-skip-worktree out/c",
                "",
            ),
        ];
        check_each(cases, |(changed, left)| {
            for ref_format in ["files", "reftable"] {
                let script = format!("{sparse}{changed}; echo 2 >> x");
                let (dir, repo) = repo_stored_in(ref_format, &script)?;
                discard(&repo, Discards::Unstaged, &repo.status(50)?, &[])?;
                assert_eq!(statuses(&repo)?.concat(), left, "{script}");
                discard(&repo, Discards::All, &repo.status(50)?, &[])?;
                assert_eq!(statuses(&repo)?, Vec::<String>::new(), "{script}");
                let skipped = repo.reading(&["ls-files", "-t", "out/b"]).stdout()?;
                assert_eq!(skipped.as_bstr(), "S out/b\n", "{script}");
                assert!(!dir.path().join("out/b").exists(), "{script}");
            }
            Ok(())
        })
    }

    #[test]
    fn discards_a_new_submodule_beside_an_edited_gitmodules() -> Result<()> {
        let (_dir, repo) = repo_after(&format!(
            "{ADD_SUBMODULE} git commit -qm lib; git -c protocol.file.allow=always submodule \
             --quiet add \"$PWD\" new; git reset -q .gitmodules"
        ))?;
        assert_eq!(statuses(&repo)?, [" M .gitmodules", "A  new"]);
        discard(&repo, Discards::All, &files_at(&repo, &["new"])?, &[])?;
        assert_eq!(statuses(&repo)?, [" M .gitmodules"]);
        Ok(())
    }

    #[test]
    fn discards_only_the_file_that_replaced_a_directory() -> Result<()> {
        let scripts = [
            "git rm -qr d; echo 1 > d; git add d",
            "git rm -qr d; echo 1 > d; git add d; echo 2 >> d",
            "git rm -qr d; echo 1 > d; git add d; rm d",
            "git rm -qr d; git mv x d",
        ];
        for ref_format in ["files", "reftable"] {
            for (name, left) in [(Some("d"), &["D  d/f", "D  d/g"][..]), (None, &[])] {
                let before = "mkdir d; echo f > d/f; echo g > d/g";
                let (_dir, repo) = repo_with_each(ref_format, before, &scripts)?;
                for (directory, files) in files_in_each(&repo, scripts.len())?.iter().enumerate() {
                    let mut files = files.clone();
                    if let Some(name) = name {
                        files.retain(|file| file.path == format!("{directory}/{name}"));
                    }
                    discard(&repo, Discards::All, &files, &[])?;
                }
                assert_eq!(statuses_in_each(&repo, scripts.len())?, [left; 4]);
            }
        }
        Ok(())
    }

    #[test]
    fn restores_nothing_in_place_of_a_link_to_a_directory() -> Result<()> {
        let (dir, repo) = repo_after(&format!("{DIRECTORY} git mv d e; ln -s e d"))?;
        discard(&repo, Discards::All, &files_at(&repo, &["e/f"])?, &[])?;
        assert_eq!(statuses(&repo)?, [" D d/f", "?? d"]);
        assert!(dir.path().join("d").is_symlink());

        for in_its_place in ["mkdir e; ln -s e d", "mkdir e; echo mine > e/f; ln -s e d"] {
            let (_dir, repo) = repo_after(&format!("{DIRECTORY} rm -r d; {in_its_place}"))?;
            for discards in [Discards::All, Discards::Unstaged] {
                let files = files_at(&repo, &["d/f"])?;
                assert_eq!(files.len(), 1);
                refusal(&repo, discards, &files)?;
            }
            discard(&repo, Discards::All, &repo.status(50)?, &[])?;
            assert_eq!(statuses(&repo)?, Vec::<String>::new());
        }
        Ok(())
    }

    #[test]
    fn restores_only_what_is_still_there_to_restore() -> Result<()> {
        for (script, status) in [
            ("git rm -q y", "D  y"),
            ("echo 2 >> y; git add y", "M  y"),
            ("echo 2 >> y", " M y"),
        ] {
            let (dir, repo) = repo_after(&format!("{script}; echo 1 > new"))?;
            let files = repo.status(50)?;
            assert_eq!(statuses(&repo)?, [status, "?? new"]);
            git(dir.path(), &["rm", "-q", "-f", "--ignore-unmatch", "y"])?;
            git(dir.path(), &["commit", "-q", "-m", "removed"])?;
            let discarded = discard(&repo, Discards::All, &files, &[]);
            assert_eq!(discarded.is_ok(), status == "D  y", "{discarded:?}");
        }
        Ok(())
    }

    #[test]
    fn deletes_nothing_through_a_link_to_a_directory() -> Result<()> {
        for discards in [Discards::All, Discards::Unstaged] {
            let (dir, repo) = repo_after("mkdir d; echo 1 > d/new")?;
            let files = repo.status(50)?;
            let path = dir.path();
            std::fs::rename(path.join("d"), path.join("e"))?;
            std::os::unix::fs::symlink("e", path.join("d"))?;
            discard(&repo, discards, &files, &["d"])?;
            assert_eq!(read(&dir, "e/new")?, "1\n");
        }
        Ok(())
    }

    #[test]
    fn restores_files_renamed_to_another_spelling() -> Result<()> {
        for script in [
            "git mv x X",
            "git mv x X; echo 2 >> X",
            "ln -s y link; git add link; git commit -qm link; git mv link LINK",
            "mkdir d; seq 9 > d/f; git add d; git commit -qm d; git mv d e; git mv e D",
        ] {
            let (dir, repo) = repo_after(script)?;
            if !dir.path().join("Y").exists() {
                return Ok(());
            }
            assert_eq!(repo.status(50)?.len(), 1, "{script}");
            discard(&repo, Discards::All, &repo.status(50)?, &[])?;
            assert_eq!(statuses(&repo)?, Vec::<String>::new(), "{script}");
        }
        // `é` as one character in the index, and as two on disk.
        let (_dir, repo) = repo_after("rm x; mkdir x; echo 1 > \"$(printf 'x/e\\314\\201')\"")?;
        discard(&repo, Discards::All, &repo.status(50)?, &[])?;
        assert_eq!(statuses(&repo)?, Vec::<String>::new());
        Ok(())
    }

    /// What discarding everything would lose.
    fn losses(repo: &Repo) -> Result<Vec<DiscardLoss>> {
        let plan = repo.plan_discard(Discards::All, &repo.status(50)?, &[])?;
        Ok(plan.losses)
    }

    /// What discarding everything loses, the repository and `script` as `repo_after` has them.
    fn losses_after(script: &str) -> Result<Vec<DiscardLoss>> {
        let (dir, repo) = repo_after(script)?;
        let losses = losses(&repo)?;
        discard(&repo, Discards::All, &repo.status(50)?, &["."])?;
        assert_eq!(statuses(&repo)?, Vec::<String>::new(), "{script}");
        assert_eq!(read(&dir, "x")?, "x\none\ntwo\nthree\n");
        Ok(losses)
    }

    #[test]
    fn finds_the_histories_a_discard_would_lose() -> Result<()> {
        for (script, lost) in [
            ("git init -q nested; echo 1 > nested/new", &["nested"][..]),
            (
                "mkdir -p in/apart; git init -q in/side; \
                 git init -q --separate-git-dir=in/apart/dir in/apart",
                &["in/apart/dir", "in/side"],
            ),
            (
                "git init -q --separate-git-dir=store nested; git -C nested commit -q \
                 --allow-empty -m only",
                &["store"],
            ),
            ("git clone -q --bare . bare", &["bare"]),
            (
                "git clone -q --bare . all/bare; git -C all/bare worktree add -q ../tree",
                &["all/bare"],
            ),
            (
                "rm x; git init -q x; git -C x commit -q --allow-empty -m 1",
                &["x"],
            ),
        ] {
            let histories: Vec<String> = losses_after(script)?
                .into_iter()
                .filter_map(|loss| match loss {
                    DiscardLoss::History(path) => Some(path),
                    _ => None,
                })
                .collect();
            assert_eq!(histories, lost, "{script}");
        }
        Ok(())
    }

    #[test]
    fn finds_what_is_lost_of_an_untracked_directory_listed_as_a_whole() -> Result<()> {
        let lost = losses_after(
            "git config status.showUntrackedFiles normal; echo .env > .git/info/exclude; \
             mkdir d; echo 1 > d/.env; echo 1 > d/new; \
             mkdir e; echo 1 > e/new",
        )?;
        assert_eq!(lost, [DiscardLoss::Ignored(vec!["d/.env".into()])]);
        let lost = losses_after(
            "git config status.showUntrackedFiles normal; git clone -q --bare . d/bare; \
             echo nested > .git/info/exclude; mkdir e; echo 1 > e/new; git init -q e/nested",
        )?;
        assert!(lost.contains(&DiscardLoss::History("d/bare".into())));
        assert!(lost.contains(&DiscardLoss::History("e/nested".into())));
        Ok(())
    }

    #[test]
    fn deletes_no_directory_that_was_listed_as_a_file() -> Result<()> {
        let (dir, repo) = repo_after("echo 1 > new")?;
        let files = repo.status(50)?;
        std::fs::remove_file(dir.path().join("new"))?;
        std::fs::create_dir(dir.path().join("new"))?;
        std::fs::write(dir.path().join("new/mine"), "mine\n")?;
        assert!(discard(&repo, Discards::All, &files, &[]).is_err());
        assert_eq!(read(&dir, "new/mine")?, "mine\n");
        Ok(())
    }

    /// A linked worktree of another repository, whose git dir is elsewhere.
    const FOREIGN: &str = "git clone -q . .git/other; git -C .git/other worktree add -q --detach \
                           \"$PWD/foreign\"; ";

    #[test]
    fn finds_what_is_lost_of_a_worktree_with_its_git_dir_elsewhere() -> Result<()> {
        let foreign = || "foreign".to_owned();
        let cases = [
            ("", vec![]),
            (
                "git -C foreign checkout -q --orphan empty",
                vec![DiscardLoss::Changes(foreign())],
            ),
            (
                "echo 1 > foreign/new",
                vec![DiscardLoss::Changes(foreign())],
            ),
            (
                "git -C foreign commit -q --allow-empty -m only",
                vec![DiscardLoss::Commits(foreign())],
            ),
            (
                "git -C foreign checkout -q -b topic; git -C foreign commit -q --allow-empty -m 1",
                vec![],
            ),
            (
                "echo .env > .git/other/.git/info/exclude; echo 1 > foreign/.env",
                vec![],
            ),
            (
                "git -C foreign -c protocol.file.allow=always submodule --quiet add \"$PWD\" lib; \
                 git -C foreign checkout -q -b topic; git -C foreign commit -qm lib",
                vec![DiscardLoss::Submodules(foreign())],
            ),
        ];
        check_each(cases, |(script, lost)| {
            assert_eq!(
                losses_after(&format!("{FOREIGN}{script}"))?,
                lost,
                "{script}"
            );
            Ok(())
        })
    }

    #[test]
    fn finds_what_removing_a_worktree_would_lose() -> Result<()> {
        let (dir, repo) = repo_after(
            "git worktree add -q linked; git worktree add -q --detach alone; \
             git -C alone commit -q --allow-empty -m only; echo 1 > alone/new",
        )?;
        let at = |name: &str| repo.workdir.join(name);
        std::fs::write(dir.path().join(".git/info/exclude"), ".env\n")?;
        std::fs::write(at("linked/.env"), "secret\n")?;
        assert_eq!(repo.worktree_losses(&at("linked"))?, []);
        repo.remove_worktree(&at("linked"), &[])?;
        assert!(!at("linked").exists());

        let commits = DiscardLoss::Commits("alone".into());
        assert_eq!(
            repo.worktree_losses(&at("alone"))?,
            [commits.clone(), DiscardLoss::Changes("alone".into())]
        );
        for found_before in [
            &[][..],
            std::slice::from_ref(&commits),
            &[DiscardLoss::Ignored(Vec::new())],
        ] {
            assert!(repo.remove_worktree(&at("alone"), found_before).is_err());
            assert!(at("alone/new").exists(), "made since they were found");
        }
        std::fs::remove_dir_all(at("alone"))?;
        let losses = repo.worktree_losses(&at("alone"))?;
        assert_eq!(losses, [commits]);
        repo.remove_worktree(&at("alone"), &losses)?;
        let worktrees = git(dir.path(), &["worktree", "list"])?;
        assert_eq!(worktrees.lines().count(), 1);
        Ok(())
    }

    #[test]
    fn removes_a_worktree_with_a_submodule_checked_out() -> Result<()> {
        let (dir, repo) = repo_after(&format!(
            "{ADD_SUBMODULE} git commit -qm lib; git worktree add -q linked; \
             git -C lib worktree add -q --detach ../linked/lib"
        ))?;
        let linked = repo.workdir.join("linked");
        assert!(linked.join("lib/x").exists());
        assert_eq!(repo.worktree_losses(&linked)?, []);
        std::fs::write(linked.join("x"), "changed since\n")?;
        assert!(repo.remove_worktree(&linked, &[]).is_err());
        assert_eq!(read(&dir, "linked/x")?, "changed since\n");
        git(&linked, &["checkout", "-q", "x"])?;
        repo.remove_worktree(&linked, &[])?;
        assert!(!linked.exists());
        Ok(())
    }

    #[test]
    fn removes_a_worktree_with_a_colon_in_its_path() -> Result<()> {
        let (_dir, repo) = repo_after("git worktree add -q a:b/linked")?;
        let linked = repo.workdir.join("a:b/linked");
        assert_eq!(repo.worktree_losses(&linked)?, []);
        repo.remove_worktree(&linked, &[])?;
        assert!(!linked.exists());
        Ok(())
    }

    #[test]
    fn keeps_a_removed_submodules_history() -> Result<()> {
        let lost = losses_after(&format!(
            "{ADD_SUBMODULE}; git commit -qm lib; git -C lib commit -q --allow-empty -m only; \
             git rm -q --cached lib .gitmodules; rm .gitmodules; git commit -qm removed",
        ))?;
        assert_eq!(lost, []);
        Ok(())
    }

    #[test]
    fn discards_nothing_when_it_cant_tell_what_would_be_lost() -> Result<()> {
        let (dir, repo) = repo_after(&format!(
            "{FOREIGN} echo 2 >> x; echo 1 > new; \
             echo unreadable > .git/other/.git/worktrees/foreign/index"
        ))?;
        assert!(losses(&repo).is_err());
        assert_eq!(statuses(&repo)?, [" M x", "?? foreign", "?? new"]);
        assert!(dir.path().join("foreign/x").exists());
        Ok(())
    }

    const ADD_SUBMODULE: &str =
        "git -c protocol.file.allow=always submodule --quiet add \"$PWD\" lib; ";

    #[test]
    fn resets_a_submodule_not_checked_out_without_stashing_around_it() -> Result<()> {
        let (dir, repo) = repo_after(&format!(
            "{ADD_SUBMODULE} git commit -qm lib; git submodule --quiet deinit -f lib; echo 2 >> x"
        ))?;
        assert_eq!(std::fs::read_dir(dir.path().join("lib"))?.count(), 0);
        // What git then does of the submodule's URL doesn't matter here.
        drop(repo.reset_submodule(b"lib".as_bstr()));
        assert_eq!(git(dir.path(), &["stash", "list"])?, "");
        assert!(statuses(&repo)?.contains(&" M x".to_owned()));
        Ok(())
    }

    #[test]
    fn resets_a_new_submodule_to_what_is_staged() -> Result<()> {
        let (dir, repo) = repo_after(&format!("{ADD_SUBMODULE} echo 2 >> lib/x"))?;
        assert_eq!(statuses(&repo)?, ["A  .gitmodules", "AM lib"]);
        repo.reset_submodule(b"lib".as_bstr())?;
        assert_eq!(statuses(&repo)?, ["A  .gitmodules", "A  lib"]);
        let stash = git(&dir.path().join("lib"), &["stash", "list"])?;
        assert_eq!(stash.lines().count(), 1);
        Ok(())
    }
}
