use std::collections::{BTreeMap, HashSet};
use std::ffi::{OsStr, OsString};
use std::fmt;
use std::hash::{DefaultHasher, Hash as _, Hasher as _};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::{Arc, Mutex, OnceLock};

use anyhow::{Context as _, Result, anyhow, bail};
use gix::bstr::{BStr, BString, ByteSlice};
use gix::status::index_worktree;
use gix::status::plumbing::index_as_worktree::{Change, Conflict as StageConflict, EntryStatus};

/// Paths are bytes, as git has them, so a path that isn't UTF-8 can still be staged.
pub use gix::bstr;

mod bisect;
pub mod command_log;
mod commit_files;
mod commit_moves;
mod conflict_picker;
mod conflicts;
mod discard;
mod fixup_base;
mod generated;
mod history;
mod lock_errors;
mod merge;
mod patches;
mod rebase;
mod recent_repositories;
mod reset;
mod sequencer;
mod since;
mod staging;
mod submodules;
mod sync;
pub mod undo;
mod watch;
mod worktrees;

#[cfg(any(test, feature = "test-support"))]
pub mod test_support {
    //! git for tests, with none of the user's config and a fixed author.

    use std::collections::HashMap;
    use std::io::Write as _;
    use std::path::{Path, PathBuf};
    use std::process::{Command, Stdio};
    use std::sync::{Arc, Mutex, Once, PoisonError};

    use anyhow::{Context as _, Result, ensure};
    use poorgit_platform::command;

    use crate::{Branch, Commit, CommitStatus, Repo, git_program};

    pub const ISOLATED: [(&str, &str); 6] = [
        (
            "GIT_CONFIG_GLOBAL",
            concat!(env!("CARGO_MANIFEST_DIR"), "/src/test_support.gitconfig"),
        ),
        ("GIT_CONFIG_NOSYSTEM", "1"),
        ("GIT_AUTHOR_NAME", "poorgit"),
        ("GIT_AUTHOR_EMAIL", "poorgit@example.com"),
        ("GIT_COMMITTER_NAME", "poorgit"),
        ("GIT_COMMITTER_EMAIL", "poorgit@example.com"),
    ];

    /// Isolates the git commands `Repo` runs itself, which can't be given `ISOLATED` one by one,
    /// from the user's config.
    pub fn isolate() {
        static ONCE: Once = Once::new();
        ONCE.call_once(|| {
            for (name, value) in ISOLATED {
                // SAFETY: tests only read the environment, and run git, through std, which locks
                // it.
                unsafe { std::env::set_var(name, value) };
            }
        });
    }

    /// git in `dir`, isolated.
    pub fn git_command(dir: &Path) -> Command {
        let mut command = command(git_program());
        command.current_dir(dir).envs(ISOLATED);
        command
    }

    /// A commit with nothing said of it but its parents.
    pub fn blank_commit(hash: &str, parents: &[&str]) -> Commit {
        Commit {
            hash: hash.into(),
            subject: String::new(),
            author_name: String::new(),
            author_email: String::new(),
            timestamp: 0,
            parents: parents.iter().map(|&parent| parent.into()).collect(),
            tags: Vec::new(),
            status: CommitStatus::Unpushed,
            action: None,
            off_head: false,
            renamed_paths: Vec::new(),
        }
    }

    /// A branch at commit `hash`, neither checked out nor tracking another.
    pub fn blank_branch(name: &str, hash: &str) -> Branch {
        Branch {
            name: name.into(),
            hash: hash.into(),
            head: false,
            detached: false,
            timestamp: 0,
            upstream: None,
        }
    }

