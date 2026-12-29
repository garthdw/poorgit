//! Writing diff comments for coding agents.

use anyhow::{Context as _, Result};
use poorgit_agents::{Comment, CommentedFile};
use poorgit_config as config;
use poorgit_git::{DiffSide, Repo};

use crate::DiffSelection;

/// The comment `text` with the lines it is on, from each file's plain diff.
pub fn write_comment(
    repo: &Repo,
    git: &config::Git,
    on: &DiffSelection,
    text: String,
) -> Result<Comment> {
    let of = match on {
        DiffSelection::Changes(files) => {
            let staged = files.iter().any(|(file, _)| file.side == DiffSide::Staged);
            let of = if staged { "staged" } else { "unstaged" };
            format!("{of} changes")
        }
        DiffSelection::Commit { hash, .. } => format!("commit {hash}"),
        DiffSelection::Range {
            name, base, last, ..
        } => {
            let base = base.clone().unwrap_or_else(|| repo.empty_tree());
            let name = name.as_deref().unwrap_or("changes of several commits");
            format!("{name} (git diff {base} {last})")
        }
    };
    let files = on
        .diffs(repo, git)?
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

#[cfg(test)]
mod tests {
    use anyhow::Result;
    use poorgit_diff::FileLines;
    use poorgit_git::test_support::{git, open_repo};
    use pretty_assertions::assert_eq;

    use super::*;
    use crate::PaneFile;

    #[test]
    fn writes_a_comment_with_the_lines_as_git_has_them() -> Result<()> {
        let dir = tempfile::tempdir()?;
        git(dir.path(), &["init", "-q"])?;
        std::fs::write(dir.path().join("a"), "1\n2\n3\n4\n5\n")?;
        git(dir.path(), &["add", "."])?;
        git(dir.path(), &["commit", "-q", "-m", "a"])?;
        std::fs::write(dir.path().join("a"), "1\n2\nthree\n4\nfive\n")?;
        let repo = open_repo(dir.path())?;
        let write = |lines: FileLines| {
            let file = PaneFile {
                path: "a".into(),
                previous_path: None,
                side: DiffSide::Unstaged,
            };
            let on = DiffSelection::Changes(vec![(file, lines)]);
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
        let on = DiffSelection::Range {
            name: Some("pull request #7".into()),
            base: Some(base.clone()),
            last: last.clone(),
            files: vec![FileLines {
                path: "a".into(),
                changes: vec![added(2), added(3)],
                context: Vec::new(),
            }],
        };
        let repo = open_repo(dir.path())?;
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
        let gone = DiffSelection::Range {
            name: Some("pull request #7".into()),
            base: Some(base),
            last,
            files: vec![FileLines {
                path: "gone".into(),
                ..FileLines::default()
            }],
        };
        let comment = write_comment(&repo, &config::Git::default(), &gone, "why".into())?;
        assert_eq!(
            comment.files,
            [CommentedFile {
                path: "gone".into(),
                lines: String::new(),
                diff: String::new(),
            }],
            "a file whose changes were taken back"
        );
        Ok(())
    }
}
