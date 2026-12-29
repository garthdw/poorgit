//! The texts that a frontend copies to the clipboard and has to read first.

use anyhow::{Context as _, Result, ensure};
use poorgit_config as config;
use poorgit_diff::CustomPatch;
use poorgit_git::Repo;
use poorgit_git::bstr::BString;

use crate::DiffSelection;
use crate::files::DiffRange;
use crate::rebase;

/// A text to copy to the clipboard.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TextToCopy {
    /// The unified patch text of a custom patch.
    Patch(CustomPatch),
    /// The message of the commit whose hash this is.
    CommitMessage(String),
    /// The first paragraph of its message.
    CommitSubject(String),
    /// Its message below the subject.
    CommitBody(String),
    /// Its author, as `Name <email>`.
    CommitAuthor(String),
    /// The tags at it, a line each.
    CommitTags(String),
    /// What `git show` prints of it.
    CommitDiff(String),
    /// The changes to tracked files at these paths, or to all of them without any: those staged, or
    /// where none is, the unstaged ones.
    Changes(Vec<BString>),
    /// What changes at `paths`, or anywhere without any, over `range`.
    CommitFiles {
        range: DiffRange,
        paths: Vec<BString>,
    },
    /// The file at `path` as commit `hash` has it.
    FileContent { hash: String, path: BString },
    /// The lines selected in a diff.
    DiffLines {
        /// What is selected above the first file, such as the commit's message.
        above: String,
        selection: DiffSelection,
        /// Whether to copy a patch even of lines that need none.
        as_patch: bool,
    },
}

impl TextToCopy {
    /// What it is, as `<what> copied to clipboard` says.
    pub fn what(&self) -> &'static str {
        match self {
            Self::Patch(_) => "Patch",
            Self::CommitMessage(_) => "Commit message",
            Self::CommitSubject(_) => "Commit subject",
            Self::CommitBody(_) => "Commit message body",
            Self::CommitAuthor(_) => "Commit author",
            Self::CommitTags(_) => "Commit tags",
            Self::CommitDiff(_) => "Commit diff",
            Self::Changes(paths) | Self::CommitFiles { paths, .. } if paths.is_empty() => {
                "All files diff"
            }
            Self::Changes(_) | Self::CommitFiles { .. } => "File diff",
            Self::FileContent { .. } => "File content",
            Self::DiffLines { .. } => "Selected diff lines",
        }
    }

    /// What copying it is called, as `Change::action` calls a change.
    pub fn action(&self) -> &'static str {
        match self {
            Self::Patch(_) => "Copy patch to clipboard",
            Self::CommitMessage(_) => "Copy commit message to clipboard",
            Self::CommitSubject(_) => "Copy commit subject to clipboard",
            Self::CommitBody(_) => "Copy commit message body to clipboard",
            Self::CommitAuthor(_) => "Copy commit author to clipboard",
            Self::CommitTags(_) => "Copy commit tags to clipboard",
            Self::CommitDiff(_) => "Copy commit diff to clipboard",
            Self::Changes(_) | Self::CommitFiles { .. } => "Copy file diff to clipboard",
            Self::FileContent { .. } => "Copy file content to clipboard",
            Self::DiffLines { .. } => "Copy selected text to clipboard",
        }
    }

    pub(crate) fn read(&self, repo: &Repo, git: &config::Git) -> Result<String> {
        let text = match self {
            Self::Patch(patch) => return rebase::patch_text(repo, git, patch, false),
            Self::CommitMessage(hash) => repo.history().message(hash)?,
            Self::CommitSubject(hash) => repo.history().subject(hash)?,
            Self::CommitAuthor(hash) => repo.history().author(hash)?,
            Self::CommitTags(hash) => {
                let tags = repo.tags().at(hash)?;
                ensure!(!tags.is_empty(), "Commit has no tags");
                tags
            }
            Self::CommitBody(hash) => {
                let message = repo.history().message(hash)?;
                let (_, body) = message.split_once('\n').unwrap_or_default();
                ensure!(!body.trim().is_empty(), "Commit has no message body");
                body.trim().to_owned()
            }
            Self::CommitDiff(hash) => repo.diffs().shown_commit(hash)?,
            Self::Changes(paths) => repo.diffs().shown_changes(paths)?,
            Self::CommitFiles {
                range: (from, to),
                paths,
            } => repo.diffs().shown_range(from.as_deref(), to, paths)?,
            Self::FileContent { hash, path } => {
                String::from_utf8(repo.history().content_at(hash, path.as_ref())?)
                    .context("Can't copy a file that isn't text")?
            }
            Self::DiffLines {
                above,
                selection,
                as_patch,
            } => {
                let lines = poorgit_diff::text_to_copy(&selection.diffs(repo, git)?, *as_patch)
                    .context("The diff has changed since it was shown")?;
                format!("{above}{lines}")
            }
        };
        ensure!(!text.is_empty(), "Nothing to copy");
        Ok(text)
    }
}

