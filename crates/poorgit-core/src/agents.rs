//! Writing diff comments and finding or messaging coding agents.

use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result};
use poorgit_agents::{Agent, Comment, CommentedFile, Place, Via};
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
            let diffs = with_diffs(files, |paths| {
                repo.commit_plain_diffs(hash, paths, &options)
            })?;
            (format!("commit {hash}"), diffs)
        }
        CommentOn::Range {
            name,
            base,
            last,
            files,
        } => {
            let diffs = with_diffs(files, |paths| {
                repo.range_plain_diffs(base, last, paths, &options)
            })?;
            let of = format!("{name} (git diff {base} {last})");
            (of, diffs)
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

/// The coding agents found, by how likely they are to know about the repository's changes.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Agents {
    /// Those in the repository's worktrees, the one open first.
    pub in_repository: Vec<Agent>,
    /// Those in a folder that has the worktree in it, or beside it.
    pub nearby: Vec<Agent>,
    pub elsewhere: Vec<Agent>,
    /// Why some agents may be missing.
    pub problems: Vec<String>,
}

impl Agents {
    /// The one to offer first. One outside the repository may have nothing to do with it, so it is
    /// never assumed.
    pub fn likeliest(&self) -> Option<&Agent> {
        self.in_repository.first()
    }

    pub fn iter(&self) -> impl Iterator<Item = &Agent> {
        (self.in_repository.iter())
            .chain(&self.nearby)
            .chain(&self.elsewhere)
    }

    fn add(&mut self, agent: Agent) {
        let group = match agent.place {
            Place::Worktree | Place::OtherWorktree => &mut self.in_repository,
            Place::Nearby => &mut self.nearby,
            Place::Elsewhere => &mut self.elsewhere,
        };
        group.push(agent);
    }
}

/// Finds running agents for `workdir` and `worktrees`, plus the configured agent commands.
pub fn find_agents(
    workdir: &Path,
    worktrees: &[PathBuf],
    configured: &[config::AgentCommand],
) -> Agents {
    let found = poorgit_agents::find(workdir, worktrees);
    let configured = configured.iter().map(|agent| Agent {
        name: agent.name.clone(),
        cwd: workdir.to_owned(),
        place: Place::Worktree,
        status: None,
        via: Via::Command(agent.command.clone()),
    });
    grouped(found.agents.into_iter().chain(configured), found.problems)
}

fn grouped(agents: impl Iterator<Item = Agent>, problems: Vec<String>) -> Agents {
    let mut grouped = Agents {
        problems,
        ..Agents::default()
    };
    agents.for_each(|agent| grouped.add(agent));
    grouped.in_repository.sort_by_key(|agent| agent.place);
    grouped
}

#[cfg(test)]
mod tests {
    use anyhow::Result;
    use poorgit_git::test_support::git;
    use pretty_assertions::assert_eq;

    use super::*;

    #[test]
    fn offers_an_agent_in_the_repository_first_and_none_outside_it() {
        let agents = |places: &[Place]| {
            let agents = places.iter().map(|&place| Agent {
                name: format!("{place:?}"),
                cwd: "/repo".into(),
                place,
                status: None,
                via: Via::ClaudeInbox(7),
            });
            grouped(agents, Vec::new())
        };
        let first = |agents: &Agents| agents.likeliest().map(|agent| agent.place);
        let (here, other) = (Place::Worktree, Place::OtherWorktree);
        let all = agents(&[Place::Elsewhere, other, Place::Nearby, here]);
        assert_eq!(first(&all), Some(here));
        assert_eq!(
            [&all.in_repository, &all.nearby, &all.elsewhere].map(Vec::len),
            [2, 1, 1]
        );
        assert_eq!(first(&agents(&[Place::Nearby, other])), Some(other));
        assert_eq!(first(&agents(&[Place::Elsewhere, Place::Nearby])), None);
    }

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
        let gone = CommentOn::Range {
            name: "pull request #7".into(),
            base,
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
