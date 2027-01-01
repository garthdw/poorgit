use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::Path;
use std::process::Command;
use std::sync::Arc;

use super::*;
use crate::commits::with_co_author;
use crate::repo::repository_in;
use crate::status::parse_porcelain;
use crate::test_support::{git, git_program, open_repo};
use anyhow::{Context as _, Result, bail};
use gix::bstr::{BStr, BString, ByteSlice};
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
    let repo = open_repo(path)?;
    let chosen = b"[id].ts".as_bstr();
    let statuses = || -> Result<Vec<String>> {
        let files = repo.working_tree().status(RENAME_THRESHOLD)?;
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
    let diff = repo
        .diffs()
        .plain(&[chosen], DiffSide::Unstaged, &options)?;
    assert!(
        diff.contains("[id].ts") && !diff.contains("a/i.ts"),
        "{diff}"
    );
    repo.working_tree().stage_file(chosen)?;
    assert_eq!(statuses()?, ["M  [id].ts", " M i.ts"]);
    git(path, &["add", "."])?;
    repo.working_tree().unstage(&[chosen])?;
    assert_eq!(statuses()?, [" M [id].ts", "M  i.ts"]);
    let mut files = repo.working_tree().status(RENAME_THRESHOLD)?;
    files.retain(|file| file.path == chosen);
    repo.discard()
        .carry_out(&repo.discard().plan(Discards::Unstaged, &files, &[])?)?;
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
        let repo = open_repo(self.path())?;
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
            repo.working_tree().cli_status(rename_threshold, true)?,
            expected,
            "git status"
        );
        assert_eq!(
            repo.working_tree().gix_status(rename_threshold, true)?,
            expected,
            "gix"
        );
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
    let repo = open_repo(scratch.path())?;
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
    let command = open_repo(scratch.path())?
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
    assert!(
        repository_in(git_program(), &nested).is_err(),
        "nor the one around it"
    );
    std::fs::remove_dir_all(nested.join(".git"))?;
    std::os::unix::fs::symlink("nowhere", nested.join(".git"))?;
    assert!(
        repository_in(git_program(), &nested).is_err(),
        "nor the one around it"
    );
    Ok(())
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
    let repo = open_repo(scratch.path())?;
    assert!(
        repo.working_tree()
            .gix_status(RENAME_THRESHOLD, true)
            .is_err(),
        "gix has learned reftable; drop the fallback"
    );
    assert_eq!(
        repo.working_tree().status(RENAME_THRESHOLD)?,
        vec![file(b" M", "a")]
    );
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
        let repo = open_repo(scratch.path())?;
        let mut files = [file(b" M", "a"), file(b" D", "gone")];
        repo.working_tree().stamp_files(&mut files, reading)?;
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
    open_repo(scratch.path())?
        .working_tree()
        .stamp_files(&mut files, 0)?;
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
    let repo = open_repo(scratch.path())?;
    assert_eq!(
        repo.working_tree().status_without_locks(RENAME_THRESHOLD)?,
        vec![]
    );
    assert_eq!(std::fs::read(&index_path)?, index_before);
    assert_eq!(repo.working_tree().status(RENAME_THRESHOLD)?, vec![]);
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
            open_repo(scratch.path())?
                .working_tree()
                .status(RENAME_THRESHOLD)?,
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
    let repo = open_repo(scratch.path())?;
    let commits = repo
        .history()
        .commits(&repo.refs()?, 10, &["main".into()])?;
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
    let repo = open_repo(&worktree_path.join("dir"))?;
    assert_eq!(
        repo.working_tree().status(RENAME_THRESHOLD)?,
        vec![file(b" M", "dir/a")]
    );
    Ok(())
}

