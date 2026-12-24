//! A custom patch, as lazygit builds one from a commit's files: some of their change lines, or
//! all of them, to take out of the commit, move elsewhere, or apply.

use std::collections::{BTreeMap, BTreeSet};

use crate::patch::{ChangeLine, Patch};
use crate::{Staging, staging};

/// The lines of a commit's files in the patch.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CustomPatch {
    /// The commit the patch is built from.
    pub commit: String,
    /// Whether it was built from the branch's commits, so that it may be moved out of its
    /// commit, as lazygit's `CanRebase`.
    pub can_rebase: bool,
    files: BTreeMap<String, PatchFile>,
}

/// A file's part in the patch: every change line but those toggled out, or only those toggled
/// in. That a file's lines are all in needs no reading of its diff.
#[derive(Clone, Debug, PartialEq, Eq)]
struct PatchFile {
    all: bool,
    toggled: BTreeSet<ChangeLine>,
}

/// How much of a file is in the patch, as lazygit's commit files show it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FileInPatch {
    Whole,
    Part,
    None,
}

/// What to toggle in a patch of the file at `path`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ToggledFile {
    pub path: String,
    /// The lines, or `None` for the whole file.
    pub lines: Option<Vec<ChangeLine>>,
}

impl CustomPatch {
    pub fn new(commit: String, can_rebase: bool) -> Self {
        Self {
            commit,
            can_rebase,
            files: BTreeMap::new(),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.files.is_empty()
    }

    /// The paths of the files with lines in the patch.
    pub fn files(&self) -> impl Iterator<Item = &str> {
        self.files.keys().map(String::as_str)
    }

    pub fn file_status(&self, path: &str) -> FileInPatch {
        match self.files.get(path) {
            Some(file) if file.all && file.toggled.is_empty() => FileInPatch::Whole,
            Some(_) => FileInPatch::Part,
            None => FileInPatch::None,
        }
    }

    /// How much of the files at `paths`, such as those of a directory, is in the patch.
    pub fn files_status(&self, paths: impl IntoIterator<Item = impl AsRef<str>>) -> FileInPatch {
        paths
            .into_iter()
            .map(|path| self.file_status(path.as_ref()))
            .reduce(|all, status| {
                if all == status {
                    all
                } else {
                    FileInPatch::Part
                }
            })
            .unwrap_or(FileInPatch::None)
    }

    /// Puts `files` in the patch, as lazygit's patch building does, unless what is toggled is in
    /// already, which takes it out: all of it for whole files, and the first line for lines.
    pub fn toggle(&mut self, files: &[ToggledFile]) {
        let is_in = |file: &ToggledFile| match &file.lines {
            None => self.file_status(&file.path) == FileInPatch::Whole,
            Some(lines) => lines
                .first()
                .is_some_and(|&line| self.includes(&file.path, line)),
        };
        let include = match files.first() {
            Some(first) if first.lines.is_some() => !is_in(first),
            _ => !files.iter().all(is_in),
        };
        for file in files {
            match &file.lines {
                None => self.set_file(&file.path, include),
                Some(lines) => self.set_lines(&file.path, lines, include),
            }
        }
    }

    /// Puts the whole of the file at `path` in the patch, or with `whole` false, none of it.
    pub fn set_file(&mut self, path: &str, whole: bool) {
        if whole {
            self.files.insert(
                path.to_owned(),
                PatchFile {
                    all: true,
                    toggled: BTreeSet::new(),
                },
            );
        } else {
            self.files.remove(path);
        }
    }

    pub fn includes(&self, path: &str, line: ChangeLine) -> bool {
        self.files
            .get(path)
            .is_some_and(|file| file.all != file.toggled.contains(&line))
    }

    /// Puts `lines` of the file at `path` in the patch, or with `include` false, takes them out.
    pub fn set_lines(&mut self, path: &str, lines: &[ChangeLine], include: bool) {
        let file = self
            .files
            .entry(path.to_owned())
            .or_insert_with(|| PatchFile {
                all: false,
                toggled: BTreeSet::new(),
            });
        for &line in lines {
            // A line is in the patch when `all` and its toggle disagree.
            if include != file.all {
                file.toggled.insert(line);
            } else {
                file.toggled.remove(&line);
            }
        }
        if !file.all && file.toggled.is_empty() {
            self.files.remove(path);
        }
    }

    /// The patch of the file at `path`, from `diff`, its diff in the commit as git prints it
    /// without colour, to apply as it is or, if `reverse`, with `git apply --reverse`. `None`
    /// when none of the diff's lines are in it.
    pub fn file_patch(&self, path: &str, diff: &str, reverse: bool) -> Option<String> {
        let file = self.files.get(path)?;
        if file.all && file.toggled.is_empty() {
            return Some(diff.to_owned());
        }
        let lines: Vec<ChangeLine> = if file.all {
            let parsed = Patch::parse_text(diff)?;
            parsed
                .change_lines()
                .filter(|line| !file.toggled.contains(line))
                .collect()
        } else {
            file.toggled.iter().copied().collect()
        };
        match staging(diff, &lines, path, reverse)? {
            Staging::WholeFile => Some(diff.to_owned()),
            Staging::Lines(patch) => Some(patch),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;

    const DIFF: &str =
        "diff --git a/file b/file\n--- a/file\n+++ b/file\n@@ -1,3 +1,3 @@\n a\n-b\n+B\n c\n";

    fn added(line: u32) -> ChangeLine {
        ChangeLine {
            line,
            deleted: false,
        }
    }

    fn deleted(line: u32) -> ChangeLine {
        ChangeLine {
            line,
            deleted: true,
        }
    }

    #[test]
    fn puts_lines_in_and_takes_them_out() {
        let mut patch = CustomPatch::new("c0".into(), true);
        patch.set_lines("file", &[added(2)], true);
        assert_eq!(patch.file_status("file"), FileInPatch::Part);
        assert!(patch.includes("file", added(2)));
        patch.set_lines("file", &[deleted(2), added(2)], true);
        assert!(patch.includes("file", deleted(2)));
        patch.set_lines("file", &[added(2), deleted(2)], false);
        assert!(patch.is_empty(), "the last line out takes the file out");
    }

    #[test]
    fn takes_lines_out_of_a_whole_file() {
        let mut patch = CustomPatch::new("c0".into(), true);
        patch.set_file("file", true);
        assert_eq!(patch.file_status("file"), FileInPatch::Whole);
        patch.set_lines("file", &[deleted(2)], false);
        assert_eq!(patch.file_status("file"), FileInPatch::Part);
        assert!(!patch.includes("file", deleted(2)));
        assert!(patch.includes("file", added(2)));
        assert_eq!(
            patch.file_patch("file", DIFF, false).as_deref(),
            Some("--- a/file\n+++ b/file\n@@ -1,3 +1,4 @@\n a\n+B\n b\n c\n")
        );
        patch.set_lines("file", &[deleted(2)], true);
        assert_eq!(patch.file_status("file"), FileInPatch::Whole);
        assert_eq!(patch.file_patch("file", DIFF, true).as_deref(), Some(DIFF));
    }

    #[test]
    fn toggles_files_in_until_all_of_them_are() {
        let files = ["a", "b"].map(|path| ToggledFile {
            path: path.to_owned(),
            lines: None,
        });
        let mut patch = CustomPatch::new("c0".into(), true);
        assert_eq!(patch.files_status(["a", "b"]), FileInPatch::None);
        patch.toggle(&files[..1]);
        assert_eq!(patch.files_status(["a", "b"]), FileInPatch::Part);
        patch.toggle(&files);
        assert_eq!(patch.files_status(["a", "b"]), FileInPatch::Whole);
        patch.toggle(&files);
        assert!(patch.is_empty());
    }

    #[test]
    fn toggles_lines_by_the_first_of_them() {
        let lines = |lines: &[ChangeLine]| ToggledFile {
            path: "file".to_owned(),
            lines: Some(lines.to_vec()),
        };
        let mut patch = CustomPatch::new("c0".into(), true);
        patch.toggle(&[lines(&[deleted(2)])]);
        patch.toggle(&[lines(&[added(2), deleted(2)])]);
        assert!(patch.includes("file", added(2)) && patch.includes("file", deleted(2)));
        patch.toggle(&[lines(&[deleted(2), added(3)])]);
        assert!(!patch.includes("file", deleted(2)) && patch.includes("file", added(2)));
    }

    #[test]
    fn makes_the_whole_files_patch_of_every_line_toggled_in() {
        let mut patch = CustomPatch::new("c0".into(), true);
        patch.set_lines("file", &[deleted(2), added(2)], true);
        assert_eq!(patch.file_status("file"), FileInPatch::Part);
        assert_eq!(patch.file_patch("file", DIFF, false).as_deref(), Some(DIFF));
        assert_eq!(patch.file_patch("other", DIFF, false), None);
    }
}
