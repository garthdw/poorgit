//! Writing diff comments and finding or messaging coding agents.

use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result};
use poorgit_agents::{Agent, Comment, CommentedFile, Found, Place, Via};
use poorgit_config as config;
use poorgit_diff::FileLines;
use poorgit_git::bstr::{BStr, ByteSlice};
use poorgit_git::{DiffSide, Repo};
use poorgit_renderer::diff_options;

use crate::PaneFile;

/// The lines of a diff that a comment is on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CommentOn {
    Changes(Vec<(PaneFile, FileLines)>),
    Commit {
        hash: String,
        files: Vec<FileLines>,
    },
    /// The changes from commit `base` to commit `last`.
    Range {
        /// What they are to the user, such as `pull request #7`.
        name: String,
        base: String,
        last: String,
        files: Vec<FileLines>,
    },
}

/// The comment `text` with the lines it is on, from each file's plain diff.
pub fn write_comment(
    repo: &Repo,
    git: &config::Git,
    on: &CommentOn,
    text: String,
) -> Result<Comment> {
    let options = diff_options(None, git);
    let (of, diffs): (String, Vec<(&FileLines, String)>) = match on {
        CommentOn::Changes(files) => {
            let staged = files.iter().any(|(file, _)| file.side == DiffSide::Staged);
            let of = if staged { "staged" } else { "unstaged" };
            let diffs = files
                .iter()
                .map(|(file, lines)| {
                    Ok((lines, repo.plain_diff(&file.paths(), file.side, &options)?))
                })
                .collect::<Result<_>>()?;
            (format!("{of} changes"), diffs)
        }
        CommentOn::Commit { hash, files } => {
            let diffs = repo.commit_plain_diffs(hash, &paths_of(files), &options)?;
            (format!("commit {hash}"), files.iter().zip(diffs).collect())
        }
        CommentOn::Range {
            name,
            base,
            last,
            files,
        } => {
            let diffs = repo.range_plain_diffs(base, last, &paths_of(files), &options)?;
            let of = format!("{name} (git diff {base} {last})");
            (of, files.iter().zip(diffs).collect())
        }
    };
    let files = diffs
        .into_iter()
        .map(|(lines, diff)| {
            Ok(CommentedFile {
                path: lines.path.clone(),
                lines: lines.describe(),
                diff: lines.excerpt(&diff).with_context(|| {
                    format!("{} has changed since its diff was shown", lines.path)
                })?,
            })
        })
        .collect::<Result<_>>()?;
    Ok(Comment {
        text,
        workdir: repo.workdir().to_owned(),
        of,
        files,
    })
}

fn paths_of(files: &[FileLines]) -> Vec<&BStr> {
    let paths = files.iter().map(|lines| lines.path.as_bytes().as_bstr());
    paths.collect()
}

/// Finds running agents for `workdir` and `worktrees`, plus the configured agent commands.
pub fn find_agents(
    workdir: &Path,
    worktrees: &[PathBuf],
    configured: &[config::AgentCommand],
) -> Found {
    let mut found = poorgit_agents::find(workdir, worktrees);
    found.agents.extend(configured.iter().map(|agent| Agent {
        name: agent.name.clone(),
        cwd: workdir.to_owned(),
        place: Place::Worktree,
        status: None,
        via: Via::Command(agent.command.clone()),
    }));
    found.agents.sort_by_key(|agent| agent.place);
    found
}

#[cfg(test)]
mod tests {
    use anyhow::Result;
    use poorgit_git::test_support::git;
    use pretty_assertions::assert_eq;

    use super::*;

    #[test]
    fn writes_a_comment_with_the_lines_as_git_has_them() -> Result<()> {
        let dir = tempfile::tempdir()?;
        git(dir.path(), &["init", "-q"])?;
        std::fs::write(dir.path().join("a"), "1\n2\n3\n4\n5\n")?;
        git(dir.path(), &["add", "."])?;
        git(dir.path(), &["commit", "-q", "-m", "a"])?;
        std::fs::write(dir.path().join("a"), "1\n2\nthree\n4\nfive\n")?;
        let repo = Repo::open(dir.path())?;
        let write = |lines: FileLines| {
            let file = PaneFile {
                path: "a".into(),
                previous_path: None,
                side: DiffSide::Unstaged,
            };
            let on = CommentOn::Changes(vec![(file, lines)]);
            write_comment(&repo, &config::Git::default(), &on, "why".into())
        };
        let added = |line| poorgit_diff::ChangeLine {
            line,
            deleted: false,
        };
        let comment = write(FileLines {
            path: "a".into(),
            changes: vec![added(3)],
            context: vec![4],
        })?;
        assert_eq!(comment.of, "unstaged changes");
        assert_eq!(
            comment.files,
            [CommentedFile {
                path: "a".into(),
                lines: "lines 3-4".into(),
                diff: "@@ -4,1 +3,2 @@\n+three\n 4\n".into(),
            }]
        );
        let stale = write(FileLines {
            path: "a".into(),
            changes: vec![added(1)],
            context: Vec::new(),
        });
        assert!(stale.is_err_and(|error| error.to_string().contains("has changed since")));
        Ok(())
    }

    #[test]
    fn writes_a_comment_on_the_changes_of_several_commits() -> Result<()> {
        let dir = tempfile::tempdir()?;
        git(dir.path(), &["init", "-q"])?;
        for text in ["1\n", "1\n2\n", "1\n2\n3\n"] {
            std::fs::write(dir.path().join("a"), text)?;
            git(dir.path(), &["add", "."])?;
            git(dir.path(), &["commit", "-q", "-m", "a"])?;
        }
        let hash =
            |name| Ok::<_, anyhow::Error>(git(dir.path(), &["rev-parse", name])?.trim().to_owned());
        let (base, last) = (hash("HEAD~2")?, hash("HEAD")?);
        let added = |line| poorgit_diff::ChangeLine {
            line,
            deleted: false,
        };
        let on = CommentOn::Range {
            name: "pull request #7".into(),
            base: base.clone(),
            last: last.clone(),
            files: vec![FileLines {
                path: "a".into(),
                changes: vec![added(2), added(3)],
                context: Vec::new(),
            }],
        };
        let repo = Repo::open(dir.path())?;
        let comment = write_comment(&repo, &config::Git::default(), &on, "why".into())?;
        assert_eq!(
            comment.of,
            format!("pull request #7 (git diff {base} {last})")
        );
        assert_eq!(
            comment.files,
            [CommentedFile {
                path: "a".into(),
                lines: "lines 2-3".into(),
                diff: "@@ -1,0 +2,2 @@\n+2\n+3\n".into(),
            }]
        );
        Ok(())
    }
}
