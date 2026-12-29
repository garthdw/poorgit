//! The conflicts git writes into a file it couldn't merge, as lazygit's `mergeconflicts` finds
//! them, and resolving a file as a whole.

use std::ffi::{OsStr, OsString};
use std::io::Write as _;

use anyhow::{Context as _, Result, bail};
use gix::attrs::StateRef;
use gix::bstr::{BStr, ByteSlice as _};
use gix::index::entry::{Mode, Stage};

use crate::paths::{exists, is_directory};
use crate::{File, GitCommand, Repo};

/// The length of git's markers, unless a `conflict-marker-size` attribute says otherwise.
pub const MARKER_SIZE: usize = 7;

/// A conflict, by the lines of its markers: `<<<<<<<`, the base's `|||||||` in the diff3 style,
/// `=======` and `>>>>>>>`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Conflict {
    pub start: usize,
    pub ancestor: Option<usize>,
    pub target: usize,
    pub end: usize,
}

impl Conflict {
    pub fn is_marker(&self, line: usize) -> bool {
        line == self.start || Some(line) == self.ancestor || line == self.target || line == self.end
    }
}

/// How to resolve a whole file, as `git merge-file` does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MergeStrategy {
    Ours,
    Theirs,
    Union,
}

/// The conflicts in `content`, a file's lines, whose markers are `size` long.
pub fn find_conflicts(lines: &[&str], size: usize) -> Vec<Conflict> {
    let mut conflicts = Vec::new();
    let mut open: Option<(usize, Option<usize>, Option<usize>)> = None;
    for (index, line) in lines.iter().enumerate() {
        if is_marker(line, b'<', size) {
            open = Some((index, None, None));
        } else if is_marker(line, b'|', size) {
            if let Some((_, ancestor, _)) = &mut open {
                *ancestor = Some(index);
            }
        } else if line.len() == size && line.bytes().all(|byte| byte == b'=') {
            if let Some((_, _, target)) = &mut open {
                *target = Some(index);
            }
        } else if is_marker(line, b'>', size)
            && let Some((start, ancestor, Some(target))) = open.take()
        {
            conflicts.push(Conflict {
                start,
                ancestor,
                target,
                end: index,
            });
        }
    }
    conflicts
}

/// Whether `content` still has a conflict's start or end marker, the unambiguous ones, `size`
/// long.
pub fn has_conflict_markers(content: &str, size: usize) -> bool {
    content
        .lines()
        .any(|line| is_marker(line, b'<', size) || is_marker(line, b'>', size))
}

/// A start, base or end marker: the character `size` times, then a space and a label, or
/// nothing.
fn is_marker(line: &str, character: u8, size: usize) -> bool {
    let bytes = line.as_bytes();
    bytes.len() >= size
        && bytes[..size].iter().all(|&byte| byte == character)
        && bytes.get(size).is_none_or(|&byte| byte == b' ')
}

/// How a path's attributes have git merge it.
pub(crate) struct MergeAttributes {
    /// How long its conflict markers are, as `conflict-marker-size` says, as lazygit's
    /// `getConflictMarkerSizes` reads it, else git's 7.
    pub marker_size: usize,
    /// Whether git merges it itself, as text. Another driver, as `merge` can name, may leave no
    /// markers.
    pub merges_text: bool,
}

/// How to resolve a conflict in a file that git has put no markers in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Resolution {
    Ours,
    Theirs,
    /// As it is in the working tree, a submodule at the commit checked out in it, or if it isn't
    /// there, as the only side to have it does.
    Keep,
    Delete,
}

/// The files with conflicts, and resolving them.
#[derive(Clone, Copy)]
pub struct RepoConflicts<'repo> {
    repo: &'repo Repo,
}

impl Repo {
    /// The conflicts of the operation under way.
    pub fn conflicts(&self) -> RepoConflicts<'_> {
        RepoConflicts { repo: self }
    }
}

