use std::ffi::{OsStr, OsString};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::Arc;

use anyhow::{Context as _, Result, bail};
use gix::bstr::{BStr, ByteSlice};

use crate::command_log::{self, CommandLog};
use crate::paths::{as_spelled, exists, is_directory};
use crate::repo::repository_in;
use crate::stash::stash_ref;
use crate::{GitProgram, LockRecovery, lock_errors};

/// A git command to run in the working tree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitCommand {
    pub git: GitProgram,
    pub workdir: PathBuf,
    /// The arguments after `git`.
    pub args: Vec<OsString>,
    /// Environment variables to set for it.
    pub env: Vec<(String, String)>,
    /// What runs once a lock another git process held stops it.
    pub on_lock_error: LockRecovery,
    /// Whether it goes in the command log, as what changes something does, but for a background
    /// fetch.
    pub logged: bool,
    /// Whether `run` logs what it prints as it prints it, as lazygit's `StreamOutput` does for
    /// a commit, whose hooks can take a while.
    pub streams_output: bool,
}

impl GitCommand {
    pub(crate) fn with_env(mut self, env: &[(&str, &str)]) -> Self {
        let env = env
            .iter()
            .map(|(name, value)| (name.to_string(), value.to_string()));
        self.env.extend(env);
        self
    }

    /// What the command prints and how it exits, once no lock stops it (`on_lock_error`).
    pub(crate) fn output(&self) -> Result<Output> {
        self.output_given("")
    }

    /// What the command prints, failing unless it succeeds.
    pub(crate) fn stdout(&self) -> Result<Vec<u8>> {
        self.stdout_given("")
    }

    /// The line the command prints, failing unless it succeeds.
    pub(crate) fn line(&self) -> Result<String> {
        Ok(self.stdout()?.to_str_lossy().trim().to_owned())
    }

    /// As `stdout`, with `input` on the command's stdin.
    pub(crate) fn stdout_given(&self, input: &str) -> Result<Vec<u8>> {
        check_output(&self.args, self.output_given(input)?)
    }

    fn output_given(&self, input: &str) -> Result<Output> {
        self.log();
        lock_errors::retrying(
            self,
            |command| command.output_once(input),
            |result| match result {
                Ok(output) if !output.status.success() => {
                    Some(output.stderr.to_str_lossy().into_owned())
                }
                _ => None,
            },
        )
    }

    fn output_once(&self, input: &str) -> Result<Output> {
        let couldnt_run = || format!("couldn't run {}", self.display());
        let mut child = self
            .std_command()
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .with_context(couldnt_run)?;
        let mut stdin = child.stdin.take().context("git has no stdin")?;
        stdin.write_all(input.as_bytes())?;
        drop(stdin);
        child.wait_with_output().with_context(couldnt_run)
    }

    /// Another command, `args`, in the same working tree and environment, recovering as this
    /// one does.
    pub(crate) fn with_args(&self, args: impl IntoIterator<Item = impl Into<OsString>>) -> Self {
        Self {
            args: args.into_iter().map(Into::into).collect(),
            ..self.clone()
        }
    }

    /// The command as a shell would show it, for the user to see what ran.
    pub fn display(&self) -> String {
        format!("git {}", display_args(&self.args))
    }

    /// The command to run with the standard library.
    pub fn std_command(&self) -> Command {
        let mut command = self.git.command();
        command
            .current_dir(&self.workdir)
            .args(&self.args)
            .envs(self.env.iter().map(|(name, value)| (name, value)));
        command
    }

    /// Runs the command without a terminal, failing with what it printed, a hook's output
    /// among it, unless it succeeds, running it or what recovers it again where it failed for
    /// a lock (`on_lock_error`).
    pub fn run(&self) -> Result<()> {
        self.log();
        lock_errors::retrying(self, GitCommand::run_once, |result| {
            result.as_ref().err().map(|error| format!("{error:#}"))
        })
    }

    /// Logs the command to the command log, if it is `logged`.
    pub fn log(&self) {
        if self.logged {
            self.git.log().command(&self.args);
        }
    }

    /// Where what the command prints is logged, if it is `logged`.
    pub(crate) fn output_log(&self) -> CommandLog {
        if self.logged {
            self.git.log().clone()
        } else {
            CommandLog::default()
        }
    }

