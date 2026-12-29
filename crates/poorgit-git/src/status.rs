use std::collections::BTreeMap;
use std::hash::{DefaultHasher, Hash as _, Hasher as _};

use anyhow::{Context as _, Result, bail};
use gix::bstr::{BStr, BString, ByteSlice};
use gix::status::index_worktree;
use gix::status::plumbing::index_as_worktree::{Change, Conflict as StageConflict, EntryStatus};

use crate::paths::nul_separated;
use crate::{MARKER_SIZE, Repo};

/// A path that `git status` reports, as lazygit's `models.File` has it.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct File {
    pub path: BString,
    /// The path before a rename or copy.
    pub previous_path: Option<BString>,
    /// `git status --porcelain`'s `XY`: the index's status, then the worktree's.
    pub short_status: [u8; 2],
    /// How long the conflict markers git writes into it are, as its `conflict-marker-size`
    /// attribute says for a file with conflicts, as lazygit's `ConflictMarkerSize`; git's 7
    /// otherwise. 0 where git puts none in a file both sides changed, such as a binary one.
    pub conflict_marker_size: usize,
    /// Whether it is generated, once `RepoHistory::mark_generated` has said so.
    pub is_generated: bool,
    /// Differs once what is in it may have, if `RepoWorkingTree::stamp_files` could tell.
    pub stamp: Option<u64>,
}

impl File {
    pub(crate) fn new(path: BString, short_status: [u8; 2]) -> Self {
        Self {
            path,
            previous_path: None,
            short_status,
            conflict_marker_size: MARKER_SIZE,
            is_generated: false,
            stamp: None,
        }
    }

    /// Whether git lists it as it does `other`, whatever is in them.
    pub fn is_listed_as(&self, other: &Self) -> bool {
        let unstamped = |file: &Self| Self {
            stamp: None,
            ..file.clone()
        };
        unstamped(self) == unstamped(other)
    }

    /// Its path, and the one it was renamed or copied from.
    pub fn paths(&self) -> impl Iterator<Item = &BStr> {
        std::iter::once(&self.path)
            .chain(&self.previous_path)
            .map(|path| path.as_bstr())
    }

    pub fn has_staged_changes(&self) -> bool {
        !matches!(self.short_status[0], b' ' | b'U' | b'?')
    }

    pub fn has_unstaged_changes(&self) -> bool {
        self.short_status[1] != b' '
    }

    pub fn is_untracked(&self) -> bool {
        &self.short_status == b"??"
    }

    /// Like lazygit, an added file only counts as tracked once it is committed.
    pub fn is_tracked(&self) -> bool {
        !matches!(&self.short_status, b"??" | b"A " | b"AM")
    }

    /// Whether git wrote conflict markers into it: both sides changed or added it, as text.
    pub fn has_inline_merge_conflicts(&self) -> bool {
        matches!(&self.short_status, b"UU" | b"AA") && self.conflict_marker_size > 0
    }

    pub fn has_merge_conflicts(&self) -> bool {
        matches!(
            &self.short_status,
            b"UU" | b"AA" | b"DD" | b"AU" | b"UA" | b"UD" | b"DU"
        )
    }
}

/// The status of the files in the working tree and the index, and staging them.
#[derive(Clone, Copy)]
pub struct RepoWorkingTree<'repo> {
    pub(crate) repo: &'repo Repo,
}

impl Repo {
    /// The files in the working tree and the index.
    pub fn working_tree(&self) -> RepoWorkingTree<'_> {
        RepoWorkingTree { repo: self }
    }
}