impl RepoConflicts<'_> {
    /// Stages each file both sides changed whose conflicts have been resolved since, as
    /// lazygit's `git.autoStageResolvedConflicts` does, returning whether it staged any.
    pub fn stage_resolved(&self, files: &[File]) -> Result<bool> {
        let mut staged = false;
        for file in files
            .iter()
            .filter(|file| file.has_inline_merge_conflicts())
        {
            // A file it can't read, deleted say, is left for the user.
            if self.has_markers(file)? == Some(false) {
                self.repo.working_tree().stage_file(file.path.as_ref())?;
                staged = true;
            }
        }
        Ok(staged)
    }

    /// Whether conflict markers are left in `file`, if it can be read.
    pub(crate) fn has_markers(&self, file: &File) -> Result<Option<bool>> {
        let full = self.repo.file_at(file.path.as_bstr())?;
        let Some(full) = full.filter(|full| !full.is_symlink()) else {
            return Ok(None);
        };
        Ok(std::fs::read(full).ok().map(|content| {
            // In UTF-16, as `working-tree-encoding` can have it, ASCII is padded with NULs.
            let content = content.replace(b"\0", b"");
            has_conflict_markers(&content.to_str_lossy(), file.conflict_marker_size)
        }))
    }

    /// Whether the merge that stopped left conflict markers, `size` long, in `path`, whatever has
    /// become of them since. Not if there is no telling, as before git 2.34, which wrote no
    /// `AUTO_MERGE`.
    pub(crate) fn was_merged_with_markers(&self, path: &BStr, size: usize) -> Result<bool> {
        let mut merged = OsString::from("AUTO_MERGE:");
        merged.push(gix::path::from_bstr(path)?.as_os_str());
        let output = self
            .repo
            .reading(["cat-file".as_ref(), "blob".as_ref(), merged.as_os_str()])
            .output()?;
        Ok(output.status.success() && has_conflict_markers(&output.stdout.to_str_lossy(), size))
    }

    /// Resolves `path` as a whole as `strategy` says from its three sides, and stages it, as
    /// lazygit's merge conflict menu does. The sides go to `git merge-file` as files, as lazygit
    /// gives them to a git older than 2.43, which has no `--object-id`; a file both sides added
    /// has no base, and an empty one stands in.
    pub fn merge_file(&self, path: &BStr, strategy: MergeStrategy) -> Result<()> {
        let os_path = gix::path::from_bstr(path)?;
        let full = self.repo.workdir.join(&os_path);
        // Writing to a link would overwrite a file elsewhere.
        if self.repo.file_above(&full).is_some()
            || exists(&full) && !full.symlink_metadata()?.is_file()
        {
            bail!("Can't write '{path}', as something else has taken its place");
        }
        let index = self.repo.gix.open_index()?;
        let side = |stage| -> Result<tempfile::NamedTempFile> {
            let mut file = tempfile::NamedTempFile::new()?;
            if let Some(entry) = index.entry_by_path_and_stage(path, stage) {
                file.write_all(&self.repo.gix.find_object(entry.id)?.data)?;
            }
            Ok(file)
        };
        let base = side(Stage::Base)?;
        let ours = side(Stage::Ours)?;
        let theirs = side(Stage::Theirs)?;
        let strategy = match strategy {
            MergeStrategy::Ours => "--ours",
            MergeStrategy::Theirs => "--theirs",
            MergeStrategy::Union => "--union",
        };
        let args: [&OsStr; 6] = [
            "merge-file".as_ref(),
            strategy.as_ref(),
            "--stdout".as_ref(),
            ours.path().as_os_str(),
            base.path().as_os_str(),
            theirs.path().as_os_str(),
        ];
        let merged = self
            .repo
            .gix
            .write_blob(self.repo.reading(args).stdout()?)?
            .to_string();
        let mut filter_path = OsString::from("--path=");
        filter_path.push(os_path.as_os_str());
        // Encoded as the working tree has it, for staging to decode again.
        let merged = self
            .repo
            .reading([
                "cat-file".as_ref(),
                "--filters".as_ref(),
                filter_path.as_os_str(),
                merged.as_ref(),
            ])
            .stdout()?;
        std::fs::write(&full, merged)
            .with_context(|| format!("couldn't write {}", os_path.display()))?;
        self.repo.working_tree().stage_file(path)
    }

    /// Resolves the conflict over `path` as `resolution` says.
    pub fn resolve_whole(&self, path: &BStr, resolution: Resolution) -> Result<()> {
        if resolution == Resolution::Delete {
            if self.repo.file_at(path)?.is_some() {
                self.repo
                    .git_on_paths(self.repo.writing(["rm", "--"]), &[path])?;
            } else {
                // `git rm` would delete what a link in the path leads to.
                self.repo.working_tree().remove_from_index(&[path])?;
            }
            return Ok(());
        }
        let full = self.repo.workdir.join(gix::path::from_bstr(path)?);
        let index = self.repo.gix.index_or_empty()?;
        let side = |stage| index.entry_by_path_and_stage(path, stage);
        let (ours, theirs) = (side(Stage::Ours), side(Stage::Theirs));
        let is_submodule = [ours, theirs]
            .into_iter()
            .flatten()
            .any(|side| side.mode == Mode::COMMIT);
        if is_submodule && (resolution != Resolution::Keep || !exists(&full.join(".git"))) {
            bail!("Can't resolve '{path}', as only the commit checked out in it can be staged");
        }
        if self.repo.file_above(&full).is_some() || !is_submodule && is_directory(&full) {
            bail!("Can't keep '{path}', as something else has taken its place");
        }
        let side = match (resolution, ours.is_some(), theirs.is_some()) {
            (Resolution::Ours, ..) => Some("--ours"),
            (Resolution::Theirs, ..) => Some("--theirs"),
            _ if exists(&full) => None,
            (_, true, false) => Some("--ours"),
            (_, false, true) => Some("--theirs"),
            _ => bail!("Can't keep '{path}', as it isn't there"),
        };
        if let Some(side) = side {
            self.repo
                .git_on_paths(self.repo.writing(["checkout", side, "--"]), &[path])?;
        }
        // Without `--ignore-removal` it would stage the deletion of a file that has gone since, and
        // without `--force` it fails in an ignored directory, though it stages the file.
        self.repo.git_on_paths(
            self.repo
                .writing(["add", "--force", "--ignore-removal", "--"]),
            &[path],
        )?;
        Ok(())
    }

    /// Whether git merges `path`, which both sides changed or added, as text, unless its attributes
    /// say otherwise. It puts no markers in links, submodules and binary files, nor where only the
    /// file's mode differs, but leaves our side there.
    pub(crate) fn merges_as_text(&self, path: &BStr) -> Result<bool> {
        let index = self.repo.gix.index_or_empty()?;
        let side = |stage| index.entry_by_path_and_stage(path, stage);
        let (Some(ours), Some(theirs)) = (side(Stage::Ours), side(Stage::Theirs)) else {
            return Ok(false);
        };
        if ours.id == theirs.id {
            return Ok(false);
        }
        for entry in [Some(ours), Some(theirs), side(Stage::Base)]
            .into_iter()
            .flatten()
        {
            if !matches!(entry.mode, Mode::FILE | Mode::FILE_EXECUTABLE) {
                return Ok(false);
            }
            if is_binary(&self.repo.gix.find_object(entry.id)?.data) {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// How git merges each of `paths`, as their attributes say, read once for all of them as
    /// lazygit asks `git check-attr` once.
    pub(crate) fn merge_attributes(&self, paths: &[&BStr]) -> Result<Vec<MergeAttributes>> {
        let default_driver = self.repo.gix.config_snapshot().string("merge.default");
        let index = self.repo.gix.index_or_empty()?;
        let mut stack = self.repo.gix.attributes_only(
            &index,
            gix::worktree::stack::state::attributes::Source::WorktreeThenIdMapping,
        )?;
        let mut outcome = stack.selected_attribute_matches(["conflict-marker-size", "merge"]);
        paths
            .iter()
            .map(|&path| {
                stack
                    .at_entry(path, None)?
                    .matching_attributes(&mut outcome);
                let mut attributes = MergeAttributes {
                    marker_size: MARKER_SIZE,
                    merges_text: default_driver
                        .as_ref()
                        .is_none_or(|driver| driver == "text"),
                };
                for found in outcome.iter_selected() {
                    let state = found.assignment.state;
                    if found.assignment.name.as_str() == "merge" {
                        match state {
                            StateRef::Set => attributes.merges_text = true,
                            StateRef::Unset => attributes.merges_text = false,
                            StateRef::Value(driver) => {
                                attributes.merges_text = driver.as_bstr() == "text";
                            }
                            StateRef::Unspecified => {}
                        }
                    } else if let StateRef::Value(size) = state
                        && let Some(size) = size
                            .as_bstr()
                            .to_str()
                            .ok()
                            .and_then(|size| size.parse().ok())
                        && size > 0
                    {
                        attributes.marker_size = size;
                    }
                }
                Ok(attributes)
            })
            .collect()
    }

    /// `git mergetool`, for the terminal.
    pub fn mergetool_command(&self) -> GitCommand {
        self.repo.writing(["mergetool"])
    }
}

/// Whether git takes `content` for a binary file's: it looks for a NUL in the first few bytes.
pub(crate) fn is_binary(content: &[u8]) -> bool {
    const FIRST_FEW_BYTES: usize = 8000;
    content.iter().take(FIRST_FEW_BYTES).any(|&byte| byte == 0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{git, git_command, open_repo};
    use pretty_assertions::assert_eq;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn finds_conflicts_with_and_without_a_base() {
        let lines = [
            "a",
            "<<<<<<< HEAD",
            "ours",
            "=======",
            "theirs",
            ">>>>>>> topic",
            "b",
            "<<<<<<< HEAD",
            "ours",
            "||||||| base",
            "base",
            "=======",
            ">>>>>>> topic",
            "<<<<<<<< not a marker",
            "======= not one either",
        ];
        assert_eq!(
            find_conflicts(&lines, MARKER_SIZE),
            [
                Conflict {
                    start: 1,
                    ancestor: None,
                    target: 3,
                    end: 5
                },
                Conflict {
                    start: 7,
                    ancestor: Some(9),
                    target: 11,
                    end: 12
                },
            ]
        );
    }

    /// A repository merging `topic` into `main`, both of which changed `a` and `b`.
    fn conflicted() -> Result<(tempfile::TempDir, Repo)> {
        let dir = tempfile::tempdir()?;
        let path = dir.path();
        git(path, &["init", "-q", "-b", "main"])?;
        for (branch, content) in [
            ("main", "base\n"),
            ("topic", "theirs\n"),
            ("main", "ours\n"),
        ] {
            if branch == "topic" {
                git(path, &["checkout", "-q", "-b", "topic"])?;
            } else if content == "ours\n" {
                git(path, &["checkout", "-q", "main"])?;
            }
            std::fs::write(path.join("a"), content)?;
            std::fs::write(path.join("b"), content)?;
            git(path, &["add", "a", "b"])?;
            git(path, &["commit", "-q", "-m", content.trim()])?;
        }
        // The merge fails, for its conflicts.
        git_command(path).args(["merge", "-q", "topic"]).output()?;
        let repo = open_repo(path)?;
        Ok((dir, repo))
    }

    #[test]
    fn resolves_a_whole_file_from_either_side_and_stages_it() -> Result<()> {
        let (dir, repo) = conflicted()?;
        repo.conflicts()
            .merge_file(b"a".as_bstr(), MergeStrategy::Theirs)?;
        assert_eq!(std::fs::read_to_string(dir.path().join("a"))?, "theirs\n");
        repo.conflicts()
            .merge_file(b"b".as_bstr(), MergeStrategy::Union)?;
        assert_eq!(
            std::fs::read_to_string(dir.path().join("b"))?,
            "ours\ntheirs\n"
        );
        let statuses: Vec<[u8; 2]> = repo
            .working_tree()
            .status(50)?
            .into_iter()
            .map(|file| file.short_status)
            .collect();
        assert_eq!(statuses, [*b"M ", *b"M "]);
        Ok(())
    }

    #[test]
    fn merges_no_file_through_a_link() -> Result<()> {
        let (dir, repo) = conflicted()?;
        let path = dir.path();
        std::fs::write(path.join("elsewhere"), "mine\n")?;
        std::fs::remove_file(path.join("a"))?;
        std::os::unix::fs::symlink("elsewhere", path.join("a"))?;
        assert!(
            repo.conflicts()
                .merge_file(b"a".as_bstr(), MergeStrategy::Theirs)
                .is_err()
        );
        assert_eq!(std::fs::read_to_string(path.join("elsewhere"))?, "mine\n");
        Ok(())
    }

    #[test]
    fn resolves_a_file_both_sides_added_without_a_base() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path();
        git(path, &["init", "-q", "-b", "main"])?;
        git(path, &["commit", "-q", "--allow-empty", "-m", "base"])?;
        for (branch, content) in [("topic", "theirs\n"), ("main", "ours\n")] {
            git(path, &["checkout", "-q", "-B", branch, "main"])?;
            std::fs::write(path.join("new"), content)?;
            git(path, &["add", "new"])?;
            git(path, &["commit", "-q", "-m", content.trim()])?;
        }
        git_command(path).args(["merge", "-q", "topic"]).output()?;
        let repo = open_repo(path)?;
        repo.conflicts()
            .merge_file(b"new".as_bstr(), MergeStrategy::Union)?;
        assert_eq!(std::fs::read_to_string(path.join("new"))?, "ours\ntheirs\n");
        Ok(())
    }

    #[test]
    fn resolves_a_deleted_files_conflict() -> Result<()> {
        for (resolution, status) in [(Resolution::Keep, ""), (Resolution::Delete, "D  a\n")] {
            let dir = tempfile::tempdir()?;
            let path = dir.path();
            let write = |content: &str| std::fs::write(path.join("a"), content);
            git(path, &["init", "-q", "-b", "main"])?;
            write("one\n")?;
            git(path, &["add", "."])?;
            git(path, &["commit", "-q", "-m", "one"])?;
            git(path, &["switch", "-q", "-c", "topic"])?;
            git(path, &["rm", "-q", "a"])?;
            git(path, &["commit", "-q", "-m", "deleted"])?;
            git(path, &["switch", "-q", "main"])?;
            write("two\n")?;
            git(path, &["commit", "-q", "-am", "two"])?;
            assert!(git(path, &["merge", "topic"]).is_err());
            assert_eq!(git(path, &["status", "--short"])?, "UD a\n");
            open_repo(path)?
                .conflicts()
                .resolve_whole(b"a".as_bstr(), resolution)?;
            assert_eq!(git(path, &["status", "--short"])?, status);
            assert_eq!(path.join("a").exists(), resolution == Resolution::Keep);
        }
        Ok(())
    }

    /// A merge with a conflict in each way that git puts no markers in, and one with markers.
    fn unmarked_conflicts() -> Result<(tempfile::TempDir, Repo)> {
        let dir = tempfile::tempdir()?;
        let path = dir.path();
        git(path, &["init", "-q", "-b", "main"])?;
        git(path, &["config", "merge.fails.driver", "false"])?;
        std::fs::write(
            path.join(".gitattributes"),
            "attribute -merge\ndriver merge=fails\n",
        )?;
        let commit = |text: &str| -> Result<()> {
            std::fs::write(path.join("binary"), format!("a\0{text}"))?;
            for name in ["attribute", "driver", "text"] {
                std::fs::write(path.join(name), format!("{text}\n"))?;
            }
            if path.join("link").symlink_metadata().is_ok() {
                std::fs::remove_file(path.join("link"))?;
            }
            std::os::unix::fs::symlink(text, path.join("link"))?;
            git(path, &["add", "."])?;
            git(path, &["commit", "-q", "-m", text])?;
            Ok(())
        };
        commit("base")?;
        git(path, &["switch", "-q", "-c", "topic"])?;
        std::fs::write(path.join("mode"), "same\n")?;
        std::fs::set_permissions(path.join("mode"), PermissionsExt::from_mode(0o755))?;
        commit("theirs")?;
        git(path, &["switch", "-q", "-f", "main"])?;
        std::fs::write(path.join("mode"), "same\n")?;
        commit("ours")?;
        assert!(git(path, &["merge", "topic"]).is_err());
        let repo = open_repo(path)?;
        Ok((dir, repo))
    }

    const UNMARKED: &str = "UU attribute\nUU binary\nUU driver\nUU link\nAA mode\nUU text\n";

    #[test]
    fn stages_no_conflict_that_git_puts_no_markers_in() -> Result<()> {
        let (dir, repo) = unmarked_conflicts()?;
        assert!(
            !repo
                .conflicts()
                .stage_resolved(&repo.working_tree().status(50)?)?
        );
        assert_eq!(git(dir.path(), &["status", "--short"])?, UNMARKED);
        std::fs::write(dir.path().join("text"), "both\n")?;
        assert!(
            repo.conflicts()
                .stage_resolved(&repo.working_tree().status(50)?)?
        );
        assert_eq!(
            git(dir.path(), &["status", "--short"])?,
            UNMARKED.replace("UU text", "M  text")
        );
        Ok(())
    }

    #[test]
    fn stages_the_resolved_conflicts_of_a_driver_that_leaves_markers() -> Result<()> {
        for (driver, leaves_markers) in [("git merge-file %A %O %B", true), ("false", false)] {
            let (dir, repo) = conflicted()?;
            let path = dir.path();
            git(path, &["merge", "--abort"])?;
            git(path, &["config", "merge.custom.driver", driver])?;
            std::fs::write(path.join(".git/info/attributes"), "* merge=custom\n")?;
            assert!(git(path, &["merge", "topic"]).is_err());
            assert!(
                !repo
                    .conflicts()
                    .stage_resolved(&repo.working_tree().status(50)?)?
            );
            std::fs::write(path.join("a"), "both\n")?;
            assert_eq!(
                repo.conflicts()
                    .stage_resolved(&repo.working_tree().status(50)?)?,
                leaves_markers
            );
            let staged = if leaves_markers {
                "M  a\nUU b\n"
            } else {
                "UU a\nUU b\n"
            };
            assert_eq!(git(path, &["status", "--short"])?, staged);
        }
        Ok(())
    }

    #[test]
    fn finds_markers_in_the_files_own_encoding() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path();
        git(path, &["init", "-q", "-b", "main"])?;
        std::fs::write(
            path.join(".gitattributes"),
            "a working-tree-encoding=UTF-16LE-BOM\n",
        )?;
        let commit = |text: &str| -> Result<()> {
            let encoded: Vec<u8> = format!("\u{feff}{text}\n")
                .encode_utf16()
                .flat_map(u16::to_le_bytes)
                .collect();
            std::fs::write(path.join("a"), encoded)?;
            git(path, &["add", "."])?;
            git(path, &["commit", "-q", "-m", text])?;
            Ok(())
        };
        commit("base")?;
        git(path, &["switch", "-q", "-c", "topic"])?;
        commit("theirs")?;
        git(path, &["switch", "-q", "main"])?;
        commit("ours")?;
        assert!(git(path, &["merge", "topic"]).is_err());
        let repo = open_repo(path)?;
        assert!(
            !repo
                .conflicts()
                .stage_resolved(&repo.working_tree().status(50)?)?
        );
        repo.conflicts()
            .merge_file(b"a".as_bstr(), MergeStrategy::Union)?;
        assert_eq!(git(path, &["show", ":a"])?, "ours\ntheirs\n");
        Ok(())
    }

    #[test]
    fn resolves_a_conflict_without_markers_as_either_side_or_as_it_is() -> Result<()> {
        for (resolution, binary, link) in [
            (Resolution::Ours, "a\0ours", "ours"),
            (Resolution::Theirs, "a\0theirs", "theirs"),
            (Resolution::Keep, "mine", "ours"),
        ] {
            let (dir, repo) = unmarked_conflicts()?;
            let path = dir.path();
            std::fs::write(path.join("binary"), "mine")?;
            for name in ["binary", "link", "mode"] {
                repo.conflicts().resolve_whole(name.into(), resolution)?;
            }
            assert_eq!(git(path, &["show", ":binary"])?, binary);
            assert_eq!(git(path, &["show", ":link"])?, link);
            let is_executable = git(path, &["ls-files", "-s", "mode"])?.starts_with("100755");
            assert_eq!(is_executable, resolution == Resolution::Theirs);
            assert_eq!(
                git(path, &["ls-files", "-u", "binary", "link", "mode"])?,
                ""
            );
        }
        Ok(())
    }

    #[test]
    fn keeping_a_file_never_deletes_it() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path();
        git(path, &["init", "-q", "-b", "main"])?;
        std::fs::write(path.join("a"), "one\n")?;
        git(path, &["add", "."])?;
        git(path, &["commit", "-q", "-m", "one"])?;
        git(path, &["switch", "-q", "-c", "topic"])?;
        std::fs::write(path.join("a"), "two\n")?;
        git(path, &["commit", "-q", "-am", "two"])?;
        git(path, &["switch", "-q", "main"])?;
        git(path, &["rm", "-q", "a"])?;
        git(path, &["commit", "-q", "-m", "deleted"])?;
        assert!(git(path, &["merge", "topic"]).is_err());
        let repo = open_repo(path)?;

        std::fs::remove_file(path.join("a"))?;
        std::fs::create_dir(path.join("a"))?;
        std::fs::write(path.join("a/mine"), "")?;
        assert!(
            repo.conflicts()
                .resolve_whole(b"a".as_bstr(), Resolution::Keep)
                .is_err()
        );
        assert_eq!(git(path, &["status", "--short", "a"])?, "DU a\n");

        std::fs::remove_dir_all(path.join("a"))?;
        repo.conflicts()
            .resolve_whole(b"a".as_bstr(), Resolution::Keep)?;
        assert_eq!(git(path, &["status", "--short"])?, "A  a\n");
        assert_eq!(std::fs::read_to_string(path.join("a"))?, "two\n");
        Ok(())
    }

    #[test]
    fn stages_the_files_whose_conflicts_are_resolved() -> Result<()> {
        let (dir, repo) = conflicted()?;
        std::fs::write(dir.path().join("a"), "resolved\n")?;
        assert!(
            repo.conflicts()
                .stage_resolved(&repo.working_tree().status(50)?)?
        );
        let statuses: Vec<(String, [u8; 2])> = repo
            .working_tree()
            .status(50)?
            .into_iter()
            .map(|file| (file.path.to_string(), file.short_status))
            .collect();
        assert_eq!(statuses, [("a".into(), *b"M "), ("b".into(), *b"UU")]);
        assert!(
            !repo
                .conflicts()
                .stage_resolved(&repo.working_tree().status(50)?)?
        );
        Ok(())
    }

    #[test]
    fn tells_a_file_with_markers_left() {
        assert!(has_conflict_markers("a\n<<<<<<< HEAD\nb\n", MARKER_SIZE));
        assert!(has_conflict_markers(">>>>>>>\n", MARKER_SIZE));
        assert!(!has_conflict_markers("a\n=======\n<<<<<<<<\n", MARKER_SIZE));
        assert!(has_conflict_markers("a\n<<<<<<<< HEAD\n", 8));
        assert!(!has_conflict_markers("a\n<<<<<<< HEAD\n", 8));
    }

    #[test]
    fn finds_conflicts_with_longer_markers() {
        let lines = [
            "<<<<<<<<<< HEAD",
            "======= ours",
            "==========",
            ">>>>>>>>>> topic",
        ];
        assert_eq!(
            find_conflicts(&lines, 10),
            [Conflict {
                start: 0,
                ancestor: None,
                target: 2,
                end: 3
            }]
        );
        assert_eq!(find_conflicts(&lines, MARKER_SIZE), []);
    }

    #[test]
    fn reads_the_conflict_marker_size_attribute() -> Result<()> {
        let (dir, repo) = conflicted()?;
        let sizes = |repo: &Repo| -> Result<Vec<usize>> {
            Ok(repo
                .working_tree()
                .status(50)?
                .into_iter()
                .filter(|file| file.path != ".gitattributes")
                .map(|file| file.conflict_marker_size)
                .collect())
        };
        assert_eq!(sizes(&repo)?, [MARKER_SIZE, MARKER_SIZE]);
        std::fs::write(
            dir.path().join(".gitattributes"),
            "a conflict-marker-size=12\n",
        )?;
        assert_eq!(sizes(&repo)?, [12, MARKER_SIZE]);
        Ok(())
    }
}