    fn run_once(&self) -> Result<()> {
        let (mut reader, writer) = std::io::pipe().context("couldn't make a pipe for git")?;
        // Both streams into one pipe keep a hook's output in the order it printed it.
        let mut child = self
            .std_command()
            .stdin(Stdio::null())
            .stdout(writer.try_clone()?)
            .stderr(writer)
            .spawn()
            .with_context(|| format!("couldn't run {}", self.display()))?;
        let mut output = Vec::new();
        let mut log = command_log::Output::new(if self.streams_output {
            self.output_log()
        } else {
            CommandLog::default()
        });
        let mut buffer = [0; 4096];
        loop {
            let read = match std::io::Read::read(&mut reader, &mut buffer) {
                Ok(0) => break,
                Ok(read) => read,
                Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(error) => return Err(error).context("reading git's output"),
            };
            let chunk = buffer.get(..read).unwrap_or_default();
            output.extend_from_slice(chunk);
            log.write(chunk, &[]);
        }
        log.finish(&[]);
        let status = child.wait()?;
        if !status.success() {
            let output = output.to_str_lossy();
            let output = output.trim();
            if output.is_empty() {
                bail!("{} failed: {status}", self.display());
            }
            bail!("{output}");
        }
        Ok(())
    }
}

/// The commands that show a diff, a commit or a log, which need nothing of the repository but
/// where it is, so that they can be made while it is busy.
#[derive(Debug, Clone)]
pub struct Commands {
    pub(crate) git: GitProgram,
    pub(crate) workdir: PathBuf,
    pub(crate) object_hash: gix::hash::Kind,
    pub(crate) composes_accents: bool,
}

impl Commands {
    pub fn workdir(&self) -> &Path {
        &self.workdir
    }

    /// The git they run.
    pub fn git(&self) -> &GitProgram {
        &self.git
    }

    /// As `Repo::reading`.
    pub(crate) fn reading(
        &self,
        args: impl IntoIterator<Item = impl Into<OsString>>,
    ) -> GitCommand {
        self.git.reading(&self.workdir, args)
    }

    /// As `Repo::writing`.
    pub(crate) fn writing(
        &self,
        args: impl IntoIterator<Item = impl Into<OsString>>,
    ) -> GitCommand {
        self.git.writing(&self.workdir, args)
    }

    /// git's `core.editor` as its config files set it. gix would fold `$GIT_EDITOR` in, which
    /// lazygit only turns to when `core.editor` is unset.
    pub fn core_editor(&self) -> Option<String> {
        let command = self.reading(["config", "--get", "core.editor"]);
        let editor = command.stdout().ok()?;
        Some(editor.to_str_lossy().trim().to_owned()).filter(|editor| !editor.is_empty())
    }

    /// What has changed in the file at `path` of `worktree`, one of the repository's, since
    /// `commit`, or the index, without context, to find where its lines are now.
    pub fn changes_since(
        &self,
        commit: Option<&str>,
        worktree: &Path,
        path: &Path,
    ) -> Result<String> {
        let mut args: Vec<OsString> = [
            "--no-optional-locks",
            "--literal-pathspecs",
            "diff",
            "--no-ext-diff",
            "--no-textconv",
            "--no-color",
            "--unified=0",
            "--inter-hunk-context=0",
        ]
        .map(OsString::from)
        .to_vec();
        args.extend(commit.map(OsString::from));
        args.extend(["--".into(), path.into()]);
        let mut command = self.git.reading(worktree, args);
        // It overrides `--unified`.
        command.env.push(("GIT_DIFF_OPTS".into(), String::new()));
        Ok(command.stdout()?.to_str_lossy().into_owned())
    }

    /// The `git diff` that shows `paths`: a file or directory, or a renamed file's new and
    /// previous paths, as lazygit gives them. Running it is the renderer's business.
    pub fn diff_command(
        &self,
        paths: &[&BStr],
        side: DiffSide,
        options: &DiffOptions,
    ) -> Result<GitCommand> {
        let mut args = diff_args(&["diff"], options);
        args.push(color_arg(options));
        args.extend(
            match side {
                DiffSide::Unstaged => &["--"][..],
                DiffSide::Staged => &["--cached", "--"],
                DiffSide::Untracked => &["--no-index", "--", "/dev/null"],
            }
            .iter()
            .map(OsString::from),
        );
        self.command_on_paths(args, paths)
    }