#[cfg(test)]
mod tests {
    use poorgit_git::test_support::{git, repo_with};
    use pretty_assertions::assert_eq;

    use super::*;

    #[test]
    fn reads_what_each_copies() -> Result<()> {
        let (dir, repo) = repo_with("one\n", "two\n")?;
        let path = dir.path();
        let read = |text: TextToCopy| {
            (text.read(&repo, &config::Git::default())).map_err(|error| error.to_string())
        };
        let changed = |text: TextToCopy| {
            read(text).map(|diff| {
                let lines =
                    (diff.lines()).filter(|line| line.len() == 4 && line.starts_with(['+', '-']));
                lines.map(str::to_owned).collect::<Vec<_>>()
            })
        };
        let file1 = || vec![BString::from("file1")];
        let changes = |lines: &[&str]| Ok(lines.iter().map(|&line| line.to_owned()).collect());

        assert_eq!(
            changed(TextToCopy::Changes(file1())),
            changes(&["-one", "+two"])
        );
        git(path, &["add", "."])?;
        std::fs::write(path.join("file1"), "six\n")?;
        let staged = changes(&["-one", "+two"]);
        assert_eq!(changed(TextToCopy::Changes(file1())), staged);
        assert_eq!(changed(TextToCopy::Changes(Vec::new())), staged);
        let elsewhere = TextToCopy::Changes(vec!["other".into()]);
        assert_eq!(read(elsewhere), Err("Nothing to copy".into()));

        git(path, &["commit", "-q", "-m", "subject\n\nbody\nmore"])?;
        let head = git(path, &["rev-parse", "HEAD"])?.trim().to_owned();
        let first = git(path, &["rev-parse", "HEAD~"])?.trim().to_owned();
        assert_eq!(
            read(TextToCopy::CommitMessage(head.clone())),
            Ok("subject\n\nbody\nmore".into())
        );
        assert_eq!(
            read(TextToCopy::CommitBody(head.clone())),
            Ok("body\nmore".into())
        );
        assert_eq!(
            read(TextToCopy::CommitBody(first.clone())),
            Err("Commit has no message body".into())
        );
        assert_eq!(
            read(TextToCopy::CommitSubject(head.clone())),
            Ok("subject".into())
        );
        let author = git(path, &["show", "-s", "--format=%an <%ae>"])?;
        assert_eq!(
            read(TextToCopy::CommitAuthor(head.clone())),
            Ok(author.trim().into())
        );
        assert_eq!(
            read(TextToCopy::CommitTags(head.clone())),
            Err("Commit has no tags".into())
        );
        git(path, &["tag", "v1"])?;
        git(path, &["tag", "v2", "-m", "annotated"])?;
        assert_eq!(
            read(TextToCopy::CommitTags(head.clone())),
            Ok("v1\nv2".into())
        );
        let lines = |line| TextToCopy::DiffLines {
            above: String::new(),
            selection: DiffSelection::Range {
                name: None,
                base: None,
                last: head.clone(),
                files: vec![poorgit_diff::FileLines {
                    path: "file1".into(),
                    changes: vec![poorgit_diff::ChangeLine {
                        line,
                        deleted: false,
                    }],
                    context: Vec::new(),
                }],
            },
            as_patch: false,
        };
        assert_eq!(read(lines(1)), Ok("two\n".into()));
        assert_eq!(
            read(lines(7)),
            Err("The diff has changed since it was shown".into())
        );
        let shown = read(TextToCopy::CommitDiff(head.clone()));
        assert!(shown.is_ok_and(|shown| {
            shown.starts_with(&format!("commit {head}")) && shown.contains("-one\n+two\n")
        }));
        let range = |from: Option<&String>, paths| TextToCopy::CommitFiles {
            range: (from.cloned(), head.clone()),
            paths,
        };
        assert_eq!(changed(range(Some(&first), file1())), staged);
        assert_eq!(changed(range(None, Vec::new())), changes(&["+two"]));
        assert_eq!(
            read(TextToCopy::FileContent {
                hash: first,
                path: "file1".into()
            }),
            Ok("one\n".into())
        );
        Ok(())
    }
}