#[test]
fn names_the_checked_out_branch() -> Result<()> {
    let scratch = Scratch::new(&[])?;
    assert_eq!(
        open_repo(scratch.path())?.head()?,
        Head::Branch("main".into()),
        "unborn"
    );
    scratch.write("a", "a\n")?;
    scratch.commit_all("one")?;
    assert_eq!(
        open_repo(scratch.path())?.head()?,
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
    let Head::Detached(id) = open_repo(scratch.path())?.head()? else {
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
        open_repo(scratch.path())?.head()?,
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
        let repo = open_repo(scratch.path())?;
        assert_eq!(repo.head()?, Head::Branch("main".into()));
        assert_eq!(repo.worktrees().list()?[0].branch.as_deref(), Some("main"));
    }
    Ok(())
}

#[test]
fn says_when_the_commit_head_is_at_cannot_be_read() -> Result<()> {
    let scratch = Scratch::new(&[])?;
    assert!(open_repo(scratch.path())?.refs().is_ok(), "unborn");
    scratch.write("a", "a\n")?;
    scratch.commit_all("one")?;
    scratch.write(".git/HEAD", &format!("{}\n", "1".repeat(40)))?;
    assert!(open_repo(scratch.path())?.refs().is_err());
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
    let repo = open_repo(scratch.path())?;
    assert_eq!(
        repo.head_hash()?,
        git(scratch.path(), &["rev-parse", "HEAD"])?.trim()
    );
    assert!(!repo.branches().can_fast_forward_to("behind")?);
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
    let repo = open_repo(scratch.path())?;
    let listed: Vec<(Option<String>, String)> = repo
        .worktrees()
        .list()?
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
    assert_eq!(repo.submodules().list()?, []);
    scratch.write(
        ".gitmodules",
        "[submodule \"lib\"]\n\tpath = lib\n\turl = ./lib\n",
    )?;
    scratch.git(&["add", ".gitmodules"])?;
    std::fs::remove_file(scratch.path().join(".gitmodules"))?;
    let submodules = open_repo(scratch.path())?.submodules().list()?;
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
    let repo = open_repo(scratch.path())?;
    let diff =
        |path: &str, side| -> Result<String> { run_diff(&repo, &[path], side, &diff_options()) };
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
    let commands = open_repo(scratch.path())?.commands();
    let diff = |path: &str| -> Result<(String, bool)> {
        let paths = [path.as_bytes().as_bstr()];
        let (command, index) = commands.unstaged_diff_command(&paths, &diff_options().plain())?;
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

fn run_diff(repo: &Repo, paths: &[&str], side: DiffSide, options: &DiffOptions) -> Result<String> {
    let paths: Vec<&BStr> = paths.iter().map(|path| path.as_bytes().as_bstr()).collect();
    let command = repo.commands().diff_command(&paths, side, options)?;
    let output = git_program()
        .command()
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
    let commands = open_repo(path)?.commands();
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
    let against_nothing = commands.difftool_command(&ToolDiff::Commit(root.clone()), &[], false)?;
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
    let repo = open_repo(scratch.path())?;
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
    let repo = open_repo(scratch.path())?;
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
    let repo = open_repo(scratch.path())?;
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
    let repo = open_repo(scratch.path())?;
    let plain = DiffOptions {
        color: false,
        ..diff_options()
    };
    let show = |paths: &[&str]| -> Result<String> {
        let paths: Vec<&BStr> = paths.iter().map(|path| path.as_bytes().as_bstr()).collect();
        let command = repo.commands().show_command("HEAD", &paths, &plain)?;
        let output = git_program()
            .command()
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
    let repo = open_repo(scratch.path())?;
    let commits = repo.history().commits(&repo.refs()?, 2, &[])?;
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
        let output = git_program()
            .command()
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
    let repo = open_repo(scratch.path())?;
    let commits = repo.history().commits(&repo.refs()?, 3, &[])?;
    let [third, second, _] = &commits[..] else {
        bail!("three commits");
    };
    let plain = DiffOptions {
        color: false,
        ..diff_options()
    };
    let diff = |parent: Option<&str>| -> Result<String> {
        let command = repo
            .commands()
            .range_diff_command(parent, &third.hash, &[], true, &plain)?;
        let output = git_program()
            .command()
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
    let repo = open_repo(scratch.path())?;
    let plain = DiffOptions {
        color: false,
        ..diff_options()
    };
    let diff = run_diff(&repo, &["a"], DiffSide::Unstaged, &plain)?;
    assert!(diff.starts_with("diff --git a/a b/a\n"), "{diff}");
    Ok(())
}

fn index_content(scratch: &Scratch, path: &str) -> Result<String> {
    let output = git_program()
        .command()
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
    let repo = open_repo(scratch.path())?;
    let patch = "--- a/f\n+++ b/f\n@@ -1,2 +1,3 @@\n one\n two\n+three\n";
    repo.working_tree().apply_to_index(patch, false)?;
    assert_eq!(index_content(&scratch, "f")?, "one\ntwo\nthree\n");
    repo.working_tree().apply_to_index(patch, true)?;
    assert_eq!(index_content(&scratch, "f")?, "one\ntwo\n");
    let error = repo
        .working_tree()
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
    let repo = open_repo(scratch.path())?;
    let shown = DiffOptions {
        ignore_whitespace: true,
        extra_args: vec!["--color-words".into()],
        ..diff_options()
    };
    let diff = repo
        .diffs()
        .plain(&["f".as_bytes().as_bstr()], DiffSide::Unstaged, &shown)?;
    assert!(
        diff.contains("\n-one\n-same words\n+two\n+same  words\n"),
        "a patch's context must match the file, whitespace and all: {diff}"
    );
    assert!(!diff.contains('\x1b'), "{diff}");
    let untracked =
        repo.diffs()
            .plain(&["new".as_bytes().as_bstr()], DiffSide::Untracked, &shown)?;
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
    let repo = open_repo(scratch.path())?;
    let status = |repo: &Repo| -> Result<Vec<String>> {
        let mut files: Vec<String> = repo
            .working_tree()
            .status(50)?
            .iter()
            .map(|file| format!("{} {}", file.short_status.as_bstr(), file.path))
            .collect();
        files.sort();
        Ok(files)
    };
    repo.working_tree()
        .stage_file("tracked".as_bytes().as_bstr())?;
    repo.working_tree().stage_file("new".as_bytes().as_bstr())?;
    assert_eq!(status(&repo)?, ["A  new", "M  tracked"]);
    repo.working_tree()
        .unstage(&["tracked".as_bytes().as_bstr()])?;
    repo.working_tree().unstage(&["new".as_bytes().as_bstr()])?;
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
    open_repo(scratch.path())?
        .working_tree()
        .unstage(&[b"dir".as_bstr()])?;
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
    open_repo(scratch.path())?
        .working_tree()
        .unstage(&[b"deleted".as_bstr(), b"new".as_bstr()])?;
    scratch.assert_status(&[(b"??", "new")])
}

#[test]
fn stages_a_files_deletion_without_the_directory_in_its_place() -> Result<()> {
    let scratch = Scratch::new(&[])?;
    scratch.write("replaced", "one\n")?;
    scratch.commit_all("one")?;
    std::fs::remove_file(scratch.path().join("replaced"))?;
    scratch.write("replaced/untracked", "precious\n")?;
    open_repo(scratch.path())?
        .working_tree()
        .stage_file(b"replaced".as_bstr())?;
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
    open_repo(scratch.path())?
        .working_tree()
        .stage_file(b"dir/a".as_bstr())?;
    scratch.assert_status(&[(b"D ", "dir/a"), (b"??", "dir")])
}

#[test]
fn gives_the_worktree_as_an_absolute_path() -> Result<()> {
    let scratch = Scratch::new(&[])?;
    std::fs::create_dir(scratch.path().join("dir"))?;
    let repo = open_repo(&scratch.path().join("dir/.."))?;
    assert_eq!(repo.workdir(), scratch.path().canonicalize()?);
    Ok(())
}

#[test]
fn diffs_a_rename_from_both_paths() -> Result<()> {
    let scratch = Scratch::new(&[])?;
    scratch.write("old", &"a long enough line\n".repeat(10))?;
    scratch.commit_all("one")?;
    scratch.git(&["mv", "old", "new"])?;
    let repo = open_repo(scratch.path())?;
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
    let repo = open_repo(scratch.path())?;
    let path = repo.workdir().join("file");
    let diff = repo.commands().changes_since(None, repo.workdir(), &path)?;
    let hunks: Vec<&str> = diff.lines().filter(|line| line.starts_with("@@")).collect();
    assert_eq!(hunks, ["@@ -1 +1 @@", "@@ -5 +5 @@"]);
    Ok(())
}

#[test]
fn reads_core_editor() -> Result<()> {
    let scratch = Scratch::new(&[])?;
    assert_eq!(open_repo(scratch.path())?.commands().core_editor(), None);
    scratch.git(&["config", "core.editor", "code -w"])?;
    assert_eq!(
        open_repo(scratch.path())?
            .commands()
            .core_editor()
            .as_deref(),
        Some("code -w")
    );
    Ok(())
}

fn log(scratch: &Scratch) -> Result<String> {
    let output = git_program()
        .command()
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
    let repo = open_repo(scratch.path())?;
    run_as_poorgit(
        &repo
            .commits()
            .create_command("summary", "line one\nline two", false),
    )?;
    assert_eq!(log(&scratch)?, "summary\n\nline one\nline two\n--\n");
    scratch.write("b", "b\n")?;
    scratch.git(&["add", "b"])?;
    run_as_poorgit(&repo.commits().amend_command())?;
    assert_eq!(log(&scratch)?, "summary\n\nline one\nline two\n--\n");
    assert_eq!(repo.working_tree().status(RENAME_THRESHOLD)?, vec![]);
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
    let repo = open_repo(scratch.path())?;
    let error = run_as_poorgit(&repo.commits().create_command("one", "", false))
        .err()
        .map(|error| error.to_string());
    assert_eq!(error.as_deref(), Some("checking\nlint failed"));
    run_as_poorgit(&repo.commits().create_command("one", "", true))?;
    assert_eq!(log(&scratch)?, "one\n--\n", "the hook is skipped");
    Ok(())
}

#[test]
fn finds_the_hooks_git_runs() -> Result<()> {
    let scratch = Scratch::new(&[])?;
    let repo = open_repo(scratch.path())?;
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
    let repo = open_repo(scratch.path())?;
    let head = repo.head_hash()?;
    let amend = |attribute: AuthorChange| -> Result<()> {
        let mut command = repo.commits().amend_attribute_command(&head, &attribute)?;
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
    assert!(!open_repo(scratch.path())?.signs_commits()?);
    scratch.git(&["config", "commit.gpgSign", "yes"])?;
    assert!(open_repo(scratch.path())?.signs_commits()?);
    scratch.git(&["config", "tag.gpgSign", "false"])?;
    assert!(!open_repo(scratch.path())?.signs_tags()?);
    scratch.git(&["config", "tag.gpgSign", "true"])?;
    assert!(open_repo(scratch.path())?.signs_tags()?);
    Ok(())
}

#[test]
fn stages_everything() -> Result<()> {
    let scratch = Scratch::new(&[])?;
    scratch.write("tracked", "one\n")?;
    scratch.commit_all("one")?;
    scratch.write("tracked", "two\n")?;
    scratch.write("new", "new\n")?;
    let repo = open_repo(scratch.path())?;
    repo.working_tree().stage_all()?;
    assert_eq!(
        repo.working_tree().status(RENAME_THRESHOLD)?,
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
    let repo = open_repo(scratch.path())?;
    let unstaged = repo.working_tree().unstaged_files()?;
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
    repo.working_tree().stage_unstaged(&unstaged)?;
    assert_eq!(repo.working_tree().unstaged_files()?, ["a"]);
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
        let repo = open_repo(clone.path())?;
        let commits = repo
            .history()
            .commits(&repo.refs()?, 300, &main_branches())?;
        assert_eq!(
            summaries(&commits),
            [
                ("three".into(), CommitStatus::Unpushed, vec!["v3".into()]),
                ("two".into(), CommitStatus::Pushed, vec![]),
                ("one".into(), CommitStatus::Merged, vec![]),
            ],
            "{init_args:?}"
        );
        let log = git_program()
            .command()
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
            repo.history()
                .commits(&repo.refs()?, 2, &main_branches())?
                .len(),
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
    let repo = open_repo(scratch.path())?;
    let filter = LogFilter::Path("README".into());
    let options = LogOptions {
        filter: Some(&filter),
        ..LogOptions::default()
    };
    let commits = repo
        .history()
        .log(&repo.refs()?, options, 300, &main_branches())?;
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

    let repo = open_repo(path)?;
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
        repo.history()
            .log(&refs, options(filter, whole_graph), limit, &main_branches())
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
    let side = repo.history().commits_of(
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

    let repo = open_repo(path)?;
    let log = |order, whole_graph, limit| -> Result<Vec<String>> {
        let options = LogOptions {
            order,
            whole_graph,
            filter: None,
            from: None,
        };
        let commits = repo
            .history()
            .log(&repo.refs()?, options, limit, &main_branches())?;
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
    let repo = open_repo(scratch.path())?;
    let base_branch = |branch: &str, mains: &[&str]| {
        let mains: Vec<String> = mains.iter().map(ToString::to_string).collect();
        let base = repo
            .branches()
            .base_of(&format!("refs/heads/{branch}"), &mains)?;
        scratch.git(&["checkout", "-q", branch, "--"])?;
        assert_eq!(
            repo.branches().base_of("HEAD", &mains)?,
            base,
            "checked out"
        );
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
    assert_eq!(
        repo.branches().base_of("HEAD", &both.map(str::to_owned))?,
        None
    );

    for init_args in [&[][..], &["--ref-format=reftable"]] {
        let (_upstream, clone) = cloned_with_a_feature_branch(init_args)?;
        assert_eq!(
            open_repo(clone.path())?
                .branches()
                .base_of("HEAD", &main_branches())?,
            Some("refs/remotes/origin/main".into())
        );
    }
    Ok(())
}

#[test]
fn says_whether_head_has_a_revision() -> Result<()> {
    for init_args in [&[][..], &["--ref-format=reftable"]] {
        let scratch = Scratch::new(init_args)?;
        assert_eq!(
            open_repo(scratch.path())?.history().is_in_head("main")?,
            None
        );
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
        let repo = open_repo(scratch.path())?;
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
            assert_eq!(repo.history().is_in_head(revision)?, expected, "{revision}");
        }
    }
    let origin = Scratch::new(&[])?;
    for subject in ["one", "two", "three"] {
        origin.git(&["commit", "-q", "--allow-empty", "-m", subject])?;
    }
    let shallow = tempfile::tempdir()?;
    let url = format!("file://{}", origin.path().display());
    git(shallow.path(), &["clone", "-q", "--depth=2", &url, "."])?;
    let repo = open_repo(shallow.path())?;
    assert_eq!(repo.history().is_in_head("HEAD~1")?, Some(true));
    let cut_off = git(origin.path(), &["rev-parse", "HEAD~2"])?;
    assert_eq!(repo.history().is_in_head(cut_off.trim())?, None);
    Ok(())
}

#[test]
fn counts_every_commit_as_pushed_without_an_upstream_or_main_branch() -> Result<()> {
    let scratch = Scratch::new(&[])?;
    scratch.write("a", "a\n")?;
    scratch.commit_all("one")?;
    let repo = open_repo(scratch.path())?;
    assert_eq!(
        summaries(
            &repo
                .history()
                .commits(&repo.refs()?, 300, &["trunk".into()])?
        ),
        [("one".into(), CommitStatus::Pushed, vec![])]
    );
    assert_eq!(
        summaries(
            &repo
                .history()
                .commits(&repo.refs()?, 300, &main_branches())?
        ),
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
    let repo = open_repo(scratch.path())?;
    let commits = repo.history().commits(&repo.refs()?, 2, &[])?;
    let listed = |hash: &str| -> Result<Vec<String>> {
        Ok(repo
            .history()
            .files(hash, RENAME_THRESHOLD)?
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
        let output = git_program()
            .command()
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
    let repo = open_repo(scratch.path())?;

    let comparison = repo
        .branches()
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

    let changes = repo
        .history()
        .changes_between(Some(&first), &tip, RENAME_THRESHOLD)?;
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
        .history()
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
    let before = open_repo(scratch.path())?.head_hash()?;
    scratch.write("spaced", "  one\nthree\n")?;
    scratch.commit_all("indented")?;
    let after = open_repo(scratch.path())?.head_hash()?;
    let counts = |ignore_whitespace| {
        repo.history()
            .line_counts_between(&before, &after, &[], RENAME_THRESHOLD, ignore_whitespace)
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
    let head = || open_repo(scratch.path())?.head_hash();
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
    let repo = open_repo(scratch.path())?;
    let counts = |hash: &str| -> Result<Vec<String>> {
        Ok(repo
            .history()
            .line_counts(hash, RENAME_THRESHOLD)?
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
        let repo = open_repo(clone.path())?;
        let branches = repo.branches().list(&repo.refs()?)?;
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
        let remotes = repo.remotes().list(&repo.refs()?)?;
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
        let repo = open_repo(scratch.path())?;
        let branches = repo.branches().list(&repo.refs()?)?;
        Ok(branches
            .into_iter()
            .filter_map(|branch| match branch.upstream?.status {
                UpstreamStatus::Tracking { ahead, behind } => Some((branch.name, (ahead, behind))),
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
    assert!(!open_repo(clone.path())?.branches().is_merged("feature")?);
    Ok(())
}

#[test]
fn creates_checks_out_renames_and_deletes_branches() -> Result<()> {
    let (_upstream, clone) = cloned_with_a_feature_branch(&[])?;
    let repo = open_repo(clone.path())?;
    repo.branches().create("topic", Some("main"), &[])?;
    assert_eq!(repo.head()?, Head::Branch("topic".into()));
    assert!(repo.branches().is_merged("main")?, "main is on topic");
    assert!(
        !repo.branches().is_merged("feature")?,
        "feature's commits aren't"
    );
    repo.branches().checkout("feature", &[])?;
    repo.branches().rename("topic", "renamed")?;
    repo.branches().delete(&["renamed".into()])?;
    let names: Vec<String> = repo
        .branches()
        .list(&repo.refs()?)?
        .into_iter()
        .map(|branch| branch.name)
        .collect();
    assert!(!names.contains(&"renamed".to_owned()) && !names.contains(&"topic".to_owned()));
    clone.git(&["branch", "-D", "main"])?;
    repo.branches().checkout_remote("origin/main", &[])?;
    let main = repo
        .branches()
        .list(&repo.refs()?)?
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
    let mut repo = open_repo(clone.path())?;
    let upstream = |branch: &str| NewUpstream {
        remote: "origin".into(),
        branch: branch.into(),
    };
    let mut upstreams = |change: &dyn Fn(&Repo) -> Result<()>| -> Result<_> {
        change(&repo)?;
        repo.reopen()?;
        let branches = repo.branches().list(&repo.refs()?)?;
        let name = |branch: Branch| branch.upstream.map(|upstream| upstream.name().to_owned());
        anyhow::Ok(branches.into_iter().map(name).collect::<Vec<_>>())
    };
    let [main, feature] = ["origin/main", "origin/feature"].map(|name| Some(name.to_owned()));
    assert_eq!(
        upstreams(&|repo| repo.sync().set_upstream(None, &upstream("main")))?,
        [main.clone(), main.clone()]
    );
    assert_eq!(
        upstreams(&|repo| repo.sync().set_upstream(Some("main"), &upstream("feature")))?,
        [main.clone(), feature]
    );
    assert_eq!(
        upstreams(&|repo| repo.sync().unset_upstream("main"))?,
        [main, None]
    );
    let missing = upstreams(&|repo| repo.sync().set_upstream(Some("main"), &upstream("missing")));
    assert!(missing.is_err_and(|error| error.to_string().contains("does not exist")));
    clone.git(&["branch", "-D", "main"])?;
    repo.branches().checkout_remote("origin/main", &[])?;
    assert_eq!(repo.head()?, Head::Branch("main".into()));
    Ok(())
}

#[test]
fn finds_a_branch_and_not_a_tag_of_its_name() -> Result<()> {
    let (_upstream, clone) = cloned_with_a_feature_branch(&[])?;
    clone.git(&["tag", "main", "feature"])?;
    let repo = open_repo(clone.path())?;
    let branches = repo.branches().list(&repo.refs()?)?;
    let main = branches.iter().find(|branch| branch.name == "main");
    let revision = main.and_then(Branch::revision).context("no revision")?;
    repo.branches().create("topic", Some(&revision), &[])?;
    assert_eq!(
        repo.history().commits(&repo.refs()?, 1, &[])?[0].subject,
        "one"
    );
    Ok(())
}

#[test]
fn lists_a_detached_head_first() -> Result<()> {
    let scratch = Scratch::new(&[])?;
    scratch.write("a", "a\n")?;
    scratch.commit_all("one")?;
    scratch.git(&["switch", "-q", "--detach"])?;
    let repo = open_repo(scratch.path())?;
    let branches = repo.branches().list(&repo.refs()?)?;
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
        open_repo(scratch.path()).and_then(|repo| repo.history().commits(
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
        let command = git_program().writing(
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
    let refused = git_program()
        .writing(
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
    let commands = open_repo(reviewer.path())?.commands();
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
    let commands = open_repo(reviewer.path())?.commands();
    let conflicts = |remote: &str, base: &str| {
        commands
            .fetch_conflicts(remote, base, &head, |_| None)
            .map_err(|error| format!("{error:#}"))
    };
    assert!(
        conflicts("missing", &tip).is_err(),
        "the commits aren't here"
    );
    let expected: std::collections::BTreeSet<_> = ["both", "caf\u{e9} b"].map(BString::from).into();
    assert_eq!(conflicts("origin", &tip), Ok(expected.clone()));
    assert_eq!(git(reviewer.path(), &["for-each-ref"])?, "");
    assert_eq!(
        conflicts("missing", &before),
        Ok([].into()),
        "it doesn't fetch what is already here"
    );

    let another = Scratch::new(&[])?;
    another.git(&["remote", "add", "origin", &url])?;
    let commands = open_repo(another.path())?.commands();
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
    let repo = open_repo(scratch.path())?;
    repo.branches().create("next", None, &[])?;
    assert_eq!(repo.head()?, Head::Branch("next".into()));
    repo.sync()
        .pull_command(
            Some(&NewUpstream {
                remote: "origin".into(),
                branch: "main".into(),
            }),
            None,
        )
        .run_with_credentials(|_| None)?;
    let repo = open_repo(scratch.path())?;
    assert!(repo.has_commits()?);
    let pulled = repo.branches().list(&repo.refs()?)?;
    assert_eq!(
        pulled[0].upstream.as_ref().map(Upstream::name),
        Some("origin/main")
    );
    Ok(())
}

#[test]
fn pushes_fetches_and_pulls() -> Result<()> {
    let (upstream, clone) = cloned_with_a_feature_branch(&[])?;
    let repo = open_repo(clone.path())?;
    let no_credentials = |_| None;
    repo.sync()
        .push("feature", None, &PushTarget::Upstream)?
        .run(&Stopper::default(), no_credentials)?;
    clone.git(&["switch", "-q", "-c", "topic"])?;
    repo.sync()
        .push(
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
            .branches()
            .list(&repo.refs()?)?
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
        .branches()
        .list(&repo.refs()?)?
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
    repo.sync()
        .fetch_command(true)
        .run_with_credentials(no_credentials)?;
    let behind = repo
        .branches()
        .list(&repo.refs()?)?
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
    repo.sync()
        .pull_command(None, None)
        .run_with_credentials(no_credentials)?;
    assert_eq!(
        repo.history().commits(&repo.refs()?, 1, &[])?[0].subject,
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
    let repo = open_repo(clone.path())?;
    let push = |lease: Option<RemoteTip>| {
        repo.sync()
            .push("topic", lease.as_ref(), &PushTarget::Upstream)?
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
        let repo = open_repo(clone.path())?;
        let replaced = repo
            .sync()
            .push("topic", None, &target)?
            .run(&Stopper::default(), |_| None)?;
        let replaced = replaced.context("not rejected")?;
        assert_eq!(replaced.of.remote, "origin");
        assert_eq!(replaced.of.branch, "refs/heads/topic");
        assert_eq!(
            repo.sync()
                .push("topic", Some(&replaced), &target)?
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
    let repo = open_repo(clone.path())?;
    let feature = repo
        .branches()
        .list(&repo.refs()?)?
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
        repo.sync()
            .push("feature", Some(lease), &PushTarget::Upstream)?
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

    let push = repo
        .sync()
        .push("feature", Some(&shown), &PushTarget::Upstream)?;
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

    let repo = open_repo(local.path())?;
    assert_eq!(
        repo.sync()
            .push("feature", None, &PushTarget::Upstream)?
            .run(&Stopper::default(), |_| None)?,
        None
    );
    assert_eq!(subject("feature")?.trim(), "four");
    assert_eq!(subject("main")?.trim(), "one", "not the checked-out branch");

    local.git(&["config", "push.default", "current"])?;
    let repo = open_repo(local.path())?;
    assert_eq!(
        repo.sync()
            .push("topic", None, &PushTarget::Current)?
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
        open_repo(local.path())?
            .sync()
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
        let repo = open_repo(local.path())?;
        let topic = repo
            .branches()
            .list(&repo.refs()?)?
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
    let mut repo = open_repo(scratch.path())?;
    scratch.git(&["config", "status.showUntrackedFiles", "normal"])?;
    assert_eq!(
        repo.working_tree().status(RENAME_THRESHOLD)?,
        vec![file(b"??", "dir/a")]
    );
    repo.reopen()?;
    assert_eq!(
        repo.working_tree().status(RENAME_THRESHOLD)?,
        vec![file(b"??", "dir")]
    );
    Ok(())
}

#[test]
fn stashes_lists_renames_applies_pops_and_drops() -> Result<()> {
    for init_args in [&[][..], &["--ref-format=reftable"]] {
        let scratch = Scratch::new(init_args)?;
        scratch.write("a", "one\n")?;
        scratch.commit_all("one")?;
        let repo = open_repo(scratch.path())?;
        assert_eq!(repo.history().reflog("refs/stash")?, [], "no stash yet");
        scratch.write("a", "first\n")?;
        repo.stash().push(StashKind::Tracked, "first")?;
        scratch.write("a", "second\n")?;
        scratch.write("new", "untracked\n")?;
        repo.stash().push(StashKind::Tracked, "")?;
        let messages = |repo: &Repo| -> Result<Vec<String>> {
            Ok(repo
                .history()
                .reflog("refs/stash")?
                .into_iter()
                .map(|entry| entry.message)
                .collect())
        };
        let oldest = repo.history().reflog("refs/stash")?.remove(1).hash;
        assert_eq!(repo.stash().index_of(&oldest)?, 1);
        assert!(repo.stash().index_of("gone").is_err());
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
        let output = git_program()
            .command()
            .current_dir(&show.workdir)
            .args(&show.args)
            .output()?;
        let shown = output.stdout.to_str_lossy();
        assert!(shown.contains("-one\n+first\n"), "{shown}");
        repo.stash().rename(1, "renamed")?;
        assert_eq!(messages(&repo)?[0], "renamed", "the renamed one is newest");
        repo.stash().apply(0)?;
        assert_eq!(
            std::fs::read_to_string(scratch.path().join("a"))?,
            "first\n"
        );
        assert_eq!(messages(&repo)?.len(), 2, "applying keeps it");
        scratch.git(&["checkout", "-q", "--", "a"])?;
        repo.stash().pop(1)?;
        assert_eq!(
            std::fs::read_to_string(scratch.path().join("new"))?,
            "untracked\n"
        );
        assert_eq!(messages(&repo)?.len(), 1);
        repo.stash().drop(0)?;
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
        let repo = open_repo(scratch.path())?;
        repo.stash().push(kind, "wip")?;
        let status = || test_support::git(scratch.path(), &["status", "--porcelain"]);
        assert_eq!(status()?, left, "{kind:?}");
        repo.stash().pop(0)?;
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
    let stashed = open_repo(scratch.path())?.stash().push(kind, "wip");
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
            let listed = open_repo(scratch.path())?
                .history()
                .reflog("refs/stash")?
                .remove(0);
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
        open_repo(scratch.path())?.stash().pop(0)?;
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
        let repo = open_repo(scratch.path())?;
        repo.stash().push(StashKind::Snapshot, message)?;
        assert_eq!(state()?, before, "{changes}");
        let entry = repo.history().reflog("refs/stash")?.remove(0).message;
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
        let repo = open_repo(clone.path())?;
        repo.tags()
            .create_command("light", Some("main"), "")
            .run()?;
        clone.git(&["config", "tag.gpgSign", "false"])?;
        repo.tags()
            .create_command("annotated", None, "Release notes\n\nmore")
            .run()?;
        let tags = repo.tags().list()?;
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
            .branches()
            .list(&repo.refs()?)?
            .into_iter()
            .find(|branch| branch.name == "main");
        assert_eq!(
            light.map(|tag| tag.hash.clone()),
            main.map(|branch| branch.hash)
        );
        repo.tags()
            .push_command("origin", "annotated")
            .run_with_credentials(|_| None)?;
        let pushed = git_program()
            .command()
            .current_dir(upstream.path())
            .args(["tag", "--list"])
            .output()?;
        assert!(pushed.stdout.to_str_lossy().contains("annotated"));
        repo.tags().delete("light")?;
        assert!(!repo.tags().list()?.iter().any(|tag| tag.name == "light"));
    }
    Ok(())
}

#[test]
fn adds_renames_repoints_fetches_and_removes_remotes() -> Result<()> {
    let (upstream, clone) = cloned_with_a_feature_branch(&[])?;
    let url = upstream.path().to_string_lossy().into_owned();
    let mut repo = open_repo(clone.path())?;
    repo.remotes().add("second", "/nowhere")?;
    repo.remotes().edit("second", "mirror", &url)?;
    repo.remotes()
        .fetch_command("mirror")
        .run_with_credentials(|_| None)?;
    repo.reopen()?;
    let remotes = repo.remotes().list(&repo.refs()?)?;
    let mirror = remotes.iter().find(|remote| remote.name == "mirror");
    assert_eq!(mirror.map(|remote| remote.url.as_str()), Some(url.as_str()));
    assert_eq!(mirror.map(|remote| remote.branches.len()), Some(2));
    repo.remotes().remove("mirror")?;
    repo.reopen()?;
    let names: Vec<String> = repo
        .remotes()
        .list(&repo.refs()?)?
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
    let repo = open_repo(scratch.path())?;

    let losses = would_lose(repo.branches().force_checkout("topic", &[]));
    assert_eq!(
        losses,
        [
            DiscardLoss::Uncommitted(vec!["a".into()]),
            DiscardLoss::Overwritten(vec!["ignored".into()]),
        ]
    );
    assert_eq!(head_name(scratch.path())?, "main");

    repo.branches().force_checkout("topic", &losses)?;
    assert_eq!(head_name(scratch.path())?, "topic");
    assert_eq!(
        git(scratch.path(), &["status", "--porcelain"])?,
        "?? untracked\n"
    );
    repo.branches()
        .force_checkout("main", &[])
        .context("nothing to lose")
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
        let refused = open_repo(scratch.path())?
            .branches()
            .checkout("topic", &[])
            .err()
            .context("checked out over them")?;
        assert!(
            matches!(refused, CheckoutError::ChangesInTheWay(_)),
            "{advises}: {refused:#}"
        );
    }
    let repo = open_repo(scratch.path())?;
    repo.stash()
        .with_auto_stash("Auto-stashing changes for checking out topic", || {
            repo.branches().checkout("topic", &[])
        })?;
    assert_eq!(head_name(scratch.path())?, "topic");
    assert_eq!(
        std::fs::read_to_string(scratch.path().join("a"))?,
        "topic\n2\n3\n4\nmine\n"
    );
    assert_eq!(git(scratch.path(), &["stash", "list"])?, "");

    let other = repo
        .branches()
        .checkout("nope", &[])
        .err()
        .context("checked out nothing")?;
    assert!(matches!(other, CheckoutError::Other(_)), "{other:#}");
    Ok(())
}

/// What was said would be lost, if it was for that that `refused` failed.
fn would_lose(refused: Result<(), CheckoutError>) -> Vec<DiscardLoss> {
    match refused {
        Err(CheckoutError::WouldLose(losses)) => losses,
        _ => Vec::new(),
    }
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
    let repo = open_repo(scratch.path())?;
    let lost = vec![DiscardLoss::Ignored(vec![
        "dir".into(),
        "local.conf".into(),
        "out/log".into(),
    ])];
    assert_eq!(would_lose(repo.branches().checkout("topic", &[])), lost);
    assert_eq!(would_lose(repo.branches().checkout_previous(&[])), lost);
    assert_eq!(
        would_lose(repo.branches().checkout_remote("origin/theirs", &[])),
        lost
    );
    assert_eq!(
        would_lose(repo.branches().create("new", Some("topic"), &[])),
        lost
    );
    // `git checkout` takes a name for the branch's first, unlike other commands.
    scratch.git(&["tag", "topic", "main"])?;
    let less = [DiscardLoss::Ignored(vec!["local.conf".into()])];
    assert_eq!(would_lose(repo.branches().checkout("topic", &less)), lost);
    // The changes to `a`, which stashing them sees to, are asked about after.
    let undone = repo
        .branches()
        .checkout_for("refs/heads/topic", "[lazygit undo]");
    assert!(undone.is_err(), "undo refuses, rather than ask");
    let refused = repo
        .branches()
        .checkout("topic", &lost)
        .err()
        .context("checked out over changes")?;
    assert!(
        matches!(refused, CheckoutError::ChangesInTheWay(_)),
        "{refused:#}"
    );
    assert_eq!(head_name(scratch.path())?, "main");
    assert_eq!(
        std::fs::read_to_string(scratch.path().join("local.conf"))?,
        "mine\n"
    );
    scratch.git(&["checkout", "-q", "--", "a"])?;

    scratch.write("untracked", "mine\n")?;
    repo.branches().create("beside", None, &[])?;
    repo.branches().checkout("topic", &lost)?;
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
    let repo = open_repo(scratch.path())?;
    for accepted in [&[][..], &[DiscardLoss::Ignored(vec!["new".into()])]] {
        let refused = repo
            .branches()
            .checkout("topic", accepted)
            .err()
            .context("checked out over it")?;
        assert!(
            !matches!(refused, CheckoutError::WouldLose(_)),
            "git can't be told to"
        );
        assert!(format!("{refused:#}").contains("new"), "{refused:#}");
    }
    Ok(())
}

#[test]
fn checks_out_the_previous_branch_and_finds_what_names_resolve() -> Result<()> {
    let (_upstream, clone) = cloned_with_a_feature_branch(&[])?;
    let repo = open_repo(clone.path())?;
    clone.git(&["switch", "-q", "main"])?;
    for (name, resolves) in [("feature", true), ("v3", true), ("origin/main", true)] {
        assert_eq!(repo.resolves(name), resolves, "{name}");
    }
    assert!(!repo.resolves("nope"));
    repo.branches().checkout_previous(&[])?;
    assert_eq!(head_name(clone.path())?, "feature");
    repo.branches().checkout_previous(&[])?;
    assert_eq!(head_name(clone.path())?, "main");
    clone.git(&["checkout", "-q", "--detach", "v3"])?;
    clone.git(&["switch", "-q", "main"])?;
    repo.branches().checkout_previous(&[])?;
    assert!(
        open_repo(clone.path())?
            .reading(["symbolic-ref", "-q", "HEAD"])
            .stdout()
            .is_err(),
        "detached at what was checked out before"
    );
    Ok(())
}

#[test]
fn deletes_branches_from_a_remote() -> Result<()> {
    let (upstream, clone) = cloned_with_a_feature_branch(&[])?;
    let mut repo = open_repo(clone.path())?;
    let feature = NewUpstream {
        remote: "origin".into(),
        branch: "feature".into(),
    };
    for delete in repo.remotes().delete_branches_commands(&[feature]) {
        delete.run_with_credentials(|_| None)?;
    }
    let left = git_program()
        .command()
        .current_dir(upstream.path())
        .args(["branch", "--format=%(refname:short)"])
        .output()?;
    assert_eq!(left.stdout.to_str_lossy(), "main\n");
    repo.reopen()?;
    let tracked: Vec<String> = repo
        .remotes()
        .list(&repo.refs()?)?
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
    let repo = open_repo(clone.path())?;
    assert_eq!(repo.operation().current(), None);
    let commits = repo.history().commits(&repo.refs()?, 3, &[])?;
    repo.undo()
        .take_step(&undo::Step::SoftReset(commits[1].hash.clone()), false)?;
    assert_eq!(
        repo.working_tree().status(50)?,
        vec![file(b"M ", "a")],
        "soft keeps the change staged"
    );
    let entry = &repo.history().reflog("HEAD")?[0];
    assert!(entry.message.starts_with("[lazygit undo]"), "{entry:?}");
    assert_eq!(entry.hash, commits[1].hash);
    clone.git(&["reset", "-q", "--hard"])?;
    clone.write("b", "local\n")?;
    clone.git(&["add", "b"])?;
    repo.undo()
        .take_step(&undo::Step::HardReset(commits[2].hash.clone()), false)?;
    assert_eq!(
        std::fs::read_to_string(clone.path().join("b"))?,
        "local\n",
        "auto-stashed around the hard reset"
    );
    repo.branches().checkout_for("main", "[lazygit redo]")?;
    assert_eq!(repo.head()?, Head::Branch("main".into()));
    // Staging again what was staged records a reset to where `HEAD` is.
    assert!(
        repo.history()
            .reflog("HEAD")?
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
    let repo = open_repo(scratch.path())?;
    repo.stash().push(StashKind::Tracked, "")?;
    scratch.write("a", "three\n")?;
    scratch.commit_all("three")?;
    let error = repo.stash().pop(0).err().map(|error| error.to_string());
    assert!(
        error.as_deref().is_some_and(|error| {
            error.contains("CONFLICT: a")
                && error.contains("The stash entry is kept in case you need it again.")
        }),
        "{error:?}"
    );
    scratch.git(&["reset", "-q", "--hard"])?;
    let error = repo.stash().apply(0).err().map(|error| error.to_string());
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
    let repo = open_repo(clone.path())?;
    let parent = tempfile::tempdir()?;
    let linked = parent.path().join("linked");
    repo.worktrees()
        .add(&linked.to_string_lossy(), "main", Some("topic"))?;
    let listed: Vec<(String, Option<String>, bool, bool)> = repo
        .worktrees()
        .list()?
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
    let from_linked = open_repo(&linked)?.worktrees().list()?;
    assert!(from_linked[1].current && !from_linked[0].current);
    repo.worktrees().remove(&linked.canonicalize()?, &[])?;
    assert_eq!(repo.worktrees().list()?.len(), 1);
    Ok(())
}

#[test]
fn detaches_a_worktree_so_its_branch_can_be_deleted() -> Result<()> {
    let (_upstream, clone) = cloned_with_a_feature_branch(&[])?;
    let repo = open_repo(clone.path())?;
    let parent = tempfile::tempdir()?;
    let linked = parent.path().join("linked");
    repo.worktrees()
        .add(&linked.to_string_lossy(), "main", Some("topic"))?;
    assert!(repo.branches().delete(&["topic".into()]).is_err());
    repo.worktrees().detach(&linked)?;
    repo.branches().delete(&["topic".into()])?;
    let worktrees = repo.worktrees().list()?;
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
    let names: Vec<String> = open_repo(scratch.path())?
        .worktrees()
        .list()?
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
fn behind_its_upstream(setup: impl FnOnce(&Scratch) -> Result<()>) -> Result<(Scratch, Scratch)> {
    let (upstream, local) = pushed_feature(setup)?;
    local.git(&["reset", "-q", "--hard", "HEAD~2"])?;
    local.git(&["switch", "-q", "main"])?;
    Ok((upstream, local))
}

/// `feature`'s upstream rewritten by someone else to `two-rewritten` and `three-rewritten`,
/// with `main` checked out, as lazygit's `createBranchRewrittenOnTheRemote`.
fn rewritten_upstream(setup: impl FnOnce(&Scratch) -> Result<()>) -> Result<(Scratch, Scratch)> {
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
        .map(|branch| repo.sync().plan_fast_forward(branch))
        .collect::<Result<Vec<_>>>()?;
    for fetch in repo.sync().fetch_upstreams_commands(&plans) {
        fetch.run()?;
    }
    repo.sync().fast_forward(&plans)
}

fn subjects(dir: &Path, rev: &str) -> Result<Vec<String>> {
    let repo = open_repo(dir)?;
    let options = LogOptions {
        from: (rev != "HEAD").then_some(rev),
        ..LogOptions::default()
    };
    Ok(repo
        .history()
        .log(&repo.refs()?, options, 100, &[])?
        .into_iter()
        .map(|commit| commit.subject)
        .collect())
}

fn head_name(dir: &Path) -> Result<String> {
    let name = open_repo(dir)?
        .reading(["symbolic-ref", "--short", "HEAD"])
        .stdout()?;
    Ok(name.trim().to_str_lossy().into_owned())
}

#[test]
fn fast_forwards_a_branch_behind_its_upstream() -> Result<()> {
    for setup in [no_setup, without_reflogs] {
        let (_upstream, local) = behind_its_upstream(setup)?;
        fast_forward(&open_repo(local.path())?, &["feature"])?;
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
        open_repo(local.path())?
            .sync()
            .forward_behind(names, || started = true)?;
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
    let repo = open_repo(local.path())?;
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
    let losses = |kind| open_repo(scratch.path())?.stash().push_losses(kind);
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
    let repo = open_repo(scratch.path())?;
    let ends = [DiscardLoss::Operation(Operation::Merge)];
    for kind in [
        StashKind::Tracked,
        StashKind::KeepIndex,
        StashKind::IncludeUntracked,
    ] {
        assert_eq!(repo.stash().push_losses(kind)?, ends, "{kind:?}");
    }
    assert_eq!(repo.stash().push_losses(StashKind::Staged)?, ends);
    for kind in [StashKind::Snapshot, StashKind::Unstaged] {
        assert_eq!(repo.stash().push_losses(kind)?, [], "{kind:?}");
    }
    assert!(repo.stash().push_tracked("around something else").is_err());
    assert_eq!(repo.operation().current(), Some(Operation::Merge));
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
    let repo = open_repo(local.path())?;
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
    fast_forward(&open_repo(local.path())?, &["feature"])?;
    let staged = open_repo(local.path())?.reading(["show", ":a"]).stdout()?;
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
    let error = fast_forward(&open_repo(local.path())?, &["feature"])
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
    fast_forward(&open_repo(local.path())?, &["feature"])?;
    assert_eq!(subjects(&linked, "HEAD")?, ["three", "two", "one"]);
    // Both worktrees' files are where their branches are.
    assert_eq!(
        open_repo(&linked)?
            .working_tree()
            .cli_status(RENAME_THRESHOLD, true)?,
        []
    );
    assert_eq!(
        open_repo(local.path())?
            .working_tree()
            .cli_status(RENAME_THRESHOLD, true)?,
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
        fast_forward(&open_repo(local.path())?, &["feature"])?;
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
    fast_forward(&open_repo(local.path())?, &["feature"])?;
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
        let error = fast_forward(&open_repo(local.path())?, &["feature"])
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
    let error = fast_forward(&open_repo(local.path())?, &["feature"])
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
    let error = open_repo(local.path())?
        .sync()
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
    let error = open_repo(local.path())?
        .sync()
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
    let repo = open_repo(clone.path())?;
    let parent = tempfile::tempdir()?;
    let rebasing = parent.path().join("rebasing");
    let bisecting = parent.path().join("bisecting");
    repo.worktrees()
        .add(&rebasing.to_string_lossy(), "main", Some("topic"))?;
    repo.worktrees()
        .add(&bisecting.to_string_lossy(), "main", Some("other"))?;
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
        .worktrees()
        .list()?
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
    assert!(!repo.worktrees().list()?[0].rebasing_or_bisecting);

    // Started with no branch checked out, there is none to go back to.
    git(&bisecting, &["bisect", "reset"])?;
    git(&bisecting, &["checkout", "-q", "--detach"])?;
    git(&bisecting, &["bisect", "start", "HEAD", "HEAD~3"])?;
    let detached = &repo.worktrees().list()?[1];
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
    assert_eq!(open_repo(scratch.path())?.submodules().list()?, []);
    scratch.git(&[
        "submodule",
        "-q",
        "add",
        &upstream.path().to_string_lossy(),
        "deps/lib",
    ])?;
    let repo = open_repo(scratch.path())?;
    assert_eq!(
        repo.submodules().list()?,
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
    let Err(error) = open_repo(scratch.path()) else {
        bail!("opened a bare repository");
    };
    assert!(
        error.to_string().contains("is a bare repository"),
        "{error}"
    );
    Ok(())
}