    /// The `git diff` of `paths`' unstaged changes, as `diff_command` gives it, but showing the
    /// untracked files in a directory among them as new files, which `git diff` alone leaves out
    /// and lazygit doesn't show. It reads a copy of the index that intends to add them, which has
    /// to outlive the command's run.
    pub fn unstaged_diff_command(
        &self,
        paths: &[&BStr],
        options: &DiffOptions,
    ) -> Result<(GitCommand, Option<IndexCopy>)> {
        let mut command = self.diff_command(paths, DiffSide::Unstaged, options)?;
        let mut directories = Vec::new();
        for path in paths {
            if is_directory(&self.workdir.join(gix::path::from_bstr(*path)?)) {
                directories.push(*path);
            }
        }
        if directories.is_empty() {
            return Ok((command, None));
        }
        let args = ["ls-files", "-z", "--others", "--exclude-standard", "--"];
        let listed = self
            .command_on_paths(args.map(OsString::from).to_vec(), &directories)?
            .stdout()?;
        let untracked: Vec<&BStr> = listed
            .split_str("\0")
            .filter(|path| !path.is_empty())
            .map(ByteSlice::as_bstr)
            .collect();
        if untracked.is_empty() {
            return Ok((command, None));
        }
        let index = IndexCopy::new(&self.workdir)?;
        let index_file = (
            "GIT_INDEX_FILE".to_owned(),
            index
                .path()
                .to_str()
                .context("a temporary path isn't UTF-8")?
                .to_owned(),
        );
        let args = ["add", "--intent-to-add", "--"];
        let mut intend = self.command_on_paths(args.map(OsString::from).to_vec(), &untracked)?;
        intend.env.push(index_file.clone());
        intend.stdout()?;
        command.env.push(index_file);
        Ok((command, Some(index)))
    }

    /// What stands in for the diff of the untracked directory at `path`, which git has none of:
    /// the status of the repository it is, as lazygit's `NestedRepositoryStatusCmdObj`, or the
    /// files in it, as its `UntrackedFilesCmdObj`. None if there is no directory.
    pub fn untracked_directory_command(&self, path: &BStr) -> Result<Option<GitCommand>> {
        let directory = self.workdir.join(gix::path::from_bstr(path)?);
        if !is_directory(&directory) {
            return Ok(None);
        }
        if !exists(&directory.join(".git")) {
            let args = ["ls-files", "--others", "--exclude-standard", "--"];
            let args = args.map(OsString::from).to_vec();
            return Ok(Some(self.command_on_paths(args, &[path])?));
        }
        let args = [
            "-c",
            "color.status=always",
            "-c",
            "advice.statusHints=false",
            "status",
        ];
        repository_in(&self.git, &directory)?;
        Ok(Some(self.git.reading_repository(&directory, args)))
    }

    /// The `git show` of commit `hash`, its stat then its patch, limited to `paths` if there are
    /// any, as lazygit's `ShowCmdObj`.
    pub fn show_command(
        &self,
        hash: &str,
        paths: &[&BStr],
        options: &DiffOptions,
    ) -> Result<GitCommand> {
        let mut args = diff_args(&["show"], options);
        args.extend([
            "--submodule".into(),
            color_arg(options),
            "--stat".into(),
            "--decorate".into(),
            "-p".into(),
            hash.into(),
            "--".into(),
        ]);
        self.command_on_paths(args, paths)
    }

    /// Opens `diff`, limited to `paths` if there are any, in the tool that git's config names, as
    /// lazygit's `OpenDiffToolCmdObj`. Unless it `is_of_one_file`, the tool gets directories to
    /// compare rather than one file after another.
    pub fn difftool_command(
        &self,
        diff: &ToolDiff,
        paths: &[&BStr],
        is_of_one_file: bool,
    ) -> Result<GitCommand> {
        let mut args: Vec<OsString> = vec!["difftool".into(), "--no-prompt".into()];
        if !is_of_one_file {
            args.push("--dir-diff".into());
        }
        match diff {
            ToolDiff::Unstaged => {}
            ToolDiff::Staged => args.push("--cached".into()),
            ToolDiff::WorkingTreeSince(reference) => args.push(reference.into()),
            ToolDiff::Commit(hash) => {
                let parent = format!("{hash}^");
                let find = ["rev-parse", "--verify", "--quiet", &parent];
                let has_parent = self.reading(find).stdout().is_ok();
                args.extend(self.diff_ends(has_parent.then_some(&parent), hash));
            }
            ToolDiff::Between { from, to } => args.extend(self.diff_ends(from.as_deref(), to)),
        }
        args.push("--".into());
        self.command_on_paths(args, paths)
    }