impl RepoWorkingTree<'_> {
    /// The changed paths, with a staged file counting as a rename of a deleted one when at least
    /// `rename_threshold` percent alike, as lazygit asks `git status --find-renames` for.
    pub fn status(&self, rename_threshold: u32) -> Result<Vec<File>> {
        self.read_status(rename_threshold, true)
    }

    /// As `status`, but never locking the index, for a git command under way elsewhere to have it.
    pub fn status_without_locks(&self, rename_threshold: u32) -> Result<Vec<File>> {
        self.read_status(rename_threshold, false)
    }

    fn read_status(&self, rename_threshold: u32, may_write_index: bool) -> Result<Vec<File>> {
        let mut files = if self.repo.uses_reftable() {
            self.cli_status(rename_threshold, may_write_index)
        } else {
            self.gix_status(rename_threshold, may_write_index)
        }?;
        if files
            .iter()
            .any(|file| file.is_untracked() && !file.path.is_ascii())
        {
            let recomposed = self.repo.recomposed_names()?;
            files.retain(|file| !file.is_untracked() || !recomposed.contains(&file.path));
        }
        let conflicted: Vec<&mut File> = files
            .iter_mut()
            .filter(|file| file.has_inline_merge_conflicts())
            .collect();
        if !conflicted.is_empty() {
            let paths: Vec<&BStr> = conflicted.iter().map(|file| file.path.as_bstr()).collect();
            let attributes = self.repo.conflicts().merge_attributes(&paths)?;
            for (file, attributes) in conflicted.into_iter().zip(attributes) {
                file.conflict_marker_size = attributes.marker_size;
                let path = file.path.as_bstr();
                let is_marked = self.repo.conflicts().has_markers(file)? == Some(true)
                    || self.repo.conflicts().merges_as_text(path)?
                        && (attributes.merges_text
                            || self
                                .repo
                                .conflicts()
                                .was_merged_with_markers(path, attributes.marker_size)?);
                if !is_marked {
                    file.conflict_marker_size = 0;
                }
            }
        }
        Ok(files)
    }

    /// Stamps the working tree's `files` with what their diffs are made from: the commit they are
    /// against, their entries in the index, and when each was written. A new `reading` changes every
    /// stamp. A directory gets none, as what is in it can change without it showing.
    pub fn stamp_files(&self, files: &mut [File], reading: u64) -> Result<()> {
        let head = self.repo.head_id()?;
        let index = self.repo.gix.index_or_empty()?;
        for file in files {
            let on_disk = self
                .repo
                .workdir
                .join(gix::path::from_bstr(file.path.as_bstr())?);
            let stat = match gix::index::fs::Metadata::from_path_no_follow(&on_disk) {
                Ok(metadata) if metadata.is_dir() => continue,
                Ok(metadata) => match gix::index::entry::Stat::from_fs(&metadata) {
                    Ok(stat) => Some(stat),
                    // It was written before 1970, or so the file system says.
                    Err(_) => continue,
                },
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
                // Its diff says what is wrong with it.
                Err(_) => continue,
            };
            let mut hasher = DefaultHasher::new();
            (reading, head, stat).hash(&mut hasher);
            for entry in index
                .entry_range(file.path.as_bstr())
                .and_then(|range| index.entries().get(range))
                .unwrap_or_default()
            {
                (entry.id, entry.mode.bits(), entry.flags.bits()).hash(&mut hasher);
            }
            file.stamp = Some(hasher.finish());
        }
        Ok(())
    }

    /// Like lazygit, list every untracked file unless the user has configured otherwise.
    pub(crate) fn configured_untracked_files(&self) -> Option<BString> {
        self.repo
            .gix
            .config_snapshot()
            .string("status.showUntrackedFiles")
    }

    pub(crate) fn gix_status(
        &self,
        rename_threshold: u32,
        may_write_index: bool,
    ) -> Result<Vec<File>> {
        // Like `--find-renames`, this finds renames whatever `status.renames` says.
        let renames = gix::status::tree_index::TrackRenames::Given(gix::diff::Rewrites {
            percentage: Some(rename_threshold as f32 / 100.0),
            ..gix::diff::Rewrites::default()
        });
        let mut platform = self
            .repo
            .gix
            .status(gix::progress::Discard)?
            .index_worktree_submodules(gix::status::Submodule::AsConfigured { check_dirty: true })
            .tree_index_track_renames(renames);
        if self.configured_untracked_files().is_none() {
            platform = platform.untracked_files(gix::status::UntrackedFiles::Files);
        }

        let mut tracked = BTreeMap::<BString, File>::new();
        let mut conflicts = Vec::new();
        let mut untracked = Vec::new();
        let mut items = platform.into_iter(None)?;
        for item in items.by_ref() {
            match item? {
                gix::status::Item::TreeIndex(change) => {
                    let (path, previous_path, status) = staged_change(change);
                    let file = entry(&mut tracked, path);
                    file.previous_path = previous_path;
                    file.short_status[0] = status;
                }
                gix::status::Item::IndexWorktree(index_worktree::Item::Modification {
                    rela_path,
                    status,
                    ..
                }) => {
                    let status = match status {
                        EntryStatus::Conflict { summary, .. } => {
                            conflicts.push((rela_path, conflict_status(summary)));
                            continue;
                        }
                        EntryStatus::Change(Change::Removed) => b'D',
                        EntryStatus::Change(Change::Type { .. }) => b'T',
                        EntryStatus::Change(Change::Modification { .. }) => b'M',
                        EntryStatus::Change(Change::SubmoduleModification(submodule)) => {
                            if submodule.is_dirty() == Some(false) {
                                continue;
                            }
                            b'M'
                        }
                        EntryStatus::IntentToAdd => b'A',
                        EntryStatus::NeedsUpdate(_) => continue,
                    };
                    entry(&mut tracked, rela_path).short_status[1] = status;
                }
                gix::status::Item::IndexWorktree(index_worktree::Item::DirectoryContents {
                    entry,
                    ..
                }) => {
                    if entry.status == gix::dir::entry::Status::Untracked {
                        untracked.push(File::new(entry.rela_path, *b"??"));
                    }
                }
                gix::status::Item::IndexWorktree(index_worktree::Item::Rewrite { .. }) => {
                    bail!(
                        "gix tracked a rename between the index and the worktree, which poorgit doesn't ask for"
                    )
                }
            }
        }
        // Saving refreshed stat data spares the next status from re-hashing those files.
        if let Some(Err(_)) = items
            .outcome_mut()
            .filter(|outcome| may_write_index && gix_writes_all_of(&outcome.worktree_index))
            .and_then(|outcome| outcome.write_changes())
        {
            // Like git status, go without when another git command holds the index lock or the
            // repository is read-only: the status itself is still right.
        }

        // A conflicted path's stages also show up as index changes; git reports only the conflict.
        for (path, status) in conflicts {
            let file = entry(&mut tracked, path);
            file.previous_path = None;
            file.short_status = status;
        }
        untracked.sort_by(|a, b| a.path.cmp(&b.path));
        Ok(tracked.into_values().chain(untracked).collect())
    }

    pub(crate) fn cli_status(
        &self,
        rename_threshold: u32,
        may_write_index: bool,
    ) -> Result<Vec<File>> {
        let untracked_files = self.configured_untracked_files().map_or_else(
            || "all".to_owned(),
            |value| value.to_str_lossy().into_owned(),
        );
        let optional_locks = if may_write_index { "1" } else { "0" };
        let output = self
            .repo
            .reading([
                "status",
                "--porcelain",
                "-z",
                format!("--untracked-files={untracked_files}").as_str(),
                format!("--find-renames={rename_threshold}%").as_str(),
            ])
            .with_env(&[("GIT_OPTIONAL_LOCKS", optional_locks)])
            .stdout()?;
        parse_porcelain(&output)
    }

    /// Whether tracked files, in the working tree or the index, differ from `HEAD`, leaving out
    /// submodules, as lazygit's `HasChangesToTrackedFiles`.
    pub fn has_changes_to_tracked_files(&self) -> Result<bool> {
        let status = self
            .repo
            .reading([
                "status",
                "--porcelain",
                "--untracked-files=no",
                "--ignore-submodules",
            ])
            .stdout()?;
        Ok(!status.trim().is_empty())
    }
}

