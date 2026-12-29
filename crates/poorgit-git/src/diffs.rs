use anyhow::{Context as _, Result, bail};
use gix::bstr::{BStr, BString, ByteSlice};

use crate::command::{display_args, only_files};
use crate::{DiffOptions, DiffSide, Repo, short_hash};

impl Repo {
    /// The diff of the files at `paths` on `side` as git prints it for patches to be built from:
    /// with the options it is shown with, but no colour, external diff or extra arguments.
    pub fn plain_diff(
        &self,
        paths: &[&BStr],
        side: DiffSide,
        options: &DiffOptions,
    ) -> Result<String> {
        let mut command = self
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
        Ok(self.reading(args).stdout()?.to_str_lossy().into_owned())
    }

    /// The diff of the changes to tracked files at `paths`, or to all of them without any, to
    /// copy: those staged, or where none is, the unstaged ones.
    pub fn shown_changes(&self, paths: &[BString]) -> Result<String> {
        let staged = self.shown_diff(&["--cached"], paths)?;
        if staged.is_empty() {
            self.shown_diff(&[], paths)
        } else {
            Ok(staged)
        }
    }

    /// The diff of `paths`, or of everything without any, from commit `from`, or from nothing, to
    /// commit `to`, to copy.
    pub fn shown_range(&self, from: Option<&str>, to: &str, paths: &[BString]) -> Result<String> {
        let from = from.map_or_else(|| self.empty_tree(), str::to_owned);
        self.shown_diff(&[&from, to], paths)
    }

    fn shown_diff(&self, of: &[&str], paths: &[BString]) -> Result<String> {
        let mut args = vec!["-c", "diff.noprefix=false", "diff"];
        args.extend(["--no-color", "--no-ext-diff"]);
        args.extend(of);
        args.push("--");
        let everything = [BString::from(".")];
        let paths = if paths.is_empty() { &everything } else { paths };
        let diff = self.git_on_paths(self.reading(&args), paths)?;
        Ok(diff.to_str_lossy().into_owned())
    }

    /// The file at `path` as commit `hash` has it.
    pub fn content_at(&self, hash: &str, path: &BStr) -> Result<Vec<u8>> {
        let entry = (self.find_commit(hash)?.tree()?).lookup_entry(path.split_str("/"))?;
        let entry = entry.with_context(|| format!("{path} isn't in {}", short_hash(hash)))?;
        Ok(entry.object()?.detach().data)
    }
}