    /// The `git diff` of `paths` in commit `hash`, against its first parent or nothing for a
    /// root commit, as lazygit's `ShowFileDiffCmdObj`.
    pub fn commit_diff_command(
        &self,
        hash: &str,
        parent: Option<&str>,
        paths: &[&BStr],
        options: &DiffOptions,
    ) -> Result<GitCommand> {
        let mut args = diff_args(&["diff"], options);
        args.extend(["--submodule".into(), color_arg(options)]);
        args.extend(self.diff_ends(parent, hash));
        args.push("--".into());
        self.command_on_paths(args, paths)
    }

    /// The `git diff` from `parent`, or nothing for a range from the root, to commit `hash`: of all
    /// of it, its stat then its patch, as lazygit shows a range of commits, or the patch of `paths`,
    /// after its stat if `opens_with_stat`.
    pub fn range_diff_command(
        &self,
        parent: Option<&str>,
        hash: &str,
        paths: &[&BStr],
        opens_with_stat: bool,
        options: &DiffOptions,
    ) -> Result<GitCommand> {
        let mut args = diff_args(&["diff"], options);
        args.extend(["--submodule".into(), color_arg(options)]);
        args.extend(self.diff_ends(parent, hash));
        if opens_with_stat {
            args.extend(["--stat".into(), "-p".into()]);
        }
        args.push("--".into());
        self.command_on_paths(args, paths)
    }

    /// `parent`, or the empty tree, and `hash`, for git to diff.
    fn diff_ends(&self, parent: Option<&str>, hash: &str) -> [OsString; 2] {
        let parent =
            parent.map_or_else(|| self.object_hash.empty_tree().to_string(), str::to_owned);
        [parent.into(), hash.into()]
    }

    /// The stat and patch of stash entry `index`, untracked files included, as lazygit's
    /// `ShowStashEntryCmdObj`.
    pub fn stash_show_command(&self, index: usize, options: &DiffOptions) -> GitCommand {
        let mut args = diff_args(&["stash", "show"], options);
        args.extend([
            "-p".into(),
            "--stat".into(),
            "-u".into(),
            color_arg(options),
            stash_ref(index).into(),
        ]);
        self.reading(args)
    }

    /// The log of `branch`, or of every ref without one. It is in the format of lazygit's default
    /// log, but with each commit's parents after its hash and in the order of `--graph`, for
    /// `poorgit-renderer`'s `LogGraph` to draw one.
    pub fn log_command(&self, branch: Option<&str>) -> GitCommand {
        self.reading([
            "log",
            "--topo-order",
            "--parents",
            "--color=always",
            "--abbrev-commit",
            "--decorate",
            "--date=relative",
            "--pretty=medium",
            branch.unwrap_or("--all"),
            "--",
        ])
    }

    /// The log that `command` shows, a git command as the user's config has it. Without a shell, as
    /// in lazygit.
    pub fn configured_log_command(&self, command: &str) -> Result<GitCommand> {
        let words = shell_words::split(command).with_context(|| format!("reading {command:?}"))?;
        let Some(("git", args)) = words.split_first().map(|(git, args)| (git.as_str(), args))
        else {
            anyhow::bail!("{command:?} isn't a git command");
        };
        Ok(self.reading(args))
    }

    fn command_on_paths(&self, mut args: Vec<OsString>, paths: &[&BStr]) -> Result<GitCommand> {
        // As in `Repo::git_on_paths`.
        args.insert(0, "--literal-pathspecs".into());
        let paths = paths
            .iter()
            .map(|path| Ok(gix::path::from_bstr(*path)?.into_owned().into_os_string()))
            .collect::<Result<Vec<_>>>()?;
        let as_spelled = as_spelled(&args, &paths, self.composes_accents);
        args.splice(0..0, as_spelled.iter().map(OsString::from));
        let size: usize = paths.iter().map(|path| size_in_arguments(path)).sum();
        if size > PATHS_SIZE_LIMIT {
            let mut file = tempfile::NamedTempFile::new().context("couldn't make a file")?;
            file.write_all(&paths.join(OsStr::new("\0")).into_encoded_bytes())?;
            let (_, file) = file.keep().context("couldn't keep a file")?;
            args.splice(
                0..0,
                ["-c".into(), ON_PATHS.into(), "on-paths".into(), file.into()],
            );
        } else {
            args.extend(paths);
        }
        Ok(self.reading(args))
    }
}

