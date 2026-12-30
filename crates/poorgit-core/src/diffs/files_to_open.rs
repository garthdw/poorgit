//! Finding the files of a diff, and their lines, to open in another program.

use std::path::{Path, PathBuf};

use anyhow::Result;
use poorgit_config as config;
use poorgit_git::Commands;
use poorgit_platform::shell::user_shell;

/// The diff that files to open are of, which the working tree may not have.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OfDiff {
    /// The other worktree to open them from, if not this one.
    pub worktree: Option<PathBuf>,
    pub version: FileVersion,
}

/// The version of a file a diff leads to, whose lines it numbers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FileVersion {
    WorkingTree,
    Index,
    Commit(String),
}

/// The command that opens `paths`, which are relative to the working tree unless absolute. It is
/// made without the repository, which is busy while a commit's hooks run.
pub fn edit_command(
    commands: &Commands,
    os: &config::Os,
    paths: &[String],
    line: Option<u32>,
    diff: Option<&OfDiff>,
) -> Result<config::ShellCommand> {
    let paths = paths_to_open(commands.workdir(), paths, diff)?;
    let line = match (&paths[..], line, diff) {
        ([path], Some(line), Some(diff)) => Some(line_now(commands, path, line, diff)),
        _ => line,
    };
    let editor = config::guess_default_editor(commands.core_editor().as_deref());
    Ok(os.edit(&user_shell(), &editor, &paths, line))
}

/// `paths` in full, and if they are of a `diff`, only those that exist, as lazygit's
/// `existingPathsInWorktreeOfDiff`: an editor would make the others as new files.
pub fn paths_to_open(
    workdir: &Path,
    paths: &[String],
    diff: Option<&OfDiff>,
) -> Result<Vec<PathBuf>> {
    let worktree = diff
        .and_then(|diff| diff.worktree.as_deref())
        .unwrap_or(workdir);
    let full: Vec<PathBuf> = paths
        .iter()
        .map(|path| full_path(workdir, worktree, path))
        .collect();
    if diff.is_none() {
        return Ok(full);
    }
    let root = worktree.canonicalize()?;
    let mut existing = Vec::new();
    for path in &full {
        if !path.exists() {
            continue;
        }
        let resolved = path.canonicalize()?;
        anyhow::ensure!(
            resolved.starts_with(&root),
            "{} is outside the working tree",
            path.display()
        );
        existing.push(path.clone());
    }
    if existing.is_empty() {
        match &full[..] {
            [path] => anyhow::bail!("{} isn't in the working tree", path.display()),
            _ => anyhow::bail!("None of the selected files are in the working tree"),
        }
    }
    Ok(existing)
}

/// Where `path`, of a file or directory of the repository at `workdir`, is in `worktree`.
pub fn full_path(workdir: &Path, worktree: &Path, path: &str) -> PathBuf {
    let path = Path::new(path);
    // A renderer may state a diff's paths in full.
    let full = worktree.join(path.strip_prefix(workdir).unwrap_or(path));
    // Without the root's `.`.
    full.components().collect()
}

/// Where line `line` of `diff` is in the file at `path` now, as lazygit's `AdjustLineNumber`.
fn line_now(commands: &Commands, path: &Path, line: u32, diff: &OfDiff) -> u32 {
    let commit = match &diff.version {
        // A line deleted from an emptied file is at line 0.
        FileVersion::WorkingTree => return line.max(1),
        FileVersion::Index => None,
        FileVersion::Commit(hash) => Some(hash.as_str()),
    };
    let worktree = diff
        .worktree
        .as_deref()
        .unwrap_or_else(|| commands.workdir());
    commands
        .changes_since(commit, worktree, path)
        // Where git can't say, such as in a submodule, the file opens all the same.
        .map_or(line, |changes| poorgit_diff::line_after(&changes, line))
        .max(1)
}

#[cfg(test)]
mod tests {
    use poorgit_git::test_support::{git, repo_with};
    use pretty_assertions::assert_eq;

    use super::*;
    use crate::error_text;

    #[test]
    fn opens_a_diffs_files_that_exist() -> Result<()> {
        let dir = tempfile::tempdir()?;
        std::fs::write(dir.path().join("a"), "")?;
        let open = |paths: &[&str]| {
            let paths: Vec<String> = paths.iter().map(ToString::to_string).collect();
            let diff = OfDiff {
                worktree: None,
                version: FileVersion::WorkingTree,
            };
            paths_to_open(dir.path(), &paths, Some(&diff)).map_err(error_text)
        };
        assert_eq!(open(&["a", "gone"]), Ok(vec![dir.path().join("a")]));
        let gone = dir.path().join("gone");
        assert_eq!(
            open(&["gone"]),
            Err(format!("{} isn't in the working tree", gone.display()))
        );
        assert_eq!(
            open(&["gone", "gone2"]),
            Err("None of the selected files are in the working tree".into())
        );
        Ok(())
    }

    #[test]
    fn refuses_diff_paths_outside_the_working_tree() -> Result<()> {
        let outside = tempfile::tempdir()?;
        let secret = outside.path().join("secret");
        std::fs::write(&secret, "secret")?;
        let repo = tempfile::tempdir()?;
        let open = |path: &str| {
            let diff = OfDiff {
                worktree: None,
                version: FileVersion::WorkingTree,
            };
            paths_to_open(repo.path(), &[path.to_owned()], Some(&diff)).map_err(error_text)
        };

        let absolute = secret.to_string_lossy().into_owned();
        assert!(
            open(&absolute).is_err_and(|error| error.contains("outside the working tree")),
            "absolute path outside repo must be rejected"
        );

        let relative = format!(
            "../{}/secret",
            outside
                .path()
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
        );
        assert!(
            open(&relative).is_err_and(|error| error.contains("outside the working tree")),
            "parent traversal outside repo must be rejected"
        );

        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&secret, repo.path().join("escape"))?;
            assert!(
                open("escape").is_err_and(|error| error.contains("outside the working tree")),
                "symlink escaping repo must be rejected"
            );
        }
        Ok(())
    }

    #[test]
    fn follows_a_diffs_line_to_where_it_is_now() -> Result<()> {
        let (dir, repo) = repo_with("4\n5\n6\n", "1\n2\n3\n4\n5\n6\n")?;
        let linked = tempfile::tempdir()?;
        let other = linked.path().join("other");
        git(dir.path(), &["branch", "feature"])?;
        git(
            dir.path(),
            &["worktree", "add", "-q", &other.to_string_lossy(), "feature"],
        )?;
        std::fs::write(other.join("file1"), "3\n4\n5\n6\n")?;
        let emptied = OfDiff {
            worktree: None,
            version: FileVersion::WorkingTree,
        };
        let commands = repo.commands();
        let path = dir.path().join("file1");
        assert_eq!(line_now(&commands, &path, 0, &emptied), 1);
        let line = |version, worktree: Option<&Path>| {
            let diff = OfDiff {
                worktree: worktree.map(Path::to_owned),
                version,
            };
            let path = worktree.unwrap_or(repo.workdir()).join("file1");
            line_now(&commands, &path, 2, &diff)
        };
        assert_eq!(line(FileVersion::WorkingTree, None), 2);
        assert_eq!(line(FileVersion::Index, None), 5);
        assert_eq!(line(FileVersion::Commit("HEAD".into()), None), 5);
        assert_eq!(line(FileVersion::Commit("HEAD".into()), Some(&other)), 3);
        assert_eq!(line(FileVersion::Commit("gone".into()), None), 2, "unknown");
        Ok(())
    }
}