    /// Runs git in `dir`, failing unless it succeeds, and gives its stdout.
    pub fn git(dir: &Path, args: &[&str]) -> Result<String> {
        let output = git_command(dir).args(args).output()?;
        ensure!(
            output.status.success(),
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        Ok(String::from_utf8(output.stdout)?)
    }

    fn copy_dir(src: &Path, dst: &Path) -> Result<()> {
        std::fs::create_dir_all(dst)?;
        for entry in std::fs::read_dir(src)? {
            let entry = entry?;
            let file_type = entry.file_type()?;
            let to = dst.join(entry.file_name());
            if file_type.is_dir() {
                copy_dir(&entry.path(), &to)?;
            } else if file_type.is_symlink() {
                let target = std::fs::read_link(entry.path())?;
                #[cfg(unix)]
                std::os::unix::fs::symlink(target, to)?;
                #[cfg(not(unix))]
                anyhow::bail!("symlinks are not supported in seed_repo on this platform");
            } else {
                std::fs::copy(entry.path(), to)?;
            }
        }
        Ok(())
    }

    /// A fresh repository copied from one built once with `build` under `key`.
    pub fn seed_repo(
        key: &str,
        build: impl FnOnce(&Path) -> Result<()>,
    ) -> Result<tempfile::TempDir> {
        type SeedSlot = Arc<Mutex<Option<PathBuf>>>;
        static SEEDS: Mutex<Option<HashMap<String, SeedSlot>>> = Mutex::new(None);
        let entry = {
            let mut seeds = SEEDS.lock().unwrap_or_else(PoisonError::into_inner);
            seeds
                .get_or_insert_with(HashMap::new)
                .entry(key.to_owned())
                .or_insert_with(|| Arc::new(Mutex::new(None)))
                .clone()
        };
        let seed_path = {
            let mut slot = entry.lock().unwrap_or_else(PoisonError::into_inner);
            if let Some(existing) = slot.as_ref() {
                existing.clone()
            } else {
                let created = tempfile::tempdir()?;
                build(created.path())?;
                let kept = created.keep();
                *slot = Some(kept.clone());
                kept
            }
        };
        let copy = tempfile::tempdir()?;
        copy_dir(&seed_path, copy.path())?;
        Ok(copy)
    }

    /// The repository at `path`.
    pub fn open_repo(path: &Path) -> Result<Repo> {
        Repo::open(path)
    }

    /// A repository with `file1` committed as `before`, then changed to `after`.
    pub fn repo_with(before: &str, after: &str) -> Result<(tempfile::TempDir, Repo)> {
        let key = format!("repo_with:{before}");
        let dir = seed_repo(&key, |path| {
            git(path, &["init", "-q", "-b", "main"])?;
            std::fs::write(path.join("file1"), before)?;
            git(path, &["add", "file1"])?;
            git(path, &["commit", "-q", "-m", "one"])?;
            Ok(())
        })?;
        std::fs::write(dir.path().join("file1"), after)?;
        let repo = open_repo(dir.path())?;
        Ok((dir, repo))
    }

    /// A repository on `main` with `commits` commits.
    pub fn repo_with_commits(commits: usize) -> Result<tempfile::TempDir> {
        let key = format!("repo_with_commits:{commits}");
        seed_repo(&key, |path| {
            git(path, &["init", "-q", "-b", "main"])?;
            let mut import = git_command(path)
                .args(["fast-import", "--quiet"])
                .stdin(Stdio::piped())
                .spawn()?;
            let mut stream = String::new();
            for commit in 1..=commits {
                stream.push_str(&format!(
                    "commit refs/heads/main\ncommitter poorgit <poorgit@example.com> {commit} +0000\n\
                     data <<END\n{commit}\nEND\n\n"
                ));
            }
            import
                .stdin
                .take()
                .context("no stdin for fast-import")?
                .write_all(stream.as_bytes())?;
            ensure!(import.wait()?.success(), "fast-import failed");
            git(path, &["reset", "-q", "--hard"])?;
            Ok(())
        })
    }

    /// Runs `check` on several of `cases` at once, for a test that would otherwise take longer than
    /// all the others together. Each case needs a repository of its own.
    pub fn check_each<Case: Send>(
        cases: impl IntoIterator<Item = Case>,
        check: impl Fn(Case) -> Result<()> + Sync,
    ) -> Result<()> {
        let cases = Mutex::new(cases.into_iter().collect::<Vec<_>>());
        let next = || cases.lock().unwrap_or_else(PoisonError::into_inner).pop();
        std::thread::scope(|scope| {
            let workers: Vec<_> = (0..4)
                .map(|_| scope.spawn(|| std::iter::from_fn(next).try_for_each(&check)))
                .collect();
            workers.into_iter().try_for_each(|worker| {
                worker
                    .join()
                    .unwrap_or_else(|panic| std::panic::resume_unwind(panic))
            })
        })
    }

    /// Paths in the directory `many`, together longer than macOS takes as the arguments of a
    /// command. Each is long, as creating the files is what takes a test its time.
    pub fn more_paths_than_one_command_takes() -> Vec<String> {
        let directory = ["d".repeat(200), "d".repeat(200), "d".repeat(200)].join("/");
        (0..1400)
            .map(|n| format!("many/{directory}/{n:0>200}"))
            .collect()
    }

    /// Writes `contents` to `path` as an executable, from a child process: a test thread that
    /// forks while this process holds the file open for writing passes that on, and Linux then
    /// refuses to run it ("Text file busy").
    pub fn write_executable(path: &Path, contents: &str) -> Result<()> {
        let written = Command::new("sh")
            .args(["-c", r#"printf '%s' "$2" > "$1" && chmod 755 "$1""#, "sh"])
            .arg(path)
            .arg(contents)
            .status()?;
        ensure!(written.success(), "couldn't write {}", path.display());
        Ok(())
    }
}

pub use bisect::{Bisect, BisectMark, BisectState, BisectTerms, FoundCommit};
pub use commit_moves::{Destination, MoveTo, move_commits_to_args, refs_at};
pub use conflict_picker::{ConflictPicker, Pick};
pub use conflicts::{
    Conflict, MARKER_SIZE, MergeStrategy, Resolution, find_conflicts, has_conflict_markers,
};
pub use discard::{DiscardLoss, DiscardPlan, Discards, loses_more};
pub use fixup_base::FixupBase;
use history::DecodedCommits;
pub use history::{
    Branch, Commit, CommitChanges, CommitStatus, LineCounts, LogFilter, LogOptions, MainComparison,
    ReflogEntry, Refs, Remote, RemoteBranch, Tag, TodoAction, Upstream, UpstreamStatus,
    amended_versions, short_ref_name, stack_branch_heads, update_ref_branches,
};
pub use lock_errors::LockRecovery;
pub use merge::{FastForwardPreference, MergeVariant};
pub use patches::{PatchOp, PatchStep, PatchText, RebaseStop};
pub use rebase::{
    EDIT_TODO_ARG, Operation, OperationStep, Ran, RebaseOnto, Stop, TodoChange, TodoCommand,
    TodoEdit, TodoTarget, edit_todo_file, stopped_for_conflicts,
};
pub use recent_repositories::{RecentRepository, recent_repositories};
pub use reset::{Reset, ResetMode, ResetPlan};
pub use sequencer::RepeatedTodo;
pub use since::CommitSubject;
pub use staging::{IgnoreIn, ignore_refusal};
pub use submodules::Submodule;
pub use sync::{
    Credential, Diverged, FastForward, NewUpstream, Push, PushTarget, Reconcile, RemoteTip,
    Stopper, Unpushed,
};
pub use watch::Watch;
pub use worktrees::Worktree;

#[derive(Clone)]
pub struct Repo {
    repo: gix::Repository,
    workdir: PathBuf,
    decoded_commits: Arc<Mutex<DecodedCommits>>,
}

/// A path that `git status` reports, as lazygit's `models.File` has it.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct File {
    pub path: BString,
    /// The path before a rename or copy.
    pub previous_path: Option<BString>,
    /// `git status --porcelain`'s `XY`: the index's status, then the worktree's.
    pub short_status: [u8; 2],
    /// How long the conflict markers git writes into it are, as its `conflict-marker-size`
    /// attribute says for a file with conflicts, as lazygit's `ConflictMarkerSize`; git's 7
    /// otherwise. 0 where git puts none in a file both sides changed, such as a binary one.
    pub conflict_marker_size: usize,
    /// Whether it is generated, once `Repo::mark_generated` has said so.
    pub is_generated: bool,
    /// Differs once what is in it may have, if `Repo::stamp_files` could tell.
    pub stamp: Option<u64>,
}

/// Which changes a stash takes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StashKind {
    /// Those to tracked files.
    Tracked,
    /// Those to tracked files, leaving the staged ones in place too.
    KeepIndex,
    /// Every one, untracked files included.
    IncludeUntracked,
    /// Every one, untracked files included, leaving the index and working tree as they are.
    Snapshot,
    /// The staged ones.
    Staged,
    /// Those to tracked files that aren't staged.
    Unstaged,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Head {
    /// The checked-out branch's short name, even before its first commit.
    Branch(String),
    /// The abbreviated id of the commit `HEAD` points at.
    Detached(String),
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
    fn plain(&self) -> Self {
        Self {
            color: false,
            ext_diff: false,
            ignore_whitespace: false,
            extra_args: Vec::new(),
            ..self.clone()
        }
    }
}

static PROGRAM: OnceLock<OsString> = OnceLock::new();

/// Runs `program`, a path or a name on `PATH`, as git from now on. For before anything has run git,
/// or for the one that is run already, as a frontend that opens another repository chooses again.
pub fn use_git(program: &str) -> Result<()> {
    let found = if program.contains('/') {
        // git runs in the repository, which a relative path would be looked for in.
        Path::new(program).is_absolute() && Path::new(program).is_file()
    } else {
        poorgit_platform::on_path(program).is_some()
    };
    anyhow::ensure!(
        found,
        "`git.path` is '{program}', which isn't a program on PATH or the full path of one"
    );
    let running = PROGRAM.get_or_init(|| program.into());
    anyhow::ensure!(
        running == program,
        "`git.path` is '{program}', but git has been run as '{}' already: start again to change it",
        running.display()
    );
    Ok(())
}

/// The git to run: the one `use_git` chose, or the one found.
pub fn git_program() -> &'static OsStr {
    PROGRAM.get_or_init(poorgit_platform::git::find)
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

/// A git command to run in the working tree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitCommand {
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
    /// A command that only reads, or changes nothing but an index of its own. It isn't logged: it
    /// says nothing about what poorgit did, and a refresh would bury the rest under such commands.
    fn reading(workdir: &Path, args: impl IntoIterator<Item = impl Into<OsString>>) -> Self {
        Self {
            logged: false,
            ..Self::writing(workdir, args)
        }
    }

    /// A command that changes something, for the command log to show.
    fn writing(workdir: &Path, args: impl IntoIterator<Item = impl Into<OsString>>) -> Self {
        Self {
            workdir: workdir.to_owned(),
            args: args.into_iter().map(Into::into).collect(),
            env: Vec::new(),
            on_lock_error: LockRecovery::Retry,
            logged: true,
            streams_output: false,
        }
    }

    /// A command that only reads the repository checked out in `directory`, as `repository_in` has
    /// found it. That may be someone else's: git runs commands its config names, such as
    /// `core.fsmonitor`, and checks who owns it only if left to find it.
    fn reading_repository(
        directory: &Path,
        args: impl IntoIterator<Item = impl Into<OsString>>,
    ) -> Self {
        let mut command = Self::reading(directory, ["--no-optional-locks", "--work-tree=."]);
        command.args.extend(args.into_iter().map(Into::into));
        command
    }

    fn with_env(mut self, env: &[(&str, &str)]) -> Self {
        let env = env
            .iter()
            .map(|(name, value)| (name.to_string(), value.to_string()));
        self.env.extend(env);
        self
    }

    /// What the command prints and how it exits, once no lock stops it (`on_lock_error`).
    fn output(&self) -> Result<Output> {
        self.output_given("")
    }

    /// What the command prints, failing unless it succeeds.
    fn stdout(&self) -> Result<Vec<u8>> {
        self.stdout_given("")
    }

    /// The line the command prints, failing unless it succeeds.
    fn line(&self) -> Result<String> {
        Ok(self.stdout()?.to_str_lossy().trim().to_owned())
    }

    /// As `stdout`, with `input` on the command's stdin.
    fn stdout_given(&self, input: &str) -> Result<Vec<u8>> {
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
    fn with_args(&self, args: impl IntoIterator<Item = impl Into<OsString>>) -> Self {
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
        let mut command = poorgit_platform::command(git_program());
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
            command_log::command(&self.args);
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
        let mut log = command_log::Output::new(self.logged && self.streams_output);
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

fn with_co_author(message: &str, author: &str) -> String {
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

/// Which of a path's changes a diff shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiffSide {
    Unstaged,
    Staged,
    Untracked,
}

impl File {
    fn new(path: BString, short_status: [u8; 2]) -> Self {
        Self {
            path,
            previous_path: None,
            short_status,
            conflict_marker_size: MARKER_SIZE,
            is_generated: false,
            stamp: None,
        }
    }

    /// Whether git lists it as it does `other`, whatever is in them.
    pub fn is_listed_as(&self, other: &Self) -> bool {
        let unstamped = |file: &Self| Self {
            stamp: None,
            ..file.clone()
        };
        unstamped(self) == unstamped(other)
    }

    /// Its path, and the one it was renamed or copied from.
    pub fn paths(&self) -> impl Iterator<Item = &BStr> {
        std::iter::once(&self.path)
            .chain(&self.previous_path)
            .map(|path| path.as_bstr())
    }

    pub fn has_staged_changes(&self) -> bool {
        !matches!(self.short_status[0], b' ' | b'U' | b'?')
    }

    pub fn has_unstaged_changes(&self) -> bool {
        self.short_status[1] != b' '
    }

    pub fn is_untracked(&self) -> bool {
        &self.short_status == b"??"
    }

    /// Like lazygit, an added file only counts as tracked once it is committed.
    pub fn is_tracked(&self) -> bool {
        !matches!(&self.short_status, b"??" | b"A " | b"AM")
    }

    /// Whether git wrote conflict markers into it: both sides changed or added it, as text.
    pub fn has_inline_merge_conflicts(&self) -> bool {
        matches!(&self.short_status, b"UU" | b"AA") && self.conflict_marker_size > 0
    }

    pub fn has_merge_conflicts(&self) -> bool {
        matches!(
            &self.short_status,
            b"UU" | b"AA" | b"DD" | b"AU" | b"UA" | b"UD" | b"DU"
        )
    }
}

impl Repo {
    pub fn open(path: &Path) -> Result<Self> {
        let repo = discover(path)
            .with_context(|| format!("{} is not in a git repository", path.display()))?;
        let Some(workdir) = repo.workdir() else {
            bail!(
                "{} is a bare repository, which has no files to show",
                repo.git_dir().display()
            );
        };
        // gix gives the worktree relative to `path`, which names nothing when `path` is `.`.
        let workdir = workdir
            .canonicalize()
            .with_context(|| format!("couldn't resolve {}", workdir.display()))?;
        Ok(Self {
            repo,
            workdir,
            decoded_commits: Arc::default(),
        })
    }

    pub fn workdir(&self) -> &Path {
        &self.workdir
    }

    /// Opens the repository again, for the config git has changed since, such as the upstream
    /// a push set: gix reads the config once, as it opens a repository. Keeps the commits decoded.
    pub fn reopen(&mut self) -> Result<()> {
        *self = Self {
            decoded_commits: self.decoded_commits.clone(),
            ..Self::open(&self.workdir)?
        };
        Ok(())
    }

    /// The changed paths, with a staged file counting as a rename of a deleted one when at least
    /// `rename_threshold` percent alike, as lazygit asks `git status --find-renames` for.
    pub fn status(&self, rename_threshold: u32) -> Result<Vec<File>> {
        self.read_status(rename_threshold, true)
    }

    /// As `status`, but never locking the index, for a git command under way elsewhere to have it.
    pub fn status_without_locks(&self, rename_threshold: u32) -> Result<Vec<File>> {
        self.read_status(rename_threshold, false)
    }

    fn read_status(&self, rename_threshold: u32, may_write_index: bool) -> Result<Vec<File>> {
        let mut files = if self.uses_reftable() {
            self.cli_status(rename_threshold, may_write_index)
        } else {
            self.gix_status(rename_threshold, may_write_index)
        }?;
        if files
            .iter()
            .any(|file| file.is_untracked() && !file.path.is_ascii())
        {
            let recomposed = self.recomposed_names()?;
            files.retain(|file| !file.is_untracked() || !recomposed.contains(&file.path));
        }
        let conflicted: Vec<&mut File> = files
            .iter_mut()
            .filter(|file| file.has_inline_merge_conflicts())
            .collect();
        if !conflicted.is_empty() {
            let paths: Vec<&BStr> = conflicted.iter().map(|file| file.path.as_bstr()).collect();
            let attributes = self.merge_attributes(&paths)?;
            for (file, attributes) in conflicted.into_iter().zip(attributes) {
                file.conflict_marker_size = attributes.marker_size;
                let path = file.path.as_bstr();
                let is_marked = self.has_markers(file)? == Some(true)
                    || self.merges_as_text(path)?
                        && (attributes.merges_text
                            || self.was_merged_with_markers(path, attributes.marker_size)?);
                if !is_marked {
                    file.conflict_marker_size = 0;
                }
            }
        }
        Ok(files)
    }

    /// Stamps the working tree's `files` with what their diffs are made from: the commit they are
    /// against, their entries in the index, and when each was written. A new `reading` changes every
    /// stamp. A directory gets none, as what is in it can change without it showing.
    pub fn stamp_files(&self, files: &mut [File], reading: u64) -> Result<()> {
        let head = self.head_id()?;
        let index = self.repo.index_or_empty()?;
        for file in files {
            let on_disk = self
                .workdir
                .join(gix::path::from_bstr(file.path.as_bstr())?);
            let stat = match gix::index::fs::Metadata::from_path_no_follow(&on_disk) {
                Ok(metadata) if metadata.is_dir() => continue,
                Ok(metadata) => match gix::index::entry::Stat::from_fs(&metadata) {
                    Ok(stat) => Some(stat),
                    // It was written before 1970, or so the file system says.
                    Err(_) => continue,
                },
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
                // Its diff says what is wrong with it.
                Err(_) => continue,
            };
            let mut hasher = DefaultHasher::new();
            (reading, head, stat).hash(&mut hasher);
            for entry in index
                .entry_range(file.path.as_bstr())
                .and_then(|range| index.entries().get(range))
                .unwrap_or_default()
            {
                (entry.id, entry.mode.bits(), entry.flags.bits()).hash(&mut hasher);
            }
            file.stamp = Some(hasher.finish());
        }
        Ok(())
    }

    /// Whether git signs commits, as `commit.gpgSign` says.
    pub fn signs_commits(&self) -> Result<bool> {
        self.config_flag("commit.gpgSign")
    }

    /// Whether git signs tags, as `tag.gpgSign` says.
    pub fn signs_tags(&self) -> Result<bool> {
        self.config_flag("tag.gpgSign")
    }

    /// Boolean setting `key`, false if it isn't set. Asked of git rather than gix, so that it is
    /// the answer of the git that commits.
    fn config_flag(&self, key: &str) -> Result<bool> {
        let output = self
            .reading(&["config", "--type=bool", "--get", key])
            .output()?;
        // git config exits with 1 for a setting that isn't set.
        match output.status.code() {
            Some(0) => Ok(output.stdout.trim() == b"true"),
            Some(1) => Ok(false),
            _ => bail!(
                "git config --get {key} failed: {}",
                output.stderr.to_str_lossy().trim()
            ),
        }
    }

    /// Commits the index with `summary` and `description`, as lazygit's `CommitCmdObj`.
    pub fn commit_command(&self, summary: &str, description: &str, skip_hooks: bool) -> GitCommand {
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
            ..GitCommand::writing(&self.workdir, &args)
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
            ..GitCommand::writing(&self.workdir, args)
        }
    }

    /// Whether git runs a hook for `event`, from the hooks directory or the config, as `git
    /// hook list` finds them.
    pub fn has_hook(&self, event: &str) -> Result<bool> {
        let output = self.reading(&["hook", "list", event]).output()?;
        match output.status.code() {
            Some(0) => Ok(true),
            // None found.
            Some(1) => Ok(false),
            // git before `hook list` runs only the hooks directory's, and those executable.
            _ => {
                let path = format!("hooks/{event}");
                let path = self.reading(&["rev-parse", "--git-path", &path]).stdout()?;
                let path = self.workdir.join(path.trim().to_path()?);
                Ok(poorgit_platform::is_executable(&path))
            }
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
                let message = self.commit_message(hash)?;
                vec!["-m".into(), with_co_author(&message, author)]
            }
        };
        Ok(GitCommand::writing(
            &self.workdir,
            keep.iter().map(ToString::to_string).chain(args),
        ))
    }

    pub fn commands(&self) -> Commands {
        Commands {
            workdir: self.workdir.clone(),
            object_hash: self.repo.object_hash(),
            composes_accents: self.composes_accents(),
        }
    }

    /// Commits the index with a message written in git's editor, which starts with `message` if
    /// there is one.
    pub fn commit_in_editor_command(&self, message: Option<&str>, skip_hooks: bool) -> GitCommand {
        let mut args = vec!["commit"];
        if skip_hooks {
            args.push("--no-verify");
        }
        args.extend(editing(message));
        GitCommand::writing(&self.workdir, args)
    }

    /// Checks out `to` with `reflog_action` naming why in the reflog, stashing the changes to
    /// tracked files around it.
    fn checkout_for(&self, to: &str, reflog_action: &str) -> Result<()> {
        self.with_auto_stash(&undo::stash_message(to), || {
            self.writing(&["checkout", "--no-overwrite-ignore", to, "--"])
                .with_env(&[("GIT_REFLOG_ACTION", reflog_action)])
                .stdout()?;
            Ok(())
        })
    }

    /// Runs `change` with the changes to tracked files stashed as `message`, if there are any,
    /// and applies them again after, even if it fails.
    pub fn with_auto_stash(
        &self,
        message: &str,
        change: impl FnOnce() -> Result<()>,
    ) -> Result<()> {
        if !self.has_changes_to_tracked_files()? {
            return change();
        }
        self.stash_tracked(message)?;
        let changed = change();
        let Err(kept) = self.unstash(message) else {
            return changed;
        };
        match changed {
            Ok(()) => Err(kept),
            Err(error) => bail!("{error:#}\n\n{kept}"),
        }
    }

    /// Pops the newest stash entry, `message`, with what was staged staged again if it still
    /// applies.
    pub fn unstash(&self, message: &str) -> Result<()> {
        self.pop_with_index().map_err(|error| {
            anyhow!("Your changes are still in the stash, as \"{message}\": {error:#}")
        })
    }

    fn pop_with_index(&self) -> Result<()> {
        let popped = self.apply_stash(&["pop", "--index", "--quiet"], 0);
        // git changes nothing where what was staged doesn't apply.
        if popped.is_err() && !self.has_changes_to_tracked_files()? {
            if self.only_staged_in("stash@{0}")?.is_empty() {
                return self.stash_pop(0);
            }
            self.stash_apply(0)?;
            bail!("The files are as they were, but what was staged couldn't be staged again");
        }
        popped
    }

    /// Checks out local branch `name`, or what else it names, unless that would lose more than is
    /// `accepted`, as the others here that check something out.
    pub fn checkout(&self, name: &str, accepted: &[DiscardLoss]) -> Result<()> {
        let branch = format!("refs/heads/{name}");
        let to = if self.resolves(&branch) {
            &branch
        } else {
            name
        };
        self.run_checkout(&[name, "--"], to, accepted)
    }

    /// Runs `git checkout` of `to`, with `args`, in English, to tell `WouldLose` and
    /// `ChangesInTheWay` apart. The line lazygit's `IsSwitchBranchUncommittedChangesError` looks
    /// for is advice, which `advice.commitBeforeMerge` turns off.
    fn run_checkout(&self, args: &[&str], to: &str, accepted: &[DiscardLoss]) -> Result<()> {
        let overwrites =
            !accepted.is_empty() && !loses_more(&self.losses_checking_out(to)?, accepted);
        let ignored = if overwrites {
            "--overwrite-ignore"
        } else {
            "--no-overwrite-ignore"
        };
        let args = [&["checkout", ignored], args].concat();
        let Err(error) = self.writing(&args).with_env(&ENGLISH).stdout() else {
            return Ok(());
        };
        let said = format!("{error:#}");
        // git says everything that is in the way at once.
        if !overwrites
            && [
                "untracked working tree files would be overwritten by checkout",
                "would lose untracked files in them",
            ]
            .iter()
            .any(|reason| said.contains(reason))
        {
            let losses = self.losses_checking_out(to)?;
            if !losses.is_empty() {
                return Err(WouldLose(losses).into());
            }
        }
        if said
            .contains("Your local changes to the following files would be overwritten by checkout")
        {
            return Err(ChangesInTheWay(said).into());
        }
        Err(error)
    }

    /// Whether `name` names a commit, as a branch, tag or hash does.
    pub fn resolves(&self, name: &str) -> bool {
        self.commit_named(name).is_ok()
    }

    /// The hash of the commit that `name` names, as a branch, tag, hash or the like of `HEAD~2`
    /// does.
    pub fn commit_named(&self, name: &str) -> Result<String> {
        let commit = format!("{name}^{{commit}}");
        self.reading(&[
            "rev-parse",
            "--verify",
            "--quiet",
            "--end-of-options",
            &commit,
        ])
        .line()
        .map_err(|_| anyhow::anyhow!("There is no commit called '{name}'"))
    }

    /// Checks out what was checked out before, as lazygit's `CheckoutPreviousRef`: by its name
    /// if it was a local branch, so that `HEAD` is on it, else detached at it, as `-` does.
    pub fn checkout_previous(&self, accepted: &[DiscardLoss]) -> Result<()> {
        let previous = self
            .reading(&["rev-parse", "--symbolic-full-name", "@{-1}"])
            .stdout();
        match previous
            .as_deref()
            .map(|name| name.trim().strip_prefix(b"refs/heads/"))
        {
            Ok(Some(branch)) => self.checkout(&branch.to_str_lossy(), accepted),
            _ => self.run_checkout(&["-", "--"], "@{-1}", accepted),
        }
    }

    /// Checks out remote-tracking branch `remote_branch`, such as `origin/main`, as a new local
    /// branch that tracks it.
    pub fn checkout_remote_branch(
        &self,
        remote_branch: &str,
        accepted: &[DiscardLoss],
    ) -> Result<()> {
        let reference = format!("refs/remotes/{remote_branch}");
        self.run_checkout(&["--track", &reference, "--"], &reference, accepted)
    }

    /// Creates branch `name` at `base`, or at `HEAD`, and checks it out, as lazygit's
    /// `NewBranch`.
    pub fn create_branch(
        &self,
        name: &str,
        base: Option<&str>,
        accepted: &[DiscardLoss],
    ) -> Result<()> {
        match base {
            Some(base) => self.run_checkout(&["-b", name, base, "--"], base, accepted),
            // Writes no files, which git looks for what is in the way of where told not to
            // overwrite any.
            None => self.run_git(&["checkout", "-b", name, "--"]),
        }
    }

    /// Checks out local branch `name`, discarding every change to tracked files and what else is in
    /// its way, unless that is more than is `accepted`, as lazygit's force checkout.
    pub fn force_checkout(&self, name: &str, accepted: &[DiscardLoss]) -> Result<()> {
        let plan = self.plan_reset(&Reset::To {
            to: format!("refs/heads/{name}"),
            mode: ResetMode::Hard,
            head: None,
        })?;
        if loses_more(plan.losses(), accepted) {
            return Err(WouldLose(plan.losses().to_vec()).into());
        }
        self.run_git(&["checkout", "--force", "--no-recurse-submodules", name, "--"])
    }

    pub fn rename_branch(&self, from: &str, to: &str) -> Result<()> {
        self.run_git(&["branch", "--move", from, to])
    }

    /// Deletes the local branches `names`, merged or not.
    pub fn delete_branches(&self, names: &[String]) -> Result<()> {
        let mut args = vec!["branch", "-D"];
        args.extend(names.iter().map(String::as_str));
        self.run_git(&args)
    }

    /// Tags `at`, or `HEAD`, as `name`: annotated with `message` unless it is blank, else
    /// lightweight, as lazygit's tag commands. A lightweight tag can't be signed, so
    /// `tag.gpgSign`, with which git would demand a message, is overridden for it.
    pub fn create_tag_command(&self, name: &str, at: Option<&str>, message: &str) -> GitCommand {
        let mut args = vec!["tag"];
        if message.trim().is_empty() {
            args.extend(["--no-sign", "--", name]);
            args.extend(at);
        } else {
            args.push(name);
            args.extend(at);
            args.extend(["-m", message]);
        }
        GitCommand::writing(&self.workdir, args)
    }

    pub fn delete_tag(&self, name: &str) -> Result<()> {
        self.run_git(&["tag", "-d", name])
    }

    pub fn add_remote(&self, name: &str, url: &str) -> Result<()> {
        self.run_git(&["remote", "add", name, url])
    }

    pub fn remove_remote(&self, name: &str) -> Result<()> {
        self.run_git(&["remote", "remove", name])
    }

    /// Renames remote `name` to `new_name`, if that differs, and points it at `url`.
    pub fn edit_remote(&self, name: &str, new_name: &str, url: &str) -> Result<()> {
        if name != new_name {
            self.run_git(&["remote", "rename", name, new_name])?;
        }
        self.run_git(&["remote", "set-url", new_name, url])
    }

    /// `git fetch` of `remote` alone.
    pub fn fetch_remote_command(&self, remote: &str) -> GitCommand {
        GitCommand::writing(&self.workdir, ["fetch", "--no-write-fetch-head", remote])
    }

    /// `git push` of tag `name` to `remote`.
    pub fn push_tag_command(&self, remote: &str, name: &str) -> GitCommand {
        GitCommand::writing(&self.workdir, ["push", remote, "tag", name])
    }

    /// Stashes the changes to tracked files as `message`, failing where that would lose anything.
    pub fn stash_tracked(&self, message: &str) -> Result<()> {
        // git does a hard reset once it has stashed them.
        self.check_overwrites_nothing("HEAD")?;
        if self.operation_ended_by(ResetMode::Hard).is_some() {
            bail!(
                "stashing your changes would end what is under way. You need to finish or abort \
                 it first."
            );
        }
        self.stash_push(StashKind::Tracked, message)
    }

    /// What stashing the changes `kind` takes would lose for good: git does a hard reset once it has
    /// stashed them.
    pub fn stash_push_losses(&self, kind: StashKind) -> Result<Vec<DiscardLoss>> {
        match kind {
            StashKind::Snapshot | StashKind::Unstaged => return Ok(Vec::new()),
            StashKind::Staged => {
                return Ok(Vec::from_iter(self.operation_ended_by(ResetMode::Mixed)));
            }
            StashKind::Tracked | StashKind::KeepIndex | StashKind::IncludeUntracked => {}
        }
        let takes_untracked = kind == StashKind::IncludeUntracked;
        let resets = takes_untracked || self.has_changes_to_tracked_files()?;
        if !resets {
            return Ok(Vec::new());
        }
        let mut overwritten = self.overwritten_by_reset("HEAD")?;
        if takes_untracked {
            let untracked = ["ls-files", "-z", "--others", "--exclude-standard", "--"];
            let untracked = self.git_on_paths(self.reading(&untracked), &overwritten)?;
            let stashed: HashSet<&[u8]> = discard::nul_separated(&untracked).collect();
            overwritten.retain(|path| !stashed.contains(path.as_slice()));
        }
        let mut losses = Vec::from_iter(self.operation_ended_by(ResetMode::Hard));
        losses.extend(discard::loss(DiscardLoss::Overwritten, &overwritten));
        Ok(losses)
    }

    /// Stashes the changes `kind` takes, with `message` if there is one.
    pub fn stash_push(&self, kind: StashKind, message: &str) -> Result<()> {
        let mut args = vec!["stash", "push"];
        args.extend(match kind {
            StashKind::Tracked => None,
            StashKind::KeepIndex => Some("--keep-index"),
            StashKind::IncludeUntracked => Some("--include-untracked"),
            StashKind::Snapshot => return self.stash_snapshot(message),
            StashKind::Staged => return self.stash_staged(message),
            StashKind::Unstaged => return self.stash_unstaged(message),
        });
        if !message.trim().is_empty() {
            args.extend(["-m", message]);
        }
        self.run_git(&args)
    }

    /// Stores a stash entry as `git stash push --include-untracked` would make it. `git stash
    /// create` leaves the files alone, but can't take untracked ones, so they are added to what
    /// it makes.
    fn stash_snapshot(&self, message: &str) -> Result<()> {
        let untracked = self
            .reading(&["ls-files", "-z", "--others", "--exclude-standard"])
            .stdout()?;
        // Those that end so are repositories, which git doesn't stash either.
        let untracked: Vec<&BStr> = discard::nul_separated(&untracked)
            .filter(|path| !path.ends_with(b"/"))
            .map(BStr::new)
            .collect();
        let tracked = self.writing(&["stash", "create"]).line()?;
        let (tree, index) = if tracked.is_empty() {
            if untracked.is_empty() {
                bail!("There are no changes to stash");
            }
            ("HEAD^{tree}".to_owned(), "HEAD^{tree}".to_owned())
        } else {
            (
                format!("{tracked}^{{tree}}"),
                format!("{tracked}^2^{{tree}}"),
            )
        };
        let untracked_tree = if untracked.is_empty() {
            None
        } else {
            let tree = with_temporary_index(|env| {
                self.git_on_paths(
                    self.writing(&["add", "--sparse", "--"]).with_env(env),
                    &untracked,
                )?;
                self.writing(&["write-tree"]).with_env(env).stdout()
            })?;
            Some(tree.to_str_lossy().trim().to_owned())
        };
        self.store_stash("HEAD", &tree, &index, untracked_tree.as_deref(), message)
    }

    /// Stashes the staged changes, as `git stash push --staged` does, but leaving no entry where
    /// they can't be told from the unstaged ones.
    fn stash_staged(&self, message: &str) -> Result<()> {
        let plan = self.plan_reset(&Reset::Staged)?;
        let index = self.writing(&["write-tree"]).line()?;
        self.store_stash("HEAD", &index, &index, None, message)?;
        let Err(error) = self.carry_out_reset(&plan) else {
            return Ok(());
        };
        // The index still has them all.
        self.stash_drop(0)?;
        Err(error)
    }

    /// Stashes the unstaged changes to tracked files. Unlike lazygit, which commits the staged ones
    /// meanwhile, it moves no branch and runs no hooks: the entry's base is a commit of the index.
    fn stash_unstaged(&self, message: &str) -> Result<()> {
        let plan = self.plan_reset(&Reset::Unstaged)?;
        if plan.losses().is_empty() {
            bail!("There are no unstaged changes to stash");
        }
        let changes = self.writing(&["stash", "create"]).line()?;
        let index = self.writing(&["write-tree"]).line()?;
        let base = self.commit_tree(&index, &["HEAD"], "staged changes")?;
        let tree = format!("{changes}^{{tree}}");
        self.store_stash(&base, &tree, &index, None, message)?;
        // Some of the files may be restored by then, so the entry stays.
        self.carry_out_reset(&plan)
            .context("The changes are in the stash, but couldn't be taken out of the files")
    }

    /// Stores a stash entry of the changes from commit `base` to `tree`, laid out and named as
    /// git's own are, with the trees of the index and of any untracked files.
    fn store_stash(
        &self,
        base: &str,
        tree: &str,
        index: &str,
        untracked: Option<&str>,
        message: &str,
    ) -> Result<()> {
        let branch = match self.head()? {
            Head::Branch(name) => name,
            Head::Detached(_) => "(no branch)".into(),
        };
        let at = self
            .reading(&["log", "-1", "--no-show-signature", "--format=%h %s"])
            .line()?;
        let at = format!("{branch}: {at}");
        let message = match message.trim() {
            "" => format!("WIP on {at}"),
            message => format!("On {branch}: {message}"),
        };
        let index = self.commit_tree(index, &[base], &format!("index on {at}"))?;
        let untracked = untracked
            .map(|tree| self.commit_tree(tree, &[], &format!("untracked files on {at}")))
            .transpose()?;
        let mut parents = vec![base, &index];
        parents.extend(untracked.as_deref());
        let stash = self.commit_tree(tree, &parents, &message)?;
        self.run_git(&["stash", "store", "-m", &message, &stash])
    }

    /// Makes a commit that nothing leads to yet.
    fn commit_tree(&self, tree: &str, parents: &[&str], message: &str) -> Result<String> {
        let parents = parents.iter().flat_map(|parent| ["-p", *parent]);
        let args = ["commit-tree", tree, "-m", message].into_iter();
        self.writing(&args.chain(parents).collect::<Vec<_>>())
            .line()
    }

    /// The index of the stash entry of commit `hash`, which changes as others come and go.
    pub fn stash_index(&self, hash: &str) -> Result<usize> {
        self.reflog("refs/stash")?
            .iter()
            .position(|entry| entry.hash == hash)
            .context("That stash entry is no longer there")
    }

    /// Applies stash entry `index`, keeping it.
    pub fn stash_apply(&self, index: usize) -> Result<()> {
        self.apply_stash(&["apply", "--quiet"], index)
    }

    /// Applies stash entry `index` and drops it.
    pub fn stash_pop(&self, index: usize) -> Result<()> {
        self.apply_stash(&["pop", "--quiet"], index)
    }

    pub fn stash_drop(&self, index: usize) -> Result<()> {
        self.run_git(&["stash", "drop", &stash_ref(index)])
    }

    /// Gives stash entry `index` a new message, as lazygit does: dropped, then stored again with
    /// it, which makes it the newest.
    pub fn stash_rename(&self, index: usize, message: &str) -> Result<()> {
        let hash = self.reading(&["rev-parse", &stash_ref(index)]).line()?;
        self.stash_drop(index)?;
        let mut args = vec!["stash", "store"];
        let message = message.trim();
        if !message.is_empty() {
            args.extend(["-m", message]);
        }
        args.push(&hash);
        self.run_git(&args)
    }

    fn apply_stash(&self, subcommand: &[&str], index: usize) -> Result<()> {
        let stash = stash_ref(index);
        let args = [&["stash"], subcommand, &[stash.as_str()]].concat();
        let output = self.writing(&args).output()?;
        if output.status.success() {
            return Ok(());
        }
        // `--quiet` drops git's `CONFLICT` lines along with its trailing `git status`.
        if output.status.code() == Some(1) {
            let conflicted = self.conflicted_paths()?;
            if !conflicted.is_empty() {
                let mut lines: Vec<String> = conflicted
                    .into_iter()
                    .map(|path| format!("CONFLICT: {path}"))
                    .collect();
                let said = failure_output(&output);
                if !said.is_empty() {
                    lines.push(said.to_str_lossy().into_owned());
                }
                bail!("git {} failed: {}", display_args(&args), lines.join("\n"));
            }
        }
        check_output(&args, output)?;
        Ok(())
    }

    fn conflicted_paths(&self) -> Result<Vec<String>> {
        let index = self.repo.open_index()?;
        let mut paths: Vec<String> = index
            .entries()
            .iter()
            .filter(|entry| entry.stage() != gix::index::entry::Stage::Unconflicted)
            .map(|entry| entry.path(&index).to_str_lossy().into_owned())
            .collect();
        paths.dedup();
        Ok(paths)
    }

    /// Stages every change, untracked files included, unless there are conflicts to resolve.
    pub fn stage_all(&self) -> Result<()> {
        self.check_resolved(&self.status(50)?)?;
        let mut args = vec!["add".to_owned(), "-A".to_owned()];
        let recomposed = self.recomposed_names()?;
        if !recomposed.is_empty() {
            args.extend(["--".to_owned(), ".".to_owned()]);
            for name in recomposed {
                args.push(format!(":(exclude,literal){}", name.to_str()?));
            }
        }
        self.run_git(&args)
    }

    /// The files of the index whose changes in the working tree aren't staged, leaving out those
    /// with conflicts and submodules.
    pub fn unstaged_files(&self) -> Result<Vec<BString>> {
        let changed = self
            .reading(&[
                "diff",
                "--name-only",
                "-z",
                "--no-renames",
                "--ignore-submodules",
                // Lists a file with conflicts once, as unmerged, for the filter to leave out.
                "-0",
                "--diff-filter=u",
            ])
            .stdout()?;
        Ok(discard::nul_separated(&changed)
            .map(BString::from)
            .collect())
    }

    /// Stages those of `paths` that are still among the `unstaged_files`.
    pub fn stage_unstaged(&self, paths: &[BString]) -> Result<()> {
        let mut unstaged = self.unstaged_files()?;
        unstaged.retain(|path| paths.contains(path));
        self.stage_indexed(&unstaged)
    }

    /// gix can't read reftable refs, so it can't find `HEAD`'s tree there.
    fn uses_reftable(&self) -> bool {
        self.repo
            .config_snapshot()
            .string("extensions.refStorage")
            .is_some_and(|storage| storage == "reftable")
    }

    /// Like lazygit, list every untracked file unless the user has configured otherwise.
    fn configured_untracked_files(&self) -> Option<BString> {
        self.repo
            .config_snapshot()
            .string("status.showUntrackedFiles")
    }

    fn gix_status(&self, rename_threshold: u32, may_write_index: bool) -> Result<Vec<File>> {
        // Like `--find-renames`, this finds renames whatever `status.renames` says.
        let renames = gix::status::tree_index::TrackRenames::Given(gix::diff::Rewrites {
            percentage: Some(rename_threshold as f32 / 100.0),
            ..gix::diff::Rewrites::default()
        });
        let mut platform = self
            .repo
            .status(gix::progress::Discard)?
            .index_worktree_submodules(gix::status::Submodule::AsConfigured { check_dirty: true })
            .tree_index_track_renames(renames);
        if self.configured_untracked_files().is_none() {
            platform = platform.untracked_files(gix::status::UntrackedFiles::Files);
        }

        let mut tracked = BTreeMap::<BString, File>::new();
        let mut conflicts = Vec::new();
        let mut untracked = Vec::new();
        let mut items = platform.into_iter(None)?;
        for item in items.by_ref() {
            match item? {
                gix::status::Item::TreeIndex(change) => {
                    let (path, previous_path, status) = staged_change(change);
                    let file = entry(&mut tracked, path);
                    file.previous_path = previous_path;
                    file.short_status[0] = status;
                }
                gix::status::Item::IndexWorktree(index_worktree::Item::Modification {
                    rela_path,
                    status,
                    ..
                }) => {
                    let status = match status {
                        EntryStatus::Conflict { summary, .. } => {
                            conflicts.push((rela_path, conflict_status(summary)));
                            continue;
                        }
                        EntryStatus::Change(Change::Removed) => b'D',
                        EntryStatus::Change(Change::Type { .. }) => b'T',
                        EntryStatus::Change(Change::Modification { .. }) => b'M',
                        EntryStatus::Change(Change::SubmoduleModification(submodule)) => {
                            if submodule.is_dirty() == Some(false) {
                                continue;
                            }
                            b'M'
                        }
                        EntryStatus::IntentToAdd => b'A',
                        EntryStatus::NeedsUpdate(_) => continue,
                    };
                    entry(&mut tracked, rela_path).short_status[1] = status;
                }
                gix::status::Item::IndexWorktree(index_worktree::Item::DirectoryContents {
                    entry,
                    ..
                }) => {
                    if entry.status == gix::dir::entry::Status::Untracked {
                        untracked.push(File::new(entry.rela_path, *b"??"));
                    }
                }
                gix::status::Item::IndexWorktree(index_worktree::Item::Rewrite { .. }) => {
                    bail!(
                        "gix tracked a rename between the index and the worktree, which poorgit doesn't ask for"
                    )
                }
            }
        }
        // Saving refreshed stat data spares the next status from re-hashing those files.
        if let Some(Err(_)) = items
            .outcome_mut()
            .filter(|outcome| may_write_index && gix_writes_all_of(&outcome.worktree_index))
            .and_then(|outcome| outcome.write_changes())
        {
            // Like git status, go without when another git command holds the index lock or the
            // repository is read-only: the status itself is still right.
        }

        // A conflicted path's stages also show up as index changes; git reports only the conflict.
        for (path, status) in conflicts {
            let file = entry(&mut tracked, path);
            file.previous_path = None;
            file.short_status = status;
        }
        untracked.sort_by(|a, b| a.path.cmp(&b.path));
        Ok(tracked.into_values().chain(untracked).collect())
    }

    fn cli_status(&self, rename_threshold: u32, may_write_index: bool) -> Result<Vec<File>> {
        let untracked_files = self.configured_untracked_files().map_or_else(
            || "all".to_owned(),
            |value| value.to_str_lossy().into_owned(),
        );
        let optional_locks = if may_write_index { "1" } else { "0" };
        let output = self
            .reading(&[
                "status",
                "--porcelain",
                "-z",
                format!("--untracked-files={untracked_files}").as_str(),
                format!("--find-renames={rename_threshold}%").as_str(),
            ])
            .with_env(&[("GIT_OPTIONAL_LOCKS", optional_locks)])
            .stdout()?;
        parse_porcelain(&output)
    }

    pub fn head(&self) -> Result<Head> {
        self.worktree_head(&self.repo)
    }

    /// What is checked out in `worktree`, one of this repository's.
    fn worktree_head(&self, worktree: &gix::Repository) -> Result<Head> {
        if self.uses_reftable() {
            return self.cli_head(worktree.git_dir());
        }
        let head = worktree.head()?;
        Ok(match head.referent_name() {
            Some(name) => Head::Branch(name.shorten().to_string()),
            None => Head::Detached(
                head.id()
                    .map_or_else(String::new, |id| id.shorten_or_id().to_string()),
            ),
        })
    }

    /// Asks by git dir, as a worktree's own directory may be gone.
    fn cli_head(&self, git_dir: &Path) -> Result<Head> {
        let mut git_dir_arg = OsString::from("--git-dir=");
        git_dir_arg.push(git_dir.canonicalize()?);
        let git_dir_arg = git_dir_arg.as_os_str();
        let branch = self
            .reading(&[
                git_dir_arg,
                "symbolic-ref".as_ref(),
                "-q".as_ref(),
                "HEAD".as_ref(),
            ])
            .output()?;
        if branch.status.success() {
            let name = branch.stdout.trim();
            // `--short` would leave `heads/` before a name that a tag shares.
            let name = name.strip_prefix(b"refs/heads/").unwrap_or(name);
            return Ok(Head::Branch(name.to_str_lossy().into_owned()));
        }
        let id = self
            .reading(&[
                git_dir_arg,
                "rev-parse".as_ref(),
                "--short".as_ref(),
                "HEAD".as_ref(),
            ])
            .stdout()?;
        Ok(Head::Detached(id.to_str_lossy().trim().to_owned()))
    }

    /// Whether `HEAD` has a commit, as it doesn't on a branch before its first.
    pub fn has_commits(&self) -> Result<bool> {
        Ok(self.head_id()?.is_some())
    }

    /// The commit `HEAD` is at, or none before the first one.
    fn head_id(&self) -> Result<Option<gix::ObjectId>> {
        if self.uses_reftable() {
            return self.cli_root_ref("HEAD");
        }
        let id = self.repo.head()?.try_into_peeled_id()?;
        Ok(id.map(gix::Id::detach))
    }

    pub(crate) fn ref_id(&self, name: &str) -> Result<String> {
        if self.uses_reftable() {
            return self.reading(&["rev-parse", "--verify", name]).line();
        }
        Ok(self.repo.find_reference(name)?.peel_to_id()?.to_string())
    }

    /// What `name`, a ref outside `refs/` such as `HEAD`, points at. Unlike `git rev-parse`,
    /// `git for-each-ref` tells a missing ref from a failure.
    fn cli_root_ref(&self, name: &str) -> Result<Option<gix::ObjectId>> {
        let output = self
            .reading(&[
                "for-each-ref",
                "--include-root-refs",
                "--format=%(objectname)",
                name,
            ])
            .stdout()?;
        let id = output.trim();
        (!id.is_empty())
            .then(|| gix::ObjectId::from_hex(id).with_context(|| format!("no id for {name}")))
            .transpose()
    }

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

    /// The names of the tags at commit `hash`, a line each.
    pub fn tags_at(&self, hash: &str) -> Result<String> {
        self.reading(&["tag", "--points-at", hash]).line()
    }

    /// What `git show` prints of commit `hash`, to copy.
    pub fn shown_commit(&self, hash: &str) -> Result<String> {
        let args = ["show", "--no-color", "--no-ext-diff", hash, "--"];
        Ok(self.reading(&args).stdout()?.to_str_lossy().into_owned())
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

    /// Applies `patch` to the index, or with `reverse` takes it out of the index.
    pub fn apply_to_index(&self, patch: &str, reverse: bool) -> Result<()> {
        let mut args = vec!["apply", "--cached"];
        if reverse {
            args.push("--reverse");
        }
        args.push("-");
        self.writing(&args).stdout_given(patch)?;
        Ok(())
    }

    pub fn stage_file(&self, path: &BStr) -> Result<()> {
        if self.repo.index_or_empty()?.entry_by_path(path).is_some() {
            return self.stage_indexed(&[path]);
        }
        self.git_on_paths(self.writing(&["add", "--"]), &[path])?;
        Ok(())
    }

    /// Stages the changes of the index's files at `paths`.
    fn stage_indexed(&self, paths: &[impl AsRef<BStr>]) -> Result<()> {
        let (mut gone, mut others) = (Vec::new(), Vec::new());
        for path in paths.iter().map(AsRef::as_ref) {
            let full = self.workdir.join(gix::path::from_bstr(path)?);
            if self.file_above(&full).is_some() {
                gone.push(path);
            } else {
                others.push(path);
            }
        }
        // `git add` refuses a path under a link, which can have taken its directory's place.
        self.remove_from_index(&gone)?;
        // `--update` keeps git from adding what is in a directory that took a file's place.
        self.git_on_paths(self.writing(&["add", "--update", "--"]), &others)?;
        Ok(())
    }

    /// Takes `paths` in the index, a renamed file's both paths, back to what `HEAD` has there. One
    /// that it doesn't have, as none are before the first commit, is untracked again.
    pub fn unstage(&self, paths: &[impl AsRef<BStr>]) -> Result<()> {
        let in_head = self.modes_in_head(paths)?;
        let (committed, new): (Vec<&BStr>, Vec<&BStr>) = paths
            .iter()
            .map(AsRef::as_ref)
            .partition(|path| in_head.contains_key(*path));
        let unstaged: HashSet<&BStr> = paths.iter().map(AsRef::as_ref).collect();
        for path in &committed {
            if let Some(other) =
                self.unstaged_with(path, |path| unstaged.contains(path.as_bstr()))?
            {
                bail!("Unstaging '{path}' would unstage '{other}' too");
            }
        }
        self.remove_from_index(&new)?;
        self.git_on_paths(self.writing(&["reset", "--"]), &committed)?;
        Ok(())
    }

    /// Takes the files at `paths` out of the index, leaving any in a directory that `HEAD` has at
    /// one of them, which `git reset` would put back. Unlike `git rm`, this works outside a sparse
    /// checkout, and while `.gitmodules` has changes.
    fn remove_from_index(&self, paths: &[impl AsRef<BStr>]) -> Result<()> {
        self.git_on_paths(
            self.writing(&["update-index", "--force-remove", "--"]),
            paths,
        )?;
        Ok(())
    }

    /// A git command in the working tree that only reads.
    fn reading(&self, args: &[impl AsRef<OsStr>]) -> GitCommand {
        GitCommand::reading(&self.workdir, args.iter().map(AsRef::as_ref))
    }

    /// A git command in the working tree that changes something.
    fn writing(&self, args: &[impl AsRef<OsStr>]) -> GitCommand {
        GitCommand::writing(&self.workdir, args.iter().map(AsRef::as_ref))
    }

    /// Runs git in the working tree for what it changes rather than what it prints.
    fn run_git(&self, args: &[impl AsRef<OsStr>]) -> Result<()> {
        self.writing(args).stdout()?;
        Ok(())
    }
}

fn discover(path: &Path) -> gix::Result<gix::Repository> {
    // These options leave out `GIT_INDEX_FILE` and the like, which name the repository that git
    // may have started poorgit for. The trust is still what gix found, as none is set.
    let options = |options: gix::open::Options, _| options.clone_without_trust();
    Ok(gix::ThreadSafeRepository::discover_opts(path, Default::default(), options)?.into())
}

/// Whether gix would keep everything git put in `index` when writing it. It writes no version 4,
/// and drops or cuts down what makes git's own status fast and `git checkout -m` possible.
fn gix_writes_all_of(index: &gix::index::State) -> bool {
    index.version() != gix::index::Version::V4
        && index.untracked().is_none()
        && index.fs_monitor().is_none()
        && index.resolve_undo().is_none()
}

/// The git dir of the repository checked out in `directory`, and the one it shares with its other
/// worktrees, as git finds them. Fails if git doesn't trust who owns it.
fn repository_in(directory: &Path) -> Result<[PathBuf; 2]> {
    let args = [
        "rev-parse",
        "--path-format=absolute",
        "--git-dir",
        "--git-common-dir",
    ];
    let dirs = GitCommand::reading_repository(directory, args).stdout()?;
    let [found, common_dir] = dirs.lines().collect::<Vec<_>>()[..] else {
        bail!("git gave no git dir for {}", directory.display());
    };
    let found = gix::path::from_bstr(found.as_bstr())?.into_owned();
    // Where `.git` is a directory but no repository, git goes on to find the one around it.
    let git_dir = directory.join(".git");
    if !git_dir.is_file() && git_dir.canonicalize()? != found.canonicalize()? {
        bail!("{} is not a git repository", git_dir.display());
    }
    let common_dir = gix::path::from_bstr(common_dir.as_bstr())?.into_owned();
    Ok([found, common_dir])
}

/// `output`'s stdout, or an error with what git said unless it succeeded.
fn check_output(args: &[impl AsRef<OsStr>], output: Output) -> Result<Vec<u8>> {
    if !output.status.success() {
        bail!(
            "git {} failed: {}",
            display_args(args),
            failure_output(&output).to_str_lossy()
        );
    }
    Ok(output.stdout)
}

fn failure_output(output: &Output) -> &[u8] {
    // Some commands, such as a `stash pop` that conflicts, say why on stdout.
    match output.stderr.trim() {
        b"" => output.stdout.trim(),
        stderr => stderr,
    }
}

/// The commands that show a diff, a commit or a log, which need nothing of the repository but
/// where it is, so that they can be made while it is busy.
#[derive(Debug, Clone)]
pub struct Commands {
    workdir: PathBuf,
    object_hash: gix::hash::Kind,
    composes_accents: bool,
}

impl Commands {
    pub fn workdir(&self) -> &Path {
        &self.workdir
    }

    /// git's `core.editor` as its config files set it. gix would fold `$GIT_EDITOR` in, which
    /// lazygit only turns to when `core.editor` is unset.
    pub fn core_editor(&self) -> Option<String> {
        let command = GitCommand::reading(&self.workdir, ["config", "--get", "core.editor"]);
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
        let mut command = GitCommand::reading(worktree, args);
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
            if discard::is_directory(&self.workdir.join(gix::path::from_bstr(*path)?)) {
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
        if !discard::is_directory(&directory) {
            return Ok(None);
        }
        if !discard::exists(&directory.join(".git")) {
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
        repository_in(&directory)?;
        Ok(Some(GitCommand::reading_repository(&directory, args)))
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
                let has_parent = GitCommand::reading(&self.workdir, find).stdout().is_ok();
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
        GitCommand::reading(&self.workdir, args)
    }

    /// The log of `branch`, or of every ref without one. It is in the format of lazygit's default
    /// log, but with each commit's parents after its hash and in the order of `--graph`, for
    /// `poorgit-renderer`'s `LogGraph` to draw one.
    pub fn log_command(&self, branch: Option<&str>) -> GitCommand {
        GitCommand::reading(
            &self.workdir,
            [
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
            ],
        )
    }

    /// The log that `command` shows, a git command as the user's config has it. Without a shell, as
    /// in lazygit.
    pub fn configured_log_command(&self, command: &str) -> Result<GitCommand> {
        let words = shell_words::split(command).with_context(|| format!("reading {command:?}"))?;
        let Some(("git", args)) = words.split_first().map(|(git, args)| (git.as_str(), args))
        else {
            anyhow::bail!("{command:?} isn't a git command");
        };
        Ok(GitCommand::reading(&self.workdir, args))
    }

    fn command_on_paths(&self, mut args: Vec<OsString>, paths: &[&BStr]) -> Result<GitCommand> {
        // As in `Repo::git_on_paths`.
        args.insert(0, "--literal-pathspecs".into());
        let paths = paths
            .iter()
            .map(|path| Ok(gix::path::from_bstr(*path)?.into_owned().into_os_string()))
            .collect::<Result<Vec<_>>>()?;
        let as_spelled = discard::as_spelled(&args, &paths, self.composes_accents);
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
        Ok(GitCommand::reading(&self.workdir, args))
    }
}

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
const PATHS_SIZE_LIMIT: usize = 256 * 1024;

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

/// How much of a command's arguments `path` takes, with the pointer to it.
fn size_in_arguments(path: &OsStr) -> usize {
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

/// git refused a checkout as it would overwrite changes to tracked files, which stashing them
/// around it carries across.
#[derive(Debug)]
pub struct ChangesInTheWay(String);

impl fmt::Display for ChangesInTheWay {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for ChangesInTheWay {}

/// git refused as it would lose these, which weren't accepted.
#[derive(Debug)]
pub struct WouldLose(pub Vec<DiscardLoss>);

impl fmt::Display for WouldLose {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "this would lose {:?}", self.0)
    }
}

impl std::error::Error for WouldLose {}

/// What has git print English, for what it says to be recognised.
const ENGLISH: [(&str, &str); 3] = [("LANG", "C"), ("LC_ALL", "C"), ("LC_MESSAGES", "C")];

/// `hash` abbreviated for a message, as lazygit's `ShortHash`.
pub fn short_hash(hash: &str) -> &str {
    hash.get(..8).unwrap_or(hash)
}

/// Runs `run` with the environment that has git use an index of its own, empty at first, in place
/// of the repository's.
fn with_temporary_index<T>(run: impl FnOnce(&[(&str, &str)]) -> Result<T>) -> Result<T> {
    let directory = tempfile::tempdir().context("couldn't make a directory for an index")?;
    let index = directory.path().join("index");
    run(&[("GIT_INDEX_FILE", &index.to_string_lossy())])
}

fn stash_ref(index: usize) -> String {
    format!("refs/stash@{{{index}}}")
}

fn display_args(args: &[impl AsRef<OsStr>]) -> String {
    args.iter()
        .map(|arg| arg.as_ref().to_string_lossy())
        .collect::<Vec<_>>()
        .join(" ")
}

fn entry(files: &mut BTreeMap<BString, File>, path: BString) -> &mut File {
    files
        .entry(path.clone())
        .or_insert_with(|| File::new(path, *b"  "))
}

/// The path, the one before a rename or copy, and the status of a change between `HEAD` and the
/// index.
fn staged_change(change: gix::diff::index::Change) -> (BString, Option<BString>, u8) {
    use gix::diff::index::Change;
    let (path, previous_path, status) = match change {
        Change::Addition { location, .. } => (location, None, b'A'),
        Change::Deletion { location, .. } => (location, None, b'D'),
        Change::Modification {
            location,
            previous_entry_mode,
            entry_mode,
            ..
        } => {
            let same_kind = kind(previous_entry_mode) == kind(entry_mode);
            (location, None, if same_kind { b'M' } else { b'T' })
        }
        Change::Rewrite {
            source_location,
            location,
            copy,
            ..
        } => (
            location,
            Some(source_location.into_owned()),
            if copy { b'C' } else { b'R' },
        ),
    };
    (path.into_owned(), previous_path, status)
}

/// git reports a change of the executable bit as a modification, not a type change.
fn kind(mode: gix::index::entry::Mode) -> gix::index::entry::Mode {
    if mode == gix::index::entry::Mode::FILE_EXECUTABLE {
        gix::index::entry::Mode::FILE
    } else {
        mode
    }
}

fn conflict_status(conflict: StageConflict) -> [u8; 2] {
    match conflict {
        StageConflict::BothDeleted => *b"DD",
        StageConflict::AddedByUs => *b"AU",
        StageConflict::DeletedByThem => *b"UD",
        StageConflict::AddedByThem => *b"UA",
        StageConflict::DeletedByUs => *b"DU",
        StageConflict::BothAdded => *b"AA",
        StageConflict::BothModified => *b"UU",
    }
}

/// Parses `git status --porcelain -z`. What git finds that gix isn't asked for is given as gix
/// gives it: a copy as an added file, and a rename between the index and the working tree, to a
/// file intended to be added, as a deleted file and an added one.
fn parse_porcelain(output: &[u8]) -> Result<Vec<File>> {
    let mut records = discard::nul_separated(output);
    let mut files: Vec<File> = Vec::new();
    let mut moved = Vec::new();
    while let Some(record) = records.next() {
        let (Some(&[x, y]), Some(b' '), Some(path)) =
            (record.get(..2), record.get(2), record.get(3..))
        else {
            bail!("unexpected git status record {:?}", record.as_bstr());
        };
        // A renamed or copied file's record is followed by one with its previous path.
        let previous_path = if [x, y].iter().any(|status| matches!(status, b'R' | b'C')) {
            let previous_path = records.next().with_context(|| {
                format!("git status gave no previous path for {:?}", path.as_bstr())
            })?;
            Some(BString::from(previous_path))
        } else {
            None
        };
        let (short_status, previous_path) = match ([x, y], previous_path) {
            ([x, b'R'], Some(previous_path)) => {
                moved.push(previous_path);
                ([x, b'A'], None)
            }
            ([x, b'C'], _) => ([x, b'A'], None),
            ([b'C', y], _) => ([b'A', y], None),
            unchanged => unchanged,
        };
        // git status reports a directory it doesn't descend into, such as a nested repository,
        // with a trailing slash. Without it, the directory is a single entry in the file tree.
        let path = path.strip_suffix(b"/").unwrap_or(path);
        files.push(File {
            previous_path,
            ..File::new(path.into(), short_status)
        });
    }
    for path in moved {
        match files
            .iter_mut()
            .find(|file| file.path == path && !file.is_untracked())
        {
            Some(file) => file.short_status[1] = b'D',
            None => files.push(File::new(path, *b" D")),
        }
    }
    files.sort_by(|a, b| (a.is_untracked(), &a.path).cmp(&(b.is_untracked(), &b.path)));
    Ok(files)
}

#[cfg(test)]
mod tests;
