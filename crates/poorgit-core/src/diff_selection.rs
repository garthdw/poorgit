//! Lines selected in a diff, to find again in the diff as git prints it.

use anyhow::Result;
use poorgit_config as config;
use poorgit_diff::FileLines;
use poorgit_git::Repo;
use poorgit_git::bstr::{BStr, ByteSlice};
use poorgit_renderer::diff_options;

use crate::PaneFile;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DiffSelection {
    Changes(Vec<(PaneFile, FileLines)>),
    Commit {
        hash: String,
        files: Vec<FileLines>,
    },
    /// The changes from commit `base`, or from nothing, to commit `last`.
    Range {
        /// What they are to the user, such as `pull request #7`.
        name: Option<String>,
        base: Option<String>,
        last: String,
        files: Vec<FileLines>,
    },
}

impl DiffSelection {
    /// The lines selected, by file.
    pub fn files(&self) -> Vec<&FileLines> {
        match self {
            Self::Changes(files) => files.iter().map(|(_, lines)| lines).collect(),
            Self::Commit { files, .. } | Self::Range { files, .. } => files.iter().collect(),
        }
    }

    /// The lines of each file, with the plain diff they are in.
    pub(crate) fn diffs(
        &self,
        repo: &Repo,
        git: &config::Git,
    ) -> Result<Vec<(&FileLines, String)>> {
        let options = diff_options(None, git);
        match self {
            Self::Changes(files) => files
                .iter()
                .map(|(file, lines)| {
                    Ok((lines, repo.plain_diff(&file.paths(), file.side, &options)?))
                })
                .collect(),
            Self::Commit { hash, files } => with_diffs(files, |paths| {
                repo.commit_plain_diffs(hash, paths, &options)
            }),
            Self::Range {
                base, last, files, ..
            } => {
                let base = base.clone().unwrap_or_else(|| repo.empty_tree());
                with_diffs(files, |paths| {
                    repo.range_plain_diffs(&base, last, paths, &options)
                })
            }
        }
    }
}

/// Each of `files` with the diff that `read` gives for its path. One without lines needs none, and
/// may not be in the diff any more, as the file of an outdated review comment.
fn with_diffs(
    files: &[FileLines],
    read: impl FnOnce(&[&BStr]) -> Result<Vec<String>>,
) -> Result<Vec<(&FileLines, String)>> {
    let paths: Vec<_> = files
        .iter()
        .filter(|lines| lines.has_lines())
        .map(|lines| lines.path.as_bytes().as_bstr())
        .collect();
    let mut diffs = read(&paths)?.into_iter();
    let files = files.iter().map(|lines| {
        let diff = lines.has_lines().then(|| diffs.next()).flatten();
        (lines, diff.unwrap_or_default())
    });
    Ok(files.collect())
}