/// Whether gix would keep everything git put in `index` when writing it. It writes no version 4,
/// and drops or cuts down what makes git's own status fast and `git checkout -m` possible.
fn gix_writes_all_of(index: &gix::index::State) -> bool {
    index.version() != gix::index::Version::V4
        && index.untracked().is_none()
        && index.fs_monitor().is_none()
        && index.resolve_undo().is_none()
}

fn entry(files: &mut BTreeMap<BString, File>, path: BString) -> &mut File {
    files
        .entry(path.clone())
        .or_insert_with(|| File::new(path, *b"  "))
}

/// The path, the one before a rename or copy, and the status of a change between `HEAD` and the
/// index.
fn staged_change(change: gix::diff::index::Change) -> (BString, Option<BString>, u8) {
    use gix::diff::index::Change;
    let (path, previous_path, status) = match change {
        Change::Addition { location, .. } => (location, None, b'A'),
        Change::Deletion { location, .. } => (location, None, b'D'),
        Change::Modification {
            location,
            previous_entry_mode,
            entry_mode,
            ..
        } => {
            let same_kind = kind(previous_entry_mode) == kind(entry_mode);
            (location, None, if same_kind { b'M' } else { b'T' })
        }
        Change::Rewrite {
            source_location,
            location,
            copy,
            ..
        } => (
            location,
            Some(source_location.into_owned()),
            if copy { b'C' } else { b'R' },
        ),
    };
    (path.into_owned(), previous_path, status)
}

