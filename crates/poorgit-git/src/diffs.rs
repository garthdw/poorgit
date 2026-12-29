use anyhow::{Context as _, Result, bail};
use gix::bstr::{BStr, BString, ByteSlice};

use crate::CommitChanges;
use crate::command::{display_args, only_files};
use crate::{DiffOptions, DiffSide, Repo};

/// Diffs as git prints them, to build patches from or to copy.
#[derive(Clone, Copy)]
pub struct RepoDiffs<'repo> {
    repo: &'repo Repo,
}

impl Repo {
    /// Diffs as git prints them.
    pub fn diffs(&self) -> RepoDiffs<'_> {
        RepoDiffs { repo: self }
    }
}

impl RepoDiffs<'_> {
    /// The diff of the files at `paths` on `side` as git prints it for patches to be built from:
    /// with the options it is shown with, but no colour, external diff or extra arguments.
    pub fn plain(&self, paths: &[&BStr], side: DiffSide, options: &DiffOptions) -> Result<String> {
        let mut command = self
            .repo
            .commands()
            .diff_command(paths, side, &options.plain())?;
        // `--no-index` takes files, not pathspecs.
        if side != DiffSide::Untracked {
            only_files(&mut command, paths)?;
        }
        let output = command.output()?;
        // `--no-index` exits with 1 when the files differ, as an untracked file does from nothing.
        let differs = side == DiffSide::Untracked && output.status.code() == Some(1);
        if !output.status.success() && !differs {
            bail!(
                "git {} failed: {}",
                display_args(&command.args),
                output.stderr.to_str_lossy().trim()
            );
        }
        String::from_utf8(output.stdout).context("can't build a patch from a diff that isn't UTF-8")
    }

    /// What `git show` prints of commit `hash`, to copy.
    pub fn shown_commit(&self, hash: &str) -> Result<String> {
        let args = ["show", "--no-color", "--no-ext-diff", hash, "--"];
        Ok(self
            .repo
            .reading(args)
            .stdout()?
            .to_str_lossy()
            .into_owned())
    }

    /// The diff of the changes to tracked files at `paths`, or to all of them without any, to
    /// copy: those staged, or where none is, the unstaged ones.
    pub fn shown_changes(&self, paths: &[BString]) -> Result<String> {
        let staged = self.shown(&["--cached"], paths)?;
        if staged.is_empty() {
            self.shown(&[], paths)
        } else {
            Ok(staged)
        }
    }

    /// The diff of `paths`, or of everything without any, from commit `from`, or from nothing, to
    /// commit `to`, to copy.
    pub fn shown_range(&self, from: Option<&str>, to: &str, paths: &[BString]) -> Result<String> {
        let from = from.map_or_else(|| self.repo.empty_tree(), str::to_owned);
        self.shown(&[&from, to], paths)
    }

    fn shown(&self, of: &[&str], paths: &[BString]) -> Result<String> {
        let mut args = vec!["-c", "diff.noprefix=false", "diff"];
        args.extend(["--no-color", "--no-ext-diff"]);
        args.extend(of);
        args.push("--");
        let everything = [BString::from(".")];
        let paths = if paths.is_empty() { &everything } else { paths };
        let diff = self.repo.git_on_paths(self.repo.reading(&args), paths)?;
        Ok(diff.to_str_lossy().into_owned())
    }

    /// The diffs of the files at `paths` in commit `hash`, from its first parent or from
    /// nothing for a root commit, as git prints them for patches to be built from. A file the
    /// commit renamed is diffed along with its previous path, so that git diffs it as the rename
    /// the commit's diffs show, whose lines a patch is built from. A path the commit doesn't
    /// change, such as a stash entry's untracked file, is an error.
    pub fn plain_of_commit(
        &self,
        hash: &str,
        paths: &[&BStr],
        options: &DiffOptions,
    ) -> Result<Vec<String>> {
        let changes = self.repo.history().files(hash, options.rename_threshold)?;
        self.plain_of_changes(&changes, hash, paths, options)
    }
    /// The diffs of the files at `paths` from commit `base`, or from nothing, to commit `hash`, as
    /// `commit_plain_diffs` gives those of one commit.
    pub fn plain_of_range(
        &self,
        base: Option<&str>,
        hash: &str,
        paths: &[&BStr],
        options: &DiffOptions,
    ) -> Result<Vec<String>> {
        let changes = self
            .repo
            .history()
            .changes_between(base, hash, options.rename_threshold)?;
        self.plain_of_changes(&changes, hash, paths, options)
    }
    fn plain_of_changes(
        &self,
        changes: &CommitChanges,
        hash: &str,
        paths: &[&BStr],
        options: &DiffOptions,
    ) -> Result<Vec<String>> {
        paths
            .iter()
            .map(|&path| {
                let file = changes
                    .files
                    .iter()
                    .find(|file| file.path == path)
                    .with_context(|| {
                        let from = changes
                            .parent
                            .as_deref()
                            .map_or("nothing", crate::short_hash);
                        let to = crate::short_hash(hash);
                        format!("{path} isn't among the files changed from {from} to {to}")
                    })?;
                let paths: Vec<&BStr> = file.paths().collect();
                let mut command = self.repo.commands().commit_diff_command(
                    hash,
                    changes.parent.as_deref(),
                    &paths,
                    &options.plain(),
                )?;
                crate::command::only_files(&mut command, &paths)?;
                let output = command.stdout()?;
                String::from_utf8(output)
                    .context("can't build a patch from a diff that isn't UTF-8")
            })
            .collect()
    }

    /// The diff from `HEAD` to commit `hash`, to apply as a patch.
    pub fn from_head_to(&self, hash: &str) -> Result<String> {
        let range = format!("HEAD..{hash}");
        let output = self
            .repo
            .reading([
                "-c",
                "diff.noprefix=false",
                "diff",
                "--no-ext-diff",
                "--no-color",
                range.as_ref(),
            ])
            .stdout()?;
        String::from_utf8(output).context("can't move a patch whose diff isn't UTF-8")
    }
}
