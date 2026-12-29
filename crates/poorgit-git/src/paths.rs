//! Finding files in the working tree, and giving their paths to git.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::{OsStr, OsString};
use std::io::Write as _;
use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result};
use gix::bstr::{BStr, BString, ByteSlice as _};

use crate::command::{PATHS_SIZE_LIMIT, size_in_arguments};
use crate::{GitCommand, Repo};

impl Repo {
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

    /// `path` as it is in the working tree, if it is there.
    pub(crate) fn shown_path(&self, path: &Path) -> String {
        let path = path.strip_prefix(&self.workdir).unwrap_or(path);
        path.display().to_string()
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

    /// Whether git has the accents of the names it finds on disk composed.
    pub(crate) fn composes_accents(&self) -> bool {
        let config = self.gix.config_snapshot();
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
        let index = self.gix.index_or_empty()?;
        for entry in index.entries() {
            let path = entry.path(&index);
            if path.is_ascii() {
                continue;
            }
            let name = composed(path);
            if name != path
                && self.discard().is_checked_out(path, entry)?
                && self.full_path(name.as_bstr())? == self.full_path(path)?
            {
                names.insert(name);
            }
        }
        Ok(names)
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
        let tree = self.gix.find_commit(head_id)?.tree()?;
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

/// Whether there is anything at `path`, be it a link to nothing.
pub(crate) fn exists(path: &Path) -> bool {
    path.symlink_metadata().is_ok()
}

/// Whether `path` is a directory itself, rather than a link to one.
pub(crate) fn is_directory(path: &Path) -> bool {
    path.symlink_metadata().is_ok_and(|found| found.is_dir())
}

/// The first thing found at `path` that isn't `deleted`, or an empty directory.
pub(crate) fn left_at(path: &Path, deleted: &impl Fn(&Path) -> bool) -> Result<Option<PathBuf>> {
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

pub(crate) fn nul_separated(output: &[u8]) -> impl Iterator<Item = &[u8]> {
    output
        .split(|byte| *byte == 0)
        .filter(|entry| !entry.is_empty())
}

/// Whether `path` is `directory`, `.` being all of them, or in it.
pub(crate) fn is_within(path: &BStr, directory: &BStr) -> bool {
    directory == "."
        || path
            .strip_prefix(directory.as_bytes())
            .is_some_and(|rest| rest.is_empty() || rest.starts_with(b"/"))
}

/// `full` as git has it, if it is in `workdir`.
pub(crate) fn in_worktree<'a>(full: &'a Path, workdir: &Path) -> Option<&'a BStr> {
    let path = full.strip_prefix(workdir).ok()?;
    Some(path.as_os_str().as_encoded_bytes().as_bstr())
}
