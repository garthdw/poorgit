use anyhow::Result;

use crate::{GitCommand, Repo};

/// How amending a commit's attribute changes its authors, as lazygit's amend attribute menu
/// offers: its `ResetAuthor`, `SetAuthor` and `AddCoAuthor`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AuthorChange {
    /// Makes the author whoever commits, now.
    Reset,
    /// Makes the author this, `Name <email>`.
    Set(String),
    /// Adds a `Co-authored-by:` trailer naming this, `Name <email>`.
    AddCoAuthor(String),
}

/// Making commits, and rewording and amending the last one.
#[derive(Clone, Copy)]
pub struct RepoCommits<'repo> {
    repo: &'repo Repo,
}

impl Repo {
    /// Making commits.
    pub fn commits(&self) -> RepoCommits<'_> {
        RepoCommits { repo: self }
    }
}

impl RepoCommits<'_> {
    /// Commits the index with `summary` and `description`, as lazygit's `CommitCmdObj`.
    pub fn create_command(&self, summary: &str, description: &str, skip_hooks: bool) -> GitCommand {
        let mut args = vec!["commit"];
        if skip_hooks {
            args.push("--no-verify");
        }
        args.extend(["-m", summary]);
        if !description.is_empty() {
            args.extend(["-m", description]);
        }
        GitCommand {
            streams_output: true,
            ..self.repo.writing(&args)
        }
    }

    /// Adds the index to the last commit, keeping its message.
    pub fn amend_command(&self) -> GitCommand {
        let args = [
            "commit",
            "--amend",
            "--no-edit",
            "--allow-empty",
            "--allow-empty-message",
        ];
        GitCommand {
            streams_output: true,
            ..self.repo.writing(args)
        }
    }

    /// Amends `HEAD`, which commit `hash` was, with `attribute`, keeping the rest, as lazygit's
    /// `ResetAuthor`, `SetAuthor` and `AddCoAuthor`.
    pub fn amend_attribute_command(
        &self,
        hash: &str,
        attribute: &AuthorChange,
    ) -> Result<GitCommand> {
        let keep = ["commit", "--allow-empty", "--only", "--amend"];
        let args: Vec<String> = match attribute {
            AuthorChange::Reset => ["--allow-empty-message", "--no-edit", "--reset-author"]
                .iter()
                .map(ToString::to_string)
                .collect(),
            AuthorChange::Set(author) => vec![
                "--allow-empty-message".into(),
                "--no-edit".into(),
                format!("--author={author}"),
            ],
            AuthorChange::AddCoAuthor(author) => {
                let message = self.repo.history().message(hash)?;
                vec!["-m".into(), with_co_author(&message, author)]
            }
        };
        Ok(self
            .repo
            .writing(keep.iter().map(ToString::to_string).chain(args)))
    }

    /// Commits the index with a message written in git's editor, which starts with `message` if
    /// there is one.
    pub fn create_in_editor_command(&self, message: Option<&str>, skip_hooks: bool) -> GitCommand {
        let mut args = vec!["commit"];
        if skip_hooks {
            args.push("--no-verify");
        }
        args.extend(editing(message));
        self.repo.writing(args)
    }

    /// Rewords `HEAD`, keeping what it changes, as lazygit's `RewordLastCommit`.
    pub fn reword_head_command(&self, summary: &str, description: &str) -> GitCommand {
        let mut args = vec![
            "commit",
            "--allow-empty",
            "--amend",
            "--only",
            "-m",
            summary,
        ];
        if !description.is_empty() {
            args.extend(["-m", description]);
        }
        self.repo.writing(&args)
    }

    /// Rewords `HEAD` in git's editor, which starts with `message`, or with the one it has.
    pub fn reword_head_in_editor_command(&self, message: Option<&str>) -> GitCommand {
        let mut args = vec!["commit", "--allow-empty", "--amend", "--only"];
        args.extend(crate::commits::editing(message));
        self.repo.writing(args)
    }

    /// Commits the index as a `fixup!` of `hash`.
    pub fn fixup_command(&self, hash: &str) -> GitCommand {
        self.repo.writing(["commit", &format!("--fixup={hash}")])
    }

    /// Commits an `amend!` of commit `hash`, giving it the message `summary` and `description`,
    /// with the index's changes if `with_changes`, as lazygit's `CreateAmendCommit`.
    pub fn amend_commit_command(
        &self,
        hash: &str,
        summary: &str,
        description: &str,
        with_changes: bool,
    ) -> Result<GitCommand> {
        let original = self.repo.history().message(hash)?;
        let amend = format!("amend! {}", original.lines().next().unwrap_or_default());
        let message = if description.is_empty() {
            summary.to_owned()
        } else {
            format!("{summary}\n\n{description}")
        };
        let mut args = vec!["commit", "-m", &amend, "-m", &message];
        if !with_changes {
            args.extend(["--only", "--allow-empty"]);
        }
        Ok(self.repo.writing(&args))
    }
}

pub(crate) fn with_co_author(message: &str, author: &str) -> String {
    let (subject, body) = message.split_once('\n').unwrap_or((message, ""));
    let body = body_with_co_author(body, author);
    format!("{}\n\n{body}", subject.trim())
}

/// A commit message's `body` with a `Co-authored-by:` trailer for `author` after the others, or
/// after a blank line, as lazygit's `AddCoAuthorToDescription`.
pub fn body_with_co_author(body: &str, author: &str) -> String {
    let body = body.trim();
    let separator = match body.lines().last() {
        None => "",
        Some(last) if last.starts_with("Co-authored-by:") => "\n",
        Some(_) => "\n\n",
    };
    format!("{body}{separator}Co-authored-by: {author}")
}

/// The arguments that have `git commit` open its editor on `message`, if there is one, rather
/// than on what it would start with.
pub(crate) fn editing(message: Option<&str>) -> Vec<&str> {
    message.map_or_else(Vec::new, |message| vec!["--edit", "-m", message])
}