/// How `git diff` shows a diff, as lazygit's `AddCommonDiffArgs` sets it up.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiffOptions {
    pub color: bool,
    /// Whether git runs `diff.external` (or `GIT_EXTERNAL_DIFF`) in place of its own diff.
    pub ext_diff: bool,
    pub context: u32,
    /// How alike two files must be, in percent, for one to be a rename of the other.
    pub rename_threshold: u32,
    pub ignore_whitespace: bool,
    /// More arguments, such as a `rawGit` renderer's `--color-words`.
    pub extra_args: Vec<String>,
    /// The order to show the files in, rather than by path.
    pub order: Option<Arc<OrderFile>>,
}

impl DiffOptions {
    /// These options without colour, external diff, extra arguments or ignoring whitespace, for a
    /// diff that patches are built from: as lazygit's plain diffs, whose context lines must match
    /// the file for the patch to apply.
    pub(crate) fn plain(&self) -> Self {
        Self {
            color: false,
            ext_diff: false,
            ignore_whitespace: false,
            extra_args: Vec::new(),
            ..self.clone()
        }
    }
}

/// Which of a path's changes a diff shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiffSide {
    Unstaged,
    Staged,
    Untracked,
}

/// What `Commands::difftool_command` opens the changes of.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ToolDiff {
    Unstaged,
    Staged,
    /// From a branch or commit to the files as they are.
    WorkingTreeSince(String),
    /// A commit, against its first parent.
    Commit(String),
    /// Two commits, `from` nothing for a root commit.
    Between {
        from: Option<String>,
        to: String,
    },
}

/// A copy of a repository's index, for a command that mustn't change the real one, deleted when
/// dropped.
#[derive(Debug)]
pub struct IndexCopy {
    directory: tempfile::TempDir,
}

impl IndexCopy {
    fn new(workdir: &Path) -> Result<Self> {
        let copy = Self {
            directory: tempfile::tempdir().context("couldn't make a directory")?,
        };
        let index = gix::discover(workdir)?.index_path();
        // A repository without commits may have no index yet, which git starts afresh.
        if index.is_file() {
            std::fs::copy(&index, copy.path()).context("couldn't copy the index")?;
        }
        Ok(copy)
    }

    fn path(&self) -> PathBuf {
        self.directory.path().join("index")
    }
}

/// Paths for git to show the files of a diff in the order of, deleted when dropped, which has to be
/// after the diff's command has run.
#[derive(Debug)]
pub struct OrderFile(tempfile::NamedTempFile);

impl OrderFile {
    pub fn new(paths: &[impl AsRef<[u8]>]) -> Result<Self> {
        let mut patterns = Vec::new();
        for path in paths {
            for &byte in path.as_ref() {
                match byte {
                    // A line is a pattern, or a comment if it starts with `#`.
                    b'\\' | b'*' | b'?' | b'[' | b'#' => patterns.extend([b'\\', byte]),
                    // It would end the pattern, and has no escape.
                    b'\n' => patterns.push(b'?'),
                    _ => patterns.push(byte),
                }
            }
            patterns.push(b'\n');
        }
        let mut file = tempfile::NamedTempFile::new().context("couldn't make an order file")?;
        file.write_all(&patterns)
            .context("couldn't write an order file")?;
        Ok(Self(file))
    }
}

impl PartialEq for OrderFile {
    fn eq(&self, other: &Self) -> bool {
        self.0.path() == other.0.path()
    }
}

impl Eq for OrderFile {}

