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

    use crate::{Branch, Commit, CommitStatus, git_program};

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

    /// A repository with `file1` committed as `before`, then changed to `after`.
    pub fn repo_with(before: &str, after: &str) -> Result<(tempfile::TempDir, crate::Repo)> {
        let key = format!("repo_with:{before}");
        let dir = seed_repo(&key, |path| {
            git(path, &["init", "-q", "-b", "main"])?;
            std::fs::write(path.join("file1"), before)?;
            git(path, &["add", "file1"])?;
            git(path, &["commit", "-q", "-m", "one"])?;
            Ok(())
        })?;
        std::fs::write(dir.path().join("file1"), after)?;
        let repo = crate::Repo::open(dir.path())?;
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
mod tests {
    use super::*;
    use crate::test_support::git;
    use pretty_assertions::assert_eq;

    /// lazygit's default `git.renameSimilarityThreshold`.
    const RENAME_THRESHOLD: u32 = 50;

    #[test]
    fn takes_paths_literally() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path();
        git(path, &["init", "-q"])?;
        let write = |text: &str| -> Result<()> {
            std::fs::write(path.join("[id].ts"), text)?;
            std::fs::write(path.join("i.ts"), text)?;
            Ok(())
        };
        write("one\n")?;
        git(path, &["add", "."])?;
        git(path, &["commit", "-q", "-m", "base"])?;
        write("two\n")?;
        let repo = Repo::open(path)?;
        let chosen = b"[id].ts".as_bstr();
        let statuses = || -> Result<Vec<String>> {
            let files = repo.status(RENAME_THRESHOLD)?;
            Ok(files
                .iter()
                .map(|file| format!("{} {}", file.short_status.to_str_lossy(), file.path))
                .collect())
        };

        let options = DiffOptions {
            color: false,
            ext_diff: false,
            context: 3,
            rename_threshold: RENAME_THRESHOLD,
            ignore_whitespace: false,
            extra_args: Vec::new(),
            order: None,
        };
        let diff = repo.plain_diff(&[chosen], DiffSide::Unstaged, &options)?;
        assert!(
            diff.contains("[id].ts") && !diff.contains("a/i.ts"),
            "{diff}"
        );
        repo.stage_file(chosen)?;
        assert_eq!(statuses()?, ["M  [id].ts", " M i.ts"]);
        git(path, &["add", "."])?;
        repo.unstage(&[chosen])?;
        assert_eq!(statuses()?, [" M [id].ts", "M  i.ts"]);
        let mut files = repo.status(RENAME_THRESHOLD)?;
        files.retain(|file| file.path == chosen);
        repo.carry_out(&repo.plan_discard(Discards::Unstaged, &files, &[])?)?;
        assert_eq!(statuses()?, ["M  i.ts"]);
        Ok(())
    }

    fn file(status: &[u8; 2], path: &str) -> File {
        File {
            path: path.into(),
            previous_path: None,
            short_status: *status,
            conflict_marker_size: MARKER_SIZE,
            is_generated: false,
            stamp: None,
        }
    }

    #[test]
    fn parses_porcelain() -> Result<()> {
        let output = b"MM a\0R  new\0old\0?? dir/b\0?? nested/\0";
        assert_eq!(
            parse_porcelain(output)?,
            vec![
                file(b"MM", "a"),
                File {
                    previous_path: Some("old".into()),
                    ..file(b"R ", "new")
                },
                file(b"??", "dir/b"),
                file(b"??", "nested"),
            ]
        );
        Ok(())
    }

    #[test]
    fn rejects_a_rename_without_its_previous_path() {
        assert!(parse_porcelain(b"R  new\0").is_err());
    }

    #[test]
    fn derives_lazygits_status_fields() {
        // (status, staged, unstaged, tracked, conflicted), from lazygit's `deriveStatusFields`.
        let cases: [(&[u8; 2], bool, bool, bool, bool); 9] = [
            (b"??", false, true, false, false),
            (b"A ", true, false, false, false),
            (b"AM", true, true, false, false),
            (b"M ", true, false, true, false),
            (b" M", false, true, true, false),
            (b"MM", true, true, true, false),
            (b" D", false, true, true, false),
            (b"UU", false, true, true, true),
            (b"DU", true, true, true, true),
        ];
        for (status, staged, unstaged, tracked, conflicted) in cases {
            let file = file(status, "a");
            assert_eq!(
                (
                    file.has_staged_changes(),
                    file.has_unstaged_changes(),
                    file.is_tracked(),
                    file.has_merge_conflicts()
                ),
                (staged, unstaged, tracked, conflicted),
                "{:?}",
                status.as_bstr()
            );
        }
    }

    struct Scratch {
        dir: tempfile::TempDir,
    }

    impl Scratch {
        fn new(init_args: &[&str]) -> Result<Self> {
            test_support::isolate();
            let key = format!("scratch:{}", init_args.join(" "));
            let dir = test_support::seed_repo(&key, |path| {
                git(path, &[&["init", "-q", "-b", "main"], init_args].concat())?;
                Ok(())
            })?;
            Ok(Self { dir })
        }

        fn path(&self) -> &Path {
            self.dir.path()
        }

        fn git(&self, args: &[&str]) -> Result<()> {
            git(self.path(), args)?;
            Ok(())
        }

        fn write(&self, path: &str, contents: &str) -> Result<()> {
            let path = self.path().join(path);
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent)?;
            }
            std::fs::write(path, contents)?;
            Ok(())
        }

        fn commit_all(&self, message: &str) -> Result<()> {
            self.git(&["add", "-A"])?;
            self.git(&["commit", "-q", "-m", message])
        }

        /// Asserts that gix and `git status` both report `expected`.
        fn assert_status(&self, expected: &[(&[u8; 2], &str)]) -> Result<()> {
            self.assert_status_finding_renames(RENAME_THRESHOLD, expected)
        }

        fn assert_status_finding_renames(
            &self,
            rename_threshold: u32,
            expected: &[(&[u8; 2], &str)],
        ) -> Result<()> {
            let repo = Repo::open(self.path())?;
            let expected: Vec<_> = expected
                .iter()
                .map(|(status, path)| match path.split_once(" <- ") {
                    Some((path, previous_path)) => File {
                        previous_path: Some(previous_path.into()),
                        ..file(status, path)
                    },
                    None => file(status, path),
                })
                .collect();
            assert_eq!(
                repo.cli_status(rename_threshold, true)?,
                expected,
                "git status"
            );
            assert_eq!(repo.gix_status(rename_threshold, true)?, expected, "gix");
            Ok(())
        }
    }

    #[test]
    fn reports_renames_to_files_intended_to_be_added_and_copies_alike() -> Result<()> {
        let scratch = Scratch::new(&[])?;
        let contents = "some\nlines\nto\nfind\nagain\n";
        for path in ["moved", "staged", "copied"] {
            scratch.write(path, &format!("{path}\n{path}\n{contents}"))?;
        }
        scratch.commit_all("one")?;
        scratch.git(&["mv", "staged", "renamed"])?;
        for (path, new) in [("moved", "new"), ("renamed", "again")] {
            std::fs::rename(scratch.path().join(path), scratch.path().join(new))?;
            scratch.git(&["add", "-N", new])?;
        }
        scratch.git(&["config", "status.renames", "copies"])?;
        std::fs::copy(scratch.path().join("copied"), scratch.path().join("copy"))?;
        scratch.write("copied", contents)?;
        scratch.git(&["add", "copied", "copy"])?;
        scratch.assert_status(&[
            (b" A", "again"),
            (b"M ", "copied"),
            (b"A ", "copy"),
            (b" D", "moved"),
            (b" A", "new"),
            (b"RD", "renamed <- staged"),
        ])
    }

    #[test]
    fn shows_whats_in_an_untracked_directory() -> Result<()> {
        let scratch = Scratch::new(&[])?;
        scratch.write("file", "a")?;
        scratch.write("plain/in/file", "a")?;
        scratch.write("nested/new", "a")?;
        scratch.git(&["init", "-q", "-b", "topic", "nested"])?;
        let repo = Repo::open(scratch.path())?;
        let shown = |path: &str| -> Result<Option<String>> {
            let command = repo
                .commands()
                .untracked_directory_command(path.as_bytes().as_bstr())?;
            let args = |command: GitCommand| -> Result<String> {
                let args: Vec<&str> = command.args.iter().filter_map(|arg| arg.to_str()).collect();
                git(&command.workdir, &args)
            };
            command.map(args).transpose()
        };
        assert_eq!(shown("file")?, None);
        assert_eq!(shown("plain")?.as_deref(), Some("plain/in/file\n"));
        let status = shown("nested")?.unwrap_or_default();
        assert!(
            status.contains("On branch topic") && status.contains("new"),
            "{status}"
        );
        Ok(())
    }

    #[test]
    fn reads_a_repository_only_if_git_trusts_it() -> Result<()> {
        let scratch = Scratch::new(&[])?;
        scratch.git(&["init", "-q", "nested"])?;
        scratch.write("nested/file", "a")?;
        let nested = scratch.path().join("nested");
        git(&nested, &["add", "."])?;
        git(&nested, &["config", "core.fsmonitor", "touch ran; false"])?;
        let command = Repo::open(scratch.path())?
            .commands()
            .untracked_directory_command(b"nested".as_bstr())?
            .context("it is a directory")?;
        let mut theirs = command.std_command();
        theirs.env("GIT_TEST_ASSUME_DIFFERENT_OWNER", "1");
        // A `safe.directory` of the machine's could trust it.
        theirs.envs(test_support::ISOLATED);
        let output = theirs.output()?;
        assert!(!output.status.success() && !nested.join("ran").exists());

        // A changed time has git refresh the index, where it can lock it.
        scratch.write("nested/file", "a")?;
        let index = std::fs::read(nested.join(".git/index"))?;
        assert!(command.std_command().output()?.status.success());
        assert_eq!(std::fs::read(nested.join(".git/index"))?, index);

        std::fs::remove_file(nested.join(".git/HEAD"))?;
        assert!(repository_in(&nested).is_err(), "nor the one around it");
        std::fs::remove_dir_all(nested.join(".git"))?;
        std::os::unix::fs::symlink("nowhere", nested.join(".git"))?;
        assert!(repository_in(&nested).is_err(), "nor the one around it");
        Ok(())
    }

    #[test]
    fn takes_the_git_in_use_again_but_no_other() -> Result<()> {
        let git = git_program().to_str().context("not UTF-8")?;
        use_git(git)?;
        use_git(git)?;
        assert!(use_git("/bin/sh").is_err(), "git has been run already");
        Ok(())
    }

    #[test]
    fn refuses_a_git_that_isnt_there() {
        for program in ["no-such-git", "/no/such/git", "./git", "/", ""] {
            let error = use_git(program).expect_err(program).to_string();
            assert!(
                error.contains(&format!("`git.path` is '{program}'")),
                "{error}"
            );
        }
    }

    #[test]
    fn reports_files_before_the_first_commit() -> Result<()> {
        let scratch = Scratch::new(&[])?;
        scratch.write("staged", "a")?;
        scratch.write("untracked", "a")?;
        scratch.git(&["add", "staged"])?;
        scratch.assert_status(&[(b"A ", "staged"), (b"??", "untracked")])
    }

    #[test]
    fn reports_staged_and_unstaged_changes() -> Result<()> {
        let scratch = Scratch::new(&[])?;
        for path in [
            "both",
            "deleted",
            "removed",
            "staged",
            "unstaged",
            "untracked-after-rm",
        ] {
            scratch.write(path, "a\n")?;
        }
        scratch.commit_all("one")?;
        scratch.write("both", "b\n")?;
        scratch.git(&["add", "both"])?;
        scratch.write("both", "c\n")?;
        std::fs::remove_file(scratch.path().join("deleted"))?;
        scratch.git(&["rm", "-q", "removed"])?;
        scratch.write("staged", "b\n")?;
        scratch.git(&["add", "staged"])?;
        scratch.write("unstaged", "b\n")?;
        scratch.git(&["rm", "-q", "--cached", "untracked-after-rm"])?;
        scratch.assert_status(&[
            (b"MM", "both"),
            (b" D", "deleted"),
            (b"D ", "removed"),
            (b"M ", "staged"),
            (b" M", "unstaged"),
            (b"D ", "untracked-after-rm"),
            (b"??", "untracked-after-rm"),
        ])
    }

    #[test]
    fn reports_staged_renames() -> Result<()> {
        let scratch = Scratch::new(&[])?;
        let contents = "a long enough line\n".repeat(10);
        scratch.write("old", &contents)?;
        scratch.write("old-modified", &contents)?;
        scratch.commit_all("one")?;
        scratch.git(&["mv", "old", "new"])?;
        scratch.git(&["mv", "old-modified", "new-modified"])?;
        scratch.write("new-modified", &format!("{contents}more\n"))?;
        scratch.assert_status(&[
            (b"R ", "new <- old"),
            (b"RM", "new-modified <- old-modified"),
        ])
    }

    #[test]
    fn finds_renames_at_the_threshold_asked_for() -> Result<()> {
        let scratch = Scratch::new(&[])?;
        let lines: String = (1..=10)
            .map(|line| format!("line number {line}\n"))
            .collect();
        scratch.write("old", &lines)?;
        scratch.commit_all("one")?;
        scratch.git(&["mv", "old", "new"])?;
        let changed = lines
            .replace("line number 1\n", "first\n")
            .replace("number 2", "two");
        scratch.write("new", &changed)?;
        scratch.git(&["add", "new"])?;
        scratch.assert_status_finding_renames(50, &[(b"R ", "new <- old")])?;
        scratch.assert_status_finding_renames(95, &[(b"A ", "new"), (b"D ", "old")])
    }

    #[test]
    fn reports_type_changes_and_the_executable_bit() -> Result<()> {
        let scratch = Scratch::new(&[])?;
        scratch.write("executable", "a\n")?;
        scratch.write("link", "a\n")?;
        scratch.commit_all("one")?;
        std::fs::set_permissions(
            scratch.path().join("executable"),
            std::os::unix::fs::PermissionsExt::from_mode(0o755),
        )?;
        scratch.git(&["add", "executable"])?;
        std::fs::remove_file(scratch.path().join("link"))?;
        std::os::unix::fs::symlink("executable", scratch.path().join("link"))?;
        scratch.assert_status(&[(b"M ", "executable"), (b" T", "link")])
    }

    #[test]
    fn reports_intent_to_add() -> Result<()> {
        let scratch = Scratch::new(&[])?;
        scratch.write("a", "a\n")?;
        scratch.git(&["add", "-N", "a"])?;
        scratch.assert_status(&[(b" A", "a")])
    }

    #[test]
    fn lists_untracked_files_in_directories_but_not_ignored_ones() -> Result<()> {
        let scratch = Scratch::new(&[])?;
        scratch.write(".gitignore", "ignored\n")?;
        scratch.commit_all("one")?;
        scratch.write("dir/sub/a", "a")?;
        scratch.write("dir/b", "a")?;
        scratch.write("ignored", "a")?;
        scratch.assert_status(&[(b"??", "dir/b"), (b"??", "dir/sub/a")])
    }

    #[test]
    fn follows_configured_untracked_files() -> Result<()> {
        let scratch = Scratch::new(&[])?;
        scratch.git(&["config", "status.showUntrackedFiles", "normal"])?;
        scratch.write("dir/a", "a")?;
        scratch.assert_status(&[(b"??", "dir")])
    }

    #[test]
    fn reports_a_nested_repository_as_one_entry() -> Result<()> {
        let scratch = Scratch::new(&[])?;
        git(scratch.path(), &["init", "-q", "nested"])?;
        scratch.write("nested/a", "a")?;
        scratch.assert_status(&[(b"??", "nested")])
    }

    #[test]
    fn reports_merge_conflicts() -> Result<()> {
        let scratch = Scratch::new(&[])?;
        scratch.write("both-modified", "a\n")?;
        scratch.write("deleted-by-them", "a\n")?;
        scratch.write("deleted-by-us", "a\n")?;
        scratch.commit_all("base")?;
        scratch.git(&["switch", "-q", "-c", "theirs"])?;
        scratch.write("both-added", "theirs\n")?;
        scratch.write("both-modified", "theirs\n")?;
        scratch.git(&["rm", "-q", "deleted-by-them"])?;
        scratch.write("deleted-by-us", "theirs\n")?;
        scratch.commit_all("theirs")?;
        scratch.git(&["switch", "-q", "main"])?;
        scratch.write("both-added", "ours\n")?;
        scratch.write("both-modified", "ours\n")?;
        scratch.write("deleted-by-them", "ours\n")?;
        scratch.git(&["rm", "-q", "deleted-by-us"])?;
        scratch.commit_all("ours")?;
        assert!(
            scratch.git(&["merge", "-q", "theirs"]).is_err(),
            "the merge should conflict"
        );
        scratch.assert_status(&[
            (b"AA", "both-added"),
            (b"UU", "both-modified"),
            (b"UD", "deleted-by-them"),
            (b"DU", "deleted-by-us"),
        ])
    }

    #[test]
    fn reports_submodule_changes() -> Result<()> {
        let upstream = Scratch::new(&[])?;
        upstream.write("a", "a\n")?;
        upstream.commit_all("one")?;
        let scratch = Scratch::new(&[])?;
        scratch.git(&[
            "submodule",
            "-q",
            "add",
            &upstream.path().to_string_lossy(),
            "moved",
        ])?;
        scratch.git(&[
            "submodule",
            "-q",
            "add",
            &upstream.path().to_string_lossy(),
            "dirty",
        ])?;
        scratch.git(&[
            "submodule",
            "-q",
            "add",
            &upstream.path().to_string_lossy(),
            "clean",
        ])?;
        scratch.commit_all("submodules")?;
        scratch.write("moved/b", "b\n")?;
        git(&scratch.path().join("moved"), &["add", "b"])?;
        git(
            &scratch.path().join("moved"),
            &["commit", "-q", "-m", "two"],
        )?;
        scratch.write("dirty/a", "b\n")?;
        scratch.assert_status(&[(b" M", "dirty"), (b" M", "moved")])
    }

    #[test]
    fn reads_reftable_repositories_through_git() -> Result<()> {
        let scratch = Scratch::new(&["--ref-format=reftable"])?;
        scratch.write("a", "a\n")?;
        scratch.commit_all("one")?;
        scratch.write("a", "b\n")?;
        let repo = Repo::open(scratch.path())?;
        assert!(
            repo.gix_status(RENAME_THRESHOLD, true).is_err(),
            "gix has learned reftable; drop the fallback"
        );
        assert_eq!(repo.status(RENAME_THRESHOLD)?, vec![file(b" M", "a")]);
        Ok(())
    }

    #[test]
    fn stamps_a_file_anew_once_its_diff_may_have_changed() -> Result<()> {
        let scratch = Scratch::new(&[])?;
        for name in ["a", "b", "gone"] {
            scratch.write(name, "one\n")?;
        }
        scratch.commit_all("one")?;
        scratch.write("a", "two\n")?;
        std::fs::remove_file(scratch.path().join("gone"))?;
        let stamps = |reading| -> Result<Vec<Option<u64>>> {
            let repo = Repo::open(scratch.path())?;
            let mut files = [file(b" M", "a"), file(b" D", "gone")];
            repo.stamp_files(&mut files, reading)?;
            Ok(files.iter().map(|file| file.stamp).collect())
        };
        let mut before = stamps(0)?;
        assert!(before.iter().all(Option::is_some), "{before:?}");
        assert_eq!(stamps(0)?, before);
        assert!(stamps(1)?.iter().zip(&before).all(|(a, b)| a != b));

        scratch.write("a", "six\n")?;
        let written = stamps(0)?;
        assert_ne!(written[0], before[0], "as long as it was");
        assert_eq!(written[1], before[1]);
        before = written;

        git(scratch.path(), &["add", "a"])?;
        let staged = stamps(0)?;
        assert_ne!(staged[0], before[0]);
        assert_eq!(staged[1], before[1]);

        git(scratch.path(), &["commit", "-q", "-m", "two"])?;
        assert_ne!(stamps(0)?[0], staged[0], "HEAD has it now");
        Ok(())
    }

    #[test]
    fn stamps_no_directory() -> Result<()> {
        let scratch = Scratch::new(&[])?;
        scratch.write("nested/a", "a\n")?;
        let mut files = [file(b"??", "nested")];
        Repo::open(scratch.path())?.stamp_files(&mut files, 0)?;
        assert_eq!(files[0].stamp, None);
        Ok(())
    }

    #[test]
    fn refreshes_stale_stat_data_in_the_index() -> Result<()> {
        let scratch = Scratch::new(&[])?;
        scratch.write("a", "a\n")?;
        scratch.commit_all("one")?;
        let index_path = scratch.path().join(".git/index");
        let index_before = std::fs::read(&index_path)?;
        std::fs::File::options()
            .write(true)
            .open(scratch.path().join("a"))?
            .set_modified(std::time::SystemTime::now() + std::time::Duration::from_secs(60))?;
        let repo = Repo::open(scratch.path())?;
        assert_eq!(repo.status_without_locks(RENAME_THRESHOLD)?, vec![]);
        assert_eq!(std::fs::read(&index_path)?, index_before);
        assert_eq!(repo.status(RENAME_THRESHOLD)?, vec![]);
        assert_ne!(
            std::fs::read(&index_path)?,
            index_before,
            "the index keeps a's stale mtime"
        );
        Ok(())
    }

    #[test]
    fn leaves_an_index_alone_that_gix_would_write_less_of() -> Result<()> {
        let cases: [(&str, &[&str]); 4] = [
            (
                "untracked cache",
                &["update-index", "--force-untracked-cache"],
            ),
            (
                "fsmonitor",
                &[
                    "-c",
                    "core.fsmonitor=/usr/bin/false",
                    "update-index",
                    "--fsmonitor",
                ],
            ),
            ("version 4", &["update-index", "--index-version", "4"]),
            ("resolved conflict", &["add", "conflicted"]),
        ];
        for (name, setup) in cases {
            let scratch = Scratch::new(&[])?;
            scratch.write("a", "a\n")?;
            scratch.write("conflicted", "base\n")?;
            scratch.commit_all("one")?;
            if name == "resolved conflict" {
                scratch.git(&["switch", "-q", "-c", "theirs"])?;
                scratch.write("conflicted", "theirs\n")?;
                scratch.commit_all("theirs")?;
                scratch.git(&["switch", "-q", "main"])?;
                scratch.write("conflicted", "ours\n")?;
                scratch.commit_all("ours")?;
                assert!(
                    scratch.git(&["merge", "-q", "theirs"]).is_err(),
                    "the merge should conflict"
                );
                scratch.write("conflicted", "ours\n")?;
            }
            scratch.git(setup)?;
            let index_path = scratch.path().join(".git/index");
            let index_before = std::fs::read(&index_path)?;
            std::fs::File::options()
                .write(true)
                .open(scratch.path().join("a"))?
                .set_modified(std::time::SystemTime::now() + std::time::Duration::from_secs(60))?;
            assert_eq!(
                Repo::open(scratch.path())?.status(RENAME_THRESHOLD)?,
                vec![],
                "{name}"
            );
            assert!(std::fs::read(&index_path)? == index_before, "{name}");
        }
        Ok(())
    }

    #[test]
    fn reads_sha256_repositories() -> Result<()> {
        let scratch = Scratch::new(&["--object-format=sha256"])?;
        scratch.write("a", "a\n")?;
        scratch.commit_all("one")?;
        scratch.write("a", "b\n")?;
        scratch.assert_status(&[(b" M", "a")])?;
        let repo = Repo::open(scratch.path())?;
        let commits = repo.commits(&repo.refs()?, 10, &["main".into()])?;
        assert_eq!(commits.len(), 1);
        Ok(())
    }

    #[test]
    fn opens_a_linked_worktree_from_a_subdirectory() -> Result<()> {
        let scratch = Scratch::new(&[])?;
        scratch.write("dir/a", "a\n")?;
        scratch.commit_all("one")?;
        let worktree = tempfile::tempdir()?;
        let worktree_path = worktree.path().join("linked");
        scratch.git(&["worktree", "add", "-q", &worktree_path.to_string_lossy()])?;
        std::fs::write(worktree_path.join("dir/a"), "b\n")?;
        let repo = Repo::open(&worktree_path.join("dir"))?;
        assert_eq!(repo.status(RENAME_THRESHOLD)?, vec![file(b" M", "dir/a")]);
        Ok(())
    }

    #[test]
    fn names_the_checked_out_branch() -> Result<()> {
        let scratch = Scratch::new(&[])?;
        assert_eq!(
            Repo::open(scratch.path())?.head()?,
            Head::Branch("main".into()),
            "unborn"
        );
        scratch.write("a", "a\n")?;
        scratch.commit_all("one")?;
        assert_eq!(
            Repo::open(scratch.path())?.head()?,
            Head::Branch("main".into())
        );
        Ok(())
    }

    #[test]
    fn names_a_detached_heads_commit() -> Result<()> {
        let scratch = Scratch::new(&[])?;
        scratch.write("a", "a\n")?;
        scratch.commit_all("one")?;
        scratch.git(&["switch", "-q", "--detach"])?;
        let Head::Detached(id) = Repo::open(scratch.path())?.head()? else {
            bail!("HEAD should be detached");
        };
        assert_eq!(id.len(), 7, "{id}");
        Ok(())
    }

    #[test]
    fn names_the_branch_in_a_reftable_repository() -> Result<()> {
        let scratch = Scratch::new(&["--ref-format=reftable"])?;
        scratch.write("a", "a\n")?;
        scratch.commit_all("one")?;
        assert_eq!(
            Repo::open(scratch.path())?.head()?,
            Head::Branch("main".into())
        );
        Ok(())
    }

    #[test]
    fn names_a_branch_a_tag_shares_its_name_with() -> Result<()> {
        for init_args in [&[][..], &["--ref-format=reftable"]] {
            let scratch = Scratch::new(init_args)?;
            scratch.write("a", "a\n")?;
            scratch.commit_all("one")?;
            scratch.git(&["tag", "main"])?;
            let repo = Repo::open(scratch.path())?;
            assert_eq!(repo.head()?, Head::Branch("main".into()));
            assert_eq!(repo.worktrees()?[0].branch.as_deref(), Some("main"));
        }
        Ok(())
    }

    #[test]
    fn says_when_the_commit_head_is_at_cannot_be_read() -> Result<()> {
        let scratch = Scratch::new(&[])?;
        assert!(Repo::open(scratch.path())?.refs().is_ok(), "unborn");
        scratch.write("a", "a\n")?;
        scratch.commit_all("one")?;
        scratch.write(".git/HEAD", &format!("{}\n", "1".repeat(40)))?;
        assert!(Repo::open(scratch.path())?.refs().is_err());
        Ok(())
    }

    #[test]
    fn finds_the_commit_head_is_at_in_a_reftable_repository() -> Result<()> {
        let scratch = Scratch::new(&["--ref-format=reftable"])?;
        scratch.write("a", "a\n")?;
        scratch.commit_all("one")?;
        scratch.git(&["branch", "behind"])?;
        scratch.write("a", "b\n")?;
        scratch.commit_all("two")?;
        let repo = Repo::open(scratch.path())?;
        assert_eq!(
            repo.head_hash()?,
            git(scratch.path(), &["rev-parse", "HEAD"])?.trim()
        );
        assert!(!repo.can_fast_forward_to("behind")?);
        Ok(())
    }

    #[test]
    fn lists_worktrees_and_submodules_in_a_reftable_repository() -> Result<()> {
        let scratch = Scratch::new(&["--ref-format=reftable"])?;
        scratch.write("a", "a\n")?;
        scratch.commit_all("one")?;
        let parent = tempfile::tempdir()?;
        for name in ["detached", "gone", "linked"] {
            let path = parent.path().join(name);
            scratch.git(&["worktree", "add", "-q", &path.to_string_lossy()])?;
        }
        git(
            &parent.path().join("detached"),
            &["switch", "-q", "--detach"],
        )?;
        std::fs::remove_dir_all(parent.path().join("gone"))?;
        let id = git(scratch.path(), &["rev-parse", "--short", "HEAD"])?;
        let repo = Repo::open(scratch.path())?;
        let listed: Vec<(Option<String>, String)> = repo
            .worktrees()?
            .into_iter()
            .map(|worktree| (worktree.branch, worktree.head))
            .collect();
        assert_eq!(
            listed,
            [
                (Some("main".into()), String::new()),
                (None, id.trim().into()),
                (Some("gone".into()), String::new()),
                (Some("linked".into()), String::new()),
            ]
        );
        assert_eq!(repo.submodules()?, []);
        scratch.write(
            ".gitmodules",
            "[submodule \"lib\"]\n\tpath = lib\n\turl = ./lib\n",
        )?;
        scratch.git(&["add", ".gitmodules"])?;
        std::fs::remove_file(scratch.path().join(".gitmodules"))?;
        let submodules = Repo::open(scratch.path())?.submodules()?;
        assert_eq!(submodules.len(), 1, "the index still has `.gitmodules`");
        Ok(())
    }

    #[test]
    fn diffs_unstaged_staged_and_untracked_changes() -> Result<()> {
        let scratch = Scratch::new(&[])?;
        scratch.write("a", "one\n")?;
        scratch.commit_all("one")?;
        scratch.write("a", "staged\n")?;
        scratch.git(&["add", "a"])?;
        scratch.write("a", "unstaged\n")?;
        scratch.write("new", "untracked\n")?;
        let repo = Repo::open(scratch.path())?;
        let diff = |path: &str, side| -> Result<String> {
            run_diff(&repo, &[path], side, &diff_options())
        };
        let unstaged = diff("a", DiffSide::Unstaged)?;
        assert!(unstaged.contains("unstaged"), "{unstaged}");
        assert!(unstaged.contains('\x1b'), "the diff should be coloured");
        let staged = diff("a", DiffSide::Staged)?;
        assert!(
            staged.contains("staged") && !staged.contains("unstaged"),
            "{staged}"
        );
        let untracked = diff("new", DiffSide::Untracked)?;
        assert!(untracked.contains("untracked"), "{untracked}");
        Ok(())
    }

    #[test]
    fn diffs_a_directorys_untracked_files_as_new_ones_without_touching_the_index() -> Result<()> {
        let scratch = Scratch::new(&[])?;
        scratch.write("dir/a", "one\n")?;
        scratch.commit_all("one")?;
        scratch.write("dir/a", "changed\n")?;
        scratch.write("dir/sub/new", "untracked\n")?;
        scratch.write("other", "elsewhere\n")?;
        let commands = Repo::open(scratch.path())?.commands();
        let diff = |path: &str| -> Result<(String, bool)> {
            let paths = [path.as_bytes().as_bstr()];
            let (command, index) =
                commands.unstaged_diff_command(&paths, &diff_options().plain())?;
            let output = command.std_command().output()?;
            Ok((output.stdout.to_str_lossy().into_owned(), index.is_some()))
        };

        let (directory, copied) = diff("dir")?;
        assert!(directory.contains("+changed"), "{directory}");
        assert!(
            directory.contains("new file mode") && directory.contains("+untracked"),
            "{directory}"
        );
        assert!(!directory.contains("elsewhere"), "{directory}");
        assert!(copied, "the index copy outlives the command");
        assert_eq!(
            git(scratch.path(), &["status", "--porcelain"])?,
            " M dir/a\n?? dir/sub/\n?? other\n",
            "the repository's own index is untouched"
        );

        let (file, copied) = diff("dir/a")?;
        assert!(file.contains("+changed"), "{file}");
        assert!(!copied, "a tracked file needs no index of its own");
        Ok(())
    }

    fn diff_options() -> DiffOptions {
        DiffOptions {
            color: true,
            ext_diff: false,
            context: 3,
            rename_threshold: 50,
            ignore_whitespace: false,
            extra_args: Vec::new(),
            order: None,
        }
    }

    fn run_diff(
        repo: &Repo,
        paths: &[&str],
        side: DiffSide,
        options: &DiffOptions,
    ) -> Result<String> {
        let paths: Vec<&BStr> = paths.iter().map(|path| path.as_bytes().as_bstr()).collect();
        let command = repo.commands().diff_command(&paths, side, options)?;
        let output = Command::new(git_program())
            .current_dir(&command.workdir)
            .args(&command.args)
            .output()?;
        Ok(output.stdout.to_str_lossy().into_owned())
    }

    #[test]
    fn opens_diffs_in_the_configured_tool() -> Result<()> {
        let scratch = Scratch::new(&[])?;
        let path = scratch.path();
        for file in ["a", "b"] {
            std::fs::write(path.join(file), "one\n")?;
        }
        git(path, &["add", "."])?;
        git(path, &["commit", "-qm", "one"])?;
        git(path, &["config", "diff.tool", "print"])?;
        git(
            path,
            &[
                "config",
                "difftool.print.cmd",
                "diff -r \"$LOCAL\" \"$REMOTE\" || true",
            ],
        )?;
        let commands = Repo::open(path)?.commands();
        let shown = |diff: &ToolDiff, paths: &[&str], is_of_one_file| -> Result<String> {
            let paths: Vec<&BStr> = paths.iter().map(|path| path.as_bytes().as_bstr()).collect();
            let command = commands.difftool_command(diff, &paths, is_of_one_file)?;
            let printed = command.stdout()?;
            Ok(printed
                .to_str_lossy()
                .lines()
                .filter(|line| line.starts_with(['<', '>']))
                .collect::<Vec<_>>()
                .join(" "))
        };
        let head = || Ok::<_, anyhow::Error>(git(path, &["rev-parse", "HEAD"])?.trim().to_owned());
        let root = head()?;
        std::fs::write(path.join("a"), "two\n")?;
        std::fs::write(path.join("b"), "two\n")?;
        git(path, &["commit", "-qam", "two"])?;
        std::fs::write(path.join("a"), "three\n")?;
        git(path, &["add", "a"])?;
        std::fs::write(path.join("a"), "four\n")?;

        assert_eq!(shown(&ToolDiff::Unstaged, &["a"], true)?, "< three > four");
        assert_eq!(shown(&ToolDiff::Staged, &["a"], true)?, "< two > three");
        let since = ToolDiff::WorkingTreeSince(root.clone());
        assert_eq!(shown(&since, &["a"], true)?, "< one > four");
        let commit = ToolDiff::Commit(head()?);
        assert_eq!(shown(&commit, &[], false)?, "< one > two < one > two");
        let between = ToolDiff::Between {
            from: Some(head()?),
            to: root.clone(),
        };
        assert_eq!(shown(&between, &["b"], true)?, "< two > one");
        let against_nothing =
            commands.difftool_command(&ToolDiff::Commit(root.clone()), &[], false)?;
        let ends = [commands.object_hash.empty_tree().to_string(), root].map(OsString::from);
        assert!(against_nothing.args.windows(2).any(|args| args == ends));
        Ok(())
    }

    #[test]
    fn diffs_more_paths_than_a_command_line_takes() -> Result<()> {
        let scratch = Scratch::new(&[])?;
        for name in ["old", "single 'quoted'", "hidden"] {
            scratch.write(name, &format!("{name}\n").repeat(9))?;
        }
        scratch.commit_all("one")?;
        scratch.git(&["mv", "old", "new"])?;
        scratch.write("single 'quoted'", "changed\n")?;
        scratch.write("hidden", "changed\n")?;
        scratch.git(&["add", "."])?;
        let repo = Repo::open(scratch.path())?;
        let unchanged: Vec<String> = (0..20_000)
            .map(|index| format!("a/directory/with/rather/a/long/path/to/its/files/{index}"))
            .collect();
        let paths: Vec<&str> = ["new", "old"]
            .into_iter()
            .chain(unchanged.iter().map(String::as_str))
            .chain(["single 'quoted'"])
            .collect();
        let diff = run_diff(&repo, &paths, DiffSide::Staged, &diff_options().plain())?;
        assert!(diff.contains("rename from old\nrename to new\n"), "{diff}");
        assert!(diff.contains("+changed\n"), "{diff}");
        assert!(!diff.contains("hidden"), "{diff}");
        Ok(())
    }

    #[test]
    fn shows_the_files_in_the_order_given_then_the_rest_by_path() -> Result<()> {
        let scratch = Scratch::new(&[])?;
        // Unescaped, each of the first would also match the one after it, which comes later.
        let order = [
            "z[b]",
            "zb",
            "y*",
            "yellow",
            "x?",
            "xx",
            "#w",
            "v\\v",
            "new\nline",
            " u ",
            "dir/t",
            "é",
        ];
        for path in order.iter().chain(&["b", "a"]) {
            scratch.write(path, "1\n")?;
        }
        scratch.git(&["add", "."])?;
        let mut reversed = order;
        reversed.reverse();
        let repo = Repo::open(scratch.path())?;
        for order in [order, reversed] {
            let options = DiffOptions {
                order: Some(Arc::new(OrderFile::new(&order)?)),
                extra_args: vec!["--name-only".into(), "-z".into()],
                ..diff_options()
            };
            let names = run_diff(&repo, &[], DiffSide::Staged, &options)?;
            let names: Vec<_> = names.split_terminator('\0').collect();
            assert_eq!(names, [&order[..], &["a", "b"]].concat());
        }
        Ok(())
    }

    #[test]
    fn passes_the_diff_options_to_git() -> Result<()> {
        let scratch = Scratch::new(&[])?;
        scratch.write("a", "1\n2\n3\n4\n5\n6\n7\nsame words\n")?;
        scratch.commit_all("one")?;
        scratch.write("a", "1\n2\n3\n4\n5\n6\n7\nsame  words\n")?;
        let repo = Repo::open(scratch.path())?;
        let plain = DiffOptions {
            color: false,
            ..diff_options()
        };
        let one_line = DiffOptions {
            context: 1,
            ..plain.clone()
        };
        let diff = run_diff(&repo, &["a"], DiffSide::Unstaged, &one_line)?;
        assert!(diff.contains("@@ -7,2 +7,2 @@"), "{diff}");
        assert!(!diff.contains('\x1b'), "{diff}");
        let ignoring = DiffOptions {
            ignore_whitespace: true,
            ..plain.clone()
        };
        assert_eq!(run_diff(&repo, &["a"], DiffSide::Unstaged, &ignoring)?, "");
        let words = DiffOptions {
            extra_args: vec!["--word-diff".into()],
            ..plain
        };
        let diff = run_diff(&repo, &["a"], DiffSide::Unstaged, &words)?;
        assert!(
            !diff.contains("\n-same words"),
            "a word diff has no removed lines: {diff}"
        );
        Ok(())
    }

    #[test]
    fn shows_a_commits_stat_and_patch() -> Result<()> {
        let scratch = Scratch::new(&[])?;
        scratch.write("a", "one\n")?;
        scratch.write("b", "one\n")?;
        scratch.commit_all("first")?;
        scratch.write("a", "two\n")?;
        scratch.write("b", "two\n")?;
        scratch.commit_all("second")?;
        let repo = Repo::open(scratch.path())?;
        let plain = DiffOptions {
            color: false,
            ..diff_options()
        };
        let show = |paths: &[&str]| -> Result<String> {
            let paths: Vec<&BStr> = paths.iter().map(|path| path.as_bytes().as_bstr()).collect();
            let command = repo.commands().show_command("HEAD", &paths, &plain)?;
            let output = Command::new(git_program())
                .current_dir(&command.workdir)
                .args(&command.args)
                .output()?;
            Ok(output.stdout.to_str_lossy().into_owned())
        };
        let whole = show(&[])?;
        assert!(whole.contains("second"), "{whole}");
        assert!(whole.contains(" 2 files changed"), "{whole}");
        assert!(
            whole.contains("diff --git a/a b/a\n") && whole.contains("b/b\n"),
            "{whole}"
        );
        let one = show(&["b"])?;
        assert!(
            !one.contains("a/a") && one.contains("-one\n+two\n"),
            "{one}"
        );
        Ok(())
    }

    #[test]
    fn diffs_a_file_of_a_commit_and_of_a_root_commit() -> Result<()> {
        let scratch = Scratch::new(&[])?;
        scratch.write("a", "one\n")?;
        scratch.commit_all("first")?;
        scratch.write("a", "two\n")?;
        scratch.commit_all("second")?;
        let repo = Repo::open(scratch.path())?;
        let commits = repo.commits(&repo.refs()?, 2, &[])?;
        let [second, first] = &commits[..] else {
            bail!("two commits");
        };
        let plain = DiffOptions {
            color: false,
            ..diff_options()
        };
        let diff = |hash: &str, parent: Option<&str>| -> Result<String> {
            let command = repo.commands().commit_diff_command(
                hash,
                parent,
                &["a".as_bytes().as_bstr()],
                &plain,
            )?;
            let output = Command::new(git_program())
                .current_dir(&command.workdir)
                .args(&command.args)
                .output()?;
            Ok(output.stdout.to_str_lossy().into_owned())
        };
        let changed = diff(&second.hash, second.parents.first().map(String::as_str))?;
        assert!(changed.contains("-one\n+two\n"), "{changed}");
        let added = diff(&first.hash, None)?;
        assert!(
            added.contains("new file mode") && added.contains("+one\n"),
            "{added}"
        );
        Ok(())
    }

    #[test]
    fn diffs_a_range_of_commits_and_one_from_the_root() -> Result<()> {
        let scratch = Scratch::new(&[])?;
        scratch.write("a", "one\n")?;
        scratch.commit_all("first")?;
        scratch.write("b", "one\n")?;
        scratch.commit_all("second")?;
        scratch.write("a", "two\n")?;
        scratch.commit_all("third")?;
        let repo = Repo::open(scratch.path())?;
        let commits = repo.commits(&repo.refs()?, 3, &[])?;
        let [third, second, _] = &commits[..] else {
            bail!("three commits");
        };
        let plain = DiffOptions {
            color: false,
            ..diff_options()
        };
        let diff = |parent: Option<&str>| -> Result<String> {
            let command =
                repo.commands()
                    .range_diff_command(parent, &third.hash, &[], true, &plain)?;
            let output = Command::new(git_program())
                .current_dir(&command.workdir)
                .args(&command.args)
                .output()?;
            Ok(output.stdout.to_str_lossy().into_owned())
        };
        let range = diff(second.parents.first().map(String::as_str))?;
        assert!(range.contains(" 2 files changed"), "{range}");
        assert!(
            range.contains("-one\n+two\n") && range.contains("new file mode"),
            "{range}"
        );
        let from_root = diff(None)?;
        assert!(from_root.contains("+two\n"), "{from_root}");
        assert!(!from_root.contains("-one\n"), "{from_root}");
        Ok(())
    }

    #[test]
    fn prefixes_the_paths_whatever_the_config_says() -> Result<()> {
        let scratch = Scratch::new(&[])?;
        scratch.write("a", "one\n")?;
        scratch.commit_all("one")?;
        scratch.write("a", "two\n")?;
        scratch.git(&["config", "diff.noprefix", "true"])?;
        scratch.git(&["config", "diff.srcPrefix", "old:"])?;
        let repo = Repo::open(scratch.path())?;
        let plain = DiffOptions {
            color: false,
            ..diff_options()
        };
        let diff = run_diff(&repo, &["a"], DiffSide::Unstaged, &plain)?;
        assert!(diff.starts_with("diff --git a/a b/a\n"), "{diff}");
        Ok(())
    }

    fn index_content(scratch: &Scratch, path: &str) -> Result<String> {
        let output = Command::new(git_program())
            .current_dir(scratch.path())
            .args(["show", &format!(":{path}")])
            .output()?;
        Ok(output.stdout.to_str_lossy().into_owned())
    }

    #[test]
    fn applies_a_patch_to_the_index_and_takes_it_back_out() -> Result<()> {
        let scratch = Scratch::new(&[])?;
        scratch.write("f", "one\ntwo\n")?;
        scratch.commit_all("one")?;
        scratch.write("f", "ONE\ntwo\nthree\n")?;
        let repo = Repo::open(scratch.path())?;
        let patch = "--- a/f\n+++ b/f\n@@ -1,2 +1,3 @@\n one\n two\n+three\n";
        repo.apply_to_index(patch, false)?;
        assert_eq!(index_content(&scratch, "f")?, "one\ntwo\nthree\n");
        repo.apply_to_index(patch, true)?;
        assert_eq!(index_content(&scratch, "f")?, "one\ntwo\n");
        let error = repo
            .apply_to_index("--- a/f\n+++ b/f\n@@ -1 +1 @@\n-nine\n+NINE\n", false)
            .err()
            .map(|error| error.to_string());
        assert!(
            error
                .as_deref()
                .is_some_and(|error| error.contains("patch does not apply")),
            "{error:?}"
        );
        Ok(())
    }

    #[test]
    fn reads_a_plain_diff_whatever_it_is_shown_with() -> Result<()> {
        let scratch = Scratch::new(&[])?;
        scratch.write("f", "one\nsame words\n")?;
        scratch.commit_all("one")?;
        scratch.write("f", "two\nsame  words\n")?;
        scratch.write("new", "new\n")?;
        let repo = Repo::open(scratch.path())?;
        let shown = DiffOptions {
            ignore_whitespace: true,
            extra_args: vec!["--color-words".into()],
            ..diff_options()
        };
        let diff = repo.plain_diff(&["f".as_bytes().as_bstr()], DiffSide::Unstaged, &shown)?;
        assert!(
            diff.contains("\n-one\n-same words\n+two\n+same  words\n"),
            "a patch's context must match the file, whitespace and all: {diff}"
        );
        assert!(!diff.contains('\x1b'), "{diff}");
        let untracked =
            repo.plain_diff(&["new".as_bytes().as_bstr()], DiffSide::Untracked, &shown)?;
        assert!(untracked.contains("+new\n"), "{untracked}");
        Ok(())
    }

    #[test]
    fn stages_and_unstages_whole_files() -> Result<()> {
        let scratch = Scratch::new(&[])?;
        scratch.write("tracked", "one\n")?;
        scratch.commit_all("one")?;
        scratch.write("tracked", "two\n")?;
        scratch.write("new", "new\n")?;
        let repo = Repo::open(scratch.path())?;
        let status = |repo: &Repo| -> Result<Vec<String>> {
            let mut files: Vec<String> = repo
                .status(50)?
                .iter()
                .map(|file| format!("{} {}", file.short_status.as_bstr(), file.path))
                .collect();
            files.sort();
            Ok(files)
        };
        repo.stage_file("tracked".as_bytes().as_bstr())?;
        repo.stage_file("new".as_bytes().as_bstr())?;
        assert_eq!(status(&repo)?, ["A  new", "M  tracked"]);
        repo.unstage(&["tracked".as_bytes().as_bstr()])?;
        repo.unstage(&["new".as_bytes().as_bstr()])?;
        assert_eq!(status(&repo)?, [" M tracked", "?? new"]);
        Ok(())
    }

    #[test]
    fn unstages_a_new_file_without_the_directory_it_replaced() -> Result<()> {
        let scratch = Scratch::new(&[])?;
        scratch.write("dir/y", "one\n")?;
        scratch.commit_all("one")?;
        scratch.git(&["rm", "-rq", "dir"])?;
        scratch.write("dir", "new\n")?;
        scratch.git(&["add", "dir"])?;
        Repo::open(scratch.path())?.unstage(&[b"dir".as_bstr()])?;
        scratch.assert_status(&[(b"D ", "dir/y"), (b"??", "dir")])
    }

    #[test]
    fn unstages_before_the_first_commit() -> Result<()> {
        let scratch = Scratch::new(&[])?;
        for path in ["deleted", "new"] {
            scratch.write(path, "one\n")?;
        }
        scratch.git(&["add", "."])?;
        std::fs::remove_file(scratch.path().join("deleted"))?;
        Repo::open(scratch.path())?.unstage(&[b"deleted".as_bstr(), b"new".as_bstr()])?;
        scratch.assert_status(&[(b"??", "new")])
    }

    #[test]
    fn stages_a_files_deletion_without_the_directory_in_its_place() -> Result<()> {
        let scratch = Scratch::new(&[])?;
        scratch.write("replaced", "one\n")?;
        scratch.commit_all("one")?;
        std::fs::remove_file(scratch.path().join("replaced"))?;
        scratch.write("replaced/untracked", "precious\n")?;
        Repo::open(scratch.path())?.stage_file(b"replaced".as_bstr())?;
        scratch.assert_status(&[(b"D ", "replaced"), (b"??", "replaced/untracked")])
    }

    #[test]
    fn stages_the_deletion_of_a_file_under_a_link() -> Result<()> {
        let scratch = Scratch::new(&[])?;
        for path in ["dir/a", "other/a"] {
            scratch.write(path, "one\n")?;
        }
        scratch.commit_all("one")?;
        std::fs::remove_dir_all(scratch.path().join("dir"))?;
        std::os::unix::fs::symlink("other", scratch.path().join("dir"))?;
        Repo::open(scratch.path())?.stage_file(b"dir/a".as_bstr())?;
        scratch.assert_status(&[(b"D ", "dir/a"), (b"??", "dir")])
    }

    #[test]
    fn gives_the_worktree_as_an_absolute_path() -> Result<()> {
        let scratch = Scratch::new(&[])?;
        std::fs::create_dir(scratch.path().join("dir"))?;
        let repo = Repo::open(&scratch.path().join("dir/.."))?;
        assert_eq!(repo.workdir(), scratch.path().canonicalize()?);
        Ok(())
    }

    #[test]
    fn diffs_a_rename_from_both_paths() -> Result<()> {
        let scratch = Scratch::new(&[])?;
        scratch.write("old", &"a long enough line\n".repeat(10))?;
        scratch.commit_all("one")?;
        scratch.git(&["mv", "old", "new"])?;
        let repo = Repo::open(scratch.path())?;
        let diff = run_diff(&repo, &["new", "old"], DiffSide::Staged, &diff_options())?;
        assert!(diff.contains("rename from old"), "{diff}");
        Ok(())
    }

    #[test]
    fn finds_changes_without_context_whatever_the_settings() -> Result<()> {
        let scratch = Scratch::new(&[])?;
        std::fs::write(scratch.path().join("file"), "1\n2\n3\n4\n5\n")?;
        scratch.git(&["add", "file"])?;
        std::fs::write(scratch.path().join("file"), "one\n2\n3\n4\nfive\n")?;
        std::fs::write(scratch.path().join(".gitattributes"), "file diff=upper\n")?;
        scratch.git(&["config", "diff.interHunkContext", "9"])?;
        scratch.git(&["config", "diff.upper.textconv", "echo converted; cat"])?;
        let repo = Repo::open(scratch.path())?;
        let path = repo.workdir().join("file");
        let diff = repo.commands().changes_since(None, repo.workdir(), &path)?;
        let hunks: Vec<&str> = diff.lines().filter(|line| line.starts_with("@@")).collect();
        assert_eq!(hunks, ["@@ -1 +1 @@", "@@ -5 +5 @@"]);
        Ok(())
    }

    #[test]
    fn reads_core_editor() -> Result<()> {
        let scratch = Scratch::new(&[])?;
        assert_eq!(Repo::open(scratch.path())?.commands().core_editor(), None);
        scratch.git(&["config", "core.editor", "code -w"])?;
        assert_eq!(
            Repo::open(scratch.path())?
                .commands()
                .core_editor()
                .as_deref(),
            Some("code -w")
        );
        Ok(())
    }

    fn log(scratch: &Scratch) -> Result<String> {
        let output = Command::new(git_program())
            .current_dir(scratch.path())
            .args(["log", "--format=%B--"])
            .output()?;
        Ok(output.stdout.to_str_lossy().into_owned())
    }

    /// Runs `command` with the test git config so commits have an author and stay unsigned.
    fn run_as_poorgit(command: &GitCommand) -> Result<()> {
        test_support::isolate();
        command.run()
    }

    #[test]
    fn commits_with_a_summary_and_description_then_amends() -> Result<()> {
        let scratch = Scratch::new(&[])?;
        scratch.write("a", "a\n")?;
        scratch.git(&["add", "a"])?;
        let repo = Repo::open(scratch.path())?;
        run_as_poorgit(&repo.commit_command("summary", "line one\nline two", false))?;
        assert_eq!(log(&scratch)?, "summary\n\nline one\nline two\n--\n");
        scratch.write("b", "b\n")?;
        scratch.git(&["add", "b"])?;
        run_as_poorgit(&repo.amend_command())?;
        assert_eq!(log(&scratch)?, "summary\n\nline one\nline two\n--\n");
        assert_eq!(repo.status(RENAME_THRESHOLD)?, vec![]);
        Ok(())
    }

    #[test]
    fn gives_a_failing_hooks_output() -> Result<()> {
        let scratch = Scratch::new(&[])?;
        test_support::write_executable(
            &scratch.path().join(".git/hooks/pre-commit"),
            "#!/bin/sh\necho checking\necho 'lint failed' >&2\nexit 1\n",
        )?;
        scratch.write("a", "a\n")?;
        scratch.git(&["add", "a"])?;
        let repo = Repo::open(scratch.path())?;
        let error = run_as_poorgit(&repo.commit_command("one", "", false))
            .err()
            .map(|error| error.to_string());
        assert_eq!(error.as_deref(), Some("checking\nlint failed"));
        run_as_poorgit(&repo.commit_command("one", "", true))?;
        assert_eq!(log(&scratch)?, "one\n--\n", "the hook is skipped");
        Ok(())
    }

    #[test]
    fn finds_the_hooks_git_runs() -> Result<()> {
        let scratch = Scratch::new(&[])?;
        let repo = Repo::open(scratch.path())?;
        assert!(!repo.has_hook("pre-push")?);
        scratch.write(".git/hooks/pre-push", "#!/bin/sh\n")?;
        assert!(
            !repo.has_hook("pre-push")?,
            "git skips it unless executable"
        );
        let executable = std::os::unix::fs::PermissionsExt::from_mode(0o755);
        std::fs::set_permissions(scratch.path().join(".git/hooks/pre-push"), executable)?;
        assert!(repo.has_hook("pre-push")?);
        assert!(!repo.has_hook("pre-commit")?);
        scratch.git(&["config", "core.hooksPath", "elsewhere"])?;
        assert!(!repo.has_hook("pre-push")?, "it looks in core.hooksPath");
        Ok(())
    }

    #[test]
    fn adds_a_co_author_after_the_others() {
        assert_eq!(
            with_co_author("subject", "A <a@x>"),
            "subject\n\nCo-authored-by: A <a@x>"
        );
        assert_eq!(
            with_co_author("subject\n\nbody\n", "A <a@x>"),
            "subject\n\nbody\n\nCo-authored-by: A <a@x>"
        );
        assert_eq!(
            with_co_author("subject\n\nCo-authored-by: B <b@x>", "A <a@x>"),
            "subject\n\nCo-authored-by: B <b@x>\nCo-authored-by: A <a@x>"
        );
    }

    #[test]
    fn amends_an_attribute_of_head() -> Result<()> {
        let scratch = Scratch::new(&[])?;
        scratch.write("a", "a\n")?;
        scratch.commit_all("subject")?;
        let repo = Repo::open(scratch.path())?;
        let head = repo.head_hash()?;
        let amend = |attribute: AuthorChange| -> Result<()> {
            let mut command = repo.amend_attribute_command(&head, &attribute)?;
            command.env.extend(
                test_support::ISOLATED.map(|(name, value)| (name.to_owned(), value.to_owned())),
            );
            command.run()
        };
        amend(AuthorChange::Set("Someone <someone@example.com>".into()))?;
        assert_eq!(
            test_support::git(scratch.path(), &["log", "-1", "--format=%an <%ae>"])?,
            "Someone <someone@example.com>\n"
        );
        amend(AuthorChange::AddCoAuthor(
            "Other <other@example.com>".into(),
        ))?;
        assert_eq!(
            test_support::git(scratch.path(), &["log", "-1", "--format=%B"])?.trim(),
            "subject\n\nCo-authored-by: Other <other@example.com>"
        );
        amend(AuthorChange::Reset)?;
        assert_eq!(
            test_support::git(scratch.path(), &["log", "-1", "--format=%an"])?,
            "poorgit\n"
        );
        Ok(())
    }

    #[test]
    fn says_whether_git_signs_commits_and_tags() -> Result<()> {
        let scratch = Scratch::new(&[])?;
        scratch.git(&["config", "commit.gpgSign", "no"])?;
        assert!(!Repo::open(scratch.path())?.signs_commits()?);
        scratch.git(&["config", "commit.gpgSign", "yes"])?;
        assert!(Repo::open(scratch.path())?.signs_commits()?);
        scratch.git(&["config", "tag.gpgSign", "false"])?;
        assert!(!Repo::open(scratch.path())?.signs_tags()?);
        scratch.git(&["config", "tag.gpgSign", "true"])?;
        assert!(Repo::open(scratch.path())?.signs_tags()?);
        Ok(())
    }

    #[test]
    fn stages_everything() -> Result<()> {
        let scratch = Scratch::new(&[])?;
        scratch.write("tracked", "one\n")?;
        scratch.commit_all("one")?;
        scratch.write("tracked", "two\n")?;
        scratch.write("new", "new\n")?;
        let repo = Repo::open(scratch.path())?;
        repo.stage_all()?;
        assert_eq!(
            repo.status(RENAME_THRESHOLD)?,
            vec![file(b"A ", "new"), file(b"M ", "tracked")]
        );
        Ok(())
    }

    #[test]
    fn stages_the_changes_to_files_in_the_index_alone() -> Result<()> {
        let scratch = Scratch::new(&[])?;
        for path in [
            "[ab]",
            "a",
            "caf\u{e9} \"1\"\n",
            "deleted",
            "moved",
            "replaced",
            "untracked since",
            "conflicted",
        ] {
            scratch.write(path, "one\n")?;
        }
        scratch.git(&["init", "-q", "lib"])?;
        git(
            &scratch.path().join("lib"),
            &["commit", "-q", "--allow-empty", "-m", "one"],
        )?;
        scratch.commit_all("one")?;
        scratch.git(&["switch", "-q", "-c", "topic"])?;
        scratch.write("conflicted", "theirs\n")?;
        scratch.write("added", "theirs\n")?;
        scratch.commit_all("theirs")?;
        scratch.git(&["switch", "-q", "main"])?;
        scratch.write("conflicted", "ours\n")?;
        scratch.commit_all("ours")?;
        assert!(scratch.git(&["merge", "topic"]).is_err());

        git(
            &scratch.path().join("lib"),
            &["commit", "-q", "--allow-empty", "-m", "two"],
        )?;
        for path in ["[ab]", "added", "caf\u{e9} \"1\"\n", "untracked since"] {
            scratch.write(path, "two\n")?;
        }
        std::fs::remove_file(scratch.path().join("deleted"))?;
        std::fs::rename(scratch.path().join("moved"), scratch.path().join("new"))?;
        scratch.git(&["add", "-N", "new"])?;
        std::fs::remove_file(scratch.path().join("replaced"))?;
        scratch.write("replaced/untracked", "precious\n")?;
        scratch.write("untracked", "precious\n")?;
        let repo = Repo::open(scratch.path())?;
        let unstaged = repo.unstaged_files()?;
        assert_eq!(
            unstaged,
            [
                "[ab]",
                "added",
                "caf\u{e9} \"1\"\n",
                "deleted",
                "moved",
                "new",
                "replaced",
                "untracked since",
            ]
        );

        scratch.git(&["rm", "-q", "--cached", "untracked since"])?;
        scratch.write("a", "changed since\n")?;
        repo.stage_unstaged(&unstaged)?;
        assert_eq!(repo.unstaged_files()?, ["a"]);
        let status = git(scratch.path(), &["status", "--porcelain", "--no-renames"])?;
        assert_eq!(
            status.lines().collect::<Vec<_>>(),
            [
                "M  [ab]",
                " M a",
                "A  added",
                "M  \"caf\\303\\251 \\\"1\\\"\\n\"",
                "UU conflicted",
                "D  deleted",
                " M lib",
                "D  moved",
                "A  new",
                "D  replaced",
                "D  \"untracked since\"",
                "?? replaced/",
                "?? untracked",
                "?? \"untracked since\"",
            ]
        );
        Ok(())
    }

    /// A clone of a repository with `one` on `main`, and a `feature` branch checked out with
    /// `two` pushed to its upstream and `three` not, tagged `v3`.
    fn cloned_with_a_feature_branch(init_args: &[&str]) -> Result<(Scratch, Scratch)> {
        let upstream = Scratch::new(&["--bare"])?;
        let clone = Scratch::new(init_args)?;
        clone.git(&[
            "remote",
            "add",
            "origin",
            &upstream.path().to_string_lossy(),
        ])?;
        clone.write("a", "one\n")?;
        clone.commit_all("one")?;
        clone.git(&["push", "-q", "-u", "origin", "main"])?;
        clone.git(&["switch", "-q", "-c", "feature"])?;
        clone.write("a", "two\n")?;
        clone.commit_all("two")?;
        clone.git(&["push", "-q", "-u", "origin", "feature"])?;
        clone.write("a", "three\n")?;
        clone.commit_all("three")?;
        clone.git(&["tag", "-a", "-m", "tag", "v3"])?;
        Ok((upstream, clone))
    }

    fn summaries(commits: &[Commit]) -> Vec<(String, CommitStatus, Vec<String>)> {
        commits
            .iter()
            .map(|commit| (commit.subject.clone(), commit.status, commit.tags.clone()))
            .collect()
    }

    fn main_branches() -> Vec<String> {
        vec!["master".into(), "main".into()]
    }

    #[test]
    fn lists_commits_with_their_status_against_upstream_and_main() -> Result<()> {
        for init_args in [&[][..], &["--ref-format=reftable"]] {
            let (_upstream, clone) = cloned_with_a_feature_branch(init_args)?;
            let repo = Repo::open(clone.path())?;
            let commits = repo.commits(&repo.refs()?, 300, &main_branches())?;
            assert_eq!(
                summaries(&commits),
                [
                    ("three".into(), CommitStatus::Unpushed, vec!["v3".into()]),
                    ("two".into(), CommitStatus::Pushed, vec![]),
                    ("one".into(), CommitStatus::Merged, vec![]),
                ],
                "{init_args:?}"
            );
            let log = Command::new(git_program())
                .current_dir(clone.path())
                .args(["log", "--format=%H %P %an %ae %at"])
                .output()?;
            let ours: Vec<String> = commits
                .iter()
                .map(|commit| {
                    let parents = commit.parents.join(" ");
                    format!(
                        "{} {parents} {} {} {}",
                        commit.hash, commit.author_name, commit.author_email, commit.timestamp
                    )
                })
                .collect();
            assert_eq!(ours.join("\n") + "\n", log.stdout.to_str_lossy());
            assert_eq!(
                repo.commits(&repo.refs()?, 2, &main_branches())?.len(),
                2,
                "limited"
            );
        }
        Ok(())
    }

    #[test]
    fn follows_a_file_to_an_old_name_that_starts_with_its_new_one() -> Result<()> {
        let scratch = Scratch::new(&[])?;
        std::fs::write(scratch.path().join("README.md"), "a\nb\nc\n")?;
        scratch.git(&["add", "."])?;
        scratch.git(&["commit", "-q", "-m", "add"])?;
        scratch.git(&["mv", "README.md", "README"])?;
        scratch.git(&["commit", "-q", "-m", "rename"])?;
        let repo = Repo::open(scratch.path())?;
        let filter = LogFilter::Path("README".into());
        let options = LogOptions {
            filter: Some(&filter),
            ..LogOptions::default()
        };
        let commits = repo.log(&repo.refs()?, options, 300, &main_branches())?;
        let paths: Vec<_> = (commits.into_iter())
            .map(|commit| commit.renamed_paths)
            .collect();
        assert_eq!(
            paths,
            [
                vec![BString::from("README.md"), "README".into()],
                vec!["README.md".into()]
            ]
        );
        Ok(())
    }

    /// The history of lazygit's `show_diffs_for_renamed_file`, by two authors.
    #[test]
    fn filters_the_log_by_path_or_author() -> Result<()> {
        let scratch = Scratch::new(&[])?;
        let path = scratch.path();
        let write = |name: &str, text: &str| std::fs::write(path.join(name), text);
        let commit = |subject: &str, author: &str| -> Result<()> {
            scratch.git(&["add", "."])?;
            let author = format!("--author={author}");
            scratch.git(&["commit", "-q", "-m", subject, &author])?;
            Ok(())
        };
        let (ada, bot) = ("Ada <ada@example.com>", "Robot <1+robot[bot]@example.com>");
        write("[old].txt", "a\nb\nc\n")?;
        commit("add old", ada)?;
        write("[old].txt", "x\nb\nc\n")?;
        commit("update old", bot)?;
        write("other.txt", "other\n")?;
        commit("add other", ada)?;
        std::fs::create_dir(path.join("new"))?;
        scratch.git(&["mv", "[old].txt", "new/name.txt"])?;
        commit("rename", bot)?;
        scratch.git(&["checkout", "-q", "-b", "side"])?;
        write("new/name.txt", "y\nb\nc\n")?;
        write("other.txt", "changed\n")?;
        commit("update both", ada)?;
        scratch.git(&["checkout", "-q", "main"])?;

        let repo = Repo::open(path)?;
        let refs = repo.refs()?;
        let subjects = |commits: Vec<Commit>| -> Vec<String> {
            commits.into_iter().map(|commit| commit.subject).collect()
        };
        fn options(filter: &LogFilter, whole_graph: bool) -> LogOptions<'_> {
            LogOptions {
                order: None,
                whole_graph,
                filter: Some(filter),
                from: None,
            }
        }
        let log = |filter: &LogFilter, whole_graph, limit| {
            repo.log(&refs, options(filter, whole_graph), limit, &main_branches())
        };

        let renamed = LogFilter::Path("new/name.txt".into());
        let followed = log(&renamed, false, 300)?;
        let paths: Vec<_> = followed
            .iter()
            .map(|commit| &commit.renamed_paths)
            .collect();
        assert_eq!(
            paths,
            [
                &vec!["[old].txt".into(), "new/name.txt".into()],
                &vec![BString::from("[old].txt")],
                &vec![BString::from("[old].txt")],
            ]
        );
        assert_eq!(subjects(followed), ["rename", "update old", "add old"]);
        assert_eq!(subjects(log(&renamed, false, 1)?), ["rename"]);
        let everywhere = log(&renamed, true, 300)?;
        assert!(everywhere[0].off_head && everywhere[0].renamed_paths.is_empty());
        assert_eq!(subjects(everywhere)[..2], ["update both", "rename"]);
        let directory = LogFilter::Path("new".into());
        assert_eq!(subjects(log(&directory, false, 300)?), ["rename"]);
        assert_eq!(log(&LogFilter::Path("gone".into()), false, 300)?, []);

        let ada = LogFilter::Author("ada".into());
        assert_eq!(subjects(log(&ada, false, 300)?), ["add other", "add old"]);
        let bot = LogFilter::Author(bot.into());
        let by_bot = subjects(log(&bot, false, 300)?);
        assert_eq!(by_bot, ["rename", "update old"], "not as a pattern");
        let side = repo.ref_commits(
            &refs,
            "refs/heads/side",
            Some("refs/heads/main"),
            options(&ada, false),
            300,
            &[],
        )?;
        assert_eq!(subjects(side), ["update both"]);
        Ok(())
    }

    #[test]
    fn lists_commits_in_another_order_and_those_of_every_branch() -> Result<()> {
        let scratch = Scratch::new(&[])?;
        let path = scratch.path();
        let commit = |subject: &str, hour: u32| -> Result<()> {
            let date = format!("2026-01-01T{hour:02}:00:00Z");
            let mut command = test_support::git_command(path);
            command.args(["commit", "-q", "--allow-empty", "-m", subject]);
            let status = command.env("GIT_COMMITTER_DATE", date).status()?;
            anyhow::ensure!(status.success(), "couldn't commit {subject}");
            Ok(())
        };
        commit("base", 1)?;
        scratch.git(&["checkout", "-q", "-b", "side"])?;
        commit("side 1", 2)?;
        commit("side 2", 4)?;
        scratch.git(&["checkout", "-q", "-b", "topic", "main"])?;
        commit("topic 1", 3)?;
        scratch.git(&["merge", "-q", "--no-ff", "-m", "merge", "side"])?;
        scratch.git(&["checkout", "-q", "-b", "other", "main"])?;
        commit("other", 5)?;
        scratch.git(&["checkout", "-q", "topic"])?;

        let repo = Repo::open(path)?;
        let log = |order, whole_graph, limit| -> Result<Vec<String>> {
            let options = LogOptions {
                order,
                whole_graph,
                filter: None,
                from: None,
            };
            let commits = repo.log(&repo.refs()?, options, limit, &main_branches())?;
            let listed = commits.into_iter().map(|commit| {
                let off_head = if commit.off_head { " off HEAD" } else { "" };
                format!("{} {:?}{off_head}", commit.subject, commit.status)
            });
            Ok(listed.collect())
        };
        assert_eq!(
            log(None, false, 300)?,
            [
                "merge Pushed",
                "side 2 Pushed",
                "topic 1 Pushed",
                "side 1 Pushed",
                "base Merged"
            ]
        );
        assert_eq!(
            log(Some("--topo-order"), false, 4)?,
            [
                "merge Pushed",
                "side 2 Pushed",
                "side 1 Pushed",
                "topic 1 Pushed"
            ]
        );
        let whole = log(None, true, 300)?;
        assert_eq!(whole.len(), 6);
        assert!(
            whole.contains(&"other Pushed off HEAD".to_owned()),
            "{whole:?}"
        );
        assert!(whole.contains(&"side 2 Pushed".to_owned()), "{whole:?}");
        assert_eq!(whole.last().map(String::as_str), Some("base Merged"));

        // git also lists what only another worktree has checked out.
        let elsewhere = tempfile::tempdir()?;
        let elsewhere = elsewhere.path().join("elsewhere");
        let added = elsewhere.to_str().context("a path that isn't UTF-8")?;
        scratch.git(&["worktree", "add", "-q", "--detach", added])?;
        crate::test_support::git(
            &elsewhere,
            &["commit", "-q", "--allow-empty", "-m", "detached"],
        )?;
        let whole = log(None, true, 300)?;
        assert!(
            whole.contains(&"detached Pushed off HEAD".to_owned()),
            "{whole:?}"
        );

        // One with no commits yet has none of its own.
        scratch.git(&["checkout", "-q", "--orphan", "unborn"])?;
        assert!(log(None, false, 300)?.is_empty());
        let whole = log(None, true, 300)?;
        assert!(
            whole.iter().all(|commit| commit.ends_with("off HEAD")),
            "{whole:?}"
        );
        Ok(())
    }

    #[test]
    fn finds_the_main_branch_that_another_came_from() -> Result<()> {
        let scratch = Scratch::new(&[])?;
        for script in [
            &["commit", "-q", "--allow-empty", "-m", "one"][..],
            &["checkout", "-q", "-b", "develop"],
            &["commit", "-q", "--allow-empty", "-m", "two"],
            &["branch", "from-develop"],
            &["branch", "from-main", "main"],
            &["checkout", "-q", "main"],
            &["commit", "-q", "--allow-empty", "-m", "three"],
            &["tag", "develop", "main"],
            &["checkout", "-q", "--orphan", "unrelated"],
            &["commit", "-q", "--allow-empty", "-m", "four"],
        ] {
            scratch.git(script)?;
        }
        let repo = Repo::open(scratch.path())?;
        let base_branch = |branch: &str, mains: &[&str]| {
            let mains: Vec<String> = mains.iter().map(ToString::to_string).collect();
            let base = repo.base_branch(&format!("refs/heads/{branch}"), &mains)?;
            scratch.git(&["checkout", "-q", branch, "--"])?;
            assert_eq!(repo.base_branch("HEAD", &mains)?, base, "checked out");
            anyhow::Ok(base)
        };
        let both = ["master", "develop", "main"];
        let develop = || Some("refs/heads/develop".to_owned());
        let main = || Some("refs/heads/main".to_owned());
        assert_eq!(base_branch("from-develop", &both)?, develop());
        assert_eq!(base_branch("from-develop", &["main"])?, main());
        assert_eq!(base_branch("from-main", &["main", "develop"])?, main());
        assert_eq!(base_branch("main", &["main"])?, None, "itself");
        assert_eq!(base_branch("unrelated", &both)?, None);
        scratch.git(&["checkout", "-q", "--orphan", "unborn"])?;
        assert_eq!(repo.base_branch("HEAD", &both.map(str::to_owned))?, None);

        for init_args in [&[][..], &["--ref-format=reftable"]] {
            let (_upstream, clone) = cloned_with_a_feature_branch(init_args)?;
            assert_eq!(
                Repo::open(clone.path())?.base_branch("HEAD", &main_branches())?,
                Some("refs/remotes/origin/main".into())
            );
        }
        Ok(())
    }

    #[test]
    fn says_whether_head_has_a_revision() -> Result<()> {
        for init_args in [&[][..], &["--ref-format=reftable"]] {
            let scratch = Scratch::new(init_args)?;
            assert_eq!(Repo::open(scratch.path())?.is_in_head("main")?, None);
            for script in [
                &["commit", "-q", "--allow-empty", "-m", "one"][..],
                &["tag", "-a", "-m", "one", "tagged"],
                &["update-ref", "refs/rewritten/one", "HEAD"],
                &["branch", "ahead"],
                &["commit", "-q", "--allow-empty", "-m", "two"],
                &["checkout", "-q", "ahead"],
                &["commit", "-q", "--allow-empty", "-m", "three"],
                &["checkout", "-q", "--orphan", "unrelated"],
                &["commit", "-q", "--allow-empty", "-m", "four"],
                &["checkout", "-q", "main"],
            ] {
                scratch.git(script)?;
            }
            let hash = git(scratch.path(), &["rev-parse", "HEAD~1"])?;
            let repo = Repo::open(scratch.path())?;
            for (revision, expected) in [
                (hash.trim(), Some(true)),
                (&hash[..8], Some(true)),
                ("HEAD", Some(true)),
                ("tagged", Some(true)),
                ("refs/rewritten/one", Some(true)),
                ("ahead", Some(false)),
                ("unrelated", Some(false)),
                ("refs/rewritten/missing", None),
                ("HEAD^{tree}", None),
                (&"1".repeat(40), None),
            ] {
                assert_eq!(repo.is_in_head(revision)?, expected, "{revision}");
            }
        }
        let origin = Scratch::new(&[])?;
        for subject in ["one", "two", "three"] {
            origin.git(&["commit", "-q", "--allow-empty", "-m", subject])?;
        }
        let shallow = tempfile::tempdir()?;
        let url = format!("file://{}", origin.path().display());
        git(shallow.path(), &["clone", "-q", "--depth=2", &url, "."])?;
        let repo = Repo::open(shallow.path())?;
        assert_eq!(repo.is_in_head("HEAD~1")?, Some(true));
        let cut_off = git(origin.path(), &["rev-parse", "HEAD~2"])?;
        assert_eq!(repo.is_in_head(cut_off.trim())?, None);
        Ok(())
    }

    #[test]
    fn counts_every_commit_as_pushed_without_an_upstream_or_main_branch() -> Result<()> {
        let scratch = Scratch::new(&[])?;
        scratch.write("a", "a\n")?;
        scratch.commit_all("one")?;
        let repo = Repo::open(scratch.path())?;
        assert_eq!(
            summaries(&repo.commits(&repo.refs()?, 300, &["trunk".into()])?),
            [("one".into(), CommitStatus::Pushed, vec![])]
        );
        assert_eq!(
            summaries(&repo.commits(&repo.refs()?, 300, &main_branches())?),
            [("one".into(), CommitStatus::Merged, vec![])],
            "on the local main branch"
        );
        Ok(())
    }

    #[test]
    fn lists_the_files_a_commit_changes_as_git_does() -> Result<()> {
        let scratch = Scratch::new(&[])?;
        let contents = "a long enough line\n".repeat(10);
        scratch.write("old", &contents)?;
        scratch.write("dir/modified", "one\n")?;
        scratch.write("deleted", "one\n")?;
        scratch.write("executable", "one\n")?;
        scratch.commit_all("first")?;
        scratch.git(&["mv", "old", "new"])?;
        scratch.write("dir/modified", "two\n")?;
        scratch.write("dir/sub/added", "one\n")?;
        std::fs::remove_file(scratch.path().join("deleted"))?;
        std::fs::set_permissions(
            scratch.path().join("executable"),
            std::os::unix::fs::PermissionsExt::from_mode(0o755),
        )?;
        scratch.commit_all("second")?;
        let repo = Repo::open(scratch.path())?;
        let commits = repo.commits(&repo.refs()?, 2, &[])?;
        let listed = |hash: &str| -> Result<Vec<String>> {
            Ok(repo
                .commit_files(hash, RENAME_THRESHOLD)?
                .files
                .iter()
                .map(|file| match &file.previous_path {
                    Some(previous) => {
                        format!("{} {previous} {}", file.short_status[0] as char, file.path)
                    }
                    None => format!("{} {}", file.short_status[0] as char, file.path),
                })
                .collect())
        };
        let git = |args: &[&str]| -> Result<Vec<String>> {
            let output = Command::new(git_program())
                .current_dir(scratch.path())
                .args(args)
                .output()?;
            Ok(output
                .stdout
                .to_str_lossy()
                .lines()
                .map(|line| {
                    let mut fields = line.split('\t');
                    let status = fields
                        .next()
                        .unwrap_or_default()
                        .chars()
                        .next()
                        .unwrap_or(' ');
                    let paths: Vec<&str> = fields.collect();
                    format!("{status} {}", paths.join(" "))
                })
                .collect())
        };
        let [second, first] = &commits[..] else {
            bail!("two commits");
        };
        assert_eq!(
            listed(&second.hash)?,
            git(&[
                "diff",
                "--name-status",
                "--find-renames=50%",
                "HEAD^",
                "HEAD"
            ])?
        );
        assert_eq!(
            listed(&first.hash)?,
            git(&["show", "--format=", "--name-status", "HEAD^"])?,
            "a root commit's files are all added"
        );
        Ok(())
    }

    #[test]
    fn compares_a_branch_with_the_main_branch_it_came_from() -> Result<()> {
        let scratch = Scratch::new(&[])?;
        scratch.write("shared", "one\n")?;
        scratch.commit_all("first")?;
        let first = git(scratch.path(), &["rev-parse", "HEAD"])?
            .trim()
            .to_owned();
        scratch.git(&["checkout", "-q", "-b", "topic"])?;
        scratch.write("shared", "one\ntwo\n")?;
        scratch.write("added", "one\n")?;
        scratch.commit_all("topic one")?;
        scratch.write("added", "one\ntwo\nthree\n")?;
        scratch.commit_all("topic two")?;
        let tip = git(scratch.path(), &["rev-parse", "HEAD"])?
            .trim()
            .to_owned();
        scratch.git(&["checkout", "-q", "main"])?;
        scratch.write("on-main", "one\n")?;
        scratch.commit_all("main moves on")?;
        let repo = Repo::open(scratch.path())?;

        let comparison = repo
            .compare_with_main("refs/heads/topic", &main_branches())?
            .context("topic came from main")?;
        assert_eq!(
            comparison,
            MainComparison {
                main: "refs/heads/main".into(),
                merge_base: first.clone(),
                tip: tip.clone(),
                ahead: 2,
                behind: 1,
            }
        );

        let changes = repo.changes_between(Some(&first), &tip, RENAME_THRESHOLD)?;
        assert_eq!(changes.parent.as_deref(), Some(first.as_str()));
        let listed: Vec<String> = changes
            .files
            .iter()
            .map(|file| format!("{}\t{}\n", file.short_status[0] as char, file.path))
            .collect();
        assert_eq!(
            listed.concat(),
            git(scratch.path(), &["diff", "--name-status", "main...topic"])?,
            "only what the branch changes, not what main did since"
        );
        let counts: Vec<String> = repo
            .line_counts_between(&first, &tip, &[], RENAME_THRESHOLD, false)?
            .into_iter()
            .map(|(path, counts)| match counts {
                Some(LineCounts { added, deleted }) => format!("{path} +{added} -{deleted}"),
                None => format!("{path} binary"),
            })
            .collect();
        assert_eq!(counts, ["added +3 -0", "shared +1 -0"]);

        scratch.git(&["checkout", "-q", "topic"])?;
        scratch.write("spaced", "one\ntwo\n")?;
        scratch.commit_all("spaced")?;
        let before = Repo::open(scratch.path())?.head_hash()?;
        scratch.write("spaced", "  one\nthree\n")?;
        scratch.commit_all("indented")?;
        let after = Repo::open(scratch.path())?.head_hash()?;
        let counts = |ignore_whitespace| {
            repo.line_counts_between(&before, &after, &[], RENAME_THRESHOLD, ignore_whitespace)
                .map(|counts| counts.into_values().flatten().collect::<Vec<_>>())
        };
        let lines = |added, deleted| LineCounts { added, deleted };
        assert_eq!(counts(false)?, [lines(2, 2)]);
        assert_eq!(counts(true)?, [lines(1, 1)]);
        Ok(())
    }

    #[test]
    fn counts_the_lines_a_commit_changes_in_each_file() -> Result<()> {
        let scratch = Scratch::new(&[])?;
        let head = || Repo::open(scratch.path())?.head_hash();
        scratch.write("old", &"a long enough line\n".repeat(10))?;
        scratch.write("modified", "one\ntwo\n")?;
        scratch.write("binary", "\0one")?;
        scratch.commit_all("first")?;
        let first = head()?;
        scratch.git(&["checkout", "-q", "-b", "topic"])?;
        scratch.write("topic", "one\n")?;
        scratch.commit_all("topic")?;
        scratch.git(&["checkout", "-q", "-"])?;
        scratch.git(&["mv", "old", "new"])?;
        scratch.write("modified", "one\nthree\nfour\n")?;
        scratch.write("binary", "\0two")?;
        scratch.commit_all("second")?;
        let second = head()?;
        scratch.git(&["merge", "-q", "--no-ff", "-m", "merge", "topic"])?;
        let merge = head()?;
        let repo = Repo::open(scratch.path())?;
        let counts = |hash: &str| -> Result<Vec<String>> {
            Ok(repo
                .commit_line_counts(hash, RENAME_THRESHOLD)?
                .into_iter()
                .map(|(path, counts)| match counts {
                    Some(LineCounts { added, deleted }) => format!("{path} +{added} -{deleted}"),
                    None => format!("{path} binary"),
                })
                .collect())
        };
        assert_eq!(
            counts(&second)?,
            ["binary binary", "modified +2 -1", "new +0 -0"],
            "a rename counts under its new path"
        );
        assert_eq!(
            counts(&first)?,
            ["binary binary", "modified +2 -0", "old +10 -0"],
            "a root commit's lines are all added"
        );
        assert_eq!(
            counts(&merge)?,
            ["topic +1 -0"],
            "a merge counts against its first parent"
        );
        Ok(())
    }

    #[test]
    fn lists_branches_with_their_upstreams() -> Result<()> {
        for init_args in [&[][..], &["--ref-format=reftable"]] {
            let (upstream, clone) = cloned_with_a_feature_branch(init_args)?;
            // main falls behind origin/main, and `gone` tracks a branch deleted from it.
            let other = Scratch::new(&[])?;
            other.git(&["fetch", "-q", &upstream.path().to_string_lossy(), "main:up"])?;
            other.git(&["switch", "-q", "up"])?;
            other.write("b", "b\n")?;
            other.commit_all("upstream main")?;
            other.git(&["push", "-q", &upstream.path().to_string_lossy(), "up:main"])?;
            clone.git(&["fetch", "-q", "origin"])?;
            clone.git(&["branch", "gone", "main"])?;
            clone.git(&["push", "-q", "-u", "origin", "gone"])?;
            clone.git(&["push", "-q", "origin", "--delete", "gone"])?;
            clone.git(&["branch", "plain", "main"])?;
            clone.git(&["branch", "-q", "--track", "stacked", "feature"])?;
            // As `gh pr checkout` has a branch track a fork's.
            clone.git(&["branch", "by-url", "main"])?;
            clone.git(&["config", "branch.by-url.remote", "https://example.com/fork"])?;
            clone.git(&["config", "branch.by-url.merge", "refs/heads/theirs"])?;
            let repo = Repo::open(clone.path())?;
            let branches = repo.branches(&repo.refs()?)?;
            let summary: Vec<(String, bool, Option<Upstream>)> = branches
                .iter()
                .map(|branch| (branch.name.clone(), branch.head, branch.upstream.clone()))
                .collect();
            let main_there = git(clone.path(), &["rev-parse", "origin/main"])?;
            let tracking = |reference: &str, ahead, behind| {
                let (remote, branch) = match reference.strip_prefix("refs/heads/") {
                    Some(branch) => (".", branch),
                    None => (
                        "origin",
                        reference.trim_start_matches("refs/remotes/origin/"),
                    ),
                };
                Some(Upstream {
                    reference: reference.into(),
                    remote: remote.into(),
                    branch: branch.into(),
                    status: UpstreamStatus::Tracking { ahead, behind },
                    push_replaces: (behind > 0).then(|| RemoteTip {
                        of: NewUpstream {
                            remote: remote.into(),
                            branch: format!("refs/heads/{branch}"),
                        },
                        hash: main_there.trim().into(),
                    }),
                })
            };
            assert_eq!(
                summary[0],
                (
                    "feature".into(),
                    true,
                    tracking("refs/remotes/origin/feature", 1, 0)
                )
            );
            let rest: Vec<_> = summary[1..]
                .iter()
                .map(|(name, _, up)| (name.as_str(), up.clone()))
                .collect();
            for expected in [
                ("main", tracking("refs/remotes/origin/main", 0, 1)),
                (
                    "gone",
                    Some(Upstream {
                        reference: "refs/remotes/origin/gone".into(),
                        remote: "origin".into(),
                        branch: "gone".into(),
                        status: UpstreamStatus::Gone,
                        push_replaces: None,
                    }),
                ),
                ("plain", None),
                (
                    "by-url",
                    Some(Upstream {
                        reference: "refs/heads/theirs".into(),
                        remote: "https://example.com/fork".into(),
                        branch: "theirs".into(),
                        status: UpstreamStatus::NotStored,
                        push_replaces: None,
                    }),
                ),
                ("stacked", tracking("refs/heads/feature", 0, 0)),
            ] {
                assert!(
                    rest.contains(&expected),
                    "{init_args:?}: {expected:?} in {rest:?}"
                );
            }
            let remotes = repo.remotes(&repo.refs()?)?;
            let names: Vec<(&str, Vec<&str>)> = remotes
                .iter()
                .map(|remote| {
                    let mut branches: Vec<&str> = remote
                        .branches
                        .iter()
                        .map(|branch| branch.name.as_str())
                        .collect();
                    branches.sort();
                    (remote.name.as_str(), branches)
                })
                .collect();
            assert_eq!(names, [("origin", vec!["feature", "main"])]);
        }
        Ok(())
    }

    #[test]
    fn counts_commits_ahead_and_behind_with_and_without_a_commit_graph() -> Result<()> {
        let scratch = Scratch::new(&[])?;
        let commit = |subject: &str| scratch.git(&["commit", "-q", "--allow-empty", "-m", subject]);
        commit("shared")?;
        scratch.git(&["branch", "same"])?;
        scratch.git(&["checkout", "-q", "-b", "diverged"])?;
        commit("ours")?;
        scratch.git(&["checkout", "-q", "main"])?;
        commit("theirs")?;
        scratch.git(&["checkout", "-q", "--orphan", "unrelated"])?;
        commit("four")?;
        scratch.git(&["checkout", "-q", "main"])?;
        for branch in ["same", "diverged", "unrelated"] {
            scratch.git(&["branch", "-q", "--set-upstream-to=main", branch])?;
        }
        let counts = || -> Result<BTreeMap<String, (usize, usize)>> {
            let repo = Repo::open(scratch.path())?;
            let branches = repo.branches(&repo.refs()?)?;
            Ok(branches
                .into_iter()
                .filter_map(|branch| match branch.upstream?.status {
                    UpstreamStatus::Tracking { ahead, behind } => {
                        Some((branch.name, (ahead, behind)))
                    }
                    _ => None,
                })
                .collect())
        };
        let expected = |same, diverged, unrelated| {
            BTreeMap::from([
                ("same".to_owned(), same),
                ("diverged".to_owned(), diverged),
                ("unrelated".to_owned(), unrelated),
            ])
        };
        assert_eq!(counts()?, expected((0, 1), (1, 1), (1, 2)));
        scratch.git(&["commit-graph", "write", "--reachable"])?;
        assert_eq!(counts()?, expected((0, 1), (1, 1), (1, 2)));
        commit("after the commit-graph")?;
        assert_eq!(counts()?, expected((0, 2), (1, 2), (1, 3)));
        Ok(())
    }

    #[test]
    fn counts_no_branch_as_merged_into_itself() -> Result<()> {
        let (_upstream, clone) = cloned_with_a_feature_branch(&[])?;
        clone.git(&["config", "branch.feature.remote", "."])?;
        clone.git(&["switch", "-q", "main"])?;
        assert!(!Repo::open(clone.path())?.is_merged("feature")?);
        Ok(())
    }

    #[test]
    fn creates_checks_out_renames_and_deletes_branches() -> Result<()> {
        let (_upstream, clone) = cloned_with_a_feature_branch(&[])?;
        let repo = Repo::open(clone.path())?;
        repo.create_branch("topic", Some("main"), &[])?;
        assert_eq!(repo.head()?, Head::Branch("topic".into()));
        assert!(repo.is_merged("main")?, "main is on topic");
        assert!(!repo.is_merged("feature")?, "feature's commits aren't");
        repo.checkout("feature", &[])?;
        repo.rename_branch("topic", "renamed")?;
        repo.delete_branches(&["renamed".into()])?;
        let names: Vec<String> = repo
            .branches(&repo.refs()?)?
            .into_iter()
            .map(|branch| branch.name)
            .collect();
        assert!(!names.contains(&"renamed".to_owned()) && !names.contains(&"topic".to_owned()));
        clone.git(&["branch", "-D", "main"])?;
        repo.checkout_remote_branch("origin/main", &[])?;
        let main = repo
            .branches(&repo.refs()?)?
            .into_iter()
            .find(|branch| branch.name == "main");
        assert_eq!(
            main.and_then(|main| main.upstream)
                .map(|upstream| upstream.reference),
            Some("refs/remotes/origin/main".into())
        );
        Ok(())
    }

    #[test]
    fn sets_an_upstream_and_not_a_tag_of_its_name() -> Result<()> {
        let (_upstream, clone) = cloned_with_a_feature_branch(&[])?;
        clone.git(&["tag", "origin/main", "feature"])?;
        let mut repo = Repo::open(clone.path())?;
        let upstream = |branch: &str| NewUpstream {
            remote: "origin".into(),
            branch: branch.into(),
        };
        let mut upstreams = |change: &dyn Fn(&Repo) -> Result<()>| -> Result<_> {
            change(&repo)?;
            repo.reopen()?;
            let branches = repo.branches(&repo.refs()?)?;
            let name = |branch: Branch| branch.upstream.map(|upstream| upstream.name().to_owned());
            anyhow::Ok(branches.into_iter().map(name).collect::<Vec<_>>())
        };
        let [main, feature] = ["origin/main", "origin/feature"].map(|name| Some(name.to_owned()));
        assert_eq!(
            upstreams(&|repo| repo.set_upstream(None, &upstream("main")))?,
            [main.clone(), main.clone()]
        );
        assert_eq!(
            upstreams(&|repo| repo.set_upstream(Some("main"), &upstream("feature")))?,
            [main.clone(), feature]
        );
        assert_eq!(
            upstreams(&|repo| repo.unset_upstream("main"))?,
            [main, None]
        );
        let missing = upstreams(&|repo| repo.set_upstream(Some("main"), &upstream("missing")));
        assert!(missing.is_err_and(|error| error.to_string().contains("does not exist")));
        clone.git(&["branch", "-D", "main"])?;
        repo.checkout_remote_branch("origin/main", &[])?;
        assert_eq!(repo.head()?, Head::Branch("main".into()));
        Ok(())
    }

    #[test]
    fn finds_a_branch_and_not_a_tag_of_its_name() -> Result<()> {
        let (_upstream, clone) = cloned_with_a_feature_branch(&[])?;
        clone.git(&["tag", "main", "feature"])?;
        let repo = Repo::open(clone.path())?;
        let branches = repo.branches(&repo.refs()?)?;
        let main = branches.iter().find(|branch| branch.name == "main");
        let revision = main.and_then(Branch::revision).context("no revision")?;
        repo.create_branch("topic", Some(&revision), &[])?;
        assert_eq!(repo.commits(&repo.refs()?, 1, &[])?[0].subject, "one");
        Ok(())
    }

    #[test]
    fn lists_a_detached_head_first() -> Result<()> {
        let scratch = Scratch::new(&[])?;
        scratch.write("a", "a\n")?;
        scratch.commit_all("one")?;
        scratch.git(&["switch", "-q", "--detach"])?;
        let repo = Repo::open(scratch.path())?;
        let branches = repo.branches(&repo.refs()?)?;
        assert!(branches[0].detached && branches[0].head, "{branches:?}");
        assert!(
            branches[0].name.starts_with("(HEAD detached at "),
            "{branches:?}"
        );
        assert_eq!(
            (branches[1].name.as_str(), branches[1].head),
            ("main", false)
        );
        Ok(())
    }

    #[test]
    fn lists_no_commits_before_the_first() -> Result<()> {
        let scratch = Scratch::new(&[])?;
        assert_eq!(
            Repo::open(scratch.path()).and_then(|repo| repo.commits(
                &repo.refs()?,
                300,
                &main_branches()
            ))?,
            []
        );
        Ok(())
    }

    #[test]
    fn answers_a_question_for_credentials() -> Result<()> {
        let scratch = Scratch::new(&[])?;
        let asks = |answer: &'static str| {
            let command = GitCommand::writing(
                scratch.path(),
                [
                    "-c",
                    "alias.ask=!printf \"Password for 'https://example.com': \"; read secret; \
                     test \"$secret\" = hunter2 || { echo wrong; exit 1; }",
                    "ask",
                ],
            );
            let mut asked = Vec::new();
            let result = command.run_with_credentials(|credential| {
                asked.push(credential);
                Some(answer.to_owned())
            });
            (asked, result.err().map(|error| error.to_string()))
        };
        assert_eq!(asks("hunter2"), (vec![Credential::Password], None));
        let (_, error) = asks("guess");
        assert!(
            error
                .as_deref()
                .is_some_and(|error| error.ends_with("wrong")),
            "{error:?}"
        );
        assert!(
            error
                .as_deref()
                .is_some_and(|error| !error.contains("guess")),
            "the terminal's echo of the password is left out: {error:?}"
        );
        let refused = GitCommand::writing(
            scratch.path(),
            ["-c", "alias.ask=!printf 'Password: '; read secret", "ask"],
        )
        .run_with_credentials(|_| None);
        assert!(refused.is_err(), "stopped without an answer");
        Ok(())
    }

    #[test]
    fn fetches_the_commits_of_a_pull_request_to_find_where_it_starts() -> Result<()> {
        let (upstream, author) = cloned_with_a_feature_branch(&[])?;
        // main has moved on, and a pull request has commits no branch here leads to.
        author.git(&["push", "-q", "origin", "feature:refs/pull/1/head"])?;
        author.git(&["switch", "-q", "main"])?;
        let start = git(author.path(), &["rev-parse", "main"])?;
        author.write("b", "b\n")?;
        author.commit_all("main moves on")?;
        author.git(&["push", "-q", "origin", "main"])?;
        author.git(&["switch", "-q", "--orphan", "unrelated"])?;
        author.git(&["commit", "-q", "--allow-empty", "-m", "unrelated"])?;
        author.git(&["push", "-q", "origin", "unrelated"])?;
        upstream.git(&["config", "uploadpack.allowReachableSHA1InWant", "true"])?;

        let reviewer = Scratch::new(&[])?;
        let url = upstream.path().display().to_string();
        reviewer.git(&["remote", "add", "origin", &url])?;
        let hash = |name: &str| -> Result<String> {
            Ok(git(author.path(), &["rev-parse", name])?.trim().to_owned())
        };
        let (base, head, unrelated) = (hash("main")?, hash("feature")?, hash("unrelated")?);
        let commands = Repo::open(reviewer.path())?.commands();
        let merge_base = |remote: &str, head: &str| {
            commands
                .fetch_merge_base(remote, &base, head, None, |_| None)
                .map_err(|error| format!("{error:#}"))
        };
        assert_eq!(merge_base("origin", &head).as_deref(), Ok(start.trim()));
        assert_eq!(git(reviewer.path(), &["for-each-ref"])?, "");
        assert_eq!(
            merge_base("missing", &head).as_deref(),
            Ok(start.trim()),
            "it doesn't fetch what is already here"
        );
        let refused = merge_base("origin", &unrelated);
        assert!(
            refused
                .as_ref()
                .is_err_and(|error| error.starts_with("found no commit that")),
            "{refused:?}"
        );
        Ok(())
    }

    #[test]
    fn fetches_the_commits_of_a_pull_request_to_find_its_conflicts() -> Result<()> {
        let author = Scratch::new(&[])?;
        for file in ["both", "caf\u{e9} b", "theirs"] {
            author.write(file, "before\n")?;
        }
        author.commit_all("before")?;
        author.git(&["config", "uploadpack.allowAnySHA1InWant", "true"])?;
        author.git(&["switch", "-q", "-c", "feature"])?;
        for file in ["both", "caf\u{e9} b", "theirs"] {
            author.write(file, "feature\n")?;
        }
        author.commit_all("feature")?;
        author.git(&["switch", "-q", "-"])?;
        let hash = |name: &str| -> Result<String> {
            Ok(git(author.path(), &["rev-parse", name])?.trim().to_owned())
        };
        let (before, head) = (hash("HEAD")?, hash("feature")?);
        for file in ["both", "caf\u{e9} b"] {
            author.write(file, "main\n")?;
        }
        author.commit_all("main moves on")?;
        let tip = hash("HEAD")?;

        let reviewer = Scratch::new(&[])?;
        let url = author.path().display().to_string();
        reviewer.git(&["remote", "add", "origin", &url])?;
        let commands = Repo::open(reviewer.path())?.commands();
        let conflicts = |remote: &str, base: &str| {
            commands
                .fetch_conflicts(remote, base, &head, |_| None)
                .map_err(|error| format!("{error:#}"))
        };
        assert!(
            conflicts("missing", &tip).is_err(),
            "the commits aren't here"
        );
        let expected: std::collections::BTreeSet<_> =
            ["both", "caf\u{e9} b"].map(BString::from).into();
        assert_eq!(conflicts("origin", &tip), Ok(expected.clone()));
        assert_eq!(git(reviewer.path(), &["for-each-ref"])?, "");
        assert_eq!(
            conflicts("missing", &before),
            Ok([].into()),
            "it doesn't fetch what is already here"
        );

        let another = Scratch::new(&[])?;
        another.git(&["remote", "add", "origin", &url])?;
        let commands = Repo::open(another.path())?.commands();
        commands.fetch_merge_base("origin", &before, &head, Some(&tip), |_| None)?;
        assert_eq!(
            commands.fetch_conflicts("missing", &tip, &head, |_| None)?,
            expected,
            "the tip came with the commits"
        );
        Ok(())
    }

    #[test]
    fn branches_and_pulls_before_the_first_commit() -> Result<()> {
        let (upstream, _clone) = cloned_with_a_feature_branch(&[])?;
        let scratch = Scratch::new(&[])?;
        let url = upstream.path().display().to_string();
        scratch.git(&["remote", "add", "origin", &url])?;
        let repo = Repo::open(scratch.path())?;
        repo.create_branch("next", None, &[])?;
        assert_eq!(repo.head()?, Head::Branch("next".into()));
        repo.pull_command(
            Some(&NewUpstream {
                remote: "origin".into(),
                branch: "main".into(),
            }),
            None,
        )
        .run_with_credentials(|_| None)?;
        let repo = Repo::open(scratch.path())?;
        assert!(repo.has_commits()?);
        let pulled = repo.branches(&repo.refs()?)?;
        assert_eq!(
            pulled[0].upstream.as_ref().map(Upstream::name),
            Some("origin/main")
        );
        Ok(())
    }

    #[test]
    fn pushes_fetches_and_pulls() -> Result<()> {
        let (upstream, clone) = cloned_with_a_feature_branch(&[])?;
        let repo = Repo::open(clone.path())?;
        let no_credentials = |_| None;
        repo.push("feature", None, &PushTarget::Upstream)?
            .run(&Stopper::default(), no_credentials)?;
        clone.git(&["switch", "-q", "-c", "topic"])?;
        repo.push(
            "topic",
            None,
            &PushTarget::New(NewUpstream {
                remote: "origin".into(),
                branch: "remote-topic".into(),
            }),
        )?
        .run(&Stopper::default(), no_credentials)?;
        let upstream_of_topic = |repo: &Repo| -> Result<Option<Upstream>> {
            Ok(repo
                .branches(&repo.refs()?)?
                .into_iter()
                .find(|branch| branch.name == "topic")
                .and_then(|topic| topic.upstream))
        };
        let mut repo = repo;
        assert_eq!(
            upstream_of_topic(&repo)?,
            None,
            "gix still has the config it opened with"
        );
        repo.reopen()?;
        let topic = repo
            .branches(&repo.refs()?)?
            .into_iter()
            .find(|branch| branch.name == "topic");
        assert_eq!(
            topic
                .and_then(|topic| topic.upstream)
                .map(|upstream| upstream.reference),
            Some("refs/remotes/origin/remote-topic".into())
        );
        let other = Scratch::new(&[])?;
        other.git(&[
            "fetch",
            "-q",
            &upstream.path().to_string_lossy(),
            "feature:up",
        ])?;
        other.git(&["switch", "-q", "up"])?;
        other.write("c", "c\n")?;
        other.commit_all("from elsewhere")?;
        other.git(&[
            "push",
            "-q",
            &upstream.path().to_string_lossy(),
            "up:feature",
        ])?;
        clone.git(&["switch", "-q", "feature"])?;
        repo.fetch_command(true)
            .run_with_credentials(no_credentials)?;
        let behind = repo
            .branches(&repo.refs()?)?
            .into_iter()
            .find(|branch| branch.name == "feature");
        assert_eq!(
            behind
                .and_then(|branch| branch.upstream)
                .map(|upstream| upstream.status),
            Some(UpstreamStatus::Tracking {
                ahead: 0,
                behind: 1
            })
        );
        repo.pull_command(None, None)
            .run_with_credentials(no_credentials)?;
        assert_eq!(
            repo.commits(&repo.refs()?, 1, &[])?[0].subject,
            "from elsewhere"
        );
        Ok(())
    }

    /// `cloned_with_a_feature_branch`, on a branch `topic` that tracks `reference` of the repository
    /// cloned from by its URL, as `gh pr checkout` leaves it.
    fn tracking_by_url(reference: &str) -> Result<(Scratch, Scratch)> {
        let (upstream, clone) = cloned_with_a_feature_branch(&[])?;
        let url = upstream.path().display().to_string();
        clone.git(&["push", "-q", "origin", "feature:theirs"])?;
        clone.git(&["switch", "-q", "--no-track", "-c", "topic"])?;
        for (key, value) in [
            ("remote", url.as_str()),
            ("pushRemote", &url),
            ("merge", reference),
        ] {
            clone.git(&["config", &format!("branch.topic.{key}"), value])?;
        }
        clone.git(&["commit", "-q", "--allow-empty", "-m", "fixed"])?;
        Ok((upstream, clone))
    }

    #[test]
    fn pushes_to_an_upstream_of_another_name_that_isnt_stored_here() -> Result<()> {
        let (upstream, clone) = tracking_by_url("refs/heads/theirs")?;
        let repo = Repo::open(clone.path())?;
        let push = |lease: Option<RemoteTip>| {
            repo.push("topic", lease.as_ref(), &PushTarget::Upstream)?
                .run(&Stopper::default(), |_| None)
        };
        let theirs = || git(upstream.path(), &["log", "-1", "--format=%s", "theirs"]);
        assert_eq!(push(None)?, None);
        assert_eq!(theirs()?.trim(), "fixed");

        let tip = || -> Result<RemoteTip> {
            let hash = git(upstream.path(), &["rev-parse", "theirs"])?;
            Ok(RemoteTip {
                of: NewUpstream {
                    remote: upstream.path().display().to_string(),
                    branch: "refs/heads/theirs".into(),
                },
                hash: hash.trim().into(),
            })
        };
        clone.git(&["commit", "-q", "--amend", "--allow-empty", "-m", "again"])?;
        let replaced = push(None)?.context("not rejected")?;
        assert_eq!(replaced, tip()?);

        // Someone else pushes before the answer.
        clone.git(&["push", "-q", "--force", "origin", "main:theirs"])?;
        let replaced = push(Some(replaced))?.context("not rejected")?;
        assert_eq!(replaced, tip()?);
        assert_eq!(push(Some(replaced))?, None);
        assert_eq!(theirs()?.trim(), "again");
        Ok(())
    }

    #[test]
    fn finds_what_is_in_the_way_of_a_branch_with_no_upstream_yet() -> Result<()> {
        let (_upstream, clone) = cloned_with_a_feature_branch(&[])?;
        clone.git(&["push", "-q", "origin", "feature:topic"])?;
        clone.git(&["switch", "-q", "--orphan", "topic"])?;
        clone.git(&["commit", "-q", "--allow-empty", "-m", "unrelated"])?;
        let new = PushTarget::New(NewUpstream {
            remote: "origin".into(),
            branch: "topic".into(),
        });
        clone.git(&["config", "push.default", "current"])?;
        for target in [new, PushTarget::Current] {
            let repo = Repo::open(clone.path())?;
            let replaced = repo
                .push("topic", None, &target)?
                .run(&Stopper::default(), |_| None)?;
            let replaced = replaced.context("not rejected")?;
            assert_eq!(replaced.of.remote, "origin");
            assert_eq!(replaced.of.branch, "refs/heads/topic");
            assert_eq!(
                repo.push("topic", Some(&replaced), &target)?
                    .run(&Stopper::default(), |_| None)?,
                None
            );
            clone.git(&["push", "-q", "--force", "origin", "feature:topic"])?;
            clone.git(&["config", "--remove-section", "branch.topic"])?;
        }
        Ok(())
    }

    /// Rewrites `feature` in `clone`, and gives the commit that its push then has to replace.
    fn rewritten_feature(clone: &Scratch) -> Result<(Repo, RemoteTip)> {
        clone.git(&["switch", "-q", "feature"])?;
        clone.git(&[
            "commit",
            "-q",
            "--allow-empty",
            "--amend",
            "-m",
            "rewritten",
        ])?;
        let repo = Repo::open(clone.path())?;
        let feature = repo
            .branches(&repo.refs()?)?
            .into_iter()
            .find(|branch| branch.name == "feature");
        let replaces = feature
            .and_then(|feature| feature.upstream)
            .and_then(|upstream| upstream.push_replaces);
        Ok((repo, replaces.context("nothing to force it over")?))
    }

    #[test]
    fn forces_a_push_only_over_what_was_there_when_asked() -> Result<()> {
        let (upstream, clone) = cloned_with_a_feature_branch(&[])?;
        clone.git(&["push", "-q", "-u", "origin", "feature"])?;
        let (repo, shown) = rewritten_feature(&clone)?;
        let push = |lease| {
            repo.push("feature", Some(lease), &PushTarget::Upstream)?
                .run(&Stopper::default(), |_| None)
        };
        let theirs = || git(upstream.path(), &["rev-parse", "feature"]);
        let ours = git(clone.path(), &["rev-parse", "feature"])?;
        assert_eq!(shown.hash, theirs()?.trim());

        // Someone else pushes, and it is fetched before the answer.
        let tree = git(upstream.path(), &["rev-parse", "feature^{tree}"])?;
        let commit = ["commit-tree", "-p", &shown.hash, "-m", "new", tree.trim()];
        let new = git(upstream.path(), &commit)?;
        git(
            upstream.path(),
            &["update-ref", "refs/heads/feature", new.trim()],
        )?;
        clone.git(&["fetch", "-q"])?;

        let replaced = push(&shown)?.context("not rejected")?;
        assert_eq!(theirs()?, new, "not replaced unseen");
        assert_eq!(replaced.hash, new.trim());
        assert_eq!(push(&replaced)?, None);
        assert_eq!(theirs()?, ours);
        Ok(())
    }

    #[test]
    fn forces_a_push_over_the_branch_it_goes_to_rather_than_its_upstream() -> Result<()> {
        let (_upstream, clone) = cloned_with_a_feature_branch(&[])?;
        let fork = Scratch::new(&["--bare"])?;
        let url = fork.path().display().to_string();
        clone.git(&["push", "-q", "-u", "origin", "feature:theirs"])?;
        clone.git(&["remote", "add", "fork", &url])?;
        clone.git(&["config", "branch.feature.pushRemote", "fork"])?;
        clone.git(&["push", "-q", "fork", "feature"])?;
        let pushed = git(clone.path(), &["rev-parse", "feature"])?;
        let (repo, shown) = rewritten_feature(&clone)?;
        let of = NewUpstream {
            remote: "fork".into(),
            branch: "refs/heads/feature".into(),
        };
        let hash = pushed.trim().to_owned();
        assert_eq!(shown, RemoteTip { of, hash });

        let push = repo.push("feature", Some(&shown), &PushTarget::Upstream)?;
        assert_eq!(push.run(&Stopper::default(), |_| None)?, None);
        assert_eq!(
            git(fork.path(), &["rev-parse", "feature"])?,
            git(clone.path(), &["rev-parse", "feature"])?
        );
        Ok(())
    }

    #[test]
    fn pushes_a_branch_that_isnt_checked_out() -> Result<()> {
        let (upstream, local) = pushed_feature(|_| Ok(()))?;
        local.git(&["commit", "-q", "--allow-empty", "-m", "four"])?;
        local.git(&["branch", "-q", "--no-track", "topic"])?;
        local.git(&["switch", "-q", "main"])?;
        local.git(&["commit", "-q", "--allow-empty", "-m", "unpushed"])?;
        let subject = |branch: &str| git(upstream.path(), &["log", "-1", "--format=%s", branch]);

        let repo = Repo::open(local.path())?;
        assert_eq!(
            repo.push("feature", None, &PushTarget::Upstream)?
                .run(&Stopper::default(), |_| None)?,
            None
        );
        assert_eq!(subject("feature")?.trim(), "four");
        assert_eq!(subject("main")?.trim(), "one", "not the checked-out branch");

        local.git(&["config", "push.default", "current"])?;
        let repo = Repo::open(local.path())?;
        assert_eq!(
            repo.push("topic", None, &PushTarget::Current)?
                .run(&Stopper::default(), |_| None)?,
            None
        );
        assert_eq!(subject("topic")?.trim(), "four");
        assert_eq!(subject("main")?.trim(), "one");
        assert_eq!(
            git(local.path(), &["config", "branch.topic.merge"])?.trim(),
            "refs/heads/topic"
        );
        Ok(())
    }

    #[test]
    fn pushes_to_an_upstream_of_another_name_only_as_git_would() -> Result<()> {
        let (upstream, local) = pushed_feature(|_| Ok(()))?;
        local.git(&["branch", "-q", "--no-track", "topic"])?;
        local.git(&["branch", "-q", "--set-upstream-to=origin/main", "topic"])?;
        let main = || git(upstream.path(), &["log", "-1", "--format=%s", "main"]);
        let push = |setting: Option<&str>| {
            if let Some(setting) = setting {
                local.git(&["config", "push.default", setting])?;
            }
            Repo::open(local.path())?
                .push("topic", None, &PushTarget::Upstream)?
                .run(&Stopper::default(), |_| None)
        };
        for setting in [None, Some("simple"), Some("matching"), Some("nothing")] {
            let refused = push(setting).map_err(|error| error.to_string());
            assert!(
                refused
                    .as_ref()
                    .is_err_and(|error| error.starts_with("Cannot push 'topic' to 'origin/main'")),
                "{setting:?}: {refused:?}"
            );
            assert_eq!(main()?.trim(), "one", "{setting:?}");
        }
        assert_eq!(push(Some("upstream"))?, None);
        assert_eq!(main()?.trim(), "three");
        Ok(())
    }

    #[test]
    fn offers_to_force_no_push_that_git_would_refuse() -> Result<()> {
        let (_upstream, local) = pushed_feature(|_| Ok(()))?;
        local.git(&["branch", "-q", "--no-track", "topic", "main"])?;
        local.git(&["branch", "-q", "--set-upstream-to=origin/feature", "topic"])?;
        let replaces = || -> Result<Option<String>> {
            let repo = Repo::open(local.path())?;
            let topic = repo
                .branches(&repo.refs()?)?
                .into_iter()
                .find(|branch| branch.name == "topic");
            let upstream = topic.and_then(|topic| topic.upstream);
            let upstream = upstream.context("no upstream")?;
            Ok(upstream.push_replaces.map(|tip| tip.of.branch))
        };
        assert_eq!(replaces()?, None);
        local.git(&["config", "push.default", "upstream"])?;
        assert_eq!(replaces()?.as_deref(), Some("refs/heads/feature"));
        Ok(())
    }

    #[test]
    fn reads_config_changed_since_opening_once_reopened() -> Result<()> {
        let scratch = Scratch::new(&[])?;
        scratch.write("dir/a", "a")?;
        let mut repo = Repo::open(scratch.path())?;
        scratch.git(&["config", "status.showUntrackedFiles", "normal"])?;
        assert_eq!(repo.status(RENAME_THRESHOLD)?, vec![file(b"??", "dir/a")]);
        repo.reopen()?;
        assert_eq!(repo.status(RENAME_THRESHOLD)?, vec![file(b"??", "dir")]);
        Ok(())
    }

    #[test]
    fn stashes_lists_renames_applies_pops_and_drops() -> Result<()> {
        for init_args in [&[][..], &["--ref-format=reftable"]] {
            let scratch = Scratch::new(init_args)?;
            scratch.write("a", "one\n")?;
            scratch.commit_all("one")?;
            let repo = Repo::open(scratch.path())?;
            assert_eq!(repo.reflog("refs/stash")?, [], "no stash yet");
            scratch.write("a", "first\n")?;
            repo.stash_push(StashKind::Tracked, "first")?;
            scratch.write("a", "second\n")?;
            scratch.write("new", "untracked\n")?;
            repo.stash_push(StashKind::Tracked, "")?;
            let messages = |repo: &Repo| -> Result<Vec<String>> {
                Ok(repo
                    .reflog("refs/stash")?
                    .into_iter()
                    .map(|entry| entry.message)
                    .collect())
            };
            let oldest = repo.reflog("refs/stash")?.remove(1).hash;
            assert_eq!(repo.stash_index(&oldest)?, 1);
            assert!(repo.stash_index("gone").is_err());
            let listed = messages(&repo)?;
            assert_eq!(listed.len(), 2, "{init_args:?}");
            assert!(listed[0].starts_with("WIP on main: "), "{listed:?}");
            assert_eq!(listed[1], "On main: first");
            let show = repo.commands().stash_show_command(
                1,
                &DiffOptions {
                    color: false,
                    ..diff_options()
                },
            );
            let output = Command::new(git_program())
                .current_dir(&show.workdir)
                .args(&show.args)
                .output()?;
            let shown = output.stdout.to_str_lossy();
            assert!(shown.contains("-one\n+first\n"), "{shown}");
            repo.stash_rename(1, "renamed")?;
            assert_eq!(messages(&repo)?[0], "renamed", "the renamed one is newest");
            repo.stash_apply(0)?;
            assert_eq!(
                std::fs::read_to_string(scratch.path().join("a"))?,
                "first\n"
            );
            assert_eq!(messages(&repo)?.len(), 2, "applying keeps it");
            scratch.git(&["checkout", "-q", "--", "a"])?;
            repo.stash_pop(1)?;
            assert_eq!(
                std::fs::read_to_string(scratch.path().join("new"))?,
                "untracked\n"
            );
            assert_eq!(messages(&repo)?.len(), 1);
            repo.stash_drop(0)?;
            assert_eq!(messages(&repo)?, Vec::<String>::new());
        }
        Ok(())
    }

    #[test]
    fn stashes_the_changes_its_kind_takes() -> Result<()> {
        for (kind, left) in [
            (StashKind::Tracked, "?? new\n"),
            (StashKind::KeepIndex, "M  staged\n?? new\n"),
            (StashKind::IncludeUntracked, ""),
        ] {
            let scratch = Scratch::new(&[])?;
            scratch.write("staged", "one\n")?;
            scratch.write("unstaged", "one\n")?;
            scratch.commit_all("one")?;
            scratch.write("staged", "two\n")?;
            scratch.git(&["add", "staged"])?;
            scratch.write("unstaged", "two\n")?;
            scratch.write("new", "untracked\n")?;
            let repo = Repo::open(scratch.path())?;
            repo.stash_push(kind, "wip")?;
            let status = || test_support::git(scratch.path(), &["status", "--porcelain"]);
            assert_eq!(status()?, left, "{kind:?}");
            repo.stash_pop(0)?;
            for (name, content) in [
                ("staged", "two\n"),
                ("unstaged", "two\n"),
                ("new", "untracked\n"),
            ] {
                let popped = std::fs::read_to_string(scratch.path().join(name))?;
                assert_eq!(popped, content, "{kind:?} {name}");
            }
        }
        Ok(())
    }

    /// Stashes with `kind` what `changes`, a shell script, makes of two committed files of three
    /// lines, giving the repository and its state before.
    fn stashed_after(changes: &str, kind: StashKind) -> Result<(Scratch, String, Result<()>)> {
        let scratch = Scratch::new(&[])?;
        for name in ["a", "b"] {
            scratch.write(name, "1\n2\n3\n4\n5\n6\n7\n8\n9\n")?;
        }
        scratch.commit_all("one")?;
        let script = Command::new("sh")
            .current_dir(scratch.path())
            .args(["-ec", changes])
            .envs(test_support::ISOLATED)
            .status()?;
        assert!(script.success(), "{changes}");
        let before = changes_in(&scratch)?;
        let stashed = Repo::open(scratch.path())?.stash_push(kind, "wip");
        Ok((scratch, before, stashed))
    }

    fn changes_in(scratch: &Scratch) -> Result<String> {
        Ok([
            git(scratch.path(), &["status", "--porcelain"])?,
            git(scratch.path(), &["diff", "--binary", "--cached"])?,
            git(scratch.path(), &["diff", "--binary"])?,
        ]
        .concat())
    }

    #[test]
    fn stashes_only_the_staged_or_only_the_unstaged_changes() -> Result<()> {
        // The first line is staged, and the last isn't.
        let both = "printf 'one\\n2\\n3\\n4\\n5\\n6\\n7\\n8\\n9\\n' > a; git add a; \
                    printf 'one\\n2\\n3\\n4\\n5\\n6\\n7\\n8\\nnine\\n' > a; echo new > new";
        for (setup, staged, unstaged, taken) in [
            ("", true, false, StashKind::Staged),
            ("", false, true, StashKind::Unstaged),
            ("git switch -q --detach; ", true, false, StashKind::Staged),
            ("git switch -q --detach; ", false, true, StashKind::Unstaged),
        ] {
            let (scratch, _, stashed) = stashed_after(&format!("{setup}{both}"), taken)?;
            stashed?;
            let line = |staged: bool, args: &[&str]| -> Result<()> {
                let diff = git(scratch.path(), args)?;
                let (of, other) = if staged {
                    ("+one", "+nine")
                } else {
                    ("+nine", "+one")
                };
                assert!(diff.contains(of), "{taken:?} {args:?}: {diff}");
                assert!(!diff.contains(other), "{taken:?} {args:?}: {diff}");
                Ok(())
            };
            line(staged, &["stash", "show", "-p"])?;
            // What is left is what wasn't taken.
            line(unstaged, &["diff", "HEAD"])?;
            let left = if staged {
                " M a\n?? new\n"
            } else {
                "M  a\n?? new\n"
            };
            assert_eq!(git(scratch.path(), &["status", "--porcelain"])?, left);
            let parent = git(scratch.path(), &["log", "-1", "--format=%s"])?;
            assert_eq!(parent, "one\n", "no commit is left behind");
            if setup.is_empty() {
                let listed = Repo::open(scratch.path())?.reflog("refs/stash")?.remove(0);
                assert_eq!(listed.message, "On main: wip");
            }
        }
        Ok(())
    }

    #[test]
    fn stashes_staged_deletions_of_files_still_on_disk() -> Result<()> {
        for (changes, left, stashed_files) in [
            ("git rm -q --cached a", "", "D\ta\n"),
            ("git rm -q --cached a; echo mine > a", " M a\n", "D\ta\n"),
            (
                "git rm -q --cached a; git rm -q b; echo new > c; git add c",
                "",
                "D\ta\nD\tb\nA\tc\n",
            ),
        ] {
            let (scratch, _, stashed) = stashed_after(changes, StashKind::Staged)?;
            let on_disk = || std::fs::read_to_string(scratch.path().join("a"));
            stashed.with_context(|| changes.to_owned())?;
            assert_eq!(
                git(scratch.path(), &["status", "--porcelain"])?,
                left,
                "{changes}"
            );
            assert_eq!(on_disk()? == "mine\n", !left.is_empty(), "{changes}");
            assert_eq!(
                git(scratch.path(), &["stash", "show", "--name-status"])?,
                stashed_files,
                "{changes}"
            );
        }
        Ok(())
    }

    #[test]
    fn stashes_no_staged_deletion_with_a_directory_in_its_place() -> Result<()> {
        let changes = "git rm -q a; mkdir a; echo mine > a/file";
        let (scratch, before, stashed) = stashed_after(changes, StashKind::Staged)?;
        assert!(stashed.is_err());
        assert_eq!(changes_in(&scratch)?, before);
        assert_eq!(git(scratch.path(), &["stash", "list"])?, "");
        Ok(())
    }

    #[test]
    fn stashing_a_rename_of_case_alone_loses_no_file() -> Result<()> {
        let (scratch, before, stashed) = stashed_after("git mv a A", StashKind::Staged)?;
        let names = std::fs::read_dir(scratch.path())?
            .map(|entry| Ok(entry?.file_name()))
            .collect::<Result<Vec<_>>>()?;
        if stashed.is_err() {
            assert_eq!(changes_in(&scratch)?, before);
            assert!(names.contains(&"A".into()), "{names:?}");
        } else {
            // A file system that tells them apart.
            assert_eq!(git(scratch.path(), &["status", "--porcelain"])?, "");
            assert!(names.contains(&"a".into()), "{names:?}");
        }
        Ok(())
    }

    #[test]
    fn pops_the_unstaged_changes_it_stashed_back() -> Result<()> {
        for changes in [
            "echo x >> a; rm b",
            "git rm -q b; echo x >> a",
            "echo staged > new; git add new; echo x >> a; printf 'a\\0b' > b",
            "echo staged > new; git add new; echo more >> new",
        ] {
            let (scratch, before, stashed) = stashed_after(changes, StashKind::Unstaged)?;
            stashed.with_context(|| changes.to_owned())?;
            assert_eq!(git(scratch.path(), &["diff"])?, "", "{changes}");
            Repo::open(scratch.path())?.stash_pop(0)?;
            assert_eq!(changes_in(&scratch)?, before, "{changes}");
        }
        Ok(())
    }

    #[test]
    fn stashes_nothing_where_only_some_of_the_changes_cannot_be_taken() -> Result<()> {
        for (changes, kind, reason) in [
            (
                "echo x >> a",
                StashKind::Staged,
                "There are no staged changes",
            ),
            (
                "echo x >> a; git add a",
                StashKind::Unstaged,
                "There are no unstaged changes to stash",
            ),
            (
                "echo staged > a; git add a; echo changed > a",
                StashKind::Staged,
                "patch does not apply",
            ),
        ] {
            let (scratch, before, stashed) = stashed_after(changes, kind)?;
            let error = format!("{:#}", stashed.err().context("stashed")?);
            assert!(error.contains(reason), "{changes}: {error}");
            assert_eq!(changes_in(&scratch)?, before, "{changes}");
            assert_eq!(git(scratch.path(), &["stash", "list"])?, "", "{changes}");
        }
        Ok(())
    }

    #[test]
    fn snapshots_every_change_without_touching_them() -> Result<()> {
        let staged = "echo 2 > staged; git add staged; echo 3 > staged; rm gone";
        let untracked = "mkdir dir; echo new > 'dir/[é].txt'; echo log > x.log; git init -q nested; echo > nested/f";
        for (changes, message, listed) in [
            (format!("{staged}; {untracked}"), "wip", "On main: wip"),
            (staged.to_owned(), "wip", "On main: wip"),
            (untracked.to_owned(), "", "WIP on main: "),
            (
                format!("git checkout -q --detach; {untracked}"),
                "wip",
                "On (no branch): wip",
            ),
        ] {
            let scratch = Scratch::new(&[])?;
            scratch.write("staged", "1\n")?;
            scratch.write("gone", "1\n")?;
            scratch.write(".gitignore", "*.log\n")?;
            scratch.commit_all("one")?;
            let script = Command::new("sh")
                .current_dir(scratch.path())
                .args(["-c", &changes])
                .status()?;
            assert!(script.success());
            let state = || -> Result<[String; 3]> {
                Ok([
                    git(scratch.path(), &["status", "--porcelain", "-uall"])?,
                    git(scratch.path(), &["diff", "--cached"])?,
                    git(scratch.path(), &["diff"])?,
                ])
            };
            let before = state()?;
            let repo = Repo::open(scratch.path())?;
            repo.stash_push(StashKind::Snapshot, message)?;
            assert_eq!(state()?, before, "{changes}");
            let entry = repo.reflog("refs/stash")?.remove(0).message;
            assert!(entry.starts_with(listed), "{entry}");

            scratch.git(&["reset", "-q", "--hard"])?;
            scratch.git(&["clean", "-qfd"])?;
            scratch.git(&["stash", "pop", "-q", "--index"])?;
            assert_eq!(state()?, before, "{changes}, popped");
        }
        Ok(())
    }

    #[test]
    fn creates_lists_pushes_and_deletes_tags() -> Result<()> {
        for init_args in [&[][..], &["--ref-format=reftable"]] {
            let (upstream, clone) = cloned_with_a_feature_branch(init_args)?;
            clone.git(&["config", "tag.gpgSign", "true"])?;
            let repo = Repo::open(clone.path())?;
            repo.create_tag_command("light", Some("main"), "").run()?;
            clone.git(&["config", "tag.gpgSign", "false"])?;
            repo.create_tag_command("annotated", None, "Release notes\n\nmore")
                .run()?;
            let tags = repo.tags()?;
            let listed: Vec<(&str, &str)> = tags
                .iter()
                .map(|tag| (tag.name.as_str(), tag.message.as_str()))
                .collect();
            for expected in [
                ("annotated", "Release notes"),
                ("light", "one"),
                ("v3", "tag"),
            ] {
                assert!(listed.contains(&expected), "{init_args:?}: {listed:?}");
            }
            let light = tags.iter().find(|tag| tag.name == "light");
            let main = repo
                .branches(&repo.refs()?)?
                .into_iter()
                .find(|branch| branch.name == "main");
            assert_eq!(
                light.map(|tag| tag.hash.clone()),
                main.map(|branch| branch.hash)
            );
            repo.push_tag_command("origin", "annotated")
                .run_with_credentials(|_| None)?;
            let pushed = Command::new(git_program())
                .current_dir(upstream.path())
                .args(["tag", "--list"])
                .output()?;
            assert!(pushed.stdout.to_str_lossy().contains("annotated"));
            repo.delete_tag("light")?;
            assert!(!repo.tags()?.iter().any(|tag| tag.name == "light"));
        }
        Ok(())
    }

    #[test]
    fn adds_renames_repoints_fetches_and_removes_remotes() -> Result<()> {
        let (upstream, clone) = cloned_with_a_feature_branch(&[])?;
        let url = upstream.path().to_string_lossy().into_owned();
        let mut repo = Repo::open(clone.path())?;
        repo.add_remote("second", "/nowhere")?;
        repo.edit_remote("second", "mirror", &url)?;
        repo.fetch_remote_command("mirror")
            .run_with_credentials(|_| None)?;
        repo.reopen()?;
        let remotes = repo.remotes(&repo.refs()?)?;
        let mirror = remotes.iter().find(|remote| remote.name == "mirror");
        assert_eq!(mirror.map(|remote| remote.url.as_str()), Some(url.as_str()));
        assert_eq!(mirror.map(|remote| remote.branches.len()), Some(2));
        repo.remove_remote("mirror")?;
        repo.reopen()?;
        let names: Vec<String> = repo
            .remotes(&repo.refs()?)?
            .into_iter()
            .map(|remote| remote.name)
            .collect();
        assert_eq!(names, ["origin"]);
        Ok(())
    }

    #[test]
    fn forces_a_checkout_once_what_it_loses_is_accepted() -> Result<()> {
        let scratch = Scratch::new(&[])?;
        scratch.write("a", "one")?;
        scratch.commit_all("one")?;
        scratch.git(&["switch", "-q", "-c", "topic"])?;
        scratch.write("a", "topic")?;
        scratch.write("ignored", "topic's")?;
        scratch.commit_all("two")?;
        scratch.git(&["switch", "-q", "main"])?;
        scratch.write(".git/info/exclude", "ignored")?;
        scratch.write("ignored", "mine")?;
        scratch.write("a", "mine")?;
        scratch.write("untracked", "mine")?;
        let repo = Repo::open(scratch.path())?;

        let refused = repo.force_checkout("topic", &[]).err().context("forced")?;
        let WouldLose(losses) = refused.downcast()?;
        assert_eq!(
            losses,
            [
                DiscardLoss::Uncommitted(vec!["a".into()]),
                DiscardLoss::Overwritten(vec!["ignored".into()]),
            ]
        );
        assert_eq!(head_name(scratch.path())?, "main");

        repo.force_checkout("topic", &losses)?;
        assert_eq!(head_name(scratch.path())?, "topic");
        assert_eq!(
            git(scratch.path(), &["status", "--porcelain"])?,
            "?? untracked\n"
        );
        repo.force_checkout("main", &[]).context("nothing to lose")
    }

    #[test]
    fn tells_changes_in_the_way_of_a_checkout_and_carries_them_across() -> Result<()> {
        let scratch = Scratch::new(&[])?;
        scratch.write("a", "1\n2\n3\n4\n5\n")?;
        scratch.commit_all("one")?;
        scratch.git(&["switch", "-q", "-c", "topic"])?;
        scratch.write("a", "topic\n2\n3\n4\n5\n")?;
        scratch.commit_all("two")?;
        scratch.git(&["switch", "-q", "main"])?;
        scratch.write("a", "1\n2\n3\n4\nmine\n")?;
        for advises in ["true", "false"] {
            scratch.git(&["config", "advice.commitBeforeMerge", advises])?;
            let refused = Repo::open(scratch.path())?
                .checkout("topic", &[])
                .err()
                .context("checked out over them")?;
            assert!(refused.is::<ChangesInTheWay>(), "{advises}: {refused:#}");
        }
        let repo = Repo::open(scratch.path())?;
        repo.with_auto_stash("Auto-stashing changes for checking out topic", || {
            repo.checkout("topic", &[])
        })?;
        assert_eq!(head_name(scratch.path())?, "topic");
        assert_eq!(
            std::fs::read_to_string(scratch.path().join("a"))?,
            "topic\n2\n3\n4\nmine\n"
        );
        assert_eq!(git(scratch.path(), &["stash", "list"])?, "");

        let other = repo
            .checkout("nope", &[])
            .err()
            .context("checked out nothing")?;
        assert!(!other.is::<ChangesInTheWay>(), "{other:#}");
        Ok(())
    }

    /// What was said would be lost, if it was for that that `refused` failed.
    fn would_lose(refused: Result<()>) -> Vec<DiscardLoss> {
        refused
            .err()
            .and_then(|error| error.downcast::<WouldLose>().ok())
            .map_or_else(Vec::new, |WouldLose(losses)| losses)
    }

    #[test]
    fn asks_before_a_checkout_overwrites_ignored_files() -> Result<()> {
        let scratch = Scratch::new(&[])?;
        scratch.write("a", "one\n")?;
        scratch.commit_all("one")?;
        scratch.git(&["switch", "-q", "-c", "topic"])?;
        scratch.write("a", "two\n")?;
        scratch.write("local.conf", "theirs\n")?;
        scratch.write("dir/file", "theirs\n")?;
        scratch.write("out", "theirs\n")?;
        scratch.commit_all("two")?;
        scratch.git(&["update-ref", "refs/remotes/origin/theirs", "topic"])?;
        scratch.git(&["config", "remote.origin.url", "."])?;
        scratch.git(&[
            "config",
            "remote.origin.fetch",
            "+refs/heads/*:refs/remotes/origin/*",
        ])?;
        scratch.git(&["switch", "-q", "main"])?;
        scratch.write(".git/info/exclude", "local.conf\ndir\nout\n")?;
        scratch.write("local.conf", "mine\n")?;
        scratch.write("dir", "mine\n")?;
        scratch.write("out/log", "mine\n")?;
        scratch.write("a", "mine\n")?;
        let repo = Repo::open(scratch.path())?;
        let lost = vec![DiscardLoss::Ignored(vec![
            "dir".into(),
            "local.conf".into(),
            "out/log".into(),
        ])];
        assert_eq!(would_lose(repo.checkout("topic", &[])), lost);
        assert_eq!(would_lose(repo.checkout_previous(&[])), lost);
        assert_eq!(
            would_lose(repo.checkout_remote_branch("origin/theirs", &[])),
            lost
        );
        assert_eq!(
            would_lose(repo.create_branch("new", Some("topic"), &[])),
            lost
        );
        // `git checkout` takes a name for the branch's first, unlike other commands.
        scratch.git(&["tag", "topic", "main"])?;
        let less = [DiscardLoss::Ignored(vec!["local.conf".into()])];
        assert_eq!(would_lose(repo.checkout("topic", &less)), lost);
        // The changes to `a`, which stashing them sees to, are asked about after.
        let undone = repo.checkout_for("refs/heads/topic", "[lazygit undo]");
        assert!(undone.is_err(), "undo refuses, rather than ask");
        let refused = repo
            .checkout("topic", &lost)
            .err()
            .context("checked out over changes")?;
        assert!(refused.is::<ChangesInTheWay>(), "{refused:#}");
        assert_eq!(head_name(scratch.path())?, "main");
        assert_eq!(
            std::fs::read_to_string(scratch.path().join("local.conf"))?,
            "mine\n"
        );
        scratch.git(&["checkout", "-q", "--", "a"])?;

        scratch.write("untracked", "mine\n")?;
        repo.create_branch("beside", None, &[])?;
        repo.checkout("topic", &lost)?;
        assert_eq!(head_name(scratch.path())?, "heads/topic");
        assert_eq!(
            std::fs::read_to_string(scratch.path().join("local.conf"))?,
            "theirs\n"
        );
        Ok(())
    }

    #[test]
    fn leaves_untracked_files_in_the_way_to_the_user() -> Result<()> {
        let scratch = Scratch::new(&[])?;
        scratch.write("a", "one\n")?;
        scratch.commit_all("one")?;
        scratch.git(&["switch", "-q", "-c", "topic"])?;
        scratch.write("new", "theirs\n")?;
        scratch.commit_all("two")?;
        scratch.git(&["switch", "-q", "main"])?;
        scratch.write("new", "mine\n")?;
        let repo = Repo::open(scratch.path())?;
        for accepted in [&[][..], &[DiscardLoss::Ignored(vec!["new".into()])]] {
            let refused = repo
                .checkout("topic", accepted)
                .err()
                .context("checked out over it")?;
            assert!(!refused.is::<WouldLose>(), "git can't be told to");
            assert!(format!("{refused:#}").contains("new"), "{refused:#}");
        }
        Ok(())
    }

    #[test]
    fn checks_out_the_previous_branch_and_finds_what_names_resolve() -> Result<()> {
        let (_upstream, clone) = cloned_with_a_feature_branch(&[])?;
        let repo = Repo::open(clone.path())?;
        clone.git(&["switch", "-q", "main"])?;
        for (name, resolves) in [("feature", true), ("v3", true), ("origin/main", true)] {
            assert_eq!(repo.resolves(name), resolves, "{name}");
        }
        assert!(!repo.resolves("nope"));
        repo.checkout_previous(&[])?;
        assert_eq!(head_name(clone.path())?, "feature");
        repo.checkout_previous(&[])?;
        assert_eq!(head_name(clone.path())?, "main");
        clone.git(&["checkout", "-q", "--detach", "v3"])?;
        clone.git(&["switch", "-q", "main"])?;
        repo.checkout_previous(&[])?;
        assert!(
            Repo::open(clone.path())?
                .reading(&["symbolic-ref", "-q", "HEAD"])
                .stdout()
                .is_err(),
            "detached at what was checked out before"
        );
        Ok(())
    }

    #[test]
    fn deletes_branches_from_a_remote() -> Result<()> {
        let (upstream, clone) = cloned_with_a_feature_branch(&[])?;
        let mut repo = Repo::open(clone.path())?;
        let feature = NewUpstream {
            remote: "origin".into(),
            branch: "feature".into(),
        };
        for delete in repo.delete_remote_branches_commands(&[feature]) {
            delete.run_with_credentials(|_| None)?;
        }
        let left = Command::new(git_program())
            .current_dir(upstream.path())
            .args(["branch", "--format=%(refname:short)"])
            .output()?;
        assert_eq!(left.stdout.to_str_lossy(), "main\n");
        repo.reopen()?;
        let tracked: Vec<String> = repo
            .remotes(&repo.refs()?)?
            .into_iter()
            .flat_map(|remote| remote.branches)
            .map(|branch| branch.name)
            .collect();
        assert_eq!(tracked, ["main"], "its remote-tracking branch goes too");
        Ok(())
    }

    #[test]
    fn resets_and_checks_out_marked_in_the_reflog_keeping_changes() -> Result<()> {
        let (_upstream, clone) = cloned_with_a_feature_branch(&[])?;
        let repo = Repo::open(clone.path())?;
        assert_eq!(repo.operation(), None);
        let commits = repo.commits(&repo.refs()?, 3, &[])?;
        repo.take_undo_step(&undo::Step::SoftReset(commits[1].hash.clone()), false)?;
        assert_eq!(
            repo.status(50)?,
            vec![file(b"M ", "a")],
            "soft keeps the change staged"
        );
        let entry = &repo.reflog("HEAD")?[0];
        assert!(entry.message.starts_with("[lazygit undo]"), "{entry:?}");
        assert_eq!(entry.hash, commits[1].hash);
        clone.git(&["reset", "-q", "--hard"])?;
        clone.write("b", "local\n")?;
        clone.git(&["add", "b"])?;
        repo.take_undo_step(&undo::Step::HardReset(commits[2].hash.clone()), false)?;
        assert_eq!(
            std::fs::read_to_string(clone.path().join("b"))?,
            "local\n",
            "auto-stashed around the hard reset"
        );
        repo.checkout_for("main", "[lazygit redo]")?;
        assert_eq!(repo.head()?, Head::Branch("main".into()));
        // Staging again what was staged records a reset to where `HEAD` is.
        assert!(
            repo.reflog("HEAD")?
                .iter()
                .any(|entry| entry.message.starts_with("[lazygit redo]"))
        );
        Ok(())
    }

    #[test]
    fn says_why_git_failed_when_it_says_so_on_stdout() -> Result<()> {
        let scratch = Scratch::new(&[])?;
        scratch.write("a", "one\n")?;
        scratch.commit_all("one")?;
        scratch.write("a", "two\n")?;
        let repo = Repo::open(scratch.path())?;
        repo.stash_push(StashKind::Tracked, "")?;
        scratch.write("a", "three\n")?;
        scratch.commit_all("three")?;
        let error = repo.stash_pop(0).err().map(|error| error.to_string());
        assert!(
            error.as_deref().is_some_and(|error| {
                error.contains("CONFLICT: a")
                    && error.contains("The stash entry is kept in case you need it again.")
            }),
            "{error:?}"
        );
        scratch.git(&["reset", "-q", "--hard"])?;
        let error = repo.stash_apply(0).err().map(|error| error.to_string());
        assert!(
            error
                .as_deref()
                .is_some_and(|error| error.contains("CONFLICT: a")),
            "{error:?}"
        );
        Ok(())
    }

    #[test]
    fn lists_adds_and_removes_worktrees() -> Result<()> {
        let (_upstream, clone) = cloned_with_a_feature_branch(&[])?;
        let repo = Repo::open(clone.path())?;
        let parent = tempfile::tempdir()?;
        let linked = parent.path().join("linked");
        repo.add_worktree(&linked.to_string_lossy(), "main", Some("topic"))?;
        let listed: Vec<(String, Option<String>, bool, bool)> = repo
            .worktrees()?
            .into_iter()
            .map(|worktree| {
                (
                    worktree.name,
                    worktree.branch,
                    worktree.main,
                    worktree.current,
                )
            })
            .collect();
        let main_name = clone
            .path()
            .canonicalize()?
            .file_name()
            .map(|name| name.to_string_lossy().into_owned());
        assert_eq!(
            listed,
            [
                (
                    main_name.unwrap_or_default(),
                    Some("feature".into()),
                    true,
                    true
                ),
                ("linked".into(), Some("topic".into()), false, false),
            ]
        );
        let from_linked = Repo::open(&linked)?.worktrees()?;
        assert!(from_linked[1].current && !from_linked[0].current);
        repo.remove_worktree(&linked.canonicalize()?, &[])?;
        assert_eq!(repo.worktrees()?.len(), 1);
        Ok(())
    }

    #[test]
    fn detaches_a_worktree_so_its_branch_can_be_deleted() -> Result<()> {
        let (_upstream, clone) = cloned_with_a_feature_branch(&[])?;
        let repo = Repo::open(clone.path())?;
        let parent = tempfile::tempdir()?;
        let linked = parent.path().join("linked");
        repo.add_worktree(&linked.to_string_lossy(), "main", Some("topic"))?;
        assert!(repo.delete_branches(&["topic".into()]).is_err());
        repo.detach_worktree(&linked)?;
        repo.delete_branches(&["topic".into()])?;
        let worktrees = repo.worktrees()?;
        let detached = worktrees.iter().find(|worktree| !worktree.main);
        assert!(detached.is_some_and(|worktree| worktree.branch.is_none()));
        Ok(())
    }

    #[test]
    fn tells_worktrees_whose_directories_share_a_name_apart() -> Result<()> {
        let scratch = Scratch::new(&[])?;
        scratch.write("a", "a\n")?;
        scratch.commit_all("one")?;
        let parent = tempfile::tempdir()?;
        for dir in ["a", "b"] {
            let path = parent.path().join(dir).join("repo");
            scratch.git(&["worktree", "add", "-q", "-b", dir, &path.to_string_lossy()])?;
        }
        let names: Vec<String> = Repo::open(scratch.path())?
            .worktrees()?
            .into_iter()
            .map(|worktree| worktree.name)
            .collect();
        assert_eq!(names[1..], ["a/repo", "b/repo"]);
        Ok(())
    }

    /// A repository pushing to a bare one, with `one` on `main` and `feature` pushed with `two`
    /// and `three` on top, as lazygit's fast-forward tests set up; `setup` runs on it first.
    fn pushed_feature(setup: impl FnOnce(&Scratch) -> Result<()>) -> Result<(Scratch, Scratch)> {
        let upstream = Scratch::new(&["--bare"])?;
        let local = Scratch::new(&[])?;
        setup(&local)?;
        local.git(&[
            "remote",
            "add",
            "origin",
            &upstream.path().to_string_lossy(),
        ])?;
        local.write("a", "one\n")?;
        local.commit_all("one")?;
        local.git(&["push", "-q", "-u", "origin", "main"])?;
        local.git(&["switch", "-q", "-c", "feature"])?;
        for subject in ["two", "three"] {
            local.git(&["commit", "-q", "--allow-empty", "-m", subject])?;
        }
        local.git(&["push", "-q", "-u", "origin", "feature"])?;
        Ok((upstream, local))
    }

    /// `feature` two commits behind its upstream, with `main` checked out.
    fn behind_its_upstream(
        setup: impl FnOnce(&Scratch) -> Result<()>,
    ) -> Result<(Scratch, Scratch)> {
        let (upstream, local) = pushed_feature(setup)?;
        local.git(&["reset", "-q", "--hard", "HEAD~2"])?;
        local.git(&["switch", "-q", "main"])?;
        Ok((upstream, local))
    }

    /// `feature`'s upstream rewritten by someone else to `two-rewritten` and `three-rewritten`,
    /// with `main` checked out, as lazygit's `createBranchRewrittenOnTheRemote`.
    fn rewritten_upstream(
        setup: impl FnOnce(&Scratch) -> Result<()>,
    ) -> Result<(Scratch, Scratch)> {
        let (upstream, local) = pushed_feature(setup)?;
        local.git(&["tag", "before-rewrite"])?;
        local.git(&["reset", "-q", "--hard", "main"])?;
        for subject in ["two-rewritten", "three-rewritten"] {
            local.git(&["commit", "-q", "--allow-empty", "-m", subject])?;
        }
        local.git(&["push", "-q", "--force", "origin", "feature"])?;
        local.git(&["reset", "-q", "--hard", "before-rewrite"])?;
        local.git(&["tag", "-d", "before-rewrite"])?;
        local.git(&["switch", "-q", "main"])?;
        Ok((upstream, local))
    }

    fn no_setup(_: &Scratch) -> Result<()> {
        Ok(())
    }

    fn without_reflogs(scratch: &Scratch) -> Result<()> {
        scratch.git(&["config", "core.logAllRefUpdates", "false"])
    }

    fn fast_forward(repo: &Repo, branches: &[&str]) -> Result<()> {
        let plans = branches
            .iter()
            .map(|branch| repo.plan_fast_forward(branch))
            .collect::<Result<Vec<_>>>()?;
        for fetch in repo.fetch_upstreams_commands(&plans) {
            fetch.run()?;
        }
        repo.fast_forward(&plans)
    }

    fn subjects(dir: &Path, rev: &str) -> Result<Vec<String>> {
        let repo = Repo::open(dir)?;
        let options = LogOptions {
            from: (rev != "HEAD").then_some(rev),
            ..LogOptions::default()
        };
        Ok(repo
            .log(&repo.refs()?, options, 100, &[])?
            .into_iter()
            .map(|commit| commit.subject)
            .collect())
    }

    fn head_name(dir: &Path) -> Result<String> {
        let name = Repo::open(dir)?
            .reading(&["symbolic-ref", "--short", "HEAD"])
            .stdout()?;
        Ok(name.trim().to_str_lossy().into_owned())
    }

    #[test]
    fn fast_forwards_a_branch_behind_its_upstream() -> Result<()> {
        for setup in [no_setup, without_reflogs] {
            let (_upstream, local) = behind_its_upstream(setup)?;
            fast_forward(&Repo::open(local.path())?, &["feature"])?;
            assert_eq!(subjects(local.path(), "feature")?, ["three", "two", "one"]);
            assert_eq!(head_name(local.path())?, "main");
        }
        Ok(())
    }

    #[test]
    fn forwards_only_what_is_behind_and_nobody_is_working_on() -> Result<()> {
        let elsewhere = tempfile::tempdir()?;
        let worktree = elsewhere.path().join("worktree");
        let add_worktree = |local: &Scratch| {
            local.git(&[
                "worktree",
                "add",
                "-q",
                &worktree.to_string_lossy(),
                "feature",
            ])
        };
        let (_upstream, local) = behind_its_upstream(no_setup)?;
        let forward = |names: Option<&[String]>| -> Result<bool> {
            let mut started = false;
            Repo::open(local.path())?.forward_behind(names, || started = true)?;
            Ok(started)
        };
        let is_forwarded = || -> Result<bool> { Ok(subjects(local.path(), "feature")?.len() == 3) };

        assert!(!forward(Some(&["main".to_owned()]))?, "another branch");
        local.git(&["switch", "-q", "feature"])?;
        assert!(!forward(None)?, "checked out here");
        local.git(&["switch", "-q", "main"])?;
        add_worktree(&local)?;
        std::fs::write(worktree.join("a"), "mine")?;
        assert!(!forward(None)?, "changed in its worktree");
        assert!(!is_forwarded()?);
        git(&worktree, &["checkout", "-q", "--", "a"])?;
        assert!(forward(None)?);
        assert!(is_forwarded()?);
        assert_eq!(git(&worktree, &["status", "--porcelain"])?, "");
        assert!(!forward(None)?, "it is there already");

        git(&worktree, &["reset", "-q", "--hard", "HEAD~1"])?;
        git(&worktree, &["commit", "-q", "--allow-empty", "-m", "mine"])?;
        assert!(!forward(None)?, "it has diverged");
        Ok(())
    }

    #[test]
    fn fast_forwards_to_a_rewritten_upstream_over_no_ignored_file() -> Result<()> {
        let (_upstream, local) = rewritten_upstream(no_setup)?;
        local.git(&["switch", "-q", "--detach", "origin/feature"])?;
        local.write("conf", "theirs")?;
        local.git(&["add", "conf"])?;
        local.git(&["commit", "-q", "-m", "conf"])?;
        local.git(&["push", "-q", "origin", "HEAD:refs/heads/feature"])?;
        local.git(&["switch", "-q", "feature"])?;
        local.write(".git/info/exclude", "conf")?;
        local.write("conf", "mine")?;
        let repo = Repo::open(local.path())?;
        let error = fast_forward(&repo, &["feature"])
            .err()
            .context("fast-forwarded")?;
        assert_eq!(
            error.to_string(),
            "Cannot fast-forward 'feature' because it would overwrite conf, which git ignores"
        );
        assert_eq!(std::fs::read_to_string(local.path().join("conf"))?, "mine");
        std::fs::remove_file(local.path().join("conf"))?;
        fast_forward(&repo, &["feature"])?;
        assert_eq!(
            std::fs::read_to_string(local.path().join("conf"))?,
            "theirs"
        );
        Ok(())
    }

    #[test]
    fn says_what_stashing_overwrites() -> Result<()> {
        let scratch = Scratch::new(&[])?;
        for file in ["file", "hidden"] {
            scratch.write(file, "base")?;
        }
        scratch.git(&["add", "."])?;
        scratch.git(&["commit", "-q", "-m", "base"])?;
        scratch.git(&["update-index", "--assume-unchanged", "hidden"])?;
        scratch.write("hidden", "mine")?;
        let losses = |kind| Repo::open(scratch.path())?.stash_push_losses(kind);
        assert_eq!(losses(StashKind::Tracked)?, [], "there is nothing to stash");
        scratch.write("file", "changed")?;
        let overwritten = [DiscardLoss::Overwritten(vec!["hidden".into()])];
        for kind in [
            StashKind::Tracked,
            StashKind::KeepIndex,
            StashKind::IncludeUntracked,
        ] {
            assert_eq!(losses(kind)?, overwritten, "{kind:?}");
        }
        assert_eq!(losses(StashKind::Snapshot)?, [], "it resets nothing");
        Ok(())
    }

    #[test]
    fn stashing_asks_before_it_ends_a_merge() -> Result<()> {
        let scratch = Scratch::new(&[])?;
        scratch.write("a", "one")?;
        scratch.commit_all("one")?;
        scratch.git(&["switch", "-q", "-c", "topic"])?;
        scratch.write("b", "two")?;
        scratch.commit_all("two")?;
        scratch.git(&["switch", "-q", "main"])?;
        scratch.git(&["merge", "-q", "--no-commit", "--no-ff", "topic"])?;
        let repo = Repo::open(scratch.path())?;
        let ends = [DiscardLoss::Operation(Operation::Merge)];
        for kind in [
            StashKind::Tracked,
            StashKind::KeepIndex,
            StashKind::IncludeUntracked,
        ] {
            assert_eq!(repo.stash_push_losses(kind)?, ends, "{kind:?}");
        }
        assert_eq!(repo.stash_push_losses(StashKind::Staged)?, ends);
        for kind in [StashKind::Snapshot, StashKind::Unstaged] {
            assert_eq!(repo.stash_push_losses(kind)?, [], "{kind:?}");
        }
        assert!(repo.stash_tracked("around something else").is_err());
        assert_eq!(repo.operation(), Some(Operation::Merge));
        Ok(())
    }

    #[test]
    fn fast_forwards_several_branches_only_if_all_can_be() -> Result<()> {
        let (_upstream, local) = behind_its_upstream(no_setup)?;
        local.git(&["switch", "-q", "-c", "ahead"])?;
        local.git(&["push", "-q", "-u", "origin", "ahead"])?;
        local.git(&["commit", "-q", "--allow-empty", "-m", "mine"])?;
        local.git(&["switch", "-q", "-c", "also-behind", "feature"])?;
        local.git(&["push", "-q", "-u", "origin", "also-behind"])?;
        local.git(&[
            "push",
            "-q",
            "origin",
            "origin/feature:refs/heads/also-behind",
        ])?;
        local.git(&["switch", "-q", "main"])?;
        let repo = Repo::open(local.path())?;
        let error = fast_forward(&repo, &["feature", "ahead", "also-behind"])
            .err()
            .context("fast-forwarded")?;
        assert_eq!(
            error.to_string(),
            "Cannot fast-forward 'ahead' because it has commits which were never on its remote \
             branch"
        );
        assert_eq!(
            subjects(local.path(), "feature")?,
            ["one"],
            "left alone too"
        );
        fast_forward(&repo, &["feature", "also-behind"])?;
        for branch in ["feature", "also-behind"] {
            assert_eq!(subjects(local.path(), branch)?, ["three", "two", "one"]);
        }
        Ok(())
    }

    #[test]
    fn fast_forwards_the_checked_out_branch_past_a_change() -> Result<()> {
        let (_upstream, local) = behind_its_upstream(no_setup)?;
        local.git(&["switch", "-q", "feature"])?;
        local.git(&["config", "merge.autoStash", "true"])?;
        local.write("a", "staged\n")?;
        local.git(&["add", "a"])?;
        local.write("a", "changed\n")?;
        fast_forward(&Repo::open(local.path())?, &["feature"])?;
        let staged = Repo::open(local.path())?
            .reading(&["show", ":a"])
            .stdout()?;
        assert_eq!(staged, b"staged\n");
        assert_eq!(subjects(local.path(), "HEAD")?, ["three", "two", "one"]);
        assert_eq!(head_name(local.path())?, "feature");
        assert_eq!(
            std::fs::read_to_string(local.path().join("a"))?,
            "changed\n"
        );
        Ok(())
    }

    #[test]
    fn fast_forwards_over_no_ignored_file() -> Result<()> {
        let (_upstream, local) = behind_its_upstream(no_setup)?;
        local.git(&["switch", "-q", "-c", "theirs", "origin/feature"])?;
        local.write("local.conf", "theirs\n")?;
        local.commit_all("four")?;
        local.git(&["push", "-q", "origin", "theirs:feature"])?;
        local.git(&["switch", "-q", "feature"])?;
        local.write(".git/info/exclude", "local.conf\n")?;
        local.write("local.conf", "mine\n")?;
        let error = fast_forward(&Repo::open(local.path())?, &["feature"])
            .err()
            .context("fast-forwarded")?;
        assert!(format!("{error:#}").contains("local.conf"), "{error:#}");
        assert_eq!(
            std::fs::read_to_string(local.path().join("local.conf"))?,
            "mine\n"
        );
        Ok(())
    }

    #[test]
    fn fast_forwards_a_branch_checked_out_in_another_worktree() -> Result<()> {
        let (_upstream, local) = behind_its_upstream(no_setup)?;
        let parent = tempfile::tempdir()?;
        let linked = parent.path().join("linked");
        local.git(&[
            "worktree",
            "add",
            "-q",
            &linked.to_string_lossy(),
            "feature",
        ])?;
        fast_forward(&Repo::open(local.path())?, &["feature"])?;
        assert_eq!(subjects(&linked, "HEAD")?, ["three", "two", "one"]);
        // Both worktrees' files are where their branches are.
        assert_eq!(Repo::open(&linked)?.cli_status(RENAME_THRESHOLD, true)?, []);
        assert_eq!(
            Repo::open(local.path())?.cli_status(RENAME_THRESHOLD, true)?,
            []
        );
        Ok(())
    }

    #[test]
    fn resets_a_branch_to_its_rewritten_upstream() -> Result<()> {
        for checked_out in [false, true] {
            let (_upstream, local) = rewritten_upstream(no_setup)?;
            if checked_out {
                local.git(&["switch", "-q", "feature"])?;
            }
            fast_forward(&Repo::open(local.path())?, &["feature"])?;
            assert_eq!(
                subjects(local.path(), "feature")?,
                ["three-rewritten", "two-rewritten", "one"],
                "{checked_out}"
            );
        }
        Ok(())
    }

    #[test]
    fn resets_a_branch_past_a_stale_submodule() -> Result<()> {
        let sub = Scratch::new(&[])?;
        sub.git(&["commit", "-q", "--allow-empty", "-m", "sub"])?;
        let (_upstream, local) = rewritten_upstream(|local| {
            local.git(&[
                "submodule",
                "add",
                "-q",
                &sub.path().to_string_lossy(),
                "sub",
            ])
        })?;
        local.git(&["switch", "-q", "feature"])?;
        git(
            &local.path().join("sub"),
            &["commit", "-q", "--allow-empty", "-m", "newer"],
        )?;
        fast_forward(&Repo::open(local.path())?, &["feature"])?;
        assert_eq!(
            subjects(local.path(), "HEAD")?,
            ["three-rewritten", "two-rewritten", "one"]
        );
        assert_eq!(
            subjects(&local.path().join("sub"), "HEAD")?,
            ["newer", "sub"]
        );
        Ok(())
    }

    #[test]
    fn refuses_to_drop_commits_never_on_the_remote() -> Result<()> {
        let with_a_commit_of_its_own = || -> Result<(Scratch, Scratch)> {
            let (upstream, local) = rewritten_upstream(no_setup)?;
            local.git(&["switch", "-q", "feature"])?;
            local.git(&["commit", "-q", "--allow-empty", "-m", "mine"])?;
            local.git(&["switch", "-q", "main"])?;
            Ok((upstream, local))
        };
        // Without reflogs there is no telling whether the commits were ever on the remote.
        for (_upstream, local) in [
            with_a_commit_of_its_own()?,
            rewritten_upstream(without_reflogs)?,
        ] {
            let before = subjects(local.path(), "feature")?;
            let error = fast_forward(&Repo::open(local.path())?, &["feature"])
                .err()
                .context("fast-forwarded")?;
            assert_eq!(
                error.to_string(),
                "Cannot fast-forward 'feature' because it has commits which were never on its \
                 remote branch"
            );
            assert_eq!(subjects(local.path(), "feature")?, before);
        }
        Ok(())
    }

    #[test]
    fn refuses_to_reset_a_branch_whose_worktree_has_changes() -> Result<()> {
        let (_upstream, local) = rewritten_upstream(no_setup)?;
        local.git(&["switch", "-q", "feature"])?;
        local.write("a", "changed\n")?;
        let error = fast_forward(&Repo::open(local.path())?, &["feature"])
            .err()
            .context("fast-forwarded")?;
        assert_eq!(
            error.to_string(),
            "Cannot fast-forward 'feature' because the worktree it is checked out in has \
             uncommitted changes"
        );
        assert_eq!(subjects(local.path(), "HEAD")?, ["three", "two", "one"]);
        assert_eq!(
            std::fs::read_to_string(local.path().join("a"))?,
            "changed\n"
        );
        Ok(())
    }

    #[test]
    fn refuses_a_branch_being_rebased_in_a_worktree() -> Result<()> {
        let (_upstream, local) = behind_its_upstream(no_setup)?;
        let parent = tempfile::tempdir()?;
        let linked = parent.path().join("linked");
        local.git(&[
            "worktree",
            "add",
            "-q",
            &linked.to_string_lossy(),
            "feature",
        ])?;
        git(&linked, &["commit", "-q", "--allow-empty", "-m", "mine"])?;
        // An exec that fails stops the rebase after picking `mine`, with HEAD detached.
        assert!(git(&linked, &["rebase", "--exec", "false", "HEAD~1"]).is_err());
        let error = Repo::open(local.path())?
            .plan_fast_forward("feature")
            .err()
            .context("planned")?;
        assert_eq!(
            error.to_string(),
            "Cannot fast-forward 'feature' because it is being rebased or bisected in worktree \
             linked"
        );
        Ok(())
    }

    #[test]
    fn refuses_a_branch_with_no_upstream() -> Result<()> {
        let (_upstream, local) = behind_its_upstream(no_setup)?;
        local.git(&["branch", "loose"])?;
        let error = Repo::open(local.path())?
            .plan_fast_forward("loose")
            .err()
            .context("planned")?;
        assert_eq!(
            error.to_string(),
            "Cannot fast-forward a branch with no upstream"
        );
        Ok(())
    }

    #[test]
    fn lists_the_branch_a_worktree_rebases_or_bisects() -> Result<()> {
        let (_upstream, clone) = cloned_with_a_feature_branch(&[])?;
        let repo = Repo::open(clone.path())?;
        let parent = tempfile::tempdir()?;
        let rebasing = parent.path().join("rebasing");
        let bisecting = parent.path().join("bisecting");
        repo.add_worktree(&rebasing.to_string_lossy(), "main", Some("topic"))?;
        repo.add_worktree(&bisecting.to_string_lossy(), "main", Some("other"))?;
        std::fs::write(rebasing.join("a"), "topic\n")?;
        git(&rebasing, &["commit", "-q", "-am", "topic"])?;
        // An exec that fails stops the rebase with HEAD detached.
        assert!(git(&rebasing, &["rebase", "--exec", "false", "HEAD~1"]).is_err());
        for step in ["b", "c", "d"] {
            git(&bisecting, &["commit", "-q", "--allow-empty", "-m", step])?;
        }
        // With commits between bad and good, the bisect checks one out, detaching HEAD.
        git(&bisecting, &["bisect", "start", "HEAD", "HEAD~3"])?;
        let listed: Vec<(String, Option<String>, bool)> = repo
            .worktrees()?
            .into_iter()
            .map(|worktree| {
                (
                    worktree.name,
                    worktree.branch,
                    worktree.rebasing_or_bisecting,
                )
            })
            .collect();
        assert_eq!(
            listed[1..],
            [
                ("bisecting".into(), Some("other".into()), true),
                ("rebasing".into(), Some("topic".into()), true),
            ]
        );
        assert!(!repo.worktrees()?[0].rebasing_or_bisecting);

        // Started with no branch checked out, there is none to go back to.
        git(&bisecting, &["bisect", "reset"])?;
        git(&bisecting, &["checkout", "-q", "--detach"])?;
        git(&bisecting, &["bisect", "start", "HEAD", "HEAD~3"])?;
        let detached = &repo.worktrees()?[1];
        assert_eq!(detached.name, "bisecting");
        assert_eq!(detached.branch, None);
        Ok(())
    }

    #[test]
    fn lists_submodules_where_they_are() -> Result<()> {
        let upstream = Scratch::new(&[])?;
        upstream.write("a", "a\n")?;
        upstream.commit_all("one")?;
        let scratch = Scratch::new(&[])?;
        assert_eq!(Repo::open(scratch.path())?.submodules()?, []);
        scratch.git(&[
            "submodule",
            "-q",
            "add",
            &upstream.path().to_string_lossy(),
            "deps/lib",
        ])?;
        let repo = Repo::open(scratch.path())?;
        assert_eq!(
            repo.submodules()?,
            [Submodule {
                name: "deps/lib".into(),
                path: repo.workdir().join("deps/lib"),
                url: upstream.path().to_string_lossy().into_owned(),
                checked_out: true,
            }]
        );
        Ok(())
    }

    #[test]
    fn rejects_bare_repositories() -> Result<()> {
        let scratch = Scratch::new(&["--bare"])?;
        let Err(error) = Repo::open(scratch.path()) else {
            bail!("opened a bare repository");
        };
        assert!(
            error.to_string().contains("is a bare repository"),
            "{error}"
        );
        Ok(())
    }
}