/// git reports a change of the executable bit as a modification, not a type change.
fn kind(mode: gix::index::entry::Mode) -> gix::index::entry::Mode {
    if mode == gix::index::entry::Mode::FILE_EXECUTABLE {
        gix::index::entry::Mode::FILE
    } else {
        mode
    }
}

fn conflict_status(conflict: StageConflict) -> [u8; 2] {
    match conflict {
        StageConflict::BothDeleted => *b"DD",
        StageConflict::AddedByUs => *b"AU",
        StageConflict::DeletedByThem => *b"UD",
        StageConflict::AddedByThem => *b"UA",
        StageConflict::DeletedByUs => *b"DU",
        StageConflict::BothAdded => *b"AA",
        StageConflict::BothModified => *b"UU",
    }
}

/// Parses `git status --porcelain -z`. What git finds that gix isn't asked for is given as gix
/// gives it: a copy as an added file, and a rename between the index and the working tree, to a
/// file intended to be added, as a deleted file and an added one.
pub(crate) fn parse_porcelain(output: &[u8]) -> Result<Vec<File>> {
    let mut records = nul_separated(output);
    let mut files: Vec<File> = Vec::new();
    let mut moved = Vec::new();
    while let Some(record) = records.next() {
        let (Some(&[x, y]), Some(b' '), Some(path)) =
            (record.get(..2), record.get(2), record.get(3..))
        else {
            bail!("unexpected git status record {:?}", record.as_bstr());
        };
        // A renamed or copied file's record is followed by one with its previous path.
        let previous_path = if [x, y].iter().any(|status| matches!(status, b'R' | b'C')) {
            let previous_path = records.next().with_context(|| {
                format!("git status gave no previous path for {:?}", path.as_bstr())
            })?;
            Some(BString::from(previous_path))
        } else {
            None
        };
        let (short_status, previous_path) = match ([x, y], previous_path) {
            ([x, b'R'], Some(previous_path)) => {
                moved.push(previous_path);
                ([x, b'A'], None)
            }
            ([x, b'C'], _) => ([x, b'A'], None),
            ([b'C', y], _) => ([b'A', y], None),
            unchanged => unchanged,
        };
        // git status reports a directory it doesn't descend into, such as a nested repository,
        // with a trailing slash. Without it, the directory is a single entry in the file tree.
        let path = path.strip_suffix(b"/").unwrap_or(path);
        files.push(File {
            previous_path,
            ..File::new(path.into(), short_status)
        });
    }
    for path in moved {
        match files
            .iter_mut()
            .find(|file| file.path == path && !file.is_untracked())
        {
            Some(file) => file.short_status[1] = b'D',
            None => files.push(File::new(path, *b" D")),
        }
    }
    files.sort_by(|a, b| (a.is_untracked(), &a.path).cmp(&(b.is_untracked(), &b.path)));
    Ok(files)
}