/// Has `command`, a diff of `paths`, leave out what is in a directory that took the place of one of
/// them, or that one of them took the place of: a literal pathspec is of those files too.
pub(crate) fn only_files(command: &mut GitCommand, paths: &[&BStr]) -> Result<()> {
    let args = &mut command.args;
    args.retain(|arg| arg != "--literal-pathspecs");
    args.truncate(args.len().saturating_sub(paths.len()));
    let pathspec = |parts: &[&[u8]]| -> Result<OsString> {
        let pathspec = parts.concat();
        Ok(gix::path::from_bstr(pathspec.as_bstr())?
            .into_owned()
            .into())
    };
    for path in paths {
        args.push(pathspec(&[b":(literal)", path])?);
        // `?` matches them too. Not `<path>/`, which a submodule at the path matches.
        let mut escaped = path.to_vec();
        for byte in &mut escaped {
            if matches!(byte, b'\\' | b'*' | b'[') {
                *byte = b'?';
            }
        }
        args.push(pathspec(&[b":(exclude,glob)", &escaped, b"/**"])?);
    }
    Ok(())
}

/// How much of a command's arguments paths may take. macOS takes 1 MiB, the environment included.
pub(crate) const PATHS_SIZE_LIMIT: usize = 256 * 1024;

/// How much of a command's arguments `path` takes, with the pointer to it.
pub(crate) fn size_in_arguments(path: &OsStr) -> usize {
    path.len() + 1 + size_of::<usize>()
}

/// Runs git on the paths in a file, which it removes, as `git diff` can't read them from one. An
/// even number at a time keeps the two ends of a rename together where renames come first.
const ON_PATHS: &str = "alias.on-paths=!f() { exec 3<\"$1\" && rm \"$1\" && shift && \
                        xargs -0 -n 500 git \"$@\" <&3; }; f";

/// `git <subcommand>` with the options a diff is shown with, as lazygit's
/// `AddCommonDiffArgs`.
fn diff_args(subcommand: &[&str], options: &DiffOptions) -> Vec<OsString> {
    let mut args: Vec<OsString> = [
        // Rows are traced back to their file by stripping the prefix from its path, so there has
        // to be one. `diff.mnemonicPrefix` is left alone: its `i/` and `w/` are one component
        // too, and keep the prefixes the user asked for.
        "-c",
        "diff.noprefix=false",
        "-c",
        "diff.srcPrefix=a/",
        "-c",
        "diff.dstPrefix=b/",
    ]
    .iter()
    .chain(subcommand)
    .map(OsString::from)
    .collect();
    args.extend([
        if options.ext_diff {
            "--ext-diff".into()
        } else {
            "--no-ext-diff".into()
        },
        format!("--unified={}", options.context).into(),
        format!("--find-renames={}%", options.rename_threshold).into(),
    ]);
    if options.ignore_whitespace {
        args.push("--ignore-all-space".into());
    }
    if let Some(order) = &options.order {
        let mut arg = OsString::from("-O");
        arg.push(order.0.path());
        args.push(arg);
    }
    args.extend(options.extra_args.iter().map(OsString::from));
    args
}

fn color_arg(options: &DiffOptions) -> OsString {
    let color = if options.color { "always" } else { "never" };
    format!("--color={color}").into()
}

/// What has git print English, for what it says to be recognised.
pub(crate) const ENGLISH: [(&str, &str); 3] =
    [("LANG", "C"), ("LC_ALL", "C"), ("LC_MESSAGES", "C")];

/// Runs `run` with the environment that has git use an index of its own, empty at first, in place
/// of the repository's.
pub(crate) fn with_temporary_index<T>(run: impl FnOnce(&[(&str, &str)]) -> Result<T>) -> Result<T> {
    let directory = tempfile::tempdir().context("couldn't make a directory for an index")?;
    let index = directory.path().join("index");
    run(&[("GIT_INDEX_FILE", &index.to_string_lossy())])
}

/// `output`'s stdout, or an error with what git said unless it succeeded.
pub(crate) fn check_output(args: &[impl AsRef<OsStr>], output: Output) -> Result<Vec<u8>> {
    if !output.status.success() {
        bail!(
            "git {} failed: {}",
            display_args(args),
            failure_output(&output).to_str_lossy()
        );
    }
    Ok(output.stdout)
}

pub(crate) fn failure_output(output: &Output) -> &[u8] {
    // Some commands, such as a `stash pop` that conflicts, say why on stdout.
    match output.stderr.trim() {
        b"" => output.stdout.trim(),
        stderr => stderr,
    }
}

pub(crate) fn display_args(args: &[impl AsRef<OsStr>]) -> String {
    args.iter()
        .map(|arg| arg.as_ref().to_string_lossy())
        .collect::<Vec<_>>()
        .join(" ")
}
