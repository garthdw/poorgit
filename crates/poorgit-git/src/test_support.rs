//! git for tests, with none of the user's config and a fixed author.

use std::collections::HashMap;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, LazyLock, Mutex, Once, PoisonError};

use crate::{Branch, Commit, CommitStatus, GitProgram, Repo};
use anyhow::{Context as _, Result, ensure};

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

/// The git that tests run.
pub fn git_program() -> &'static GitProgram {
    static PROGRAM: LazyLock<GitProgram> = LazyLock::new(GitProgram::find);
    &PROGRAM
}

/// git in `dir`, isolated.
pub fn git_command(dir: &Path) -> Command {
    let mut command = git_program().command();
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
pub fn seed_repo(key: &str, build: impl FnOnce(&Path) -> Result<()>) -> Result<tempfile::TempDir> {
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
    Repo::open(path, git_program())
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
